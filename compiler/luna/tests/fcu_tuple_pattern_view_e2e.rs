//! End-to-end verification of `meta.patterns.TuplePatternView` (`2026-9-7-pattern-traits.fl`
//! and `2026-9-19-regex.fl`):
//!
//! 1. Custom heterogeneous tuple view (`PairBox`), `MatchPreparation.{bind, try_bind, test}`,
//!    and dependent slot views consuming `prefix.elements[0]` even when slot 0 is `_`.
//! 2. `impl TuplePatternView for RegexMatcher` executing the full `proposal_trace` multi-arm
//!    `matcher match { ("(ssh)://...", protocol, user, host, port, path, params) => ..., ... }`
//!    at both `-O0` and `-O2`.
//! 3. Compile-time negative rejections: arity mismatch, dynamic/or regex slot 0, invalid regex,
//!    missing `_` wildcard arm (`E2301`), forged `CodeBinding`, non-optional `try_bind`, and
//!    non-`bool` `test`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, check_path_fcu};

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

fn shared_cache_dir() -> &'static PathBuf {
    static CACHE: OnceLock<PathBuf> = OnceLock::new();
    CACHE.get_or_init(|| {
        let cache = std::env::temp_dir().join(format!(
            "luna_fcu_tuple_pattern_view_cache_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&cache);
        fs::create_dir_all(&cache).expect("create shared cache dir");
        cache
    })
}

fn stage_case(label: &str, with_regex: bool, main_src: &str) -> PathBuf {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "luna_fcu_tpv_case_{}_{}_{}",
        std::process::id(),
        n,
        label
    ));
    let _ = fs::remove_dir_all(&dir);
    let src_dir = dir.join("src");
    fs::create_dir_all(&src_dir).expect("create case src dir");

    let pkg_manifest = r#"pub const PACKAGE = {
    namespace: "test.tuple_pattern_view",
    name: "tpv_case",
    version: "0.1.0",
    entry: "src/main.fl",
    implicit_prelude: false,
    dependencies: {
        std: {
            namespace: "lang.flurry",
        },
    },
}
"#;
    fs::write(dir.join("package.fl"), pkg_manifest).expect("write package.fl");

    if with_regex {
        let regex_src_root = repo_root().join("packages/regex_engine/src");
        for fname in [
            "ct_parser.fl",
            "ct_automaton.fl",
            "ct_codegen.fl",
            "staged.fl",
        ] {
            let src = fs::read_to_string(regex_src_root.join(fname))
                .unwrap_or_else(|e| panic!("read {fname}: {e}"));
            fs::write(src_dir.join(fname), src).expect("write regex module");
        }
    }

    fs::write(src_dir.join("main.fl"), main_src).expect("write main.fl");
    dir
}

fn build_and_run_exit_code(
    label: &str,
    with_regex: bool,
    main_src: &str,
    opt_level: OptimizationLevel,
) -> i32 {
    let dir = stage_case(label, with_regex, main_src);
    let bin = dir.join("case_bin");
    let opts = FcuBuildOptions {
        opt_level,
        lto_mode: LtoMode::None,
        jobs: 2,
        verify_modules: true,
        ..FcuBuildOptions::default()
    };
    build_path_fcu(&dir, &sysroot_dir(), shared_cache_dir(), &bin, opts)
        .unwrap_or_else(|e| panic!("build failed for {label} ({opt_level:?}): {e}"));
    let out = Command::new(&bin)
        .output()
        .unwrap_or_else(|e| panic!("run failed for {label}: {e}"));
    out.status.code().unwrap_or(-1)
}

#[test]
fn tuple_pattern_view_custom_heterogeneous_and_dependent_e2e() {
    let src = r#"
use meta.{
    CodeBinding,
    ExprCode,
    MatchPreparation,
    PatternInput,
    TuplePatternPrefix,
    TuplePatternSlot,
    TuplePatternStart,
    TuplePatternView,
}
use meta.compilation;
use std.prelude.*;

-- 1. Custom heterogeneous tuple view with `MatchPreparation.test` & static arity checking.
struct PairBox {
    active: bool,
    code: i32,
    label: str,
}

struct PairPlan {
    subject: CodeBinding<PairBox>,
}

impl TuplePatternView for PairBox {
    assoc Plan: Type = PairPlan;

    comptime fn tuple_pattern_view_begin(
        subject: CodeBinding<PairBox>,
        arity: usize,
    ) -> TuplePatternStart<PairPlan> {
        if arity != 2usize {
            compilation.err("PairBox tuple pattern requires exactly 2 elements");
        }
        var prep = MatchPreparation.empty();
        let active_q: < p: PairBox |- bool > = '(p.active);
        prep.check(ExprCode.from_quoted(active_q).bind(.p, subject));
        TuplePatternStart<PairPlan>.new(PairPlan { subject: subject }, .prepare = prep)
    }

    comptime fn tuple_pattern_view_next(
        plan: PairPlan,
        prefix: TuplePatternPrefix<PairBox>,
        item: PatternInput,
    ) -> TuplePatternSlot<PairPlan> {
        let _ = item;
        if prefix.index() == 0usize {
            let q: < p: PairBox |- i32 > = '(p.code);
            TuplePatternSlot<PairPlan>.new(ExprCode.from_quoted(q).bind(.p, plan.subject), plan)
        } else {
            let q: < p: PairBox |- str > = '(p.label);
            TuplePatternSlot<PairPlan>.new(ExprCode.from_quoted(q).bind(.p, plan.subject), plan)
        }
    }

    comptime fn tuple_pattern_view_finish(
        plan: PairPlan,
        prefix: TuplePatternPrefix<PairBox>,
    ) -> MatchPreparation {
        let _ = plan;
        let _ = prefix;
        MatchPreparation.empty()
    }
}

-- 2. Dependent view: slot 1 depends on `prefix.elements[0]` even when slot 0 is `_`,
--    and uses `MatchPreparation.bind` for a shared intermediate runtime computation.
struct ScaledView {
    base: i32,
    factor: i32,
}

struct ScaledPlan {
    subject: CodeBinding<ScaledView>,
    doubled_factor: CodeBinding<Any>,
}

impl TuplePatternView for ScaledView {
    assoc Plan: Type = ScaledPlan;

    comptime fn tuple_pattern_view_begin(
        subject: CodeBinding<ScaledView>,
        arity: usize,
    ) -> TuplePatternStart<ScaledPlan> {
        if arity != 2usize {
            compilation.err("ScaledView requires arity 2");
        }
        var prep = MatchPreparation.empty();
        let df_q: < s: ScaledView |- i32 > = '(s.factor * 2i32);
        let df_bind = prep.bind(ExprCode.from_quoted(df_q).bind(.s, subject));
        TuplePatternStart<ScaledPlan>.new(
            ScaledPlan {
                subject: subject,
                doubled_factor: df_bind,
            },
            .prepare = prep,
        )
    }

    comptime fn tuple_pattern_view_next(
        plan: ScaledPlan,
        prefix: TuplePatternPrefix<ScaledView>,
        item: PatternInput,
    ) -> TuplePatternSlot<ScaledPlan> {
        let _ = item;
        if prefix.index() == 0usize {
            let q: < s: ScaledView |- i32 > = '(s.base + 1i32);
            TuplePatternSlot<ScaledPlan>.new(ExprCode.from_quoted(q).bind(.s, plan.subject), plan)
        } else {
            let e0? = prefix.element(0usize) else {
                compilation.err("missing prefix element 0");
            }
            let q: < prev: i32, df: i32 |- i32 > = '(prev * df);
            let bound_q = ExprCode.from_quoted(q)
                .bind(.prev, e0)
                .bind(.df, plan.doubled_factor);
            TuplePatternSlot<ScaledPlan>.new(bound_q, plan)
        }
    }

    comptime fn tuple_pattern_view_finish(
        plan: ScaledPlan,
        prefix: TuplePatternPrefix<ScaledView>,
    ) -> MatchPreparation {
        let _ = plan;
        let _ = prefix;
        MatchPreparation.empty()
    }
}

fn classify_pair(p: PairBox) -> i32 {
    p match {
        (0i32, "root") => 10i32,
        (0i32, name) => if name == "other" { 11i32 } else { 12i32 },
        (n, "special") if n > 5i32 => n + 100i32,
        (_, label) => if label == "any" { 20i32 } else { 21i32 },
        _ => -1i32,
    }
}

pub fn main() -> i32 {
    let p_inactive = PairBox { active: false, code: 0i32, label: "root" };
    if classify_pair(p_inactive) != -1i32 { return 1i32; }

    let p_root = PairBox { active: true, code: 0i32, label: "root" };
    if classify_pair(p_root) != 10i32 { return 2i32; }

    let p_other = PairBox { active: true, code: 0i32, label: "other" };
    if classify_pair(p_other) != 11i32 { return 3i32; }

    let p_special = PairBox { active: true, code: 7i32, label: "special" };
    if classify_pair(p_special) != 107i32 { return 4i32; }

    let p_any = PairBox { active: true, code: 3i32, label: "any" };
    if classify_pair(p_any) != 20i32 { return 5i32; }

    -- Dependent view with explicit binding `(b, v)`: base=4 -> e0=5, df=6 -> v=30
    let sv1 = ScaledView { base: 4i32, factor: 3i32 };
    let r1 = sv1 match {
        (b, v) => b * 100i32 + v,
        _ => -1i32,
    };
    if r1 != 530i32 { return 6i32; }

    -- Dependent view with wildcard slot 0 `(_, v)`: e0 is STILL retained for slot 1!
    let sv2 = ScaledView { base: 9i32, factor: 4i32 };
    let r2 = sv2 match {
        (_, v) => v,
        _ => -1i32,
    };
    if r2 != 80i32 { return 7i32; }

    0i32
}
"#;
    let dir = stage_case("custom_check", false, src);
    let report = check_path_fcu(&dir, &sysroot_dir(), shared_cache_dir(), 2)
        .expect("check custom TuplePatternView");
    assert_eq!(
        report.error_count,
        0,
        "custom TuplePatternView check failed:\n{}",
        report.diagnostics.join("\n")
    );
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("custom_run", false, src, opt);
        assert_eq!(code, 0, "custom TuplePatternView failed at {opt:?}: {code}");
    }
}

#[test]
fn tuple_pattern_view_regex_matcher_proposal_trace_e2e() {
    std::thread::Builder::new()
        .name("tpv_regex_e2e".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(run_tuple_pattern_view_regex_matcher_proposal_trace_e2e)
        .expect("spawn 16 MiB test thread")
        .join()
        .expect("tpv_regex_e2e panicked");
}

fn run_tuple_pattern_view_regex_matcher_proposal_trace_e2e() {
    let src = r#"
use ct_automaton;
use ct_codegen;
use ct_parser;
use staged;
use staged.RegexMatcher;
use std.prelude.*;

const DATE_RE: str = "(\\d{4})-(\\d{2})-(\\d{2})";

fn classify_uri(uri: str) -> i32 {
    let matcher = RegexMatcher.new(uri);
    matcher match {
        (
            "(ssh)://([^@/?#]+)@([^:/?#]+):([0-9]+)(/[^?#]*)(?:[?]([^#]*))?",
            protocol, user, host, port, path, params,
        ) => {
            if protocol != "ssh" or user != "manbo" or host != "localhost" or port != "22" or path != "/home/manbo" {
                return -1i32;
            }
            params match {
                q? => if q == "" { 12i32 } else if q == "mode=fast" { 11i32 } else { -2i32 },
                null => 10i32,
            }
        },
        (
            "(https?)://([^:/?#]+)(?::([0-9]+))?(/[^?#]*)(?:[?]([^#]*))?",
            protocol, host, port, path, params,
        ) => {
            let has_port = port match { p? => p == "8080", null => false };
            let has_q = params match { q? => q == "v=2", null => false };
            if protocol == "https" and host == "flurry.dev" and not has_port and path == "/docs/cmtt" and not has_q {
                20i32
            } else if protocol == "http" and host == "example.com" and has_port and path == "/api" and has_q {
                21i32
            } else {
                -3i32
            }
        },
        ("(\\d{4})-(\\d{2})-(\\d{2})", year, month, day) => {
            if year == "2026" and month == "09" and day == "19" { 30i32 } else { -4i32 }
        },
        ("a([bc]*)d", mid) => {
            if mid == "" { 40i32 } else if mid == "bcbc" { 41i32 } else { -5i32 }
        },
        ("(a|ab)(c|bc)", g1, g2) => {
            if g1 == "a" and g2 == "bc" { 50i32 } else { -6i32 }
        },
        _ => 0i32,
    }
}

fn nested_capture_filter(text: str) -> i32 {
    let m = RegexMatcher.new(text);
    m match {
        ("(a)(b)?", "a", "b"?) => 1i32,
        ("(a)(b)?", "a", null) => 2i32,
        _ => 0i32,
    }
}

pub fn main() -> i32 {
    if classify_uri("ssh://manbo@localhost:22/home/manbo") != 10i32 { return 1i32; }
    if classify_uri("ssh://manbo@localhost:22/home/manbo?mode=fast") != 11i32 { return 2i32; }
    if classify_uri("ssh://manbo@localhost:22/home/manbo?") != 12i32 { return 3i32; }
    if classify_uri("https://flurry.dev/docs/cmtt") != 20i32 { return 4i32; }
    if classify_uri("http://example.com:8080/api?v=2") != 21i32 { return 5i32; }
    if classify_uri("2026-09-19") != 30i32 { return 6i32; }
    if classify_uri("ad") != 40i32 { return 7i32; }
    if classify_uri("abcbcd") != 41i32 { return 8i32; }
    if classify_uri("abc") != 50i32 { return 9i32; }
    if classify_uri("ftp://unknown") != 0i32 { return 10i32; }

    if nested_capture_filter("ab") != 1i32 { return 11i32; }
    if nested_capture_filter("a") != 2i32 { return 12i32; }
    if nested_capture_filter("ac") != 0i32 { return 13i32; }

    0i32
}
"#;
    let dir = stage_case("regex_tpv_check", true, src);
    let report = check_path_fcu(&dir, &sysroot_dir(), shared_cache_dir(), 2)
        .expect("check RegexMatcher TuplePatternView");
    assert_eq!(
        report.error_count,
        0,
        "RegexMatcher TuplePatternView check failed:\n{}",
        report.diagnostics.join("\n")
    );
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("regex_tpv_run", true, src, opt);
        assert_eq!(
            code, 0,
            "RegexMatcher TuplePatternView failed at {opt:?}: {code}"
        );
    }
}

#[test]
fn tuple_pattern_view_compile_time_rejections() {
    let regex_bad_cases = [
        (
            "dynamic_slot0_binding",
            r#"
use ct_automaton;
use ct_codegen;
use ct_parser;
use staged;
use staged.RegexMatcher;
pub fn main() -> i32 {
    let m = RegexMatcher.new("ab");
    m match {
        (pat, a, b) => { let _ = pat; let _ = a; let _ = b; 1i32 },
        _ => 0i32,
    }
}
"#,
        ),
        (
            "or_slot0_regex",
            r#"
use ct_automaton;
use ct_codegen;
use ct_parser;
use staged;
use staged.RegexMatcher;
pub fn main() -> i32 {
    let m = RegexMatcher.new("a");
    m match {
        ("(a)" or "(b)", x) => { let _ = x; 1i32 },
        _ => 0i32,
    }
}
"#,
        ),
        (
            "arity_mismatch",
            r#"
use ct_automaton;
use ct_codegen;
use ct_parser;
use staged;
use staged.RegexMatcher;
pub fn main() -> i32 {
    let m = RegexMatcher.new("ab");
    m match {
        ("(a)(b)", only_one) => { let _ = only_one; 1i32 },
        _ => 0i32,
    }
}
"#,
        ),
        (
            "invalid_regex_syntax",
            r#"
use ct_automaton;
use ct_codegen;
use ct_parser;
use staged;
use staged.RegexMatcher;
pub fn main() -> i32 {
    let m = RegexMatcher.new("abc");
    m match {
        ("(unclosed", x) => { let _ = x; 1i32 },
        _ => 0i32,
    }
}
"#,
        ),
        (
            "missing_wildcard_arm",
            r#"
use ct_automaton;
use ct_codegen;
use ct_parser;
use staged;
use staged.RegexMatcher;
pub fn main() -> i32 {
    let m = RegexMatcher.new("a");
    m match {
        ("(a)", x) => { let _ = x; 1i32 },
    }
}
"#,
        ),
    ];

    for (tag, src) in regex_bad_cases {
        let dir = stage_case(tag, true, src);
        let r = check_path_fcu(&dir, &sysroot_dir(), shared_cache_dir(), 2)
            .expect("check invalid RegexMatcher TuplePatternView");
        assert!(
            r.error_count > 0,
            "invalid RegexMatcher TuplePatternView case `{tag}` MUST fail at compile time, got 0 errors"
        );
    }

    // Protocol soundness negative checks: forged CodeBinding, non-optional try_bind, non-bool test.
    let proto_bad_cases = [
        (
            "forged_code_binding",
            r#"
use meta.{
    CodeBinding,
    ExprCode,
    MatchPreparation,
    PatternInput,
    TuplePatternPrefix,
    TuplePatternSlot,
    TuplePatternStart,
    TuplePatternView,
}
struct Bad { v: i32 }
impl TuplePatternView for Bad {
    assoc Plan: Type = i32;
    comptime fn tuple_pattern_view_begin(subject: CodeBinding<Bad>, arity: usize) -> TuplePatternStart<i32> {
        let _ = subject; let _ = arity;
        TuplePatternStart<i32>.new(0i32)
    }
    comptime fn tuple_pattern_view_next(plan: i32, prefix: TuplePatternPrefix<Bad>, item: PatternInput) -> TuplePatternSlot<i32> {
        let _ = prefix; let _ = item;
        let fake = CodeBinding<Bad>.new(.fake);
        let q: < b: Bad |- i32 > = '(b.v);
        TuplePatternSlot<i32>.new(ExprCode.from_quoted(q).bind(.b, fake), plan)
    }
    comptime fn tuple_pattern_view_finish(plan: i32, prefix: TuplePatternPrefix<Bad>) -> MatchPreparation {
        let _ = plan; let _ = prefix;
        MatchPreparation.empty()
    }
}
pub fn main() -> i32 {
    let b = Bad { v: 1i32 };
    b match { (x,) => x, _ => 0i32 }
}
"#,
        ),
        (
            "try_bind_non_optional",
            r#"
use meta.{
    CodeBinding,
    ExprCode,
    MatchPreparation,
    PatternInput,
    TuplePatternPrefix,
    TuplePatternSlot,
    TuplePatternStart,
    TuplePatternView,
}
struct Bad { v: i32 }
impl TuplePatternView for Bad {
    assoc Plan: Type = CodeBinding<Bad>;
    comptime fn tuple_pattern_view_begin(subject: CodeBinding<Bad>, arity: usize) -> TuplePatternStart<CodeBinding<Bad>> {
        let _ = arity;
        var prep = MatchPreparation.empty();
        let q: < b: Bad |- i32 > = '(b.v);
        let _ = prep.try_bind(ExprCode.from_quoted(q).bind(.b, subject));
        TuplePatternStart<CodeBinding<Bad>>.new(subject, .prepare = prep)
    }
    comptime fn tuple_pattern_view_next(plan: CodeBinding<Bad>, prefix: TuplePatternPrefix<Bad>, item: PatternInput) -> TuplePatternSlot<CodeBinding<Bad>> {
        let _ = prefix; let _ = item;
        let q: < b: Bad |- i32 > = '(b.v);
        TuplePatternSlot<CodeBinding<Bad>>.new(ExprCode.from_quoted(q).bind(.b, plan), plan)
    }
    comptime fn tuple_pattern_view_finish(plan: CodeBinding<Bad>, prefix: TuplePatternPrefix<Bad>) -> MatchPreparation {
        let _ = plan; let _ = prefix;
        MatchPreparation.empty()
    }
}
pub fn main() -> i32 {
    let b = Bad { v: 1i32 };
    b match { (x,) => x, _ => 0i32 }
}
"#,
        ),
        (
            "test_non_bool",
            r#"
use meta.{
    CodeBinding,
    ExprCode,
    MatchPreparation,
    PatternInput,
    TuplePatternPrefix,
    TuplePatternSlot,
    TuplePatternStart,
    TuplePatternView,
}
struct Bad { v: i32 }
impl TuplePatternView for Bad {
    assoc Plan: Type = CodeBinding<Bad>;
    comptime fn tuple_pattern_view_begin(subject: CodeBinding<Bad>, arity: usize) -> TuplePatternStart<CodeBinding<Bad>> {
        let _ = arity;
        var prep = MatchPreparation.empty();
        let q: < b: Bad |- i32 > = '(b.v);
        prep.check(ExprCode.from_quoted(q).bind(.b, subject));
        TuplePatternStart<CodeBinding<Bad>>.new(subject, .prepare = prep)
    }
    comptime fn tuple_pattern_view_next(plan: CodeBinding<Bad>, prefix: TuplePatternPrefix<Bad>, item: PatternInput) -> TuplePatternSlot<CodeBinding<Bad>> {
        let _ = prefix; let _ = item;
        let q: < b: Bad |- i32 > = '(b.v);
        TuplePatternSlot<CodeBinding<Bad>>.new(ExprCode.from_quoted(q).bind(.b, plan), plan)
    }
    comptime fn tuple_pattern_view_finish(plan: CodeBinding<Bad>, prefix: TuplePatternPrefix<Bad>) -> MatchPreparation {
        let _ = plan; let _ = prefix;
        MatchPreparation.empty()
    }
}
pub fn main() -> i32 {
    let b = Bad { v: 1i32 };
    b match { (x,) => x, _ => 0i32 }
}
"#,
        ),
    ];

    for (tag, src) in proto_bad_cases {
        let dir = stage_case(tag, false, src);
        let r = check_path_fcu(&dir, &sysroot_dir(), shared_cache_dir(), 2)
            .expect("check invalid TuplePatternView protocol misuse");
        assert!(
            r.error_count > 0,
            "invalid TuplePatternView protocol case `{tag}` MUST fail at compile time, got 0 errors"
        );
    }
}
