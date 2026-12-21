//! Wave 5 Soundness E2E Regression Suite:
//! - `0091`: Conditional `Copy`/`Linear`/`Drop` impl lookup verifies type args + `where` bounds.
//! - `0092`: Conditional `OptionCase` impl lookup verifies `where` constraints (no niche miscompile/ICE).
//! - `0093`: `ListPatternView.list_pattern_view_get_element` bounds checks + `list_pattern_view_rest` reachability.
//! - `0094`: Match Decision DAG guard safety (`VecHandle`, `NodeHandle`, `Vec` mutating guards) & `NoReturn` PHI.
//! - `0070`, `0074`, `0090`, `0098`, `0103`, `0105`: `std` memory-view, lock-guard, `LazyLock` Send/Sync,
//!   `BinaryHeap` kill, and `unsafe` raw allocator/block forgery enforcement.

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
            "luna_soundness_w5_{tag}_{}_{id}",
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

// ============================================================================
// Issue 0094: Match Decision DAG mutating guards & NoReturn variant PHI
// ============================================================================

#[test]
fn issue_0094_match_dag_mutating_guards_and_never_variant_o0_and_o2() {
    // Repro A1: Copy handle + StableListPatternView mutating `*h.v` in guard -> 77 at O0 & O2.
    let repro_a1 = r#"
use std.prelude.*;
use builtin.{ListPatternView, StableListPatternView};

pub struct VecHandle {
    v: *Vec<i32>,
}
derive Clone, Copy for VecHandle;

impl ListPatternView for VecHandle {
    assoc Element: Type = i32;
    assoc Rest: Type = Slice<i32>;

    fn list_pattern_view_get_len(*self) -> usize { self.v.*.len() }
    unsafe fn list_pattern_view_get_element(*self, comptime index: usize) -> i32 {
        self.v.*.as(ListPatternView).list_pattern_view_get_element(index)
    }
    fn list_pattern_view_rest(*self, comptime start: usize) -> &self.v.*.buffer() Slice<i32> {
        self.v.*.as(ListPatternView).list_pattern_view_rest(start)
    }
}

unsafe impl StableListPatternView for VecHandle {}

pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(10);
    v.push(20);
    let h = VecHandle { v: v.ref };
    h match {
        [_, _] if do {
            h.v.* = Vec<i32>.new();
            false
        } => 1,
        [a, b] => a + b,
        _ => 77,
    }
}
"#;
    assert_eq!(
        build_and_run_exit_code("0094_a1_o0", repro_a1, OptimizationLevel::O0),
        77
    );
    assert_eq!(
        build_and_run_exit_code("0094_a1_o2", repro_a1, OptimizationLevel::O2),
        77
    );

    // Repro A2: Copy handle + StableVariantPatternView mutating tag in guard -> 150 at O0 & O2.
    let repro_a2 = r#"
use builtin.{VariantPatternView, StableVariantPatternView};

pub enum MyTag { a, b }
derive Clone, Copy, Eq for MyTag;

pub struct IR { t: MyTag, x: i32 }
pub struct NodeHandle { ir: *IR }
derive Clone, Copy for NodeHandle;

pure comptime fn node_view(tag: Symbol) -> Type {
    tag match { .a => i32, .b => i32, _ => NoReturn }
}

impl VariantPatternView for NodeHandle {
    assoc Tag: Type = MyTag;
    assoc View: pure comptime fn(Symbol) -> Type = node_view;
    fn variant_pattern_view_tag(*self) -> MyTag { self.ir.*.t.* }
    fn variant_pattern_view_payload(*self, comptime tag: Symbol) -> View(tag) {
        inline if tag is do { .a => self.ir.*.x.*, _ => self.ir.*.x.* + 100 }
    }
}
unsafe impl StableVariantPatternView for NodeHandle {}

pub fn main() -> i32 {
    var ir = IR { t: MyTag.a, x: 5 };
    let h = NodeHandle { ir: ir.ref };
    h match {
        .a(_) if do { h.ir.t.* = MyTag.b; h.ir.x.* = 50; false } => 1,
        .a(v) => v,
        .b(v) => v,
    }
}
"#;
    assert_eq!(
        build_and_run_exit_code("0094_a2_o0", repro_a2, OptimizationLevel::O0),
        150
    );
    assert_eq!(
        build_and_run_exit_code("0094_a2_o2", repro_a2, OptimizationLevel::O2),
        150
    );

    // Repro A3: Built-in Vec<i32> guard clears + shrinks scrutinee -> 77 at O0 & O2.
    let repro_a3 = r#"
use std.prelude.*;

pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(10);
    v.push(20);
    v match {
        [_, _] if do {
            v.clear();
            v.shrink_to_fit();
            false
        } => 1,
        [a, b] => a + b,
        _ => 77,
    }
}
"#;
    assert_eq!(
        build_and_run_exit_code("0094_a3_o0", repro_a3, OptimizationLevel::O0),
        77
    );
    assert_eq!(
        build_and_run_exit_code("0094_a3_o2", repro_a3, OptimizationLevel::O2),
        77
    );

    // Repro B: NoReturn enum variant arm must NOT crash LLVM PHI verification.
    let repro_b = r#"
pub enum OnlyA {
    a(i32),
    impossible(NoReturn),
}

pub fn main() -> i32 {
    let x = OnlyA.a(42);
    let v = x match {
        .a(n) => n,
        .impossible(n) => n,
    };
    v
}
"#;
    assert_eq!(
        build_and_run_exit_code("0094_b_o0", repro_b, OptimizationLevel::O0),
        42
    );
    assert_eq!(
        build_and_run_exit_code("0094_b_o2", repro_b, OptimizationLevel::O2),
        42
    );
}

// ============================================================================
// Issues 0091, 0092, 0093A, 0074 (runtime behavior checks at O0 & O2)
// ============================================================================

#[test]
fn issue_0091_0092_0074_runtime_soundness_o0_and_o2() {
    // Issue 0091 Repro C + Issue 0092 + Issue 0074 RawBlock.dangling ZST check
    let combined = r#"
use builtin.Linear;
use builtin.OptionCase;
use std.mem.{Layout, RawBlock};

pub trait MustConsume {}
pub struct Boxy where T { val: T }
impl Linear for Boxy<T> where T :- MustConsume {}

pub trait Marker {}
pub struct Wrap where T { val: i32, _m: builtin.mem.TypeMarker<T> }
unsafe impl OptionCase for Wrap<T> where T :- Marker {
    pure fn option_case_is_some(*self) -> bool { self.val.* != 0 }
    unsafe fn option_case_null() -> Self { Wrap<T> { val: 0, _m: builtin.mem.make_type_marker<T>() } }
}

pub fn main() -> i32 {
    -- 0091: Boxy<i32> is affine (NOT Linear) because i32 !:- MustConsume.
    let b = Boxy<i32> { val: 10 };
    let x = b.val;

    -- 0092: ?Wrap<i32> must NOT use OptionCase niche (i32 !:- Marker).
    let w: ?Wrap<i32> = Wrap<i32> { val: 32, _m: builtin.mem.make_type_marker<i32>() };
    let y = w match {
        v? => v.val,
        null => 99,
    };

    -- 0074: RawBlock.dangling must return null for non-ZST layout, Some for ZST layout.
    let non_zst = Layout.new(8u64, 8u64).unwrap();
    let bad_is_null = RawBlock.dangling(non_zst) match {
        _? => false,
        null => true,
    };
    if not bad_is_null { return 101; }

    let zst = Layout.new(0u64, 1u64).unwrap();
    let zst_ok = RawBlock.dangling(zst) match {
        _? => true,
        null => false,
    };
    if not zst_ok { return 102; }

    x + y -- 42
}
"#;
    assert_eq!(
        build_and_run_exit_code("0091_0092_0074_o0", combined, OptimizationLevel::O0),
        42
    );
    assert_eq!(
        build_and_run_exit_code("0091_0092_0074_o2", combined, OptimizationLevel::O2),
        42
    );
}

#[test]
fn issue_0093_finite_list_element_requires_unsafe_even_for_valid_indices() {
    for (tag, init) in [
        ("vec", "var v = Vec<i32>.new(); v.push(42);"),
        ("array", "let v: Array<i32, 2> = [42, 22];"),
    ] {
        let source = format!(
            r#"
use std.prelude.*;
use builtin.ListPatternView;
pub fn main() -> i32 {{
    {init}
    v.as(ListPatternView).list_pattern_view_get_element(0usize)
}}
"#
        );
        let case = TempCase::new(tag);
        let entry = case.write("main.fl", &source);
        let report = check_path_fcu(&entry, &sysroot_dir(), &case.cache_dir(), 2).unwrap();
        assert!(
            report.error_count > 0
                && report
                    .diagnostics
                    .iter()
                    .any(|d| d.contains("unsafe") && d.contains("list_pattern_view_get_element")),
            "[{tag}] {:?}",
            report.diagnostics
        );
    }
    let src = r#"
use builtin.ListPatternView;
pub fn main() -> i32 {
    let v: Array<i32, 2> = [42, 22];
    unsafe { v.as(ListPatternView).list_pattern_view_get_element(0usize) }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_exit_code("checked_index", src, opt), 42);
    }
}

// ============================================================================
// Issues 0091, 0093B, 0070, 0074, 0090, 0103, 0105: Compile-time rejection matrix
// ============================================================================

#[test]
fn wave5_compile_time_soundness_rejections() {
    let cases: &[(&str, &str)] = &[
        // 0091: std.cmp.Reverse<Vec<i32>> double-move must reject (E7401)
        (
            "0091_reverse_vec_double_move",
            r#"
use std.prelude.*;
use std.cmp.Reverse;
pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(42);
    let r = Reverse<Vec<i32>>.new(v);
    let r1 = r;
    let r2 = r;
    let _ = r1.into_inner().len() + r2.into_inner().len();
    0
}
"#,
        ),
        // 0093B: Vec [_, ...rest] survives v.push() must reject (E7302)
        (
            "0093b_vec_rest_push",
            r#"
use std.prelude.*;
pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(10);
    v.push(20);
    v match {
        [_, ...rest] => {
            v.push(30);
            rest.get(0usize).unwrap_or(0)
        },
        _ => 0,
    }
}
"#,
        ),
        // 0093B: Slice [_, ...rest] survives v.push() must reject (E7302)
        (
            "0093b_slice_rest_push",
            r#"
use std.prelude.*;
pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(10);
    v.push(20);
    v.as_slice() match {
        [_, ...rest] => {
            v.push(30);
            rest.get(0usize).unwrap_or(0)
        },
        _ => 0,
    }
}
"#,
        ),
        // 0093B: VecDeque [_, ...rest] survives d.push_back() must reject (E7302)
        (
            "0093b_vecdeque_rest_push",
            r#"
use std.collections.VecDeque;
pub fn main() -> i32 {
    var d = VecDeque<i32>.new();
    d.push_back(10);
    d.push_back(20);
    d match {
        [_, ...rest] => {
            d.push_back(30);
            rest.first().unwrap_or(0)
        },
        _ => 0,
    }
}
"#,
        ),
        // 0103 lib: Box.with_ref returning *T past dropped Box
        (
            "0103_box_with_ref_escape",
            r#"
use std.mem.Box;
fn make_dangling() -> *i32 {
    let b = Box<i32>.new(42);
    b.with_ref(|p| p)
}
pub fn main() -> i32 {
    make_dangling().*
}
"#,
        ),
        // 0103 lib: Rc.with_ref returning *T past dropped Rc
        (
            "0103_rc_with_ref_escape",
            r#"
use std.mem.Rc;
fn make_dangling() -> *i32 {
    let r = Rc<i32>.new(42);
    unsafe { r.with_ref(|p| p) }
}
pub fn main() -> i32 {
    make_dangling().*
}
"#,
        ),
        // 0103 lib: Arc.with_view returning ArcRef past dropped Arc
        (
            "0103_arc_with_view_escape",
            r#"
use std.mem.{Arc, ArcRef};
fn make_dangling() -> ArcRef<i32> {
    let a = Arc<i32>.new(42);
    a.with_view(|v| v)
}
pub fn main() -> i32 {
    make_dangling().get()
}
"#,
        ),
        // 0090: BinaryHeap.peek_ref() survives h.push()
        (
            "0090_binary_heap_peek_ref_push",
            r#"
use std.collections.BinaryHeap;
pub fn main() -> i32 {
    var h = BinaryHeap<i32>.new();
    h.push(10);
    let p? = h.peek_ref() else { return 0; };
    h.push(20);
    p.*
}
"#,
        ),
        // 0090/0098: CString.as_ptr() escapes dropped CString
        (
            "0090_cstring_as_ptr_escape",
            r#"
use std.ffi.CString;
fn make_dangling() -> *u8 {
    let cs = CString.new("hello")! { _ => builtin.control.runtime_abort() };
    unsafe { cs.as_ptr() }
}
pub fn main() -> i32 {
    make_dangling().*.as(i32)
}
"#,
        ),
        // 0070: MutexGuard.as_ptr() escapes dropped guard
        (
            "0070_mutex_guard_as_ptr_escape",
            r#"
use std.sync.Mutex;
pub fn main() -> i32 {
    let m = Mutex<i32>.new(42);
    let p: *i32 = do {
        let g = m.lock();
        g.as_ptr()
    };
    p.*
}
"#,
        ),
        // 0070: Mutex.unlock_raw requires unsafe
        (
            "0070_mutex_unlock_raw_safe",
            r#"
use std.sync.Mutex;
pub fn main() -> i32 {
    let m = Mutex<i32>.new(42);
    m.unlock_raw();
    0
}
"#,
        ),
        // 0070: LazyLock capturing !Send Rc<i32> must NOT satisfy Send
        (
            "0070_lazylock_non_send_closure",
            r#"
use std.mem.Rc;
use std.sync.{LazyLock, Send};
fn require_send(v: T) where T :- Send { let _ = v; }
fn wrap_lazy(f: %c fn() -> T) -> LazyLock<T, c> where T: Type, c: Type.vars.Closure {
    LazyLock<T, c>.new(f)
}
pub fn main() -> i32 {
    let r = Rc<i32>.new(42);
    let lz = wrap_lazy(|| -> i32 { r.get() });
    require_send(lz);
    0
}
"#,
        ),
        // 0074/0105: RawBlock.from_raw_parts requires unsafe
        (
            "0074_raw_block_from_raw_parts_safe",
            r#"
use std.mem.{Layout, RawBlock};
pub fn main() -> i32 {
    let l = Layout.new(8u64, 8u64).unwrap();
    let _b = RawBlock.from_raw_parts(0x1000usize, l);
    0
}
"#,
        ),
        // 0090/0105: ScratchAllocator.from_raw_parts requires unsafe
        (
            "0105_scratch_from_raw_parts_safe",
            r#"
use std.mem.ScratchAllocator;
pub fn main() -> i32 {
    let _s = ScratchAllocator.from_raw_parts(0x1000usize, 64usize);
    0
}
"#,
        ),
        // 0105: FixedBufferAllocator.from_raw_block requires unsafe
        (
            "0105_fba_from_raw_block_safe",
            r#"
use std.mem.{FixedBufferAllocator, Layout, RawBlock};
pub fn main() -> i32 {
    let l = Layout.new(0u64, 1u64).unwrap();
    let b = RawBlock.dangling(l).unwrap();
    let _fba = FixedBufferAllocator.from_raw_block(b);
    0
}
"#,
        ),
        // 0121 / 0103: with_cstr closure returning its borrowed *u8 parameter must be rejected
        (
            "0121_with_cstr_ptr_escape",
            r#"
use std.ffi.with_cstr;
pub fn main() -> i32 {
    let p: *u8 = with_cstr("hello", |s| s)! { _ => builtin.control.runtime_abort() };
    p.*.as(i32)
}
"#,
        ),
    ];

    // Warm the sysroot .flimg cache once so all 16 negative cases check against the warm cache.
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
        "unexpected sysroot errors during Wave 5 rejection tests:\n{sysroot_errors:#?}"
    );
    assert!(
        missed.is_empty(),
        "expected compile-time rejections in main.fl for all Wave 5 cases, but these passed or lacked main.fl errors:\n{missed:#?}"
    );
}
