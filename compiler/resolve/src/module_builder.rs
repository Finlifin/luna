//! Module tree builder – constructs the scope tree and resolves imports.
//!
//! This module handles the **early build phase** of name resolution:
//!
//! 1. **VFS scan** – walk the file system, parse `.fl` files, build the scope
//!    tree and collect unresolved `ImportDirective`s.
//! 2. **Import resolution** – fixpoint loop that resolves every `use` path
//!    against the scope tree, with cycle detection.
//!
//! The resulting [`ModuleTree`] is then consumed by [`Resolver`](crate::resolver::Resolver)
//! during AST lowering for name resolution queries.

use rustc_data_structures::fx::{FxHashMap, FxHashSet};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use diagnostic::DiagnosticContext;
use rustc_span::SourceMap;
use symbol::{PathAnchor, Symbol};

use crate::BindingKind;
use crate::binding::Binding;
use crate::error::{ResolveError, ResolveResult};
use crate::export_slot::{ExportSlotTable, NegativeExportDep};
use crate::ids::{DefId, DefIdGen, ScopeId, ScopeIdGen};
use crate::impl_directive::ImplDirective;
use crate::import::{ImportDirective, ImportKind, ResolvedImport};
use crate::scanner::VfsScanner;
use crate::scope::{Scope, ScopeKind, ScopeTree};

/// The product of the module-building phase: a fully constructed scope tree
/// with all imports resolved.
///
/// This is the immutable artifact that the [`Resolver`](crate::resolver::Resolver)
/// borrows during AST lowering.
#[derive(Clone)]
pub struct ModuleTree {
    /// The fully constructed scope tree.
    pub scope_tree: ScopeTree,
    /// DefId → human-readable name.
    pub def_names: HashMap<DefId, Symbol>,
    /// How many DefIds were allocated.
    pub def_count: u32,
    /// All `impl` / `impl Trait for Type` blocks discovered during scanning.
    pub impls: Vec<ImplDirective>,
    /// Errors collected (non-fatal) during the build phase.
    pub errors: Vec<ResolveError>,
    /// VFS FileId → the scope that owns the top-level definitions of that file.
    ///
    /// For entry files (`main.fl` / `lib.fl`) this is the package scope;
    /// for named files it is the file-level module scope.
    pub file_scopes: HashMap<vfs::FileId, ScopeId>,
}

/// Build the module tree for a package.
///
/// This is the **early build phase** that:
/// 1. Scans the VFS, parses `.fl` files, and constructs the scope tree.
/// 2. Resolves all `use` import directives in a fixpoint loop.
///
/// The resulting [`ModuleTree`] is then consumed by
/// [`Resolver::new`](crate::resolver::Resolver::new) for name-resolution
/// queries during AST lowering.
pub fn build_module_tree(
    source_map: &SourceMap,
    diag_ctx: &DiagnosticContext<'_>,
    vfs: &mut vfs::Vfs,
) -> ModuleTree {
    let mut builder = ModuleBuilder::new(source_map, diag_ctx);
    builder.build(vfs)
}

/// Internal builder that owns mutable state while constructing a [`ModuleTree`].
struct ModuleBuilder<'a> {
    source_map: &'a SourceMap,
    diag_ctx: &'a DiagnosticContext<'a>,
    scope_tree: ScopeTree,
    def_gen: DefIdGen,
    scope_gen: ScopeIdGen,
    /// Root scope id.
    root_scope: ScopeId,
    /// Unresolved import directives.
    unresolved_imports: Vec<ImportDirective>,
    /// Collected impl directives.
    impls: Vec<ImplDirective>,
    /// Accumulated errors.
    errors: Vec<ResolveError>,
    /// DefId → name mapping.
    def_names: Vec<(DefId, Symbol)>,
    /// Index: DefId → ScopeId for module and ADT container scopes (built once after scan phase).
    def_to_scope: FxHashMap<DefId, ScopeId>,
    /// VFS FileId → the scope that owns the file's top-level definitions.
    file_scopes: HashMap<vfs::FileId, ScopeId>,
    /// Negative export dependencies recorded during lexical import resolution.
    negative_export_deps: RefCell<BTreeMap<ScopeId, BTreeSet<NegativeExportDep>>>,
}

impl<'a> ModuleBuilder<'a> {
    fn new(source_map: &'a SourceMap, diag_ctx: &'a DiagnosticContext<'a>) -> Self {
        let mut scope_gen = ScopeIdGen::new();
        let mut def_gen = DefIdGen::new(0); // pkg=0 is the local package
        let mut scope_tree = ScopeTree::new();

        // Create the synthetic root scope.
        let root_id = scope_gen.next();
        let root_def = def_gen.next();
        let root = Scope::new(
            root_id,
            ScopeKind::Root,
            None,
            Some(Symbol::intern("<root>")),
            root_def,
            false,
        );
        scope_tree.add_scope(root);

        Self {
            source_map,
            diag_ctx,
            scope_tree,
            def_gen,
            scope_gen,
            root_scope: root_id,
            unresolved_imports: Vec::new(),
            impls: Vec::new(),
            errors: Vec::new(),
            def_names: vec![(root_def, Symbol::intern("<root>"))],
            def_to_scope: FxHashMap::default(),
            file_scopes: HashMap::new(),
            negative_export_deps: RefCell::new(BTreeMap::new()),
        }
    }

    /// Run both build phases and produce a [`ModuleTree`].
    fn build(&mut self, vfs: &mut vfs::Vfs) -> ModuleTree {
        // Phase 1: VFS scan → scope tree + unresolved imports
        if let Err(e) = self.scan_phase(vfs) {
            self.errors.push(e);
        }

        self.finish()
    }

    fn finish(&mut self) -> ModuleTree {
        self.finish_since(0, HashMap::new())
    }

    fn finish_since(
        &mut self,
        start_scope_id: u32,
        mut base_def_names: HashMap<DefId, Symbol>,
    ) -> ModuleTree {
        // Build DefId→ScopeId index for container scopes (`Module | Package | Root | AdtBody`)
        // now that the scope tree is complete.
        self.def_to_scope = self
            .scope_tree
            .iter()
            .filter(|s| s.is_module() || s.kind == ScopeKind::AdtBody)
            .map(|s| (s.owner_def, s.id))
            .collect();

        // Phase 2: fixpoint import resolution
        if let Err(e) = self.import_resolution_phase_since(start_scope_id) {
            self.errors.push(e);
        }

        // Phase 2.5: expand `template where` and host `where use` clauses
        // (allocating fresh clause-parameter DefIds, validating renaming,
        // collisions, target kind, and cycle detection).
        self.resolve_where_uses_since(start_scope_id);

        // Produce the final artifact.
        let def_count = self.def_gen.count();
        base_def_names.extend(std::mem::take(&mut self.def_names));
        let impls = std::mem::take(&mut self.impls);
        let errors = std::mem::take(&mut self.errors);
        // ExportSlotTable is computed lazily on demand by `ModuleTree::export_slots()`.
        self.scope_tree.negative_export_deps = self.negative_export_deps.take();
        let scope_tree = std::mem::replace(&mut self.scope_tree, ScopeTree::new());
        let file_scopes = std::mem::take(&mut self.file_scopes);

        ModuleTree {
            scope_tree,
            def_names: base_def_names,
            def_count,
            impls,
            errors,
            file_scopes,
        }
    }

    fn scan_phase(&mut self, vfs: &mut vfs::Vfs) -> ResolveResult<()> {
        let mut scanner = VfsScanner::new(
            self.source_map,
            self.diag_ctx,
            vfs,
            &mut self.scope_tree,
            &mut self.def_gen,
            &mut self.scope_gen,
        );

        scanner.scan_package(self.root_scope)?;

        let (imports, impls, def_names, file_scopes) = scanner.into_results();
        self.unresolved_imports = imports;
        self.impls = impls;
        self.def_names.extend(def_names);
        self.file_scopes = file_scopes;

        Ok(())
    }

    fn import_resolution_phase_since(&mut self, start_scope_id: u32) -> ResolveResult<()> {
        // Reject public wildcard re-exports (`pub use ...*;`) upfront so they
        // never enter glob tables or trigger cross-module glob re-export loops.
        for directive in &mut self.unresolved_imports {
            if directive.visibility == crate::binding::Visibility::Public
                && matches!(directive.kind, ImportKind::Glob { .. })
            {
                self.errors.push(ResolveError::PublicGlobImport {
                    span: directive.span,
                });
                directive.resolved = true;
            }
        }

        // Incrementally track pending explicit and glob import indices per scope
        // plus reverse `source_scope -> glob consumer scopes` edges so import
        // probing and dirty-glob refreshes stay O(1) per lookup instead of
        // scanning every unresolved directive.
        let mut pending_imports = PendingImportIndex::new(&self.unresolved_imports);

        let mut glob_consumers_of: FxHashMap<ScopeId, Vec<ScopeId>> = FxHashMap::default();
        let mut dirty_glob_scopes: FxHashSet<ScopeId> = FxHashSet::default();
        for scope in self.scope_tree.iter() {
            if scope.id.raw() >= start_scope_id && !scope.items.glob_entries.is_empty() {
                dirty_glob_scopes.insert(scope.id);
                for &(source, _) in &scope.items.glob_entries {
                    glob_consumers_of.entry(source).or_default().push(scope.id);
                }
            }
        }

        let mut remaining_count = self
            .unresolved_imports
            .iter()
            .filter(|directive| !directive.resolved)
            .count();
        let mut iteration = 0;
        let max_iterations = remaining_count + 1; // safety bound

        while remaining_count > 0 && iteration < max_iterations {
            let mut progress = false;

            for i in 0..self.unresolved_imports.len() {
                if self.unresolved_imports[i].resolved {
                    continue;
                }

                match self.try_resolve_import(i, &pending_imports, &mut dirty_glob_scopes) {
                    Ok(resolved) => {
                        self.unresolved_imports[i].resolved = true;
                        pending_imports.remove(i, &self.unresolved_imports[i]);
                        let owner_scope = self.unresolved_imports[i].owner_scope;
                        let is_reexport = self.unresolved_imports[i].is_reexport;
                        let visibility = self.unresolved_imports[i].visibility;
                        let span = self.unresolved_imports[i].span;

                        if let Err(error) = self.install_import(
                            owner_scope,
                            &resolved,
                            visibility,
                            span,
                            &pending_imports,
                            &mut dirty_glob_scopes,
                        ) {
                            self.errors.push(error);
                        }

                        let mut is_glob = false;
                        if let ResolvedImport::Glob(source) = &resolved {
                            is_glob = true;
                            self.scope_tree
                                .get_mut(owner_scope)
                                .unwrap()
                                .items
                                .glob_entries
                                .push((*source, visibility));
                            glob_consumers_of
                                .entry(*source)
                                .or_default()
                                .push(owner_scope);
                            dirty_glob_scopes.insert(owner_scope);
                        }
                        // Apply the resolved import to the scope.
                        if let Some(scope) = self.scope_tree.get_mut(owner_scope) {
                            if is_reexport {
                                scope.items.add_reexport(resolved);
                            } else {
                                scope.items.add_import(resolved);
                            }
                            if !is_glob && !scope.items.glob_entries.is_empty() {
                                dirty_glob_scopes.insert(owner_scope);
                            }
                        }
                        if !is_glob && let Some(consumers) = glob_consumers_of.get(&owner_scope) {
                            dirty_glob_scopes.extend(consumers.iter().copied());
                        }

                        progress = true;
                        remaining_count -= 1;
                    }
                    Err(ImportAttemptError::Pending) => {
                        // Might succeed in a later iteration once more scopes are populated.
                    }
                    Err(ImportAttemptError::Fatal(e)) => {
                        self.errors.push(e);
                        self.unresolved_imports[i].resolved = true;
                        pending_imports.remove(i, &self.unresolved_imports[i]);
                        let owner_scope = self.unresolved_imports[i].owner_scope;
                        if let Some(consumers) = glob_consumers_of.get(&owner_scope) {
                            dirty_glob_scopes.extend(consumers.iter().copied());
                        }
                        remaining_count -= 1;
                    }
                }
            }

            if !progress {
                // No progress – remaining imports are unresolvable.
                for imp in &self.unresolved_imports {
                    if !imp.resolved {
                        let anchor_prefix = match imp.anchor {
                            PathAnchor::Local => String::new(),
                            PathAnchor::Super(n) => ".".repeat(n as usize),
                        };
                        let segs = imp
                            .path_segments
                            .iter()
                            .map(|s| s.as_str())
                            .collect::<Vec<_>>()
                            .join(".");
                        self.errors.push(ResolveError::UnresolvedImportSegment {
                            segment: format!("{}{}", anchor_prefix, segs),
                            span: imp.span,
                            suggestion: None,
                        });
                    }
                }
                break;
            }

            iteration += 1;
        }

        if !dirty_glob_scopes.is_empty() {
            self.rebuild_dirty_globs(&mut dirty_glob_scopes, &pending_imports);
        }
        Ok(())
    }

    fn flush_dirty_glob_scope(
        &mut self,
        scope_id: ScopeId,
        dirty_scopes: &mut FxHashSet<ScopeId>,
        pending_imports: &PendingImportIndex,
    ) {
        if !dirty_scopes.remove(&scope_id) {
            return;
        }
        let Some(scope) = self.scope_tree.get(scope_id) else {
            return;
        };
        let mut additions = Vec::new();
        for &(source, visibility) in &scope.items.glob_entries {
            debug_assert_ne!(
                visibility,
                crate::binding::Visibility::Public,
                "public glob re-exports must be rejected before installation"
            );
            let Some(source_scope) = self.scope_tree.get(source) else {
                continue;
            };
            for (&name, binding) in source_scope.items.declarations() {
                if pending_imports.has_explicit(source, name)
                    || scope.items.get_local(name).is_some()
                {
                    continue;
                }
                if !binding.accessible(&self.scope_tree, scope.id) {
                    continue;
                }
                let imported = binding.imported(scope.id, visibility);
                additions.push((name, imported));
            }
        }
        if let Some(scope) = self.scope_tree.get_mut(scope_id) {
            scope.items.glob_candidates.clear();
            for (name, binding) in additions {
                let candidates = scope.items.glob_candidates.entry(name).or_default();
                if let Some(existing) = candidates
                    .iter_mut()
                    .find(|existing| existing.kind == binding.kind)
                {
                    existing.merge_entry(&binding);
                } else {
                    candidates.push(binding);
                }
            }
        }
    }

    fn flush_dirty_ancestors(
        &mut self,
        start: ScopeId,
        dirty_scopes: &mut FxHashSet<ScopeId>,
        pending_imports: &PendingImportIndex,
    ) {
        if dirty_scopes.is_empty() {
            return;
        }
        let mut inline = [ScopeId::INVALID; 8];
        let mut inline_len = 0usize;
        let mut overflow = Vec::new();
        for scope in self.scope_tree.ancestors(start) {
            if dirty_scopes.contains(&scope.id) {
                if inline_len < inline.len() {
                    inline[inline_len] = scope.id;
                    inline_len += 1;
                } else {
                    overflow.push(scope.id);
                }
            }
        }
        for &id in &inline[..inline_len] {
            self.flush_dirty_glob_scope(id, dirty_scopes, pending_imports);
        }
        for id in overflow {
            self.flush_dirty_glob_scope(id, dirty_scopes, pending_imports);
        }
    }

    fn rebuild_dirty_globs(
        &mut self,
        dirty_scopes: &mut FxHashSet<ScopeId>,
        pending_imports: &PendingImportIndex,
    ) {
        if dirty_scopes.is_empty() {
            return;
        }
        let mut scope_ids: Vec<ScopeId> = dirty_scopes.drain().collect();
        scope_ids.sort_unstable();
        // Public glob re-exports (`pub use ...*;`) are forbidden, so glob
        // imports are strictly module-local and never chain across modules.
        // Only scopes in `dirty_scopes` need their local glob candidate tables
        // rebuilt from their direct glob sources.
        let mut additions = Vec::new();
        for &scope_id in &scope_ids {
            let Some(scope) = self.scope_tree.get(scope_id) else {
                continue;
            };
            for &(source, visibility) in &scope.items.glob_entries {
                debug_assert_ne!(
                    visibility,
                    crate::binding::Visibility::Public,
                    "public glob re-exports must be rejected before installation"
                );
                let Some(source_scope) = self.scope_tree.get(source) else {
                    continue;
                };
                for (&name, binding) in source_scope.items.declarations() {
                    if pending_imports.has_explicit(source, name)
                        || scope.items.get_local(name).is_some()
                    {
                        continue;
                    }
                    if !binding.accessible(&self.scope_tree, scope.id) {
                        continue;
                    }
                    let imported = binding.imported(scope.id, visibility);
                    additions.push((scope.id, name, imported));
                }
            }
        }
        for &scope_id in &scope_ids {
            if let Some(scope) = self.scope_tree.get_mut(scope_id) {
                scope.items.glob_candidates.clear();
            }
        }
        for (owner, name, binding) in additions {
            let candidates = self
                .scope_tree
                .get_mut(owner)
                .unwrap()
                .items
                .glob_candidates
                .entry(name)
                .or_default();
            if let Some(existing) = candidates
                .iter_mut()
                .find(|existing| existing.kind == binding.kind)
            {
                existing.merge_entry(&binding);
            } else {
                candidates.push(binding);
            }
        }
    }

    fn install_import(
        &mut self,
        owner: ScopeId,
        import: &ResolvedImport,
        visibility: crate::binding::Visibility,
        span: rustc_span::Span,
        pending: &PendingImportIndex,
        dirty_scopes: &mut FxHashSet<ScopeId>,
    ) -> ResolveResult<()> {
        if matches!(import, ResolvedImport::Glob(_)) {
            return Ok(());
        }
        let (source, mut names, _glob) = match import {
            ResolvedImport::Single(source, name) => (*source, vec![(*name, *name)], false),
            ResolvedImport::Alias {
                source_scope,
                original,
                alias,
            } => (*source_scope, vec![(*original, *alias)], false),
            ResolvedImport::Multi(source, names) => {
                (*source, names.iter().map(|&n| (n, n)).collect(), false)
            }
            ResolvedImport::Glob(source) => (
                *source,
                self.scope_tree
                    .get(*source)
                    .unwrap()
                    .items
                    .declarations()
                    .keys()
                    .map(|&n| (n, n))
                    .collect(),
                true,
            ),
        };
        self.flush_dirty_glob_scope(source, dirty_scopes, pending);
        names.sort_by(|a, b| a.1.as_str().cmp(b.1.as_str()));
        for (name, alias) in names {
            let binding = self.lookup_in_scope(name, source).ok_or_else(|| {
                let suggestion = self.suggest_import_segment(name.as_str(), source, owner, false);
                ResolveError::UnresolvedImportSegment {
                    segment: name.to_string(),
                    span,
                    suggestion,
                }
            })?;
            binding.check_access(&self.scope_tree, owner, name, span)?;
            if visibility == crate::binding::Visibility::Public
                && binding.vis != crate::binding::Visibility::Public
            {
                return Err(ResolveError::Inaccessible {
                    message: format!("`pub use` cannot re-export non-public item `{name}`"),
                    span,
                    help: Some(
                        "change the import to private `use` or mark the original declaration `pub`"
                            .into(),
                    ),
                });
            }
            let binding = binding.imported(owner, visibility);
            let scope = self.scope_tree.get_mut(owner).unwrap();
            if let Some(existing) = scope.items.get_direct(alias) {
                if existing.kind == binding.kind {
                    let mut merged = existing.clone();
                    merged.merge_entry(&binding);
                    scope.items.define_or_overwrites(alias, merged);
                    continue;
                }
                let first_span = scope
                    .items
                    .get_declaration_span(alias)
                    .unwrap_or(rustc_span::DUMMY_SP);
                return Err(ResolveError::DuplicateDefinition {
                    name: alias.to_string(),
                    first_span,
                    second_span: span,
                });
            }
            scope
                .items
                .define_with_span(alias, binding, span)
                .map_err(|_| ResolveError::InternalError("import insertion conflict".into()))?;
        }
        Ok(())
    }

    /// Try to resolve a single import directive.
    fn try_resolve_import(
        &mut self,
        import_idx: usize,
        pending: &PendingImportIndex,
        dirty_scopes: &mut FxHashSet<ScopeId>,
    ) -> Result<ResolvedImport, ImportAttemptError> {
        let starting_scope = self.unresolved_imports[import_idx].owner_scope;
        let anchor = self.unresolved_imports[import_idx].anchor;
        let origin_scope = self.unresolved_imports[import_idx]
            .origin_scope
            .unwrap_or(starting_scope);
        let span = self.unresolved_imports[import_idx].span;
        let is_empty_path = self.unresolved_imports[import_idx].path_segments.is_empty();

        // The final name of a bare import is also its first path component.
        // Resolve it lexically, rather than treating the current container as
        // an already selected member scope. Explicit anchors remain member-only.
        if anchor == PathAnchor::Local && is_empty_path {
            match &self.unresolved_imports[import_idx].kind {
                ImportKind::Single { name, .. } => {
                    let name = *name;
                    let source =
                        self.lexical_import_source(import_idx, name, pending, dirty_scopes)?;
                    return Ok(ResolvedImport::Single(source, name));
                }
                ImportKind::Alias {
                    original, alias, ..
                } => {
                    let (original, alias) = (*original, *alias);
                    let source_scope =
                        self.lexical_import_source(import_idx, original, pending, dirty_scopes)?;
                    return Ok(ResolvedImport::Alias {
                        source_scope,
                        original,
                        alias,
                    });
                }
                _ => {}
            }
        }

        let target_scope = self.resolve_path_segments(
            import_idx,
            anchor,
            origin_scope,
            starting_scope,
            span,
            pending,
            dirty_scopes,
        )?;

        match &self.unresolved_imports[import_idx].kind {
            ImportKind::Single { name, .. } => {
                let name = *name;
                self.verify_name_in_scope(name, target_scope, pending, dirty_scopes)?;
                Ok(ResolvedImport::Single(target_scope, name))
            }
            ImportKind::Glob { .. } => Ok(ResolvedImport::Glob(target_scope)),
            ImportKind::Multi { names, .. } => {
                let names = names.clone();
                for &name in &names {
                    self.verify_name_in_scope(name, target_scope, pending, dirty_scopes)?;
                }
                Ok(ResolvedImport::Multi(target_scope, names))
            }
            ImportKind::Alias {
                original, alias, ..
            } => {
                let (original, alias) = (*original, *alias);
                self.verify_name_in_scope(original, target_scope, pending, dirty_scopes)?;
                Ok(ResolvedImport::Alias {
                    source_scope: target_scope,
                    original,
                    alias,
                })
            }
        }
    }

    /// Check whether `start` itself or any direct local glob source of `start`
    /// still has an unresolved import that could supply `name`. Because public
    /// glob re-exports are banned, glob sources only contribute their own
    /// direct declarations and explicit imports (single hop, no glob chaining).
    fn import_sources_pending(
        &self,
        import_idx: usize,
        name: Symbol,
        start: ScopeId,
        pending: &PendingImportIndex,
    ) -> bool {
        let directive = &self.unresolved_imports[import_idx];
        let Some(start_scope) = self.scope_tree.get(start) else {
            return false;
        };
        if start_scope.items.get_local(name).is_some() {
            return false;
        }
        let has_pending_in = |scope_id: ScopeId, allow_glob: bool| {
            let explicit_match = pending
                .explicit_indices(scope_id, name)
                .iter()
                .any(|&index| {
                    if index == import_idx {
                        return false;
                    }
                    let other = &self.unresolved_imports[index];
                    if other.resolved {
                        return false;
                    }
                    let identical_source = other.owner_scope == directive.owner_scope
                        && other.anchor == PathAnchor::Local
                        && other.path_segments.is_empty()
                        && match other.kind {
                            ImportKind::Single { name: n, .. } => n == name,
                            ImportKind::Alias {
                                original, alias, ..
                            } => original == name && alias == name,
                            _ => false,
                        };
                    !identical_source
                });
            if explicit_match {
                return true;
            }
            allow_glob
                && pending
                    .glob_indices(scope_id)
                    .iter()
                    .any(|&index| index != import_idx && !self.unresolved_imports[index].resolved)
        };
        if has_pending_in(start, true) {
            return true;
        }
        start_scope
            .items
            .glob_entries
            .iter()
            .any(|&(source, _)| has_pending_in(source, false))
    }

    fn lexical_import_source(
        &mut self,
        import_idx: usize,
        name: Symbol,
        pending: &PendingImportIndex,
        dirty_scopes: &mut FxHashSet<ScopeId>,
    ) -> Result<ScopeId, ImportAttemptError> {
        let origin = self.unresolved_imports[import_idx]
            .origin_scope
            .unwrap_or(self.unresolved_imports[import_idx].owner_scope);
        let span = self.unresolved_imports[import_idx].span;
        self.flush_dirty_ancestors(origin, dirty_scopes, pending);
        let mut missed_globs: Vec<(ScopeId, ScopeId)> = Vec::new();
        for scope in self.scope_tree.ancestors(origin) {
            if scope.items.get_local(name).is_some() {
                for &(source, _) in &scope.items.glob_entries {
                    if !self.source_exports_name(source, name, scope.id) {
                        missed_globs.push((scope.id, source));
                    }
                }
                self.record_negative_export_deps(&missed_globs, name);
                return Ok(scope.id);
            }
            if self.import_sources_pending(import_idx, name, scope.id, pending) {
                return Err(ImportAttemptError::Pending);
            }
            if let Some(candidates) = scope.items.glob_candidates.get(&name) {
                if candidates.len() > 1 {
                    let candidates = self.ambiguous_glob_candidates(scope.id, name);
                    return Err(ImportAttemptError::Fatal(ResolveError::AmbiguousImport {
                        name: name.to_string(),
                        candidates,
                        span,
                    }));
                }
                if candidates.len() == 1 {
                    self.record_negative_export_deps(&missed_globs, name);
                    return Ok(scope.id);
                }
            }
            for &(source, _) in &scope.items.glob_entries {
                if !self.source_exports_name(source, name, scope.id) {
                    missed_globs.push((scope.id, source));
                }
            }
        }
        Err(ImportAttemptError::Pending)
    }

    fn source_exports_name(&self, source: ScopeId, name: Symbol, requester: ScopeId) -> bool {
        self.scope_tree
            .get(source)
            .and_then(|s| s.items.get_direct(name))
            .is_some_and(|b| b.accessible(&self.scope_tree, requester))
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

    /// Walk a path anchor + name segments to find the target scope.
    #[allow(clippy::too_many_arguments)]
    fn resolve_path_segments(
        &mut self,
        import_idx: usize,
        anchor: PathAnchor,
        scope_id: ScopeId,
        starting_requester: ScopeId,
        span: rustc_span::Span,
        pending: &PendingImportIndex,
        dirty_scopes: &mut FxHashSet<ScopeId>,
    ) -> Result<ScopeId, ImportAttemptError> {
        // Apply anchor first.
        let mut scope_id = match anchor {
            PathAnchor::Local => scope_id,
            PathAnchor::Super(n) => {
                let mut sid = scope_id;
                for _ in 0..n {
                    let scope = self
                        .scope_tree
                        .get(sid)
                        .ok_or(ImportAttemptError::Pending)?;
                    if matches!(scope.kind, ScopeKind::Package | ScopeKind::Root) {
                        return Err(ImportAttemptError::Fatal(ResolveError::ModuleNotFound {
                            message: "super path escapes package root".into(),
                            span,
                        }));
                    }
                    sid = scope.parent.ok_or(ImportAttemptError::Pending)?;
                }
                sid
            }
        };

        let seg_len = self.unresolved_imports[import_idx].path_segments.len();
        let is_glob = matches!(
            self.unresolved_imports[import_idx].kind,
            ImportKind::Glob { .. }
        );

        // Walk name segments.
        for index in 0..seg_len {
            let name = self.unresolved_imports[import_idx].path_segments[index];
            let walk_ancestors = index == 0 && anchor == PathAnchor::Local;
            let binding = (if walk_ancestors {
                if is_glob {
                    // Glob edges must be installed before their exported name
                    // sets can be computed; do not wait on those sets here.
                    self.flush_dirty_ancestors(scope_id, dirty_scopes, pending);
                    let mut selected = None;
                    for scope in self.scope_tree.ancestors(scope_id) {
                        if scope.items.ambiguous_glob(name) {
                            let candidates = self.ambiguous_glob_candidates(scope.id, name);
                            return Err(ImportAttemptError::Fatal(ResolveError::AmbiguousImport {
                                name: name.to_string(),
                                candidates,
                                span,
                            }));
                        }
                        if let Some(binding) = self.lookup_in_scope(name, scope.id) {
                            selected = Some(binding);
                            break;
                        }
                    }
                    selected
                } else {
                    let source =
                        self.lexical_import_source(import_idx, name, pending, dirty_scopes)?;
                    self.lookup_in_scope(name, source)
                }
            } else {
                self.flush_dirty_glob_scope(scope_id, dirty_scopes, pending);
                self.lookup_in_scope(name, scope_id)
            })
            .ok_or(ImportAttemptError::Pending)?;

            binding
                .check_access(&self.scope_tree, starting_requester, name, span)
                .map_err(ImportAttemptError::Fatal)?;
            match binding.kind {
                BindingKind::Definition(def_id, _) => {
                    // Follow the DefId to its owning scope.
                    scope_id = self
                        .find_scope_for_def(def_id)
                        .ok_or(ImportAttemptError::Pending)?;
                }
                _ => {}
            }
        }

        Ok(scope_id)
    }

    fn ambiguous_glob_candidates(&self, scope_id: ScopeId, name: Symbol) -> Vec<String> {
        let mut out: Vec<String> = self
            .scope_tree
            .get(scope_id)
            .and_then(|s| s.items.glob_candidates.get(&name))
            .into_iter()
            .flatten()
            .filter_map(|binding| match binding.kind {
                BindingKind::Definition(id, owner_scope) => {
                    let mut path: Vec<String> = self
                        .scope_tree
                        .ancestors(owner_scope)
                        .filter_map(|s| s.name.map(|n| n.as_str().to_string()))
                        .collect();
                    path.reverse();
                    let item_name = self
                        .def_names
                        .iter()
                        .find_map(|(d, s)| (*d == id).then_some(s.as_str()))
                        .unwrap_or(name.as_str());
                    path.push(item_name.to_string());
                    Some(path.join("."))
                }
                _ => None,
            })
            .collect();
        out.sort();
        out.dedup();
        out
    }

    fn suggest_import_segment(
        &self,
        target: &str,
        scope_id: ScopeId,
        requester: ScopeId,
        walk_ancestors: bool,
    ) -> Option<String> {
        let mut names: Vec<Symbol> = Vec::new();
        let collect = |scope: &crate::scope::Scope, out: &mut Vec<Symbol>| {
            for (&sym, binding) in scope.items.declarations() {
                if binding.accessible(&self.scope_tree, requester) {
                    out.push(sym);
                }
            }
            for (&sym, candidates) in &scope.items.glob_candidates {
                if candidates.len() == 1 && candidates[0].accessible(&self.scope_tree, requester) {
                    out.push(sym);
                }
            }
        };
        if walk_ancestors {
            for scope in self.scope_tree.ancestors(scope_id) {
                collect(scope, &mut names);
            }
        } else if let Some(scope) = self.scope_tree.get(scope_id) {
            collect(scope, &mut names);
        }
        crate::error::find_best_suggestion(target, names.iter().map(|s| s.as_str()))
    }

    /// Look up a name in a scope (direct declarations + imports).
    fn lookup_in_scope(&self, name: Symbol, scope_id: ScopeId) -> Option<Binding> {
        let scope = self.scope_tree.get(scope_id)?;

        if let Some(b) = scope.items.get_local(name) {
            return Some(b.clone());
        }

        scope.items.unique_glob(name).cloned()
    }

    /// Verify that a name exists in a scope.
    fn verify_name_in_scope(
        &mut self,
        name: Symbol,
        scope_id: ScopeId,
        pending: &PendingImportIndex,
        dirty_scopes: &mut FxHashSet<ScopeId>,
    ) -> Result<(), ImportAttemptError> {
        self.flush_dirty_glob_scope(scope_id, dirty_scopes, pending);
        if !pending.has_explicit(scope_id, name) && self.lookup_in_scope(name, scope_id).is_some() {
            return Ok(());
        }
        Err(ImportAttemptError::Pending)
    }

    /// Find the ScopeId that a DefId owns.
    #[inline]
    fn find_scope_for_def(&self, def_id: DefId) -> Option<ScopeId> {
        self.def_to_scope.get(&def_id).copied()
    }

    fn resolve_where_uses_since(&mut self, start_scope_id: u32) {
        let mut where_template_scopes: FxHashMap<DefId, ScopeId> = FxHashMap::default();
        let mut templates_to_resolve: Vec<ScopeId> = Vec::new();
        let mut hosts_to_resolve: Vec<ScopeId> = Vec::new();
        for scope in self.scope_tree.iter() {
            if scope.kind == ScopeKind::WhereTemplate {
                where_template_scopes.insert(scope.owner_def, scope.id);
                if scope.id.raw() >= start_scope_id && scope.where_template_exports.is_none() {
                    templates_to_resolve.push(scope.id);
                }
            } else if scope.id.raw() >= start_scope_id && !scope.pending_where_uses.is_empty() {
                hosts_to_resolve.push(scope.id);
            }
        }

        let mut visiting: Vec<ScopeId> = Vec::new();
        for tmpl_scope in templates_to_resolve {
            self.resolve_where_template_scope(tmpl_scope, &where_template_scopes, &mut visiting);
        }
        for host_scope in hosts_to_resolve {
            self.resolve_host_where_uses(host_scope, &where_template_scopes);
        }
    }

    fn lookup_binding_in_scope_direct(
        &self,
        scope_id: ScopeId,
        name: Symbol,
        requester: ScopeId,
        span: rustc_span::Span,
    ) -> ResolveResult<Option<Binding>> {
        let Some(scope) = self.scope_tree.get(scope_id) else {
            return Ok(None);
        };
        if let Some(b) = scope.items.get_local(name) {
            b.check_access(&self.scope_tree, requester, name, span)?;
            return Ok(Some(b.clone()));
        }
        if let Some(cands) = scope.items.glob_candidates.get(&name) {
            if cands.len() == 1 {
                cands[0].check_access(&self.scope_tree, requester, name, span)?;
                return Ok(Some(cands[0].clone()));
            } else if cands.len() > 1 {
                return Err(ResolveError::InvalidNodeType {
                    message: format!("ambiguous `where use` target `{name}`"),
                    span,
                });
            }
        }
        Ok(None)
    }

    fn resolve_where_use_target(
        &self,
        owner_scope: ScopeId,
        anchor: PathAnchor,
        segments: &[Symbol],
        span: rustc_span::Span,
    ) -> ResolveResult<Binding> {
        if segments.is_empty() {
            return Err(ResolveError::InvalidNodeType {
                message: "empty `where use` path".into(),
                span,
            });
        }
        let requester = self
            .scope_tree
            .get(owner_scope)
            .and_then(|s| s.parent)
            .unwrap_or(owner_scope);
        let mut current_binding = match anchor {
            PathAnchor::Super(depth) => {
                let mut cur = self
                    .scope_tree
                    .enclosing_module(requester)
                    .unwrap_or(requester);
                for _ in 0..depth {
                    let parent = self
                        .scope_tree
                        .get(cur)
                        .and_then(|s| s.parent)
                        .and_then(|p| self.scope_tree.enclosing_module(p))
                        .ok_or_else(|| ResolveError::UnresolvedImportSegment {
                            segment: segments[0].to_string(),
                            span,
                            suggestion: None,
                        })?;
                    cur = parent;
                }
                self.lookup_binding_in_scope_direct(cur, segments[0], requester, span)?
                    .ok_or_else(|| ResolveError::UnresolvedImportSegment {
                        segment: segments[0].to_string(),
                        span,
                        suggestion: None,
                    })?
            }
            PathAnchor::Local => {
                let mut found = None;
                for anc in self.scope_tree.ancestors(requester) {
                    if let Some(b) =
                        self.lookup_binding_in_scope_direct(anc.id, segments[0], requester, span)?
                    {
                        found = Some(b);
                        break;
                    }
                }
                found.ok_or_else(|| ResolveError::UnresolvedImportSegment {
                    segment: segments[0].to_string(),
                    span,
                    suggestion: None,
                })?
            }
        };

        for &seg in &segments[1..] {
            let BindingKind::Definition(container_def, _) = current_binding.kind else {
                return Err(ResolveError::UnresolvedImportSegment {
                    segment: seg.to_string(),
                    span,
                    suggestion: None,
                });
            };
            let container_scope = self.find_scope_for_def(container_def).ok_or_else(|| {
                ResolveError::UnresolvedImportSegment {
                    segment: seg.to_string(),
                    span,
                    suggestion: None,
                }
            })?;
            current_binding = self
                .lookup_binding_in_scope_direct(container_scope, seg, requester, span)?
                .ok_or_else(|| ResolveError::UnresolvedImportSegment {
                    segment: seg.to_string(),
                    span,
                    suggestion: None,
                })?;
        }
        Ok(current_binding)
    }

    fn apply_where_use_into_scope(
        &mut self,
        owner_scope: ScopeId,
        pending: &crate::scope::PendingWhereUse,
        target_def: DefId,
        target_exports: &[crate::scope::WhereTemplateExport],
        seen_names: &mut FxHashSet<Symbol>,
    ) -> Vec<crate::scope::WhereTemplateExport> {
        let path_display = pending
            .path_segments
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join(".");
        // 1. Validate renaming map: no repeated source keys, every source key exists in target_exports.
        let mut rename_map: FxHashMap<Symbol, (Symbol, rustc_span::Span)> = FxHashMap::default();
        for &(from, to, rspan) in &pending.renames {
            if rename_map.contains_key(&from) {
                self.errors.push(ResolveError::InvalidNodeType {
                    message: format!(
                        "duplicate renaming source `{from}` in `where use {path_display}`"
                    ),
                    span: rspan,
                });
                continue;
            }
            if !target_exports.iter().any(|e| e.name == from) {
                self.errors.push(ResolveError::InvalidNodeType {
                    message: format!(
                        "unknown clause `{from}` in `as {{ ... }}` renaming for `where use {path_display}`"
                    ),
                    span: rspan,
                });
                continue;
            }
            rename_map.insert(from, (to, rspan));
        }

        // 2. Apply renaming simultaneously, checking duplicate final names & host scope collisions.
        let mut introduced = Vec::with_capacity(target_exports.len());
        let mut exported_out = Vec::with_capacity(target_exports.len());
        let mut local_final_names: FxHashSet<Symbol> = FxHashSet::default();
        for exp in target_exports {
            let (final_name, rename_span) = rename_map
                .get(&exp.name)
                .copied()
                .unwrap_or((exp.name, pending.span));
            let is_fixed = exp.is_fixed || pending.has_explicit_args;
            if !local_final_names.insert(final_name) {
                self.errors.push(ResolveError::InvalidNodeType {
                    message: format!(
                        "duplicate final clause name `{final_name}` produced by renaming `where use {path_display}`"
                    ),
                    span: rename_span,
                });
                continue;
            }
            if !seen_names.insert(final_name) {
                self.errors.push(ResolveError::InvalidNodeType {
                    message: format!(
                        "clause `{final_name}` introduced by `where use {path_display}` collides with an existing clause in the same scope"
                    ),
                    span: rename_span,
                });
                continue;
            }
            let fresh_def = self.def_gen.next();
            self.def_names.push((fresh_def, final_name));
            let binding = Binding {
                entry: None,
                kind: BindingKind::ClauseParam(fresh_def, pending.site),
                vis: crate::binding::Visibility::Private,
            };
            if let Some(scope) = self.scope_tree.get_mut(owner_scope) {
                scope.items.add_clause(final_name, binding);
            }
            introduced.push((exp.name, final_name, fresh_def, is_fixed));
            exported_out.push(crate::scope::WhereTemplateExport {
                name: final_name,
                span: rename_span,
                is_fixed,
            });
        }
        if let Some(scope) = self.scope_tree.get_mut(owner_scope) {
            scope
                .resolved_where_uses
                .push(crate::scope::ResolvedWhereUse {
                    site: pending.site,
                    target_def,
                    introduced,
                });
        }
        exported_out
    }

    fn resolve_where_template_scope(
        &mut self,
        scope_id: ScopeId,
        where_template_scopes: &FxHashMap<DefId, ScopeId>,
        visiting: &mut Vec<ScopeId>,
    ) -> Vec<crate::scope::WhereTemplateExport> {
        if let Some(exports) = self
            .scope_tree
            .get(scope_id)
            .and_then(|s| s.where_template_exports.clone())
        {
            return exports;
        }
        visiting.push(scope_id);

        let (pending_uses, clause_order) = {
            let Some(scope) = self.scope_tree.get_mut(scope_id) else {
                visiting.pop();
                return Vec::new();
            };
            (
                std::mem::take(&mut scope.pending_where_uses),
                std::mem::take(&mut scope.where_clause_order),
            )
        };

        let mut seen_names: FxHashSet<Symbol> = FxHashSet::default();
        // Pre-seed direct clause names so collisions between direct clauses and uses are detected cleanly.
        for slot in &clause_order {
            if let crate::scope::WhereClauseSlot::Direct { name, .. } = slot {
                seen_names.insert(*name);
            }
        }

        let mut exports: Vec<crate::scope::WhereTemplateExport> = Vec::new();
        for slot in clause_order {
            match slot {
                crate::scope::WhereClauseSlot::Direct { name, span, .. } => {
                    exports.push(crate::scope::WhereTemplateExport {
                        name,
                        span,
                        is_fixed: false,
                    });
                }
                crate::scope::WhereClauseSlot::Use(idx) => {
                    let pending = &pending_uses[idx];
                    let path_display = pending
                        .path_segments
                        .iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(".");
                    let binding = match self.resolve_where_use_target(
                        scope_id,
                        pending.anchor,
                        &pending.path_segments,
                        pending.span,
                    ) {
                        Ok(b) => b,
                        Err(err) => {
                            self.errors.push(err);
                            continue;
                        }
                    };
                    let BindingKind::Definition(target_def, _) = binding.kind else {
                        self.errors.push(ResolveError::InvalidNodeType {
                            message: format!(
                                "`where use` requires a `template where` declaration; `{path_display}` is not a `template where`"
                            ),
                            span: pending.span,
                        });
                        continue;
                    };
                    let Some(&target_scope) = where_template_scopes.get(&target_def) else {
                        self.errors.push(ResolveError::InvalidNodeType {
                            message: format!(
                                "`where use` requires a `template where` declaration; `{path_display}` is not a `template where`"
                            ),
                            span: pending.span,
                        });
                        continue;
                    };
                    if visiting.contains(&target_scope) {
                        self.errors.push(ResolveError::InvalidNodeType {
                            message: format!(
                                "cyclic `template where` expansion involving `{path_display}`"
                            ),
                            span: pending.span,
                        });
                        continue;
                    }
                    let target_exports = self.resolve_where_template_scope(
                        target_scope,
                        where_template_scopes,
                        visiting,
                    );
                    let added = self.apply_where_use_into_scope(
                        scope_id,
                        pending,
                        target_def,
                        &target_exports,
                        &mut seen_names,
                    );
                    exports.extend(added);
                }
            }
        }

        visiting.pop();
        if let Some(scope) = self.scope_tree.get_mut(scope_id) {
            scope.where_template_exports = Some(exports.clone());
        }
        exports
    }

    fn resolve_host_where_uses(
        &mut self,
        scope_id: ScopeId,
        where_template_scopes: &FxHashMap<DefId, ScopeId>,
    ) {
        let (pending_uses, clause_order) = {
            let Some(scope) = self.scope_tree.get_mut(scope_id) else {
                return;
            };
            (
                std::mem::take(&mut scope.pending_where_uses),
                std::mem::take(&mut scope.where_clause_order),
            )
        };
        let mut seen_names: FxHashSet<Symbol> = FxHashSet::default();
        for slot in &clause_order {
            if let crate::scope::WhereClauseSlot::Direct { name, .. } = slot {
                seen_names.insert(*name);
            }
        }
        for slot in clause_order {
            let crate::scope::WhereClauseSlot::Use(idx) = slot else {
                continue;
            };
            let pending = &pending_uses[idx];
            let path_display = pending
                .path_segments
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(".");
            let binding = match self.resolve_where_use_target(
                scope_id,
                pending.anchor,
                &pending.path_segments,
                pending.span,
            ) {
                Ok(b) => b,
                Err(err) => {
                    self.errors.push(err);
                    continue;
                }
            };
            let BindingKind::Definition(target_def, _) = binding.kind else {
                self.errors.push(ResolveError::InvalidNodeType {
                    message: format!(
                        "`where use` requires a `template where` declaration; `{path_display}` is not a `template where`"
                    ),
                    span: pending.span,
                });
                continue;
            };
            let Some(&target_scope) = where_template_scopes.get(&target_def) else {
                self.errors.push(ResolveError::InvalidNodeType {
                    message: format!(
                        "`where use` requires a `template where` declaration; `{path_display}` is not a `template where`"
                    ),
                    span: pending.span,
                });
                continue;
            };
            let target_exports = self
                .scope_tree
                .get(target_scope)
                .and_then(|s| s.where_template_exports.clone())
                .unwrap_or_default();
            self.apply_where_use_into_scope(
                scope_id,
                pending,
                target_def,
                &target_exports,
                &mut seen_names,
            );
        }
    }
}

enum ImportAttemptError {
    Pending,
    Fatal(ResolveError),
}

struct PendingImportIndex {
    explicit: FxHashMap<(ScopeId, Symbol), Vec<usize>>,
    globs: FxHashMap<ScopeId, Vec<usize>>,
}

impl PendingImportIndex {
    fn new(imports: &[ImportDirective]) -> Self {
        let mut explicit: FxHashMap<(ScopeId, Symbol), Vec<usize>> = FxHashMap::default();
        let mut globs: FxHashMap<ScopeId, Vec<usize>> = FxHashMap::default();
        for (idx, directive) in imports.iter().enumerate() {
            if directive.resolved {
                continue;
            }
            match &directive.kind {
                ImportKind::Single { name, .. } => {
                    explicit
                        .entry((directive.owner_scope, *name))
                        .or_default()
                        .push(idx);
                }
                ImportKind::Alias { alias, .. } => {
                    explicit
                        .entry((directive.owner_scope, *alias))
                        .or_default()
                        .push(idx);
                }
                ImportKind::Multi { names, .. } => {
                    for &name in names {
                        explicit
                            .entry((directive.owner_scope, name))
                            .or_default()
                            .push(idx);
                    }
                }
                ImportKind::Glob { .. } => {
                    globs.entry(directive.owner_scope).or_default().push(idx);
                }
            }
        }
        Self { explicit, globs }
    }

    fn remove(&mut self, idx: usize, directive: &ImportDirective) {
        let remove_explicit =
            |map: &mut FxHashMap<(ScopeId, Symbol), Vec<usize>>, owner: ScopeId, name: Symbol| {
                if let Some(indices) = map.get_mut(&(owner, name)) {
                    indices.retain(|&i| i != idx);
                    if indices.is_empty() {
                        map.remove(&(owner, name));
                    }
                }
            };
        match &directive.kind {
            ImportKind::Single { name, .. } => {
                remove_explicit(&mut self.explicit, directive.owner_scope, *name);
            }
            ImportKind::Alias { alias, .. } => {
                remove_explicit(&mut self.explicit, directive.owner_scope, *alias);
            }
            ImportKind::Multi { names, .. } => {
                for &name in names {
                    remove_explicit(&mut self.explicit, directive.owner_scope, name);
                }
            }
            ImportKind::Glob { .. } => {
                if let Some(indices) = self.globs.get_mut(&directive.owner_scope) {
                    indices.retain(|&i| i != idx);
                    if indices.is_empty() {
                        self.globs.remove(&directive.owner_scope);
                    }
                }
            }
        }
    }

    fn has_explicit(&self, scope: ScopeId, name: Symbol) -> bool {
        self.explicit.contains_key(&(scope, name))
    }

    fn explicit_indices(&self, scope: ScopeId, name: Symbol) -> &[usize] {
        self.explicit.get(&(scope, name)).map_or(&[], Vec::as_slice)
    }

    fn glob_indices(&self, scope: ScopeId) -> &[usize] {
        self.globs.get(&scope).map_or(&[], Vec::as_slice)
    }
}

impl ModuleTree {
    /// Sharded per-`(ScopeId, Symbol)` export slots and isolated `ExportedTraits(Module)`.
    pub fn export_slots(&self) -> &ExportSlotTable {
        if !self.scope_tree.export_slots.slots.is_empty() {
            &self.scope_tree.export_slots
        } else {
            self.scope_tree
                .export_slots_cache
                .get_or_init(|| ExportSlotTable::from_scope_tree(&self.scope_tree, &self.def_names))
        }
    }

    /// Negative export dependencies recorded during module import resolution.
    pub fn negative_export_deps(&self) -> &BTreeMap<ScopeId, BTreeSet<NegativeExportDep>> {
        &self.scope_tree.negative_export_deps
    }

    /// Dump the scope tree as an S-expression string (for debugging).
    pub fn dump_scope_tree(&self) -> String {
        let roots: Vec<_> = self
            .scope_tree
            .iter()
            .filter(|s| s.parent.is_none())
            .map(|s| s.id)
            .collect();
        let mut out = String::new();
        if roots.len() != 1 {
            out.push_str("(scope-forest\n");
        }
        for root in &roots {
            self.dump_scope_recursive(&mut out, *root, usize::from(roots.len() != 1));
        }
        if roots.len() != 1 {
            out.push_str(")\n");
        }
        out
    }

    fn dump_scope_recursive(&self, out: &mut String, scope_id: ScopeId, indent: usize) {
        use std::fmt::Write;
        let Some(scope) = self.scope_tree.get(scope_id) else {
            return;
        };
        let pad = " ".repeat(indent);
        writeln!(
            out,
            "{pad}(scope (kind {:?}) (name {}) (id {})",
            scope.kind,
            dump_string(scope.name.as_deref().unwrap_or("<anon>")),
            scope.id.raw()
        )
        .unwrap();
        if let Some(site) = scope.block_site {
            writeln!(
                out,
                "{pad} (source-block (file {}) (node {}))",
                site.file.raw(),
                site.node
            )
            .unwrap();
        }
        let mut declarations: Vec<_> = scope.items.declarations().iter().collect();
        declarations.sort_by_key(|(name, _)| name.to_string());
        for (name, binding) in declarations {
            writeln!(
                out,
                "{pad} (binding (name {}) (visibility {:?}) {})",
                dump_string(name.as_str()),
                binding.vis,
                dump_binding(binding.kind)
            )
            .unwrap();
        }
        for clause in scope.items.clauses() {
            writeln!(
                out,
                "{pad} (clause (name {}) {})",
                dump_string(clause.name.as_str()),
                dump_binding(clause.binding.kind)
            )
            .unwrap();
        }
        for (tag, imports) in [
            ("import", scope.items.imports()),
            ("reexport", scope.items.reexports()),
        ] {
            for import in imports {
                let value = match import {
                    ResolvedImport::Glob(scope) => format!("(glob (scope {}))", scope.raw()),
                    ResolvedImport::Single(scope, name) => format!(
                        "(single (scope {}) (name {}))",
                        scope.raw(),
                        dump_string(name.as_str())
                    ),
                    ResolvedImport::Multi(scope, names) => format!(
                        "(multi (scope {}) (names {}))",
                        scope.raw(),
                        names
                            .iter()
                            .map(|n| dump_string(n.as_str()))
                            .collect::<Vec<_>>()
                            .join(" ")
                    ),
                    ResolvedImport::Alias {
                        source_scope,
                        original,
                        alias,
                    } => format!(
                        "(alias (scope {}) (original {}) (name {}))",
                        source_scope.raw(),
                        dump_string(original.as_str()),
                        dump_string(alias.as_str())
                    ),
                };
                writeln!(out, "{pad} ({tag} {value})").unwrap();
            }
        }
        for child in &scope.children {
            self.dump_scope_recursive(out, *child, indent + 2);
        }
        writeln!(out, "{pad})").unwrap();
    }
}

/// A package's direct dependency name, independent of the provider's own name.
#[derive(Clone, Debug)]
pub struct DependencyEdge {
    pub requester: u32,
    pub alias: String,
    pub provider: u32,
}

/// Resolver output for explicitly supplied packages. File offsets identify AST
/// references across independent VFS arrays; source paths remain package-local.
pub struct PackageSetTree {
    pub tree: ModuleTree,
    pub file_offsets: HashMap<u32, u32>,
    pub package_scopes: HashMap<u32, ScopeId>,
}

/// Validate explicit graph inputs without reading source files or creating scopes.
/// Package ids here are resolution ids, not stable semantic identities.
pub fn validate_package_dependencies(
    packages: impl IntoIterator<Item = u32>,
    dependencies: &[DependencyEdge],
    builtin: Option<u32>,
) -> ResolveResult<()> {
    let invalid = ResolveError::InvalidPackageGraph;
    let mut ids = std::collections::HashSet::new();
    for id in packages {
        if !ids.insert(id) {
            return Err(invalid(format!(
                "duplicate source package resolution id {id}"
            )));
        }
    }
    if let Some(builtin) = builtin {
        if !ids.contains(&builtin) {
            return Err(invalid(format!("builtin package {builtin} is absent")));
        }
    }
    let mut aliases = std::collections::HashMap::new();
    for edge in dependencies {
        let context = || {
            format!(
                "dependency from package {} via alias {:?} to package {}",
                edge.requester, edge.alias, edge.provider
            )
        };
        if !ids.contains(&edge.requester) {
            return Err(invalid(format!(
                "{}: requester package {} is absent",
                context(),
                edge.requester
            )));
        }
        if !ids.contains(&edge.provider) {
            return Err(invalid(format!(
                "{}: provider package {} is absent",
                context(),
                edge.provider
            )));
        }
        if edge.alias.is_empty() {
            return Err(invalid(format!("{}: dependency alias is empty", context())));
        }
        if let Some(previous) = aliases.insert((edge.requester, &edge.alias), edge.provider) {
            return Err(invalid(format!(
                "{}: duplicate dependency alias, already bound to package {previous}",
                context()
            )));
        }
        if edge.requester == edge.provider {
            return Err(invalid(format!(
                "{}: a package cannot declare itself as a dependency",
                context()
            )));
        }
        if let Some(builtin) = builtin {
            if edge.requester != builtin && edge.alias == "builtin" && edge.provider != builtin {
                return Err(invalid(format!(
                    "{}: builtin dependency alias must refer to package {builtin}",
                    context()
                )));
            }
        }
    }
    Ok(())
}

pub fn build_package_set(
    source_map: &SourceMap,
    diag_ctx: &DiagnosticContext<'_>,
    packages: &mut [(u32, &mut vfs::Vfs)],
    dependencies: &[DependencyEdge],
) -> ResolveResult<PackageSetTree> {
    build_package_set_with_builtin(source_map, diag_ctx, packages, dependencies, None)
}

/// Select the builtin package by identity. Its prelude is an ordinary package-
/// visible glob entry in every other package, never an implicit public export.
pub fn build_package_set_with_builtin(
    source_map: &SourceMap,
    diag_ctx: &DiagnosticContext<'_>,
    packages: &mut [(u32, &mut vfs::Vfs)],
    dependencies: &[DependencyEdge],
    builtin: Option<u32>,
) -> ResolveResult<PackageSetTree> {
    let preludes: Vec<_> = builtin.into_iter().collect();
    build_package_set_with_preludes(
        source_map,
        diag_ctx,
        packages,
        dependencies,
        builtin,
        &preludes,
    )
}

/// Prelude providers are explicit package identities, never inferred from names.
/// Each provider contributes an ordinary non-public glob to every other package.
pub fn build_package_set_with_preludes(
    source_map: &SourceMap,
    diag_ctx: &DiagnosticContext<'_>,
    packages: &mut [(u32, &mut vfs::Vfs)],
    dependencies: &[DependencyEdge],
    builtin: Option<u32>,
    preludes: &[u32],
) -> ResolveResult<PackageSetTree> {
    use crate::binding::Visibility;
    let invalid = |message: &str| ResolveError::InternalError(message.into());
    validate_package_dependencies(packages.iter().map(|(id, _)| *id), dependencies, builtin)?;
    let mut seen = std::collections::HashSet::new();
    for provider in preludes {
        if !packages.iter().any(|(id, _)| id == provider) {
            return Err(ResolveError::InvalidPackageGraph(format!(
                "prelude provider {provider} is absent"
            )));
        }
        if !seen.insert(*provider) {
            return Err(ResolveError::InvalidPackageGraph(format!(
                "duplicate prelude provider {provider}"
            )));
        }
    }
    let mut effective_dependencies = dependencies.to_vec();
    if let Some(builtin) = builtin {
        for (requester, _) in packages.iter() {
            if *requester != builtin
                && !dependencies
                    .iter()
                    .any(|edge| edge.requester == *requester && edge.alias == "builtin")
            {
                effective_dependencies.push(DependencyEdge {
                    requester: *requester,
                    alias: "builtin".into(),
                    provider: builtin,
                });
            }
        }
    }
    let dependencies = &effective_dependencies;
    let mut builder = ModuleBuilder::new(source_map, diag_ctx);
    let mut roots = HashMap::new();
    let mut package_scopes = HashMap::new();
    let mut file_offsets = HashMap::new();
    let mut file_offset = 0u32;
    for (identity, vfs) in packages.iter_mut() {
        builder.def_gen.set_package(*identity);
        let root = builder.scope_gen.next();
        let root_def = builder.def_gen.next();
        builder.scope_tree.add_scope(Scope::new(
            root,
            ScopeKind::Root,
            None,
            None,
            root_def,
            false,
        ));
        roots.insert(*identity, root);
        file_offsets.insert(*identity, file_offset);
        let count =
            u32::try_from(vfs.files().count()).map_err(|_| invalid("too many source files"))?;
        let next_offset = file_offset
            .checked_add(count)
            .filter(|n| *n < u32::MAX)
            .ok_or_else(|| invalid("combined file identity space exhausted"))?;
        let mut scanner = VfsScanner::new(
            source_map,
            diag_ctx,
            vfs,
            &mut builder.scope_tree,
            &mut builder.def_gen,
            &mut builder.scope_gen,
        );
        scanner.file_offset = file_offset;
        if let Err(error) = scanner.scan_package(root) {
            builder.errors.push(error);
        }
        let (imports, impls, names, files) = scanner.into_results();
        builder.unresolved_imports.extend(imports);
        builder.impls.extend(impls);
        builder.def_names.extend(names);
        builder.file_scopes.extend(
            files
                .into_iter()
                .map(|(file, scope)| (vfs::FileId::from_raw(file.raw() + file_offset), scope)),
        );
        let scope = builder
            .scope_tree
            .get(root)
            .and_then(|r| {
                r.children.iter().copied().find(|&cid| {
                    builder
                        .scope_tree
                        .get(cid)
                        .is_some_and(|s| s.kind == ScopeKind::Package)
                })
            })
            .ok_or_else(|| invalid("package scan did not create a scope"))?;
        package_scopes.insert(*identity, scope);
        file_offset = next_offset;
    }
    for dependency in dependencies {
        let root = roots[&dependency.requester];
        let provider_scope = package_scopes[&dependency.provider];
        let provider = builder.scope_tree.get(provider_scope).unwrap();
        let binding = Binding {
            kind: BindingKind::Definition(provider.owner_def, provider.parent.unwrap()),
            vis: Visibility::Public,
            entry: None,
        };
        builder
            .scope_tree
            .get_mut(root)
            .unwrap()
            .items
            .define(Symbol::intern(&dependency.alias), binding)
            .map_err(|_| ResolveError::InvalidPackageGraph(format!("dependency from package {} via alias {:?} to package {} conflicts with a package name", dependency.requester, dependency.alias, dependency.provider)))?;
    }
    for provider in preludes {
        for (identity, _) in packages.iter() {
            if identity == provider {
                continue;
            }
            let mut import = ImportDirective::new(
                package_scopes[identity],
                PathAnchor::Local,
                ImportKind::Glob { source_scope: None },
                vec![Symbol::intern("prelude")],
                rustc_span::DUMMY_SP,
                0,
                vfs::FileId::INVALID,
                Visibility::Package,
            );
            import.origin_scope = Some(package_scopes[provider]);
            builder.unresolved_imports.push(import);
        }
    }
    Ok(PackageSetTree {
        tree: builder.finish(),
        file_offsets,
        package_scopes,
    })
}

/// Persisted prefix of a resolved upward-closed upstream package set.
///
/// Extending a [`PackageSetBase`] with downstream packages via
/// [`extend_package_set_with_downstream`] produces a [`PackageSetTree`] with
/// bit-for-bit identical [`ScopeId`], [`DefId`], file offset, and binding
/// assignments as running [`build_package_set_with_preludes`] from scratch.
#[derive(Clone)]
pub struct PackageSetBase {
    pub tree: ModuleTree,
    pub roots: HashMap<u32, ScopeId>,
    pub package_scopes: HashMap<u32, ScopeId>,
    pub file_offsets: HashMap<u32, u32>,
    pub next_file_offset: u32,
    pub next_scope_id: u32,
    pub upstream_ids: Vec<u32>,
    pub source_end_pos: u32,
}

/// Build the resolved prefix for an upward-closed set of upstream packages.
pub fn build_package_set_base(
    source_map: &SourceMap,
    diag_ctx: &DiagnosticContext<'_>,
    upstream_packages: &mut [(u32, &mut vfs::Vfs)],
    upstream_dependencies: &[DependencyEdge],
    builtin: Option<u32>,
    upstream_preludes: &[u32],
    source_end_pos: u32,
) -> ResolveResult<PackageSetBase> {
    use crate::binding::Visibility;
    let invalid = |message: &str| ResolveError::InternalError(message.into());
    validate_package_dependencies(
        upstream_packages.iter().map(|(id, _)| *id),
        upstream_dependencies,
        builtin,
    )?;
    let mut seen = std::collections::HashSet::new();
    for provider in upstream_preludes {
        if !upstream_packages.iter().any(|(id, _)| id == provider) {
            return Err(ResolveError::InvalidPackageGraph(format!(
                "prelude provider {provider} is absent"
            )));
        }
        if !seen.insert(*provider) {
            return Err(ResolveError::InvalidPackageGraph(format!(
                "duplicate prelude provider {provider}"
            )));
        }
    }
    let mut effective_dependencies = upstream_dependencies.to_vec();
    if let Some(builtin) = builtin {
        for (requester, _) in upstream_packages.iter() {
            if *requester != builtin
                && !upstream_dependencies
                    .iter()
                    .any(|edge| edge.requester == *requester && edge.alias == "builtin")
            {
                effective_dependencies.push(DependencyEdge {
                    requester: *requester,
                    alias: "builtin".into(),
                    provider: builtin,
                });
            }
        }
    }
    let mut builder = ModuleBuilder::new(source_map, diag_ctx);
    let mut roots = HashMap::new();
    let mut package_scopes = HashMap::new();
    let mut file_offsets = HashMap::new();
    let mut file_offset = 0u32;
    let upstream_ids: Vec<u32> = upstream_packages.iter().map(|(id, _)| *id).collect();
    for (identity, vfs) in upstream_packages.iter_mut() {
        builder.def_gen.set_package(*identity);
        let root = builder.scope_gen.next();
        let root_def = builder.def_gen.next();
        builder.scope_tree.add_scope(Scope::new(
            root,
            ScopeKind::Root,
            None,
            None,
            root_def,
            false,
        ));
        roots.insert(*identity, root);
        file_offsets.insert(*identity, file_offset);
        let count =
            u32::try_from(vfs.files().count()).map_err(|_| invalid("too many source files"))?;
        let next_offset = file_offset
            .checked_add(count)
            .filter(|n| *n < u32::MAX)
            .ok_or_else(|| invalid("combined file identity space exhausted"))?;
        let mut scanner = VfsScanner::new(
            source_map,
            diag_ctx,
            vfs,
            &mut builder.scope_tree,
            &mut builder.def_gen,
            &mut builder.scope_gen,
        );
        scanner.file_offset = file_offset;
        if let Err(error) = scanner.scan_package(root) {
            builder.errors.push(error);
        }
        let (imports, impls, names, files) = scanner.into_results();
        builder.unresolved_imports.extend(imports);
        builder.impls.extend(impls);
        builder.def_names.extend(names);
        builder.file_scopes.extend(
            files
                .into_iter()
                .map(|(file, scope)| (vfs::FileId::from_raw(file.raw() + file_offset), scope)),
        );
        let scope = builder
            .scope_tree
            .get(root)
            .and_then(|r| {
                r.children.iter().copied().find(|&cid| {
                    builder
                        .scope_tree
                        .get(cid)
                        .is_some_and(|s| s.kind == ScopeKind::Package)
                })
            })
            .ok_or_else(|| invalid("package scan did not create a scope"))?;
        package_scopes.insert(*identity, scope);
        file_offset = next_offset;
    }
    for dependency in &effective_dependencies {
        let root = roots[&dependency.requester];
        let provider_scope = package_scopes[&dependency.provider];
        let provider = builder.scope_tree.get(provider_scope).unwrap();
        let binding = Binding {
            kind: BindingKind::Definition(provider.owner_def, provider.parent.unwrap()),
            vis: Visibility::Public,
            entry: None,
        };
        builder
            .scope_tree
            .get_mut(root)
            .unwrap()
            .items
            .define(Symbol::intern(&dependency.alias), binding)
            .map_err(|_| {
                ResolveError::InvalidPackageGraph(format!(
                    "dependency from package {} via alias {:?} to package {} conflicts with a package name",
                    dependency.requester, dependency.alias, dependency.provider
                ))
            })?;
    }
    for provider in upstream_preludes {
        for (identity, _) in upstream_packages.iter() {
            if identity == provider {
                continue;
            }
            let mut import = ImportDirective::new(
                package_scopes[identity],
                PathAnchor::Local,
                ImportKind::Glob { source_scope: None },
                vec![Symbol::intern("prelude")],
                rustc_span::DUMMY_SP,
                0,
                vfs::FileId::INVALID,
                Visibility::Package,
            );
            import.origin_scope = Some(package_scopes[provider]);
            builder.unresolved_imports.push(import);
        }
    }
    let next_scope_id = builder.scope_gen.next_raw();
    let tree = builder.finish();
    Ok(PackageSetBase {
        tree,
        roots,
        package_scopes,
        file_offsets,
        next_file_offset: file_offset,
        next_scope_id,
        upstream_ids,
        source_end_pos,
    })
}

/// Extend a previously resolved upward-closed upstream [`PackageSetBase`] with
/// downstream packages, scanning and resolving only the downstream packages.
pub fn extend_package_set_with_downstream(
    base: PackageSetBase,
    source_map: &SourceMap,
    diag_ctx: &DiagnosticContext<'_>,
    downstream_packages: &mut [(u32, &mut vfs::Vfs)],
    all_dependencies: &[DependencyEdge],
    builtin: Option<u32>,
    preludes: &[u32],
) -> ResolveResult<PackageSetTree> {
    use crate::binding::Visibility;
    let invalid = |message: &str| ResolveError::InternalError(message.into());
    let all_ids: Vec<u32> = base
        .upstream_ids
        .iter()
        .copied()
        .chain(downstream_packages.iter().map(|(id, _)| *id))
        .collect();
    validate_package_dependencies(all_ids.iter().copied(), all_dependencies, builtin)?;
    let mut seen = std::collections::HashSet::new();
    for provider in preludes {
        if !all_ids.contains(provider) {
            return Err(ResolveError::InvalidPackageGraph(format!(
                "prelude provider {provider} is absent"
            )));
        }
        if !seen.insert(*provider) {
            return Err(ResolveError::InvalidPackageGraph(format!(
                "duplicate prelude provider {provider}"
            )));
        }
    }
    let downstream_id_set: std::collections::HashSet<u32> =
        downstream_packages.iter().map(|(id, _)| *id).collect();
    let mut downstream_dependencies: Vec<DependencyEdge> = all_dependencies
        .iter()
        .filter(|edge| downstream_id_set.contains(&edge.requester))
        .cloned()
        .collect();
    if let Some(builtin) = builtin {
        for (requester, _) in downstream_packages.iter() {
            if *requester != builtin
                && !all_dependencies
                    .iter()
                    .any(|edge| edge.requester == *requester && edge.alias == "builtin")
            {
                downstream_dependencies.push(DependencyEdge {
                    requester: *requester,
                    alias: "builtin".into(),
                    provider: builtin,
                });
            }
        }
    }

    let mut base = base;
    let start_scope_id = base.next_scope_id;
    let base_neg_deps = std::mem::take(&mut base.tree.scope_tree.negative_export_deps);
    let mut builder = ModuleBuilder {
        source_map,
        diag_ctx,
        scope_tree: base.tree.scope_tree,
        def_gen: DefIdGen::from_next_index(0, base.tree.def_count),
        scope_gen: ScopeIdGen::from_next(base.next_scope_id),
        root_scope: ScopeId::ROOT,
        unresolved_imports: Vec::new(),
        impls: base.tree.impls,
        errors: base.tree.errors,
        def_names: Vec::new(),
        def_to_scope: FxHashMap::default(),
        file_scopes: base.tree.file_scopes,
        negative_export_deps: RefCell::new(base_neg_deps),
    };
    let mut roots = base.roots;
    let mut package_scopes = base.package_scopes;
    let mut file_offsets = base.file_offsets;
    let mut file_offset = base.next_file_offset;

    for (identity, vfs) in downstream_packages.iter_mut() {
        builder.def_gen.set_package(*identity);
        let root = builder.scope_gen.next();
        let root_def = builder.def_gen.next();
        builder.scope_tree.add_scope(Scope::new(
            root,
            ScopeKind::Root,
            None,
            None,
            root_def,
            false,
        ));
        roots.insert(*identity, root);
        file_offsets.insert(*identity, file_offset);
        let count =
            u32::try_from(vfs.files().count()).map_err(|_| invalid("too many source files"))?;
        let next_offset = file_offset
            .checked_add(count)
            .filter(|n| *n < u32::MAX)
            .ok_or_else(|| invalid("combined file identity space exhausted"))?;
        let mut scanner = VfsScanner::new(
            source_map,
            diag_ctx,
            vfs,
            &mut builder.scope_tree,
            &mut builder.def_gen,
            &mut builder.scope_gen,
        );
        scanner.file_offset = file_offset;
        if let Err(error) = scanner.scan_package(root) {
            builder.errors.push(error);
        }
        let (imports, impls, names, files) = scanner.into_results();
        builder.unresolved_imports.extend(imports);
        builder.impls.extend(impls);
        builder.def_names.extend(names);
        builder.file_scopes.extend(
            files
                .into_iter()
                .map(|(file, scope)| (vfs::FileId::from_raw(file.raw() + file_offset), scope)),
        );
        let scope = builder
            .scope_tree
            .get(root)
            .and_then(|r| {
                r.children.iter().copied().find(|&cid| {
                    builder
                        .scope_tree
                        .get(cid)
                        .is_some_and(|s| s.kind == ScopeKind::Package)
                })
            })
            .ok_or_else(|| invalid("package scan did not create a scope"))?;
        package_scopes.insert(*identity, scope);
        file_offset = next_offset;
    }
    for dependency in &downstream_dependencies {
        let root = roots[&dependency.requester];
        let provider_scope = package_scopes[&dependency.provider];
        let provider = builder.scope_tree.get(provider_scope).unwrap();
        let binding = Binding {
            kind: BindingKind::Definition(provider.owner_def, provider.parent.unwrap()),
            vis: Visibility::Public,
            entry: None,
        };
        builder
            .scope_tree
            .get_mut(root)
            .unwrap()
            .items
            .define(Symbol::intern(&dependency.alias), binding)
            .map_err(|_| {
                ResolveError::InvalidPackageGraph(format!(
                    "dependency from package {} via alias {:?} to package {} conflicts with a package name",
                    dependency.requester, dependency.alias, dependency.provider
                ))
            })?;
    }
    for provider in preludes {
        for (identity, _) in downstream_packages.iter() {
            if identity == provider {
                continue;
            }
            let mut import = ImportDirective::new(
                package_scopes[identity],
                PathAnchor::Local,
                ImportKind::Glob { source_scope: None },
                vec![Symbol::intern("prelude")],
                rustc_span::DUMMY_SP,
                0,
                vfs::FileId::INVALID,
                Visibility::Package,
            );
            import.origin_scope = Some(package_scopes[provider]);
            builder.unresolved_imports.push(import);
        }
    }
    Ok(PackageSetTree {
        tree: builder.finish_since(start_scope_id, base.tree.def_names),
        file_offsets,
        package_scopes,
    })
}

fn dump_binding(kind: BindingKind) -> String {
    let node =
        |n: crate::ids::AstNodeRef| format!("(ast (file {}) (node {}))", n.file.raw(), n.node);
    let definition = |id: DefId| format!("(definition (package {}) (local {}))", id.pkg, id.index);
    match kind {
        BindingKind::Definition(id, scope) => {
            format!("(decl {} (scope {}))", definition(id), scope.raw())
        }
        BindingKind::ClauseParam(id, reference) => {
            format!("(parameter {} {})", definition(id), node(reference))
        }
        BindingKind::FnParam(reference) => format!("(fn-parameter {})", node(reference)),
        BindingKind::Local(reference) => format!("(local {})", node(reference)),
        BindingKind::ExpandedLocal(reference, output) => {
            format!("(expanded-local {} (output {output}))", node(reference))
        }
        BindingKind::LoopLabel(reference) => format!("(loop-label {})", node(reference)),
    }
}

fn dump_string(value: &str) -> String {
    use std::fmt::Write;
    let mut out = String::from("\"");
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => write!(out, "\\u{:04X}", c as u32).unwrap(),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod package_graph_tests {
    use super::*;
    use diagnostic::FlurryError;

    fn edge(requester: u32, alias: &str, provider: u32) -> DependencyEdge {
        DependencyEdge {
            requester,
            alias: alias.into(),
            provider,
        }
    }

    #[test]
    fn invalid_graphs_have_input_diagnostics_with_edge_context() {
        for (edges, builtin, fragments) in [
            (
                vec![edge(9, "helper", 2)],
                None,
                vec![
                    "requester package 9 is absent",
                    "alias \"helper\"",
                    "to package 2",
                ],
            ),
            (
                vec![edge(1, "helper", 9)],
                None,
                vec![
                    "provider package 9 is absent",
                    "from package 1",
                    "alias \"helper\"",
                ],
            ),
            (
                vec![edge(1, "", 2)],
                None,
                vec!["alias is empty", "from package 1"],
            ),
            (
                vec![edge(1, "helper", 2), edge(1, "helper", 3)],
                None,
                vec![
                    "duplicate dependency alias",
                    "already bound to package 2",
                    "to package 3",
                ],
            ),
            (
                vec![edge(1, "self", 1)],
                None,
                vec!["cannot declare itself", "alias \"self\""],
            ),
            (
                vec![edge(1, "builtin", 3)],
                Some(2),
                vec![
                    "builtin dependency alias must refer to package 2",
                    "to package 3",
                ],
            ),
            (vec![], Some(9), vec!["builtin package 9 is absent"]),
        ] {
            let error = validate_package_dependencies([1, 2, 3], &edges, builtin).unwrap_err();
            assert!(matches!(error, ResolveError::InvalidPackageGraph(_)));
            assert_eq!(error.error_code(), 4010);
            assert_eq!(error.error_name(), "invalid_package_graph");
            for fragment in fragments {
                assert!(error.message().contains(fragment), "{}", error.message());
            }
        }
        assert!(
            validate_package_dependencies([1, 1], &[], None)
                .unwrap_err()
                .message()
                .contains("resolution id 1")
        );
    }

    #[test]
    fn aliases_are_requester_local_and_validation_recovers_after_failure() {
        assert!(validate_package_dependencies([1, 2, 3], &[edge(1, "shared", 9)], None).is_err());
        validate_package_dependencies(
            [1, 2, 3],
            &[
                edge(1, "shared", 3),
                edge(2, "shared", 3),
                edge(1, "builtin", 3),
            ],
            Some(3),
        )
        .unwrap();
        // Invalid names in diagnostics are escaped; graph validation does not
        // manufacture terminal control sequences from a user-provided alias.
        let error = validate_package_dependencies([1], &[edge(1, "bad\n\x1b", 9)], None)
            .unwrap_err()
            .message();
        assert!(!error.contains('\n') && !error.contains('\x1b'));
        assert!(error.contains("bad\\n\\u{1b}"));
    }
}
