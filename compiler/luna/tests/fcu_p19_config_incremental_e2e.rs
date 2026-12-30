//! Proposal 0019 Stages A & B — Stage-0 End-to-End Acceptance Suite.
//!
//! Covers:
//! - Stage A:
//!   1. Exact `meta.Object` (`ValTypedRecord`) entry type preservation across literals,
//!      `pure comptime fn` returns, `EntryType`, `get`, `value`, `appended`, `replaced`,
//!      `sliced`, `concat`, and `build.package.FeatureParam` contract validation.
//!   2. Real sysroot configuration evaluation (`editor` + `layout`) using `pure comptime fn`,
//!      `build.util`, `build.package.{Package, Dependency, Source, FeatureParam}`,
//!      `build.tasks.{BuildDag, TaskSpec, TaskAction}`, `build.features`, and
//!      `build.package_metadata("layout").features.get(.glyph_cache, u32)` with native execution.
//!   3. Legacy `from_legacy_package_v1` adapter parity, no-`std` isolation during configuration,
//!      and rejections: wrong types (`"256"`, `256i32`), invalid paths, forbidden `tier`,
//!      implicit builtin deps, missing explicit deps, dependency cycles, bootstrap self-cycles,
//!      and conflicting provider parameters reporting both requesting paths.
//! - Stage B:
//!   4. Full §6.3 typesetting incremental matrix: cold -> warm identical -> `cache_size`
//!      algorithm edit (early cutoff, 100% downstream reuse) -> `extra.docs.theme` edit
//!      (100% semantic reuse) -> `256 -> 512` (selective invalidation, `unrelated` reused)
//!      -> `512 -> 256` (multi-candidate reuse of earlier `256` record) -> adding missing key
//!      and retargeting alias.
//!   5. Defining-package contextual ownership across saved constants, aliases, re-exports,
//!      cross-package calls, 1 vs 4 workers, and concurrent differently-configured builds
//!      in one process.
//!   6. Atomic publication & failure recovery: broken source or manifest never returns
//!      stale cached success, and fixing restores clean cache reuse.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use fcu::{BuildFeatureValue, BuildIntKind, BuildObservationKind};
use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{
    FcuBuildOptions, FlimgBuildContext, build_path_fcu, check_path_fcu, check_path_fcu_with_context,
};
use luna::pkg::config_eval::{
    ConfigEvalOptions, EvaluatedTaskAction, evaluate_package_manifest, evaluate_project_config,
};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn sysroot_dir() -> PathBuf {
    repo_root().join("library")
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "luna-p19-s0-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

// ── Stage A.1: Exact `Object` Entry Types & `FeatureParam` Contracts ────────

#[test]
fn p19_stage_a_typed_object_entry_types_and_feature_param_contracts_e2e() {
    let dir = TempDir::new("typed_object");
    let cache = dir.path().join("cache");
    fs::create_dir_all(&cache).unwrap();

    let src_path = dir.path().join("typed_object.fl");
    let bin_path = dir.path().join("typed_object_bin");
    write_file(
        &src_path,
        r#"
use build.package.{FeatureParam, PackageErr};

pure comptime fn cache_size(compact: bool) -> u32 {
    if compact { 64u32 } else { 256u32 }
}

pure comptime fn verify_typed_object() -> i32 {
    let features: meta.Object = {
        glyph_cache: cache_size(false),
        label: "paper",
        enabled: true,
    };

    -- 1. Exact EntryType must be `u32`, NOT `Integer` or `i32`!
    if features.EntryType(0) != u32 {
        return 1i32;
    }
    if features.EntryType(0) == Integer or features.EntryType(0) == i32 {
        return 2i32;
    }
    if features.EntryType(1) != str or features.EntryType(2) != bool {
        return 3i32;
    }

    -- 2. Typed `get` and `value` match `u32` and reject `i32` / `Integer` / `str`!
    let got_u32 = features.get(.glyph_cache, u32);
    let cap = got_u32 match {
        v? => v,
        null => return 4i32,
    };
    if cap != 256u32 {
        return 5i32;
    }
    if features.get(.glyph_cache, i32) matches _? {
        return 6i32;
    }
    if features.get(.glyph_cache, Integer) matches _? {
        return 7i32;
    }
    if features.value(0, i32) matches _? {
        return 8i32;
    }
    if not (features.value(0, u32) matches 256u32?) {
        return 9i32;
    }

    -- 3. `appended`, `replaced`, `sliced`, and `concat` preserve exact entry types!
    let with_i32 = features.appended(42i32, .key = .signed);
    if with_i32.EntryType(3) != i32 {
        return 10i32;
    }
    if with_i32.get(.signed, u32) matches _? {
        return 11i32;
    }
    if not (with_i32.get(.signed, i32) matches 42i32?) {
        return 12i32;
    }
    let replaced = with_i32.replaced(0, 512u32) match {
        o! => o,
        error _ => return 13i32,
    };
    if replaced.EntryType(0) != u32 or not (replaced.get(.glyph_cache, u32) matches 512u32?) {
        return 14i32;
    }
    if replaced.get(.glyph_cache, i32) matches _? {
        return 15i32;
    }
    let sliced = replaced.sliced(0, 1) match {
        o! => o,
        error _ => return 16i32,
    };
    if sliced.EntryType(0) != u32 {
        return 17i32;
    }
    let extra: meta.Object = { extra_u8: 7u8 };
    let joined = sliced.concat(extra);
    if joined.EntryType(0) != u32 or joined.EntryType(1) != u8 {
        return 18i32;
    }

    -- 4. `build.package.FeatureParam` passes on `256u32`, rejects `"256"` and `256i32`!
    let contract = FeatureParam.typed(
        .glyph_cache,
        u32,
        .required = true,
        .min_i64 = 64i64,
        .max_i64 = 1024i64,
    );
    contract.validate_features(features) match {
        _! => {},
        error _ => return 19i32,
    };

    let bad_str: meta.Object = { glyph_cache: "256" };
    contract.validate_features(bad_str) match {
        _! => return 20i32,
        error e => {
            if not (e matches PackageErr.InvalidFeatureValue) {
                return 21i32;
            }
        },
    };

    let bad_i32: meta.Object = { glyph_cache: 256i32 };
    contract.validate_features(bad_i32) match {
        _! => return 22i32,
        error e => {
            if not (e matches PackageErr.InvalidFeatureValue) {
                return 23i32;
            }
        },
    };

    let out_of_range: meta.Object = { glyph_cache: 32u32 };
    contract.validate_features(out_of_range) match {
        _! => return 24i32,
        error _ => {},
    };

    0i32
}

const CHECK_RES: i32 = verify_typed_object();

pub fn main() -> i32 {
    CHECK_RES
}
"#,
    );

    build_path_fcu(
        &src_path,
        &sysroot_dir(),
        &cache,
        &bin_path,
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 2,
            ..FcuBuildOptions::default()
        },
    )
    .expect("typed Object + FeatureParam test must build cleanly");

    let out = Command::new(&bin_path).output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "typed Object contract check returned non-zero: {:?}",
        out.status
    );
}

// ── Stage A.2: Real Sysroot Config Round-Trip (`editor` + `layout`) ─────────

#[test]
fn p19_stage_a_real_sysroot_config_roundtrip_editor_and_layout_e2e() {
    let dir = TempDir::new("stage_a_roundtrip");
    let cache = dir.path().join("cache");
    fs::create_dir_all(&cache).unwrap();

    // `layout` package with typed `FeatureParam`, `build.util.BuildPath`, and `build.tasks.BuildDag`.
    // Also place an incidental `src/main.fl` to prove `PackageKind.library_pkg` strictly selects `src/lib.fl`!
    write_file(
        &dir.path().join("layout/package.fl"),
        r#"
use build.package.{FeatureParam, Package, PackageId};
use build.targets.{ArtifactKind, TargetSpec};
use build.tasks.{BuildDag, TaskAction, TaskId, TaskKind, TaskSpec};
use build.util.BuildPath;

pure comptime fn make_tasks() -> BuildDag {
    var dag = BuildDag.empty();
    let tid = TaskId.new("gen_metrics") match {
        t! => t,
        error _ => return dag,
    };
    let pid = PackageId.new("layout") match {
        p! => p,
        error _ => return dag,
    };
    let out_rel = BuildPath.relative("gen/metrics.fl") match {
        p! => p.as_str(),
        error _ => "gen/metrics.fl",
    };
    let task_spec = TaskSpec.new(
        tid,
        TaskKind.generate_source,
        pid,
        TargetSpec.native_host(.host, build.target, ArtifactKind.generated_source),
        .declared_outputs = [out_rel],
        .expected_outputs = [ArtifactKind.generated_source],
        .action = TaskAction.generate_source {
            module_path: [.metrics],
            out_path: out_rel,
            content: "pub const GENERATED: u32 = 1u32;\n",
        },
    );
    dag.add_task(task_spec) match {
        _! => {},
        error _ => {},
    };
    dag
}

pub const PACKAGE = Package {
    name: "layout",
    version: "0.1.0",
    feature_params: [
        FeatureParam.typed(.glyph_cache, u32, .required = true, .min_i64 = 64i64, .max_i64 = 4096i64),
    ],
    tasks: make_tasks(),
};
"#,
    );
    write_file(
        &dir.path().join("layout/src/lib.fl"),
        r#"
pub const CAPACITY: u32 = build.features.get(.glyph_cache, u32) match {
    v? => v,
    null => 0u32,
};

pub const HAS_GLYPH_CACHE: bool = build.features.has(.glyph_cache);

pub fn layout_capacity() -> u32 {
    CAPACITY
}
"#,
    );
    // Incidental `src/main.fl` should NOT be selected for `library_pkg`!
    write_file(
        &dir.path().join("layout/src/main.fl"),
        "THIS IS NOT VALID FLURRY AND MUST NOT BE SELECTED FOR library_pkg\n",
    );

    // `editor` package with `pure comptime fn cache_size`, `PackageKind.binary_app`, `Source.path("../layout")`, `extra`.
    write_file(
        &dir.path().join("editor/package.fl"),
        r#"
use build.package.{Dependency, Package, PackageKind, Source};

pure comptime fn cache_size(compact: bool) -> u32 {
    if compact { 64u32 } else { 256u32 }
}

pub const PACKAGE = Package {
    name: "editor",
    version: "0.1.0",
    kind: PackageKind.binary_app,
    dependencies: [
        Dependency {
            alias: "layout",
            source: Source.path("../layout"),
            features: { glyph_cache: cache_size(false) },
        },
    ],
    extra: { docs: { theme: .paper } },
};
"#,
    );
    write_file(
        &dir.path().join("editor/src/main.fl"),
        r#"
const LAYOUT_CAP_FROM_META: ?u32 = build.package_metadata("layout").features.get(.glyph_cache, u32);
const LAYOUT_CAP_WRONG_TY: ?i32 = build.package_metadata("layout").features.get(.glyph_cache, i32);

pub fn main() -> i32 {
    let from_lib = layout.layout_capacity();
    let from_meta = LAYOUT_CAP_FROM_META match {
        v? => v,
        null => 0u32,
    };
    let wrong_is_null = LAYOUT_CAP_WRONG_TY match {
        _? => false,
        null => true,
    };
    if from_lib == 256u32 and from_meta == 256u32 and layout.HAS_GLYPH_CACHE and wrong_is_null {
        0i32
    } else {
        1i32
    }
}
"#,
    );

    // 1. Evaluate config directly and verify typed decoding (`features`, `extra`, `tasks`, `resolved_entry`).
    let cfg_opts = ConfigEvalOptions::new(sysroot_dir(), cache.clone());
    let proj = evaluate_project_config(&dir.path().join("editor/package.fl"), &cfg_opts)
        .expect("project configuration must evaluate cleanly");
    assert_eq!(proj.nodes.len(), 2);
    assert_eq!(proj.nodes[0].config.name, "layout");
    assert_eq!(proj.nodes[0].config.resolved_entry, "src/lib.fl");
    assert_eq!(proj.nodes[0].config.tasks.len(), 1);
    assert_eq!(proj.nodes[0].config.tasks[0].id, "gen_metrics");
    assert!(matches!(
        proj.nodes[0].config.tasks[0].action,
        EvaluatedTaskAction::GenerateSource { ref out_path, .. } if out_path == "gen/metrics.fl"
    ));
    assert_eq!(
        proj.nodes[0].accepted_features,
        vec![(
            Some("glyph_cache".to_string()),
            BuildFeatureValue::Int {
                kind: BuildIntKind::U32,
                value: 256
            }
        )]
    );
    assert_eq!(proj.nodes[1].config.name, "editor");
    assert_eq!(proj.nodes[1].config.resolved_entry, "src/main.fl");
    assert!(!proj.nodes[1].config.used_legacy_adapter);

    // 2. Build and run native executable!
    let bin_path = dir.path().join("editor_bin");
    build_path_fcu(
        &dir.path().join("editor/package.fl"),
        &sysroot_dir(),
        &cache,
        &bin_path,
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 2,
            ..FcuBuildOptions::default()
        },
    )
    .expect("editor + layout native build must succeed");

    let out = Command::new(&bin_path).output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "editor binary must observe 256u32 from both layout.layout_capacity() and build.package_metadata(\"layout\")"
    );
}

// ── Stage A.3: Legacy Adapter Parity & Negative Rejection Matrix ────────────

#[test]
fn p19_stage_a_legacy_adapter_parity_and_rejections_e2e() {
    let dir = TempDir::new("stage_a_rejections");
    let cache = dir.path().join("cache");
    fs::create_dir_all(&cache).unwrap();
    let cfg_opts = ConfigEvalOptions::new(sysroot_dir(), cache.clone());

    // 1. Legacy adapter parity: `{ ... }` vs `Package { ... }` produce equivalent config!
    write_file(
        &dir.path().join("legacy_pkg/package.fl"),
        r#"
pub const PACKAGE = {
    name: "sample",
    version: "0.2.0",
    kind: "bin",
    extra: { docs: { theme: .paper } },
};
"#,
    );
    write_file(
        &dir.path().join("typed_pkg/package.fl"),
        r#"
use build.package.{Package, PackageKind};
pub const PACKAGE = Package {
    name: "sample",
    version: "0.2.0",
    kind: PackageKind.binary_app,
    extra: { docs: { theme: .paper } },
};
"#,
    );
    let leg = evaluate_package_manifest(&dir.path().join("legacy_pkg/package.fl"), &cfg_opts)
        .expect("legacy package.fl must evaluate via from_legacy_package_v1");
    let typ = evaluate_package_manifest(&dir.path().join("typed_pkg/package.fl"), &cfg_opts)
        .expect("typed package.fl must evaluate directly");
    assert!(leg.used_legacy_adapter);
    assert!(!typ.used_legacy_adapter);
    assert_eq!(leg.name, typ.name);
    assert_eq!(leg.version, typ.version);
    assert_eq!(leg.kind, typ.kind);
    assert_eq!(leg.resolved_entry, typ.resolved_entry);
    assert_eq!(leg.extra, typ.extra);
    assert_eq!(leg.semantic_config_digest, typ.semantic_config_digest);
    assert_eq!(leg.normalized_config_digest, typ.normalized_config_digest);

    // 2. Reject `use std.*` during configuration evaluation (only 5 base packages mounted).
    write_file(
        &dir.path().join("bad_std/package.fl"),
        r#"
use std.prelude.*;
use build.package.Package;
pub const PACKAGE = Package { name: "bad_std" };
"#,
    );
    let err_std = evaluate_package_manifest(&dir.path().join("bad_std/package.fl"), &cfg_opts)
        .expect_err("`std` must not be available during configuration evaluation");
    assert!(
        err_std.contains("std") || err_std.contains("resolve"),
        "expected unresolved `std` error, got: {err_std}"
    );

    // 3. Reject wrong feature types `"256"` (str) and `256i32` (i32) against `u32` provider contract.
    write_file(
        &dir.path().join("typed_prov/package.fl"),
        r#"
use build.package.{FeatureParam, Package};
pub const PACKAGE = Package {
    name: "typed_prov",
    feature_params: [FeatureParam.typed(.glyph_cache, u32, .required = true)],
};
"#,
    );
    write_file(
        &dir.path().join("typed_prov/src/lib.fl"),
        "pub const X: u32 = 1u32;\n",
    );
    write_file(
        &dir.path().join("bad_str_req/package.fl"),
        r#"
use build.package.{Dependency, Package, Source};
pub const PACKAGE = Package {
    name: "bad_str_req",
    dependencies: [
        Dependency { alias: "p", source: Source.path("../typed_prov"), features: { glyph_cache: "256" } },
    ],
};
"#,
    );
    write_file(
        &dir.path().join("bad_str_req/src/lib.fl"),
        "pub const Y: u32 = 1u32;\n",
    );
    let err_str = evaluate_project_config(&dir.path().join("bad_str_req/package.fl"), &cfg_opts)
        .expect_err("passing `\"256\"` to `u32` FeatureParam must fail");
    assert!(
        err_str.contains("bad_str_req")
            && err_str.contains("typed_prov")
            && err_str.contains("u32"),
        "error should point to both requester and provider contract, got: {err_str}"
    );

    write_file(
        &dir.path().join("bad_i32_req/package.fl"),
        r#"
use build.package.{Dependency, Package, Source};
pub const PACKAGE = Package {
    name: "bad_i32_req",
    dependencies: [
        Dependency { alias: "p", source: Source.path("../typed_prov"), features: { glyph_cache: 256i32 } },
    ],
};
"#,
    );
    write_file(
        &dir.path().join("bad_i32_req/src/lib.fl"),
        "pub const Y: u32 = 1u32;\n",
    );
    let err_i32 = evaluate_project_config(&dir.path().join("bad_i32_req/package.fl"), &cfg_opts)
        .expect_err("passing `256i32` to `u32` FeatureParam must fail");
    assert!(
        err_i32.contains("i32") && err_i32.contains("u32"),
        "error should report i32 vs u32 mismatch, got: {err_i32}"
    );

    // 4. Reject invalid relative entry path (`../escape.fl`).
    write_file(
        &dir.path().join("bad_path/package.fl"),
        r#"
use build.package.Package;
pub const PACKAGE = Package { name: "bad_path", entry: "../escape.fl" };
"#,
    );
    let err_path = evaluate_package_manifest(&dir.path().join("bad_path/package.fl"), &cfg_opts)
        .expect_err("escaping entry path must be rejected");
    assert!(
        err_path.contains("InvalidRelativePath"),
        "expected InvalidRelativePath, got: {err_path}"
    );

    // 5. Reject forbidden `tier` field and implicit builtin dependency.
    write_file(
        &dir.path().join("bad_tier/package.fl"),
        r#"
pub const PACKAGE = { name: "bad_tier", tier: 1 };
"#,
    );
    let err_tier = evaluate_package_manifest(&dir.path().join("bad_tier/package.fl"), &cfg_opts)
        .expect_err("`tier` field must be rejected");
    assert!(
        err_tier.contains("ForbiddenTierField"),
        "expected ForbiddenTierField, got: {err_tier}"
    );

    write_file(
        &dir.path().join("bad_builtin_dep/package.fl"),
        r#"
use build.package.{Dependency, Package, Source};
pub const PACKAGE = Package {
    name: "bad_builtin_dep",
    dependencies: [Dependency { alias: "builtin", source: Source.sysroot(.builtin) }],
};
"#,
    );
    let err_bi =
        evaluate_package_manifest(&dir.path().join("bad_builtin_dep/package.fl"), &cfg_opts)
            .expect_err("declaring implicit builtin dependency must be rejected");
    assert!(
        err_bi.contains("ForbiddenImplicitBuiltin"),
        "expected ForbiddenImplicitBuiltin, got: {err_bi}"
    );

    // 6. Reject missing explicit dependency.
    write_file(
        &dir.path().join("missing_dep/package.fl"),
        r#"
use build.package.{Dependency, Package, Source};
pub const PACKAGE = Package {
    name: "missing_dep",
    dependencies: [Dependency { alias: "ghost", source: Source.path("../no_such_pkg") }],
};
"#,
    );
    let err_miss = evaluate_project_config(&dir.path().join("missing_dep/package.fl"), &cfg_opts)
        .expect_err("missing explicit dependency must be rejected");
    assert!(
        err_miss.contains("missing explicit dependency") && err_miss.contains("ghost"),
        "got: {err_miss}"
    );

    // 7. Reject configuration dependency cycle (`cyc_a -> cyc_b -> cyc_a`) with source paths.
    write_file(
        &dir.path().join("cyc_a/package.fl"),
        r#"
use build.package.{Dependency, Package, Source};
pub const PACKAGE = Package {
    name: "cyc_a",
    dependencies: [Dependency { alias: "b", source: Source.path("../cyc_b") }],
};
"#,
    );
    write_file(
        &dir.path().join("cyc_b/package.fl"),
        r#"
use build.package.{Dependency, Package, Source};
pub const PACKAGE = Package {
    name: "cyc_b",
    dependencies: [Dependency { alias: "a", source: Source.path("../cyc_a") }],
};
"#,
    );
    let err_cyc = evaluate_project_config(&dir.path().join("cyc_a/package.fl"), &cfg_opts)
        .expect_err("dependency cycle must be rejected");
    assert!(
        err_cyc.contains("cycle") && err_cyc.contains("cyc_a") && err_cyc.contains("cyc_b"),
        "expected cycle diagnostic with both paths, got: {err_cyc}"
    );

    // 8. Reject bootstrap self-observation cycle (`build.package_metadata(...)` inside `package.fl`).
    write_file(
        &dir.path().join("self_obs_cyc/package.fl"),
        r#"
use build.package.Package;
const _BAD: ?u32 = build.package_metadata("layout").features.get(.glyph_cache, u32);
pub const PACKAGE = Package { name: "self_obs_cyc" };
"#,
    );
    let err_self_cyc =
        evaluate_package_manifest(&dir.path().join("self_obs_cyc/package.fl"), &cfg_opts)
            .expect_err("observing dependency metadata during config eval must fail as a cycle");
    assert!(
        err_self_cyc.contains("configuration cycle"),
        "expected configuration cycle diagnostic, got: {err_self_cyc}"
    );

    // 9. Reject conflicting provider feature arguments across two paths, reporting BOTH paths!
    write_file(
        &dir.path().join("conflict_shared/package.fl"),
        r#"
use build.package.{FeatureParam, Package};
pub const PACKAGE = Package {
    name: "conflict_shared",
    feature_params: [FeatureParam.typed(.glyph_cache, u32)],
};
"#,
    );
    write_file(
        &dir.path().join("conflict_shared/src/lib.fl"),
        "pub const X: u32 = 1u32;\n",
    );
    write_file(
        &dir.path().join("conflict_left/package.fl"),
        r#"
use build.package.{Dependency, Package, Source};
pub const PACKAGE = Package {
    name: "conflict_left",
    dependencies: [
        Dependency { alias: "s", source: Source.path("../conflict_shared"), features: { glyph_cache: 256u32 } },
    ],
};
"#,
    );
    write_file(
        &dir.path().join("conflict_left/src/lib.fl"),
        "pub const L: u32 = 1u32;\n",
    );
    write_file(
        &dir.path().join("conflict_right/package.fl"),
        r#"
use build.package.{Dependency, Package, Source};
pub const PACKAGE = Package {
    name: "conflict_right",
    dependencies: [
        Dependency { alias: "s", source: Source.path("../conflict_shared"), features: { glyph_cache: 512u32 } },
    ],
};
"#,
    );
    write_file(
        &dir.path().join("conflict_right/src/lib.fl"),
        "pub const R: u32 = 2u32;\n",
    );
    write_file(
        &dir.path().join("conflict_root/package.fl"),
        r#"
use build.package.{Dependency, Package, Source};
pub const PACKAGE = Package {
    name: "conflict_root",
    dependencies: [
        Dependency { alias: "left", source: Source.path("../conflict_left") },
        Dependency { alias: "right", source: Source.path("../conflict_right") },
    ],
};
"#,
    );
    write_file(
        &dir.path().join("conflict_root/src/lib.fl"),
        "pub const ROOT: u32 = 3u32;\n",
    );
    let err_conf = evaluate_project_config(&dir.path().join("conflict_root/package.fl"), &cfg_opts)
        .expect_err("conflicting provider feature values must be rejected");
    assert!(
        err_conf.contains("conflicting feature parameter")
            && err_conf.contains("conflict_left")
            && err_conf.contains("conflict_right")
            && err_conf.contains("path 1")
            && err_conf.contains("path 2"),
        "expected both conflicting paths in error, got:\n{err_conf}"
    );
}

// ── Stage B.1: Full §6.3 Typesetting Incremental Reuse Matrix ───────────────

#[test]
fn p19_stage_b_typesetting_incremental_matrix_e2e() {
    let dir = TempDir::new("stage_b_matrix");
    let cache = dir.path().join("cache");
    fs::create_dir_all(&cache).unwrap();

    // Provider `layout` reads `build.features.get(.glyph_cache, u32)`.
    write_file(
        &dir.path().join("layout/package.fl"),
        r#"
use build.package.{FeatureParam, Package};
pub const PACKAGE = Package {
    name: "layout",
    version: "0.1.0",
    feature_params: [FeatureParam.typed(.glyph_cache, u32, .required = true)],
};
"#,
    );
    write_file(
        &dir.path().join("layout/src/lib.fl"),
        r#"
pub const CAPACITY: u32 = build.features.get(.glyph_cache, u32) match {
    v? => v,
    null => 0u32,
};
pub fn get_cap() -> u32 { CAPACITY }
"#,
    );

    // Provider `layout_alt` (for alias retargeting check).
    write_file(
        &dir.path().join("layout_alt/package.fl"),
        r#"
use build.package.{FeatureParam, Package};
pub const PACKAGE = Package {
    name: "layout_alt",
    version: "0.1.0",
    feature_params: [FeatureParam.typed(.glyph_cache, u32, .required = true)],
};
"#,
    );
    write_file(
        &dir.path().join("layout_alt/src/lib.fl"),
        r#"
pub const CAPACITY: u32 = 999u32;
pub fn get_cap() -> u32 { CAPACITY }
"#,
    );

    // Unrelated library that NEVER reads `glyph_cache` or `extra`!
    write_file(
        &dir.path().join("unrelated/package.fl"),
        r#"
use build.package.Package;
pub const PACKAGE = Package { name: "unrelated", version: "0.1.0" };
"#,
    );
    write_file(
        &dir.path().join("unrelated/src/lib.fl"),
        "pub fn magic() -> u32 { 77u32 }\n",
    );

    let editor_manifest = dir.path().join("editor/package.fl");
    let write_editor_manifest =
        |cache_body: &str, theme: &str, layout_path: &str, extra_feat: &str| {
            write_file(
                &editor_manifest,
                &format!(
                    r#"
use build.package.{{Dependency, Package, PackageKind, Source}};

pure comptime fn cache_size(compact: bool) -> u32 {{
    {cache_body}
}}

pub const PACKAGE = Package {{
    name: "editor",
    version: "0.1.0",
    kind: PackageKind.binary_app,
    dependencies: [
        Dependency {{
            alias: "layout",
            source: Source.path("{layout_path}"),
            features: {{ glyph_cache: cache_size(false){extra_feat} }},
        }},
        Dependency {{
            alias: "unrelated",
            source: Source.path("../unrelated"),
        }},
    ],
    extra: {{ docs: {{ theme: .{theme} }} }},
}};
"#
                ),
            );
        };

    write_editor_manifest(
        "if compact { 64u32 } else { 256u32 }",
        "paper",
        "../layout",
        "",
    );
    write_file(
        &dir.path().join("editor/src/main.fl"),
        r#"
const META_CAP: ?u32 = build.package_metadata("layout").features.get(.glyph_cache, u32);
const OPT_SCALE: ?u32 = build.package_metadata("layout").features.get(.optional_scale, u32);

pub fn main() -> i32 {
    let c = layout.get_cap();
    let m = META_CAP match { v? => v, null => 0u32 };
    let s = OPT_SCALE match { v? => v, null => 1u32 };
    let u = unrelated.magic();
    if c > 0u32 and m > 0u32 and s >= 1u32 and u == 77u32 { 0i32 } else { 1i32 }
}
"#,
    );

    // 1. Cold build: compiles all user packages, records fine-grained observations.
    let cold = check_path_fcu(&editor_manifest, &sysroot_dir(), &cache, 2).unwrap();
    assert_eq!(cold.error_count, 0, "{:?}", cold.diagnostics);
    assert!(cold.compiled_source_packages.iter().any(|p| p == "layout"));
    assert!(
        cold.compiled_source_packages
            .iter()
            .any(|p| p == "unrelated")
    );
    assert!(cold.compiled_source_packages.iter().any(|p| p == "editor"));
    assert!(
        cold.recorded_build_observations.iter().any(|o| matches!(
            &o.kind,
            BuildObservationKind::SelfFeatureGet { key, type_key, value_fingerprint: Some(_) }
            if key == "glyph_cache" && type_key == "u32"
        )),
        "expected SelfFeatureGet(glyph_cache: u32) observation, got: {:?}",
        cold.recorded_build_observations
    );
    assert!(
        cold.recorded_build_observations.iter().any(|o| matches!(
            &o.kind,
            BuildObservationKind::DepFeatureGet { alias, key, type_key, value_fingerprint: None, .. }
            if alias == "layout" && key == "optional_scale" && type_key == "u32"
        )),
        "expected DepFeatureGet absence record for optional_scale, got: {:?}",
        cold.recorded_build_observations
    );

    // 2. Warm identical build: 0 config evals, 0 compiled packages, 0 units executed!
    let warm = check_path_fcu(&editor_manifest, &sysroot_dir(), &cache, 2).unwrap();
    assert_eq!(warm.error_count, 0, "{:?}", warm.diagnostics);
    assert_eq!(warm.config_evaluations, 0);
    assert!(warm.config_cache_hits >= 3);
    assert!(
        warm.compiled_source_packages.is_empty(),
        "{:?}",
        warm.compiled_source_packages
    );
    assert!(warm.mounted_flimg_packages.iter().any(|p| p == "layout"));
    assert!(warm.mounted_flimg_packages.iter().any(|p| p == "unrelated"));
    assert!(warm.mounted_flimg_packages.iter().any(|p| p == "editor"));
    assert_eq!(warm.total_units_executed, 0);

    // 3. Edit `cache_size` algorithm (still returns 256u32): config re-eval + early cutoff -> 100% downstream reuse!
    write_editor_manifest(
        "if compact { 32u32 + 32u32 } else { 128u32 + 128u32 }",
        "paper",
        "../layout",
        "",
    );
    let algo_edit = check_path_fcu(&editor_manifest, &sysroot_dir(), &cache, 2).unwrap();
    assert_eq!(algo_edit.error_count, 0, "{:?}", algo_edit.diagnostics);
    assert_eq!(
        algo_edit.config_evaluations, 1,
        "only edited editor/package.fl should re-evaluate"
    );
    assert_eq!(
        algo_edit.config_early_cutoffs, 1,
        "unchanged normalized config digest must trigger early cutoff"
    );
    assert!(
        algo_edit.compiled_source_packages.is_empty(),
        "downstream packages must achieve 100% reuse when cache_size still returns 256u32: {:?}",
        algo_edit.compiled_source_packages
    );
    assert_eq!(algo_edit.total_units_executed, 0);

    // Immediate next build uses the updated read set (0 config evals!).
    let after_algo_warm = check_path_fcu(&editor_manifest, &sysroot_dir(), &cache, 2).unwrap();
    assert_eq!(after_algo_warm.config_evaluations, 0);
    assert_eq!(after_algo_warm.total_units_executed, 0);

    // 4. Edit ONLY `extra.docs.theme` (.paper -> .slate): 100% semantic reuse of layout, unrelated, editor!
    write_editor_manifest(
        "if compact { 32u32 + 32u32 } else { 128u32 + 128u32 }",
        "slate",
        "../layout",
        "",
    );
    let extra_edit = check_path_fcu(&editor_manifest, &sysroot_dir(), &cache, 2).unwrap();
    assert_eq!(extra_edit.error_count, 0, "{:?}", extra_edit.diagnostics);
    assert!(
        extra_edit.compiled_source_packages.is_empty(),
        "editing extra.docs.theme must achieve 100% semantic reuse of layout & editor: {:?}",
        extra_edit.compiled_source_packages
    );
    assert!(
        extra_edit
            .mounted_flimg_packages
            .iter()
            .any(|p| p == "layout")
    );
    assert!(
        extra_edit
            .mounted_flimg_packages
            .iter()
            .any(|p| p == "editor")
    );
    assert_eq!(extra_edit.total_units_executed, 0);

    // 5. Change capacity 256u32 -> 512u32: selective invalidation! `layout` & `editor` rebuild, `unrelated` REUSED!
    write_editor_manifest(
        "if compact { 64u32 } else { 512u32 }",
        "slate",
        "../layout",
        "",
    );
    let cap_512 = check_path_fcu(&editor_manifest, &sysroot_dir(), &cache, 2).unwrap();
    assert_eq!(cap_512.error_count, 0, "{:?}", cap_512.diagnostics);
    assert!(
        cap_512
            .compiled_source_packages
            .iter()
            .any(|p| p == "layout")
    );
    assert!(
        cap_512
            .compiled_source_packages
            .iter()
            .any(|p| p == "editor")
    );
    assert!(
        !cap_512
            .compiled_source_packages
            .iter()
            .any(|p| p == "unrelated"),
        "unrelated package must NOT rebuild when layout.glyph_cache changes 256 -> 512"
    );
    assert!(
        cap_512
            .mounted_flimg_packages
            .iter()
            .any(|p| p == "unrelated")
    );

    // 6. Change capacity back 512u32 -> 256u32: MULTI-CANDIDATE REUSE of earlier 256 records!
    write_editor_manifest(
        "if compact { 64u32 } else { 256u32 }",
        "slate",
        "../layout",
        "",
    );
    let back_256 = check_path_fcu(&editor_manifest, &sysroot_dir(), &cache, 2).unwrap();
    assert_eq!(back_256.error_count, 0, "{:?}", back_256.diagnostics);
    assert!(
        back_256.compiled_source_packages.is_empty(),
        "restoring 256u32 must revalidate and hit the earlier 256 candidate records without recomputation: {:?}",
        back_256.compiled_source_packages
    );
    assert!(
        back_256
            .mounted_flimg_packages
            .iter()
            .any(|p| p == "layout")
    );
    assert!(
        back_256
            .mounted_flimg_packages
            .iter()
            .any(|p| p == "editor")
    );
    assert_eq!(back_256.total_units_executed, 0);

    // 7a. Add previously missing key `optional_scale: 4u32`: absence observation invalidates `editor`, NOT `layout`!
    write_editor_manifest(
        "if compact { 64u32 } else { 256u32 }",
        "slate",
        "../layout",
        ", optional_scale: 4u32",
    );
    let add_missing = check_path_fcu(&editor_manifest, &sysroot_dir(), &cache, 2).unwrap();
    assert_eq!(add_missing.error_count, 0, "{:?}", add_missing.diagnostics);
    assert!(
        add_missing
            .compiled_source_packages
            .iter()
            .any(|p| p == "editor"),
        "adding previously absent key `optional_scale` must invalidate `editor`"
    );
    assert!(
        !add_missing
            .compiled_source_packages
            .iter()
            .any(|p| p == "layout"),
        "`layout` never observed `optional_scale` and must be reused!"
    );
    assert!(
        !add_missing
            .compiled_source_packages
            .iter()
            .any(|p| p == "unrelated"),
        "`unrelated` must be reused!"
    );

    // 7b. Retarget alias `"layout"` -> `../layout_alt`: `DepAlias` invalidates `editor`!
    write_editor_manifest(
        "if compact { 64u32 } else { 256u32 }",
        "slate",
        "../layout_alt",
        "",
    );
    let retarget = check_path_fcu(&editor_manifest, &sysroot_dir(), &cache, 2).unwrap();
    assert_eq!(retarget.error_count, 0, "{:?}", retarget.diagnostics);
    assert!(
        retarget
            .compiled_source_packages
            .iter()
            .any(|p| p == "editor"),
        "retargeting alias `layout` must invalidate `editor`"
    );
    assert!(
        !retarget
            .compiled_source_packages
            .iter()
            .any(|p| p == "unrelated")
    );
}

// ── Stage B.2: Defining-Origin Ownership, Aliases & Concurrent Builds ───────

#[test]
fn p19_stage_b_defining_origin_aliases_reexports_and_concurrent_builds_e2e() {
    let dir = TempDir::new("stage_b_origin_conc");
    let cache = dir.path().join("cache");
    fs::create_dir_all(&cache).unwrap();

    // Two distinct `sub` providers bound to the SAME local alias `"sub"` in `layout` vs `editor`!
    write_file(
        &dir.path().join("sub_layout/package.fl"),
        r#"
use build.package.Package;
pub const PACKAGE = Package { name: "sub_layout" };
"#,
    );
    write_file(
        &dir.path().join("sub_layout/src/lib.fl"),
        "pub const A: i32 = 1i32;\n",
    );

    write_file(
        &dir.path().join("sub_editor/package.fl"),
        r#"
use build.package.Package;
pub const PACKAGE = Package { name: "sub_editor" };
"#,
    );
    write_file(
        &dir.path().join("sub_editor/src/lib.fl"),
        "pub const B: i32 = 2i32;\n",
    );

    write_file(
        &dir.path().join("layout/package.fl"),
        r#"
use build.package.{Dependency, Package, Source};
pub const PACKAGE = Package {
    name: "layout",
    build_mode: .debug,
    dependencies: [
        Dependency {
            alias: "sub",
            source: Source.path("../sub_layout"),
            features: { origin_tag: .from_layout_sub },
        },
    ],
};
"#,
    );
    write_file(
        &dir.path().join("layout/src/lib.fl"),
        r#"
pub const SAVED_MODE: Symbol = build.mode;

pub pure comptime fn fn_mode() -> Symbol {
    build.mode
}

pub const SAVED_LOOKUP: comptime fn(str) -> build.PackageMetadata = build.package_metadata;

pub pure comptime fn fn_lookup_sub_tag() -> ?Symbol {
    SAVED_LOOKUP("sub").features.get(.origin_tag, Symbol)
}
"#,
    );

    write_file(
        &dir.path().join("editor/package.fl"),
        r#"
use build.package.{Dependency, Package, PackageKind, Source};
pub const PACKAGE = Package {
    name: "editor",
    kind: PackageKind.binary_app,
    build_mode: .release,
    dependencies: [
        Dependency { alias: "layout", source: Source.path("../layout") },
        Dependency {
            alias: "sub",
            source: Source.path("../sub_editor"),
            features: { origin_tag: .from_editor_sub },
        },
    ],
};
"#,
    );
    write_file(
        &dir.path().join("editor/src/main.fl"),
        r#"
pure comptime fn verify_origins() -> i32 {
    -- `editor` itself is in `.release` mode!
    if build.mode != .release {
        return 1i32;
    }
    -- `layout.SAVED_MODE` and `layout.fn_mode()` MUST observe `layout`'s `.debug` mode!
    if layout.SAVED_MODE != .debug {
        return 2i32;
    }
    if layout.fn_mode() != .debug {
        return 3i32;
    }
    -- Calling `layout.SAVED_LOOKUP("sub")` from `editor` MUST consult `layout`'s direct dep table!
    let via_saved = layout.SAVED_LOOKUP("sub").features.get(.origin_tag, Symbol);
    if not (via_saved matches .from_layout_sub?) {
        return 4i32;
    }
    if not (layout.fn_lookup_sub_tag() matches .from_layout_sub?) {
        return 5i32;
    }
    -- `editor`'s own `build.package_metadata("sub")` MUST consult `editor`'s direct dep table!
    let ed_sub = build.package_metadata("sub").features.get(.origin_tag, Symbol);
    if not (ed_sub matches .from_editor_sub?) {
        return 6i32;
    }
    0i32
}

const ORIGIN_OK: i32 = verify_origins();

pub fn main() -> i32 {
    ORIGIN_OK
}
"#,
    );

    // Check parity across 1 worker and 4 workers!
    for jobs in [1usize, 4usize] {
        let bin = dir.path().join(format!("origin_bin_j{jobs}"));
        let mut pkg_modes = BTreeMap::new();
        pkg_modes.insert("layout".to_string(), "debug".to_string());
        pkg_modes.insert("editor".to_string(), "release".to_string());
        build_path_fcu(
            &dir.path().join("editor/package.fl"),
            &sysroot_dir(),
            &cache,
            &bin,
            FcuBuildOptions {
                opt_level: OptimizationLevel::O0,
                lto_mode: LtoMode::None,
                jobs,
                build_mode: Some("debug".to_string()),
                package_build_modes: pkg_modes,
                ..FcuBuildOptions::default()
            },
        )
        .unwrap_or_else(|e| panic!("origin check failed for jobs={jobs}:\n{e}"));
        let out = Command::new(&bin).output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "jobs={jobs} failed origin assertions"
        );
    }

    // Concurrent differently-configured builds in one process (256 vs 512 in parallel threads)!
    let make_conc_ws = |sub: &str, cap: u32| {
        let base = dir.path().join(sub);
        write_file(
            &base.join("layout/package.fl"),
            r#"
use build.package.Package;
pub const PACKAGE = Package { name: "layout" };
"#,
        );
        write_file(
            &base.join("layout/src/lib.fl"),
            r#"
pub const CAP: u32 = build.features.get(.glyph_cache, u32) match { v? => v, null => 0u32 };
"#,
        );
        write_file(
            &base.join("editor/package.fl"),
            &format!(
                r#"
use build.package.{{Dependency, Package, PackageKind, Source}};
pub const PACKAGE = Package {{
    name: "editor",
    kind: PackageKind.binary_app,
    dependencies: [
        Dependency {{
            alias: "layout",
            source: Source.path("../layout"),
            features: {{ glyph_cache: {cap}u32 }},
        }},
    ],
}};
"#
            ),
        );
        write_file(
            &base.join("editor/src/main.fl"),
            &format!(
                r#"
const CHECK: i32 = if layout.CAP == {cap}u32 {{ 0i32 }} else {{ 1i32 }};
pub fn main() -> i32 {{ CHECK }}
"#
            ),
        );
        (
            base.join("editor/package.fl"),
            base.join("cache"),
            base.join("bin"),
        )
    };

    let (m_256, c_256, b_256) = make_conc_ws("conc_256", 256);
    let (m_512, c_512, b_512) = make_conc_ws("conc_512", 512);
    let sysroot_a = sysroot_dir();
    let sysroot_b = sysroot_dir();

    let t1 = std::thread::spawn(move || {
        build_path_fcu(
            &m_256,
            &sysroot_a,
            &c_256,
            &b_256,
            FcuBuildOptions {
                jobs: 2,
                ..FcuBuildOptions::default()
            },
        )
        .unwrap();
        Command::new(&b_256).output().unwrap().status.code()
    });
    let t2 = std::thread::spawn(move || {
        build_path_fcu(
            &m_512,
            &sysroot_b,
            &c_512,
            &b_512,
            FcuBuildOptions {
                jobs: 2,
                ..FcuBuildOptions::default()
            },
        )
        .unwrap();
        Command::new(&b_512).output().unwrap().status.code()
    });

    assert_eq!(t1.join().unwrap(), Some(0));
    assert_eq!(t2.join().unwrap(), Some(0));
}

// ── Stage B.3: Atomic Publication & Failure Recovery ────────────────────────

#[test]
fn p19_stage_b_failure_recovery_never_returns_stale_success_e2e() {
    let dir = TempDir::new("stage_b_recovery");
    let cache = dir.path().join("cache");
    fs::create_dir_all(&cache).unwrap();

    write_file(
        &dir.path().join("layout/package.fl"),
        r#"
use build.package.Package;
pub const PACKAGE = Package { name: "layout" };
"#,
    );
    write_file(
        &dir.path().join("layout/src/lib.fl"),
        "pub const CAP: u32 = build.features.get(.glyph_cache, u32) match { v? => v, null => 0u32 };\n",
    );

    let editor_manifest = dir.path().join("editor/package.fl");
    let editor_main = dir.path().join("editor/src/main.fl");
    let valid_manifest = r#"
use build.package.{Dependency, Package, PackageKind, Source};
pub const PACKAGE = Package {
    name: "editor",
    kind: PackageKind.binary_app,
    dependencies: [
        Dependency {
            alias: "layout",
            source: Source.path("../layout"),
            features: { glyph_cache: 256u32 },
        },
    ],
};
"#;
    let valid_main = "pub fn main() -> i32 { if layout.CAP == 256u32 { 0i32 } else { 1i32 } }\n";

    write_file(&editor_manifest, valid_manifest);
    write_file(&editor_main, valid_main);

    // 1. Cold build succeeds.
    let ok1 = check_path_fcu(&editor_manifest, &sysroot_dir(), &cache, 2).unwrap();
    assert_eq!(ok1.error_count, 0, "{:?}", ok1.diagnostics);

    // 2. Break `editor/src/main.fl`: MUST fail, NEVER return previous cached success!
    write_file(&editor_main, "pub fn main() -> i32 { \"not_an_i32\" }\n");
    let broken_src = check_path_fcu(&editor_manifest, &sysroot_dir(), &cache, 2).unwrap();
    assert!(
        broken_src.error_count > 0,
        "broken source must fail and never return stale cached success"
    );

    // 3. Break `editor/package.fl`: MUST fail, NEVER return previous cached config!
    write_file(&editor_main, valid_main);
    write_file(
        &editor_manifest,
        "pub const PACKAGE = { name: \"editor\", tier: 99 };\n",
    );
    let broken_cfg = check_path_fcu(&editor_manifest, &sysroot_dir(), &cache, 2);
    assert!(
        broken_cfg.is_err(),
        "broken manifest must return Err and never return stale cached success"
    );

    // 4. Restore valid manifest & source: cleanly recovers and revalidates cached 256 candidates!
    write_file(&editor_manifest, valid_manifest);
    let recovered = check_path_fcu_with_context(
        &editor_manifest,
        &sysroot_dir(),
        &cache,
        2,
        None,
        &FlimgBuildContext::default(),
    )
    .unwrap();
    assert_eq!(recovered.error_count, 0, "{:?}", recovered.diagnostics);
    assert!(
        recovered.compiled_source_packages.is_empty(),
        "recovering to valid 256 inputs should revalidate existing 256 candidates: {:?}",
        recovered.compiled_source_packages
    );
    assert_eq!(recovered.total_units_executed, 0);
}

#[test]
fn project_discovery_consumes_each_manifest_once_and_refreshes_on_edit() {
    let dir = TempDir::new("manifest-wave");
    let root = dir.path().join("ws");
    let opts = ConfigEvalOptions::new(sysroot_dir(), dir.path().join("cache"));
    write_file(
        &root.join("umbrella.fl"),
        r#"pub const UMBRELLA = {
            name: "wave",
            members: ["dep", "app"],
            default_members: ["app"],
        }"#,
    );
    let app = root.join("app/package.fl");
    let dep = root.join("dep/package.fl");
    write_file(
        &app,
        r#"pub const PACKAGE = {
            name: "app",
            version: "0.1.0",
            dependencies: { dep: { path: "../dep" } },
        }"#,
    );
    write_file(&root.join("app/src/lib.fl"), "pub fn app() -> void {}");
    write_file(&root.join("dep/src/lib.fl"), "pub fn dep() -> void {}");
    write_file(
        &dep,
        r#"pub const PACKAGE = { name: "dep", version: "0.1.0" }"#,
    );
    let cold = evaluate_project_config(&app, &opts).unwrap();
    assert_eq!((cold.config_evaluations, cold.config_cache_hits), (3, 0));
    assert_eq!(cold.nodes.len(), 2);
    assert_eq!(cold.nodes[0].config.name, "dep");
    assert_eq!(cold.primary_node().config.name, "app");
    let warm = evaluate_project_config(&app, &opts).unwrap();
    assert_eq!((warm.config_evaluations, warm.config_cache_hits), (0, 3));
    write_file(
        &dep,
        r#"pub const PACKAGE = { name: "dep", version: "0.1.1" }"#,
    );
    let edited = evaluate_project_config(&app, &opts).unwrap();
    assert_eq!(
        (edited.config_evaluations, edited.config_cache_hits),
        (1, 2)
    );
    assert_eq!(edited.nodes[0].config.version.as_deref(), Some("0.1.1"));
}

#[test]
fn p19_stage_b_warm_build_rejects_misplaced_flimg_e2e() {
    let dir = TempDir::new("misplaced_flimg");
    let cache = dir.path().join("cache");
    fs::create_dir_all(&cache).unwrap();
    let app = dir.path().join("app/package.fl");
    let dep = dir.path().join("dep/src/lib.fl");
    write_file(
        &dir.path().join("dep/package.fl"),
        "use build.package.Package;\npub const PACKAGE = Package { name: \"dep\" };\n",
    );
    write_file(
        &app,
        r#"
use build.package.{Dependency, Package, PackageKind, Source};
pub const PACKAGE = Package {
    name: "app",
    kind: PackageKind.binary_app,
    dependencies: [Dependency { alias: "dep", source: Source.path("../dep") }],
};
"#,
    );
    write_file(
        &dir.path().join("app/src/main.fl"),
        "pub fn main() -> i32 { dep.ANSWER }\n",
    );
    let check = || {
        let report = check_path_fcu(&app, &sysroot_dir(), &cache, 4).unwrap();
        assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
        report
    };
    let publish = |value: i32| {
        write_file(&dep, &format!("pub const ANSWER: i32 = {value}i32;\n"));
        check()
            .written_flimg_paths
            .into_iter()
            .find(|path| {
                fcu::MappedFlimg::open_standalone(path)
                    .unwrap()
                    .header()
                    .package_identity
                    == fcu_elab::ingest::stable_pkg_semantic_id("dep")
            })
            .expect("new dep candidate")
    };
    let old = publish(17);
    let current = publish(42);
    assert_ne!(old.parent(), current.parent());
    assert_eq!(old.file_name(), current.file_name());

    // A bad filename sorts before the good candidate in the same slot.
    let stray = current.with_file_name(format!("{}.flimg", "0".repeat(64)));
    fs::hard_link(&current, &stray).unwrap();
    let warm = check();
    assert!(warm.mounted_flimg_packages.iter().any(|p| p == "dep"));
    assert!(!stray.exists());

    // Wrong source slot, same package and observations, valid image. Never
    // overwrite an inode shared with the content-addressed object store.
    let old_bytes = fs::read(&old).unwrap();
    let current_key = fcu::MappedFlimg::open_standalone(&current)
        .unwrap()
        .header()
        .pkg_merkle_key;
    fs::remove_file(&current).unwrap();
    fs::hard_link(&old, &current).unwrap();
    let bin = dir.path().join("app_bin");
    build_path_fcu(
        &app,
        &sysroot_dir(),
        &cache,
        &bin,
        FcuBuildOptions {
            // Use the same feature set as check_path_fcu so this build
            // must probe the deliberately replaced dependency slot.
            target_spec: Some(fcu::FcuTargetSpec::host()),
            ..FcuBuildOptions::default()
        },
    )
    .unwrap();
    assert_eq!(Command::new(&bin).status().unwrap().code(), Some(42));
    assert_eq!(fs::read(&old).unwrap(), old_bytes);
    assert_eq!(
        fcu::MappedFlimg::open_standalone(&current)
            .unwrap()
            .header()
            .pkg_merkle_key,
        current_key
    );
    assert!(check().mounted_flimg_packages.iter().any(|p| p == "dep"));
}
