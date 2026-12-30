//! End-to-end regression suite for:
//! - Issue 0037: LLVM `willreturn`/`noreturn` soundness (traps preserved at O2) + integer
//!   division/remainder zero-divisor and signed `MIN / -1` / `MIN % -1` trap guards.
//! - Issue 0038 + Issue 0040 Defect D: Arbitrary-depth place assignment (`a[i] = v`, `a[i][j] = v`,
//!   `a[i] += v`, `o.inner.x = v`, `o.arr[i].x = v`, `p.inner.x = v`, `t.0.1 = v`), bounds-checked
//!   OOB traps, and immutable-binding rejections.
//! - Issue 0031: `BitVec<W>` static OOB index/slice/literal rejection, dynamic OOB trap guards at
//!   O0 & O2, and comptime `BitVec<W>` literal + `BitIndex`/`BitSlice`/`BitConcat`/`not` parity.

mod common;

use common::native_cache_dir as shared_cache_dir;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{
    FcuBuildOptions, FcuCheckReport, build_path_fcu, check_path_fcu, emit_artifact_path_fcu,
};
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
            "luna_fcu_abi_traps_{tag}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp case dir");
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

fn build_and_run(tag: &str, source: &str, opt: OptimizationLevel) -> Output {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", source);
    let exe = case.root.join("prog");
    build_path_fcu(
        &entry,
        &sysroot_dir(),
        shared_cache_dir(),
        &exe,
        FcuBuildOptions {
            opt_level: opt,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    )
    .unwrap_or_else(|err| panic!("[{tag} {opt:?}] build failed:\n{err}\n--- source ---\n{source}"));
    Command::new(&exe)
        .output()
        .unwrap_or_else(|err| panic!("[{tag} {opt:?}] failed to execute binary: {err}"))
}

fn assert_runs_with_code_o0_and_o2(tag: &str, source: &str, expected_code: i32) {
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run(tag, source, opt);
        assert_eq!(
            out.status.code(),
            Some(expected_code),
            "[{tag} {opt:?}] expected exit code {expected_code}, got status {:?}\nstdout: {}\nstderr: {}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }
}

fn assert_traps_o0_and_o2(tag: &str, source: &str) {
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run(tag, source, opt);
        assert!(
            !out.status.success(),
            "[{tag} {opt:?}] expected deterministic runtime trap, but process exited cleanly with {:?}!\n--- source ---\n{source}",
            out.status
        );
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            assert!(
                out.status.signal().is_some(),
                "[{tag} {opt:?}] expected trap signal (e.g. SIGILL/SIGTRAP/SIGABRT), got normal exit {:?}",
                out.status.code()
            );
        }
    }
}

fn assert_check_rejects(tag: &str, source: &str) {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", source);
    match check_entry(&entry) {
        Err(err) => {
            let lower = err.to_ascii_lowercase();
            assert!(
                !lower.contains("parsing failed") && !lower.contains("lexing failed"),
                "[{tag}] expected semantic error, got syntax/lex error: {err}"
            );
        }
        Ok(rep) => {
            assert!(
                rep.error_count > 0,
                "[{tag}] expected compile-time rejection, but check succeeded with 0 errors!\n--- source ---\n{source}"
            );
        }
    }
}

fn emit_llvm_ir(tag: &str, source: &str, opt: OptimizationLevel) -> String {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", source);
    let bytes = emit_artifact_path_fcu(
        &entry,
        &sysroot_dir(),
        shared_cache_dir(),
        FcuBuildOptions {
            opt_level: opt,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
        SingleModuleArtifact::LlvmIr,
    )
    .unwrap_or_else(|err| panic!("[{tag} {opt:?}] emit LLVM IR failed:\n{err}"));
    String::from_utf8_lossy(&bytes).into_owned()
}

#[test]
fn value_receiver_observes_each_call_and_checks_representation_bounds() {
    let src = r#"
trait Observe {
    ^attrs.purity.value_receiver
    pure fn observe(*self) -> u32;
}
struct Cell { value: u32 }
impl Observe for Cell {
    pure fn observe(*self) -> u32 { self.value.* }
}

struct Key { low: u32, high: u32 }
unsafe derive OptionCase for Key;

pub fn main() -> i32 {
    var obj = Cell { value: 1u32 };
    let p = obj.ref;
    let before = p.observe();
    p.value.* = 17u32;
    if before != 1u32 or p.observe() != 17u32 { return 1i32; }
    let missing: ?Key = null;
    let present: ?Key = Key { low: 0u32, high: 0x80000000u32 };
    if missing != null { return 2i32; }
    if present matches null { return 3i32; }
    0i32
}
"#;
    assert_runs_with_code_o0_and_o2("value_receiver", src, 0);

    let out_of_bounds = r#"
use builtin.mem.target;
pub fn main() -> i32 {
    let value = 1u32;
    let i = Type.size_of(u32);
    let b = unsafe { target.Memory.representation_byte'intrinsic(value.ref, i).as(u8) };
    b.as(i32)
}
"#;
    assert_traps_o0_and_o2("representation_byte_bounds", out_of_bounds);
}

#[test]
fn checked_assumes_guard_the_success_path_at_every_optimization_level() {
    for opt in [
        OptimizationLevel::O0,
        OptimizationLevel::O1,
        OptimizationLevel::O2,
        OptimizationLevel::O3,
    ] {
        for (arg, succeeds) in [(7, true), (9, false)] {
            let src = format!(
                r#"
fn guarded(x: i32) -> i32 {{
    assumes x == 7i32;
    assumes x == 7i32;
    0i32
}}
pub fn main() -> i32 {{ guarded({arg}i32) }}
"#
            );
            let out = build_and_run("checked_assumes", &src, opt);
            assert_eq!(
                out.status.success(),
                succeeds,
                "{opt:?}, x={arg}: {:?}",
                out.status
            );
            #[cfg(unix)]
            if !succeeds {
                use std::os::unix::process::ExitStatusExt;
                assert!(out.status.signal().is_some(), "{opt:?}: {:?}", out.status);
            }
        }
    }
}

#[test]
fn issue_0037_traps_preserved_at_o2_and_div_rem_guards_e2e() {
    // 1. Shift overflow traps at BOTH O0 and O2, and O2 LLVM IR preserves `@llvm.trap`.
    let shift_ovf = r#"
pub fn main() -> i32 {
    1i32 << 33u32
}
"#;
    assert_traps_o0_and_o2("0037_shift_ovf", shift_ovf);
    let ir_shift_o2 = emit_llvm_ir("0037_shift_ovf_ir", shift_ovf, OptimizationLevel::O2);
    assert!(
        ir_shift_o2.contains("@llvm.trap"),
        "O2 LLVM IR for `1i32 << 33u32` must preserve `@llvm.trap`, got:\n{ir_shift_o2}"
    );
    assert!(
        !ir_shift_o2.contains("ret i32 0"),
        "O2 LLVM IR for `1i32 << 33u32` must NOT fold trap into `ret i32 0`:\n{ir_shift_o2}"
    );

    // 2. Constant division by zero is statically rejected (`E7503`), and runtime dynamic
    //    division by zero traps deterministically at BOTH O0 and O2 with `@llvm.trap` (no `ret i32 poison`).
    assert_check_rejects(
        "0037_const_div_zero_reject",
        "pub fn main() -> i32 { 10i32 / 0i32 }\n",
    );
    let div_zero = r#"
fn div_i32(a: i32, b: i32) -> i32 { a / b }
pub fn main() -> i32 {
    div_i32(10i32, 0i32)
}
"#;
    assert_traps_o0_and_o2("0037_sdiv_zero", div_zero);
    let ir_div_o2 = emit_llvm_ir("0037_sdiv_zero_ir", div_zero, OptimizationLevel::O2);
    assert!(
        ir_div_o2.contains("@llvm.trap"),
        "O2 LLVM IR for dynamic `div_i32(10, 0)` must preserve `@llvm.trap`, got:\n{ir_div_o2}"
    );
    assert!(
        !ir_div_o2.contains("ret i32 poison"),
        "O2 LLVM IR for dynamic `div_i32(10, 0)` must NOT produce `ret i32 poison`:\n{ir_div_o2}"
    );

    // 3. Signed `i32.MIN / -1` and `i32.MIN % -1` trap at O0 and O2.
    let sdiv_min_neg1 = r#"
fn div_i32(a: i32, b: i32) -> i32 { a / b }
pub fn main() -> i32 {
    let min_v: i32 = -2147483647i32 - 1i32;
    div_i32(min_v, -1i32)
}
"#;
    assert_traps_o0_and_o2("0037_sdiv_min_neg1", sdiv_min_neg1);

    let srem_min_neg1 = r#"
fn rem_i32(a: i32, b: i32) -> i32 { a % b }
pub fn main() -> i32 {
    let min_v: i32 = -2147483647i32 - 1i32;
    rem_i32(min_v, -1i32)
}
"#;
    assert_traps_o0_and_o2("0037_srem_min_neg1", srem_min_neg1);

    // 4. Unsigned div/rem by zero and wrapping div by zero trap at O0 and O2.
    assert_traps_o0_and_o2(
        "0037_udiv_zero",
        "fn udiv(a: u32, b: u32) -> u32 { a / b }\npub fn main() -> i32 { udiv(10u32, 0u32).as(i32) }\n",
    );
    assert_traps_o0_and_o2(
        "0037_urem_zero",
        "fn urem(a: u32, b: u32) -> u32 { a % b }\npub fn main() -> i32 { urem(10u32, 0u32).as(i32) }\n",
    );
    assert_traps_o0_and_o2(
        "0037_wdiv_zero",
        "fn wdiv(a: i32, b: i32) -> i32 { a /% b }\npub fn main() -> i32 { wdiv(10i32, 0i32) }\n",
    );

    // 5. Positive controls: valid div, rem, wrapping `MIN /% -1 == MIN`, valid shift.
    let positive = r#"
pub fn main() -> i32 {
    let min_v: i32 = -2147483647i32 - 1i32;
    if 10i32 / 2i32 != 5i32 { return 1i32; }
    if 10i32 % 3i32 != 1i32 { return 2i32; }
    if (10u32 / 3u32) != 3u32 { return 3i32; }
    if (10u32 % 3u32) != 1u32 { return 4i32; }
    if (min_v /% -1i32) != min_v { return 5i32; }
    if (1i32 << 3u32) != 8i32 { return 6i32; }
    0i32
}
"#;
    assert_runs_with_code_o0_and_o2("0037_positive_controls", positive, 0);
}

#[test]
fn issue_0038_and_0040_index_and_nested_place_assign_e2e() {
    // 1. Basic array index write, loop index write, compound `+=`, 2D array, nested structs,
    //    struct-in-array, pointer-to-nested-struct, and nested tuples — all verified at O0 & O2.
    let positive = r#"
struct PlainInner { x: i32 }
struct PlainOuter { inner: PlainInner }

struct Leaf { x: i32 }
struct Mid { inner: Leaf, arr: Array<Leaf, 2> }
struct Outer { mid: Mid }
struct Top { outer: Outer }

fn check_non_copy_nested_assign() -> i32 {
    var o = PlainOuter { inner: PlainInner { x: 10i32 } };
    o.inner.x = 42i32;
    o.inner.x
}

fn write_via_ptr(p: *Outer) {
    p.mid.inner.x = 66i32;
}

fn bump_and_ptr(x: *i32, cnt: *i32) -> *i32 {
    cnt.* = cnt.* + 1i32;
    x
}

fn bump_idx(cnt: *i32) -> usize {
    cnt.* = cnt.* + 1i32;
    1usize
}

pub fn main() -> i32 {
    var a = [10i32, 20i32, 30i32];
    a[0] = 99i32;
    if a[0].* != 99i32 { return 1i32; }

    var i: usize = 0usize;
    while i < 3usize {
        a[i] += 1i32;
        i += 1usize;
    }
    if a[0].* != 100i32 or a[1].* != 21i32 or a[2].* != 31i32 { return 2i32; }

    -- Issue 0045: compound += evaluates side-effecting LHS pointer/index EXACTLY ONCE!
    var x: i32 = 10i32;
    var cnt: i32 = 0i32;
    bump_and_ptr(x.ref, cnt.ref).* += 32i32;
    if x != 42i32 or cnt != 1i32 { return 8i32; }
    a[bump_idx(cnt.ref)] += 9i32;
    if a[1].* != 30i32 or cnt != 2i32 { return 9i32; }

    var mat = [[1i32, 2i32], [3i32, 4i32]];
    mat[1][0] = 77i32;
    if mat[1][0].* != 77i32 or mat[0][1].* != 2i32 { return 3i32; }

    var o = Outer {
        mid: Mid {
            inner: Leaf { x: 10i32 },
            arr: [Leaf { x: 1i32 }, Leaf { x: 2i32 }],
        },
    };
    o.mid.inner.x = 42i32;
    if o.ref.mid.inner.x.* != 42i32 { return 4i32; }

    o.mid.arr[1].x = 55i32;
    if o.mid.arr[1].x.* != 55i32 or o.mid.arr[0].x.* != 1i32 { return 5i32; }

    write_via_ptr(o.ref);
    if o.mid.inner.x != 66i32 { return 6i32; }

    var top = Top {
        outer: Outer {
            mid: Mid {
                inner: Leaf { x: 1i32 },
                arr: [Leaf { x: 2i32 }, Leaf { x: 3i32 }],
            },
        },
    };
    top.outer.mid.inner.x = 88i32;
    top.outer.mid.arr[0].x = 77i32;
    if top.ref.outer.mid.inner.x.* != 88i32 or top.outer.mid.arr[0].x.* != 77i32 { return 7i32; }

    if check_non_copy_nested_assign() != 42i32 { return 10i32; }

    0i32
}
"#;
    assert_runs_with_code_o0_and_o2("0038_0040_place_assign_ok", positive, 0);

    // 2. Dynamic OOB array index assignment MUST trap deterministically at O0 and O2.
    let oob_write = r#"
pub fn main() -> i32 {
    var a = [10i32, 20i32];
    a[1000000usize] = 99i32;
    a[0].*
}
"#;
    assert_traps_o0_and_o2("0038_oob_index_assign", oob_write);

    // Index writes retain their own policy. A field update does not rebind a let.
    assert_check_rejects(
        "0038_reject_immutable_array_assign",
        r#"
pub fn main() -> i32 {
    let a = [10i32, 20i32];
    a[0] = 99i32;
    a[0].*
}
"#,
    );
    assert_runs_with_code_o0_and_o2(
        "0040_update_let_fields",
        r#"
struct Inner { x: i32 }
struct Outer { inner: Inner }
pub fn main() -> i32 {
    let o = Outer { inner: Inner { x: 10i32 } };
    o.inner.x = 20i32;
    o.inner.x += 1i32;
    let bump = || { o.inner.x += 21i32; };
    bump();
    o.inner.x
}
"#,
        42,
    );
    assert_check_rejects(
        "0040_reject_let_rebinding",
        r#"
struct Cell { value: i32 }
pub fn main() -> i32 {
    let cell = Cell { value: 1i32 };
    cell = Cell { value: 42i32 };
    cell.value
}
"#,
    );
    assert_check_rejects(
        "0040_reject_let_rebinding_in_closure",
        r#"
struct Cell { value: i32 }
pub fn main() -> i32 {
    let cell = Cell { value: 1i32 };
    let replace = || { cell = Cell { value: 42i32 }; };
    replace();
    cell.value
}
"#,
    );
    assert_check_rejects(
        "0038_reject_index_assign_type_mismatch",
        r#"
pub fn main() -> i32 {
    var a = [10i32, 20i32];
    a[0] = true;
    a[0].*
}
"#,
    );
}

#[test]
fn issue_0031_bitvec_oob_and_comptime_index_e2e() {
    // 1. Static OOB index / slice / zero-width / literal overflow MUST be rejected at check.
    assert_check_rejects(
        "0031_reject_static_oob_index_9",
        "pub fn main() -> i32 { let b: BitVec<4> = 0b1010; if b[9] { 1i32 } else { 0i32 } }\n",
    );
    assert_check_rejects(
        "0031_reject_static_oob_index_4",
        "pub fn main() -> i32 { let b: BitVec<4> = 0b1010; if b[4] { 1i32 } else { 0i32 } }\n",
    );
    assert_check_rejects(
        "0031_reject_static_neg_index",
        "pub fn main() -> i32 { let b: BitVec<4> = 0b1010; if b[-1] == 1 { 1i32 } else { 0i32 } }\n",
    );
    assert_check_rejects(
        "0031_reject_bitvec_zero_index",
        "pub fn main() -> i32 { let b: BitVec<0> = 0; if b[0] == 1 { 1i32 } else { 0i32 } }\n",
    );
    assert_check_rejects(
        "0031_reject_static_oob_slice",
        "pub fn main() -> i32 { let b: BitVec<4> = 0b1010; let s = b[2..8]; if s == 0 { 0i32 } else { 1i32 } }\n",
    );
    assert_check_rejects(
        "0031_reject_inverted_slice",
        "pub fn main() -> i32 { let b: BitVec<4> = 0b1010; let s = b[3..1]; if s == 0 { 0i32 } else { 1i32 } }\n",
    );
    assert_check_rejects(
        "0031_reject_inclusive_oob_slice",
        "pub fn main() -> i32 { let b: BitVec<4> = 0b1010; let s = b[0..=4]; if s == 0 { 0i32 } else { 1i32 } }\n",
    );
    assert_check_rejects(
        "0031_reject_literal_overflow",
        "pub fn main() -> i32 { let b: BitVec<4> = 0b10000; if b == 0 { 0i32 } else { 1i32 } }\n",
    );

    // 2. Dynamic OOB BitIndex (including >= width, width-multiple wraparound, negative signed)
    //    and dynamic OOB BitWindow MUST trap deterministically at BOTH O0 and O2.
    assert_traps_o0_and_o2(
        "0031_dyn_oob_bit_index_9",
        r#"
fn read_bit(b: BitVec<4>, idx: u32) -> BitVec<1> { b[idx] }
pub fn main() -> i32 {
    let b: BitVec<4> = 0b1010;
    if read_bit(b, 9u32) == 1 { 1i32 } else { 0i32 }
}
"#,
    );
    assert_traps_o0_and_o2(
        "0031_dyn_oob_bit_index_16_no_trunc_wrap",
        r#"
fn read_bit(b: BitVec<4>, idx: u32) -> BitVec<1> { b[idx] }
pub fn main() -> i32 {
    let b: BitVec<4> = 0b1010;
    if read_bit(b, 16u32) == 1 { 1i32 } else { 0i32 }
}
"#,
    );
    assert_traps_o0_and_o2(
        "0031_dyn_oob_bit_index_neg",
        r#"
fn read_bit(b: BitVec<4>, idx: i32) -> BitVec<1> { b[idx] }
pub fn main() -> i32 {
    let b: BitVec<4> = 0b1010;
    if read_bit(b, -1i32) == 1 { 1i32 } else { 0i32 }
}
"#,
    );
    assert_traps_o0_and_o2(
        "0031_dyn_oob_bit_window",
        r#"
fn slice_bits(b: BitVec<4>, lo: u32, hi: u32) -> BitVec<2> { b[lo..hi] }
pub fn main() -> i32 {
    let b: BitVec<4> = 0b1010;
    if slice_bits(b, 2u32, 8u32) == 0b10 { 1i32 } else { 0i32 }
}
"#,
    );

    // 3. Comptime `BitVec<W>` literal + indexing/slicing/concat/not (B31-B) + runtime parity at O0 & O2.
    let comptime_and_runtime = r#"
const BIT1_OK: bool = do {
    let b: BitVec<4> = 0b1010;
    b[1] == 1
};
const BIT0_OK: bool = do {
    let b: BitVec<4> = 0b1010;
    b[0] == 0
};
const SLICE_OK: bool = do {
    let b: BitVec<4> = 0b1010;
    b[1..3] == 0b01
};
const EMPTY_SLICE_OK: bool = do {
    let b: BitVec<4> = 0b1010;
    b[4..4] == 0
};
const CAT_OK: bool = do {
    let hi: BitVec<2> = 0b10;
    let lo: BitVec<2> = 0b11;
    (hi ++ lo) == 0b1011
};
const NOT_OK: bool = do {
    let b: BitVec<4> = 0b1010;
    (not b) == 0b0101
};

fn read_bit(b: BitVec<4>, idx: u32) -> BitVec<1> { b[idx] }

pub fn main() -> i32 {
    if not BIT1_OK { return 1i32; }
    if not BIT0_OK { return 2i32; }
    if not SLICE_OK { return 3i32; }
    if not EMPTY_SLICE_OK { return 4i32; }
    if not CAT_OK { return 5i32; }
    if not NOT_OK { return 6i32; }

    let b: BitVec<4> = 0b1010;
    if read_bit(b, 1u32) != 1 or read_bit(b, 0u32) != 0 { return 7i32; }
    if b[1..3] != 0b01 { return 8i32; }
    if b[4..4] != 0 { return 9i32; }

    var mut_b: BitVec<4> = 0b0000;
    mut_b[1] = 1;
    mut_b[2..4] = 0b10;
    if mut_b != 0b1010 { return 10i32; }

    0i32
}
"#;
    assert_runs_with_code_o0_and_o2("0031_comptime_and_runtime_ok", comptime_and_runtime, 0);
}

#[test]
fn issue_0317_dynamic_width_must_match_context() {
    assert_traps_o0_and_o2(
        "bit_window_width",
        r#"
^attrs.compilation.inline_never
fn read(bits: BitVec<16>, lo: usize, hi: usize) -> BitVec<4> { bits[lo..hi] }
fn main() -> i32 {
    if read(0xFFFFu16'bitvec, 3usize, 5usize) == 0b1111 { 1i32 } else { 0i32 }
}
"#,
    );
    assert_traps_o0_and_o2(
        "bit_write_width",
        r#"
^attrs.compilation.inline_never
fn patch(p: *BitVec<16>, lo: usize, hi: usize) { p.*[lo..hi] = 0x12u8'bitvec; }
fn main() -> i32 {
    var bits = 0u16'bitvec;
    patch(bits.ref, 1usize, 5usize);
    0i32
}
"#,
    );
    assert_traps_o0_and_o2(
        "bit_empty_oob",
        r#"
^attrs.compilation.inline_never
fn patch(p: *BitVec<16>, i: usize) { p.*[i..i] = 0u8'bitvec[0..0]; }
fn main() -> i32 {
    var bits = 0u16'bitvec;
    patch(bits.ref, 17usize);
    0i32
}
"#,
    );
}
