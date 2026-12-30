//! Self-contained, immutable, strictly `Send + Sync` per-file HIR representation
//! (`OwnedFileHir`) and compact binary codec stored in `fcu::FileHirBacking::InMemory::raw_payload`.
//!
//! Eliminates whole-world `hir::Package<'hir>` merging, `!Sync` `Rc<LazyHirBodies>`, and
//! `unsafe impl Sync` hacks while retaining 100% of Flurry HIR semantics (clause params,
//! constraints, attributes, named impls, open/pattern arms, CMTT quotes/splices, bitvecs,
//! algebraic effects, error handling, and verification contracts).

use fcu::{DeclId, FileId, ModuleId, PackageId, SourceSpan};
use flurry_hash::Sha256;
use rustc_hash::FxHashMap;
use rustc_span::Span;
use symbol::DefId;

/// Magic header for serialized per-file `OwnedFileHir` payloads inside `FileHirBacking::InMemory`.
pub const OWNED_FILE_HIR_MAGIC: [u8; 4] = *b"FHIR";

pub const OWNED_FILE_HIR_VERSION: u32 = 11;

/// Dense expression index inside one [`OwnedFileHir`].
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OwnedExprId(pub u32);

impl OwnedExprId {
    pub const NONE: Self = Self(u32::MAX);

    #[inline(always)]
    pub const fn is_none(self) -> bool {
        self.0 == u32::MAX
    }

    #[inline(always)]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Dense pattern index inside one [`OwnedFileHir`].
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OwnedPatId(pub u32);

impl OwnedPatId {
    pub const NONE: Self = Self(u32::MAX);

    #[inline(always)]
    pub const fn is_none(self) -> bool {
        self.0 == u32::MAX
    }

    #[inline(always)]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Dense body index inside one [`OwnedFileHir`].
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OwnedBodyId(pub u32);

impl OwnedBodyId {
    pub const NONE: Self = Self(u32::MAX);

    #[inline(always)]
    pub const fn is_none(self) -> bool {
        self.0 == u32::MAX
    }

    #[inline(always)]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

#[inline]
pub fn span_to_source_span(span: Span) -> SourceSpan {
    SourceSpan::new(span.lo().0, span.hi().0)
}

/// Compact owned representation of a single source file's lowered HIR.
/// Strictly `Send + Sync` with zero arena lifetimes or global package coupling.
#[derive(Clone, Debug)]
pub struct OwnedFileHir {
    // Derived from expressions after decoding. Owner IDs are file-local and
    // remain stable when package declaration IDs are remapped.
    context_owners: std::sync::OnceLock<FxHashMap<u32, std::sync::OnceLock<bool>>>,
    pub file_id: FileId,
    pub pkg: PackageId,
    pub module: ModuleId,
    pub file_path: String,
    pub items: Vec<OwnedItem>,
    pub bodies: Vec<OwnedBody>,
    pub exprs: Vec<OwnedExpr>,
    pub pats: Vec<OwnedPattern>,
    /// Mapping from source `symbol::DefId` (`(pkg, index)`) to deterministic `DeclId`.
    pub def_to_decl: FxHashMap<(u32, u32), DeclId>,
    /// Mapping from source `OwnerId.def_id.raw()` within this file to `DeclId`.
    pub owner_to_decl: FxHashMap<u32, DeclId>,
    /// Reverse map from `DeclId` to index in `self.items`.
    pub decl_to_item: FxHashMap<DeclId, u32>,
    /// Named `impl:name` / `derive:name` table keyed by item index.
    pub named_impls: FxHashMap<u32, String>,
    /// Deferred attributes attached to items (`item_idx -> list of attr exprs`).
    pub item_attrs: FxHashMap<u32, Vec<OwnedAttr>>,
    /// Deferred attributes attached to struct fields / enum variants (`(owner_raw, local_id) -> attrs`).
    pub member_attrs: FxHashMap<(u32, u32), Vec<OwnedAttr>>,
    /// Statement labels (`hir_local_raw -> label`).
    pub statement_labels: FxHashMap<(u32, u32), String>,
}

impl OwnedFileHir {
    /// HIR identifies candidates only. The frozen body determines whether the
    /// operation survived elaboration, even after streaming releases the body.
    pub(crate) fn context_requirement(&self, owner: u32) -> Option<&std::sync::OnceLock<bool>> {
        self.context_owners
            .get_or_init(|| {
                self.exprs
                    .iter()
                    .filter_map(|expr| {
                        let OwnedExprKind::TakeIntrinsic(inner) = expr.kind else {
                            return None;
                        };
                        let name = crate::exprs::resolve_intrinsic_canonical_name(self, inner)?;
                        fcu_iir::unit::intrinsic_requires_exec_ctx(&name)
                            .then(|| (expr.owner_raw, std::sync::OnceLock::new()))
                    })
                    .collect()
            })
            .get(&owner)
    }

    pub fn item_for_decl(&self, decl: DeclId) -> Option<&OwnedItem> {
        let &idx = self.decl_to_item.get(&decl)?;
        self.items.get(idx as usize)
    }

    #[inline]
    pub fn expr(&self, id: OwnedExprId) -> &OwnedExpr {
        &self.exprs[id.index()]
    }

    #[inline]
    pub fn pat(&self, id: OwnedPatId) -> &OwnedPattern {
        &self.pats[id.index()]
    }

    #[inline]
    pub fn body(&self, id: OwnedBodyId) -> &OwnedBody {
        &self.bodies[id.index()]
    }

    /// Resolve a source `DefId` to its deterministically pre-assigned `DeclId`.
    #[inline]
    pub fn resolve_def(&self, pkg: u32, index: u32) -> Option<DeclId> {
        self.def_to_decl.get(&(pkg, index)).copied()
    }

    /// Collect every `DeclId` embedded anywhere in this `OwnedFileHir` (for `.flimg` remapping).
    pub fn collect_referenced_decls(&self, out: &mut rustc_hash::FxHashSet<DeclId>) {
        let mut insert_valid = |d: DeclId| {
            if d.0 != u32::MAX {
                out.insert(d);
            }
        };
        for &d in self.def_to_decl.values() {
            insert_valid(d);
        }
        for &d in self.owner_to_decl.values() {
            insert_valid(d);
        }
        for &d in self.decl_to_item.keys() {
            insert_valid(d);
        }
        for item in &self.items {
            insert_valid(item.decl_id);
            if let Some(p) = item.parent_decl {
                insert_valid(p);
            }
            match &item.kind {
                OwnedItemKind::EffectGroup { operations, .. } => {
                    for &d in operations {
                        insert_valid(d);
                    }
                }
                OwnedItemKind::Struct(s) | OwnedItemKind::Union(s) => {
                    for &d in &s.nested_items {
                        insert_valid(d);
                    }
                }
                OwnedItemKind::Enum(e) => {
                    for &d in &e.nested_items {
                        insert_valid(d);
                    }
                }
                OwnedItemKind::Trait(t) => {
                    for &d in &t.items {
                        insert_valid(d);
                    }
                }
                OwnedItemKind::Impl(i) => {
                    for &d in &i.items {
                        insert_valid(d);
                    }
                }
                OwnedItemKind::Mod { items } => {
                    for &d in items {
                        insert_valid(d);
                    }
                }
                _ => {}
            }
        }
        for expr in &self.exprs {
            if let OwnedExprKind::Item(d) = expr.kind {
                insert_valid(d);
            }
        }
    }

    /// Remap every embedded `DeclId` (and package/file/module handles) when demand-loading
    /// an `OwnedFileHir` from a mounted `.flimg` into a fresh `Fcu` session.
    pub fn remap_decls(
        &mut self,
        pkg: PackageId,
        file_id: FileId,
        module: ModuleId,
        map: &FxHashMap<DeclId, DeclId>,
    ) {
        self.pkg = pkg;
        self.file_id = file_id;
        self.module = module;
        let remap = |d: DeclId| -> DeclId { map.get(&d).copied().unwrap_or(d) };
        for d in self.def_to_decl.values_mut() {
            *d = remap(*d);
        }
        for d in self.owner_to_decl.values_mut() {
            *d = remap(*d);
        }
        let old_d2i = std::mem::take(&mut self.decl_to_item);
        self.decl_to_item = old_d2i.into_iter().map(|(k, v)| (remap(k), v)).collect();
        for item in &mut self.items {
            item.decl_id = remap(item.decl_id);
            if let Some(ref mut p) = item.parent_decl {
                *p = remap(*p);
            }
            match &mut item.kind {
                OwnedItemKind::EffectGroup { operations, .. } => {
                    for d in operations {
                        *d = remap(*d);
                    }
                }
                OwnedItemKind::Struct(s) | OwnedItemKind::Union(s) => {
                    for d in &mut s.nested_items {
                        *d = remap(*d);
                    }
                }
                OwnedItemKind::Enum(e) => {
                    for d in &mut e.nested_items {
                        *d = remap(*d);
                    }
                }
                OwnedItemKind::Trait(t) => {
                    for d in &mut t.items {
                        *d = remap(*d);
                    }
                }
                OwnedItemKind::Impl(i) => {
                    for d in &mut i.items {
                        *d = remap(*d);
                    }
                }
                OwnedItemKind::Mod { items } => {
                    for d in items {
                        *d = remap(*d);
                    }
                }
                _ => {}
            }
        }
        for expr in &mut self.exprs {
            if let OwnedExprKind::Item(ref mut d) = expr.kind {
                *d = remap(*d);
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct OwnedAttr {
    pub expression: String,
    pub value: OwnedExprId,
    pub config_key: Option<String>,
    pub span: SourceSpan,
}

#[derive(Clone, Debug)]
pub struct OwnedWhereUseRename {
    pub from: String,
    pub to: String,
    pub span: SourceSpan,
}

#[derive(Clone, Debug)]
pub struct OwnedWhereUseBinding {
    pub original_name: String,
    pub final_name: String,
    pub def_id: (u32, u32),
    pub is_fixed: bool,
}

#[derive(Clone, Debug)]
pub struct OwnedWhereUse {
    pub param_index: u32,
    pub constraint_index: u32,
    pub target_def: Option<(u32, u32)>,
    pub path_text: String,
    pub explicit_args: Option<Vec<OwnedArg>>,
    pub renames: Vec<OwnedWhereUseRename>,
    pub introduced: Vec<OwnedWhereUseBinding>,
    pub span: SourceSpan,
}

#[derive(Clone, Debug)]
pub struct OwnedItem {
    pub decl_id: DeclId,
    pub owner_raw: u32,
    pub def_id: Option<(u32, u32)>,
    pub name: String,
    pub is_public: bool,
    pub parent_decl: Option<DeclId>,
    pub span: SourceSpan,
    pub where_uses: Vec<OwnedWhereUse>,
    pub kind: OwnedItemKind,
}

impl OwnedItem {
    /// Member signatures place the enclosing declaration's parameters before
    /// the member's own clauses. Derivers bind their implicit Self separately.
    pub(crate) fn member_clause_params(&self) -> &[OwnedClauseParam] {
        match &self.kind {
            OwnedItemKind::Impl(imp) => &imp.clause_params,
            OwnedItemKind::Trait(tr) => &tr.clause_params,
            OwnedItemKind::Deriver { clause_params, .. }
            | OwnedItemKind::Newtype { clause_params, .. } => clause_params,
            OwnedItemKind::Struct(st) | OwnedItemKind::Union(st) => &st.clause_params,
            OwnedItemKind::Enum(en) => &en.clause_params,
            _ => &[],
        }
    }
}

#[derive(Clone, Debug)]
pub enum OwnedItemKind {
    Fn(OwnedFnSig, OwnedBodyId),
    FnDeclaration(OwnedFnSig),
    Case(OwnedFnSig, OwnedBodyId),
    Effect(OwnedFnSig, OwnedEffectModifiers),
    EffectGroup {
        operations: Vec<DeclId>,
        clause_params: Vec<OwnedClauseParam>,
        clause_constraints: Vec<OwnedClauseConstraint>,
    },
    Associated(OwnedAssociatedDecl),
    Struct(OwnedStructDef),
    Enum(OwnedEnumDef),
    Union(OwnedStructDef),
    Newtype {
        repr: OwnedExprId,
        clause_params: Vec<OwnedClauseParam>,
        clause_constraints: Vec<OwnedClauseConstraint>,
    },
    TypeAlias {
        target: OwnedExprId,
        clause_params: Vec<OwnedClauseParam>,
        clause_constraints: Vec<OwnedClauseConstraint>,
    },
    Trait(OwnedTraitDef),
    Impl(OwnedImplDef),
    Const {
        ty: OwnedExprId,
        init: OwnedExprId,
    },
    Static {
        ty: OwnedExprId,
        init: Option<OwnedExprId>,
        is_mut: bool,
    },
    Mod {
        items: Vec<DeclId>,
    },
    ImplUse {
        targets: Vec<(u32, u32)>,
    },
    Deriver {
        params: Vec<OwnedFnParam>,
        trait_ref: OwnedExprId,
        clause_params: Vec<OwnedClauseParam>,
        clause_constraints: Vec<OwnedClauseConstraint>,
        body: OwnedBodyId,
    },
    Derive {
        is_comptime: bool,
        targets: Vec<OwnedExprId>,
        strategies: Vec<Option<OwnedExprId>>,
        self_ty: OwnedExprId,
        clause_params: Vec<OwnedClauseParam>,
        clause_constraints: Vec<OwnedClauseConstraint>,
    },
    ComptimeBlock(OwnedBodyId),
    TestTemplateInstance {
        template: OwnedExprId,
        ports: Vec<(String, u32)>,
        body: OwnedBodyId,
        span: SourceSpan,
    },
    FunctionTemplateInstance {
        template: OwnedExprId,
        parameters: Vec<(String, u32)>,
        clause_bindings: Vec<((u32, u32), (u32, u32))>,
        modifiers: OwnedFnModifiers,
        body: OwnedBodyId,
        span: SourceSpan,
    },
    WhereTemplate {
        clause_params: Vec<OwnedClauseParam>,
        clause_constraints: Vec<OwnedClauseConstraint>,
    },
    Other,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OwnedEffectModifiers {
    pub is_async: bool,
    pub is_inline: bool,
    pub is_direct_passing: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OwnedFnModifiers {
    pub is_test: bool,
    pub is_test_template: bool,
    pub is_function_template: bool,
    pub is_inline: bool,
    pub is_quote: bool,
    pub is_normal_form_head: bool,
    pub is_pure: bool,
    pub is_comptime: bool,
    pub is_unsafe: bool,
    pub is_spec: bool,
    pub is_verified: bool,
}

#[derive(Clone, Debug)]
pub struct OwnedFnSig {
    pub params: Vec<OwnedFnParam>,
    pub return_ty: Option<OwnedExprId>,
    pub return_bind: Option<String>,
    pub return_binding_local: Option<u32>,
    pub modifiers: OwnedFnModifiers,
    pub clause_params: Vec<OwnedClauseParam>,
    pub clause_constraints: Vec<OwnedClauseConstraint>,
    pub span: SourceSpan,
}

impl OwnedFnSig {
    /// Requesters supply ordinary parameters only. Retain the HIR local
    /// identities for dependent arguments and renumber their call slots.
    pub(crate) fn request_signature(&self) -> std::borrow::Cow<'_, Self> {
        if !self.params.iter().any(|p| p.ty.is_catch()) {
            return std::borrow::Cow::Borrowed(self);
        }
        let mut request = self.clone();
        request.params.retain(|p| !p.ty.is_catch());
        for (index, param) in request.params.iter_mut().enumerate() {
            param.index = index as u32;
        }
        std::borrow::Cow::Owned(request)
    }
}

#[derive(Clone, Debug)]
pub struct OwnedFnParam {
    pub local_id: u32,
    pub name: String,
    pub index: u32,
    pub ty: OwnedTyParam,
    pub span: SourceSpan,
}

#[derive(Clone, Debug)]
pub struct OwnedTyParam {
    pub local_id: u32,
    pub kind: OwnedTyParamKind,
    pub flags: u32,
    pub span: SourceSpan,
}

impl OwnedTyParam {
    #[inline]
    pub fn is_implicit(&self) -> bool {
        self.flags & hir::common::TPARAM_IMPLICIT != 0
    }

    #[inline]
    pub fn is_comptime(&self) -> bool {
        self.flags & hir::common::TPARAM_COMPTIME != 0
    }

    #[inline]
    pub fn is_quote(&self) -> bool {
        self.flags & hir::common::TPARAM_QUOTE != 0
    }

    #[inline]
    pub fn is_error(&self) -> bool {
        self.flags & hir::common::TPARAM_ERROR != 0
    }

    #[inline]
    pub fn is_optional(&self) -> bool {
        self.flags & hir::common::TPARAM_OPTIONAL != 0
    }

    #[inline]
    pub fn is_catch(&self) -> bool {
        self.flags & hir::common::TPARAM_CATCH != 0
    }
}

#[derive(Clone, Debug)]
pub enum OwnedTyParamKind {
    PositionalDependencyCatched(String, OwnedExprId),
    Positional(OwnedExprId),
    Optional(String, OwnedExprId, OwnedExprId),
    Variadic(String, OwnedExprId),
    Itself { is_ref: bool },
    Case(OwnedPatId),
}

#[derive(Clone, Debug)]
pub struct OwnedClauseParam {
    pub local_id: u32,
    pub def_id: Option<(u32, u32)>,
    pub name: String,
    pub is_quote: bool,
    pub kind: OwnedClauseParamKind,
    pub span: SourceSpan,
}

#[derive(Clone, Debug)]
pub enum OwnedClauseParamKind {
    Type,
    Positional(OwnedExprId),
    Optional(OwnedExprId, OwnedExprId),
    Variadic(OwnedExprId),
    TraitBound(OwnedExprId),
}

#[derive(Clone, Debug)]
pub struct OwnedClauseConstraint {
    pub label: Option<String>,
    pub kind: OwnedClauseConstraintKind,
    pub span: SourceSpan,
}

#[derive(Clone, Debug)]
pub enum OwnedClauseConstraintKind {
    Requires(OwnedExprId),
    Ensures(OwnedExprId),
    Decreases(OwnedExprId),
    OutcomeUnconditional(OwnedExprId),
    OutcomeCases(Vec<OwnedOutcomeCase>),
}

#[derive(Clone, Debug)]
pub struct OwnedOutcomeCase {
    pub label: Option<String>,
    pub condition: Option<OwnedExprId>,
    pub effect: OwnedExprId,
    pub span: SourceSpan,
}

#[derive(Clone, Debug)]
pub struct OwnedStructDef {
    pub fields: Vec<OwnedFieldDef>,
    pub clause_params: Vec<OwnedClauseParam>,
    pub clause_constraints: Vec<OwnedClauseConstraint>,
    pub nested_items: Vec<DeclId>,
}

#[derive(Clone, Debug)]
pub struct OwnedFieldDef {
    pub local_id: u32,
    pub name: String,
    pub ty: OwnedExprId,
    pub default: Option<OwnedExprId>,
    /// Three-tier field visibility: `0 = Package`, `1 = Public`, `2 = Private`.
    pub visibility: u8,
    pub span: SourceSpan,
}

#[derive(Clone, Debug)]
pub struct OwnedEnumDef {
    pub is_intrinsic: bool,
    pub variants: Vec<OwnedVariant>,
    pub configurations: Vec<(String, OwnedExprId, SourceSpan)>,
    pub clause_params: Vec<OwnedClauseParam>,
    pub clause_constraints: Vec<OwnedClauseConstraint>,
    pub nested_items: Vec<DeclId>,
}

#[derive(Clone, Debug)]
pub struct OwnedVariant {
    pub local_id: u32,
    pub name: String,
    pub kind: OwnedVariantKind,
    pub span: SourceSpan,
}

#[derive(Clone, Debug)]
pub enum OwnedVariantKind {
    Unit,
    Tuple(Vec<OwnedExprId>),
    Struct(Vec<OwnedFieldDef>),
    Const(OwnedExprId),
    Pattern(OwnedPatId),
}

#[derive(Clone, Debug)]
pub struct OwnedTraitDef {
    pub comptime_only: bool,
    pub super_traits: Option<OwnedExprId>,
    pub clause_params: Vec<OwnedClauseParam>,
    pub clause_constraints: Vec<OwnedClauseConstraint>,
    pub items: Vec<DeclId>,
}

#[derive(Clone, Debug)]
pub struct OwnedImplDef {
    pub is_comptime_phase: bool,
    pub is_negative: bool,
    pub self_ty: OwnedExprId,
    pub trait_ref: Option<OwnedExprId>,
    pub clause_params: Vec<OwnedClauseParam>,
    pub clause_constraints: Vec<OwnedClauseConstraint>,
    pub items: Vec<DeclId>,
}

#[derive(Clone, Debug)]
pub struct OwnedAssociatedDecl {
    pub params: Vec<OwnedFnParam>,
    pub ty: OwnedExprId,
    pub default: Option<OwnedExprId>,
    pub clause_params: Vec<OwnedClauseParam>,
    pub clause_constraints: Vec<OwnedClauseConstraint>,
}

#[derive(Clone, Debug)]
pub struct OwnedBody {
    pub params: Vec<OwnedBodyParam>,
    pub value: OwnedExprId,
}

#[derive(Clone, Debug)]
pub struct OwnedBodyParam {
    pub local_id: u32,
    pub name: String,
    pub ty: OwnedTyParam,
    pub span: SourceSpan,
}

#[derive(Clone, Debug)]
pub struct OwnedExpr {
    pub local_id: u32,
    pub owner_raw: u32,
    pub span: SourceSpan,
    pub kind: OwnedExprKind,
}

#[derive(Clone, Debug)]
pub enum OwnedLit {
    Integer(String),
    Float(String),
    String(String),
    Bool(bool),
    Char(char),
    Symbol(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OwnedBinOp {
    Add(hir::OpPostfix),
    Sub(hir::OpPostfix),
    Mul(hir::OpPostfix),
    Div(hir::OpPostfix),
    Rem(hir::OpPostfix),
    Lt(hir::OpPostfix),
    Gt(hir::OpPostfix),
    Eq,
    Ne,
    Le,
    Ge,
    And,
    Or,
    Implies,
}

impl OwnedBinOp {
    #[inline]
    pub fn display_str(self) -> String {
        match self {
            OwnedBinOp::Add(p) => format!("+{}", p.as_str()),
            OwnedBinOp::Sub(p) => format!("-{}", p.as_str()),
            OwnedBinOp::Mul(p) => format!("*{}", p.as_str()),
            OwnedBinOp::Div(p) => format!("/{}", p.as_str()),
            OwnedBinOp::Rem(p) => format!("%{}", p.as_str()),
            OwnedBinOp::Lt(p) => format!("<{}", p.as_str()),
            OwnedBinOp::Gt(p) => format!(">{}", p.as_str()),
            OwnedBinOp::Eq => "==".to_string(),
            OwnedBinOp::Ne => "!=".to_string(),
            OwnedBinOp::Le => "<=".to_string(),
            OwnedBinOp::Ge => ">=".to_string(),
            OwnedBinOp::And => "and".to_string(),
            OwnedBinOp::Or => "or".to_string(),
            OwnedBinOp::Implies => "==>".to_string(),
        }
    }

    #[inline]
    pub const fn tag_and_postfix(self) -> (u8, u32) {
        match self {
            OwnedBinOp::Add(p) => (1, p.to_u32()),
            OwnedBinOp::Sub(p) => (2, p.to_u32()),
            OwnedBinOp::Mul(p) => (3, p.to_u32()),
            OwnedBinOp::Div(p) => (4, p.to_u32()),
            OwnedBinOp::Rem(p) => (5, p.to_u32()),
            OwnedBinOp::Eq => (6, 0),
            OwnedBinOp::Ne => (7, 0),
            OwnedBinOp::Lt(p) => (8, p.to_u32()),
            OwnedBinOp::Gt(p) => (9, p.to_u32()),
            OwnedBinOp::Le => (10, 0),
            OwnedBinOp::Ge => (11, 0),
            OwnedBinOp::And => (12, 0),
            OwnedBinOp::Or => (13, 0),
            OwnedBinOp::Implies => (14, 0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnedUnOp {
    Neg,
    Not,
}

#[derive(Clone, Debug)]
pub enum OwnedArg {
    Positional(OwnedExprId),
    Named(String, OwnedExprId),
    Property(String, OwnedExprId),
    Expand(OwnedExprId),
    Implicit(OwnedExprId),
    PostLambda(OwnedExprId),
}

#[derive(Clone, Debug)]
pub struct OwnedBlock {
    pub local_id: u32,
    pub stmts: Vec<OwnedExprId>,
    pub expr: Option<OwnedExprId>,
    pub span: SourceSpan,
}

#[derive(Clone, Debug)]
pub struct OwnedCondArm {
    pub cond: Option<OwnedExprId>,
    pub body: OwnedExprId,
    pub span: SourceSpan,
}

#[derive(Clone, Debug)]
pub struct OwnedPatternArm {
    pub pat: OwnedPatId,
    pub guard: Option<OwnedExprId>,
    pub body: OwnedExprId,
    pub span: SourceSpan,
}

#[derive(Clone, Debug)]
pub struct OwnedLetDecl {
    pub local_id: u32,
    pub mutable: bool,
    pub comptime: bool,
    pub pat: OwnedPatId,
    pub guard: Option<OwnedExprId>,
    pub otherwise: Option<OwnedExprId>,
    pub ty: Option<OwnedExprId>,
    pub init: Option<OwnedExprId>,
    pub span: SourceSpan,
}

#[derive(Clone, Debug)]
pub struct OwnedCodeSub {
    pub port: String,
    pub binding: OwnedExprId,
}

#[derive(Clone, Debug)]
pub struct OwnedCodeCtxBinding {
    pub local_id: u32,
    pub name: String,
    pub ty: OwnedExprId,
    pub default: Option<OwnedExprId>,
}

#[derive(Clone, Debug)]
pub struct OwnedClosureParam {
    pub local_id: u32,
    pub pat: OwnedPatId,
    pub ty: Option<OwnedExprId>,
    pub span: SourceSpan,
}

#[derive(Clone, Debug)]
pub enum OwnedObjectEntry {
    Value(OwnedExprId),
    Property(String, OwnedExprId, SourceSpan),
}

#[derive(Clone, Debug)]
pub struct OwnedPathSegment {
    pub name: String,
    pub args: Vec<OwnedArg>,
}

#[derive(Clone, Debug)]
pub enum OwnedExprKind {
    Lit(OwnedLit),
    LiteralConversion {
        literal: OwnedExprId,
        suffix: String,
    },
    Unit,
    Null,
    Undefined,
    Builtin(String),
    UnresolvedIdent(String),
    ResolvedLocal(String, u32),
    ResolvedFnParam(String, u32),
    ResolvedClauseParam(String, (u32, u32)),
    ResolvedDef {
        name: String,
        has_clause_param: bool,
        def_id: (u32, u32),
    },
    ResolvedLoopLabel(String, u32),
    Path {
        segments: Vec<OwnedPathSegment>,
        res: Option<(u32, u32)>,
    },
    SelfValue,
    RefinementValueSubject,
    Projection(OwnedExprId, String),
    Application(OwnedExprId, Vec<OwnedArg>),
    ExtendedApplication(OwnedExprId, Vec<OwnedArg>),
    NFApplication(OwnedExprId, Vec<OwnedArg>),
    Index(OwnedExprId, Vec<OwnedArg>),
    Binary(OwnedBinOp, OwnedExprId, OwnedExprId),
    Unary(OwnedUnOp, OwnedExprId),
    If(OwnedExprId, OwnedBlock, Option<OwnedExprId>),
    When(Vec<OwnedCondArm>),
    InlineControl(OwnedExprId),
    InlineIf {
        cond: OwnedExprId,
        then_expr: OwnedExprId,
        else_expr: Option<OwnedExprId>,
    },
    Block(OwnedBlock),
    UnsafeBlock(OwnedBlock),
    ComptimeBlock(OwnedBlock),
    Loop(OwnedBlock),
    Match(OwnedExprId, Vec<OwnedPatternArm>),
    Let(OwnedLetDecl),
    Semi(OwnedExprId),
    Assign(OwnedExprId, OwnedExprId),
    AssignOp(OwnedBinOp, OwnedExprId, OwnedExprId),
    Return(Option<OwnedExprId>),
    Break(String, Option<u32>),
    Continue(String, Option<u32>),
    Ref(OwnedExprId),
    Deref(OwnedExprId),
    Tuple(Vec<OwnedExprId>),
    List(Vec<OwnedExprId>),
    Object(Vec<OwnedObjectEntry>),
    Closure {
        params: Vec<OwnedClosureParam>,
        ret_ty: Option<OwnedExprId>,
        body: OwnedBodyId,
    },
    Cast(OwnedExprId, OwnedExprId),
    DynCast(OwnedExprId, OwnedExprId),
    OptionPropagate(OwnedExprId),
    ErrorNew(OwnedExprId),
    ErrorPropagate(OwnedExprId),
    ErrorHandle {
        value: OwnedExprId,
        before: Option<Box<OwnedPatternArm>>,
        arms: Vec<OwnedPatternArm>,
        after: Option<Box<OwnedPatternArm>>,
    },
    EffectRequest(OwnedExprId),
    EffectHandle(OwnedExprId, Vec<OwnedPatternArm>),
    Resume(Option<OwnedExprId>),
    CodeQuote(OwnedExprId, Vec<OwnedCodeSub>),
    CodePatternQuote(OwnedPatId, Vec<OwnedCodeSub>),
    CodeSplice(OwnedExprId, Vec<OwnedCodeSub>),
    ContextualExprType(Vec<OwnedCodeCtxBinding>, OwnedExprId),
    UnsafeContextualExprType(Vec<OwnedCodeCtxBinding>, OwnedExprId),
    ContextualPatternType(OwnedExprId, Vec<OwnedCodeCtxBinding>),
    Assumes(OwnedExprId),
    Asserts(OwnedExprId),
    Invariant(OwnedExprId),
    Decreases(OwnedExprId),
    TakeCell(OwnedExprId),
    TakeRefCell {
        target: OwnedExprId,
        range: Option<OwnedExprId>,
    },
    TakeReach(OwnedExprId),
    TakeCallOutcomes(OwnedExprId),
    TakeDropOutcomes(OwnedExprId),
    TakeCallView(OwnedExprId),
    TakeBitVec(OwnedExprId),
    TakeTagName(OwnedExprId),
    TakeAttribute(OwnedExprId),
    TakeOld(OwnedExprId),
    TakeIntrinsic(OwnedExprId),
    TypeOf(OwnedExprId),
    // Type constructors
    TyPtr(OwnedExprId),
    TyClosure(OwnedExprId, OwnedExprId),
    TyClosureEnvironment(Vec<(String, OwnedExprId)>),
    TyOptional(OwnedExprId),
    TyTraitObject(OwnedExprId),
    LiftType(OwnedExprId),
    TyFn {
        is_comptime: bool,
        is_pure: bool,
        is_unsafe: bool,
        is_nf: bool,
        params: Vec<OwnedTyParam>,
    },
    TyFnArrow(OwnedExprId, OwnedExprId),
    ErrorQualifiedType(OwnedExprId, OwnedExprId),
    EffectQualifiedType(OwnedExprId, OwnedExprId),
    ReachabilityQualifiedType {
        targets: Vec<OwnedExprId>,
        inner: OwnedExprId,
    },
    TraitBound(OwnedExprId, OwnedExprId),
    TyPlaceholder,
    TyNoReturn,
    TyVoid,
    TyAny,
    TyType,
    TySelf,
    Item(DeclId),
    Range {
        start: Option<OwnedExprId>,
        end: Option<OwnedExprId>,
        inclusive: bool,
    },
    For {
        label: Option<String>,
        pat: OwnedPatId,
        guard: Option<OwnedExprId>,
        iter: OwnedExprId,
        body: OwnedBlock,
    },
    InlineFor {
        label: Option<String>,
        pat: OwnedPatId,
        iter: OwnedExprId,
        body: OwnedExprId,
    },
    TakeTupleEnumerate(OwnedExprId),
    TakeTupleIndexed(OwnedExprId),
    Defer(OwnedExprId),
    TacticParameter(u32),
    PostLambdaBody(OwnedBodyId),
    MultiDeref(OwnedExprId),
    DstDeref(OwnedExprId),
    Attributed(OwnedExprId, OwnedExprId),
    HandlerApplication(OwnedExprId, OwnedExprId),
    Await(OwnedExprId),
    RefinedType {
        requirement: OwnedExprId,
        base: OwnedExprId,
    },
    Invalid,
}

#[derive(Clone, Debug)]
pub struct OwnedPattern {
    pub local_id: u32,
    pub span: SourceSpan,
    pub kind: OwnedPatternKind,
}

#[derive(Clone, Debug)]
pub struct OwnedFieldPat {
    pub name: String,
    pub pat: OwnedPatId,
    pub span: SourceSpan,
}

#[derive(Clone, Debug)]
pub enum OwnedBitSegment {
    Literal { spelling: String, span: SourceSpan },
    Typed { pat: OwnedPatId, ty: OwnedExprId },
    Computed(OwnedExprId),
}

#[derive(Clone, Debug)]
pub enum OwnedPatternKind {
    Wild,
    Binding {
        by_ref: bool,
        name: String,
        sub: Option<OwnedPatId>,
    },
    Const(OwnedExprId),
    Comptime(OwnedExprId),
    Tuple(Vec<OwnedPatId>),
    Struct {
        head: OwnedPatId,
        fields: Vec<OwnedFieldPat>,
        has_rest: bool,
    },
    List {
        elems: Vec<OwnedPatId>,
        rest: Option<OwnedPatId>,
    },
    AppTuple(OwnedPatId, Vec<OwnedPatId>),
    AppStruct(OwnedPatId, Vec<OwnedFieldPat>),
    Projection(OwnedPatId, String),
    OptionSome(OwnedPatId),
    OptionNull,
    ErrorOk(OwnedPatId),
    ErrorErr(OwnedPatId),
    Or(Vec<OwnedPatId>),
    Guard(OwnedPatId, OwnedExprId),
    Then(OwnedPatId, OwnedExprId, OwnedPatId),
    Typed(OwnedPatId, OwnedExprId),
    HandlerBind(OwnedPatId, OwnedExprId),
    Range {
        start: Option<OwnedExprId>,
        end: Option<OwnedExprId>,
        inclusive: bool,
    },
    BitVec {
        radix: u32,
        segments: Vec<OwnedBitSegment>,
    },
    CodeSplice {
        expr: OwnedExprId,
        outputs: Vec<(String, String, u32)>,
    },
    NormalForm {
        head: OwnedExprId,
        args: Vec<(Option<String>, OwnedPatId)>,
    },
    Ref(OwnedPatId),
    Async(OwnedPatId),
    Not(OwnedPatId),
    Concat(OwnedPatId, OwnedPatId),
    Invalid,
}

// ── Lowering `hir::Package<'hir>` -> `OwnedFileHir` ─────────────────────────

pub(crate) struct FileHirLowerer<'a, 'hir> {
    pkg_hir: &'a hir::Package<'hir>,
    global_def_to_decl: &'a FxHashMap<(u32, u32), DeclId>,
    out: OwnedFileHir,
    body_map: FxHashMap<hir::BodyId, OwnedBodyId>,
}

impl<'a, 'hir> FileHirLowerer<'a, 'hir> {
    #[inline]
    fn record_def(&mut self, key: (u32, u32)) {
        if let Some(&decl) = self.global_def_to_decl.get(&key) {
            self.out.def_to_decl.insert(key, decl);
        }
    }

    pub fn lower(
        file_id: FileId,
        pkg: PackageId,
        module: ModuleId,
        file_path: String,
        pkg_hir: &'a hir::Package<'hir>,
        ordered_owners: &[(hir::OwnerId, DeclId, Option<DeclId>)],
        global_def_to_decl: &'a FxHashMap<(u32, u32), DeclId>,
    ) -> OwnedFileHir {
        let mut owner_to_decl = FxHashMap::default();
        for &(owner, decl, _) in ordered_owners {
            owner_to_decl.insert(owner.def_id.raw(), decl);
        }

        let mut statement_labels = FxHashMap::default();
        for (&hir_id, ident) in &pkg_hir.statement_labels {
            if owner_to_decl.contains_key(&hir_id.owner.def_id.raw()) {
                statement_labels.insert(
                    (hir_id.owner.def_id.raw(), hir_id.local_id.raw()),
                    ident.name.to_string(),
                );
            }
        }

        let mut lowerer = Self {
            pkg_hir,
            global_def_to_decl,
            out: OwnedFileHir {
                context_owners: Default::default(),
                file_id,
                pkg,
                module,
                file_path,
                items: Vec::with_capacity(ordered_owners.len()),
                bodies: Vec::new(),
                exprs: Vec::new(),
                pats: Vec::new(),
                def_to_decl: FxHashMap::default(),
                owner_to_decl,
                decl_to_item: FxHashMap::default(),
                named_impls: FxHashMap::default(),
                item_attrs: FxHashMap::default(),
                member_attrs: FxHashMap::default(),
                statement_labels,
            },
            body_map: FxHashMap::default(),
        };

        for &(owner, decl_id, parent_decl) in ordered_owners {
            let Some(item) = pkg_hir.item(owner) else {
                continue;
            };
            let def_id = pkg_hir.owner_definition(owner).map(|d| (d.pkg, d.index));
            if let Some(dk) = def_id {
                lowerer.record_def(dk);
            }
            let is_public = pkg_hir.is_public(owner);
            let where_uses = pkg_hir
                .owner_where_uses
                .get(&owner)
                .map(|wus| lowerer.lower_where_uses(wus))
                .unwrap_or_default();
            let kind = lowerer.lower_item_kind(&item.kind);
            let item_idx = lowerer.out.items.len() as u32;
            if let Some(impl_name) = pkg_hir.impl_name(owner) {
                lowerer
                    .out
                    .named_impls
                    .insert(item_idx, impl_name.to_string());
            } else if let Some(derive_name) = pkg_hir.derive_name(owner) {
                lowerer
                    .out
                    .named_impls
                    .insert(item_idx, derive_name.to_string());
            }
            lowerer.out.decl_to_item.insert(decl_id, item_idx);
            lowerer.out.items.push(OwnedItem {
                decl_id,
                owner_raw: owner.def_id.raw(),
                def_id,
                name: item.ident.name.to_string(),
                is_public,
                parent_decl,
                span: span_to_source_span(item.span),
                where_uses,
                kind,
            });
        }

        for attr in &pkg_hir.definition_attributes {
            match attr.target {
                hir::AttributeTarget::Definition(owner) => {
                    if let Some(&decl_id) = lowerer.out.owner_to_decl.get(&owner.def_id.raw()) {
                        if let Some(&item_idx) = lowerer.out.decl_to_item.get(&decl_id) {
                            let val_id = lowerer.lower_expr(attr.value);
                            lowerer
                                .out
                                .item_attrs
                                .entry(item_idx)
                                .or_default()
                                .push(OwnedAttr {
                                    expression: attr.expression.clone(),
                                    value: val_id,
                                    config_key: attr.configuration_key.clone(),
                                    span: span_to_source_span(attr.span),
                                });
                        }
                    }
                }
                hir::AttributeTarget::Member(hid) => {
                    if lowerer
                        .out
                        .owner_to_decl
                        .contains_key(&hid.owner.def_id.raw())
                    {
                        let val_id = lowerer.lower_expr(attr.value);
                        lowerer
                            .out
                            .member_attrs
                            .entry((hid.owner.def_id.raw(), hid.local_id.raw()))
                            .or_default()
                            .push(OwnedAttr {
                                expression: attr.expression.clone(),
                                value: val_id,
                                config_key: attr.configuration_key.clone(),
                                span: span_to_source_span(attr.span),
                            });
                    }
                }
            }
        }

        lowerer.out
    }

    fn owner_decl(&self, owner: hir::OwnerId) -> Option<DeclId> {
        self.out.owner_to_decl.get(&owner.def_id.raw()).copied()
    }

    fn lower_where_uses(&mut self, wus: &[hir::WhereUse<'hir>]) -> Vec<OwnedWhereUse> {
        wus.iter()
            .map(|wu| {
                let target_def = wu.target_def.map(|d| {
                    let dk = (d.pkg, d.index);
                    self.record_def(dk);
                    dk
                });
                let explicit_args = wu.explicit_args.map(|args| self.lower_args(args));
                let renames = wu
                    .renames
                    .iter()
                    .map(|r| OwnedWhereUseRename {
                        from: r.from.name.to_string(),
                        to: r.to.name.to_string(),
                        span: span_to_source_span(r.span),
                    })
                    .collect();
                let introduced = wu
                    .introduced
                    .iter()
                    .map(|b| OwnedWhereUseBinding {
                        original_name: b.original_name.to_string(),
                        final_name: b.final_name.to_string(),
                        def_id: (b.def_id.pkg, b.def_id.index),
                        is_fixed: b.is_fixed,
                    })
                    .collect();
                OwnedWhereUse {
                    param_index: wu.param_index,
                    constraint_index: wu.constraint_index,
                    target_def,
                    path_text: wu.path_text.clone(),
                    explicit_args,
                    renames,
                    introduced,
                    span: span_to_source_span(wu.span),
                }
            })
            .collect()
    }

    fn lower_item_kind(&mut self, kind: &hir::ItemKind<'hir>) -> OwnedItemKind {
        match kind {
            hir::ItemKind::Fn(sig, body_id) => {
                let s = self.lower_fn_sig(sig);
                let b = self.lower_body(*body_id);
                OwnedItemKind::Fn(s, b)
            }
            hir::ItemKind::FnDeclaration(sig) => {
                OwnedItemKind::FnDeclaration(self.lower_fn_sig(sig))
            }
            hir::ItemKind::Case(sig, body_id) => {
                let s = self.lower_fn_sig(sig);
                let b = self.lower_body(*body_id);
                OwnedItemKind::Case(s, b)
            }
            hir::ItemKind::TestTemplateInstance {
                template,
                ports,
                body,
                ..
            } => {
                let tpl = self.lower_expr(template);
                let b = self.lower_body(*body);
                let owned_ports = ports
                    .iter()
                    .map(|p| (p.name.name.to_string(), p.binding.local_id.raw()))
                    .collect();
                let span = self.out.expr(self.out.body(b).value).span;
                OwnedItemKind::TestTemplateInstance {
                    template: tpl,
                    ports: owned_ports,
                    body: b,
                    span,
                }
            }
            hir::ItemKind::FunctionTemplateInstance {
                template,
                parameters,
                clause_bindings,
                modifiers,
                body,
                ..
            } => {
                let tpl = self.lower_expr(template);
                let b = self.lower_body(*body);
                let owned_params = parameters
                    .iter()
                    .map(|p| (p.name.name.to_string(), p.binding.local_id.raw()))
                    .collect();
                let owned_clauses = clause_bindings
                    .iter()
                    .map(|c| {
                        (
                            (c.formal.pkg, c.formal.index),
                            (c.binding.pkg, c.binding.index),
                        )
                    })
                    .collect();
                let span = self.out.expr(self.out.body(b).value).span;
                OwnedItemKind::FunctionTemplateInstance {
                    template: tpl,
                    parameters: owned_params,
                    clause_bindings: owned_clauses,
                    modifiers: OwnedFnModifiers {
                        is_test: modifiers.is_test,
                        is_test_template: modifiers.is_test_template,
                        is_function_template: modifiers.is_function_template,
                        is_inline: modifiers.is_inline,
                        is_quote: modifiers.is_quote,
                        is_normal_form_head: modifiers.is_normal_form_head,
                        is_pure: modifiers.is_pure,
                        is_comptime: modifiers.is_comptime,
                        is_unsafe: modifiers.is_unsafe,
                        is_spec: modifiers.is_spec,
                        is_verified: modifiers.is_verified,
                    },
                    body: b,
                    span,
                }
            }
            hir::ItemKind::WhereTemplate(wt) => OwnedItemKind::WhereTemplate {
                clause_params: self.lower_clause_params(wt.clause_params),
                clause_constraints: self.lower_clause_constraints(wt.clause_constraints),
            },
            hir::ItemKind::Effect(sig, mods) => OwnedItemKind::Effect(
                self.lower_fn_sig(sig),
                OwnedEffectModifiers {
                    is_async: mods.is_async,
                    is_inline: mods.is_inline,
                    is_direct_passing: mods.is_direct_passing,
                },
            ),
            hir::ItemKind::EffectGroup(eg) => OwnedItemKind::EffectGroup {
                operations: eg
                    .operations
                    .iter()
                    .filter_map(|o| self.owner_decl(*o))
                    .collect(),
                clause_params: self.lower_clause_params(eg.clause_params),
                clause_constraints: self.lower_clause_constraints(eg.clause_constraints),
            },
            hir::ItemKind::Associated(assoc) => OwnedItemKind::Associated(OwnedAssociatedDecl {
                params: assoc
                    .parameters
                    .iter()
                    .map(|p| self.lower_fn_param(p))
                    .collect(),
                ty: self.lower_expr(assoc.ty),
                default: assoc.default.map(|e| self.lower_expr(e)),
                clause_params: self.lower_clause_params(assoc.clause_params),
                clause_constraints: self.lower_clause_constraints(assoc.clause_constraints),
            }),
            hir::ItemKind::Struct(s) => OwnedItemKind::Struct(OwnedStructDef {
                fields: s.fields.iter().map(|f| self.lower_field_def(f)).collect(),
                clause_params: self.lower_clause_params(s.clause_params),
                clause_constraints: self.lower_clause_constraints(s.clause_constraints),
                nested_items: s
                    .nested_items
                    .iter()
                    .filter_map(|o| self.owner_decl(*o))
                    .collect(),
            }),
            hir::ItemKind::Union(u) => OwnedItemKind::Union(OwnedStructDef {
                fields: u.fields.iter().map(|f| self.lower_field_def(f)).collect(),
                clause_params: self.lower_clause_params(u.clause_params),
                clause_constraints: self.lower_clause_constraints(u.clause_constraints),
                nested_items: u
                    .nested_items
                    .iter()
                    .filter_map(|o| self.owner_decl(*o))
                    .collect(),
            }),
            hir::ItemKind::Enum(e) => {
                let mut variants = Vec::new();
                self.lower_variants_into("", e.variants, &mut variants);
                let configurations = e
                    .configurations
                    .iter()
                    .map(|c| {
                        (
                            c.ident.name.to_string(),
                            self.lower_expr(c.value),
                            span_to_source_span(c.span),
                        )
                    })
                    .collect();
                OwnedItemKind::Enum(OwnedEnumDef {
                    is_intrinsic: e.is_intrinsic,
                    variants,
                    configurations,
                    clause_params: self.lower_clause_params(e.clause_params),
                    clause_constraints: self.lower_clause_constraints(e.clause_constraints),
                    nested_items: e
                        .nested_items
                        .iter()
                        .filter_map(|o| self.owner_decl(*o))
                        .collect(),
                })
            }
            hir::ItemKind::Newtype(repr, cp, cc) => OwnedItemKind::Newtype {
                repr: self.lower_expr(repr),
                clause_params: self.lower_clause_params(cp),
                clause_constraints: self.lower_clause_constraints(cc),
            },
            hir::ItemKind::TypeAlias(target, cp, cc) => OwnedItemKind::TypeAlias {
                target: self.lower_expr(target),
                clause_params: self.lower_clause_params(cp),
                clause_constraints: self.lower_clause_constraints(cc),
            },
            hir::ItemKind::Trait(t) => OwnedItemKind::Trait(OwnedTraitDef {
                comptime_only: t.comptime_only,
                super_traits: t.super_traits.map(|e| self.lower_expr(e)),
                clause_params: self.lower_clause_params(t.clause_params),
                clause_constraints: self.lower_clause_constraints(t.clause_constraints),
                items: t.items.iter().filter_map(|o| self.owner_decl(*o)).collect(),
            }),
            hir::ItemKind::Impl(i) => OwnedItemKind::Impl(OwnedImplDef {
                is_comptime_phase: matches!(i.phase, hir::ImplementationPhase::Comptime),
                is_negative: i.is_negative,
                self_ty: self.lower_expr(i.self_ty),
                trait_ref: i.trait_ref.map(|e| self.lower_expr(e)),
                clause_params: self.lower_clause_params(i.clause_params),
                clause_constraints: self.lower_clause_constraints(i.clause_constraints),
                items: i.items.iter().filter_map(|o| self.owner_decl(*o)).collect(),
            }),
            hir::ItemKind::Const(ty, init) => OwnedItemKind::Const {
                ty: self.lower_expr(ty),
                init: self.lower_expr(init),
            },
            hir::ItemKind::Static(ty, init, is_mut) => OwnedItemKind::Static {
                ty: self.lower_expr(ty),
                init: init.map(|e| self.lower_expr(e)),
                is_mut: *is_mut,
            },
            hir::ItemKind::Mod(m) => OwnedItemKind::Mod {
                items: m.items.iter().filter_map(|o| self.owner_decl(*o)).collect(),
            },
            hir::ItemKind::ImplUse(iu) => {
                let targets: Vec<(u32, u32)> = iu
                    .targets
                    .iter()
                    .map(|(d, _)| {
                        let k = (d.pkg, d.index);
                        self.record_def(k);
                        k
                    })
                    .collect();
                OwnedItemKind::ImplUse { targets }
            }
            hir::ItemKind::Deriver(d) => OwnedItemKind::Deriver {
                params: d
                    .parameters
                    .iter()
                    .map(|p| self.lower_fn_param(p))
                    .collect(),
                trait_ref: self.lower_expr(d.trait_ref),
                clause_params: self.lower_clause_params(d.clause_params),
                clause_constraints: self.lower_clause_constraints(d.clause_constraints),
                body: self.lower_body(d.body),
            },
            hir::ItemKind::Derive(d) => OwnedItemKind::Derive {
                is_comptime: matches!(d.phase, hir::ImplementationPhase::Comptime),
                targets: d
                    .targets
                    .iter()
                    .map(|t| self.lower_expr(t.trait_ref))
                    .collect(),
                strategies: d
                    .targets
                    .iter()
                    .map(|t| t.strategy.map(|e| self.lower_expr(e)))
                    .collect(),
                self_ty: self.lower_expr(d.self_ty),
                clause_params: self.lower_clause_params(d.clause_params),
                clause_constraints: self.lower_clause_constraints(d.clause_constraints),
            },
            _ => OwnedItemKind::Other,
        }
    }

    fn lower_fn_sig(&mut self, sig: &hir::FnSig<'hir>) -> OwnedFnSig {
        OwnedFnSig {
            params: sig.params.iter().map(|p| self.lower_fn_param(p)).collect(),
            return_ty: sig.return_ty.map(|e| self.lower_expr(e)),
            return_bind: sig.return_bind.map(|id| id.name.to_string()),
            return_binding_local: sig.return_binding.map(|h| h.local_id.raw()),
            modifiers: OwnedFnModifiers {
                is_test: sig.modifiers.is_test,
                is_test_template: sig.modifiers.is_test_template,
                is_function_template: sig.modifiers.is_function_template,
                is_inline: sig.modifiers.is_inline,
                is_quote: sig.modifiers.is_quote,
                is_normal_form_head: sig.modifiers.is_normal_form_head,
                is_pure: sig.modifiers.is_pure,
                is_comptime: sig.modifiers.is_comptime,
                is_unsafe: sig.modifiers.is_unsafe,
                is_spec: sig.modifiers.is_spec,
                is_verified: sig.modifiers.is_verified,
            },
            clause_params: self.lower_clause_params(sig.clause_params),
            clause_constraints: self.lower_clause_constraints(sig.clause_constraints),
            span: span_to_source_span(sig.span),
        }
    }

    fn lower_fn_param(&mut self, p: &hir::common::FnParam<'hir>) -> OwnedFnParam {
        OwnedFnParam {
            local_id: p.hir_id.local_id.raw(),
            name: p.name.name.to_string(),
            index: p.index,
            ty: self.lower_ty_param(&p.ty),
            span: span_to_source_span(p.span),
        }
    }

    fn lower_ty_param(&mut self, tp: &hir::common::TyParam<'hir>) -> OwnedTyParam {
        let kind = match &tp.kind {
            hir::common::TyParamKind::PositionalDependencyCatched(ident, expr) => {
                OwnedTyParamKind::PositionalDependencyCatched(
                    ident.name.to_string(),
                    self.lower_expr(expr),
                )
            }
            hir::common::TyParamKind::Positional(expr) => {
                OwnedTyParamKind::Positional(self.lower_expr(expr))
            }
            hir::common::TyParamKind::Optional(ident, ty, def) => OwnedTyParamKind::Optional(
                ident.name.to_string(),
                self.lower_expr(ty),
                self.lower_expr(def),
            ),
            hir::common::TyParamKind::Varadic(ident, expr) => {
                OwnedTyParamKind::Variadic(ident.name.to_string(), self.lower_expr(expr))
            }
            hir::common::TyParamKind::Itself { is_ref } => {
                OwnedTyParamKind::Itself { is_ref: *is_ref }
            }
            hir::common::TyParamKind::Case(pat) => OwnedTyParamKind::Case(self.lower_pat(pat)),
        };
        OwnedTyParam {
            local_id: tp.hir_id.local_id.raw(),
            kind,
            flags: tp.flags,
            span: span_to_source_span(tp.span),
        }
    }

    fn lower_clause_params(&mut self, params: &[hir::ClauseParam<'hir>]) -> Vec<OwnedClauseParam> {
        params
            .iter()
            .map(|cp| {
                let is_quote = cp.kind.is_quote();
                let kind = match cp.kind.unquoted() {
                    hir::ClauseParamKind::Type(_) => OwnedClauseParamKind::Type,
                    hir::ClauseParamKind::Positional(_, e) => {
                        OwnedClauseParamKind::Positional(self.lower_expr(e))
                    }
                    hir::ClauseParamKind::Optional(_, ty, def) => {
                        OwnedClauseParamKind::Optional(self.lower_expr(ty), self.lower_expr(def))
                    }
                    hir::ClauseParamKind::Varadic(_, e) => {
                        OwnedClauseParamKind::Variadic(self.lower_expr(e))
                    }
                    hir::ClauseParamKind::TraitBound(_, e) => {
                        OwnedClauseParamKind::TraitBound(self.lower_expr(e))
                    }
                    hir::ClauseParamKind::Quote(_) => unreachable!("unquoted"),
                };
                let def_id = cp.definition.map(|d| (d.pkg, d.index));
                if let Some(dk) = def_id {
                    self.record_def(dk);
                }
                OwnedClauseParam {
                    local_id: cp.hir_id.local_id.raw(),
                    def_id,
                    name: cp.name.name.to_string(),
                    is_quote,
                    kind,
                    span: span_to_source_span(cp.span),
                }
            })
            .collect()
    }

    fn lower_clause_constraints(
        &mut self,
        constraints: &[hir::ClauseConstraint<'hir>],
    ) -> Vec<OwnedClauseConstraint> {
        constraints
            .iter()
            .map(|c| {
                let kind = match &c.kind {
                    hir::ClauseConstraintKind::Requires(e) => {
                        OwnedClauseConstraintKind::Requires(self.lower_expr(e))
                    }
                    hir::ClauseConstraintKind::Ensures(e) => {
                        OwnedClauseConstraintKind::Ensures(self.lower_expr(e))
                    }
                    hir::ClauseConstraintKind::Decreases(e) => {
                        OwnedClauseConstraintKind::Decreases(self.lower_expr(e))
                    }
                    hir::ClauseConstraintKind::Outcome(hir::OutcomeExpr::Unconditional(e)) => {
                        OwnedClauseConstraintKind::OutcomeUnconditional(self.lower_expr(e))
                    }
                    hir::ClauseConstraintKind::Outcome(hir::OutcomeExpr::Cases(cases)) => {
                        OwnedClauseConstraintKind::OutcomeCases(
                            cases
                                .iter()
                                .map(|oc| OwnedOutcomeCase {
                                    label: oc.label.map(|l| l.name.to_string()),
                                    condition: oc.condition.map(|e| self.lower_expr(e)),
                                    effect: self.lower_expr(oc.effect),
                                    span: span_to_source_span(oc.span),
                                })
                                .collect(),
                        )
                    }
                };
                OwnedClauseConstraint {
                    label: c.label.map(|l| l.name.to_string()),
                    kind,
                    span: span_to_source_span(c.span),
                }
            })
            .collect()
    }

    fn lower_field_def(&mut self, f: &hir::FieldDef<'hir>) -> OwnedFieldDef {
        let visibility = match self.pkg_hir.field_visibility(f.hir_id) {
            hir::Visibility::Package => 0,
            hir::Visibility::Public => 1,
            hir::Visibility::Private => 2,
        };
        OwnedFieldDef {
            local_id: f.hir_id.local_id.raw(),
            name: f.ident.name.to_string(),
            ty: self.lower_expr(f.ty),
            default: f.default.map(|e| self.lower_expr(e)),
            visibility,
            span: span_to_source_span(f.span),
        }
    }

    fn lower_variants_into(
        &mut self,
        prefix: &str,
        variants: &[hir::Variant<'hir>],
        out: &mut Vec<OwnedVariant>,
    ) {
        for v in variants {
            let full_name = if prefix.is_empty() {
                v.ident.name.to_string()
            } else {
                format!("{prefix}.{}", v.ident.name)
            };
            if let hir::VariantKind::SubEnum(children) = &v.kind {
                self.lower_variants_into(&full_name, children, out);
                continue;
            }
            let kind = match &v.kind {
                hir::VariantKind::Unit => OwnedVariantKind::Unit,
                hir::VariantKind::Tuple(exprs) => {
                    OwnedVariantKind::Tuple(exprs.iter().map(|e| self.lower_expr(e)).collect())
                }
                hir::VariantKind::Struct(fields) => OwnedVariantKind::Struct(
                    fields.iter().map(|f| self.lower_field_def(f)).collect(),
                ),
                hir::VariantKind::Const(e) => OwnedVariantKind::Const(self.lower_expr(e)),
                hir::VariantKind::Pattern(p) => OwnedVariantKind::Pattern(self.lower_pat(p)),
                hir::VariantKind::SubEnum(_) => unreachable!(),
            };
            out.push(OwnedVariant {
                local_id: v.hir_id.local_id.raw(),
                name: full_name,
                kind,
                span: span_to_source_span(v.span),
            });
        }
    }

    fn lower_body(&mut self, body_id: hir::BodyId) -> OwnedBodyId {
        if let Some(&existing) = self.body_map.get(&body_id) {
            return existing;
        }
        let Some(body) = self.pkg_hir.body(body_id) else {
            return OwnedBodyId::NONE;
        };
        let params: Vec<OwnedBodyParam> = body
            .params
            .iter()
            .map(|p| OwnedBodyParam {
                local_id: p.hir_id.local_id.raw(),
                name: p.name.name.to_string(),
                ty: self.lower_ty_param(&p.ty),
                span: span_to_source_span(p.span),
            })
            .collect();
        let value = self.lower_expr(body.value);
        let id = OwnedBodyId(self.out.bodies.len() as u32);
        self.out.bodies.push(OwnedBody { params, value });
        self.body_map.insert(body_id, id);
        id
    }

    fn lower_block(&mut self, block: &hir::Block<'hir>) -> OwnedBlock {
        OwnedBlock {
            local_id: block.hir_id.local_id.raw(),
            stmts: block.stmts.iter().map(|e| self.lower_expr(e)).collect(),
            expr: block.expr.map(|e| self.lower_expr(e)),
            span: span_to_source_span(block.span),
        }
    }

    fn lower_args(&mut self, args: &[hir::common::Arg<'hir>]) -> Vec<OwnedArg> {
        args.iter()
            .map(|a| match a {
                hir::common::Arg::Positional(e) => OwnedArg::Positional(self.lower_expr(e)),
                hir::common::Arg::Named(id, e) => {
                    OwnedArg::Named(id.name.to_string(), self.lower_expr(e))
                }
                hir::common::Arg::Expand(e) => OwnedArg::Expand(self.lower_expr(e)),
                hir::common::Arg::Implicit(e) => OwnedArg::Implicit(self.lower_expr(e)),
                hir::common::Arg::PostLambda(e) => OwnedArg::PostLambda(self.lower_expr(e)),
            })
            .collect()
    }

    fn lower_pat_arms(&mut self, arms: &[hir::PatternArm<'hir>]) -> Vec<OwnedPatternArm> {
        arms.iter()
            .map(|a| OwnedPatternArm {
                pat: self.lower_pat(&a.pat),
                guard: a.guard.map(|e| self.lower_expr(e)),
                body: self.lower_expr(a.body),
                span: span_to_source_span(a.span),
            })
            .collect()
    }

    fn lower_expr(&mut self, expr: &hir::Expr<'hir>) -> OwnedExprId {
        let kind = match &expr.kind {
            hir::ExprKind::Lit(lit) => OwnedExprKind::Lit(match &lit.kind {
                hir::LitKind::Integer(s) => OwnedLit::Integer(s.clone()),
                hir::LitKind::Float(s) => OwnedLit::Float(s.clone()),
                hir::LitKind::String(s) => OwnedLit::String(s.clone()),
                hir::LitKind::Bool(b) => OwnedLit::Bool(*b),
                hir::LitKind::Char(c) => OwnedLit::Char(*c),
                hir::LitKind::Symbol(s) => OwnedLit::Symbol(s.to_string()),
            }),
            hir::ExprKind::LiteralConversion { literal, suffix } => {
                OwnedExprKind::LiteralConversion {
                    literal: self.lower_expr(literal),
                    suffix: suffix.name.to_string(),
                }
            }
            hir::ExprKind::Unit => OwnedExprKind::Unit,
            hir::ExprKind::Null => OwnedExprKind::Null,
            hir::ExprKind::Undefined => OwnedExprKind::Undefined,
            hir::ExprKind::Builtin(sym) => OwnedExprKind::Builtin(sym.to_string()),
            hir::ExprKind::UnresolvedIdent(sym) => OwnedExprKind::UnresolvedIdent(sym.to_string()),
            hir::ExprKind::ResolvedLocal(sym, hid) => {
                OwnedExprKind::ResolvedLocal(sym.to_string(), hid.local_id.raw())
            }
            hir::ExprKind::ResolvedFnParam(sym, hid) => {
                OwnedExprKind::ResolvedFnParam(sym.to_string(), hid.local_id.raw())
            }
            hir::ExprKind::ResolvedClauseParam(sym, did) => {
                let dk = (did.pkg, did.index);
                self.record_def(dk);
                OwnedExprKind::ResolvedClauseParam(sym.to_string(), dk)
            }
            hir::ExprKind::ResolvedDef {
                name,
                has_clause_param,
                def_id,
            } => {
                let dk = (def_id.pkg, def_id.index);
                self.record_def(dk);
                OwnedExprKind::ResolvedDef {
                    name: name.to_string(),
                    has_clause_param: *has_clause_param,
                    def_id: dk,
                }
            }
            hir::ExprKind::ResolvedLoopLabel(sym, hid) => {
                OwnedExprKind::ResolvedLoopLabel(sym.to_string(), hid.local_id.raw())
            }
            hir::ExprKind::Path(p) => {
                let res = p.res.map(|d| (d.pkg, d.index));
                if let Some(dk) = res {
                    self.record_def(dk);
                }
                OwnedExprKind::Path {
                    segments: p
                        .segments
                        .iter()
                        .map(|s| OwnedPathSegment {
                            name: s.ident.name.to_string(),
                            args: self.lower_args(s.args),
                        })
                        .collect(),
                    res,
                }
            }
            hir::ExprKind::SelfValue => OwnedExprKind::SelfValue,
            hir::ExprKind::Projection(base, id) => {
                OwnedExprKind::Projection(self.lower_expr(base), id.name.to_string())
            }
            hir::ExprKind::ExtendedApplication(callee, args) => {
                let head = self.lower_expr(callee);
                let mut entries = self.lower_args(args);
                for entry in &mut entries {
                    if let OwnedArg::Named(name, expr) = entry {
                        *entry = OwnedArg::Property(std::mem::take(name), *expr);
                    }
                }
                OwnedExprKind::ExtendedApplication(head, entries)
            }
            hir::ExprKind::Application(callee, args) => {
                OwnedExprKind::Application(self.lower_expr(callee), self.lower_args(args))
            }
            hir::ExprKind::NFApplication(callee, args) => {
                OwnedExprKind::NFApplication(self.lower_expr(callee), self.lower_args(args))
            }
            hir::ExprKind::Index(base, args) => {
                OwnedExprKind::Index(self.lower_expr(base), self.lower_args(args))
            }
            hir::ExprKind::Binary(op, l, r) => {
                OwnedExprKind::Binary(lower_binop(*op), self.lower_expr(l), self.lower_expr(r))
            }
            hir::ExprKind::Unary(op, e) => {
                OwnedExprKind::Unary(lower_unop(*op), self.lower_expr(e))
            }
            hir::ExprKind::If(c, t, e) => OwnedExprKind::If(
                self.lower_expr(c),
                self.lower_block(t),
                e.map(|el| self.lower_expr(el)),
            ),
            hir::ExprKind::When(arms) => OwnedExprKind::When(
                arms.iter()
                    .map(|a| OwnedCondArm {
                        cond: a.cond.map(|c| self.lower_expr(c)),
                        body: self.lower_expr(a.body),
                        span: span_to_source_span(a.span),
                    })
                    .collect(),
            ),
            hir::ExprKind::InlineControl(e) => OwnedExprKind::InlineControl(self.lower_expr(e)),
            hir::ExprKind::InlineIf {
                cond,
                then_expr,
                else_expr,
            } => OwnedExprKind::InlineIf {
                cond: self.lower_expr(cond),
                then_expr: self.lower_expr(then_expr),
                else_expr: else_expr.map(|e| self.lower_expr(e)),
            },
            hir::ExprKind::Block(b) => OwnedExprKind::Block(self.lower_block(b)),
            hir::ExprKind::UnsafeBlock(b) => OwnedExprKind::UnsafeBlock(self.lower_block(b)),
            hir::ExprKind::ComptimeBlock(b) => OwnedExprKind::ComptimeBlock(self.lower_block(b)),
            hir::ExprKind::Loop(b) => OwnedExprKind::Loop(self.lower_block(b)),
            hir::ExprKind::Match(scrut, arms) => {
                OwnedExprKind::Match(self.lower_expr(scrut), self.lower_pat_arms(arms))
            }
            hir::ExprKind::Let(decl) => OwnedExprKind::Let(OwnedLetDecl {
                local_id: decl.hir_id.local_id.raw(),
                mutable: decl.mutable,
                comptime: decl.comptime,
                pat: self.lower_pat(&decl.pattern),
                guard: decl.guard.map(|e| self.lower_expr(e)),
                otherwise: decl.otherwise.map(|e| self.lower_expr(e)),
                ty: decl.ty.map(|e| self.lower_expr(e)),
                init: decl.init.map(|e| self.lower_expr(e)),
                span: span_to_source_span(decl.span),
            }),
            hir::ExprKind::Semi(e) => OwnedExprKind::Semi(self.lower_expr(e)),
            hir::ExprKind::Assign(l, r) => {
                OwnedExprKind::Assign(self.lower_expr(l), self.lower_expr(r))
            }
            hir::ExprKind::AssignOp(op, l, r) => {
                OwnedExprKind::AssignOp(lower_binop(*op), self.lower_expr(l), self.lower_expr(r))
            }
            hir::ExprKind::Return(opt) => OwnedExprKind::Return(opt.map(|e| self.lower_expr(e))),
            hir::ExprKind::Break(id) => OwnedExprKind::Break(id.name.to_string(), None),
            hir::ExprKind::BreakTo(hid) => {
                OwnedExprKind::Break(String::new(), Some(hid.local_id.raw()))
            }
            hir::ExprKind::Continue(id) => OwnedExprKind::Continue(id.name.to_string(), None),
            hir::ExprKind::ContinueTo(hid) => {
                OwnedExprKind::Continue(String::new(), Some(hid.local_id.raw()))
            }
            hir::ExprKind::Ref(e) => OwnedExprKind::Ref(self.lower_expr(e)),
            hir::ExprKind::Deref(e) => OwnedExprKind::Deref(self.lower_expr(e)),
            hir::ExprKind::Tuple(es) => {
                OwnedExprKind::Tuple(es.iter().map(|e| self.lower_expr(e)).collect())
            }
            hir::ExprKind::List(es) => {
                OwnedExprKind::List(es.iter().map(|e| self.lower_expr(e)).collect())
            }
            hir::ExprKind::Object(entries) => OwnedExprKind::Object(
                entries
                    .iter()
                    .map(|ent| match ent {
                        hir::expr::ObjectEntry::Value(e) => {
                            OwnedObjectEntry::Value(self.lower_expr(e))
                        }
                        hir::expr::ObjectEntry::Property(f) => OwnedObjectEntry::Property(
                            f.ident.name.to_string(),
                            self.lower_expr(f.expr),
                            span_to_source_span(f.span),
                        ),
                    })
                    .collect(),
            ),
            hir::ExprKind::Closure(params, ret, body_id) => OwnedExprKind::Closure {
                params: params
                    .iter()
                    .map(|p| OwnedClosureParam {
                        local_id: p.hir_id.local_id.raw(),
                        pat: self.lower_pat(&p.pat),
                        ty: p.ty.map(|t| self.lower_expr(t)),
                        span: span_to_source_span(p.span),
                    })
                    .collect(),
                ret_ty: ret.map(|t| self.lower_expr(t)),
                body: self.lower_body(*body_id),
            },
            hir::ExprKind::Cast(e, ty) => {
                OwnedExprKind::Cast(self.lower_expr(e), self.lower_expr(ty))
            }
            hir::ExprKind::DynCast(e, ty) => {
                OwnedExprKind::DynCast(self.lower_expr(e), self.lower_expr(ty))
            }
            hir::ExprKind::OptionPropagate(e) => OwnedExprKind::OptionPropagate(self.lower_expr(e)),
            hir::ExprKind::ErrorNew(e) => OwnedExprKind::ErrorNew(self.lower_expr(e)),
            hir::ExprKind::ErrorPropagate(e) => OwnedExprKind::ErrorPropagate(self.lower_expr(e)),
            hir::ExprKind::ErrorHandle {
                value,
                before,
                arms,
                after,
            } => OwnedExprKind::ErrorHandle {
                value: self.lower_expr(value),
                before: before.map(|a| {
                    Box::new(OwnedPatternArm {
                        pat: self.lower_pat(&a.pat),
                        guard: a.guard.map(|e| self.lower_expr(e)),
                        body: self.lower_expr(a.body),
                        span: span_to_source_span(a.span),
                    })
                }),
                arms: self.lower_pat_arms(arms),
                after: after.map(|a| {
                    Box::new(OwnedPatternArm {
                        pat: self.lower_pat(&a.pat),
                        guard: a.guard.map(|e| self.lower_expr(e)),
                        body: self.lower_expr(a.body),
                        span: span_to_source_span(a.span),
                    })
                }),
            },
            hir::ExprKind::EffectRequest(e) => OwnedExprKind::EffectRequest(self.lower_expr(e)),
            hir::ExprKind::EffectHandle(comp, arms) => {
                OwnedExprKind::EffectHandle(self.lower_expr(comp), self.lower_pat_arms(arms))
            }
            hir::ExprKind::Resume(opt) => OwnedExprKind::Resume(opt.map(|e| self.lower_expr(e))),
            hir::ExprKind::CodeQuote(e, subs) => OwnedExprKind::CodeQuote(
                self.lower_expr(e),
                subs.iter()
                    .map(|s| OwnedCodeSub {
                        port: s.port.name.to_string(),
                        binding: self.lower_expr(s.binding),
                    })
                    .collect(),
            ),
            hir::ExprKind::CodePatternQuote(p, subs) => OwnedExprKind::CodePatternQuote(
                self.lower_pat(p),
                subs.iter()
                    .map(|s| OwnedCodeSub {
                        port: s.port.name.to_string(),
                        binding: self.lower_expr(s.binding),
                    })
                    .collect(),
            ),
            hir::ExprKind::CodeSplice(e, subs) => OwnedExprKind::CodeSplice(
                self.lower_expr(e),
                subs.iter()
                    .map(|s| OwnedCodeSub {
                        port: s.port.name.to_string(),
                        binding: self.lower_expr(s.binding),
                    })
                    .collect(),
            ),
            hir::ExprKind::ContextualExprType(ctx, res) => OwnedExprKind::ContextualExprType(
                ctx.iter()
                    .map(|b| OwnedCodeCtxBinding {
                        local_id: b.hir_id.local_id.raw(),
                        name: b.name.name.to_string(),
                        ty: self.lower_expr(b.ty),
                        default: b.default.map(|e| self.lower_expr(e)),
                    })
                    .collect(),
                self.lower_expr(res),
            ),
            hir::ExprKind::UnsafeContextualExprType(ctx, res) => {
                OwnedExprKind::UnsafeContextualExprType(
                    ctx.iter()
                        .map(|b| OwnedCodeCtxBinding {
                            local_id: b.hir_id.local_id.raw(),
                            name: b.name.name.to_string(),
                            ty: self.lower_expr(b.ty),
                            default: b.default.map(|e| self.lower_expr(e)),
                        })
                        .collect(),
                    self.lower_expr(res),
                )
            }
            hir::ExprKind::ContextualPatternType(subj, ctx) => {
                OwnedExprKind::ContextualPatternType(
                    self.lower_expr(subj),
                    ctx.iter()
                        .map(|b| OwnedCodeCtxBinding {
                            local_id: b.hir_id.local_id.raw(),
                            name: b.name.name.to_string(),
                            ty: self.lower_expr(b.ty),
                            default: b.default.map(|e| self.lower_expr(e)),
                        })
                        .collect(),
                )
            }
            hir::ExprKind::Assumes(e) => OwnedExprKind::Assumes(self.lower_expr(e)),
            hir::ExprKind::Asserts(e) => OwnedExprKind::Asserts(self.lower_expr(e)),
            hir::ExprKind::Invariant(e) => OwnedExprKind::Invariant(self.lower_expr(e)),
            hir::ExprKind::Decreases(e) => OwnedExprKind::Decreases(self.lower_expr(e)),
            hir::ExprKind::TakeCell(e) => OwnedExprKind::TakeCell(self.lower_expr(e)),
            hir::ExprKind::TakeRefCell { target, range } => OwnedExprKind::TakeRefCell {
                target: self.lower_expr(target),
                range: range.map(|e| self.lower_expr(e)),
            },
            hir::ExprKind::TakeReach(e) => OwnedExprKind::TakeReach(self.lower_expr(e)),
            hir::ExprKind::TakeCallOutcomes(e) => {
                OwnedExprKind::TakeCallOutcomes(self.lower_expr(e))
            }
            hir::ExprKind::TakeDropOutcomes(e) => {
                OwnedExprKind::TakeDropOutcomes(self.lower_expr(e))
            }
            hir::ExprKind::TakeCallView(e) => OwnedExprKind::TakeCallView(self.lower_expr(e)),
            hir::ExprKind::TakeBitVec(e) => OwnedExprKind::TakeBitVec(self.lower_expr(e)),
            hir::ExprKind::TakeIntrinsic(e) => OwnedExprKind::TakeIntrinsic(self.lower_expr(e)),
            hir::ExprKind::TakeTagName(e) => OwnedExprKind::TakeTagName(self.lower_expr(e)),
            hir::ExprKind::TakeAttribute(e) => OwnedExprKind::TakeAttribute(self.lower_expr(e)),
            hir::ExprKind::TakeOld(e) => OwnedExprKind::TakeOld(self.lower_expr(e)),
            hir::ExprKind::TypeOf(e) => OwnedExprKind::TypeOf(self.lower_expr(e)),
            hir::ExprKind::TyPtr(e) => OwnedExprKind::TyPtr(self.lower_expr(e)),
            hir::ExprKind::TyOptional(e) => OwnedExprKind::TyOptional(self.lower_expr(e)),
            hir::ExprKind::TyTraitObject(e) => OwnedExprKind::TyTraitObject(self.lower_expr(e)),
            hir::ExprKind::LiftType(e) => OwnedExprKind::LiftType(self.lower_expr(e)),
            hir::ExprKind::TyFn(ps) => OwnedExprKind::TyFn {
                is_comptime: false,
                is_pure: false,
                is_unsafe: false,
                is_nf: false,
                params: ps.iter().map(|p| self.lower_ty_param(p)).collect(),
            },
            hir::ExprKind::TyComptimeFn(ps) => OwnedExprKind::TyFn {
                is_comptime: true,
                is_pure: false,
                is_unsafe: false,
                is_nf: false,
                params: ps.iter().map(|p| self.lower_ty_param(p)).collect(),
            },
            hir::ExprKind::TyModifiedFn(mods, ps) => OwnedExprKind::TyFn {
                is_comptime: mods.is_comptime,
                is_pure: mods.is_pure,
                is_unsafe: mods.is_unsafe,
                is_nf: false,
                params: ps.iter().map(|p| self.lower_ty_param(p)).collect(),
            },
            hir::ExprKind::TyNFFn(ps) => OwnedExprKind::TyFn {
                is_comptime: true,
                is_pure: true,
                is_unsafe: false,
                is_nf: true,
                params: ps.iter().map(|p| self.lower_ty_param(p)).collect(),
            },
            hir::ExprKind::TyFnArrow(lhs, rhs) => {
                OwnedExprKind::TyFnArrow(self.lower_expr(lhs), self.lower_expr(rhs))
            }
            hir::ExprKind::TyClosure(env, sig) => {
                OwnedExprKind::TyClosure(self.lower_expr(env), self.lower_expr(sig))
            }
            hir::ExprKind::TyClosureEnvironment(bindings) => OwnedExprKind::TyClosureEnvironment(
                bindings
                    .iter()
                    .map(|b| (b.name.name.as_str().to_string(), self.lower_expr(b.ty)))
                    .collect(),
            ),
            hir::ExprKind::ErrorQualifiedType(e, t) => {
                OwnedExprKind::ErrorQualifiedType(self.lower_expr(e), self.lower_expr(t))
            }
            hir::ExprKind::EffectQualifiedType(e, t) => {
                OwnedExprKind::EffectQualifiedType(self.lower_expr(e), self.lower_expr(t))
            }
            hir::ExprKind::ReachabilityQualifiedType { targets, inner } => {
                OwnedExprKind::ReachabilityQualifiedType {
                    targets: targets.iter().map(|e| self.lower_expr(e)).collect(),
                    inner: self.lower_expr(inner),
                }
            }
            hir::ExprKind::TraitBound(s, t) => {
                OwnedExprKind::TraitBound(self.lower_expr(s), self.lower_expr(t))
            }
            hir::ExprKind::TyPlaceholder => OwnedExprKind::TyPlaceholder,
            hir::ExprKind::TyNoReturn => OwnedExprKind::TyNoReturn,
            hir::ExprKind::TyVoid => OwnedExprKind::TyVoid,
            hir::ExprKind::TyAny => OwnedExprKind::TyAny,
            hir::ExprKind::TyType => OwnedExprKind::TyType,
            hir::ExprKind::TySelf => OwnedExprKind::TySelf,
            hir::ExprKind::Item(owner) => {
                let decl = self.owner_decl(*owner).unwrap_or(DeclId(u32::MAX));
                OwnedExprKind::Item(decl)
            }
            hir::ExprKind::Range {
                start,
                end,
                inclusive,
            } => OwnedExprKind::Range {
                start: start.map(|e| self.lower_expr(e)),
                end: end.map(|e| self.lower_expr(e)),
                inclusive: *inclusive,
            },
            hir::ExprKind::For {
                label,
                pat,
                guard,
                iter,
                body,
            } => OwnedExprKind::For {
                label: label.map(|id| id.name.to_string()),
                pat: self.lower_pat(pat),
                guard: guard.map(|e| self.lower_expr(e)),
                iter: self.lower_expr(iter),
                body: self.lower_block(body),
            },
            hir::ExprKind::InlineFor {
                label,
                pat,
                iter,
                body,
            } => OwnedExprKind::InlineFor {
                label: label.map(|id| id.name.to_string()),
                pat: self.lower_pat(pat),
                iter: self.lower_expr(iter),
                body: self.lower_expr(body),
            },
            hir::ExprKind::TakeTupleEnumerate(e) => {
                OwnedExprKind::TakeTupleEnumerate(self.lower_expr(e))
            }
            hir::ExprKind::TakeTupleIndexed(e) => {
                OwnedExprKind::TakeTupleIndexed(self.lower_expr(e))
            }
            hir::ExprKind::Defer(e) => OwnedExprKind::Defer(self.lower_expr(e)),
            hir::ExprKind::TacticParameter(index) => {
                OwnedExprKind::TacticParameter(u32::try_from(*index).unwrap_or(u32::MAX))
            }
            hir::ExprKind::PostLambdaBody(bid) => {
                OwnedExprKind::PostLambdaBody(self.lower_body(*bid))
            }
            hir::ExprKind::MultiDeref(e) => OwnedExprKind::MultiDeref(self.lower_expr(e)),
            hir::ExprKind::DstDeref(e) => OwnedExprKind::DstDeref(self.lower_expr(e)),
            hir::ExprKind::Attributed(a, t) => {
                OwnedExprKind::Attributed(self.lower_expr(a), self.lower_expr(t))
            }
            hir::ExprKind::HandlerApplication(e, h) => {
                OwnedExprKind::HandlerApplication(self.lower_expr(e), self.lower_expr(h))
            }
            hir::ExprKind::Await(e) => OwnedExprKind::Await(self.lower_expr(e)),
            hir::ExprKind::RefinedType { requirement, base } => OwnedExprKind::RefinedType {
                requirement: self.lower_expr(requirement),
                base: self.lower_expr(base),
            },
            hir::ExprKind::RefinementSubject => OwnedExprKind::TySelf,
            hir::ExprKind::RefinementValueSubject => OwnedExprKind::RefinementValueSubject,
            _ => OwnedExprKind::Invalid,
        };
        let id = OwnedExprId(self.out.exprs.len() as u32);
        self.out.exprs.push(OwnedExpr {
            local_id: expr.hir_id.local_id.raw(),
            owner_raw: expr.hir_id.owner.def_id.raw(),
            span: span_to_source_span(expr.span),
            kind,
        });
        id
    }

    fn lower_pat(&mut self, pat: &hir::Pattern<'hir>) -> OwnedPatId {
        let kind = match &pat.kind {
            hir::PatternKind::Wild => OwnedPatternKind::Wild,
            hir::PatternKind::Binding(mode, ident, sub) => OwnedPatternKind::Binding {
                by_ref: matches!(mode, hir::BindingMode::ByRef),
                name: ident.name.to_string(),
                sub: sub.map(|p| self.lower_pat(p)),
            },
            hir::PatternKind::Const(e) => OwnedPatternKind::Const(self.lower_expr(e)),
            hir::PatternKind::Comptime(e) => OwnedPatternKind::Comptime(self.lower_expr(e)),
            hir::PatternKind::Tuple(ps) => {
                OwnedPatternKind::Tuple(ps.iter().map(|p| self.lower_pat(p)).collect())
            }
            hir::PatternKind::Struct(head, fields, has_rest) => OwnedPatternKind::Struct {
                head: self.lower_pat(head),
                fields: fields
                    .iter()
                    .map(|f| OwnedFieldPat {
                        name: f.ident.name.to_string(),
                        pat: self.lower_pat(&f.pat),
                        span: span_to_source_span(f.span),
                    })
                    .collect(),
                has_rest: *has_rest,
            },
            hir::PatternKind::List(elems, rest) => OwnedPatternKind::List {
                elems: elems.iter().map(|p| self.lower_pat(p)).collect(),
                rest: rest.map(|p| self.lower_pat(p)),
            },
            hir::PatternKind::AppTuple(head, args) => OwnedPatternKind::AppTuple(
                self.lower_pat(head),
                args.iter().map(|p| self.lower_pat(p)).collect(),
            ),
            hir::PatternKind::AppStruct(head, fields) => OwnedPatternKind::AppStruct(
                self.lower_pat(head),
                fields
                    .iter()
                    .map(|f| OwnedFieldPat {
                        name: f.ident.name.to_string(),
                        pat: self.lower_pat(&f.pat),
                        span: span_to_source_span(f.span),
                    })
                    .collect(),
            ),
            hir::PatternKind::Projection(base, id) => {
                OwnedPatternKind::Projection(self.lower_pat(base), id.name.to_string())
            }
            hir::PatternKind::OptionSome(p) => OwnedPatternKind::OptionSome(self.lower_pat(p)),
            hir::PatternKind::OptionNull => OwnedPatternKind::OptionNull,
            hir::PatternKind::ErrorOk(p) => OwnedPatternKind::ErrorOk(self.lower_pat(p)),
            hir::PatternKind::ErrorErr(p) => OwnedPatternKind::ErrorErr(self.lower_pat(p)),
            hir::PatternKind::Or(ps) => {
                OwnedPatternKind::Or(ps.iter().map(|p| self.lower_pat(p)).collect())
            }
            hir::PatternKind::Guard(p, g) => {
                OwnedPatternKind::Guard(self.lower_pat(p), self.lower_expr(g))
            }
            hir::PatternKind::Then(p1, e, p2) => {
                OwnedPatternKind::Then(self.lower_pat(p1), self.lower_expr(e), self.lower_pat(p2))
            }
            hir::PatternKind::Typed(p, ty) => {
                OwnedPatternKind::Typed(self.lower_pat(p), self.lower_expr(ty))
            }
            hir::PatternKind::HandlerBind(p, cap) => {
                OwnedPatternKind::HandlerBind(self.lower_pat(p), self.lower_expr(cap))
            }
            hir::PatternKind::Range(s, e, bt) => OwnedPatternKind::Range {
                start: s.map(|x| self.lower_expr(x)),
                end: e.map(|x| self.lower_expr(x)),
                inclusive: matches!(bt, hir::pattern::BoundType::Inclusive),
            },
            hir::PatternKind::BitVec { radix, segments } => OwnedPatternKind::BitVec {
                radix: *radix,
                segments: segments
                    .iter()
                    .map(|seg| match seg {
                        hir::pattern::BitSegment::Literal { spelling, span } => {
                            OwnedBitSegment::Literal {
                                spelling: spelling.clone(),
                                span: span_to_source_span(*span),
                            }
                        }
                        hir::pattern::BitSegment::Typed { pattern, ty } => OwnedBitSegment::Typed {
                            pat: self.lower_pat(pattern),
                            ty: self.lower_expr(ty),
                        },
                        hir::pattern::BitSegment::Computed(e) => {
                            OwnedBitSegment::Computed(self.lower_expr(e))
                        }
                    })
                    .collect(),
            },
            hir::PatternKind::CodeSplice(expr, outputs) => OwnedPatternKind::CodeSplice {
                expr: self.lower_expr(expr),
                outputs: outputs
                    .iter()
                    .map(|o| {
                        (
                            o.port.name.to_string(),
                            o.name.name.to_string(),
                            o.hir_id.local_id.raw(),
                        )
                    })
                    .collect(),
            },
            hir::PatternKind::NormalForm(head, args) => OwnedPatternKind::NormalForm {
                head: self.lower_expr(head),
                args: args
                    .iter()
                    .map(|a| {
                        (
                            a.name.map(|n| n.name.to_string()),
                            self.lower_pat(&a.pattern),
                        )
                    })
                    .collect(),
            },
            hir::PatternKind::Ref(inner) => OwnedPatternKind::Ref(self.lower_pat(inner)),
            hir::PatternKind::Async(inner) => OwnedPatternKind::Async(self.lower_pat(inner)),
            hir::PatternKind::Not(inner) => OwnedPatternKind::Not(self.lower_pat(inner)),
            hir::PatternKind::Concat(lhs, rhs) => {
                OwnedPatternKind::Concat(self.lower_pat(lhs), self.lower_pat(rhs))
            }
            _ => OwnedPatternKind::Invalid,
        };
        let id = OwnedPatId(self.out.pats.len() as u32);
        self.out.pats.push(OwnedPattern {
            local_id: pat.hir_id.local_id.raw(),
            span: span_to_source_span(pat.span),
            kind,
        });
        id
    }
}

fn lower_binop(op: hir::BinOp) -> OwnedBinOp {
    match op {
        hir::BinOp::Add(p) => OwnedBinOp::Add(p),
        hir::BinOp::Sub(p) => OwnedBinOp::Sub(p),
        hir::BinOp::Mul(p) => OwnedBinOp::Mul(p),
        hir::BinOp::Div(p) => OwnedBinOp::Div(p),
        hir::BinOp::Rem(p) => OwnedBinOp::Rem(p),
        hir::BinOp::Eq => OwnedBinOp::Eq,
        hir::BinOp::Ne => OwnedBinOp::Ne,
        hir::BinOp::Lt(p) => OwnedBinOp::Lt(p),
        hir::BinOp::Gt(p) => OwnedBinOp::Gt(p),
        hir::BinOp::Le => OwnedBinOp::Le,
        hir::BinOp::Ge => OwnedBinOp::Ge,
        hir::BinOp::And => OwnedBinOp::And,
        hir::BinOp::Or => OwnedBinOp::Or,
        hir::BinOp::Implies => OwnedBinOp::Implies,
    }
}

fn lower_unop(op: hir::UnOp) -> OwnedUnOp {
    match op {
        hir::UnOp::Neg => OwnedUnOp::Neg,
        hir::UnOp::Not => OwnedUnOp::Not,
    }
}

// ── Deterministic `SrcHeaderHash` & `SrcBodyHash` Computation ───────────────

/// Compute deterministic 128-bit `(header_hash, body_hash, body_weight)` for an [`OwnedItem`],
/// ignoring absolute source byte offsets so whitespace/comment edits preserve Early Cutoff.
pub fn hash_owned_item(file: &OwnedFileHir, item: &OwnedItem) -> ([u8; 16], [u8; 16], u32) {
    let mut hh = Sha256::new();
    hh.update(b"fcu-src-header-v2:");
    let mut hash_attrs = |attrs: &[OwnedAttr]| {
        hh.update(&(attrs.len() as u32).to_le_bytes());
        for attr in attrs {
            let key = attr.config_key.as_deref().unwrap_or_default();
            hh.update(&(key.len() as u32).to_le_bytes());
            hh.update(key.as_bytes());
            hash_expr(&mut hh, file, attr.value);
        }
    };
    if let Some(attrs) = file
        .decl_to_item
        .get(&item.decl_id)
        .and_then(|idx| file.item_attrs.get(idx))
    {
        hash_attrs(attrs);
    }
    match &item.kind {
        OwnedItemKind::Struct(s) | OwnedItemKind::Union(s) => {
            for f in &s.fields {
                hash_attrs(
                    file.member_attrs
                        .get(&(item.owner_raw, f.local_id))
                        .map_or(&[], Vec::as_slice),
                );
            }
        }
        OwnedItemKind::Enum(e) => {
            for v in &e.variants {
                hash_attrs(
                    file.member_attrs
                        .get(&(item.owner_raw, v.local_id))
                        .map_or(&[], Vec::as_slice),
                );
            }
        }
        _ => {}
    }
    hh.update(item.name.as_bytes());
    hh.update(&[item.is_public as u8]);
    for wu in &item.where_uses {
        hh.update(b"wu:");
        hh.update(&wu.param_index.to_le_bytes());
        hh.update(&wu.constraint_index.to_le_bytes());
        if let Some((p, i)) = wu.target_def {
            hh.update(&[1]);
            hh.update(&p.to_le_bytes());
            hh.update(&i.to_le_bytes());
        } else {
            hh.update(&[0]);
        }
        hh.update(wu.path_text.as_bytes());
        if let Some(args) = &wu.explicit_args {
            hh.update(&[1]);
            hh.update(&(args.len() as u32).to_le_bytes());
            for a in args {
                match a {
                    OwnedArg::Positional(e)
                    | OwnedArg::Implicit(e)
                    | OwnedArg::Expand(e)
                    | OwnedArg::PostLambda(e) => {
                        let _ = hash_expr(&mut hh, file, *e);
                    }
                    OwnedArg::Named(n, e) | OwnedArg::Property(n, e) => {
                        hh.update(n.as_bytes());
                        let _ = hash_expr(&mut hh, file, *e);
                    }
                }
            }
        } else {
            hh.update(&[0]);
        }
        for r in &wu.renames {
            hh.update(r.from.as_bytes());
            hh.update(b"=");
            hh.update(r.to.as_bytes());
        }
    }
    let mut bh = Sha256::new();
    bh.update(b"fcu-src-body-v1:");
    let mut weight: u32 = 1;

    match &item.kind {
        OwnedItemKind::Fn(sig, body) | OwnedItemKind::Case(sig, body) => {
            hash_fn_sig(&mut hh, file, sig);
            if !body.is_none() {
                weight = hash_body(&mut bh, file, *body);
            }
        }
        OwnedItemKind::TestTemplateInstance {
            template,
            ports,
            body,
            ..
        } => {
            hh.update(b"test_tpl_inst");
            hash_expr(&mut hh, file, *template);
            for (pname, pid) in ports {
                hh.update(pname.as_bytes());
                hh.update(&pid.to_le_bytes());
            }
            if !body.is_none() {
                weight = hash_body(&mut bh, file, *body);
            }
        }
        OwnedItemKind::FunctionTemplateInstance {
            template,
            parameters,
            body,
            ..
        } => {
            hh.update(b"fn_tpl_inst");
            hash_expr(&mut hh, file, *template);
            for (pname, pid) in parameters {
                hh.update(pname.as_bytes());
                hh.update(&pid.to_le_bytes());
            }
            if !body.is_none() {
                weight = hash_body(&mut bh, file, *body);
            }
        }
        OwnedItemKind::WhereTemplate {
            clause_params,
            clause_constraints,
        } => {
            hh.update(b"where_template");
            hash_clause_params(&mut hh, file, clause_params);
            for cc in clause_constraints {
                match &cc.kind {
                    OwnedClauseConstraintKind::Requires(e) => {
                        hh.update(b"req");
                        let _ = hash_expr(&mut hh, file, *e);
                    }
                    OwnedClauseConstraintKind::Ensures(e) => {
                        hh.update(b"ens");
                        let _ = hash_expr(&mut hh, file, *e);
                    }
                    OwnedClauseConstraintKind::Decreases(e) => {
                        hh.update(b"dec");
                        let _ = hash_expr(&mut hh, file, *e);
                    }
                    OwnedClauseConstraintKind::OutcomeUnconditional(e) => {
                        hh.update(b"out");
                        let _ = hash_expr(&mut hh, file, *e);
                    }
                    OwnedClauseConstraintKind::OutcomeCases(cases) => {
                        hh.update(b"out_cases");
                        for case in cases {
                            if let Some(lbl) = &case.label {
                                hh.update(lbl.as_bytes());
                            }
                            if let Some(cond) = case.condition {
                                let _ = hash_expr(&mut hh, file, cond);
                            }
                            let _ = hash_expr(&mut hh, file, case.effect);
                        }
                    }
                }
            }
        }
        OwnedItemKind::FnDeclaration(sig) => {
            hh.update(b"fndecl");
            hash_fn_sig(&mut hh, file, sig);
        }
        OwnedItemKind::Effect(sig, mods) => {
            hh.update(b"effect");
            hh.update(&[
                mods.is_async as u8,
                mods.is_inline as u8,
                mods.is_direct_passing as u8,
            ]);
            hash_fn_sig(&mut hh, file, sig);
        }
        OwnedItemKind::Struct(s) => {
            hh.update(b"struct");
            for f in &s.fields {
                hh.update(f.name.as_bytes());
                hh.update(&[f.visibility]);
                hash_expr(&mut hh, file, f.ty);
                if let Some(d) = f.default {
                    weight += hash_expr(&mut bh, file, d);
                }
            }
            hash_clause_params(&mut hh, file, &s.clause_params);
        }
        OwnedItemKind::Union(u) => {
            hh.update(b"union");
            for f in &u.fields {
                hh.update(f.name.as_bytes());
                hh.update(&[f.visibility]);
                hash_expr(&mut hh, file, f.ty);
            }
            hash_clause_params(&mut hh, file, &u.clause_params);
        }
        OwnedItemKind::Enum(e) => {
            hh.update(b"enum");
            hh.update(&[e.is_intrinsic as u8]);
            for v in &e.variants {
                hh.update(v.name.as_bytes());
                match &v.kind {
                    OwnedVariantKind::Unit => hh.update(&[0]),
                    OwnedVariantKind::Tuple(ts) => {
                        hh.update(&[1]);
                        for &t in ts {
                            hash_expr(&mut hh, file, t);
                        }
                    }
                    OwnedVariantKind::Struct(fs) => {
                        hh.update(&[2]);
                        for f in fs {
                            hh.update(f.name.as_bytes());
                            hash_expr(&mut hh, file, f.ty);
                        }
                    }
                    OwnedVariantKind::Const(e) => {
                        hh.update(&[3]);
                        hash_expr(&mut hh, file, *e);
                    }
                    OwnedVariantKind::Pattern(p) => {
                        hh.update(&[4]);
                        hash_pat(&mut hh, file, *p);
                    }
                }
            }
            hash_clause_params(&mut hh, file, &e.clause_params);
        }
        OwnedItemKind::Newtype {
            repr,
            clause_params,
            ..
        } => {
            hh.update(b"newtype");
            hash_expr(&mut hh, file, *repr);
            hash_clause_params(&mut hh, file, clause_params);
        }
        OwnedItemKind::TypeAlias {
            target,
            clause_params,
            ..
        } => {
            hh.update(b"typealias");
            hash_expr(&mut hh, file, *target);
            hash_clause_params(&mut hh, file, clause_params);
        }
        OwnedItemKind::Trait(t) => {
            hh.update(b"trait");
            hh.update(&[t.comptime_only as u8]);
            if let Some(st) = t.super_traits {
                hash_expr(&mut hh, file, st);
            }
            hash_clause_params(&mut hh, file, &t.clause_params);
        }
        OwnedItemKind::Impl(i) => {
            hh.update(b"impl");
            hh.update(&[i.is_comptime_phase as u8]);
            hash_expr(&mut hh, file, i.self_ty);
            if let Some(tr) = i.trait_ref {
                hash_expr(&mut hh, file, tr);
            }
            hash_clause_params(&mut hh, file, &i.clause_params);
        }
        OwnedItemKind::Const { ty, init } => {
            hh.update(b"const");
            hash_expr(&mut hh, file, *ty);
            weight = hash_expr(&mut bh, file, *init);
        }
        OwnedItemKind::Static { ty, init, is_mut } => {
            hh.update(if *is_mut { b"static_var" } else { b"static" });
            hash_expr(&mut hh, file, *ty);
            if let Some(init) = init {
                weight = hash_expr(&mut bh, file, *init);
            }
        }
        OwnedItemKind::Associated(a) => {
            hh.update(b"assoc");
            hash_expr(&mut hh, file, a.ty);
            if let Some(d) = a.default {
                weight = hash_expr(&mut bh, file, d);
            }
        }
        OwnedItemKind::ComptimeBlock(body) => {
            hh.update(b"comptime-block");
            if !body.is_none() {
                weight = hash_body(&mut bh, file, *body);
            }
        }
        _ => {
            hh.update(b"other");
        }
    }

    let h_full = hh.finalize();
    let b_full = bh.finalize();
    let mut h16 = [0u8; 16];
    let mut b16 = [0u8; 16];
    h16.copy_from_slice(&h_full[..16]);
    b16.copy_from_slice(&b_full[..16]);
    (h16, b16, weight.max(1))
}

fn hash_fn_sig(h: &mut Sha256, file: &OwnedFileHir, sig: &OwnedFnSig) {
    let m = sig.modifiers;
    h.update(&[
        m.is_test as u8,
        m.is_inline as u8,
        m.is_quote as u8,
        m.is_normal_form_head as u8,
        m.is_pure as u8,
        m.is_comptime as u8,
        m.is_unsafe as u8,
        m.is_spec as u8,
        m.is_verified as u8,
    ]);
    for p in &sig.params {
        h.update(p.name.as_bytes());
        h.update(&p.ty.flags.to_le_bytes());
        hash_ty_param_kind(h, file, &p.ty.kind);
    }
    if let Some(ret) = sig.return_ty {
        h.update(&[1]);
        hash_expr(h, file, ret);
    } else {
        h.update(&[0]);
    }
    hash_clause_params(h, file, &sig.clause_params);
    for c in &sig.clause_constraints {
        match &c.kind {
            OwnedClauseConstraintKind::Requires(e) => {
                h.update(&[1]);
                hash_expr(h, file, *e);
            }
            OwnedClauseConstraintKind::Ensures(e) => {
                h.update(&[2]);
                hash_expr(h, file, *e);
            }
            OwnedClauseConstraintKind::Decreases(e) => {
                h.update(&[3]);
                hash_expr(h, file, *e);
            }
            OwnedClauseConstraintKind::OutcomeUnconditional(e) => {
                h.update(&[4]);
                hash_expr(h, file, *e);
            }
            OwnedClauseConstraintKind::OutcomeCases(cases) => {
                h.update(&[5]);
                for oc in cases {
                    if let Some(cond) = oc.condition {
                        hash_expr(h, file, cond);
                    }
                    hash_expr(h, file, oc.effect);
                }
            }
        }
    }
}

fn hash_ty_param_kind(h: &mut Sha256, file: &OwnedFileHir, kind: &OwnedTyParamKind) {
    match kind {
        OwnedTyParamKind::PositionalDependencyCatched(n, e) => {
            h.update(&[0]);
            h.update(n.as_bytes());
            hash_expr(h, file, *e);
        }
        OwnedTyParamKind::Positional(e) => {
            h.update(&[1]);
            hash_expr(h, file, *e);
        }
        OwnedTyParamKind::Optional(n, t, d) => {
            h.update(&[2]);
            h.update(n.as_bytes());
            hash_expr(h, file, *t);
            hash_expr(h, file, *d);
        }
        OwnedTyParamKind::Variadic(n, e) => {
            h.update(&[3]);
            h.update(n.as_bytes());
            hash_expr(h, file, *e);
        }
        OwnedTyParamKind::Itself { is_ref } => {
            h.update(&[4, *is_ref as u8]);
        }
        OwnedTyParamKind::Case(p) => {
            h.update(&[5]);
            hash_pat(h, file, *p);
        }
    }
}

fn hash_clause_params(h: &mut Sha256, file: &OwnedFileHir, params: &[OwnedClauseParam]) {
    h.update(&(params.len() as u32).to_le_bytes());
    for cp in params {
        h.update(cp.name.as_bytes());
        h.update(&[cp.is_quote as u8]);
        match &cp.kind {
            OwnedClauseParamKind::Type => h.update(&[0]),
            OwnedClauseParamKind::Positional(e) => {
                h.update(&[1]);
                hash_expr(h, file, *e);
            }
            OwnedClauseParamKind::Optional(t, d) => {
                h.update(&[2]);
                hash_expr(h, file, *t);
                hash_expr(h, file, *d);
            }
            OwnedClauseParamKind::Variadic(e) => {
                h.update(&[3]);
                hash_expr(h, file, *e);
            }
            OwnedClauseParamKind::TraitBound(e) => {
                h.update(&[4]);
                hash_expr(h, file, *e);
            }
        }
    }
}

fn hash_body(h: &mut Sha256, file: &OwnedFileHir, body_id: OwnedBodyId) -> u32 {
    let body = file.body(body_id);
    for p in &body.params {
        h.update(p.name.as_bytes());
    }
    hash_expr(h, file, body.value)
}

fn hash_expr(h: &mut Sha256, file: &OwnedFileHir, id: OwnedExprId) -> u32 {
    if id.is_none() {
        h.update(&[0xFF]);
        return 0;
    }
    let expr = file.expr(id);
    let mut w = 1u32;
    match &expr.kind {
        OwnedExprKind::Lit(lit) => {
            h.update(&[1]);
            match lit {
                OwnedLit::Integer(s) => {
                    h.update(&[0]);
                    h.update(s.as_bytes());
                }
                OwnedLit::Float(s) => {
                    h.update(&[1]);
                    h.update(s.as_bytes());
                }
                OwnedLit::String(s) => {
                    h.update(&[2]);
                    h.update(s.as_bytes());
                }
                OwnedLit::Bool(b) => h.update(&[3, *b as u8]),
                OwnedLit::Char(c) => {
                    h.update(&[4]);
                    h.update(&(*c as u32).to_le_bytes());
                }
                OwnedLit::Symbol(s) => {
                    h.update(&[5]);
                    h.update(s.as_bytes());
                }
            }
        }
        OwnedExprKind::Object(entries) => {
            h.update(&[0xf1]);
            h.update(&(entries.len() as u32).to_le_bytes());
            for entry in entries {
                let (key, value) = match entry {
                    OwnedObjectEntry::Property(key, value, _) => (key.as_str(), value),
                    OwnedObjectEntry::Value(value) => ("", value),
                };
                h.update(&(key.len() as u32).to_le_bytes());
                h.update(key.as_bytes());
                w += hash_expr(h, file, *value);
            }
        }
        OwnedExprKind::Attributed(prefix, target) => {
            h.update(&[0xf2]);
            w += hash_expr(h, file, *prefix);
            w += hash_expr(h, file, *target);
        }
        OwnedExprKind::TakeAttribute(target) => {
            h.update(&[0xf3]);
            w += hash_expr(h, file, *target);
        }
        OwnedExprKind::Unit => h.update(&[2]),
        OwnedExprKind::Null => h.update(&[3]),
        OwnedExprKind::Undefined => h.update(&[4]),
        OwnedExprKind::Builtin(s) => {
            h.update(&[5]);
            h.update(s.as_bytes());
        }
        OwnedExprKind::UnresolvedIdent(s) => {
            h.update(&[6]);
            h.update(s.as_bytes());
        }
        OwnedExprKind::ResolvedLocal(s, lid) => {
            h.update(&[7]);
            h.update(s.as_bytes());
            h.update(&lid.to_le_bytes());
        }
        OwnedExprKind::ResolvedFnParam(s, lid) => {
            h.update(&[8]);
            h.update(s.as_bytes());
            h.update(&lid.to_le_bytes());
        }
        OwnedExprKind::ResolvedClauseParam(s, (p, i)) => {
            h.update(&[9]);
            h.update(s.as_bytes());
            h.update(&p.to_le_bytes());
            h.update(&i.to_le_bytes());
        }
        OwnedExprKind::ResolvedDef { name, def_id, .. } => {
            h.update(&[10]);
            h.update(name.as_bytes());
            h.update(&def_id.0.to_le_bytes());
            h.update(&def_id.1.to_le_bytes());
        }
        OwnedExprKind::Path { segments, res } => {
            h.update(&[11]);
            for seg in segments {
                h.update(seg.name.as_bytes());
                for a in &seg.args {
                    w += hash_arg(h, file, a);
                }
            }
            if let Some((p, i)) = res {
                h.update(&p.to_le_bytes());
                h.update(&i.to_le_bytes());
            }
        }
        OwnedExprKind::Projection(base, name) => {
            h.update(&[12]);
            w += hash_expr(h, file, *base);
            h.update(name.as_bytes());
        }
        OwnedExprKind::ExtendedApplication(c, args)
        | OwnedExprKind::Application(c, args)
        | OwnedExprKind::NFApplication(c, args)
        | OwnedExprKind::Index(c, args) => {
            if matches!(file.expr(id).kind, OwnedExprKind::ExtendedApplication(..)) {
                h.update(&[101]);
            } else {
                h.update(&[13]);
            }
            w += hash_expr(h, file, *c);
            for a in args {
                w += hash_arg(h, file, a);
            }
        }
        OwnedExprKind::Binary(op, l, r) | OwnedExprKind::AssignOp(op, l, r) => {
            let (tag, pf) = op.tag_and_postfix();
            h.update(&[14, tag]);
            h.update(&pf.to_le_bytes());
            w += hash_expr(h, file, *l);
            w += hash_expr(h, file, *r);
        }
        OwnedExprKind::Unary(op, e) => {
            h.update(&[15, *op as u8]);
            w += hash_expr(h, file, *e);
        }
        OwnedExprKind::If(c, t, e) => {
            h.update(&[16]);
            w += hash_expr(h, file, *c);
            w += hash_block(h, file, t);
            if let Some(el) = e {
                w += hash_expr(h, file, *el);
            }
        }
        OwnedExprKind::When(arms) => {
            h.update(&[17]);
            for a in arms {
                if let Some(c) = a.cond {
                    w += hash_expr(h, file, c);
                }
                w += hash_expr(h, file, a.body);
            }
        }
        OwnedExprKind::Block(b)
        | OwnedExprKind::UnsafeBlock(b)
        | OwnedExprKind::ComptimeBlock(b)
        | OwnedExprKind::Loop(b) => {
            h.update(&[18]);
            w += hash_block(h, file, b);
        }
        OwnedExprKind::Match(s, arms) | OwnedExprKind::EffectHandle(s, arms) => {
            h.update(&[19]);
            w += hash_expr(h, file, *s);
            for a in arms {
                w += hash_pat(h, file, a.pat);
                if let Some(g) = a.guard {
                    w += hash_expr(h, file, g);
                }
                w += hash_expr(h, file, a.body);
            }
        }
        OwnedExprKind::Let(d) => {
            h.update(&[20, d.mutable as u8, d.comptime as u8]);
            w += hash_pat(h, file, d.pat);
            if let Some(ty) = d.ty {
                w += hash_expr(h, file, ty);
            }
            if let Some(init) = d.init {
                w += hash_expr(h, file, init);
            }
        }
        OwnedExprKind::Semi(e)
        | OwnedExprKind::Ref(e)
        | OwnedExprKind::Deref(e)
        | OwnedExprKind::InlineControl(e)
        | OwnedExprKind::OptionPropagate(e)
        | OwnedExprKind::ErrorNew(e)
        | OwnedExprKind::ErrorPropagate(e)
        | OwnedExprKind::EffectRequest(e)
        | OwnedExprKind::TyPtr(e)
        | OwnedExprKind::TyOptional(e)
        | OwnedExprKind::TyTraitObject(e)
        | OwnedExprKind::LiftType(e)
        | OwnedExprKind::Assumes(e)
        | OwnedExprKind::Asserts(e)
        | OwnedExprKind::Invariant(e)
        | OwnedExprKind::Decreases(e)
        | OwnedExprKind::TakeCell(e)
        | OwnedExprKind::TakeReach(e)
        | OwnedExprKind::TakeCallOutcomes(e)
        | OwnedExprKind::TakeDropOutcomes(e)
        | OwnedExprKind::TakeCallView(e)
        | OwnedExprKind::TakeBitVec(e)
        | OwnedExprKind::TakeIntrinsic(e)
        | OwnedExprKind::TypeOf(e) => {
            h.update(&[21]);
            w += hash_expr(h, file, *e);
        }
        OwnedExprKind::Assign(l, r)
        | OwnedExprKind::Cast(l, r)
        | OwnedExprKind::DynCast(l, r)
        | OwnedExprKind::TyFnArrow(l, r)
        | OwnedExprKind::ErrorQualifiedType(l, r)
        | OwnedExprKind::EffectQualifiedType(l, r)
        | OwnedExprKind::TraitBound(l, r) => {
            h.update(&[22]);
            w += hash_expr(h, file, *l);
            w += hash_expr(h, file, *r);
        }
        OwnedExprKind::Return(opt) | OwnedExprKind::Resume(opt) => {
            h.update(&[23]);
            if let Some(e) = opt {
                w += hash_expr(h, file, *e);
            }
        }
        OwnedExprKind::Tuple(es) | OwnedExprKind::List(es) => {
            h.update(&[24]);
            for &e in es {
                w += hash_expr(h, file, e);
            }
        }
        OwnedExprKind::Closure { body, .. } => {
            h.update(&[25]);
            if !body.is_none() {
                w += hash_body(h, file, *body);
            }
        }
        OwnedExprKind::ErrorHandle {
            value,
            before,
            arms,
            after,
        } => {
            h.update(&[26]);
            w += hash_expr(h, file, *value);
            if let Some(b) = before {
                h.update(&[1]);
                w += hash_pat(h, file, b.pat);
                w += hash_expr(h, file, b.body);
            } else {
                h.update(&[0]);
            }
            for a in arms {
                w += hash_pat(h, file, a.pat);
                w += hash_expr(h, file, a.body);
            }
            if let Some(af) = after {
                h.update(&[1]);
                w += hash_pat(h, file, af.pat);
                w += hash_expr(h, file, af.body);
            } else {
                h.update(&[0]);
            }
        }
        OwnedExprKind::InlineIf {
            cond,
            then_expr,
            else_expr,
        } => {
            h.update(&[27]);
            w += hash_expr(h, file, *cond);
            w += hash_expr(h, file, *then_expr);
            if let Some(e) = else_expr {
                w += hash_expr(h, file, *e);
            }
        }
        OwnedExprKind::CodeQuote(e, subs) | OwnedExprKind::CodeSplice(e, subs) => {
            h.update(&[28]);
            w += hash_expr(h, file, *e);
            for s in subs {
                h.update(s.port.as_bytes());
                w += hash_expr(h, file, s.binding);
            }
        }
        OwnedExprKind::TyFn {
            is_comptime,
            is_pure,
            is_unsafe,
            is_nf,
            params,
        } => {
            h.update(&[
                29,
                *is_comptime as u8,
                *is_pure as u8,
                *is_unsafe as u8,
                *is_nf as u8,
            ]);
            for p in params {
                hash_ty_param_kind(h, file, &p.kind);
            }
        }
        OwnedExprKind::TyPlaceholder => h.update(&[30]),
        OwnedExprKind::TyNoReturn => h.update(&[31]),
        OwnedExprKind::TyVoid => h.update(&[32]),
        OwnedExprKind::TyAny => h.update(&[33]),
        OwnedExprKind::TyType => h.update(&[34]),
        OwnedExprKind::TySelf => h.update(&[35]),
        OwnedExprKind::RefinementValueSubject => h.update(&[36]),
        OwnedExprKind::TacticParameter(index) => {
            h.update(&[37]);
            h.update(&index.to_le_bytes());
        }
        OwnedExprKind::PostLambdaBody(body) => {
            h.update(&[38]);
            if !body.is_none() {
                w += hash_body(h, file, *body);
            }
        }
        _ => h.update(&[36]),
    }
    w
}

fn hash_block(h: &mut Sha256, file: &OwnedFileHir, b: &OwnedBlock) -> u32 {
    let mut w = 1u32;
    for &s in &b.stmts {
        w += hash_expr(h, file, s);
    }
    if let Some(e) = b.expr {
        w += hash_expr(h, file, e);
    }
    w
}

fn hash_arg(h: &mut Sha256, file: &OwnedFileHir, arg: &OwnedArg) -> u32 {
    match arg {
        OwnedArg::Positional(e) => {
            h.update(&[0]);
            hash_expr(h, file, *e)
        }
        OwnedArg::Property(n, e) => {
            h.update(&[5]);
            h.update(n.as_bytes());
            hash_expr(h, file, *e)
        }
        OwnedArg::Named(n, e) => {
            h.update(&[1]);
            h.update(n.as_bytes());
            hash_expr(h, file, *e)
        }
        OwnedArg::Expand(e) => {
            h.update(&[2]);
            hash_expr(h, file, *e)
        }
        OwnedArg::Implicit(e) => {
            h.update(&[3]);
            hash_expr(h, file, *e)
        }
        OwnedArg::PostLambda(e) => {
            h.update(&[4]);
            hash_expr(h, file, *e)
        }
    }
}

fn hash_pat(h: &mut Sha256, file: &OwnedFileHir, id: OwnedPatId) -> u32 {
    if id.is_none() {
        return 0;
    }
    let pat = file.pat(id);
    let mut w = 1u32;
    match &pat.kind {
        OwnedPatternKind::Wild => h.update(&[0]),
        OwnedPatternKind::Binding { by_ref, name, sub } => {
            h.update(&[1, *by_ref as u8]);
            h.update(name.as_bytes());
            if let Some(s) = sub {
                w += hash_pat(h, file, *s);
            }
        }
        OwnedPatternKind::Const(e) | OwnedPatternKind::Comptime(e) => {
            h.update(&[2]);
            w += hash_expr(h, file, *e);
        }
        OwnedPatternKind::Tuple(ps) | OwnedPatternKind::Or(ps) => {
            h.update(&[3]);
            for &p in ps {
                w += hash_pat(h, file, p);
            }
        }
        OwnedPatternKind::OptionSome(p)
        | OwnedPatternKind::ErrorOk(p)
        | OwnedPatternKind::ErrorErr(p) => {
            h.update(&[4]);
            w += hash_pat(h, file, *p);
        }
        OwnedPatternKind::OptionNull => h.update(&[5]),
        OwnedPatternKind::Guard(p, g) => {
            h.update(&[6]);
            w += hash_pat(h, file, *p);
            w += hash_expr(h, file, *g);
        }
        OwnedPatternKind::AppTuple(head, args) => {
            h.update(&[7]);
            w += hash_pat(h, file, *head);
            for &a in args {
                w += hash_pat(h, file, a);
            }
        }
        OwnedPatternKind::Projection(p, n) => {
            h.update(&[8]);
            w += hash_pat(h, file, *p);
            h.update(n.as_bytes());
        }
        _ => h.update(&[9]),
    }
    w
}

// ── Self-Contained Binary Codec for `FileHirBacking::InMemory::raw_payload` ─

struct Enc {
    buf: Vec<u8>,
}

impl Enc {
    fn new() -> Self {
        Self {
            buf: Vec::with_capacity(4096),
        }
    }

    fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    fn bool(&mut self, v: bool) {
        self.u8(v as u8);
    }

    fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn str(&mut self, s: &str) {
        self.u32(s.len() as u32);
        self.buf.extend_from_slice(s.as_bytes());
    }

    fn opt_str(&mut self, s: &Option<String>) {
        match s {
            Some(v) => {
                self.u8(1);
                self.str(v);
            }
            None => self.u8(0),
        }
    }

    fn opt_u32(&mut self, v: Option<u32>) {
        match v {
            Some(x) => {
                self.u8(1);
                self.u32(x);
            }
            None => self.u8(0),
        }
    }

    fn opt_def(&mut self, v: Option<(u32, u32)>) {
        match v {
            Some((p, i)) => {
                self.u8(1);
                self.u32(p);
                self.u32(i);
            }
            None => self.u8(0),
        }
    }

    fn opt_expr(&mut self, v: Option<OwnedExprId>) {
        self.u32(v.map_or(OwnedExprId::NONE.0, |e| e.0));
    }

    fn opt_pat(&mut self, v: Option<OwnedPatId>) {
        self.u32(v.map_or(OwnedPatId::NONE.0, |p| p.0));
    }

    fn span(&mut self, s: SourceSpan) {
        self.u32(s.start);
        self.u32(s.end);
    }
}

struct Dec<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Dec<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn u8(&mut self) -> Result<u8, String> {
        if self.pos >= self.buf.len() {
            return Err("unexpected EOF reading u8".into());
        }
        let v = self.buf[self.pos];
        self.pos += 1;
        Ok(v)
    }

    fn bool(&mut self) -> Result<bool, String> {
        Ok(self.u8()? != 0)
    }

    fn u16(&mut self) -> Result<u16, String> {
        if self.pos + 2 > self.buf.len() {
            return Err("unexpected EOF reading u16".into());
        }
        let v = u16::from_le_bytes([self.buf[self.pos], self.buf[self.pos + 1]]);
        self.pos += 2;
        Ok(v)
    }

    fn u32(&mut self) -> Result<u32, String> {
        if self.pos + 4 > self.buf.len() {
            return Err("unexpected EOF reading u32".into());
        }
        let v = u32::from_le_bytes([
            self.buf[self.pos],
            self.buf[self.pos + 1],
            self.buf[self.pos + 2],
            self.buf[self.pos + 3],
        ]);
        self.pos += 4;
        Ok(v)
    }

    fn str(&mut self) -> Result<String, String> {
        let len = self.u32()? as usize;
        if self.pos + len > self.buf.len() {
            return Err("unexpected EOF reading str".into());
        }
        let s = std::str::from_utf8(&self.buf[self.pos..self.pos + len])
            .map_err(|e| format!("invalid utf8: {e}"))?
            .to_string();
        self.pos += len;
        Ok(s)
    }

    fn opt_str(&mut self) -> Result<Option<String>, String> {
        if self.u8()? == 0 {
            Ok(None)
        } else {
            Ok(Some(self.str()?))
        }
    }

    fn opt_u32(&mut self) -> Result<Option<u32>, String> {
        if self.u8()? == 0 {
            Ok(None)
        } else {
            Ok(Some(self.u32()?))
        }
    }

    fn opt_def(&mut self) -> Result<Option<(u32, u32)>, String> {
        if self.u8()? == 0 {
            Ok(None)
        } else {
            Ok(Some((self.u32()?, self.u32()?)))
        }
    }

    fn opt_expr(&mut self) -> Result<Option<OwnedExprId>, String> {
        let raw = self.u32()?;
        Ok((raw != OwnedExprId::NONE.0).then_some(OwnedExprId(raw)))
    }

    fn opt_pat(&mut self) -> Result<Option<OwnedPatId>, String> {
        let raw = self.u32()?;
        Ok((raw != OwnedPatId::NONE.0).then_some(OwnedPatId(raw)))
    }

    fn span(&mut self) -> Result<SourceSpan, String> {
        Ok(SourceSpan::new(self.u32()?, self.u32()?))
    }
}

/// Serialize an [`OwnedFileHir`] into compact bytes for storage in `fcu::FileHirBacking::InMemory`.
pub fn encode_owned_file_hir(file: &OwnedFileHir) -> Box<[u8]> {
    let mut e = Enc::new();
    e.buf.extend_from_slice(&OWNED_FILE_HIR_MAGIC);
    e.u32(OWNED_FILE_HIR_VERSION);
    e.u32(file.file_id.0);
    e.u16(file.pkg.0);
    e.u32(file.module.0);
    e.str(&file.file_path);

    e.u32(file.items.len() as u32);
    for item in &file.items {
        enc_item(&mut e, item);
    }
    e.u32(file.bodies.len() as u32);
    for b in &file.bodies {
        e.u32(b.params.len() as u32);
        for p in &b.params {
            e.u32(p.local_id);
            e.str(&p.name);
            enc_ty_param(&mut e, &p.ty);
            e.span(p.span);
        }
        e.u32(b.value.0);
    }
    e.u32(file.exprs.len() as u32);
    for ex in &file.exprs {
        enc_expr(&mut e, ex);
    }
    e.u32(file.pats.len() as u32);
    for p in &file.pats {
        enc_pat(&mut e, p);
    }

    // Deterministic sorted maps
    let mut def_entries: Vec<_> = file.def_to_decl.iter().map(|(&k, &v)| (k, v)).collect();
    def_entries.sort_by_key(|&(k, _)| k);
    e.u32(def_entries.len() as u32);
    for ((pkg, idx), decl) in def_entries {
        e.u32(pkg);
        e.u32(idx);
        e.u32(decl.0);
    }

    let mut owner_entries: Vec<_> = file.owner_to_decl.iter().map(|(&k, &v)| (k, v)).collect();
    owner_entries.sort_by_key(|&(k, _)| k);
    e.u32(owner_entries.len() as u32);
    for (ow, decl) in owner_entries {
        e.u32(ow);
        e.u32(decl.0);
    }

    let mut named_entries: Vec<_> = file.named_impls.iter().collect();
    named_entries.sort_by_key(|&(&k, _)| k);
    e.u32(named_entries.len() as u32);
    for (&idx, name) in named_entries {
        e.u32(idx);
        e.str(name);
    }

    let mut attr_entries: Vec<_> = file.item_attrs.iter().collect();
    attr_entries.sort_by_key(|&(&k, _)| k);
    e.u32(attr_entries.len() as u32);
    for (&idx, attrs) in attr_entries {
        e.u32(idx);
        e.u32(attrs.len() as u32);
        for a in attrs {
            e.str(&a.expression);
            e.u32(a.value.0);
            e.opt_str(&a.config_key);
            e.span(a.span);
        }
    }

    let mut mattr_entries: Vec<_> = file.member_attrs.iter().collect();
    mattr_entries.sort_by_key(|&(&k, _)| k);
    e.u32(mattr_entries.len() as u32);
    for (&(ow, loc), attrs) in mattr_entries {
        e.u32(ow);
        e.u32(loc);
        e.u32(attrs.len() as u32);
        for a in attrs {
            e.str(&a.expression);
            e.u32(a.value.0);
            e.opt_str(&a.config_key);
            e.span(a.span);
        }
    }

    let mut label_entries: Vec<_> = file.statement_labels.iter().collect();
    label_entries.sort_by_key(|&(&k, _)| k);
    e.u32(label_entries.len() as u32);
    for (&(ow, loc), lbl) in label_entries {
        e.u32(ow);
        e.u32(loc);
        e.str(lbl);
    }

    e.buf.into_boxed_slice()
}

/// Decode an [`OwnedFileHir`] from `FileHirBacking::InMemory::raw_payload`.
pub fn decode_owned_file_hir(bytes: &[u8]) -> Result<OwnedFileHir, String> {
    if bytes.len() < 8 || bytes[..4] != OWNED_FILE_HIR_MAGIC {
        return Err("invalid OwnedFileHir magic".into());
    }
    let mut d = Dec::new(&bytes[4..]);
    let ver = d.u32()?;
    if ver != OWNED_FILE_HIR_VERSION {
        return Err(format!("unsupported OwnedFileHir version {ver}"));
    }
    let file_id = FileId(d.u32()?);
    let pkg = PackageId(d.u16()?);
    let module = ModuleId(d.u32()?);
    let file_path = d.str()?;

    let item_count = d.u32()? as usize;
    let mut items = Vec::with_capacity(item_count);
    let mut decl_to_item = FxHashMap::default();
    for i in 0..item_count {
        let item = dec_item(&mut d)?;
        decl_to_item.insert(item.decl_id, i as u32);
        items.push(item);
    }

    let body_count = d.u32()? as usize;
    let mut bodies = Vec::with_capacity(body_count);
    for _ in 0..body_count {
        let plen = d.u32()? as usize;
        let mut params = Vec::with_capacity(plen);
        for _ in 0..plen {
            params.push(OwnedBodyParam {
                local_id: d.u32()?,
                name: d.str()?,
                ty: dec_ty_param(&mut d)?,
                span: d.span()?,
            });
        }
        let value = OwnedExprId(d.u32()?);
        bodies.push(OwnedBody { params, value });
    }

    let expr_count = d.u32()? as usize;
    let mut exprs = Vec::with_capacity(expr_count);
    for _ in 0..expr_count {
        exprs.push(dec_expr(&mut d)?);
    }

    let pat_count = d.u32()? as usize;
    let mut pats = Vec::with_capacity(pat_count);
    for _ in 0..pat_count {
        pats.push(dec_pat(&mut d)?);
    }

    let def_len = d.u32()? as usize;
    let mut def_to_decl = FxHashMap::default();
    for _ in 0..def_len {
        let p = d.u32()?;
        let idx = d.u32()?;
        let decl = DeclId(d.u32()?);
        def_to_decl.insert((p, idx), decl);
    }

    let owner_len = d.u32()? as usize;
    let mut owner_to_decl = FxHashMap::default();
    for _ in 0..owner_len {
        let ow = d.u32()?;
        let decl = DeclId(d.u32()?);
        owner_to_decl.insert(ow, decl);
    }

    let named_len = d.u32()? as usize;
    let mut named_impls = FxHashMap::default();
    for _ in 0..named_len {
        named_impls.insert(d.u32()?, d.str()?);
    }

    let attr_len = d.u32()? as usize;
    let mut item_attrs = FxHashMap::default();
    for _ in 0..attr_len {
        let idx = d.u32()?;
        let n = d.u32()? as usize;
        let mut list = Vec::with_capacity(n);
        for _ in 0..n {
            list.push(OwnedAttr {
                expression: d.str()?,
                value: OwnedExprId(d.u32()?),
                config_key: d.opt_str()?,
                span: d.span()?,
            });
        }
        item_attrs.insert(idx, list);
    }

    let mattr_len = d.u32()? as usize;
    let mut member_attrs = FxHashMap::default();
    for _ in 0..mattr_len {
        let ow = d.u32()?;
        let loc = d.u32()?;
        let n = d.u32()? as usize;
        let mut list = Vec::with_capacity(n);
        for _ in 0..n {
            list.push(OwnedAttr {
                expression: d.str()?,
                value: OwnedExprId(d.u32()?),
                config_key: d.opt_str()?,
                span: d.span()?,
            });
        }
        member_attrs.insert((ow, loc), list);
    }

    let label_len = d.u32()? as usize;
    let mut statement_labels = FxHashMap::default();
    for _ in 0..label_len {
        statement_labels.insert((d.u32()?, d.u32()?), d.str()?);
    }

    Ok(OwnedFileHir {
        context_owners: Default::default(),
        file_id,
        pkg,
        module,
        file_path,
        items,
        bodies,
        exprs,
        pats,
        def_to_decl,
        owner_to_decl,
        decl_to_item,
        named_impls,
        item_attrs,
        member_attrs,
        statement_labels,
    })
}

fn enc_where_uses(e: &mut Enc, wus: &[OwnedWhereUse]) {
    e.u32(wus.len() as u32);
    for wu in wus {
        e.u32(wu.param_index);
        e.u32(wu.constraint_index);
        e.opt_def(wu.target_def);
        e.str(&wu.path_text);
        match &wu.explicit_args {
            Some(args) => {
                e.bool(true);
                enc_args(e, args);
            }
            None => e.bool(false),
        }
        e.u32(wu.renames.len() as u32);
        for r in &wu.renames {
            e.str(&r.from);
            e.str(&r.to);
            e.span(r.span);
        }
        e.u32(wu.introduced.len() as u32);
        for b in &wu.introduced {
            e.str(&b.original_name);
            e.str(&b.final_name);
            e.u32(b.def_id.0);
            e.u32(b.def_id.1);
            e.bool(b.is_fixed);
        }
        e.span(wu.span);
    }
}

fn dec_where_uses(d: &mut Dec<'_>) -> Result<Vec<OwnedWhereUse>, String> {
    let n = d.u32()? as usize;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let param_index = d.u32()?;
        let constraint_index = d.u32()?;
        let target_def = d.opt_def()?;
        let path_text = d.str()?;
        let explicit_args = if d.bool()? { Some(dec_args(d)?) } else { None };
        let rn = d.u32()? as usize;
        let mut renames = Vec::with_capacity(rn);
        for _ in 0..rn {
            renames.push(OwnedWhereUseRename {
                from: d.str()?,
                to: d.str()?,
                span: d.span()?,
            });
        }
        let bn = d.u32()? as usize;
        let mut introduced = Vec::with_capacity(bn);
        for _ in 0..bn {
            introduced.push(OwnedWhereUseBinding {
                original_name: d.str()?,
                final_name: d.str()?,
                def_id: (d.u32()?, d.u32()?),
                is_fixed: d.bool()?,
            });
        }
        let span = d.span()?;
        out.push(OwnedWhereUse {
            param_index,
            constraint_index,
            target_def,
            path_text,
            explicit_args,
            renames,
            introduced,
            span,
        });
    }
    Ok(out)
}

fn enc_item(e: &mut Enc, item: &OwnedItem) {
    e.u32(item.decl_id.0);
    e.u32(item.owner_raw);
    e.opt_def(item.def_id);
    e.str(&item.name);
    e.bool(item.is_public);
    e.opt_u32(item.parent_decl.map(|d| d.0));
    e.span(item.span);
    enc_where_uses(e, &item.where_uses);
    match &item.kind {
        OwnedItemKind::Fn(sig, body) => {
            e.u8(0);
            enc_fn_sig(e, sig);
            e.u32(body.0);
        }
        OwnedItemKind::FnDeclaration(sig) => {
            e.u8(1);
            enc_fn_sig(e, sig);
        }
        OwnedItemKind::Case(sig, body) => {
            e.u8(2);
            enc_fn_sig(e, sig);
            e.u32(body.0);
        }
        OwnedItemKind::Effect(sig, mods) => {
            e.u8(3);
            enc_fn_sig(e, sig);
            e.bool(mods.is_async);
            e.bool(mods.is_inline);
            e.bool(mods.is_direct_passing);
        }
        OwnedItemKind::EffectGroup {
            operations,
            clause_params,
            clause_constraints,
        } => {
            e.u8(4);
            e.u32(operations.len() as u32);
            for d in operations {
                e.u32(d.0);
            }
            enc_clause_params(e, clause_params);
            enc_clause_constraints(e, clause_constraints);
        }
        OwnedItemKind::Associated(a) => {
            e.u8(5);
            e.u32(a.params.len() as u32);
            for p in &a.params {
                enc_fn_param(e, p);
            }
            e.u32(a.ty.0);
            e.opt_expr(a.default);
            enc_clause_params(e, &a.clause_params);
            enc_clause_constraints(e, &a.clause_constraints);
        }
        OwnedItemKind::Struct(s) => {
            e.u8(6);
            e.u32(s.fields.len() as u32);
            for f in &s.fields {
                enc_field_def(e, f);
            }
            enc_clause_params(e, &s.clause_params);
            enc_clause_constraints(e, &s.clause_constraints);
            e.u32(s.nested_items.len() as u32);
            for d in &s.nested_items {
                e.u32(d.0);
            }
        }
        OwnedItemKind::Union(u) => {
            e.u8(21);
            e.u32(u.fields.len() as u32);
            for f in &u.fields {
                enc_field_def(e, f);
            }
            enc_clause_params(e, &u.clause_params);
            enc_clause_constraints(e, &u.clause_constraints);
            e.u32(u.nested_items.len() as u32);
            for d in &u.nested_items {
                e.u32(d.0);
            }
        }
        OwnedItemKind::Enum(en) => {
            e.u8(7);
            e.bool(en.is_intrinsic);
            e.u32(en.variants.len() as u32);
            for v in &en.variants {
                e.u32(v.local_id);
                e.str(&v.name);
                e.span(v.span);
                match &v.kind {
                    OwnedVariantKind::Unit => e.u8(0),
                    OwnedVariantKind::Tuple(ts) => {
                        e.u8(1);
                        e.u32(ts.len() as u32);
                        for t in ts {
                            e.u32(t.0);
                        }
                    }
                    OwnedVariantKind::Struct(fs) => {
                        e.u8(2);
                        e.u32(fs.len() as u32);
                        for f in fs {
                            enc_field_def(e, f);
                        }
                    }
                    OwnedVariantKind::Const(c) => {
                        e.u8(3);
                        e.u32(c.0);
                    }
                    OwnedVariantKind::Pattern(p) => {
                        e.u8(4);
                        e.u32(p.0);
                    }
                }
            }
            e.u32(en.configurations.len() as u32);
            for (cname, cexpr, cspan) in &en.configurations {
                e.str(cname);
                e.u32(cexpr.0);
                e.span(*cspan);
            }
            enc_clause_params(e, &en.clause_params);
            enc_clause_constraints(e, &en.clause_constraints);
            e.u32(en.nested_items.len() as u32);
            for d in &en.nested_items {
                e.u32(d.0);
            }
        }
        OwnedItemKind::Newtype {
            repr,
            clause_params,
            clause_constraints,
        } => {
            e.u8(8);
            e.u32(repr.0);
            enc_clause_params(e, clause_params);
            enc_clause_constraints(e, clause_constraints);
        }
        OwnedItemKind::TypeAlias {
            target,
            clause_params,
            clause_constraints,
        } => {
            e.u8(9);
            e.u32(target.0);
            enc_clause_params(e, clause_params);
            enc_clause_constraints(e, clause_constraints);
        }
        OwnedItemKind::Trait(t) => {
            e.u8(10);
            e.bool(t.comptime_only);
            e.opt_expr(t.super_traits);
            enc_clause_params(e, &t.clause_params);
            enc_clause_constraints(e, &t.clause_constraints);
            e.u32(t.items.len() as u32);
            for d in &t.items {
                e.u32(d.0);
            }
        }
        OwnedItemKind::Impl(im) => {
            e.u8(11);
            e.bool(im.is_comptime_phase);
            e.bool(im.is_negative);
            e.u32(im.self_ty.0);
            e.opt_expr(im.trait_ref);
            enc_clause_params(e, &im.clause_params);
            enc_clause_constraints(e, &im.clause_constraints);
            e.u32(im.items.len() as u32);
            for d in &im.items {
                e.u32(d.0);
            }
        }
        OwnedItemKind::Const { ty, init } => {
            e.u8(12);
            e.u32(ty.0);
            e.u32(init.0);
        }
        OwnedItemKind::Static { ty, init, is_mut } => {
            e.u8(13);
            e.u32(ty.0);
            e.opt_expr(*init);
            e.bool(*is_mut);
        }
        OwnedItemKind::Mod { items } => {
            e.u8(14);
            e.u32(items.len() as u32);
            for d in items {
                e.u32(d.0);
            }
        }
        OwnedItemKind::ImplUse { targets } => {
            e.u8(15);
            e.u32(targets.len() as u32);
            for &(p, i) in targets {
                e.u32(p);
                e.u32(i);
            }
        }
        OwnedItemKind::Deriver {
            params,
            trait_ref,
            clause_params,
            clause_constraints,
            body,
        } => {
            e.u8(16);
            e.u32(params.len() as u32);
            for p in params {
                enc_fn_param(e, p);
            }
            e.u32(trait_ref.0);
            enc_clause_params(e, clause_params);
            enc_clause_constraints(e, clause_constraints);
            e.u32(body.0);
        }
        OwnedItemKind::ComptimeBlock(b) => {
            e.u8(17);
            e.u32(b.0);
        }
        OwnedItemKind::TestTemplateInstance {
            template,
            ports,
            body,
            span,
        } => {
            e.u8(20);
            e.u32(template.0);
            e.u32(ports.len() as u32);
            for (pname, ploc) in ports {
                e.str(pname);
                e.u32(*ploc);
            }
            e.u32(body.0);
            e.span(*span);
        }
        OwnedItemKind::FunctionTemplateInstance {
            template,
            parameters,
            clause_bindings,
            modifiers,
            body,
            span,
        } => {
            e.u8(22);
            e.u32(template.0);
            e.u32(parameters.len() as u32);
            for (pname, ploc) in parameters {
                e.str(pname);
                e.u32(*ploc);
            }
            e.u32(clause_bindings.len() as u32);
            for &((fp, fi), (bp, bi)) in clause_bindings {
                e.u32(fp);
                e.u32(fi);
                e.u32(bp);
                e.u32(bi);
            }
            let bits: u16 = (modifiers.is_test as u16)
                | ((modifiers.is_test_template as u16) << 1)
                | ((modifiers.is_function_template as u16) << 2)
                | ((modifiers.is_inline as u16) << 3)
                | ((modifiers.is_quote as u16) << 4)
                | ((modifiers.is_normal_form_head as u16) << 5)
                | ((modifiers.is_pure as u16) << 6)
                | ((modifiers.is_comptime as u16) << 7)
                | ((modifiers.is_unsafe as u16) << 8)
                | ((modifiers.is_spec as u16) << 9)
                | ((modifiers.is_verified as u16) << 10);
            e.u16(bits);
            e.u32(body.0);
            e.span(*span);
        }
        OwnedItemKind::WhereTemplate {
            clause_params,
            clause_constraints,
        } => {
            e.u8(23);
            enc_clause_params(e, clause_params);
            enc_clause_constraints(e, clause_constraints);
        }
        OwnedItemKind::Other => e.u8(18),
        OwnedItemKind::Derive {
            is_comptime,
            targets,
            strategies,
            self_ty,
            clause_params,
            clause_constraints,
        } => {
            e.u8(19);
            e.bool(*is_comptime);
            e.u32(targets.len() as u32);
            for t in targets {
                e.u32(t.0);
            }
            e.u32(strategies.len() as u32);
            for s in strategies {
                e.opt_expr(*s);
            }
            e.u32(self_ty.0);
            enc_clause_params(e, clause_params);
            enc_clause_constraints(e, clause_constraints);
        }
    }
}

fn dec_item(d: &mut Dec<'_>) -> Result<OwnedItem, String> {
    let decl_id = DeclId(d.u32()?);
    let owner_raw = d.u32()?;
    let def_id = d.opt_def()?;
    let name = d.str()?;
    let is_public = d.bool()?;
    let parent_decl = d.opt_u32()?.map(DeclId);
    let span = d.span()?;
    let where_uses = dec_where_uses(d)?;
    let tag = d.u8()?;
    let kind = match tag {
        0 => OwnedItemKind::Fn(dec_fn_sig(d)?, OwnedBodyId(d.u32()?)),
        1 => OwnedItemKind::FnDeclaration(dec_fn_sig(d)?),
        2 => OwnedItemKind::Case(dec_fn_sig(d)?, OwnedBodyId(d.u32()?)),
        3 => OwnedItemKind::Effect(
            dec_fn_sig(d)?,
            OwnedEffectModifiers {
                is_async: d.bool()?,
                is_inline: d.bool()?,
                is_direct_passing: d.bool()?,
            },
        ),
        4 => {
            let n = d.u32()? as usize;
            let mut operations = Vec::with_capacity(n);
            for _ in 0..n {
                operations.push(DeclId(d.u32()?));
            }
            OwnedItemKind::EffectGroup {
                operations,
                clause_params: dec_clause_params(d)?,
                clause_constraints: dec_clause_constraints(d)?,
            }
        }
        5 => {
            let n = d.u32()? as usize;
            let mut params = Vec::with_capacity(n);
            for _ in 0..n {
                params.push(dec_fn_param(d)?);
            }
            OwnedItemKind::Associated(OwnedAssociatedDecl {
                params,
                ty: OwnedExprId(d.u32()?),
                default: d.opt_expr()?,
                clause_params: dec_clause_params(d)?,
                clause_constraints: dec_clause_constraints(d)?,
            })
        }
        6 => {
            let n = d.u32()? as usize;
            let mut fields = Vec::with_capacity(n);
            for _ in 0..n {
                fields.push(dec_field_def(d)?);
            }
            let clause_params = dec_clause_params(d)?;
            let clause_constraints = dec_clause_constraints(d)?;
            let nn = d.u32()? as usize;
            let mut nested_items = Vec::with_capacity(nn);
            for _ in 0..nn {
                nested_items.push(DeclId(d.u32()?));
            }
            OwnedItemKind::Struct(OwnedStructDef {
                fields,
                clause_params,
                clause_constraints,
                nested_items,
            })
        }
        7 => {
            let is_intrinsic = d.bool()?;
            let vn = d.u32()? as usize;
            let mut variants = Vec::with_capacity(vn);
            for _ in 0..vn {
                let local_id = d.u32()?;
                let vname = d.str()?;
                let vspan = d.span()?;
                let vtag = d.u8()?;
                let vkind = match vtag {
                    0 => OwnedVariantKind::Unit,
                    1 => {
                        let tn = d.u32()? as usize;
                        let mut ts = Vec::with_capacity(tn);
                        for _ in 0..tn {
                            ts.push(OwnedExprId(d.u32()?));
                        }
                        OwnedVariantKind::Tuple(ts)
                    }
                    2 => {
                        let fn_ = d.u32()? as usize;
                        let mut fs = Vec::with_capacity(fn_);
                        for _ in 0..fn_ {
                            fs.push(dec_field_def(d)?);
                        }
                        OwnedVariantKind::Struct(fs)
                    }
                    3 => OwnedVariantKind::Const(OwnedExprId(d.u32()?)),
                    4 => OwnedVariantKind::Pattern(OwnedPatId(d.u32()?)),
                    _ => return Err(format!("invalid variant kind tag {vtag}")),
                };
                variants.push(OwnedVariant {
                    local_id,
                    name: vname,
                    kind: vkind,
                    span: vspan,
                });
            }
            let nc = d.u32()? as usize;
            let mut configurations = Vec::with_capacity(nc);
            for _ in 0..nc {
                let cname = d.str()?;
                let cexpr = OwnedExprId(d.u32()?);
                let cspan = d.span()?;
                configurations.push((cname, cexpr, cspan));
            }
            let clause_params = dec_clause_params(d)?;
            let clause_constraints = dec_clause_constraints(d)?;
            let nn = d.u32()? as usize;
            let mut nested_items = Vec::with_capacity(nn);
            for _ in 0..nn {
                nested_items.push(DeclId(d.u32()?));
            }
            OwnedItemKind::Enum(OwnedEnumDef {
                is_intrinsic,
                variants,
                configurations,
                clause_params,
                clause_constraints,
                nested_items,
            })
        }
        8 => OwnedItemKind::Newtype {
            repr: OwnedExprId(d.u32()?),
            clause_params: dec_clause_params(d)?,
            clause_constraints: dec_clause_constraints(d)?,
        },
        9 => OwnedItemKind::TypeAlias {
            target: OwnedExprId(d.u32()?),
            clause_params: dec_clause_params(d)?,
            clause_constraints: dec_clause_constraints(d)?,
        },
        10 => {
            let comptime_only = d.bool()?;
            let super_traits = d.opt_expr()?;
            let clause_params = dec_clause_params(d)?;
            let clause_constraints = dec_clause_constraints(d)?;
            let n = d.u32()? as usize;
            let mut items = Vec::with_capacity(n);
            for _ in 0..n {
                items.push(DeclId(d.u32()?));
            }
            OwnedItemKind::Trait(OwnedTraitDef {
                comptime_only,
                super_traits,
                clause_params,
                clause_constraints,
                items,
            })
        }
        11 => {
            let is_comptime_phase = d.bool()?;
            let is_negative = d.bool()?;
            let self_ty = OwnedExprId(d.u32()?);
            let trait_ref = d.opt_expr()?;
            let clause_params = dec_clause_params(d)?;
            let clause_constraints = dec_clause_constraints(d)?;
            let n = d.u32()? as usize;
            let mut items = Vec::with_capacity(n);
            for _ in 0..n {
                items.push(DeclId(d.u32()?));
            }
            OwnedItemKind::Impl(OwnedImplDef {
                is_comptime_phase,
                is_negative,
                self_ty,
                trait_ref,
                clause_params,
                clause_constraints,
                items,
            })
        }
        12 => OwnedItemKind::Const {
            ty: OwnedExprId(d.u32()?),
            init: OwnedExprId(d.u32()?),
        },
        13 => OwnedItemKind::Static {
            ty: OwnedExprId(d.u32()?),
            init: d.opt_expr()?,
            is_mut: d.bool()?,
        },
        14 => {
            let n = d.u32()? as usize;
            let mut items = Vec::with_capacity(n);
            for _ in 0..n {
                items.push(DeclId(d.u32()?));
            }
            OwnedItemKind::Mod { items }
        }
        15 => {
            let n = d.u32()? as usize;
            let mut targets = Vec::with_capacity(n);
            for _ in 0..n {
                targets.push((d.u32()?, d.u32()?));
            }
            OwnedItemKind::ImplUse { targets }
        }
        16 => {
            let n = d.u32()? as usize;
            let mut params = Vec::with_capacity(n);
            for _ in 0..n {
                params.push(dec_fn_param(d)?);
            }
            OwnedItemKind::Deriver {
                params,
                trait_ref: OwnedExprId(d.u32()?),
                clause_params: dec_clause_params(d)?,
                clause_constraints: dec_clause_constraints(d)?,
                body: OwnedBodyId(d.u32()?),
            }
        }
        17 => OwnedItemKind::ComptimeBlock(OwnedBodyId(d.u32()?)),
        18 => OwnedItemKind::Other,
        19 => {
            let is_comptime = d.bool()?;
            let n = d.u32()? as usize;
            let mut targets = Vec::with_capacity(n);
            for _ in 0..n {
                targets.push(OwnedExprId(d.u32()?));
            }
            let sn = d.u32()? as usize;
            let mut strategies = Vec::with_capacity(sn);
            for _ in 0..sn {
                strategies.push(d.opt_expr()?);
            }
            OwnedItemKind::Derive {
                is_comptime,
                targets,
                strategies,
                self_ty: OwnedExprId(d.u32()?),
                clause_params: dec_clause_params(d)?,
                clause_constraints: dec_clause_constraints(d)?,
            }
        }
        20 => {
            let template = OwnedExprId(d.u32()?);
            let pn = d.u32()? as usize;
            let mut ports = Vec::with_capacity(pn);
            for _ in 0..pn {
                ports.push((d.str()?, d.u32()?));
            }
            let body = OwnedBodyId(d.u32()?);
            let span = d.span()?;
            OwnedItemKind::TestTemplateInstance {
                template,
                ports,
                body,
                span,
            }
        }
        21 => {
            let fn_cnt = d.u32()? as usize;
            let mut fields = Vec::with_capacity(fn_cnt);
            for _ in 0..fn_cnt {
                fields.push(dec_field_def(d)?);
            }
            let clause_params = dec_clause_params(d)?;
            let clause_constraints = dec_clause_constraints(d)?;
            let nn = d.u32()? as usize;
            let mut nested_items = Vec::with_capacity(nn);
            for _ in 0..nn {
                nested_items.push(DeclId(d.u32()?));
            }
            OwnedItemKind::Union(OwnedStructDef {
                fields,
                clause_params,
                clause_constraints,
                nested_items,
            })
        }
        22 => {
            let template = OwnedExprId(d.u32()?);
            let pn = d.u32()? as usize;
            let mut parameters = Vec::with_capacity(pn);
            for _ in 0..pn {
                parameters.push((d.str()?, d.u32()?));
            }
            let cn = d.u32()? as usize;
            let mut clause_bindings = Vec::with_capacity(cn);
            for _ in 0..cn {
                clause_bindings.push(((d.u32()?, d.u32()?), (d.u32()?, d.u32()?)));
            }
            let bits = d.u16()?;
            let modifiers = OwnedFnModifiers {
                is_test: (bits & (1 << 0)) != 0,
                is_test_template: (bits & (1 << 1)) != 0,
                is_function_template: (bits & (1 << 2)) != 0,
                is_inline: (bits & (1 << 3)) != 0,
                is_quote: (bits & (1 << 4)) != 0,
                is_normal_form_head: (bits & (1 << 5)) != 0,
                is_pure: (bits & (1 << 6)) != 0,
                is_comptime: (bits & (1 << 7)) != 0,
                is_unsafe: (bits & (1 << 8)) != 0,
                is_spec: (bits & (1 << 9)) != 0,
                is_verified: (bits & (1 << 10)) != 0,
            };
            let body = OwnedBodyId(d.u32()?);
            let span = d.span()?;
            OwnedItemKind::FunctionTemplateInstance {
                template,
                parameters,
                clause_bindings,
                modifiers,
                body,
                span,
            }
        }
        23 => OwnedItemKind::WhereTemplate {
            clause_params: dec_clause_params(d)?,
            clause_constraints: dec_clause_constraints(d)?,
        },
        _ => return Err(format!("invalid item kind tag {tag}")),
    };
    Ok(OwnedItem {
        decl_id,
        owner_raw,
        def_id,
        name,
        is_public,
        parent_decl,
        span,
        where_uses,
        kind,
    })
}

fn enc_fn_sig(e: &mut Enc, sig: &OwnedFnSig) {
    e.u32(sig.params.len() as u32);
    for p in &sig.params {
        enc_fn_param(e, p);
    }
    e.opt_expr(sig.return_ty);
    e.opt_str(&sig.return_bind);
    e.opt_u32(sig.return_binding_local);
    let m = sig.modifiers;
    let bits: u16 = (m.is_test as u16)
        | ((m.is_test_template as u16) << 1)
        | ((m.is_function_template as u16) << 2)
        | ((m.is_inline as u16) << 3)
        | ((m.is_quote as u16) << 4)
        | ((m.is_normal_form_head as u16) << 5)
        | ((m.is_pure as u16) << 6)
        | ((m.is_comptime as u16) << 7)
        | ((m.is_unsafe as u16) << 8)
        | ((m.is_spec as u16) << 9)
        | ((m.is_verified as u16) << 10);
    e.u16(bits);
    enc_clause_params(e, &sig.clause_params);
    enc_clause_constraints(e, &sig.clause_constraints);
    e.span(sig.span);
}

fn dec_fn_sig(d: &mut Dec<'_>) -> Result<OwnedFnSig, String> {
    let n = d.u32()? as usize;
    let mut params = Vec::with_capacity(n);
    for _ in 0..n {
        params.push(dec_fn_param(d)?);
    }
    let return_ty = d.opt_expr()?;
    let return_bind = d.opt_str()?;
    let return_binding_local = d.opt_u32()?;
    let bits = d.u16()?;
    let modifiers = OwnedFnModifiers {
        is_test: (bits & (1 << 0)) != 0,
        is_test_template: (bits & (1 << 1)) != 0,
        is_function_template: (bits & (1 << 2)) != 0,
        is_inline: (bits & (1 << 3)) != 0,
        is_quote: (bits & (1 << 4)) != 0,
        is_normal_form_head: (bits & (1 << 5)) != 0,
        is_pure: (bits & (1 << 6)) != 0,
        is_comptime: (bits & (1 << 7)) != 0,
        is_unsafe: (bits & (1 << 8)) != 0,
        is_spec: (bits & (1 << 9)) != 0,
        is_verified: (bits & (1 << 10)) != 0,
    };
    let clause_params = dec_clause_params(d)?;
    let clause_constraints = dec_clause_constraints(d)?;
    let span = d.span()?;
    Ok(OwnedFnSig {
        params,
        return_ty,
        return_bind,
        return_binding_local,
        modifiers,
        clause_params,
        clause_constraints,
        span,
    })
}

fn enc_fn_param(e: &mut Enc, p: &OwnedFnParam) {
    e.u32(p.local_id);
    e.str(&p.name);
    e.u32(p.index);
    enc_ty_param(e, &p.ty);
    e.span(p.span);
}

fn dec_fn_param(d: &mut Dec<'_>) -> Result<OwnedFnParam, String> {
    Ok(OwnedFnParam {
        local_id: d.u32()?,
        name: d.str()?,
        index: d.u32()?,
        ty: dec_ty_param(d)?,
        span: d.span()?,
    })
}

fn enc_ty_param(e: &mut Enc, tp: &OwnedTyParam) {
    e.u32(tp.local_id);
    e.u32(tp.flags);
    e.span(tp.span);
    match &tp.kind {
        OwnedTyParamKind::PositionalDependencyCatched(n, ex) => {
            e.u8(0);
            e.str(n);
            e.u32(ex.0);
        }
        OwnedTyParamKind::Positional(ex) => {
            e.u8(1);
            e.u32(ex.0);
        }
        OwnedTyParamKind::Optional(n, t, def) => {
            e.u8(2);
            e.str(n);
            e.u32(t.0);
            e.u32(def.0);
        }
        OwnedTyParamKind::Variadic(n, ex) => {
            e.u8(3);
            e.str(n);
            e.u32(ex.0);
        }
        OwnedTyParamKind::Itself { is_ref } => {
            e.u8(4);
            e.bool(*is_ref);
        }
        OwnedTyParamKind::Case(p) => {
            e.u8(5);
            e.u32(p.0);
        }
    }
}

fn dec_ty_param(d: &mut Dec<'_>) -> Result<OwnedTyParam, String> {
    let local_id = d.u32()?;
    let flags = d.u32()?;
    let span = d.span()?;
    let tag = d.u8()?;
    let kind = match tag {
        0 => OwnedTyParamKind::PositionalDependencyCatched(d.str()?, OwnedExprId(d.u32()?)),
        1 => OwnedTyParamKind::Positional(OwnedExprId(d.u32()?)),
        2 => OwnedTyParamKind::Optional(d.str()?, OwnedExprId(d.u32()?), OwnedExprId(d.u32()?)),
        3 => OwnedTyParamKind::Variadic(d.str()?, OwnedExprId(d.u32()?)),
        4 => OwnedTyParamKind::Itself { is_ref: d.bool()? },
        5 => OwnedTyParamKind::Case(OwnedPatId(d.u32()?)),
        _ => return Err(format!("invalid ty param tag {tag}")),
    };
    Ok(OwnedTyParam {
        local_id,
        kind,
        flags,
        span,
    })
}

fn enc_clause_params(e: &mut Enc, params: &[OwnedClauseParam]) {
    e.u32(params.len() as u32);
    for cp in params {
        e.u32(cp.local_id);
        e.opt_def(cp.def_id);
        e.str(&cp.name);
        e.bool(cp.is_quote);
        e.span(cp.span);
        match &cp.kind {
            OwnedClauseParamKind::Type => e.u8(0),
            OwnedClauseParamKind::Positional(ex) => {
                e.u8(1);
                e.u32(ex.0);
            }
            OwnedClauseParamKind::Optional(ty, def) => {
                e.u8(2);
                e.u32(ty.0);
                e.u32(def.0);
            }
            OwnedClauseParamKind::Variadic(ex) => {
                e.u8(3);
                e.u32(ex.0);
            }
            OwnedClauseParamKind::TraitBound(ex) => {
                e.u8(4);
                e.u32(ex.0);
            }
        }
    }
}

fn dec_clause_params(d: &mut Dec<'_>) -> Result<Vec<OwnedClauseParam>, String> {
    let n = d.u32()? as usize;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let local_id = d.u32()?;
        let def_id = d.opt_def()?;
        let name = d.str()?;
        let is_quote = d.bool()?;
        let span = d.span()?;
        let tag = d.u8()?;
        let kind = match tag {
            0 => OwnedClauseParamKind::Type,
            1 => OwnedClauseParamKind::Positional(OwnedExprId(d.u32()?)),
            2 => OwnedClauseParamKind::Optional(OwnedExprId(d.u32()?), OwnedExprId(d.u32()?)),
            3 => OwnedClauseParamKind::Variadic(OwnedExprId(d.u32()?)),
            4 => OwnedClauseParamKind::TraitBound(OwnedExprId(d.u32()?)),
            _ => return Err(format!("invalid clause param tag {tag}")),
        };
        out.push(OwnedClauseParam {
            local_id,
            def_id,
            name,
            is_quote,
            kind,
            span,
        });
    }
    Ok(out)
}

fn enc_clause_constraints(e: &mut Enc, cs: &[OwnedClauseConstraint]) {
    e.u32(cs.len() as u32);
    for c in cs {
        e.opt_str(&c.label);
        e.span(c.span);
        match &c.kind {
            OwnedClauseConstraintKind::Requires(ex) => {
                e.u8(0);
                e.u32(ex.0);
            }
            OwnedClauseConstraintKind::Ensures(ex) => {
                e.u8(1);
                e.u32(ex.0);
            }
            OwnedClauseConstraintKind::Decreases(ex) => {
                e.u8(2);
                e.u32(ex.0);
            }
            OwnedClauseConstraintKind::OutcomeUnconditional(ex) => {
                e.u8(3);
                e.u32(ex.0);
            }
            OwnedClauseConstraintKind::OutcomeCases(cases) => {
                e.u8(4);
                e.u32(cases.len() as u32);
                for oc in cases {
                    e.opt_str(&oc.label);
                    e.opt_expr(oc.condition);
                    e.u32(oc.effect.0);
                    e.span(oc.span);
                }
            }
        }
    }
}

fn dec_clause_constraints(d: &mut Dec<'_>) -> Result<Vec<OwnedClauseConstraint>, String> {
    let n = d.u32()? as usize;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let label = d.opt_str()?;
        let span = d.span()?;
        let tag = d.u8()?;
        let kind = match tag {
            0 => OwnedClauseConstraintKind::Requires(OwnedExprId(d.u32()?)),
            1 => OwnedClauseConstraintKind::Ensures(OwnedExprId(d.u32()?)),
            2 => OwnedClauseConstraintKind::Decreases(OwnedExprId(d.u32()?)),
            3 => OwnedClauseConstraintKind::OutcomeUnconditional(OwnedExprId(d.u32()?)),
            4 => {
                let cn = d.u32()? as usize;
                let mut cases = Vec::with_capacity(cn);
                for _ in 0..cn {
                    cases.push(OwnedOutcomeCase {
                        label: d.opt_str()?,
                        condition: d.opt_expr()?,
                        effect: OwnedExprId(d.u32()?),
                        span: d.span()?,
                    });
                }
                OwnedClauseConstraintKind::OutcomeCases(cases)
            }
            _ => return Err(format!("invalid constraint tag {tag}")),
        };
        out.push(OwnedClauseConstraint { label, kind, span });
    }
    Ok(out)
}

fn enc_field_def(e: &mut Enc, f: &OwnedFieldDef) {
    e.u32(f.local_id);
    e.str(&f.name);
    e.u32(f.ty.0);
    e.opt_expr(f.default);
    e.u8(f.visibility);
    e.span(f.span);
}

fn dec_field_def(d: &mut Dec<'_>) -> Result<OwnedFieldDef, String> {
    Ok(OwnedFieldDef {
        local_id: d.u32()?,
        name: d.str()?,
        ty: OwnedExprId(d.u32()?),
        default: d.opt_expr()?,
        visibility: d.u8()?,
        span: d.span()?,
    })
}

fn enc_block(e: &mut Enc, b: &OwnedBlock) {
    e.u32(b.local_id);
    e.u32(b.stmts.len() as u32);
    for s in &b.stmts {
        e.u32(s.0);
    }
    e.opt_expr(b.expr);
    e.span(b.span);
}

fn dec_block(d: &mut Dec<'_>) -> Result<OwnedBlock, String> {
    let local_id = d.u32()?;
    let n = d.u32()? as usize;
    let mut stmts = Vec::with_capacity(n);
    for _ in 0..n {
        stmts.push(OwnedExprId(d.u32()?));
    }
    let expr = d.opt_expr()?;
    let span = d.span()?;
    Ok(OwnedBlock {
        local_id,
        stmts,
        expr,
        span,
    })
}

fn enc_args(e: &mut Enc, args: &[OwnedArg]) {
    e.u32(args.len() as u32);
    for a in args {
        match a {
            OwnedArg::Positional(ex) => {
                e.u8(0);
                e.u32(ex.0);
            }
            OwnedArg::Property(n, ex) => {
                e.u8(5);
                e.str(n);
                e.u32(ex.0);
            }
            OwnedArg::Named(n, ex) => {
                e.u8(1);
                e.str(n);
                e.u32(ex.0);
            }
            OwnedArg::Expand(ex) => {
                e.u8(2);
                e.u32(ex.0);
            }
            OwnedArg::Implicit(ex) => {
                e.u8(3);
                e.u32(ex.0);
            }
            OwnedArg::PostLambda(ex) => {
                e.u8(4);
                e.u32(ex.0);
            }
        }
    }
}

fn dec_args(d: &mut Dec<'_>) -> Result<Vec<OwnedArg>, String> {
    let n = d.u32()? as usize;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let tag = d.u8()?;
        out.push(match tag {
            0 => OwnedArg::Positional(OwnedExprId(d.u32()?)),
            5 => OwnedArg::Property(d.str()?, OwnedExprId(d.u32()?)),
            1 => OwnedArg::Named(d.str()?, OwnedExprId(d.u32()?)),
            2 => OwnedArg::Expand(OwnedExprId(d.u32()?)),
            3 => OwnedArg::Implicit(OwnedExprId(d.u32()?)),
            4 => OwnedArg::PostLambda(OwnedExprId(d.u32()?)),
            _ => return Err(format!("invalid arg tag {tag}")),
        });
    }
    Ok(out)
}

fn enc_pat_arms(e: &mut Enc, arms: &[OwnedPatternArm]) {
    e.u32(arms.len() as u32);
    for a in arms {
        e.u32(a.pat.0);
        e.opt_expr(a.guard);
        e.u32(a.body.0);
        e.span(a.span);
    }
}

fn dec_pat_arms(d: &mut Dec<'_>) -> Result<Vec<OwnedPatternArm>, String> {
    let n = d.u32()? as usize;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(OwnedPatternArm {
            pat: OwnedPatId(d.u32()?),
            guard: d.opt_expr()?,
            body: OwnedExprId(d.u32()?),
            span: d.span()?,
        });
    }
    Ok(out)
}

fn enc_code_subs(e: &mut Enc, subs: &[OwnedCodeSub]) {
    e.u32(subs.len() as u32);
    for s in subs {
        e.str(&s.port);
        e.u32(s.binding.0);
    }
}

fn dec_code_subs(d: &mut Dec<'_>) -> Result<Vec<OwnedCodeSub>, String> {
    let n = d.u32()? as usize;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(OwnedCodeSub {
            port: d.str()?,
            binding: OwnedExprId(d.u32()?),
        });
    }
    Ok(out)
}

fn enc_code_ctx(e: &mut Enc, ctx: &[OwnedCodeCtxBinding]) {
    e.u32(ctx.len() as u32);
    for b in ctx {
        e.u32(b.local_id);
        e.str(&b.name);
        e.u32(b.ty.0);
        e.opt_expr(b.default);
    }
}

fn dec_code_ctx(d: &mut Dec<'_>) -> Result<Vec<OwnedCodeCtxBinding>, String> {
    let n = d.u32()? as usize;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(OwnedCodeCtxBinding {
            local_id: d.u32()?,
            name: d.str()?,
            ty: OwnedExprId(d.u32()?),
            default: d.opt_expr()?,
        });
    }
    Ok(out)
}

fn enc_binop(e: &mut Enc, op: OwnedBinOp) {
    let (tag, pf) = op.tag_and_postfix();
    e.u8(tag);
    e.u32(pf);
}

fn dec_binop(d: &mut Dec<'_>) -> Result<OwnedBinOp, String> {
    let v = d.u8()?;
    let pf = hir::OpPostfix::from_u32(d.u32()?);
    match v {
        1 => Ok(OwnedBinOp::Add(pf)),
        2 => Ok(OwnedBinOp::Sub(pf)),
        3 => Ok(OwnedBinOp::Mul(pf)),
        4 => Ok(OwnedBinOp::Div(pf)),
        5 => Ok(OwnedBinOp::Rem(pf)),
        6 => Ok(OwnedBinOp::Eq),
        7 => Ok(OwnedBinOp::Ne),
        8 => Ok(OwnedBinOp::Lt(pf)),
        9 => Ok(OwnedBinOp::Gt(pf)),
        10 => Ok(OwnedBinOp::Le),
        11 => Ok(OwnedBinOp::Ge),
        12 => Ok(OwnedBinOp::And),
        13 => Ok(OwnedBinOp::Or),
        14 => Ok(OwnedBinOp::Implies),
        _ => Err(format!("invalid binop {v}")),
    }
}

fn enc_expr(e: &mut Enc, ex: &OwnedExpr) {
    e.u32(ex.local_id);
    e.u32(ex.owner_raw);
    e.span(ex.span);
    match &ex.kind {
        OwnedExprKind::Lit(l) => {
            e.u8(0);
            match l {
                OwnedLit::Integer(s) => {
                    e.u8(0);
                    e.str(s);
                }
                OwnedLit::Float(s) => {
                    e.u8(1);
                    e.str(s);
                }
                OwnedLit::String(s) => {
                    e.u8(2);
                    e.str(s);
                }
                OwnedLit::Bool(b) => {
                    e.u8(3);
                    e.bool(*b);
                }
                OwnedLit::Char(c) => {
                    e.u8(4);
                    e.u32(*c as u32);
                }
                OwnedLit::Symbol(s) => {
                    e.u8(5);
                    e.str(s);
                }
            }
        }
        OwnedExprKind::Unit => e.u8(1),
        OwnedExprKind::Null => e.u8(2),
        OwnedExprKind::Undefined => e.u8(3),
        OwnedExprKind::Builtin(s) => {
            e.u8(4);
            e.str(s);
        }
        OwnedExprKind::UnresolvedIdent(s) => {
            e.u8(5);
            e.str(s);
        }
        OwnedExprKind::ResolvedLocal(s, lid) => {
            e.u8(6);
            e.str(s);
            e.u32(*lid);
        }
        OwnedExprKind::ResolvedFnParam(s, lid) => {
            e.u8(7);
            e.str(s);
            e.u32(*lid);
        }
        OwnedExprKind::ResolvedClauseParam(s, (p, i)) => {
            e.u8(8);
            e.str(s);
            e.u32(*p);
            e.u32(*i);
        }
        OwnedExprKind::ResolvedDef {
            name,
            has_clause_param,
            def_id,
        } => {
            e.u8(9);
            e.str(name);
            e.bool(*has_clause_param);
            e.u32(def_id.0);
            e.u32(def_id.1);
        }
        OwnedExprKind::ResolvedLoopLabel(s, lid) => {
            e.u8(10);
            e.str(s);
            e.u32(*lid);
        }
        OwnedExprKind::Path { segments, res } => {
            e.u8(11);
            e.u32(segments.len() as u32);
            for seg in segments {
                e.str(&seg.name);
                enc_args(e, &seg.args);
            }
            e.opt_def(*res);
        }
        OwnedExprKind::SelfValue => e.u8(12),
        OwnedExprKind::RefinementValueSubject => e.u8(103),
        OwnedExprKind::Projection(base, name) => {
            e.u8(13);
            e.u32(base.0);
            e.str(name);
        }
        OwnedExprKind::ExtendedApplication(c, args) => {
            e.u8(101);
            e.u32(c.0);
            enc_args(e, args);
        }
        OwnedExprKind::Application(c, args) => {
            e.u8(14);
            e.u32(c.0);
            enc_args(e, args);
        }
        OwnedExprKind::NFApplication(c, args) => {
            e.u8(15);
            e.u32(c.0);
            enc_args(e, args);
        }
        OwnedExprKind::Index(c, args) => {
            e.u8(16);
            e.u32(c.0);
            enc_args(e, args);
        }
        OwnedExprKind::Binary(op, l, r) => {
            e.u8(17);
            enc_binop(e, *op);
            e.u32(l.0);
            e.u32(r.0);
        }
        OwnedExprKind::Unary(op, x) => {
            e.u8(18);
            e.u8(*op as u8);
            e.u32(x.0);
        }
        OwnedExprKind::If(c, t, el) => {
            e.u8(19);
            e.u32(c.0);
            enc_block(e, t);
            e.opt_expr(*el);
        }
        OwnedExprKind::When(arms) => {
            e.u8(20);
            e.u32(arms.len() as u32);
            for a in arms {
                e.opt_expr(a.cond);
                e.u32(a.body.0);
                e.span(a.span);
            }
        }
        OwnedExprKind::InlineControl(x) => {
            e.u8(21);
            e.u32(x.0);
        }
        OwnedExprKind::InlineIf {
            cond,
            then_expr,
            else_expr,
        } => {
            e.u8(22);
            e.u32(cond.0);
            e.u32(then_expr.0);
            e.opt_expr(*else_expr);
        }
        OwnedExprKind::Block(b) => {
            e.u8(23);
            enc_block(e, b);
        }
        OwnedExprKind::UnsafeBlock(b) => {
            e.u8(24);
            enc_block(e, b);
        }
        OwnedExprKind::ComptimeBlock(b) => {
            e.u8(25);
            enc_block(e, b);
        }
        OwnedExprKind::Loop(b) => {
            e.u8(26);
            enc_block(e, b);
        }
        OwnedExprKind::Match(s, arms) => {
            e.u8(27);
            e.u32(s.0);
            enc_pat_arms(e, arms);
        }
        OwnedExprKind::Let(d) => {
            e.u8(28);
            e.u32(d.local_id);
            e.bool(d.mutable);
            e.bool(d.comptime);
            e.u32(d.pat.0);
            e.opt_expr(d.guard);
            e.opt_expr(d.otherwise);
            e.opt_expr(d.ty);
            e.opt_expr(d.init);
            e.span(d.span);
        }
        OwnedExprKind::Semi(x) => {
            e.u8(29);
            e.u32(x.0);
        }
        OwnedExprKind::Assign(l, r) => {
            e.u8(30);
            e.u32(l.0);
            e.u32(r.0);
        }
        OwnedExprKind::AssignOp(op, l, r) => {
            e.u8(31);
            enc_binop(e, *op);
            e.u32(l.0);
            e.u32(r.0);
        }
        OwnedExprKind::Return(opt) => {
            e.u8(32);
            e.opt_expr(*opt);
        }
        OwnedExprKind::Break(lbl, tgt) => {
            e.u8(33);
            e.str(lbl);
            e.opt_u32(*tgt);
        }
        OwnedExprKind::Continue(lbl, tgt) => {
            e.u8(34);
            e.str(lbl);
            e.opt_u32(*tgt);
        }
        OwnedExprKind::Ref(x) => {
            e.u8(35);
            e.u32(x.0);
        }
        OwnedExprKind::Deref(x) => {
            e.u8(36);
            e.u32(x.0);
        }
        OwnedExprKind::Tuple(es) => {
            e.u8(37);
            e.u32(es.len() as u32);
            for x in es {
                e.u32(x.0);
            }
        }
        OwnedExprKind::List(es) => {
            e.u8(38);
            e.u32(es.len() as u32);
            for x in es {
                e.u32(x.0);
            }
        }
        OwnedExprKind::Object(ents) => {
            e.u8(39);
            e.u32(ents.len() as u32);
            for ent in ents {
                match ent {
                    OwnedObjectEntry::Value(x) => {
                        e.u8(0);
                        e.u32(x.0);
                    }
                    OwnedObjectEntry::Property(n, x, sp) => {
                        e.u8(1);
                        e.str(n);
                        e.u32(x.0);
                        e.span(*sp);
                    }
                }
            }
        }
        OwnedExprKind::Closure {
            params,
            ret_ty,
            body,
        } => {
            e.u8(40);
            e.u32(params.len() as u32);
            for p in params {
                e.u32(p.local_id);
                e.u32(p.pat.0);
                e.opt_expr(p.ty);
                e.span(p.span);
            }
            e.opt_expr(*ret_ty);
            e.u32(body.0);
        }
        OwnedExprKind::Cast(a, b) => {
            e.u8(41);
            e.u32(a.0);
            e.u32(b.0);
        }
        OwnedExprKind::DynCast(a, b) => {
            e.u8(42);
            e.u32(a.0);
            e.u32(b.0);
        }
        OwnedExprKind::OptionPropagate(x) => {
            e.u8(43);
            e.u32(x.0);
        }
        OwnedExprKind::ErrorNew(x) => {
            e.u8(44);
            e.u32(x.0);
        }
        OwnedExprKind::ErrorPropagate(x) => {
            e.u8(45);
            e.u32(x.0);
        }
        OwnedExprKind::ErrorHandle {
            value,
            before,
            arms,
            after,
        } => {
            e.u8(46);
            e.u32(value.0);
            enc_pat_arms(
                e,
                before.as_deref().map(std::slice::from_ref).unwrap_or(&[]),
            );
            enc_pat_arms(e, arms);
            enc_pat_arms(e, after.as_deref().map(std::slice::from_ref).unwrap_or(&[]));
        }
        OwnedExprKind::EffectRequest(x) => {
            e.u8(47);
            e.u32(x.0);
        }
        OwnedExprKind::EffectHandle(c, arms) => {
            e.u8(48);
            e.u32(c.0);
            enc_pat_arms(e, arms);
        }
        OwnedExprKind::Resume(opt) => {
            e.u8(49);
            e.opt_expr(*opt);
        }
        OwnedExprKind::CodeQuote(x, subs) => {
            e.u8(50);
            e.u32(x.0);
            enc_code_subs(e, subs);
        }
        OwnedExprKind::CodePatternQuote(p, subs) => {
            e.u8(51);
            e.u32(p.0);
            enc_code_subs(e, subs);
        }
        OwnedExprKind::CodeSplice(x, subs) => {
            e.u8(52);
            e.u32(x.0);
            enc_code_subs(e, subs);
        }
        OwnedExprKind::ContextualExprType(ctx, res) => {
            e.u8(53);
            enc_code_ctx(e, ctx);
            e.u32(res.0);
        }
        OwnedExprKind::UnsafeContextualExprType(ctx, res) => {
            e.u8(107);
            enc_code_ctx(e, ctx);
            e.u32(res.0);
        }
        OwnedExprKind::ContextualPatternType(subj, ctx) => {
            e.u8(54);
            e.u32(subj.0);
            enc_code_ctx(e, ctx);
        }
        OwnedExprKind::Assumes(x) => {
            e.u8(55);
            e.u32(x.0);
        }
        OwnedExprKind::Asserts(x) => {
            e.u8(56);
            e.u32(x.0);
        }
        OwnedExprKind::Invariant(x) => {
            e.u8(57);
            e.u32(x.0);
        }
        OwnedExprKind::Decreases(x) => {
            e.u8(58);
            e.u32(x.0);
        }
        OwnedExprKind::TakeCell(x) => {
            e.u8(59);
            e.u32(x.0);
        }
        OwnedExprKind::TakeRefCell { target, range } => {
            e.u8(60);
            e.u32(target.0);
            e.opt_expr(*range);
        }
        OwnedExprKind::TakeReach(x) => {
            e.u8(104);
            e.u32(x.0);
        }
        OwnedExprKind::TakeCallOutcomes(x) => {
            e.u8(105);
            e.u32(x.0);
        }
        OwnedExprKind::TakeDropOutcomes(x) => {
            e.u8(108);
            e.u32(x.0);
        }
        OwnedExprKind::TakeCallView(x) => {
            e.u8(106);
            e.u32(x.0);
        }
        OwnedExprKind::TakeBitVec(x) => {
            e.u8(61);
            e.u32(x.0);
        }
        OwnedExprKind::TakeIntrinsic(x) => {
            e.u8(62);
            e.u32(x.0);
        }
        OwnedExprKind::TypeOf(x) => {
            e.u8(63);
            e.u32(x.0);
        }
        OwnedExprKind::TyPtr(x) => {
            e.u8(64);
            e.u32(x.0);
        }
        OwnedExprKind::TyOptional(x) => {
            e.u8(65);
            e.u32(x.0);
        }
        OwnedExprKind::TyTraitObject(x) => {
            e.u8(66);
            e.u32(x.0);
        }
        OwnedExprKind::LiftType(x) => {
            e.u8(67);
            e.u32(x.0);
        }
        OwnedExprKind::TyFn {
            is_comptime,
            is_pure,
            is_unsafe,
            is_nf,
            params,
        } => {
            e.u8(68);
            e.bool(*is_comptime);
            e.bool(*is_pure);
            e.bool(*is_unsafe);
            e.bool(*is_nf);
            e.u32(params.len() as u32);
            for p in params {
                enc_ty_param(e, p);
            }
        }
        OwnedExprKind::TyFnArrow(a, b) => {
            e.u8(69);
            e.u32(a.0);
            e.u32(b.0);
        }
        OwnedExprKind::TyClosure(a, b) => {
            e.u8(82);
            e.u32(a.0);
            e.u32(b.0);
        }
        OwnedExprKind::TyClosureEnvironment(bindings) => {
            e.u8(97);
            e.u32(bindings.len() as u32);
            for (name, ty) in bindings {
                e.str(name);
                e.u32(ty.0);
            }
        }
        OwnedExprKind::TakeTagName(x) => {
            e.u8(83);
            e.u32(x.0);
        }
        OwnedExprKind::TakeAttribute(x) => {
            e.u8(96);
            e.u32(x.0);
        }
        OwnedExprKind::TakeOld(x) => {
            e.u8(84);
            e.u32(x.0);
        }
        OwnedExprKind::LiteralConversion { literal, suffix } => {
            e.u8(85);
            e.u32(literal.0);
            e.str(suffix);
        }
        OwnedExprKind::ErrorQualifiedType(a, b) => {
            e.u8(70);
            e.u32(a.0);
            e.u32(b.0);
        }
        OwnedExprKind::EffectQualifiedType(a, b) => {
            e.u8(71);
            e.u32(a.0);
            e.u32(b.0);
        }
        OwnedExprKind::ReachabilityQualifiedType { targets, inner } => {
            e.u8(72);
            e.u32(targets.len() as u32);
            for t in targets {
                e.u32(t.0);
            }
            e.u32(inner.0);
        }
        OwnedExprKind::TraitBound(a, b) => {
            e.u8(73);
            e.u32(a.0);
            e.u32(b.0);
        }
        OwnedExprKind::TyPlaceholder => e.u8(74),
        OwnedExprKind::TyNoReturn => e.u8(75),
        OwnedExprKind::TyVoid => e.u8(76),
        OwnedExprKind::TyAny => e.u8(77),
        OwnedExprKind::TyType => e.u8(78),
        OwnedExprKind::TySelf => e.u8(79),
        OwnedExprKind::Item(decl) => {
            e.u8(80);
            e.u32(decl.0);
        }
        OwnedExprKind::Range {
            start,
            end,
            inclusive,
        } => {
            e.u8(86);
            e.opt_expr(*start);
            e.opt_expr(*end);
            e.bool(*inclusive);
        }
        OwnedExprKind::For {
            label,
            pat,
            guard,
            iter,
            body,
        } => {
            e.u8(87);
            e.opt_str(label);
            e.u32(pat.0);
            e.opt_expr(*guard);
            e.u32(iter.0);
            enc_block(e, body);
        }
        OwnedExprKind::InlineFor {
            label,
            pat,
            iter,
            body,
        } => {
            e.u8(88);
            e.opt_str(label);
            e.u32(pat.0);
            e.u32(iter.0);
            e.u32(body.0);
        }
        OwnedExprKind::TakeTupleEnumerate(x) => {
            e.u8(89);
            e.u32(x.0);
        }
        OwnedExprKind::TakeTupleIndexed(x) => {
            e.u8(90);
            e.u32(x.0);
        }
        OwnedExprKind::Defer(x) => {
            e.u8(91);
            e.u32(x.0);
        }
        OwnedExprKind::TacticParameter(index) => {
            e.u8(102);
            e.u32(*index);
        }
        OwnedExprKind::PostLambdaBody(b) => {
            e.u8(92);
            e.u32(b.0);
        }
        OwnedExprKind::MultiDeref(x) => {
            e.u8(93);
            e.u32(x.0);
        }
        OwnedExprKind::DstDeref(x) => {
            e.u8(99);
            e.u32(x.0);
        }
        OwnedExprKind::Attributed(a, t) => {
            e.u8(100);
            e.u32(a.0);
            e.u32(t.0);
        }
        OwnedExprKind::HandlerApplication(a, b) => {
            e.u8(94);
            e.u32(a.0);
            e.u32(b.0);
        }
        OwnedExprKind::Await(x) => {
            e.u8(95);
            e.u32(x.0);
        }
        OwnedExprKind::RefinedType { requirement, base } => {
            e.u8(98);
            e.u32(requirement.0);
            e.u32(base.0);
        }
        OwnedExprKind::Invalid => e.u8(81),
    }
}

fn dec_expr(d: &mut Dec<'_>) -> Result<OwnedExpr, String> {
    let local_id = d.u32()?;
    let owner_raw = d.u32()?;
    let span = d.span()?;
    let tag = d.u8()?;
    let kind = match tag {
        0 => {
            let ltag = d.u8()?;
            OwnedExprKind::Lit(match ltag {
                0 => OwnedLit::Integer(d.str()?),
                1 => OwnedLit::Float(d.str()?),
                2 => OwnedLit::String(d.str()?),
                3 => OwnedLit::Bool(d.bool()?),
                4 => OwnedLit::Char(char::from_u32(d.u32()?).unwrap_or('\0')),
                5 => OwnedLit::Symbol(d.str()?),
                _ => return Err(format!("invalid lit tag {ltag}")),
            })
        }
        1 => OwnedExprKind::Unit,
        2 => OwnedExprKind::Null,
        3 => OwnedExprKind::Undefined,
        4 => OwnedExprKind::Builtin(d.str()?),
        5 => OwnedExprKind::UnresolvedIdent(d.str()?),
        6 => OwnedExprKind::ResolvedLocal(d.str()?, d.u32()?),
        7 => OwnedExprKind::ResolvedFnParam(d.str()?, d.u32()?),
        8 => OwnedExprKind::ResolvedClauseParam(d.str()?, (d.u32()?, d.u32()?)),
        9 => OwnedExprKind::ResolvedDef {
            name: d.str()?,
            has_clause_param: d.bool()?,
            def_id: (d.u32()?, d.u32()?),
        },
        10 => OwnedExprKind::ResolvedLoopLabel(d.str()?, d.u32()?),
        11 => {
            let n = d.u32()? as usize;
            let mut segments = Vec::with_capacity(n);
            for _ in 0..n {
                segments.push(OwnedPathSegment {
                    name: d.str()?,
                    args: dec_args(d)?,
                });
            }
            OwnedExprKind::Path {
                segments,
                res: d.opt_def()?,
            }
        }
        12 => OwnedExprKind::SelfValue,
        103 => OwnedExprKind::RefinementValueSubject,
        13 => OwnedExprKind::Projection(OwnedExprId(d.u32()?), d.str()?),
        102 => OwnedExprKind::TacticParameter(d.u32()?),
        101 => OwnedExprKind::ExtendedApplication(OwnedExprId(d.u32()?), dec_args(d)?),
        14 => OwnedExprKind::Application(OwnedExprId(d.u32()?), dec_args(d)?),
        15 => OwnedExprKind::NFApplication(OwnedExprId(d.u32()?), dec_args(d)?),
        16 => OwnedExprKind::Index(OwnedExprId(d.u32()?), dec_args(d)?),
        17 => OwnedExprKind::Binary(dec_binop(d)?, OwnedExprId(d.u32()?), OwnedExprId(d.u32()?)),
        18 => {
            let op = if d.u8()? == 0 {
                OwnedUnOp::Neg
            } else {
                OwnedUnOp::Not
            };
            OwnedExprKind::Unary(op, OwnedExprId(d.u32()?))
        }
        19 => OwnedExprKind::If(OwnedExprId(d.u32()?), dec_block(d)?, d.opt_expr()?),
        20 => {
            let n = d.u32()? as usize;
            let mut arms = Vec::with_capacity(n);
            for _ in 0..n {
                arms.push(OwnedCondArm {
                    cond: d.opt_expr()?,
                    body: OwnedExprId(d.u32()?),
                    span: d.span()?,
                });
            }
            OwnedExprKind::When(arms)
        }
        21 => OwnedExprKind::InlineControl(OwnedExprId(d.u32()?)),
        22 => OwnedExprKind::InlineIf {
            cond: OwnedExprId(d.u32()?),
            then_expr: OwnedExprId(d.u32()?),
            else_expr: d.opt_expr()?,
        },
        23 => OwnedExprKind::Block(dec_block(d)?),
        24 => OwnedExprKind::UnsafeBlock(dec_block(d)?),
        25 => OwnedExprKind::ComptimeBlock(dec_block(d)?),
        26 => OwnedExprKind::Loop(dec_block(d)?),
        27 => OwnedExprKind::Match(OwnedExprId(d.u32()?), dec_pat_arms(d)?),
        28 => OwnedExprKind::Let(OwnedLetDecl {
            local_id: d.u32()?,
            mutable: d.bool()?,
            comptime: d.bool()?,
            pat: OwnedPatId(d.u32()?),
            guard: d.opt_expr()?,
            otherwise: d.opt_expr()?,
            ty: d.opt_expr()?,
            init: d.opt_expr()?,
            span: d.span()?,
        }),
        29 => OwnedExprKind::Semi(OwnedExprId(d.u32()?)),
        30 => OwnedExprKind::Assign(OwnedExprId(d.u32()?), OwnedExprId(d.u32()?)),
        31 => OwnedExprKind::AssignOp(dec_binop(d)?, OwnedExprId(d.u32()?), OwnedExprId(d.u32()?)),
        32 => OwnedExprKind::Return(d.opt_expr()?),
        33 => OwnedExprKind::Break(d.str()?, d.opt_u32()?),
        34 => OwnedExprKind::Continue(d.str()?, d.opt_u32()?),
        35 => OwnedExprKind::Ref(OwnedExprId(d.u32()?)),
        36 => OwnedExprKind::Deref(OwnedExprId(d.u32()?)),
        37 => {
            let n = d.u32()? as usize;
            let mut v = Vec::with_capacity(n);
            for _ in 0..n {
                v.push(OwnedExprId(d.u32()?));
            }
            OwnedExprKind::Tuple(v)
        }
        38 => {
            let n = d.u32()? as usize;
            let mut v = Vec::with_capacity(n);
            for _ in 0..n {
                v.push(OwnedExprId(d.u32()?));
            }
            OwnedExprKind::List(v)
        }
        39 => {
            let n = d.u32()? as usize;
            let mut v = Vec::with_capacity(n);
            for _ in 0..n {
                let t = d.u8()?;
                v.push(if t == 0 {
                    OwnedObjectEntry::Value(OwnedExprId(d.u32()?))
                } else {
                    OwnedObjectEntry::Property(d.str()?, OwnedExprId(d.u32()?), d.span()?)
                });
            }
            OwnedExprKind::Object(v)
        }
        40 => {
            let n = d.u32()? as usize;
            let mut params = Vec::with_capacity(n);
            for _ in 0..n {
                params.push(OwnedClosureParam {
                    local_id: d.u32()?,
                    pat: OwnedPatId(d.u32()?),
                    ty: d.opt_expr()?,
                    span: d.span()?,
                });
            }
            OwnedExprKind::Closure {
                params,
                ret_ty: d.opt_expr()?,
                body: OwnedBodyId(d.u32()?),
            }
        }
        41 => OwnedExprKind::Cast(OwnedExprId(d.u32()?), OwnedExprId(d.u32()?)),
        42 => OwnedExprKind::DynCast(OwnedExprId(d.u32()?), OwnedExprId(d.u32()?)),
        43 => OwnedExprKind::OptionPropagate(OwnedExprId(d.u32()?)),
        44 => OwnedExprKind::ErrorNew(OwnedExprId(d.u32()?)),
        45 => OwnedExprKind::ErrorPropagate(OwnedExprId(d.u32()?)),
        46 => {
            let value = OwnedExprId(d.u32()?);
            let before = dec_pat_arms(d)?.into_iter().next().map(Box::new);
            let arms = dec_pat_arms(d)?;
            let after = dec_pat_arms(d)?.into_iter().next().map(Box::new);
            OwnedExprKind::ErrorHandle {
                value,
                before,
                arms,
                after,
            }
        }
        47 => OwnedExprKind::EffectRequest(OwnedExprId(d.u32()?)),
        48 => OwnedExprKind::EffectHandle(OwnedExprId(d.u32()?), dec_pat_arms(d)?),
        49 => OwnedExprKind::Resume(d.opt_expr()?),
        50 => OwnedExprKind::CodeQuote(OwnedExprId(d.u32()?), dec_code_subs(d)?),
        51 => OwnedExprKind::CodePatternQuote(OwnedPatId(d.u32()?), dec_code_subs(d)?),
        52 => OwnedExprKind::CodeSplice(OwnedExprId(d.u32()?), dec_code_subs(d)?),
        53 => OwnedExprKind::ContextualExprType(dec_code_ctx(d)?, OwnedExprId(d.u32()?)),
        54 => OwnedExprKind::ContextualPatternType(OwnedExprId(d.u32()?), dec_code_ctx(d)?),
        55 => OwnedExprKind::Assumes(OwnedExprId(d.u32()?)),
        56 => OwnedExprKind::Asserts(OwnedExprId(d.u32()?)),
        57 => OwnedExprKind::Invariant(OwnedExprId(d.u32()?)),
        58 => OwnedExprKind::Decreases(OwnedExprId(d.u32()?)),
        59 => OwnedExprKind::TakeCell(OwnedExprId(d.u32()?)),
        60 => OwnedExprKind::TakeRefCell {
            target: OwnedExprId(d.u32()?),
            range: d.opt_expr()?,
        },
        61 => OwnedExprKind::TakeBitVec(OwnedExprId(d.u32()?)),
        62 => OwnedExprKind::TakeIntrinsic(OwnedExprId(d.u32()?)),
        63 => OwnedExprKind::TypeOf(OwnedExprId(d.u32()?)),
        64 => OwnedExprKind::TyPtr(OwnedExprId(d.u32()?)),
        65 => OwnedExprKind::TyOptional(OwnedExprId(d.u32()?)),
        66 => OwnedExprKind::TyTraitObject(OwnedExprId(d.u32()?)),
        67 => OwnedExprKind::LiftType(OwnedExprId(d.u32()?)),
        68 => {
            let is_comptime = d.bool()?;
            let is_pure = d.bool()?;
            let is_unsafe = d.bool()?;
            let is_nf = d.bool()?;
            let n = d.u32()? as usize;
            let mut params = Vec::with_capacity(n);
            for _ in 0..n {
                params.push(dec_ty_param(d)?);
            }
            OwnedExprKind::TyFn {
                is_comptime,
                is_pure,
                is_unsafe,
                is_nf,
                params,
            }
        }
        69 => OwnedExprKind::TyFnArrow(OwnedExprId(d.u32()?), OwnedExprId(d.u32()?)),
        70 => OwnedExprKind::ErrorQualifiedType(OwnedExprId(d.u32()?), OwnedExprId(d.u32()?)),
        71 => OwnedExprKind::EffectQualifiedType(OwnedExprId(d.u32()?), OwnedExprId(d.u32()?)),
        72 => {
            let n = d.u32()? as usize;
            let mut targets = Vec::with_capacity(n);
            for _ in 0..n {
                targets.push(OwnedExprId(d.u32()?));
            }
            OwnedExprKind::ReachabilityQualifiedType {
                targets,
                inner: OwnedExprId(d.u32()?),
            }
        }
        73 => OwnedExprKind::TraitBound(OwnedExprId(d.u32()?), OwnedExprId(d.u32()?)),
        74 => OwnedExprKind::TyPlaceholder,
        75 => OwnedExprKind::TyNoReturn,
        76 => OwnedExprKind::TyVoid,
        77 => OwnedExprKind::TyAny,
        78 => OwnedExprKind::TyType,
        79 => OwnedExprKind::TySelf,
        80 => OwnedExprKind::Item(DeclId(d.u32()?)),
        81 => OwnedExprKind::Invalid,
        82 => OwnedExprKind::TyClosure(OwnedExprId(d.u32()?), OwnedExprId(d.u32()?)),
        83 => OwnedExprKind::TakeTagName(OwnedExprId(d.u32()?)),
        84 => OwnedExprKind::TakeOld(OwnedExprId(d.u32()?)),
        85 => OwnedExprKind::LiteralConversion {
            literal: OwnedExprId(d.u32()?),
            suffix: d.str()?,
        },
        86 => OwnedExprKind::Range {
            start: d.opt_expr()?,
            end: d.opt_expr()?,
            inclusive: d.bool()?,
        },
        87 => OwnedExprKind::For {
            label: d.opt_str()?,
            pat: OwnedPatId(d.u32()?),
            guard: d.opt_expr()?,
            iter: OwnedExprId(d.u32()?),
            body: dec_block(d)?,
        },
        88 => OwnedExprKind::InlineFor {
            label: d.opt_str()?,
            pat: OwnedPatId(d.u32()?),
            iter: OwnedExprId(d.u32()?),
            body: OwnedExprId(d.u32()?),
        },
        89 => OwnedExprKind::TakeTupleEnumerate(OwnedExprId(d.u32()?)),
        90 => OwnedExprKind::TakeTupleIndexed(OwnedExprId(d.u32()?)),
        91 => OwnedExprKind::Defer(OwnedExprId(d.u32()?)),
        92 => OwnedExprKind::PostLambdaBody(OwnedBodyId(d.u32()?)),
        93 => OwnedExprKind::MultiDeref(OwnedExprId(d.u32()?)),
        94 => OwnedExprKind::HandlerApplication(OwnedExprId(d.u32()?), OwnedExprId(d.u32()?)),
        95 => OwnedExprKind::Await(OwnedExprId(d.u32()?)),
        96 => OwnedExprKind::TakeAttribute(OwnedExprId(d.u32()?)),
        97 => {
            let n = d.u32()? as usize;
            let mut bindings = Vec::with_capacity(n);
            for _ in 0..n {
                let name = d.str()?;
                let ty = OwnedExprId(d.u32()?);
                bindings.push((name, ty));
            }
            OwnedExprKind::TyClosureEnvironment(bindings)
        }
        98 => OwnedExprKind::RefinedType {
            requirement: OwnedExprId(d.u32()?),
            base: OwnedExprId(d.u32()?),
        },
        99 => OwnedExprKind::DstDeref(OwnedExprId(d.u32()?)),
        100 => OwnedExprKind::Attributed(OwnedExprId(d.u32()?), OwnedExprId(d.u32()?)),
        104 => OwnedExprKind::TakeReach(OwnedExprId(d.u32()?)),
        105 => OwnedExprKind::TakeCallOutcomes(OwnedExprId(d.u32()?)),
        106 => OwnedExprKind::TakeCallView(OwnedExprId(d.u32()?)),
        107 => OwnedExprKind::UnsafeContextualExprType(dec_code_ctx(d)?, OwnedExprId(d.u32()?)),
        108 => OwnedExprKind::TakeDropOutcomes(OwnedExprId(d.u32()?)),
        _ => return Err(format!("invalid expr tag {tag}")),
    };
    Ok(OwnedExpr {
        local_id,
        owner_raw,
        span,
        kind,
    })
}

fn enc_field_pats(e: &mut Enc, fs: &[OwnedFieldPat]) {
    e.u32(fs.len() as u32);
    for f in fs {
        e.str(&f.name);
        e.u32(f.pat.0);
        e.span(f.span);
    }
}

fn dec_field_pats(d: &mut Dec<'_>) -> Result<Vec<OwnedFieldPat>, String> {
    let n = d.u32()? as usize;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(OwnedFieldPat {
            name: d.str()?,
            pat: OwnedPatId(d.u32()?),
            span: d.span()?,
        });
    }
    Ok(out)
}

fn enc_pat(e: &mut Enc, p: &OwnedPattern) {
    e.u32(p.local_id);
    e.span(p.span);
    match &p.kind {
        OwnedPatternKind::Wild => e.u8(0),
        OwnedPatternKind::Binding { by_ref, name, sub } => {
            e.u8(1);
            e.bool(*by_ref);
            e.str(name);
            e.opt_pat(*sub);
        }
        OwnedPatternKind::Const(x) => {
            e.u8(2);
            e.u32(x.0);
        }
        OwnedPatternKind::Comptime(x) => {
            e.u8(3);
            e.u32(x.0);
        }
        OwnedPatternKind::Tuple(ps) => {
            e.u8(4);
            e.u32(ps.len() as u32);
            for x in ps {
                e.u32(x.0);
            }
        }
        OwnedPatternKind::Struct {
            head,
            fields,
            has_rest,
        } => {
            e.u8(5);
            e.u32(head.0);
            enc_field_pats(e, fields);
            e.bool(*has_rest);
        }
        OwnedPatternKind::List { elems, rest } => {
            e.u8(6);
            e.u32(elems.len() as u32);
            for x in elems {
                e.u32(x.0);
            }
            e.opt_pat(*rest);
        }
        OwnedPatternKind::AppTuple(h, args) => {
            e.u8(7);
            e.u32(h.0);
            e.u32(args.len() as u32);
            for a in args {
                e.u32(a.0);
            }
        }
        OwnedPatternKind::AppStruct(h, fields) => {
            e.u8(8);
            e.u32(h.0);
            enc_field_pats(e, fields);
        }
        OwnedPatternKind::Projection(b, n) => {
            e.u8(9);
            e.u32(b.0);
            e.str(n);
        }
        OwnedPatternKind::OptionSome(x) => {
            e.u8(10);
            e.u32(x.0);
        }
        OwnedPatternKind::OptionNull => e.u8(11),
        OwnedPatternKind::ErrorOk(x) => {
            e.u8(12);
            e.u32(x.0);
        }
        OwnedPatternKind::ErrorErr(x) => {
            e.u8(13);
            e.u32(x.0);
        }
        OwnedPatternKind::Or(ps) => {
            e.u8(14);
            e.u32(ps.len() as u32);
            for x in ps {
                e.u32(x.0);
            }
        }
        OwnedPatternKind::Guard(pat, g) => {
            e.u8(15);
            e.u32(pat.0);
            e.u32(g.0);
        }
        OwnedPatternKind::Then(p1, ex, p2) => {
            e.u8(16);
            e.u32(p1.0);
            e.u32(ex.0);
            e.u32(p2.0);
        }
        OwnedPatternKind::Typed(pat, ty) => {
            e.u8(17);
            e.u32(pat.0);
            e.u32(ty.0);
        }
        OwnedPatternKind::Range {
            start,
            end,
            inclusive,
        } => {
            e.u8(18);
            e.opt_expr(*start);
            e.opt_expr(*end);
            e.bool(*inclusive);
        }
        OwnedPatternKind::BitVec { radix, segments } => {
            e.u8(19);
            e.u32(*radix);
            e.u32(segments.len() as u32);
            for seg in segments {
                match seg {
                    OwnedBitSegment::Literal { spelling, span } => {
                        e.u8(0);
                        e.str(spelling);
                        e.span(*span);
                    }
                    OwnedBitSegment::Typed { pat, ty } => {
                        e.u8(1);
                        e.u32(pat.0);
                        e.u32(ty.0);
                    }
                    OwnedBitSegment::Computed(ex) => {
                        e.u8(2);
                        e.u32(ex.0);
                    }
                }
            }
        }
        OwnedPatternKind::CodeSplice { expr, outputs } => {
            e.u8(20);
            e.u32(expr.0);
            e.u32(outputs.len() as u32);
            for (port, name, lid) in outputs {
                e.str(port);
                e.str(name);
                e.u32(*lid);
            }
        }
        OwnedPatternKind::NormalForm { head, args } => {
            e.u8(21);
            e.u32(head.0);
            e.u32(args.len() as u32);
            for (n, p) in args {
                e.opt_str(n);
                e.u32(p.0);
            }
        }
        OwnedPatternKind::Ref(p) => {
            e.u8(23);
            e.u32(p.0);
        }
        OwnedPatternKind::Async(p) => {
            e.u8(24);
            e.u32(p.0);
        }
        OwnedPatternKind::Not(p) => {
            e.u8(25);
            e.u32(p.0);
        }
        OwnedPatternKind::Concat(lhs, rhs) => {
            e.u8(26);
            e.u32(lhs.0);
            e.u32(rhs.0);
        }
        OwnedPatternKind::HandlerBind(pat, cap) => {
            e.u8(27);
            e.u32(pat.0);
            e.u32(cap.0);
        }
        OwnedPatternKind::Invalid => e.u8(22),
    }
}

fn dec_pat(d: &mut Dec<'_>) -> Result<OwnedPattern, String> {
    let local_id = d.u32()?;
    let span = d.span()?;
    let tag = d.u8()?;
    let kind = match tag {
        0 => OwnedPatternKind::Wild,
        1 => OwnedPatternKind::Binding {
            by_ref: d.bool()?,
            name: d.str()?,
            sub: d.opt_pat()?,
        },
        2 => OwnedPatternKind::Const(OwnedExprId(d.u32()?)),
        3 => OwnedPatternKind::Comptime(OwnedExprId(d.u32()?)),
        4 => {
            let n = d.u32()? as usize;
            let mut ps = Vec::with_capacity(n);
            for _ in 0..n {
                ps.push(OwnedPatId(d.u32()?));
            }
            OwnedPatternKind::Tuple(ps)
        }
        5 => OwnedPatternKind::Struct {
            head: OwnedPatId(d.u32()?),
            fields: dec_field_pats(d)?,
            has_rest: d.bool()?,
        },
        6 => {
            let n = d.u32()? as usize;
            let mut elems = Vec::with_capacity(n);
            for _ in 0..n {
                elems.push(OwnedPatId(d.u32()?));
            }
            OwnedPatternKind::List {
                elems,
                rest: d.opt_pat()?,
            }
        }
        7 => {
            let h = OwnedPatId(d.u32()?);
            let n = d.u32()? as usize;
            let mut args = Vec::with_capacity(n);
            for _ in 0..n {
                args.push(OwnedPatId(d.u32()?));
            }
            OwnedPatternKind::AppTuple(h, args)
        }
        8 => OwnedPatternKind::AppStruct(OwnedPatId(d.u32()?), dec_field_pats(d)?),
        9 => OwnedPatternKind::Projection(OwnedPatId(d.u32()?), d.str()?),
        10 => OwnedPatternKind::OptionSome(OwnedPatId(d.u32()?)),
        11 => OwnedPatternKind::OptionNull,
        12 => OwnedPatternKind::ErrorOk(OwnedPatId(d.u32()?)),
        13 => OwnedPatternKind::ErrorErr(OwnedPatId(d.u32()?)),
        14 => {
            let n = d.u32()? as usize;
            let mut ps = Vec::with_capacity(n);
            for _ in 0..n {
                ps.push(OwnedPatId(d.u32()?));
            }
            OwnedPatternKind::Or(ps)
        }
        15 => OwnedPatternKind::Guard(OwnedPatId(d.u32()?), OwnedExprId(d.u32()?)),
        16 => OwnedPatternKind::Then(
            OwnedPatId(d.u32()?),
            OwnedExprId(d.u32()?),
            OwnedPatId(d.u32()?),
        ),
        17 => OwnedPatternKind::Typed(OwnedPatId(d.u32()?), OwnedExprId(d.u32()?)),
        18 => OwnedPatternKind::Range {
            start: d.opt_expr()?,
            end: d.opt_expr()?,
            inclusive: d.bool()?,
        },
        19 => {
            let radix = d.u32()?;
            let n = d.u32()? as usize;
            let mut segments = Vec::with_capacity(n);
            for _ in 0..n {
                let stag = d.u8()?;
                segments.push(match stag {
                    0 => OwnedBitSegment::Literal {
                        spelling: d.str()?,
                        span: d.span()?,
                    },
                    1 => OwnedBitSegment::Typed {
                        pat: OwnedPatId(d.u32()?),
                        ty: OwnedExprId(d.u32()?),
                    },
                    2 => OwnedBitSegment::Computed(OwnedExprId(d.u32()?)),
                    _ => return Err(format!("invalid bit segment tag {stag}")),
                });
            }
            OwnedPatternKind::BitVec { radix, segments }
        }
        20 => {
            let expr = OwnedExprId(d.u32()?);
            let n = d.u32()? as usize;
            let mut outputs = Vec::with_capacity(n);
            for _ in 0..n {
                outputs.push((d.str()?, d.str()?, d.u32()?));
            }
            OwnedPatternKind::CodeSplice { expr, outputs }
        }
        21 => {
            let head = OwnedExprId(d.u32()?);
            let n = d.u32()? as usize;
            let mut args = Vec::with_capacity(n);
            for _ in 0..n {
                args.push((d.opt_str()?, OwnedPatId(d.u32()?)));
            }
            OwnedPatternKind::NormalForm { head, args }
        }
        22 => OwnedPatternKind::Invalid,
        23 => OwnedPatternKind::Ref(OwnedPatId(d.u32()?)),
        24 => OwnedPatternKind::Async(OwnedPatId(d.u32()?)),
        25 => OwnedPatternKind::Not(OwnedPatId(d.u32()?)),
        26 => OwnedPatternKind::Concat(OwnedPatId(d.u32()?), OwnedPatId(d.u32()?)),
        27 => OwnedPatternKind::HandlerBind(OwnedPatId(d.u32()?), OwnedExprId(d.u32()?)),
        _ => return Err(format!("invalid pat tag {tag}")),
    };
    Ok(OwnedPattern {
        local_id,
        span,
        kind,
    })
}

/// Convert a `symbol::DefId` to its `(pkg, index)` tuple key.
#[inline]
pub const fn def_key(def: DefId) -> (u32, u32) {
    (def.pkg, def.index)
}
