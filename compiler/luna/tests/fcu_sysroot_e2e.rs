//! Real-world end-to-end FCU check & `.flimg` disk-cache integration tests (Wave 5A).
//!
//! Exercises the LIVE FCU pipeline (`fcu_elab` + `fcu_verify` + `comptime_vm` + `fcu::flimg`,
//! ZERO `nir::Package`) against:
//! 1. Real 6-package sysroot (`library/{builtin,meta,build,attrs,std,verification}`) + a Flurry
//!    program importing `std.prelude.*`.
//! 2. Real `packages/json_kit` (with `serialization`, `simd`, and full real `library/` sysroot).
//! 3. Real `tmp/json_bench/complex/flurry/` — cold `.flimg` build, warm 1-line-edit incremental
//!    run mounting all upstream `.flimg`s, `BodyIrBudget::in_flight_bytes() == 0`, and `threads=1`
//!    vs `threads=8` deterministic summary parity!

#[path = "common/scratch.rs"]
mod scratch;

use scratch::TempDir;
use std::fs;
use std::path::{Path, PathBuf};

use luna::fcu_driver::{FcuCheckReport, check_path_fcu};

fn repo_root() -> PathBuf {
    // CARGO_MANIFEST_DIR = /home/fin/luna/compiler/luna
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root two levels above compiler/luna")
        .to_path_buf()
}

fn make_temp_dir(label: &str) -> TempDir {
    TempDir::new(label)
}

fn print_report(tag: &str, r: &FcuCheckReport) {
    println!(
        "[{tag}] pkg={} jobs={} pkgs={} mounted_flimg={} compiled_src={} written_flimg={} warm_resolve={}",
        r.primary_package,
        r.jobs,
        r.total_packages,
        r.mounted_flimg_packages.len(),
        r.compiled_source_packages.len(),
        r.written_flimg_paths.len(),
        r.warm_resolve_hit,
    );
    println!(
        "[{tag}] timings(ms): total={:.2} discover={:.2} parse={:.2} resolve={:.2} hir={:.2} ingest/mount={:.2} elab+verify={:.2} flimg_write={:.2}",
        r.total_ms,
        r.discover_ms,
        r.frontend_parse_ms,
        r.frontend_resolve_ms,
        r.frontend_hir_ms,
        r.ingest_and_mount_ms,
        r.elab_and_verify_ms,
        r.flimg_write_ms,
    );
    println!(
        "[{tag}] stats: decls={} roots={} summaries={} (primary={}) bodies(live_after_verify={}, dropped={}, in_flight_bytes={}) open_inst={} fast_hit_rate={:.1}% diags={} errors={} VmHWM={:.1}MiB VmRSS={:.1}MiB",
        r.decl_count,
        r.roots_scheduled,
        r.summaries_published,
        r.primary_summaries_published,
        r.live_bodies_after_verify,
        r.dropped_bodies,
        r.in_flight_body_bytes,
        r.open_instances_count,
        r.open_instance_hit_rate * 100.0,
        r.diagnostic_count,
        r.error_count,
        (r.vm_hwm_kib as f64) / 1024.0,
        (r.vm_rss_kib as f64) / 1024.0,
    );
    if !r.diagnostics.is_empty() {
        let mut buckets: std::collections::BTreeMap<String, (usize, String)> =
            std::collections::BTreeMap::new();
        for d in &r.diagnostics {
            // Normalize `(decl_path [Unit])` suffix and concrete TermId/numbers for clustering.
            let key = if let Some(idx) = d.rfind(" (") {
                let prefix = &d[..idx];
                if let Some(m) = prefix.find(": ") {
                    // Collapse specific expected/found details after 60 chars
                    let body = &prefix[m + 2..];
                    if body.len() > 72 {
                        format!("{}...", &body[..72])
                    } else {
                        body.to_string()
                    }
                } else {
                    prefix.to_string()
                }
            } else {
                d.clone()
            };
            let entry = buckets.entry(key).or_insert_with(|| (0, d.clone()));
            entry.0 += 1;
        }
        let mut ranked: Vec<(usize, String, String)> = buckets
            .into_iter()
            .map(|(k, (cnt, ex))| (cnt, k, ex))
            .collect();
        ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        println!(
            "[{tag}] top diagnostic clusters (total={}):",
            r.diagnostics.len()
        );
        for (i, (cnt, _k, ex)) in ranked.iter().take(35).enumerate() {
            println!("[{tag}]   #{:02} ({cnt:4}x) {ex}", i + 1);
        }
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("create dst dir");
    for entry in fs::read_dir(src).expect("read src dir") {
        let entry = entry.expect("dir entry");
        let ty = entry.file_type().expect("file type");
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&src_path, &dst_path);
        } else if ty.is_file() {
            fs::copy(&src_path, &dst_path).expect("copy file");
        }
    }
}

#[test]
fn first_leaf_edit_reuses_the_resolve_base_from_cold_publication() {
    let work = make_temp_dir("first_leaf_edit");
    let sysroot = repo_root().join("library");
    let cache = work.join("cache");
    let program = work.join("leaf.fl");
    let check = |jobs, source: &str| {
        fs::write(&program, source).unwrap();
        let report = check_path_fcu(&program, &sysroot, &cache, jobs).unwrap();
        assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
        report
    };
    let cold = check(1, "pub fn value() -> usize { 1usize }");
    assert!(!cold.warm_resolve_hit);
    assert!(cold.mounted_flimg_packages.is_empty());
    let warm = check(4, "pub fn value() -> usize { 2usize }");
    assert_eq!(warm.mounted_flimg_packages.len() + 1, cold.total_packages);
    assert_eq!(warm.compiled_source_packages, ["leaf"]);
    assert!(warm.warm_resolve_hit);
}

#[test]
fn empty_directory_edits_invalidate_only_the_visible_package_image() {
    let work = make_temp_dir("directory_modules");
    let sysroot = repo_root().join("library");
    let cache = work.join("cache");
    let src = work.join("src");
    let entry = src.join("lib.fl");
    fs::create_dir(&src).unwrap();
    fs::write(&entry, "pub fn value() -> u32 { 1u32 }").unwrap();
    let check = |jobs| {
        let report = check_path_fcu(&entry, &sysroot, &cache, jobs).unwrap();
        assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
        report
    };
    let cold = check(1);
    assert!(!cold.compiled_source_packages.is_empty());
    assert!(check(4).compiled_source_packages.is_empty());
    fs::create_dir(src.join("empty")).unwrap();
    let changed = check(4);
    assert!(changed.warm_resolve_hit);
    assert_eq!(changed.compiled_source_packages, [cold.primary_package]);
    fs::rename(src.join("empty"), src.join("renamed")).unwrap();
    let renamed = check(1);
    assert_eq!(
        renamed.compiled_source_packages,
        changed.compiled_source_packages
    );
    fs::remove_dir(src.join("renamed")).unwrap();
    let restored = check(4);
    assert!(restored.compiled_source_packages.is_empty());
    assert_eq!(restored.total_units_executed, 0);
}

#[test]
fn sysroot_declaration_edits_invalidate_shared_image_handles() {
    let work = make_temp_dir("sysroot_generation");
    let sysroot = work.join("library");
    copy_dir_recursive(&repo_root().join("library"), &sysroot);
    let cache = work.join("cache");
    let program = work.join("generation.fl");
    fs::write(
        &program,
        "use std.prelude.*;\nenum Tone { low, high }\nderive Eq for Tone;\nfn same(a: Tone, b: Tone) -> bool { a == b }\n",
    )
    .unwrap();
    let check = || {
        let report = check_path_fcu(&program, &sysroot, &cache, 4).unwrap();
        assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
        report
    };
    // An unchanged report-only request can mount its verified primary
    // image too. Check each sysroot identity independently of that hit.
    let check_reuse = || {
        let warm = check();
        assert!(warm.warm_resolve_hit);
        assert_eq!(warm.primary_package, "generation");
        assert!(warm.compiled_source_packages.is_empty());
        let mut mounted = warm.mounted_flimg_packages;
        mounted.sort();
        assert_eq!(
            mounted,
            [
                "attrs",
                "build",
                "builtin",
                "generation",
                "meta",
                "std",
                "verification"
            ]
        );
    };
    let cold = check();
    assert!(cold.mounted_flimg_packages.is_empty());
    check_reuse();

    let module = sysroot.join("meta/deriving/runtime/eq.fl");
    let original = fs::read_to_string(&module).unwrap();
    let edited = original.replacen(
        "^attrs.derivation.default",
        "pure comptime fn extra_item() -> bool = true;\n\n^attrs.derivation.default",
        1,
    );
    assert_ne!(edited, original);
    fs::write(&module, edited).unwrap();
    let rebuilt = check();
    assert!(rebuilt.mounted_flimg_packages.is_empty());
    assert!(!rebuilt.warm_resolve_hit);
    check_reuse();

    fs::write(&module, original).unwrap();
    check_reuse();
}

#[test]
fn native_deadline_is_per_case_and_does_not_stop_the_suite() {
    let work = make_temp_dir("native_deadline");
    let entry = work.join("slow.fl");
    fs::write(
        &entry,
        "use std.prelude.*;\n\
        test slow { std.time.sleep(std.time.Duration.from_millis(3000u64)); }\n\
        test later { std.panic.assert(true); }\n",
    )
    .unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_luna"))
        .arg("test")
        .arg(&entry)
        .arg("--sysroot")
        .arg(repo_root().join("library"))
        .arg("--cache-dir")
        .arg(work.join("cache"))
        .args(["--timeout-ms", "500", "-j", "2"])
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!output.status.success(), "{text}");
    assert!(text.contains("native test timed out"), "{text}");
    assert!(text.contains("test later ... ok"), "{text}");
    assert!(text.contains("1 passed; 1 failed"), "{text}");
}

#[test]
fn test_1_real_sysroot_std_prelude() {
    let root = repo_root();
    let sysroot = root.join("library");
    assert!(
        sysroot.join("builtin/lib.fl").is_file(),
        "missing real sysroot"
    );

    let work = make_temp_dir("std_prelude");
    let cache_dir = work.join("cache");
    let prog_path = work.join("hello_std.fl");
    let src = r#"use std.prelude.*;

struct Counter {
    value: u64,
}

fn sum_range(limit: u64) -> u64 {
    var acc: u64 = 0u64;
    var i: u64 = 0u64;
    while i < limit {
        acc = acc.wrapping_add(i);
        i = i.wrapping_add(1u64);
    }
    acc
}

pub fn main() -> i32 {
    let c = Counter { value: sum_range(10u64) };
    if c.value == 45u64 {
        0i32
    } else {
        1i32
    }
}
"#;
    fs::write(&prog_path, src).expect("write test program");

    let report = check_path_fcu(&prog_path, &sysroot, &cache_dir, 4)
        .expect("check_path_fcu on real sysroot + std.prelude.* must succeed");
    print_report("test_1_cold", &report);

    assert_eq!(
        report.error_count, 0,
        "expected 0 errors on real sysroot + std.prelude.*, got: {:?}",
        report.diagnostics
    );
    assert_eq!(
        report.diagnostic_count, 0,
        "expected 0 diagnostics on real sysroot + std.prelude.*, got: {:?}",
        report.diagnostics
    );
    assert!(
        report.written_flimg_paths.len() >= 6,
        "expected >= 6 sysroot .flimg files written, got {}",
        report.written_flimg_paths.len()
    );
    for p in &report.written_flimg_paths {
        assert!(p.is_file(), "missing written .flimg '{}'", p.display());
    }
    assert_eq!(
        report.in_flight_body_bytes, 0,
        "BodyIrBudget::in_flight_bytes() must be 0 after check"
    );
}

#[test]
fn test_2_real_json_kit() {
    let root = repo_root();
    let sysroot = root.join("library");
    let json_kit = root.join("packages/json_kit");
    assert!(
        json_kit.join("package.fl").is_file(),
        "missing packages/json_kit"
    );

    let work = make_temp_dir("json_kit");
    let cache_dir = work.join("cache");

    let report = check_path_fcu(&json_kit, &sysroot, &cache_dir, 4)
        .expect("check_path_fcu on real packages/json_kit must succeed");
    print_report("test_2_json_kit", &report);

    assert_eq!(
        report.error_count, 0,
        "expected 0 errors on real packages/json_kit, got: {:?}",
        report.diagnostics
    );
    assert_eq!(
        report.in_flight_body_bytes, 0,
        "BodyIrBudget::in_flight_bytes() must be 0 after check"
    );
}

#[test]
fn test_3_real_complex_json_bench_cold_warm_and_determinism() {
    let root = repo_root();
    let sysroot = root.join("library");
    let complex_src = root.join("tmp/json_bench/complex/flurry");
    assert!(
        complex_src.join("package.fl").is_file(),
        "missing tmp/json_bench/complex/flurry"
    );

    let work = make_temp_dir("complex_bench");
    let cache_dir = work.join("cache");
    let bench_copy = work.join("bench_copy");
    copy_dir_recursive(&complex_src, &bench_copy);

    // Rewrite relative dependency paths in the temp copy's `package.fl` to point directly at
    // the real workspace `ecosystem/serialization` and `packages/json_kit`.
    let ser_path = root.join("ecosystem/serialization").display().to_string();
    let jk_path = root.join("packages/json_kit").display().to_string();
    let pkg_fl = format!(
        r#"pub const PACKAGE = {{
    namespace: "bench",
    name: "flurry_complex_json_bench",
    version: "0.1.0",
    entry: "src/main.fl",
    implicit_prelude: false,
    dependencies: {{
        std: {{
            namespace: "lang.flurry",
        }},
        serialization: {{
            namespace: "lang.flurry",
            version: "^0.1.0",
            path: "{ser_path}",
        }},
        json_kit: {{
            namespace: "lang.flurry.packages",
            version: "^0.1.0",
            path: "{jk_path}",
        }},
    }},
}}
"#
    );
    fs::write(bench_copy.join("package.fl"), pkg_fl).expect("write temp package.fl");

    // 1. Cold run into empty temp cache dir.
    let cold = check_path_fcu(&bench_copy, &sysroot, &cache_dir, 4)
        .expect("cold check_path_fcu on complex/flurry must succeed");
    print_report("test_3_cold_4t", &cold);

    assert_eq!(
        cold.error_count, 0,
        "expected 0 errors on cold complex/flurry, got: {:?}",
        cold.diagnostics
    );
    assert_eq!(cold.in_flight_body_bytes, 0);
    let expected_upstream = cold.total_packages - 1;
    assert_eq!(
        cold.written_flimg_paths.len(),
        expected_upstream,
        "cold run must write .flimg for every upstream package"
    );

    // 2. Edit 1 blank line in `<bench_copy>/src/main.fl` and run warm check.
    let main_fl = bench_copy.join("src/main.fl");
    let mut main_src = fs::read_to_string(&main_fl).expect("read temp main.fl");
    main_src.push('\n');
    fs::write(&main_fl, &main_src).expect("write edited main.fl");

    let warm_4t = check_path_fcu(&bench_copy, &sysroot, &cache_dir, 4)
        .expect("warm check_path_fcu on complex/flurry must succeed");
    print_report("test_3_warm_4t", &warm_4t);

    assert_eq!(
        warm_4t.error_count, 0,
        "expected 0 errors on warm complex/flurry, got: {:?}",
        warm_4t.diagnostics
    );
    assert!(
        warm_4t.warm_resolve_hit,
        "warm run must hit cached upstream resolve base"
    );
    assert_eq!(
        warm_4t.mounted_flimg_packages.len(),
        expected_upstream,
        "warm run must mount .flimg for ALL upstream packages"
    );
    assert_eq!(
        warm_4t.compiled_source_packages,
        vec!["flurry_complex_json_bench".to_string()],
        "warm run must lower/elaborate ONLY the dirty leaf package"
    );
    assert_eq!(
        warm_4t.in_flight_body_bytes, 0,
        "BodyIrBudget::in_flight_bytes() must be 0 after warm check"
    );
    assert!(
        warm_4t.dropped_bodies >= 28,
        "warm run must genuinely elaborate, verify, and drop all 28 leaf function bodies, got dropped={}",
        warm_4t.dropped_bodies
    );

    // 3. Determinism parity: `threads = 1` vs `threads = 8` on the exact same warm state.
    let warm_1t = check_path_fcu(&bench_copy, &sysroot, &cache_dir, 1)
        .expect("1T warm check_path_fcu must succeed");
    print_report("test_3_warm_1t", &warm_1t);

    let warm_8t = check_path_fcu(&bench_copy, &sysroot, &cache_dir, 8)
        .expect("8T warm check_path_fcu must succeed");
    print_report("test_3_warm_8t", &warm_8t);

    assert_eq!(warm_1t.error_count, 0);
    assert_eq!(warm_8t.error_count, 0);
    assert_eq!(warm_1t.in_flight_body_bytes, 0);
    assert_eq!(warm_8t.in_flight_body_bytes, 0);
    assert_eq!(
        warm_1t.dropped_bodies, warm_8t.dropped_bodies,
        "threads=1 vs threads=8 must elaborate & drop identical body counts"
    );
    assert_eq!(
        warm_1t.open_instances_count, warm_8t.open_instances_count,
        "threads=1 vs threads=8 must intern identical OpenInstance counts"
    );
    assert_eq!(
        warm_1t.summaries_published, warm_8t.summaries_published,
        "threads=1 vs threads=8 must produce identical total summary count"
    );
    assert_eq!(
        warm_1t.primary_summaries_published, warm_8t.primary_summaries_published,
        "threads=1 vs threads=8 must produce identical primary summary count"
    );
}

#[test]
fn isolated_test_directories_clean_up_on_unwind() {
    let sibling = make_temp_dir("same_label");
    let sentinel = sibling.join("keep.flimg");
    fs::write(&sentinel, b"other case").unwrap();
    let mut path = PathBuf::new();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let work = make_temp_dir("same_label");
        path = work.to_path_buf();
        fs::create_dir(work.join("cache")).unwrap();
        fs::write(work.join("cache/test.flimg"), b"scratch").unwrap();
        panic!("simulated failed assertion");
    }));
    assert_eq!(
        result.unwrap_err().downcast_ref::<&str>(),
        Some(&"simulated failed assertion")
    );
    assert!(!path.exists());
    assert_eq!(fs::read(sentinel).unwrap(), b"other case");
}

#[test]
fn direct_sysroot_entries_keep_their_identity_and_upstream_dependencies() {
    let sysroot = repo_root().join("library");
    let work = make_temp_dir("direct_sysroot");
    let cache = work.join("cache");
    let layers = ["attrs", "verification", "builtin", "meta", "build", "std"];
    for (index, name) in layers.into_iter().enumerate() {
        let entry = sysroot.join(name).join(".").join("lib.fl");
        for _ in 0..2 {
            let report = check_path_fcu(&entry, &sysroot, &cache, 2).unwrap();
            assert_eq!(report.primary_package, name);
            assert_eq!(report.total_packages, layers.len());
            for &upstream in &layers[..index] {
                assert!(
                    report
                        .mounted_flimg_packages
                        .iter()
                        .chain(&report.compiled_source_packages)
                        .any(|pkg| pkg == upstream)
                );
            }
            assert_eq!(report.error_count, 0, "{name}: {:?}", report.diagnostics);
            assert!(!report.mounted_flimg_packages.iter().any(|pkg| pkg == name));
        }
    }

    let user = work.join("lib.fl");
    fs::write(&user, "pub fn value() -> usize { 1usize }").unwrap();
    let report = check_path_fcu(&user, &sysroot, &cache, 2).unwrap();
    assert_eq!(report.primary_package, "lib");
    assert_eq!(report.total_packages, layers.len() + 1);
    assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
}
