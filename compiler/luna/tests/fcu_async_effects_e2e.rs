//! End-to-end adversarial static-check tests for async algebraic effects:
//! - Missing `async` arm on `async effect` (`E2246`)
//! - Spurious `async` arm on synchronous `effect` (`E2247`)
//! - `.await` on non-`Await` type (`E2245`)
//! - Double `.await` on affine `AsyncHandle<T>` (`E7401`)
//! - Handling `async effect` without `.use(runtime)` (unhandled `AsyncRuntimeOps`)

#[path = "common/scratch.rs"]
mod scratch;

use scratch::TempDir;
use std::fs;
use std::path::PathBuf;

use luna::fcu_driver::check_path_fcu;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn fresh_temp_dir(label: &str) -> TempDir {
    TempDir::new(label)
}

fn check_single_file_err(label: &str, src: &str) -> String {
    let dir = fresh_temp_dir(label);
    let file = dir.join("main.fl");
    fs::write(&file, src).unwrap();
    let cache_dir = dir.join("cache");
    let sysroot = repo_root().join("library");
    let report = check_path_fcu(&file, &sysroot, &cache_dir, 1).unwrap();
    assert!(
        report.error_count > 0,
        "expected check failure for `{label}`, but it succeeded with 0 errors"
    );
    report.diagnostics.join("\n")
}

#[test]
fn rejects_sync_arm_for_async_effect() {
    let err = check_single_file_err(
        "sync-arm-on-async",
        r#"
async effect double(v: u32) -> u32;

pub fn run() -> #AsyncRuntimeOps u32 {
    do {
        double(21u32)#.await
    }# {
        double(v) => v * 2u32,
    }
}
"#,
    );
    assert!(
        err.contains("E2246") && err.contains("async"),
        "expected E2246 for missing async arm, got:\n{err}"
    );
}

#[test]
fn rejects_async_arm_for_sync_effect() {
    let err = check_single_file_err(
        "async-arm-on-sync",
        r#"
effect ask() -> u32;

pub fn run() -> #AsyncRuntimeOps u32 {
    do {
        ask()#
    }# {
        async ask() => 42u32,
    }
}
"#,
    );
    assert!(
        err.contains("E2247") && err.contains("async"),
        "expected E2247 for spurious async arm, got:\n{err}"
    );
}

#[test]
fn rejects_await_on_non_awaitable_type() {
    let err = check_single_file_err(
        "await-non-awaitable",
        r#"
pub fn run() -> #AsyncRuntimeOps u32 {
    42u32.await
}
"#,
    );
    assert!(
        err.contains("E2245") && err.contains("Await"),
        "expected E2245 for `.await` on u32, got:\n{err}"
    );
}

#[test]
fn rejects_double_await_on_affine_async_handle() {
    let err = check_single_file_err(
        "double-await-handle",
        r#"
async effect fetch(id: u32) -> u32;

pub fn bad() -> #[fetch] u32 {
    let h = fetch(1u32)#;
    let a = h.await;
    let b = h.await;
    a + b
}
"#,
    );
    assert!(
        err.contains("E7402") && err.contains("moved affine local `h`"),
        "expected E7402 use-after-move for double `.await`, got:\n{err}"
    );
}

#[test]
fn rejects_async_handler_without_runtime() {
    let err = check_single_file_err(
        "async-without-runtime",
        r#"
async effect double(v: u32) -> u32;

pub fn main() -> i32 {
    let x = do {
        double(21u32)#.await
    }# {
        async double(v) => v * 2u32,
    };
    x.as(i32)
}
"#,
    );
    assert!(
        err.contains("AsyncRuntimeOps") || err.contains("E2241") || err.contains("unhandled"),
        "expected unhandled AsyncRuntimeOps error when `.use(runtime)` is omitted, got:\n{err}"
    );
}

#[test]
fn ordinary_closure_inside_an_async_arm_needs_its_own_effect_row() {
    let err = check_single_file_err(
        "async-nested-closure",
        r#"
effect offset() -> u32;
async effect fetch_one(n: u32) -> u32;
fn apply(g: %c fn() -> u32) -> u32 where c: Type.vars.Closure {
    g()
}
pub fn fetch_with_offset(value: u32) -> #[builtin.AsyncRuntimeOps, offset] u32 {
    do { fetch_one(value)#.await }# {
        async fetch_one(x) => x + apply(|| -> u32 { offset()# }),
    }
}
"#,
    );
    assert!(err.contains("E2243") && err.contains("offset"), "{err}");
}
