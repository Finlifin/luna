//! Wave 3D (`w3-synthesis-docs`) end-to-end tests through `luna` FCU driver + real sysroot:
//! - `GAP-04-03` (`DIV-04-01`): Comptime zero-pointer value-reference `self` examples from the
//!   updated `docs/comptime/index.md` and `docs/type/user-defined-types/newtype-and-typealias.md`
//!   compile and run cleanly, while legacy `*self` / `.ref` in `comptime fn` are rejected!
//! - `CMP-03-01`: End-to-end Flurry `match` on `f64` (including signed `-0.0` vs `+0.0` and `NaN`
//!   falling through to `_`), `str` literals, and `Symbol` literals compiled and executed natively.
//! - `GAP-00-09`: End-to-end Flurry static shape-polymorphic tensor broadcast calculation and
//!   push-style `#emit_item` combinator pipeline compiled and executed natively.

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
    cache: PathBuf,
}

impl TempCase {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = repo_root().join("tmp").join(format!(
            "luna_w3_synthesis_docs_{tag}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let cache = root.join(".fcu_cache");
        fs::create_dir_all(&cache).expect("create temp case dir");
        Self { root, cache }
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

fn build_and_run_exit_code(tag: &str, source: &str) -> i32 {
    let case = TempCase::new(tag);
    let src = case.write("main.fl", source);
    let bin = case.root.join("app");
    build_path_fcu(
        &src,
        &sysroot_dir(),
        &case.cache,
        &bin,
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    )
    .unwrap_or_else(|e| panic!("[{tag}] build_path_fcu failed:\n{e}"));
    let output = Command::new(&bin)
        .output()
        .expect("execute compiled binary");
    output.status.code().unwrap_or(-1)
}

#[test]
fn docs_comptime_value_reference_examples_compile_and_reject_comptime_pointers() {
    // 1. Positive: value-reference `self` in comptime methods (no `*self`, `.ref`, `.*`)
    let ok_src = r#"
use builtin.{Integer, bool, i32};

struct Cell { value: bool }

impl Cell {
    comptime fn set(self, next: bool) {
        self.value = next;
    }
}

comptime fn compute_cell() -> bool {
    var cell = Cell { value: false };
    cell.set(true);
    cell.value
}

struct Counter { value: Integer }

impl Counter {
    comptime fn increment(self) {
        self.value = self.value + 1;
    }
}

comptime fn count_big() -> bool {
    var c = Counter { value: 1000000000000000000000000000000000000000000 };
    c.increment();
    c.value == 1000000000000000000000000000000000000000001
}

pub fn main() -> i32 {
    const ok1: bool = compute_cell();
    const ok2: bool = count_big();
    if ok1 and ok2 { 0i32 } else { 1i32 }
}
"#;
    assert_eq!(build_and_run_exit_code("comptime_val_ref_ok", ok_src), 0);

    // 2. Negative: `*self` on a `comptime fn` MUST be rejected by FCU elaboration!
    let bad_src = r#"
use builtin.bool;

struct BadCell { value: bool }

impl BadCell {
    comptime fn set(*self, next: bool) {
        self.value.* = next;
    }
}

pub fn main() -> i32 { 0i32 }
"#;
    let case = TempCase::new("comptime_ptr_reject");
    let src = case.write("main.fl", bad_src);
    let rep =
        check_path_fcu(&src, &sysroot_dir(), &case.cache, 2).expect("check_path_fcu completed");
    assert!(
        rep.error_count > 0,
        "comptime `*self` pointer receiver MUST be rejected, got 0 errors"
    );
}

#[test]
fn e2e_float_str_and_symbol_pattern_matching() {
    let src = r#"
use builtin.{Symbol, f64, i32, str};

fn classify_str(method: str) -> i32 {
    method match {
        "GET" => 1i32,
        "POST" => 2i32,
        _ => 9i32,
    }
}

fn classify_sym(tag: Symbol) -> i32 {
    tag match {
        .ok => 10i32,
        .err => 20i32,
        _ => 30i32,
    }
}

fn classify_float(x: f64) -> i32 {
    x match {
        0.0 => 100i32,
        1.5 => 200i32,
        _ => 300i32,
    }
}

pub fn main() -> i32 {
    let s1 = classify_str("GET");
    let s2 = classify_str("POST");
    let s3 = classify_str("HEAD");
    let y1 = classify_sym(.ok);
    let y2 = classify_sym(.err);
    let y3 = classify_sym(.other);
    let neg_zero: f64 = -0.0;
    let nan: f64 = 0.0 / 0.0;
    let f1 = classify_float(neg_zero);
    let f2 = classify_float(1.5);
    let f3 = classify_float(nan);

    if s1 == 1i32 and s2 == 2i32 and s3 == 9i32
        and y1 == 10i32 and y2 == 20i32 and y3 == 30i32
        and f1 == 100i32 and f2 == 200i32 and f3 == 300i32
    {
        0i32
    } else {
        1i32
    }
}
"#;
    assert_eq!(build_and_run_exit_code("float_str_sym_match", src), 0);
}

#[test]
fn e2e_static_tensor_shape_algebra_and_combinator_emit_fusion() {
    let src = r#"
use builtin.{Integer, Type, bool, i32, i64, void};
use builtin.iterator.emit_item;
use meta.List;

pure comptime fn shape_count(dims: List<Integer>) -> Integer {
    let n = dims.len();
    var prod: Integer = 1;
    var i: Integer = 0;
    while i < n {
        prod = prod * dims[i];
        i = i + 1;
    }
    prod
}

pure comptime fn broadcastable(a: List<Integer>, b: List<Integer>) -> bool {
    let la = a.len();
    let lb = b.len();
    let r = if la >= lb { la } else { lb };
    var off: Integer = 0;
    while off < r {
        let ia = la - 1 - off;
        let ib = lb - 1 - off;
        let da = if ia >= 0 { a[ia] } else { 1 };
        let db = if ib >= 0 { b[ib] } else { 1 };
        if da != db and da != 1 and db != 1 {
            return false;
        }
        off = off + 1;
    }
    true
}

inline fn emit_range(n: i64) -> #emit_item<i64> void {
    var i: i64 = 0i64;
    while i < n {
        emit_item<i64>(i)#;
        i = i + 1i64;
    }
}

pub fn main() -> i32 {
    const ok_shape: bool = broadcastable([4, 1, 8], [3, 8]) and not broadcastable([4, 8], [5]);
    const total_elems: bool = shape_count([4, 3, 8]) == 96;

    -- Single-pass fused push-style map + filter + fold over `#emit_item<i64>`
    var acc: i64 = 0i64;
    emit_range(10i64)# {
        emit_item<i64>(x) => {
            let y = x * 2i64 + 1i64;
            if y > 5i64 and y < 16i64 {
                acc = acc + y;
            }
        },
    }
    -- x=3 -> 7, x=4 -> 9, x=5 -> 11, x=6 -> 13, x=7 -> 15; sum = 55
    if ok_shape and total_elems and acc == 55i64 {
        0i32
    } else {
        1i32
    }
}
"#;
    assert_eq!(build_and_run_exit_code("tensor_combinator_e2e", src), 0);
}
