//! Wave 12 Soundness E2E Regression Suite (`issues/0160` & `issues/0161`):
//! - `0160`: `let` pattern destructuring of ANY non-`Local` rvalue with wildcard sub-patterns
//!   (`let (_, tag) = (m.lock(), 1);`, `let (_, x2) = make_pair();`, `let Pair { a: _, b } = ...;`,
//!   `let (_, x2) = make_pair<a1, a2>() ...;`, `let (x1, _) = ...;`, `let (_, _) = ...;`, and
//!   refutable `let (_, x2)? = make_opt_pair() else { ... };`) drops every discarded `_` field
//!   exactly once (with its exact runtime allocator env, zero leak, zero Mutex deadlock, and
//!   zero double-drop on user-local controls).
//! - `0161`: Trait `impl` omitting or weakening `ensures` postconditions declared on a trait
//!   method is rejected (`E2202` / `E7504`), while matching/renamed/strengthened `ensures`
//!   compile and execute cleanly at `-O0` and `-O2`.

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
            "luna_soundness_w12_{tag}_{}_{id}",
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
fn wave12_runtime_soundness_o0_and_o2() {
    let cache_holder = TempCase::new("shared_rt_cache");
    let shared_cache = cache_holder.cache_dir();

    // 0160: All 7 repros + refutable `let (_, x2)? = opt else { ... };` + `let (_, _) = ...;`
    // + local-variable control (verifying exact drop counts, zero deadlock, zero double-drop!).
    let src_0160 = r#"
use std.mem.{AllocErr, Allocator, Box, Layout, RawBlock, DefaultAllocator};
use std.sync.{Mutex, MutexGuard};
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static DROPS: AtomicU64 = static_atomic_u64(0u64);

struct Tracked { id: i32 }
impl Drop for Tracked {
    fn drop(*self) {
        let _ = DROPS.fetch_add(1u64, AtomicOrdering.seq_cst);
    }
}

struct Pair { a: Tracked, b: Tracked }

fn make_tracked_pair() -> Tuple<Tracked, Tracked> {
    (Tracked { id: 1 }, Tracked { id: 2 })
}

fn make_opt_pair(some: bool) -> ?Tuple<Tracked, Tracked> {
    if some { (Tracked { id: 10 }, Tracked { id: 20 }) } else { null }
}

struct TrackAlloc { deallocs: i32 }
unsafe impl Allocator for TrackAlloc {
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

fn make_box_pair() -> Tuple<Box<i32, .A = TrackAlloc, .allocator = a1>, Box<i32, .A = TrackAlloc, .allocator = a2>>
where
    quote a1: lift *TrackAlloc,
    quote a2: lift *TrackAlloc,
{
    let b1 = Box<i32, .A = TrackAlloc, .allocator = a1>.new(10) match {
        b! => b,
        error _ => builtin.control.runtime_abort(),
    };
    let b2 = Box<i32, .A = TrackAlloc, .allocator = a2>.new(20) match {
        b! => b,
        error _ => builtin.control.runtime_abort(),
    };
    (b1, b2)
}

fn try_make_box_pair() -> !AllocErr Tuple<Box<i32, .A = TrackAlloc, .allocator = a1>, Box<i32, .A = TrackAlloc, .allocator = a2>>
where
    quote a1: lift *TrackAlloc,
    quote a2: lift *TrackAlloc,
{
    let b1 = Box<i32, .A = TrackAlloc, .allocator = a1>.new(10)!;
    let b2 = Box<i32, .A = TrackAlloc, .allocator = a2>.new(20)!;
    (b1, b2)
}

pub fn main() -> i32 {
    -- Repro A (so0159f): `let (_, tag) = (m.lock(), 1);` must drop MutexGuard and unlock `m`!
    var m = Mutex<i32>.new(42);
    if true {
        let (_, tag) = (m.lock(), 1);
        if tag != 1 { return 1; }
    }
    let unlocked = m.try_lock() match {
        g! => g.as_ptr().*,
        error _ => return 2,
    };
    if unlocked != 42 { return 3; }

    -- Repro B1 (so0159e): direct rvalue call `let (_, x2) = make_tracked_pair();`
    if true {
        let (_, x2) = make_tracked_pair();
        if x2.id != 2 { return 4; }
    }
    if DROPS.load(AtomicOrdering.seq_cst) != 2u64 { return 5; }

    -- Repro B2 (so0159g): tuple literal `let (_, x2) = (Tracked { 1 }, Tracked { 2 });`
    if true {
        let (_, x2) = (Tracked { id: 1 }, Tracked { id: 2 });
        if x2.id != 2 { return 6; }
    }
    if DROPS.load(AtomicOrdering.seq_cst) != 4u64 { return 7; }

    -- Repro B3 (so0159j): struct literal `let Pair { a: _, b } = Pair { ... };`
    if true {
        let Pair { a: _, b } = Pair { a: Tracked { id: 1 }, b: Tracked { id: 2 } };
        if b.id != 2 { return 8; }
    }
    if DROPS.load(AtomicOrdering.seq_cst) != 6u64 { return 9; }

    -- Extra B4: all-wildcard tuple `let (_, _) = (Tracked { 1 }, Tracked { 2 });`
    if true {
        let (_, _) = (Tracked { id: 1 }, Tracked { id: 2 });
    }
    if DROPS.load(AtomicOrdering.seq_cst) != 8u64 { return 10; }

    -- Extra B5: refutable rvalue `let (_, x2)? = make_opt_pair(true) else { return 11; };`
    if true {
        let (_, x2)? = make_opt_pair(true) else { return 11; };
        if x2.id != 20 { return 12; }
    }
    if DROPS.load(AtomicOrdering.seq_cst) != 10u64 { return 13; }

    -- Control (so0159h): local variable `let pair = ...; let (_, x2) = pair;` -> exact 2 drops (no double-drop!)
    if true {
        let pair = (Tracked { id: 1 }, Tracked { id: 2 });
        let (_, x2) = pair;
        if x2.id != 2 { return 14; }
    }
    if DROPS.load(AtomicOrdering.seq_cst) != 12u64 { return 15; }

    -- Repro C (so0159a/b/c): multi-allocator returned tuples with wildcard at pos 0 and pos 1
    var a1 = TrackAlloc { deallocs: 0 };
    var a2 = TrackAlloc { deallocs: 0 };
    if true {
        let (_, x2) = try_make_box_pair<a1.ref, a2.ref>() match {
            p! => p,
            error _ => return 16,
        };
        if x2.as_ptr().* != 20 { return 17; }
    }
    if a1.deallocs != 1 or a2.deallocs != 1 { return 18; }

    if true {
        let (x1, _) = try_make_box_pair<a1.ref, a2.ref>() match {
            p! => p,
            error _ => return 19,
        };
        if x1.as_ptr().* != 10 { return 20; }
    }
    if a1.deallocs != 2 or a2.deallocs != 2 { return 21; }

    if true {
        let (_, x2) = make_box_pair<a1.ref, a2.ref>();
        if x2.as_ptr().* != 20 { return 22; }
    }
    if a1.deallocs != 3 or a2.deallocs != 3 { return 23; }

    42
}
"#;

    // 0161 positive: equal, renamed, and strengthened `ensures` postconditions on trait impls.
    let src_0161_pos = r#"
trait PosOut {
    verified fn get_pos(*self) -> result: i32 where ensures result > 0;
}

struct ExactImpl {}
impl PosOut for ExactImpl {
    verified fn get_pos(*self) -> result: i32 where ensures result > 0 { 10 }
}

struct StrongImpl {}
impl PosOut for StrongImpl {
    verified fn get_pos(*self) -> out: i32 where ensures out > 20 { 32 }
}

pub verified fn main() -> i32 {
    var e = ExactImpl {};
    var s = StrongImpl {};
    let d1: *dyn PosOut = e.ref.dyn(PosOut);
    let d2: *dyn PosOut = s.ref.dyn(PosOut);
    d1.get_pos() +% d2.get_pos()
}
"#;

    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("w12_0160", src_0160, opt, &shared_cache),
            42,
            "w12_0160 failed at {opt:?}"
        );
        assert_eq!(
            build_and_run_exit_code("w12_0161_pos", src_0161_pos, opt, &shared_cache),
            42,
            "w12_0161_pos failed at {opt:?}"
        );
    }
}

#[test]
fn wave12_compile_time_rejections() {
    let cases: &[(&str, &str, &[&str])] = &[
        // 0161 A (so0158b): Trait impl omits `ensures result > 0` and returns `-5`
        (
            "0161_a_impl_omits_ensures",
            r#"
trait PosOut {
    verified fn get_pos(*self) -> result: i32 where ensures result > 0;
}
struct Bad {}
impl PosOut for Bad {
    verified fn get_pos(*self) -> result: i32 { -5 }
}
pub verified fn main() -> i32 {
    var b = Bad {};
    b.as(PosOut).get_pos()
}
"#,
            &["E2202", "E7504"],
        ),
        // 0161 B (so0158d): Trait impl weakens `ensures result > 0` to `ensures result >= 0`
        (
            "0161_b_impl_weakens_ensures_ge0",
            r#"
trait PosOut {
    verified fn get_pos(*self) -> result: i32 where ensures result > 0;
}
struct Bad {}
impl PosOut for Bad {
    verified fn get_pos(*self) -> result: i32 where ensures result >= 0 { 0 }
}
pub verified fn main() -> i32 {
    var b = Bad {};
    let d: *dyn PosOut = b.ref.dyn(PosOut);
    d.get_pos()
}
"#,
            &["E2202", "E7504"],
        ),
        // 0161 C: Trait impl repeats `ensures result > 0` but body returns `-5` -> E7504
        (
            "0161_c_impl_violates_declared_ensures",
            r#"
trait PosOut {
    verified fn get_pos(*self) -> result: i32 where ensures result > 0;
}
struct Bad {}
impl PosOut for Bad {
    verified fn get_pos(*self) -> result: i32 where ensures result > 0 { -5 }
}
pub verified fn main() -> i32 { 0 }
"#,
            &["E7504"],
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
        "unexpected sysroot errors during Wave 12 rejection tests:\n{sysroot_errors:#?}"
    );
    assert!(
        missed.is_empty(),
        "expected compile-time rejections in main.fl for all Wave 12 cases, but these failed:\n{missed:#?}"
    );
}
