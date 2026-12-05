//! Five-stage incremental filter funnel connecting package-level Merkle checks,
//! intra-package FS topology checks, localized source diffing / single-item
//! re-parsing, Stage 4 AST header/body hashing, and Stage 5 HIR semantic
//! hashing + Push-Pull `QueryEngine` Early Cutoff.
//!
//! Architecture reference: `docs/compilation/incremental-architecture.md` §二.2.

use crate::package_cache::{
    ArtifactKind, DiskPackageCache, PackageSnapshotKey, ResolvedExportSnapshot, Sha256,
    Stage4AstCacheSnapshot, decode_resolved_export_snapshot, decode_stage4_ast_cache,
    derive_resolved_export_key, derive_stage4_ast_key, encode_resolved_export_snapshot,
    encode_stage4_ast_cache,
};
use diagnostic::DiagnosticContext;
use elaboration::program::{HirChangeSet, compute_package_item_hashes, diff_hir_changes};
use interface::{CompilerConfig, CompilerInstance, Session};
use macro_expander::{
    DefineUsageIndex, MacroFingerprintSet, MacroId, scan_static_raw_macro_delimiter,
};
use parse::{AstFileHashes, TopLevelDiff, TopLevelSpanTable, hash_file_ast, reparse_incremental};
use query::{
    Fingerprint, IncrementalStats, NodeState, PushPullEngine, SlotKey, WorkArenaScope,
    WorkArenaStats,
};
use resolve::{ExportSlotKey, NegativeExportDep};
use rustc_span::source_map::{FilePathMapping, SourceMap};
use rustc_span::{BytePos, FileName};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Deterministic Canonical Slot ID Helpers & S-Expression Formatting
// ---------------------------------------------------------------------------

/// Compute a deterministic 64-bit module slot identifier from a canonical
/// dot-separated module path (e.g. `""` for package root, `"m"`, `"vec.iter"`).
pub fn canonical_module_id(package_identity: u64, module_path: &str) -> u64 {
    let mut hasher = Sha256::new();
    hasher.update_str("flurry:funnel:module-slot:v1");
    hasher.update_u64(package_identity);
    hasher.update_str(module_path);
    let digest = hasher.finalize();
    u64::from_le_bytes(digest[..8].try_into().expect("8-byte prefix"))
}

/// Compute a deterministic 64-bit macro slot identifier from [`MacroId`].
pub fn canonical_macro_slot_id(id: MacroId) -> u64 {
    ((id.package as u64) << 32) | (id.local as u64)
}

fn escape_sexp(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

fn hex_digest(digest: &[u8; 32]) -> String {
    PackageSnapshotKey(*digest).to_hex()
}

fn fingerprint_from_bytes(bytes: &[u8]) -> Fingerprint {
    Sha256::hash(bytes)
}

// ---------------------------------------------------------------------------
// Public Funnel Input & Telemetry Types (with Lisp S-Expression Display)
// ---------------------------------------------------------------------------

/// Stage 1 package-level configuration inputs participating in coarse cutoff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stage1Config {
    pub package_id: u32,
    pub package_identity: u64,
    pub package_name: String,
    /// Digest of the package dependency graph topology.
    pub dependency_topology_hash: [u8; 32],
    /// Target pointer width (or `None` for target-independent frontend queries).
    pub target_pointer_bits: Option<u32>,
    /// Current `build.*` key-value configuration map (both tracked and untracked keys).
    pub build_config: BTreeMap<String, String>,
    /// Per-macro dependency closure fingerprints (`scripts/` fine-grained tracking).
    pub macro_fingerprints: MacroFingerprintSet,
    /// Closed-upstream Merkle [`PackageSnapshotKey`], if any.
    pub upstream_snapshot_key: Option<PackageSnapshotKey>,
}

impl Stage1Config {
    pub fn new(package_id: u32, package_identity: u64, package_name: impl Into<String>) -> Self {
        Self {
            package_id,
            package_identity,
            package_name: package_name.into(),
            dependency_topology_hash: [0u8; 32],
            target_pointer_bits: Some(64),
            build_config: BTreeMap::new(),
            macro_fingerprints: MacroFingerprintSet::new(),
            upstream_snapshot_key: None,
        }
    }

    pub fn with_build_key(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.build_config.insert(key.into(), value.into());
        self
    }

    pub fn with_upstream_key(mut self, key: PackageSnapshotKey) -> Self {
        self.upstream_snapshot_key = Some(key);
        self
    }

    pub fn with_target_bits(mut self, bits: Option<u32>) -> Self {
        self.target_pointer_bits = bits;
        self
    }

    pub fn with_topology_hash(mut self, digest: [u8; 32]) -> Self {
        self.dependency_topology_hash = digest;
        self
    }

    pub fn with_macro_fingerprints(mut self, fps: MacroFingerprintSet) -> Self {
        self.macro_fingerprints = fps;
        self
    }
}

/// Identifies the exact stage where incremental execution achieved Early Cutoff
/// or completed full propagation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FunnelCutoff {
    /// Initial build in a fresh session (no prior snapshot).
    ColdBuild,
    /// Stage 1 Early Cutoff: package inputs, tracked `build.*` keys, macros,
    /// upstream Merkle key, and source files are all unchanged.
    Stage1PackageUnchanged,
    /// Stage 4 Full Early Cutoff: only comments, whitespace, blank lines, or
    /// absolute byte-offset shifts changed (`file_header_hash` & `file_body_hash` identical).
    Stage4AstUnchanged,
    /// Stage 5 Alias/Order Noise Cutoff: AST changed (e.g., `use ... as` alias
    /// rename), but post-`DefId` HIR semantic hashes & export slots are identical.
    Stage5HirUnchanged,
    /// Stage 5 Strong Early Cutoff: only `Opaque` item bodies changed; zero
    /// downstream dirty marks were pushed into `PushPullEngine`.
    Stage5OpaqueBodyCutoff,
    /// Stage 5 Transparent Body Propagation: `Transparent` item bodies changed
    /// (header unchanged); `MaybeDirty` pushed to dependents for Pull-phase
    /// secondary Early Cutoff verification.
    Stage5TransparentBodyPropagated,
    /// Stage 5 Header / Topology Propagation: headers, exports, impl slots,
    /// macros, or tracked build keys changed and propagated downstream.
    Stage5HeaderPropagated,
}

impl FunnelCutoff {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ColdBuild => "cold-build",
            Self::Stage1PackageUnchanged => "stage1-package-unchanged",
            Self::Stage4AstUnchanged => "stage4-ast-unchanged",
            Self::Stage5HirUnchanged => "stage5-hir-unchanged",
            Self::Stage5OpaqueBodyCutoff => "stage5-opaque-body-cutoff",
            Self::Stage5TransparentBodyPropagated => "stage5-transparent-body-propagated",
            Self::Stage5HeaderPropagated => "stage5-header-propagated",
        }
    }

    /// Returns `true` if downstream consumers were completely insulated (zero downstream
    /// recomputation required without even pushing `MaybeDirty`).
    pub fn is_strong_cutoff(self) -> bool {
        matches!(
            self,
            Self::Stage1PackageUnchanged
                | Self::Stage4AstUnchanged
                | Self::Stage5HirUnchanged
                | Self::Stage5OpaqueBodyCutoff
        )
    }
}

impl fmt::Display for FunnelCutoff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Stage 1 package-level check telemetry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stage1Report {
    pub cutoff: bool,
    pub topology_changed: bool,
    pub target_changed: bool,
    pub upstream_changed: bool,
    pub changed_tracked_build_keys: Vec<String>,
    pub changed_untracked_build_keys: Vec<String>,
    pub changed_macros: Vec<MacroId>,
}

impl Stage1Report {
    pub fn has_metadata_changes(&self) -> bool {
        self.topology_changed
            || self.target_changed
            || self.upstream_changed
            || !self.changed_tracked_build_keys.is_empty()
            || !self.changed_macros.is_empty()
    }
}

impl fmt::Display for Stage1Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(stage1 (cutoff {}) (topology-changed {}) (target-changed {}) (upstream-changed {}) (tracked-build-changed",
            self.cutoff, self.topology_changed, self.target_changed, self.upstream_changed
        )?;
        for key in &self.changed_tracked_build_keys {
            write!(f, " \"{}\"", escape_sexp(key))?;
        }
        f.write_str(") (untracked-build-ignored")?;
        for key in &self.changed_untracked_build_keys {
            write!(f, " \"{}\"", escape_sexp(key))?;
        }
        f.write_str(") (macros-changed")?;
        for id in &self.changed_macros {
            write!(f, " {id}")?;
        }
        f.write_str("))")
    }
}

/// Stage 2 intra-package filesystem diff classification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stage2FsChange {
    Unchanged,
    ContentOnly {
        changed_files: Vec<PathBuf>,
    },
    TopologyChanged {
        added_files: Vec<PathBuf>,
        removed_files: Vec<PathBuf>,
        changed_files: Vec<PathBuf>,
    },
}

impl Stage2FsChange {
    pub fn is_unchanged(&self) -> bool {
        matches!(self, Self::Unchanged)
    }

    pub fn is_topology_changed(&self) -> bool {
        matches!(self, Self::TopologyChanged { .. })
    }

    pub fn dirty_files(&self) -> Vec<&Path> {
        match self {
            Self::Unchanged => Vec::new(),
            Self::ContentOnly { changed_files } => {
                changed_files.iter().map(PathBuf::as_path).collect()
            }
            Self::TopologyChanged {
                added_files,
                changed_files,
                ..
            } => added_files
                .iter()
                .chain(changed_files.iter())
                .map(PathBuf::as_path)
                .collect(),
        }
    }
}

impl fmt::Display for Stage2FsChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unchanged => f.write_str("(stage2 unchanged)"),
            Self::ContentOnly { changed_files } => {
                f.write_str("(stage2 (content-only")?;
                for path in changed_files {
                    write!(f, " \"{}\"", escape_sexp(&path.to_string_lossy()))?;
                }
                f.write_str("))")
            }
            Self::TopologyChanged {
                added_files,
                removed_files,
                changed_files,
            } => {
                f.write_str("(stage2 (topology-changed (added")?;
                for path in added_files {
                    write!(f, " \"{}\"", escape_sexp(&path.to_string_lossy()))?;
                }
                f.write_str(") (removed")?;
                for path in removed_files {
                    write!(f, " \"{}\"", escape_sexp(&path.to_string_lossy()))?;
                }
                f.write_str(") (changed")?;
                for path in changed_files {
                    write!(f, " \"{}\"", escape_sexp(&path.to_string_lossy()))?;
                }
                f.write_str(")))")
            }
        }
    }
}

/// Stage 3 per-file localized macro & incremental re-parse telemetry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stage3FileReport {
    pub rel_path: PathBuf,
    pub diff: TopLevelDiff,
    pub reused_unchanged_items: bool,
    pub reused_item_count: usize,
    pub total_items: usize,
    pub changed_defines: Vec<String>,
    pub affected_define_items: Vec<usize>,
    pub raw_macro_delimiters_scanned: usize,
    pub parse_ok: bool,
}

impl fmt::Display for Stage3FileReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(stage3-file (path \"{}\") (diff {}) (reused {}) (reused-items {}) (total-items {}) (changed-defines",
            escape_sexp(&self.rel_path.to_string_lossy()),
            self.diff,
            self.reused_unchanged_items,
            self.reused_item_count,
            self.total_items
        )?;
        for name in &self.changed_defines {
            write!(f, " \"{}\"", escape_sexp(name))?;
        }
        f.write_str(") (affected-define-items")?;
        for idx in &self.affected_define_items {
            write!(f, " {idx}")?;
        }
        write!(
            f,
            ") (raw-delimiters {}) (parse-ok {}))",
            self.raw_macro_delimiters_scanned, self.parse_ok
        )
    }
}

/// Stage 4 per-file AST header/body hash cutoff classification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stage4FileDecision {
    NewFile,
    /// Both `file_header_hash` and `file_body_hash` matched (comments/whitespace/offset-only).
    FullyUnchanged,
    /// `file_header_hash` matched, only item bodies changed -> `resolve`/`ExportSlot`/`ImplSlot` skipped!
    BodyOnlyChanged {
        changed_item_indices: Vec<usize>,
    },
    /// `file_header_hash` changed -> must re-resolve exports and impl slots.
    HeaderChanged {
        changed_header_items: Vec<usize>,
        changed_body_items: Vec<usize>,
    },
}

impl fmt::Display for Stage4FileDecision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NewFile => f.write_str("new-file"),
            Self::FullyUnchanged => f.write_str("fully-unchanged"),
            Self::BodyOnlyChanged {
                changed_item_indices,
            } => {
                f.write_str("(body-only-changed")?;
                for idx in changed_item_indices {
                    write!(f, " {idx}")?;
                }
                f.write_str(")")
            }
            Self::HeaderChanged {
                changed_header_items,
                changed_body_items,
            } => {
                f.write_str("(header-changed (headers")?;
                for idx in changed_header_items {
                    write!(f, " {idx}")?;
                }
                f.write_str(") (bodies")?;
                for idx in changed_body_items {
                    write!(f, " {idx}")?;
                }
                f.write_str("))")
            }
        }
    }
}

/// Stage 4 per-file AST semantic hash telemetry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stage4FileReport {
    pub rel_path: PathBuf,
    pub decision: Stage4FileDecision,
    pub file_header_hash: [u8; 32],
    pub file_body_hash: [u8; 32],
}

impl fmt::Display for Stage4FileReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(stage4-file (path \"{}\") (decision {}) (header \"{}\") (body \"{}\"))",
            escape_sexp(&self.rel_path.to_string_lossy()),
            self.decision,
            hex_digest(&self.file_header_hash),
            hex_digest(&self.file_body_hash)
        )
    }
}

/// Stage 5 HIR semantic diff, ExportSlot/NegativeExportDep, and Push-Pull telemetry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stage5Report {
    /// `true` when Stage 4 Header Cutoff kept `ExportSlotTable` & `ImplSlot` untouched.
    pub resolve_slots_skipped: bool,
    pub export_slots_updated: usize,
    pub exported_traits_updated: usize,
    pub negative_export_dep_count: usize,
    pub hir_changes: HirChangeSet,
    pub push_marked_delta: u64,
    pub engine_stats: IncrementalStats,
    pub arena_stats: WorkArenaStats,
}

impl fmt::Display for Stage5Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(stage5 (resolve-slots-skipped {}) (export-slots-updated {}) (exported-traits-updated {}) (negative-export-deps {}) (push-marked-delta {}) (hir-changes {}) (engine {}) (arena {}))",
            self.resolve_slots_skipped,
            self.export_slots_updated,
            self.exported_traits_updated,
            self.negative_export_dep_count,
            self.push_marked_delta,
            self.hir_changes,
            self.engine_stats,
            self.arena_stats
        )
    }
}

/// Complete structured telemetry report for one incremental update pass through
/// all 5 funnel stages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FunnelReport {
    pub revision: u64,
    pub cutoff: FunnelCutoff,
    pub stage1: Stage1Report,
    pub stage2: Stage2FsChange,
    pub stage3: Vec<Stage3FileReport>,
    pub stage4: Vec<Stage4FileReport>,
    pub stage5: Option<Stage5Report>,
    pub persisted_stage4_key: Option<PackageSnapshotKey>,
    pub persisted_export_key: Option<PackageSnapshotKey>,
}

impl fmt::Display for FunnelReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(funnel-report (revision {}) (cutoff {}) {} {} (stage3",
            self.revision, self.cutoff, self.stage1, self.stage2
        )?;
        for entry in &self.stage3 {
            write!(f, " {entry}")?;
        }
        f.write_str(") (stage4")?;
        for entry in &self.stage4 {
            write!(f, " {entry}")?;
        }
        f.write_str(") (stage5 ")?;
        match &self.stage5 {
            Some(s5) => write!(f, "{s5}")?,
            None => f.write_str("skipped")?,
        }
        f.write_str("))")
    }
}

// ---------------------------------------------------------------------------
// Internal Cached File State
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct CachedFileState {
    source: String,
    content_hash: [u8; 32],
    /// AST rebased to `BytePos(1)` so it can be rebased cleanly into any `SourceMap`.
    ast: parse::ast::Ast,
    span_table: TopLevelSpanTable,
    ast_hashes: AstFileHashes,
    define_index: DefineUsageIndex,
}

// ---------------------------------------------------------------------------
// IncrementalFunnelSession
// ---------------------------------------------------------------------------

/// Stateful 5-stage incremental compilation session connecting:
/// 1. Stage 1: package topology, target, tracked `build.*` keys, per-macro closures, upstream Merkle key.
/// 2. Stage 2: intra-package FS topology vs content-only edit detection.
/// 3. Stage 3: localized `TopLevelSpanTable` diffing, `DefineUsageIndex`, and single-item re-parsing.
/// 4. Stage 4: comment/whitespace/offset-stripped `HeaderAstHash` / `BodyAstHash` Early Cutoff.
/// 5. Stage 5: `ExportSlotTable`, `NegativeExportDep`, `hir::hash` Opaque/Transparent diffing,
///    and `query::PushPullEngine` Push-Pull Early Cutoff.
pub struct IncrementalFunnelSession {
    revision: u64,
    prev_stage1: Option<Stage1Config>,
    tracked_build_keys: BTreeSet<String>,
    files: BTreeMap<PathBuf, CachedFileState>,
    /// Canonical `(module_slot_id, symbol_name) -> (fingerprint, is_trait)`.
    export_slots: BTreeMap<(u64, String), ([u8; 32], bool)>,
    /// Canonical `module_slot_id -> exported_traits_fingerprint`.
    exported_traits: BTreeMap<u64, [u8; 32]>,
    /// Canonical `module_path -> module_slot_id` (e.g. `""`, `"m"`, `"vec.iter"`).
    module_slot_ids: BTreeMap<String, u64>,
    /// Last resolved negative export dependencies from `ModuleTree`.
    negative_export_deps: BTreeMap<resolve::ScopeId, BTreeSet<NegativeExportDep>>,
    /// Last Stage 5 HIR semantic hashes (excluding private `ItemKind::Use` directives).
    hir_item_hashes: BTreeMap<nir::DeclarationId, hir::HirItemHash>,
    /// Canonical declaration names (`"foo"`, `"m.bar"`, ...) -> `DeclarationId`.
    decl_by_name: BTreeMap<String, nir::DeclarationId>,
    /// Last observed anonymous NIR `ImplSlotKey` fingerprints.
    impl_slot_fingerprints: BTreeMap<nir::ImplSlotKey, [u8; 32]>,
    /// Shared Push-Pull hybrid incremental query engine.
    engine: PushPullEngine,
    /// Optional `.flpkg` disk persistence store for `Stage4AstCache` and `ResolvedExportSnapshot`.
    disk_cache: Option<DiskPackageCache>,
}

impl Default for IncrementalFunnelSession {
    fn default() -> Self {
        Self::new()
    }
}

impl IncrementalFunnelSession {
    pub fn new() -> Self {
        Self {
            revision: 0,
            prev_stage1: None,
            tracked_build_keys: BTreeSet::new(),
            files: BTreeMap::new(),
            export_slots: BTreeMap::new(),
            exported_traits: BTreeMap::new(),
            module_slot_ids: BTreeMap::new(),
            negative_export_deps: BTreeMap::new(),
            hir_item_hashes: BTreeMap::new(),
            decl_by_name: BTreeMap::new(),
            impl_slot_fingerprints: BTreeMap::new(),
            engine: PushPullEngine::new(),
            disk_cache: None,
        }
    }

    pub fn with_disk_cache(mut self, disk_cache: DiskPackageCache) -> Self {
        self.disk_cache = Some(disk_cache);
        self
    }

    /// Borrow the underlying Push-Pull incremental query engine for registering
    /// downstream consumer queries, observing `NodeState`, and verifying Early Cutoff.
    pub fn engine(&self) -> &PushPullEngine {
        &self.engine
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Record a `build.*` key that was actually read during compilation/comptime
    /// evaluation so future Stage 1 checks track changes to this key while
    /// ignoring untracked `build.*` keys.
    pub fn record_tracked_build_key(&mut self, key: impl Into<String>) {
        self.tracked_build_keys.insert(key.into());
    }

    pub fn set_tracked_build_keys(&mut self, keys: BTreeSet<String>) {
        self.tracked_build_keys = keys;
    }

    pub fn tracked_build_keys(&self) -> &BTreeSet<String> {
        &self.tracked_build_keys
    }

    /// Look up the stable 64-bit module slot ID for a canonical module path
    /// (e.g. `""` for root, `"m"`, `"vec.iter"`).
    pub fn module_slot_id(&self, module_path: &str) -> Option<u64> {
        self.module_slot_ids.get(module_path).copied()
    }

    /// Look up a top-level declaration's canonical [`nir::DeclarationId`] by
    /// its dot-separated path (e.g. `"foo"`, `"m.bar"`).
    pub fn declaration_by_name(&self, name: &str) -> Option<nir::DeclarationId> {
        self.decl_by_name.get(name).copied()
    }

    /// Return the `PushPullEngine` [`SlotKey::ItemHeader`] for `decl`.
    pub fn item_header_slot(decl: nir::DeclarationId) -> SlotKey {
        SlotKey::ItemHeader {
            def_id: nir::declaration_slot_id(decl),
        }
    }

    /// Return the `PushPullEngine` [`SlotKey::ItemBody`] for `decl`.
    pub fn item_body_slot(decl: nir::DeclarationId) -> SlotKey {
        SlotKey::ItemBody {
            def_id: nir::declaration_slot_id(decl),
        }
    }

    /// Return the `PushPullEngine` [`SlotKey::BuildConfigKey`] for `(package_identity, key)`.
    pub fn build_config_slot(package_identity: u64, key: &str) -> SlotKey {
        SlotKey::BuildConfigKey {
            package: package_identity,
            key: key.to_string(),
        }
    }

    pub fn hir_item_hashes(&self) -> &BTreeMap<nir::DeclarationId, hir::HirItemHash> {
        &self.hir_item_hashes
    }

    pub fn negative_export_deps(&self) -> &BTreeMap<resolve::ScopeId, BTreeSet<NegativeExportDep>> {
        &self.negative_export_deps
    }

    pub fn cached_file_hashes(&self, rel_path: &Path) -> Option<&AstFileHashes> {
        self.files.get(rel_path).map(|f| &f.ast_hashes)
    }

    pub fn cached_define_index(&self, rel_path: &Path) -> Option<&DefineUsageIndex> {
        self.files.get(rel_path).map(|f| &f.define_index)
    }

    pub fn load_stage4_from_disk(&self, key: PackageSnapshotKey) -> Option<Stage4AstCacheSnapshot> {
        self.disk_cache
            .as_ref()?
            .load_with(&key, ArtifactKind::Stage4AstCache, |bytes| {
                decode_stage4_ast_cache(bytes).ok()
            })
    }

    pub fn load_export_snapshot_from_disk(
        &self,
        key: PackageSnapshotKey,
    ) -> Option<ResolvedExportSnapshot> {
        self.disk_cache
            .as_ref()?
            .load_with(&key, ArtifactKind::ResolvedExportSnapshot, |bytes| {
                decode_resolved_export_snapshot(bytes).ok()
            })
    }

    /// Synchronize anonymous NIR `ImplSlotKey` entries into `PushPullEngine`
    /// (`SlotKey::ImplSlot` / `SlotKey::BlanketList`), skipping `named_implementations`
    /// (which live strictly in `ExportSlot` and never pollute global impl slots).
    pub fn sync_nir_impl_slots(&mut self, nir_pkg: &nir::program::Package) -> usize {
        let mut grouped: BTreeMap<nir::ImplSlotKey, Vec<nir::DeclarationId>> = BTreeMap::new();
        for (&decl, &slot_key) in &nir_pkg.impl_slot_keys {
            if nir_pkg.named_implementations.contains_key(&decl) {
                continue;
            }
            grouped.entry(slot_key).or_default().push(decl);
        }

        let mut next_fps: BTreeMap<nir::ImplSlotKey, [u8; 32]> = BTreeMap::new();
        for (slot_key, mut decls) in grouped {
            decls.sort();
            let mut hasher = Sha256::new();
            hasher.update_str("flurry:funnel:impl-slot:v1");
            hasher.update_u64(slot_key.trait_slot_id());
            hasher.update_u64(slot_key.type_head_slot_id());
            hasher.update_u64(decls.len() as u64);
            for decl in decls {
                hasher.update_u64(decl.package);
                hasher.update_u32(decl.local);
            }
            next_fps.insert(slot_key, hasher.finalize());
        }

        let mut updated = 0usize;
        let all_keys: BTreeSet<nir::ImplSlotKey> = self
            .impl_slot_fingerprints
            .keys()
            .chain(next_fps.keys())
            .copied()
            .collect();

        for slot_key in all_keys {
            let old_fp = self.impl_slot_fingerprints.get(&slot_key).copied();
            let new_fp = next_fps.get(&slot_key).copied();
            if old_fp == new_fp {
                continue;
            }
            updated += 1;
            let query_slot = if slot_key.is_blanket() {
                SlotKey::BlanketList {
                    trait_id: slot_key.trait_slot_id(),
                }
            } else {
                SlotKey::ImplSlot {
                    trait_id: slot_key.trait_slot_id(),
                    type_head_id: slot_key.type_head_slot_id(),
                }
            };
            match new_fp {
                Some(fp) => {
                    self.engine.set_input(query_slot, fp, fp);
                }
                None => {
                    self.engine.push_dirty(&query_slot);
                }
            }
        }
        self.impl_slot_fingerprints = next_fps;
        updated
    }

    /// Execute one complete pass through the 5-stage incremental filter funnel.
    pub fn update(
        &mut self,
        stage1: Stage1Config,
        files: BTreeMap<PathBuf, String>,
    ) -> Result<FunnelReport, String> {
        let is_cold = self.prev_stage1.is_none();
        self.revision += 1;

        // -----------------------------------------------------------------
        // Stage 1: Package-level check (topology, target, tracked build.*,
        //          per-macro closure fingerprints, closed-upstream Merkle key)
        // -----------------------------------------------------------------
        let mut stage1_report = Stage1Report::default();
        if let Some(prev) = &self.prev_stage1 {
            stage1_report.topology_changed =
                prev.dependency_topology_hash != stage1.dependency_topology_hash;
            stage1_report.target_changed = prev.target_pointer_bits != stage1.target_pointer_bits;
            stage1_report.upstream_changed =
                prev.upstream_snapshot_key != stage1.upstream_snapshot_key;
            stage1_report.changed_macros = stage1
                .macro_fingerprints
                .diff_changed(&prev.macro_fingerprints);

            let all_build_keys: BTreeSet<&String> = prev
                .build_config
                .keys()
                .chain(stage1.build_config.keys())
                .collect();
            for key in all_build_keys {
                if prev.build_config.get(key) != stage1.build_config.get(key) {
                    if self.tracked_build_keys.contains(key) {
                        stage1_report.changed_tracked_build_keys.push(key.clone());
                    } else {
                        stage1_report.changed_untracked_build_keys.push(key.clone());
                    }
                }
            }
        }

        // Synchronize tracked build.* keys & macro closure slots into PushPullEngine.
        for key in &self.tracked_build_keys {
            let val = stage1.build_config.get(key).cloned().unwrap_or_default();
            let fp = fingerprint_from_bytes(val.as_bytes());
            self.engine.set_input(
                Self::build_config_slot(stage1.package_identity, key),
                val,
                fp,
            );
        }
        for (&macro_id, mfp) in &stage1.macro_fingerprints.entries {
            self.engine.set_input(
                SlotKey::MacroClosure {
                    macro_id: canonical_macro_slot_id(macro_id),
                },
                mfp.closure_hash,
                mfp.closure_hash,
            );
        }
        for &changed_macro in &stage1_report.changed_macros {
            if !stage1
                .macro_fingerprints
                .entries
                .contains_key(&changed_macro)
            {
                self.engine.push_dirty(&SlotKey::MacroClosure {
                    macro_id: canonical_macro_slot_id(changed_macro),
                });
            }
        }

        // -----------------------------------------------------------------
        // Stage 2: Intra-package FS check (topology vs content-only edits)
        // -----------------------------------------------------------------
        let mut incoming_hashes: BTreeMap<PathBuf, [u8; 32]> = BTreeMap::new();
        for (path, src) in &files {
            incoming_hashes.insert(path.clone(), Sha256::hash(src.as_bytes()));
        }

        let prev_paths: BTreeSet<&PathBuf> = self.files.keys().collect();
        let curr_paths: BTreeSet<&PathBuf> = files.keys().collect();

        let added_files: Vec<PathBuf> = curr_paths
            .difference(&prev_paths)
            .map(|p| (*p).clone())
            .collect();
        let removed_files: Vec<PathBuf> = prev_paths
            .difference(&curr_paths)
            .map(|p| (*p).clone())
            .collect();
        let mut changed_files = Vec::new();
        for path in curr_paths.intersection(&prev_paths) {
            if self.files[*path].content_hash != incoming_hashes[*path] {
                changed_files.push((*path).clone());
            }
        }

        let stage2 = if !added_files.is_empty() || !removed_files.is_empty() {
            Stage2FsChange::TopologyChanged {
                added_files,
                removed_files,
                changed_files,
            }
        } else if !changed_files.is_empty() {
            Stage2FsChange::ContentOnly { changed_files }
        } else {
            Stage2FsChange::Unchanged
        };

        // Stage 1 Early Cutoff: neither package-level metadata nor any source file changed.
        if !is_cold && !stage1_report.has_metadata_changes() && stage2.is_unchanged() {
            stage1_report.cutoff = true;
            self.prev_stage1 = Some(stage1);
            return Ok(FunnelReport {
                revision: self.revision,
                cutoff: FunnelCutoff::Stage1PackageUnchanged,
                stage1: stage1_report,
                stage2,
                stage3: Vec::new(),
                stage4: Vec::new(),
                stage5: None,
                persisted_stage4_key: None,
                persisted_export_key: None,
            });
        }

        // -----------------------------------------------------------------
        // Stage 3: Source-level Diff -> Localized Macro & Single-Item Re-parse
        // Stage 4: AST-level Hash -> Header/Body Early Cutoff
        // -----------------------------------------------------------------
        let mut stage3_reports = Vec::new();
        let mut stage4_reports = Vec::new();
        let mut next_files: BTreeMap<PathBuf, CachedFileState> = BTreeMap::new();

        // Retain untouched files with zero re-parsing or re-hashing.
        for (path, cached) in &self.files {
            if let Some(&new_hash) = incoming_hashes.get(path)
                && new_hash == cached.content_hash
            {
                next_files.insert(path.clone(), cached.clone());
            }
        }

        let dirty_paths: Vec<PathBuf> = stage2
            .dirty_files()
            .into_iter()
            .map(Path::to_path_buf)
            .collect();

        for rel_path in &dirty_paths {
            let new_src = &files[rel_path];
            let new_content_hash = incoming_hashes[rel_path];

            // Scan static raw macro delimiters (`^macro4`) if `@` appears in source.
            let raw_macro_delimiters_scanned = count_static_raw_macro_delimiters(new_src);

            let local_sm = SourceMap::new(FilePathMapping::empty());
            // Reserve BytePos(0)..BytePos(1) so byte 0 maps to BytePos(1) and never aliases DUMMY_SP.
            let _ = local_sm.new_source_file(FileName::Custom("dummy".into()), " ".into());
            let local_sf = local_sm.new_source_file(
                FileName::Custom(rel_path.to_string_lossy().into_owned()),
                new_src.clone(),
            );
            let local_diag = DiagnosticContext::new(&local_sm);

            let (ast, span_table, diff, reused_unchanged, reused_count, parse_ok) =
                if let Some(old_file) = self.files.get(rel_path) {
                    let out = reparse_incremental(
                        &local_sm,
                        &local_diag,
                        &old_file.ast,
                        &old_file.source,
                        new_src,
                        &old_file.span_table,
                        local_sf.start_pos,
                    );
                    (
                        out.ast,
                        out.span_table,
                        out.diff,
                        out.reused_unchanged_items,
                        out.reused_item_count,
                        out.ok,
                    )
                } else {
                    let empty_ast = parse::ast::Ast::new(BytePos(1));
                    let empty_table = TopLevelSpanTable::from_ast(&empty_ast, "");
                    let out = reparse_incremental(
                        &local_sm,
                        &local_diag,
                        &empty_ast,
                        "",
                        new_src,
                        &empty_table,
                        local_sf.start_pos,
                    );
                    (
                        out.ast,
                        out.span_table,
                        out.diff,
                        out.reused_unchanged_items,
                        out.reused_item_count,
                        out.ok,
                    )
                };

            let new_define_index = DefineUsageIndex::scan(new_src, Some(&span_table));
            let (changed_defines, affected_define_items) =
                if let Some(old_file) = self.files.get(rel_path) {
                    compute_define_invalidation(
                        &old_file.source,
                        &old_file.define_index,
                        new_src,
                        &new_define_index,
                        &span_table,
                    )
                } else {
                    (Vec::new(), Vec::new())
                };

            let new_ast_hashes = hash_file_ast(&ast, new_src);
            let stage4_decision = if let Some(old_file) = self.files.get(rel_path) {
                classify_stage4_file(&old_file.ast_hashes, &new_ast_hashes)
            } else {
                Stage4FileDecision::NewFile
            };

            stage3_reports.push(Stage3FileReport {
                rel_path: rel_path.clone(),
                diff,
                reused_unchanged_items: reused_unchanged,
                reused_item_count: reused_count,
                total_items: span_table.len(),
                changed_defines,
                affected_define_items,
                raw_macro_delimiters_scanned,
                parse_ok,
            });
            stage4_reports.push(Stage4FileReport {
                rel_path: rel_path.clone(),
                decision: stage4_decision,
                file_header_hash: new_ast_hashes.file_header_hash,
                file_body_hash: new_ast_hashes.file_body_hash,
            });

            let mut normalized_ast = ast;
            normalized_ast.rebase(BytePos(1));
            next_files.insert(
                rel_path.clone(),
                CachedFileState {
                    source: new_src.clone(),
                    content_hash: new_content_hash,
                    ast: normalized_ast,
                    span_table,
                    ast_hashes: new_ast_hashes,
                    define_index: new_define_index,
                },
            );
        }

        // Persist Stage 4 AST cache snapshot to DiskPackageCache when attached.
        let base_snapshot_key = compute_funnel_package_key(&stage1, &next_files);
        let persisted_stage4_key = if let Some(disk_cache) = &self.disk_cache {
            let stage4_snapshot =
                Stage4AstCacheSnapshot::from_file_hashes(next_files.iter().map(|(path, state)| {
                    (
                        path.to_string_lossy().into_owned(),
                        state.content_hash,
                        &state.ast_hashes,
                        &state.span_table,
                    )
                }));
            let key = derive_stage4_ast_key(base_snapshot_key);
            if let Ok(encoded) = encode_stage4_ast_cache(&stage4_snapshot) {
                let _ = disk_cache.store(&key, ArtifactKind::Stage4AstCache, &encoded);
                Some(key)
            } else {
                None
            }
        } else {
            None
        };

        // Stage 4 Full AST Cutoff: comments / blank lines / formatting / offset shifts only!
        let all_stage4_fully_unchanged = !stage4_reports.is_empty()
            && stage4_reports
                .iter()
                .all(|r| matches!(r.decision, Stage4FileDecision::FullyUnchanged));
        if !is_cold
            && !stage1_report.has_metadata_changes()
            && !stage2.is_topology_changed()
            && all_stage4_fully_unchanged
        {
            self.files = next_files;
            self.prev_stage1 = Some(stage1);
            return Ok(FunnelReport {
                revision: self.revision,
                cutoff: FunnelCutoff::Stage4AstUnchanged,
                stage1: stage1_report,
                stage2,
                stage3: stage3_reports,
                stage4: stage4_reports,
                stage5: None,
                persisted_stage4_key,
                persisted_export_key: None,
            });
        }

        // Stage 4 Header Cutoff: every changed file had identical `file_header_hash`.
        let stage4_header_cutoff = !is_cold
            && !stage1_report.has_metadata_changes()
            && !stage2.is_topology_changed()
            && !stage4_reports.is_empty()
            && stage4_reports.iter().all(|r| {
                matches!(
                    r.decision,
                    Stage4FileDecision::FullyUnchanged | Stage4FileDecision::BodyOnlyChanged { .. }
                )
            });

        // -----------------------------------------------------------------
        // Stage 5: Resolve -> ExportSlot/NegativeExportDep -> HIR Hash ->
        //          Opaque/Transparent Cutoff + Push-Pull QueryEngine
        // -----------------------------------------------------------------
        let push_marked_before = self.engine.stats().push_marked;
        let stage5_artifacts = WorkArenaScope::run("stage5-hir-funnel", |arena| {
            let _ = arena.alloc_str(&stage1.package_name);
            lower_package_stage5(&stage1, &next_files)
        })?;
        let arena_stats = WorkArenaScope::stats();
        let Stage5Artifacts {
            export_table,
            negative_deps,
            module_paths_by_scope,
            hir_item_hashes,
            decl_by_name,
        } = stage5_artifacts;

        let mut export_slots_updated = 0usize;
        let mut exported_traits_updated = 0usize;

        if !stage4_header_cutoff {
            // Update canonical module slot IDs & sharded ExportSlot(Module, Name) + ExportedTraits(Module).
            let mut next_module_slot_ids: BTreeMap<String, u64> = BTreeMap::new();
            let mut scope_to_slot_id: BTreeMap<resolve::ScopeId, u64> = BTreeMap::new();
            for (&scope_id, mod_path) in &module_paths_by_scope {
                let slot_id = canonical_module_id(stage1.package_identity, mod_path);
                next_module_slot_ids.insert(mod_path.clone(), slot_id);
                scope_to_slot_id.insert(scope_id, slot_id);
            }

            let mut next_export_slots: BTreeMap<(u64, String), ([u8; 32], bool)> = BTreeMap::new();
            for (key, slot) in &export_table.slots {
                // Only publicly exported slots (`pub fn`, `pub struct`, `pub use`, ...)
                // participate in cross-module ExportSlot dependencies; module-local
                // `use ... as` aliases stay internal to the importing module.
                if slot.binding.entry_visibility() != resolve::binding::Visibility::Public {
                    continue;
                }
                let Some(&mod_slot_id) = scope_to_slot_id.get(&key.module) else {
                    continue;
                };
                next_export_slots.insert(
                    (mod_slot_id, key.name.as_str().to_owned()),
                    (slot.fingerprint, slot.is_trait),
                );
            }

            let all_export_keys: BTreeSet<(u64, String)> = self
                .export_slots
                .keys()
                .chain(next_export_slots.keys())
                .cloned()
                .collect();

            for (mod_slot_id, name) in all_export_keys {
                let old_val = self.export_slots.get(&(mod_slot_id, name.clone())).copied();
                let new_val = next_export_slots.get(&(mod_slot_id, name.clone())).copied();
                if old_val != new_val {
                    export_slots_updated += 1;
                    match new_val {
                        Some((fp, is_trait)) => {
                            self.engine.set_export_slot(
                                mod_slot_id,
                                name,
                                Some(((fp, is_trait), fp)),
                            );
                        }
                        None => {
                            self.engine.set_export_slot::<([u8; 32], bool)>(
                                mod_slot_id,
                                name,
                                None,
                            );
                        }
                    }
                }
            }

            let mut next_exported_traits: BTreeMap<u64, [u8; 32]> = BTreeMap::new();
            for (&scope_id, _) in &module_paths_by_scope {
                let mod_slot_id = scope_to_slot_id[&scope_id];
                let fp = export_table.exported_traits_fingerprint(scope_id);
                next_exported_traits.insert(mod_slot_id, fp);
            }
            let all_trait_mods: BTreeSet<u64> = self
                .exported_traits
                .keys()
                .chain(next_exported_traits.keys())
                .copied()
                .collect();
            for mod_slot_id in all_trait_mods {
                let old_fp = self.exported_traits.get(&mod_slot_id).copied();
                let new_fp = next_exported_traits.get(&mod_slot_id).copied();
                if old_fp != new_fp {
                    exported_traits_updated += 1;
                    match new_fp {
                        Some(fp) => {
                            self.engine.set_input(
                                SlotKey::ExportedTraits {
                                    module: mod_slot_id,
                                },
                                fp,
                                fp,
                            );
                        }
                        None => {
                            self.engine.push_dirty(&SlotKey::ExportedTraits {
                                module: mod_slot_id,
                            });
                        }
                    }
                }
            }

            self.module_slot_ids = next_module_slot_ids;
            self.export_slots = next_export_slots;
            self.exported_traits = next_exported_traits;
            self.negative_export_deps = negative_deps.clone();
        }

        // Diff Stage 5 HIR semantic hashes (HeaderChanged / TransparentBodyChanged / OpaqueBodyChanged).
        let hir_changes = if is_cold {
            // Seed PushPullEngine with initial ItemHeader & ItemBody fingerprints.
            for (&decl, item_hash) in &hir_item_hashes {
                self.engine.set_input(
                    Self::item_header_slot(decl),
                    item_hash.header_hash,
                    item_hash.header_hash,
                );
                self.engine.set_input(
                    Self::item_body_slot(decl),
                    item_hash.body_hash,
                    item_hash.body_hash,
                );
            }
            diff_hir_changes(&BTreeMap::new(), &hir_item_hashes)
        } else {
            let changes = diff_hir_changes(&self.hir_item_hashes, &hir_item_hashes);
            // Update changed headers and transparent bodies in PushPullEngine.
            // Opaque body changes trigger strong Early Cutoff: DO NOT push MaybeDirty to dependents!
            for &decl in &changes.header_changed {
                if let Some(item_hash) = hir_item_hashes.get(&decl) {
                    self.engine.set_input(
                        Self::item_header_slot(decl),
                        item_hash.header_hash,
                        item_hash.header_hash,
                    );
                    self.engine.set_input(
                        Self::item_body_slot(decl),
                        item_hash.body_hash,
                        item_hash.body_hash,
                    );
                } else {
                    self.engine.push_dirty(&Self::item_header_slot(decl));
                    self.engine.push_dirty(&Self::item_body_slot(decl));
                }
            }
            for &decl in &changes.transparent_body_changed {
                if let Some(item_hash) = hir_item_hashes.get(&decl) {
                    self.engine.set_input(
                        Self::item_body_slot(decl),
                        item_hash.body_hash,
                        item_hash.body_hash,
                    );
                } else {
                    self.engine.push_dirty(&Self::item_body_slot(decl));
                }
            }
            // Note: `changes.opaque_body_changed` intentionally does NOT call `set_input`
            // or `push_dirty` on downstream consumers — strong Stage 5 Early Cutoff!
            changes
        };

        let push_marked_after = self.engine.stats().push_marked;
        let push_marked_delta = push_marked_after.saturating_sub(push_marked_before);

        // Persist ResolvedExportSnapshot to DiskPackageCache when attached.
        let persisted_export_key = if let Some(disk_cache) = &self.disk_cache {
            let snapshot = ResolvedExportSnapshot::from_compile_artifacts(
                &export_table,
                &negative_deps,
                &hir_item_hashes,
                &self.tracked_build_keys,
            );
            let key = derive_resolved_export_key(base_snapshot_key);
            if let Ok(encoded) = encode_resolved_export_snapshot(&snapshot) {
                let _ = disk_cache.store(&key, ArtifactKind::ResolvedExportSnapshot, &encoded);
                Some(key)
            } else {
                None
            }
        } else {
            None
        };

        let cutoff = if is_cold {
            FunnelCutoff::ColdBuild
        } else if !stage1_report.has_metadata_changes()
            && export_slots_updated == 0
            && exported_traits_updated == 0
            && hir_changes.is_empty()
        {
            FunnelCutoff::Stage5HirUnchanged
        } else if !stage1_report.has_metadata_changes()
            && export_slots_updated == 0
            && exported_traits_updated == 0
            && hir_changes.header_changed.is_empty()
            && hir_changes.transparent_body_changed.is_empty()
            && !hir_changes.opaque_body_changed.is_empty()
        {
            FunnelCutoff::Stage5OpaqueBodyCutoff
        } else if !stage1_report.has_metadata_changes()
            && export_slots_updated == 0
            && exported_traits_updated == 0
            && hir_changes.header_changed.is_empty()
            && !hir_changes.transparent_body_changed.is_empty()
        {
            FunnelCutoff::Stage5TransparentBodyPropagated
        } else {
            FunnelCutoff::Stage5HeaderPropagated
        };

        let negative_export_dep_count = self.negative_export_deps.values().map(BTreeSet::len).sum();

        self.files = next_files;
        self.hir_item_hashes = hir_item_hashes;
        self.decl_by_name = decl_by_name;
        self.prev_stage1 = Some(stage1);

        let stage5_report = Stage5Report {
            resolve_slots_skipped: stage4_header_cutoff,
            export_slots_updated,
            exported_traits_updated,
            negative_export_dep_count,
            hir_changes,
            push_marked_delta,
            engine_stats: self.engine.stats(),
            arena_stats,
        };

        Ok(FunnelReport {
            revision: self.revision,
            cutoff,
            stage1: stage1_report,
            stage2,
            stage3: stage3_reports,
            stage4: stage4_reports,
            stage5: Some(stage5_report),
            persisted_stage4_key,
            persisted_export_key,
        })
    }

    /// Query whether a consumer's `NegativeExportDep` on `(source_module, name)`
    /// is still satisfied (`Ok(true)` if absent, `Ok(false)` if present),
    /// recording the edge on the active `PushPullEngine` query.
    pub fn check_negative_export_dep(
        &self,
        module_path: &str,
        symbol_name: &str,
    ) -> Result<bool, query::QueryFailure> {
        let mod_slot_id = self
            .module_slot_ids
            .get(module_path)
            .copied()
            .unwrap_or_else(|| {
                let pkg_id = self
                    .prev_stage1
                    .as_ref()
                    .map_or(0, |cfg| cfg.package_identity);
                canonical_module_id(pkg_id, module_path)
            });
        self.engine.check_export_absent(mod_slot_id, symbol_name)
    }

    /// Inspect the current Push-Pull [`NodeState`] of a query slot.
    pub fn node_state(&self, key: &SlotKey) -> Option<NodeState> {
        self.engine.node_state(key)
    }
}

impl fmt::Display for IncrementalFunnelSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(incremental-funnel-session (revision {}) (files {}) (export-slots {}) (hir-items {}) (tracked-build-keys {}) (engine {}))",
            self.revision,
            self.files.len(),
            self.export_slots.len(),
            self.hir_item_hashes.len(),
            self.tracked_build_keys.len(),
            self.engine.stats()
        )
    }
}

// ---------------------------------------------------------------------------
// Internal Stage 3 / 4 / 5 Helpers
// ---------------------------------------------------------------------------

fn compute_funnel_package_key(
    stage1: &Stage1Config,
    files: &BTreeMap<PathBuf, CachedFileState>,
) -> PackageSnapshotKey {
    let mut hasher = Sha256::new();
    hasher.update_str("flurry:funnel:pkg-snapshot:v1");
    hasher.update_u32(stage1.package_id);
    hasher.update_u64(stage1.package_identity);
    hasher.update_str(&stage1.package_name);
    hasher.update(&stage1.dependency_topology_hash);
    match stage1.target_pointer_bits {
        Some(bits) => {
            hasher.update_bool(true);
            hasher.update_u32(bits);
        }
        None => hasher.update_bool(false),
    }
    hasher.update_u64(files.len() as u64);
    for (path, state) in files {
        hasher.update_os_str(path.as_os_str());
        hasher.update(&state.content_hash);
    }
    PackageSnapshotKey(hasher.finalize())
}

fn count_static_raw_macro_delimiters(src: &str) -> usize {
    if !src.contains('@') {
        return 0;
    }
    let bytes = src.as_bytes();
    let mut count = 0usize;
    let mut idx = 0usize;
    while idx < bytes.len() {
        if bytes[idx] == b'@' {
            // Skip `@name` identifier segments, then probe for a static raw delimiter.
            let mut cursor = idx + 1;
            while cursor < bytes.len()
                && (bytes[cursor].is_ascii_alphanumeric()
                    || bytes[cursor] == b'_'
                    || bytes[cursor] == b'.')
            {
                cursor += 1;
            }
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            if cursor < bytes.len()
                && (bytes[cursor] == b'{' || bytes[cursor] == b'#' || bytes[cursor] == b'"')
                && let Ok(span) = scan_static_raw_macro_delimiter(src, cursor, BytePos(1))
            {
                count += 1;
                idx = span.close_end.max(idx + 1);
                continue;
            }
        }
        idx += 1;
    }
    count
}

fn compute_define_invalidation(
    old_src: &str,
    old_index: &DefineUsageIndex,
    new_src: &str,
    new_index: &DefineUsageIndex,
    new_table: &TopLevelSpanTable,
) -> (Vec<String>, Vec<usize>) {
    let mut old_defs: BTreeMap<&str, &str> = BTreeMap::new();
    for def in &old_index.definitions {
        let slice = old_src
            .get(def.start as usize..def.end as usize)
            .unwrap_or("");
        old_defs.insert(def.name.as_str(), slice);
    }
    let mut new_defs: BTreeMap<&str, &str> = BTreeMap::new();
    for def in &new_index.definitions {
        let slice = new_src
            .get(def.start as usize..def.end as usize)
            .unwrap_or("");
        new_defs.insert(def.name.as_str(), slice);
    }

    let mut changed_defines = BTreeSet::new();
    let mut affected_items = BTreeSet::new();
    let all_names: BTreeSet<&str> = old_defs.keys().chain(new_defs.keys()).copied().collect();
    for name in all_names {
        if old_defs.get(name) != new_defs.get(name) {
            changed_defines.insert(name.to_string());
            for item_idx in new_index.invalidated_items_for_define(name, new_table) {
                affected_items.insert(item_idx);
            }
        }
    }
    (
        changed_defines.into_iter().collect(),
        affected_items.into_iter().collect(),
    )
}

fn classify_stage4_file(old: &AstFileHashes, new: &AstFileHashes) -> Stage4FileDecision {
    if old.file_header_hash == new.file_header_hash && old.file_body_hash == new.file_body_hash {
        return Stage4FileDecision::FullyUnchanged;
    }
    if old.file_header_hash == new.file_header_hash {
        let mut changed_body_indices = Vec::new();
        for (idx, new_item) in new.items.iter().enumerate() {
            let changed = old
                .items
                .get(idx)
                .is_none_or(|old_item| old_item.body_hash != new_item.body_hash);
            if changed {
                changed_body_indices.push(idx);
            }
        }
        return Stage4FileDecision::BodyOnlyChanged {
            changed_item_indices: changed_body_indices,
        };
    }

    let mut changed_header_items = Vec::new();
    let mut changed_body_items = Vec::new();
    let max_len = old.items.len().max(new.items.len());
    for idx in 0..max_len {
        match (old.items.get(idx), new.items.get(idx)) {
            (Some(o), Some(n)) => {
                if o.header_hash != n.header_hash {
                    changed_header_items.push(idx);
                } else if o.body_hash != n.body_hash {
                    changed_body_items.push(idx);
                }
            }
            _ => {
                changed_header_items.push(idx);
            }
        }
    }
    Stage4FileDecision::HeaderChanged {
        changed_header_items,
        changed_body_items,
    }
}

struct Stage5Artifacts {
    export_table: resolve::ExportSlotTable,
    negative_deps: BTreeMap<resolve::ScopeId, BTreeSet<NegativeExportDep>>,
    module_paths_by_scope: BTreeMap<resolve::ScopeId, String>,
    hir_item_hashes: BTreeMap<nir::DeclarationId, hir::HirItemHash>,
    decl_by_name: BTreeMap<String, nir::DeclarationId>,
}

fn lower_package_stage5(
    stage1: &Stage1Config,
    files: &BTreeMap<PathBuf, CachedFileState>,
) -> Result<Stage5Artifacts, String> {
    if files.is_empty() {
        return Ok(Stage5Artifacts {
            export_table: resolve::ExportSlotTable::new(),
            negative_deps: BTreeMap::new(),
            module_paths_by_scope: BTreeMap::new(),
            hir_item_hashes: BTreeMap::new(),
            decl_by_name: BTreeMap::new(),
        });
    }

    let session = Session::new(CompilerConfig::new(
        &stage1.package_name,
        PathBuf::from("."),
    ));
    let mut instance = CompilerInstance::new(&session);
    // Reserve BytePos(0)..BytePos(1) so zero-offset spans never alias DUMMY_SP.
    let _ = session
        .source_map
        .new_source_file(FileName::Custom("dummy".into()), " ".into());

    let mut vfs = vfs::Vfs::new(&stage1.package_name, PathBuf::from("."));
    let mut root_file_id: Option<vfs::FileId> = None;

    for (rel_path, state) in files {
        let sf = session.source_map.new_source_file(
            FileName::Custom(rel_path.to_string_lossy().into_owned()),
            state.source.clone(),
        );
        let fid = vfs.add_file(rel_path.clone(), sf.clone());
        let mut ast = state.ast.clone();
        ast.rebase(sf.start_pos);
        vfs.set_ast(fid, ast);

        let is_root = matches!(
            rel_path.to_str(),
            Some("lib.fl" | "main.fl" | "src/lib.fl" | "src/main.fl")
        );
        if is_root || root_file_id.is_none() {
            root_file_id = Some(fid);
        }
    }
    vfs.selected_root = root_file_id;

    let tree = resolve::build_module_tree(&session.source_map, &instance.diag_ctx, &mut vfs);
    if !tree.errors.is_empty() {
        let msgs: Vec<String> = tree.errors.iter().map(|e| e.message()).collect();
        return Err(format!("stage 5 resolution failed: {}", msgs.join("; ")));
    }

    let export_table = tree.export_slots().clone();
    let negative_deps = tree.negative_export_deps().clone();

    let mut module_paths_by_scope: BTreeMap<resolve::ScopeId, String> = BTreeMap::new();
    for scope in tree.scope_tree.iter() {
        if matches!(
            scope.kind,
            resolve::scope::ScopeKind::Root
                | resolve::scope::ScopeKind::Package
                | resolve::scope::ScopeKind::Module
        ) {
            let mut segs: Vec<String> = tree
                .scope_tree
                .ancestors(scope.id)
                .filter(|s| s.kind == resolve::scope::ScopeKind::Module)
                .filter_map(|s| s.name.map(|sym| sym.as_str().to_owned()))
                .collect();
            segs.reverse();
            let canonical = segs.join(".");
            module_paths_by_scope.insert(scope.id, canonical);
        }
    }

    let primary_fid = root_file_id.expect("non-empty files");
    let primary_scope = *tree
        .file_scopes
        .get(&primary_fid)
        .ok_or_else(|| "missing primary file scope in ModuleTree".to_string())?;
    let primary_ast = Arc::new(
        vfs.get_ast(primary_fid)
            .ok_or_else(|| "missing primary AST in Vfs".to_string())?
            .clone(),
    );

    let tree_arc = Arc::new(tree);
    let mut hir_input = middle::HirQueryInput::new(
        primary_ast,
        primary_fid,
        Arc::clone(&tree_arc),
        primary_scope,
        &session.source_map,
        Arc::clone(&instance.diag_ctx),
    );
    for (fid, _) in vfs.files() {
        if fid == primary_fid {
            continue;
        }
        if let (Some(ast), Some(&scope)) = (vfs.get_ast(fid), tree_arc.file_scopes.get(&fid)) {
            hir_input
                .additional_files
                .push((fid, Arc::new(ast.clone()), scope));
        }
    }

    ast_lowering::set_providers(&mut instance.db.providers);
    instance.set_hir_input(Arc::new(hir_input));
    let hir_box = instance
        .enter(|compiler| compiler.try_hir_package())
        .map_err(|err| format!("stage 5 HIR lowering query failed: {err}"))?;
    let package = hir_box.package();

    let mut identities = BTreeMap::new();
    identities.insert(0u32, stage1.package_identity);
    identities.insert(stage1.package_id, stage1.package_identity);

    let raw_hashes = compute_package_item_hashes(package, &identities);

    // Filter out private `ItemKind::Use` directive owners (their effect is already
    // normalized into bound `DefId`s on semantic items, and `pub use` exports are
    // tracked directly by `ExportSlotTable`), and build canonical name lookup.
    let mut use_decls: BTreeSet<nir::DeclarationId> = BTreeSet::new();
    let mut decl_by_name: BTreeMap<String, nir::DeclarationId> = BTreeMap::new();

    for (owner, info) in package.owners() {
        let item = info.node.expect_item();
        let def_id = package.owner_definition(owner);
        let decl = nir::DeclarationId {
            package: def_id
                .and_then(|d| identities.get(&d.pkg).copied())
                .unwrap_or(stage1.package_identity),
            local: def_id.map_or(owner.def_id.raw(), |d| d.index),
        };
        if matches!(item.kind, hir::ItemKind::Use(_) | hir::ItemKind::ImplUse(_)) {
            use_decls.insert(decl);
            continue;
        }
        let name = canonical_owner_name(package, owner);
        if !name.is_empty() {
            decl_by_name.insert(name, decl);
        }
    }

    let hir_item_hashes = raw_hashes
        .into_iter()
        .filter(|(decl, _)| !use_decls.contains(decl))
        .collect();

    Ok(Stage5Artifacts {
        export_table,
        negative_deps,
        module_paths_by_scope,
        hir_item_hashes,
        decl_by_name,
    })
}

fn canonical_owner_name(package: &hir::Package<'_>, owner: hir::OwnerId) -> String {
    let mut parts = Vec::new();
    let mut cursor = Some(owner);
    let mut depth = 0usize;
    while let Some(curr) = cursor {
        if depth > 64 {
            break;
        }
        depth += 1;
        if curr == package.root_mod {
            break;
        }
        if let Some(item) = package.item(curr) {
            let name = item.ident.name.as_str();
            if !name.is_empty() && name != "<root>" {
                parts.push(name.to_owned());
            }
        }
        cursor = package.lexical_parents.get(&curr).copied();
    }
    parts.reverse();
    parts.join(".")
}

/// Helper to test whether an export slot update invalidates any negative export
/// dependency for `consumer` (delegating to [`resolve::is_invalidated_by_export_change`]).
pub fn negative_dep_invalidated(
    deps: &BTreeMap<resolve::ScopeId, BTreeSet<NegativeExportDep>>,
    consumer: resolve::ScopeId,
    changed_slot: ExportSlotKey,
) -> bool {
    resolve::is_invalidated_by_export_change(deps, consumer, changed_slot)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn funnel_report_formats_as_valid_sexpr() {
        let mut session = IncrementalFunnelSession::new();
        let mut files = BTreeMap::new();
        files.insert(
            PathBuf::from("lib.fl"),
            "pub fn add(x: .i32'builtin, y: .i32'builtin) -> .i32'builtin { x }\n".to_string(),
        );
        let cfg = Stage1Config::new(0, 100, "demo");
        let report = session.update(cfg.clone(), files.clone()).unwrap();
        assert_eq!(report.cutoff, FunnelCutoff::ColdBuild);
        let rendered = report.to_string();
        assert!(rendered.starts_with("(funnel-report "));
        assert!(rendered.contains("(cutoff cold-build)"));

        let second = session.update(cfg, files).unwrap();
        assert_eq!(second.cutoff, FunnelCutoff::Stage1PackageUnchanged);
        assert!(
            second
                .to_string()
                .contains("(cutoff stage1-package-unchanged)")
        );
    }
}
