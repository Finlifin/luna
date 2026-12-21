//! Wave 10 Soundness E2E Regression Suite (elab + verify + backend + stdlib):
//! - `0155`: Captured `builtin.Continuation` capturing outer stack `var` local must not escape
//!   its owning frame (`E7306`), while self-contained continuations work cleanly at `-O0`/`-O2`.
//! - `0156`: `dyn Trait` methods enforce `verified fn` static `requires` proving (`E7504`) AND
//!   safe-caller `IirOp::RuntimeCheck` guards (trapping on violation with single arg evaluation).
//! - `0157`: Recursive `Bound` substitution in `is_linear`/`needs_drop` and drop-glue synthesis
//!   preserves `Linear` (`E7409`) and runs full `Drop` glue on compound-field generic wrappers
//!   (`BinaryHeap<Item>`, `HoldOpt<MutexGuard<i32>>`, `OptWrap`, `TupWrap`, `EnumWrap`, `RecWrap`,
//!   `GenHolder<Vec<...>>`, `BoxWrap<Box<...>>`, doubly nested `Outer<Mid<Item>>`).
//! - `0158`: Trait `impl` methods cannot strengthen runtime `requires` preconditions beyond the
//!   trait declaration (`E2202`, Liskov behavioral subtyping), while matching/weakened `requires`
//!   execute cleanly.

mod common;

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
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
            "luna_soundness_w10_{tag}_{}_{id}",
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

fn build_and_run_raw(
    tag: &str,
    src: &str,
    opt_level: OptimizationLevel,
    shared_cache: &PathBuf,
) -> Output {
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
    let out = build_and_run_raw(tag, src, opt_level, shared_cache);
    assert!(
        out.status.code().is_some(),
        "[{tag} {opt_level:?}] terminated by signal: {:?}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    out.status.code().unwrap_or(-1)
}

// ============================================================================
// Wave 10 Runtime Soundness Suite at -O0 and -O2 (0155, 0156, 0157, 0158)
// ============================================================================

#[test]
fn wave10_runtime_soundness_o0_and_o2() {
    let cache_holder = TempCase::new("shared_rt_cache");
    let shared_cache = cache_holder.cache_dir();

    // 0156 safe runtime trap: safe caller passing violating dynamic arg `-5` through `dyn PosOp`
    // MUST trap via `IirOp::RuntimeCheck` (`SIGILL`, never returning `-5` / `99`), and side-effecting
    // argument must evaluate once before trapping.
    let src_0156_dyn_trap = r#"
trait PosOp {
    verified fn op(*self, x: i32) -> i32 where requires x > 0;
}

struct Impl {}
impl PosOp for Impl {
    verified fn op(*self, x: i32) -> i32 where requires x > 0 { x }
}

^attrs.compilation.inline_never
fn call_dyn(d: *dyn PosOp, x: i32) -> i32 {
    d.op(x)
}

pub fn main() -> i32 {
    var imp = Impl {};
    let d: *dyn PosOp = imp.ref.dyn(PosOp);
    let r = call_dyn(d, -5);
    if r == -5 { 99 } else { 1 }
}
"#;

    // 0156 + 0158 positive runtime: BOTH `verified fn` and safe callers (with side-effecting arg
    // evaluated once!) calling `dyn PosOp` / `dyn DivOp` with valid args, plus matching/weakened
    // trait impl `requires`.
    let src_0156_0158_pos = r#"
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static SIDE_EFFECTS: AtomicU64 = static_atomic_u64(0u64);

trait DivOp {
    verified fn div_pos(*self, d: i32) -> i32 where requires d > 0;
}

struct ExactImpl {}
impl DivOp for ExactImpl {
    verified fn div_pos(*self, d: i32) -> i32 where requires d > 0 {
        100 / d
    }
}

struct WeakImpl {}
impl DivOp for WeakImpl {
    verified fn div_pos(*self, d: i32) -> i32 {
        if d > 0 { 100 / d } else { 0 }
    }
}

^attrs.compilation.inline_never
fn make_arg(v: i32) -> i32 {
    let _ = SIDE_EFFECTS.fetch_add(1u64, AtomicOrdering.seq_cst);
    v
}

^attrs.compilation.inline_never
verified fn call_verified_dyn(d: *dyn DivOp) -> i32 {
    d.div_pos(4)
}

^attrs.compilation.inline_never
fn call_safe_dyn(d: *dyn DivOp, x: i32) -> i32 {
    d.div_pos(make_arg(x))
}

^attrs.compilation.inline_never
verified fn call_gen(op: *T, d: i32) -> i32 where T :- DivOp, requires d > 0 {
    op.as(DivOp).div_pos(d)
}

pub fn main() -> i32 {
    var e = ExactImpl {};
    var w = WeakImpl {};
    let d1: *dyn DivOp = e.ref.dyn(DivOp);
    let d2: *dyn DivOp = w.ref.dyn(DivOp);
    if call_verified_dyn(d1) != 25 { return 1; }
    if call_verified_dyn(d2) != 25 { return 2; }
    if call_safe_dyn(e.ref.dyn(DivOp), 5) != 20 { return 3; }
    if SIDE_EFFECTS.load(AtomicOrdering.seq_cst) != 1u64 { return 4; }
    if call_gen<ExactImpl>(e.ref, 10) != 10 { return 5; }
    if call_gen<WeakImpl>(w.ref, 10) != 10 { return 6; }
    42
}
"#;

    // 0157 positive runtime:
    // - `HoldOpt<MutexGuard<i32>>` unlocks `Mutex` on drop (zero deadlock)
    // - `std.collections.BinaryHeap<Item>` drops all 4 elements (2 popped + 2 unpopped on drop)
    // - `OptWrap<Item>`, `TupWrap<Item>`, `EnumWrap<Item>`, `RecWrap<Item>` drop cleanly
    // - Allocator-parametric `GenHolder<Item>` (`Vec<T, .A = A, .allocator = allocator>`) and
    //   `BoxWrap<Item>` (`Box<T, .A = A, .allocator = allocator>`) drop items AND deallocate via `TagAlloc`
    // - Doubly nested `Outer<Mid<Item>>` (`Outer { m: Mid<?T> }`) drops cleanly
    let src_0157 = r#"
use std.prelude.*;
use std.collections.{BinaryHeap, Vec};
use std.mem.{Allocator, AllocErr, Box, DefaultAllocator, Layout, RawBlock};
use std.sync.{Mutex, MutexGuard};
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static DROPS: AtomicU64 = static_atomic_u64(0u64);

struct Item {
    val: i32,
}
impl Drop for Item {
    fn drop(*self) {
        let _ = DROPS.fetch_add(1u64, AtomicOrdering.seq_cst);
    }
}
impl Eq for Item {
    fn eq(*self, other: *Self) -> bool { self.val.* == other.val.* }
}
impl Ord for Item {
    fn cmp(*self, other: *Self) -> Order {
        if self.val.* < other.val.* {
            Order.less
        } else if self.val.* > other.val.* {
            Order.greater
        } else {
            Order.equal
        }
    }
}

struct TagAlloc {
    deallocs: i32,
}
unsafe impl Allocator for TagAlloc {
    fn allocate(*self, layout: Layout) -> !AllocErr RawBlock {
        DefaultAllocator.default.allocate(layout)
    }
    fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock {
        DefaultAllocator.default.allocate_zeroed(layout)
    }
    unsafe fn deallocate(*self, block: RawBlock) {
        self.deallocs.* = self.deallocs.* + 1;
        DefaultAllocator.default.deallocate(block);
    }
    unsafe fn reallocate(*self, block: RawBlock, new_layout: Layout) -> !AllocErr RawBlock {
        DefaultAllocator.default.reallocate(block, new_layout)
    }
}

struct HoldOpt where T { inner: ?T }
struct TupWrap where T { inner: Tuple<T, i32> }
enum EnumWrap where T {
    empty,
    some(?T),
}
struct ArrWrap where T { inner: Array<T, 2usize> }
struct Mid where U { inner: U }
struct Outer where T { m: Mid<?T> }

struct GenHolder
where
    T,
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    data: Vec<T, .A = A, .allocator = allocator>,
}

struct BoxWrap
where
    T,
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    b: Box<T, .A = A, .allocator = allocator>,
}

fn lock_and_drop_guard(m: *Mutex<i32>) {
    let h = HoldOpt<MutexGuard<i32>> { inner: m.lock() };
    let _ = h;
}

fn run_binary_heap() {
    var h = BinaryHeap<Item>.new();
    h.push(Item { val: 3 });
    h.push(Item { val: 1 });
    h.push(Item { val: 4 });
    h.push(Item { val: 2 });
    let _ = h.pop();
    let _ = h.pop();
}

fn run_wrappers() {
    let a = HoldOpt<Item> { inner: Item { val: 10 } };
    let b = TupWrap<Item> { inner: (Item { val: 20 }, 1) };
    let c = EnumWrap<Item>.some(Item { val: 30 });
    let d = ArrWrap<Item> { inner: [Item { val: 40 }, Item { val: 41 }] };
    let e = Outer<Item> { m: Mid<?Item> { inner: Item { val: 50 } } };
    let r = { item: Item { val: 60 }, tag: 2 };
    let _ = a;
    let _ = b;
    let _ = c;
    let _ = d;
    let _ = e;
    let _ = r;
}

fn run_alloc_wrappers(alloc: *TagAlloc) -> bool {
    var v = Vec<Item, .A = TagAlloc, .allocator = alloc>.new();
    v.push(Item { val: 1 }) match { _! => {}, error _ => return false };
    v.push(Item { val: 2 }) match { _! => {}, error _ => return false };
    let gh = GenHolder<Item, .A = TagAlloc, .allocator = alloc> { data: v };
    let bx! = Box<Item, .A = TagAlloc, .allocator = alloc>.new(Item { val: 3 }) else {
        return false;
    };
    let bw = BoxWrap<Item, .A = TagAlloc, .allocator = alloc> { b: bx };
    let _ = gh;
    let _ = bw;
    true
}

pub fn main() -> i32 {
    var m = Mutex<i32>.new(77);
    lock_and_drop_guard(m.ref);
    let got = m.try_lock() match {
        g! => g.as_ptr().*,
        error _ => return 1,
    };
    if got != 77 { return 2; }

    run_binary_heap();
    if DROPS.load(AtomicOrdering.seq_cst) != 4u64 { return 3; }

    run_wrappers();
    if DROPS.load(AtomicOrdering.seq_cst) != 11u64 { return 4; }

    var ta = TagAlloc { deallocs: 0 };
    if not run_alloc_wrappers(ta.ref) { return 5; }
    if DROPS.load(AtomicOrdering.seq_cst) != 14u64 { return 6; }
    if ta.deallocs < 2 { return 7; }

    42
}
"#;

    // 0155 positive runtime: self-contained continuation capturing NO outer stack locals still
    // compiles and resumes cleanly at `-O0` and `-O2`.
    let src_0155_pos = r#"
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static OBSERVED: AtomicU64 = static_atomic_u64(0u64);
effect ping(catch k: builtin.Continuation) -> i32;

^attrs.compilation.inline_never
fn make_self_contained_k() -> ?builtin.Continuation {
    do {
        let r = ping()#;
        OBSERVED.store((r +% 10).as(u64), AtomicOrdering.seq_cst);
        null
    }# {
        ping(k) => k,
    }
}

pub fn main() -> i32 {
    let k? = make_self_contained_k() else { return 1; };
    var arg: i32 = 32;
    var out: i32 = 0;
    let _ = unsafe {
        k.resume_raw(builtin.mem.ptr_addr(arg.ref), builtin.mem.ptr_addr(out.ref))
    };
    if OBSERVED.load(AtomicOrdering.seq_cst) == 42u64 { 42 } else { 2 }
}
"#;

    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let trap_out = build_and_run_raw("w10_0156_trap", src_0156_dyn_trap, opt, &shared_cache);
        assert!(
            trap_out.status.code().is_none(),
            "[w10_0156_trap {opt:?}] expected SIGILL runtime trap on violated dyn `requires`, got exit {:?}",
            trap_out.status
        );

        assert_eq!(
            build_and_run_exit_code("w10_0156_0158_pos", src_0156_0158_pos, opt, &shared_cache),
            42,
            "w10_0156_0158_pos failed at {opt:?}"
        );
        assert_eq!(
            build_and_run_exit_code("w10_0157", src_0157, opt, &shared_cache),
            42,
            "w10_0157 failed at {opt:?}"
        );
        assert_eq!(
            build_and_run_exit_code("w10_0155_pos", src_0155_pos, opt, &shared_cache),
            42,
            "w10_0155_pos failed at {opt:?}"
        );
    }
}

// ============================================================================
// Wave 10 Compile-Time Soundness Rejections (0155, 0156, 0157, 0158)
// ============================================================================

#[test]
fn wave10_compile_time_rejections() {
    let cases: &[(&str, &str, &[&str])] = &[
        // 0155 A: Capturing continuation mutating outer `var` local escapes function -> E7306
        (
            "0155_a_cont_mutates_outer_var_escapes_e7306",
            r#"
effect ping(catch k: builtin.Continuation) -> i32;

fn escape_k_with_var() -> ?builtin.Continuation {
    var local_x: i32 = 10;
    do {
        let r = ping()#;
        local_x = local_x +% r;
        null
    }# {
        ping(k) => k,
    }
}

pub fn main() -> i32 {
    let _ = escape_k_with_var();
    0
}
"#,
            &["E7306"],
        ),
        // 0155 B: Capturing continuation reading outer `var` local escapes function -> E7306
        (
            "0155_b_cont_reads_outer_var_escapes_e7306",
            r#"
effect ping(catch k: builtin.Continuation) -> i32;

fn escape_k_read_var() -> ?builtin.Continuation {
    var local_x: i32 = 10;
    do {
        let r = ping()#;
        let _ = local_x +% r;
        null
    }# {
        ping(k) => k,
    }
}

pub fn main() -> i32 {
    let _ = escape_k_read_var();
    0
}
"#,
            &["E7306"],
        ),
        // 0155 C: Capturing continuation wrapped in tuple escapes function -> E7306
        (
            "0155_c_cont_in_tuple_escapes_e7306",
            r#"
effect ping(catch k: builtin.Continuation) -> i32;

fn escape_k_tuple() -> Tuple<?builtin.Continuation, i32> {
    var local_x: i32 = 10;
    let saved = do {
        let r = ping()#;
        local_x = local_x +% r;
        null
    }# {
        ping(k) => k,
    };
    (saved, 1)
}

pub fn main() -> i32 {
    let _ = escape_k_tuple();
    0
}
"#,
            &["E7306"],
        ),
        // 0156 A: `verified fn` calling `dyn DivOp.div_pos(0)` -> E7504
        (
            "0156_a_verified_dyn_div_zero_e7504",
            r#"
trait DivOp {
    verified fn div_pos(*self, d: i32) -> i32 where requires d > 0;
}
struct Impl {}
impl DivOp for Impl {
    verified fn div_pos(*self, d: i32) -> i32 where requires d > 0 { 100 / d }
}
pub verified fn main() -> i32 {
    var imp = Impl {};
    let d: *dyn DivOp = imp.ref.dyn(DivOp);
    d.div_pos(0)
}
"#,
            &["E7504"],
        ),
        // 0156 B: `verified fn` calling `dyn PosOp.op(-5)` -> E7504
        (
            "0156_b_verified_dyn_pos_violation_e7504",
            r#"
trait PosOp {
    verified fn op(*self, x: i32) -> i32 where requires x > 0;
}
struct Impl {}
impl PosOp for Impl {
    verified fn op(*self, x: i32) -> i32 where requires x > 0 { x }
}
pub verified fn main() -> i32 {
    var imp = Impl {};
    let d: *dyn PosOp = imp.ref.dyn(PosOp);
    d.op(-5)
}
"#,
            &["E7504"],
        ),
        // 0156 C: `verified fn` calling `dyn PosOp.op(x)` with unproven dynamic `x` -> E7504
        (
            "0156_c_verified_dyn_unproven_arg_e7504",
            r#"
trait PosOp {
    verified fn op(*self, x: i32) -> i32 where requires x > 0;
}
struct Impl {}
impl PosOp for Impl {
    verified fn op(*self, x: i32) -> i32 where requires x > 0 { x }
}
verified fn bad_caller(d: *dyn PosOp, x: i32) -> i32 {
    d.op(x)
}
pub fn main() -> i32 {
    var imp = Impl {};
    bad_caller(imp.ref.dyn(PosOp), 1)
}
"#,
            &["E7504"],
        ),
        // 0157 A: `OptWrap<Lin>` silently dropped -> E7409
        (
            "0157_a_opt_wrap_linear_e7409",
            r#"
struct Lin { x: i32 }
impl Linear for Lin {}
struct OptWrap where T { x: ?T }

pub fn main() -> i32 {
    let a = OptWrap<Lin> { x: Lin { x: 1 } };
    let _ = a;
    0
}
"#,
            &["E7409"],
        ),
        // 0157 B: `TupWrap<Lin>` silently dropped -> E7409
        (
            "0157_b_tup_wrap_linear_e7409",
            r#"
struct Lin { x: i32 }
impl Linear for Lin {}
struct TupWrap where T { x: Tuple<T, i32> }

pub fn main() -> i32 {
    let b = TupWrap<Lin> { x: (Lin { x: 2 }, 0) };
    let _ = b;
    0
}
"#,
            &["E7409"],
        ),
        // 0157 C: `EnumWrap<Lin>` silently dropped -> E7409
        (
            "0157_c_enum_wrap_linear_e7409",
            r#"
struct Lin { x: i32 }
impl Linear for Lin {}
enum EnumWrap where T {
    none,
    some(?T),
}

pub fn main() -> i32 {
    let e = EnumWrap<Lin>.some(Lin { x: 3 });
    let _ = e;
    0
}
"#,
            &["E7409"],
        ),
        // 0157 D: Multi-level nested `Outer<Lin>` (`Mid<?T>`) silently dropped -> E7409
        (
            "0157_d_nested_outer_mid_opt_linear_e7409",
            r#"
struct Lin { x: i32 }
impl Linear for Lin {}
struct Mid where U { inner: U }
struct Outer where T { m: Mid<?T> }

pub fn main() -> i32 {
    let o = Outer<Lin> { m: Mid<?Lin> { inner: Lin { x: 4 } } };
    let _ = o;
    0
}
"#,
            &["E7409"],
        ),
        // 0157 E: `ArrWrap<Lin>` (`Array<T, 2usize>`) silently dropped -> E7409
        (
            "0157_e_arr_wrap_linear_e7409",
            r#"
struct Lin { x: i32 }
impl Linear for Lin {}
struct ArrWrap where T { arr: Array<T, 2usize> }

pub fn main() -> i32 {
    let a = ArrWrap<Lin> { arr: [Lin { x: 4 }, Lin { x: 5 }] };
    let _ = a;
    0
}
"#,
            &["E7409"],
        ),
        // 0158 A: Trait impl adds `requires d > 0` when trait has no `requires` -> E2202
        (
            "0158_a_impl_adds_requires_e2202",
            r#"
trait DivOp {
    verified fn div_it(*self, d: i32) -> i32;
}
struct Impl {}
impl DivOp for Impl {
    verified fn div_it(*self, d: i32) -> i32 where requires d > 0 {
        100 / d
    }
}
pub fn main() -> i32 { 0 }
"#,
            &["E2202"],
        ),
        // 0158 B: Trait impl strengthens `requires d > 10` beyond trait's `requires d > 0` -> E2202
        (
            "0158_b_impl_tightens_requires_e2202",
            r#"
trait PosOp {
    verified fn work(*self, d: i32) -> i32 where requires d > 0;
}
struct Impl {}
impl PosOp for Impl {
    verified fn work(*self, d: i32) -> i32 where requires d > 10 {
        d
    }
}
pub fn main() -> i32 { 0 }
"#,
            &["E2202"],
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
    for (tag, src, expected_codes) in cases {
        let case = TempCase::new(tag);
        let entry = case.write("main.fl", src);
        let report = check_path_fcu(&entry, &sysroot_dir(), &shared_cache, 2)
            .unwrap_or_else(|e| panic!("[{tag}] check_path_fcu failed unexpectedly: {e}"));
        let entry_str = entry.to_string_lossy();
        let has_entry_error = report
            .diagnostics
            .iter()
            .any(|d| d.contains(entry_str.as_ref()) || d.contains("main.fl"));
        let has_expected_code = expected_codes
            .iter()
            .any(|code| report.diagnostics.iter().any(|d| d.contains(code)));
        let has_sysroot_error = report
            .diagnostics
            .iter()
            .any(|d| d.contains("/library/") && !d.contains("main.fl"));
        if has_sysroot_error {
            sysroot_errors.push((*tag, report.diagnostics.join("\n")));
        }
        if report.error_count == 0 || !has_entry_error || !has_expected_code {
            missed.push((*tag, *expected_codes, report.diagnostics.join("\n")));
        }
    }
    assert!(
        sysroot_errors.is_empty(),
        "unexpected sysroot errors during Wave 10 rejection tests:\n{sysroot_errors:#?}"
    );
    assert!(
        missed.is_empty(),
        "expected compile-time rejections in main.fl for all Wave 10 cases, but these failed:\n{missed:#?}"
    );
}
