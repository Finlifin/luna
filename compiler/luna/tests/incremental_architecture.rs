//! End-to-end integration tests for Flurry's 5-stage Incremental Filter Funnel
//! (`luna::incremental_funnel::IncrementalFunnelSession`) and all 6 language
//! locality constraints (`docs/compilation/incremental-architecture.md`).

use luna::incremental_funnel::{
    FunnelCutoff, IncrementalFunnelSession, Stage1Config, Stage2FsChange, Stage4FileDecision,
    canonical_module_id,
};
use luna::package_cache::{DiskPackageCache, PackageSnapshotKey, Sha256};
use macro_expander::{MacroFingerprint, MacroFingerprintSet, MacroId};
use parse::TopLevelDiffKind;
use query::{NodeState, SlotKey, fingerprint_str};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(label: &str) -> Self {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "luna-inc-arch-{label}-{}-{nonce}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn write(&self, rel: &str, text: &str) -> PathBuf {
        let full = self.path(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&full, text).unwrap();
        full
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn repo_library() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library")
}

fn run_luna(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_luna"))
        .args(args)
        .output()
        .expect("failed to execute luna binary")
}

fn files_map(entries: &[(&str, &str)]) -> BTreeMap<PathBuf, String> {
    entries
        .iter()
        .map(|(k, v)| (PathBuf::from(k), (*v).to_string()))
        .collect()
}

// ===========================================================================
// Part A: Five-Stage Incremental Filter Funnel & Early Cutoff
// ===========================================================================

#[test]
fn stage1_package_cutoff_distinguishes_untracked_vs_tracked_build_keys_and_macro_closures() {
    let mut session = IncrementalFunnelSession::new();
    session.record_tracked_build_key("build.mode");

    let macro_id = MacroId {
        package: 1,
        local: 7,
    };
    let mut macros_v1 = MacroFingerprintSet::new();
    macros_v1.insert(MacroFingerprint::from_normalized_source(
        macro_id,
        vec!["scripts".into(), "gen".into()],
        "pub fn gen() -> i32 { 1 }",
        BTreeMap::new(),
    ));

    let cfg_v1 = Stage1Config::new(0, 100, "demo")
        .with_build_key("build.mode", "debug")
        .with_build_key("build.untracked.banner", "alpha")
        .with_macro_fingerprints(macros_v1)
        .with_upstream_key(PackageSnapshotKey(Sha256::hash(b"upstream-v1")));

    let sources = files_map(&[(
        "lib.fl",
        "pub fn entry(x: .i32'builtin) -> .i32'builtin { x }\n",
    )]);

    // 1. Cold build populates Stage 1..5 state and PushPullEngine slots.
    let cold = session.update(cfg_v1.clone(), sources.clone()).unwrap();
    assert_eq!(cold.cutoff, FunnelCutoff::ColdBuild);
    assert!(cold.to_string().starts_with("(funnel-report "));

    // Subscribe a downstream query to tracked `build.mode` and macro closure.
    let consumer_slot = SlotKey::Custom(query::DepNode {
        query: "consumer_stage1",
        key: "pkg:demo".into(),
    });
    let build_mode_slot = IncrementalFunnelSession::build_config_slot(100, "build.mode");
    let macro_slot = SlotKey::MacroClosure {
        macro_id: luna::incremental_funnel::canonical_macro_slot_id(macro_id),
    };
    let recomputes = Arc::new(AtomicUsize::new(0));
    {
        let recomputes = Arc::clone(&recomputes);
        let (val, _) = session
            .engine()
            .get_or_verify(consumer_slot.clone(), move |engine| {
                recomputes.fetch_add(1, Ordering::SeqCst);
                let mode = engine
                    .read_input::<String>(&build_mode_slot)
                    .unwrap()
                    .map(|(v, _)| v)
                    .unwrap_or_default();
                let _ = engine.read_input::<[u8; 32]>(&macro_slot).unwrap();
                let fp = fingerprint_str(&mode);
                (mode, fp)
            })
            .unwrap();
        assert_eq!(val, "debug");
    }
    assert_eq!(recomputes.load(Ordering::SeqCst), 1);
    assert_eq!(session.node_state(&consumer_slot), Some(NodeState::Clean));

    // 2. Identical package inputs -> Stage 1 Early Cutoff.
    let unchanged = session.update(cfg_v1.clone(), sources.clone()).unwrap();
    assert_eq!(unchanged.cutoff, FunnelCutoff::Stage1PackageUnchanged);
    assert!(unchanged.stage1.cutoff);
    assert!(unchanged.stage5.is_none());
    assert_eq!(session.node_state(&consumer_slot), Some(NodeState::Clean));

    // 3. Changing an UNTRACKED `build.*` key AND adding comments inside macro source
    //    must STILL hit Stage 1 Early Cutoff!
    let mut macros_comment_only = MacroFingerprintSet::new();
    macros_comment_only.insert(MacroFingerprint::from_normalized_source(
        macro_id,
        vec!["scripts".into(), "gen".into()],
        "-- comment only\npub fn gen() -> i32 {   1   }\n",
        BTreeMap::new(),
    ));
    let cfg_untracked = cfg_v1
        .clone()
        .with_build_key("build.untracked.banner", "beta")
        .with_macro_fingerprints(macros_comment_only);
    let r_untracked = session
        .update(cfg_untracked.clone(), sources.clone())
        .unwrap();
    assert_eq!(r_untracked.cutoff, FunnelCutoff::Stage1PackageUnchanged);
    assert!(r_untracked.stage1.cutoff);
    assert!(r_untracked.stage1.changed_tracked_build_keys.is_empty());
    assert_eq!(
        r_untracked.stage1.changed_untracked_build_keys,
        vec!["build.untracked.banner".to_string()]
    );
    assert!(r_untracked.stage1.changed_macros.is_empty());
    assert_eq!(session.node_state(&consumer_slot), Some(NodeState::Clean));

    // 4. Changing a TRACKED `build.*` key breaks Stage 1 cutoff and marks consumer MaybeDirty.
    let cfg_tracked = cfg_untracked.with_build_key("build.mode", "release");
    let r_tracked = session
        .update(cfg_tracked.clone(), sources.clone())
        .unwrap();
    assert_ne!(r_tracked.cutoff, FunnelCutoff::Stage1PackageUnchanged);
    assert!(!r_tracked.stage1.cutoff);
    assert_eq!(
        r_tracked.stage1.changed_tracked_build_keys,
        vec!["build.mode".to_string()]
    );
    assert_eq!(
        session.node_state(&consumer_slot),
        Some(NodeState::MaybeDirty)
    );

    // 5. Changing upstream Merkle PackageSnapshotKey breaks Stage 1 cutoff.
    let cfg_upstream =
        cfg_tracked.with_upstream_key(PackageSnapshotKey(Sha256::hash(b"upstream-v2")));
    let r_upstream = session.update(cfg_upstream, sources).unwrap();
    assert!(r_upstream.stage1.upstream_changed);
    assert!(!r_upstream.stage1.cutoff);
}

#[test]
fn stage2_fs_check_distinguishes_topology_changes_from_content_only_edits() {
    let mut session = IncrementalFunnelSession::new();
    let cfg = Stage1Config::new(0, 200, "fs_demo");

    let v1 = files_map(&[
        ("lib.fl", "pub fn root() -> .i32'builtin { helper.val() }\n"),
        ("helper.fl", "pub fn val() -> .i32'builtin { 1 }\n"),
    ]);
    let r1 = session.update(cfg.clone(), v1).unwrap();
    assert_eq!(r1.cutoff, FunnelCutoff::ColdBuild);

    // Content-only edit inside existing file preserves module topology.
    let v2 = files_map(&[
        ("lib.fl", "pub fn root() -> .i32'builtin { helper.val() }\n"),
        ("helper.fl", "pub fn val() -> .i32'builtin { 2 }\n"),
    ]);
    let r2 = session.update(cfg.clone(), v2).unwrap();
    assert_eq!(
        r2.stage2,
        Stage2FsChange::ContentOnly {
            changed_files: vec![PathBuf::from("helper.fl")],
        }
    );
    assert!(!r2.stage2.is_topology_changed());

    // Adding a new file triggers TopologyChanged (rebuild module tree).
    let v3 = files_map(&[
        ("lib.fl", "pub fn root() -> .i32'builtin { helper.val() }\n"),
        ("helper.fl", "pub fn val() -> .i32'builtin { 2 }\n"),
        ("extra.fl", "pub fn bonus() -> .i32'builtin { 9 }\n"),
    ]);
    let r3 = session.update(cfg.clone(), v3).unwrap();
    assert_eq!(
        r3.stage2,
        Stage2FsChange::TopologyChanged {
            added_files: vec![PathBuf::from("extra.fl")],
            removed_files: vec![],
            changed_files: vec![],
        }
    );
    assert!(r3.stage2.is_topology_changed());

    // Removing a file triggers TopologyChanged.
    let v4 = files_map(&[
        ("lib.fl", "pub fn root() -> .i32'builtin { helper.val() }\n"),
        ("helper.fl", "pub fn val() -> .i32'builtin { 2 }\n"),
    ]);
    let r4 = session.update(cfg, v4).unwrap();
    assert_eq!(
        r4.stage2,
        Stage2FsChange::TopologyChanged {
            added_files: vec![],
            removed_files: vec![PathBuf::from("extra.fl")],
            changed_files: vec![],
        }
    );
}

#[test]
fn stage3_single_item_reparse_reuses_unchanged_items_and_tracks_define_usage_index() {
    let mut session = IncrementalFunnelSession::new();
    let cfg = Stage1Config::new(0, 300, "stage3_demo");

    let src_v1 = "\
pub fn first() -> .i32'builtin { 10 }
pub fn second() -> .i32'builtin { 20 }
pub fn third() -> .i32'builtin { 30 }
";
    let _ = session
        .update(cfg.clone(), files_map(&[("lib.fl", src_v1)]))
        .unwrap();

    // Edit strictly inside delimiter-balanced `second` body.
    let src_v2 = "\
pub fn first() -> .i32'builtin { 10 }
pub fn second() -> .i32'builtin { 200 }
pub fn third() -> .i32'builtin { 30 }
";
    let r2 = session
        .update(cfg.clone(), files_map(&[("lib.fl", src_v2)]))
        .unwrap();
    assert_eq!(r2.stage3.len(), 1);
    let s3 = &r2.stage3[0];
    assert!(
        matches!(
            s3.diff.kind,
            TopLevelDiffKind::SingleItem { item_index: 1, .. }
        ),
        "expected single-item diff on item 1, got {}",
        s3.diff
    );
    assert!(s3.reused_unchanged_items);
    assert_eq!(s3.reused_item_count, 2);
    assert_eq!(s3.total_items, 3);
    assert!(s3.parse_ok);

    // DefineUsageIndex tracking: editing `define scale` invalidates ONLY subsequent items using `$scale`.
    let macro_src_v1 = "\
pub fn before() -> .i32'builtin { 1 }
define scale(x) { $x }
pub fn uses_scale() -> .i32'builtin { $scale(5) }
pub fn independent() -> .i32'builtin { 9 }
";
    let macro_src_v2 = "\
pub fn before() -> .i32'builtin { 1 }
define scale(x) { $x + 1 }
pub fn uses_scale() -> .i32'builtin { $scale(5) }
pub fn independent() -> .i32'builtin { 9 }
";
    let mut macro_session = IncrementalFunnelSession::new();
    let _ = macro_session.update(cfg.clone(), files_map(&[("lib.fl", macro_src_v1)]));
    // Inspect DefineUsageIndex invalidation directly on the scanned source.
    let sm =
        rustc_span::source_map::SourceMap::new(rustc_span::source_map::FilePathMapping::empty());
    let _ = sm.new_source_file(rustc_span::FileName::Custom("dummy".into()), " ".into());
    let sf = sm.new_source_file(
        rustc_span::FileName::Custom("macro_demo.fl".into()),
        macro_src_v2.into(),
    );
    let diag = diagnostic::DiagnosticContext::new(&sm);
    let (tokens, symbols, _) = lex::lex(macro_src_v2, sf.start_pos);
    let mut parser = parse::parser::Parser::new(&sm, tokens, symbols, sf.start_pos);
    let _ = parser.parse(&diag);
    let ast = parser.finalize();
    let table = parse::TopLevelSpanTable::from_ast(&ast, macro_src_v2);
    let def_index = macro_expander::DefineUsageIndex::scan(macro_src_v2, Some(&table));
    let invalidated = def_index.invalidated_items_for_define("scale", &table);
    assert_eq!(
        invalidated.len(),
        1,
        "only `uses_scale` should be invalidated by `define scale`, got {invalidated:?} (table={table})"
    );
    // `before` (index 0) and `independent` (last item) must NOT be in `invalidated`.
    assert!(!invalidated.contains(&0));
    assert!(!invalidated.contains(&(table.len() - 1)));
}

#[test]
fn stage4_ast_hash_cuts_off_comments_whitespace_offsets_and_body_only_edits_with_disk_persistence()
{
    let ws = TempWorkspace::new("stage4-disk");
    let disk_cache = DiskPackageCache::new(ws.path("cache"));
    let mut session = IncrementalFunnelSession::new().with_disk_cache(disk_cache);
    let cfg = Stage1Config::new(0, 400, "stage4_demo");

    let src_v1 = "\
pub fn add(x: .i32'builtin, y: .i32'builtin) -> .i32'builtin { x }
pub fn other() -> .i32'builtin { 1 }
";
    let r1 = session
        .update(cfg.clone(), files_map(&[("lib.fl", src_v1)]))
        .unwrap();
    assert_eq!(r1.cutoff, FunnelCutoff::ColdBuild);
    let stage4_key = r1
        .persisted_stage4_key
        .expect("Stage4AstCache must persist to DiskPackageCache");
    let export_key = r1
        .persisted_export_key
        .expect("ResolvedExportSnapshot must persist to DiskPackageCache");
    let reloaded_stage4 = session
        .load_stage4_from_disk(stage4_key)
        .expect("Stage4AstCache must decode cleanly from disk");
    assert_eq!(reloaded_stage4.files.len(), 1);
    assert_eq!(reloaded_stage4.files[0].items.len(), 2);
    let reloaded_export = session
        .load_export_snapshot_from_disk(export_key)
        .expect("ResolvedExportSnapshot must decode cleanly from disk");
    assert!(!reloaded_export.export_slots.is_empty());

    // 1. Leading blank lines, comments, and shifted byte offsets -> Stage 4 Full Cutoff!
    let src_comments = "\
-- Leading comment that shifts every absolute BytePos in the file!


{- Multiline block comment -}
pub fn add(x: .i32'builtin, y: .i32'builtin) -> .i32'builtin {   x   }

-- Trailing comment
pub fn other() -> .i32'builtin { 1 }
";
    let r_comments = session
        .update(cfg.clone(), files_map(&[("lib.fl", src_comments)]))
        .unwrap();
    assert_eq!(r_comments.cutoff, FunnelCutoff::Stage4AstUnchanged);
    assert_eq!(r_comments.stage4.len(), 1);
    assert_eq!(
        r_comments.stage4[0].decision,
        Stage4FileDecision::FullyUnchanged
    );
    assert!(
        r_comments.stage5.is_none(),
        "Stage 4 full cutoff must skip Stage 5 completely"
    );

    // 2. Function body-only edit -> Stage 4 Header Cutoff (resolve/ExportSlot untouched!)
    let src_body_edit = "\
-- Leading comment that shifts every absolute BytePos in the file!


{- Multiline block comment -}
pub fn add(x: .i32'builtin, y: .i32'builtin) -> .i32'builtin {   y   }

-- Trailing comment
pub fn other() -> .i32'builtin { 1 }
";
    let r_body = session
        .update(cfg, files_map(&[("lib.fl", src_body_edit)]))
        .unwrap();
    assert_eq!(
        r_body.stage4[0].decision,
        Stage4FileDecision::BodyOnlyChanged {
            changed_item_indices: vec![0],
        }
    );
    let s5 = r_body.stage5.as_ref().expect("Stage 5 runs for body diff");
    assert!(
        s5.resolve_slots_skipped,
        "Stage 4 Header Cutoff must NOT dirty ExportSlotTable / resolve"
    );
    assert_eq!(s5.export_slots_updated, 0);
    assert_eq!(r_body.cutoff, FunnelCutoff::Stage5OpaqueBodyCutoff);
}

#[test]
fn stage5_hir_alias_rename_opaque_body_transparent_secondary_and_negative_export_cutoffs() {
    // ── 5a. HIR alias-rename cutoff (`use m.target as t1` -> `as t2`) ────────
    {
        let mut session = IncrementalFunnelSession::new();
        let cfg = Stage1Config::new(0, 501, "alias_demo");
        let v1 = "\
mod m {
    pub fn target() -> .i32'builtin { 42 }
}
use m.target as t1;
pub fn caller() -> .i32'builtin { t1() }
";
        let v2 = "\
mod m {
    pub fn target() -> .i32'builtin { 42 }
}
use m.target as t2;
pub fn caller() -> .i32'builtin { t2() }
";
        let r1 = session
            .update(cfg.clone(), files_map(&[("lib.fl", v1)]))
            .unwrap();
        assert_eq!(r1.cutoff, FunnelCutoff::ColdBuild);

        let r2 = session.update(cfg, files_map(&[("lib.fl", v2)])).unwrap();
        assert_eq!(
            r2.cutoff,
            FunnelCutoff::Stage5HirUnchanged,
            "alias-only rename must cut off at Stage 5 HIR hash, got {r2}"
        );
        let s5 = r2.stage5.as_ref().unwrap();
        assert!(
            s5.hir_changes.is_empty(),
            "expected empty HirChangeSet, got {}",
            s5.hir_changes
        );
        assert_eq!(s5.push_marked_delta, 0);
    }

    // ── 5b. Opaque `pub fn` body strong cutoff ──────────────────────────────
    {
        let mut session = IncrementalFunnelSession::new();
        let cfg = Stage1Config::new(0, 502, "opaque_demo");
        let v1 = "pub fn compute(x: .i32'builtin) -> .i32'builtin { x }\n";
        let v2 = "pub fn compute(x: .i32'builtin) -> .i32'builtin { 99 }\n";

        let _ = session
            .update(cfg.clone(), files_map(&[("lib.fl", v1)]))
            .unwrap();
        let compute_decl = session
            .declaration_by_name("compute")
            .expect("`compute` declaration recorded");
        let header_slot = IncrementalFunnelSession::item_header_slot(compute_decl);
        let downstream = SlotKey::Custom(query::DepNode {
            query: "downstream_typecheck",
            key: "uses_compute".into(),
        });
        let _ = session
            .engine()
            .get_or_verify(downstream.clone(), |engine| {
                let fp = engine
                    .read_input::<[u8; 32]>(&header_slot)
                    .unwrap()
                    .map(|(v, _)| v)
                    .unwrap();
                ("checked".to_string(), fp)
            })
            .unwrap();
        assert_eq!(session.node_state(&downstream), Some(NodeState::Clean));

        let r2 = session.update(cfg, files_map(&[("lib.fl", v2)])).unwrap();
        assert_eq!(r2.cutoff, FunnelCutoff::Stage5OpaqueBodyCutoff);
        let s5 = r2.stage5.as_ref().unwrap();
        assert!(s5.hir_changes.header_changed.is_empty());
        assert!(s5.hir_changes.transparent_body_changed.is_empty());
        assert!(s5.hir_changes.opaque_body_changed.contains(&compute_decl));
        assert_eq!(s5.push_marked_delta, 0);
        assert_eq!(
            session.node_state(&downstream),
            Some(NodeState::Clean),
            "opaque pub fn body edit must keep downstream Clean with zero pushes"
        );
    }

    // ── 5c. Transparent `comptime fn` secondary Early Cutoff ────────────────
    {
        let mut session = IncrementalFunnelSession::new();
        let cfg = Stage1Config::new(0, 503, "transparent_demo");
        let v1 = "pub pure comptime fn choose() -> .Type'builtin { .i32'builtin }\n";
        let v2 = "pub pure comptime fn choose() -> .Type'builtin { let t = .i32'builtin; t }\n";

        let _ = session
            .update(cfg.clone(), files_map(&[("lib.fl", v1)]))
            .unwrap();
        let choose_decl = session
            .declaration_by_name("choose")
            .expect("`choose` declaration recorded");
        let body_slot = IncrementalFunnelSession::item_body_slot(choose_decl);
        let eval_slot = SlotKey::Custom(query::DepNode {
            query: "eval_comptime_fn",
            key: "choose".into(),
        });
        let consumer_slot = SlotKey::Custom(query::DepNode {
            query: "typecheck_caller",
            key: "caller_of_choose".into(),
        });

        let eval_runs = Arc::new(AtomicUsize::new(0));
        let consumer_runs = Arc::new(AtomicUsize::new(0));
        {
            let eval_runs = Arc::clone(&eval_runs);
            let body_slot = body_slot.clone();
            session
                .engine()
                .register_provider(eval_slot.clone(), move |engine| {
                    eval_runs.fetch_add(1, Ordering::SeqCst);
                    let _ = engine.read_input::<[u8; 32]>(&body_slot)?;
                    // Both bodies evaluate to identical `Type` = `i32`!
                    Ok(("i32".to_string(), fingerprint_str("type:i32")))
                });
        }
        {
            let consumer_runs = Arc::clone(&consumer_runs);
            let eval_slot = eval_slot.clone();
            let (val, _) = session
                .engine()
                .get_or_verify_result(consumer_slot.clone(), move |engine| {
                    consumer_runs.fetch_add(1, Ordering::SeqCst);
                    let (ty, _) = engine.get::<String>(&eval_slot)?;
                    let fp = fingerprint_str(&format!("checked:{ty}"));
                    Ok((ty, fp))
                })
                .unwrap();
            assert_eq!(val, "i32");
        }
        assert_eq!(eval_runs.load(Ordering::SeqCst), 1);
        assert_eq!(consumer_runs.load(Ordering::SeqCst), 1);

        // Edit transparent `comptime fn` body -> pushes MaybeDirty downstream.
        let r2 = session.update(cfg, files_map(&[("lib.fl", v2)])).unwrap();
        assert_eq!(r2.cutoff, FunnelCutoff::Stage5TransparentBodyPropagated);
        let s5 = r2.stage5.as_ref().unwrap();
        assert!(
            s5.hir_changes
                .transparent_body_changed
                .contains(&choose_decl)
        );
        assert!(s5.push_marked_delta >= 2);
        assert_eq!(session.node_state(&eval_slot), Some(NodeState::MaybeDirty));
        assert_eq!(
            session.node_state(&consumer_slot),
            Some(NodeState::MaybeDirty)
        );

        // Pull `consumer_slot`: `eval_slot` re-runs and returns identical fingerprint,
        // triggering secondary Early Cutoff so `consumer_slot` does NOT recompute!
        let cutoffs_before = session.engine().stats().early_cutoffs;
        let consumer_runs_pull = Arc::clone(&consumer_runs);
        let eval_slot_pull = eval_slot.clone();
        let (val2, _) = session
            .engine()
            .get_or_verify_result(consumer_slot.clone(), move |engine| {
                consumer_runs_pull.fetch_add(1, Ordering::SeqCst);
                let (ty, _) = engine.get::<String>(&eval_slot_pull)?;
                let fp = fingerprint_str(&format!("checked:{ty}"));
                Ok((ty, fp))
            })
            .unwrap();
        assert_eq!(val2, "i32");
        assert_eq!(
            eval_runs.load(Ordering::SeqCst),
            2,
            "transparent body re-evaluated"
        );
        assert_eq!(
            consumer_runs.load(Ordering::SeqCst),
            1,
            "secondary Early Cutoff must prevent downstream consumer recomputation"
        );
        assert!(session.engine().stats().early_cutoffs > cutoffs_before);
        assert_eq!(session.node_state(&consumer_slot), Some(NodeState::Clean));
    }

    // ── 5d. `NegativeExportDep` cutoff on `use m.*;` ────────────────────────
    {
        let mut session = IncrementalFunnelSession::new();
        let cfg = Stage1Config::new(0, 504, "neg_dep_demo");
        let v1 = "\
mod m {
    pub fn keep() -> .i32'builtin { 1 }
}
use m.*;
fn local_foo() -> .i32'builtin { 7 }
pub fn run() -> .i32'builtin { local_foo() }
";
        let _ = session
            .update(cfg.clone(), files_map(&[("lib.fl", v1)]))
            .unwrap();
        let m_slot_id = session
            .module_slot_id("m")
            .unwrap_or_else(|| canonical_module_id(504, "m"));

        // Register a consumer query that subscribes to `NegativeExportSlot(m, "local_foo")`.
        let glob_consumer = SlotKey::Custom(query::DepNode {
            query: "glob_consumer",
            key: "root_uses_m_star".into(),
        });
        let (absent1, _) = session
            .engine()
            .get_or_verify_result(glob_consumer.clone(), |engine| {
                let absent = engine.check_export_absent(m_slot_id, "local_foo")?;
                let fp = fingerprint_str(if absent { "absent" } else { "present" });
                Ok((absent, fp))
            })
            .unwrap();
        assert!(absent1);
        assert_eq!(session.node_state(&glob_consumer), Some(NodeState::Clean));

        // Adding an UNRELATED symbol `extra_bar` to `m` must keep `glob_consumer` Clean!
        let v2 = "\
mod m {
    pub fn keep() -> .i32'builtin { 1 }
    pub fn extra_bar() -> .i32'builtin { 2 }
}
use m.*;
fn local_foo() -> .i32'builtin { 7 }
pub fn run() -> .i32'builtin { local_foo() }
";
        let _ = session
            .update(cfg.clone(), files_map(&[("lib.fl", v2)]))
            .unwrap();
        assert_eq!(
            session.node_state(&glob_consumer),
            Some(NodeState::Clean),
            "adding unrelated symbol `extra_bar` to `m` must NOT dirty `use m.*;` consumer"
        );

        // Adding `pub fn local_foo` to `m` DOES trigger the negative dependency edge!
        let v3 = "\
mod m {
    pub fn keep() -> .i32'builtin { 1 }
    pub fn extra_bar() -> .i32'builtin { 2 }
    pub fn local_foo() -> .i32'builtin { 99 }
}
use m.*;
fn local_foo() -> .i32'builtin { 7 }
pub fn run() -> .i32'builtin { local_foo() }
";
        let _ = session.update(cfg, files_map(&[("lib.fl", v3)])).unwrap();
        assert_eq!(
            session.node_state(&glob_consumer),
            Some(NodeState::MaybeDirty),
            "adding shadowed symbol `local_foo` to `m` must invalidate negative export dep"
        );
        assert!(!session.check_negative_export_dep("m", "local_foo").unwrap());
    }
}

// ===========================================================================
// Part B: All 6 Language Locality Constraints End-to-End via Real `luna` CLI
// ===========================================================================

#[test]
fn locality_constraint_2_public_glob_reexport_rejected_and_local_glob_accepted() {
    let ws = TempWorkspace::new("glob-locality");
    let lib = repo_library();

    // 1. `pub use a.*;` must be rejected with [E4015].
    ws.write("bad/a.fl", "pub fn val() -> i32 { 7 }\n");
    let bad_main = ws.write("bad/main.fl", "pub use a.*;\nfn main() -> i32 { val() }\n");
    let out_bad = run_luna(&[
        "check",
        bad_main.to_str().unwrap(),
        "--sysroot",
        lib.to_str().unwrap(),
        "--build-target",
        "x86_64",
        "linux",
        "64",
    ]);
    assert!(
        !out_bad.status.success(),
        "expected `pub use a.*;` to be rejected"
    );
    let stderr_bad = String::from_utf8_lossy(&out_bad.stderr);
    assert!(
        stderr_bad.contains("E4015"),
        "expected [E4015] for `pub use a.*;`, got:\n{stderr_bad}"
    );

    // 2. Local `use a.*;` (private) is accepted and executes.
    ws.write("good/a.fl", "pub fn val() -> .i32'builtin { 7 }\n");
    let good_main = ws.write(
        "good/main.fl",
        "use a.*;\nfn run() -> .i32'builtin { val() }\n",
    );
    let out_good = run_luna(&[good_main.to_str().unwrap(), "--interpret", "run"]);
    assert!(
        out_good.status.success(),
        "local `use a.*;` failed:\n{}",
        String::from_utf8_lossy(&out_good.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out_good.stdout).trim(),
        "(signed-integer 7)"
    );
}

#[test]
fn locality_constraint_3a_anonymous_impl_module_subtree_orphan_ladder() {
    let ws = TempWorkspace::new("anon-impl-orphan");

    // 1. Anonymous `impl` in unrelated sibling module -> REJECTED [E6005].
    ws.write(
        "sibling/types.fl",
        "pub struct Boxed { val: .i32'builtin, }\n",
    );
    ws.write(
        "sibling/other.fl",
        "use @types.Boxed;\nimpl Boxed { pub fn get(*self) -> .i32'builtin { self.val.* } }\n",
    );
    let sib_main = ws.write(
        "sibling/main.fl",
        "use types.Boxed;\nfn run() -> .i32'builtin { let b = Boxed { val: 5 }; b.get() }\n",
    );
    let out_sib = run_luna(&["check", sib_main.to_str().unwrap()]);
    assert!(
        !out_sib.status.success(),
        "anonymous impl in sibling module must be rejected"
    );
    let stderr_sib = String::from_utf8_lossy(&out_sib.stderr);
    assert!(
        stderr_sib.contains("E6005") || stderr_sib.contains("orphan"),
        "expected orphan error for sibling anonymous impl, got:\n{stderr_sib}"
    );

    // 2. Anonymous `impl` diffusing downward from package root (`main.fl`) -> REJECTED [E6005].
    ws.write(
        "root_diffuse/sub.fl",
        "use @RootBox;\nimpl RootBox { pub fn get(*self) -> .i32'builtin { self.val.* } }\n",
    );
    let root_main = ws.write(
        "root_diffuse/main.fl",
        "pub struct RootBox { val: .i32'builtin, }\nfn run() -> .i32'builtin { let b = RootBox { val: 5 }; b.get() }\n",
    );
    let out_root = run_luna(&["check", root_main.to_str().unwrap()]);
    assert!(
        !out_root.status.success(),
        "anonymous impl diffusing down from package root must be rejected"
    );
    let stderr_root = String::from_utf8_lossy(&out_root.stderr);
    assert!(
        stderr_root.contains("E6005") || stderr_root.contains("orphan"),
        "expected orphan error for root downward diffusion, got:\n{stderr_root}"
    );

    // 3. Anonymous `impl` in non-package-root submodule (`vec/mod.fl` -> `vec/iter.fl`) -> ACCEPTED!
    ws.write(
        "submod_ok/vec/mod.fl",
        "pub struct MyVec { len: .i32'builtin, }\n",
    );
    ws.write(
        "submod_ok/vec/iter.fl",
        "use .MyVec;\nimpl MyVec { pub fn count(*self) -> .i32'builtin { self.len.* } }\n",
    );
    let sub_main = ws.write(
        "submod_ok/main.fl",
        "use vec.MyVec;\nfn run() -> .i32'builtin { let v = MyVec { len: 42 }; v.count() }\n",
    );
    let out_sub = run_luna(&[sub_main.to_str().unwrap(), "--interpret", "run"]);
    assert!(
        out_sub.status.success(),
        "anonymous impl in non-package-root submodule must succeed:\n{}",
        String::from_utf8_lossy(&out_sub.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out_sub.stdout).trim(),
        "(signed-integer 42)"
    );
}

#[test]
fn locality_constraint_3b_named_impl_and_derive_coexist_reexport_and_run_natively() {
    let ws = TempWorkspace::new("named-impl-native");
    let lib = repo_library();

    // Two named impls for the EXACT SAME `(Score, Pair)` in a sibling module,
    // re-exported via `pub use`, dispatched via `.as(name)`, compiled to native x86_64!
    ws.write(
        "proj/model.fl",
        "\
pub struct Pair {
    a: i32,
    b: i32,
}
pub trait Score {
    fn score(*self) -> i32;
}
",
    );
    ws.write(
        "proj/strategies.fl",
        "\
use @model.{Pair, Score};

pub impl:first_score Score for Pair {
    fn score(*self) -> i32 {
        self.a.*
    }
}

pub impl:second_score Score for Pair {
    fn score(*self) -> i32 {
        self.b.*
    }
}
",
    );
    ws.write(
        "proj/exports.fl",
        "pub use @strategies.{first_score, second_score};\n",
    );
    let main_fl = ws.write(
        "proj/main.fl",
        "\
use model.{Pair, Score};
use exports.{first_score, second_score};

fn main() -> i32 {
    let p = Pair { a: 17, b: 25 };
    let x = p.as(first_score).score();
    let y = p.as(second_score).score();
    if x == 17 and y == 25 { 0 } else { 1 }
}
",
    );

    let bin_path = ws.path("proj/named_impl_bin");
    let build = run_luna(&[
        "build",
        main_fl.to_str().unwrap(),
        "--sysroot",
        lib.to_str().unwrap(),
        "-o",
        bin_path.to_str().unwrap(),
    ]);
    assert!(
        build.status.success(),
        "native build with named `impl:name` + `pub use` + `.as(name)` failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    let exec = Command::new(&bin_path)
        .output()
        .expect("failed to execute native binary");
    assert!(
        exec.status.success(),
        "native binary returned non-zero exit status: {:?}",
        exec.status.code()
    );

    // Also verify `derive:name` in a sibling module with explicit `.as(name)` dispatch!
    ws.write(
        "drv/traits.fl",
        "\
pub trait Tag {
    fn tag(*self) -> .i32'builtin;
}
pub struct Item {
    x: .i32'builtin,
}
pub derive fn tag_by_default for Tag {
    fn tag(*self) -> .i32'builtin { 77 }
}
",
    );
    ws.write(
        "drv/other.fl",
        "\
use @traits.{Item, Tag, tag_by_default};
pub derive:custom_tag Tag.use(tag_by_default) for Item;
",
    );
    let drv_main = ws.write(
        "drv/main.fl",
        "\
use traits.{Item, Tag};
use other.custom_tag;
fn run() -> .i32'builtin {
    let it = Item { x: 1 };
    it.as(custom_tag).tag()
}
",
    );
    let drv_out = run_luna(&[drv_main.to_str().unwrap(), "--interpret", "run"]);
    assert!(
        drv_out.status.success(),
        "named `derive:name` failed:\n{}",
        String::from_utf8_lossy(&drv_out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&drv_out.stdout).trim(),
        "(signed-integer 77)"
    );
}

#[test]
fn locality_constraint_4_open_fn_candidate_module_subtree_enforced() {
    let ws = TempWorkspace::new("open-fn-locality");

    // 1. Candidate in unrelated sibling module -> REJECTED.
    ws.write(
        "bad_sib/base.fl",
        "pub fn pick(x: .i32'builtin) -> .i32'builtin;\n",
    );
    ws.write(
        "bad_sib/other.fl",
        "use @base.pick;\nfn pick(case x) -> .i32'builtin { x }\n",
    );
    let bad_sib_main = ws.write(
        "bad_sib/main.fl",
        "use base.pick;\nfn run() -> .i32'builtin { pick(3) }\n",
    );
    let out_bad = run_luna(&["check", bad_sib_main.to_str().unwrap()]);
    assert!(
        !out_bad.status.success(),
        "open fn candidate in unrelated sibling module must be rejected"
    );

    // 2. Candidate diffusing down from package root (`main.fl`) -> REJECTED.
    ws.write(
        "bad_root/sub.fl",
        "use @root_pick;\nfn root_pick(case x) -> .i32'builtin { x }\n",
    );
    let bad_root_main = ws.write(
        "bad_root/main.fl",
        "pub fn root_pick(x: .i32'builtin) -> .i32'builtin;\nfn run() -> .i32'builtin { root_pick(3) }\n",
    );
    let out_bad_root = run_luna(&["check", bad_root_main.to_str().unwrap()]);
    assert!(
        !out_bad_root.status.success(),
        "open fn candidate diffusing down from package root must be rejected"
    );

    // 3. Candidate in non-root submodule (`ops/mod.fl` -> `ops/ext.fl`) -> ACCEPTED & runs!
    ws.write(
        "good_sub/ops/mod.fl",
        "\
pub enum Tag {
    zero,
    one,
}
pub fn classify(x: Tag) -> .i32'builtin;
fn classify(case Tag.zero) -> .i32'builtin { 100 }
",
    );
    ws.write(
        "good_sub/ops/ext.fl",
        "use .Tag;\nuse .classify;\nfn classify(case Tag.one) -> .i32'builtin { 200 }\n",
    );
    let good_sub_main = ws.write(
        "good_sub/main.fl",
        "\
use ops.{Tag, classify};
fn run() -> .i32'builtin {
    if classify(Tag.zero) == 100 and classify(Tag.one) == 200 { 1 } else { 0 }
}
",
    );
    let out_good = run_luna(&[good_sub_main.to_str().unwrap(), "--interpret", "run"]);
    assert!(
        out_good.status.success(),
        "open fn candidate in non-root submodule must succeed:\n{}",
        String::from_utf8_lossy(&out_good.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out_good.stdout).trim(),
        "(signed-integer 1)"
    );
}

#[test]
fn locality_constraint_1_public_interface_self_containment_rejects_placeholders() {
    let ws = TempWorkspace::new("pub-self-contain");

    let bad_param = ws.write(
        "bad_param.fl",
        "pub fn leak_param(x: _) -> .i32'builtin { x }\n",
    );
    let out_param = run_luna(&["check", bad_param.to_str().unwrap()]);
    assert!(
        !out_param.status.success(),
        "`pub fn` with `_` parameter placeholder must be rejected"
    );

    let bad_ret = ws.write(
        "bad_ret.fl",
        "pub fn leak_ret(x: .i32'builtin) -> _ { x }\n",
    );
    let out_ret = run_luna(&["check", bad_ret.to_str().unwrap()]);
    assert!(
        !out_ret.status.success(),
        "`pub fn` with `_` return placeholder must be rejected"
    );

    // Explicit public signature is accepted.
    let good = ws.write(
        "good.fl",
        "pub fn explicit(x: .i32'builtin) -> .i32'builtin { x }\nfn run() -> .i32'builtin { explicit(11) }\n",
    );
    let out_good = run_luna(&[good.to_str().unwrap(), "--interpret", "run"]);
    assert!(
        out_good.status.success(),
        "explicit `pub fn` failed:\n{}",
        String::from_utf8_lossy(&out_good.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out_good.stdout).trim(),
        "(signed-integer 11)"
    );
}

#[test]
fn full_six_package_sysroot_builds_and_runs_natively() {
    let ws = TempWorkspace::new("sysroot-native");
    let lib = repo_library();
    let src = ws.write(
        "app.fl",
        "\
use std.prelude.*;

fn main() -> i32 {
    let total: i32 = 20 + 22;
    if total == 42 { 0 } else { 1 }
}
",
    );
    let bin = ws.path("app_bin");
    let build = run_luna(&[
        "build",
        src.to_str().unwrap(),
        "--sysroot",
        lib.to_str().unwrap(),
        "-o",
        bin.to_str().unwrap(),
    ]);
    assert!(
        build.status.success(),
        "full 6-package sysroot native build failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let exec = Command::new(&bin)
        .output()
        .expect("failed to execute native sysroot binary");
    assert!(
        exec.status.success(),
        "native sysroot binary exited with {:?}",
        exec.status.code()
    );
}

#[test]
fn impl_use_mounts_named_trait_inherent_derive_and_dual_phase_and_runs_natively() {
    let ws = TempWorkspace::new("impl-use-positive");

    // Sibling module defines package-private (non-`pub`) named trait impl,
    // inherent impl, derive:name, and dual-phase runtime + comptime impls.
    ws.write(
        "app/traits.fl",
        "\
pub trait Score {
    fn score(*self) -> .i32'builtin;
}
pub trait Tag {
    fn tag(*self) -> .i32'builtin;
}
pub derive fn tag_by_default for Tag {
    fn tag(*self) -> .i32'builtin { 10 }
}
const ct_phase = { __flurry_comptime_phase: true };
pub trait Dual {
    fn value(*self) -> .i32'builtin;
    ^ct_phase
    pure comptime fn comptime_value(self) -> .i32'builtin;
}
",
    );
    ws.write(
        "app/sorts.fl",
        "\
use @traits.{Score, Tag, tag_by_default, Dual};
use @types.Boxed;

impl:score_impl Score for Boxed {
    fn score(*self) -> .i32'builtin { self.*.x + 5 }
}

impl:box_ops Boxed {
    fn doubled(*self) -> .i32'builtin { self.*.x + self.*.x }
}

derive:tag_impl Tag.use(tag_by_default) for Boxed;

impl:dual_rt Dual for Boxed {
    fn value(*self) -> .i32'builtin { self.*.x + 1 }
}

comptime impl:dual_ct Dual for Boxed {
    pure comptime fn comptime_value(self) -> .i32'builtin { self.x + 2 }
}
",
    );
    ws.write(
        "app/root_impls.fl",
        "\
use @traits.Score;
use @RootItem;

impl:root_score Score for RootItem {
    fn score(*self) -> .i32'builtin { self.*.v + 3 }
}
",
    );
    // `types.fl` mounts `box_ops` directly inside `struct Boxed`, and mounts
    // `score_impl`, `tag_impl`, `dual_rt`, `dual_ct` at module scope.
    // Also defines a local `fn score_impl()` to prove `impl use` binds NO lexical name!
    ws.write(
        "app/types.fl",
        "\
impl use @sorts.{score_impl, tag_impl, dual_rt, dual_ct};

pub struct Boxed {
    x: .i32'builtin,
    impl use @sorts.box_ops;
}

pub fn score_impl() -> .i32'builtin { 1 }
",
    );
    let main_fl = ws.write(
        "app/main.fl",
        "\
use traits.{Score, Tag, Dual};
use types.{Boxed, score_impl};

pub struct RootItem {
    v: .i32'builtin,
}

impl use @root_impls.root_score;

fn generic_score(item: *T) -> .i32'builtin where T :- Score {
    item.score()
}

pure comptime fn compute_ct() -> .i32'builtin {
    let b = Boxed { x: 4 };
    b.comptime_value()
}

const CT_VAL: .i32'builtin = compute_ct();

fn run() -> .i32'builtin {
    let b = Boxed { x: 4 };
    let r = RootItem { v: 7 };
    -- b.score() = 9, generic_score(b.ref) = 9, b.doubled() = 8,
    -- b.tag() = 10, b.value() = 5, CT_VAL = 6, r.score() = 10, score_impl() = 1
    -- Sum = 58
    b.score() + generic_score(b.ref) + b.doubled() + b.tag() + b.value() + CT_VAL + r.score() + score_impl()
}

fn main() -> .i32'builtin {
    if run() == 58 { 0 } else { 1 }
}
",
    );

    let lib = repo_library();
    let interp = run_luna(&[
        main_fl.to_str().unwrap(),
        "--sysroot",
        lib.to_str().unwrap(),
        "--build-target",
        "x86_64",
        "linux",
        "64",
        "--interpret",
        "run",
    ]);
    assert!(
        interp.status.success(),
        "`impl use` interpret failed:\n{}",
        String::from_utf8_lossy(&interp.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&interp.stdout).trim(),
        "(signed-integer 58)"
    );

    let bin = ws.path("impl_use_bin");
    let build = run_luna(&[
        "build",
        main_fl.to_str().unwrap(),
        "--sysroot",
        lib.to_str().unwrap(),
        "-o",
        bin.to_str().unwrap(),
    ]);
    assert!(
        build.status.success(),
        "`impl use` native build failed:\n{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let exec = Command::new(&bin)
        .output()
        .expect("failed to execute native impl_use binary");
    assert!(
        exec.status.success(),
        "native impl_use binary exited with {:?}",
        exec.status.code()
    );
}

#[test]
fn impl_use_enforces_visibility_locality_coherence_and_syntax_boundaries() {
    let ws = TempWorkspace::new("impl-use-negative");

    let assert_rejected = |label: &str, entry: &PathBuf, expected_substr: &str| {
        let out = run_luna(&["check", entry.to_str().unwrap()]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success(),
            "expected `{label}` to be rejected, but `luna check` succeeded!"
        );
        assert!(
            stderr.contains(expected_substr),
            "expected `{label}` error to contain `{expected_substr}`, got:\n{stderr}"
        );
    };

    // 1. Mounting a `pub impl:name` must be rejected ("不再单独导出").
    ws.write(
        "pub_target/types.fl",
        "pub trait Score { fn score(*self) -> .i32'builtin; }\npub struct Boxed { x: .i32'builtin }\nimpl use @sorts.pub_score;\n",
    );
    ws.write(
        "pub_target/sorts.fl",
        "use @types.{Score, Boxed};\npub impl:pub_score Score for Boxed { fn score(*self) -> .i32'builtin { self.x } }\n",
    );
    let e1 = ws.write(
        "pub_target/main.fl",
        "use types.{Score, Boxed};\nfn run() -> .i32'builtin { let b = Boxed { x: 1 }; b.score() }\n",
    );
    assert_rejected(
        "pub impl target",
        &e1,
        "cannot mount public named implementation",
    );

    // 2. Unauthorized sibling module mounting an impl for a type/trait in another sibling -> REJECTED.
    ws.write(
        "rogue_mod/types.fl",
        "pub trait Score { fn score(*self) -> .i32'builtin; }\npub struct Boxed { x: .i32'builtin }\n",
    );
    ws.write(
        "rogue_mod/sorts.fl",
        "use @types.{Score, Boxed};\nimpl:s Score for Boxed { fn score(*self) -> .i32'builtin { self.x } }\n",
    );
    ws.write("rogue_mod/rogue.fl", "impl use @sorts.s;\n");
    let e2 = ws.write(
        "rogue_mod/main.fl",
        "use types.{Score, Boxed};\nfn run() -> .i32'builtin { 0 }\n",
    );
    assert_rejected("rogue sibling mount", &e2, "orphan implementation");

    // 3. Child module of package root mounting impl for a root-defined type -> REJECTED.
    ws.write(
        "root_diffuse/sorts.fl",
        "use @RootScore;\nuse @RootTy;\nimpl:rs RootScore for RootTy { fn score(*self) -> .i32'builtin { self.x } }\n",
    );
    ws.write("root_diffuse/child.fl", "impl use @sorts.rs;\n");
    let e3 = ws.write(
        "root_diffuse/main.fl",
        "pub trait RootScore { fn score(*self) -> .i32'builtin; }\npub struct RootTy { x: .i32'builtin }\nfn run() -> .i32'builtin { 0 }\n",
    );
    assert_rejected("child of package root mount", &e3, "orphan implementation");

    // 4. Coherence overlap between anonymous impl and mounted `impl use` -> REJECTED.
    ws.write(
        "overlap/types.fl",
        "\
pub trait Score { fn score(*self) -> .i32'builtin; }
pub struct Boxed { x: .i32'builtin }
impl Score for Boxed { fn score(*self) -> .i32'builtin { self.x } }
impl use @sorts.dup_score;
",
    );
    ws.write(
        "overlap/sorts.fl",
        "use @types.{Score, Boxed};\nimpl:dup_score Score for Boxed { fn score(*self) -> .i32'builtin { self.x + 1 } }\n",
    );
    let e4 = ws.write(
        "overlap/main.fl",
        "use types.{Score, Boxed};\nfn run() -> .i32'builtin { 0 }\n",
    );
    assert_rejected(
        "coherence overlap",
        &e4,
        "implementation overlap is not provably disjoint",
    );

    // 5. Duplicate `impl use` of the same named impl -> REJECTED.
    ws.write(
        "dup_mount/types.fl",
        "\
pub trait Score { fn score(*self) -> .i32'builtin; }
pub struct Boxed { x: .i32'builtin }
impl use @sorts.s;
impl use @sorts.s;
",
    );
    ws.write(
        "dup_mount/sorts.fl",
        "use @types.{Score, Boxed};\nimpl:s Score for Boxed { fn score(*self) -> .i32'builtin { self.x } }\n",
    );
    let e5 = ws.write(
        "dup_mount/main.fl",
        "use types.{Score, Boxed};\nfn run() -> .i32'builtin { 0 }\n",
    );
    assert_rejected("duplicate impl use", &e5, "already mounted");

    // 6. Explicitly selecting a mounted impl via `.as(name)` -> REJECTED.
    ws.write(
        "as_mounted/types.fl",
        "\
pub trait Score { fn score(*self) -> .i32'builtin; }
pub struct Boxed { x: .i32'builtin }
impl use @sorts.s;
",
    );
    ws.write(
        "as_mounted/sorts.fl",
        "use @types.{Score, Boxed};\nimpl:s Score for Boxed { fn score(*self) -> .i32'builtin { self.x } }\n",
    );
    let e6 = ws.write(
        "as_mounted/main.fl",
        "use types.{Score, Boxed};\nuse sorts.s;\nfn run() -> .i32'builtin { let b = Boxed { x: 1 }; b.as(s).score() }\n",
    );
    assert_rejected(
        "explicit .as on mounted impl",
        &e6,
        "mounted via `impl use`",
    );

    // 7. `impl use` inside `struct Foo` targeting unrelated `struct Bar` -> REJECTED.
    ws.write(
        "wrong_enclosing/types.fl",
        "\
pub trait Score { fn score(*self) -> .i32'builtin; }
pub struct Bar { x: .i32'builtin }
pub struct Foo {
    y: .i32'builtin,
    impl use @sorts.bar_score;
}
",
    );
    ws.write(
        "wrong_enclosing/sorts.fl",
        "use @types.{Score, Bar};\nimpl:bar_score Score for Bar { fn score(*self) -> .i32'builtin { self.x } }\n",
    );
    let e7 = ws.write(
        "wrong_enclosing/main.fl",
        "use types.{Score, Foo, Bar};\nfn run() -> .i32'builtin { 0 }\n",
    );
    assert_rejected(
        "wrong enclosing struct target",
        &e7,
        "inside `Foo` can only mount",
    );

    // 8. Non-impl target (`fn`) -> REJECTED.
    ws.write("non_impl/other.fl", "fn helper() -> .i32'builtin { 1 }\n");
    let e8 = ws.write(
        "non_impl/main.fl",
        "impl use @other.helper;\nfn run() -> .i32'builtin { 0 }\n",
    );
    assert_rejected("non-impl target", &e8, "requires a named `impl:name`");

    // 9. Disallowed syntax forms: glob, alias, pub, comptime, inside fn body, inside impl body.
    for (name, body, needle) in [
        ("glob", "impl use @sorts.*;", "wildcard"),
        ("alias", "impl use @sorts.ops as o;", "alias"),
        ("pub", "pub impl use @sorts.ops;", "visibility"),
        ("comptime", "comptime impl use @sorts.ops;", "comptime"),
        (
            "fn_body",
            "fn f() -> .i32'builtin { impl use @sorts.ops; 0 }",
            "not inside a block expression",
        ),
        (
            "impl_body",
            "impl Boxed { impl use @sorts.ops; }",
            "only allowed at module scope",
        ),
    ] {
        let entry = ws.write(
            &format!("syn_{name}/main.fl"),
            &format!(
                "pub struct Boxed {{ x: .i32'builtin }}\n{body}\nfn run() -> .i32'builtin {{ 0 }}\n"
            ),
        );
        ws.write(
            &format!("syn_{name}/sorts.fl"),
            "use @Boxed;\nimpl:ops Boxed { fn id(*self) -> .i32'builtin { self.x } }\n",
        );
        assert_rejected(name, &entry, needle);
    }
}

#[test]
fn impl_use_cross_package_export_and_incremental_early_cutoff() {
    // ── Part 1: Multi-package canonical export + warm world-cache parity ────
    let ws = TempWorkspace::new("impl-use-cross-pkg");
    let cache_dir = ws.path("cache");

    // Upstream `pkg_a`: `types.fl` mounts package-private `impl:item_score`
    // and `impl:item_ops` from sibling `impls.fl`. `lib.fl` re-exports ONLY
    // `Item` and `Score` (the impl names are NOT `pub` and NOT exported!).
    ws.write(
        "pkg_a/types.fl",
        "\
impl use @impls.item_score;

pub trait Score {
    fn score(*self) -> .i32'builtin;
}

pub struct Item {
    x: .i32'builtin,
    impl use @impls.item_ops;
}
",
    );
    ws.write(
        "pkg_a/impls.fl",
        "\
use @types.{Score, Item};

impl:item_score Score for Item {
    fn score(*self) -> .i32'builtin { self.x + 10 }
}

impl:item_ops Item {
    fn bump(*self) -> .i32'builtin { self.x + 1 }
}

pub impl:public_only Score for Item {
    fn score(*self) -> .i32'builtin { self.x + 99 }
}
",
    );
    let pkg_a_lib = ws.write(
        "pkg_a/lib.fl",
        "pub use types.{Score, Item};\npub use impls.public_only;\n",
    );
    let pkg_b_main = ws.write(
        "pkg_b/main.fl",
        "\
use pkg_a.{Score, Item};

fn run() -> .i32'builtin {
    let it = Item { x: 5 };
    it.score() + it.bump()
}
",
    );

    let run_args = [
        "--packages-v1",
        "--package",
        "0",
        "0",
        "pkg_b",
        pkg_b_main.to_str().unwrap(),
        "--package",
        "1",
        "1",
        "pkg_a",
        pkg_a_lib.to_str().unwrap(),
        "--primary",
        "0",
        "--dependency",
        "0",
        "pkg_a",
        "1",
        "--cache-dir",
        cache_dir.to_str().unwrap(),
        "--interpret",
        "run",
    ];
    let cold = run_luna(&run_args);
    assert!(
        cold.status.success(),
        "cross-package `impl use` cold run failed:\n{}",
        String::from_utf8_lossy(&cold.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&cold.stdout).trim(),
        "(signed-integer 21)"
    );

    // Warm run reusing `pkg_a` VerifiedUpstream + UpstreamDeclarationWorld cache!
    let warm = run_luna(&run_args);
    assert!(
        warm.status.success(),
        "cross-package `impl use` warm run failed:\n{}",
        String::from_utf8_lossy(&warm.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&warm.stdout).trim(),
        "(signed-integer 21)"
    );

    // Downstream trying to mount upstream's `pub impl:public_only` via `impl use` -> REJECTED!
    let bad_cross_mount = ws.write(
        "pkg_b_bad/main.fl",
        "impl use pkg_a.public_only;\nfn run() -> .i32'builtin { 0 }\n",
    );
    let out_bad_cross = run_luna(&[
        "--packages-v1",
        "--package",
        "0",
        "0",
        "pkg_b_bad",
        bad_cross_mount.to_str().unwrap(),
        "--package",
        "1",
        "1",
        "pkg_a",
        pkg_a_lib.to_str().unwrap(),
        "--primary",
        "0",
        "--dependency",
        "0",
        "pkg_a",
        "1",
        "--emit",
        "nir",
    ]);
    assert!(
        !out_bad_cross.status.success(),
        "cross-package `impl use` must be rejected\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out_bad_cross.stdout),
        String::from_utf8_lossy(&out_bad_cross.stderr),
    );
    assert!(
        String::from_utf8_lossy(&out_bad_cross.stderr).contains("same package"),
        "expected same-package diagnostic, got:\n{}",
        String::from_utf8_lossy(&out_bad_cross.stderr)
    );

    // Downstream trying to import the package-private mounted impl name -> REJECTED!
    let bad_priv_import = ws.write(
        "pkg_b_priv/main.fl",
        "use pkg_a.impls.item_score;\nfn run() -> .i32'builtin { 0 }\n",
    );
    let out_bad_priv = run_luna(&[
        "--packages-v1",
        "--package",
        "0",
        "0",
        "pkg_b_priv",
        bad_priv_import.to_str().unwrap(),
        "--package",
        "1",
        "1",
        "pkg_a",
        pkg_a_lib.to_str().unwrap(),
        "--primary",
        "0",
        "--dependency",
        "0",
        "pkg_a",
        "1",
        "--emit",
        "nir",
    ]);
    assert!(
        !out_bad_priv.status.success(),
        "mounted package-private impl name must not be importable from downstream packages"
    );

    // ── Part 2: Stage 4/5 Early Cutoff on mounted impl body-only edit ───────
    let mut session = IncrementalFunnelSession::new();
    let cfg = Stage1Config::new(0, 991, "impl_use_cutoff");
    let types_v1 = "\
impl use @sorts.score_a;
pub trait Score { fn score(*self) -> .i32'builtin; }
pub struct Boxed { x: .i32'builtin }
";
    let sorts_v1 = "\
use @types.{Score, Boxed};
impl:score_a Score for Boxed {
    fn score(*self) -> .i32'builtin { self.x + 1 }
}
impl:score_b Score for Boxed {
    fn score(*self) -> .i32'builtin { self.x + 2 }
}
";
    let lib_src = "pub use types.{Score, Boxed};\n";

    let r1 = session
        .update(
            cfg.clone(),
            files_map(&[
                ("lib.fl", lib_src),
                ("types.fl", types_v1),
                ("sorts.fl", sorts_v1),
            ]),
        )
        .unwrap();
    assert_eq!(r1.cutoff, FunnelCutoff::ColdBuild);

    // Edit ONLY the method body of `score_a` in `sorts.fl`:
    // Stage 5 must hit OpaqueBodyCutoff (`types` module header stays 100% clean!).
    let sorts_v2 = "\
use @types.{Score, Boxed};
impl:score_a Score for Boxed {
    fn score(*self) -> .i32'builtin { self.x + 99 }
}
impl:score_b Score for Boxed {
    fn score(*self) -> .i32'builtin { self.x + 2 }
}
";
    let r2 = session
        .update(
            cfg.clone(),
            files_map(&[
                ("lib.fl", lib_src),
                ("types.fl", types_v1),
                ("sorts.fl", sorts_v2),
            ]),
        )
        .unwrap();
    assert_eq!(
        r2.cutoff,
        FunnelCutoff::Stage5OpaqueBodyCutoff,
        "body-only edit of mounted `impl:name` must hit Stage 5 OpaqueBodyCutoff, got {r2}"
    );
    let s5_body = r2.stage5.as_ref().unwrap();
    assert!(
        s5_body.hir_changes.header_changed.is_empty(),
        "body-only edit must not perturb any module or struct header hash: {}",
        s5_body.hir_changes
    );

    // Now switch `types.fl` from `impl use @sorts.score_a;` to `impl use @sorts.score_b;`:
    // `types` module header hash MUST change!
    let types_v2 = "\
impl use @sorts.score_b;
pub trait Score { fn score(*self) -> .i32'builtin; }
pub struct Boxed { x: .i32'builtin }
";
    let r3 = session
        .update(
            cfg,
            files_map(&[
                ("lib.fl", lib_src),
                ("types.fl", types_v2),
                ("sorts.fl", sorts_v2),
            ]),
        )
        .unwrap();
    let s5_retarget = r3.stage5.as_ref().unwrap();
    assert!(
        !s5_retarget.hir_changes.header_changed.is_empty(),
        "retargeting `impl use` must mark the mounting module header dirty"
    );
}
