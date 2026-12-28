//! Pattern elaboration (`OwnedPattern` -> `BodyIr::patterns`) and Maranget decision-DAG
//! compilation (`pattern_automata::compile_arms` -> `body_ir::CompactMatchPlan`).
//!
//! All match plans are unit-local inside `UnitElab::body` (ZERO global `UndoMatchPlans`!).

use std::collections::BTreeMap;

use body_ir::{
    CompactCaseViewOps, CompactListViewOps, CompactMatchPlan, CompactViewCall, ExtraIdx,
    ListObservationMode, MatchPlanFlags, MatchPlanIdx, PatId, PatInlineLit, SourceRange,
    view_call_kind,
};
use comptime_vm::decode_nominal_variants;
use fcu::{
    DeclFlags, DeclId, DeclKind, ElabError, ElabResult, OptDeclId, OptSymId, OptTermId, PurityTier,
    SourceSpan, TermId, TypeRef,
};
use pattern_automata::{
    BitSegmentPattern, BitValue, BitVecPattern, CompileBudget, DagNode, DecisionDag, EnumType,
    ErrorRowType, ErrorTag, IntType, MatchArm as PaMatchArm, NodeId, Pattern as PaPattern,
    Place as PaPlace, PlaceStep as PaPlaceStep, SwitchKind, TypeDesc, VariantPayloadPattern,
    VariantPayloadType, VariantSchema, VariantTag, compile_arms,
};
use semantic_pool::{Primitive, TermData, VariantShape};
use smallvec::SmallVec;

use crate::executor::FcuElabExecutor;
use crate::exprs::elaborate_expr;
use crate::hir_repr::{
    OwnedExprKind, OwnedFileHir, OwnedLit, OwnedPatId, OwnedPatternArm, OwnedPatternKind,
};
use crate::locals::LocalSlotFlags;
use crate::unit_elab::UnitElab;

/// Recover only lexical outputs. Constructor heads, negated patterns and
/// embedded expressions do not introduce names into the following statements.
pub(crate) fn recover_let_bindings(
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    root: OwnedPatId,
) {
    use OwnedPatternKind::*;
    let mut bind = |name: &str, id| {
        let sym = elab.intern_sym(name);
        elab.alloc_local(
            TypeRef::from_closed(TermId::ANY_TYPE),
            LocalSlotFlags::RECOVERY_ONLY,
            id,
            OptSymId::some(sym),
        );
    };
    let mut pending = vec![root];
    while let Some(id) = pending.pop() {
        let pat = file.pat(id);
        match &pat.kind {
            Binding { name, sub, .. } => {
                bind(name, pat.local_id);
                pending.extend(sub.iter().copied());
            }
            Struct { fields, .. } | AppStruct(_, fields) => {
                pending.extend(fields.iter().map(|f| f.pat))
            }
            Tuple(items) | AppTuple(_, items) => pending.extend_from_slice(items),
            List { elems, rest } => {
                pending.extend_from_slice(elems);
                pending.extend(rest.iter().copied());
            }
            Or(alternatives) => pending.extend(alternatives.first().copied()),
            Guard(inner, _)
            | Typed(inner, _)
            | HandlerBind(inner, _)
            | OptionSome(inner)
            | ErrorOk(inner)
            | ErrorErr(inner)
            | Ref(inner)
            | Async(inner) => pending.push(*inner),
            Then(lhs, _, rhs) | Concat(lhs, rhs) => pending.extend([*rhs, *lhs]),
            NormalForm { args, .. } => pending.extend(args.iter().map(|(_, p)| *p)),
            BitVec { segments, .. } => {
                for segment in segments {
                    if let crate::hir_repr::OwnedBitSegment::Typed { pat, .. } = segment {
                        pending.push(*pat);
                    }
                }
            }
            CodeSplice { outputs, .. } => {
                for (_, name, id) in outputs {
                    bind(name, *id);
                }
            }
            Wild
            | Invalid
            | Const(_)
            | Comptime(_)
            | Projection(..)
            | OptionNull
            | Range { .. }
            | Not(_) => {}
        }
    }
}

/// Elaborated pattern output: both the `BodyIr` `PatId` and its lowered `pattern_automata::Pattern`.
pub struct ElabPattern {
    pub pat_id: PatId,
    pub pa_pat: PaPattern,
    /// `true` iff `pa_pat` captures 100% of this pattern's runtime matching and binding semantics
    /// without opaque placeholders, pointer auto-deref, `by_ref` bindings, inner `Guard`/`Then`,
    /// `Not`, or custom pattern-view calls outside the Decision DAG.
    pub structural_exact: bool,
}

impl ElabPattern {
    #[inline]
    pub fn exact(pat_id: PatId, pa_pat: PaPattern) -> Self {
        Self {
            pat_id,
            pa_pat,
            structural_exact: true,
        }
    }

    #[inline]
    pub fn approx(pat_id: PatId, pa_pat: PaPattern) -> Self {
        Self {
            pat_id,
            pa_pat,
            structural_exact: false,
        }
    }
}

/// Canonical deduplication key for pure/stable `Case` pattern views at the same `Place`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CaseViewKey {
    /// Inherent `pure case` method on a nominal type.
    CaseDecl(DeclId),
    /// Pure/stable `RangePatternView::range_pattern_view_contains`.
    Range {
        method: DeclId,
        start_key: Option<String>,
        end_key: Option<String>,
        inclusive: bool,
        dynamic_pat: Option<u32>,
    },
    /// Pure/stable `ConcatPatternView::concat_pattern_view_strip_{prefix,suffix}`.
    Concat {
        method: DeclId,
        part_key: Option<String>,
        dynamic_pat: Option<u32>,
    },
}

/// Qualified list-view metadata collected at a `Place` across a `match` expression.
#[derive(Clone, Debug)]
pub struct CollectedListView {
    pub place: PaPlace,
    pub protocol: DeclId,
    pub mode: ListObservationMode,
    pub endless: bool,
    pub by_value: bool,
    pub size_type: TermId,
    pub element_type: TermId,
    pub rest_type: OptTermId,
    pub length_method: OptDeclId,
    pub element_method: OptDeclId,
    pub rest_method: OptDeclId,
    pub uses_named_rest: bool,
    pub rest_is_pure: bool,
}

/// Qualified `Case` view metadata (`pure case`, pure/stable `RangePatternView`, `ConcatPatternView`).
#[derive(Clone, Debug)]
pub struct CollectedCaseView {
    pub id: u32,
    pub place: PaPlace,
    pub declaration: DeclId,
    pub payload_type: TermId,
    pub is_predicate: bool,
}

/// Pre-elaborated view call entry `(observe_local, call_expr)` for a DAG view operation.
#[derive(Clone, Debug)]
pub struct CollectedViewCall {
    pub place: PaPlace,
    pub kind: u8,
    pub flags: u8,
    pub key: u32,
    pub observe_local: body_ir::LocalIdx,
    pub call_expr: body_ir::ExprId,
}

/// Virtual tagged-variant view metadata collected from pure/stable `VariantPatternView`
/// at a `Place` across a `match` expression.
#[derive(Clone, Debug)]
pub struct CollectedVariantView {
    pub tag_ty: TermId,
    /// Maps variant tag name -> `Some(view_ty)` when payload is non-unit (`void`), `None` when unit.
    pub payload_views: BTreeMap<String, Option<TermId>>,
}

/// Scoped collector active while elaborating the arm patterns of one `match` expression.
#[derive(Clone, Debug, Default)]
pub struct MatchViewCollector {
    pub cur_steps: Vec<PaPlaceStep>,
    /// Pointer layers explicitly read at each place for coverage analysis.
    pub ref_inputs: rustc_hash::FxHashSet<(PaPlace, TermId)>,
    pub list_views: Vec<CollectedListView>,
    pub case_views: Vec<CollectedCaseView>,
    pub case_key_to_id: rustc_hash::FxHashMap<(PaPlace, CaseViewKey), u32>,
    pub view_calls: Vec<CollectedViewCall>,
    pub seen_calls: rustc_hash::FxHashSet<(PaPlace, u8, u32)>,
    /// Virtual record fields collected from pure/stable `StructPatternView` (`is_map = false`)
    /// or `MapPatternView` (`is_map = true`) keyed by `Place`.
    pub virtual_record_fields: rustc_hash::FxHashMap<PaPlace, (bool, BTreeMap<String, TermId>)>,
    /// Virtual tagged-variant views collected from pure/stable `VariantPatternView` keyed by `Place`.
    pub virtual_variant_views: rustc_hash::FxHashMap<PaPlace, CollectedVariantView>,
    /// Places where an impure view or incompatible mix occurred (forbids single-observation DAG).
    pub tainted_places: rustc_hash::FxHashSet<PaPlace>,
}

impl MatchViewCollector {
    pub fn cur_place(&self) -> PaPlace {
        PaPlace {
            steps: self.cur_steps.clone(),
        }
    }

    pub fn taint_current(&mut self) {
        let p = self.cur_place();
        self.tainted_places.insert(p);
    }

    pub fn record_view_call(&mut self, call: CollectedViewCall) {
        let dedup = (call.place.clone(), call.kind, call.key);
        if self.seen_calls.insert(dedup) {
            self.view_calls.push(call);
        }
    }

    pub fn intern_case_view(
        &mut self,
        place: PaPlace,
        key: CaseViewKey,
        declaration: DeclId,
        payload_type: TermId,
        is_predicate: bool,
    ) -> u32 {
        let map_key = (place.clone(), key);
        if let Some(&id) = self.case_key_to_id.get(&map_key) {
            return id;
        }
        let id = self.case_views.len() as u32;
        self.case_key_to_id.insert(map_key, id);
        self.case_views.push(CollectedCaseView {
            id,
            place,
            declaration,
            payload_type,
            is_predicate,
        });
        id
    }

    pub fn record_list_view(&mut self, lv: CollectedListView) {
        if let Some(existing) = self.list_views.iter_mut().find(|e| e.place == lv.place) {
            if existing.protocol != lv.protocol || existing.endless != lv.endless {
                self.tainted_places.insert(lv.place);
                return;
            }
            existing.uses_named_rest |= lv.uses_named_rest;
            existing.rest_is_pure &= lv.rest_is_pure;
            if existing.mode == ListObservationMode::PureMethods
                && existing.uses_named_rest
                && !existing.rest_is_pure
            {
                self.tainted_places.insert(lv.place);
            }
            return;
        }
        if lv.mode == ListObservationMode::PureMethods && lv.uses_named_rest && !lv.rest_is_pure {
            self.tainted_places.insert(lv.place);
            return;
        }
        self.list_views.push(lv);
    }

    pub fn record_virtual_record_field(
        &mut self,
        place: PaPlace,
        is_map_view: bool,
        field_name: String,
        field_ty: TermId,
    ) {
        if let Some((prev_map, fields)) = self.virtual_record_fields.get_mut(&place) {
            if *prev_map != is_map_view {
                self.tainted_places.insert(place);
                return;
            }
            fields.entry(field_name).or_insert(field_ty);
        } else {
            let mut fields = BTreeMap::new();
            fields.insert(field_name, field_ty);
            self.virtual_record_fields
                .insert(place, (is_map_view, fields));
        }
    }

    pub fn record_variant_view(
        &mut self,
        place: PaPlace,
        tag_ty: TermId,
        tag_name: String,
        payload_ty: Option<TermId>,
    ) {
        if let Some(existing) = self.virtual_variant_views.get_mut(&place) {
            if existing.tag_ty != tag_ty {
                self.tainted_places.insert(place);
                return;
            }
            match existing.payload_views.get_mut(&tag_name) {
                Some(slot) => {
                    if slot.is_none() && payload_ty.is_some() {
                        *slot = payload_ty;
                    }
                }
                None => {
                    existing.payload_views.insert(tag_name, payload_ty);
                }
            }
        } else {
            let mut payload_views = BTreeMap::new();
            payload_views.insert(tag_name, payload_ty);
            self.virtual_variant_views.insert(
                place,
                CollectedVariantView {
                    tag_ty,
                    payload_views,
                },
            );
        }
    }
}

fn with_place_step<R>(
    elab: &mut UnitElab<'_, '_, '_>,
    step: PaPlaceStep,
    f: impl FnOnce(&mut UnitElab<'_, '_, '_>) -> R,
) -> R {
    if let Some(c) = elab.match_view_collector.as_mut() {
        c.cur_steps.push(step);
    }
    let res = f(elab);
    if let Some(c) = elab.match_view_collector.as_mut() {
        c.cur_steps.pop();
    }
    res
}

/// Returns `true` iff `decl` is statically declared pure / read-only observation-stable
/// (`pure fn`, `pure case`, `comptime fn`, `TermData::PureFunction`, or declared
/// `PurityTier >= P3` via `^attrs.purity.p3..p5`). `fcu_verify` enforces that every such
/// declaration actually satisfies its declared tier (`P3` readonly argument memory with zero
/// writes/globals/I/O/effects, or `P4`/`P5` value-pure).
pub(crate) fn is_decl_pure_for_pattern_view(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    decl: DeclId,
) -> bool {
    if let Some(meta) = elab.pt.fcu.decls.meta(decl) {
        if meta.flags.contains(DeclFlags::IS_PURE) || meta.flags.contains(DeclFlags::IS_COMPTIME) {
            return true;
        }
    }
    if let Ok(sig) = elab.pt.ensure_decl_sig(decl, exec).copied() {
        if sig
            .attrs
            .declared_purity_tier()
            .is_some_and(|t| (t as u8) >= (PurityTier::P3 as u8))
        {
            return true;
        }
        let mut cur = sig.sig;
        for _ in 0..8 {
            match elab.pool().view(cur) {
                TermData::PureFunction(_) | TermData::ComptimeFunction(_) => return true,
                TermData::UnsafeFunction(inner)
                | TermData::AbiFunction { inner, .. }
                | TermData::NormalFormFunction { inner, .. } => cur = inner,
                _ => break,
            }
        }
    }
    false
}

/// Extract a canonical literal key for deduplicating pure/stable `RangePatternView` and
/// `ConcatPatternView` calls across match arms when their literal arguments are identical.
fn canonical_lit_expr_key(
    file: &OwnedFileHir,
    eid: crate::hir_repr::OwnedExprId,
) -> Option<String> {
    let eff = match &file.expr(eid).kind {
        OwnedExprKind::LiteralConversion { literal, .. } => *literal,
        _ => eid,
    };
    match &file.expr(eff).kind {
        OwnedExprKind::Lit(OwnedLit::Bool(b)) => Some(format!("b:{b}")),
        OwnedExprKind::Lit(OwnedLit::Char(c)) => Some(format!("c:{}", *c as u32)),
        OwnedExprKind::Lit(OwnedLit::Integer(s)) => Some(format!("i:{s}")),
        OwnedExprKind::Lit(OwnedLit::Float(s)) => Some(format!("f:{s}")),
        OwnedExprKind::Lit(OwnedLit::String(s)) => Some(format!("s:{s}")),
        OwnedExprKind::Lit(OwnedLit::Symbol(s)) => Some(format!("sym:{s}")),
        OwnedExprKind::Unary(crate::hir_repr::OwnedUnOp::Neg, inner) => {
            canonical_lit_expr_key(file, *inner).map(|k| format!("-{k}"))
        }
        _ => None,
    }
}

/// Alternatives share storage, but each must establish its own complete
/// set of bindings before the guard or arm can observe any of them.
#[derive(Default)]
pub(crate) struct AlternativeBindings {
    slots: BTreeMap<fcu::SymId, (body_ir::LocalIdx, bool)>,
    seen: std::collections::BTreeSet<fcu::SymId>,
}

fn bind_output(
    elab: &mut UnitElab<'_, '_, '_>,
    sym: fcu::SymId,
    hir: u32,
    ty: TypeRef,
    mutable: bool,
    by_ref: bool,
    span: SourceSpan,
) -> ElabResult<body_ir::LocalIdx> {
    if let Some(bindings) = &mut elab.or_pat_bindings {
        if !bindings.seen.insert(sym) {
            return Err(ElabError::Failed(elab.emit_error(
                span,
                Some(2202),
                "duplicate binding in pattern alternative",
            )));
        }
        if let Some(&(local, reference)) = bindings.slots.get(&sym) {
            let slot = elab.locals.slots[local.index()];
            if reference != by_ref || slot.flags.contains(LocalSlotFlags::IMMUTABLE) == mutable {
                return Err(ElabError::Failed(elab.emit_error(
                    span,
                    Some(2202),
                    "pattern alternatives must use the same binding mode",
                )));
            }
            // Both directions matter: even a one-way subtype relation would
            // otherwise make the accepted binding depend on alternative order.
            crate::exprs::unify_binding_type(elab, ty, slot.ty, span)?;
            crate::exprs::unify_binding_type(elab, slot.ty, ty, span)?;
            elab.alias_hir_local(hir, local);
            return Ok(local);
        }
    }
    let flags = if mutable {
        LocalSlotFlags::empty()
    } else {
        LocalSlotFlags::IMMUTABLE
    };
    let local = elab.alloc_local(ty, flags, hir, OptSymId::some(sym));
    if let Some(bindings) = &mut elab.or_pat_bindings {
        bindings.slots.insert(sym, (local, by_ref));
    }
    Ok(local)
}

pub(crate) fn elaborate_alternatives<'a, 'b, 'c>(
    elab: &mut UnitElab<'a, 'b, 'c>,
    alts: &[OwnedPatId],
    span: SourceSpan,
    mut elaborate: impl FnMut(&mut UnitElab<'a, 'b, 'c>, OwnedPatId) -> ElabResult<ElabPattern>,
) -> ElabResult<ElabPattern> {
    let nested = elab.or_pat_bindings.is_some();
    let mut outer = std::mem::take(&mut elab.or_pat_bindings.get_or_insert_default().seen);
    let mut expected = None;
    let result = (|| {
        let mut ids = SmallVec::<[PatId; 4]>::new();
        let mut patterns = Vec::with_capacity(alts.len());
        let mut exact = true;
        for &alt in alts {
            let part = elaborate(elab, alt)?;
            let seen = std::mem::take(&mut elab.or_pat_bindings.as_mut().unwrap().seen);
            if let Some(first) = &expected {
                if first != &seen {
                    return Err(ElabError::Failed(elab.emit_error(
                        span,
                        Some(2202),
                        "all `or` alternatives must introduce the same bindings",
                    )));
                }
            } else {
                if !outer.is_disjoint(&seen) {
                    return Err(ElabError::Failed(elab.emit_error(
                        span,
                        Some(2202),
                        "duplicate binding in nested pattern alternative",
                    )));
                }
                expected = Some(seen);
            }
            exact &= part.structural_exact;
            ids.push(part.pat_id);
            patterns.push(part.pa_pat);
        }
        Ok(ElabPattern {
            pat_id: elab.body.pat_or(&ids, UnitElab::to_range(span)),
            pa_pat: PaPattern::Or(patterns),
            structural_exact: exact,
        })
    })();
    if nested {
        if let Some(names) = expected {
            outer.extend(names);
        }
        elab.or_pat_bindings.as_mut().unwrap().seen = outer;
    } else {
        elab.or_pat_bindings = None;
    }
    result
}

pub(crate) fn ref_pattern_pointee(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    scrutinee_ty: TypeRef,
    span: SourceSpan,
) -> ElabResult<TypeRef> {
    let pointee = match elab.pool().view(scrutinee_ty.core) {
        TermData::Pointer(inner) => TypeRef::new(inner, scrutinee_ty.env),
        _ => {
            let diag = elab.emit_error(
                span,
                Some(2226),
                "`ref` pattern requires a pointer scrutinee",
            );
            return Err(ElabError::Failed(diag));
        }
    };
    if crate::exprs::missing_pointee_copy(exec, elab, pointee.core) {
        let diag = elab.emit_error(
            span,
            Some(2227),
            "`ref` pattern cannot move out of a pointer to a non-`Copy` type",
        );
        return Err(ElabError::Failed(diag));
    }
    Ok(pointee)
}

/// Check an explicit nominal owner before resolving a field or variant by
/// name. Unqualified variant symbols and structural views use the input type.
fn check_pattern_owner(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    pat_id: OwnedPatId,
    input: TypeRef,
) -> ElabResult<()> {
    let pat = file.pat(pat_id);
    let head = match &pat.kind {
        OwnedPatternKind::Struct { head, .. }
        | OwnedPatternKind::AppTuple(head, _)
        | OwnedPatternKind::AppStruct(head, _) => *head,
        OwnedPatternKind::Projection(..) => pat_id,
        OwnedPatternKind::Const(e)
            if matches!(
                &file.expr(*e).kind,
                OwnedExprKind::Projection(..) | OwnedExprKind::Path { .. }
            ) =>
        {
            pat_id
        }
        _ => return Ok(()),
    };
    if head.is_none()
        || matches!(file.pat(head).kind, OwnedPatternKind::Wild)
        || extract_symbol_pat_head(file, head).is_some()
    {
        return Ok(());
    }
    let Some((decl, args, _)) = unwrap_enum_scrutinee(elab.pool(), input.core) else {
        return Ok(());
    };
    let actual = elab.pool().intern_term(
        elab.tid(),
        &semantic_pool::TermKey::Nominal { decl, args: &args },
    );
    let is_enum = elab
        .pt
        .fcu
        .decls
        .meta(decl)
        .is_some_and(|m| matches!(m.kind, DeclKind::Enum | DeclKind::SyntheticEnum));
    let owner = if is_enum {
        crate::exprs::resolve_variant_owner_type(exec, elab, file, head, &[actual])?
    } else if matches!(pat.kind, OwnedPatternKind::Struct { .. }) {
        if let Some(applied) = crate::exprs::eval_pattern_head_type(exec, elab, file, head) {
            Some(applied)
        } else {
            let resolved = match &file.pat(head).kind {
                OwnedPatternKind::Binding { name, .. } => {
                    let sym = elab.intern_sym(name);
                    crate::sigs::lookup_module_or_prelude_export(
                        elab.pt,
                        file.module,
                        file.pkg,
                        sym,
                    )
                }
                OwnedPatternKind::Const(e) => crate::sigs::resolve_expr_to_decl(elab.pt, file, *e),
                _ => None,
            };
            match resolved {
                Some(d) if d == decl => Some(actual),
                Some(d)
                    if elab
                        .pt
                        .fcu
                        .decls
                        .meta(d)
                        .is_some_and(|m| m.kind == DeclKind::TypeAlias) =>
                {
                    let scope = crate::exprs::current_type_scope(elab);
                    Some(crate::sigs::resolve_decl_as_type_in_scope(
                        exec,
                        elab.pt,
                        d,
                        &[],
                        scope.self_ty,
                    )?)
                }
                Some(d) => Some(elab.pool().intern_term(
                    elab.tid(),
                    &semantic_pool::TermKey::Nominal { decl: d, args: &[] },
                )),
                None => None,
            }
        }
    } else {
        return Ok(());
    };
    if let Some(owner) = owner
        && owner != actual
    {
        let found = elab.format_type_ref(TypeRef::from_closed(owner));
        let expected = elab.format_type_ref(TypeRef::new(actual, input.env));
        let mut message =
            format!("pattern owner `{found}` does not match scrutinee type `{expected}`");
        // A payload type may have been written in place of the view's tag.
        // Keep the owner error even when the scrutinee provides a view.
        if !is_enum
            && !elab.undo.in_speculative_probe()
            && !matches!(elab.pool().view(owner), TermData::Nominal { decl: other, .. } if other == decl)
            && has_variant_pattern_view_impl(exec, elab, input.core)
        {
            message.push_str(". Matching a `VariantPatternView` variant requires a `.symbol` head");
        }
        let diag = elab.emit_error(file.pat(head).span, Some(2202), message);
        return Err(ElabError::Failed(diag));
    }
    Ok(())
}

fn observe_pointee(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    inner_id: OwnedPatId,
    scrutinee_ty: TypeRef,
    mutable: bool,
    source: SourceSpan,
) -> ElabResult<ElabPattern> {
    let span = UnitElab::to_range(source);
    let pointee = ref_pattern_pointee(exec, elab, scrutinee_ty, source)?;
    if let Some(coll) = elab.match_view_collector.as_mut() {
        let place = coll.cur_place();
        coll.ref_inputs.insert((place, scrutinee_ty.core));
    }
    // Observe the pointer once. Only the loaded value reaches the inner pattern.
    let local = elab.alloc_local(
        scrutinee_ty,
        LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
        crate::locals::NO_HIR_LOCAL,
        OptSymId::NONE,
    );
    let wild = elab.body.pat_wild(span);
    let observe = elab.body.pat_observe(local, wild, span);
    let ptr = elab.body.emit_local(local, scrutinee_ty, span);
    let read = elab.body.emit_read_ptr(ptr, pointee, span);
    let inner = elaborate_pattern(exec, elab, file, inner_id, pointee, mutable)?;
    let pat = elab.body.pat_then(observe, read, inner.pat_id, span);
    Ok(ElabPattern::approx(pat, inner.pa_pat))
}

/// Elaborate a single pattern against `scrutinee_ty`, binding pattern variables in `elab.locals`.
pub fn elaborate_pattern(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    pat_id: OwnedPatId,
    scrutinee_ty: TypeRef,
    mutable: bool,
) -> ElabResult<ElabPattern> {
    elaborate_pattern_input(exec, elab, file, pat_id, scrutinee_ty, mutable, false)
}

// Borrowed projections supply the address of the field, not the declared
// field type. Bindings receive that address. A literal observes the field
// value once, with the same Copy and coverage checks as an explicit ref.
fn elaborate_pattern_input(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    pat_id: OwnedPatId,
    scrutinee_ty: TypeRef,
    mutable: bool,
    projected_address: bool,
) -> ElabResult<ElabPattern> {
    if pat_id.is_none() {
        let p = elab.body.pat_wild(SourceRange::DUMMY);
        return Ok(ElabPattern::exact(p, PaPattern::Wild));
    }
    let pat = file.pat(pat_id);
    let span = UnitElab::to_range(pat.span);

    check_pattern_owner(exec, elab, file, pat_id, scrutinee_ty)?;
    let same_input = |elab: &mut UnitElab<'_, '_, '_>, id, mutable| {
        elaborate_pattern_input(
            exec,
            elab,
            file,
            id,
            scrutinee_ty,
            mutable,
            projected_address,
        )
    };
    let projection = |elab: &mut UnitElab<'_, '_, '_>, id, ty| {
        let indirect = matches!(elab.pool().view(scrutinee_ty.core), TermData::Pointer(_));
        elaborate_pattern_input(exec, elab, file, id, ty, mutable, indirect)
    };
    match &pat.kind {
        OwnedPatternKind::Wild => Ok(ElabPattern::exact(
            elab.body.pat_wild(span),
            PaPattern::Wild,
        )),
        OwnedPatternKind::Binding { by_ref, name, sub } => {
            let inner = match sub {
                Some(sp) => {
                    elab.pattern_whole_binding_depth += 1;
                    let res = same_input(elab, *sp, mutable);
                    elab.pattern_whole_binding_depth -= 1;
                    res?
                }
                None => ElabPattern::exact(elab.body.pat_wild(span), PaPattern::Wild),
            };
            let bind_ty = if *by_ref {
                let ptr_core = elab.pool().intern_term(
                    elab.tid(),
                    &semantic_pool::TermKey::Pointer(scrutinee_ty.core),
                );
                TypeRef::new(ptr_core, scrutinee_ty.env)
            } else {
                scrutinee_ty
            };
            let sym = elab.intern_sym(name);
            let local = bind_output(elab, sym, pat.local_id, bind_ty, mutable, *by_ref, pat.span)?;
            let body_pat = elab.body.pat_binding(local, inner.pat_id, span);
            Ok(ElabPattern {
                pat_id: body_pat,
                pa_pat: PaPattern::bind_as(name.clone(), inner.pa_pat),
                structural_exact: !*by_ref && inner.structural_exact,
            })
        }
        OwnedPatternKind::OptionNull | OwnedPatternKind::OptionSome(_) => {
            let (core, indirect) = match elab.pool().view(scrutinee_ty.core) {
                TermData::Pointer(inner) => (inner, true),
                _ => (scrutinee_ty.core, false),
            };
            let TermData::Optional(payload) = elab.pool().view(core) else {
                let diag = elab.emit_error(
                    pat.span,
                    Some(2236),
                    "optional pattern requires an optional scrutinee",
                );
                return Err(ElabError::Failed(diag));
            };
            let OwnedPatternKind::OptionSome(inner_id) = &pat.kind else {
                return Ok(ElabPattern {
                    pat_id: elab.body.pat_optional_absent(span),
                    pa_pat: PaPattern::OptionalNull,
                    structural_exact: !indirect,
                });
            };
            let inner_core = if indirect {
                elab.pool()
                    .intern_term(elab.tid(), &semantic_pool::TermKey::Pointer(payload))
            } else {
                payload
            };
            let inner_ty = TypeRef::new(inner_core, scrutinee_ty.env);
            let inner = with_place_step(elab, PaPlaceStep::OptionalInner, |elab| {
                projection(elab, *inner_id, inner_ty)
            })?;
            Ok(ElabPattern {
                pat_id: elab.body.pat_optional_present(inner.pat_id, span),
                pa_pat: PaPattern::OptionalPresent(Box::new(inner.pa_pat)),
                structural_exact: !indirect && inner.structural_exact,
            })
        }
        OwnedPatternKind::ErrorOk(inner_id) => {
            let (core, indirect) = match elab.pool().view(scrutinee_ty.core) {
                TermData::Pointer(inner) => (inner, true),
                _ => (scrutinee_ty.core, false),
            };
            let payload = match elab.pool().view(core) {
                TermData::ErrorResult { result, .. }
                | TermData::DeferredErrorResult { result, .. } => result,
                _ => {
                    let diag = elab.emit_error(
                        pat.span,
                        Some(2236),
                        "success pattern requires an error result",
                    );
                    return Err(ElabError::Failed(diag));
                }
            };
            let ok_core = if indirect {
                elab.pool()
                    .intern_term(elab.tid(), &semantic_pool::TermKey::Pointer(payload))
            } else {
                payload
            };
            let ok_ty = TypeRef::new(ok_core, scrutinee_ty.env);
            let inner = with_place_step(elab, PaPlaceStep::ErrorOkInner, |elab| {
                projection(elab, *inner_id, ok_ty)
            })?;
            Ok(ElabPattern {
                pat_id: elab
                    .body
                    .pat_error_result(OptTermId::NONE, inner.pat_id, span),
                pa_pat: PaPattern::ErrorOk(Box::new(inner.pa_pat)),
                structural_exact: !indirect && inner.structural_exact,
            })
        }
        OwnedPatternKind::ErrorErr(inner_id) => {
            let (core, indirect) = match elab.pool().view(scrutinee_ty.core) {
                TermData::Pointer(inner) => (inner, true),
                _ => (scrutinee_ty.core, false),
            };
            let is_catch_all_err = matches!(
                file.pat(*inner_id).kind,
                OwnedPatternKind::Wild | OwnedPatternKind::Binding { sub: None, .. }
            );
            let err_list: SmallVec<[TermId; 4]> = match elab.pool().view(core) {
                TermData::ErrorResult { errors, .. } => errors.into_iter().collect(),
                TermData::DeferredErrorResult { .. } if is_catch_all_err => SmallVec::new(),
                _ => {
                    let diag = elab.emit_error(
                        pat.span,
                        Some(2236),
                        "error pattern requires an error result with a matching error row",
                    );
                    return Err(ElabError::Failed(diag));
                }
            };
            // A qualified constructor must belong to the row even for a single error.
            let matched_err = if !is_catch_all_err {
                let selected = crate::exprs::resolve_variant_owner_type(
                    exec, elab, file, *inner_id, &err_list,
                )?;
                if !selected.is_some_and(|ty| err_list.contains(&ty)) {
                    let diag = elab.emit_error(
                        file.pat(*inner_id).span,
                        Some(2243),
                        "error pattern must identify a member of the error row",
                    );
                    return Err(ElabError::Failed(diag));
                }
                selected
            } else {
                err_list.first().copied()
            };
            let inner_ty = if is_catch_all_err && err_list.len() > 1 {
                if indirect && !matches!(file.pat(*inner_id).kind, OwnedPatternKind::Wild) {
                    let diag = elab.emit_error(
                        pat.span,
                        Some(2236),
                        "cannot borrow a multi-error catch-all union in place; match specific error types or dereference the scrutinee",
                    );
                    return Err(ElabError::Failed(diag));
                }
                let err_union = elab.pool().intern_term(
                    elab.tid(),
                    &semantic_pool::TermKey::ErrorResult {
                        errors: &err_list,
                        result: TermId::NEVER,
                    },
                );
                TypeRef::new(err_union, scrutinee_ty.env)
            } else {
                matched_err
                    .map(|e| {
                        let e_core = if indirect {
                            elab.pool()
                                .intern_term(elab.tid(), &semantic_pool::TermKey::Pointer(e))
                        } else {
                            e
                        };
                        TypeRef::new(e_core, scrutinee_ty.env)
                    })
                    .unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE))
            };
            let inner = with_place_step(elab, PaPlaceStep::ErrorErrInner, |elab| {
                projection(elab, *inner_id, inner_ty)
            })?;
            // `error e` / `error _` with a catch-all inner binding matches ANY error tag in the
            // error row (`label: ANY_TYPE`, `tag: None`), whereas `error FooErr.Bar` narrows to
            // that specific error type's tag!
            let tag = if is_catch_all_err {
                None
            } else {
                matched_err.map(|e| ErrorTag::new(format!("E{}", e.0)))
            };
            let pat_label = if is_catch_all_err {
                TermId::ANY_TYPE
            } else {
                matched_err.unwrap_or(TermId::ANY_TYPE)
            };
            Ok(ElabPattern {
                pat_id: elab
                    .body
                    .pat_error_result(OptTermId::some(pat_label), inner.pat_id, span),
                pa_pat: PaPattern::ErrorErr {
                    tag,
                    inner: Box::new(inner.pa_pat),
                },
                structural_exact: !indirect
                    && !err_list.is_empty()
                    && inner.structural_exact
                    && (is_catch_all_err || matched_err.is_some()),
            })
        }
        OwnedPatternKind::Const(expr_id) | OwnedPatternKind::Comptime(expr_id) => {
            if scrutinee_ty.core == TermId::TYPE {
                let scope = crate::exprs::current_type_scope(elab);
                if let Ok(ty_term) =
                    crate::sigs::eval_type_expr(exec, elab.pt, file, *expr_id, &scope)
                    && ty_term != TermId::ANY_TYPE
                {
                    return Ok(ElabPattern::approx(
                        elab.body.pat_lit_term(ty_term, span),
                        PaPattern::EnumVariant {
                            tag: VariantTag::named(format!("type:{}", ty_term.0)),
                            payload: VariantPayloadPattern::Unit,
                        },
                    ));
                }
            }
            // Reuse expression literal inference (including signs, numeric
            // widths and suffix protocols) before encoding the pattern.
            // A match observes its input and cannot lift a payload into a
            // wrapper. Dot names first need enum and view resolution below.
            match &file.expr(*expr_id).kind {
                OwnedExprKind::Lit(OwnedLit::Symbol(_)) => {}
                OwnedExprKind::Lit(_)
                | OwnedExprKind::LiteralConversion { .. }
                | OwnedExprKind::Unary(crate::hir_repr::OwnedUnOp::Neg, _) => {
                    if projected_address
                        && matches!(elab.pool().view(scrutinee_ty.core), TermData::Pointer(_))
                    {
                        return observe_pointee(
                            exec,
                            elab,
                            file,
                            pat_id,
                            scrutinee_ty,
                            mutable,
                            pat.span,
                        );
                    }
                    let (_, literal_ty) =
                        elaborate_expr(exec, elab, file, *expr_id, Some(scrutinee_ty))?;
                    crate::exprs::unify_binding_type(elab, literal_ty, scrutinee_ty, pat.span)?;
                }
                _ => {}
            }
            let (effective_expr, pat_float_suffix_ty) = match &file.expr(*expr_id).kind {
                OwnedExprKind::LiteralConversion { literal, suffix } => {
                    let s_ty = crate::ingest::builtin_name_to_primitive(suffix)
                        .filter(|p| {
                            matches!(
                                p,
                                Primitive::F16 | Primitive::Bf16 | Primitive::F32 | Primitive::F64
                            )
                        })
                        .map(|p| {
                            elab.pool()
                                .intern_term(elab.tid(), &semantic_pool::TermKey::Primitive(p))
                        });
                    (*literal, s_ty)
                }
                _ => (*expr_id, None),
            };
            let is_float_pat_scrut = matches!(
                elab.pool().view(scrutinee_ty.core),
                TermData::Primitive(
                    Primitive::F16 | Primitive::Bf16 | Primitive::F32 | Primitive::F64
                )
            );
            match &file.expr(effective_expr).kind {
                OwnedExprKind::Lit(OwnedLit::Bool(b)) => Ok(ElabPattern::exact(
                    elab.body.pat_lit_inline(PatInlineLit::Bool(*b), span),
                    PaPattern::Bool(*b),
                )),
                OwnedExprKind::Lit(OwnedLit::Char(c)) => Ok(ElabPattern::exact(
                    elab.body.pat_lit_inline(PatInlineLit::Char(*c), span),
                    PaPattern::Char(*c),
                )),
                OwnedExprKind::Lit(OwnedLit::Integer(s))
                    if is_float_pat_scrut || pat_float_suffix_ty.is_some() =>
                {
                    let target_ty = pat_float_suffix_ty.unwrap_or(scrutinee_ty.core);
                    let term = crate::exprs::intern_float_term_for_ty(
                        elab.pool(),
                        elab.tid(),
                        s,
                        false,
                        target_ty,
                    )
                    .unwrap_or_else(|| {
                        elab.pool()
                            .intern_term(elab.tid(), &semantic_pool::TermKey::ValFloat64(0))
                    });
                    Ok(ElabPattern::approx(
                        elab.body.pat_lit_term(term, span),
                        PaPattern::EnumVariant {
                            tag: VariantTag::named(format!("float:term:{}", term.0)),
                            payload: VariantPayloadPattern::Unit,
                        },
                    ))
                }
                OwnedExprKind::Lit(OwnedLit::Integer(s)) => {
                    let mag = parse_uint_pattern_literal(s).unwrap_or(0);
                    let pat_ir = if let Ok(v32) = i32::try_from(mag) {
                        elab.body.pat_lit_inline(PatInlineLit::I32(v32), span)
                    } else if let Ok(u32v) = u32::try_from(mag) {
                        elab.body.pat_lit_inline(PatInlineLit::U32(u32v), span)
                    } else {
                        let sym = elab.intern_sym(&mag.to_string());
                        elab.body.pat_lit_pending(false, false, sym, span)
                    };
                    let (pa_pat, exact) = if let TermData::Primitive(Primitive::BitVec(w)) =
                        elab.pool().view(scrutinee_ty.core)
                    {
                        if w == 0 && mag == 0 {
                            (
                                PaPattern::BitVec(BitVecPattern::with_width(0, Vec::new())),
                                true,
                            )
                        } else if w > 0
                            && w <= 128
                            && let Ok(bv) = BitValue::from_u128(w, mag)
                        {
                            (
                                PaPattern::BitVec(BitVecPattern::with_width(
                                    w,
                                    vec![BitSegmentPattern::fixed(bv)],
                                )),
                                true,
                            )
                        } else {
                            (
                                PaPattern::EnumVariant {
                                    tag: VariantTag::named(format!("bv:{w}:{mag}")),
                                    payload: VariantPayloadPattern::Unit,
                                },
                                false,
                            )
                        }
                    } else if let Ok(s128) = i128::try_from(mag) {
                        (PaPattern::signed(s128), true)
                    } else {
                        (PaPattern::unsigned(mag), true)
                    };
                    Ok(ElabPattern {
                        pat_id: pat_ir,
                        pa_pat,
                        structural_exact: exact,
                    })
                }
                OwnedExprKind::Lit(OwnedLit::Float(s)) => {
                    let (digits, inline_suffix_ty) = crate::exprs::split_float_suffix(s);
                    let target_ty = pat_float_suffix_ty
                        .or(inline_suffix_ty)
                        .unwrap_or(scrutinee_ty.core);
                    let term = crate::exprs::intern_float_term_for_ty(
                        elab.pool(),
                        elab.tid(),
                        digits,
                        false,
                        target_ty,
                    )
                    .unwrap_or_else(|| {
                        let v = parse_float_pattern_literal(digits).unwrap_or(0.0);
                        elab.pool().intern_term(
                            elab.tid(),
                            &semantic_pool::TermKey::ValFloat64(v.to_bits()),
                        )
                    });
                    Ok(ElabPattern::approx(
                        elab.body.pat_lit_term(term, span),
                        PaPattern::EnumVariant {
                            tag: VariantTag::named(format!("float:term:{}", term.0)),
                            payload: VariantPayloadPattern::Unit,
                        },
                    ))
                }
                OwnedExprKind::Lit(OwnedLit::String(s)) => {
                    let sym = elab.intern_sym(s);
                    let term = elab
                        .pool()
                        .intern_term(elab.tid(), &semantic_pool::TermKey::ValString(sym));
                    Ok(ElabPattern::approx(
                        elab.body.pat_lit_term(term, span),
                        PaPattern::EnumVariant {
                            tag: VariantTag::named(format!("str:{s}")),
                            payload: VariantPayloadPattern::Unit,
                        },
                    ))
                }
                OwnedExprKind::Unary(crate::hir_repr::OwnedUnOp::Neg, inner_e) => {
                    let (neg_inner, neg_float_suffix_ty) = match &file.expr(*inner_e).kind {
                        OwnedExprKind::LiteralConversion { literal, suffix } => {
                            let s_ty = crate::ingest::builtin_name_to_primitive(suffix)
                                .filter(|p| {
                                    matches!(
                                        p,
                                        Primitive::F16
                                            | Primitive::Bf16
                                            | Primitive::F32
                                            | Primitive::F64
                                    )
                                })
                                .map(|p| {
                                    elab.pool().intern_term(
                                        elab.tid(),
                                        &semantic_pool::TermKey::Primitive(p),
                                    )
                                });
                            (*literal, s_ty)
                        }
                        _ => (*inner_e, None),
                    };
                    if let OwnedExprKind::Lit(OwnedLit::Integer(s)) = &file.expr(neg_inner).kind {
                        if is_float_pat_scrut || neg_float_suffix_ty.is_some() {
                            let target_ty = neg_float_suffix_ty.unwrap_or(scrutinee_ty.core);
                            let term = crate::exprs::intern_float_term_for_ty(
                                elab.pool(),
                                elab.tid(),
                                s,
                                true,
                                target_ty,
                            )
                            .unwrap_or_else(|| {
                                elab.pool().intern_term(
                                    elab.tid(),
                                    &semantic_pool::TermKey::ValFloat64((-0.0f64).to_bits()),
                                )
                            });
                            return Ok(ElabPattern::approx(
                                elab.body.pat_lit_term(term, span),
                                PaPattern::EnumVariant {
                                    tag: VariantTag::named(format!("float:term:{}", term.0)),
                                    payload: VariantPayloadPattern::Unit,
                                },
                            ));
                        }
                        let mag = parse_uint_pattern_literal(s).unwrap_or(0);
                        let pat_ir = if mag == 0 {
                            elab.body.pat_lit_inline(PatInlineLit::I32(0), span)
                        } else if mag <= (i32::MAX as u128) + 1 {
                            elab.body
                                .pat_lit_inline(PatInlineLit::I32(mag.wrapping_neg() as i32), span)
                        } else {
                            let sym = elab.intern_sym(&mag.to_string());
                            elab.body.pat_lit_pending(false, true, sym, span)
                        };
                        let (pa_pat, exact) = if mag <= (i128::MAX as u128) + 1 {
                            (PaPattern::signed(mag.wrapping_neg() as i128), true)
                        } else {
                            (
                                PaPattern::EnumVariant {
                                    tag: VariantTag::named(format!("neg_u128:{mag}")),
                                    payload: VariantPayloadPattern::Unit,
                                },
                                false,
                            )
                        };
                        return Ok(ElabPattern {
                            pat_id: pat_ir,
                            pa_pat,
                            structural_exact: exact,
                        });
                    }
                    if let OwnedExprKind::Lit(OwnedLit::Float(s)) = &file.expr(neg_inner).kind {
                        let (digits, inline_suffix_ty) = crate::exprs::split_float_suffix(s);
                        let target_ty = neg_float_suffix_ty
                            .or(inline_suffix_ty)
                            .unwrap_or(scrutinee_ty.core);
                        let term = crate::exprs::intern_float_term_for_ty(
                            elab.pool(),
                            elab.tid(),
                            digits,
                            true,
                            target_ty,
                        )
                        .unwrap_or_else(|| {
                            let v = -parse_float_pattern_literal(digits).unwrap_or(0.0);
                            elab.pool().intern_term(
                                elab.tid(),
                                &semantic_pool::TermKey::ValFloat64(v.to_bits()),
                            )
                        });
                        return Ok(ElabPattern::approx(
                            elab.body.pat_lit_term(term, span),
                            PaPattern::EnumVariant {
                                tag: VariantTag::named(format!("float:term:{}", term.0)),
                                payload: VariantPayloadPattern::Unit,
                            },
                        ));
                    }
                    Ok(ElabPattern::approx(
                        elab.body.pat_wild(span),
                        PaPattern::EnumVariant {
                            tag: VariantTag::named(format!("const:{}", expr_id.0)),
                            payload: VariantPayloadPattern::Unit,
                        },
                    ))
                }
                OwnedExprKind::Lit(OwnedLit::Symbol(s)) => {
                    let (enum_decl, vidx_opt) =
                        resolve_enum_variant(exec, elab, scrutinee_ty.core, s);
                    if enum_decl.is_none() && scrutinee_ty.core != TermId::SYMBOL {
                        if let Some(case_res) = try_elaborate_case_view_pattern(
                            exec,
                            elab,
                            file,
                            scrutinee_ty,
                            s,
                            &[],
                            mutable,
                            span,
                        )? {
                            return Ok(case_res);
                        }
                        if let Some(var_res) = try_elaborate_variant_pattern_view(
                            exec,
                            elab,
                            file,
                            pat_id,
                            scrutinee_ty,
                            s,
                            VariantViewPayloadInput::Unit,
                            mutable,
                            pat.span,
                            span,
                        )? {
                            return Ok(var_res);
                        }
                    }
                    let pat_ir = if let Some(d) = enum_decl {
                        if let Some(vidx) = vidx_opt {
                            elab.body.pat_variant(d, vidx, &[], span)
                        } else if let Some(grp) = try_elaborate_enum_group_pattern(
                            exec,
                            elab,
                            d,
                            s,
                            matches!(elab.pool().view(scrutinee_ty.core), TermData::Pointer(_)),
                            span,
                        ) {
                            return Ok(grp);
                        } else {
                            if !elab.undo.in_speculative_probe() {
                                let ename = elab
                                    .pt
                                    .fcu
                                    .decls
                                    .meta(d)
                                    .map(|m| elab.pool().sym_str(m.name).to_string())
                                    .unwrap_or_else(|| format!("enum#{}", d.0));
                                let diag = elab.emit_error(
                                    pat.span,
                                    Some(2201),
                                    format!("enum `{ename}` has no variant `{s}`"),
                                );
                                return Err(ElabError::Failed(diag));
                            }
                            return Ok(ElabPattern::approx(
                                elab.body.pat_wild(span),
                                PaPattern::Wild,
                            ));
                        }
                    } else {
                        crate::exprs::unify_binding_type(
                            elab,
                            TypeRef::from_closed(TermId::SYMBOL),
                            scrutinee_ty,
                            pat.span,
                        )?;
                        let sym = elab.intern_sym(s);
                        let term = elab
                            .pool()
                            .intern_term(elab.tid(), &semantic_pool::TermKey::ValSymbol(sym));
                        elab.body.pat_lit_term(term, span)
                    };
                    let tag_name = enum_decl
                        .map(|d| strip_enum_prefix(elab.pt.fcu, d, s).to_string())
                        .unwrap_or_else(|| s.clone());
                    let payload = bare_variant_pa_payload(exec, elab, enum_decl, vidx_opt);
                    Ok(ElabPattern {
                        pat_id: pat_ir,
                        pa_pat: PaPattern::EnumVariant {
                            tag: VariantTag::named(tag_name),
                            payload,
                        },
                        structural_exact: enum_decl.is_some()
                            && vidx_opt.is_some()
                            && !matches!(elab.pool().view(scrutinee_ty.core), TermData::Pointer(_)),
                    })
                }
                OwnedExprKind::Projection(_, name) => {
                    // A symbol-rooted constant pattern can be a grouped
                    // leaf or an entire subgroup. Keep the full enum path.
                    let mut root = effective_expr;
                    while let OwnedExprKind::Projection(base, _) = file.expr(root).kind {
                        root = base;
                    }
                    let path;
                    let name = if matches!(
                        file.expr(root).kind,
                        OwnedExprKind::Lit(OwnedLit::Symbol(_))
                    ) {
                        path = extract_expr_head_name(file, effective_expr);
                        &path
                    } else {
                        name
                    };
                    let (enum_decl, vidx_opt) =
                        resolve_enum_variant(exec, elab, scrutinee_ty.core, name);
                    let pat_ir = if let Some(d) = enum_decl {
                        let Some(vidx) = vidx_opt else {
                            if let Some(group) = try_elaborate_enum_group_pattern(
                                exec,
                                elab,
                                d,
                                name,
                                matches!(elab.pool().view(scrutinee_ty.core), TermData::Pointer(_)),
                                span,
                            ) {
                                return Ok(group);
                            }
                            if !elab.undo.in_speculative_probe() {
                                let ename = elab
                                    .pt
                                    .fcu
                                    .decls
                                    .meta(d)
                                    .map(|m| elab.pool().sym_str(m.name).to_string())
                                    .unwrap_or_else(|| format!("enum#{}", d.0));
                                let diag = elab.emit_error(
                                    pat.span,
                                    Some(2201),
                                    format!("enum `{ename}` has no variant `{name}`"),
                                );
                                return Err(ElabError::Failed(diag));
                            }
                            elab.body.pat_variant(d, 0, &[], span);
                            return Ok(ElabPattern::approx(
                                elab.body.pat_wild(span),
                                PaPattern::Wild,
                            ));
                        };
                        elab.body.pat_variant(d, vidx, &[], span)
                    } else {
                        let sym = elab.intern_sym(name);
                        let term = elab
                            .pool()
                            .intern_term(elab.tid(), &semantic_pool::TermKey::ValSymbol(sym));
                        elab.body.pat_lit_term(term, span)
                    };
                    let tag_name = enum_decl
                        .map(|d| strip_enum_prefix(elab.pt.fcu, d, name).to_string())
                        .unwrap_or_else(|| name.clone());
                    let payload = bare_variant_pa_payload(exec, elab, enum_decl, vidx_opt);
                    Ok(ElabPattern {
                        pat_id: pat_ir,
                        pa_pat: PaPattern::EnumVariant {
                            tag: VariantTag::named(tag_name),
                            payload,
                        },
                        structural_exact: enum_decl.is_some()
                            && vidx_opt.is_some()
                            && !matches!(elab.pool().view(scrutinee_ty.core), TermData::Pointer(_)),
                    })
                }
                OwnedExprKind::ResolvedDef { name, .. } | OwnedExprKind::UnresolvedIdent(name) => {
                    let (enum_decl, vidx_opt) =
                        resolve_enum_variant(exec, elab, scrutinee_ty.core, name);
                    let pat_ir = if let (Some(d), Some(vidx)) = (enum_decl, vidx_opt) {
                        elab.body.pat_variant(d, vidx, &[], span)
                    } else {
                        let sym = elab.intern_sym(name);
                        let term = elab
                            .pool()
                            .intern_term(elab.tid(), &semantic_pool::TermKey::ValSymbol(sym));
                        elab.body.pat_lit_term(term, span)
                    };
                    let tag_name = enum_decl
                        .map(|d| strip_enum_prefix(elab.pt.fcu, d, name).to_string())
                        .unwrap_or_else(|| name.clone());
                    let payload = bare_variant_pa_payload(exec, elab, enum_decl, vidx_opt);
                    Ok(ElabPattern {
                        pat_id: pat_ir,
                        pa_pat: PaPattern::EnumVariant {
                            tag: VariantTag::named(tag_name),
                            payload,
                        },
                        structural_exact: enum_decl.is_some()
                            && vidx_opt.is_some()
                            && !matches!(elab.pool().view(scrutinee_ty.core), TermData::Pointer(_)),
                    })
                }
                OwnedExprKind::Path { segments, .. } => {
                    let name = segments.last().map(|s| s.name.as_str()).unwrap_or("const");
                    let (enum_decl, vidx_opt) =
                        resolve_enum_variant(exec, elab, scrutinee_ty.core, name);
                    let pat_ir = if let Some(d) = enum_decl {
                        let Some(vidx) = vidx_opt else {
                            if !elab.undo.in_speculative_probe() && segments.len() >= 2 {
                                let ename = elab
                                    .pt
                                    .fcu
                                    .decls
                                    .meta(d)
                                    .map(|m| elab.pool().sym_str(m.name).to_string())
                                    .unwrap_or_else(|| format!("enum#{}", d.0));
                                let diag = elab.emit_error(
                                    pat.span,
                                    Some(2201),
                                    format!("enum `{ename}` has no variant `{name}`"),
                                );
                                return Err(ElabError::Failed(diag));
                            }
                            let sym = elab.intern_sym(name);
                            let term = elab
                                .pool()
                                .intern_term(elab.tid(), &semantic_pool::TermKey::ValSymbol(sym));
                            elab.body.pat_lit_term(term, span);
                            return Ok(ElabPattern::approx(
                                elab.body.pat_wild(span),
                                PaPattern::EnumVariant {
                                    tag: VariantTag::named(name.to_string()),
                                    payload: VariantPayloadPattern::Unit,
                                },
                            ));
                        };
                        elab.body.pat_variant(d, vidx, &[], span)
                    } else {
                        let sym = elab.intern_sym(name);
                        let term = elab
                            .pool()
                            .intern_term(elab.tid(), &semantic_pool::TermKey::ValSymbol(sym));
                        elab.body.pat_lit_term(term, span)
                    };
                    let tag_name = enum_decl
                        .map(|d| strip_enum_prefix(elab.pt.fcu, d, name).to_string())
                        .unwrap_or_else(|| name.to_string());
                    let payload = bare_variant_pa_payload(exec, elab, enum_decl, vidx_opt);
                    Ok(ElabPattern {
                        pat_id: pat_ir,
                        pa_pat: PaPattern::EnumVariant {
                            tag: VariantTag::named(tag_name),
                            payload,
                        },
                        structural_exact: enum_decl.is_some()
                            && vidx_opt.is_some()
                            && !matches!(elab.pool().view(scrutinee_ty.core), TermData::Pointer(_)),
                    })
                }
                OwnedExprKind::Unit => Ok(ElabPattern {
                    pat_id: elab.body.pat_unit(span),
                    pa_pat: PaPattern::Wild,
                    structural_exact: scrutinee_ty.core == TermId::VOID,
                }),
                _ => Ok(ElabPattern::approx(
                    elab.body.pat_wild(span),
                    PaPattern::EnumVariant {
                        tag: VariantTag::named(format!("expr:{}", expr_id.0)),
                        payload: VariantPayloadPattern::Unit,
                    },
                )),
            }
        }
        OwnedPatternKind::Tuple(elems) => {
            let is_native_tuple = matches!(elab.pool().view(scrutinee_ty.core), TermData::Tuple(_))
                || matches!(
                    elab.pool().view(scrutinee_ty.core),
                    TermData::NormalForm { head, .. }
                        if elab.pt.fcu.protocols.tuple_nf_decl == Some(head)
                );
            if !is_native_tuple && scrutinee_ty.core != TermId::VOID {
                if let Some(tpv_res) = try_elaborate_tuple_pattern_view(
                    exec,
                    elab,
                    file,
                    pat_id,
                    elems,
                    scrutinee_ty,
                    mutable,
                    file.pat(pat_id).span,
                    span,
                )? {
                    return Ok(tpv_res);
                }
                let diag = elab.emit_error(
                    pat.span,
                    Some(2236),
                    "tuple pattern requires a tuple or a TuplePatternView implementation",
                );
                return Err(ElabError::Failed(diag));
            }
            let elem_tys = extract_tuple_elem_tys(elab.pool(), scrutinee_ty.core);
            if elem_tys.len() != elems.len() {
                let diag = elab.emit_error(
                    pat.span,
                    Some(2236),
                    format!(
                        "tuple pattern has {} elements, but the scrutinee has {}",
                        elems.len(),
                        elem_tys.len()
                    ),
                );
                return Err(ElabError::Failed(diag));
            }
            let mut body_pats = SmallVec::<[PatId; 8]>::with_capacity(elems.len());
            let mut pa_pats = Vec::with_capacity(elems.len());
            let mut all_exact = true;
            for (i, (&ep, &core)) in elems.iter().zip(&elem_tys).enumerate() {
                let ety = crate::exprs::compact_projected_type_ref(
                    elab.pool(),
                    elab.tid(),
                    core,
                    scrutinee_ty.env,
                );
                let el = with_place_step(elab, PaPlaceStep::TupleField(i), |elab| {
                    elaborate_pattern(exec, elab, file, ep, ety, mutable)
                })?;
                all_exact &= el.structural_exact;
                body_pats.push(el.pat_id);
                pa_pats.push(el.pa_pat);
            }
            Ok(ElabPattern {
                pat_id: elab.body.pat_tuple(&body_pats, span),
                pa_pat: PaPattern::Tuple(pa_pats),
                structural_exact: all_exact,
            })
        }
        OwnedPatternKind::Projection(_base, vname) => {
            let full_vname = extract_pat_head_name(file, pat_id);
            let lookup_name = if full_vname.is_empty() {
                vname.as_str()
            } else {
                full_vname.as_str()
            };
            let (enum_decl, vidx_opt) =
                resolve_enum_variant(exec, elab, scrutinee_ty.core, lookup_name);
            if enum_decl.is_none()
                && let Some(case_res) = try_elaborate_case_view_pattern(
                    exec,
                    elab,
                    file,
                    scrutinee_ty,
                    lookup_name,
                    &[],
                    mutable,
                    span,
                )?
            {
                return Ok(case_res);
            }
            let pat_ir = if let Some(d) = enum_decl {
                if let Some(vidx) = vidx_opt {
                    elab.body.pat_variant(d, vidx, &[], span)
                } else if let Some(grp) = try_elaborate_enum_group_pattern(
                    exec,
                    elab,
                    d,
                    lookup_name,
                    matches!(elab.pool().view(scrutinee_ty.core), TermData::Pointer(_)),
                    span,
                ) {
                    return Ok(grp);
                } else {
                    if !elab.undo.in_speculative_probe() {
                        let ename = elab
                            .pt
                            .fcu
                            .decls
                            .meta(d)
                            .map(|m| elab.pool().sym_str(m.name).to_string())
                            .unwrap_or_else(|| format!("enum#{}", d.0));
                        let diag = elab.emit_error(
                            pat.span,
                            Some(2201),
                            format!("enum `{ename}` has no variant `{lookup_name}`"),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                    return Ok(ElabPattern::approx(
                        elab.body.pat_wild(span),
                        PaPattern::Wild,
                    ));
                }
            } else {
                let sym = elab.intern_sym(lookup_name);
                let term = elab
                    .pool()
                    .intern_term(elab.tid(), &semantic_pool::TermKey::ValSymbol(sym));
                elab.body.pat_lit_term(term, span)
            };
            let tag_name = enum_decl
                .map(|d| strip_enum_prefix(elab.pt.fcu, d, lookup_name).to_string())
                .unwrap_or_else(|| lookup_name.to_string());
            let payload = bare_variant_pa_payload(exec, elab, enum_decl, vidx_opt);
            Ok(ElabPattern {
                pat_id: pat_ir,
                pa_pat: PaPattern::EnumVariant {
                    tag: VariantTag::named(tag_name),
                    payload,
                },
                structural_exact: enum_decl.is_some()
                    && vidx_opt.is_some()
                    && !matches!(elab.pool().view(scrutinee_ty.core), TermData::Pointer(_)),
            })
        }
        OwnedPatternKind::AppTuple(head, args) => {
            let vname = extract_pat_head_name(file, *head);
            let (enum_decl, vidx_opt, shape_opt, field_tys) =
                resolve_enum_variant_with_fields(exec, elab, scrutinee_ty.core, &vname);
            // Custom `case` pattern view on a struct/nominal (`pub case adult(*self) -> ?T`):
            // when scrutinee is not an enum, look up an inherent `case` view method and desugar
            // to `PatView::Then(Binding(s), CallDirect(case_decl, &s), OptionalPresent(args...))`!
            if enum_decl.is_none()
                && let Some(case_res) = try_elaborate_case_view_pattern(
                    exec,
                    elab,
                    file,
                    scrutinee_ty,
                    &vname,
                    args,
                    mutable,
                    span,
                )?
            {
                return Ok(case_res);
            }
            if enum_decl.is_none() && scrutinee_ty.core != TermId::ANY_TYPE {
                if let Some(tag_sym_name) = extract_symbol_pat_head(file, *head) {
                    if let Some(var_res) = try_elaborate_variant_pattern_view(
                        exec,
                        elab,
                        file,
                        pat_id,
                        scrutinee_ty,
                        tag_sym_name,
                        VariantViewPayloadInput::Tuple(args),
                        mutable,
                        pat.span,
                        span,
                    )? {
                        return Ok(var_res);
                    }
                    if !elab.undo.in_speculative_probe() {
                        let ty_str = elab.format_type_ref(scrutinee_ty);
                        let diag = elab.emit_error(
                            pat.span,
                            Some(2201),
                            format!(
                                "type `{ty_str}` does not implement `VariantPatternView` (or `case {tag_sym_name}`) for `.{tag_sym_name}(...)` pattern"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                } else if has_variant_pattern_view_impl(exec, elab, scrutinee_ty.core) {
                    if !elab.undo.in_speculative_probe() {
                        let ty_str = elab.format_type_ref(scrutinee_ty);
                        let diag = elab.emit_error(
                            file.pat(*head).span,
                            Some(2201),
                            format!(
                                "application pattern on `VariantPatternView` type `{ty_str}` requires a `.symbol` head"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
            }
            let vidx = if let Some(d) = enum_decl {
                let vi = match vidx_opt {
                    Some(vi) => vi,
                    None => {
                        if !elab.undo.in_speculative_probe() {
                            let ename = elab
                                .pt
                                .fcu
                                .decls
                                .meta(d)
                                .map(|m| elab.pool().sym_str(m.name).to_string())
                                .unwrap_or_else(|| format!("enum#{}", d.0));
                            let diag = elab.emit_error(
                                pat.span,
                                Some(2201),
                                format!("enum `{ename}` has no variant `{vname}`"),
                            );
                            return Err(ElabError::Failed(diag));
                        }
                        0
                    }
                };
                if !elab.undo.in_speculative_probe() {
                    if matches!(shape_opt, Some(VariantShape::Unit)) && !args.is_empty() {
                        let diag = elab.emit_error(
                            pat.span,
                            Some(2202),
                            format!(
                                "unit variant `{vname}` cannot be matched with a tuple payload pattern"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                    if matches!(shape_opt, Some(VariantShape::Tuple))
                        && args.len() != field_tys.len()
                    {
                        let diag = elab.emit_error(
                            pat.span,
                            Some(2202),
                            format!(
                                "variant `{vname}` expects {} field(s), found {}",
                                field_tys.len(),
                                args.len()
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
                vi
            } else {
                0
            };
            // Partial move of a non-Copy payload out of a custom-`Drop` enum variant bypasses
            // enum `Drop.drop(*self)` (Issue 0097).
            if !elab.undo.in_speculative_probe()
                && enum_decl.is_some()
                && let TermData::Nominal { .. } = elab.pool().view(scrutinee_ty.core)
            {
                let has_drop = elab.pt.fcu.protocols.drop_trait.is_some_and(|dt| {
                    elab.pt
                        .ensure_trait_impl_headers_for_term(dt, scrutinee_ty.core, exec);
                    elab.pt.fcu.type_satisfies_trait_impl(dt, scrutinee_ty.core)
                });
                if has_drop {
                    for (i, &ap) in args.iter().enumerate() {
                        if matches!(file.pat(ap).kind, OwnedPatternKind::Wild) {
                            continue;
                        }
                        if let Some(&fc) = field_tys.get(i)
                            && crate::exprs::is_type_provably_non_copy(exec, elab, fc)
                        {
                            let diag = elab.emit_error(
                                pat.span,
                                Some(2236),
                                format!(
                                    "cannot partially move non-Copy field out of `Drop` enum variant `{vname}`"
                                ),
                            );
                            return Err(ElabError::Failed(diag));
                        }
                    }
                }
            }
            let tag_name = enum_decl
                .map(|d| strip_enum_prefix(elab.pt.fcu, d, &vname).to_string())
                .unwrap_or(vname);
            let mut body_fields = SmallVec::<[PatId; 4]>::with_capacity(args.len());
            let mut pa_fields = Vec::with_capacity(args.len());
            let mut all_exact = enum_decl.is_some()
                && vidx_opt.is_some()
                && !matches!(elab.pool().view(scrutinee_ty.core), TermData::Pointer(_));
            for (i, &ap) in args.iter().enumerate() {
                let fty = field_tys
                    .get(i)
                    .copied()
                    .map(|c| {
                        let fenv = if !scrutinee_ty.env.is_empty()
                            && crate::exprs::term_contains_hole(elab.pool(), c, 0)
                        {
                            scrutinee_ty.env
                        } else {
                            fcu::RuntimeEnvId::EMPTY
                        };
                        TypeRef::new(c, fenv)
                    })
                    .unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE));
                let el = with_place_step(
                    elab,
                    PaPlaceStep::VariantTupleField {
                        tag: VariantTag::named(tag_name.clone()),
                        index: i,
                    },
                    |elab| projection(elab, ap, fty),
                )?;
                all_exact &= el.structural_exact;
                body_fields.push(el.pat_id);
                pa_fields.push(el.pa_pat);
            }
            let pat_ir =
                elab.body
                    .pat_variant(enum_decl.unwrap_or(DeclId(0)), vidx, &body_fields, span);
            let pa_payload = if matches!(shape_opt, Some(VariantShape::Struct))
                && let Some(ed) = enum_decl
                && let Some(vi) = vidx_opt
                && let Ok(hdr) = elab.pt.ensure_nominal_header(ed, exec).copied()
            {
                let variants = comptime_vm::decode_nominal_variants(elab.pool(), hdr.variants);
                if let Some(vspec) = variants.get(vi as usize)
                    && vspec.fields.len() == pa_fields.len()
                {
                    let mut map = BTreeMap::new();
                    for (f, p) in vspec.fields.iter().zip(pa_fields.into_iter()) {
                        map.insert(elab.pool().sym_str(f.name).to_string(), p);
                    }
                    VariantPayloadPattern::Record(map)
                } else {
                    VariantPayloadPattern::Tuple(pa_fields)
                }
            } else {
                VariantPayloadPattern::Tuple(pa_fields)
            };
            Ok(ElabPattern {
                pat_id: pat_ir,
                pa_pat: PaPattern::EnumVariant {
                    tag: VariantTag::named(tag_name),
                    payload: pa_payload,
                },
                structural_exact: all_exact,
            })
        }
        OwnedPatternKind::AppStruct(head, fields) => {
            let vname = extract_pat_head_name(file, *head);
            let (enum_decl, vidx_opt, ordered_fields) =
                resolve_enum_variant_named_fields(exec, elab, scrutinee_ty.core, &vname);
            if enum_decl.is_none() && scrutinee_ty.core != TermId::ANY_TYPE {
                if let Some(tag_sym_name) = extract_symbol_pat_head(file, *head) {
                    if let Some(var_res) = try_elaborate_variant_pattern_view(
                        exec,
                        elab,
                        file,
                        pat_id,
                        scrutinee_ty,
                        tag_sym_name,
                        VariantViewPayloadInput::Struct {
                            fields,
                            has_rest: false,
                        },
                        mutable,
                        pat.span,
                        span,
                    )? {
                        return Ok(var_res);
                    }
                    if !elab.undo.in_speculative_probe() {
                        let ty_str = elab.format_type_ref(scrutinee_ty);
                        let diag = elab.emit_error(
                            pat.span,
                            Some(2201),
                            format!(
                                "type `{ty_str}` does not implement `VariantPatternView` for `.{tag_sym_name} {{ ... }}` pattern"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                } else if has_variant_pattern_view_impl(exec, elab, scrutinee_ty.core) {
                    if !elab.undo.in_speculative_probe() {
                        let ty_str = elab.format_type_ref(scrutinee_ty);
                        let diag = elab.emit_error(
                            file.pat(*head).span,
                            Some(2201),
                            format!(
                                "extended application pattern on `VariantPatternView` type `{ty_str}` requires a `.symbol` head"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
                if let Some(res) = try_elaborate_struct_or_map_pattern_view(
                    exec,
                    elab,
                    file,
                    pat_id,
                    scrutinee_ty,
                    fields,
                    false,
                    mutable,
                    pat.span,
                    span,
                )? {
                    return Ok(res);
                }
            }
            let vidx = if let Some(d) = enum_decl {
                let vi = match vidx_opt {
                    Some(vi) => vi,
                    None => {
                        if !elab.undo.in_speculative_probe() {
                            let ename = elab
                                .pt
                                .fcu
                                .decls
                                .meta(d)
                                .map(|m| elab.pool().sym_str(m.name).to_string())
                                .unwrap_or_else(|| format!("enum#{}", d.0));
                            let diag = elab.emit_error(
                                pat.span,
                                Some(2201),
                                format!("enum `{ename}` has no variant `{vname}`"),
                            );
                            return Err(ElabError::Failed(diag));
                        }
                        0
                    }
                };
                if !elab.undo.in_speculative_probe() {
                    for fp in fields {
                        if !ordered_fields.iter().any(|(n, _)| n == &fp.name) {
                            let diag = elab.emit_error(
                                fp.span,
                                Some(2201),
                                format!("variant `{vname}` has no field `{}`", fp.name),
                            );
                            return Err(ElabError::Failed(diag));
                        }
                    }
                }
                vi
            } else {
                0
            };
            if !elab.undo.in_speculative_probe()
                && enum_decl.is_some()
                && let TermData::Nominal { .. } = elab.pool().view(scrutinee_ty.core)
            {
                let has_drop = elab.pt.fcu.protocols.drop_trait.is_some_and(|dt| {
                    elab.pt
                        .ensure_trait_impl_headers_for_term(dt, scrutinee_ty.core, exec);
                    elab.pt.fcu.type_satisfies_trait_impl(dt, scrutinee_ty.core)
                });
                if has_drop {
                    for fp in fields {
                        if matches!(file.pat(fp.pat).kind, OwnedPatternKind::Wild) {
                            continue;
                        }
                        if let Some(&(_, fc)) = ordered_fields.iter().find(|(n, _)| n == &fp.name)
                            && crate::exprs::is_type_provably_non_copy(exec, elab, fc)
                        {
                            let diag = elab.emit_error(
                                pat.span,
                                Some(2236),
                                format!(
                                    "cannot partially move non-Copy field `{}` out of `Drop` enum variant `{vname}`",
                                    fp.name
                                ),
                            );
                            return Err(ElabError::Failed(diag));
                        }
                    }
                }
            }
            let tag_name = enum_decl
                .map(|d| strip_enum_prefix(elab.pt.fcu, d, &vname).to_string())
                .unwrap_or(vname);
            let mut pa_fields = BTreeMap::new();
            let mut body_fields = SmallVec::<[PatId; 4]>::new();
            let mut all_exact = enum_decl.is_some()
                && vidx_opt.is_some()
                && !ordered_fields.is_empty()
                && !matches!(elab.pool().view(scrutinee_ty.core), TermData::Pointer(_));
            if !ordered_fields.is_empty() {
                body_fields.reserve(ordered_fields.len());
                // Elaborate and emit fields in declared field order (padding omitted fields with `_`)
                // so positional extraction matches layout AND forward field guards are rejected!
                for (decl_name, decl_ty) in &ordered_fields {
                    if let Some(fp) = fields.iter().find(|f| f.name == *decl_name) {
                        let fty = crate::exprs::compact_projected_type_ref(
                            elab.pool(),
                            elab.tid(),
                            *decl_ty,
                            scrutinee_ty.env,
                        );
                        let el = with_place_step(
                            elab,
                            PaPlaceStep::VariantRecordField {
                                tag: VariantTag::named(tag_name.clone()),
                                field: fp.name.clone(),
                            },
                            |elab| projection(elab, fp.pat, fty),
                        )?;
                        all_exact &= el.structural_exact;
                        body_fields.push(el.pat_id);
                        pa_fields.insert(fp.name.clone(), el.pa_pat);
                    } else {
                        body_fields.push(elab.body.pat_wild(span));
                    }
                }
            } else {
                for fp in fields {
                    let fty = TypeRef::from_closed(TermId::ANY_TYPE);
                    let el = with_place_step(
                        elab,
                        PaPlaceStep::VariantRecordField {
                            tag: VariantTag::named(tag_name.clone()),
                            field: fp.name.clone(),
                        },
                        |elab| projection(elab, fp.pat, fty),
                    )?;
                    all_exact &= el.structural_exact;
                    body_fields.push(el.pat_id);
                    pa_fields.insert(fp.name.clone(), el.pa_pat);
                }
            }
            let pat_ir =
                elab.body
                    .pat_variant(enum_decl.unwrap_or(DeclId(0)), vidx, &body_fields, span);
            Ok(ElabPattern {
                pat_id: pat_ir,
                pa_pat: PaPattern::EnumVariant {
                    tag: VariantTag::named(tag_name),
                    payload: VariantPayloadPattern::Record(pa_fields),
                },
                structural_exact: all_exact,
            })
        }
        OwnedPatternKind::Struct {
            head,
            fields,
            has_rest,
        } => {
            let vname = extract_pat_head_name(file, *head);
            let (is_enum, enum_decl, vidx_opt, ordered_fields) =
                resolve_struct_or_variant_fields(exec, elab, scrutinee_ty.core, &vname);
            if !is_enum && scrutinee_ty.core != TermId::ANY_TYPE {
                if let Some(tag_sym_name) = extract_symbol_pat_head(file, *head) {
                    if let Some(var_res) = try_elaborate_variant_pattern_view(
                        exec,
                        elab,
                        file,
                        pat_id,
                        scrutinee_ty,
                        tag_sym_name,
                        VariantViewPayloadInput::Struct {
                            fields,
                            has_rest: *has_rest,
                        },
                        mutable,
                        pat.span,
                        span,
                    )? {
                        return Ok(var_res);
                    }
                    if !elab.undo.in_speculative_probe() {
                        let ty_str = elab.format_type_ref(scrutinee_ty);
                        let diag = elab.emit_error(
                            pat.span,
                            Some(2201),
                            format!(
                                "type `{ty_str}` does not implement `VariantPatternView` for `.{tag_sym_name} {{ ... }}` pattern"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                } else if !matches!(file.pat(*head).kind, OwnedPatternKind::Wild)
                    && has_variant_pattern_view_impl(exec, elab, scrutinee_ty.core)
                {
                    let matches_own_struct_name = enum_decl
                        .and_then(|d| elab.pt.fcu.decls.meta(d))
                        .is_some_and(|m| elab.pool().sym_str(m.name) == vname);
                    if !matches_own_struct_name && !elab.undo.in_speculative_probe() {
                        let ty_str = elab.format_type_ref(scrutinee_ty);
                        let diag = elab.emit_error(
                            file.pat(*head).span,
                            Some(2201),
                            format!(
                                "extended application pattern on `VariantPatternView` type `{ty_str}` requires a `.symbol` head"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
            }
            if !is_enum {
                let all_physical = !ordered_fields.is_empty()
                    && fields
                        .iter()
                        .all(|fp| ordered_fields.iter().any(|(n, _)| n == &fp.name));
                let prefer_view = !all_physical
                    || has_struct_or_map_pattern_view_impl(exec, elab, scrutinee_ty.core);
                if prefer_view {
                    if let Some(res) = try_elaborate_struct_or_map_pattern_view(
                        exec,
                        elab,
                        file,
                        pat_id,
                        scrutinee_ty,
                        fields,
                        matches!(file.pat(*head).kind, OwnedPatternKind::Wild),
                        mutable,
                        pat.span,
                        span,
                    )? {
                        return Ok(res);
                    }
                }
            }
            let vidx = if is_enum {
                match vidx_opt {
                    Some(vi) => vi,
                    None => {
                        if !elab.undo.in_speculative_probe() {
                            let ename = enum_decl
                                .and_then(|d| elab.pt.fcu.decls.meta(d))
                                .map(|m| elab.pool().sym_str(m.name).to_string())
                                .unwrap_or_else(|| "enum".to_string());
                            let diag = elab.emit_error(
                                pat.span,
                                Some(2201),
                                format!("enum `{ename}` has no variant `{vname}`"),
                            );
                            return Err(ElabError::Failed(diag));
                        }
                        0
                    }
                }
            } else {
                0
            };
            if !is_enum {
                check_packed_ptr_struct_pattern(
                    exec,
                    elab,
                    file,
                    scrutinee_ty.core,
                    enum_decl,
                    fields,
                    pat.span,
                )?;
                check_volatile_ptr_struct_pattern(
                    exec,
                    elab,
                    file,
                    scrutinee_ty.core,
                    enum_decl,
                    fields,
                )?;
            }
            if !is_enum && let Some(sdecl) = enum_decl {
                check_struct_pattern_access(
                    exec,
                    elab,
                    sdecl,
                    scrutinee_ty,
                    &ordered_fields,
                    fields,
                    *has_rest,
                    pat.span,
                )?;
            }
            if !elab.undo.in_speculative_probe() && (!ordered_fields.is_empty() || is_enum) {
                for fp in fields {
                    if ordered_fields.iter().all(|(n, _)| n != &fp.name) {
                        let target_desc = if is_enum {
                            format!("variant `{vname}`")
                        } else {
                            enum_decl
                                .and_then(|d| elab.pt.fcu.decls.meta(d))
                                .map(|m| format!("struct `{}`", elab.pool().sym_str(m.name)))
                                .unwrap_or_else(|| "record".to_string())
                        };
                        let diag = elab.emit_error(
                            fp.span,
                            Some(2201),
                            format!("{target_desc} has no field `{}`", fp.name),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
            }
            // Partial move out of a `Drop` struct or enum using `...`, or out of a custom-`Drop`
            // enum variant (Issue 0097), is forbidden unless every bound field is `Copy`.
            // Full struct destructuring without `...` on a custom-`Drop` struct flows into
            // `fcu_verify::affine_cleanup` so `Drop.drop(*self)` field accesses are checked (`E7408`)
            // and user `Drop` executes per `docs/resource-management/drop-elaboration.md:117-136`.
            if *has_rest || is_enum {
                if let TermData::Nominal { .. } = elab.pool().view(scrutinee_ty.core) {
                    let has_drop = elab.pt.fcu.protocols.drop_trait.is_some_and(|dt| {
                        elab.pt
                            .ensure_trait_impl_headers_for_term(dt, scrutinee_ty.core, exec);
                        elab.pt.fcu.type_satisfies_trait_impl(dt, scrutinee_ty.core)
                    });
                    if has_drop {
                        for fp in fields {
                            if matches!(file.pat(fp.pat).kind, OwnedPatternKind::Wild) {
                                continue;
                            }
                            if let Some(&(_, fc)) =
                                ordered_fields.iter().find(|(n, _)| n == &fp.name)
                            {
                                if crate::exprs::is_type_provably_non_copy(exec, elab, fc) {
                                    let msg = if *has_rest {
                                        format!(
                                            "cannot partially move non-Copy field `{}` out of a `Drop` type using `...`",
                                            fp.name
                                        )
                                    } else {
                                        format!(
                                            "cannot partially move non-Copy field `{}` out of `Drop` enum variant `{vname}`",
                                            fp.name
                                        )
                                    };
                                    let diag = elab.emit_error(pat.span, Some(2236), msg);
                                    return Err(ElabError::Failed(diag));
                                }
                            }
                        }
                    }
                }
            }
            let tag_name = if is_enum {
                enum_decl
                    .map(|d| strip_enum_prefix(elab.pt.fcu, d, &vname).to_string())
                    .unwrap_or_else(|| vname.clone())
            } else {
                String::new()
            };
            let mut body_fields = SmallVec::<[PatId; 4]>::new();
            let mut pa_fields = BTreeMap::new();
            let mut all_exact = !ordered_fields.is_empty()
                && !matches!(elab.pool().view(scrutinee_ty.core), TermData::Pointer(_));
            if !ordered_fields.is_empty() {
                body_fields.reserve(ordered_fields.len());
                // Elaborate and emit fields in declared field order (padding omitted fields with `_`)
                // so positional extraction matches struct/variant layout AND forward field guards
                // referencing later-declared fields are rejected!
                for (decl_name, decl_ty) in &ordered_fields {
                    if let Some(fp) = fields.iter().find(|f| f.name == *decl_name) {
                        let fty = crate::exprs::compact_projected_type_ref(
                            elab.pool(),
                            elab.tid(),
                            *decl_ty,
                            scrutinee_ty.env,
                        );
                        let step = if is_enum {
                            PaPlaceStep::VariantRecordField {
                                tag: VariantTag::named(tag_name.clone()),
                                field: fp.name.clone(),
                            }
                        } else {
                            PaPlaceStep::RecordField(fp.name.clone())
                        };
                        let el = with_place_step(elab, step, |elab| projection(elab, fp.pat, fty))?;
                        all_exact &= el.structural_exact;
                        body_fields.push(el.pat_id);
                        pa_fields.insert(fp.name.clone(), el.pa_pat);
                    } else {
                        body_fields.push(elab.body.pat_wild(span));
                    }
                }
            } else {
                for fp in fields {
                    let fty = TypeRef::from_closed(TermId::ANY_TYPE);
                    let step = if is_enum {
                        PaPlaceStep::VariantRecordField {
                            tag: VariantTag::named(tag_name.clone()),
                            field: fp.name.clone(),
                        }
                    } else {
                        PaPlaceStep::RecordField(fp.name.clone())
                    };
                    let el = with_place_step(elab, step, |elab| projection(elab, fp.pat, fty))?;
                    all_exact &= el.structural_exact;
                    body_fields.push(el.pat_id);
                    pa_fields.insert(fp.name.clone(), el.pa_pat);
                }
            }
            if is_enum {
                let pat_ir =
                    elab.body
                        .pat_variant(enum_decl.unwrap_or(DeclId(0)), vidx, &body_fields, span);
                Ok(ElabPattern {
                    pat_id: pat_ir,
                    pa_pat: PaPattern::EnumVariant {
                        tag: VariantTag::named(tag_name),
                        payload: VariantPayloadPattern::Record(pa_fields),
                    },
                    structural_exact: all_exact && enum_decl.is_some() && vidx_opt.is_some(),
                })
            } else if matches!(elab.pool().view(scrutinee_ty.core), TermData::Record(_)) {
                let anon_fields: SmallVec<[(fcu::SymId, PatId); 4]> = ordered_fields
                    .iter()
                    .zip(body_fields.iter())
                    .map(|((fname, _), &pid)| (elab.intern_sym(fname), pid))
                    .collect();
                Ok(ElabPattern {
                    pat_id: elab.body.pat_anon_record(&anon_fields, span),
                    pa_pat: PaPattern::Record(pa_fields),
                    structural_exact: all_exact,
                })
            } else {
                Ok(ElabPattern {
                    pat_id: elab.body.pat_tuple(&body_fields, span),
                    pa_pat: PaPattern::Record(pa_fields),
                    structural_exact: all_exact,
                })
            }
        }
        OwnedPatternKind::List { elems, rest } => {
            if let Some(res) = try_elaborate_list_pattern_view(
                exec,
                elab,
                file,
                pat_id,
                scrutinee_ty,
                elems,
                *rest,
                mutable,
                pat.span,
                span,
            )? {
                return Ok(res);
            }
            let diag = elab.emit_error(
                pat.span,
                Some(2236),
                "list pattern requires a list pattern view",
            );
            Err(ElabError::Failed(diag))
        }
        OwnedPatternKind::Concat(lhs_id, rhs_id) => elaborate_concat_pattern_view(
            exec,
            elab,
            file,
            pat_id,
            scrutinee_ty,
            *lhs_id,
            *rhs_id,
            mutable,
            pat.span,
            span,
        ),
        OwnedPatternKind::Range {
            start,
            end,
            inclusive,
        } => {
            let is_float_scrut = matches!(
                elab.pool().view(scrutinee_ty.core),
                TermData::Primitive(
                    Primitive::F16
                        | Primitive::Bf16
                        | Primitive::F32
                        | Primitive::F64
                        | Primitive::Float
                )
            );
            let is_builtin_int_or_char_range = matches!(
                elab.pool().view(scrutinee_ty.core),
                TermData::Primitive(
                    Primitive::I8
                        | Primitive::I16
                        | Primitive::I32
                        | Primitive::I64
                        | Primitive::I128
                        | Primitive::Isize
                        | Primitive::U8
                        | Primitive::U16
                        | Primitive::U32
                        | Primitive::U64
                        | Primitive::U128
                        | Primitive::SizedInt { .. }
                        | Primitive::Usize
                        | Primitive::Integer
                        | Primitive::Char
                )
            );
            let is_builtin_scalar_range = is_builtin_int_or_char_range || is_float_scrut;
            if !is_builtin_scalar_range {
                if let Some(res) = try_elaborate_range_pattern_view(
                    exec,
                    elab,
                    file,
                    pat_id,
                    scrutinee_ty,
                    *start,
                    *end,
                    *inclusive,
                    pat.span,
                    span,
                )? {
                    return Ok(res);
                }
            }
            // Check both endpoints before coverage analysis. Keep the typed
            // expressions for execution so signed minima, literal suffixes
            // and computed bounds follow the ordinary conversion rules.
            let pat_ir = if is_builtin_scalar_range && (start.is_some() || end.is_some()) {
                let mut bound = |id| -> ElabResult<body_ir::ExprId> {
                    let (expr, ty) = elaborate_expr(exec, elab, file, id, Some(scrutinee_ty))?;
                    crate::exprs::unify_expected(elab, ty, scrutinee_ty, file.expr(id).span)?;
                    Ok(expr)
                };
                let lo_expr = start.map(&mut bound).transpose()?;
                let hi_expr = end.map(bound).transpose()?;
                let tmp_loc = elab.alloc_local(
                    scrutinee_ty,
                    LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
                    crate::locals::NO_HIR_LOCAL,
                    OptSymId::NONE,
                );
                let bool_ty = TypeRef::from_closed(TermId::BOOL);
                let mut cond_opt: Option<body_ir::ExprId> = None;
                if let Some(lo_e) = lo_expr {
                    let lhs = elab.body.emit_local(tmp_loc, scrutinee_ty, span);
                    let cmp = elab.body.emit_int_binary(
                        body_ir::IntegerOp::GreaterEqual,
                        lhs,
                        lo_e,
                        bool_ty,
                        span,
                    );
                    cond_opt = Some(cmp);
                }
                if let Some(hi_e) = hi_expr {
                    let lhs = elab.body.emit_local(tmp_loc, scrutinee_ty, span);
                    let op = if *inclusive {
                        body_ir::IntegerOp::LessEqual
                    } else {
                        body_ir::IntegerOp::Less
                    };
                    let cmp = elab.body.emit_int_binary(op, lhs, hi_e, bool_ty, span);
                    cond_opt = Some(match cond_opt {
                        Some(prev) => {
                            elab.body
                                .emit_binary(body_ir::RawOp::AND, prev, cmp, bool_ty, span)
                        }
                        None => cmp,
                    });
                }
                let wild = elab.body.pat_wild(span);
                let bind = elab.body.pat_binding(tmp_loc, wild, span);
                if let Some(cond) = cond_opt {
                    elab.body.pat_guard(bind, cond, span)
                } else {
                    bind
                }
            } else if start.is_none() && end.is_none() {
                elab.body.pat_wild(span)
            } else {
                // Never silently degrade an unsupported range pattern to `PatView::Wild`
                // (Issue 0119): if the scrutinee is neither a built-in scalar range type
                // nor implements `RangePatternView`, reject it cleanly.
                if !elab.undo.in_speculative_probe()
                    && scrutinee_ty.core != TermId::ANY_TYPE
                    && !fcu_tyres::contains_symbolic_param(elab.pool(), scrutinee_ty.core)
                {
                    let got_s = elab.format_type_ref(scrutinee_ty);
                    let diag = elab.emit_error(
                        pat.span,
                        Some(2237),
                        format!(
                            "range pattern is not supported for type `{got_s}` (must be a numeric/char primitive or implement `RangePatternView`)"
                        ),
                    );
                    return Err(ElabError::Failed(diag));
                }
                elab.body.pat_wild(span)
            };
            // Only built-in numeric suffixes preserve the literal magnitude.
            // A user-defined conversion is a computed bound for coverage.
            let literal_bound = |id: Option<crate::hir_repr::OwnedExprId>| {
                let id = id?;
                let (negative, inner) = match file.expr(id).kind {
                    OwnedExprKind::Unary(crate::hir_repr::OwnedUnOp::Neg, inner) => (true, inner),
                    _ => (false, id),
                };
                let raw = match &file.expr(inner).kind {
                    OwnedExprKind::LiteralConversion { literal, suffix } => {
                        let prim = crate::ingest::builtin_name_to_primitive(suffix)?;
                        if !matches!(
                            prim,
                            Primitive::F16
                                | Primitive::Bf16
                                | Primitive::F32
                                | Primitive::F64
                                | Primitive::Usize
                                | Primitive::Isize
                        ) && prim.fixed_integer_layout().is_none()
                        {
                            return None;
                        }
                        *literal
                    }
                    _ => inner,
                };
                match &file.expr(raw).kind {
                    OwnedExprKind::Lit(lit) => Some((negative, lit)),
                    _ => None,
                }
            };
            if is_float_scrut {
                // Ordered comparisons leave NaN uncovered.
                let parse_float_term = |elab: &mut UnitElab<'_, '_, '_>, id| {
                    let (negative, lit) = literal_bound(id)?;
                    let digits = match lit {
                        OwnedLit::Float(s) => crate::exprs::split_float_suffix(s).0,
                        OwnedLit::Integer(s) => s.as_str(),
                        _ => return None,
                    };
                    crate::exprs::intern_float_term_for_ty(
                        elab.pool(),
                        elab.tid(),
                        digits,
                        negative,
                        scrutinee_ty.core,
                    )
                };
                let lo_val = parse_float_term(elab, *start);
                let hi_val = parse_float_term(elab, *end);
                // Compute a canonical predicate ID (top bit 0) from literal endpoints so
                // complementary `P` and `not P` pairs can be detected cleanly while
                // keeping float ranges non-exhaustive on their own (`NaN` uncovered).
                let pred_id = if start.is_none() && end.is_none() {
                    return Ok(ElabPattern::approx(pat_ir, PaPattern::Wild));
                } else {
                    let mut h: u64 = 0xcbf29ce484222325;
                    let mix = |h: &mut u64, v: u64| {
                        *h ^= v;
                        *h = h.wrapping_mul(0x100000001b3);
                    };
                    mix(&mut h, u64::from(*inclusive));
                    match lo_val {
                        Some(t) => {
                            mix(&mut h, 1);
                            mix(&mut h, t.0 as u64);
                        }
                        None => mix(&mut h, start.map_or(0, |e| (e.0 as u64) | 0x1000)),
                    }
                    match hi_val {
                        Some(t) => {
                            mix(&mut h, 2);
                            mix(&mut h, t.0 as u64);
                        }
                        None => mix(&mut h, end.map_or(0, |e| (e.0 as u64) | 0x2000)),
                    }
                    ((h as u32) ^ ((h >> 32) as u32)) & 0x7FFF_FFFF
                };
                return Ok(ElabPattern::approx(
                    pat_ir,
                    PaPattern::Case {
                        id: pred_id,
                        is_predicate: true,
                        payload_ty: None,
                        payload: Box::new(PaPattern::Wild),
                    },
                ));
            }
            let parse_int = |id| -> Option<pattern_automata::IntLit> {
                match literal_bound(id)? {
                    (false, OwnedLit::Integer(s)) => {
                        let mag = parse_uint_pattern_literal(s)?;
                        if let Ok(v) = i128::try_from(mag) {
                            Some(pattern_automata::IntLit::Signed(v))
                        } else {
                            Some(pattern_automata::IntLit::Unsigned(mag))
                        }
                    }
                    (false, OwnedLit::Char(c)) => {
                        Some(pattern_automata::IntLit::Signed(*c as i128))
                    }
                    (true, OwnedLit::Integer(s)) => {
                        let magnitude = parse_uint_pattern_literal(s)?;
                        (magnitude <= i128::MIN.unsigned_abs()).then(|| {
                            pattern_automata::IntLit::Signed(magnitude.wrapping_neg() as i128)
                        })
                    }
                    _ => None,
                }
            };
            let lo = parse_int(*start);
            let hi = parse_int(*end);
            let is_char_scrut = matches!(
                elab.pool().view(scrutinee_ty.core),
                TermData::Primitive(Primitive::Char)
            );
            let literal_bounds_complete =
                start.is_some() == lo.is_some() && end.is_some() == hi.is_some();
            let pa_pat = if is_builtin_int_or_char_range
                && literal_bounds_complete
                && (lo.is_some() || hi.is_some())
            {
                if is_char_scrut {
                    let lit_to_char = |lit: pattern_automata::IntLit| match lit {
                        pattern_automata::IntLit::Signed(v) => {
                            u32::try_from(v).ok().and_then(char::from_u32)
                        }
                        pattern_automata::IntLit::Unsigned(v) => {
                            u32::try_from(v).ok().and_then(char::from_u32)
                        }
                    };
                    let s_char = match lo {
                        Some(v) => lit_to_char(v).map(pattern_automata::RangeBound::Inclusive),
                        None => Some(pattern_automata::RangeBound::Unbounded),
                    };
                    let e_char = match hi {
                        Some(v) => lit_to_char(v).map(|c| {
                            if *inclusive {
                                pattern_automata::RangeBound::Inclusive(c)
                            } else {
                                pattern_automata::RangeBound::Exclusive(c)
                            }
                        }),
                        None => Some(pattern_automata::RangeBound::Unbounded),
                    };
                    if let (Some(s_bound), Some(e_bound)) = (s_char, e_char) {
                        PaPattern::CharRange {
                            start: s_bound,
                            end: e_bound,
                        }
                    } else {
                        PaPattern::Case {
                            id: pat_id.0 & 0x7FFF_FFFF,
                            is_predicate: true,
                            payload_ty: None,
                            payload: Box::new(PaPattern::Wild),
                        }
                    }
                } else {
                    let s_bound = match lo {
                        Some(v) => pattern_automata::RangeBound::Inclusive(v),
                        None => pattern_automata::RangeBound::Unbounded,
                    };
                    let e_bound = match hi {
                        Some(v) if *inclusive => pattern_automata::RangeBound::Inclusive(v),
                        Some(v) => pattern_automata::RangeBound::Exclusive(v),
                        None => pattern_automata::RangeBound::Unbounded,
                    };
                    PaPattern::IntRange {
                        start: s_bound,
                        end: e_bound,
                    }
                }
            } else if start.is_none() && end.is_none() {
                PaPattern::Wild
            } else {
                PaPattern::Case {
                    id: pat_id.0 & 0x7FFF_FFFF,
                    is_predicate: true,
                    payload_ty: None,
                    payload: Box::new(PaPattern::Wild),
                }
            };
            let range_exact = is_builtin_int_or_char_range
                && literal_bounds_complete
                && (lo.is_some() || hi.is_some())
                && matches!(
                    pa_pat,
                    PaPattern::IntRange { .. } | PaPattern::CharRange { .. }
                );
            Ok(ElabPattern {
                pat_id: pat_ir,
                pa_pat,
                structural_exact: range_exact,
            })
        }
        OwnedPatternKind::Typed(inner_id, ty_expr) => {
            let scope = crate::exprs::current_type_scope(elab);
            let annotated =
                crate::exprs::eval_type_expr_to_type_ref(exec, elab, file, *ty_expr, &scope)?;
            crate::exprs::unify_binding_type(elab, scrutinee_ty, annotated, pat.span)?;
            // The annotation constrains the existing input. Preserve its
            // runtime identities and representation in nested bindings.
            same_input(elab, *inner_id, mutable)
        }
        OwnedPatternKind::HandlerBind(inner_id, cap_expr) => {
            verify_handler_bind_capabilities(
                exec,
                elab,
                file,
                *cap_expr,
                scrutinee_ty,
                file.pat(pat_id).span,
            )?;
            same_input(elab, *inner_id, mutable)
        }
        OwnedPatternKind::Then(p1, expr_id, p2) => {
            let e1 = same_input(elab, *p1, mutable)?;
            // The computed expression and subsequent sub-pattern operate on a fresh value,
            // never on an outer `as whole` observational scrutinee (DR-0020).
            let prev_whole = std::mem::replace(&mut elab.pattern_whole_binding_depth, 0);
            let then_res = (|| -> ElabResult<ElabPattern> {
                let (ir_e, next_ty) = elaborate_expr(exec, elab, file, *expr_id, None)?;
                let (val_ty, req_ops, _) =
                    crate::exprs::collect_computation_effects_and_result(elab.pool(), next_ty);
                if !req_ops.is_empty()
                    && !(elab.expected_return_ty.is_none() && !elab.captures.is_empty())
                {
                    crate::exprs::check_effect_ops_allowed(
                        elab,
                        &req_ops,
                        file.expr(*expr_id).span,
                    )?;
                }
                let saved_collector = elab.match_view_collector.replace(Default::default());
                let e2_res = elaborate_pattern(exec, elab, file, *p2, val_ty, mutable);
                let e2_collector = elab.match_view_collector.take().unwrap_or_default();
                elab.match_view_collector = saved_collector;
                let e2 = e2_res?;
                let pat_ir = elab.body.pat_then(e1.pat_id, ir_e, e2.pat_id, span);
                let pa_pat = if is_pa_pattern_irrefutable(
                    exec,
                    elab,
                    val_ty,
                    &e2.pa_pat,
                    Some(&e2_collector),
                ) {
                    e1.pa_pat
                } else {
                    PaPattern::Case {
                        id: 0x5000_0000 | (pat_id.0 & 0x0FFF_FFFF),
                        is_predicate: true,
                        payload_ty: None,
                        payload: Box::new(PaPattern::Wild),
                    }
                };
                Ok(ElabPattern::approx(pat_ir, pa_pat))
            })();
            elab.pattern_whole_binding_depth = prev_whole;
            then_res
        }
        OwnedPatternKind::Not(inner_id) => {
            let tmp_loc = elab.alloc_local(
                scrutinee_ty,
                LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
                crate::locals::NO_HIR_LOCAL,
                OptSymId::NONE,
            );
            elab.locals.push_scope();
            let outer = elab.or_pat_bindings.take();
            elab.pattern_whole_binding_depth += 1;
            let inner_res = same_input(elab, *inner_id, false);
            elab.pattern_whole_binding_depth -= 1;
            elab.or_pat_bindings = outer;
            elab.locals.pop_scope();
            let inner = inner_res?;
            let bool_ty = TypeRef::from_closed(TermId::BOOL);
            let scrut_ref = elab.body.emit_local(tmp_loc, scrutinee_ty, span);
            let false_e = elab.body.emit_lit_bool(false, bool_ty, span);
            let true_e = elab.body.emit_lit_bool(true, bool_ty, span);
            let wild_arm = elab.body.pat_wild(span);
            let arms = [
                body_ir::MatchArmRef {
                    pattern: inner.pat_id,
                    guard: body_ir::ExprId::NONE,
                    body: false_e,
                },
                body_ir::MatchArmRef {
                    pattern: wild_arm,
                    guard: body_ir::ExprId::NONE,
                    body: true_e,
                },
            ];
            let cond = elab
                .body
                .emit_match(scrut_ref, MatchPlanIdx::NONE, &arms, bool_ty, span);
            let wild_bind = elab.body.pat_wild(span);
            let bind = elab.body.pat_binding(tmp_loc, wild_bind, span);
            // Never emit `PaPattern::Wild` for `not p` (Issue 0119): compute exact domain
            // complement when representable, otherwise emit an opaque predicate `Case`
            // (preserving complement-pair ID bit `0x8000_0000` for `P` + `not P`!).
            let neg_pa = negate_pa_pattern(&inner.pa_pat, pat_id.0);
            Ok(ElabPattern::approx(
                elab.body.pat_guard(bind, cond, span),
                neg_pa,
            ))
        }
        OwnedPatternKind::BitVec { radix, segments } => {
            let total_w = match elab.pool().view(scrutinee_ty.core) {
                TermData::Primitive(Primitive::BitVec(w)) => w,
                TermData::Bound { .. }
                | TermData::Rigid { .. }
                | TermData::Hole { .. }
                | TermData::DomainMarker(semantic_pool::DomainMarker::Any) => {
                    return Ok(ElabPattern::approx(
                        elab.body.pat_wild(span),
                        PaPattern::EnumVariant {
                            tag: VariantTag::named(format!("bitvec:{}", pat_id.0)),
                            payload: VariantPayloadPattern::Unit,
                        },
                    ));
                }
                _ => {
                    if elab.undo.in_speculative_probe() {
                        return Err(ElabError::TransitiveFail);
                    }
                    let got_s = elab.format_type_ref(scrutinee_ty);
                    return Err(ElabError::Failed(elab.emit_error(
                        pat.span,
                        Some(2202),
                        format!("BitVec pattern requires a `BitVec<N>` scrutinee, found `{got_s}`"),
                    )));
                }
            };
            let width_error = |elab: &mut UnitElab<'_, '_, '_>| {
                ElabError::Failed(elab.emit_error(
                    pat.span,
                    Some(2202),
                    format!("bit pattern width must equal the input width of {total_w} bits"),
                ))
            };
            let bv_loc = elab.alloc_local(
                scrutinee_ty,
                LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
                crate::locals::NO_HIR_LOCAL,
                OptSymId::NONE,
            );
            let bv_wild = elab.body.pat_wild(span);
            let mut cur_pat = elab.body.pat_binding(bv_loc, bv_wild, span);
            let mut bit_pos: u32 = total_w;
            let bits_per_digit: u32 = match *radix {
                2 => 1,
                8 => 3,
                16 => 4,
                _ => 1,
            };
            let scope = crate::exprs::current_type_scope(elab);
            let mut pa_segments: Vec<BitSegmentPattern> = Vec::with_capacity(segments.len());
            let mut pa_exact = total_w <= 128;
            let mut pa_bit_sum: u32 = 0;
            for seg in segments {
                match seg {
                    crate::hir_repr::OwnedBitSegment::Literal { spelling, .. } => {
                        // HIR already excludes the radix prefix. A second `0x`
                        // can be a digit followed by a wildcard.
                        let stripped = spelling.as_str();
                        let digits = stripped.chars().filter(|&c| c != '_').count();
                        if digits > (bit_pos / bits_per_digit) as usize {
                            return Err(width_error(elab));
                        }
                        // Flush contiguous non-wildcard digit runs MSB-to-LSB.
                        let mut run_bits: u32 = 0;
                        let mut run_val: u128 = 0;
                        let mut pa_digits = String::new();
                        let mut pa_wild_bits: u32 = 0;
                        let flush_run =
                            |elab: &mut UnitElab<'_, '_, '_>,
                             cur_pat: &mut PatId,
                             bit_pos: &mut u32,
                             run_bits: &mut u32,
                             run_val: &mut u128| {
                                if *run_bits == 0 {
                                    return;
                                }
                                let w = *run_bits;
                                let end = *bit_pos;
                                let start = end - w;
                                *bit_pos = start;
                                let slice_ty = TypeRef::from_closed(elab.pool().intern_term(
                                    elab.tid(),
                                    &semantic_pool::TermKey::Primitive(Primitive::BitVec(w)),
                                ));
                                let bv_ref = elab.body.emit_local(bv_loc, scrutinee_ty, span);
                                let slice_e =
                                    elab.body.emit_bit_slice(bv_ref, start, end, slice_ty, span);
                                let word_count = (w as usize).div_ceil(32).max(1);
                                let mut words = SmallVec::<[u32; 4]>::new();
                                let mut rem = *run_val;
                                for _ in 0..word_count {
                                    words.push((rem & 0xFFFF_FFFF) as u32);
                                    rem >>= 32;
                                }
                                let lit_term = elab.pool().intern_term(
                                    elab.tid(),
                                    &semantic_pool::TermKey::ValBitVec {
                                        width: w,
                                        words: &words,
                                    },
                                );
                                let lit_pat = elab.body.pat_lit_term(lit_term, span);
                                *cur_pat = elab.body.pat_then(*cur_pat, slice_e, lit_pat, span);
                                *run_bits = 0;
                                *run_val = 0;
                            };
                        let flush_pa_digits =
                            |pa_digits: &mut String,
                             pa_segments: &mut Vec<BitSegmentPattern>,
                             pa_bit_sum: &mut u32,
                             pa_exact: &mut bool| {
                                if pa_digits.is_empty() {
                                    return;
                                }
                                match BitValue::from_radix_str(*radix, pa_digits) {
                                    Ok(bv) => {
                                        *pa_bit_sum = pa_bit_sum.saturating_add(bv.width());
                                        pa_segments.push(BitSegmentPattern::fixed(bv));
                                    }
                                    Err(_) => {
                                        *pa_exact = false;
                                    }
                                }
                                pa_digits.clear();
                            };
                        let flush_pa_wild =
                            |pa_wild_bits: &mut u32,
                             pa_segments: &mut Vec<BitSegmentPattern>,
                             pa_bit_sum: &mut u32| {
                                if *pa_wild_bits == 0 {
                                    return;
                                }
                                *pa_bit_sum = pa_bit_sum.saturating_add(*pa_wild_bits);
                                pa_segments.push(BitSegmentPattern::typed_bitvec(
                                    *pa_wild_bits,
                                    PaPattern::Wild,
                                ));
                                *pa_wild_bits = 0;
                            };
                        for ch in stripped.chars() {
                            if ch == '_' {
                                continue;
                            }
                            if matches!(ch, 'x' | 'X' | '?') {
                                flush_run(
                                    elab,
                                    &mut cur_pat,
                                    &mut bit_pos,
                                    &mut run_bits,
                                    &mut run_val,
                                );
                                flush_pa_digits(
                                    &mut pa_digits,
                                    &mut pa_segments,
                                    &mut pa_bit_sum,
                                    &mut pa_exact,
                                );
                                pa_wild_bits = pa_wild_bits.saturating_add(bits_per_digit);
                                bit_pos -= bits_per_digit;
                            } else if let Some(d) = ch.to_digit(*radix) {
                                flush_pa_wild(&mut pa_wild_bits, &mut pa_segments, &mut pa_bit_sum);
                                if run_bits + bits_per_digit > 128 {
                                    flush_run(
                                        elab,
                                        &mut cur_pat,
                                        &mut bit_pos,
                                        &mut run_bits,
                                        &mut run_val,
                                    );
                                }
                                run_val = (run_val << bits_per_digit) | (d as u128);
                                run_bits += bits_per_digit;
                                pa_digits.push(ch);
                            } else {
                                let message =
                                    format!("invalid base-{radix} bit pattern digit `{ch}`");
                                return Err(ElabError::Failed(elab.emit_error(
                                    pat.span,
                                    Some(2202),
                                    message,
                                )));
                            }
                        }
                        flush_run(
                            elab,
                            &mut cur_pat,
                            &mut bit_pos,
                            &mut run_bits,
                            &mut run_val,
                        );
                        flush_pa_digits(
                            &mut pa_digits,
                            &mut pa_segments,
                            &mut pa_bit_sum,
                            &mut pa_exact,
                        );
                        flush_pa_wild(&mut pa_wild_bits, &mut pa_segments, &mut pa_bit_sum);
                    }
                    crate::hir_repr::OwnedBitSegment::Typed {
                        pat: sub_p,
                        ty: ty_e,
                    } => {
                        let seg_ty = crate::exprs::eval_type_expr_to_type_ref(
                            exec, elab, file, *ty_e, &scope,
                        )?;
                        let seg_ty_core = seg_ty.core;
                        let Some(seg_w) =
                            crate::nominals::bit_segment_width(elab.pt.fcu, seg_ty_core)
                        else {
                            let name = elab.format_type_ref(seg_ty);
                            let message = format!(
                                "cannot decode a bit segment as `{name}`: expected a fixed-width type accepting every bit pattern"
                            );
                            return Err(ElabError::Failed(elab.emit_error(
                                file.expr(*ty_e).span,
                                Some(2202),
                                message,
                            )));
                        };
                        let end = bit_pos;
                        bit_pos = end.checked_sub(seg_w).ok_or_else(|| width_error(elab))?;
                        let slice_ty_core = elab.pool().intern_term(
                            elab.tid(),
                            &semantic_pool::TermKey::Primitive(Primitive::BitVec(seg_w)),
                        );
                        let slice_ty = TypeRef::from_closed(slice_ty_core);
                        let slice_e = if seg_w == 0 {
                            let empty = elab.pool().intern_term(
                                elab.tid(),
                                &semantic_pool::TermKey::ValBitVec {
                                    width: 0,
                                    words: &[],
                                },
                            );
                            elab.body.emit_lit_term(empty, slice_ty, span)
                        } else {
                            let bv_ref = elab.body.emit_local(bv_loc, scrutinee_ty, span);
                            elab.body
                                .emit_bit_slice(bv_ref, bit_pos, end, slice_ty, span)
                        };
                        let val_e = if seg_ty_core == slice_ty_core {
                            slice_e
                        } else {
                            elab.body.emit_unary_conv(
                                body_ir::UnaryConvOp::BitConvert,
                                slice_e,
                                seg_ty,
                                span,
                            )
                        };
                        let sub_el = elaborate_pattern(exec, elab, file, *sub_p, seg_ty, mutable)?;
                        cur_pat = elab.body.pat_then(cur_pat, val_e, sub_el.pat_id, span);
                        let seg_desc = term_to_type_desc(exec, elab, seg_ty_core);
                        let desc_valid = match &seg_desc {
                            TypeDesc::BitVec(w) => *w == seg_w,
                            TypeDesc::Bool => seg_w == 1,
                            TypeDesc::Int(IntType::UnsignedBits(w) | IntType::SignedBits(w)) => {
                                u32::from(*w) == seg_w
                            }
                            _ => false,
                        };
                        if desc_valid && sub_el.structural_exact {
                            pa_bit_sum = pa_bit_sum.saturating_add(seg_w);
                            pa_segments.push(BitSegmentPattern::Typed {
                                width: seg_w,
                                ty: seg_desc,
                                pattern: Box::new(sub_el.pa_pat),
                            });
                        } else {
                            pa_exact = false;
                        }
                    }
                    crate::hir_repr::OwnedBitSegment::Computed(expr) => {
                        let value =
                            crate::sigs::eval_type_expr(exec, elab.pt, file, *expr, &scope)?;
                        let Some(fixed) = crate::nominals::computed_bit_segment(elab.pool(), value)
                        else {
                            let message = "computed bit segment requires a comptime BitVec value of known width";
                            return Err(ElabError::Failed(elab.emit_error(
                                file.expr(*expr).span,
                                Some(2202),
                                message,
                            )));
                        };
                        let w = fixed.width();
                        let end = bit_pos;
                        bit_pos = end.checked_sub(w).ok_or_else(|| width_error(elab))?;
                        if w == 0 {
                            continue;
                        }
                        pa_segments.push(BitSegmentPattern::fixed(fixed));
                        pa_bit_sum += w;
                        let ty = TypeRef::from_closed(elab.pool().intern_term(
                            elab.tid(),
                            &semantic_pool::TermKey::Primitive(Primitive::BitVec(w)),
                        ));
                        let base = elab.body.emit_local(bv_loc, scrutinee_ty, span);
                        let slice = elab.body.emit_bit_slice(base, bit_pos, end, ty, span);
                        let lit = elab.body.pat_lit_term(value, span);
                        cur_pat = elab.body.pat_then(cur_pat, slice, lit, span);
                    }
                }
            }
            if bit_pos != 0 {
                return Err(width_error(elab));
            }
            if pa_exact && pa_bit_sum == total_w {
                Ok(ElabPattern::exact(
                    cur_pat,
                    PaPattern::BitVec(BitVecPattern::with_width(total_w, pa_segments)),
                ))
            } else {
                Ok(ElabPattern::approx(
                    cur_pat,
                    // Guards and unsupported slice tests remain conditional.
                    // The sequential matcher evaluates the actual BodyIR.
                    PaPattern::Case {
                        id: pat_id.0,
                        is_predicate: true,
                        payload_ty: None,
                        payload: Box::new(PaPattern::Wild),
                    },
                ))
            }
        }
        OwnedPatternKind::Or(alts) => elaborate_alternatives(elab, alts, pat.span, |elab, alt| {
            same_input(elab, alt, mutable)
        }),
        OwnedPatternKind::Guard(inner_id, guard_expr) => {
            let inner = same_input(elab, *inner_id, mutable)?;
            let boolean = TypeRef::from_closed(TermId::BOOL);
            let prev_whole = std::mem::replace(&mut elab.pattern_whole_binding_depth, 0);
            let guard_res = (|| -> ElabResult<ElabPattern> {
                let (g_expr, guard_ty) =
                    elaborate_expr(exec, elab, file, *guard_expr, Some(boolean))?;
                let (value_ty, req_ops, _) =
                    crate::exprs::collect_computation_effects_and_result(elab.pool(), guard_ty);
                if !req_ops.is_empty()
                    && !(elab.expected_return_ty.is_none() && !elab.captures.is_empty())
                {
                    crate::exprs::check_effect_ops_allowed(
                        elab,
                        &req_ops,
                        file.expr(*guard_expr).span,
                    )?;
                }
                crate::exprs::unify_expected(elab, value_ty, boolean, file.expr(*guard_expr).span)?;
                // A guarded sub-pattern may fail at runtime and must never be counted as
                // covering its enclosing domain in exhaustiveness or irrefutability checks.
                let pa_pat = PaPattern::Case {
                    id: 0x6000_0000 | (pat_id.0 & 0x0FFF_FFFF),
                    is_predicate: true,
                    payload_ty: None,
                    payload: Box::new(PaPattern::Wild),
                };
                Ok(ElabPattern::approx(
                    elab.body.pat_guard(inner.pat_id, g_expr, span),
                    pa_pat,
                ))
            })();
            elab.pattern_whole_binding_depth = prev_whole;
            guard_res
        }
        OwnedPatternKind::Ref(inner_id) => {
            observe_pointee(exec, elab, file, *inner_id, scrutinee_ty, mutable, pat.span)
        }
        OwnedPatternKind::Async(_) => {
            let diag = elab.emit_error(pat.span, Some(2228), "async patterns are not supported");
            Err(ElabError::Failed(diag))
        }
        OwnedPatternKind::CodeSplice { expr, outputs } => {
            if !elab.modal.contains(crate::undo::UnitModalFlags::IN_QUOTE)
                && (elab
                    .modal
                    .contains(crate::undo::UnitModalFlags::IN_COMPTIME)
                    || matches!(
                        elab.body.header.phase(),
                        Some(body_ir::FunctionPhase::Comptime | body_ir::FunctionPhase::NormalForm)
                    ))
            {
                let diag = elab.emit_error(
                    pat.span,
                    Some(2405),
                    "runtime pattern code cannot be spliced inside a `comptime` context",
                );
                return Err(ElabError::Failed(diag));
            }
            let (code_ir, code_ty) = elaborate_expr(exec, elab, file, *expr, None)?;
            if !elab.in_symbolic_inline_fallback {
                let Some(handle) = crate::cmtt_elab::resolve_expr_code_handle(elab, code_ir) else {
                    if let TermData::CodePattern { subject, context } =
                        elab.pool().view(code_ty.core)
                        && elab.modal.contains(crate::undo::UnitModalFlags::IN_QUOTE)
                    {
                        if scrutinee_ty.core != TermId::ANY_TYPE
                            && subject != TermId::ANY_TYPE
                            && !elab.undo.in_speculative_probe()
                        {
                            crate::exprs::unify_expected(
                                elab,
                                scrutinee_ty,
                                TypeRef::new(subject, code_ty.env),
                                pat.span,
                            )?;
                        }
                        let ctx_pairs: SmallVec<[(fcu::SymId, TermId); 4]> =
                            context.into_iter().collect();
                        for (src_sym, out_ty) in ctx_pairs {
                            let src_name = elab.pool().sym_str(src_sym).to_string();
                            let mapped = outputs.iter().find(|(s, _, _)| s == &src_name);
                            let (bind_sym, hir_loc) = match mapped {
                                Some((_, dst, hl)) => (elab.intern_sym(dst), *hl),
                                None => (src_sym, crate::locals::NO_HIR_LOCAL),
                            };
                            let local = bind_output(
                                elab,
                                bind_sym,
                                hir_loc,
                                TypeRef::from_closed(out_ty),
                                mutable,
                                false,
                                pat.span,
                            )?;
                            if mapped.is_none_or(|(src_n, dst_n, _)| src_n == dst_n) {
                                elab.locals.slots[local.index()].flags |=
                                    LocalSlotFlags::CONTEXT_PORT;
                            }
                        }
                        return Ok(ElabPattern::approx(
                            elab.body.pat_wild(span),
                            PaPattern::Case {
                                id: 0x4000_0000 | (pat_id.0 & 0x3FFF_FFFF),
                                is_predicate: false,
                                payload_ty: None,
                                payload: Box::new(PaPattern::Wild),
                            },
                        ));
                    }
                    if !elab.undo.in_speculative_probe()
                        && !matches!(
                            elab.pool().view(code_ty.core),
                            TermData::CodePattern { .. }
                                | TermData::Rigid { .. }
                                | TermData::Bound { .. }
                        )
                    {
                        let ty_s = elab.format_type_ref(code_ty);
                        let diag = elab.emit_error(
                            pat.span,
                            Some(2402),
                            format!(
                                "expected pattern code `< Subject -| ... >` in pattern splice `~<...>`, found `{ty_s}`"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                    let diag = elab.emit_error(
                        pat.span,
                        Some(2402),
                        "pattern splice `~<...>` requires a statically known pattern code value",
                    );
                    return Err(ElabError::Failed(diag));
                };
                let pfrag = match elab.code_store.get_pattern(handle) {
                    Ok(pf) => pf.clone(),
                    Err(_) => {
                        let diag = elab.emit_error(
                            pat.span,
                            Some(2402),
                            "expected pattern code `< Subject -| ... >` in pattern splice `~<...>`, found expression code",
                        );
                        return Err(ElabError::Failed(diag));
                    }
                };
                if scrutinee_ty.core != TermId::ANY_TYPE
                    && pfrag.subject_ty.core != TermId::ANY_TYPE
                    && !elab.undo.in_speculative_probe()
                {
                    crate::exprs::unify_expected(elab, scrutinee_ty, pfrag.subject_ty, pat.span)?;
                }
                let mut destinations = SmallVec::<[body_ir::LocalIdx; 4]>::new();
                for out in &pfrag.outputs {
                    let src = elab.pool().sym_str(out.name).to_string();
                    let mapped = outputs.iter().find(|(name, _, _)| name == &src);
                    let (sym, hir) = match mapped {
                        Some((_, dst, hir)) => (elab.intern_sym(dst), *hir),
                        None => (out.name, crate::locals::NO_HIR_LOCAL),
                    };
                    let local = bind_output(elab, sym, hir, out.ty, mutable, false, pat.span)?;
                    if mapped.is_none_or(|(src_n, dst_n, _)| src_n == dst_n) {
                        elab.locals.slots[local.index()].flags |= LocalSlotFlags::CONTEXT_PORT;
                    }
                    destinations.push(local);
                }
                match comptime_vm::cmtt::splice_pattern_into_bindings(
                    &mut elab.body,
                    &pfrag,
                    span,
                    &destinations,
                ) {
                    Ok((spliced_pat, _)) => {
                        while elab.locals.slots.len() < elab.body.local_count() {
                            elab.locals.push_slot(crate::locals::LocalSlot::new(
                                TypeRef::from_closed(TermId::ANY_TYPE),
                                LocalSlotFlags::SYNTHETIC,
                                crate::locals::NO_HIR_LOCAL,
                                OptSymId::NONE,
                            ));
                        }
                        let pa_pat = if spliced_body_pat_is_irrefutable(&elab.body, spliced_pat, 0)
                        {
                            PaPattern::Wild
                        } else {
                            PaPattern::Case {
                                id: 0x4000_0000 | (pat_id.0 & 0x3FFF_FFFF),
                                is_predicate: false,
                                payload_ty: None,
                                payload: Box::new(PaPattern::Wild),
                            }
                        };
                        return Ok(ElabPattern::approx(spliced_pat, pa_pat));
                    }
                    Err(vm_err) => {
                        let diag = elab.emit_error(
                            pat.span,
                            Some(2402),
                            format!("CMTT pattern splice failed: {vm_err}"),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
            }
            for (_, dst_name, hir_loc) in outputs {
                let sym = elab.intern_sym(dst_name);
                bind_output(
                    elab,
                    sym,
                    *hir_loc,
                    TypeRef::from_closed(TermId::ANY_TYPE),
                    mutable,
                    false,
                    pat.span,
                )?;
            }
            Ok(ElabPattern::approx(
                elab.body.pat_wild(span),
                PaPattern::Case {
                    id: 0x4000_0000 | (pat_id.0 & 0x3FFF_FFFF),
                    is_predicate: false,
                    payload_ty: None,
                    payload: Box::new(PaPattern::Wild),
                },
            ))
        }
        OwnedPatternKind::NormalForm { head, args } => {
            let head_decl_opt =
                crate::sigs::resolve_expr_to_decl(elab.pt, file, *head).or_else(|| {
                    let scope = crate::exprs::current_type_scope(elab);
                    crate::sigs::eval_type_expr(exec, elab.pt, file, *head, &scope)
                        .ok()
                        .and_then(|t| match elab.pool().view(t) {
                            TermData::Nominal { decl, .. } => Some(decl),
                            TermData::NormalForm { head, .. } => Some(head),
                            _ => None,
                        })
                });
            let Some(head_decl) = head_decl_opt else {
                let diag = elab.emit_error(
                    pat.span,
                    Some(2201),
                    "unresolved normal-form or nominal type pattern head",
                );
                return Err(ElabError::Failed(diag));
            };
            let is_nominal = elab.pt.fcu.decls.meta(head_decl).is_some_and(|m| {
                matches!(
                    m.kind,
                    DeclKind::Struct
                        | DeclKind::SyntheticStruct
                        | DeclKind::Enum
                        | DeclKind::SyntheticEnum
                        | DeclKind::Newtype
                )
            });
            let head_name = elab
                .pt
                .fcu
                .decls
                .meta(head_decl)
                .map(|m| elab.pool().sym_str(m.name).to_string())
                .unwrap_or_else(|| format!("decl#{}", head_decl.0));
            let saved_collector = elab.match_view_collector.take();
            let pat_res: ElabResult<PatId> = (|| {
                let pat_ir = if is_nominal {
                    // Nominal type pattern (`MyStruct<A, B>` / `MyStruct<.T = A>`).
                    let mut arg_domains: SmallVec<[(Option<String>, TermId); 4]> = SmallVec::new();
                    if let Ok(sig) = elab.pt.ensure_decl_sig(head_decl, exec).copied() {
                        let tparams = fcu_tyres::decode_param_decls(elab.pool(), sig.type_params);
                        for pd in tparams {
                            let name = pd.name.get().map(|s| elab.pool().sym_str(s).to_string());
                            arg_domains.push((name, pd.domain));
                        }
                    }
                    let mut sub_pats = SmallVec::<[PatId; 4]>::with_capacity(args.len());
                    for (ai, (opt_name, arg_pat_id)) in args.iter().enumerate() {
                        let dom = if let Some(nm) = opt_name {
                            arg_domains
                                .iter()
                                .find(|(dn, _)| dn.as_deref() == Some(nm.as_str()))
                                .map(|&(_, d)| d)
                        } else {
                            arg_domains.get(ai).map(|&(_, d)| d)
                        }
                        .filter(|&d| d != TermId::ANY_TYPE)
                        .unwrap_or(TermId::TYPE);
                        let el = elaborate_pattern(
                            exec,
                            elab,
                            file,
                            *arg_pat_id,
                            TypeRef::from_closed(dom),
                            mutable,
                        )?;
                        sub_pats.push(el.pat_id);
                    }
                    elab.body.pat_nominal_type(head_decl, &sub_pats, span)
                } else if let Some(nf_sig) =
                    crate::sigs::extract_nf_head_sig(exec, elab.pt, head_decl)
                {
                    // Generic normal-form pattern binding for ANY NF head (builtin or user-defined),
                    // supporting fixed positional/named arguments AND variadic collector clauses
                    // in BOTH positional form (`Head<A, B>`) and named pack form (`Head<.Es = OriginEs>`).
                    let tparams = &nf_sig.params;
                    let collector_idx = nf_sig.collector_index;
                    let mut slots: SmallVec<[Option<OwnedPatId>; 8]> =
                        smallvec::smallvec![None; tparams.len()];
                    let mut collector_direct: Option<OwnedPatId> = None;
                    let mut collector_items: SmallVec<[OwnedPatId; 8]> = SmallVec::new();
                    let mut collector_collecting = false;
                    let mut pos_cursor = 0usize;

                    let next_fixed_slot = |cursor: &mut usize,
                                           slots: &[Option<OwnedPatId>],
                                           tparams: &[fcu_tyres::ParamDecl],
                                           collector_idx: Option<usize>|
                     -> Option<usize> {
                        while *cursor < tparams.len() {
                            let i = *cursor;
                            *cursor += 1;
                            if Some(i) == collector_idx {
                                continue;
                            }
                            if tparams[i].default_val != TermId::ANY_TYPE {
                                continue;
                            }
                            if slots[i].is_none() {
                                return Some(i);
                            }
                        }
                        None
                    };

                    for (opt_name, arg_pat_id) in args {
                        let arg_span = file.pat(*arg_pat_id).span;
                        if let Some(nm) = opt_name {
                            let sym = elab.intern_sym(nm);
                            let Some(idx) =
                                tparams.iter().position(|pd| pd.name == OptSymId::some(sym))
                            else {
                                let diag = elab.emit_error(
                                arg_span,
                                Some(2266),
                                format!(
                                    "unknown named parameter `.{nm}` in normal-form pattern `{head_name}`"
                                ),
                            );
                                return Err(ElabError::Failed(diag));
                            };
                            if Some(idx) == collector_idx {
                                if collector_direct.is_some() {
                                    let diag = elab.emit_error(
                                    arg_span,
                                    Some(2266),
                                    format!(
                                        "duplicate pattern argument for parameter `.{nm}` in `{head_name}`"
                                    ),
                                );
                                    return Err(ElabError::Failed(diag));
                                }
                                if collector_collecting {
                                    let diag = elab.emit_error(
                                    arg_span,
                                    Some(2266),
                                    format!(
                                        "cannot mix positional variadic pattern arguments with named pack `.{nm}` in `{head_name}`"
                                    ),
                                );
                                    return Err(ElabError::Failed(diag));
                                }
                                collector_direct = Some(*arg_pat_id);
                            } else {
                                if slots[idx].is_some() {
                                    let diag = elab.emit_error(
                                    arg_span,
                                    Some(2266),
                                    format!(
                                        "duplicate pattern argument for parameter `.{nm}` in `{head_name}`"
                                    ),
                                );
                                    return Err(ElabError::Failed(diag));
                                }
                                slots[idx] = Some(*arg_pat_id);
                            }
                        } else if let Some(slot_idx) =
                            next_fixed_slot(&mut pos_cursor, &slots, tparams, collector_idx)
                        {
                            slots[slot_idx] = Some(*arg_pat_id);
                        } else if let Some(ci) = collector_idx {
                            if collector_direct.is_some() {
                                let cname = tparams[ci]
                                    .name
                                    .get()
                                    .map(|s| elab.pool().sym_str(s).to_string())
                                    .unwrap_or_else(|| format!("#{ci}"));
                                let diag = elab.emit_error(
                                arg_span,
                                Some(2266),
                                format!(
                                    "cannot pass positional variadic pattern arguments when `.{cname}` is supplied by name in `{head_name}`"
                                ),
                            );
                                return Err(ElabError::Failed(diag));
                            }
                            collector_collecting = true;
                            collector_items.push(*arg_pat_id);
                        } else {
                            let fixed_count = tparams
                                .iter()
                                .filter(|pd| pd.default_val == TermId::ANY_TYPE)
                                .count();
                            let diag = elab.emit_error(
                            arg_span,
                            Some(2267),
                            format!(
                                "too many positional arguments in normal-form pattern `{head_name}`: expected {fixed_count}"
                            ),
                        );
                            return Err(ElabError::Failed(diag));
                        }
                    }

                    let mut sub_pats = SmallVec::<[PatId; 4]>::with_capacity(tparams.len());
                    for (i, pd) in tparams.iter().enumerate() {
                        let dom = if pd.domain != TermId::ANY_TYPE {
                            pd.domain
                        } else {
                            TermId::TYPE
                        };
                        if Some(i) == collector_idx {
                            if let Some(direct_pat) = collector_direct {
                                let el = elaborate_pattern(
                                    exec,
                                    elab,
                                    file,
                                    direct_pat,
                                    TypeRef::from_closed(dom),
                                    mutable,
                                )?;
                                sub_pats.push(el.pat_id);
                            } else {
                                let elem_dom = crate::sigs::extract_list_elem_domain(elab.pt, dom)
                                    .filter(|&d| d != TermId::ANY_TYPE)
                                    .unwrap_or(TermId::TYPE);
                                let mut elem_pats =
                                    SmallVec::<[PatId; 4]>::with_capacity(collector_items.len());
                                for &item_pat in &collector_items {
                                    let el = elaborate_pattern(
                                        exec,
                                        elab,
                                        file,
                                        item_pat,
                                        TypeRef::from_closed(elem_dom),
                                        mutable,
                                    )?;
                                    elem_pats.push(el.pat_id);
                                }
                                sub_pats.push(elab.body.pat_type_tuple(&elem_pats, span));
                            }
                        } else if let Some(slot_pat) = slots[i] {
                            let el = elaborate_pattern(
                                exec,
                                elab,
                                file,
                                slot_pat,
                                TypeRef::from_closed(dom),
                                mutable,
                            )?;
                            sub_pats.push(el.pat_id);
                        } else if pd.default_val != TermId::ANY_TYPE {
                            sub_pats.push(elab.body.pat_wild(span));
                        } else {
                            let pname = pd
                                .name
                                .get()
                                .map(|s| elab.pool().sym_str(s).to_string())
                                .unwrap_or_else(|| format!("#{i}"));
                            let diag = elab.emit_error(
                            pat.span,
                            Some(2267),
                            format!(
                                "missing required argument for parameter `{pname}` in normal-form pattern `{head_name}`"
                            ),
                        );
                            return Err(ElabError::Failed(diag));
                        }
                    }
                    elab.body.pat_normal_form(head_decl, &sub_pats, span)
                } else {
                    let mut sub_pats = SmallVec::<[PatId; 4]>::with_capacity(args.len());
                    for (_, arg_pat_id) in args {
                        let el = elaborate_pattern(
                            exec,
                            elab,
                            file,
                            *arg_pat_id,
                            TypeRef::from_closed(TermId::TYPE),
                            mutable,
                        )?;
                        sub_pats.push(el.pat_id);
                    }
                    elab.body.pat_normal_form(head_decl, &sub_pats, span)
                };
                Ok(pat_ir)
            })();
            elab.match_view_collector = saved_collector;
            let pat_ir = pat_res?;
            Ok(ElabPattern::approx(
                pat_ir,
                PaPattern::EnumVariant {
                    tag: VariantTag::named(format!("nf:{}:{}", head_decl.0, pat_id.0)),
                    payload: VariantPayloadPattern::Unit,
                },
            ))
        }
        _ => Ok(ElabPattern::approx(
            elab.body.pat_wild(span),
            PaPattern::EnumVariant {
                tag: VariantTag::named(format!("pat:{}", pat_id.0)),
                payload: VariantPayloadPattern::Unit,
            },
        )),
    }
}

/// Verify every capability listed in a `pattern handles cap_expr` binding annotation
/// (`docs/algebraic-effect-and-delimited-continuation/handling-capability.md` §Trait 与 elaboration 的分工):
/// - Multiple capabilities joined with `and` are all checked.
/// - Trait capabilities (e.g. `AsyncRuntime`, `StackPool`) check `scrutinee_ty :- Trait`.
/// - Error capabilities (e.g. `LimitErr`) check `scrutinee_ty :- builtin.HandleError<Cap, _>`.
fn verify_handler_bind_capabilities(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    cap_expr: crate::hir_repr::OwnedExprId,
    scrutinee_ty: TypeRef,
    span: SourceSpan,
) -> ElabResult<()> {
    if elab.undo.in_speculative_probe() || scrutinee_ty.core == TermId::ANY_TYPE {
        return Ok(());
    }
    let mut leaves: SmallVec<[crate::hir_repr::OwnedExprId; 4]> = SmallVec::new();
    fn collect_conjuncts(
        file: &OwnedFileHir,
        e: crate::hir_repr::OwnedExprId,
        out: &mut SmallVec<[crate::hir_repr::OwnedExprId; 4]>,
    ) {
        if let crate::hir_repr::OwnedExprKind::Binary(crate::hir_repr::OwnedBinOp::And, l, r) =
            &file.expr(e).kind
        {
            collect_conjuncts(file, *l, out);
            collect_conjuncts(file, *r, out);
        } else {
            out.push(e);
        }
    }
    collect_conjuncts(file, cap_expr, &mut leaves);

    let scope = crate::exprs::current_type_scope(elab);
    let handle_err_trait = elab.pt.fcu.protocols.handle_error_trait;
    let handle_err_sym = elab.intern_sym("handle_error");
    let phase = if elab
        .modal
        .contains(crate::undo::UnitModalFlags::IN_COMPTIME)
    {
        fcu_tyres::QueryPhase::Comptime
    } else {
        fcu_tyres::QueryPhase::Runtime
    };

    for leaf_e in leaves {
        let leaf_span = file.expr(leaf_e).span;
        // 1. Check if `leaf_e` names a trait capability (`AsyncRuntime`, `StackPool`, etc.).
        if let Ok(Some((trait_id, trait_args))) =
            crate::sigs::eval_trait_application(exec, elab.pt, file, leaf_e, &scope)
            && elab
                .pt
                .fcu
                .decls
                .meta(trait_id)
                .is_some_and(|m| m.kind == DeclKind::Trait)
        {
            let lex_caps = crate::exprs::build_lexical_capability_env(exec, elab, phase);
            let mut search_ty = scrutinee_ty.core;
            let mut satisfied = false;
            for _ in 0..4 {
                let qctx = fcu_tyres::ImplQueryContext::new(
                    &elab.local_impl_overlay,
                    &elab.mounted_named_impls,
                );
                let mut world = fcu_ptc::FcuPtcWorld::new(elab.pt.fcu);
                let mut ptc_adapter =
                    fcu_tyres::FcuPtcAdapter::new(&elab.ptc, &mut world, elab.tid());
                let mut budget = fcu_tyres::Budget::default();
                let goal_args: SmallVec<[TermId; 4]> = trait_args.iter().copied().collect();
                let goal = fcu_tyres::TraitGoal::new(
                    TypeRef::from_closed(search_ty),
                    trait_id,
                    goal_args,
                    phase,
                );
                if matches!(
                    fcu_tyres::discharge_trait_goal(
                        elab.pt,
                        Some(exec),
                        &qctx,
                        &lex_caps,
                        &goal,
                        &mut ptc_adapter,
                        &mut budget,
                    ),
                    fcu_tyres::CapabilityOutcome::Satisfied(_)
                ) {
                    satisfied = true;
                    break;
                }
                match elab.pool().view(search_ty) {
                    TermData::Pointer(inner) | TermData::Lift(inner) => search_ty = inner,
                    _ => break,
                }
            }
            if !satisfied {
                let subj_str = elab.format_type_ref(scrutinee_ty);
                let trait_name = elab
                    .pt
                    .fcu
                    .decls
                    .meta(trait_id)
                    .map(|m| elab.pool().sym_str(m.name).to_string())
                    .unwrap_or_else(|| format!("trait#{}", trait_id.0));
                let diag = elab.emit_error(
                    leaf_span,
                    Some(2221),
                    format!(
                        "value of type `{subj_str}` does not provide handling capability `{trait_name}`"
                    ),
                );
                return Err(ElabError::Failed(diag));
            }
            continue;
        }

        // 2. Otherwise evaluate as an error capability type `E` and require `HandleError<E, _>`.
        let cap_ty = crate::sigs::eval_type_expr(exec, elab.pt, file, leaf_e, &scope)?;
        if cap_ty == TermId::ANY_TYPE {
            let diag = elab.emit_error(
                leaf_span,
                Some(2221),
                "unresolved handling capability in `handles` binding annotation",
            );
            return Err(ElabError::Failed(diag));
        }
        let mut satisfied = false;
        if let Some(he_trait) = handle_err_trait {
            let cap_inf = elab.inf.frozen(TypeRef::from_closed(cap_ty));
            let mut search_ty = scrutinee_ty.core;
            for _ in 0..4 {
                let search_inf = elab.inf.frozen(TypeRef::from_closed(search_ty));
                if crate::exprs::find_specific_trait_method_for_receiver(
                    exec,
                    elab,
                    search_inf,
                    he_trait,
                    &[cap_inf],
                    handle_err_sym,
                )
                .is_some()
                {
                    satisfied = true;
                    break;
                }
                match elab.pool().view(search_ty) {
                    TermData::Pointer(inner) | TermData::Lift(inner) => search_ty = inner,
                    _ => break,
                }
            }
        }
        if !satisfied {
            let subj_str = elab.format_type_ref(scrutinee_ty);
            let cap_str = elab.format_term(cap_ty);
            let diag = elab.emit_error(
                span,
                Some(2221),
                format!(
                    "value of type `{subj_str}` does not handle `{cap_str}` (missing `HandleError<{cap_str}, _>` implementation)"
                ),
            );
            return Err(ElabError::Failed(diag));
        }
    }
    Ok(())
}

/// Compile a `match` expression's arms through `pattern_automata::compile_arms`, emit exhaustiveness
/// / unreachable-arm diagnostics, and push the resulting flat [`CompactMatchPlan`] into `elab.body`.
#[allow(clippy::too_many_arguments)]
pub fn compile_match_plan(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    scrutinee_ty: TypeRef,
    pa_arms: Vec<PaMatchArm>,
    hir_arms: &[OwnedPatternArm],
    match_span: SourceSpan,
    structural_exact: bool,
    collector: Option<MatchViewCollector>,
) -> MatchPlanIdx {
    compile_match_plan_opts(
        exec,
        elab,
        scrutinee_ty,
        pa_arms,
        hir_arms,
        match_span,
        true,
        structural_exact,
        collector,
    )
}

/// A segmented match is a conjunction. Its complement is the union of
/// mismatches on individual segments, with all other bits unconstrained.
/// Bindings are private to the negated pattern and are never exported.
fn negate_bit_pattern(bits: &BitVecPattern, id: u32) -> Option<PaPattern> {
    let total = bits.computed_width();
    let mut remaining = total;
    let mut choices = Vec::new();
    for segment in &bits.segments {
        let prefix = total - remaining;
        let w = segment.width();
        remaining -= w;
        let mismatch = match segment {
            BitSegmentPattern::Fixed { value, .. } if w != 0 => {
                let literal = PaPattern::unsigned(value.to_u128()?);
                BitSegmentPattern::typed_u(w as u8, negate_pa_pattern(&literal, id))
            }
            BitSegmentPattern::Fixed { .. } => continue,
            BitSegmentPattern::Typed { ty, pattern, .. } => {
                let mut inner = pattern.as_ref();
                while let PaPattern::Bind { subpattern, .. } = inner {
                    inner = subpattern;
                }
                if matches!(inner, PaPattern::Wild) {
                    continue;
                }
                let neg = negate_pa_pattern(inner, id);
                if matches!(neg, PaPattern::Case { .. }) {
                    return None;
                }
                BitSegmentPattern::Typed {
                    width: w,
                    ty: ty.clone(),
                    pattern: Box::new(neg),
                }
            }
        };
        let mut segments = Vec::with_capacity(3);
        if prefix != 0 {
            segments.push(BitSegmentPattern::typed_bitvec(prefix, PaPattern::Wild));
        }
        segments.push(mismatch);
        if remaining != 0 {
            segments.push(BitSegmentPattern::typed_bitvec(remaining, PaPattern::Wild));
        }
        choices.push(PaPattern::BitVec(BitVecPattern::with_width(
            total, segments,
        )));
    }
    match choices.len() {
        0 => None,
        1 => choices.pop(),
        _ => Some(PaPattern::Or(choices)),
    }
}

/// Compute a sound `PaPattern` for `not inner` (Issue 0119).
///
/// For discrete finite/ordered primitives (`bool`, `int`, `char`, `?T`), returns the exact
/// domain complement so `not 1` reports missing witness `1` and `1 | not 1` is exhaustive.
/// For opaque predicates (`Case { is_predicate: true }`, e.g. float ranges), flips the high
/// bit (`0x8000_0000`) of the predicate ID so complementary `(P, not P)` arm pairs are
/// recognized while `not P` alone stays non-exhaustive (NEVER returning `PaPattern::Wild`!).
fn negate_pa_pattern(inner: &PaPattern, pat_id_raw: u32) -> PaPattern {
    use pattern_automata::RangeBound;
    if let PaPattern::BitVec(bits) = inner
        && let Some(negated) = negate_bit_pattern(bits, pat_id_raw)
    {
        return negated;
    }
    match inner {
        PaPattern::Bind { subpattern, .. } => negate_pa_pattern(subpattern, pat_id_raw),
        PaPattern::Bool(b) => PaPattern::Bool(!b),
        PaPattern::OptionalNull => PaPattern::OptionalPresent(Box::new(PaPattern::Wild)),
        PaPattern::OptionalPresent(sub) if matches!(sub.as_ref(), PaPattern::Wild) => {
            PaPattern::OptionalNull
        }
        PaPattern::Int(lit) => PaPattern::Or(vec![
            PaPattern::IntRange {
                start: RangeBound::Unbounded,
                end: RangeBound::Exclusive(*lit),
            },
            PaPattern::IntRange {
                start: RangeBound::Exclusive(*lit),
                end: RangeBound::Unbounded,
            },
        ]),
        PaPattern::IntRange { start, end } => {
            let mut alts = Vec::new();
            match start {
                RangeBound::Unbounded => {}
                RangeBound::Inclusive(v) => alts.push(PaPattern::IntRange {
                    start: RangeBound::Unbounded,
                    end: RangeBound::Exclusive(*v),
                }),
                RangeBound::Exclusive(v) => alts.push(PaPattern::IntRange {
                    start: RangeBound::Unbounded,
                    end: RangeBound::Inclusive(*v),
                }),
            }
            match end {
                RangeBound::Unbounded => {}
                RangeBound::Inclusive(v) => alts.push(PaPattern::IntRange {
                    start: RangeBound::Exclusive(*v),
                    end: RangeBound::Unbounded,
                }),
                RangeBound::Exclusive(v) => alts.push(PaPattern::IntRange {
                    start: RangeBound::Inclusive(*v),
                    end: RangeBound::Unbounded,
                }),
            }
            match alts.len() {
                0 => PaPattern::Case {
                    id: (pat_id_raw & 0x7FFF_FFFF) | 0x8000_0000,
                    is_predicate: true,
                    payload_ty: None,
                    payload: Box::new(PaPattern::Wild),
                },
                1 => alts.pop().unwrap(),
                _ => PaPattern::Or(alts),
            }
        }
        PaPattern::Char(c) => {
            let mut alts = Vec::new();
            if *c > '\0' {
                alts.push(PaPattern::CharRange {
                    start: RangeBound::Unbounded,
                    end: RangeBound::Exclusive(*c),
                });
            }
            if *c < char::MAX {
                alts.push(PaPattern::CharRange {
                    start: RangeBound::Exclusive(*c),
                    end: RangeBound::Unbounded,
                });
            }
            match alts.len() {
                0 => PaPattern::Case {
                    id: (pat_id_raw & 0x7FFF_FFFF) | 0x8000_0000,
                    is_predicate: true,
                    payload_ty: None,
                    payload: Box::new(PaPattern::Wild),
                },
                1 => alts.pop().unwrap(),
                _ => PaPattern::Or(alts),
            }
        }
        PaPattern::CharRange { start, end } => {
            let mut alts = Vec::new();
            match start {
                RangeBound::Unbounded => {}
                RangeBound::Inclusive(c) => alts.push(PaPattern::CharRange {
                    start: RangeBound::Unbounded,
                    end: RangeBound::Exclusive(*c),
                }),
                RangeBound::Exclusive(c) => alts.push(PaPattern::CharRange {
                    start: RangeBound::Unbounded,
                    end: RangeBound::Inclusive(*c),
                }),
            }
            match end {
                RangeBound::Unbounded => {}
                RangeBound::Inclusive(c) => alts.push(PaPattern::CharRange {
                    start: RangeBound::Exclusive(*c),
                    end: RangeBound::Unbounded,
                }),
                RangeBound::Exclusive(c) => alts.push(PaPattern::CharRange {
                    start: RangeBound::Inclusive(*c),
                    end: RangeBound::Unbounded,
                }),
            }
            match alts.len() {
                0 => PaPattern::Case {
                    id: (pat_id_raw & 0x7FFF_FFFF) | 0x8000_0000,
                    is_predicate: true,
                    payload_ty: None,
                    payload: Box::new(PaPattern::Wild),
                },
                1 => alts.pop().unwrap(),
                _ => PaPattern::Or(alts),
            }
        }
        PaPattern::Case {
            id,
            is_predicate: true,
            ..
        } => PaPattern::Case {
            id: *id ^ 0x8000_0000,
            is_predicate: true,
            payload_ty: None,
            payload: Box::new(PaPattern::Wild),
        },
        _ => PaPattern::Case {
            id: (pat_id_raw & 0x7FFF_FFFF) | 0x8000_0000,
            is_predicate: true,
            payload_ty: None,
            payload: Box::new(PaPattern::Wild),
        },
    }
}

fn pa_pattern_has_synthetic_splice(p: &PaPattern) -> bool {
    match p {
        PaPattern::Case { id, payload, .. } => {
            (*id & 0xC000_0000) == 0x4000_0000
                || matches!(*id & 0xF000_0000, 0xD000_0000 | 0xE000_0000)
                || pa_pattern_has_synthetic_splice(payload)
        }
        PaPattern::Or(ps) | PaPattern::Tuple(ps) => ps.iter().any(pa_pattern_has_synthetic_splice),
        PaPattern::List { prefix, rest } => {
            prefix.iter().any(pa_pattern_has_synthetic_splice)
                || rest.as_deref().is_some_and(pa_pattern_has_synthetic_splice)
        }
        PaPattern::Record(fs) => fs.values().any(pa_pattern_has_synthetic_splice),
        PaPattern::Bind { subpattern, .. }
        | PaPattern::OptionalPresent(subpattern)
        | PaPattern::ErrorOk(subpattern)
        | PaPattern::ErrorErr {
            inner: subpattern, ..
        } => pa_pattern_has_synthetic_splice(subpattern),
        PaPattern::EnumVariant { payload, .. } => match payload {
            VariantPayloadPattern::Unit => false,
            VariantPayloadPattern::Tuple(ps) => ps.iter().any(pa_pattern_has_synthetic_splice),
            VariantPayloadPattern::Record(fs) => fs.values().any(pa_pattern_has_synthetic_splice),
        },
        _ => false,
    }
}

fn is_trivially_irrefutable_pa_pat(pat: &PaPattern) -> bool {
    match pat {
        PaPattern::Wild => true,
        PaPattern::Bind { subpattern, .. } => is_trivially_irrefutable_pa_pat(subpattern),
        PaPattern::Tuple(elems) => elems.iter().all(is_trivially_irrefutable_pa_pat),
        PaPattern::Record(fields) => fields.values().all(is_trivially_irrefutable_pa_pat),
        _ => false,
    }
}

fn pa_pattern_contains_predicate_case(pat: &PaPattern) -> bool {
    match pat {
        PaPattern::Case {
            is_predicate: true, ..
        } => true,
        PaPattern::Case { payload, .. } => pa_pattern_contains_predicate_case(payload),
        PaPattern::Or(ps) | PaPattern::Tuple(ps) => {
            ps.iter().any(pa_pattern_contains_predicate_case)
        }
        PaPattern::List { prefix, rest } => {
            prefix.iter().any(pa_pattern_contains_predicate_case)
                || rest
                    .as_deref()
                    .is_some_and(pa_pattern_contains_predicate_case)
        }
        PaPattern::Record(fs) => fs.values().any(pa_pattern_contains_predicate_case),
        PaPattern::Bind { subpattern, .. }
        | PaPattern::OptionalPresent(subpattern)
        | PaPattern::ErrorOk(subpattern)
        | PaPattern::ErrorErr {
            inner: subpattern, ..
        } => pa_pattern_contains_predicate_case(subpattern),
        PaPattern::EnumVariant { payload, .. } => match payload {
            VariantPayloadPattern::Unit => false,
            VariantPayloadPattern::Tuple(ps) => ps.iter().any(pa_pattern_contains_predicate_case),
            VariantPayloadPattern::Record(fs) => {
                fs.values().any(pa_pattern_contains_predicate_case)
            }
        },
        _ => false,
    }
}

/// Returns `true` iff a concretely spliced `body_ir` pattern is structurally irrefutable
/// (matches every inhabitant of its subject type without runtime failure). Used so irrefutable
/// CMTT pattern splices (`let ~<pat> = value;` and exhaustive `match` arms) are not falsely
/// treated as refutable cases (`docs/cmtt/patterns-and-arms.md:16-22,478-483`), while genuinely
/// refutable spliced patterns (literals, guards, variants, optionals, error branches) still
/// require an `else` block in `let` and fallback arms in `match`.
fn spliced_body_pat_is_irrefutable(
    body: &body_ir::BodyIrBuilder,
    pat: body_ir::PatId,
    depth: u32,
) -> bool {
    if depth > 64 {
        return false;
    }
    if pat.is_none() {
        return true;
    }
    match body.pat_view(pat) {
        body_ir::PatView::Wild | body_ir::PatView::Unit => true,
        body_ir::PatView::Binding { inner, .. } | body_ir::PatView::Observe { inner, .. } => {
            inner.is_none() || spliced_body_pat_is_irrefutable(body, inner, depth + 1)
        }
        body_ir::PatView::Remap { pattern, .. } => {
            spliced_body_pat_is_irrefutable(body, pattern, depth + 1)
        }
        body_ir::PatView::Tuple(elems) | body_ir::PatView::Record { fields: elems, .. } => elems
            .iter()
            .all(|sub| spliced_body_pat_is_irrefutable(body, sub, depth + 1)),
        body_ir::PatView::AnonRecord(fields) => fields
            .iter()
            .all(|(_, sub)| spliced_body_pat_is_irrefutable(body, sub, depth + 1)),
        body_ir::PatView::Or(alts) => alts
            .iter()
            .any(|alt| spliced_body_pat_is_irrefutable(body, alt, depth + 1)),
        body_ir::PatView::Then { first, next, .. } => {
            spliced_body_pat_is_irrefutable(body, first, depth + 1)
                && spliced_body_pat_is_irrefutable(body, next, depth + 1)
        }
        body_ir::PatView::OptionalAbsent
        | body_ir::PatView::OptionalPresent(_)
        | body_ir::PatView::ErrorResult { .. }
        | body_ir::PatView::LitInline(_)
        | body_ir::PatView::LitTerm(_)
        | body_ir::PatView::LitPending { .. }
        | body_ir::PatView::VariantUnit { .. }
        | body_ir::PatView::Variant { .. }
        | body_ir::PatView::TypeTuple(_)
        | body_ir::PatView::NominalType { .. }
        | body_ir::PatView::NormalForm { .. }
        | body_ir::PatView::Guard { .. }
        | body_ir::PatView::CodeEvidence(_)
        | body_ir::PatView::Unknown(_, _) => false,
    }
}

/// Returns `true` iff `pat` is provably irrefutable for `scrutinee_ty` using `pattern_automata`.
pub(crate) fn is_pa_pattern_irrefutable(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    scrutinee_ty: TypeRef,
    pat: &PaPattern,
    collector: Option<&MatchViewCollector>,
) -> bool {
    if is_trivially_irrefutable_pa_pat(pat) {
        return true;
    }
    if pa_pattern_contains_predicate_case(pat) {
        return false;
    }
    let scrut_is_symbolic = scrutinee_ty.core == TermId::ANY_TYPE
        || fcu_tyres::contains_symbolic_param(elab.pool(), scrutinee_ty.core)
        || matches!(
            elab.pool().view(scrutinee_ty.core),
            TermData::AssociatedType { .. }
                | TermData::FieldType { .. }
                | TermData::ComptimeCall { .. }
        );
    if scrut_is_symbolic {
        return false;
    }
    let Ok(arm) = PaMatchArm::new(0, pat.clone(), false) else {
        return false;
    };
    let type_desc = term_to_type_desc_with_views(exec, elab, scrutinee_ty.core, collector);
    matches!(
        compile_arms(type_desc, vec![arm], CompileBudget::default()),
        Ok(output) if output.is_exhaustive
    )
}

/// Enforce irrefutability on a `let`/`var` pattern without an `else` branch, reusing the
/// same `pattern_automata` coverage checker as `match` (`docs/control-flow/pattern-matching/index.md`).
pub(crate) fn check_let_pattern_irrefutable(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    scrutinee_ty: TypeRef,
    pat: &PaPattern,
    collector: Option<&MatchViewCollector>,
    span: SourceSpan,
) -> ElabResult<()> {
    if elab.undo.in_speculative_probe()
        || elab.in_symbolic_inline_fallback
        || is_trivially_irrefutable_pa_pat(pat)
    {
        return Ok(());
    }
    if pa_pattern_contains_predicate_case(pat) {
        let diag = elab.emit_error(
            span,
            Some(2301),
            "refutable pattern in `let` binding requires an `else` block",
        );
        return Err(ElabError::Failed(diag));
    }
    if scrutinee_ty.core == TermId::ANY_TYPE {
        return Ok(());
    }
    let Ok(arm) = PaMatchArm::new(0, pat.clone(), false) else {
        return Ok(());
    };
    let type_desc = term_to_type_desc_with_views(exec, elab, scrutinee_ty.core, collector);
    if let Ok(output) = compile_arms(type_desc, vec![arm], CompileBudget::default())
        && !output.is_exhaustive
    {
        let missing = output
            .missing_witnesses
            .first()
            .map(|w| w.to_string())
            .unwrap_or_else(|| "_".to_string());
        let diag = elab.emit_error(
            span,
            Some(2301),
            format!("refutable pattern in `let` binding requires an `else` block: pattern `{missing}` not covered"),
        );
        return Err(ElabError::Failed(diag));
    }
    Ok(())
}

/// Open enums used for literal coverage cannot be dispatched as runtime
/// enum tags. An exact view can still switch on the result of a view call
/// without inspecting a tag on the subject. Keep mixed enum plans on the
/// sequential path until the provenance of each enum switch is available.
fn needs_literal_fallback(has_proxy: bool, structural_exact: bool, dag: &DecisionDag) -> bool {
    has_proxy
        && (!structural_exact
            || dag.nodes.iter().any(|node| {
                matches!(
                    node,
                    DagNode::Switch {
                        kind: SwitchKind::Enum { .. },
                        ..
                    }
                )
            }))
}

fn type_desc_has_synthetic_open_enum(td: &TypeDesc) -> bool {
    match td {
        TypeDesc::Enum(e) => {
            (e.is_open
                && e.variants.is_empty()
                && matches!(e.name.as_str(), "float" | "str" | "Symbol"))
                || e.variants.values().any(|vs| match &vs.payload {
                    VariantPayloadType::Unit => false,
                    VariantPayloadType::Tuple(ts) => {
                        ts.iter().any(type_desc_has_synthetic_open_enum)
                    }
                    VariantPayloadType::Record(fs) => {
                        fs.values().any(type_desc_has_synthetic_open_enum)
                    }
                })
        }
        TypeDesc::Optional(inner) | TypeDesc::List(inner) | TypeDesc::EndlessList(inner) => {
            type_desc_has_synthetic_open_enum(inner)
        }
        TypeDesc::ErrorRow(row) => {
            type_desc_has_synthetic_open_enum(&row.ok_type)
                || row
                    .error_tags
                    .values()
                    .any(type_desc_has_synthetic_open_enum)
        }
        TypeDesc::Tuple(ts) => ts.iter().any(type_desc_has_synthetic_open_enum),
        TypeDesc::Record(fs) => fs.values().any(type_desc_has_synthetic_open_enum),
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn compile_match_plan_opts(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    scrutinee_ty: TypeRef,
    pa_arms: Vec<PaMatchArm>,
    hir_arms: &[OwnedPatternArm],
    match_span: SourceSpan,
    check_exhaustive: bool,
    mut structural_exact: bool,
    collector: Option<MatchViewCollector>,
) -> MatchPlanIdx {
    if let Some(ref c) = collector
        && !c.tainted_places.is_empty()
    {
        structural_exact = false;
    }
    let has_complementary_predicate_pair = {
        let mut pred_ids: SmallVec<[u32; 8]> = SmallVec::new();
        let mut found = false;
        for arm in &pa_arms {
            if arm.has_guard {
                continue;
            }
            if let PaPattern::Case {
                id,
                is_predicate: true,
                ..
            } = &arm.pattern
            {
                if pred_ids.contains(&(*id ^ 0x8000_0000)) {
                    found = true;
                    break;
                }
                pred_ids.push(*id);
            }
        }
        found
    };
    let has_synthetic_splice_case = pa_arms
        .iter()
        .any(|arm| pa_pattern_has_synthetic_splice(&arm.pattern));
    let type_desc = term_to_type_desc_with_views(exec, elab, scrutinee_ty.core, collector.as_ref());
    let has_synthetic_open_enum = type_desc_has_synthetic_open_enum(&type_desc);
    let is_record_or_any_desc = matches!(type_desc, TypeDesc::Record(_) | TypeDesc::Any);
    let output = match compile_arms(type_desc, pa_arms, CompileBudget::default()) {
        Ok(output) => output,
        Err(err) => {
            let scrut_is_symbolic = scrutinee_ty.core == TermId::ANY_TYPE
                || fcu_tyres::contains_symbolic_param(elab.pool(), scrutinee_ty.core)
                || matches!(
                    elab.pool().view(scrutinee_ty.core),
                    TermData::AssociatedType { .. }
                        | TermData::FieldType { .. }
                        | TermData::ComptimeCall { .. }
                );
            if !elab.undo.in_speculative_probe()
                && !elab.in_symbolic_inline_fallback
                && (!matches!(err, pattern_automata::CompileError::TypeMismatch { .. })
                    || (!scrut_is_symbolic && !is_record_or_any_desc))
            {
                elab.emit_error(
                    match_span,
                    Some(2304),
                    format!(
                        "cannot verify match exhaustiveness/reachability: {}",
                        err.diagnostic_message()
                    ),
                );
            }
            return MatchPlanIdx::NONE;
        }
    };

    let is_exhaustive = output.is_exhaustive || has_complementary_predicate_pair;
    if check_exhaustive && !is_exhaustive && !elab.undo.in_speculative_probe() {
        let is_float_scrut = matches!(
            elab.pool().view(scrutinee_ty.core),
            TermData::Primitive(
                Primitive::F16
                    | Primitive::Bf16
                    | Primitive::F32
                    | Primitive::F64
                    | Primitive::Float
            )
        );
        let missing_summary = if is_float_scrut {
            "NaN".to_string()
        } else {
            output
                .missing_witnesses
                .first()
                .map(|w| w.to_string())
                .unwrap_or_else(|| "_".to_string())
        };
        elab.emit_error(
            match_span,
            Some(2301),
            format!("non-exhaustive match: missing pattern `{missing_summary}`"),
        );
    }

    for &unreach in &output.unreachable_arms {
        let sp = hir_arms.get(unreach).map_or(match_span, |a| a.span);
        elab.emit_warning(sp, Some(2302), format!("unreachable match arm #{unreach}"));
    }

    // `f16`/`bf16`/`f32`/`f64`/`str`/`Symbol` (including when nested inside `?T`, `!E T`,
    // tuples, records, etc., such as `?Symbol` in `PackedPair.packed_mode() matches .byte?`)
    // use a synthetic `EnumType::open(...)` proxy strictly for exhaustiveness & reachability
    // checking (`E2301`/`E2302`). Never emit a `CompactMatchPlan` with `CompactSwitchView::Enum`
    // for them or for synthetic CMTT `pat_splice` cases, since neither `comptime_vm` nor `fcu_iir`
    // switches on non-nominal values as enum variants — let both backends lower their exact
    // `BodyIr` `PatView::LitTerm` / `PatView::Guard` / spliced patterns directly!
    if has_synthetic_splice_case
        || needs_literal_fallback(has_synthetic_open_enum, structural_exact, &output.dag)
    {
        return MatchPlanIdx::NONE;
    }

    let mut flags = MatchPlanFlags::empty();
    if is_exhaustive {
        flags |= MatchPlanFlags::EXHAUSTIVE | MatchPlanFlags::EXACT;
    }
    if structural_exact {
        flags |= MatchPlanFlags::STRUCTURAL_EXACT;
    }

    let pool = elab.pool();
    let tid = elab.tid();
    let mut plan = CompactMatchPlan::from_decision_dag(
        scrutinee_ty,
        flags,
        &output.dag,
        &output.unreachable_arms,
        |s| pool.intern_sym(tid, s),
    );
    if let Some(coll) = collector {
        populate_match_plan_views(&mut plan, &coll, structural_exact, |s| {
            pool.intern_sym(tid, s)
        });
    }
    elab.body.push_match_plan(plan)
}

/// Compile a function-level `case` pattern-dispatch body through `pattern_automata`:
/// - Enforces pairwise disjointness across arms (declaration/file scan order does NOT establish
///   pattern priority per `docs/functions/pattern-functions.md#L34`).
/// - Enforces full exhaustiveness across single- and multi-parameter pattern combinations (`E2301`).
#[allow(clippy::too_many_arguments)]
pub fn compile_case_fn_match_plan(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    scrutinee_ty: TypeRef,
    pa_arms: Vec<PaMatchArm>,
    arm_spans: &[SourceSpan],
    fn_span: SourceSpan,
    mut structural_exact: bool,
    collector: Option<MatchViewCollector>,
) -> MatchPlanIdx {
    if let Some(ref c) = collector
        && !c.tainted_places.is_empty()
    {
        structural_exact = false;
    }
    let has_synthetic_splice_case = pa_arms
        .iter()
        .any(|arm| pa_pattern_has_synthetic_splice(&arm.pattern));
    let type_desc = term_to_type_desc_with_views(exec, elab, scrutinee_ty.core, collector.as_ref());
    let has_synthetic_open_enum = type_desc_has_synthetic_open_enum(&type_desc);
    let mut reported_overlap = vec![false; pa_arms.len()];
    if !elab.undo.in_speculative_probe() && !elab.in_symbolic_inline_fallback {
        for i in 0..pa_arms.len() {
            for j in (i + 1)..pa_arms.len() {
                match pattern_automata::patterns_overlap(
                    &type_desc,
                    &pa_arms[i].pattern,
                    &pa_arms[j].pattern,
                    CompileBudget::default(),
                ) {
                    Ok(true) => {
                        reported_overlap[j] = true;
                        let sp = arm_spans.get(j).copied().unwrap_or(fn_span);
                        elab.emit_error(
                            sp,
                            Some(2303),
                            format!(
                                "overlapping `case` arms in pattern function: arm #{} overlaps with arm #{} (declaration order does not establish pattern priority)",
                                j + 1,
                                i + 1
                            ),
                        );
                    }
                    Ok(false) => {}
                    Err(err) => {
                        if !matches!(err, pattern_automata::CompileError::TypeMismatch { .. }) {
                            reported_overlap[j] = true;
                            let sp = arm_spans.get(j).copied().unwrap_or(fn_span);
                            elab.emit_error(
                                sp,
                                Some(2304),
                                format!(
                                    "cannot prove disjointness between `case` arm #{} and arm #{}: {}",
                                    i + 1,
                                    j + 1,
                                    err.diagnostic_message()
                                ),
                            );
                        }
                    }
                }
            }
        }
    }

    let output = match compile_arms(type_desc, pa_arms, CompileBudget::default()) {
        Ok(output) => output,
        Err(err) => {
            if !elab.undo.in_speculative_probe()
                && !elab.in_symbolic_inline_fallback
                && !matches!(err, pattern_automata::CompileError::TypeMismatch { .. })
            {
                elab.emit_error(
                    fn_span,
                    Some(2304),
                    format!(
                        "cannot verify pattern function exhaustiveness/disjointness: {}",
                        err.diagnostic_message()
                    ),
                );
            }
            return MatchPlanIdx::NONE;
        }
    };

    if !output.is_exhaustive && !elab.undo.in_speculative_probe() {
        let missing_summary = output
            .missing_witnesses
            .first()
            .map(|w| w.to_string())
            .unwrap_or_else(|| "_".to_string());
        elab.emit_error(
            fn_span,
            Some(2301),
            format!("non-exhaustive pattern function: missing pattern `{missing_summary}`"),
        );
    }

    if !elab.undo.in_speculative_probe() {
        for &unreach in &output.unreachable_arms {
            if reported_overlap.get(unreach).copied().unwrap_or(false) {
                continue;
            }
            let sp = arm_spans.get(unreach).copied().unwrap_or(fn_span);
            elab.emit_error(
                sp,
                Some(2303),
                format!(
                    "overlapping or unreachable `case` arm #{} in pattern function",
                    unreach + 1
                ),
            );
        }
    }

    if has_synthetic_splice_case
        || needs_literal_fallback(has_synthetic_open_enum, structural_exact, &output.dag)
    {
        return MatchPlanIdx::NONE;
    }

    let mut flags = MatchPlanFlags::empty();
    if output.is_exhaustive {
        flags |= MatchPlanFlags::EXHAUSTIVE | MatchPlanFlags::EXACT;
    }
    if structural_exact {
        flags |= MatchPlanFlags::STRUCTURAL_EXACT;
    }

    let pool = elab.pool();
    let tid = elab.tid();
    let mut plan = CompactMatchPlan::from_decision_dag(
        scrutinee_ty,
        flags,
        &output.dag,
        &output.unreachable_arms,
        |s| pool.intern_sym(tid, s),
    );
    if let Some(coll) = collector {
        populate_match_plan_views(&mut plan, &coll, structural_exact, |s| {
            pool.intern_sym(tid, s)
        });
    }
    elab.body.push_match_plan(plan)
}

fn populate_match_plan_views(
    plan: &mut CompactMatchPlan,
    coll: &MatchViewCollector,
    include_view_calls: bool,
    mut intern_sym: impl FnMut(&str) -> fcu::SymId,
) {
    for lv in &coll.list_views {
        if coll.tainted_places.contains(&lv.place) {
            continue;
        }
        let place_extra = plan.encode_place(&lv.place, &mut intern_sym);
        let mut flags = 0u8;
        if lv.endless {
            flags |= CompactListViewOps::FLAG_ENDLESS;
        }
        if lv.by_value {
            flags |= CompactListViewOps::FLAG_BY_VALUE;
        }
        plan.list_views.push(CompactListViewOps {
            place_extra,
            protocol: lv.protocol,
            mode_raw: lv.mode as u8,
            flags,
            _pad: 0,
            size_type: lv.size_type,
            element_type: lv.element_type,
            rest_type: lv.rest_type,
            length_method: lv.length_method,
            element_method: lv.element_method,
            rest_method: lv.rest_method,
        });
    }
    if !coll.case_views.is_empty() {
        let empty_binds = ExtraIdx::from_usize(plan.dag_extra.len());
        plan.dag_extra.push(0);
        for cv in &coll.case_views {
            if coll.tainted_places.contains(&cv.place) {
                continue;
            }
            let place_extra = plan.encode_place(&cv.place, &mut intern_sym);
            plan.case_views.push(CompactCaseViewOps {
                id: cv.id,
                place_extra,
                declaration: cv.declaration,
                bindings_extra: empty_binds,
                payload_type: cv.payload_type,
                is_predicate: u8::from(cv.is_predicate),
                _pad: [0; 3],
            });
        }
    }
    if include_view_calls {
        for vc in &coll.view_calls {
            if coll.tainted_places.contains(&vc.place) {
                continue;
            }
            let place_extra = plan.encode_place(&vc.place, &mut intern_sym);
            plan.view_calls.push(CompactViewCall {
                place_extra,
                kind: vc.kind,
                flags: vc.flags,
                _pad: 0,
                key: vc.key,
                observe_local: vc.observe_local,
                call_expr_raw: vc.call_expr.0,
            });
        }
    }
}

fn term_to_type_desc_with_views(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    ty: TermId,
    collector: Option<&MatchViewCollector>,
) -> TypeDesc {
    let mut cur_steps = Vec::new();
    term_to_type_desc_inner(exec, elab, ty, collector, &mut cur_steps, 0)
}

fn term_to_type_desc(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    ty: TermId,
) -> TypeDesc {
    let mut cur_steps = Vec::new();
    term_to_type_desc_inner(exec, elab, ty, None, &mut cur_steps, 0)
}

fn term_to_type_desc_inner(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    ty: TermId,
    collector: Option<&MatchViewCollector>,
    cur_steps: &mut Vec<PaPlaceStep>,
    depth: usize,
) -> TypeDesc {
    if depth >= 8 {
        return TypeDesc::Any;
    }
    if let Some(coll) = collector {
        let cur_place = PaPlace {
            steps: cur_steps.clone(),
        };
        if let TermData::Pointer(inner) = elab.pool().view(ty)
            && coll.ref_inputs.contains(&(cur_place.clone(), ty))
        {
            return term_to_type_desc_inner(exec, elab, inner, collector, cur_steps, depth + 1);
        }
        if !coll.tainted_places.contains(&cur_place) {
            if let Some(lv) = coll.list_views.iter().find(|lv| lv.place == cur_place) {
                cur_steps.push(PaPlaceStep::ListElem(0));
                let elem_desc = term_to_type_desc_inner(
                    exec,
                    elab,
                    lv.element_type,
                    collector,
                    cur_steps,
                    depth + 1,
                );
                cur_steps.pop();
                return if lv.endless {
                    TypeDesc::EndlessList(Box::new(elem_desc))
                } else {
                    TypeDesc::List(Box::new(elem_desc))
                };
            }
            if let Some((is_map_view, fields)) = coll.virtual_record_fields.get(&cur_place) {
                let mut fm = BTreeMap::new();
                for (fname, &fty) in fields {
                    cur_steps.push(PaPlaceStep::RecordField(fname.clone()));
                    if *is_map_view {
                        cur_steps.push(PaPlaceStep::OptionalInner);
                    }
                    let inner_desc =
                        term_to_type_desc_inner(exec, elab, fty, collector, cur_steps, depth + 1);
                    if *is_map_view {
                        cur_steps.pop();
                    }
                    cur_steps.pop();
                    fm.insert(
                        fname.clone(),
                        if *is_map_view {
                            TypeDesc::Optional(Box::new(inner_desc))
                        } else {
                            inner_desc
                        },
                    );
                }
                return TypeDesc::Record(fm);
            }
            if let Some(vv) = coll.virtual_variant_views.get(&cur_place) {
                if let TermData::Nominal { decl: tag_decl, .. } = elab.pool().view(vv.tag_ty)
                    && let Ok(hdr) = elab.pt.ensure_nominal_header(tag_decl, exec).copied()
                    && matches!(hdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum)
                {
                    let variants = decode_nominal_variants(elab.pool(), hdr.variants);
                    let mut map = BTreeMap::new();
                    for (idx, v) in variants.iter().enumerate() {
                        let vname = elab.pool().sym_str(v.name).to_string();
                        let tag = VariantTag::named(vname.clone());
                        let payload = match vv.payload_views.get(&vname).copied().flatten() {
                            Some(view_ty) => {
                                cur_steps.push(PaPlaceStep::VariantTupleField {
                                    tag: tag.clone(),
                                    index: 0,
                                });
                                let inner_desc = term_to_type_desc_inner(
                                    exec,
                                    elab,
                                    view_ty,
                                    collector,
                                    cur_steps,
                                    depth + 1,
                                );
                                cur_steps.pop();
                                VariantPayloadType::Tuple(vec![inner_desc])
                            }
                            None => VariantPayloadType::Unit,
                        };
                        map.insert(
                            tag,
                            VariantSchema {
                                discrete_code: Some(idx as i128),
                                payload,
                            },
                        );
                    }
                    let enum_name = elab
                        .pt
                        .fcu
                        .decls
                        .meta(tag_decl)
                        .map(|m| elab.pool().sym_str(m.name).to_string())
                        .unwrap_or_else(|| format!("Enum{}", tag_decl.0));
                    let is_dst = elab
                        .pt
                        .fcu
                        .pattern_enums
                        .read()
                        .get(&tag_decl)
                        .is_some_and(|pe| pe.is_dst);
                    return TypeDesc::Enum(if is_dst {
                        EnumType::open(enum_name, map)
                    } else {
                        EnumType::closed(enum_name, map)
                    });
                }
                if vv.tag_ty == TermId::SYMBOL {
                    let mut map = BTreeMap::new();
                    for (vname, &view_opt) in &vv.payload_views {
                        let tag = VariantTag::named(vname.clone());
                        let payload = match view_opt {
                            Some(view_ty) => {
                                cur_steps.push(PaPlaceStep::VariantTupleField {
                                    tag: tag.clone(),
                                    index: 0,
                                });
                                let inner_desc = term_to_type_desc_inner(
                                    exec,
                                    elab,
                                    view_ty,
                                    collector,
                                    cur_steps,
                                    depth + 1,
                                );
                                cur_steps.pop();
                                VariantPayloadType::Tuple(vec![inner_desc])
                            }
                            None => VariantPayloadType::Unit,
                        };
                        map.insert(
                            tag,
                            VariantSchema {
                                discrete_code: None,
                                payload,
                            },
                        );
                    }
                    return TypeDesc::Enum(EnumType::open("Symbol", map));
                }
            }
        }
    }
    match elab.pool().view(ty) {
        TermData::Primitive(Primitive::Bool) => TypeDesc::Bool,
        TermData::Primitive(Primitive::Char) => TypeDesc::Char,
        TermData::Primitive(Primitive::SizedInt { signed, width }) => TypeDesc::Int(if signed {
            IntType::SignedBits(width)
        } else {
            IntType::UnsignedBits(width)
        }),
        TermData::Primitive(Primitive::I8) => TypeDesc::Int(IntType::SignedBits(8)),
        TermData::Primitive(Primitive::I16) => TypeDesc::Int(IntType::SignedBits(16)),
        TermData::Primitive(Primitive::I32) => TypeDesc::Int(IntType::SignedBits(32)),
        TermData::Primitive(Primitive::I64) => TypeDesc::Int(IntType::SignedBits(64)),
        TermData::Primitive(Primitive::I128) => TypeDesc::Int(IntType::SignedBits(128)),
        TermData::Primitive(Primitive::U8) => TypeDesc::Int(IntType::UnsignedBits(8)),
        TermData::Primitive(Primitive::U16) => TypeDesc::Int(IntType::UnsignedBits(16)),
        TermData::Primitive(Primitive::U32) => TypeDesc::Int(IntType::UnsignedBits(32)),
        TermData::Primitive(Primitive::U64) => TypeDesc::Int(IntType::UnsignedBits(64)),
        TermData::Primitive(Primitive::U128) => TypeDesc::Int(IntType::UnsignedBits(128)),
        TermData::Primitive(Primitive::Isize | Primitive::Integer) => {
            TypeDesc::Int(IntType::OpenSigned)
        }
        TermData::Primitive(Primitive::Usize) => TypeDesc::Int(IntType::OpenUnsigned),
        TermData::Primitive(
            Primitive::F16 | Primitive::Bf16 | Primitive::F32 | Primitive::F64 | Primitive::Float,
        ) => TypeDesc::Enum(EnumType::open("float", BTreeMap::new())),
        TermData::Primitive(Primitive::Str) => {
            TypeDesc::Enum(EnumType::open("str", BTreeMap::new()))
        }
        TermData::Primitive(Primitive::Symbol) => {
            TypeDesc::Enum(EnumType::open("Symbol", BTreeMap::new()))
        }
        TermData::Primitive(Primitive::BitVec(w)) => TypeDesc::BitVec(w),
        TermData::Pointer(inner) => {
            if matches!(
                elab.pool().view(inner),
                TermData::Optional(_)
                    | TermData::ErrorResult { .. }
                    | TermData::DeferredErrorResult { .. }
            ) || matches!(
                elab.pool().view(inner),
                TermData::Nominal { decl, .. }
                    if elab.pt.fcu.decls.meta(decl).is_some_and(|m| matches!(
                        m.kind,
                        DeclKind::Enum | DeclKind::SyntheticEnum
                    ))
            ) {
                term_to_type_desc_inner(exec, elab, inner, collector, cur_steps, depth + 1)
            } else {
                TypeDesc::Any
            }
        }
        TermData::Optional(inner) => {
            cur_steps.push(PaPlaceStep::OptionalInner);
            let inner_d =
                term_to_type_desc_inner(exec, elab, inner, collector, cur_steps, depth + 1);
            cur_steps.pop();
            TypeDesc::Optional(Box::new(inner_d))
        }
        TermData::ErrorResult { errors, result } => {
            cur_steps.push(PaPlaceStep::ErrorOkInner);
            let ok_type = Box::new(term_to_type_desc_inner(
                exec,
                elab,
                result,
                collector,
                cur_steps,
                depth + 1,
            ));
            cur_steps.pop();
            let mut error_tags = BTreeMap::new();
            cur_steps.push(PaPlaceStep::ErrorErrInner);
            for e in errors {
                let ety = term_to_type_desc_inner(exec, elab, e, collector, cur_steps, depth + 1);
                error_tags.insert(ErrorTag::new(format!("E{}", e.0)), ety);
            }
            cur_steps.pop();
            TypeDesc::ErrorRow(ErrorRowType {
                ok_type,
                error_tags,
                is_open: false,
            })
        }
        TermData::Tuple(elems) => {
            let mut out = Vec::with_capacity(elems.len());
            for (i, &e) in elems.iter().enumerate() {
                cur_steps.push(PaPlaceStep::TupleField(i));
                out.push(term_to_type_desc_inner(
                    exec,
                    elab,
                    e,
                    collector,
                    cur_steps,
                    depth + 1,
                ));
                cur_steps.pop();
            }
            TypeDesc::Tuple(out)
        }
        TermData::Record(fields) => {
            let mut fm = BTreeMap::new();
            for (fname_sym, fty) in fields {
                let fname = elab.pool().sym_str(fname_sym).to_string();
                cur_steps.push(PaPlaceStep::RecordField(fname.clone()));
                fm.insert(
                    fname,
                    term_to_type_desc_inner(exec, elab, fty, collector, cur_steps, depth + 1),
                );
                cur_steps.pop();
            }
            TypeDesc::Record(fm)
        }
        TermData::NormalForm { .. } => {
            let elems = extract_tuple_elem_tys(elab.pool(), ty);
            if !elems.is_empty() {
                let mut out = Vec::with_capacity(elems.len());
                for (i, &e) in elems.iter().enumerate() {
                    cur_steps.push(PaPlaceStep::TupleField(i));
                    out.push(term_to_type_desc_inner(
                        exec,
                        elab,
                        e,
                        collector,
                        cur_steps,
                        depth + 1,
                    ));
                    cur_steps.pop();
                }
                TypeDesc::Tuple(out)
            } else {
                TypeDesc::Any
            }
        }
        TermData::Nominal { decl, args } => {
            if let Ok(hdr) = elab.pt.ensure_nominal_header(decl, exec).copied() {
                if matches!(hdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum) {
                    let variants = decode_nominal_variants(elab.pool(), hdr.variants);
                    let mut map = BTreeMap::new();
                    for (idx, v) in variants.iter().enumerate() {
                        let name = elab.pool().sym_str(v.name).to_string();
                        let tag = VariantTag::named(name.clone());
                        let payload = match v.shape {
                            VariantShape::Unit => VariantPayloadType::Unit,
                            VariantShape::Tuple => {
                                let mut out = Vec::with_capacity(v.fields.len());
                                for (fi, f) in v.fields.iter().enumerate() {
                                    let ft = if args.is_empty() {
                                        f.ty
                                    } else {
                                        semantic_pool::subst_term(
                                            elab.pool(),
                                            elab.tid(),
                                            f.ty,
                                            0,
                                            &args,
                                        )
                                    };
                                    cur_steps.push(PaPlaceStep::VariantTupleField {
                                        tag: tag.clone(),
                                        index: fi,
                                    });
                                    out.push(term_to_type_desc_inner(
                                        exec,
                                        elab,
                                        ft,
                                        collector,
                                        cur_steps,
                                        depth + 1,
                                    ));
                                    cur_steps.pop();
                                }
                                VariantPayloadType::Tuple(out)
                            }
                            VariantShape::Struct => {
                                let mut fm = BTreeMap::new();
                                for f in &v.fields {
                                    let fname = elab.pool().sym_str(f.name).to_string();
                                    let ft = if args.is_empty() {
                                        f.ty
                                    } else {
                                        semantic_pool::subst_term(
                                            elab.pool(),
                                            elab.tid(),
                                            f.ty,
                                            0,
                                            &args,
                                        )
                                    };
                                    cur_steps.push(PaPlaceStep::VariantRecordField {
                                        tag: tag.clone(),
                                        field: fname.clone(),
                                    });
                                    fm.insert(
                                        fname,
                                        term_to_type_desc_inner(
                                            exec,
                                            elab,
                                            ft,
                                            collector,
                                            cur_steps,
                                            depth + 1,
                                        ),
                                    );
                                    cur_steps.pop();
                                }
                                VariantPayloadType::Record(fm)
                            }
                        };
                        map.insert(
                            tag,
                            VariantSchema {
                                discrete_code: Some(idx as i128),
                                payload,
                            },
                        );
                    }
                    let enum_name = elab
                        .pt
                        .fcu
                        .decls
                        .meta(decl)
                        .map(|m| elab.pool().sym_str(m.name).to_string())
                        .unwrap_or_else(|| format!("Enum{}", decl.0));
                    let is_dst = elab
                        .pt
                        .fcu
                        .pattern_enums
                        .read()
                        .get(&decl)
                        .is_some_and(|pe| pe.is_dst);
                    return TypeDesc::Enum(if is_dst {
                        EnumType::open(enum_name, map)
                    } else {
                        EnumType::closed(enum_name, map)
                    });
                }
                if matches!(hdr.kind, DeclKind::Struct | DeclKind::SyntheticStruct)
                    && hdr.packed_mode != 2
                {
                    let fields = comptime_vm::decode_nominal_fields(elab.pool(), hdr.fields);
                    let mut fm = BTreeMap::new();
                    for f in &fields {
                        let fname = elab.pool().sym_str(f.name).to_string();
                        let ft = if args.is_empty() {
                            f.ty
                        } else {
                            semantic_pool::subst_term(elab.pool(), elab.tid(), f.ty, 0, &args)
                        };
                        cur_steps.push(PaPlaceStep::RecordField(fname.clone()));
                        fm.insert(
                            fname,
                            term_to_type_desc_inner(
                                exec,
                                elab,
                                ft,
                                collector,
                                cur_steps,
                                depth + 1,
                            ),
                        );
                        cur_steps.pop();
                    }
                    return TypeDesc::Record(fm);
                }
            }
            TypeDesc::Any
        }
        _ => TypeDesc::Any,
    }
}

fn extract_tuple_elem_tys(pool: &semantic_pool::SemanticPool, ty: TermId) -> SmallVec<[TermId; 4]> {
    match pool.view(ty) {
        TermData::Tuple(ts) => ts,
        TermData::NormalForm { args, .. } => {
            if args.len() == 1 {
                match pool.view(args[0]) {
                    TermData::ValUnit => return SmallVec::new(),
                    TermData::ValTuple(elems) => return elems,
                    TermData::ValListConcat { .. } | TermData::ValNominal { .. } => {
                        let flat = crate::sigs::extract_subject_clause_args(pool, ty);
                        return flat.into_iter().collect();
                    }
                    _ => {}
                }
            }
            args
        }
        _ => SmallVec::new(),
    }
}

/// Build a direct [`CompactMatchPlan`] for a fixed-width pattern enum's checked `try_from`
/// acceptance match (arm 0 = valid encoding `present`, arm 1 = wildcard `absent`).
///
/// The root `SwitchKind::Enum` explicitly routes every declared variant index to arm 0 and
/// keeps `default = Some(arm 1)` with `EXHAUSTIVE` cleared so invalid bit encodings always
/// follow the rejection edge to `null`.
pub fn build_pattern_enum_try_from_plan(
    elab: &mut UnitElab<'_, '_, '_>,
    enum_tr: TypeRef,
    pe: &fcu::PatternEnumLayout,
) -> MatchPlanIdx {
    if pe.is_dst || pe.bit_width == 0 || pe.bit_width > 128 || pe.variants.is_empty() {
        return MatchPlanIdx::NONE;
    }
    let cases: BTreeMap<VariantTag, NodeId> = (0..pe.variants.len())
        .map(|vi| (VariantTag::discrete(vi as i128), NodeId(0)))
        .collect();
    let dag = DecisionDag {
        nodes: vec![
            DagNode::Leaf {
                arm_index: 0,
                bindings: Vec::new(),
            },
            DagNode::Leaf {
                arm_index: 1,
                bindings: Vec::new(),
            },
            DagNode::Switch {
                place: PaPlace::root(),
                kind: SwitchKind::Enum {
                    cases,
                    default: Some(NodeId(1)),
                },
            },
        ],
        root: NodeId(2),
    };
    let pool = elab.pool();
    let tid = elab.tid();
    let plan = CompactMatchPlan::from_decision_dag(
        enum_tr,
        MatchPlanFlags::STRUCTURAL_EXACT,
        &dag,
        &[],
        |s| pool.intern_sym(tid, s),
    );
    elab.body.push_match_plan(plan)
}

fn bare_variant_pa_payload(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    enum_decl: Option<DeclId>,
    vidx_opt: Option<u32>,
) -> VariantPayloadPattern {
    let (Some(d), Some(vidx)) = (enum_decl, vidx_opt) else {
        return VariantPayloadPattern::Unit;
    };
    let Ok(hdr) = elab.pt.ensure_nominal_header(d, exec).copied() else {
        return VariantPayloadPattern::Unit;
    };
    let variants = decode_nominal_variants(elab.pool(), hdr.variants);
    let Some(v) = variants.get(vidx as usize) else {
        return VariantPayloadPattern::Unit;
    };
    match v.shape {
        VariantShape::Unit => VariantPayloadPattern::Unit,
        VariantShape::Tuple => VariantPayloadPattern::Tuple(vec![PaPattern::Wild; v.fields.len()]),
        VariantShape::Struct => VariantPayloadPattern::Record(BTreeMap::new()),
    }
}

fn try_elaborate_enum_group_pattern(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    enum_decl: DeclId,
    group_name: &str,
    is_ptr: bool,
    span: SourceRange,
) -> Option<ElabPattern> {
    let hdr = elab
        .pt
        .ensure_nominal_header(enum_decl, exec)
        .ok()
        .copied()?;
    let variants = decode_nominal_variants(elab.pool(), hdr.variants);
    let eff_name = strip_enum_prefix(elab.pt.fcu, enum_decl, group_name);
    let prefix = format!("{eff_name}.");
    let mut pat_alts = SmallVec::<[PatId; 8]>::new();
    let mut pa_alts = Vec::new();
    for (idx, v) in variants.iter().enumerate() {
        let vname = elab.pool().sym_str(v.name).to_string();
        if vname.starts_with(&prefix) {
            let wilds: SmallVec<[PatId; 4]> = (0..v.fields.len())
                .map(|_| elab.body.pat_wild(span))
                .collect();
            pat_alts.push(elab.body.pat_variant(enum_decl, idx as u32, &wilds, span));
            let payload = match v.shape {
                VariantShape::Unit => VariantPayloadPattern::Unit,
                VariantShape::Tuple => {
                    VariantPayloadPattern::Tuple(vec![PaPattern::Wild; v.fields.len()])
                }
                VariantShape::Struct => VariantPayloadPattern::Record(BTreeMap::new()),
            };
            pa_alts.push(PaPattern::EnumVariant {
                tag: VariantTag::named(vname),
                payload,
            });
        }
    }
    if pat_alts.is_empty() {
        return None;
    }
    let pat_id = if pat_alts.len() == 1 {
        pat_alts[0]
    } else {
        elab.body.pat_or(&pat_alts, span)
    };
    let pa_pat = if pa_alts.len() == 1 {
        pa_alts.pop().unwrap()
    } else {
        PaPattern::Or(pa_alts)
    };
    Some(ElabPattern {
        pat_id,
        pa_pat,
        structural_exact: !is_ptr,
    })
}

fn try_elaborate_case_view_pattern(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    scrutinee_ty: TypeRef,
    vname: &str,
    args: &[OwnedPatId],
    mutable: bool,
    span: SourceRange,
) -> ElabResult<Option<ElabPattern>> {
    let TermData::Nominal {
        decl: nom_decl,
        args: nom_args,
    } = elab.pool().view(scrutinee_ty.core)
    else {
        return Ok(None);
    };
    let nom_args_vec: SmallVec<[TermId; 4]> = nom_args.into_iter().collect();
    let eff_vname = strip_enum_prefix(elab.pt.fcu, nom_decl, vname);
    let sym = elab.intern_sym(eff_vname);
    let mut case_decl_opt = None;
    for idx in 0..elab.pt.fcu.decls.decl_count() {
        let cd = DeclId(idx);
        let Some(m) = elab.pt.fcu.decls.meta(cd) else {
            continue;
        };
        if m.name != sym || m.boundary != fcu::ContractBoundary::CaseDef {
            continue;
        }
        let parent_matches = match m.parent.get() {
            Some(p) if p == nom_decl => true,
            Some(p)
                if elab
                    .pt
                    .fcu
                    .decls
                    .meta(p)
                    .is_some_and(|pm| pm.kind == DeclKind::Impl) =>
            {
                elab.pt.ensure_impl_header(p, exec).ok().is_some_and(|hdr| {
                    match elab.pool().view(hdr.subject) {
                        TermData::Nominal { decl, .. } => decl == nom_decl,
                        _ => false,
                    }
                })
            }
            _ => false,
        };
        if parent_matches {
            case_decl_opt = Some(cd);
            break;
        }
    }
    let Some(case_decl) = case_decl_opt else {
        return Ok(None);
    };
    let sig_data = elab.pt.ensure_decl_sig(case_decl, exec)?;
    let inst_sig = if nom_args_vec.is_empty() {
        sig_data.sig
    } else {
        semantic_pool::subst_term(elab.pool(), elab.tid(), sig_data.sig, 0, &nom_args_vec)
    };
    let (param_tys, ret_ty_core) = {
        let mut cur = inst_sig;
        let mut res = (SmallVec::<[TermId; 4]>::new(), TermId::ANY_TYPE);
        for _ in 0..4 {
            match elab.pool().view(cur) {
                TermData::Function { params, result, .. } => {
                    res = (params.into_iter().map(|p| p.ty).collect(), result);
                    break;
                }
                TermData::PureFunction(i)
                | TermData::UnsafeFunction(i)
                | TermData::ComptimeFunction(i)
                | TermData::AbiFunction { inner: i, .. }
                | TermData::NormalFormFunction { inner: i, .. } => cur = i,
                _ => break,
            }
        }
        res
    };
    let s_loc = elab.alloc_local(
        scrutinee_ty,
        LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
        crate::locals::NO_HIR_LOCAL,
        OptSymId::NONE,
    );
    let s_ref = elab.body.emit_local(s_loc, scrutinee_ty, span);
    let self_by_ref = param_tys
        .first()
        .is_some_and(|&p| matches!(elab.pool().view(p), TermData::Pointer(_)));
    let self_arg = if self_by_ref {
        let ptr_core = elab.pool().intern_term(
            elab.tid(),
            &semantic_pool::TermKey::Pointer(scrutinee_ty.core),
        );
        elab.body
            .emit_address_of(s_ref, TypeRef::new(ptr_core, scrutinee_ty.env), span)
    } else {
        s_ref
    };
    let callee_e = if nom_args_vec.is_empty() {
        elab.body
            .emit_function(case_decl, TypeRef::from_closed(inst_sig), span)
    } else {
        let arg_slice = elab.pool().alloc_term_slice(elab.tid(), &nom_args_vec);
        elab.body
            .emit_function_instance(case_decl, arg_slice, TypeRef::from_closed(inst_sig), span)
    };
    let ret_ty = TypeRef::new(ret_ty_core, scrutinee_ty.env);
    let call_arg = body_ir::CallArgument::value_arg(0, self_arg);
    let call_e = elab
        .body
        .emit_call(callee_e, &[call_arg], &[], &[], ret_ty, span);
    elab.invalidate_mutable_aliases_and_effects();

    let (is_opt, is_bool_pred, inner_core) = match elab.pool().view(ret_ty_core) {
        TermData::Optional(inner) => (true, false, inner),
        TermData::Primitive(Primitive::Bool) if args.is_empty() => (false, true, TermId::BOOL),
        _ => (false, false, ret_ty_core),
    };
    let is_pure = is_decl_pure_for_pattern_view(exec, elab, case_decl);
    let pure_case_id = if is_pure && (is_opt || is_bool_pred) {
        elab.match_view_collector.as_mut().map(|coll| {
            let place = coll.cur_place();
            let cid = coll.intern_case_view(
                place.clone(),
                CaseViewKey::CaseDecl(case_decl),
                case_decl,
                inner_core,
                is_bool_pred,
            );
            coll.record_view_call(CollectedViewCall {
                place,
                kind: view_call_kind::CASE,
                flags: if is_opt {
                    CompactViewCall::FLAG_RETURNS_OPTIONAL
                } else {
                    0
                },
                key: cid,
                observe_local: s_loc,
                call_expr: call_e,
            });
            cid
        })
    } else {
        None
    };

    let inner_ty = TypeRef::new(inner_core, scrutinee_ty.env);
    let (payload_pat, payload_pa, payload_exact) = if args.is_empty() {
        (elab.body.pat_wild(span), PaPattern::Wild, true)
    } else if args.len() == 1 && extract_tuple_elem_tys(elab.pool(), inner_core).len() <= 1 {
        let el = if let Some(cid) = pure_case_id {
            with_place_step(elab, PaPlaceStep::CasePayload(cid), |elab| {
                elaborate_pattern(exec, elab, file, args[0], inner_ty, mutable)
            })?
        } else {
            elaborate_pattern(exec, elab, file, args[0], inner_ty, mutable)?
        };
        (el.pat_id, el.pa_pat, el.structural_exact)
    } else {
        let elem_tys = extract_tuple_elem_tys(elab.pool(), inner_core);
        let mut sub_pats = SmallVec::<[PatId; 4]>::with_capacity(args.len());
        let mut sub_pa = Vec::with_capacity(args.len());
        let mut all_exact = elem_tys.len() == args.len();
        for (i, &ap) in args.iter().enumerate() {
            let ety = elem_tys
                .get(i)
                .copied()
                .map(|c| TypeRef::new(c, scrutinee_ty.env))
                .unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE));
            let el = if let Some(cid) = pure_case_id {
                with_place_step(elab, PaPlaceStep::CasePayload(cid), |elab| {
                    with_place_step(elab, PaPlaceStep::TupleField(i), |elab| {
                        elaborate_pattern(exec, elab, file, ap, ety, mutable)
                    })
                })?
            } else {
                elaborate_pattern(exec, elab, file, ap, ety, mutable)?
            };
            all_exact &= el.structural_exact;
            sub_pats.push(el.pat_id);
            sub_pa.push(el.pa_pat);
        }
        (
            elab.body.pat_tuple(&sub_pats, span),
            PaPattern::Tuple(sub_pa),
            all_exact,
        )
    };
    let next_pat = if is_opt {
        elab.body.pat_optional_present(payload_pat, span)
    } else if is_bool_pred {
        elab.body.pat_lit_inline(PatInlineLit::Bool(true), span)
    } else {
        payload_pat
    };
    let s_wild = elab.body.pat_wild(span);
    let s_bind = if self_by_ref {
        elab.body.pat_observe(s_loc, s_wild, span)
    } else {
        elab.body.pat_binding(s_loc, s_wild, span)
    };
    let then_pat = elab.body.pat_then(s_bind, call_e, next_pat, span);

    if let Some(cid) = pure_case_id {
        let payload_ty_desc = if is_bool_pred {
            None
        } else {
            Some(Box::new(term_to_type_desc(exec, elab, inner_core)))
        };
        return Ok(Some(ElabPattern {
            pat_id: then_pat,
            pa_pat: PaPattern::Case {
                id: cid,
                is_predicate: is_bool_pred,
                payload_ty: payload_ty_desc,
                payload: Box::new(payload_pa),
            },
            structural_exact: payload_exact,
        }));
    }

    if let Some(coll) = elab.match_view_collector.as_mut() {
        coll.taint_current();
    }
    Ok(Some(ElabPattern::approx(
        then_pat,
        PaPattern::Case {
            id: 0x8000_0000
                | (case_decl.0 & 0x3FFF_FFFF) ^ (span.start.wrapping_mul(31) & 0x3FFF_FFFF),
            is_predicate: true,
            payload_ty: None,
            payload: Box::new(PaPattern::Wild),
        },
    )))
}

fn unwrap_enum_scrutinee(
    pool: &semantic_pool::SemanticPool,
    mut scrutinee: TermId,
) -> Option<(DeclId, SmallVec<[TermId; 4]>, bool)> {
    while let TermData::Computation { result, .. } = pool.view(scrutinee) {
        scrutinee = result;
    }
    match pool.view(scrutinee) {
        TermData::Nominal { decl, args } => Some((decl, args.into_iter().collect(), false)),
        TermData::Pointer(inner) => match pool.view(inner) {
            TermData::Nominal { decl, args } => Some((decl, args.into_iter().collect(), true)),
            _ => None,
        },
        _ => None,
    }
}

fn strip_enum_prefix<'a>(fcu: &fcu::Fcu, decl: DeclId, vname: &'a str) -> &'a str {
    if let Some(meta) = fcu.decls.meta(decl) {
        let ename = fcu.pool.sym_str(meta.name);
        if let Some(rest) = vname.strip_prefix(ename)
            && let Some(rest) = rest.strip_prefix('.')
        {
            return rest;
        }
    }
    vname
}

fn resolve_enum_variant(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    scrutinee: TermId,
    vname: &str,
) -> (Option<DeclId>, Option<u32>) {
    let Some((decl, _args, _is_ptr)) = unwrap_enum_scrutinee(elab.pool(), scrutinee) else {
        return (None, None);
    };
    let Ok(hdr) = elab.pt.ensure_nominal_header(decl, exec).copied() else {
        return (None, None);
    };
    if !matches!(hdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum) {
        return (None, None);
    }
    let eff_name = strip_enum_prefix(elab.pt.fcu, decl, vname);
    let variants = decode_nominal_variants(elab.pool(), hdr.variants);
    for (idx, v) in variants.iter().enumerate() {
        let s = elab.pool().sym_str(v.name);
        if s == vname || s == eff_name {
            return (Some(decl), Some(idx as u32));
        }
    }
    (Some(decl), None)
}

fn resolve_enum_variant_with_fields(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    scrutinee: TermId,
    vname: &str,
) -> (
    Option<DeclId>,
    Option<u32>,
    Option<VariantShape>,
    SmallVec<[TermId; 4]>,
) {
    let Some((decl, args, is_ptr)) = unwrap_enum_scrutinee(elab.pool(), scrutinee) else {
        return (None, None, None, SmallVec::new());
    };
    let Ok(hdr) = elab.pt.ensure_nominal_header(decl, exec).copied() else {
        return (None, None, None, SmallVec::new());
    };
    if !matches!(hdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum) {
        return (None, None, None, SmallVec::new());
    }
    let eff_name = strip_enum_prefix(elab.pt.fcu, decl, vname);
    let is_pattern_enum = elab.pt.fcu.pattern_enums.read().contains_key(&decl);
    let variants = decode_nominal_variants(elab.pool(), hdr.variants);
    for (idx, v) in variants.iter().enumerate() {
        let s = elab.pool().sym_str(v.name);
        if s == vname || s == eff_name {
            let mut tys = SmallVec::with_capacity(v.fields.len());
            for f in &v.fields {
                let mut ft = if args.is_empty() {
                    f.ty
                } else {
                    semantic_pool::subst_term(elab.pool(), elab.tid(), f.ty, 0, &args)
                };
                if is_ptr && !is_pattern_enum {
                    ft = elab
                        .pool()
                        .intern_term(elab.tid(), &semantic_pool::TermKey::Pointer(ft));
                }
                tys.push(ft);
            }
            return (Some(decl), Some(idx as u32), Some(v.shape), tys);
        }
    }
    (Some(decl), None, None, SmallVec::new())
}

fn resolve_enum_variant_named_fields(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    scrutinee: TermId,
    vname: &str,
) -> (Option<DeclId>, Option<u32>, Vec<(String, TermId)>) {
    let Some((decl, args, is_ptr)) = unwrap_enum_scrutinee(elab.pool(), scrutinee) else {
        return (None, None, Vec::new());
    };
    let Ok(hdr) = elab.pt.ensure_nominal_header(decl, exec).copied() else {
        return (None, None, Vec::new());
    };
    if !matches!(hdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum) {
        return (None, None, Vec::new());
    }
    let eff_name = strip_enum_prefix(elab.pt.fcu, decl, vname);
    let is_pattern_enum = elab.pt.fcu.pattern_enums.read().contains_key(&decl);
    let variants = decode_nominal_variants(elab.pool(), hdr.variants);
    for (idx, v) in variants.iter().enumerate() {
        let s = elab.pool().sym_str(v.name);
        if s == vname || s == eff_name {
            let mut ordered = Vec::with_capacity(v.fields.len());
            for f in &v.fields {
                let fname = elab.pool().sym_str(f.name).to_string();
                let mut ft = if args.is_empty() {
                    f.ty
                } else {
                    semantic_pool::subst_term(elab.pool(), elab.tid(), f.ty, 0, &args)
                };
                if is_ptr && !is_pattern_enum {
                    ft = elab
                        .pool()
                        .intern_term(elab.tid(), &semantic_pool::TermKey::Pointer(ft));
                }
                ordered.push((fname, ft));
            }
            return (Some(decl), Some(idx as u32), ordered);
        }
    }
    (Some(decl), None, Vec::new())
}

/// Enforce struct/union pattern access rules (DR-0020 Option A, issues 0342, 0273, 0247):
/// - Reading any field of a `union` in a pattern requires an `unsafe` block or function (`E2272`).
/// - Every explicitly written field must be visible at the pattern site (`E2271`).
/// - For owning by-value struct destructuring (not under `as whole` / `not` and not `*S`):
///   all physical fields (including omitted ones) must be visible (`E2271`), and `Linear`
///   structs must list every field explicitly without `...` or silent omission (`E7409`).
#[allow(clippy::too_many_arguments)]
fn check_struct_pattern_access(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    sdecl: DeclId,
    scrutinee_ty: TypeRef,
    ordered_fields: &[(String, TermId)],
    fields: &[crate::hir_repr::OwnedFieldPat],
    has_rest: bool,
    pat_span: SourceSpan,
) -> ElabResult<()> {
    if elab.undo.in_speculative_probe() {
        return Ok(());
    }
    for fp in fields {
        if let Some(pos) = ordered_fields.iter().position(|(n, _)| n == &fp.name) {
            crate::exprs::check_union_access(elab, sdecl, Some(&fp.name), fp.span)?;
            crate::exprs::check_struct_field_visibility(exec, elab, sdecl, pos, &fp.name, fp.span)?;
        }
    }
    let is_observational = elab.pattern_whole_binding_depth > 0
        || matches!(elab.pool().view(scrutinee_ty.core), TermData::Pointer(_));
    if is_observational {
        return Ok(());
    }
    for (pos, (fname, _)) in ordered_fields.iter().enumerate() {
        if !fields.iter().any(|fp| fp.name == *fname) {
            crate::exprs::check_struct_field_visibility(exec, elab, sdecl, pos, fname, pat_span)?;
        }
    }
    elab.pt
        .ensure_protocol_impl_headers_for_term(scrutinee_ty.core, exec);
    let is_linear = crate::sigs::is_type_linear(elab.pt.fcu, scrutinee_ty.core, 0)
        || elab.pt.fcu.protocols.linear_trait.is_some_and(|lt| {
            !elab
                .local_impl_overlay
                .candidates(lt, fcu::TypeHeadKey::nominal(sdecl))
                .is_empty()
        });
    if is_linear {
        let sname = elab
            .pt
            .fcu
            .decls
            .meta(sdecl)
            .map(|m| elab.pool().sym_str(m.name).to_string())
            .unwrap_or_else(|| elab.format_type_ref(scrutinee_ty));
        if has_rest {
            let diag = elab.emit_error(
                pat_span,
                Some(7409),
                format!(
                    "cannot use `...` to destructure `Linear` struct `{sname}`; all fields must be explicitly listed"
                ),
            );
            return Err(ElabError::Failed(diag));
        }
        if let Some((missing, _)) = ordered_fields
            .iter()
            .find(|(fname, _)| !fields.iter().any(|fp| fp.name == *fname))
        {
            let diag = elab.emit_error(
                pat_span,
                Some(7409),
                format!(
                    "cannot omit field `{missing}` when destructuring `Linear` struct `{sname}`; all fields must be explicitly listed"
                ),
            );
            return Err(ElabError::Failed(diag));
        }
    }
    Ok(())
}

/// Enforce `E2211` when pattern-destructuring through `*PackedStruct` (`^attrs.packed.byte`
/// or `^attrs.packed.bit`), preventing aligned `*Field` pointers to misaligned byte-packed
/// fields or invalid LLVM GEP on bit-packed integer storage.
fn check_packed_ptr_struct_pattern(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    scrutinee_core: TermId,
    nom_decl: Option<DeclId>,
    fields: &[crate::hir_repr::OwnedFieldPat],
    pat_span: SourceSpan,
) -> ElabResult<()> {
    if elab.undo.in_speculative_probe() {
        return Ok(());
    }
    if !matches!(elab.pool().view(scrutinee_core), TermData::Pointer(_)) {
        return Ok(());
    }
    let Some(sdecl) = nom_decl else {
        return Ok(());
    };
    let Ok(hdr) = elab.pt.ensure_nominal_header(sdecl, exec).copied() else {
        return Ok(());
    };
    if hdr.packed_mode == semantic_pool::PackedMode::None as u8 {
        return Ok(());
    }
    if hdr.packed_mode == semantic_pool::PackedMode::Bit as u8 {
        let diag = elab.emit_error(
            pat_span,
            Some(2211),
            "cannot take an aligned pointer to a field of a packed struct",
        );
        return Err(ElabError::Failed(diag));
    }
    for fp in fields {
        if !matches!(file.pat(fp.pat).kind, OwnedPatternKind::Wild) {
            let diag = elab.emit_error(
                fp.span,
                Some(2211),
                "cannot take an aligned pointer to a field of a packed struct",
            );
            return Err(ElabError::Failed(diag));
        }
    }
    Ok(())
}

/// Enforce `E2263` when pattern-destructuring binds a plain pointer (`*T`) to a
/// `^attrs.mem.volatile` field or field of a `^attrs.mem.volatile` struct whose field type
/// is not itself `^attrs.mem.volatile` outside an `unsafe` block or function (DR-0015).
fn check_volatile_ptr_struct_pattern(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    scrutinee_core: TermId,
    nom_decl: Option<DeclId>,
    fields: &[crate::hir_repr::OwnedFieldPat],
) -> ElabResult<()> {
    if elab.undo.in_speculative_probe() || crate::exprs::is_in_unsafe_or_exempt(elab) {
        return Ok(());
    }
    let is_ptr = matches!(elab.pool().view(scrutinee_core), TermData::Pointer(_));
    let Some(sdecl) = nom_decl else {
        return Ok(());
    };
    let Ok(hdr) = elab.pt.ensure_nominal_header(sdecl, exec).copied() else {
        return Ok(());
    };
    let struct_volatile = elab.pt.fcu.decls.is_nominal_volatile(sdecl);
    let inner_core = match elab.pool().view(scrutinee_core) {
        TermData::Pointer(inner) => inner,
        _ => scrutinee_core,
    };
    let type_args: SmallVec<[TermId; 4]> = match elab.pool().view(inner_core) {
        TermData::Nominal { args, .. } => args,
        _ => SmallVec::new(),
    };
    let decl_fields = comptime_vm::decode_nominal_fields(elab.pool(), hdr.fields);
    for fp in fields {
        let takes_plain_ptr = if is_ptr {
            !matches!(
                file.pat(fp.pat).kind,
                OwnedPatternKind::Wild | OwnedPatternKind::Ref(_)
            )
        } else {
            matches!(
                file.pat(fp.pat).kind,
                OwnedPatternKind::Binding { by_ref: true, .. }
            )
        };
        if !takes_plain_ptr {
            continue;
        }
        let field_sym = elab.intern_sym(&fp.name);
        let Some((fi, df)) = decl_fields
            .iter()
            .enumerate()
            .find(|(_, f)| f.name == field_sym)
        else {
            continue;
        };
        let field_volatile = struct_volatile
            || elab
                .pt
                .fcu
                .decls
                .is_field_volatile(elab.pool(), sdecl, fi as u32);
        if !field_volatile {
            continue;
        }
        let fty = if type_args.is_empty() {
            df.ty
        } else {
            semantic_pool::subst_term(elab.pool(), elab.tid(), df.ty, 0, &type_args)
        };
        if !crate::exprs::is_type_self_volatile(exec, elab, fty) {
            let diag = elab.emit_error(
                fp.span,
                Some(2263),
                format!(
                    "cannot take a plain pointer to volatile field `{}` in pattern outside an `unsafe` block or function",
                    fp.name
                ),
            );
            return Err(ElabError::Failed(diag));
        }
    }
    Ok(())
}

fn resolve_struct_or_variant_fields(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    scrutinee: TermId,
    vname: &str,
) -> (bool, Option<DeclId>, Option<u32>, Vec<(String, TermId)>) {
    let (eff_scrutinee, is_ptr) = match elab.pool().view(scrutinee) {
        TermData::Pointer(inner) => (inner, true),
        _ => (scrutinee, false),
    };
    let (decl, args) = match elab.pool().view(eff_scrutinee) {
        TermData::Nominal { decl, args } => (decl, args),
        TermData::Record(rec_fields) => {
            let mut ordered = Vec::with_capacity(rec_fields.len());
            for (fname_sym, fty) in rec_fields {
                let ft = if is_ptr {
                    elab.pool()
                        .intern_term(elab.tid(), &semantic_pool::TermKey::Pointer(fty))
                } else {
                    fty
                };
                ordered.push((elab.pool().sym_str(fname_sym).to_string(), ft));
            }
            return (false, None, None, ordered);
        }
        _ => return (false, None, None, Vec::new()),
    };
    let Ok(hdr) = elab.pt.ensure_nominal_header(decl, exec).copied() else {
        return (false, Some(decl), None, Vec::new());
    };
    if matches!(hdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum) {
        let (d, idx_opt, ordered) = resolve_enum_variant_named_fields(exec, elab, scrutinee, vname);
        return (true, d, idx_opt, ordered);
    }
    let fields = comptime_vm::decode_nominal_fields(elab.pool(), hdr.fields);
    let mut ordered = Vec::with_capacity(fields.len());
    for f in &fields {
        let fname = elab.pool().sym_str(f.name).to_string();
        let mut ft = if args.is_empty() {
            f.ty
        } else {
            semantic_pool::subst_term(elab.pool(), elab.tid(), f.ty, 0, &args)
        };
        if is_ptr {
            ft = elab
                .pool()
                .intern_term(elab.tid(), &semantic_pool::TermKey::Pointer(ft));
        }
        ordered.push((fname, ft));
    }
    (false, Some(decl), None, ordered)
}

fn extract_pat_head_name(file: &OwnedFileHir, pat_id: OwnedPatId) -> String {
    if pat_id.is_none() {
        return String::new();
    }
    match &file.pat(pat_id).kind {
        OwnedPatternKind::Projection(base, name) => {
            let prefix = extract_pat_head_name(file, *base);
            if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}.{name}")
            }
        }
        OwnedPatternKind::Binding { name, .. } => name.clone(),
        OwnedPatternKind::Const(e) => extract_expr_head_name(file, *e),
        _ => String::new(),
    }
}

fn extract_expr_head_name(file: &OwnedFileHir, expr_id: crate::hir_repr::OwnedExprId) -> String {
    match &file.expr(expr_id).kind {
        OwnedExprKind::Lit(OwnedLit::Symbol(s)) | OwnedExprKind::UnresolvedIdent(s) => s.clone(),
        OwnedExprKind::Projection(base, n) => {
            let prefix = extract_expr_head_name(file, *base);
            if prefix.is_empty() {
                n.clone()
            } else {
                format!("{prefix}.{n}")
            }
        }
        _ => String::new(),
    }
}

pub(crate) fn parse_uint_pattern_literal(raw: &str) -> Option<u128> {
    let mut digits = raw;
    for suf in [
        "usize", "isize", "u128", "i128", "u64", "i64", "u32", "i32", "u16", "i16", "u8", "i8",
    ] {
        if let Some(prefix) = raw.strip_suffix(suf) {
            if !prefix.is_empty() {
                digits = prefix;
                break;
            }
        }
    }
    let clean = digits.replace('_', "");
    if let Some(hex) = clean
        .strip_prefix("0x")
        .or_else(|| clean.strip_prefix("0X"))
    {
        u128::from_str_radix(hex, 16).ok()
    } else if let Some(bin) = clean
        .strip_prefix("0b")
        .or_else(|| clean.strip_prefix("0B"))
    {
        u128::from_str_radix(bin, 2).ok()
    } else if let Some(oct) = clean
        .strip_prefix("0o")
        .or_else(|| clean.strip_prefix("0O"))
    {
        u128::from_str_radix(oct, 8).ok()
    } else {
        clean.parse::<u128>().ok()
    }
}

pub(crate) fn parse_float_pattern_literal(raw: &str) -> Option<f64> {
    let mut digits = raw;
    for suf in ["bf16", "f16", "f32", "f64"] {
        if let Some(prefix) = raw.strip_suffix(suf) {
            if !prefix.is_empty() {
                digits = prefix;
                break;
            }
        }
    }
    digits.replace('_', "").parse::<f64>().ok()
}

pub(crate) fn parse_int_pattern_literal(raw: &str) -> Option<i128> {
    parse_uint_pattern_literal(raw).and_then(|v| i128::try_from(v).ok())
}

// ============================================================================
// Pattern Protocol Traits (List / ListEndless / Range / Concat / Map / Struct / Type)
// ============================================================================

fn in_comptime_pattern_ctx(elab: &UnitElab<'_, '_, '_>) -> bool {
    elab.modal
        .contains(crate::undo::UnitModalFlags::IN_COMPTIME)
        || matches!(
            elab.body.header.phase(),
            Some(body_ir::FunctionPhase::Comptime | body_ir::FunctionPhase::NormalForm)
        )
}

fn find_impl_method(
    elab: &UnitElab<'_, '_, '_>,
    impl_hdr: &fcu::ImplHeaderData,
    method_name: &str,
) -> Option<DeclId> {
    let sym = elab.intern_sym(method_name);
    fcu_tyres::decode_decl_slice(elab.pool(), impl_hdr.methods)
        .into_iter()
        .find(|&m| {
            elab.pt
                .fcu
                .decls
                .meta(m)
                .is_some_and(|meta| meta.name == sym)
        })
}

fn find_protocol_impl(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    trait_decl: DeclId,
    target_ty: TermId,
    want_comptime: bool,
    required_method: &str,
) -> Option<(DeclId, fcu::ImplHeaderData, SmallVec<[TermId; 8]>, DeclId)> {
    if target_ty == TermId::ANY_TYPE
        || matches!(
            elab.pool().view(target_ty),
            TermData::Bound { .. } | TermData::Rigid { .. }
        )
    {
        return None;
    }
    let subj_core = match elab.pool().view(target_ty) {
        TermData::Pointer(inner) => inner,
        _ => target_ty,
    };
    let head = elab
        .pt
        .fcu
        .canonicalize_type_head(fcu_tyres::type_head_key_of_term(elab.pool(), subj_core));
    let mut cands = elab.pt.fcu.impl_index.lookup_bucket(trait_decl, head);
    for b in elab.pt.fcu.impl_index.lookup_blankets(trait_decl) {
        if !cands.contains(&b) {
            cands.push(b);
        }
    }
    let mut fallback: Option<(DeclId, fcu::ImplHeaderData, SmallVec<[TermId; 8]>, DeclId)> = None;
    for impl_decl in cands {
        if elab.pt.fcu.decls.is_negative_impl(impl_decl) {
            continue;
        }
        let Ok(hdr) = elab.pt.ensure_impl_header(impl_decl, exec).copied() else {
            continue;
        };
        let phase_ok = if want_comptime {
            matches!(hdr.phase, fcu::ImplPhase::Comptime | fcu::ImplPhase::Both)
        } else {
            matches!(hdr.phase, fcu::ImplPhase::Runtime | fcu::ImplPhase::Both)
        };
        let mut matched: SmallVec<[TermId; 8]> = SmallVec::new();
        let subj_ok = hdr.subject == subj_core
            || crate::sigs::match_impl_subject_pattern_sigs(
                elab.pt.fcu,
                elab.tid(),
                hdr.subject,
                subj_core,
                &mut matched,
            );
        if !subj_ok {
            continue;
        }
        let Some(m_decl) = find_impl_method(elab, &hdr, required_method) else {
            continue;
        };
        if phase_ok {
            return Some((impl_decl, hdr, matched, m_decl));
        }
        if fallback.is_none() {
            fallback = Some((impl_decl, hdr, matched, m_decl));
        }
    }
    fallback
}

fn has_marker_trait_impl(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    marker_trait: Option<DeclId>,
    target_ty: TermId,
) -> bool {
    let Some(tr) = marker_trait else {
        return false;
    };
    let subj_core = match elab.pool().view(target_ty) {
        TermData::Pointer(inner) => inner,
        _ => target_ty,
    };
    let head = elab
        .pt
        .fcu
        .canonicalize_type_head(fcu_tyres::type_head_key_of_term(elab.pool(), subj_core));
    let mut cands = elab.pt.fcu.impl_index.lookup_bucket(tr, head);
    cands.extend(elab.pt.fcu.impl_index.lookup_blankets(tr));
    for impl_decl in cands {
        if elab.pt.fcu.decls.is_negative_impl(impl_decl) {
            continue;
        }
        let Ok(hdr) = elab.pt.ensure_impl_header(impl_decl, exec).copied() else {
            continue;
        };
        let mut matched: SmallVec<[TermId; 8]> = SmallVec::new();
        if hdr.subject == subj_core
            || crate::sigs::match_impl_subject_pattern_sigs(
                elab.pt.fcu,
                elab.tid(),
                hdr.subject,
                subj_core,
                &mut matched,
            )
        {
            return true;
        }
    }
    false
}

fn resolve_impl_assoc_type(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    impl_hdr: &fcu::ImplHeaderData,
    matched_args: &[TermId],
    scrutinee_ty: TypeRef,
    primary_name: &str,
    fallback_name: Option<&str>,
    default_ty: TermId,
) -> TermId {
    let assoc_decls = fcu_tyres::decode_decl_slice(elab.pool(), impl_hdr.assoc_recipes);
    let names = [Some(primary_name), fallback_name];
    for name_opt in names {
        let Some(name) = name_opt else { continue };
        let sym = elab.intern_sym(name);
        for &ad in &assoc_decls {
            if elab.pt.fcu.decls.meta(ad).is_some_and(|m| m.name == sym) {
                if let Ok(recipe) = elab.pt.ensure_trait_assoc(ad, exec) {
                    if let Some(mut eq) = recipe.equation_term.get() {
                        if !matched_args.is_empty() {
                            eq = semantic_pool::subst_term(
                                elab.pool(),
                                elab.tid(),
                                eq,
                                0,
                                matched_args,
                            );
                        }
                        if eq != TermId::ANY_TYPE {
                            return eq;
                        }
                    }
                }
            }
        }
    }
    let subj_core = match elab.pool().view(scrutinee_ty.core) {
        TermData::Pointer(inner) => inner,
        _ => scrutinee_ty.core,
    };
    if default_ty == TermId::ANY_TYPE {
        subj_core
    } else {
        default_ty
    }
}

fn build_pattern_recv(
    elab: &mut UnitElab<'_, '_, '_>,
    s_loc: body_ir::LocalIdx,
    scrutinee_ty: TypeRef,
    is_value_self: bool,
    span: SourceRange,
) -> (body_ir::ExprId, TypeRef) {
    let loc_e = elab.body.emit_local(s_loc, scrutinee_ty, span);
    if is_value_self {
        (loc_e, scrutinee_ty)
    } else if matches!(elab.pool().view(scrutinee_ty.core), TermData::Pointer(_)) {
        (loc_e, scrutinee_ty)
    } else {
        let ptr_core = elab.pool().intern_term(
            elab.tid(),
            &semantic_pool::TermKey::Pointer(scrutinee_ty.core),
        );
        let ptr_ty = TypeRef::new(ptr_core, scrutinee_ty.env);
        let addr_e = elab.body.emit_address_of(loc_e, ptr_ty, span);
        (addr_e, ptr_ty)
    }
}

#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_arguments)]
fn eval_pattern_view_field_type(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    impl_decl: DeclId,
    impl_hdr: &fcu::ImplHeaderData,
    matched_args: &[TermId],
    scrutinee_ty: TypeRef,
    field_sym: fcu::SymId,
    is_comptime: bool,
) -> ElabResult<Option<TermId>> {
    let (primary, fallback) = if is_comptime {
        ("FieldTypeComptime", "FieldType")
    } else {
        ("FieldType", "FieldTypeComptime")
    };
    eval_pattern_view_symbol_type_fn(
        exec,
        elab,
        impl_decl,
        impl_hdr,
        matched_args,
        scrutinee_ty,
        field_sym,
        primary,
        fallback,
    )
}

#[allow(clippy::too_many_arguments)]
fn eval_pattern_view_symbol_type_fn(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    impl_decl: DeclId,
    impl_hdr: &fcu::ImplHeaderData,
    matched_args: &[TermId],
    scrutinee_ty: TypeRef,
    field_sym: fcu::SymId,
    primary_assoc: &str,
    fallback_assoc: &str,
) -> ElabResult<Option<TermId>> {
    let assoc_decls = fcu_tyres::decode_decl_slice(elab.pool(), impl_hdr.assoc_recipes);
    let target_names: [&str; 2] = [primary_assoc, fallback_assoc];
    let mut found_assoc: Option<DeclId> = None;
    'outer: for name in target_names {
        let sym = elab.intern_sym(name);
        for &ad in &assoc_decls {
            if elab.pt.fcu.decls.meta(ad).is_some_and(|m| m.name == sym) {
                found_assoc = Some(ad);
                break 'outer;
            }
        }
    }
    let Some(assoc_decl) = found_assoc else {
        return Ok(None);
    };
    let Some((a_file, a_item)) = exec.load_decl_hir(elab.pt.fcu, assoc_decl) else {
        return Ok(None);
    };
    let crate::hir_repr::OwnedItemKind::Associated(assoc_def) = &a_item.kind else {
        return Ok(None);
    };
    let Some(def_e) = assoc_def.default else {
        return Ok(None);
    };

    let subj_core = match elab.pool().view(scrutinee_ty.core) {
        TermData::Pointer(inner) => inner,
        _ => scrutinee_ty.core,
    };
    let mut impl_scope = crate::sigs::TypeEvalScope::new();
    impl_scope.self_ty = Some(subj_core);
    let tparams = fcu_tyres::decode_param_decls(elab.pool(), impl_hdr.type_params);
    if let Some((_, pitem)) = exec.load_decl_hir(elab.pt.fcu, impl_decl) {
        if let crate::hir_repr::OwnedItemKind::Impl(imp_def) = &pitem.kind {
            for (idx, cp) in imp_def.clause_params.iter().enumerate() {
                let pd = tparams
                    .get(idx)
                    .copied()
                    .unwrap_or(fcu_tyres::ParamDecl::ty());
                if let Some(&arg_t) = matched_args.get(idx) {
                    impl_scope
                        .params
                        .push((cp.name.clone(), cp.def_id, arg_t, pd.domain, pd.sort));
                }
            }
        }
    }

    let field_val_term = elab
        .pool()
        .intern_term(elab.tid(), &semantic_pool::TermKey::ValSymbol(field_sym));

    // Case A: `assoc FieldType = fn_name<Args...>` or `fn_name`
    let fn_ref_and_args: Option<(DeclId, SmallVec<[TermId; 4]>)> = match &a_file.expr(def_e).kind {
        OwnedExprKind::ResolvedDef { def_id, .. } => a_file
            .resolve_def(def_id.0, def_id.1)
            .map(|d| (d, SmallVec::new())),
        OwnedExprKind::Path { segments, res } => {
            let mut fn_args: SmallVec<[TermId; 4]> = SmallVec::new();
            for seg in segments {
                for a in &seg.args {
                    if let crate::hir_repr::OwnedArg::Positional(ae)
                    | crate::hir_repr::OwnedArg::Named(_, ae)
                    | crate::hir_repr::OwnedArg::Property(_, ae) = a
                    {
                        if let Ok(t) =
                            crate::sigs::eval_type_expr(exec, elab.pt, &a_file, *ae, &impl_scope)
                        {
                            fn_args.push(t);
                        }
                    }
                }
            }
            res.and_then(|(p, i)| a_file.resolve_def(p, i))
                .or_else(|| crate::sigs::resolve_path_in_fcu(elab.pt, &a_file, segments))
                .map(|d| (d, fn_args))
        }
        OwnedExprKind::NFApplication(head, args) => {
            let mut fn_args: SmallVec<[TermId; 4]> = SmallVec::new();
            for a in args {
                if let crate::hir_repr::OwnedArg::Positional(ae)
                | crate::hir_repr::OwnedArg::Named(_, ae)
                | crate::hir_repr::OwnedArg::Property(_, ae) = a
                {
                    if let Ok(t) =
                        crate::sigs::eval_type_expr(exec, elab.pt, &a_file, *ae, &impl_scope)
                    {
                        fn_args.push(t);
                    }
                }
            }
            crate::sigs::resolve_expr_to_decl(elab.pt, &a_file, *head).map(|d| (d, fn_args))
        }
        _ => None,
    };

    if let Some((fn_decl, fn_type_args)) = fn_ref_and_args {
        let body_opt = if fn_type_args.is_empty() {
            elab.pt
                .ensure_fn_body(fn_decl, exec)
                .ok()
                .and_then(|h| elab.pt.fcu.body_store.get(h))
        } else {
            exec.elaborate_specialized_fn_body(elab.pt, fn_decl, &fn_type_args, false)
                .ok()
                .flatten()
        };
        if let Some(fn_body) = body_opt {
            let mut vm_diags = Vec::new();
            let mut host =
                comptime_vm::FcuComptimeHost::with_services(elab.pt, exec, &exec.comptime_services);
            let mut vm = comptime_vm::ComptimeVm::new(
                &mut host,
                elab.unit,
                comptime_vm::VmBudget::default(),
                &mut elab.staged_synth,
                &mut vm_diags,
            );
            if let Ok(res_term) =
                vm.eval_body(&fn_body, &[comptime_vm::VmVal::term(field_val_term)])
            {
                return Ok(Some(res_term));
            }
        }
    }

    // Case B: `assoc FieldType = |field: Symbol| -> Type { ... }`
    if let OwnedExprKind::Closure { params, body, .. } = &a_file.expr(def_e).kind {
        if let Some(simple) = crate::sigs::eval_assoc_type_closure_app(
            exec,
            elab.pt,
            assoc_decl,
            &[field_val_term],
            Some(subj_core),
        )? {
            return Ok(Some(simple));
        }
        // Full comptime evaluation of arbitrary closure body (`field match { .x => i32, _ => NoReturn }`).
        let body_hir = a_file.body(*body);
        let owner_id = body_ir::AnalUnitId(elab.unit.pack_u64());
        let span = UnitElab::to_range(a_item.span);
        let mut c_builder = body_ir::BodyIrBuilder::new(
            owner_id,
            assoc_decl,
            body_ir::FunctionPhase::Comptime,
            body_ir::SafetyLevel::Safe,
            body_ir::ContractBoundary::Private,
            span,
        );
        let mut c_locals = crate::locals::LocalTable::new();
        let sym_ty = TypeRef::from_closed(TermId::SYMBOL);
        for (idx, cp) in params.iter().enumerate() {
            let pname = match &a_file.pat(cp.pat).kind {
                OwnedPatternKind::Binding { name, .. } => name.as_str(),
                _ => "_",
            };
            let psym = elab.intern_sym(pname);
            let p_hir_local = body_hir
                .params
                .get(idx)
                .map_or(cp.local_id, |bp| bp.local_id);
            let b_idx = c_builder.push_param(sym_ty, OptSymId::some(psym), false);
            let t_idx = c_locals.push_slot(crate::locals::LocalSlot::new(
                sym_ty,
                LocalSlotFlags::PARAM | LocalSlotFlags::IMMUTABLE,
                p_hir_local,
                OptSymId::some(psym),
            ));
            debug_assert_eq!(b_idx, t_idx);
        }
        let prev_modal = elab.modal;
        let prev_exp = elab.expected_return_ty;
        let prev_ct = elab.in_comptime_block;
        let prev_clause_len = elab.clause_scope.len();
        for (name, did, term, dom, _) in &impl_scope.params {
            let s = elab.intern_sym(name);
            elab.clause_scope.push((s, *did, *term, *dom));
        }
        elab.modal |= crate::undo::UnitModalFlags::IN_COMPTIME;
        elab.in_comptime_block = true;
        elab.expected_return_ty = Some(TypeRef::from_closed(TermId::TYPE));
        std::mem::swap(&mut elab.body, &mut c_builder);
        std::mem::swap(&mut elab.locals, &mut c_locals);
        let c_res = elaborate_expr(
            exec,
            elab,
            &a_file,
            body_hir.value,
            Some(TypeRef::from_closed(TermId::TYPE)),
        );
        std::mem::swap(&mut elab.locals, &mut c_locals);
        std::mem::swap(&mut elab.body, &mut c_builder);
        elab.clause_scope.truncate(prev_clause_len);
        elab.expected_return_ty = prev_exp;
        elab.in_comptime_block = prev_ct;
        elab.modal = prev_modal;
        if let Ok((root_e, _)) = c_res {
            let fn_body = std::sync::Arc::new(c_builder.finish(root_e));
            let mut vm_diags = Vec::new();
            let mut host =
                comptime_vm::FcuComptimeHost::with_services(elab.pt, exec, &exec.comptime_services);
            let mut vm = comptime_vm::ComptimeVm::new(
                &mut host,
                elab.unit,
                comptime_vm::VmBudget::default(),
                &mut elab.staged_synth,
                &mut vm_diags,
            );
            if let Ok(res_term) =
                vm.eval_body(&fn_body, &[comptime_vm::VmVal::term(field_val_term)])
            {
                return Ok(Some(res_term));
            }
        }
    }

    Ok(None)
}

#[allow(clippy::too_many_arguments)]
fn try_elaborate_list_pattern_view(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    pat_id: OwnedPatId,
    scrutinee_ty: TypeRef,
    elems: &[OwnedPatId],
    rest: Option<OwnedPatId>,
    mutable: bool,
    pat_span: SourceSpan,
    span: SourceRange,
) -> ElabResult<Option<ElabPattern>> {
    if scrutinee_ty.core == TermId::ANY_TYPE {
        return Ok(None);
    }
    let in_ct = in_comptime_pattern_ctx(elab);

    // 1. Check finite `ListPatternView` (or comptime `ComptimeListPatternView` for `meta.List<T>`).
    let mut finite_match: Option<(
        fcu::ImplHeaderData,
        SmallVec<[TermId; 8]>,
        DeclId,
        DeclId,
        Option<DeclId>,
        bool,
        bool,
    )> = None;

    if let Some(lp_trait) = elab.pt.fcu.protocols.list_pattern_trait {
        let (len_name, elem_name, rest_name) = if in_ct {
            (
                "list_pattern_view_get_len_comptime",
                "list_pattern_view_get_element_comptime",
                "list_pattern_view_rest_comptime",
            )
        } else {
            (
                "list_pattern_view_get_len",
                "list_pattern_view_get_element",
                "list_pattern_view_rest",
            )
        };
        if let Some((_imp_d, hdr, matched, len_m)) =
            find_protocol_impl(exec, elab, lp_trait, scrutinee_ty.core, in_ct, len_name)
        {
            if let Some(elem_m) = find_impl_method(elab, &hdr, elem_name) {
                let rest_m = find_impl_method(elab, &hdr, rest_name);
                let is_stable = has_marker_trait_impl(
                    exec,
                    elab,
                    elab.pt.fcu.protocols.stable_list_pattern_trait,
                    scrutinee_ty.core,
                );
                finite_match = Some((hdr, matched, len_m, elem_m, rest_m, in_ct, is_stable));
            }
        }
    }

    // Comptime fallback: `meta.ComptimeListPatternView` (e.g. `meta.List<T>`) uses value-self
    // `list_pattern_view_get_len` / `list_pattern_view_get_element` / `list_pattern_view_rest`.
    if finite_match.is_none() && in_ct {
        let len_sym = elab.intern_sym("list_pattern_view_get_len");
        let target_inf = elab.inf.frozen(scrutinee_ty);
        if let Some(len_m) =
            crate::exprs::find_trait_method_for_receiver(exec, elab, target_inf, len_sym)
        {
            if let Some(imp_d) = elab.pt.fcu.decls.meta(len_m).and_then(|m| m.parent.get())
                && let Ok(hdr) = elab.pt.ensure_impl_header(imp_d, exec).copied()
            {
                let mut matched: SmallVec<[TermId; 8]> = SmallVec::new();
                let subj_core = match elab.pool().view(scrutinee_ty.core) {
                    TermData::Pointer(inner) => inner,
                    _ => scrutinee_ty.core,
                };
                let _ = crate::sigs::match_impl_subject_pattern_sigs(
                    elab.pt.fcu,
                    elab.tid(),
                    hdr.subject,
                    subj_core,
                    &mut matched,
                );
                if let Some(elem_m) = find_impl_method(elab, &hdr, "list_pattern_view_get_element")
                {
                    let rest_m = find_impl_method(elab, &hdr, "list_pattern_view_rest");
                    finite_match = Some((hdr, matched, len_m, elem_m, rest_m, true, true));
                }
            }
        }
    }

    // 2. Otherwise check `ListPatternViewEndless`.
    let mut endless_match: Option<(
        fcu::ImplHeaderData,
        SmallVec<[TermId; 8]>,
        DeclId,
        Option<DeclId>,
        bool,
        bool,
    )> = None;
    if finite_match.is_none()
        && let Some(endless_trait) = elab.pt.fcu.protocols.list_pattern_endless_trait
    {
        let (elem_name, rest_name) = if in_ct {
            (
                "list_pattern_view_get_element_comptime",
                "list_pattern_view_rest_comptime",
            )
        } else {
            ("list_pattern_view_get_element", "list_pattern_view_rest")
        };
        if let Some((_imp_d, hdr, matched, elem_m)) = find_protocol_impl(
            exec,
            elab,
            endless_trait,
            scrutinee_ty.core,
            in_ct,
            elem_name,
        ) {
            let rest_m = find_impl_method(elab, &hdr, rest_name);
            let is_stable = has_marker_trait_impl(
                exec,
                elab,
                elab.pt.fcu.protocols.stable_list_pattern_endless_trait,
                scrutinee_ty.core,
            );
            endless_match = Some((hdr, matched, elem_m, rest_m, in_ct, is_stable));
        }
    }

    if finite_match.is_none() && endless_match.is_none() {
        return Ok(None);
    }

    let (
        protocol_decl,
        hdr,
        matched,
        len_m_opt,
        elem_m,
        rest_m_opt,
        is_value_self,
        is_stable_marker,
    ) = if let Some((h, m, lm, em, rm, ivs, st)) = finite_match {
        (
            elab.pt
                .fcu
                .protocols
                .list_pattern_trait
                .unwrap_or(DeclId(0)),
            h,
            m,
            Some(lm),
            em,
            rm,
            ivs,
            st,
        )
    } else if let Some((h, m, em, rm, ivs, st)) = endless_match {
        if rest.is_none() {
            if !elab.undo.in_speculative_probe() {
                let ty_str = elab.format_type_ref(scrutinee_ty);
                let diag = elab.emit_error(
                        pat_span,
                        Some(2202),
                        format!(
                            "endless list pattern on `{ty_str}` (`ListPatternViewEndless`) requires a trailing `..._` or `...rest` pattern"
                        ),
                    );
                return Err(ElabError::Failed(diag));
            }
            return Err(ElabError::TransitiveFail);
        }
        (
            elab.pt
                .fcu
                .protocols
                .list_pattern_endless_trait
                .unwrap_or(DeclId(0)),
            h,
            m,
            None,
            em,
            rm,
            ivs,
            st,
        )
    } else {
        return Ok(None);
    };

    let uses_named_rest =
        rest.is_some_and(|rp| !matches!(file.pat(rp).kind, OwnedPatternKind::Wild));
    let len_is_pure = len_m_opt.map_or(true, |lm| is_decl_pure_for_pattern_view(exec, elab, lm));
    let elem_is_pure = is_decl_pure_for_pattern_view(exec, elab, elem_m);
    let rest_is_pure = rest_m_opt.map_or(false, |rm| is_decl_pure_for_pattern_view(exec, elab, rm));
    let obs_mode = if in_ct {
        Some(ListObservationMode::Comptime)
    } else if is_stable_marker {
        Some(ListObservationMode::StableProtocol)
    } else if len_is_pure && elem_is_pure && (!uses_named_rest || rest_is_pure) {
        Some(ListObservationMode::PureMethods)
    } else {
        None
    };

    let elem_ty_core = resolve_impl_assoc_type(
        exec,
        elab,
        &hdr,
        &matched,
        scrutinee_ty,
        if is_value_self {
            "ElementComptime"
        } else {
            "Element"
        },
        Some("Element"),
        TermId::ANY_TYPE,
    );
    let rest_ty_core = resolve_impl_assoc_type(
        exec,
        elab,
        &hdr,
        &matched,
        scrutinee_ty,
        if is_value_self {
            "RestComptime"
        } else {
            "Rest"
        },
        Some("Rest"),
        TermId::ANY_TYPE,
    );

    let s_loc = elab.alloc_local(
        scrutinee_ty,
        LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
        crate::locals::NO_HIR_LOCAL,
        OptSymId::NONE,
    );
    let wild = elab.body.pat_wild(span);
    let mut cur_pat = elab.body.pat_observe(s_loc, wild, span);

    let usize_ty = TypeRef::from_closed(TermId::USIZE);
    let bool_ty = TypeRef::from_closed(TermId::BOOL);
    let mut len_e_opt = None;
    if let Some(len_m) = len_m_opt {
        let recv = build_pattern_recv(elab, s_loc, scrutinee_ty, is_value_self, span);
        let (len_e, _) = crate::exprs::finish_decl_call_full(
            exec,
            elab,
            file,
            len_m,
            vec![recv],
            &matched,
            &[],
            &[],
            &[],
            &[],
            Some(usize_ty),
            None,
            pat_span,
        )?;
        len_e_opt = Some(len_e);
        let expected_len_e = elab.body.emit_lit_u64(elems.len() as u64, usize_ty, span);
        let cmp_op = if rest.is_some() {
            body_ir::IntegerOp::GreaterEqual
        } else {
            body_ir::IntegerOp::Equal
        };
        let cond_e = elab
            .body
            .emit_int_binary(cmp_op, len_e, expected_len_e, bool_ty, span);
        cur_pat = elab.body.pat_guard(cur_pat, cond_e, span);
    }

    if let Some(mode) = obs_mode {
        if let Some(coll) = elab.match_view_collector.as_mut() {
            let place = coll.cur_place();
            coll.record_list_view(CollectedListView {
                place: place.clone(),
                protocol: protocol_decl,
                mode,
                endless: len_m_opt.is_none(),
                by_value: is_value_self,
                size_type: TermId::USIZE,
                element_type: elem_ty_core,
                rest_type: if rest_ty_core != TermId::ANY_TYPE {
                    OptTermId::some(rest_ty_core)
                } else {
                    OptTermId::NONE
                },
                length_method: len_m_opt.map(OptDeclId::some).unwrap_or(OptDeclId::NONE),
                element_method: OptDeclId::some(elem_m),
                rest_method: rest_m_opt.map(OptDeclId::some).unwrap_or(OptDeclId::NONE),
                uses_named_rest,
                rest_is_pure,
            });
            if let Some(len_e) = len_e_opt {
                coll.record_view_call(CollectedViewCall {
                    place,
                    kind: view_call_kind::LIST_LEN,
                    flags: 0,
                    key: 0,
                    observe_local: s_loc,
                    call_expr: len_e,
                });
            }
        }
    }

    let mut pa_elems = Vec::with_capacity(elems.len());
    let mut all_exact = obs_mode.is_some();
    for (i, &ep) in elems.iter().enumerate() {
        let recv = build_pattern_recv(elab, s_loc, scrutinee_ty, is_value_self, span);
        let idx_e = elab.body.emit_lit_u64(i as u64, usize_ty, span);
        // pat_then runs only after the length guard established
        // i < elems.len() <= len. Scope that proof to this generated
        // finite runtime accessor, never to a user subpattern or guard.
        let prev = elab.modal;
        if len_e_opt.is_some() && !in_ct {
            elab.modal |= crate::undo::UnitModalFlags::IN_UNSAFE;
        }
        let access = crate::exprs::finish_decl_call_full(
            exec,
            elab,
            file,
            elem_m,
            vec![recv, (idx_e, usize_ty)],
            &matched,
            &[],
            &[],
            &[],
            &[],
            (elem_ty_core != TermId::ANY_TYPE)
                .then_some(TypeRef::new(elem_ty_core, scrutinee_ty.env)),
            None,
            pat_span,
        );
        elab.modal = prev;
        let (elem_e, elem_ret_ty) = access?;
        if obs_mode.is_some()
            && let Some(coll) = elab.match_view_collector.as_mut()
        {
            let place = coll.cur_place();
            coll.record_view_call(CollectedViewCall {
                place,
                kind: view_call_kind::LIST_ELEM,
                flags: 0,
                key: i as u32,
                observe_local: s_loc,
                call_expr: elem_e,
            });
        }
        let eff_elem_ty = if elem_ret_ty.core != TermId::ANY_TYPE {
            elem_ret_ty
        } else {
            TypeRef::new(elem_ty_core, scrutinee_ty.env)
        };
        let el = with_place_step(elab, PaPlaceStep::ListElem(i), |elab| {
            elaborate_pattern(exec, elab, file, ep, eff_elem_ty, mutable)
        })?;
        all_exact &= el.structural_exact;
        pa_elems.push(el.pa_pat);
        cur_pat = elab.body.pat_then(cur_pat, elem_e, el.pat_id, span);
    }

    let pa_rest = if let Some(rp) = rest {
        if matches!(file.pat(rp).kind, OwnedPatternKind::Wild) {
            Some(Box::new(PaPattern::Wild))
        } else if let Some(rest_m) = rest_m_opt {
            let recv = build_pattern_recv(elab, s_loc, scrutinee_ty, is_value_self, span);
            let start_e = elab.body.emit_lit_u64(elems.len() as u64, usize_ty, span);
            let (rest_e, rest_ret_ty) = crate::exprs::finish_decl_call_full(
                exec,
                elab,
                file,
                rest_m,
                vec![recv, (start_e, usize_ty)],
                &matched,
                &[],
                &[],
                &[],
                &[],
                (rest_ty_core != TermId::ANY_TYPE)
                    .then_some(TypeRef::new(rest_ty_core, scrutinee_ty.env)),
                None,
                pat_span,
            )?;
            if obs_mode.is_some()
                && let Some(coll) = elab.match_view_collector.as_mut()
            {
                let place = coll.cur_place();
                coll.record_view_call(CollectedViewCall {
                    place,
                    kind: view_call_kind::LIST_REST,
                    flags: 0,
                    key: elems.len() as u32,
                    observe_local: s_loc,
                    call_expr: rest_e,
                });
            }
            let eff_rest_ty = if rest_ret_ty.core != TermId::ANY_TYPE {
                rest_ret_ty
            } else {
                TypeRef::new(rest_ty_core, scrutinee_ty.env)
            };
            let el = with_place_step(elab, PaPlaceStep::ListRest(elems.len()), |elab| {
                elaborate_pattern(exec, elab, file, rp, eff_rest_ty, mutable)
            })?;
            all_exact &= el.structural_exact;
            cur_pat = elab.body.pat_then(cur_pat, rest_e, el.pat_id, span);
            Some(Box::new(el.pa_pat))
        } else {
            all_exact = false;
            let el = elaborate_pattern(exec, elab, file, rp, scrutinee_ty, mutable)?;
            Some(Box::new(el.pa_pat))
        }
    } else {
        None
    };

    if obs_mode.is_some() {
        return Ok(Some(ElabPattern {
            pat_id: cur_pat,
            pa_pat: PaPattern::List {
                prefix: pa_elems,
                rest: pa_rest,
            },
            structural_exact: all_exact,
        }));
    }

    if let Some(coll) = elab.match_view_collector.as_mut() {
        coll.taint_current();
    }
    Ok(Some(ElabPattern::approx(
        cur_pat,
        PaPattern::Case {
            id: 0x8000_0000 | (pat_id.0 & 0x7FFF_FFFF),
            is_predicate: true,
            payload_ty: None,
            payload: Box::new(PaPattern::Wild),
        },
    )))
}

#[allow(clippy::too_many_arguments)]
fn try_elaborate_range_pattern_view(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    pat_id: OwnedPatId,
    scrutinee_ty: TypeRef,
    start: Option<crate::hir_repr::OwnedExprId>,
    end: Option<crate::hir_repr::OwnedExprId>,
    inclusive: bool,
    pat_span: SourceSpan,
    span: SourceRange,
) -> ElabResult<Option<ElabPattern>> {
    let Some(range_trait) = elab.pt.fcu.protocols.range_pattern_trait else {
        return Ok(None);
    };
    let Some(range_end_decl) = elab.pt.fcu.protocols.range_end_type else {
        return Ok(None);
    };
    let in_ct = in_comptime_pattern_ctx(elab);
    let m_name = if in_ct {
        "range_pattern_view_contains_comptime"
    } else {
        "range_pattern_view_contains"
    };
    let Some((_imp_d, hdr, matched, contains_m)) =
        find_protocol_impl(exec, elab, range_trait, scrutinee_ty.core, in_ct, m_name)
    else {
        return Ok(None);
    };

    let bound_core = resolve_impl_assoc_type(
        exec,
        elab,
        &hdr,
        &matched,
        scrutinee_ty,
        if in_ct { "BoundComptime" } else { "Bound" },
        Some("Bound"),
        TermId::ANY_TYPE,
    );
    let bound_ty = TypeRef::new(bound_core, scrutinee_ty.env);
    let range_end_core = elab.pool().intern_term(
        elab.tid(),
        &semantic_pool::TermKey::Nominal {
            decl: range_end_decl,
            args: &[bound_core],
        },
    );
    let range_end_ty = TypeRef::new(range_end_core, scrutinee_ty.env);

    // `RangeEnd` variants: 0 = unbounded, 1 = inclusive(T), 2 = exclusive(T)
    let start_e = match start {
        Some(se) => {
            let (v, _) = elaborate_expr(exec, elab, file, se, Some(bound_ty))?;
            elab.body
                .emit_variant(range_end_decl, 1, &[v], range_end_ty, span)
        }
        None => elab
            .body
            .emit_variant(range_end_decl, 0, &[], range_end_ty, span),
    };
    let end_e = match end {
        Some(ee) => {
            let (v, _) = elaborate_expr(exec, elab, file, ee, Some(bound_ty))?;
            let vidx = if inclusive { 1 } else { 2 };
            elab.body
                .emit_variant(range_end_decl, vidx, &[v], range_end_ty, span)
        }
        None => elab
            .body
            .emit_variant(range_end_decl, 0, &[], range_end_ty, span),
    };

    let s_loc = elab.alloc_local(
        scrutinee_ty,
        LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
        crate::locals::NO_HIR_LOCAL,
        OptSymId::NONE,
    );
    let wild = elab.body.pat_wild(span);
    let obs = elab.body.pat_observe(s_loc, wild, span);
    let recv = build_pattern_recv(elab, s_loc, scrutinee_ty, in_ct, span);
    let bool_ty = TypeRef::from_closed(TermId::BOOL);
    let (cond_e, _) = crate::exprs::finish_decl_call_full(
        exec,
        elab,
        file,
        contains_m,
        vec![recv, (start_e, range_end_ty), (end_e, range_end_ty)],
        &matched,
        &[],
        &[],
        &[],
        &[],
        Some(bool_ty),
        None,
        pat_span,
    )?;
    let pat_ir = elab.body.pat_guard(obs, cond_e, span);
    let is_stable = in_ct
        || has_marker_trait_impl(
            exec,
            elab,
            elab.pt.fcu.protocols.stable_range_pattern_trait,
            scrutinee_ty.core,
        )
        || is_decl_pure_for_pattern_view(exec, elab, contains_m);
    if is_stable && let Some(coll) = elab.match_view_collector.as_mut() {
        let start_key = start.and_then(|e| canonical_lit_expr_key(file, e));
        let end_key = end.and_then(|e| canonical_lit_expr_key(file, e));
        let dynamic_pat =
            if start.is_some() != start_key.is_some() || end.is_some() != end_key.is_some() {
                Some(pat_id.0)
            } else {
                None
            };
        let place = coll.cur_place();
        let cid = coll.intern_case_view(
            place.clone(),
            CaseViewKey::Range {
                method: contains_m,
                start_key,
                end_key,
                inclusive,
                dynamic_pat,
            },
            contains_m,
            TermId::BOOL,
            true,
        );
        coll.record_view_call(CollectedViewCall {
            place,
            kind: view_call_kind::CASE,
            flags: 0,
            key: cid,
            observe_local: s_loc,
            call_expr: cond_e,
        });
        return Ok(Some(ElabPattern::exact(
            pat_ir,
            PaPattern::Case {
                id: cid,
                is_predicate: true,
                payload_ty: None,
                payload: Box::new(PaPattern::Wild),
            },
        )));
    }
    if let Some(coll) = elab.match_view_collector.as_mut() {
        coll.taint_current();
    }
    Ok(Some(ElabPattern::approx(
        pat_ir,
        PaPattern::Case {
            id: 0x8000_0000 | (pat_id.0 & 0x7FFF_FFFF),
            is_predicate: true,
            payload_ty: None,
            payload: Box::new(PaPattern::Wild),
        },
    )))
}

#[allow(clippy::too_many_arguments)]
fn elaborate_concat_pattern_view(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    pat_id: OwnedPatId,
    scrutinee_ty: TypeRef,
    lhs_id: OwnedPatId,
    rhs_id: OwnedPatId,
    mutable: bool,
    pat_span: SourceSpan,
    span: SourceRange,
) -> ElabResult<ElabPattern> {
    let Some(concat_trait) = elab.pt.fcu.protocols.concat_pattern_trait else {
        let diag = elab.emit_error(
            pat_span,
            Some(2202),
            "`ConcatPatternView` protocol is not available in this compilation unit".to_string(),
        );
        return Err(ElabError::Failed(diag));
    };
    let in_ct = in_comptime_pattern_ctx(elab);
    let (prefix_name, suffix_name) = if in_ct {
        (
            "concat_pattern_view_strip_prefix_comptime",
            "concat_pattern_view_strip_suffix_comptime",
        )
    } else {
        (
            "concat_pattern_view_strip_prefix",
            "concat_pattern_view_strip_suffix",
        )
    };
    let Some((_imp_d, hdr, matched, prefix_m)) = find_protocol_impl(
        exec,
        elab,
        concat_trait,
        scrutinee_ty.core,
        in_ct,
        prefix_name,
    ) else {
        if !elab.undo.in_speculative_probe() {
            let ty_str = elab.format_type_ref(scrutinee_ty);
            let diag = elab.emit_error(
                pat_span,
                Some(2202),
                format!("type `{ty_str}` does not implement `ConcatPatternView` for `++` pattern"),
            );
            return Err(ElabError::Failed(diag));
        }
        return Err(ElabError::TransitiveFail);
    };
    let suffix_m = find_impl_method(elab, &hdr, suffix_name).unwrap_or(prefix_m);
    let part_core = resolve_impl_assoc_type(
        exec,
        elab,
        &hdr,
        &matched,
        scrutinee_ty,
        if in_ct { "PartComptime" } else { "Part" },
        Some("Part"),
        TermId::ANY_TYPE,
    );
    let rest_core = resolve_impl_assoc_type(
        exec,
        elab,
        &hdr,
        &matched,
        scrutinee_ty,
        if in_ct { "RestComptime" } else { "Rest" },
        Some("Rest"),
        TermId::ANY_TYPE,
    );
    let part_ty = TypeRef::new(part_core, scrutinee_ty.env);
    let rest_ty = TypeRef::new(rest_core, scrutinee_ty.env);

    // Determine whether the left side or right side is a concrete part expression.
    let extract_part_expr = |pid: OwnedPatId| -> Option<crate::hir_repr::OwnedExprId> {
        match &file.pat(pid).kind {
            OwnedPatternKind::Const(e) | OwnedPatternKind::Comptime(e) => Some(*e),
            _ => None,
        }
    };
    let (strip_m, part_expr_id, rest_pat_id) = if let Some(pe) = extract_part_expr(lhs_id) {
        (prefix_m, pe, rhs_id)
    } else if let Some(pe) = extract_part_expr(rhs_id) {
        (suffix_m, pe, lhs_id)
    } else {
        if !elab.undo.in_speculative_probe() {
            let diag = elab.emit_error(
                pat_span,
                Some(2202),
                "concat pattern (`++`) requires a concrete prefix or suffix value expression"
                    .to_string(),
            );
            return Err(ElabError::Failed(diag));
        }
        return Err(ElabError::TransitiveFail);
    };

    let (part_e, part_actual_ty) = elaborate_expr(exec, elab, file, part_expr_id, Some(part_ty))?;
    let opt_rest_core = elab
        .pool()
        .intern_term(elab.tid(), &semantic_pool::TermKey::Optional(rest_core));
    let opt_rest_ty = TypeRef::new(opt_rest_core, scrutinee_ty.env);

    let s_loc = elab.alloc_local(
        scrutinee_ty,
        LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
        crate::locals::NO_HIR_LOCAL,
        OptSymId::NONE,
    );
    let wild = elab.body.pat_wild(span);
    let obs = elab.body.pat_observe(s_loc, wild, span);
    let recv = build_pattern_recv(elab, s_loc, scrutinee_ty, in_ct, span);
    let (strip_e, strip_ret_ty) = crate::exprs::finish_decl_call_full(
        exec,
        elab,
        file,
        strip_m,
        vec![recv, (part_e, part_actual_ty)],
        &matched,
        &[],
        &[],
        &[],
        &[],
        Some(opt_rest_ty),
        None,
        pat_span,
    )?;
    let eff_rest_ty = match elab.pool().view(strip_ret_ty.core) {
        TermData::Optional(inner) if inner != TermId::ANY_TYPE => {
            TypeRef::new(inner, strip_ret_ty.env)
        }
        _ => rest_ty,
    };
    let is_stable = in_ct
        || has_marker_trait_impl(
            exec,
            elab,
            elab.pt.fcu.protocols.stable_concat_pattern_trait,
            scrutinee_ty.core,
        )
        || is_decl_pure_for_pattern_view(exec, elab, strip_m);
    let concat_case_id = if is_stable {
        elab.match_view_collector.as_mut().map(|coll| {
            let part_key = canonical_lit_expr_key(file, part_expr_id);
            let dynamic_pat = if part_key.is_none() {
                Some(pat_id.0)
            } else {
                None
            };
            let place = coll.cur_place();
            let cid = coll.intern_case_view(
                place.clone(),
                CaseViewKey::Concat {
                    method: strip_m,
                    part_key,
                    dynamic_pat,
                },
                strip_m,
                eff_rest_ty.core,
                false,
            );
            coll.record_view_call(CollectedViewCall {
                place,
                kind: view_call_kind::CASE,
                flags: CompactViewCall::FLAG_RETURNS_OPTIONAL,
                key: cid,
                observe_local: s_loc,
                call_expr: strip_e,
            });
            cid
        })
    } else {
        None
    };

    let rest_elab = if let Some(cid) = concat_case_id {
        with_place_step(elab, PaPlaceStep::CasePayload(cid), |elab| {
            elaborate_pattern(exec, elab, file, rest_pat_id, eff_rest_ty, mutable)
        })?
    } else {
        elaborate_pattern(exec, elab, file, rest_pat_id, eff_rest_ty, mutable)?
    };
    let opt_present = elab.body.pat_optional_present(rest_elab.pat_id, span);
    let pat_ir = elab.body.pat_then(obs, strip_e, opt_present, span);

    if let Some(cid) = concat_case_id {
        let rest_desc = term_to_type_desc(exec, elab, eff_rest_ty.core);
        return Ok(ElabPattern {
            pat_id: pat_ir,
            pa_pat: PaPattern::Case {
                id: cid,
                is_predicate: false,
                payload_ty: Some(Box::new(rest_desc)),
                payload: Box::new(rest_elab.pa_pat),
            },
            structural_exact: rest_elab.structural_exact,
        });
    }

    if let Some(coll) = elab.match_view_collector.as_mut() {
        coll.taint_current();
    }
    Ok(ElabPattern::approx(
        pat_ir,
        PaPattern::Case {
            id: 0x8000_0000 | (pat_id.0 & 0x7FFF_FFFF),
            is_predicate: true,
            payload_ty: None,
            payload: Box::new(PaPattern::Wild),
        },
    ))
}

fn has_struct_or_map_pattern_view_impl(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    target_ty: TermId,
) -> bool {
    let in_ct = in_comptime_pattern_ctx(elab);
    if let Some(st) = elab.pt.fcu.protocols.struct_pattern_trait {
        let m_name = if in_ct {
            "struct_pattern_view_get_comptime"
        } else {
            "struct_pattern_view_get"
        };
        if find_protocol_impl(exec, elab, st, target_ty, in_ct, m_name).is_some() {
            return true;
        }
    }
    if let Some(mt) = elab.pt.fcu.protocols.map_pattern_trait {
        let m_name = if in_ct {
            "map_pattern_view_get_comptime"
        } else {
            "map_pattern_view_get"
        };
        if find_protocol_impl(exec, elab, mt, target_ty, in_ct, m_name).is_some() {
            return true;
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn try_elaborate_struct_or_map_pattern_view(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    pat_id: OwnedPatId,
    scrutinee_ty: TypeRef,
    fields: &[crate::hir_repr::OwnedFieldPat],
    _is_anon_head: bool,
    mutable: bool,
    pat_span: SourceSpan,
    span: SourceRange,
) -> ElabResult<Option<ElabPattern>> {
    if scrutinee_ty.core == TermId::ANY_TYPE {
        return Ok(None);
    }
    let in_ct = in_comptime_pattern_ctx(elab);

    // Check `StructPatternView` first, then `MapPatternView`.
    let resolved: Option<(
        bool,
        DeclId,
        fcu::ImplHeaderData,
        SmallVec<[TermId; 8]>,
        DeclId,
    )> = if let Some(st) = elab.pt.fcu.protocols.struct_pattern_trait {
        let m_name = if in_ct {
            "struct_pattern_view_get_comptime"
        } else {
            "struct_pattern_view_get"
        };
        find_protocol_impl(exec, elab, st, scrutinee_ty.core, in_ct, m_name)
            .map(|(id, h, m, md)| (false, id, h, m, md))
    } else {
        None
    }
    .or_else(|| {
        let mt = elab.pt.fcu.protocols.map_pattern_trait?;
        let m_name = if in_ct {
            "map_pattern_view_get_comptime"
        } else {
            "map_pattern_view_get"
        };
        find_protocol_impl(exec, elab, mt, scrutinee_ty.core, in_ct, m_name)
            .map(|(id, h, m, md)| (true, id, h, m, md))
    });

    let Some((is_map_view, impl_decl, hdr, matched, get_m)) = resolved else {
        return Ok(None);
    };

    let is_stable = in_ct
        || has_marker_trait_impl(
            exec,
            elab,
            if is_map_view {
                elab.pt.fcu.protocols.stable_map_pattern_trait
            } else {
                elab.pt.fcu.protocols.stable_struct_pattern_trait
            },
            scrutinee_ty.core,
        )
        || is_decl_pure_for_pattern_view(exec, elab, get_m);

    let s_loc = elab.alloc_local(
        scrutinee_ty,
        LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
        crate::locals::NO_HIR_LOCAL,
        OptSymId::NONE,
    );
    let wild = elab.body.pat_wild(span);
    let mut cur_pat = elab.body.pat_observe(s_loc, wild, span);
    let sym_ty = TypeRef::from_closed(TermId::SYMBOL);
    let mut pa_fields = BTreeMap::new();
    let mut all_exact = is_stable && elab.match_view_collector.is_some();

    for fp in fields {
        let field_sym = elab.intern_sym(&fp.name);
        let field_ty_opt = eval_pattern_view_field_type(
            exec,
            elab,
            impl_decl,
            &hdr,
            &matched,
            scrutinee_ty,
            field_sym,
            in_ct,
        )?;
        if let Some(ft) = field_ty_opt {
            if ft == TermId::NEVER {
                if !elab.undo.in_speculative_probe() {
                    let ty_str = elab.format_type_ref(scrutinee_ty);
                    let proto_name = if is_map_view {
                        "MapPatternView"
                    } else {
                        "StructPatternView"
                    };
                    let diag = elab.emit_error(
                        fp.span,
                        Some(2201),
                        format!(
                            "`{ty_str}` ({proto_name}) has no field `{}` (`FieldType` evaluated to `NoReturn`)",
                            fp.name
                        ),
                    );
                    return Err(ElabError::Failed(diag));
                }
                return Err(ElabError::TransitiveFail);
            }
        }
        let field_ty_core = field_ty_opt.unwrap_or(TermId::ANY_TYPE);
        let field_ty = TypeRef::new(field_ty_core, scrutinee_ty.env);
        let expected_ret_ty = if field_ty_core != TermId::ANY_TYPE {
            if is_map_view {
                let opt_core = elab
                    .pool()
                    .intern_term(elab.tid(), &semantic_pool::TermKey::Optional(field_ty_core));
                Some(TypeRef::new(opt_core, scrutinee_ty.env))
            } else {
                Some(field_ty)
            }
        } else {
            None
        };

        let recv = build_pattern_recv(elab, s_loc, scrutinee_ty, in_ct, span);
        let sym_e = elab.body.emit_lit_sym(field_sym, sym_ty, span);
        let (get_e, get_ret_ty) = crate::exprs::finish_decl_call_full(
            exec,
            elab,
            file,
            get_m,
            vec![recv, (sym_e, sym_ty)],
            &matched,
            &[],
            &[],
            &[],
            &[],
            expected_ret_ty,
            None,
            fp.span,
        )?;
        if let Some(exp) = expected_ret_ty
            && get_ret_ty.core != exp.core
        {
            elab.body.set_ty(get_e, exp);
        }
        let eff_field_ty = if field_ty_core != TermId::ANY_TYPE {
            field_ty
        } else if is_map_view {
            match elab.pool().view(get_ret_ty.core) {
                TermData::Optional(inner) => TypeRef::new(inner, get_ret_ty.env),
                _ => get_ret_ty,
            }
        } else {
            get_ret_ty
        };
        if is_stable && let Some(coll) = elab.match_view_collector.as_mut() {
            let place = coll.cur_place();
            coll.record_virtual_record_field(
                place.clone(),
                is_map_view,
                fp.name.clone(),
                eff_field_ty.core,
            );
            coll.record_view_call(CollectedViewCall {
                place,
                kind: if is_map_view {
                    view_call_kind::MAP_FIELD
                } else {
                    view_call_kind::STRUCT_FIELD
                },
                flags: if is_map_view {
                    CompactViewCall::FLAG_RETURNS_OPTIONAL
                } else {
                    0
                },
                key: field_sym.0,
                observe_local: s_loc,
                call_expr: get_e,
            });
        }
        let sub_el = with_place_step(elab, PaPlaceStep::RecordField(fp.name.clone()), |elab| {
            if is_map_view {
                with_place_step(elab, PaPlaceStep::OptionalInner, |elab| {
                    elaborate_pattern(exec, elab, file, fp.pat, eff_field_ty, mutable)
                })
            } else {
                elaborate_pattern(exec, elab, file, fp.pat, eff_field_ty, mutable)
            }
        })?;
        all_exact &= sub_el.structural_exact;
        let next_pat = if is_map_view {
            elab.body.pat_optional_present(sub_el.pat_id, span)
        } else {
            sub_el.pat_id
        };
        if is_stable {
            pa_fields.insert(
                fp.name.clone(),
                if is_map_view {
                    PaPattern::OptionalPresent(Box::new(sub_el.pa_pat))
                } else {
                    sub_el.pa_pat
                },
            );
        }
        cur_pat = elab.body.pat_then(cur_pat, get_e, next_pat, span);
    }

    let _ = pat_span;
    if is_stable && elab.match_view_collector.is_some() {
        return Ok(Some(ElabPattern {
            pat_id: cur_pat,
            pa_pat: PaPattern::Record(pa_fields),
            structural_exact: all_exact,
        }));
    }

    if let Some(coll) = elab.match_view_collector.as_mut() {
        coll.taint_current();
    }
    Ok(Some(ElabPattern::approx(
        cur_pat,
        PaPattern::Case {
            id: 0x8000_0000 | (pat_id.0 & 0x7FFF_FFFF),
            is_predicate: true,
            payload_ty: None,
            payload: Box::new(PaPattern::Wild),
        },
    )))
}

fn extract_symbol_pat_head<'a>(file: &'a OwnedFileHir, head: OwnedPatId) -> Option<&'a str> {
    if let OwnedPatternKind::Const(eid) = &file.pat(head).kind
        && let OwnedExprKind::Lit(OwnedLit::Symbol(s)) = &file.expr(*eid).kind
    {
        return Some(s.as_str());
    }
    None
}

fn has_variant_pattern_view_impl(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    target_ty: TermId,
) -> bool {
    let Some(vt) = elab.pt.fcu.protocols.variant_pattern_trait else {
        return false;
    };
    let in_ct = in_comptime_pattern_ctx(elab);
    let m_name = if in_ct {
        "variant_pattern_view_tag_comptime"
    } else {
        "variant_pattern_view_tag"
    };
    find_protocol_impl(exec, elab, vt, target_ty, in_ct, m_name).is_some()
}

enum VariantViewPayloadInput<'a> {
    Unit,
    Tuple(&'a [OwnedPatId]),
    Struct {
        fields: &'a [crate::hir_repr::OwnedFieldPat],
        has_rest: bool,
    },
}

#[allow(clippy::too_many_arguments)]
fn elaborate_struct_payload_fields(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    pat_id: OwnedPatId,
    view_ty: TypeRef,
    tag_name: &str,
    fields: &[crate::hir_repr::OwnedFieldPat],
    has_rest: bool,
    mutable: bool,
    pat_span: SourceSpan,
    span: SourceRange,
) -> ElabResult<ElabPattern> {
    let (is_enum, nom_decl, _vidx_opt, ordered_fields) =
        resolve_struct_or_variant_fields(exec, elab, view_ty.core, "");
    if !is_enum {
        let all_physical = !ordered_fields.is_empty()
            && fields
                .iter()
                .all(|fp| ordered_fields.iter().any(|(n, _)| n == &fp.name));
        let prefer_view =
            !all_physical || has_struct_or_map_pattern_view_impl(exec, elab, view_ty.core);
        if prefer_view {
            if let Some(res) = try_elaborate_struct_or_map_pattern_view(
                exec, elab, file, pat_id, view_ty, fields, true, mutable, pat_span, span,
            )? {
                return Ok(res);
            }
        }
    }
    if ordered_fields.is_empty() && !matches!(elab.pool().view(view_ty.core), TermData::Record(_)) {
        if !elab.undo.in_speculative_probe() {
            let view_str = elab.format_type_ref(view_ty);
            let diag = elab.emit_error(
                pat_span,
                Some(2201),
                format!(
                    "variant `.{tag_name}` view type `{view_str}` does not support `{{ ... }}` struct pattern matching"
                ),
            );
            return Err(ElabError::Failed(diag));
        }
        return Err(ElabError::TransitiveFail);
    }
    if !is_enum {
        check_packed_ptr_struct_pattern(
            exec,
            elab,
            file,
            view_ty.core,
            nom_decl,
            fields,
            pat_span,
        )?;
        check_volatile_ptr_struct_pattern(exec, elab, file, view_ty.core, nom_decl, fields)?;
    }
    if !is_enum
        && let Some(sdecl) = nom_decl
        && !ordered_fields.is_empty()
    {
        check_struct_pattern_access(
            exec,
            elab,
            sdecl,
            view_ty,
            &ordered_fields,
            fields,
            has_rest,
            pat_span,
        )?;
    }
    if !elab.undo.in_speculative_probe() {
        for fp in fields {
            if !ordered_fields.iter().any(|(n, _)| n == &fp.name) {
                let target_desc = nom_decl
                    .and_then(|d| elab.pt.fcu.decls.meta(d))
                    .map(|m| format!("struct `{}`", elab.pool().sym_str(m.name)))
                    .unwrap_or_else(|| "record".to_string());
                let diag = elab.emit_error(
                    fp.span,
                    Some(2201),
                    format!("{target_desc} has no field `{}`", fp.name),
                );
                return Err(ElabError::Failed(diag));
            }
        }
    }
    if has_rest {
        if let TermData::Nominal { .. } = elab.pool().view(view_ty.core) {
            let has_drop = elab.pt.fcu.protocols.drop_trait.is_some_and(|dt| {
                elab.pt
                    .ensure_trait_impl_headers_for_term(dt, view_ty.core, exec);
                elab.pt.fcu.type_satisfies_trait_impl(dt, view_ty.core)
            });
            if has_drop {
                for fp in fields {
                    if matches!(file.pat(fp.pat).kind, OwnedPatternKind::Wild) {
                        continue;
                    }
                    if let Some(&(_, fc)) = ordered_fields.iter().find(|(n, _)| n == &fp.name)
                        && crate::exprs::is_type_provably_non_copy(exec, elab, fc)
                    {
                        let diag = elab.emit_error(
                            pat_span,
                            Some(2236),
                            format!(
                                "cannot partially move non-Copy field `{}` out of a `Drop` type using `...`",
                                fp.name
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
            }
        }
    }
    let mut body_fields = SmallVec::<[PatId; 4]>::with_capacity(ordered_fields.len());
    let mut pa_fields = BTreeMap::new();
    let mut all_exact = !matches!(elab.pool().view(view_ty.core), TermData::Pointer(_));
    for (decl_name, decl_ty) in &ordered_fields {
        if let Some(fp) = fields.iter().find(|f| f.name == *decl_name) {
            let fty = TypeRef::new(*decl_ty, view_ty.env);
            let el = with_place_step(elab, PaPlaceStep::RecordField(fp.name.clone()), |elab| {
                elaborate_pattern(exec, elab, file, fp.pat, fty, mutable)
            })?;
            all_exact &= el.structural_exact;
            body_fields.push(el.pat_id);
            pa_fields.insert(fp.name.clone(), el.pa_pat);
        } else {
            body_fields.push(elab.body.pat_wild(span));
        }
    }
    if matches!(elab.pool().view(view_ty.core), TermData::Record(_)) {
        let anon_fields: SmallVec<[(fcu::SymId, PatId); 4]> = ordered_fields
            .iter()
            .zip(body_fields.iter())
            .map(|((fname, _), &pid)| (elab.intern_sym(fname), pid))
            .collect();
        Ok(ElabPattern {
            pat_id: elab.body.pat_anon_record(&anon_fields, span),
            pa_pat: PaPattern::Record(pa_fields),
            structural_exact: all_exact,
        })
    } else {
        Ok(ElabPattern {
            pat_id: elab.body.pat_tuple(&body_fields, span),
            pa_pat: PaPattern::Record(pa_fields),
            structural_exact: all_exact,
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn try_elaborate_variant_pattern_view(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    pat_id: OwnedPatId,
    scrutinee_ty: TypeRef,
    tag_name: &str,
    payload_input: VariantViewPayloadInput<'_>,
    mutable: bool,
    pat_span: SourceSpan,
    span: SourceRange,
) -> ElabResult<Option<ElabPattern>> {
    if scrutinee_ty.core == TermId::ANY_TYPE {
        return Ok(None);
    }
    let Some(vt) = elab.pt.fcu.protocols.variant_pattern_trait else {
        return Ok(None);
    };
    let in_ct = in_comptime_pattern_ctx(elab);
    let tag_m_name = if in_ct {
        "variant_pattern_view_tag_comptime"
    } else {
        "variant_pattern_view_tag"
    };
    let payload_m_name = if in_ct {
        "variant_pattern_view_payload_comptime"
    } else {
        "variant_pattern_view_payload"
    };
    let Some((impl_decl, hdr, matched, tag_m)) =
        find_protocol_impl(exec, elab, vt, scrutinee_ty.core, in_ct, tag_m_name)
    else {
        return Ok(None);
    };
    let payload_m_opt = find_impl_method(elab, &hdr, payload_m_name);

    let tag_ty_core = resolve_impl_assoc_type(
        exec,
        elab,
        &hdr,
        &matched,
        scrutinee_ty,
        if in_ct { "TagComptime" } else { "Tag" },
        Some(if in_ct { "Tag" } else { "TagComptime" }),
        TermId::ANY_TYPE,
    );
    let tag_sym = elab.intern_sym(tag_name);

    // 1. Validate `Tag` type (`enum` or `Symbol`) and build the tag-matching `BodyIr` pattern.
    let (tag_body_pat, tag_is_supported_dag) = if let TermData::Nominal { decl: tag_decl, .. } =
        elab.pool().view(tag_ty_core)
        && elab
            .pt
            .ensure_nominal_header(tag_decl, exec)
            .ok()
            .is_some_and(|h| matches!(h.kind, DeclKind::Enum | DeclKind::SyntheticEnum))
    {
        let (_d, vidx_opt) = resolve_enum_variant(exec, elab, tag_ty_core, tag_name);
        let Some(vidx) = vidx_opt else {
            if !elab.undo.in_speculative_probe() {
                let ename = elab
                    .pt
                    .fcu
                    .decls
                    .meta(tag_decl)
                    .map(|m| elab.pool().sym_str(m.name).to_string())
                    .unwrap_or_else(|| format!("enum#{}", tag_decl.0));
                let diag = elab.emit_error(
                    pat_span,
                    Some(2201),
                    format!(
                        "tag enum `{ename}` for `VariantPatternView` has no variant `{tag_name}`"
                    ),
                );
                return Err(ElabError::Failed(diag));
            }
            return Err(ElabError::TransitiveFail);
        };
        (elab.body.pat_variant(tag_decl, vidx, &[], span), true)
    } else if tag_ty_core == TermId::SYMBOL {
        let term = elab
            .pool()
            .intern_term(elab.tid(), &semantic_pool::TermKey::ValSymbol(tag_sym));
        (elab.body.pat_lit_term(term, span), true)
    } else {
        if !elab.undo.in_speculative_probe() {
            let tag_str = elab.format_type_ref(TypeRef::from_closed(tag_ty_core));
            let diag = elab.emit_error(
                pat_span,
                Some(2201),
                format!("`VariantPatternView::Tag` must be an enum or `Symbol`, found `{tag_str}`"),
            );
            return Err(ElabError::Failed(diag));
        }
        return Err(ElabError::TransitiveFail);
    };

    // 2. Evaluate `View(tag_sym)` and reject `NoReturn` statically.
    let (primary_view, fallback_view) = if in_ct {
        ("ViewComptime", "View")
    } else {
        ("View", "ViewComptime")
    };
    let view_ty_opt = eval_pattern_view_symbol_type_fn(
        exec,
        elab,
        impl_decl,
        &hdr,
        &matched,
        scrutinee_ty,
        tag_sym,
        primary_view,
        fallback_view,
    )?;
    if let Some(vt_ty) = view_ty_opt
        && vt_ty == TermId::NEVER
    {
        if !elab.undo.in_speculative_probe() {
            let ty_str = elab.format_type_ref(scrutinee_ty);
            let diag = elab.emit_error(
                pat_span,
                Some(2201),
                format!(
                    "`{ty_str}` (VariantPatternView) has no variant `.{tag_name}` (`View` evaluated to `NoReturn`)"
                ),
            );
            return Err(ElabError::Failed(diag));
        }
        return Err(ElabError::TransitiveFail);
    }
    let view_ty_core = view_ty_opt.unwrap_or(TermId::ANY_TYPE);
    let view_is_unit = view_ty_core == TermId::VOID
        || matches!(elab.pool().view(view_ty_core), TermData::Tuple(ts) if ts.is_empty());

    let needs_payload_call = match &payload_input {
        VariantViewPayloadInput::Unit => false,
        VariantViewPayloadInput::Tuple(args) => {
            if view_is_unit {
                if !args.is_empty() && !elab.undo.in_speculative_probe() {
                    let diag = elab.emit_error(
                        pat_span,
                        Some(2202),
                        format!(
                            "unit variant `.{tag_name}` cannot be matched with a tuple payload pattern"
                        ),
                    );
                    return Err(ElabError::Failed(diag));
                }
                false
            } else {
                true
            }
        }
        VariantViewPayloadInput::Struct { fields, .. } => {
            if view_is_unit {
                if !fields.is_empty() && !elab.undo.in_speculative_probe() {
                    let diag = elab.emit_error(
                        pat_span,
                        Some(2202),
                        format!("unit variant `.{tag_name}` has no fields"),
                    );
                    return Err(ElabError::Failed(diag));
                }
                false
            } else {
                true
            }
        }
    };

    let is_stable = in_ct
        || has_marker_trait_impl(
            exec,
            elab,
            elab.pt.fcu.protocols.stable_variant_pattern_trait,
            scrutinee_ty.core,
        )
        || (is_decl_pure_for_pattern_view(exec, elab, tag_m)
            && (!needs_payload_call
                || payload_m_opt.is_some_and(|pm| is_decl_pure_for_pattern_view(exec, elab, pm))));

    // 3. Emit observe local + `variant_pattern_view_tag(*self)` call.
    let s_loc = elab.alloc_local(
        scrutinee_ty,
        LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
        crate::locals::NO_HIR_LOCAL,
        OptSymId::NONE,
    );
    let wild = elab.body.pat_wild(span);
    let obs = elab.body.pat_observe(s_loc, wild, span);
    let tag_ty_ref = TypeRef::new(tag_ty_core, scrutinee_ty.env);
    let recv_tag = build_pattern_recv(elab, s_loc, scrutinee_ty, in_ct, span);
    let (tag_e, tag_ret_ty) = crate::exprs::finish_decl_call_full(
        exec,
        elab,
        file,
        tag_m,
        vec![recv_tag],
        &matched,
        &[],
        &[],
        &[],
        &[],
        Some(tag_ty_ref),
        None,
        pat_span,
    )?;
    if tag_ret_ty.core != tag_ty_core && tag_ty_core != TermId::ANY_TYPE {
        elab.body.set_ty(tag_e, tag_ty_ref);
    }
    let mut cur_pat = elab.body.pat_then(obs, tag_e, tag_body_pat, span);

    if is_stable && let Some(coll) = elab.match_view_collector.as_mut() {
        let place = coll.cur_place();
        coll.record_variant_view(
            place.clone(),
            tag_ty_core,
            tag_name.to_string(),
            if view_is_unit {
                None
            } else {
                Some(view_ty_core)
            },
        );
        coll.record_view_call(CollectedViewCall {
            place,
            kind: view_call_kind::VARIANT_TAG,
            flags: 0,
            key: 0,
            observe_local: s_loc,
            call_expr: tag_e,
        });
    }

    // 4. Unit or payload-skipped bare `.tag`: never call `variant_pattern_view_payload`.
    if !needs_payload_call {
        if is_stable && elab.match_view_collector.is_some() {
            return Ok(Some(ElabPattern {
                pat_id: cur_pat,
                pa_pat: PaPattern::EnumVariant {
                    tag: VariantTag::named(tag_name.to_string()),
                    payload: if view_is_unit {
                        VariantPayloadPattern::Unit
                    } else {
                        VariantPayloadPattern::Tuple(vec![PaPattern::Wild])
                    },
                },
                structural_exact: tag_is_supported_dag
                    && !matches!(elab.pool().view(scrutinee_ty.core), TermData::Pointer(_)),
            }));
        }
        if let Some(coll) = elab.match_view_collector.as_mut() {
            coll.taint_current();
        }
        return Ok(Some(ElabPattern::approx(
            cur_pat,
            PaPattern::Case {
                id: 0x8000_0000 | (pat_id.0 & 0x7FFF_FFFF),
                is_predicate: true,
                payload_ty: None,
                payload: Box::new(PaPattern::Wild),
            },
        )));
    }

    // 5. Emit `variant_pattern_view_payload(*self, .tag)` and delegate inner matching to `View(.tag)`.
    let Some(payload_m) = payload_m_opt else {
        if !elab.undo.in_speculative_probe() {
            let ty_str = elab.format_type_ref(scrutinee_ty);
            let diag = elab.emit_error(
                pat_span,
                Some(2201),
                format!("`VariantPatternView` impl for `{ty_str}` is missing `{payload_m_name}`"),
            );
            return Err(ElabError::Failed(diag));
        }
        return Err(ElabError::TransitiveFail);
    };
    let sym_ty = TypeRef::from_closed(TermId::SYMBOL);
    let recv_pay = build_pattern_recv(elab, s_loc, scrutinee_ty, in_ct, span);
    let sym_e = elab.body.emit_lit_sym(tag_sym, sym_ty, span);
    let expected_view_ty =
        (view_ty_core != TermId::ANY_TYPE).then(|| TypeRef::new(view_ty_core, scrutinee_ty.env));
    let (payload_e, payload_ret_ty) = crate::exprs::finish_decl_call_full(
        exec,
        elab,
        file,
        payload_m,
        vec![recv_pay, (sym_e, sym_ty)],
        &matched,
        &[],
        &[],
        &[],
        &[],
        expected_view_ty,
        None,
        pat_span,
    )?;
    let eff_view_ty = if view_ty_core != TermId::ANY_TYPE {
        let env = if scrutinee_ty.env != semantic_pool::RuntimeEnvId::EMPTY {
            scrutinee_ty.env
        } else {
            payload_ret_ty.env
        };
        TypeRef::new(view_ty_core, env)
    } else {
        payload_ret_ty
    };
    if payload_ret_ty.core != eff_view_ty.core && eff_view_ty.core != TermId::ANY_TYPE {
        elab.body.set_ty(payload_e, eff_view_ty);
    }

    if is_stable && let Some(coll) = elab.match_view_collector.as_mut() {
        let place = coll.cur_place();
        coll.record_variant_view(
            place.clone(),
            tag_ty_core,
            tag_name.to_string(),
            Some(eff_view_ty.core),
        );
        coll.record_view_call(CollectedViewCall {
            place,
            kind: view_call_kind::VARIANT_PAYLOAD,
            flags: 0,
            key: tag_sym.0,
            observe_local: s_loc,
            call_expr: payload_e,
        });
    }

    let payload_step = PaPlaceStep::VariantTupleField {
        tag: VariantTag::named(tag_name.to_string()),
        index: 0,
    };
    let sub_el = with_place_step(elab, payload_step, |elab| match payload_input {
        VariantViewPayloadInput::Unit => unreachable!(),
        VariantViewPayloadInput::Struct { fields, has_rest } => elaborate_struct_payload_fields(
            exec,
            elab,
            file,
            pat_id,
            eff_view_ty,
            tag_name,
            fields,
            has_rest,
            mutable,
            pat_span,
            span,
        ),
        VariantViewPayloadInput::Tuple(args) => {
            let elem_tys = extract_tuple_elem_tys(elab.pool(), eff_view_ty.core);
            if args.len() == 1 && elem_tys.is_empty() {
                elaborate_pattern(exec, elab, file, args[0], eff_view_ty, mutable)
            } else {
                if !elab.undo.in_speculative_probe() {
                    if elem_tys.is_empty() && args.len() > 1 {
                        let view_str = elab.format_type_ref(eff_view_ty);
                        let diag = elab.emit_error(
                            pat_span,
                            Some(2202),
                            format!(
                                "variant `.{tag_name}` view type `{view_str}` expects 1 payload value, found {} arguments",
                                args.len()
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                    if !elem_tys.is_empty() && args.len() != elem_tys.len() {
                        let diag = elab.emit_error(
                            pat_span,
                            Some(2202),
                            format!(
                                "variant `.{tag_name}` expects {} field(s), found {}",
                                elem_tys.len(),
                                args.len()
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
                let mut body_pats = SmallVec::<[PatId; 8]>::with_capacity(args.len());
                let mut pa_pats = Vec::with_capacity(args.len());
                let mut all_exact = elem_tys.len() == args.len()
                    && !matches!(elab.pool().view(eff_view_ty.core), TermData::Pointer(_));
                for (i, &ap) in args.iter().enumerate() {
                    let ety = elem_tys
                        .get(i)
                        .copied()
                        .map(|c| TypeRef::new(c, eff_view_ty.env))
                        .unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE));
                    let el = with_place_step(elab, PaPlaceStep::TupleField(i), |elab| {
                        elaborate_pattern(exec, elab, file, ap, ety, mutable)
                    })?;
                    all_exact &= el.structural_exact;
                    body_pats.push(el.pat_id);
                    pa_pats.push(el.pa_pat);
                }
                Ok(ElabPattern {
                    pat_id: elab.body.pat_tuple(&body_pats, span),
                    pa_pat: PaPattern::Tuple(pa_pats),
                    structural_exact: all_exact,
                })
            }
        }
    })?;

    cur_pat = elab.body.pat_then(cur_pat, payload_e, sub_el.pat_id, span);

    if is_stable && elab.match_view_collector.is_some() {
        return Ok(Some(ElabPattern {
            pat_id: cur_pat,
            pa_pat: PaPattern::EnumVariant {
                tag: VariantTag::named(tag_name.to_string()),
                payload: VariantPayloadPattern::Tuple(vec![sub_el.pa_pat]),
            },
            structural_exact: tag_is_supported_dag
                && sub_el.structural_exact
                && !matches!(elab.pool().view(scrutinee_ty.core), TermData::Pointer(_)),
        }));
    }

    if let Some(coll) = elab.match_view_collector.as_mut() {
        coll.taint_current();
    }
    Ok(Some(ElabPattern::approx(
        cur_pat,
        PaPattern::Case {
            id: 0x8000_0000 | (pat_id.0 & 0x7FFF_FFFF),
            is_predicate: true,
            payload_ty: None,
            payload: Box::new(PaPattern::Wild),
        },
    )))
}

// ============================================================================
// `meta.patterns.TuplePatternView` — Dependent Left-to-Right Tuple View Protocol
// ============================================================================

fn classify_tuple_pattern_input(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    pid: OwnedPatId,
) -> comptime_vm::TuplePatternInputEntry {
    use comptime_vm::{TuplePatternConstValue, TuplePatternInputEntry};
    match &file.pat(pid).kind {
        OwnedPatternKind::Wild => TuplePatternInputEntry {
            shape_variant_idx: 0,
            const_val: None,
        },
        OwnedPatternKind::Binding { .. } => TuplePatternInputEntry {
            shape_variant_idx: 1,
            const_val: None,
        },
        OwnedPatternKind::Const(expr_id) | OwnedPatternKind::Comptime(expr_id) => {
            let is_explicit_comptime = matches!(file.pat(pid).kind, OwnedPatternKind::Comptime(_));
            let effective_expr = match &file.expr(*expr_id).kind {
                OwnedExprKind::LiteralConversion { literal, .. } => *literal,
                _ => *expr_id,
            };
            let const_val = match &file.expr(effective_expr).kind {
                OwnedExprKind::Lit(OwnedLit::String(s)) => {
                    Some(TuplePatternConstValue::Str(s.clone()))
                }
                OwnedExprKind::Lit(OwnedLit::Bool(b)) => Some(TuplePatternConstValue::Bool(*b)),
                OwnedExprKind::Lit(OwnedLit::Char(c)) => Some(TuplePatternConstValue::Char(*c)),
                OwnedExprKind::Lit(OwnedLit::Integer(s)) => parse_uint_pattern_literal(s)
                    .and_then(|u| i128::try_from(u).ok())
                    .map(TuplePatternConstValue::Int),
                OwnedExprKind::Unary(crate::hir_repr::OwnedUnOp::Neg, inner) => {
                    let inner_eff = match &file.expr(*inner).kind {
                        OwnedExprKind::LiteralConversion { literal, .. } => *literal,
                        _ => *inner,
                    };
                    if let OwnedExprKind::Lit(OwnedLit::Integer(s)) = &file.expr(inner_eff).kind {
                        parse_uint_pattern_literal(s)
                            .and_then(|u| i128::try_from(u).ok())
                            .map(|v| TuplePatternConstValue::Int(-v))
                    } else {
                        None
                    }
                }
                OwnedExprKind::Lit(OwnedLit::Symbol(sym_str)) => {
                    let sym = elab.intern_sym(sym_str);
                    Some(TuplePatternConstValue::Symbol(sym))
                }
                _ if is_explicit_comptime => {
                    // Explicit `comptime CONST_EXPR` pattern: evaluate compile-time constant.
                    if let Some(decl) = crate::sigs::resolve_expr_to_decl(elab.pt, file, *expr_id)
                        && elab
                            .pt
                            .fcu
                            .decls
                            .meta(decl)
                            .is_some_and(|m| m.kind == DeclKind::Const)
                        && let Ok(cv) = elab.pt.ensure_const_val(decl, exec)
                    {
                        Some(TuplePatternConstValue::Term {
                            val: cv.val,
                            ty: cv.ty,
                        })
                    } else {
                        None
                    }
                }
                _ => None,
            };
            TuplePatternInputEntry {
                shape_variant_idx: 2,
                const_val,
            }
        }
        OwnedPatternKind::Tuple(_) => TuplePatternInputEntry {
            shape_variant_idx: 3,
            const_val: None,
        },
        OwnedPatternKind::Struct { .. } => TuplePatternInputEntry {
            shape_variant_idx: 4,
            const_val: None,
        },
        OwnedPatternKind::List { .. } => TuplePatternInputEntry {
            shape_variant_idx: 5,
            const_val: None,
        },
        OwnedPatternKind::Typed(_, _) => TuplePatternInputEntry {
            shape_variant_idx: 6,
            const_val: None,
        },
        _ => TuplePatternInputEntry {
            shape_variant_idx: 7,
            const_val: None,
        },
    }
}

fn tpv_read_struct_fields(
    arena: &comptime_vm::ComptimeArena,
    pool: &semantic_pool::SemanticPool,
    val: comptime_vm::ComptimeVal,
) -> Option<SmallVec<[comptime_vm::ComptimeVal; 6]>> {
    if let Some(comptime_vm::ArenaObj::Struct { fields, .. }) = arena.get(val) {
        return Some(fields.iter().copied().collect());
    }
    if let Some(t) = val.as_term()
        && let TermData::ValNominal {
            variant: None,
            fields,
            ..
        } = pool.view(t)
    {
        return Some(
            fields
                .into_iter()
                .map(comptime_vm::ComptimeVal::term)
                .collect(),
        );
    }
    None
}

fn tpv_read_u64_field(
    arena: &comptime_vm::ComptimeArena,
    pool: &semantic_pool::SemanticPool,
    val: comptime_vm::ComptimeVal,
) -> Option<u64> {
    comptime_vm::val_ops::read_usize_val(arena, pool, val)
        .ok()
        .map(|u| u as u64)
}

fn tpv_read_u32_list(
    arena: &comptime_vm::ComptimeArena,
    pool: &semantic_pool::SemanticPool,
    val: comptime_vm::ComptimeVal,
) -> Option<Vec<u32>> {
    if let Some(comptime_vm::ArenaObj::List { elems, .. }) = arena.get(val) {
        let mut out = Vec::with_capacity(elems.len());
        for &e in elems {
            out.push(tpv_read_u64_field(arena, pool, e)? as u32);
        }
        return Some(out);
    }
    if let Some(t) = val.as_term() {
        let mut flat = Vec::new();
        if comptime_vm::reflection::flatten_list_term(pool, t, &mut flat).is_ok() {
            let mut out = Vec::with_capacity(flat.len());
            for ft in flat {
                out.push(
                    tpv_read_u64_field(arena, pool, comptime_vm::ComptimeVal::term(ft))? as u32,
                );
            }
            return Some(out);
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn tpv_splice_bound_fragment(
    elab: &mut UnitElab<'_, '_, '_>,
    code_store: &comptime_vm::CodeStore,
    session: &comptime_vm::TuplePatternSession,
    bf: &comptime_vm::BoundFragment,
    pat_span: SourceSpan,
    span: SourceRange,
) -> ElabResult<(body_ir::ExprId, TypeRef)> {
    let frag = match code_store.get_expr(bf.code_handle) {
        Ok(f) => std::sync::Arc::clone(f),
        Err(e) => {
            let d = elab.emit_error(
                pat_span,
                Some(2503),
                format!("TuplePatternView invalid code fragment: {e}"),
            );
            return Err(ElabError::Failed(d));
        }
    };
    if let Err(e) = session.validate_all_ports_bound(code_store, elab.pool(), bf) {
        let d = elab.emit_error(pat_span, Some(2503), format!("{e}"));
        return Err(ElabError::Failed(d));
    }

    let mut port_args: SmallVec<[body_ir::PortBinding; 4]> =
        SmallVec::with_capacity(bf.port_bindings.len());
    let mut frag_local_to_caller: SmallVec<[(body_ir::LocalIdx, body_ir::LocalIdx, TypeRef); 4]> =
        SmallVec::new();
    for &(port_sym, bind_id) in &bf.port_bindings {
        let Some(b) = session.bindings.get(bind_id as usize) else {
            let d = elab.emit_error(
                pat_span,
                Some(2503),
                format!("TuplePatternView references unknown binding id {bind_id}"),
            );
            return Err(ElabError::Failed(d));
        };
        let Some(caller_local) = b.emitted_local else {
            let d = elab.emit_error(
                pat_span,
                Some(2503),
                format!("TuplePatternView references binding {bind_id} before it has been emitted"),
            );
            return Err(ElabError::Failed(d));
        };
        port_args.push(body_ir::PortBinding {
            port: port_sym,
            local: caller_local,
        });
        if let Some(pe) = frag.ports.iter().find(|p| p.name == port_sym) {
            frag_local_to_caller.push((pe.fragment_local, caller_local, b.ty));
        }
    }

    let spliced_e = match comptime_vm::splice_body_fragment(&mut elab.body, &frag, &port_args, span)
    {
        Ok(e) => e,
        Err(e) => {
            let d = elab.emit_error(
                pat_span,
                Some(2402),
                format!("TuplePatternView fragment splice failed: {e}"),
            );
            return Err(ElabError::Failed(d));
        }
    };
    while elab.locals.slots.len() < elab.body.local_count() {
        elab.locals.push_slot(crate::locals::LocalSlot::new(
            TypeRef::from_closed(TermId::ANY_TYPE),
            LocalSlotFlags::SYNTHETIC,
            crate::locals::NO_HIR_LOCAL,
            OptSymId::NONE,
        ));
    }

    // Remap any fragment-local reachability atoms onto the bound caller locals.
    let mut res_ty = bf.result_ty;
    if res_ty.env != fcu::RuntimeEnvId::EMPTY {
        let mut atoms = elab.pool().env_atoms(res_ty.env);
        let mut remapped = false;
        for atom in atoms.iter_mut() {
            if let semantic_pool::RuntimeAtomKind::Local { slot, .. } = atom.as_entry() {
                if let Some(&(_, caller_loc, _)) = frag_local_to_caller
                    .iter()
                    .find(|&&(fl, _, _)| fl.0 == slot)
                {
                    *atom = semantic_pool::RuntimeAtom::local(elab.owner_decl.0, caller_loc.0);
                    remapped = true;
                }
            }
        }
        if remapped {
            res_ty.env = elab.intern_runtime_env(&atoms);
        }
    } else if !frag_local_to_caller.is_empty()
        && matches!(
            elab.pool().view(res_ty.core),
            TermData::Optional(_)
                | TermData::Tuple(_)
                | TermData::NormalForm { .. }
                | TermData::Primitive(Primitive::Str)
        )
    {
        // Preserve caller env when projecting through a borrowed subject/tuple handle.
        let mut env_atoms: SmallVec<[semantic_pool::RuntimeAtom; 4]> = SmallVec::new();
        for &(_, _, cty) in &frag_local_to_caller {
            if cty.env != fcu::RuntimeEnvId::EMPTY {
                for a in elab.pool().env_atoms(cty.env) {
                    if !env_atoms.contains(&a) {
                        env_atoms.push(a);
                    }
                }
            }
        }
        if !env_atoms.is_empty() {
            res_ty.env = elab.intern_runtime_env(&env_atoms);
        }
    }

    Ok((spliced_e, res_ty))
}

#[allow(clippy::too_many_arguments)]
fn tpv_emit_preparation(
    elab: &mut UnitElab<'_, '_, '_>,
    arena: &comptime_vm::ComptimeArena,
    code_store: &comptime_vm::CodeStore,
    session: &mut comptime_vm::TuplePatternSession,
    prep_val: comptime_vm::ComptimeVal,
    mut cur_pat: PatId,
    pat_span: SourceSpan,
    span: SourceRange,
) -> ElabResult<PatId> {
    let Some(fields) = tpv_read_struct_fields(arena, elab.pool(), prep_val) else {
        let d = elab.emit_error(
            pat_span,
            Some(2503),
            "TuplePatternView hook returned malformed `MatchPreparation` value",
        );
        return Err(ElabError::Failed(d));
    };
    if fields.len() < 2 {
        return Ok(cur_pat);
    }
    let prep_sid = tpv_read_u64_field(arena, elab.pool(), fields[0]).unwrap_or(0);
    let steps = tpv_read_u32_list(arena, elab.pool(), fields[1]).unwrap_or_default();
    if steps.is_empty() {
        return Ok(cur_pat);
    }
    if let Err(e) = session.validate_session(prep_sid, "MatchPreparation") {
        let d = elab.emit_error(pat_span, Some(2503), format!("{e}"));
        return Err(ElabError::Failed(d));
    }

    let wild = elab.body.pat_wild(span);
    for step_id in steps {
        let Some(step_entry) = session.prep_steps.get_mut(step_id as usize) else {
            let d = elab.emit_error(
                pat_span,
                Some(2503),
                format!("TuplePatternView: unknown MatchPreparation step {step_id}"),
            );
            return Err(ElabError::Failed(d));
        };
        if step_entry.emitted {
            let d = elab.emit_error(
                pat_span,
                Some(2503),
                format!(
                    "TuplePatternView: MatchPreparation step {step_id} cannot be emitted twice"
                ),
            );
            return Err(ElabError::Failed(d));
        }
        step_entry.emitted = true;
        let step_kind = step_entry.kind.clone();
        match step_kind {
            comptime_vm::TuplePrepStepKind::Bind {
                binding_id,
                frag_handle,
            } => {
                let bf = session
                    .bound_fragments
                    .get(frag_handle as usize)
                    .cloned()
                    .ok_or_else(|| {
                        let d = elab.emit_error(
                            pat_span,
                            Some(2503),
                            format!("TuplePatternView: missing ExprCode handle {frag_handle}"),
                        );
                        ElabError::Failed(d)
                    })?;
                let (e_q, q_ty) =
                    tpv_splice_bound_fragment(elab, code_store, session, &bf, pat_span, span)?;
                let loc = elab.alloc_local(
                    q_ty,
                    LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
                    crate::locals::NO_HIR_LOCAL,
                    OptSymId::NONE,
                );
                if let Some(b) = session.bindings.get_mut(binding_id as usize) {
                    b.ty = q_ty;
                    b.emitted_local = Some(loc);
                }
                let bind_pat = elab.body.pat_binding(loc, wild, span);
                cur_pat = elab.body.pat_then(cur_pat, e_q, bind_pat, span);
            }
            comptime_vm::TuplePrepStepKind::TryBind {
                binding_id,
                frag_handle,
            } => {
                let bf = session
                    .bound_fragments
                    .get(frag_handle as usize)
                    .cloned()
                    .ok_or_else(|| {
                        let d = elab.emit_error(
                            pat_span,
                            Some(2503),
                            format!("TuplePatternView: missing ExprCode handle {frag_handle}"),
                        );
                        ElabError::Failed(d)
                    })?;
                let (e_q, q_ty) =
                    tpv_splice_bound_fragment(elab, code_store, session, &bf, pat_span, span)?;
                let inner_core = match elab.pool().view(q_ty.core) {
                    TermData::Optional(inner) => inner,
                    _ => {
                        let d = elab.emit_error(
                            pat_span,
                            Some(2503),
                            "TuplePatternView `try_bind` requires an optional `?T` expression",
                        );
                        return Err(ElabError::Failed(d));
                    }
                };
                let inner_ty = TypeRef::new(inner_core, q_ty.env);
                let loc = elab.alloc_local(
                    inner_ty,
                    LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
                    crate::locals::NO_HIR_LOCAL,
                    OptSymId::NONE,
                );
                if let Some(b) = session.bindings.get_mut(binding_id as usize) {
                    b.ty = inner_ty;
                    b.emitted_local = Some(loc);
                }
                let bind_pat = elab.body.pat_binding(loc, wild, span);
                let opt_pat = elab.body.pat_optional_present(bind_pat, span);
                cur_pat = elab.body.pat_then(cur_pat, e_q, opt_pat, span);
            }
            comptime_vm::TuplePrepStepKind::Test { frag_handle } => {
                let bf = session
                    .bound_fragments
                    .get(frag_handle as usize)
                    .cloned()
                    .ok_or_else(|| {
                        let d = elab.emit_error(
                            pat_span,
                            Some(2503),
                            format!("TuplePatternView: missing ExprCode handle {frag_handle}"),
                        );
                        ElabError::Failed(d)
                    })?;
                let (e_q, _) =
                    tpv_splice_bound_fragment(elab, code_store, session, &bf, pat_span, span)?;
                cur_pat = elab.body.pat_guard(cur_pat, e_q, span);
            }
        }
    }
    Ok(cur_pat)
}

#[allow(clippy::too_many_arguments)]
fn tpv_invoke_hook(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    hook_decl: DeclId,
    matched_impl_args: &[TermId],
    hook_args: &[comptime_vm::ComptimeVal],
    code_store: &mut comptime_vm::CodeStore,
    arena: &mut comptime_vm::ComptimeArena,
    session: &mut Option<comptime_vm::TuplePatternSession>,
    pat_span: SourceSpan,
    hook_label: &str,
) -> ElabResult<comptime_vm::ComptimeVal> {
    let mut vm_diags = Vec::new();
    let call_res = {
        let mut host =
            comptime_vm::FcuComptimeHost::with_services(elab.pt, exec, &exec.comptime_services);
        let mut vm = comptime_vm::ComptimeVm::new(
            &mut host,
            elab.unit,
            comptime_vm::VmBudget::default(),
            &mut elab.staged_synth,
            &mut vm_diags,
        );
        std::mem::swap(&mut vm.code_store, code_store);
        std::mem::swap(&mut vm.arena, arena);
        vm.tuple_pattern_session = session.take();
        let has_ty_args = !matched_impl_args.is_empty();
        if has_ty_args {
            let ta: SmallVec<[TermId; 4]> = matched_impl_args.iter().copied().collect();
            vm.push_call_type_args(hook_decl, ta);
        }
        let res = vm.call_decl_val(hook_decl, hook_args);
        if has_ty_args {
            vm.pop_call_type_args();
        }
        *session = vm.tuple_pattern_session.take();
        std::mem::swap(&mut vm.arena, arena);
        std::mem::swap(&mut vm.code_store, code_store);
        res
    };

    let mut first_err = None;
    for d in vm_diags {
        let diag_span = if d.span != body_ir::SourceRange::DUMMY
            && (d.span.start > 0 || d.span.end > 0)
            && d.span.start <= d.span.end
        {
            SourceSpan::new(d.span.start, d.span.end)
        } else {
            pat_span
        };
        match d.severity {
            comptime_vm::DiagnosticSeverity::Error => {
                let id = elab.emit_error(diag_span, Some(2503), d.message);
                if first_err.is_none() {
                    first_err = Some(id);
                }
            }
            comptime_vm::DiagnosticSeverity::Warning => {
                elab.emit_warning(diag_span, Some(2503), d.message);
            }
            comptime_vm::DiagnosticSeverity::Note => {
                elab.pt.fcu.diags.emit(
                    elab.unit,
                    elab.file,
                    diag_span,
                    fcu::Severity::Note,
                    None,
                    d.message,
                );
            }
        }
    }
    if let Some(id) = first_err {
        return Err(ElabError::Failed(id));
    }
    match call_res {
        Ok(v) => Ok(v),
        Err(e) => {
            let d = elab.emit_error(
                pat_span,
                Some(2503),
                format!("TuplePatternView `{hook_label}` failed: {e}"),
            );
            Err(ElabError::Failed(d))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn try_elaborate_tuple_pattern_view(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    pat_id: OwnedPatId,
    elems: &[OwnedPatId],
    scrutinee_ty: TypeRef,
    mutable: bool,
    pat_span: SourceSpan,
    span: SourceRange,
) -> ElabResult<Option<ElabPattern>> {
    let Some(tpv_trait) = elab.pt.fcu.protocols.tuple_pattern_trait else {
        return Ok(None);
    };
    let (Some(cb_decl), Some(ps_decl), Some(pi_decl), Some(prefix_decl)) = (
        elab.pt.fcu.protocols.code_binding_type,
        elab.pt.fcu.protocols.pattern_shape_type,
        elab.pt.fcu.protocols.pattern_input_type,
        elab.pt.fcu.protocols.tuple_pattern_prefix_type,
    ) else {
        return Ok(None);
    };

    let Some((_imp_d, hdr, matched, begin_m)) = find_protocol_impl(
        exec,
        elab,
        tpv_trait,
        scrutinee_ty.core,
        false,
        "tuple_pattern_view_begin",
    ) else {
        return Ok(None);
    };
    let Some(next_m) = find_impl_method(elab, &hdr, "tuple_pattern_view_next") else {
        return Ok(None);
    };
    let Some(finish_m) = find_impl_method(elab, &hdr, "tuple_pattern_view_finish") else {
        return Ok(None);
    };

    // 1. Stabilize the scrutinee once without moving or copying it.
    let s_loc = elab.alloc_local(
        scrutinee_ty,
        LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
        crate::locals::NO_HIR_LOCAL,
        OptSymId::NONE,
    );
    let wild = elab.body.pat_wild(span);
    let mut cur_pat = elab.body.pat_observe(s_loc, wild, span);

    // 2. Classify all sub-pattern slots up front (read-only `PatternInput` table).
    let pat_inputs: Vec<comptime_vm::TuplePatternInputEntry> = elems
        .iter()
        .map(|&ep| classify_tuple_pattern_input(exec, elab, file, ep))
        .collect();

    let mut code_store = comptime_vm::CodeStore::new();
    let mut arena = comptime_vm::ComptimeArena::new(comptime_vm::DEFAULT_MAX_ARENA_BYTES);
    let mut session = comptime_vm::TuplePatternSession::new(pat_inputs);
    let session_id = session.session_id;
    let subj_sym = elab.intern_sym("__tpv_subject");
    let subj_bind_id =
        session.register_emitted_binding(scrutinee_ty, OptSymId::some(subj_sym), s_loc);

    let tid = elab.tid();
    let cb_self_ty = elab.pool().intern_term(
        tid,
        &semantic_pool::TermKey::Nominal {
            decl: cb_decl,
            args: &[scrutinee_ty.core],
        },
    );
    let cb_any_ty = elab.pool().intern_term(
        tid,
        &semantic_pool::TermKey::Nominal {
            decl: cb_decl,
            args: &[TermId::ANY_TYPE],
        },
    );
    let prefix_ty = elab.pool().intern_term(
        tid,
        &semantic_pool::TermKey::Nominal {
            decl: prefix_decl,
            args: &[scrutinee_ty.core],
        },
    );
    let ps_ty = elab.pool().intern_term(
        tid,
        &semantic_pool::TermKey::Nominal {
            decl: ps_decl,
            args: &[],
        },
    );
    let pi_ty = elab.pool().intern_term(
        tid,
        &semantic_pool::TermKey::Nominal {
            decl: pi_decl,
            args: &[],
        },
    );
    let list_cb_any_ty = elab
        .pt
        .fcu
        .protocols
        .list_nf_decl
        .map(|ld| {
            elab.pool().intern_term(
                tid,
                &semantic_pool::TermKey::NormalForm {
                    head: ld,
                    sort: semantic_pool::Sort::Type,
                    args: &[cb_any_ty],
                },
            )
        })
        .unwrap_or(TermId::ANY_TYPE);

    let make_binding_val = |arena: &mut comptime_vm::ComptimeArena,
                            pool: &semantic_pool::SemanticPool,
                            ty: TermId,
                            name_sym: semantic_pool::SymId,
                            bid: u32|
     -> comptime_vm::ComptimeVal {
        let sym_t = pool.intern_term(tid, &semantic_pool::TermKey::ValSymbol(name_sym));
        let sid_v = arena.from_u64(session_id).expect("arena session u64");
        let bid_v = arena.from_u64(bid as u64).expect("arena binding u32");
        arena
            .alloc_struct(
                ty,
                fcu::OptDeclId::some(cb_decl),
                vec![
                    comptime_vm::ComptimeVal::term(sym_t),
                    comptime_vm::ComptimeVal::term(TermId::VAL_FALSE),
                    sid_v,
                    bid_v,
                ],
            )
            .expect("alloc CodeBinding")
    };

    let subj_val = make_binding_val(&mut arena, elab.pool(), cb_self_ty, subj_sym, subj_bind_id);
    let arity_val = arena
        .from_usize(elems.len())
        .expect("alloc tuple pattern arity");

    let mut session_opt = Some(session);

    // 3. Call `tuple_pattern_view_begin(subject, arity)`.
    let start_val = tpv_invoke_hook(
        exec,
        elab,
        begin_m,
        &matched,
        &[subj_val, arity_val],
        &mut code_store,
        &mut arena,
        &mut session_opt,
        pat_span,
        "tuple_pattern_view_begin",
    )?;
    let Some(start_fields) = tpv_read_struct_fields(&arena, elab.pool(), start_val) else {
        let d = elab.emit_error(
            pat_span,
            Some(2503),
            "TuplePatternView `tuple_pattern_view_begin` must return `TuplePatternStart<Plan>`",
        );
        return Err(ElabError::Failed(d));
    };
    if start_fields.len() < 2 {
        let d = elab.emit_error(
            pat_span,
            Some(2503),
            "TuplePatternView `TuplePatternStart` is missing `prepare` or `plan`",
        );
        return Err(ElabError::Failed(d));
    }
    let start_prep = start_fields[0];
    let mut plan_val = start_fields[1];

    cur_pat = tpv_emit_preparation(
        elab,
        &arena,
        &code_store,
        session_opt.as_mut().expect("active tpv session"),
        start_prep,
        cur_pat,
        pat_span,
        span,
    )?;

    // 4. Left-to-right elaboration of each slot `0..elems.len()`.
    let mut prefix_elem_vals: Vec<comptime_vm::ComptimeVal> = Vec::with_capacity(elems.len());
    for (i, &ep) in elems.iter().enumerate() {
        let idx_val = arena.from_usize(i).expect("alloc slot index");
        let elems_list_val = arena
            .alloc_list(list_cb_any_ty, prefix_elem_vals.clone())
            .expect("alloc prefix elements list");
        let prefix_val = arena
            .alloc_struct(
                prefix_ty,
                fcu::OptDeclId::some(prefix_decl),
                vec![subj_val, arity_val, idx_val, elems_list_val],
            )
            .expect("alloc TuplePatternPrefix");

        let shape_idx = session_opt
            .as_ref()
            .and_then(|s| s.pattern_inputs.get(i))
            .map_or(7u32, |e| e.shape_variant_idx);
        let shape_val = arena
            .alloc_enum(ps_ty, fcu::OptDeclId::some(ps_decl), shape_idx, Vec::new())
            .expect("alloc PatternShape");
        let sid_v = arena.from_u64(session_id).expect("alloc session id");
        let iid_v = arena.from_u64(i as u64).expect("alloc input id");
        let item_val = arena
            .alloc_struct(
                pi_ty,
                fcu::OptDeclId::some(pi_decl),
                vec![sid_v, iid_v, shape_val],
            )
            .expect("alloc PatternInput");

        let slot_val = tpv_invoke_hook(
            exec,
            elab,
            next_m,
            &matched,
            &[plan_val, prefix_val, item_val],
            &mut code_store,
            &mut arena,
            &mut session_opt,
            pat_span,
            "tuple_pattern_view_next",
        )?;
        let Some(slot_fields) = tpv_read_struct_fields(&arena, elab.pool(), slot_val) else {
            let d = elab.emit_error(
                pat_span,
                Some(2503),
                "TuplePatternView `tuple_pattern_view_next` must return `TuplePatternSlot<Plan>`",
            );
            return Err(ElabError::Failed(d));
        };
        if slot_fields.len() < 3 {
            let d = elab.emit_error(
                pat_span,
                Some(2503),
                "TuplePatternView `TuplePatternSlot` is missing `prepare`, `value`, or `next_plan`",
            );
            return Err(ElabError::Failed(d));
        }
        let slot_prep = slot_fields[0];
        let slot_expr_code = slot_fields[1];
        let next_plan = slot_fields[2];

        cur_pat = tpv_emit_preparation(
            elab,
            &arena,
            &code_store,
            session_opt.as_mut().expect("active tpv session"),
            slot_prep,
            cur_pat,
            pat_span,
            span,
        )?;

        // Unpack `ExprCode` (`raw_ctx, raw_result_type, raw_span, raw_session, raw_handle`).
        let Some(ec_fields) = tpv_read_struct_fields(&arena, elab.pool(), slot_expr_code) else {
            let d = elab.emit_error(
                pat_span,
                Some(2503),
                "TuplePatternView `TuplePatternSlot.value` must be a live `meta.ExprCode`",
            );
            return Err(ElabError::Failed(d));
        };
        if ec_fields.len() < 5 {
            let d = elab.emit_error(
                pat_span,
                Some(2503),
                "TuplePatternView `TuplePatternSlot.value` is not a live `ExprCode`",
            );
            return Err(ElabError::Failed(d));
        }
        let ec_sid = tpv_read_u64_field(&arena, elab.pool(), ec_fields[3]).unwrap_or(0);
        let ec_hid = tpv_read_u64_field(&arena, elab.pool(), ec_fields[4]).unwrap_or(0) as u32;
        let bf = {
            let sess = session_opt.as_ref().expect("active tpv session");
            match sess.get_bound_fragment(ec_sid, ec_hid) {
                Ok(bf) => bf.clone(),
                Err(e) => {
                    let d = elab.emit_error(pat_span, Some(2503), format!("{e}"));
                    return Err(ElabError::Failed(d));
                }
            }
        };

        let (val_expr, elem_ty) = tpv_splice_bound_fragment(
            elab,
            &code_store,
            session_opt.as_ref().expect("active tpv session"),
            &bf,
            pat_span,
            span,
        )?;

        // Stabilize element `ei: Ti` once and keep its handle in `prefix.elements[i]` even if
        // the user wrote `_`.
        let ei_sym = elab.intern_sym(&format!("__tpv_elem_{i}"));
        let ei_loc = elab.alloc_local(
            elem_ty,
            LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
            crate::locals::NO_HIR_LOCAL,
            OptSymId::some(ei_sym),
        );
        let ei_bind_id = session_opt
            .as_mut()
            .expect("active tpv session")
            .register_emitted_binding(elem_ty, OptSymId::some(ei_sym), ei_loc);
        let ei_binding_val =
            make_binding_val(&mut arena, elab.pool(), cb_any_ty, ei_sym, ei_bind_id);

        let sub_el = elaborate_pattern(exec, elab, file, ep, elem_ty, mutable)?;
        let observed_sub = elab.body.pat_observe(ei_loc, sub_el.pat_id, span);
        cur_pat = elab.body.pat_then(cur_pat, val_expr, observed_sub, span);

        prefix_elem_vals.push(ei_binding_val);
        plan_val = next_plan;
    }

    // 5. Call `tuple_pattern_view_finish(plan, final_prefix)` and emit its preparation steps.
    let final_idx_val = arena
        .from_usize(elems.len())
        .expect("alloc final prefix index");
    let final_elems_list = arena
        .alloc_list(list_cb_any_ty, prefix_elem_vals)
        .expect("alloc final prefix elements");
    let final_prefix_val = arena
        .alloc_struct(
            prefix_ty,
            fcu::OptDeclId::some(prefix_decl),
            vec![subj_val, arity_val, final_idx_val, final_elems_list],
        )
        .expect("alloc final TuplePatternPrefix");

    let finish_prep = tpv_invoke_hook(
        exec,
        elab,
        finish_m,
        &matched,
        &[plan_val, final_prefix_val],
        &mut code_store,
        &mut arena,
        &mut session_opt,
        pat_span,
        "tuple_pattern_view_finish",
    )?;
    cur_pat = tpv_emit_preparation(
        elab,
        &arena,
        &code_store,
        session_opt.as_mut().expect("active tpv session"),
        finish_prep,
        cur_pat,
        pat_span,
        span,
    )?;

    Ok(Some(ElabPattern::approx(
        cur_pat,
        PaPattern::Case {
            id: 0x9000_0000 | (pat_id.0 & 0x7FFF_FFFF),
            is_predicate: true,
            payload_ty: None,
            payload: Box::new(PaPattern::Wild),
        },
    )))
}
