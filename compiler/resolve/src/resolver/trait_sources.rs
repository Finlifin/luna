//! Scope-sensitive trait source plans. Discovery is not method applicability.
use super::*;
use crate::{
    binding::BindingKind, deferred::NameResolutionPlan, ids::AstNodeRef, scope::ScopeKind,
};
use rustc_data_structures::fx::{FxHashMap, FxHashSet};
use rustc_span::Span;
use std::fmt;

/// Potential trait spellings retain ordinary lexical resolution and its errors.
/// Pending generated exports can add new names as well as shadow known ones:
/// the caller must wait and recollect, not treat this snapshot as complete.
#[derive(Clone, Debug)]
pub struct TraitSourcePlan {
    pub names: Vec<NameResolutionPlan>,
    pub pending_exports: Vec<AstNodeRef>,
}

impl fmt::Display for TraitSourcePlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(trait-source-plan (names")?;
        for name in &self.names {
            write!(f, " {name}")?;
        }
        f.write_str(") (pending-exports")?;
        for site in &self.pending_exports {
            write!(f, " (site (file {}) (node {}))", site.file.raw(), site.node)?;
        }
        f.write_str("))")
    }
}

/// The module tree is immutable during query resolution. Index only its static
/// spelling universe; never cache decisions involving the mutable rib stack.
pub(crate) struct TraitSourceIndex {
    pub(super) declarations: FxHashSet<DefId>,
    pub(super) names: FxHashMap<ScopeId, Vec<Symbol>>,
    affects_traits: Vec<bool>,
}

/// Cached trait-source resolution for a static module/file scope (no lexical
/// ribs shadowing any trait name and no pending generated exports).
pub(crate) struct CachedScopeTraitSources {
    pub(super) name_set: FxHashSet<Symbol>,
    pub(super) has_errors: bool,
    pub(super) plan: Arc<TraitSourcePlan>,
}

impl TraitSourceIndex {
    pub(crate) fn from_scope_tree(scope_tree: &ScopeTree) -> Self {
        let mut declarations: FxHashSet<DefId> = FxHashSet::default();
        let mut scopes_with_decls: Vec<ScopeId> = Vec::new();
        let mut scopes_with_globs: Vec<ScopeId> = Vec::new();
        for scope in scope_tree.iter() {
            if scope.kind == ScopeKind::TraitBody {
                declarations.insert(scope.owner_def);
            }
            if scope.items.declaration_count() > 0 {
                scopes_with_decls.push(scope.id);
            }
            if !scope.items.glob_entries.is_empty() {
                scopes_with_globs.push(scope.id);
            }
        }
        // Collect per-module exported trait bindings directly from `ScopeTree`
        // without forcing full SHA-256 `ExportSlotTable` construction.
        let mut module_exported_traits: FxHashMap<
            ScopeId,
            Vec<(Symbol, &crate::binding::Binding)>,
        > = FxHashMap::default();
        if !declarations.is_empty() {
            for &scope_id in &scopes_with_decls {
                let Some(scope) = scope_tree.get(scope_id) else {
                    continue;
                };
                let mut entries = Vec::new();
                for (&sym, binding) in scope.items.declarations() {
                    if matches!(
                        binding.kind,
                        BindingKind::Definition(id, _) if declarations.contains(&id)
                    ) {
                        entries.push((sym, binding));
                    }
                }
                if !entries.is_empty() {
                    module_exported_traits.insert(scope.id, entries);
                }
            }
        }
        let mut names: FxHashMap<ScopeId, Vec<Symbol>> = FxHashMap::default();
        let mut all_names: FxHashSet<Symbol> = FxHashSet::default();
        let mut scope_names: FxHashSet<Symbol> = FxHashSet::default();
        if !module_exported_traits.is_empty() {
            let mut candidate_scopes: FxHashSet<ScopeId> = FxHashSet::default();
            candidate_scopes.extend(module_exported_traits.keys().copied());
            candidate_scopes.extend(scopes_with_globs.iter().copied());
            for scope_id in candidate_scopes {
                let Some(scope) = scope_tree.get(scope_id) else {
                    continue;
                };
                scope_names.clear();
                if let Some(direct) = module_exported_traits.get(&scope_id) {
                    for &(sym, _) in direct {
                        scope_names.insert(sym);
                    }
                }
                // Glob-imported trait dot-method discovery reads strictly from the
                // module's exported trait declarations, never non-trait items.
                for &(source_module, _) in &scope.items.glob_entries {
                    if let Some(exported) = module_exported_traits.get(&source_module) {
                        for &(sym, binding) in exported {
                            if binding.accessible(scope_tree, scope_id) {
                                scope_names.insert(sym);
                            }
                        }
                    }
                }
                if !scope_names.is_empty() {
                    all_names.extend(scope_names.iter().copied());
                    names.insert(scope_id, scope_names.iter().copied().collect());
                }
            }
        }
        // Every expression can ask this question for several enclosing
        // scopes. Compute the static shadowing predicate once per scope.
        let mut affects_traits = vec![false; scope_tree.raw_scopes().len()];
        for scope in scope_tree.iter() {
            affects_traits[scope.id.index()] = !scope.items.glob_entries.is_empty()
                || !scope.items.glob_candidates.is_empty()
                || names.contains_key(&scope.id)
                || (!all_names.is_empty()
                    && (scope
                        .items
                        .declarations()
                        .keys()
                        .any(|name| all_names.contains(name))
                        || scope
                            .items
                            .clauses()
                            .iter()
                            .any(|cb| all_names.contains(&cb.name))));
        }
        Self {
            declarations,
            names,
            affects_traits,
        }
    }

    #[inline]
    pub(super) fn scope_may_affect_traits(&self, scope_id: ScopeId) -> bool {
        self.affects_traits
            .get(scope_id.index())
            .copied()
            .unwrap_or(false)
    }

    #[inline]
    pub(super) fn canonical_scope(&self, scope_tree: &ScopeTree, scope_id: ScopeId) -> ScopeId {
        for scope in scope_tree.ancestors(scope_id) {
            if scope.is_module() || self.scope_may_affect_traits(scope.id) {
                return scope.id;
            }
        }
        scope_id
    }
}

impl Resolver<'_> {
    pub(super) fn ambiguous_trait_glob(
        &self,
        name: Symbol,
        scope: ScopeId,
        span: Span,
    ) -> ResolveError {
        let trait_sources = self.scope_tree().trait_source_index();
        let glob_bindings = self
            .scope_tree()
            .get(scope)
            .and_then(|scope| scope.items.glob_candidates.get(&name));
        let mut traits: Vec<_> = glob_bindings
            .into_iter()
            .flatten()
            .filter_map(|binding| match binding.kind {
                BindingKind::Definition(id, _) if trait_sources.declarations.contains(&id) => {
                    Some(id)
                }
                _ => None,
            })
            .collect();
        traits.sort_by_key(|id| (id.pkg, id.index));
        traits.dedup();
        let mut candidates: Vec<String> = glob_bindings
            .into_iter()
            .flatten()
            .filter_map(|binding| match binding.kind {
                BindingKind::Definition(id, owner_scope) => {
                    let mut path: Vec<String> = self
                        .scope_tree()
                        .ancestors(owner_scope)
                        .filter_map(|s| s.name.map(|n| n.as_str().to_string()))
                        .collect();
                    path.reverse();
                    let item_name = self
                        .tree
                        .def_names
                        .get(&id)
                        .map(|s| s.as_str())
                        .unwrap_or(name.as_str());
                    path.push(item_name.to_string());
                    Some(path.join("."))
                }
                _ => None,
            })
            .collect();
        candidates.sort();
        candidates.dedup();
        ResolveError::AmbiguousGlob {
            name: name.to_string(),
            traits,
            candidates,
            span,
        }
    }

    /// Collect potential trait source names at this lexical position. Use normal
    /// name plans for shadowing, import provenance, ambiguity and privacy. A
    /// declaration in another module is not a source until an ordinary binding
    /// makes it visible here. Aliases retain one declaration identity, but their
    /// spelling plans stay separate because generated exports can shadow one.
    pub fn visible_trait_sources(&self, requester: ScopeId, span: Span) -> TraitSourcePlan {
        (*self.visible_trait_sources_shared(requester, span)).clone()
    }

    /// Shared version of [`Self::visible_trait_sources`] that caches the static
    /// module-scope plan per `requester` when the lexical rib stack neither
    /// shadows any visible trait spelling nor introduces local trait sources or
    /// pending generated exports.
    pub fn visible_trait_sources_shared(
        &self,
        requester: ScopeId,
        span: Span,
    ) -> Arc<TraitSourcePlan> {
        let trait_sources = self.scope_tree().trait_source_index();
        let mut rib_affects_traits = false;
        if !self.ribs.is_empty() {
            for rib in self.ribs.inner_to_outer() {
                if rib.pending_outputs.is_some()
                    || (rib.scope_id.is_valid() && trait_sources.names.contains_key(&rib.scope_id))
                {
                    rib_affects_traits = true;
                    break;
                }
                for binding in rib.bindings.values() {
                    if matches!(
                        binding.kind,
                        BindingKind::Definition(id, _)
                            if trait_sources.declarations.contains(&id)
                    ) {
                        rib_affects_traits = true;
                        break;
                    }
                }
                if rib_affects_traits {
                    break;
                }
            }
        }

        if !rib_affects_traits {
            // Walk up past transparent scopes (blocks/fn bodies/impls that introduce
            // no local static items, globs, clauses, or trait spellings and do not
            // cross a module/package visibility boundary) so every expression inside
            // the same module shares one cached `TraitSourcePlan`.
            let canonical = trait_sources.canonical_scope(self.scope_tree(), requester);
            // Drop the local read borrow before installing a cross-file hit.
            let local = self.local_trait_sources.borrow().get(&canonical).cloned();
            let cached_entry = local.or_else(|| {
                let hit = self
                    .scope_tree()
                    .scope_trait_sources_cache
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&canonical)
                    .cloned();
                if let Some(ref entry) = hit {
                    self.local_trait_sources
                        .borrow_mut()
                        .insert(canonical, Arc::clone(entry));
                }
                hit
            });
            let entry = if let Some(entry) = cached_entry {
                Some(entry)
            } else if self.error_trait_scopes.borrow().contains(&canonical) {
                None
            } else {
                let mut name_set = FxHashSet::default();
                for scope in self.scope_tree().ancestors(canonical) {
                    if let Some(spellings) = trait_sources.names.get(&scope.id) {
                        name_set.extend(spellings.iter().copied());
                    }
                }
                let mut sorted_names: Vec<_> = name_set.iter().copied().collect();
                sorted_names.sort_by(|a, b| a.as_str().cmp(b.as_str()));
                let mut has_errors = false;
                let names = sorted_names
                    .into_iter()
                    .filter_map(|name| {
                        // Resolve against module/ancestor scopes without ribs.
                        let plan = self.resolve_name_deferred_in_scope_only(name, canonical, span);
                        if plan.fallback.is_err() {
                            has_errors = true;
                        }
                        if plan.pending_outputs.is_empty() {
                            if let Ok(resolution) = &plan.fallback {
                                if !matches!(
                                    resolution.kind,
                                    BindingKind::Definition(id, _)
                                        if trait_sources.declarations.contains(&id)
                                ) {
                                    return None;
                                }
                            }
                        }
                        Some(plan)
                    })
                    .collect();
                if has_errors {
                    self.error_trait_scopes.borrow_mut().insert(canonical);
                    None
                } else {
                    let built = Arc::new(CachedScopeTraitSources {
                        name_set,
                        has_errors: false,
                        plan: Arc::new(TraitSourcePlan {
                            names,
                            pending_exports: Vec::new(),
                        }),
                    });
                    let stored = {
                        let mut cache = self
                            .scope_tree()
                            .scope_trait_sources_cache
                            .write()
                            .unwrap_or_else(|e| e.into_inner());
                        Arc::clone(cache.entry(canonical).or_insert_with(|| Arc::clone(&built)))
                    };
                    self.local_trait_sources
                        .borrow_mut()
                        .insert(canonical, Arc::clone(&stored));
                    Some(stored)
                }
            };
            if let Some(entry) = entry {
                let shadowed_by_rib = !self.ribs.is_empty()
                    && self.ribs.inner_to_outer().any(|rib| {
                        rib.bindings
                            .keys()
                            .any(|name| entry.name_set.contains(name))
                            || (trait_sources.scope_may_affect_traits(rib.scope_id)
                                && self.scope_tree().get(rib.scope_id).is_some_and(|scope| {
                                    !scope.items.glob_entries.is_empty()
                                        || scope
                                            .items
                                            .declarations()
                                            .keys()
                                            .any(|name| entry.name_set.contains(name))
                                        || scope
                                            .items
                                            .clauses()
                                            .iter()
                                            .any(|cb| entry.name_set.contains(&cb.name))
                                }))
                    });
                if !shadowed_by_rib && !entry.has_errors {
                    return Arc::clone(&entry.plan);
                }
            }
        }

        Arc::new(self.compute_visible_trait_sources_with_ribs(requester, span))
    }

    fn compute_visible_trait_sources_with_ribs(
        &self,
        requester: ScopeId,
        span: Span,
    ) -> TraitSourcePlan {
        let trait_sources = self.scope_tree().trait_source_index();
        let mut names = FxHashSet::default();
        let mut scopes = FxHashSet::default();
        let mut pending_exports = Vec::new();
        for rib in self.ribs.inner_to_outer() {
            if rib.scope_id.is_valid() {
                scopes.insert(rib.scope_id);
            }
            for (name, binding) in &rib.bindings {
                if matches!(binding.kind, BindingKind::Definition(id, _)
                    if trait_sources.declarations.contains(&id))
                {
                    names.insert(*name);
                }
            }
            if let Some(site) = rib.pending_outputs {
                if !pending_exports.contains(&site) {
                    pending_exports.push(site);
                }
            }
        }
        scopes.extend(self.scope_tree().ancestors(requester).map(|scope| scope.id));
        for scope in scopes {
            if let Some(spellings) = trait_sources.names.get(&scope) {
                names.extend(spellings.iter().copied());
            }
        }
        let mut names: Vec<_> = names.into_iter().collect();
        names.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        let names = names
            .into_iter()
            .filter_map(|name| {
                let plan = self.resolve_name_deferred(name, requester, span);
                // A resolved ordinary local/type parameter shadows a trait name.
                // Keep pending fallbacks and errors rather than guessing their result.
                if plan.pending_outputs.is_empty() {
                    if let Ok(resolution) = &plan.fallback {
                        if !matches!(resolution.kind, BindingKind::Definition(id, _)
                        if trait_sources.declarations.contains(&id))
                        {
                            return None;
                        }
                    }
                }
                Some(plan)
            })
            .collect();
        TraitSourcePlan {
            names,
            pending_exports,
        }
    }
}
