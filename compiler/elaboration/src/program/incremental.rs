//! Incremental upstream body and open-definition caching during elaboration.
//!
//! Pre-contract-inheritance upstream bodies and open definitions are recorded
//! only when all global side-state mutations outside deterministic per-item
//! deltas (`match_plans`, `safety_contracts.{levels,decreases,predicate_roles}`,
//! and exact-base `next_temporary_binding` allocations) are absent.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

/// Pre-elaborated NIR function body and deterministic per-body side outputs.
#[derive(Clone, Debug, PartialEq)]
pub struct CachedUpstreamFunction {
    pub function: std::sync::Arc<n::Function>,
    pub is_template_behavior: bool,
    pub is_spec: bool,
    pub match_plans: Vec<(n::MatchPlanKey, n::MatchPlan)>,
    pub safety_level: Option<n::SafetyLevel>,
    pub decreases: Option<Vec<n::Expr>>,
    pub predicate_roles: Vec<(n::SourceRange, n::PredicateRole)>,
    pub expansion_sources_base: usize,
    pub added_expansion_sources: Vec<n::ExpansionSource>,
    pub temp_binding_base: u32,
    pub temp_binding_delta: u32,
    pub added_generated_functions: Vec<n::Function>,
    pub generated_next_base: u32,
    pub generated_next_delta: u32,
    pub def_identity_base: u32,
    pub def_identity_delta: u32,
    pub def_identity_escapes: bool,
    pub refinements_base: u32,
    pub refinements_delta: u32,
}

/// Pre-checked open definition state and its deterministic side outputs.
#[derive(Clone, PartialEq)]
pub(super) struct CachedOpenDefinition {
    initial_owner: OwnerId,
    initial_requires_open: bool,
    initial_input_domains: Vec<(Sort, Option<Term>)>,
    initial_declared_signature: Option<Term>,
    initial_type_parameters: Vec<DeclarationId>,
    initial_requirements: Vec<n::TypePredicate>,
    initial_capabilities: Vec<n::TraitRequirement>,
    initial_result_guarantees: Option<(DeclarationId, Vec<n::TypePredicate>)>,
    initial_defaults: Vec<(usize, n::Expr)>,
    checked_outcome: open_functions::CheckedOpenOutcome,
    ordinary_behavior_function: Option<n::Function>,
    match_plans: Vec<(n::MatchPlanKey, n::MatchPlan)>,
    safety_level: Option<n::SafetyLevel>,
    decreases: Option<Vec<n::Expr>>,
    predicate_roles: Vec<(n::SourceRange, n::PredicateRole)>,
    expansion_sources_base: usize,
    added_expansion_sources: Vec<n::ExpansionSource>,
    temp_binding_base: u32,
    temp_binding_delta: u32,
    added_generated_functions: Vec<n::Function>,
    generated_next_base: u32,
    generated_next_delta: u32,
    def_identity_base: u32,
    def_identity_delta: u32,
    def_identity_escapes: bool,
}

impl std::fmt::Debug for CachedOpenDefinition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedOpenDefinition")
            .field("initial_requires_open", &self.initial_requires_open)
            .field(
                "has_ordinary_behavior",
                &self.ordinary_behavior_function.is_some(),
            )
            .field("match_plans", &self.match_plans.len())
            .field("predicate_roles", &self.predicate_roles.len())
            .field("temp_binding_base", &self.temp_binding_base)
            .field("temp_binding_delta", &self.temp_binding_delta)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum GeneratorKind {
    Pattern = 0,
    Code = 1,
    DataConsumer = 2,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct CachedUpstreamGenerator {
    checked_operands: Vec<hir::HirId>,
    match_plans: Vec<(n::MatchPlanKey, n::MatchPlan)>,
    predicate_roles: Vec<(n::SourceRange, n::PredicateRole)>,
    expansion_sources_base: usize,
    added_expansion_sources: Vec<n::ExpansionSource>,
    temp_binding_base: u32,
    temp_binding_delta: u32,
    added_generated_functions: Vec<n::Function>,
    generated_next_base: u32,
    generated_next_delta: u32,
    def_identity_base: u32,
    def_identity_delta: u32,
    def_identity_escapes: bool,
    refinements_base: u32,
    refinements_delta: u32,
}

/// Compact index record for a single cold NIR function in a `FLUB` v5 payload.
///
/// Storing side-effect cursor metadata in the hot index lets reachable-only
/// `check` mode defer unreachable upstream functions in O(1) while preserving
/// exact cursor determinism (`next_temporary_binding`, `generated_functions`,
/// `definition_identities`) without decoding the function body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColdFnEntry {
    pub rel_offset: u32,
    pub byte_len: u32,
    pub is_template_behavior: bool,
    pub is_spec: bool,
    pub def_identity_escapes: bool,
    pub has_generated_functions: bool,
    pub expansion_sources_base: u32,
    pub expansion_sources_len: u32,
    pub temp_binding_base: u32,
    pub temp_binding_delta: u32,
    pub generated_next_base: u32,
    pub generated_next_delta: u32,
    pub def_identity_base: u32,
    pub def_identity_delta: u32,
    pub refinements_base: u32,
    pub refinements_delta: u32,
}

impl ColdFnEntry {
    fn from_cached(cached: &CachedUpstreamFunction, rel_offset: u32, byte_len: u32) -> Self {
        Self {
            rel_offset,
            byte_len,
            is_template_behavior: cached.is_template_behavior,
            is_spec: cached.is_spec,
            def_identity_escapes: cached.def_identity_escapes,
            has_generated_functions: !cached.added_generated_functions.is_empty(),
            expansion_sources_base: cached.expansion_sources_base as u32,
            expansion_sources_len: cached.added_expansion_sources.len() as u32,
            temp_binding_base: cached.temp_binding_base,
            temp_binding_delta: cached.temp_binding_delta,
            generated_next_base: cached.generated_next_base,
            generated_next_delta: cached.generated_next_delta,
            def_identity_base: cached.def_identity_base,
            def_identity_delta: cached.def_identity_delta,
            refinements_base: cached.refinements_base,
            refinements_delta: cached.refinements_delta,
        }
    }
}

/// Thread-safe on-demand decoder for indexed cold NIR function bodies inside a
/// `FLUB` v5 payload.
#[derive(Clone)]
pub struct LazyUpstreamFunctions {
    bytes: std::sync::Arc<[u8]>,
    payload_offset: usize,
    index: std::sync::Arc<BTreeMap<DeclarationId, ColdFnEntry>>,
    refinements: Option<nir::refinements::Refinements>,
    decoded: std::sync::Arc<
        std::sync::RwLock<
            std::collections::HashMap<DeclarationId, std::sync::Arc<CachedUpstreamFunction>>,
        >,
    >,
}

impl std::fmt::Debug for LazyUpstreamFunctions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LazyUpstreamFunctions")
            .field("indexed", &self.index.len())
            .field("payload_bytes", &(self.bytes.len() - self.payload_offset))
            .finish()
    }
}

impl LazyUpstreamFunctions {
    pub fn len(&self) -> usize {
        self.index.len()
    }

    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    pub fn entry(&self, decl_id: DeclarationId) -> Option<ColdFnEntry> {
        self.index.get(&decl_id).copied()
    }

    fn raw_slice(&self, entry: ColdFnEntry) -> Option<&[u8]> {
        let start = self.payload_offset.checked_add(entry.rel_offset as usize)?;
        let end = start.checked_add(entry.byte_len as usize)?;
        self.bytes.get(start..end)
    }

    pub fn get(&self, decl_id: DeclarationId) -> Option<std::sync::Arc<CachedUpstreamFunction>> {
        if let Ok(guard) = self.decoded.read()
            && let Some(cached) = guard.get(&decl_id)
        {
            return Some(std::sync::Arc::clone(cached));
        }
        let entry = self.entry(decl_id)?;
        let slice = self.raw_slice(entry)?;
        let mut dec = nir::codec::Decoder::new(slice);
        dec.set_refinements(self.refinements.clone());
        let (decoded_id, cached) = decode_cached_function_entry(&mut dec).ok()?;
        if decoded_id != decl_id || dec.finish().is_err() {
            return None;
        }
        let arc = std::sync::Arc::new(cached);
        if let Ok(mut guard) = self.decoded.write() {
            guard
                .entry(decl_id)
                .or_insert_with(|| std::sync::Arc::clone(&arc));
        }
        Some(arc)
    }

    /// Decode all indexed cold functions, splitting work across up to `jobs`
    /// worker threads when multiple entries are present.
    pub fn decode_all_parallel(
        &self,
        jobs: usize,
    ) -> nir::codec::CodecResult<BTreeMap<DeclarationId, CachedUpstreamFunction>> {
        let entries: Vec<(DeclarationId, ColdFnEntry)> =
            self.index.iter().map(|(&id, &entry)| (id, entry)).collect();
        if entries.is_empty() {
            return Ok(BTreeMap::new());
        }
        let worker_count = jobs.max(1).min(entries.len());
        let bytes = &self.bytes[..];
        let payload_offset = self.payload_offset;
        let refinements = &self.refinements;
        if worker_count <= 1 || entries.len() < 32 {
            let mut out = BTreeMap::new();
            for (decl_id, entry) in entries {
                let start = payload_offset + entry.rel_offset as usize;
                let end = start + entry.byte_len as usize;
                let mut dec = nir::codec::Decoder::new(&bytes[start..end]);
                dec.set_refinements(refinements.clone());
                let (decoded_id, cached) = decode_cached_function_entry(&mut dec)?;
                dec.finish()?;
                if decoded_id != decl_id {
                    return Err(nir::codec::CodecError::InvalidValue(
                        "cold function index declaration mismatch",
                    ));
                }
                out.insert(decl_id, cached);
            }
            return Ok(out);
        }
        let chunk_size = entries.len().div_ceil(worker_count);
        let chunk_results: Vec<
            nir::codec::CodecResult<Vec<(DeclarationId, CachedUpstreamFunction)>>,
        > = std::thread::scope(|scope| {
            let handles: Vec<_> = entries
                .chunks(chunk_size)
                .map(|chunk| {
                    let worker_refinements = refinements.clone();
                    scope.spawn(move || {
                        let mut local = Vec::with_capacity(chunk.len());
                        for &(decl_id, entry) in chunk {
                            let start = payload_offset + entry.rel_offset as usize;
                            let end = start + entry.byte_len as usize;
                            let mut dec = nir::codec::Decoder::new(&bytes[start..end]);
                            dec.set_refinements(worker_refinements.clone());
                            let (decoded_id, cached) = decode_cached_function_entry(&mut dec)?;
                            dec.finish()?;
                            if decoded_id != decl_id {
                                return Err(nir::codec::CodecError::InvalidValue(
                                    "cold function index declaration mismatch",
                                ));
                            }
                            local.push((decl_id, cached));
                        }
                        Ok(local)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join().unwrap_or(Err(nir::codec::CodecError::InvalidValue(
                        "parallel cold function decode worker panicked",
                    )))
                })
                .collect()
        });
        let mut out = BTreeMap::new();
        for res in chunk_results {
            for (decl_id, cached) in res? {
                out.insert(decl_id, cached);
            }
        }
        Ok(out)
    }
}

/// Elaborated upstream function bodies and open definitions reusable across compiles.
#[derive(Clone, Debug, Default)]
pub struct CachedUpstreamBodies {
    pub functions: BTreeMap<DeclarationId, CachedUpstreamFunction>,
    /// Optional indexed on-demand cold function store from `FLUB` v5.
    pub lazy_functions: Option<LazyUpstreamFunctions>,
    /// Pre-elaborated upstream open definitions.
    pub(super) open_definitions: BTreeMap<DeclarationId, CachedOpenDefinition>,
    /// Pre-checked upstream pattern generators, code generators, and data consumers.
    pub(super) checked_generators: BTreeMap<(DeclarationId, u8), CachedUpstreamGenerator>,
    /// Stage 5 HIR semantic hashes (`header_hash`, `body_hash`, `transparency`)
    /// keyed by canonical [`DeclarationId`].
    pub item_hashes: BTreeMap<DeclarationId, hir::HirItemHash>,
    /// Fine-grained `build.*` configuration keys actually read during
    /// elaboration/comptime evaluation of this compilation.
    pub tracked_build_keys: BTreeSet<String>,
    /// Pre-computed concrete dispatch instances for the verified upstream
    /// package prefix, avoiding re-draining upstream functions and impls on
    /// downstream-only edits.
    pub upstream_dispatch: Option<crate::materialization::CachedUpstreamDispatch>,
    /// Pre-elaborated post-Phase-A declaration world for the closed upstream
    /// package prefix, enabling direct `Checker` hydration on downstream edits.
    pub declaration_world: Option<std::sync::Arc<world_cache::UpstreamDeclarationWorld>>,
    /// Compact match metadata copied out of the decoded declaration world so
    /// pre-hydration checks work even when the world is stored in `takeable_world`.
    pub world_meta: Option<world_cache::WorldMatchMeta>,
    /// Single-shot owned declaration world slot enabling zero-clone move
    /// hydration (`hydrate_owned`) when this `CachedUpstreamBodies` is not
    /// shared across queries in a resident cache.
    pub(super) takeable_world: Option<
        std::sync::Arc<std::sync::Mutex<Option<Box<world_cache::UpstreamDeclarationWorld>>>>,
    >,
    /// Unified post-upstream-body refinement registry sharing world-token and
    /// `Refinement` handle identities with both `declaration_world.refinements`
    /// and cached upstream functions that publish refinements.
    pub body_refinements: nir::refinements::Refinements,
}

impl CachedUpstreamBodies {
    pub fn is_empty(&self) -> bool {
        self.functions.is_empty()
            && self
                .lazy_functions
                .as_ref()
                .is_none_or(LazyUpstreamFunctions::is_empty)
            && self.open_definitions.is_empty()
            && self.checked_generators.is_empty()
            && self.upstream_dispatch.is_none()
            && self.declaration_world.is_none()
            && self.takeable_world.is_none()
    }

    pub(super) fn world_derivation_meta(
        &self,
    ) -> Option<(
        u32,
        &BTreeSet<u64>,
        &BTreeMap<(OwnerId, u32), OwnerId>,
        &BTreeSet<OwnerId>,
    )> {
        if let Some(meta) = self.world_meta.as_ref() {
            return Some((
                meta.upstream_owner_end,
                &meta.upstream_packages,
                &meta.derivation_defaults,
                &meta.validated_deriver_attrs,
            ));
        }
        self.declaration_world.as_ref().map(|w| {
            (
                w.upstream_owner_end,
                &w.upstream_packages,
                &w.derivation_defaults,
                &w.validated_deriver_attrs,
            )
        })
    }

    pub(super) fn world_matches(
        &self,
        checker: &Checker<'_, '_>,
        upstream_owner_end: u32,
        verified_upstream_packages: &BTreeSet<u64>,
    ) -> bool {
        if let Some(meta) = self.world_meta.as_ref() {
            return meta.matches(checker, upstream_owner_end, verified_upstream_packages);
        }
        self.declaration_world
            .as_ref()
            .is_some_and(|w| w.matches(checker, upstream_owner_end, verified_upstream_packages))
    }

    pub(super) fn take_declaration_world(&self) -> Option<world_cache::UpstreamDeclarationWorld> {
        self.takeable_world
            .as_ref()
            .and_then(|slot| slot.lock().ok())
            .and_then(|mut guard| guard.take())
            .map(|boxed| *boxed)
    }

    pub fn function_count(&self) -> usize {
        self.functions.len().max(
            self.lazy_functions
                .as_ref()
                .map_or(0, LazyUpstreamFunctions::len),
        )
    }

    pub fn cold_entry(&self, decl_id: DeclarationId) -> Option<ColdFnEntry> {
        if let Some(lazy) = &self.lazy_functions
            && let Some(entry) = lazy.entry(decl_id)
        {
            return Some(entry);
        }
        self.functions
            .get(&decl_id)
            .map(|cached| ColdFnEntry::from_cached(cached, 0, 0))
    }

    fn get_cached_fn(&self, decl_id: DeclarationId) -> Option<CachedFnRef<'_>> {
        if let Some(cached) = self.functions.get(&decl_id) {
            return Some(CachedFnRef::Borrowed(cached));
        }
        self.lazy_functions
            .as_ref()
            .and_then(|lazy| lazy.get(decl_id))
            .map(CachedFnRef::Owned)
    }

    pub fn has_all_functions_materialized(&self) -> bool {
        self.lazy_functions
            .as_ref()
            .is_none_or(|lazy| self.functions.len() >= lazy.len())
    }

    /// Return a clone with all indexed cold functions eagerly decoded into
    /// `self.functions` (in parallel across `jobs` threads).
    pub fn with_materialized_functions(&self, jobs: usize) -> nir::codec::CodecResult<Self> {
        let mut materialized = self.clone();
        if let Some(lazy) = materialized.lazy_functions.take()
            && materialized.functions.len() < lazy.len()
        {
            let mut decoded = lazy.decode_all_parallel(jobs)?;
            for (id, func) in std::mem::take(&mut materialized.functions) {
                decoded.insert(id, func);
            }
            materialized.functions = decoded;
        }
        Ok(materialized)
    }
}

enum CachedFnRef<'a> {
    Borrowed(&'a CachedUpstreamFunction),
    Owned(std::sync::Arc<CachedUpstreamFunction>),
}

impl std::ops::Deref for CachedFnRef<'_> {
    type Target = CachedUpstreamFunction;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Borrowed(r) => r,
            Self::Owned(a) => a,
        }
    }
}

/// Controls incremental upstream skip gates and multi-threaded verification.
#[derive(Clone, Debug, Default)]
pub struct IncrementalOptions {
    /// Semantic package identities whose source declarations and implementations
    /// already passed contract inheritance, purity, and machine-flow checks in
    /// the upstream base.
    pub verified_upstream_packages: BTreeSet<u64>,
    /// Pre-elaborated source function bodies and open definitions for verified
    /// upstream declarations.
    pub cached_upstream_bodies: Option<std::sync::Arc<CachedUpstreamBodies>>,
    /// Semantic upstream package identities whose upstream bodies/open definitions
    /// may be recorded for reuse after all checks succeed.
    pub record_upstream_packages: BTreeSet<u64>,
    /// Worker count for parallel verification passes (`None` uses default).
    pub jobs: Option<usize>,
    /// Stage 5 HIR semantic hashes from the previous compilation for Early Cutoff diffing.
    pub item_hashes: BTreeMap<DeclarationId, hir::HirItemHash>,
    /// Fine-grained `build.*` configuration keys tracked from prior compilation.
    pub tracked_build_keys: BTreeSet<String>,
    /// When `true` (e.g. `luna check` without NIR dump/build/test), defer
    /// decoding/materializing plain verified upstream runtime function bodies
    /// unless transitively reachable from downstream declarations.
    pub check_only_reachable_upstream: bool,
    /// Closed upstream package prefix identities used to stratify declaration
    /// elaboration into Phase A (upstream prefix) followed by Phase B
    /// (downstream suffix), ensuring identical cold and warm NIR output even
    /// when `declaration_world` is hydrated from cache.
    pub upstream_packages: BTreeSet<u64>,
    /// When `true` (one-shot CLI invocations only, never daemon/LSP/tests),
    /// skip synchronous `Checker` deallocation after elaboration succeeds
    /// so the OS reclaims process memory on exit.
    pub single_shot: bool,
}

/// Stage 5 classification of how a single top-level declaration changed between
/// two HIR snapshots (`docs/compilation/incremental-architecture.md` §二.2 Stage 5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HirChangeKind {
    /// Header hash or transparency changed (or item added/removed): invalidates
    /// downstream `ExportSlot` / `ImplSlot` / signature consumers.
    HeaderChanged,
    /// Header hash unchanged, body hash changed on a `Transparent` item
    /// (`comptime fn`, `quote fn`, `inline fn`, generic fn, private fn,
    /// `const`, `typealias`): pushes `MaybeDirty` downstream while permitting
    /// secondary result-level Early Cutoff when evaluated outputs match.
    TransparentBodyChanged,
    /// Header hash unchanged, body hash changed on an `Opaque` item (ordinary
    /// non-generic `pub fn` or non-generic runtime `impl` method): triggers
    /// strong Early Cutoff so downstream stays `Clean`.
    OpaqueBodyChanged,
}

impl std::fmt::Display for HirChangeKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::HeaderChanged => "header-changed",
            Self::TransparentBodyChanged => "transparent-body-changed",
            Self::OpaqueBodyChanged => "opaque-body-changed",
        })
    }
}

/// Result of Stage 5 HIR semantic diffing across two package snapshots.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HirChangeSet {
    /// Items whose header changed, transparency changed, or that were added/removed.
    pub header_changed: BTreeSet<DeclarationId>,
    /// Transparent items whose body changed with an unchanged header
    /// (push `MaybeDirty`, allow secondary result-level Early Cutoff).
    pub transparent_body_changed: BTreeSet<DeclarationId>,
    /// Opaque items whose body changed with an unchanged header
    /// (strong Early Cutoff: downstream stays `Clean`).
    pub opaque_body_changed: BTreeSet<DeclarationId>,
    /// Items whose header, body, and transparency are all identical.
    pub unchanged: BTreeSet<DeclarationId>,
}

impl HirChangeSet {
    /// Returns `true` if no declaration changed in header or body.
    pub fn is_empty(&self) -> bool {
        self.header_changed.is_empty()
            && self.transparent_body_changed.is_empty()
            && self.opaque_body_changed.is_empty()
    }

    /// Return the Stage 5 change classification for `id`, or `None` if unchanged/absent.
    pub fn classify(&self, id: DeclarationId) -> Option<HirChangeKind> {
        if self.header_changed.contains(&id) {
            Some(HirChangeKind::HeaderChanged)
        } else if self.transparent_body_changed.contains(&id) {
            Some(HirChangeKind::TransparentBodyChanged)
        } else if self.opaque_body_changed.contains(&id) {
            Some(HirChangeKind::OpaqueBodyChanged)
        } else {
            None
        }
    }

    /// Returns `true` iff `id` triggers strong Early Cutoff (downstream stays `Clean`).
    pub fn triggers_strong_cutoff(&self, id: DeclarationId) -> bool {
        self.opaque_body_changed.contains(&id)
    }

    /// Returns `true` iff `id` must push `MaybeDirty` to downstream consumers.
    pub fn pushes_maybe_dirty(&self, id: DeclarationId) -> bool {
        self.header_changed.contains(&id) || self.transparent_body_changed.contains(&id)
    }

    /// Returns `true` when secondary result-level Early Cutoff succeeds for a
    /// `TransparentBodyChanged` item (its evaluated/inferred result fingerprint matches).
    pub fn secondary_cutoff_matches(old_result_fp: [u8; 32], new_result_fp: [u8; 32]) -> bool {
        old_result_fp == new_result_fp
    }

    /// Push Stage 5 dirty propagation into a [`query::PushPullEngine`]:
    /// - `header_changed` and `transparent_body_changed` push `MaybeDirty` to dependents.
    /// - `opaque_body_changed` triggers strong Early Cutoff and does NOT push `MaybeDirty`
    ///   to downstream consumers (they remain `Clean`).
    pub fn apply_to_push_pull(
        &self,
        engine: &query::PushPullEngine,
        mut slot_for: impl FnMut(DeclarationId) -> query::SlotKey,
    ) {
        for &id in self
            .header_changed
            .iter()
            .chain(self.transparent_body_changed.iter())
        {
            engine.push_dirty(&slot_for(id));
        }
    }
}

impl std::fmt::Display for HirChangeSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("(hir-change-set (header-changed")?;
        for id in &self.header_changed {
            write!(f, " {id}")?;
        }
        f.write_str(") (transparent-body-changed")?;
        for id in &self.transparent_body_changed {
            write!(f, " {id}")?;
        }
        f.write_str(") (opaque-body-changed")?;
        for id in &self.opaque_body_changed {
            write!(f, " {id}")?;
        }
        f.write_str(") (unchanged")?;
        for id in &self.unchanged {
            write!(f, " {id}")?;
        }
        f.write_str("))")
    }
}

/// Compute Stage 5 HIR semantic hashes for every owner in `package`, keyed by
/// canonical [`DeclarationId`].
pub fn compute_package_item_hashes(
    package: &hir::Package<'_>,
    package_identities: &BTreeMap<u32, u64>,
) -> BTreeMap<DeclarationId, hir::HirItemHash> {
    hir::hash::hash_package_items(package)
        .into_iter()
        .filter(|(owner, _)| {
            // Syntax-only import / `impl use` owners have no scanned `DefId`
            // (so `declaration()` would fall back to dense `OwnerId` and could
            // collide with real declarations). `ItemKind::ImplUse` is already
            // folded into its enclosing `Mod`/`Struct`/`Enum` header hash.
            !matches!(
                package.item(*owner).map(|item| &item.kind),
                Some(hir::ItemKind::Use(_) | hir::ItemKind::ImplUse(_))
            )
        })
        .map(|(owner, item_hash)| (declaration(package, package_identities, owner), item_hash))
        .collect()
}

/// Diff two Stage 5 HIR hash maps into [`HirChangeSet`], classifying every item
/// into `HeaderChanged`, `TransparentBodyChanged`, `OpaqueBodyChanged`, or unchanged.
pub fn diff_hir_changes(
    old: &BTreeMap<DeclarationId, hir::HirItemHash>,
    new: &BTreeMap<DeclarationId, hir::HirItemHash>,
) -> HirChangeSet {
    let mut changes = HirChangeSet::default();
    for (&id, old_hash) in old {
        match new.get(&id) {
            None => {
                changes.header_changed.insert(id);
            }
            Some(new_hash) => {
                if old_hash.header_hash != new_hash.header_hash
                    || old_hash.transparency != new_hash.transparency
                {
                    changes.header_changed.insert(id);
                } else if old_hash.body_hash != new_hash.body_hash {
                    match new_hash.transparency {
                        hir::BodyTransparency::Opaque => {
                            changes.opaque_body_changed.insert(id);
                        }
                        hir::BodyTransparency::Transparent => {
                            changes.transparent_body_changed.insert(id);
                        }
                    }
                } else {
                    changes.unchanged.insert(id);
                }
            }
        }
    }
    for &id in new.keys() {
        if !old.contains_key(&id) {
            changes.header_changed.insert(id);
        }
    }
    changes
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct BodySideState {
    next_runtime_id: u32,
    generated_functions_reservations: usize,
    generated_functions_checking: usize,
    structs: usize,
    enums: usize,
    newtypes: usize,
    alias_contracts: usize,
    computed_scalar_packets: usize,
    internal_return_empty_replacements: usize,
    code_packet_nominals: usize,
    runtime_domains: usize,
    global_runtime_deliveries: usize,
    pending_refinements: usize,
    volatile_storage: usize,
    layout_alignments: usize,
    observed_associated_types: usize,
    delivered_types: usize,
    constants: usize,
    ordinary_behavior_other: usize,
    default_behavior_functions: usize,
    safety_other_levels: usize,
    safety_other_decreases: usize,
    safety_predicate_labels: usize,
    match_plans_other: usize,
    declared_theory_nullary: usize,
    spec_functions_other: usize,
    checked_runtime_functions_other: usize,
    checked_pattern_functions: usize,
    reflection_spans: (usize, usize, usize, usize, usize, usize),
    closed_const_regions: usize,
    open_functions_len: usize,
    checked_implementations: usize,
    signature_type_uses: usize,
    pending_const_addresses: usize,
}

fn reflection_span_counts(
    spans: &n::ReflectionSpans,
) -> (usize, usize, usize, usize, usize, usize) {
    (
        spans.structs.len(),
        spans.struct_fields.len(),
        spans.record_fields.len(),
        spans.enums.len(),
        spans.enum_variants.len(),
        spans.enum_variant_fields.len(),
    )
}

fn body_match_plan_bounds(decl_id: DeclarationId) -> (n::MatchPlanKey, n::MatchPlanKey) {
    (
        n::MatchPlanKey {
            function: Some(decl_id),
            source: n::SourceRange { start: 0, end: 0 },
        },
        n::MatchPlanKey {
            function: Some(decl_id),
            source: n::SourceRange {
                start: u32::MAX,
                end: u32::MAX,
            },
        },
    )
}

fn checker_body_side_state(
    checker: &Checker<'_, '_>,
    owner: OwnerId,
    decl_id: DeclarationId,
    expected_self_ordinary_behavior: usize,
) -> BodySideState {
    let (plan_start, plan_end) = body_match_plan_bounds(decl_id);
    let self_match_plans = checker
        .match_plans
        .plans
        .range(plan_start..=plan_end)
        .count();
    BodySideState {
        next_runtime_id: checker.next_runtime_id,
        generated_functions_reservations: checker.generated_functions.reservations_len(),
        generated_functions_checking: checker.generated_functions.checking_len(),
        structs: checker.structs.len(),
        enums: checker.enums.len(),
        newtypes: checker.newtypes.len(),
        alias_contracts: checker.alias_contracts.len(),
        computed_scalar_packets: checker.computed_scalar_packets.len(),
        internal_return_empty_replacements: checker.internal_return_empty_replacements.len(),
        code_packet_nominals: checker.code_packet_nominals.len(),
        runtime_domains: checker.runtime_domains.len(),
        global_runtime_deliveries: checker.global_runtime_deliveries.len(),
        pending_refinements: checker.pending_refinements.len(),
        volatile_storage: checker.volatile_storage.entry_count(),
        layout_alignments: checker.layout_alignments.entry_count(),
        observed_associated_types: checker.observed_associated_types.len(),
        delivered_types: checker.delivered_types.len(),
        constants: checker.constants.len(),
        ordinary_behavior_other: checker
            .ordinary_behavior_functions
            .len()
            .saturating_sub(expected_self_ordinary_behavior),
        default_behavior_functions: checker.default_behavior_functions.len(),
        safety_other_levels: checker
            .safety_contracts
            .levels
            .len()
            .saturating_sub(usize::from(
                checker.safety_contracts.levels.contains_key(&decl_id),
            )),
        safety_other_decreases: checker.safety_contracts.decreases.len().saturating_sub(
            usize::from(checker.safety_contracts.decreases.contains_key(&decl_id)),
        ),
        safety_predicate_labels: checker.safety_contracts.predicate_labels.len(),
        match_plans_other: checker
            .match_plans
            .plans
            .len()
            .saturating_sub(self_match_plans),
        declared_theory_nullary: checker.declared_theory.formed_nullary_nominals().len(),
        spec_functions_other: checker
            .spec_functions
            .len()
            .saturating_sub(usize::from(checker.spec_functions.contains_key(&owner))),
        checked_runtime_functions_other: checker.checked_runtime_functions.len().saturating_sub(
            usize::from(checker.checked_runtime_functions.contains_key(&owner)),
        ),
        checked_pattern_functions: checker.checked_pattern_functions.len(),
        reflection_spans: reflection_span_counts(&checker.reflection_spans),
        closed_const_regions: checker.closed_const_regions.len(),
        open_functions_len: checker.open_functions.len(),
        checked_implementations: checker.checked_implementations.len(),
        signature_type_uses: checker.signature_type_uses.len(),
        pending_const_addresses: checker.pending_const_addresses.len(),
    }
}

fn predicate_roles_compatible(
    checker: &Checker<'_, '_>,
    roles: &[(n::SourceRange, n::PredicateRole)],
) -> bool {
    roles.iter().all(|(site, role)| {
        checker
            .safety_contracts
            .predicate_roles
            .get(site)
            .is_none_or(|existing| existing == role)
    })
}

fn generated_and_def_id_compatible(
    checker: &Checker<'_, '_>,
    added_generated_functions: &[n::Function],
    generated_next_base: u32,
    generated_next_delta: u32,
    def_identity_base: u32,
    def_identity_delta: u32,
    def_identity_escapes: bool,
) -> bool {
    if generated_next_delta != 0
        && checker.generated_functions.next_identity() != generated_next_base
    {
        return false;
    }
    if added_generated_functions
        .iter()
        .any(|func| checker.generated_functions.body(func.declaration).is_some())
    {
        return false;
    }
    if def_identity_delta != 0
        && def_identity_escapes
        && checker.definition_identities.next() != def_identity_base
    {
        return false;
    }
    true
}

fn def_identities_escape_open(
    before_def_id: u32,
    after_def_id: u32,
    default_types: &BTreeMap<usize, Term>,
    ordinary_behavior_function: Option<&n::Function>,
    match_plans: &[(n::MatchPlanKey, n::MatchPlan)],
    decreases: Option<&Vec<n::Expr>>,
    added_generated_functions: &[n::Function],
) -> bool {
    if before_def_id >= after_def_id {
        return false;
    }
    if default_types.is_empty()
        && ordinary_behavior_function.is_none()
        && match_plans.is_empty()
        && decreases.is_none()
        && added_generated_functions.is_empty()
    {
        return false;
    }
    let mut enc = nir::codec::Encoder::new();
    enc.set_watched_declaration_local_range(before_def_id, after_def_id);
    let check = (|| -> nir::codec::CodecResult {
        for ty in default_types.values() {
            enc.write_term(ty)?;
        }
        if let Some(func) = ordinary_behavior_function {
            enc.write_function(func)?;
        }
        for (key, plan) in match_plans {
            enc.write_match_plan_key(*key);
            enc.write_match_plan(plan)?;
        }
        if let Some(exprs) = decreases {
            for expr in exprs {
                enc.write_expr(expr)?;
            }
        }
        for func in added_generated_functions {
            enc.write_function(func)?;
        }
        Ok(())
    })();
    check.is_err() || enc.watched_declaration_local_hit()
}

fn def_identities_escape_function(
    before_def_id: u32,
    after_def_id: u32,
    function: &n::Function,
    match_plans: &[(n::MatchPlanKey, n::MatchPlan)],
    decreases: Option<&Vec<n::Expr>>,
    added_generated_functions: &[n::Function],
) -> bool {
    if before_def_id >= after_def_id {
        return false;
    }
    let mut enc = nir::codec::Encoder::new();
    enc.set_watched_declaration_local_range(before_def_id, after_def_id);
    let check = (|| -> nir::codec::CodecResult {
        enc.write_function(function)?;
        for (key, plan) in match_plans {
            enc.write_match_plan_key(*key);
            enc.write_match_plan(plan)?;
        }
        if let Some(exprs) = decreases {
            for expr in exprs {
                enc.write_expr(expr)?;
            }
        }
        for func in added_generated_functions {
            enc.write_function(func)?;
        }
        Ok(())
    })();
    check.is_err() || enc.watched_declaration_local_hit()
}

#[allow(clippy::too_many_arguments)]
fn replay_side_outputs(
    checker: &mut Checker<'_, '_>,
    decl_id: DeclarationId,
    match_plans: &[(n::MatchPlanKey, n::MatchPlan)],
    safety_level: Option<n::SafetyLevel>,
    decreases: Option<&Vec<n::Expr>>,
    predicate_roles: &[(n::SourceRange, n::PredicateRole)],
    added_expansion_sources: &[n::ExpansionSource],
    temp_binding_delta: u32,
    added_generated_functions: &[n::Function],
    generated_next_delta: u32,
    def_identity_delta: u32,
) {
    for (key, plan) in match_plans {
        checker.match_plans.insert(*key, plan.clone());
    }
    if let Some(level) = safety_level {
        checker.safety_contracts.levels.insert(decl_id, level);
    }
    if let Some(owner) = checker.source_declarations.owner(decl_id) {
        checker.record_contract_boundary(owner, decl_id);
    }
    if let Some(decreases) = decreases {
        checker
            .safety_contracts
            .decreases
            .insert(decl_id, decreases.clone());
    }
    for (site, role) in predicate_roles {
        checker
            .safety_contracts
            .predicate_roles
            .insert(*site, *role);
    }
    checker
        .expansion_sources
        .extend_from_slice(added_expansion_sources);
    checker.next_temporary_binding += temp_binding_delta;
    if generated_next_delta != 0 {
        checker
            .generated_functions
            .advance_next(generated_next_delta);
    }
    for func in added_generated_functions {
        checker.generated_functions.publish(func.clone());
    }
    if def_identity_delta != 0 {
        checker
            .definition_identities
            .advance(def_identity_delta)
            .expect("definition identity cursor overflow");
    }
}

fn collect_body_match_plans(
    checker: &Checker<'_, '_>,
    decl_id: DeclarationId,
) -> Vec<(n::MatchPlanKey, n::MatchPlan)> {
    let (plan_start, plan_end) = body_match_plan_bounds(decl_id);
    checker
        .match_plans
        .plans
        .range(plan_start..=plan_end)
        .map(|(key, plan)| (*key, plan.clone()))
        .collect()
}

pub(super) fn expected_package_defaults(
    checker: &Checker<'_, '_>,
    owner: OwnerId,
    template_behavior: bool,
) -> Vec<(usize, n::Expr)> {
    if template_behavior {
        return Vec::new();
    }
    checker.defaults.get(&owner).map_or_else(Vec::new, |slots| {
        slots
            .iter()
            .enumerate()
            .filter_map(|(index, value)| value.clone().map(|value| (index, value)))
            .collect()
    })
}

pub(super) struct UpstreamBodyRecorder {
    pub(super) bodies: CachedUpstreamBodies,
    known_predicate_roles: BTreeSet<n::SourceRange>,
    known_unchecked_open: BTreeSet<OwnerId>,
    attempted_functions: BTreeSet<DeclarationId>,
}

pub(super) struct PendingOpenRecord {
    owner: OwnerId,
    decl_id: DeclarationId,
    initial_requires_open: bool,
    initial_input_domains: Vec<(Sort, Option<Term>)>,
    initial_declared_signature: Option<Term>,
    initial_type_parameters: Vec<DeclarationId>,
    initial_requirements: Vec<n::TypePredicate>,
    initial_capabilities: Vec<n::TraitRequirement>,
    initial_result_guarantees: Option<(DeclarationId, Vec<n::TypePredicate>)>,
    initial_defaults: Vec<(usize, n::Expr)>,
    before_state: BodySideState,
    before_expansion_len: usize,
    before_temp: u32,
    before_roles_len: usize,
    before_ordinary_len: usize,
    before_gen_next: u32,
    before_gen_bodies: usize,
    before_def_id: u32,
    before_refinements_len: usize,
}

pub(super) struct PendingFunctionRecord {
    owner: OwnerId,
    decl_id: DeclarationId,
    template_behavior: bool,
    is_spec: bool,
    before_state: BodySideState,
    before_expansion_len: usize,
    before_temp: u32,
    before_roles_len: usize,
    before_gen_next: u32,
    before_gen_bodies: usize,
    before_def_id: u32,
    before_refinements_len: usize,
}

impl UpstreamBodyRecorder {
    pub(super) fn new(checker: &Checker<'_, '_>) -> Self {
        let known_predicate_roles = checker
            .safety_contracts
            .predicate_roles
            .keys()
            .copied()
            .collect();
        let known_unchecked_open = checker
            .open_functions
            .iter()
            .filter(|(_, def)| !def.is_checked())
            .map(|(&owner, _)| owner)
            .collect();
        Self {
            bodies: CachedUpstreamBodies::default(),
            known_predicate_roles,
            known_unchecked_open,
            attempted_functions: BTreeSet::new(),
        }
    }

    pub(super) fn has_attempted_function(&self, decl_id: DeclarationId) -> bool {
        self.attempted_functions.contains(&decl_id)
    }

    fn take_new_predicate_roles(
        &mut self,
        checker: &Checker<'_, '_>,
        before_roles_len: usize,
    ) -> Option<Vec<(n::SourceRange, n::PredicateRole)>> {
        let after_len = checker.safety_contracts.predicate_roles.len();
        if after_len == before_roles_len {
            return Some(Vec::new());
        }
        let mut added = Vec::new();
        for (&site, &role) in &checker.safety_contracts.predicate_roles {
            if self.known_predicate_roles.insert(site) {
                added.push((site, role));
            }
        }
        if after_len == before_roles_len + added.len() {
            Some(added)
        } else {
            None
        }
    }

    pub(super) fn begin_open(
        &self,
        checker: &Checker<'_, '_>,
        owner: OwnerId,
        decl_id: DeclarationId,
    ) -> Option<PendingOpenRecord> {
        let def = checker.open_functions.get(&owner)?;
        if def.is_checked() {
            return None;
        }
        Some(PendingOpenRecord {
            owner,
            decl_id,
            initial_requires_open: def.requires_open_instance(),
            initial_input_domains: def.input_domains(),
            initial_declared_signature: checker
                .declared_signature(owner)
                .map(|sig| sig.into_owned()),
            initial_type_parameters: checker.type_parameters[&owner].clone(),
            initial_requirements: checker.definition_requirements(owner),
            initial_capabilities: checker
                .capabilities
                .get(&owner)
                .cloned()
                .unwrap_or_default(),
            initial_result_guarantees: checker.result_guarantees.get(&owner).cloned(),
            initial_defaults: expected_package_defaults(checker, owner, false),
            before_state: checker_body_side_state(checker, owner, decl_id, 0),
            before_expansion_len: checker.expansion_sources.len(),
            before_temp: checker.next_temporary_binding,
            before_roles_len: checker.safety_contracts.predicate_roles.len(),
            before_ordinary_len: checker.ordinary_behavior_functions.len(),
            before_gen_next: checker.generated_functions.next_identity(),
            before_gen_bodies: checker.generated_functions.bodies_len(),
            before_def_id: checker.definition_identities.next(),
            before_refinements_len: checker.refinements.len(),
        })
    }

    pub(super) fn finish_open(&mut self, checker: &Checker<'_, '_>, pending: PendingOpenRecord) {
        let added_roles = self.take_new_predicate_roles(checker, pending.before_roles_len);
        let mut touched_other_open = false;
        let mut newly_checked = Vec::new();
        for &other in &self.known_unchecked_open {
            if checker
                .open_functions
                .get(&other)
                .is_some_and(open_functions::Definition::is_checked)
            {
                newly_checked.push(other);
                if other != pending.owner {
                    touched_other_open = true;
                }
            }
        }
        for id in newly_checked {
            self.known_unchecked_open.remove(&id);
        }
        if touched_other_open {
            return;
        }
        let Some(predicate_roles) = added_roles else {
            return;
        };
        let ordinary_after = checker.ordinary_behavior_functions.len();
        let added_ordinary = ordinary_after.checked_sub(pending.before_ordinary_len);
        let (ordinary_behavior_function, expected_self_ordinary) = match added_ordinary {
            Some(0) => (None, 0),
            Some(1) => {
                let candidate = &checker.ordinary_behavior_functions[pending.before_ordinary_len];
                if candidate.declaration != pending.decl_id {
                    return;
                }
                (Some(candidate.clone()), 1)
            }
            _ => {
                return;
            }
        };
        let after_state = checker_body_side_state(
            checker,
            pending.owner,
            pending.decl_id,
            expected_self_ordinary,
        );
        if after_state != pending.before_state
            || checker.refinements.len() != pending.before_refinements_len
        {
            return;
        }
        let Some(temp_binding_delta) = checker
            .next_temporary_binding
            .checked_sub(pending.before_temp)
        else {
            return;
        };
        if checker.expansion_sources.len() < pending.before_expansion_len {
            return;
        }
        let Some(generated_next_delta) = checker
            .generated_functions
            .next_identity()
            .checked_sub(pending.before_gen_next)
        else {
            return;
        };
        if checker.generated_functions.bodies_len() < pending.before_gen_bodies {
            return;
        }
        let after_def_id = checker.definition_identities.next();
        let Some(def_identity_delta) = after_def_id.checked_sub(pending.before_def_id) else {
            return;
        };
        let added_expansion_sources =
            checker.expansion_sources[pending.before_expansion_len..].to_vec();
        let added_generated_functions = checker
            .generated_functions
            .bodies_since(pending.before_gen_bodies)
            .to_vec();
        let Some(checked_outcome) = checker
            .open_functions
            .get(&pending.owner)
            .and_then(open_functions::Definition::checked_outcome)
        else {
            return;
        };
        let match_plans = collect_body_match_plans(checker, pending.decl_id);
        let decreases = checker
            .safety_contracts
            .decreases
            .get(&pending.decl_id)
            .cloned();
        let def_identity_escapes = def_identities_escape_open(
            pending.before_def_id,
            after_def_id,
            &checked_outcome.default_types,
            ordinary_behavior_function.as_ref(),
            &match_plans,
            decreases.as_ref(),
            &added_generated_functions,
        );
        self.bodies.open_definitions.insert(
            pending.decl_id,
            CachedOpenDefinition {
                initial_owner: pending.owner,
                initial_requires_open: pending.initial_requires_open,
                initial_input_domains: pending.initial_input_domains,
                initial_declared_signature: pending.initial_declared_signature,
                initial_type_parameters: pending.initial_type_parameters,
                initial_requirements: pending.initial_requirements,
                initial_capabilities: pending.initial_capabilities,
                initial_result_guarantees: pending.initial_result_guarantees,
                initial_defaults: pending.initial_defaults,
                checked_outcome,
                ordinary_behavior_function,
                match_plans,
                safety_level: checker
                    .safety_contracts
                    .levels
                    .get(&pending.decl_id)
                    .copied(),
                decreases,
                predicate_roles,
                expansion_sources_base: pending.before_expansion_len,
                added_expansion_sources,
                temp_binding_base: pending.before_temp,
                temp_binding_delta,
                added_generated_functions,
                generated_next_base: pending.before_gen_next,
                generated_next_delta,
                def_identity_base: pending.before_def_id,
                def_identity_delta,
                def_identity_escapes,
            },
        );
    }

    pub(super) fn begin_function(
        &self,
        checker: &Checker<'_, '_>,
        owner: OwnerId,
        decl_id: DeclarationId,
        template_behavior: bool,
        is_spec: bool,
    ) -> PendingFunctionRecord {
        PendingFunctionRecord {
            owner,
            decl_id,
            template_behavior,
            is_spec,
            before_state: checker_body_side_state(checker, owner, decl_id, 0),
            before_expansion_len: checker.expansion_sources.len(),
            before_temp: checker.next_temporary_binding,
            before_roles_len: checker.safety_contracts.predicate_roles.len(),
            before_gen_next: checker.generated_functions.next_identity(),
            before_gen_bodies: checker.generated_functions.bodies_len(),
            before_def_id: checker.definition_identities.next(),
            before_refinements_len: checker.refinements.len(),
        }
    }

    pub(super) fn finish_function(
        &mut self,
        checker: &Checker<'_, '_>,
        pending: PendingFunctionRecord,
        function: std::sync::Arc<n::Function>,
    ) {
        self.attempted_functions.insert(pending.decl_id);
        let Some(predicate_roles) =
            self.take_new_predicate_roles(checker, pending.before_roles_len)
        else {
            return;
        };
        let after_state = checker_body_side_state(checker, pending.owner, pending.decl_id, 0);
        if after_state != pending.before_state {
            return;
        }
        let Some(temp_binding_delta) = checker
            .next_temporary_binding
            .checked_sub(pending.before_temp)
        else {
            return;
        };
        if checker.expansion_sources.len() < pending.before_expansion_len {
            return;
        }
        let Some(generated_next_delta) = checker
            .generated_functions
            .next_identity()
            .checked_sub(pending.before_gen_next)
        else {
            return;
        };
        if checker.generated_functions.bodies_len() < pending.before_gen_bodies {
            return;
        }
        let after_def_id = checker.definition_identities.next();
        let Some(def_identity_delta) = after_def_id.checked_sub(pending.before_def_id) else {
            return;
        };
        let Some(refinements_delta) = checker
            .refinements
            .len()
            .checked_sub(pending.before_refinements_len)
        else {
            return;
        };
        let (Ok(refinements_base), Ok(refinements_delta)) = (
            u32::try_from(pending.before_refinements_len),
            u32::try_from(refinements_delta),
        ) else {
            return;
        };
        let added_expansion_sources =
            checker.expansion_sources[pending.before_expansion_len..].to_vec();
        let added_generated_functions = checker
            .generated_functions
            .bodies_since(pending.before_gen_bodies)
            .to_vec();
        let match_plans = collect_body_match_plans(checker, pending.decl_id);
        let decreases = checker
            .safety_contracts
            .decreases
            .get(&pending.decl_id)
            .cloned();
        let def_identity_escapes = def_identities_escape_function(
            pending.before_def_id,
            after_def_id,
            &function,
            &match_plans,
            decreases.as_ref(),
            &added_generated_functions,
        );
        self.bodies.functions.insert(
            pending.decl_id,
            CachedUpstreamFunction {
                function,
                is_template_behavior: pending.template_behavior,
                is_spec: pending.is_spec,
                match_plans,
                safety_level: checker
                    .safety_contracts
                    .levels
                    .get(&pending.decl_id)
                    .copied(),
                decreases,
                predicate_roles,
                expansion_sources_base: pending.before_expansion_len,
                added_expansion_sources,
                temp_binding_base: pending.before_temp,
                temp_binding_delta,
                added_generated_functions,
                generated_next_base: pending.before_gen_next,
                generated_next_delta,
                def_identity_base: pending.before_def_id,
                def_identity_delta,
                def_identity_escapes,
                refinements_base,
                refinements_delta,
            },
        );
    }
}

pub(super) fn try_reuse_open_definition(
    checker: &mut Checker<'_, '_>,
    incremental: &IncrementalOptions,
    owner: OwnerId,
    decl_id: DeclarationId,
) -> bool {
    if !incremental
        .verified_upstream_packages
        .contains(&decl_id.package)
        || checker.source_declarations.owner(decl_id) != Some(owner)
    {
        return false;
    }
    let Some(cache) = incremental.cached_upstream_bodies.as_ref() else {
        return false;
    };
    let Some(cached) = cache.open_definitions.get(&decl_id) else {
        return false;
    };
    let Some(current) = checker.open_functions.get(&owner) else {
        return false;
    };
    let needs_default_behavior = checker.default_behavior_functions.contains(&owner)
        && !checker
            .ordinary_behavior_functions
            .iter()
            .any(|function| function.declaration == decl_id);
    if current.is_checked() && !needs_default_behavior {
        return true;
    }
    if owner != cached.initial_owner
        || current.requires_open_instance() != cached.initial_requires_open
        || current.input_domain_refs().ne(cached
            .initial_input_domains
            .iter()
            .map(|(sort, domain)| (*sort, domain.as_ref())))
        || checker.declared_signature(owner).as_deref()
            != cached.initial_declared_signature.as_ref()
        || checker.type_parameters[&owner] != cached.initial_type_parameters
        || !checker.definition_requirements_eq(owner, &cached.initial_requirements)
        || checker
            .capabilities
            .get(&owner)
            .map_or(&[][..], Vec::as_slice)
            != cached.initial_capabilities.as_slice()
        || checker.result_guarantees.get(&owner) != cached.initial_result_guarantees.as_ref()
        || expected_package_defaults(checker, owner, false) != cached.initial_defaults
    {
        return false;
    }
    if !cached.added_expansion_sources.is_empty()
        && checker.expansion_sources.len() != cached.expansion_sources_base
    {
        return false;
    }
    if cached.temp_binding_delta != 0 && checker.next_temporary_binding != cached.temp_binding_base
    {
        return false;
    }
    if !generated_and_def_id_compatible(
        checker,
        &cached.added_generated_functions,
        cached.generated_next_base,
        cached.generated_next_delta,
        cached.def_identity_base,
        cached.def_identity_delta,
        cached.def_identity_escapes,
    ) {
        return false;
    }
    if !predicate_roles_compatible(checker, &cached.predicate_roles) {
        return false;
    }
    if let Some(behavior) = &cached.ordinary_behavior_function {
        if behavior.interface.type_parameters != checker.type_parameters[&owner]
            || !checker.definition_requirements_eq(owner, &behavior.interface.requirements)
            || behavior.interface.capabilities
                != checker
                    .capabilities
                    .get(&owner)
                    .map_or(&[][..], Vec::as_slice)
        {
            return false;
        }
    }
    checker
        .open_functions
        .get_mut(&owner)
        .expect("verified open function definition")
        .apply_checked_outcome(&cached.checked_outcome);
    if let Some(behavior) = &cached.ordinary_behavior_function {
        checker.ordinary_behavior_functions.push(behavior.clone());
    }
    replay_side_outputs(
        checker,
        decl_id,
        &cached.match_plans,
        cached.safety_level,
        cached.decreases.as_ref(),
        &cached.predicate_roles,
        &cached.added_expansion_sources,
        cached.temp_binding_delta,
        &cached.added_generated_functions,
        cached.generated_next_delta,
        cached.def_identity_delta,
    );
    true
}

fn function_contract_compatible(
    checker: &Checker<'_, '_>,
    owner: OwnerId,
    decl_id: DeclarationId,
    signature: &Term,
    template_behavior: bool,
    is_spec: bool,
    cached_fn: &CachedUpstreamFunction,
) -> bool {
    let (expected_result_binder, expected_result_guarantees) = checker
        .result_guarantees
        .get(&owner)
        .map_or((None, &[][..]), |(binder, guarantees)| {
            (Some(*binder), guarantees.as_slice())
        });
    cached_fn.is_template_behavior == template_behavior
        && cached_fn.is_spec == is_spec
        && cached_fn.function.declaration == decl_id
        && cached_fn.function.interface.signature == *signature
        && cached_fn.function.interface.result_type_binder == expected_result_binder
        && cached_fn.function.interface.result_guarantees.as_slice() == expected_result_guarantees
        && cached_fn.function.interface.type_parameters == checker.type_parameters[&owner]
        && checker.definition_requirements_eq(owner, &cached_fn.function.interface.requirements)
        && cached_fn.function.interface.capabilities
            == checker
                .capabilities
                .get(&owner)
                .map_or(&[][..], Vec::as_slice)
        && cached_fn.function.interface.defaults
            == expected_package_defaults(checker, owner, template_behavior)
}

#[allow(clippy::too_many_arguments)]
fn lookup_reusable_function<'a>(
    checker: &Checker<'_, '_>,
    incremental: &'a IncrementalOptions,
    owner: OwnerId,
    decl_id: DeclarationId,
    signature: &Term,
    template_behavior: bool,
    is_spec: bool,
    eligible_upstream_decl: bool,
) -> Option<CachedFnRef<'a>> {
    if !eligible_upstream_decl
        || !incremental
            .verified_upstream_packages
            .contains(&decl_id.package)
    {
        return None;
    }
    let cache = incremental.cached_upstream_bodies.as_ref()?;
    let cached_fn = cache.get_cached_fn(decl_id)?;
    if !function_contract_compatible(
        checker,
        owner,
        decl_id,
        signature,
        template_behavior,
        is_spec,
        &cached_fn,
    ) {
        return None;
    }
    if !cached_fn.added_expansion_sources.is_empty()
        && checker.expansion_sources.len() != cached_fn.expansion_sources_base
    {
        return None;
    }
    if cached_fn.temp_binding_delta != 0
        && checker.next_temporary_binding != cached_fn.temp_binding_base
    {
        return None;
    }
    if !generated_and_def_id_compatible(
        checker,
        &cached_fn.added_generated_functions,
        cached_fn.generated_next_base,
        cached_fn.generated_next_delta,
        cached_fn.def_identity_base,
        cached_fn.def_identity_delta,
        cached_fn.def_identity_escapes,
    ) {
        return None;
    }
    if !predicate_roles_compatible(checker, &cached_fn.predicate_roles) {
        return None;
    }
    if cached_fn.refinements_delta != 0
        && !checker.refinements.can_extend_from_world(
            &cache.body_refinements,
            cached_fn.refinements_base as usize,
            (cached_fn.refinements_base + cached_fn.refinements_delta) as usize,
        )
    {
        return None;
    }
    Some(cached_fn)
}

pub(super) struct PendingGeneratorRecord {
    owner: OwnerId,
    decl_id: DeclarationId,
    kind: GeneratorKind,
    before_state: BodySideState,
    before_checked_generators: usize,
    before_expansion_len: usize,
    before_temp: u32,
    before_roles_len: usize,
    before_gen_next: u32,
    before_gen_bodies: usize,
    before_def_id: u32,
    before_refinements_len: usize,
}

fn count_checked_generators(checker: &Checker<'_, '_>) -> usize {
    checker
        .pattern_generators
        .values()
        .filter(|g| g.checked_operand_ids().is_some())
        .count()
        + checker
            .code_generators
            .values()
            .filter(|g| g.checked_operand_ids().is_some())
            .count()
        + checker
            .data_consumers
            .values()
            .filter(|g| g.checked_operand_ids().is_some())
            .count()
}

fn generator_checked_operands(
    checker: &Checker<'_, '_>,
    owner: OwnerId,
    kind: GeneratorKind,
) -> Option<Vec<hir::HirId>> {
    match kind {
        GeneratorKind::Pattern => checker
            .pattern_generators
            .get(&owner)
            .and_then(|g| g.checked_operand_ids()),
        GeneratorKind::Code => checker
            .code_generators
            .get(&owner)
            .and_then(|g| g.checked_operand_ids()),
        GeneratorKind::DataConsumer => checker
            .data_consumers
            .get(&owner)
            .and_then(|g| g.checked_operand_ids()),
    }
}

impl UpstreamBodyRecorder {
    pub(super) fn begin_generator(
        &self,
        checker: &Checker<'_, '_>,
        owner: OwnerId,
        decl_id: DeclarationId,
        kind: GeneratorKind,
    ) -> Option<PendingGeneratorRecord> {
        if generator_checked_operands(checker, owner, kind).is_some() {
            return None;
        }
        Some(PendingGeneratorRecord {
            owner,
            decl_id,
            kind,
            before_state: checker_body_side_state(checker, owner, decl_id, 0),
            before_checked_generators: count_checked_generators(checker),
            before_expansion_len: checker.expansion_sources.len(),
            before_temp: checker.next_temporary_binding,
            before_roles_len: checker.safety_contracts.predicate_roles.len(),
            before_gen_next: checker.generated_functions.next_identity(),
            before_gen_bodies: checker.generated_functions.bodies_len(),
            before_def_id: checker.definition_identities.next(),
            before_refinements_len: checker.refinements.len(),
        })
    }

    pub(super) fn finish_generator(
        &mut self,
        checker: &Checker<'_, '_>,
        pending: PendingGeneratorRecord,
    ) {
        let Some(predicate_roles) =
            self.take_new_predicate_roles(checker, pending.before_roles_len)
        else {
            return;
        };
        if count_checked_generators(checker) != pending.before_checked_generators + 1 {
            return;
        }
        let Some(checked_operands) =
            generator_checked_operands(checker, pending.owner, pending.kind)
        else {
            return;
        };
        let after_state = checker_body_side_state(checker, pending.owner, pending.decl_id, 0);
        if after_state != pending.before_state {
            return;
        }
        let Some(temp_binding_delta) = checker
            .next_temporary_binding
            .checked_sub(pending.before_temp)
        else {
            return;
        };
        if checker.expansion_sources.len() < pending.before_expansion_len {
            return;
        }
        let Some(generated_next_delta) = checker
            .generated_functions
            .next_identity()
            .checked_sub(pending.before_gen_next)
        else {
            return;
        };
        let after_def_id = checker.definition_identities.next();
        let Some(def_identity_delta) = after_def_id.checked_sub(pending.before_def_id) else {
            return;
        };
        let Some(refinements_delta) = checker
            .refinements
            .len()
            .checked_sub(pending.before_refinements_len)
        else {
            return;
        };
        let added_expansion_sources =
            checker.expansion_sources[pending.before_expansion_len..].to_vec();
        let added_generated_functions = checker
            .generated_functions
            .bodies_since(pending.before_gen_bodies)
            .to_vec();
        let match_plans = collect_body_match_plans(checker, pending.decl_id);
        let def_identity_escapes = if def_identity_delta == 0 {
            false
        } else {
            let mut enc = nir::codec::Encoder::new();
            enc.set_refinements(Some(checker.refinements.clone()));
            enc.set_watched_declaration_local_range(pending.before_def_id, after_def_id);
            let res = (|| -> nir::codec::CodecResult {
                for (key, plan) in &match_plans {
                    enc.write_match_plan_key(*key);
                    enc.write_match_plan(plan)?;
                }
                for gen_fn in &added_generated_functions {
                    enc.write_function(gen_fn)?;
                }
                Ok(())
            })();
            res.is_err() || enc.watched_declaration_local_hit()
        };
        self.bodies.checked_generators.insert(
            (pending.decl_id, pending.kind as u8),
            CachedUpstreamGenerator {
                checked_operands,
                match_plans,
                predicate_roles,
                expansion_sources_base: pending.before_expansion_len,
                added_expansion_sources,
                temp_binding_base: pending.before_temp,
                temp_binding_delta,
                added_generated_functions,
                generated_next_base: pending.before_gen_next,
                generated_next_delta,
                def_identity_base: pending.before_def_id,
                def_identity_delta,
                def_identity_escapes,
                refinements_base: pending.before_refinements_len as u32,
                refinements_delta: refinements_delta as u32,
            },
        );
    }
}

pub(super) fn try_reuse_generator(
    checker: &mut Checker<'_, '_>,
    incremental: &IncrementalOptions,
    owner: OwnerId,
    decl_id: DeclarationId,
    kind: GeneratorKind,
) -> bool {
    if !incremental
        .verified_upstream_packages
        .contains(&decl_id.package)
        || checker.source_declarations.owner(decl_id) != Some(owner)
    {
        return false;
    }
    if generator_checked_operands(checker, owner, kind).is_some() {
        return true;
    }
    let Some(cache) = incremental.cached_upstream_bodies.as_ref() else {
        return false;
    };
    let Some(cached) = cache.checked_generators.get(&(decl_id, kind as u8)) else {
        return false;
    };
    if !cached.added_expansion_sources.is_empty()
        && checker.expansion_sources.len() != cached.expansion_sources_base
    {
        return false;
    }
    if cached.temp_binding_delta != 0 && checker.next_temporary_binding != cached.temp_binding_base
    {
        return false;
    }
    if !generated_and_def_id_compatible(
        checker,
        &cached.added_generated_functions,
        cached.generated_next_base,
        cached.generated_next_delta,
        cached.def_identity_base,
        cached.def_identity_delta,
        cached.def_identity_escapes,
    ) {
        return false;
    }
    if !predicate_roles_compatible(checker, &cached.predicate_roles) {
        return false;
    }
    if cached.refinements_delta != 0
        && !checker.refinements.can_extend_from_world(
            &cache.body_refinements,
            cached.refinements_base as usize,
            (cached.refinements_base + cached.refinements_delta) as usize,
        )
    {
        return false;
    }
    match kind {
        GeneratorKind::Pattern => {
            if let Some(g) = checker.pattern_generators.get_mut(&owner) {
                g.restore_checked_operand_ids(&cached.checked_operands);
            } else {
                return false;
            }
        }
        GeneratorKind::Code => {
            if let Some(g) = checker.code_generators.get_mut(&owner) {
                g.restore_checked_operand_ids(&cached.checked_operands);
            } else {
                return false;
            }
        }
        GeneratorKind::DataConsumer => {
            if let Some(g) = checker.data_consumers.get_mut(&owner) {
                g.restore_checked_operand_ids(&cached.checked_operands);
            } else {
                return false;
            }
        }
    }
    if cached.refinements_delta != 0 {
        let ok = checker.refinements.extend_from_world(
            &cache.body_refinements,
            cached.refinements_base as usize,
            (cached.refinements_base + cached.refinements_delta) as usize,
        );
        debug_assert!(ok);
    }
    replay_side_outputs(
        checker,
        decl_id,
        &cached.match_plans,
        None,
        None,
        &cached.predicate_roles,
        &cached.added_expansion_sources,
        cached.temp_binding_delta,
        &cached.added_generated_functions,
        cached.generated_next_delta,
        cached.def_identity_delta,
    );
    true
}

/// Deferred verified upstream function whose cursor deltas were already
/// applied in canonical order during the upstream body loop, awaiting on-demand
/// decoding only if transitively reachable from downstream declarations.
pub(super) struct DeferredUpstreamFunction {
    pub(super) owner: OwnerId,
    pub(super) decl_id: DeclarationId,
    pub(super) span: Span,
    pub(super) is_spec: bool,
    pub(super) is_plain_runtime: bool,
}

/// Attempt to defer decoding/cloning a verified upstream function in
/// reachable-only `check` mode while keeping all checker cursors bit-exact.
#[allow(clippy::too_many_arguments)]
pub(super) fn try_defer_upstream_function(
    checker: &mut Checker<'_, '_>,
    incremental: &IncrementalOptions,
    owner: OwnerId,
    decl_id: DeclarationId,
    span: Span,
    is_spec: bool,
    is_plain_runtime: bool,
    eligible_upstream_decl: bool,
    deferred: &mut BTreeMap<DeclarationId, DeferredUpstreamFunction>,
) -> bool {
    if !incremental.check_only_reachable_upstream
        || !eligible_upstream_decl
        || !incremental
            .verified_upstream_packages
            .contains(&decl_id.package)
    {
        return false;
    }
    let Some(cache) = incremental.cached_upstream_bodies.as_ref() else {
        return false;
    };
    let Some(entry) = cache.cold_entry(decl_id) else {
        return false;
    };
    // Functions that published generated helpers (such as shared
    // `<compiler-operation.*>` wrappers referenced by other upstream functions)
    // must be replayed eagerly so their generated declarations stay live even
    // when only a sibling caller is reachable.
    if entry.is_template_behavior || entry.is_spec != is_spec || entry.has_generated_functions {
        return false;
    }
    if entry.expansion_sources_len != 0
        && checker.expansion_sources.len() != entry.expansion_sources_base as usize
    {
        return false;
    }
    if entry.temp_binding_delta != 0 && checker.next_temporary_binding != entry.temp_binding_base {
        return false;
    }
    if entry.generated_next_delta != 0
        && checker.generated_functions.next_identity() != entry.generated_next_base
    {
        return false;
    }
    if entry.def_identity_delta != 0
        && entry.def_identity_escapes
        && checker.definition_identities.next() != entry.def_identity_base
    {
        return false;
    }
    if entry.refinements_delta != 0
        && !checker.refinements.can_extend_from_world(
            &cache.body_refinements,
            entry.refinements_base as usize,
            (entry.refinements_base + entry.refinements_delta) as usize,
        )
    {
        return false;
    }
    if entry.expansion_sources_len != 0 {
        let placeholder = n::ExpansionSource {
            original: n::SourceRange { start: 0, end: 0 },
            site: n::SourceRange { start: 0, end: 0 },
        };
        checker.expansion_sources.resize(
            checker.expansion_sources.len() + entry.expansion_sources_len as usize,
            placeholder,
        );
    }
    checker.next_temporary_binding += entry.temp_binding_delta;
    if entry.generated_next_delta != 0 {
        checker
            .generated_functions
            .advance_next(entry.generated_next_delta);
    }
    if entry.def_identity_delta != 0 {
        checker
            .definition_identities
            .advance(entry.def_identity_delta)
            .expect("definition identity cursor overflow");
    }
    if entry.refinements_delta != 0 {
        let ok = checker.refinements.extend_from_world(
            &cache.body_refinements,
            entry.refinements_base as usize,
            (entry.refinements_base + entry.refinements_delta) as usize,
        );
        debug_assert!(ok);
    }
    deferred.insert(
        decl_id,
        DeferredUpstreamFunction {
            owner,
            decl_id,
            span,
            is_spec,
            is_plain_runtime,
        },
    );
    true
}

/// Hydrate a previously deferred upstream function into `checker` and `output`,
/// verifying its cached interface/contract against the active checker world and
/// falling back to full source checking if anything diverged.
///
/// Returns `Ok((verified, extra_fn_indices))` where `verified` is `true` when
/// hydrated from verified upstream cache (safe to mark in
/// `verified_upstream.functions`) and `extra_fn_indices` lists indices of any
/// generated helper functions appended to `output.functions`.
pub(super) fn hydrate_deferred_function(
    checker: &mut Checker<'_, '_>,
    output: &mut n::Package,
    incremental: &IncrementalOptions,
    deferred: DeferredUpstreamFunction,
    sync_output_side_tables: bool,
) -> Result<(bool, Vec<usize>), Error> {
    if let Some(cache) = incremental.cached_upstream_bodies.as_ref()
        && let Some(cached_fn) = cache.get_cached_fn(deferred.decl_id)
        && function_contract_compatible(
            checker,
            deferred.owner,
            deferred.decl_id,
            &checker.signatures[&deferred.owner],
            false,
            deferred.is_spec,
            &cached_fn,
        )
        && predicate_roles_compatible(checker, &cached_fn.predicate_roles)
    {
        if deferred.is_spec {
            checker
                .spec_functions
                .entry(deferred.owner)
                .or_insert_with(|| (*cached_fn.function).clone());
        } else if deferred.is_plain_runtime {
            checker
                .checked_runtime_functions
                .entry(deferred.owner)
                .or_insert_with(|| std::sync::Arc::clone(&cached_fn.function));
        }
        output.functions.push((*cached_fn.function).clone());
        // Patch reserved expansion_sources slots in place without shifting indices.
        if !cached_fn.added_expansion_sources.is_empty() {
            let base = cached_fn.expansion_sources_base;
            let end = base + cached_fn.added_expansion_sources.len();
            if sync_output_side_tables {
                if end <= output.expansion_sources.len() {
                    output.expansion_sources[base..end]
                        .clone_from_slice(&cached_fn.added_expansion_sources);
                }
            } else if end <= checker.expansion_sources.len() {
                checker.expansion_sources[base..end]
                    .clone_from_slice(&cached_fn.added_expansion_sources);
            }
        }
        // Append any private generated helper functions owned by this function.
        let mut extra_indices = Vec::with_capacity(cached_fn.added_generated_functions.len());
        for gen_fn in &cached_fn.added_generated_functions {
            let idx = output.functions.len();
            output.functions.push(gen_fn.clone());
            extra_indices.push(idx);
        }
        // Cursors (`temp_binding`, `generated_next`, `def_identity`) and
        // `expansion_sources` slots were already reserved in canonical order.
        replay_side_outputs(
            checker,
            deferred.decl_id,
            &cached_fn.match_plans,
            cached_fn.safety_level,
            cached_fn.decreases.as_ref(),
            &cached_fn.predicate_roles,
            &[],
            0,
            &[],
            0,
            0,
        );
        if sync_output_side_tables {
            for (key, plan) in &cached_fn.match_plans {
                output.match_plans.insert(*key, plan.clone());
            }
            if let Some(level) = cached_fn.safety_level {
                output
                    .safety_contracts
                    .levels
                    .insert(deferred.decl_id, level);
            }
            if let Some(decreases) = &cached_fn.decreases {
                output
                    .safety_contracts
                    .decreases
                    .insert(deferred.decl_id, decreases.clone());
            }
            for (site, role) in &cached_fn.predicate_roles {
                output.safety_contracts.predicate_roles.insert(*site, *role);
            }
            if let Some(&boundary) = checker.contract_boundaries.get(&deferred.decl_id) {
                output
                    .contract_boundaries
                    .insert(deferred.decl_id, boundary);
            }
        }
        return Ok((true, extra_indices));
    }
    let before_gen = checker.generated_functions.bodies_len();
    let signature = checker.signatures[&deferred.owner].clone();
    let function = checker.check_source_function(
        deferred.owner,
        signature,
        function_bodies::SourceBody::Package,
        deferred.span,
    )?;
    if deferred.is_spec {
        checker
            .spec_functions
            .entry(deferred.owner)
            .or_insert_with(|| function.clone());
    } else if deferred.is_plain_runtime {
        let shared = std::sync::Arc::new(function.clone());
        checker
            .checked_runtime_functions
            .entry(deferred.owner)
            .or_insert(shared);
    }
    output.functions.push(function);
    let mut extra_indices = Vec::new();
    for gen_fn in checker.generated_functions.bodies_since(before_gen) {
        let idx = output.functions.len();
        output.functions.push(gen_fn.clone());
        extra_indices.push(idx);
    }
    if sync_output_side_tables {
        output.match_plans = checker.match_plans.clone_plans();
        output.safety_contracts = checker.safety_contracts.clone();
        output.contract_boundaries = checker.contract_boundaries.clone();
    }
    Ok((false, extra_indices))
}

/// On-demand hydration of a verified upstream runtime function when a comptime
/// invocation inside downstream body checking demands its callee closure.
pub(super) fn try_hydrate_cached_runtime_function_for_required(
    checker: &mut Checker<'_, '_>,
    owner: OwnerId,
    decl_id: DeclarationId,
) -> Option<std::sync::Arc<n::Function>> {
    if !checker
        .verified_upstream_packages
        .contains(&decl_id.package)
        || checker.source_declarations.owner(decl_id) != Some(owner)
    {
        return None;
    }
    let signature = checker.declared_signature(owner)?.into_owned();
    let cache = checker.cached_upstream_bodies.as_ref()?;
    let cached_fn = cache.get_cached_fn(decl_id)?;
    if !function_contract_compatible(
        checker, owner, decl_id, &signature, false, false, &cached_fn,
    ) || !cached_fn.added_expansion_sources.is_empty()
        || !cached_fn.added_generated_functions.is_empty()
        || cached_fn.refinements_delta != 0
    {
        return None;
    }
    let func = std::sync::Arc::clone(&cached_fn.function);
    checker
        .checked_runtime_functions
        .entry(owner)
        .or_insert_with(|| std::sync::Arc::clone(&func));
    Some(func)
}

pub(super) fn try_reuse_splice_runtime_function(
    checker: &mut Checker<'_, '_>,
    incremental: &IncrementalOptions,
    owner: OwnerId,
    decl_id: DeclarationId,
    signature: &Term,
    eligible_upstream_decl: bool,
) -> bool {
    let Some(cached_fn) = lookup_reusable_function(
        checker,
        incremental,
        owner,
        decl_id,
        signature,
        false,
        false,
        eligible_upstream_decl,
    ) else {
        return false;
    };
    checker
        .checked_runtime_functions
        .entry(owner)
        .or_insert_with(|| std::sync::Arc::clone(&cached_fn.function));
    if cached_fn.refinements_delta != 0
        && let Some(cache) = incremental.cached_upstream_bodies.as_ref()
    {
        let ok = checker.refinements.extend_from_world(
            &cache.body_refinements,
            cached_fn.refinements_base as usize,
            (cached_fn.refinements_base + cached_fn.refinements_delta) as usize,
        );
        debug_assert!(ok);
    }
    replay_side_outputs(
        checker,
        decl_id,
        &cached_fn.match_plans,
        cached_fn.safety_level,
        cached_fn.decreases.as_ref(),
        &cached_fn.predicate_roles,
        &cached_fn.added_expansion_sources,
        cached_fn.temp_binding_delta,
        &cached_fn.added_generated_functions,
        cached_fn.generated_next_delta,
        cached_fn.def_identity_delta,
    );
    true
}

#[allow(clippy::too_many_arguments)]
pub(super) fn try_reuse_function(
    checker: &mut Checker<'_, '_>,
    output: &mut n::Package,
    incremental: &IncrementalOptions,
    owner: OwnerId,
    decl_id: DeclarationId,
    template_behavior: bool,
    is_spec: bool,
    is_plain_runtime: bool,
    eligible_upstream_decl: bool,
) -> bool {
    let Some(cached_fn) = lookup_reusable_function(
        checker,
        incremental,
        owner,
        decl_id,
        &checker.signatures[&owner],
        template_behavior,
        is_spec,
        eligible_upstream_decl,
    ) else {
        return false;
    };
    if is_spec {
        checker
            .spec_functions
            .entry(owner)
            .or_insert_with(|| (*cached_fn.function).clone());
    } else if is_plain_runtime {
        checker
            .checked_runtime_functions
            .entry(owner)
            .or_insert_with(|| std::sync::Arc::clone(&cached_fn.function));
    }
    if template_behavior {
        checker
            .ordinary_behavior_functions
            .push((*cached_fn.function).clone());
    } else {
        output.functions.push((*cached_fn.function).clone());
    }
    if cached_fn.refinements_delta != 0
        && let Some(cache) = incremental.cached_upstream_bodies.as_ref()
    {
        let ok = checker.refinements.extend_from_world(
            &cache.body_refinements,
            cached_fn.refinements_base as usize,
            (cached_fn.refinements_base + cached_fn.refinements_delta) as usize,
        );
        debug_assert!(ok);
    }
    replay_side_outputs(
        checker,
        decl_id,
        &cached_fn.match_plans,
        cached_fn.safety_level,
        cached_fn.decreases.as_ref(),
        &cached_fn.predicate_roles,
        &cached_fn.added_expansion_sources,
        cached_fn.temp_binding_delta,
        &cached_fn.added_generated_functions,
        cached_fn.generated_next_delta,
        cached_fn.def_identity_delta,
    );
    true
}

const CACHED_UPSTREAM_BODIES_MAGIC: [u8; 4] = *b"FLUB";

const CACHED_UPSTREAM_BODIES_CODEC_VERSION: u32 = 12;

fn encode_cached_function_entry(
    enc: &mut nir::codec::Encoder,
    decl_id: DeclarationId,
    cached: &CachedUpstreamFunction,
) -> nir::codec::CodecResult {
    enc.write_declaration_id(decl_id);
    enc.write_function(&cached.function)?;
    let flags = u8::from(cached.is_template_behavior)
        | (u8::from(cached.is_spec) << 1)
        | (u8::from(cached.def_identity_escapes) << 2);
    enc.write_u8(flags);
    enc.write_slice(&cached.match_plans, |enc, (key, plan)| {
        enc.write_match_plan_key(*key);
        enc.write_match_plan(plan)
    })?;
    enc.write_option(cached.safety_level.as_ref(), |enc, level| {
        enc.write_safety_level(*level);
        Ok(())
    })?;
    enc.write_option(cached.decreases.as_ref(), |enc, exprs| {
        enc.write_slice(exprs, |enc, expr| enc.write_expr(expr))
    })?;
    enc.write_slice(&cached.predicate_roles, |enc, (range, role)| {
        enc.write_source_range(*range);
        enc.write_predicate_role(*role);
        Ok(())
    })?;
    enc.write_usize(cached.expansion_sources_base);
    enc.write_slice(&cached.added_expansion_sources, |enc, source| {
        enc.write_expansion_source(source);
        Ok(())
    })?;
    enc.write_var_u32(cached.temp_binding_base);
    enc.write_var_u32(cached.temp_binding_delta);
    enc.write_slice(&cached.added_generated_functions, |enc, func| {
        enc.write_function(func)
    })?;
    enc.write_var_u32(cached.generated_next_base);
    enc.write_var_u32(cached.generated_next_delta);
    enc.write_var_u32(cached.def_identity_base);
    enc.write_var_u32(cached.def_identity_delta);
    enc.write_var_u32(cached.refinements_base);
    enc.write_var_u32(cached.refinements_delta);
    Ok(())
}

fn decode_cached_function_entry(
    dec: &mut nir::codec::Decoder<'_>,
) -> nir::codec::CodecResult<(DeclarationId, CachedUpstreamFunction)> {
    let decl_id = dec.read_declaration_id()?;
    let function = std::sync::Arc::new(dec.read_function()?);
    let flags = dec.read_u8()?;
    if (flags & !0x07) != 0 {
        return Err(nir::codec::CodecError::InvalidValue(
            "CachedUpstreamFunction flags",
        ));
    }
    let is_template_behavior = (flags & 0x01) != 0;
    let is_spec = (flags & 0x02) != 0;
    let def_identity_escapes = (flags & 0x04) != 0;
    let match_plans = dec.read_vec(2, |dec| {
        let key = dec.read_match_plan_key()?;
        let plan = dec.read_match_plan()?;
        Ok((key, plan))
    })?;
    let safety_level = dec.read_option(|dec| dec.read_safety_level())?;
    let decreases = dec.read_option(|dec| dec.read_vec(1, |dec| dec.read_expr()))?;
    let predicate_roles = dec.read_vec(3, |dec| {
        let range = dec.read_source_range()?;
        let role = dec.read_predicate_role()?;
        Ok((range, role))
    })?;
    let expansion_sources_base = dec.read_usize()?;
    let added_expansion_sources = dec.read_vec(4, |dec| dec.read_expansion_source())?;
    let temp_binding_base = dec.read_var_u32()?;
    let temp_binding_delta = dec.read_var_u32()?;
    let added_generated_functions = dec.read_vec(8, |dec| dec.read_function())?;
    let generated_next_base = dec.read_var_u32()?;
    let generated_next_delta = dec.read_var_u32()?;
    let def_identity_base = dec.read_var_u32()?;
    let def_identity_delta = dec.read_var_u32()?;
    let refinements_base = dec.read_var_u32()?;
    let refinements_delta = dec.read_var_u32()?;
    Ok((
        decl_id,
        CachedUpstreamFunction {
            function,
            is_template_behavior,
            is_spec,
            match_plans,
            safety_level,
            decreases,
            predicate_roles,
            expansion_sources_base,
            added_expansion_sources,
            temp_binding_base,
            temp_binding_delta,
            added_generated_functions,
            generated_next_base,
            generated_next_delta,
            def_identity_base,
            def_identity_delta,
            def_identity_escapes,
            refinements_base,
            refinements_delta,
        },
    ))
}

fn encode_cached_open_definition_entry(
    enc: &mut nir::codec::Encoder,
    decl_id: DeclarationId,
    cached: &CachedOpenDefinition,
) -> nir::codec::CodecResult {
    enc.write_declaration_id(decl_id);
    enc.write_var_u32(cached.initial_owner.def_id.raw());
    let flags = u8::from(cached.initial_requires_open)
        | (u8::from(cached.checked_outcome.requires_open_instance) << 1)
        | (u8::from(cached.def_identity_escapes) << 2);
    enc.write_u8(flags);
    enc.write_slice(&cached.initial_input_domains, |enc, (sort, domain)| {
        enc.write_sort(*sort);
        enc.write_option(domain.as_ref(), |enc, term| enc.write_term(term))
    })?;
    enc.write_option(cached.initial_declared_signature.as_ref(), |enc, term| {
        enc.write_term(term)
    })?;
    enc.write_slice(&cached.initial_type_parameters, |enc, id| {
        enc.write_declaration_id(*id);
        Ok(())
    })?;
    enc.write_slice(&cached.initial_requirements, |enc, pred| {
        enc.write_type_predicate(pred)
    })?;
    enc.write_slice(&cached.initial_capabilities, |enc, cap| {
        enc.write_trait_requirement(cap)
    })?;
    enc.write_option(
        cached.initial_result_guarantees.as_ref(),
        |enc, (binder, guarantees)| {
            enc.write_declaration_id(*binder);
            enc.write_slice(guarantees, |enc, pred| enc.write_type_predicate(pred))
        },
    )?;
    enc.write_slice(&cached.initial_defaults, |enc, (slot, expr)| {
        enc.write_usize(*slot);
        enc.write_expr(expr)
    })?;
    enc.write_usize(cached.checked_outcome.default_types.len());
    for (&slot, ty) in &cached.checked_outcome.default_types {
        enc.write_usize(slot);
        enc.write_term(ty)?;
    }
    enc.write_usize(cached.checked_outcome.default_dependencies.len());
    for (&slot, deps) in &cached.checked_outcome.default_dependencies {
        enc.write_usize(slot);
        enc.write_usize(deps.len());
        for &dep in deps {
            enc.write_usize(dep);
        }
    }
    enc.write_usize(cached.checked_outcome.regions.tuple_loops.len());
    for &id in &cached.checked_outcome.regions.tuple_loops {
        enc.write_local_id(id);
    }
    enc.write_usize(
        cached
            .checked_outcome
            .regions
            .const_continuation_blocks
            .len(),
    );
    for &id in &cached.checked_outcome.regions.const_continuation_blocks {
        enc.write_local_id(id);
    }
    enc.write_option(cached.ordinary_behavior_function.as_ref(), |enc, func| {
        enc.write_function(func)
    })?;
    enc.write_slice(&cached.match_plans, |enc, (key, plan)| {
        enc.write_match_plan_key(*key);
        enc.write_match_plan(plan)
    })?;
    enc.write_option(cached.safety_level.as_ref(), |enc, level| {
        enc.write_safety_level(*level);
        Ok(())
    })?;
    enc.write_option(cached.decreases.as_ref(), |enc, exprs| {
        enc.write_slice(exprs, |enc, expr| enc.write_expr(expr))
    })?;
    enc.write_slice(&cached.predicate_roles, |enc, (range, role)| {
        enc.write_source_range(*range);
        enc.write_predicate_role(*role);
        Ok(())
    })?;
    enc.write_usize(cached.expansion_sources_base);
    enc.write_slice(&cached.added_expansion_sources, |enc, source| {
        enc.write_expansion_source(source);
        Ok(())
    })?;
    enc.write_var_u32(cached.temp_binding_base);
    enc.write_var_u32(cached.temp_binding_delta);
    enc.write_slice(&cached.added_generated_functions, |enc, func| {
        enc.write_function(func)
    })?;
    enc.write_var_u32(cached.generated_next_base);
    enc.write_var_u32(cached.generated_next_delta);
    enc.write_var_u32(cached.def_identity_base);
    enc.write_var_u32(cached.def_identity_delta);
    Ok(())
}

fn decode_cached_open_definition_entry(
    dec: &mut nir::codec::Decoder<'_>,
) -> nir::codec::CodecResult<(DeclarationId, CachedOpenDefinition)> {
    let decl_id = dec.read_declaration_id()?;
    let initial_owner = OwnerId::new(hir::LocalDefId::new(dec.read_var_u32()?));
    let flags = dec.read_u8()?;
    if (flags & !0x07) != 0 {
        return Err(nir::codec::CodecError::InvalidValue(
            "CachedOpenDefinition flags",
        ));
    }
    let initial_requires_open = (flags & 0x01) != 0;
    let requires_open_instance = (flags & 0x02) != 0;
    let def_identity_escapes = (flags & 0x04) != 0;
    let initial_input_domains = dec.read_vec(2, |dec| {
        let sort = dec.read_sort()?;
        let domain = dec.read_option(|dec| dec.read_term())?;
        Ok((sort, domain))
    })?;
    let initial_declared_signature = dec.read_option(|dec| dec.read_term())?;
    let initial_type_parameters = dec.read_vec(2, |dec| dec.read_declaration_id())?;
    let initial_requirements = dec.read_vec(1, |dec| dec.read_type_predicate())?;
    let initial_capabilities = dec.read_vec(2, |dec| dec.read_trait_requirement())?;
    let initial_result_guarantees = dec.read_option(|dec| {
        let binder = dec.read_declaration_id()?;
        let guarantees = dec.read_vec(1, |dec| dec.read_type_predicate())?;
        Ok((binder, guarantees))
    })?;
    let initial_defaults = dec.read_vec(2, |dec| {
        let slot = dec.read_usize()?;
        let expr = dec.read_expr()?;
        Ok((slot, expr))
    })?;
    let default_types_len = dec.read_bounded_len(2)?;
    let mut default_types = BTreeMap::new();
    for _ in 0..default_types_len {
        let slot = dec.read_usize()?;
        let ty = dec.read_term()?;
        default_types.insert(slot, ty);
    }
    let default_deps_len = dec.read_bounded_len(2)?;
    let mut default_dependencies = BTreeMap::new();
    for _ in 0..default_deps_len {
        let slot = dec.read_usize()?;
        let deps_len = dec.read_bounded_len(1)?;
        let mut deps = BTreeSet::new();
        for _ in 0..deps_len {
            deps.insert(dec.read_usize()?);
        }
        default_dependencies.insert(slot, deps);
    }
    let tuple_loops_len = dec.read_bounded_len(2)?;
    let mut tuple_loops = BTreeSet::new();
    for _ in 0..tuple_loops_len {
        tuple_loops.insert(dec.read_local_id()?);
    }
    let const_blocks_len = dec.read_bounded_len(2)?;
    let mut const_continuation_blocks = BTreeSet::new();
    for _ in 0..const_blocks_len {
        const_continuation_blocks.insert(dec.read_local_id()?);
    }
    let ordinary_behavior_function = dec.read_option(|dec| dec.read_function())?;
    let match_plans = dec.read_vec(2, |dec| {
        let key = dec.read_match_plan_key()?;
        let plan = dec.read_match_plan()?;
        Ok((key, plan))
    })?;
    let safety_level = dec.read_option(|dec| dec.read_safety_level())?;
    let decreases = dec.read_option(|dec| dec.read_vec(1, |dec| dec.read_expr()))?;
    let predicate_roles = dec.read_vec(3, |dec| {
        let range = dec.read_source_range()?;
        let role = dec.read_predicate_role()?;
        Ok((range, role))
    })?;
    let expansion_sources_base = dec.read_usize()?;
    let added_expansion_sources = dec.read_vec(4, |dec| dec.read_expansion_source())?;
    let temp_binding_base = dec.read_var_u32()?;
    let temp_binding_delta = dec.read_var_u32()?;
    let added_generated_functions = dec.read_vec(8, |dec| dec.read_function())?;
    let generated_next_base = dec.read_var_u32()?;
    let generated_next_delta = dec.read_var_u32()?;
    let def_identity_base = dec.read_var_u32()?;
    let def_identity_delta = dec.read_var_u32()?;
    Ok((
        decl_id,
        CachedOpenDefinition {
            initial_owner,
            initial_requires_open,
            initial_input_domains,
            initial_declared_signature,
            initial_type_parameters,
            initial_requirements,
            initial_capabilities,
            initial_result_guarantees,
            initial_defaults,
            checked_outcome: open_functions::CheckedOpenOutcome {
                default_types,
                default_dependencies,
                regions: open_functions::CheckedRegions {
                    tuple_loops,
                    const_continuation_blocks,
                },
                requires_open_instance,
            },
            ordinary_behavior_function,
            match_plans,
            safety_level,
            decreases,
            predicate_roles,
            expansion_sources_base,
            added_expansion_sources,
            temp_binding_base,
            temp_binding_delta,
            added_generated_functions,
            generated_next_base,
            generated_next_delta,
            def_identity_base,
            def_identity_delta,
            def_identity_escapes,
        },
    ))
}

/// Serialize [`CachedUpstreamBodies`] into a deterministic `FLUB` v5 binary
/// payload for cross-process `.flpkg` persistence (`ArtifactKind::ElaboratedBase`).
///
/// Layout:
/// 1. Header (`FLUB`, codec version 5, `NIR_CODEC_VERSION`)
/// 2. Hot metadata (`open_definitions`, `item_hashes`, `tracked_build_keys`,
///    `upstream_dispatch`, and optional declaration-world tag)
/// 3. Cold function index (`ColdFnEntry` per function with relative offset,
///    byte length, flags, and cursor deltas)
/// 4. Cold function payload blob (random-access decodable per function or in
///    parallel across threads)
///
/// Individual functions or open definitions containing session-local handles
/// (`Term::Value`, `DescriptionLiteral::Refined` / `Application`) are skipped
/// cleanly so the remaining upstream items can still be persisted and reused on
/// disk.
pub fn encode_cached_upstream_bodies(
    bodies: &CachedUpstreamBodies,
) -> nir::codec::CodecResult<Vec<u8>> {
    let mut entry_enc = nir::codec::Encoder::new();

    let mut open_buf = Vec::new();
    let mut encoded_open = 0usize;
    for (&decl_id, cached) in &bodies.open_definitions {
        entry_enc.clear();
        match encode_cached_open_definition_entry(&mut entry_enc, decl_id, cached) {
            Ok(()) => {
                open_buf.extend_from_slice(entry_enc.as_slice());
                encoded_open += 1;
            }
            Err(nir::codec::CodecError::Unserializable(_)) => continue,
            Err(err) => return Err(err),
        }
    }

    let mut cold_payload = Vec::new();
    let mut cold_index: Vec<(DeclarationId, ColdFnEntry)> = Vec::new();
    let shared_refinements = if !bodies.body_refinements.is_empty() {
        bodies.body_refinements.clone()
    } else if let Some(world) = bodies.declaration_world.as_ref() {
        world.refinements.clone()
    } else {
        nir::refinements::Refinements::default()
    };
    if !bodies.functions.is_empty() {
        cold_index.reserve(bodies.functions.len());
        for (&decl_id, cached) in &bodies.functions {
            entry_enc.clear();
            entry_enc.set_refinements(Some(shared_refinements.clone()));
            match encode_cached_function_entry(&mut entry_enc, decl_id, cached) {
                Ok(()) => {
                    let slice = entry_enc.as_slice();
                    let rel_offset = u32::try_from(cold_payload.len()).map_err(|_| {
                        nir::codec::CodecError::LimitExceeded("cold function payload offset")
                    })?;
                    let byte_len = u32::try_from(slice.len()).map_err(|_| {
                        nir::codec::CodecError::LimitExceeded("cold function entry length")
                    })?;
                    cold_payload.extend_from_slice(slice);
                    cold_index.push((
                        decl_id,
                        ColdFnEntry::from_cached(cached, rel_offset, byte_len),
                    ));
                }
                Err(nir::codec::CodecError::Unserializable(_)) => continue,
                Err(err) => return Err(err),
            }
        }
    } else if let Some(lazy) = &bodies.lazy_functions {
        cold_index.reserve(lazy.len());
        for (&decl_id, &entry) in lazy.index.iter() {
            let Some(slice) = lazy.raw_slice(entry) else {
                continue;
            };
            let rel_offset = u32::try_from(cold_payload.len()).map_err(|_| {
                nir::codec::CodecError::LimitExceeded("cold function payload offset")
            })?;
            let byte_len = u32::try_from(slice.len())
                .map_err(|_| nir::codec::CodecError::LimitExceeded("cold function entry length"))?;
            cold_payload.extend_from_slice(slice);
            let mut copied = entry;
            copied.rel_offset = rel_offset;
            copied.byte_len = byte_len;
            cold_index.push((decl_id, copied));
        }
    }

    let mut enc = nir::codec::Encoder::with_capacity(
        open_buf.len() + cold_payload.len() + cold_index.len() * 32 + 128,
    );
    enc.write_raw_bytes(&CACHED_UPSTREAM_BODIES_MAGIC);
    enc.write_u32(CACHED_UPSTREAM_BODIES_CODEC_VERSION);
    enc.write_u32(nir::codec::NIR_CODEC_VERSION);

    // Section 1: Hot metadata.
    enc.write_usize(encoded_open);
    enc.write_raw_bytes(&open_buf);

    enc.write_usize(bodies.item_hashes.len());
    for (&decl_id, hash) in &bodies.item_hashes {
        enc.write_declaration_id(decl_id);
        enc.write_raw_bytes(&hash.header_hash);
        enc.write_raw_bytes(&hash.body_hash);
        enc.write_u8(match hash.transparency {
            hir::BodyTransparency::Opaque => 0,
            hir::BodyTransparency::Transparent => 1,
        });
    }

    enc.write_usize(bodies.tracked_build_keys.len());
    for key in &bodies.tracked_build_keys {
        enc.write_str(key);
    }

    let mut dispatch_buf = None;
    if let Some(dispatch) = &bodies.upstream_dispatch {
        entry_enc.clear();
        let encoded = (|| -> nir::codec::CodecResult {
            entry_enc.write_usize(dispatch.packages.len());
            for &pkg in &dispatch.packages {
                entry_enc.write_u64(pkg);
            }
            entry_enc.write_slice(&dispatch.instances, |enc, instance| {
                enc.write_dispatch_instance(instance)
            })
        })();
        match encoded {
            Ok(()) => dispatch_buf = Some(entry_enc.as_slice().to_vec()),
            Err(nir::codec::CodecError::Unserializable(_)) => {}
            Err(err) => return Err(err),
        }
    }
    match dispatch_buf {
        Some(bytes) => {
            enc.write_u8(1);
            enc.write_raw_bytes(&bytes);
        }
        None => enc.write_u8(0),
    }

    enc.write_refinements(&shared_refinements)?;

    let mut world_buf = None;
    if let Some(world) = &bodies.declaration_world {
        entry_enc.clear();
        match world.encode_with_shared_refinements(&mut entry_enc, &shared_refinements) {
            Ok(()) => world_buf = Some(entry_enc.as_slice().to_vec()),
            Err(nir::codec::CodecError::Unserializable(_)) => {}
            Err(err) => return Err(err),
        }
    }
    match world_buf {
        Some(bytes) => {
            enc.write_u8(1);
            enc.write_usize(bytes.len());
            enc.write_raw_bytes(&bytes);
        }
        None => enc.write_u8(0),
    }

    let mut gen_buf = Vec::new();
    let mut encoded_gens = 0usize;
    for (&(decl_id, kind), cached) in &bodies.checked_generators {
        entry_enc.clear();
        entry_enc.set_refinements(Some(shared_refinements.clone()));
        let res = (|| -> nir::codec::CodecResult {
            entry_enc.write_declaration_id(decl_id);
            entry_enc.write_u8(kind);
            entry_enc.write_slice(&cached.checked_operands, |enc, hid| {
                enc.write_var_u32(hid.owner.def_id.raw());
                enc.write_var_u32(hid.local_id.raw());
                Ok(())
            })?;
            entry_enc.write_slice(&cached.match_plans, |enc, (key, plan)| {
                enc.write_match_plan_key(*key);
                enc.write_match_plan(plan)
            })?;
            entry_enc.write_slice(&cached.predicate_roles, |enc, (site, role)| {
                enc.write_source_range(*site);
                enc.write_predicate_role(*role);
                Ok(())
            })?;
            entry_enc.write_usize(cached.expansion_sources_base);
            entry_enc.write_slice(&cached.added_expansion_sources, |enc, src| {
                enc.write_expansion_source(src);
                Ok(())
            })?;
            entry_enc.write_var_u32(cached.temp_binding_base);
            entry_enc.write_var_u32(cached.temp_binding_delta);
            entry_enc.write_slice(&cached.added_generated_functions, |enc, f| {
                enc.write_function(f)
            })?;
            entry_enc.write_var_u32(cached.generated_next_base);
            entry_enc.write_var_u32(cached.generated_next_delta);
            entry_enc.write_var_u32(cached.def_identity_base);
            entry_enc.write_var_u32(cached.def_identity_delta);
            entry_enc.write_bool(cached.def_identity_escapes);
            entry_enc.write_var_u32(cached.refinements_base);
            entry_enc.write_var_u32(cached.refinements_delta);
            Ok(())
        })();
        match res {
            Ok(()) => {
                gen_buf.extend_from_slice(entry_enc.as_slice());
                encoded_gens += 1;
            }
            Err(nir::codec::CodecError::Unserializable(_)) => continue,
            Err(err) => return Err(err),
        }
    }
    enc.write_usize(encoded_gens);
    enc.write_raw_bytes(&gen_buf);

    // Section 2: Cold function index.
    enc.write_usize(cold_index.len());
    for (decl_id, entry) in cold_index {
        enc.write_declaration_id(decl_id);
        enc.write_var_u32(entry.rel_offset);
        enc.write_var_u32(entry.byte_len);
        let flags = u8::from(entry.is_template_behavior)
            | (u8::from(entry.is_spec) << 1)
            | (u8::from(entry.def_identity_escapes) << 2)
            | (u8::from(entry.has_generated_functions) << 3);
        enc.write_u8(flags);
        enc.write_var_u32(entry.expansion_sources_base);
        enc.write_var_u32(entry.expansion_sources_len);
        enc.write_var_u32(entry.temp_binding_base);
        enc.write_var_u32(entry.temp_binding_delta);
        enc.write_var_u32(entry.generated_next_base);
        enc.write_var_u32(entry.generated_next_delta);
        enc.write_var_u32(entry.def_identity_base);
        enc.write_var_u32(entry.def_identity_delta);
        enc.write_var_u32(entry.refinements_base);
        enc.write_var_u32(entry.refinements_delta);
    }

    // Section 3: Cold function payload blob.
    enc.write_usize(cold_payload.len());
    enc.write_raw_bytes(&cold_payload);
    Ok(enc.into_bytes())
}

/// Deserialize a `FLUB` v5 [`CachedUpstreamBodies`] payload.
///
/// When `eager_all` is `false`, only hot metadata and the cold function index
/// are parsed immediately, leaving NIR function bodies indexed in
/// [`CachedUpstreamBodies::lazy_functions`] for O(1) on-demand decoding.
/// When `eager_all` is `true`, all cold function bodies are decoded in parallel
/// across up to `jobs` threads into [`CachedUpstreamBodies::functions`].
pub fn decode_cached_upstream_bodies_lazy(
    bytes: std::sync::Arc<[u8]>,
    eager_all: bool,
    jobs: usize,
) -> nir::codec::CodecResult<CachedUpstreamBodies> {
    decode_cached_upstream_bodies_lazy_with_options(bytes, eager_all, jobs, false, false)
}

/// Deserialize a `FLUB` v7 [`CachedUpstreamBodies`] payload with optional
/// background index pre-baking (`prebake_world`) and single-shot owned
/// hydration (`takeable_world`).
pub fn decode_cached_upstream_bodies_lazy_with_options(
    bytes: std::sync::Arc<[u8]>,
    eager_all: bool,
    jobs: usize,
    prebake_world: bool,
    takeable_world: bool,
) -> nir::codec::CodecResult<CachedUpstreamBodies> {
    let mut dec = nir::codec::Decoder::new(&bytes);
    let magic = dec.read_raw_bytes(4)?;
    if magic != CACHED_UPSTREAM_BODIES_MAGIC {
        return Err(nir::codec::CodecError::InvalidValue(
            "CachedUpstreamBodies magic",
        ));
    }
    let version = dec.read_u32()?;
    if version != CACHED_UPSTREAM_BODIES_CODEC_VERSION {
        return Err(nir::codec::CodecError::InvalidValue(
            "CachedUpstreamBodies version",
        ));
    }
    let nir_version = dec.read_u32()?;
    if nir_version != nir::codec::NIR_CODEC_VERSION {
        return Err(nir::codec::CodecError::InvalidValue(
            "NIR codec version mismatch",
        ));
    }

    // Section 1: Hot metadata.
    let open_count = dec.read_bounded_len(16)?;
    let mut open_definitions = BTreeMap::new();
    for _ in 0..open_count {
        let (decl_id, cached) = decode_cached_open_definition_entry(&mut dec)?;
        open_definitions.insert(decl_id, cached);
    }

    let hash_count = dec.read_bounded_len(74)?;
    let mut item_hashes = BTreeMap::new();
    for _ in 0..hash_count {
        let decl_id = dec.read_declaration_id()?;
        let mut header_hash = [0u8; 32];
        header_hash.copy_from_slice(dec.read_raw_bytes(32)?);
        let mut body_hash = [0u8; 32];
        body_hash.copy_from_slice(dec.read_raw_bytes(32)?);
        let transparency = match dec.read_u8()? {
            0 => hir::BodyTransparency::Opaque,
            1 => hir::BodyTransparency::Transparent,
            tag => {
                return Err(nir::codec::CodecError::InvalidTag(
                    "BodyTransparency",
                    u32::from(tag),
                ));
            }
        };
        item_hashes.insert(
            decl_id,
            hir::HirItemHash {
                header_hash,
                body_hash,
                transparency,
            },
        );
    }

    let key_count = dec.read_bounded_len(1)?;
    let mut tracked_build_keys = BTreeSet::new();
    for _ in 0..key_count {
        tracked_build_keys.insert(dec.read_string()?);
    }

    let upstream_dispatch = match dec.read_u8()? {
        0 => None,
        1 => {
            let pkg_count = dec.read_bounded_len(8)?;
            let mut packages = Vec::with_capacity(pkg_count);
            for _ in 0..pkg_count {
                packages.push(dec.read_u64()?);
            }
            let instances = dec.read_vec(8, |dec| dec.read_dispatch_instance())?;
            Some(crate::materialization::CachedUpstreamDispatch {
                packages,
                instances,
            })
        }
        tag => {
            return Err(nir::codec::CodecError::InvalidTag(
                "CachedUpstreamDispatch tag",
                u32::from(tag),
            ));
        }
    };

    let body_refinements = dec.read_refinements()?;

    let world_bytes = match dec.read_u8()? {
        0 => None,
        1 => {
            let world_len = dec.read_usize()?;
            Some(dec.read_raw_bytes(world_len)?)
        }
        tag => {
            return Err(nir::codec::CodecError::InvalidTag(
                "DeclarationWorld tag",
                u32::from(tag),
            ));
        }
    };

    let decode_world = |wbytes: &[u8]| -> nir::codec::CodecResult<(
        Option<std::sync::Arc<world_cache::UpstreamDeclarationWorld>>,
        Option<world_cache::WorldMatchMeta>,
        Option<
            std::sync::Arc<std::sync::Mutex<Option<Box<world_cache::UpstreamDeclarationWorld>>>>,
        >,
    )> {
        let mut world_dec = nir::codec::Decoder::new(wbytes);
        let world = world_cache::UpstreamDeclarationWorld::decode_with_shared_refinements(
            &mut world_dec,
            &body_refinements,
        )?;
        world_dec.finish()?;
        if prebake_world {
            world.prebake_indices();
        }
        let meta = Some(world.match_meta());
        if takeable_world {
            Ok((
                None,
                meta,
                Some(std::sync::Arc::new(std::sync::Mutex::new(Some(Box::new(
                    world,
                ))))),
            ))
        } else {
            Ok((Some(std::sync::Arc::new(world)), meta, None))
        }
    };

    let decode_tail = |mut dec: nir::codec::Decoder<'_>,
                       refinements: &nir::refinements::Refinements|
     -> nir::codec::CodecResult<(
        BTreeMap<(DeclarationId, u8), CachedUpstreamGenerator>,
        BTreeMap<DeclarationId, ColdFnEntry>,
        usize,
    )> {
        dec.set_refinements(Some(refinements.clone()));
        let gen_count = dec.read_bounded_len(12)?;
        let mut checked_generators = BTreeMap::new();
        for _ in 0..gen_count {
            let decl_id = dec.read_declaration_id()?;
            let kind = dec.read_u8()?;
            let checked_operands = dec.read_vec(2, |dec| {
                let owner = OwnerId::new(hir::LocalDefId::new(dec.read_var_u32()?));
                let local_id = hir::ItemLocalId::new(dec.read_var_u32()?);
                Ok(hir::HirId::new(owner, local_id))
            })?;
            let match_plans = dec.read_vec(8, |dec| {
                let key = dec.read_match_plan_key()?;
                let plan = dec.read_match_plan()?;
                Ok((key, plan))
            })?;
            let predicate_roles = dec.read_vec(3, |dec| {
                let site = dec.read_source_range()?;
                let role = dec.read_predicate_role()?;
                Ok((site, role))
            })?;
            let expansion_sources_base = dec.read_usize()?;
            let added_expansion_sources = dec.read_vec(4, |dec| dec.read_expansion_source())?;
            let temp_binding_base = dec.read_var_u32()?;
            let temp_binding_delta = dec.read_var_u32()?;
            let added_generated_functions = dec.read_vec(8, |dec| dec.read_function())?;
            let generated_next_base = dec.read_var_u32()?;
            let generated_next_delta = dec.read_var_u32()?;
            let def_identity_base = dec.read_var_u32()?;
            let def_identity_delta = dec.read_var_u32()?;
            let def_identity_escapes = dec.read_bool()?;
            let refinements_base = dec.read_var_u32()?;
            let refinements_delta = dec.read_var_u32()?;
            checked_generators.insert(
                (decl_id, kind),
                CachedUpstreamGenerator {
                    checked_operands,
                    match_plans,
                    predicate_roles,
                    expansion_sources_base,
                    added_expansion_sources,
                    temp_binding_base,
                    temp_binding_delta,
                    added_generated_functions,
                    generated_next_base,
                    generated_next_delta,
                    def_identity_base,
                    def_identity_delta,
                    def_identity_escapes,
                    refinements_base,
                    refinements_delta,
                },
            );
        }

        // Section 2: Cold function index.
        let fn_count = dec.read_bounded_len(16)?;
        let mut index = BTreeMap::new();
        for _ in 0..fn_count {
            let decl_id = dec.read_declaration_id()?;
            let rel_offset = dec.read_var_u32()?;
            let byte_len = dec.read_var_u32()?;
            let flags = dec.read_u8()?;
            if (flags & !0x0f) != 0 {
                return Err(nir::codec::CodecError::InvalidValue("ColdFnEntry flags"));
            }
            let expansion_sources_base = dec.read_var_u32()?;
            let expansion_sources_len = dec.read_var_u32()?;
            let temp_binding_base = dec.read_var_u32()?;
            let temp_binding_delta = dec.read_var_u32()?;
            let generated_next_base = dec.read_var_u32()?;
            let generated_next_delta = dec.read_var_u32()?;
            let def_identity_base = dec.read_var_u32()?;
            let def_identity_delta = dec.read_var_u32()?;
            let refinements_base = dec.read_var_u32()?;
            let refinements_delta = dec.read_var_u32()?;
            index.insert(
                decl_id,
                ColdFnEntry {
                    rel_offset,
                    byte_len,
                    is_template_behavior: (flags & 0x01) != 0,
                    is_spec: (flags & 0x02) != 0,
                    def_identity_escapes: (flags & 0x04) != 0,
                    has_generated_functions: (flags & 0x08) != 0,
                    expansion_sources_base,
                    expansion_sources_len,
                    temp_binding_base,
                    temp_binding_delta,
                    generated_next_base,
                    generated_next_delta,
                    def_identity_base,
                    def_identity_delta,
                    refinements_base,
                    refinements_delta,
                },
            );
        }

        // Section 3: Cold function payload blob.
        let payload_len = dec.read_usize()?;
        let payload_offset = dec.position();
        let _ = dec.read_raw_bytes(payload_len)?;
        dec.finish()?;

        for entry in index.values() {
            let end = (entry.rel_offset as usize)
                .checked_add(entry.byte_len as usize)
                .ok_or(nir::codec::CodecError::InvalidValue(
                    "cold function range overflow",
                ))?;
            if end > payload_len {
                return Err(nir::codec::CodecError::UnexpectedEof);
            }
        }
        Ok((checked_generators, index, payload_offset))
    };

    let (
        (declaration_world, world_meta, takeable_world_slot),
        (checked_generators, index, payload_offset),
    ) = if let Some(wbytes) = world_bytes {
        if jobs > 1 && wbytes.len() >= 32 * 1024 {
            let refinements_ref = &body_refinements;
            std::thread::scope(|scope| {
                let tail_handle = scope.spawn(move || decode_tail(dec, refinements_ref));
                let world_res = decode_world(wbytes);
                let tail_res = tail_handle.join().map_err(|_| {
                    nir::codec::CodecError::InvalidValue("FLUB parallel decode thread panicked")
                })?;
                Ok::<_, nir::codec::CodecError>((world_res?, tail_res?))
            })?
        } else {
            (decode_world(wbytes)?, decode_tail(dec, &body_refinements)?)
        }
    } else {
        ((None, None, None), decode_tail(dec, &body_refinements)?)
    };

    let lazy = LazyUpstreamFunctions {
        bytes,
        payload_offset,
        index: std::sync::Arc::new(index),
        refinements: Some(body_refinements.clone()),
        decoded: std::sync::Arc::new(std::sync::RwLock::new(std::collections::HashMap::new())),
    };
    let (functions, lazy_functions) = if eager_all {
        (lazy.decode_all_parallel(jobs)?, None)
    } else {
        (BTreeMap::new(), Some(lazy))
    };

    Ok(CachedUpstreamBodies {
        functions,
        lazy_functions,
        open_definitions,
        checked_generators,
        item_hashes,
        tracked_build_keys,
        upstream_dispatch,
        declaration_world,
        world_meta,
        takeable_world: takeable_world_slot,
        body_refinements,
    })
}

/// Deserialize a [`CachedUpstreamBodies`] payload previously encoded by
/// [`encode_cached_upstream_bodies`], eagerly decoding all function bodies in
/// parallel.
pub fn decode_cached_upstream_bodies(
    bytes: &[u8],
) -> nir::codec::CodecResult<CachedUpstreamBodies> {
    let jobs = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1);
    decode_cached_upstream_bodies_lazy(std::sync::Arc::from(bytes), true, jobs)
}

#[cfg(test)]
mod codec_tests {
    use super::*;

    #[test]
    fn cached_upstream_bodies_round_trip_and_skip_unserializable() {
        let good_id = DeclarationId {
            package: 100,
            local: 1,
        };
        let bad_id = DeclarationId {
            package: 100,
            local: 2,
        };
        let range = n::SourceRange { start: 0, end: 12 };
        let good_fn = n::Function {
            interface: n::FunctionDeclaration {
                source: range,
                phase: n::FunctionPhase::Runtime,
                inline: false,
                pure: true,
                is_unsafe: false,
                preconditions: vec![],
                postconditions: vec![],
                outcomes: None,
                result_reachability: vec![],
                result_binding: None,
                result_type_binder: None,
                result_guarantees: vec![],
                entry_snapshots: vec![],
                capabilities: vec![],
                requirements: vec![],
                type_parameters: vec![],
                declaration: good_id,
                name: "good".to_owned(),
                signature: Term::Function {
                    parameters: vec![],
                    result: Box::new(Term::Primitive(P::U32)),
                },
                parameters: vec![],
                env_parameters: vec![],
                defaults: vec![],
            },
            body: n::Expr {
                ty: Term::Primitive(P::U32),
                source: range,
                kind: K::Literal(n::Literal::UnsignedInteger(42)),
            },
            runtime_deliveries: BTreeMap::new(),
        };
        let mut bad_fn = good_fn.clone();
        bad_fn.interface.declaration = bad_id;
        bad_fn.interface.name = "bad".to_owned();
        bad_fn.body = n::Expr {
            ty: Term::Primitive(P::U32),
            source: range,
            kind: K::ComptimeValue(Term::Value { store: 1, index: 9 }),
        };

        let mut gen_fn = good_fn.clone();
        gen_fn.interface.declaration = DeclarationId {
            package: u64::MAX - 1,
            local: 0,
        };
        gen_fn.interface.name = "gen_op".to_owned();

        let mut bodies = CachedUpstreamBodies::default();
        bodies.functions.insert(
            good_id,
            CachedUpstreamFunction {
                function: std::sync::Arc::new(good_fn),
                is_template_behavior: false,
                is_spec: true,
                match_plans: vec![],
                safety_level: Some(n::SafetyLevel::Verified),
                decreases: Some(vec![n::Expr {
                    ty: Term::Primitive(P::U32),
                    source: range,
                    kind: K::Literal(n::Literal::UnsignedInteger(1)),
                }]),
                predicate_roles: vec![(range, n::PredicateRole::Assert)],
                expansion_sources_base: 3,
                added_expansion_sources: vec![n::ExpansionSource {
                    original: range,
                    site: range,
                }],
                temp_binding_base: 10,
                temp_binding_delta: 2,
                added_generated_functions: vec![gen_fn],
                generated_next_base: 0,
                generated_next_delta: 1,
                def_identity_base: 50,
                def_identity_delta: 1,
                def_identity_escapes: false,
                refinements_base: 0,
                refinements_delta: 0,
            },
        );
        bodies.functions.insert(
            bad_id,
            CachedUpstreamFunction {
                function: std::sync::Arc::new(bad_fn),
                is_template_behavior: false,
                is_spec: false,
                match_plans: vec![],
                safety_level: None,
                decreases: None,
                predicate_roles: vec![],
                expansion_sources_base: 0,
                added_expansion_sources: vec![],
                temp_binding_base: 0,
                temp_binding_delta: 0,
                added_generated_functions: vec![],
                generated_next_base: 0,
                generated_next_delta: 0,
                def_identity_base: 0,
                def_identity_delta: 0,
                def_identity_escapes: false,
                refinements_base: 0,
                refinements_delta: 0,
            },
        );
        let open_good_id = DeclarationId {
            package: 100,
            local: 3,
        };
        let open_bad_id = DeclarationId {
            package: 100,
            local: 4,
        };
        let mut default_types = BTreeMap::new();
        default_types.insert(0, Term::Primitive(P::U32));
        let mut default_dependencies = BTreeMap::new();
        default_dependencies.insert(1, BTreeSet::from([0]));
        let good_open = CachedOpenDefinition {
            initial_owner: OwnerId::new(hir::LocalDefId::new(7)),
            initial_requires_open: true,
            initial_input_domains: vec![(Sort::Runtime, Some(Term::Primitive(P::U32)))],
            initial_declared_signature: Some(Term::Function {
                parameters: vec![],
                result: Box::new(Term::Primitive(P::U32)),
            }),
            initial_type_parameters: vec![good_id],
            initial_requirements: vec![],
            initial_capabilities: vec![],
            initial_result_guarantees: None,
            initial_defaults: vec![],
            checked_outcome: open_functions::CheckedOpenOutcome {
                default_types,
                default_dependencies,
                regions: open_functions::CheckedRegions {
                    tuple_loops: BTreeSet::from([n::LocalId { owner: 7, index: 2 }]),
                    const_continuation_blocks: BTreeSet::from([n::LocalId { owner: 7, index: 5 }]),
                },
                requires_open_instance: false,
            },
            ordinary_behavior_function: None,
            match_plans: vec![],
            safety_level: Some(n::SafetyLevel::Verified),
            decreases: None,
            predicate_roles: vec![(range, n::PredicateRole::Assert)],
            expansion_sources_base: 1,
            added_expansion_sources: vec![],
            temp_binding_base: 4,
            temp_binding_delta: 3,
            added_generated_functions: vec![],
            generated_next_base: 0,
            generated_next_delta: 0,
            def_identity_base: 40,
            def_identity_delta: 2,
            def_identity_escapes: false,
        };
        let mut bad_open = good_open.clone();
        bad_open
            .checked_outcome
            .default_types
            .insert(0, Term::Value { store: 2, index: 9 });
        bodies.open_definitions.insert(open_good_id, good_open);
        bodies.open_definitions.insert(open_bad_id, bad_open);
        bodies.item_hashes.insert(
            good_id,
            hir::HirItemHash {
                header_hash: [0x11; 32],
                body_hash: [0x22; 32],
                transparency: hir::BodyTransparency::Opaque,
            },
        );
        bodies
            .tracked_build_keys
            .insert("build.target.os".to_owned());
        bodies.upstream_dispatch = Some(crate::materialization::CachedUpstreamDispatch {
            packages: vec![1, 2],
            instances: vec![n::DispatchInstance {
                interface_arguments: vec![Term::Primitive(P::U32)],
                interface: good_id,
                subject: Term::Primitive(P::Bool),
                implementation: bad_id,
                arguments: vec![],
                methods: vec![n::MethodInstance {
                    method_arguments: vec![],
                    member: good_id,
                    body: bad_id,
                    arguments: vec![Term::Primitive(P::U32)],
                }],
                associated: vec![(
                    good_id,
                    n::Expr {
                        ty: Term::Primitive(P::U32),
                        source: range,
                        kind: K::Literal(n::Literal::UnsignedInteger(9)),
                    },
                )],
                associated_initializers: vec![],
            }],
        });

        let bytes = encode_cached_upstream_bodies(&bodies).expect("encode");
        let decoded = decode_cached_upstream_bodies(&bytes).expect("decode");
        assert_eq!(decoded.functions.len(), 1);
        assert!(decoded.lazy_functions.is_none());
        assert_eq!(
            decoded.functions.get(&good_id),
            bodies.functions.get(&good_id)
        );
        assert!(!decoded.functions.contains_key(&bad_id));
        assert_eq!(decoded.open_definitions.len(), 1);
        assert_eq!(
            decoded.open_definitions.get(&open_good_id),
            bodies.open_definitions.get(&open_good_id)
        );
        assert!(!decoded.open_definitions.contains_key(&open_bad_id));
        assert_eq!(decoded.item_hashes, bodies.item_hashes);
        assert_eq!(decoded.tracked_build_keys, bodies.tracked_build_keys);
        assert_eq!(decoded.upstream_dispatch, bodies.upstream_dispatch);

        // Verify FLUB v5 lazy decode mode leaves functions indexed until queried
        // and materializes identically on demand or in parallel.
        let lazy =
            decode_cached_upstream_bodies_lazy(std::sync::Arc::from(bytes.as_slice()), false, 2)
                .expect("lazy decode");
        assert!(lazy.functions.is_empty());
        assert_eq!(lazy.function_count(), 1);
        assert!(!lazy.has_all_functions_materialized());
        let entry = lazy.cold_entry(good_id).expect("cold entry");
        assert!(entry.is_spec);
        assert_eq!(entry.expansion_sources_base, 3);
        assert_eq!(entry.expansion_sources_len, 1);
        assert_eq!(entry.temp_binding_base, 10);
        assert_eq!(entry.temp_binding_delta, 2);
        let on_demand = lazy
            .lazy_functions
            .as_ref()
            .unwrap()
            .get(good_id)
            .expect("on-demand decode");
        assert_eq!(Some(on_demand.as_ref()), bodies.functions.get(&good_id));
        assert!(lazy.cold_entry(bad_id).is_none());
        let materialized = lazy.with_materialized_functions(2).expect("materialize");
        assert!(materialized.has_all_functions_materialized());
        assert_eq!(
            materialized.functions.get(&good_id),
            bodies.functions.get(&good_id)
        );
    }
}
