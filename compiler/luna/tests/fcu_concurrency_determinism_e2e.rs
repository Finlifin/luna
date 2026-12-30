//! End-to-end concurrency soundness and determinism regression tests for Stage-0 FCU (S-R01).

#[path = "common/scratch.rs"]
mod scratch;

use std::fs;
use std::path::PathBuf;

use luna::fcu_driver::check_path_fcu;
use scratch::TempDir;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn generate_chain_source(len: usize, reverse: bool) -> String {
    let mut funcs: Vec<String> = Vec::with_capacity(len + 1);
    for i in 0..len {
        if i + 1 < len {
            funcs.push(format!("fn g{i}(x: i32) -> i32 {{ x + g{}(x) }}\n", i + 1));
        } else {
            funcs.push(format!("fn g{i}(x: i32) -> i32 {{ x }}\n"));
        }
    }
    if reverse {
        funcs.reverse();
    }
    funcs.push("pub fn main() -> i32 { g0(1i32) }\n".to_string());
    funcs.concat()
}

#[test]
fn s_r01_deep_acyclic_300_fn_chain_passes_forward_and_reverse_across_1_4_16_workers() {
    let dir = TempDir::new("s_r01_chain300");
    let sysroot = repo_root().join("library");
    let cache_dir = dir.join("cache");

    // Warm the upstream sysroot `.flimg` cache once so all 1/4/16-worker checks compare
    // identical mounted-sysroot inputs (and run quickly even in debug builds).
    let warmup = dir.join("warmup.fl");
    fs::write(&warmup, "pub fn main() -> i32 { 0i32 }\n").expect("write warmup source");
    let warmup_report = check_path_fcu(&warmup, &sysroot, &cache_dir, 4).expect("warmup check");
    assert!(!warmup_report.has_errors());

    for reverse in [false, true] {
        let src_path = dir.join(if reverse { "rev300.fl" } else { "fwd300.fl" });
        fs::write(&src_path, generate_chain_source(300, reverse)).expect("write chain source");

        let mut summary_counts = Vec::new();
        for jobs in [1usize, 4, 16] {
            let report =
                check_path_fcu(&src_path, &sysroot, &cache_dir, jobs).unwrap_or_else(|e| {
                    panic!("check_path_fcu failed (reverse={reverse}, jobs={jobs}): {e}")
                });
            assert!(
                !report.has_errors(),
                "300-fn acyclic chain must pass without E2291 (reverse={reverse}, jobs={jobs}), got:\n{}",
                report.diagnostics.join("\n")
            );
            assert!(
                report.summaries_published >= 301,
                "expected at least 301 published summaries for 300-fn chain + main, got {}",
                report.summaries_published
            );
            summary_counts.push(report.summaries_published);
        }
        assert_eq!(summary_counts[0], summary_counts[1]);
        assert_eq!(summary_counts[1], summary_counts[2]);
    }
}

#[test]
fn s_r01_true_const_cycle_is_still_rejected_across_worker_counts() {
    let dir = TempDir::new("s_r01_true_cycle");
    let sysroot = repo_root().join("library");
    let cache_dir = dir.join("cache");
    let src_path = dir.join("cycle.fl");
    fs::write(
        &src_path,
        "const A: i32 = B;\nconst B: i32 = A;\npub fn main() -> i32 { A }\n",
    )
    .expect("write cycle source");

    for jobs in [1usize, 4] {
        let report = check_path_fcu(&src_path, &sysroot, &cache_dir, jobs)
            .unwrap_or_else(|e| panic!("check_path_fcu errored unexpectedly: {e}"));
        assert!(
            report.has_errors(),
            "true cyclic const dependency must still be rejected at jobs={jobs}"
        );
    }
}
