//! Compact two-section binary codec for upstream [`Package`] prefixes
//! (`ArtifactKind::HirBase`, format `FLHB` v1).
//!
//! Layout (`FLHB` v1):
//! 1. Header: magic `b"FLHB"`, version `u32` (1), `source_end_pos: u32`
//! 2. Deduplicated tables:
//!    - `Symbol` string table (`u32` index -> `Symbol`, interned once per decode)
//!    - `Arc<TraitSourcePlan>` table (`u32` index -> shared `Arc`)
//!    - `Arc<[(DefId, DefId)]>` table (`u32` index -> shared `Arc`)
//!    - `Arc<[DefId]>` table (`u32` index -> shared `Arc`)
//! 3. Hot section: all `OwnerInfo` item headers (reconstructing `OwnerNodes`
//!    during decode), all package side maps, and all **eager** (transparent,
//!    comptime, quote, inline, spec, template, trait default, case, deriver)
//!    bodies.
//! 4. Cold section: indexed `(BodyId, offset, len)` table followed by raw
//!    encoded opaque ordinary runtime [`Body`] payloads. Decoded on demand by
//!    [`LazyHirBodies`] directly into [`HirArena`] if ever queried via
//!    [`Package::body`].

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use nir::codec::{CodecError, CodecResult, Decoder, Encoder};
use rustc_data_structures::fx::{FxHashMap, FxHashSet};
use rustc_span::{BytePos, DUMMY_SP, Span};
use symbol::{DefId, PathAnchor, Symbol};

use crate::arena::HirArena;
use crate::body::{Body, BodyId, BodyParam};
use crate::clause::{ClauseConstraint, ClauseConstraintKind, ClauseParam, ClauseParamKind};
use crate::common::{
    Arg, BinOp, BindingMode, FnParam, Ident, Lit, LitKind, Path, PathSegment, TyParam, TyParamKind,
    UnOp,
};
use crate::decl::LetDecl;
use crate::expr::{
    Block, ClosureEnvironmentBinding, ClosureParam, CodeContextBinding, CodeSubstitution,
    CondictionArm, Expr, ExprKind, FieldExpr, FnTypeModifiers, ObjectEntry,
};
use crate::hir_id::{HirId, ItemLocalId, LocalDefId, OwnerId};
use crate::idx::IndexVec;
use crate::item::{
    AssociatedDecl, Configuration, DeriveRequest, DeriverDef, EffectGroupDef, EffectModifiers,
    EnumDef, FieldDef, FnModifiers, FnSig, FunctionTemplateApplication, FunctionTemplateBody,
    FunctionTemplateClause, FunctionTemplateInput, FunctionTemplateInterface, ImplDef,
    ImplementationPhase, Item, ItemKind, ModDef, PatternFnArm, QuoteFnArm, StructDef,
    TestTemplateInterface, TestTemplatePort, TraitDef, UseKind, UsePath, Variant, VariantKind,
};
use crate::node::Node;
use crate::owner::{OwnerInfo, OwnerNode, OwnerNodes};
use crate::pattern::{
    BitSegment, BoundType, CodePatternOutput, FieldPat, Pattern, PatternArm, PatternKind,
    TypePatternArg,
};
use crate::trait_sources::{TraitSourceName, TraitSourcePlan};
use crate::{AttributeTarget, DeferredDefinitionAttribute, Package};

const MAGIC: [u8; 4] = *b"FLHB";
const VERSION: u32 = 1;
const MAX_COLLECTION_LEN: usize = 16 * 1024 * 1024;

/// On-demand decoder for cold opaque upstream HIR [`Body`] payloads.
///
/// Stores decoded pointers as `*const Body<'static>` inside `RefCell` so
/// `LazyHirBodies<'hir>` (and therefore [`Package<'hir>`]) stays covariant in
/// `'hir`; every allocated `Body` lives in `self.arena: &'hir HirArena`.
pub struct LazyHirBodies<'hir> {
    arena: &'hir HirArena,
    bytes: Arc<[u8]>,
    symbols: Arc<[Symbol]>,
    cold_base: usize,
    index: FxHashMap<BodyId, (u32, u32)>,
    decoded: RefCell<FxHashMap<BodyId, *const Body<'static>>>,
}

impl<'hir> LazyHirBodies<'hir> {
    /// Decode `body_id` on demand into `self.arena` and return a stable
    /// arena-backed reference.
    pub fn get(&self, body_id: BodyId) -> Option<&'hir Body<'hir>> {
        if let Some(&ptr) = self.decoded.borrow().get(&body_id) {
            // SAFETY: `ptr` was allocated in `self.arena` with lifetime `'hir`.
            return Some(unsafe { &*(ptr as *const Body<'hir>) });
        }
        let &(rel_off, len) = self.index.get(&body_id)?;
        let start = self.cold_base.checked_add(rel_off as usize)?;
        let end = start.checked_add(len as usize)?;
        let slice = self.bytes.get(start..end)?;
        let mut r = HirReader {
            dec: Decoder::new(slice),
            arena: self.arena,
            symbols: &self.symbols,
            trait_plans: &[],
            def_pair_lists: &[],
            def_lists: &[],
        };
        let body = r.read_body().ok()?;
        let allocated: &'hir Body<'hir> = self.arena.alloc_body(body);
        let erased = allocated as *const Body<'hir> as *const Body<'static>;
        self.decoded.borrow_mut().insert(body_id, erased);
        Some(allocated)
    }

    /// Number of cold bodies indexed by this loader.
    pub fn len(&self) -> usize {
        self.index.len()
    }

    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    pub fn contains(&self, body_id: BodyId) -> bool {
        self.index.contains_key(&body_id)
    }

    /// Decode all remaining cold bodies into `target`.
    pub fn materialize_into(&self, target: &mut FxHashMap<BodyId, Body<'hir>>) {
        for &body_id in self.index.keys() {
            if !target.contains_key(&body_id)
                && let Some(body) = self.get(body_id)
            {
                target.insert(body_id, body.clone());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Classification of eager vs cold (opaque runtime) bodies
// ---------------------------------------------------------------------------

fn collect_nested_body_ids(expr: &Expr<'_>, out: &mut Vec<BodyId>) {
    match &expr.kind {
        ExprKind::PostLambdaBody(id) | ExprKind::Closure(_, _, id) => {
            out.push(*id);
        }
        ExprKind::ConstantObjectEntry(e, _)
        | ExprKind::TacticArgument(e)
        | ExprKind::Unary(_, e)
        | ExprKind::EffectRequest(e)
        | ExprKind::Assumes(e)
        | ExprKind::Asserts(e)
        | ExprKind::Invariant(e)
        | ExprKind::Decreases(e)
        | ExprKind::Defer(e)
        | ExprKind::InlineControl(e)
        | ExprKind::OptionPropagate(e)
        | ExprKind::Projection(e, _)
        | ExprKind::Ref(e)
        | ExprKind::Deref(e)
        | ExprKind::ErrorNew(e)
        | ExprKind::ErrorPropagate(e)
        | ExprKind::Semi(e)
        | ExprKind::TyPtr(e)
        | ExprKind::TyOptional(e)
        | ExprKind::TyTraitObject(e)
        | ExprKind::LiftType(e)
        | ExprKind::TakeOld(e)
        | ExprKind::TakeBitVec(e)
        | ExprKind::TakeTagName(e)
        | ExprKind::TakeAttribute(e)
        | ExprKind::TakeIntrinsic(e)
        | ExprKind::TakeTupleEnumerate(e)
        | ExprKind::TakeTupleIndexed(e)
        | ExprKind::TypeOf(e)
        | ExprKind::MultiDeref(e) => collect_nested_body_ids(e, out),
        ExprKind::LiteralConversion { literal, .. } => collect_nested_body_ids(literal, out),
        ExprKind::CodeQuote(e, subs) | ExprKind::CodeSplice(e, subs) => {
            collect_nested_body_ids(e, out);
            for s in subs {
                collect_nested_body_ids(s.binding, out);
            }
        }
        ExprKind::CodePatternQuote(pat, subs) => {
            collect_pattern_body_ids(pat, out);
            for s in subs {
                collect_nested_body_ids(s.binding, out);
            }
        }
        ExprKind::ContextualExprType(bindings, e)
        | ExprKind::ContextualPatternType(e, bindings) => {
            for b in bindings {
                collect_nested_body_ids(b.ty, out);
                if let Some(d) = b.default {
                    collect_nested_body_ids(d, out);
                }
            }
            collect_nested_body_ids(e, out);
        }
        ExprKind::Path(path) => {
            for seg in path.segments {
                for arg in seg.args {
                    collect_arg_body_ids(arg, out);
                }
            }
        }
        ExprKind::Index(e, args)
        | ExprKind::Application(e, args)
        | ExprKind::ExtendedApplication(e, args)
        | ExprKind::NFApplication(e, args) => {
            collect_nested_body_ids(e, out);
            for arg in *args {
                collect_arg_body_ids(arg, out);
            }
        }
        ExprKind::CollectedProperties(fields) => {
            for f in *fields {
                collect_nested_body_ids(f.expr, out);
            }
        }
        ExprKind::Range { start, end, .. } => {
            if let Some(s) = start {
                collect_nested_body_ids(s, out);
            }
            if let Some(e) = end {
                collect_nested_body_ids(e, out);
            }
        }
        ExprKind::Binary(_, l, r)
        | ExprKind::HandlerApplication(l, r)
        | ExprKind::Assign(l, r)
        | ExprKind::AssignOp(_, l, r)
        | ExprKind::Cast(l, r)
        | ExprKind::DynCast(l, r)
        | ExprKind::TyClosure(l, r)
        | ExprKind::TyFnArrow(l, r)
        | ExprKind::ErrorQualifiedType(l, r)
        | ExprKind::EffectQualifiedType(l, r)
        | ExprKind::TraitBound(l, r) => {
            collect_nested_body_ids(l, out);
            collect_nested_body_ids(r, out);
        }
        ExprKind::RefinedType { requirement, base } => {
            collect_nested_body_ids(requirement, out);
            collect_nested_body_ids(base, out);
        }
        ExprKind::If(c, then_b, else_e) => {
            collect_nested_body_ids(c, out);
            collect_block_body_ids(then_b, out);
            if let Some(e) = else_e {
                collect_nested_body_ids(e, out);
            }
        }
        ExprKind::When(arms) => {
            for arm in *arms {
                if let Some(c) = arm.cond {
                    collect_nested_body_ids(c, out);
                }
                collect_nested_body_ids(arm.body, out);
            }
        }
        ExprKind::Block(b) | ExprKind::UnsafeBlock(b) | ExprKind::Loop(b) => {
            collect_block_body_ids(b, out);
        }
        ExprKind::Match(scrut, arms) | ExprKind::EffectHandle(scrut, arms) => {
            collect_nested_body_ids(scrut, out);
            for arm in *arms {
                collect_arm_body_ids(arm, out);
            }
        }
        ExprKind::ErrorHandle {
            value,
            before,
            arms,
            after,
        } => {
            collect_nested_body_ids(value, out);
            if let Some(a) = before {
                collect_arm_body_ids(a, out);
            }
            for a in *arms {
                collect_arm_body_ids(a, out);
            }
            if let Some(a) = after {
                collect_arm_body_ids(a, out);
            }
        }
        ExprKind::Return(e) | ExprKind::Resume(e) => {
            if let Some(e) = e {
                collect_nested_body_ids(e, out);
            }
        }
        ExprKind::Tuple(es) | ExprKind::List(es) => {
            for e in *es {
                collect_nested_body_ids(e, out);
            }
        }
        ExprKind::Object(entries) => {
            for entry in entries {
                match entry {
                    ObjectEntry::Value(e) => collect_nested_body_ids(e, out),
                    ObjectEntry::Property(f) => collect_nested_body_ids(f.expr, out),
                }
            }
        }
        ExprKind::Let(decl) => {
            collect_pattern_body_ids(&decl.pattern, out);
            if let Some(g) = decl.guard {
                collect_nested_body_ids(g, out);
            }
            if let Some(o) = decl.otherwise {
                collect_nested_body_ids(o, out);
            }
            if let Some(t) = decl.ty {
                collect_nested_body_ids(t, out);
            }
            if let Some(i) = decl.init {
                collect_nested_body_ids(i, out);
            }
        }
        ExprKind::For {
            pat,
            guard,
            iter,
            body,
            ..
        } => {
            collect_pattern_body_ids(pat, out);
            if let Some(g) = guard {
                collect_nested_body_ids(g, out);
            }
            collect_nested_body_ids(iter, out);
            collect_block_body_ids(body, out);
        }
        ExprKind::InlineIf {
            cond,
            then_expr,
            else_expr,
        } => {
            collect_nested_body_ids(cond, out);
            collect_nested_body_ids(then_expr, out);
            if let Some(e) = else_expr {
                collect_nested_body_ids(e, out);
            }
        }
        ExprKind::InlineMatch(arms) => {
            for arm in *arms {
                collect_arm_body_ids(arm, out);
            }
        }
        ExprKind::InlineFor {
            pat, iter, body, ..
        } => {
            collect_pattern_body_ids(pat, out);
            collect_nested_body_ids(iter, out);
            collect_nested_body_ids(body, out);
        }
        ExprKind::TyClosureEnvironment(bindings) => {
            for b in *bindings {
                collect_nested_body_ids(b.ty, out);
                if let Some(v) = b.value {
                    collect_nested_body_ids(v, out);
                }
            }
        }
        ExprKind::TyFn(params)
        | ExprKind::TyComptimeFn(params)
        | ExprKind::TyModifiedFn(_, params)
        | ExprKind::TyNFFn(params) => {
            for p in *params {
                collect_ty_param_body_ids(p, out);
            }
        }
        _ => {}
    }
}

fn collect_arg_body_ids(arg: &Arg<'_>, out: &mut Vec<BodyId>) {
    match arg {
        Arg::Positional(e)
        | Arg::Named(_, e)
        | Arg::Expand(e)
        | Arg::Implicit(e)
        | Arg::PostLambda(e) => collect_nested_body_ids(e, out),
    }
}

fn collect_block_body_ids(block: &Block<'_>, out: &mut Vec<BodyId>) {
    for stmt in block.stmts {
        collect_nested_body_ids(stmt, out);
    }
    if let Some(e) = block.expr {
        collect_nested_body_ids(e, out);
    }
}

fn collect_arm_body_ids(arm: &PatternArm<'_>, out: &mut Vec<BodyId>) {
    collect_pattern_body_ids(&arm.pat, out);
    if let Some(g) = arm.guard {
        collect_nested_body_ids(g, out);
    }
    collect_nested_body_ids(arm.body, out);
}

fn collect_ty_param_body_ids(tp: &TyParam<'_>, out: &mut Vec<BodyId>) {
    match &tp.kind {
        TyParamKind::PositionalDependencyCatched(_, e)
        | TyParamKind::Positional(e)
        | TyParamKind::Varadic(_, e) => collect_nested_body_ids(e, out),
        TyParamKind::Optional(_, t, d) => {
            collect_nested_body_ids(t, out);
            collect_nested_body_ids(d, out);
        }
        TyParamKind::Case(pat) => collect_pattern_body_ids(pat, out),
        TyParamKind::Itself { .. } => {}
    }
}

fn collect_pattern_body_ids(pat: &Pattern<'_>, out: &mut Vec<BodyId>) {
    match &pat.kind {
        PatternKind::CodeSplice(e, _) | PatternKind::Const(e) | PatternKind::Comptime(e) => {
            collect_nested_body_ids(e, out);
        }
        PatternKind::Then(a, e, b) => {
            collect_pattern_body_ids(a, out);
            collect_nested_body_ids(e, out);
            collect_pattern_body_ids(b, out);
        }
        PatternKind::Guard(p, e) | PatternKind::Typed(p, e) => {
            collect_pattern_body_ids(p, out);
            collect_nested_body_ids(e, out);
        }
        PatternKind::Projection(p, _)
        | PatternKind::OptionSome(p)
        | PatternKind::ErrorOk(p)
        | PatternKind::ErrorErr(p)
        | PatternKind::Not(p)
        | PatternKind::Ref(p) => collect_pattern_body_ids(p, out),
        PatternKind::Binding(_, _, Some(p)) => collect_pattern_body_ids(p, out),
        PatternKind::Tuple(ps) | PatternKind::Or(ps) => {
            for p in *ps {
                collect_pattern_body_ids(p, out);
            }
        }
        PatternKind::NormalForm(e, args) => {
            collect_nested_body_ids(e, out);
            for a in *args {
                collect_pattern_body_ids(&a.pattern, out);
            }
        }
        PatternKind::Struct(p, fields, _) | PatternKind::AppStruct(p, fields) => {
            collect_pattern_body_ids(p, out);
            for f in *fields {
                collect_pattern_body_ids(&f.pat, out);
            }
        }
        PatternKind::List(ps, rest) => {
            for p in *ps {
                collect_pattern_body_ids(p, out);
            }
            if let Some(r) = rest {
                collect_pattern_body_ids(r, out);
            }
        }
        PatternKind::AppTuple(p, ps) => {
            collect_pattern_body_ids(p, out);
            for sub in *ps {
                collect_pattern_body_ids(sub, out);
            }
        }
        PatternKind::Concat(a, b) => {
            collect_pattern_body_ids(a, out);
            collect_pattern_body_ids(b, out);
        }
        PatternKind::Range(a, b, _) => {
            if let Some(e) = a {
                collect_nested_body_ids(e, out);
            }
            if let Some(e) = b {
                collect_nested_body_ids(e, out);
            }
        }
        PatternKind::BitVec { segments, .. } => {
            for seg in segments {
                match seg {
                    BitSegment::Literal { .. } => {}
                    BitSegment::Typed { pattern, ty } => {
                        collect_pattern_body_ids(pattern, out);
                        collect_nested_body_ids(ty, out);
                    }
                    BitSegment::Computed(e) => collect_nested_body_ids(e, out),
                }
            }
        }
        _ => {}
    }
}

fn classify_cold_bodies(package: &Package<'_>) -> FxHashSet<BodyId> {
    // Collect trait member owners so trait default method bodies always stay eager.
    let mut trait_members: FxHashSet<OwnerId> = FxHashSet::default();
    for (_, info) in package.owners() {
        if let ItemKind::Trait(def) = &info.node.expect_item().kind {
            trait_members.extend(def.items.iter().copied());
        }
    }

    let mut cold_candidates: FxHashSet<BodyId> = FxHashSet::default();
    let mut eager_roots: Vec<BodyId> = Vec::new();

    for (owner, info) in package.owners() {
        let item = info.node.expect_item();
        match &item.kind {
            ItemKind::Fn(sig, body_id) => {
                let is_contextual_return = sig.return_ty.is_some_and(|ty| {
                    matches!(
                        ty.kind,
                        ExprKind::ContextualExprType(..) | ExprKind::ContextualPatternType(..)
                    )
                });
                let is_opaque_runtime = !sig.modifiers.is_comptime
                    && !sig.modifiers.is_quote
                    && !sig.modifiers.is_inline
                    && !sig.modifiers.is_spec
                    && !sig.modifiers.is_function_template
                    && !sig.modifiers.is_test_template
                    && !sig.modifiers.is_normal_form_head
                    && !is_contextual_return
                    && !trait_members.contains(&owner)
                    && !package.is_pattern_fn_arm(owner)
                    && !package.quote_fn_arms.contains_key(&owner)
                    && !package.function_template_bodies.contains_key(&owner)
                    && !package.function_template_applications.contains_key(&owner)
                    && !package.lexical_parents.contains_key(&owner);
                if is_opaque_runtime {
                    cold_candidates.insert(*body_id);
                } else {
                    eager_roots.push(*body_id);
                }
            }
            ItemKind::Case(_, body_id)
            | ItemKind::FunctionTemplateInstance { body: body_id, .. }
            | ItemKind::TestTemplateInstance { body: body_id, .. } => {
                eager_roots.push(*body_id);
            }
            ItemKind::Deriver(def) => {
                eager_roots.push(def.body);
            }
            _ => {}
        }
    }
    for arm in package.quote_fn_arms.values() {
        eager_roots.push(arm.body);
    }
    for ftb in package.function_template_bodies.values() {
        if let Some(id) = ftb.supplied {
            eager_roots.push(id);
        }
    }

    // Any body transitively nested inside an opaque cold body (e.g. closures)
    // is also cold, unless reachable from an eager root.
    let mut eager_set: FxHashSet<BodyId> = FxHashSet::default();
    let mut work = eager_roots;
    while let Some(id) = work.pop() {
        if !eager_set.insert(id) {
            continue;
        }
        if let Some(body) = package.body(id) {
            for p in body.params {
                collect_ty_param_body_ids(&p.ty, &mut work);
            }
            collect_nested_body_ids(body.value, &mut work);
        }
    }

    let mut cold_set: FxHashSet<BodyId> = FxHashSet::default();
    let mut cold_work: Vec<BodyId> = cold_candidates.into_iter().collect();
    while let Some(id) = cold_work.pop() {
        if eager_set.contains(&id) || !cold_set.insert(id) {
            continue;
        }
        if let Some(body) = package.body(id) {
            for p in body.params {
                collect_ty_param_body_ids(&p.ty, &mut cold_work);
            }
            collect_nested_body_ids(body.value, &mut cold_work);
        }
    }
    cold_set
}

// ---------------------------------------------------------------------------
// Writer
// ---------------------------------------------------------------------------

struct HirWriter {
    enc: Encoder,
    sym_map: FxHashMap<Symbol, u32>,
    sym_list: Vec<Symbol>,
    trait_plan_ptr: FxHashMap<usize, u32>,
    trait_plan_list: Vec<Arc<TraitSourcePlan>>,
    def_pair_ptr: FxHashMap<usize, u32>,
    def_pair_list: Vec<Arc<[(DefId, DefId)]>>,
    def_list_ptr: FxHashMap<usize, u32>,
    def_list_list: Vec<Arc<[DefId]>>,
}

impl HirWriter {
    fn new() -> Self {
        Self {
            enc: Encoder::with_capacity(256 * 1024),
            sym_map: FxHashMap::default(),
            sym_list: Vec::with_capacity(4096),
            trait_plan_ptr: FxHashMap::default(),
            trait_plan_list: Vec::with_capacity(256),
            def_pair_ptr: FxHashMap::default(),
            def_pair_list: Vec::with_capacity(512),
            def_list_ptr: FxHashMap::default(),
            def_list_list: Vec::with_capacity(64),
        }
    }

    #[inline]
    fn intern_sym(&mut self, sym: Symbol) -> u32 {
        if let Some(&idx) = self.sym_map.get(&sym) {
            idx
        } else {
            let idx = self.sym_list.len() as u32;
            self.sym_list.push(sym);
            self.sym_map.insert(sym, idx);
            idx
        }
    }

    #[inline]
    fn write_sym(&mut self, sym: Symbol) {
        let idx = self.intern_sym(sym);
        self.enc.write_var_u32(idx);
    }

    #[inline]
    fn intern_trait_plan(&mut self, plan: &Arc<TraitSourcePlan>) -> u32 {
        let ptr = Arc::as_ptr(plan) as usize;
        if let Some(&idx) = self.trait_plan_ptr.get(&ptr) {
            idx
        } else {
            let idx = self.trait_plan_list.len() as u32;
            self.trait_plan_list.push(Arc::clone(plan));
            self.trait_plan_ptr.insert(ptr, idx);
            idx
        }
    }

    #[inline]
    fn intern_def_pairs(&mut self, pairs: &Arc<[(DefId, DefId)]>) -> u32 {
        let ptr = Arc::as_ptr(pairs) as *const () as usize;
        if let Some(&idx) = self.def_pair_ptr.get(&ptr) {
            idx
        } else {
            let idx = self.def_pair_list.len() as u32;
            self.def_pair_list.push(Arc::clone(pairs));
            self.def_pair_ptr.insert(ptr, idx);
            idx
        }
    }

    #[inline]
    fn intern_def_list(&mut self, defs: &Arc<[DefId]>) -> u32 {
        let ptr = Arc::as_ptr(defs) as *const () as usize;
        if let Some(&idx) = self.def_list_ptr.get(&ptr) {
            idx
        } else {
            let idx = self.def_list_list.len() as u32;
            self.def_list_list.push(Arc::clone(defs));
            self.def_list_ptr.insert(ptr, idx);
            idx
        }
    }

    #[inline]
    fn write_span(&mut self, span: Span) {
        if span == DUMMY_SP {
            self.enc.write_bool(true);
        } else {
            self.enc.write_bool(false);
            self.enc.write_u32(span.lo().0);
            self.enc.write_u32(span.hi().0);
        }
    }

    #[inline]
    fn write_ident(&mut self, ident: Ident) {
        self.write_sym(ident.name);
        self.write_span(ident.span);
    }

    #[inline]
    fn write_opt_ident(&mut self, ident: Option<Ident>) {
        match ident {
            Some(id) => {
                self.enc.write_bool(true);
                self.write_ident(id);
            }
            None => self.enc.write_bool(false),
        }
    }

    #[inline]
    fn write_owner_id(&mut self, id: OwnerId) {
        self.enc.write_var_u32(id.def_id.raw());
    }

    #[inline]
    fn write_hir_id(&mut self, id: HirId) {
        self.enc.write_var_u32(id.owner.def_id.raw());
        self.enc.write_var_u32(id.local_id.raw());
    }

    #[inline]
    fn write_body_id(&mut self, id: BodyId) {
        self.write_hir_id(id.hir_id);
    }

    #[inline]
    fn write_def_id(&mut self, id: DefId) {
        self.enc.write_var_u32(id.pkg);
        self.enc.write_var_u32(id.index);
    }

    #[inline]
    fn write_opt_def_id(&mut self, id: Option<DefId>) {
        match id {
            Some(d) => {
                self.enc.write_bool(true);
                self.write_def_id(d);
            }
            None => self.enc.write_bool(false),
        }
    }

    fn write_path(&mut self, path: &Path<'_>) -> CodecResult {
        match path.anchor {
            PathAnchor::Local => self.enc.write_u8(0),
            PathAnchor::Super(n) => {
                self.enc.write_u8(1);
                self.enc.write_var_u32(n);
            }
            PathAnchor::Package => self.enc.write_u8(2),
        }
        self.enc.write_var_u32(path.segments.len() as u32);
        for seg in path.segments {
            self.write_ident(seg.ident);
            self.write_args(seg.args)?;
        }
        self.write_span(path.span);
        self.write_opt_def_id(path.res);
        Ok(())
    }

    fn write_args(&mut self, args: &[Arg<'_>]) -> CodecResult {
        self.enc.write_var_u32(args.len() as u32);
        for arg in args {
            match arg {
                Arg::Positional(e) => {
                    self.enc.write_u8(0);
                    self.write_expr(e)?;
                }
                Arg::Named(id, e) => {
                    self.enc.write_u8(1);
                    self.write_ident(*id);
                    self.write_expr(e)?;
                }
                Arg::Expand(e) => {
                    self.enc.write_u8(2);
                    self.write_expr(e)?;
                }
                Arg::Implicit(e) => {
                    self.enc.write_u8(3);
                    self.write_expr(e)?;
                }
                Arg::PostLambda(e) => {
                    self.enc.write_u8(4);
                    self.write_expr(e)?;
                }
            }
        }
        Ok(())
    }

    fn write_lit(&mut self, lit: &Lit) {
        match &lit.kind {
            LitKind::Integer(s) => {
                self.enc.write_u8(0);
                self.enc.write_str(s);
            }
            LitKind::Float(s) => {
                self.enc.write_u8(1);
                self.enc.write_str(s);
            }
            LitKind::String(s) => {
                self.enc.write_u8(2);
                self.enc.write_str(s);
            }
            LitKind::Bool(b) => {
                self.enc.write_u8(3);
                self.enc.write_bool(*b);
            }
            LitKind::Char(c) => {
                self.enc.write_u8(4);
                self.enc.write_char(*c);
            }
            LitKind::Symbol(sym) => {
                self.enc.write_u8(5);
                self.write_sym(*sym);
            }
        }
        self.write_span(lit.span);
    }

    fn write_bin_op(&mut self, op: BinOp) {
        let tag = match op {
            BinOp::Concat => 0,
            BinOp::Add => 1,
            BinOp::Sub => 2,
            BinOp::Mul => 3,
            BinOp::Div => 4,
            BinOp::Rem => 5,
            BinOp::Eq => 6,
            BinOp::Ne => 7,
            BinOp::Lt => 8,
            BinOp::Gt => 9,
            BinOp::Le => 10,
            BinOp::Ge => 11,
            BinOp::And => 12,
            BinOp::Or => 13,
            BinOp::Implies => 14,
        };
        self.enc.write_u8(tag);
    }

    fn write_un_op(&mut self, op: UnOp) {
        self.enc.write_u8(match op {
            UnOp::Neg => 0,
            UnOp::Not => 1,
        });
    }

    fn write_ty_param(&mut self, tp: &TyParam<'_>) -> CodecResult {
        self.write_hir_id(tp.hir_id);
        match &tp.kind {
            TyParamKind::PositionalDependencyCatched(id, e) => {
                self.enc.write_u8(0);
                self.write_ident(*id);
                self.write_expr(e)?;
            }
            TyParamKind::Positional(e) => {
                self.enc.write_u8(1);
                self.write_expr(e)?;
            }
            TyParamKind::Optional(id, t, d) => {
                self.enc.write_u8(2);
                self.write_ident(*id);
                self.write_expr(t)?;
                self.write_expr(d)?;
            }
            TyParamKind::Varadic(id, e) => {
                self.enc.write_u8(3);
                self.write_ident(*id);
                self.write_expr(e)?;
            }
            TyParamKind::Itself { is_ref } => {
                self.enc.write_u8(4);
                self.enc.write_bool(*is_ref);
            }
            TyParamKind::Case(pat) => {
                self.enc.write_u8(5);
                self.write_pattern(pat)?;
            }
        }
        self.enc.write_var_u32(tp.flags);
        self.write_span(tp.span);
        Ok(())
    }

    fn write_fn_param(&mut self, p: &FnParam<'_>) -> CodecResult {
        self.write_opt_expr(p.template_annotation)?;
        self.write_hir_id(p.hir_id);
        self.write_ident(p.name);
        self.enc.write_var_u32(p.index);
        self.write_ty_param(&p.ty)?;
        self.write_span(p.span);
        Ok(())
    }

    fn write_clause_param_kind(&mut self, kind: &ClauseParamKind<'_>) -> CodecResult {
        match kind {
            ClauseParamKind::Type(id) => {
                self.enc.write_u8(0);
                self.write_ident(*id);
            }
            ClauseParamKind::Positional(id, e) => {
                self.enc.write_u8(1);
                self.write_ident(*id);
                self.write_expr(e)?;
            }
            ClauseParamKind::Optional(id, t, d) => {
                self.enc.write_u8(2);
                self.write_ident(*id);
                self.write_expr(t)?;
                self.write_expr(d)?;
            }
            ClauseParamKind::Varadic(id, e) => {
                self.enc.write_u8(3);
                self.write_ident(*id);
                self.write_expr(e)?;
            }
            ClauseParamKind::TraitBound(id, e) => {
                self.enc.write_u8(4);
                self.write_ident(*id);
                self.write_expr(e)?;
            }
            ClauseParamKind::Quote(inner) => {
                self.enc.write_u8(5);
                self.write_clause_param_kind(inner)?;
            }
        }
        Ok(())
    }

    fn write_clause_params(&mut self, params: &[ClauseParam<'_>]) -> CodecResult {
        self.enc.write_var_u32(params.len() as u32);
        for p in params {
            self.write_hir_id(p.hir_id);
            self.write_opt_def_id(p.definition);
            self.write_ident(p.name);
            self.write_clause_param_kind(&p.kind)?;
            self.write_span(p.span);
        }
        Ok(())
    }

    fn write_clause_constraints(&mut self, constraints: &[ClauseConstraint<'_>]) -> CodecResult {
        self.enc.write_var_u32(constraints.len() as u32);
        for c in constraints {
            self.write_opt_ident(c.label);
            self.write_hir_id(c.hir_id);
            match &c.kind {
                ClauseConstraintKind::Requires(e) => {
                    self.enc.write_u8(0);
                    self.write_expr(e)?;
                }
                ClauseConstraintKind::Ensures(e) => {
                    self.enc.write_u8(1);
                    self.write_expr(e)?;
                }
                ClauseConstraintKind::Decreases(e) => {
                    self.enc.write_u8(2);
                    self.write_expr(e)?;
                }
                ClauseConstraintKind::Outcome => self.enc.write_u8(3),
            }
            self.write_span(c.span);
        }
        Ok(())
    }

    fn write_opt_expr(&mut self, expr: Option<&Expr<'_>>) -> CodecResult {
        match expr {
            Some(e) => {
                self.enc.write_bool(true);
                self.write_expr(e)?;
            }
            None => self.enc.write_bool(false),
        }
        Ok(())
    }

    fn write_block(&mut self, block: &Block<'_>) -> CodecResult {
        self.write_hir_id(block.hir_id);
        self.enc.write_var_u32(block.stmts.len() as u32);
        for stmt in block.stmts {
            self.write_expr(stmt)?;
        }
        self.write_opt_expr(block.expr)?;
        self.write_span(block.span);
        Ok(())
    }

    fn write_pattern_arm(&mut self, arm: &PatternArm<'_>) -> CodecResult {
        self.write_hir_id(arm.hir_id);
        self.write_pattern(&arm.pat)?;
        self.write_opt_expr(arm.guard)?;
        self.write_expr(arm.body)?;
        self.write_span(arm.span);
        Ok(())
    }

    fn write_field_pat(&mut self, fp: &FieldPat<'_>) -> CodecResult {
        self.write_ident(fp.ident);
        self.write_pattern(&fp.pat)?;
        self.write_span(fp.span);
        Ok(())
    }

    fn write_pattern(&mut self, pat: &Pattern<'_>) -> CodecResult {
        self.write_hir_id(pat.hir_id);
        self.write_span(pat.span);
        match &pat.kind {
            PatternKind::CodeSplice(e, outputs) => {
                self.enc.write_u8(0);
                self.write_expr(e)?;
                self.enc.write_var_u32(outputs.len() as u32);
                for o in outputs {
                    self.write_ident(o.port);
                    self.write_ident(o.name);
                    self.write_hir_id(o.hir_id);
                }
            }
            PatternKind::Then(a, e, b) => {
                self.enc.write_u8(1);
                self.write_pattern(a)?;
                self.write_expr(e)?;
                self.write_pattern(b)?;
            }
            PatternKind::Guard(p, e) => {
                self.enc.write_u8(2);
                self.write_pattern(p)?;
                self.write_expr(e)?;
            }
            PatternKind::Wild => self.enc.write_u8(3),
            PatternKind::Projection(p, id) => {
                self.enc.write_u8(4);
                self.write_pattern(p)?;
                self.write_ident(*id);
            }
            PatternKind::Binding(mode, id, sub) => {
                self.enc.write_u8(5);
                self.enc.write_u8(match mode {
                    BindingMode::ByValue => 0,
                    BindingMode::ByRef => 1,
                });
                self.write_ident(*id);
                match sub {
                    Some(p) => {
                        self.enc.write_bool(true);
                        self.write_pattern(p)?;
                    }
                    None => self.enc.write_bool(false),
                }
            }
            PatternKind::Const(e) => {
                self.enc.write_u8(6);
                self.write_expr(e)?;
            }
            PatternKind::Comptime(e) => {
                self.enc.write_u8(7);
                self.write_expr(e)?;
            }
            PatternKind::Tuple(ps) => {
                self.enc.write_u8(8);
                self.enc.write_var_u32(ps.len() as u32);
                for p in *ps {
                    self.write_pattern(p)?;
                }
            }
            PatternKind::NormalForm(e, args) => {
                self.enc.write_u8(9);
                self.write_expr(e)?;
                self.enc.write_var_u32(args.len() as u32);
                for a in *args {
                    self.write_opt_ident(a.name);
                    self.write_pattern(&a.pattern)?;
                }
            }
            PatternKind::Struct(p, fields, rest) => {
                self.enc.write_u8(10);
                self.write_pattern(p)?;
                self.enc.write_var_u32(fields.len() as u32);
                for f in *fields {
                    self.write_field_pat(f)?;
                }
                self.enc.write_bool(*rest);
            }
            PatternKind::List(ps, rest) => {
                self.enc.write_u8(11);
                self.enc.write_var_u32(ps.len() as u32);
                for p in *ps {
                    self.write_pattern(p)?;
                }
                match rest {
                    Some(r) => {
                        self.enc.write_bool(true);
                        self.write_pattern(r)?;
                    }
                    None => self.enc.write_bool(false),
                }
            }
            PatternKind::AppTuple(p, ps) => {
                self.enc.write_u8(12);
                self.write_pattern(p)?;
                self.enc.write_var_u32(ps.len() as u32);
                for sub in *ps {
                    self.write_pattern(sub)?;
                }
            }
            PatternKind::AppStruct(p, fields) => {
                self.enc.write_u8(13);
                self.write_pattern(p)?;
                self.enc.write_var_u32(fields.len() as u32);
                for f in *fields {
                    self.write_field_pat(f)?;
                }
            }
            PatternKind::OptionSome(p) => {
                self.enc.write_u8(14);
                self.write_pattern(p)?;
            }
            PatternKind::OptionNull => self.enc.write_u8(15),
            PatternKind::ErrorOk(p) => {
                self.enc.write_u8(16);
                self.write_pattern(p)?;
            }
            PatternKind::ErrorErr(p) => {
                self.enc.write_u8(17);
                self.write_pattern(p)?;
            }
            PatternKind::Or(ps) => {
                self.enc.write_u8(18);
                self.enc.write_var_u32(ps.len() as u32);
                for p in *ps {
                    self.write_pattern(p)?;
                }
            }
            PatternKind::Concat(a, b) => {
                self.enc.write_u8(19);
                self.write_pattern(a)?;
                self.write_pattern(b)?;
            }
            PatternKind::Typed(p, e) => {
                self.enc.write_u8(20);
                self.write_pattern(p)?;
                self.write_expr(e)?;
            }
            PatternKind::Not(p) => {
                self.enc.write_u8(21);
                self.write_pattern(p)?;
            }
            PatternKind::Ref(p) => {
                self.enc.write_u8(22);
                self.write_pattern(p)?;
            }
            PatternKind::Range(a, b, bt) => {
                self.enc.write_u8(23);
                self.write_opt_expr(*a)?;
                self.write_opt_expr(*b)?;
                self.enc.write_u8(match bt {
                    BoundType::Inclusive => 0,
                    BoundType::Exclusive => 1,
                });
            }
            PatternKind::Async => self.enc.write_u8(24),
            PatternKind::BitVec { radix, segments } => {
                self.enc.write_u8(25);
                self.enc.write_var_u32(*radix);
                self.enc.write_var_u32(segments.len() as u32);
                for seg in segments {
                    match seg {
                        BitSegment::Literal { spelling, span } => {
                            self.enc.write_u8(0);
                            self.enc.write_str(spelling);
                            self.write_span(*span);
                        }
                        BitSegment::Typed { pattern, ty } => {
                            self.enc.write_u8(1);
                            self.write_pattern(pattern)?;
                            self.write_expr(ty)?;
                        }
                        BitSegment::Computed(e) => {
                            self.enc.write_u8(2);
                            self.write_expr(e)?;
                        }
                    }
                }
            }
            PatternKind::Invalid => self.enc.write_u8(26),
        }
        Ok(())
    }

    fn write_code_subs(&mut self, subs: &[CodeSubstitution<'_>]) -> CodecResult {
        self.enc.write_var_u32(subs.len() as u32);
        for s in subs {
            self.write_ident(s.port);
            self.write_expr(s.binding)?;
        }
        Ok(())
    }

    fn write_code_ctx_bindings(&mut self, bindings: &[CodeContextBinding<'_>]) -> CodecResult {
        self.enc.write_var_u32(bindings.len() as u32);
        for b in bindings {
            self.write_hir_id(b.hir_id);
            self.write_ident(b.name);
            self.write_expr(b.ty)?;
            self.write_opt_expr(b.default)?;
        }
        Ok(())
    }

    fn write_expr(&mut self, expr: &Expr<'_>) -> CodecResult {
        self.write_hir_id(expr.hir_id);
        self.write_span(expr.span);
        match &expr.kind {
            ExprKind::DeliveredType(term) => {
                self.enc.write_u8(0);
                self.enc.write_term(term)?;
            }
            ExprKind::ConstantObjectEntry(e, idx) => {
                self.enc.write_u8(1);
                self.write_expr(e)?;
                self.enc.write_var_u32(*idx as u32);
            }
            ExprKind::Lit(lit) => {
                self.enc.write_u8(2);
                self.write_lit(lit);
            }
            ExprKind::CodeQuote(e, subs) => {
                self.enc.write_u8(3);
                self.write_expr(e)?;
                self.write_code_subs(subs)?;
            }
            ExprKind::CodePatternQuote(pat, subs) => {
                self.enc.write_u8(4);
                self.write_pattern(pat)?;
                self.write_code_subs(subs)?;
            }
            ExprKind::CodeSplice(e, subs) => {
                self.enc.write_u8(5);
                self.write_expr(e)?;
                self.write_code_subs(subs)?;
            }
            ExprKind::ContextualExprType(bindings, e) => {
                self.enc.write_u8(6);
                self.write_code_ctx_bindings(bindings)?;
                self.write_expr(e)?;
            }
            ExprKind::ContextualPatternType(e, bindings) => {
                self.enc.write_u8(7);
                self.write_expr(e)?;
                self.write_code_ctx_bindings(bindings)?;
            }
            ExprKind::LiteralConversion { literal, suffix } => {
                self.enc.write_u8(8);
                self.write_expr(literal)?;
                self.write_ident(*suffix);
            }
            ExprKind::Path(path) => {
                self.enc.write_u8(9);
                self.write_path(path)?;
            }
            ExprKind::UnresolvedIdent(sym) => {
                self.enc.write_u8(10);
                self.write_sym(*sym);
            }
            ExprKind::TacticParameter(idx) => {
                self.enc.write_u8(11);
                self.enc.write_var_u32(*idx as u32);
            }
            ExprKind::TacticArgument(e) => {
                self.enc.write_u8(12);
                self.write_expr(e)?;
            }
            ExprKind::PostLambdaBody(id) => {
                self.enc.write_u8(13);
                self.write_body_id(*id);
            }
            ExprKind::ResolvedLocal(sym, hid) => {
                self.enc.write_u8(14);
                self.write_sym(*sym);
                self.write_hir_id(*hid);
            }
            ExprKind::ResolvedFnParam(sym, hid) => {
                self.enc.write_u8(15);
                self.write_sym(*sym);
                self.write_hir_id(*hid);
            }
            ExprKind::ResolvedClauseParam(sym, def) => {
                self.enc.write_u8(16);
                self.write_sym(*sym);
                self.write_def_id(*def);
            }
            ExprKind::ResolvedDef {
                name,
                has_clause_param,
                def_id,
            } => {
                self.enc.write_u8(17);
                self.write_sym(*name);
                self.enc.write_bool(*has_clause_param);
                self.write_def_id(*def_id);
            }
            ExprKind::ResolvedLoopLabel(sym, hid) => {
                self.enc.write_u8(18);
                self.write_sym(*sym);
                self.write_hir_id(*hid);
            }
            ExprKind::SelfValue => self.enc.write_u8(19),
            ExprKind::Index(e, args) => {
                self.enc.write_u8(20);
                self.write_expr(e)?;
                self.write_args(args)?;
            }
            ExprKind::Range {
                start,
                end,
                inclusive,
            } => {
                self.enc.write_u8(21);
                self.write_opt_expr(*start)?;
                self.write_opt_expr(*end)?;
                self.enc.write_bool(*inclusive);
            }
            ExprKind::Application(e, args) => {
                self.enc.write_u8(22);
                self.write_expr(e)?;
                self.write_args(args)?;
            }
            ExprKind::ExtendedApplication(e, args) => {
                self.enc.write_u8(23);
                self.write_expr(e)?;
                self.write_args(args)?;
            }
            ExprKind::CollectedProperties(fields) => {
                self.enc.write_u8(24);
                self.enc.write_var_u32(fields.len() as u32);
                for f in *fields {
                    self.write_ident(f.ident);
                    self.write_expr(f.expr)?;
                    self.write_span(f.span);
                }
            }
            ExprKind::NFApplication(e, args) => {
                self.enc.write_u8(25);
                self.write_expr(e)?;
                self.write_args(args)?;
            }
            ExprKind::Binary(op, l, r) => {
                self.enc.write_u8(26);
                self.write_bin_op(*op);
                self.write_expr(l)?;
                self.write_expr(r)?;
            }
            ExprKind::Unary(op, e) => {
                self.enc.write_u8(27);
                self.write_un_op(*op);
                self.write_expr(e)?;
            }
            ExprKind::If(c, tb, eb) => {
                self.enc.write_u8(28);
                self.write_expr(c)?;
                self.write_block(tb)?;
                self.write_opt_expr(*eb)?;
            }
            ExprKind::When(arms) => {
                self.enc.write_u8(29);
                self.enc.write_var_u32(arms.len() as u32);
                for arm in *arms {
                    self.write_hir_id(arm.hir_id);
                    self.write_opt_expr(arm.cond)?;
                    self.write_expr(arm.body)?;
                    self.write_span(arm.span);
                }
            }
            ExprKind::Block(b) => {
                self.enc.write_u8(30);
                self.write_block(b)?;
            }
            ExprKind::UnsafeBlock(b) => {
                self.enc.write_u8(31);
                self.write_block(b)?;
            }
            ExprKind::Loop(b) => {
                self.enc.write_u8(32);
                self.write_block(b)?;
            }
            ExprKind::Match(s, arms) => {
                self.enc.write_u8(33);
                self.write_expr(s)?;
                self.enc.write_var_u32(arms.len() as u32);
                for arm in *arms {
                    self.write_pattern_arm(arm)?;
                }
            }
            ExprKind::EffectRequest(e) => {
                self.enc.write_u8(34);
                self.write_expr(e)?;
            }
            ExprKind::EffectHandle(s, arms) => {
                self.enc.write_u8(35);
                self.write_expr(s)?;
                self.enc.write_var_u32(arms.len() as u32);
                for arm in *arms {
                    self.write_pattern_arm(arm)?;
                }
            }
            ExprKind::HandlerApplication(l, r) => {
                self.enc.write_u8(36);
                self.write_expr(l)?;
                self.write_expr(r)?;
            }
            ExprKind::Assign(l, r) => {
                self.enc.write_u8(37);
                self.write_expr(l)?;
                self.write_expr(r)?;
            }
            ExprKind::AssignOp(op, l, r) => {
                self.enc.write_u8(38);
                self.write_bin_op(*op);
                self.write_expr(l)?;
                self.write_expr(r)?;
            }
            ExprKind::Assumes(e) => {
                self.enc.write_u8(39);
                self.write_expr(e)?;
            }
            ExprKind::Asserts(e) => {
                self.enc.write_u8(40);
                self.write_expr(e)?;
            }
            ExprKind::Invariant(e) => {
                self.enc.write_u8(41);
                self.write_expr(e)?;
            }
            ExprKind::Decreases(e) => {
                self.enc.write_u8(42);
                self.write_expr(e)?;
            }
            ExprKind::Defer(e) => {
                self.enc.write_u8(43);
                self.write_expr(e)?;
            }
            ExprKind::InlineControl(e) => {
                self.enc.write_u8(44);
                self.write_expr(e)?;
            }
            ExprKind::RefinedType { requirement, base } => {
                self.enc.write_u8(45);
                self.write_expr(requirement)?;
                self.write_expr(base)?;
            }
            ExprKind::RefinementSubject => self.enc.write_u8(46),
            ExprKind::Return(e) => {
                self.enc.write_u8(47);
                self.write_opt_expr(*e)?;
            }
            ExprKind::OptionPropagate(e) => {
                self.enc.write_u8(48);
                self.write_expr(e)?;
            }
            ExprKind::Resume(e) => {
                self.enc.write_u8(49);
                self.write_opt_expr(*e)?;
            }
            ExprKind::Break(id) => {
                self.enc.write_u8(50);
                self.write_ident(*id);
            }
            ExprKind::BreakTo(hid) => {
                self.enc.write_u8(51);
                self.write_hir_id(*hid);
            }
            ExprKind::Continue(id) => {
                self.enc.write_u8(52);
                self.write_ident(*id);
            }
            ExprKind::ContinueTo(hid) => {
                self.enc.write_u8(53);
                self.write_hir_id(*hid);
            }
            ExprKind::Projection(e, id) => {
                self.enc.write_u8(54);
                self.write_expr(e)?;
                self.write_ident(*id);
            }
            ExprKind::Tuple(es) => {
                self.enc.write_u8(55);
                self.enc.write_var_u32(es.len() as u32);
                for e in *es {
                    self.write_expr(e)?;
                }
            }
            ExprKind::List(es) => {
                self.enc.write_u8(56);
                self.enc.write_var_u32(es.len() as u32);
                for e in *es {
                    self.write_expr(e)?;
                }
            }
            ExprKind::Object(entries) => {
                self.enc.write_u8(57);
                self.enc.write_var_u32(entries.len() as u32);
                for entry in entries {
                    match entry {
                        ObjectEntry::Value(e) => {
                            self.enc.write_u8(0);
                            self.write_expr(e)?;
                        }
                        ObjectEntry::Property(f) => {
                            self.enc.write_u8(1);
                            self.write_ident(f.ident);
                            self.write_expr(f.expr)?;
                            self.write_span(f.span);
                        }
                    }
                }
            }
            ExprKind::Ref(e) => {
                self.enc.write_u8(58);
                self.write_expr(e)?;
            }
            ExprKind::Deref(e) => {
                self.enc.write_u8(59);
                self.write_expr(e)?;
            }
            ExprKind::ErrorNew(e) => {
                self.enc.write_u8(60);
                self.write_expr(e)?;
            }
            ExprKind::ErrorPropagate(e) => {
                self.enc.write_u8(61);
                self.write_expr(e)?;
            }
            ExprKind::ErrorHandle {
                value,
                before,
                arms,
                after,
            } => {
                self.enc.write_u8(62);
                self.write_expr(value)?;
                match before {
                    Some(a) => {
                        self.enc.write_bool(true);
                        self.write_pattern_arm(a)?;
                    }
                    None => self.enc.write_bool(false),
                }
                self.enc.write_var_u32(arms.len() as u32);
                for a in *arms {
                    self.write_pattern_arm(a)?;
                }
                match after {
                    Some(a) => {
                        self.enc.write_bool(true);
                        self.write_pattern_arm(a)?;
                    }
                    None => self.enc.write_bool(false),
                }
            }
            ExprKind::Closure(params, ret, body_id) => {
                self.enc.write_u8(63);
                self.enc.write_var_u32(params.len() as u32);
                for p in *params {
                    self.write_hir_id(p.hir_id);
                    self.write_pattern(&p.pat)?;
                    self.write_opt_expr(p.ty)?;
                    self.write_span(p.span);
                }
                self.write_opt_expr(*ret)?;
                self.write_body_id(*body_id);
            }
            ExprKind::Cast(l, r) => {
                self.enc.write_u8(64);
                self.write_expr(l)?;
                self.write_expr(r)?;
            }
            ExprKind::DynCast(l, r) => {
                self.enc.write_u8(65);
                self.write_expr(l)?;
                self.write_expr(r)?;
            }
            ExprKind::Let(decl) => {
                self.enc.write_u8(66);
                self.write_hir_id(decl.hir_id);
                self.enc.write_bool(decl.mutable);
                self.enc.write_bool(decl.comptime);
                self.write_pattern(&decl.pattern)?;
                self.write_opt_expr(decl.guard)?;
                self.write_opt_expr(decl.otherwise)?;
                self.write_opt_expr(decl.ty)?;
                self.write_opt_expr(decl.init)?;
                self.write_span(decl.span);
            }
            ExprKind::Semi(e) => {
                self.enc.write_u8(67);
                self.write_expr(e)?;
            }
            ExprKind::Item(owner) => {
                self.enc.write_u8(68);
                self.write_owner_id(*owner);
            }
            ExprKind::Undefined => self.enc.write_u8(69),
            ExprKind::Null => self.enc.write_u8(70),
            ExprKind::Unit => self.enc.write_u8(71),
            ExprKind::For {
                label,
                pat,
                guard,
                iter,
                body,
            } => {
                self.enc.write_u8(72);
                self.write_opt_ident(*label);
                self.write_pattern(pat)?;
                self.write_opt_expr(*guard)?;
                self.write_expr(iter)?;
                self.write_block(body)?;
            }
            ExprKind::InlineIf {
                cond,
                then_expr,
                else_expr,
            } => {
                self.enc.write_u8(73);
                self.write_expr(cond)?;
                self.write_expr(then_expr)?;
                self.write_opt_expr(*else_expr)?;
            }
            ExprKind::InlineMatch(arms) => {
                self.enc.write_u8(74);
                self.enc.write_var_u32(arms.len() as u32);
                for a in *arms {
                    self.write_pattern_arm(a)?;
                }
            }
            ExprKind::InlineFor {
                label,
                pat,
                iter,
                body,
            } => {
                self.enc.write_u8(75);
                self.write_opt_ident(*label);
                self.write_pattern(pat)?;
                self.write_expr(iter)?;
                self.write_expr(body)?;
            }
            ExprKind::TyPtr(e) => {
                self.enc.write_u8(76);
                self.write_expr(e)?;
            }
            ExprKind::TyClosure(l, r) => {
                self.enc.write_u8(77);
                self.write_expr(l)?;
                self.write_expr(r)?;
            }
            ExprKind::TyClosureEnvironment(bindings) => {
                self.enc.write_u8(78);
                self.enc.write_var_u32(bindings.len() as u32);
                for b in *bindings {
                    self.write_ident(b.name);
                    self.write_expr(b.ty)?;
                    self.write_opt_expr(b.value)?;
                }
            }
            ExprKind::TyOptional(e) => {
                self.enc.write_u8(79);
                self.write_expr(e)?;
            }
            ExprKind::TyTraitObject(e) => {
                self.enc.write_u8(80);
                self.write_expr(e)?;
            }
            ExprKind::LiftType(e) => {
                self.enc.write_u8(81);
                self.write_expr(e)?;
            }
            ExprKind::TyFn(params) => {
                self.enc.write_u8(82);
                self.enc.write_var_u32(params.len() as u32);
                for p in *params {
                    self.write_ty_param(p)?;
                }
            }
            ExprKind::TyComptimeFn(params) => {
                self.enc.write_u8(83);
                self.enc.write_var_u32(params.len() as u32);
                for p in *params {
                    self.write_ty_param(p)?;
                }
            }
            ExprKind::TyModifiedFn(mods, params) => {
                self.enc.write_u8(84);
                let bits = u8::from(mods.is_pure)
                    | (u8::from(mods.is_comptime) << 1)
                    | (u8::from(mods.is_inline) << 2)
                    | (u8::from(mods.is_unsafe) << 3)
                    | (u8::from(mods.is_spec) << 4)
                    | (u8::from(mods.is_verified) << 5);
                self.enc.write_u8(bits);
                self.enc.write_var_u32(params.len() as u32);
                for p in *params {
                    self.write_ty_param(p)?;
                }
            }
            ExprKind::TyNFFn(params) => {
                self.enc.write_u8(85);
                self.enc.write_var_u32(params.len() as u32);
                for p in *params {
                    self.write_ty_param(p)?;
                }
            }
            ExprKind::TyFnArrow(l, r) => {
                self.enc.write_u8(86);
                self.write_expr(l)?;
                self.write_expr(r)?;
            }
            ExprKind::ReachabilityType => self.enc.write_u8(87),
            ExprKind::ErrorQualifiedType(l, r) => {
                self.enc.write_u8(88);
                self.write_expr(l)?;
                self.write_expr(r)?;
            }
            ExprKind::EffectQualifiedType(l, r) => {
                self.enc.write_u8(89);
                self.write_expr(l)?;
                self.write_expr(r)?;
            }
            ExprKind::TyPlaceholder => self.enc.write_u8(90),
            ExprKind::TyNoReturn => self.enc.write_u8(91),
            ExprKind::TyVoid => self.enc.write_u8(92),
            ExprKind::TyAny => self.enc.write_u8(93),
            ExprKind::TyType => self.enc.write_u8(94),
            ExprKind::TySelf => self.enc.write_u8(95),
            ExprKind::TermTypedWith => self.enc.write_u8(96),
            ExprKind::TraitBound(l, r) => {
                self.enc.write_u8(97);
                self.write_expr(l)?;
                self.write_expr(r)?;
            }
            ExprKind::LambdaBound => self.enc.write_u8(98),
            ExprKind::TermTraitBound => self.enc.write_u8(99),
            ExprKind::Implication => self.enc.write_u8(100),
            ExprKind::Subtype => self.enc.write_u8(101),
            ExprKind::Forall => self.enc.write_u8(102),
            ExprKind::Exist => self.enc.write_u8(103),
            ExprKind::Builtin(sym) => {
                self.enc.write_u8(104);
                self.write_sym(*sym);
            }
            ExprKind::TakeOld(e) => {
                self.enc.write_u8(105);
                self.write_expr(e)?;
            }
            ExprKind::TakeBitVec(e) => {
                self.enc.write_u8(106);
                self.write_expr(e)?;
            }
            ExprKind::TakeTagName(e) => {
                self.enc.write_u8(107);
                self.write_expr(e)?;
            }
            ExprKind::TakeAttribute(e) => {
                self.enc.write_u8(108);
                self.write_expr(e)?;
            }
            ExprKind::TakeIntrinsic(e) => {
                self.enc.write_u8(109);
                self.write_expr(e)?;
            }
            ExprKind::TakeTupleEnumerate(e) => {
                self.enc.write_u8(110);
                self.write_expr(e)?;
            }
            ExprKind::TakeTupleIndexed(e) => {
                self.enc.write_u8(111);
                self.write_expr(e)?;
            }
            ExprKind::TypeOf(e) => {
                self.enc.write_u8(112);
                self.write_expr(e)?;
            }
            ExprKind::MultiDeref(e) => {
                self.enc.write_u8(113);
                self.write_expr(e)?;
            }
            ExprKind::Invalid => self.enc.write_u8(114),
        }
        Ok(())
    }

    fn write_fn_modifiers(&mut self, m: FnModifiers) {
        let bits: u16 = u16::from(m.is_test)
            | (u16::from(m.is_test_template) << 1)
            | (u16::from(m.is_function_template) << 2)
            | (u16::from(m.is_inline) << 3)
            | (u16::from(m.is_quote) << 4)
            | (u16::from(m.is_normal_form_head) << 5)
            | (u16::from(m.is_pure) << 6)
            | (u16::from(m.is_comptime) << 7)
            | (u16::from(m.is_unsafe) << 8)
            | (u16::from(m.is_spec) << 9)
            | (u16::from(m.is_verified) << 10);
        self.enc.write_u16(bits);
    }

    fn write_fn_sig(&mut self, sig: &FnSig<'_>) -> CodecResult {
        self.enc.write_var_u32(sig.params.len() as u32);
        for p in sig.params {
            self.write_fn_param(p)?;
        }
        self.write_opt_expr(sig.return_ty)?;
        self.write_opt_ident(sig.return_bind);
        match sig.return_binding {
            Some(hid) => {
                self.enc.write_bool(true);
                self.write_hir_id(hid);
            }
            None => self.enc.write_bool(false),
        }
        self.write_fn_modifiers(sig.modifiers);
        self.write_clause_params(sig.clause_params)?;
        self.write_clause_constraints(sig.clause_constraints)?;
        self.write_span(sig.span);
        Ok(())
    }

    fn write_field_defs(&mut self, fields: &[FieldDef<'_>]) -> CodecResult {
        self.enc.write_var_u32(fields.len() as u32);
        for f in fields {
            self.write_hir_id(f.hir_id);
            self.write_ident(f.ident);
            self.write_expr(f.ty)?;
            self.write_opt_expr(f.default)?;
            self.write_span(f.span);
        }
        Ok(())
    }

    fn write_variants(&mut self, variants: &[Variant<'_>]) -> CodecResult {
        self.enc.write_var_u32(variants.len() as u32);
        for v in variants {
            self.write_hir_id(v.hir_id);
            self.write_ident(v.ident);
            match &v.kind {
                VariantKind::Unit => self.enc.write_u8(0),
                VariantKind::Pattern(p) => {
                    self.enc.write_u8(1);
                    self.write_pattern(p)?;
                }
                VariantKind::Const(e) => {
                    self.enc.write_u8(2);
                    self.write_expr(e)?;
                }
                VariantKind::Tuple(es) => {
                    self.enc.write_u8(3);
                    self.enc.write_var_u32(es.len() as u32);
                    for e in *es {
                        self.write_expr(e)?;
                    }
                }
                VariantKind::Struct(fields) => {
                    self.enc.write_u8(4);
                    self.write_field_defs(fields)?;
                }
                VariantKind::SubEnum(sub) => {
                    self.enc.write_u8(5);
                    self.write_variants(sub)?;
                }
            }
            self.write_span(v.span);
        }
        Ok(())
    }

    fn write_use_path(&mut self, up: &UsePath<'_>) -> CodecResult {
        self.write_path(&up.path)?;
        match &up.kind {
            UseKind::Simple => self.enc.write_u8(0),
            UseKind::Glob => self.enc.write_u8(1),
            UseKind::Multi(ids) => {
                self.enc.write_u8(2);
                self.enc.write_var_u32(ids.len() as u32);
                for &id in *ids {
                    self.write_ident(id);
                }
            }
            UseKind::Group(paths) => {
                self.enc.write_u8(3);
                self.enc.write_var_u32(paths.len() as u32);
                for p in *paths {
                    self.write_use_path(p)?;
                }
            }
            UseKind::Alias(id) => {
                self.enc.write_u8(4);
                self.write_ident(*id);
            }
        }
        self.write_span(up.span);
        Ok(())
    }

    fn write_ft_inputs(&mut self, inputs: &[FunctionTemplateInput]) {
        self.enc.write_var_u32(inputs.len() as u32);
        for inp in inputs {
            self.write_ident(inp.name);
            self.write_hir_id(inp.binding);
            match inp.formal {
                Some(h) => {
                    self.enc.write_bool(true);
                    self.write_hir_id(h);
                }
                None => self.enc.write_bool(false),
            }
        }
    }

    fn write_ft_clauses(&mut self, clauses: &[FunctionTemplateClause]) {
        self.enc.write_var_u32(clauses.len() as u32);
        for c in clauses {
            self.write_def_id(c.formal);
            self.write_def_id(c.binding);
        }
    }

    fn write_ft_interface(&mut self, iface: &FunctionTemplateInterface<'_>) -> CodecResult {
        self.write_hir_id(iface.parameter);
        self.write_expr(iface.ty)
    }

    fn write_owner_vec(&mut self, owners: &[OwnerId]) {
        self.enc.write_var_u32(owners.len() as u32);
        for &o in owners {
            self.write_owner_id(o);
        }
    }

    fn write_item(&mut self, item: &Item<'_>) -> CodecResult {
        self.write_owner_id(item.owner_id);
        self.write_ident(item.ident);
        self.write_span(item.span);
        match &item.kind {
            ItemKind::Fn(sig, body) => {
                self.enc.write_u8(0);
                self.write_fn_sig(sig)?;
                self.write_body_id(*body);
            }
            ItemKind::FunctionTemplateInstance {
                template,
                signature,
                explicit_parameters,
                parameters,
                clause_bindings,
                body_interface,
                body_ports,
                modifiers,
                body,
            } => {
                self.enc.write_u8(1);
                self.write_expr(template)?;
                match signature {
                    Some(s) => {
                        self.enc.write_bool(true);
                        self.write_fn_sig(s)?;
                    }
                    None => self.enc.write_bool(false),
                }
                match explicit_parameters {
                    Some(ps) => {
                        self.enc.write_bool(true);
                        self.enc.write_var_u32(ps.len() as u32);
                        for p in *ps {
                            self.write_fn_param(p)?;
                        }
                    }
                    None => self.enc.write_bool(false),
                }
                self.write_ft_inputs(parameters);
                self.write_ft_clauses(clause_bindings);
                match body_interface {
                    Some(bi) => {
                        self.enc.write_bool(true);
                        self.write_ft_interface(bi)?;
                    }
                    None => self.enc.write_bool(false),
                }
                self.write_ft_inputs(body_ports);
                self.write_fn_modifiers(*modifiers);
                self.write_body_id(*body);
            }
            ItemKind::TestTemplateInstance {
                template,
                interface,
                ports,
                body,
            } => {
                self.enc.write_u8(2);
                self.write_expr(template)?;
                match interface {
                    Some(iface) => {
                        self.enc.write_bool(true);
                        self.write_hir_id(iface.parameter);
                        self.write_expr(iface.ty)?;
                    }
                    None => self.enc.write_bool(false),
                }
                self.enc.write_var_u32(ports.len() as u32);
                for p in ports {
                    self.write_ident(p.name);
                    self.write_hir_id(p.binding);
                    match p.formal {
                        Some(h) => {
                            self.enc.write_bool(true);
                            self.write_hir_id(h);
                        }
                        None => self.enc.write_bool(false),
                    }
                }
                self.write_body_id(*body);
            }
            ItemKind::Case(sig, body) => {
                self.enc.write_u8(3);
                self.write_fn_sig(sig)?;
                self.write_body_id(*body);
            }
            ItemKind::FnDeclaration(sig) => {
                self.enc.write_u8(4);
                self.write_fn_sig(sig)?;
            }
            ItemKind::Effect(sig, mods) => {
                self.enc.write_u8(5);
                self.write_fn_sig(sig)?;
                let bits = u8::from(mods.is_async)
                    | (u8::from(mods.is_inline) << 1)
                    | (u8::from(mods.is_direct_passing) << 2);
                self.enc.write_u8(bits);
            }
            ItemKind::EffectGroup(def) => {
                self.enc.write_u8(6);
                self.write_owner_vec(&def.operations);
                self.write_clause_params(def.clause_params)?;
                self.write_clause_constraints(def.clause_constraints)?;
            }
            ItemKind::Associated(def) => {
                self.enc.write_u8(7);
                self.enc.write_var_u32(def.parameters.len() as u32);
                for p in def.parameters {
                    self.write_fn_param(p)?;
                }
                self.write_expr(def.ty)?;
                self.write_opt_expr(def.default)?;
                self.write_clause_params(def.clause_params)?;
                self.write_clause_constraints(def.clause_constraints)?;
            }
            ItemKind::Struct(def) => {
                self.enc.write_u8(8);
                self.write_field_defs(def.fields)?;
                self.write_clause_params(def.clause_params)?;
                self.write_clause_constraints(def.clause_constraints)?;
                self.write_owner_vec(&def.nested_items);
            }
            ItemKind::Enum(def) => {
                self.enc.write_u8(9);
                self.enc.write_bool(def.is_intrinsic);
                self.write_variants(def.variants)?;
                self.enc.write_var_u32(def.configurations.len() as u32);
                for c in &def.configurations {
                    self.write_ident(c.ident);
                    self.write_expr(c.value)?;
                    self.write_span(c.span);
                }
                self.write_clause_params(def.clause_params)?;
                self.write_clause_constraints(def.clause_constraints)?;
                self.write_owner_vec(&def.nested_items);
            }
            ItemKind::Mod(def) => {
                self.enc.write_u8(10);
                self.write_owner_vec(&def.items);
            }
            ItemKind::Impl(def) => {
                self.enc.write_u8(11);
                self.write_opt_expr(def.generation_trait)?;
                self.enc.write_u8(match def.phase {
                    ImplementationPhase::Runtime => 0,
                    ImplementationPhase::Comptime => 1,
                });
                self.write_expr(def.self_ty)?;
                self.write_opt_expr(def.trait_ref)?;
                self.write_clause_params(def.clause_params)?;
                self.write_clause_constraints(def.clause_constraints)?;
                self.write_owner_vec(&def.items);
            }
            ItemKind::Trait(def) => {
                self.enc.write_u8(12);
                self.enc.write_bool(def.comptime_only);
                self.write_opt_expr(def.super_traits)?;
                self.write_clause_params(def.clause_params)?;
                self.write_clause_constraints(def.clause_constraints)?;
                self.write_owner_vec(&def.items);
            }
            ItemKind::Deriver(def) => {
                self.enc.write_u8(13);
                self.enc.write_var_u32(def.parameters.len() as u32);
                for p in def.parameters {
                    self.write_fn_param(p)?;
                }
                self.write_expr(def.trait_ref)?;
                self.write_clause_params(def.clause_params)?;
                self.write_clause_constraints(def.clause_constraints)?;
                self.write_body_id(def.body);
            }
            ItemKind::Derive(req) => {
                self.enc.write_u8(14);
                self.enc.write_u8(match req.phase {
                    ImplementationPhase::Runtime => 0,
                    ImplementationPhase::Comptime => 1,
                });
                self.write_expr(req.trait_ref)?;
                self.write_expr(req.self_ty)?;
                self.write_opt_expr(req.strategy)?;
                self.write_clause_params(req.clause_params)?;
                self.write_clause_constraints(req.clause_constraints)?;
            }
            ItemKind::TypeAlias(val, cp, cc) => {
                self.enc.write_u8(15);
                self.write_expr(val)?;
                self.write_clause_params(cp)?;
                self.write_clause_constraints(cc)?;
            }
            ItemKind::Newtype(val, cp, cc) => {
                self.enc.write_u8(16);
                self.write_expr(val)?;
                self.write_clause_params(cp)?;
                self.write_clause_constraints(cc)?;
            }
            ItemKind::Use(up) => {
                self.enc.write_u8(17);
                self.write_use_path(up)?;
            }
            ItemKind::Const(ty, val) => {
                self.enc.write_u8(18);
                self.write_expr(ty)?;
                self.write_expr(val)?;
            }
            ItemKind::Static(ty, init) => {
                self.enc.write_u8(19);
                self.write_expr(ty)?;
                self.write_opt_expr(*init)?;
            }
            ItemKind::Invalid => self.enc.write_u8(20),
        }
        Ok(())
    }

    fn write_body(&mut self, body: &Body<'_>) -> CodecResult {
        self.enc.write_var_u32(body.params.len() as u32);
        for p in body.params {
            self.write_hir_id(p.hir_id);
            self.write_ident(p.name);
            self.write_ty_param(&p.ty)?;
            self.write_span(p.span);
        }
        self.write_expr(body.value)
    }
}

/// Encode a complete upstream [`Package`] prefix into a compact two-section
/// `FLHB` v1 binary snapshot.
pub fn encode_hir_base(package: &Package<'_>, source_end_pos: u32) -> CodecResult<Vec<u8>> {
    let cold_ids = classify_cold_bodies(package);

    let mut w = HirWriter::new();

    // 1. Owners dense array
    let raw_owners = package.raw_owners();
    w.enc.write_var_u32(raw_owners.len() as u32);
    for opt in raw_owners.iter() {
        match opt {
            Some(info) => {
                w.enc.write_bool(true);
                w.write_item(info.node.expect_item())?;
            }
            None => w.enc.write_bool(false),
        }
    }

    // 2. Scalar fields
    w.write_owner_id(package.root_mod);
    w.enc.write_var_u32(package.next_definition_index());

    // 3. Definitions maps
    let mut defs: Vec<(DefId, OwnerId)> = package
        .raw_definitions()
        .iter()
        .map(|(&d, &o)| (d, o))
        .collect();
    defs.sort_by_key(|(d, _)| (d.pkg, d.index));
    w.enc.write_var_u32(defs.len() as u32);
    for (d, o) in defs {
        w.write_def_id(d);
        w.write_owner_id(o);
    }

    let mut owner_defs: Vec<(OwnerId, DefId)> = package
        .raw_owner_definitions()
        .iter()
        .map(|(&o, &d)| (o, d))
        .collect();
    owner_defs.sort_by_key(|(o, _)| o.def_id.raw());
    w.enc.write_var_u32(owner_defs.len() as u32);
    for (o, d) in owner_defs {
        w.write_owner_id(o);
        w.write_def_id(d);
    }

    let mut clause_defs: Vec<(DefId, usize)> = package
        .raw_clause_definitions()
        .iter()
        .map(|(&d, &c)| (d, c))
        .collect();
    clause_defs.sort_by_key(|(d, _)| (d.pkg, d.index));
    w.enc.write_var_u32(clause_defs.len() as u32);
    for (d, c) in clause_defs {
        w.write_def_id(d);
        w.enc.write_var_u32(c as u32);
    }

    // 4. Pending semantics & definition attributes
    w.enc.write_var_u32(package.pending_semantics.len() as u32);
    for (sp, msg) in &package.pending_semantics {
        w.write_span(*sp);
        w.enc.write_str(msg);
    }
    w.enc
        .write_var_u32(package.definition_attributes.len() as u32);
    for attr in &package.definition_attributes {
        match attr.target {
            AttributeTarget::Definition(o) => {
                w.enc.write_u8(0);
                w.write_owner_id(o);
            }
            AttributeTarget::Member(h) => {
                w.enc.write_u8(1);
                w.write_hir_id(h);
            }
        }
        w.write_owner_id(attr.lexical_owner);
        w.enc.write_str(&attr.expression);
        w.write_expr(attr.value)?;
        match &attr.configuration_key {
            Some(k) => {
                w.enc.write_bool(true);
                w.enc.write_str(k);
            }
            None => w.enc.write_bool(false),
        }
        w.write_span(attr.span);
    }

    // 5. HirId-keyed maps (deduplicated via Arc tables)
    let mut mem_proj: Vec<(HirId, DefId)> = package
        .member_projections
        .iter()
        .map(|(&h, &d)| (h, d))
        .collect();
    mem_proj.sort_by_key(|(h, _)| (h.owner.def_id.raw(), h.local_id.raw()));
    w.enc.write_var_u32(mem_proj.len() as u32);
    for (h, d) in mem_proj {
        w.write_hir_id(h);
        w.write_def_id(d);
    }

    let mut src_orig: Vec<(HirId, DefId)> = package
        .source_origins
        .iter()
        .map(|(&h, &d)| (h, d))
        .collect();
    src_orig.sort_by_key(|(h, _)| (h.owner.def_id.raw(), h.local_id.raw()));
    w.enc.write_var_u32(src_orig.len() as u32);
    for (h, d) in src_orig {
        w.write_hir_id(h);
        w.write_def_id(d);
    }

    let mut def_mem_proj: Vec<(HirId, &Arc<[(DefId, DefId)]>)> = package
        .deferred_member_projections
        .iter()
        .map(|(&h, a)| (h, a))
        .collect();
    def_mem_proj.sort_by_key(|(h, _)| (h.owner.def_id.raw(), h.local_id.raw()));
    w.enc.write_var_u32(def_mem_proj.len() as u32);
    for (h, a) in def_mem_proj {
        w.write_hir_id(h);
        let idx = w.intern_def_pairs(a);
        w.enc.write_var_u32(idx);
    }

    let mut trait_srcs: Vec<(HirId, &Arc<TraitSourcePlan>)> =
        package.trait_sources.iter().map(|(&h, a)| (h, a)).collect();
    trait_srcs.sort_by_key(|(h, _)| (h.owner.def_id.raw(), h.local_id.raw()));
    w.enc.write_var_u32(trait_srcs.len() as u32);
    for (h, a) in trait_srcs {
        w.write_hir_id(h);
        let idx = w.intern_trait_plan(a);
        w.enc.write_var_u32(idx);
    }

    let mut mem_acc: Vec<(HirId, &Arc<[(DefId, DefId)]>)> =
        package.member_access.iter().map(|(&h, a)| (h, a)).collect();
    mem_acc.sort_by_key(|(h, _)| (h.owner.def_id.raw(), h.local_id.raw()));
    w.enc.write_var_u32(mem_acc.len() as u32);
    for (h, a) in mem_acc {
        w.write_hir_id(h);
        let idx = w.intern_def_pairs(a);
        w.enc.write_var_u32(idx);
    }

    // 6. Owner/template/locality side tables
    let mut lex_parents: Vec<(OwnerId, OwnerId)> = package
        .lexical_parents
        .iter()
        .map(|(&k, &v)| (k, v))
        .collect();
    lex_parents.sort_by_key(|(k, _)| k.def_id.raw());
    w.enc.write_var_u32(lex_parents.len() as u32);
    for (k, v) in lex_parents {
        w.write_owner_id(k);
        w.write_owner_id(v);
    }

    let mut dvs: Vec<(OwnerId, &Arc<[DefId]>)> = package
        .derive_visible_strategies
        .iter()
        .map(|(&o, a)| (o, a))
        .collect();
    dvs.sort_by_key(|(o, _)| o.def_id.raw());
    w.enc.write_var_u32(dvs.len() as u32);
    for (o, a) in dvs {
        w.write_owner_id(o);
        let idx = w.intern_def_list(a);
        w.enc.write_var_u32(idx);
    }

    let mut ft_bodies: Vec<(OwnerId, &FunctionTemplateBody<'_>)> = package
        .function_template_bodies
        .iter()
        .map(|(&o, b)| (o, b))
        .collect();
    ft_bodies.sort_by_key(|(o, _)| o.def_id.raw());
    w.enc.write_var_u32(ft_bodies.len() as u32);
    for (o, b) in ft_bodies {
        w.write_owner_id(o);
        w.write_ft_interface(&b.interface)?;
        w.write_ft_inputs(&b.ports);
        match b.supplied {
            Some(bid) => {
                w.enc.write_bool(true);
                w.write_body_id(bid);
            }
            None => w.enc.write_bool(false),
        }
    }

    let mut ft_apps: Vec<(OwnerId, &FunctionTemplateApplication<'_>)> = package
        .function_template_applications
        .iter()
        .map(|(&o, a)| (o, a))
        .collect();
    ft_apps.sort_by_key(|(o, _)| o.def_id.raw());
    w.enc.write_var_u32(ft_apps.len() as u32);
    for (o, a) in ft_apps {
        w.write_owner_id(o);
        w.write_expr(a.template)?;
        w.write_ft_clauses(&a.clauses);
    }

    w.enc
        .write_var_u32(package.function_template_origins.len() as u32);
    for (&k, &v) in &package.function_template_origins {
        w.write_owner_id(k);
        w.write_owner_id(v);
    }

    let mut staged_params: Vec<(HirId, DefId)> = package
        .staged_parameter_definitions
        .iter()
        .map(|(&h, &d)| (h, d))
        .collect();
    staged_params.sort_by_key(|(h, _)| (h.owner.def_id.raw(), h.local_id.raw()));
    w.enc.write_var_u32(staged_params.len() as u32);
    for (h, d) in staged_params {
        w.write_hir_id(h);
        w.write_def_id(d);
    }

    w.enc.write_var_u32(package.match_arm_imports.len() as u32);
    for (&h, &e) in &package.match_arm_imports {
        w.write_hir_id(h);
        w.write_expr(e)?;
    }

    w.enc.write_var_u32(package.quote_fn_arms.len() as u32);
    for (&o, arm) in &package.quote_fn_arms {
        w.write_owner_id(o);
        w.write_expr(arm.template)?;
        w.write_owner_id(arm.template_owner);
        w.write_ft_clauses(&arm.clauses);
        w.write_pattern(arm.pattern)?;
        w.write_opt_expr(arm.guard)?;
        w.write_fn_sig(&arm.sig)?;
        w.write_body_id(arm.body);
        w.write_span(arm.span);
    }

    w.enc.write_var_u32(package.pattern_fn_arms.len() as u32);
    for arm in &package.pattern_fn_arms {
        w.write_def_id(arm.target);
        w.write_owner_id(arm.arm);
        w.write_span(arm.span);
    }

    w.enc
        .write_var_u32(package.lexical_call_locals.len() as u32);
    for (&h, map) in &package.lexical_call_locals {
        w.write_hir_id(h);
        w.enc.write_var_u32(map.len() as u32);
        for (name, &local_h) in map {
            w.enc.write_str(name);
            w.write_hir_id(local_h);
        }
    }

    let mut named_impls: Vec<(OwnerId, Symbol)> =
        package.named_impls.iter().map(|(&o, &s)| (o, s)).collect();
    named_impls.sort_by_key(|(o, _)| o.def_id.raw());
    w.enc.write_var_u32(named_impls.len() as u32);
    for (o, s) in named_impls {
        w.write_owner_id(o);
        w.write_sym(s);
    }

    let mut named_derives: Vec<(OwnerId, Symbol)> = package
        .named_derives
        .iter()
        .map(|(&o, &s)| (o, s))
        .collect();
    named_derives.sort_by_key(|(o, _)| o.def_id.raw());
    w.enc.write_var_u32(named_derives.len() as u32);
    for (o, s) in named_derives {
        w.write_owner_id(o);
        w.write_sym(s);
    }

    let mut pub_owners: Vec<OwnerId> = package.public_owners.iter().copied().collect();
    pub_owners.sort_by_key(|o| o.def_id.raw());
    w.enc.write_var_u32(pub_owners.len() as u32);
    for o in pub_owners {
        w.write_owner_id(o);
    }

    let mut owner_mods: Vec<(OwnerId, u32)> = package
        .owner_modules
        .iter()
        .map(|(&o, &m)| (o, m))
        .collect();
    owner_mods.sort_by_key(|(o, _)| o.def_id.raw());
    w.enc.write_var_u32(owner_mods.len() as u32);
    for (o, m) in owner_mods {
        w.write_owner_id(o);
        w.enc.write_var_u32(m);
    }

    let mut mod_parents: Vec<(u32, u32)> = package
        .module_parents
        .iter()
        .map(|(&k, &v)| (k, v))
        .collect();
    mod_parents.sort_by_key(|(k, _)| *k);
    w.enc.write_var_u32(mod_parents.len() as u32);
    for (k, v) in mod_parents {
        w.enc.write_var_u32(k);
        w.enc.write_var_u32(v);
    }

    let mut pkg_root_mods: Vec<u32> = package.package_root_modules.iter().copied().collect();
    pkg_root_mods.sort_unstable();
    w.enc.write_var_u32(pkg_root_mods.len() as u32);
    for m in pkg_root_mods {
        w.enc.write_var_u32(m);
    }

    let mut pfa_mods: Vec<(HirId, u32)> = package
        .pattern_fn_arm_modules
        .iter()
        .map(|(&h, &m)| (h, m))
        .collect();
    pfa_mods.sort_by_key(|(h, _)| (h.owner.def_id.raw(), h.local_id.raw()));
    w.enc.write_var_u32(pfa_mods.len() as u32);
    for (h, m) in pfa_mods {
        w.write_hir_id(h);
        w.enc.write_var_u32(m);
    }

    // 7. Split bodies into eager vs cold
    let mut eager_bodies: Vec<(BodyId, &Body<'_>)> = Vec::new();
    let mut cold_bodies: Vec<(BodyId, &Body<'_>)> = Vec::new();
    for (&bid, body) in package.bodies() {
        if cold_ids.contains(&bid) {
            cold_bodies.push((bid, body));
        } else {
            eager_bodies.push((bid, body));
        }
    }
    eager_bodies.sort_by_key(|(b, _)| (b.hir_id.owner.def_id.raw(), b.hir_id.local_id.raw()));
    cold_bodies.sort_by_key(|(b, _)| (b.hir_id.owner.def_id.raw(), b.hir_id.local_id.raw()));

    w.enc.write_var_u32(eager_bodies.len() as u32);
    for (bid, body) in eager_bodies {
        w.write_body_id(bid);
        w.write_body(body)?;
    }

    // Encode cold bodies using the SAME shared symbol table into a separate buffer.
    let hot_bytes = w.enc.into_bytes();
    w.enc = Encoder::with_capacity(256 * 1024);
    let mut cold_index: Vec<(BodyId, u32, u32)> = Vec::with_capacity(cold_bodies.len());
    for (bid, body) in cold_bodies {
        let start = w.enc.as_slice().len() as u32;
        w.write_body(body)?;
        let end = w.enc.as_slice().len() as u32;
        cold_index.push((bid, start, end - start));
    }
    let cold_payload = std::mem::take(&mut w.enc).into_bytes();

    // Intern all symbols from TraitSourcePlans before writing the header symbol table.
    let trait_plan_list = std::mem::take(&mut w.trait_plan_list);
    for plan in &trait_plan_list {
        for name in &plan.names {
            w.intern_sym(name.name);
        }
    }

    // Assemble final buffer:
    // [MAGIC][VERSION][source_end_pos][tables][hot_bytes][cold_index][cold_payload]
    let mut out = Encoder::with_capacity(64 * 1024 + hot_bytes.len() + cold_payload.len());
    out.write_raw_bytes(&MAGIC);
    out.write_u32(VERSION);
    out.write_u32(source_end_pos);

    // Symbol table
    out.write_var_u32(w.sym_list.len() as u32);
    for sym in &w.sym_list {
        out.write_str(sym.as_str());
    }

    // TraitSourcePlan table
    out.write_var_u32(trait_plan_list.len() as u32);
    for plan in &trait_plan_list {
        out.write_var_u32(plan.names.len() as u32);
        for name in &plan.names {
            let sym_idx = w.sym_map[&name.name];
            out.write_var_u32(sym_idx);
            match &name.fallback {
                Ok(Some(d)) => {
                    out.write_u8(0);
                    out.write_var_u32(d.pkg);
                    out.write_var_u32(d.index);
                }
                Ok(None) => out.write_u8(1),
                Err(msg) => {
                    out.write_u8(2);
                    out.write_str(msg);
                }
            }
            match &name.ambiguous_traits {
                Some(defs) => {
                    out.write_bool(true);
                    out.write_var_u32(defs.len() as u32);
                    for d in defs {
                        out.write_var_u32(d.pkg);
                        out.write_var_u32(d.index);
                    }
                }
                None => out.write_bool(false),
            }
            out.write_var_u32(name.pending_exports.len() as u32);
            for &(f, n) in &name.pending_exports {
                out.write_var_u32(f);
                out.write_var_u32(n);
            }
        }
        out.write_var_u32(plan.pending_exports.len() as u32);
        for &(f, n) in &plan.pending_exports {
            out.write_var_u32(f);
            out.write_var_u32(n);
        }
    }

    // DefPairList table
    out.write_var_u32(w.def_pair_list.len() as u32);
    for pairs in &w.def_pair_list {
        out.write_var_u32(pairs.len() as u32);
        for &(a, b) in pairs.iter() {
            out.write_var_u32(a.pkg);
            out.write_var_u32(a.index);
            out.write_var_u32(b.pkg);
            out.write_var_u32(b.index);
        }
    }

    // DefList table
    out.write_var_u32(w.def_list_list.len() as u32);
    for defs in &w.def_list_list {
        out.write_var_u32(defs.len() as u32);
        for &d in defs.iter() {
            out.write_var_u32(d.pkg);
            out.write_var_u32(d.index);
        }
    }

    // Hot bytes
    out.write_raw_bytes(&hot_bytes);

    // Cold body index + cold payload
    out.write_var_u32(cold_index.len() as u32);
    for (bid, off, len) in cold_index {
        out.write_var_u32(bid.hir_id.owner.def_id.raw());
        out.write_var_u32(bid.hir_id.local_id.raw());
        out.write_var_u32(off);
        out.write_var_u32(len);
    }
    out.write_u32(cold_payload.len() as u32);
    out.write_raw_bytes(&cold_payload);

    Ok(out.into_bytes())
}

// ---------------------------------------------------------------------------
// Reader
// ---------------------------------------------------------------------------

struct HirReader<'a, 'hir> {
    dec: Decoder<'a>,
    arena: &'hir HirArena,
    symbols: &'a [Symbol],
    trait_plans: &'a [Arc<TraitSourcePlan>],
    def_pair_lists: &'a [Arc<[(DefId, DefId)]>],
    def_lists: &'a [Arc<[DefId]>],
}

impl<'a, 'hir> HirReader<'a, 'hir> {
    #[inline]
    fn read_len(&mut self, what: &'static str) -> CodecResult<usize> {
        let n = self.dec.read_var_u32()? as usize;
        if n > MAX_COLLECTION_LEN {
            return Err(CodecError::InvalidValue(what));
        }
        Ok(n)
    }

    #[inline]
    fn read_sym(&mut self) -> CodecResult<Symbol> {
        let idx = self.dec.read_var_u32()? as usize;
        self.symbols
            .get(idx)
            .copied()
            .ok_or(CodecError::InvalidValue("symbol index out of bounds"))
    }

    #[inline]
    fn read_span(&mut self) -> CodecResult<Span> {
        if self.dec.read_bool()? {
            Ok(DUMMY_SP)
        } else {
            let lo = self.dec.read_u32()?;
            let hi = self.dec.read_u32()?;
            if lo > hi {
                return Err(CodecError::InvalidValue("inverted HIR span bounds"));
            }
            Ok(Span::new(BytePos(lo), BytePos(hi)))
        }
    }

    #[inline]
    fn read_ident(&mut self) -> CodecResult<Ident> {
        Ok(Ident {
            name: self.read_sym()?,
            span: self.read_span()?,
        })
    }

    #[inline]
    fn read_opt_ident(&mut self) -> CodecResult<Option<Ident>> {
        if self.dec.read_bool()? {
            Ok(Some(self.read_ident()?))
        } else {
            Ok(None)
        }
    }

    #[inline]
    fn read_owner_id(&mut self) -> CodecResult<OwnerId> {
        Ok(OwnerId::new(LocalDefId::new(self.dec.read_var_u32()?)))
    }

    #[inline]
    fn read_hir_id(&mut self) -> CodecResult<HirId> {
        let owner = self.read_owner_id()?;
        let local = ItemLocalId::new(self.dec.read_var_u32()?);
        Ok(HirId::new(owner, local))
    }

    #[inline]
    fn read_body_id(&mut self) -> CodecResult<BodyId> {
        Ok(BodyId::new(self.read_hir_id()?))
    }

    #[inline]
    fn read_def_id(&mut self) -> CodecResult<DefId> {
        let pkg = self.dec.read_var_u32()?;
        let index = self.dec.read_var_u32()?;
        Ok(DefId::new(pkg, index))
    }

    #[inline]
    fn read_opt_def_id(&mut self) -> CodecResult<Option<DefId>> {
        if self.dec.read_bool()? {
            Ok(Some(self.read_def_id()?))
        } else {
            Ok(None)
        }
    }

    fn read_path(&mut self) -> CodecResult<Path<'hir>> {
        let anchor = match self.dec.read_u8()? {
            0 => PathAnchor::Local,
            1 => PathAnchor::Super(self.dec.read_var_u32()?),
            2 => PathAnchor::Package,
            _ => return Err(CodecError::InvalidTag("PathAnchor", 0)),
        };
        let len = self.read_len("path segments")?;
        let mut segs = Vec::with_capacity(len);
        for _ in 0..len {
            let ident = self.read_ident()?;
            let args = self.read_args()?;
            segs.push(PathSegment { ident, args });
        }
        let segments = self.arena.alloc_path_segment_slice(segs);
        let span = self.read_span()?;
        let res = self.read_opt_def_id()?;
        Ok(Path {
            anchor,
            segments,
            span,
            res,
        })
    }

    fn read_args(&mut self) -> CodecResult<&'hir [Arg<'hir>]> {
        let len = self.read_len("args")?;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            let arg = match self.dec.read_u8()? {
                0 => Arg::Positional(self.read_expr_alloc()?),
                1 => Arg::Named(self.read_ident()?, self.read_expr_alloc()?),
                2 => Arg::Expand(self.read_expr_alloc()?),
                3 => Arg::Implicit(self.read_expr_alloc()?),
                4 => Arg::PostLambda(self.read_expr_alloc()?),
                tag => return Err(CodecError::InvalidTag("Arg", u32::from(tag))),
            };
            out.push(arg);
        }
        Ok(self.arena.alloc_arg_slice(out))
    }

    fn read_lit(&mut self) -> CodecResult<Lit> {
        let kind = match self.dec.read_u8()? {
            0 => LitKind::Integer(self.dec.read_string()?),
            1 => LitKind::Float(self.dec.read_string()?),
            2 => LitKind::String(self.dec.read_string()?),
            3 => LitKind::Bool(self.dec.read_bool()?),
            4 => LitKind::Char(self.dec.read_char()?),
            5 => LitKind::Symbol(self.read_sym()?),
            tag => return Err(CodecError::InvalidTag("LitKind", u32::from(tag))),
        };
        let span = self.read_span()?;
        Ok(Lit { kind, span })
    }

    fn read_bin_op(&mut self) -> CodecResult<BinOp> {
        match self.dec.read_u8()? {
            0 => Ok(BinOp::Concat),
            1 => Ok(BinOp::Add),
            2 => Ok(BinOp::Sub),
            3 => Ok(BinOp::Mul),
            4 => Ok(BinOp::Div),
            5 => Ok(BinOp::Rem),
            6 => Ok(BinOp::Eq),
            7 => Ok(BinOp::Ne),
            8 => Ok(BinOp::Lt),
            9 => Ok(BinOp::Gt),
            10 => Ok(BinOp::Le),
            11 => Ok(BinOp::Ge),
            12 => Ok(BinOp::And),
            13 => Ok(BinOp::Or),
            14 => Ok(BinOp::Implies),
            tag => Err(CodecError::InvalidTag("BinOp", u32::from(tag))),
        }
    }

    fn read_un_op(&mut self) -> CodecResult<UnOp> {
        match self.dec.read_u8()? {
            0 => Ok(UnOp::Neg),
            1 => Ok(UnOp::Not),
            tag => Err(CodecError::InvalidTag("UnOp", u32::from(tag))),
        }
    }

    fn read_ty_param(&mut self) -> CodecResult<TyParam<'hir>> {
        let hir_id = self.read_hir_id()?;
        let kind = match self.dec.read_u8()? {
            0 => TyParamKind::PositionalDependencyCatched(
                self.read_ident()?,
                self.read_expr_alloc()?,
            ),
            1 => TyParamKind::Positional(self.read_expr_alloc()?),
            2 => TyParamKind::Optional(
                self.read_ident()?,
                self.read_expr_alloc()?,
                self.read_expr_alloc()?,
            ),
            3 => TyParamKind::Varadic(self.read_ident()?, self.read_expr_alloc()?),
            4 => TyParamKind::Itself {
                is_ref: self.dec.read_bool()?,
            },
            5 => TyParamKind::Case(self.read_pattern_alloc()?),
            tag => return Err(CodecError::InvalidTag("TyParamKind", u32::from(tag))),
        };
        let flags = self.dec.read_var_u32()?;
        let span = self.read_span()?;
        Ok(TyParam {
            hir_id,
            kind,
            flags,
            span,
        })
    }

    fn read_fn_param(&mut self) -> CodecResult<FnParam<'hir>> {
        let template_annotation = self.read_opt_expr_alloc()?;
        let hir_id = self.read_hir_id()?;
        let name = self.read_ident()?;
        let index = self.dec.read_var_u32()?;
        let ty = self.read_ty_param()?;
        let span = self.read_span()?;
        Ok(FnParam {
            template_annotation,
            hir_id,
            name,
            index,
            ty,
            span,
        })
    }

    fn read_clause_param_kind(&mut self) -> CodecResult<ClauseParamKind<'hir>> {
        match self.dec.read_u8()? {
            0 => Ok(ClauseParamKind::Type(self.read_ident()?)),
            1 => Ok(ClauseParamKind::Positional(
                self.read_ident()?,
                self.read_expr_alloc()?,
            )),
            2 => Ok(ClauseParamKind::Optional(
                self.read_ident()?,
                self.read_expr_alloc()?,
                self.read_expr_alloc()?,
            )),
            3 => Ok(ClauseParamKind::Varadic(
                self.read_ident()?,
                self.read_expr_alloc()?,
            )),
            4 => Ok(ClauseParamKind::TraitBound(
                self.read_ident()?,
                self.read_expr_alloc()?,
            )),
            5 => Ok(ClauseParamKind::Quote(Box::new(
                self.read_clause_param_kind()?,
            ))),
            tag => Err(CodecError::InvalidTag("ClauseParamKind", u32::from(tag))),
        }
    }

    fn read_clause_params(&mut self) -> CodecResult<&'hir [ClauseParam<'hir>]> {
        let len = self.read_len("clause_params")?;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            let hir_id = self.read_hir_id()?;
            let definition = self.read_opt_def_id()?;
            let name = self.read_ident()?;
            let kind = self.read_clause_param_kind()?;
            let span = self.read_span()?;
            out.push(ClauseParam {
                hir_id,
                definition,
                name,
                kind,
                span,
            });
        }
        Ok(self.arena.alloc_clause_param_slice(out))
    }

    fn read_clause_constraints(&mut self) -> CodecResult<&'hir [ClauseConstraint<'hir>]> {
        let len = self.read_len("clause_constraints")?;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            let label = self.read_opt_ident()?;
            let hir_id = self.read_hir_id()?;
            let kind = match self.dec.read_u8()? {
                0 => ClauseConstraintKind::Requires(self.read_expr_alloc()?),
                1 => ClauseConstraintKind::Ensures(self.read_expr_alloc()?),
                2 => ClauseConstraintKind::Decreases(self.read_expr_alloc()?),
                3 => ClauseConstraintKind::Outcome,
                tag => {
                    return Err(CodecError::InvalidTag(
                        "ClauseConstraintKind",
                        u32::from(tag),
                    ));
                }
            };
            let span = self.read_span()?;
            out.push(ClauseConstraint {
                label,
                hir_id,
                kind,
                span,
            });
        }
        Ok(self.arena.alloc_clause_slice(out))
    }

    fn read_opt_expr_alloc(&mut self) -> CodecResult<Option<&'hir Expr<'hir>>> {
        if self.dec.read_bool()? {
            Ok(Some(self.read_expr_alloc()?))
        } else {
            Ok(None)
        }
    }

    fn read_expr_alloc(&mut self) -> CodecResult<&'hir Expr<'hir>> {
        let expr = self.read_expr()?;
        Ok(self.arena.alloc_expr(expr))
    }

    fn read_pattern_alloc(&mut self) -> CodecResult<&'hir Pattern<'hir>> {
        let pat = self.read_pattern()?;
        Ok(self.arena.alloc_pattern(pat))
    }

    fn read_block_alloc(&mut self) -> CodecResult<&'hir Block<'hir>> {
        let hir_id = self.read_hir_id()?;
        let len = self.read_len("block stmts")?;
        let mut stmts = Vec::with_capacity(len);
        for _ in 0..len {
            stmts.push(self.read_expr()?);
        }
        let stmts = self.arena.alloc_expr_slice(stmts);
        let expr = self.read_opt_expr_alloc()?;
        let span = self.read_span()?;
        Ok(self.arena.alloc_block(Block {
            hir_id,
            stmts,
            expr,
            span,
        }))
    }

    fn read_pattern_arm(&mut self) -> CodecResult<PatternArm<'hir>> {
        let hir_id = self.read_hir_id()?;
        let pat = self.read_pattern()?;
        let guard = self.read_opt_expr_alloc()?;
        let body = self.read_expr_alloc()?;
        let span = self.read_span()?;
        Ok(PatternArm {
            hir_id,
            pat,
            guard,
            body,
            span,
        })
    }

    fn read_field_pat(&mut self) -> CodecResult<FieldPat<'hir>> {
        Ok(FieldPat {
            ident: self.read_ident()?,
            pat: self.read_pattern()?,
            span: self.read_span()?,
        })
    }

    fn read_pattern(&mut self) -> CodecResult<Pattern<'hir>> {
        let hir_id = self.read_hir_id()?;
        let span = self.read_span()?;
        let kind = match self.dec.read_u8()? {
            0 => {
                let e = self.read_expr_alloc()?;
                let len = self.read_len("code_pattern_outputs")?;
                let mut outputs = Vec::with_capacity(len);
                for _ in 0..len {
                    outputs.push(CodePatternOutput {
                        port: self.read_ident()?,
                        name: self.read_ident()?,
                        hir_id: self.read_hir_id()?,
                    });
                }
                PatternKind::CodeSplice(e, outputs)
            }
            1 => PatternKind::Then(
                self.read_pattern_alloc()?,
                self.read_expr_alloc()?,
                self.read_pattern_alloc()?,
            ),
            2 => PatternKind::Guard(self.read_pattern_alloc()?, self.read_expr_alloc()?),
            3 => PatternKind::Wild,
            4 => PatternKind::Projection(self.read_pattern_alloc()?, self.read_ident()?),
            5 => {
                let mode = match self.dec.read_u8()? {
                    0 => BindingMode::ByValue,
                    1 => BindingMode::ByRef,
                    tag => return Err(CodecError::InvalidTag("BindingMode", u32::from(tag))),
                };
                let id = self.read_ident()?;
                let sub = if self.dec.read_bool()? {
                    Some(self.read_pattern_alloc()?)
                } else {
                    None
                };
                PatternKind::Binding(mode, id, sub)
            }
            6 => PatternKind::Const(self.read_expr_alloc()?),
            7 => PatternKind::Comptime(self.read_expr_alloc()?),
            8 => {
                let len = self.read_len("tuple pattern")?;
                let mut ps = Vec::with_capacity(len);
                for _ in 0..len {
                    ps.push(self.read_pattern()?);
                }
                PatternKind::Tuple(self.arena.alloc_pattern_slice(ps))
            }
            9 => {
                let e = self.read_expr_alloc()?;
                let len = self.read_len("normal_form pattern args")?;
                let mut args = Vec::with_capacity(len);
                for _ in 0..len {
                    args.push(TypePatternArg {
                        name: self.read_opt_ident()?,
                        pattern: self.read_pattern()?,
                    });
                }
                PatternKind::NormalForm(e, self.arena.alloc_type_pattern_arg_slice(args))
            }
            10 => {
                let p = self.read_pattern_alloc()?;
                let len = self.read_len("struct pattern fields")?;
                let mut fields = Vec::with_capacity(len);
                for _ in 0..len {
                    fields.push(self.read_field_pat()?);
                }
                let rest = self.dec.read_bool()?;
                PatternKind::Struct(p, self.arena.alloc_field_pat_slice(fields), rest)
            }
            11 => {
                let len = self.read_len("list pattern")?;
                let mut ps = Vec::with_capacity(len);
                for _ in 0..len {
                    ps.push(self.read_pattern()?);
                }
                let rest = if self.dec.read_bool()? {
                    Some(self.read_pattern_alloc()?)
                } else {
                    None
                };
                PatternKind::List(self.arena.alloc_pattern_slice(ps), rest)
            }
            12 => {
                let p = self.read_pattern_alloc()?;
                let len = self.read_len("app_tuple pattern")?;
                let mut ps = Vec::with_capacity(len);
                for _ in 0..len {
                    ps.push(self.read_pattern()?);
                }
                PatternKind::AppTuple(p, self.arena.alloc_pattern_slice(ps))
            }
            13 => {
                let p = self.read_pattern_alloc()?;
                let len = self.read_len("app_struct pattern")?;
                let mut fields = Vec::with_capacity(len);
                for _ in 0..len {
                    fields.push(self.read_field_pat()?);
                }
                PatternKind::AppStruct(p, self.arena.alloc_field_pat_slice(fields))
            }
            14 => PatternKind::OptionSome(self.read_pattern_alloc()?),
            15 => PatternKind::OptionNull,
            16 => PatternKind::ErrorOk(self.read_pattern_alloc()?),
            17 => PatternKind::ErrorErr(self.read_pattern_alloc()?),
            18 => {
                let len = self.read_len("or pattern")?;
                let mut ps = Vec::with_capacity(len);
                for _ in 0..len {
                    ps.push(self.read_pattern()?);
                }
                PatternKind::Or(self.arena.alloc_pattern_slice(ps))
            }
            19 => PatternKind::Concat(self.read_pattern_alloc()?, self.read_pattern_alloc()?),
            20 => PatternKind::Typed(self.read_pattern_alloc()?, self.read_expr_alloc()?),
            21 => PatternKind::Not(self.read_pattern_alloc()?),
            22 => PatternKind::Ref(self.read_pattern_alloc()?),
            23 => {
                let a = self.read_opt_expr_alloc()?;
                let b = self.read_opt_expr_alloc()?;
                let bt = match self.dec.read_u8()? {
                    0 => BoundType::Inclusive,
                    1 => BoundType::Exclusive,
                    tag => return Err(CodecError::InvalidTag("BoundType", u32::from(tag))),
                };
                PatternKind::Range(a, b, bt)
            }
            24 => PatternKind::Async,
            25 => {
                let radix = self.dec.read_var_u32()?;
                let len = self.read_len("bitvec segments")?;
                let mut segments = Vec::with_capacity(len);
                for _ in 0..len {
                    let seg = match self.dec.read_u8()? {
                        0 => BitSegment::Literal {
                            spelling: self.dec.read_string()?,
                            span: self.read_span()?,
                        },
                        1 => BitSegment::Typed {
                            pattern: self.read_pattern_alloc()?,
                            ty: self.read_expr_alloc()?,
                        },
                        2 => BitSegment::Computed(self.read_expr_alloc()?),
                        tag => return Err(CodecError::InvalidTag("BitSegment", u32::from(tag))),
                    };
                    segments.push(seg);
                }
                PatternKind::BitVec { radix, segments }
            }
            26 => PatternKind::Invalid,
            tag => return Err(CodecError::InvalidTag("PatternKind", u32::from(tag))),
        };
        Ok(Pattern { hir_id, kind, span })
    }

    fn read_code_subs(&mut self) -> CodecResult<Vec<CodeSubstitution<'hir>>> {
        let len = self.read_len("code_subs")?;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            out.push(CodeSubstitution {
                port: self.read_ident()?,
                binding: self.read_expr_alloc()?,
            });
        }
        Ok(out)
    }

    fn read_code_ctx_bindings(&mut self) -> CodecResult<Vec<CodeContextBinding<'hir>>> {
        let len = self.read_len("code_ctx_bindings")?;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            out.push(CodeContextBinding {
                hir_id: self.read_hir_id()?,
                name: self.read_ident()?,
                ty: self.read_expr_alloc()?,
                default: self.read_opt_expr_alloc()?,
            });
        }
        Ok(out)
    }

    fn read_expr(&mut self) -> CodecResult<Expr<'hir>> {
        let hir_id = self.read_hir_id()?;
        let span = self.read_span()?;
        let kind = match self.dec.read_u8()? {
            0 => ExprKind::DeliveredType(Arc::new(self.dec.read_term()?)),
            1 => ExprKind::ConstantObjectEntry(
                self.read_expr_alloc()?,
                self.dec.read_var_u32()? as usize,
            ),
            2 => ExprKind::Lit(self.read_lit()?),
            3 => ExprKind::CodeQuote(self.read_expr_alloc()?, self.read_code_subs()?),
            4 => ExprKind::CodePatternQuote(self.read_pattern_alloc()?, self.read_code_subs()?),
            5 => ExprKind::CodeSplice(self.read_expr_alloc()?, self.read_code_subs()?),
            6 => ExprKind::ContextualExprType(
                self.read_code_ctx_bindings()?,
                self.read_expr_alloc()?,
            ),
            7 => ExprKind::ContextualPatternType(
                self.read_expr_alloc()?,
                self.read_code_ctx_bindings()?,
            ),
            8 => ExprKind::LiteralConversion {
                literal: self.read_expr_alloc()?,
                suffix: self.read_ident()?,
            },
            9 => ExprKind::Path(self.read_path()?),
            10 => ExprKind::UnresolvedIdent(self.read_sym()?),
            11 => ExprKind::TacticParameter(self.dec.read_var_u32()? as usize),
            12 => ExprKind::TacticArgument(self.read_expr_alloc()?),
            13 => ExprKind::PostLambdaBody(self.read_body_id()?),
            14 => ExprKind::ResolvedLocal(self.read_sym()?, self.read_hir_id()?),
            15 => ExprKind::ResolvedFnParam(self.read_sym()?, self.read_hir_id()?),
            16 => ExprKind::ResolvedClauseParam(self.read_sym()?, self.read_def_id()?),
            17 => ExprKind::ResolvedDef {
                name: self.read_sym()?,
                has_clause_param: self.dec.read_bool()?,
                def_id: self.read_def_id()?,
            },
            18 => ExprKind::ResolvedLoopLabel(self.read_sym()?, self.read_hir_id()?),
            19 => ExprKind::SelfValue,
            20 => ExprKind::Index(self.read_expr_alloc()?, self.read_args()?),
            21 => ExprKind::Range {
                start: self.read_opt_expr_alloc()?,
                end: self.read_opt_expr_alloc()?,
                inclusive: self.dec.read_bool()?,
            },
            22 => ExprKind::Application(self.read_expr_alloc()?, self.read_args()?),
            23 => ExprKind::ExtendedApplication(self.read_expr_alloc()?, self.read_args()?),
            24 => {
                let len = self.read_len("collected_properties")?;
                let mut fields = Vec::with_capacity(len);
                for _ in 0..len {
                    fields.push(FieldExpr {
                        ident: self.read_ident()?,
                        expr: self.read_expr_alloc()?,
                        span: self.read_span()?,
                    });
                }
                ExprKind::CollectedProperties(self.arena.alloc_field_expr_slice(fields))
            }
            25 => ExprKind::NFApplication(self.read_expr_alloc()?, self.read_args()?),
            26 => ExprKind::Binary(
                self.read_bin_op()?,
                self.read_expr_alloc()?,
                self.read_expr_alloc()?,
            ),
            27 => ExprKind::Unary(self.read_un_op()?, self.read_expr_alloc()?),
            28 => ExprKind::If(
                self.read_expr_alloc()?,
                self.read_block_alloc()?,
                self.read_opt_expr_alloc()?,
            ),
            29 => {
                let len = self.read_len("when arms")?;
                let mut arms = Vec::with_capacity(len);
                for _ in 0..len {
                    arms.push(CondictionArm {
                        hir_id: self.read_hir_id()?,
                        cond: self.read_opt_expr_alloc()?,
                        body: self.read_expr_alloc()?,
                        span: self.read_span()?,
                    });
                }
                ExprKind::When(self.arena.alloc_cond_arm_slice(arms))
            }
            30 => ExprKind::Block(self.read_block_alloc()?),
            31 => ExprKind::UnsafeBlock(self.read_block_alloc()?),
            32 => ExprKind::Loop(self.read_block_alloc()?),
            33 => {
                let s = self.read_expr_alloc()?;
                let len = self.read_len("match arms")?;
                let mut arms = Vec::with_capacity(len);
                for _ in 0..len {
                    arms.push(self.read_pattern_arm()?);
                }
                ExprKind::Match(s, self.arena.alloc_arm_slice(arms))
            }
            34 => ExprKind::EffectRequest(self.read_expr_alloc()?),
            35 => {
                let s = self.read_expr_alloc()?;
                let len = self.read_len("effect handle arms")?;
                let mut arms = Vec::with_capacity(len);
                for _ in 0..len {
                    arms.push(self.read_pattern_arm()?);
                }
                ExprKind::EffectHandle(s, self.arena.alloc_arm_slice(arms))
            }
            36 => ExprKind::HandlerApplication(self.read_expr_alloc()?, self.read_expr_alloc()?),
            37 => ExprKind::Assign(self.read_expr_alloc()?, self.read_expr_alloc()?),
            38 => ExprKind::AssignOp(
                self.read_bin_op()?,
                self.read_expr_alloc()?,
                self.read_expr_alloc()?,
            ),
            39 => ExprKind::Assumes(self.read_expr_alloc()?),
            40 => ExprKind::Asserts(self.read_expr_alloc()?),
            41 => ExprKind::Invariant(self.read_expr_alloc()?),
            42 => ExprKind::Decreases(self.read_expr_alloc()?),
            43 => ExprKind::Defer(self.read_expr_alloc()?),
            44 => ExprKind::InlineControl(self.read_expr_alloc()?),
            45 => ExprKind::RefinedType {
                requirement: self.read_expr_alloc()?,
                base: self.read_expr_alloc()?,
            },
            46 => ExprKind::RefinementSubject,
            47 => ExprKind::Return(self.read_opt_expr_alloc()?),
            48 => ExprKind::OptionPropagate(self.read_expr_alloc()?),
            49 => ExprKind::Resume(self.read_opt_expr_alloc()?),
            50 => ExprKind::Break(self.read_ident()?),
            51 => ExprKind::BreakTo(self.read_hir_id()?),
            52 => ExprKind::Continue(self.read_ident()?),
            53 => ExprKind::ContinueTo(self.read_hir_id()?),
            54 => ExprKind::Projection(self.read_expr_alloc()?, self.read_ident()?),
            55 => {
                let len = self.read_len("tuple expr")?;
                let mut es = Vec::with_capacity(len);
                for _ in 0..len {
                    es.push(self.read_expr()?);
                }
                ExprKind::Tuple(self.arena.alloc_expr_slice(es))
            }
            56 => {
                let len = self.read_len("list expr")?;
                let mut es = Vec::with_capacity(len);
                for _ in 0..len {
                    es.push(self.read_expr()?);
                }
                ExprKind::List(self.arena.alloc_expr_slice(es))
            }
            57 => {
                let len = self.read_len("object entries")?;
                let mut entries = Vec::with_capacity(len);
                for _ in 0..len {
                    let entry = match self.dec.read_u8()? {
                        0 => ObjectEntry::Value(self.read_expr_alloc()?),
                        1 => ObjectEntry::Property(FieldExpr {
                            ident: self.read_ident()?,
                            expr: self.read_expr_alloc()?,
                            span: self.read_span()?,
                        }),
                        tag => return Err(CodecError::InvalidTag("ObjectEntry", u32::from(tag))),
                    };
                    entries.push(entry);
                }
                ExprKind::Object(entries)
            }
            58 => ExprKind::Ref(self.read_expr_alloc()?),
            59 => ExprKind::Deref(self.read_expr_alloc()?),
            60 => ExprKind::ErrorNew(self.read_expr_alloc()?),
            61 => ExprKind::ErrorPropagate(self.read_expr_alloc()?),
            62 => {
                let value = self.read_expr_alloc()?;
                let before = if self.dec.read_bool()? {
                    Some(self.arena.alloc_arm(self.read_pattern_arm()?))
                } else {
                    None
                };
                let len = self.read_len("error_handle arms")?;
                let mut arms = Vec::with_capacity(len);
                for _ in 0..len {
                    arms.push(self.read_pattern_arm()?);
                }
                let after = if self.dec.read_bool()? {
                    Some(self.arena.alloc_arm(self.read_pattern_arm()?))
                } else {
                    None
                };
                ExprKind::ErrorHandle {
                    value,
                    before,
                    arms: self.arena.alloc_arm_slice(arms),
                    after,
                }
            }
            63 => {
                let len = self.read_len("closure params")?;
                let mut params = Vec::with_capacity(len);
                for _ in 0..len {
                    params.push(ClosureParam {
                        hir_id: self.read_hir_id()?,
                        pat: self.read_pattern()?,
                        ty: self.read_opt_expr_alloc()?,
                        span: self.read_span()?,
                    });
                }
                let ret = self.read_opt_expr_alloc()?;
                let body_id = self.read_body_id()?;
                ExprKind::Closure(self.arena.alloc_closure_param_slice(params), ret, body_id)
            }
            64 => ExprKind::Cast(self.read_expr_alloc()?, self.read_expr_alloc()?),
            65 => ExprKind::DynCast(self.read_expr_alloc()?, self.read_expr_alloc()?),
            66 => {
                let decl = LetDecl {
                    hir_id: self.read_hir_id()?,
                    mutable: self.dec.read_bool()?,
                    comptime: self.dec.read_bool()?,
                    pattern: self.read_pattern()?,
                    guard: self.read_opt_expr_alloc()?,
                    otherwise: self.read_opt_expr_alloc()?,
                    ty: self.read_opt_expr_alloc()?,
                    init: self.read_opt_expr_alloc()?,
                    span: self.read_span()?,
                };
                ExprKind::Let(self.arena.alloc_let_decl(decl))
            }
            67 => ExprKind::Semi(self.read_expr_alloc()?),
            68 => ExprKind::Item(self.read_owner_id()?),
            69 => ExprKind::Undefined,
            70 => ExprKind::Null,
            71 => ExprKind::Unit,
            72 => ExprKind::For {
                label: self.read_opt_ident()?,
                pat: self.read_pattern_alloc()?,
                guard: self.read_opt_expr_alloc()?,
                iter: self.read_expr_alloc()?,
                body: self.read_block_alloc()?,
            },
            73 => ExprKind::InlineIf {
                cond: self.read_expr_alloc()?,
                then_expr: self.read_expr_alloc()?,
                else_expr: self.read_opt_expr_alloc()?,
            },
            74 => {
                let len = self.read_len("inline_match arms")?;
                let mut arms = Vec::with_capacity(len);
                for _ in 0..len {
                    arms.push(self.read_pattern_arm()?);
                }
                ExprKind::InlineMatch(self.arena.alloc_arm_slice(arms))
            }
            75 => ExprKind::InlineFor {
                label: self.read_opt_ident()?,
                pat: self.read_pattern_alloc()?,
                iter: self.read_expr_alloc()?,
                body: self.read_expr_alloc()?,
            },
            76 => ExprKind::TyPtr(self.read_expr_alloc()?),
            77 => ExprKind::TyClosure(self.read_expr_alloc()?, self.read_expr_alloc()?),
            78 => {
                let len = self.read_len("closure env bindings")?;
                let mut bindings = Vec::with_capacity(len);
                for _ in 0..len {
                    bindings.push(ClosureEnvironmentBinding {
                        name: self.read_ident()?,
                        ty: self.read_expr_alloc()?,
                        value: self.read_opt_expr_alloc()?,
                    });
                }
                ExprKind::TyClosureEnvironment(
                    self.arena.alloc_closure_environment_binding_slice(bindings),
                )
            }
            79 => ExprKind::TyOptional(self.read_expr_alloc()?),
            80 => ExprKind::TyTraitObject(self.read_expr_alloc()?),
            81 => ExprKind::LiftType(self.read_expr_alloc()?),
            82 => {
                let len = self.read_len("ty_fn params")?;
                let mut params = Vec::with_capacity(len);
                for _ in 0..len {
                    params.push(self.read_ty_param()?);
                }
                ExprKind::TyFn(self.arena.alloc_ty_param_slice(params))
            }
            83 => {
                let len = self.read_len("ty_comptime_fn params")?;
                let mut params = Vec::with_capacity(len);
                for _ in 0..len {
                    params.push(self.read_ty_param()?);
                }
                ExprKind::TyComptimeFn(self.arena.alloc_ty_param_slice(params))
            }
            84 => {
                let bits = self.dec.read_u8()?;
                let mods = FnTypeModifiers {
                    is_pure: (bits & (1 << 0)) != 0,
                    is_comptime: (bits & (1 << 1)) != 0,
                    is_inline: (bits & (1 << 2)) != 0,
                    is_unsafe: (bits & (1 << 3)) != 0,
                    is_spec: (bits & (1 << 4)) != 0,
                    is_verified: (bits & (1 << 5)) != 0,
                };
                let len = self.read_len("ty_modified_fn params")?;
                let mut params = Vec::with_capacity(len);
                for _ in 0..len {
                    params.push(self.read_ty_param()?);
                }
                ExprKind::TyModifiedFn(mods, self.arena.alloc_ty_param_slice(params))
            }
            85 => {
                let len = self.read_len("ty_nf_fn params")?;
                let mut params = Vec::with_capacity(len);
                for _ in 0..len {
                    params.push(self.read_ty_param()?);
                }
                ExprKind::TyNFFn(self.arena.alloc_ty_param_slice(params))
            }
            86 => ExprKind::TyFnArrow(self.read_expr_alloc()?, self.read_expr_alloc()?),
            87 => ExprKind::ReachabilityType,
            88 => ExprKind::ErrorQualifiedType(self.read_expr_alloc()?, self.read_expr_alloc()?),
            89 => ExprKind::EffectQualifiedType(self.read_expr_alloc()?, self.read_expr_alloc()?),
            90 => ExprKind::TyPlaceholder,
            91 => ExprKind::TyNoReturn,
            92 => ExprKind::TyVoid,
            93 => ExprKind::TyAny,
            94 => ExprKind::TyType,
            95 => ExprKind::TySelf,
            96 => ExprKind::TermTypedWith,
            97 => ExprKind::TraitBound(self.read_expr_alloc()?, self.read_expr_alloc()?),
            98 => ExprKind::LambdaBound,
            99 => ExprKind::TermTraitBound,
            100 => ExprKind::Implication,
            101 => ExprKind::Subtype,
            102 => ExprKind::Forall,
            103 => ExprKind::Exist,
            104 => ExprKind::Builtin(self.read_sym()?),
            105 => ExprKind::TakeOld(self.read_expr_alloc()?),
            106 => ExprKind::TakeBitVec(self.read_expr_alloc()?),
            107 => ExprKind::TakeTagName(self.read_expr_alloc()?),
            108 => ExprKind::TakeAttribute(self.read_expr_alloc()?),
            109 => ExprKind::TakeIntrinsic(self.read_expr_alloc()?),
            110 => ExprKind::TakeTupleEnumerate(self.read_expr_alloc()?),
            111 => ExprKind::TakeTupleIndexed(self.read_expr_alloc()?),
            112 => ExprKind::TypeOf(self.read_expr_alloc()?),
            113 => ExprKind::MultiDeref(self.read_expr_alloc()?),
            114 => ExprKind::Invalid,
            tag => return Err(CodecError::InvalidTag("ExprKind", u32::from(tag))),
        };
        Ok(Expr { hir_id, kind, span })
    }

    fn read_fn_modifiers(&mut self) -> CodecResult<FnModifiers> {
        let bits = self.dec.read_u16()?;
        Ok(FnModifiers {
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
        })
    }

    fn read_fn_sig(&mut self) -> CodecResult<FnSig<'hir>> {
        let len = self.read_len("fn_sig params")?;
        let mut params = Vec::with_capacity(len);
        for _ in 0..len {
            params.push(self.read_fn_param()?);
        }
        let return_ty = self.read_opt_expr_alloc()?;
        let return_bind = self.read_opt_ident()?;
        let return_binding = if self.dec.read_bool()? {
            Some(self.read_hir_id()?)
        } else {
            None
        };
        let modifiers = self.read_fn_modifiers()?;
        let clause_params = self.read_clause_params()?;
        let clause_constraints = self.read_clause_constraints()?;
        let span = self.read_span()?;
        Ok(FnSig {
            params: self.arena.alloc_fn_param_slice(params),
            return_ty,
            return_bind,
            return_binding,
            modifiers,
            clause_params,
            clause_constraints,
            span,
        })
    }

    fn read_field_defs(&mut self) -> CodecResult<&'hir [FieldDef<'hir>]> {
        let len = self.read_len("field_defs")?;
        let mut fields = Vec::with_capacity(len);
        for _ in 0..len {
            fields.push(FieldDef {
                hir_id: self.read_hir_id()?,
                ident: self.read_ident()?,
                ty: self.read_expr_alloc()?,
                default: self.read_opt_expr_alloc()?,
                span: self.read_span()?,
            });
        }
        Ok(self.arena.alloc_field_def_slice(fields))
    }

    fn read_variants(&mut self) -> CodecResult<&'hir [Variant<'hir>]> {
        let len = self.read_len("variants")?;
        let mut variants = Vec::with_capacity(len);
        for _ in 0..len {
            let hir_id = self.read_hir_id()?;
            let ident = self.read_ident()?;
            let kind = match self.dec.read_u8()? {
                0 => VariantKind::Unit,
                1 => VariantKind::Pattern(self.read_pattern_alloc()?),
                2 => VariantKind::Const(self.read_expr_alloc()?),
                3 => {
                    let n = self.read_len("tuple variant fields")?;
                    let mut es = Vec::with_capacity(n);
                    for _ in 0..n {
                        es.push(self.read_expr()?);
                    }
                    VariantKind::Tuple(self.arena.alloc_expr_slice(es))
                }
                4 => VariantKind::Struct(self.read_field_defs()?),
                5 => VariantKind::SubEnum(self.read_variants()?),
                tag => return Err(CodecError::InvalidTag("VariantKind", u32::from(tag))),
            };
            let span = self.read_span()?;
            variants.push(Variant {
                hir_id,
                ident,
                kind,
                span,
            });
        }
        Ok(self.arena.alloc_variant_slice(variants))
    }

    fn read_use_path(&mut self) -> CodecResult<UsePath<'hir>> {
        let path = self.read_path()?;
        let kind = match self.dec.read_u8()? {
            0 => UseKind::Simple,
            1 => UseKind::Glob,
            2 => {
                let len = self.read_len("use multi")?;
                let mut ids = Vec::with_capacity(len);
                for _ in 0..len {
                    ids.push(self.read_ident()?);
                }
                UseKind::Multi(self.arena.alloc_ident_slice(ids))
            }
            3 => {
                let len = self.read_len("use group")?;
                let mut paths = Vec::with_capacity(len);
                for _ in 0..len {
                    paths.push(self.read_use_path()?);
                }
                UseKind::Group(self.arena.alloc_use_path_slice(paths))
            }
            4 => UseKind::Alias(self.read_ident()?),
            tag => return Err(CodecError::InvalidTag("UseKind", u32::from(tag))),
        };
        let span = self.read_span()?;
        Ok(UsePath { path, kind, span })
    }

    fn read_ft_inputs(&mut self) -> CodecResult<Vec<FunctionTemplateInput>> {
        let len = self.read_len("ft_inputs")?;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            let name = self.read_ident()?;
            let binding = self.read_hir_id()?;
            let formal = if self.dec.read_bool()? {
                Some(self.read_hir_id()?)
            } else {
                None
            };
            out.push(FunctionTemplateInput {
                name,
                binding,
                formal,
            });
        }
        Ok(out)
    }

    fn read_ft_clauses(&mut self) -> CodecResult<Vec<FunctionTemplateClause>> {
        let len = self.read_len("ft_clauses")?;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            out.push(FunctionTemplateClause {
                formal: self.read_def_id()?,
                binding: self.read_def_id()?,
            });
        }
        Ok(out)
    }

    fn read_ft_interface(&mut self) -> CodecResult<FunctionTemplateInterface<'hir>> {
        Ok(FunctionTemplateInterface {
            parameter: self.read_hir_id()?,
            ty: self.read_expr_alloc()?,
        })
    }

    fn read_owner_vec(&mut self) -> CodecResult<Vec<OwnerId>> {
        let len = self.read_len("owner_vec")?;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            out.push(self.read_owner_id()?);
        }
        Ok(out)
    }

    fn read_owner_info(&mut self) -> CodecResult<OwnerInfo<'hir>> {
        let owner_id = self.read_owner_id()?;
        let ident = self.read_ident()?;
        let span = self.read_span()?;
        let kind = self.read_item_kind()?;
        let mut nodes = OwnerNodes::new();
        if let ItemKind::Struct(def) = &kind {
            for field in def.fields {
                nodes.insert(
                    field.hir_id.local_id,
                    ItemLocalId::ZERO,
                    Node::FieldDef(field),
                );
            }
        }
        let item = self.arena.alloc_item(Item {
            owner_id,
            ident,
            kind,
            span,
        });
        Ok(OwnerInfo {
            node: OwnerNode::Item(item),
            nodes,
        })
    }

    fn read_item_kind(&mut self) -> CodecResult<ItemKind<'hir>> {
        match self.dec.read_u8()? {
            0 => Ok(ItemKind::Fn(self.read_fn_sig()?, self.read_body_id()?)),
            1 => {
                let template = self.read_expr_alloc()?;
                let signature = if self.dec.read_bool()? {
                    Some(self.read_fn_sig()?)
                } else {
                    None
                };
                let explicit_parameters = if self.dec.read_bool()? {
                    let len = self.read_len("explicit_parameters")?;
                    let mut ps = Vec::with_capacity(len);
                    for _ in 0..len {
                        ps.push(self.read_fn_param()?);
                    }
                    Some(self.arena.alloc_fn_param_slice(ps))
                } else {
                    None
                };
                let parameters = self.read_ft_inputs()?;
                let clause_bindings = self.read_ft_clauses()?;
                let body_interface = if self.dec.read_bool()? {
                    Some(self.read_ft_interface()?)
                } else {
                    None
                };
                let body_ports = self.read_ft_inputs()?;
                let modifiers = self.read_fn_modifiers()?;
                let body = self.read_body_id()?;
                Ok(ItemKind::FunctionTemplateInstance {
                    template,
                    signature,
                    explicit_parameters,
                    parameters,
                    clause_bindings,
                    body_interface,
                    body_ports,
                    modifiers,
                    body,
                })
            }
            2 => {
                let template = self.read_expr_alloc()?;
                let interface = if self.dec.read_bool()? {
                    Some(TestTemplateInterface {
                        parameter: self.read_hir_id()?,
                        ty: self.read_expr_alloc()?,
                    })
                } else {
                    None
                };
                let len = self.read_len("test_template ports")?;
                let mut ports = Vec::with_capacity(len);
                for _ in 0..len {
                    let name = self.read_ident()?;
                    let binding = self.read_hir_id()?;
                    let formal = if self.dec.read_bool()? {
                        Some(self.read_hir_id()?)
                    } else {
                        None
                    };
                    ports.push(TestTemplatePort {
                        name,
                        binding,
                        formal,
                    });
                }
                let body = self.read_body_id()?;
                Ok(ItemKind::TestTemplateInstance {
                    template,
                    interface,
                    ports,
                    body,
                })
            }
            3 => Ok(ItemKind::Case(self.read_fn_sig()?, self.read_body_id()?)),
            4 => Ok(ItemKind::FnDeclaration(self.read_fn_sig()?)),
            5 => {
                let sig = self.read_fn_sig()?;
                let bits = self.dec.read_u8()?;
                let mods = EffectModifiers {
                    is_async: (bits & (1 << 0)) != 0,
                    is_inline: (bits & (1 << 1)) != 0,
                    is_direct_passing: (bits & (1 << 2)) != 0,
                };
                Ok(ItemKind::Effect(sig, mods))
            }
            6 => Ok(ItemKind::EffectGroup(EffectGroupDef {
                operations: self.read_owner_vec()?,
                clause_params: self.read_clause_params()?,
                clause_constraints: self.read_clause_constraints()?,
            })),
            7 => {
                let len = self.read_len("associated params")?;
                let mut params = Vec::with_capacity(len);
                for _ in 0..len {
                    params.push(self.read_fn_param()?);
                }
                Ok(ItemKind::Associated(AssociatedDecl {
                    parameters: self.arena.alloc_fn_param_slice(params),
                    ty: self.read_expr_alloc()?,
                    default: self.read_opt_expr_alloc()?,
                    clause_params: self.read_clause_params()?,
                    clause_constraints: self.read_clause_constraints()?,
                }))
            }
            8 => Ok(ItemKind::Struct(StructDef {
                fields: self.read_field_defs()?,
                clause_params: self.read_clause_params()?,
                clause_constraints: self.read_clause_constraints()?,
                nested_items: self.read_owner_vec()?,
            })),
            9 => {
                let is_intrinsic = self.dec.read_bool()?;
                let variants = self.read_variants()?;
                let cfg_len = self.read_len("enum configurations")?;
                let mut configurations = Vec::with_capacity(cfg_len);
                for _ in 0..cfg_len {
                    configurations.push(Configuration {
                        ident: self.read_ident()?,
                        value: self.read_expr_alloc()?,
                        span: self.read_span()?,
                    });
                }
                let clause_params = self.read_clause_params()?;
                let clause_constraints = self.read_clause_constraints()?;
                let nested_items = self.read_owner_vec()?;
                Ok(ItemKind::Enum(EnumDef {
                    is_intrinsic,
                    variants,
                    configurations,
                    clause_params,
                    clause_constraints,
                    nested_items,
                }))
            }
            10 => Ok(ItemKind::Mod(ModDef {
                items: self.read_owner_vec()?,
            })),
            11 => {
                let generation_trait = self.read_opt_expr_alloc()?;
                let phase = match self.dec.read_u8()? {
                    0 => ImplementationPhase::Runtime,
                    1 => ImplementationPhase::Comptime,
                    tag => {
                        return Err(CodecError::InvalidTag(
                            "ImplementationPhase",
                            u32::from(tag),
                        ));
                    }
                };
                let self_ty = self.read_expr_alloc()?;
                let trait_ref = self.read_opt_expr_alloc()?;
                let clause_params = self.read_clause_params()?;
                let clause_constraints = self.read_clause_constraints()?;
                let items = self.read_owner_vec()?;
                Ok(ItemKind::Impl(ImplDef {
                    generation_trait,
                    phase,
                    self_ty,
                    trait_ref,
                    clause_params,
                    clause_constraints,
                    items,
                }))
            }
            12 => Ok(ItemKind::Trait(TraitDef {
                comptime_only: self.dec.read_bool()?,
                super_traits: self.read_opt_expr_alloc()?,
                clause_params: self.read_clause_params()?,
                clause_constraints: self.read_clause_constraints()?,
                items: self.read_owner_vec()?,
            })),
            13 => {
                let len = self.read_len("deriver params")?;
                let mut params = Vec::with_capacity(len);
                for _ in 0..len {
                    params.push(self.read_fn_param()?);
                }
                Ok(ItemKind::Deriver(DeriverDef {
                    parameters: self.arena.alloc_fn_param_slice(params),
                    trait_ref: self.read_expr_alloc()?,
                    clause_params: self.read_clause_params()?,
                    clause_constraints: self.read_clause_constraints()?,
                    body: self.read_body_id()?,
                }))
            }
            14 => {
                let phase = match self.dec.read_u8()? {
                    0 => ImplementationPhase::Runtime,
                    1 => ImplementationPhase::Comptime,
                    tag => {
                        return Err(CodecError::InvalidTag(
                            "ImplementationPhase",
                            u32::from(tag),
                        ));
                    }
                };
                Ok(ItemKind::Derive(DeriveRequest {
                    phase,
                    trait_ref: self.read_expr_alloc()?,
                    self_ty: self.read_expr_alloc()?,
                    strategy: self.read_opt_expr_alloc()?,
                    clause_params: self.read_clause_params()?,
                    clause_constraints: self.read_clause_constraints()?,
                }))
            }
            15 => Ok(ItemKind::TypeAlias(
                self.read_expr_alloc()?,
                self.read_clause_params()?,
                self.read_clause_constraints()?,
            )),
            16 => Ok(ItemKind::Newtype(
                self.read_expr_alloc()?,
                self.read_clause_params()?,
                self.read_clause_constraints()?,
            )),
            17 => Ok(ItemKind::Use(self.read_use_path()?)),
            18 => Ok(ItemKind::Const(
                self.read_expr_alloc()?,
                self.read_expr_alloc()?,
            )),
            19 => Ok(ItemKind::Static(
                self.read_expr_alloc()?,
                self.read_opt_expr_alloc()?,
            )),
            20 => Ok(ItemKind::Invalid),
            tag => Err(CodecError::InvalidTag("ItemKind", u32::from(tag))),
        }
    }

    fn read_body(&mut self) -> CodecResult<Body<'hir>> {
        let len = self.read_len("body params")?;
        let mut params = Vec::with_capacity(len);
        for _ in 0..len {
            params.push(BodyParam {
                hir_id: self.read_hir_id()?,
                name: self.read_ident()?,
                ty: self.read_ty_param()?,
                span: self.read_span()?,
            });
        }
        let value = self.read_expr_alloc()?;
        Ok(Body {
            params: self.arena.alloc_param_slice(params),
            value,
        })
    }
}

/// Peek the `source_end_pos` stored in a `FLHB` header without decoding the payload.
pub fn peek_hir_base_source_end_pos(bytes: &[u8]) -> CodecResult<u32> {
    if bytes.len() < 12 {
        return Err(CodecError::UnexpectedEof);
    }
    if bytes[0..4] != MAGIC {
        return Err(CodecError::InvalidValue("invalid FLHB magic"));
    }
    let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if version != VERSION {
        return Err(CodecError::InvalidValue("unsupported FLHB version"));
    }
    Ok(u32::from_le_bytes([
        bytes[8], bytes[9], bytes[10], bytes[11],
    ]))
}

/// Decode an upstream [`Package`] prefix from a `FLHB` v1 byte buffer directly
/// into `arena`. Cold opaque runtime bodies stay indexed in [`LazyHirBodies`]
/// unless `materialize_all_bodies` is `true`.
pub fn decode_hir_base<'hir>(
    bytes: Arc<[u8]>,
    arena: &'hir HirArena,
    expected_source_end_pos: Option<u32>,
    materialize_all_bodies: bool,
) -> CodecResult<Package<'hir>> {
    let mut dec = Decoder::new(&bytes);
    let magic = dec.read_raw_bytes(4)?;
    if magic != MAGIC {
        return Err(CodecError::InvalidValue("invalid FLHB magic"));
    }
    let version = dec.read_u32()?;
    if version != VERSION {
        return Err(CodecError::InvalidValue("unsupported FLHB version"));
    }
    let source_end_pos = dec.read_u32()?;
    if let Some(expected) = expected_source_end_pos
        && source_end_pos != expected
    {
        return Err(CodecError::InvalidValue("FLHB source_end_pos mismatch"));
    }

    // 1. Symbol table
    let sym_len = dec.read_var_u32()? as usize;
    if sym_len > MAX_COLLECTION_LEN {
        return Err(CodecError::InvalidValue("FLHB symbol table too large"));
    }
    let mut symbols_vec = Vec::with_capacity(sym_len);
    for _ in 0..sym_len {
        let s = dec.read_str()?;
        symbols_vec.push(Symbol::intern(s));
    }
    let symbols: Arc<[Symbol]> = symbols_vec.into();

    // 2. TraitSourcePlan table
    let tp_len = dec.read_var_u32()? as usize;
    if tp_len > MAX_COLLECTION_LEN {
        return Err(CodecError::InvalidValue("FLHB trait plan table too large"));
    }
    let mut trait_plans = Vec::with_capacity(tp_len);
    for _ in 0..tp_len {
        let name_len = dec.read_var_u32()? as usize;
        let mut names = Vec::with_capacity(name_len);
        for _ in 0..name_len {
            let sym_idx = dec.read_var_u32()? as usize;
            let name = *symbols
                .get(sym_idx)
                .ok_or(CodecError::InvalidValue("trait plan symbol OOB"))?;
            let fallback = match dec.read_u8()? {
                0 => Ok(Some(DefId::new(dec.read_var_u32()?, dec.read_var_u32()?))),
                1 => Ok(None),
                2 => Err(dec.read_string()?),
                tag => {
                    return Err(CodecError::InvalidTag(
                        "TraitSourceFallback",
                        u32::from(tag),
                    ));
                }
            };
            let ambiguous_traits = if dec.read_bool()? {
                let dlen = dec.read_var_u32()? as usize;
                let mut defs = Vec::with_capacity(dlen);
                for _ in 0..dlen {
                    defs.push(DefId::new(dec.read_var_u32()?, dec.read_var_u32()?));
                }
                Some(defs)
            } else {
                None
            };
            let pe_len = dec.read_var_u32()? as usize;
            let mut pending_exports = Vec::with_capacity(pe_len);
            for _ in 0..pe_len {
                pending_exports.push((dec.read_var_u32()?, dec.read_var_u32()?));
            }
            names.push(TraitSourceName {
                name,
                fallback,
                ambiguous_traits,
                pending_exports,
            });
        }
        let pe_len = dec.read_var_u32()? as usize;
        let mut pending_exports = Vec::with_capacity(pe_len);
        for _ in 0..pe_len {
            pending_exports.push((dec.read_var_u32()?, dec.read_var_u32()?));
        }
        trait_plans.push(Arc::new(TraitSourcePlan {
            names,
            pending_exports,
        }));
    }

    // 3. DefPairList table
    let dpl_len = dec.read_var_u32()? as usize;
    if dpl_len > MAX_COLLECTION_LEN {
        return Err(CodecError::InvalidValue("FLHB def pair table too large"));
    }
    let mut def_pair_lists: Vec<Arc<[(DefId, DefId)]>> = Vec::with_capacity(dpl_len);
    for _ in 0..dpl_len {
        let len = dec.read_var_u32()? as usize;
        let mut list = Vec::with_capacity(len);
        for _ in 0..len {
            let a = DefId::new(dec.read_var_u32()?, dec.read_var_u32()?);
            let b = DefId::new(dec.read_var_u32()?, dec.read_var_u32()?);
            list.push((a, b));
        }
        def_pair_lists.push(list.into());
    }

    // 4. DefList table
    let dl_len = dec.read_var_u32()? as usize;
    if dl_len > MAX_COLLECTION_LEN {
        return Err(CodecError::InvalidValue("FLHB def list table too large"));
    }
    let mut def_lists: Vec<Arc<[DefId]>> = Vec::with_capacity(dl_len);
    for _ in 0..dl_len {
        let len = dec.read_var_u32()? as usize;
        let mut list = Vec::with_capacity(len);
        for _ in 0..len {
            list.push(DefId::new(dec.read_var_u32()?, dec.read_var_u32()?));
        }
        def_lists.push(list.into());
    }

    let mut r = HirReader {
        dec,
        arena,
        symbols: &symbols,
        trait_plans: &trait_plans,
        def_pair_lists: &def_pair_lists,
        def_lists: &def_lists,
    };

    // 5. Owners
    let owners_len = r.read_len("owners")?;
    let mut owners: IndexVec<LocalDefId, Option<OwnerInfo<'hir>>> = IndexVec::new();
    for _ in 0..owners_len {
        if r.dec.read_bool()? {
            owners.push(Some(r.read_owner_info()?));
        } else {
            owners.push(None);
        }
    }

    let root_mod = r.read_owner_id()?;
    let next_definition_index = r.dec.read_var_u32()?;

    let defs_len = r.read_len("definitions")?;
    let mut definitions = FxHashMap::with_capacity_and_hasher(defs_len, Default::default());
    for _ in 0..defs_len {
        definitions.insert(r.read_def_id()?, r.read_owner_id()?);
    }

    let odefs_len = r.read_len("owner_definitions")?;
    let mut owner_definitions = FxHashMap::with_capacity_and_hasher(odefs_len, Default::default());
    for _ in 0..odefs_len {
        owner_definitions.insert(r.read_owner_id()?, r.read_def_id()?);
    }

    let cdefs_len = r.read_len("clause_definitions")?;
    let mut clause_definitions = FxHashMap::with_capacity_and_hasher(cdefs_len, Default::default());
    for _ in 0..cdefs_len {
        clause_definitions.insert(r.read_def_id()?, r.dec.read_var_u32()? as usize);
    }

    let ps_len = r.read_len("pending_semantics")?;
    let mut pending_semantics = Vec::with_capacity(ps_len);
    for _ in 0..ps_len {
        pending_semantics.push((r.read_span()?, r.dec.read_string()?));
    }

    let da_len = r.read_len("definition_attributes")?;
    let mut definition_attributes = Vec::with_capacity(da_len);
    for _ in 0..da_len {
        let target = match r.dec.read_u8()? {
            0 => AttributeTarget::Definition(r.read_owner_id()?),
            1 => AttributeTarget::Member(r.read_hir_id()?),
            tag => return Err(CodecError::InvalidTag("AttributeTarget", u32::from(tag))),
        };
        let lexical_owner = r.read_owner_id()?;
        let expression = r.dec.read_string()?;
        let value = r.read_expr_alloc()?;
        let configuration_key = if r.dec.read_bool()? {
            Some(r.dec.read_string()?)
        } else {
            None
        };
        let span = r.read_span()?;
        definition_attributes.push(DeferredDefinitionAttribute {
            target,
            lexical_owner,
            expression,
            value,
            configuration_key,
            span,
        });
    }

    let mp_len = r.read_len("member_projections")?;
    let mut member_projections = FxHashMap::with_capacity_and_hasher(mp_len, Default::default());
    for _ in 0..mp_len {
        member_projections.insert(r.read_hir_id()?, r.read_def_id()?);
    }

    let so_len = r.read_len("source_origins")?;
    let mut source_origins = FxHashMap::with_capacity_and_hasher(so_len, Default::default());
    for _ in 0..so_len {
        source_origins.insert(r.read_hir_id()?, r.read_def_id()?);
    }

    let dmp_len = r.read_len("deferred_member_projections")?;
    let mut deferred_member_projections =
        FxHashMap::with_capacity_and_hasher(dmp_len, Default::default());
    for _ in 0..dmp_len {
        let h = r.read_hir_id()?;
        let idx = r.dec.read_var_u32()? as usize;
        let arc = r
            .def_pair_lists
            .get(idx)
            .ok_or(CodecError::InvalidValue("def_pair_list OOB"))?;
        deferred_member_projections.insert(h, Arc::clone(arc));
    }

    let ts_len = r.read_len("trait_sources")?;
    let mut trait_sources = FxHashMap::with_capacity_and_hasher(ts_len, Default::default());
    for _ in 0..ts_len {
        let h = r.read_hir_id()?;
        let idx = r.dec.read_var_u32()? as usize;
        let arc = r
            .trait_plans
            .get(idx)
            .ok_or(CodecError::InvalidValue("trait_plan OOB"))?;
        trait_sources.insert(h, Arc::clone(arc));
    }

    let ma_len = r.read_len("member_access")?;
    let mut member_access = FxHashMap::with_capacity_and_hasher(ma_len, Default::default());
    for _ in 0..ma_len {
        let h = r.read_hir_id()?;
        let idx = r.dec.read_var_u32()? as usize;
        let arc = r
            .def_pair_lists
            .get(idx)
            .ok_or(CodecError::InvalidValue("member_access def_pair_list OOB"))?;
        member_access.insert(h, Arc::clone(arc));
    }

    let lp_len = r.read_len("lexical_parents")?;
    let mut lexical_parents = FxHashMap::with_capacity_and_hasher(lp_len, Default::default());
    for _ in 0..lp_len {
        lexical_parents.insert(r.read_owner_id()?, r.read_owner_id()?);
    }

    let dvs_len = r.read_len("derive_visible_strategies")?;
    let mut derive_visible_strategies =
        FxHashMap::with_capacity_and_hasher(dvs_len, Default::default());
    for _ in 0..dvs_len {
        let o = r.read_owner_id()?;
        let idx = r.dec.read_var_u32()? as usize;
        let arc = r
            .def_lists
            .get(idx)
            .ok_or(CodecError::InvalidValue("def_list OOB"))?;
        derive_visible_strategies.insert(o, Arc::clone(arc));
    }

    let ftb_len = r.read_len("function_template_bodies")?;
    let mut function_template_bodies =
        FxHashMap::with_capacity_and_hasher(ftb_len, Default::default());
    for _ in 0..ftb_len {
        let o = r.read_owner_id()?;
        let interface = r.read_ft_interface()?;
        let ports = r.read_ft_inputs()?;
        let supplied = if r.dec.read_bool()? {
            Some(r.read_body_id()?)
        } else {
            None
        };
        function_template_bodies.insert(
            o,
            FunctionTemplateBody {
                interface,
                ports,
                supplied,
            },
        );
    }

    let fta_len = r.read_len("function_template_applications")?;
    let mut function_template_applications =
        FxHashMap::with_capacity_and_hasher(fta_len, Default::default());
    for _ in 0..fta_len {
        let o = r.read_owner_id()?;
        let template = r.read_expr_alloc()?;
        let clauses = r.read_ft_clauses()?;
        function_template_applications.insert(o, FunctionTemplateApplication { template, clauses });
    }

    let fto_len = r.read_len("function_template_origins")?;
    let mut function_template_origins = BTreeMap::new();
    for _ in 0..fto_len {
        function_template_origins.insert(r.read_owner_id()?, r.read_owner_id()?);
    }

    let sp_len = r.read_len("staged_parameter_definitions")?;
    let mut staged_parameter_definitions =
        FxHashMap::with_capacity_and_hasher(sp_len, Default::default());
    for _ in 0..sp_len {
        staged_parameter_definitions.insert(r.read_hir_id()?, r.read_def_id()?);
    }

    let mai_len = r.read_len("match_arm_imports")?;
    let mut match_arm_imports = BTreeMap::new();
    for _ in 0..mai_len {
        match_arm_imports.insert(r.read_hir_id()?, r.read_expr_alloc()?);
    }

    let qfa_len = r.read_len("quote_fn_arms")?;
    let mut quote_fn_arms = BTreeMap::new();
    for _ in 0..qfa_len {
        let o = r.read_owner_id()?;
        let template = r.read_expr_alloc()?;
        let template_owner = r.read_owner_id()?;
        let clauses = r.read_ft_clauses()?;
        let pattern = r.read_pattern_alloc()?;
        let guard = r.read_opt_expr_alloc()?;
        let sig = r.read_fn_sig()?;
        let body = r.read_body_id()?;
        let span = r.read_span()?;
        quote_fn_arms.insert(
            o,
            QuoteFnArm {
                template,
                template_owner,
                clauses,
                pattern,
                guard,
                sig,
                body,
                span,
            },
        );
    }

    let pfa_len = r.read_len("pattern_fn_arms")?;
    let mut pattern_fn_arms = Vec::with_capacity(pfa_len);
    for _ in 0..pfa_len {
        pattern_fn_arms.push(PatternFnArm {
            target: r.read_def_id()?,
            arm: r.read_owner_id()?,
            span: r.read_span()?,
        });
    }

    let lcl_len = r.read_len("lexical_call_locals")?;
    let mut lexical_call_locals = BTreeMap::new();
    for _ in 0..lcl_len {
        let h = r.read_hir_id()?;
        let mlen = r.read_len("lexical_call_locals entries")?;
        let mut inner = BTreeMap::new();
        for _ in 0..mlen {
            inner.insert(r.dec.read_string()?, r.read_hir_id()?);
        }
        lexical_call_locals.insert(h, inner);
    }

    let ni_len = r.read_len("named_impls")?;
    let mut named_impls = HashMap::with_capacity(ni_len);
    for _ in 0..ni_len {
        named_impls.insert(r.read_owner_id()?, r.read_sym()?);
    }

    let nd_len = r.read_len("named_derives")?;
    let mut named_derives = HashMap::with_capacity(nd_len);
    for _ in 0..nd_len {
        named_derives.insert(r.read_owner_id()?, r.read_sym()?);
    }

    let po_len = r.read_len("public_owners")?;
    let mut public_owners = HashSet::with_capacity(po_len);
    for _ in 0..po_len {
        public_owners.insert(r.read_owner_id()?);
    }

    let om_len = r.read_len("owner_modules")?;
    let mut owner_modules = HashMap::with_capacity(om_len);
    for _ in 0..om_len {
        owner_modules.insert(r.read_owner_id()?, r.dec.read_var_u32()?);
    }

    let mpar_len = r.read_len("module_parents")?;
    let mut module_parents = HashMap::with_capacity(mpar_len);
    for _ in 0..mpar_len {
        module_parents.insert(r.dec.read_var_u32()?, r.dec.read_var_u32()?);
    }

    let prm_len = r.read_len("package_root_modules")?;
    let mut package_root_modules = HashSet::with_capacity(prm_len);
    for _ in 0..prm_len {
        package_root_modules.insert(r.dec.read_var_u32()?);
    }

    let pfam_len = r.read_len("pattern_fn_arm_modules")?;
    let mut pattern_fn_arm_modules = HashMap::with_capacity(pfam_len);
    for _ in 0..pfam_len {
        pattern_fn_arm_modules.insert(r.read_hir_id()?, r.dec.read_var_u32()?);
    }

    // 6. Eager bodies
    let eager_len = r.read_len("eager_bodies")?;
    let mut bodies = FxHashMap::with_capacity_and_hasher(eager_len, Default::default());
    for _ in 0..eager_len {
        let bid = r.read_body_id()?;
        let body = r.read_body()?;
        bodies.insert(bid, body);
    }

    // 7. Cold body index + bounds validation
    let cold_count = r.read_len("cold_bodies")?;
    let mut cold_index = FxHashMap::with_capacity_and_hasher(cold_count, Default::default());
    for _ in 0..cold_count {
        let bid = r.read_body_id()?;
        let off = r.dec.read_var_u32()?;
        let len = r.dec.read_var_u32()?;
        cold_index.insert(bid, (off, len));
    }
    let cold_payload_len = r.dec.read_u32()? as usize;
    let cold_base = bytes.len() - r.dec.remaining();
    if r.dec.remaining() != cold_payload_len {
        return Err(CodecError::InvalidValue(
            "FLHB cold payload length mismatch",
        ));
    }
    for &(off, len) in cold_index.values() {
        let end = (off as usize)
            .checked_add(len as usize)
            .ok_or(CodecError::InvalidValue("FLHB cold body offset overflow"))?;
        if end > cold_payload_len {
            return Err(CodecError::InvalidValue(
                "FLHB cold body slice out of bounds",
            ));
        }
    }

    // Drop `r` so `bytes` and `symbols` can move into `LazyHirBodies`.
    drop(r);

    let lazy_bodies = if cold_index.is_empty() {
        None
    } else {
        Some(Rc::new(LazyHirBodies {
            arena,
            bytes,
            symbols,
            cold_base,
            index: cold_index,
            decoded: RefCell::new(FxHashMap::default()),
        }))
    };

    let mut pkg = Package::from_decoded_parts(
        owners,
        bodies,
        lazy_bodies,
        root_mod,
        pending_semantics,
        definition_attributes,
        member_projections,
        source_origins,
        deferred_member_projections,
        trait_sources,
        member_access,
        definitions,
        owner_definitions,
        clause_definitions,
        next_definition_index,
        lexical_parents,
        derive_visible_strategies,
        function_template_bodies,
        function_template_applications,
        function_template_origins,
        staged_parameter_definitions,
        match_arm_imports,
        quote_fn_arms,
        pattern_fn_arms,
        lexical_call_locals,
        named_impls,
        named_derives,
        public_owners,
        owner_modules,
        module_parents,
        package_root_modules,
        pattern_fn_arm_modules,
    );
    if materialize_all_bodies {
        pkg.materialize_lazy_bodies();
    }
    Ok(pkg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hir_base_codec_roundtrip_lazy_decode_and_corruption_rejection() {
        let arena = HirArena::new();
        let mut pkg = Package::new();

        // Build one opaque runtime fn and one comptime fn.
        let rt_owner = pkg.alloc_owner_id();
        let rt_body_id = BodyId::new(HirId::make_owner(rt_owner));
        let rt_val = arena.alloc_expr(Expr {
            hir_id: HirId::new(rt_owner, ItemLocalId::new(1)),
            kind: ExprKind::Lit(Lit {
                kind: LitKind::Integer("42".into()),
                span: Span::new(BytePos(10), BytePos(12)),
            }),
            span: Span::new(BytePos(10), BytePos(12)),
        });
        pkg.insert_body(
            rt_body_id,
            Body {
                params: &[],
                value: rt_val,
            },
        );
        let rt_item = arena.alloc_item(Item {
            owner_id: rt_owner,
            ident: Ident::new("opaque_fn", Span::new(BytePos(1), BytePos(10))),
            kind: ItemKind::Fn(
                FnSig {
                    params: &[],
                    return_ty: None,
                    return_bind: None,
                    return_binding: None,
                    modifiers: FnModifiers::default(),
                    clause_params: &[],
                    clause_constraints: &[],
                    span: Span::new(BytePos(1), BytePos(10)),
                },
                rt_body_id,
            ),
            span: Span::new(BytePos(1), BytePos(12)),
        });
        pkg.insert_owner(
            rt_owner,
            OwnerInfo {
                node: OwnerNode::Item(rt_item),
                nodes: OwnerNodes::new(),
            },
        );
        pkg.bind_definition(DefId::new(1, 5), rt_owner);
        pkg.mark_public(rt_owner);

        let ct_owner = pkg.alloc_owner_id();
        let ct_body_id = BodyId::new(HirId::make_owner(ct_owner));
        let ct_val = arena.alloc_expr(Expr {
            hir_id: HirId::new(ct_owner, ItemLocalId::new(1)),
            kind: ExprKind::Lit(Lit {
                kind: LitKind::Bool(true),
                span: Span::new(BytePos(20), BytePos(24)),
            }),
            span: Span::new(BytePos(20), BytePos(24)),
        });
        pkg.insert_body(
            ct_body_id,
            Body {
                params: &[],
                value: ct_val,
            },
        );
        let ct_item = arena.alloc_item(Item {
            owner_id: ct_owner,
            ident: Ident::new("ct_fn", Span::new(BytePos(15), BytePos(20))),
            kind: ItemKind::Fn(
                FnSig {
                    params: &[],
                    return_ty: None,
                    return_bind: None,
                    return_binding: None,
                    modifiers: FnModifiers {
                        is_comptime: true,
                        ..Default::default()
                    },
                    clause_params: &[],
                    clause_constraints: &[],
                    span: Span::new(BytePos(15), BytePos(20)),
                },
                ct_body_id,
            ),
            span: Span::new(BytePos(15), BytePos(24)),
        });
        pkg.insert_owner(
            ct_owner,
            OwnerInfo {
                node: OwnerNode::Item(ct_item),
                nodes: OwnerNodes::new(),
            },
        );
        pkg.bind_definition(DefId::new(1, 6), ct_owner);
        pkg.root_mod = rt_owner;

        let encoded = encode_hir_base(&pkg, 100).expect("encode");
        assert_eq!(peek_hir_base_source_end_pos(&encoded).unwrap(), 100);

        // Decode lazily into a fresh arena: ct_body is eager, rt_body is lazy.
        let arena2 = HirArena::new();
        let bytes: Arc<[u8]> = encoded.clone().into();
        let mut lazy_pkg =
            decode_hir_base(Arc::clone(&bytes), &arena2, Some(100), false).expect("decode lazy");
        assert_eq!(lazy_pkg.num_bodies(), 2);
        assert!(lazy_pkg.body(ct_body_id).is_some());
        // Querying rt_body_id lazily decodes it on demand!
        let decoded_rt = lazy_pkg.body(rt_body_id).expect("lazy body decoded");
        assert_eq!(decoded_rt, pkg.body(rt_body_id).unwrap());

        lazy_pkg.materialize_lazy_bodies();
        assert_eq!(lazy_pkg.dump_to_lisp(), pkg.dump_to_lisp());

        // Source end pos mismatch and corruption must fail cleanly.
        assert!(decode_hir_base(Arc::clone(&bytes), &arena2, Some(999), false).is_err());
        let mut bad = encoded.clone();
        bad[0] ^= 0xff;
        assert!(decode_hir_base(bad.into(), &arena2, None, false).is_err());
        assert!(
            decode_hir_base(
                encoded[..encoded.len() - 1].to_vec().into(),
                &arena2,
                None,
                false
            )
            .is_err()
        );
    }
}
