//! End-to-end regression tests for synthesized nominal & impl method isolation
//! across distinct call sites (`FcuSynthDeclKey::ImplMethod` + provenance-salted
//! `StableDefHash128`):
//!
//! When two modules each invoke `std.ffi.c.DynamicLink(...)` with identical
//! symbol descriptors (both synthesizing a struct named `DynamicCLibrary`),
//! their `instantiate` and bound C methods must NOT collide on the same
//! `DeclId` in `DenseDeclTable::synth_map` or `stable_hash_map`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use luna::fcu_driver::check_path_fcu;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn fresh_temp_dir(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "luna-synth-iso-{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn two_modules_with_identical_dynamic_link_do_not_collide() {
    let dir = fresh_temp_dir("dual-dynlink");
    let src_dir = dir.join("src");
    fs::create_dir_all(&src_dir).unwrap();

    fs::write(
        dir.join("package.fl"),
        r#"pub const PACKAGE = {
    namespace: "test.synth",
    name: "dual_dynlink",
    version: "0.1.0",
    entry: "src/main.fl",
    bin: "src/main.fl",
    implicit_prelude: false,
    dependencies: {
        std: {
            namespace: "lang.flurry",
        },
    },
}
"#,
    )
    .unwrap();

    // Module A: DynamicLink with `strlen`
    fs::write(
        src_dir.join("mod_a.fl"),
        r#"use std.ffi.c.DynamicLink;

const LibA: Type = DynamicLink(
    .strlen = fn(usize) -> usize,
)!;

pub fn probe_a() -> i32 {
    let lib = LibA.instantiate("libc.so.6")! {
        _ => return 1i32,
    };
    let _ = lib;
    10i32
}
"#,
    )
    .unwrap();

    // Module B: Identical DynamicLink with the exact same `.strlen = fn(usize) -> usize`
    fs::write(
        src_dir.join("mod_b.fl"),
        r#"use std.ffi.c.DynamicLink;

const LibB: Type = DynamicLink(
    .strlen = fn(usize) -> usize,
)!;

pub fn probe_b() -> i32 {
    let lib = LibB.instantiate("libc.so.6")! {
        _ => return 2i32,
    };
    let _ = lib;
    32i32
}
"#,
    )
    .unwrap();

    fs::write(
        src_dir.join("main.fl"),
        r#"mod mod_a;
mod mod_b;

pub fn main() -> i32 {
    let sum = mod_a.probe_a() + mod_b.probe_b();
    if sum == 42i32 {
        0i32
    } else {
        sum
    }
}
"#,
    )
    .unwrap();

    let cache_dir = dir.join("cache");
    let sysroot = repo_root().join("library");
    let report = check_path_fcu(&dir, &sysroot, &cache_dir, 2).unwrap();
    assert_eq!(
        report.error_count,
        0,
        "expected 0 errors for dual identical DynamicLink modules, got:\n{}",
        report.diagnostics.join("\n")
    );

    let run_out = Command::new(env!("CARGO_BIN_EXE_luna"))
        .args([
            "run",
            dir.to_str().unwrap(),
            "--sysroot",
            sysroot.to_str().unwrap(),
            "--no-cache",
        ])
        .output()
        .expect("run luna");
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(
        run_out.status.code(),
        Some(0),
        "expected exit code 0, got {:?}, stdout={}, stderr={}",
        run_out.status.code(),
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr)
    );
}
