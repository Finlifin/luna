//! Stage 5C-2B: Legacy Language Contract Parity Suite on the Pure-FCU Compiler
//! (`fcu_driver` -> `fcu_elab` -> `fcu_verify` -> `fcu_iir` -> `fcu_codegen` -> native ELF,
//! ZERO `nir::Package`, ZERO `iir::Package`, ZERO textual `.ll`).
//!
//! Proves that the new FCU compiler preserves every major Flurry language contract
//! (BOTH positive native execution/checking AND negative must-reject diagnostics)
//! against the real 6-package `library/` sysroot before Wave 6 deletes legacy crates:
//!
//! 1. Type input & clause execution order / dependent defaults / occurrence typing
//! 2. CMTT / multi-stage `quote`, `BodyFragment`, and `splice`
//! 3. Attributes, `derive`, `meta` reflection & synthesis
//! 4. Affine `Once` resources, moves, LIFO drops, use-after-move rejection
//! 5. Memory effects (`outcomes`, `read`/`write`, `&r T`, `separated`, escaping refs)
//! 6. Runtime purity (`pure fn` & P3 finite default suppliers)
//! 7. Pattern views, `...` rest patterns, orphan rules + 6-package builtin impl exemption
//! 8. Error handling (`!Err` / `catch` / `HandleError` / `DefaultAllocator` zero-`AllocErr`)
//!    vs algebraic effects (`Direct` / `DirectPassing` / `Capturing`) separation
//! 9. Comptime value-reference semantics (no comptime pointers) & non-unfolding
//!    `NormalForm` identity (`Identity<T> != T`)

mod common;

use common::native_cache_dir as shared_cache_dir;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, FcuCheckReport, build_path_fcu, check_path_fcu};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("compiler dir")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn sysroot_dir() -> PathBuf {
    repo_root().join("library")
}

struct TempCase {
    root: PathBuf,
}

impl TempCase {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("luna_fcu_parity_{tag}_{}_{id}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp parity dir");
        Self { root }
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.root.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&p, content).expect("write test file");
        p
    }
}

impl Drop for TempCase {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn check_entry(entry: &Path) -> Result<FcuCheckReport, String> {
    check_path_fcu(entry, &sysroot_dir(), shared_cache_dir(), 2)
}

fn assert_check_ok(tag: &str, source: &str) {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", source);
    let report = check_entry(&entry).unwrap_or_else(|err| {
        panic!("[{tag}] expected check_path_fcu to succeed, got frontend Err:\n{err}\n--- source ---\n{source}")
    });
    assert_eq!(
        report.error_count,
        0,
        "[{tag}] expected 0 check errors, got {}:\n{}\n--- source ---\n{source}",
        report.error_count,
        report.diagnostics.join("\n")
    );
    assert_eq!(
        report.in_flight_body_bytes, 0,
        "[{tag}] BodyIrBudget::in_flight_bytes() must return to 0 after check"
    );
}

#[allow(dead_code)]
fn collect_check_err(tag: &str, entry: &Path, source_for_msg: &str) -> String {
    match check_entry(entry) {
        Err(err) => err,
        Ok(report) => {
            if report.error_count == 0 {
                panic!(
                    "[{tag}] expected FCU rejection, but check_path_fcu succeeded with 0 errors!\n--- source ---\n{source_for_msg}"
                );
            }
            report.diagnostics.join("\n")
        }
    }
}

use std::cell::RefCell;

thread_local! {
    static REJECT_BATCH: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

fn with_reject_batch(pillar: &str, f: impl FnOnce()) {
    REJECT_BATCH.with(|b| *b.borrow_mut() = Some(Vec::new()));
    f();
    let failures = REJECT_BATCH
        .with(|b| b.borrow_mut().take())
        .unwrap_or_default();
    if !failures.is_empty() {
        panic!(
            "[{pillar}] {} rejection subcase(s) failed:\n  - {}",
            failures.len(),
            failures.join("\n  - ")
        );
    }
}

fn record_or_panic(msg: String) {
    let recorded = REJECT_BATCH.with(|b| {
        if let Some(list) = b.borrow_mut().as_mut() {
            list.push(msg.clone());
            true
        } else {
            false
        }
    });
    if !recorded {
        panic!("{msg}");
    }
}

/// Assert that `source` is rejected by FCU checking AND that the error is NOT a
/// spurious lex/parse failure.
fn assert_rejects_semantic(tag: &str, source: &str, expected_any: &[&str]) {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", source);
    let err = match check_entry(&entry) {
        Err(err) => err,
        Ok(report) if report.error_count == 0 => {
            record_or_panic(format!(
                "[{tag}] ACCEPTED with 0 errors (expected rejection)"
            ));
            return;
        }
        Ok(report) => report.diagnostics.join("\n"),
    };
    let lower = err.to_ascii_lowercase();
    if lower.contains("parsing failed") || lower.contains("lexing failed") {
        record_or_panic(format!("[{tag}] unexpected syntax/lex error: {err}"));
        return;
    }
    if !expected_any.is_empty()
        && !expected_any
            .iter()
            .any(|needle| lower.contains(&needle.to_ascii_lowercase()))
    {
        record_or_panic(format!(
            "[{tag}] rejected, but did not match {expected_any:?}: {err}"
        ));
    }
}

/// Assert that `source` is rejected by FCU at lex/parse/HIR/elab (for syntax or surface rules).
fn assert_rejects_any(tag: &str, source: &str, expected_any: &[&str]) {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", source);
    let err = match check_entry(&entry) {
        Err(err) => err,
        Ok(report) if report.error_count == 0 => {
            record_or_panic(format!(
                "[{tag}] ACCEPTED with 0 errors (expected rejection)"
            ));
            return;
        }
        Ok(report) => report.diagnostics.join("\n"),
    };
    if !expected_any.is_empty() {
        let lower = err.to_ascii_lowercase();
        if !expected_any
            .iter()
            .any(|needle| lower.contains(&needle.to_ascii_lowercase()))
        {
            record_or_panic(format!(
                "[{tag}] rejected, but did not match {expected_any:?}: {err}"
            ));
        }
    }
}

fn assert_rejects_two_package(tag: &str, base_lib: &str, app_main: &str, expected_any: &[&str]) {
    let (_case, app_dir) = make_two_package_case(tag, base_lib, app_main);
    let err = match check_entry(&app_dir) {
        Err(err) => err,
        Ok(report) if report.error_count == 0 => {
            record_or_panic(format!(
                "[{tag}] ACCEPTED with 0 errors (expected rejection)"
            ));
            return;
        }
        Ok(report) => report.diagnostics.join("\n"),
    };
    if !expected_any.is_empty() {
        let lower = err.to_ascii_lowercase();
        if !expected_any
            .iter()
            .any(|needle| lower.contains(&needle.to_ascii_lowercase()))
        {
            record_or_panic(format!(
                "[{tag}] rejected, but did not match {expected_any:?}: {err}"
            ));
        }
    }
}

/// Build `source` natively via `build_path_fcu`, execute the ELF binary, and assert exit code 0.
fn build_and_run_ok(tag: &str, source: &str) -> Output {
    build_and_run_at(tag, source, OptimizationLevel::O0)
}

fn build_and_run_at(tag: &str, source: &str, opt_level: OptimizationLevel) -> Output {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", source);
    let exe = case.root.join("prog_bin");
    let _report = build_path_fcu(
        &entry,
        &sysroot_dir(),
        shared_cache_dir(),
        &exe,
        FcuBuildOptions {
            opt_level,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    )
    .unwrap_or_else(|err| {
        panic!("[{tag}] build_path_fcu failed:\n{err}\n--- source ---\n{source}")
    });

    let out = Command::new(&exe)
        .current_dir(&case.root)
        .output()
        .unwrap_or_else(|e| panic!("[{tag}] failed to execute native binary: {e}"));
    assert!(
        out.status.success(),
        "[{tag}] native binary exited with {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

#[test]
fn foreign_abi_rejects_effect_evidence_before_erasure() {
    assert_rejects_semantic(
        "foreign_effect_row",
        r#"
effect sample() -> i32;
^attrs.abi(.c)
pub fn exported() -> #sample i32 { sample()# }
fn main() -> i32 { exported()# { sample() => 13i32, } }
"#,
        &["requires an empty effect row"],
    );
    assert_rejects_semantic(
        "foreign_effect_type",
        r#"
effect sample() -> i32;
pub fn install(f: ^attrs.abi(.c) fn() -> #sample i32) {}
fn main() -> i32 { 0i32 }
"#,
        &["requires an empty effect row"],
    );
    build_and_run_ok(
        "foreign_handled_row",
        r#"
effect sample() -> i32;
fn inner() -> #sample i32 { sample()# }
^attrs.abi(.c)
pub fn exported(x: i32) -> i32 {
    inner()# { sample() => x, }
}
fn main() -> i32 { exported(13i32) - 13i32 }
"#,
    );
}

/// Create a two-package workspace (`base` + `app` depending on `base` and `std`)
/// and return the path to `app/` for `check_path_fcu`.
fn make_two_package_case(tag: &str, base_lib: &str, app_main: &str) -> (TempCase, PathBuf) {
    let case = TempCase::new(tag);
    case.write(
        "base/package.fl",
        r#"pub const PACKAGE = {
    namespace: "test.parity",
    name: "base",
    version: "0.1.0",
    entry: "src/lib.fl",
    implicit_prelude: false,
    dependencies: {
        std: {
            namespace: "lang.flurry",
        },
    },
}
"#,
    );
    case.write("base/src/lib.fl", base_lib);
    case.write(
        "app/package.fl",
        r#"pub const PACKAGE = {
    namespace: "test.parity",
    name: "app",
    version: "0.1.0",
    entry: "src/main.fl",
    implicit_prelude: false,
    dependencies: {
        std: {
            namespace: "lang.flurry",
        },
        base: {
            namespace: "test.parity",
            version: "^0.1.0",
            path: "../base",
        },
    },
}
"#,
    );
    case.write("app/src/main.fl", app_main);
    let app_dir = case.root.join("app");
    (case, app_dir)
}

// =============================================================================
// PILLAR 1: Type Input & Clause Execution Order / Dependent Defaults /
//           Occurrence Typing (`inline if T is`, `inline when`, post-loop)
// =============================================================================

#[test]
fn pillar1_clause_order_dependent_defaults_and_occurrence_typing_positive_native() {
    let source = r#"
use std.prelude.*;

-- 1. Clause & type input source evaluation order + snapshot preservation + early return
comptime fn Byte() -> Type { u8 }

comptime fn count_items() -> Integer
where
    T,
    ...values: meta.List<T>,
{
    values.len()
}

comptime fn first_item() -> T
where
    T,
    ...values: meta.List<T>,
{
    values[0]
}

comptime fn check_clause_order() -> bool {
    var trace: Integer = 0;
    let size = count_items<
        .values = do { trace = trace * 10 + 1; [1, 255] },
        do { trace = trace * 10 + 2; Byte() }
    >();

    var byte: u8 = 7;
    let snap = first_item<
        .values = [byte],
        do { byte = 9; Byte() }
    >();

    size == 2 and trace == 12 and snap == 7 and byte == 9
}

comptime fn check_clause_early_return() -> bool {
    var ran_after = false;
    let _unused = count_items<
        .values = do { return true; [1, 255] },
        do { ran_after = true; Byte() }
    >();
    not ran_after and false
}

-- 2. Dependent default arguments using `inline if` and `inline when`
fn default_inline_if(
    comptime .mode: bool = true,
    value: bool,
    .next: bool = inline if mode { not value } else { value },
) -> bool {
    next
}

fn default_inline_when(
    comptime .mode: bool = true,
    value: bool,
    .next: bool = inline when { mode => not value, else => value },
) -> bool {
    next
}

-- 3. Occurrence typing (`inline if T is do { ... }` + fallthrough negation + post-loop)
fn sum_u32_pair(pair: Tuple<u32, u32>) -> u32 {
    let (left, right) = pair;
    left + right
}

fn first_u32_element(arr: Array<u32, n>) -> u32
where
    n: usize,
{
    arr[0usize].*
}

fn inspect_container(value: T) -> u32 where T {
    inline if T is do {
        Array<'u32, length> => first_u32_element(value) + length.as(u32),
        Tuple<'u32, 'u32> => sum_u32_pair(value),
        'u32 => value,
        _ => 0u32,
    }
}

fn requires_not_pair(x: T) -> u32
where
    T,
    requires T != Tuple<u32, u32>,
{
    99u32
}

fn classify_negated(value: T) -> u32 where T {
    inline if T is do {
        Tuple<'u32, 'u32> => 1u32,
        _ => requires_not_pair(value),
    }
}

comptime fn require_bool_type(comptime T: Type) -> bool
where
    requires T == bool,
{
    T == bool
}

comptime fn ensure_bool_post_loop(comptime T: Type) -> bool {
    while not (T == bool) {
        return false;
    }
    require_bool_type(T)
}

const CLAUSE_ORDER_OK: bool = check_clause_order();
const EARLY_RETURN_OK: bool = check_clause_early_return();
const POST_LOOP_OK: bool = ensure_bool_post_loop(bool) and not ensure_bool_post_loop(u8);

pub fn main() -> i32 {
    if not CLAUSE_ORDER_OK or not EARLY_RETURN_OK or not POST_LOOP_OK {
        return 1i32;
    }

    if not default_inline_if(false) or default_inline_if(false, .mode = false) {
        return 2i32;
    }
    if not default_inline_when(false) or default_inline_when(false, .mode = false) {
        return 3i32;
    }

    let arr: Array<u32, 4> = [10u32, 20u32, 30u32, 40u32];
    let pair: Tuple<u32, u32> = (15u32, 27u32);
    if inspect_container(arr) != 14u32 {
        return 4i32;
    }
    if inspect_container(pair) != 42u32 {
        return 5i32;
    }
    if inspect_container(7u32) != 7u32 or inspect_container(true) != 0u32 {
        return 6i32;
    }
    if classify_negated(pair) != 1u32 or classify_negated(true) != 99u32 {
        return 7i32;
    }

    0i32
}
"#;
    build_and_run_ok("pillar1_pos", source);
}

#[test]
fn pillar1_clause_order_defaults_and_occurrence_typing_rejections() {
    with_reject_batch("pillar1", || {
        // 1. Contextual literal out of range for computed type `u8` (`256` does not fit `u8`).
        assert_rejects_semantic(
            "p1_bad_contextual_literal",
            r#"
comptime fn Byte() -> Type { u8 }
comptime fn count() -> Integer where T, ...values: meta.List<T> { values.len() }
const BAD: Integer = count<.values = [1, 256], Byte()>();
pub fn main() -> i32 { 0i32 }
"#,
            &["mismatch", "range", "u8", "256", "comptime"],
        );

        // 2. Pending type input domain conflict (`first: T` gets `bool`, `second: T` gets `u8`).
        assert_rejects_semantic(
            "p1_pending_domain_conflict",
            r#"
comptime fn Domain() -> Type { assumes false; u8 }
comptime fn consume() -> bool where T, first: T, second: T { true }
comptime fn unused(byte: u8) -> bool { consume<Domain(), true, byte>() }
pub fn main() -> i32 { 0i32 }
"#,
            &["substitution", "mismatch", "conflict", "unify"],
        );

        // 3. Occurrence typing facts MUST NOT leak into fallback `_ =>` arm.
        assert_rejects_semantic(
            "p1_occ_no_leak_fallback",
            r#"
fn sum_u32_pair(pair: Tuple<u32, u32>) -> u32 {
    let (l, r) = pair;
    l + r
}
fn bad_fallback(value: T) -> u32 where T {
    inline if T is do {
        Tuple<'u32, 'u32> => sum_u32_pair(value),
        _ => sum_u32_pair(value),
    }
}
pub fn main() -> i32 { 0i32 }
"#,
            &["mismatch", "Tuple", "E6002"],
        );

        // 4. Runtime (non-comptime) selector in `inline when` must be rejected.
        assert_rejects_semantic(
            "p1_inline_when_runtime_cond",
            r#"
fn bad(flag: bool) -> bool {
    inline when {
        flag => true,
        else => false,
    }
}
pub fn main() -> i32 { 0i32 }
"#,
            &["comptime", "inline", "stage", "phase"],
        );

        // 5. Runtime selector in default argument's `inline if` must be rejected.
        assert_rejects_semantic(
            "p1_default_runtime_selector",
            r#"
fn take(.mode: bool = true, value: bool, .next: bool = inline if mode { not value } else { value }) -> bool {
    next
}
pub fn main() -> i32 { 0i32 }
"#,
            &["comptime", "inline", "stage", "phase"],
        );

        // 6. Non-final `else` in `inline when` must be rejected.
        assert_rejects_any(
            "p1_inline_when_nonfinal_else",
            r#"
fn bad() -> bool {
    inline when {
        else => true,
        true => false,
    }
}
pub fn main() -> i32 { 0i32 }
"#,
            &["else", "last", "final", "when"],
        );
    });
}

// =============================================================================
// PILLAR 2: CMTT / Multi-Stage `quote`, `BodyFragment`, and `splice`
// =============================================================================

#[test]
fn pillar2_cmtt_quote_body_fragment_and_splice_positive_native() {
    let source = r#"
use std.prelude.*;

-- 1. Contextual expression code quoting, multi-stage composition, and hygiene
comptime fn affine_expr(scale: i64, bias: i64) -> <x: i64, y: i64 |- i64> {
    '(do {
        let tmp = x * scale;
        tmp + y + bias
    })
}

comptime fn compose_plus_one(inner: <x: i64, y: i64 |- i64>) -> <a: i64, b: i64 |- i64> {
    let stage1 = '(do {
        let tmp = ~[x = a, y = b]<inner>;
        tmp
    });
    '(do {
        let left = ~[a = a, b = b]<stage1>;
        left + 1i64
    })
}

-- 2. Contextual pattern code quoting + guards
comptime fn guarded_pair(min_val: u32) -> <Tuple<bool, u32> -| flag: bool, n: u32> {
    '<(flag, n if n >= min_val)>
}

-- 3. Quoted runtime pointer operations remain legal inside runtime code fragments
comptime fn quoted_ptr_update() -> <|- i32> {
    '(do {
        var cell: i32 = 40i32;
        cell.ref.* = cell + 2i32;
        cell
    })
}

-- 4. Error-qualified contextual code type parses & elaborates cleanly
pub enum ParseErr {
    UnexpectedEof,
}

pub typealias ParserCode = !ParseErr < input: str |- !ParseErr i32 >;

pub comptime fn make_parser_code(ok: bool) -> !ParseErr < input: str |- !ParseErr i32 > {
    if ok {
        '(if input.len() > 0usize { 1i32 } else { error ParseErr.UnexpectedEof })
    } else {
        error ParseErr.UnexpectedEof
    }
}

pub fn main() -> i32 {
    const AFFINE_CODE = affine_expr(3i64, 1i64);
    const COMPOSED_CODE = compose_plus_one(AFFINE_CODE);
    const PAIR_PAT: <Tuple<bool, u32> -| flag: bool, n: u32> = guarded_pair(10u32);

    -- Hygienic splice: local `tmp` must not clash with `tmp` inside the quoted BodyFragment!
    let tmp: i64 = 1000i64;
    let x1: i64 = 5i64;
    let y1: i64 = 2i64;
    let a1: i64 = 4i64;
    let b1: i64 = 2i64;
    let r1 = ~[x = x1, y = y1]<AFFINE_CODE>; -- 5*3 + 2 + 1 = 18
    let r2 = ~[a = a1, b = b1]<COMPOSED_CODE>; -- (4*3+2+1) + 1 = 16
    if tmp != 1000i64 or r1 != 18i64 or r2 != 16i64 {
        return 1i32;
    }

    let ok_match = (true, 15u32) match {
        ~<PAIR_PAT> => flag and n == 15u32,
        _ => false,
    };
    let rejected_match = (true, 5u32) match {
        ~<PAIR_PAT> => false,
        _ => true,
    };
    if not ok_match or not rejected_match {
        return 2i32;
    }

    let ptr_val = ~<quoted_ptr_update()>;
    if ptr_val != 42i32 {
        return 3i32;
    }

    0i32
}
"#;
    build_and_run_ok("pillar2_pos", source);
}

#[test]
fn pillar2_cmtt_phase_boundaries_and_context_rejections() {
    with_reject_batch("pillar2", || {
        // 1. Comptime-only storage (`Type`, `Integer`, `meta.Object`, `comptime fn`) cannot cross
        //    into runtime code interfaces, even when wrapped inside a `newtype` or `struct`.
        for (tag, underlying) in [
            ("p2_hidden_type", "Type"),
            ("p2_hidden_int", "Integer"),
            ("p2_hidden_obj", "meta.Object"),
            ("p2_hidden_ctfn", "comptime fn() -> bool"),
        ] {
            let src = format!(
                r#"
newtype Hidden = {underlying};
comptime fn bad(code: <|- Hidden>) -> <|- Hidden> {{ code }}
pub fn main() -> i32 {{ 0i32 }}
"#
            );
            assert_rejects_semantic(tag, &src, &["runtime", "comptime", "phase", "interface"]);
        }

        // 2. Comptime-only storage inside a struct in a pattern code interface must be rejected.
        assert_rejects_semantic(
            "p2_hidden_struct_pat",
            r#"
struct Hidden { ty: Type }
comptime fn bad(code: <Hidden -| value: Hidden>) -> <Hidden -| value: Hidden> { code }
pub fn main() -> i32 { 0i32 }
"#,
            &["runtime", "comptime", "phase", "interface"],
        );

        // 3. Mismatched context variable name in splice `~[wrong = a]<code>` must be rejected.
        assert_rejects_semantic(
            "p2_bad_splice_binding",
            r#"
comptime fn make() -> <x: i32 |- i32> { '(x + 1i32) }
pub fn main() -> i32 {
    const c = make();
    let v: i32 = 1i32;
    ~[wrong = v]<c>
}
"#,
            &["context", "binding", "x", "wrong", "splice"],
        );

        // 4. Mismatched pattern output binder name in code type annotation must be rejected.
        assert_rejects_semantic(
            "p2_bad_pattern_output_name",
            r#"
comptime fn make_pat() -> <bool -| value: bool> { '<value> }
pub fn main() -> i32 {
    const p: <bool -| other: bool> = make_pat();
    let _ = p;
    0i32
}
"#,
            &["mismatch", "other", "value", "pattern", "output"],
        );
    });
}

// =============================================================================
// PILLAR 3: Attributes, `derive`, `meta` Reflection & Synthesis
// =============================================================================

#[test]
fn pillar3_attributes_derive_and_meta_reflection_positive_native() {
    let source = r#"
use std.prelude.*;

-- 1. Default derivation strategies (non-parametric and parametric) + builtin derive
trait Flag {
    fn value() -> u64;
}

^attrs.derivation.default
derive fn flag_default for Flag {
    fn value() -> u64 {
        41u64
    }
}

struct Subject {}
derive Flag for Subject;

trait FormatLabel where format: Symbol {
    fn label() -> u64;
}

^attrs.derivation.default
derive fn label_text for FormatLabel<.text> {
    fn label() -> u64 {
        10u64
    }
}

^attrs.derivation.default
derive fn label_json for FormatLabel<.json> {
    fn label() -> u64 {
        20u64
    }
}

struct Tagged {}
derive FormatLabel<.text> for Tagged;
derive FormatLabel<.json> for Tagged;

struct Point {
    x: i32,
    y: i32,
}
derive Clone, Copy, Eq for Point;

-- 2. Packed struct layout + metadata + open Tier-2 domain attributes
^attrs.metadata({ version: 2, author: .luna })
^{ custom_domain_tag: "v1" }
^attrs.packed.byte
struct PackedPair {
    a: u8,
    b: u64,
}
derive Clone, Copy for PackedPair;

struct PlainPair {
    a: u8,
    b: u64,
}

comptime fn check_reflection() -> bool {
    let attrs_obj = PackedPair'attribute;
    let packed_ok = PackedPair.is_packed()
        and not PlainPair.is_packed()
        and (PackedPair.packed_mode() matches .byte?)
        and (PlainPair.packed_mode() matches null);
    let meta_ok = attrs_obj.get(.__flurry_metadata, meta.Object) match {
        m? => (m.get(.version, Integer) matches 2?)
            and (m.get(.author, Symbol) matches .luna?),
        null => false,
    };
    let domain_ok = attrs_obj.get(.custom_domain_tag, str) match {
        s? => s == "v1",
        null => false,
    };

    let empty: meta.Object = {};
    let left: meta.Object = { a: 1, b: "old" };
    let right: meta.Object = { b: true, c: .done };
    let merged = left.merged(right);
    let obj_ok = empty.is_empty()
        and left.has_key(.a)
        and not left.has_key(.missing)
        and left.keys().len() == 2
        and (merged.get(.a, Integer) matches 1?)
        and (merged.get(.b, bool) matches true?)
        and (merged.get(.c, Symbol) matches .done?);

    let sym: Symbol = .hello;
    let sym_ok = sym.byte_length() == 5
        and (sym.byte(0) match { v? => v == 104, null => false })
        and (sym.byte(5) matches null);

    packed_ok and meta_ok and domain_ok and obj_ok and sym_ok
}

const REFLECTION_OK: bool = check_reflection();

pub fn main() -> i32 {
    if not REFLECTION_OK {
        return 1i32;
    }

    if Subject.as(Flag).value() != 41u64
        or Tagged.as(FormatLabel<.text>).label() != 10u64
        or Tagged.as(FormatLabel<.json>).label() != 20u64
    {
        return 2i32;
    }

    let p1 = Point { x: 3i32, y: 4i32 };
    let p2 = p1.as(Clone).clone();
    if not p1.as(Eq).eq(p2.ref) {
        return 3i32;
    }

    var pp = PackedPair { a: 7u8, b: 0x1122334455667788u64 };
    pp.b = pp.b + 1u64;
    let ptr: *PackedPair = pp.ref;
    ptr.b.* = ptr.b.* + 2u64;

    if Type.size_of(PackedPair) != 9usize
        or Type.align_of(PackedPair) != 1usize
        or Type.size_of(PlainPair) != 16usize
        or Type.align_of(PlainPair) != 8usize
        or pp.a != 7u8
        or pp.b != 0x112233445566778Bu64
    {
        return 4i32;
    }

    0i32
}
"#;
    build_and_run_ok("pillar3_pos", source);
}

#[test]
fn pillar3_attributes_derive_and_meta_reflection_rejections() {
    with_reject_batch("pillar3", || {
        // 1. Taking an aligned pointer to a field of a packed struct must be rejected.
        assert_rejects_semantic(
            "p3_packed_aligned_field_ptr",
            r#"
^attrs.packed.byte
struct PackedPair { a: u8, b: u64 }
fn bad(p: *PackedPair) -> *u64 { p.b }
pub fn main() -> i32 { 0i32 }
"#,
            &["packed", "aligned", "pointer"],
        );

        // 2. `^attrs.packed.byte` on wrong target (a function) must be rejected.
        assert_rejects_semantic(
            "p3_packed_wrong_target",
            r#"
^attrs.packed.byte
fn bad() -> bool { true }
pub fn main() -> i32 { 0i32 }
"#,
            &["packed", "struct"],
        );

        // 3. Unknown reserved `__flurry_*` attribute key must be rejected.
        assert_rejects_semantic(
            "p3_unknown_reserved_attr",
            r#"
^{ __flurry_unknown_key: true }
struct Bad { x: u8 }
pub fn main() -> i32 { 0i32 }
"#,
            &["__flurry_unknown_key", "attribute"],
        );

        // 4. `^attrs.compilation.pipeline` on runtime `fn` must be rejected.
        assert_rejects_semantic(
            "p3_pipeline_runtime_fn",
            r#"
^attrs.compilation.pipeline
fn not_comptime() -> i32 { 1i32 }
pub fn main() -> i32 { 0i32 }
"#,
            &["pipeline", "comptime"],
        );

        // 5. Attribute reflection cycle must be rejected.
        assert_rejects_semantic(
            "p3_attr_cycle",
            r#"
^attrs.metadata(SelfRef'attribute)
struct SelfRef {}
const BAD: bool = SelfRef'attribute.is_empty();
pub fn main() -> i32 { 0i32 }
"#,
            &["cycle", "SelfRef", "attribute"],
        );

        // 6. Unmatched parametric default derivation must be rejected.
        assert_rejects_semantic(
            "p3_unmatched_parametric_derive",
            r#"
trait FormatLabel where format: Symbol { fn label() -> u64; }
^attrs.derivation.default
derive fn label_text for FormatLabel<.text> { fn label() -> u64 { 10u64 } }
struct Tagged {}
derive FormatLabel<.xml> for Tagged;
pub fn main() -> i32 { 0i32 }
"#,
            &["derivation", "default", "strategy", "FormatLabel"],
        );

        // 7. Ambiguous default derivation strategies must be rejected.
        assert_rejects_semantic(
            "p3_ambiguous_default_derive",
            r#"
trait Flag { fn value() -> u64; }
^attrs.derivation.default
derive fn first for Flag { fn value() -> u64 { 1u64 } }
^attrs.derivation.default
derive fn second for Flag { fn value() -> u64 { 2u64 } }
struct Subject {}
derive Flag for Subject;
pub fn main() -> i32 { 0i32 }
"#,
            &["ambiguous", "derivation", "strategy"],
        );

        // 8. Cross-package orphan default derivation strategy must be rejected.
        assert_rejects_two_package(
            "p3_orphan_default_derive",
            "pub trait ForeignFlag { fn val() -> u32; }\n",
            r#"
use base.ForeignFlag;
^attrs.derivation.default
derive fn bad_orphan for ForeignFlag { fn val() -> u32 { 1u32 } }
struct Subject {}
derive ForeignFlag for Subject;
pub fn main() -> i32 { 0i32 }
"#,
            &["orphan", "local trait", "default derivation"],
        );
    });
}

#[test]
fn derived_type_equations_use_each_strategy_call_frame() {
    build_and_run_ok(
        "derived_assoc_arguments",
        r#"
trait Decode {
    assoc Decoder: Type;
}
struct Policy
where T: Type, strict: bool, limit: usize
{}
derive fn policy(.strict: bool = false, .limit: usize = 8usize) for Decode {
    assoc Decoder: Type = Policy<Self, strict, limit>;
}
struct Defaulted {}
struct Named {}
struct Strict {}
derive Decode.use(policy()) for Defaulted;
derive Decode.use(policy(.limit = 12usize)) for Named;
derive Decode.use(policy(.limit = 5usize, .strict = true)) for Strict;

trait Inspect {
    fn limit() -> usize;
}
impl Inspect for Policy<T, strict, n>
where T: Type, strict: bool, n: usize
{
    fn limit() -> usize {
        inline if strict { n + 20usize } else { n }
    }
}
fn read_limit() -> usize where D :- Inspect {
    D.as(Inspect).limit()
}
fn observe() -> usize
where T :- Decode, requires T.as(Decode).Decoder :- Inspect
{
    read_limit<T.as(Decode).Decoder>()
}
pub fn main() -> i32 {
    return 1i32 while observe<Defaulted>() != 8usize;
    return 2i32 while observe<Named>() != 12usize;
    return 3i32 while observe<Strict>() != 25usize;
    0i32
}
"#,
    );
}

#[test]
fn inherited_type_equations_use_self_only_without_an_override() {
    build_and_run_ok(
        "inherited_assoc_self",
        r#"
trait Decode { assoc Decoder: Type = Self; }
trait Inspect { fn limit() -> usize; }

struct Plain {}
struct Custom {}
struct Override {}

impl Decode for Plain {}
impl Decode for Custom { assoc Decoder: Type = Override; }
impl Inspect for Plain { fn limit() -> usize { 3usize } }
impl Inspect for Override { fn limit() -> usize { 7usize } }

fn read_limit() -> usize where D :- Inspect {
    D.as(Inspect).limit()
}
fn observe() -> usize
where T :- Decode, requires T.as(Decode).Decoder :- Inspect
{
    read_limit<T.as(Decode).Decoder>()
}
pub fn main() -> i32 {
    return 1i32 while observe<Plain>() != 3usize;
    return 2i32 while observe<Custom>() != 7usize;
    0i32
}
"#,
    );
}

#[test]
fn derived_type_equations_reject_misbound_arguments() {
    for (tag, call, expected) in [
        (
            "repeated",
            "policy(.limit = 4usize, .limit = 5usize)",
            "duplicate argument",
        ),
        (
            "unknown",
            "policy(.limti = 7usize)",
            "unknown named parameter",
        ),
        (
            "positional",
            "policy(3usize)",
            "too many positional arguments",
        ),
    ] {
        let source = format!(
            r#"
trait Decode {{ assoc Decoder: Type; }}
struct Policy where limit: usize {{}}
derive fn policy(.limit: usize = 8usize) for Decode {{
    assoc Decoder: Type = Policy<limit>;
}}
struct Item {{}}
derive Decode.use({call}) for Item;
pub fn main() -> i32 {{ 0i32 }}
"#
        );
        assert_rejects_semantic(&format!("derived_assoc_{tag}"), &source, &[expected]);
    }
}

// =============================================================================
// PILLAR 4: Affine `Once` Resources, Moves, LIFO Drops, Use-After-Move
// =============================================================================

#[test]
fn pillar4_affine_once_moves_and_lifo_drops_positive_native() {
    let source = r#"
use std.prelude.*;
use std.os.linux;

struct TraceDrop {
    id: u32,
}

impl Drop for TraceDrop {
    fn drop(*self) {
        let id = self.id.*;
        if id == 1u32 {
            let _ = linux.write_str(2, "drop:1\n", 0);
        } else if id == 2u32 {
            let _ = linux.write_str(2, "drop:2\n", 0);
        } else if id == 3u32 {
            let _ = linux.write_str(2, "drop:3\n", 0);
        } else if id == 4u32 {
            let _ = linux.write_str(2, "drop:4\n", 0);
        }
    }
}

fn require_once(v: T) -> T where T :- Once {
    v
}

fn consume(t: TraceDrop) -> u32 {
    t.id
}

fn early_return_lifo(flag: bool) -> u32 {
    let d1 = TraceDrop { id: 1u32 };
    let d2 = TraceDrop { id: 2u32 };
    if flag {
        let d3 = TraceDrop { id: 3u32 };
        let _ = d3.id;
        return 77u32;
    }
    let _ = d1.id;
    let _ = d2.id;
    0u32
}

struct CopyVal {
    x: u32,
}
derive Clone, Copy for CopyVal;

pub fn main() -> i32 {
    -- Early return drops d3, then d2, then d1 (strict LIFO!)
    if early_return_lifo(true) != 77u32 {
        return 1i32;
    }

    -- Re-initializing a moved var and checking `val'type` does NOT consume Once ownership
    var tok = TraceDrop { id: 4u32 };
    const TOK_TY = tok'type;
    let moved = require_once(tok);
    let moved_id = consume(moved);
    if moved_id != 4u32 or TOK_TY != TraceDrop {
        return 2i32;
    }

    -- Copy struct duplicates without moving
    let c = CopyVal { x: 9u32 };
    let c1 = c;
    let c2 = c;
    if c1.x + c2.x != 18u32 {
        return 3i32;
    }

    0i32
}
"#;
    let out = build_and_run_ok("pillar4_pos", source);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        stderr, "drop:3\ndrop:2\ndrop:1\ndrop:4\n",
        "[pillar4_pos] expected strict LIFO drop sequence"
    );
}

#[test]
fn pillar4_affine_once_use_after_move_and_lifetime_rejections() {
    with_reject_batch("pillar4", || {
        // 1. Direct use-after-move of affine (`Once`) struct.
        assert_rejects_semantic(
            "p4_use_after_move",
            r#"
struct Token { id: u32 }
fn consume(t: Token) {}
fn bad() {
    let t = Token { id: 1u32 };
    consume(t);
    consume(t);
}
pub fn main() -> i32 { 0i32 }
"#,
            &["move", "unavailable", "consumed", "use"],
        );

        // 2. Conditional use-after-move (moved in one branch of `if`, read after `if`).
        assert_rejects_semantic(
            "p4_conditional_use_after_move",
            r#"
struct Token { id: u32 }
fn consume(t: Token) {}
fn bad(flag: bool) {
    let t = Token { id: 1u32 };
    if flag {
        consume(t);
    }
    consume(t);
}
pub fn main() -> i32 { 0i32 }
"#,
            &["move", "unavailable", "consumed", "use"],
        );

        // 3. Moving an outer affine binding inside a `while` loop must be rejected.
        assert_rejects_semantic(
            "p4_loop_use_after_move",
            r#"
struct Token { id: u32 }
fn consume(t: Token) {}
fn bad(n: u32) {
    let t = Token { id: 1u32 };
    var i: u32 = 0u32;
    while i < n {
        consume(t);
        i = i + 1u32;
    }
}
pub fn main() -> i32 { 0i32 }
"#,
            &["move", "unavailable", "loop", "consumed"],
        );

        // 4. `Copy` and `Drop` are mutually exclusive.
        assert_rejects_semantic(
            "p4_copy_and_drop_conflict",
            r#"
struct Both { x: u32 }
impl Copy for Both {}
impl Drop for Both { fn drop(*self) {} }
pub fn main() -> i32 { 0i32 }
"#,
            &["Copy", "Drop"],
        );

        // 5. Dereferencing a pointer to a moved local must be rejected.
        assert_rejects_semantic(
            "p4_ptr_after_move",
            r#"
struct Cell { flag: bool }
fn bad() -> bool {
    let cell = Cell { flag: true };
    let p = cell.ref;
    let moved = cell;
    let _ = moved;
    p.flag.*
}
pub fn main() -> i32 { 0i32 }
"#,
            &[
                "move",
                "dead",
                "invalid",
                "lifetime",
                "E73",
                "borrow",
                "unavailable",
            ],
        );

        // 6. Dereferencing `*Token` to move out a non-`Copy` value must be rejected.
        assert_rejects_semantic(
            "p4_deref_non_copy",
            r#"
struct Token { id: u32 }
fn bad(p: *Token) -> Token { p.* }
pub fn main() -> i32 { 0i32 }
"#,
            &["Copy", "pointer", "move"],
        );
    });
}

// =============================================================================
// PILLAR 5: Memory Effects (`outcomes`, `read`/`write`, `&r T`, `separated`,
//           Escaping Reference & Invalidation Rejection)
// =============================================================================

#[test]
fn pillar5_memory_effects_reachability_and_separated_positive_native() {
    let source = r#"
use std.prelude.*;
use std.collections.Vec;
use std.mem.AllocErr;
use std.string.String;

struct Counters {
    left: i32,
    right: i32,

    pub fn clear_right(*self)
    where outcomes write(self.right)
    {
        self.right.* = 0i32;
    }
}

fn preserve_left(counters: *Counters) -> i32 {
    let left = counters.left;
    counters.clear_right();
    left.*
}

static var total: i32 = 10i32;

pub fn bump_total() -> i32
where outcomes read(total'cell) and write(total'cell)
{
    unsafe {
        total += 5i32;
        total
    }
}

pub fn set_if_zero(target: *i32, value: i32)
where outcomes modify(target)
{
    if target.* == 0i32 {
        target.* = value;
    }
}

pub fn conditional_contract(target: *i32, flag: bool) -> i32
where outcomes
    case:fast flag => read(target),
    case:slow else => modify(target)
{
    if flag {
        target.*
    } else {
        target.* = target.* + 1i32;
        target.*
    }
}

struct PointerBox {
    pointer: *i32,

    pub fn pointer_value(*self) -> &self.pointer.* *i32
    where outcomes read(self.pointer)
    {
        self.pointer.*
    }
}

pub fn longer(a: str, b: str) -> &a &b str {
    if a.len() > b.len() { a } else { b }
}

pub fn longer_grouped(a: str, b: str) -> &(a, b) str {
    if a.len() > b.len() { a } else { b }
}

pub fn local_reach(a: *i32) -> &a *i32 {
    let p: &a *i32 = a;
    p
}

pub fn disjoint_add(a: *i32, b: *i32) -> i32
where
    requires:disjoint separated(a, b),
    outcomes read(a, b) and write(a)
{
    a.* = a.* + b.*;
    a.*
}

pub trait Reader {
    spec fn read_view(*self) -> MemoryView;
    fn peek(*self) -> i32
    where outcomes read(self.read_view());
}

struct BoxedInt {
    value: i32,
}

impl Reader for BoxedInt {
    spec fn read_view(*self) -> MemoryView {
        self.value
    }

    fn peek(*self) -> i32
    where outcomes read(self.read_view())
    {
        self.value.*
    }
}

fn heap_view_checks() -> !AllocErr usize {
    var text = String.from_str("hello")!;
    let view = text.ref.as_str();
    let moved = text;
    let len1 = view.len();
    let _ = moved;

    var grown = String.from_str("hi")!;
    grown.ref.push_str(" there")!;
    let len2 = grown.ref.as_str().len();

    var nums = Vec<i32>.with_capacity(4usize)!;
    nums.ref.push(1i32)!;
    nums.ref.push(2i32)!;
    let len3 = nums.ref.as_slice().len();

    len1 + len2 + len3
}

pub fn main() -> i32 {
    var c = Counters { left: 7i32, right: 3i32 };
    let r1 = preserve_left(c.ref);
    let r2 = bump_total();

    var z = 0i32;
    set_if_zero(z.ref, 4i32);
    let r_cond1 = conditional_contract(z.ref, true);
    let r_cond2 = conditional_contract(z.ref, false);

    let num = 6i32;
    let holder = PointerBox { pointer: num.ref };
    let r3 = holder.ref.pointer_value().*;
    let r4 = local_reach(num.ref).*;

    let s1 = longer("ab", "wxyz").len();
    let s2 = longer_grouped("hello", "no").len();

    var a = 10i32;
    var b = 20i32;
    let r5 = disjoint_add(a.ref, b.ref);

    let bi = BoxedInt { value: 8i32 };
    let r6 = bi.ref.as(Reader).peek();

    let heap_sum = heap_view_checks()! { _ => return 99i32 };

    if r1 == 7i32
        and r2 == 15i32
        and r_cond1 == 4i32
        and r_cond2 == 5i32
        and r3 == 6i32
        and r4 == 6i32
        and s1 == 4usize
        and s2 == 5usize
        and r5 == 30i32
        and r6 == 8i32
        and heap_sum == 15usize
    {
        0i32
    } else {
        1i32
    }
}
"#;
    build_and_run_ok("pillar5_pos", source);
}

#[test]
fn byte_offset_reads_preserve_the_declared_pointer_origin() {
    build_and_run_ok(
        "read_offset",
        r#"
pub spec fn origin(p: *u8) -> &p *u8 { p }

pub fn first(p: *u8) -> u8
where outcomes read(origin(p)'refcell(0usize))
{
    p.*
}

pub unsafe fn fetch(p: *u8) -> u8
where outcomes read(p'refcell(0usize..3usize))
{
    let q = builtin.mem.padding_add(p, 1usize);
    let a = builtin.mem.read_padding(q, 0usize, u8);
    if first(q) != a { return 0u8; }
    let b = p.read_padding(2usize, u8, .aligned = false);
    a + b
}

pub fn main() -> i32 {
    let bytes = "ABC";
    if unsafe { fetch(bytes.ptr()) } != 133u8 { return 1; }
    0
}
"#,
    );
    assert_rejects_semantic(
        "missing_read_offset",
        r#"
pub unsafe fn omitted(p: *u8) -> u8
where outcomes empty_effect()
{
    p.read_padding(0usize, u8)
}

pub fn main() -> i32 { unsafe { omitted("a".ptr()) }.as(i32) }
"#,
        &["E7301"],
    );
}

#[test]
fn pillar5_memory_effects_reachability_and_escaping_ref_rejections() {
    with_reject_batch("pillar5", || {
        // 1. E7301: write under read-only outcomes.
        assert_rejects_semantic(
            "p5_e7301_write_under_read",
            r#"
pub fn wrong_read_only(target: *i32)
where outcomes read(target)
{
    target.* = 0i32;
}
pub fn main() -> i32 { 0i32 }
"#,
            &["E7301", "footprint", "outcomes", "write"],
        );

        // 2. E7301: implicit Drop calling `system()` inside `outcomes empty_effect()`.
        assert_rejects_semantic(
            "p5_e7301_implicit_drop_system",
            r#"
struct Trace { id: u32 }
pub fn emit_trace(id: u32) where outcomes system() { let _ = id; }
impl Drop for Trace {
    fn drop(*self) where outcomes read(self) and system() {
        emit_trace(self.id.*);
    }
}
pub fn quiet_body() where outcomes empty_effect() {
    let value = Trace { id: 7u32 };
    let _ = value;
}
pub fn main() -> i32 { 0i32 }
"#,
            &["E7301", "system", "outcomes", "footprint"],
        );

        // 3. E7302: String view used after `push_str` potential reallocation.
        assert_rejects_semantic(
            "p5_e7302_string_reallocation",
            r#"
use std.mem.AllocErr;
use std.string.String;
fn bad() -> !AllocErr usize {
    var text = String.from_str("hello")!;
    let old_view = text.ref.as_str();
    text.ref.push_str(" more")!;
    old_view.len()
}
pub fn main() -> i32 { 0i32 }
"#,
            &["E7302", "invalidated", "kill", "realloc", "stale"],
        );

        // 4. E7302: Vec slice view used after `push` potential reallocation.
        assert_rejects_semantic(
            "p5_e7302_vec_reallocation",
            r#"
use std.collections.Vec;
use std.mem.AllocErr;
fn bad() -> !AllocErr usize {
    var nums = Vec<i32>.new();
    nums.ref.push(1i32)!;
    let old_slice = nums.ref.as_slice();
    nums.ref.push(2i32)!;
    old_slice.len()
}
pub fn main() -> i32 { 0i32 }
"#,
            &["E7302", "invalidated", "kill", "realloc", "stale"],
        );

        // 5. E7303: reading variant payload pointer after whole-enum overwrite.
        assert_rejects_semantic(
            "p5_e7303_enum_overwrite",
            r#"
use std.mem.AllocErr;
use std.string.String;
enum Value { num(i32), text(String) }
fn bad() -> !AllocErr i32 {
    var v = Value.num(42i32);
    let p: *i32 = v match {
        .num(n) => n.ref,
        .text(_) => return 0i32,
    };
    v = Value.text(String.from_str("hello")!);
    p.*
}
pub fn main() -> i32 { 0i32 }
"#,
            &["E7303", "enum", "overwrite", "invalidated"],
        );

        // 6. E7304: pub fn returning reference without explicit `&r` reachability.
        assert_rejects_semantic(
            "p5_e7304_missing_pub_reachability",
            r#"
pub fn longer_missing(a: str, b: str) -> str {
    if a.len() > b.len() { a } else { b }
}
pub fn main() -> i32 { 0i32 }
"#,
            &["E7304", "reachability", "&a"],
        );

        // 7. E7305: local reachability annotation mismatch.
        assert_rejects_semantic(
            "p5_e7305_local_reach_mismatch",
            r#"
pub fn bad_local_reach(a: *i32, b: *i32) -> i32 {
    let q: &a *i32 = b;
    q.*
}
pub fn main() -> i32 { 0i32 }
"#,
            &["E7305", "reachability"],
        );

        // 8. E7306: direct local address escape.
        assert_rejects_semantic(
            "p5_e7306_direct_escape",
            r#"
fn escape_address() -> *i32 {
    let local = 23i32;
    local.ref
}
pub fn main() -> i32 { 0i32 }
"#,
            &["E7306", "escape", "local"],
        );

        // 9. E7306: local address escaping through heap `Vec<*i32>`.
        assert_rejects_semantic(
            "p5_e7306_vec_escape",
            r#"
use std.collections.Vec;
use std.mem.AllocErr;
fn make_addresses() -> !AllocErr Vec<*i32> {
    var values = Vec<*i32>.new();
    let local = 23i32;
    values.ref.push(local.ref)!;
    values
}
pub fn main() -> i32 { 0i32 }
"#,
            &["E7306", "escape", "local"],
        );

        // 10. E7307: aliased call to `requires separated(a, b)`.
        assert_rejects_semantic(
            "p5_e7307_aliased_separated",
            r#"
pub fn disjoint_add(a: *i32, b: *i32) -> i32
where
    requires:disjoint separated(a, b),
    outcomes read(a, b) and write(a)
{
    a.* = a.* + b.*;
    a.*
}
fn bad_alias() -> i32 {
    var x = 10i32;
    disjoint_add(x.ref, x.ref)
}
pub fn main() -> i32 { 0i32 }
"#,
            &["E7307", "separated", "alias", "disjoint"],
        );

        // 11. E7307: unproven arbitrary pointer params passed to `requires separated(a, b)`.
        assert_rejects_semantic(
            "p5_e7307_unproven_separated",
            r#"
pub fn disjoint_add(a: *i32, b: *i32) -> i32
where
    requires:disjoint separated(a, b),
    outcomes read(a, b) and write(a)
{
    a.* = a.* + b.*;
    a.*
}
pub fn bad_unproven(p: *i32, q: *i32) -> i32 {
    disjoint_add(p, q)
}
pub fn main() -> i32 { 0i32 }
"#,
            &["E7307", "separated", "disjoint"],
        );

        // 12. Non-`AsCell` scalar without `'cell`, rvalue `'cell`, non-pointer `'refcell`,
        //     invalid `or` on `MemoryEffect`, non-`spec` impl for `spec fn`, runtime `spec fn` call.
        assert_rejects_semantic(
            "p5_scalar_without_cell",
            r#"
pub fn bad(x: i32) where outcomes read(x) {}
pub fn main() -> i32 { 0i32 }
"#,
            &["AsCell", "'cell", "MemoryView"],
        );
        assert_rejects_semantic(
            "p5_rvalue_cell",
            r#"
pub fn bad(x: i32) where outcomes read((x + 1i32)'cell) {}
pub fn main() -> i32 { 0i32 }
"#,
            &["'cell", "temporary", "place", "rvalue"],
        );
        assert_rejects_semantic(
            "p5_non_ptr_refcell",
            r#"
pub fn bad(x: i32) where outcomes read(x'refcell) {}
pub fn main() -> i32 { 0i32 }
"#,
            &["'refcell", "pointer"],
        );
        assert_rejects_semantic(
            "p5_memory_effect_or",
            r#"
pub fn bad(a: *i32, b: *i32) where outcomes read(a) or write(b) {}
pub fn main() -> i32 { 0i32 }
"#,
            &["MemoryEffect", "and", "or"],
        );
        assert_rejects_semantic(
            "p5_non_spec_impl_for_spec_trait",
            r#"
pub trait SpecOnly { spec fn eff(self) -> MemoryEffect; }
struct S {}
impl SpecOnly for S { fn eff(self) -> MemoryEffect { empty_effect() } }
pub fn main() -> i32 { 0i32 }
"#,
            &["spec"],
        );
        assert_rejects_semantic(
            "p5_runtime_spec_call",
            r#"
fn bad(a: *i32) { let _ = read(a); }
pub fn main() -> i32 { 0i32 }
"#,
            &["spec"],
        );
    });
}

// =============================================================================
// PILLAR 6: Runtime Purity (`pure fn` & P3 Finite Default Suppliers)
// =============================================================================

#[test]
fn pillar6_runtime_purity_positive_native() {
    let source = r#"
use std.prelude.*;

fn unmarked_id(v: T) -> T where T { v }

pure fn smaller(left: u8, right: u8) -> u8 {
    var result = left;
    if right < left {
        result = right;
    }
    result
}

pure fn drain(value: u8) -> u8 {
    var remaining = value;
    while remaining > 0u8 {
        remaining = remaining - 1u8;
    }
    remaining
}

pure fn even(v: u8) -> bool {
    if v == 0u8 { true } else { odd(v - 1u8) }
}

fn odd(v: u8) -> bool {
    if v == 0u8 { false } else { even(v - 1u8) }
}

pure fn invert(v: bool) -> bool {
    unmarked_id(not v)
}

fn take_default(.flag: bool = invert(false)) -> bool {
    flag
}

struct Ticket {
    flag: bool,
}

pure fn reorder(first: T, second: T, flag: bool) -> Tuple<T, T> where T {
    if flag {
        return (first, second);
    } else {
        (second, first)
    }
}

struct PureDrop {
    tag: u8,
}

impl Drop for PureDrop {
    fn drop(*self) where outcomes empty_effect() {
        var x: u8 = 0u8;
        x = 1u8;
        let _ = x;
    }
}

pure fn retire_pure(v: PureDrop) -> bool {
    let _ = v;
    true
}

pub fn main() -> i32 {
    if smaller(7u8, 3u8) != 3u8 or drain(8u8) != 0u8 {
        return 1i32;
    }
    if not even(8u8) or even(7u8) or not take_default() {
        return 2i32;
    }
    let (a, b) = reorder(Ticket { flag: true }, Ticket { flag: false }, false);
    if a.flag or not b.flag {
        return 3i32;
    }
    if not retire_pure(PureDrop { tag: 1u8 }) {
        return 4i32;
    }
    0i32
}
"#;
    build_and_run_ok("pillar6_pos", source);
}

#[test]
fn pillar6_runtime_purity_rejections() {
    with_reject_batch("pillar6", || {
        // 1. `pure fn` cannot write or read external pointers, even with `unsafe`.
        for (tag, src) in [
            (
                "p6_pure_ptr_write",
                "pure fn bad(p: *bool) -> bool { p.* = true; true }",
            ),
            ("p6_pure_ptr_read", "pure fn bad(p: *bool) -> bool { p.* }"),
            (
                "p6_pure_unsafe_write",
                "pure fn bad(p: *bool) -> bool { unsafe { p.* = true; true } }",
            ),
            (
                "p6_pure_unsafe_fn_read",
                "pure unsafe fn bad(p: *bool) -> bool { p.* }",
            ),
            (
                "p6_pure_call_callback",
                "pure fn bad(action: fn() -> bool) -> bool { action() }",
            ),
            (
                "p6_pure_call_impure",
                "fn mutate(p: *bool) -> bool { p.* = true; true }\npure fn bad(p: *bool) -> bool { mutate(p) }",
            ),
        ] {
            assert_rejects_semantic(
                tag,
                &format!("{src}\npub fn main() -> i32 {{ 0i32 }}\n"),
                &["pure", "P4", "E7301", "outcomes", "impure", "read", "write"],
            );
        }

        // 2. `pure fn` cannot discard an affine value whose `Drop` performs impure effects.
        assert_rejects_semantic(
            "p6_pure_impure_drop",
            r#"
struct Impure { flag: bool }
fn write_flag(p: *bool) { p.* = true; }
impl Drop for Impure {
    fn drop(*self) { write_flag(self.flag); }
}
pure fn bad(v: Impure) {}
pub fn main() -> i32 { 0i32 }
"#,
            &["pure", "P4", "E7301", "Drop", "impure", "outcomes"],
        );

        // 3. `pure fn` cannot silently drop an unconstrained generic `T` (unknown `Drop`).
        assert_rejects_semantic(
            "p6_pure_forget_generic",
            r#"
pure fn forget(value: T) where T {}
pub fn main() -> i32 { 0i32 }
"#,
            &["pure", "P4", "Drop", "impure", "evidence", "outcomes"],
        );

        // 4. `pure fn` calling open trait method whose impl overrides `op_effect()` to `system()`.
        assert_rejects_semantic(
            "p6_pure_open_trait_system_override",
            r#"
pub trait OpenEff {
    spec fn op_effect() -> MemoryEffect { empty_effect() }
    fn run(comptime tag: u8, x: i64) -> i64
    where outcomes Self.as(OpenEff).op_effect();
}
struct ImpureImpl {}
impl OpenEff for ImpureImpl {
    spec fn op_effect() -> MemoryEffect { system() }
    fn run(comptime tag: u8, x: i64) -> i64 { x + tag.as(i64) }
}
pure fn bad_pure(x: i64) -> i64 {
    ImpureImpl.as(OpenEff).run(1u8, x)
}
pub fn main() -> i32 { 0i32 }
"#,
            &["E7301", "system", "pure", "outcomes"],
        );

        // 5. Divergent default supplier must be rejected even if declared `pure`.
        assert_rejects_semantic(
            "p6_divergent_default",
            r#"
pure fn spin() -> bool { spin() }
fn take(.flag: bool = spin()) -> bool { flag }
pub fn main() -> i32 { 0i32 }
"#,
            &["P3", "termination", "stability", "default", "diverg"],
        );
    });
}

// =============================================================================
// PILLAR 7: Pattern Views, `...` Rest Patterns, Orphan Rules + 6-Package
//           Builtin Impl Exemption
// =============================================================================

#[test]
fn pillar7_views_rest_patterns_and_orphan_exemption_positive_native() {
    let source = r#"
use std.prelude.*;
use std.os.linux;

-- 1. `...` rest patterns on structs, anonymous records, and enums + Drop cleanup
comptime fn schema(...properties: T) -> T where T { properties }
const SAMPLE = schema { a: true, b: false };
typealias AnonPair = SAMPLE'type;
fn build_rec(...properties: T) -> T where T { properties }

struct Point3 { x: bool, y: bool, z: bool }
enum Msg {
    data { flag: bool, extra: bool },
    empty,
}

struct OmittedTicket { id: u32 }
impl Drop for OmittedTicket {
    fn drop(*self) {
        let _ = linux.write_str(2, "omitted_drop\n", 0);
    }
}

struct Bag { keep: bool, omitted: OmittedTicket }

struct Guarded { ticket: OmittedTicket, flag: bool }
impl Drop for Guarded {
    fn drop(*self) {
        let _ = linux.write_str(2, "guarded_drop\n", 0);
    }
}

-- 2. `ref` patterns and `'multi_deref`
fn read_nested_ref(pp: **bool) -> bool {
    let ref (ref x) = pp;
    x
}

fn read_generic_multideref(pp: **T) -> T where T :- Copy {
    pp'multi_deref
}

-- 3. `'tuple_enumerate` and `'tuple_indexed` in `inline for`
fn check_tuple_views(rt: bool, n: i32) -> bool {
    let het = (n, rt);
    var enum_matched = false;
    var enum_count: i32 = 0i32;
    inline for elem in het'tuple_enumerate {
        inline if elem'type == bool {
            enum_matched = elem;
        }
        enum_count = enum_count + 1i32;
    }

    var idx_matched = false;
    var idx_sum: i32 = 0i32;
    inline for (idx, elem) in het'tuple_indexed {
        inline if elem'type == bool {
            inline if idx == 1 {
                idx_matched = elem;
            }
        }
        inline if idx == 1 {
            idx_sum = idx_sum + 2i32;
        } else {
            idx_sum = idx_sum + 1i32;
        }
    }
    enum_matched and enum_count == 2i32 and idx_matched and idx_sum == 3i32
}

-- 4. 6-package builtin impl exemption proven via real sysroot inherent/trait impls
comptime fn check_sysroot_builtin_impls() -> bool {
    let obj: meta.Object = { k: 1 };
    obj.has_key(.k) and not obj.is_empty()
}

const SYSROOT_IMPL_OK: bool = check_sysroot_builtin_impls();

pub fn main() -> i32 {
    if not SYSROOT_IMPL_OK {
        return 1i32;
    }

    let p = Point3 { x: true, y: false, z: false };
    let Point3 { x, ... } = p;
    let r = build_rec { a: true, b: false };
    let { a, ... } = r;
    let m = Msg.data { flag: true, extra: false };
    let m_ok = m match {
        .data { flag, ... } => flag,
        .empty => false,
    };
    if not (x and a and m_ok) {
        return 2i32;
    }

    -- Omitted affine field under `...` drops once when outer struct has no Drop
    let bag = Bag { keep: true, omitted: OmittedTicket { id: 1u32 } };
    let Bag { keep, ... } = bag;
    if not keep {
        return 3i32;
    }

    -- Binding only a Copy field under `...` on a Drop struct keeps parent intact for Drop
    let guarded = Guarded { ticket: OmittedTicket { id: 2u32 }, flag: true };
    let Guarded { flag, ... } = guarded;
    if not flag {
        return 4i32;
    }

    -- `ref` pattern & `'multi_deref`
    var b = false;
    var p1 = b.ref;
    var p2 = p1.ref;
    var p3 = p2.ref;
    p3'multi_deref = true;
    let ref_ok = read_nested_ref(p2) and read_generic_multideref(p2) and p3'multi_deref;
    if not ref_ok {
        return 5i32;
    }

    if not check_tuple_views(true, 7i32) {
        return 6i32;
    }

    -- Real sysroot inherent methods on `str` and `u32` (builtin types implemented by builtin/std)
    let text = "flurry";
    let wrapped = 40u32.wrapping_add(2u32);
    if text.len() != 6usize or wrapped != 42u32 {
        return 7i32;
    }

    0i32
}
"#;
    let out = build_and_run_ok("pillar7_pos", source);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        stderr, "omitted_drop\nguarded_drop\nomitted_drop\n",
        "[pillar7_pos] expected omitted Bag field drop followed by Guarded + inner field drop"
    );
}

#[test]
fn pillar7_views_rest_patterns_and_orphan_rule_rejections() {
    with_reject_batch("pillar7", || {
        // 1. Invalid rest pattern syntax (`..`, non-trailing `..., x`, duplicate `..., ...`).
        assert_rejects_any(
            "p7_two_dots_rest",
            "struct P { x: bool, y: bool }\nfn f(p: P) -> bool { let P { x, .. } = p; x }\npub fn main() -> i32 { 0i32 }\n",
            &["...", "..", "three dots"],
        );
        assert_rejects_any(
            "p7_non_trailing_rest",
            "struct P { x: bool, y: bool }\nfn f(p: P) -> bool { let P { ..., x } = p; x }\npub fn main() -> i32 { 0i32 }\n",
            &["last", "trailing", "..."],
        );
        assert_rejects_any(
            "p7_duplicate_rest",
            "struct P { x: bool, y: bool }\nfn f(p: P) -> bool { let P { x, ..., ... } = p; x }\npub fn main() -> i32 { 0i32 }\n",
            &["duplicate", "..."],
        );

        // 2. Partial move of non-Copy field under `...` from a Drop struct or Drop enum.
        assert_rejects_semantic(
            "p7_partial_move_drop_struct",
            r#"
struct Ticket { flag: bool }
impl Drop for Ticket { fn drop(*self) {} }
struct Guarded { ticket: Ticket, flag: bool }
impl Drop for Guarded { fn drop(*self) {} }
fn bad(g: Guarded) -> Ticket { let Guarded { ticket, ... } = g; ticket }
pub fn main() -> i32 { 0i32 }
"#,
            &["Drop", "partial", "Copy", "..."],
        );
        assert_rejects_semantic(
            "p7_partial_move_drop_enum",
            r#"
struct Ticket { flag: bool }
impl Drop for Ticket { fn drop(*self) {} }
enum GuardedEnum { pair { ticket: Ticket, flag: bool } }
impl Drop for GuardedEnum { fn drop(*self) {} }
fn bad(g: GuardedEnum) -> Ticket {
    g match { .pair { ticket, ... } => ticket }
}
pub fn main() -> i32 { 0i32 }
"#,
            &["Drop", "partial", "Copy", "..."],
        );

        // 3. `ref` pattern on non-pointer, `ref` on `*NonCopy`, and unsupported `async` pattern.
        assert_rejects_semantic(
            "p7_ref_non_ptr",
            "fn bad(b: bool) -> bool { let ref x = b; x }\npub fn main() -> i32 { 0i32 }\n",
            &["pointer", "ref"],
        );
        assert_rejects_semantic(
            "p7_ref_non_copy",
            r#"
struct OnceBox { flag: bool }
impl Drop for OnceBox { fn drop(*self) {} }
fn bad(p: *OnceBox) -> OnceBox { let ref x = p; x }
pub fn main() -> i32 { 0i32 }
"#,
            &["Copy", "pointer"],
        );
        assert_rejects_any(
            "p7_async_pattern",
            "fn bad(b: bool) -> bool { b match { async x => x } }\npub fn main() -> i32 { 0i32 }\n",
            &["async"],
        );

        // 4. `'multi_deref` on non-pointer / non-Copy, and `'tuple_indexed` outside `inline for`.
        assert_rejects_semantic(
            "p7_multideref_non_ptr",
            "fn bad(b: bool) -> bool { b'multi_deref }\npub fn main() -> i32 { 0i32 }\n",
            &["multi_deref", "pointer"],
        );
        assert_rejects_semantic(
            "p7_multideref_non_copy",
            "fn bad(pp: **T) -> T where T { pp'multi_deref }\npub fn main() -> i32 { 0i32 }\n",
            &["Copy", "pointer"],
        );
        assert_rejects_semantic(
            "p7_tuple_indexed_outside_inline_for",
            "fn bad() { let tup = (true, false); let _v = tup'tuple_indexed; }\npub fn main() -> i32 { 0i32 }\n",
            &["tuple_indexed", "inline for"],
        );

        // 5. Orphan rules & builtin impl boundary: user package MUST NOT add inherent impls on
        //    builtin types (even inside a local `mod meta { ... }`) or implement foreign traits
        //    for foreign/builtin types!
        assert_rejects_semantic(
            "p7_user_inherent_impl_builtin_u32",
            r#"
impl u32 {
    pub fn bad_ext(self) -> u32 { self }
}
pub fn main() -> i32 { 0i32 }
"#,
            &["orphan", "builtin", "inherent", "local", "foreign"],
        );
        assert_rejects_semantic(
            "p7_user_spoof_mod_meta_impl_object",
            r#"
mod meta {
    impl u32 {
        pub fn injected(self) -> u32 { self }
    }
}
pub fn main() -> i32 { 0i32 }
"#,
            &["orphan", "builtin", "inherent", "local", "foreign"],
        );

        assert_rejects_two_package(
            "p7_orphan_foreign_trait_for_foreign_type",
            "pub trait ForeignTrait { fn ping(self) -> u32; }\npub struct ForeignStruct { pub v: u32 }\n",
            r#"
use base.{ForeignTrait, ForeignStruct};
impl ForeignTrait for ForeignStruct {
    fn ping(self) -> u32 { self.v }
}
pub fn main() -> i32 { 0i32 }
"#,
            &["orphan", "coherence", "local", "foreign"],
        );

        assert_rejects_two_package(
            "p7_orphan_foreign_trait_for_builtin_u32",
            "pub trait ForeignTrait { fn ping(self) -> u32; }\n",
            r#"
use base.ForeignTrait;
impl ForeignTrait for u32 {
    fn ping(self) -> u32 { self }
}
pub fn main() -> i32 { 0i32 }
"#,
            &["orphan", "coherence", "local", "builtin", "foreign"],
        );
    });
}

// =============================================================================
// PILLAR 8: Error Handling (`!Err` / `catch` / `HandleError` / `DefaultAllocator`
//           zero-`AllocErr`) vs Algebraic Effects (`Direct` / `DirectPassing` /
//           `Capturing`) Separation
// =============================================================================

#[test]
fn pillar8_errors_vs_effects_and_default_allocator_positive_native() {
    let source = r#"
use std.prelude.*;
use std.mem.{
    AllocErr, Allocator, DecideAllocErr, DefaultAllocator, FixedBufferAllocator, Layout,
    SystemAllocator, deliver_alloc, is_default_allocator,
};

-- 1. Error rows, reordering, empty row erasure, nested merge, `catch`, and `HandleError.use`
enum LimitErr {
    TooLarge(u32),
}

enum AuditErr {
    Rejected,
}

typealias PlainU32 = ![] u32;
typealias MergedErr = !LimitErr !AuditErr u32;

fn pass_plain(v: PlainU32) -> u32 { v }
fn reorder_rows(v: ![LimitErr, AuditErr] u32) -> ![AuditErr, LimitErr] u32 { v }

struct ClampTo {
    max: u32,
}

impl HandleError<LimitErr, u32> for ClampTo {
    fn handle_error(*self, value: LimitErr) -> u32 {
        value match {
            LimitErr.TooLarge(n) => if n > self.max.* { self.max.* } else { n },
        }
    }
}

fn check_both(v: u32) -> MergedErr {
    if v == 0u32 {
        error AuditErr.Rejected
    } else if v <= 8u32 {
        v
    } else {
        error LimitErr.TooLarge(v)
    }
}

fn handle_limit_via_use(v: u32) -> !AuditErr u32 {
    reorder_rows(check_both(v)).use(ClampTo { max: 8u32 })
}

-- 2. DefaultAllocator zero-`AllocErr` paradigm (`DecideAllocErr` + `deliver_alloc`)
fn alloc_tagged(v: u64, bytes: u64) -> !DecideAllocErr(allocator) u64
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    let layout = Layout.new(bytes, 8u64) match {
        l? => l,
        null => return deliver_alloc<.allocator = allocator>(error AllocErr.InvalidLayout),
    };
    let raw: !AllocErr u64 = allocator.as(Allocator).allocate(layout) match {
        blk! => {
            unsafe { allocator.as(Allocator).deallocate(blk); }
            v
        },
        error e => error e,
    };
    deliver_alloc<.allocator = allocator>(raw)
}

-- 3. Algebraic effects (`Direct`, `DirectPassing`, `Capturing`) completely orthogonal to `!Err`
effect direct_scale(x: u32) -> u32;

^attrs.effects.direct_passing
effect env_bias() -> u32;

effect suspend_step(x: u32, catch k: builtin.Continuation) -> u32;

fn combined_effects_and_errors(x: u32) -> #[direct_scale, env_bias, suspend_step] !LimitErr u32 {
    let b = env_bias()#;
    let s = direct_scale(x)#;
    let r = suspend_step(s + b)#;
    if r > 100u32 {
        error LimitErr.TooLarge(r)
    } else {
        r
    }
}

const DEFAULT_ALLOC_IS_DEFAULT: bool = is_default_allocator(DefaultAllocator.default);

pub fn main() -> i32 {
    if not DEFAULT_ALLOC_IS_DEFAULT {
        return 1i32;
    }

    -- Error handling + catch before/after + HandleError.use
    var before_seen = false;
    var after_seen = false;
    let caught_ok = handle_limit_via_use(12u32)! {
        catch _ => { before_seen = true; },
        AuditErr.Rejected => 0u32,
        catch _ => { after_seen = true; 0u32 },
    };
    let caught_err = handle_limit_via_use(0u32)! {
        AuditErr.Rejected => 77u32,
    };
    if pass_plain(5u32) != 5u32 or caught_ok != 8u32 or caught_err != 77u32 or before_seen or after_seen {
        return 2i32;
    }

    -- DefaultAllocator zero-AllocErr: NO `!` or error handling needed!
    let plain_default: u64 = alloc_tagged(42u64, 16u64);
    if plain_default != 42u64 {
        return 3i32;
    }

    -- Custom FixedBufferAllocator retains `!AllocErr` and reports OOM cleanly!
    let backing_layout = Layout.new(32u64, 8u64) match {
        l? => l,
        null => return 4i32,
    };
    let backing = SystemAllocator.default.as(Allocator).allocate(backing_layout) match {
        b! => b,
        error _ => return 5i32,
    };
    var fba = unsafe { FixedBufferAllocator.from_raw_block(backing) };
    let custom_ok = alloc_tagged<.A = FixedBufferAllocator, .allocator = fba.ref>(99u64, 16u64) match {
        v! => v == 99u64,
        error _ => false,
    };
    let custom_oom = alloc_tagged<.A = FixedBufferAllocator, .allocator = fba.ref>(99u64, 64u64) match {
        _! => false,
        error e => e match {
            .OutOfMemory => true,
            .InvalidLayout => false,
        },
    };
    unsafe { SystemAllocator.default.as(Allocator).deallocate(backing); }
    if not custom_ok or not custom_oom {
        return 6i32;
    }

    -- Orthogonal effects + errors: `# { ... }` handles effects, `! { ... }` handles errors
    var dp_count: u32 = 0u32;
    let eff_err_res: !LimitErr u32 = combined_effects_and_errors(10u32)# {
        env_bias() => {
            dp_count = dp_count + 1u32;
            5u32
        },
        direct_scale(x) => x * 2u32,
        suspend_step(x, _k) => {
            resume (x + 17u32);
            0u32
        },
    };
    -- env_bias = 5 (once), direct_scale(10) = 20, suspend_step(25) -> 42
    let final_val = eff_err_res! {
        LimitErr.TooLarge(_) => 0u32,
    };
    if final_val != 42u32 or dp_count != 1u32 {
        return 7i32;
    }

    0i32
}
"#;
    build_and_run_ok("pillar8_pos", source);
}

#[test]
fn pillar8_leading_catch_preserves_ordinary_result() {
    // The leading hook observes the error. Without a trailing catch, the
    // matching ordinary arm supplies the value (error-handling.md).
    build_and_run_ok(
        "p8_leading_catch",
        r#"
enum MyErr { Fail }
fn prod() -> !MyErr bool { error MyErr.Fail }
fn recover() -> bool {
    prod()! {
        catch _ => true,
        _ => false,
    }
}
pub fn main() -> i32 { if recover() { 1i32 } else { 0i32 } }
"#,
    );
}

#[test]
fn pillar8_errors_vs_effects_separation_and_contract_rejections() {
    with_reject_batch("pillar8", || {
        // 1. Error row mismatches: wrong error type, error in plain fn, dropping unhandled label.
        assert_rejects_semantic(
            "p8_error_row_mismatch",
            r#"
enum FirstErr { Bad }
enum SecondErr { Bad }
fn pass(v: !FirstErr bool) -> !SecondErr bool { v }
pub fn main() -> i32 { 0i32 }
"#,
            &["mismatch", "FirstErr", "SecondErr", "error"],
        );
        assert_rejects_semantic(
            "p8_error_in_plain_fn",
            r#"
enum FirstErr { Bad }
fn bad() -> bool { error FirstErr.Bad }
pub fn main() -> i32 { 0i32 }
"#,
            &["error", "mismatch"],
        );
        assert_rejects_semantic(
            "p8_drop_unhandled_error_label",
            r#"
enum FirstErr { Bad }
enum SecondErr { Bad }
fn bad(v: ![FirstErr, SecondErr] bool) -> !FirstErr bool { v }
pub fn main() -> i32 { 0i32 }
"#,
            &["mismatch", "SecondErr", "error"],
        );

        // 2. Custom allocator `DecideAllocErr` MUST NOT erase `AllocErr`!
        assert_rejects_semantic(
            "p8_custom_allocator_retains_alloc_err",
            r#"
use std.mem.{AllocErr, Allocator, DecideAllocErr, DefaultAllocator, FixedBufferAllocator, deliver_alloc};
fn alloc_val() -> !DecideAllocErr(allocator) u64
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    deliver_alloc<.allocator = allocator>(42u64)
}
fn bad(fba: *FixedBufferAllocator) -> u64 {
    -- Must fail: custom allocator returns `!AllocErr u64`, not plain `u64`!
    alloc_val<.A = FixedBufferAllocator, .allocator = fba>()
}
pub fn main() -> i32 { 0i32 }
"#,
            &["mismatch", "AllocErr", "error"],
        );

        // 3. A leading and a trailing catch are each optional, at most once.
        for (tag, arms) in [
            (
                "p8_invalid_catch_position",
                "MyErr.Fail => false, catch _ => true, MyErr.Other => true,",
            ),
            (
                "p8_duplicate_leading_catch",
                "catch _ => {}, catch _ => {}, _ => false,",
            ),
            (
                "p8_duplicate_trailing_catch",
                "_ => false, catch _ => true, catch _ => false,",
            ),
        ] {
            let source = format!(
                r#"
enum MyErr {{ Fail, Other }}
fn prod() -> !MyErr bool {{ error MyErr.Fail }}
fn bad() -> bool {{ prod()! {{ {arms} }} }}
pub fn main() -> i32 {{ 0i32 }}
"#
            );
            assert_rejects_any(tag, &source, &["at most one leading catch"]);
        }

        // 4. `HandleError.use(...)` rejections: non-error operand and missing impl.
        assert_rejects_semantic(
            "p8_use_non_error",
            r#"
struct H {}
fn plain() -> u32 { 1u32 }
fn bad() -> u32 { plain().use(H {}) }
pub fn main() -> i32 { 0i32 }
"#,
            &["error", "HandleError"],
        );
        assert_rejects_semantic(
            "p8_use_missing_impl",
            r#"
enum LimitErr { TooLarge }
struct Unrelated {}
fn checked() -> !LimitErr u32 { error LimitErr.TooLarge }
fn bad() -> u32 { checked().use(Unrelated {}) }
pub fn main() -> i32 { 0i32 }
"#,
            &["HandleError"],
        );

        // 5. Effect declaration & continuation rejections (`catch` rules, `direct_passing`,
        //    moving + resuming `k`, `Continuation` affine / not Copy or Clone).
        assert_rejects_any(
            "p8_catch_on_ordinary_fn",
            "fn bad(x: u32, catch k: builtin.Continuation) {}\npub fn main() -> i32 { 0i32 }\n",
            &["catch"],
        );
        assert_rejects_semantic(
            "p8_direct_passing_with_catch",
            "^attrs.effects.direct_passing\neffect bad(catch k: builtin.Continuation);\npub fn main() -> i32 { 0i32 }\n",
            &["direct", "passing", "catch"],
        );
        assert_rejects_semantic(
            "p8_direct_passing_with_param",
            "^attrs.effects.direct_passing\neffect bad(x: u32) -> u32;\npub fn main() -> i32 { 0i32 }\n",
            &["direct", "passing", "parameter"],
        );
        assert_rejects_semantic(
            "p8_catch_non_continuation",
            "effect bad(v: u32, catch k: u32);\npub fn main() -> i32 { 0i32 }\n",
            &["Continuation"],
        );
        assert_rejects_semantic(
            "p8_move_and_resume_continuation",
            r#"
effect yield_num(v: u32, catch k: builtin.Continuation);
fn consume(k: builtin.Continuation) {}
fn step() -> #yield_num u32 { yield_num(1u32)#; 42u32 }
fn bad() -> u32 {
    step()# {
        yield_num(v, k) => {
            consume(k);
            resume;
            v
        },
    }
}
pub fn main() -> i32 { 0i32 }
"#,
            &["continuation", "resume", "move"],
        );
        assert_rejects_semantic(
            "p8_continuation_not_copy",
            r#"
fn require_copy(v: T) where T :- Copy {}
fn bad(k: builtin.Continuation) { require_copy(k); }
pub fn main() -> i32 { 0i32 }
"#,
            &["Copy", "Continuation", "trait", "impl"],
        );

        // 6. STRICT ERROR vs EFFECT SEPARATION:
        //    - Unhandled effect in non-effectful `fn() -> u32` rejected.
        //    - Cannot handle an error with `# { ... }` effect handler.
        //    - Cannot handle an algebraic effect with `! { ... }` error handler.
        //    - Cannot use an `effect` as an error type in `!my_eff u32`.
        assert_rejects_semantic(
            "p8_unhandled_effect",
            r#"
effect ping() -> u32;
fn bad() -> u32 { ping()# }
pub fn main() -> i32 { 0i32 }
"#,
            &["effect", "ping", "unhandled", "row"],
        );
        assert_rejects_semantic(
            "p8_handle_error_with_effect_syntax",
            r#"
enum MyErr { Fail }
fn fallible() -> !MyErr u32 { error MyErr.Fail }
fn bad() -> u32 {
    fallible()# {
        MyErr.Fail => 0u32,
    }
}
pub fn main() -> i32 { 0i32 }
"#,
            &["effect", "MyErr", "handler"],
        );
        assert_rejects_semantic(
            "p8_handle_effect_with_error_syntax",
            r#"
effect ping() -> u32;
fn effectful() -> #ping u32 { ping()# }
fn bad() -> #ping u32 {
    effectful()! {
        _ => 0u32,
    }
}
pub fn main() -> i32 { 0i32 }
"#,
            &["error", "effect", "operand", "qualified"],
        );
        assert_rejects_semantic(
            "p8_effect_in_error_row",
            r#"
effect ping() -> u32;
fn bad() -> !ping u32 { 0u32 }
pub fn main() -> i32 { 0i32 }
"#,
            &["type", "effect", "ping", "error"],
        );
    });
}

// =============================================================================
// PILLAR 9: Comptime Value-Reference Semantics (No Comptime Pointers) &
//           Non-Unfolding `NormalForm` Identity (`Identity<T> != T`)
// =============================================================================

#[test]
fn pillar9_comptime_value_ref_and_normal_form_identity_positive_native() {
    let source = r#"
use std.prelude.*;

-- 1. Comptime value-reference `self` mutation (no pointers, no runtime Copy/Clone required!)
struct AffineCounter {
    count: Integer,
}

impl AffineCounter {
    comptime fn bump(self, delta: Integer) -> Integer {
        self.count = self.count + delta;
        self.count
    }
}

comptime fn check_comptime_value_ref() -> bool {
    var counter = AffineCounter { count: 10 };
    let snapshot = counter;
    let first = counter.bump(5);
    let second = counter.bump(7);
    -- `snapshot` retained value 10 while `counter` mutated in place to 22 via value-ref `self`!
    snapshot.count == 10 and first == 15 and second == 22 and counter.count == 22
}

-- 2. Comptime may construct runtime pointer TYPES (*T) without executing pointer ops
comptime fn PtrTo(T: Type) -> Type {
    *T
}

-- 3. Non-unfolding NormalForm identity (`Identity<T> != T`) + forward congruence + NF domains
pure comptime fn Identity<T> -> Type { T }
pure comptime fn Shape<T, count: Integer> -> Type { T }
pure comptime fn Key<Es: meta.List<Type>, value: Tuple<.Es = Es>> -> Type { bool }

fn forward_congruence(x: Identity<A>) -> Identity<B>
where
    A,
    B,
    requires A == B,
{
    x
}

fn shape_id(v: Shape<T, n>) -> Shape<T, n>
where
    T,
    n: Integer,
{
    v
}

fn shape_forward(v: Shape<bool, 3>) -> Shape<bool, 3> {
    shape_id(v)
}

comptime fn check_normal_form_identity() -> i32 {
    if not (Identity<u32> != u32) {
        return 21i32;
    }
    if not (Identity<u32> == Identity<u32>) {
        return 22i32;
    }
    if not (PtrTo(u32) == *u32) {
        return 23i32;
    }
    if not (Key<[bool], (true,)> == Key<[bool], (true,)>) {
        return 24i32;
    }
    if not (Key<[bool], (true,)> != Key<[bool], (false,)>) {
        return 25i32;
    }
    0i32
}

const VALUE_REF_OK: bool = check_comptime_value_ref();
const NF_IDENTITY_CODE: i32 = check_normal_form_identity();

pub fn main() -> i32 {
    if not VALUE_REF_OK {
        return 11i32;
    }
    if NF_IDENTITY_CODE != 0i32 {
        return NF_IDENTITY_CODE;
    }

    var x: u32 = 41u32;
    let p: PtrTo(u32) = x.ref;
    p.* = p.* + 1u32;
    if x != 42u32 {
        return 2i32;
    }

    let _ = forward_congruence<bool, bool>;
    let _ = shape_forward;
    0i32
}
"#;
    build_and_run_ok("pillar9_pos", source);
}

#[test]
fn pillar9_comptime_pointers_and_normal_form_identity_rejections() {
    with_reject_batch("pillar9", || {
        // 1. Comptime pointer operations MUST be rejected before/during comptime evaluation.
        for (tag, src) in [
            (
                "p9_ct_ref_deref",
                "comptime fn bad() -> bool { let v = true; v.ref.* }",
            ),
            (
                "p9_ct_ref_write",
                "comptime fn bad() -> bool { var v = false; v.ref.* = true; v }",
            ),
            (
                "p9_ct_dead_branch_ref_write",
                "comptime fn bad() -> bool { var v = false; if false { v.ref.* = true; } v }",
            ),
            (
                "p9_ct_ptr_param_deref",
                "comptime fn bad(p: *bool) -> bool { p.* }",
            ),
            (
                "p9_ct_ptr_field_proj",
                "struct Cell { v: bool }\ncomptime fn bad(p: *Cell) -> *bool { p.v }",
            ),
            (
                "p9_ct_ptr_in_quote_producer",
                "comptime fn bad() -> <|- bool> { let v = true; let obs = v.ref.*; '(obs) }",
            ),
        ] {
            assert_rejects_semantic(
                tag,
                &format!("{src}\npub fn main() -> i32 {{ 0i32 }}\n"),
                &["pointer", "comptime", "phase", "immutable"],
            );
        }

        // 2. Comptime pointer receiver (`*self`) MUST be rejected on both `impl` and `trait`.
        assert_rejects_semantic(
            "p9_ct_ptr_self_impl",
            r#"
struct Cell { v: bool }
impl Cell {
    comptime fn bad(*self) -> bool { true }
}
pub fn main() -> i32 { 0i32 }
"#,
            &["value-reference", "comptime", "self", "pointer"],
        );
        assert_rejects_semantic(
            "p9_ct_ptr_self_trait",
            r#"
trait Build {
    comptime fn bad(*self) -> bool;
}
pub fn main() -> i32 { 0i32 }
"#,
            &["value-reference", "comptime", "self", "pointer"],
        );

        // 3. Non-unfolding `NormalForm` identity rejections:
        //    - `Identity<bool>` MUST NOT unify with `bool`!
        assert_rejects_semantic(
            "p9_nf_no_unfold_fn_ret",
            r#"
pure comptime fn Identity<T> -> Type { T }
fn bad(x: Identity<bool>) -> bool { x }
pub fn main() -> i32 { 0i32 }
"#,
            &["mismatch", "Identity", "bool"],
        );
        assert_rejects_semantic(
            "p9_nf_no_unfold_domain_value",
            r#"
pure comptime fn Identity<T> -> Type { T }
pure comptime fn Key<T, value: Identity<T>> -> Type { T }
const BAD: Type = Key<bool, true>;
pub fn main() -> i32 { 0i32 }
"#,
            &["mismatch", "Identity", "bool"],
        );
        assert_rejects_semantic(
            "p9_nf_shape_count_mismatch",
            r#"
pure comptime fn Shape<T, count: Integer> -> Type { T }
fn bad(v: Shape<bool, 3>) -> Shape<bool, 4> { v }
pub fn main() -> i32 { 0i32 }
"#,
            &["mismatch", "Shape"],
        );

        // 4. Opaque NormalForm heads do NOT imply injectivity (`Key<A> == Key<B>` does not prove `A == B`).
        assert_rejects_semantic(
            "p9_nf_no_inverse_congruence",
            r#"
pure comptime fn Key<T> -> Type { T }
fn bad_inverse(x: A) -> B where A, B, requires Key<A> == Key<B> { x }
pub fn main() -> i32 { 0i32 }
"#,
            &["mismatch", "A", "B"],
        );

        // 5. Dependent `Tuple<.Es = Es>` domain rejects arity/type/container mismatches.
        assert_rejects_semantic(
            "p9_nf_dependent_tuple_arity_mismatch",
            r#"
pure comptime fn Key<Es: meta.List<Type>, value: Tuple<.Es = Es>> -> Type { bool }
const BAD: Type = Key<[bool], (true, false)>;
pub fn main() -> i32 { 0i32 }
"#,
            &["mismatch", "Tuple", "arity", "comptime"],
        );
        assert_rejects_semantic(
            "p9_nf_dependent_tuple_container_mismatch",
            r#"
pure comptime fn Key<Es: meta.List<Type>, value: Tuple<.Es = Es>> -> Type { bool }
const BAD: Type = Key<[bool], [true]>;
pub fn main() -> i32 { 0i32 }
"#,
            &["mismatch", "Tuple", "List", "comptime"],
        );
    });
}

#[test]
fn pillar10_linear_trait_positive_native() {
    let source = r#"
struct Token {
    id: u32,
}

impl Linear for Token {}

impl Token {
    fn open(id: u32) -> Self {
        Token { id: id }
    }

    fn peek(*self) -> u32 {
        self.id.*
    }

    fn finish(self) -> u32 {
        let Token { id } = self;
        id
    }
}

struct Envelope {
    tok: Token,
    tag: u32,
}

fn forward_linear(x: T) -> T where T :- Linear {
    x
}

fn discard_affine(x: T) where T :- Once {}

fn observe_any_ptr(p: *T) -> bool where T {
    let _ = p;
    true
}

fn consume_branched(flag: bool, tok: Token) -> u32 {
    if flag {
        tok.finish() + 10u32
    } else {
        let moved = forward_linear(tok);
        moved.finish() + 20u32
    }
}

pub fn main() -> i32 {
    if forward_linear(42i32) != 42i32 { return 3i32; }
    discard_affine(13i32);
    let t1 = Token.open(5u32);
    if t1.ref.peek() != 5u32 or not observe_any_ptr(t1.ref) {
        let _ = t1.finish();
        return 1i32;
    }
    let v1 = consume_branched(true, t1);

    let env = Envelope { tok: Token.open(7u32), tag: 2u32 };
    let Envelope { tok, tag } = forward_linear(env);
    let v2 = consume_branched(false, tok) + tag;

    -- Linear closure capturing a Linear value MUST be invoked exactly once
    let t3 = Token.open(13u32);
    let closer = | | -> u32 { t3.finish() };
    let v3 = closer();

    -- v1 = 15, v2 = 29, v3 = 13 -> sum = 57
    if v1 + v2 + v3 != 57u32 {
        return 2i32;
    }
    0i32
}
"#;
    build_and_run_ok("pillar10_linear_pos", source);
}

#[test]
fn pillar10_linear_trait_rejections() {
    with_reject_batch("pillar10_linear", || {
        // 1. Unconsumed Linear local at scope exit.
        assert_rejects_semantic(
            "p10_linear_unconsumed_scope_exit",
            r#"
struct Token { id: u32 }
impl Linear for Token {}
fn bad() { let _t = Token { id: 1u32 }; }
pub fn main() -> i32 { 0i32 }
"#,
            &["E7409", "Linear", "consumed"],
        );

        // 2. Asymmetric branch consumption (consumed only in then branch).
        assert_rejects_semantic(
            "p10_linear_asymmetric_branch",
            r#"
struct Token { id: u32 }
impl Linear for Token {}
fn consume(t: Token) -> u32 { let Token { id } = t; id }
fn bad(flag: bool) {
    let tok = Token { id: 1u32 };
    if flag { let _ = consume(tok); }
}
pub fn main() -> i32 { 0i32 }
"#,
            &["E7409", "Linear", "path"],
        );

        // 3. Discarding Linear via wildcard `let _ = tok;`.
        assert_rejects_semantic(
            "p10_linear_wildcard_discard",
            r#"
struct Token { id: u32 }
impl Linear for Token {}
fn bad() { let _ = Token { id: 1u32 }; }
pub fn main() -> i32 { 0i32 }
"#,
            &["E7409", "Linear", "wildcard"],
        );

        // 4. Discarding Linear via bare expression statement.
        assert_rejects_semantic(
            "p10_linear_stmt_discard",
            r#"
struct Token { id: u32 }
impl Linear for Token {}
fn make() -> Token { Token { id: 1u32 } }
fn bad() { make(); }
pub fn main() -> i32 { 0i32 }
"#,
            &["E7409", "Linear", "discarded"],
        );

        // 5. Overwriting live Linear local before consuming previous value.
        assert_rejects_semantic(
            "p10_linear_overwrite_live",
            r#"
struct Token { id: u32 }
impl Linear for Token {}
fn consume(t: Token) -> u32 { let Token { id } = t; id }
fn bad() -> u32 {
    var tok = Token { id: 1u32 };
    tok = Token { id: 2u32 };
    consume(tok)
}
pub fn main() -> i32 { 0i32 }
"#,
            &["E7409", "Linear", "overwriting"],
        );

        // 6. Omitting a Linear field via `...` rest pattern.
        assert_rejects_semantic(
            "p10_linear_rest_omit",
            r#"
struct Token { id: u32 }
impl Linear for Token {}
struct Wrap { tok: Token, tag: u32 }
fn bad(w: Wrap) -> u32 {
    let Wrap { tag, ... } = w;
    tag
}
pub fn main() -> i32 { 0i32 }
"#,
            &["E7409", "Linear", "wildcard"],
        );

        // 7. Early error propagation `!` while Linear local is live.
        assert_rejects_semantic(
            "p10_linear_early_error_prop",
            r#"
enum FailErr { Boom }
struct Token { id: u32 }
impl Linear for Token {}
fn consume(t: Token) -> u32 { let Token { id } = t; id }
fn may_fail() -> !FailErr u32 { error FailErr.Boom }
fn bad() -> !FailErr u32 {
    let tok = Token { id: 1u32 };
    let x = may_fail()!;
    consume(tok) + x
}
pub fn main() -> i32 { 0i32 }
"#,
            &["E7409", "Linear", "propagation"],
        );

        // 8. Dropping uncalled closure that captured a Linear value.
        assert_rejects_semantic(
            "p10_linear_uncalled_closure",
            r#"
struct Token { id: u32 }
impl Linear for Token {}
fn consume(t: Token) -> u32 { let Token { id } = t; id }
fn bad() {
    let tok = Token { id: 1u32 };
    let f = | | -> u32 { consume(tok) };
}
pub fn main() -> i32 { 0i32 }
"#,
            &["E7409", "Linear", "consumed"],
        );

        // 9. Mutual exclusion: Linear + Drop, Linear + Copy, Linear + Clone.
        assert_rejects_semantic(
            "p10_linear_with_drop",
            r#"
struct Token { id: u32 }
impl Linear for Token {}
impl Drop for Token { fn drop(*self) {} }
pub fn main() -> i32 { 0i32 }
"#,
            &["Linear", "Drop"],
        );
        assert_rejects_semantic(
            "p10_linear_with_copy",
            r#"
struct Token { id: u32 }
impl Linear for Token {}
impl Copy for Token {}
pub fn main() -> i32 { 0i32 }
"#,
            &["Linear", "Copy"],
        );
        assert_rejects_semantic(
            "p10_linear_with_clone",
            r#"
struct Token { id: u32 }
impl Linear for Token {}
impl Clone for Token { fn clone(*self) -> Self { Token { id: self.id.* } } }
pub fn main() -> i32 { 0i32 }
"#,
            &["Linear", "Clone"],
        );

        // 10. Linear cannot be passed to affine default generic `where T` or `where T :- Once`.
        assert_rejects_semantic(
            "p10_linear_into_affine_generic",
            r#"
struct Token { id: u32 }
impl Linear for Token {}
fn discard(x: T) where T {}
fn bad() { discard(Token { id: 1u32 }); }
pub fn main() -> i32 { 0i32 }
"#,
            &["Linear", "affine"],
        );
        assert_rejects_semantic(
            "p10_linear_into_once_bound",
            r#"
struct Token { id: u32 }
impl Linear for Token {}
fn take_once(x: T) where T :- Once {}
fn bad() { take_once(Token { id: 1u32 }); }
pub fn main() -> i32 { 0i32 }
"#,
            &["Linear", "Once"],
        );

        assert_rejects_semantic(
            "p10_abstract_linear_into_affine_generic",
            r#"
fn discard(x: T) where T {}
fn loses(x: T) where T :- Linear { discard(x); }
pub fn main() -> i32 { 0i32 }
"#,
            &["E2237", "Linear", "affine"],
        );

        assert_rejects_semantic(
            "p10_abstract_linear_into_any",
            r#"
fn discard(x: Any) {}
fn loses(x: T) where T :- Linear { discard(x); }
pub fn main() -> i32 { 0i32 }
"#,
            &["E2237", "Linear", "Any"],
        );

        assert_rejects_semantic(
            "p10_abstract_linear_live_at_request",
            r#"
effect ping() -> i32;
fn bad(x: T) -> #[ping] T where T :- Linear {
    let _ = ping()#;
    x
}
pub fn main() -> i32 { 0i32 }
"#,
            &["E7409", "Linear"],
        );

        assert_rejects_semantic(
            "p10_abstract_linear_live_at_call",
            r#"
effect ping() -> i32;
fn indirect() -> #[ping] i32 { ping()# }
fn bad(x: T) -> #[ping] T where T :- Linear {
    let _ = indirect()#;
    x
}
pub fn main() -> i32 { 0i32 }
"#,
            &["E7409", "Linear", "effect call"],
        );

        assert_rejects_semantic(
            "p10_abstract_linear_live_at_callback",
            r#"
effect ping() -> i32;
fn bad(x: T, f: fn() -> #[ping] i32) -> #[ping] T where T :- Linear {
    let _ = f()#;
    x
}
pub fn main() -> i32 { 0i32 }
"#,
            &["E7409", "Linear", "effect call"],
        );

        // 11. Generic `where T :- Linear` function MUST consume its parameter.
        assert_rejects_semantic(
            "p10_linear_generic_unconsumed",
            r#"
fn bad_generic(x: T) where T :- Linear {}
pub fn main() -> i32 { 0i32 }
"#,
            &["E7409", "Linear", "consumed"],
        );
    });
}

#[test]
fn pillar5_conditional_outcomes_path_sensitive() {
    let positive_source = r#"
pub fn cond_write(flag: bool, p: *i32) -> i32
where
    outcomes
        case flag => modify(p),
        case else => read(p),
{
    if flag {
        p.* = 10i32;
        p.*
    } else {
        p.*
    }
}

pub fn guard_write(flag: bool, p: *i32) -> i32
where
    outcomes
        case flag => modify(p),
        case else => read(p),
{
    if not flag {
        return p.*;
    }
    p.* = 20i32;
    p.*
}

pub fn main() -> i32 {
    var x = 5i32;
    let a = cond_write(false, x.ref);
    let b = cond_write(true, x.ref);
    let c = guard_write(true, x.ref);
    if a == 5i32 and b == 10i32 and c == 20i32 { 0i32 } else { 1i32 }
}
"#;
    build_and_run_ok("pillar5_cond_outcomes_pos", positive_source);

    with_reject_batch("pillar5_cond_outcomes_rej", || {
        assert_rejects_semantic(
            "p5_cond_wrong_branch",
            r#"
pub fn bad_cond(flag: bool, p: *i32) -> i32
where
    outcomes
        case flag => modify(p),
        case else => read(p),
{
    if flag {
        p.*
    } else {
        p.* = 1i32;
        p.*
    }
}
pub fn main() -> i32 { 0i32 }
"#,
            &["E7301", "outcomes"],
        );

        assert_rejects_semantic(
            "p5_cond_unguarded_write",
            r#"
pub fn bad_unguarded(flag: bool, p: *i32) -> i32
where
    outcomes
        case flag => modify(p),
        case else => read(p),
{
    p.* = 1i32;
    p.*
}
pub fn main() -> i32 { 0i32 }
"#,
            &["E7301", "outcomes"],
        );
    });
}

#[test]
fn comptime_type_param_parity_positive_and_rejections() {
    let positive_source = r#"
use std.prelude.*;
use std.mem.{Allocator, ArenaAllocator, DefaultAllocator, Layout};
use std.collections.Vec;
use meta.Object;
use meta.enums;

-- 1. Neutral NF type expression (`meta.structs.FieldType(T, field)`) passed to regular `comptime U: Type`
pub struct Point {
    x: u32,
    y: u64,
}

unsafe fn read_col_slot(addr: usize, comptime field: Symbol) -> meta.structs.FieldType(T, field)
where
    T: Type,
    requires Type.predicates.is_struct(T),
{
    let ptr = builtin.mem.raw_ptr(meta.structs.FieldType(T, field), addr);
    builtin.mem.read(ptr)
}

-- 1b. Comptime `const fty = enums.VariantFieldType(...)` passed to regular `comptime T: Type`
pub enum Shape {
    circle(u32),
    rect(u64, bool),
}

pure comptime fn read_object_val(obj: Object, comptime T: Type) -> ?T {
    obj.get(.a, T)
}

pure comptime fn check_comptime_nf_arg(comptime E: Type) -> bool {
    const fty = enums.VariantFieldType(E, 0usize, 0usize);
    var obj: Object = {};
    obj = obj.appended(7u32, .key = .a);
    read_object_val(obj, fty) match {
        fv? => {
            let cloned = fv.as(ComptimeClone).clone();
            let _ = cloned;
            true
        },
        null => false,
    }
}

-- 2. Runtime-dependent type passed to regular `comptime T: Type` (env + drop_ty hole propagation)
pub struct BoxedList
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    items: Vec<u32, .A = A, .allocator = allocator>,
}

pub trait MakeEmpty {
    fn make_empty() -> Self;
}

impl MakeEmpty for BoxedList<.A = A, .allocator = allocator>
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    fn make_empty() -> Self {
        BoxedList<.A = A, .allocator = allocator> {
            items: Vec<u32, .A = A, .allocator = allocator>.new(),
        }
    }
}

pub fn make_via_comptime(comptime T: Type) -> T
where
    requires T :- MakeEmpty,
{
    let v = T.make_empty();
    v
}

-- 3. `where requires A :- Trait` constraining regular `comptime A: Type`
fn alloc_with(comptime A: Type, raw_alloc: usize, layout: Layout) -> bool
where
    requires A :- Allocator,
{
    let alloc = unsafe { builtin.mem.raw_ptr(A, raw_alloc) };
    let blk = alloc.as(Allocator).allocate(layout)! {
        _ => return false,
    };
    unsafe { alloc.as(Allocator).deallocate(blk) };
    true
}

-- 4. Mixing regular `comptime T: Type` with `where W` (and runtime-dependent `W` carrier)
fn encode_fast(comptime T: Type, base: usize, len: usize, out: *W) -> !W.as(builtin.fmt.ByteWriter).Err usize
where
    W :- builtin.fmt.ByteWriter,
{
    out.as(builtin.fmt.ByteWriter).write_byte(91u8)!;
    base.wrapping_add(len.wrapping_mul(Type.size_of(T)))
}

pub fn main() -> i32 {
    -- Check 1
    var px: u32 = 42u32;
    let paddr = unsafe { builtin.mem.ptr_addr(px.ref) };
    let pv = unsafe { read_col_slot<Point>(paddr, .x) };
    if pv != 42u32 { return 1i32; }

    -- Check 1b
    const ct_ok: bool = check_comptime_nf_arg(Shape);
    if not ct_ok { return 2i32; }

    -- Check 2
    var arena = ArenaAllocator.new();
    let b = make_via_comptime(BoxedList<.A = ArenaAllocator, .allocator = arena.ref>);
    if b.items.ref.len() != 0usize { return 3i32; }

    -- Check 3
    let raw = unsafe { builtin.mem.ptr_addr(DefaultAllocator.default) };
    let layout = Layout.of(u64) match {
        l? => l,
        null => return 4i32,
    };
    if not alloc_with(DefaultAllocator, raw, layout) { return 5i32; }

    -- Check 4 (both `encode_fast` and `builtin.mem.ptr_cast` with runtime-dependent `Vec`)
    var v = Vec<u8, .A = ArenaAllocator, .allocator = arena.ref>.new();
    let enc = encode_fast(u64, 10usize, 3usize, v.ref)! {
        _ => 0usize,
    };
    if enc != 34usize or v.ref.len() != 1usize { return 6i32; }
    let p_u8 = unsafe { builtin.mem.ptr_cast(v.ref, u8) };
    let _ = unsafe { builtin.mem.ptr_addr(p_u8) };

    0i32
}
"#;
    build_and_run_ok("comptime_type_param_parity_pos", positive_source);

    with_reject_batch("comptime_type_param_parity_rej", || {
        assert_rejects_semantic(
            "comptime_type_param_requires_unsatisfied",
            r#"
use std.prelude.*;
use std.mem.{Allocator, Layout, DefaultAllocator};

fn alloc_with(comptime A: Type, raw_alloc: usize, layout: Layout) -> bool
where
    requires A :- Allocator,
{
    let alloc = unsafe { builtin.mem.raw_ptr(A, raw_alloc) };
    let blk = alloc.as(Allocator).allocate(layout)! {
        _ => return false,
    };
    unsafe { alloc.as(Allocator).deallocate(blk) };
    true
}

pub fn main() -> i32 {
    let raw = unsafe { builtin.mem.ptr_addr(DefaultAllocator.default) };
    let layout = Layout.of(u64) match {
        l? => l,
        null => return 2i32,
    };
    if alloc_with(u32, raw, layout) { 0i32 } else { 1i32 }
}
"#,
            &["E2237", "Allocator"],
        );
    });
}

#[test]
fn comptime_type_param_rechecks_computed_receivers_per_instance() {
    // Execute the caller in the loop interpreter. The second receiver is
    // checked even if the Object does not contain a value of that type.
    let program = r#"
use meta.Object;
use meta.enums;

enum Shape { first(u32), }
enum Other { first(bool), }

pure comptime fn read(obj: Object, comptime T: Type) -> ?T {
    obj.get(.a, T)
}

pure comptime fn probe(comptime E: Type) -> bool {
    const field = enums.VariantFieldType(E, 0usize, 0usize);
    var obj: Object = {};
    obj = obj.appended(7u32, .key = .a);
    read(obj, field) match {
        fv? => {
            let _ = fv.as(ComptimeClone).clone();
            true
        },
        null => false,
    }
}

pure comptime fn exercise() -> bool {
    var count = 0usize;
    while count < 2usize {
        if not probe(Shape) or probe(Other) { return false; }
        count = count + 1usize;
    }
    true
}
pub fn main() -> i32 {
    const ok = exercise();
    if ok { 0 } else { 1 }
}
"#;
    build_and_run_ok("comptime_recheck_receiver", program);
    let invalid = program.replace(
        "enum Other { first(bool), }",
        "struct Payload { id: u32, }\nenum Other { first(Payload), }",
    );
    let tag = "comptime_receiver_missing_impl";
    let case = TempCase::new(tag);
    let err = collect_check_err(tag, &case.write("main.fl", &invalid), &invalid);
    assert!(
        err.contains("E2237") && err.contains("Payload :- ComptimeClone"),
        "missing evidence for the second receiver: {err}"
    );

    let unbounded = program.replace("enums.VariantFieldType(E, 0usize, 0usize)", "E");
    let tag = "comptime_receiver_without_bound";
    let case = TempCase::new(tag);
    let err = collect_check_err(tag, &case.write("main.fl", &unbounded), &unbounded);
    assert!(
        err.contains("E2237") && err.contains("E :- ComptimeClone"),
        "a bare parameter still requires a bound: {err}"
    );
}

#[test]
fn issue_0008_pattern_enum_and_ptr_enum_match_e2e() {
    let positive_source = r#"
use std.prelude.*;
use std.text.utf8.{Utf8Byte, utf8_byte, utf8_len, decode_hex_digit, parse_hex4_bytes};

-- #3: constant-only `^attrs.layout.discrete_tag` enum (no `0b...` variants)
^attrs.layout.base_type(u8)
^attrs.layout.width(8usize)
^attrs.layout.discrete_tag
enum DelimByte {
    tab = 0x09,
    lf = 0x0A,
    space = 0x20,
    colon = 0x3A,
}

-- #4: grouped variants containing bit-pattern variants (exhaustive 16-bit)
^attrs.layout.base_type(u16)
^attrs.layout.width(16usize)
^attrs.layout.discrete_tag
enum GroupedUtf16 {

    surrogate.{
        high: 0b110110 (payload: BitVec<10>),
        low: 0b110111 (payload: BitVec<10>),
    },
    bmp_0: 0b0 (bits: BitVec<15>),
    bmp_10: 0b10 (bits: BitVec<14>),
    bmp_1100: 0b1100 (bits: BitVec<12>),
    bmp_11010: 0b11010 (bits: BitVec<11>),
    bmp_111: 0b111 (bits: BitVec<13>),
}

pure fn classify_delim(b: u8) -> i32 {
    let d? = DelimByte.try_from(b) else { return 0i32; };
    d match {
        .tab => 1i32,
        .lf => 2i32,
        .space => 3i32,
        .colon => 4i32,
    }
}

pure fn classify_u16_leaf(u: u16) -> u32 {
    let unit: GroupedUtf16 = u.as(GroupedUtf16);
    unit match {
        .surrogate.high { payload: h } => 10000u32 + h.as(u32),
        .surrogate.low { payload: l } => 20000u32 + l.as(u32),
        _ => 0u32,
    }
}

pure fn is_surrogate_group(u: u16) -> bool {
    let unit = u.as(GroupedUtf16);
    unit match {
        .surrogate => true,
        _ => false,
    }
}

pure fn test_exhaustive_bv_as(b: u8) -> u32 {
    let bv = b'bitvec[0..8];
    let ub = bv.as(Utf8Byte);
    ub match {
        .ascii { bits } => bits.as(u32),
        _ => 999u32,
    }
}

-- #6: Direct `match` on `*Enum` with non-Copy payload (String) and wildcard drop safety
enum Node {
    null_val,
    bool_val(bool),
    text_val(String),
    pair_val(i32, String),
}

impl Node {
    fn tag_score(*self) -> i32 {
        self match {
            .null_val => 10i32,
            .bool_val(true) => 21i32,
            .bool_val(false) => 20i32,
            .text_val(s) => 30i32 + s.len().as(i32),
            .pair_val(n, _) => 40i32 + n.*,
        }
    }
}

fn match_ptr_pattern_enum(p: *Utf8Byte) -> u32 {
    p match {
        .ascii { bits } => bits.as(u32),
        .lead2 { bits } => 100u32 + bits.as(u32),
        _ => 0u32,
    }
}

pub fn main() -> i32 {
    -- #1 + #5: std.text.utf8 pure conversions across package boundary
    if utf8_len(0x41u32) != 1usize { return 1i32; }
    if utf8_len(0xD800u32) != 0usize { return 2i32; }
    if test_exhaustive_bv_as(0x41u8) != 65u32 { return 3i32; }
    let h4? = parse_hex4_bytes(0x31u8, 0x41u8, 0x62u8, 0x46u8) else { return 4i32; };
    if h4 != 0x1ABFu32 { return 5i32; }
    if decode_hex_digit(0x7Au8) != null { return 6i32; }

    -- #3: constant-only `.discrete_tag true` enum
    if classify_delim(0x09u8) != 1i32 { return 10i32; }
    if classify_delim(0x0Au8) != 2i32 { return 11i32; }
    if classify_delim(0x20u8) != 3i32 { return 12i32; }
    if classify_delim(0x3Au8) != 4i32 { return 13i32; }
    if classify_delim(0x00u8) != 0i32 { return 14i32; }
    if classify_delim(0x01u8) != 0i32 { return 15i32; }

    -- #4: grouped bit-pattern variants (whole group + leaf destructuring + construction)
    if not is_surrogate_group(0xD83Du16) { return 20i32; }
    if not is_surrogate_group(0xDE00u16) { return 21i32; }
    if is_surrogate_group(0x0041u16) { return 22i32; }
    if classify_u16_leaf(0xD83Du16) != 10061u32 { return 23i32; }
    if classify_u16_leaf(0xDE00u16) != 20512u32 { return 24i32; }
    if classify_u16_leaf(0x0041u16) != 0u32 { return 25i32; }
    let constructed = GroupedUtf16.surrogate.high(.payload = 0x3Du16'bitvec[0..10]);
    if constructed.as(u16) != 0xD83Du16 { return 26i32; }

    -- #6: Direct `*Enum` match on non-Copy enum (borrowed payloads, no double-free)
    var n0 = Node.null_val;
    var n1 = Node.bool_val(true);
    var n2 = Node.bool_val(false);
    var s3 = String.from_str("hello")! { _ => return 38i32 };
    var s4 = String.from_str("world")! { _ => return 39i32 };
    var n3 = Node.text_val(s3);
    var n4 = Node.pair_val(7i32, s4);
    if n0.ref.tag_score() != 10i32 { return 30i32; }
    if n1.ref.tag_score() != 21i32 { return 31i32; }
    if n2.ref.tag_score() != 20i32 { return 32i32; }
    if n3.ref.tag_score() != 35i32 { return 33i32; }
    if n4.ref.tag_score() != 47i32 { return 34i32; }
    -- Call again to verify n3/n4 payloads were borrowed, not moved or dropped!
    if n3.ref.tag_score() != 35i32 { return 35i32; }
    if n4.ref.tag_score() != 47i32 { return 36i32; }

    -- #6: Direct `*PatternEnum` match
    var ub = utf8_byte(0x42u8);
    if match_ptr_pattern_enum(ub.ref) != 66u32 { return 37i32; }

    0i32
}
"#;
    build_and_run_ok("issue_0008_pattern_enum_pos", positive_source);

    with_reject_batch("issue_0008_pattern_enum_rej", || {
        assert_rejects_semantic(
            "non_exhaustive_pattern_enum_as_rejected",
            r#"
use std.text.utf8.AsciiHexByte;

pub fn main() -> i32 {
    let x = 0x30u8.as(AsciiHexByte);
    let _ = x;
    0i32
}
"#,
            &["E2269", "try_from"],
        );
    });
}

#[test]
fn issue_0008_pattern_enum_borrowed_literals_read_one_layer() {
    build_and_run_ok(
        "borrowed_field_literal",
        r#"
enum Flag {
    enabled(bool),
    level { value: i32 },
}

fn score(flag: *Flag) -> i32 {
    flag match {
        .enabled(true) => 1,
        .enabled(false) => 0,
        .level { value: -2i32 } => 2,
        .level { value } => value.*,
    }
}

pub fn main() -> i32 {
    var a = Flag.enabled(false);
    var b = Flag.enabled(true);
    var c = Flag.level { value: -2i32 };
    var d = Flag.level { value: 4i32 };
    score(a.ref) + score(b.ref) + score(c.ref) + score(d.ref) - 7
}
"#,
    );

    with_reject_batch("borrowed_field_literal_rejections", || {
        assert_rejects_semantic(
            "borrowed_nested_address",
            r#"
enum Flag { enabled(*bool), }
pub fn score(flag: *Flag) -> i32 {
    flag match { .enabled(true) => 1, _ => 0 }
}
"#,
            &["E2202"],
        );
        assert_rejects_semantic(
            "borrowed_wrong_literal",
            r#"
enum Flag { enabled(bool), }
pub fn score(flag: *Flag) -> i32 {
    flag match { .enabled(1i32) => 1, _ => 0 }
}
"#,
            &["E2202"],
        );
        assert_rejects_semantic(
            "borrowed_incomplete_bool",
            r#"
enum Flag { enabled(bool), }
pub fn score(flag: *Flag) -> i32 {
    flag match { .enabled(true) => 1 }
}
"#,
            &["E2301"],
        );
    });
}

#[test]
fn issue_0009_dual_variadic_and_c_abi_struct_e2e() {
    let positive_source = r#"
use std.prelude.*;
use std.ffi.c;

-- #4: C-ABI struct layout (`^attrs.abi(.c)` on `struct`) + forwarded ABI constructor
^attrs.abi(.c)
struct CNode {
    tag: u8,
    val: u64,
    flag: u8,
}

const my_export_attr = attrs.abi(.c);

^my_export_attr
fn exported_helper(x: i32) -> i32 {
    x + 1i32
}

-- #1: Dual variadic routing (`VariadicCollector` + `ExtendedVariadicCollector`)
pure comptime fn count_dual(
    ...items: meta.List<str>,
    ...props: meta.Map<Symbol, i32>,
) -> i32 {
    var acc: i32 = items.len().as(i32) * 100i32;
    let entries = props.entries();
    for entry in entries {
        acc = acc + entry.value;
    }
    acc
}

const dual_score_chained: i32 = count_dual("a", "b") { alpha: 10i32, beta: 25i32 };
const dual_score_extended: i32 = count_dual { "only", x: 7i32, y: 8i32 };

const DynLibM: Type = c.DynamicLink {
    sin: fn(f64) -> f64,
    sqrt: fn(f64) -> f64,
} match {
    t! => t,
    error _ => c.void,
};

const StaticLibM: Type = c.StaticLink("m") {
    sin: fn(f64) -> f64,
    cos: c.func(f64, f64, .weak = true),
} match {
    t! => t,
    error _ => c.void,
};

const StaticLibMExtended: Type = c.StaticLink {
    "m",
    sin: fn(f64) -> f64,
} match {
    t! => t,
    error _ => c.void,
};

pub fn main() -> i32 {
    -- Verify C-ABI struct layout preserves declared field order & C padding
    if Type.size_of(CNode) != 24usize { return 1i32; }
    if Type.align_of(CNode) != 8usize { return 2i32; }
    if Type.field_offset_of(CNode, .tag) != 0usize { return 3i32; }
    if Type.field_offset_of(CNode, .val) != 8usize { return 4i32; }
    if Type.field_offset_of(CNode, .flag) != 16usize { return 5i32; }
    if exported_helper(41i32) != 42i32 { return 6i32; }

    -- Verify dual variadic collection (both chained `f(...) { ... }` and extended `f { ..., k: v }`)
    if dual_score_chained != 235i32 { return 10i32; }
    if dual_score_extended != 115i32 { return 11i32; }

    -- Verify DynamicLink & StaticLink synthesized struct layouts from `symbols: meta.Map<Symbol, Any>`
    -- DynLibM: __handle (DynamicLib = 8B) + __sym_sin (fn ptr = 8B) + __sym_sqrt (fn ptr = 8B) = 24B
    if Type.size_of(DynLibM) != 24usize { return 20i32; }
    -- StaticLibM / StaticLibMExtended: zero-sized static namespace types with direct C methods
    if Type.size_of(StaticLibM) != 0usize { return 21i32; }
    if Type.size_of(StaticLibMExtended) != 0usize { return 22i32; }
    let cos_fn? = StaticLibM.cos() else { return 23i32; };
    if unsafe { cos_fn(0.0) } < 0.99 { return 24i32; }
    if unsafe { StaticLibMExtended.sin(0.0) } > 0.01 { return 25i32; }

    0i32
}
"#;
    build_and_run_ok("issue_0009_dual_variadic_pos", positive_source);

    with_reject_batch("issue_0009_dual_variadic_rej", || {
        assert_rejects_semantic(
            "dynamic_link_rejects_positional_arg",
            r#"
use std.ffi.c;

const BadDyn: Type = c.DynamicLink("libm.so.6") {
    sin: fn(f64) -> f64,
} match {
    t! => t,
    error _ => c.void,
};

pub fn main() -> i32 {
    let _ = Type.size_of(BadDyn);
    0i32
}
"#,
            &["E2267", "0 positional arguments"],
        );
    });
}

#[test]
fn issue_0008_dst_pattern_enum_e2e() {
    let positive_source = r#"
use std.prelude.*;

^attrs.layout.base_type(u8)
^attrs.layout.discrete_tag
^attrs.layout.dst
enum Utf8CodePoint {

    one: 0b0 (ascii: BitVec<7>),
    two: 0b110 (ys: BitVec<5>) 10 (zs: BitVec<6>),
    three: 0b1110 (xs: BitVec<4>) 10 (ys: BitVec<6>) 10 (zs: BitVec<6>),
    four: 0b11110 (ws: BitVec<3>) 10 (xs: BitVec<6>) 10 (ys: BitVec<6>) 10 (zs: BitVec<6>),
}

impl Utf8CodePoint {
    fn decode_struct_pat(*self) -> Tuple<u32, usize> {
        self'dst_deref match {
            .one { ascii } => (ascii.as(u32), 1usize),
            .two { ys, zs } => ((ys ++ zs).as(u32), 2usize),
            .three { xs, ys, zs } => ((xs ++ ys ++ zs).as(u32), 3usize),
            .four { ws, xs, ys, zs } => ((ws ++ xs ++ ys ++ zs).as(u32), 4usize),
            _ => (0xFFFF_FFFFu32, 0usize),
        }
    }

    fn decode_tuple_pat(*self) -> Tuple<u32, usize> {
        self match {
            .one(ascii) => (ascii.as(u32), 1usize),
            .two(ys, zs) => ((ys ++ zs).as(u32), 2usize),
            .three(xs, ys, zs) => ((xs ++ ys ++ zs).as(u32), 3usize),
            .four(ws, xs, ys, zs) => ((ws ++ xs ++ ys ++ zs).as(u32), 4usize),
            _ => (0xFFFF_FFFFu32, 0usize),
        }
    }
}

pub fn main() -> i32 {
    -- "Aé中😀" = 1 + 2 + 3 + 4 = 10 UTF-8 bytes
    let s = "Aé中😀";
    let base = unsafe { s.ptr() };

    let p0 = unsafe { base.as(*Utf8CodePoint) };
    let (cp0, len0) = p0.decode_struct_pat();
    if cp0 != 0x41u32 or len0 != 1usize { return 1i32; }

    let p1 = unsafe { base.padding_add(1usize).as(*Utf8CodePoint) };
    let (cp1, len1) = p1.decode_struct_pat();
    if cp1 != 0xE9u32 or len1 != 2usize { return 2i32; }

    let p2 = unsafe { base.padding_add(3usize).as(*Utf8CodePoint) };
    let (cp2, len2) = p2.decode_struct_pat();
    if cp2 != 0x4E2Du32 or len2 != 3usize { return 3i32; }

    let p3 = unsafe { base.padding_add(6usize).as(*Utf8CodePoint) };
    let (cp3, len3) = p3.decode_struct_pat();
    if cp3 != 0x1F600u32 or len3 != 4usize { return 4i32; }

    -- Also verify tuple-style destructuring & direct `*DstEnum` match
    let (tcp2, tlen2) = p2.decode_tuple_pat();
    if tcp2 != 0x4E2Du32 or tlen2 != 3usize { return 5i32; }
    let (tcp3, tlen3) = p3.decode_tuple_pat();
    if tcp3 != 0x1F600u32 or tlen3 != 4usize { return 6i32; }

    -- Invalid UTF-8 lead byte (single byte buffer; verifies prefix-safe loading!)
    var bad: u8 = 0xFFu8;
    let pbad = unsafe { bad.ref.as(*Utf8CodePoint) };
    let (bcp, blen) = pbad.decode_struct_pat();
    if bcp != 0xFFFF_FFFFu32 or blen != 0usize { return 7i32; }

    0i32
}
"#;
    build_and_run_ok("issue_0008_dst_pattern_enum_pos", positive_source);

    with_reject_batch("issue_0008_dst_pattern_enum_rej", || {
        assert_rejects_semantic(
            "dst_pattern_enum_non_multiple_width",
            r#"
^attrs.layout.base_type(u8)
^attrs.layout.discrete_tag
^attrs.layout.dst
enum BadWidthDst {

    ok: 0b0 (a: BitVec<7>),
    bad: 0b10 (x: BitVec<8>),
}
pub fn main() -> i32 { 0i32 }
"#,
            &["E2105", "multiple of base width"],
        );
        assert_rejects_semantic(
            "dst_pattern_enum_overlapping_prefix",
            r#"
^attrs.layout.base_type(u8)
^attrs.layout.discrete_tag
^attrs.layout.dst
enum BadPrefixDst {

    short: 0b11 (a: BitVec<6>),
    long: 0b110 (ys: BitVec<5>) 10 (zs: BitVec<6>),
}
pub fn main() -> i32 { 0i32 }
"#,
            &["E2105", "overlaps"],
        );
    });
}

#[test]
fn issue_0009_c_abi_fn_ptr_and_variadic_e2e() {
    let positive_source = r#"
use std.prelude.*;
use std.ffi.c;

^attrs.abi(.c)
unsafe fn snprintf(buf: *u8, size: usize, fmt: *u8, ...args: Any) -> i32;

^attrs.abi(.c)
fn c_add_pair(a: i32, b: i32) -> i32 {
    a + b
}

pub fn main() -> i32 {
    -- 1. Direct C variadic call (`snprintf`) with `i32`, `f32` (promoted to `f64`), and C string
    var buf = Array<u8, 64usize>.from_repeat(0u8);
    let fmt = "%s:%d:%.2f\0";
    let tag = "hi\0";
    let fval: f32 = 3.5f32;
    let n = unsafe {
        let fmt_p = builtin.mem.raw_ptr(u8, builtin.text.str_data_addr(fmt));
        let tag_p = builtin.mem.raw_ptr(u8, builtin.text.str_data_addr(tag));
        snprintf(buf.as_mut_ptr(), 64usize, fmt_p, tag_p, 42i32, fval)
    };
    if n != 10i32 { return 1i32; }
    let s = unsafe {
        let sl = Slice<u8>.from_raw_parts(buf.as_ptr().addr(), n.as(usize));
        builtin.text.from_utf8_unchecked(sl.ref)
    };
    if s != "hi:42:3.50" { return 2i32; }

    -- 2. Indirect call through `^attrs.abi(.c) unsafe fn(...)` function pointer (variadic!)
    let fp_snprintf: ^attrs.abi(.c) unsafe fn(*u8, usize, *u8, ...args: Any) -> i32 = snprintf;
    var buf2 = Array<u8, 64usize>.from_repeat(0u8);
    let fmt2 = "v=%u\0";
    let small: u8 = 7u8;
    let n2 = unsafe {
        let fmt2_p = builtin.mem.raw_ptr(u8, builtin.text.str_data_addr(fmt2));
        fp_snprintf(buf2.as_mut_ptr(), 64usize, fmt2_p, small)
    };
    if n2 != 3i32 { return 3i32; }
    let s2 = unsafe {
        let sl2 = Slice<u8>.from_raw_parts(buf2.as_ptr().addr(), n2.as(usize));
        builtin.text.from_utf8_unchecked(sl2.ref)
    };
    if s2 != "v=7" { return 4i32; }

    -- 3. Indirect call through `^attrs.abi(.c) unsafe fn(...)` pointer to a Flurry C-ABI function
    --    (safe `^attrs.abi(.c) fn` coerces to `^attrs.abi(.c) unsafe fn`)
    let fp_add: ^attrs.abi(.c) unsafe fn(i32, i32) -> i32 = c_add_pair;
    let sum = unsafe { fp_add(19i32, 23i32) };
    if sum != 42i32 { return 5i32; }

    -- 4. Dynamic `dlsym` symbol cast directly to `^attrs.abi(.c) unsafe fn(f64) -> f64`
    var libm = c.DynamicLib.open("libm.so.6") match {
        l! => l,
        error _ => return 6i32,
    };
    let sin_fn = unsafe {
        libm.require_symbol("sin", ^attrs.abi(.c) unsafe fn(f64) -> f64)
    } match {
        f! => f,
        error _ => return 7i32,
    };
    let y = unsafe { sin_fn(0.5) };
    if y < 0.47 or y > 0.49 { return 8i32; }

    0i32
}
"#;
    build_and_run_ok("issue_0009_c_abi_fn_ptr_and_variadic_pos", positive_source);

    with_reject_batch("issue_0009_c_abi_fn_ptr_and_variadic_rej", || {
        assert_rejects_semantic(
            "c_abi_unsafe_fn_ptr_outside_unsafe",
            r#"
fn call_outside(f: ^attrs.abi(.c) unsafe fn(i32) -> i32) -> i32 {
    f(1i32)
}
pub fn main() -> i32 { 0i32 }
"#,
            &["E2262", "unsafe"],
        );
        assert_rejects_semantic(
            "c_abi_fn_ptr_abi_mismatch",
            r#"
^attrs.abi(.c)
fn c_id(x: i32) -> i32 { x }
pub fn main() -> i32 {
    let f: ^attrs.abi(.win64) fn(i32) -> i32 = c_id;
    let _ = f;
    0i32
}
"#,
            &["E2202", "mismatch"],
        );
    });
}

#[test]
fn issue_0009_static_and_dynamic_link_e2e() {
    let positive_source = r#"
use std.prelude.*;
use std.ffi.c;

const DynLibM = c.DynamicLink {
    sin: fn(f64) -> f64,
    cos: c.func(f64, f64),
    missing_sym: c.func(i32, .weak = true),
}.expect("valid dynamic libm descriptor");

const DynLibC = c.DynamicLink {
    malloc: fn(usize) -> c.Ptr<c.void>,
    free: fn(c.Ptr<c.void>) -> void,
    getenv: c.func(c.ConstPtr<u8>, c.ConstPtr<u8>),
}.expect("valid dynamic libc descriptor");

const StaticLibM = c.StaticLink("m") {
    sin: fn(f64) -> f64,
    c_cos: c.func(f64, f64, .link_name = "cos"),
    missing_weak: c.func(i32, .weak = true),
}.expect("valid static libm descriptor");

const StaticLibC = c.StaticLink("c") {
    malloc: fn(usize) -> c.Ptr<c.void>,
    free: fn(c.Ptr<c.void>) -> void,
    getenv: c.func(c.ConstPtr<u8>, c.ConstPtr<u8>),
    snprintf: c.func(i32, c.Ptr<u8>, usize, c.ConstPtr<u8>, .variadic = true),
}.expect("valid static libc descriptor");

pub fn main() -> i32 {
    -- 1. DynamicLink: instantiate("libm.so.6"), call sin/cos, verify weak symbol is null
    var lm = DynLibM.instantiate("libm.so.6") match {
        l! => l,
        error _ => return 1i32,
    };
    let s1 = unsafe { lm.sin(0.5) };
    if s1 < 0.47 or s1 > 0.49 { return 2i32; }
    let c1 = unsafe { lm.cos(0.0) };
    if c1 < 0.99 or c1 > 1.01 { return 3i32; }
    if lm.missing_sym != null { return 4i32; }

    -- 2. DynamicLink: auto ?c.Ptr<T> / ?c.ConstPtr<T> null check on malloc & getenv
    var lc = DynLibC.instantiate("libc.so.6") match {
        l! => l,
        error _ => return 5i32,
    };
    let mp = unsafe { lc.malloc(64usize) } match {
        p? => p,
        null => return 6i32,
    };
    unsafe { lc.free(mp) };

    let miss_env = "__FLURRY_DEFINITELY_MISSING_ENV_VAR_999__\0";
    let env_p = unsafe {
        c.ConstPtr<u8>.from_raw_unchecked(builtin.text.str_data_addr(miss_env))
    };
    let got_env = unsafe { lc.getenv(env_p) };
    if got_env != null { return 7i32; }

    -- 3. StaticLink("m"): -lm directive, direct sin, custom link_name cos, ExternalWeakLinkage null
    let s2 = unsafe { StaticLibM.sin(0.5) };
    if s2 < 0.47 or s2 > 0.49 { return 8i32; }
    let c2 = unsafe { StaticLibM.c_cos(0.0) };
    if c2 < 0.99 or c2 > 1.01 { return 9i32; }
    if StaticLibM.missing_weak() != null { return 10i32; }

    -- 4. StaticLink("c"): auto ?Ptr<T> null check + C variadic snprintf
    let smp = unsafe { StaticLibC.malloc(32usize) } match {
        p? => p,
        null => return 11i32,
    };
    unsafe { StaticLibC.free(smp) };
    if unsafe { StaticLibC.getenv(env_p) } != null { return 12i32; }

    var buf = Array<u8, 64usize>.from_repeat(0u8);
    let fmt = "k=%d\0";
    let n = unsafe {
        let bp = c.Ptr<u8>.from_flurry_ptr(buf.as_mut_ptr());
        let fp = c.ConstPtr<u8>.from_raw_unchecked(builtin.text.str_data_addr(fmt));
        StaticLibC.snprintf(bp, 64usize, fp, 77i32)
    };
    if n != 4i32 { return 13i32; }
    let out = unsafe {
        let sl = Slice<u8>.from_raw_parts(buf.as_ptr().addr(), n.as(usize));
        builtin.text.from_utf8_unchecked(sl.ref)
    };
    if out != "k=77" { return 14i32; }

    0i32
}
"#;
    build_and_run_ok("issue_0009_static_and_dynamic_link_pos", positive_source);
}

#[test]
fn unsafe_trait_evidence_and_member_contracts() {
    assert_check_ok(
        "unsafe_trait",
        r#"
pub unsafe trait Valid { pure fn valid(self) -> bool; }
struct Id { raw: u32 }
unsafe impl Valid for Id { pure fn valid(self) -> bool = self.raw != 0u32; }
fn main() -> bool { let id = Id { raw: 1u32 } id.valid() }
"#,
    );
    assert_rejects_semantic(
        "missing_unsafe_impl",
        r#"
unsafe trait Valid {}
struct Id {}
impl Valid for Id {}
fn main() {}
"#,
        &["requires `unsafe impl`"],
    );
    assert_rejects_semantic(
        "unsafe_derive_tail",
        r#"
unsafe trait Valid {}
struct Id { raw: u32 }
derive Clone, Copy, Valid for Id;
fn main() {}
"#,
        &["requires `unsafe derive`"],
    );
    assert_rejects_semantic(
        "safe_trait_unsafe_impl",
        r#"
trait Valid {}
struct Id {}
unsafe impl Valid for Id {}
fn main() {}
"#,
        &["only an unsafe trait"],
    );
    assert_rejects_semantic(
        "impl_loses_purity",
        r#"
trait Valid { pure fn valid(self) -> bool; }
struct Id { raw: u32 }
impl Valid for Id { fn valid(self) -> bool = true; }
fn main() {}
"#,
        &["must be implemented as `pure fn`"],
    );
    assert_rejects_semantic(
        "unsafe_member_boundary",
        r#"
unsafe trait Valid { unsafe fn unchecked() -> Self; }
struct Id {}
unsafe impl Valid for Id { fn unchecked() -> Self { Id {} } }
fn main() {}
"#,
        &["unsafe fn` boundary"],
    );
    assert_rejects_semantic(
        "unsafe_marker_without_strategy",
        r#"
unsafe trait Valid {}
struct Id { raw: u32 }
unsafe derive Clone, Copy, Valid for Id;
fn main() {}
"#,
        &["no default derivation strategy"],
    );
    assert_check_ok(
        "unsafe_derived_marker",
        r#"
unsafe trait Valid {}
^attrs.derivation.default
derive fn valid_marker for Valid {}
struct Id { raw: u32 }
unsafe derive Clone, Copy, Valid for Id;
fn main() {}
"#,
    );
}

#[test]
fn issue_0010_option_case_niche_and_trait_case_e2e() {
    let positive_source = r#"
use std.prelude.*;
use std.ffi.c;
use builtin.mem.NonNull;

-- 1. Custom non-zero sentinel OptionCase (`0xFFFF_FFFFu32` is null; `0u32` is valid some!)
struct Handle {
    id: u32,
}

derive Clone, Copy, Eq for Handle;

unsafe impl OptionCase for Handle {
    pure fn option_case_is_some(*self) -> bool {
        self.id.* != 0xFFFF_FFFFu32
    }

    unsafe fn option_case_null() -> Self {
        Handle { id: 0xFFFF_FFFFu32 }
    }
}

-- 2. Default derived `OptionCase` (`all_zero_null`)
struct StrId {
    raw: u32,
}

derive Clone, Copy, Eq for StrId;
unsafe derive OptionCase for StrId;

-- 3. Abstract `case` member declaration inside a `trait` body
trait TaggedView {
    case some(x: u32) -> ?Self;
}

struct BoxedU32 {
    v: u32,
}

impl TaggedView for BoxedU32 {
    case some(x: u32) -> ?Self {
        return null while x == 0u32;
        BoxedU32 { v: x }
    }
}

-- 4. Direct C-ABI nullable pointer return (`?c.ConstPtr<u8>` is 8 bytes, matches `const char*`)
mod libc_direct {
    use std.ffi.c;

    ^attrs.abi(.c)
    pub fn getenv(name: c.ConstPtr<u8>) -> ?c.ConstPtr<u8>;
}

pub fn main() -> i32 {
    -- Zero-overhead niche layout sizes & alignments
    if Type.size_of(?c.Ptr<u8>) != 8usize { return 1i32; }
    if Type.align_of(?c.Ptr<u8>) != 8usize { return 2i32; }
    if Type.size_of(?c.ConstPtr<u8>) != 8usize { return 3i32; }
    if Type.size_of(?NonNull<u8>) != 8usize { return 4i32; }
    if Type.size_of(?Handle) != 4usize { return 5i32; }
    if Type.size_of(?StrId) != 4usize { return 6i32; }
    if not Type.has_niche(c.Ptr<u8>) { return 7i32; }
    if not Type.has_niche(Handle) { return 8i32; }

    -- Custom non-zero sentinel OptionCase (`0` is some, `null` is 0xFFFF_FFFF)
    let h_none: ?Handle = null;
    let h_zero: ?Handle = Handle { id: 0u32 };
    let h_seven: ?Handle = Handle { id: 7u32 };
    if h_none != null { return 9i32; }
    if h_zero == null { return 10i32; }
    if h_zero == h_seven { return 11i32; }
    let z_id = h_zero match {
        h? => h.id,
        null => return 12i32,
    };
    if z_id != 0u32 { return 13i32; }
    let none_ok = h_none match {
        _? => false,
        null => true,
    };
    if not none_ok { return 14i32; }

    -- Derived `all_zero_null` OptionCase (`StrId`)
    let s_none: ?StrId = null;
    let s_val: ?StrId = StrId { raw: 42u32 };
    if s_none != null { return 15i32; }
    let raw_got = s_val match {
        v? => v.raw,
        null => return 16i32,
    };
    if raw_got != 42u32 { return 17i32; }

    -- Direct C-ABI 8-byte `?c.ConstPtr<u8>` interop with `libc::getenv`
    let missing_name = "__FLURRY_OPTION_CASE_MISSING_999__\0";
    let missing_p = unsafe {
        c.ConstPtr<u8>.from_raw_unchecked(builtin.text.str_data_addr(missing_name))
    };
    let res_miss = unsafe { libc_direct.getenv(missing_p) };
    if res_miss != null { return 18i32; }

    let path_name = "PATH\0";
    let path_p = unsafe {
        c.ConstPtr<u8>.from_raw_unchecked(builtin.text.str_data_addr(path_name))
    };
    let res_path = unsafe { libc_direct.getenv(path_p) };
    let got_path = res_path match {
        p? => p,
        null => return 19i32,
    };
    if got_path.addr() == 0usize { return 20i32; }

    -- Abstract trait `case` implementation
    let b0 = BoxedU32.some(0u32);
    if b0 != null { return 21i32; }
    let b9 = BoxedU32.some(9u32) match {
        b? => b.v,
        null => return 22i32,
    };
    if b9 != 9u32 { return 23i32; }

    0i32
}
"#;
    build_and_run_ok("issue_0010_option_case_niche_pos", positive_source);
}

#[test]
fn issue_0010_implicit_passing_and_try_variadic_e2e() {
    let positive_source = r#"
use std.prelude.*;

-- 1. Built-in `ImplicitPassing` call-site metadata (`__caller__`, `__module__`, `__package__`, `__file__`, `__line__`)
fn capture_caller(implicit __caller__: str) -> str {
    __caller__
}

fn capture_meta(
    implicit __caller__: str,
    implicit __module__: str,
    implicit __package__: str,
    implicit __file__: str,
    implicit __line__: u32,
) -> Tuple<str, str, str, str, u32> {
    (__caller__, __module__, __package__, __file__, __line__)
}

fn helper_caller() -> str {
    capture_caller()
}

-- 2. Custom user `impl ImplicitPassing<.magic_code> for MagicCode`
struct MagicCode {
    val: u32,
}

impl ImplicitPassing<.magic_code> for MagicCode {
    assoc ArgType: Type = MagicCode;

    pure comptime fn pass(
        caller: Context,
        callee: Context,
        calling: CallDescription,
    ) -> < |- MagicCode > {
        let v = MagicCode { val: 1337u32 };
        '( v )
    }
}

fn read_magic(base: u32, implicit magic_code: MagicCode) -> u32 {
    base + magic_code.val
}

-- 3. Default-allocator `Vec` uses the infallible `VariadicCollector`
fn sum_vec(...xs: Vec<i32>) -> i32 {
    var acc: i32 = 0i32;
    var i: usize = 0usize;
    while i < xs.len() {
        acc = acc + xs.get(i).unwrap_or(0i32);
        i = i + 1usize;
    }
    acc
}

-- 4. Custom fallible `TryVariadicCollector` that fails when > 3 args are passed
enum BagErr {
    TooMany,
}

struct BoundedBag {
    sum: i32,
    count: i32,
}

impl TryVariadicCollector for BoundedBag {
    assoc Tmp: for<S: Type> Type = |_s: Type| -> Type { void };
    assoc Err: Type = BagErr;

    fn try_variadic_init() -> Tmp<S> where S {
        ()
    }

    fn try_variadic_collect(_tmp: *Tmp<S>, args: S) -> !BagErr Self where S {
        inline if Type.predicates.is_tuple(S) {
            var acc: i32 = 0i32;
            var n: i32 = 0i32;
            inline for (_idx, elem) in args'tuple_indexed {
                inline if elem'type == i32 {
                    acc = acc + elem;
                    n = n + 1i32;
                } else {
                    assumes false;
                }
            }
            if n > 3i32 {
                return error BagErr.TooMany;
            }
            BoundedBag { sum: acc, count: n }
        } else {
            BoundedBag { sum: 0i32, count: 0i32 }
        }
    }
}

fn consume_bag(hits: *i32, ...bag: BoundedBag) -> i32 {
    hits.* = hits.* + 1i32;
    bag.sum * 10i32 + bag.count
}

-- 5. Custom runtime infallible `VariadicCollector`
struct SumPack {
    total: i32,
}

impl VariadicCollector for SumPack {
    assoc Tmp: for<S: Type> Type = |_s: Type| -> Type { i32 };

    fn variadic_init() -> Tmp<S> where S {
        5i32
    }

    fn variadic_collect(tmp: *Tmp<S>, args: S) -> Self where S {
        var acc: i32 = tmp.*;
        inline if Type.predicates.is_tuple(S) {
            inline for (_idx, elem) in args'tuple_indexed {
                inline if elem'type == i32 {
                    acc = acc + elem;
                } else {
                    assumes false;
                }
            }
        }
        SumPack { total: acc }
    }
}

fn add_pack(...p: SumPack) -> i32 {
    p.total
}

pub fn main() -> i32 {
    -- Built-in `ImplicitPassing` checks
    if capture_caller() != "main" { return 1i32; }
    if helper_caller() != "helper_caller" { return 2i32; }
    if capture_caller(.__caller__ = "explicit_override") != "explicit_override" { return 3i32; }

    let (c1, m1, p1, f1, l1) = capture_meta();
    let (c2, _m2, _p2, f2, l2) = capture_meta();
    if c1 != "main" or c2 != "main" { return 4i32; }
    if m1.len() == 0usize { return 5i32; }
    if p1.len() == 0usize { return 6i32; }
    if f1.len() == 0usize or f1 != f2 { return 7i32; }
    if l1 == 0u32 or l2 != l1 + 1u32 { return 8i32; }

    -- Custom user `ImplicitPassing<.magic_code>`
    if read_magic(10u32) != 1347u32 { return 9i32; }
    if read_magic(10u32, .magic_code = MagicCode { val: 5u32 }) != 15u32 { return 10i32; }

    -- Default-allocator `Vec` uses the infallible `VariadicCollector`
    let s1: i32 = sum_vec(10i32, 20i32, 30i32);
    if s1 != 60i32 { return 12i32; }

    let s0: i32 = sum_vec();
    if s0 != 0i32 { return 14i32; }

    -- Custom fallible `TryVariadicCollector` (success + error short-circuit without callee execution)
    var hits: i32 = 0i32;
    let b_ok = consume_bag(hits.ref, 2i32, 3i32, 4i32) match {
        v! => v,
        error _ => return 15i32,
    };
    if b_ok != 93i32 or hits != 1i32 { return 16i32; }

    let b_err = consume_bag(hits.ref, 1i32, 2i32, 3i32, 4i32) match {
        _! => return 17i32,
        error BagErr.TooMany => 1i32,
    };
    if b_err != 1i32 or hits != 1i32 { return 18i32; }

    -- Custom runtime `VariadicCollector` with non-void `Tmp` (`i32` initialized to 5)
    if add_pack(10i32, 20i32) != 35i32 { return 19i32; }
    if add_pack() != 5i32 { return 20i32; }

    0i32
}
"#;
    build_and_run_ok("issue_0010_implicit_and_try_variadic_pos", positive_source);

    // The default allocator removes AllocErr. The same call cannot be
    // treated as an error result even when no arguments are supplied.
    for (tag, args) in [("default_vec_empty", ""), ("default_vec_values", "1i32")] {
        let source = r#"
use std.prelude.*;
fn count(...xs: Vec<i32>) -> usize { xs.len() }
pub fn main() -> i32 {
    count(ARGS) match {
        v! => v.as(i32),
        error _ => 0,
    }
}
"#
        .replace("ARGS", args);
        assert_rejects_semantic(tag, &source, &["E2236"]);
    }

    let missing_implicit_source = r#"
fn needs_custom(implicit missing_tag: i32) -> i32 {
    missing_tag
}

pub fn main() -> i32 {
    needs_custom()
}
"#;
    let neg_case = TempCase::new("issue_0010_missing_implicit_passing_neg");
    let neg_entry = neg_case.write("main.fl", missing_implicit_source);
    let err_msg = collect_check_err(
        "issue_0010_missing_implicit_passing_neg",
        &neg_entry,
        missing_implicit_source,
    );
    assert!(
        err_msg.contains("ImplicitPassing"),
        "expected ImplicitPassing diagnostic, got:\n{err_msg}"
    );
}

#[test]
fn issue_0010_pattern_protocols_e2e() {
    let positive_source = r#"
use std.prelude.*;
use std.collections.HashMap;

-- 1. `ListPatternViewEndless` + `StableListPatternViewEndless`
struct CounterStream {
    start: i32,
}

impl ListPatternViewEndless for CounterStream {
    assoc Element: Type = i32;
    assoc Rest: Type = CounterStream;

    fn list_pattern_view_get_element(*self, comptime index: usize) -> i32 {
        self.start.* + index.as(i32)
    }

    fn list_pattern_view_rest(*self, comptime start: usize) -> CounterStream {
        CounterStream { start: self.start.* + start.as(i32) }
    }
}

unsafe impl StableListPatternViewEndless for CounterStream {}

-- 2. `RangePatternView` + `StableRangePatternView`
struct Score {
    val: i32,
}

derive Clone, Copy, Eq for Score;

impl RangePatternView for Score {
    assoc Bound: Type = i32;

    fn range_pattern_view_contains(*self, start: RangeEnd<i32>, end: RangeEnd<i32>) -> bool {
        let v = self.val.*;
        let lo_ok = start match {
            .unbounded => true,
            .inclusive(lo) => v >= lo,
            .exclusive(lo) => v > lo,
        };
        let hi_ok = end match {
            .unbounded => true,
            .inclusive(hi) => v <= hi,
            .exclusive(hi) => v < hi,
        };
        lo_ok and hi_ok
    }
}

unsafe impl StableRangePatternView for Score {}

fn classify_score(s: Score) -> i32 {
    s match {
        ..10i32 => 1i32,
        10i32..=20i32 => 2i32,
        21i32..30i32 => 3i32,
        30i32..=40i32 => 4i32,
        41i32.. => 5i32,
        _ => 0i32,
    }
}

-- 3. `StructPatternView` + `StableStructPatternView`
struct PackedPair {
    bits: u64,
}

pure comptime fn packed_pair_field_type(field: Symbol) -> Type {
    field match {
        .lo => u32,
        .hi => u32,
        _ => NoReturn,
    }
}

impl StructPatternView for PackedPair {
    assoc FieldType: pure comptime fn(Symbol) -> Type = packed_pair_field_type;

    fn struct_pattern_view_get(*self, comptime field: Symbol) -> FieldType(field) {
        inline if field == .lo {
            (self.bits.* % 10000u64).as(u32)
        } else {
            inline if field == .hi {
                (self.bits.* / 10000u64).as(u32)
            } else {
                assumes false;
                builtin.control.runtime_abort()
            }
        }
    }
}

unsafe impl StableStructPatternView for PackedPair {}

-- 4. Comptime `ConcatPatternView` on `str`, `ComptimeListPatternView` on `meta.List`,
--    `MapPatternView` on `meta.Map<Symbol, Integer>`, and builtin NF head patterns
pure comptime fn comptime_concat_test(s: str) -> str {
    s match {
        "pre_" ++ rest => rest,
        stem ++ "_suf" => stem,
        _ => "none",
    }
}

pure comptime fn comptime_list_test(xs: meta.List<Integer>) -> Integer {
    xs match {
        [a, b, ...rest] => a * 100 + b * 10 + rest.len(),
        [only] => only,
        [] => 0,
        _ => -1,
    }
}

pure comptime fn comptime_map_test() -> Integer {
    var m = meta.Map<Symbol, Integer>.empty();
    let _ = m.insert(.alpha, 7);
    let _ = m.insert(.beta, 13);
    let r1 = m match {
        { missing: v, ... } => v,
        { alpha: a, beta: b, ... } => a + b,
        _ => -1,
    };
    r1
}

enum SampleErr { Boom, }

pure comptime fn comptime_nf_type_size(target: Type) -> usize {
    target match {
        Tuple<A, B> => Type.size_of(A) + Type.size_of(B),
        Pointer<Pointee> => Type.size_of(Pointee) + 100usize,
        Optional<Inner> => Type.size_of(Inner) + 200usize,
        ErrorQualified<Errs, Val> => Type.size_of(Val) + Errs.len().as(usize) * 300usize,
        _ => 999usize,
    }
}

pub fn main() -> i32 {
    -- 1. Runtime `ListPatternView` on `Vec<i32>` & `Slice<i32>`
    var v = Vec<i32>.new();
    v.push(10i32);
    v.push(20i32);
    v.push(30i32);
    v.push(40i32);
    let list_r = v.ref match {
        [a, b] => a + b,
        [a, b, ...rest] => a + b + rest.len().as(i32),
        _ => return 1i32,
    };
    if list_r != 32i32 { return 2i32; }

    let sl = v.as_slice();
    let sl_r = sl match {
        [x0, x1, x2, x3] => x0 + x1 + x2 + x3,
        _ => return 3i32,
    };
    if sl_r != 100i32 { return 4i32; }

    -- 2. Runtime `ListPatternViewEndless`
    let stream = CounterStream { start: 5i32 };
    let (sa, sb, snext) = stream match {
        [a, b, ...tail] => (a, b, tail.start),
    };
    if sa != 5i32 or sb != 6i32 or snext != 7i32 { return 5i32; }

    -- 3. Runtime `RangePatternView` across all 5 range forms
    if classify_score(Score { val: 5i32 }) != 1i32 { return 6i32; }
    if classify_score(Score { val: 10i32 }) != 2i32 { return 7i32; }
    if classify_score(Score { val: 20i32 }) != 2i32 { return 8i32; }
    if classify_score(Score { val: 25i32 }) != 3i32 { return 9i32; }
    if classify_score(Score { val: 30i32 }) != 4i32 { return 10i32; }
    if classify_score(Score { val: 40i32 }) != 4i32 { return 11i32; }
    if classify_score(Score { val: 99i32 }) != 5i32 { return 12i32; }

    -- 4. Runtime `ConcatPatternView` on `str` (prefix, suffix, chained)
    let c1 = "hello_world" match {
        "hello_" ++ rest => rest,
        _ => return 13i32,
    };
    if c1 != "world" { return 14i32; }

    let c2 = "demo.fl" match {
        stem ++ ".fl" => stem,
        _ => return 15i32,
    };
    if c2 != "demo" { return 16i32; }

    let c3 = "[core]" match {
        "[" ++ inner ++ "]" => inner,
        _ => return 17i32,
    };
    if c3 != "core" { return 18i32; }

    -- 5. Runtime `MapPatternView` on `HashMap<str, i32>`
    var hm = HashMap<str, i32>.new();
    let _ = hm.insert("alpha", 11i32);
    let _ = hm.insert("beta", 22i32);
    let hm_r = hm.ref match {
        { nope: x, ... } => x,
        { alpha: a, beta: b, ... } => a + b,
        _ => return 19i32,
    };
    if hm_r != 33i32 { return 20i32; }

    -- 6. Runtime `StructPatternView` on `PackedPair`
    let pp = PackedPair { bits: 99u64 * 10000u64 + 42u64 };
    let (plo, phi) = pp match {
        { lo: a, hi: b } => (a, b),
    };
    if plo != 42u32 or phi != 99u32 { return 21i32; }

    -- 7. Comptime `ConcatPatternView`, `ComptimeListPatternView`, `MapPatternView`, NF head patterns
    if comptime { comptime_concat_test("pre_abc") } != "abc" { return 22i32; }
    if comptime { comptime_concat_test("xyz_suf") } != "xyz" { return 23i32; }
    if comptime { comptime_list_test([2, 3, 4, 5]) }.as(i32) != 232i32 { return 24i32; }
    if comptime { comptime_map_test() }.as(i32) != 20i32 { return 25i32; }
    if comptime { comptime_nf_type_size(Tuple<i32, bool>) } != 5usize { return 26i32; }
    if comptime { comptime_nf_type_size(*i32) } != 104usize { return 27i32; }
    if comptime { comptime_nf_type_size(?u16) } != 202usize { return 28i32; }
    if comptime { comptime_nf_type_size(!SampleErr u32) } != 304usize { return 29i32; }
    if comptime { comptime_nf_type_size(u64) } != 999usize { return 30i32; }

    0i32
}
"#;
    build_and_run_ok("issue_0010_pattern_protocols_pos", positive_source);

    // Negative 1: `ListPatternViewEndless` MUST reject fixed-length list patterns without `...`
    let endless_no_rest_source = r#"
struct InfSeq {
    base: i32,
}

impl ListPatternViewEndless for InfSeq {
    assoc Element: Type = i32;
    assoc Rest: Type = InfSeq;

    fn list_pattern_view_get_element(*self, comptime index: usize) -> i32 {
        self.base.* + index.as(i32)
    }

    fn list_pattern_view_rest(*self, comptime start: usize) -> InfSeq {
        InfSeq { base: self.base.* + start.as(i32) }
    }
}

pub fn main() -> i32 {
    let s = InfSeq { base: 0i32 };
    s match {
        [a, b] => a + b,
    }
}
"#;
    let neg1 = TempCase::new("issue_0010_endless_no_rest_neg");
    let neg1_entry = neg1.write("main.fl", endless_no_rest_source);
    let err1 = collect_check_err(
        "issue_0010_endless_no_rest_neg",
        &neg1_entry,
        endless_no_rest_source,
    );
    assert!(
        err1.contains("ListPatternViewEndless"),
        "expected ListPatternViewEndless error, got:\n{err1}"
    );

    // Negative 2: `StructPatternView` MUST reject unknown field where `FieldType` returns `NoReturn`
    let bad_struct_field_source = r#"
struct VirtRec {
    raw: u32,
}

pure comptime fn virt_rec_field_type(field: Symbol) -> Type {
    field match {
        .ok => u32,
        _ => NoReturn,
    }
}

impl StructPatternView for VirtRec {
    assoc FieldType: pure comptime fn(Symbol) -> Type = virt_rec_field_type;

    fn struct_pattern_view_get(*self, comptime field: Symbol) -> FieldType(field) {
        inline if field == .ok {
            self.raw.*
        } else {
            assumes false;
            builtin.control.runtime_abort()
        }
    }
}

pub fn main() -> i32 {
    let r = VirtRec { raw: 1u32 };
    r match {
        { bogus: x } => 0i32,
    }
}
"#;
    let neg2 = TempCase::new("issue_0010_bad_struct_view_field_neg");
    let neg2_entry = neg2.write("main.fl", bad_struct_field_source);
    let err2 = collect_check_err(
        "issue_0010_bad_struct_view_field_neg",
        &neg2_entry,
        bad_struct_field_source,
    );
    assert!(
        err2.contains("StructPatternView") && err2.contains("bogus"),
        "expected StructPatternView unknown field error, got:\n{err2}"
    );
}

#[allow(dead_code)]
fn _keep_assert_check_ok_used() {
    let _ = assert_check_ok as fn(&str, &str);
}

#[test]
fn computed_alias_inherent_members_follow_the_result_head() {
    build_and_run_ok(
        "computed_alias_members",
        r#"
comptime fn Record() -> Type {
    let draft = meta.StructBuilder.new(.name = .Pair);
    draft.add_field(.left, i32);
    draft.add_field(.right, i32);
    draft.Build()
}

typealias Pair = Record();
typealias PairView = Pair;

impl Pair {
    pub fn project(*self) -> &self.right *i32 {
        self.right
    }
}

fn main() -> i32 {
    let pair = PairView { left: 11i32, right: 22i32 }
    if pair.project().* == 22i32 and Pair.project(pair.ref).* == 22i32 {
        0i32
    } else {
        1i32
    }
}
"#,
    );
}

#[test]
fn repeated_runtime_quotes_share_the_origin_across_specialization() {
    build_and_run_ok(
        "repeated_runtime_quotes",
        r#"
use std.mem.Id;

const origin: i32 = 2i32;

fn combine() -> i32
where quote first: lift *i32, quote second: lift *i32
{
    first.* * 10i32 + second.*
}

fn replay() -> i32
where quote first: lift *i32, quote second: lift *i32
{
    inline if Id<first> == Id<second> {
        combine<first, second>() + 1i32
    } else {
        combine<first, second>()
    }
}

pub fn main() -> i32 {
    var a = 4i32;
    var b = 3i32;
    var c = 4i32;
    return 5i32 while replay<a.ref, c.ref>() != 44i32;
    return 1i32 while replay<origin.ref, a.ref>() != 24i32;
    return 2i32 while replay<a.ref, a.ref>() != 45i32;
    return 3i32 while replay<a.ref, b.ref>() != 43i32;
    return 4i32 while replay<origin.ref, origin.ref>() != 23i32;
    return 6i32 while replay<a.ref, origin.ref>() != 42i32;
    0i32
}
"#,
    );
}

#[test]
fn wide_simd_optional_preserves_all_lanes() {
    build_and_run_ok(
        "wide_simd_optional",
        r#"
use std.simd.Simd;

pub fn main() {
    var vec = Simd<u64, 16>.splat(0u64);
    for lane in 0usize..16usize {
        vec = vec.with(lane, lane.as(u64) + 1u64).unwrap();
    }
    for lane in 0usize..16usize {
        let expected = lane.as(u64) + 1u64;
        std.panic.assert(vec.get(lane).unwrap() == expected);
        std.panic.assert(vec.eq(Simd<u64, 16>.splat(expected)).to_bitmask() == 1u64.wrapping_shl(lane.as(u32)));
    }
    std.panic.assert(vec.with(16usize, 0u64) matches null);
    std.panic.assert(Type.size_of(?Simd<u64, 16>) == 2usize * Type.size_of(Simd<u64, 16>));
}
"#,
    );
}

#[test]
fn runtime_env_for_optional_niche_drop_discriminator() {
    build_and_run_ok(
        "option_case_drop_env",
        r#"
use std.mem.{Allocator, FixedBufferAllocator, Layout, RawBlock}
use std.prelude.*;
use std.string.CompactStr;

fn consume(value: ?CompactStr<.A = A, .allocator = alloc>)
where A :- Allocator, quote alloc: lift *A
{
    let _ = value;
}

pub fn main() {
    var bytes = Array<u8, 128>.from_repeat(0u8);
    let layout = Layout.array(u8, 128u64).unwrap();
    var fixed = unsafe { FixedBufferAllocator.from_raw_block(RawBlock.from_ptr(bytes.as_mut_ptr(), layout)) }
    let text: ?CompactStr<.A = FixedBufferAllocator, .allocator = fixed.ref> =
        CompactStr<.A = FixedBufferAllocator, .allocator = fixed.ref>.try_from_str("an owned value requiring more than 23 bytes").unwrap();
    std.panic.assert(fixed.live_allocations() == 1usize);
    consume(text);
    std.panic.assert(fixed.live_allocations() == 0usize);
    let none: ?CompactStr<.A = FixedBufferAllocator, .allocator = fixed.ref> = null;
    consume(none);
    std.panic.assert(fixed.live_allocations() == 0usize);
}
"#,
    );
}

#[test]
fn runtime_env_for_nested_elements_and_value_quotes() {
    build_and_run_ok(
        "runtime_env_carriers",
        r#"
use std.collections.Vec;
use std.mem.ArenaAllocator;
use std.prelude.*;

struct Key { raw: u32, }
derive Copy, Clone for Key;

struct Span where quote map: lift *u32, quote key: lift Key {
    offset: u32,
}

impl Span<map, key>
where quote map: lift *u32, quote key: lift Key
{
    fn new(offset: u32) -> Self = Self { offset: offset }
    fn read(self) -> u32 = map.* + key.raw + self.offset;
}

impl Clone for Span<map, key>
where quote map: lift *u32, quote key: lift Key
{
    fn clone(*self) -> Self = self.*;
}

impl Copy for Span<map, key> where quote map: lift *u32, quote key: lift Key {}

fn get_file(s: Span<map, key>) -> u32
where quote map: lift *u32, quote key: lift Key
{
    map.* + key.raw + s.offset
}

fn relay(x: T) -> T where T { x }

struct Ticket where quote counter: lift *u32, quote key: lift Key {
    delta: u32,
}

impl Ticket<counter, key>
where quote counter: lift *u32, quote key: lift Key
{
    fn new(delta: u32) -> Self = Self { delta: delta }
}

impl Drop for Ticket<counter, key>
where quote counter: lift *u32, quote key: lift Key
{
    fn drop(*self) {
        counter.* += key.raw + self.delta.*;
    }
}

pub fn main() -> i32 {
    let map = 10u32;
    let key = Key { raw: 27u32 }
    var spans = Vec<Span<map.ref, key>>.new();
    spans.push(Span<map.ref, key>.new(5u32));
    let s = spans.get(0usize).unwrap();
    return 1i32 while Type.size_of(Span<map.ref, key>) != 4usize;
    return 2i32 while get_file(relay(s)) != 42u32;
    return 3i32 while s.read() != 42u32;

    var arena = ArenaAllocator.new();
    var custom = Vec<Span<map.ref, key>, .A = ArenaAllocator, .allocator = arena.ref>.new();
    custom.push(Span<map.ref, key>.new(6u32))! { _ => return 4i32 }
    return 5i32 while get_file(custom.get(0usize).unwrap()) != 43u32;

    var counter = 0u32;
    do {
        let ticket = Ticket<counter.ref, key>.new(4u32);
    }
    return 6i32 while counter != 31u32;

    -- The inner and outer vectors can share one identity or use distinct
    -- allocator objects of the same type. Both must reach Drop correctly.
    var other = ArenaAllocator.new();
    var shared = Vec<Vec<u32, .A = ArenaAllocator, .allocator = arena.ref>, .A = ArenaAllocator, .allocator = arena.ref>.new();
    var distinct = Vec<Vec<u32, .A = ArenaAllocator, .allocator = arena.ref>, .A = ArenaAllocator, .allocator = other.ref>.new();
    var first = Vec<u32, .A = ArenaAllocator, .allocator = arena.ref>.new();
    var second = Vec<u32, .A = ArenaAllocator, .allocator = arena.ref>.new();
    first.push(11u32)! { _ => return 7i32 }
    second.push(12u32)! { _ => return 8i32 }
    shared.push(first)! { _ => return 9i32 }
    distinct.push(second)! { _ => return 10i32 }
    return 11i32 while shared.get_ref(0usize).unwrap().get(0usize).unwrap() != 11u32;
    return 12i32 while distinct.get_ref(0usize).unwrap().get(0usize).unwrap() != 12u32;
    0i32
}
"#,
    );
}

#[test]
fn runtime_env_rejects_swapped_constructor_quotes() {
    let src = r#"
struct Pair where quote left: lift *u32, quote right: lift *u32 {
    tag: u32,
}

fn make() -> Pair<left, right>
where quote left: lift *u32, quote right: lift *u32
{
    Pair<right, left> { tag: 7u32 }
}

pub fn main() -> i32 {
    let a = 1u32;
    let b = 2u32;
    let pair = make<a.ref, b.ref>();
    pair.tag.as(i32)
}
"#;
    let case = TempCase::new("runtime_env_swap");
    let entry = case.write("main.fl", src);
    let err = build_path_fcu(
        &entry,
        &sysroot_dir(),
        shared_cache_dir(),
        &case.root.join("prog_bin"),
        FcuBuildOptions {
            jobs: 2,
            ..FcuBuildOptions::default()
        },
    )
    .err()
    .expect("specialization must preserve the order of quote identities");
    let message = err.to_string();
    assert!(
        message.contains("type mismatch") && message.contains("Pair"),
        "{message}"
    );
}

#[test]
fn runtime_env_checks_ordinary_and_receiver_identities() {
    let program = |body: &str| {
        format!(
            r#"
use std.prelude.*;

struct Cell {{ raw: u32, }}
struct Identity where quote value: *Cell {{}}
struct Witness where quote root: *Cell {{ value: u32, }}

impl Cell {{
    fn read(*self, w: Witness<root>) -> u32
    where quote root: *Cell, requires Identity<root> == Identity<self>
    {{
        root.raw.* + w.value
    }}

    fn make(*self, value: u32) -> Witness<root>
    where quote root: *Cell, requires Identity<root> == Identity<self>
    {{
        Witness<root> {{ value: value }}
    }}
}}

fn read(target: *Cell, w: Witness<root>) -> u32
where quote root: *Cell, requires Identity<root> == Identity<target>
{{
    target.raw.* + w.value
}}

fn forward(target: *Cell, w: Witness<root>) -> u32
where quote root: *Cell, requires Identity<root> == Identity<target>
{{
    target.read(w)
}}

fn distinct(a: *Cell, b: *Cell) -> bool
where requires Identity<a> != Identity<b>
{{
    true
}}

pub fn main() -> i32 {{
    var a = Cell {{ raw: 40u32 }}
    var b = Cell {{ raw: 40u32 }}
    let w = a.make<a.ref>(2u32);
    {body}
    0i32
}}
"#
        )
    };
    build_and_run_ok(
        "runtime_env_same_root",
        &program(
            r#"
    return 1i32 while a.read(w) != 42u32;
    return 2i32 while read(a.ref, a.make<a.ref>(2u32)) != 42u32;
    return 3i32 while not distinct(a.ref, b.ref);
    return 4i32 while forward(a.ref, a.make<a.ref>(2u32)) != 42u32;
"#,
        ),
    );
    // The premise relates target to root only. It must not identify a
    // different object allocated inside the specialization.
    let wrong = program("let n = forward(a.ref, w);").replace(
        "target.read(w)",
        "var other = Cell { raw: 40u32 }\n    other.read(w)",
    );
    let case = TempCase::new("runtime_env_unrelated_local");
    let entry = case.write("main.fl", &wrong);
    let error = build_path_fcu(
        &entry,
        &sysroot_dir(),
        shared_cache_dir(),
        &case.root.join("prog_bin"),
        FcuBuildOptions {
            jobs: 2,
            ..FcuBuildOptions::default()
        },
    )
    .err()
    .expect("forwarding through an unrelated local must fail");
    assert!(
        error.to_string().contains("requires clause violated"),
        "{error}"
    );
    for (case, body) in [
        ("receiver", "let n = b.read(w);"),
        ("ordinary", "let n = read(b.ref, w);"),
        ("positional", "let bad = b.make<a.ref>(1u32);"),
        ("inequality", "let same = distinct(a.ref, a.ref);"),
    ] {
        assert_rejects_semantic(
            &format!("runtime_env_wrong_{case}"),
            &program(body),
            &["requires clause violated"],
        );
    }
}

#[test]
fn issue_0016_and_0018_q3_layout_consistency_e2e() {
    // Generate large unit enum variant lists for L2 boundary checks (255, 256, 257, 258).
    let make_unit_enum = |name: &str, count: usize| -> String {
        let mut s = format!("enum {name} {{\n");
        for i in 0..count {
            s.push_str(&format!("    v{i},\n"));
        }
        s.push_str("}\n");
        s
    };

    let mut source = String::from(
        r#"use std.prelude.*;
use std.ffi.c;
use builtin.mem.NonNull;

-- L1: Nested optionals, structs containing nested optionals, Array<??u8, 2>, OptionCase controls
struct SingleOpt {
    a: ??u8,
}

struct Pair {
    a: ??u8,
    b: ??u8,
}

struct Handle {
    raw: u32,
}

unsafe impl OptionCase for Handle {
    pure fn option_case_is_some(*self) -> bool {
        self.raw.* != 0xFFFF_FFFFu32
    }

    unsafe fn option_case_null() -> Self {
        Handle { raw: 0xFFFF_FFFFu32 }
    }
}

const C_SZ_U8 = Type.size_of(u8);
const C_SZ_OPT1 = Type.size_of(?u8);
const C_ST_OPT1 = Type.stride_of(?u8);
const C_SZ_OPT2 = Type.size_of(??u8);
const C_AL_OPT2 = Type.align_of(??u8);
const C_ST_OPT2 = Type.stride_of(??u8);
const C_BW_OPT2 = Type.bit_width_of(??u8);
const C_SZ_OPT3 = Type.size_of(???u8);
const C_SZ_OPT_BOOL = Type.size_of(?bool);
const C_ST_OPT_BOOL = Type.stride_of(?bool);
const C_SZ_SINGLE_OPT = Type.size_of(SingleOpt);
const C_SZ_PAIR = Type.size_of(Pair);
const C_OFF_PAIR_A = Type.field_offset_of(Pair, .a);
const C_OFF_PAIR_B = Type.field_offset_of(Pair, .b);
const C_SZ_ARR_OPT2 = Type.size_of(Array<??u8, 2>);

const C_SZ_OPT_HANDLE = Type.size_of(?Handle);
const C_NICHE_HANDLE = Type.has_niche(Handle);
const C_SZ_OPT_NONNULL = Type.size_of(?NonNull<u8>);
const C_NICHE_NONNULL = Type.has_niche(NonNull<u8>);
const C_SZ_OPT_CPTR = Type.size_of(?c.Ptr<u8>);
const C_NICHE_CPTR = Type.has_niche(c.Ptr<u8>);
const C_NICHE_U8 = Type.has_niche(u8);
const C_NICHE_BOOL = Type.has_niche(bool);
const C_NICHE_PTR = Type.has_niche(*i32);

struct HasDrop {
    x: i32,
}

impl Drop for HasDrop {
    fn drop(*self) {}
}

struct WrapDrop {
    inner: HasDrop,
}

const C_DROP_SELF = Type.needs_drop(HasDrop);
const C_DROP_WRAP = Type.needs_drop(WrapDrop);
const C_DROP_OPT = Type.needs_drop(?HasDrop);
const C_DROP_TUP = Type.needs_drop(Tuple<i32, HasDrop>);
const C_DROP_I32 = Type.needs_drop(i32);

fn pass_pair(p: Pair) -> Pair {
    p
}

fn classify_opt2(v: ??u8) -> i32 {
    v match {
        null => 1i32,
        inner? => inner match {
            null => 2i32,
            x? => if x == 7u8 { 3i32 } else { 9i32 },
        },
    }
}

-- L2: Unit enums at 1, 2, 255, 256, 257, 258 variants
enum Solo {
    only,
}

enum Two {
    first,
    second,
}
"#,
    );

    source.push_str(&make_unit_enum("Unit255", 255));
    source.push_str(&make_unit_enum("Unit256", 256));
    source.push_str(&make_unit_enum("Unit257", 257));
    source.push_str(&make_unit_enum("Unit258", 258));

    source.push_str(
        r#"
const C_SZ_SOLO = Type.size_of(Solo);
const C_AL_SOLO = Type.align_of(Solo);
const C_BW_SOLO = Type.bit_width_of(Solo);
const C_SZ_TWO = Type.size_of(Two);
const C_SZ_U255 = Type.size_of(Unit255);
const C_SZ_U256 = Type.size_of(Unit256);
const C_SZ_U257 = Type.size_of(Unit257);
const C_AL_U257 = Type.align_of(Unit257);
const C_ST_U257 = Type.stride_of(Unit257);
const C_SZ_U258 = Type.size_of(Unit258);

fn pass_solo(s: Solo) -> Solo {
    s
}

fn pass_u257(v: Unit257) -> Unit257 {
    v
}

-- L3: Payload enums across bool, u8, u16, u32, u64, multi-field, and single-variant tagless
enum PayBool {
    empty,
    number(bool),
}

enum PayU8 {
    empty,
    number(u8),
}

enum PayU16 {
    empty,
    number(u16),
}

enum PayU32 {
    empty,
    number(u32),
}

enum PayU64 {
    empty,
    number(u64),
}

enum PayPair {
    empty,
    pair(u8, u16),
}

enum SingleU32 {
    only(u32),
}

struct WrapPayU8 {
    x: PayU8,
    y: PayU8,
}

const C_SZ_PAY_BOOL = Type.size_of(PayBool);
const C_AL_PAY_BOOL = Type.align_of(PayBool);
const C_SZ_PAY_U8 = Type.size_of(PayU8);
const C_AL_PAY_U8 = Type.align_of(PayU8);
const C_SZ_PAY_U16 = Type.size_of(PayU16);
const C_AL_PAY_U16 = Type.align_of(PayU16);
const C_SZ_PAY_U32 = Type.size_of(PayU32);
const C_AL_PAY_U32 = Type.align_of(PayU32);
const C_SZ_PAY_U64 = Type.size_of(PayU64);
const C_AL_PAY_U64 = Type.align_of(PayU64);
const C_SZ_PAY_PAIR = Type.size_of(PayPair);
const C_AL_PAY_PAIR = Type.align_of(PayPair);
const C_SZ_SINGLE_U32 = Type.size_of(SingleU32);
const C_AL_SINGLE_U32 = Type.align_of(SingleU32);
const C_SZ_WRAP_PAY_U8 = Type.size_of(WrapPayU8);
const C_OFF_WRAP_PAY_Y = Type.field_offset_of(WrapPayU8, .y);

fn pass_pay_u8(v: PayU8) -> PayU8 { v }
fn pass_pay_u16(v: PayU16) -> PayU16 { v }
fn pass_pay_u32(v: PayU32) -> PayU32 { v }
fn pass_pay_u64(v: PayU64) -> PayU64 { v }
fn pass_single_u32(v: SingleU32) -> SingleU32 { v }

-- Q3: Tuple layout consistency across const, passthrough comptime fn, sample'type, alias, runtime
pure comptime fn measure_size(t: Type) -> usize = Type.size_of(t);
pure comptime fn measure_align(t: Type) -> usize = Type.align_of(t);
pure comptime fn measure_stride(t: Type) -> usize = Type.stride_of(t);

const C_TUP_SZ = Type.size_of(Tuple<u8, u64>);
const C_TUP_AL = Type.align_of(Tuple<u8, u64>);
const C_TUP_ST = Type.stride_of(Tuple<u8, u64>);
const C_TUP_MEAS_SZ = measure_size(Tuple<u8, u64>);
const C_TUP_MEAS_AL = measure_align(Tuple<u8, u64>);
const C_TUP_MEAS_ST = measure_stride(Tuple<u8, u64>);

const SAMPLE_TUP = (1u8, 2u64);
const C_SAMPLE_SZ = Type.size_of(SAMPLE_TUP'type);

const ITEMS: meta.List<Type> = [u8, u64];
typealias TupleFromItems = Tuple<.Es = ITEMS>;
const C_ITEMS_TUP_SZ = Type.size_of(TupleFromItems);
const C_ITEMS_TUP_AL = Type.align_of(TupleFromItems);

pub fn main() -> i32 {
    -- L1: const vs runtime layout parity
    if C_SZ_U8 != Type.size_of(u8) or C_SZ_U8 != 1usize { return 1i32; }
    if C_SZ_OPT1 != Type.size_of(?u8) or C_SZ_OPT1 != 2usize { return 2i32; }
    if C_ST_OPT1 != Type.stride_of(?u8) or C_ST_OPT1 != 2usize { return 3i32; }
    if C_SZ_OPT2 != Type.size_of(??u8) or C_SZ_OPT2 != 3usize { return 4i32; }
    if C_AL_OPT2 != Type.align_of(??u8) or C_AL_OPT2 != 1usize { return 5i32; }
    if C_ST_OPT2 != Type.stride_of(??u8) or C_ST_OPT2 != 3usize { return 6i32; }
    if C_BW_OPT2 != Type.bit_width_of(??u8) or C_BW_OPT2 != 24usize { return 7i32; }
    if C_SZ_OPT3 != Type.size_of(???u8) or C_SZ_OPT3 != 4usize { return 8i32; }
    if C_SZ_OPT_BOOL != Type.size_of(?bool) or C_SZ_OPT_BOOL != 2usize { return 9i32; }
    if C_ST_OPT_BOOL != Type.stride_of(?bool) or C_ST_OPT_BOOL != 2usize { return 10i32; }
    if C_SZ_SINGLE_OPT != Type.size_of(SingleOpt) or C_SZ_SINGLE_OPT != 3usize { return 11i32; }
    if C_SZ_PAIR != Type.size_of(Pair) or C_SZ_PAIR != 6usize { return 12i32; }
    if C_OFF_PAIR_A != Type.field_offset_of(Pair, .a) or C_OFF_PAIR_A != 0usize { return 13i32; }
    if C_OFF_PAIR_B != Type.field_offset_of(Pair, .b) or C_OFF_PAIR_B != 3usize { return 14i32; }
    if C_SZ_ARR_OPT2 != Type.size_of(Array<??u8, 2>) or C_SZ_ARR_OPT2 != 6usize { return 15i32; }

    -- L1: OptionCase controls preserved in both const and runtime
    if C_SZ_OPT_HANDLE != Type.size_of(?Handle) or C_SZ_OPT_HANDLE != 4usize { return 16i32; }
    if not C_NICHE_HANDLE or not Type.has_niche(Handle) { return 17i32; }
    if C_SZ_OPT_NONNULL != Type.size_of(?NonNull<u8>) or C_SZ_OPT_NONNULL != 8usize { return 18i32; }
    if not C_NICHE_NONNULL or not Type.has_niche(NonNull<u8>) { return 19i32; }
    if C_SZ_OPT_CPTR != Type.size_of(?c.Ptr<u8>) or C_SZ_OPT_CPTR != 8usize { return 20i32; }
    if not C_NICHE_CPTR or not Type.has_niche(c.Ptr<u8>) { return 21i32; }
    if C_NICHE_U8 or Type.has_niche(u8) { return 22i32; }
    if C_NICHE_BOOL != Type.has_niche(bool) { return 24i32; }
    if C_NICHE_PTR != Type.has_niche(*i32) { return 25i32; }

    -- Cross-stage Type.needs_drop parity (Issue 0030)
    if not C_DROP_SELF or not Type.needs_drop(HasDrop) { return 26i32; }
    if not C_DROP_WRAP or not Type.needs_drop(WrapDrop) { return 27i32; }
    if not C_DROP_OPT or not Type.needs_drop(?HasDrop) { return 28i32; }
    if not C_DROP_TUP or not Type.needs_drop(Tuple<i32, HasDrop>) { return 29i32; }
    if C_DROP_I32 or Type.needs_drop(i32) { return 77i32; }

    -- L1: three-state value semantics for ??u8 & by-value Pair roundtrip
    let inner_null: ?u8 = null;
    let inner_some: ?u8 = 7u8;
    let p_a = pass_pair(Pair { a: null, b: inner_null });
    let p_b = pass_pair(Pair { a: inner_some, b: null });
    let code = classify_opt2(p_a.a) * 100i32 + classify_opt2(p_a.b) * 10i32 + classify_opt2(p_b.a);
    if code != 123i32 { return 23i32; }

    -- L2: Unit enum tag widths (1, 2, 255, 256, 257, 258)
    if C_SZ_SOLO != Type.size_of(Solo) or C_SZ_SOLO != 0usize { return 30i32; }
    if C_AL_SOLO != Type.align_of(Solo) or C_AL_SOLO != 1usize { return 31i32; }
    if C_BW_SOLO != Type.bit_width_of(Solo) or C_BW_SOLO != 0usize { return 32i32; }
    if C_SZ_TWO != Type.size_of(Two) or C_SZ_TWO != 1usize { return 33i32; }
    if C_SZ_U255 != Type.size_of(Unit255) or C_SZ_U255 != 1usize { return 34i32; }
    if C_SZ_U256 != Type.size_of(Unit256) or C_SZ_U256 != 1usize { return 35i32; }
    if C_SZ_U257 != Type.size_of(Unit257) or C_SZ_U257 != 2usize { return 36i32; }
    if C_AL_U257 != Type.align_of(Unit257) or C_AL_U257 != 2usize { return 37i32; }
    if C_ST_U257 != Type.stride_of(Unit257) or C_ST_U257 != 2usize { return 38i32; }
    if C_SZ_U258 != Type.size_of(Unit258) or C_SZ_U258 != 2usize { return 39i32; }

    let solo_v = pass_solo(Solo.only);
    let solo_ok = solo_v match {
        .only => 1i32,
    };
    if solo_ok != 1i32 { return 40i32; }

    let u257_a = pass_u257(Unit257.v0);
    let u257_b = pass_u257(Unit257.v256);
    let u257_ok_a = u257_a match { .v0 => 1i32, _ => 0i32 };
    let u257_ok_b = u257_b match { .v256 => 2i32, _ => 0i32 };
    if u257_ok_a + u257_ok_b != 3i32 { return 41i32; }

    -- L3: Payload enum sizes, alignments, field offsets, construction & matching
    if C_SZ_PAY_BOOL != Type.size_of(PayBool) or C_SZ_PAY_BOOL != 2usize { return 50i32; }
    if C_AL_PAY_BOOL != Type.align_of(PayBool) or C_AL_PAY_BOOL != 1usize { return 51i32; }
    if C_SZ_PAY_U8 != Type.size_of(PayU8) or C_SZ_PAY_U8 != 2usize { return 52i32; }
    if C_AL_PAY_U8 != Type.align_of(PayU8) or C_AL_PAY_U8 != 1usize { return 53i32; }
    if C_SZ_PAY_U16 != Type.size_of(PayU16) or C_SZ_PAY_U16 != 4usize { return 54i32; }
    if C_AL_PAY_U16 != Type.align_of(PayU16) or C_AL_PAY_U16 != 2usize { return 55i32; }
    if C_SZ_PAY_U32 != Type.size_of(PayU32) or C_SZ_PAY_U32 != 8usize { return 56i32; }
    if C_AL_PAY_U32 != Type.align_of(PayU32) or C_AL_PAY_U32 != 4usize { return 57i32; }
    if C_SZ_PAY_U64 != Type.size_of(PayU64) or C_SZ_PAY_U64 != 16usize { return 58i32; }
    if C_AL_PAY_U64 != Type.align_of(PayU64) or C_AL_PAY_U64 != 8usize { return 59i32; }
    if C_SZ_PAY_PAIR != Type.size_of(PayPair) or C_SZ_PAY_PAIR != 6usize { return 60i32; }
    if C_AL_PAY_PAIR != Type.align_of(PayPair) or C_AL_PAY_PAIR != 2usize { return 61i32; }
    if C_SZ_SINGLE_U32 != Type.size_of(SingleU32) or C_SZ_SINGLE_U32 != 4usize { return 62i32; }
    if C_AL_SINGLE_U32 != Type.align_of(SingleU32) or C_AL_SINGLE_U32 != 4usize { return 63i32; }
    if C_SZ_WRAP_PAY_U8 != Type.size_of(WrapPayU8) or C_SZ_WRAP_PAY_U8 != 4usize { return 64i32; }
    if C_OFF_WRAP_PAY_Y != Type.field_offset_of(WrapPayU8, .y) or C_OFF_WRAP_PAY_Y != 2usize { return 65i32; }

    let pb_e = PayBool.empty;
    let pb_t = PayBool.number(true);
    let r_pb = (pb_e match { .empty => 1i32, _ => 0i32 })
        + (pb_t match { .number(v) => if v { 2i32 } else { 0i32 }, _ => 0i32 });
    if r_pb != 3i32 { return 66i32; }

    let pu8 = pass_pay_u8(PayU8.number(42u8));
    let pu16 = pass_pay_u16(PayU16.number(1234u16));
    let pu32 = pass_pay_u32(PayU32.number(98765u32));
    let pu64 = pass_pay_u64(PayU64.number(1000000u64));
    let ps = pass_single_u32(SingleU32.only(77u32));
    let v8 = pu8 match { .number(x) => x.as(i32), _ => 0i32 };
    let v16 = pu16 match { .number(x) => x.as(i32), _ => 0i32 };
    let v32 = pu32 match { .number(x) => x.as(i32), _ => 0i32 };
    let v64 = pu64 match { .number(x) => x.as(i32), _ => 0i32 };
    let vs = ps match { .only(x) => x.as(i32) };
    if v8 != 42i32 or v16 != 1234i32 or v32 != 98765i32 or v64 != 1000000i32 or vs != 77i32 {
        return 67i32;
    }

    let wp = WrapPayU8 { x: PayU8.empty, y: PayU8.number(99u8) };
    let wx = wp.x match { .empty => 1i32, _ => 0i32 };
    let wy = wp.y match { .number(x) => x.as(i32), _ => 0i32 };
    if wx != 1i32 or wy != 99i32 { return 68i32; }

    let pp = PayPair.pair(5u8, 300u16);
    let r_pp = pp match { .pair(a, b) => a.as(i32) + b.as(i32), _ => 0i32 };
    if r_pp != 305i32 { return 69i32; }

    -- Q3: Tuple layout consistency across const, passthrough, sample'type, alias, runtime
    if C_TUP_SZ != Type.size_of(Tuple<u8, u64>) or C_TUP_SZ != 16usize { return 70i32; }
    if C_TUP_AL != Type.align_of(Tuple<u8, u64>) or C_TUP_AL != 8usize { return 71i32; }
    if C_TUP_ST != Type.stride_of(Tuple<u8, u64>) or C_TUP_ST != 16usize { return 72i32; }
    if C_TUP_MEAS_SZ != 16usize or C_TUP_MEAS_AL != 8usize or C_TUP_MEAS_ST != 16usize { return 73i32; }
    if C_SAMPLE_SZ != Type.size_of(SAMPLE_TUP'type) or C_SAMPLE_SZ != 16usize { return 74i32; }
    if C_ITEMS_TUP_SZ != Type.size_of(TupleFromItems) or C_ITEMS_TUP_SZ != 16usize { return 75i32; }
    if C_ITEMS_TUP_AL != Type.align_of(TupleFromItems) or C_ITEMS_TUP_AL != 8usize { return 76i32; }

    0i32
}
"#,
    );

    // 1. Verify O0 native execution
    build_and_run_ok("issue_0016_0018_q3_o0", &source);

    // 2. Verify O2 native execution
    let case_o2 = TempCase::new("issue_0016_0018_q3_o2");
    let entry_o2 = case_o2.write("main.fl", &source);
    let exe_o2 = case_o2.root.join("prog_o2");
    build_path_fcu(
        &entry_o2,
        &sysroot_dir(),
        shared_cache_dir(),
        &exe_o2,
        FcuBuildOptions {
            opt_level: OptimizationLevel::O2,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    )
    .expect("O2 build_path_fcu must succeed");
    let out_o2 = Command::new(&exe_o2)
        .output()
        .expect("execute O2 layout consistency binary");
    assert_eq!(
        out_o2.status.code(),
        Some(0),
        "O2 binary failed with exit {:?}\nstdout: {}\nstderr: {}",
        out_o2.status.code(),
        String::from_utf8_lossy(&out_o2.stdout),
        String::from_utf8_lossy(&out_o2.stderr),
    );

    // 3. Verify emitted LLVM IR uses exact matching physical aggregate/scalar types!
    let ir_bytes = luna::fcu_driver::emit_artifact_path_fcu(
        &entry_o2,
        &sysroot_dir(),
        shared_cache_dir(),
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
        luna::host::fcu_codegen::SingleModuleArtifact::LlvmIr,
    )
    .expect("emit LLVM IR must succeed");
    let ir = String::from_utf8_lossy(&ir_bytes);
    assert!(
        ir.contains("{ { i1, { i1, i8 } }, { i1, { i1, i8 } } }"),
        "expected Pair LLVM type `{{ {{ i1, {{ i1, i8 }} }}, {{ i1, {{ i1, i8 }} }} }}` in IR"
    );
    assert!(
        ir.contains("i16"),
        "expected 257-variant Unit257 to use i16 tag in LLVM IR"
    );
    assert!(
        ir.contains("{ i8, [1 x i8] }"),
        "expected PayU8/PayBool to use `{{ i8, [1 x i8] }}` in LLVM IR"
    );
    assert!(
        ir.contains("{ i8, [1 x i16] }"),
        "expected PayU16 to use `{{ i8, [1 x i16] }}` in LLVM IR"
    );
    assert!(
        ir.contains("{ i8, [1 x i32] }"),
        "expected PayU32 to use `{{ i8, [1 x i32] }}` in LLVM IR"
    );
    assert!(
        ir.contains("{ i8, [1 x i64] }"),
        "expected PayU64 to use `{{ i8, [1 x i64] }}` in LLVM IR"
    );
}

#[test]
fn ordinary_for_requires_protocol_evidence() {
    for (tag, source) in [
        (
            "missing_result_bound",
            "fn bad(xs: I) where I :- IntoIterator { for _ in xs {} }",
        ),
        (
            "unrelated_projection",
            "trait Other { assoc Iter: Type; } fn bad(xs: I)\nwhere I :- IntoIterator, requires I :- Other, requires I.as(Other).Iter :- Iterator\n{ for _ in xs {} }",
        ),
        ("scalar", "fn bad() { for _ in 42u64 {} }"),
        (
            "record",
            "struct Value { n: u64 } fn bad(v: Value) { for _ in v {} }",
        ),
        ("unbounded", "fn bad(v: T) where T { for _ in v {} }"),
        (
            "pull",
            "struct Cursor {} impl Cursor { fn next(*self) -> ?u64 { null } } fn bad(v: Cursor) { for _ in v {} }",
        ),
        (
            "fake_conversion",
            "struct Bag {} impl Bag { fn into_iter(self) -> ?u64 { null } } fn bad(v: Bag) { for _ in v {} }",
        ),
        (
            "wrong_trait",
            "struct Bag {} trait Other { fn iterate(self); } impl Other for Bag { fn iterate(self) {} } fn bad(v: Bag) { for _ in v {} }",
        ),
        (
            "non_iterator_result",
            "struct Bag {} impl IntoIterator for Bag { assoc Iter: Type = u64; fn into_iter(self) -> u64 { 2u64 } } fn bad(v: Bag) { for _ in v {} }",
        ),
    ] {
        assert_rejects_semantic(tag, source, &["E2237"]);
    }
}

#[test]
fn ordinary_for_preserves_declared_evidence() {
    assert_check_ok(
        "bounded_iteration",
        r#"
fn consume(it: I) where I :- Iterator {
    for _ in it {}
}
fn convert(xs: I)
where I :- IntoIterator, requires I.as(IntoIterator).Iter :- Iterator
{
    for _ in xs {}
}
"#,
    );
}

#[test]
fn ordinary_for_delivers_direct_and_converted_items() {
    build_and_run_ok(
        "for_protocols",
        r#"
fn main() -> i32 {
    var total: i32 = 0;
    for n in builtin.once(7i32) { total = total + n; }
    let value: ?i32 = 5i32;
    for n in value { total = total + n; }
    let absent: ?i32 = null;
    for n in absent { total = total + n; }
    total - 12i32
}
"#,
    );
}

#[test]
fn inline_for_requires_static_structure() {
    for (tag, source) in [
        (
            "runtime_range",
            "fn bad(n: usize) { inline for _ in 0..n {} }",
        ),
        (
            "generic_runtime_range",
            "fn bad(n: usize, v: T) where T { inline for _ in 0..n {} }",
        ),
        (
            "runtime_container",
            "use std.collections.Vec; fn bad(xs: Vec<i32>) { inline for x in xs { let _ = x; } }",
        ),
        ("ordinary_scalar", "fn bad(x: u64) { inline for _ in x {} }"),
        (
            "runtime_record",
            "struct Wrap where T { value: T } fn bad(x: Wrap<i32>) { inline for _ in x {} }",
        ),
    ] {
        assert_rejects_semantic(
            tag,
            source,
            &["inline for` requires a compile-time expansion"],
        );
    }
}

#[test]
fn inline_for_specializes_comptime_bounds() {
    build_and_run_ok(
        "static_iterations",
        r#"
fn count(comptime n: usize) -> i32 {
    var total: i32 = 0;
    inline for _ in 0..n { total = total + 1; }
    total
}
fn main() -> i32 {
    count(0usize) + count(4usize) - 4i32
}
"#,
    );
}

#[test]
fn initializers_require_local_error_and_null_handling() {
    let definitions = r#"
enum DemoErr { Bad, Other, }
pure comptime fn fallible(ok: bool) -> !DemoErr i32 {
    if ok { return 42; }
    error DemoErr.Bad
}
pure comptime fn maybe(ok: bool) -> ?i32 {
    if ok { return 42; }
    null
}
"#;
    for kind in ["const", "static"] {
        for (tag, expr) in [
            ("error", "fallible(true)!"),
            ("optional", "maybe(true)?"),
            ("residual", "fallible(true)! { DemoErr.Bad => 0i32, }"),
            ("nested", "1i32 + fallible(true)!"),
        ] {
            let src =
                format!("{definitions}\n{kind} VALUE: i32 = {expr};\nfn main() -> i32 {{ VALUE }}");
            assert_rejects_semantic(tag, &src, &["E2241"]);
        }
    }
    assert_check_ok(
        "handled_initializers",
        &format!(
            r#"{definitions}
const VALUE: i32 = fallible(true)! {{ DemoErr.Bad => 0i32, DemoErr.Other => 1i32, }};
static OTHER: i32 = maybe(false) match {{ n? => n, null => 0i32, }};
pure comptime fn forward() -> !DemoErr i32 {{ fallible(true)! }}
fn main() -> i32 {{ VALUE + OTHER }}
"#
        ),
    );
    assert_rejects_semantic(
        "dynamic_link_unhandled",
        r#"
use std.ffi.c;
const Cairo: Type = c.DynamicLink { cairo_create: fn(usize) -> usize, }!;
fn main() -> i32 { 0i32 }
"#,
        &["E2241"],
    );
}

#[test]
fn extended_properties_and_named_packages_are_distinct() {
    let defs = r#"
pure comptime fn count(.flag: bool = false, ...props: meta.Map<Symbol, i32>) -> usize {
    if flag { return props.len().as(usize) + 10usize; }
    props.len().as(usize)
}
pure comptime fn forward(...entries: meta.Map<Symbol, i32>) -> usize {
    count(.props = entries)
}
"#;
    build_and_run_ok(
        "distinct_properties",
        &format!(
            r#"{defs}
const FIRST: usize = count {{ flag: 7i32, }};
const SECOND: usize = count(.flag = true) {{ flag: 8i32, }};
const THIRD: usize = forward {{ one: 1i32, two: 2i32, }};
fn main() -> i32 {{
    return 1i32 while FIRST != 1usize;
    return 2i32 while SECOND != 11usize;
    return 3i32 while THIRD != 2usize;
    0i32
}}
"#
        ),
    );
    for (tag, call) in [
        ("typo", "count(.flga = true)"),
        ("duplicate", "count(.flag = true, .flag = false)"),
        ("mixed_pack", "count(.props = entries) { extra: 1i32, }"),
    ] {
        assert_rejects_semantic(
            tag,
            &format!(
                r#"{defs}
pure comptime fn bad(...entries: meta.Map<Symbol, i32>) -> usize {{ {call} }}
const N: usize = bad {{ x: 1i32, }};
fn main() -> i32 {{ 0i32 }}
"#
            ),
            &["E2267"],
        );
    }
    assert_rejects_semantic(
        "named_symbol",
        r#"
use std.ffi.c;
const Cairo: Type = c.DynamicLink(.cairo_create = fn(usize) -> usize) match {
    t! => t,
    error _ => c.void,
};
fn main() -> i32 { 0i32 }
"#,
        &["E2267"],
    );
}

#[test]
fn runtime_env_mixes_carried_and_local_inputs() {
    let source = r#"
struct Pair where quote left: lift *u32, quote right: lift *u32 {
    tag: u32,
}

impl Pair<left, right>
where quote left: lift *u32, quote right: lift *u32
{
    fn score(*self) -> u32 = left.* * 10u32 + right.*;
}

fn check() -> i32
where quote first: lift *u32, quote second: lift *u32
{
    let local = 3u32;
    let a: Pair<second, local.ref> = Pair<second, local.ref> { tag: 1u32 }
    let b = Pair<local.ref, first> { tag: 2u32 }
    let c = Pair<first, local.ref> { tag: 3u32 }
    return 1i32 while a.score() != 23u32;
    return 2i32 while b.score() != 31u32;
    return 3i32 while c.score() != 13u32;
    0i32
}

fn main() -> i32 {
    let x = 1u32;
    let y = 2u32;
    check<x.ref, y.ref>()
}
"#;
    build_and_run_ok("mixed_quote_inputs", source);
    build_and_run_at("mixed_quote_inputs_o2", source, OptimizationLevel::O2);
}

#[test]
fn closure_result_unifies_early_returns_and_tail() {
    let source = r#"
fn main() -> i32 {
    let annotated = |n: i32| -> i32 { return n + 1i32; };
    let inferred = |n: i32| { return n + 2i32; };
    let branch = |n: i32| {
        if n == 0i32 { return 9i32; }
        let inner = | | { return true; };
        if inner() { return n; }
        0i32
    };
    let lifted = |n: ?i32| {
        if n == null { return 4i32; }
        n
    };
    return 1i32 while annotated(41i32) != 42i32;
    return 2i32 while inferred(40i32) != 42i32;
    return 3i32 while branch(0i32) != 9i32;
    return 4i32 while branch(8i32) != 8i32;
    return 5i32 while lifted(null).unwrap() != 4i32;
    0i32
}
"#;
    build_and_run_ok("closure_exit_o0", source);
    build_and_run_at("closure_exit_o2", source, OptimizationLevel::O2);
}

#[test]
fn closure_result_rejects_conflicting_exits() {
    for (tag, body, code) in [
        (
            "early",
            "|n: i32| { if n == 0i32 { return false; } n }",
            "E2202",
        ),
        (
            "only_returns",
            "|n: i32| { if n == 0i32 { return false; } return n; }",
            "E2202",
        ),
        ("bare_return", "|n: i32| -> i32 { return; }", "E2202"),
        ("wrong_tail", "|n: i32| -> bool { n }", "E2202"),
        ("null_exit", "|n: ?i32| { n? }", "E2241"),
        ("error_exit", "|n: !DemoErr i32| { n! }", "E2241"),
    ] {
        let src = format!("enum DemoErr {{ Bad, }}\nfn main() -> i32 {{ let f = {body}; 0i32 }}");
        assert_rejects_semantic(tag, &src, &[code]);
    }
}

#[test]
fn catch_stages_require_terminal_error_coverage() {
    let defs = r#"
enum FirstErr { Missing, }
enum SecondErr { Invalid, }
fn fail() -> ![FirstErr, SecondErr] i32 { error SecondErr.Invalid }
"#;
    for (tag, arms, code) in [
        (
            "guarded_post",
            "FirstErr.Missing => {}, catch _ if false => 1i32,",
            "E2244",
        ),
        (
            "discarded_mid",
            "_ => 2i32, catch _ if false => 1i32,",
            "E2244",
        ),
        (
            "observed_pre",
            "catch _ => {}, _ => {}, catch _ if false => 3i32,",
            "E2244",
        ),
        (
            "foreign_mid",
            "OtherErr.Unrelated => {}, catch _ => 1i32,",
            "E2243",
        ),
    ] {
        let src = format!(
            "{defs}\nenum OtherErr {{ Unrelated, }}\nfn main() -> i32 {{ fail()! {{ {arms} }} }}"
        );
        assert_rejects_semantic(tag, &src, &[code]);
    }
    build_and_run_ok(
        "catch_propagate",
        &format!(
            r#"{defs}
fn forward() -> !SecondErr i32 {{
    fail()! {{
        FirstErr.Missing => return 2i32,
        catch _ if false => 3i32,
    }}
}}
fn main() -> i32 {{
    forward()! {{ SecondErr.Invalid => 0i32, }}
}}
"#
        ),
    );
}

#[test]
fn catch_stages_preserve_observed_payload_until_cleanup() {
    let src = r#"
struct TrackErr { log: *i32, }
impl Drop for TrackErr {
    fn drop(*self) { self.log.*.* = self.log.*.* * 10i32 + 4i32; }
}
fn fail(log: *i32) -> !TrackErr i32 { error TrackErr { log: log } }
fn recover(log: *i32) -> i32 {
    fail(log)! {
        catch _ => { log.* = log.* * 10i32 + 1i32; },
        TrackErr { log: p } => { p.* = p.* * 10i32 + 2i32; },
        catch _ => { log.* = log.* * 10i32 + 3i32; 42i32 },
    }
}
fn main() -> i32 {
    var log = 0i32;
    let n = recover(log.ref);
    return 1i32 while n != 42i32;
    return 2i32 while log != 1234i32;
    0i32
}
"#;
    build_and_run_ok("catch_drop_o0", src);
    build_and_run_at("catch_drop_o2", src, OptimizationLevel::O2);
}

#[test]
fn let_else_linear_coverage() {
    let defs = r#"
struct Token { id: i32, }
impl Linear for Token {}
struct Pair { tag: i32, tok: Token, }
enum Tagged { item(i32, Token), empty, other, }
enum ReadErr { Missing, }
fn read() -> !ReadErr Token { error ReadErr.Missing }
enum Choice { left(Token), right(Token), empty, }
fn consume(t: Token) -> i32 { let Token { id } = t; id }
"#;
    with_reject_batch("unmatched_linear", || {
        for (tag, source) in [
            (
                "tuple_sibling",
                "let (0, tok) = (n, t) else { return 0; }; consume(tok)",
            ),
            (
                "record_sibling",
                "let Pair { tag: 0, tok } = Pair { tag: n, tok: t } else { return 0; }; consume(tok)",
            ),
            (
                "variant_field",
                "let Tagged.item(0, tok) = Tagged.item(n, t) else { return 0; }; consume(tok)",
            ),
            (
                "variant_union",
                "let Tagged.empty or Tagged.other = Tagged.item(n, t) else { return 0; }; 1",
            ),
            (
                "computed_filter",
                "let tok and n is 0 = t else { return 0; }; consume(tok)",
            ),
            (
                "direct_linear",
                "let Token { id: 0 } = t else { return 0; }; 1",
            ),
            (
                "optional_sibling",
                "let y: ?i32 = n; let (v?, tok) = (y, t) else { return 0; }; consume(tok) + v",
            ),
            (
                "correlated",
                "let (true, true, tok) or (false, false, tok) = (n == 1, n == 2, t) else { return 0; }; consume(tok)",
            ),
        ] {
            let program = format!(
                "{defs}\nfn check(n: i32, t: Token) -> i32 {{ {source} }}\nfn main() -> i32 {{ check(1, Token {{ id: 2 }}) }}"
            );
            let case = TempCase::new(tag);
            let err = collect_check_err(tag, &case.write("main.fl", &program), &program);
            if !err.contains("E7409") || !err.contains("discards an unmatched `Linear` payload") {
                record_or_panic(format!(
                    "[{tag}] expected unmatched linear diagnostic: {err}"
                ));
            }
        }
    });
    assert_check_ok(
        "linear_empty_cases",
        &format!(
            r#"{defs}
fn choose(x: Choice) -> i32 {{
    let Choice.left(t) or Choice.right(t) = x else {{ return 0; }};
    consume(t)
}}
fn maybe(x: ?Token) -> i32 {{
    let (t?, _) = (x, 0i32) else {{ return 0; }};
    consume(t)
}}
fn either(x: bool, t: Token) -> i32 {{
    let (true, tok) or (false, tok) = (x, t) else {{ return 0; }};
    consume(tok)
}}
fn main() -> i32 {{
    let value! = read() else {{ return 0; }};
    consume(value) + choose(Choice.empty) + maybe(Token {{ id: 1 }}) + either(true, Token {{ id: 2 }})
}}
"#
        ),
    );
}

#[test]
fn let_else_linear_coverage_preserves_drop_and_rearms_replacement() {
    let out = build_and_run_ok(
        "linear_else_drop",
        r#"
use std.os.linux;

struct Token { id: i32, }
impl Linear for Token {}
fn consume(t: Token) -> i32 { let Token { id } = t; id }

struct Guard { id: i32, }
impl Drop for Guard {
    fn drop(*self) {
        let _ = linux.write_str(2, "released\n", 0);
    }
}

enum Choice { item(Token), other(Guard), }

fn choose(x: Choice) -> i32 {
    let Choice.item(t) = x else { return 0; };
    consume(t)
}

pub fn main() -> i32 {
    let a = choose(Choice.item(Token { id: 4 }));
    let b = choose(Choice.other(Guard { id: 7 }));
    a + b - 4
}
"#,
    );
    assert_eq!(
        out.stderr.as_slice(),
        b"released\n",
        "drop only the unmatched guard"
    );

    let source = r#"
struct Token { id: i32, }
impl Linear for Token {}
fn consume(t: Token) -> i32 { let Token { id } = t; id }
enum Choice { item(Token), empty, }

fn check(x: Choice) -> i32 {
    var owner = x;
    let Choice.item(t) = owner else {
        owner = Choice.item(Token { id: 4 });
        return 0;
    };
    consume(t)
}
pub fn main() -> i32 { check(Choice.empty) }
"#;
    let tag = "linear_else_replacement";
    let case = TempCase::new(tag);
    let err = collect_check_err(tag, &case.write("main.fl", source), source);
    assert!(
        err.contains("E7409")
            && err.contains("before returning")
            && !err.contains("before overwriting"),
        "only the replacement carries an outstanding linear obligation: {err}"
    );
}

#[test]
fn issue_0345_terminal_recovery_values_and_guards_are_checked() {
    let defs = r#"
enum ReadErr { Missing, }
fn read() -> !ReadErr i32 { error ReadErr.Missing }
"#;
    with_reject_batch("recovery_types", || {
        for (tag, arms) in [
            ("ordinary", "ReadErr.Missing => true,"),
            ("post", "catch _ => true,"),
            (
                "pre_mid_post",
                "catch _ => {}, ReadErr.Missing => 1i32, catch _ => true,",
            ),
            ("mid_post", "ReadErr.Missing => 1i32, catch _ => true,"),
            (
                "pre_guard",
                "catch _ if 2i32 => {}, _ => {}, catch _ => 1i32,",
            ),
            ("mid_guard", "_ if 2i32 => {}, catch _ => 1i32,"),
            ("post_guard", "catch _ if 2i32 => 1i32,"),
        ] {
            let src = format!("{defs} fn main() -> i32 {{ read()! {{ {arms} }} }}");
            assert_rejects_semantic(tag, &src, &["E2202"]);
        }
    });
}

#[test]
fn issue_0345_staged_recovery_preserves_output_row_and_success_payload() {
    let src = r#"
enum ReadErr { Missing, }
enum RetryErr { Later, }
fn read(ok: bool) -> !ReadErr i32 {
    if ok { 42i32 } else { error ReadErr.Missing }
}
fn recover(ok: bool) -> !RetryErr i32 {
    read(ok)! {
        catch _ => false,
        ReadErr.Missing => true,
        catch _ => error RetryErr.Later,
    }
}
fn main() -> i32 {
    let a = recover(true)! { RetryErr.Later => 0i32, };
    let b = recover(false)! { RetryErr.Later => 7i32, };
    return 1i32 while a != 42i32;
    return 2i32 while b != 7i32;
    0i32
}
"#;
    build_and_run_ok("recovery_row_o0", src);
    build_and_run_at("recovery_row_o2", src, OptimizationLevel::O2);
}

#[test]
fn issue_0349_range_bounds_require_one_integer_type() {
    for (tag, bounds) in [
        ("bool_bounds", "false..true"),
        ("float_bounds", "1.0f32..=2.0f32"),
        ("mixed_bounds", "1i32..=2u32"),
        ("mixed_end", "1i32..true"),
        ("mixed_start", "0..true"),
    ] {
        let src = format!("pub fn f() {{ for i in {bounds} {{ let _ = i; }} }}");
        assert_rejects_semantic(tag, &src, &["E2202"]);
    }
    assert_rejects_semantic(
        "range_guard_type",
        "pub fn f() { for i if i in 0i32..2i32 {} }",
        &["E2202"],
    );
    assert_rejects_semantic(
        "large_inline_distance",
        "pub fn f() { inline for _ in -2..=170141183460469231731687303715884105727 {} }",
        &["exceeds comptime unroll budget"],
    );
}

#[test]
fn issue_0349_inclusive_range_stops_at_maximum() {
    let src = r#"
fn bound(log: *i32, v: u8) -> u8 {
    log.* = log.* * 10i32 + (v - 253u8).as(i32);
    v
}
pub fn main() -> i32 {
    var log = 0i32;
    var count = 0i32;
    for i in bound(log.ref, 254u8)..=bound(log.ref, 255u8) {
        count = count + 1i32;
        return 1i32 while count > 2i32;
        if i == 255u8 { continue; }
        return 2i32 while i != 254u8;
    }
    return 3i32 while log != 12i32 or count != 2i32;
    for i in 127i8..=127i8 {
        count = count + 1i32;
        return 4i32 while i != 127i8 or count > 3i32;
    }
    for i in 255u8..=254u8 { return 5i32; }
    for i in 255u8..255u8 { return 6i32; }
    for i in -1..=1i8 { count = count + 1i32; }
    return 7i32 while count != 6i32;
    for i if i != 255u8 in 254u8..=255u8 {
        count = count + 1i32;
        return 8i32 while count > 7i32;
    }
    return 9i32 while count != 7i32;
    inline for _ in 170141183460469231731687303715884105727..=170141183460469231731687303715884105727 {
        count = count + 1i32;
    }
    return 10i32 while count != 8i32;
    0i32
}
"#;
    build_and_run_ok("inclusive_max_o0", src);
    build_and_run_at("inclusive_max_o2", src, OptimizationLevel::O2);
}

#[test]
fn issue_0319_literal_shapes_must_match_the_target() {
    for (tag, ty, expr) in [
        ("record_scalar", "i32", "{ value: 12i32 }"),
        ("record_nominal", "Item", "{ value: 12i32 }"),
        ("range_scalar", "i32", "1..3"),
        ("range_nominal", "Item", "1..3"),
        ("range_inclusive", "Range<i32>", "1..=3"),
        ("range_bound", "Range<u32>", "1i32..3i32"),
        ("range_mixed", "Range<i32>", "1..true"),
    ] {
        let source = format!(
            "use std.prelude.*; struct Item {{ value: i32, }} pub fn read() -> {ty} {{ {expr} }}"
        );
        assert_rejects_semantic(tag, &source, &["E2202"]);
    }
}

#[test]
fn issue_0319_ranges_retain_their_nominal_shape() {
    let source = r#"
use std.prelude.*;
fn width(r: Range<i32>) -> i32 { r.end - r.start }
fn main() -> i32 {
    let bounded: Range<i32> = 2..5;
    let inferred = 1..5i32;
    let lower: RangeFrom<i32> = 2..;
    let upper: RangeTo<i32> = ..5;
    let closed: RangeInclusive<i32> = 2..=5;
    let through: RangeToInclusive<i32> = ..=6;
    let full: RangeFull = ..;
    return 1 while width(bounded) != 3 or width(inferred) != 4;
    return 2 while lower.start != 2 or upper.end != 5 or through.end != 6;
    return 3 while closed.start().* != 2 or closed.end().* != 5;
    0
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        build_and_run_at("range_values", source, opt);
    }
}

#[test]
fn dr_0008_reach_requirements_follow_argument_roots() {
    let contracts = r#"
fn keep(p: *i32) -> i32
where requires:lasting reach_static(p)
{
    p.*
}
fn covered(p: *i32, q: *i32) -> i32
where requires:roots reach_subset(p, q)
{
    p.*
}
"#;
    for (tag, body) in [
        ("local", "var x = 42i32; keep(x.ref)"),
        (
            "distinct",
            "var x = 42i32; var y = 0i32; covered(x.ref, y.ref)",
        ),
    ] {
        let source = format!("{contracts} pub fn main() -> i32 {{ {body} }}");
        assert_rejects_semantic(tag, &source, &["E7306"]);
    }
    // Plain function-pointer coercion is rejected during elaboration,
    // before the memory verifier sees any argument roots.
    assert_rejects_semantic(
        "erase",
        &format!("{contracts} pub fn main() -> i32 {{ let f: fn(*i32) -> i32 = keep; 0 }}"),
        &["E2268"],
    );
    assert_rejects_semantic(
        "cycle",
        &format!(
            r#"{contracts}
pub fn cycle(p: *i32, q: *i32) -> i32
where requires:roots reach_subset(p, q) and reach_subset(q, p)
{{
    keep(p)
}}
"#
        ),
        &["E7306"],
    );
    let src = format!(
        r#"{contracts}
static G: i32 = 42;
fn pass(p: *i32, q: *i32, r: *i32) -> i32
where requires:roots reach_subset(p, q) and reach_subset(q, r) and reach_static(r)
{{
    keep(p) + covered(p, r)
}}
pub fn main() -> i32 {{
    pass(G.ref, G.ref, G.ref) - 84
}}
"#
    );
    build_and_run_ok("reach_transitive", &src);
}

#[test]
fn dr_0008_detached_threads_require_independent_arguments() {
    for (tag, call) in [
        (
            "spawn_arg",
            "thread.spawn_with(view, |s: str| -> usize { s.len() })",
        ),
        (
            "builder_arg",
            "ThreadBuilder.new().spawn_with(view, |s: str| -> usize { s.len() })",
        ),
        ("spawn_capture", "thread.spawn(|| -> usize { view.len() })"),
        (
            "builder_capture",
            "ThreadBuilder.new().spawn(|| -> usize { view.len() })",
        ),
    ] {
        let src = format!(
            r#"
use std.prelude.*;
use std.sync.thread;
use std.sync.thread.ThreadBuilder;
pub fn main() -> i32 {{
    var text = String.from_str("hello")!;
    let view = text.as_str();
    let _ = {call} match {{ h! => h.join(), error _ => return 1 }};
    0
}}
"#
        );
        assert_rejects_semantic(tag, &src, &["cannot prove `reach_static`"]);
    }
}

#[test]
fn dr_0008_detached_threads_accept_owned_and_static_inputs() {
    build_and_run_ok(
        "detached_inputs",
        r#"
use std.prelude.*;
use std.sync.thread;
pub fn main() -> i32 {
    let a = thread.spawn_with("hello", |s: str| -> usize { s.len() }) match {
        h! => h,
        error _ => return 1,
    };
    let b = thread.spawn(|| -> i32 { 42 }) match {
        h! => h,
        error _ => return 2,
    };
    let n = a.join() match { x! => x, error _ => return 3 };
    let v = b.join() match { x! => x, error _ => return 4 };
    if n == 5 and v == 42 { 0 } else { 5 }
}
"#,
    );
}

#[test]
fn dr_0009_pointer_ghost_facts_follow_the_storage() {
    let contract = r#"
fn write_value(p: *i32)
where requires:permission p.ghost.mutability == .writable and p.ghost.alignment >= 4
{
    p.* = 42;
}
"#;
    for (tag, src) in [
        (
            "immutable",
            "pub fn main() -> i32 { let x = 0i32; write_value(x.ref); x }",
        ),
        ("unknown", "pub fn caller(p: *i32) { write_value(p); }"),
        (
            "alignment",
            "pub fn caller(p: *i32)\nwhere requires:permission p.ghost.mutability == .writable and p.ghost.alignment >= 2\n{ write_value(p); }",
        ),
        (
            "readonly",
            "pub fn caller(p: *i32)\nwhere requires:permission p.ghost.mutability == .read_only\n{ p.* = 42; }",
        ),
    ] {
        assert_rejects_semantic(tag, &format!("{contract} {src}"), &["E7305"]);
    }
    let src = format!(
        r#"{contract}
fn forward(p: *i32)
where requires:permission p.ghost.mutability == .writable and p.ghost.alignment >= 4
{{
    write_value(p);
}}
pub fn main() -> i32 {{
    var x = 0i32;
    let alias = x.ref;
    forward(alias);
    x - 42
}}
"#
    );
    build_and_run_ok("ghost_forward", &src);
}

#[test]
fn dr_0009_slice_permissions_and_ghost_domain_checks() {
    let contract = r#"
fn length(s: Slice<i32>) -> usize
where requires:permission s.ghost.mutability == .writable
{
    s.len()
}
"#;
    assert_rejects_semantic(
        "readonly_slice",
        &format!(
            r#"{contract}
pub fn main() -> i32 {{
    let xs: Array<i32, 2> = [4, 5];
    let _ = length(xs.as_slice());
    0
}}
"#
        ),
        &["E7305"],
    );
    build_and_run_ok(
        "writable_slice",
        &format!(
            r#"{contract}
pub fn main() -> i32 {{
    var xs: Array<i32, 2> = [4, 5];
    if length(xs.as_slice()) == 2 {{ 0 }} else {{ 1 }}
}}
"#
        ),
    );
    for (ty, atom) in [
        ("i32", "p.ghost.mutability == .writable"),
        ("Slice<i32>", "p.ghost.alignment >= 4"),
        ("*i32", "p.ghost.alignment >= 3"),
        ("*i32", "p.ghost.mutability == .other"),
    ] {
        assert_rejects_semantic(
            "bad_ghost_domain",
            &format!("pub fn invalid(p: {ty})\nwhere requires:permission {atom}\n{{}}"),
            &["invalid resource predicate"],
        );
    }
    assert_rejects_semantic(
        "mixed_predicate",
        r#"
pub fn mixed(p: *i32, n: i32)
where requires:permission p.ghost.mutability == .writable and n
{}
"#,
        &["E2202"],
    );
}

#[test]
fn trait_value_receiver_is_a_scoped_read_only_input() {
    let source = r#"
trait Inspect {
    ^attrs.purity.value_receiver
    pure fn inspect(*self, other: *u32) -> u32;
}
struct Inner { raw: u32 }
struct Data { inner: Inner, link: *u32 }
impl Inspect for Data {
    pure fn inspect(*self, other: *u32) -> u32 {
        let field = self.inner.raw;
        field.*
    }
}
fn main() -> u32 {
    let n = 11u32;
    let d = Data { inner: Inner { raw: 3u32 }, link: n.ref };
    d.inspect(n.ref)
}
"#;
    assert_check_ok("value_receiver_nested_field", source);
    with_reject_batch("value_receiver", || {
        for (name, body) in [
            ("write", "field.* = 7u32; field.*"),
            ("other_argument", "other.*"),
            ("stored_pointer", "let p = self.link.*; p.*"),
            (
                "alias_write",
                "let alias = self; alias.inner.raw.* = 1u32; field.*",
            ),
        ] {
            assert_rejects_semantic(name, &source.replace("field.*", body), &["E7501", "P4"]);
        }
        // DR-0015 forbids projecting a plain pointer before the purity
        // pass runs. A direct read is legal only outside a pure function.
        let volatile = source.replace("Inner { raw: u32", "Inner { ^attrs.mem.volatile raw: u32");
        assert_rejects_semantic("value_receiver_volatile_pointer", &volatile, &["E2263"]);
        let direct = volatile.replace(
            "let field = self.inner.raw;\n        field.*",
            "self.inner.raw.*",
        );
        assert_rejects_semantic("value_receiver_volatile", &direct, &["E7501"]);
        let impure = direct
            .replace("^attrs.purity.value_receiver", "")
            .replace("pure fn inspect", "fn inspect");
        assert_check_ok("volatile_direct_read", &impure);
        assert_rejects_semantic(
            "value_receiver_raw_write",
            &format!(
                "use builtin.mem.target;\n{}",
                source.replace(
                    "field.*",
                    "unsafe { target.Memory.ptr_write'intrinsic(field, 42u32); } field.*"
                )
            ),
            &["E7501", "P4"],
        );
        assert_rejects_semantic(
            "value_receiver_raw_address",
            &format!(
                "use builtin.mem.target;\n{}",
                source.replace(
                    "field.*",
                    "unsafe { target.Memory.raw_read'intrinsic(0usize).as(u32) }"
                )
            ),
            &["E7501", "P4"],
        );
        assert_rejects_semantic(
            "unmarked_trait",
            &source.replace("^attrs.purity.value_receiver", ""),
            &["E7501", "P4"],
        );
        assert_rejects_semantic(
            "value_receiver_free",
            r#"
^attrs.purity.value_receiver
pure fn bad(p: *u32) -> u32 { p.* }
fn main() {}
"#,
            &["only valid on a runtime trait method"],
        );
        assert_rejects_semantic(
            "value_receiver_impl_only",
            r#"
trait Read { pure fn read(*self) -> u32; }
struct Id { raw: u32 }
impl Read for Id {
    ^attrs.purity.value_receiver
    pure fn read(*self) -> u32 { self.raw.* }
}
fn main() {}
"#,
            &["only valid on a runtime trait method"],
        );
        for declaration in ["pure fn read(self) -> u32;", "fn read(*self) -> u32;"] {
            let bad = format!(
                "trait Read {{ ^attrs.purity.value_receiver {declaration} }} fn main() {{}}"
            );
            assert_rejects_semantic("value_receiver_shape", &bad, &["leading `*self`"]);
        }
        let forward = source.replace(
            "fn main()",
            "pure fn forward(d: *Data, p: *u32) -> u32 { d.inspect(p) }\nfn main()",
        );
        assert_rejects_semantic(
            "value_receiver_call_through_ordinary_pointer",
            &forward,
            &["E7501", "P4"],
        );
    });
}

#[test]
fn option_case_requires_explicit_unsafe_evidence() {
    let template = r#"
struct Id { raw: u32 }
unsafe impl OptionCase for Id {
    pure fn option_case_is_some(*self) -> bool { self.raw.* != 0u32 }
    unsafe fn option_case_null() -> Self { Id { raw: 0u32 } }
}
fn main() -> bool { let n: ?Id = null; n matches null }
"#;
    assert_check_ok("option_case_read_only", template);
    assert_rejects_semantic(
        "option_case_missing_pure",
        &template.replace("pure fn", "fn"),
        &["must be implemented as `pure fn`"],
    );
    assert_rejects_semantic(
        "option_case_mutates_tag",
        &template.replace("self.raw.* !=", "self.raw.* = 7u32; self.raw.* !="),
        &["E7501", "P4"],
    );
    assert_rejects_semantic(
        "option_case_safe_impl",
        &template.replace("unsafe impl", "impl"),
        &["requires `unsafe impl`"],
    );
    assert_rejects_semantic(
        "option_case_safe_null",
        &template.replace("unsafe fn", "fn"),
        &["unsafe fn` boundary"],
    );
}

#[test]
fn option_case_external_handles() {
    for name in ["vk_kit", "silver_window"] {
        let case = TempCase::new(name);
        let entry = repo_root().join("packages").join(name).join("src/lib.fl");
        let report = luna::fcu_driver::test_path_fcu(
            &entry,
            &sysroot_dir(),
            shared_cache_dir(),
            &case.root,
            FcuBuildOptions {
                jobs: 2,
                include_dev_dependencies: true,
                ..Default::default()
            },
        )
        .unwrap_or_else(|err| panic!("{name}: {err}"));
        assert_eq!(report.failed_tests, 0, "{name}: {:?}", report.cases);
        assert!(report.passed_tests > 0, "{name}");
    }
}

#[test]
fn issue_0214_simd_lane_domains() {
    with_reject_batch("simd lanes", || {
        for (tag, lane, op) in [
            ("float_shift", "f32", "shl(v)"),
            ("integer_sqrt", "i32", "sqrt()"),
            ("float_swap", "f32", "swap_bytes()"),
            ("float_reduce", "f32", "reduce_or()"),
            ("float_sat", "f32", "saturating_add(v)"),
            ("integer_fma", "i32", "fma(v, v)"),
        ] {
            let source = format!(
                "use std.simd.Simd;\npub fn probe(v: Simd<{lane}, 4>) {{ let _ = v.{op}; }}\nfn main() -> i32 {{ 0i32 }}"
            );
            let required = if lane == "f32" {
                "is_int_lane"
            } else {
                "is_float_lane"
            };
            assert_rejects_semantic(tag, &source, &[required]);
        }
    });
}

#[test]
fn issue_0214_simd_byte_swap() {
    let source = r#"
use std.simd.Simd;
fn main() -> i32 {
    let a? = Simd<u8, 16>.splat(0xa5u8).with(3usize, 7u8) else { return 4i32; }
    let b = Simd<i8, 16>.splat(-7i8);
    let c = Simd<u16, 8>.splat(0x1234u16);
    let d = Simd<f32, 4>.splat(4.0f32);
    if not d.sqrt().eq(Simd<f32, 4>.splat(2.0f32)).all() { return 5i32; }
    if not a.swap_bytes().eq(a).all() { return 1i32; }
    if not b.swap_bytes().eq(b).all() { return 2i32; }
    if not c.swap_bytes().eq(Simd<u16, 8>.splat(0x3412u16)).all() { return 3i32; }
    0i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        build_and_run_at("simd_swap", source, opt);
    }
}

#[test]
fn issue_0215_bit_assignment_diagnostics() {
    with_reject_batch("bit assignment", || {
        for (tag, idx) in [
            ("bit_negative", "-1i32"),
            ("bit_end", "32usize"),
            ("bit_bool", "true"),
        ] {
            let source = format!(
                "fn patch(p: *BitVec<32>) {{ p.*[{idx}] = 1u8'bitvec[0..1]; }}\nfn main() -> i32 {{ 0i32 }}"
            );
            assert_rejects_semantic(tag, &source, &["E2238"]);
        }
        assert_rejects_semantic(
            "bit_index_impure",
            r#"
fn next(p: *usize) -> usize { p.* }
pure fn patch(v: BitVec<32>, p: *usize) -> BitVec<32> {
    var bits = v;
    bits[next(p)] = 1u8'bitvec[0..1];
    bits
}
fn main() -> i32 { 0i32 }
"#,
            &["E7501"],
        );
    });
}

#[test]
fn issue_0317_dynamic_slice_type() {
    for ty in ["u32", "bool"] {
        let src = format!(
            "pub fn read(bits: BitVec<16>, lo: usize, hi: usize) -> {ty} {{ bits[lo..hi] }}\nfn main() -> i32 {{ 0i32 }}"
        );
        assert_rejects_semantic("window_type", &src, &["E2238", "E2202"]);
    }
    for (tag, expr) in [
        ("unknown_width", "bits[lo..hi]"),
        ("negative_width", "bits[(lo + 1usize)..lo]"),
        ("large_width", "bits[lo..(lo + 17usize)]"),
        ("invalid_bound", "bits[false..hi]"),
    ] {
        let src = format!(
            "pub fn read(bits: BitVec<16>, lo: usize, hi: usize) {{ let _ = {expr}; }}\nfn main() -> i32 {{ 0i32 }}"
        );
        assert_rejects_semantic(tag, &src, &["E2238"]);
    }
}

#[test]
fn issue_0215_comptime_bit_window() {
    let src = r#"
comptime fn patch(lo: usize, hi: usize) -> bool {
    var bits: BitVec<8> = 0xA5;
    let pair: BitVec<2> = 3;
    bits[lo..hi] = pair;
    let slice: BitVec<2> = bits[lo..hi];
    bits == 0xBD and slice == pair
}
const OK: bool = patch(3usize, 5usize);
fn main() -> i32 { if OK { 0i32 } else { 1i32 } }
"#;
    build_and_run_ok("ct_bit_window", src);
    assert_rejects_semantic(
        "ct_bit_width",
        &src.replace("5usize", "4usize"),
        &["expected 2 bits"],
    );
}

#[test]
fn issue_0215_nested_compound_diagnostics() {
    with_reject_batch("compound bit assignment", || {
        assert_rejects_semantic(
            "relative_bound",
            "fn patch(p: *BitVec<16>) { p.*[4..8][4] = 1u8'bitvec[0..1]; }\nfn main() -> i32 { 0i32 }",
            &["E2238"],
        );
        assert_rejects_semantic(
            "missing_bit_add",
            "fn patch(p: *BitVec<16>) { p.*[4..8] += 1u8'bitvec[0..4]; }\nfn main() -> i32 { 0i32 }",
            &["E2269"],
        );
        assert_rejects_semantic(
            "wrong_bit_output",
            r#"
struct Change { value: u8 }
impl Add<.Rhs = Change> for BitVec<4> {
    assoc Output: Type = u8;
    fn add(self, rhs: Change) -> u8 { rhs.value }
}
fn patch(p: *BitVec<16>) { p.*[4..8] += Change { value: 1u8 }; }
fn main() -> i32 { 0i32 }
"#,
            &["E2202"],
        );
    });
}

#[test]
fn issue_0215_nested_comptime_protocol() {
    build_and_run_ok(
        "ct_nested_add",
        r#"
enum Edit { flip, keep }

comptime impl ComptimeAdd<.Rhs = Edit> for BitVec<2> {
    assoc Output: Type = BitVec<2>;
    pure comptime fn add(self, rhs: Edit) -> BitVec<2> {
        rhs match { .flip => not self, .keep => self }
    }
}

comptime fn patch(lo: usize, hi: usize) -> bool {
    var bits: BitVec<8> = 0xA5;
    bits[2..6][lo..hi] += if lo == 1usize { .flip } else { .keep };
    bits == 0xBD
}
const OK: bool = patch(1usize, 3usize);
fn main() -> i32 { if OK { 0i32 } else { 1i32 } }
"#,
    );
}

#[test]
fn handler_result_binder_preserves_success_and_maps_error() {
    build_and_run_ok(
        "handler_success_binder",
        r#"
enum ReadErr { Invalid }
enum DecodeErr { Syntax }
struct Translate {}
impl HandleError<ReadErr, !DecodeErr T> for Translate where T {
    fn handle_error(*self, value: ReadErr) -> !DecodeErr T {
        error DecodeErr.Syntax
    }
}
fn read(ok: bool) -> !ReadErr i32 {
    if ok { 23i32 } else { error ReadErr.Invalid }
}
fn translate(ok: bool) -> !DecodeErr i32 {
    read(ok).use(Translate {})
}
pub fn main() -> i32 {
    let success = translate(true)! { DecodeErr.Syntax => return 1i32, };
    let failure = translate(false)! { DecodeErr.Syntax => 19i32, };
    success + failure - 42i32
}
"#,
    );
}

#[test]
fn ordinary_type_arguments_capture_nested_runtime_quotes() {
    build_and_run_ok(
        "ordinary_type_nested_runtime_quotes",
        r#"
struct Token where quote key: lift *u32 { n: u32, }
struct Container where T { item: T, }
fn pass(comptime Dst: Type, dst: *Dst) -> &dst *Dst = dst;
pub fn main() -> i32 {
    var key = 0u32;
    var box_value = Container<Token<key.ref>> { item: Token<key.ref> { n: 17u32 } }
    let result = pass(Container<Token<key.ref>>, box_value.ref);
    if result.item.n.* == 17u32 { 0i32 } else { 1i32 }
}
"#,
    );
}

#[test]
fn ordinary_type_arguments_retain_runtime_identity_in_open_instances() {
    build_and_run_ok(
        "ordinary_type_identity",
        r#"
struct Token where quote key: lift *u32 {
    n: u32,
}

fn pass(comptime Dst: Type, dst: *Dst) -> &dst *Dst = dst;

fn relay(out: *T) -> &out *T where T: Type {
    pass(T, out)
}

fn main() -> i32 {
    var key = 0u32;
    var token = Token<key.ref> { n: 17u32 }
    let result = relay(token.ref);
    if result.n.* == 17u32 { 0i32 } else { 1i32 }
}
"#,
    );
}

#[test]
fn ordinary_type_arguments_reject_distinct_runtime_origins() {
    assert_rejects_semantic(
        "ordinary_type_distinct",
        r#"
struct Token where quote key: lift *u32 {
    n: u32,
}

fn pass(comptime Dst: Type, dst: *Dst) -> &dst *Dst = dst;

fn main() -> i32 {
    var left = 0u32;
    var right = 0u32;
    var token = Token<right.ref> { n: 17u32 }
    let _ = pass(Token<left.ref>, token.ref);
    0i32
}
"#,
        &["type mismatch"],
    );
}

#[test]
fn separation_of_loaded_pointer_checks_both_local_layouts() {
    let source = r#"
use std.prelude.*;
struct Source { stored: ?*Vec<u32> }
fn independent(src: *Source, dst: *Vec<u64>)
where
    requires separated(dst, src.stored.*'reach),
{}
fn create() -> Source {
    Source { stored: null }
}
pub fn main() {
    var input = create();
    var dst = Vec<u64>.new();
    independent(input.ref, dst.ref);
}
"#;
    assert_check_ok("local_typed_pointer", source);
    // A nested allocation may hold a Vec<u64>, but its address cannot be
    // the address of either stack descriptor.
    let nested = source.replace(
        "struct Source { stored: ?*Vec<u32> }",
        "struct Entry { values: Vec<u64> }\nstruct Source { stored: ?*Vec<Entry> }",
    );
    assert_check_ok("local_nested_allocation", &nested);
    for (name, ty) in [
        ("same", "Vec<u64>"),
        ("bytes", "u8"),
        ("container", "Outer"),
    ] {
        let src = source.replace("Vec<u32>", ty).replace(
            "struct Source",
            "struct Outer { inner: Vec<u64> }\nstruct Source",
        );
        assert_rejects_semantic(name, &src, &["E7307"]);
    }
}

#[test]
fn separation_uses_current_pointer_layout_after_an_input_write() {
    let source = r#"
struct Source { link: ?*u32 }
struct Frame { src: Source }
fn consume(src: *Frame, dst: ?*u64)
where
    requires separated(dst'reach, src.src.*.link'reach),
{}
fn forward(src: *Frame, dst: *u64, next: *u32) {
    src.src.link.* = next;
    consume(src, dst);
}
"#;
    assert_check_ok("updated_pointer", source);
    // The same pair can also have a direct requirement. A proof about
    // the loaded pointer must not discharge that second requirement.
    let both = source
        .replace("src: Source", "src: Source, data: u64")
        .replace(
            "where\n",
            "where\n    requires separated(src, dst'reach),\n",
        );
    assert_rejects_semantic("updated_pointer_and_root", &both, &["E7307"]);
    for (name, ty) in [("overlap", "u64"), ("raw", "u8"), ("nested", "Outer")] {
        let invalid = source.replace("u32", ty).replace(
            "struct Source",
            "struct Outer { inner: u64 }\nstruct Source",
        );
        assert_rejects_semantic(name, &invalid, &["E7307"]);
    }
}

#[test]
fn separation_forwards_an_unchanged_optional_pointer_field() {
    let source = r#"
struct Input { link: ?*u32 }
struct Ctx {
    input: Input,
    site: u32,
}
impl Ctx {
    fn call(*self, dest: *u32)
    where
        requires separated(dest, self.input.*.link'reach),
    {}
    fn opt(*self, dest: ?*u32)
    where
        requires separated(dest'reach, self.input.*.link'reach),
    {}
    fn untouched(*self, dest: *u32)
    where
        requires separated(dest, self.input.*.link'reach),
    {
        self.call(dest);
    }
    fn forward(*self, dest: *u32)
    where
        requires separated(dest, self.input.*.link'reach),
    {
        self.site.* = 4u32;
        self.call(dest);
    }
    fn wrapped(*self, dest: *u32)
    where
        requires separated(dest, self.input.*.link'reach),
    {
        self.site.* = 4u32;
        self.opt(dest);
    }
}

pub fn main() {
    var a = 1u32;
    var b = 2u32;
    var ctx = Ctx { input: Input { link: a.ref }, site: 0u32 }
    ctx.untouched(b.ref);
    ctx.forward(b.ref);
    ctx.wrapped(b.ref);
}
"#;
    assert_check_ok("optional_link", source);
    assert_rejects_semantic(
        "optional_link_rebound",
        &source.replace("self.site.* = 4u32;", "self.input.link.* = dest;"),
        &["E7307"],
    );
}

#[test]
fn separation_checks_loaded_reach_instead_of_the_input_slot() {
    assert_check_ok(
        "loaded_reach_values",
        r#"
use std.prelude.*;

struct Point {
    x: f64,
    y: f64,
}

fn require_independent(value: *T, buf: *Vec<u8>)
where
    T,
    requires separated(value.*'reach, buf.buffer()),
{
    buf.push(123u8);
}

fn loaded_scalar_product() {
    let pair = Point { x: 3.0, y: 4.0 }
    var bytes = Vec<u8>.new();
    require_independent(pair.ref, bytes.ref);
    std.panic.assert_eq(bytes.len(), 1usize);
}

fn loaded_literal() {
    let text = "abc";
    var bytes = Vec<u8>.new();
    require_independent(text.ref, bytes.ref);
    std.panic.assert_eq(bytes.len(), 1usize);
}

pub fn main() { loaded_scalar_product(); loaded_literal(); }
"#,
    );
    assert_rejects_semantic(
        "loaded_reach_cross",
        r#"
use std.prelude.*;

fn transfer(value: *T, dst: *u32)
where
    T,
    requires separated(value.*'reach, dst),
{
    dst.* = 42u32;
}

fn reject(p: *u32) {
    transfer(p.ref, p);
}

pub fn main() {
    var item = 3u32;
    reject(item.ref);
}
"#,
        &["E7307"],
    );
    assert_rejects_semantic(
        "loaded_reach_negative",
        r#"
use std.prelude.*;

fn require_independent(value: *T, buf: *Vec<u8>)
where
    T,
    requires separated(value.*'reach, buf.buffer()),
{
    buf.push(123u8);
}

fn reject_alias(out: *Vec<u8>) {
    let view = out.as_slice();
    require_independent(view.ref, out);
}

pub fn main() {
    var output = Vec<u8>.new();
    output.push(1u8);
    reject_alias(output.ref);
}
"#,
        &["E7307"],
    );
    assert_rejects_semantic(
        "loaded_reach_negptr",
        r#"
use std.prelude.*;

fn require_independent(value: *T, buf: *Vec<u8>)
where
    T,
    requires separated(value.*'reach, buf.buffer()),
{
    buf.push(123u8);
}

fn reject_alias(out: *Vec<u8>) {
    let view = out.get_ref(0usize).unwrap();
    require_independent(view.ref, out);
}

pub fn main() {
    var output = Vec<u8>.new();
    output.push(1u8);
    reject_alias(output.ref);
}
"#,
        &["E7307"],
    );
}

#[test]
fn shared_attribute_evaluation_and_reserved_writes() {
    build_and_run_ok(
        "attrs_ordered_object",
        r#"
const direct_passing = { label: true }
^direct_passing
effect ordinary(x: u32) -> u32;

pure comptime fn forwarded() -> meta.Object {
    let alignment = attrs.layout.align(64usize);
    alignment
}

^{ note: .outer }
^{ note: .inner, revision: 2u32 }
^forwarded()
struct Header {
    .revision 1u32,
    ^{ wire: .little }
    count: u32,
}

comptime fn checked() -> bool {
    let data = Header'attribute;
    data.len() == 3
        and (data.key(0) matches .__flurry_align?)
        and (data.key(1) matches .revision?)
        and (data.key(2) matches .note?)
        and (data.value(1, u32) matches 2u32?)
        and (data.get(.note, Symbol) matches .outer?)
        and not data.has_key(.wire)
}
const good: bool = checked();
pub fn main() -> i32 {
    if good and Type.align_of(Header) == 64usize { 0i32 } else { 1i32 }
}
"#,
    );
    with_reject_batch("attribute contracts", || {
        for (name, declaration, reason) in [
            (
                "duplicate",
                "const a = attrs.layout.align(8usize); ^a ^a struct Bad { x: u8 }",
                "duplicate official attribute",
            ),
            ("non_object", "^1u32 struct Bad {}", "attribute expression"),
            (
                "reserved",
                "const forged: meta.Object = { __flurry_abi: .c }",
                "reserved attribute key",
            ),
            (
                "append_reserved",
                "const forged = meta.Object.empty().appended(true, .key = .__flurry_volatile);",
                "reserved attribute key",
            ),
            (
                "edit_reserved",
                "const forged = attrs.layout.align(8usize).replaced(0, 32usize);",
                "reserved attribute key",
            ),
            (
                "conflict",
                "^attrs.compilation.inline_always ^attrs.compilation.inline_never fn bad() {}",
                "mutually exclusive",
            ),
            (
                "effect_alias",
                "const a = attrs.effects.direct_passing; ^a effect bad(x: u32) -> u32;",
                "direct passing",
            ),
            (
                "frame_limit",
                "^attrs.codegen.max_frame(64usize) mod m { ^attrs.codegen.max_frame(128usize) fn bad() {} }",
                "inherited limit",
            ),
        ] {
            assert_rejects_semantic(
                name,
                &format!("{declaration}\npub fn main() -> i32 {{ 0i32 }}"),
                &[reason],
            );
        }
    });
}
