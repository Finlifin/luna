//! Proposal 0019 Stages C & D End-to-End Acceptance Tests for Stage-0 (`luna`).
//!
//! Covers:
//! - Stage C:
//!   - Umbrella multi-target selection (`--bin`, `--example`, default targets)
//!   - Strict `dev_dependencies` isolation (primary package tests/examples ONLY, never transitive)
//!   - Optional edge activation driven by package features
//!   - Conflicting-path & conflicting-feature diagnostics reporting both paths
//!   - Lockfile v1 preservation, explicit v1 -> v2 migration with concrete diffs,
//!     `luna.lock` v2 resolution verification (mutable local edits vs manifest/edge/immutable drift),
//!     combinable `--locked` + `--offline` enforcement, and `DistributionSnapshot` integrity checks
//!   - Versioned `project_query_v1` JSON schema verified against synthetic umbrellas AND real
//!     repository packages (`packages/silver_window`, `demos/silver/calculator`)
//! - Stage D:
//!   - Static DAG validation: exact cycle paths (`a -> b -> c -> a`), missing upstream producers,
//!     duplicate declared output paths, sandbox escape rejections (`..`, absolute, drive, NUL, empty)
//!   - Pre-parse generated `.fl` module compiled & executed natively by Stage-0 frontend, PLUS
//!     invalid generated `.fl` producing genuine frontend type diagnostics with producer provenance
//!   - Pre-parse macro preparation automatic scheduling AND static preparation cycle rejection
//!   - Full Silver Calculator acceptance workflow (Proposal 0019 §8):
//!     (a) real `cc -shared` native library + real Stage-0 Flurry app concurrent build & staging,
//!     (b) editing Flurry `.fl` reuses cached native `.so`,
//!     (c) editing native `.h`/`.c` rebuilds `.so` & refreshes staging while reusing Flurry app,
//!     (d) introducing native build error invalidates stale artifacts & blocks launch (zero stale fallback)

#[path = "common/scratch.rs"]
mod scratch;

use anar::json::JsonValue;
use luna::pkg::lockfile::{
    AnyLockfile, DistributionSnapshot, LOCK_VERSION, LOCK_VERSION_V2, LockDriftV2, LockPolicy,
    LockSourceKind, LockedEdge, LockedPackageV2, LockfileV2, MigrationDiff, SnapshotDrift,
    ToolRequirement, create_distribution_snapshot, generate, generate_v2, migrate_v1_to_v2,
    read_any_lockfile, verify_distribution_snapshot, verify_lockfile, verify_lockfile_v2,
};
use luna::pkg::manifest::TargetSelection;
use luna::pkg::ops::{
    LockPolicyOptions, PROJECT_QUERY_SCHEMA_VERSION, ProjectQueryOptions, execute_project_tasks,
    query_project_v1, run_lock_with_policy,
};
use luna::pkg::task_runner::{
    SilverPlanConfig, TaskAction, TaskDag, TaskExecutionConfig, TaskKind, TaskSpec, TaskStatus,
    TaskValidationError, build_silver_task_dag, execute_task_dag, host_target_triple,
    validate_sandbox_relative_path, verify_staged_launch_ready,
};
use scratch::TempDir;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("workspace root two levels above compiler/luna")
        .to_path_buf()
}

fn sysroot_dir() -> PathBuf {
    repo_root().join("library")
}

// =========================================================================
// STAGE C: Project Resolution, Isolation, Optional Edges, Conflicts, Lock v2
// =========================================================================

#[test]
fn stage_c_umbrella_targets_dev_isolation_optional_edges_and_project_query_v1() {
    let dir = TempDir::new("p19_stage_c_resolution");
    let root: &Path = dir.as_ref();

    // Umbrella with: core, app (multiple bins + example + optional dep + dev dep),
    // opt_accel (optional), app_dev (primary dev dep), core_dev (transitive dev dep — must NOT leak!).
    for sub in [
        "core/src",
        "app/src/bin",
        "app/examples",
        "opt_accel/src",
        "app_dev/src",
        "core_dev/src",
    ] {
        fs::create_dir_all(root.join(sub)).unwrap();
    }

    fs::write(
        root.join("umbrella.fl"),
        r#"
pub const UMBRELLA = {
    name: "p19_umbrella",
    members: ["core", "app", "opt_accel", "app_dev", "core_dev"],
    default_members: ["app"],
    dependencies: {
        core: { path: "core", version: "^0.1.0" },
    },
}
"#,
    )
    .unwrap();

    fs::write(
        root.join("core_dev/package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "demo",
    name: "core_dev",
    version: "0.1.0",
    dependencies: {},
}
"#,
    )
    .unwrap();
    fs::write(
        root.join("core_dev/src/lib.fl"),
        "pub fn helper() -> bool { true }\n",
    )
    .unwrap();

    fs::write(
        root.join("app_dev/package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "demo",
    name: "app_dev",
    version: "0.1.0",
    dependencies: {},
}
"#,
    )
    .unwrap();
    fs::write(
        root.join("app_dev/src/lib.fl"),
        "pub fn harness() -> bool { true }\n",
    )
    .unwrap();

    fs::write(
        root.join("opt_accel/package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "demo",
    name: "opt_accel",
    version: "0.2.0",
    dependencies: {},
}
"#,
    )
    .unwrap();
    fs::write(
        root.join("opt_accel/src/lib.fl"),
        "pub fn fast_op() -> bool { true }\n",
    )
    .unwrap();

    fs::write(
        root.join("core/package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "demo",
    name: "core",
    version: "0.1.0",
    dependencies: {},
    dev_dependencies: {
        core_dev: { path: "../core_dev", version: "^0.1.0" },
    },
}
"#,
    )
    .unwrap();
    fs::write(
        root.join("core/src/lib.fl"),
        "pub fn base() -> bool { true }\n",
    )
    .unwrap();

    fs::write(
        root.join("app/package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "demo",
    name: "app",
    version: "0.3.0",
    entry: "src/lib.fl",
    bins: {
        cli: "src/bin/cli.fl",
        daemon: "src/bin/daemon.fl",
    },
    examples: {
        demo_ex: "examples/demo_ex.fl",
    },
    features: {
        fast: ["dep:opt_accel"],
    },
    dependencies: {
        core: { workspace: true },
        opt_accel: { path: "../opt_accel", version: "^0.2.0", optional: true },
    },
    dev_dependencies: {
        app_dev: { path: "../app_dev", version: "^0.1.0" },
    },
}
"#,
    )
    .unwrap();
    fs::write(
        root.join("app/src/lib.fl"),
        "pub fn lib_ok() -> bool { true }\n",
    )
    .unwrap();
    fs::write(
        root.join("app/src/bin/cli.fl"),
        "pub fn main() -> i32 { 0i32 }\n",
    )
    .unwrap();
    fs::write(
        root.join("app/src/bin/daemon.fl"),
        "pub fn main() -> i32 { 0i32 }\n",
    )
    .unwrap();
    fs::write(
        root.join("app/examples/demo_ex.fl"),
        "pub fn main() -> i32 { 0i32 }\n",
    )
    .unwrap();

    // 1. Multi-target selection: `--bin cli` with NO dev deps and NO optional features.
    let mut opts_cli = ProjectQueryOptions::new(root);
    opts_cli.member = Some("app".into());
    opts_cli.target = TargetSelection::Bin("cli".into());
    opts_cli.include_dev_dependencies = false;

    let res_cli = query_project_v1(&opts_cli).expect("query cli target");
    assert_eq!(res_cli.schema_version, PROJECT_QUERY_SCHEMA_VERSION);
    assert!(res_cli.is_umbrella);
    assert_eq!(res_cli.selected_member, "app");
    assert_eq!(res_cli.selected_target_kind, "bin");
    assert_eq!(res_cli.selected_target_name, "cli");
    assert!(res_cli.selected_entry.ends_with("src/bin/cli.fl"));

    let pkg_names_cli: Vec<&str> = res_cli.packages.iter().map(|p| p.name.as_str()).collect();
    assert!(pkg_names_cli.contains(&"app"));
    assert!(pkg_names_cli.contains(&"core"));
    assert!(
        !pkg_names_cli.contains(&"opt_accel"),
        "inactive optional dep must not enter active closure: {pkg_names_cli:?}"
    );
    assert!(
        !pkg_names_cli.contains(&"app_dev"),
        "dev_dependencies must be skipped for non-test binary target: {pkg_names_cli:?}"
    );
    assert!(
        !pkg_names_cli.contains(&"core_dev"),
        "transitive dev_dependencies must NEVER leak: {pkg_names_cli:?}"
    );

    // Check JSON schema & explicit activation statuses.
    let json_cli =
        JsonValue::parse(&res_cli.to_json_string()).expect("valid project_query_v1 JSON");
    assert_eq!(json_cli.get_u32("schema_version"), Some(1));
    assert_eq!(json_cli.get_str("query_kind"), Some("project_query_v1"));
    assert_eq!(
        json_cli
            .get("selection")
            .and_then(|s| s.get_str("target_name")),
        Some("cli")
    );
    assert!(
        json_cli
            .get("invalidation_summary")
            .and_then(|s| s.get_str("fingerprint_sha256"))
            .is_some_and(|fp| fp.starts_with("sha256:"))
    );

    // Check app's dep records: opt_accel is inactive_optional, app_dev is primary_dev_skipped.
    let app_pkg = res_cli.packages.iter().find(|p| p.name == "app").unwrap();
    let opt_dep = app_pkg
        .dependencies
        .iter()
        .find(|d| d.alias == "opt_accel")
        .unwrap();
    assert!(!opt_dep.activated);
    assert_eq!(opt_dep.activation.status_str(), "inactive_optional");
    let app_dev_dep = app_pkg
        .dependencies
        .iter()
        .find(|d| d.alias == "app_dev")
        .unwrap();
    assert!(!app_dev_dep.activated);
    assert_eq!(app_dev_dep.activation.status_str(), "primary_dev_skipped");

    // Check core's dep records: core_dev is transitive_dev_isolated.
    let core_pkg = res_cli.packages.iter().find(|p| p.name == "core").unwrap();
    let core_dev_dep = core_pkg
        .dependencies
        .iter()
        .find(|d| d.alias == "core_dev")
        .unwrap();
    assert!(!core_dev_dep.activated);
    assert_eq!(
        core_dev_dep.activation.status_str(),
        "transitive_dev_isolated"
    );

    // 2. Select `--bin daemon` + enable feature `fast` -> activates `opt_accel`!
    let mut opts_daemon = ProjectQueryOptions::new(root);
    opts_daemon.member = Some("app".into());
    opts_daemon.target = TargetSelection::Bin("daemon".into());
    opts_daemon.enabled_features = vec!["fast".into()];
    let res_daemon = query_project_v1(&opts_daemon).expect("query daemon target");
    assert!(res_daemon.selected_entry.ends_with("src/bin/daemon.fl"));
    assert!(res_daemon.packages.iter().any(|p| p.name == "opt_accel"));
    let app_daemon = res_daemon
        .packages
        .iter()
        .find(|p| p.name == "app")
        .unwrap();
    let opt_dep_active = app_daemon
        .dependencies
        .iter()
        .find(|d| d.alias == "opt_accel")
        .unwrap();
    assert!(opt_dep_active.activated);
    assert_eq!(opt_dep_active.activation.status_str(), "active_optional");
    assert!(opt_dep_active.activation.reason().contains("fast"));

    // 3. Select `--example demo_ex` -> activates PRIMARY `app_dev`, STILL isolates transitive `core_dev`!
    let mut opts_ex = ProjectQueryOptions::new(root);
    opts_ex.member = Some("app".into());
    opts_ex.target = TargetSelection::Example("demo_ex".into());
    let res_ex = query_project_v1(&opts_ex).expect("query example target");
    assert!(res_ex.selected_entry.ends_with("examples/demo_ex.fl"));
    assert!(res_ex.include_dev_dependencies);
    let pkg_names_ex: Vec<&str> = res_ex.packages.iter().map(|p| p.name.as_str()).collect();
    assert!(
        pkg_names_ex.contains(&"app_dev"),
        "primary dev_dependency must activate for example target: {pkg_names_ex:?}"
    );
    assert!(
        !pkg_names_ex.contains(&"core_dev"),
        "transitive dev_dependency MUST stay isolated even when primary dev deps are active: {pkg_names_ex:?}"
    );
}

#[test]
fn stage_c_conflicting_paths_diagnostic_reports_both_chains() {
    let dir = TempDir::new("p19_stage_c_conflicts");
    let root: &Path = dir.as_ref();
    for sub in [
        "app/src",
        "left/src",
        "right/src",
        "shared_v1/src",
        "shared_v2/src",
    ] {
        fs::create_dir_all(root.join(sub)).unwrap();
    }

    fs::write(
        root.join("shared_v1/package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "demo",
    name: "shared",
    version: "1.0.0",
    dependencies: {},
}
"#,
    )
    .unwrap();
    fs::write(
        root.join("shared_v1/src/lib.fl"),
        "pub fn v() -> i32 { 1i32 }\n",
    )
    .unwrap();

    fs::write(
        root.join("shared_v2/package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "demo",
    name: "shared",
    version: "2.0.0",
    dependencies: {},
}
"#,
    )
    .unwrap();
    fs::write(
        root.join("shared_v2/src/lib.fl"),
        "pub fn v() -> i32 { 2i32 }\n",
    )
    .unwrap();

    fs::write(
        root.join("left/package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "demo",
    name: "left",
    version: "0.1.0",
    dependencies: {
        shared: { path: "../shared_v1", version: "^1.0.0" },
    },
}
"#,
    )
    .unwrap();
    fs::write(root.join("left/src/lib.fl"), "pub fn l() -> i32 { 1i32 }\n").unwrap();

    fs::write(
        root.join("right/package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "demo",
    name: "right",
    version: "0.1.0",
    dependencies: {
        shared: { path: "../shared_v2", version: "^2.0.0" },
    },
}
"#,
    )
    .unwrap();
    fs::write(
        root.join("right/src/lib.fl"),
        "pub fn r() -> i32 { 2i32 }\n",
    )
    .unwrap();

    fs::write(
        root.join("app/package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "demo",
    name: "app",
    version: "0.1.0",
    dependencies: {
        left: { path: "../left" },
        right: { path: "../right" },
    },
}
"#,
    )
    .unwrap();
    fs::write(
        root.join("app/src/main.fl"),
        "pub fn main() -> i32 { 0i32 }\n",
    )
    .unwrap();

    // Non-strict query surfaces structured conflict record naming both paths.
    let opts = ProjectQueryOptions::new(root.join("app"));
    let res = query_project_v1(&opts).expect("non-strict query captures conflicts");
    assert_eq!(
        res.conflicts.len(),
        1,
        "expected 1 path conflict: {:?}",
        res.conflicts
    );
    let c = &res.conflicts[0];
    assert_eq!(c.kind, "conflicting_path");
    assert_eq!(c.package, "shared");
    assert!(
        c.message.contains("left") && c.message.contains("right"),
        "{}",
        c.message
    );
    assert!(
        c.message.contains("shared_v1") && c.message.contains("shared_v2"),
        "{}",
        c.message
    );

    // Strict mode rejects resolution with both conflicting paths in the error.
    let mut strict_opts = ProjectQueryOptions::new(root.join("app"));
    strict_opts.strict_conflicts = true;
    let err = query_project_v1(&strict_opts).unwrap_err();
    assert!(
        err.contains("conflicting paths for package 'shared'")
            && err.contains("shared_v1")
            && err.contains("shared_v2"),
        "expected conflicting-path error, got:\n{err}"
    );
}

#[test]
fn stage_c_lockfile_v1_v2_migration_locked_offline_and_distribution_snapshot() {
    let dir = TempDir::new("p19_stage_c_lock");
    let root: &Path = dir.as_ref();
    fs::create_dir_all(root.join("lib_x/src")).unwrap();
    fs::create_dir_all(root.join("app_y/src")).unwrap();

    fs::write(
        root.join("umbrella.fl"),
        r#"
pub const UMBRELLA = {
    name: "lock_p19",
    members: ["lib_x", "app_y"],
    dependencies: {},
}
"#,
    )
    .unwrap();
    fs::write(
        root.join("lib_x/package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "demo",
    name: "lib_x",
    version: "0.1.0",
    dependencies: {},
}
"#,
    )
    .unwrap();
    fs::write(
        root.join("lib_x/src/lib.fl"),
        "pub fn x() -> i32 { 1i32 }\n",
    )
    .unwrap();
    fs::write(
        root.join("app_y/package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "demo",
    name: "app_y",
    version: "0.2.0",
    dependencies: {
        lib_x: { path: "../lib_x", version: "^0.1.0" },
    },
}
"#,
    )
    .unwrap();
    fs::write(
        root.join("app_y/src/main.fl"),
        "pub fn main() -> i32 { 0i32 }\n",
    )
    .unwrap();

    // 1. Lockfile v1 preservation: v1 catches local source edits via checksum!
    let (lock_path, v1) = generate(root).unwrap();
    assert_eq!(v1.lock_version, LOCK_VERSION);
    v1.write(&lock_path).unwrap();
    assert!(verify_lockfile(root).is_ok());

    fs::write(
        root.join("lib_x/src/lib.fl"),
        "pub fn x() -> i32 { 2i32 }\n",
    )
    .unwrap();
    let v1_drift = verify_lockfile(root).unwrap_err();
    assert!(v1_drift.contains("checksum mismatch"), "{v1_drift}");
    // Restore original source before migration.
    fs::write(
        root.join("lib_x/src/lib.fl"),
        "pub fn x() -> i32 { 1i32 }\n",
    )
    .unwrap();
    assert!(verify_lockfile(root).is_ok());

    // 2. Explicit v1 -> v2 migration shows concrete resolution diffs.
    let (v2, diffs) = migrate_v1_to_v2(&v1, root).unwrap();
    assert_eq!(v2.lock_version, LOCK_VERSION_V2);
    assert!(
        diffs
            .iter()
            .any(|d| matches!(d, MigrationDiff::VersionUpgraded { from: 1, to: 2 }))
    );
    assert!(diffs.iter().any(|d| matches!(
        d,
        MigrationDiff::SourceClassified {
            name,
            source_kind: LockSourceKind::WorkspaceMember,
            ..
        } if name == "lib_x"
    )));
    assert!(diffs.iter().any(|d| matches!(
        d,
        MigrationDiff::LocalChecksumMovedToBuildCache { name, .. } if name == "lib_x"
    )));

    // Refusing migration write when `--locked` is active!
    let blocked_migrate = run_lock_with_policy(&LockPolicyOptions {
        path: Some(root.to_path_buf()),
        check: false,
        version: LOCK_VERSION_V2,
        migrate_v1_to_v2: true,
        policy: LockPolicy::new(true, true),
    });
    assert!(
        blocked_migrate.is_err() && blocked_migrate.unwrap_err().contains("--locked"),
        "migration write must be blocked under --locked"
    );

    // Performing explicit migration without `--locked` succeeds and writes v2.
    let mig_report = run_lock_with_policy(&LockPolicyOptions {
        path: Some(root.to_path_buf()),
        check: false,
        version: LOCK_VERSION_V2,
        migrate_v1_to_v2: true,
        policy: LockPolicy::new(false, true),
    })
    .unwrap();
    assert!(mig_report.contains("v1 -> v2"), "{mig_report}");
    assert!(matches!(
        read_any_lockfile(&lock_path).unwrap(),
        AnyLockfile::V2(_)
    ));

    // 3. Routine local `.fl` source edit does NOT fail lockfile v2 verification!
    fs::write(
        root.join("lib_x/src/lib.fl"),
        "pub fn x() -> i32 { 99i32 }\n",
    )
    .unwrap();
    assert!(verify_lockfile_v2(root).is_ok());

    // Combined `--locked --offline` check succeeds on valid local v2 lockfile!
    let check_msg = run_lock_with_policy(&LockPolicyOptions {
        path: Some(root.to_path_buf()),
        check: true,
        version: LOCK_VERSION_V2,
        migrate_v1_to_v2: false,
        policy: LockPolicy::new(true, true),
    })
    .unwrap();
    assert!(check_msg.contains("(v2)"), "{check_msg}");

    // 4. DistributionSnapshot freezes local sources + tools and catches ANY edit!
    let tools = vec![
        ToolRequirement {
            name: "luna".into(),
            version_stamp: "0.1.0-stage0".into(),
            required: true,
        },
        ToolRequirement {
            name: "cc".into(),
            version_stamp: "cc-c11".into(),
            required: true,
        },
    ];
    let snap = create_distribution_snapshot(root, tools.clone()).unwrap();
    let snap_path = root.join("dist.snapshot.json");
    snap.write(&snap_path).unwrap();
    let loaded_snap = DistributionSnapshot::read(&snap_path).unwrap();
    assert_eq!(loaded_snap, snap);
    assert!(verify_distribution_snapshot(root, &loaded_snap, &tools).is_ok());

    // Mutate local source -> caught by DistributionSnapshot!
    fs::write(
        root.join("lib_x/src/lib.fl"),
        "pub fn x() -> i32 { 100i32 }\n",
    )
    .unwrap();
    let snap_drifts = verify_distribution_snapshot(root, &loaded_snap, &tools).unwrap_err();
    assert!(
        snap_drifts.iter().any(|d| matches!(
            d,
            SnapshotDrift::FileDigestMismatch { package, file, .. }
                if package == "lib_x" && file == "src/lib.fl"
        )),
        "expected FileDigestMismatch, got {snap_drifts:?}"
    );
    // Tool mismatch -> caught by DistributionSnapshot!
    let wrong_tools = vec![ToolRequirement {
        name: "luna".into(),
        version_stamp: "0.1.0-stage0".into(),
        required: true,
    }];
    let tool_drifts = verify_distribution_snapshot(root, &loaded_snap, &wrong_tools).unwrap_err();
    assert!(
        tool_drifts.iter().any(
            |d| matches!(d, SnapshotDrift::ToolRequirementMismatch { tool, .. } if tool == "cc")
        ),
        "expected missing required tool 'cc', got {tool_drifts:?}"
    );

    // 5. Immutable external source in v2: digest mismatch & `--offline` enforcement!
    let imm_pkg = LockedPackageV2 {
        name: "ext_crypto".into(),
        namespace: "org.ext".into(),
        version: "1.4.2".into(),
        source_kind: LockSourceKind::LockedImmutable,
        origin: "https://registry.flurry.example/ext_crypto-1.4.2.tar.zst".into(),
        entry: "src/lib.fl".into(),
        immutable_digest: Some("sha256:aaaa1111".into()),
        edges: vec![LockedEdge {
            alias: "std".into(),
            target_name: "std".into(),
            target_version: "sysroot".into(),
            target_source_kind: LockSourceKind::Sysroot,
            target_origin: "sysroot:std".into(),
            optional: false,
            activated: true,
        }],
        dev_edges: Vec::new(),
    };
    let mut tampered = imm_pkg.clone();
    tampered.immutable_digest = Some("sha256:bbbb2222".into());
    let l_expected = LockfileV2 {
        lock_version: LOCK_VERSION_V2,
        packages: vec![imm_pkg.clone()],
    };
    let l_tampered = LockfileV2 {
        lock_version: LOCK_VERSION_V2,
        packages: vec![tampered],
    };
    let imm_drifts = l_tampered.verify(&l_expected).unwrap_err();
    assert!(
        imm_drifts
            .iter()
            .any(|d| matches!(d, LockDriftV2::ImmutableDigestMismatch { name, .. } if name == "ext_crypto")),
        "expected ImmutableDigestMismatch, got {imm_drifts:?}"
    );

    // Write v2 lockfile containing uncached immutable source -> `--offline` refuses network fetch!
    let mut with_imm = generate_v2(root).unwrap().1;
    with_imm.packages.push(imm_pkg);
    with_imm.write(&lock_path).unwrap();
    let offline_err = LockPolicy::new(false, true)
        .verify_workspace_with_cache(root, |_, _| false)
        .unwrap_err();
    assert!(
        offline_err.contains("--offline") && offline_err.contains("registry.flurry.example"),
        "expected offline refusal, got: {offline_err}"
    );
    // When cached locally, `--offline` succeeds!
    assert!(
        LockPolicy::new(false, true)
            .verify_workspace_with_cache(root, |orig, digest| {
                orig.contains("ext_crypto") && digest == "sha256:aaaa1111"
            })
            .is_ok()
    );
    // Restore clean v2 lockfile and verify manifest version edit IS caught by v2!
    let (_, clean_v2) = generate_v2(root).unwrap();
    clean_v2.write(&lock_path).unwrap();
    fs::write(
        root.join("lib_x/package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "demo",
    name: "lib_x",
    version: "0.1.9",
    dependencies: {},
}
"#,
    )
    .unwrap();
    let ver_drift = verify_lockfile_v2(root).unwrap_err();
    assert!(
        ver_drift.contains("version drift") && ver_drift.contains("edges changed"),
        "{ver_drift}"
    );
    // Verify `--locked` forbids rewriting the drifted lockfile!
    let locked_write_err = run_lock_with_policy(&LockPolicyOptions {
        path: Some(root.to_path_buf()),
        check: false,
        version: LOCK_VERSION_V2,
        migrate_v1_to_v2: false,
        policy: LockPolicy::new(true, false),
    })
    .unwrap_err();
    assert!(locked_write_err.contains("--locked"), "{locked_write_err}");
}

#[test]
fn stage_c_real_repo_silver_window_and_calculator_pass_project_query_v1() {
    let repo = repo_root();

    // 1. Real `packages/silver_window` inside the `packages/` umbrella.
    let sw_opts = ProjectQueryOptions::new(repo.join("packages/silver_window"));
    let sw_res = query_project_v1(&sw_opts).expect("query real packages/silver_window");
    assert_eq!(sw_res.selected_member, "silver_window");
    assert!(sw_res.is_umbrella);
    assert!(sw_res.packages.iter().any(|p| p.name == "silver_window"));
    assert!(sw_res.packages.iter().any(|p| p.name == "silver_layout"));
    let sw_json = JsonValue::parse(&sw_res.to_json_string()).expect("valid JSON");
    assert_eq!(sw_json.get_u32("schema_version"), Some(1));

    // 2. Real `demos/silver/calculator` with its full Silver dependency graph.
    let calc_opts = ProjectQueryOptions::new(repo.join("demos/silver/calculator"));
    let calc_res = query_project_v1(&calc_opts).expect("query real demos/silver/calculator");
    assert_eq!(calc_res.selected_member, "calculator");
    assert!(calc_res.packages.iter().any(|p| p.name == "calculator"));
    assert!(calc_res.packages.iter().any(|p| p.name == "silver_gui"));
    assert!(calc_res.packages.iter().any(|p| p.name == "silver_desktop"));
    assert!(calc_res.packages.iter().any(|p| p.name == "silver_window"));
    assert!(
        calc_res.conflicts.is_empty(),
        "unexpected conflicts: {:?}",
        calc_res.conflicts
    );
    let calc_json = JsonValue::parse(&calc_res.to_json_string()).expect("valid JSON");
    assert_eq!(calc_json.get_str("query_kind"), Some("project_query_v1"));
}

// =========================================================================
// STAGE D: Task DAG Validation, Generated Sources, Pre-parse Macros, Silver
// =========================================================================

#[test]
fn stage_d_static_validation_cycles_duplicates_and_sandbox_containment() {
    // 1. 3-node cycle with exact directed path `a -> b -> c -> a`.
    let mut cycle_dag = TaskDag::empty();
    cycle_dag
        .add_task(
            TaskSpec::new(
                "a",
                TaskKind::CustomScript("a".into()),
                "p",
                TaskAction::None,
            )
            .with_depends_on(["b"]),
        )
        .add_task(
            TaskSpec::new(
                "b",
                TaskKind::CustomScript("b".into()),
                "p",
                TaskAction::None,
            )
            .with_depends_on(["c"]),
        )
        .add_task(
            TaskSpec::new(
                "c",
                TaskKind::CustomScript("c".into()),
                "p",
                TaskAction::None,
            )
            .with_depends_on(["a"]),
        );
    assert_eq!(
        cycle_dag.validate().unwrap_err(),
        TaskValidationError::CyclicDependency {
            cycle: vec!["a".into(), "b".into(), "c".into(), "a".into()]
        }
    );

    // 2. Missing upstream producer.
    let mut missing_dag = TaskDag::empty();
    missing_dag.add_task(
        TaskSpec::new("consumer", TaskKind::LinkArtifact, "p", TaskAction::None)
            .with_depends_on(["nonexistent_producer"]),
    );
    assert_eq!(
        missing_dag.validate().unwrap_err(),
        TaskValidationError::MissingUpstream {
            task: "consumer".into(),
            upstream: "nonexistent_producer".into(),
        }
    );

    // 3. Duplicate declared output paths across two tasks.
    let mut dup_dag = TaskDag::empty();
    dup_dag
        .add_task(TaskSpec::new(
            "gen_a",
            TaskKind::GenerateSource,
            "app",
            TaskAction::GenerateSource {
                module_path: vec!["a".into()],
                out_path: "gen/shared.fl".into(),
                content: "pub const A: i32 = 1i32;\n".into(),
            },
        ))
        .add_task(TaskSpec::new(
            "gen_b",
            TaskKind::GenerateSource,
            "app",
            TaskAction::GenerateSource {
                module_path: vec!["b".into()],
                out_path: "gen/shared.fl".into(),
                content: "pub const B: i32 = 2i32;\n".into(),
            },
        ));
    assert!(matches!(
        dup_dag.validate().unwrap_err(),
        TaskValidationError::DuplicateOutputPath { .. }
    ));

    // 4. Sandbox escapes rejected statically before any task runs!
    for bad in [
        "",
        "gen/bad\0.fl",
        "/etc/passwd",
        "\\windows\\system32\\cmd.exe",
        "C:escape.fl",
        "../outside.fl",
        "gen/../../outside.fl",
    ] {
        assert!(
            validate_sandbox_relative_path("gen_task", bad).is_err(),
            "must reject sandbox escape '{bad:?}'"
        );
    }

    // 5. Transitive pre-parse macro preparation cycle `compile_app -> prep_macro -> helper -> compile_app`.
    let mut prep_cycle = TaskDag::empty();
    prep_cycle
        .add_task(TaskSpec::new(
            "compile_app",
            TaskKind::CompilePackage,
            "consumer_app",
            TaskAction::CompileTarget {
                manifest_or_entry: "consumer_app/package.fl".into(),
                out_path: "bin/consumer_app".into(),
                release: false,
                sysroot: None,
                include_dev: false,
                check_only: true,
            },
        ))
        .add_task(
            TaskSpec::new(
                "helper",
                TaskKind::CustomScript("helper".into()),
                "consumer_app",
                TaskAction::None,
            )
            .with_depends_on(["compile_app"]),
        )
        .add_task(
            TaskSpec::new(
                "prep_macro",
                TaskKind::PrepareMacro,
                "macro_pkg",
                TaskAction::PrepareMacro {
                    entry_path: "macro_pkg/src/lib.fl".into(),
                    consumer_package: "consumer_app".into(),
                    macro_name: "build_macro".into(),
                    produced_module_path: Some(vec!["macro_out".into()]),
                    generated_out_path: Some("gen/macro_out.fl".into()),
                    emitted_source: Some("pub const X: i32 = 1i32;\n".into()),
                },
            )
            .with_depends_on(["helper"]),
        );
    let prep_err = prep_cycle.validate().unwrap_err();
    match prep_err {
        TaskValidationError::PreparationCycle { cycle } => {
            let joined = cycle.join(" -> ");
            assert!(
                joined.contains("compile_app")
                    && joined.contains("prep_macro")
                    && joined.contains("helper"),
                "unexpected preparation cycle path: {joined}"
            );
        }
        other => panic!("expected PreparationCycle, got {other:?}"),
    }
}

#[test]
fn stage_d_generated_fl_module_valid_and_invalid_with_frontend_provenance() {
    let dir = TempDir::new("p19_stage_d_generated");
    let ws = dir.join("ws");
    let sandbox = dir.join("sandbox");
    let cache = dir.join("cache");
    fs::create_dir_all(ws.join("app/src")).unwrap();

    fs::write(
        ws.join("app/package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "demo",
    name: "gen_app",
    version: "0.1.0",
    entry: "src/main.fl",
    dependencies: {},
}
"#,
    )
    .unwrap();
    fs::write(
        ws.join("app/src/main.fl"),
        r#"
use builtin.i32;

mod gen_cfg;

pub fn main() -> i32 {
    gen_cfg.generated_code()
}
"#,
    )
    .unwrap();

    // --- Part A: Valid generated `.fl` module compiles natively & executes! ---
    let mut valid_dag = TaskDag::empty();
    valid_dag
        .add_task(TaskSpec::new(
            "gen:config",
            TaskKind::GenerateSource,
            "gen_app",
            TaskAction::GenerateSource {
                module_path: vec!["gen_cfg".into()],
                out_path: "generated/gen_cfg.fl".into(),
                content: "use builtin.i32;\npub pure fn generated_code() -> i32 { 42i32 }\n".into(),
            },
        ))
        .add_task(
            TaskSpec::new(
                "compile:gen_app",
                TaskKind::CompilePackage,
                "gen_app",
                TaskAction::CompileTarget {
                    manifest_or_entry: "app/package.fl".into(),
                    out_path: "bin/gen_app".into(),
                    release: false,
                    sysroot: Some(sysroot_dir()),
                    include_dev: false,
                    check_only: false,
                },
            )
            .with_depends_on(["gen:config"]),
        );

    let mut cfg = TaskExecutionConfig::new(ws.clone(), sandbox.clone(), cache.clone());
    cfg.sysroot = Some(sysroot_dir());
    cfg.max_workers = 4;

    let r1 = execute_task_dag(&valid_dag, &cfg).expect("valid generated DAG validates");
    assert!(r1.ok, "valid generated build failed: {:?}", r1.results);
    assert_eq!(r1.status("gen:config"), Some(TaskStatus::ExecutedOk));
    assert_eq!(r1.status("compile:gen_app"), Some(TaskStatus::ExecutedOk));
    assert!(
        r1.generated_registry
            .module_map_for_package("gen_app")
            .contains_key("gen_cfg")
    );

    // User's real `app/src/` was NOT polluted!
    assert!(!ws.join("app/src/gen_cfg.fl").exists());
    // Compiled binary runs natively and returns 42!
    let bin = sandbox.join("bin/gen_app");
    assert!(bin.is_file());
    let run_status = Command::new(&bin).status().expect("run gen_app binary");
    assert_eq!(run_status.code(), Some(42));

    // Re-running with identical inputs hits cache for both tasks!
    let r2 = execute_task_dag(&valid_dag, &cfg).unwrap();
    assert!(r2.ok);
    assert_eq!(r2.status("gen:config"), Some(TaskStatus::CacheHit));
    assert_eq!(r2.status("compile:gen_app"), Some(TaskStatus::CacheHit));

    // --- Part B: Invalid generated `.fl` module produces real frontend type diagnostic + provenance! ---
    let mut invalid_dag = TaskDag::empty();
    invalid_dag
        .add_task(TaskSpec::new(
            "gen:config",
            TaskKind::GenerateSource,
            "gen_app",
            TaskAction::GenerateSource {
                module_path: vec!["gen_cfg".into()],
                out_path: "generated/gen_cfg.fl".into(),
                content: "use builtin.{i32, str};\npub pure fn generated_code() -> i32 { \"wrong_type\" }\n"
                    .into(),
            },
        ))
        .add_task(
            TaskSpec::new(
                "compile:gen_app",
                TaskKind::CompilePackage,
                "gen_app",
                TaskAction::CompileTarget {
                    manifest_or_entry: "app/package.fl".into(),
                    out_path: "bin/gen_app".into(),
                    release: false,
                    sysroot: Some(sysroot_dir()),
                    include_dev: false,
                    check_only: true,
                },
            )
            .with_depends_on(["gen:config"]),
        );

    let r_bad = execute_task_dag(&invalid_dag, &cfg).expect("DAG itself is valid");
    assert!(
        !r_bad.ok,
        "invalid generated Flurry code MUST fail compilation"
    );
    assert_eq!(r_bad.status("gen:config"), Some(TaskStatus::ExecutedOk));
    assert_eq!(r_bad.status("compile:gen_app"), Some(TaskStatus::Failed));
    let compile_diags = r_bad
        .result("compile:gen_app")
        .unwrap()
        .diagnostics
        .join("\n");
    assert!(
        compile_diags.contains("producer_task='gen:config'")
            && compile_diags.contains("module='gen_cfg'")
            && compile_diags.contains("generated/gen_cfg.fl"),
        "expected generated provenance in frontend diagnostic, got:\n{compile_diags}"
    );
    // Stale binary from Part A MUST have been invalidated when compilation failed!
    assert!(
        !sandbox.join("bin/gen_app").exists(),
        "stale compiled binary must be removed on compile failure"
    );
}

#[test]
fn stage_d_preparse_macro_preparation_auto_orders_ahead_of_consumer_and_builds() {
    let dir = TempDir::new("p19_stage_d_macro");
    let ws = dir.join("ws");
    let sandbox = dir.join("sandbox");
    let cache = dir.join("cache");
    fs::create_dir_all(ws.join("macro_pkg/src")).unwrap();
    fs::create_dir_all(ws.join("consumer/src")).unwrap();

    fs::write(
        ws.join("macro_pkg/src/lib.fl"),
        "use builtin.i32;\npub pure fn macro_magic() -> i32 { 21i32 }\n",
    )
    .unwrap();
    fs::write(
        ws.join("consumer/package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "demo",
    name: "macro_consumer",
    version: "0.1.0",
    entry: "src/main.fl",
    dependencies: {},
}
"#,
    )
    .unwrap();
    fs::write(
        ws.join("consumer/src/main.fl"),
        r#"
use builtin.i32;

mod prepared_macros;

pub fn main() -> i32 {
    prepared_macros.macro_magic()
}
"#,
    )
    .unwrap();

    // Notice: `compile:consumer` does NOT declare an explicit `depends_on: ["prep:macro"]`!
    // The scheduler MUST automatically order `prep:macro` ahead of `compile:consumer` because
    // `PrepareMacro.consumer_package == "macro_consumer"`.
    let mut dag = TaskDag::empty();
    dag.add_task(TaskSpec::new(
        "compile:consumer",
        TaskKind::CompilePackage,
        "macro_consumer",
        TaskAction::CompileTarget {
            manifest_or_entry: "consumer/package.fl".into(),
            out_path: "bin/consumer".into(),
            release: false,
            sysroot: Some(sysroot_dir()),
            include_dev: false,
            check_only: false,
        },
    ))
    .add_task(TaskSpec::new(
        "prep:macro",
        TaskKind::PrepareMacro,
        "macro_pkg",
        TaskAction::PrepareMacro {
            entry_path: "macro_pkg/src/lib.fl".into(),
            consumer_package: "macro_consumer".into(),
            macro_name: "magic_macro".into(),
            produced_module_path: Some(vec!["prepared_macros".into()]),
            generated_out_path: Some("generated/prepared_macros.fl".into()),
            emitted_source: None,
        },
    ));

    let order = dag.validate().expect("valid macro DAG");
    let prep_pos = order
        .iter()
        .position(|id| id.as_str() == "prep:macro")
        .unwrap();
    let comp_pos = order
        .iter()
        .position(|id| id.as_str() == "compile:consumer")
        .unwrap();
    assert!(
        prep_pos < comp_pos,
        "PrepareMacro must be scheduled strictly ahead of consumer compilation: {order:?}"
    );

    let mut cfg = TaskExecutionConfig::new(ws, sandbox.clone(), cache);
    cfg.sysroot = Some(sysroot_dir());
    let report = execute_task_dag(&dag, &cfg).unwrap();
    assert!(report.ok, "macro build failed: {:?}", report.results);
    let run_status = Command::new(sandbox.join("bin/consumer"))
        .status()
        .expect("run consumer binary");
    assert_eq!(run_status.code(), Some(21));
}

#[test]
fn stage_d_silver_calculator_build_reuse_native_rebuild_and_failure_propagation() {
    let dir = TempDir::new("p19_stage_d_silver");
    let ws = dir.join("ws");
    let sandbox = dir.join("sandbox");
    let cache = dir.join("cache");
    fs::create_dir_all(ws.join("packages/silver_window/native")).unwrap();
    fs::create_dir_all(ws.join("packages/silver_window/src")).unwrap();
    fs::create_dir_all(ws.join("demos/silver/calculator/src")).unwrap();

    // Workspace umbrella + lockfile v2 so we also exercise `execute_project_tasks` under `--locked --offline`!
    fs::write(
        ws.join("umbrella.fl"),
        r#"
pub const UMBRELLA = {
    name: "silver_sandbox",
    members: ["packages/silver_window", "demos/silver/calculator"],
    dependencies: {},
}
"#,
    )
    .unwrap();
    fs::write(
        ws.join("packages/silver_window/package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "lang.flurry.packages",
    name: "silver_window",
    version: "0.1.0",
    entry: "src/lib.fl",
    dependencies: {},
}
"#,
    )
    .unwrap();
    fs::write(
        ws.join("packages/silver_window/src/lib.fl"),
        "use builtin.i32;\npub pure fn window_api_version() -> i32 { 1i32 }\n",
    )
    .unwrap();

    // Real C header + source compiled with `cc -std=c11 -O2 -fPIC -shared` into `libsilver_window.so`.
    fs::write(
        ws.join("packages/silver_window/native/window.h"),
        "#ifndef SILVER_WINDOW_H\n#define SILVER_WINDOW_H\n#define SILVER_NATIVE_REV 1\nint silver_native_rev(void);\n#endif\n",
    )
    .unwrap();
    fs::write(
        ws.join("packages/silver_window/native/window.c"),
        "#include \"window.h\"\nint silver_native_rev(void) { return SILVER_NATIVE_REV; }\n",
    )
    .unwrap();

    fs::write(
        ws.join("demos/silver/calculator/package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "lang.flurry.demos",
    name: "calculator",
    version: "0.1.0",
    entry: "src/main.fl",
    dependencies: {
        silver_window: { path: "../../../packages/silver_window", version: "^0.1.0" },
    },
}
"#,
    )
    .unwrap();
    fs::write(
        ws.join("demos/silver/calculator/src/main.fl"),
        r#"
use builtin.i32;
use silver_window.window_api_version;

pub fn main() -> i32 {
    window_api_version() + 6i32
}
"#,
    )
    .unwrap();

    // Write valid luna.lock v2 so we verify task execution under `--locked --offline` too!
    let (lock_path, v2_lock) = generate_v2(&ws).unwrap();
    v2_lock.write(&lock_path).unwrap();

    let mut tool_stamps = BTreeMap::new();
    tool_stamps.insert("cc".into(), "c11-shared".into());

    let silver_cfg = SilverPlanConfig {
        native_inputs: vec![
            "packages/silver_window/native/window.c".into(),
            "packages/silver_window/native/window.h".into(),
        ],
        native_build_program: "cc".into(),
        native_build_args: vec![
            "-std=c11".into(),
            "-O2".into(),
            "-fPIC".into(),
            "-shared".into(),
            "-Ipackages/silver_window/native".into(),
            "packages/silver_window/native/window.c".into(),
            "-o".into(),
            "${SANDBOX}/native/libsilver_window.so".into(),
        ],
        native_build_cwd: None,
        native_tool_stamps: tool_stamps,
        native_lib_rel_out: "native/libsilver_window.so".into(),
        app_manifest_or_entry: "demos/silver/calculator/package.fl".into(),
        app_bin_rel_out: "build/calculator".into(),
        staging_dir_rel: "run_dir".into(),
        sysroot: Some(sysroot_dir()),
        release: false,
        target_triple: host_target_triple(),
    };
    let dag = build_silver_task_dag(&silver_cfg);

    // Project query JSON includes Silver task DAG summary!
    let mut pq_opts = ProjectQueryOptions::new(&ws);
    pq_opts.member = Some("calculator".into());
    pq_opts.task_dag = Some(dag.clone());
    pq_opts.lock_policy = LockPolicy::new(true, true);
    let pq = query_project_v1(&pq_opts).expect("silver project_query_v1");
    assert!(pq.task_summary.validation_ok);
    assert_eq!(pq.task_summary.nodes.len(), 5);

    let mut exec_cfg = TaskExecutionConfig::new(ws.clone(), sandbox.clone(), cache.clone());
    exec_cfg.sysroot = Some(sysroot_dir());
    exec_cfg.max_workers = 4;

    // (a) Cold build: native C shared library + Flurry app compile concurrently in wave 0 and stage!
    let r1 = execute_project_tasks(&ws, LockPolicy::new(true, true), &dag, &exec_cfg)
        .expect("cold Silver build");
    assert!(r1.ok, "cold Silver build failed: {:?}", r1.results);
    assert_eq!(
        r1.result("silver_window:native_build").unwrap().wave_index,
        0
    );
    assert_eq!(r1.result("calculator:compile").unwrap().wave_index, 0);
    assert_eq!(
        r1.status("silver_window:native_build"),
        Some(TaskStatus::ExecutedOk)
    );
    assert_eq!(
        r1.status("calculator:compile"),
        Some(TaskStatus::ExecutedOk)
    );
    assert_eq!(
        r1.status("calculator:stage_lib"),
        Some(TaskStatus::ExecutedOk)
    );
    assert_eq!(
        r1.status("calculator:stage_bin"),
        Some(TaskStatus::ExecutedOk)
    );
    assert_eq!(
        r1.status("calculator:stage_run_dir"),
        Some(TaskStatus::ExecutedOk)
    );

    let staged_bin = verify_staged_launch_ready(&r1, &sandbox, "run_dir").expect("launch ready");
    let lib_hash_v1 = r1.result("calculator:stage_lib").unwrap().artifacts[0]
        .content_hash_hex
        .clone();
    assert_eq!(Command::new(&staged_bin).status().unwrap().code(), Some(7));

    // (b) Edit ONLY Flurry app code -> native `.so` & `stage_lib` are CACHE HITS!
    fs::write(
        ws.join("demos/silver/calculator/src/main.fl"),
        r#"
use builtin.i32;
use silver_window.window_api_version;

pub fn main() -> i32 {
    window_api_version() + 12i32
}
"#,
    )
    .unwrap();
    let r2 = execute_project_tasks(&ws, LockPolicy::new(true, true), &dag, &exec_cfg)
        .expect("app-edit Silver build");
    assert!(r2.ok, "app-edit Silver build failed: {:?}", r2.results);
    assert_eq!(
        r2.status("silver_window:native_build"),
        Some(TaskStatus::CacheHit),
        "editing Flurry app code must reuse cached native .so!"
    );
    assert_eq!(
        r2.status("calculator:stage_lib"),
        Some(TaskStatus::CacheHit)
    );
    assert_eq!(
        r2.status("calculator:compile"),
        Some(TaskStatus::ExecutedOk)
    );
    assert_eq!(
        r2.status("calculator:stage_bin"),
        Some(TaskStatus::ExecutedOk)
    );
    assert_eq!(
        r2.status("calculator:stage_run_dir"),
        Some(TaskStatus::ExecutedOk)
    );
    let staged_bin_v2 = verify_staged_launch_ready(&r2, &sandbox, "run_dir").unwrap();
    assert_eq!(
        Command::new(&staged_bin_v2).status().unwrap().code(),
        Some(13)
    );

    // (c) Edit native header input -> native `.so` rebuilds & staging refreshes, while Flurry compile is a CACHE HIT!
    fs::write(
        ws.join("packages/silver_window/native/window.h"),
        "#ifndef SILVER_WINDOW_H\n#define SILVER_WINDOW_H\n#define SILVER_NATIVE_REV 2\nint silver_native_rev(void);\n#endif\n",
    )
    .unwrap();
    let r3 = execute_project_tasks(&ws, LockPolicy::new(true, true), &dag, &exec_cfg)
        .expect("native-edit Silver build");
    assert!(r3.ok, "native-edit Silver build failed: {:?}", r3.results);
    assert_eq!(
        r3.status("silver_window:native_build"),
        Some(TaskStatus::ExecutedOk),
        "editing native header must rebuild libsilver_window.so!"
    );
    assert_eq!(
        r3.status("calculator:stage_lib"),
        Some(TaskStatus::ExecutedOk)
    );
    assert_eq!(
        r3.status("calculator:compile"),
        Some(TaskStatus::CacheHit),
        "editing native C header must reuse cached Flurry binary!"
    );
    assert_eq!(
        r3.status("calculator:stage_bin"),
        Some(TaskStatus::CacheHit)
    );
    assert_eq!(
        r3.status("calculator:stage_run_dir"),
        Some(TaskStatus::ExecutedOk)
    );
    let lib_hash_v2 = r3.result("calculator:stage_lib").unwrap().artifacts[0]
        .content_hash_hex
        .clone();
    assert_ne!(
        lib_hash_v1, lib_hash_v2,
        "rebuilt native .so must refresh staged digest"
    );
    assert!(verify_staged_launch_ready(&r3, &sandbox, "run_dir").is_ok());

    // (d) Introduce native C build error -> fails edge, invalidates stale .so & staging receipt, BLOCKS launch!
    fs::write(
        ws.join("packages/silver_window/native/window.c"),
        "#include \"window.h\"\nint silver_native_rev(void) { SYNTAX ERROR HERE !!! }\n",
    )
    .unwrap();
    let r4 = execute_project_tasks(&ws, LockPolicy::new(true, true), &dag, &exec_cfg)
        .expect("DAG validates cleanly before execution");
    assert!(!r4.ok, "broken native C build MUST fail the DAG");
    assert_eq!(
        r4.status("silver_window:native_build"),
        Some(TaskStatus::Failed)
    );
    assert_eq!(
        r4.status("calculator:stage_lib"),
        Some(TaskStatus::BlockedByUpstream)
    );
    assert_eq!(
        r4.status("calculator:stage_run_dir"),
        Some(TaskStatus::BlockedByUpstream)
    );
    // Stale native library, staged library, AND staging receipt MUST be removed!
    assert!(
        !sandbox.join("native/libsilver_window.so").exists(),
        "stale native .so must be invalidated on failure"
    );
    assert!(
        !sandbox.join("run_dir/libsilver_window.so").exists(),
        "stale staged .so must be invalidated on failure"
    );
    assert!(
        !sandbox.join("run_dir/run.manifest.json").exists(),
        "stale staging receipt must be invalidated on failure"
    );
    // Launch gate MUST refuse launch with failed edge diagnostic!
    let launch_err = verify_staged_launch_ready(&r4, &sandbox, "run_dir").unwrap_err();
    assert!(
        launch_err.contains("launch blocked")
            && launch_err.contains("silver_window:native_build -> calculator:stage_lib"),
        "expected blocked launch diagnostic naming failed edge, got:\n{launch_err}"
    );
}

#[test]
fn stage_d_nested_generated_module_and_cache_key_env_tool_target_invalidation() {
    let dir = TempDir::new("p19_stage_d_cache_axes");
    let ws = dir.join("ws");
    let sandbox = dir.join("sandbox");
    let cache = dir.join("cache");
    fs::create_dir_all(ws.join("app/src")).unwrap();

    fs::write(
        ws.join("app/package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "demo",
    name: "nested_gen_app",
    version: "0.1.0",
    entry: "src/main.fl",
    dependencies: {},
}
"#,
    )
    .unwrap();
    fs::write(
        ws.join("app/src/main.fl"),
        r#"
use builtin.i32;

mod generated;

pub fn main() -> i32 {
    generated.build_info.magic()
}
"#,
    )
    .unwrap();

    let make_dag = |tool_ver: &str, triple: &str| {
        let mut dag = TaskDag::empty();
        dag.add_task(
            TaskSpec::new(
                "gen:nested",
                TaskKind::GenerateSource,
                "nested_gen_app",
                TaskAction::GenerateSource {
                    module_path: vec!["generated".into(), "build_info".into()],
                    out_path: "generated/build_info.fl".into(),
                    content: "use builtin.i32;\npub pure fn magic() -> i32 { 33i32 }\n".into(),
                },
            )
            .with_tracked_env(["P19_BUILD_TAG"])
            .with_tool_stamp("codegen_tool", tool_ver)
            .with_target_triple(triple),
        )
        .add_task(
            TaskSpec::new(
                "compile:nested",
                TaskKind::CompilePackage,
                "nested_gen_app",
                TaskAction::CompileTarget {
                    manifest_or_entry: "app/package.fl".into(),
                    out_path: "bin/nested_gen_app".into(),
                    release: false,
                    sysroot: Some(sysroot_dir()),
                    include_dev: false,
                    check_only: false,
                },
            )
            .with_depends_on(["gen:nested"])
            .with_target_triple(triple),
        );
        dag
    };

    let mut cfg = TaskExecutionConfig::new(ws.clone(), sandbox.clone(), cache.clone());
    cfg.sysroot = Some(sysroot_dir());
    cfg.env_overrides
        .insert("P19_BUILD_TAG".into(), "v1".into());

    // 1. Cold build with nested generated module `generated.build_info` executes natively!
    let r1 = execute_task_dag(&make_dag("1.0", "x86_64-linux"), &cfg).unwrap();
    assert!(r1.ok, "nested generated build failed: {:?}", r1.results);
    assert_eq!(r1.status("gen:nested"), Some(TaskStatus::ExecutedOk));
    assert_eq!(r1.status("compile:nested"), Some(TaskStatus::ExecutedOk));
    assert_eq!(
        Command::new(sandbox.join("bin/nested_gen_app"))
            .status()
            .unwrap()
            .code(),
        Some(33)
    );

    // 2. Identical inputs -> cache hit!
    let r2 = execute_task_dag(&make_dag("1.0", "x86_64-linux"), &cfg).unwrap();
    assert_eq!(r2.status("gen:nested"), Some(TaskStatus::CacheHit));
    assert_eq!(r2.status("compile:nested"), Some(TaskStatus::CacheHit));

    // 3. Tracked env var changes -> cache miss!
    cfg.env_overrides
        .insert("P19_BUILD_TAG".into(), "v2".into());
    let r3 = execute_task_dag(&make_dag("1.0", "x86_64-linux"), &cfg).unwrap();
    assert_eq!(r3.status("gen:nested"), Some(TaskStatus::ExecutedOk));

    // 4. Tool version stamp changes -> cache miss!
    let r4 = execute_task_dag(&make_dag("2.0", "x86_64-linux"), &cfg).unwrap();
    assert_eq!(r4.status("gen:nested"), Some(TaskStatus::ExecutedOk));

    // 5. Target ABI/triple changes -> cache miss!
    let r5 = execute_task_dag(&make_dag("2.0", "aarch64-linux"), &cfg).unwrap();
    assert_eq!(r5.status("gen:nested"), Some(TaskStatus::ExecutedOk));
}
