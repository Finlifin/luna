//! Wave 3+4 Soundness E2E Regression Suite:
//! - `0067`: `Simd.{div, rem, shl, shr, bitcast}` UB/trap guards, shift masking, and lane/size checks.
//! - `0068`: `^attrs.effects.direct_passing` Drop slot cleanup on early `return`/`break`/`continue`
//!   and multi-arm diverging handlers (no LLVM basic-block terminator ICE, exact Drop counts).
//! - `0072`: Generic structs holding `%c fn(...)` (including `std.sync.LazyLock<T, c>`) with
//!   capturing closures lower cleanly at `-O0` and `-O2`.
//! - `0073`, `0079`, `0081`, `0082`: Library memory-view / `AsCell` / `outcomes kill(self.buffer())`
//!   and `unsafe` FFI/raw-parts enforcement (`CStr`, `HashMap.entry`, `IoSliceMut`, `VecDeque`, `String`).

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
            "luna_soundness_w3_{tag}_{}_{id}",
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
) -> std::process::Output {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", src);
    let exe = case.root.join("prog");
    let cache = case.cache_dir();
    build_path_fcu(
        &entry,
        &sysroot_dir(),
        &cache,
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

fn build_and_run_exit_code(tag: &str, src: &str, opt_level: OptimizationLevel) -> i32 {
    let out = build_and_run_output(tag, src, opt_level);
    assert!(
        out.status.code().is_some(),
        "[{tag} {opt_level:?}] terminated by signal: {:?}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    out.status.code().unwrap_or(-1)
}

fn assert_traps(tag: &str, src: &str, opt_level: OptimizationLevel) {
    let out = build_and_run_output(tag, src, opt_level);
    assert!(
        !out.status.success() && out.status.code().is_none(),
        "[{tag} {opt_level:?}] expected hardware trap (signal termination), got status={:?} stdout={:?} stderr={:?}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

fn assert_check_rejects(tag: &str, src: &str) {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", src);
    let cache = case.cache_dir();
    let report = check_path_fcu(&entry, &sysroot_dir(), &cache, 2)
        .unwrap_or_else(|e| panic!("[{tag}] check_path_fcu failed unexpectedly: {e}"));
    assert!(
        report.error_count > 0,
        "[{tag}] expected compile-time rejection, but check succeeded with 0 errors!\nsource:\n{src}"
    );
}

// ============================================================================
// Issue 0067: SIMD div/rem/shl/shr/bitcast soundness
// ============================================================================

#[test]
fn issue_0067_simd_div_rem_trap_and_shift_mask_o0_and_o2() {
    // 1. Integer SIMD division by zero must trap deterministically at -O0 and -O2.
    let div_zero = r#"
use std.simd.Simd;

^attrs.compilation.inline_never
fn run_div(x: i32, y: i32) -> i32 {
    let a = Simd<i32, 4>.splat(x);
    let b = Simd<i32, 4>.splat(y);
    let q = a.div(b);
    q.get(0usize).unwrap_or(0i32)
}

pub fn main() -> i32 {
    run_div(100i32, 0i32)
}
"#;
    assert_traps("0067_div_zero_o0", div_zero, OptimizationLevel::O0);
    assert_traps("0067_div_zero_o2", div_zero, OptimizationLevel::O2);

    // 2. Integer SIMD remainder by zero must trap at -O0 and -O2.
    let rem_zero = r#"
use std.simd.Simd;

^attrs.compilation.inline_never
fn run_rem(x: i32, y: i32) -> i32 {
    let a = Simd<i32, 4>.splat(x);
    let b = Simd<i32, 4>.splat(y);
    let r = a.rem(b);
    r.get(0usize).unwrap_or(0i32)
}

pub fn main() -> i32 {
    run_rem(100i32, 0i32)
}
"#;
    assert_traps("0067_rem_zero_o0", rem_zero, OptimizationLevel::O0);
    assert_traps("0067_rem_zero_o2", rem_zero, OptimizationLevel::O2);

    // 3. Signed SIMD INT_MIN / -1 must trap at -O0 and -O2.
    let int_min_div = r#"
use std.simd.Simd;

^attrs.compilation.inline_never
fn run_min_div(x: i32, y: i32) -> i32 {
    let a = Simd<i32, 4>.splat(x);
    let b = Simd<i32, 4>.splat(y);
    a.div(b).get(0usize).unwrap_or(0i32)
}

pub fn main() -> i32 {
    run_min_div(-2147483648i32, -1i32)
}
"#;
    assert_traps("0067_min_div_o0", int_min_div, OptimizationLevel::O0);
    assert_traps("0067_min_div_o2", int_min_div, OptimizationLevel::O2);

    // 4. Overshift masking (`shl(40)` on i32 == `shl(8)` == 256), valid `div` inside `if` PHI,
    //    and valid `bitcast` (u32x4 -> f32x4 -> u32x4) must match identically at -O0 and -O2.
    let valid_ops = r#"
use std.simd.Simd;

^attrs.compilation.inline_never
fn compute(flag: bool, denom: i32, shift: i32) -> i32 {
    let a = Simd<i32, 4>.splat(20i32);
    let b = Simd<i32, 4>.splat(denom);
    -- `if` merges a branch whose `div` splits the LLVM basic block (tests ctx.current_bb PHI validity!)
    let q = if flag {
        a.div(b)
    } else {
        Simd<i32, 4>.splat(7i32)
    };
    let shifted = Simd<i32, 4>.splat(1i32).shl(Simd<i32, 4>.splat(shift));
    let bits = Simd<u32, 4>.splat(0x3F800000u32);
    let as_f32 = bits.bitcast(f32, 4);
    let back_u32 = as_f32.bitcast(u32, 4);
    let ok_bitcast: i32 = if back_u32.get(0usize).unwrap_or(0u32) == 0x3F800000u32 { 1i32 } else { 0i32 };
    -- q[0] = 10, shifted[0] = 1 << (40 & 31) = 256 (wrapped mod 256 = 0; check == 256)
    let ok_shift: i32 = if shifted.get(0usize).unwrap_or(0i32) == 256i32 { 10i32 } else { 0i32 };
    q.get(0usize).unwrap_or(0i32) + ok_shift + ok_bitcast
}

pub fn main() -> i32 {
    let r1 = compute(true, 2i32, 40i32);   -- 10 + 10 + 1 = 21
    let r2 = compute(false, 2i32, 40i32);  -- 7 + 10 + 1 = 18
    r1 + r2 -- 39
}
"#;
    assert_eq!(
        build_and_run_exit_code("0067_valid_o0", valid_ops, OptimizationLevel::O0),
        39
    );
    assert_eq!(
        build_and_run_exit_code("0067_valid_o2", valid_ops, OptimizationLevel::O2),
        39
    );
}

#[test]
fn issue_0067_simd_rejects_invalid_lanes_and_bitcast() {
    // Reject lane count 0.
    assert_check_rejects(
        "0067_zero_lanes",
        r#"
use std.simd.Simd;
pub fn main() -> i32 {
    let _v = Simd<u8, 0>.splat(1u8);
    0i32
}
"#,
    );

    // Reject non-SIMD lane `char` in bitcast.
    assert_check_rejects(
        "0067_bitcast_char",
        r#"
use std.simd.Simd;
pub fn main() -> i32 {
    let v = Simd<u32, 4>.splat(0x110000u32);
    let _c = v.bitcast(char, 4);
    0i32
}
"#,
    );

    // Reject pointer lane `*i32` in bitcast.
    assert_check_rejects(
        "0067_bitcast_ptr",
        r#"
use std.simd.Simd;
pub fn main() -> i32 {
    let v = Simd<u64, 2>.splat(0x1234u64);
    let _p = v.bitcast(*i32, 2);
    0i32
}
"#,
    );

    // Reject byte-size mismatch in bitcast (4 bytes -> 8 bytes).
    assert_check_rejects(
        "0067_bitcast_size_mismatch",
        r#"
use std.simd.Simd;
pub fn main() -> i32 {
    let v = Simd<u8, 4>.splat(1u8);
    let _w = v.bitcast(u16, 4);
    0i32
}
"#,
    );
}

// ============================================================================
// Issue 0068: DirectPassing Drop cleanup on early return/break/continue & diverging arms
// ============================================================================

#[test]
fn issue_0068_direct_passing_drop_cleanup_on_early_exit_and_diverging_arms() {
    let src = r#"
^attrs.effects.direct_passing
effect get_res() -> Tracked;

^attrs.effects.direct_passing
effect get_bias() -> i32;

struct Counter {
    drops: i32,
}

struct Tracked {
    ctr: *Counter,
}

impl Drop for Tracked {
    fn drop(*self) {
        self.ctr.*.drops.* = self.ctr.*.drops.* + 1i32;
    }
}

-- Case 1: Early return inside `do { ... }#` without consuming `get_res()` drops Tracked once.
fn case_early_return(c: *Counter) -> i32 {
    do {
        if true {
            return 10i32;
        }
        let t = get_res()#;
        let _ = t;
        0i32
    }# {
        get_res() => Tracked { ctr: c },
    }
}

-- Case 2: Consumed `get_res()` followed by early return drops Tracked ONCE (no double-drop).
fn case_consumed_then_return(c: *Counter) -> i32 {
    do {
        let t = get_res()#;
        let _ = t;
        return 20i32;
    }# {
        get_res() => Tracked { ctr: c },
    }
}

-- Case 3: `break` and `continue` inside loop drop unconsumed DirectPassing Tracked once per iter.
fn case_loop_break_continue(c: *Counter) -> i32 {
    var i: i32 = 0i32;
    while i < 3i32 {
        i = i + 1i32;
        let _ = do {
            if i == 1i32 {
                continue;
            }
            if i == 2i32 {
                break;
            }
            let t = get_res()#;
            let _ = t;
            0i32
        }# {
            get_res() => Tracked { ctr: c },
        };
    }
    i
}

-- Case 4: Multi-arm DirectPassing handler where the SECOND arm diverges (`return 42i32`).
-- Must NOT ICE in LLVM verifier (`Basic Block does not have terminator`) and MUST drop arm 1's Tracked once!
fn case_multi_arm_diverging(c: *Counter) -> i32 {
    do {
        let t = get_res()#;
        let _ = t;
        get_bias()#
    }# {
        get_res() => Tracked { ctr: c },
        get_bias() => return 42i32,
    }
}

pub fn main() -> i32 {
    var c1 = Counter { drops: 0i32 };
    let r1 = case_early_return(c1.ref);
    if r1 != 10i32 or c1.drops != 1i32 { return 100i32 + c1.drops; }

    var c2 = Counter { drops: 0i32 };
    let r2 = case_consumed_then_return(c2.ref);
    if r2 != 20i32 or c2.drops != 1i32 { return 110i32 + c2.drops; }

    var c3 = Counter { drops: 0i32 };
    let r3 = case_loop_break_continue(c3.ref);
    if r3 != 2i32 or c3.drops != 2i32 { return 120i32 + c3.drops; }

    var c4 = Counter { drops: 0i32 };
    let r4 = case_multi_arm_diverging(c4.ref);
    if r4 != 42i32 or c4.drops != 1i32 { return 130i32 + c4.drops; }

    0i32
}
"#;
    assert_eq!(
        build_and_run_exit_code("0068_dp_drops_o0", src, OptimizationLevel::O0),
        0
    );
    assert_eq!(
        build_and_run_exit_code("0068_dp_drops_o2", src, OptimizationLevel::O2),
        0
    );
}

// ============================================================================
// Issue 0072: Generic struct with `%c fn(...)` (`Holder<c>` & `std.sync.LazyLock`)
// ============================================================================

#[test]
fn issue_0072_generic_struct_contextual_closure_and_lazylock_o0_and_o2() {
    let src = r#"
use std.sync.LazyLock;

struct Holder where c: Type.vars.Closure {
    f: %c fn() -> i32,
}

fn make_holder(f: %c fn() -> i32) -> Holder<c>
where c: Type.vars.Closure
{
    Holder<c> { f: f }
}

fn wrap_lazy(f: %c fn() -> T) -> LazyLock<T, c>
where T: Type, c: Type.vars.Closure
{
    LazyLock<T, c>.new(f)
}

pub fn main() -> i32 {
    let x: i32 = 17i32;
    let y: i32 = 25i32;
    let h = make_holder(|| -> i32 { x + y });
    let cb = h.f;
    let r1 = cb();
    if r1 != 42i32 {
        return 1i32;
    }

    let lazy = wrap_lazy(|| -> i32 { x + y });
    let r2 = lazy.force_copy();
    if r2 != 42i32 {
        return 2i32;
    }
    0i32
}
"#;
    assert_eq!(
        build_and_run_exit_code("0072_ctx_closure_o0", src, OptimizationLevel::O0),
        0
    );
    assert_eq!(
        build_and_run_exit_code("0072_ctx_closure_o2", src, OptimizationLevel::O2),
        0
    );
}

// ============================================================================
// Issues 0073, 0079, 0081, 0082: Library memory-view / AsCell / kill(buffer()) checks
// ============================================================================

#[test]
fn issue_0073_0079_0081_0082_library_memory_view_rejections() {
    let cases: [(&str, &str); 10] = [
        // Issue 0073: CStr escaping dropped Vec<u8>
        (
            "0073_cstr_escape",
            r#"
use std.collections.Vec;
use std.ffi.CStr;

fn make_dangling_cstr() -> ?CStr {
    var v = Vec<u8>.new();
    v.push(65u8);
    v.push(0u8);
    CStr.from_bytes_with_nul(v.as_slice()) match {
        c! => c,
        error _ => null,
    }
}

pub fn main() -> i32 {
    let cs? = make_dangling_cstr() else { return 1i32; };
    cs.to_bytes().len().as(i32)
}
"#,
        ),
        // Issue 0079 Repro 1a: HashMap.entry survives clear() -> occ.remove()
        (
            "0079_hashmap_entry_clear",
            r#"
use std.collections.HashMap;

pub fn main() -> i32 {
    var m = HashMap<i32, i32>.new();
    let _ = m.insert(1i32, 42i32);
    let e = m.entry(1i32);
    m.clear();
    e match {
        .occupied(occ) => occ.remove(),
        .vacant(_) => 0i32,
    }
}
"#,
        ),
        // Issue 0079 Repro 1b: HashMap.entry survives clear() -> occ.get().*
        (
            "0079_hashmap_entry_clear_get",
            r#"
use std.collections.HashMap;

pub fn main() -> i32 {
    var m = HashMap<i32, i32>.new();
    let _ = m.insert(1i32, 42i32);
    let e = m.entry(1i32);
    m.clear();
    e match {
        .occupied(occ) => occ.get().*,
        .vacant(_) => 0i32,
    }
}
"#,
        ),
        // Issue 0079 Repro 2a: HashMap.entry survives rehash via insert() -> occ.get().*
        (
            "0079_hashmap_entry_rehash",
            r#"
use std.collections.HashMap;

pub fn main() -> i32 {
    var m = HashMap<i32, i32>.new();
    let _ = m.insert(1i32, 42i32);
    let e = m.entry(1i32);
    let _ = m.insert(2i32, 99i32);
    e match {
        .occupied(occ) => occ.get().*,
        .vacant(_) => 0i32,
    }
}
"#,
        ),
        // Issue 0079 Repro 2b: HashMap.entry survives rehash via insert() -> occ.remove()
        (
            "0079_hashmap_entry_rehash_remove",
            r#"
use std.collections.HashMap;

pub fn main() -> i32 {
    var m = HashMap<i32, i32>.new();
    let _ = m.insert(1i32, 42i32);
    let e = m.entry(1i32);
    let _ = m.insert(2i32, 99i32);
    e match {
        .occupied(occ) => occ.remove(),
        .vacant(_) => 0i32,
    }
}
"#,
        ),
        // Issue 0081 Repro 1: IoSliceMut.from_raw_parts requires unsafe
        (
            "0081_ioslice_mut_raw_parts_safe",
            r#"
use std.io.IoSliceMut;

pub fn main() -> i32 {
    let _iov = IoSliceMut.from_raw_parts(0x1234usize, 8usize);
    0i32
}
"#,
        ),
        // Issue 0081 Repro 2: IoSliceMut.from_slice escaping dropped Vec<u8>
        (
            "0081_ioslice_mut_escape",
            r#"
use std.io.IoSliceMut;
use std.collections.Vec;

fn make_dangling_iov() -> IoSliceMut {
    var v = Vec<u8>.new();
    v.push(65u8);
    IoSliceMut.from_slice(v.as_slice())
}

pub fn main() -> i32 {
    let iov = make_dangling_iov();
    iov.len().as(i32)
}
"#,
        ),
        // Issue 0082 Repro 1: VecDeque.as_slices survives push_back
        (
            "0082_vecdeque_as_slices_push_back",
            r#"
use std.collections.VecDeque;

pub fn main() -> i32 {
    var d = VecDeque<i32>.new();
    d.push_back(42i32);
    let sl = d.as_slices();
    d.push_back(100i32);
    sl.first() match { v? => v, null => 0i32 }
}
"#,
        ),
        // Issue 0082 Repro 2a: String.as_str survives push_char (len())
        (
            "0082_string_as_str_push_char_len",
            r#"
use std.string.String;

pub fn main() -> i32 {
    var s = String.new();
    s.push_char('A');
    let view: str = s.as_str();
    s.push_char('Z');
    view.len().as(i32)
}
"#,
        ),
        // Issue 0082 Repro 2b: String.as_str survives push_char (==)
        (
            "0082_string_as_str_push_char_eq",
            r#"
use std.string.String;

pub fn main() -> i32 {
    var s = String.new();
    s.push_char('A');
    let view: str = s.as_str();
    s.push_char('Z');
    if view == "A" { 0i32 } else { 1i32 }
}
"#,
        ),
    ];

    let mut missed = Vec::new();
    for (tag, src) in cases {
        let case = TempCase::new(tag);
        let entry = case.write("main.fl", src);
        let cache = case.cache_dir();
        let report = check_path_fcu(&entry, &sysroot_dir(), &cache, 2)
            .unwrap_or_else(|e| panic!("[{tag}] check_path_fcu failed unexpectedly: {e}"));
        if report.error_count == 0 {
            missed.push(tag);
        }
    }
    assert!(
        missed.is_empty(),
        "expected compile-time rejections for all cases, but these passed with 0 errors: {missed:?}"
    );
}
