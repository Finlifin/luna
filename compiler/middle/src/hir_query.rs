//! Session-bound inputs for HIR lowering. ASTs and resolution data are owned;
//! the source map is borrowed for the database lifetime and diagnostics retain
//! shared ownership. Query reuse cannot outlive either dependency.

use std::sync::{Arc, Mutex};

use ast::Ast;
use diagnostic::DiagnosticContext;
use resolve::{ModuleTree, ScopeId};
use rustc_span::SourceMap;

/// Hook invoked on the closed-upstream HIR prefix right before `FLHB` encoding
/// and downstream lowering so upstream `derive` requests expand into stable
/// `OwnerId`s strictly below `upstream_owner_end` while preserving `Deriver`s.
pub type UpstreamDeriveExpander<'session> = Arc<
    dyn for<'hir> Fn(
            &hir::Package<'hir>,
            &'hir hir::HirArena,
        ) -> Result<Option<hir::Package<'hir>>, String>
        + Send
        + Sync
        + 'session,
>;

/// All inputs required to lower one file's AST to HIR.
pub struct HirQueryInput<'session> {
    /// Parsed AST of the source file.
    pub ast: Arc<Ast>,
    /// Closed-upstream files lowered strictly before the primary package.
    pub prefix_files: Vec<(vfs::FileId, Arc<Ast>, ScopeId)>,
    pub additional_files: Vec<(vfs::FileId, Arc<Ast>, ScopeId)>,
    /// Module/scope tree produced by name resolution.
    pub module_tree: Arc<ModuleTree>,
    /// Top-level scope of the file being lowered.
    pub file_scope: ScopeId,
    /// File ID of the source file being lowered.
    pub file_id: vfs::FileId,
    /// Optional serialized `FLHB` upstream HIR prefix; when set, replaces
    /// lowering `prefix_files`.
    pub upstream_hir_base: Option<Arc<[u8]>>,
    /// Optional already-decoded upstream `HirPackageBox` prepared concurrently
    /// on a background thread before HIR lowering starts.
    pub predecoded_hir_base: Mutex<Option<crate::HirPackageBox>>,
    /// When `true`, materialize cold opaque bodies from `upstream_hir_base`
    /// eagerly (used for `--emit hir`).
    pub materialize_hir_base_bodies: bool,
    /// Exact `SourceMap` end byte position of upstream files for span checks.
    pub upstream_source_end_pos: u32,
    /// Exact resolver `DefId` frontier of the closed-upstream prefix so
    /// upstream derivation expansion and `FLHB` encoding never depend on
    /// downstream definition counts.
    pub upstream_def_count: Option<u32>,
    /// Resolution IDs of packages belonging to the closed-upstream prefix.
    pub upstream_package_ids: Vec<u32>,
    /// Optional hook to expand upstream `ItemKind::Derive` items into the
    /// closed-upstream HIR prefix before `captured_hir_base` encoding.
    pub upstream_derive_expander: Option<UpstreamDeriveExpander<'session>>,
    /// Receives any error returned by `upstream_derive_expander`.
    pub upstream_derive_error: Arc<Mutex<Option<String>>>,
    /// When set on cold fill, receives the encoded `FLHB` upstream HIR prefix
    /// captured right after lowering `prefix_files` and upstream directory modules.
    pub captured_hir_base: Option<Arc<Mutex<Option<Vec<u8>>>>>,
    source_map: &'session SourceMap,
    diagnostics: Arc<DiagnosticContext<'session>>,
}

impl<'session> HirQueryInput<'session> {
    pub fn new(
        ast: Arc<Ast>,
        file_id: vfs::FileId,
        module_tree: Arc<ModuleTree>,
        file_scope: ScopeId,
        source_map: &'session SourceMap,
        diagnostics: Arc<DiagnosticContext<'session>>,
    ) -> Self {
        Self {
            ast,
            prefix_files: Vec::new(),
            additional_files: Vec::new(),
            file_id,
            module_tree,
            file_scope,
            upstream_hir_base: None,
            predecoded_hir_base: Mutex::new(None),
            materialize_hir_base_bodies: false,
            upstream_source_end_pos: 0,
            upstream_def_count: None,
            upstream_package_ids: Vec::new(),
            upstream_derive_expander: None,
            upstream_derive_error: Arc::new(Mutex::new(None)),
            captured_hir_base: None,
            source_map,
            diagnostics,
        }
    }

    /// Borrow the AST.
    pub fn ast(&self) -> &Ast {
        &self.ast
    }

    pub fn file_id(&self) -> vfs::FileId {
        self.file_id
    }

    /// Borrow the module tree.
    pub fn module_tree(&self) -> &ModuleTree {
        &self.module_tree
    }

    /// The file's top-level scope ID.
    pub fn file_scope(&self) -> ScopeId {
        self.file_scope
    }

    pub fn source_map(&self) -> &SourceMap {
        self.source_map
    }

    pub fn diag_ctx(&self) -> &DiagnosticContext<'session> {
        &self.diagnostics
    }
}
