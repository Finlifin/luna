//! Wave 13 Soundness E2E Regression Suite (`issues/0162` & `issues/0163`):
//! - `0162`: LLVM `readonly` / `writeonly` parameter certification must NEVER be emitted on
//!   captured pointers, indirect `fn` / `%c fn` / `dyn Trait` call arguments, or `EffectRequest`
//!   arguments — verified via BOTH `-O0`/`-O2` runtime parity AND LLVM IR inspection on all 7
//!   repros (`call_wo`, `stash_and_read`, `stash_and_write`, `%c fn`, `dyn Trait`, `eff_ro`,
//!   `eff_wo`), plus positive control for clean non-captured `readonly`.
//! - `0163`: In-place element-dropping mutators (`Box.{set, replace}`, `Slice.{fill, fill_with,
//!   clone_from_slice}`, `Array.{fill, fill_with}`, `OptionalOps.{take, replace}`) invalidate
//!   borrowed interior views (including sibling `Vec.get_ref` views mutated through `v.as_slice()`)
//!   with `E7302`, while keeping the container itself usable (`arr.fill(9); arr[0]`,
//!   `b.set(2); b.as_ptr().*`, `v.as_slice().fill(9); v.get(0)`).

mod common;

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, check_path_fcu, emit_artifact_path_fcu};
use luna::host::fcu_codegen::SingleModuleArtifact;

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
        let root = std::env::temp_dir().join(format!(
            "luna_soundness_w13_{tag}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp case dir");
        Self { root }
    }

    fn cache_dir(&self) -> PathBuf {
        common::shared_cache_dir().clone()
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

fn build_and_run_exit_code(
    tag: &str,
    src: &str,
    opt_level: OptimizationLevel,
    shared_cache: &PathBuf,
) -> i32 {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", src);
    let exe = case.root.join("prog");
    build_path_fcu(
        &entry,
        &sysroot_dir(),
        shared_cache,
        &exe,
        FcuBuildOptions {
            opt_level,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    )
    .unwrap_or_else(|e| panic!("[{tag} {opt_level:?}] build failed:\n{e}"));
    let out = Command::new(&exe)
        .output()
        .unwrap_or_else(|e| panic!("[{tag}] execute failed: {e}"));
    assert!(
        out.status.code().is_some(),
        "[{tag} {opt_level:?}] terminated by signal: {:?}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    out.status.code().unwrap_or(-1)
}

#[test]
fn wave13_runtime_soundness_o0_and_o2() {
    let cache_holder = TempCase::new("shared_rt_cache");
    let shared_cache = cache_holder.cache_dir();

    // 0162: All 7 live `-O2` miscompile / unsound-attribute repros + clean `readonly` positive.
    let src_0162 = r#"
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static SINK: AtomicU64 = static_atomic_u64(0u64);
static DEPTH: AtomicU64 = static_atomic_u64(0u64);
static SAVED_ADDR: AtomicU64 = static_atomic_u64(0u64);

fn do_read(p: *i32) -> i32 { p.* }

-- 1. Safe indirect `fn(*i32) -> i32` (must NOT emit `writeonly`!)
^attrs.compilation.inline_never
fn call_wo(p: *i32, f: fn(*i32) -> i32, depth: i32) -> i32 {
    if depth > 0 {
        let _ = SINK.fetch_add(1u64, AtomicOrdering.seq_cst);
        let r1 = call_wo(p, f, depth - 1);
        let _ = SINK.fetch_add(2u64, AtomicOrdering.seq_cst);
        return r1 + call_wo(p, f, depth - 1);
    }
    let r = f(p);
    p.* = 99;
    r
}

-- 2. Captured pointer mutated via helper (must NOT emit `readonly`!)
^attrs.compilation.inline_never
fn write_saved() {
    let addr = SAVED_ADDR.load(AtomicOrdering.seq_cst).as(usize);
    if addr != 0usize {
        let q = unsafe { builtin.mem.raw_ptr(i32, addr) };
        q.* = 42;
    }
}

^attrs.compilation.inline_never
fn stash_and_read(p: *i32, depth: i32) -> i32 {
    if depth > 0 {
        let _ = SINK.fetch_add(1u64, AtomicOrdering.seq_cst);
        let r1 = stash_and_read(p, depth - 1);
        return r1 + stash_and_read(p, depth - 1);
    }
    let before = p.*;
    let addr = unsafe { builtin.mem.ptr_addr(p) }.as(u64);
    SAVED_ADDR.store(addr, AtomicOrdering.seq_cst);
    write_saved();
    before
}

-- 3. Captured pointer read via helper before write (must NOT emit `writeonly`!)
^attrs.compilation.inline_never
fn read_saved() -> i32 {
    let addr = SAVED_ADDR.load(AtomicOrdering.seq_cst).as(usize);
    if addr != 0usize {
        let q = unsafe { builtin.mem.raw_ptr(i32, addr) };
        q.*
    } else {
        0
    }
}

^attrs.compilation.inline_never
fn stash_and_write(p: *i32, depth: i32) -> i32 {
    if depth > 0 {
        let _ = SINK.fetch_add(1u64, AtomicOrdering.seq_cst);
        let r1 = stash_and_write(p, depth - 1);
        return r1 + stash_and_write(p, depth - 1);
    }
    let addr = unsafe { builtin.mem.ptr_addr(p) }.as(u64);
    SAVED_ADDR.store(addr, AtomicOrdering.seq_cst);
    let r = read_saved();
    p.* = 99;
    r
}

-- 4. `%c fn` closure reading `*p` before `p.* = 99` (must NOT emit `writeonly`!)
^attrs.compilation.inline_never
fn call_wo_clo(p: *i32, f: %c fn(*i32) -> i32, depth: i32) -> i32 where c: Type.vars.Closure {
    if depth > 0 {
        let _ = SINK.fetch_add(1u64, AtomicOrdering.seq_cst);
        let r1 = call_wo_clo(p, f, depth - 1);
        return r1;
    }
    let r = f(p);
    p.* = 99;
    r
}

-- 5. `dyn Trait` reading `*p` before `p.* = 99` (must NOT emit `writeonly`!)
trait Reader {
    fn read_it(*self, p: *i32) -> i32;
}
struct PtrReader { bias: i32 }
impl Reader for PtrReader {
    fn read_it(*self, p: *i32) -> i32 { p.* + self.bias.* }
}

^attrs.compilation.inline_never
fn call_wo_dyn(p: *i32, r: *dyn Reader, depth: i32) -> i32 {
    if depth > 0 {
        let _ = SINK.fetch_add(1u64, AtomicOrdering.seq_cst);
        return call_wo_dyn(p, r, depth - 1);
    }
    let v = r.read_it(p);
    p.* = 99;
    v
}

-- 6 & 7. Effect requests mutating / inspecting `*p` (must NOT emit `readonly` / `writeonly`!)
effect eff_mutate(p: *i32) -> void;
effect eff_inspect(p: *i32) -> i32;

^attrs.compilation.inline_never
fn eff_ro(p: *i32, depth: i32) -> #eff_mutate i32 {
    if depth > 0 {
        let _ = SINK.fetch_add(1u64, AtomicOrdering.seq_cst);
        return eff_ro(p, depth - 1)#;
    }
    let before = p.*;
    eff_mutate(p)#;
    before
}

^attrs.compilation.inline_never
fn eff_wo(p: *i32, depth: i32) -> #eff_inspect i32 {
    if depth > 0 {
        let _ = SINK.fetch_add(1u64, AtomicOrdering.seq_cst);
        return eff_wo(p, depth - 1)#;
    }
    let r = eff_inspect(p)#;
    p.* = 99;
    r
}

-- Positive control: clean non-captured readonly function
^attrs.compilation.inline_never
fn clean_ro(p: *i32) -> i32 { p.* }

pub fn main() -> i32 {
    let d = DEPTH.load(AtomicOrdering.seq_cst).as(i32);

    -- 1. fn(*i32) writeonly DSE repro
    var x1: i32 = 10;
    x1 = 42;
    if call_wo(x1.ref, do_read, d) != 42 or x1 != 99 { return 1; }

    -- 2. captured readonly stale-load repro
    var x2: i32 = 10;
    let b2 = stash_and_read(x2.ref, d);
    if b2 != 10 or x2 != 42 { return 2; }

    -- 3. captured writeonly DSE repro
    var x3: i32 = 10;
    x3 = 42;
    if stash_and_write(x3.ref, d) != 42 or x3 != 99 { return 3; }

    -- 4. `%c fn` closure writeonly repro
    var x4: i32 = 10;
    x4 = 42;
    let bias: i32 = 0;
    if call_wo_clo(x4.ref, |q: *i32| -> i32 { q.* + bias }, d) != 42 or x4 != 99 { return 4; }

    -- 5. `dyn Trait` writeonly repro
    var x5: i32 = 10;
    x5 = 42;
    var pr = PtrReader { bias: 0 };
    if call_wo_dyn(x5.ref, pr.ref.dyn(Reader), d) != 42 or x5 != 99 { return 5; }

    -- 6. effect mutate readonly repro
    var x6: i32 = 10;
    let b6 = do {
        eff_ro(x6.ref, d)#
    }# {
        eff_mutate(q) => { q.* = 42; },
    };
    if b6 != 10 or x6 != 42 { return 6; }

    -- 7. effect inspect writeonly repro
    var x7: i32 = 10;
    x7 = 42;
    let r7 = do {
        eff_wo(x7.ref, d)#
    }# {
        eff_inspect(q) => q.*,
    };
    if r7 != 42 or x7 != 99 { return 7; }

    -- Positive control
    var x8: i32 = 42;
    if clean_ro(x8.ref) != 42 { return 8; }

    42
}
"#;

    // 0162 LLVM IR verification: confirm none of the 7 functions receive unsound `readonly` / `writeonly`.
    {
        let case = TempCase::new("w13_0162_ir");
        let entry = case.write("main.fl", src_0162);
        let ir_bytes = emit_artifact_path_fcu(
            &entry,
            &sysroot_dir(),
            &shared_cache,
            FcuBuildOptions {
                opt_level: OptimizationLevel::O0,
                lto_mode: LtoMode::None,
                jobs: 2,
                verify_modules: true,
                ..FcuBuildOptions::default()
            },
            SingleModuleArtifact::LlvmIr,
        )
        .expect("emit LLVM IR for 0162");
        let ir = String::from_utf8_lossy(&ir_bytes);
        for (fname, bad_attr) in [
            ("N7_call_woG", "writeonly"),
            ("N14_stash_and_readG", "readonly"),
            ("N15_stash_and_writeG", "writeonly"),
            ("N11_call_wo_cloG", "writeonly"),
            ("N11_call_wo_dynG", "writeonly"),
            ("N6_eff_roG", "readonly"),
            ("N6_eff_woG", "writeonly"),
        ] {
            let def_line = ir
                .lines()
                .find(|l| l.starts_with("define ") && l.contains(fname))
                .unwrap_or_else(|| panic!("expected LLVM define for `{fname}` in IR"));
            assert!(
                !def_line.contains(bad_attr),
                "0162 regression: `{fname}` still emitted unsound `{bad_attr}`:\n{def_line}"
            );
        }
    }

    // 0163 positive controls: container remains usable after interior-killing mutators.
    let src_0163_pos = r#"
use std.collections.Vec;
use std.mem.Box;

pub fn main() -> i32 {
    var b = Box<i32>.new(1);
    b.set(10);
    if b.as_ptr().* != 10 { return 1; }
    let old = b.replace(20);
    if old != 10 or b.as_ptr().* != 20 { return 2; }

    var arr: Array<i32, 2> = [1, 2];
    arr.fill(9);
    if arr[0].* != 9 or arr[1].* != 9 { return 3; }
    arr.fill_with(|| 5);
    if arr[0].* != 5 or arr[1].* != 5 { return 4; }

    var v = Vec<i32>.new();
    v.push(1);
    v.push(2);
    var s = v.as_slice();
    s.fill(7);
    let g0? = v.get(0usize) else { return 5; };
    if g0 != 7 { return 6; }

    var opt: ?i32 = 3;
    let prev? = opt.replace(12) else { return 7; };
    if prev != 3 { return 8; }
    let taken? = opt.take() else { return 9; };
    if taken != 12 { return 10; }

    42
}
"#;

    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("w13_0162", src_0162, opt, &shared_cache),
            42,
            "w13_0162 failed at {opt:?}"
        );
        assert_eq!(
            build_and_run_exit_code("w13_0163_pos", src_0163_pos, opt, &shared_cache),
            42,
            "w13_0163_pos failed at {opt:?}"
        );
    }
}

#[test]
fn wave13_0163_compile_time_rejections() {
    let cases: &[(&str, &str)] = &[
        // 0163 1: `Box<Box<i32>>.set` invalidates derived `inner_p` -> E7302
        (
            "0163_1_box_set_nested_uaf",
            r#"
use std.mem.Box;

pub fn main() -> i32 {
    var b = Box<Box<i32>>.new(Box<i32>.new(42));
    let outer_p: *Box<i32> = b.as_ptr();
    let inner_p: *i32 = outer_p.as_ptr();
    b.set(Box<i32>.new(99));
    inner_p.*
}
"#,
        ),
        // 0163 2: `Box<Box<i32>>.replace` invalidates derived `inner_p` -> E7302
        (
            "0163_2_box_replace_nested_uaf",
            r#"
use std.mem.Box;

pub fn main() -> i32 {
    var b = Box<Box<i32>>.new(Box<i32>.new(42));
    let outer_p: *Box<i32> = b.as_ptr();
    let inner_p: *i32 = outer_p.as_ptr();
    let _old = b.replace(Box<i32>.new(99));
    inner_p.*
}
"#,
        ),
        // 0163 3: `Box<String>.set` invalidates derived `str` view -> E7302
        (
            "0163_3_box_string_set_uaf",
            r#"
use std.mem.Box;
use std.prelude.String;

pub fn main() -> i32 {
    var b = Box<String>.new(String.from_str("AAAA"));
    let view: str = b.as_ptr().as_str();
    b.set(String.from_str("BBBB"));
    view.len().as(i32)
}
"#,
        ),
        // 0163 4: `Slice.fill_with` invalidates `elem_p` / `inner_p` -> E7302
        (
            "0163_4_slice_fill_with_uaf",
            r#"
use std.collections.Vec;
use std.mem.Box;

pub fn main() -> i32 {
    var v = Vec<Box<i32>>.new();
    v.push(Box<i32>.new(42));
    var s = v.as_slice();
    let elem_p? = s.get_ref(0usize) else { return 1; };
    let inner_p: *i32 = elem_p.as_ptr();
    s.fill_with(|| Box<i32>.new(99));
    inner_p.*
}
"#,
        ),
        // 0163 5: `Slice.fill` invalidates `inner_p` -> E7302
        (
            "0163_5_slice_fill_uaf",
            r#"
use std.collections.Vec;
use std.mem.Box;

struct Wrap { b: Box<i32> }
impl Clone for Wrap {
    fn clone(*self) -> Self { Wrap { b: Box<i32>.new(self.b.as_ptr().*) } }
}

pub fn main() -> i32 {
    var v = Vec<Wrap>.new();
    v.push(Wrap { b: Box<i32>.new(42) });
    var s = v.as_slice();
    let elem_p? = s.get_ref(0usize) else { return 1; };
    let inner_p: *i32 = elem_p.b.as_ptr();
    s.fill(Wrap { b: Box<i32>.new(99) });
    inner_p.*
}
"#,
        ),
        // 0163 6: `Slice.clone_from_slice` invalidates `inner_p` -> E7302
        (
            "0163_6_slice_clone_from_slice_uaf",
            r#"
use std.collections.Vec;
use std.mem.Box;

struct Wrap { b: Box<i32> }
impl Clone for Wrap {
    fn clone(*self) -> Self { Wrap { b: Box<i32>.new(self.b.as_ptr().*) } }
}

pub fn main() -> i32 {
    var v_dst = Vec<Wrap>.new();
    v_dst.push(Wrap { b: Box<i32>.new(42) });
    var v_src = Vec<Wrap>.new();
    v_src.push(Wrap { b: Box<i32>.new(99) });
    var s_dst = v_dst.as_slice();
    let elem_p? = s_dst.get_ref(0usize) else { return 1; };
    let inner_p: *i32 = elem_p.b.as_ptr();
    let _ = s_dst.clone_from_slice(v_src.as_slice());
    inner_p.*
}
"#,
        ),
        // 0163 7: `Array.fill_with` invalidates view derived via `arr.as_slice()` -> E7302
        (
            "0163_7_array_fill_with_uaf",
            r#"
use std.mem.Box;

pub fn main() -> i32 {
    var arr: Array<Box<i32>, 1> = [Box<i32>.new(42)];
    let s = arr.as_slice();
    let elem_p? = s.get_ref(0usize) else { return 1; };
    let inner_p: *i32 = elem_p.as_ptr();
    arr.fill_with(|| Box<i32>.new(99));
    inner_p.*
}
"#,
        ),
        // 0163 8: `Array.fill` invalidates view derived via `arr.as_slice()` -> E7302
        (
            "0163_8_array_fill_uaf",
            r#"
use std.mem.Box;

struct Wrap { b: Box<i32> }
impl Clone for Wrap {
    fn clone(*self) -> Self { Wrap { b: Box<i32>.new(self.b.as_ptr().*) } }
}

pub fn main() -> i32 {
    var arr: Array<Wrap, 1> = [Wrap { b: Box<i32>.new(42) }];
    let s = arr.as_slice();
    let elem_p? = s.get_ref(0usize) else { return 1; };
    let inner_p: *i32 = elem_p.b.as_ptr();
    arr.fill(Wrap { b: Box<i32>.new(99) });
    inner_p.*
}
"#,
        ),
        // 0163 9: Sibling `v.get_ref(0)` invalidated by `v.as_slice().fill_with(...)` -> E7302
        (
            "0163_9_vec_sibling_ref_via_slice_fill_with_uaf",
            r#"
use std.collections.Vec;
use std.mem.Box;

pub fn main() -> i32 {
    var v = Vec<Box<i32>>.new();
    v.push(Box<i32>.new(42));
    let elem_p? = v.get_ref(0usize) else { return 1; };
    let inner_p: *i32 = elem_p.as_ptr();
    var s = v.as_slice();
    s.fill_with(|| Box<i32>.new(99));
    inner_p.*
}
"#,
        ),
        // 0163 10: `OptionalOps.take` on `?Box<i32>` invalidates borrowed inner pointer -> E7302
        (
            "0163_10_optional_take_uaf",
            r#"
use std.mem.Box;

pub fn main() -> i32 {
    var opt: ?Box<i32> = Box<i32>.new(42);
    let inner_p: *i32 = opt.ref match {
        bp? => bp.as_ptr(),
        null => return 1,
    };
    let _ = opt.take();
    inner_p.*
}
"#,
        ),
        // 0163 11: `OptionalOps.replace` on `?Box<i32>` invalidates borrowed inner pointer -> E7302
        (
            "0163_11_optional_replace_uaf",
            r#"
use std.mem.Box;

pub fn main() -> i32 {
    var opt: ?Box<i32> = Box<i32>.new(42);
    let inner_p: *i32 = opt.ref match {
        bp? => bp.as_ptr(),
        null => return 1,
    };
    let _ = opt.replace(Box<i32>.new(99));
    inner_p.*
}
"#,
        ),
    ];

    let shared_cache_holder = TempCase::new("shared_reject_cache");
    let shared_cache = shared_cache_holder.cache_dir();
    let warm_entry = shared_cache_holder.write("warm.fl", "pub fn main() -> i32 { 0 }\n");
    let warm_report = check_path_fcu(&warm_entry, &sysroot_dir(), &shared_cache, 2)
        .unwrap_or_else(|e| panic!("[warm] check_path_fcu failed unexpectedly: {e}"));
    assert_eq!(
        warm_report.error_count,
        0,
        "warm sysroot baseline had errors:\n{}",
        warm_report.diagnostics.join("\n")
    );

    let mut missed = Vec::new();
    let mut sysroot_errors = Vec::new();
    for (tag, src) in cases {
        let case = TempCase::new(tag);
        let entry = case.write("main.fl", src);
        let report = check_path_fcu(&entry, &sysroot_dir(), &shared_cache, 2)
            .unwrap_or_else(|e| panic!("[{tag}] check_path_fcu failed unexpectedly: {e}"));
        let entry_str = entry.to_string_lossy();
        let has_entry_error = report
            .diagnostics
            .iter()
            .any(|d| d.contains(entry_str.as_ref()) || d.contains("main.fl"));
        let has_e7302 = report.diagnostics.iter().any(|d| d.contains("E7302"));
        let has_sysroot_error = report
            .diagnostics
            .iter()
            .any(|d| d.contains("/library/") && !d.contains("main.fl"));
        if has_sysroot_error {
            sysroot_errors.push((*tag, report.diagnostics.join("\n")));
        }
        if report.error_count == 0 || !has_entry_error || !has_e7302 {
            missed.push((*tag, report.diagnostics.join("\n")));
        }
    }
    assert!(
        sysroot_errors.is_empty(),
        "unexpected sysroot errors during Wave 13 rejection tests:\n{sysroot_errors:#?}"
    );
    assert!(
        missed.is_empty(),
        "expected E7302 rejections in main.fl for all Wave 13 0163 cases, but these failed:\n{missed:#?}"
    );
}

// Issue 0243. A store to an owning slot first consumes the previous value.
#[test]
fn overwrite_reads_the_dropped_pointee_before_installing_its_replacement() {
    let case = TempCase::new("overwrite_drop");
    let cache = case.cache_dir();
    let src = r#"
use std.collections.Vec;

struct Trace { amount: i64, total: *i64 }

impl Drop for Trace {
    fn drop(*self) {
        self.total.*.* = self.total.*.* + self.amount.*;
    }
}

struct Wrapper { item: Trace }
enum State { ready(Trace), empty }

^attrs.compilation.inline_never
fn store_trace(dst: *Trace, next: Trace) {
    dst.* = next;
}

^attrs.compilation.inline_never
fn store_field(dst: *Wrapper, next: Trace) {
    dst.item = next;
}

^attrs.compilation.inline_never
fn store_state(dst: *State) {
    dst.* = State.empty;
}

^attrs.compilation.inline_never
fn store_vec(dst: *Vec<i64>) {
    dst.* = Vec<i64>.new();
}

^attrs.compilation.inline_never
fn store_value(dst: *T, value: T)
where T
{
    dst.* = value;
}

^attrs.compilation.inline_never
fn store_scalar(dst: *i64, value: i64) {
    dst.* = value;
}

pub fn main() -> i32 {
    var sum = 0i64;
    var first = Trace { amount: 1i64, total: sum.ref };
    store_scalar(first.amount.ref, 17i64);
    store_trace(first.ref, Trace { amount: 2i64, total: sum.ref });
    first.amount = 0i64;
    if sum != 17i64 { return 1; }
    var w = Wrapper { item: Trace { amount: 3i64, total: sum.ref } };
    store_scalar(w.item.amount.ref, 23i64);
    store_field(w.ref, Trace { amount: 4i64, total: sum.ref });
    w.item.amount = 0i64;
    if sum != 40i64 { return 2; }
    var state = State.ready(Trace { amount: 11i64, total: sum.ref });
    store_state(state.ref);
    if sum != 51i64 { return 3; }
    var v = Vec<i64>.new();
    v.push(99i64);
    store_vec(v.ref);
    if v.len() != 0usize { return 4; }
    var last = Trace { amount: 7i64, total: sum.ref };
    store_value(last.ref, Trace { amount: 0i64, total: sum.ref });
    if sum != 58i64 { return 5; }
    0
}
"#;
    let entry = case.write("main.fl", src);
    let ir = emit_artifact_path_fcu(
        &entry,
        &sysroot_dir(),
        &cache,
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
        SingleModuleArtifact::LlvmIr,
    )
    .expect("emit pointer overwrite IR");
    let ir = String::from_utf8(ir).unwrap();
    for name in [
        "store_trace",
        "store_field",
        "store_state",
        "store_vec",
        "store_value",
        "store_scalar",
    ] {
        let needle = format!("_{name}G");
        let header = ir
            .lines()
            .find(|line| line.starts_with("define ") && line.contains(&needle))
            .unwrap_or_else(|| panic!("missing {name}"));
        let dst = header.split_once('(').unwrap().1.split(',').next().unwrap();
        assert_eq!(
            dst.contains("writeonly"),
            name == "store_scalar",
            "{header}"
        );
    }
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("overwrite_drop", src, opt, &cache),
            0,
            "{opt:?}"
        );
    }
}
