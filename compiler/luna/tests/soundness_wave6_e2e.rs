//! Wave 6 Soundness E2E Regression Suite (backend + stdlib):
//! - `0107`: Float-to-int `.as(...)` and `Simd.cast` use saturating LLVM intrinsics (`fptosi.sat` / `fptoui.sat`).
//! - `0111`: Occurrence-typed `?T` narrowing (`if x != null`) unwraps payload slot cleanly.
//! - `0113`: `ErrorResult` wildcard match arms (`error _ =>`, `_! =>`) and `let pat = tmp else { ... }` drop cleanly.
//! - `0114`: `^attrs.abi(.c)` large-struct `sret`/`byval` never emits `memory(none)` (O0 == O2).
//! - `0120`: Trait specialization never inherits blanket `memory(none)`/`willreturn` onto callers.
//! - `0109`, `0121`, `0124`: `PathBuf.{push,pop}` `kill(self.buffer())`, `AtomicPtr` `unsafe` + `Send+Sync`,
//!   and `Vec` self-append / self-extend / 16 mutator `kill(self.buffer())` / `with_ref` safety.

mod common;

use std::fs;
use std::path::PathBuf;
use std::process::Command;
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

struct TempCase {
    root: PathBuf,
}

impl TempCase {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "luna_soundness_w6_{tag}_{}_{id}",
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

fn build_and_run_output(
    tag: &str,
    src: &str,
    opt_level: OptimizationLevel,
    shared_cache: &PathBuf,
) -> std::process::Output {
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
    Command::new(&exe)
        .output()
        .unwrap_or_else(|e| panic!("[{tag}] execute failed: {e}"))
}

fn build_and_run_exit_code(
    tag: &str,
    src: &str,
    opt_level: OptimizationLevel,
    shared_cache: &PathBuf,
) -> i32 {
    let out = build_and_run_output(tag, src, opt_level, shared_cache);
    assert!(
        out.status.code().is_some(),
        "[{tag} {opt_level:?}] terminated by signal: {:?}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    out.status.code().unwrap_or(-1)
}

fn assert_nonzero_or_abort(
    tag: &str,
    src: &str,
    opt_level: OptimizationLevel,
    shared_cache: &PathBuf,
) {
    let out = build_and_run_output(tag, src, opt_level, shared_cache);
    assert!(
        !out.status.success(),
        "[{tag} {opt_level:?}] expected runtime trap/abort (non-zero/signal), got success status={:?}",
        out.status
    );
}

// ============================================================================
// Runtime Soundness Suite at -O0 and -O2 (0107, 0111, 0113, 0114, 0120, 0124)
// ============================================================================

#[test]
fn evaluated_abi_controls_external_linkage() {
    let cache = TempCase::new("attribute_abi");
    let src = r#"
use attrs.abi as convention;
^convention(.c)
unsafe fn abs(value: i32) -> i32;
fn main() -> i32 { unsafe { abs(-42) } }
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("aliased_abi", src, opt, &cache.cache_dir()),
            42
        );
    }
}

#[test]
fn wave6_runtime_soundness_o0_and_o2() {
    let cache_holder = TempCase::new("shared_rt_cache");
    let shared_cache = cache_holder.cache_dir();

    // Combined runtime program verifying 0107, 0111, 0113, 0114, 0120, and 0124 cleanly at O0 & O2.
    let combined_src = r#"
use std.collections.Vec;
use std.mem.Box;
use std.simd.Simd;
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static DROPS_0113: AtomicU64 = static_atomic_u64(0u64);
static COUNTER_0120: AtomicU64 = static_atomic_u64(0u64);
static DROPS_0124: AtomicU64 = static_atomic_u64(0u64);

-- ── Issue 0107: Saturating float-to-int & Simd.cast ──
fn f2i(x: f64) -> i32 { x.as(i32) }
fn f2u(x: f64) -> u32 { x.as(u32) }
fn simd_f2i(v: Simd<f32, 4>) -> Simd<i32, 4> { v.cast(i32) }
fn simd_f2u(v: Simd<f32, 4>) -> Simd<u32, 4> { v.cast(u32) }

fn test_0107() -> i32 {
    let z: f64 = 0.0;
    let r_nan = f2i(z / z);
    let r_neg = f2u(-1.0);
    let r_inf = f2i(1.0 / z);
    let r_ninf = f2i(-1.0 / z);
    let r_big = f2i(1.0e20);

    let zf: f32 = 0.0f32;
    let sn = simd_f2i(Simd<f32, 4>.splat(zf / zf)).get(0usize).unwrap_or(99);
    let su = simd_f2u(Simd<f32, 4>.splat(-1.0f32)).get(0usize).unwrap_or(99u32);
    let si = simd_f2i(Simd<f32, 4>.splat(1.0f32 / zf)).get(0usize).unwrap_or(0);

    if r_nan != 0 { return 1; }
    if r_neg != 0u32 { return 2; }
    if r_inf != 2147483647 { return 3; }
    if r_ninf != -2147483648 { return 4; }
    if r_big != 2147483647 { return 5; }
    if sn != 0 { return 6; }
    if su != 0u32 { return 7; }
    if si != 2147483647 { return 8; }
    0
}

-- ── Issue 0111: Occurrence-typed ?T narrowing ──
struct Pair111 { a: i32, b: i32 }
derive Clone, Copy for Pair111;

fn read_pair_ptr(p: *Pair111) -> i32 { p.a.* + p.b.* }

fn test_0111() -> i32 {
    var v: i32 = 42;
    let xp: ?*i32 = v.ref;
    let got_ptr = if xp != null { xp.* } else { 0 };
    if got_ptr != 42 { return 11; }

    let xi: ?i32 = 42;
    let got_i = if xi != null { xi + 1 } else { 0 };
    if got_i != 43 { return 12; }

    let op: ?Pair111 = Pair111 { a: 30, b: 12 };
    let got_struct = if op != null {
        op.a + op.b
    } else {
        0
    };
    if got_struct != 42 { return 13; }

    let nested: ??i32 = 42;
    let got_nested = if nested != null {
        if nested != null { nested + 1 } else { 0 }
    } else {
        0
    };
    if got_nested != 43 { return 14; }
    0
}

-- ── Issue 0114: C ABI large struct sret/byval ──
^attrs.abi(.c)
struct BigC {
    a: u64,
    b: u64,
    c: u64,
    d: u64,
}
derive Clone, Copy for BigC;

^attrs.abi(.c)
fn add_big(x: BigC, y: BigC) -> BigC {
    BigC { a: x.a + y.a, b: x.b + y.b, c: x.c + y.c, d: x.d + y.d }
}

fn test_0114() -> i32 {
    let r = add_big(
        BigC { a: 1u64, b: 2u64, c: 3u64, d: 4u64 },
        BigC { a: 10u64, b: 10u64, c: 10u64, d: 2u64 },
    );
    if (r.a + r.b + r.c + r.d).as(i32) != 42 { return 21; }
    0
}

-- ── Issue 0113: ErrorResult wildcard & let-else drops ──
struct DropErr113 { code: i32 }
impl Drop for DropErr113 {
    fn drop(*self) { let _ = DROPS_0113.fetch_add(1u64, AtomicOrdering.relaxed); }
}
struct DropOk113 { val: i32 }
impl Drop for DropOk113 {
    fn drop(*self) { let _ = DROPS_0113.fetch_add(10u64, AtomicOrdering.relaxed); }
}
enum SimpleErr113 { Fail }

fn fail_113() -> !DropErr113 i32 { error DropErr113 { code: 5 } }
fn ok_113() -> !SimpleErr113 DropOk113 { DropOk113 { val: 7 } }
fn both_ok_113() -> !DropErr113 DropOk113 { DropOk113 { val: 9 } }

fn let_else_fail_113() -> i32 {
    let v! = fail_113() else { return 10; };
    v
}

fn let_else_ok_113() -> i32 {
    let v! = both_ok_113() else { return 0; };
    v.val
}

fn test_0113() -> i32 {
    -- 1) Temporary error wildcard: +1
    let _ = fail_113() match { v! => v, error _ => 10 };
    if DROPS_0113.load(AtomicOrdering.relaxed) != 1u64 { return 31; }

    -- 2) Temporary ok wildcard: +10 (total 11)
    let _ = ok_113() match { _! => 10, error _ => 0 };
    if DROPS_0113.load(AtomicOrdering.relaxed) != 11u64 { return 32; }

    -- 3) Named error binding (must drop exactly once, not twice!): +1 (total 12)
    let _ = fail_113() match { v! => v, error e => e.code };
    if DROPS_0113.load(AtomicOrdering.relaxed) != 12u64 { return 33; }

    -- 4) `let v! = fail() else { return 10; };`: +1 (total 13)
    let r1 = let_else_fail_113();
    if r1 != 10 or DROPS_0113.load(AtomicOrdering.relaxed) != 13u64 { return 34; }

    -- 5) `let v! = both_ok() else { ... }` moving DropOk113 (must drop once at fn exit, not twice!): +10 (total 23)
    let r2 = let_else_ok_113();
    if r2 != 9 or DROPS_0113.load(AtomicOrdering.relaxed) != 23u64 { return 35; }

    -- 6) Named local in inner block with error wildcard (drops once at block exit!): +1 (total 24)
    if true {
        let res = fail_113();
        let _ = res match { v! => v, error _ => 10 };
    }
    if DROPS_0113.load(AtomicOrdering.relaxed) != 24u64 { return 36; }
    0
}

-- ── Issue 0120: Trait specialization side effects preserved at -O2 ──
trait Act120 { fn run() -> i32; }
impl Act120 for T where T { fn run() -> i32 { 1 } }
impl Act120 for u64 {
    fn run() -> i32 {
        let _ = COUNTER_0120.fetch_add(41u64, AtomicOrdering.relaxed);
        1
    }
}
fn call_act_120() -> i32 where T { T.as(Act120).run() }
fn wrapper_120() -> i32 {
    let _ = call_act_120<u64>();
    1
}

fn test_0120() -> i32 {
    let a = wrapper_120();
    let c = COUNTER_0120.load(AtomicOrdering.relaxed).as(i32);
    if a + c != 42 { return 41; }
    0
}

-- ── Issue 0124: Vec self-append & self-extend_from_slice ──
struct Tracked124 { id: i32 }
impl Drop for Tracked124 {
    fn drop(*self) { let _ = DROPS_0124.fetch_add(1u64, AtomicOrdering.relaxed); }
}

fn test_0124() -> i32 {
    -- Self-append on non-Copy Drop element: must be no-op and drop exactly once!
    if true {
        var vt = Vec<Tracked124>.new();
        vt.push(Tracked124 { id: 1 });
        vt.append(vt.ref);
        if vt.len() != 1usize { return 51; }
    }
    if DROPS_0124.load(AtomicOrdering.relaxed) != 1u64 { return 52; }

    -- Self-append on Vec<Box<i32>>: no double-free!
    if true {
        var vb = Vec<Box<i32>>.new();
        vb.push(Box<i32>.new(11));
        vb.append(vb.ref);
        if vb.len() != 1usize { return 53; }
        let got = vb.get_ref(0usize) match { b? => b.get(), null => 0 };
        if got != 11 { return 54; }
    }

    -- Self-overlapping extend_from_slice when len == cap == 4 (reallocates!)
    var vn = Vec<i32>.with_capacity(4usize);
    vn.push(10);
    vn.push(20);
    vn.push(30);
    vn.push(40);
    vn.extend_from_slice(vn.as_slice());
    if vn.len() != 8usize { return 55; }
    if vn.get(0usize).unwrap_or(0) != 10 or vn.get(4usize).unwrap_or(0) != 10 { return 56; }
    if vn.get(3usize).unwrap_or(0) != 40 or vn.get(7usize).unwrap_or(0) != 40 { return 57; }

    -- for_each_ref + with_ref safe usage
    var sum: i32 = 0;
    vn.for_each_ref(|p: *i32| { sum = sum + p.*; });
    if sum != 200 { return 58; }
    let first = vn.with_ref(0usize, |p: *i32| -> i32 { p.* }).unwrap_or(0);
    if first != 10 { return 59; }
    0
}

-- ── Issue 0110: Direct struct literal with capturing contextual closure ──
struct Holder110 where c: Type.vars.Closure {
    f: %c fn(i32) -> i32,
}

fn test_0110() -> i32 {
    let base: i32 = 10;
    let h = Holder110 { f: |x: i32| -> i32 { x + base } };
    if (h.f)(32) != 42 { return 61; }
    0
}

-- ── Issue 0112: Closure mutating outer `var` locals (including Box replacement!) ──
struct Pair112 { a: i32, b: i32 }

fn test_0112() -> i32 {
    var n: i32 = 10;
    let set = || { n = 42; };
    set();
    if n != 42 { return 62; }

    var m: i32 = 10;
    let inc = || { m += 32; };
    inc();
    if m != 42 { return 63; }

    var p = Pair112 { a: 10, b: 20 };
    let mut_fld = || { p.a = 42; };
    mut_fld();
    if p.a != 42 { return 64; }

    var b = Box<i32>.new(10);
    let replace = || { b = Box<i32>.new(42); };
    replace();
    if b.get() != 42 { return 65; }
    0
}

-- ── Issue 0115: Value-to-dyn Trait `.as(dyn Trait)` local drop + `%c dyn Trait` ──
static DROPS_0115: AtomicU64 = static_atomic_u64(0u64);
trait Speak115 { fn val(*self) -> i32; }
struct Loud115 { n: i32 }
impl Drop for Loud115 {
    fn drop(*self) { let _ = DROPS_0115.fetch_add(1u64, AtomicOrdering.relaxed); }
}
impl Speak115 for Loud115 {
    fn val(*self) -> i32 { self.n.* }
}
fn use_dyn_115(d: %c *dyn Speak115) -> i32 where c: Type.vars.Closure { d.val() }

fn test_0115() -> i32 {
    let r = if true {
        let l1 = Loud115 { n: 10 };
        let d = l1.ref.as(*dyn Speak115);
        d.val()
    } else {
        0
    };
    if r != 10 or DROPS_0115.load(AtomicOrdering.relaxed) != 1u64 { return 66; }
    let r2 = if true {
        let l2 = Loud115 { n: 32 };
        use_dyn_115(l2.ref.as(*dyn Speak115))
    } else {
        0
    };
    if r2 != 32 or DROPS_0115.load(AtomicOrdering.relaxed) != 2u64 { return 67; }
    0
}

-- ── Issue 0119: Float range patterns match actual bounds (not Wild) ──
fn classify_f64(x: f64) -> i32 {
    x match {
        ..0.0 => 1,
        0.0..10.0 => 2,
        10.0.. => 3,
        _ => 4,
    }
}

fn test_0119() -> i32 {
    let z: f64 = 0.0;
    if classify_f64(-1.5) != 1 { return 68; }
    if classify_f64(5.0) != 2 { return 69; }
    if classify_f64(25.0) != 3 { return 70; }
    if classify_f64(z / z) != 4 { return 71; }
    0
}

-- ── Issue 0120 Repro B: Generic `x.as(Pick).val()` on `*T` dispatches specialized impl ──
trait Pick120 { fn val(*self) -> i32; }
impl Pick120 for T where T { fn val(*self) -> i32 { 10 } }
impl Pick120 for i32 { fn val(*self) -> i32 { 20 } }
fn call_pick_gen(x: *T) -> i32 where T { x.as(Pick120).val() }

fn test_0120_dispatch() -> i32 {
    var n: i32 = 5;
    let direct = n.as(Pick120).val();
    let via_gen = call_pick_gen(n.ref);
    if direct != 20 or via_gen != 20 { return 72; }
    0
}

pub fn main() -> i32 {
    let r1 = test_0107();
    if r1 != 0 { return r1; }
    let r2 = test_0111();
    if r2 != 0 { return r2; }
    let r3 = test_0114();
    if r3 != 0 { return r3; }
    let r4 = test_0113();
    if r4 != 0 { return r4; }
    let r5 = test_0120();
    if r5 != 0 { return r5; }
    let r6 = test_0124();
    if r6 != 0 { return r6; }
    let r7 = test_0110();
    if r7 != 0 { return r7; }
    let r8 = test_0112();
    if r8 != 0 { return r8; }
    let r9 = test_0115();
    if r9 != 0 { return r9; }
    let r10 = test_0119();
    if r10 != 0 { return r10; }
    let r11 = test_0120_dispatch();
    if r11 != 0 { return r11; }
    42
}
"#;

    for (tag, opt) in [
        ("wave6_combined_o0", OptimizationLevel::O0),
        ("wave6_combined_o2", OptimizationLevel::O2),
    ] {
        let code = build_and_run_exit_code(tag, combined_src, opt, &shared_cache);
        assert_eq!(code, 42, "[{tag}] expected exit 42, got {code}");
    }

    // Issue 0120 Repro A2: specialized impl calling `runtime_abort()` must trap at BOTH O0 and O2!
    let spec_trap_src = r#"
trait Bad120 {
    assoc Out: Type;
    fn make(x: usize) -> Self.as(Bad120).Out;
}
impl Bad120 for T where T {
    assoc Out: Type = usize;
    fn make(x: usize) -> usize { x }
}
impl Bad120 for u64 {
    assoc Out: Type = *i32;
    fn make(x: usize) -> *i32 {
        let _ = x;
        builtin.control.runtime_abort()
    }
}
fn call_gen(x: usize) -> T.as(Bad120).Out where T {
    T.as(Bad120).make(x)
}
pub fn main() -> i32 {
    let p: *i32 = call_gen<u64>(0x1000usize);
    p.*
}
"#;
    for (tag, opt) in [
        ("0120_spec_trap_o0", OptimizationLevel::O0),
        ("0120_spec_trap_o2", OptimizationLevel::O2),
    ] {
        assert_nonzero_or_abort(tag, spec_trap_src, opt, &shared_cache);
    }
}

// ============================================================================
// Wave 6 Compile-Time Soundness Rejections (0109, 0121, 0124)
// ============================================================================

#[test]
fn wave6_compile_time_soundness_rejections() {
    let cases: &[(&str, &str)] = &[
        // 0109: PathBuf.as_path() invalidated by PathBuf.push()
        (
            "0109_pathbuf_as_path_push",
            r#"
use std.path.PathBuf;
pub fn main() -> i32 {
    var pb = PathBuf.from_str("hello");
    let p = pb.as_path();
    pb.push("world");
    p.as_str().byte(0u64).unwrap_or(0u8).as(i32)
}
"#,
        ),
        // 0109: PathBuf.as_str() invalidated by PathBuf.pop()
        (
            "0109_pathbuf_as_str_pop",
            r#"
use std.path.PathBuf;
pub fn main() -> i32 {
    var pb = PathBuf.from_str("/a/b");
    let s = pb.as_str();
    let _ = pb.pop();
    s.byte(0u64).unwrap_or(0u8).as(i32)
}
"#,
        ),
        // 0121: AtomicPtr.new requires unsafe
        (
            "0121_atomic_ptr_new_safe",
            r#"
use std.sync.atomics.{AtomicPtr, AtomicOrdering};
pub fn main() -> i32 {
    var x: i32 = 42;
    let ap = AtomicPtr<i32>.new(x.ref);
    ap.load(AtomicOrdering.relaxed).*
}
"#,
        ),
        // 0121: AtomicPtr<Rc<i32>> must NOT satisfy Send or Sync
        (
            "0121_atomic_ptr_rc_send_sync",
            r#"
use std.sync.atomics.AtomicPtr;
use std.sync.{Send, Sync};
use std.mem.Rc;
fn require_send(x: T) where T :- Send { let _ = x; }
pub fn main() -> i32 {
    var r = Rc<i32>.new(42);
    let ap = unsafe { AtomicPtr<Rc<i32>>.new(r.ref) };
    require_send(ap);
    0
}
"#,
        ),
        // 0124: Vec.get_ref invalidated by Vec.pop()
        (
            "0124_vec_pop_invalidates_ref",
            r#"
use std.collections.Vec;
pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(11);
    let p? = v.get_ref(0usize) else { return 0; };
    let _ = v.pop();
    p.*
}
"#,
        ),
        // 0124: Vec.get_ref invalidated by Vec.truncate()
        (
            "0124_vec_truncate_invalidates_ref",
            r#"
use std.collections.Vec;
pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(11);
    let p? = v.get_ref(0usize) else { return 0; };
    v.truncate(0usize);
    p.*
}
"#,
        ),
        // 0124: Vec.get_ref invalidated by Vec.set()
        (
            "0124_vec_set_invalidates_ref",
            r#"
use std.collections.Vec;
pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(11);
    let p? = v.get_ref(0usize) else { return 0; };
    let _ = v.set(0usize, 22);
    p.*
}
"#,
        ),
        // 0124: Vec.get_ref invalidated by Vec.append()
        (
            "0124_vec_append_invalidates_ref",
            r#"
use std.collections.Vec;
pub fn main() -> i32 {
    var v = Vec<i32>.new();
    var other = Vec<i32>.new();
    v.push(11);
    other.push(22);
    let p? = v.get_ref(0usize) else { return 0; };
    v.append(other.ref);
    p.*
}
"#,
        ),
        // 0124: Vec.get_ref invalidated by Vec.remove()
        (
            "0124_vec_remove_invalidates_ref",
            r#"
use std.collections.Vec;
pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(11);
    let p? = v.get_ref(0usize) else { return 0; };
    let _ = v.remove(0usize);
    p.*
}
"#,
        ),
        // 0124: Vec.get_ref invalidated by Vec.shrink_to_fit()
        (
            "0124_vec_shrink_invalidates_ref",
            r#"
use std.collections.Vec;
pub fn main() -> i32 {
    var v = Vec<i32>.with_capacity(16usize);
    v.push(11);
    let p? = v.get_ref(0usize) else { return 0; };
    v.shrink_to_fit();
    p.*
}
"#,
        ),
        // 0124: Vec.with_ref returning borrowed *i32 must be rejected
        (
            "0124_vec_with_ref_escape",
            r#"
use std.collections.Vec;
pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(11);
    let p? = v.with_ref(0usize, |ptr: *i32| -> *i32 { ptr }) else { return 0; };
    p.*
}
"#,
        ),
        // 0124: Vec.as_slice invalidated by Vec.extend_from_slice()
        (
            "0124_vec_extend_from_slice_invalidates_slice",
            r#"
use std.collections.Vec;
pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(11);
    let sl = v.as_slice();
    v.extend_from_slice(sl);
    sl[0usize].*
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
        let has_sysroot_error = report
            .diagnostics
            .iter()
            .any(|d| d.contains("/library/") && !d.contains("main.fl"));
        if has_sysroot_error {
            sysroot_errors.push((tag, report.diagnostics.join("\n")));
        }
        if report.error_count == 0 || !has_entry_error {
            missed.push((tag, report.diagnostics.join("\n")));
        }
    }
    assert!(
        sysroot_errors.is_empty(),
        "unexpected sysroot errors during Wave 6 rejection tests:\n{sysroot_errors:#?}"
    );
    assert!(
        missed.is_empty(),
        "expected compile-time rejections in main.fl for all Wave 6 cases, but these passed or lacked main.fl errors:\n{missed:#?}"
    );
}
