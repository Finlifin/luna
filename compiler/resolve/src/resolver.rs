mod trait_sources;

pub use trait_sources::TraitSourcePlan;
use trait_sources::{CachedScopeTraitSources, TraitSourceIndex};

use rustc_data_structures::fx::{FxHashMap, FxHashSet};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use symbol::{DefId, Symbol};

use crate::binding::{Binding, Resolution};
use crate::error::{ResolveError, ResolveResult};
use crate::export_slot::{
    ExportSlotKey, ExportSlotTable, NegativeExportDep, is_invalidated_by_export_change,
};
use crate::ids::{AstNodeRef, ScopeId};
use crate::module_builder::ModuleTree;
use crate::rib::RibStack;
use crate::scope::{ScopeKind, ScopeTree};

/// Early name resolver for AST lowering.
///
/// Constructed from a [`ModuleTree`] (the product of the build phase) and
/// provides lookup / resolution methods that AST lowering calls as it walks
/// the AST.
///
/// ## Error policy
///
/// Every lookup method that is expected to find a result returns
/// `ResolveResult<…>`.  Callers (AST lowering) should collect or emit
/// these errors through the diagnostic infrastructure.
pub struct Resolver<'a> {
    /// The pre-built module tree (scope tree + def names).
    tree: &'a ModuleTree,
    trait_sources: TraitSourceIndex,
    /// Cached base trait-source plan per module/file scope (before lexical ribs).
    scope_trait_sources: RefCell<FxHashMap<ScopeId, CachedScopeTraitSources>>,
    /// Rib stack for ordered (lexical) scopes.
    ribs: RibStack,
    /// Inverted index from member symbol -> `ScopeKind::AdtBody` scopes that
    /// declare, clause-bind, or glob-import that symbol.
    adt_member_scopes: FxHashMap<Symbol, Vec<ScopeId>>,
    /// First scope owned by each `DefId` (matches linear `find_scope_for_def`).
    def_scopes: FxHashMap<DefId, ScopeId>,
    /// Block scope indexed by AST site (matches linear `block_scope`).
    block_scopes: FxHashMap<AstNodeRef, ScopeId>,
    /// Scope-sensitive results over the immutable module tree. Shared with HIR
    /// so repeated projections do not duplicate complete candidate lists.
    type_members: FxHashMap<(ScopeId, Symbol), Arc<[(DefId, DefId)]>>,
    /// Query-time per-consumer negative export dependencies accumulated during
    /// name resolution. Stored in an `FxHashMap`/`FxHashSet` for O(1) recording
    /// and merged with `tree.scope_tree.negative_export_deps` on export.
    negative_export_deps: RefCell<FxHashMap<ScopeId, FxHashSet<NegativeExportDep>>>,
}

impl<'a> Resolver<'a> {
    /// The source scan frontier includes clause parameters and all input files.
    pub fn next_definition_index(&self) -> u32 {
        self.tree.def_count
    }

    /// Create a resolver that queries against `tree`.
    pub fn new(tree: &'a ModuleTree) -> Self {
        let trait_sources = TraitSourceIndex::new(tree);
        let negative_export_deps = RefCell::new(FxHashMap::default());
        let mut adt_member_scopes: FxHashMap<Symbol, Vec<ScopeId>> = FxHashMap::default();
        let mut def_scopes: FxHashMap<DefId, ScopeId> = FxHashMap::default();
        let mut block_scopes: FxHashMap<AstNodeRef, ScopeId> = FxHashMap::default();
        let mut seen_adt_names: FxHashSet<Symbol> = FxHashSet::default();
        for scope in tree.scope_tree.iter() {
            def_scopes.entry(scope.owner_def).or_insert(scope.id);
            if let Some(site) = scope.block_site {
                block_scopes.entry(site).or_insert(scope.id);
            }
            if scope.kind == ScopeKind::AdtBody {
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
        }
        Self {
            tree,
            trait_sources,
            scope_trait_sources: RefCell::new(FxHashMap::default()),
            ribs: RibStack::new(),
            adt_member_scopes,
            def_scopes,
            block_scopes,
            type_members: FxHashMap::default(),
            negative_export_deps,
        }
    }

    /// Return the sharded export slot table and isolated `ExportedTraits(Module)`.
    pub fn export_slots(&self) -> &ExportSlotTable {
        self.tree.export_slots()
    }

    /// Return a snapshot of all recorded per-consumer negative export dependencies.
    pub fn negative_export_deps(&self) -> BTreeMap<ScopeId, BTreeSet<NegativeExportDep>> {
        let mut combined = self.tree.scope_tree.negative_export_deps.clone();
        for (&consumer, entries) in self.negative_export_deps.borrow().iter() {
            combined
                .entry(consumer)
                .or_default()
                .extend(entries.iter().copied());
        }
        combined
    }

    /// Returns `true` iff `consumer` subscribed to a negative dependency on
    /// `changed_slot` (i.e. adding/changing `changed_slot` could shadow a name
    /// previously resolved outside `changed_slot.module`).
    pub fn is_invalidated_by_export_change(
        &self,
        consumer: ScopeId,
        changed_slot: ExportSlotKey,
    ) -> bool {
        if is_invalidated_by_export_change(
            &self.tree.scope_tree.negative_export_deps,
            consumer,
            changed_slot,
        ) {
            return true;
        }
        let target = NegativeExportDep::new(changed_slot.module, changed_slot.name);
        self.negative_export_deps
            .borrow()
            .get(&consumer)
            .is_some_and(|entries| entries.contains(&target))
    }

    fn source_exports_accessible(
        &self,
        source_module: ScopeId,
        name: Symbol,
        requester: ScopeId,
    ) -> bool {
        self.export_slots()
            .slot(source_module, name)
            .is_some_and(|slot| slot.binding.accessible(self.scope_tree(), requester))
    }

    fn record_negative_export_deps(&self, missed: &[(ScopeId, ScopeId)], name: Symbol) {
        if missed.is_empty() {
            return;
        }
        let mut deps = self.negative_export_deps.borrow_mut();
        for &(consumer, source_module) in missed {
            deps.entry(consumer)
                .or_default()
                .insert(NegativeExportDep::new(source_module, name));
        }
    }

    /// Returns `Err(ResolveError::UnresolvedIdentifier)` if the name cannot be
    /// found in any enclosing scope.
    pub fn resolve_name(
        &self,
        name: Symbol,
        scope_id: ScopeId,
        span: rustc_span::Span,
    ) -> ResolveResult<Resolution> {
        let plan = self.resolve_name_deferred(name, scope_id, span);
        if plan.pending_outputs.is_empty() {
            plan.fallback
        } else {
            Err(ResolveError::InvalidNodeType {
                message: format!("name `{name}` awaits generated pattern outputs"),
                span,
            })
        }
    }

    /// Preserve pending lexical exports and the exact ordinary lookup result.
    /// This query neither executes generators nor guesses their output names.
    pub fn resolve_name_deferred(
        &self,
        name: Symbol,
        scope_id: ScopeId,
        span: rustc_span::Span,
    ) -> crate::deferred::NameResolutionPlan {
        let mut pending_outputs = Vec::new();
        let mut missed_globs: Vec<(ScopeId, ScopeId)> = Vec::new();
        let fallback = (|| {
            // Ordered locals and block declarations share lexical precedence:
            // an inner block's declaration must beat an outer parameter/local.
            for rib in self.ribs.inner_to_outer() {
                if let Some(binding) = rib.get(name) {
                    self.record_negative_export_deps(&missed_globs, name);
                    return Ok(Resolution::from_binding(binding));
                }
                if let Some(site) = rib.pending_outputs {
                    pending_outputs.push(site);
                }
                if let Some(scope) = self.scope_tree().get(rib.scope_id) {
                    if scope.items.ambiguous_glob(name) {
                        return Err(self.ambiguous_trait_glob(name, scope.id, span));
                    }
                    if let Some(binding) = scope.items.get_local(name) {
                        for &(source, _) in &scope.items.glob_entries {
                            if !self.source_exports_accessible(source, name, scope.id) {
                                missed_globs.push((scope.id, source));
                            }
                        }
                        self.check_access(binding, scope_id, span)?;
                        self.record_negative_export_deps(&missed_globs, name);
                        return Ok(Resolution::from_binding(binding));
                    }
                    if let Some(binding) = scope.items.unique_glob(name) {
                        self.check_access(binding, scope_id, span)?;
                        self.record_negative_export_deps(&missed_globs, name);
                        return Ok(Resolution::from_binding(binding));
                    }
                    for &(source, _) in &scope.items.glob_entries {
                        if !self.source_exports_accessible(source, name, scope.id) {
                            missed_globs.push((scope.id, source));
                        }
                    }
                }
            }

            // 2. Walk up the scope tree.
            for scope in self.scope_tree().ancestors(scope_id) {
                if scope.items.ambiguous_glob(name) {
                    return Err(self.ambiguous_trait_glob(name, scope.id, span));
                }
                if let Some(binding) = scope.items.get_local(name) {
                    for &(source, _) in &scope.items.glob_entries {
                        if !self.source_exports_accessible(source, name, scope.id) {
                            missed_globs.push((scope.id, source));
                        }
                    }
                    self.check_access(binding, scope_id, span)?;
                    self.record_negative_export_deps(&missed_globs, name);
                    return Ok(Resolution::from_binding(binding));
                }
                if let Some(binding) = scope.items.unique_glob(name) {
                    self.check_access(binding, scope_id, span)?;
                    self.record_negative_export_deps(&missed_globs, name);
                    return Ok(Resolution::from_binding(binding));
                }
                if scope.kind == crate::scope::ScopeKind::TraitBody
                    && let Some(resolved) = self.resolve_inherited_trait_member(
                        scope.id,
                        name,
                        scope_id,
                        span,
                    )?
                {
                    self.record_negative_export_deps(&missed_globs, name);
                    return Ok(resolved);
                }
                for &(source, _) in &scope.items.glob_entries {
                    if !self.source_exports_accessible(source, name, scope.id) {
                        missed_globs.push((scope.id, source));
                    }
                }
            }

            let suggestion = self.suggest_in_lexical_scope(name.as_str(), scope_id);
            Err(ResolveError::UnresolvedIdentifier {
                name: name.to_string(),
                span,
                suggestion,
            })
        })();
        crate::deferred::NameResolutionPlan {
            name,
            pending_outputs,
            fallback,
        }
    }

    /// Resolve a name against module/ancestor scopes only (ignoring lexical ribs).
    /// Used by cached base trait-source discovery per module scope.
    pub(super) fn resolve_name_deferred_in_scope_only(
        &self,
        name: Symbol,
        scope_id: ScopeId,
        span: rustc_span::Span,
    ) -> crate::deferred::NameResolutionPlan {
        let mut missed_globs: Vec<(ScopeId, ScopeId)> = Vec::new();
        let fallback = (|| {
            for scope in self.scope_tree().ancestors(scope_id) {
                if scope.items.ambiguous_glob(name) {
                    return Err(self.ambiguous_trait_glob(name, scope.id, span));
                }
                if let Some(binding) = scope.items.get_local(name) {
                    for &(source, _) in &scope.items.glob_entries {
                        if !self.source_exports_accessible(source, name, scope.id) {
                            missed_globs.push((scope.id, source));
                        }
                    }
                    self.check_access(binding, scope_id, span)?;
                    self.record_negative_export_deps(&missed_globs, name);
                    return Ok(Resolution::from_binding(binding));
                }
                if let Some(binding) = scope.items.unique_glob(name) {
                    self.check_access(binding, scope_id, span)?;
                    self.record_negative_export_deps(&missed_globs, name);
                    return Ok(Resolution::from_binding(binding));
                }
                if scope.kind == crate::scope::ScopeKind::TraitBody
                    && let Some(resolved) = self.resolve_inherited_trait_member(
                        scope.id,
                        name,
                        scope_id,
                        span,
                    )?
                {
                    self.record_negative_export_deps(&missed_globs, name);
                    return Ok(resolved);
                }
                for &(source, _) in &scope.items.glob_entries {
                    if !self.source_exports_accessible(source, name, scope.id) {
                        missed_globs.push((scope.id, source));
                    }
                }
            }

            let suggestion = self.suggest_in_lexical_scope(name.as_str(), scope_id);
            Err(ResolveError::UnresolvedIdentifier {
                name: name.to_string(),
                span,
                suggestion,
            })
        })();
        crate::deferred::NameResolutionPlan {
            name,
            pending_outputs: Vec::new(),
            fallback,
        }
    }

    /// Access the rib stack (e.g. to push / pop ribs during lowering).
    pub fn ribs(&self) -> &RibStack {
        &self.ribs
    }

    /// Mutable access to the rib stack.
    pub fn ribs_mut(&mut self) -> &mut RibStack {
        &mut self.ribs
    }

    /// Look up a name by walking up the scope tree (no rib stack).
    /// Returns `None` if not found.
    fn resolve_name_to_binding(&self, name: Symbol, scope_id: ScopeId) -> Option<Binding> {
        for scope in self.scope_tree().ancestors(scope_id) {
            if let Some(b) = self.lookup_in_scope(name, scope.id) {
                return Some(b);
            }
        }
        None
    }

    /// Look up a name in a single scope (direct declarations + resolved
    /// imports).
    fn lookup_in_scope(&self, name: Symbol, scope_id: ScopeId) -> Option<Binding> {
        let scope = self.scope_tree().get(scope_id)?;

        // Direct declarations (including clauses).
        if let Some(b) = scope.items.get_local(name) {
            return Some(b.clone());
        }

        scope.items.unique_glob(name).cloned()
    }

    /// Look up a name in direct declarations only (no imports, no ancestor walk).
    fn lookup_direct(&self, name: Symbol, scope_id: ScopeId) -> Option<Binding> {
        let scope = self.scope_tree().get(scope_id)?;
        scope.items.get_direct(name).cloned()
    }

    /// Find the scope that a DefId owns (module, ADT, etc.).
    pub fn find_scope_for_def(&self, def_id: DefId) -> Option<ScopeId> {
        self.def_scopes.get(&def_id).copied()
    }

    pub fn block_scope(&self, site: crate::ids::AstNodeRef) -> Option<ScopeId> {
        self.block_scopes.get(&site).copied()
    }

    /// Anonymous implementations cannot be looked up by a spelling. Their
    /// identity is the scanner's file-qualified AST location, including when
    /// several source files happen to reuse the same node index.
    pub fn implementation_scope(
        &self,
        file: vfs::FileId,
        node: ast::NodeIndex,
    ) -> Option<(DefId, ScopeId)> {
        self.tree.impls.iter().find_map(|implementation| {
            (implementation.file_id == file && implementation.ast_node == node)
                .then_some((implementation.def_id, implementation.impl_scope))
        })
    }

    /// Resolve one static member without searching the container's ancestors.
    pub fn resolve_member(
        &self,
        container: DefId,
        name: Symbol,
        requester: ScopeId,
        span: rustc_span::Span,
    ) -> ResolveResult<Resolution> {
        self.resolve_member_inner(container, name, requester, span, true)
    }

    /// Resolve an anchored static module path (`a.b.c`, `@a.b`, `.a.b`) from
    /// `requester` without creating any lexical binding in `requester`.
    pub fn resolve_anchored_path(
        &self,
        anchor: symbol::PathAnchor,
        segments: &[Symbol],
        requester: ScopeId,
        span: rustc_span::Span,
    ) -> ResolveResult<Resolution> {
        use crate::binding::BindingKind;
        use symbol::PathAnchor;
        let (&first, rest) =
            segments
                .split_first()
                .ok_or_else(|| ResolveError::InvalidNodeType {
                    message: "expected a non-empty path".into(),
                    span,
                })?;
        let mut current = match anchor {
            PathAnchor::Local => {
                self.resolve_name_deferred_in_scope_only(first, requester, span)
                    .fallback?
            }
            PathAnchor::Super(levels) => {
                let mut sid = requester;
                for _ in 0..levels {
                    let scope = self.scope_tree().get(sid).ok_or_else(|| {
                        ResolveError::ModuleNotFound {
                            message: "super scope is unavailable".into(),
                            span,
                        }
                    })?;
                    if matches!(scope.kind, ScopeKind::Package | ScopeKind::Root) {
                        return Err(ResolveError::ModuleNotFound {
                            message: "super path escapes package root".into(),
                            span,
                        });
                    }
                    sid = scope.parent.ok_or_else(|| ResolveError::ModuleNotFound {
                        message: "super scope is unavailable".into(),
                        span,
                    })?;
                }
                if self
                    .scope_tree()
                    .get(sid)
                    .is_some_and(|s| s.items.ambiguous_glob(first))
                {
                    return Err(self.ambiguous_trait_glob(first, sid, span));
                }
                let binding = self.lookup_in_scope(first, sid).ok_or_else(|| {
                    ResolveError::UnresolvedIdentifier {
                        name: first.to_string(),
                        span,
                        suggestion: self.suggest_in_single_scope(first.as_str(), sid, requester),
                    }
                })?;
                self.check_access(&binding, requester, span)?;
                Resolution::from_binding(&binding)
            }
            PathAnchor::Package => {
                let pkg_scope = self
                    .scope_tree()
                    .ancestors(requester)
                    .find(|scope| scope.kind == ScopeKind::Package)
                    .map(|scope| scope.id)
                    .ok_or_else(|| ResolveError::ModuleNotFound {
                        message: "current package root is unavailable".into(),
                        span,
                    })?;
                if self
                    .scope_tree()
                    .get(pkg_scope)
                    .is_some_and(|s| s.items.ambiguous_glob(first))
                {
                    return Err(self.ambiguous_trait_glob(first, pkg_scope, span));
                }
                let binding = self.lookup_in_scope(first, pkg_scope).ok_or_else(|| {
                    ResolveError::UnresolvedIdentifier {
                        name: first.to_string(),
                        span,
                        suggestion: self.suggest_in_single_scope(
                            first.as_str(),
                            pkg_scope,
                            requester,
                        ),
                    }
                })?;
                self.check_access(&binding, requester, span)?;
                Resolution::from_binding(&binding)
            }
        };
        for &seg in rest {
            let BindingKind::Definition(container, _) = current.kind else {
                return Err(ResolveError::ModuleNotFound {
                    message: "path prefix is not a static container".into(),
                    span,
                });
            };
            current = self.resolve_member(container, seg, requester, span)?;
        }
        Ok(current)
    }

    /// Probe a static member without computing Levenshtein typo suggestions when
    /// the caller treats `UnresolvedIdentifier` as a non-error fallback (such as
    /// ADT enum-variant projections).
    pub fn resolve_member_without_suggestion(
        &self,
        container: DefId,
        name: Symbol,
        requester: ScopeId,
        span: rustc_span::Span,
    ) -> ResolveResult<Resolution> {
        self.resolve_member_inner(container, name, requester, span, false)
    }

    fn resolve_member_inner(
        &self,
        container: DefId,
        name: Symbol,
        requester: ScopeId,
        span: rustc_span::Span,
        include_suggestion: bool,
    ) -> ResolveResult<Resolution> {
        let scope =
            self.find_scope_for_def(container)
                .ok_or_else(|| ResolveError::ModuleNotFound {
                    message: "definition is not a static container".into(),
                    span,
                })?;
        if self
            .scope_tree()
            .get(scope)
            .unwrap()
            .items
            .ambiguous_glob(name)
        {
            return Err(self.ambiguous_trait_glob(name, scope, span));
        }
        let binding = self.lookup_in_scope(name, scope).ok_or_else(|| {
            let suggestion = if include_suggestion {
                self.suggest_in_single_scope(name.as_str(), scope, requester)
            } else {
                None
            };
            ResolveError::UnresolvedIdentifier {
                name: name.to_string(),
                span,
                suggestion,
            }
        })?;
        self.check_access(&binding, requester, span)?;
        Ok(Resolution::from_binding(&binding))
    }

    /// Look up the synthesized `(arm_def_id, body_scope)` for a `fn foo(case ...)` arm item.
    pub fn pattern_fn_arm(
        &self,
        scope: ScopeId,
        site: crate::ids::AstNodeRef,
    ) -> Option<(DefId, ScopeId)> {
        self.tree
            .scope_tree
            .get(scope)?
            .pattern_fn_arms
            .iter()
            .find_map(|&(arm_site, def_id, body_scope)| {
                (arm_site == site).then_some((def_id, body_scope))
            })
    }

    /// Resolve a name inherited from a trait's supertrait chain (`trait Sub :- Super`).
    /// Only direct members of ancestor traits are imported; ambiguous members
    /// across distinct supertraits are rejected, while diamond inheritance of
    /// the same member definition resolves uniquely.
    fn resolve_inherited_trait_member(
        &self,
        trait_scope_id: ScopeId,
        name: Symbol,
        requester: ScopeId,
        span: rustc_span::Span,
    ) -> ResolveResult<Option<Resolution>> {
        use crate::binding::BindingKind;
        use std::collections::{BTreeMap, BTreeSet};

        let Some(root_scope) = self.scope_tree().get(trait_scope_id) else {
            return Ok(None);
        };
        let Some(root_parents) = root_scope.trait_parent_paths.as_ref() else {
            return Ok(None);
        };
        if root_parents.is_empty() {
            return Ok(None);
        }

        let resolve_parent_path =
            |from_scope_id: ScopeId, path: &[(Symbol, rustc_span::Span)]| -> Option<DefId> {
                let (head, _) = path.first()?;
                let from_scope = self.scope_tree().get(from_scope_id)?;
                let search_start = from_scope.parent.unwrap_or(from_scope_id);
                let mut binding = None;
                for ancestor in self.scope_tree().ancestors(search_start) {
                    if ancestor.items.ambiguous_glob(*head) {
                        return None;
                    }
                    if let Some(found) = self.lookup_in_scope(*head, ancestor.id) {
                        binding = Some(found);
                        break;
                    }
                }
                let BindingKind::Definition(mut parent, _) = binding?.kind else {
                    return None;
                };
                for (segment, at) in path.iter().skip(1) {
                    let BindingKind::Definition(next, _) = self
                        .resolve_member(parent, *segment, from_scope_id, *at)
                        .ok()?
                        .kind
                    else {
                        return None;
                    };
                    parent = next;
                }
                Some(parent)
            };

        let mut seen = BTreeSet::new();
        seen.insert(root_scope.owner_def);
        let mut pending = Vec::new();
        for path in root_parents {
            if let Some(parent_def) = resolve_parent_path(trait_scope_id, path) {
                pending.push(parent_def);
            }
        }

        let mut found: BTreeMap<DefId, (Option<Symbol>, Resolution)> = BTreeMap::new();
        while let Some(container) = pending.pop() {
            if !seen.insert(container) {
                continue;
            }
            if seen.len() > 4096 {
                return Ok(None);
            }
            let Some(scope_id) = self.find_scope_for_def(container) else {
                continue;
            };
            let Some(scope) = self.scope_tree().get(scope_id) else {
                continue;
            };
            if scope.kind != crate::scope::ScopeKind::TraitBody {
                continue;
            }
            if scope.items.get_direct(name).is_some() {
                let resolution = self.resolve_member(container, name, requester, span)?;
                if let BindingKind::Definition(member_def, _) = resolution.kind {
                    found.entry(member_def).or_insert((scope.name, resolution));
                }
                continue;
            }
            if let Some(parent_paths) = scope.trait_parent_paths.as_ref() {
                for path in parent_paths {
                    if let Some(parent_def) = resolve_parent_path(scope_id, path) {
                        pending.push(parent_def);
                    }
                }
            }
        }

        match found.len() {
            0 => Ok(None),
            1 => Ok(found.into_values().next().map(|(_, res)| res)),
            _ => {
                let candidates = found
                    .into_values()
                    .map(|(trait_name, _)| match trait_name {
                        Some(t) => format!("{t}.{name}"),
                        None => name.to_string(),
                    })
                    .collect();
                Err(ResolveError::AmbiguousImport {
                    name: name.to_string(),
                    candidates,
                    span,
                })
            }
        }
    }

    /// Locate a unique trait member for early pattern-output names. This does
    /// not establish the receiver's trait capability or substitute any types.
    pub fn pattern_trait_member(
        &self,
        container: DefId,
        name: Symbol,
        requester: ScopeId,
        span: rustc_span::Span,
    ) -> Option<DefId> {
        use crate::binding::BindingKind;
        use std::collections::BTreeSet;
        let mut pending = vec![container];
        let mut seen = BTreeSet::new();
        let mut members = BTreeSet::new();
        while let Some(container) = pending.pop() {
            if !seen.insert(container) {
                continue;
            }
            if seen.len() > 4096 {
                return None;
            }
            let scope_id = self.find_scope_for_def(container)?;
            let scope = self.scope_tree().get(scope_id)?;
            if scope.kind != crate::scope::ScopeKind::TraitBody {
                return None;
            }
            if scope.items.get_direct(name).is_some() {
                let BindingKind::Definition(member, _) = self
                    .resolve_member(container, name, requester, span)
                    .ok()?
                    .kind
                else {
                    return None;
                };
                members.insert(member);
                continue;
            }
            for path in scope.trait_parent_paths.as_ref()? {
                let (head, _) = path.first()?;
                // Use the declaration telescope, never the caller's ribs.
                let mut binding = None;
                for parent in self.scope_tree().ancestors(scope_id) {
                    if parent.items.ambiguous_glob(*head) {
                        return None;
                    }
                    if let Some(found) = self.lookup_in_scope(*head, parent.id) {
                        binding = Some(found);
                        break;
                    }
                }
                let BindingKind::Definition(mut parent, _) = binding?.kind else {
                    return None;
                };
                for (segment, at) in path.iter().skip(1) {
                    let BindingKind::Definition(next, _) = self
                        .resolve_member(parent, *segment, scope_id, *at)
                        .ok()?
                        .kind
                    else {
                        return None;
                    };
                    parent = next;
                }
                pending.push(parent);
            }
        }
        if members.len() == 1 {
            members.into_iter().next()
        } else {
            None
        }
    }

    /// Resolve accessible candidates for a type container not yet known to the
    /// elaborator. Inspect each ADT scope directly instead of repeatedly scanning
    /// the scope tree through `find_scope_for_def`.
    pub fn accessible_type_members(
        &mut self,
        name: Symbol,
        requester: ScopeId,
    ) -> Arc<[(DefId, DefId)]> {
        if let Some(candidates) = self.type_members.get(&(requester, name)) {
            return Arc::clone(candidates);
        }
        let candidates: Arc<[(DefId, DefId)]> = self
            .adt_member_scopes
            .get(&name)
            .map(|scopes| {
                scopes
                    .iter()
                    .filter_map(|&scope_id| {
                        let scope = self.scope_tree().get(scope_id)?;
                        if scope.items.ambiguous_glob(name) {
                            return None;
                        }
                        let binding = self.lookup_in_scope(name, scope_id)?;
                        if !binding.accessible(self.scope_tree(), requester) {
                            return None;
                        }
                        let crate::binding::BindingKind::Definition(member, _) = binding.kind
                        else {
                            return None;
                        };
                        Some((scope.owner_def, member))
                    })
                    .collect()
            })
            .unwrap_or_else(|| Arc::from([]));
        self.type_members
            .insert((requester, name), Arc::clone(&candidates));
        candidates
    }

    fn check_access(
        &self,
        binding: &Binding,
        requester: ScopeId,
        span: rustc_span::Span,
    ) -> ResolveResult<()> {
        if !binding.accessible(self.scope_tree(), requester) {
            return Err(ResolveError::Inaccessible {
                message: "name entry or original declaration is not accessible from this module"
                    .into(),
                span,
                help: Some(
                    "consider marking the declaration `pub` if it should be accessible outside its module"
                        .into(),
                ),
            });
        }
        Ok(())
    }

    fn suggest_in_lexical_scope(&self, target: &str, scope_id: ScopeId) -> Option<String> {
        let mut names: Vec<Symbol> = Vec::new();
        for rib in self.ribs.inner_to_outer() {
            for &sym in rib.bindings.keys() {
                names.push(sym);
            }
            if let Some(scope) = self.scope_tree().get(rib.scope_id) {
                self.collect_accessible_scope_names(scope.id, scope_id, &mut names);
            }
        }
        for scope in self.scope_tree().ancestors(scope_id) {
            self.collect_accessible_scope_names(scope.id, scope_id, &mut names);
        }
        crate::error::find_best_suggestion(target, names.iter().map(|s| s.as_str()))
    }

    fn suggest_in_single_scope(
        &self,
        target: &str,
        scope_id: ScopeId,
        requester: ScopeId,
    ) -> Option<String> {
        let mut names: Vec<Symbol> = Vec::new();
        self.collect_accessible_scope_names(scope_id, requester, &mut names);
        crate::error::find_best_suggestion(target, names.iter().map(|s| s.as_str()))
    }

    fn collect_accessible_scope_names(
        &self,
        scope_id: ScopeId,
        requester: ScopeId,
        out: &mut Vec<Symbol>,
    ) {
        let Some(scope) = self.scope_tree().get(scope_id) else {
            return;
        };
        for (&sym, binding) in scope.items.declarations() {
            if binding.accessible(self.scope_tree(), requester) {
                out.push(sym);
            }
        }
        for clause in scope.items.clauses() {
            out.push(clause.name);
        }
        for (&sym, candidates) in &scope.items.glob_candidates {
            if candidates.len() == 1 && candidates[0].accessible(self.scope_tree(), requester) {
                out.push(sym);
            }
        }
    }

    /// The underlying scope tree.
    pub fn scope_tree(&self) -> &ScopeTree {
        &self.tree.scope_tree
    }

    /// Resolve a multi-segment path anchored at `requester`'s compilation root scope
    /// (such as `meta.ast.TokenBuffer`).
    pub fn resolve_root_path(
        &self,
        segments: &[Symbol],
        requester: ScopeId,
        span: rustc_span::Span,
    ) -> ResolveResult<Resolution> {
        let Some((&first, rest)) = segments.split_first() else {
            return Err(ResolveError::InvalidPathSegment {
                message: "empty root path".into(),
                span,
            });
        };
        let root_scope = self
            .scope_tree()
            .ancestors(requester)
            .find(|scope| scope.kind == crate::scope::ScopeKind::Root)
            .ok_or_else(|| ResolveError::ModuleNotFound {
                message: "root package scope is not present".into(),
                span,
            })?;
        if root_scope.items.ambiguous_glob(first) {
            return Err(self.ambiguous_trait_glob(first, root_scope.id, span));
        }
        let binding = self.lookup_in_scope(first, root_scope.id).ok_or_else(|| {
            let suggestion = self.suggest_in_single_scope(first.as_str(), root_scope.id, requester);
            ResolveError::UnresolvedIdentifier {
                name: first.to_string(),
                span,
                suggestion,
            }
        })?;
        self.check_access(&binding, requester, span)?;
        let mut resolution = Resolution::from_binding(&binding);
        for &segment in rest {
            let crate::binding::BindingKind::Definition(container, _) = resolution.kind else {
                return Err(ResolveError::InvalidPathSegment {
                    message: format!("expected module or container before `{segment}`"),
                    span,
                });
            };
            resolution = self.resolve_member(container, segment, requester, span)?;
        }
        Ok(resolution)
    }

    /// The underlying module tree.
    pub fn module_tree(&self) -> &ModuleTree {
        self.tree
    }

    /// Look up the human-readable name for a DefId.
    pub fn def_name(&self, def_id: DefId) -> Option<&str> {
        self.tree.def_names.get(&def_id).map(|s| s.as_str())
    }

    /// Collect definitions reachable from `from_scope` through accessible module
    /// paths (including public re-exports of modules) and accessible entries.
    pub fn accessible_definitions(&self, from_scope: ScopeId) -> Vec<DefId> {
        use crate::binding::BindingKind;
        use crate::scope::ScopeKind;
        use std::collections::{HashMap, HashSet, VecDeque};

        let tree = self.scope_tree();
        let scope_by_owner: HashMap<DefId, ScopeId> = tree
            .iter()
            .filter(|scope| matches!(scope.kind, ScopeKind::Module | ScopeKind::Package))
            .map(|scope| (scope.owner_def, scope.id))
            .collect();

        let mut visited = HashSet::new();
        let mut queue = VecDeque::new();
        for scope in tree.ancestors(from_scope) {
            if matches!(
                scope.kind,
                ScopeKind::Module | ScopeKind::Package | ScopeKind::Root
            ) && visited.insert(scope.id)
            {
                queue.push_back(scope.id);
            }
        }
        for scope in tree.iter() {
            if matches!(scope.kind, ScopeKind::Package | ScopeKind::Root)
                && visited.insert(scope.id)
            {
                queue.push_back(scope.id);
            }
        }

        let mut visible = Vec::new();
        while let Some(scope_id) = queue.pop_front() {
            let Some(scope) = tree.get(scope_id) else {
                continue;
            };
            let glob_entries = scope
                .items
                .glob_candidates
                .iter()
                .filter(|(name, _)| !scope.items.ambiguous_glob(**name))
                .filter_map(|(name, _)| scope.items.unique_glob(*name));
            for binding in scope.items.declarations().values().chain(glob_entries) {
                if !binding.accessible(tree, from_scope) {
                    continue;
                }
                if let BindingKind::Definition(def_id, _) = binding.kind {
                    visible.push(def_id);
                    if let Some(&child_scope) = scope_by_owner.get(&def_id)
                        && visited.insert(child_scope)
                    {
                        queue.push_back(child_scope);
                    }
                }
            }
        }
        visible.sort_unstable();
        visible.dedup();
        visible
    }
}
