//! # AST Lowering
//!
//! This crate transforms Flurry's flat, index-based **AST** (produced by
//! the parser) into the arena-allocated **HIR** (High-level Intermediate
//! Representation) consumed by type checking and later passes.
//!
//! ## Architecture
//!
//! ```text
//!   AST  (flat arrays, NodeKind + children indices)
//!    │
//!    ▼  ast_lowering::lower_to_hir()
//!   HIR  (arena-allocated, owner-based, &'hir references)
//! ```
//!
//! The lowering is driven by [`LoweringContext`], which holds references to
//! the AST, the HIR arena, the source map, and the diagnostic context.
//!
//! ## Key design points
//!
//! 1. **Clause declarations as generic parameters** — In Flurry, clause
//!    declarations (`<T, U : Show, V :- Iterator>`) serve as generic
//!    parameters. During lowering they are split into [`ClauseParam`]s
//!    (the type parameter declarations) and [`ClauseConstraint`]s (the
//!    where-clause bounds).
//!
//! 2. **Types are first-class** — Type expressions like `Int`, `*T`, and
//!    `fn(A) -> B` are lowered as regular HIR expressions (`ExprKind`
//!    variants) rather than a separate type AST.
//!
//! 3. **Error recovery** — Every lowering function has a fallback that
//!    emits a diagnostic through the project's [`DiagnosticContext`] and
//!    produces a recovery node (`ExprKind::Invalid`, `PatternKind::Err`,
//!    `ItemKind::Err`).

mod clause;
mod error;
mod expr;
mod function_templates;
mod item;
mod pattern;
pub mod providers;
mod test_templates;

use std::collections::HashMap;

pub use error::{LoweringError, LoweringErrorKind};
pub use providers::set_providers;

use ast::{Ast, NodeIndex};
use diagnostic::{DiagnosticContext, FlurryError};
use hir::{
    HirArena, Package,
    body::Body,
    common::{Ident, Symbol},
    hir_id::{BodyId, HirId, ItemLocalId, OwnerId},
};
use resolve::{
    Binding, BindingKind, Resolution, ResolveError, ResolveResult, Resolver, Rib, RibKind, ScopeId,
    binding::Visibility::Private, ids::AstNodeRef,
};
use rustc_span::{SourceMap, Span};

/// Lower a single file's AST into HIR, appending definitions to `package`.
///
/// This is the main entry point for AST lowering. The caller provides:
///
/// - `ast`          – the parsed AST of the source file.
/// - `arena`        – the HIR arena (owned by `CompilerInstance`).
/// - `source_map`   – for resolving source text from spans.
/// - `diag_ctx`     – for emitting lowering errors and warnings.
/// - `package`      – the HIR package being built (may already contain
///                    items from other files).
/// - `resolver`     – the early name resolver built from the module tree.
/// - `file_scope`   – the scope that owns the top-level definitions of this
///                    file (used as the starting point for name resolution).
/// Stable non-zero module provenance ID for a resolver [`ScopeId`].
///
/// `0` is reserved for unknown/unset provenance on `hir::Package`.
#[inline]
pub fn module_id_for_scope(scope: ScopeId) -> u32 {
    scope.raw().saturating_add(1)
}

/// Populate `package.module_parents` and `package.package_root_modules` from
/// the resolver's [`ScopeTree`](resolve::scope::ScopeTree), optionally
/// skipping scopes belonging to already-populated `skip_pkgs`.
pub(crate) fn populate_module_provenance_filtered(
    package: &mut Package<'_>,
    scope_tree: &resolve::scope::ScopeTree,
    skip_pkgs: Option<&std::collections::HashSet<u32>>,
) {
    populate_module_provenance_matching(package, scope_tree, |pkg| {
        !skip_pkgs.is_some_and(|skip| skip.contains(&pkg))
    });
}

/// Populate `package.module_parents` and `package.package_root_modules` only
/// for scopes whose owning package is in `keep_pkgs`.
pub(crate) fn populate_module_provenance_for_pkgs(
    package: &mut Package<'_>,
    scope_tree: &resolve::scope::ScopeTree,
    keep_pkgs: &std::collections::HashSet<u32>,
) {
    populate_module_provenance_matching(package, scope_tree, |pkg| keep_pkgs.contains(&pkg));
}

fn populate_module_provenance_matching(
    package: &mut Package<'_>,
    scope_tree: &resolve::scope::ScopeTree,
    include_pkg: impl Fn(u32) -> bool,
) {
    let entries = scope_tree.module_provenance_entries();
    if package.module_parents.is_empty() && !entries.is_empty() {
        package.module_parents.reserve(entries.len().min(256));
    }
    for entry in entries {
        if !include_pkg(entry.pkg) {
            continue;
        }
        if entry.is_pkg_root {
            package.package_root_modules.insert(entry.mod_id);
        } else if let Some(parent_mod_id) = entry.parent_mod_id {
            package.module_parents.insert(entry.mod_id, parent_mod_id);
        }
    }
}

pub fn lower_to_hir<'hir, 'ast, 'resolver: 'ast>(
    ast: &'ast Ast,
    file_id: vfs::FileId,
    arena: &'hir HirArena,
    source_map: &'ast SourceMap,
    diag_ctx: &'ast DiagnosticContext<'ast>,
    package: &'ast mut Package<'hir>,
    resolver: &'ast mut Resolver<'resolver>,
    file_scope: ScopeId,
) {
    package.reserve_definition_prefix(resolver.next_definition_index());
    populate_module_provenance_filtered(package, resolver.scope_tree(), None);
    lower_file_only_to_hir(
        ast, file_id, arena, source_map, diag_ctx, package, resolver, file_scope,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn lower_file_only_to_hir<'hir, 'ast, 'resolver: 'ast>(
    ast: &'ast Ast,
    file_id: vfs::FileId,
    arena: &'hir HirArena,
    source_map: &'ast SourceMap,
    diag_ctx: &'ast DiagnosticContext<'ast>,
    package: &'ast mut Package<'hir>,
    resolver: &'ast mut Resolver<'resolver>,
    file_scope: ScopeId,
) {
    let mut ctx = LoweringContext::new(
        ast, file_id, arena, source_map, diag_ctx, package, resolver, file_scope,
    );
    ctx.lower_file_scope(ast.root);
}

/// Mutable context threaded through all lowering functions.
///
/// Owns the in-progress [`Package`] and maintains per-owner HirId
/// allocation state.
pub struct LoweringContext<'hir, 'ast, 'resolver> {
    pub(crate) ast: &'ast Ast,
    pub(crate) arena: &'hir HirArena,
    file_id: vfs::FileId,
    source_map: &'ast SourceMap,
    diag_ctx: &'ast DiagnosticContext<'ast>,

    pub(crate) package: &'ast mut Package<'hir>,

    /// The current owner being lowered.
    pub(crate) current_owner: OwnerId,
    /// Write-back cache for the active owner's next `ItemLocalId`, avoiding a
    /// SipHash lookup on every HIR node allocation.
    cached_owner: OwnerId,
    cached_owner_active: bool,
    cached_next_local: u32,
    /// Each owner keeps its allocation sequence across nested definitions.
    next_local_ids: HashMap<OwnerId, u32>,
    last_trait_sources: Option<(
        std::sync::Arc<resolve::resolver::TraitSourcePlan>,
        std::sync::Arc<hir::trait_sources::TraitSourcePlan>,
    )>,
    /// Cached `SourceFile` for this AST so literal text extraction avoids
    /// repeated `SourceMap::lookup_source_file` binary searches and `Arc` clones.
    cached_source_file: Option<std::sync::Arc<rustc_span::SourceFile>>,

    /// Early name resolver – performs module-level name lookup.
    pub(crate) resolver: &'ast mut Resolver<'resolver>,
    /// Dense O(1) lookup for AST nodes belonging to `self.file_id`.
    local_ast_to_hir: Vec<Option<HirId>>,
    /// Fallback map for any `AstNodeRef` from a different file.
    pub(crate) ast_ref_to_hir_id: HashMap<AstNodeRef, HirId>,
    pub(crate) expanded_locals: HashMap<(AstNodeRef, u32), HirId>,
    /// Cached snapshot of lexical call locals for consecutive calls in the same rib state.
    pub(crate) cached_call_locals: std::collections::BTreeMap<String, HirId>,
    pub(crate) call_locals_dirty: bool,
    /// Lexically declared output names only; elaboration still verifies the
    /// code's category, subject and successful output types.
    pub(crate) pattern_code_outputs: HashMap<HirId, Vec<hir::common::Ident>>,
    /// The scope that owns the top-level names of the file being lowered.
    pub(crate) file_scope: ScopeId,

    pub(crate) surrouding_ctx: Vec<SurroundingContext>,
    pub(crate) refinement_depth: usize,
    pub(crate) recursion_depth: u32,
    pub(crate) pending_function_template: bool,
    pub(crate) template_body_ports:
        HashMap<function_templates::BodyBinding, Vec<hir::common::Ident>>,
}

impl<'hir, 'ast, 'resolver: 'ast> LoweringContext<'hir, 'ast, 'resolver> {
    fn new(
        ast: &'ast Ast,
        file_id: vfs::FileId,
        arena: &'hir HirArena,
        source_map: &'ast SourceMap,
        diag_ctx: &'ast DiagnosticContext<'ast>,
        package: &'ast mut Package<'hir>,
        resolver: &'ast mut Resolver<'resolver>,
        file_scope: ScopeId,
    ) -> Self {
        let cached_source_file = if source_map.files().is_empty() {
            None
        } else {
            ast.get_span(ast.root)
                .filter(|sp| *sp != rustc_span::DUMMY_SP)
                .map(|sp| source_map.lookup_source_file(sp.lo()))
        };
        LoweringContext {
            ast,
            file_id,
            arena,
            source_map,
            diag_ctx,
            package,
            current_owner: OwnerId::INVALID,
            cached_owner: OwnerId::INVALID,
            cached_owner_active: false,
            cached_next_local: 0,
            next_local_ids: HashMap::new(),
            last_trait_sources: None,
            cached_source_file,
            resolver,
            file_scope,
            local_ast_to_hir: Vec::new(),
            ast_ref_to_hir_id: HashMap::default(),
            expanded_locals: HashMap::new(),
            cached_call_locals: std::collections::BTreeMap::new(),
            call_locals_dirty: true,
            pattern_code_outputs: HashMap::new(),
            surrouding_ctx: Vec::new(),
            refinement_depth: 0,
            recursion_depth: 0,
            pending_function_template: false,
            template_body_ports: HashMap::new(),
        }
    }

    /// Return the non-zero module provenance ID of the nearest enclosing module
    /// or package scope for `scope`, if any.
    #[inline]
    pub(crate) fn enclosing_module_id(&self, scope: ScopeId) -> Option<u32> {
        self.resolver
            .scope_tree()
            .enclosing_module_or_package(scope)
            .map(module_id_for_scope)
    }

    /// Record the owning module ID for `owner` if not already set.
    #[inline]
    pub(crate) fn record_owner_module(&mut self, owner: OwnerId, scope: ScopeId) {
        if let Some(mod_id) = self.enclosing_module_id(scope) {
            self.package.owner_modules.entry(owner).or_insert(mod_id);
        }
    }

    #[inline]
    fn sync_owner_counter(&mut self) {
        if !self.cached_owner_active || self.current_owner != self.cached_owner {
            if self.cached_owner_active {
                self.next_local_ids
                    .insert(self.cached_owner, self.cached_next_local);
            }
            self.cached_owner = self.current_owner;
            self.cached_owner_active = true;
            self.cached_next_local = self
                .next_local_ids
                .get(&self.current_owner)
                .copied()
                .unwrap_or(0);
        }
    }

    /// Allocate the next [`HirId`] within the current owner.
    #[inline]
    pub(crate) fn next_hir_id(&mut self) -> HirId {
        self.sync_owner_counter();
        let local = ItemLocalId::new(self.cached_next_local);
        self.cached_next_local += 1;
        HirId::new(self.current_owner, local)
    }

    pub(crate) fn ast_node_ref(&self, node: NodeIndex) -> AstNodeRef {
        AstNodeRef::new(self.file_id, node)
    }

    pub(crate) fn local_enter(&mut self, rib_kind: RibKind) -> usize {
        self.resolver
            .ribs_mut()
            .push(Rib::new(rib_kind, ScopeId::INVALID));
        self.resolver.ribs().depth() - 1
    }

    pub(crate) fn local_exit(&mut self, expected_rib_index: usize) {
        let mut removed_any = false;
        while self.resolver.ribs().depth() > expected_rib_index {
            if let Some(popped) = self.resolver.ribs_mut().pop()
                && !popped.bindings.is_empty()
            {
                removed_any = true;
            }
        }
        if removed_any {
            self.call_locals_dirty = true;
        }
    }

    pub(crate) fn resolve(&mut self, id: Ident) -> ResolveResult<Resolution> {
        self.resolver
            .resolve_name(id.name, self.file_scope, id.span)
    }

    pub(crate) fn define_symbol(&mut self, name: Ident, binding_kind: BindingKind) {
        if matches!(
            binding_kind,
            BindingKind::Local(_) | BindingKind::FnParam(_) | BindingKind::ExpandedLocal(..)
        ) {
            self.call_locals_dirty = true;
        }
        self.resolver
            .ribs_mut()
            .current_mut()
            .expect("define_symbol called with no current rib")
            .define(
                name.name,
                Binding {
                    entry: None,
                    kind: binding_kind,
                    vis: Private,
                },
            );
    }

    pub(crate) fn define_local(
        &mut self,
        name: Ident,
        ast_node: ast::NodeIndex,
        corrresponding_hir_id: HirId,
    ) {
        let ast_node_ref = self.ast_node_ref(ast_node);
        self.define_symbol(name, BindingKind::Local(ast_node_ref));
        self.record_hir_id(ast_node_ref, corrresponding_hir_id);
    }

    pub(crate) fn define_fn_param(&mut self, name: Ident, ast_node: ast::NodeIndex, hir_id: HirId) {
        let ast_node_ref = self.ast_node_ref(ast_node);
        self.define_symbol(name, BindingKind::FnParam(ast_node_ref));
        self.record_hir_id(ast_node_ref, hir_id);
    }

    pub(crate) fn define_loop_label(
        &mut self,
        name: Ident,
        ast_node: ast::NodeIndex,
        hir_id: HirId,
    ) {
        let ast_node_ref = self.ast_node_ref(ast_node);
        self.define_symbol(name, BindingKind::LoopLabel(ast_node_ref));
        self.record_hir_id(ast_node_ref, hir_id);
    }

    /// Initialize a fresh owner's sequence without resetting resumed owners.
    #[inline]
    pub(crate) fn ensure_owner_counter(&mut self) {
        self.sync_owner_counter();
    }

    /// Allocate a [`BodyId`] and insert the body into the package.
    ///
    /// `owner_hir_id` is the [`HirId`] of the node that *owns* the body
    /// (e.g. a function item or a closure expression).
    pub(crate) fn alloc_body(&mut self, owner_hir_id: HirId, body: Body<'hir>) -> BodyId {
        let id = BodyId::new(owner_hir_id);
        self.package.insert_body(id, body);
        id
    }

    /// Borrow the trimmed source slice for `node` without allocating a `String`
    /// when `node` belongs to the cached `SourceFile`.
    pub(crate) fn with_source_text<R>(
        &self,
        node: NodeIndex,
        f: impl FnOnce(&str) -> R,
    ) -> Option<R> {
        if node == 0 {
            return None;
        }
        let span = self.ast.get_span(node)?;
        if let Some(sf) = self.cached_source_file.as_ref()
            && let Some(content) = sf.src.as_deref()
            && span.lo().0 >= sf.start_pos.0
            && span.hi().0 >= span.lo().0
        {
            let byte_start = (span.lo().0 - sf.start_pos.0) as usize;
            let byte_end = (span.hi().0 - sf.start_pos.0) as usize;
            if byte_end <= content.len()
                && content.is_char_boundary(byte_start)
                && content.is_char_boundary(byte_end)
            {
                return Some(f(content[byte_start..byte_end].trim()));
            }
        }
        let fallback = self.ast.source_content(node, self.source_map)?;
        Some(f(&fallback))
    }

    /// Get the source text for an AST node's span.
    pub(crate) fn source_text(&self, node: NodeIndex) -> String {
        self.with_source_text(node, str::to_owned)
            .unwrap_or_default()
    }

    /// Reconstruct the [`Symbol`] embedded in the children of an `Id` AST
    /// node.  Falls back to source-text interning for nodes that pre-date the
    /// parallel symbol table (e.g. tests with hand-constructed ASTs).
    pub(crate) fn node_to_symbol(&self, node: NodeIndex) -> Symbol {
        if node == 0 {
            return Symbol::invalid();
        }
        let children = self.ast.get_children(node);
        // SAFETY: hi/lo were produced by Symbol::to_raw_parts() in the
        // parser and are valid for the lifetime of the process.
        unsafe { Symbol::from_raw_parts(children[0], children[1]) }
    }

    /// Convert an AST node (expected to be an `Id` or similar leaf) into an
    /// HIR [`Ident`].
    pub(crate) fn node_to_ident(&self, node: NodeIndex) -> Ident {
        let span = self.ast.get_span(node).unwrap_or(Span::default());
        let sym = self.node_to_symbol(node);
        Ident::new(sym, span)
    }

    pub(crate) fn push_surrounding_ctx(&mut self, ctx: SurroundingContext) {
        self.surrouding_ctx.push(ctx);
    }

    pub(crate) fn pop_surrounding_ctx(&mut self) {
        self.surrouding_ctx.pop();
    }

    #[inline]
    pub(crate) fn lookup_hir_id(&self, ast_node: AstNodeRef) -> Option<HirId> {
        if ast_node.file == self.file_id {
            self.local_ast_to_hir
                .get(ast_node.node as usize)
                .copied()
                .flatten()
        } else {
            self.ast_ref_to_hir_id.get(&ast_node).copied()
        }
    }

    #[inline]
    pub(crate) fn record_hir_id(&mut self, ast_node: AstNodeRef, hir_id: HirId) {
        self.call_locals_dirty = true;
        if ast_node.file == self.file_id {
            let idx = ast_node.node as usize;
            if idx >= self.local_ast_to_hir.len() {
                self.local_ast_to_hir.resize(idx + 1, None);
            }
            self.local_ast_to_hir[idx] = Some(hir_id);
        } else {
            self.ast_ref_to_hir_id.insert(ast_node, hir_id);
        }
    }

    pub(crate) fn emit_resolve_error(&self, err: ResolveError) {
        err.emit(self.diag_ctx, self.ast.file_byte_pos);
    }

    pub(crate) fn emit_unsupported_node(&self, name: &str, span: Span) {
        let err = LoweringError::unsupported_node(name, span);
        err.emit(self.diag_ctx, self.ast.file_byte_pos);
    }

    pub(crate) fn emit_malformed(&self, msg: &str, span: Span) {
        let err = LoweringError::malformed_ast(msg, span);
        err.emit(self.diag_ctx, self.ast.file_byte_pos);
    }

    pub(crate) fn emit_unsupported_clause(&self, msg: &str, span: Span) {
        let err = LoweringError::unsupported_clause(msg, span);
        err.emit(self.diag_ctx, self.ast.file_byte_pos);
    }

    pub(crate) fn emit_invalid_parameter(&self, msg: &str, span: Span) {
        let err = LoweringError::invalid_parameter(msg, span);
        err.emit(self.diag_ctx, self.ast.file_byte_pos);
    }

    pub(crate) fn emit_invalid_pattern(&self, msg: &str, span: Span) {
        let err = LoweringError::invalid_pattern(msg, span);
        err.emit(self.diag_ctx, self.ast.file_byte_pos);
    }

    pub(crate) fn emit_invalid_item(&self, msg: &str, span: Span) {
        let err = LoweringError::invalid_item(msg, span);
        err.emit(self.diag_ctx, self.ast.file_byte_pos);
    }

    pub(crate) fn emit_invalid_enum_variant(&self, msg: &str, span: Span) {
        let err = LoweringError::invalid_enum_variant(msg, span);
        err.emit(self.diag_ctx, self.ast.file_byte_pos);
    }

    pub(crate) fn emit_invalid_struct_field(&self, msg: &str, span: Span) {
        let err = LoweringError::invalid_struct_field(msg, span);
        err.emit(self.diag_ctx, self.ast.file_byte_pos);
    }

    pub(crate) fn emit_duplicate_binding(
        &self,
        what: &str,
        name: &str,
        first_span: Option<Span>,
        span: Span,
    ) {
        let err = LoweringError::duplicate_binding(what, name, first_span, span);
        err.emit(self.diag_ctx, self.ast.file_byte_pos);
    }
}

pub(crate) enum SurroundingContext {
    // pure comptime fn(...) => AttributeSetTrue("__flurry_keyword_pure", AttributeSetTrue("__flurry_keyword_comptime", Definition.fn)),
    AttributeSetTrue(Symbol),
    Attribute(HirId),
}
