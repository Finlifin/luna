//! Wave 11 Soundness E2E Regression Suite (`issues/0159`):
//! - `0159`: Dropping a returned multi-allocator `Tuple<...>` / `!AllocErr Tuple<...>` /
//!   `?Tuple<...>` from a `quote`-parameterized function (directly, via `match`, via partial
//!   wildcard pattern `(_, x2)`, or as a bare discarded temporary) must preserve both runtime
//!   allocator bindings `[a1.ref, a2.ref]` on `DropGlueRoot.env_shape` and free each `Box` into
//!   its exact allocator at both `-O0` and `-O2` (zero `unresolved-hole` IIR ICE).

mod common;

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu};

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
            "luna_soundness_w11_{tag}_{}_{id}",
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
fn wave11_0159_returned_multi_allocator_tuples_o0_and_o2() {
    let cache_holder = TempCase::new("shared_rt_cache");
    let shared_cache = cache_holder.cache_dir();

    let src_0159 = r#"
use std.mem.{AllocErr, Allocator, Box, Layout, RawBlock, DefaultAllocator};

struct TrackAlloc { dealloc_sum: i32, tag: i32 }
unsafe impl Allocator for TrackAlloc {
    fn allocate(*self, layout: Layout) -> !AllocErr RawBlock {
        DefaultAllocator.default.allocate(layout)
    }
    fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock {
        DefaultAllocator.default.allocate_zeroed(layout)
    }
    unsafe fn deallocate(*self, block: RawBlock) {
        self.dealloc_sum.* = self.dealloc_sum.* + self.tag.*;
        DefaultAllocator.default.deallocate(block);
    }
    unsafe fn reallocate(*self, block: RawBlock, new_layout: Layout) -> !AllocErr RawBlock {
        DefaultAllocator.default.reallocate(block, new_layout)
    }
}

fn make_pair() -> Tuple<Box<i32, .A = TrackAlloc, .allocator = a1>, Box<i32, .A = TrackAlloc, .allocator = a2>>
where
    quote a1: lift *TrackAlloc,
    quote a2: lift *TrackAlloc,
{
    let b1 = Box<i32, .A = TrackAlloc, .allocator = a1>.new(10) match {
        b! => b,
        error _ => builtin.control.runtime_abort(),
    };
    let b2 = Box<i32, .A = TrackAlloc, .allocator = a2>.new(32) match {
        b! => b,
        error _ => builtin.control.runtime_abort(),
    };
    (b1, b2)
}

fn try_make_pair() -> !AllocErr Tuple<Box<i32, .A = TrackAlloc, .allocator = a1>, Box<i32, .A = TrackAlloc, .allocator = a2>>
where
    quote a1: lift *TrackAlloc,
    quote a2: lift *TrackAlloc,
{
    let b1 = Box<i32, .A = TrackAlloc, .allocator = a1>.new(10)!;
    let b2 = Box<i32, .A = TrackAlloc, .allocator = a2>.new(32)!;
    (b1, b2)
}

fn maybe_make_pair() -> ?Tuple<Box<i32, .A = TrackAlloc, .allocator = a1>, Box<i32, .A = TrackAlloc, .allocator = a2>>
where
    quote a1: lift *TrackAlloc,
    quote a2: lift *TrackAlloc,
{
    make_pair<a1, a2>()
}

pub fn main() -> i32 {
    var a1 = TrackAlloc { dealloc_sum: 0, tag: 10 };
    var a2 = TrackAlloc { dealloc_sum: 0, tag: 32 };

    -- 1. Repro A (b6g): Direct returned Tuple dropped without destructuring.
    if true {
        let pair = make_pair<a1.ref, a2.ref>();
        let _ = pair;
    }
    if a1.dealloc_sum != 10 or a2.dealloc_sum != 32 { return 1; }

    -- 2. Repro B (b6d): `!AllocErr Tuple` matched out and destructured.
    if true {
        let pair = try_make_pair<a1.ref, a2.ref>() match {
            p! => p,
            error _ => return 2,
        };
        let (x1, x2) = pair;
        if x1.as_ptr().* + x2.as_ptr().* != 42 { return 3; }
    }
    if a1.dealloc_sum != 20 or a2.dealloc_sum != 64 { return 4; }

    -- 3. `!AllocErr Tuple` dropped directly without matching out.
    if true {
        let _ = try_make_pair<a1.ref, a2.ref>();
    }
    if a1.dealloc_sum != 30 or a2.dealloc_sum != 96 { return 5; }

    -- 4. `?Tuple` dropped directly without matching out.
    if true {
        let opt_pair = maybe_make_pair<a1.ref, a2.ref>();
        let _ = opt_pair;
    }
    if a1.dealloc_sum != 40 or a2.dealloc_sum != 128 { return 6; }

    -- 5. Partial wildcard match on returned multi-allocator Tuple (`(_, x2)` drops elem 0 into `a1`).
    if true {
        let v = make_pair<a1.ref, a2.ref>() match {
            (_, x2) => x2.as_ptr().*,
        };
        if v != 32 { return 7; }
    }
    if a1.dealloc_sum != 50 or a2.dealloc_sum != 160 { return 8; }

    42
}
"#;

    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("w11_0159", src_0159, opt, &shared_cache),
            42,
            "w11_0159 failed at {opt:?}"
        );
    }
}
