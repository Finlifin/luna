//! Scope tree – the hierarchical structure of lexical scopes.
//!
//! Every module, function body, block, and inline `mod { }` creates a scope.
//! Scopes form a tree rooted at the package scope. Each scope owns an
//! [`ItemScope`] that stores the names visible in that scope.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, OnceLock, RwLock};

use rustc_data_structures::fx::{FxHashMap, FxHashSet};
use symbol::Symbol;

use crate::export_slot::{ExportSlotTable, NegativeExportDep};
use crate::ids::{AstNodeRef, DefId, ScopeId};
use crate::item_scope::ItemScope;
use crate::resolver::{CachedScopeTraitSources, TraitSourceIndex};

/// What syntactic construct created this scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeKind {
    /// Package root scope.
    Package,
    /// A module scope (file, directory, or inline `mod`).
    Module,
    /// A function body.
    FnBody,
    /// A type alias parameter telescope and target.
    TypeAlias,
    /// A nominal newtype parameter telescope and representation expression.
    Newtype,
    /// A block expression (`{ ... }`).
    Block,
    /// A struct / enum / union body (for associated items).
    AdtBody,
    /// An `impl` block.
    ImplBlock,
    /// A trait definition body.
    TraitBody,
    /// A `template where` reusable clause sequence definition.
    WhereTemplate,
    /// The synthetic "root" scope that parents all packages.
    Root,
}

/// Exported clause binding descriptor of a `template where` definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhereTemplateExport {
    pub name: Symbol,
    pub span: rustc_span::Span,
    pub is_fixed: bool,
}

/// Unresolved `where use path clause_args? renaming?` collected during AST scanning.
#[derive(Debug, Clone)]
pub struct PendingWhereUse {
    pub site: AstNodeRef,
    pub anchor: symbol::PathAnchor,
    pub path_segments: Vec<Symbol>,
    pub has_explicit_args: bool,
    pub renames: Vec<(Symbol, Symbol, rustc_span::Span)>,
    pub span: rustc_span::Span,
}

/// Ordered source slot in a `where` clause list or `template where` body.
#[derive(Debug, Clone)]
pub enum WhereClauseSlot {
    Direct {
        name: Symbol,
        def_id: DefId,
        span: rustc_span::Span,
    },
    Use(usize),
}

/// Resolved `where use` site with fresh host clause-param `DefId`s allocated per use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWhereUse {
    pub site: AstNodeRef,
    pub target_def: DefId,
    /// `(original_template_name, host_final_name, fresh_def_id, is_fixed)`
    pub introduced: Vec<(Symbol, Symbol, DefId, bool)>,
}

/// A node in the scope tree.
#[derive(Clone)]
pub struct Scope {
    /// Unique id of this scope.
    pub id: ScopeId,
    /// What kind of scope this is.
    pub kind: ScopeKind,
    /// Parent scope (`None` only for the root).
    pub parent: Option<ScopeId>,
    /// Human-readable name (e.g. module name). `None` for anonymous scopes.
    pub name: Option<Symbol>,
    /// The DefId of the item that opened this scope (e.g. the function, module, struct…).
    pub owner_def: DefId,
    /// Whether this scope is *ordered* (i.e. names must be declared before use,
    /// like in a function body) or *unordered* (like in a module, where items
    /// can refer to each other regardless of textual order).
    pub ordered: bool,
    /// The names visible in this scope.
    pub items: ItemScope,
    /// Syntactic success ports of a function's pattern-code result. Collected
    /// before body lowering so callers do not depend on declaration order.
    /// This is name metadata only, not a checked code interface.
    pub pattern_result_outputs: Option<Vec<(Symbol, rustc_span::Span)>>,
    /// Syntactic runtime ports of a test template body, not type evidence.
    pub test_template_context: Option<Vec<(Symbol, rustc_span::Span)>>,
    /// Parameter names only; declaration-side types are linked from HIR later.
    pub function_parameters: Option<Vec<(Symbol, rustc_span::Span)>>,
    /// Lexical ports of a unique quote-lambda body parameter.
    pub function_body_context: Option<(Symbol, Vec<(Symbol, rustc_span::Span)>)>,
    /// Source identities of explicitly staged ordinary parameters.
    pub staged_parameters: Vec<(crate::ids::AstNodeRef, DefId)>,
    /// Package-wide pattern function arm definitions (`fn foo(case ...)`) keyed by AST item site.
    pub pattern_fn_arms: Vec<(crate::ids::AstNodeRef, DefId, ScopeId)>,
    /// Syntactic parent heads. None means their source is not statically known.
    pub trait_parent_paths: Option<Vec<Vec<(Symbol, rustc_span::Span)>>>,
    /// Direct child scope IDs.
    pub children: Vec<ScopeId>,
    /// Source block represented by this lexical scope.
    pub block_site: Option<crate::ids::AstNodeRef>,
    /// Exported clause parameter names for a `ScopeKind::WhereTemplate` scope.
    pub where_template_exports: Option<Vec<WhereTemplateExport>>,
    /// Pending `where use` entries collected during scanning (drained during finish).
    pub pending_where_uses: Vec<PendingWhereUse>,
    /// Source order of direct clause params and `where use` entries (drained during finish).
    pub where_clause_order: Vec<WhereClauseSlot>,
    /// Resolved `where use` sites and their allocated fresh clause-parameter `DefId`s.
    pub resolved_where_uses: Vec<ResolvedWhereUse>,
}

impl Scope {
    /// Create a new scope.
    pub fn new(
        id: ScopeId,
        kind: ScopeKind,
        parent: Option<ScopeId>,
        name: Option<Symbol>,
        owner_def: DefId,
        ordered: bool,
    ) -> Self {
        Self {
            id,
            kind,
            parent,
            name,
            owner_def,
            ordered,
            items: ItemScope::new(),
            pattern_result_outputs: None,
            test_template_context: None,
            function_parameters: None,
            function_body_context: None,
            staged_parameters: Vec::new(),
            pattern_fn_arms: Vec::new(),
            trait_parent_paths: None,
            children: Vec::new(),
            block_site: None,
            where_template_exports: None,
            pending_where_uses: Vec::new(),
            where_clause_order: Vec::new(),
            resolved_where_uses: Vec::new(),
        }
    }

    pub fn is_module(&self) -> bool {
        matches!(
            self.kind,
            ScopeKind::Module | ScopeKind::Package | ScopeKind::Root
        )
    }
}

impl fmt::Debug for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Scope")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("parent", &self.parent)
            .field("name", &self.name)
            .field("owner_def", &self.owner_def)
            .field("ordered", &self.ordered)
            .field("pattern_result_outputs", &self.pattern_result_outputs)
            .field("test_template_context", &self.test_template_context)
            .field("function_parameters", &self.function_parameters)
            .field("function_body_context", &self.function_body_context)
            .field("staged_parameters", &self.staged_parameters)
            .field("pattern_fn_arms", &self.pattern_fn_arms)
            .field("trait_parent_paths", &self.trait_parent_paths)
            .field("children", &self.children)
            .field("block_site", &self.block_site)
            .finish()
    }
}

/// Precomputed module provenance entry for a `ScopeKind::Package` or
/// `ScopeKind::Module` scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModuleProvenanceEntry {
    pub pkg: u32,
    pub mod_id: u32,
    pub parent_mod_id: Option<u32>,
    pub is_pkg_root: bool,
}

/// Precomputed immutable scope-hierarchy lookups derived strictly from
/// `(Scope::id, Scope::kind, Scope::parent)`.
pub(crate) struct ScopeHierarchyIndex {
    enclosing_module: Vec<ScopeId>,
    enclosing_package: Vec<ScopeId>,
    enclosing_module_or_pkg: Vec<ScopeId>,
    module_provenance: Vec<ModuleProvenanceEntry>,
}

impl ScopeHierarchyIndex {
    fn build(scopes: &[Scope]) -> Self {
        let n = scopes.len();
        let mut enclosing_module = vec![ScopeId::INVALID; n];
        let mut enclosing_package = vec![ScopeId::INVALID; n];
        let mut enclosing_module_or_pkg = vec![ScopeId::INVALID; n];
        let mut module_provenance = Vec::new();
        let mut unresolved_order = false;

        // Fast single pass: in canonical construction order every parent has a
        // strictly smaller index than its children, so all 3 tables resolve in O(1).
        for scope in scopes {
            if !scope.id.is_valid() {
                continue;
            }
            let idx = scope.id.index();
            let p_idx = scope
                .parent
                .map(|p| p.index())
                .filter(|&pi| pi < idx && scopes.get(pi).is_some_and(|s| s.id.is_valid()));
            if scope.parent.is_some() && p_idx.is_none() {
                unresolved_order = true;
            }

            if scope.is_module() {
                enclosing_module[idx] = scope.id;
            } else if let Some(pi) = p_idx {
                enclosing_module[idx] = enclosing_module[pi];
            }

            if scope.kind == ScopeKind::Package {
                enclosing_package[idx] = scope.id;
            } else if let Some(pi) = p_idx {
                enclosing_package[idx] = enclosing_package[pi];
            }

            if matches!(scope.kind, ScopeKind::Module | ScopeKind::Package) {
                enclosing_module_or_pkg[idx] = scope.id;
            } else if let Some(pi) = p_idx {
                enclosing_module_or_pkg[idx] = enclosing_module_or_pkg[pi];
            }

            if !unresolved_order {
                match scope.kind {
                    ScopeKind::Package => {
                        module_provenance.push(ModuleProvenanceEntry {
                            pkg: scope.owner_def.pkg,
                            mod_id: scope.id.raw().saturating_add(1),
                            parent_mod_id: None,
                            is_pkg_root: true,
                        });
                    }
                    ScopeKind::Module => {
                        let parent_mod_id = p_idx
                            .map(|pi| enclosing_module_or_pkg[pi])
                            .filter(|id| id.is_valid())
                            .map(|id| id.raw().saturating_add(1));
                        module_provenance.push(ModuleProvenanceEntry {
                            pkg: scope.owner_def.pkg,
                            mod_id: scope.id.raw().saturating_add(1),
                            parent_mod_id,
                            is_pkg_root: false,
                        });
                    }
                    _ => {}
                }
            }
        }

        // Fallback only if a manual test inserted a child before its parent.
        if unresolved_order {
            let mut chain: Vec<usize> = Vec::new();
            for scope in scopes {
                if !scope.id.is_valid() {
                    continue;
                }
                let start_idx = scope.id.index();
                if !enclosing_module[start_idx].is_valid() {
                    chain.clear();
                    let mut cur = Some(scope.id);
                    let mut steps = 0usize;
                    let resolved = loop {
                        if steps > n {
                            break ScopeId::INVALID;
                        }
                        steps += 1;
                        let Some(id) = cur else {
                            break ScopeId::INVALID;
                        };
                        let idx = id.index();
                        let Some(s) = scopes.get(idx).filter(|s| s.id.is_valid()) else {
                            break ScopeId::INVALID;
                        };
                        if enclosing_module[idx].is_valid() {
                            break enclosing_module[idx];
                        }
                        if s.is_module() {
                            enclosing_module[idx] = s.id;
                            break s.id;
                        }
                        chain.push(idx);
                        cur = s.parent;
                    };
                    if resolved.is_valid() {
                        for &idx in &chain {
                            enclosing_module[idx] = resolved;
                        }
                    }
                }
                if !enclosing_package[start_idx].is_valid() {
                    chain.clear();
                    let mut cur = Some(scope.id);
                    let mut steps = 0usize;
                    let resolved = loop {
                        if steps > n {
                            break ScopeId::INVALID;
                        }
                        steps += 1;
                        let Some(id) = cur else {
                            break ScopeId::INVALID;
                        };
                        let idx = id.index();
                        let Some(s) = scopes.get(idx).filter(|s| s.id.is_valid()) else {
                            break ScopeId::INVALID;
                        };
                        if enclosing_package[idx].is_valid() {
                            break enclosing_package[idx];
                        }
                        if s.kind == ScopeKind::Package {
                            enclosing_package[idx] = s.id;
                            break s.id;
                        }
                        chain.push(idx);
                        cur = s.parent;
                    };
                    if resolved.is_valid() {
                        for &idx in &chain {
                            enclosing_package[idx] = resolved;
                        }
                    }
                }
                if !enclosing_module_or_pkg[start_idx].is_valid() {
                    chain.clear();
                    let mut cur = Some(scope.id);
                    let mut steps = 0usize;
                    let resolved = loop {
                        if steps > n {
                            break ScopeId::INVALID;
                        }
                        steps += 1;
                        let Some(id) = cur else {
                            break ScopeId::INVALID;
                        };
                        let idx = id.index();
                        let Some(s) = scopes.get(idx).filter(|s| s.id.is_valid()) else {
                            break ScopeId::INVALID;
                        };
                        if enclosing_module_or_pkg[idx].is_valid() {
                            break enclosing_module_or_pkg[idx];
                        }
                        if matches!(s.kind, ScopeKind::Module | ScopeKind::Package) {
                            enclosing_module_or_pkg[idx] = s.id;
                            break s.id;
                        }
                        chain.push(idx);
                        cur = s.parent;
                    };
                    if resolved.is_valid() {
                        for &idx in &chain {
                            enclosing_module_or_pkg[idx] = resolved;
                        }
                    }
                }
            }
            module_provenance.clear();
            for scope in scopes {
                if !scope.id.is_valid() {
                    continue;
                }
                match scope.kind {
                    ScopeKind::Package => {
                        module_provenance.push(ModuleProvenanceEntry {
                            pkg: scope.owner_def.pkg,
                            mod_id: scope.id.raw().saturating_add(1),
                            parent_mod_id: None,
                            is_pkg_root: true,
                        });
                    }
                    ScopeKind::Module => {
                        let parent_mod_id = scope
                            .parent
                            .and_then(|p| enclosing_module_or_pkg.get(p.index()).copied())
                            .filter(|id| id.is_valid())
                            .map(|id| id.raw().saturating_add(1));
                        module_provenance.push(ModuleProvenanceEntry {
                            pkg: scope.owner_def.pkg,
                            mod_id: scope.id.raw().saturating_add(1),
                            parent_mod_id,
                            is_pkg_root: false,
                        });
                    }
                    _ => {}
                }
            }
        }

        Self {
            enclosing_module,
            enclosing_package,
            enclosing_module_or_pkg,
            module_provenance,
        }
    }
}

/// Precomputed query indices shared across all [`Resolver`](crate::Resolver)
/// instances borrowing the same immutable [`ScopeTree`].
pub(crate) struct ScopeQueryIndex {
    pub(crate) def_scopes: FxHashMap<DefId, ScopeId>,
    pub(crate) impl_scopes: OnceLock<FxHashMap<AstNodeRef, (DefId, ScopeId)>>,
    pub(crate) block_scopes: FxHashMap<AstNodeRef, ScopeId>,
    pub(crate) adt_member_scopes: FxHashMap<Symbol, Vec<ScopeId>>,
    pub(crate) module_scopes_by_owner: FxHashMap<DefId, ScopeId>,
    pub(crate) package_and_root_scopes: Vec<ScopeId>,
    pub(crate) empty_type_members: Arc<[(DefId, DefId)]>,
    pub(crate) cached_type_members: RwLock<FxHashMap<(ScopeId, Symbol), Arc<[(DefId, DefId)]>>>,
    pub(crate) cached_accessible_defs: RwLock<FxHashMap<ScopeId, Arc<[DefId]>>>,
}

impl ScopeQueryIndex {
    fn build(scopes: &[Scope]) -> Self {
        let mut def_scopes = FxHashMap::with_capacity_and_hasher(scopes.len(), Default::default());
        let mut block_scopes = FxHashMap::default();
        let mut adt_member_scopes: FxHashMap<Symbol, Vec<ScopeId>> = FxHashMap::default();
        let mut module_scopes_by_owner = FxHashMap::default();
        let mut package_and_root_scopes = Vec::new();
        let mut seen_adt_names: FxHashSet<Symbol> = FxHashSet::default();

        for scope in scopes {
            if !scope.id.is_valid() {
                continue;
            }
            // Block scopes inherit their enclosing FnBody's `owner_def`; skip
            // redundant hash probes whenever the parent already owns the same DefId.
            let same_owner_as_earlier_parent = scope.kind == ScopeKind::Block
                && scope.parent.is_some_and(|p| {
                    p.index() < scope.id.index()
                        && scopes
                            .get(p.index())
                            .is_some_and(|ps| ps.id.is_valid() && ps.owner_def == scope.owner_def)
                });
            if !same_owner_as_earlier_parent {
                def_scopes.entry(scope.owner_def).or_insert(scope.id);
            }
            if let Some(site) = scope.block_site {
                block_scopes.entry(site).or_insert(scope.id);
            }
            match scope.kind {
                ScopeKind::Module => {
                    module_scopes_by_owner.insert(scope.owner_def, scope.id);
                }
                ScopeKind::Package => {
                    module_scopes_by_owner.insert(scope.owner_def, scope.id);
                    package_and_root_scopes.push(scope.id);
                }
                ScopeKind::Root => {
                    package_and_root_scopes.push(scope.id);
                }
                ScopeKind::AdtBody => {
                    seen_adt_names.clear();
                    for &sym in scope.items.declarations().keys() {
                        if seen_adt_names.insert(sym) {
                            adt_member_scopes.entry(sym).or_default().push(scope.id);
                        }
                    }
                    for clause in scope.items.clauses() {
                        if seen_adt_names.insert(clause.name) {
                            adt_member_scopes
                                .entry(clause.name)
                                .or_default()
                                .push(scope.id);
                        }
                    }
                    for &sym in scope.items.glob_candidates.keys() {
                        if seen_adt_names.insert(sym) {
                            adt_member_scopes.entry(sym).or_default().push(scope.id);
                        }
                    }
                }
                _ => {}
            }
        }

        Self {
            def_scopes,
            impl_scopes: OnceLock::new(),
            block_scopes,
            adt_member_scopes,
            module_scopes_by_owner,
            package_and_root_scopes,
            empty_type_members: Arc::from([]),
            cached_type_members: RwLock::new(FxHashMap::default()),
            cached_accessible_defs: RwLock::new(FxHashMap::default()),
        }
    }
}

/// The complete scope tree for a compilation unit.
///
/// Scopes are stored in a flat `Vec` and addressed by [`ScopeId`] (which is
/// just an index).
pub struct ScopeTree {
    scopes: Vec<Scope>,
    /// Sharded per-`(ScopeId, Symbol)` export table and isolated `ExportedTraits(Module)`.
    pub export_slots: ExportSlotTable,
    /// Lazy cache for `ExportSlotTable` computed on demand by `ModuleTree::export_slots()`.
    pub(crate) export_slots_cache: OnceLock<ExportSlotTable>,
    /// Lazy cache for O(1) parent-chain queries (enclosing module/package & provenance).
    pub(crate) hierarchy_cache: OnceLock<ScopeHierarchyIndex>,
    /// Lazy cache for immutable `Resolver` lookup tables (shared across all per-file resolvers).
    pub(crate) query_index_cache: OnceLock<ScopeQueryIndex>,
    /// Lazy cache for static trait-source index (shared across all per-file resolvers).
    pub(crate) trait_source_index_cache: OnceLock<TraitSourceIndex>,
    /// Shared cache of error-free static per-scope `CachedScopeTraitSources`.
    pub(crate) scope_trait_sources_cache: RwLock<FxHashMap<ScopeId, Arc<CachedScopeTraitSources>>>,
    /// Per-consumer-module negative export dependencies recorded for local `use M.*;`.
    pub negative_export_deps: BTreeMap<ScopeId, BTreeSet<NegativeExportDep>>,
}

impl Clone for ScopeTree {
    fn clone(&self) -> Self {
        Self {
            scopes: self.scopes.clone(),
            export_slots: self.export_slots.clone(),
            export_slots_cache: OnceLock::new(),
            hierarchy_cache: OnceLock::new(),
            query_index_cache: OnceLock::new(),
            trait_source_index_cache: OnceLock::new(),
            scope_trait_sources_cache: RwLock::new(FxHashMap::default()),
            negative_export_deps: self.negative_export_deps.clone(),
        }
    }
}

impl ScopeTree {
    pub fn new() -> Self {
        Self {
            scopes: Vec::new(),
            export_slots: ExportSlotTable::new(),
            export_slots_cache: OnceLock::new(),
            hierarchy_cache: OnceLock::new(),
            query_index_cache: OnceLock::new(),
            trait_source_index_cache: OnceLock::new(),
            scope_trait_sources_cache: RwLock::new(FxHashMap::default()),
            negative_export_deps: BTreeMap::new(),
        }
    }

    pub(crate) fn raw_scopes(&self) -> &[Scope] {
        &self.scopes
    }

    pub(crate) fn from_raw_scopes(
        scopes: Vec<Scope>,
        negative_export_deps: BTreeMap<ScopeId, BTreeSet<NegativeExportDep>>,
    ) -> Self {
        Self {
            scopes,
            export_slots: ExportSlotTable::new(),
            export_slots_cache: OnceLock::new(),
            hierarchy_cache: OnceLock::new(),
            query_index_cache: OnceLock::new(),
            trait_source_index_cache: OnceLock::new(),
            scope_trait_sources_cache: RwLock::new(FxHashMap::default()),
            negative_export_deps,
        }
    }

    #[inline]
    fn invalidate_item_caches(&mut self) {
        if self.export_slots_cache.get().is_some() {
            self.export_slots_cache = OnceLock::new();
        }
        if self.query_index_cache.get().is_some() {
            self.query_index_cache = OnceLock::new();
        }
        if self.trait_source_index_cache.get().is_some() {
            self.trait_source_index_cache = OnceLock::new();
        }
        let cache = self
            .scope_trait_sources_cache
            .get_mut()
            .unwrap_or_else(|e| e.into_inner());
        if !cache.is_empty() {
            cache.clear();
        }
    }

    #[inline]
    fn invalidate_all_caches(&mut self) {
        if self.hierarchy_cache.get().is_some() {
            self.hierarchy_cache = OnceLock::new();
        }
        self.invalidate_item_caches();
    }

    #[inline]
    pub(crate) fn hierarchy(&self) -> &ScopeHierarchyIndex {
        self.hierarchy_cache
            .get_or_init(|| ScopeHierarchyIndex::build(&self.scopes))
    }

    #[inline]
    pub(crate) fn query_index(&self) -> &ScopeQueryIndex {
        self.query_index_cache
            .get_or_init(|| ScopeQueryIndex::build(&self.scopes))
    }

    #[inline]
    pub(crate) fn trait_source_index(&self) -> &TraitSourceIndex {
        self.trait_source_index_cache
            .get_or_init(|| TraitSourceIndex::from_scope_tree(self))
    }

    /// Nearest enclosing `is_module()` scope (`Module | Package | Root`), O(1).
    #[inline]
    pub fn enclosing_module(&self, id: ScopeId) -> Option<ScopeId> {
        self.hierarchy()
            .enclosing_module
            .get(id.index())
            .copied()
            .filter(|s| s.is_valid())
    }

    /// Nearest enclosing `ScopeKind::Package` scope, O(1).
    #[inline]
    pub fn enclosing_package(&self, id: ScopeId) -> Option<ScopeId> {
        self.hierarchy()
            .enclosing_package
            .get(id.index())
            .copied()
            .filter(|s| s.is_valid())
    }

    /// Nearest enclosing `ScopeKind::Module | ScopeKind::Package` scope, O(1).
    #[inline]
    pub fn enclosing_module_or_package(&self, id: ScopeId) -> Option<ScopeId> {
        self.hierarchy()
            .enclosing_module_or_pkg
            .get(id.index())
            .copied()
            .filter(|s| s.is_valid())
    }

    /// Precomputed compact slice of `Package` and `Module` provenance entries.
    #[inline]
    pub fn module_provenance_entries(&self) -> &[ModuleProvenanceEntry] {
        &self.hierarchy().module_provenance
    }

    /// Record a negative export dependency for `consumer` on `(source_module, name)`.
    pub fn record_negative_export_dep(
        &mut self,
        consumer: ScopeId,
        source_module: ScopeId,
        name: Symbol,
    ) {
        self.negative_export_deps
            .entry(consumer)
            .or_default()
            .insert(NegativeExportDep::new(source_module, name));
    }

    /// Allocate a new scope and return its id.
    pub fn add_scope(&mut self, scope: Scope) -> ScopeId {
        self.invalidate_all_caches();
        let id = scope.id;
        let idx = id.index();
        if idx >= self.scopes.len() {
            self.scopes.resize_with(idx + 1, || {
                Scope::new(
                    ScopeId::INVALID,
                    ScopeKind::Root,
                    None,
                    None,
                    DefId::INVALID,
                    false,
                )
            });
        }
        self.scopes[idx] = scope;
        id
    }

    /// Get a scope by id.
    #[inline]
    pub fn get(&self, id: ScopeId) -> Option<&Scope> {
        self.scopes.get(id.index()).filter(|s| s.id.is_valid())
    }

    /// Get a mutable scope by id.
    pub fn get_mut(&mut self, id: ScopeId) -> Option<&mut Scope> {
        self.invalidate_item_caches();
        self.scopes.get_mut(id.index()).filter(|s| s.id.is_valid())
    }

    /// Register a child scope under a parent.
    pub fn add_child(&mut self, parent: ScopeId, child: ScopeId) {
        if let Some(p) = self.get_mut(parent) {
            p.children.push(child);
        }
    }

    /// Walk up the parent chain from `scope_id`.
    pub fn ancestors(&self, scope_id: ScopeId) -> AncestorIter<'_> {
        AncestorIter {
            tree: self,
            current: Some(scope_id),
        }
    }

    /// Number of allocated scopes.
    pub fn len(&self) -> usize {
        self.scopes.iter().filter(|s| s.id.is_valid()).count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Iterate over all valid scopes.
    pub fn iter(&self) -> impl Iterator<Item = &Scope> {
        self.scopes.iter().filter(|s| s.id.is_valid())
    }
}

impl Default for ScopeTree {
    fn default() -> Self {
        Self::new()
    }
}

pub struct AncestorIter<'a> {
    tree: &'a ScopeTree,
    current: Option<ScopeId>,
}

impl<'a> Iterator for AncestorIter<'a> {
    type Item = &'a Scope;

    fn next(&mut self) -> Option<Self::Item> {
        let id = self.current?;
        let scope = self.tree.get(id)?;
        self.current = scope.parent;
        Some(scope)
    }
}
