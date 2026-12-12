//! Bidirectional HIR -> flat SoA [`body_ir::BodyIr`] expression elaborator.
//!
//! Operates strictly inside stack-local [`UnitElab<'pt, 'fcu, 'bump>`] with ZERO `Checker`,
//! ZERO `nir::Package`, ZERO `prepare_required_root`, and 100% unit-local [`LocalUndoLog`]
//! rollback for speculative trials and occurrence-typing branches.

use std::sync::Arc;

use body_ir::{
    AnalUnitId, ArgumentPassing, BodyFlags, BodyIrBuilder, CallArgument, CaptureSpec,
    ContractBoundary, ErrorConversion, ExprId, FloatOp, FunctionPhase, IntegerOp, LocalIdx,
    MatchArmRef, MemSpecUnaryOp, PredicateKind, PredicateRole, SafetyLevel, SourceRange,
};
use comptime_vm::{
    ComptimeVm, FcuComptimeHost, VmBudget, VmVal, decode_nominal_fields, decode_nominal_variants,
};
use fcu::{
    DeclFlags, DeclId, DeclKind, ElabError, ElabResult, GlobalRuntimeOrigin, OptDeclId, OptSymId,
    OptTermId, PerThread, Sort, SourceSpan, TermId, TypeRef,
};

/// Canonical intrinsic family marker for `target.*'intrinsic` and `std.asm.X86.*'intrinsic` ops.
pub const TARGET_INTRINSIC_FAMILY_ID: u32 = 0x494E_5452; // "INTR"

/// Canonical intrinsic family marker for `.op'builtin` compiler operations.
pub const BUILTIN_OP_FAMILY_ID: u32 = 0x4249_4C54; // "BILT"

use fcu_ptc::{Budget as PtcBudget, FcuPtcWorld, Formula, QueryOutcome};
use fcu_tyres::{
    Budget as TyBudget, CapabilityEnv, FcuPtcAdapter, ImplQueryContext, ImplSelection, QueryPhase,
    UnifyOptions, collect_unresolved_metas, decode_decl_slice, decode_param_decls, freeze_type_ref,
    resolve_inherent_members, select_impl_driving, unify_with_ptc,
};
use pattern_automata::MatchArm as PaMatchArm;
use semantic_pool::{Primitive, RuntimeAtom, TermData, TermKey, subst_term};
use smallvec::SmallVec;

use crate::cmtt_elab::{
    elaborate_code_pattern_quote, elaborate_code_quote, elaborate_code_splice,
    eval_code_producing_comptime_call, resolve_expr_code_handle, resolve_expr_code_handle_in,
};
use crate::executor::FcuElabExecutor;
use crate::hir_repr::{
    OwnedArg, OwnedBinOp, OwnedBlock, OwnedBodyId, OwnedCondArm, OwnedExprId, OwnedExprKind,
    OwnedFileHir, OwnedLit, OwnedObjectEntry, OwnedPatId, OwnedPatternArm, OwnedPatternKind,
    OwnedUnOp,
};
use crate::locals::LocalSlotFlags;
use crate::norm_cont::{
    DeferredGoalKind, DeferredResidual, DeferredResidualKind, GoalId, WaitKey,
    term_contains_symbolic_binder,
};
use crate::open_fn::{
    apply_decide_alloc_err, canonicalize_and_intern_open_instance, is_default_allocator_term,
};
use crate::patterns::{compile_match_plan, elaborate_pattern};
use crate::sigs::{
    TypeEvalScope, eval_type_expr, lookup_module_or_prelude_export, resolve_expr_to_decl,
};
use crate::undo::{AttemptMode, UnitModalFlags};
use crate::unit_elab::{CaptureFrame, ControlFrame, UnitElab};

/// Elaborate an [`OwnedBodyId`] inside an active [`UnitElab`], returning the root [`ExprId`].
pub fn elaborate_body_in_unit(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    body_id: OwnedBodyId,
) -> ElabResult<ExprId> {
    if body_id.is_none() {
        return Ok(elab.emit_void_unit(SourceSpan::DUMMY));
    }
    let body = file.body(body_id);
    let expected = elab
        .expected_return_ty
        .map(|e| unwrap_computation(elab.pool(), e));
    let (root, ty) = elaborate_expr(exec, elab, file, body.value, expected)?;
    let (coerced, coerced_ty) = coerce_to_expected_wrapper(
        elab,
        root,
        ty,
        expected,
        UnitElab::to_range(file.expr(body.value).span),
    );
    if let Some(exp) = expected {
        let null_mismatch = matches!(elab.pool().view(coerced_ty.core), TermData::Optional(_))
            && exp.core != TermId::ANY_TYPE
            && !matches!(
                elab.pool().view(exp.core),
                TermData::Optional(_)
                    | TermData::Bound { .. }
                    | TermData::Rigid { .. }
                    | TermData::NormalForm { .. }
                    | TermData::AssociatedType { .. }
                    | TermData::FieldType { .. }
                    | TermData::ComptimeCall { .. }
            );
        if !elab.undo.in_speculative_probe()
            && exp.core != TermId::ANY_TYPE
            && exp.core != TermId::VOID
            && coerced_ty.core != TermId::ANY_TYPE
            && coerced_ty.core != TermId::NEVER
            && !crate::sigs::term_contains_any_marker(elab.pool(), exp.core, 0)
            && (null_mismatch
                || !crate::sigs::term_contains_any_marker(elab.pool(), coerced_ty.core, 0))
            && !matches!(
                elab.pool().view(coerced_ty.core),
                TermData::Primitive(Primitive::Integer | Primitive::Float)
            )
        {
            unify_expected(elab, coerced_ty, exp, file.expr(body.value).span)?;
        }
    }
    Ok(coerced)
}

/// Unwrap an outer algebraic effect `Computation { result, .. }` to its underlying result type so
/// error-handling and value coercion operate strictly on the result/error ABI without contaminating
/// `ErrorWrap` with an outer `Computation` wrapper.
fn unwrap_computation(pool: &semantic_pool::SemanticPool, tr: TypeRef) -> TypeRef {
    let mut cur = tr.core;
    for _ in 0..8 {
        match pool.view(cur) {
            TermData::Computation { result, .. } => cur = result,
            _ => break,
        }
    }
    TypeRef::new(cur, tr.env)
}

fn optional_nesting_depth(pool: &semantic_pool::SemanticPool, mut term: TermId) -> u32 {
    let mut d = 0u32;
    while let TermData::Optional(inner) = pool.view(term) {
        d += 1;
        term = inner;
        if d > 32 {
            break;
        }
    }
    d
}

/// Check whether a concrete payload type `src` can be implicitly wrapped into `dst`
/// (`T -> ?T`, `T -> !E T`, etc.) without silently hiding an inner type mismatch.
fn can_coerce_payload(
    pool: &semantic_pool::SemanticPool,
    src: TermId,
    dst: TermId,
    depth: u32,
) -> bool {
    if depth > 8 || src == dst {
        return true;
    }
    let is_flex = |t: TermId| {
        t == TermId::ANY_TYPE
            || t == TermId::NEVER
            || matches!(
                pool.view(t),
                TermData::Bound { .. }
                    | TermData::Rigid { .. }
                    | TermData::NormalForm { .. }
                    | TermData::AssociatedType { .. }
                    | TermData::FieldType { .. }
                    | TermData::ComptimeCall { .. }
                    | TermData::Lift(_)
                    | TermData::Primitive(Primitive::Integer | Primitive::Float)
            )
    };
    if is_flex(src) || is_flex(dst) {
        return true;
    }
    match (pool.view(src), pool.view(dst)) {
        (TermData::Optional(s), TermData::Optional(d)) => can_coerce_payload(pool, s, d, depth + 1),
        (_, TermData::Optional(d)) => can_coerce_payload(pool, src, d, depth + 1),
        (TermData::ErrorResult { result: sr, .. }, TermData::ErrorResult { result: dr, .. }) => {
            can_coerce_payload(pool, sr, dr, depth + 1)
        }
        (_, TermData::ErrorResult { result: dr, .. }) => {
            can_coerce_payload(pool, src, dr, depth + 1)
        }
        (TermData::Pointer(s), TermData::Pointer(d)) => can_coerce_payload(pool, s, d, depth + 1),
        (TermData::Tuple(ss), TermData::Tuple(ds)) => {
            ss.len() == ds.len()
                && ss
                    .into_iter()
                    .zip(ds.into_iter())
                    .all(|(s, d)| can_coerce_payload(pool, s, d, depth + 1))
        }
        (TermData::Nominal { decl: d1, args: a1 }, TermData::Nominal { decl: d2, args: a2 }) => {
            d1 == d2
                && a1.len() == a2.len()
                && a1
                    .into_iter()
                    .zip(a2.into_iter())
                    .all(|(s, d)| can_coerce_payload(pool, s, d, depth + 1))
        }
        (
            TermData::Function { .. }
            | TermData::PureFunction(_)
            | TermData::UnsafeFunction(_)
            | TermData::AbiFunction { .. }
            | TermData::Closure { .. }
            | TermData::ContextualClosure { .. },
            TermData::Function { .. }
            | TermData::PureFunction(_)
            | TermData::UnsafeFunction(_)
            | TermData::AbiFunction { .. }
            | TermData::Closure { .. }
            | TermData::ContextualClosure { .. },
        ) => true,
        (_, TermData::TraitObject { .. }) => true,
        _ => false,
    }
}

/// Implicit Flurry success / presence coercion (`T -> ?T`, `?T -> ??T`, and `T -> !E T`) at return sites,
/// body tails, and branch joins.
pub(crate) fn coerce_to_expected_wrapper(
    elab: &mut UnitElab<'_, '_, '_>,
    expr: ExprId,
    ty: TypeRef,
    expected: Option<TypeRef>,
    range: SourceRange,
) -> (ExprId, TypeRef) {
    let Some(raw_exp) = expected else {
        return (expr, ty);
    };
    let exp = unwrap_computation(elab.pool(), raw_exp);
    if ty.core == TermId::NEVER || ty.core == exp.core || exp.core == TermId::ANY_TYPE {
        return (expr, ty);
    }
    match elab.pool().view(exp.core) {
        TermData::Optional(inner) => {
            let exp_depth = optional_nesting_depth(elab.pool(), exp.core);
            let ty_depth = optional_nesting_depth(elab.pool(), ty.core);
            if ty_depth < exp_depth && can_coerce_payload(elab.pool(), ty.core, inner, 0) {
                let inner_e = if inner != ty.core
                    && matches!(
                        elab.pool().view(inner),
                        TermData::Optional(_) | TermData::ErrorResult { .. }
                    ) {
                    coerce_to_expected_wrapper(
                        elab,
                        expr,
                        ty,
                        Some(TypeRef::new(inner, exp.env)),
                        range,
                    )
                    .0
                } else {
                    expr
                };
                return (elab.body.emit_optional_present(inner_e, exp, range), exp);
            }
        }
        TermData::ErrorResult { errors, result } if !errors.is_empty() => {
            match elab.pool().view(ty.core) {
                TermData::ErrorResult {
                    errors: src_errs,
                    result: src_res,
                } => {
                    let is_symbolic_err = |pool: &semantic_pool::SemanticPool, e: TermId| -> bool {
                        e == TermId::ANY_TYPE
                            || matches!(
                                pool.view(e),
                                TermData::Rigid { .. }
                                    | TermData::Bound { .. }
                                    | TermData::AssociatedType { .. }
                                    | TermData::FieldType { .. }
                                    | TermData::ComptimeCall { .. }
                            )
                    };
                    let dst_has_symbolic = errors.iter().any(|e| is_symbolic_err(elab.pool(), *e));
                    let all_covered = dst_has_symbolic
                        || src_errs
                            .iter()
                            .all(|se| errors.contains(se) || is_symbolic_err(elab.pool(), *se));
                    if all_covered && can_coerce_payload(elab.pool(), src_res, result, 0) {
                        return (
                            elab.body.emit_error_convert(
                                body_ir::ErrorConversion::Embed,
                                expr,
                                exp,
                                range,
                            ),
                            exp,
                        );
                    }
                }
                TermData::DeferredErrorResult { .. } => {}
                _ => {
                    if can_coerce_payload(elab.pool(), ty.core, result, 0) {
                        let inner_e = if result != ty.core
                            && matches!(elab.pool().view(result), TermData::Optional(_))
                        {
                            coerce_to_expected_wrapper(
                                elab,
                                expr,
                                ty,
                                Some(TypeRef::new(result, exp.env)),
                                range,
                            )
                            .0
                        } else {
                            expr
                        };
                        return (
                            elab.body.emit_error_convert(
                                body_ir::ErrorConversion::Success,
                                inner_e,
                                exp,
                                range,
                            ),
                            exp,
                        );
                    }
                }
            }
        }
        _ => {}
    }
    (expr, ty)
}

/// Core bidirectional expression elaborator emitting flat SoA `BodyIr` instructions.
pub fn elaborate_expr(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
    expected: Option<TypeRef>,
) -> ElabResult<(ExprId, TypeRef)> {
    const MAX_ELAB_EXPR_DEPTH: u32 = 512;
    if elab.expr_depth >= MAX_ELAB_EXPR_DEPTH {
        let span = if expr_id.is_none() {
            SourceSpan::DUMMY
        } else {
            file.expr(expr_id).span
        };
        let diag = elab.emit_error(
            span,
            Some(2290),
            format!("expression nesting depth exceeded limit ({MAX_ELAB_EXPR_DEPTH})"),
        );
        return Err(ElabError::Failed(diag));
    }
    elab.expr_depth += 1;
    let res = elaborate_expr_guarded(exec, elab, file, expr_id, expected);
    elab.expr_depth -= 1;
    res
}

fn elaborate_expr_guarded(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
    expected: Option<TypeRef>,
) -> ElabResult<(ExprId, TypeRef)> {
    if expr_id.is_none() {
        let ty = TypeRef::from_closed(TermId::VOID);
        let e = elab.body.emit_unit(ty, SourceRange::DUMMY);
        return Ok((e, ty));
    }

    let expr = file.expr(expr_id);
    let span = expr.span;
    let range = UnitElab::to_range(span);

    match &expr.kind {
        OwnedExprKind::Unit => {
            let ty = TypeRef::from_closed(TermId::VOID);
            let e = elab.body.emit_unit(ty, range);
            Ok((e, ty))
        }
        OwnedExprKind::Null => {
            let ty = match expected {
                Some(exp) if matches!(elab.pool().view(exp.core), TermData::Optional(_)) => exp,
                Some(exp) => match elab.pool().view(exp.core) {
                    TermData::ErrorResult { result, .. }
                        if matches!(elab.pool().view(result), TermData::Optional(_)) =>
                    {
                        TypeRef::new(result, exp.env)
                    }
                    _ => {
                        let inner = TermId::ANY_TYPE;
                        TypeRef::from_closed(
                            elab.pool()
                                .intern_term(elab.tid(), &TermKey::Optional(inner)),
                        )
                    }
                },
                None => {
                    let inner = TermId::ANY_TYPE;
                    TypeRef::from_closed(
                        elab.pool()
                            .intern_term(elab.tid(), &TermKey::Optional(inner)),
                    )
                }
            };
            let e = elab.body.emit_optional_absent(ty, range);
            Ok((e, ty))
        }
        OwnedExprKind::Undefined => {
            let ty = expected.unwrap_or(TypeRef::from_closed(TermId::VOID));
            let e = elab.body.emit_unit(ty, range);
            Ok((e, ty))
        }
        OwnedExprKind::Lit(lit) => elaborate_literal(exec, elab, lit, expected, range),
        OwnedExprKind::LiteralConversion { literal, suffix } => {
            let lit_kind_is_int = matches!(
                file.expr(*literal).kind,
                OwnedExprKind::Lit(OwnedLit::Integer(_))
            );
            let lit_kind_is_float = matches!(
                file.expr(*literal).kind,
                OwnedExprKind::Lit(OwnedLit::Float(_))
            );
            if let Some(prim) = crate::ingest::builtin_name_to_primitive(suffix) {
                let prim_is_int = matches!(
                    prim,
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
                        | Primitive::Usize
                );
                let prim_is_float = matches!(
                    prim,
                    Primitive::F16 | Primitive::Bf16 | Primitive::F32 | Primitive::F64
                );
                if (lit_kind_is_int && (prim_is_int || prim_is_float))
                    || (lit_kind_is_float && prim_is_float)
                {
                    let t = elab
                        .pool()
                        .intern_term(elab.tid(), &TermKey::Primitive(prim));
                    let suffix_ty = TypeRef::from_closed(t);
                    if lit_kind_is_int && prim_is_float {
                        if let OwnedExprKind::Lit(OwnedLit::Integer(raw)) =
                            &file.expr(*literal).kind
                        {
                            let clean = raw.replace('_', "");
                            if let Ok(v) = clean.parse::<f64>() {
                                let e = if prim == Primitive::F32 {
                                    elab.body
                                        .emit_lit_f32((v as f32).to_bits(), suffix_ty, range)
                                } else {
                                    elab.body.emit_lit_f64(v.to_bits(), suffix_ty, range)
                                };
                                return Ok((e, suffix_ty));
                            }
                            let sym = elab.intern_sym(&clean);
                            let e = elab.body.emit_lit_pending_num(
                                true,
                                clean.starts_with('-'),
                                sym,
                                suffix_ty,
                                range,
                            );
                            return Ok((e, suffix_ty));
                        }
                    }
                    return elaborate_expr(exec, elab, file, *literal, Some(suffix_ty));
                }
            }

            // Custom literal suffix: resolve `LiteralInto<.<suffix>, R> for S`.
            let src_ty = match &file.expr(*literal).kind {
                OwnedExprKind::Lit(OwnedLit::Integer(_)) => TypeRef::from_closed(TermId::INTEGER),
                OwnedExprKind::Lit(OwnedLit::Float(_)) => TypeRef::from_closed(TermId::FLOAT),
                OwnedExprKind::Lit(OwnedLit::String(_)) => TypeRef::from_closed(TermId::STR),
                OwnedExprKind::Lit(OwnedLit::Char(_)) => TypeRef::from_closed(TermId::CHAR),
                OwnedExprKind::Lit(OwnedLit::Bool(_)) => TypeRef::from_closed(TermId::BOOL),
                OwnedExprKind::Lit(OwnedLit::Symbol(_)) => TypeRef::from_closed(TermId::SYMBOL),
                _ => TypeRef::from_closed(TermId::ANY_TYPE),
            };
            let lit_into_sym = elab.intern_sym("LiteralInto");
            let lit_into_trait = (0..elab.pt.fcu.decls.decl_count()).map(DeclId).find(|&d| {
                elab.pt
                    .fcu
                    .decls
                    .meta(d)
                    .is_some_and(|m| m.kind == DeclKind::Trait && m.name == lit_into_sym)
            });
            let suffix_sym = elab.intern_sym(suffix);
            let suffix_val_term = elab
                .pool()
                .intern_term(elab.tid(), &TermKey::ValSymbol(suffix_sym));
            let in_ct = elab.modal.contains(UnitModalFlags::IN_COMPTIME);
            let method_name = if in_ct {
                elab.intern_sym("comptime_literal_into")
            } else {
                elab.intern_sym("literal_into")
            };
            let fallback_method_name = elab.intern_sym("literal_into");

            let mut matched_impl: Option<(DeclId, TermId)> = None;
            if let Some(tr_decl) = lit_into_trait {
                let src_inf = elab.inf.frozen(src_ty);
                let head = fcu_tyres::type_head_key_of_infer(&elab.inf, elab.pool(), src_inf);
                let mut cands = elab.pt.fcu.impl_index.lookup_bucket(tr_decl, head);
                cands.extend(elab.pt.fcu.impl_index.lookup_blankets(tr_decl));
                for impl_decl in cands {
                    let Ok(hdr) = elab.pt.ensure_impl_header(impl_decl, exec) else {
                        continue;
                    };
                    if hdr.subject != src_ty.core
                        && !matches!(
                            elab.pool().view(hdr.subject),
                            TermData::Bound { .. } | TermData::Rigid { .. }
                        )
                    {
                        continue;
                    }
                    let clauses = fcu_tyres::decode_clauses(elab.pool(), hdr.clauses);
                    let mut tr_args: SmallVec<[TermId; 2]> = SmallVec::new();
                    for c in clauses {
                        if let fcu_tyres::ClauseItem::TraitArg(a) = c {
                            tr_args.push(a);
                        }
                    }
                    if tr_args.first().copied() == Some(suffix_val_term) {
                        let res_t = tr_args.get(1).copied().unwrap_or(TermId::ANY_TYPE);
                        if let Some(exp) = expected
                            && exp.core != TermId::ANY_TYPE
                            && res_t != TermId::ANY_TYPE
                            && res_t != exp.core
                        {
                            continue;
                        }
                        matched_impl = Some((impl_decl, res_t));
                        break;
                    }
                }
            }

            if let Some((impl_decl, res_t)) = matched_impl {
                let methods = elab
                    .pt
                    .ensure_impl_header(impl_decl, exec)
                    .map(|hdr| decode_decl_slice(elab.pool(), hdr.methods))
                    .unwrap_or_default();
                let method_decl = methods
                    .iter()
                    .copied()
                    .find(|&c| {
                        elab.pt
                            .fcu
                            .decls
                            .meta(c)
                            .is_some_and(|m| m.name == method_name)
                    })
                    .or_else(|| {
                        methods.iter().copied().find(|&c| {
                            elab.pt
                                .fcu
                                .decls
                                .meta(c)
                                .is_some_and(|m| m.name == fallback_method_name)
                        })
                    });
                if let Some(mdecl) = method_decl {
                    let (lit_e, lit_ty) = elaborate_expr(exec, elab, file, *literal, Some(src_ty))?;
                    let (call_e, call_ty) = finish_decl_call(
                        exec,
                        elab,
                        file,
                        mdecl,
                        vec![(lit_e, lit_ty)],
                        &[],
                        &[],
                        expected.or_else(|| {
                            (res_t != TermId::ANY_TYPE).then_some(TypeRef::from_closed(res_t))
                        }),
                        span,
                    )?;
                    return Ok((call_e, call_ty));
                }
            }

            let diag = elab.emit_error(
                span,
                Some(2239),
                format!(
                    "unknown literal suffix `{suffix}`: no `LiteralInto<.{suffix}, _>` implementation found"
                ),
            );
            Err(ElabError::Failed(diag))
        }

        OwnedExprKind::ResolvedLocal(name, hir_local)
        | OwnedExprKind::ResolvedFnParam(name, hir_local) => {
            // If this is a specialized `comptime` value parameter bound in `clause_scope`
            // (e.g. `comptime operation`, `comptime format`), emit its concrete comptime value!
            let sym = elab.intern_sym(name);
            if let Some(local) = elab
                .locals
                .lookup_hir(*hir_local)
                .filter(|&l| {
                    elab.locals
                        .get(l)
                        .and_then(|s| s.name.get())
                        .is_none_or(|n| n == sym)
                })
                .or_else(|| elab.locals.lookup_name(sym))
            {
                let is_ct_slot = elab
                    .locals
                    .get(local)
                    .is_some_and(|s| s.flags.contains(LocalSlotFlags::COMPTIME));
                if is_ct_slot {
                    if let Some(&(_, _, term, dom)) =
                        elab.clause_scope.iter().rev().find(|&&(csym, _, term, _)| {
                            csym == sym
                                && !matches!(
                                    elab.pool().view(term),
                                    TermData::Rigid { .. } | TermData::Bound { .. }
                                )
                        })
                    {
                        let ty = TypeRef::from_closed(dom);
                        let e = if dom == TermId::TYPE {
                            elab.body
                                .emit_type_value(TypeRef::from_closed(term), ty, range)
                        } else {
                            elab.body
                                .emit_comptime_value(TypeRef::from_closed(term), ty, range)
                        };
                        return Ok((e, ty));
                    }
                }
                if let Some(ct_val) = elab
                    .locals
                    .extra(local)
                    .and_then(|ex| ex.comptime_const_val)
                {
                    if !elab.modal.contains(UnitModalFlags::IN_COMPTIME)
                        && !elab.undo.in_speculative_probe()
                        && matches!(elab.pool().view(ct_val), TermData::ValStoreHandle { .. })
                    {
                        let diag = elab.emit_error(
                            span,
                            Some(2268),
                            "comptime closure bound by `const` cannot escape to runtime",
                        );
                        return Err(ElabError::Failed(diag));
                    }
                    let ty = elab.current_local_ty(local);
                    let e = if ty.core == TermId::TYPE {
                        elab.body
                            .emit_type_value(TypeRef::from_closed(ct_val), ty, range)
                    } else {
                        elab.body
                            .emit_comptime_value(TypeRef::from_closed(ct_val), ty, range)
                    };
                    if let Some(exp) = expected {
                        unify_expected(elab, ty, exp, span)?;
                    }
                    return Ok((e, ty));
                }
                let ty = elab.current_local_ty(local);
                // Record capture if crossing an active closure boundary.
                record_closure_capture_if_needed(elab, local, ty);
                let e = elab.body.emit_local(local, ty, range);
                if let Some(exp) = expected {
                    unify_expected(elab, ty, exp, span)?;
                }
                return Ok((e, ty));
            }
            // Fallback to clause param or module export if name wasn't a local.
            elaborate_ident_ref(exec, elab, file, name, None, expected, span)
        }
        OwnedExprKind::ResolvedClauseParam(name, did) => {
            let sym = elab.intern_sym(name);
            // If a custom runtime `quote` env parameter OR a comptime fn clause param has a
            // `BodyIr` local slot, load the live value directly from that local!
            if let Some(local) = elab.locals.lookup_name(sym) {
                if elab.locals.get(local).is_some_and(|s| {
                    s.flags.contains(LocalSlotFlags::ENV_PARAM)
                        || s.flags.contains(LocalSlotFlags::PARAM)
                }) {
                    if let Some(ct_val) = elab
                        .locals
                        .extra(local)
                        .and_then(|ex| ex.comptime_const_val)
                    {
                        if !elab.modal.contains(UnitModalFlags::IN_COMPTIME)
                            && !elab.undo.in_speculative_probe()
                            && matches!(elab.pool().view(ct_val), TermData::ValStoreHandle { .. })
                        {
                            let diag = elab.emit_error(
                                span,
                                Some(2268),
                                "comptime closure bound by `const` cannot escape to runtime",
                            );
                            return Err(ElabError::Failed(diag));
                        }
                        let ty = elab.current_local_ty(local);
                        let e = if ty.core == TermId::TYPE {
                            elab.body
                                .emit_type_value(TypeRef::from_closed(ct_val), ty, range)
                        } else {
                            elab.body
                                .emit_comptime_value(TypeRef::from_closed(ct_val), ty, range)
                        };
                        if let Some(exp) = expected {
                            unify_expected(elab, ty, exp, span)?;
                        }
                        return Ok((e, ty));
                    }
                    let ty = elab.current_local_ty(local);
                    let e = elab.body.emit_local(local, ty, range);
                    return Ok((e, ty));
                }
            }
            for &(csym, cdid, term, dom) in elab.clause_scope.iter().rev() {
                if cdid == Some(*did) || csym == sym {
                    let effective_dom = match elab.pool().view(dom) {
                        TermData::Lift(inner)
                            if !elab.modal.contains(UnitModalFlags::IN_COMPTIME) =>
                        {
                            inner
                        }
                        _ => dom,
                    };
                    let ty = TypeRef::from_closed(effective_dom);
                    let e = if effective_dom == TermId::TYPE {
                        elab.body
                            .emit_type_value(TypeRef::from_closed(term), ty, range)
                    } else {
                        elab.body
                            .emit_comptime_value(TypeRef::from_closed(term), ty, range)
                    };
                    return Ok((e, ty));
                }
            }
            let ty = TypeRef::from_closed(TermId::ANY_TYPE);
            let e = elab.body.emit_type_value(ty, ty, range);
            Ok((e, ty))
        }
        OwnedExprKind::ResolvedDef { name, def_id, .. } => {
            if let Some(decl) = file.resolve_def(def_id.0, def_id.1) {
                // A bare `DeclKind::Module` is never a value expression; if a local or parameter
                // shadows a module name (e.g. parameter `writer: *W` shadowing submodule `writer`),
                // resolve to the lexical local!
                let is_module = elab
                    .pt
                    .fcu
                    .decls
                    .meta(decl)
                    .is_some_and(|m| m.kind == DeclKind::Module);
                if is_module {
                    let sym = elab.intern_sym(name);
                    if let Some(local) = elab.locals.lookup_name(sym) {
                        let ty = elab.current_local_ty(local);
                        record_closure_capture_if_needed(elab, local, ty);
                        let e = elab.body.emit_local(local, ty, range);
                        if let Some(exp) = expected {
                            unify_expected(elab, ty, exp, span)?;
                        }
                        return Ok((e, ty));
                    }
                }
                return elaborate_decl_ref(exec, elab, decl, expected, span);
            }
            elaborate_ident_ref(exec, elab, file, name, Some(*def_id), expected, span)
        }
        OwnedExprKind::UnresolvedIdent(name) => {
            elaborate_ident_ref(exec, elab, file, name, None, expected, span)
        }
        OwnedExprKind::Path { segments, res } => {
            if segments.len() == 1 && segments[0].args.is_empty() {
                let sym = elab.intern_sym(&segments[0].name);
                if let Some(local) = elab.locals.lookup_name(sym) {
                    if let Some(ct_val) = elab
                        .locals
                        .extra(local)
                        .and_then(|ex| ex.comptime_const_val)
                    {
                        if !elab.modal.contains(UnitModalFlags::IN_COMPTIME)
                            && !elab.undo.in_speculative_probe()
                            && matches!(elab.pool().view(ct_val), TermData::ValStoreHandle { .. })
                        {
                            let diag = elab.emit_error(
                                span,
                                Some(2268),
                                "comptime closure bound by `const` cannot escape to runtime",
                            );
                            return Err(ElabError::Failed(diag));
                        }
                        let ty = elab.current_local_ty(local);
                        let e = if ty.core == TermId::TYPE {
                            elab.body
                                .emit_type_value(TypeRef::from_closed(ct_val), ty, range)
                        } else {
                            elab.body
                                .emit_comptime_value(TypeRef::from_closed(ct_val), ty, range)
                        };
                        if let Some(exp) = expected {
                            unify_expected(elab, ty, exp, span)?;
                        }
                        return Ok((e, ty));
                    }
                    let ty = elab.current_local_ty(local);
                    record_closure_capture_if_needed(elab, local, ty);
                    let e = elab.body.emit_local(local, ty, range);
                    if let Some(exp) = expected {
                        unify_expected(elab, ty, exp, span)?;
                    }
                    return Ok((e, ty));
                }
            }
            if let Some(decl) = res
                .and_then(|(p, i)| file.resolve_def(p, i))
                .or_else(|| crate::sigs::resolve_path_in_fcu(elab.pt, file, segments))
            {
                return elaborate_decl_ref(exec, elab, decl, expected, span);
            }
            // Check type expression fallback (e.g., `i32`, `bool`).
            let scope = current_type_scope(elab);
            let ty_term = eval_type_expr(exec, elab.pt, file, expr_id, &scope)?;
            let ty_val = TypeRef::from_closed(ty_term);
            let e = elab
                .body
                .emit_type_value(ty_val, TypeRef::from_closed(TermId::TYPE), range);
            Ok((e, TypeRef::from_closed(TermId::TYPE)))
        }
        OwnedExprKind::SelfValue => {
            let sym = elab.intern_sym("self");
            if let Some(local) = elab.locals.lookup_name(sym) {
                if let Some(ct_val) = elab
                    .locals
                    .extra(local)
                    .and_then(|ex| ex.comptime_const_val)
                {
                    if !elab.modal.contains(UnitModalFlags::IN_COMPTIME)
                        && !elab.undo.in_speculative_probe()
                        && matches!(elab.pool().view(ct_val), TermData::ValStoreHandle { .. })
                    {
                        let diag = elab.emit_error(
                            span,
                            Some(2268),
                            "comptime closure bound by `const` cannot escape to runtime",
                        );
                        return Err(ElabError::Failed(diag));
                    }
                    let ty = elab.current_local_ty(local);
                    let e = if ty.core == TermId::TYPE {
                        elab.body
                            .emit_type_value(TypeRef::from_closed(ct_val), ty, range)
                    } else {
                        elab.body
                            .emit_comptime_value(TypeRef::from_closed(ct_val), ty, range)
                    };
                    if let Some(exp) = expected {
                        unify_expected(elab, ty, exp, span)?;
                    }
                    return Ok((e, ty));
                }
                let ty = elab.current_local_ty(local);
                let e = elab.body.emit_local(local, ty, range);
                return Ok((e, ty));
            }
            let ty = TypeRef::from_closed(TermId::ANY_TYPE);
            let e = elab.body.emit_unit(ty, range);
            Ok((e, ty))
        }
        OwnedExprKind::Block(blk) => elaborate_block(exec, elab, file, blk, expected),
        OwnedExprKind::UnsafeBlock(blk) => {
            let prev = elab.modal;
            elab.modal |= UnitModalFlags::IN_UNSAFE;
            let res = elaborate_block(exec, elab, file, blk, expected);
            elab.modal = prev;
            let (inner, ty) = res?;
            let e = elab.body.emit_unsafe_scope(inner, ty, range);
            Ok((e, ty))
        }
        OwnedExprKind::ComptimeBlock(blk) => {
            elaborate_comptime_block_expr(exec, elab, file, blk, expected, span)
        }
        OwnedExprKind::Let(decl) => {
            let ann_ty = match decl.ty {
                Some(ty_expr) => {
                    let scope = current_type_scope(elab);
                    Some(eval_type_expr_to_type_ref(
                        exec, elab, file, ty_expr, &scope,
                    )?)
                }
                None => None,
            };

            // Evaluate `const` locals via `ComptimeVm` whenever their inputs are known at
            // compile time (`const segments = FormatPlan...`, `const T = value'type`,
            // `const FieldType = meta.structs.FieldType(Self, sym)` — including inside
            // `comptime { ... }` blocks within runtime functions!).
            let init_is_ct_block = decl
                .init
                .is_some_and(|id| matches!(file.expr(id).kind, OwnedExprKind::ComptimeBlock(_)));
            // Reject `const` locals in runtime functions whose initializers depend on runtime variables
            // (e.g. `fn f(y: i32) { const Z: i32 = twice(y); }`).
            if decl.comptime
                && !elab.in_const_eval_probe
                && !elab.in_symbolic_inline_fallback
                && !elab.undo.in_speculative_probe()
                && !matches!(
                    elab.body.header.phase(),
                    Some(body_ir::FunctionPhase::Comptime | body_ir::FunctionPhase::NormalForm)
                )
                && let Some(init_id) = decl.init
                && expr_uses_runtime_local(elab, file, init_id)
            {
                let diag = elab.emit_error(
                    file.expr(init_id).span,
                    Some(2268),
                    "`const` initializer cannot depend on runtime variable",
                );
                return Err(ElabError::Failed(diag));
            }
            let evaluated_const_val = if decl.comptime
                && !elab.in_const_eval_probe
                && !init_is_ct_block
                && (elab.modal.contains(UnitModalFlags::IN_COMPTIME)
                    || !matches!(
                        elab.body.header.phase(),
                        Some(body_ir::FunctionPhase::Comptime | body_ir::FunctionPhase::NormalForm)
                    )) {
                match decl.init {
                    Some(init_id) => {
                        eval_const_local_init_impl(exec, elab, file, init_id, ann_ty, span, true)?
                    }
                    None => None,
                }
            } else {
                None
            };

            let (init_expr, init_ty) = if let Some((cv_term, cv_ty)) = evaluated_const_val {
                let effective_ty = ann_ty
                    .filter(|t| t.core != TermId::ANY_TYPE)
                    .unwrap_or(cv_ty);
                let is_ct_only = is_comptime_only_term(elab.pt.fcu, effective_ty.core)
                    || term_contains_store_handle(elab.pool(), cv_term);
                let e = if effective_ty.core == TermId::TYPE || is_ct_only {
                    elab.body.emit_unit(effective_ty, range)
                } else {
                    elab.body.emit_comptime_value(
                        TypeRef::from_closed(cv_term),
                        effective_ty,
                        range,
                    )
                };
                (e, effective_ty)
            } else {
                match decl.init {
                    Some(init_id) => {
                        let (ie, ity) = elaborate_expr(exec, elab, file, init_id, ann_ty)?;
                        let (ce, cty) = coerce_to_expected_wrapper(elab, ie, ity, ann_ty, range);
                        if let Some(exp) = ann_ty {
                            if exp.core != TermId::ANY_TYPE
                                && cty.core != TermId::ANY_TYPE
                                && cty.core != TermId::NEVER
                                && !matches!(
                                    elab.pool().view(exp.core),
                                    TermData::Rigid { .. } | TermData::Bound { .. }
                                )
                                && !matches!(
                                    elab.pool().view(cty.core),
                                    TermData::Primitive(Primitive::Integer)
                                )
                            {
                                unify_expected(elab, cty, exp, span)?;
                            }
                        }
                        (ce, cty)
                    }
                    None => {
                        let ty = ann_ty.unwrap_or(TypeRef::from_closed(TermId::VOID));
                        (elab.body.emit_unit(ty, range), ty)
                    }
                }
            };
            let bind_ty = if decl.mutable {
                ann_ty.unwrap_or(init_ty)
            } else {
                ann_ty
                    .filter(|t| t.core != TermId::ANY_TYPE)
                    .unwrap_or(init_ty)
            };
            // Reject runtime `let`/`var` bindings holding comptime-only types
            // (`Type`, `Integer`, `meta.*`, comptime-only structs/newtypes, etc.).
            if !decl.comptime
                && !elab.modal.contains(UnitModalFlags::IN_COMPTIME)
                && !elab.modal.contains(UnitModalFlags::IN_SPEC)
                && !matches!(
                    elab.body.header.phase(),
                    Some(body_ir::FunctionPhase::Comptime | body_ir::FunctionPhase::NormalForm)
                )
                && !elab.undo.in_speculative_probe()
                && !matches!(file.pat(decl.pat).kind, OwnedPatternKind::Wild)
                && !matches!(
                    elab.pool().view(bind_ty.core),
                    TermData::CodeExpr { .. } | TermData::CodePattern { .. }
                )
                && is_comptime_only_term_ensured(exec, elab.pt, bind_ty.core)
            {
                let msg = if bind_ty.core == TermId::TYPE {
                    "runtime variable cannot have comptime-only type `Type`; use `const` and `inline if`".to_string()
                } else {
                    let ty_disp = crate::type_display::format_term(elab.pt.fcu, bind_ty.core);
                    format!(
                        "runtime variable cannot have comptime-only type `{ty_disp}`; use `const`"
                    )
                };
                let diag = elab.emit_error(span, Some(2268), msg);
                return Err(ElabError::Failed(diag));
            }
            // If `let q: &a *i32 = b;` declares local reachability target(s) (`&a`), emit
            // `AssertReachability` so `fcu_verify` checks `E7305` against `init_expr`'s provenance!
            let init_expr = if let Some(ty_expr_id) = decl.ty {
                let reach_targets =
                    crate::executor::collect_return_reachability_targets(file, ty_expr_id);
                if !reach_targets.is_empty() {
                    let prev_spec = elab.modal;
                    elab.modal.insert(UnitModalFlags::IN_SPEC);
                    let mut target_irs: SmallVec<[ExprId; 4]> =
                        SmallVec::with_capacity(reach_targets.len());
                    for (t_id, _) in reach_targets {
                        if let Ok((t_ir, _)) = elaborate_expr(exec, elab, file, t_id, None) {
                            target_irs.push(t_ir);
                        }
                    }
                    elab.modal = prev_spec;
                    if !target_irs.is_empty() {
                        elab.body
                            .emit_assert_reachability(init_expr, &target_irs, bind_ty, range)
                    } else {
                        init_expr
                    }
                } else {
                    init_expr
                }
            } else {
                init_expr
            };
            let mut cur_pat_id = decl.pat;
            let mut cur_init_expr = init_expr;
            let mut cur_bind_ty = bind_ty;
            while let OwnedPatternKind::Ref(inner_pat) = file.pat(cur_pat_id).kind {
                let pointee = match elab.pool().view(cur_bind_ty.core) {
                    TermData::Pointer(inner) => TypeRef::new(inner, cur_bind_ty.env),
                    _ => {
                        let diag = elab.emit_error(
                            file.pat(cur_pat_id).span,
                            Some(2226),
                            "`ref` pattern requires a pointer scrutinee",
                        );
                        return Err(ElabError::Failed(diag));
                    }
                };
                if is_type_provably_non_copy(exec, elab, pointee.core) {
                    let diag = elab.emit_error(
                        file.pat(cur_pat_id).span,
                        Some(2227),
                        "`ref` pattern cannot move out of a pointer to a non-`Copy` type",
                    );
                    return Err(ElabError::Failed(diag));
                }
                cur_init_expr = elab.body.emit_read_ptr(cur_init_expr, pointee, range);
                cur_bind_ty = pointee;
                cur_pat_id = inner_pat;
            }
            let init_expr = cur_init_expr;
            let bind_ty = cur_bind_ty;
            let pat = file.pat(cur_pat_id);
            match &pat.kind {
                OwnedPatternKind::Binding {
                    name, sub: None, ..
                } => {
                    let sym = elab.intern_sym(name);
                    let mut flags = LocalSlotFlags::empty();
                    if !decl.mutable {
                        flags |= LocalSlotFlags::IMMUTABLE;
                    }
                    if decl.comptime {
                        flags |= LocalSlotFlags::COMPTIME;
                    }
                    let code_handle_opt = resolve_expr_code_handle(elab, init_expr);
                    let local = elab.alloc_local(bind_ty, flags, pat.local_id, OptSymId::some(sym));
                    if let Some((cv_term, _)) = evaluated_const_val {
                        elab.locals.extra_mut(local).comptime_const_val = Some(cv_term);
                        if bind_ty.core == TermId::TYPE {
                            elab.clause_scope.push((sym, None, cv_term, TermId::TYPE));
                        }
                    } else if decl.comptime && bind_ty.core == TermId::TYPE {
                        if let Some(init_id) = decl.init {
                            let scope = current_type_scope(elab);
                            if let Ok(sym_ty) = eval_type_expr(exec, elab.pt, file, init_id, &scope)
                                && sym_ty != TermId::ANY_TYPE
                            {
                                // Record as symbolic `dep_rigid` (not `comptime_const_val`) so
                                // type checking & `extract_dep_param_term` see the symbolic NF
                                // type while `BodyIr` keeps `Local(local)` for live `ComptimeVm`
                                // evaluation!
                                elab.locals.extra_mut(local).dep_rigid = Some(sym_ty);
                            }
                        }
                    } else if elab.in_comptime_block
                        && !elab.control.iter().any(|c| c.is_loop)
                        && code_handle_opt.is_none()
                    {
                        let ct_opt = extract_simple_const_term(elab, init_expr).or_else(|| {
                            decl.init.and_then(|init_id| {
                                try_eval_const_local_init(exec, elab, file, init_id, ann_ty, span)
                                    .map(|(t, _)| t)
                            })
                        });
                        if let Some(cv_term) = ct_opt {
                            elab.locals.extra_mut(local).comptime_const_val = Some(cv_term);
                        }
                    }
                    if let Some(code_handle) = code_handle_opt {
                        elab.locals.extra_mut(local).code_handle = Some(code_handle);
                    }
                    // Attach unit-local RuntimeAtom identity so `quote .allocator` calls on this
                    // binding distinguish distinct local allocators (`arena_a != arena_b`)!
                    let atom = RuntimeAtom::local(elab.owner_decl.0, local.0);
                    elab.set_local_runtime_atom(local, atom);

                    let let_e = elab.body.emit_let(
                        local,
                        init_expr,
                        TypeRef::from_closed(TermId::VOID),
                        range,
                    );
                    Ok((let_e, TypeRef::from_closed(TermId::VOID)))
                }
                _ => {
                    let el_pat =
                        elaborate_pattern(exec, elab, file, decl.pat, bind_ty, decl.mutable)?;
                    let guard_e = match decl.guard {
                        Some(g) => {
                            let (ge, _) = elaborate_expr(
                                exec,
                                elab,
                                file,
                                g,
                                Some(TypeRef::from_closed(TermId::BOOL)),
                            )?;
                            ge
                        }
                        None => ExprId::NONE,
                    };
                    let other_e = match decl.otherwise {
                        Some(o) => elaborate_expr(exec, elab, file, o, None)?.0,
                        None => ExprId::NONE,
                    };
                    let lp = elab.body.emit_let_pattern(
                        el_pat.pat_id,
                        init_expr,
                        guard_e,
                        other_e,
                        TypeRef::from_closed(TermId::VOID),
                        range,
                    );
                    Ok((lp, TypeRef::from_closed(TermId::VOID)))
                }
            }
        }
        OwnedExprKind::Semi(inner) => {
            let (e, inner_ty) = elaborate_expr(exec, elab, file, *inner, None)?;
            if !elab.undo.in_speculative_probe()
                && !matches!(
                    file.expr(*inner).kind,
                    OwnedExprKind::Let { .. }
                        | OwnedExprKind::Assign(..)
                        | OwnedExprKind::AssignOp(..)
                        | OwnedExprKind::Return(_)
                )
                && matches!(
                    elab.pool().view(inner_ty.core),
                    TermData::ErrorResult { ref errors, .. } if !errors.is_empty()
                )
            {
                let ty_s = elab.format_type_ref(inner_ty);
                let diag = elab.emit_error(
                    span,
                    Some(2245),
                    format!(
                        "unused error-qualified result `{ty_s}` must be handled (`!`, `! {{ ... }}`) or explicitly bound"
                    ),
                );
                elab.record_recovered_error(ElabError::Failed(diag));
            }
            let d = elab
                .body
                .emit_discard(e, TypeRef::from_closed(TermId::VOID), range);
            Ok((d, TypeRef::from_closed(TermId::VOID)))
        }
        OwnedExprKind::Assign(lhs, rhs) => {
            if let OwnedExprKind::Deref(ptr_expr) = &file.expr(*lhs).kind {
                if elab.modal.contains(UnitModalFlags::IN_COMPTIME) {
                    let diag = elab.emit_error(
                        span,
                        Some(2210),
                        "pointer operations cannot execute at comptime",
                    );
                    return Err(ElabError::Failed(diag));
                }
                let (ptr_e, ptr_ty) = if let OwnedExprKind::Projection(base_id, field_name) =
                    &file.expr(*ptr_expr).kind
                {
                    elaborate_projection_inner(
                        exec,
                        elab,
                        file,
                        *base_id,
                        field_name,
                        None,
                        true,
                        file.expr(*ptr_expr).span,
                    )?
                } else {
                    elaborate_expr(exec, elab, file, *ptr_expr, None)?
                };
                let pointee = match elab.pool().view(ptr_ty.core) {
                    TermData::Pointer(inner) => Some(TypeRef::new(inner, ptr_ty.env)),
                    _ => None,
                };
                let (raw_rhs_e, raw_rhs_ty) = elaborate_expr(exec, elab, file, *rhs, pointee)?;
                let (rhs_e, _) =
                    coerce_to_expected_wrapper(elab, raw_rhs_e, raw_rhs_ty, pointee, range);
                let void_ty = TypeRef::from_closed(TermId::VOID);
                let e = elab.body.emit_write_ptr(ptr_e, rhs_e, void_ty, range);
                return Ok((e, void_ty));
            }
            let lhs_expected = match &file.expr(*lhs).kind {
                OwnedExprKind::ResolvedLocal(_, lid) | OwnedExprKind::ResolvedFnParam(_, lid) => {
                    elab.locals
                        .lookup_hir(*lid)
                        .map(|l| elab.current_local_ty(l))
                }
                OwnedExprKind::SelfValue => {
                    let sym = elab.intern_sym("self");
                    elab.locals
                        .lookup_name(sym)
                        .map(|l| elab.current_local_ty(l))
                }
                OwnedExprKind::UnresolvedIdent(name) => {
                    let sym = elab.intern_sym(name);
                    elab.locals
                        .lookup_name(sym)
                        .map(|l| elab.current_local_ty(l))
                }
                OwnedExprKind::Path { segments, .. }
                    if segments.len() == 1 && segments[0].args.is_empty() =>
                {
                    let sym = elab.intern_sym(&segments[0].name);
                    elab.locals
                        .lookup_name(sym)
                        .map(|l| elab.current_local_ty(l))
                }
                _ => None,
            };
            let (raw_rhs_e, raw_rhs_ty) = elaborate_expr(exec, elab, file, *rhs, lhs_expected)?;
            let (rhs_e, rhs_ty) =
                coerce_to_expected_wrapper(elab, raw_rhs_e, raw_rhs_ty, lhs_expected, range);
            if let Some(exp) = lhs_expected {
                if !elab.undo.in_speculative_probe()
                    && exp.core != TermId::ANY_TYPE
                    && rhs_ty.core != TermId::ANY_TYPE
                    && rhs_ty.core != TermId::NEVER
                    && !matches!(
                        elab.pool().view(exp.core),
                        TermData::Rigid { .. } | TermData::Bound { .. }
                    )
                    && !matches!(
                        elab.pool().view(rhs_ty.core),
                        TermData::Primitive(Primitive::Integer | Primitive::Float)
                    )
                {
                    unify_expected(elab, rhs_ty, exp, span)?;
                }
            }
            elaborate_assign_target(exec, elab, file, *lhs, rhs_e, rhs_ty, range)
        }
        OwnedExprKind::AssignOp(op, lhs, rhs) => {
            let (lhs_e, lhs_ty) = elaborate_expr(exec, elab, file, *lhs, None)?;
            let (rhs_e, rhs_ty) = elaborate_expr(exec, elab, file, *rhs, Some(lhs_ty))?;
            check_binary_op_types(exec, elab, *op, lhs_ty, rhs_ty, span)?;
            let mut bin = emit_binary_op(elab, *op, lhs_e, rhs_e, lhs_ty, range);
            if elab.in_comptime_block && !elab.control.iter().any(|c| c.is_loop) {
                if let (Some(lt), Some(rt)) = (
                    extract_simple_const_term(elab, lhs_e),
                    extract_simple_const_term(elab, rhs_e),
                ) {
                    if let (TermData::ValInt(lbi), TermData::ValInt(rbi)) =
                        (elab.pool().view(lt), elab.pool().view(rt))
                    {
                        let to_i128 = |bi: semantic_pool::BigIntData| -> Option<i128> {
                            bi.to_i32()
                                .map(|v| v as i128)
                                .or_else(|| bi.to_u64().map(|v| v as i128))
                        };
                        if let (Some(lv), Some(rv)) = (to_i128(lbi), to_i128(rbi)) {
                            let folded = match op {
                                OwnedBinOp::Add | OwnedBinOp::WrappingAdd => lv.checked_add(rv),
                                OwnedBinOp::Sub | OwnedBinOp::WrappingSub => lv.checked_sub(rv),
                                OwnedBinOp::Mul | OwnedBinOp::WrappingMul => lv.checked_mul(rv),
                                OwnedBinOp::Div | OwnedBinOp::WrappingDiv if rv != 0 => {
                                    lv.checked_div(rv)
                                }
                                OwnedBinOp::Rem if rv != 0 => lv.checked_rem(rv),
                                _ => None,
                            };
                            if let Some(fv) = folded {
                                let bi = semantic_pool::BigIntData::from_i128(fv);
                                let fterm = if let Some(i32v) = bi.to_i32() {
                                    elab.pool()
                                        .intern_term(elab.tid(), &TermKey::ValIntI32(i32v))
                                } else {
                                    elab.pool().intern_term(
                                        elab.tid(),
                                        &TermKey::ValIntBig {
                                            negative: bi.negative,
                                            limbs: &bi.limbs,
                                        },
                                    )
                                };
                                bin = elab.body.emit_comptime_value(
                                    TypeRef::from_closed(fterm),
                                    lhs_ty,
                                    range,
                                );
                            }
                        }
                    }
                }
            }
            elaborate_assign_target(exec, elab, file, *lhs, bin, lhs_ty, range)
        }
        OwnedExprKind::Binary(op, lhs, rhs) => {
            let is_logical = matches!(op, OwnedBinOp::And | OwnedBinOp::Or | OwnedBinOp::Implies);
            let is_cmp = matches!(
                op,
                OwnedBinOp::Eq
                    | OwnedBinOp::Ne
                    | OwnedBinOp::Lt
                    | OwnedBinOp::Gt
                    | OwnedBinOp::Le
                    | OwnedBinOp::Ge
            );
            let is_unsuffixed_lit = |eid: OwnedExprId| -> bool {
                matches!(
                    file.expr(eid).kind,
                    OwnedExprKind::Lit(OwnedLit::Integer(_) | OwnedLit::Float(_))
                        | OwnedExprKind::Null
                )
            };
            let lhs_exp = if is_logical {
                None
            } else if !is_cmp {
                expected.filter(|e| {
                    is_integer_type(elab.pool(), e.core) || is_float_type(elab.pool(), e.core)
                })
            } else {
                None
            };
            let (l_e, l_ty, r_e, r_ty) = if !is_logical
                && lhs_exp.is_none()
                && is_unsuffixed_lit(*lhs)
                && !is_unsuffixed_lit(*rhs)
            {
                // Bidirectional literal inference (`18446744073709551615 - padding`, `0 < len`):
                // elaborate `rhs` first so unsuffixed `lhs` adopts `rhs`'s numeric type!
                let (re, r_ty) = elaborate_expr(exec, elab, file, *rhs, None)?;
                let (le, lty) = elaborate_expr(exec, elab, file, *lhs, Some(r_ty))?;
                (le, lty, re, r_ty)
            } else {
                let (le, lty) = elaborate_expr(exec, elab, file, *lhs, lhs_exp)?;
                let lhs_is_bitvec = matches!(
                    elab.pool().view(lty.core),
                    TermData::Primitive(Primitive::BitVec(_))
                );
                let lhs_is_mem_eff = lty.core == TermId::MEMORY_EFFECT;
                let r_exp = if *op == OwnedBinOp::Concat && lhs_is_bitvec {
                    None
                } else if lhs_is_mem_eff {
                    Some(TypeRef::from_closed(TermId::MEMORY_EFFECT))
                } else if is_logical && !lhs_is_bitvec {
                    Some(TypeRef::from_closed(TermId::BOOL))
                } else {
                    Some(lty)
                };
                let (re, rty) = elaborate_expr(exec, elab, file, *rhs, r_exp)?;
                (le, lty, re, rty)
            };
            if *op == OwnedBinOp::Or
                && (l_ty.core == TermId::MEMORY_EFFECT || r_ty.core == TermId::MEMORY_EFFECT)
            {
                let diag = elab.emit_error(
                    span,
                    Some(2252),
                    "`MemoryEffect` values cannot be combined with `or`; use `and` to compose memory effects",
                );
                return Err(ElabError::Failed(diag));
            }
            check_binary_op_types(exec, elab, *op, l_ty, r_ty, span)?;
            let lhs_is_bitvec = matches!(
                elab.pool().view(l_ty.core),
                TermData::Primitive(Primitive::BitVec(_))
            );
            let res_ty = if l_ty.core == TermId::MEMORY_EFFECT || r_ty.core == TermId::MEMORY_EFFECT
            {
                TypeRef::from_closed(TermId::MEMORY_EFFECT)
            } else if is_cmp || (is_logical && !lhs_is_bitvec) {
                TypeRef::from_closed(TermId::BOOL)
            } else if *op == OwnedBinOp::Concat {
                match (elab.pool().view(l_ty.core), elab.pool().view(r_ty.core)) {
                    (
                        TermData::Primitive(Primitive::BitVec(w1)),
                        TermData::Primitive(Primitive::BitVec(w2)),
                    ) => {
                        let bv_ty = elab.pool().intern_term(
                            elab.tid(),
                            &TermKey::Primitive(Primitive::BitVec(w1.saturating_add(w2))),
                        );
                        TypeRef::from_closed(bv_ty)
                    }
                    _ => l_ty,
                }
            } else {
                l_ty
            };
            if matches!(
                *op,
                OwnedBinOp::Add
                    | OwnedBinOp::Sub
                    | OwnedBinOp::Mul
                    | OwnedBinOp::Div
                    | OwnedBinOp::Rem
            ) {
                let const_int_val = |body: &BodyIrBuilder, id: ExprId| -> Option<i128> {
                    match body.expr_view(id) {
                        body_ir::ExprView::LitI64(v) => Some(v as i128),
                        body_ir::ExprView::LitU64(v) => Some(v as i128),
                        _ => None,
                    }
                };
                if let (Some(lv), Some(rv)) = (
                    const_int_val(&elab.body, l_e),
                    const_int_val(&elab.body, r_e),
                ) {
                    let folded: Option<i128> = match op {
                        OwnedBinOp::Add => lv.checked_add(rv),
                        OwnedBinOp::Sub => lv.checked_sub(rv),
                        OwnedBinOp::Mul => lv.checked_mul(rv),
                        OwnedBinOp::Div if rv != 0 => lv.checked_div(rv),
                        OwnedBinOp::Rem if rv != 0 => lv.checked_rem(rv),
                        _ => None,
                    };
                    let ptr_bits = (elab.pt.fcu.target_pointer_bits as u32).clamp(8, 128);
                    let bounds: Option<(i128, i128)> = match elab.pool().view(res_ty.core) {
                        TermData::Primitive(Primitive::U8) => Some((0, u8::MAX as i128)),
                        TermData::Primitive(Primitive::U16) => Some((0, u16::MAX as i128)),
                        TermData::Primitive(Primitive::U32) => Some((0, u32::MAX as i128)),
                        TermData::Primitive(Primitive::U64) => Some((0, u64::MAX as i128)),
                        TermData::Primitive(Primitive::Usize) if ptr_bits < 128 => {
                            Some((0, ((1u128 << ptr_bits) - 1).min(i128::MAX as u128) as i128))
                        }
                        TermData::Primitive(Primitive::I8) => {
                            Some((i8::MIN as i128, i8::MAX as i128))
                        }
                        TermData::Primitive(Primitive::I16) => {
                            Some((i16::MIN as i128, i16::MAX as i128))
                        }
                        TermData::Primitive(Primitive::I32) => {
                            Some((i32::MIN as i128, i32::MAX as i128))
                        }
                        TermData::Primitive(Primitive::I64) => {
                            Some((i64::MIN as i128, i64::MAX as i128))
                        }
                        TermData::Primitive(Primitive::Isize) if ptr_bits < 128 => {
                            let half = 1i128 << (ptr_bits - 1);
                            Some((-half, half - 1))
                        }
                        _ => None,
                    };
                    if let Some((min_v, max_v)) = bounds
                        && let Some(fv) = folded
                        && (fv < min_v || fv > max_v)
                    {
                        let ty_str = elab.format_type_ref(res_ty);
                        let diag = elab.emit_error(
                            span,
                            Some(2238),
                            format!(
                                "constant arithmetic result `{fv}` overflows target integer type `{ty_str}`"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
            }
            let e = emit_binary_op(elab, *op, l_e, r_e, res_ty, range);
            Ok((e, res_ty))
        }
        OwnedExprKind::Unary(op, inner) => {
            if *op == OwnedUnOp::Neg {
                match &file.expr(*inner).kind {
                    OwnedExprKind::Lit(OwnedLit::Integer(raw)) => {
                        return elaborate_int_literal(elab, raw, true, expected, range);
                    }
                    OwnedExprKind::LiteralConversion { literal, suffix } => {
                        if let OwnedExprKind::Lit(OwnedLit::Integer(raw)) =
                            &file.expr(*literal).kind
                            && let Some(prim) = crate::ingest::builtin_name_to_primitive(suffix)
                            && matches!(
                                prim,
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
                                    | Primitive::Usize
                            )
                        {
                            let t = elab
                                .pool()
                                .intern_term(elab.tid(), &TermKey::Primitive(prim));
                            let prim_ty = TypeRef::from_closed(t);
                            return elaborate_int_literal(elab, raw, true, Some(prim_ty), range);
                        }
                    }
                    _ => {}
                }
            }
            let inner_exp = if *op == OwnedUnOp::Not {
                None
            } else {
                expected
            };
            let (v_e, v_ty) = elaborate_expr(exec, elab, file, *inner, inner_exp)?;
            if *op == OwnedUnOp::Neg && is_unsigned_int_type(elab.pool(), v_ty.core) {
                let ty_str = elab.format_type_ref(v_ty);
                let diag = elab.emit_error(
                    span,
                    Some(2269),
                    format!("cannot apply unary `-` to unsigned integer type `{ty_str}`"),
                );
                return Err(ElabError::Failed(diag));
            }
            let is_bitvec = matches!(
                elab.pool().view(v_ty.core),
                TermData::Primitive(Primitive::BitVec(_))
            );
            if *op == OwnedUnOp::Not
                && v_ty.core != TermId::BOOL
                && !is_bitvec
                && matches!(elab.pool().view(v_ty.core), TermData::Nominal { .. })
            {
                let inv_sym = elab.intern_sym("invert");
                let v_inf = elab.inf.frozen(v_ty);
                if let Some(inv_decl) = find_trait_method_for_receiver(exec, elab, v_inf, inv_sym) {
                    let mut clause_args: SmallVec<[TermId; 4]> = SmallVec::new();
                    let m_parent = elab
                        .pt
                        .fcu
                        .decls
                        .meta(inv_decl)
                        .and_then(|m| m.parent.get());
                    if let Some(impl_hdr) = m_parent
                        .and_then(|mp| elab.pt.ensure_impl_header(mp, exec).ok())
                        .copied()
                    {
                        let mut matched: SmallVec<[TermId; 8]> = SmallVec::new();
                        if crate::sigs::match_impl_subject_pattern_sigs(
                            elab.pool(),
                            impl_hdr.subject,
                            v_ty.core,
                            &mut matched,
                        ) {
                            clause_args.extend_from_slice(&matched);
                        }
                    }
                    return finish_decl_call_full(
                        exec,
                        elab,
                        file,
                        inv_decl,
                        vec![(v_e, v_ty)],
                        &clause_args,
                        &[],
                        &[],
                        &[],
                        &[],
                        expected,
                        Some(v_ty.core),
                        span,
                    );
                }
            }
            if *op == OwnedUnOp::Not
                && v_ty.core != TermId::BOOL
                && !is_bitvec
                && v_ty.core != TermId::ANY_TYPE
                && v_ty.core != TermId::NEVER
                && !matches!(
                    elab.pool().view(v_ty.core),
                    TermData::Bound { .. }
                        | TermData::Rigid { .. }
                        | TermData::NormalForm { .. }
                        | TermData::AssociatedType { .. }
                        | TermData::FieldType { .. }
                        | TermData::ComptimeCall { .. }
                )
            {
                let ty_str = elab.format_type_ref(v_ty);
                let diag = elab.emit_error(
                    span,
                    Some(2202),
                    format!("type mismatch: expected `bool`, found `{ty_str}`"),
                );
                return Err(ElabError::Failed(diag));
            }
            let ty = if *op == OwnedUnOp::Not && !is_bitvec {
                TypeRef::from_closed(TermId::BOOL)
            } else {
                v_ty
            };
            let e = match op {
                OwnedUnOp::Not => elab.body.emit_not(v_e, ty, range),
                OwnedUnOp::Neg => {
                    if is_float_type(elab.pool(), v_ty.core) {
                        elab.body.emit_float_neg(v_e, v_ty, range)
                    } else {
                        elab.body.emit_int_neg(v_e, v_ty, range)
                    }
                }
            };
            Ok((e, ty))
        }
        OwnedExprKind::If(cond, then_blk, else_opt) => elaborate_if_expr(
            exec, elab, file, *cond, then_blk, *else_opt, expected, false, span,
        ),
        OwnedExprKind::InlineIf {
            cond,
            then_expr,
            else_expr,
        } => {
            if is_in_comptime_context(elab) {
                let diag = elab.emit_error(
                    span,
                    Some(2231),
                    "`inline if` is not allowed in `comptime` context; use regular `if` instead",
                );
                return Err(ElabError::Failed(diag));
            }
            elaborate_inline_if_expr(
                exec, elab, file, *cond, *then_expr, *else_expr, expected, span,
            )
        }
        OwnedExprKind::InlineControl(inner) => {
            if is_in_comptime_context(elab) {
                let kind_name = match &file.expr(*inner).kind {
                    OwnedExprKind::When(_) => "inline when",
                    OwnedExprKind::For { .. } => "inline for",
                    _ => "inline if",
                };
                let diag = elab.emit_error(
                    span,
                    Some(2231),
                    format!(
                        "`{kind_name}` is not allowed in `comptime` context; use regular `if`, `when`, or `for` instead"
                    ),
                );
                return Err(ElabError::Failed(diag));
            }
            let prev = elab.modal;
            elab.modal |= UnitModalFlags::IN_INLINE_CONTROL;
            let res = match &file.expr(*inner).kind {
                OwnedExprKind::When(arms) => {
                    elaborate_when_expr(exec, elab, file, arms, expected, true, span)
                }
                OwnedExprKind::If(cond, then_blk, else_opt) => elaborate_if_expr(
                    exec, elab, file, *cond, then_blk, *else_opt, expected, true, span,
                ),
                OwnedExprKind::For {
                    pat, iter, body, ..
                } => elaborate_inline_for_block(exec, elab, file, *pat, *iter, body, span),
                _ => elaborate_expr(exec, elab, file, *inner, expected),
            };
            elab.modal = prev;
            res
        }
        OwnedExprKind::When(arms) => {
            let is_inline = elab.modal.contains(UnitModalFlags::IN_INLINE_CONTROL);
            elaborate_when_expr(exec, elab, file, arms, expected, is_inline, span)
        }
        OwnedExprKind::Loop(blk) => {
            if elab.in_comptime_block
                && !elab.control.iter().any(|c| c.is_loop)
                && blk.stmts.len() == 1
                && let Some(body_e) = blk.expr
            {
                let guard_expr_id = match &file.expr(blk.stmts[0]).kind {
                    OwnedExprKind::Semi(inner) => *inner,
                    _ => blk.stmts[0],
                };
                if let OwnedExprKind::If(not_cond, then_b, None) = &file.expr(guard_expr_id).kind
                    && let OwnedExprKind::Unary(OwnedUnOp::Not, cond_id) =
                        &file.expr(*not_cond).kind
                    && then_b.stmts.is_empty()
                    && then_b
                        .expr
                        .is_some_and(|e| matches!(file.expr(e).kind, OwnedExprKind::Break(..)))
                    && let Some(first_cond) = try_eval_comptime_bool(exec, elab, file, *cond_id)
                {
                    let mut cur_cond = first_cond;
                    let mut stmts_ir: SmallVec<[ExprId; 8]> = SmallVec::new();
                    let mut iters = 0usize;
                    while cur_cond {
                        if iters >= 4096 {
                            let diag = elab.emit_error(
                                span,
                                Some(2503),
                                "comptime `while` loop exceeded unroll budget (4096 iterations)",
                            );
                            return Err(ElabError::Failed(diag));
                        }
                        iters += 1;
                        let (iter_e, _) = elaborate_expr(exec, elab, file, body_e, None)?;
                        stmts_ir.push(iter_e);
                        match try_eval_comptime_bool(exec, elab, file, *cond_id) {
                            Some(b) => cur_cond = b,
                            None => break,
                        }
                    }
                    let ty = TypeRef::from_closed(TermId::VOID);
                    let unit_e = elab.body.emit_unit(ty, range);
                    let blk_e = if stmts_ir.is_empty() {
                        unit_e
                    } else {
                        elab.body.emit_block(&stmts_ir, unit_e, ty, range)
                    };
                    return Ok((blk_e, ty));
                }
            }
            elab.body.header.flags |= BodyFlags::HAS_LOOPS;
            let loop_hir_id = file.expr(expr_id).local_id;
            let loop_owner_raw = file.expr(expr_id).owner_raw;
            let label_sym = file
                .statement_labels
                .get(&(loop_owner_raw, loop_hir_id))
                .map(|s| elab.intern_sym(s));
            let label_local = elab.alloc_local(
                TypeRef::from_closed(TermId::VOID),
                LocalSlotFlags::LOOP_LABEL | LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
                loop_hir_id,
                OptSymId::NONE,
            );
            elab.control.push(ControlFrame {
                label: label_sym,
                hir_label: Some(loop_hir_id),
                loop_local: label_local,
                expected_break_ty: expected,
                is_loop: true,
            });
            let body_res = elaborate_block(exec, elab, file, blk, None);
            elab.control.pop();
            let (body_e, _) = body_res?;
            let ty = expected.unwrap_or(TypeRef::from_closed(TermId::VOID));
            let loop_e = elab.body.emit_loop(label_local, body_e, ty, range);
            Ok((loop_e, ty))
        }
        OwnedExprKind::Break(lbl, tgt) => {
            let loop_local = find_loop_target(elab, lbl, *tgt);
            let ty = TypeRef::from_closed(TermId::NEVER);
            let e = elab.body.emit_break(loop_local, ty, range);
            Ok((e, ty))
        }
        OwnedExprKind::Continue(lbl, tgt) => {
            let loop_local = find_loop_target(elab, lbl, *tgt);
            let ty = TypeRef::from_closed(TermId::NEVER);
            let e = elab.body.emit_continue(loop_local, ty, range);
            Ok((e, ty))
        }
        OwnedExprKind::Return(opt_val) => {
            let ret_exp = elab
                .expected_return_ty
                .map(|e| unwrap_computation(elab.pool(), e));
            let val_e = match opt_val {
                Some(v) => match elaborate_expr(exec, elab, file, *v, ret_exp) {
                    Ok((ve, vty)) => {
                        let (coerced_e, coerced_ty) =
                            coerce_to_expected_wrapper(elab, ve, vty, ret_exp, range);
                        if let Some(exp) = ret_exp {
                            let null_mismatch =
                                matches!(elab.pool().view(coerced_ty.core), TermData::Optional(_))
                                    && exp.core != TermId::ANY_TYPE
                                    && !matches!(
                                        elab.pool().view(exp.core),
                                        TermData::Optional(_)
                                            | TermData::Bound { .. }
                                            | TermData::Rigid { .. }
                                            | TermData::NormalForm { .. }
                                            | TermData::AssociatedType { .. }
                                            | TermData::FieldType { .. }
                                            | TermData::ComptimeCall { .. }
                                    );
                            if !elab.undo.in_speculative_probe()
                                && exp.core != TermId::ANY_TYPE
                                && coerced_ty.core != TermId::ANY_TYPE
                                && coerced_ty.core != TermId::NEVER
                                && !crate::sigs::term_contains_any_marker(elab.pool(), exp.core, 0)
                                && (null_mismatch
                                    || !crate::sigs::term_contains_any_marker(
                                        elab.pool(),
                                        coerced_ty.core,
                                        0,
                                    ))
                                && !matches!(
                                    elab.pool().view(coerced_ty.core),
                                    TermData::Primitive(Primitive::Integer | Primitive::Float)
                                )
                            {
                                if let Err(e) =
                                    unify_expected(elab, coerced_ty, exp, file.expr(*v).span)
                                {
                                    elab.record_recovered_error(e);
                                }
                            }
                        }
                        coerced_e
                    }
                    Err(e @ (ElabError::Failed(_) | ElabError::TransitiveFail))
                        if !elab.undo.in_speculative_probe() =>
                    {
                        elab.record_recovered_error(e);
                        ExprId::NONE
                    }
                    Err(e) => return Err(e),
                },
                None => match ret_exp {
                    Some(exp)
                        if matches!(
                            elab.pool().view(exp.core),
                            TermData::ErrorResult { errors, result }
                                if !errors.is_empty() && result == TermId::VOID
                        ) =>
                    {
                        let u = elab
                            .body
                            .emit_unit(TypeRef::from_closed(TermId::VOID), range);
                        elab.body.emit_error_convert(
                            body_ir::ErrorConversion::Success,
                            u,
                            exp,
                            range,
                        )
                    }
                    _ => ExprId::NONE,
                },
            };
            let ty = TypeRef::from_closed(TermId::NEVER);
            let e = elab.body.emit_return(val_e, ty, range);
            Ok((e, ty))
        }
        OwnedExprKind::Match(scrut, arms) => {
            elaborate_match_expr(exec, elab, file, *scrut, arms, expected, span)
        }
        OwnedExprKind::Application(callee, args) | OwnedExprKind::NFApplication(callee, args) => {
            let is_nf_app = matches!(expr.kind, OwnedExprKind::NFApplication(..));
            elaborate_call_expr(exec, elab, file, *callee, args, expected, is_nf_app, span)
        }
        OwnedExprKind::Index(base, args) => {
            elaborate_index_expr(exec, elab, file, *base, args, expected, span)
        }
        OwnedExprKind::Projection(base, field_name) => {
            elaborate_projection(exec, elab, file, *base, field_name, expected, span)
        }
        OwnedExprKind::Ref(inner) => {
            // Comptime functions cannot execute pointer operations (`AGENTS.md` §5).
            // Top-level runtime `const` singletons like `GLOBAL.ref` (`phase() != Comptime`) remain allowed.
            if elab.modal.contains(UnitModalFlags::IN_COMPTIME)
                && matches!(
                    elab.body.header.phase(),
                    Some(body_ir::FunctionPhase::Comptime | body_ir::FunctionPhase::NormalForm)
                )
            {
                let diag = elab.emit_error(
                    span,
                    Some(2210),
                    "pointer operations cannot execute at comptime",
                );
                return Err(ElabError::Failed(diag));
            }
            // Reject taking an aligned pointer to a field of a packed struct (`x.b.ref` / `p.b.*.ref`).
            let ref_field_base = match &file.expr(*inner).kind {
                OwnedExprKind::Projection(base, _) => Some(*base),
                OwnedExprKind::Deref(d) => match &file.expr(*d).kind {
                    OwnedExprKind::Projection(base, _) => Some(*base),
                    _ => None,
                },
                _ => None,
            };
            if let Some(base_expr) = ref_field_base {
                let (_, base_ty) = elaborate_expr(exec, elab, file, base_expr, None)?;
                let inner_core = match elab.pool().view(base_ty.core) {
                    TermData::Pointer(t) => t,
                    _ => base_ty.core,
                };
                if let TermData::Nominal { decl, .. } = elab.pool().view(inner_core) {
                    if elab
                        .pt
                        .ensure_nominal_header(decl, exec)
                        .is_ok_and(|h| h.packed_mode != semantic_pool::PackedMode::None as u8)
                    {
                        let diag = elab.emit_error(
                            span,
                            Some(2211),
                            "cannot take an aligned pointer to a field of a packed struct",
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
            }
            if let OwnedExprKind::ResolvedLocal(name, hid)
            | OwnedExprKind::ResolvedFnParam(name, hid) = &file.expr(*inner).kind
            {
                if let Some(local) = elab.locals.lookup_hir(*hid).or_else(|| {
                    let s = elab.intern_sym(name);
                    elab.locals.lookup_name(s)
                }) {
                    elab.mark_local_written(local);
                }
            }
            let (inner_e, inner_ty) = elaborate_expr(exec, elab, file, *inner, None)?;
            let ptr_core = elab
                .pool()
                .intern_term(elab.tid(), &TermKey::Pointer(inner_ty.core));
            let ptr_ty = TypeRef::new(ptr_core, inner_ty.env);
            if let body_ir::ExprView::ReadPtr(base_ptr) = elab.body.expr_view(inner_e) {
                return Ok((base_ptr, ptr_ty));
            }
            let e = elab.body.emit_address_of(inner_e, ptr_ty, range);
            Ok((e, ptr_ty))
        }
        OwnedExprKind::Deref(inner) => {
            if elab.modal.contains(UnitModalFlags::IN_COMPTIME) {
                let diag = elab.emit_error(
                    span,
                    Some(2210),
                    "pointer operations cannot execute at comptime",
                );
                return Err(ElabError::Failed(diag));
            }
            // Allow `p.field.*` on packed structs without tripping aligned-pointer escape.
            if let OwnedExprKind::Projection(base_id, field_name) = &file.expr(*inner).kind {
                let (ptr_e, ptr_ty) = elaborate_projection_inner(
                    exec,
                    elab,
                    file,
                    *base_id,
                    field_name,
                    None,
                    true,
                    file.expr(*inner).span,
                )?;
                let pointee = match elab.pool().view(ptr_ty.core) {
                    TermData::Pointer(t) => TypeRef::new(t, ptr_ty.env),
                    _ => ptr_ty,
                };
                if !elab.modal.contains(UnitModalFlags::IN_UNSAFE)
                    && !elab.modal.contains(UnitModalFlags::IN_SPEC)
                    && is_type_provably_non_copy(exec, elab, pointee.core)
                {
                    let pt_str = elab.format_type_ref(pointee);
                    let diag = elab.emit_error(
                        span,
                        Some(2225),
                        format!(
                            "cannot move out of a pointer via `.*`: pointee type `{pt_str}` does not implement `Copy`"
                        ),
                    );
                    return Err(ElabError::Failed(diag));
                }
                let e = elab.body.emit_read_ptr(ptr_e, pointee, range);
                return Ok((e, pointee));
            }
            let (ptr_e, ptr_ty) = elaborate_expr(exec, elab, file, *inner, None)?;
            let pointee = match elab.pool().view(ptr_ty.core) {
                TermData::Pointer(t) => TypeRef::new(t, ptr_ty.env),
                _ => ptr_ty,
            };
            if !elab.modal.contains(UnitModalFlags::IN_UNSAFE)
                && !elab.modal.contains(UnitModalFlags::IN_SPEC)
                && is_type_provably_non_copy(exec, elab, pointee.core)
            {
                let pt_str = elab.format_type_ref(pointee);
                let diag = elab.emit_error(
                    span,
                    Some(2225),
                    format!(
                        "cannot move out of a pointer via `.*`: pointee type `{pt_str}` does not implement `Copy`"
                    ),
                );
                return Err(ElabError::Failed(diag));
            }
            let e = elab.body.emit_read_ptr(ptr_e, pointee, range);
            Ok((e, pointee))
        }
        OwnedExprKind::Tuple(items) => {
            let expected_elems: SmallVec<[TypeRef; 8]> = expected
                .map(|exp| {
                    let mut core = exp.core;
                    let env = exp.env;
                    for _ in 0..4 {
                        match elab.pool().view(core) {
                            TermData::Computation { result, .. }
                            | TermData::ErrorResult { result, .. }
                            | TermData::DeferredErrorResult { result, .. }
                            | TermData::Optional(result) => core = result,
                            _ => break,
                        }
                    }
                    match elab.pool().view(core) {
                        TermData::Tuple(ts) => {
                            ts.into_iter().map(|t| TypeRef::new(t, env)).collect()
                        }
                        TermData::NormalForm { head, args, .. }
                            if elab.pt.fcu.decls.meta(head).is_some_and(|m| {
                                elab.pool().sym_str(m.name) == "Tuple"
                                    && elab
                                        .pt
                                        .fcu
                                        .protocols
                                        .builtin_implementation_packages
                                        .contains(&m.pkg)
                            }) =>
                        {
                            if args.len() == 1 {
                                match elab.pool().view(args[0]) {
                                    TermData::Tuple(ts)
                                    | TermData::ValTuple(ts)
                                    | TermData::ValListConcat { parts: ts, .. } => {
                                        ts.into_iter().map(|t| TypeRef::new(t, env)).collect()
                                    }
                                    _ => args.into_iter().map(|t| TypeRef::new(t, env)).collect(),
                                }
                            } else {
                                args.into_iter().map(|t| TypeRef::new(t, env)).collect()
                            }
                        }
                        _ => SmallVec::new(),
                    }
                })
                .unwrap_or_default();
            let mut ir_items = SmallVec::<[ExprId; 8]>::with_capacity(items.len());
            let mut item_tys = SmallVec::<[TermId; 8]>::with_capacity(items.len());
            for (idx, &it) in items.iter().enumerate() {
                let elem_exp = expected_elems.get(idx).copied();
                let (ie, ity) = elaborate_expr(exec, elab, file, it, elem_exp)?;
                ir_items.push(ie);
                item_tys.push(ity.core);
            }
            let tup_core = elab
                .pool()
                .intern_term(elab.tid(), &TermKey::Tuple(&item_tys));
            let tup_ty = TypeRef::from_closed(tup_core);
            let e = elab.body.emit_tuple(&ir_items, tup_ty, range);
            Ok((e, tup_ty))
        }
        OwnedExprKind::List(items) => {
            let mut ir_items = SmallVec::<[ExprId; 8]>::with_capacity(items.len());
            let mut elem_ty = expected.and_then(|exp| match elab.pool().view(exp.core) {
                TermData::NormalForm { head, args, .. }
                    if elab.pt.fcu.decls.meta(head).is_some_and(|m| {
                        let n = elab.pool().sym_str(m.name);
                        n == "Array" || n == "List"
                    }) =>
                {
                    args.into_iter().next().map(TypeRef::from_closed)
                }
                TermData::Nominal { decl, args }
                    if elab
                        .pt
                        .fcu
                        .decls
                        .meta(decl)
                        .is_some_and(|m| elab.pool().sym_str(m.name) == "List") =>
                {
                    args.into_iter().next().map(TypeRef::from_closed)
                }
                _ => None,
            });
            for &it in items {
                let (ie, ity) = elaborate_expr(exec, elab, file, it, elem_ty)?;
                if elem_ty.is_none() {
                    elem_ty = Some(ity);
                }
                ir_items.push(ie);
            }
            let exp_is_list_or_array =
                expected.is_some_and(|exp| match elab.pool().view(exp.core) {
                    TermData::NormalForm { head, .. } => {
                        elab.pt.fcu.decls.meta(head).is_some_and(|m| {
                            let n = elab.pool().sym_str(m.name);
                            n == "Array" || n == "List"
                        })
                    }
                    TermData::Nominal { decl, .. } => elab
                        .pt
                        .fcu
                        .decls
                        .meta(decl)
                        .is_some_and(|m| elab.pool().sym_str(m.name) == "List"),
                    _ => false,
                });
            let arr_ty = if exp_is_list_or_array {
                expected.unwrap()
            } else if !elab.modal.contains(UnitModalFlags::IN_COMPTIME)
                && elem_ty.is_some_and(|t| t.core != TermId::TYPE)
            {
                let et = elem_ty.map_or(TermId::ANY_TYPE, |t| t.core);
                let arr_sym = elab.intern_sym("Array");
                let arr_decl = crate::sigs::lookup_module_or_prelude_export(
                    elab.pt,
                    elab.module,
                    elab.pkg,
                    arr_sym,
                )
                .or_else(|| {
                    (0..elab.pt.fcu.decls.decl_count())
                        .map(DeclId)
                        .find(|&cand| {
                            elab.pt.fcu.decls.meta(cand).is_some_and(|m| {
                                m.name == arr_sym
                                    && matches!(
                                        m.kind,
                                        DeclKind::NormalFormHead
                                            | DeclKind::Struct
                                            | DeclKind::Const
                                    )
                                    && elab
                                        .pt
                                        .fcu
                                        .protocols
                                        .builtin_implementation_packages
                                        .contains(&m.pkg)
                            })
                        })
                });
                if let Some(ad) = arr_decl {
                    let len_term = if let Ok(i32v) = i32::try_from(items.len()) {
                        elab.pool()
                            .intern_term(elab.tid(), &TermKey::ValIntI32(i32v))
                    } else {
                        let bi = semantic_pool::BigIntData::from_u128(items.len() as u128);
                        elab.pool().intern_term(
                            elab.tid(),
                            &TermKey::ValIntBig {
                                negative: bi.negative,
                                limbs: &bi.limbs,
                            },
                        )
                    };
                    TypeRef::from_closed(elab.pool().intern_term(
                        elab.tid(),
                        &TermKey::NormalForm {
                            head: ad,
                            sort: Sort::Type,
                            args: &[et, len_term],
                        },
                    ))
                } else {
                    TypeRef::from_closed(
                        elab.pool().intern_term(elab.tid(), &TermKey::Tuple(&[et])),
                    )
                }
            } else {
                let et = elem_ty.map_or(TermId::ANY_TYPE, |t| t.core);
                let list_sym = elab.intern_sym("List");
                let list_decl = crate::sigs::lookup_module_or_prelude_export(
                    elab.pt,
                    elab.module,
                    elab.pkg,
                    list_sym,
                )
                .or_else(|| {
                    (0..elab.pt.fcu.decls.decl_count())
                        .map(DeclId)
                        .find(|&cand| {
                            elab.pt.fcu.decls.meta(cand).is_some_and(|m| {
                                m.name == list_sym
                                    && matches!(
                                        m.kind,
                                        DeclKind::NormalFormHead
                                            | DeclKind::Struct
                                            | DeclKind::Const
                                    )
                                    && elab
                                        .pt
                                        .fcu
                                        .protocols
                                        .builtin_implementation_packages
                                        .contains(&m.pkg)
                            })
                        })
                });
                if let Some(ld) = list_decl {
                    TypeRef::from_closed(elab.pool().intern_term(
                        elab.tid(),
                        &TermKey::NormalForm {
                            head: ld,
                            sort: Sort::Type,
                            args: &[et],
                        },
                    ))
                } else {
                    TypeRef::from_closed(
                        elab.pool().intern_term(elab.tid(), &TermKey::Tuple(&[et])),
                    )
                }
            };
            let e = elab.body.emit_array(&ir_items, arr_ty, range);
            Ok((e, arr_ty))
        }
        OwnedExprKind::Object(entries) => {
            let mut out_entries = Vec::with_capacity(entries.len());
            let mut fields = SmallVec::<[(fcu::SymId, TermId); 8]>::new();
            for ent in entries {
                match ent {
                    OwnedObjectEntry::Value(ve) => {
                        let (e, _) = elaborate_expr(exec, elab, file, *ve, None)?;
                        out_entries.push(body_ir::ObjectEntry {
                            name: OptSymId::NONE,
                            value: e,
                        });
                    }
                    OwnedObjectEntry::Property(name, ve, _) => {
                        let (e, ty) = elaborate_expr(exec, elab, file, *ve, None)?;
                        let sym = elab.intern_sym(name);
                        fields.push((sym, ty.core));
                        out_entries.push(body_ir::ObjectEntry {
                            name: OptSymId::some(sym),
                            value: e,
                        });
                    }
                }
            }
            let obj_ty = expected.unwrap_or_else(|| {
                if fields.is_empty() {
                    TypeRef::from_closed(TermId::OBJECT)
                } else {
                    TypeRef::from_closed(
                        elab.pool()
                            .intern_term(elab.tid(), &TermKey::Record(&fields)),
                    )
                }
            });
            let all_named = !fields.is_empty() && out_entries.len() == fields.len();
            let is_runtime_record = !elab.modal.contains(UnitModalFlags::IN_COMPTIME)
                && !matches!(
                    elab.body.header.phase(),
                    Some(body_ir::FunctionPhase::Comptime | body_ir::FunctionPhase::NormalForm)
                )
                && all_named
                && obj_ty.core != TermId::OBJECT;
            let e = if is_runtime_record {
                let vals: SmallVec<[ExprId; 8]> = out_entries.iter().map(|oe| oe.value).collect();
                elab.body.emit_anon_record(&vals, obj_ty, range)
            } else {
                elab.body.emit_object(&out_entries, obj_ty, range)
            };
            Ok((e, obj_ty))
        }
        OwnedExprKind::Closure {
            params,
            ret_ty,
            body,
        } => elaborate_closure_expr(exec, elab, file, params, *ret_ty, *body, expected, span),

        OwnedExprKind::ErrorNew(inner) => {
            let (v_e, v_ty) = elaborate_expr(exec, elab, file, *inner, None)?;
            let err_ty = if let Some(exp_raw) = expected {
                let exp = unwrap_computation(elab.pool(), exp_raw);
                match elab.pool().view(exp.core) {
                    TermData::ErrorResult { errors, .. } => {
                        let errs_vec: SmallVec<[TermId; 4]> = errors.into_iter().collect();
                        if !errs_vec.is_empty()
                            && v_ty.core != TermId::ANY_TYPE
                            && !matches!(
                                elab.pool().view(v_ty.core),
                                TermData::Bound { .. } | TermData::Rigid { .. }
                            )
                            && !errs_vec.iter().any(|&et| {
                                et == v_ty.core
                                    || et == TermId::ANY_TYPE
                                    || matches!(
                                        elab.pool().view(et),
                                        TermData::Bound { .. } | TermData::Rigid { .. }
                                    )
                            })
                        {
                            let err_str = elab.format_type_ref(v_ty);
                            let exp_str = elab.format_type_ref(exp);
                            let diag = elab.emit_error(
                                span,
                                Some(2202),
                                format!(
                                    "error type mismatch: `{err_str}` is not in expected error row `{exp_str}`"
                                ),
                            );
                            return Err(ElabError::Failed(diag));
                        }
                        exp
                    }
                    TermData::DeferredErrorResult { .. }
                    | TermData::Bound { .. }
                    | TermData::Rigid { .. } => exp,
                    _ if exp.core == TermId::ANY_TYPE => exp,
                    _ => {
                        let exp_str = elab.format_type_ref(exp);
                        let diag = elab.emit_error(
                            span,
                            Some(2202),
                            format!(
                                "cannot construct `error` value in non-error expected type `{exp_str}`"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
            } else {
                TypeRef::from_closed(elab.pool().intern_term(
                    elab.tid(),
                    &TermKey::ErrorResult {
                        errors: &[v_ty.core],
                        result: TermId::NEVER,
                    },
                ))
            };
            let e = elab
                .body
                .emit_error_convert(ErrorConversion::Failure, v_e, err_ty, range);
            Ok((e, err_ty))
        }
        OwnedExprKind::ErrorPropagate(inner) => {
            let (v_e, v_ty) = elaborate_expr(exec, elab, file, *inner, None)?;
            let v_ty = unwrap_computation(elab.pool(), v_ty);
            match elab.pool().view(v_ty.core) {
                TermData::ErrorResult { errors, result } => {
                    let ok_ty = TypeRef::new(result, v_ty.env);
                    let ret_ty = elab
                        .expected_return_ty
                        .map(|e| unwrap_computation(elab.pool(), e))
                        .unwrap_or(v_ty);
                    let is_sym_err = |pool: &semantic_pool::SemanticPool, e: TermId| -> bool {
                        e == TermId::ANY_TYPE
                            || matches!(
                                pool.view(e),
                                TermData::Rigid { .. }
                                    | TermData::Bound { .. }
                                    | TermData::NormalForm { .. }
                                    | TermData::AssociatedType { .. }
                                    | TermData::FieldType { .. }
                                    | TermData::ComptimeCall { .. }
                            )
                    };
                    if let Some(raw_ret) = elab.expected_return_ty {
                        let enc_ret = unwrap_computation(elab.pool(), raw_ret);
                        let mut ret_errors: SmallVec<[TermId; 4]> = SmallVec::new();
                        let mut ret_has_sym = false;
                        let mut cur = enc_ret.core;
                        for _ in 0..8 {
                            if is_sym_err(elab.pool(), cur) {
                                ret_has_sym = true;
                                break;
                            }
                            match elab.pool().view(cur) {
                                TermData::DeferredErrorResult { .. } => {
                                    ret_has_sym = true;
                                    break;
                                }
                                TermData::ErrorResult { errors: re, result } => {
                                    for e in re {
                                        if is_sym_err(elab.pool(), e) {
                                            ret_has_sym = true;
                                        } else {
                                            ret_errors.push(e);
                                        }
                                    }
                                    cur = result;
                                }
                                _ => break,
                            }
                        }
                        if !ret_has_sym {
                            for &err_t in &errors {
                                if !is_sym_err(elab.pool(), err_t) && !ret_errors.contains(&err_t) {
                                    let err_s = elab.format_type_ref(TypeRef::from_closed(err_t));
                                    let ret_s = elab.format_type_ref(enc_ret);
                                    let diag = elab.emit_error(
                                        span,
                                        Some(2241),
                                        format!(
                                            "cannot propagate error `{err_s}` into enclosing return type `{ret_s}`"
                                        ),
                                    );
                                    return Err(ElabError::Failed(diag));
                                }
                            }
                        }
                    }
                    let ok_loc = elab.alloc_local(
                        ok_ty,
                        LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
                        u32::MAX,
                        OptSymId::NONE,
                    );
                    let ok_wild = elab.body.pat_wild(range);
                    let ok_bind = elab.body.pat_binding(ok_loc, ok_wild, range);
                    let ok_pat = elab.body.pat_error_result(OptTermId::NONE, ok_bind, range);
                    let ok_body = elab.body.emit_local(ok_loc, ok_ty, range);
                    let mut ir_arms = SmallVec::<[MatchArmRef; 4]>::new();
                    ir_arms.push(MatchArmRef {
                        pattern: ok_pat,
                        guard: ExprId::NONE,
                        body: ok_body,
                    });
                    let mut sorted_errors: SmallVec<[TermId; 4]> = errors.into_iter().collect();
                    sort_errors_canonical(elab.pt.fcu, &mut sorted_errors);
                    for err_t in sorted_errors {
                        let err_tr = TypeRef::from_closed(err_t);
                        let err_loc = elab.alloc_local(
                            err_tr,
                            LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
                            u32::MAX,
                            OptSymId::NONE,
                        );
                        let ew = elab.body.pat_wild(range);
                        let eb = elab.body.pat_binding(err_loc, ew, range);
                        let ep = elab
                            .body
                            .pat_error_result(OptTermId::some(err_t), eb, range);
                        let ev = elab.body.emit_local(err_loc, err_tr, range);
                        let wrapped = elab.body.emit_error_convert(
                            ErrorConversion::Failure,
                            ev,
                            ret_ty,
                            range,
                        );
                        let ret_e = elab.body.emit_return(
                            wrapped,
                            TypeRef::from_closed(TermId::NEVER),
                            range,
                        );
                        ir_arms.push(MatchArmRef {
                            pattern: ep,
                            guard: ExprId::NONE,
                            body: ret_e,
                        });
                    }
                    let e = elab.body.emit_match(
                        v_e,
                        body_ir::MatchPlanIdx::NONE,
                        &ir_arms,
                        ok_ty,
                        range,
                    );
                    Ok((e, ok_ty))
                }
                TermData::DeferredErrorResult { result, .. } => {
                    let ok_ty = TypeRef::new(result, v_ty.env);
                    let e =
                        elab.body
                            .emit_error_convert(ErrorConversion::Success, v_e, ok_ty, range);
                    Ok((e, ok_ty))
                }
                _ => Ok((v_e, v_ty)),
            }
        }
        OwnedExprKind::ErrorHandle {
            value,
            before,
            arms,
            after,
        } => elaborate_error_handle_expr(
            exec,
            elab,
            file,
            *value,
            before.as_deref(),
            arms,
            after.as_deref(),
            expected,
            span,
        ),
        OwnedExprKind::OptionPropagate(inner) => {
            let (v_e, v_ty) = elaborate_expr(exec, elab, file, *inner, None)?;
            match elab.pool().view(v_ty.core) {
                TermData::Optional(t) => {
                    let inner_ty = TypeRef::new(t, v_ty.env);
                    let ret_ty = elab
                        .expected_return_ty
                        .map(|e| unwrap_computation(elab.pool(), e))
                        .unwrap_or(v_ty);
                    if let Some(raw_ret) = elab.expected_return_ty {
                        let enc_ret = unwrap_computation(elab.pool(), raw_ret);
                        let enc_allows_opt = enc_ret.core == TermId::ANY_TYPE
                            || matches!(
                                elab.pool().view(enc_ret.core),
                                TermData::Optional(_)
                                    | TermData::Bound { .. }
                                    | TermData::Rigid { .. }
                                    | TermData::NormalForm { .. }
                                    | TermData::AssociatedType { .. }
                                    | TermData::FieldType { .. }
                                    | TermData::ComptimeCall { .. }
                            );
                        if !enc_allows_opt {
                            let ret_s = elab.format_type_ref(enc_ret);
                            let diag = elab.emit_error(
                                span,
                                Some(2241),
                                format!(
                                    "cannot use `?` optional propagation in function returning non-optional type `{ret_s}`"
                                ),
                            );
                            return Err(ElabError::Failed(diag));
                        }
                    }
                    let ok_loc = elab.alloc_local(
                        inner_ty,
                        LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
                        u32::MAX,
                        OptSymId::NONE,
                    );
                    let ok_wild = elab.body.pat_wild(range);
                    let ok_bind = elab.body.pat_binding(ok_loc, ok_wild, range);
                    let ok_pat = elab.body.pat_optional_present(ok_bind, range);
                    let ok_body = elab.body.emit_local(ok_loc, inner_ty, range);
                    let null_pat = elab.body.pat_optional_absent(range);
                    let null_val = elab.body.emit_optional_absent(ret_ty, range);
                    let null_ret =
                        elab.body
                            .emit_return(null_val, TypeRef::from_closed(TermId::NEVER), range);
                    let ir_arms = [
                        MatchArmRef {
                            pattern: ok_pat,
                            guard: ExprId::NONE,
                            body: ok_body,
                        },
                        MatchArmRef {
                            pattern: null_pat,
                            guard: ExprId::NONE,
                            body: null_ret,
                        },
                    ];
                    let e = elab.body.emit_match(
                        v_e,
                        body_ir::MatchPlanIdx::NONE,
                        &ir_arms,
                        inner_ty,
                        range,
                    );
                    Ok((e, inner_ty))
                }
                _ => Ok((v_e, v_ty)),
            }
        }
        OwnedExprKind::EffectRequest(inner) => {
            elab.body.header.flags |= BodyFlags::HAS_EFFECTS;
            let (v_e, v_ty) = elaborate_expr(exec, elab, file, *inner, expected)?;
            // Collect requested effect declaration(s) from either an `ExprView::EffectRequest`
            // (`ping()#`) or a `TermData::Computation` (`effectful()#`).
            let mut req_decls: SmallVec<[DeclId; 4]> = SmallVec::new();
            if let body_ir::ExprView::EffectRequest { operation, .. } = elab.body.expr_view(v_e) {
                req_decls.push(operation.declaration);
            } else if let TermData::Computation { effects, .. } = elab.pool().view(v_ty.core) {
                for op in effects {
                    req_decls.push(op.decl);
                }
            }
            if !req_decls.is_empty() {
                check_effect_decls_allowed(elab, &req_decls, span)?;
            }
            let res_ty = unwrap_computation(elab.pool(), v_ty);
            if matches!(
                elab.body.expr_view(v_e),
                body_ir::ExprView::EffectRequest { .. }
            ) {
                return Ok((v_e, res_ty));
            }
            let e = elab.body.emit_effect_run(v_e, &[], res_ty, range);
            Ok((e, res_ty))
        }
        OwnedExprKind::EffectHandle(comp, arms) => {
            elab.body.header.flags |= BodyFlags::HAS_EFFECTS;
            elaborate_effect_handle_expr(exec, elab, file, *comp, arms, expected, span)
        }
        OwnedExprKind::Resume(opt) => {
            if elab.effects.is_empty() && !elab.undo.in_speculative_probe() {
                let diag = elab.emit_error(
                    span,
                    Some(2244),
                    "`resume` is only valid inside an effect handler arm",
                );
                return Err(ElabError::Failed(diag));
            }
            let resume_exp = elab.effects.last().map(|f| f.resume_input_ty);
            let resume_out_ty = elab.effects.last().map(|f| f.resume_output_ty);
            let (v_e, v_ty) = match opt {
                Some(v) => {
                    let (raw_e, raw_ty) = elaborate_expr(exec, elab, file, *v, resume_exp)?;
                    coerce_to_expected_wrapper(elab, raw_e, raw_ty, resume_exp, range)
                }
                None => {
                    let t = TypeRef::from_closed(TermId::VOID);
                    (elab.body.emit_unit(t, range), t)
                }
            };
            if let Some(exp) = resume_exp {
                unify_expected(elab, v_ty, exp, span)?;
            }
            let res_ty = resume_out_ty.unwrap_or(v_ty);
            let e = elab.body.emit_effect_resume(v_e, res_ty, range);
            Ok((e, res_ty))
        }
        OwnedExprKind::CodeQuote(quoted, subs) => {
            elaborate_code_quote(exec, elab, file, *quoted, subs, expected, span)
        }
        OwnedExprKind::CodePatternQuote(quoted_pat, subs) => {
            elaborate_code_pattern_quote(exec, elab, file, *quoted_pat, subs, expected, span)
        }
        OwnedExprKind::CodeSplice(code_e, subs) => {
            elaborate_code_splice(exec, elab, file, *code_e, subs, expected, span)
        }
        OwnedExprKind::Assumes(cond) => {
            elab.body.header.flags |= BodyFlags::HAS_SPEC_OPS;
            let (c_e, _) = elaborate_expr(
                exec,
                elab,
                file,
                *cond,
                Some(TypeRef::from_closed(TermId::BOOL)),
            )?;
            let e = elab.body.emit_predicate(
                PredicateKind::Require,
                Some(PredicateRole::Assume),
                c_e,
                TypeRef::from_closed(TermId::VOID),
                range,
            );
            Ok((e, TypeRef::from_closed(TermId::VOID)))
        }
        OwnedExprKind::Asserts(cond) => {
            elab.body.header.flags |= BodyFlags::HAS_SPEC_OPS;
            let (c_e, _) = elaborate_expr(
                exec,
                elab,
                file,
                *cond,
                Some(TypeRef::from_closed(TermId::BOOL)),
            )?;
            let e = elab.body.emit_predicate(
                PredicateKind::Check,
                Some(PredicateRole::Assert),
                c_e,
                TypeRef::from_closed(TermId::VOID),
                range,
            );
            Ok((e, TypeRef::from_closed(TermId::VOID)))
        }
        OwnedExprKind::Invariant(cond) => {
            elab.body.header.flags |= BodyFlags::HAS_SPEC_OPS;
            let (c_e, _) = elaborate_expr(
                exec,
                elab,
                file,
                *cond,
                Some(TypeRef::from_closed(TermId::BOOL)),
            )?;
            let e = elab.body.emit_predicate(
                PredicateKind::Check,
                Some(PredicateRole::Invariant),
                c_e,
                TypeRef::from_closed(TermId::VOID),
                range,
            );
            Ok((e, TypeRef::from_closed(TermId::VOID)))
        }
        OwnedExprKind::Decreases(metric) => {
            elab.body.header.flags |= BodyFlags::HAS_SPEC_OPS;
            let (m_e, m_ty) = elaborate_expr(exec, elab, file, *metric, None)?;
            let e = elab.body.emit_predicate(
                PredicateKind::Check,
                Some(PredicateRole::LoopDecreases),
                m_e,
                m_ty,
                range,
            );
            Ok((e, TypeRef::from_closed(TermId::VOID)))
        }
        OwnedExprKind::TakeCell(target) => {
            elab.body.header.flags |= BodyFlags::HAS_SPEC_OPS;
            let is_place = matches!(
                file.expr(*target).kind,
                OwnedExprKind::UnresolvedIdent(_)
                    | OwnedExprKind::ResolvedDef { .. }
                    | OwnedExprKind::Path { .. }
                    | OwnedExprKind::Projection(..)
                    | OwnedExprKind::Index(..)
                    | OwnedExprKind::Deref(_)
                    | OwnedExprKind::MultiDeref(_)
            );
            if !is_place {
                let diag = elab.emit_error(
                    span,
                    Some(2250),
                    "`'cell` requires a place expression, not a temporary rvalue",
                );
                return Err(ElabError::Failed(diag));
            }
            let (t_e, _) = elaborate_expr(exec, elab, file, *target, None)?;
            let ty = TypeRef::from_closed(TermId::MEMORY_VIEW);
            let e = elab
                .body
                .emit_mem_spec_unary(MemSpecUnaryOp::CellView, t_e, ty, range);
            Ok((e, ty))
        }
        OwnedExprKind::TakeRefCell { target, range: rng } => {
            elab.body.header.flags |= BodyFlags::HAS_SPEC_OPS;
            let (t_e, t_ty) = elaborate_expr(exec, elab, file, *target, None)?;
            if t_ty.core != TermId::ANY_TYPE
                && !matches!(
                    elab.pool().view(t_ty.core),
                    TermData::Pointer(_) | TermData::Bound { .. } | TermData::Rigid { .. }
                )
            {
                let got_str = elab.format_type_ref(t_ty);
                let diag = elab.emit_error(
                    span,
                    Some(2251),
                    format!("`'refcell` requires a pointer operand, found `{got_str}`"),
                );
                return Err(ElabError::Failed(diag));
            }
            let r_e = match rng {
                Some(re) => elaborate_expr(exec, elab, file, *re, None)?.0,
                None => ExprId::NONE,
            };
            let ty = TypeRef::from_closed(TermId::MEMORY_VIEW);
            let e = elab.body.emit_mem_ref_cell_view(t_e, r_e, ty, range);
            Ok((e, ty))
        }
        OwnedExprKind::TakeTagName(inner) => {
            let (v_e, v_ty) = elaborate_expr(exec, elab, file, *inner, None)?;
            let str_ty = TypeRef::from_closed(TermId::STR);
            if let body_ir::ExprView::LitSym(sym) = elab.body.expr_view(v_e) {
                return Ok((elab.body.emit_lit_str(sym, str_ty, range), str_ty));
            }
            if let body_ir::ExprView::Variant {
                declaration, index, ..
            } = elab.body.expr_view(v_e)
                && let Ok(hdr) = elab.pt.ensure_nominal_header(declaration, exec).copied()
            {
                let variants = decode_nominal_variants(elab.pool(), hdr.variants);
                if let Some(v) = variants.get(index as usize) {
                    return Ok((elab.body.emit_lit_str(v.name, str_ty, range), str_ty));
                }
            }
            if let TermData::Nominal { decl, .. } = elab.pool().view(v_ty.core)
                && let Ok(hdr) = elab.pt.ensure_nominal_header(decl, exec).copied()
                && matches!(hdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum)
            {
                let variants = decode_nominal_variants(elab.pool(), hdr.variants);
                if !variants.is_empty() {
                    let mut arms = SmallVec::<[body_ir::MatchArmRef; 8]>::new();
                    for (idx, v) in variants.iter().enumerate() {
                        let wilds: SmallVec<[body_ir::PatId; 4]> = (0..v.fields.len())
                            .map(|_| elab.body.pat_wild(range))
                            .collect();
                        let pat = elab.body.pat_variant(decl, idx as u32, &wilds, range);
                        let body = elab.body.emit_lit_str(v.name, str_ty, range);
                        arms.push(body_ir::MatchArmRef {
                            pattern: pat,
                            guard: ExprId::NONE,
                            body,
                        });
                    }
                    let e = elab.body.emit_match(
                        v_e,
                        body_ir::MatchPlanIdx::NONE,
                        &arms,
                        str_ty,
                        range,
                    );
                    return Ok((e, str_ty));
                }
            }
            let e = elab.body.emit_unary_conv(
                body_ir::UnaryConvOp::PrimitiveConvert,
                v_e,
                str_ty,
                range,
            );
            Ok((e, str_ty))
        }
        OwnedExprKind::TakeAttribute(inner) => {
            let (v_e, _) = elaborate_expr(exec, elab, file, *inner, None)?;
            let obj_ty = TypeRef::from_closed(TermId::OBJECT);
            let e = elab.body.emit_reflect_unary(
                body_ir::ReflectUnaryOp::DefinitionAttributes,
                v_e,
                obj_ty,
                range,
            );
            Ok((e, obj_ty))
        }
        OwnedExprKind::TakeOld(inner) => elaborate_expr(exec, elab, file, *inner, expected),
        OwnedExprKind::TakeBitVec(inner) => {
            let (v_e, v_ty) = elaborate_expr(exec, elab, file, *inner, None)?;
            fn bit_width_of_term(
                exec: &FcuElabExecutor,
                elab: &mut UnitElab<'_, '_, '_>,
                ty: TermId,
                depth: u32,
            ) -> Option<u32> {
                if depth > 12 {
                    return None;
                }
                match elab.pool().view(ty) {
                    TermData::Primitive(Primitive::Bool) => Some(if depth == 0 { 8 } else { 1 }),
                    TermData::Primitive(Primitive::I8 | Primitive::U8) => Some(8),
                    TermData::Primitive(
                        Primitive::I16 | Primitive::U16 | Primitive::F16 | Primitive::Bf16,
                    ) => Some(16),
                    TermData::Primitive(
                        Primitive::I32 | Primitive::U32 | Primitive::F32 | Primitive::Char,
                    ) => Some(32),
                    TermData::Primitive(
                        Primitive::I64
                        | Primitive::U64
                        | Primitive::F64
                        | Primitive::Isize
                        | Primitive::Usize,
                    ) => Some(64),
                    TermData::Primitive(Primitive::I128 | Primitive::U128) => Some(128),
                    TermData::Primitive(Primitive::BitVec(w)) => Some(w),
                    TermData::Nominal { decl, args } => {
                        let arg_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
                        let hdr = elab.pt.ensure_nominal_header(decl, exec).ok().copied()?;
                        match hdr.kind {
                            DeclKind::Newtype => {
                                let fields =
                                    comptime_vm::decode_nominal_fields(elab.pool(), hdr.fields);
                                let ft = fields.first()?.ty;
                                let inst = if arg_vec.is_empty() {
                                    ft
                                } else {
                                    subst_term(elab.pool(), elab.tid(), ft, 0, &arg_vec)
                                };
                                bit_width_of_term(exec, elab, inst, depth + 1)
                            }
                            DeclKind::Struct | DeclKind::SyntheticStruct
                                if hdr.packed_mode == semantic_pool::PackedMode::Bit as u8 =>
                            {
                                let fields =
                                    comptime_vm::decode_nominal_fields(elab.pool(), hdr.fields);
                                let mut total = 0u32;
                                for f in fields {
                                    let inst = if arg_vec.is_empty() {
                                        f.ty
                                    } else {
                                        subst_term(elab.pool(), elab.tid(), f.ty, 0, &arg_vec)
                                    };
                                    total += bit_width_of_term(exec, elab, inst, depth + 1)?;
                                }
                                Some(total)
                            }
                            DeclKind::Enum | DeclKind::SyntheticEnum => elab
                                .pt
                                .fcu
                                .pattern_enums
                                .read()
                                .get(&decl)
                                .map(|pe| pe.bit_width),
                            _ => None,
                        }
                    }
                    _ => None,
                }
            }
            let width = bit_width_of_term(exec, elab, v_ty.core, 0).unwrap_or(64u32);
            let bv_core = elab
                .pool()
                .intern_term(elab.tid(), &TermKey::Primitive(Primitive::BitVec(width)));
            let bv_ty = TypeRef::new(bv_core, v_ty.env);
            let e = elab
                .body
                .emit_unary_conv(body_ir::UnaryConvOp::TakeBits, v_e, bv_ty, range);
            Ok((e, bv_ty))
        }
        OwnedExprKind::Cast(val, ty_expr) => {
            let scope = current_type_scope(elab);
            let target_ty = eval_type_expr_to_type_ref(exec, elab, file, *ty_expr, &scope)?;
            let val_is_intrinsic_call = matches!(
                &file.expr(*val).kind,
                OwnedExprKind::Application(callee, _)
                    if matches!(
                        file.expr(*callee).kind,
                        OwnedExprKind::TakeIntrinsic(_) | OwnedExprKind::Builtin(_)
                    )
            );
            let (v_e, v_ty) = if val_is_intrinsic_call {
                elaborate_expr(exec, elab, file, *val, Some(target_ty))?
            } else {
                elaborate_expr(exec, elab, file, *val, None)?
            };
            if val_is_intrinsic_call && v_ty.core == target_ty.core {
                return Ok((v_e, target_ty));
            }
            if v_ty.core == TermId::ANY_TYPE {
                if let body_ir::ExprView::Intrinsic {
                    family,
                    variant,
                    binding,
                    inputs,
                } = elab.body.expr_view(v_e)
                {
                    let inputs_copy: SmallVec<[ExprId; 8]> = inputs.iter().collect();
                    let updated_binding = binding.map(|mut b| {
                        b.sig_term = target_ty.core;
                        b
                    });
                    let e = elab.body.emit_intrinsic(
                        family,
                        variant,
                        updated_binding,
                        &inputs_copy,
                        target_ty,
                        range,
                    );
                    return Ok((e, target_ty));
                }
            }
            if !is_in_unsafe_or_exempt(elab)
                && v_ty.core != TermId::ANY_TYPE
                && v_ty.core != target_ty.core
                && !matches!(
                    elab.pool().view(target_ty.core),
                    TermData::TraitObject { .. }
                )
                && (matches!(elab.pool().view(v_ty.core), TermData::Pointer(_))
                    || matches!(elab.pool().view(target_ty.core), TermData::Pointer(_)))
            {
                let src_str = elab.format_type_ref(v_ty);
                let dst_str = elab.format_type_ref(target_ty);
                let diag = elab.emit_error(
                    span,
                    Some(2263),
                    format!(
                        "pointer cast `{src_str}.as({dst_str})` requires an `unsafe` function or block"
                    ),
                );
                return Err(ElabError::Failed(diag));
            }
            if let TermData::Nominal { decl, .. } = elab.pool().view(target_ty.core) {
                let _ = elab.pt.ensure_nominal_header(decl, exec);
            }
            if !matches!(
                elab.pool().view(target_ty.core),
                TermData::TraitObject { .. }
            ) && !is_valid_as_cast(elab.pt.fcu, v_ty.core, target_ty.core)
            {
                let src_str = elab.format_type_ref(v_ty);
                let dst_str = elab.format_type_ref(target_ty);
                let msg = if is_non_exhaustive_pattern_enum(elab.pt.fcu, target_ty.core) {
                    format!(
                        "invalid conversion: cannot cast `{src_str}` to non-exhaustive pattern enum `{dst_str}` with `.as(...)`; use `{dst_str}.try_from(...)`"
                    )
                } else {
                    format!(
                        "invalid conversion: cannot cast `{src_str}` to `{dst_str}` with `.as(...)`"
                    )
                };
                let diag = elab.emit_error(span, Some(2269), msg);
                return Err(ElabError::Failed(diag));
            }
            let e = elab.body.emit_unary_conv(
                body_ir::UnaryConvOp::PrimitiveConvert,
                v_e,
                target_ty,
                range,
            );
            Ok((e, target_ty))
        }
        OwnedExprKind::DynCast(val, trait_expr) => {
            let scope = current_type_scope(elab);
            let (v_e, v_ty) = elaborate_expr(exec, elab, file, *val, None)?;
            let Some((iface, trait_args)) =
                crate::sigs::eval_trait_application(exec, elab.pt, file, *trait_expr, &scope)?
            else {
                let got_ty = eval_type_expr(exec, elab.pt, file, *trait_expr, &scope)
                    .unwrap_or(TermId::ANY_TYPE);
                let got_str = elab.format_term(got_ty);
                let diag = elab.emit_error(
                    file.expr(*trait_expr).span,
                    Some(2265),
                    format!("expected a trait in `.dyn(...)`, found `{got_str}`"),
                );
                return Err(ElabError::Failed(diag));
            };
            let (by_pointer, subj_core) = match elab.pool().view(v_ty.core) {
                TermData::Pointer(inner) => (true, inner),
                _ => (false, v_ty.core),
            };
            if !elab.undo.in_speculative_probe()
                && subj_core != TermId::ANY_TYPE
                && !matches!(
                    elab.pool().view(subj_core),
                    TermData::TraitObject { interface, .. } if interface == iface
                )
            {
                let phase = if elab.modal.contains(UnitModalFlags::IN_COMPTIME) {
                    QueryPhase::Comptime
                } else {
                    QueryPhase::Runtime
                };
                let qctx =
                    ImplQueryContext::new(&elab.local_impl_overlay, &elab.mounted_named_impls);
                let mut world = FcuPtcWorld::new(elab.pt.fcu);
                let mut adapter = FcuPtcAdapter::new(&elab.ptc, &mut world, elab.tid());
                let mut budget = TyBudget::default();
                let ta4: SmallVec<[TermId; 4]> = trait_args.iter().copied().collect();
                let goal =
                    fcu_tyres::TraitGoal::new(TypeRef::from_closed(subj_core), iface, ta4, phase);
                let outcome = fcu_tyres::discharge_trait_goal(
                    elab.pt,
                    Some(exec),
                    &qctx,
                    &elab.capabilities,
                    &goal,
                    &mut adapter,
                    &mut budget,
                );
                if matches!(outcome, fcu_tyres::CapabilityOutcome::Unsatisfied) {
                    let subj_str = elab.format_term(subj_core);
                    let trait_name = elab
                        .pt
                        .fcu
                        .decls
                        .meta(iface)
                        .map(|m| elab.pool().sym_str(m.name).to_string())
                        .unwrap_or_else(|| format!("trait#{}", iface.0));
                    let diag = elab.emit_error(
                        span,
                        Some(2237),
                        format!(
                            "cannot cast `{subj_str}` to `dyn {trait_name}`: `{subj_str}` does not implement `{trait_name}`"
                        ),
                    );
                    return Err(ElabError::Failed(diag));
                }
            }
            let dyn_core = elab.pool().intern_term(
                elab.tid(),
                &TermKey::TraitObject {
                    interface: iface,
                    args: &trait_args,
                },
            );
            let dyn_ty = TypeRef::new(dyn_core, v_ty.env);
            let raw_args: SmallVec<[u32; 4]> = trait_args.iter().map(|t| t.0).collect();
            let iface_args_slice = if raw_args.is_empty() {
                fcu::ExtraSlice::EMPTY
            } else {
                elab.pool().alloc_extra(elab.tid(), &raw_args)
            };
            let e = elab.body.emit_dyn_cast(
                v_e,
                iface,
                iface_args_slice,
                TypeRef::new(subj_core, v_ty.env),
                by_pointer,
                &[],
                &[],
                dyn_ty,
                range,
            );
            Ok((e, dyn_ty))
        }
        OwnedExprKind::TraitBound(..) => {
            let b = try_eval_comptime_bool(exec, elab, file, expr_id).unwrap_or(true);
            let ty = TypeRef::from_closed(TermId::BOOL);
            Ok((elab.body.emit_lit_bool(b, ty, range), ty))
        }
        OwnedExprKind::TypeOf(inner) => {
            let (_, inner_ty) = elaborate_expr(exec, elab, file, *inner, None)?;
            let ty_ty = TypeRef::from_closed(TermId::TYPE);
            let e = elab.body.emit_type_value(inner_ty, ty_ty, range);
            Ok((e, ty_ty))
        }
        OwnedExprKind::TyPtr(inner) | OwnedExprKind::TyOptional(inner) => {
            let scope = current_type_scope(elab);
            let ty_ty = TypeRef::from_closed(TermId::TYPE);
            let static_ty = eval_type_expr(exec, elab.pt, file, expr_id, &scope).ok();
            let needs_dynamic = elab.modal.contains(UnitModalFlags::IN_COMPTIME)
                && static_ty
                    .is_none_or(|t| crate::sigs::term_contains_any_marker(elab.pool(), t, 0));
            if needs_dynamic {
                let (inner_e, _) = elaborate_expr(exec, elab, file, *inner, Some(ty_ty))?;
                let op = if matches!(expr.kind, OwnedExprKind::TyPtr(_)) {
                    body_ir::TypeUnaryOp::PointerType
                } else {
                    body_ir::TypeUnaryOp::OptionalType
                };
                let e = elab.body.emit_type_unary(op, inner_e, ty_ty, range);
                Ok((e, ty_ty))
            } else {
                let t = match static_ty {
                    Some(t) => t,
                    None => eval_type_expr(exec, elab.pt, file, expr_id, &scope)?,
                };
                let e = elab
                    .body
                    .emit_type_value(TypeRef::from_closed(t), ty_ty, range);
                Ok((e, ty_ty))
            }
        }
        OwnedExprKind::TyTraitObject(_)
        | OwnedExprKind::RefinedType { .. }
        | OwnedExprKind::LiftType(_)
        | OwnedExprKind::TyFn { .. }
        | OwnedExprKind::TyFnArrow(..)
        | OwnedExprKind::ErrorQualifiedType(..)
        | OwnedExprKind::EffectQualifiedType(..)
        | OwnedExprKind::ReachabilityQualifiedType { .. }
        | OwnedExprKind::TyVoid
        | OwnedExprKind::TyNoReturn
        | OwnedExprKind::TyAny
        | OwnedExprKind::TyType
        | OwnedExprKind::TySelf
        | OwnedExprKind::Builtin(_) => {
            let scope = current_type_scope(elab);
            let t = eval_type_expr(exec, elab.pt, file, expr_id, &scope)?;
            let ty_ty = TypeRef::from_closed(TermId::TYPE);
            let e = elab
                .body
                .emit_type_value(TypeRef::from_closed(t), ty_ty, range);
            Ok((e, ty_ty))
        }
        OwnedExprKind::Attributed(attr_expr, target_expr) => {
            if crate::sigs::extract_type_abi_attr(file, *attr_expr).is_some() {
                let scope = current_type_scope(elab);
                let t = eval_type_expr(exec, elab.pt, file, expr_id, &scope)?;
                let ty_ty = TypeRef::from_closed(TermId::TYPE);
                let e = elab
                    .body
                    .emit_type_value(TypeRef::from_closed(t), ty_ty, range);
                return Ok((e, ty_ty));
            }
            elaborate_expr(exec, elab, file, *target_expr, expected)
        }
        OwnedExprKind::DstDeref(inner) => {
            if elab.modal.contains(UnitModalFlags::IN_COMPTIME) {
                let diag = elab.emit_error(
                    span,
                    Some(2210),
                    "pointer operations cannot execute at comptime",
                );
                return Err(ElabError::Failed(diag));
            }
            let (ptr_e, ptr_ty) = elaborate_expr(exec, elab, file, *inner, None)?;
            if !matches!(elab.pool().view(ptr_ty.core), TermData::Pointer(_)) {
                let diag =
                    elab.emit_error(span, Some(2224), "`'dst_deref` requires a pointer operand");
                return Err(ElabError::Failed(diag));
            }
            // Keep pointer representation `*T` so unsized DST match inspects memory in-place
            // without attempting a fixed-width value load of an unsized type.
            Ok((ptr_e, ptr_ty))
        }
        OwnedExprKind::MultiDeref(inner) => {
            if elab.modal.contains(UnitModalFlags::IN_COMPTIME) {
                let diag = elab.emit_error(
                    span,
                    Some(2210),
                    "pointer operations cannot execute at comptime",
                );
                return Err(ElabError::Failed(diag));
            }
            let (mut cur_e, mut cur_ty) = elaborate_expr(exec, elab, file, *inner, None)?;
            if !matches!(elab.pool().view(cur_ty.core), TermData::Pointer(_)) {
                let diag = elab.emit_error(
                    span,
                    Some(2224),
                    "multi-dereference `.*+` requires a pointer operand",
                );
                return Err(ElabError::Failed(diag));
            }
            while let TermData::Pointer(pointee) = elab.pool().view(cur_ty.core) {
                if !matches!(elab.pool().view(pointee), TermData::Pointer(_)) {
                    let missing_copy = if is_type_provably_non_copy(exec, elab, pointee) {
                        true
                    } else if matches!(elab.pool().view(pointee), TermData::Rigid { .. }) {
                        // Unconstrained generic type parameter `T`: require `T :- Copy` capability.
                        !rigid_has_copy_capability(exec, elab, pointee)
                    } else {
                        false
                    };
                    if missing_copy {
                        let diag = elab.emit_error(
                            span,
                            Some(2225),
                            "cannot move out of a pointer via `.*+`: pointee type does not implement `Copy`",
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
                let pty = TypeRef::new(pointee, cur_ty.env);
                cur_e = elab.body.emit_read_ptr(cur_e, pty, range);
                cur_ty = pty;
            }
            Ok((cur_e, cur_ty))
        }
        OwnedExprKind::Defer(inner) => {
            let prev_defer = elab.modal.contains(UnitModalFlags::ALLOW_OPEN_DEFER);
            elab.modal.insert(UnitModalFlags::ALLOW_OPEN_DEFER);
            let res = elaborate_expr(exec, elab, file, *inner, expected);
            if !prev_defer {
                elab.modal.remove(UnitModalFlags::ALLOW_OPEN_DEFER);
            }
            let (ir, ty) = res?;
            if term_contains_symbolic_binder(elab.pool(), ty.core, 0)
                || matches!(
                    elab.pool().view(ty.core),
                    TermData::DeferredErrorResult { .. }
                )
            {
                elab.record_residual(DeferredResidual {
                    kind: DeferredResidualKind::DeferExpr,
                    expr: Some(ir),
                    term: Some(ty.core),
                    span,
                    detail: "explicit `defer` expression preserved for instantiation".into(),
                });
            }
            Ok((ir, ty))
        }
        OwnedExprKind::InlineFor {
            pat, iter, body, ..
        } => {
            if is_in_comptime_context(elab) {
                let diag = elab.emit_error(
                    span,
                    Some(2231),
                    "`inline for` is not allowed in `comptime` context; use regular `for` instead",
                );
                return Err(ElabError::Failed(diag));
            }
            elaborate_inline_for_expr(exec, elab, file, *pat, *iter, *body, span)
        }
        OwnedExprKind::For {
            label,
            pat,
            guard,
            iter,
            body,
        } => elaborate_for_expr(
            exec,
            elab,
            file,
            file.expr(expr_id).local_id,
            label.as_deref(),
            *pat,
            *guard,
            *iter,
            body,
            span,
        ),
        OwnedExprKind::TakeTupleIndexed(inner) | OwnedExprKind::TakeTupleEnumerate(inner) => {
            if !elab.in_symbolic_inline_fallback
                && !elab.modal.contains(UnitModalFlags::IN_INLINE_CONTROL)
                && !elab.modal.contains(UnitModalFlags::IN_COMPTIME)
            {
                let diag = elab.emit_error(
                    span,
                    Some(2229),
                    "`'tuple_indexed` and `'tuple_enumerate` are only valid as `inline for` (or `comptime` `for`) iterators",
                );
                return Err(ElabError::Failed(diag));
            }
            elaborate_expr(exec, elab, file, *inner, expected)
        }
        OwnedExprKind::Range {
            start,
            end,
            inclusive,
        } => {
            let start_is_plain_int = start.is_some_and(|s| {
                matches!(&file.expr(s).kind, OwnedExprKind::Lit(OwnedLit::Integer(_)))
            });
            let (s_e, e_e) = if start_is_plain_int && end.is_some() {
                let ee = elaborate_expr(exec, elab, file, end.unwrap(), None)?;
                let se = elaborate_expr(exec, elab, file, start.unwrap(), Some(ee.1))?;
                (Some(se), Some(ee))
            } else {
                let se = match start {
                    Some(s) => Some(elaborate_expr(exec, elab, file, *s, None)?),
                    None => None,
                };
                let ee = match end {
                    Some(e) => Some(elaborate_expr(exec, elab, file, *e, se.map(|(_, t)| t))?),
                    None => None,
                };
                (se, ee)
            };
            let mut items = SmallVec::<[ExprId; 3]>::new();
            let mut item_tys = SmallVec::<[TermId; 3]>::new();
            if let Some((se, st)) = s_e {
                items.push(se);
                item_tys.push(st.core);
            }
            if let Some((ee, et)) = e_e {
                items.push(ee);
                item_tys.push(et.core);
            }
            let _ = inclusive;
            let tup_ty = expected.unwrap_or_else(|| {
                TypeRef::from_closed(
                    elab.pool()
                        .intern_term(elab.tid(), &TermKey::Tuple(&item_tys)),
                )
            });
            let expr_out = elab.body.emit_tuple(&items, tup_ty, range);
            Ok((expr_out, tup_ty))
        }
        OwnedExprKind::Await(inner) => {
            elaborate_await_expr(exec, elab, file, *inner, expected, span)
        }
        OwnedExprKind::HandlerApplication(comp_expr, handler_expr) => {
            elaborate_handler_application_expr(
                exec,
                elab,
                file,
                *comp_expr,
                *handler_expr,
                expected,
                span,
            )
        }
        _ => {
            let ty = expected.unwrap_or(TypeRef::from_closed(TermId::VOID));
            let e = elab.body.emit_unit(ty, range);
            Ok((e, ty))
        }
    }
}

// ── Expression Sub-Elaborators ──────────────────────────────────────────────

fn elaborate_literal(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    lit: &OwnedLit,
    expected: Option<TypeRef>,
    range: SourceRange,
) -> ElabResult<(ExprId, TypeRef)> {
    match lit {
        OwnedLit::Bool(b) => {
            let ty = TypeRef::from_closed(TermId::BOOL);
            Ok((elab.body.emit_lit_bool(*b, ty, range), ty))
        }
        OwnedLit::Char(c) => {
            let ty = TypeRef::from_closed(TermId::CHAR);
            Ok((elab.body.emit_lit_char(*c, ty, range), ty))
        }
        OwnedLit::String(s) => {
            let sym = elab.intern_sym(s);
            let ty = TypeRef::from_closed(TermId::STR);
            Ok((elab.body.emit_lit_str(sym, ty, range), ty))
        }
        OwnedLit::Symbol(s) => {
            let sym = elab.intern_sym(s);
            // Contextual enum unit-variant shorthand (e.g. `.less`, `.nan`, `.cancelled`):
            // when expected type unwraps to a `Nominal` enum with a matching variant, emit
            // the enum variant directly with that enum type!
            if let Some(mut exp_tr) = expected {
                for _ in 0..4 {
                    match elab.pool().view(exp_tr.core) {
                        TermData::Optional(inner)
                        | TermData::ErrorResult { result: inner, .. }
                        | TermData::DeferredErrorResult { result: inner, .. }
                        | TermData::Computation { result: inner, .. } => {
                            exp_tr = TypeRef::new(inner, exp_tr.env);
                        }
                        TermData::Nominal { decl, .. } => {
                            if let Ok(hdr) = elab.pt.ensure_nominal_header(decl, exec).copied() {
                                if matches!(hdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum) {
                                    let variants =
                                        decode_nominal_variants(elab.pool(), hdr.variants);
                                    if let Some(vidx) = variants.iter().position(|v| v.name == sym)
                                    {
                                        let e = elab.body.emit_variant(
                                            decl,
                                            vidx as u32,
                                            &[],
                                            exp_tr,
                                            range,
                                        );
                                        return Ok((e, exp_tr));
                                    }
                                }
                            }
                            break;
                        }
                        _ => break,
                    }
                }
            }
            let ty = TypeRef::from_closed(TermId::SYMBOL);
            Ok((elab.body.emit_lit_sym(sym, ty, range), ty))
        }
        OwnedLit::Integer(raw) => elaborate_int_literal(elab, raw, false, expected, range),
        OwnedLit::Float(raw) => {
            let (digits, suffix_ty) = split_float_suffix(raw);
            let ty = suffix_ty
                .map(TypeRef::from_closed)
                .or_else(|| expected.filter(|e| is_float_type(elab.pool(), e.core)))
                .unwrap_or(TypeRef::from_closed(TermId::F64));
            let clean = digits.replace('_', "");
            if let Ok(v) = clean.parse::<f64>() {
                if ty.core == TermId::F32 {
                    return Ok((elab.body.emit_lit_f32((v as f32).to_bits(), ty, range), ty));
                }
                return Ok((elab.body.emit_lit_f64(v.to_bits(), ty, range), ty));
            }
            let sym = elab.intern_sym(&clean);
            Ok((
                elab.body
                    .emit_lit_pending_num(true, clean.starts_with('-'), sym, ty, range),
                ty,
            ))
        }
    }
}

fn elaborate_int_literal(
    elab: &mut UnitElab<'_, '_, '_>,
    raw: &str,
    neg_prefix: bool,
    expected: Option<TypeRef>,
    range: SourceRange,
) -> ElabResult<(ExprId, TypeRef)> {
    let (digits, suffix_ty) = split_numeric_suffix(raw);
    let ty = suffix_ty
        .map(TypeRef::from_closed)
        .or_else(|| {
            expected.and_then(|mut e| {
                for _ in 0..4 {
                    if is_integer_type(elab.pool(), e.core)
                        || matches!(
                            elab.pool().view(e.core),
                            TermData::Primitive(Primitive::BitVec(_))
                        )
                    {
                        return Some(e);
                    }
                    match elab.pool().view(e.core) {
                        TermData::Optional(inner)
                        | TermData::ErrorResult { result: inner, .. }
                        | TermData::DeferredErrorResult { result: inner, .. }
                        | TermData::Computation { result: inner, .. } => {
                            e = TypeRef::new(inner, e.env);
                        }
                        _ => break,
                    }
                }
                None
            })
        })
        .unwrap_or_else(|| {
            if elab.modal.contains(UnitModalFlags::IN_COMPTIME) {
                TypeRef::from_closed(TermId::INTEGER)
            } else {
                TypeRef::from_closed(TermId::I32)
            }
        });

    let clean = digits.replace('_', "");
    let (raw_neg, body) = match clean.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, clean.as_str()),
    };
    let neg = neg_prefix ^ raw_neg;
    let (radix, num_digits) =
        if let Some(h) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
            (16, h)
        } else if let Some(b) = body.strip_prefix("0b").or_else(|| body.strip_prefix("0B")) {
            (2, b)
        } else if let Some(o) = body.strip_prefix("0o").or_else(|| body.strip_prefix("0O")) {
            (8, o)
        } else {
            (10, body)
        };
    let trimmed = num_digits.trim_start_matches('0');
    let trimmed = if trimmed.is_empty() { "0" } else { trimmed };
    let mag_opt = u128::from_str_radix(trimmed, radix).ok();

    let ptr_bits = (elab.pt.fcu.target_pointer_bits as u32).clamp(8, 128);
    let display_lit = if neg_prefix && !raw.starts_with('-') {
        format!("-{raw}")
    } else {
        raw.to_string()
    };

    match elab.pool().view(ty.core) {
        TermData::Primitive(
            prim @ (Primitive::U8
            | Primitive::U16
            | Primitive::U32
            | Primitive::U64
            | Primitive::U128
            | Primitive::Usize),
        ) => {
            let max_u128 = match prim {
                Primitive::U8 => u8::MAX as u128,
                Primitive::U16 => u16::MAX as u128,
                Primitive::U32 => u32::MAX as u128,
                Primitive::U64 => u64::MAX as u128,
                Primitive::U128 => u128::MAX,
                Primitive::Usize => {
                    if ptr_bits >= 128 {
                        u128::MAX
                    } else {
                        (1u128 << ptr_bits) - 1
                    }
                }
                _ => unreachable!(),
            };
            if neg || mag_opt.is_none_or(|m| m > max_u128) {
                let diag = elab.emit_error(
                    SourceSpan::new(range.start, range.end),
                    Some(2238),
                    format!(
                        "integer literal `{display_lit}` is out of range for target integer type"
                    ),
                );
                return Err(ElabError::Failed(diag));
            }
        }
        TermData::Primitive(
            prim @ (Primitive::I8
            | Primitive::I16
            | Primitive::I32
            | Primitive::I64
            | Primitive::I128
            | Primitive::Isize),
        ) => {
            let bits: u32 = match prim {
                Primitive::I8 => 8,
                Primitive::I16 => 16,
                Primitive::I32 => 32,
                Primitive::I64 => 64,
                Primitive::I128 => 128,
                Primitive::Isize => ptr_bits,
                _ => unreachable!(),
            };
            let max_pos: u128 = (1u128 << (bits - 1)) - 1;
            let max_neg_mag: u128 = 1u128 << (bits - 1);
            let overflow = if neg {
                mag_opt.is_none_or(|m| m > max_neg_mag)
            } else {
                mag_opt.is_none_or(|m| m > max_pos)
            };
            if overflow {
                let diag = elab.emit_error(
                    SourceSpan::new(range.start, range.end),
                    Some(2238),
                    format!(
                        "integer literal `{display_lit}` is out of range for target integer type"
                    ),
                );
                return Err(ElabError::Failed(diag));
            }
        }
        _ => {}
    }

    if is_unsigned_int_type(elab.pool(), ty.core)
        || matches!(
            elab.pool().view(ty.core),
            TermData::Primitive(Primitive::BitVec(_))
        )
    {
        if !neg
            && let Some(mag) = mag_opt
            && mag <= u64::MAX as u128
        {
            return Ok((elab.body.emit_lit_u64(mag as u64, ty, range), ty));
        }
    } else if let Some(mag) = mag_opt {
        if !neg && mag <= i64::MAX as u128 {
            return Ok((elab.body.emit_lit_i64(mag as i64, ty, range), ty));
        } else if neg && mag <= (i64::MAX as u128) + 1 {
            return Ok((
                elab.body.emit_lit_i64(mag.wrapping_neg() as i64, ty, range),
                ty,
            ));
        }
    }

    let sym = elab.intern_sym(body);
    Ok((
        elab.body.emit_lit_pending_num(false, neg, sym, ty, range),
        ty,
    ))
}

fn elaborate_block(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    blk: &OwnedBlock,
    expected: Option<TypeRef>,
) -> ElabResult<(ExprId, TypeRef)> {
    elab.locals.push_scope();
    let mut stmts = SmallVec::<[ExprId; 8]>::with_capacity(blk.stmts.len());
    for &s in &blk.stmts {
        match elaborate_expr(exec, elab, file, s, None) {
            Ok((se, sty)) => {
                if !elab.undo.in_speculative_probe()
                    && !matches!(
                        file.expr(s).kind,
                        OwnedExprKind::Let { .. }
                            | OwnedExprKind::Assign { .. }
                            | OwnedExprKind::AssignOp { .. }
                            | OwnedExprKind::Return(_)
                    )
                    && matches!(
                        elab.pool().view(sty.core),
                        TermData::ErrorResult { ref errors, .. } if !errors.is_empty()
                    )
                {
                    let ty_s = elab.format_type_ref(sty);
                    let diag = elab.emit_error(
                        file.expr(s).span,
                        Some(2245),
                        format!(
                            "unused error-qualified result `{ty_s}` must be handled (`!`, `! {{ ... }}`) or explicitly bound"
                        ),
                    );
                    elab.record_recovered_error(ElabError::Failed(diag));
                }
                stmts.push(se);
            }
            Err(e @ (ElabError::Failed(_) | ElabError::TransitiveFail))
                if !elab.undo.in_speculative_probe() =>
            {
                elab.record_recovered_error(e);
            }
            Err(e) => {
                elab.locals.pop_scope();
                return Err(e);
            }
        }
    }
    let (tail, ty) = match blk.expr {
        Some(te) => match elaborate_expr(exec, elab, file, te, expected) {
            Ok((e, t)) => {
                if let Some(exp) = expected {
                    coerce_to_expected_wrapper(elab, e, t, Some(exp), UnitElab::to_range(blk.span))
                } else {
                    (e, t)
                }
            }
            Err(e @ (ElabError::Failed(_) | ElabError::TransitiveFail))
                if !elab.undo.in_speculative_probe() =>
            {
                elab.record_recovered_error(e);
                (
                    ExprId::NONE,
                    expected.unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE)),
                )
            }
            Err(e) => {
                elab.locals.pop_scope();
                return Err(e);
            }
        },
        None => (ExprId::NONE, TypeRef::from_closed(TermId::VOID)),
    };
    elab.locals.pop_scope();
    let e = elab
        .body
        .emit_block(&stmts, tail, ty, UnitElab::to_range(blk.span));
    Ok((e, ty))
}

fn term_contains_store_handle(pool: &semantic_pool::SemanticPool, term: TermId) -> bool {
    match pool.view(term) {
        TermData::ValStoreHandle { .. } => true,
        TermData::ValTuple(es) => es.into_iter().any(|e| term_contains_store_handle(pool, e)),
        TermData::ValNominal { fields, .. } => fields
            .into_iter()
            .any(|e| term_contains_store_handle(pool, e)),
        TermData::ValOptional { value: Some(v), .. } => term_contains_store_handle(pool, v),
        _ => false,
    }
}

pub(crate) fn is_comptime_only_term(fcu: &fcu::Fcu, term: TermId) -> bool {
    let mut visited = SmallVec::<[DeclId; 8]>::new();
    is_comptime_only_term_rec(fcu, term, 0, &mut visited)
}

pub(crate) fn is_comptime_only_term_ensured(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    term: TermId,
) -> bool {
    let mut visited = SmallVec::<[DeclId; 8]>::new();
    is_comptime_only_term_ensured_rec(exec, pt, term, 0, &mut visited)
}

fn is_comptime_only_term_rec(
    fcu: &fcu::Fcu,
    term: TermId,
    depth: u32,
    visited: &mut SmallVec<[DeclId; 8]>,
) -> bool {
    if depth > 16 {
        return false;
    }
    match fcu.pool.view(term) {
        TermData::Primitive(p) => p.is_comptime_only(),
        TermData::DomainMarker(d) => d != semantic_pool::DomainMarker::Any,
        TermData::CodeExpr { .. }
        | TermData::CodePattern { .. }
        | TermData::ComptimeFunction(_)
        | TermData::NormalFormFunction { .. } => true,
        TermData::Optional(inner) | TermData::Pointer(inner) | TermData::Lift(inner) => {
            is_comptime_only_term_rec(fcu, inner, depth + 1, visited)
        }
        TermData::Tuple(elems) => elems
            .into_iter()
            .any(|e| is_comptime_only_term_rec(fcu, e, depth + 1, visited)),
        TermData::Record(fields) => fields
            .into_iter()
            .any(|(_, fty)| is_comptime_only_term_rec(fcu, fty, depth + 1, visited)),
        TermData::ErrorResult { errors, result } => {
            is_comptime_only_term_rec(fcu, result, depth + 1, visited)
                || errors
                    .into_iter()
                    .any(|e| is_comptime_only_term_rec(fcu, e, depth + 1, visited))
        }
        TermData::Computation { result, .. } => {
            is_comptime_only_term_rec(fcu, result, depth + 1, visited)
        }
        TermData::Nominal { decl, args } => {
            if fcu.cold_meta.decl_path(decl).is_some_and(|p| {
                p.starts_with("meta.")
                    && !p.ends_with(".SourceSpan")
                    && !p.ends_with(".CallerLocation")
            }) {
                return true;
            }
            if visited.contains(&decl) {
                return false;
            }
            if let Some(hdr) = fcu.decls.nominals.get(decl.0) {
                if hdr.is_comptime_only {
                    return true;
                }
                visited.push(decl);
                let arg_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
                let fields = comptime_vm::decode_nominal_fields(&fcu.pool, hdr.fields);
                for f in fields {
                    let fty = match fcu.pool.view(f.ty) {
                        TermData::Bound { index, .. } => {
                            arg_vec.get(index as usize).copied().unwrap_or(f.ty)
                        }
                        _ => f.ty,
                    };
                    if is_comptime_only_term_rec(fcu, fty, depth + 1, visited) {
                        return true;
                    }
                }
            }
            false
        }
        TermData::NormalForm { head, args, .. } => {
            if fcu
                .cold_meta
                .decl_path(head)
                .is_some_and(|p| p.starts_with("meta."))
            {
                return true;
            }
            let head_name = fcu
                .decls
                .meta(head)
                .map(|m| fcu.pool.sym_str(m.name))
                .unwrap_or("");
            match head_name {
                "Array" => args
                    .into_iter()
                    .next()
                    .is_some_and(|elem| is_comptime_only_term_rec(fcu, elem, depth + 1, visited)),
                "Tuple" => args
                    .into_iter()
                    .any(|a| is_comptime_only_term_rec(fcu, a, depth + 1, visited)),
                _ => false,
            }
        }
        _ => false,
    }
}

fn is_comptime_only_term_ensured_rec(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    term: TermId,
    depth: u32,
    visited: &mut SmallVec<[DeclId; 8]>,
) -> bool {
    if depth > 16 {
        return false;
    }
    match pt.fcu.pool.view(term) {
        TermData::Primitive(p) => p.is_comptime_only(),
        TermData::DomainMarker(d) => d != semantic_pool::DomainMarker::Any,
        TermData::CodeExpr { .. }
        | TermData::CodePattern { .. }
        | TermData::ComptimeFunction(_)
        | TermData::NormalFormFunction { .. } => true,
        TermData::Optional(inner) | TermData::Pointer(inner) | TermData::Lift(inner) => {
            is_comptime_only_term_ensured_rec(exec, pt, inner, depth + 1, visited)
        }
        TermData::Tuple(elems) => {
            let es: SmallVec<[TermId; 8]> = elems.into_iter().collect();
            es.into_iter()
                .any(|e| is_comptime_only_term_ensured_rec(exec, pt, e, depth + 1, visited))
        }
        TermData::Record(fields) => {
            let fs: SmallVec<[TermId; 8]> = fields.into_iter().map(|(_, t)| t).collect();
            fs.into_iter()
                .any(|fty| is_comptime_only_term_ensured_rec(exec, pt, fty, depth + 1, visited))
        }
        TermData::ErrorResult { errors, result } => {
            let errs: SmallVec<[TermId; 4]> = errors.into_iter().collect();
            is_comptime_only_term_ensured_rec(exec, pt, result, depth + 1, visited)
                || errs
                    .into_iter()
                    .any(|e| is_comptime_only_term_ensured_rec(exec, pt, e, depth + 1, visited))
        }
        TermData::Computation { result, .. } => {
            is_comptime_only_term_ensured_rec(exec, pt, result, depth + 1, visited)
        }
        TermData::Nominal { decl, args } => {
            if pt.fcu.cold_meta.decl_path(decl).is_some_and(|p| {
                p.starts_with("meta.")
                    && !p.ends_with(".SourceSpan")
                    && !p.ends_with(".CallerLocation")
            }) {
                return true;
            }
            if visited.contains(&decl) {
                return false;
            }
            let arg_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
            let hdr_opt = pt
                .fcu
                .decls
                .nominals
                .get(decl.0)
                .copied()
                .or_else(|| pt.ensure_nominal_header(decl, exec).ok().copied());
            if let Some(hdr) = hdr_opt {
                if hdr.is_comptime_only {
                    return true;
                }
                visited.push(decl);
                let fields = comptime_vm::decode_nominal_fields(&pt.fcu.pool, hdr.fields);
                for f in fields {
                    let fty = match pt.fcu.pool.view(f.ty) {
                        TermData::Bound { index, .. } => {
                            arg_vec.get(index as usize).copied().unwrap_or(f.ty)
                        }
                        _ => f.ty,
                    };
                    if is_comptime_only_term_ensured_rec(exec, pt, fty, depth + 1, visited) {
                        return true;
                    }
                }
            }
            false
        }
        TermData::NormalForm { head, args, .. } => {
            if pt
                .fcu
                .cold_meta
                .decl_path(head)
                .is_some_and(|p| p.starts_with("meta."))
            {
                return true;
            }
            let head_name = pt
                .fcu
                .decls
                .meta(head)
                .map(|m| pt.fcu.pool.sym_str(m.name))
                .unwrap_or("");
            let arg_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
            match head_name {
                "Array" => arg_vec.first().copied().is_some_and(|elem| {
                    is_comptime_only_term_ensured_rec(exec, pt, elem, depth + 1, visited)
                }),
                "Tuple" => arg_vec
                    .into_iter()
                    .any(|a| is_comptime_only_term_ensured_rec(exec, pt, a, depth + 1, visited)),
                _ => false,
            }
        }
        _ => false,
    }
}

fn try_eval_const_local_init(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    init_id: OwnedExprId,
    ann_ty: Option<TypeRef>,
    span: SourceSpan,
) -> Option<(TermId, TypeRef)> {
    eval_const_local_init_impl(exec, elab, file, init_id, ann_ty, span, false)
        .ok()
        .flatten()
}

fn eval_const_local_init_impl(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    init_id: OwnedExprId,
    ann_ty: Option<TypeRef>,
    span: SourceSpan,
    strict: bool,
) -> ElabResult<Option<(TermId, TypeRef)>> {
    // Staged CMTT code handles (`const code: < |- Any > = do { ... inline for ... };`) are
    // elaborated directly in the enclosing staged context rather than the comptime VM probe.
    if ann_ty.is_some_and(|t| {
        matches!(
            elab.pool().view(t.core),
            TermData::CodeExpr { .. } | TermData::CodePattern { .. }
        )
    }) {
        return Ok(None);
    }
    // Fast path: `const T = value'type;`
    if let OwnedExprKind::TypeOf(inner) = &file.expr(init_id).kind {
        if let Some(loc) = lookup_local_from_expr(elab, file, *inner) {
            let t = elab.current_local_ty(loc).core;
            if t != TermId::ANY_TYPE {
                return Ok(Some((t, TypeRef::from_closed(TermId::TYPE))));
            }
        }
    }

    // General path: elaborate `init_id` inside a temporary `Comptime` `BodyIrBuilder`
    // carrying all currently known `comptime_const_val` local bindings and evaluate via `ComptimeVm`.
    let owner_id = AnalUnitId(elab.unit.pack_u64());
    let range = UnitElab::to_range(span);
    let mut ct_builder = BodyIrBuilder::new(
        owner_id,
        elab.owner_decl,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Private,
        range,
    );
    let mut ct_locals = crate::locals::LocalTable::new();
    for (idx, slot) in elab.locals.slots.iter().enumerate() {
        let body_idx = ct_builder.push_local(body_ir::LocalMeta::new(
            slot.ty,
            slot.name,
            body_ir::LocalFlags::empty(),
            0,
        ));
        let tbl_idx = ct_locals.push_slot(crate::locals::LocalSlot::new(
            slot.ty,
            slot.flags,
            slot.hir_local,
            slot.name,
        ));
        debug_assert_eq!(body_idx, tbl_idx);
        if let Some(cv) = elab
            .locals
            .extra(LocalIdx(idx as u32))
            .and_then(|ex| ex.comptime_const_val)
        {
            ct_locals.extra_mut(tbl_idx).comptime_const_val = Some(cv);
        }
    }
    ct_locals.name_scopes = elab.locals.name_scopes.clone();
    ct_locals.scope_depth = elab.locals.scope_depth;
    ct_locals.hir_to_local = elab.locals.hir_to_local.clone();

    let prev_modal = elab.modal;
    let prev_probe = elab.in_const_eval_probe;
    let prev_rt_probe = elab.in_runtime_const_probe;
    let saved_undo_mode = if !strict {
        Some(elab.undo.enter_mode(crate::undo::AttemptMode::Probe))
    } else {
        None
    };
    let mut probe_handles = rustc_hash::FxHashMap::default();
    elab.in_runtime_const_probe = !prev_modal.contains(UnitModalFlags::IN_COMPTIME);
    elab.modal |= UnitModalFlags::IN_COMPTIME;
    elab.in_const_eval_probe = true;
    std::mem::swap(&mut elab.body, &mut ct_builder);
    std::mem::swap(&mut elab.locals, &mut ct_locals);
    std::mem::swap(&mut elab.expr_code_handles, &mut probe_handles);
    let expr_res = elaborate_expr(exec, elab, file, init_id, ann_ty);
    std::mem::swap(&mut elab.expr_code_handles, &mut probe_handles);
    std::mem::swap(&mut elab.locals, &mut ct_locals);
    std::mem::swap(&mut elab.body, &mut ct_builder);
    if let Some((pm, pd)) = saved_undo_mode {
        elab.undo.restore_mode(pm, pd);
    }
    elab.in_const_eval_probe = prev_probe;
    elab.in_runtime_const_probe = prev_rt_probe;
    elab.modal = prev_modal;

    let (root, ty) = match expr_res {
        Ok(v) => v,
        Err(err) => {
            if strict
                && !prev_modal.contains(UnitModalFlags::IN_COMPTIME)
                && !elab.undo.in_speculative_probe()
            {
                return Err(err);
            }
            return Ok(None);
        }
    };
    if matches!(
        elab.pool().view(ty.core),
        TermData::CodeExpr { .. } | TermData::CodePattern { .. }
    ) || resolve_expr_code_handle_in(&ct_builder, &ct_locals, &probe_handles, root).is_some()
    {
        return Ok(None);
    }
    let ct_body = Arc::new(ct_builder.finish(root));

    let mut host = FcuComptimeHost::with_services(elab.pt, exec, &exec.comptime_services);
    let mut diags = Vec::new();
    let saved_closures = std::mem::take(&mut elab.comptime_closures);
    let mut vm = ComptimeVm::new(
        &mut host,
        elab.unit,
        VmBudget::default(),
        &mut elab.staged_synth,
        &mut diags,
    )
    .with_closures(saved_closures);
    let eval_res = vm.eval_body(&ct_body, &[]);
    elab.comptime_closures = vm.into_closures();
    let val = match eval_res {
        Ok(v) => v,
        Err(
            comptime_vm::VmError::AbstractParameterNotClosed(_)
            | comptime_vm::VmError::Suspended(_),
        ) => return Ok(None),
        Err(vm_err) => {
            let has_symbolic_params = !elab.clause_scope.is_empty()
                || elab.modal.contains(UnitModalFlags::ALLOW_OPEN_DEFER)
                || elab
                    .locals
                    .slots
                    .iter()
                    .any(|s| s.flags.contains(LocalSlotFlags::COMPTIME));
            let is_hard_eval_err = matches!(
                vm_err,
                comptime_vm::VmError::DivisionByZero
                    | comptime_vm::VmError::IntegerOverflow
                    | comptime_vm::VmError::BudgetExhausted
                    | comptime_vm::VmError::ArenaBudgetExhausted { .. }
                    | comptime_vm::VmError::CallDepthExceeded { .. }
                    | comptime_vm::VmError::CompileError(_)
                    | comptime_vm::VmError::PhaseMismatch { .. }
            );
            if strict
                && !prev_modal.contains(UnitModalFlags::IN_COMPTIME)
                && !elab.undo.in_speculative_probe()
                && (is_hard_eval_err || !has_symbolic_params)
            {
                let err_msg = crate::type_display::format_vm_error(elab.pt.fcu, &vm_err);
                let diag = elab.emit_error(
                    span,
                    Some(2503),
                    format!("const evaluation failed: {err_msg}"),
                );
                return Err(ElabError::Failed(diag));
            }
            return Ok(None);
        }
    };
    if val == TermId::ANY_TYPE {
        return Ok(None);
    }
    Ok(Some((val, ty)))
}

fn extract_simple_const_term(elab: &UnitElab<'_, '_, '_>, expr: ExprId) -> Option<TermId> {
    match elab.body.expr_view(expr) {
        body_ir::ExprView::LitBool(b) => {
            Some(elab.pool().intern_term(elab.tid(), &TermKey::ValBool(b)))
        }
        body_ir::ExprView::LitChar(c) => {
            Some(elab.pool().intern_term(elab.tid(), &TermKey::ValChar(c)))
        }
        body_ir::ExprView::LitStr(s) => {
            Some(elab.pool().intern_term(elab.tid(), &TermKey::ValString(s)))
        }
        body_ir::ExprView::LitSym(s) => {
            Some(elab.pool().intern_term(elab.tid(), &TermKey::ValSymbol(s)))
        }
        body_ir::ExprView::LitI64(v) => {
            let bi = semantic_pool::BigIntData::from_i128(v as i128);
            Some(if let Some(i32v) = bi.to_i32() {
                elab.pool()
                    .intern_term(elab.tid(), &TermKey::ValIntI32(i32v))
            } else {
                elab.pool().intern_term(
                    elab.tid(),
                    &TermKey::ValIntBig {
                        negative: bi.negative,
                        limbs: &bi.limbs,
                    },
                )
            })
        }
        body_ir::ExprView::LitU64(v) => {
            let bi = semantic_pool::BigIntData::from_u128(v as u128);
            Some(if let Some(i32v) = bi.to_i32() {
                elab.pool()
                    .intern_term(elab.tid(), &TermKey::ValIntI32(i32v))
            } else {
                elab.pool().intern_term(
                    elab.tid(),
                    &TermKey::ValIntBig {
                        negative: bi.negative,
                        limbs: &bi.limbs,
                    },
                )
            })
        }
        body_ir::ExprView::Local(loc) => {
            elab.locals.extra(loc).and_then(|ex| ex.comptime_const_val)
        }
        body_ir::ExprView::ComptimeValue(tr) | body_ir::ExprView::TypeValue(tr)
            if tr.core != TermId::ANY_TYPE =>
        {
            Some(tr.core)
        }
        _ => None,
    }
}

fn elaborate_comptime_block_expr(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    blk: &OwnedBlock,
    expected: Option<TypeRef>,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    // Elaborate the block into a temporary sub-`BodyIr` and execute it DIRECTLY on
    // `comptime_vm::ComptimeVm` + `FcuComptimeHost` (ZERO `prepare_required_root`, ZERO `nir::Package`!)
    let owner_id = AnalUnitId(elab.unit.pack_u64());
    let range = UnitElab::to_range(span);
    let mut ct_builder = BodyIrBuilder::new(
        owner_id,
        elab.owner_decl,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Private,
        range,
    );

    let mut ct_locals = crate::locals::LocalTable::new();
    for (idx, slot) in elab.locals.slots.iter().enumerate() {
        let body_idx = ct_builder.push_local(body_ir::LocalMeta::new(
            slot.ty,
            slot.name,
            body_ir::LocalFlags::empty(),
            0,
        ));
        let tbl_idx = ct_locals.push_slot(crate::locals::LocalSlot::new(
            slot.ty,
            slot.flags,
            slot.hir_local,
            slot.name,
        ));
        debug_assert_eq!(body_idx, tbl_idx);
        if let Some(ex) = elab.locals.extra(LocalIdx(idx as u32)).cloned() {
            *ct_locals.extra_mut(tbl_idx) = ex;
        }
    }
    ct_locals.name_scopes = elab.locals.name_scopes.clone();
    ct_locals.scope_depth = elab.locals.scope_depth;
    ct_locals.hir_to_local = elab.locals.hir_to_local.clone();
    ct_locals.hir_to_local = elab.locals.hir_to_local.clone();

    let prev_modal = elab.modal;
    let prev_ct_block = elab.in_comptime_block;
    let prev_rt_limit = elab.comptime_block_runtime_local_limit;
    let prev_clause_len = elab.clause_scope.len();
    let mut ct_expr_handles = rustc_hash::FxHashMap::default();
    if elab.comptime_block_runtime_local_limit.is_none()
        && !matches!(
            elab.body.header.phase(),
            Some(FunctionPhase::Comptime | FunctionPhase::NormalForm)
        )
    {
        elab.comptime_block_runtime_local_limit = Some(elab.locals.slots.len());
    }
    elab.modal |= UnitModalFlags::IN_COMPTIME;
    elab.in_comptime_block = true;
    std::mem::swap(&mut elab.body, &mut ct_builder);
    std::mem::swap(&mut elab.locals, &mut ct_locals);
    std::mem::swap(&mut elab.expr_code_handles, &mut ct_expr_handles);
    let blk_res = elaborate_block(exec, elab, file, blk, expected);
    std::mem::swap(&mut elab.expr_code_handles, &mut ct_expr_handles);
    std::mem::swap(&mut elab.locals, &mut ct_locals);
    std::mem::swap(&mut elab.body, &mut ct_builder);
    elab.clause_scope.truncate(prev_clause_len);
    elab.comptime_block_runtime_local_limit = prev_rt_limit;
    elab.in_comptime_block = prev_ct_block;
    elab.modal = prev_modal;

    let (root, ty) = blk_res?;

    // If this `comptime { ... }` block built and returned a staged CMTT code fragment
    // (`var acc = '( ... ); inline for ... { acc = '( ... ~<prev> ... ); } acc`), lift the
    // resulting `CodeHandleId` directly into the enclosing unit so `~<...>` splices concretely!
    if let Some(code_handle) =
        resolve_expr_code_handle_in(&ct_builder, &ct_locals, &ct_expr_handles, root)
    {
        if let Ok(frag) = elab.code_store.get_expr(code_handle).cloned() {
            let frag_idx = elab.body.push_quote_fragment((*frag).clone());
            let code_ty = if matches!(elab.pool().view(ty.core), TermData::CodeExpr { .. }) {
                ty
            } else {
                let ct_core = elab.pool().intern_term(
                    elab.tid(),
                    &TermKey::CodeExpr {
                        context: &[],
                        result: frag.result_ty.core,
                    },
                );
                TypeRef::from_closed(ct_core)
            };
            let expr_id = elab.body.emit_quote_expr(frag_idx, &[], code_ty, range);
            elab.expr_code_handles.insert(expr_id, code_handle);
            return Ok((expr_id, code_ty));
        }
    }

    // If we are inside an unreduced symbolic `inline if`/`inline for` fallback (e.g. a generic
    // template body whose `Self` is still rigid), defer comptime evaluation until specialization.
    if elab.in_symbolic_inline_fallback {
        let e = elab
            .body
            .emit_comptime_value(TypeRef::from_closed(TermId::ANY_TYPE), ty, range);
        return Ok((e, ty));
    }

    let ct_body = Arc::new(ct_builder.finish(root));

    let term_val = {
        let mut host = FcuComptimeHost::with_services(elab.pt, exec, &exec.comptime_services);
        let mut diags = Vec::new();
        let mut vm = ComptimeVm::new(
            &mut host,
            elab.unit,
            VmBudget::default(),
            &mut elab.staged_synth,
            &mut diags,
        );
        match vm.eval_body(&ct_body, &[]) {
            Ok(t) => t,
            Err(comptime_vm::VmError::EscapedCodeHandle) => {
                // Staged CMTT code fragment returned from `comptime { var acc = '( ... ); acc }`
                // for local `~<...>` splicing: keep as an abstract comptime value without failing!
                TermId::ANY_TYPE
            }
            Err(comptime_vm::VmError::UninitLocal(_))
                if elab.modal.contains(UnitModalFlags::IN_INLINE_CONTROL)
                    || (!elab.clause_scope.is_empty()
                        && elab.clause_scope.iter().any(|&(_, _, t, _)| {
                            matches!(elab.pool().view(t), TermData::Rigid { .. })
                        })) =>
            {
                // Parametric/generic function body or unspecialized `inline for` fallback:
                // local depends on unspecialized clause param or loop variable; will evaluate
                // concretely during monomorphization.
                TermId::ANY_TYPE
            }
            Err(vm_err) => {
                if !elab.undo.in_speculative_probe() {
                    let err_msg = crate::type_display::format_vm_error(elab.pt.fcu, &vm_err);
                    let diag = elab.emit_error(
                        span,
                        Some(2501),
                        format!("comptime evaluation failed: {err_msg}"),
                    );
                    return Err(ElabError::Failed(diag));
                }
                return Err(ElabError::TransitiveFail);
            }
        }
    };

    let frozen_val = TypeRef::from_closed(term_val);
    let e = if ty.core == TermId::TYPE {
        elab.body.emit_type_value(frozen_val, ty, range)
    } else {
        elab.body.emit_comptime_value(frozen_val, ty, range)
    };
    Ok((e, ty))
}

#[allow(clippy::too_many_arguments)]
/// Returns `true` when elaboration is genuinely inside a `comptime` context (`comptime fn`,
/// `pure comptime fn`, `comptime impl`, or `comptime { ... }` block) where `inline` control
/// flow is forbidden and regular `if`/`when`/`for` already execute at compile time.
/// Excludes `const` evaluation probes inside runtime functions (e.g., `const n = inline if ...`).
fn is_in_comptime_context(elab: &UnitElab<'_, '_, '_>) -> bool {
    elab.modal.contains(UnitModalFlags::IN_COMPTIME) && !elab.in_runtime_const_probe
}

/// Returns `true` when `cond_id` is a type-level or compile-time reflection predicate (such as
/// `Type.predicates.is_struct(Self)`, `T :- Trait`, `Dst == u8`, `Type.size_of(usize) == 8`,
/// `NAMES.length() == 0`) that may legitimately guard type-incompatible branches in `comptime`
/// context. Plain boolean literals (`if false { ... }`) return `false` so dead branches are
/// still type- and phase-checked (e.g. rejecting comptime pointers in unreachable branches).
fn is_comptime_type_or_reflection_cond(
    file: &OwnedFileHir,
    cond_id: OwnedExprId,
    depth: u32,
) -> bool {
    if cond_id.is_none() || depth > 12 {
        return false;
    }
    match &file.expr(cond_id).kind {
        OwnedExprKind::Lit(OwnedLit::Bool(_)) => false,
        OwnedExprKind::TraitBound(..) => true,
        OwnedExprKind::Unary(OwnedUnOp::Not, inner) => {
            is_comptime_type_or_reflection_cond(file, *inner, depth + 1)
        }
        OwnedExprKind::Binary(OwnedBinOp::And | OwnedBinOp::Or, l, r) => {
            is_comptime_type_or_reflection_cond(file, *l, depth + 1)
                || is_comptime_type_or_reflection_cond(file, *r, depth + 1)
        }
        OwnedExprKind::Binary(
            OwnedBinOp::Eq
            | OwnedBinOp::Ne
            | OwnedBinOp::Lt
            | OwnedBinOp::Le
            | OwnedBinOp::Gt
            | OwnedBinOp::Ge,
            _,
            _,
        ) => true,
        OwnedExprKind::Application(..) | OwnedExprKind::NFApplication(..) => true,
        _ => false,
    }
}

fn elaborate_if_expr(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    cond_id: OwnedExprId,
    then_blk: &OwnedBlock,
    else_opt: Option<OwnedExprId>,
    expected: Option<TypeRef>,
    is_inline: bool,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    let range = UnitElab::to_range(span);
    let can_fold_static = is_inline
        || (elab.modal.contains(UnitModalFlags::IN_COMPTIME)
            && !expr_has_comptime_side_effects(file, cond_id, 0)
            && is_comptime_type_or_reflection_cond(file, cond_id, 0));
    if can_fold_static {
        if let Some(cond_val) = try_eval_comptime_bool(exec, elab, file, cond_id) {
            if cond_val {
                let cp = elab.begin_attempt(AttemptMode::RetainCode);
                apply_occurrence_refinement(exec, elab, file, cond_id, true);
                let res = elaborate_block(exec, elab, file, then_blk, expected);
                match res {
                    Ok(v) => {
                        elab.rollback_attempt(cp, true);
                        return Ok(v);
                    }
                    Err(e) => {
                        elab.rollback_attempt(cp, false);
                        return Err(e);
                    }
                }
            } else if let Some(el_id) = else_opt {
                let cp = elab.begin_attempt(AttemptMode::RetainCode);
                apply_occurrence_refinement(exec, elab, file, cond_id, false);
                let res = elaborate_expr(exec, elab, file, el_id, expected);
                match res {
                    Ok(v) => {
                        elab.rollback_attempt(cp, true);
                        return Ok(v);
                    }
                    Err(e) => {
                        elab.rollback_attempt(cp, false);
                        return Err(e);
                    }
                }
            } else {
                let ty = TypeRef::from_closed(TermId::VOID);
                return Ok((elab.body.emit_unit(ty, range), ty));
            }
        }
        if is_inline && expr_uses_runtime_local(elab, file, cond_id) {
            let diag = elab.emit_error(
                span,
                Some(2223),
                "inline conditional condition must be evaluable at comptime, not a runtime value",
            );
            return Err(ElabError::Failed(diag));
        }
    }

    let (cond_e, _) = elaborate_expr(
        exec,
        elab,
        file,
        cond_id,
        Some(TypeRef::from_closed(TermId::BOOL)),
    )?;

    // Elaborate `then` branch with occurrence-typing refinements scoped via `LocalUndoLog`!
    let prev_sym_fb = elab.in_symbolic_inline_fallback;
    if is_inline {
        elab.in_symbolic_inline_fallback = true;
    }
    let then_cp = elab.begin_attempt(AttemptMode::RetainCode);
    apply_occurrence_refinement(exec, elab, file, cond_id, true);
    let then_res = elaborate_block(exec, elab, file, then_blk, expected);
    elab.in_symbolic_inline_fallback = prev_sym_fb;
    let (then_e, then_ty) = match then_res {
        Ok(v) => {
            elab.rollback_attempt(then_cp, true);
            v
        }
        Err(e @ (ElabError::Failed(_) | ElabError::TransitiveFail))
            if !elab.undo.in_speculative_probe() =>
        {
            elab.rollback_attempt(then_cp, false);
            elab.record_recovered_error(e);
            let ty = expected.unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE));
            (elab.body.emit_unit(ty, range), ty)
        }
        Err(e) => {
            elab.rollback_attempt(then_cp, false);
            return Err(e);
        }
    };

    let (then_e, else_e, res_ty) = match else_opt {
        Some(el_id) => {
            let prev_else_fb = elab.in_symbolic_inline_fallback;
            if is_inline {
                elab.in_symbolic_inline_fallback = true;
            }
            let else_cp = elab.begin_attempt(AttemptMode::RetainCode);
            apply_occurrence_refinement(exec, elab, file, cond_id, false);
            let else_res = elaborate_expr(exec, elab, file, el_id, expected.or(Some(then_ty)));
            elab.in_symbolic_inline_fallback = prev_else_fb;
            match else_res {
                Ok((ee, ety)) => {
                    elab.rollback_attempt(else_cp, true);
                    let join_ty = expected
                        .filter(|e| e.core != TermId::ANY_TYPE)
                        .unwrap_or_else(|| {
                            if then_ty.core == TermId::NEVER {
                                ety
                            } else if ety.core == TermId::NEVER {
                                then_ty
                            } else if matches!(elab.pool().view(ety.core), TermData::Optional(_))
                                && !matches!(elab.pool().view(then_ty.core), TermData::Optional(_))
                                && can_coerce_payload(elab.pool(), then_ty.core, ety.core, 0)
                            {
                                if matches!(
                                    elab.pool().view(ety.core),
                                    TermData::Optional(inner) if inner == TermId::ANY_TYPE
                                ) {
                                    TypeRef::from_closed(elab.pool().intern_term(
                                        elab.tid(),
                                        &TermKey::Optional(then_ty.core),
                                    ))
                                } else {
                                    ety
                                }
                            } else if matches!(elab.pool().view(then_ty.core), TermData::Optional(inner) if inner == TermId::ANY_TYPE)
                                && !matches!(elab.pool().view(ety.core), TermData::Optional(_))
                            {
                                TypeRef::from_closed(
                                    elab.pool()
                                        .intern_term(elab.tid(), &TermKey::Optional(ety.core)),
                                )
                            } else if matches!(
                                elab.pool().view(ety.core),
                                TermData::ErrorResult { .. }
                            ) && !matches!(
                                elab.pool().view(then_ty.core),
                                TermData::ErrorResult { .. }
                            ) && can_coerce_payload(elab.pool(), then_ty.core, ety.core, 0)
                            {
                                ety
                            } else {
                                then_ty
                            }
                        });
                    let (cthen, cthen_ty) =
                        coerce_to_expected_wrapper(elab, then_e, then_ty, Some(join_ty), range);
                    let (celse, celse_ty) =
                        coerce_to_expected_wrapper(elab, ee, ety, Some(join_ty), range);
                    let check_inline_against_expected = is_inline
                        && expected.is_some_and(|e| {
                            e.core != TermId::ANY_TYPE
                                && e.core != TermId::VOID
                                && !matches!(
                                    elab.pool().view(e.core),
                                    TermData::Rigid { .. }
                                        | TermData::Bound { .. }
                                        | TermData::DeferredErrorResult { .. }
                                )
                                && !matches!(
                                    elab.pool().view(e.core),
                                    TermData::ErrorResult { result, .. }
                                        if matches!(
                                            elab.pool().view(result),
                                            TermData::DeferredErrorResult { .. }
                                        )
                                )
                        });
                    if (!is_inline || check_inline_against_expected)
                        && !elab.undo.in_speculative_probe()
                        && join_ty.core != TermId::VOID
                        && join_ty.core != TermId::ANY_TYPE
                        && cthen_ty.core != TermId::NEVER
                        && celse_ty.core != TermId::NEVER
                        && cthen_ty.core != TermId::ANY_TYPE
                        && celse_ty.core != TermId::ANY_TYPE
                        && !crate::sigs::term_contains_any_marker(elab.pool(), cthen_ty.core, 0)
                        && !crate::sigs::term_contains_any_marker(elab.pool(), celse_ty.core, 0)
                    {
                        if check_inline_against_expected {
                            unify_expected(elab, cthen_ty, join_ty, then_blk.span)?;
                            unify_expected(elab, celse_ty, join_ty, file.expr(el_id).span)?;
                        } else {
                            unify_expected(elab, celse_ty, cthen_ty, file.expr(el_id).span)?;
                        }
                    }
                    (cthen, celse, join_ty)
                }
                Err(e @ (ElabError::Failed(_) | ElabError::TransitiveFail))
                    if !elab.undo.in_speculative_probe() =>
                {
                    elab.rollback_attempt(else_cp, false);
                    elab.record_recovered_error(e);
                    let join_ty = expected
                        .filter(|e| e.core != TermId::ANY_TYPE)
                        .unwrap_or(then_ty);
                    (then_e, ExprId::NONE, join_ty)
                }
                Err(e) => {
                    elab.rollback_attempt(else_cp, false);
                    return Err(e);
                }
            }
        }
        None => (then_e, ExprId::NONE, TypeRef::from_closed(TermId::VOID)),
    };

    let if_e = elab.body.emit_if(cond_e, then_e, else_e, res_ty, range);
    Ok((if_e, res_ty))
}

#[allow(clippy::too_many_arguments)]
fn elaborate_inline_if_expr(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    cond_id: OwnedExprId,
    then_id: OwnedExprId,
    else_opt: Option<OwnedExprId>,
    expected: Option<TypeRef>,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    if let Some(cond_val) = try_eval_comptime_bool(exec, elab, file, cond_id) {
        if cond_val {
            let cp = elab.begin_attempt(AttemptMode::RetainCode);
            apply_occurrence_refinement(exec, elab, file, cond_id, true);
            let res = elaborate_expr(exec, elab, file, then_id, expected);
            match res {
                Ok(v) => {
                    elab.rollback_attempt(cp, true);
                    return Ok(v);
                }
                Err(e) => {
                    elab.rollback_attempt(cp, false);
                    return Err(e);
                }
            }
        } else if let Some(el_id) = else_opt {
            let cp = elab.begin_attempt(AttemptMode::RetainCode);
            apply_occurrence_refinement(exec, elab, file, cond_id, false);
            let res = elaborate_expr(exec, elab, file, el_id, expected);
            match res {
                Ok(v) => {
                    elab.rollback_attempt(cp, true);
                    return Ok(v);
                }
                Err(e) => {
                    elab.rollback_attempt(cp, false);
                    return Err(e);
                }
            }
        } else {
            let ty = TypeRef::from_closed(TermId::VOID);
            return Ok((elab.body.emit_unit(ty, UnitElab::to_range(span)), ty));
        }
    }
    if expr_uses_runtime_local(elab, file, cond_id) {
        let diag = elab.emit_error(
            span,
            Some(2223),
            "inline conditional condition must be evaluable at comptime, not a runtime value",
        );
        return Err(ElabError::Failed(diag));
    }
    // Dynamic fallback when condition is open/parametric: scope occurrence-typing & PTC
    // refinements for BOTH the `then` and `else` branches, popped cleanly on branch exit!
    let range = UnitElab::to_range(span);
    let (cond_e, _) = elaborate_expr(
        exec,
        elab,
        file,
        cond_id,
        Some(TypeRef::from_closed(TermId::BOOL)),
    )?;
    let prev_sym_fb = elab.in_symbolic_inline_fallback;
    elab.in_symbolic_inline_fallback = true;
    let then_cp = elab.begin_attempt(AttemptMode::RetainCode);
    apply_occurrence_refinement(exec, elab, file, cond_id, true);
    let then_res = elaborate_expr(exec, elab, file, then_id, expected);
    elab.in_symbolic_inline_fallback = prev_sym_fb;
    let (then_e, then_ty) = match then_res {
        Ok(v) => {
            elab.rollback_attempt(then_cp, true);
            v
        }
        Err(e @ (ElabError::Failed(_) | ElabError::TransitiveFail))
            if !elab.undo.in_speculative_probe() =>
        {
            elab.rollback_attempt(then_cp, false);
            elab.record_recovered_error(e);
            let ty = expected.unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE));
            (elab.body.emit_unit(ty, range), ty)
        }
        Err(e) => {
            elab.rollback_attempt(then_cp, false);
            return Err(e);
        }
    };
    let (then_e, else_e, res_ty) = match else_opt {
        Some(el) => {
            let prev_else_fb = elab.in_symbolic_inline_fallback;
            elab.in_symbolic_inline_fallback = true;
            let else_cp = elab.begin_attempt(AttemptMode::RetainCode);
            apply_occurrence_refinement(exec, elab, file, cond_id, false);
            let el_res = elaborate_expr(exec, elab, file, el, expected.or(Some(then_ty)));
            elab.in_symbolic_inline_fallback = prev_else_fb;
            match el_res {
                Ok((ee, ety)) => {
                    elab.rollback_attempt(else_cp, true);
                    let join_ty = expected
                        .filter(|e| e.core != TermId::ANY_TYPE)
                        .unwrap_or_else(|| {
                            if then_ty.core == TermId::NEVER {
                                ety
                            } else {
                                then_ty
                            }
                        });
                    let (cthen, cthen_ty) =
                        coerce_to_expected_wrapper(elab, then_e, then_ty, Some(join_ty), range);
                    let (celse, celse_ty) =
                        coerce_to_expected_wrapper(elab, ee, ety, Some(join_ty), range);
                    if join_ty.core != TermId::ANY_TYPE {
                        unify_expected(elab, cthen_ty, join_ty, file.expr(then_id).span)?;
                        unify_expected(elab, celse_ty, join_ty, file.expr(el).span)?;
                    }
                    (cthen, celse, join_ty)
                }
                Err(e @ (ElabError::Failed(_) | ElabError::TransitiveFail))
                    if !elab.undo.in_speculative_probe() =>
                {
                    elab.rollback_attempt(else_cp, false);
                    elab.record_recovered_error(e);
                    let join_ty = expected
                        .filter(|e| e.core != TermId::ANY_TYPE)
                        .unwrap_or(then_ty);
                    (then_e, ExprId::NONE, join_ty)
                }
                Err(e) => {
                    elab.rollback_attempt(else_cp, false);
                    return Err(e);
                }
            }
        }
        None => (then_e, ExprId::NONE, TypeRef::from_closed(TermId::VOID)),
    };
    let e = elab.body.emit_if(cond_e, then_e, else_e, res_ty, range);
    Ok((e, res_ty))
}

/// Elaborate `when` / `inline when` chains with comptime branch selection & occurrence typing!
fn elaborate_when_expr(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    arms: &[OwnedCondArm],
    expected: Option<TypeRef>,
    is_inline: bool,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    let range = UnitElab::to_range(span);
    if arms.is_empty() {
        let ty = TypeRef::from_closed(TermId::VOID);
        return Ok((elab.body.emit_unit(ty, range), ty));
    }

    for (idx, arm) in arms.iter().enumerate() {
        if arm.cond.is_none() && idx + 1 < arms.len() {
            let diag = elab.emit_error(
                arm.span,
                Some(2222),
                "`else` arm in `when` must be the final arm",
            );
            return Err(ElabError::Failed(diag));
        }
    }

    if is_inline || elab.modal.contains(UnitModalFlags::IN_COMPTIME) {
        // `inline when` (or regular `when` in `comptime`): evaluate pure arm conditions in source
        // order at comptime; select the FIRST arm whose condition is provably true (or fallback
        // `cond == None`), pushing negations of prior arms into `LocalPtcStack`!
        let outer_cp = elab.begin_attempt(AttemptMode::RetainCode);
        for arm in arms {
            match arm.cond {
                None => {
                    let res = elaborate_expr(exec, elab, file, arm.body, expected);
                    return match res {
                        Ok(v) => {
                            elab.rollback_attempt(outer_cp, true);
                            Ok(v)
                        }
                        Err(e) => {
                            elab.rollback_attempt(outer_cp, false);
                            Err(e)
                        }
                    };
                }
                Some(cond_id) => {
                    if !is_inline
                        && (expr_has_comptime_side_effects(file, cond_id, 0)
                            || !is_comptime_type_or_reflection_cond(file, cond_id, 0))
                    {
                        break;
                    }
                    match try_eval_comptime_bool(exec, elab, file, cond_id) {
                        Some(true) => {
                            apply_occurrence_refinement(exec, elab, file, cond_id, true);
                            let res = elaborate_expr(exec, elab, file, arm.body, expected);
                            return match res {
                                Ok(v) => {
                                    elab.rollback_attempt(outer_cp, true);
                                    Ok(v)
                                }
                                Err(e) => {
                                    elab.rollback_attempt(outer_cp, false);
                                    Err(e)
                                }
                            };
                        }
                        Some(false) => {
                            // Record negation of this failed arm before trying subsequent arms!
                            apply_occurrence_refinement(exec, elab, file, cond_id, false);
                            continue;
                        }
                        None => {
                            if is_inline && expr_uses_runtime_local(elab, file, cond_id) {
                                elab.rollback_attempt(outer_cp, false);
                                let diag = elab.emit_error(
                                    arm.span,
                                    Some(2223),
                                    "inline conditional condition must be evaluable at comptime, not a runtime value",
                                );
                                return Err(ElabError::Failed(diag));
                            }
                            break; // Open/dynamic comptime condition: fall back to nested `if`.
                        }
                    }
                }
            }
        }
        elab.rollback_attempt(outer_cp, false);
    }

    // Dynamic `when` (or parametric `inline when` fallback): elaborate arms in SOURCE order so
    // each arm sees its own condition refinement (`cond_i == true`) AND the negations of all
    // preceding arms (`!cond_0 && ... && !cond_{i-1}`), popped cleanly on arm/when exit!
    let mut elaborated_arms: SmallVec<[(Option<ExprId>, ExprId, TypeRef, SourceRange); 8]> =
        SmallVec::with_capacity(arms.len());
    let outer_cp = elab.begin_attempt(AttemptMode::RetainCode);
    for arm in arms {
        let arm_range = UnitElab::to_range(arm.span);
        match arm.cond {
            None => {
                let prev_fb = elab.in_symbolic_inline_fallback;
                if is_inline {
                    elab.in_symbolic_inline_fallback = true;
                }
                let arm_cp = elab.begin_attempt(AttemptMode::RetainCode);
                let body_res = elaborate_expr(exec, elab, file, arm.body, expected);
                elab.in_symbolic_inline_fallback = prev_fb;
                match body_res {
                    Ok((b_e, b_ty)) => {
                        elab.rollback_attempt(arm_cp, true);
                        elaborated_arms.push((None, b_e, b_ty, arm_range));
                    }
                    Err(e) => {
                        elab.rollback_attempt(arm_cp, false);
                        elab.rollback_attempt(outer_cp, false);
                        return Err(e);
                    }
                }
            }
            Some(cond_id) => {
                let prev_fb = elab.in_symbolic_inline_fallback;
                if is_inline {
                    elab.in_symbolic_inline_fallback = true;
                }
                let cond_res = elaborate_expr(
                    exec,
                    elab,
                    file,
                    cond_id,
                    Some(TypeRef::from_closed(TermId::BOOL)),
                );
                let c_e = match cond_res {
                    Ok((ce, _)) => ce,
                    Err(e) => {
                        elab.in_symbolic_inline_fallback = prev_fb;
                        elab.rollback_attempt(outer_cp, false);
                        return Err(e);
                    }
                };
                let arm_cp = elab.begin_attempt(AttemptMode::RetainCode);
                apply_occurrence_refinement(exec, elab, file, cond_id, true);
                let body_res = elaborate_expr(exec, elab, file, arm.body, expected);
                elab.in_symbolic_inline_fallback = prev_fb;
                match body_res {
                    Ok((b_e, b_ty)) => {
                        elab.rollback_attempt(arm_cp, true);
                        elaborated_arms.push((Some(c_e), b_e, b_ty, arm_range));
                    }
                    Err(e) => {
                        elab.rollback_attempt(arm_cp, false);
                        elab.rollback_attempt(outer_cp, false);
                        return Err(e);
                    }
                }
                // Record negation of this arm for all subsequent arms in the chain.
                apply_occurrence_refinement(exec, elab, file, cond_id, false);
            }
        }
    }
    elab.rollback_attempt(outer_cp, true);

    // Fold elaborated arms right-to-left into nested `Op::If` with wrapper coercion.
    let mut cur: Option<(ExprId, TypeRef)> = None;
    for (cond_opt, b_e, b_ty, arm_range) in elaborated_arms.into_iter().rev() {
        match cond_opt {
            None => {
                let (cb_e, cb_ty) =
                    coerce_to_expected_wrapper(elab, b_e, b_ty, expected, arm_range);
                cur = Some((cb_e, cb_ty));
            }
            Some(c_e) => {
                let (cthen, else_e, res_ty) = match cur {
                    Some((ee, ety)) => {
                        let join_ty = expected
                            .filter(|e| e.core != TermId::ANY_TYPE)
                            .unwrap_or_else(|| {
                                if b_ty.core != TermId::NEVER {
                                    b_ty
                                } else {
                                    ety
                                }
                            });
                        let (ct, _) =
                            coerce_to_expected_wrapper(elab, b_e, b_ty, Some(join_ty), arm_range);
                        let (ce, _) =
                            coerce_to_expected_wrapper(elab, ee, ety, Some(join_ty), arm_range);
                        (ct, ce, join_ty)
                    }
                    None => (b_e, ExprId::NONE, TypeRef::from_closed(TermId::VOID)),
                };
                let if_e = elab.body.emit_if(c_e, cthen, else_e, res_ty, arm_range);
                cur = Some((if_e, res_ty));
            }
        }
    }
    Ok(cur.unwrap_or_else(|| {
        let ty = TypeRef::from_closed(TermId::VOID);
        (elab.body.emit_unit(ty, range), ty)
    }))
}

fn elaborate_match_expr(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    scrut_id: OwnedExprId,
    arms: &[OwnedPatternArm],
    expected: Option<TypeRef>,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    let range = UnitElab::to_range(span);
    // Inline comptime match (`inline if repr is do { .untagged => ..., _ => ... }`,
    // `inline if wrap_key is key? do { ... }`): evaluate the scrutinee at comptime, bind any
    // pattern variables to their concrete comptime values, and elaborate ONLY the matching arm!
    if elab.modal.contains(UnitModalFlags::IN_INLINE_CONTROL) {
        let ct_scrut = try_eval_const_local_init(exec, elab, file, scrut_id, None, span)
            .filter(|&(t, _)| {
                !matches!(
                    elab.pool().view(t),
                    TermData::Rigid { .. } | TermData::Bound { .. } | TermData::Hole { .. }
                )
            })
            .or_else(|| {
                let scope = current_type_scope(elab);
                eval_type_in_elab(exec, elab, file, scrut_id, &scope)
                    .filter(|&t| {
                        t != TermId::ANY_TYPE
                            && !matches!(
                                elab.pool().view(t),
                                TermData::Rigid { .. }
                                    | TermData::Bound { .. }
                                    | TermData::Hole { .. }
                            )
                            && !term_contains_symbolic_binder(elab.pool(), t, 0)
                    })
                    .map(|t| (t, TypeRef::from_closed(TermId::TYPE)))
            });
        if let Some((ct_val, ct_ty)) = ct_scrut {
            for arm in arms {
                if arm.guard.is_none()
                    && comptime_val_matches_hir_pat(exec, elab, file, ct_val, arm.pat)
                {
                    let prev = elab.modal;
                    let saved_clause_len = elab.clause_scope.len();
                    elab.modal.remove(UnitModalFlags::IN_INLINE_CONTROL);
                    elab.locals.push_scope();
                    let mut init_stmts = SmallVec::<[ExprId; 4]>::new();
                    bind_comptime_pat_locals(
                        exec,
                        elab,
                        file,
                        ct_val,
                        ct_ty.core,
                        arm.pat,
                        range,
                        &mut init_stmts,
                    );
                    let res = elaborate_expr(exec, elab, file, arm.body, expected);
                    elab.locals.pop_scope();
                    elab.clause_scope.truncate(saved_clause_len);
                    elab.modal = prev;
                    return res.map(|(body_e, body_ty)| {
                        if init_stmts.is_empty() {
                            (body_e, body_ty)
                        } else {
                            (
                                elab.body.emit_block(&init_stmts, body_e, body_ty, range),
                                body_ty,
                            )
                        }
                    });
                }
            }
        }
    }
    let (scrut_e, scrut_ty) = elaborate_expr(exec, elab, file, scrut_id, None)?;
    // If this is a symbolic `inline if T is do { ... }` over a generic `Type` scrutinee,
    // recover the scrutinee's `TermId` (`Rigid(T)`) so single type patterns (`'u8`, `'Wrap<U>`)
    // refine `T` with fresh `Rigid` type binders and scoped PTC facts (never narrowing `Or`!).
    let symbolic_type_scrut: Option<TermId> = if elab
        .modal
        .contains(UnitModalFlags::IN_INLINE_CONTROL)
        && scrut_ty.core == TermId::TYPE
    {
        let scope = current_type_scope(elab);
        eval_type_in_elab(exec, elab, file, scrut_id, &scope)
            .filter(|&t| t != TermId::ANY_TYPE && t != TermId::TYPE)
    } else {
        None
    };

    let mut ir_arms = SmallVec::<[MatchArmRef; 8]>::with_capacity(arms.len());
    let mut arm_tys = SmallVec::<[TypeRef; 8]>::with_capacity(arms.len());
    let mut pa_arms = Vec::with_capacity(arms.len());
    let mut res_ty = expected;

    for (idx, arm) in arms.iter().enumerate() {
        let arm_cp = elab.begin_attempt(AttemptMode::RetainCode);
        let saved_clause_len = elab.clause_scope.len();
        elab.locals.push_scope();
        let el_pat = elaborate_pattern(exec, elab, file, arm.pat, scrut_ty, false)?;
        if let Some(scrut_type_term) = symbolic_type_scrut {
            apply_symbolic_type_pat_refinement(
                exec,
                elab,
                file,
                scrut_type_term,
                arm.pat,
                idx as u32,
                file.pat(arm.pat).span,
            );
        }
        let guard_e = match arm.guard {
            Some(g) => {
                elaborate_expr(
                    exec,
                    elab,
                    file,
                    g,
                    Some(TypeRef::from_closed(TermId::BOOL)),
                )?
                .0
            }
            None => ExprId::NONE,
        };
        let arm_expected = if expected.is_none()
            && matches!(file.expr(arm.body).kind, OwnedExprKind::ErrorNew(_))
            && res_ty.is_some_and(|r| {
                !matches!(
                    elab.pool().view(r.core),
                    TermData::ErrorResult { .. } | TermData::DeferredErrorResult { .. }
                )
            }) {
            None
        } else {
            res_ty
        };
        let arm_res = elaborate_expr(exec, elab, file, arm.body, arm_expected);
        let (raw_body_e, body_ty) = match arm_res {
            Ok(v) => v,
            Err(e) => {
                elab.locals.pop_scope();
                elab.clause_scope.truncate(saved_clause_len);
                elab.rollback_attempt(arm_cp, false);
                return Err(e);
            }
        };
        if body_ty.core != TermId::NEVER {
            if res_ty.is_none() {
                res_ty = Some(body_ty);
            } else if let Some(prev_res) = res_ty {
                // Widen match result type if a later arm introduces an `ErrorResult` or `Optional`
                // wrapper around an earlier arm's unwrapped success/present type (e.g. `v? => v, null => default_when_missing()`).
                let widened = match elab.pool().view(body_ty.core) {
                    TermData::ErrorResult {
                        errors: e2,
                        result: r2,
                    } => {
                        let e2_vec: SmallVec<[TermId; 4]> = e2.into_iter().collect();
                        if r2 == prev_res.core {
                            Some(body_ty)
                        } else if r2 == TermId::NEVER {
                            let merged = match elab.pool().view(prev_res.core) {
                                TermData::ErrorResult {
                                    errors: e1,
                                    result: r1,
                                } => {
                                    let mut all: SmallVec<[TermId; 4]> = e1.into_iter().collect();
                                    for e in e2_vec {
                                        if !all.contains(&e) {
                                            all.push(e);
                                        }
                                    }
                                    sort_errors_canonical(elab.pt.fcu, &mut all);
                                    elab.pool().intern_term(
                                        elab.tid(),
                                        &TermKey::ErrorResult {
                                            errors: &all,
                                            result: r1,
                                        },
                                    )
                                }
                                _ => elab.pool().intern_term(
                                    elab.tid(),
                                    &TermKey::ErrorResult {
                                        errors: &e2_vec,
                                        result: prev_res.core,
                                    },
                                ),
                            };
                            Some(TypeRef::new(merged, prev_res.env))
                        } else if let TermData::ErrorResult {
                            errors: e1,
                            result: r1,
                        } = elab.pool().view(prev_res.core)
                        {
                            if r1 == r2 && e2_vec.len() > e1.len() {
                                Some(body_ty)
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    }
                    TermData::Optional(inner) if inner == prev_res.core => Some(body_ty),
                    _ => None,
                };
                if let Some(w) = widened {
                    res_ty = Some(w);
                }
            }
        }
        let (body_e, coerced_ty) =
            coerce_to_expected_wrapper(elab, raw_body_e, body_ty, res_ty, range);
        if let Some(exp) = res_ty {
            if !elab.undo.in_speculative_probe()
                && exp.core != TermId::ANY_TYPE
                && coerced_ty.core != TermId::ANY_TYPE
                && coerced_ty.core != TermId::NEVER
                && !crate::sigs::term_contains_any_marker(elab.pool(), exp.core, 0)
                && !crate::sigs::term_contains_any_marker(elab.pool(), coerced_ty.core, 0)
                && !matches!(
                    elab.pool().view(coerced_ty.core),
                    TermData::Primitive(Primitive::Integer | Primitive::Float)
                )
            {
                if let Err(e) = unify_expected(elab, coerced_ty, exp, file.expr(arm.body).span) {
                    elab.locals.pop_scope();
                    elab.clause_scope.truncate(saved_clause_len);
                    elab.rollback_attempt(arm_cp, false);
                    return Err(e);
                }
            }
        }
        elab.locals.pop_scope();
        elab.clause_scope.truncate(saved_clause_len);
        elab.rollback_attempt(arm_cp, true);

        ir_arms.push(MatchArmRef {
            pattern: el_pat.pat_id,
            guard: guard_e,
            body: body_e,
        });
        arm_tys.push(coerced_ty);
        if let Ok(pa_arm) = PaMatchArm::new(idx, el_pat.pa_pat, arm.guard.is_some()) {
            pa_arms.push(pa_arm);
        }
    }
    // Retroactively coerce earlier arms if a later arm widened `res_ty` to `?T` or `!E T`.
    if let Some(final_res) = res_ty {
        for (arm, &aty) in ir_arms.iter_mut().zip(arm_tys.iter()) {
            if aty.core != TermId::NEVER && aty.core != final_res.core {
                arm.body =
                    coerce_to_expected_wrapper(elab, arm.body, aty, Some(final_res), range).0;
            }
        }
    }

    let plan_idx = compile_match_plan(exec, elab, scrut_ty, pa_arms, arms, span);
    let final_ty = res_ty.unwrap_or(TypeRef::from_closed(TermId::VOID));
    let e = elab
        .body
        .emit_match(scrut_e, plan_idx, &ir_arms, final_ty, range);
    Ok((e, final_ty))
}

fn resolve_effect_pat_op(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    pat_id: OwnedPatId,
    comp_effects: &[(DeclId, SmallVec<[TermId; 4]>)],
) -> (
    Option<DeclId>,
    SmallVec<[TermId; 4]>,
    SmallVec<[OwnedPatId; 4]>,
    bool,
) {
    let (arm_is_async, unwrapped_pat_id) = match &file.pat(pat_id).kind {
        OwnedPatternKind::Async(inner) => (true, *inner),
        _ => (false, pat_id),
    };
    let (head_id, sub_pats): (OwnedPatId, SmallVec<[OwnedPatId; 4]>) =
        match &file.pat(unwrapped_pat_id).kind {
            OwnedPatternKind::AppTuple(head, subs) => (*head, subs.iter().copied().collect()),
            _ => (unwrapped_pat_id, SmallVec::new()),
        };

    let (decl, targs) =
        match &file.pat(head_id).kind {
            OwnedPatternKind::Const(expr_id) | OwnedPatternKind::Comptime(expr_id) => {
                match &file.expr(*expr_id).kind {
                    OwnedExprKind::NFApplication(callee, nf_args) => {
                        let decl = resolve_expr_to_decl(elab.pt, file, *callee);
                        let mut targs = SmallVec::new();
                        let scope = current_type_scope(elab);
                        for arg in nf_args {
                            let arg_e = match arg {
                                OwnedArg::Positional(e)
                                | OwnedArg::Named(_, e)
                                | OwnedArg::Expand(e)
                                | OwnedArg::Implicit(e)
                                | OwnedArg::PostLambda(e) => *e,
                            };
                            if let Ok(t) = eval_type_expr(exec, elab.pt, file, arg_e, &scope) {
                                targs.push(t);
                            }
                        }
                        (decl, targs)
                    }
                    OwnedExprKind::Projection(base_e, name) => {
                        let sym = elab.intern_sym(name);
                        let mut found = None;
                        if let Some(parent_decl) = resolve_expr_to_decl(elab.pt, file, *base_e)
                            && elab
                                .pt
                                .fcu
                                .decls
                                .meta(parent_decl)
                                .is_some_and(|m| m.kind == DeclKind::Effect)
                        {
                            for idx in 0..elab.pt.fcu.decls.decl_count() {
                                let cd = DeclId(idx);
                                if elab.pt.fcu.decls.meta(cd).is_some_and(|m| {
                                    m.parent.get() == Some(parent_decl)
                                        && m.name == sym
                                        && m.kind == DeclKind::EffectOp
                                }) {
                                    found = Some(cd);
                                    break;
                                }
                            }
                        }
                        if found.is_none() {
                            found = resolve_expr_to_decl(elab.pt, file, *expr_id);
                        }
                        (found, SmallVec::new())
                    }
                    _ => (
                        resolve_expr_to_decl(elab.pt, file, *expr_id),
                        SmallVec::new(),
                    ),
                }
            }
            OwnedPatternKind::NormalForm { head, args } => {
                let decl = resolve_expr_to_decl(elab.pt, file, *head);
                let mut targs = SmallVec::new();
                let scope = current_type_scope(elab);
                for (_, arg_pat) in args {
                    if let OwnedPatternKind::Const(e) | OwnedPatternKind::Comptime(e) =
                        &file.pat(*arg_pat).kind
                    {
                        if let Ok(t) = eval_type_expr(exec, elab.pt, file, *e, &scope) {
                            targs.push(t);
                        }
                    }
                }
                (decl, targs)
            }
            OwnedPatternKind::Binding { name, .. } => {
                let s = elab.intern_sym(name);
                let mut found = None;
                for (d, _) in comp_effects {
                    if elab.pt.fcu.decls.meta(*d).is_some_and(|m| m.name == s) {
                        found = Some(*d);
                        break;
                    }
                }
                if found.is_none() {
                    if let Some(d) =
                        lookup_module_or_prelude_export(elab.pt, elab.module, elab.pkg, s)
                    {
                        if elab.pt.fcu.decls.meta(d).is_some_and(|m| {
                            matches!(m.kind, DeclKind::Effect | DeclKind::EffectOp)
                        }) {
                            found = Some(d);
                        }
                    }
                }
                (found, SmallVec::new())
            }
            OwnedPatternKind::Projection(base_pat, name) => {
                let s = elab.intern_sym(name);
                let mut found = None;
                // Resolve `EffectGroup.op` directly via parent `DeclKind::Effect` declaration so
                // nested handlers also see `EffectGroup.op` during pre-scan (when `comp_effects` is empty).
                let parent_decl = match &file.pat(*base_pat).kind {
                    OwnedPatternKind::Const(e) | OwnedPatternKind::Comptime(e) => {
                        resolve_expr_to_decl(elab.pt, file, *e)
                    }
                    OwnedPatternKind::Binding {
                        name: base_name, ..
                    } => {
                        let bsym = elab.intern_sym(base_name);
                        lookup_module_or_prelude_export(elab.pt, elab.module, elab.pkg, bsym)
                    }
                    _ => None,
                };
                if let Some(pdecl) = parent_decl
                    && elab
                        .pt
                        .fcu
                        .decls
                        .meta(pdecl)
                        .is_some_and(|m| m.kind == DeclKind::Effect)
                {
                    for idx in 0..elab.pt.fcu.decls.decl_count() {
                        let cd = DeclId(idx);
                        if elab.pt.fcu.decls.meta(cd).is_some_and(|m| {
                            m.parent.get() == Some(pdecl)
                                && m.name == s
                                && m.kind == DeclKind::EffectOp
                        }) {
                            found = Some(cd);
                            break;
                        }
                    }
                }
                if found.is_none() {
                    for (d, _) in comp_effects {
                        if elab.pt.fcu.decls.meta(*d).is_some_and(|m| m.name == s) {
                            found = Some(*d);
                            break;
                        }
                    }
                }
                if found.is_none() {
                    if let Some(d) =
                        lookup_module_or_prelude_export(elab.pt, elab.module, elab.pkg, s)
                    {
                        if elab.pt.fcu.decls.meta(d).is_some_and(|m| {
                            matches!(m.kind, DeclKind::Effect | DeclKind::EffectOp)
                        }) {
                            found = Some(d);
                        }
                    }
                }
                (found, SmallVec::new())
            }
            _ => (None, SmallVec::new()),
        };

    (decl, targs, sub_pats, arm_is_async)
}

fn wrap_async_handle_ty(elab: &UnitElab<'_, '_, '_>, y_ty: TypeRef) -> TypeRef {
    if let Some(handle_decl) = elab.pt.fcu.protocols.async_handle_type {
        let core = elab.pool().intern_term(
            elab.tid(),
            &TermKey::Nominal {
                decl: handle_decl,
                args: &[y_ty.core],
            },
        );
        TypeRef::new(core, y_ty.env)
    } else {
        y_ty
    }
}

fn wrap_async_sig_return(
    elab: &UnitElab<'_, '_, '_>,
    sig_term: TermId,
    handle_ty: TermId,
) -> TermId {
    match elab.pool().view(sig_term) {
        TermData::Function { params, .. } => {
            let p_specs: SmallVec<[semantic_pool::ParamSpec; 8]> = params.into_iter().collect();
            elab.pool().intern_term(
                elab.tid(),
                &TermKey::Function {
                    params: &p_specs,
                    result: handle_ty,
                },
            )
        }
        TermData::PureFunction(inner) => {
            let ni = wrap_async_sig_return(elab, inner, handle_ty);
            elab.pool()
                .intern_term(elab.tid(), &TermKey::PureFunction(ni))
        }
        TermData::UnsafeFunction(inner) => {
            let ni = wrap_async_sig_return(elab, inner, handle_ty);
            elab.pool()
                .intern_term(elab.tid(), &TermKey::UnsafeFunction(ni))
        }
        TermData::NormalFormFunction { inner, .. } => wrap_async_sig_return(elab, inner, handle_ty),
        _ => sig_term,
    }
}

fn wrap_async_runtime_comp_ty(elab: &UnitElab<'_, '_, '_>, res_ty: TypeRef) -> TypeRef {
    if let Some(ops_decl) = elab.pt.fcu.protocols.async_runtime_ops_effect {
        let mut child_ops: SmallVec<[DeclId; 8]> = SmallVec::new();
        for idx in 0..elab.pt.fcu.decls.decl_count() {
            let cd = DeclId(idx);
            if elab
                .pt
                .fcu
                .decls
                .meta(cd)
                .is_some_and(|m| m.parent.get() == Some(ops_decl) && m.kind == DeclKind::EffectOp)
            {
                child_ops.push(cd);
            }
        }
        let eff_ops: SmallVec<[semantic_pool::EffectOpRef<'_>; 8]> = if child_ops.is_empty() {
            smallvec::smallvec![semantic_pool::EffectOpRef {
                decl: ops_decl,
                args: &[],
            }]
        } else {
            child_ops
                .iter()
                .map(|&d| semantic_pool::EffectOpRef { decl: d, args: &[] })
                .collect()
        };
        let comp_core = elab.pool().intern_term(
            elab.tid(),
            &TermKey::Computation {
                effects: &eff_ops,
                result: res_ty.core,
            },
        );
        TypeRef::new(comp_core, res_ty.env)
    } else {
        res_ty
    }
}

fn elaborate_as_async_thunk(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    body_expr_id: OwnedExprId,
    expected_ret: Option<TypeRef>,
    range: SourceRange,
) -> ElabResult<(ExprId, TypeRef, TypeRef)> {
    let outer_cutoff = elab.body.local_count();
    elab.captures.push(CaptureFrame {
        outer_local_cutoff: outer_cutoff,
        captured_locals: Vec::new(),
    });
    elab.locals.push_scope();
    let prev_handled_len = elab.handled_effect_ops.len();
    if let Some(ops_decl) = elab.pt.fcu.protocols.async_runtime_ops_effect {
        elab.handled_effect_ops.push(ops_decl);
    }
    let inner_expected = expected_ret.map(|t| unwrap_computation(elab.pool(), t));
    let thunk_ret_exp = inner_expected.map(|t| wrap_async_runtime_comp_ty(elab, t));
    let saved_expected_return = std::mem::replace(&mut elab.expected_return_ty, thunk_ret_exp);
    let body_res = elaborate_expr(exec, elab, file, body_expr_id, inner_expected);
    elab.expected_return_ty = saved_expected_return;
    elab.handled_effect_ops.truncate(prev_handled_len);
    elab.locals.pop_scope();
    let frame = elab.captures.pop().unwrap_or(CaptureFrame {
        outer_local_cutoff: outer_cutoff,
        captured_locals: Vec::new(),
    });
    let (raw_body_e, raw_body_ty) = body_res?;
    let (body_e, coerced_ty) = if let Some(exp) = inner_expected {
        let (ce, ct) = coerce_to_expected_wrapper(elab, raw_body_e, raw_body_ty, Some(exp), range);
        if ct.core != TermId::NEVER && (ct.core != TermId::VOID || exp.core == TermId::VOID) {
            unify_expected(elab, ct, exp, file.expr(body_expr_id).span)?;
        }
        (ce, ct)
    } else {
        (raw_body_e, raw_body_ty)
    };
    let val_ty = unwrap_computation(elab.pool(), coerced_ty);
    let mut cap_specs = SmallVec::<[CaptureSpec; 4]>::with_capacity(frame.captured_locals.len());
    let mut env_tys = SmallVec::<[TermId; 4]>::with_capacity(frame.captured_locals.len());
    for &(outer_local, cap_local, cap_ty) in &frame.captured_locals {
        let init_e = elab.body.emit_local(outer_local, cap_ty, range);
        cap_specs.push(CaptureSpec {
            binding: cap_local,
            ty: cap_ty,
            initializer: init_e,
        });
        env_tys.push(cap_ty.core);
    }
    let sig_result = wrap_async_runtime_comp_ty(elab, val_ty).core;
    let sig_core = elab.pool().intern_term(
        elab.tid(),
        &TermKey::Function {
            params: &[],
            result: sig_result,
        },
    );
    let clos_core = elab.pool().intern_term(
        elab.tid(),
        &TermKey::Closure {
            environment: &env_tys,
            signature: sig_core,
        },
    );
    let clos_ty = TypeRef::from_closed(clos_core);
    let clos_e = elab
        .body
        .emit_closure(&[], &cap_specs, body_e, clos_ty, range);
    Ok((clos_e, clos_ty, val_ty))
}

fn elaborate_await_expr(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    inner_id: OwnedExprId,
    expected: Option<TypeRef>,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    let range = UnitElab::to_range(span);
    let (inner_e, inner_ty) = elaborate_expr(exec, elab, file, inner_id, None)?;
    let method_sym = elab.intern_sym("await_value");
    let mut search_ty = inner_ty.core;
    let mut await_method = None;
    for _ in 0..4 {
        let search_inf = elab.inf.frozen(TypeRef::from_closed(search_ty));
        let inherent = resolve_inherent_members(elab.pt, &elab.inf, search_inf, method_sym);
        if let Some(m) = select_inherent_member(exec, elab, &inherent, search_ty) {
            await_method = Some(m);
            break;
        }
        if let Some(m) = find_trait_method_for_receiver(exec, elab, search_inf, method_sym) {
            await_method = Some(m);
            break;
        }
        match elab.pool().view(search_ty) {
            TermData::Pointer(inner) | TermData::Lift(inner) => search_ty = inner,
            _ => break,
        }
    }
    let Some(method_decl) = await_method else {
        let got_str = elab.format_type_ref(inner_ty);
        let diag = elab.emit_error(
            span,
            Some(2245),
            format!(
                "cannot `.await` value of type `{got_str}`: type does not implement `builtin.Await`"
            ),
        );
        return Err(ElabError::Failed(diag));
    };
    elab.body.header.flags |= BodyFlags::HAS_EFFECTS;
    if let Some(ops_decl) = elab.pt.fcu.protocols.async_runtime_ops_effect {
        check_effect_decls_allowed(elab, &[ops_decl], span)?;
    }
    let (adapted_recv, adapted_recv_ty) =
        adapt_method_receiver(exec, elab, method_decl, inner_e, inner_ty, range);
    let subject_clauses = crate::sigs::extract_subject_clause_args(elab.pool(), search_ty);
    let (call_e, call_ty) = finish_decl_call_full(
        exec,
        elab,
        file,
        method_decl,
        vec![(adapted_recv, adapted_recv_ty)],
        &subject_clauses,
        &[],
        &subject_clauses,
        &[],
        &[],
        expected,
        Some(search_ty),
        span,
    )?;
    let raw_out = unwrap_computation(elab.pool(), call_ty);
    let norm_core = crate::sigs::normalize_assoc_field_type(exec, elab.pt, raw_out.core);
    let out_ty = TypeRef::new(norm_core, raw_out.env);
    let final_e = if matches!(elab.pool().view(call_ty.core), TermData::Computation { .. }) {
        elab.body.emit_effect_run(call_e, &[], out_ty, range)
    } else {
        call_e
    };
    Ok((final_e, out_ty))
}

fn extract_effect_op_sig(
    pool: &semantic_pool::SemanticPool,
    tid: fcu::ThreadId,
    sig_term: TermId,
    op_args: &[TermId],
) -> (SmallVec<[TermId; 4]>, TypeRef) {
    let mut cur = sig_term;
    for _ in 0..4 {
        match pool.view(cur) {
            TermData::Function { params, result, .. } => {
                let ps: SmallVec<[TermId; 4]> = params
                    .into_iter()
                    .map(|p| {
                        let mut pt = p.ty;
                        if !op_args.is_empty() {
                            pt = subst_term(pool, tid, pt, 1, op_args);
                            pt = subst_term(pool, tid, pt, 0, op_args);
                        }
                        pt
                    })
                    .collect();
                let mut rt = result;
                if !op_args.is_empty() {
                    rt = subst_term(pool, tid, rt, 1, op_args);
                    rt = subst_term(pool, tid, rt, 0, op_args);
                }
                return (ps, unwrap_computation(pool, TypeRef::from_closed(rt)));
            }
            TermData::PureFunction(inner)
            | TermData::UnsafeFunction(inner)
            | TermData::ComptimeFunction(inner)
            | TermData::AbiFunction { inner, .. }
            | TermData::NormalFormFunction { inner, .. } => cur = inner,
            _ => break,
        }
    }
    (SmallVec::new(), TypeRef::from_closed(TermId::VOID))
}

/// Determine the [`body_ir::EffectAbi`] for an effect operation declaration (`Async`, `Capturing`,
/// `DirectPassing`, or `Direct`) by inspecting its HIR modifiers, trailing `catch` parameter,
/// signature `Continuation` parameter, and `^attrs.effects.direct_passing` attributes.
fn effect_op_abi(
    exec: &FcuElabExecutor,
    elab: &UnitElab<'_, '_, '_>,
    op_decl: DeclId,
    sig_term: TermId,
) -> body_ir::EffectAbi {
    if elab
        .pt
        .fcu
        .decls
        .meta(op_decl)
        .is_some_and(|m| m.flags.contains(DeclFlags::IS_ASYNC_EFFECT))
    {
        return body_ir::EffectAbi::Async;
    }
    let mut is_direct_passing = false;
    if let Some((op_file, op_item)) = exec.load_decl_hir(elab.pt.fcu, op_decl) {
        if let crate::hir_repr::OwnedItemKind::Effect(fn_sig, mods) = &op_item.kind {
            if mods.is_async {
                return body_ir::EffectAbi::Async;
            }
            if fn_sig
                .params
                .last()
                .is_some_and(|p| p.ty.flags & hir::common::TPARAM_CATCH != 0)
            {
                return body_ir::EffectAbi::Capturing;
            }
            is_direct_passing = mods.is_direct_passing;
        }
        if !is_direct_passing {
            if let Some(attrs) = op_file
                .decl_to_item
                .get(&op_decl)
                .and_then(|item_idx| op_file.item_attrs.get(item_idx))
            {
                is_direct_passing = attrs.iter().any(|a| {
                    a.expression.contains("direct_passing")
                        || a.config_key.as_deref() == Some("direct_passing")
                });
            }
        }
    }
    // Also inspect the canonical signature term (works even for mounted `.flimg` effect decls).
    let mut cur = sig_term;
    for _ in 0..4 {
        match elab.pool().view(cur) {
            TermData::Function { params, .. } => {
                if params.into_iter().last().is_some_and(|p| {
                    matches!(
                        elab.pool().view(p.ty),
                        TermData::Primitive(semantic_pool::Primitive::Continuation)
                    )
                }) {
                    return body_ir::EffectAbi::Capturing;
                }
                break;
            }
            TermData::PureFunction(inner)
            | TermData::UnsafeFunction(inner)
            | TermData::ComptimeFunction(inner)
            | TermData::AbiFunction { inner, .. }
            | TermData::NormalFormFunction { inner, .. } => cur = inner,
            _ => break,
        }
    }
    if is_direct_passing {
        body_ir::EffectAbi::DirectPassing
    } else {
        body_ir::EffectAbi::Direct
    }
}

fn effect_op_is_inline(
    exec: &FcuElabExecutor,
    elab: &UnitElab<'_, '_, '_>,
    op_decl: DeclId,
) -> bool {
    if elab
        .pt
        .fcu
        .decls
        .meta(op_decl)
        .is_some_and(|m| m.flags.contains(DeclFlags::IS_INLINE))
    {
        return true;
    }
    if let Some((_, op_item)) = exec.load_decl_hir(elab.pt.fcu, op_decl)
        && let crate::hir_repr::OwnedItemKind::Effect(_, mods) = &op_item.kind
    {
        return mods.is_inline;
    }
    false
}

fn check_effect_decls_allowed(
    elab: &mut UnitElab<'_, '_, '_>,
    req_decls: &[DeclId],
    span: SourceSpan,
) -> ElabResult<()> {
    if req_decls.is_empty() || elab.undo.in_speculative_probe() {
        return Ok(());
    }
    let mut allowed_decls: SmallVec<[DeclId; 4]> =
        elab.handled_effect_ops.iter().copied().collect();
    let mut has_symbolic_row = false;
    if let Some(exp_ret) = elab.expected_return_ty {
        let mut cur = exp_ret.core;
        for _ in 0..8 {
            if cur == TermId::ANY_TYPE
                || matches!(
                    elab.pool().view(cur),
                    TermData::Bound { .. } | TermData::Rigid { .. }
                )
            {
                has_symbolic_row = true;
                break;
            }
            match elab.pool().view(cur) {
                TermData::Computation { effects, result } => {
                    for op in effects {
                        allowed_decls.push(op.decl);
                    }
                    cur = result;
                }
                _ => break,
            }
        }
    }
    if has_symbolic_row {
        return Ok(());
    }
    for &req in req_decls {
        let mut is_allowed = allowed_decls.contains(&req);
        if !is_allowed
            && let Some(parent_eff) = elab.pt.fcu.decls.meta(req).and_then(|m| m.parent.get())
            && allowed_decls.contains(&parent_eff)
        {
            is_allowed = true;
        }
        if !is_allowed
            && elab
                .pt
                .fcu
                .decls
                .meta(req)
                .is_some_and(|m| m.kind == DeclKind::Effect)
        {
            let mut has_children = false;
            let mut all_children_allowed = true;
            for idx in 0..elab.pt.fcu.decls.decl_count() {
                let cd = DeclId(idx);
                if elab
                    .pt
                    .fcu
                    .decls
                    .meta(cd)
                    .is_some_and(|m| m.parent.get() == Some(req) && m.kind == DeclKind::EffectOp)
                {
                    has_children = true;
                    if !allowed_decls.contains(&cd) {
                        all_children_allowed = false;
                        break;
                    }
                }
            }
            if has_children && all_children_allowed {
                is_allowed = true;
            }
        }
        if !is_allowed
            && let Some(ops_decl) = elab.pt.fcu.protocols.async_runtime_ops_effect
            && (req == ops_decl
                || elab.pt.fcu.decls.meta(req).and_then(|m| m.parent.get()) == Some(ops_decl))
        {
            // Any function whose allowed effect row includes an `async effect` runs inside an
            // enclosing `.use(runtime)` boundary, so `AsyncRuntimeOps` is dynamically installed.
            let has_async_allowed = allowed_decls.iter().any(|&ad| {
                if elab
                    .pt
                    .fcu
                    .decls
                    .meta(ad)
                    .is_some_and(|m| m.flags.contains(DeclFlags::IS_ASYNC_EFFECT))
                {
                    return true;
                }
                if elab
                    .pt
                    .fcu
                    .decls
                    .meta(ad)
                    .is_some_and(|m| m.kind == DeclKind::Effect)
                {
                    for idx in 0..elab.pt.fcu.decls.decl_count() {
                        let cd = DeclId(idx);
                        if elab.pt.fcu.decls.meta(cd).is_some_and(|m| {
                            m.parent.get() == Some(ad)
                                && m.flags.contains(DeclFlags::IS_ASYNC_EFFECT)
                        }) {
                            return true;
                        }
                    }
                }
                false
            });
            if has_async_allowed {
                is_allowed = true;
            }
        }
        if !is_allowed {
            let eff_name = elab
                .pt
                .fcu
                .decls
                .meta(req)
                .map(|m| elab.pool().sym_str(m.name).to_string())
                .unwrap_or_else(|| format!("effect#{}", req.0));
            let diag = elab.emit_error(
                span,
                Some(2243),
                format!(
                    "unhandled effect `{eff_name}`: enclosing function does not declare `#{eff_name}` in its effect row"
                ),
            );
            return Err(ElabError::Failed(diag));
        }
    }
    Ok(())
}

fn is_irrefutable_body_pat(body: &body_ir::BodyIrBuilder, pat: body_ir::PatId) -> bool {
    if pat.is_none() {
        return true;
    }
    match body.pat_view(pat) {
        body_ir::PatView::Wild | body_ir::PatView::Unit => true,
        body_ir::PatView::Binding { inner, .. } | body_ir::PatView::Observe { inner, .. } => {
            is_irrefutable_body_pat(body, inner)
        }
        body_ir::PatView::Tuple(items) => items.iter().all(|p| is_irrefutable_body_pat(body, p)),
        _ => false,
    }
}

fn is_effect_handler_group_exhaustive(
    body: &body_ir::BodyIrBuilder,
    fcu: &fcu::Fcu,
    op_param_tys: &[TermId],
    arms: &[MatchArmRef],
) -> bool {
    let mut saw_true = false;
    let mut saw_false = false;
    let mut covered_variants: SmallVec<[u32; 8]> = SmallVec::new();

    for arm in arms {
        // Guarded arms may fail at runtime and forward to an outer handler.
        if arm.guard.is_some() {
            continue;
        }
        if is_irrefutable_body_pat(body, arm.pattern) {
            return true;
        }
        if op_param_tys.len() == 1 {
            match body.pat_view(arm.pattern) {
                body_ir::PatView::LitInline(body_ir::PatInlineLit::Bool(true)) => saw_true = true,
                body_ir::PatView::LitInline(body_ir::PatInlineLit::Bool(false)) => saw_false = true,
                body_ir::PatView::VariantUnit { index, .. } => {
                    if !covered_variants.contains(&index) {
                        covered_variants.push(index);
                    }
                }
                body_ir::PatView::Variant { index, fields, .. } => {
                    if fields.iter().all(|p| is_irrefutable_body_pat(body, p))
                        && !covered_variants.contains(&index)
                    {
                        covered_variants.push(index);
                    }
                }
                _ => {}
            }
        }
    }
    if op_param_tys.len() == 1 {
        if op_param_tys[0] == TermId::BOOL && saw_true && saw_false {
            return true;
        }
        if let TermData::Nominal { decl, .. } = fcu.pool.view(op_param_tys[0])
            && let Some(hdr) = fcu.decls.nominals.get(decl.0)
            && !hdr.variants.is_empty()
        {
            let variant_count = fcu
                .pool
                .extra_slice(hdr.variants)
                .first()
                .copied()
                .unwrap_or(0) as usize;
            if variant_count > 0 && covered_variants.len() >= variant_count {
                return true;
            }
        }
    }
    false
}

fn collect_body_unhandled_effects(
    body: &body_ir::BodyIrBuilder,
    pool: &semantic_pool::SemanticPool,
    root: ExprId,
    out: &mut SmallVec<[(DeclId, SmallVec<[TermId; 4]>); 4]>,
) {
    if root.is_none() {
        return;
    }
    let mut stack: SmallVec<[ExprId; 32]> = SmallVec::new();
    stack.push(root);
    while let Some(e) = stack.pop() {
        if e.is_none() || e.index() >= body.expr_count() {
            continue;
        }
        match body.expr_view(e) {
            body_ir::ExprView::EffectRequest {
                operation,
                arguments,
                ..
            } => {
                let op_args: SmallVec<[TermId; 4]> = pool
                    .extra_slice(operation.arguments)
                    .iter()
                    .map(|&w| TermId(w))
                    .collect();
                if !out
                    .iter()
                    .any(|(d, a)| *d == operation.declaration && a.as_slice() == op_args.as_slice())
                {
                    out.push((operation.declaration, op_args));
                }
                for a in arguments.iter() {
                    stack.push(a);
                }
            }
            body_ir::ExprView::EffectHandle {
                computation,
                handlers,
                ..
            } => {
                let mut inner_effs: SmallVec<[(DeclId, SmallVec<[TermId; 4]>); 4]> =
                    SmallVec::new();
                collect_body_unhandled_effects(body, pool, computation, &mut inner_effs);
                let handled_decls: SmallVec<[DeclId; 4]> =
                    handlers.iter().map(|h| h.operation.declaration).collect();
                for (d, a) in inner_effs {
                    if !handled_decls.contains(&d)
                        && !out
                            .iter()
                            .any(|(od, oa)| *od == d && oa.as_slice() == a.as_slice())
                    {
                        out.push((d, a));
                    }
                }
                for h in handlers.iter() {
                    for arm in h.arms() {
                        stack.push(arm.guard);
                        stack.push(arm.body);
                    }
                }
            }
            body_ir::ExprView::Block { statements, result } => {
                for s in statements.iter() {
                    stack.push(s);
                }
                stack.push(result);
            }
            body_ir::ExprView::Let { value: init, .. }
            | body_ir::ExprView::AssignLocal { value: init, .. }
            | body_ir::ExprView::AssignPlace { value: init, .. }
            | body_ir::ExprView::Discard(init)
            | body_ir::ExprView::UnsafeScope(init)
            | body_ir::ExprView::Return(init)
            | body_ir::ExprView::EffectResume(init)
            | body_ir::ExprView::EffectRun {
                computation: init, ..
            }
            | body_ir::ExprView::AddressOf(init)
            | body_ir::ExprView::ReadPtr(init)
            | body_ir::ExprView::IntNeg(init)
            | body_ir::ExprView::FloatNeg(init)
            | body_ir::ExprView::Not(init)
            | body_ir::ExprView::UnaryConv { operand: init, .. }
            | body_ir::ExprView::DynCast { value: init, .. }
            | body_ir::ExprView::Field { value: init, .. }
            | body_ir::ExprView::AnonField { value: init, .. }
            | body_ir::ExprView::PtrField { pointer: init, .. }
            | body_ir::ExprView::PtrAnonField { pointer: init, .. } => {
                stack.push(init);
            }
            body_ir::ExprView::If {
                condition,
                then_branch,
                else_branch,
            } => {
                stack.push(condition);
                stack.push(then_branch);
                stack.push(else_branch);
            }
            body_ir::ExprView::Loop { body: b, .. } => {
                stack.push(b);
            }
            body_ir::ExprView::Match {
                value, arms_raw, ..
            } => {
                stack.push(value);
                for arm in body_ir::ExprView::match_arms(arms_raw) {
                    stack.push(arm.guard);
                    stack.push(arm.body);
                }
            }
            body_ir::ExprView::CallSimple { callee, arguments } => {
                stack.push(callee);
                for a in arguments.iter() {
                    stack.push(a);
                }
            }
            body_ir::ExprView::Call {
                callee,
                arguments,
                env_arguments,
                ..
            } => {
                stack.push(callee);
                for a in arguments.iter() {
                    stack.push(a.value);
                }
                for a in env_arguments.iter() {
                    stack.push(a);
                }
            }
            body_ir::ExprView::IntBinary { left, right, .. }
            | body_ir::ExprView::FloatBinary { left, right, .. }
            | body_ir::ExprView::ScalarEq(left, right)
            | body_ir::ExprView::ScalarLt(left, right)
            | body_ir::ExprView::ScalarLe(left, right)
            | body_ir::ExprView::ScalarGt(left, right)
            | body_ir::ExprView::ScalarGe(left, right)
            | body_ir::ExprView::And(left, right)
            | body_ir::ExprView::Or(left, right)
            | body_ir::ExprView::WritePtr {
                pointer: left,
                value: right,
            } => {
                stack.push(left);
                stack.push(right);
            }
            body_ir::ExprView::Tuple(items) | body_ir::ExprView::Array(items) => {
                for it in items.iter() {
                    stack.push(it);
                }
            }
            body_ir::ExprView::Record { fields, .. }
            | body_ir::ExprView::Variant { fields, .. } => {
                for f in fields.iter() {
                    stack.push(f);
                }
            }
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn elaborate_effect_handle_expr(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    comp_id: OwnedExprId,
    arms: &[OwnedPatternArm],
    expected: Option<TypeRef>,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    let range = UnitElab::to_range(span);
    let prev_handled_len = elab.handled_effect_ops.len();
    let mut has_async_arm = false;
    for arm in arms {
        let (op_decl_opt, _, _, arm_is_async) =
            resolve_effect_pat_op(exec, elab, file, arm.pat, &[]);
        if arm_is_async {
            has_async_arm = true;
        }
        if let Some(d) = op_decl_opt {
            if elab
                .pt
                .fcu
                .decls
                .meta(d)
                .is_some_and(|m| m.flags.contains(DeclFlags::IS_ASYNC_EFFECT))
            {
                has_async_arm = true;
            }
            elab.handled_effect_ops.push(d);
        }
    }
    let comp_res = elaborate_expr(exec, elab, file, comp_id, None);
    elab.handled_effect_ops.truncate(prev_handled_len);
    let (comp_e, comp_ty) = comp_res?;
    let (handled_res_ty, comp_effects): (TypeRef, SmallVec<[(DeclId, SmallVec<[TermId; 4]>); 4]>) =
        match elab.pool().view(comp_ty.core) {
            TermData::Computation { .. } => {
                let mut effs: SmallVec<[(DeclId, SmallVec<[TermId; 4]>); 4]> = SmallVec::new();
                let mut cur = comp_ty.core;
                for _ in 0..8 {
                    if let TermData::Computation { effects, result } = elab.pool().view(cur) {
                        for op in effects {
                            effs.push((op.decl, op.args.iter().copied().collect()));
                        }
                        cur = result;
                    } else {
                        break;
                    }
                }
                (TypeRef::new(cur, comp_ty.env), effs)
            }
            TermData::ErrorResult { .. } | TermData::DeferredErrorResult { .. } => {
                let diag = elab.emit_error(
                    span,
                    Some(2240),
                    "effect handler `# { ... }` cannot handle an error-qualified value; use `! { ... }` for error handling",
                );
                return Err(ElabError::Failed(diag));
            }
            _ => {
                // Handle direct `do { ... op()# ... }` or parenthesized computation blocks whose
                // value type is `T` while containing unhandled `EffectRequest`s in their body.
                let mut body_effs: SmallVec<[(DeclId, SmallVec<[TermId; 4]>); 4]> = SmallVec::new();
                collect_body_unhandled_effects(&elab.body, elab.pool(), comp_e, &mut body_effs);
                if !body_effs.is_empty() {
                    (comp_ty, body_effs)
                } else {
                    if !arms.is_empty()
                        && comp_ty.core != TermId::ANY_TYPE
                        && !matches!(
                            elab.pool().view(comp_ty.core),
                            TermData::Bound { .. } | TermData::Rigid { .. }
                        )
                    {
                        let got_str = elab.format_type_ref(comp_ty);
                        let diag = elab.emit_error(
                            span,
                            Some(2240),
                            format!(
                                "effect handler `# {{ ... }}` requires an effectful computation operand, found `{got_str}`"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                    (comp_ty, SmallVec::new())
                }
            }
        };

    // Group handler arms by effect operation declaration, preserving source order.
    struct HandlerGroup {
        op_decl: DeclId,
        op_args: SmallVec<[TermId; 4]>,
        op_param_tys: SmallVec<[TermId; 4]>,
        abi: body_ir::EffectAbi,
        is_inline: bool,
        sig_term: TermId,
        arms: SmallVec<[MatchArmRef; 4]>,
    }
    let mut groups: Vec<HandlerGroup> = Vec::new();
    let async_scope_id_loc = if has_async_arm {
        Some(elab.alloc_local(
            TypeRef::from_closed(TermId::USIZE),
            LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
            u32::MAX,
            OptSymId::NONE,
        ))
    } else {
        None
    };

    for arm in arms {
        let arm_range = UnitElab::to_range(file.pat(arm.pat).span);
        let (op_decl_opt, pat_targs, sub_pats, arm_is_async) =
            resolve_effect_pat_op(exec, elab, file, arm.pat, &comp_effects);
        let op_decl = match op_decl_opt.or_else(|| comp_effects.first().map(|(d, _)| *d)) {
            Some(d) => d,
            None => continue,
        };
        let op_args: SmallVec<[TermId; 4]> = if !pat_targs.is_empty() {
            pat_targs
        } else {
            comp_effects
                .iter()
                .find(|(d, _)| *d == op_decl)
                .map(|(_, args)| args.clone())
                .unwrap_or_default()
        };
        let op_sig = elab.pt.ensure_decl_sig(op_decl, exec)?;
        let (mut op_param_tys, op_ret_ty) =
            extract_effect_op_sig(elab.pool(), elab.tid(), op_sig.sig, &op_args);
        for pt_ty in &mut op_param_tys {
            *pt_ty = crate::sigs::normalize_assoc_field_type(exec, elab.pt, *pt_ty);
        }
        let inst_sig = if op_args.is_empty() {
            op_sig.sig
        } else {
            subst_term(elab.pool(), elab.tid(), op_sig.sig, 0, &op_args)
        };
        let op_abi = effect_op_abi(exec, elab, op_decl, inst_sig);
        let op_is_inline = effect_op_is_inline(exec, elab, op_decl);
        if op_abi == body_ir::EffectAbi::Async && !arm_is_async {
            let diag = elab.emit_error(
                file.pat(arm.pat).span,
                Some(2246),
                "async effect operation requires an `async` handler arm",
            );
            return Err(ElabError::Failed(diag));
        }
        if op_abi != body_ir::EffectAbi::Async && arm_is_async {
            let diag = elab.emit_error(
                file.pat(arm.pat).span,
                Some(2247),
                "`async` handler arm is only valid for an `async effect` operation",
            );
            return Err(ElabError::Failed(diag));
        }

        elab.locals.push_scope();
        let pat_id = if sub_pats.is_empty() {
            elab.body.pat_wild(arm_range)
        } else if sub_pats.len() == 1 {
            let pty = op_param_tys.first().copied().unwrap_or(TermId::ANY_TYPE);
            elaborate_pattern(
                exec,
                elab,
                file,
                sub_pats[0],
                TypeRef::from_closed(pty),
                false,
            )?
            .pat_id
        } else {
            let mut sub_ids = SmallVec::<[body_ir::PatId; 4]>::with_capacity(sub_pats.len());
            for (i, &sp) in sub_pats.iter().enumerate() {
                let pty = op_param_tys.get(i).copied().unwrap_or(TermId::ANY_TYPE);
                sub_ids.push(
                    elaborate_pattern(exec, elab, file, sp, TypeRef::from_closed(pty), false)?
                        .pat_id,
                );
            }
            elab.body.pat_tuple(&sub_ids, arm_range)
        };
        let guard_e = match arm.guard {
            Some(g) => {
                elaborate_expr(
                    exec,
                    elab,
                    file,
                    g,
                    Some(TypeRef::from_closed(TermId::BOOL)),
                )?
                .0
            }
            None => ExprId::NONE,
        };
        let (body_e, group_sig_term) = if op_abi == body_ir::EffectAbi::Async {
            let (thunk_e, thunk_ty, _) = match elaborate_as_async_thunk(
                exec,
                elab,
                file,
                arm.body,
                Some(op_ret_ty),
                arm_range,
            ) {
                Ok(v) => v,
                Err(e) => {
                    elab.locals.pop_scope();
                    return Err(e);
                }
            };
            let handle_ty = wrap_async_handle_ty(elab, op_ret_ty);
            let async_sig = wrap_async_sig_return(elab, inst_sig, handle_ty.core);
            let spawn_e = if let (Some(spawn_decl), Some(sid_loc)) = (
                elab.pt.fcu.protocols.async_spawn_task_fn,
                async_scope_id_loc,
            ) {
                let sid_e =
                    elab.body
                        .emit_local(sid_loc, TypeRef::from_closed(TermId::USIZE), arm_range);
                let prev_h = elab.handled_effect_ops.len();
                if let Some(ops_decl) = elab.pt.fcu.protocols.async_runtime_ops_effect {
                    elab.handled_effect_ops.push(ops_decl);
                }
                let call_res = finish_decl_call_full(
                    exec,
                    elab,
                    file,
                    spawn_decl,
                    vec![
                        (sid_e, TypeRef::from_closed(TermId::USIZE)),
                        (thunk_e, thunk_ty),
                    ],
                    &[],
                    &[],
                    &[],
                    &[],
                    &[],
                    Some(handle_ty),
                    None,
                    file.expr(arm.body).span,
                );
                elab.handled_effect_ops.truncate(prev_h);
                match call_res {
                    Ok((ce, _)) => ce,
                    Err(e) => {
                        elab.locals.pop_scope();
                        return Err(e);
                    }
                }
            } else {
                thunk_e
            };
            (spawn_e, async_sig)
        } else {
            let arm_expected = if op_abi == body_ir::EffectAbi::Capturing {
                handled_res_ty
            } else {
                op_ret_ty
            };
            elab.effects.push(crate::unit_elab::EffectFrame {
                op_decl,
                resume_input_ty: op_ret_ty,
                resume_output_ty: if op_abi == body_ir::EffectAbi::Capturing {
                    TypeRef::from_closed(TermId::NEVER)
                } else {
                    op_ret_ty
                },
                preserve_handler: op_abi == body_ir::EffectAbi::Capturing,
            });
            let body_res = elaborate_expr(exec, elab, file, arm.body, Some(arm_expected));
            elab.effects.pop();
            let (raw_body_e, body_ty) = match body_res {
                Ok(v) => v,
                Err(e) => {
                    elab.locals.pop_scope();
                    return Err(e);
                }
            };
            let (coerced_e, coerced_ty) = coerce_to_expected_wrapper(
                elab,
                raw_body_e,
                body_ty,
                Some(arm_expected),
                arm_range,
            );
            if coerced_ty.core != TermId::NEVER
                && (coerced_ty.core != TermId::VOID || arm_expected.core == TermId::VOID)
            {
                if let Err(e) =
                    unify_expected(elab, coerced_ty, arm_expected, file.expr(arm.body).span)
                {
                    elab.locals.pop_scope();
                    return Err(e);
                }
            }
            (coerced_e, inst_sig)
        };
        elab.locals.pop_scope();

        let arm_ref = MatchArmRef {
            pattern: pat_id,
            guard: guard_e,
            body: body_e,
        };
        if let Some(g) = groups
            .iter_mut()
            .find(|g| g.op_decl == op_decl && g.op_args == op_args)
        {
            g.arms.push(arm_ref);
        } else {
            let mut v = SmallVec::new();
            v.push(arm_ref);
            groups.push(HandlerGroup {
                op_decl,
                op_args,
                op_param_tys,
                abi: op_abi,
                is_inline: op_is_inline,
                sig_term: group_sig_term,
                arms: v,
            });
        }
    }

    // Per `docs/algebraic-effect-and-delimited-continuation/algebraic-effect.md` ("部分处理与转发"):
    // Any effect in `comp_effects` not exhaustively handled (including guarded arms, partial
    // argument patterns, or distinct generic instantiations) remains in the resulting computation's
    // effect row and must be authorized by an enclosing handler or outer effect row.
    let mut remaining_ops: SmallVec<[(DeclId, SmallVec<[TermId; 4]>); 4]> = SmallVec::new();
    let push_remaining = |rem: &mut SmallVec<[(DeclId, SmallVec<[TermId; 4]>); 4]>,
                          decl: DeclId,
                          args: &SmallVec<[TermId; 4]>| {
        if !rem.iter().any(|(d, a)| *d == decl && a == args) {
            rem.push((decl, args.clone()));
        }
    };
    for g in &groups {
        if !is_effect_handler_group_exhaustive(&elab.body, elab.pt.fcu, &g.op_param_tys, &g.arms) {
            push_remaining(&mut remaining_ops, g.op_decl, &g.op_args);
        }
    }
    let effect_args_match =
        |pool: &semantic_pool::SemanticPool, g_args: &[TermId], e_args: &[TermId]| -> bool {
            if g_args == e_args {
                return true;
            }
            if g_args.len() != e_args.len() {
                return false;
            }
            let is_sym = |t: TermId| {
                t == TermId::ANY_TYPE
                    || matches!(
                        pool.view(t),
                        TermData::Bound { .. }
                            | TermData::Rigid { .. }
                            | TermData::Hole { .. }
                            | TermData::AssociatedType { .. }
                            | TermData::FieldType { .. }
                            | TermData::ComptimeCall { .. }
                            | TermData::DomainMarker(_)
                    )
            };
            g_args
                .iter()
                .zip(e_args.iter())
                .all(|(&a, &b)| a == b || is_sym(a) || is_sym(b))
        };
    for (eff_decl, eff_args) in &comp_effects {
        let handled_exhaustively = groups.iter().any(|g| {
            g.op_decl == *eff_decl
                && effect_args_match(elab.pool(), &g.op_args, eff_args)
                && is_effect_handler_group_exhaustive(
                    &elab.body,
                    elab.pt.fcu,
                    &g.op_param_tys,
                    &g.arms,
                )
        });
        if !handled_exhaustively {
            push_remaining(&mut remaining_ops, *eff_decl, eff_args);
        }
    }
    if !remaining_ops.is_empty() {
        let uneliminated: SmallVec<[DeclId; 4]> = remaining_ops.iter().map(|(d, _)| *d).collect();
        check_effect_decls_allowed(elab, &uneliminated, span)?;
    }

    let handler_inputs: Vec<body_ir::EffectHandlerInput<'_>> = groups
        .iter()
        .map(|g| {
            let op_args_slice = if g.op_args.is_empty() {
                fcu::ExtraSlice::EMPTY
            } else {
                elab.pool().alloc_term_slice(elab.tid(), &g.op_args)
            };
            body_ir::EffectHandlerInput {
                operation: body_ir::EffectOp {
                    declaration: g.op_decl,
                    arguments: op_args_slice,
                },
                abi: g.abi,
                is_inline: g.is_inline,
                fallback: None,
                signature: TypeRef::from_closed(g.sig_term),
                arms: &g.arms,
            }
        })
        .collect();

    let base_res_ty = if handled_res_ty.core != TermId::ANY_TYPE {
        handled_res_ty
    } else {
        expected.unwrap_or(handled_res_ty)
    };
    let final_ty = if !remaining_ops.is_empty() {
        let rem_refs: SmallVec<[semantic_pool::EffectOpRef<'_>; 4]> = remaining_ops
            .iter()
            .map(|(decl, args)| semantic_pool::EffectOpRef { decl: *decl, args })
            .collect();
        let comp_core = elab.pool().intern_term(
            elab.tid(),
            &semantic_pool::TermKey::Computation {
                effects: &rem_refs,
                result: base_res_ty.core,
            },
        );
        TypeRef::new(comp_core, base_res_ty.env)
    } else {
        base_res_ty
    };
    let e = elab
        .body
        .emit_effect_handle(comp_e, &handler_inputs, &[], final_ty, range);
    if let (Some(sid_loc), Some(guard_decl)) = (
        async_scope_id_loc,
        elab.pt.fcu.protocols.async_scope_guard_type,
    ) && groups.iter().any(|g| g.abi == body_ir::EffectAbi::Async)
    {
        if let Some(ops_decl) = elab.pt.fcu.protocols.async_runtime_ops_effect {
            check_effect_decls_allowed(elab, &[ops_decl], span)?;
        }
        let guard_ty = TypeRef::from_closed(elab.pool().intern_term(
            elab.tid(),
            &TermKey::Nominal {
                decl: guard_decl,
                args: &[],
            },
        ));
        let guard_inf = elab.inf.frozen(guard_ty);
        let enter_sym = elab.intern_sym("enter");
        let id_sym = elab.intern_sym("id");
        let finish_sym = elab.intern_sym("finish");
        let enter_m = resolve_inherent_members(elab.pt, &elab.inf, guard_inf, enter_sym)
            .into_iter()
            .next();
        let id_m = resolve_inherent_members(elab.pt, &elab.inf, guard_inf, id_sym)
            .into_iter()
            .next();
        let finish_m = resolve_inherent_members(elab.pt, &elab.inf, guard_inf, finish_sym)
            .into_iter()
            .next();
        if let (Some(enter_decl), Some(id_decl), Some(finish_decl)) = (enter_m, id_m, finish_m) {
            let void_ty = TypeRef::from_closed(TermId::VOID);
            let prev_h = elab.handled_effect_ops.len();
            if let Some(ops_decl) = elab.pt.fcu.protocols.async_runtime_ops_effect {
                elab.handled_effect_ops.push(ops_decl);
            }
            let (enter_call, _) = finish_decl_call_full(
                exec,
                elab,
                file,
                enter_decl,
                vec![],
                &[],
                &[],
                &[],
                &[],
                &[],
                Some(guard_ty),
                None,
                span,
            )?;
            let guard_loc = elab.alloc_local(
                guard_ty,
                LocalSlotFlags::SYNTHETIC,
                u32::MAX,
                OptSymId::NONE,
            );
            let let_guard = elab.body.emit_let(guard_loc, enter_call, void_ty, range);

            let guard_val_for_id = elab.body.emit_local(guard_loc, guard_ty, range);
            let (adapted_g_id, adapted_g_id_ty) =
                adapt_method_receiver(exec, elab, id_decl, guard_val_for_id, guard_ty, range);
            let (id_call, _) = finish_decl_call_full(
                exec,
                elab,
                file,
                id_decl,
                vec![(adapted_g_id, adapted_g_id_ty)],
                &[],
                &[],
                &[],
                &[],
                &[],
                Some(TypeRef::from_closed(TermId::USIZE)),
                None,
                span,
            )?;
            let let_sid = elab.body.emit_let(sid_loc, id_call, void_ty, range);

            let res_loc = elab.alloc_local(
                final_ty,
                LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
                u32::MAX,
                OptSymId::NONE,
            );
            let let_res = elab.body.emit_let(res_loc, e, void_ty, range);

            let guard_val_for_fin = elab.body.emit_local(guard_loc, guard_ty, range);
            let (adapted_g_fin, adapted_g_fin_ty) =
                adapt_method_receiver(exec, elab, finish_decl, guard_val_for_fin, guard_ty, range);
            let (fin_call, _) = finish_decl_call_full(
                exec,
                elab,
                file,
                finish_decl,
                vec![(adapted_g_fin, adapted_g_fin_ty)],
                &[],
                &[],
                &[],
                &[],
                &[],
                Some(void_ty),
                None,
                span,
            )?;
            elab.handled_effect_ops.truncate(prev_h);
            let res_read = elab.body.emit_local(res_loc, final_ty, range);
            let blk = elab.body.emit_block(
                &[let_guard, let_sid, let_res, fin_call],
                res_read,
                final_ty,
                range,
            );
            return Ok((blk, final_ty));
        }
    }
    Ok((e, final_ty))
}

/// Elaborate Flurry error-handling (`value! { ErrArm => fallback_or_return }`):
/// - When `value` succeeds, returns its unwrapped success type (or remaining unhandled error row).
/// - Arms handle error variants and may either diverge (`return error ...`) or yield a fallback
///   value matching the result type; diverging arms NEVER degrade the expression's type to `Void`!
#[allow(clippy::too_many_arguments)]
fn elaborate_error_handle_expr(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    value_id: OwnedExprId,
    before: Option<&OwnedPatternArm>,
    arms: &[OwnedPatternArm],
    after: Option<&OwnedPatternArm>,
    expected: Option<TypeRef>,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    let range = UnitElab::to_range(span);
    let (scrut_e, scrut_ty) = elaborate_expr(exec, elab, file, value_id, None)?;

    // Determine unwrapped success type from `scrut_ty`.
    // `expr! { arms }` ALWAYS evaluates to the unwrapped success type `res_tr` (unhandled errors
    // propagate via early return into the enclosing function's error row; if the surrounding
    // context expects an `ErrorResult`, `coerce_to_expected_wrapper` wraps `res_tr` via
    // `ErrorConversion::Success`). Never assign `expected` (which may be an outer `ErrorResult`)
    // directly to `ok_loc` — doing so would misread the unwrapped payload bits as `{ tag, payload }`!
    let mut scrut_errors: SmallVec<[TermId; 4]> = SmallVec::new();
    let scrut_unwrapped = unwrap_computation(elab.pool(), scrut_ty);
    let scrut_is_comp = scrut_unwrapped.core != scrut_ty.core;
    let scrut_ty = match elab.pool().view(scrut_unwrapped.core) {
        TermData::ErrorResult { .. } | TermData::DeferredErrorResult { .. } => scrut_unwrapped,
        _ => scrut_ty,
    };
    let (default_err_pat_ty, ok_ty) = match elab.pool().view(scrut_ty.core) {
        TermData::DeferredErrorResult { result, .. } => {
            let res_tr = TypeRef::new(result, scrut_ty.env);
            let out_ty = if res_tr.core != TermId::ANY_TYPE {
                res_tr
            } else {
                match expected {
                    Some(exp)
                        if exp.core != TermId::ANY_TYPE
                            && !matches!(
                                elab.pool().view(exp.core),
                                TermData::ErrorResult { .. } | TermData::DeferredErrorResult { .. }
                            ) =>
                    {
                        exp
                    }
                    _ => res_tr,
                }
            };
            (TypeRef::from_closed(TermId::ANY_TYPE), out_ty)
        }
        TermData::ErrorResult { errors, result } => {
            scrut_errors.extend(errors.into_iter());
            let pat_ty = if scrut_errors.len() == 1 {
                TypeRef::from_closed(scrut_errors[0])
            } else {
                TypeRef::from_closed(TermId::ANY_TYPE)
            };
            let res_tr = TypeRef::new(result, scrut_ty.env);
            let out_ty = if res_tr.core != TermId::ANY_TYPE {
                res_tr
            } else {
                match expected {
                    Some(exp)
                        if exp.core != TermId::ANY_TYPE
                            && !matches!(
                                elab.pool().view(exp.core),
                                TermData::ErrorResult { .. } | TermData::DeferredErrorResult { .. }
                            ) =>
                    {
                        exp
                    }
                    _ => res_tr,
                }
            };
            (pat_ty, out_ty)
        }
        TermData::Computation { .. } if scrut_is_comp => {
            let diag = elab.emit_error(
                span,
                Some(2242),
                "error handler `! { ... }` requires an error-qualified operand, cannot handle algebraic effect computation",
            );
            return Err(ElabError::Failed(diag));
        }
        _ => (TypeRef::from_closed(TermId::ANY_TYPE), scrut_ty),
    };

    // If `scrut_ty` is NOT an ErrorResult (e.g., `DefaultAllocator` eliminated `AllocErr` so
    // `![] T` collapsed directly to `T`), pass the unwrapped value straight through with its
    // true type `scrut_ty` so enclosing `coerce_to_expected_wrapper` wraps it if needed!
    let is_error_scrutinee = matches!(
        elab.pool().view(scrut_ty.core),
        TermData::ErrorResult { .. } | TermData::DeferredErrorResult { .. }
    );
    if !is_error_scrutinee {
        return Ok((scrut_e, scrut_ty));
    }

    let push_propagate_arms =
        |elab: &mut UnitElab<'_, '_, '_>, target: &mut SmallVec<[MatchArmRef; 8]>| {
            if let Some(raw_ret) = elab.expected_return_ty {
                let ret_ty = unwrap_computation(elab.pool(), raw_ret);
                let ret_errors: SmallVec<[TermId; 4]> = match elab.pool().view(ret_ty.core) {
                    TermData::ErrorResult { errors, .. } => errors.into_iter().collect(),
                    _ => SmallVec::new(),
                };
                let mut sorted_scrut_errors: SmallVec<[TermId; 4]> =
                    scrut_errors.iter().copied().collect();
                sort_errors_canonical(elab.pt.fcu, &mut sorted_scrut_errors);
                for err_t in sorted_scrut_errors {
                    if ret_errors.contains(&err_t) {
                        let err_tr = TypeRef::from_closed(err_t);
                        let err_loc = elab.alloc_local(
                            err_tr,
                            LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
                            u32::MAX,
                            OptSymId::NONE,
                        );
                        let ew = elab.body.pat_wild(range);
                        let eb = elab.body.pat_binding(err_loc, ew, range);
                        let ep = elab
                            .body
                            .pat_error_result(OptTermId::some(err_t), eb, range);
                        let ev = elab.body.emit_local(err_loc, err_tr, range);
                        let wrapped = elab.body.emit_error_convert(
                            ErrorConversion::Failure,
                            ev,
                            ret_ty,
                            range,
                        );
                        let ret_e = elab.body.emit_return(
                            wrapped,
                            TypeRef::from_closed(TermId::NEVER),
                            range,
                        );
                        target.push(MatchArmRef {
                            pattern: ep,
                            guard: ExprId::NONE,
                            body: ret_e,
                        });
                    }
                }
            }
        };

    if before.is_some() || after.is_some() {
        let void_ty = TypeRef::from_closed(TermId::VOID);
        let scrut_loc = elab.alloc_local(
            scrut_ty,
            LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
            u32::MAX,
            OptSymId::NONE,
        );
        let let_scrut = elab.body.emit_let(scrut_loc, scrut_e, void_ty, range);

        // Arm 0: Success pass-through (`ok_val! => ok_val`) skips both `before` and `after`.
        let ok_loc = elab.alloc_local(
            ok_ty,
            LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
            u32::MAX,
            OptSymId::NONE,
        );
        let ok_wild = elab.body.pat_wild(range);
        let ok_bind = elab.body.pat_binding(ok_loc, ok_wild, range);
        let ok_pat = elab.body.pat_error_result(OptTermId::NONE, ok_bind, range);
        let ok_body = elab.body.emit_local(ok_loc, ok_ty, range);

        // Error path: optional `before` catch -> ordinary `arms` -> optional `after` catch.
        let mut err_stmts: SmallVec<[ExprId; 4]> = SmallVec::new();
        if let Some(pre) = before {
            elab.locals.push_scope();
            let pre_pat = elaborate_pattern(exec, elab, file, pre.pat, scrut_ty, false)?;
            let pre_guard = match pre.guard {
                Some(g) => {
                    elaborate_expr(
                        exec,
                        elab,
                        file,
                        g,
                        Some(TypeRef::from_closed(TermId::BOOL)),
                    )?
                    .0
                }
                None => ExprId::NONE,
            };
            let (pre_body_e, pre_body_ty) = elaborate_expr(exec, elab, file, pre.body, None)?;
            elab.locals.pop_scope();
            let pre_arm_body =
                if pre_body_ty.core == TermId::NEVER || pre_body_ty.core == TermId::VOID {
                    pre_body_e
                } else {
                    let u = elab.body.emit_unit(void_ty, range);
                    elab.body.emit_block(&[pre_body_e], u, void_ty, range)
                };
            let skip_pat = elab.body.pat_wild(range);
            let skip_body = elab.body.emit_unit(void_ty, range);
            let pre_scrut = elab.body.emit_local(scrut_loc, scrut_ty, range);
            let pre_match = elab.body.emit_match(
                pre_scrut,
                body_ir::MatchPlanIdx::NONE,
                &[
                    MatchArmRef {
                        pattern: pre_pat.pat_id,
                        guard: pre_guard,
                        body: pre_arm_body,
                    },
                    MatchArmRef {
                        pattern: skip_pat,
                        guard: ExprId::NONE,
                        body: skip_body,
                    },
                ],
                void_ty,
                range,
            );
            err_stmts.push(pre_match);
        }

        let err_tail = if let Some(post) = after {
            if !arms.is_empty() {
                let mut mid_arms = SmallVec::<[MatchArmRef; 8]>::with_capacity(arms.len() + 1);
                for arm in arms {
                    let arm_err_ty =
                        resolve_error_arm_type(exec, elab, file, arm.pat, &scrut_errors)
                            .map(TypeRef::from_closed)
                            .unwrap_or(default_err_pat_ty);
                    elab.locals.push_scope();
                    let el_pat = elaborate_pattern(exec, elab, file, arm.pat, arm_err_ty, false)?;
                    let guard_e = match arm.guard {
                        Some(g) => {
                            elaborate_expr(
                                exec,
                                elab,
                                file,
                                g,
                                Some(TypeRef::from_closed(TermId::BOOL)),
                            )?
                            .0
                        }
                        None => ExprId::NONE,
                    };
                    let (raw_body_e, raw_body_ty) =
                        elaborate_expr(exec, elab, file, arm.body, None)?;
                    elab.locals.pop_scope();
                    let arm_body =
                        if raw_body_ty.core == TermId::NEVER || raw_body_ty.core == TermId::VOID {
                            raw_body_e
                        } else {
                            let u = elab.body.emit_unit(void_ty, range);
                            elab.body.emit_block(&[raw_body_e], u, void_ty, range)
                        };
                    let wrapped_pat = match &file.pat(arm.pat).kind {
                        OwnedPatternKind::ErrorErr { .. } | OwnedPatternKind::ErrorOk(_) => {
                            el_pat.pat_id
                        }
                        _ => elab.body.pat_error_result(
                            OptTermId::some(arm_err_ty.core),
                            el_pat.pat_id,
                            range,
                        ),
                    };
                    mid_arms.push(MatchArmRef {
                        pattern: wrapped_pat,
                        guard: guard_e,
                        body: arm_body,
                    });
                }
                let fallthrough_pat = elab.body.pat_wild(range);
                let fallthrough_body = elab.body.emit_unit(void_ty, range);
                mid_arms.push(MatchArmRef {
                    pattern: fallthrough_pat,
                    guard: ExprId::NONE,
                    body: fallthrough_body,
                });
                let mid_scrut = elab.body.emit_local(scrut_loc, scrut_ty, range);
                let mid_match = elab.body.emit_match(
                    mid_scrut,
                    body_ir::MatchPlanIdx::NONE,
                    &mid_arms,
                    void_ty,
                    range,
                );
                err_stmts.push(mid_match);
            }

            elab.locals.push_scope();
            let post_pat = elaborate_pattern(exec, elab, file, post.pat, scrut_ty, false)?;
            let post_guard = match post.guard {
                Some(g) => {
                    elaborate_expr(
                        exec,
                        elab,
                        file,
                        g,
                        Some(TypeRef::from_closed(TermId::BOOL)),
                    )?
                    .0
                }
                None => ExprId::NONE,
            };
            let (raw_post_e, raw_post_ty) =
                elaborate_expr(exec, elab, file, post.body, Some(ok_ty))?;
            elab.locals.pop_scope();
            let (post_body_e, _) =
                coerce_to_expected_wrapper(elab, raw_post_e, raw_post_ty, Some(ok_ty), range);
            let mut post_arms = SmallVec::<[MatchArmRef; 8]>::with_capacity(1 + scrut_errors.len());
            post_arms.push(MatchArmRef {
                pattern: post_pat.pat_id,
                guard: post_guard,
                body: post_body_e,
            });
            push_propagate_arms(elab, &mut post_arms);
            let post_scrut = elab.body.emit_local(scrut_loc, scrut_ty, range);
            elab.body.emit_match(
                post_scrut,
                body_ir::MatchPlanIdx::NONE,
                &post_arms,
                ok_ty,
                range,
            )
        } else {
            let mut ord_arms =
                SmallVec::<[MatchArmRef; 8]>::with_capacity(arms.len() + scrut_errors.len());
            for arm in arms {
                let arm_err_ty = resolve_error_arm_type(exec, elab, file, arm.pat, &scrut_errors)
                    .map(TypeRef::from_closed)
                    .unwrap_or(default_err_pat_ty);
                elab.locals.push_scope();
                let el_pat = elaborate_pattern(exec, elab, file, arm.pat, arm_err_ty, false)?;
                let guard_e = match arm.guard {
                    Some(g) => {
                        elaborate_expr(
                            exec,
                            elab,
                            file,
                            g,
                            Some(TypeRef::from_closed(TermId::BOOL)),
                        )?
                        .0
                    }
                    None => ExprId::NONE,
                };
                let (raw_body_e, raw_body_ty) =
                    elaborate_expr(exec, elab, file, arm.body, Some(ok_ty))?;
                elab.locals.pop_scope();
                let (body_e, _) =
                    coerce_to_expected_wrapper(elab, raw_body_e, raw_body_ty, Some(ok_ty), range);
                let wrapped_pat = match &file.pat(arm.pat).kind {
                    OwnedPatternKind::ErrorErr { .. } | OwnedPatternKind::ErrorOk(_) => {
                        el_pat.pat_id
                    }
                    _ => elab.body.pat_error_result(
                        OptTermId::some(arm_err_ty.core),
                        el_pat.pat_id,
                        range,
                    ),
                };
                ord_arms.push(MatchArmRef {
                    pattern: wrapped_pat,
                    guard: guard_e,
                    body: body_e,
                });
            }
            push_propagate_arms(elab, &mut ord_arms);
            let ord_scrut = elab.body.emit_local(scrut_loc, scrut_ty, range);
            elab.body.emit_match(
                ord_scrut,
                body_ir::MatchPlanIdx::NONE,
                &ord_arms,
                ok_ty,
                range,
            )
        };

        let err_path_body = if err_stmts.is_empty() {
            err_tail
        } else {
            elab.body.emit_block(&err_stmts, err_tail, ok_ty, range)
        };
        let err_wild = elab.body.pat_wild(range);
        let outer_scrut = elab.body.emit_local(scrut_loc, scrut_ty, range);
        let outer_match = elab.body.emit_match(
            outer_scrut,
            body_ir::MatchPlanIdx::NONE,
            &[
                MatchArmRef {
                    pattern: ok_pat,
                    guard: ExprId::NONE,
                    body: ok_body,
                },
                MatchArmRef {
                    pattern: err_wild,
                    guard: ExprId::NONE,
                    body: err_path_body,
                },
            ],
            ok_ty,
            range,
        );
        return Ok((
            elab.body
                .emit_block(&[let_scrut], outer_match, ok_ty, range),
            ok_ty,
        ));
    }

    let mut ir_arms =
        SmallVec::<[MatchArmRef; 8]>::with_capacity(arms.len() + 1 + scrut_errors.len());
    let mut pa_arms = Vec::with_capacity(arms.len() + 1);

    // Arm 0: Success pass-through (`ok_val! => ok_val`)!
    let ok_loc = elab.alloc_local(
        ok_ty,
        LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
        u32::MAX,
        OptSymId::NONE,
    );
    let ok_wild = elab.body.pat_wild(range);
    let ok_bind = elab.body.pat_binding(ok_loc, ok_wild, range);
    let ok_pat = elab.body.pat_error_result(OptTermId::NONE, ok_bind, range);
    let ok_body = elab.body.emit_local(ok_loc, ok_ty, range);
    ir_arms.push(MatchArmRef {
        pattern: ok_pat,
        guard: ExprId::NONE,
        body: ok_body,
    });

    // Per `docs/algebraic-effect-and-delimited-continuation/error-handling.md`, handler arms
    // may produce new `error E` values (independent output error row). Detect arms that may
    // construct an error so they are elaborated against an error-compatible expected type
    // rather than rejected against the unwrapped non-error `ok_ty`.
    fn expr_may_produce_error(file: &OwnedFileHir, expr_id: OwnedExprId, depth: u8) -> bool {
        if depth > 6 {
            return false;
        }
        match &file.expr(expr_id).kind {
            OwnedExprKind::ErrorNew(_) => true,
            OwnedExprKind::Block(b) | OwnedExprKind::UnsafeBlock(b) => b
                .expr
                .is_some_and(|t| expr_may_produce_error(file, t, depth + 1)),
            OwnedExprKind::If(_, tb, eb) => {
                tb.expr
                    .is_some_and(|t| expr_may_produce_error(file, t, depth + 1))
                    || eb.is_some_and(|e| expr_may_produce_error(file, e, depth + 1))
            }
            OwnedExprKind::Match(_, arms) => arms
                .iter()
                .any(|a| expr_may_produce_error(file, a.body, depth + 1)),
            _ => false,
        }
    }

    let expected_err_tr: Option<TypeRef> = expected.and_then(|exp| {
        let u = unwrap_computation(elab.pool(), exp);
        if matches!(
            elab.pool().view(u.core),
            TermData::ErrorResult { .. } | TermData::DeferredErrorResult { .. }
        ) {
            Some(u)
        } else {
            None
        }
    });

    let mut raw_user_arms: SmallVec<[(body_ir::PatId, ExprId, ExprId, TypeRef); 8]> =
        SmallVec::with_capacity(arms.len());
    let mut produced_err_types: SmallVec<[TermId; 4]> = SmallVec::new();
    let mut any_arm_produced_error = false;

    for (idx, arm) in arms.iter().enumerate() {
        // Resolve the concrete error type targeted by this arm when the scrutinee has a multi-error row
        // (e.g. `AllocErr.OutOfMemory` inside `![SerializeErr, AllocErr] void` -> `AllocErr`).
        let arm_err_ty = resolve_error_arm_type(exec, elab, file, arm.pat, &scrut_errors)
            .map(TypeRef::from_closed)
            .unwrap_or(default_err_pat_ty);
        elab.locals.push_scope();
        let el_pat = elaborate_pattern(exec, elab, file, arm.pat, arm_err_ty, false)?;
        let guard_e = match arm.guard {
            Some(g) => {
                elaborate_expr(
                    exec,
                    elab,
                    file,
                    g,
                    Some(TypeRef::from_closed(TermId::BOOL)),
                )?
                .0
            }
            None => ExprId::NONE,
        };
        let arm_expected = if expr_may_produce_error(file, arm.body, 0) {
            expected_err_tr
        } else {
            Some(ok_ty)
        };
        let (raw_body_e, raw_body_ty) = elaborate_expr(exec, elab, file, arm.body, arm_expected)?;
        elab.locals.pop_scope();
        let raw_unwrapped = unwrap_computation(elab.pool(), raw_body_ty);
        match elab.pool().view(raw_unwrapped.core) {
            TermData::ErrorResult { errors, .. } => {
                any_arm_produced_error = true;
                for et in errors {
                    if !produced_err_types.contains(&et) {
                        produced_err_types.push(et);
                    }
                }
            }
            TermData::DeferredErrorResult { .. } => {
                any_arm_produced_error = true;
            }
            _ => {}
        }

        // Wrap error-arm pattern in `PatView::ErrorResult { label: Some(arm_err_ty), inner }` if not already!
        let wrapped_pat = match &file.pat(arm.pat).kind {
            OwnedPatternKind::ErrorErr { .. } | OwnedPatternKind::ErrorOk(_) => el_pat.pat_id,
            _ => elab
                .body
                .pat_error_result(OptTermId::some(arm_err_ty.core), el_pat.pat_id, range),
        };
        raw_user_arms.push((wrapped_pat, guard_e, raw_body_e, raw_body_ty));
        if let Ok(pa_arm) = PaMatchArm::new(idx, el_pat.pa_pat, arm.guard.is_some()) {
            pa_arms.push(pa_arm);
        }
    }

    let result_ty = if any_arm_produced_error {
        if let Some(exp_err) = expected_err_tr {
            exp_err
        } else if !produced_err_types.is_empty() {
            let merged_core = elab.pool().intern_term(
                elab.tid(),
                &TermKey::ErrorResult {
                    errors: &produced_err_types,
                    result: ok_ty.core,
                },
            );
            TypeRef::new(merged_core, ok_ty.env)
        } else {
            ok_ty
        }
    } else {
        ok_ty
    };

    if result_ty != ok_ty {
        let (wrapped_ok_body, _) =
            coerce_to_expected_wrapper(elab, ir_arms[0].body, ok_ty, Some(result_ty), range);
        ir_arms[0].body = wrapped_ok_body;
    }

    for (wrapped_pat, guard_e, raw_body_e, raw_body_ty) in raw_user_arms {
        let (body_e, _body_ty) =
            coerce_to_expected_wrapper(elab, raw_body_e, raw_body_ty, Some(result_ty), range);
        ir_arms.push(MatchArmRef {
            pattern: wrapped_pat,
            guard: guard_e,
            body: body_e,
        });
    }

    validate_error_handle_arms(exec, elab, file, &scrut_errors, &ir_arms[1..], arms, span)?;

    // Partial error handler (`expr! { ... }`): append propagation arms for any error types in
    // `scrut_errors` that belong to the enclosing function's return error row so unhandled errors
    // propagate cleanly rather than trapping.
    push_propagate_arms(elab, &mut ir_arms);

    // Error-handling (`catch`, `expr! { arms }`) is a partial handler: any unhandled error
    // variants propagate into the surrounding error row, so skip exhaustiveness E2301 without
    // injecting a synthetic wildcard arm (preserving real reachability diagnostics on user arms).
    // Note: `ir_arms` prepends synthetic Arm 0 (`ErrorOk` pass-through), so pass `MatchPlanIdx::NONE`
    // to `emit_match` so evaluators dispatch `ir_arms` directly in exact arm order.
    let _ = crate::patterns::compile_match_plan_opts(
        exec,
        elab,
        default_err_pat_ty,
        pa_arms,
        arms,
        span,
        false,
    );
    let e = elab.body.emit_match(
        scrut_e,
        body_ir::MatchPlanIdx::NONE,
        &ir_arms,
        result_ty,
        range,
    );
    Ok((e, result_ty))
}

fn validate_error_handle_arms(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    scrut_errors: &[TermId],
    user_ir_arms: &[MatchArmRef],
    arms: &[OwnedPatternArm],
    span: SourceSpan,
) -> ElabResult<()> {
    if elab.undo.in_speculative_probe()
        || elab.in_symbolic_inline_fallback
        || scrut_errors.is_empty()
    {
        return Ok(());
    }
    let is_sym_err = |pool: &semantic_pool::SemanticPool, e: TermId| -> bool {
        e == TermId::ANY_TYPE
            || matches!(
                pool.view(e),
                TermData::Rigid { .. }
                    | TermData::Bound { .. }
                    | TermData::NormalForm { .. }
                    | TermData::AssociatedType { .. }
                    | TermData::FieldType { .. }
                    | TermData::ComptimeCall { .. }
            )
    };
    let scrut_has_sym = scrut_errors.iter().any(|&e| is_sym_err(elab.pool(), e));

    let matches_scrut_decl = |pool: &semantic_pool::SemanticPool, decl: DeclId| -> bool {
        scrut_errors
            .iter()
            .any(|&se| matches!(pool.view(se), TermData::Nominal { decl: sd, .. } if sd == decl))
    };

    fn collect_pat_variant_decls(
        body: &BodyIrBuilder,
        pat: body_ir::PatId,
        out: &mut SmallVec<[DeclId; 4]>,
    ) {
        match body.pat_view(pat) {
            body_ir::PatView::ErrorResult { inner, .. }
            | body_ir::PatView::Binding { inner, .. }
            | body_ir::PatView::Observe { inner, .. }
            | body_ir::PatView::Guard { pattern: inner, .. }
            | body_ir::PatView::Remap { pattern: inner, .. } => {
                collect_pat_variant_decls(body, inner, out);
            }
            body_ir::PatView::Or(alts) => {
                let ids: SmallVec<[body_ir::PatId; 4]> = alts.iter().collect();
                for a in ids {
                    collect_pat_variant_decls(body, a, out);
                }
            }
            body_ir::PatView::VariantUnit { declaration, .. }
            | body_ir::PatView::Variant { declaration, .. }
            | body_ir::PatView::Record { declaration, .. } => {
                out.push(declaration);
            }
            _ => {}
        }
    }

    // 1. Verify every arm's explicit error type is actually present in `scrut_errors`.
    if !scrut_has_sym {
        for (i, ir_arm) in user_ir_arms.iter().enumerate() {
            let mut decls = SmallVec::<[DeclId; 4]>::new();
            collect_pat_variant_decls(&elab.body, ir_arm.pattern, &mut decls);
            let arm_span = arms.get(i).map(|a| file.pat(a.pat).span).unwrap_or(span);
            for d in decls {
                if !matches_scrut_decl(elab.pool(), d) {
                    let t = elab
                        .pool()
                        .intern_term(elab.tid(), &TermKey::Nominal { decl: d, args: &[] });
                    let et_s = elab.format_type_ref(TypeRef::from_closed(t));
                    let diag = elab.emit_error(
                        arm_span,
                        Some(2243),
                        format!(
                            "error handler arm matches `{et_s}`, which is not in the expression's error row"
                        ),
                    );
                    return Err(ElabError::Failed(diag));
                }
            }
            if let Some(arm) = arms.get(i) {
                fn collect_hir_pat_explicit_decls(
                    exec: &FcuElabExecutor,
                    elab: &mut UnitElab<'_, '_, '_>,
                    file: &OwnedFileHir,
                    pat_id: OwnedPatId,
                    out: &mut SmallVec<[TermId; 4]>,
                ) {
                    match &file.pat(pat_id).kind {
                        OwnedPatternKind::ErrorErr(inner)
                        | OwnedPatternKind::Binding {
                            sub: Some(inner), ..
                        } => collect_hir_pat_explicit_decls(exec, elab, file, *inner, out),
                        OwnedPatternKind::Or(alts) => {
                            for &a in alts {
                                collect_hir_pat_explicit_decls(exec, elab, file, a, out);
                            }
                        }
                        OwnedPatternKind::AppTuple(head, _)
                        | OwnedPatternKind::AppStruct(head, _)
                        | OwnedPatternKind::Struct { head, .. } => {
                            collect_hir_pat_explicit_decls(exec, elab, file, *head, out);
                        }
                        OwnedPatternKind::Typed(_, ty_expr) => {
                            let scope = current_type_scope(elab);
                            if let Ok(t) = eval_type_expr(exec, elab.pt, file, *ty_expr, &scope)
                                && t != TermId::ANY_TYPE
                            {
                                out.push(t);
                            }
                        }
                        OwnedPatternKind::Projection(base, _) => {
                            let decl_opt = match &file.pat(*base).kind {
                                OwnedPatternKind::Const(e) => {
                                    resolve_expr_to_decl(elab.pt, file, *e)
                                }
                                OwnedPatternKind::Binding { name, .. } => {
                                    let sym = elab.intern_sym(name);
                                    let (m_id, p_id) = elab
                                        .pt
                                        .fcu
                                        .decls
                                        .meta(elab.body.header.decl)
                                        .map(|m| (m.module, m.pkg))
                                        .unwrap_or((fcu::ModuleId(0), fcu::PackageId(0)));
                                    lookup_module_or_prelude_export(elab.pt, m_id, p_id, sym)
                                }
                                _ => None,
                            };
                            if let Some(d) = decl_opt
                                && elab.pt.fcu.decls.meta(d).is_some_and(|m| {
                                    matches!(
                                        m.kind,
                                        DeclKind::Enum | DeclKind::Struct | DeclKind::Newtype
                                    )
                                })
                            {
                                out.push(elab.pool().intern_term(
                                    elab.tid(),
                                    &TermKey::Nominal { decl: d, args: &[] },
                                ));
                            }
                        }
                        OwnedPatternKind::Const(e) => {
                            if let OwnedExprKind::Projection(base_e, _) = &file.expr(*e).kind {
                                if let Some(d) = resolve_expr_to_decl(elab.pt, file, *base_e)
                                    && elab.pt.fcu.decls.meta(d).is_some_and(|m| {
                                        matches!(
                                            m.kind,
                                            DeclKind::Enum | DeclKind::Struct | DeclKind::Newtype
                                        )
                                    })
                                {
                                    out.push(elab.pool().intern_term(
                                        elab.tid(),
                                        &TermKey::Nominal { decl: d, args: &[] },
                                    ));
                                }
                            } else if let OwnedExprKind::Path { segments, .. } = &file.expr(*e).kind
                                && segments.len() >= 2
                            {
                                let parent_seg = &segments[segments.len() - 2];
                                let sym = elab.intern_sym(&parent_seg.name);
                                let (m_id, p_id) = elab
                                    .pt
                                    .fcu
                                    .decls
                                    .meta(elab.body.header.decl)
                                    .map(|m| (m.module, m.pkg))
                                    .unwrap_or((fcu::ModuleId(0), fcu::PackageId(0)));
                                let decl_opt =
                                    lookup_module_or_prelude_export(elab.pt, m_id, p_id, sym);
                                if let Some(d) = decl_opt
                                    && elab.pt.fcu.decls.meta(d).is_some_and(|m| {
                                        matches!(
                                            m.kind,
                                            DeclKind::Enum | DeclKind::Struct | DeclKind::Newtype
                                        )
                                    })
                                {
                                    out.push(elab.pool().intern_term(
                                        elab.tid(),
                                        &TermKey::Nominal { decl: d, args: &[] },
                                    ));
                                }
                            }
                        }
                        _ => {}
                    }
                }
                let mut explicit_tys = SmallVec::<[TermId; 4]>::new();
                collect_hir_pat_explicit_decls(exec, elab, file, arm.pat, &mut explicit_tys);
                for t in explicit_tys {
                    if !is_sym_err(elab.pool(), t)
                        && !scrut_errors.iter().any(|&se| {
                            se == t
                                || matches!(
                                    (elab.pool().view(se), elab.pool().view(t)),
                                    (
                                        TermData::Nominal { decl: d1, .. },
                                        TermData::Nominal {
                                            decl: d2,
                                            args: t_args
                                        }
                                    ) if d1 == d2 && t_args.is_empty()
                                )
                        })
                    {
                        let et_s = elab.format_type_ref(TypeRef::from_closed(t));
                        let diag = elab.emit_error(
                            arm_span,
                            Some(2243),
                            format!(
                                "error handler arm matches `{et_s}`, which is not in the expression's error row"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
            }
        }
    }

    // 2. Collect ALL error types allowed to propagate into the enclosing return type,
    //    unwrapping nested `ErrorResult` / `DeferredErrorResult` layers (e.g.
    //    `!IoErr !DecideAllocErr(allocator) T`).
    let Some(raw_ret) = elab.expected_return_ty else {
        return Ok(());
    };
    let enc_ret = unwrap_computation(elab.pool(), raw_ret);
    let mut ret_errors: SmallVec<[TermId; 4]> = SmallVec::new();
    let mut ret_has_sym = false;
    let mut cur = enc_ret.core;
    for _ in 0..8 {
        if is_sym_err(elab.pool(), cur) {
            ret_has_sym = true;
            break;
        }
        match elab.pool().view(cur) {
            TermData::DeferredErrorResult { .. } => {
                ret_has_sym = true;
                break;
            }
            TermData::ErrorResult { errors, result } => {
                for e in errors {
                    if is_sym_err(elab.pool(), e) {
                        ret_has_sym = true;
                    } else {
                        ret_errors.push(e);
                    }
                }
                cur = result;
            }
            _ => break,
        }
    }
    if ret_has_sym {
        return Ok(());
    }

    fn record_pat_coverage(
        body: &BodyIrBuilder,
        pool: &semantic_pool::SemanticPool,
        pat: body_ir::PatId,
        target_err: TermId,
        target_decl: Option<DeclId>,
        variant_syms: &[fcu::SymId],
        covers_all: &mut bool,
        matched_variants: &mut SmallVec<[u32; 8]>,
    ) {
        match body.pat_view(pat) {
            body_ir::PatView::ErrorResult { label, inner } => {
                let label_matches = if label.is_none() {
                    false
                } else {
                    let lbl = TermId(label.0);
                    lbl == TermId::ANY_TYPE
                        || lbl == target_err
                        || matches!(
                            (pool.view(lbl), target_decl),
                            (
                                TermData::Nominal {
                                    decl: ld,
                                    args: l_args
                                },
                                Some(td)
                            ) if ld == td && l_args.is_empty()
                        )
                };
                if label_matches {
                    record_pat_coverage(
                        body,
                        pool,
                        inner,
                        target_err,
                        target_decl,
                        variant_syms,
                        covers_all,
                        matched_variants,
                    );
                }
            }
            body_ir::PatView::Wild => {
                *covers_all = true;
            }
            body_ir::PatView::Binding { inner, .. }
            | body_ir::PatView::Observe { inner, .. }
            | body_ir::PatView::Remap { pattern: inner, .. } => {
                record_pat_coverage(
                    body,
                    pool,
                    inner,
                    target_err,
                    target_decl,
                    variant_syms,
                    covers_all,
                    matched_variants,
                );
            }
            body_ir::PatView::Or(alts) => {
                let ids: SmallVec<[body_ir::PatId; 4]> = alts.iter().collect();
                for a in ids {
                    record_pat_coverage(
                        body,
                        pool,
                        a,
                        target_err,
                        target_decl,
                        variant_syms,
                        covers_all,
                        matched_variants,
                    );
                }
            }
            body_ir::PatView::VariantUnit { declaration, index }
            | body_ir::PatView::Variant {
                declaration, index, ..
            } => {
                if target_decl == Some(declaration) && !matched_variants.contains(&index) {
                    matched_variants.push(index);
                }
            }
            body_ir::PatView::LitTerm(t) => {
                if let TermData::ValSymbol(sym) = pool.view(t)
                    && let Some(idx) = variant_syms.iter().position(|&s| s == sym)
                {
                    let u = idx as u32;
                    if !matched_variants.contains(&u) {
                        matched_variants.push(u);
                    }
                }
            }
            body_ir::PatView::Record { declaration, .. } => {
                if target_decl == Some(declaration) {
                    *covers_all = true;
                }
            }
            _ => {}
        }
    }

    for &err_t in scrut_errors {
        if is_sym_err(elab.pool(), err_t) || ret_errors.contains(&err_t) {
            continue;
        }
        let target_decl = match elab.pool().view(err_t) {
            TermData::Nominal { decl, .. } => Some(decl),
            _ => None,
        };
        let variant_syms: SmallVec<[fcu::SymId; 8]> = if let Some(decl) = target_decl
            && elab
                .pt
                .fcu
                .decls
                .meta(decl)
                .is_some_and(|m| m.kind == DeclKind::Enum)
            && let Ok(nb) = elab.pt.ensure_nominal_header(decl, exec)
        {
            decode_nominal_variants(elab.pool(), nb.variants)
                .into_iter()
                .map(|v| v.name)
                .collect()
        } else {
            SmallVec::new()
        };
        let mut covers_all = false;
        let mut matched_variants = SmallVec::<[u32; 8]>::new();
        for ir_arm in user_ir_arms {
            if !ir_arm.guard.is_none() {
                continue;
            }
            record_pat_coverage(
                &elab.body,
                elab.pool(),
                ir_arm.pattern,
                err_t,
                target_decl,
                &variant_syms,
                &mut covers_all,
                &mut matched_variants,
            );
        }
        if covers_all {
            continue;
        }
        if let Some(decl) = target_decl
            && elab
                .pt
                .fcu
                .decls
                .meta(decl)
                .is_some_and(|m| m.kind == DeclKind::Enum)
            && let Ok(nb) = elab.pt.ensure_nominal_header(decl, exec)
        {
            let variants = decode_nominal_variants(elab.pool(), nb.variants);
            if !variants.is_empty() {
                let missing_idx =
                    (0..variants.len() as u32).find(|idx| !matched_variants.contains(idx));
                let Some(mi) = missing_idx else {
                    continue;
                };
                let vname = elab.pool().sym_str(variants[mi as usize].name).to_owned();
                let err_s = elab.format_type_ref(TypeRef::from_closed(err_t));
                let ret_s = elab.format_type_ref(enc_ret);
                let diag = elab.emit_error(
                    span,
                    Some(2244),
                    format!(
                        "non-exhaustive error handler: unhandled `{err_s}.{vname}` cannot propagate into `{ret_s}`"
                    ),
                );
                return Err(ElabError::Failed(diag));
            }
        }
        let err_s = elab.format_type_ref(TypeRef::from_closed(err_t));
        let ret_s = elab.format_type_ref(enc_ret);
        let diag = elab.emit_error(
            span,
            Some(2244),
            format!(
                "non-exhaustive error handler: unhandled error `{err_s}` cannot propagate into `{ret_s}`"
            ),
        );
        return Err(ElabError::Failed(diag));
    }
    Ok(())
}

/// Sort an `ErrorResult` error list in canonical `DeclId`-independent order so synthesized
/// error-propagation match arms and locals are 100% deterministic across cold source builds
/// and warm `.flimg`-mounted incremental builds.
fn sort_errors_canonical(fcu: &fcu::Fcu, errors: &mut SmallVec<[TermId; 4]>) {
    if errors.len() <= 1 {
        return;
    }
    errors.sort_by_cached_key(|&t| canonical_term_order_key(fcu, t, 0));
}

fn canonical_term_order_key(fcu: &fcu::Fcu, term: TermId, depth: u32) -> String {
    if depth > 8 {
        return String::new();
    }
    match fcu.pool.view(term) {
        TermData::Nominal { decl, args } => {
            let mut s = fcu
                .cold_meta
                .decl_path(decl)
                .unwrap_or_else(|| format!("decl#{}", decl.0));
            if !args.is_empty() {
                s.push('<');
                for (i, a) in args.into_iter().enumerate() {
                    if i > 0 {
                        s.push(',');
                    }
                    s.push_str(&canonical_term_order_key(fcu, a, depth + 1));
                }
                s.push('>');
            }
            s
        }
        TermData::NormalForm { head, args, .. } => {
            let mut s = fcu
                .cold_meta
                .decl_path(head)
                .unwrap_or_else(|| format!("nf#{}", head.0));
            if !args.is_empty() {
                s.push('<');
                for (i, a) in args.into_iter().enumerate() {
                    if i > 0 {
                        s.push(',');
                    }
                    s.push_str(&canonical_term_order_key(fcu, a, depth + 1));
                }
                s.push('>');
            }
            s
        }
        TermData::Primitive(p) => format!("prim#{:?}", p),
        TermData::Pointer(inner) => format!("*{}", canonical_term_order_key(fcu, inner, depth + 1)),
        TermData::Optional(inner) => {
            format!("?{}", canonical_term_order_key(fcu, inner, depth + 1))
        }
        TermData::Tuple(items) => {
            let mut s = String::from("(");
            for (i, it) in items.into_iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                s.push_str(&canonical_term_order_key(fcu, it, depth + 1));
            }
            s.push(')');
            s
        }
        _ => format!("t#{:016x}", fcu.pool.stable_hash(term)),
    }
}

/// Elaborate `.use(handler)` (`OwnedExprKind::HandlerApplication(comp_expr, handler_expr)`):
/// connects `HandleError<E, R>` implementations on `handler` to eliminate / adapt error variants
/// of an error-qualified computation while preserving Flurry's error-result ABI.
fn elaborate_handler_application_expr(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    comp_expr: OwnedExprId,
    handler_expr: OwnedExprId,
    expected: Option<TypeRef>,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    let range = UnitElab::to_range(span);
    let (handler_e, handler_ty) = elaborate_expr(exec, elab, file, handler_expr, None)?;

    // Check if `handler_ty` implements `builtin.AsyncRuntime` (`run_async`).
    // Must check BEFORE elaborating `comp_expr` so `comp_expr` is elaborated inside the
    // runtime's `#AsyncRuntimeOps` thunk rather than eagerly evaluated in the outer scope.
    let run_async_sym = elab.intern_sym("run_async");
    let mut rt_search_ty = handler_ty.core;
    let mut run_async_method = None;
    for _ in 0..4 {
        let search_inf = elab.inf.frozen(TypeRef::from_closed(rt_search_ty));
        let inherent = resolve_inherent_members(elab.pt, &elab.inf, search_inf, run_async_sym);
        if let Some(m) = select_inherent_member(exec, elab, &inherent, rt_search_ty) {
            run_async_method = Some(m);
            break;
        }
        if let Some(m) = find_trait_method_for_receiver(exec, elab, search_inf, run_async_sym) {
            run_async_method = Some(m);
            break;
        }
        match elab.pool().view(rt_search_ty) {
            TermData::Pointer(inner) | TermData::Lift(inner) => rt_search_ty = inner,
            _ => break,
        }
    }
    if let Some(run_decl) = run_async_method {
        let (thunk_e, thunk_ty, res_ty) =
            elaborate_as_async_thunk(exec, elab, file, comp_expr, expected, range)?;
        let (adapted_h, adapted_h_ty) =
            adapt_method_receiver(exec, elab, run_decl, handler_e, handler_ty, range);
        let (call_e, call_ty) = finish_decl_call_full(
            exec,
            elab,
            file,
            run_decl,
            vec![(adapted_h, adapted_h_ty), (thunk_e, thunk_ty)],
            &[],
            &[],
            &[],
            &[],
            &[],
            Some(res_ty),
            None,
            span,
        )?;
        let out_ty = if call_ty.core != TermId::ANY_TYPE {
            call_ty
        } else {
            res_ty
        };
        return Ok((call_e, out_ty));
    }

    let (comp_e, comp_ty) = elaborate_expr(exec, elab, file, comp_expr, None)?;

    let (mut errors, result_ty): (SmallVec<[TermId; 4]>, TermId) =
        match elab.pool().view(comp_ty.core) {
            TermData::ErrorResult { errors, result } if !errors.is_empty() => {
                (errors.into_iter().collect(), result)
            }
            TermData::DeferredErrorResult { .. } => return Ok((comp_e, comp_ty)),
            _ => {
                let diag = elab.emit_error(
                    span,
                    Some(2220),
                    "`.use(...)` requires an error-qualified expression",
                );
                return Err(ElabError::Failed(diag));
            }
        };
    sort_errors_canonical(elab.pt.fcu, &mut errors);

    let ok_ty = TypeRef::new(result_ty, comp_ty.env);
    let method_sym = elab.intern_sym("handle_error");

    // Look up `handle_error` on `handler_ty` (inherent or `impl HandleError<E, R> for Handler`).
    let mut search_ty = handler_ty.core;
    let mut handle_method = None;
    for _ in 0..4 {
        let search_inf = elab.inf.frozen(TypeRef::from_closed(search_ty));
        let inherent = resolve_inherent_members(elab.pt, &elab.inf, search_inf, method_sym);
        if let Some(m) = select_inherent_member(exec, elab, &inherent, search_ty) {
            handle_method = Some(m);
            break;
        }
        if let Some(m) = find_trait_method_for_receiver(exec, elab, search_inf, method_sym) {
            handle_method = Some(m);
            break;
        }
        match elab.pool().view(search_ty) {
            TermData::Pointer(inner) | TermData::Lift(inner) => search_ty = inner,
            _ => break,
        }
    }

    let Some(method_decl) = handle_method else {
        let diag = elab.emit_error(
            span,
            Some(2221),
            "handler does not implement `HandleError` for the error row",
        );
        return Err(ElabError::Failed(diag));
    };

    // Determine which concrete error type `E` this `handle_error(*self, err: E)` method handles.
    let handled_err_ty = elab
        .pt
        .ensure_decl_sig(method_decl, exec)
        .ok()
        .and_then(|msig| {
            let (params, _) = extract_callable_sig(elab.pool(), msig.sig);
            params.get(1).copied()
        });

    // Evaluate `handler_e` once into a synthetic local so `*self` adaptation takes a valid address
    // and multi-error rows never re-evaluate `handler_expr`.
    let h_loc = elab.alloc_local(
        handler_ty,
        LocalSlotFlags::SYNTHETIC,
        u32::MAX,
        OptSymId::NONE,
    );
    let h_let = elab
        .body
        .emit_let(h_loc, handler_e, TypeRef::from_closed(TermId::VOID), range);

    let handler_exp = elab
        .pt
        .ensure_decl_sig(method_decl, exec)
        .ok()
        .and_then(|msig| {
            let mut cur = msig.sig;
            for _ in 0..4 {
                match elab.pool().view(cur) {
                    TermData::Function { result, .. } => {
                        if let TermData::ErrorResult { errors: herrs, .. } =
                            elab.pool().view(result)
                        {
                            let errs_vec: SmallVec<[TermId; 4]> = herrs.into_iter().collect();
                            if !errs_vec.is_empty()
                                && errs_vec.iter().all(|&e| {
                                    !matches!(elab.pool().view(e), TermData::Bound { .. })
                                })
                            {
                                let er_core = elab.pool().intern_term(
                                    elab.tid(),
                                    &TermKey::ErrorResult {
                                        errors: &errs_vec,
                                        result: ok_ty.core,
                                    },
                                );
                                return Some(TypeRef::new(er_core, ok_ty.env));
                            }
                        }
                        break;
                    }
                    TermData::PureFunction(inner)
                    | TermData::UnsafeFunction(inner)
                    | TermData::ComptimeFunction(inner)
                    | TermData::NormalFormFunction { inner, .. } => cur = inner,
                    _ => break,
                }
            }
            None
        })
        .or_else(|| expected.filter(|e| e.core != TermId::ANY_TYPE))
        .unwrap_or(ok_ty);

    let mut handled_arms: SmallVec<[(body_ir::PatId, ExprId, TypeRef); 4]> = SmallVec::new();
    let mut residual_arms: SmallVec<[(body_ir::PatId, ExprId, TermId); 4]> = SmallVec::new();
    let mut out_errors: SmallVec<[TermId; 4]> = SmallVec::new();
    let mut any_matched = false;

    for err_t in errors {
        let err_tr = TypeRef::from_closed(err_t);
        let err_loc = elab.alloc_local(
            err_tr,
            LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
            u32::MAX,
            OptSymId::NONE,
        );
        let ew = elab.body.pat_wild(range);
        let eb = elab.body.pat_binding(err_loc, ew, range);
        let ep = elab
            .body
            .pat_error_result(OptTermId::some(err_t), eb, range);
        let ev = elab.body.emit_local(err_loc, err_tr, range);

        let matches_handler = match handled_err_ty {
            Some(ht)
                if ht != TermId::ANY_TYPE
                    && !matches!(elab.pool().view(ht), TermData::Bound { .. }) =>
            {
                ht == err_t
            }
            _ => true,
        };

        if matches_handler {
            any_matched = true;
            let h_val = elab.body.emit_local(h_loc, handler_ty, range);
            let (adapted_h, adapted_h_ty) =
                adapt_method_receiver(exec, elab, method_decl, h_val, handler_ty, range);
            let (call_e, call_ty) = finish_decl_call_full(
                exec,
                elab,
                file,
                method_decl,
                vec![(adapted_h, adapted_h_ty), (ev, err_tr)],
                &[],
                &[],
                &[],
                &[],
                &[],
                Some(handler_exp),
                None,
                span,
            )?;
            if let TermData::ErrorResult { errors: herrs, .. } = elab.pool().view(call_ty.core) {
                for he in herrs {
                    if !out_errors.contains(&he) {
                        out_errors.push(he);
                    }
                }
            }
            handled_arms.push((ep, call_e, call_ty));
        } else {
            if !out_errors.contains(&err_t) {
                out_errors.push(err_t);
            }
            residual_arms.push((ep, ev, err_t));
        }
    }

    if !any_matched {
        let diag = elab.emit_error(
            span,
            Some(2221),
            "handler does not implement `HandleError` for any error in the error row",
        );
        return Err(ElabError::Failed(diag));
    }

    sort_errors_canonical(elab.pt.fcu, &mut out_errors);
    let out_ty = if out_errors.is_empty() {
        ok_ty
    } else {
        let er_core = elab.pool().intern_term(
            elab.tid(),
            &TermKey::ErrorResult {
                errors: &out_errors,
                result: ok_ty.core,
            },
        );
        TypeRef::new(er_core, ok_ty.env)
    };

    let ok_loc = elab.alloc_local(
        ok_ty,
        LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
        u32::MAX,
        OptSymId::NONE,
    );
    let ok_wild = elab.body.pat_wild(range);
    let ok_bind = elab.body.pat_binding(ok_loc, ok_wild, range);
    let ok_pat = elab.body.pat_error_result(OptTermId::NONE, ok_bind, range);
    let ok_val = elab.body.emit_local(ok_loc, ok_ty, range);
    let (ok_body, _) = coerce_to_expected_wrapper(elab, ok_val, ok_ty, Some(out_ty), range);

    let mut ir_arms =
        SmallVec::<[MatchArmRef; 4]>::with_capacity(1 + handled_arms.len() + residual_arms.len());
    ir_arms.push(MatchArmRef {
        pattern: ok_pat,
        guard: ExprId::NONE,
        body: ok_body,
    });
    for (ep, call_e, call_ty) in handled_arms {
        let (coerced_arm, _) =
            coerce_to_expected_wrapper(elab, call_e, call_ty, Some(out_ty), range);
        ir_arms.push(MatchArmRef {
            pattern: ep,
            guard: ExprId::NONE,
            body: coerced_arm,
        });
    }
    for (ep, ev, _err_t) in residual_arms {
        let forwarded = elab
            .body
            .emit_error_convert(ErrorConversion::Failure, ev, out_ty, range);
        ir_arms.push(MatchArmRef {
            pattern: ep,
            guard: ExprId::NONE,
            body: forwarded,
        });
    }

    let match_e =
        elab.body
            .emit_match(comp_e, body_ir::MatchPlanIdx::NONE, &ir_arms, out_ty, range);
    let blk_e = elab.body.emit_block(&[h_let], match_e, out_ty, range);
    Ok((blk_e, out_ty))
}

fn eval_hir_pat_error_head_type(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    pat_id: crate::hir_repr::OwnedPatId,
) -> Option<TermId> {
    let scope = current_type_scope(elab);
    match &file.pat(pat_id).kind {
        OwnedPatternKind::NormalForm { head, args } => {
            let head_decl = resolve_expr_to_decl(elab.pt, file, *head)?;
            let mut arg_terms: SmallVec<[TermId; 4]> = SmallVec::with_capacity(args.len());
            for (_, ap) in args {
                let t = match &file.pat(*ap).kind {
                    OwnedPatternKind::Const(e) | OwnedPatternKind::Comptime(e) => {
                        eval_type_expr(exec, elab.pt, file, *e, &scope).ok()?
                    }
                    OwnedPatternKind::Binding { name, .. } => {
                        let prim_opt = match name.as_str() {
                            "bool" => Some(Primitive::Bool),
                            "char" => Some(Primitive::Char),
                            "u8" => Some(Primitive::U8),
                            "u16" => Some(Primitive::U16),
                            "u32" => Some(Primitive::U32),
                            "u64" => Some(Primitive::U64),
                            "u128" => Some(Primitive::U128),
                            "usize" => Some(Primitive::Usize),
                            "i8" => Some(Primitive::I8),
                            "i16" => Some(Primitive::I16),
                            "i32" => Some(Primitive::I32),
                            "i64" => Some(Primitive::I64),
                            "i128" => Some(Primitive::I128),
                            "isize" => Some(Primitive::Isize),
                            "f32" => Some(Primitive::F32),
                            "f64" => Some(Primitive::F64),
                            "str" => Some(Primitive::Str),
                            "void" => Some(Primitive::Void),
                            _ => None,
                        };
                        if let Some(p) = prim_opt {
                            elab.pool().intern_term(elab.tid(), &TermKey::Primitive(p))
                        } else if let Some(&(_, _, term, _)) = elab
                            .clause_scope
                            .iter()
                            .rev()
                            .find(|&&(s, _, _, _)| elab.pool().sym_str(s) == name)
                        {
                            term
                        } else {
                            let sym = elab.intern_sym(name);
                            let (m_id, p_id) = elab
                                .pt
                                .fcu
                                .decls
                                .meta(elab.body.header.decl)
                                .map(|m| (m.module, m.pkg))
                                .unwrap_or((fcu::ModuleId(0), fcu::PackageId(0)));
                            let d = lookup_module_or_prelude_export(elab.pt, m_id, p_id, sym)?;
                            elab.pool()
                                .intern_term(elab.tid(), &TermKey::Nominal { decl: d, args: &[] })
                        }
                    }
                    _ => eval_hir_pat_error_head_type(exec, elab, file, *ap)?,
                };
                arg_terms.push(t);
            }
            Some(elab.pool().intern_term(
                elab.tid(),
                &TermKey::Nominal {
                    decl: head_decl,
                    args: &arg_terms,
                },
            ))
        }
        OwnedPatternKind::Const(e) | OwnedPatternKind::Comptime(e)
            if matches!(
                &file.expr(*e).kind,
                OwnedExprKind::NFApplication(..) | OwnedExprKind::Application(..)
            ) =>
        {
            let t = eval_type_expr(exec, elab.pt, file, *e, &scope).ok()?;
            (t != TermId::ANY_TYPE).then_some(t)
        }
        _ => None,
    }
}

fn resolve_error_arm_type(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    pat_id: crate::hir_repr::OwnedPatId,
    scrut_errors: &[TermId],
) -> Option<TermId> {
    let fallback_single = || (scrut_errors.len() == 1).then(|| scrut_errors[0]);
    match &file.pat(pat_id).kind {
        OwnedPatternKind::ErrorErr(inner)
        | OwnedPatternKind::Binding {
            sub: Some(inner), ..
        } => resolve_error_arm_type(exec, elab, file, *inner, scrut_errors),
        OwnedPatternKind::Or(alts) => alts
            .first()
            .and_then(|&a| resolve_error_arm_type(exec, elab, file, a, scrut_errors)),
        OwnedPatternKind::Typed(_, ty_expr) => {
            let scope = current_type_scope(elab);
            let t = eval_type_expr(exec, elab.pt, file, *ty_expr, &scope).ok()?;
            if t != TermId::ANY_TYPE {
                Some(t)
            } else {
                fallback_single()
            }
        }
        OwnedPatternKind::AppTuple(head, _)
        | OwnedPatternKind::AppStruct(head, _)
        | OwnedPatternKind::Struct { head, .. } => {
            resolve_error_arm_type(exec, elab, file, *head, scrut_errors)
        }
        OwnedPatternKind::Projection(base, vname) => {
            // Check exact parameterized nominal error head first (e.g. `TaggedErr<u8>.Failed(_)`
            // must select `TaggedErr<u8>`, NOT conflate with `TaggedErr<u64>`!).
            if let Some(exact_ty) = eval_hir_pat_error_head_type(exec, elab, file, *base) {
                return Some(exact_ty);
            }
            // Check base type name first (e.g. `AllocErr.OutOfMemory` -> `AllocErr`).
            let base_name = match &file.pat(*base).kind {
                OwnedPatternKind::Binding { name, .. } => Some(name.as_str()),
                OwnedPatternKind::Const(e) => match &file.expr(*e).kind {
                    OwnedExprKind::ResolvedDef { name, .. }
                    | OwnedExprKind::UnresolvedIdent(name) => Some(name.as_str()),
                    OwnedExprKind::Path { segments, .. } => {
                        segments.last().map(|s| s.name.as_str())
                    }
                    _ => None,
                },
                _ => None,
            };
            if let Some(bn) = base_name {
                for &et in scrut_errors {
                    if let TermData::Nominal { decl, .. } = elab.pool().view(et) {
                        if elab
                            .pt
                            .fcu
                            .decls
                            .meta(decl)
                            .is_some_and(|m| elab.pool().sym_str(m.name) == bn)
                        {
                            return Some(et);
                        }
                    }
                }
                let sym = elab.intern_sym(bn);
                let (m_id, p_id) = elab
                    .pt
                    .fcu
                    .decls
                    .meta(elab.body.header.decl)
                    .map(|m| (m.module, m.pkg))
                    .unwrap_or((fcu::ModuleId(0), fcu::PackageId(0)));
                if let Some(d) = lookup_module_or_prelude_export(elab.pt, m_id, p_id, sym)
                    && elab.pt.fcu.decls.meta(d).is_some_and(|m| {
                        matches!(
                            m.kind,
                            DeclKind::Enum | DeclKind::Struct | DeclKind::Newtype
                        )
                    })
                {
                    return Some(
                        elab.pool()
                            .intern_term(elab.tid(), &TermKey::Nominal { decl: d, args: &[] }),
                    );
                }
            }
            // Fallback: match by enum variant name across `scrut_errors` (e.g. `.OutOfMemory`).
            let vsym = elab.intern_sym(vname);
            for &et in scrut_errors {
                if let TermData::Nominal { decl, .. } = elab.pool().view(et) {
                    if let Ok(hdr) = elab.pt.ensure_nominal_header(decl, exec) {
                        let variants =
                            comptime_vm::decode_nominal_variants(elab.pool(), hdr.variants);
                        if variants.iter().any(|v| v.name == vsym) {
                            return Some(et);
                        }
                    }
                }
            }
            fallback_single()
        }
        OwnedPatternKind::Const(expr_id) => match &file.expr(*expr_id).kind {
            OwnedExprKind::Projection(base_e, vname) => {
                if let Some(d) = resolve_expr_to_decl(elab.pt, file, *base_e) {
                    if let Some(&et) = scrut_errors.iter().find(|&&et| {
                        matches!(elab.pool().view(et), TermData::Nominal { decl, .. } if decl == d)
                    }) {
                        return Some(et);
                    }
                    if elab.pt.fcu.decls.meta(d).is_some_and(|m| {
                        matches!(
                            m.kind,
                            DeclKind::Enum | DeclKind::Struct | DeclKind::Newtype
                        )
                    }) {
                        return Some(
                            elab.pool()
                                .intern_term(elab.tid(), &TermKey::Nominal { decl: d, args: &[] }),
                        );
                    }
                }
                let vsym = elab.intern_sym(vname);
                for &et in scrut_errors {
                    if let TermData::Nominal { decl, .. } = elab.pool().view(et) {
                        if let Ok(hdr) = elab.pt.ensure_nominal_header(decl, exec) {
                            let variants =
                                comptime_vm::decode_nominal_variants(elab.pool(), hdr.variants);
                            if variants.iter().any(|v| v.name == vsym) {
                                return Some(et);
                            }
                        }
                    }
                }
                fallback_single()
            }
            _ => fallback_single(),
        },
        _ => fallback_single(),
    }
}

#[allow(clippy::too_many_arguments)]
fn elaborate_index_expr(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    base_id: OwnedExprId,
    args: &[OwnedArg],
    expected: Option<TypeRef>,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    let range = UnitElab::to_range(span);
    let (base_e, base_ty) = elaborate_expr(exec, elab, file, base_id, None)?;

    let mut idx_exprs = SmallVec::<[ExprId; 2]>::new();
    let mut idx_tys = SmallVec::<[TypeRef; 2]>::new();
    for a in args {
        let ae = match a {
            OwnedArg::Positional(e)
            | OwnedArg::Named(_, e)
            | OwnedArg::Implicit(e)
            | OwnedArg::Expand(e)
            | OwnedArg::PostLambda(e) => *e,
        };
        let (ir_a, a_ty) = elaborate_expr(exec, elab, file, ae, None)?;
        idx_exprs.push(ir_a);
        idx_tys.push(a_ty);
    }
    let idx0 = idx_exprs.first().copied().unwrap_or(ExprId::NONE);
    let idx0_ty = idx_tys
        .first()
        .copied()
        .unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE));

    // Peel pointer auto-deref on base.
    let inner_core = match elab.pool().view(base_ty.core) {
        TermData::Pointer(inner) => inner,
        _ => base_ty.core,
    };

    // 1. `BitVec<N>` bit indexing / slicing (`bits[15..16]`, `bits[0]`).
    if let TermData::Primitive(Primitive::BitVec(w)) = elab.pool().view(inner_core) {
        // Check static/dynamic range slicing (`v'bitvec[32..64]` or `v'bitvec[0..=7]`).
        if let Some(arg0) = args.first() {
            let ae0 = match arg0 {
                OwnedArg::Positional(e)
                | OwnedArg::Named(_, e)
                | OwnedArg::Implicit(e)
                | OwnedArg::Expand(e)
                | OwnedArg::PostLambda(e) => *e,
            };
            if let OwnedExprKind::Range {
                start,
                end,
                inclusive,
            } = &file.expr(ae0).kind
            {
                let eval_u32 = |eid: OwnedExprId| -> Option<u32> {
                    match &file.expr(eid).kind {
                        OwnedExprKind::Lit(OwnedLit::Integer(raw)) => {
                            let (digits, _) = split_numeric_suffix(raw);
                            digits.replace('_', "").parse::<u32>().ok()
                        }
                        _ => None,
                    }
                };
                let s_const = start.map_or(Some(0), eval_u32);
                let e_const = end.map_or(Some(w), |ee| {
                    eval_u32(ee).map(|v| if *inclusive { v + 1 } else { v })
                });
                if let (Some(sv), Some(ev)) = (s_const, e_const) {
                    let slice_w = ev.saturating_sub(sv).max(1);
                    let res_ty =
                        TypeRef::from_closed(elab.pool().intern_term(
                            elab.tid(),
                            &TermKey::Primitive(Primitive::BitVec(slice_w)),
                        ));
                    let e = elab.body.emit_bit_slice(base_e, sv, ev, res_ty, range);
                    return Ok((e, res_ty));
                } else {
                    let s_ir = match start {
                        Some(s) => elaborate_expr(exec, elab, file, *s, None)?.0,
                        None => elab
                            .body
                            .emit_lit_u64(0, TypeRef::from_closed(TermId::U32), range),
                    };
                    let e_ir = match end {
                        Some(e) => elaborate_expr(exec, elab, file, *e, None)?.0,
                        None => elab.body.emit_lit_u64(
                            w as u64,
                            TypeRef::from_closed(TermId::U32),
                            range,
                        ),
                    };
                    let res_ty = expected.unwrap_or_else(|| {
                        TypeRef::from_closed(
                            elab.pool()
                                .intern_term(elab.tid(), &TermKey::Primitive(Primitive::BitVec(w))),
                        )
                    });
                    let e = elab.body.emit_bit_window(base_e, s_ir, e_ir, res_ty, range);
                    return Ok((e, res_ty));
                }
            }
        }
        let res_ty = expected.unwrap_or_else(|| {
            TypeRef::from_closed(
                elab.pool()
                    .intern_term(elab.tid(), &TermKey::Primitive(Primitive::BitVec(1))),
            )
        });
        let e = elab
            .body
            .emit_binary(body_ir::RawOp::BIT_INDEX, base_e, idx0, res_ty, range);
        return Ok((e, res_ty));
    }

    // 2. Try inherent or trait `Index.index` method on receiver (e.g. `Array<T, N>`, `Slice<T>`, `Vec<T>`, `List<T>`),
    //    or `SpaceApply.space_apply` (with `VariadicCollector`) when multi-arg or non-`Index` (e.g. `Mask<N>[i]`, `v[m]`, `v[m, fb]`).
    let is_comptime = elab.modal.contains(UnitModalFlags::IN_COMPTIME)
        || matches!(
            elab.body.header.phase(),
            Some(body_ir::FunctionPhase::Comptime | body_ir::FunctionPhase::NormalForm)
        );
    let idx_sym = elab.intern_sym("index");
    let inner_inf = elab.inf.frozen(TypeRef::new(inner_core, base_ty.env));
    let inherent = resolve_inherent_members(elab.pt, &elab.inf, inner_inf, idx_sym);
    let index_method = if args.len() == 1 {
        select_inherent_member(exec, elab, &inherent, inner_core).or_else(|| {
            if !is_comptime {
                find_trait_method_for_receiver(exec, elab, inner_inf, idx_sym)
            } else {
                None
            }
        })
    } else {
        None
    };
    let space_apply_sym = elab.intern_sym("space_apply");
    let space_apply_method = if !is_comptime {
        find_trait_method_for_receiver(exec, elab, inner_inf, space_apply_sym)
    } else {
        None
    };
    // If both `Index` and `SpaceApply` exist on a 1-arg index expression (e.g. `Simd<T, N>`),
    // prefer `Index` only when the single argument is an integer/usize index; otherwise route to
    // `SpaceApply` (e.g. `v[m]`, `v[bv4]`, `hex_lut[nibbles]`).
    let use_index_method = if let Some(m) = index_method {
        if space_apply_method.is_some() {
            let arg_is_int = matches!(
                elab.pool().view(idx0_ty.core),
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
                        | Primitive::Usize
                        | Primitive::Integer
                )
            ) || idx0_ty.core == TermId::ANY_TYPE;
            arg_is_int.then_some(m)
        } else {
            Some(m)
        }
    } else {
        None
    };
    if let Some(method_decl) = use_index_method {
        let (adapted_e, adapted_ty) =
            adapt_method_receiver(exec, elab, method_decl, base_e, base_ty, range);
        return finish_decl_call(
            exec,
            elab,
            file,
            method_decl,
            vec![(adapted_e, adapted_ty)],
            &[],
            args,
            expected,
            span,
        );
    }
    if let Some(sa_decl) = space_apply_method {
        // Collect all bracket arguments into a tuple and pass through `CollectTo`'s `VariadicCollector`!
        let arg_tys: SmallVec<[TermId; 4]> = idx_tys.iter().map(|t| t.core).collect();
        let tup_core = elab
            .pool()
            .intern_term(elab.tid(), &TermKey::Tuple(&arg_tys));
        let tup_ty = TypeRef::from_closed(tup_core);
        let tup_e = elab.body.emit_tuple(&idx_exprs, tup_ty, range);

        // Determine `CollectTo` from `sa_decl`'s 2nd parameter (`fn space_apply(*self, index: CollectTo)`).
        let collect_to_ty = elab
            .pt
            .ensure_decl_sig(sa_decl, exec)
            .ok()
            .copied()
            .and_then(|sig| {
                let (ptys, _) = extract_callable_sig(elab.pool(), sig.sig);
                ptys.get(1).copied()
            })
            .and_then(|raw_ct| {
                if let TermData::Nominal {
                    args: recv_args, ..
                } = elab.pool().view(inner_core)
                {
                    let rargs: SmallVec<[TermId; 4]> = recv_args.into_iter().collect();
                    if !rargs.is_empty() {
                        return Some(subst_term(elab.pool(), elab.tid(), raw_ct, 1, &rargs));
                    }
                }
                Some(raw_ct)
            });

        let collected_arg = if let Some(ct_core) = collect_to_ty {
            let ct_inf = elab.inf.frozen(TypeRef::from_closed(ct_core));
            let init_sym = elab.intern_sym("variadic_init");
            let coll_sym = elab.intern_sym("variadic_collect");
            let init_decl = find_trait_method_for_receiver(exec, elab, ct_inf, init_sym);
            let coll_decl = find_trait_method_for_receiver(exec, elab, ct_inf, coll_sym);
            if let (Some(init_m), Some(coll_m)) = (init_decl, coll_decl) {
                let (tmp_e, tmp_ty) = finish_decl_call_full(
                    exec,
                    elab,
                    file,
                    init_m,
                    Vec::new(),
                    &[],
                    &[],
                    &[],
                    &[],
                    &[],
                    None,
                    None,
                    span,
                )?;
                let tmp_loc =
                    elab.alloc_local(tmp_ty, LocalSlotFlags::SYNTHETIC, u32::MAX, OptSymId::NONE);
                let tmp_let =
                    elab.body
                        .emit_let(tmp_loc, tmp_e, TypeRef::from_closed(TermId::VOID), range);
                let tmp_ptr_ty = TypeRef::new(
                    elab.pool()
                        .intern_term(elab.tid(), &TermKey::Pointer(tmp_ty.core)),
                    tmp_ty.env,
                );
                let tmp_local_e = elab.body.emit_local(tmp_loc, tmp_ty, range);
                let tmp_ref = elab.body.emit_address_of(tmp_local_e, tmp_ptr_ty, range);
                let (coll_e, coll_ty) = finish_decl_call_full(
                    exec,
                    elab,
                    file,
                    coll_m,
                    vec![(tmp_ref, tmp_ptr_ty), (tup_e, tup_ty)],
                    &[tup_core],
                    &[],
                    &[],
                    &[],
                    &[],
                    Some(TypeRef::from_closed(ct_core)),
                    None,
                    span,
                )?;
                let blk_e = elab.body.emit_block(&[tmp_let], coll_e, coll_ty, range);
                (blk_e, coll_ty)
            } else {
                (tup_e, tup_ty)
            }
        } else {
            (tup_e, tup_ty)
        };

        let (adapted_e, adapted_ty) =
            adapt_method_receiver(exec, elab, sa_decl, base_e, base_ty, range);
        return finish_decl_call_full(
            exec,
            elab,
            file,
            sa_decl,
            vec![(adapted_e, adapted_ty), collected_arg],
            &[],
            &[],
            &[],
            &[],
            &[],
            expected,
            None,
            span,
        );
    }

    // 3. Structural fallback for comptime `List<T>` / `Tuple` indexing.
    let elem_core = match elab.pool().view(inner_core) {
        TermData::Nominal { args: targs, .. } | TermData::NormalForm { args: targs, .. } => {
            targs.first().copied()
        }
        TermData::Tuple(ts) => ts.first().copied(),
        _ => None,
    };
    let res_ty = match elem_core {
        Some(ec) => {
            if is_comptime {
                TypeRef::new(ec, base_ty.env)
            } else {
                // Runtime indexing on arrays/slices returns `*T` unless expected is value `T`.
                let ptr_ec = elab.pool().intern_term(elab.tid(), &TermKey::Pointer(ec));
                if let Some(exp) = expected {
                    if !matches!(elab.pool().view(exp.core), TermData::Pointer(_)) {
                        TypeRef::new(ec, base_ty.env)
                    } else {
                        TypeRef::new(ptr_ec, base_ty.env)
                    }
                } else {
                    TypeRef::new(ptr_ec, base_ty.env)
                }
            }
        }
        None => expected.unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE)),
    };
    let e = elab
        .body
        .emit_binary(body_ir::RawOp::TYPE_LIST_INDEX, base_e, idx0, res_ty, range);
    if let Some(exp) = expected {
        unify_expected(elab, res_ty, exp, span)?;
    }
    Ok((e, res_ty))
}

#[allow(clippy::too_many_arguments)]
fn elaborate_call_expr(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    callee_id: OwnedExprId,
    args: &[OwnedArg],
    expected: Option<TypeRef>,
    is_nf_app: bool,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    let range = UnitElab::to_range(span);

    // Extended call chained onto a positional call (`StaticLink("m") { sin: fn(f64) -> f64 }`):
    // when the inner callee resolves to a declaration with dual variadic parameters (positional
    // `VariadicCollector` + extended `ExtendedVariadicCollector`), combine both argument lists
    // into a single call!
    if !is_nf_app
        && let OwnedExprKind::Application(inner_callee, inner_args) = &file.expr(callee_id).kind
        && let Some(inner_decl) = resolve_expr_to_decl(elab.pt, file, *inner_callee)
        && exec
            .load_decl_hir(elab.pt.fcu, inner_decl)
            .is_some_and(|(_, item)| match &item.kind {
                crate::hir_repr::OwnedItemKind::Fn(s, _)
                | crate::hir_repr::OwnedItemKind::Case(s, _)
                | crate::hir_repr::OwnedItemKind::FnDeclaration(s) => {
                    s.params
                        .iter()
                        .filter(|p| {
                            matches!(p.ty.kind, crate::hir_repr::OwnedTyParamKind::Variadic(..))
                        })
                        .count()
                        >= 2
                }
                _ => false,
            })
    {
        let mut combined_args: SmallVec<[OwnedArg; 8]> =
            SmallVec::with_capacity(inner_args.len() + args.len());
        combined_args.extend(inner_args.iter().cloned());
        combined_args.extend(args.iter().cloned());
        return elaborate_call_expr(
            exec,
            elab,
            file,
            *inner_callee,
            &combined_args,
            expected,
            false,
            span,
        );
    }

    // Unwrap explicit clause-argument application on callees: `foo<T, U>(args...)` or `x.foo<T>(args...)`.
    let (actual_callee, explicit_clause_hir): (OwnedExprId, &[OwnedArg]) = if !is_nf_app {
        if let OwnedExprKind::NFApplication(inner, ty_args) = &file.expr(callee_id).kind {
            (*inner, ty_args.as_slice())
        } else {
            (callee_id, &[])
        }
    } else {
        (callee_id, &[])
    };

    // Inside comptime functions, calls to `comptime fn` with explicit clause arguments
    // (`count_items<.values = do { ... }, do { ... }>()`, `consume<Domain(), true, byte>()`)
    // must preserve exact source evaluation order, local snapshots, early returns, and detect
    // clause-domain substitution conflicts before evaluating pending type-producing inputs!
    if elab.modal.contains(UnitModalFlags::IN_COMPTIME) && !explicit_clause_hir.is_empty() {
        if let Some(res) = try_elaborate_comptime_clause_call(
            exec,
            elab,
            file,
            actual_callee,
            explicit_clause_hir,
            args,
            expected,
            span,
        )? {
            return Ok(res);
        }
    }

    let mut explicit_clause_terms: SmallVec<[TermId; 4]> = SmallVec::new();
    let mut explicit_named_clauses: SmallVec<[(&str, OwnedExprId); 4]> = SmallVec::new();
    let mut carried_env_hir: SmallVec<[OwnedExprId; 4]> = SmallVec::new();
    if !explicit_clause_hir.is_empty() {
        let scope = current_type_scope(elab);
        for a in explicit_clause_hir {
            match a {
                OwnedArg::Positional(ae) | OwnedArg::Implicit(ae) | OwnedArg::Expand(ae) => {
                    collect_type_expr_runtime_args(exec, elab, file, *ae, &mut carried_env_hir, 0);
                    if let Ok(t) = eval_type_expr(exec, elab.pt, file, *ae, &scope) {
                        explicit_clause_terms.push(t);
                    }
                }
                OwnedArg::Named(n, ae) => {
                    explicit_named_clauses.push((n.as_str(), *ae));
                }
                OwnedArg::PostLambda(_) => {}
            }
        }
    }

    // 1. Check associated-function / method-call syntax (`Type.assoc(args...)` or `receiver.method(args...)`).
    if let OwnedExprKind::Projection(recv_id, method_name) = &file.expr(actual_callee).kind {
        let method_sym = elab.intern_sym(method_name);

        // 1a-0. Type-level trait-disambiguation receiver: `T.as(Trait).method(args...)`!
        let type_as_trait: Option<(OwnedExprId, OwnedExprId)> = match &file.expr(*recv_id).kind {
            OwnedExprKind::Cast(inner_id, trait_expr)
            | OwnedExprKind::DynCast(inner_id, trait_expr) => Some((*inner_id, *trait_expr)),
            OwnedExprKind::Application(as_callee, as_args) if as_args.len() == 1 => {
                if let (
                    OwnedExprKind::Projection(inner_id, as_name),
                    OwnedArg::Positional(trait_expr),
                ) = (&file.expr(*as_callee).kind, &as_args[0])
                {
                    if as_name == "as" {
                        Some((*inner_id, *trait_expr))
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some((inner_ty_id, trait_expr)) = type_as_trait {
            if let Some(subj_ty) = try_eval_type_receiver(exec, elab, file, inner_ty_id)? {
                let scope = current_type_scope(elab);
                if let Ok(trait_ty) = eval_type_expr(exec, elab.pt, file, trait_expr, &scope) {
                    if let TermData::TraitObject {
                        interface: trait_decl,
                        args: trait_args,
                    } = elab.pool().view(trait_ty)
                    {
                        let trait_args_vec: SmallVec<[TermId; 4]> =
                            trait_args.into_iter().collect();
                        let query_subj_ty = match elab.pool().view(subj_ty) {
                            TermData::NormalForm { head, sort, args }
                                if args.len() == 1
                                    && matches!(
                                        elab.pool().view(args[0]),
                                        TermData::ValListConcat { .. }
                                            | TermData::ValNominal { variant: None, .. }
                                    ) =>
                            {
                                let flat =
                                    crate::sigs::extract_subject_clause_args(elab.pool(), subj_ty);
                                elab.pool().intern_term(
                                    elab.tid(),
                                    &TermKey::NormalForm {
                                        head,
                                        sort,
                                        args: &flat,
                                    },
                                )
                            }
                            _ => subj_ty,
                        };
                        let subj_inf = elab.inf.frozen(TypeRef::from_closed(query_subj_ty));
                        let phase = if elab.modal.contains(UnitModalFlags::IN_COMPTIME) {
                            QueryPhase::Comptime
                        } else {
                            QueryPhase::Runtime
                        };
                        let qctx = ImplQueryContext::new(
                            &elab.local_impl_overlay,
                            &elab.mounted_named_impls,
                        );
                        let caps = CapabilityEnv::new();
                        let mut world = FcuPtcWorld::new(elab.pt.fcu);
                        let mut ptc_adapter = FcuPtcAdapter::new(&elab.ptc, &mut world, elab.tid());
                        let mut budget = TyBudget::default();
                        let trait_args_inf: SmallVec<[semantic_pool::InferTermId; 4]> =
                            trait_args_vec
                                .iter()
                                .map(|&t| elab.inf.frozen(TypeRef::from_closed(t)))
                                .collect();
                        let mut target_method = None;
                        let sel = select_impl_driving(
                            elab.pt,
                            exec,
                            &mut elab.inf,
                            &qctx,
                            &caps,
                            trait_decl,
                            subj_inf,
                            &trait_args_inf,
                            phase,
                            &mut ptc_adapter,
                            &mut budget,
                        );
                        let sel = if !matches!(sel, ImplSelection::Selected(_))
                            && phase == QueryPhase::Comptime
                        {
                            // Normal traits with `pure comptime fn` methods (e.g. `Schema<.json>`)
                            // have `ImplPhase::Runtime` impls/derives; fall back to Runtime phase
                            // when no `comptime impl` exists!
                            select_impl_driving(
                                elab.pt,
                                exec,
                                &mut elab.inf,
                                &qctx,
                                &caps,
                                trait_decl,
                                subj_inf,
                                &trait_args_inf,
                                QueryPhase::Runtime,
                                &mut ptc_adapter,
                                &mut budget,
                            )
                        } else {
                            sel
                        };
                        let mut selected_subst_args: Option<SmallVec<[TermId; 8]>> = None;
                        if let ImplSelection::Selected(ref s) = sel {
                            if let Ok(hdr) = elab.pt.ensure_impl_header(s.impl_decl, exec) {
                                let methods = decode_decl_slice(elab.pool(), hdr.methods);
                                for m_decl in methods {
                                    if elab
                                        .pt
                                        .fcu
                                        .decls
                                        .meta(m_decl)
                                        .is_some_and(|m| m.name == method_sym)
                                    {
                                        target_method = Some(m_decl);
                                        selected_subst_args =
                                            Some(s.subst_args.iter().map(|tr| tr.core).collect());
                                        break;
                                    }
                                }
                            }
                        }
                        if target_method.is_none() {
                            if let Ok(tr_hdr) = elab.pt.ensure_trait_header(trait_decl, exec) {
                                let members = decode_decl_slice(elab.pool(), tr_hdr.members);
                                for m_decl in members {
                                    if elab
                                        .pt
                                        .fcu
                                        .decls
                                        .meta(m_decl)
                                        .is_some_and(|m| m.name == method_sym)
                                    {
                                        target_method = Some(m_decl);
                                        break;
                                    }
                                }
                            }
                        }
                        if let Some(method_decl) = target_method {
                            let inner_hir_args: &[OwnedArg] = match &file.expr(inner_ty_id).kind {
                                OwnedExprKind::NFApplication(_, rargs)
                                | OwnedExprKind::Application(_, rargs) => rargs.as_slice(),
                                OwnedExprKind::Path { segments, .. } => {
                                    segments.last().map_or(&[], |s| s.args.as_slice())
                                }
                                _ => &[],
                            };
                            let method_parent_kind = elab
                                .pt
                                .fcu
                                .decls
                                .meta(method_decl)
                                .and_then(|m| m.parent.get())
                                .and_then(|p| elab.pt.fcu.decls.meta(p))
                                .map(|pm| pm.kind);
                            let mut combined_named_clauses: SmallVec<[(&str, OwnedExprId); 4]> =
                                SmallVec::new();
                            let mut method_carried_env_hir: SmallVec<[OwnedExprId; 4]> =
                                carried_env_hir.clone();
                            if method_parent_kind != Some(DeclKind::CodeGenerator) {
                                for ra in inner_hir_args {
                                    if let OwnedArg::Named(n, e) = ra {
                                        combined_named_clauses.push((n.as_str(), *e));
                                    }
                                }
                            } else {
                                collect_type_expr_runtime_args(
                                    exec,
                                    elab,
                                    file,
                                    inner_ty_id,
                                    &mut method_carried_env_hir,
                                    0,
                                );
                            }
                            combined_named_clauses.extend_from_slice(&explicit_named_clauses);

                            // If `subj_ty` contains unresolved `ANY_TYPE` slots for runtime `quote`
                            // named args (e.g. `OrgEnvelope<.A = ArenaAllocator, .allocator = arena.ref>`),
                            // replace those slots with `Hole(0, Runtime)` so downstream `Deserialize`
                            // specialization preserves the runtime allocator identity!
                            let mut resolved_subj_ty = subj_ty;
                            if let TermData::Nominal {
                                decl: nom_decl,
                                args: nom_args,
                            } = elab.pool().view(subj_ty)
                            {
                                let mut patched: SmallVec<[TermId; 8]> =
                                    nom_args.into_iter().collect();
                                let mut changed = false;
                                if let Ok(nom_sig) = elab.pt.ensure_decl_sig(nom_decl, exec) {
                                    let nom_tparams =
                                        decode_param_decls(elab.pool(), nom_sig.type_params);
                                    let mut rt_hole_idx = 0u16;
                                    for (pi, pd) in nom_tparams.iter().enumerate() {
                                        if pd.sort == Sort::Runtime
                                            && patched.get(pi) == Some(&TermId::ANY_TYPE)
                                        {
                                            patched[pi] = elab.pool().intern_term(
                                                elab.tid(),
                                                &TermKey::Hole {
                                                    index: rt_hole_idx,
                                                    sort: Sort::Runtime,
                                                },
                                            );
                                            rt_hole_idx += 1;
                                            changed = true;
                                        }
                                    }
                                }
                                if changed {
                                    resolved_subj_ty = elab.pool().intern_term(
                                        elab.tid(),
                                        &TermKey::Nominal {
                                            decl: nom_decl,
                                            args: &patched,
                                        },
                                    );
                                }
                            }

                            let mut combined_clauses: SmallVec<[TermId; 8]> = SmallVec::new();
                            if method_parent_kind == Some(DeclKind::Trait) {
                                combined_clauses.extend_from_slice(&trait_args_vec);
                            } else if method_parent_kind == Some(DeclKind::CodeGenerator) {
                                combined_clauses.push(resolved_subj_ty);
                                combined_clauses.extend_from_slice(&trait_args_vec);
                            } else if let Some(ref sargs) = selected_subst_args {
                                for &sa in sargs {
                                    if !combined_named_clauses.is_empty()
                                        && matches!(
                                            elab.pool().view(sa),
                                            TermData::Hole {
                                                sort: Sort::Runtime,
                                                ..
                                            }
                                        )
                                    {
                                        combined_clauses.push(TermId::ANY_TYPE);
                                    } else {
                                        combined_clauses.push(sa);
                                    }
                                }
                            } else {
                                let subj_args = crate::sigs::extract_subject_clause_args(
                                    elab.pool(),
                                    resolved_subj_ty,
                                );
                                combined_clauses.extend_from_slice(&subj_args);
                            }
                            combined_clauses.extend_from_slice(&explicit_clause_terms);
                            return finish_decl_call_full(
                                exec,
                                elab,
                                file,
                                method_decl,
                                Vec::new(),
                                &combined_clauses,
                                &combined_named_clauses,
                                &[],
                                &method_carried_env_hir,
                                args,
                                expected,
                                Some(resolved_subj_ty),
                                span,
                            );
                        }
                    }
                }
            }
        }

        // 1a-pred. Compiler-builtin `Type.predicates.<pred>(...)` pure comptime type predicates!
        if let OwnedExprKind::Projection(pred_base, pred_ns) = &file.expr(*recv_id).kind {
            if pred_ns == "predicates"
                && try_eval_type_receiver(exec, elab, file, *pred_base)?
                    .is_some_and(|t| t == TermId::TYPE)
            {
                let bool_ty = TypeRef::from_closed(TermId::BOOL);
                let mut ir_args = SmallVec::<[ExprId; 2]>::new();
                let mut eval_args = SmallVec::<[TermId; 2]>::new();
                let scope = current_type_scope(elab);
                for a in args {
                    let ae = match a {
                        OwnedArg::Positional(e)
                        | OwnedArg::Named(_, e)
                        | OwnedArg::Implicit(e)
                        | OwnedArg::Expand(e)
                        | OwnedArg::PostLambda(e) => *e,
                    };
                    let (ir_a, _) = elaborate_expr(exec, elab, file, ae, None)?;
                    ir_args.push(ir_a);
                    let tv =
                        eval_type_expr(exec, elab.pt, file, ae, &scope).unwrap_or(TermId::ANY_TYPE);
                    eval_args.push(tv);
                }
                if method_name == "eq" && ir_args.len() >= 2 {
                    let e = elab
                        .body
                        .emit_type_equal(ir_args[0], ir_args[1], bool_ty, range);
                    return Ok((e, bool_ty));
                }
                // Evaluate concrete predicates (`is_struct`, `is_enum`, `is_optional`, `is_error`,
                // `is_pointer`, `is_tuple`) when statically closed; otherwise emit a pure
                // `TypeEqual` / `Intrinsic` node (never an impure opaque call!).
                let concrete_res = eval_args.first().copied().and_then(|t| {
                    if matches!(
                        elab.pool().view(t),
                        TermData::Rigid { .. } | TermData::Bound { .. } | TermData::DomainMarker(_)
                    ) {
                        return None;
                    }
                    match method_name.as_str() {
                        "is_struct" => Some(matches!(
                            elab.pool().view(t),
                            TermData::Nominal { decl, .. }
                                if elab.pt.fcu.decls.meta(decl).is_some_and(|m| matches!(
                                    m.kind,
                                    DeclKind::Struct | DeclKind::SyntheticStruct
                                ))
                        )),
                        "is_enum" => Some(matches!(
                            elab.pool().view(t),
                            TermData::Nominal { decl, .. }
                                if elab.pt.fcu.decls.meta(decl).is_some_and(|m| matches!(
                                    m.kind,
                                    DeclKind::Enum | DeclKind::SyntheticEnum
                                ))
                        )),
                        "is_optional" => Some(matches!(elab.pool().view(t), TermData::Optional(_))),
                        "is_error" => Some(matches!(
                            elab.pool().view(t),
                            TermData::ErrorResult { .. } | TermData::DeferredErrorResult { .. }
                        )),
                        "is_pointer" => Some(matches!(elab.pool().view(t), TermData::Pointer(_))),
                        "is_tuple" => Some(matches!(
                            elab.pool().view(t),
                            TermData::Tuple(_) | TermData::NormalForm { .. }
                        )),
                        "is_record" | "is_anonymous_record" => {
                            Some(matches!(elab.pool().view(t), TermData::Record(_)))
                        }
                        "has_field" => {
                            let field_sym = eval_args
                                .get(1)
                                .and_then(|&f| match elab.pool().view(f) {
                                    TermData::ValSymbol(s) => Some(s),
                                    _ => None,
                                })
                                .or_else(|| {
                                    args.get(1).and_then(|a| {
                                        let ae = match a {
                                            OwnedArg::Positional(e)
                                            | OwnedArg::Named(_, e)
                                            | OwnedArg::Implicit(e)
                                            | OwnedArg::Expand(e)
                                            | OwnedArg::PostLambda(e) => *e,
                                        };
                                        match &file.expr(ae).kind {
                                            OwnedExprKind::Lit(OwnedLit::Symbol(s)) => {
                                                Some(elab.intern_sym(s))
                                            }
                                            _ => None,
                                        }
                                    })
                                });
                            let fsym = field_sym?;
                            let fname = elab.pool().try_sym_str(fsym);
                            match elab.pool().view(t) {
                                TermData::Record(entries) => {
                                    Some(entries.into_iter().any(|(ns, _)| {
                                        ns == fsym
                                            || (fname.is_some()
                                                && elab.pool().try_sym_str(ns) == fname)
                                    }))
                                }
                                TermData::Nominal { decl, .. } => {
                                    if let Ok(hdr) = elab.pt.ensure_nominal_header(decl, exec) {
                                        let words = elab.pool().extra_slice(hdr.fields);
                                        Some(words.chunks_exact(2).any(|chunk| {
                                            let ns = fcu::SymId(chunk[0]);
                                            ns == fsym
                                                || (fname.is_some()
                                                    && elab.pool().try_sym_str(ns) == fname)
                                        }))
                                    } else {
                                        None
                                    }
                                }
                                _ => Some(false),
                            }
                        }
                        _ => None,
                    }
                });
                if let Some(b) = concrete_res {
                    let e = elab.body.emit_lit_bool(b, bool_ty, range);
                    return Ok((e, bool_ty));
                }
                let pred_sym = elab.intern_sym(&format!("type_predicate_{method_name}"));
                let e = elab.body.emit_intrinsic(
                    DeclId(u32::MAX - 1),
                    0x2000_0000 | pred_sym.0,
                    None,
                    &ir_args,
                    bool_ty,
                    range,
                );
                return Ok((e, bool_ty));
            }
        }

        // 1a. Type-level receiver: `Type.align_of(T)`, `Layout.new(...)`, `Self.of()`, `Enum.Variant(...)`,
        // or hierarchical enum sub-group variant constructor `Enum.group.variant(...)`.
        let mut resolved_type_recv = try_eval_type_receiver(exec, elab, file, *recv_id)?;
        let mut effective_method_sym = method_sym;
        let mut effective_method_name = method_name.clone();
        if resolved_type_recv.is_none()
            && matches!(&file.expr(*recv_id).kind, OwnedExprKind::Projection(..))
        {
            let mut segs: Vec<String> = vec![method_name.clone()];
            let mut cur = *recv_id;
            while let OwnedExprKind::Projection(inner, seg) = &file.expr(cur).kind {
                segs.push(seg.clone());
                cur = *inner;
            }
            if let Some(root_ty) = try_eval_type_receiver(exec, elab, file, cur)?
                && matches!(elab.pool().view(root_ty), TermData::Nominal { .. })
            {
                segs.reverse();
                let full_name = segs.join(".");
                effective_method_sym = elab.intern_sym(&full_name);
                effective_method_name = full_name;
                resolved_type_recv = Some(root_ty);
            }
        }
        if let Some(target_ty) = resolved_type_recv {
            let method_sym = effective_method_sym;
            let method_name = effective_method_name;
            // Builtin `Type.*` layout & reflection queries (`Type.size_of`, `Type.align_of`, etc.).
            if target_ty == TermId::TYPE {
                if let Some((variant_id, res_core)) = match method_name.as_str() {
                    "size_of" => {
                        Some((comptime_vm::comptime_intrinsic::TYPE_SIZE_OF, TermId::USIZE))
                    }
                    "align_of" => Some((
                        comptime_vm::comptime_intrinsic::TYPE_ALIGN_OF,
                        TermId::USIZE,
                    )),
                    "stride_of" => Some((
                        comptime_vm::comptime_intrinsic::TYPE_STRIDE_OF,
                        TermId::USIZE,
                    )),
                    "bit_width_of" => Some((
                        comptime_vm::comptime_intrinsic::TYPE_BIT_WIDTH_OF,
                        TermId::USIZE,
                    )),
                    "field_offset_of" => Some((
                        comptime_vm::comptime_intrinsic::TYPE_FIELD_OFFSET_OF,
                        TermId::USIZE,
                    )),
                    "variant_tag_offset_of" => Some((
                        comptime_vm::comptime_intrinsic::TYPE_VARIANT_TAG_OFFSET_OF,
                        TermId::USIZE,
                    )),
                    "has_niche" => Some((
                        comptime_vm::comptime_intrinsic::TYPE_HAS_NICHE,
                        TermId::BOOL,
                    )),
                    "needs_drop" => Some((
                        comptime_vm::comptime_intrinsic::TYPE_NEEDS_DROP,
                        TermId::BOOL,
                    )),
                    "of" => Some((comptime_vm::comptime_intrinsic::TYPE_OF, TermId::TYPE)),
                    _ => None,
                } {
                    let mut ir_inputs = SmallVec::<[ExprId; 2]>::new();
                    for a in args {
                        let ae = match a {
                            OwnedArg::Positional(e)
                            | OwnedArg::Named(_, e)
                            | OwnedArg::Implicit(e)
                            | OwnedArg::Expand(e)
                            | OwnedArg::PostLambda(e) => *e,
                        };
                        let (ir_a, _) = elaborate_expr(exec, elab, file, ae, None)?;
                        ir_inputs.push(ir_a);
                    }
                    let res_ty = TypeRef::from_closed(res_core);
                    let e = elab.body.emit_intrinsic(
                        DeclId(0),
                        variant_id,
                        None,
                        &ir_inputs,
                        res_ty,
                        range,
                    );
                    if let Some(exp) = expected {
                        unify_expected(elab, res_ty, exp, span)?;
                    }
                    return Ok((e, res_ty));
                }
            }

            // Check enum tuple/struct variant constructor first!
            if let TermData::Nominal {
                decl: enum_decl,
                args: enum_args,
            } = elab.pool().view(target_ty)
            {
                let enum_args_vec: SmallVec<[TermId; 8]> = enum_args.into_iter().collect();
                if let Ok(hdr) = elab.pt.ensure_nominal_header(enum_decl, exec).copied() {
                    if matches!(hdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum) {
                        let variants = decode_nominal_variants(elab.pool(), hdr.variants);
                        if let Some((v_idx, variant)) = variants
                            .iter()
                            .enumerate()
                            .find(|(_, v)| v.name == method_sym)
                        {
                            let has_named = args.iter().any(|a| matches!(a, OwnedArg::Named(..)));
                            let mut payload_exprs = SmallVec::<[ExprId; 4]>::with_capacity(
                                variant.fields.len().max(args.len()),
                            );
                            if has_named && !variant.fields.is_empty() {
                                for f in &variant.fields {
                                    let fname = elab.pool().sym_str(f.name).to_string();
                                    let f_exp = {
                                        let inst_ty = if enum_args_vec.is_empty() {
                                            f.ty
                                        } else {
                                            subst_term(
                                                elab.pool(),
                                                elab.tid(),
                                                f.ty,
                                                0,
                                                &enum_args_vec,
                                            )
                                        };
                                        TypeRef::from_closed(inst_ty)
                                    };
                                    if let Some(ae) = args.iter().find_map(|a| match a {
                                        OwnedArg::Named(n, e) if *n == fname => Some(*e),
                                        _ => None,
                                    }) {
                                        let (ir_a, fty) =
                                            elaborate_expr(exec, elab, file, ae, Some(f_exp))?;
                                        let (ir_a, _) = coerce_to_expected_wrapper(
                                            elab,
                                            ir_a,
                                            fty,
                                            Some(f_exp),
                                            range,
                                        );
                                        payload_exprs.push(ir_a);
                                    }
                                }
                            } else {
                                for (ai, a) in args.iter().enumerate() {
                                    let ae = match a {
                                        OwnedArg::Positional(e)
                                        | OwnedArg::Named(_, e)
                                        | OwnedArg::Implicit(e)
                                        | OwnedArg::Expand(e)
                                        | OwnedArg::PostLambda(e) => *e,
                                    };
                                    let f_exp = variant.fields.get(ai).map(|f| {
                                        let inst_ty = if enum_args_vec.is_empty() {
                                            f.ty
                                        } else {
                                            subst_term(
                                                elab.pool(),
                                                elab.tid(),
                                                f.ty,
                                                0,
                                                &enum_args_vec,
                                            )
                                        };
                                        TypeRef::from_closed(inst_ty)
                                    });
                                    let (ir_a, fty) = elaborate_expr(exec, elab, file, ae, f_exp)?;
                                    let (ir_a, _) =
                                        coerce_to_expected_wrapper(elab, ir_a, fty, f_exp, range);
                                    payload_exprs.push(ir_a);
                                }
                            }
                            let res_ty = TypeRef::from_closed(target_ty);
                            let e = elab.body.emit_variant(
                                enum_decl,
                                v_idx as u32,
                                &payload_exprs,
                                res_ty,
                                range,
                            );
                            return Ok((e, res_ty));
                        }
                    }
                }
            }

            let target_inf = elab.inf.frozen(TypeRef::from_closed(target_ty));
            let inherent = resolve_inherent_members(elab.pt, &elab.inf, target_inf, method_sym);
            let inherent_method = select_inherent_member(exec, elab, &inherent, target_ty);
            // Builtin safe & pure checked constructor `PatternEnum.try_from(raw) -> ?PatternEnum`
            // for discrete-tag / bit-pattern enums (higher priority than blanket `TryFrom` trait,
            // lower priority than an explicit inherent `impl E { fn try_from(...) }`).
            if inherent_method.is_none()
                && method_name == "try_from"
                && args.len() == 1
                && let TermData::Nominal {
                    decl: enum_decl, ..
                } = elab.pool().view(target_ty)
            {
                let _ = elab.pt.ensure_nominal_header(enum_decl, exec);
                if let Some(pe) = elab.pt.fcu.pattern_enums.read().get(&enum_decl).cloned() {
                    let arg_hir = match args[0] {
                        OwnedArg::Positional(e)
                        | OwnedArg::Named(_, e)
                        | OwnedArg::Implicit(e)
                        | OwnedArg::Expand(e)
                        | OwnedArg::PostLambda(e) => e,
                    };
                    let arg_expected = match pe.bit_width {
                        8 => Some(TypeRef::from_closed(TermId::U8)),
                        16 => Some(TypeRef::from_closed(TermId::U16)),
                        32 => Some(TypeRef::from_closed(TermId::U32)),
                        64 => Some(TypeRef::from_closed(TermId::U64)),
                        128 => Some(TypeRef::from_closed(TermId::U128)),
                        w if w > 0 => Some(TypeRef::from_closed(
                            elab.pool()
                                .intern_term(elab.tid(), &TermKey::Primitive(Primitive::BitVec(w))),
                        )),
                        _ => None,
                    };
                    let (raw_e, raw_ty) = elaborate_expr(exec, elab, file, arg_hir, arg_expected)?;
                    let raw_ok = raw_ty.core == TermId::ANY_TYPE
                        || is_integer_type(elab.pool(), raw_ty.core)
                        || matches!(
                            elab.pool().view(raw_ty.core),
                            TermData::Primitive(Primitive::BitVec(_))
                                | TermData::Bound { .. }
                                | TermData::Rigid { .. }
                        );
                    if !raw_ok && !elab.undo.in_speculative_probe() {
                        let src_str = elab.format_type_ref(raw_ty);
                        let dst_str = elab.format_term(target_ty);
                        let diag = elab.emit_error(
                            span,
                            Some(2269),
                            format!(
                                "invalid argument to `{dst_str}.try_from(...)`: expected integer or bitvec, found `{src_str}`"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                    let enum_tr = TypeRef::from_closed(target_ty);
                    let conv_e = elab.body.emit_unary_conv(
                        body_ir::UnaryConvOp::PrimitiveConvert,
                        raw_e,
                        enum_tr,
                        range,
                    );
                    let opt_core = elab
                        .pool()
                        .intern_term(elab.tid(), &TermKey::Optional(target_ty));
                    let opt_tr = TypeRef::from_closed(opt_core);
                    if pe.is_exhaustive() {
                        let present_e = elab.body.emit_optional_present(conv_e, opt_tr, range);
                        if let Some(exp) = expected {
                            unify_expected(elab, opt_tr, exp, span)?;
                        }
                        return Ok((present_e, opt_tr));
                    }
                    let tmp_loc = elab.alloc_local(
                        enum_tr,
                        LocalSlotFlags::SYNTHETIC,
                        u32::MAX,
                        OptSymId::NONE,
                    );
                    let tmp_let = elab.body.emit_let(
                        tmp_loc,
                        conv_e,
                        TypeRef::from_closed(TermId::VOID),
                        range,
                    );
                    let scrut_e = elab.body.emit_local(tmp_loc, enum_tr, range);
                    let mut ir_arms = SmallVec::<[MatchArmRef; 8]>::with_capacity(
                        pe.variants.len().saturating_add(1),
                    );
                    for (vi, vspec) in pe.variants.iter().enumerate() {
                        let wilds: SmallVec<[body_ir::PatId; 4]> = (0..vspec.fields.len())
                            .map(|_| elab.body.pat_wild(range))
                            .collect();
                        let vpat = elab.body.pat_variant(enum_decl, vi as u32, &wilds, range);
                        let ok_val = elab.body.emit_local(tmp_loc, enum_tr, range);
                        let present_e = elab.body.emit_optional_present(ok_val, opt_tr, range);
                        ir_arms.push(MatchArmRef {
                            pattern: vpat,
                            guard: ExprId::NONE,
                            body: present_e,
                        });
                    }
                    let wild_pat = elab.body.pat_wild(range);
                    let absent_e = elab.body.emit_optional_absent(opt_tr, range);
                    ir_arms.push(MatchArmRef {
                        pattern: wild_pat,
                        guard: ExprId::NONE,
                        body: absent_e,
                    });
                    let match_e = elab.body.emit_match(
                        scrut_e,
                        body_ir::MatchPlanIdx::NONE,
                        &ir_arms,
                        opt_tr,
                        range,
                    );
                    let blk_e = elab.body.emit_block(&[tmp_let], match_e, opt_tr, range);
                    if let Some(exp) = expected {
                        unify_expected(elab, opt_tr, exp, span)?;
                    }
                    return Ok((blk_e, opt_tr));
                }
            }
            let mut target_method = inherent_method
                .or_else(|| find_trait_method_for_receiver(exec, elab, target_inf, method_sym));
            // Lexical capability lookup for generic type parameters (`T.decode_json_raw(...)`
            // where `requires T :- JsonDecode`): resolve associated methods on bounded traits!
            let mut rigid_self_override: Option<TermId> = None;
            if target_method.is_none()
                && matches!(elab.pool().view(target_ty), TermData::Rigid { .. })
            {
                if let Ok(owner_sig) = elab.pt.ensure_decl_sig(elab.owner_decl, exec).copied() {
                    let rigids: SmallVec<[TermId; 8]> =
                        elab.clause_scope.iter().map(|c| c.2).collect();
                    let caps = fcu_tyres::decode_clauses(elab.pool(), owner_sig.capabilities);
                    for cap in caps {
                        if let fcu_tyres::ClauseItem::TraitBound {
                            subject, trait_id, ..
                        } = cap
                        {
                            let inst_subj = if rigids.is_empty() {
                                subject
                            } else {
                                subst_term(elab.pool(), elab.tid(), subject, 0, &rigids)
                            };
                            if inst_subj == target_ty {
                                if let Some(m) = find_member_in_trait_hierarchy(
                                    exec, elab.pt, trait_id, method_sym, 0,
                                ) {
                                    target_method = Some(m);
                                    rigid_self_override = Some(target_ty);
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            if let Some(method_decl) = target_method {
                // Separate positional vs named arguments on the type receiver
                // (e.g. `SoaVec<Particle, .A = ArenaAllocator, .allocator = arena.ref>.new()`):
                // - Positional receiver args populate leading `combined_clauses` (NEVER defaulted trailing params).
                // - Named receiver args (like `.A = ...`, `.allocator = arena.ref`) are forwarded into
                //   `combined_named_clauses` so runtime `quote` parameters capture live `RuntimeAtom::local`
                //   identities and physical `env_arg_exprs`!
                // - Blanket impl methods (`impl SoaRecord for T where T`) bind their clause param 0 to `target_ty`.
                let recv_hir_args: &[OwnedArg] = match &file.expr(*recv_id).kind {
                    OwnedExprKind::NFApplication(_, rargs)
                    | OwnedExprKind::Application(_, rargs) => rargs.as_slice(),
                    OwnedExprKind::Path { segments, .. } => {
                        segments.last().map_or(&[], |s| s.args.as_slice())
                    }
                    _ => &[],
                };
                let mut positional_recv_count = 0usize;
                let mut combined_named_clauses: SmallVec<[(&str, OwnedExprId); 4]> =
                    SmallVec::new();
                for ra in recv_hir_args {
                    match ra {
                        OwnedArg::Named(n, e) => combined_named_clauses.push((n.as_str(), *e)),
                        _ => positional_recv_count += 1,
                    }
                }
                combined_named_clauses.extend_from_slice(&explicit_named_clauses);

                let mut combined_clauses: SmallVec<[TermId; 4]> = SmallVec::new();
                let mut fallback_clauses: SmallVec<[TermId; 4]> = SmallVec::new();
                let method_parent = elab
                    .pt
                    .fcu
                    .decls
                    .meta(method_decl)
                    .and_then(|m| m.parent.get());
                let is_blanket_impl = method_parent
                    .and_then(|mp| elab.pt.ensure_impl_header(mp, exec).ok())
                    .is_some_and(|hdr| {
                        matches!(
                            elab.pool().view(hdr.subject),
                            TermData::Bound { index: 0, .. }
                        )
                    });
                let is_trait_method = method_parent
                    .and_then(|mp| elab.pt.fcu.decls.meta(mp))
                    .is_some_and(|m| m.kind == DeclKind::Trait);
                let is_deriver_method = method_parent
                    .and_then(|mp| elab.pt.fcu.decls.meta(mp))
                    .is_some_and(|m| m.kind == DeclKind::CodeGenerator);
                if is_trait_method && rigid_self_override.is_none() {
                    rigid_self_override = Some(target_ty);
                }
                if is_blanket_impl || is_deriver_method {
                    combined_clauses.push(target_ty);
                } else if let Some(impl_hdr) = method_parent
                    .and_then(|mp| elab.pt.ensure_impl_header(mp, exec).ok())
                    .copied()
                {
                    let mut matched: SmallVec<[TermId; 8]> = SmallVec::new();
                    let matched_impl = crate::sigs::match_impl_subject_pattern_sigs(
                        elab.pool(),
                        impl_hdr.subject,
                        target_ty,
                        &mut matched,
                    );
                    if matched_impl && !matched.is_empty() {
                        if matches!(
                            elab.pool().view(target_ty),
                            TermData::Nominal { .. } | TermData::NormalForm { .. }
                        ) && !combined_named_clauses.is_empty()
                        {
                            let take_n = positional_recv_count.min(matched.len());
                            combined_clauses.extend_from_slice(&matched[..take_n]);
                            fallback_clauses.extend_from_slice(&matched);
                        } else {
                            // Bind all matched impl params directly when no named receiver overrides
                            // need to supersede defaulted clauses (`T.decode_json_raw(...)`, `?T`, etc.)!
                            combined_clauses.extend_from_slice(&matched);
                            fallback_clauses.extend_from_slice(&matched);
                        }
                    } else if !matched_impl
                        && matches!(
                            elab.pool().view(target_ty),
                            TermData::Nominal { .. } | TermData::NormalForm { .. }
                        )
                    {
                        let nom_args =
                            crate::sigs::extract_subject_clause_args(elab.pool(), target_ty);
                        let take_n = positional_recv_count.min(nom_args.len());
                        combined_clauses.extend_from_slice(&nom_args[..take_n]);
                        fallback_clauses.extend_from_slice(&nom_args);
                    }
                } else if matches!(
                    elab.pool().view(target_ty),
                    TermData::Nominal { .. } | TermData::NormalForm { .. }
                ) {
                    let nom_args = crate::sigs::extract_subject_clause_args(elab.pool(), target_ty);
                    let take_n = positional_recv_count.min(nom_args.len());
                    combined_clauses.extend_from_slice(&nom_args[..take_n]);
                    fallback_clauses.extend_from_slice(&nom_args);
                }
                combined_clauses.extend_from_slice(&explicit_clause_terms);
                return finish_decl_call_full(
                    exec,
                    elab,
                    file,
                    method_decl,
                    Vec::new(),
                    &combined_clauses,
                    &combined_named_clauses,
                    &fallback_clauses,
                    &carried_env_hir,
                    args,
                    expected,
                    rigid_self_override,
                    span,
                );
            }
        }

        // 1b. Value-level trait-disambiguation receiver: `recv.as(Trait).method(args...)`!
        // In HIR, `recv.as(Trait)` lowers to `OwnedExprKind::Cast(inner, trait_expr)` (or
        // `DynCast` / `Application(Projection(inner, "as"), [trait_expr])`).
        // Preserves `recv`'s concrete expression & type (borrowing `recv` directly for `*self`
        // without creating a by-value `UnaryConv` temporary, and binding `Self = recv_ty`!).
        let as_trait_parts: Option<(OwnedExprId, OwnedExprId)> = match &file.expr(*recv_id).kind {
            OwnedExprKind::Cast(inner_recv_id, trait_expr)
            | OwnedExprKind::DynCast(inner_recv_id, trait_expr) => {
                Some((*inner_recv_id, *trait_expr))
            }
            OwnedExprKind::Application(as_callee, as_args) if as_args.len() == 1 => {
                if let (
                    OwnedExprKind::Projection(inner_recv_id, as_name),
                    OwnedArg::Positional(trait_expr),
                ) = (&file.expr(*as_callee).kind, &as_args[0])
                {
                    if as_name == "as" {
                        Some((*inner_recv_id, *trait_expr))
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some((inner_recv_id, trait_expr)) = as_trait_parts {
            let scope = current_type_scope(elab);
            if let Ok(trait_ty) = eval_type_expr(exec, elab.pt, file, trait_expr, &scope) {
                if let TermData::TraitObject {
                    interface: trait_decl,
                    args: trait_args,
                } = elab.pool().view(trait_ty)
                {
                    let trait_args_vec: SmallVec<[TermId; 4]> = trait_args.into_iter().collect();
                    let (inner_e, inner_ty) =
                        elaborate_expr(exec, elab, file, inner_recv_id, None)?;
                    let mut search_ty = inner_ty.core;
                    let mut target_method = None;
                    for _ in 0..4 {
                        let search_inf = elab.inf.frozen(TypeRef::from_closed(search_ty));
                        let phase = if elab.modal.contains(UnitModalFlags::IN_COMPTIME) {
                            QueryPhase::Comptime
                        } else {
                            QueryPhase::Runtime
                        };
                        let qctx = ImplQueryContext::new(
                            &elab.local_impl_overlay,
                            &elab.mounted_named_impls,
                        );
                        let mut world = FcuPtcWorld::new(elab.pt.fcu);
                        let mut ptc_adapter = FcuPtcAdapter::new(&elab.ptc, &mut world, elab.tid());
                        let mut budget = TyBudget::default();
                        let trait_args_inf: SmallVec<[semantic_pool::InferTermId; 4]> =
                            trait_args_vec
                                .iter()
                                .map(|&t| elab.inf.frozen(TypeRef::from_closed(t)))
                                .collect();
                        if let ImplSelection::Selected(s) = select_impl_driving(
                            elab.pt,
                            exec,
                            &mut elab.inf,
                            &qctx,
                            &elab.capabilities,
                            trait_decl,
                            search_inf,
                            &trait_args_inf,
                            phase,
                            &mut ptc_adapter,
                            &mut budget,
                        ) {
                            if let Ok(hdr) = elab.pt.ensure_impl_header(s.impl_decl, exec) {
                                let methods = decode_decl_slice(elab.pool(), hdr.methods);
                                for m_decl in methods {
                                    if elab
                                        .pt
                                        .fcu
                                        .decls
                                        .meta(m_decl)
                                        .is_some_and(|m| m.name == method_sym)
                                    {
                                        target_method = Some(m_decl);
                                        break;
                                    }
                                }
                            }
                        }
                        if target_method.is_some() {
                            break;
                        }
                        match elab.pool().view(search_ty) {
                            TermData::Pointer(inner) | TermData::Lift(inner) => {
                                search_ty = inner;
                            }
                            _ => break,
                        }
                    }
                    if target_method.is_none() {
                        // Verify the receiver actually satisfies `trait_decl` (via lexical `where`
                        // capability, `dyn Trait`, or global impl) before falling back to trait def!
                        let subj_for_check = search_ty;
                        let is_self_dyn = matches!(
                            elab.pool().view(subj_for_check),
                            TermData::TraitObject { interface, .. } if interface == trait_decl
                        ) || matches!(
                            elab.pool().view(subj_for_check),
                            TermData::Rigid { decl, .. } if decl == trait_decl
                        );
                        if !elab.undo.in_speculative_probe()
                            && !is_self_dyn
                            && subj_for_check != TermId::ANY_TYPE
                            && matches!(
                                elab.pool().view(subj_for_check),
                                TermData::Rigid { .. } | TermData::Bound { .. }
                            )
                        {
                            let phase = if elab.modal.contains(UnitModalFlags::IN_COMPTIME) {
                                QueryPhase::Comptime
                            } else {
                                QueryPhase::Runtime
                            };
                            let qctx = ImplQueryContext::new(
                                &elab.local_impl_overlay,
                                &elab.mounted_named_impls,
                            );
                            let mut world = FcuPtcWorld::new(elab.pt.fcu);
                            let mut adapter = FcuPtcAdapter::new(&elab.ptc, &mut world, elab.tid());
                            let mut budget = TyBudget::default();
                            let goal = fcu_tyres::TraitGoal::new(
                                TypeRef::from_closed(subj_for_check),
                                trait_decl,
                                trait_args_vec.clone(),
                                phase,
                            );
                            let outcome = fcu_tyres::discharge_trait_goal(
                                elab.pt,
                                Some(exec),
                                &qctx,
                                &elab.capabilities,
                                &goal,
                                &mut adapter,
                                &mut budget,
                            );
                            if matches!(outcome, fcu_tyres::CapabilityOutcome::Unsatisfied) {
                                let subj_str = elab.format_term(subj_for_check);
                                let trait_name = elab
                                    .pt
                                    .fcu
                                    .decls
                                    .meta(trait_decl)
                                    .map(|m| elab.pool().sym_str(m.name).to_string())
                                    .unwrap_or_else(|| format!("trait#{}", trait_decl.0));
                                let diag = elab.emit_error(
                                    span,
                                    Some(2237),
                                    format!(
                                        "trait bound not satisfied: `{subj_str}` does not implement `{trait_name}`"
                                    ),
                                );
                                return Err(ElabError::Failed(diag));
                            }
                        }
                        target_method = find_member_in_trait_hierarchy(
                            exec, elab.pt, trait_decl, method_sym, 0,
                        );
                    }
                    if let Some(method_decl) = target_method {
                        let (adapted_e, adapted_ty) = adapt_method_receiver(
                            exec,
                            elab,
                            method_decl,
                            inner_e,
                            inner_ty,
                            range,
                        );
                        let mut full_args = Vec::with_capacity(1 + args.len());
                        full_args.push((adapted_e, adapted_ty));
                        let mut combined_clauses: SmallVec<[TermId; 4]> = SmallVec::new();
                        let method_parent = elab
                            .pt
                            .fcu
                            .decls
                            .meta(method_decl)
                            .and_then(|m| m.parent.get());
                        let is_trait_member = method_parent.is_some_and(|mp| {
                            elab.pt
                                .fcu
                                .decls
                                .meta(mp)
                                .is_some_and(|m| m.kind == DeclKind::Trait)
                        });
                        let is_deriver_member = method_parent.is_some_and(|mp| {
                            elab.pt
                                .fcu
                                .decls
                                .meta(mp)
                                .is_some_and(|m| m.kind == DeclKind::CodeGenerator)
                        });
                        if is_trait_member {
                            combined_clauses.extend_from_slice(&trait_args_vec);
                            combined_clauses.extend_from_slice(&explicit_clause_terms);
                        } else if is_deriver_member {
                            combined_clauses.push(search_ty);
                            combined_clauses.extend_from_slice(&explicit_clause_terms);
                        } else if !explicit_clause_terms.is_empty() {
                            if let Some(mp) = method_parent {
                                if let Ok(imp_hdr) = elab.pt.ensure_impl_header(mp, exec) {
                                    let impl_param_count =
                                        decode_param_decls(elab.pool(), imp_hdr.type_params).len();
                                    for _ in 0..impl_param_count {
                                        combined_clauses.push(TermId::ANY_TYPE);
                                    }
                                }
                            }
                            combined_clauses.extend_from_slice(&explicit_clause_terms);
                        }
                        return finish_decl_call(
                            exec,
                            elab,
                            file,
                            method_decl,
                            full_args,
                            &combined_clauses,
                            args,
                            expected,
                            span,
                        );
                    } else if !elab.undo.in_speculative_probe() {
                        let trait_name = elab
                            .pt
                            .fcu
                            .decls
                            .meta(trait_decl)
                            .map(|m| elab.pool().sym_str(m.name).to_string())
                            .unwrap_or_else(|| format!("trait#{}", trait_decl.0));
                        let diag = elab.emit_error(
                            span,
                            Some(2266),
                            format!("trait `{trait_name}` has no method `{method_name}`"),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
            }
        }

        // 1c. Value-level receiver: `receiver.method(args...)` with auto-deref search & auto-ref/deref adaptation.
        let (recv_e, recv_ty) = elaborate_expr(exec, elab, file, *recv_id, None)?;
        let mut search_ty = recv_ty.core;
        let mut target_method = None;
        for _ in 0..4 {
            // Inside a trait default method, `Self` is `Rigid { decl: trait_decl }`: resolve
            // sibling & supertrait methods directly on `trait_decl`!
            if let TermData::Rigid {
                decl: trait_decl, ..
            } = elab.pool().view(search_ty)
            {
                if elab
                    .pt
                    .fcu
                    .decls
                    .meta(trait_decl)
                    .is_some_and(|m| m.kind == DeclKind::Trait)
                {
                    if let Some(m) =
                        find_member_in_trait_hierarchy(exec, elab.pt, trait_decl, method_sym, 0)
                    {
                        target_method = Some(m);
                        break;
                    }
                }
            }
            // Prefer sibling methods in the enclosing `impl` block when the receiver matches `Self`
            // (so e.g. `self.leading_zeros()` inside `impl BitVec<2>` picks `BitVec<2>.leading_zeros`,
            // not a sibling width's `BitVec<1>.leading_zeros` or an unresolved dynamic call!).
            if let Some(parent_impl) = elab
                .pt
                .fcu
                .decls
                .meta(elab.owner_decl)
                .and_then(|m| m.parent.get())
            {
                if let Ok(impl_hdr) = elab.pt.ensure_impl_header(parent_impl, exec).copied() {
                    let mut matched_subj: SmallVec<[TermId; 8]> = SmallVec::new();
                    if impl_hdr.subject == search_ty
                        || crate::sigs::match_impl_subject_pattern_sigs(
                            elab.pool(),
                            impl_hdr.subject,
                            search_ty,
                            &mut matched_subj,
                        )
                    {
                        if let Some(&sibling) = elab
                            .pool()
                            .extra_slice(impl_hdr.methods)
                            .iter()
                            .map(|&raw| DeclId(raw))
                            .find(|&md| {
                                elab.pt
                                    .fcu
                                    .decls
                                    .meta(md)
                                    .is_some_and(|m| m.name == method_sym)
                            })
                            .as_ref()
                        {
                            target_method = Some(sibling);
                            break;
                        }
                    }
                }
            }
            if let TermData::TraitObject { interface, .. } = elab.pool().view(search_ty) {
                if let Some(m) =
                    find_member_in_trait_hierarchy(exec, elab.pt, interface, method_sym, 0)
                {
                    target_method = Some(m);
                    break;
                }
            }
            let search_inf = elab.inf.frozen(TypeRef::from_closed(search_ty));
            let inherent = resolve_inherent_members(elab.pt, &elab.inf, search_inf, method_sym);
            if let Some(m) = select_inherent_member(exec, elab, &inherent, search_ty) {
                target_method = Some(m);
                break;
            }
            if let Some(m) = find_trait_method_for_receiver(exec, elab, search_inf, method_sym) {
                target_method = Some(m);
                break;
            }
            // Lexical capability lookup for generic / bounded value receivers
            // (`err.eq(target)` where `requires E :- Eq`, `value.encode_json(...)` where
            // `requires T :- JsonEncode`, `sink.write_raw_bytes(...)` where `requires S :- JsonSink`):
            if let Ok(owner_sig) = elab.pt.ensure_decl_sig(elab.owner_decl, exec).copied() {
                let rigids: SmallVec<[TermId; 8]> = elab.clause_scope.iter().map(|c| c.2).collect();
                let caps = fcu_tyres::decode_clauses(elab.pool(), owner_sig.capabilities);
                for cap in caps {
                    if let fcu_tyres::ClauseItem::TraitBound {
                        subject, trait_id, ..
                    } = cap
                    {
                        let inst_subj = if rigids.is_empty() {
                            subject
                        } else {
                            subst_term(elab.pool(), elab.tid(), subject, 0, &rigids)
                        };
                        if inst_subj == search_ty {
                            if let Some(m) = find_member_in_trait_hierarchy(
                                exec, elab.pt, trait_id, method_sym, 0,
                            ) {
                                target_method = Some(m);
                                break;
                            }
                        }
                    }
                }
                if target_method.is_some() {
                    break;
                }
            }
            match elab.pool().view(search_ty) {
                TermData::Pointer(inner) | TermData::Lift(inner) => search_ty = inner,
                _ => break,
            }
        }

        if let Some(method_decl) = target_method {
            let (adapted_e, adapted_ty) =
                adapt_method_receiver(exec, elab, method_decl, recv_e, recv_ty, range);
            let mut full_args = Vec::with_capacity(1 + args.len());
            full_args.push((adapted_e, adapted_ty));
            let mut combined_clauses: SmallVec<[TermId; 4]> = SmallVec::new();
            // When calling a sibling method on the same enclosing trait (`RangeBounds.contains`
            // calling `self.start_bound()`), forward the enclosing trait's clause parameters!
            let owner_parent = elab
                .pt
                .fcu
                .decls
                .meta(elab.owner_decl)
                .and_then(|m| m.parent.get());
            let method_parent = elab
                .pt
                .fcu
                .decls
                .meta(method_decl)
                .and_then(|m| m.parent.get());
            if owner_parent.is_some()
                && owner_parent == method_parent
                && elab
                    .pt
                    .fcu
                    .decls
                    .meta(owner_parent.unwrap())
                    .is_some_and(|m| m.kind == DeclKind::Trait)
            {
                if let Ok(tr_hdr) = elab.pt.ensure_trait_header(owner_parent.unwrap(), exec) {
                    let tr_param_count = decode_param_decls(elab.pool(), tr_hdr.type_params).len();
                    for cp in elab.clause_scope.iter().take(tr_param_count) {
                        combined_clauses.push(cp.2);
                    }
                }
            } else if !explicit_clause_terms.is_empty()
                && method_parent.is_some_and(|mp| {
                    elab.pt
                        .fcu
                        .decls
                        .meta(mp)
                        .is_some_and(|m| m.kind == DeclKind::Impl)
                })
            {
                let mp = method_parent.unwrap();
                if let Ok(imp_hdr) = elab.pt.ensure_impl_header(mp, exec) {
                    let impl_param_count =
                        decode_param_decls(elab.pool(), imp_hdr.type_params).len();
                    if impl_param_count > 0 {
                        let recv_inner = match elab.pool().view(adapted_ty.core) {
                            TermData::Pointer(inner) => inner,
                            _ => adapted_ty.core,
                        };
                        let recv_args: SmallVec<[TermId; 8]> = match elab.pool().view(recv_inner) {
                            TermData::Nominal { args, .. } | TermData::NormalForm { args, .. } => {
                                args.into_iter().collect()
                            }
                            _ => SmallVec::new(),
                        };
                        if recv_args.len() == impl_param_count {
                            for &ra in &recv_args {
                                if matches!(
                                    elab.pool().view(ra),
                                    TermData::Hole {
                                        sort: Sort::Runtime,
                                        ..
                                    }
                                ) {
                                    // Leave runtime `Hole` unsolved here so `pre_args[0]` unification
                                    // solves it WITH `adapted_ty.env` intact!
                                    combined_clauses.push(TermId::ANY_TYPE);
                                } else {
                                    combined_clauses.push(ra);
                                }
                            }
                        } else {
                            for _ in 0..impl_param_count {
                                combined_clauses.push(TermId::ANY_TYPE);
                            }
                        }
                    }
                }
            }
            combined_clauses.extend_from_slice(&explicit_clause_terms);
            return finish_decl_call_full(
                exec,
                elab,
                file,
                method_decl,
                full_args,
                &combined_clauses,
                &explicit_named_clauses,
                &[],
                &carried_env_hir,
                args,
                expected,
                None,
                span,
            );
        }

        // Builtin primitive / bitvec conversion `.as(TargetTy)`!
        if method_name == "as" && args.len() == 1 {
            if let OwnedArg::Positional(ty_expr) = args[0] {
                let scope = current_type_scope(elab);
                if let Ok(target_core) = eval_type_expr(exec, elab.pt, file, ty_expr, &scope) {
                    let target_ty = TypeRef::from_closed(target_core);
                    if !is_in_unsafe_or_exempt(elab)
                        && recv_ty.core != TermId::ANY_TYPE
                        && (matches!(elab.pool().view(recv_ty.core), TermData::Pointer(_))
                            || matches!(elab.pool().view(target_ty.core), TermData::Pointer(_)))
                    {
                        let src_str = elab.format_type_ref(recv_ty);
                        let dst_str = elab.format_type_ref(target_ty);
                        let diag = elab.emit_error(
                            span,
                            Some(2263),
                            format!(
                                "pointer cast `{src_str}.as({dst_str})` requires an `unsafe` function or block"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                    if let TermData::Nominal { decl, .. } = elab.pool().view(target_ty.core) {
                        let _ = elab.pt.ensure_nominal_header(decl, exec);
                    }
                    if !is_valid_as_cast(elab.pt.fcu, recv_ty.core, target_ty.core) {
                        let src_str = elab.format_type_ref(recv_ty);
                        let dst_str = elab.format_type_ref(target_ty);
                        let msg = if is_non_exhaustive_pattern_enum(elab.pt.fcu, target_ty.core) {
                            format!(
                                "invalid conversion: cannot cast `{src_str}` to non-exhaustive pattern enum `{dst_str}` with `.as(...)`; use `{dst_str}.try_from(...)`"
                            )
                        } else {
                            format!(
                                "invalid conversion: cannot cast `{src_str}` to `{dst_str}` with `.as(...)`"
                            )
                        };
                        let diag = elab.emit_error(span, Some(2269), msg);
                        return Err(ElabError::Failed(diag));
                    }
                    // Typed intrinsic call `target.Memory.raw_read'intrinsic(addr).as(T)`:
                    // attach the concrete result type directly to the intrinsic node!
                    let e = if recv_ty.core == TermId::ANY_TYPE {
                        if let body_ir::ExprView::Intrinsic {
                            family,
                            variant,
                            binding,
                            inputs,
                        } = elab.body.expr_view(recv_e)
                        {
                            let inputs_copy: SmallVec<[ExprId; 8]> = inputs.iter().collect();
                            let updated_binding = binding.map(|mut b| {
                                b.sig_term = target_ty.core;
                                b
                            });
                            elab.body.emit_intrinsic(
                                family,
                                variant,
                                updated_binding,
                                &inputs_copy,
                                target_ty,
                                range,
                            )
                        } else {
                            elab.body.emit_unary_conv(
                                body_ir::UnaryConvOp::PrimitiveConvert,
                                recv_e,
                                target_ty,
                                range,
                            )
                        }
                    } else {
                        elab.body.emit_unary_conv(
                            body_ir::UnaryConvOp::PrimitiveConvert,
                            recv_e,
                            target_ty,
                            range,
                        )
                    };
                    if let Some(exp) = expected {
                        unify_expected(elab, target_ty, exp, span)?;
                    }
                    return Ok((e, target_ty));
                }
            }
        }
    }

    // 1.5. Target intrinsic or direct builtin op call:
    // `target.Scalar.bit_and'intrinsic(a, b)` or `.enum_variant_index'builtin(ptr)`.
    if let OwnedExprKind::TakeIntrinsic(intr_expr) = &file.expr(actual_callee).kind {
        let mut ir_inputs = SmallVec::<[ExprId; 4]>::new();
        for a in args {
            let ae = match a {
                OwnedArg::Positional(e)
                | OwnedArg::Named(_, e)
                | OwnedArg::Implicit(e)
                | OwnedArg::Expand(e)
                | OwnedArg::PostLambda(e) => *e,
            };
            let (ir_a, _) = elaborate_expr(exec, elab, file, ae, None)?;
            ir_inputs.push(ir_a);
        }
        let canon_name = resolve_intrinsic_canonical_name(file, *intr_expr)
            .unwrap_or_else(|| format!("expr_{}", intr_expr.0));
        let intr_sym = elab.intern_sym(&canon_name);
        let res_ty = expected.unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE));
        let binding = body_ir::IntrinsicBinding {
            operation_id: intr_sym.0 & 0x00FF_FFFF,
            comptime: false,
            sig_kind: body_ir::IntrinsicSigKind::Concrete,
            sig_term: res_ty.core,
        };
        let e = elab.body.emit_intrinsic(
            DeclId(TARGET_INTRINSIC_FAMILY_ID),
            intr_sym.0,
            Some(binding),
            &ir_inputs,
            res_ty,
            range,
        );
        return Ok((e, res_ty));
    }
    if let OwnedExprKind::Builtin(bname) = &file.expr(actual_callee).kind {
        let mut ir_inputs = SmallVec::<[ExprId; 4]>::new();
        for a in args {
            let ae = match a {
                OwnedArg::Positional(e)
                | OwnedArg::Named(_, e)
                | OwnedArg::Implicit(e)
                | OwnedArg::Expand(e)
                | OwnedArg::PostLambda(e) => *e,
            };
            let (ir_a, _) = elaborate_expr(exec, elab, file, ae, None)?;
            ir_inputs.push(ir_a);
        }
        let bsym = elab.intern_sym(bname);
        let res_ty = expected.unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE));
        let binding = body_ir::IntrinsicBinding {
            operation_id: bsym.0 & 0x00FF_FFFF,
            comptime: false,
            sig_kind: body_ir::IntrinsicSigKind::Concrete,
            sig_term: res_ty.core,
        };
        let e = elab.body.emit_intrinsic(
            DeclId(BUILTIN_OP_FAMILY_ID),
            bsym.0,
            Some(binding),
            &ir_inputs,
            res_ty,
            range,
        );
        return Ok((e, res_ty));
    }

    // 1.6. Struct / Newtype construction (`Layout { size, alignment }`, `Self { ... }`, `Vec<T> { ... }`)!
    // Evaluate `callee_id` (NOT `actual_callee`) so explicit generic args in
    // `PathBuf<.A = A, .allocator = a> { ... }` are preserved!
    if !is_nf_app {
        if let Some(target_ty) = try_eval_type_receiver(exec, elab, file, callee_id)? {
            if let TermData::Nominal {
                decl: nom_decl,
                args: nom_args,
            } = elab.pool().view(target_ty)
            {
                if let Ok(hdr) = elab.pt.ensure_nominal_header(nom_decl, exec).copied() {
                    if matches!(
                        hdr.kind,
                        DeclKind::Struct | DeclKind::SyntheticStruct | DeclKind::Newtype
                    ) {
                        let fields = decode_nominal_fields(elab.pool(), hdr.fields);
                        let struct_name = elab
                            .pt
                            .fcu
                            .decls
                            .meta(nom_decl)
                            .map(|m| elab.pool().sym_str(m.name).to_string())
                            .unwrap_or_else(|| format!("struct#{}", nom_decl.0));
                        let struct_hir_defaults: SmallVec<[bool; 8]> = exec
                            .load_decl_hir(elab.pt.fcu, nom_decl)
                            .and_then(|(_, item)| match &item.kind {
                                crate::hir_repr::OwnedItemKind::Struct(s) => {
                                    Some(s.fields.iter().map(|f| f.default.is_some()).collect())
                                }
                                _ => None,
                            })
                            .unwrap_or_default();
                        let mut eff_args: SmallVec<[TermId; 4]> = nom_args;
                        if eff_args.is_empty() && !explicit_clause_terms.is_empty() {
                            eff_args.extend_from_slice(&explicit_clause_terms);
                        }
                        let nom_tparams = decode_param_decls(elab.pool(), hdr.type_params);
                        if eff_args.is_empty() && !nom_tparams.is_empty() {
                            if let Some(exp) = expected
                                && let TermData::Nominal {
                                    decl: ed,
                                    args: exp_args,
                                } = elab.pool().view(exp.core)
                                && ed == nom_decl
                                && !exp_args.is_empty()
                            {
                                eff_args.extend(exp_args);
                            } else {
                                eff_args.resize(nom_tparams.len(), TermId::ANY_TYPE);
                            }
                        }
                        let mut ordered_exprs: Vec<Option<OwnedExprId>> = vec![None; fields.len()];
                        let mut fallback_pos: Vec<OwnedExprId> = Vec::new();
                        let mut handled_object_arg = false;
                        if args.len() == 1 {
                            if let OwnedArg::Positional(arg0) = args[0] {
                                if let OwnedExprKind::Object(entries) = &file.expr(arg0).kind {
                                    handled_object_arg = true;
                                    for (ei, ent) in entries.iter().enumerate() {
                                        match ent {
                                            OwnedObjectEntry::Property(fname, ve, fspan) => {
                                                let fsym = elab.intern_sym(fname);
                                                if let Some(pos) =
                                                    fields.iter().position(|f| f.name == fsym)
                                                {
                                                    if ordered_exprs[pos].is_some()
                                                        && !elab.undo.in_speculative_probe()
                                                    {
                                                        let diag = elab.emit_error(
                                                            *fspan,
                                                            Some(2270),
                                                            format!(
                                                                "duplicate field `{fname}` in struct `{struct_name}`"
                                                            ),
                                                        );
                                                        return Err(ElabError::Failed(diag));
                                                    }
                                                    ordered_exprs[pos] = Some(*ve);
                                                } else if !elab.undo.in_speculative_probe() {
                                                    let diag = elab.emit_error(
                                                        *fspan,
                                                        Some(2270),
                                                        format!(
                                                            "unknown field `{fname}` in struct `{struct_name}`"
                                                        ),
                                                    );
                                                    return Err(ElabError::Failed(diag));
                                                } else {
                                                    fallback_pos.push(*ve);
                                                }
                                            }
                                            OwnedObjectEntry::Value(ve) => {
                                                if ei < ordered_exprs.len() {
                                                    ordered_exprs[ei] = Some(*ve);
                                                } else if !elab.undo.in_speculative_probe() {
                                                    let diag = elab.emit_error(
                                                        file.expr(*ve).span,
                                                        Some(2270),
                                                        format!(
                                                            "too many fields in struct `{struct_name}`: expected {}",
                                                            fields.len()
                                                        ),
                                                    );
                                                    return Err(ElabError::Failed(diag));
                                                } else {
                                                    fallback_pos.push(*ve);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if !handled_object_arg {
                            for (ai, a) in args.iter().enumerate() {
                                match a {
                                    OwnedArg::Named(fname, ve) => {
                                        let fsym = elab.intern_sym(fname);
                                        if let Some(pos) =
                                            fields.iter().position(|f| f.name == fsym)
                                        {
                                            if ordered_exprs[pos].is_some()
                                                && !elab.undo.in_speculative_probe()
                                            {
                                                let diag = elab.emit_error(
                                                    file.expr(*ve).span,
                                                    Some(2270),
                                                    format!(
                                                        "duplicate field `{fname}` in struct `{struct_name}`"
                                                    ),
                                                );
                                                return Err(ElabError::Failed(diag));
                                            }
                                            ordered_exprs[pos] = Some(*ve);
                                        } else if !elab.undo.in_speculative_probe() {
                                            let diag = elab.emit_error(
                                                file.expr(*ve).span,
                                                Some(2270),
                                                format!(
                                                    "unknown field `{fname}` in struct `{struct_name}`"
                                                ),
                                            );
                                            return Err(ElabError::Failed(diag));
                                        } else {
                                            fallback_pos.push(*ve);
                                        }
                                    }
                                    OwnedArg::Positional(ve)
                                    | OwnedArg::Implicit(ve)
                                    | OwnedArg::Expand(ve)
                                    | OwnedArg::PostLambda(ve) => {
                                        if ai < ordered_exprs.len() {
                                            ordered_exprs[ai] = Some(*ve);
                                        } else if !elab.undo.in_speculative_probe() {
                                            let diag = elab.emit_error(
                                                file.expr(*ve).span,
                                                Some(2270),
                                                format!(
                                                    "too many fields in struct `{struct_name}`: expected {}",
                                                    fields.len()
                                                ),
                                            );
                                            return Err(ElabError::Failed(diag));
                                        } else {
                                            fallback_pos.push(*ve);
                                        }
                                    }
                                }
                            }
                        }
                        let res_core = elab.pool().intern_term(
                            elab.tid(),
                            &TermKey::Nominal {
                                decl: nom_decl,
                                args: &eff_args,
                            },
                        );
                        let res_env = if term_contains_hole(elab.pool(), res_core, 0) {
                            let mut atoms: SmallVec<[RuntimeAtom; 4]> = SmallVec::new();
                            let callee_hir_args: &[OwnedArg] = match &file.expr(callee_id).kind {
                                OwnedExprKind::NFApplication(_, rargs)
                                | OwnedExprKind::Application(_, rargs) => rargs.as_slice(),
                                OwnedExprKind::Path { segments, .. } => {
                                    segments.last().map_or(&[], |s| s.args.as_slice())
                                }
                                _ => &[],
                            };
                            for ra in callee_hir_args {
                                let ae = match ra {
                                    OwnedArg::Named(_, e)
                                    | OwnedArg::Positional(e)
                                    | OwnedArg::Implicit(e)
                                    | OwnedArg::Expand(e)
                                    | OwnedArg::PostLambda(e) => *e,
                                };
                                let target_e = match &file.expr(ae).kind {
                                    OwnedExprKind::Ref(inner) => *inner,
                                    _ => ae,
                                };
                                if let Some(loc) = lookup_local_from_expr(elab, file, target_e) {
                                    let atom = elab
                                        .locals
                                        .extra(loc)
                                        .and_then(|ex| ex.runtime_atom)
                                        .unwrap_or_else(|| {
                                            RuntimeAtom::local(elab.owner_decl.0, loc.0)
                                        });
                                    atoms.push(atom);
                                }
                            }
                            if !atoms.is_empty() {
                                elab.intern_runtime_env(&atoms)
                            } else if let Some(exp) = expected {
                                exp.env
                            } else {
                                fcu::RuntimeEnvId::EMPTY
                            }
                        } else {
                            fcu::RuntimeEnvId::EMPTY
                        };
                        let res_ty = expected
                            .filter(|exp| match elab.pool().view(exp.core) {
                                TermData::Nominal { decl: ed, .. } => ed == nom_decl,
                                _ => false,
                            })
                            .unwrap_or_else(|| TypeRef::new(res_core, res_env));
                        let mut ir_fields = SmallVec::<[ExprId; 8]>::new();
                        for (fi, f) in fields.iter().enumerate() {
                            let fty_core = if eff_args.is_empty() {
                                f.ty
                            } else {
                                subst_term(elab.pool(), elab.tid(), f.ty, 0, &eff_args)
                            };
                            let f_env = if term_contains_hole(elab.pool(), fty_core, 0) {
                                res_ty.env
                            } else {
                                fcu::RuntimeEnvId::EMPTY
                            };
                            let f_exp = TypeRef::new(fty_core, f_env);
                            if let Some(ve) = ordered_exprs[fi] {
                                let exp_for_field = if f_exp.core == TermId::ANY_TYPE {
                                    None
                                } else {
                                    Some(f_exp)
                                };
                                let (fe, fty) =
                                    elaborate_expr(exec, elab, file, ve, exp_for_field)?;
                                // Infer omitted generic struct type parameters from concrete field values
                                // (e.g. `let b = Box { value: 70 };` or `Box { value: 70u64 }`).
                                if let TermData::Bound { index, .. } = elab.pool().view(f.ty) {
                                    let idx = index as usize;
                                    if idx < eff_args.len()
                                        && eff_args[idx] == TermId::ANY_TYPE
                                        && fty.core != TermId::ANY_TYPE
                                    {
                                        eff_args[idx] = fty.core;
                                    }
                                }
                                let eff_f_exp =
                                    if !eff_args.is_empty() && f_exp.core == TermId::ANY_TYPE {
                                        TypeRef::new(
                                            subst_term(elab.pool(), elab.tid(), f.ty, 0, &eff_args),
                                            f_env,
                                        )
                                    } else {
                                        f_exp
                                    };
                                let (fe, coerced_fty) = coerce_to_expected_wrapper(
                                    elab,
                                    fe,
                                    fty,
                                    Some(eff_f_exp),
                                    range,
                                );
                                if !elab.undo.in_speculative_probe()
                                    && eff_f_exp.core != TermId::ANY_TYPE
                                    && coerced_fty.core != TermId::ANY_TYPE
                                    && coerced_fty.core != TermId::NEVER
                                    && !crate::sigs::term_contains_any_marker(
                                        elab.pool(),
                                        eff_f_exp.core,
                                        0,
                                    )
                                    && !matches!(
                                        elab.pool().view(coerced_fty.core),
                                        TermData::Primitive(Primitive::Integer | Primitive::Float)
                                    )
                                {
                                    unify_expected(
                                        elab,
                                        coerced_fty,
                                        eff_f_exp,
                                        file.expr(ve).span,
                                    )?;
                                }
                                ir_fields.push(fe);
                            } else {
                                let has_default =
                                    struct_hir_defaults.get(fi).copied().unwrap_or(false);
                                if !has_default
                                    && hdr.kind == DeclKind::Struct
                                    && !elab.undo.in_speculative_probe()
                                {
                                    let fname = elab.pool().sym_str(f.name).to_string();
                                    let diag = elab.emit_error(
                                        span,
                                        Some(2270),
                                        format!(
                                            "missing required field `{fname}` in struct `{struct_name}`"
                                        ),
                                    );
                                    return Err(ElabError::Failed(diag));
                                }
                                ir_fields.push(elab.body.emit_unit(f_exp, range));
                            }
                        }
                        for ve in fallback_pos {
                            let (fe, _) = elaborate_expr(exec, elab, file, ve, None)?;
                            ir_fields.push(fe);
                        }
                        // Re-intern `res_ty` with any newly inferred `eff_args` and enforce nominal `where` bounds!
                        let final_res_core = elab.pool().intern_term(
                            elab.tid(),
                            &TermKey::Nominal {
                                decl: nom_decl,
                                args: &eff_args,
                            },
                        );
                        let res_ty = expected
                            .filter(|exp| match elab.pool().view(exp.core) {
                                TermData::Nominal { decl: ed, .. } => ed == nom_decl,
                                _ => false,
                            })
                            .unwrap_or_else(|| TypeRef::new(final_res_core, res_env));
                        if !elab.undo.in_speculative_probe()
                            && !eff_args.is_empty()
                            && let Ok(nom_sig) = elab.pt.ensure_decl_sig(nom_decl, exec).copied()
                            && !nom_sig.capabilities.is_empty()
                        {
                            enforce_instantiated_capabilities(
                                exec,
                                elab,
                                nom_sig.capabilities,
                                &eff_args,
                                span,
                            )?;
                        }
                        let e = elab.body.emit_record(nom_decl, &ir_fields, res_ty, range);
                        let (e, res_ty) =
                            coerce_to_expected_wrapper(elab, e, res_ty, expected, range);
                        if let Some(exp) = expected {
                            unify_expected(elab, res_ty, exp, span)?;
                        }
                        return Ok((e, res_ty));
                    }
                }
            }
        }
    }

    // 2. Direct declaration call (free fn, open fn, normal-form head, comptime fn).
    if let Some(decl) = resolve_expr_to_decl(elab.pt, file, actual_callee) {
        if let Some(meta) = elab.pt.fcu.decls.meta(decl).copied() {
            // Normal-form head / parameterized nominal type application (`Tuple<...>`, `Slice<Ts[i]>`, `SoaTupleVec<...>`).
            let is_nominal_type = matches!(
                meta.kind,
                DeclKind::Struct
                    | DeclKind::SyntheticStruct
                    | DeclKind::Enum
                    | DeclKind::SyntheticEnum
                    | DeclKind::Newtype
            );
            if is_nf_app || meta.kind == DeclKind::NormalFormHead {
                let in_comptime_ctx = elab.modal.contains(UnitModalFlags::IN_COMPTIME)
                    || matches!(
                        elab.body.header.phase(),
                        Some(body_ir::FunctionPhase::Comptime | body_ir::FunctionPhase::NormalForm)
                    );
                let ty_ty = TypeRef::from_closed(TermId::TYPE);
                if in_comptime_ctx {
                    let nf_tparams: SmallVec<[fcu_tyres::ParamDecl; 4]> =
                        if meta.kind == DeclKind::NormalFormHead {
                            elab.pt
                                .ensure_decl_sig(decl, exec)
                                .ok()
                                .map(|s| decode_param_decls(elab.pool(), s.type_params))
                                .unwrap_or_default()
                        } else {
                            SmallVec::new()
                        };
                    let mut nf_inputs: SmallVec<[body_ir::NormalFormArgumentInput; 8]> =
                        SmallVec::with_capacity(args.len());
                    let mut bound_arg_vals: SmallVec<[TermId; 8]> =
                        SmallVec::with_capacity(args.len());
                    let scope = current_type_scope(elab);
                    for (arg_idx, a) in args.iter().enumerate() {
                        match a {
                            OwnedArg::Positional(ae)
                            | OwnedArg::Named(_, ae)
                            | OwnedArg::Implicit(ae)
                            | OwnedArg::PostLambda(ae) => {
                                let pd_opt = match a {
                                    OwnedArg::Named(n, _) => {
                                        let nsym = elab.intern_sym(n);
                                        nf_tparams.iter().find(|pd| pd.name == OptSymId::some(nsym))
                                    }
                                    _ => nf_tparams.get(arg_idx),
                                };
                                let exp_dom = pd_opt.map(|pd| {
                                    if bound_arg_vals.is_empty() {
                                        pd.domain
                                    } else {
                                        subst_term(
                                            elab.pool(),
                                            elab.tid(),
                                            pd.domain,
                                            0,
                                            &bound_arg_vals,
                                        )
                                    }
                                });
                                let hint_ty = exp_dom
                                    .filter(|&d| {
                                        if d == TermId::TYPE || d == TermId::ANY_TYPE {
                                            return false;
                                        }
                                        match elab.pool().view(d) {
                                            TermData::Bound { .. } | TermData::Rigid { .. } => {
                                                false
                                            }
                                            TermData::NormalForm { head, .. } => {
                                                elab.pt.fcu.decls.meta(head).is_some_and(|m| {
                                                    let n = elab.pool().sym_str(m.name);
                                                    n == "List" || n == "Array"
                                                })
                                            }
                                            _ => true,
                                        }
                                    })
                                    .map(TypeRef::from_closed);
                                let (ir_a, actual_ty) =
                                    elaborate_expr(exec, elab, file, *ae, hint_ty)?;
                                if let Some(dom) = exp_dom {
                                    check_nf_arg_against_domain(
                                        elab,
                                        actual_ty.core,
                                        dom,
                                        file.expr(*ae).span,
                                    )?;
                                }
                                let val_term = extract_const_term_for_stage(elab, ir_a)
                                    .or_else(|| {
                                        eval_type_expr(exec, elab.pt, file, *ae, &scope).ok()
                                    })
                                    .unwrap_or(TermId::ANY_TYPE);
                                bound_arg_vals.push(val_term);
                                nf_inputs.push(body_ir::NormalFormArgumentInput::Value(ir_a));
                            }
                            OwnedArg::Expand(ae) => {
                                let (ir_a, _) = elaborate_expr(exec, elab, file, *ae, None)?;
                                bound_arg_vals.push(TermId::ANY_TYPE);
                                nf_inputs.push(body_ir::NormalFormArgumentInput::ListSpread(ir_a));
                            }
                        }
                    }
                    let e = if is_nominal_type {
                        elab.body
                            .emit_nominal_type(decl, &[], None, None, &nf_inputs, ty_ty, range)
                    } else {
                        elab.body
                            .emit_normal_form_type(decl, &nf_inputs, None, ty_ty, range)
                    };
                    return Ok((e, ty_ty));
                }
                let scope = current_type_scope(elab);
                let mut nf_args = SmallVec::<[TermId; 8]>::with_capacity(args.len());
                for a in args {
                    if let OwnedArg::Positional(ae) | OwnedArg::Named(_, ae) = a {
                        nf_args.push(eval_type_expr(exec, elab.pt, file, *ae, &scope)?);
                    }
                }
                let term = crate::sigs::resolve_decl_as_type(exec, elab.pt, decl, &nf_args)?;
                let e = elab
                    .body
                    .emit_type_value(TypeRef::from_closed(term), ty_ty, range);
                return Ok((e, ty_ty));
            }
        }
        return finish_decl_call_full(
            exec,
            elab,
            file,
            decl,
            Vec::new(),
            &explicit_clause_terms,
            &explicit_named_clauses,
            &[],
            &carried_env_hir,
            args,
            expected,
            None,
            span,
        );
    }

    // 3. Indirect / closure / function-value call (plus contextual enum variant shorthand `.found(x)`
    // or grouped `.surrogate.high(...)`).
    let shorthand_vname: Option<String> = match &file.expr(actual_callee).kind {
        OwnedExprKind::Lit(OwnedLit::Symbol(vname)) => Some(vname.clone()),
        OwnedExprKind::Projection(..) => {
            let mut segs: SmallVec<[&str; 4]> = SmallVec::new();
            let mut cur = actual_callee;
            while let OwnedExprKind::Projection(inner, seg) = &file.expr(cur).kind {
                segs.push(seg.as_str());
                cur = *inner;
            }
            if let OwnedExprKind::Lit(OwnedLit::Symbol(root_sym)) = &file.expr(cur).kind {
                segs.push(root_sym.as_str());
                segs.reverse();
                Some(segs.join("."))
            } else {
                None
            }
        }
        _ => None,
    };
    if let Some(vname) = shorthand_vname {
        if let Some(mut exp_tr) = expected {
            let vsym = elab.intern_sym(&vname);
            for _ in 0..4 {
                match elab.pool().view(exp_tr.core) {
                    TermData::Optional(inner)
                    | TermData::ErrorResult { result: inner, .. }
                    | TermData::DeferredErrorResult { result: inner, .. }
                    | TermData::Computation { result: inner, .. } => {
                        exp_tr = TypeRef::new(inner, exp_tr.env);
                    }
                    TermData::Nominal {
                        decl: enum_decl,
                        args: enum_args,
                    } => {
                        let enum_args_vec: SmallVec<[TermId; 8]> = enum_args.into_iter().collect();
                        if let Ok(hdr) = elab.pt.ensure_nominal_header(enum_decl, exec).copied() {
                            if matches!(hdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum) {
                                let variants = decode_nominal_variants(elab.pool(), hdr.variants);
                                if let Some((vidx, v)) =
                                    variants.iter().enumerate().find(|(_, v)| v.name == vsym)
                                {
                                    let has_named =
                                        args.iter().any(|a| matches!(a, OwnedArg::Named(..)));
                                    let mut payload_exprs = SmallVec::<[ExprId; 4]>::with_capacity(
                                        v.fields.len().max(args.len()),
                                    );
                                    if has_named && !v.fields.is_empty() {
                                        for f in &v.fields {
                                            let fname = elab.pool().sym_str(f.name).to_string();
                                            let f_exp = {
                                                let fc = if enum_args_vec.is_empty() {
                                                    f.ty
                                                } else {
                                                    subst_term(
                                                        elab.pool(),
                                                        elab.tid(),
                                                        f.ty,
                                                        0,
                                                        &enum_args_vec,
                                                    )
                                                };
                                                TypeRef::new(fc, exp_tr.env)
                                            };
                                            if let Some(ae) = args.iter().find_map(|a| match a {
                                                OwnedArg::Named(n, e) if *n == fname => Some(*e),
                                                _ => None,
                                            }) {
                                                let (fe, fty) = elaborate_expr(
                                                    exec,
                                                    elab,
                                                    file,
                                                    ae,
                                                    Some(f_exp),
                                                )?;
                                                let (fe, _) = coerce_to_expected_wrapper(
                                                    elab,
                                                    fe,
                                                    fty,
                                                    Some(f_exp),
                                                    range,
                                                );
                                                payload_exprs.push(fe);
                                            }
                                        }
                                    } else {
                                        for (ai, a) in args.iter().enumerate() {
                                            let ae = match a {
                                                OwnedArg::Positional(e)
                                                | OwnedArg::Named(_, e)
                                                | OwnedArg::Implicit(e)
                                                | OwnedArg::Expand(e)
                                                | OwnedArg::PostLambda(e) => *e,
                                            };
                                            let f_exp = v.fields.get(ai).map(|f| {
                                                let fc = if enum_args_vec.is_empty() {
                                                    f.ty
                                                } else {
                                                    subst_term(
                                                        elab.pool(),
                                                        elab.tid(),
                                                        f.ty,
                                                        0,
                                                        &enum_args_vec,
                                                    )
                                                };
                                                TypeRef::new(fc, exp_tr.env)
                                            });
                                            let (fe, fty) =
                                                elaborate_expr(exec, elab, file, ae, f_exp)?;
                                            let (fe, _) = coerce_to_expected_wrapper(
                                                elab, fe, fty, f_exp, range,
                                            );
                                            payload_exprs.push(fe);
                                        }
                                    }
                                    let e = elab.body.emit_variant(
                                        enum_decl,
                                        vidx as u32,
                                        &payload_exprs,
                                        exp_tr,
                                        range,
                                    );
                                    return Ok((e, exp_tr));
                                }
                            }
                        }
                        break;
                    }
                    _ => break,
                }
            }
        }
    }
    let (callee_e, callee_ty) = elaborate_expr(exec, elab, file, callee_id, None)?;
    let (callee_is_abi_variadic, callee_unwrapped_for_safety) =
        match elab.pool().view(callee_ty.core) {
            TermData::AbiFunction {
                variadic, inner, ..
            } => (variadic, inner),
            _ => (false, callee_ty.core),
        };
    if !elab.undo.in_speculative_probe() {
        let callee_view = elab.pool().view(callee_ty.core);
        if matches!(
            elab.pool().view(callee_unwrapped_for_safety),
            TermData::UnsafeFunction(_)
        ) && !is_in_unsafe_or_exempt(elab)
        {
            let diag = elab.emit_error(
                span,
                Some(2262),
                "cannot call `unsafe` function pointer outside an `unsafe` function or block",
            );
            return Err(ElabError::Failed(diag));
        }
        let is_enum_shorthand = matches!(
            file.expr(actual_callee).kind,
            OwnedExprKind::Lit(OwnedLit::Symbol(_))
        );
        let is_concrete_non_callable = match callee_view {
            TermData::Primitive(Primitive::Symbol) if is_enum_shorthand => false,
            TermData::Primitive(p) => {
                !matches!(p, Primitive::Type | Primitive::Object | Primitive::Never)
            }
            TermData::Nominal { .. }
            | TermData::Pointer(_)
            | TermData::Optional(_)
            | TermData::Tuple(_)
            | TermData::ErrorResult { .. }
            | TermData::Record(_) => true,
            _ => false,
        };
        if is_concrete_non_callable {
            let ty_str = elab.format_type_ref(callee_ty);
            let diag = elab.emit_error(
                span,
                Some(2265),
                format!("cannot call value of non-callable type `{ty_str}`"),
            );
            return Err(ElabError::Failed(diag));
        }
    }
    let callee_is_explicit_fn = matches!(
        elab.pool().view(callee_ty.core),
        TermData::Function { .. }
            | TermData::PureFunction(_)
            | TermData::UnsafeFunction(_)
            | TermData::AbiFunction { .. }
            | TermData::Closure { .. }
            | TermData::ContextualClosure { .. }
    );
    let (param_tys, ret_ty) = extract_callable_sig(elab.pool(), callee_ty.core);
    let wrong_arity = if callee_is_abi_variadic {
        args.len() < param_tys.len()
    } else {
        args.len() != param_tys.len()
    };
    if callee_is_explicit_fn && !elab.undo.in_speculative_probe() && wrong_arity {
        let diag = elab.emit_error(
            span,
            Some(2267),
            format!(
                "wrong number of arguments in indirect call: expected {}{}, found {}",
                if callee_is_abi_variadic {
                    "at least "
                } else {
                    ""
                },
                param_tys.len(),
                args.len()
            ),
        );
        return Err(ElabError::Failed(diag));
    }

    let mut arg_exprs = SmallVec::<[ExprId; 8]>::with_capacity(args.len());
    for (idx, a) in args.iter().enumerate() {
        let ae = match a {
            OwnedArg::Positional(e)
            | OwnedArg::Named(_, e)
            | OwnedArg::Implicit(e)
            | OwnedArg::Expand(e)
            | OwnedArg::PostLambda(e) => *e,
        };
        let p_exp = param_tys.get(idx).copied().map(TypeRef::from_closed);
        let (mut ir_a, mut ir_a_ty) = elaborate_expr(exec, elab, file, ae, p_exp)?;
        if callee_is_abi_variadic && idx >= param_tys.len() {
            let (pa, pt) = promote_c_variadic_arg(elab, ir_a, ir_a_ty, range);
            ir_a = pa;
            ir_a_ty = pt;
        }
        if callee_is_explicit_fn && !elab.undo.in_speculative_probe() {
            if let Some(exp_tr) = p_exp {
                if exp_tr.core != TermId::ANY_TYPE
                    && ir_a_ty.core != TermId::ANY_TYPE
                    && ir_a_ty.core != TermId::NEVER
                    && !matches!(
                        elab.pool().view(ir_a_ty.core),
                        TermData::Primitive(Primitive::Integer | Primitive::Float)
                    )
                {
                    unify_expected(elab, ir_a_ty, exp_tr, file.expr(ae).span)?;
                }
            }
        }
        arg_exprs.push(ir_a);
    }

    let final_ret = if ret_ty != TermId::ANY_TYPE {
        TypeRef::new(ret_ty, callee_ty.env)
    } else {
        expected
            .filter(|e| e.core != TermId::ANY_TYPE)
            .unwrap_or(TypeRef::new(ret_ty, callee_ty.env))
    };
    // Recognize specialized comptime builtin op values (`invoke_one(try_u8_to_u16_operation, x)`
    // where `operation` resolved to `ValFunction { args: [ValSymbol(bsym)] }`)!
    if let body_ir::ExprView::ComptimeValue(tr) = elab.body.expr_view(callee_e) {
        if let TermData::ValFunction { args: fn_args, .. } = elab.pool().view(tr.core) {
            if let Some(&arg0) = fn_args.first() {
                if let TermData::ValSymbol(bsym) = elab.pool().view(arg0) {
                    let binding = body_ir::IntrinsicBinding {
                        operation_id: bsym.0 & 0x00FF_FFFF,
                        comptime: false,
                        sig_kind: body_ir::IntrinsicSigKind::Concrete,
                        sig_term: final_ret.core,
                    };
                    let e = elab.body.emit_intrinsic(
                        DeclId(BUILTIN_OP_FAMILY_ID),
                        bsym.0,
                        Some(binding),
                        &arg_exprs,
                        final_ret,
                        range,
                    );
                    return Ok((e, final_ret));
                }
            }
        }
    }
    let e = elab
        .body
        .emit_call_simple(callee_e, &arg_exprs, final_ret, range);
    Ok((e, final_ret))
}

/// Finish elaborating a direct call to `decl` (including generic clause inference, sibling-arg
/// closure checking, `quote .allocator` Hole-canonical `OpenInstance` sharing, and zero-`AllocErr`
/// specialization for `DefaultAllocator.default`!).
#[allow(clippy::too_many_arguments)]
fn finish_decl_call(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    decl: DeclId,
    pre_args: Vec<(ExprId, TypeRef)>,
    explicit_clause_terms: &[TermId],
    raw_args: &[OwnedArg],
    expected: Option<TypeRef>,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    finish_decl_call_with_self(
        exec,
        elab,
        file,
        decl,
        pre_args,
        explicit_clause_terms,
        raw_args,
        expected,
        None,
        span,
    )
}

#[allow(clippy::too_many_arguments)]
fn finish_decl_call_with_self(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    decl: DeclId,
    pre_args: Vec<(ExprId, TypeRef)>,
    explicit_clause_terms: &[TermId],
    raw_args: &[OwnedArg],
    expected: Option<TypeRef>,
    self_override: Option<TermId>,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    finish_decl_call_full(
        exec,
        elab,
        file,
        decl,
        pre_args,
        explicit_clause_terms,
        &[],
        &[],
        &[],
        raw_args,
        expected,
        self_override,
        span,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn finish_decl_call_full(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    decl: DeclId,
    mut pre_args: Vec<(ExprId, TypeRef)>,
    explicit_clause_terms: &[TermId],
    explicit_named_clauses: &[(&str, OwnedExprId)],
    fallback_clauses: &[TermId],
    carried_env_hir: &[OwnedExprId],
    raw_args: &[OwnedArg],
    expected: Option<TypeRef>,
    self_override: Option<TermId>,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    let range = UnitElab::to_range(span);
    let has_method_receiver = !pre_args.is_empty();
    let sig_data = *elab.pt.ensure_decl_sig(decl, exec)?;
    let meta = elab.pt.fcu.decls.meta(decl).copied();
    if meta.is_some_and(|m| m.flags.contains(DeclFlags::IS_SPEC))
        && !elab.modal.contains(UnitModalFlags::IN_SPEC)
        && !elab.modal.contains(UnitModalFlags::IN_COMPTIME)
        && elab.body.header.safety() != Some(SafetyLevel::Spec)
        && !elab.undo.in_speculative_probe()
    {
        let fn_name = meta
            .map(|m| elab.pool().sym_str(m.name).to_string())
            .unwrap_or_else(|| format!("decl#{}", decl.0));
        let diag = elab.emit_error(
            span,
            Some(2253),
            format!("cannot call `spec` function `{fn_name}` from runtime code"),
        );
        return Err(ElabError::Failed(diag));
    }
    if (sig_data.safety_level == fcu::SafetyLevel::Unsafe
        || meta.is_some_and(|m| m.flags.contains(DeclFlags::IS_UNSAFE))
        || matches!(elab.pool().view(sig_data.sig), TermData::UnsafeFunction(_))
        || matches!(
            elab.pool().view(sig_data.sig),
            TermData::AbiFunction { inner, .. }
                if matches!(elab.pool().view(inner), TermData::UnsafeFunction(_))
        ))
        && !is_in_unsafe_or_exempt(elab)
    {
        let fn_name = meta
            .map(|m| elab.pool().sym_str(m.name).to_string())
            .unwrap_or_else(|| format!("decl#{}", decl.0));
        let diag = elab.emit_error(
            span,
            Some(2262),
            format!(
                "cannot call `unsafe` function `{fn_name}` outside an `unsafe` function or block"
            ),
        );
        return Err(ElabError::Failed(diag));
    }
    let type_param_decls = decode_param_decls(elab.pool(), sig_data.type_params);
    if !explicit_clause_terms.is_empty()
        && self_override.is_none()
        && explicit_clause_terms.len() > type_param_decls.len()
        && !elab.undo.in_speculative_probe()
    {
        let has_variadic_clause = exec
            .load_decl_hir(elab.pt.fcu, decl)
            .is_some_and(|(_, item)| match &item.kind {
                crate::hir_repr::OwnedItemKind::Fn(fsig, _)
                | crate::hir_repr::OwnedItemKind::FnDeclaration(fsig) => {
                    fsig.clause_params.iter().any(|cp| {
                        matches!(cp.kind, crate::hir_repr::OwnedClauseParamKind::Variadic(_))
                    })
                }
                _ => false,
            });
        if !has_variadic_clause {
            let fn_name = meta
                .map(|m| elab.pool().sym_str(m.name).to_string())
                .unwrap_or_else(|| format!("decl#{}", decl.0));
            let diag = elab.emit_error(
                span,
                Some(2267),
                format!(
                    "too many generic arguments for `{fn_name}`: expected at most {}, found {}",
                    type_param_decls.len(),
                    explicit_clause_terms.len()
                ),
            );
            return Err(ElabError::Failed(diag));
        }
    }
    let (mut param_tys, mut ret_ty) = extract_callable_sig(elab.pool(), sig_data.sig);

    // When calling a trait method declaration (`parent == Trait`), substitute the trait's
    // `Self` (`Rigid { decl: parent_trait, sort: Type }`) with the concrete receiver subject type
    // so `*Self`, `?Self.Item`, `!Self.Err void`, etc. resolve to the caller's actual type!
    if let Some(parent_trait) = meta.and_then(|m| m.parent.get()) {
        if elab
            .pt
            .fcu
            .decls
            .meta(parent_trait)
            .is_some_and(|pm| pm.kind == DeclKind::Trait)
        {
            let concrete_self = self_override.or_else(|| {
                let first_ty = pre_args.first()?.1.core;
                let p0_is_ptr = param_tys
                    .first()
                    .is_some_and(|&p| matches!(elab.pool().view(p), TermData::Pointer(_)));
                Some(match elab.pool().view(first_ty) {
                    TermData::Pointer(inner) if p0_is_ptr => inner,
                    _ => first_ty,
                })
            });
            if let Some(subj) = concrete_self {
                let trait_self = elab.pool().intern_term(
                    elab.tid(),
                    &TermKey::Rigid {
                        decl: parent_trait,
                        sort: Sort::Type,
                    },
                );
                if trait_self != subj {
                    for p in &mut param_tys {
                        *p = replace_term_in_pool(elab.pool(), elab.tid(), *p, trait_self, subj, 0);
                    }
                    ret_ty =
                        replace_term_in_pool(elab.pool(), elab.tid(), ret_ty, trait_self, subj, 0);
                }
            }
        }
    }

    // Allocate unit-local inference metas for each generic / clause parameter.
    let mut clause_metas: SmallVec<[semantic_pool::InferTermId; 4]> =
        SmallVec::with_capacity(type_param_decls.len());
    let mut has_runtime_quote_param = false;
    for pd in &type_param_decls {
        if pd.sort == Sort::Runtime {
            has_runtime_quote_param = true;
        }
        let m = elab.fresh_meta(pd.sort, false);
        clause_metas.push(elab.inf.meta_term(m));
    }

    // Bind explicit clause arguments (from `foo<T, U>(...)` or `Slice<T>.from_raw_parts(...)`).
    for (ci, &cterm) in explicit_clause_terms.iter().enumerate() {
        if cterm == TermId::ANY_TYPE {
            continue;
        }
        if let Some(&meta_id) = clause_metas.get(ci) {
            let cterm_env = if term_contains_hole(elab.pool(), cterm, 0) {
                let mut env_atoms: SmallVec<[RuntimeAtom; 4]> = SmallVec::new();
                for li in 0..elab.locals.slots.len() {
                    let loc = LocalIdx(li as u32);
                    let flags = elab.locals.slots[li].flags;
                    if flags.contains(LocalSlotFlags::ENV_PARAM)
                        && !flags.contains(LocalSlotFlags::COMPTIME)
                    {
                        if let Some(atom) = elab.locals.extra(loc).and_then(|ex| ex.runtime_atom) {
                            if matches!(
                                atom.as_entry(),
                                semantic_pool::RuntimeAtomKind::Local { .. }
                            ) {
                                env_atoms.push(atom);
                            }
                        }
                    }
                }
                if env_atoms.is_empty() {
                    fcu::RuntimeEnvId::EMPTY
                } else {
                    elab.intern_runtime_env(&env_atoms)
                }
            } else {
                fcu::RuntimeEnvId::EMPTY
            };
            let arg_inf = elab.inf.frozen(TypeRef::new(cterm, cterm_env));
            let pool = elab.pool();
            let tid = elab.tid();
            let mut world = FcuPtcWorld::new(elab.pt.fcu);
            let mut ptc_adapter = FcuPtcAdapter::new(&elab.ptc, &mut world, tid);
            let mut budget = TyBudget::default();
            let _ = unify_with_ptc(
                &mut elab.inf,
                pool,
                tid,
                meta_id,
                arg_inf,
                &mut ptc_adapter,
                UnifyOptions::default(),
                &mut budget,
            );
        }
    }

    // Unify pre-elaborated receiver arguments (`self`) against parameter templates to solve
    // enclosing `impl` clause parameters (`Slice<u8>.get(...)` -> `T = u8`)!
    for (pi, &(_, a_ty)) in pre_args.iter().enumerate() {
        if let Some(&param_template) = param_tys.get(pi) {
            let param_inf = if clause_metas.is_empty() {
                elab.inf.frozen(TypeRef::from_closed(param_template))
            } else {
                let shifted =
                    semantic_pool::shift_bound(elab.pool(), elab.tid(), param_template, -1, 1);
                elab.inf
                    .instantiate(shifted, fcu::RuntimeEnvId::EMPTY, &clause_metas)
            };
            let arg_inf = elab.inf.frozen(a_ty);
            let pool = elab.pool();
            let tid = elab.tid();
            let mut world = FcuPtcWorld::new(elab.pt.fcu);
            let mut ptc_adapter = FcuPtcAdapter::new(&elab.ptc, &mut world, tid);
            let mut budget = TyBudget::default();
            let _ = unify_with_ptc(
                &mut elab.inf,
                pool,
                tid,
                param_inf,
                arg_inf,
                &mut ptc_adapter,
                UnifyOptions::default(),
                &mut budget,
            );
        }
    }

    // Separate named clause arguments (e.g., `.allocator = &arena`) from positional value args,
    // merging any explicit named clause args from `<.A = ..., .allocator = ...>`!
    let mut positional_hir: SmallVec<[OwnedExprId; 8]> = SmallVec::new();
    let mut named_args: SmallVec<[(&str, OwnedExprId); 4]> =
        SmallVec::from_slice(explicit_named_clauses);
    for a in raw_args {
        match a {
            OwnedArg::Positional(e) | OwnedArg::PostLambda(e) | OwnedArg::Expand(e) => {
                positional_hir.push(*e);
            }
            OwnedArg::Named(n, e) => named_args.push((n.as_str(), *e)),
            OwnedArg::Implicit(e) => positional_hir.push(*e),
        }
    }

    // Route named arguments: match clause parameters by name (runtime `quote` params like
    // `.allocator`, or type/comptime clause params like `.A`), and elaborate any remaining
    // named ordinary value parameters (like `.max_depth = 32usize`) without polluting runtime deps!
    let mut env_arg_exprs: SmallVec<[ExprId; 4]> = SmallVec::new();
    let mut explicit_runtime_deps: SmallVec<[(usize, TypeRef, TypeRef); 4]> = SmallVec::new();

    let call_site_id = elab.norm_cont.alloc_call_site();
    let mut deferred_clause_goals: SmallVec<[(GoalId, usize, OwnedExprId); 4]> = SmallVec::new();

    let mut named_ord_args: SmallVec<[(&str, ExprId, TypeRef); 4]> = SmallVec::new();
    for (n_idx, &(name, expr_id)) in named_args.iter().enumerate() {
        let arg_sym = elab.intern_sym(name);
        let matched_clause = type_param_decls
            .iter()
            .position(|pd| pd.name == fcu::OptSymId::some(arg_sym))
            .or_else(|| {
                if name == "allocator" {
                    type_param_decls
                        .iter()
                        .position(|pd| pd.sort == Sort::Runtime)
                } else {
                    None
                }
            });
        if let Some(ci) = matched_clause {
            let pd = type_param_decls[ci];
            if pd.sort == Sort::Runtime {
                let (val_e, val_ty) = elaborate_expr(exec, elab, file, expr_id, None)?;
                let dep_tr = extract_runtime_identity_of_expr(elab, file, expr_id, val_e, val_ty);
                env_arg_exprs.push(val_e);
                explicit_runtime_deps.push((ci, dep_tr, val_ty));
                if let Some(&meta_id) = clause_metas.get(ci) {
                    let arg_inf = elab.inf.frozen(dep_tr);
                    let pool = elab.pool();
                    let tid = elab.tid();
                    let mut world = FcuPtcWorld::new(elab.pt.fcu);
                    let mut ptc_adapter = FcuPtcAdapter::new(&elab.ptc, &mut world, tid);
                    let mut budget = TyBudget::default();
                    let _ = unify_with_ptc(
                        &mut elab.inf,
                        pool,
                        tid,
                        meta_id,
                        arg_inf,
                        &mut ptc_adapter,
                        UnifyOptions::default(),
                        &mut budget,
                    );
                    elab.norm_cont.queue.publish_value(
                        WaitKey::TypeInputSlot {
                            call_site: call_site_id,
                            slot: ci as u32,
                        },
                        dep_tr.core,
                    );
                    elab.poll_watched_metas();
                }
            } else {
                let scope = current_type_scope(elab);
                if let Ok(cterm) = eval_type_expr(exec, elab.pt, file, expr_id, &scope) {
                    if cterm != TermId::ANY_TYPE {
                        if let Some(&meta_id) = clause_metas.get(ci) {
                            let arg_inf = elab.inf.frozen(TypeRef::from_closed(cterm));
                            let pool = elab.pool();
                            let tid = elab.tid();
                            let mut world = FcuPtcWorld::new(elab.pt.fcu);
                            let mut ptc_adapter = FcuPtcAdapter::new(&elab.ptc, &mut world, tid);
                            let mut budget = TyBudget::default();
                            let _ = unify_with_ptc(
                                &mut elab.inf,
                                pool,
                                tid,
                                meta_id,
                                arg_inf,
                                &mut ptc_adapter,
                                UnifyOptions::default(),
                                &mut budget,
                            );
                            elab.norm_cont.queue.publish_value(
                                WaitKey::TypeInputSlot {
                                    call_site: call_site_id,
                                    slot: ci as u32,
                                },
                                cterm,
                            );
                            elab.poll_watched_metas();
                        }
                    } else if !clause_metas.is_empty() {
                        // Named clause input could not evaluate yet; park on unsolved sibling
                        // clause metas so later type-producing siblings can wake it!
                        let mut blocking_keys: SmallVec<[WaitKey; 4]> = SmallVec::new();
                        let mut obs: SmallVec<[(WaitKey, u64); 4]> = SmallVec::new();
                        for (other_ci, &cm) in clause_metas.iter().enumerate() {
                            if other_ci == ci {
                                continue;
                            }
                            for m in collect_unresolved_metas(&elab.inf, elab.pool(), cm) {
                                let k = WaitKey::InferVar(m);
                                if !blocking_keys.contains(&k) {
                                    blocking_keys.push(k);
                                    obs.push((k, elab.norm_cont.queue.observe_generation(k)));
                                }
                            }
                        }
                        if !obs.is_empty() {
                            let produces = smallvec::smallvec![WaitKey::TypeInputSlot {
                                call_site: call_site_id,
                                slot: ci as u32,
                            }];
                            let (gid, _tickets) = elab.norm_cont.queue.spawn_parked_many(
                                n_idx as u32,
                                file.expr(expr_id).span,
                                produces,
                                &obs,
                                DeferredGoalKind::DeferredTypeInput {
                                    call_site: call_site_id,
                                    slot: ci as u32,
                                    hir_expr: expr_id,
                                    blocking_keys,
                                    resolved_term: None,
                                },
                            );
                            deferred_clause_goals.push((gid, ci, expr_id));
                        }
                    }
                } else if !clause_metas.is_empty() {
                    let mut blocking_keys: SmallVec<[WaitKey; 4]> = SmallVec::new();
                    let mut obs: SmallVec<[(WaitKey, u64); 4]> = SmallVec::new();
                    for (other_ci, &cm) in clause_metas.iter().enumerate() {
                        if other_ci == ci {
                            continue;
                        }
                        for m in collect_unresolved_metas(&elab.inf, elab.pool(), cm) {
                            let k = WaitKey::InferVar(m);
                            if !blocking_keys.contains(&k) {
                                blocking_keys.push(k);
                                obs.push((k, elab.norm_cont.queue.observe_generation(k)));
                            }
                        }
                    }
                    if !obs.is_empty() {
                        let produces = smallvec::smallvec![WaitKey::TypeInputSlot {
                            call_site: call_site_id,
                            slot: ci as u32,
                        }];
                        let (gid, _tickets) = elab.norm_cont.queue.spawn_parked_many(
                            n_idx as u32,
                            file.expr(expr_id).span,
                            produces,
                            &obs,
                            DeferredGoalKind::DeferredTypeInput {
                                call_site: call_site_id,
                                slot: ci as u32,
                                hir_expr: expr_id,
                                blocking_keys,
                                resolved_term: None,
                            },
                        );
                        deferred_clause_goals.push((gid, ci, expr_id));
                    }
                }
            }
        } else {
            // Ordinary named optional value parameter (e.g. `.format = field_fmt`, `.max_depth = 64usize`, `.align = 1`).
            let named_exp = exec.load_decl_hir(elab.pt.fcu, decl).and_then(|(_, item)| {
                let csig = match &item.kind {
                    crate::hir_repr::OwnedItemKind::Fn(s, _)
                    | crate::hir_repr::OwnedItemKind::Case(s, _)
                    | crate::hir_repr::OwnedItemKind::FnDeclaration(s) => s,
                    _ => return None,
                };
                let p_idx = csig.params.iter().position(|p| p.name.as_str() == name)?;
                let &pt = param_tys.get(p_idx)?;
                if pt == TermId::ANY_TYPE {
                    return None;
                }
                let raw_tr = if clause_metas.is_empty() {
                    TypeRef::from_closed(pt)
                } else {
                    let solved_clauses: SmallVec<[TermId; 8]> = clause_metas
                        .iter()
                        .map(|&m| {
                            freeze_type_ref(&elab.inf, elab.pool(), elab.tid(), m)
                                .map(|tr| tr.core)
                                .unwrap_or(TermId::ANY_TYPE)
                        })
                        .collect();
                    let subst_core = subst_term(elab.pool(), elab.tid(), pt, 1, &solved_clauses);
                    TypeRef::from_closed(subst_core)
                };
                let norm_core =
                    crate::sigs::normalize_deferred_error_result(exec, elab.pt, raw_tr.core);
                (norm_core != TermId::ANY_TYPE).then_some(TypeRef::from_closed(norm_core))
            });
            let (e_arg, t_arg) = elaborate_expr(exec, elab, file, expr_id, named_exp)?;
            named_ord_args.push((name, e_arg, t_arg));
        }
    }

    // Unit-local `GoalQueue` / `WaitTicket` cooperative sibling-argument inference
    // (`docs/compilation/local-dependencies.md`, `type_input_execution_order.rs`):
    // - Contextual arguments (lambdas, untyped numeric literals, contextual lists/tuples) whose
    //   parameter template depends on still-unsolved `clause_metas` park a `DeferredArgCheck`
    //   goal watching the exact blocking `WaitKey::InferVar(m)`s.
    // - Sibling type-producing arguments elaborate immediately, unify `clause_metas`, and wake
    //   ready `WaitTicket`s via `elab.poll_watched_metas()`.
    // - Multi-hop sibling chains (Arg 0 -> Arg 1 -> Arg 2) and bidirectional return-type wakeups
    //   drive to fixed-point in deterministic source-order while emitting arguments in exact
    //   source order!
    let mut elaborated_pos: SmallVec<[Option<(ExprId, TypeRef)>; 8]> =
        SmallVec::from_elem(None, positional_hir.len());
    let mut deferred_arg_goals: SmallVec<[(GoalId, usize, OwnedExprId); 8]> = SmallVec::new();
    let base_offset = pre_args.len();
    // Track dependent value/type arguments (`comptime T: Type, values: List<T>`) to substitute
    // `Bound(0, k)` in subsequent parameter types, default expressions, and return types.
    let mut dep_param_vals: SmallVec<[TermId; 8]> =
        SmallVec::from_elem(TermId::ANY_TYPE, param_tys.len());
    let mut has_dep_param_val = false;
    for (pi, &(pre_e, _)) in pre_args.iter().enumerate() {
        if pi < dep_param_vals.len() {
            if let Some(dt) = extract_dep_param_term(elab, pre_e) {
                dep_param_vals[pi] = dt;
                has_dep_param_val = true;
            }
        }
    }

    let variadic_param_idx: Option<usize> =
        exec.load_decl_hir(elab.pt.fcu, decl)
            .and_then(|(_, item)| match &item.kind {
                crate::hir_repr::OwnedItemKind::Fn(s, _)
                | crate::hir_repr::OwnedItemKind::Case(s, _)
                | crate::hir_repr::OwnedItemKind::FnDeclaration(s) => {
                    s.params.iter().position(|p| {
                        matches!(p.ty.kind, crate::hir_repr::OwnedTyParamKind::Variadic(..))
                    })
                }
                _ => None,
            });

    let variadic_is_collector = |pool: &semantic_pool::SemanticPool, pt: TermId| -> bool {
        matches!(
            pool.view(pt),
            TermData::Tuple(_)
                | TermData::NormalForm { .. }
                | TermData::Record(_)
                | TermData::Nominal { .. }
        )
    };

    // Helper: compute contextual expected `TypeRef` for positional argument `param_idx`.
    let compute_param_expected = |elab: &mut UnitElab<'_, '_, '_>,
                                  param_idx: usize,
                                  allow_partial_clauses: bool,
                                  dep_vals: &[TermId],
                                  has_dep: bool|
     -> Option<TypeRef> {
        let is_variadic_slot = variadic_param_idx.is_some_and(|v_idx| param_idx >= v_idx);
        let lookup_idx = if is_variadic_slot {
            variadic_param_idx.unwrap()
        } else {
            param_idx
        };
        let &pt = param_tys.get(lookup_idx)?;
        if pt == TermId::ANY_TYPE {
            return None;
        }
        let (pt_dep, clause_depth) = if has_dep {
            (subst_term(elab.pool(), elab.tid(), pt, 0, dep_vals), 0u32)
        } else {
            (pt, 1u32)
        };
        if is_variadic_slot && variadic_is_collector(elab.pool(), pt_dep) {
            return None;
        }
        let raw_tr = if clause_metas.is_empty() {
            Some(TypeRef::from_closed(pt_dep))
        } else if allow_partial_clauses {
            let solved_clauses: SmallVec<[TermId; 8]> = clause_metas
                .iter()
                .map(|&m| {
                    freeze_type_ref(&elab.inf, elab.pool(), elab.tid(), m)
                        .map(|tr| tr.core)
                        .unwrap_or(TermId::ANY_TYPE)
                })
                .collect();
            let subst_core = subst_term(
                elab.pool(),
                elab.tid(),
                pt_dep,
                clause_depth,
                &solved_clauses,
            );
            Some(TypeRef::from_closed(subst_core))
        } else {
            let shifted = if clause_depth == 1 {
                semantic_pool::shift_bound(elab.pool(), elab.tid(), pt_dep, -1, 1)
            } else {
                pt_dep
            };
            let inst = elab
                .inf
                .instantiate(shifted, fcu::RuntimeEnvId::EMPTY, &clause_metas);
            freeze_type_ref(&elab.inf, elab.pool(), elab.tid(), inst).ok()
        };
        raw_tr.and_then(|tr| {
            let norm_core = crate::sigs::normalize_deferred_error_result(exec, elab.pt, tr.core);
            if is_variadic_slot && variadic_is_collector(elab.pool(), norm_core) {
                return None;
            }
            let env = if tr.env != fcu::RuntimeEnvId::EMPTY
                && term_contains_hole(elab.pool(), norm_core, 0)
            {
                tr.env
            } else {
                fcu::RuntimeEnvId::EMPTY
            };
            Some(TypeRef::new(norm_core, env))
        })
    };

    // Extract callee parameter sorts once so `elaborate_one_pos` and staging enforcement share them.
    let callee_param_sorts: SmallVec<[Sort; 8]> = {
        let mut sig_inner = sig_data.sig;
        for _ in 0..4 {
            match elab.pool().view(sig_inner) {
                TermData::PureFunction(i)
                | TermData::UnsafeFunction(i)
                | TermData::ComptimeFunction(i)
                | TermData::AbiFunction { inner: i, .. }
                | TermData::NormalFormFunction { inner: i, .. } => sig_inner = i,
                _ => break,
            }
        }
        match elab.pool().view(sig_inner) {
            TermData::Function { params, .. } => params.iter().map(|p| p.sort).collect(),
            _ => SmallVec::new(),
        }
    };
    let caller_is_comptime_ctx = elab.modal.contains(UnitModalFlags::IN_COMPTIME)
        || matches!(
            elab.body.header.phase(),
            Some(body_ir::FunctionPhase::Comptime | body_ir::FunctionPhase::NormalForm)
        );

    // Helper: elaborate one positional argument and unify against its callee parameter template,
    // notifying `UnitElab::norm_cont` of any newly bound `MetaId`s!
    let elaborate_one_pos = |elab: &mut UnitElab<'_, '_, '_>,
                             i: usize,
                             arg_expr: OwnedExprId,
                             allow_partial_clauses: bool,
                             dep_vals: &mut SmallVec<[TermId; 8]>,
                             has_dep: &mut bool|
     -> ElabResult<(ExprId, TypeRef)> {
        let param_idx = base_offset + i;
        let param_exp =
            compute_param_expected(elab, param_idx, allow_partial_clauses, dep_vals, *has_dep);
        let prev_call_ctx = if !elab.undo.in_speculative_probe() {
            let callee_name = meta
                .map(|m| elab.pool().sym_str(m.name).to_string())
                .unwrap_or_else(|| "function".to_string());
            let (param_name, param_span, callee_file) =
                if let Some((_, callee_item)) = exec.load_decl_hir(elab.pt.fcu, decl) {
                    let f_id = meta.map_or(elab.file, |m| m.file);
                    let fallback_span = callee_item.span;
                    match &callee_item.kind {
                        crate::hir_repr::OwnedItemKind::Fn(s, _)
                        | crate::hir_repr::OwnedItemKind::FnDeclaration(s)
                        | crate::hir_repr::OwnedItemKind::Case(s, _)
                        | crate::hir_repr::OwnedItemKind::Effect(s, _) => {
                            if let Some(p) = s.params.get(param_idx) {
                                let p_name = (!p.name.is_empty()).then(|| p.name.clone());
                                (p_name, p.span, f_id)
                            } else {
                                (None, fallback_span, f_id)
                            }
                        }
                        _ => (None, fallback_span, f_id),
                    }
                } else {
                    (None, SourceSpan::DUMMY, meta.map_or(elab.file, |m| m.file))
                };
            elab.active_call_context
                .replace(crate::unit_elab::CallArgDiagContext {
                    callee_name,
                    param_name,
                    param_index: param_idx,
                    callee_span: param_span,
                    callee_file,
                })
        } else {
            None
        };
        let arg_res = elaborate_expr(exec, elab, file, arg_expr, param_exp);
        if !elab.undo.in_speculative_probe() {
            elab.active_call_context = prev_call_ctx;
        }
        let (raw_ir_a, raw_a_ty) = arg_res?;
        let (mut ir_a, a_ty) =
            coerce_to_expected_wrapper(elab, raw_ir_a, raw_a_ty, param_exp, range);
        if param_idx < dep_vals.len() {
            let p_sort = callee_param_sorts
                .get(param_idx)
                .copied()
                .unwrap_or(Sort::Runtime);
            if let Some(dt) = extract_dep_param_term(elab, ir_a) {
                dep_vals[param_idx] = dt;
                *has_dep = true;
            } else if p_sort == Sort::Type || param_exp.is_some_and(|e| e.core == TermId::TYPE) {
                // Preserve symbolic/neutral NF type expressions (e.g. `meta.structs.FieldType(T, field)`,
                // `enums.VariantFieldType(Self, v, f)`) for regular `comptime U: Type` parameters,
                // and always mark `has_dep = true` so callee `Bound(0, param_idx)` never leaks!
                let scope = current_type_scope(elab);
                if let Ok(sym_ty) = eval_type_expr(exec, elab.pt, file, arg_expr, &scope)
                    && sym_ty != TermId::ANY_TYPE
                {
                    dep_vals[param_idx] = sym_ty;
                    if !caller_is_comptime_ctx {
                        ir_a = elab
                            .body
                            .emit_type_value(TypeRef::from_closed(sym_ty), a_ty, range);
                    }
                }
                *has_dep = true;
            } else if p_sort != Sort::Runtime {
                *has_dep = true;
            }
        }
        if let Some(&param_template) = param_tys.get(param_idx) {
            let (pt_dep, clause_depth) = if *has_dep {
                (
                    subst_term(elab.pool(), elab.tid(), param_template, 0, dep_vals),
                    0u32,
                )
            } else {
                (param_template, 1u32)
            };
            if !(variadic_param_idx.is_some_and(|v_idx| param_idx >= v_idx)
                && variadic_is_collector(elab.pool(), pt_dep))
            {
                let param_inf = if clause_metas.is_empty() {
                    elab.inf.frozen(TypeRef::from_closed(pt_dep))
                } else {
                    let shifted = if clause_depth == 1 {
                        semantic_pool::shift_bound(elab.pool(), elab.tid(), pt_dep, -1, 1)
                    } else {
                        pt_dep
                    };
                    elab.inf
                        .instantiate(shifted, fcu::RuntimeEnvId::EMPTY, &clause_metas)
                };
                let arg_inf = elab.inf.frozen(a_ty);
                let pool = elab.pool();
                let tid = elab.tid();
                let mut world = FcuPtcWorld::new(elab.pt.fcu);
                let mut ptc_adapter = FcuPtcAdapter::new(&elab.ptc, &mut world, tid);
                let mut budget = TyBudget::default();
                let _ = unify_with_ptc(
                    &mut elab.inf,
                    pool,
                    tid,
                    param_inf,
                    arg_inf,
                    &mut ptc_adapter,
                    UnifyOptions::default(),
                    &mut budget,
                );
                // Bridge `ContextualClosure` AND plain `Function` parameter templates against
                // `Closure` / `Function` arguments so multi-hop sibling chains (e.g.
                // `pipe(|a| a + 1, |b| b + 2, 41i32)`) solve both input and return `clause_metas`!
                let (param_ctx_opt, param_sig_opt) = match elab.pool().view(pt_dep) {
                    TermData::ContextualClosure { context, signature } => {
                        (Some(context), Some(signature))
                    }
                    TermData::Function { .. }
                    | TermData::PureFunction(_)
                    | TermData::UnsafeFunction(_) => (None, Some(pt_dep)),
                    _ => (None, None),
                };
                if let Some(param_sig) = param_sig_opt {
                    let (env_elems, arg_sig_opt): (SmallVec<[TermId; 4]>, Option<TermId>) =
                        match elab.pool().view(a_ty.core) {
                            TermData::Closure {
                                environment,
                                signature,
                            } => (environment.into_iter().collect(), Some(signature)),
                            TermData::Function { .. }
                            | TermData::PureFunction(_)
                            | TermData::UnsafeFunction(_) => (SmallVec::new(), Some(a_ty.core)),
                            _ => (SmallVec::new(), None),
                        };
                    if let Some(arg_sig) = arg_sig_opt {
                        if let Some(param_ctx) = param_ctx_opt {
                            let ctx_val = elab
                                .pool()
                                .intern_term(elab.tid(), &TermKey::ClosureContextValue(&env_elems));
                            let shift_ctx = if clause_depth == 1 {
                                semantic_pool::shift_bound(
                                    elab.pool(),
                                    elab.tid(),
                                    param_ctx,
                                    -1,
                                    1,
                                )
                            } else {
                                param_ctx
                            };
                            let ctx_inf = elab.inf.instantiate(
                                shift_ctx,
                                fcu::RuntimeEnvId::EMPTY,
                                &clause_metas,
                            );
                            let ctx_val_inf = elab.inf.frozen(TypeRef::from_closed(ctx_val));
                            let pool = elab.pool();
                            let tid = elab.tid();
                            let mut world = FcuPtcWorld::new(elab.pt.fcu);
                            let mut ptc_adapter = FcuPtcAdapter::new(&elab.ptc, &mut world, tid);
                            let mut budget = TyBudget::default();
                            let _ = unify_with_ptc(
                                &mut elab.inf,
                                pool,
                                tid,
                                ctx_inf,
                                ctx_val_inf,
                                &mut ptc_adapter,
                                UnifyOptions::default(),
                                &mut budget,
                            );
                        }
                        let shift_sig = if clause_depth == 1 {
                            semantic_pool::shift_bound(elab.pool(), elab.tid(), param_sig, -1, 1)
                        } else {
                            param_sig
                        };
                        let sig_inf = elab.inf.instantiate(
                            shift_sig,
                            fcu::RuntimeEnvId::EMPTY,
                            &clause_metas,
                        );
                        let arg_sig_inf = elab.inf.frozen(TypeRef::new(arg_sig, a_ty.env));
                        let pool = elab.pool();
                        let tid = elab.tid();
                        let mut world = FcuPtcWorld::new(elab.pt.fcu);
                        let mut ptc_adapter = FcuPtcAdapter::new(&elab.ptc, &mut world, tid);
                        let mut budget = TyBudget::default();
                        let _ = unify_with_ptc(
                            &mut elab.inf,
                            pool,
                            tid,
                            sig_inf,
                            arg_sig_inf,
                            &mut ptc_adapter,
                            UnifyOptions::default(),
                            &mut budget,
                        );
                        let fn_inner_depth = clause_depth + 1;
                        let (p_fn_params, p_fn_res) = extract_callable_sig(elab.pool(), param_sig);
                        let (a_fn_params, a_fn_res) = extract_callable_sig(elab.pool(), arg_sig);
                        for (&pp, &ap) in p_fn_params.iter().zip(a_fn_params.iter()) {
                            let sh_p = semantic_pool::shift_bound(
                                elab.pool(),
                                elab.tid(),
                                pp,
                                -(fn_inner_depth as i32),
                                fn_inner_depth,
                            );
                            let p_inf =
                                elab.inf
                                    .instantiate(sh_p, fcu::RuntimeEnvId::EMPTY, &clause_metas);
                            let a_inf = elab.inf.frozen(TypeRef::new(ap, a_ty.env));
                            let pool = elab.pool();
                            let tid = elab.tid();
                            let mut world = FcuPtcWorld::new(elab.pt.fcu);
                            let mut ptc_adapter = FcuPtcAdapter::new(&elab.ptc, &mut world, tid);
                            let mut budget = TyBudget::default();
                            let _ = unify_with_ptc(
                                &mut elab.inf,
                                pool,
                                tid,
                                p_inf,
                                a_inf,
                                &mut ptc_adapter,
                                UnifyOptions::default(),
                                &mut budget,
                            );
                        }
                        if p_fn_res != TermId::ANY_TYPE && a_fn_res != TermId::ANY_TYPE {
                            let sh_r = semantic_pool::shift_bound(
                                elab.pool(),
                                elab.tid(),
                                p_fn_res,
                                -(fn_inner_depth as i32),
                                fn_inner_depth,
                            );
                            let r_inf =
                                elab.inf
                                    .instantiate(sh_r, fcu::RuntimeEnvId::EMPTY, &clause_metas);
                            let ar_inf = elab.inf.frozen(TypeRef::new(a_fn_res, a_ty.env));
                            let pool = elab.pool();
                            let tid = elab.tid();
                            let mut world = FcuPtcWorld::new(elab.pt.fcu);
                            let mut ptc_adapter = FcuPtcAdapter::new(&elab.ptc, &mut world, tid);
                            let mut budget = TyBudget::default();
                            let _ = unify_with_ptc(
                                &mut elab.inf,
                                pool,
                                tid,
                                r_inf,
                                ar_inf,
                                &mut ptc_adapter,
                                UnifyOptions::default(),
                                &mut budget,
                            );
                        }
                    }
                }
                // Wake any `WaitTicket`s in `UnitElab::norm_cont` watching newly solved `MetaId`s!
                elab.poll_watched_metas();
            }
        }
        Ok((ir_a, a_ty))
    };

    // Helper: collect the unresolved `MetaId`s blocking parameter `param_idx`'s contextual input type.
    let blocking_metas_for_param = |elab: &mut UnitElab<'_, '_, '_>,
                                    param_idx: usize,
                                    dep_vals: &[TermId],
                                    has_dep: bool|
     -> SmallVec<[semantic_pool::MetaId; 4]> {
        let mut out = SmallVec::new();
        if clause_metas.is_empty() {
            return out;
        }
        let Some(&pt) = param_tys.get(param_idx) else {
            return out;
        };
        if pt == TermId::ANY_TYPE {
            return out;
        }
        let (pt_dep, clause_depth) = if has_dep {
            (subst_term(elab.pool(), elab.tid(), pt, 0, dep_vals), 0u32)
        } else {
            (pt, 1u32)
        };
        // For callable parameters (closures), prioritize waiting on the closure's INPUT
        // parameter types (`T` in `fn(T) -> U`) rather than its return type `U` (which the
        // closure itself produces!).
        let check_terms: SmallVec<[TermId; 4]> = match elab.pool().view(pt_dep) {
            TermData::ContextualClosure { signature, .. } | TermData::Closure { signature, .. } => {
                let (fn_params, _) = extract_callable_sig(elab.pool(), signature);
                if fn_params.is_empty() {
                    smallvec::smallvec![pt_dep]
                } else {
                    fn_params
                        .into_iter()
                        .map(|pp| {
                            let d = clause_depth + 1;
                            semantic_pool::shift_bound(elab.pool(), elab.tid(), pp, -(d as i32), d)
                        })
                        .collect()
                }
            }
            TermData::Function { .. } | TermData::PureFunction(_) | TermData::UnsafeFunction(_) => {
                let (fn_params, _) = extract_callable_sig(elab.pool(), pt_dep);
                if fn_params.is_empty() {
                    smallvec::smallvec![pt_dep]
                } else {
                    fn_params
                        .into_iter()
                        .map(|pp| {
                            let d = clause_depth + 1;
                            semantic_pool::shift_bound(elab.pool(), elab.tid(), pp, -(d as i32), d)
                        })
                        .collect()
                }
            }
            _ => {
                let shifted = if clause_depth == 1 {
                    semantic_pool::shift_bound(elab.pool(), elab.tid(), pt_dep, -1, 1)
                } else {
                    pt_dep
                };
                smallvec::smallvec![shifted]
            }
        };
        for ct in check_terms {
            let inst = elab
                .inf
                .instantiate(ct, fcu::RuntimeEnvId::EMPTY, &clause_metas);
            for m in collect_unresolved_metas(&elab.inf, elab.pool(), inst) {
                if !out.contains(&m) {
                    out.push(m);
                }
            }
        }
        out
    };

    // Enforce comptime/runtime staging on call arguments: in runtime contexts, a `comptime`
    // parameter (or any parameter of a `comptime fn`) cannot receive an expression depending
    // on a runtime local or parameter (`fn f(comptime n: i32)`, `comptime fn twice(x: i32)`).
    if !elab.modal.contains(UnitModalFlags::IN_COMPTIME)
        && !elab.modal.contains(UnitModalFlags::IN_SPEC)
        && !elab.in_symbolic_inline_fallback
        && !elab.undo.in_speculative_probe()
        && elab
            .pt
            .fcu
            .decls
            .meta(elab.owner_decl)
            .is_none_or(|m| !m.flags.contains(DeclFlags::IS_SPEC))
        && meta.is_none_or(|m| !m.flags.contains(DeclFlags::IS_SPEC))
    {
        let callee_is_comptime = meta.is_some_and(|m| {
            m.kind == DeclKind::Function && m.flags.contains(DeclFlags::IS_COMPTIME)
        });
        let mut sig_inner = sig_data.sig;
        for _ in 0..4 {
            match elab.pool().view(sig_inner) {
                TermData::PureFunction(i)
                | TermData::UnsafeFunction(i)
                | TermData::ComptimeFunction(i)
                | TermData::AbiFunction { inner: i, .. }
                | TermData::NormalFormFunction { inner: i, .. } => sig_inner = i,
                _ => break,
            }
        }
        let param_sorts: SmallVec<[Sort; 8]> = match elab.pool().view(sig_inner) {
            TermData::Function { params, .. } => params.iter().map(|p| p.sort).collect(),
            _ => SmallVec::new(),
        };
        for (i, &arg_expr) in positional_hir.iter().enumerate() {
            let param_idx = base_offset + i;
            let param_requires_comptime = callee_is_comptime
                || param_sorts
                    .get(param_idx)
                    .is_some_and(|&s| s != Sort::Runtime);
            if param_requires_comptime && expr_uses_runtime_local(elab, file, arg_expr) {
                let diag = elab.emit_error(
                    file.expr(arg_expr).span,
                    Some(2268),
                    "comptime parameter requires a compile-time constant argument, found runtime expression",
                );
                return Err(ElabError::Failed(diag));
            }
        }
    }

    // Sweep 1: Park contextual arguments with unresolved blocking `MetaId`s into `GoalQueue`;
    // elaborate all immediately ready sibling arguments and wake ready `WaitTicket`s!
    for (i, &arg_expr) in positional_hir.iter().enumerate() {
        let param_idx = base_offset + i;
        let is_contextual = match &file.expr(arg_expr).kind {
            OwnedExprKind::Closure { params, .. } => params.iter().any(|p| p.ty.is_none()),
            OwnedExprKind::Lit(OwnedLit::Integer(raw)) => split_numeric_suffix(raw).1.is_none(),
            OwnedExprKind::Lit(OwnedLit::Float(raw)) => split_float_suffix(raw).1.is_none(),
            _ => false,
        };
        if is_contextual {
            let blocking =
                blocking_metas_for_param(elab, param_idx, &dep_param_vals, has_dep_param_val);
            if !blocking.is_empty() {
                let obs: SmallVec<[(WaitKey, u64); 4]> = blocking
                    .iter()
                    .map(|&m| {
                        let k = WaitKey::InferVar(m);
                        (k, elab.norm_cont.queue.observe_generation(k))
                    })
                    .collect();
                let (gid, _tickets) = elab.norm_cont.queue.spawn_parked_many(
                    (named_args.len() + i) as u32,
                    file.expr(arg_expr).span,
                    SmallVec::new(),
                    &obs,
                    DeferredGoalKind::DeferredArgCheck {
                        call_site: call_site_id,
                        arg_index: i as u32,
                        param_index: param_idx as u32,
                        hir_expr: arg_expr,
                        blocking_metas: blocking,
                    },
                );
                deferred_arg_goals.push((gid, i, arg_expr));
                continue;
            }
        }
        let allow_partial = matches!(file.expr(arg_expr).kind, OwnedExprKind::Closure { .. });
        let pair = elaborate_one_pos(
            elab,
            i,
            arg_expr,
            allow_partial,
            &mut dep_param_vals,
            &mut has_dep_param_val,
        )?;
        elaborated_pos[i] = Some(pair);
    }

    // Drive `GoalQueue` to fixed-point for `call_site_id` (handles multi-hop sibling chains AND
    // deferred named clause type-inputs in deterministic source order!).
    let drive_call_site_queue = |elab: &mut UnitElab<'_, '_, '_>,
                                 elaborated_pos: &mut SmallVec<[Option<(ExprId, TypeRef)>; 8]>,
                                 dep_vals: &mut SmallVec<[TermId; 8]>,
                                 has_dep: &mut bool|
     -> ElabResult<()> {
        let mut guard = 0u32;
        while guard < 1024 {
            elab.poll_watched_metas();
            let Some(gid) = elab.norm_cont.queue.pop_ready_matching(|g| match &g.kind {
                DeferredGoalKind::DeferredArgCheck { call_site, .. }
                | DeferredGoalKind::DeferredTypeInput { call_site, .. } => {
                    *call_site == call_site_id
                }
                _ => false,
            }) else {
                break;
            };
            guard += 1;
            let kind_clone = elab.norm_cont.queue.goal(gid).map(|g| g.kind.clone());
            match kind_clone {
                Some(DeferredGoalKind::DeferredArgCheck {
                    arg_index,
                    param_index,
                    hir_expr,
                    ..
                }) => {
                    let idx = arg_index as usize;
                    if elaborated_pos[idx].is_some() {
                        elab.norm_cont.queue.mark_completed(gid);
                        continue;
                    }
                    let remaining =
                        blocking_metas_for_param(elab, param_index as usize, dep_vals, *has_dep);
                    if !remaining.is_empty() {
                        // Still missing another sibling's meta — re-park cleanly!
                        let obs: SmallVec<[(WaitKey, u64); 4]> = remaining
                            .iter()
                            .map(|&m| {
                                let k = WaitKey::InferVar(m);
                                (k, elab.norm_cont.queue.observe_generation(k))
                            })
                            .collect();
                        elab.norm_cont.queue.park_on_many(gid, &obs);
                        continue;
                    }
                    let pair = elaborate_one_pos(elab, idx, hir_expr, true, dep_vals, has_dep)?;
                    elaborated_pos[idx] = Some(pair);
                    elab.norm_cont.queue.mark_completed(gid);
                }
                Some(DeferredGoalKind::DeferredTypeInput { slot, hir_expr, .. }) => {
                    let scope = current_type_scope(elab);
                    if let Ok(cterm) = eval_type_expr(exec, elab.pt, file, hir_expr, &scope) {
                        if cterm != TermId::ANY_TYPE {
                            if let Some(&meta_id) = clause_metas.get(slot as usize) {
                                let arg_inf = elab.inf.frozen(TypeRef::from_closed(cterm));
                                let pool = elab.pool();
                                let tid = elab.tid();
                                let mut world = FcuPtcWorld::new(elab.pt.fcu);
                                let mut ptc_adapter =
                                    FcuPtcAdapter::new(&elab.ptc, &mut world, tid);
                                let mut budget = TyBudget::default();
                                let _ = unify_with_ptc(
                                    &mut elab.inf,
                                    pool,
                                    tid,
                                    meta_id,
                                    arg_inf,
                                    &mut ptc_adapter,
                                    UnifyOptions::default(),
                                    &mut budget,
                                );
                            }
                            elab.norm_cont.queue.publish_value(
                                WaitKey::TypeInputSlot {
                                    call_site: call_site_id,
                                    slot,
                                },
                                cterm,
                            );
                            elab.poll_watched_metas();
                        }
                    }
                    elab.norm_cont.queue.mark_completed(gid);
                }
                _ => {
                    elab.norm_cont.queue.mark_completed(gid);
                }
            }
        }
        Ok(())
    };

    drive_call_site_queue(
        elab,
        &mut elaborated_pos,
        &mut dep_param_vals,
        &mut has_dep_param_val,
    )?;

    // If any deferred arguments remain waiting and a bidirectional return expectation is present,
    // unify the return type against `expected` now to wake those remaining `WaitTicket`s!
    if deferred_arg_goals
        .iter()
        .any(|&(_, idx, _)| elaborated_pos[idx].is_none())
    {
        if let Some(exp) = expected {
            if !clause_metas.is_empty()
                && !crate::sigs::term_contains_any_marker(elab.pool(), exp.core, 0)
            {
                let shifted_ret =
                    semantic_pool::shift_bound(elab.pool(), elab.tid(), ret_ty, -1, 1);
                let ret_inf =
                    elab.inf
                        .instantiate(shifted_ret, fcu::RuntimeEnvId::EMPTY, &clause_metas);
                let target_inf = elab.inf.frozen(exp);
                let pool = elab.pool();
                let tid = elab.tid();
                let mut world = FcuPtcWorld::new(elab.pt.fcu);
                let mut ptc_adapter = FcuPtcAdapter::new(&elab.ptc, &mut world, tid);
                let mut budget = TyBudget::default();
                let _ = unify_with_ptc(
                    &mut elab.inf,
                    pool,
                    tid,
                    target_inf,
                    ret_inf,
                    &mut ptc_adapter,
                    UnifyOptions::default(),
                    &mut budget,
                );
                elab.poll_watched_metas();
                drive_call_site_queue(
                    elab,
                    &mut elaborated_pos,
                    &mut dep_param_vals,
                    &mut has_dep_param_val,
                )?;
            }
        }
    }

    // Drain any remaining deferred positional arguments in deterministic source order (e.g.,
    // unconstrained numeric literals defaulting to `i32` or fallback closures) and retire their
    // `WaitTicket`s cleanly!
    for &(gid, idx, arg_expr) in &deferred_arg_goals {
        if elaborated_pos[idx].is_none() {
            let pair = elaborate_one_pos(
                elab,
                idx,
                arg_expr,
                true,
                &mut dep_param_vals,
                &mut has_dep_param_val,
            )?;
            elaborated_pos[idx] = Some(pair);
        }
        elab.norm_cont.queue.mark_completed(gid);
        drive_call_site_queue(
            elab,
            &mut elaborated_pos,
            &mut dep_param_vals,
            &mut has_dep_param_val,
        )?;
    }

    // Retire any still-waiting deferred named clause goals cleanly after final sibling sweep.
    for &(gid, ci, expr_id) in &deferred_clause_goals {
        if elab.norm_cont.queue.goal(gid).is_some_and(|g| g.is_live()) {
            let scope = current_type_scope(elab);
            if let Ok(cterm) = eval_type_expr(exec, elab.pt, file, expr_id, &scope) {
                if cterm != TermId::ANY_TYPE {
                    if let Some(&meta_id) = clause_metas.get(ci) {
                        let arg_inf = elab.inf.frozen(TypeRef::from_closed(cterm));
                        let pool = elab.pool();
                        let tid = elab.tid();
                        let mut world = FcuPtcWorld::new(elab.pt.fcu);
                        let mut ptc_adapter = FcuPtcAdapter::new(&elab.ptc, &mut world, tid);
                        let mut budget = TyBudget::default();
                        let _ = unify_with_ptc(
                            &mut elab.inf,
                            pool,
                            tid,
                            meta_id,
                            arg_inf,
                            &mut ptc_adapter,
                            UnifyOptions::default(),
                            &mut budget,
                        );
                    }
                    elab.norm_cont.queue.publish_value(
                        WaitKey::TypeInputSlot {
                            call_site: call_site_id,
                            slot: ci as u32,
                        },
                        cterm,
                    );
                }
            }
            elab.norm_cont.queue.mark_completed(gid);
        }
    }

    // Combine receiver + positional args, respecting leading named-only optional parameters
    // (e.g. `fn f(comptime .mode: bool = true, value: bool, .next: bool = ...)` called as `f(false)`).
    let recv_count = pre_args.len();
    let pos_pairs: SmallVec<[(ExprId, TypeRef); 8]> =
        elaborated_pos.into_iter().flatten().collect();

    // Pack variadic arguments (`...varargs: T`) into a single tuple argument AND fill named /
    // defaulted optional ordinary parameters (`.format: str = ""`, `.max_depth: usize = 64`).
    let is_c_variadic_callee = meta.is_some_and(|m| m.flags.contains(DeclFlags::C_VARIADIC));
    let mut handled_positional_interleave = false;
    struct FallibleVariadicBinding {
        collect_expr: ExprId,
        err_tys: SmallVec<[TermId; 4]>,
        ok_local: LocalIdx,
    }
    let mut fallible_var_collectors: SmallVec<[FallibleVariadicBinding; 2]> = SmallVec::new();
    if is_c_variadic_callee {
        let fixed_count = param_tys.len();
        if !elab.undo.in_speculative_probe() && recv_count + pos_pairs.len() < fixed_count {
            let fn_name = meta
                .map(|m| elab.pool().sym_str(m.name).to_string())
                .unwrap_or_else(|| format!("decl#{}", decl.0));
            let expected_user = fixed_count.saturating_sub(recv_count);
            let diag = elab.emit_error(
                span,
                Some(2267),
                format!(
                    "too few arguments in call to C variadic function `{fn_name}`: expected at least {expected_user}, found {}",
                    pos_pairs.len()
                ),
            );
            return Err(ElabError::Failed(diag));
        }
        for (i, &(ae, aty)) in pos_pairs.iter().enumerate() {
            if recv_count + i >= fixed_count {
                pre_args.push(promote_c_variadic_arg(elab, ae, aty, range));
            } else {
                pre_args.push((ae, aty));
            }
        }
        handled_positional_interleave = true;
    } else if let Some((callee_file, callee_item)) = exec.load_decl_hir(elab.pt.fcu, decl) {
        let callee_sig = match &callee_item.kind {
            crate::hir_repr::OwnedItemKind::Fn(s, _)
            | crate::hir_repr::OwnedItemKind::Case(s, _)
            | crate::hir_repr::OwnedItemKind::FnDeclaration(s) => Some(s),
            _ => None,
        };
        if let Some(csig) = callee_sig {
            let has_leading_optional =
                csig.params
                    .iter()
                    .skip(recv_count)
                    .enumerate()
                    .any(|(i, p)| {
                        matches!(p.ty.kind, crate::hir_repr::OwnedTyParamKind::Optional(..))
                            && csig.params[recv_count + i + 1..].iter().any(|q| {
                                !matches!(
                                    q.ty.kind,
                                    crate::hir_repr::OwnedTyParamKind::Optional(..)
                                        | crate::hir_repr::OwnedTyParamKind::Variadic(..)
                                ) && !q.ty.is_implicit()
                            })
                    });
            let has_variadic = csig
                .params
                .iter()
                .any(|p| matches!(p.ty.kind, crate::hir_repr::OwnedTyParamKind::Variadic(..)));
            if !has_variadic && !elab.undo.in_speculative_probe() {
                let fn_name = meta
                    .map(|m| elab.pool().sym_str(m.name).to_string())
                    .unwrap_or_else(|| format!("decl#{}", decl.0));
                for &(n, _, _) in &named_ord_args {
                    if !csig.params.iter().any(|p| p.name.as_str() == n) {
                        let diag = elab.emit_error(
                            span,
                            Some(2267),
                            format!("unknown named argument `.{n}` in call to `{fn_name}`"),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
                if !has_leading_optional && recv_count + pos_pairs.len() > csig.params.len() {
                    let expected_user = csig.params.len().saturating_sub(recv_count);
                    let diag = elab.emit_error(
                        span,
                        Some(2267),
                        format!(
                            "too many arguments in call to `{fn_name}`: expected at most {expected_user}, found {}",
                            pos_pairs.len()
                        ),
                    );
                    return Err(ElabError::Failed(diag));
                }
            }
            if !has_leading_optional {
                for pair in &pos_pairs {
                    pre_args.push(*pair);
                }
                handled_positional_interleave = true;
            }
            let variadic_indices: SmallVec<[usize; 2]> = csig
                .params
                .iter()
                .enumerate()
                .filter_map(|(i, p)| {
                    matches!(p.ty.kind, crate::hir_repr::OwnedTyParamKind::Variadic(..))
                        .then_some(i)
                })
                .collect();
            if !variadic_indices.is_empty() {
                if !handled_positional_interleave {
                    for pair in &pos_pairs {
                        pre_args.push(*pair);
                    }
                    handled_positional_interleave = true;
                }
                let use_comptime_collector = elab.modal.contains(UnitModalFlags::IN_COMPTIME)
                    || meta.is_some_and(|m| m.flags.contains(DeclFlags::IS_COMPTIME))
                    || matches!(
                        elab.body.header.phase(),
                        Some(body_ir::FunctionPhase::Comptime | body_ir::FunctionPhase::NormalForm)
                    );
                let fn_name = meta
                    .map(|m| elab.pool().sym_str(m.name).to_string())
                    .unwrap_or_else(|| format!("decl#{}", decl.0));
                // Named args that do NOT match any non-variadic parameter belong to an extended
                // variadic property collector (`...symbols: meta.Map<Symbol, Any>` / `Object`).
                let ext_named_args: SmallVec<[(&str, ExprId, TypeRef); 4]> = named_ord_args
                    .iter()
                    .copied()
                    .filter(|&(n, _, _)| {
                        !csig.params.iter().any(|p| {
                            !matches!(p.ty.kind, crate::hir_repr::OwnedTyParamKind::Variadic(..))
                                && p.name.as_str() == n
                        })
                    })
                    .collect();
                let resolve_var_param_ty =
                    |elab: &mut UnitElab<'_, '_, '_>, p_idx: usize| -> Option<TermId> {
                        let &pt = param_tys.get(p_idx)?;
                        if pt == TermId::ANY_TYPE {
                            return None;
                        }
                        let (pt_dep, clause_depth) = if has_dep_param_val {
                            (
                                subst_term(elab.pool(), elab.tid(), pt, 0, &dep_param_vals),
                                0u32,
                            )
                        } else {
                            (pt, 1u32)
                        };
                        let resolved = if clause_metas.is_empty() {
                            pt_dep
                        } else {
                            let solved: SmallVec<[TermId; 8]> = clause_metas
                                .iter()
                                .map(|&m| {
                                    freeze_type_ref(&elab.inf, elab.pool(), elab.tid(), m)
                                        .map(|tr| tr.core)
                                        .unwrap_or(TermId::ANY_TYPE)
                                })
                                .collect();
                            subst_term(elab.pool(), elab.tid(), pt_dep, clause_depth, &solved)
                        };
                        (resolved != TermId::ANY_TYPE).then_some(resolved)
                    };
                let first_v_idx = variadic_indices[0];
                if pre_args.len() >= first_v_idx {
                    let tail: SmallVec<[(ExprId, TypeRef); 8]> =
                        pre_args.drain(first_v_idx..).collect();
                    let is_dual_variadic = variadic_indices.len() >= 2;
                    let build_ext_arg = |exec: &FcuElabExecutor,
                                         elab: &mut UnitElab<'_, '_, '_>,
                                         v_idx: usize,
                                         entries_src: &[(&str, ExprId, TypeRef)]|
                     -> ElabResult<(ExprId, TypeRef)> {
                        let mut out_entries = Vec::with_capacity(entries_src.len());
                        let mut fields = SmallVec::<[(fcu::SymId, TermId); 8]>::new();
                        for &(n, ne, nt) in entries_src {
                            let sym = elab.intern_sym(n);
                            fields.push((sym, nt.core));
                            out_entries.push(body_ir::ObjectEntry {
                                name: OptSymId::some(sym),
                                value: ne,
                            });
                        }
                        let rec_ty = TypeRef::from_closed(
                            elab.pool()
                                .intern_term(elab.tid(), &TermKey::Record(&fields)),
                        );
                        let rec_e = if use_comptime_collector {
                            elab.body.emit_object(&out_entries, rec_ty, range)
                        } else {
                            let vals: SmallVec<[ExprId; 8]> =
                                out_entries.iter().map(|oe| oe.value).collect();
                            elab.body.emit_anon_record(&vals, rec_ty, range)
                        };
                        if let Some(target_ty) = resolve_var_param_ty(elab, v_idx) {
                            if use_comptime_collector
                                && !matches!(
                                    elab.pool().view(target_ty),
                                    TermData::Record(_)
                                        | TermData::Bound { .. }
                                        | TermData::Rigid { .. }
                                )
                            {
                                let coll_sym =
                                    elab.intern_sym("comptime_extended_variadic_collect");
                                let target_inf = elab.inf.frozen(TypeRef::from_closed(target_ty));
                                if let Some(coll_m) =
                                    find_trait_method_for_receiver(exec, elab, target_inf, coll_sym)
                                {
                                    let mut coll_clauses: SmallVec<[TermId; 4]> = SmallVec::new();
                                    if let Some(mp) =
                                        elab.pt.fcu.decls.meta(coll_m).and_then(|m| m.parent.get())
                                        && let Ok(impl_hdr) =
                                            elab.pt.ensure_impl_header(mp, exec).copied()
                                    {
                                        let mut matched: SmallVec<[TermId; 8]> = SmallVec::new();
                                        if crate::sigs::match_impl_subject_pattern_sigs(
                                            elab.pool(),
                                            impl_hdr.subject,
                                            target_ty,
                                            &mut matched,
                                        ) {
                                            coll_clauses.extend_from_slice(&matched);
                                        }
                                    }
                                    coll_clauses.push(rec_ty.core);
                                    return finish_decl_call_full(
                                        exec,
                                        elab,
                                        file,
                                        coll_m,
                                        vec![(rec_e, rec_ty)],
                                        &coll_clauses,
                                        &[],
                                        &[],
                                        &[],
                                        &[],
                                        Some(TypeRef::from_closed(target_ty)),
                                        None,
                                        span,
                                    );
                                }
                            } else if !use_comptime_collector
                                && !matches!(
                                    elab.pool().view(target_ty),
                                    TermData::Record(_)
                                        | TermData::Bound { .. }
                                        | TermData::Rigid { .. }
                                )
                            {
                                if let Some(collected) = invoke_runtime_variadic_collector(
                                    exec,
                                    elab,
                                    file,
                                    target_ty,
                                    &[],
                                    rec_e,
                                    rec_ty,
                                    "extended_variadic_init",
                                    "extended_variadic_collect",
                                    span,
                                    range,
                                )? {
                                    return Ok(collected);
                                }
                            }
                        }
                        if let Some(&param_ty) = param_tys.get(v_idx) {
                            if !clause_metas.is_empty() && param_ty != TermId::ANY_TYPE {
                                let shifted_param = semantic_pool::shift_bound(
                                    elab.pool(),
                                    elab.tid(),
                                    param_ty,
                                    -1,
                                    1,
                                );
                                let p_inst = elab.inf.instantiate(
                                    shifted_param,
                                    fcu::RuntimeEnvId::EMPTY,
                                    &clause_metas,
                                );
                                let a_inf = elab.inf.frozen(rec_ty);
                                let pool = elab.pool();
                                let tid = elab.tid();
                                let mut world = FcuPtcWorld::new(elab.pt.fcu);
                                let mut ptc_adapter =
                                    FcuPtcAdapter::new(&elab.ptc, &mut world, tid);
                                let mut budget = TyBudget::default();
                                let _ = unify_with_ptc(
                                    &mut elab.inf,
                                    pool,
                                    tid,
                                    p_inst,
                                    a_inf,
                                    &mut ptc_adapter,
                                    UnifyOptions::default(),
                                    &mut budget,
                                );
                            }
                        }
                        Ok((rec_e, rec_ty))
                    };
                    let mut build_pos_arg = |exec: &FcuElabExecutor,
                                             elab: &mut UnitElab<'_, '_, '_>,
                                             v_idx: usize,
                                             pos_tail: &[(ExprId, TypeRef)]|
                     -> ElabResult<(ExprId, TypeRef)> {
                        let target_ty_opt = resolve_var_param_ty(elab, v_idx);
                        if let Some(target_ty) = target_ty_opt {
                            let is_empty_tuple = match elab.pool().view(target_ty) {
                                TermData::Tuple(es) => es.is_empty(),
                                TermData::NormalForm { head, .. }
                                    if exec.comptime_services.normal_form_role(head)
                                        == Some(semantic_pool::NormalFormRole::Tuple) =>
                                {
                                    crate::sigs::extract_subject_clause_args(elab.pool(), target_ty)
                                        .is_empty()
                                }
                                _ => false,
                            };
                            if is_empty_tuple && !pos_tail.is_empty() {
                                if !elab.undo.in_speculative_probe() {
                                    let pname = csig.params[v_idx].name.as_str();
                                    let diag = elab.emit_error(
                                        span,
                                        Some(2267),
                                        format!(
                                            "unexpected positional arguments in call to `{fn_name}`: parameter `...{pname}` accepts 0 positional arguments, found {}",
                                            pos_tail.len()
                                        ),
                                    );
                                    return Err(ElabError::Failed(diag));
                                }
                            }
                        }
                        let tail_exprs: SmallVec<[ExprId; 8]> =
                            pos_tail.iter().map(|&(e, _)| e).collect();
                        let tail_tys: SmallVec<[TermId; 8]> =
                            pos_tail.iter().map(|&(_, t)| t.core).collect();
                        let tup_core = elab
                            .pool()
                            .intern_term(elab.tid(), &TermKey::Tuple(&tail_tys));
                        let tup_ty = TypeRef::from_closed(tup_core);
                        let tup_e = elab.body.emit_tuple(&tail_exprs, tup_ty, range);
                        if let Some(target_ty) = target_ty_opt {
                            let is_raw_tuple =
                                matches!(elab.pool().view(target_ty), TermData::Tuple(_))
                                    || matches!(
                                        elab.pool().view(target_ty),
                                        TermData::NormalForm { head, .. }
                                            if exec.comptime_services.normal_form_role(head)
                                                == Some(semantic_pool::NormalFormRole::Tuple)
                                    );
                            let is_non_structural = !is_raw_tuple
                                && !matches!(
                                    elab.pool().view(target_ty),
                                    TermData::Record(_)
                                        | TermData::Bound { .. }
                                        | TermData::Rigid { .. }
                                );
                            if is_non_structural && use_comptime_collector {
                                let coll_sym = elab.intern_sym("comptime_variadic_collect");
                                let target_inf = elab.inf.frozen(TypeRef::from_closed(target_ty));
                                if let Some(coll_m) =
                                    find_trait_method_for_receiver(exec, elab, target_inf, coll_sym)
                                {
                                    let mut coll_clauses: SmallVec<[TermId; 4]> = SmallVec::new();
                                    if let Some(mp) =
                                        elab.pt.fcu.decls.meta(coll_m).and_then(|m| m.parent.get())
                                        && let Ok(impl_hdr) =
                                            elab.pt.ensure_impl_header(mp, exec).copied()
                                    {
                                        let mut matched: SmallVec<[TermId; 8]> = SmallVec::new();
                                        if crate::sigs::match_impl_subject_pattern_sigs(
                                            elab.pool(),
                                            impl_hdr.subject,
                                            target_ty,
                                            &mut matched,
                                        ) {
                                            coll_clauses.extend_from_slice(&matched);
                                        }
                                    }
                                    coll_clauses.push(tup_ty.core);
                                    return finish_decl_call_full(
                                        exec,
                                        elab,
                                        file,
                                        coll_m,
                                        vec![(tup_e, tup_ty)],
                                        &coll_clauses,
                                        &[],
                                        &[],
                                        &[],
                                        &[],
                                        Some(TypeRef::from_closed(target_ty)),
                                        None,
                                        span,
                                    );
                                }
                                let try_coll_sym = elab.intern_sym("comptime_try_variadic_collect");
                                if let Some(coll_m) = find_trait_method_for_receiver(
                                    exec,
                                    elab,
                                    target_inf,
                                    try_coll_sym,
                                ) {
                                    let mut coll_clauses: SmallVec<[TermId; 4]> = SmallVec::new();
                                    if let Some(mp) =
                                        elab.pt.fcu.decls.meta(coll_m).and_then(|m| m.parent.get())
                                        && let Ok(impl_hdr) =
                                            elab.pt.ensure_impl_header(mp, exec).copied()
                                    {
                                        let mut matched: SmallVec<[TermId; 8]> = SmallVec::new();
                                        if crate::sigs::match_impl_subject_pattern_sigs(
                                            elab.pool(),
                                            impl_hdr.subject,
                                            target_ty,
                                            &mut matched,
                                        ) {
                                            coll_clauses.extend_from_slice(&matched);
                                        }
                                    }
                                    coll_clauses.push(tup_ty.core);
                                    let (res_e, res_ty) = finish_decl_call_full(
                                        exec,
                                        elab,
                                        file,
                                        coll_m,
                                        vec![(tup_e, tup_ty)],
                                        &coll_clauses,
                                        &[],
                                        &[],
                                        &[],
                                        &[],
                                        None,
                                        None,
                                        span,
                                    )?;
                                    if let TermData::ErrorResult { errors, result } =
                                        elab.pool().view(res_ty.core)
                                    {
                                        let err_tys: SmallVec<[TermId; 4]> =
                                            errors.into_iter().collect();
                                        if !err_tys.is_empty() {
                                            let ok_ty = TypeRef::new(result, res_ty.env);
                                            let ok_local = elab.alloc_local(
                                                ok_ty,
                                                LocalSlotFlags::IMMUTABLE
                                                    | LocalSlotFlags::SYNTHETIC,
                                                crate::locals::NO_HIR_LOCAL,
                                                OptSymId::NONE,
                                            );
                                            fallible_var_collectors.push(FallibleVariadicBinding {
                                                collect_expr: res_e,
                                                err_tys,
                                                ok_local,
                                            });
                                            let loc_e =
                                                elab.body.emit_local(ok_local, ok_ty, range);
                                            return Ok((loc_e, ok_ty));
                                        }
                                    }
                                    return Ok((res_e, res_ty));
                                }
                            } else if is_non_structural && !use_comptime_collector {
                                let mut var_carried_env: SmallVec<[OwnedExprId; 4]> =
                                    SmallVec::new();
                                if let Some(param_ty_e) = match &csig.params[v_idx].ty.kind {
                                    crate::hir_repr::OwnedTyParamKind::Variadic(_, e)
                                    | crate::hir_repr::OwnedTyParamKind::Optional(_, e, _) => {
                                        Some(*e)
                                    }
                                    _ => None,
                                } {
                                    collect_type_expr_runtime_args(
                                        exec,
                                        elab,
                                        &callee_file,
                                        param_ty_e,
                                        &mut var_carried_env,
                                        0,
                                    );
                                }
                                let env_file: &OwnedFileHir = if var_carried_env.is_empty() {
                                    file
                                } else {
                                    &callee_file
                                };
                                if let Some(collected) = invoke_runtime_variadic_collector(
                                    exec,
                                    elab,
                                    env_file,
                                    target_ty,
                                    &var_carried_env,
                                    tup_e,
                                    tup_ty,
                                    "variadic_init",
                                    "variadic_collect",
                                    span,
                                    range,
                                )? {
                                    return Ok(collected);
                                }
                                if let Some((res_e, res_ty)) = invoke_runtime_variadic_collector(
                                    exec,
                                    elab,
                                    env_file,
                                    target_ty,
                                    &var_carried_env,
                                    tup_e,
                                    tup_ty,
                                    "try_variadic_init",
                                    "try_variadic_collect",
                                    span,
                                    range,
                                )? {
                                    if let TermData::ErrorResult { errors, result } =
                                        elab.pool().view(res_ty.core)
                                    {
                                        let err_tys: SmallVec<[TermId; 4]> =
                                            errors.into_iter().collect();
                                        if !err_tys.is_empty() {
                                            let ok_ty = TypeRef::new(result, res_ty.env);
                                            let ok_local = elab.alloc_local(
                                                ok_ty,
                                                LocalSlotFlags::IMMUTABLE
                                                    | LocalSlotFlags::SYNTHETIC,
                                                crate::locals::NO_HIR_LOCAL,
                                                OptSymId::NONE,
                                            );
                                            fallible_var_collectors.push(FallibleVariadicBinding {
                                                collect_expr: res_e,
                                                err_tys,
                                                ok_local,
                                            });
                                            let loc_e =
                                                elab.body.emit_local(ok_local, ok_ty, range);
                                            return Ok((loc_e, ok_ty));
                                        }
                                    }
                                    return Ok((res_e, res_ty));
                                }
                            }
                        }
                        Ok((tup_e, tup_ty))
                    };
                    if is_dual_variadic {
                        let pos_vi = variadic_indices[0];
                        let ext_vi = variadic_indices[1];
                        let pos_arg = build_pos_arg(exec, elab, pos_vi, &tail)?;
                        pre_args.push(pos_arg);
                        // Fill any intervening parameters between pos_vi and ext_vi if present.
                        for mid_idx in (pos_vi + 1)..ext_vi {
                            let fp = &csig.params[mid_idx];
                            if let Some(&(_, ne, nt)) = named_ord_args
                                .iter()
                                .find(|&&(n, _, _)| n == fp.name.as_str())
                            {
                                pre_args.push((ne, nt));
                            } else if let crate::hir_repr::OwnedTyParamKind::Optional(_, _, def_e) =
                                &fp.ty.kind
                                && !def_e.is_none()
                            {
                                let def_res = elaborate_callee_default_arg(
                                    exec,
                                    elab,
                                    decl,
                                    meta,
                                    &callee_file,
                                    csig,
                                    &type_param_decls,
                                    &clause_metas,
                                    &dep_param_vals,
                                    &mut pre_args,
                                    mid_idx,
                                    *def_e,
                                    None,
                                    range,
                                )?;
                                pre_args.push(def_res);
                            }
                        }
                        let ext_arg = build_ext_arg(exec, elab, ext_vi, &ext_named_args)?;
                        pre_args.push(ext_arg);
                    } else if tail.len() == 1
                        && matches!(elab.pool().view(tail[0].1.core), TermData::Record(_))
                    {
                        // Single anonymous record literal (`f { a: true, b: false }`) already
                        // carries its collected record type; invoke `ExtendedVariadicCollector`
                        // when the target variadic parameter is a non-record collector type!
                        let mut pushed = false;
                        if !use_comptime_collector
                            && let Some(target_ty) = resolve_var_param_ty(elab, first_v_idx)
                            && !matches!(
                                elab.pool().view(target_ty),
                                TermData::Record(_)
                                    | TermData::Bound { .. }
                                    | TermData::Rigid { .. }
                            )
                            && let Some(collected) = invoke_runtime_variadic_collector(
                                exec,
                                elab,
                                file,
                                target_ty,
                                &[],
                                tail[0].0,
                                tail[0].1,
                                "extended_variadic_init",
                                "extended_variadic_collect",
                                span,
                                range,
                            )?
                        {
                            pre_args.push(collected);
                            pushed = true;
                        }
                        if !pushed {
                            pre_args.push(tail[0]);
                        }
                    } else if tail.is_empty() && !ext_named_args.is_empty() {
                        let ext_arg = build_ext_arg(exec, elab, first_v_idx, &ext_named_args)?;
                        pre_args.push(ext_arg);
                    } else {
                        let pos_arg = build_pos_arg(exec, elab, first_v_idx, &tail)?;
                        pre_args.push(pos_arg);
                    }
                }
            }
            if (!has_variadic && has_leading_optional) || pre_args.len() < csig.params.len() {
                let mut pos_cursor = 0usize;
                let start_idx = if has_leading_optional {
                    handled_positional_interleave = true;
                    recv_count
                } else {
                    pre_args.len()
                };
                for p_idx in start_idx..csig.params.len() {
                    let fp = &csig.params[p_idx];
                    if has_leading_optional
                        && !matches!(fp.ty.kind, crate::hir_repr::OwnedTyParamKind::Optional(..))
                        && !fp.ty.is_implicit()
                    {
                        if let Some(&pair) = pos_pairs.get(pos_cursor) {
                            pos_cursor += 1;
                            if p_idx < dep_param_vals.len() {
                                if let Some(dt) = extract_dep_param_term(elab, pair.0) {
                                    dep_param_vals[p_idx] = dt;
                                    has_dep_param_val = true;
                                }
                            }
                            pre_args.push(pair);
                            continue;
                        }
                    }
                    let p_exp = param_tys
                        .get(p_idx)
                        .copied()
                        .filter(|&pt| pt != TermId::ANY_TYPE)
                        .and_then(|pt| {
                            let (pt_dep, clause_depth) = if has_dep_param_val {
                                (
                                    subst_term(elab.pool(), elab.tid(), pt, 0, &dep_param_vals),
                                    0u32,
                                )
                            } else {
                                (pt, 1u32)
                            };
                            let raw_tr = if clause_metas.is_empty() {
                                Some(TypeRef::from_closed(pt_dep))
                            } else {
                                let solved_clauses: SmallVec<[TermId; 8]> = clause_metas
                                    .iter()
                                    .map(|&m| {
                                        freeze_type_ref(&elab.inf, elab.pool(), elab.tid(), m)
                                            .map(|tr| tr.core)
                                            .unwrap_or(TermId::ANY_TYPE)
                                    })
                                    .collect();
                                let subst_core = subst_term(
                                    elab.pool(),
                                    elab.tid(),
                                    pt_dep,
                                    clause_depth,
                                    &solved_clauses,
                                );
                                Some(TypeRef::from_closed(subst_core))
                            };
                            raw_tr.map(|tr| {
                                let norm_core = crate::sigs::normalize_deferred_error_result(
                                    exec, elab.pt, tr.core,
                                );
                                TypeRef::from_closed(norm_core)
                            })
                        });
                    if let Some(&(_, ne, nt)) = named_ord_args
                        .iter()
                        .find(|&&(n, _, _)| n == fp.name.as_str())
                    {
                        if p_idx < dep_param_vals.len() {
                            if let Some(dt) = extract_dep_param_term(elab, ne) {
                                dep_param_vals[p_idx] = dt;
                                has_dep_param_val = true;
                            }
                        }
                        pre_args.push((ne, nt));
                    } else if fp.ty.is_implicit() {
                        // Implicit passing:
                        // - `implicit quote` resolves its contextual binding from lexical scope;
                        // - ordinary `implicit` parameters dispatch through the `ImplicitPassing`
                        //   protocol (`builtin.protocols.implicit_passing.ImplicitPassing`),
                        //   evaluating `pass(caller, callee, calling)` at comptime and splicing
                        //   the resulting `< |- ArgType >` CMTT fragment.
                        let imp_sym = elab.intern_sym(&fp.name);
                        if fp.ty.is_quote() {
                            if let Some(loc) = elab.locals.lookup_name(imp_sym) {
                                let lty = elab.current_local_ty(loc);
                                let e = elab.body.emit_local(loc, lty, range);
                                pre_args.push((e, lty));
                            } else if !elab.undo.in_speculative_probe() {
                                let fn_name = meta
                                    .map(|m| elab.pool().sym_str(m.name).to_string())
                                    .unwrap_or_else(|| format!("decl#{}", decl.0));
                                let diag = elab.emit_error(
                                    span,
                                    Some(2267),
                                    format!(
                                        "missing implicit quote binding `{}` in call to `{fn_name}`",
                                        fp.name
                                    ),
                                );
                                return Err(ElabError::Failed(diag));
                            }
                        } else if let Some((imp_e, imp_ty)) = resolve_and_eval_implicit_passing(
                            exec, elab, decl, &fp.name, p_exp, span, range,
                        )? {
                            if p_idx < dep_param_vals.len() {
                                if let Some(dt) = extract_dep_param_term(elab, imp_e) {
                                    dep_param_vals[p_idx] = dt;
                                    has_dep_param_val = true;
                                }
                            }
                            pre_args.push((imp_e, imp_ty));
                        } else if !elab.undo.in_speculative_probe() {
                            let fn_name = meta
                                .map(|m| elab.pool().sym_str(m.name).to_string())
                                .unwrap_or_else(|| format!("decl#{}", decl.0));
                            let diag = elab.emit_error(
                                span,
                                Some(2267),
                                format!(
                                    "missing implicit argument `{}` in call to `{fn_name}`: no matching `ImplicitPassing<.{}>` implementation found",
                                    fp.name, fp.name
                                ),
                            );
                            return Err(ElabError::Failed(diag));
                        }
                    } else if let crate::hir_repr::OwnedTyParamKind::Optional(_, _, def_e) =
                        &fp.ty.kind
                    {
                        if !def_e.is_none() {
                            let def_res = elaborate_callee_default_arg(
                                exec,
                                elab,
                                decl,
                                meta,
                                &callee_file,
                                csig,
                                &type_param_decls,
                                &clause_metas,
                                &dep_param_vals,
                                &mut pre_args,
                                p_idx,
                                *def_e,
                                p_exp,
                                range,
                            );
                            if let Ok((raw_de, raw_dt)) = def_res {
                                let (de, dt) =
                                    coerce_to_expected_wrapper(elab, raw_de, raw_dt, p_exp, range);
                                if p_idx < dep_param_vals.len() {
                                    if let Some(dt_val) = extract_dep_param_term(elab, de) {
                                        dep_param_vals[p_idx] = dt_val;
                                        has_dep_param_val = true;
                                    }
                                }
                                pre_args.push((de, dt));
                            } else if let Err(e) = def_res {
                                if elab.undo.in_speculative_probe() {
                                    return Err(e);
                                }
                            }
                        }
                    } else if !elab.undo.in_speculative_probe()
                        && !matches!(fp.ty.kind, crate::hir_repr::OwnedTyParamKind::Variadic(..))
                    {
                        let fn_name = meta
                            .map(|m| elab.pool().sym_str(m.name).to_string())
                            .unwrap_or_else(|| format!("decl#{}", decl.0));
                        let diag = elab.emit_error(
                            span,
                            Some(2267),
                            format!(
                                "missing required argument `{}` in call to `{fn_name}`",
                                fp.name
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
                if has_leading_optional
                    && pos_cursor < pos_pairs.len()
                    && !elab.undo.in_speculative_probe()
                {
                    let fn_name = meta
                        .map(|m| elab.pool().sym_str(m.name).to_string())
                        .unwrap_or_else(|| format!("decl#{}", decl.0));
                    let diag = elab.emit_error(
                        span,
                        Some(2267),
                        format!(
                            "too many positional arguments in call to `{fn_name}`: found {} extra argument(s)",
                            pos_pairs.len() - pos_cursor
                        ),
                    );
                    return Err(ElabError::Failed(diag));
                }
            }
        }
    }
    if !handled_positional_interleave {
        pre_args.extend(pos_pairs);
    }

    // Bidirectional return-type inference: unify instantiated `ret_ty` against `expected`
    // (including lifted `ErrorResult.result` / `Optional.inner`) so calls like `HashMap.new()`
    // or `Vec.new()` solve their unsolved `clause_metas` (`K, V, H, A, allocator`)!
    if let Some(exp) = expected {
        if !clause_metas.is_empty()
            && !crate::sigs::term_contains_any_marker(elab.pool(), exp.core, 0)
        {
            let shifted_ret = semantic_pool::shift_bound(elab.pool(), elab.tid(), ret_ty, -1, 1);
            let ret_inf =
                elab.inf
                    .instantiate(shifted_ret, fcu::RuntimeEnvId::EMPTY, &clause_metas);
            let mut try_targets: SmallVec<[TypeRef; 3]> = SmallVec::new();
            try_targets.push(exp);
            match elab.pool().view(exp.core) {
                TermData::ErrorResult { result, .. } | TermData::Computation { result, .. } => {
                    try_targets.push(TypeRef::new(result, exp.env));
                    if let TermData::Optional(inner) = elab.pool().view(result) {
                        try_targets.push(TypeRef::new(inner, exp.env));
                    }
                }
                TermData::Optional(inner) => {
                    try_targets.push(TypeRef::new(inner, exp.env));
                }
                _ => {}
            }
            for target_tr in try_targets {
                let target_inf = elab.inf.frozen(target_tr);
                let pool = elab.pool();
                let tid = elab.tid();
                let mut world = FcuPtcWorld::new(elab.pt.fcu);
                let mut ptc_adapter = FcuPtcAdapter::new(&elab.ptc, &mut world, tid);
                let mut budget = TyBudget::default();
                if unify_with_ptc(
                    &mut elab.inf,
                    pool,
                    tid,
                    target_inf,
                    ret_inf,
                    &mut ptc_adapter,
                    UnifyOptions::default(),
                    &mut budget,
                )
                .is_ok()
                {
                    break;
                }
            }
        }
    }

    // Freeze solved clause arguments, filling in declared optional defaults (e.g.
    // `.A: Type = DefaultAllocator`, `quote .allocator: lift *A = DefaultAllocator.default`)
    // whenever a clause parameter was left unspecified at the call site.
    let mut frozen_decl_inputs: SmallVec<[TypeRef; 8]> = SmallVec::new();
    let mut frozen_core_inputs: SmallVec<[TermId; 8]> = SmallVec::new();
    for (idx, &m_id) in clause_metas.iter().enumerate() {
        let pd = type_param_decls[idx];
        let tr = if pd.sort == Sort::Runtime {
            if let Some(&(_, dep_tr, _)) =
                explicit_runtime_deps.iter().find(|&&(ci, _, _)| ci == idx)
            {
                dep_tr
            } else if let Ok(solved) = freeze_type_ref(&elab.inf, elab.pool(), elab.tid(), m_id) {
                if solved.core != TermId::ANY_TYPE {
                    // Deliver physical `env_arg_exprs` whenever a runtime `quote` dependency
                    // was inferred from a receiver's `TypeRef.env` (e.g. `zsts.ref.push(...)`
                    // where `zsts: SoaVec<..., Hole(0, Runtime)> @ env[arena]`) or forwarded
                    // from an enclosing function's `ENV_PARAM`!
                    let env_local_opt: Option<(LocalIdx, bool)> =
                        match elab.pool().view(solved.core) {
                            TermData::Hole {
                                index,
                                sort: Sort::Runtime,
                            } => {
                                if !solved.env.is_empty() {
                                    let atom_opt = elab
                                        .pool()
                                        .env_atoms(solved.env)
                                        .get(index as usize)
                                        .copied();
                                    atom_opt.and_then(|atom| match atom.as_entry() {
                                        semantic_pool::RuntimeAtomKind::Local { slot, .. } => {
                                            Some((LocalIdx(slot), true))
                                        }
                                        semantic_pool::RuntimeAtomKind::Rigid(_)
                                        | semantic_pool::RuntimeAtomKind::Bound { .. } => elab
                                            .locals
                                            .slots
                                            .iter()
                                            .enumerate()
                                            .filter(|(_, s)| {
                                                s.flags.contains(LocalSlotFlags::ENV_PARAM)
                                                    && !s.flags.contains(LocalSlotFlags::COMPTIME)
                                            })
                                            .nth(index as usize)
                                            .map(|(li, _)| (LocalIdx(li as u32), false)),
                                        _ => None,
                                    })
                                } else {
                                    elab.locals
                                        .slots
                                        .iter()
                                        .enumerate()
                                        .filter(|(_, s)| {
                                            s.flags.contains(LocalSlotFlags::ENV_PARAM)
                                                && !s.flags.contains(LocalSlotFlags::COMPTIME)
                                        })
                                        .nth(index as usize)
                                        .map(|(li, _)| (LocalIdx(li as u32), false))
                                }
                            }
                            TermData::Rigid {
                                sort: Sort::Runtime,
                                ..
                            } => elab
                                .locals
                                .slots
                                .iter()
                                .enumerate()
                                .find(|(_, s)| {
                                    s.flags.contains(LocalSlotFlags::ENV_PARAM)
                                        && !s.flags.contains(LocalSlotFlags::COMPTIME)
                                })
                                .map(|(li, _)| (LocalIdx(li as u32), false)),
                            _ => None,
                        };
                    if let Some((loc, maybe_take_ref)) = env_local_opt {
                        let loc_ty = elab.current_local_ty(loc);
                        let loc_e = elab.body.emit_local(loc, loc_ty, range);
                        let (env_e, env_ty) = if maybe_take_ref
                            && !matches!(elab.pool().view(loc_ty.core), TermData::Pointer(_))
                        {
                            let ptr_core = elab
                                .pool()
                                .intern_term(elab.tid(), &TermKey::Pointer(loc_ty.core));
                            let ptr_ty = TypeRef::new(ptr_core, loc_ty.env);
                            let ref_e = elab.body.emit_address_of(loc_e, ptr_ty, range);
                            (ref_e, ptr_ty)
                        } else {
                            (loc_e, loc_ty)
                        };
                        env_arg_exprs.push(env_e);
                        explicit_runtime_deps.push((idx, solved, env_ty));
                    }
                    solved
                } else if let Some(&fb) = fallback_clauses
                    .get(idx)
                    .filter(|&&t| t != TermId::ANY_TYPE)
                {
                    TypeRef::from_closed(fb)
                } else if pd.default_val != TermId::ANY_TYPE {
                    let def_core = subst_term(
                        elab.pool(),
                        elab.tid(),
                        pd.default_val,
                        0,
                        &frozen_core_inputs,
                    );
                    TypeRef::from_closed(def_core)
                } else {
                    let gid = elab
                        .pt
                        .fcu
                        .runtime_origins
                        .get_or_intern(GlobalRuntimeOrigin::DefaultAllocator);
                    TypeRef::from_closed(
                        elab.pool()
                            .intern_term(elab.tid(), &TermKey::RuntimeGlobal(gid)),
                    )
                }
            } else if let Some(&fb) = fallback_clauses
                .get(idx)
                .filter(|&&t| t != TermId::ANY_TYPE)
            {
                TypeRef::from_closed(fb)
            } else if pd.default_val != TermId::ANY_TYPE {
                let def_core = subst_term(
                    elab.pool(),
                    elab.tid(),
                    pd.default_val,
                    0,
                    &frozen_core_inputs,
                );
                TypeRef::from_closed(def_core)
            } else {
                let gid = elab
                    .pt
                    .fcu
                    .runtime_origins
                    .get_or_intern(GlobalRuntimeOrigin::DefaultAllocator);
                TypeRef::from_closed(
                    elab.pool()
                        .intern_term(elab.tid(), &TermKey::RuntimeGlobal(gid)),
                )
            }
        } else {
            let solved = freeze_type_ref(&elab.inf, elab.pool(), elab.tid(), m_id)
                .ok()
                .filter(|t| t.core != TermId::ANY_TYPE);
            if let Some(s) = solved {
                s
            } else if let Some(&fb) = fallback_clauses
                .get(idx)
                .filter(|&&t| t != TermId::ANY_TYPE)
            {
                TypeRef::from_closed(fb)
            } else if pd.default_val != TermId::ANY_TYPE {
                let def_core = subst_term(
                    elab.pool(),
                    elab.tid(),
                    pd.default_val,
                    0,
                    &frozen_core_inputs,
                );
                TypeRef::from_closed(def_core)
            } else {
                TypeRef::from_closed(TermId::ANY_TYPE)
            }
        };
        frozen_decl_inputs.push(tr);
        frozen_core_inputs.push(tr.core);
    }

    // Enforce callee argument types against instantiated parameter types once clause parameters
    // have been solved/frozen (catches mismatched arg types like `add(1u32, "hello")` and
    // capturing closures passed to plain `fn(...)` params like `apply_plain(3, f)`).
    if !elab.undo.in_speculative_probe() {
        let arg_start = if has_method_receiver { 1 } else { 0 };
        for arg_idx in arg_start..pre_args.len() {
            if variadic_param_idx.is_some_and(|v_idx| arg_idx >= v_idx) {
                if variadic_param_idx == Some(arg_idx)
                    && let Some(&v_pt) = param_tys.get(arg_idx)
                    && v_pt != TermId::ANY_TYPE
                {
                    let mut inst_vpt = if frozen_core_inputs.is_empty() {
                        v_pt
                    } else {
                        subst_term(elab.pool(), elab.tid(), v_pt, 1, &frozen_core_inputs)
                    };
                    if has_dep_param_val {
                        inst_vpt =
                            subst_term(elab.pool(), elab.tid(), inst_vpt, 0, &dep_param_vals);
                    }
                    inst_vpt =
                        crate::sigs::normalize_deferred_error_result(exec, elab.pt, inst_vpt);

                    let (_, packed_ty) = pre_args[arg_idx];
                    let _ = check_tuple_against_refined_expected(
                        exec,
                        elab,
                        decl,
                        meta,
                        packed_ty.core,
                        inst_vpt,
                        true,
                        span,
                    )?;
                }
                break;
            }
            let Some(&pt) = param_tys.get(arg_idx) else {
                continue;
            };
            if !elab.undo.in_speculative_probe()
                && let Some((ref_file_id, req_raw)) = elab
                    .pt
                    .fcu
                    .param_refinements
                    .read()
                    .get(&(decl, arg_idx))
                    .copied()
            {
                let (_, raw_arg_ty) = pre_args[arg_idx];
                if let Some(ref_file) = exec.load_file_hir(elab.pt.fcu, ref_file_id) {
                    if let Some(false) = eval_type_refinement_pred(
                        exec,
                        elab,
                        &ref_file,
                        OwnedExprId(req_raw),
                        raw_arg_ty.core,
                    ) {
                        let actual_s = elab.format_type_ref(raw_arg_ty);
                        let diag = elab.emit_error(
                            span,
                            Some(2202),
                            format!(
                                "argument type `{actual_s}` does not satisfy parameter refinement predicate"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
            }
            if pt == TermId::ANY_TYPE {
                continue;
            }
            let mut inst_pt = if frozen_core_inputs.is_empty() {
                pt
            } else {
                subst_term(elab.pool(), elab.tid(), pt, 1, &frozen_core_inputs)
            };
            if has_dep_param_val {
                inst_pt = subst_term(elab.pool(), elab.tid(), inst_pt, 0, &dep_param_vals);
            }
            inst_pt = crate::sigs::normalize_deferred_error_result(exec, elab.pt, inst_pt);
            let (arg_e, arg_ty) = pre_args[arg_idx];
            if inst_pt == TermId::ANY_TYPE
                || arg_ty.core == TermId::ANY_TYPE
                || arg_ty.core == TermId::NEVER
                || crate::sigs::term_contains_any_marker(elab.pool(), inst_pt, 0)
                || crate::sigs::term_contains_any_marker(elab.pool(), arg_ty.core, 0)
                || matches!(
                    elab.pool().view(arg_ty.core),
                    TermData::Primitive(Primitive::Integer | Primitive::Float)
                )
            {
                continue;
            }
            let inst_pt_env = if term_contains_hole(elab.pool(), inst_pt, 0) {
                frozen_decl_inputs
                    .iter()
                    .find_map(|t| (t.env != fcu::RuntimeEnvId::EMPTY).then_some(t.env))
                    .unwrap_or(fcu::RuntimeEnvId::EMPTY)
            } else {
                fcu::RuntimeEnvId::EMPTY
            };
            let inst_pt_tr = TypeRef::new(inst_pt, inst_pt_env);
            let (coerced_e, coerced_ty) =
                coerce_to_expected_wrapper(elab, arg_e, arg_ty, Some(inst_pt_tr), range);
            pre_args[arg_idx] = (coerced_e, coerced_ty);
            if !check_tuple_against_refined_expected(
                exec,
                elab,
                decl,
                meta,
                coerced_ty.core,
                inst_pt,
                false,
                span,
            )? {
                unify_expected(elab, coerced_ty, inst_pt_tr, span)?;
            }
        }
    }

    // Enforce callee `where T :- Trait`, `requires T == U`, `requires T != U`, and
    // `requires not (T :- Trait)` clauses against instantiated arguments (covering both
    // `where` clause arguments and regular `comptime` parameters).
    if !sig_data.capabilities.is_empty() && !elab.undo.in_speculative_probe() {
        let mut cap_args: SmallVec<[TermId; 8]> = frozen_core_inputs.clone();
        if has_dep_param_val {
            let mut cur_sig = sig_data.sig;
            for _ in 0..4 {
                match elab.pool().view(cur_sig) {
                    TermData::PureFunction(i)
                    | TermData::UnsafeFunction(i)
                    | TermData::ComptimeFunction(i)
                    | TermData::NormalFormFunction { inner: i, .. } => cur_sig = i,
                    _ => break,
                }
            }
            if let TermData::Function { params, .. } = elab.pool().view(cur_sig) {
                for (p_idx, p) in params.iter().enumerate() {
                    if p.sort != Sort::Runtime {
                        cap_args.push(
                            dep_param_vals
                                .get(p_idx)
                                .copied()
                                .unwrap_or(TermId::ANY_TYPE),
                        );
                    }
                }
            }
        }
        enforce_instantiated_capabilities(exec, elab, sig_data.capabilities, &cap_args, span)?;
    }

    // Soundness boundary between `Linear` and default-affine (`Once`) generics:
    // passing a `Linear` type into a runtime function's generic type parameter `P`
    // that is taken by value (not exclusively behind `*P`) requires `P :- Linear`,
    // otherwise the generic callee could silently drop the linear value.
    if !frozen_core_inputs.is_empty()
        && !elab.undo.in_speculative_probe()
        && !meta.is_some_and(|m| {
            m.flags.contains(DeclFlags::IS_COMPTIME)
                || matches!(
                    m.kind,
                    DeclKind::NormalFormHead
                        | DeclKind::Struct
                        | DeclKind::SyntheticStruct
                        | DeclKind::Enum
                        | DeclKind::SyntheticEnum
                        | DeclKind::Newtype
                        | DeclKind::TypeAlias
                )
        })
    {
        let linear_tr = elab.pt.fcu.protocols.linear_trait;
        let caps = fcu_tyres::decode_clauses(elab.pool(), sig_data.capabilities);
        let param_has_linear_bound = |idx: u32| -> bool {
            linear_tr.is_some_and(|lt| {
                caps.iter().any(|c| {
                    matches!(
                        c,
                        fcu_tyres::ClauseItem::TraitBound {
                            subject,
                            trait_id,
                            ..
                        } if *trait_id == lt
                            && matches!(
                                elab.pool().view(*subject),
                                TermData::Bound { index, .. } if index == idx
                            )
                    )
                })
            })
        };
        fn term_uses_bound_by_value(
            pool: &semantic_pool::SemanticPool,
            t: TermId,
            target_idx: u32,
            depth: u32,
        ) -> bool {
            if depth > 16 {
                return false;
            }
            match pool.view(t) {
                TermData::Bound { index, .. } => index == target_idx,
                TermData::Pointer(_) => false,
                TermData::Optional(inner) => {
                    term_uses_bound_by_value(pool, inner, target_idx, depth + 1)
                }
                TermData::Tuple(elems) => elems
                    .iter()
                    .any(|&e| term_uses_bound_by_value(pool, e, target_idx, depth + 1)),
                TermData::Record(fields) => fields
                    .iter()
                    .any(|&(_, ft)| term_uses_bound_by_value(pool, ft, target_idx, depth + 1)),
                TermData::ErrorResult { errors, result } => {
                    term_uses_bound_by_value(pool, result, target_idx, depth + 1)
                        || errors
                            .iter()
                            .any(|&e| term_uses_bound_by_value(pool, e, target_idx, depth + 1))
                }
                TermData::Nominal { args, .. } | TermData::NormalForm { args, .. } => args
                    .iter()
                    .any(|&a| term_uses_bound_by_value(pool, a, target_idx, depth + 1)),
                _ => false,
            }
        }
        for (idx, &arg_ty) in frozen_core_inputs.iter().enumerate() {
            if crate::sigs::is_type_linear(elab.pt.fcu, arg_ty, 0)
                && !param_has_linear_bound(idx as u32)
                && param_tys
                    .iter()
                    .any(|&pt| term_uses_bound_by_value(elab.pool(), pt, idx as u32, 0))
            {
                let arg_str = elab.format_term(arg_ty);
                let diag = elab.emit_error(
                    span,
                    Some(2237),
                    format!(
                        "cannot pass `Linear` type `{arg_str}` by value to affine generic parameter without `Linear` bound"
                    ),
                );
                return Err(ElabError::Failed(diag));
            }
        }
    }

    // Compute instantiated return type (`Bound(1, i)` inside the opened `Function` binder,
    // plus `Bound(0, k)` for dependent value/type parameters like `comptime T: Type -> List<T>`).
    let mut inst_ret_core = if frozen_core_inputs.is_empty() {
        ret_ty
    } else {
        subst_term(elab.pool(), elab.tid(), ret_ty, 1, &frozen_core_inputs)
    };
    if has_dep_param_val {
        inst_ret_core = subst_term(elab.pool(), elab.tid(), inst_ret_core, 0, &dep_param_vals);
    }
    inst_ret_core = crate::sigs::normalize_deferred_error_result(exec, elab.pt, inst_ret_core);

    // If this is an open function or carries runtime-dependent `quote` parameters, canonicalize
    // through Hole-canonical `OpenInstanceKey` + single-flight `ensure_open_instance`!
    let is_open = meta
        .is_some_and(|m| m.flags.contains(DeclFlags::IS_OPEN) || m.kind == DeclKind::OpenFn)
        || has_runtime_quote_param;

    let mut call_env = fcu::RuntimeEnvId::EMPTY;
    if is_open && !frozen_decl_inputs.is_empty() {
        let sig_tr = TypeRef::from_closed(sig_data.sig);
        let dep_domains = explicit_runtime_deps.clone();
        let (inst_id, canon) = canonicalize_and_intern_open_instance(
            elab.pt,
            decl,
            &frozen_decl_inputs,
            &[],
            sig_tr,
            |_atom| {
                dep_domains
                    .first()
                    .map(|&(_, _, ty)| ty)
                    .unwrap_or(TypeRef::from_closed(TermId::TY_PTR_U8))
            },
        );
        call_env = canon.call_site_env;
        let inst_unit = fcu::AnalUnit::open_instance(inst_id);
        let cur_tid = elab.tid();
        let already_active = elab.pt.fcu.units.lookup(inst_unit).is_some_and(|slot_idx| {
            matches!(
                elab.pt.fcu.units.slot(slot_idx).load_decoded(),
                fcu::DecodedState::InProgress { owner_tid, .. } if owner_tid == cur_tid
            ) || matches!(
                elab.pt.fcu.units.slot(slot_idx).load_decoded(),
                fcu::DecodedState::Done { .. }
            )
        });
        let is_mounted_upstream =
            meta.is_some_and(|m| elab.pt.fcu.packages.mounted_flimg(m.pkg).is_some());
        if !already_active && !is_mounted_upstream && inst_unit != elab.unit {
            match elab.pt.ensure_open_instance(inst_id, exec) {
                Ok(_) | Err(ElabError::Cycle(_)) => {}
                Err(e) => return Err(e),
            }
        }
    }

    // Only attach a non-empty `RuntimeEnvId` if `inst_ret_core` actually contains runtime `Hole`s!
    // Closed primitives (`u64`, `usize`, `bool`, `void`) NEVER depend on a `RuntimeEnvId`.
    // When a generic helper without its own `quote` clause (e.g. `builtin.mem.raw_read<Self>(dst)`)
    // returns a type carrying the caller's runtime `Hole`s, inherit the live `RuntimeEnvId` from
    // the arguments / expected type / enclosing function return environment.
    let ret_env = if term_contains_hole(elab.pool(), inst_ret_core, 0) {
        if call_env != fcu::RuntimeEnvId::EMPTY {
            call_env
        } else if let Some(arg_env) = pre_args
            .iter()
            .find_map(|&(_, ty)| (ty.env != fcu::RuntimeEnvId::EMPTY).then_some(ty.env))
        {
            arg_env
        } else if let Some(exp) = expected.filter(|e| e.env != fcu::RuntimeEnvId::EMPTY) {
            exp.env
        } else if let Some(ret_exp) = elab
            .expected_return_ty
            .filter(|e| e.env != fcu::RuntimeEnvId::EMPTY)
        {
            ret_exp.env
        } else {
            let mut env_atoms: SmallVec<[RuntimeAtom; 4]> = SmallVec::new();
            for li in 0..elab.locals.slots.len() {
                let loc = LocalIdx(li as u32);
                let flags = elab.locals.slots[li].flags;
                if flags.contains(LocalSlotFlags::ENV_PARAM)
                    && !flags.contains(LocalSlotFlags::COMPTIME)
                {
                    if let Some(atom) = elab.locals.extra(loc).and_then(|ex| ex.runtime_atom) {
                        if matches!(
                            atom.as_entry(),
                            semantic_pool::RuntimeAtomKind::Local { .. }
                        ) {
                            env_atoms.push(atom);
                        }
                    }
                }
            }
            if env_atoms.is_empty() {
                fcu::RuntimeEnvId::EMPTY
            } else {
                elab.intern_runtime_env(&env_atoms)
            }
        }
    } else {
        fcu::RuntimeEnvId::EMPTY
    };
    let final_ret = if inst_ret_core != TermId::ANY_TYPE {
        TypeRef::new(inst_ret_core, ret_env)
    } else {
        expected
            .filter(|e| e.core != TermId::ANY_TYPE)
            .unwrap_or(TypeRef::new(inst_ret_core, ret_env))
    };

    // Direct call to a `const op = .foo'builtin` binding (e.g., `builtin.compiler.str_byte_length(s)`):
    // in runtime bodies, lower straight to `BUILTIN_OP_FAMILY_ID` intrinsic with exact arguments &
    // return type; in comptime bodies, keep `Call(Function)` so `ComptimeVm` runs its native dispatch!
    let in_comptime_ctx = elab.modal.contains(UnitModalFlags::IN_COMPTIME)
        || matches!(
            elab.body.header.phase(),
            Some(body_ir::FunctionPhase::Comptime | body_ir::FunctionPhase::NormalForm)
        );
    // Enforce comptime/runtime phase boundary: comptime contexts cannot call ordinary
    // runtime functions or methods (even `pure fn`), only `comptime fn`, `normal_form`,
    // constructors, type/const bindings, and comptime trait members.
    if in_comptime_ctx && !elab.undo.in_speculative_probe() {
        if let Some(m) = meta {
            let is_fn_like = matches!(m.kind, DeclKind::Function | DeclKind::Method);
            if is_fn_like && !m.flags.contains(DeclFlags::IS_COMPTIME) {
                let mut is_ct_sig = false;
                if let Ok(sig) = elab.pt.ensure_decl_sig(decl, exec).copied() {
                    if sig.attrs.contains(fcu::DeclAttrBits::PURE_COMPTIME) {
                        is_ct_sig = true;
                    } else {
                        let mut cur = sig.sig;
                        for _ in 0..4 {
                            match elab.pool().view(cur) {
                                TermData::ComptimeFunction(_)
                                | TermData::NormalFormFunction { .. } => {
                                    is_ct_sig = true;
                                    break;
                                }
                                TermData::PureFunction(inner) | TermData::UnsafeFunction(inner) => {
                                    cur = inner;
                                }
                                _ => break,
                            }
                        }
                    }
                }
                if !is_ct_sig {
                    let fn_name = elab.pool().sym_str(m.name).to_string();
                    let diag = elab.emit_error(
                        span,
                        Some(2503),
                        format!("cannot call runtime function `{fn_name}` from comptime context"),
                    );
                    return Err(ElabError::Failed(diag));
                }
            }
        }
    }
    if !in_comptime_ctx && meta.is_some_and(|m| m.kind == DeclKind::Const) {
        if let Ok(cv) = elab.pt.ensure_const_val(decl, exec) {
            if let TermData::ValFunction { args: fn_args, .. } = elab.pool().view(cv.val) {
                if let Some(&arg0) = fn_args.first() {
                    if let TermData::ValSymbol(bsym) = elab.pool().view(arg0) {
                        let simple_args: SmallVec<[ExprId; 8]> =
                            pre_args.iter().map(|&(e, _)| e).collect();
                        let eff_ret = if final_ret.core == TermId::ANY_TYPE {
                            let bname = elab.pool().sym_str(bsym);
                            let inferred = match bname {
                                "str_byte_length" | "symbol_byte_length" => Some(TermId::U64),
                                "str_byte" | "symbol_byte" => Some(
                                    elab.pool()
                                        .intern_term(elab.tid(), &TermKey::Optional(TermId::U8)),
                                ),
                                "str_slice" => Some(
                                    elab.pool()
                                        .intern_term(elab.tid(), &TermKey::Optional(TermId::STR)),
                                ),
                                _ => None,
                            };
                            inferred.map_or(final_ret, TypeRef::from_closed)
                        } else {
                            final_ret
                        };
                        let binding = body_ir::IntrinsicBinding {
                            operation_id: bsym.0 & 0x00FF_FFFF,
                            comptime: false,
                            sig_kind: body_ir::IntrinsicSigKind::Concrete,
                            sig_term: eff_ret.core,
                        };
                        let e = elab.body.emit_intrinsic(
                            DeclId(BUILTIN_OP_FAMILY_ID),
                            bsym.0,
                            Some(binding),
                            &simple_args,
                            eff_ret,
                            range,
                        );
                        return Ok((e, eff_ret));
                    }
                }
            }
        }
    }

    // Evaluate `comptime fn` calls invoked from runtime bodies directly on `ComptimeVm` and
    // splice their concrete constant value into the runtime `BodyIr` (e.g., `parse_text_options(format)`,
    // `parse_int_options(format)`, `build.target.is_64_bit()`).
    let callee_is_comptime_fn = {
        let mut cur = sig_data.sig;
        let mut is_ct = false;
        for _ in 0..4 {
            match elab.pool().view(cur) {
                TermData::ComptimeFunction(_) => {
                    is_ct = true;
                    break;
                }
                TermData::PureFunction(inner)
                | TermData::UnsafeFunction(inner)
                | TermData::NormalFormFunction { inner, .. } => cur = inner,
                _ => break,
            }
        }
        is_ct
    };
    let callee_parent_is_deriver = meta
        .and_then(|m| m.parent.get())
        .and_then(|p| elab.pt.fcu.decls.meta(p))
        .is_some_and(|pm| pm.kind == DeclKind::CodeGenerator);
    if in_comptime_ctx
        && callee_is_comptime_fn
        && callee_parent_is_deriver
        && !frozen_core_inputs.is_empty()
        && pre_args.is_empty()
    {
        if let Ok(Some(spec_body)) =
            exec.elaborate_specialized_fn_body(elab.pt, decl, &frozen_core_inputs, false)
        {
            let mut staged =
                comptime_vm::StagedSynthDefs::new(elab.unit, elab.pkg, elab.file, elab.module);
            let mut vm_diags = Vec::new();
            let vm_res = {
                let mut host = comptime_vm::FcuComptimeHost::with_services(
                    elab.pt,
                    exec,
                    &exec.comptime_services,
                );
                let mut vm = comptime_vm::ComptimeVm::new(
                    &mut host,
                    elab.unit,
                    comptime_vm::VmBudget::default(),
                    &mut staged,
                    &mut vm_diags,
                );
                vm.eval_body(&spec_body, &[])
            };
            if let Ok(val_term) = vm_res {
                let e =
                    elab.body
                        .emit_comptime_value(TypeRef::from_closed(val_term), final_ret, range);
                return Ok((e, final_ret));
            }
        }
    }
    if callee_is_comptime_fn
        && (matches!(
            elab.pool().view(final_ret.core),
            TermData::CodeExpr { .. } | TermData::CodePattern { .. }
        ) || (final_ret.core == TermId::ANY_TYPE
            && pre_args.iter().any(|&(arg_e, _)| {
                crate::cmtt_elab::resolve_expr_code_handle(elab, arg_e).is_some()
            })))
    {
        if let Some((code_e, code_ty)) =
            eval_code_producing_comptime_call(exec, elab, decl, &pre_args, final_ret, span)?
        {
            if let Some(exp) = expected {
                unify_expected(elab, code_ty, exp, span)?;
            }
            return Ok((code_e, code_ty));
        }
    }
    // Specialize dependent/variadic `comptime fn` calls (such as `comptime_format(format, ...varargs)`)
    // when concrete comptime arguments are available so heterogeneous `'tuple_indexed` loops and
    // `value'type` trait dispatch execute on the exact concrete tuple shape.
    if callee_is_comptime_fn && variadic_param_idx.is_some() {
        if let Some(res) = try_eval_variadic_comptime_call(
            exec,
            elab,
            decl,
            meta,
            &frozen_core_inputs,
            &param_tys,
            &pre_args,
            final_ret,
            span,
            range,
        )? {
            return Ok(res);
        }
    }

    if !in_comptime_ctx && callee_is_comptime_fn {
        if let Some(res) = try_eval_runtime_comptime_call(
            exec, elab, decl, meta, &pre_args, final_ret, span, range,
        )? {
            return Ok(res);
        }
    }

    // Direct algebraic effect operation invocation (`pub effect op(...) -> R;`):
    // emit `BodyIr::EffectRequest` instead of a function call!
    if meta.is_some_and(|m| matches!(m.kind, DeclKind::Effect | DeclKind::EffectOp)) {
        elab.body.header.flags |= BodyFlags::HAS_EFFECTS;
        let arg_exprs: SmallVec<[ExprId; 8]> = pre_args.iter().map(|&(e, _)| e).collect();
        let op_args = elab
            .pool()
            .alloc_term_slice(elab.tid(), &frozen_core_inputs);
        let eff_ret = unwrap_computation(elab.pool(), final_ret);
        let inst_sig = if frozen_core_inputs.is_empty() {
            sig_data.sig
        } else {
            subst_term(
                elab.pool(),
                elab.tid(),
                sig_data.sig,
                0,
                &frozen_core_inputs,
            )
        };
        let op_abi = effect_op_abi(exec, elab, decl, inst_sig);
        let (req_sig, req_ret) = if op_abi == body_ir::EffectAbi::Async {
            let h_ret = wrap_async_handle_ty(elab, eff_ret);
            let h_sig = wrap_async_sig_return(elab, inst_sig, h_ret.core);
            (h_sig, h_ret)
        } else {
            (inst_sig, eff_ret)
        };
        let e = elab.body.emit_effect_request(
            body_ir::EffectOp {
                declaration: decl,
                arguments: op_args,
            },
            op_abi,
            0,
            TypeRef::from_closed(req_sig),
            &arg_exprs,
            req_ret,
            range,
        );
        return Ok((e, req_ret));
    }

    // Clause arguments belong on `FunctionInstance`; `comptime` ordinary parameter values and
    // dependent/variadic argument types are forwarded in exact parameter order by `fcu_iir`.
    let mono_args: SmallVec<[TermId; 8]> = frozen_core_inputs.clone();

    // If `decl` is still a trait member declaration (`parent == Trait`), emit `TraitMethod`
    // so downstream monomorphization dispatches to the concrete `impl` method!
    let mut trait_subj_has_hole = false;
    let callee_fn = if let Some(parent_trait) = meta.and_then(|m| m.parent.get()).filter(|&p| {
        elab.pt
            .fcu
            .decls
            .meta(p)
            .is_some_and(|pm| pm.kind == DeclKind::Trait)
    }) {
        let subj_core = self_override
            .or_else(|| {
                let first_ty = pre_args.first()?.1.core;
                let p0_is_ptr = param_tys
                    .first()
                    .is_some_and(|&p| matches!(elab.pool().view(p), TermData::Pointer(_)));
                Some(match elab.pool().view(first_ty) {
                    TermData::Pointer(inner) if p0_is_ptr => inner,
                    _ => first_ty,
                })
            })
            .unwrap_or(TermId::ANY_TYPE);
        trait_subj_has_hole = term_contains_hole(elab.pool(), subj_core, 0);
        let method_arg_slice = elab.pool().alloc_term_slice(elab.tid(), &mono_args);
        elab.body.emit_trait_method(
            parent_trait,
            decl,
            fcu::ExtraSlice::EMPTY,
            method_arg_slice,
            TypeRef::from_closed(subj_core),
            TypeRef::from_closed(sig_data.sig),
            range,
        )
    } else if !mono_args.is_empty() {
        let arg_slice = elab.pool().alloc_term_slice(elab.tid(), &mono_args);
        elab.body
            .emit_function_instance(decl, arg_slice, TypeRef::from_closed(sig_data.sig), range)
    } else {
        elab.body
            .emit_function(decl, TypeRef::from_closed(sig_data.sig), range)
    };

    // Deliver carried runtime `quote` env arguments from nested nominal type args
    // (e.g. `from_json_str<BorrowedOrder<.A = ArenaAllocator, .allocator = arena.ref>>(...)`
    // or `UserRecord<.A = ArenaAllocator, .allocator = arena.ref>.as(Deserialize<.json>).deserialize(...)`),
    // or forward the caller's live `ENV_PARAM` / arg runtime-env local transitively when a generic
    // wrapper passes `T`!
    // For a `TraitMethod` whose `Self` subject carries runtime holes (`trait_subj_has_hole`),
    // the concrete `impl`'s parent `ENV_PARAM`(s) precede the trait method's own `ENV_PARAM`(s),
    // so prepend `carried_exprs` in front of any method-own `env_arg_exprs`!
    let parent_is_deriver = meta
        .and_then(|m| m.parent.get())
        .and_then(|p| elab.pt.fcu.decls.meta(p))
        .is_some_and(|pm| pm.kind == DeclKind::CodeGenerator);
    let self_subj_has_hole = trait_subj_has_hole
        || (parent_is_deriver
            && (self_override.is_some_and(|s| term_contains_hole(elab.pool(), s, 0))
                || mono_args
                    .first()
                    .is_some_and(|&a| term_contains_hole(elab.pool(), a, 0))));
    let mut effective_carried_env_hir: SmallVec<[OwnedExprId; 4]> =
        carried_env_hir.iter().copied().collect();
    for (i, &arg_expr) in positional_hir.iter().enumerate() {
        let param_idx = base_offset + i;
        if callee_param_sorts.get(param_idx) == Some(&Sort::Type) {
            collect_type_expr_runtime_args(
                exec,
                elab,
                file,
                arg_expr,
                &mut effective_carried_env_hir,
                0,
            );
        }
    }
    for &(_name, expr_id) in &named_args {
        collect_type_expr_runtime_args(
            exec,
            elab,
            file,
            expr_id,
            &mut effective_carried_env_hir,
            0,
        );
    }
    let mut final_ret = final_ret;
    let need_carried = self_subj_has_hole
        || (env_arg_exprs.is_empty()
            && (!effective_carried_env_hir.is_empty()
                || mono_args
                    .iter()
                    .any(|&a| term_contains_hole(elab.pool(), a, 0))
                || (has_dep_param_val
                    && dep_param_vals
                        .iter()
                        .any(|&a| term_contains_hole(elab.pool(), a, 0)))));
    if need_carried {
        let mut carried_exprs: SmallVec<[ExprId; 4]> = SmallVec::new();
        if !effective_carried_env_hir.is_empty() {
            let mut carried_ret_env = fcu::RuntimeEnvId::EMPTY;
            for &ce_id in &effective_carried_env_hir {
                let (val_e, val_ty) = elaborate_expr(exec, elab, file, ce_id, None)?;
                let dep_tr = extract_runtime_identity_of_expr(elab, file, ce_id, val_e, val_ty);
                if !crate::open_fn::is_default_allocator_term(elab.pt.fcu, dep_tr.core) {
                    carried_exprs.push(val_e);
                    if carried_ret_env == fcu::RuntimeEnvId::EMPTY
                        && dep_tr.env != fcu::RuntimeEnvId::EMPTY
                    {
                        carried_ret_env = dep_tr.env;
                    }
                }
            }
            if final_ret.env == fcu::RuntimeEnvId::EMPTY
                && carried_ret_env != fcu::RuntimeEnvId::EMPTY
                && term_contains_hole(elab.pool(), final_ret.core, 0)
            {
                final_ret.env = carried_ret_env;
            }
        } else if let Some((li, _)) = elab
            .locals
            .slots
            .iter()
            .enumerate()
            .find(|(_, s)| s.flags.contains(LocalSlotFlags::ENV_PARAM))
        {
            let loc = LocalIdx(li as u32);
            let loc_ty = elab.current_local_ty(loc);
            let loc_e = elab.body.emit_local(loc, loc_ty, range);
            carried_exprs.push(loc_e);
        } else if let Some(arg_env) = pre_args
            .iter()
            .find_map(|&(_, ty)| (ty.env != fcu::RuntimeEnvId::EMPTY).then_some(ty.env))
        {
            let atoms = elab.pool().env_atoms(arg_env);
            for atom in atoms {
                if let semantic_pool::RuntimeAtomKind::Local {
                    owner: atom_decl,
                    slot,
                } = atom.as_entry()
                {
                    if atom_decl == elab.owner_decl.0 && (slot as usize) < elab.locals.slots.len() {
                        let loc = LocalIdx(slot);
                        let loc_ty = elab.current_local_ty(loc);
                        let loc_e = elab.body.emit_local(loc, loc_ty, range);
                        if matches!(elab.pool().view(loc_ty.core), TermData::Pointer(_)) {
                            carried_exprs.push(loc_e);
                        } else {
                            let ptr_core = elab
                                .pool()
                                .intern_term(elab.tid(), &TermKey::Pointer(loc_ty.core));
                            let ptr_ty = TypeRef::new(ptr_core, loc_ty.env);
                            let ref_e = elab.body.emit_address_of(loc_e, ptr_ty, range);
                            carried_exprs.push(ref_e);
                        }
                        break;
                    }
                }
            }
        }
        if !carried_exprs.is_empty() {
            if self_subj_has_hole && !env_arg_exprs.is_empty() {
                carried_exprs.extend(env_arg_exprs.iter().copied());
                env_arg_exprs = carried_exprs;
            } else if env_arg_exprs.is_empty() {
                env_arg_exprs = carried_exprs;
            }
        }
    }

    let is_comptime_method_call = has_method_receiver
        && (meta.is_some_and(|m| m.flags.contains(DeclFlags::IS_COMPTIME))
            || elab.modal.contains(UnitModalFlags::IN_COMPTIME)
            || matches!(
                elab.body.header.phase(),
                Some(body_ir::FunctionPhase::Comptime)
            ));

    let mut call_e = if env_arg_exprs.is_empty() && !is_comptime_method_call {
        let simple_args: SmallVec<[ExprId; 8]> = pre_args.iter().map(|&(e, _)| e).collect();
        elab.body
            .emit_call_simple(callee_fn, &simple_args, final_ret, range)
    } else {
        let call_args: SmallVec<[CallArgument; 8]> = pre_args
            .iter()
            .enumerate()
            .map(|(idx, &(value, _))| CallArgument {
                parameter: idx as u32,
                passing: if is_comptime_method_call && idx == 0 {
                    ArgumentPassing::ComptimeReference
                } else {
                    ArgumentPassing::Value
                },
                is_default: false,
                value,
            })
            .collect();
        elab.body
            .emit_call(callee_fn, &call_args, &env_arg_exprs, &[], final_ret, range)
    };

    // If any variadic argument was collected through a fallible `TryVariadicCollector`,
    // short-circuit on collector error without invoking the callee and merge the collector's
    // error row into the call's return type (`!Err Ret` / `![Err, CalleeErrs...] Ret`).
    if !fallible_var_collectors.is_empty() {
        let mut merged_errs: SmallVec<[TermId; 8]> = SmallVec::new();
        for fvc in &fallible_var_collectors {
            for &et in &fvc.err_tys {
                if !merged_errs.contains(&et) {
                    merged_errs.push(et);
                }
            }
        }
        let (callee_errs, inner_ret_core): (SmallVec<[TermId; 4]>, TermId) =
            match elab.pool().view(final_ret.core) {
                TermData::ErrorResult { errors, result } => (errors.into_iter().collect(), result),
                _ => (SmallVec::new(), final_ret.core),
            };
        for &ce in &callee_errs {
            if !merged_errs.contains(&ce) {
                merged_errs.push(ce);
            }
        }
        let merged_core = elab.pool().intern_term(
            elab.tid(),
            &TermKey::ErrorResult {
                errors: &merged_errs,
                result: inner_ret_core,
            },
        );
        let merged_ret = TypeRef::new(merged_core, final_ret.env);
        let mut wrapped_body = if callee_errs.is_empty() {
            elab.body
                .emit_error_convert(ErrorConversion::Success, call_e, merged_ret, range)
        } else if merged_core != final_ret.core {
            elab.body
                .emit_error_convert(ErrorConversion::Embed, call_e, merged_ret, range)
        } else {
            call_e
        };
        for fvc in fallible_var_collectors.into_iter().rev() {
            let mut arms: SmallVec<[MatchArmRef; 4]> = SmallVec::new();
            let wild = elab.body.pat_wild(range);
            let ok_bind = elab.body.pat_binding(fvc.ok_local, wild, range);
            let ok_pat = elab.body.pat_error_result(OptTermId::NONE, ok_bind, range);
            arms.push(MatchArmRef {
                pattern: ok_pat,
                guard: ExprId::NONE,
                body: wrapped_body,
            });
            for err_t in fvc.err_tys {
                let err_tr = TypeRef::from_closed(err_t);
                let err_loc = elab.alloc_local(
                    err_tr,
                    LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
                    crate::locals::NO_HIR_LOCAL,
                    OptSymId::NONE,
                );
                let ew = elab.body.pat_wild(range);
                let eb = elab.body.pat_binding(err_loc, ew, range);
                let ep = elab
                    .body
                    .pat_error_result(OptTermId::some(err_t), eb, range);
                let err_local_e = elab.body.emit_local(err_loc, err_tr, range);
                let fail_e = elab.body.emit_error_convert(
                    ErrorConversion::Failure,
                    err_local_e,
                    merged_ret,
                    range,
                );
                arms.push(MatchArmRef {
                    pattern: ep,
                    guard: ExprId::NONE,
                    body: fail_e,
                });
            }
            wrapped_body = elab.body.emit_match(
                fvc.collect_expr,
                body_ir::MatchPlanIdx::NONE,
                &arms,
                merged_ret,
                range,
            );
        }
        call_e = wrapped_body;
        final_ret = merged_ret;
    }

    // Reject returning or passing an unhandled error-qualified result (`!AllocErr u64`, etc.)
    // directly into a concrete non-error expected type (`u64`) without handling it!
    if let Some(exp_raw) = expected {
        let exp = unwrap_computation(elab.pool(), exp_raw);
        if let TermData::ErrorResult { errors, .. } = elab.pool().view(final_ret.core) {
            if !errors.is_empty()
                && exp.core != TermId::ANY_TYPE
                && exp.core != TermId::VOID
                && !matches!(
                    elab.pool().view(exp.core),
                    TermData::ErrorResult { .. }
                        | TermData::DeferredErrorResult { .. }
                        | TermData::Optional(_)
                        | TermData::Bound { .. }
                        | TermData::Rigid { .. }
                )
            {
                let got_str = elab.format_type_ref(final_ret);
                let exp_str = elab.format_type_ref(exp);
                let diag = elab.emit_error(
                    span,
                    Some(2202),
                    format!(
                        "type mismatch: unhandled error result `{got_str}` cannot be used where `{exp_str}` is expected"
                    ),
                );
                return Err(ElabError::Failed(diag));
            }
        }
    }

    Ok((call_e, final_ret))
}

/// Dispatch a runtime variadic collector protocol (`VariadicCollector`, `TryVariadicCollector`,
/// or `ExtendedVariadicCollector`) for `target_ty`: invokes `<init_name>()` into a temporary
/// stack local, then calls `<collect_name>(&tmp, packed_args)`.
#[allow(clippy::too_many_arguments)]
fn invoke_runtime_variadic_collector(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    target_ty: TermId,
    carried_env_hir: &[OwnedExprId],
    packed_e: ExprId,
    packed_ty: TypeRef,
    init_name: &str,
    collect_name: &str,
    span: SourceSpan,
    range: SourceRange,
) -> ElabResult<Option<(ExprId, TypeRef)>> {
    let coll_sym = elab.intern_sym(collect_name);
    let target_inf = elab.inf.frozen(TypeRef::from_closed(target_ty));
    let Some(coll_m) = find_trait_method_for_receiver(exec, elab, target_inf, coll_sym) else {
        return Ok(None);
    };
    let Some(impl_decl) = elab.pt.fcu.decls.meta(coll_m).and_then(|m| m.parent.get()) else {
        return Ok(None);
    };
    let Ok(impl_hdr) = elab.pt.ensure_impl_header(impl_decl, exec).copied() else {
        return Ok(None);
    };
    let mut coll_clauses: SmallVec<[TermId; 4]> = SmallVec::new();
    let mut matched: SmallVec<[TermId; 8]> = SmallVec::new();
    if crate::sigs::match_impl_subject_pattern_sigs(
        elab.pool(),
        impl_hdr.subject,
        target_ty,
        &mut matched,
    ) {
        coll_clauses.extend_from_slice(&matched);
    }
    coll_clauses.push(packed_ty.core);

    let init_sym = elab.intern_sym(init_name);
    let init_m = decode_decl_slice(elab.pool(), impl_hdr.methods)
        .into_iter()
        .find(|&m| {
            elab.pt
                .fcu
                .decls
                .meta(m)
                .is_some_and(|meta| meta.name == init_sym)
        });
    let (init_e, init_ty) = if let Some(im) = init_m {
        finish_decl_call_full(
            exec,
            elab,
            file,
            im,
            vec![],
            &coll_clauses,
            &[],
            &[],
            &[],
            &[],
            None,
            None,
            span,
        )?
    } else {
        let void_ty = TypeRef::from_closed(TermId::VOID);
        (elab.body.emit_unit(void_ty, range), void_ty)
    };
    let eff_init_ty = if init_ty.core == TermId::ANY_TYPE {
        TypeRef::from_closed(TermId::VOID)
    } else {
        init_ty
    };
    let tmp_loc = elab.alloc_local(
        eff_init_ty,
        LocalSlotFlags::SYNTHETIC,
        crate::locals::NO_HIR_LOCAL,
        OptSymId::NONE,
    );
    let let_tmp = elab
        .body
        .emit_let(tmp_loc, init_e, TypeRef::from_closed(TermId::VOID), range);
    let ptr_core = elab
        .pool()
        .intern_term(elab.tid(), &TermKey::Pointer(eff_init_ty.core));
    let ptr_ty = TypeRef::new(ptr_core, eff_init_ty.env);
    let tmp_local_e = elab.body.emit_local(tmp_loc, eff_init_ty, range);
    let tmp_ref_e = elab.body.emit_address_of(tmp_local_e, ptr_ty, range);
    let (coll_e, coll_ty) = finish_decl_call_full(
        exec,
        elab,
        file,
        coll_m,
        vec![(tmp_ref_e, ptr_ty), (packed_e, packed_ty)],
        &coll_clauses,
        &[],
        &[],
        carried_env_hir,
        &[],
        None,
        None,
        span,
    )?;
    let blk = elab.body.emit_block(&[let_tmp], coll_e, coll_ty, range);
    Ok(Some((blk, coll_ty)))
}

/// Resolve and evaluate `builtin.protocols.implicit_passing.ImplicitPassing<.<param_name>>`
/// for an omitted `implicit` parameter, splicing the returned `< |- ArgType >` CMTT fragment
/// hygienically into `elab.body`.
#[allow(clippy::too_many_arguments)]
fn resolve_and_eval_implicit_passing(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    callee_decl: DeclId,
    param_name: &str,
    expected_ty: Option<TypeRef>,
    span: SourceSpan,
    range: SourceRange,
) -> ElabResult<Option<(ExprId, TypeRef)>> {
    let Some(imp_trait) = elab.pt.fcu.protocols.implicit_passing_trait else {
        return Ok(None);
    };
    let target_ty = expected_ty.map(|t| t.core).unwrap_or(TermId::ANY_TYPE);
    let param_sym = elab.intern_sym(param_name);
    let param_val_term = elab
        .pool()
        .intern_term(elab.tid(), &TermKey::ValSymbol(param_sym));
    let mut candidates: SmallVec<[DeclId; 8]> = SmallVec::new();
    if target_ty != TermId::ANY_TYPE {
        let target_inf = elab.inf.frozen(TypeRef::from_closed(target_ty));
        let head = fcu_tyres::type_head_key_of_infer(&elab.inf, elab.pool(), target_inf);
        for c in elab.pt.fcu.impl_index.lookup_bucket(imp_trait, head) {
            if !candidates.contains(&c) {
                candidates.push(c);
            }
        }
    }
    for c in elab.pt.fcu.impl_index.lookup_blankets(imp_trait) {
        if !candidates.contains(&c) {
            candidates.push(c);
        }
    }
    let pass_sym = elab.intern_sym("pass");
    let mut matched_pass: Option<DeclId> = None;
    for impl_decl in candidates {
        let Ok(impl_hdr) = elab.pt.ensure_impl_header(impl_decl, exec).copied() else {
            continue;
        };
        if target_ty != TermId::ANY_TYPE && impl_hdr.subject != target_ty {
            let mut matched_args: SmallVec<[TermId; 8]> = SmallVec::new();
            if !crate::sigs::match_impl_subject_pattern_sigs(
                elab.pool(),
                impl_hdr.subject,
                target_ty,
                &mut matched_args,
            ) {
                continue;
            }
        }
        let clauses = fcu_tyres::decode_clauses(elab.pool(), impl_hdr.clauses);
        let trait_arg = clauses.iter().find_map(|c| match *c {
            fcu_tyres::ClauseItem::TraitArg(a) => Some(a),
            _ => None,
        });
        let name_matches = match trait_arg {
            Some(a) if a == param_val_term => true,
            Some(a)
                if matches!(
                    elab.pool().view(a),
                    TermData::Bound { .. } | TermData::Rigid { .. }
                ) =>
            {
                true
            }
            _ => false,
        };
        if !name_matches {
            continue;
        }
        if let Some(pm) = decode_decl_slice(elab.pool(), impl_hdr.methods)
            .into_iter()
            .find(|&m| {
                elab.pt
                    .fcu
                    .decls
                    .meta(m)
                    .is_some_and(|meta| meta.name == pass_sym)
            })
        {
            matched_pass = Some(pm);
            break;
        }
    }
    let Some(pass_decl) = matched_pass else {
        return Ok(None);
    };

    let pass_body_handle = elab.pt.ensure_fn_body(pass_decl, exec)?;
    let Some(pass_body) = elab.pt.fcu.body_store.get(pass_body_handle) else {
        return Ok(None);
    };

    let tid = elab.tid();
    let ctx_ty = elab
        .pt
        .fcu
        .protocols
        .call_context_type
        .map(|d| {
            elab.pool()
                .intern_term(tid, &TermKey::Nominal { decl: d, args: &[] })
        })
        .unwrap_or(TermId::ANY_TYPE);
    let desc_ty = elab
        .pt
        .fcu
        .protocols
        .call_description_type
        .map(|d| {
            elab.pool()
                .intern_term(tid, &TermKey::Nominal { decl: d, args: &[] })
        })
        .unwrap_or(TermId::ANY_TYPE);

    let build_ctx = |elab: &UnitElab<'_, '_, '_>, target_decl: DeclId| -> TermId {
        let meta = elab.pt.fcu.decls.meta(target_decl);
        let pkg_sym = meta
            .and_then(|m| elab.pt.fcu.packages.package_name(m.pkg))
            .unwrap_or_else(|| elab.intern_sym(""));
        let mod_str = meta
            .map(|m| elab.pt.fcu.modules.module_path(m.module, elab.pool()))
            .unwrap_or_default();
        let mod_sym = elab.intern_sym(&mod_str);
        let name_sym = meta.map(|m| m.name).unwrap_or_else(|| elab.intern_sym(""));
        let pkg_val = elab.pool().intern_term(tid, &TermKey::ValString(pkg_sym));
        let mod_val = elab.pool().intern_term(tid, &TermKey::ValString(mod_sym));
        let name_val = elab.pool().intern_term(tid, &TermKey::ValString(name_sym));
        elab.pool().intern_term(
            tid,
            &TermKey::ValNominal {
                ty: ctx_ty,
                variant: None,
                fields: &[pkg_val, mod_val, name_val],
            },
        )
    };

    let caller_ctx = build_ctx(elab, elab.owner_decl);
    let callee_ctx = build_ctx(elab, callee_decl);
    let calling_desc = elab.pool().intern_term(
        tid,
        &TermKey::ValNominal {
            ty: desc_ty,
            variant: None,
            fields: &[],
        },
    );

    let (file_str, line_no) = elab
        .pt
        .fcu
        .cold_meta
        .lookup_file_and_line(span.start)
        .unwrap_or_else(|| {
            let p = elab
                .pt
                .fcu
                .hir
                .file(elab.file)
                .map(|f| elab.pool().sym_str(f.path).to_string())
                .unwrap_or_else(|| format!("file#{}", elab.file.0));
            (p, 1)
        });
    let file_name_sym = elab.intern_sym(&file_str);
    let caller_meta = elab.pt.fcu.decls.meta(elab.owner_decl);
    let site = comptime_vm::ImplicitCallSite {
        caller: elab.owner_decl,
        module: caller_meta.map_or(fcu::ModuleId(0), |m| m.module),
        package: caller_meta.map_or(fcu::PackageId(0), |m| m.pkg),
        file: elab.file,
        file_name: file_name_sym,
        line: line_no,
        span: range,
    };

    let mut vm_diags = Vec::new();
    let eval_out: Result<Result<body_ir::BodyFragment, TermId>, comptime_vm::VmError> = {
        let mut host = FcuComptimeHost::with_services(elab.pt, exec, &exec.comptime_services);
        let mut vm = ComptimeVm::new(
            &mut host,
            elab.unit,
            VmBudget::default(),
            &mut elab.staged_synth,
            &mut vm_diags,
        )
        .with_implicit_call_site(site);
        match vm.eval_body_val(
            &pass_body,
            &[
                VmVal::term(caller_ctx),
                VmVal::term(callee_ctx),
                VmVal::term(calling_desc),
            ],
        ) {
            Ok(val) => {
                if let Some(handle) = val.as_code() {
                    vm.code_store
                        .get_expr(handle)
                        .map(|arc| Ok((**arc).clone()))
                } else {
                    vm.freeze_to_term(val, comptime_vm::FreezeMode::MaterializeClosed)
                        .map(Err)
                }
            }
            Err(e) => Err(e),
        }
    };

    match eval_out {
        Ok(Ok(frag)) => {
            match comptime_vm::splice_body_fragment(&mut elab.body, &frag, &[], range) {
                Ok(spliced) => {
                    while elab.locals.slots.len() < elab.body.local_count() {
                        elab.locals.push_slot(crate::locals::LocalSlot::new(
                            TypeRef::from_closed(TermId::ANY_TYPE),
                            LocalSlotFlags::SYNTHETIC,
                            crate::locals::NO_HIR_LOCAL,
                            OptSymId::NONE,
                        ));
                    }
                    let res_ty = if frag.result_ty.core != TermId::ANY_TYPE {
                        frag.result_ty
                    } else {
                        expected_ty.unwrap_or(frag.result_ty)
                    };
                    Ok(Some((spliced, res_ty)))
                }
                Err(vm_err) => {
                    if !elab.undo.in_speculative_probe() {
                        let diag = elab.emit_error(
                            span,
                            Some(2402),
                            format!("failed to splice `ImplicitPassing<.{param_name}>` fragment: {vm_err}"),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                    Err(ElabError::TransitiveFail)
                }
            }
        }
        Ok(Err(term)) => {
            let ty = expected_ty.unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE));
            let e = elab.body.emit_lit_term(term, ty, range);
            Ok(Some((e, ty)))
        }
        Err(vm_err) => {
            if !elab.undo.in_speculative_probe() {
                let diag = elab.emit_error(
                    span,
                    Some(2505),
                    format!("`ImplicitPassing<.{param_name}>.pass` evaluation failed: {vm_err}"),
                );
                return Err(ElabError::Failed(diag));
            }
            Err(ElabError::TransitiveFail)
        }
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn eval_type_refinement_pred(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
    itself_ty: TermId,
) -> Option<bool> {
    if itself_ty == TermId::ANY_TYPE
        || crate::sigs::term_contains_any_marker(elab.pool(), itself_ty, 0)
        || matches!(
            elab.pool().view(itself_ty),
            TermData::Rigid { .. } | TermData::Bound { .. } | TermData::DomainMarker(_)
        )
    {
        return None;
    }
    match &file.expr(expr_id).kind {
        OwnedExprKind::Block(blk) if blk.stmts.is_empty() => {
            eval_type_refinement_pred(exec, elab, file, blk.expr?, itself_ty)
        }
        OwnedExprKind::Lit(OwnedLit::Bool(b)) => Some(*b),
        OwnedExprKind::Unary(OwnedUnOp::Not, inner) => {
            eval_type_refinement_pred(exec, elab, file, *inner, itself_ty).map(|b| !b)
        }
        OwnedExprKind::Binary(OwnedBinOp::And, lhs, rhs) => {
            let l = eval_type_refinement_pred(exec, elab, file, *lhs, itself_ty)?;
            if !l {
                return Some(false);
            }
            eval_type_refinement_pred(exec, elab, file, *rhs, itself_ty)
        }
        OwnedExprKind::Binary(OwnedBinOp::Or, lhs, rhs) => {
            let l = eval_type_refinement_pred(exec, elab, file, *lhs, itself_ty)?;
            if l {
                return Some(true);
            }
            eval_type_refinement_pred(exec, elab, file, *rhs, itself_ty)
        }
        OwnedExprKind::Binary(op @ (OwnedBinOp::Eq | OwnedBinOp::Ne), lhs, rhs) => {
            let mut scope = crate::sigs::TypeEvalScope::new();
            scope.self_ty = Some(itself_ty);
            scope.params.push((
                "Itself".to_string(),
                None,
                itself_ty,
                TermId::TYPE,
                semantic_pool::Sort::Type,
            ));
            let lt = eval_type_expr(exec, elab.pt, file, *lhs, &scope).ok()?;
            let rt = eval_type_expr(exec, elab.pt, file, *rhs, &scope).ok()?;
            if lt == TermId::ANY_TYPE || rt == TermId::ANY_TYPE {
                return None;
            }
            let eq = lt == rt;
            Some(if matches!(op, OwnedBinOp::Eq) {
                eq
            } else {
                !eq
            })
        }
        OwnedExprKind::Application(callee, args) => {
            if let OwnedExprKind::Projection(pred_recv, pred_name) = &file.expr(*callee).kind
                && let OwnedExprKind::Projection(type_base, ns) = &file.expr(*pred_recv).kind
                && ns == "predicates"
                && matches!(
                    &file.expr(*type_base).kind,
                    OwnedExprKind::UnresolvedIdent(n) | OwnedExprKind::ResolvedDef { name: n, .. }
                        if n == "Type"
                )
            {
                let mut scope = crate::sigs::TypeEvalScope::new();
                scope.self_ty = Some(itself_ty);
                scope.params.push((
                    "Itself".to_string(),
                    None,
                    itself_ty,
                    TermId::TYPE,
                    semantic_pool::Sort::Type,
                ));
                let first_arg = args.first().map(|a| match a {
                    OwnedArg::Positional(e)
                    | OwnedArg::Named(_, e)
                    | OwnedArg::Implicit(e)
                    | OwnedArg::Expand(e)
                    | OwnedArg::PostLambda(e) => *e,
                })?;
                let target_t = match &file.expr(first_arg).kind {
                    OwnedExprKind::UnresolvedIdent(n)
                    | OwnedExprKind::ResolvedDef { name: n, .. }
                        if n == "Itself" =>
                    {
                        itself_ty
                    }
                    OwnedExprKind::TySelf => itself_ty,
                    _ => eval_type_expr(exec, elab.pt, file, first_arg, &scope).ok()?,
                };
                return match pred_name.as_str() {
                    "is_struct" => Some(matches!(
                        elab.pool().view(target_t),
                        TermData::Nominal { decl, .. }
                            if elab.pt.fcu.decls.meta(decl).is_some_and(|m| matches!(
                                m.kind,
                                DeclKind::Struct | DeclKind::SyntheticStruct
                            ))
                    )),
                    "is_enum" => Some(matches!(
                        elab.pool().view(target_t),
                        TermData::Nominal { decl, .. }
                            if elab.pt.fcu.decls.meta(decl).is_some_and(|m| matches!(
                                m.kind,
                                DeclKind::Enum | DeclKind::SyntheticEnum
                            ))
                    )),
                    "is_optional" => {
                        Some(matches!(elab.pool().view(target_t), TermData::Optional(_)))
                    }
                    "is_error" => Some(matches!(
                        elab.pool().view(target_t),
                        TermData::ErrorResult { .. } | TermData::DeferredErrorResult { .. }
                    )),
                    "is_pointer" => {
                        Some(matches!(elab.pool().view(target_t), TermData::Pointer(_)))
                    }
                    "is_tuple" => Some(matches!(
                        elab.pool().view(target_t),
                        TermData::Tuple(_)
                            | TermData::NormalForm { .. }
                                if matches!(elab.pool().view(target_t), TermData::Tuple(_))
                                    || match elab.pool().view(target_t) {
                                        TermData::NormalForm { head, .. } => elab
                                            .pt
                                            .fcu
                                            .cold_meta
                                            .decl_path(head)
                                            .is_some_and(|p| p == "builtin.Tuple"),
                                        _ => false,
                                    }
                    )),
                    "eq" => {
                        let second_arg = args.get(1).map(|a| match a {
                            OwnedArg::Positional(e)
                            | OwnedArg::Named(_, e)
                            | OwnedArg::Implicit(e)
                            | OwnedArg::Expand(e)
                            | OwnedArg::PostLambda(e) => *e,
                        })?;
                        let other_t =
                            eval_type_expr(exec, elab.pt, file, second_arg, &scope).ok()?;
                        Some(target_t == other_t)
                    }
                    _ => None,
                };
            }
            None
        }
        _ => None,
    }
}

fn check_tuple_against_refined_expected(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    decl: DeclId,
    meta: Option<fcu::DeclMeta>,
    actual_core: TermId,
    expected_core: TermId,
    is_variadic: bool,
    span: SourceSpan,
) -> ElabResult<bool> {
    let expected_elems: Option<SmallVec<[TermId; 8]>> = if expected_core == TermId::VOID {
        if is_variadic {
            Some(SmallVec::new())
        } else {
            None
        }
    } else {
        match elab.pool().view(expected_core) {
            TermData::Tuple(elems) if is_variadic => Some(elems.into_iter().collect()),
            TermData::NormalForm { head, args, .. }
                if elab
                    .pt
                    .fcu
                    .cold_meta
                    .decl_path(head)
                    .is_some_and(|p| p == "builtin.Tuple") =>
            {
                let mut elems = SmallVec::<[TermId; 8]>::new();
                if args.len() == 1 {
                    if matches!(elab.pool().view(args[0]), TermData::ValUnit) {
                        Some(elems)
                    } else if collect_comptime_list_elements(elab.pool(), args[0], &mut elems, 0) {
                        Some(elems)
                    } else {
                        elems.push(args[0]);
                        Some(elems)
                    }
                } else {
                    elems.extend(args.into_iter());
                    Some(elems)
                }
            }
            _ => None,
        }
    };
    let Some(exp_elems) = expected_elems else {
        return Ok(false);
    };
    let actual_elems: Option<SmallVec<[TermId; 8]>> = if actual_core == TermId::VOID {
        Some(SmallVec::new())
    } else {
        match elab.pool().view(actual_core) {
            TermData::Tuple(elems) => Some(elems.into_iter().collect()),
            _ => None,
        }
    };
    let Some(act_elems) = actual_elems else {
        return Ok(false);
    };
    if act_elems.len() != exp_elems.len() {
        let diag = if is_variadic {
            let fn_name = meta
                .map(|m| elab.pool().sym_str(m.name).to_string())
                .unwrap_or_else(|| format!("decl#{}", decl.0));
            elab.emit_error(
                span,
                Some(2267),
                format!(
                    "argument count mismatch in call to `{fn_name}`: expected {} variadic argument(s), found {}",
                    exp_elems.len(),
                    act_elems.len()
                ),
            )
        } else {
            elab.emit_error(
                span,
                Some(2202),
                format!(
                    "type mismatch: expected tuple of {} element(s), found {}",
                    exp_elems.len(),
                    act_elems.len()
                ),
            )
        };
        return Err(ElabError::Failed(diag));
    }
    let q_phase = if elab.modal.contains(UnitModalFlags::IN_COMPTIME)
        || matches!(
            elab.body.header.phase(),
            Some(body_ir::FunctionPhase::Comptime | body_ir::FunctionPhase::NormalForm)
        ) {
        QueryPhase::Comptime
    } else {
        QueryPhase::Runtime
    };
    let lex_caps = build_lexical_capability_env(exec, elab, q_phase);
    for (&act_ty, &exp_ty) in act_elems.iter().zip(exp_elems.iter()) {
        if act_ty == TermId::ANY_TYPE
            || act_ty == TermId::NEVER
            || crate::sigs::term_contains_any_marker(elab.pool(), act_ty, 0)
        {
            continue;
        }
        match elab.pool().view(exp_ty) {
            TermData::RefinedTrait {
                base,
                interface,
                args: t_args,
            } => {
                if base != TermId::ANY_TYPE
                    && !crate::sigs::term_contains_any_marker(elab.pool(), base, 0)
                {
                    unify_expected(
                        elab,
                        TypeRef::from_closed(act_ty),
                        TypeRef::from_closed(base),
                        span,
                    )?;
                }
                let check_ty = match elab.pool().view(act_ty) {
                    TermData::Primitive(Primitive::Integer) if q_phase == QueryPhase::Runtime => {
                        TermId::I32
                    }
                    TermData::Primitive(Primitive::Float) if q_phase == QueryPhase::Runtime => {
                        TermId::F64
                    }
                    _ => act_ty,
                };
                if is_closed_concrete_term(elab.pool(), check_ty) {
                    let qctx =
                        ImplQueryContext::new(&elab.local_impl_overlay, &elab.mounted_named_impls);
                    let mut world = FcuPtcWorld::new(elab.pt.fcu);
                    let mut ptc_adapter = FcuPtcAdapter::new(&elab.ptc, &mut world, elab.tid());
                    let mut budget = TyBudget::default();
                    let goal_args: SmallVec<[TermId; 4]> = t_args.into_iter().collect();
                    let goal = fcu_tyres::TraitGoal::new(
                        TypeRef::from_closed(check_ty),
                        interface,
                        goal_args.clone(),
                        q_phase,
                    );
                    let mut sat = !matches!(
                        fcu_tyres::discharge_trait_goal(
                            elab.pt,
                            Some(exec),
                            &qctx,
                            &lex_caps,
                            &goal,
                            &mut ptc_adapter,
                            &mut budget,
                        ),
                        fcu_tyres::CapabilityOutcome::Unsatisfied
                    );
                    if !sat && q_phase == QueryPhase::Comptime {
                        let mut world2 = FcuPtcWorld::new(elab.pt.fcu);
                        let mut ptc_adapter2 =
                            FcuPtcAdapter::new(&elab.ptc, &mut world2, elab.tid());
                        let mut budget2 = TyBudget::default();
                        let rt_goal = fcu_tyres::TraitGoal::new(
                            TypeRef::from_closed(check_ty),
                            interface,
                            goal_args,
                            QueryPhase::Runtime,
                        );
                        sat = !matches!(
                            fcu_tyres::discharge_trait_goal(
                                elab.pt,
                                Some(exec),
                                &qctx,
                                &lex_caps,
                                &rt_goal,
                                &mut ptc_adapter2,
                                &mut budget2,
                            ),
                            fcu_tyres::CapabilityOutcome::Unsatisfied
                        );
                    }
                    if !sat {
                        let subj_s = elab.format_type_ref(TypeRef::from_closed(act_ty));
                        let trait_s = elab
                            .pt
                            .fcu
                            .decls
                            .meta(interface)
                            .map(|m| elab.pool().sym_str(m.name).to_string())
                            .unwrap_or_else(|| format!("trait#{}", interface.0));
                        let diag = elab.emit_error(
                            span,
                            Some(2237),
                            format!(
                                "trait bound not satisfied: `{subj_s}` does not implement `{trait_s}`"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
            }
            _ if exp_ty != TermId::ANY_TYPE
                && !crate::sigs::term_contains_any_marker(elab.pool(), exp_ty, 0)
                && !matches!(
                    elab.pool().view(act_ty),
                    TermData::Primitive(Primitive::Integer | Primitive::Float)
                ) =>
            {
                unify_expected(
                    elab,
                    TypeRef::from_closed(act_ty),
                    TypeRef::from_closed(exp_ty),
                    span,
                )?;
            }
            _ => {}
        }
    }
    Ok(true)
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn try_eval_variadic_comptime_call(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    decl: DeclId,
    meta: Option<fcu::DeclMeta>,
    frozen_core_inputs: &[TermId],
    param_tys: &[TermId],
    pre_args: &[(ExprId, TypeRef)],
    final_ret: TypeRef,
    span: SourceSpan,
    range: SourceRange,
) -> ElabResult<Option<(ExprId, TypeRef)>> {
    let mut vm_args: SmallVec<[comptime_vm::VmVal; 8]> = SmallVec::with_capacity(pre_args.len());
    for &(arg_e, _) in pre_args {
        let Some(t) = extract_const_term_for_stage(elab, arg_e) else {
            return Ok(None);
        };
        let is_concrete_val = !matches!(
            elab.pool().view(t),
            TermData::Rigid { .. } | TermData::Bound { .. } | TermData::Hole { .. }
        ) && t != TermId::ANY_TYPE;
        if !is_concrete_val {
            return Ok(None);
        }
        vm_args.push(comptime_vm::VmVal::term(t));
    }
    let Some((_, callee_item)) = exec.load_decl_hir(elab.pt.fcu, decl) else {
        return Ok(None);
    };
    let (crate::hir_repr::OwnedItemKind::Fn(csig, _)
    | crate::hir_repr::OwnedItemKind::Case(csig, _)) = &callee_item.kind
    else {
        return Ok(None);
    };
    let mut spec_args: SmallVec<[TermId; 8]> = SmallVec::from_slice(frozen_core_inputs);
    for (p_idx, bp) in csig.params.iter().enumerate() {
        let is_ct = bp.ty.is_comptime();
        let is_var = matches!(bp.ty.kind, crate::hir_repr::OwnedTyParamKind::Variadic(..));
        if is_ct {
            let Some(t) = pre_args
                .get(p_idx)
                .and_then(|&(e, _)| extract_const_term_for_stage(elab, e))
            else {
                return Ok(None);
            };
            spec_args.push(t);
        } else if is_var
            || param_tys.get(p_idx).is_some_and(|&pt| {
                crate::sigs::term_contains_any_marker(elab.pool(), pt, 0)
                    || matches!(elab.pool().view(pt), TermData::ComptimeCall { .. })
            })
        {
            let Some(&(_, pty)) = pre_args.get(p_idx) else {
                return Ok(None);
            };
            spec_args.push(pty.core);
        }
    }
    let Ok(Some(spec_body)) = exec.elaborate_specialized_fn_body(elab.pt, decl, &spec_args, false)
    else {
        return Ok(None);
    };
    let mut staged = comptime_vm::StagedSynthDefs::new(elab.unit, elab.pkg, elab.file, elab.module);
    let mut vm_diags = Vec::new();
    let vm_res = {
        let mut host =
            comptime_vm::FcuComptimeHost::with_services(elab.pt, exec, &exec.comptime_services);
        let mut vm = comptime_vm::ComptimeVm::new(
            &mut host,
            elab.unit,
            comptime_vm::VmBudget::default(),
            &mut staged,
            &mut vm_diags,
        );
        vm.eval_body(&spec_body, &vm_args)
    };
    match vm_res {
        Ok(val_term) => {
            let commit = staged.commit_to_fcu(elab.pt.fcu, elab.tid());
            let committed_term = if commit.staged_to_committed.is_empty() {
                val_term
            } else {
                crate::executor::remap_staged_decls_in_term(
                    elab.pool(),
                    elab.tid(),
                    val_term,
                    &commit.staged_to_committed,
                )
            };
            let e = elab.body.emit_comptime_value(
                TypeRef::from_closed(committed_term),
                final_ret,
                range,
            );
            Ok(Some((e, final_ret)))
        }
        Err(vm_err) => {
            if !elab.undo.in_speculative_probe() && !elab.in_symbolic_inline_fallback {
                let fn_name = meta
                    .map(|m| elab.pool().sym_str(m.name).to_string())
                    .unwrap_or_else(|| format!("decl#{}", decl.0));
                let msg = crate::type_display::format_vm_error(elab.pt.fcu, &vm_err);
                let diag = elab.emit_error(
                    span,
                    Some(2503),
                    format!("comptime call to `{fn_name}` failed: {msg}"),
                );
                return Err(ElabError::Failed(diag));
            }
            Ok(None)
        }
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn try_eval_runtime_comptime_call(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    decl: DeclId,
    meta: Option<fcu::DeclMeta>,
    pre_args: &[(ExprId, TypeRef)],
    final_ret: TypeRef,
    span: SourceSpan,
    range: SourceRange,
) -> ElabResult<Option<(ExprId, TypeRef)>> {
    let mut vm_args: SmallVec<[comptime_vm::VmVal; 8]> = SmallVec::with_capacity(pre_args.len());
    for &(arg_e, _) in pre_args {
        let Some(t) = extract_const_term_for_stage(elab, arg_e) else {
            return Ok(None);
        };
        let is_concrete_val = !matches!(
            elab.pool().view(t),
            TermData::Rigid { .. } | TermData::Bound { .. } | TermData::Hole { .. }
        ) && t != TermId::ANY_TYPE;
        if !is_concrete_val {
            return Ok(None);
        }
        vm_args.push(comptime_vm::VmVal::term(t));
    }
    let mut staged = comptime_vm::StagedSynthDefs::new(elab.unit, elab.pkg, elab.file, elab.module);
    let mut vm_diags = Vec::new();
    let vm_res = {
        let mut host =
            comptime_vm::FcuComptimeHost::with_services(elab.pt, exec, &exec.comptime_services);
        let mut vm = comptime_vm::ComptimeVm::new(
            &mut host,
            elab.unit,
            comptime_vm::VmBudget::default(),
            &mut staged,
            &mut vm_diags,
        );
        vm.call_decl(decl, &vm_args)
    };
    match vm_res {
        Ok(val_term) => {
            let commit = staged.commit_to_fcu(elab.pt.fcu, elab.tid());
            let committed_term = if commit.staged_to_committed.is_empty() {
                val_term
            } else {
                crate::executor::remap_staged_decls_in_term(
                    elab.pool(),
                    elab.tid(),
                    val_term,
                    &commit.staged_to_committed,
                )
            };
            let e = elab.body.emit_comptime_value(
                TypeRef::from_closed(committed_term),
                final_ret,
                range,
            );
            Ok(Some((e, final_ret)))
        }
        Err(vm_err) => {
            if !elab.undo.in_speculative_probe()
                && !elab.in_symbolic_inline_fallback
                && !elab.in_const_eval_probe
            {
                let fn_name = meta
                    .map(|m| elab.pool().sym_str(m.name).to_string())
                    .unwrap_or_else(|| format!("decl#{}", decl.0));
                let msg = crate::type_display::format_vm_error(elab.pt.fcu, &vm_err);
                let diag = elab.emit_error(
                    span,
                    Some(2503),
                    format!("comptime call to `{fn_name}` failed: {msg}"),
                );
                return Err(ElabError::Failed(diag));
            }
            Ok(None)
        }
    }
}

fn collect_type_expr_runtime_args(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
    out: &mut SmallVec<[OwnedExprId; 4]>,
    depth: usize,
) {
    if depth > 12 || expr_id.is_none() {
        return;
    }
    match &file.expr(expr_id).kind {
        OwnedExprKind::NFApplication(callee, args) | OwnedExprKind::Application(callee, args) => {
            let tparams_opt = resolve_expr_to_decl(elab.pt, file, *callee)
                .and_then(|d| elab.pt.ensure_decl_sig(d, exec).ok())
                .map(|s| decode_param_decls(elab.pool(), s.type_params));
            let mut pos_idx = 0usize;
            for a in args {
                if let OwnedArg::Named(n, ve) = a {
                    let sym = elab.intern_sym(n);
                    if tparams_opt.as_ref().is_some_and(|tps| {
                        tps.iter().any(|pd| {
                            pd.sort == Sort::Runtime
                                && (pd.name == OptSymId::some(sym) || n == "allocator")
                        })
                    }) {
                        out.push(*ve);
                        continue;
                    }
                } else if let OwnedArg::Positional(ve) = a {
                    let idx = pos_idx;
                    pos_idx += 1;
                    if tparams_opt
                        .as_ref()
                        .and_then(|tps| tps.get(idx))
                        .is_some_and(|pd| pd.sort == Sort::Runtime)
                    {
                        out.push(*ve);
                        continue;
                    }
                }
                if let OwnedArg::Positional(e)
                | OwnedArg::Named(_, e)
                | OwnedArg::Implicit(e)
                | OwnedArg::Expand(e) = a
                {
                    collect_type_expr_runtime_args(exec, elab, file, *e, out, depth + 1);
                }
            }
        }
        OwnedExprKind::Path { segments, res } => {
            let tparams_opt = res
                .and_then(|(p, i)| file.resolve_def(p, i))
                .and_then(|d| elab.pt.ensure_decl_sig(d, exec).ok())
                .map(|s| decode_param_decls(elab.pool(), s.type_params));
            for seg in segments {
                let mut pos_idx = 0usize;
                for a in &seg.args {
                    if let OwnedArg::Named(n, ve) = a {
                        let sym = elab.intern_sym(n);
                        if tparams_opt.as_ref().is_some_and(|tps| {
                            tps.iter().any(|pd| {
                                pd.sort == Sort::Runtime
                                    && (pd.name == OptSymId::some(sym) || n == "allocator")
                            })
                        }) {
                            out.push(*ve);
                            continue;
                        }
                    } else if let OwnedArg::Positional(ve) = a {
                        let idx = pos_idx;
                        pos_idx += 1;
                        if tparams_opt
                            .as_ref()
                            .and_then(|tps| tps.get(idx))
                            .is_some_and(|pd| pd.sort == Sort::Runtime)
                        {
                            out.push(*ve);
                            continue;
                        }
                    }
                    if let OwnedArg::Positional(e)
                    | OwnedArg::Named(_, e)
                    | OwnedArg::Implicit(e)
                    | OwnedArg::Expand(e) = a
                    {
                        collect_type_expr_runtime_args(exec, elab, file, *e, out, depth + 1);
                    }
                }
            }
        }
        OwnedExprKind::TyPtr(inner)
        | OwnedExprKind::TyOptional(inner)
        | OwnedExprKind::LiftType(inner) => {
            collect_type_expr_runtime_args(exec, elab, file, *inner, out, depth + 1);
        }
        OwnedExprKind::Tuple(items) => {
            for &it in items {
                collect_type_expr_runtime_args(exec, elab, file, it, out, depth + 1);
            }
        }
        _ => {}
    }
}

fn elaborate_projection(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    base_id: OwnedExprId,
    field_name: &str,
    expected: Option<TypeRef>,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    elaborate_projection_inner(exec, elab, file, base_id, field_name, expected, false, span)
}

#[allow(clippy::too_many_arguments)]
fn elaborate_projection_inner(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    base_id: OwnedExprId,
    field_name: &str,
    expected: Option<TypeRef>,
    allow_packed_ptr: bool,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    let range = UnitElab::to_range(span);

    // Recognize `DefaultAllocator.default` canonical global runtime singleton!
    if field_name == "default" {
        if let Some(base_decl) = resolve_expr_to_decl(elab.pt, file, base_id) {
            if elab.pt.fcu.protocols.default_allocator_decl == Some(base_decl)
                || elab
                    .pt
                    .fcu
                    .decls
                    .meta(base_decl)
                    .is_some_and(|m| elab.pool().sym_str(m.name) == "DefaultAllocator")
            {
                let gid = elab
                    .pt
                    .fcu
                    .runtime_origins
                    .get_or_intern(GlobalRuntimeOrigin::DefaultAllocator);
                let gterm = elab
                    .pool()
                    .intern_term(elab.tid(), &TermKey::RuntimeGlobal(gid));
                let alloc_ty = elab.pool().intern_term(
                    elab.tid(),
                    &TermKey::Nominal {
                        decl: base_decl,
                        args: &[],
                    },
                );
                let ptr_ty = TypeRef::from_closed(
                    elab.pool()
                        .intern_term(elab.tid(), &TermKey::Pointer(alloc_ty)),
                );
                let e = elab
                    .body
                    .emit_comptime_value(TypeRef::from_closed(gterm), ptr_ty, range);
                return Ok((e, ptr_ty));
            }
        }
    }

    // Type-level projection: `u64.MAX`, `Self.MIN`, `MyEnum.UnitVariant`, `MyEnum.group.leaf`,
    // and associated const/fn refs!
    let field_sym = elab.intern_sym(field_name);
    // Unwind nested projection chain (`Event.network.nested.stalled`) for hierarchical enum groups.
    let mut chain_root = base_id;
    let mut chain_segs: SmallVec<[&str; 4]> = SmallVec::new();
    chain_segs.push(field_name);
    while let OwnedExprKind::Projection(inner_base, inner_seg) = &file.expr(chain_root).kind {
        chain_segs.push(inner_seg.as_str());
        chain_root = *inner_base;
    }
    if chain_segs.len() > 1 {
        if let Some(root_ty) = try_eval_type_receiver(exec, elab, file, chain_root)?
            && let TermData::Nominal { decl, .. } = elab.pool().view(root_ty)
            && let Ok(hdr) = elab.pt.ensure_nominal_header(decl, exec).copied()
            && matches!(hdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum)
        {
            chain_segs.reverse();
            let dotted = chain_segs.join(".");
            let dotted_sym = elab.intern_sym(&dotted);
            let variants = decode_nominal_variants(elab.pool(), hdr.variants);
            if let Some(idx) = variants.iter().position(|v| v.name == dotted_sym) {
                let res_ty = TypeRef::from_closed(root_ty);
                let e = elab.body.emit_variant(decl, idx as u32, &[], res_ty, range);
                return Ok((e, res_ty));
            }
            let prefix = format!("{dotted}.");
            if variants
                .iter()
                .any(|v| elab.pool().sym_str(v.name).starts_with(&prefix))
                && !elab.undo.in_speculative_probe()
            {
                let ename = elab.format_term(root_ty);
                let diag = elab.emit_error(
                    span,
                    Some(2266),
                    format!("enum group `{ename}.{dotted}` is not a value and cannot be constructed directly"),
                );
                return Err(ElabError::Failed(diag));
            }
        } else if let OwnedExprKind::Lit(OwnedLit::Symbol(root_sym)) = &file.expr(chain_root).kind
            && let Some(mut exp_tr) = expected
        {
            chain_segs.push(root_sym.as_str());
            chain_segs.reverse();
            let dotted = chain_segs.join(".");
            let dotted_sym = elab.intern_sym(&dotted);
            for _ in 0..4 {
                match elab.pool().view(exp_tr.core) {
                    TermData::Optional(inner)
                    | TermData::ErrorResult { result: inner, .. }
                    | TermData::DeferredErrorResult { result: inner, .. }
                    | TermData::Computation { result: inner, .. } => {
                        exp_tr = TypeRef::new(inner, exp_tr.env);
                    }
                    TermData::Nominal { decl, .. } => {
                        if let Ok(hdr) = elab.pt.ensure_nominal_header(decl, exec).copied()
                            && matches!(hdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum)
                        {
                            let variants = decode_nominal_variants(elab.pool(), hdr.variants);
                            if let Some(idx) = variants.iter().position(|v| v.name == dotted_sym) {
                                let e =
                                    elab.body.emit_variant(decl, idx as u32, &[], exp_tr, range);
                                return Ok((e, exp_tr));
                            }
                        }
                        break;
                    }
                    _ => break,
                }
            }
        }
    }
    if let Some(target_ty) = try_eval_type_receiver(exec, elab, file, base_id)? {
        if let TermData::Nominal { decl, .. } = elab.pool().view(target_ty) {
            if let Ok(hdr) = elab.pt.ensure_nominal_header(decl, exec).copied() {
                if matches!(hdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum) {
                    let variants = decode_nominal_variants(elab.pool(), hdr.variants);
                    for (idx, v) in variants.iter().enumerate() {
                        if v.name == field_sym {
                            let res_ty = TypeRef::from_closed(target_ty);
                            let e = elab.body.emit_variant(decl, idx as u32, &[], res_ty, range);
                            return Ok((e, res_ty));
                        }
                    }
                }
            }
        }
        let target_inf = elab.inf.frozen(TypeRef::from_closed(target_ty));
        let inherent = resolve_inherent_members(elab.pt, &elab.inf, target_inf, field_sym);
        let assoc_decl = select_inherent_member(exec, elab, &inherent, target_ty)
            .or_else(|| find_trait_method_for_receiver(exec, elab, target_inf, field_sym));
        if let Some(member_decl) = assoc_decl {
            return elaborate_decl_ref(exec, elab, member_decl, expected, span);
        }
        if !elab.undo.in_speculative_probe()
            && target_ty != TermId::TYPE
            && matches!(
                elab.pool().view(target_ty),
                TermData::Nominal { .. } | TermData::NormalForm { .. }
            )
        {
            let ty_str = elab.format_term(target_ty);
            let diag = elab.emit_error(
                span,
                Some(2266),
                format!("no associated item `{field_name}` on type `{ty_str}`"),
            );
            return Err(ElabError::Failed(diag));
        }
    }

    // Place projection through deref (`p.*.field`): project `PtrField(p, field)` and read only
    // the field (so reading a `Copy` field out of `*NonCopyStruct` does not move the whole struct).
    if !elab.modal.contains(UnitModalFlags::IN_COMPTIME) {
        if let OwnedExprKind::Deref(ptr_id) = &file.expr(base_id).kind {
            let (ptr_e, ptr_ty) = elaborate_expr(exec, elab, file, *ptr_id, None)?;
            if let TermData::Pointer(inner_core) = elab.pool().view(ptr_ty.core) {
                if let TermData::Nominal { decl, args } = elab.pool().view(inner_core) {
                    if let Ok(hdr) = elab.pt.ensure_nominal_header(decl, exec).copied() {
                        if matches!(hdr.kind, DeclKind::Struct | DeclKind::SyntheticStruct) {
                            let fields = decode_nominal_fields(elab.pool(), hdr.fields);
                            for (idx, f) in fields.iter().enumerate() {
                                if f.name == field_sym {
                                    let fty_core = if args.is_empty() {
                                        f.ty
                                    } else {
                                        subst_term(elab.pool(), elab.tid(), f.ty, 0, &args)
                                    };
                                    let fty_env = if !ptr_ty.env.is_empty()
                                        && term_contains_hole(elab.pool(), fty_core, 0)
                                    {
                                        ptr_ty.env
                                    } else {
                                        fcu::RuntimeEnvId::EMPTY
                                    };
                                    let fty = TypeRef::new(fty_core, fty_env);
                                    if !elab.modal.contains(UnitModalFlags::IN_UNSAFE)
                                        && !elab.modal.contains(UnitModalFlags::IN_SPEC)
                                        && is_type_provably_non_copy(exec, elab, fty.core)
                                    {
                                        let fty_str = elab.format_type_ref(fty);
                                        let diag = elab.emit_error(
                                            span,
                                            Some(2225),
                                            format!(
                                                "cannot move out of a pointer field via `.*`: field type `{fty_str}` does not implement `Copy`"
                                            ),
                                        );
                                        return Err(ElabError::Failed(diag));
                                    }
                                    let ptr_fty = TypeRef::new(
                                        elab.pool()
                                            .intern_term(elab.tid(), &TermKey::Pointer(fty.core)),
                                        fty.env,
                                    );
                                    let pe = elab.body.emit_ptr_field(
                                        ptr_e,
                                        OptDeclId::some(decl),
                                        idx as u32,
                                        ptr_fty,
                                        range,
                                    );
                                    let re = elab.body.emit_read_ptr(pe, fty, range);
                                    return Ok((re, fty));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let (base_e, base_ty) = elaborate_expr(exec, elab, file, base_id, None)?;

    // Auto-deref pointer field projection (`ptr.field` -> `Op::PtrField`).
    let (is_ptr, inner_core) = match elab.pool().view(base_ty.core) {
        TermData::Pointer(inner) => (true, inner),
        other => {
            let _ = other;
            (false, base_ty.core)
        }
    };
    if is_ptr && elab.modal.contains(UnitModalFlags::IN_COMPTIME) {
        let diag = elab.emit_error(
            span,
            Some(2210),
            "pointer operations cannot execute at comptime",
        );
        return Err(ElabError::Failed(diag));
    }

    if let TermData::Nominal { decl, args } = elab.pool().view(inner_core) {
        if let Ok(hdr) = elab.pt.ensure_nominal_header(decl, exec).copied() {
            if matches!(hdr.kind, DeclKind::Struct | DeclKind::SyntheticStruct) {
                if is_ptr
                    && !allow_packed_ptr
                    && hdr.packed_mode != semantic_pool::PackedMode::None as u8
                {
                    let diag = elab.emit_error(
                        span,
                        Some(2211),
                        "cannot take an aligned pointer to a field of a packed struct",
                    );
                    return Err(ElabError::Failed(diag));
                }
                let fields = decode_nominal_fields(elab.pool(), hdr.fields);
                for (idx, f) in fields.iter().enumerate() {
                    if f.name == field_sym {
                        let fty_core = if args.is_empty() {
                            f.ty
                        } else {
                            subst_term(elab.pool(), elab.tid(), f.ty, 0, &args)
                        };
                        let fty_env = if !base_ty.env.is_empty()
                            && term_contains_hole(elab.pool(), fty_core, 0)
                        {
                            base_ty.env
                        } else {
                            fcu::RuntimeEnvId::EMPTY
                        };
                        let fty = TypeRef::new(fty_core, fty_env);
                        let (e, out_ty) = if is_ptr {
                            let ptr_fty = TypeRef::new(
                                elab.pool()
                                    .intern_term(elab.tid(), &TermKey::Pointer(fty.core)),
                                fty.env,
                            );
                            let pe = elab.body.emit_ptr_field(
                                base_e,
                                OptDeclId::some(decl),
                                idx as u32,
                                ptr_fty,
                                range,
                            );
                            (pe, ptr_fty)
                        } else {
                            let fe = elab.body.emit_field(
                                base_e,
                                OptDeclId::some(decl),
                                idx as u32,
                                fty,
                                range,
                            );
                            (fe, fty)
                        };
                        return Ok((e, out_ty));
                    }
                }
            } else if matches!(hdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum) {
                let variants = decode_nominal_variants(elab.pool(), hdr.variants);
                for (idx, v) in variants.iter().enumerate() {
                    if v.name == field_sym {
                        let e = elab
                            .body
                            .emit_variant(decl, idx as u32, &[], base_ty, range);
                        return Ok((e, base_ty));
                    }
                }
            }
        }
    }

    if !elab.undo.in_speculative_probe() {
        let missing_field_on_concrete = match elab.pool().view(inner_core) {
            TermData::Nominal { decl, .. } => elab
                .pt
                .ensure_nominal_header(decl, exec)
                .ok()
                .is_some_and(|hdr| {
                    matches!(
                        hdr.kind,
                        DeclKind::Struct
                            | DeclKind::SyntheticStruct
                            | DeclKind::Enum
                            | DeclKind::SyntheticEnum
                    )
                }),
            TermData::NormalForm { head, .. } => elab
                .pt
                .fcu
                .decls
                .meta(head)
                .is_some_and(|m| matches!(m.kind, DeclKind::NormalFormHead | DeclKind::Const)),
            TermData::Primitive(p) => {
                !matches!(p, Primitive::Type | Primitive::Object | Primitive::Never)
            }
            TermData::Optional(_)
            | TermData::ErrorResult { .. }
            | TermData::Tuple(_)
            | TermData::Function { .. }
            | TermData::PureFunction(_)
            | TermData::UnsafeFunction(_)
            | TermData::Closure { .. }
            | TermData::ContextualClosure { .. } => true,
            TermData::Bound { .. } | TermData::Rigid { .. } => {
                let in_deriver = elab
                    .pt
                    .fcu
                    .decls
                    .meta(elab.owner_decl)
                    .and_then(|m| m.parent.get())
                    .and_then(|p| elab.pt.fcu.decls.meta(p))
                    .is_some_and(|pm| pm.kind == DeclKind::CodeGenerator);
                base_ty.core != TermId::TYPE
                    && !elab.modal.contains(UnitModalFlags::IN_COMPTIME)
                    && !elab.in_symbolic_inline_fallback
                    && !in_deriver
            }
            _ => false,
        };
        if missing_field_on_concrete {
            let ty_str = elab.format_term(inner_core);
            let diag = elab.emit_error(
                span,
                Some(2266),
                format!("no field `{field_name}` on type `{ty_str}`"),
            );
            return Err(ElabError::Failed(diag));
        }
    }

    let ty = expected.unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE));
    let e = elab.body.emit_named_field(base_e, field_sym, ty, range);
    Ok((e, ty))
}

#[allow(clippy::too_many_arguments)]
fn elaborate_closure_expr(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    params: &[crate::hir_repr::OwnedClosureParam],
    ret_ty_opt: Option<OwnedExprId>,
    body_id: OwnedBodyId,
    expected: Option<TypeRef>,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    let range = UnitElab::to_range(span);
    let expected_sig = expected.map(|e| extract_callable_sig(elab.pool(), e.core));

    let outer_cutoff = elab.locals.len();
    elab.captures.push(CaptureFrame {
        outer_local_cutoff: outer_cutoff,
        captured_locals: Vec::new(),
    });
    elab.locals.push_scope();

    let mut param_locals = SmallVec::<[LocalIdx; 4]>::with_capacity(params.len());
    let mut param_specs = SmallVec::<[semantic_pool::ParamSpec; 4]>::with_capacity(params.len());

    let scope = current_type_scope(elab);
    for (idx, p) in params.iter().enumerate() {
        let pty = if let Some(ty_e) = p.ty {
            eval_type_expr_to_type_ref(exec, elab, file, ty_e, &scope)?
        } else if let Some((ref exp_params, _)) = expected_sig {
            exp_params
                .get(idx)
                .copied()
                .filter(|&t| !crate::sigs::term_contains_any_marker(elab.pool(), t, 0))
                .map(TypeRef::from_closed)
                .unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE))
        } else {
            TypeRef::from_closed(TermId::ANY_TYPE)
        };

        let pname = match &file.pat(p.pat).kind {
            OwnedPatternKind::Binding { name, .. } => OptSymId::some(elab.intern_sym(name)),
            _ => OptSymId::NONE,
        };
        let loc = elab.alloc_local(
            pty,
            LocalSlotFlags::PARAM | LocalSlotFlags::IMMUTABLE,
            p.local_id,
            pname,
        );
        param_locals.push(loc);
        param_specs.push(semantic_pool::ParamSpec {
            ty: pty.core,
            sort: Sort::Runtime,
        });
    }

    let ret_exp = match ret_ty_opt {
        Some(rt) => Some(eval_type_expr_to_type_ref(exec, elab, file, rt, &scope)?),
        None => expected_sig.and_then(|(_, r)| {
            if crate::sigs::term_contains_any_marker(elab.pool(), r, 0) {
                None
            } else {
                Some(TypeRef::from_closed(r))
            }
        }),
    };

    let saved_expected_return = std::mem::replace(&mut elab.expected_return_ty, ret_exp);
    let body_res = if !body_id.is_none() {
        elaborate_expr(exec, elab, file, file.body(body_id).value, ret_exp)
    } else {
        let t = ret_exp.unwrap_or(TypeRef::from_closed(TermId::VOID));
        Ok((elab.body.emit_unit(t, range), t))
    };
    elab.expected_return_ty = saved_expected_return;
    let (body_e, body_ty) = body_res?;

    elab.locals.pop_scope();
    let frame = elab.captures.pop().unwrap_or(CaptureFrame {
        outer_local_cutoff: outer_cutoff,
        captured_locals: Vec::new(),
    });

    let mut cap_specs = SmallVec::<[CaptureSpec; 4]>::with_capacity(frame.captured_locals.len());
    let mut env_tys = SmallVec::<[TermId; 4]>::with_capacity(frame.captured_locals.len());
    for &(outer_local, cap_local, cap_ty) in &frame.captured_locals {
        let init_e = elab.body.emit_local(outer_local, cap_ty, range);
        cap_specs.push(CaptureSpec {
            binding: cap_local,
            ty: cap_ty,
            initializer: init_e,
        });
        env_tys.push(cap_ty.core);
    }

    let sig_result = match ret_exp {
        Some(exp) if matches!(elab.pool().view(exp.core), TermData::Computation { .. }) => exp.core,
        _ => {
            let mut body_effs: SmallVec<[(DeclId, SmallVec<[TermId; 4]>); 4]> = SmallVec::new();
            collect_body_unhandled_effects(&elab.body, elab.pool(), body_e, &mut body_effs);
            if !body_effs.is_empty() {
                let eff_ops: SmallVec<[semantic_pool::EffectOpRef<'_>; 4]> = body_effs
                    .iter()
                    .map(|(decl, args)| semantic_pool::EffectOpRef {
                        decl: *decl,
                        args: args.as_slice(),
                    })
                    .collect();
                elab.pool().intern_term(
                    elab.tid(),
                    &TermKey::Computation {
                        effects: &eff_ops,
                        result: body_ty.core,
                    },
                )
            } else {
                body_ty.core
            }
        }
    };
    let sig_core = elab.pool().intern_term(
        elab.tid(),
        &TermKey::Function {
            params: &param_specs,
            result: sig_result,
        },
    );
    let clos_core = elab.pool().intern_term(
        elab.tid(),
        &TermKey::Closure {
            environment: &env_tys,
            signature: sig_core,
        },
    );
    let clos_ty = TypeRef::from_closed(clos_core);
    // Per Flurry's closure-type contract (`docs/type/qualified-types/closure-type.md`),
    // plain `fn(...) -> ...` targets accept non-capturing lambdas (empty-environment
    // elimination), but MUST reject capturing closures unless the target carries `%c`.
    // Concrete closure contexts (`%{} fn(...)` / `%{a: i32} fn(...)`) must also match the
    // captured environment's arity and binding types!
    if let Some(exp_raw) = expected {
        let exp_core = unwrap_computation(elab.pool(), exp_raw).core;
        match elab.pool().view(exp_core) {
            TermData::Function { .. } | TermData::PureFunction(_) | TermData::UnsafeFunction(_) => {
                if !env_tys.is_empty() {
                    let diag = elab.emit_error(
                        span,
                        Some(2260),
                        "capturing closure cannot be passed to plain `fn(...)` type; use an environment-parameterized closure type `%c fn(...)` with `c: Type.vars.Closure`",
                    );
                    return Err(ElabError::Failed(diag));
                }
            }
            TermData::ContextualClosure { context, .. } => {
                let ctx_tys: Option<SmallVec<[TermId; 4]>> = match elab.pool().view(context) {
                    TermData::ClosureContextValue(tys) | TermData::Tuple(tys) => {
                        Some(tys.into_iter().collect())
                    }
                    TermData::ValRecord(fields) | TermData::Record(fields) => {
                        Some(fields.into_iter().map(|(_, ty)| ty).collect())
                    }
                    _ => None,
                };
                if let Some(expected_tys) = ctx_tys {
                    if expected_tys.is_empty() && !env_tys.is_empty() {
                        let diag = elab.emit_error(
                            span,
                            Some(2260),
                            "capturing closure cannot satisfy empty closure context `%{}`",
                        );
                        return Err(ElabError::Failed(diag));
                    }
                    if !expected_tys.is_empty() {
                        if env_tys.len() != expected_tys.len() {
                            let diag = elab.emit_error(
                                span,
                                Some(2260),
                                format!(
                                    "closure capture count mismatch: expected {} capture(s), found {}",
                                    expected_tys.len(),
                                    env_tys.len()
                                ),
                            );
                            return Err(ElabError::Failed(diag));
                        }
                        for (idx, (&cap_ty, &exp_cap_ty)) in
                            env_tys.iter().zip(expected_tys.iter()).enumerate()
                        {
                            if cap_ty != TermId::ANY_TYPE
                                && exp_cap_ty != TermId::ANY_TYPE
                                && !matches!(
                                    elab.pool().view(exp_cap_ty),
                                    TermData::Bound { .. } | TermData::Rigid { .. }
                                )
                                && cap_ty != exp_cap_ty
                            {
                                let exp_s = elab.format_term(exp_cap_ty);
                                let got_s = elab.format_term(cap_ty);
                                let diag = elab.emit_error(
                                    span,
                                    Some(2202),
                                    format!(
                                        "closure capture #{idx} type mismatch: expected `{exp_s}`, found `{got_s}`"
                                    ),
                                );
                                return Err(ElabError::Failed(diag));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let e = elab
        .body
        .emit_closure(&param_locals, &cap_specs, body_e, clos_ty, range);
    Ok((e, clos_ty))
}

fn extract_dep_param_term(elab: &UnitElab<'_, '_, '_>, expr_id: ExprId) -> Option<TermId> {
    match elab.body.expr_view(expr_id) {
        body_ir::ExprView::TypeValue(tr)
        | body_ir::ExprView::ComptimeValue(tr)
        | body_ir::ExprView::StagedValue(tr) => Some(tr.core),
        body_ir::ExprView::LitSym(s) => {
            Some(elab.pool().intern_term(elab.tid(), &TermKey::ValSymbol(s)))
        }
        body_ir::ExprView::LitStr(s) => {
            Some(elab.pool().intern_term(elab.tid(), &TermKey::ValString(s)))
        }
        body_ir::ExprView::LitBool(b) => Some(if b {
            TermId::VAL_TRUE
        } else {
            TermId::VAL_FALSE
        }),
        body_ir::ExprView::LitI64(v) => Some(if let Ok(i) = i32::try_from(v) {
            elab.pool().intern_term(elab.tid(), &TermKey::ValIntI32(i))
        } else {
            let big = semantic_pool::BigIntData::from_i128(i128::from(v));
            elab.pool().intern_term(
                elab.tid(),
                &TermKey::ValIntBig {
                    negative: big.negative,
                    limbs: &big.limbs,
                },
            )
        }),
        body_ir::ExprView::LitU64(v) => Some(if let Ok(i) = i32::try_from(v) {
            elab.pool().intern_term(elab.tid(), &TermKey::ValIntI32(i))
        } else {
            let big = semantic_pool::BigIntData::from_u128(u128::from(v));
            elab.pool().intern_term(
                elab.tid(),
                &TermKey::ValIntBig {
                    negative: false,
                    limbs: &big.limbs,
                },
            )
        }),
        body_ir::ExprView::LitTerm(t) => Some(t),
        body_ir::ExprView::Local(loc) => elab
            .locals
            .extra(loc)
            .and_then(|ex| ex.comptime_const_val.or(ex.dep_rigid)),
        _ => None,
    }
}

/// Conservatively check whether a HIR default expression mentions a preceding parameter
/// by HIR `local_id` or lexical name (used only to decide whether a non-local runtime
/// argument needs hoisting into a single-evaluation temp local).
fn hir_expr_mentions_param(
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
    local_id: u32,
    name: &str,
) -> bool {
    if expr_id.is_none() {
        return false;
    }
    let check_arg = |a: &OwnedArg| {
        let e = match a {
            OwnedArg::Positional(e)
            | OwnedArg::Named(_, e)
            | OwnedArg::Implicit(e)
            | OwnedArg::Expand(e)
            | OwnedArg::PostLambda(e) => *e,
        };
        hir_expr_mentions_param(file, e, local_id, name)
    };
    let check_block = |blk: &OwnedBlock| {
        blk.expr
            .is_some_and(|v| hir_expr_mentions_param(file, v, local_id, name))
            || blk
                .stmts
                .iter()
                .any(|&s| hir_expr_mentions_param(file, s, local_id, name))
    };
    match &file.expr(expr_id).kind {
        OwnedExprKind::ResolvedLocal(n, lid) | OwnedExprKind::ResolvedFnParam(n, lid) => {
            *lid == local_id || (!name.is_empty() && n == name)
        }
        OwnedExprKind::UnresolvedIdent(n) => !name.is_empty() && n == name,
        OwnedExprKind::SelfValue => name == "self",
        OwnedExprKind::Path { segments, .. } => {
            !name.is_empty()
                && segments.len() == 1
                && segments[0].args.is_empty()
                && segments[0].name == name
        }
        OwnedExprKind::Application(callee, args)
        | OwnedExprKind::NFApplication(callee, args)
        | OwnedExprKind::Index(callee, args) => {
            hir_expr_mentions_param(file, *callee, local_id, name) || args.iter().any(check_arg)
        }
        OwnedExprKind::Projection(base, _)
        | OwnedExprKind::Unary(_, base)
        | OwnedExprKind::Deref(base)
        | OwnedExprKind::Ref(base)
        | OwnedExprKind::OptionPropagate(base)
        | OwnedExprKind::ErrorPropagate(base)
        | OwnedExprKind::ErrorNew(base)
        | OwnedExprKind::Semi(base)
        | OwnedExprKind::InlineControl(base) => {
            hir_expr_mentions_param(file, *base, local_id, name)
        }
        OwnedExprKind::Binary(_, lhs, rhs)
        | OwnedExprKind::Assign(lhs, rhs)
        | OwnedExprKind::AssignOp(_, lhs, rhs)
        | OwnedExprKind::Cast(lhs, rhs)
        | OwnedExprKind::DynCast(lhs, rhs) => {
            hir_expr_mentions_param(file, *lhs, local_id, name)
                || hir_expr_mentions_param(file, *rhs, local_id, name)
        }
        OwnedExprKind::Tuple(elems) | OwnedExprKind::List(elems) => elems
            .iter()
            .any(|&e| hir_expr_mentions_param(file, e, local_id, name)),
        OwnedExprKind::Block(blk)
        | OwnedExprKind::UnsafeBlock(blk)
        | OwnedExprKind::ComptimeBlock(blk)
        | OwnedExprKind::Loop(blk) => check_block(blk),
        OwnedExprKind::Let(decl) => decl
            .init
            .is_some_and(|e| hir_expr_mentions_param(file, e, local_id, name)),
        OwnedExprKind::If(cond, then_blk, else_opt) => {
            hir_expr_mentions_param(file, *cond, local_id, name)
                || check_block(then_blk)
                || else_opt.is_some_and(|e| hir_expr_mentions_param(file, e, local_id, name))
        }
        OwnedExprKind::InlineIf {
            cond,
            then_expr,
            else_expr,
        } => {
            hir_expr_mentions_param(file, *cond, local_id, name)
                || hir_expr_mentions_param(file, *then_expr, local_id, name)
                || else_expr.is_some_and(|e| hir_expr_mentions_param(file, e, local_id, name))
        }
        OwnedExprKind::When(arms) => arms.iter().any(|arm| {
            arm.cond
                .is_some_and(|c| hir_expr_mentions_param(file, c, local_id, name))
                || hir_expr_mentions_param(file, arm.body, local_id, name)
        }),
        OwnedExprKind::Match(scrut, arms) => {
            hir_expr_mentions_param(file, *scrut, local_id, name)
                || arms
                    .iter()
                    .any(|arm| hir_expr_mentions_param(file, arm.body, local_id, name))
        }
        _ => false,
    }
}

/// Elaborate an omitted optional parameter's default expression in the callee's own lexical
/// module/file scope, with ALL of the callee's solved clause parameters (impl/trait + fn)
/// and ALL preceding formal parameters (`0..p_idx`, both comptime and runtime) bound to the
/// callsite's actual arguments.
#[allow(clippy::too_many_arguments)]
fn elaborate_callee_default_arg(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    callee_decl: DeclId,
    callee_meta: Option<fcu::DeclMeta>,
    callee_file: &OwnedFileHir,
    callee_sig: &crate::hir_repr::OwnedFnSig,
    type_param_decls: &[fcu_tyres::ParamDecl],
    clause_metas: &[semantic_pool::InferTermId],
    dep_param_vals: &[TermId],
    pre_args: &mut [(ExprId, TypeRef)],
    p_idx: usize,
    def_e: OwnedExprId,
    p_exp: Option<TypeRef>,
    range: SourceRange,
) -> ElabResult<(ExprId, TypeRef)> {
    // 1. Collect clause `def_id`s from parent impl/trait + callee fn so `ResolvedClauseParam`
    //    matches by `def_id` as well as by name.
    let parent_hir = callee_meta
        .and_then(|m| m.parent.get())
        .and_then(|pdecl| exec.load_decl_hir(elab.pt.fcu, pdecl));
    let mut clause_def_ids: SmallVec<[(&str, Option<(u32, u32)>); 8]> = SmallVec::new();
    if let Some((_, ref p_item)) = parent_hir {
        let parent_cps = match &p_item.kind {
            crate::hir_repr::OwnedItemKind::Impl(imp) => Some(imp.clause_params.as_slice()),
            crate::hir_repr::OwnedItemKind::Trait(tr) => Some(tr.clause_params.as_slice()),
            crate::hir_repr::OwnedItemKind::Struct(st) => Some(st.clause_params.as_slice()),
            crate::hir_repr::OwnedItemKind::Enum(en) => Some(en.clause_params.as_slice()),
            _ => None,
        };
        if let Some(cps) = parent_cps {
            for cp in cps {
                clause_def_ids.push((cp.name.as_str(), cp.def_id));
            }
        }
    }
    for cp in &callee_sig.clause_params {
        clause_def_ids.push((cp.name.as_str(), cp.def_id));
    }

    // 2. Build callee's `clause_scope`: solved clause params + preceding comptime formal params.
    let mut callee_clause_scope: Vec<(fcu::SymId, Option<(u32, u32)>, TermId, TermId)> =
        Vec::with_capacity(type_param_decls.len() + p_idx);
    let mut solved_clause_terms: SmallVec<[TermId; 8]> =
        SmallVec::with_capacity(type_param_decls.len());
    for (idx, &m_id) in clause_metas.iter().enumerate() {
        let pd = type_param_decls[idx];
        let term = freeze_type_ref(&elab.inf, elab.pool(), elab.tid(), m_id)
            .ok()
            .map(|tr| tr.core)
            .filter(|&t| t != TermId::ANY_TYPE)
            .unwrap_or_else(|| {
                if pd.default_val != TermId::ANY_TYPE {
                    subst_term(
                        elab.pool(),
                        elab.tid(),
                        pd.default_val,
                        0,
                        &solved_clause_terms,
                    )
                } else {
                    TermId::ANY_TYPE
                }
            });
        solved_clause_terms.push(term);
        if term != TermId::ANY_TYPE {
            if let Some(sym) = pd.name.get() {
                let sname = elab.pool().sym_str(sym);
                let did = clause_def_ids
                    .iter()
                    .find(|&&(n, _)| n == sname)
                    .and_then(|&(_, d)| d);
                callee_clause_scope.push((sym, did, term, pd.domain));
            }
        }
    }

    // Preceding formal parameters `0..p_idx`: bind comptime/dependent params into
    // `callee_clause_scope` and collect runtime params to bind into temporary lexical locals.
    let mut runtime_param_bindings: SmallVec<[(u32, fcu::SymId, LocalIdx); 8]> = SmallVec::new();
    let prev_count = p_idx.min(callee_sig.params.len()).min(pre_args.len());
    for prev_idx in 0..prev_count {
        let prev_fp = &callee_sig.params[prev_idx];
        let (prev_expr, prev_ty) = pre_args[prev_idx];
        let prev_sym = elab.intern_sym(&prev_fp.name);
        let ct_term = dep_param_vals
            .get(prev_idx)
            .copied()
            .filter(|&t| t != TermId::ANY_TYPE)
            .or_else(|| {
                if prev_fp.ty.is_comptime() {
                    extract_dep_param_term(elab, prev_expr)
                } else {
                    None
                }
            });
        if let Some(dt) = ct_term {
            callee_clause_scope.push((prev_sym, None, dt, prev_ty.core));
        } else if let body_ir::ExprView::Local(existing_local) = elab.body.expr_view(prev_expr) {
            runtime_param_bindings.push((prev_fp.local_id, prev_sym, existing_local));
        } else if hir_expr_mentions_param(callee_file, def_e, prev_fp.local_id, &prev_fp.name) {
            // Hoist non-local runtime arg into a single-evaluation temp local so default expr
            // reads the already-evaluated argument value without duplicating side effects.
            let tmp = elab.alloc_local(
                prev_ty,
                LocalSlotFlags::IMMUTABLE,
                crate::locals::NO_HIR_LOCAL,
                OptSymId::NONE,
            );
            let let_e = elab.body.emit_let(tmp, prev_expr, prev_ty, range);
            let local_e = elab.body.emit_local(tmp, prev_ty, range);
            let hoisted = elab.body.emit_block(&[let_e], local_e, prev_ty, range);
            pre_args[prev_idx] = (hoisted, prev_ty);
            runtime_param_bindings.push((prev_fp.local_id, prev_sym, tmp));
        }
    }

    // 3. Isolate caller lexical scope and switch to callee's declaring module/file/package.
    let saved_pkg = elab.pkg;
    let saved_file = elab.file;
    let saved_module = elab.module;
    let saved_clause_scope = std::mem::replace(&mut elab.clause_scope, callee_clause_scope);
    let saved_hir_to_local = std::mem::take(&mut elab.locals.hir_to_local);
    let saved_name_scopes = std::mem::take(&mut elab.locals.name_scopes);
    let saved_scope_depth = elab.locals.scope_depth;

    if let Some(cm) = callee_meta {
        elab.pkg = cm.pkg;
        elab.file = cm.file;
        elab.module = cm.module;
    } else if let Some(cm) = elab.pt.fcu.decls.meta(callee_decl) {
        elab.pkg = cm.pkg;
        elab.file = cm.file;
        elab.module = cm.module;
    }
    elab.locals.scope_depth = 0;
    for &(hir_lid, sym, loc) in &runtime_param_bindings {
        if hir_lid != crate::locals::NO_HIR_LOCAL {
            elab.locals.hir_to_local.insert(hir_lid, loc);
        }
        if sym != fcu::SymId::EMPTY {
            elab.locals.name_scopes.push((sym, loc, 0));
        }
    }

    let res = elaborate_expr(exec, elab, callee_file, def_e, p_exp);

    // 4. Unconditionally restore caller lexical scope.
    elab.pkg = saved_pkg;
    elab.file = saved_file;
    elab.module = saved_module;
    elab.clause_scope = saved_clause_scope;
    elab.locals.hir_to_local = saved_hir_to_local;
    elab.locals.name_scopes = saved_name_scopes;
    elab.locals.scope_depth = saved_scope_depth;

    res
}

fn elaborate_ident_ref(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    _file: &OwnedFileHir,
    name: &str,
    def_id: Option<(u32, u32)>,
    expected: Option<TypeRef>,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    let range = UnitElab::to_range(span);
    let sym = elab.intern_sym(name);

    // 1. Lexical local variable.
    if let Some(local) = elab.locals.lookup_name(sym) {
        if let Some(ct_val) = elab
            .locals
            .extra(local)
            .and_then(|ex| ex.comptime_const_val)
        {
            let ty = elab.current_local_ty(local);
            let e = if ty.core == TermId::TYPE {
                elab.body
                    .emit_type_value(TypeRef::from_closed(ct_val), ty, range)
            } else {
                elab.body
                    .emit_comptime_value(TypeRef::from_closed(ct_val), ty, range)
            };
            if let Some(exp) = expected {
                unify_expected(elab, ty, exp, span)?;
            }
            return Ok((e, ty));
        }
        let ty = elab.current_local_ty(local);
        record_closure_capture_if_needed(elab, local, ty);
        let e = elab.body.emit_local(local, ty, range);
        if let Some(exp) = expected {
            unify_expected(elab, ty, exp, span)?;
        }
        return Ok((e, ty));
    }

    // 2. Active clause parameter.
    for &(csym, cdid, term, dom) in elab.clause_scope.iter().rev() {
        if csym == sym || (def_id.is_some() && cdid == def_id) {
            let ty = TypeRef::from_closed(dom);
            let e = if dom == TermId::TYPE {
                elab.body
                    .emit_type_value(TypeRef::from_closed(term), ty, range)
            } else {
                elab.body
                    .emit_comptime_value(TypeRef::from_closed(term), ty, range)
            };
            return Ok((e, ty));
        }
    }

    // 3. Module / prelude declaration.
    if let Some(decl) = lookup_module_or_prelude_export(elab.pt, elab.module, elab.pkg, sym) {
        return elaborate_decl_ref(exec, elab, decl, expected, span);
    }

    // 4. Builtin primitive type name in expression position.
    if let Some(prim) = crate::ingest::builtin_name_to_primitive(name) {
        let t = elab
            .pool()
            .intern_term(elab.tid(), &TermKey::Primitive(prim));
        let ty = TypeRef::from_closed(TermId::TYPE);
        let e = elab
            .body
            .emit_type_value(TypeRef::from_closed(t), ty, range);
        return Ok((e, ty));
    }

    if !elab.undo.in_speculative_probe() {
        let diag = elab.emit_error(span, Some(2201), format!("unresolved identifier `{name}`"));
        return Err(ElabError::Failed(diag));
    }
    Err(ElabError::TransitiveFail)
}

fn elaborate_decl_ref(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    decl: DeclId,
    expected: Option<TypeRef>,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    let range = UnitElab::to_range(span);
    let kind = elab
        .pt
        .fcu
        .decls
        .meta(decl)
        .map_or(DeclKind::Function, |m| m.kind);
    match kind {
        DeclKind::Const => {
            let cv = elab.pt.ensure_const_val(decl, exec)?;
            let mut ty = TypeRef::from_closed(cv.ty);
            if !elab.modal.contains(UnitModalFlags::IN_COMPTIME) {
                if cv.ty == TermId::INTEGER {
                    if let Some(exp) = expected {
                        if matches!(
                            elab.pool().view(exp.core),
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
                                    | Primitive::Usize
                            )
                        ) {
                            ty = exp;
                        } else {
                            ty = TypeRef::from_closed(TermId::I32);
                        }
                    } else {
                        ty = TypeRef::from_closed(TermId::I32);
                    }
                } else if cv.ty == TermId::FLOAT {
                    if let Some(exp) = expected {
                        if matches!(
                            elab.pool().view(exp.core),
                            TermData::Primitive(
                                Primitive::F16 | Primitive::Bf16 | Primitive::F32 | Primitive::F64
                            )
                        ) {
                            ty = exp;
                        } else {
                            ty = TypeRef::from_closed(TermId::F64);
                        }
                    } else {
                        ty = TypeRef::from_closed(TermId::F64);
                    }
                }
            }
            let e = elab
                .body
                .emit_comptime_value(TypeRef::from_closed(cv.val), ty, range);
            if let Some(exp) = expected {
                unify_expected(elab, ty, exp, span)?;
            }
            Ok((e, ty))
        }
        DeclKind::Static => {
            let st = *elab.pt.ensure_static_decl(decl, exec)?;
            let ptr_ty = TypeRef::from_closed(
                elab.pool()
                    .intern_term(elab.tid(), &TermKey::Pointer(st.ty)),
            );
            let addr_e = elab.body.emit_static_address(decl, ptr_ty, range);
            let val_ty = TypeRef::from_closed(st.ty);
            let e = elab.body.emit_read_ptr(addr_e, val_ty, range);
            Ok((e, val_ty))
        }
        DeclKind::Struct | DeclKind::Enum | DeclKind::Newtype | DeclKind::TypeAlias => {
            let ty_term = crate::sigs::resolve_decl_as_type(exec, elab.pt, decl, &[])?;
            let ty = TypeRef::from_closed(TermId::TYPE);
            let e = elab
                .body
                .emit_type_value(TypeRef::from_closed(ty_term), ty, range);
            Ok((e, ty))
        }
        _ => {
            let mut sig = elab.pt.ensure_decl_sig(decl, exec)?.sig;
            if let Some(m) = elab.pt.fcu.decls.meta(decl)
                && !matches!(elab.pool().view(sig), TermData::AbiFunction { .. })
            {
                let abi_opt = if m.flags.contains(DeclFlags::STDCALL_ABI) {
                    Some(semantic_pool::AbiKind::Stdcall)
                } else if m.flags.contains(DeclFlags::WIN64_ABI) {
                    Some(semantic_pool::AbiKind::Win64)
                } else if m.flags.contains(DeclFlags::SYSV64_ABI) {
                    Some(semantic_pool::AbiKind::Sysv64)
                } else if m.flags.contains(DeclFlags::SYSTEM_ABI) {
                    Some(semantic_pool::AbiKind::System)
                } else if m.flags.contains(DeclFlags::C_ABI) {
                    Some(semantic_pool::AbiKind::C)
                } else {
                    None
                };
                if let Some(abi) = abi_opt {
                    sig = elab.pool().intern_term(
                        elab.tid(),
                        &TermKey::AbiFunction {
                            abi,
                            variadic: m.flags.contains(DeclFlags::C_VARIADIC),
                            inner: sig,
                        },
                    );
                }
            }
            let ty = TypeRef::from_closed(sig);
            let e = elab.body.emit_function(decl, ty, range);
            Ok((e, ty))
        }
    }
}

fn elaborate_assign_target(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    lhs_id: OwnedExprId,
    rhs_e: ExprId,
    rhs_ty: TypeRef,
    range: SourceRange,
) -> ElabResult<(ExprId, TypeRef)> {
    let void_ty = TypeRef::from_closed(TermId::VOID);
    let lhs_span = file.expr(lhs_id).span;
    match &file.expr(lhs_id).kind {
        OwnedExprKind::ResolvedLocal(name, hid) | OwnedExprKind::ResolvedFnParam(name, hid) => {
            if let Some(local) = elab.locals.lookup_hir(*hid).or_else(|| {
                let s = elab.intern_sym(name);
                elab.locals.lookup_name(s)
            }) {
                check_local_mutable(elab, local, name, lhs_span)?;
                elab.mark_local_written(local);
                if elab.in_symbolic_inline_fallback {
                    elab.locals.extra_mut(local).code_handle = None;
                } else if let Some(h) = resolve_expr_code_handle(elab, rhs_e) {
                    elab.locals.extra_mut(local).code_handle = Some(h);
                }
                if elab.in_comptime_block && !elab.control.iter().any(|c| c.is_loop) {
                    if let Some(cv) = extract_simple_const_term(elab, rhs_e) {
                        elab.locals.extra_mut(local).comptime_const_val = Some(cv);
                    }
                }
                let e = elab.body.emit_assign(local, &[], rhs_e, void_ty, range);
                return Ok((e, void_ty));
            }
        }
        OwnedExprKind::SelfValue => {
            let sym = elab.intern_sym("self");
            if let Some(local) = elab.locals.lookup_name(sym) {
                check_local_mutable(elab, local, "self", lhs_span)?;
                elab.mark_local_written(local);
                let e = elab.body.emit_assign(local, &[], rhs_e, void_ty, range);
                return Ok((e, void_ty));
            }
        }
        OwnedExprKind::UnresolvedIdent(name) => {
            let sym = elab.intern_sym(name);
            if let Some(local) = elab.locals.lookup_name(sym) {
                check_local_mutable(elab, local, name, lhs_span)?;
                elab.mark_local_written(local);
                if elab.in_symbolic_inline_fallback {
                    elab.locals.extra_mut(local).code_handle = None;
                } else if let Some(h) = resolve_expr_code_handle(elab, rhs_e) {
                    elab.locals.extra_mut(local).code_handle = Some(h);
                }
                if elab.in_comptime_block && !elab.control.iter().any(|c| c.is_loop) {
                    if let Some(cv) = extract_simple_const_term(elab, rhs_e) {
                        elab.locals.extra_mut(local).comptime_const_val = Some(cv);
                    }
                }
                let e = elab.body.emit_assign(local, &[], rhs_e, void_ty, range);
                return Ok((e, void_ty));
            }
            if let Some(decl) = lookup_module_or_prelude_export(elab.pt, elab.module, elab.pkg, sym)
            {
                if elab
                    .pt
                    .fcu
                    .decls
                    .meta(decl)
                    .is_some_and(|m| m.kind == DeclKind::Static)
                {
                    let st = *elab.pt.ensure_static_decl(decl, exec)?;
                    let ptr_ty = TypeRef::from_closed(
                        elab.pool()
                            .intern_term(elab.tid(), &TermKey::Pointer(st.ty)),
                    );
                    let addr_e = elab.body.emit_static_address(decl, ptr_ty, range);
                    let (coerced_rhs, _) = coerce_to_expected_wrapper(
                        elab,
                        rhs_e,
                        rhs_ty,
                        Some(TypeRef::from_closed(st.ty)),
                        range,
                    );
                    let e = elab
                        .body
                        .emit_write_ptr(addr_e, coerced_rhs, void_ty, range);
                    return Ok((e, void_ty));
                }
            }
        }
        OwnedExprKind::ResolvedDef { def_id, .. } => {
            if let Some(decl) = file.resolve_def(def_id.0, def_id.1) {
                if elab
                    .pt
                    .fcu
                    .decls
                    .meta(decl)
                    .is_some_and(|m| m.kind == DeclKind::Static)
                {
                    let st = *elab.pt.ensure_static_decl(decl, exec)?;
                    let ptr_ty = TypeRef::from_closed(
                        elab.pool()
                            .intern_term(elab.tid(), &TermKey::Pointer(st.ty)),
                    );
                    let addr_e = elab.body.emit_static_address(decl, ptr_ty, range);
                    let (coerced_rhs, _) = coerce_to_expected_wrapper(
                        elab,
                        rhs_e,
                        rhs_ty,
                        Some(TypeRef::from_closed(st.ty)),
                        range,
                    );
                    let e = elab
                        .body
                        .emit_write_ptr(addr_e, coerced_rhs, void_ty, range);
                    return Ok((e, void_ty));
                }
            }
        }
        OwnedExprKind::MultiDeref(ptr_expr) => {
            if elab.modal.contains(UnitModalFlags::IN_COMPTIME) {
                let diag = elab.emit_error(
                    file.expr(lhs_id).span,
                    Some(2210),
                    "pointer operations cannot execute at comptime",
                );
                return Err(ElabError::Failed(diag));
            }
            let (mut cur_e, mut cur_ty) = elaborate_expr(exec, elab, file, *ptr_expr, None)?;
            loop {
                match elab.pool().view(cur_ty.core) {
                    TermData::Pointer(inner) => match elab.pool().view(inner) {
                        TermData::Pointer(_) => {
                            let next_ty = TypeRef::new(inner, cur_ty.env);
                            cur_e = elab.body.emit_read_ptr(cur_e, next_ty, range);
                            cur_ty = next_ty;
                        }
                        _ => break,
                    },
                    _ => break,
                }
            }
            let elem_ty = match elab.pool().view(cur_ty.core) {
                TermData::Pointer(inner) => Some(TypeRef::new(inner, cur_ty.env)),
                _ => None,
            };
            let (coerced_rhs, _) = coerce_to_expected_wrapper(elab, rhs_e, rhs_ty, elem_ty, range);
            let e = elab.body.emit_write_ptr(cur_e, coerced_rhs, void_ty, range);
            return Ok((e, void_ty));
        }
        OwnedExprKind::Deref(ptr_expr) => {
            if elab.modal.contains(UnitModalFlags::IN_COMPTIME) {
                let diag = elab.emit_error(
                    file.expr(lhs_id).span,
                    Some(2210),
                    "pointer operations cannot execute at comptime",
                );
                return Err(ElabError::Failed(diag));
            }
            let (ptr_e, ptr_ty) = if let OwnedExprKind::Projection(base_id, field_name) =
                &file.expr(*ptr_expr).kind
            {
                elaborate_projection_inner(
                    exec,
                    elab,
                    file,
                    *base_id,
                    field_name,
                    None,
                    true,
                    file.expr(*ptr_expr).span,
                )?
            } else {
                elaborate_expr(exec, elab, file, *ptr_expr, None)?
            };
            let pointee = match elab.pool().view(ptr_ty.core) {
                TermData::Pointer(inner) => Some(TypeRef::new(inner, ptr_ty.env)),
                _ => None,
            };
            let (coerced_rhs, _) = coerce_to_expected_wrapper(elab, rhs_e, rhs_ty, pointee, range);
            let e = elab.body.emit_write_ptr(ptr_e, coerced_rhs, void_ty, range);
            return Ok((e, void_ty));
        }
        OwnedExprKind::Path { segments, res }
            if segments.len() == 1 && segments[0].args.is_empty() =>
        {
            let sym = elab.intern_sym(&segments[0].name);
            if let Some(local) = elab.locals.lookup_name(sym) {
                check_local_mutable(elab, local, &segments[0].name, lhs_span)?;
                elab.mark_local_written(local);
                let e = elab.body.emit_assign(local, &[], rhs_e, void_ty, range);
                return Ok((e, void_ty));
            }
            let static_decl = res
                .and_then(|(p, i)| file.resolve_def(p, i))
                .or_else(|| lookup_module_or_prelude_export(elab.pt, elab.module, elab.pkg, sym));
            if let Some(decl) = static_decl {
                if elab
                    .pt
                    .fcu
                    .decls
                    .meta(decl)
                    .is_some_and(|m| m.kind == DeclKind::Static)
                {
                    let st = *elab.pt.ensure_static_decl(decl, exec)?;
                    let ptr_ty = TypeRef::from_closed(
                        elab.pool()
                            .intern_term(elab.tid(), &TermKey::Pointer(st.ty)),
                    );
                    let addr_e = elab.body.emit_static_address(decl, ptr_ty, range);
                    let (coerced_rhs, _) = coerce_to_expected_wrapper(
                        elab,
                        rhs_e,
                        rhs_ty,
                        Some(TypeRef::from_closed(st.ty)),
                        range,
                    );
                    let e = elab
                        .body
                        .emit_write_ptr(addr_e, coerced_rhs, void_ty, range);
                    return Ok((e, void_ty));
                }
            }
        }
        OwnedExprKind::Projection(base_id, field_name) => {
            let (base_e, base_ty) = elaborate_expr(exec, elab, file, *base_id, None)?;
            let field_sym = elab.intern_sym(field_name);
            let (is_ptr, inner_core) = match elab.pool().view(base_ty.core) {
                TermData::Pointer(inner) => (true, inner),
                _ => (false, base_ty.core),
            };
            if let TermData::Nominal { decl, args } = elab.pool().view(inner_core) {
                let arg_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
                if let Ok(hdr) = elab.pt.ensure_nominal_header(decl, exec).copied() {
                    let fields = decode_nominal_fields(elab.pool(), hdr.fields);
                    if let Some((idx, fdesc)) =
                        fields.iter().enumerate().find(|(_, f)| f.name == field_sym)
                    {
                        let field_core = if arg_vec.is_empty() {
                            fdesc.ty
                        } else {
                            semantic_pool::subst_term(
                                elab.pool(),
                                elab.tid(),
                                fdesc.ty,
                                0,
                                &arg_vec,
                            )
                        };
                        let field_tr = TypeRef::new(field_core, base_ty.env);
                        let (coerced_rhs, _) =
                            coerce_to_expected_wrapper(elab, rhs_e, rhs_ty, Some(field_tr), range);
                        if is_ptr {
                            let ptr_fty = TypeRef::new(
                                elab.pool()
                                    .intern_term(elab.tid(), &TermKey::Pointer(field_core)),
                                base_ty.env,
                            );
                            let fptr = elab.body.emit_ptr_field(
                                base_e,
                                OptDeclId::some(decl),
                                idx as u32,
                                ptr_fty,
                                range,
                            );
                            let e = elab.body.emit_write_ptr(fptr, coerced_rhs, void_ty, range);
                            return Ok((e, void_ty));
                        } else if let Some(root_local) =
                            lookup_local_from_expr(elab, file, *base_id)
                        {
                            elab.mark_local_written(root_local);
                            let pf = body_ir::PlaceField {
                                owner: body_ir::FieldOwner::Nominal(decl),
                                index: idx as u32,
                            };
                            let e = elab.body.emit_assign(
                                root_local,
                                &[pf],
                                coerced_rhs,
                                void_ty,
                                range,
                            );
                            return Ok((e, void_ty));
                        }
                    }
                }
            }
        }
        _ => {}
    }
    Ok((elab.body.emit_unit(void_ty, range), void_ty))
}

fn is_in_unsafe_or_exempt(elab: &UnitElab<'_, '_, '_>) -> bool {
    elab.modal.contains(UnitModalFlags::IN_UNSAFE)
        || elab.body.header.safety() == Some(SafetyLevel::Unsafe)
        || elab.modal.contains(UnitModalFlags::IN_SPEC)
        || elab.body.header.safety() == Some(SafetyLevel::Spec)
        || elab.modal.contains(UnitModalFlags::IN_COMPTIME)
        || matches!(
            elab.body.header.phase(),
            Some(body_ir::FunctionPhase::Comptime | body_ir::FunctionPhase::NormalForm)
        )
        || elab.undo.in_speculative_probe()
}

fn check_local_mutable(
    elab: &mut UnitElab<'_, '_, '_>,
    local: LocalIdx,
    name: &str,
    span: SourceSpan,
) -> ElabResult<()> {
    if elab.undo.in_speculative_probe() {
        return Ok(());
    }
    let flags = elab.locals.slots[local.index()].flags;
    if !flags.contains(LocalSlotFlags::IMMUTABLE) {
        return Ok(());
    }
    // Comptime method `self` uses value-reference semantics and may be reassigned in place.
    let in_comptime_ctx = elab.modal.contains(UnitModalFlags::IN_COMPTIME)
        || matches!(
            elab.body.header.phase(),
            Some(body_ir::FunctionPhase::Comptime | body_ir::FunctionPhase::NormalForm)
        );
    if in_comptime_ctx && name == "self" {
        return Ok(());
    }
    let diag = elab.emit_error(
        span,
        Some(2261),
        format!(
            "cannot assign to immutable binding `{name}` (declare it with `var` to allow reassignment)"
        ),
    );
    Err(ElabError::Failed(diag))
}

fn enforce_instantiated_capabilities(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    capabilities: fcu::ExtraSlice,
    frozen_core_inputs: &[TermId],
    span: SourceSpan,
) -> ElabResult<()> {
    let copy_trait = elab.pt.fcu.protocols.copy_trait;
    let clone_trait = elab.pt.fcu.protocols.clone_trait;
    let once_trait = elab.pt.fcu.protocols.once_trait;
    let linear_trait = elab.pt.fcu.protocols.linear_trait;
    let phase = if elab.modal.contains(UnitModalFlags::IN_COMPTIME)
        || matches!(
            elab.body.header.phase(),
            Some(body_ir::FunctionPhase::Comptime | body_ir::FunctionPhase::NormalForm)
        ) {
        QueryPhase::Comptime
    } else {
        QueryPhase::Runtime
    };
    let lex_caps = build_lexical_capability_env(exec, elab, phase);
    let caps = fcu_tyres::decode_clauses(elab.pool(), capabilities);
    let subst = |elab: &mut UnitElab<'_, '_, '_>, t: TermId| -> TermId {
        if frozen_core_inputs.is_empty() {
            t
        } else {
            subst_term(elab.pool(), elab.tid(), t, 0, frozen_core_inputs)
        }
    };
    let is_checkable_subj = |pool: &semantic_pool::SemanticPool, t: TermId| -> bool {
        is_closed_concrete_term(pool, t)
            && matches!(
                pool.view(t),
                TermData::Nominal { .. }
                    | TermData::NormalForm { .. }
                    | TermData::Primitive(_)
                    | TermData::Pointer(_)
                    | TermData::Optional(_)
                    | TermData::Tuple(_)
            )
    };
    let check_trait_sat = |exec: &FcuElabExecutor,
                           elab: &mut UnitElab<'_, '_, '_>,
                           inst_subj: TermId,
                           trait_id: DeclId,
                           inst_args: &SmallVec<[TermId; 4]>|
     -> bool {
        let qctx = ImplQueryContext::new(&elab.local_impl_overlay, &elab.mounted_named_impls);
        let mut world = FcuPtcWorld::new(elab.pt.fcu);
        let mut ptc_adapter = FcuPtcAdapter::new(&elab.ptc, &mut world, elab.tid());
        let mut budget = TyBudget::default();
        let goal = fcu_tyres::TraitGoal::new(
            TypeRef::from_closed(inst_subj),
            trait_id,
            inst_args.clone(),
            phase,
        );
        let outcome = fcu_tyres::discharge_trait_goal(
            elab.pt,
            Some(exec),
            &qctx,
            &lex_caps,
            &goal,
            &mut ptc_adapter,
            &mut budget,
        );
        !matches!(outcome, fcu_tyres::CapabilityOutcome::Unsatisfied)
            || (phase == QueryPhase::Comptime && {
                let mut world2 = FcuPtcWorld::new(elab.pt.fcu);
                let mut ptc_adapter2 = FcuPtcAdapter::new(&elab.ptc, &mut world2, elab.tid());
                let mut budget2 = TyBudget::default();
                let rt_goal = fcu_tyres::TraitGoal::new(
                    TypeRef::from_closed(inst_subj),
                    trait_id,
                    inst_args.clone(),
                    QueryPhase::Runtime,
                );
                !matches!(
                    fcu_tyres::discharge_trait_goal(
                        elab.pt,
                        Some(exec),
                        &qctx,
                        &lex_caps,
                        &rt_goal,
                        &mut ptc_adapter2,
                        &mut budget2,
                    ),
                    fcu_tyres::CapabilityOutcome::Unsatisfied
                )
            })
    };

    for cap in caps {
        match cap {
            fcu_tyres::ClauseItem::TraitBound {
                subject,
                trait_id,
                trait_args,
            } => {
                let inst_subj = subst(elab, subject);
                if once_trait == Some(trait_id)
                    || clone_trait == Some(trait_id)
                    || copy_trait == Some(trait_id)
                {
                    if crate::sigs::is_type_linear(elab.pt.fcu, inst_subj, 0) {
                        let subj_str = elab.format_term(inst_subj);
                        let req_name = if copy_trait == Some(trait_id) {
                            "Copy"
                        } else if clone_trait == Some(trait_id) {
                            "Clone"
                        } else {
                            "Once"
                        };
                        let diag = elab.emit_error(
                            span,
                            Some(2237),
                            format!(
                                "trait bound not satisfied: `{subj_str}` is `Linear` and does not satisfy affine `{req_name}`"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
                if linear_trait == Some(trait_id) {
                    if is_checkable_subj(elab.pool(), inst_subj)
                        && !crate::sigs::is_type_linear(elab.pt.fcu, inst_subj, 0)
                    {
                        let subj_str = elab.format_term(inst_subj);
                        let diag = elab.emit_error(
                            span,
                            Some(2237),
                            format!(
                                "trait bound not satisfied: `{subj_str}` does not implement `Linear`"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                    continue;
                }
                if copy_trait == Some(trait_id) {
                    if is_type_provably_non_copy(exec, elab, inst_subj) {
                        let subj_str = elab.format_term(inst_subj);
                        let diag = elab.emit_error(
                            span,
                            Some(2237),
                            format!(
                                "trait bound not satisfied: `{subj_str}` does not implement `Copy`"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                    continue;
                }
                let inst_args: SmallVec<[TermId; 4]> =
                    trait_args.iter().map(|&a| subst(elab, a)).collect();
                let args_closed = inst_args.iter().all(|&a| {
                    a != TermId::ANY_TYPE
                        && !crate::sigs::term_contains_any_marker(elab.pool(), a, 0)
                        && !term_contains_symbolic_binder(elab.pool(), a, 0)
                });
                if is_checkable_subj(elab.pool(), inst_subj) && args_closed {
                    if !check_trait_sat(exec, elab, inst_subj, trait_id, &inst_args) {
                        let subj_str = elab.format_term(inst_subj);
                        let trait_name = elab
                            .pt
                            .fcu
                            .decls
                            .meta(trait_id)
                            .map(|m| elab.pool().sym_str(m.name).to_string())
                            .unwrap_or_else(|| format!("trait#{}", trait_id.0));
                        let diag = elab.emit_error(
                            span,
                            Some(2237),
                            format!(
                                "trait bound not satisfied: `{subj_str}` does not implement `{trait_name}`"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
            }
            fcu_tyres::ClauseItem::NotTraitBound {
                subject,
                trait_id,
                trait_args,
            } => {
                let inst_subj = subst(elab, subject);
                let inst_args: SmallVec<[TermId; 4]> =
                    trait_args.iter().map(|&a| subst(elab, a)).collect();
                let args_closed = inst_args.iter().all(|&a| {
                    a != TermId::ANY_TYPE
                        && !crate::sigs::term_contains_any_marker(elab.pool(), a, 0)
                        && !term_contains_symbolic_binder(elab.pool(), a, 0)
                });
                if is_checkable_subj(elab.pool(), inst_subj) && args_closed {
                    if check_trait_sat(exec, elab, inst_subj, trait_id, &inst_args) {
                        let subj_str = elab.format_term(inst_subj);
                        let trait_name = elab
                            .pt
                            .fcu
                            .decls
                            .meta(trait_id)
                            .map(|m| elab.pool().sym_str(m.name).to_string())
                            .unwrap_or_else(|| format!("trait#{}", trait_id.0));
                        let diag = elab.emit_error(
                            span,
                            Some(2237),
                            format!(
                                "negated trait bound violated: `{subj_str}` implements `{trait_name}`"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
            }
            fcu_tyres::ClauseItem::TypeEq { left, right } => {
                let sl = subst(elab, left);
                let sr = subst(elab, right);
                let nl = crate::sigs::normalize_assoc_field_type(exec, elab.pt, sl);
                let l = crate::sigs::normalize_error_result_rec(exec, elab.pt, nl, 0);
                let nr = crate::sigs::normalize_assoc_field_type(exec, elab.pt, sr);
                let r = crate::sigs::normalize_error_result_rec(exec, elab.pt, nr, 0);
                if is_closed_concrete_term(elab.pool(), l)
                    && is_closed_concrete_term(elab.pool(), r)
                    && l != r
                {
                    let ls = elab.format_term(l);
                    let rs = elab.format_term(r);
                    let diag = elab.emit_error(
                        span,
                        Some(2237),
                        format!("requires clause violated: `{ls} == {rs}` is false"),
                    );
                    return Err(ElabError::Failed(diag));
                }
            }
            fcu_tyres::ClauseItem::TypeNeq { left, right } => {
                let sl = subst(elab, left);
                let sr = subst(elab, right);
                let nl = crate::sigs::normalize_assoc_field_type(exec, elab.pt, sl);
                let l = crate::sigs::normalize_error_result_rec(exec, elab.pt, nl, 0);
                let nr = crate::sigs::normalize_assoc_field_type(exec, elab.pt, sr);
                let r = crate::sigs::normalize_error_result_rec(exec, elab.pt, nr, 0);
                if is_closed_concrete_term(elab.pool(), l)
                    && is_closed_concrete_term(elab.pool(), r)
                    && l == r
                {
                    let ls = elab.format_term(l);
                    let diag = elab.emit_error(
                        span,
                        Some(2237),
                        format!("requires clause violated: `{ls} != {ls}` is false"),
                    );
                    return Err(ElabError::Failed(diag));
                }
            }
            fcu_tyres::ClauseItem::ComptimePred { expr, expected } => {
                let se = subst(elab, expr);
                let ne = crate::sigs::normalize_assoc_field_type(exec, elab.pt, se);
                let evaled = crate::sigs::normalize_error_result_rec(exec, elab.pt, ne, 0);
                if let TermData::ValBool(actual) = elab.pool().view(evaled)
                    && actual != expected
                {
                    let diag = elab.emit_error(
                        span,
                        Some(2237),
                        format!(
                            "requires clause violated: comptime predicate evaluated to `{actual}` (expected `{expected}`)"
                        ),
                    );
                    return Err(ElabError::Failed(diag));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn is_valid_as_cast(fcu: &fcu::Fcu, src: TermId, dst: TermId) -> bool {
    let pool = &fcu.pool;
    if src == dst {
        return true;
    }
    let is_flex = |t: TermId| {
        t == TermId::ANY_TYPE
            || t == TermId::NEVER
            || matches!(
                pool.view(t),
                TermData::Bound { .. }
                    | TermData::Rigid { .. }
                    | TermData::NormalForm { .. }
                    | TermData::AssociatedType { .. }
                    | TermData::FieldType { .. }
                    | TermData::ComptimeCall { .. }
                    | TermData::Lift(_)
                    | TermData::Primitive(Primitive::Integer | Primitive::Float | Primitive::Type)
            )
    };
    if is_flex(src) || is_flex(dst) {
        return true;
    }
    let is_int = |t: TermId| is_integer_type(pool, t);
    let is_num = |t: TermId| is_integer_type(pool, t) || is_float_type(pool, t);
    let is_bv = |t: TermId| matches!(pool.view(t), TermData::Primitive(Primitive::BitVec(_)));
    let is_ptr = |t: TermId| matches!(pool.view(t), TermData::Pointer(_));
    let is_enum = |t: TermId| {
        matches!(
            pool.view(t),
            TermData::Nominal { decl, .. }
                if fcu.decls.meta(decl).is_some_and(|m| m.kind == DeclKind::Enum)
        )
    };
    let is_newtype = |t: TermId| {
        matches!(
            pool.view(t),
            TermData::Nominal { decl, .. }
                if fcu.decls.meta(decl).is_some_and(|m| m.kind == DeclKind::Newtype)
        )
    };
    let is_trait_or_impl = |t: TermId| {
        matches!(
            pool.view(t),
            TermData::Nominal { decl, .. }
                if fcu
                    .decls
                    .meta(decl)
                    .is_some_and(|m| matches!(m.kind, DeclKind::Trait | DeclKind::Impl))
        )
    };
    if is_trait_or_impl(dst) {
        return true;
    }
    if is_num(src) && is_num(dst) {
        return true;
    }
    if src == TermId::BOOL && is_int(dst) {
        return true;
    }
    if (src == TermId::CHAR && is_int(dst)) || (is_int(src) && dst == TermId::CHAR) {
        return true;
    }
    if (is_bv(src) && (is_num(dst) || is_bv(dst))) || ((is_num(src) || is_bv(src)) && is_bv(dst)) {
        return true;
    }
    if (is_ptr(src) && (is_ptr(dst) || is_int(dst))) || (is_int(src) && is_ptr(dst)) {
        return true;
    }
    let fixed_width_of = |t: TermId| -> Option<u32> {
        match pool.view(t) {
            TermData::Primitive(Primitive::I8 | Primitive::U8) => Some(8),
            TermData::Primitive(Primitive::I16 | Primitive::U16) => Some(16),
            TermData::Primitive(Primitive::I32 | Primitive::U32) => Some(32),
            TermData::Primitive(Primitive::I64 | Primitive::U64) => Some(64),
            TermData::Primitive(Primitive::I128 | Primitive::U128) => Some(128),
            TermData::Primitive(Primitive::BitVec(w)) => Some(w as u32),
            _ => None,
        }
    };
    if let TermData::Nominal { decl, .. } = pool.view(dst)
        && let Some(pe) = fcu.pattern_enums.read().get(&decl)
    {
        return (is_int(src) || is_bv(src))
            && pe.is_exhaustive()
            && fixed_width_of(src).is_none_or(|w| w == pe.bit_width);
    }
    if let TermData::Nominal { decl, .. } = pool.view(src)
        && fcu.pattern_enums.read().contains_key(&decl)
    {
        return is_int(dst) || is_bv(dst);
    }
    if (is_enum(src) && (is_int(dst) || is_bv(dst)))
        || ((is_int(src) || is_bv(src)) && is_enum(dst))
    {
        return true;
    }
    if is_newtype(src) || is_newtype(dst) {
        return true;
    }
    if let (TermData::Optional(s), TermData::Optional(d)) = (pool.view(src), pool.view(dst)) {
        return is_valid_as_cast(fcu, s, d);
    }
    false
}

fn is_non_exhaustive_pattern_enum(fcu: &fcu::Fcu, ty: TermId) -> bool {
    if let TermData::Nominal { decl, .. } = fcu.pool.view(ty)
        && let Some(pe) = fcu.pattern_enums.read().get(&decl)
    {
        return !pe.is_exhaustive();
    }
    false
}

fn check_binary_op_types(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    op: OwnedBinOp,
    l_ty: TypeRef,
    r_ty: TypeRef,
    span: SourceSpan,
) -> ElabResult<()> {
    if elab.undo.in_speculative_probe() {
        return Ok(());
    }
    let is_unresolved = |pool: &semantic_pool::SemanticPool, t: TermId| -> bool {
        t == TermId::ANY_TYPE
            || t == TermId::NEVER
            || matches!(
                pool.view(t),
                TermData::Rigid { .. }
                    | TermData::Bound { .. }
                    | TermData::NormalForm { .. }
                    | TermData::AssociatedType { .. }
                    | TermData::FieldType { .. }
                    | TermData::Lift(_)
                    | TermData::Primitive(
                        Primitive::Integer | Primitive::Float | Primitive::Object
                    )
            )
    };
    let is_always_non_numeric =
        |pool: &semantic_pool::SemanticPool, t: TermId, allow_char: bool| -> bool {
            match pool.view(t) {
                TermData::Pointer(_)
                | TermData::Optional(_)
                | TermData::ErrorResult { .. }
                | TermData::DeferredErrorResult { .. }
                | TermData::Tuple(_)
                | TermData::Record(_)
                | TermData::Function { .. }
                | TermData::PureFunction(_)
                | TermData::UnsafeFunction(_)
                | TermData::Closure { .. }
                | TermData::ContextualClosure { .. } => true,
                TermData::Primitive(p) => {
                    matches!(
                        p,
                        Primitive::Bool
                            | Primitive::Str
                            | Primitive::Void
                            | Primitive::Unit
                            | Primitive::Type
                            | Primitive::MemoryEffect
                            | Primitive::MemoryView
                    ) || (!allow_char && matches!(p, Primitive::Char))
                }
                _ => false,
            }
        };
    let nominal_has_op_impl =
        |elab: &mut UnitElab<'_, '_, '_>, ty: TermId, method_name: &str| -> bool {
            if !matches!(elab.pool().view(ty), TermData::Nominal { .. }) {
                return true;
            }
            let sym = elab.intern_sym(method_name);
            let ty_inf = elab.inf.frozen(TypeRef::from_closed(ty));
            !resolve_inherent_members(elab.pt, &elab.inf, ty_inf, sym).is_empty()
                || find_trait_method_for_receiver(exec, elab, ty_inf, sym).is_some()
        };
    let op_str = match op {
        OwnedBinOp::Add => "+",
        OwnedBinOp::Sub => "-",
        OwnedBinOp::Mul => "*",
        OwnedBinOp::Div => "/",
        OwnedBinOp::Rem => "%",
        OwnedBinOp::WrappingAdd => "+%",
        OwnedBinOp::WrappingSub => "-%",
        OwnedBinOp::WrappingMul => "*%",
        OwnedBinOp::WrappingDiv => "/%",
        OwnedBinOp::Lt => "<",
        OwnedBinOp::Le => "<=",
        OwnedBinOp::Gt => ">",
        OwnedBinOp::Ge => ">=",
        OwnedBinOp::Eq => "==",
        OwnedBinOp::Ne => "!=",
        OwnedBinOp::And => "and",
        OwnedBinOp::Or => "or",
        OwnedBinOp::Implies => "implies",
        OwnedBinOp::Concat => "++",
    };
    match op {
        OwnedBinOp::WrappingAdd
        | OwnedBinOp::WrappingSub
        | OwnedBinOp::WrappingMul
        | OwnedBinOp::WrappingDiv => {
            let is_fixed_width_int = |t: TermId| -> bool {
                matches!(
                    elab.pool().view(t),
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
                            | Primitive::Usize
                    )
                )
            };
            let lhs_ok = is_unresolved(elab.pool(), l_ty.core) || is_fixed_width_int(l_ty.core);
            let rhs_ok = is_unresolved(elab.pool(), r_ty.core) || is_fixed_width_int(r_ty.core);
            if !lhs_ok || !rhs_ok {
                let l_str = elab.format_type_ref(l_ty);
                let r_str = elab.format_type_ref(r_ty);
                let diag = elab.emit_error(
                    span,
                    Some(2269),
                    format!(
                        "wrapping operator `{op_str}` requires a fixed-width integer type, cannot be applied to `{l_str}` and `{r_str}`"
                    ),
                );
                return Err(ElabError::Failed(diag));
            }
            if !is_unresolved(elab.pool(), l_ty.core) && !is_unresolved(elab.pool(), r_ty.core) {
                unify_expected(elab, r_ty, l_ty, span)?;
            }
        }
        OwnedBinOp::Add | OwnedBinOp::Sub | OwnedBinOp::Mul | OwnedBinOp::Div | OwnedBinOp::Rem => {
            let op_method = match op {
                OwnedBinOp::Add => "add",
                OwnedBinOp::Sub => "sub",
                OwnedBinOp::Mul => "mul",
                OwnedBinOp::Div => "div",
                OwnedBinOp::Rem => "rem",
                _ => unreachable!(),
            };
            let generic_param_lacks_arith = |elab: &mut UnitElab<'_, '_, '_>, ty: TermId| -> bool {
                if !matches!(
                    elab.pool().view(ty),
                    TermData::Rigid { .. } | TermData::Bound { .. }
                ) {
                    return false;
                }
                if elab.modal.contains(UnitModalFlags::IN_COMPTIME) {
                    return false;
                }
                // Allow if PTC refines `ty` to any concrete numeric type (`inline if T == u32`, etc.).
                let numeric_prims = [
                    TermId::I8,
                    TermId::I16,
                    TermId::I32,
                    TermId::I64,
                    TermId::I128,
                    TermId::ISIZE,
                    TermId::U8,
                    TermId::U16,
                    TermId::U32,
                    TermId::U64,
                    TermId::U128,
                    TermId::USIZE,
                    TermId::F32,
                    TermId::F64,
                ];
                if numeric_prims.iter().any(|&np| {
                    use fcu_tyres::PtcOracle;
                    let mut world = FcuPtcWorld::new(elab.pt.fcu);
                    let mut adapter = FcuPtcAdapter::new(&elab.ptc, &mut world, elab.tid());
                    let mut budget = TyBudget::default();
                    adapter.prove_type_eq(
                        TypeRef::from_closed(ty),
                        TypeRef::from_closed(np),
                        &mut budget,
                    ) == fcu_tyres::PtcDecision::Valid
                }) {
                    return false;
                }
                // Allow if any lexical trait capability on `ty` declares `op_method` or is a numeric trait.
                let op_sym = elab.intern_sym(op_method);
                let expanded = elab.capabilities.expand_super_traits(elab.pt);
                let has_cap = expanded.iter().any(|(_, goal, _)| {
                    goal.subject.core == ty
                        && (find_member_in_trait_hierarchy(exec, elab.pt, goal.trait_id, op_sym, 0)
                            .is_some()
                            || elab.pt.fcu.decls.meta(goal.trait_id).is_some_and(|m| {
                                matches!(
                                    elab.pool().sym_str(m.name),
                                    "Add"
                                        | "Sub"
                                        | "Mul"
                                        | "Div"
                                        | "Rem"
                                        | "Numeric"
                                        | "Integer"
                                        | "Float"
                                        | "Signed"
                                        | "Unsigned"
                                        | "Int"
                                        | "Number"
                                )
                            }))
                });
                !has_cap
            };
            let lhs_bad = is_always_non_numeric(elab.pool(), l_ty.core, false)
                || !nominal_has_op_impl(elab, l_ty.core, op_method)
                || generic_param_lacks_arith(elab, l_ty.core);
            let rhs_bad = is_always_non_numeric(elab.pool(), r_ty.core, false)
                || (matches!(elab.pool().view(r_ty.core), TermData::Nominal { .. })
                    && !matches!(elab.pool().view(l_ty.core), TermData::Nominal { .. }));
            if lhs_bad || rhs_bad {
                let l_str = elab.format_type_ref(l_ty);
                let r_str = elab.format_type_ref(r_ty);
                let diag = elab.emit_error(
                    span,
                    Some(2269),
                    format!(
                        "binary operator `{op_str}` cannot be applied to `{l_str}` and `{r_str}`"
                    ),
                );
                return Err(ElabError::Failed(diag));
            }
            if !is_unresolved(elab.pool(), l_ty.core) && !is_unresolved(elab.pool(), r_ty.core) {
                unify_expected(elab, r_ty, l_ty, span)?;
            }
        }
        OwnedBinOp::Lt | OwnedBinOp::Le | OwnedBinOp::Gt | OwnedBinOp::Ge => {
            let lhs_bad = is_always_non_numeric(elab.pool(), l_ty.core, true)
                || !nominal_has_op_impl(elab, l_ty.core, "cmp");
            let rhs_bad = is_always_non_numeric(elab.pool(), r_ty.core, true)
                || (matches!(elab.pool().view(r_ty.core), TermData::Nominal { .. })
                    && !matches!(elab.pool().view(l_ty.core), TermData::Nominal { .. }));
            if lhs_bad || rhs_bad {
                let l_str = elab.format_type_ref(l_ty);
                let r_str = elab.format_type_ref(r_ty);
                let diag = elab.emit_error(
                    span,
                    Some(2269),
                    format!(
                        "comparison operator `{op_str}` cannot be applied to `{l_str}` and `{r_str}`"
                    ),
                );
                return Err(ElabError::Failed(diag));
            }
            if !is_unresolved(elab.pool(), l_ty.core) && !is_unresolved(elab.pool(), r_ty.core) {
                unify_expected(elab, r_ty, l_ty, span)?;
            }
        }
        OwnedBinOp::Eq | OwnedBinOp::Ne => {
            if !is_unresolved(elab.pool(), l_ty.core)
                && !is_unresolved(elab.pool(), r_ty.core)
                && l_ty.core != TermId::TYPE
                && r_ty.core != TermId::TYPE
            {
                unify_expected(elab, r_ty, l_ty, span)?;
                if let TermData::Nominal { decl, .. } = elab.pool().view(l_ty.core)
                    && elab
                        .pt
                        .fcu
                        .decls
                        .meta(decl)
                        .is_some_and(|m| m.kind == DeclKind::Struct)
                    && !nominal_has_op_impl(elab, l_ty.core, "eq")
                    && !nominal_has_op_impl(elab, l_ty.core, "comptime_eq")
                {
                    let ty_str = elab.format_type_ref(l_ty);
                    let diag = elab.emit_error(
                        span,
                        Some(2269),
                        format!(
                            "cannot compare `{ty_str}` with `{op_str}`: type does not implement `Eq`"
                        ),
                    );
                    return Err(ElabError::Failed(diag));
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn emit_binary_op(
    elab: &mut UnitElab<'_, '_, '_>,
    op: OwnedBinOp,
    lhs: ExprId,
    rhs: ExprId,
    ty: TypeRef,
    range: SourceRange,
) -> ExprId {
    if is_float_type(elab.pool(), elab.body.expr_ty(lhs).core) {
        let fop = match op {
            OwnedBinOp::Add => Some(FloatOp::Add),
            OwnedBinOp::Sub => Some(FloatOp::Subtract),
            OwnedBinOp::Mul => Some(FloatOp::Multiply),
            OwnedBinOp::Div => Some(FloatOp::Divide),
            OwnedBinOp::Rem => Some(FloatOp::Remainder),
            _ => None,
        };
        if let Some(fop) = fop {
            return elab.body.emit_float_binary(fop, lhs, rhs, ty, range);
        }
    }
    match op {
        OwnedBinOp::Add => elab
            .body
            .emit_int_binary(IntegerOp::Add, lhs, rhs, ty, range),
        OwnedBinOp::Sub => elab
            .body
            .emit_int_binary(IntegerOp::Subtract, lhs, rhs, ty, range),
        OwnedBinOp::Mul => elab
            .body
            .emit_int_binary(IntegerOp::Multiply, lhs, rhs, ty, range),
        OwnedBinOp::Div => elab
            .body
            .emit_int_binary(IntegerOp::DivideTrunc, lhs, rhs, ty, range),
        OwnedBinOp::Rem => {
            elab.body
                .emit_int_binary(IntegerOp::RemainderTrunc, lhs, rhs, ty, range)
        }
        OwnedBinOp::WrappingAdd => {
            elab.body
                .emit_int_binary(IntegerOp::WrappingAdd, lhs, rhs, ty, range)
        }
        OwnedBinOp::WrappingSub => {
            elab.body
                .emit_int_binary(IntegerOp::WrappingSubtract, lhs, rhs, ty, range)
        }
        OwnedBinOp::WrappingMul => {
            elab.body
                .emit_int_binary(IntegerOp::WrappingMultiply, lhs, rhs, ty, range)
        }
        OwnedBinOp::WrappingDiv => {
            elab.body
                .emit_int_binary(IntegerOp::WrappingDivideTrunc, lhs, rhs, ty, range)
        }
        OwnedBinOp::Eq => elab
            .body
            .emit_int_binary(IntegerOp::Equal, lhs, rhs, ty, range),
        OwnedBinOp::Ne => elab
            .body
            .emit_int_binary(IntegerOp::NotEqual, lhs, rhs, ty, range),
        OwnedBinOp::Lt => elab
            .body
            .emit_int_binary(IntegerOp::Less, lhs, rhs, ty, range),
        OwnedBinOp::Le => elab
            .body
            .emit_int_binary(IntegerOp::LessEqual, lhs, rhs, ty, range),
        OwnedBinOp::Gt => elab
            .body
            .emit_int_binary(IntegerOp::Greater, lhs, rhs, ty, range),
        OwnedBinOp::Ge => elab
            .body
            .emit_int_binary(IntegerOp::GreaterEqual, lhs, rhs, ty, range),
        OwnedBinOp::And => elab
            .body
            .emit_binary(body_ir::RawOp::AND, lhs, rhs, ty, range),
        OwnedBinOp::Or => elab
            .body
            .emit_binary(body_ir::RawOp::OR, lhs, rhs, ty, range),
        OwnedBinOp::Concat => {
            if matches!(
                elab.pool().view(ty.core),
                TermData::Primitive(Primitive::BitVec(_))
            ) {
                elab.body
                    .emit_binary(body_ir::RawOp::BIT_CONCAT, lhs, rhs, ty, range)
            } else {
                elab.body
                    .emit_binary(body_ir::RawOp::LIST_CONCAT, lhs, rhs, ty, range)
            }
        }
        OwnedBinOp::Implies => {
            let not_l = elab
                .body
                .emit_not(lhs, TypeRef::from_closed(TermId::BOOL), range);
            elab.body
                .emit_binary(body_ir::RawOp::OR, not_l, rhs, ty, range)
        }
    }
}

// ── Occurrence Typing, Comptime Condition Eval & Unification Helpers ────────

/// Try to statically evaluate a condition expression (e.g. `T == i32`, `true`,
/// `is_default_allocator(alloc)`, `build.target.is_arch(.x86_64)`, `T :- Display`,
/// or a `comptime` call) to a concrete `bool`.
fn try_eval_comptime_bool(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    cond_id: OwnedExprId,
) -> Option<bool> {
    if cond_id.is_none() {
        return None;
    }
    match &file.expr(cond_id).kind {
        OwnedExprKind::Lit(OwnedLit::Bool(b)) => Some(*b),
        OwnedExprKind::ResolvedLocal(name, hid) | OwnedExprKind::ResolvedFnParam(name, hid) => {
            let sym = elab.intern_sym(name);
            let loc = elab
                .locals
                .lookup_hir(*hid)
                .filter(|&l| {
                    elab.locals
                        .get(l)
                        .and_then(|s| s.name.get())
                        .is_none_or(|n| n == sym)
                })
                .or_else(|| elab.locals.lookup_name(sym))?;
            let ct = elab.locals.extra(loc)?.comptime_const_val?;
            match elab.pool().view(ct) {
                TermData::ValBool(b) => Some(b),
                _ => None,
            }
        }
        OwnedExprKind::Binary(
            op @ (OwnedBinOp::Lt | OwnedBinOp::Le | OwnedBinOp::Gt | OwnedBinOp::Ge),
            l,
            r,
        ) => {
            if let (Some(lv), Some(rv)) = (
                try_eval_comptime_u64(exec, elab, file, *l),
                try_eval_comptime_u64(exec, elab, file, *r),
            ) {
                return Some(match op {
                    OwnedBinOp::Lt => lv < rv,
                    OwnedBinOp::Le => lv <= rv,
                    OwnedBinOp::Gt => lv > rv,
                    OwnedBinOp::Ge => lv >= rv,
                    _ => unreachable!(),
                });
            }
            if let Some((ct_val, _)) =
                try_eval_const_local_init(exec, elab, file, cond_id, None, file.expr(cond_id).span)
            {
                if let TermData::ValBool(b) = elab.pool().view(ct_val) {
                    return Some(b);
                }
            }
            None
        }
        OwnedExprKind::Unary(OwnedUnOp::Not, inner) => {
            try_eval_comptime_bool(exec, elab, file, *inner).map(|b| !b)
        }
        OwnedExprKind::Binary(OwnedBinOp::And, l, r) => {
            let lb = try_eval_comptime_bool(exec, elab, file, *l)?;
            if !lb {
                return Some(false);
            }
            try_eval_comptime_bool(exec, elab, file, *r)
        }
        OwnedExprKind::Binary(OwnedBinOp::Or, l, r) => {
            let lb = try_eval_comptime_bool(exec, elab, file, *l)?;
            if lb {
                return Some(true);
            }
            try_eval_comptime_bool(exec, elab, file, *r)
        }
        OwnedExprKind::TraitBound(subj_expr, trait_expr) => {
            let scope = current_type_scope(elab);
            let subj_ty = eval_type_in_elab(exec, elab, file, *subj_expr, &scope)?;
            if !is_closed_concrete_term(elab.pool(), subj_ty)
                && !matches!(
                    elab.pool().view(subj_ty),
                    TermData::Pointer(_) | TermData::Optional(_) | TermData::Tuple(_)
                )
            {
                return None;
            }
            let trait_decl = resolve_expr_to_decl(elab.pt, file, *trait_expr)?;
            let subj_inf = elab.inf.frozen(TypeRef::from_closed(subj_ty));
            let phase = if elab.modal.contains(UnitModalFlags::IN_COMPTIME) {
                QueryPhase::Comptime
            } else {
                QueryPhase::Runtime
            };
            let qctx = ImplQueryContext::new(&elab.local_impl_overlay, &elab.mounted_named_impls);
            let caps = CapabilityEnv::new();
            let mut world = FcuPtcWorld::new(elab.pt.fcu);
            let mut ptc_adapter = FcuPtcAdapter::new(&elab.ptc, &mut world, elab.tid());
            let mut budget = TyBudget::default();
            match select_impl_driving(
                elab.pt,
                exec,
                &mut elab.inf,
                &qctx,
                &caps,
                trait_decl,
                subj_inf,
                &[],
                phase,
                &mut ptc_adapter,
                &mut budget,
            ) {
                ImplSelection::Selected(_) => Some(true),
                ImplSelection::NotFound => Some(false),
                _ => None,
            }
        }
        OwnedExprKind::Binary(OwnedBinOp::Eq | OwnedBinOp::Ne, l, r) => {
            let is_eq = matches!(
                file.expr(cond_id).kind,
                OwnedExprKind::Binary(OwnedBinOp::Eq, _, _)
            );
            // Try integer literal / layout size comparison first (e.g. `Type.size_of(T) == 0`).
            if let (Some(lv), Some(rv)) = (
                try_eval_comptime_u64(exec, elab, file, *l),
                try_eval_comptime_u64(exec, elab, file, *r),
            ) {
                return Some(if is_eq { lv == rv } else { lv != rv });
            }
            // Try concrete comptime value comparison for `const` locals & literals (`repr == .external`,
            // `variant_shape == .tuple`, `str == str`, `bool == bool`, etc.) BEFORE type-level PTC!
            if let (Some((lv, _)), Some((rv, _))) = (
                try_eval_const_local_init(exec, elab, file, *l, None, file.expr(*l).span),
                try_eval_const_local_init(exec, elab, file, *r, None, file.expr(*r).span),
            ) {
                let eq_opt = match (elab.pool().view(lv), elab.pool().view(rv)) {
                    (TermData::ValSymbol(a), TermData::ValSymbol(b))
                    | (TermData::ValString(a), TermData::ValString(b)) => {
                        Some(elab.pool().sym_str(a) == elab.pool().sym_str(b))
                    }
                    (TermData::ValBool(a), TermData::ValBool(b)) => Some(a == b),
                    (TermData::ValChar(a), TermData::ValChar(b)) => Some(a == b),
                    (TermData::ValInt(a), TermData::ValInt(b)) => Some(a == b),
                    _ => None,
                };
                if let Some(eq_val) = eq_opt {
                    return Some(if is_eq { eq_val } else { !eq_val });
                }
            }
            let scope = current_type_scope(elab);
            let lt = eval_type_in_elab(exec, elab, file, *l, &scope)?;
            let rt = eval_type_in_elab(exec, elab, file, *r, &scope)?;
            if lt == TermId::ANY_TYPE || rt == TermId::ANY_TYPE {
                return None;
            }
            let mut world = FcuPtcWorld::new(elab.pt.fcu);
            let out = elab.ptc.prove_type_eq(
                &mut world,
                TypeRef::from_closed(lt),
                TypeRef::from_closed(rt),
                PtcBudget::default(),
            );
            match out {
                QueryOutcome::Valid => Some(is_eq),
                QueryOutcome::Refuted => Some(!is_eq),
                _ => {
                    // Direct structural check on closed concrete types (never unfolds NormalForm!),
                    // plus distinctness between a custom runtime parameter `Hole(_, Runtime)` and
                    // a global runtime singleton `RuntimeGlobal(_)` (e.g. `Id<allocator> == Id<DefaultAllocator.default>`).
                    if lt == rt {
                        Some(is_eq)
                    } else if is_closed_concrete_term(elab.pool(), lt)
                        && is_closed_concrete_term(elab.pool(), rt)
                    {
                        Some(!is_eq)
                    } else if !elab.modal.contains(UnitModalFlags::IN_COMPTIME)
                        && matches!(
                            (elab.pool().view(lt), elab.pool().view(rt)),
                            (TermData::Nominal { .. }, TermData::Nominal { .. })
                        )
                    {
                        if let (
                            TermData::Nominal { decl: d1, args: a1 },
                            TermData::Nominal { decl: d2, args: a2 },
                        ) = (elab.pool().view(lt), elab.pool().view(rt))
                        {
                            if d1 == d2 && a1.len() == a2.len() {
                                let provably_ne = a1.iter().zip(a2.iter()).any(|(&x, &y)| {
                                    matches!(
                                        (elab.pool().view(x), elab.pool().view(y)),
                                        (
                                            TermData::Hole {
                                                sort: Sort::Runtime,
                                                ..
                                            },
                                            TermData::RuntimeGlobal(_)
                                        ) | (
                                            TermData::RuntimeGlobal(_),
                                            TermData::Hole {
                                                sort: Sort::Runtime,
                                                ..
                                            }
                                        )
                                    )
                                });
                                if provably_ne { Some(!is_eq) } else { None }
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                }
            }
        }
        OwnedExprKind::Application(callee, args) => {
            // Recognize `build.target.*` predicates against the configured compilation target!
            if let Some(canon) = resolve_intrinsic_canonical_name(file, *callee) {
                if canon.ends_with("is_arch") {
                    if let Some(OwnedArg::Positional(ae)) = args.first() {
                        if let OwnedExprKind::Lit(OwnedLit::Symbol(sym)) = &file.expr(*ae).kind {
                            return Some(sym == elab.pt.fcu.target_arch.as_str());
                        }
                    }
                }
                if canon.ends_with("is_os") {
                    if let Some(OwnedArg::Positional(ae)) = args.first() {
                        if let OwnedExprKind::Lit(OwnedLit::Symbol(sym)) = &file.expr(*ae).kind {
                            return Some(sym == elab.pt.fcu.target_os.as_str());
                        }
                    }
                }
                if canon.ends_with("is_unix") && args.is_empty() {
                    return Some(elab.pt.fcu.is_target_unix());
                }
                if canon.ends_with("is_linux") && args.is_empty() {
                    return Some(elab.pt.fcu.target_os == "linux");
                }
                if canon.ends_with("is_macos") && args.is_empty() {
                    return Some(elab.pt.fcu.target_os == "macos");
                }
                if canon.ends_with("is_windows") && args.is_empty() {
                    return Some(elab.pt.fcu.target_os == "windows");
                }
                if canon.ends_with("is_wasi") && args.is_empty() {
                    return Some(elab.pt.fcu.target_os == "wasi");
                }
                if canon.ends_with("is_wasm") && args.is_empty() {
                    return Some(matches!(
                        elab.pt.fcu.target_arch.as_str(),
                        "wasm32" | "wasm64"
                    ));
                }
                if canon.ends_with("is_64_bit") && args.is_empty() {
                    return Some(elab.pt.fcu.target_pointer_bits == 64);
                }
                if canon.ends_with("is_32_bit") && args.is_empty() {
                    return Some(elab.pt.fcu.target_pointer_bits == 32);
                }
                if canon.ends_with("has_feature") {
                    if let Some(OwnedArg::Positional(ae)) = args.first() {
                        if let OwnedExprKind::Lit(OwnedLit::Symbol(sym)) = &file.expr(*ae).kind {
                            let enabled = elab
                                .pt
                                .fcu
                                .target_features
                                .iter()
                                .find(|(k, _)| k == sym)
                                .is_some_and(|(_, v)| *v);
                            return Some(enabled);
                        }
                    }
                }
            }
            // Recognize `is_default_allocator(alloc)`!
            if matches!(
                &file.expr(*callee).kind,
                OwnedExprKind::UnresolvedIdent(_)
                    | OwnedExprKind::Path { .. }
                    | OwnedExprKind::Projection(..)
                    | OwnedExprKind::ResolvedDef { .. }
            ) {
                let name = match &file.expr(*callee).kind {
                    OwnedExprKind::UnresolvedIdent(n) => n.as_str(),
                    OwnedExprKind::ResolvedDef { name, .. } => name.as_str(),
                    OwnedExprKind::Projection(_, field) => field.as_str(),
                    OwnedExprKind::Path { segments, .. } => {
                        segments.last().map_or("", |s| s.name.as_str())
                    }
                    _ => "",
                };
                if name == "is_default_allocator" {
                    if let Some(OwnedArg::Positional(ae)) = args.first() {
                        let scope = current_type_scope(elab);
                        if let Ok(t) = eval_type_expr(exec, elab.pt, file, *ae, &scope) {
                            return Some(is_default_allocator_term(elab.pt.fcu, t));
                        }
                    }
                }
            }
            if let Some((ct_val, _)) =
                try_eval_const_local_init(exec, elab, file, cond_id, None, file.expr(cond_id).span)
            {
                if let TermData::ValBool(b) = elab.pool().view(ct_val) {
                    return Some(b);
                }
            }
            None
        }
        _ => None,
    }
}

/// Evaluate a type-level expression using both the active type scope and local bindings
/// (including `local'type` and `const T = ...` locals).
fn eval_type_in_elab(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
    scope: &TypeEvalScope,
) -> Option<TermId> {
    match &file.expr(expr_id).kind {
        OwnedExprKind::TypeOf(inner) => {
            if let Some(loc) = lookup_local_from_expr(elab, file, *inner) {
                let t = elab.current_local_ty(loc).core;
                if t != TermId::ANY_TYPE {
                    return Some(t);
                }
            }
            eval_type_expr(exec, elab.pt, file, expr_id, scope).ok()
        }
        OwnedExprKind::ResolvedLocal(name, hid) | OwnedExprKind::ResolvedFnParam(name, hid) => {
            if let Some(loc) = elab.locals.lookup_hir(*hid).or_else(|| {
                let s = elab.intern_sym(name);
                elab.locals.lookup_name(s)
            }) {
                if let Some(ct) = elab.locals.extra(loc).and_then(|ex| ex.comptime_const_val) {
                    if elab.current_local_ty(loc).core == TermId::TYPE {
                        return Some(ct);
                    }
                }
            }
            eval_type_expr(exec, elab.pt, file, expr_id, scope).ok()
        }
        OwnedExprKind::UnresolvedIdent(name) => {
            let s = elab.intern_sym(name);
            if let Some(loc) = elab.locals.lookup_name(s) {
                if let Some(ct) = elab.locals.extra(loc).and_then(|ex| ex.comptime_const_val) {
                    if elab.current_local_ty(loc).core == TermId::TYPE {
                        return Some(ct);
                    }
                }
            }
            eval_type_expr(exec, elab.pt, file, expr_id, scope).ok()
        }
        _ => eval_type_expr(exec, elab.pt, file, expr_id, scope).ok(),
    }
}

/// Returns `true` if `expr_id` reads a runtime (non-comptime, non-env) local/parameter value
/// in a value position (i.e. not inside `x'type` or a type-level normal form application).
fn expr_uses_runtime_local(
    elab: &UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
) -> bool {
    if elab.modal.contains(UnitModalFlags::IN_COMPTIME) {
        return false;
    }
    match &file.expr(expr_id).kind {
        OwnedExprKind::ResolvedLocal(name, hid) | OwnedExprKind::ResolvedFnParam(name, hid) => {
            let s = elab.intern_sym(name);
            let loc = elab
                .locals
                .lookup_hir(*hid)
                .filter(|&l| {
                    elab.locals
                        .get(l)
                        .and_then(|sl| sl.name.get())
                        .is_none_or(|n| n == s)
                })
                .or_else(|| elab.locals.lookup_name(s));
            let Some(loc) = loc else { return false };
            let is_ct_slot = elab.locals.get(loc).is_some_and(|sl| {
                sl.flags
                    .intersects(LocalSlotFlags::COMPTIME | LocalSlotFlags::ENV_PARAM)
            });
            let has_ct_val = elab
                .locals
                .extra(loc)
                .is_some_and(|ex| ex.comptime_const_val.is_some());
            !is_ct_slot && !has_ct_val
        }
        OwnedExprKind::UnresolvedIdent(name) => {
            let s = elab.intern_sym(name);
            let Some(loc) = elab.locals.lookup_name(s) else {
                return false;
            };
            let is_ct_slot = elab.locals.get(loc).is_some_and(|sl| {
                sl.flags
                    .intersects(LocalSlotFlags::COMPTIME | LocalSlotFlags::ENV_PARAM)
            });
            let has_ct_val = elab
                .locals
                .extra(loc)
                .is_some_and(|ex| ex.comptime_const_val.is_some());
            !is_ct_slot && !has_ct_val
        }
        OwnedExprKind::Unary(_, inner)
        | OwnedExprKind::Deref(inner)
        | OwnedExprKind::MultiDeref(inner)
        | OwnedExprKind::Ref(inner)
        | OwnedExprKind::Projection(inner, _)
        | OwnedExprKind::Cast(inner, _)
        | OwnedExprKind::Semi(inner) => expr_uses_runtime_local(elab, file, *inner),
        OwnedExprKind::Binary(_, l, r) => {
            expr_uses_runtime_local(elab, file, *l) || expr_uses_runtime_local(elab, file, *r)
        }
        OwnedExprKind::If(cond, then_blk, else_opt) => {
            expr_uses_runtime_local(elab, file, *cond)
                || then_blk
                    .stmts
                    .iter()
                    .any(|&s| expr_uses_runtime_local(elab, file, s))
                || then_blk
                    .expr
                    .is_some_and(|e| expr_uses_runtime_local(elab, file, e))
                || else_opt.is_some_and(|e| expr_uses_runtime_local(elab, file, e))
        }
        OwnedExprKind::Block(blk) => {
            blk.stmts
                .iter()
                .any(|&s| expr_uses_runtime_local(elab, file, s))
                || blk
                    .expr
                    .is_some_and(|e| expr_uses_runtime_local(elab, file, e))
        }
        OwnedExprKind::When(arms) => arms.iter().any(|arm| {
            arm.cond
                .is_some_and(|c| expr_uses_runtime_local(elab, file, c))
                || expr_uses_runtime_local(elab, file, arm.body)
        }),
        OwnedExprKind::Match(scrut, arms) => {
            expr_uses_runtime_local(elab, file, *scrut)
                || arms.iter().any(|arm| {
                    arm.guard
                        .is_some_and(|g| expr_uses_runtime_local(elab, file, g))
                        || expr_uses_runtime_local(elab, file, arm.body)
                })
        }
        OwnedExprKind::Tuple(elems) | OwnedExprKind::List(elems) => elems
            .iter()
            .any(|&e| expr_uses_runtime_local(elab, file, e)),
        OwnedExprKind::Application(callee, args) => {
            // `is_default_allocator(alloc)` inspects runtime-dependent identity at comptime.
            let is_identity_query = match &file.expr(*callee).kind {
                OwnedExprKind::UnresolvedIdent(n) | OwnedExprKind::ResolvedDef { name: n, .. } => {
                    n == "is_default_allocator"
                }
                OwnedExprKind::Projection(_, f) => f == "is_default_allocator",
                OwnedExprKind::Path { segments, .. } => segments
                    .last()
                    .is_some_and(|s| s.name == "is_default_allocator"),
                _ => false,
            };
            if is_identity_query {
                return false;
            }
            expr_uses_runtime_local(elab, file, *callee)
                || args.iter().any(|a| {
                    let ae = match a {
                        OwnedArg::Positional(e)
                        | OwnedArg::Named(_, e)
                        | OwnedArg::Expand(e)
                        | OwnedArg::Implicit(e)
                        | OwnedArg::PostLambda(e) => *e,
                    };
                    expr_uses_runtime_local(elab, file, ae)
                })
        }
        OwnedExprKind::TypeOf(_)
        | OwnedExprKind::NFApplication(..)
        | OwnedExprKind::TraitBound(..) => false,
        _ => false,
    }
}

/// Returns `true` if `ty` is a concrete type known NOT to implement `builtin.Copy`.
pub(crate) fn is_type_provably_non_copy(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    ty: TermId,
) -> bool {
    if ty == TermId::CONTINUATION {
        return true;
    }
    match elab.pool().view(ty) {
        TermData::Primitive(Primitive::Continuation) => true,
        TermData::Primitive(_)
        | TermData::Pointer(_)
        | TermData::Function { .. }
        | TermData::PureFunction(_)
        | TermData::UnsafeFunction(_)
        | TermData::ComptimeFunction(_)
        | TermData::NormalFormFunction { .. }
        | TermData::Bound { .. }
        | TermData::Rigid { .. }
        | TermData::Hole { .. } => false,
        TermData::Optional(inner) => is_type_provably_non_copy(exec, elab, inner),
        TermData::Tuple(items) => {
            let items_vec: SmallVec<[TermId; 8]> = items.into_iter().collect();
            items_vec
                .into_iter()
                .any(|it| is_type_provably_non_copy(exec, elab, it))
        }
        TermData::Nominal { .. }
            if is_closed_concrete_term(elab.pool(), ty)
                && !term_contains_symbolic_binder(elab.pool(), ty, 0) =>
        {
            let Some(copy_trait) = elab.pt.fcu.protocols.copy_trait else {
                return false;
            };
            let subj_inf = elab.inf.frozen(TypeRef::from_closed(ty));
            let qctx = ImplQueryContext::new(&elab.local_impl_overlay, &elab.mounted_named_impls);
            let caps = CapabilityEnv::new();
            let mut world = FcuPtcWorld::new(elab.pt.fcu);
            let mut ptc_adapter = FcuPtcAdapter::new(&elab.ptc, &mut world, elab.tid());
            let mut budget = TyBudget::default();
            matches!(
                select_impl_driving(
                    elab.pt,
                    exec,
                    &mut elab.inf,
                    &qctx,
                    &caps,
                    copy_trait,
                    subj_inf,
                    &[],
                    QueryPhase::Runtime,
                    &mut ptc_adapter,
                    &mut budget,
                ),
                ImplSelection::NotFound
            )
        }
        _ => false,
    }
}

/// Returns `true` if a `Rigid` type parameter `pointee` has a `Copy` trait bound in the
/// active function/impl signature's capabilities.
fn rigid_has_copy_capability(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    pointee: TermId,
) -> bool {
    let Some(copy_trait) = elab.pt.fcu.protocols.copy_trait else {
        return true;
    };
    let Ok(sig_data) = elab.pt.ensure_decl_sig(elab.owner_decl, exec) else {
        return false;
    };
    if sig_data.capabilities.is_empty() {
        return false;
    }
    let rigids: SmallVec<[TermId; 8]> = elab.clause_scope.iter().map(|&(_, _, t, _)| t).collect();
    let caps = fcu_tyres::decode_clauses(elab.pool(), sig_data.capabilities);
    for cap in caps {
        if let fcu_tyres::ClauseItem::TraitBound {
            subject, trait_id, ..
        } = cap
        {
            if trait_id == copy_trait {
                let inst_subj = if rigids.is_empty() {
                    subject
                } else {
                    subst_term(elab.pool(), elab.tid(), subject, 0, &rigids)
                };
                if inst_subj == pointee {
                    return true;
                }
            }
        }
    }
    false
}

/// Returns `true` if `expr_id` contains local mutations, early returns, or block side effects
/// that must execute in source order on `ComptimeVm` rather than being evaluated out-of-order.
fn expr_has_comptime_side_effects(file: &OwnedFileHir, expr_id: OwnedExprId, depth: u32) -> bool {
    if depth > 24 {
        return true;
    }
    match &file.expr(expr_id).kind {
        OwnedExprKind::Assign(..)
        | OwnedExprKind::AssignOp(..)
        | OwnedExprKind::Return(_)
        | OwnedExprKind::Break(..)
        | OwnedExprKind::Continue(..)
        | OwnedExprKind::For { .. }
        | OwnedExprKind::InlineFor { .. }
        | OwnedExprKind::Loop(_) => true,
        OwnedExprKind::Block(blk) => {
            blk.stmts
                .iter()
                .any(|&s| expr_has_comptime_side_effects(file, s, depth + 1))
                || blk
                    .expr
                    .is_some_and(|e| expr_has_comptime_side_effects(file, e, depth + 1))
        }
        OwnedExprKind::Unary(_, e)
        | OwnedExprKind::Deref(e)
        | OwnedExprKind::Ref(e)
        | OwnedExprKind::Projection(e, _)
        | OwnedExprKind::Cast(e, _) => expr_has_comptime_side_effects(file, *e, depth + 1),
        OwnedExprKind::Binary(_, l, r) => {
            expr_has_comptime_side_effects(file, *l, depth + 1)
                || expr_has_comptime_side_effects(file, *r, depth + 1)
        }
        OwnedExprKind::List(items) | OwnedExprKind::Tuple(items) => items
            .iter()
            .any(|&it| expr_has_comptime_side_effects(file, it, depth + 1)),
        OwnedExprKind::Application(callee, args) | OwnedExprKind::NFApplication(callee, args) => {
            expr_has_comptime_side_effects(file, *callee, depth + 1)
                || args.iter().any(|a| {
                    let ae = match a {
                        OwnedArg::Positional(e)
                        | OwnedArg::Named(_, e)
                        | OwnedArg::Expand(e)
                        | OwnedArg::Implicit(e)
                        | OwnedArg::PostLambda(e) => *e,
                    };
                    expr_has_comptime_side_effects(file, ae, depth + 1)
                })
        }
        _ => false,
    }
}

/// Lightweight type peek for non-type clause arguments used to detect substitution conflicts
/// (e.g. `first: T` receiving `bool` while `second: T` receives `u8`) BEFORE evaluating
/// pending type-producing clause inputs like `Domain()`.
fn peek_concrete_value_type(
    elab: &UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
) -> Option<TermId> {
    match &file.expr(expr_id).kind {
        OwnedExprKind::Lit(OwnedLit::Bool(_)) => Some(TermId::BOOL),
        OwnedExprKind::Lit(OwnedLit::Char(_)) => Some(TermId::CHAR),
        OwnedExprKind::Lit(OwnedLit::String(_)) => Some(TermId::STR),
        OwnedExprKind::Lit(OwnedLit::Symbol(_)) => Some(TermId::SYMBOL),
        OwnedExprKind::Lit(OwnedLit::Integer(raw)) => split_numeric_suffix(raw).1,
        OwnedExprKind::Lit(OwnedLit::Float(raw)) => split_float_suffix(raw).1,
        OwnedExprKind::ResolvedLocal(name, hid) | OwnedExprKind::ResolvedFnParam(name, hid) => {
            let loc = elab.locals.lookup_hir(*hid).or_else(|| {
                let s = elab.intern_sym(name);
                elab.locals.lookup_name(s)
            })?;
            let ty = elab.current_local_ty(loc).core;
            if ty != TermId::ANY_TYPE && !term_contains_symbolic_binder(elab.pool(), ty, 0) {
                Some(ty)
            } else {
                None
            }
        }
        OwnedExprKind::UnresolvedIdent(name) => {
            let s = elab.intern_sym(name);
            let loc = elab.locals.lookup_name(s)?;
            let ty = elab.current_local_ty(loc).core;
            if ty != TermId::ANY_TYPE && !term_contains_symbolic_binder(elab.pool(), ty, 0) {
                Some(ty)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Elaborate a call to a `comptime fn` with explicit clause arguments inside a comptime body,
/// preserving exact source evaluation order, value snapshots, early returns, contextual domain
/// checking, and pending substitution conflict detection before evaluating type-producing args.
#[allow(clippy::too_many_arguments)]
fn try_elaborate_comptime_clause_call(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    actual_callee: OwnedExprId,
    explicit_clause_hir: &[OwnedArg],
    ord_args: &[OwnedArg],
    expected: Option<TypeRef>,
    span: SourceSpan,
) -> ElabResult<Option<(ExprId, TypeRef)>> {
    let Some(decl) = resolve_expr_to_decl(elab.pt, file, actual_callee) else {
        return Ok(None);
    };
    let Some(meta) = elab.pt.fcu.decls.meta(decl).copied() else {
        return Ok(None);
    };
    if !matches!(meta.kind, DeclKind::Function | DeclKind::Method) {
        return Ok(None);
    }
    let sig_data = *elab.pt.ensure_decl_sig(decl, exec)?;
    let is_plain_comptime_fn = {
        let mut cur = sig_data.sig;
        let mut is_ct = false;
        let mut is_nf = false;
        for _ in 0..4 {
            match elab.pool().view(cur) {
                TermData::ComptimeFunction(_) => {
                    is_ct = true;
                    break;
                }
                TermData::NormalFormFunction { .. } => {
                    is_nf = true;
                    break;
                }
                TermData::PureFunction(inner) | TermData::UnsafeFunction(inner) => cur = inner,
                _ => break,
            }
        }
        is_ct && !is_nf
    };
    if !is_plain_comptime_fn {
        return Ok(None);
    }
    let type_param_decls = decode_param_decls(elab.pool(), sig_data.type_params);
    if type_param_decls.is_empty() {
        return Ok(None);
    }

    // Only engage this dynamic source-order path when there are non-Type clause parameters
    // (value/variadic clause inputs) OR side-effectful/named clause arguments.
    let has_value_clause = type_param_decls.iter().any(|pd| pd.domain != TermId::TYPE);
    let has_dynamic_clause_arg = explicit_clause_hir.iter().any(|a| {
        let ae = match a {
            OwnedArg::Positional(e)
            | OwnedArg::Named(_, e)
            | OwnedArg::Expand(e)
            | OwnedArg::Implicit(e)
            | OwnedArg::PostLambda(e) => *e,
        };
        matches!(a, OwnedArg::Named(..)) || expr_has_comptime_side_effects(file, ae, 0)
    });
    if !has_value_clause && !has_dynamic_clause_arg {
        return Ok(None);
    }

    // Map each source-ordered argument in `explicit_clause_hir` to its target clause slot.
    let mut slot_assigned = vec![false; type_param_decls.len()];
    // Pass 1: reserve slots taken by explicit named clause arguments.
    let mut mapped_src: SmallVec<[(usize, OwnedExprId, bool); 8]> =
        SmallVec::with_capacity(explicit_clause_hir.len());
    for a in explicit_clause_hir {
        if let OwnedArg::Named(name, ae) = a {
            let sym = elab.intern_sym(name);
            if let Some(ci) = type_param_decls
                .iter()
                .position(|pd| pd.name == fcu::OptSymId::some(sym))
            {
                slot_assigned[ci] = true;
                mapped_src.push((ci, *ae, true));
            } else {
                return Ok(None);
            }
        } else {
            let ae = match a {
                OwnedArg::Positional(e)
                | OwnedArg::Expand(e)
                | OwnedArg::Implicit(e)
                | OwnedArg::PostLambda(e) => *e,
                OwnedArg::Named(_, e) => *e,
            };
            mapped_src.push((usize::MAX, ae, false));
        }
    }
    // Pass 2: assign positional arguments to remaining unassigned slots in order.
    let mut next_free = 0usize;
    for entry in &mut mapped_src {
        if entry.0 == usize::MAX {
            while next_free < slot_assigned.len() && slot_assigned[next_free] {
                next_free += 1;
            }
            if next_free >= type_param_decls.len() {
                return Ok(None);
            }
            entry.0 = next_free;
            slot_assigned[next_free] = true;
            next_free += 1;
        }
    }

    // Check pending substitution conflicts among value clause arguments sharing a Type-slot
    // domain (e.g. `first: T, second: T` given `bool` and `u8`) BEFORE evaluating `T`'s producer!
    let mut domain_witness: SmallVec<[Option<TermId>; 8]> =
        smallvec::smallvec![None; type_param_decls.len()];
    for &(slot, ae, _) in &mapped_src {
        if let TermData::Bound {
            depth: 0, index, ..
        } = elab.pool().view(type_param_decls[slot].domain)
        {
            let dom_idx = index as usize;
            if dom_idx < domain_witness.len() {
                if let Some(arg_ty) = peek_concrete_value_type(elab, file, ae) {
                    if let Some(prev_ty) = domain_witness[dom_idx] {
                        if prev_ty != arg_ty {
                            let diag = elab.emit_error(
                                file.expr(ae).span,
                                Some(2237),
                                "clause parameter substitution conflict: incompatible argument types for shared domain",
                            );
                            return Err(ElabError::Failed(diag));
                        }
                    } else {
                        domain_witness[dom_idx] = Some(arg_ty);
                    }
                }
            }
        }
    }

    // Pre-evaluate side-effect-free `Type`-domain clause inputs (e.g. `Byte() -> u8`) so
    // contextual literals in sibling value clause arguments (e.g. `.values = [1, 256]`)
    // are checked against the resolved element type `u8`!
    let mut static_slot_terms: SmallVec<[TermId; 8]> =
        smallvec::smallvec![TermId::ANY_TYPE; type_param_decls.len()];
    let scope = current_type_scope(elab);
    for &(slot, ae, _) in &mapped_src {
        if type_param_decls[slot].domain == TermId::TYPE
            && !expr_has_comptime_side_effects(file, ae, 0)
        {
            if let Ok(t) = eval_type_expr(exec, elab.pt, file, ae, &scope) {
                if t != TermId::ANY_TYPE {
                    static_slot_terms[slot] = t;
                }
            }
        }
    }

    // Elaborate ALL clause arguments in EXACT SOURCE ORDER into synthetic `let` locals so
    // mutations (`trace = ...`), value snapshots (`[byte]` before `byte = 9`), and early
    // returns (`return true`) execute in strict source order on `ComptimeVm`!
    let range = UnitElab::to_range(span);
    let mut init_stmts: SmallVec<[ExprId; 8]> = SmallVec::with_capacity(mapped_src.len());
    let mut slot_exprs: SmallVec<[Option<(ExprId, TypeRef)>; 8]> =
        smallvec::smallvec![None; type_param_decls.len()];

    for &(slot, ae, _) in &mapped_src {
        let raw_dom = type_param_decls[slot].domain;
        let inst_dom = subst_term(elab.pool(), elab.tid(), raw_dom, 0, &static_slot_terms);
        let arg_expected = if inst_dom != TermId::ANY_TYPE
            && !crate::sigs::term_contains_any_marker(elab.pool(), inst_dom, 0)
            && !term_contains_symbolic_binder(elab.pool(), inst_dom, 0)
        {
            Some(TypeRef::from_closed(inst_dom))
        } else {
            None
        };
        let (ae_ir, ae_ty) = elaborate_expr(exec, elab, file, ae, arg_expected)?;
        let tmp_loc = elab.alloc_local(
            ae_ty,
            LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC | LocalSlotFlags::COMPTIME,
            u32::MAX,
            OptSymId::NONE,
        );
        let let_e = elab
            .body
            .emit_let(tmp_loc, ae_ir, TypeRef::from_closed(TermId::VOID), range);
        init_stmts.push(let_e);
        let ref_e = elab.body.emit_local(tmp_loc, ae_ty, range);
        slot_exprs[slot] = Some((ref_e, ae_ty));
    }

    // Assemble final argument list in callee parameter order: `[clause_0, clause_1, ..., ord_args...]`.
    let mut call_args: SmallVec<[ExprId; 8]> =
        SmallVec::with_capacity(type_param_decls.len() + ord_args.len());
    for (ci, slot_val) in slot_exprs.into_iter().enumerate() {
        if let Some((e, _)) = slot_val {
            call_args.push(e);
        } else if type_param_decls[ci].default_val != TermId::ANY_TYPE {
            let dv = type_param_decls[ci].default_val;
            let ty = TypeRef::from_closed(type_param_decls[ci].domain);
            call_args.push(
                elab.body
                    .emit_comptime_value(TypeRef::from_closed(dv), ty, range),
            );
        } else {
            let ty = TypeRef::from_closed(type_param_decls[ci].domain);
            call_args.push(elab.body.emit_unit(ty, range));
        }
    }
    for oa in ord_args {
        let ae = match oa {
            OwnedArg::Positional(e)
            | OwnedArg::Named(_, e)
            | OwnedArg::Expand(e)
            | OwnedArg::Implicit(e)
            | OwnedArg::PostLambda(e) => *e,
        };
        let (e, _) = elaborate_expr(exec, elab, file, ae, None)?;
        call_args.push(e);
    }

    let (_, raw_ret_ty) = extract_callable_sig(elab.pool(), sig_data.sig);
    let inst_ret_core = subst_term(elab.pool(), elab.tid(), raw_ret_ty, 1, &static_slot_terms);
    let final_ret = if inst_ret_core == TermId::ANY_TYPE
        || crate::sigs::term_contains_any_marker(elab.pool(), inst_ret_core, 0)
    {
        expected.unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE))
    } else {
        TypeRef::from_closed(inst_ret_core)
    };
    let callee_fn = elab
        .body
        .emit_function(decl, TypeRef::from_closed(sig_data.sig), range);
    let call_arg_specs: SmallVec<[body_ir::CallArgument; 8]> = call_args
        .iter()
        .copied()
        .enumerate()
        .map(|(idx, value)| body_ir::CallArgument {
            parameter: idx as u32,
            passing: ArgumentPassing::Value,
            is_default: false,
            value,
        })
        .collect();
    let call_e = elab
        .body
        .emit_call(callee_fn, &call_arg_specs, &[], &[], final_ret, range);
    let out_e = if init_stmts.is_empty() {
        call_e
    } else {
        elab.body.emit_block(&init_stmts, call_e, final_ret, range)
    };
    Ok(Some((out_e, final_ret)))
}

fn try_eval_comptime_i128(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
) -> Option<i128> {
    if let Some(u) = try_eval_comptime_u64(exec, elab, file, expr_id) {
        return Some(u as i128);
    }
    match &file.expr(expr_id).kind {
        OwnedExprKind::Unary(OwnedUnOp::Neg, inner) => {
            let v = try_eval_comptime_i128(exec, elab, file, *inner)?;
            v.checked_neg()
        }
        OwnedExprKind::Lit(OwnedLit::Integer(raw)) => {
            let (digits, _) = split_numeric_suffix(raw);
            let clean = digits.replace('_', "");
            clean.parse::<i128>().ok()
        }
        _ => {
            let (ct_val, _) = try_eval_const_local_init(
                exec,
                elab,
                file,
                expr_id,
                None,
                file.expr(expr_id).span,
            )?;
            match elab.pool().view(ct_val) {
                TermData::ValInt(bi) => {
                    if bi.limbs.len() <= 4 {
                        let mut mag: u128 = 0;
                        for &limb in bi.limbs.iter().rev() {
                            mag = (mag << 32) | (limb as u128);
                        }
                        if bi.negative {
                            if mag == (i128::MAX as u128) + 1 {
                                Some(i128::MIN)
                            } else {
                                i128::try_from(mag).ok().map(|x| -x)
                            }
                        } else {
                            i128::try_from(mag).ok()
                        }
                    } else {
                        None
                    }
                }
                _ => None,
            }
        }
    }
}

fn try_eval_comptime_u64(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
) -> Option<u64> {
    match &file.expr(expr_id).kind {
        OwnedExprKind::Lit(OwnedLit::Integer(raw)) => {
            let (digits, _) = split_numeric_suffix(raw);
            let clean = digits.replace('_', "");
            if let Some(h) = clean
                .strip_prefix("0x")
                .or_else(|| clean.strip_prefix("0X"))
            {
                u64::from_str_radix(h, 16).ok()
            } else {
                clean.parse::<u64>().ok()
            }
        }
        OwnedExprKind::ResolvedLocal(name, hid) | OwnedExprKind::ResolvedFnParam(name, hid) => {
            let loc = elab.locals.lookup_hir(*hid).or_else(|| {
                let s = elab.intern_sym(name);
                elab.locals.lookup_name(s)
            })?;
            let ct = elab.locals.extra(loc)?.comptime_const_val?;
            match elab.pool().view(ct) {
                TermData::ValInt(bits) => bits.to_u64(),
                _ => None,
            }
        }
        OwnedExprKind::ResolvedClauseParam(name, did) => {
            let sym = elab.intern_sym(name);
            let term = elab
                .clause_scope
                .iter()
                .rev()
                .find(|c| c.1 == Some(*did) || c.0 == sym)
                .map(|c| c.2)?;
            match elab.pool().view(term) {
                TermData::ValInt(bits) => bits.to_u64(),
                _ => None,
            }
        }
        OwnedExprKind::Application(callee, args) => {
            if let Some(name) = resolve_intrinsic_canonical_name(file, *callee) {
                if name.ends_with("size_of") || name.ends_with("align_of") {
                    if let Some(OwnedArg::Positional(ae)) = args.first() {
                        let scope = current_type_scope(elab);
                        if let Ok(ty) = eval_type_expr(exec, elab.pt, file, *ae, &scope) {
                            if is_closed_concrete_term(elab.pool(), ty)
                                || matches!(
                                    elab.pool().view(ty),
                                    TermData::Pointer(_) | TermData::Tuple(_)
                                )
                            {
                                let mut world =
                                    crate::nominals::FcuLayoutWorld { pt: elab.pt, exec };
                                let mut fuel = 128usize;
                                if let Ok(layout) =
                                    semantic_pool::compute_layout(&mut world, ty, &mut fuel)
                                {
                                    return Some(if name.ends_with("size_of") {
                                        layout.size
                                    } else {
                                        layout.align as u64
                                    });
                                }
                            }
                        }
                    }
                }
            }
            let (ct_val, _) = try_eval_const_local_init(
                exec,
                elab,
                file,
                expr_id,
                None,
                file.expr(expr_id).span,
            )?;
            match elab.pool().view(ct_val) {
                TermData::ValInt(bits) => bits.to_u64(),
                _ => None,
            }
        }
        _ => {
            let (ct_val, _) = try_eval_const_local_init(
                exec,
                elab,
                file,
                expr_id,
                None,
                file.expr(expr_id).span,
            )?;
            match elab.pool().view(ct_val) {
                TermData::ValInt(bits) => bits.to_u64(),
                _ => None,
            }
        }
    }
}

fn resolve_intrinsic_canonical_name(file: &OwnedFileHir, expr_id: OwnedExprId) -> Option<String> {
    if expr_id.is_none() {
        return None;
    }
    match &file.expr(expr_id).kind {
        OwnedExprKind::UnresolvedIdent(n) => Some(n.clone()),
        OwnedExprKind::ResolvedDef { name, .. } => Some(name.clone()),
        OwnedExprKind::Path { segments, .. } => {
            let joined: Vec<&str> = segments.iter().map(|s| s.name.as_str()).collect();
            if joined.is_empty() {
                None
            } else {
                Some(joined.join("."))
            }
        }
        OwnedExprKind::Projection(base, field) => {
            if let Some(prefix) = resolve_intrinsic_canonical_name(file, *base) {
                Some(format!("{prefix}.{field}"))
            } else {
                Some(field.clone())
            }
        }
        OwnedExprKind::TakeIntrinsic(inner) => resolve_intrinsic_canonical_name(file, *inner),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum InlineForBody<'a> {
    Expr(OwnedExprId),
    Block(&'a OwnedBlock),
}

fn elaborate_inline_for_body(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    body: InlineForBody<'_>,
) -> ElabResult<(ExprId, TypeRef)> {
    match body {
        InlineForBody::Expr(eid) => elaborate_expr(exec, elab, file, eid, None),
        InlineForBody::Block(blk) => elaborate_block(exec, elab, file, blk, None),
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_comptime_list_elements(
    pool: &semantic_pool::SemanticPool,
    val: TermId,
    out: &mut SmallVec<[TermId; 8]>,
    depth: u32,
) -> bool {
    if depth > 32 || val == TermId::ANY_TYPE {
        return false;
    }
    match pool.view(val) {
        TermData::ValTuple(items) | TermData::Tuple(items) => {
            out.extend(items);
            true
        }
        TermData::ValListConcat { parts, .. } => {
            for p in parts {
                if !collect_comptime_list_elements(pool, p, out, depth + 1) {
                    out.push(p);
                }
            }
            true
        }
        TermData::ValUnit => true,
        _ => false,
    }
}

fn elaborate_inline_for_block(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    pat_id: OwnedPatId,
    iter_id: OwnedExprId,
    body: &OwnedBlock,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    elaborate_inline_for_impl(
        exec,
        elab,
        file,
        pat_id,
        iter_id,
        InlineForBody::Block(body),
        span,
    )
}

#[allow(clippy::too_many_arguments)]
fn elaborate_inline_for_expr(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    pat_id: OwnedPatId,
    iter_id: OwnedExprId,
    body_id: OwnedExprId,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    elaborate_inline_for_impl(
        exec,
        elab,
        file,
        pat_id,
        iter_id,
        InlineForBody::Expr(body_id),
        span,
    )
}

#[allow(clippy::too_many_arguments)]
fn elaborate_inline_for_impl(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    pat_id: OwnedPatId,
    iter_id: OwnedExprId,
    body: InlineForBody<'_>,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    let range = UnitElab::to_range(span);
    let void_ty = TypeRef::from_closed(TermId::VOID);

    // Case 1: `inline for (i, elem) in tuple'tuple_indexed` / `tuple'tuple_enumerate`.
    if let OwnedExprKind::TakeTupleIndexed(inner) | OwnedExprKind::TakeTupleEnumerate(inner) =
        &file.expr(iter_id).kind
    {
        let (tup_e, tup_ty) = elaborate_expr(exec, elab, file, *inner, None)?;
        let (is_known_tuple, elem_tys): (bool, SmallVec<[TermId; 8]>) =
            if tup_ty.core == TermId::VOID {
                (true, SmallVec::new())
            } else {
                match elab.pool().view(tup_ty.core) {
                    TermData::Tuple(ts) => (true, ts.iter().copied().collect()),
                    TermData::NormalForm { args, .. } => {
                        if args.len() == 1 {
                            match elab.pool().view(args[0]) {
                                TermData::Tuple(items) | TermData::ValTuple(items) => {
                                    (true, items.iter().copied().collect())
                                }
                                TermData::ValListConcat { parts, .. } => {
                                    (true, parts.iter().copied().collect())
                                }
                                TermData::ValNominal { fields, .. } => {
                                    (true, fields.iter().copied().collect())
                                }
                                TermData::ValUnit => (true, SmallVec::new()),
                                _ => (false, args.iter().copied().collect()),
                            }
                        } else {
                            (true, args.iter().copied().collect())
                        }
                    }
                    _ => (false, SmallVec::new()),
                }
            };
        if is_known_tuple && elem_tys.is_empty() {
            let tup_loc = elab.alloc_local(
                tup_ty,
                LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
                u32::MAX,
                OptSymId::NONE,
            );
            let let_e = elab.body.emit_let(tup_loc, tup_e, void_ty, range);
            let blk = elab.body.emit_block(&[let_e], ExprId::NONE, void_ty, range);
            return Ok((blk, void_ty));
        }
        if !elem_tys.is_empty() {
            let mut stmts = SmallVec::<[ExprId; 8]>::with_capacity(elem_tys.len() + 1);
            let tup_loc = elab.alloc_local(
                tup_ty,
                LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
                u32::MAX,
                OptSymId::NONE,
            );
            stmts.push(elab.body.emit_let(tup_loc, tup_e, void_ty, range));
            for (idx, elem_core) in elem_tys.into_iter().enumerate() {
                let elem_ty = TypeRef::new(elem_core, tup_ty.env);
                let tup_ref = elab.body.emit_local(tup_loc, tup_ty, range);
                let elem_e =
                    elab.body
                        .emit_field(tup_ref, OptDeclId::NONE, idx as u32, elem_ty, range);

                elab.locals.push_scope();
                let mut bind_stmts: SmallVec<[ExprId; 2]> = SmallVec::new();
                if let OwnedPatternKind::Tuple(sub_pats) = &file.pat(pat_id).kind {
                    if sub_pats.len() == 2 {
                        let p0 = file.pat(sub_pats[0]);
                        if let OwnedPatternKind::Binding { name, .. } = &p0.kind {
                            let sym = elab.intern_sym(name);
                            let idx_loc = elab.alloc_local(
                                TypeRef::from_closed(TermId::INTEGER),
                                LocalSlotFlags::IMMUTABLE | LocalSlotFlags::COMPTIME,
                                p0.local_id,
                                OptSymId::some(sym),
                            );
                            let ct_idx = elab
                                .pool()
                                .intern_term(elab.tid(), &TermKey::ValIntI32(idx as i32));
                            elab.locals.extra_mut(idx_loc).comptime_const_val = Some(ct_idx);
                            let ct_val_e = elab.body.emit_comptime_value(
                                TypeRef::from_closed(ct_idx),
                                TypeRef::from_closed(TermId::INTEGER),
                                range,
                            );
                            bind_stmts.push(elab.body.emit_let(idx_loc, ct_val_e, void_ty, range));
                        }
                        let el_pat =
                            elaborate_pattern(exec, elab, file, sub_pats[1], elem_ty, false)?;
                        bind_stmts.push(elab.body.emit_let_pattern(
                            el_pat.pat_id,
                            elem_e,
                            ExprId::NONE,
                            ExprId::NONE,
                            void_ty,
                            range,
                        ));
                    } else {
                        let idx_e = elab.body.emit_lit_u64(
                            idx as u64,
                            TypeRef::from_closed(TermId::INTEGER),
                            range,
                        );
                        let pair_core = elab.pool().intern_term(
                            elab.tid(),
                            &TermKey::Tuple(&[TermId::INTEGER, elem_core]),
                        );
                        let pair_ty = TypeRef::new(pair_core, tup_ty.env);
                        let pair_e = elab.body.emit_tuple(&[idx_e, elem_e], pair_ty, range);
                        let el_pat = elaborate_pattern(exec, elab, file, pat_id, pair_ty, false)?;
                        bind_stmts.push(elab.body.emit_let_pattern(
                            el_pat.pat_id,
                            pair_e,
                            ExprId::NONE,
                            ExprId::NONE,
                            void_ty,
                            range,
                        ));
                    }
                } else {
                    let el_pat = elaborate_pattern(exec, elab, file, pat_id, elem_ty, false)?;
                    bind_stmts.push(elab.body.emit_let_pattern(
                        el_pat.pat_id,
                        elem_e,
                        ExprId::NONE,
                        ExprId::NONE,
                        void_ty,
                        range,
                    ));
                }
                let (b_e, _) = elaborate_inline_for_body(exec, elab, file, body)?;
                elab.locals.pop_scope();
                stmts.push(elab.body.emit_block(&bind_stmts, b_e, void_ty, range));
            }
            return Ok((
                elab.body.emit_block(&stmts, ExprId::NONE, void_ty, range),
                void_ty,
            ));
        }
    }

    // Case 2: `inline for i in A..B` (static integer range, including negative bounds).
    if let OwnedExprKind::Range {
        start: Some(s),
        end: Some(e),
        inclusive,
    } = &file.expr(iter_id).kind
    {
        if let (Some(sv), Some(ev)) = (
            try_eval_comptime_i128(exec, elab, file, *s),
            try_eval_comptime_i128(exec, elab, file, *e),
        ) {
            const MAX_INLINE_FOR_UNROLL: u128 = 8192;
            let end_excl = if *inclusive { ev.saturating_add(1) } else { ev };
            let count = if end_excl <= sv {
                0u128
            } else {
                (end_excl - sv) as u128
            };
            if count > MAX_INLINE_FOR_UNROLL {
                let diag = elab.emit_error(
                    span,
                    Some(2503),
                    format!(
                        "`inline for` range length ({count}) exceeds comptime unroll budget ({MAX_INLINE_FOR_UNROLL})"
                    ),
                );
                return Err(ElabError::Failed(diag));
            }
            let mut stmts = SmallVec::<[ExprId; 8]>::new();
            let is_usize_range = sv >= 0
                && (matches!(
                    &file.expr(*s).kind,
                    OwnedExprKind::Lit(crate::hir_repr::OwnedLit::Integer(lit))
                        if lit.ends_with("usize")
                ) || matches!(
                    &file.expr(*e).kind,
                    OwnedExprKind::Lit(crate::hir_repr::OwnedLit::Integer(lit))
                        if lit.ends_with("usize")
                ));
            let idx_ty = TypeRef::from_closed(if is_usize_range {
                TermId::USIZE
            } else {
                TermId::INTEGER
            });
            for idx in sv..end_excl {
                elab.locals.push_scope();
                let ct_idx = if let Ok(i32v) = i32::try_from(idx) {
                    elab.pool()
                        .intern_term(elab.tid(), &TermKey::ValIntI32(i32v))
                } else {
                    let bi = semantic_pool::BigIntData::from_i128(idx);
                    elab.pool().intern_term(
                        elab.tid(),
                        &TermKey::ValIntBig {
                            negative: bi.negative,
                            limbs: &bi.limbs,
                        },
                    )
                };
                let bind_opt = if !is_usize_range {
                    if let OwnedPatternKind::Binding { name, .. } = &file.pat(pat_id).kind {
                        let sym = elab.intern_sym(name);
                        let idx_loc = elab.alloc_local(
                            idx_ty,
                            LocalSlotFlags::IMMUTABLE | LocalSlotFlags::COMPTIME,
                            file.pat(pat_id).local_id,
                            OptSymId::some(sym),
                        );
                        elab.locals.extra_mut(idx_loc).comptime_const_val = Some(ct_idx);
                        None
                    } else {
                        let idx_e = elab.body.emit_comptime_value(
                            TypeRef::from_closed(ct_idx),
                            idx_ty,
                            range,
                        );
                        let el_pat = elaborate_pattern(exec, elab, file, pat_id, idx_ty, false)?;
                        Some(elab.body.emit_let_pattern(
                            el_pat.pat_id,
                            idx_e,
                            ExprId::NONE,
                            ExprId::NONE,
                            void_ty,
                            range,
                        ))
                    }
                } else {
                    let idx_e = elab.body.emit_lit_u64(idx as u64, idx_ty, range);
                    let el_pat = elaborate_pattern(exec, elab, file, pat_id, idx_ty, false)?;
                    if let OwnedPatternKind::Binding { name, .. } = &file.pat(pat_id).kind {
                        let sym = elab.intern_sym(name);
                        if let Some(loc) = elab.locals.lookup_name(sym) {
                            elab.locals.extra_mut(loc).comptime_const_val = Some(ct_idx);
                        }
                    }
                    Some(elab.body.emit_let_pattern(
                        el_pat.pat_id,
                        idx_e,
                        ExprId::NONE,
                        ExprId::NONE,
                        void_ty,
                        range,
                    ))
                };
                let (b_e, _) = elaborate_inline_for_body(exec, elab, file, body)?;
                elab.locals.pop_scope();
                if let Some(bind_e) = bind_opt {
                    stmts.push(elab.body.emit_block(&[bind_e], b_e, void_ty, range));
                } else {
                    stmts.push(b_e);
                }
            }
            return Ok((
                elab.body.emit_block(&stmts, ExprId::NONE, void_ty, range),
                void_ty,
            ));
        }
    }

    // Case 2.5: `inline for pat in comptime_list_expr` (e.g. `meta.reflection.struct_field_types(T)`,
    // `meta.reflection.struct_field_names(T)`, or any compile-time `meta.List<E>` / `Tuple`).
    if !elab.modal.contains(UnitModalFlags::IN_COMPTIME) {
        if let Some((ct_val, ct_ty)) =
            try_eval_const_local_init(exec, elab, file, iter_id, None, span)
        {
            let mut elems = SmallVec::<[TermId; 8]>::new();
            if collect_comptime_list_elements(elab.pool(), ct_val, &mut elems, 0)
                && elems.len() <= 1024
            {
                let list_elem_ty = match elab.pool().view(ct_ty.core) {
                    TermData::NormalForm { args, .. } | TermData::Nominal { args, .. } => {
                        args.first().copied().unwrap_or(TermId::ANY_TYPE)
                    }
                    _ => TermId::ANY_TYPE,
                };
                let mut stmts = SmallVec::<[ExprId; 8]>::new();
                for elem_val in elems {
                    let elem_ty = if list_elem_ty != TermId::ANY_TYPE {
                        list_elem_ty
                    } else if elab.pool().sort(elem_val) == Sort::Type {
                        TermId::TYPE
                    } else {
                        TermId::ANY_TYPE
                    };
                    elab.locals.push_scope();
                    let saved_clause_len = elab.clause_scope.len();
                    let mut init_stmts = SmallVec::<[ExprId; 4]>::new();
                    bind_comptime_pat_locals(
                        exec,
                        elab,
                        file,
                        elem_val,
                        elem_ty,
                        pat_id,
                        range,
                        &mut init_stmts,
                    );
                    let body_res = elaborate_inline_for_body(exec, elab, file, body);
                    elab.locals.pop_scope();
                    elab.clause_scope.truncate(saved_clause_len);
                    let (b_e, _) = body_res?;
                    if init_stmts.is_empty() {
                        stmts.push(b_e);
                    } else {
                        stmts.push(elab.body.emit_block(&init_stmts, b_e, void_ty, range));
                    }
                }
                return Ok((
                    elab.body.emit_block(&stmts, ExprId::NONE, void_ty, range),
                    void_ty,
                ));
            }
        }
    }

    // Case 3: Inside a comptime body (e.g. `pure comptime fn enumerate(self)` with
    // `inline for index in 0..count` where `count = self.length()` is a dynamic comptime
    // variable), emit a real comptime loop via `elaborate_for_impl` so `ComptimeVm` iterates
    // over the dynamic comptime range/iterator instead of binding the pattern once to the raw range.
    if elab.modal.contains(UnitModalFlags::IN_COMPTIME)
        && !matches!(
            &file.expr(iter_id).kind,
            OwnedExprKind::TakeTupleIndexed(_) | OwnedExprKind::TakeTupleEnumerate(_)
        )
    {
        return elaborate_for_impl(
            exec,
            elab,
            file,
            u32::MAX,
            None,
            pat_id,
            None,
            iter_id,
            body,
            false,
            span,
        );
    }

    // Fallback (open/parametric `inline for` in unspecialized check mode): elaborate iter & body once.
    let prev_sym_fb = elab.in_symbolic_inline_fallback;
    elab.in_symbolic_inline_fallback = true;
    let (iter_e, iter_ty) = match elaborate_expr(exec, elab, file, iter_id, None) {
        Ok(v) => v,
        Err(e) => {
            elab.in_symbolic_inline_fallback = prev_sym_fb;
            return Err(e);
        }
    };
    let elem_ty = match elab.pool().view(iter_ty.core) {
        TermData::Nominal { args, .. } | TermData::NormalForm { args, .. } => args
            .first()
            .copied()
            .map(TypeRef::from_closed)
            .unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE)),
        TermData::Tuple(ts) => ts
            .first()
            .copied()
            .map(TypeRef::from_closed)
            .unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE)),
        _ => TypeRef::from_closed(TermId::ANY_TYPE),
    };
    elab.locals.push_scope();
    let el_pat = match elaborate_pattern(exec, elab, file, pat_id, elem_ty, false) {
        Ok(p) => p,
        Err(e) => {
            elab.locals.pop_scope();
            elab.in_symbolic_inline_fallback = prev_sym_fb;
            return Err(e);
        }
    };
    let bind_e = elab.body.emit_let_pattern(
        el_pat.pat_id,
        iter_e,
        ExprId::NONE,
        ExprId::NONE,
        void_ty,
        range,
    );
    let body_res = elaborate_inline_for_body(exec, elab, file, body);
    elab.locals.pop_scope();
    elab.in_symbolic_inline_fallback = prev_sym_fb;
    let (b_e, _) = body_res?;
    Ok((
        elab.body.emit_block(&[bind_e], b_e, void_ty, range),
        void_ty,
    ))
}

#[allow(clippy::too_many_arguments)]
fn elaborate_for_expr(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    for_local_id: u32,
    for_label: Option<&str>,
    pat_id: OwnedPatId,
    guard_opt: Option<OwnedExprId>,
    iter_id: OwnedExprId,
    body: &OwnedBlock,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    elaborate_for_impl(
        exec,
        elab,
        file,
        for_local_id,
        for_label,
        pat_id,
        guard_opt,
        iter_id,
        InlineForBody::Block(body),
        true,
        span,
    )
}

fn for_body_has_const_decl(file: &OwnedFileHir, expr_id: OwnedExprId, depth: u32) -> bool {
    if expr_id.is_none() || depth > 24 {
        return false;
    }
    match &file.expr(expr_id).kind {
        OwnedExprKind::Let(decl) if decl.comptime => true,
        OwnedExprKind::Semi(inner) => for_body_has_const_decl(file, *inner, depth + 1),
        OwnedExprKind::Block(blk) => {
            blk.stmts
                .iter()
                .any(|&s| for_body_has_const_decl(file, s, depth + 1))
                || blk
                    .expr
                    .is_some_and(|e| for_body_has_const_decl(file, e, depth + 1))
        }
        OwnedExprKind::If(_, then_blk, else_opt) => {
            then_blk
                .stmts
                .iter()
                .any(|&s| for_body_has_const_decl(file, s, depth + 1))
                || then_blk
                    .expr
                    .is_some_and(|e| for_body_has_const_decl(file, e, depth + 1))
                || else_opt.is_some_and(|e| for_body_has_const_decl(file, e, depth + 1))
        }
        OwnedExprKind::When(arms) => arms
            .iter()
            .any(|a| for_body_has_const_decl(file, a.body, depth + 1)),
        OwnedExprKind::Match(_, arms) => arms
            .iter()
            .any(|a| for_body_has_const_decl(file, a.body, depth + 1)),
        OwnedExprKind::For { body, .. } | OwnedExprKind::Loop(body) => {
            body.stmts
                .iter()
                .any(|&s| for_body_has_const_decl(file, s, depth + 1))
                || body
                    .expr
                    .is_some_and(|e| for_body_has_const_decl(file, e, depth + 1))
        }
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn elaborate_for_impl(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    for_local_id: u32,
    for_label: Option<&str>,
    pat_id: OwnedPatId,
    guard_opt: Option<OwnedExprId>,
    iter_id: OwnedExprId,
    body: InlineForBody<'_>,
    allow_comptime_unroll: bool,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    // In `comptime` context, regular `for` handles heterogeneous `'tuple_indexed` /
    // `'tuple_enumerate` iteration and elaboration-time unrolled `const`-bearing ranges directly
    // (since `inline for` is disallowed inside `comptime`).
    if allow_comptime_unroll
        && elab.modal.contains(UnitModalFlags::IN_COMPTIME)
        && guard_opt.is_none()
    {
        let is_tuple_view = matches!(
            &file.expr(iter_id).kind,
            OwnedExprKind::TakeTupleIndexed(_) | OwnedExprKind::TakeTupleEnumerate(_)
        );
        let is_const_unroll_range = matches!(
            &file.expr(iter_id).kind,
            OwnedExprKind::Range {
                start: Some(_),
                end: Some(_),
                ..
            }
        ) && match body {
            InlineForBody::Expr(eid) => for_body_has_const_decl(file, eid, 0),
            InlineForBody::Block(blk) => {
                blk.stmts
                    .iter()
                    .any(|&s| for_body_has_const_decl(file, s, 0))
                    || blk
                        .expr
                        .is_some_and(|e| for_body_has_const_decl(file, e, 0))
            }
        };
        if is_tuple_view || is_const_unroll_range {
            return elaborate_inline_for_impl(exec, elab, file, pat_id, iter_id, body, span);
        }
    }

    let range = UnitElab::to_range(span);
    let void_ty = TypeRef::from_closed(TermId::VOID);
    let bool_ty = TypeRef::from_closed(TermId::BOOL);
    let body_local_id = if for_local_id != u32::MAX {
        for_local_id
    } else {
        match body {
            InlineForBody::Block(blk) => blk.local_id,
            InlineForBody::Expr(_) => u32::MAX,
        }
    };
    let loop_label_sym = for_label.map(|s| elab.intern_sym(s));
    elab.body.header.flags |= BodyFlags::HAS_LOOPS;

    // Fast path: `for pat in start..end { body }` (or `start..=end`).
    if let OwnedExprKind::Range {
        start: Some(s_id),
        end: Some(e_id),
        inclusive,
    } = &file.expr(iter_id).kind
    {
        let start_is_plain_int = matches!(
            &file.expr(*s_id).kind,
            OwnedExprKind::Lit(OwnedLit::Integer(_))
        );
        let (start_e, end_e, idx_ty) = if start_is_plain_int {
            let (ee, ty) = elaborate_expr(exec, elab, file, *e_id, None)?;
            let (se, _) = elaborate_expr(exec, elab, file, *s_id, Some(ty))?;
            (se, ee, ty)
        } else {
            let (se, ty) = elaborate_expr(exec, elab, file, *s_id, None)?;
            let (ee, _) = elaborate_expr(exec, elab, file, *e_id, Some(ty))?;
            (se, ee, ty)
        };
        let idx_loc = elab.alloc_local(idx_ty, LocalSlotFlags::SYNTHETIC, u32::MAX, OptSymId::NONE);
        let end_loc = elab.alloc_local(
            idx_ty,
            LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
            u32::MAX,
            OptSymId::NONE,
        );
        let label_local = elab.alloc_local(
            void_ty,
            LocalSlotFlags::LOOP_LABEL | LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
            body_local_id,
            OptSymId::NONE,
        );
        let init_idx = elab.body.emit_let(idx_loc, start_e, void_ty, range);
        let init_end = elab.body.emit_let(end_loc, end_e, void_ty, range);

        // Inside loop:
        // if !(idx < end) { break; }
        // let cur = idx;
        // idx = idx + 1;
        // let pat = cur;
        // [if guard] { body }
        let cur_idx_r = elab.body.emit_local(idx_loc, idx_ty, range);
        let end_r = elab.body.emit_local(end_loc, idx_ty, range);
        let cmp_op = if *inclusive {
            IntegerOp::LessEqual
        } else {
            IntegerOp::Less
        };
        let in_bounds = elab
            .body
            .emit_int_binary(cmp_op, cur_idx_r, end_r, bool_ty, range);
        let done_cond = elab.body.emit_not(in_bounds, bool_ty, range);
        let brk = elab
            .body
            .emit_break(label_local, TypeRef::from_closed(TermId::NEVER), range);
        let check_break = elab
            .body
            .emit_if(done_cond, brk, ExprId::NONE, void_ty, range);

        let cur_val_r = elab.body.emit_local(idx_loc, idx_ty, range);
        let one_e = if is_unsigned_int_type(elab.pool(), idx_ty.core) {
            elab.body.emit_lit_u64(1, idx_ty, range)
        } else {
            elab.body.emit_lit_i64(1, idx_ty, range)
        };
        let cur_val_r2 = elab.body.emit_local(idx_loc, idx_ty, range);
        let next_val = elab
            .body
            .emit_int_binary(IntegerOp::Add, cur_val_r2, one_e, idx_ty, range);
        let step_idx = elab
            .body
            .emit_assign(idx_loc, &[], next_val, void_ty, range);

        elab.locals.push_scope();
        let el_pat = elaborate_pattern(exec, elab, file, pat_id, idx_ty, false)?;
        let bind_e = elab.body.emit_let_pattern(
            el_pat.pat_id,
            cur_val_r,
            ExprId::NONE,
            ExprId::NONE,
            void_ty,
            range,
        );
        elab.control.push(ControlFrame {
            label: loop_label_sym,
            hir_label: (body_local_id != u32::MAX).then_some(body_local_id),
            loop_local: label_local,
            expected_break_ty: Some(void_ty),
            is_loop: true,
        });
        let body_res = elaborate_inline_for_body(exec, elab, file, body);
        let guard_res = match guard_opt {
            Some(g) => Some(elaborate_expr(exec, elab, file, g, Some(bool_ty))?.0),
            None => None,
        };
        elab.control.pop();
        elab.locals.pop_scope();
        let (body_e, _) = body_res?;
        let guarded_body = match guard_res {
            Some(g_e) => elab.body.emit_if(g_e, body_e, ExprId::NONE, void_ty, range),
            None => body_e,
        };
        let loop_body = elab.body.emit_block(
            &[check_break, bind_e, step_idx],
            guarded_body,
            void_ty,
            range,
        );
        let loop_e = elab.body.emit_loop(label_local, loop_body, void_ty, range);
        return Ok((
            elab.body
                .emit_block(&[init_idx, init_end], loop_e, void_ty, range),
            void_ty,
        ));
    }

    // General iterator loop: `var it = iter; loop { match it.next() { v? => ..., null => break } }`.
    let (iter_e, iter_ty) = elaborate_expr(exec, elab, file, iter_id, None)?;
    let it_loc = elab.alloc_local(iter_ty, LocalSlotFlags::SYNTHETIC, u32::MAX, OptSymId::NONE);
    let init_it = elab.body.emit_let(it_loc, iter_e, void_ty, range);
    let label_local = elab.alloc_local(
        void_ty,
        LocalSlotFlags::LOOP_LABEL | LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
        body_local_id,
        OptSymId::NONE,
    );
    // Builtin comptime `meta.List<Elem>` indexed iteration (`for elem in list`).
    if let TermData::NormalForm { head, args, .. } = elab.pool().view(iter_ty.core)
        && exec.comptime_services.normal_form_role(head)
            == Some(semantic_pool::NormalFormRole::List)
    {
        let elem_core = args.first().copied().unwrap_or(TermId::ANY_TYPE);
        let elem_ty = TypeRef::new(elem_core, iter_ty.env);
        let idx_ty = TypeRef::from_closed(TermId::INTEGER);
        let zero_e = elab.body.emit_lit_i64(0, idx_ty, range);
        let idx_loc = elab.alloc_local(idx_ty, LocalSlotFlags::SYNTHETIC, u32::MAX, OptSymId::NONE);
        let init_idx = elab.body.emit_let(idx_loc, zero_e, void_ty, range);
        let it_len_ref = elab.body.emit_local(it_loc, iter_ty, range);
        let len_e = elab.body.emit_intrinsic(
            DeclId(0),
            comptime_vm::comptime_intrinsic::LIST_LEN,
            None,
            &[it_len_ref],
            idx_ty,
            range,
        );
        let len_loc = elab.alloc_local(
            idx_ty,
            LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
            u32::MAX,
            OptSymId::NONE,
        );
        let init_len = elab.body.emit_let(len_loc, len_e, void_ty, range);

        let cur_idx_r = elab.body.emit_local(idx_loc, idx_ty, range);
        let len_r = elab.body.emit_local(len_loc, idx_ty, range);
        let in_bounds =
            elab.body
                .emit_int_binary(IntegerOp::Less, cur_idx_r, len_r, bool_ty, range);
        let done_cond = elab.body.emit_not(in_bounds, bool_ty, range);
        let brk = elab
            .body
            .emit_break(label_local, TypeRef::from_closed(TermId::NEVER), range);
        let check_break = elab
            .body
            .emit_if(done_cond, brk, ExprId::NONE, void_ty, range);

        let it_get_ref = elab.body.emit_local(it_loc, iter_ty, range);
        let cur_idx_get = elab.body.emit_local(idx_loc, idx_ty, range);
        let elem_e = elab.body.emit_binary(
            body_ir::RawOp::TYPE_LIST_INDEX,
            it_get_ref,
            cur_idx_get,
            elem_ty,
            range,
        );
        let one_e = elab.body.emit_lit_i64(1, idx_ty, range);
        let cur_idx_step = elab.body.emit_local(idx_loc, idx_ty, range);
        let next_idx =
            elab.body
                .emit_int_binary(IntegerOp::Add, cur_idx_step, one_e, idx_ty, range);
        let step_idx = elab
            .body
            .emit_assign(idx_loc, &[], next_idx, void_ty, range);

        elab.locals.push_scope();
        let el_pat = elaborate_pattern(exec, elab, file, pat_id, elem_ty, false)?;
        let bind_e = elab.body.emit_let_pattern(
            el_pat.pat_id,
            elem_e,
            ExprId::NONE,
            ExprId::NONE,
            void_ty,
            range,
        );
        elab.control.push(ControlFrame {
            label: loop_label_sym,
            hir_label: (body_local_id != u32::MAX).then_some(body_local_id),
            loop_local: label_local,
            expected_break_ty: Some(void_ty),
            is_loop: true,
        });
        let body_res = elaborate_inline_for_body(exec, elab, file, body);
        let guard_res = match guard_opt {
            Some(g) => Some(elaborate_expr(exec, elab, file, g, Some(bool_ty))?.0),
            None => None,
        };
        elab.control.pop();
        elab.locals.pop_scope();
        let (body_e, _) = body_res?;
        let guarded_body = match guard_res {
            Some(g_e) => elab.body.emit_if(g_e, body_e, ExprId::NONE, void_ty, range),
            None => body_e,
        };
        let loop_body = elab.body.emit_block(
            &[check_break, bind_e, step_idx],
            guarded_body,
            void_ty,
            range,
        );
        let loop_e = elab.body.emit_loop(label_local, loop_body, void_ty, range);
        return Ok((
            elab.body
                .emit_block(&[init_it, init_idx, init_len], loop_e, void_ty, range),
            void_ty,
        ));
    }
    let next_sym = elab.intern_sym("next");
    let recv_inf = elab.inf.frozen(iter_ty);
    let next_decl = resolve_inherent_members(elab.pt, &elab.inf, recv_inf, next_sym)
        .first()
        .copied()
        .or_else(|| find_trait_method_for_receiver(exec, elab, recv_inf, next_sym));

    if let Some(next_m) = next_decl {
        let it_ref = elab.body.emit_local(it_loc, iter_ty, range);
        let (adapted_recv, adapted_ty) =
            adapt_method_receiver(exec, elab, next_m, it_ref, iter_ty, range);
        let (next_call_e, next_ret_ty) = finish_decl_call(
            exec,
            elab,
            file,
            next_m,
            vec![(adapted_recv, adapted_ty)],
            &[],
            &[],
            None,
            span,
        )?;
        let item_ty = match elab.pool().view(next_ret_ty.core) {
            TermData::Optional(inner) => TypeRef::new(inner, next_ret_ty.env),
            _ => TypeRef::from_closed(TermId::ANY_TYPE),
        };
        elab.locals.push_scope();
        let el_pat = elaborate_pattern(exec, elab, file, pat_id, item_ty, false)?;
        let some_pat = elab.body.pat_optional_present(el_pat.pat_id, range);
        elab.control.push(ControlFrame {
            label: loop_label_sym,
            hir_label: (body_local_id != u32::MAX).then_some(body_local_id),
            loop_local: label_local,
            expected_break_ty: Some(void_ty),
            is_loop: true,
        });
        let body_res = elaborate_inline_for_body(exec, elab, file, body);
        let guard_res = match guard_opt {
            Some(g) => Some(elaborate_expr(exec, elab, file, g, Some(bool_ty))?.0),
            None => None,
        };
        elab.control.pop();
        elab.locals.pop_scope();
        let (body_e, _) = body_res?;
        let guarded_body = match guard_res {
            Some(g_e) => elab.body.emit_if(g_e, body_e, ExprId::NONE, void_ty, range),
            None => body_e,
        };
        let none_pat = elab.body.pat_optional_absent(range);
        let brk = elab
            .body
            .emit_break(label_local, TypeRef::from_closed(TermId::NEVER), range);
        let arms = [
            MatchArmRef {
                pattern: some_pat,
                guard: ExprId::NONE,
                body: guarded_body,
            },
            MatchArmRef {
                pattern: none_pat,
                guard: ExprId::NONE,
                body: brk,
            },
        ];
        let match_e = elab.body.emit_match(
            next_call_e,
            body_ir::MatchPlanIdx::NONE,
            &arms,
            void_ty,
            range,
        );
        let loop_e = elab.body.emit_loop(label_local, match_e, void_ty, range);
        return Ok((
            elab.body.emit_block(&[init_it], loop_e, void_ty, range),
            void_ty,
        ));
    }

    // Fallback when iterator type is unresolved/parametric.
    elab.locals.push_scope();
    let el_pat = elaborate_pattern(
        exec,
        elab,
        file,
        pat_id,
        TypeRef::from_closed(TermId::ANY_TYPE),
        false,
    )?;
    let it_ref = elab.body.emit_local(it_loc, iter_ty, range);
    let bind_e = elab.body.emit_let_pattern(
        el_pat.pat_id,
        it_ref,
        ExprId::NONE,
        ExprId::NONE,
        void_ty,
        range,
    );
    let (body_e, _) = elaborate_inline_for_body(exec, elab, file, body)?;
    elab.locals.pop_scope();
    Ok((
        elab.body
            .emit_block(&[init_it, bind_e], body_e, void_ty, range),
        void_ty,
    ))
}

/// Record a type equality/inequality proposition into `elab.ptc`, and when equating a
/// definition-side `Rigid` type parameter to a concrete/refined type, refine any lexical
/// locals currently typed as that `Rigid` parameter for the active branch scope!
/// Apply scoped type-pattern occurrence typing for symbolic `inline if T is do { ... }` arms:
/// - Single type patterns (`'u8`) refine `T == u8` inside the arm.
/// - Generic type patterns (`'Wrap<U>`) bind each unbound pattern variable `U` to a fresh
///   `Rigid` type parameter (never `ANY_TYPE`), refine `T == Wrap<U>`, and pop cleanly on exit.
/// - Disjunction patterns (`'u8 or 'u16`) intentionally do NOT narrow `T` to any single branch.
fn apply_symbolic_type_pat_refinement(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    scrut_type_term: TermId,
    pat_id: OwnedPatId,
    arm_idx: u32,
    span: SourceSpan,
) {
    if pat_id.is_none() {
        return;
    }
    match &file.pat(pat_id).kind {
        OwnedPatternKind::Wild | OwnedPatternKind::Or(_) => {
            // Wildcard and disjunction patterns (`'u8 or 'u16`) do not establish a single
            // equality `T == ConcreteType`.
        }
        OwnedPatternKind::Comptime(ty_expr) | OwnedPatternKind::Const(ty_expr) => {
            let scope = current_type_scope(elab);
            if let Ok(pat_ty) = eval_type_expr(exec, elab.pt, file, *ty_expr, &scope) {
                if pat_ty != TermId::ANY_TYPE && elab.pool().sort(pat_ty) == Sort::Type {
                    assume_type_equality_refinement(
                        elab,
                        scrut_type_term,
                        pat_ty,
                        true,
                        span,
                        "type pattern arm",
                    );
                }
            }
        }
        OwnedPatternKind::NormalForm { head, args } => {
            let Some(head_decl) = resolve_expr_to_decl(elab.pt, file, *head) else {
                return;
            };
            let mut pat_args: SmallVec<[TermId; 4]> = SmallVec::with_capacity(args.len());
            for (arg_idx, (_, ap)) in args.iter().enumerate() {
                let ap_pat = file.pat(*ap);
                match &ap_pat.kind {
                    OwnedPatternKind::Binding { name, .. } => {
                        let sym = elab.intern_sym(name);
                        let synth_id = elab
                            .owner_decl
                            .0
                            .wrapping_mul(4096)
                            .wrapping_add(2048)
                            .wrapping_add(arm_idx.wrapping_mul(32))
                            .wrapping_add(arg_idx as u32 + 1);
                        let rigid_u = elab.pool().intern_term(
                            elab.tid(),
                            &TermKey::Rigid {
                                decl: DeclId(synth_id),
                                sort: Sort::Type,
                            },
                        );
                        elab.clause_scope.push((sym, None, rigid_u, TermId::TYPE));
                        elab.rigid_param_spans.push((rigid_u, sym, ap_pat.span));
                        let loc = elab.alloc_local(
                            TypeRef::from_closed(TermId::TYPE),
                            LocalSlotFlags::IMMUTABLE | LocalSlotFlags::COMPTIME,
                            ap_pat.local_id,
                            OptSymId::some(sym),
                        );
                        elab.locals.extra_mut(loc).comptime_const_val = Some(rigid_u);
                        pat_args.push(rigid_u);
                    }
                    OwnedPatternKind::Comptime(e) | OwnedPatternKind::Const(e) => {
                        let scope = current_type_scope(elab);
                        let t = eval_type_expr(exec, elab.pt, file, *e, &scope)
                            .unwrap_or(TermId::ANY_TYPE);
                        pat_args.push(t);
                    }
                    _ => pat_args.push(TermId::ANY_TYPE),
                }
            }
            let pat_ty = crate::sigs::resolve_decl_as_type(exec, elab.pt, head_decl, &pat_args)
                .unwrap_or(TermId::ANY_TYPE);
            if pat_ty != TermId::ANY_TYPE {
                assume_type_equality_refinement(
                    elab,
                    scrut_type_term,
                    pat_ty,
                    true,
                    span,
                    "type pattern arm",
                );
            }
        }
        _ => {}
    }
}

fn assume_type_equality_refinement(
    elab: &mut UnitElab<'_, '_, '_>,
    lt: TermId,
    rt: TermId,
    eq_branch: bool,
    cond_span: SourceSpan,
    branch_label: &'static str,
) {
    if lt == TermId::ANY_TYPE
        || rt == TermId::ANY_TYPE
        || elab.pool().sort(lt) != Sort::Type
        || elab.pool().sort(rt) != Sort::Type
    {
        return;
    }
    let lhs = TypeRef::from_closed(lt);
    let rhs = TypeRef::from_closed(rt);
    elab.active_refinements
        .push(crate::unit_elab::RefinementOrigin {
            lhs: lt,
            rhs: rt,
            eq_branch,
            cond_span,
            branch_label,
        });
    if eq_branch {
        elab.ptc.assume(Formula::type_eq(lhs, rhs));
        let pair = match (elab.pool().view(lt), elab.pool().view(rt)) {
            (TermData::Rigid { .. }, other) if !matches!(other, TermData::Rigid { .. }) => {
                Some((lt, rt))
            }
            (other, TermData::Rigid { .. }) if !matches!(other, TermData::Rigid { .. }) => {
                Some((rt, lt))
            }
            _ => None,
        };
        if let Some((rigid_t, concrete_t)) = pair {
            let mut to_refine: SmallVec<[(LocalIdx, TypeRef); 4]> = SmallVec::new();
            for li in 0..elab.locals.slots.len() {
                let loc = LocalIdx(li as u32);
                let cur_ty = elab.current_local_ty(loc);
                if cur_ty.core == rigid_t {
                    to_refine.push((loc, TypeRef::new(concrete_t, cur_ty.env)));
                }
            }
            for (loc, refined) in to_refine {
                elab.refine_local_type(loc, refined);
            }
        }
    } else {
        elab.ptc.assume(Formula::type_neq(lhs, rhs));
    }
}

/// Push occurrence-typing refinements derived from `cond_id` (`truth == true` for `then`,
/// `truth == false` for `else`/negated prior arm) into `elab.ptc` and `elab.occurrence_facts`.
fn apply_occurrence_refinement(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    cond_id: OwnedExprId,
    truth: bool,
) {
    if cond_id.is_none() {
        return;
    }
    match &file.expr(cond_id).kind {
        OwnedExprKind::Unary(OwnedUnOp::Not, inner) => {
            apply_occurrence_refinement(exec, elab, file, *inner, !truth);
        }
        OwnedExprKind::Binary(OwnedBinOp::And, l, r) => {
            if truth {
                apply_occurrence_refinement(exec, elab, file, *l, true);
                apply_occurrence_refinement(exec, elab, file, *r, true);
            }
        }
        OwnedExprKind::Binary(OwnedBinOp::Or, l, r) => {
            if !truth {
                apply_occurrence_refinement(exec, elab, file, *l, false);
                apply_occurrence_refinement(exec, elab, file, *r, false);
            }
        }
        OwnedExprKind::Binary(OwnedBinOp::Eq | OwnedBinOp::Ne, l, r) => {
            let eq_branch = matches!(
                file.expr(cond_id).kind,
                OwnedExprKind::Binary(OwnedBinOp::Eq, _, _)
            ) == truth;
            // Case 1: `x != null` / `x == null` refines optional local `x: ?T` to `T`!
            let try_opt_refine = |elab: &mut UnitElab<'_, '_, '_>,
                                  var_expr: OwnedExprId,
                                  other_expr: OwnedExprId| {
                if !matches!(file.expr(other_expr).kind, OwnedExprKind::Null) {
                    return;
                }
                let local = lookup_local_from_expr(elab, file, var_expr);
                if let Some(loc) = local {
                    let cur_ty = elab.current_local_ty(loc);
                    if !eq_branch {
                        // `x != null` -> unwrap `?T` to `T`!
                        if let TermData::Optional(inner) = elab.pool().view(cur_ty.core) {
                            elab.refine_local_type(loc, TypeRef::new(inner, cur_ty.env));
                        }
                    }
                }
            };
            try_opt_refine(elab, *l, *r);
            try_opt_refine(elab, *r, *l);

            // Case 2: Type proposition `T == U` / `T != U` pushed into `LocalPtcStack` + locals!
            let scope = current_type_scope(elab);
            if let (Ok(lt), Ok(rt)) = (
                eval_type_expr(exec, elab.pt, file, *l, &scope),
                eval_type_expr(exec, elab.pt, file, *r, &scope),
            ) {
                let cond_span = file.expr(cond_id).span;
                let branch_label = if truth { "then" } else { "else" };
                assume_type_equality_refinement(elab, lt, rt, eq_branch, cond_span, branch_label);
            }
        }
        OwnedExprKind::TraitBound(subj_expr, trait_expr) => {
            if truth {
                let scope = current_type_scope(elab);
                if let (Ok(subj_ty), Some(trait_decl)) = (
                    eval_type_expr(exec, elab.pt, file, *subj_expr, &scope),
                    resolve_expr_to_decl(elab.pt, file, *trait_expr),
                ) {
                    if subj_ty != TermId::ANY_TYPE && elab.pool().sort(subj_ty) == Sort::Type {
                        elab.ptc.assume_trait(
                            subj_ty,
                            trait_decl,
                            semantic_pool::ExtraSlice::EMPTY,
                        );
                    }
                }
            }
        }
        OwnedExprKind::Application(callee, args) => {
            let pred_name = match &file.expr(*callee).kind {
                OwnedExprKind::Projection(_, name) => Some(name.as_str()),
                OwnedExprKind::Path { segments, .. } => segments.last().map(|s| s.name.as_str()),
                _ => None,
            };
            let Some(pred) = pred_name else {
                return;
            };
            let arg_expr = |idx: usize| -> Option<OwnedExprId> {
                args.get(idx).map(|a| match a {
                    OwnedArg::Positional(e)
                    | OwnedArg::Named(_, e)
                    | OwnedArg::Implicit(e)
                    | OwnedArg::Expand(e)
                    | OwnedArg::PostLambda(e) => *e,
                })
            };
            let scope = current_type_scope(elab);
            if pred == "eq" || pred == "type_eq" {
                if let (Some(a0), Some(a1)) = (arg_expr(0), arg_expr(1)) {
                    if let (Ok(lt), Ok(rt)) = (
                        eval_type_expr(exec, elab.pt, file, a0, &scope),
                        eval_type_expr(exec, elab.pt, file, a1, &scope),
                    ) {
                        let cond_span = file.expr(cond_id).span;
                        let branch_label = if truth { "then" } else { "else" };
                        assume_type_equality_refinement(
                            elab,
                            lt,
                            rt,
                            truth,
                            cond_span,
                            branch_label,
                        );
                    }
                }
            } else {
                use fcu_ptc::TypeKind;
                use semantic_pool::NominalKind;
                let kind = match pred {
                    "is_struct" => Some(TypeKind::Nominal(NominalKind::Struct)),
                    "is_enum" => Some(TypeKind::Nominal(NominalKind::Enum)),
                    "is_newtype" => Some(TypeKind::Nominal(NominalKind::Newtype)),
                    "is_record" | "is_anonymous_record" => Some(TypeKind::Record),
                    "is_tuple" => Some(TypeKind::Tuple),
                    "is_pointer" => Some(TypeKind::Pointer),
                    "is_function" => Some(TypeKind::Function),
                    "is_integer" => Some(TypeKind::Integer),
                    "is_signed_integer" => Some(TypeKind::SignedInteger),
                    "is_unsigned_integer" => Some(TypeKind::UnsignedInteger),
                    "is_float" => Some(TypeKind::FloatingPoint),
                    "is_bool" => Some(TypeKind::Boolean),
                    "is_char" => Some(TypeKind::Char),
                    "is_symbol" => Some(TypeKind::Symbol),
                    _ => None,
                };
                if let (Some(tk), Some(a0)) = (kind, arg_expr(0)) {
                    if let Ok(subj_ty) = eval_type_expr(exec, elab.pt, file, a0, &scope) {
                        if subj_ty != TermId::ANY_TYPE && elab.pool().sort(subj_ty) == Sort::Type {
                            let f = Formula::has_kind(subj_ty, tk);
                            elab.ptc.assume(if truth { f } else { Formula::negate(f) });
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

pub(crate) fn unify_expected(
    elab: &mut UnitElab<'_, '_, '_>,
    found: TypeRef,
    expected: TypeRef,
    span: SourceSpan,
) -> ElabResult<()> {
    if found == expected
        || found.core == TermId::NEVER
        || found.core == TermId::ANY_TYPE
        || expected.core == TermId::ANY_TYPE
    {
        return Ok(());
    }
    // Structural `ANY_TYPE` wildcard inside pointers/optionals (for pre-mono generic bodies
    // where a dependent `const F = meta.structs.FieldType(Self, sym)` inside `inline for`
    // is resolved concretely during monomorphization).
    match (
        elab.pool().view(found.core),
        elab.pool().view(expected.core),
    ) {
        (_, TermData::RefinedTrait { base, .. }) => {
            if base == TermId::ANY_TYPE {
                return Ok(());
            }
            return unify_expected(elab, found, TypeRef::from_closed(base), span);
        }
        (found_v, TermData::NormalForm { head, args, .. })
            if elab
                .pt
                .fcu
                .cold_meta
                .decl_path(head)
                .is_some_and(|p| p == "builtin.Tuple")
                && (found.core == TermId::VOID || matches!(found_v, TermData::Tuple(_))) =>
        {
            let act_elems: SmallVec<[TermId; 8]> = if found.core == TermId::VOID {
                SmallVec::new()
            } else if let TermData::Tuple(es) = found_v {
                es.into_iter().collect()
            } else {
                SmallVec::new()
            };
            let mut exp_elems = SmallVec::<[TermId; 8]>::new();
            if args.len() == 1 {
                if !matches!(elab.pool().view(args[0]), TermData::ValUnit)
                    && !collect_comptime_list_elements(elab.pool(), args[0], &mut exp_elems, 0)
                {
                    exp_elems.push(args[0]);
                }
            } else {
                exp_elems.extend(args.into_iter());
            }
            if act_elems.len() == exp_elems.len() {
                for (&a, &e) in act_elems.iter().zip(exp_elems.iter()) {
                    unify_expected(elab, TypeRef::from_closed(a), TypeRef::from_closed(e), span)?;
                }
                return Ok(());
            }
        }
        (TermData::Pointer(a), TermData::Pointer(b))
        | (TermData::Optional(a), TermData::Optional(b))
            if a == TermId::ANY_TYPE || b == TermId::ANY_TYPE =>
        {
            return Ok(());
        }
        (TermData::Pointer(a), TermData::Optional(opt_inner))
            if a == TermId::ANY_TYPE
                && matches!(elab.pool().view(opt_inner), TermData::Pointer(_)) =>
        {
            return Ok(());
        }
        (
            TermData::CodeExpr {
                context: c1,
                result: r1,
            },
            TermData::CodeExpr {
                context: c2,
                result: r2,
            },
        ) if (r1 == TermId::ANY_TYPE || r2 == TermId::ANY_TYPE)
            && c1.len() == c2.len()
            && c1.iter().zip(c2.iter()).all(|(&(s1, t1), &(s2, t2))| {
                s1 == s2 && (t1 == t2 || t1 == TermId::ANY_TYPE || t2 == TermId::ANY_TYPE)
            }) =>
        {
            return Ok(());
        }
        (TermData::Primitive(Primitive::Void), TermData::NormalForm { head, args, .. })
        | (TermData::NormalForm { head, args, .. }, TermData::Primitive(Primitive::Void))
            if elab.pt.fcu.decls.meta(head).is_some_and(|m| {
                elab.pool().sym_str(m.name) == "Tuple"
                    && elab
                        .pt
                        .fcu
                        .protocols
                        .builtin_implementation_packages
                        .contains(&m.pkg)
            }) =>
        {
            let raw_args: SmallVec<[TermId; 8]> = args.into_iter().collect();
            let is_empty = raw_args.is_empty()
                || (raw_args.len() == 1
                    && match elab.pool().view(raw_args[0]) {
                        TermData::ValListConcat { parts, .. } => parts.is_empty(),
                        TermData::ValTuple(xs) => xs.is_empty(),
                        _ => false,
                    });
            if is_empty {
                return Ok(());
            }
        }
        (TermData::Tuple(es), TermData::NormalForm { head, args, .. })
        | (TermData::NormalForm { head, args, .. }, TermData::Tuple(es))
            if elab.pt.fcu.decls.meta(head).is_some_and(|m| {
                elab.pool().sym_str(m.name) == "Tuple"
                    && elab
                        .pt
                        .fcu
                        .protocols
                        .builtin_implementation_packages
                        .contains(&m.pkg)
            }) =>
        {
            let tup_es: SmallVec<[TermId; 8]> = es.into_iter().collect();
            let raw_args: SmallVec<[TermId; 8]> = args.into_iter().collect();
            let nf_es: SmallVec<[TermId; 8]> = if raw_args.len() == 1 {
                match elab.pool().view(raw_args[0]) {
                    TermData::ValListConcat { parts, .. } => parts.into_iter().collect(),
                    TermData::ValTuple(xs) => xs.into_iter().collect(),
                    _ => raw_args,
                }
            } else {
                raw_args
            };
            if tup_es.len() == nf_es.len() {
                let (fnd_es, exp_es) = match elab.pool().view(found.core) {
                    TermData::Tuple(_) => (&tup_es, &nf_es),
                    _ => (&nf_es, &tup_es),
                };
                let cp = elab.begin_attempt(AttemptMode::Probe);
                let mut all_ok = true;
                for (&fe, &ee) in fnd_es.iter().zip(exp_es.iter()) {
                    if fe != ee
                        && fe != TermId::ANY_TYPE
                        && ee != TermId::ANY_TYPE
                        && unify_expected(
                            elab,
                            TypeRef::new(fe, found.env),
                            TypeRef::new(ee, expected.env),
                            span,
                        )
                        .is_err()
                    {
                        all_ok = false;
                        break;
                    }
                }
                elab.rollback_attempt(cp, all_ok);
                if all_ok {
                    return Ok(());
                }
            }
            if nf_es.is_empty()
                || nf_es.iter().any(|&a| {
                    a == TermId::ANY_TYPE
                        || matches!(
                            elab.pool().view(a),
                            TermData::ComptimeCall { .. }
                                | TermData::AssociatedType { .. }
                                | TermData::FieldType { .. }
                                | TermData::Bound { .. }
                                | TermData::Rigid { .. }
                        )
                })
            {
                return Ok(());
            }
        }
        // Empty-environment elimination: non-capturing closure `Closure { environment: [], sig }`
        // is compatible with plain `fn(...)` target when their signatures match; capturing
        // closures are rejected against plain `fn(...)` targets.
        (
            TermData::Closure {
                environment,
                signature,
            },
            TermData::Function { .. } | TermData::PureFunction(_) | TermData::UnsafeFunction(_),
        ) if environment.is_empty() => {
            let exp_sig = match elab.pool().view(expected.core) {
                TermData::PureFunction(inner) | TermData::UnsafeFunction(inner) => inner,
                _ => expected.core,
            };
            let fnd_sig = match elab.pool().view(signature) {
                TermData::PureFunction(inner) | TermData::UnsafeFunction(inner) => inner,
                _ => signature,
            };
            if fnd_sig == exp_sig {
                return Ok(());
            }
            let cp = elab.begin_attempt(AttemptMode::Probe);
            let ok = unify_expected(
                elab,
                TypeRef::new(fnd_sig, found.env),
                TypeRef::new(exp_sig, expected.env),
                span,
            )
            .is_ok();
            elab.rollback_attempt(cp, ok);
            if ok {
                return Ok(());
            }
        }
        (
            TermData::Closure { environment, .. },
            TermData::Function { .. } | TermData::PureFunction(_) | TermData::UnsafeFunction(_),
        ) if !environment.is_empty() => {
            let diag = elab.emit_error(
                span,
                Some(2260),
                "capturing closure cannot be passed to plain `fn(...)` type; use an environment-parameterized closure type `%c fn(...)` with `c: Type.vars.Closure`",
            );
            return Err(ElabError::Failed(diag));
        }
        // Environment-parameterized closure type `%c fn(...)` accepts any closure or plain function
        // whose call signature matches `exp_sig`, while concrete closure contexts (`%{a: i32} fn(...)`)
        // must also match capture count and capture types.
        (
            TermData::Closure {
                environment: fnd_env,
                signature: fnd_sig,
            },
            TermData::ContextualClosure {
                context: exp_ctx,
                signature: exp_sig,
            },
        ) => {
            let exp_env_opt: Option<SmallVec<[TermId; 4]>> = match elab.pool().view(exp_ctx) {
                TermData::ClosureContextValue(tys) | TermData::Tuple(tys) => {
                    Some(tys.into_iter().collect())
                }
                TermData::ValRecord(fields) | TermData::Record(fields) => {
                    Some(fields.into_iter().map(|(_, ty)| ty).collect())
                }
                _ => None,
            };
            if let Some(exp_env) = exp_env_opt {
                if fnd_env.len() != exp_env.len() {
                    let diag = elab.emit_error(
                        span,
                        Some(2260),
                        format!(
                            "closure capture count mismatch: expected {} capture(s), found {}",
                            exp_env.len(),
                            fnd_env.len()
                        ),
                    );
                    return Err(ElabError::Failed(diag));
                }
                for (idx, (&cap_ty, &exp_cap_ty)) in fnd_env.iter().zip(exp_env.iter()).enumerate()
                {
                    if cap_ty != TermId::ANY_TYPE
                        && exp_cap_ty != TermId::ANY_TYPE
                        && !matches!(
                            elab.pool().view(exp_cap_ty),
                            TermData::Bound { .. } | TermData::Rigid { .. }
                        )
                        && cap_ty != exp_cap_ty
                    {
                        let exp_s = elab.format_term(exp_cap_ty);
                        let got_s = elab.format_term(cap_ty);
                        let diag = elab.emit_error(
                            span,
                            Some(2202),
                            format!(
                                "closure capture #{idx} type mismatch: expected `{exp_s}`, found `{got_s}`"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
            }
            return unify_expected(
                elab,
                TypeRef::new(fnd_sig, found.env),
                TypeRef::new(exp_sig, expected.env),
                span,
            );
        }
        (
            TermData::ContextualClosure {
                context: fnd_ctx,
                signature: fnd_sig,
            },
            TermData::ContextualClosure {
                context: exp_ctx,
                signature: exp_sig,
            },
        ) => {
            if let (Some(fnd_env), Some(exp_env)) = (
                match elab.pool().view(fnd_ctx) {
                    TermData::ClosureContextValue(tys) | TermData::Tuple(tys) => {
                        Some(tys.into_iter().collect::<SmallVec<[TermId; 4]>>())
                    }
                    TermData::ValRecord(fields) | TermData::Record(fields) => {
                        Some(fields.into_iter().map(|(_, ty)| ty).collect())
                    }
                    _ => None,
                },
                match elab.pool().view(exp_ctx) {
                    TermData::ClosureContextValue(tys) | TermData::Tuple(tys) => {
                        Some(tys.into_iter().collect::<SmallVec<[TermId; 4]>>())
                    }
                    TermData::ValRecord(fields) | TermData::Record(fields) => {
                        Some(fields.into_iter().map(|(_, ty)| ty).collect())
                    }
                    _ => None,
                },
            ) {
                if fnd_env.len() != exp_env.len() {
                    let diag = elab.emit_error(
                        span,
                        Some(2260),
                        format!(
                            "closure capture count mismatch: expected {} capture(s), found {}",
                            exp_env.len(),
                            fnd_env.len()
                        ),
                    );
                    return Err(ElabError::Failed(diag));
                }
                for (idx, (&cap_ty, &exp_cap_ty)) in fnd_env.iter().zip(exp_env.iter()).enumerate()
                {
                    if cap_ty != TermId::ANY_TYPE
                        && exp_cap_ty != TermId::ANY_TYPE
                        && !matches!(
                            elab.pool().view(exp_cap_ty),
                            TermData::Bound { .. } | TermData::Rigid { .. }
                        )
                        && cap_ty != exp_cap_ty
                    {
                        let exp_s = elab.format_term(exp_cap_ty);
                        let got_s = elab.format_term(cap_ty);
                        let diag = elab.emit_error(
                            span,
                            Some(2202),
                            format!(
                                "closure capture #{idx} type mismatch: expected `{exp_s}`, found `{got_s}`"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
            }
            return unify_expected(
                elab,
                TypeRef::new(fnd_sig, found.env),
                TypeRef::new(exp_sig, expected.env),
                span,
            );
        }
        (
            TermData::Function { .. } | TermData::PureFunction(_) | TermData::UnsafeFunction(_),
            TermData::ContextualClosure {
                signature: exp_sig, ..
            },
        ) => {
            let fnd_sig = match elab.pool().view(found.core) {
                TermData::PureFunction(inner) | TermData::UnsafeFunction(inner) => inner,
                _ => found.core,
            };
            let exp_inner = match elab.pool().view(exp_sig) {
                TermData::PureFunction(inner) | TermData::UnsafeFunction(inner) => inner,
                _ => exp_sig,
            };
            return unify_expected(
                elab,
                TypeRef::new(fnd_sig, found.env),
                TypeRef::new(exp_inner, expected.env),
                span,
            );
        }
        // `pure fn(...)` is a subtype of plain `fn(...)`.
        (TermData::PureFunction(inner), TermData::Function { .. }) => {
            return unify_expected(elab, TypeRef::new(inner, found.env), expected, span);
        }
        // `^attrs.abi(A) fn(...)` is assignable to `^attrs.abi(A) unsafe fn(...)` with matching ABI & variadic flag.
        (
            TermData::AbiFunction {
                abi: a1,
                variadic: v1,
                inner: i1,
            },
            TermData::AbiFunction {
                abi: a2,
                variadic: v2,
                inner: i2,
            },
        ) if a1 == a2 && v1 == v2 => {
            let fnd_inner = match elab.pool().view(i1) {
                TermData::PureFunction(inner) => inner,
                _ => i1,
            };
            let exp_inner = match elab.pool().view(i2) {
                TermData::UnsafeFunction(inner) => {
                    if matches!(elab.pool().view(fnd_inner), TermData::UnsafeFunction(_)) {
                        i2
                    } else {
                        inner
                    }
                }
                _ => i2,
            };
            return unify_expected(
                elab,
                TypeRef::new(fnd_inner, found.env),
                TypeRef::new(exp_inner, expected.env),
                span,
            );
        }
        // Inside comptime contexts, closures and function values unify with `comptime fn(...)`
        // when their underlying signatures match.
        (
            TermData::Function { .. } | TermData::PureFunction(_) | TermData::Closure { .. },
            TermData::ComptimeFunction(exp_inner),
        ) if elab.modal.contains(UnitModalFlags::IN_COMPTIME)
            || matches!(
                elab.body.header.phase(),
                Some(body_ir::FunctionPhase::Comptime | body_ir::FunctionPhase::NormalForm)
            ) =>
        {
            let fnd_sig = match elab.pool().view(found.core) {
                TermData::Closure { signature, .. } => signature,
                TermData::PureFunction(inner) => inner,
                _ => found.core,
            };
            return unify_expected(
                elab,
                TypeRef::new(fnd_sig, found.env),
                TypeRef::new(exp_inner, expected.env),
                span,
            );
        }
        _ => {}
    }
    // Unwrap `Lift(inner)` transparency and strip stale envs from hole-free closed cores.
    let strip_closed_env = |tr: TypeRef| -> TypeRef {
        if tr.env != fcu::RuntimeEnvId::EMPTY && !term_contains_hole(elab.pool(), tr.core, 0) {
            TypeRef::from_closed(tr.core)
        } else {
            tr
        }
    };
    let found_unwrapped = strip_closed_env(match elab.pool().view(found.core) {
        TermData::Lift(inner) => TypeRef::new(inner, found.env),
        _ => found,
    });
    let expected_unwrapped = strip_closed_env(match elab.pool().view(expected.core) {
        TermData::Lift(inner) => TypeRef::new(inner, expected.env),
        _ => expected,
    });
    if found_unwrapped == expected_unwrapped {
        return Ok(());
    }
    // Unreduced parametric associated types (e.g. `BitsResult<range>`, `WidthResult<W>` in
    // unspecialized `derive fn` methods) reduce concretely at instantiation time.
    let is_unreduced_assoc = |mut t: TermId| -> bool {
        for _ in 0..4 {
            match elab.pool().view(t) {
                TermData::AssociatedType { .. } | TermData::FieldType { .. } => return true,
                TermData::Nominal { decl, .. } | TermData::NormalForm { head: decl, .. } => {
                    return elab.pt.fcu.decls.meta(decl).is_some_and(|m| {
                        matches!(m.kind, DeclKind::AssocType | DeclKind::AssocConst)
                    });
                }
                TermData::Optional(inner)
                | TermData::Pointer(inner)
                | TermData::ErrorResult { result: inner, .. }
                | TermData::DeferredErrorResult { result: inner, .. } => t = inner,
                _ => return false,
            }
        }
        false
    };
    if is_unreduced_assoc(found.core) || is_unreduced_assoc(expected.core) {
        return Ok(());
    }
    // Pairwise function-signature unification so unreduced `AssociatedType`s inside parameter
    // or return types (e.g. `fn(ComptimeListIterator<T>.'Item) -> bool` vs `fn(T) -> bool`)
    // benefit from `unify_expected`'s structural rules.
    if let (
        TermData::Function {
            params: fp,
            result: fr,
        },
        TermData::Function {
            params: ep,
            result: er,
        },
    ) = (
        elab.pool().view(found_unwrapped.core),
        elab.pool().view(expected_unwrapped.core),
    ) {
        if fp.len() == ep.len() {
            let f_params: SmallVec<[TermId; 8]> = fp.iter().map(|p| p.ty).collect();
            let e_params: SmallVec<[TermId; 8]> = ep.iter().map(|p| p.ty).collect();
            let cp = elab.begin_attempt(AttemptMode::Probe);
            let mut ok = true;
            for (&fpt, &ept) in f_params.iter().zip(e_params.iter()) {
                if unify_expected(
                    elab,
                    TypeRef::new(fpt, found_unwrapped.env),
                    TypeRef::new(ept, expected_unwrapped.env),
                    span,
                )
                .is_err()
                {
                    ok = false;
                    break;
                }
            }
            if ok
                && unify_expected(
                    elab,
                    TypeRef::new(fr, found_unwrapped.env),
                    TypeRef::new(er, expected_unwrapped.env),
                    span,
                )
                .is_err()
            {
                ok = false;
            }
            elab.rollback_attempt(cp, ok);
            if ok {
                return Ok(());
            }
        }
    }
    // `Object` (`TermId::OBJECT`) and `Type.vars.Any` are Flurry's structural top / wildcard types.
    if expected_unwrapped.core == TermId::OBJECT {
        return Ok(());
    }
    if let TermData::FieldType { field, .. } = elab.pool().view(expected_unwrapped.core) {
        if let TermData::ValSymbol(fsym) = elab.pool().view(field) {
            if elab.pool().sym_str(fsym) == "Any" {
                return Ok(());
            }
        }
    }
    // Normalize unreduced `TupleAppend` terms (including inside `Nominal`, `ErrorResult`,
    // `Optional`, `Pointer`, `Tuple`, e.g. `FastAcc<TupleAppend<Tuple<>, String>>` -> `FastAcc<(String)>`).
    fn flatten_tuple_append_rec(
        fcu: &fcu::Fcu,
        tid: fcu::ThreadId,
        orig: TermId,
        depth: u32,
    ) -> TermId {
        if depth > 16 {
            return orig;
        }
        let pool = &fcu.pool;
        match pool.view(orig) {
            TermData::TupleAppend { .. } => {
                let mut t = orig;
                let mut rev_elems: SmallVec<[TermId; 8]> = SmallVec::new();
                for _ in 0..32 {
                    match pool.view(t) {
                        TermData::TupleAppend { tuple, element } => {
                            rev_elems.push(flatten_tuple_append_rec(fcu, tid, element, depth + 1));
                            t = tuple;
                        }
                        TermData::Tuple(es) => {
                            let mut out: SmallVec<[TermId; 8]> = es
                                .into_iter()
                                .map(|e| flatten_tuple_append_rec(fcu, tid, e, depth + 1))
                                .collect();
                            out.extend(rev_elems.into_iter().rev());
                            return pool.intern_term(tid, &TermKey::Tuple(&out));
                        }
                        TermData::Primitive(Primitive::Void | Primitive::Unit) => {
                            let out: SmallVec<[TermId; 8]> = rev_elems.into_iter().rev().collect();
                            return pool.intern_term(tid, &TermKey::Tuple(&out));
                        }
                        TermData::NormalForm { head, args, .. }
                            if fcu
                                .decls
                                .meta(head)
                                .is_some_and(|m| pool.sym_str(m.name) == "Tuple") =>
                        {
                            let raw_args: SmallVec<[TermId; 8]> = args.into_iter().collect();
                            let mut out: SmallVec<[TermId; 8]> = if raw_args.len() == 1 {
                                match pool.view(raw_args[0]) {
                                    TermData::ValUnit => SmallVec::new(),
                                    TermData::ValListConcat { parts, .. } => {
                                        parts.into_iter().collect()
                                    }
                                    TermData::ValTuple(xs) => xs.into_iter().collect(),
                                    _ => raw_args,
                                }
                            } else {
                                raw_args
                            };
                            out.extend(rev_elems.into_iter().rev());
                            return pool.intern_term(tid, &TermKey::Tuple(&out));
                        }
                        _ => return orig,
                    }
                }
                orig
            }
            TermData::Nominal { decl, args } => {
                let raw: SmallVec<[TermId; 4]> = args.into_iter().collect();
                let mut changed = false;
                let mut mapped: SmallVec<[TermId; 4]> = SmallVec::with_capacity(raw.len());
                for a in raw {
                    let na = flatten_tuple_append_rec(fcu, tid, a, depth + 1);
                    changed |= na != a;
                    mapped.push(na);
                }
                if changed {
                    pool.intern_term(
                        tid,
                        &TermKey::Nominal {
                            decl,
                            args: &mapped,
                        },
                    )
                } else {
                    orig
                }
            }
            TermData::ErrorResult { errors, result } => {
                let nres = flatten_tuple_append_rec(fcu, tid, result, depth + 1);
                if nres != result {
                    let errs: SmallVec<[TermId; 4]> = errors.into_iter().collect();
                    pool.intern_term(
                        tid,
                        &TermKey::ErrorResult {
                            errors: &errs,
                            result: nres,
                        },
                    )
                } else {
                    orig
                }
            }
            TermData::Optional(inner) => {
                let ni = flatten_tuple_append_rec(fcu, tid, inner, depth + 1);
                if ni != inner {
                    pool.intern_term(tid, &TermKey::Optional(ni))
                } else {
                    orig
                }
            }
            TermData::Pointer(inner) => {
                let ni = flatten_tuple_append_rec(fcu, tid, inner, depth + 1);
                if ni != inner {
                    pool.intern_term(tid, &TermKey::Pointer(ni))
                } else {
                    orig
                }
            }
            TermData::Tuple(elems) => {
                let raw: SmallVec<[TermId; 8]> = elems.into_iter().collect();
                let mut changed = false;
                let mut mapped: SmallVec<[TermId; 8]> = SmallVec::with_capacity(raw.len());
                for e in raw {
                    let ne = flatten_tuple_append_rec(fcu, tid, e, depth + 1);
                    changed |= ne != e;
                    mapped.push(ne);
                }
                if changed {
                    pool.intern_term(tid, &TermKey::Tuple(&mapped))
                } else {
                    orig
                }
            }
            _ => orig,
        }
    }
    let found_unwrapped = TypeRef::new(
        flatten_tuple_append_rec(elab.pt.fcu, elab.tid(), found_unwrapped.core, 0),
        found_unwrapped.env,
    );
    let expected_unwrapped = TypeRef::new(
        flatten_tuple_append_rec(elab.pt.fcu, elab.tid(), expected_unwrapped.core, 0),
        expected_unwrapped.env,
    );
    if found_unwrapped == expected_unwrapped {
        return Ok(());
    }
    // In `outcomes` / `spec` clauses, any `AsCell`-implementing type (`*T`, `str`, `?T` with `T :- AsCell`,
    // or spec-mode `AsCell` subjects) coerces implicitly to `MemoryView`.
    if expected_unwrapped.core == TermId::MEMORY_VIEW
        && (matches!(
            elab.pool().view(found_unwrapped.core),
            TermData::Pointer(_) | TermData::Primitive(semantic_pool::Primitive::Str)
        ) || elab.body.header.safety() == Some(SafetyLevel::Spec))
    {
        return Ok(());
    }
    // Parametric deferred error rows (`!DecideAllocErr(allocator) T`) whose error row still depends
    // on a symbolic `Rigid`/`Bound` parameter accept either `T` or `!E T` whose value matches `T`
    // (concrete instantiations are reduced via `normalize_deferred_error_result` and checked strictly).
    if let TermData::DeferredErrorResult {
        result: exp_res, ..
    } = elab.pool().view(expected_unwrapped.core)
    {
        let exp_inner = TypeRef::new(exp_res, expected_unwrapped.env);
        let cp = elab.begin_attempt(AttemptMode::Probe);
        let ok = unify_expected(elab, found_unwrapped, exp_inner, span).is_ok();
        elab.rollback_attempt(cp, ok);
        if ok {
            return Ok(());
        }
        let fnd_inner = match elab.pool().view(found_unwrapped.core) {
            TermData::ErrorResult { result, .. } | TermData::DeferredErrorResult { result, .. } => {
                TypeRef::new(result, found_unwrapped.env)
            }
            _ => found_unwrapped,
        };
        if fnd_inner != found_unwrapped {
            let cp = elab.begin_attempt(AttemptMode::Probe);
            let ok = unify_expected(elab, fnd_inner, exp_inner, span).is_ok();
            elab.rollback_attempt(cp, ok);
            if ok {
                return Ok(());
            }
        }
    }
    if let TermData::DeferredErrorResult {
        result: fnd_res, ..
    } = elab.pool().view(found_unwrapped.core)
    {
        let fnd_inner = TypeRef::new(fnd_res, found_unwrapped.env);
        let cp = elab.begin_attempt(AttemptMode::Probe);
        let ok = unify_expected(elab, fnd_inner, expected_unwrapped, span).is_ok();
        elab.rollback_attempt(cp, ok);
        if ok {
            return Ok(());
        }
    }

    let try_unify = |elab: &mut UnitElab<'_, '_, '_>, exp_tr: TypeRef, fnd_tr: TypeRef| {
        let e_inf = elab.inf.frozen(exp_tr);
        let f_inf = elab.inf.frozen(fnd_tr);
        let pool = elab.pool();
        let tid = elab.tid();
        let mut world = FcuPtcWorld::new(elab.pt.fcu);
        let mut ptc_adapter = FcuPtcAdapter::new(&elab.ptc, &mut world, tid);
        let mut budget = TyBudget::default();
        unify_with_ptc(
            &mut elab.inf,
            pool,
            tid,
            e_inf,
            f_inf,
            &mut ptc_adapter,
            UnifyOptions::default(),
            &mut budget,
        )
    };

    match try_unify(elab, expected_unwrapped, found_unwrapped) {
        Ok(()) => Ok(()),
        Err(_err) => {
            // Recursive structural unification inside `Optional` (e.g. `?(K, V)` vs `?Tuple<K, V>`).
            if let (TermData::Optional(exp_in), TermData::Optional(fnd_in)) = (
                elab.pool().view(expected_unwrapped.core),
                elab.pool().view(found_unwrapped.core),
            ) {
                let cp = elab.begin_attempt(AttemptMode::Probe);
                let ok = unify_expected(
                    elab,
                    TypeRef::new(fnd_in, found_unwrapped.env),
                    TypeRef::new(exp_in, expected_unwrapped.env),
                    span,
                )
                .is_ok();
                elab.rollback_attempt(cp, ok);
                if ok {
                    return Ok(());
                }
            }
            // Flurry error-row subtyping (`!E1 R1 <: !E2 R2` whenever `E1 ⊆ E2` and `R1 <: R2`,
            // e.g. `![SerializeErr] void` widens into `![AllocErr, SerializeErr] void`).
            if let (
                TermData::ErrorResult {
                    errors: exp_errs,
                    result: exp_res,
                },
                TermData::ErrorResult {
                    errors: fnd_errs,
                    result: fnd_res,
                },
            ) = (
                elab.pool().view(expected_unwrapped.core),
                elab.pool().view(found_unwrapped.core),
            ) {
                let exp_has_deferred = matches!(
                    elab.pool().view(exp_res),
                    TermData::DeferredErrorResult { .. }
                );
                if exp_has_deferred || fnd_errs.iter().all(|fe| exp_errs.contains(fe)) {
                    let eff_exp_res = match elab.pool().view(exp_res) {
                        TermData::DeferredErrorResult { result, .. } => result,
                        _ => exp_res,
                    };
                    let cp = elab.begin_attempt(AttemptMode::Probe);
                    let ok = unify_expected(
                        elab,
                        TypeRef::new(fnd_res, found_unwrapped.env),
                        TypeRef::new(eff_exp_res, expected_unwrapped.env),
                        span,
                    )
                    .is_ok();
                    elab.rollback_attempt(cp, ok);
                    if ok {
                        return Ok(());
                    }
                }
            }
            // Flurry implicit value lifting (supports multi-level e.g. `u8 -> ?u8 -> !IoErr ?u8`
            // and `Vec -> !DecideAllocErr(allocator) !SerializeErr Vec`):
            // - `T` lifts implicitly into `?T` (Optional),
            // - `T` lifts implicitly into `!E T` (ErrorResult / DeferredErrorResult),
            // - `T` lifts implicitly into `~Eff T` (Computation).
            let mut cur_exp = expected_unwrapped;
            for _ in 0..4 {
                let next_inner = match elab.pool().view(cur_exp.core) {
                    TermData::Optional(inner) => Some(TypeRef::new(inner, cur_exp.env)),
                    TermData::ErrorResult { result, .. }
                        if !matches!(
                            elab.pool().view(found_unwrapped.core),
                            TermData::ErrorResult { .. }
                        ) =>
                    {
                        Some(TypeRef::new(result, cur_exp.env))
                    }
                    TermData::DeferredErrorResult { result, .. } => {
                        Some(TypeRef::new(result, cur_exp.env))
                    }
                    TermData::Computation { result, .. }
                        if !matches!(
                            elab.pool().view(found_unwrapped.core),
                            TermData::Computation { .. }
                        ) =>
                    {
                        Some(TypeRef::new(result, cur_exp.env))
                    }
                    _ => None,
                };
                let Some(raw_inner_exp) = next_inner else {
                    break;
                };
                let inner_exp = TypeRef::new(
                    flatten_tuple_append_rec(elab.pt.fcu, elab.tid(), raw_inner_exp.core, 0),
                    raw_inner_exp.env,
                );
                if inner_exp == found_unwrapped
                    || try_unify(elab, inner_exp, found_unwrapped).is_ok()
                {
                    return Ok(());
                }
                cur_exp = inner_exp;
            }
            if let TermData::Computation { effects, result } =
                elab.pool().view(found_unwrapped.core)
            {
                let req_decls: SmallVec<[DeclId; 4]> = effects.iter().map(|op| op.decl).collect();
                if !req_decls.is_empty() {
                    check_effect_decls_allowed(elab, &req_decls, span)?;
                }
                let fnd_res = TypeRef::new(result, found_unwrapped.env);
                if fnd_res == expected_unwrapped
                    || try_unify(elab, fnd_res, expected_unwrapped).is_ok()
                {
                    return Ok(());
                }
            }
            if !elab.undo.in_speculative_probe() {
                let mut exp_str = elab.format_type_ref(expected_unwrapped);
                let mut fnd_str = elab.format_type_ref(found_unwrapped);
                if exp_str == fnd_str && expected_unwrapped.core != found_unwrapped.core {
                    let disambig = |t: TermId| -> String {
                        match elab.pool().view(t) {
                            TermData::Nominal { decl, .. }
                            | TermData::NormalForm { head: decl, .. } => {
                                format!(" (def #{})", decl.0)
                            }
                            _ => format!(" (type #{})", t.0),
                        }
                    };
                    exp_str.push_str(&disambig(expected_unwrapped.core));
                    fnd_str.push_str(&disambig(found_unwrapped.core));
                }
                let fnd_core = found_unwrapped.core;
                let exp_core = expected_unwrapped.core;
                let mut notes: Vec<fcu::DiagNote> = Vec::new();

                // 1. Call-site parameter context (`expected `u32` for parameter `x` of `accept_u32``).
                if let Some(ref call_ctx) = elab.active_call_context {
                    let msg = match &call_ctx.param_name {
                        Some(p) => format!(
                            "parameter `{p}` of `{}` expects `{exp_str}`",
                            call_ctx.callee_name
                        ),
                        None => format!(
                            "argument #{} of `{}` expects `{exp_str}`",
                            call_ctx.param_index + 1,
                            call_ctx.callee_name
                        ),
                    };
                    notes.push(fcu::DiagNote {
                        file: call_ctx.callee_file,
                        span: call_ctx.callee_span,
                        message: msg,
                    });
                }

                // 2. Branch-scoped PTC / occurrence-typing provenance:
                //    - Active negative refinement (`else` branch knows `T != u32`)
                //    - Recently exited positive refinement (`then` branch's `T == u32` left scope)
                let pair_matches = |a: TermId, b: TermId| {
                    (a == fnd_core && b == exp_core) || (a == exp_core && b == fnd_core)
                };
                if let Some(neg_origin) = elab
                    .active_refinements
                    .iter()
                    .rev()
                    .find(|o| !o.eq_branch && pair_matches(o.lhs, o.rhs))
                {
                    notes.push(fcu::DiagNote {
                        file: elab.file,
                        span: neg_origin.cond_span,
                        message: format!(
                            "in this `{}` branch, `{fnd_str} != {exp_str}` is known from this condition",
                            neg_origin.branch_label
                        ),
                    });
                } else if let Some(exited_origin) = elab
                    .exited_refinements
                    .iter()
                    .rev()
                    .find(|o| o.eq_branch && pair_matches(o.lhs, o.rhs))
                {
                    notes.push(fcu::DiagNote {
                        file: elab.file,
                        span: exited_origin.cond_span,
                        message: format!(
                            "type refinement `{fnd_str} == {exp_str}` only holds inside the `{}` branch and is no longer in scope here",
                            exited_origin.branch_label
                        ),
                    });
                }

                // 3. Rigid generic parameter declaration provenance (`where T`).
                if matches!(elab.pool().view(fnd_core), TermData::Rigid { .. }) {
                    if let Some(&(_, _, param_span)) = elab
                        .rigid_param_spans
                        .iter()
                        .rev()
                        .find(|&&(t, _, _)| t == fnd_core)
                    {
                        notes.push(fcu::DiagNote {
                            file: elab.file,
                            span: param_span,
                            message: format!(
                                "type parameter `{fnd_str}` is declared here and is not guaranteed to equal `{exp_str}`"
                            ),
                        });
                    }
                } else if matches!(elab.pool().view(exp_core), TermData::Rigid { .. }) {
                    if let Some(&(_, _, param_span)) = elab
                        .rigid_param_spans
                        .iter()
                        .rev()
                        .find(|&&(t, _, _)| t == exp_core)
                    {
                        notes.push(fcu::DiagNote {
                            file: elab.file,
                            span: param_span,
                            message: format!(
                                "type parameter `{exp_str}` is declared here and is not guaranteed to equal `{fnd_str}`"
                            ),
                        });
                    }
                }

                if exp_core == TermId::MEMORY_VIEW {
                    notes.push(fcu::DiagNote {
                        file: elab.file,
                        span: fcu::SourceSpan::DUMMY,
                        message: format!(
                            "help: `{fnd_str}` does not implement `AsCell`; write `<place>'cell` to take its storage slot as a `MemoryView`, or pass a pointer / `spec fn` view"
                        ),
                    });
                }

                let diag = elab.emit_error_with_notes(
                    span,
                    Some(2202),
                    format!("type mismatch: expected `{exp_str}`, found `{fnd_str}`"),
                    notes,
                );
                return Err(ElabError::Failed(diag));
            }
            Err(ElabError::TransitiveFail)
        }
    }
}

/// Evaluate a type expression in `elab` and attach the matching local runtime environment
/// whenever the evaluated `core` term contains runtime `Hole`s (either directly referenced
/// locals in `ty_expr` or carried `ENV_PARAM` slots of the enclosing specialized function).
fn eval_type_expr_to_type_ref(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    ty_expr: OwnedExprId,
    scope: &TypeEvalScope,
) -> ElabResult<TypeRef> {
    if !elab.modal.contains(UnitModalFlags::IN_COMPTIME)
        && !elab.undo.in_speculative_probe()
        && let Some(loc) = lookup_local_from_expr(elab, file, ty_expr)
        && let Some(slot) = elab.locals.get(loc)
        && !slot.flags.contains(LocalSlotFlags::COMPTIME)
    {
        let diag = elab.emit_error(
            file.expr(ty_expr).span,
            Some(2202),
            "runtime variable cannot be used as a static type annotation",
        );
        return Err(ElabError::Failed(diag));
    }
    let core = eval_type_expr(exec, elab.pt, file, ty_expr, scope)?;
    crate::sigs::validate_is_type_term(
        elab.pt,
        file.file_id,
        file.expr(ty_expr).span,
        elab.unit,
        core,
    )?;
    let env = if term_contains_hole(elab.pool(), core, 0) {
        let mut atoms: SmallVec<[RuntimeAtom; 4]> = SmallVec::new();
        let mut ce_hir = SmallVec::<[OwnedExprId; 4]>::new();
        collect_type_expr_runtime_args(exec, elab, file, ty_expr, &mut ce_hir, 0);
        for ce_id in ce_hir {
            let target_e = match &file.expr(ce_id).kind {
                OwnedExprKind::Ref(inner) => *inner,
                _ => ce_id,
            };
            if let Some(loc) = lookup_local_from_expr(elab, file, target_e) {
                let atom = elab
                    .locals
                    .extra(loc)
                    .and_then(|ex| ex.runtime_atom)
                    .unwrap_or_else(|| RuntimeAtom::local(elab.owner_decl.0, loc.0));
                atoms.push(atom);
            }
        }
        if atoms.is_empty() {
            for li in 0..elab.locals.slots.len() {
                let loc = LocalIdx(li as u32);
                if elab.locals.slots[li]
                    .flags
                    .contains(LocalSlotFlags::ENV_PARAM)
                {
                    if let Some(atom) = elab.locals.extra(loc).and_then(|ex| ex.runtime_atom) {
                        if matches!(
                            atom.as_entry(),
                            semantic_pool::RuntimeAtomKind::Local { .. }
                        ) {
                            atoms.push(atom);
                        }
                    }
                }
            }
        }
        if atoms.is_empty() {
            fcu::RuntimeEnvId::EMPTY
        } else {
            elab.intern_runtime_env(&atoms)
        }
    } else {
        fcu::RuntimeEnvId::EMPTY
    };
    Ok(TypeRef::new(core, env))
}

pub(crate) fn term_contains_hole(
    pool: &semantic_pool::SemanticPool,
    term: TermId,
    depth: u32,
) -> bool {
    if term.is_preinterned() || depth > 12 {
        return false;
    }
    match pool.view(term) {
        TermData::Hole { .. } => true,
        TermData::Pointer(t)
        | TermData::Optional(t)
        | TermData::Lift(t)
        | TermData::PureFunction(t)
        | TermData::UnsafeFunction(t)
        | TermData::ComptimeFunction(t)
        | TermData::AbiFunction { inner: t, .. }
        | TermData::NormalFormFunction { inner: t, .. } => term_contains_hole(pool, t, depth + 1),
        TermData::Nominal { args, .. }
        | TermData::NormalForm { args, .. }
        | TermData::TraitObject { args, .. } => {
            args.iter().any(|&a| term_contains_hole(pool, a, depth + 1))
        }
        TermData::Tuple(elems) => elems
            .iter()
            .any(|&e| term_contains_hole(pool, e, depth + 1)),
        TermData::ErrorResult { errors, result } => {
            term_contains_hole(pool, result, depth + 1)
                || errors
                    .iter()
                    .any(|&e| term_contains_hole(pool, e, depth + 1))
        }
        TermData::Computation { result, .. } => term_contains_hole(pool, result, depth + 1),
        _ => false,
    }
}

fn build_lexical_capability_env(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    phase: QueryPhase,
) -> CapabilityEnv {
    let mut caps = CapabilityEnv::new();
    let rigids: SmallVec<[TermId; 8]> = elab.clause_scope.iter().map(|c| c.2).collect();
    if let Ok(owner_sig) = elab.pt.ensure_decl_sig(elab.owner_decl, exec).copied() {
        for cap in fcu_tyres::decode_clauses(elab.pool(), owner_sig.capabilities) {
            if let fcu_tyres::ClauseItem::TraitBound {
                subject,
                trait_id,
                trait_args,
            } = cap
            {
                let inst_subj = if rigids.is_empty() {
                    subject
                } else {
                    subst_term(elab.pool(), elab.tid(), subject, 0, &rigids)
                };
                let inst_args: SmallVec<[TermId; 4]> = trait_args
                    .iter()
                    .map(|&a| {
                        if rigids.is_empty() {
                            a
                        } else {
                            subst_term(elab.pool(), elab.tid(), a, 0, &rigids)
                        }
                    })
                    .collect();
                caps.push(fcu_tyres::TraitGoal::new(
                    TypeRef::from_closed(inst_subj),
                    trait_id,
                    inst_args,
                    phase,
                ));
            }
        }
    }
    caps
}

pub(crate) fn find_trait_method_for_receiver(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    recv_inf: semantic_pool::InferTermId,
    method_sym: fcu::SymId,
) -> Option<DeclId> {
    // Collect traits in lexical scope: current module, parent modules, AND auto-imported builtin
    // preludes (`builtin`, `meta`, `build`, `attrs`, `verification` — per `AGENTS.md` §5, never `std`).
    let mut traits: SmallVec<[DeclId; 32]> = SmallVec::new();
    // 1. Traits explicitly named in the enclosing declaration's `requires` capabilities first.
    if let Ok(owner_sig) = elab.pt.ensure_decl_sig(elab.owner_decl, exec).copied() {
        for cap in fcu_tyres::decode_clauses(elab.pool(), owner_sig.capabilities) {
            if let fcu_tyres::ClauseItem::TraitBound { trait_id, .. } = cap {
                if !traits.contains(&trait_id) {
                    traits.push(trait_id);
                }
            }
        }
    }
    let mut cur_mod = Some(elab.module);
    while let Some(m) = cur_mod {
        elab.pt.fcu.modules.for_each_exported_trait(m, |t| {
            if !traits.contains(&t) {
                traits.push(t);
            }
        });
        cur_mod = elab.pt.fcu.modules.parent(m);
    }
    // Scan all registered modules (package roots AND submodules so `use submod.MyTrait;`
    // resolves traits declared in sibling/nested submodules as well as upstream packages).
    elab.pt.fcu.modules.for_each_all_exported_trait(|t| {
        if !traits.contains(&t) {
            traits.push(t);
        }
    });
    let phase = if elab.modal.contains(UnitModalFlags::IN_COMPTIME) {
        QueryPhase::Comptime
    } else {
        QueryPhase::Runtime
    };
    let caps = build_lexical_capability_env(exec, elab, phase);

    for trait_id in traits {
        let Ok(tr_hdr) = elab.pt.ensure_trait_header(trait_id, exec) else {
            continue;
        };
        let tr_members = decode_decl_slice(elab.pool(), tr_hdr.members);
        if !tr_members.iter().any(|&m| {
            elab.pt
                .fcu
                .decls
                .meta(m)
                .is_some_and(|meta| meta.name == method_sym)
        }) {
            continue;
        }
        let tr_params = decode_param_decls(elab.pool(), tr_hdr.type_params);
        let qctx = ImplQueryContext::new(&elab.local_impl_overlay, &elab.mounted_named_impls);
        let mut world = FcuPtcWorld::new(elab.pt.fcu);
        let mut ptc_adapter = FcuPtcAdapter::new(&elab.ptc, &mut world, elab.tid());
        let mut budget = TyBudget::default();
        // First try 0 trait args (covers non-parameterized traits AND traits with defaulted
        // params like `Eq where .Rhs = Self` where `impl Eq for T` has 0 explicit trait args).
        let mut used_fresh_trait_args = false;
        let mut sel = select_impl_driving(
            elab.pt,
            exec,
            &mut elab.inf,
            &qctx,
            &caps,
            trait_id,
            recv_inf,
            &[],
            phase,
            &mut ptc_adapter,
            &mut budget,
        );
        if matches!(sel, ImplSelection::NotFound) && !tr_params.is_empty() {
            // Parameterized traits with required trait args (`ErrorResultOps<T, E>`,
            // `OptionalOps<T>`, etc.): retry with fresh inference metas for each trait param.
            let mut query_trait_args: SmallVec<[semantic_pool::InferTermId; 4]> =
                SmallVec::with_capacity(tr_params.len());
            for pd in &tr_params {
                let m = elab.fresh_meta(pd.sort, false);
                query_trait_args.push(elab.inf.meta_term(m));
            }
            let qctx2 = ImplQueryContext::new(&elab.local_impl_overlay, &elab.mounted_named_impls);
            let mut world2 = FcuPtcWorld::new(elab.pt.fcu);
            let mut ptc_adapter2 = FcuPtcAdapter::new(&elab.ptc, &mut world2, elab.tid());
            let mut budget2 = TyBudget::default();
            sel = select_impl_driving(
                elab.pt,
                exec,
                &mut elab.inf,
                &qctx2,
                &caps,
                trait_id,
                recv_inf,
                &query_trait_args,
                phase,
                &mut ptc_adapter2,
                &mut budget2,
            );
            used_fresh_trait_args = true;
        }
        let selected_impl = match sel {
            ImplSelection::Selected(s) => Some(s.impl_decl),
            ImplSelection::Pending { .. } if used_fresh_trait_args => {
                // Method-call syntax (`res.contains_err(...)`) leaves parameterized trait args
                // (`ErrorResultOps<T, E>`, `OptionalOps<T>`, etc.) as unconstrained fresh metas,
                // causing `select_impl_driving` to return `Pending` on those metas even when the
                // receiver subject uniquely selects an impl. Match `hdr.subject` directly against
                // `recv_inf` for phase-compatible candidates!
                let head = fcu_tyres::type_head_key_of_infer(&elab.inf, elab.pool(), recv_inf);
                let mut cands = elab.pt.fcu.impl_index.lookup_bucket(trait_id, head);
                if cands.is_empty() {
                    cands = elab.pt.fcu.impl_index.lookup_blankets(trait_id);
                }
                let mut matched = None;
                for impl_decl in cands {
                    let Ok(hdr) = elab.pt.ensure_impl_header(impl_decl, exec) else {
                        continue;
                    };
                    if !phase.satisfied_by(hdr.phase) {
                        continue;
                    }
                    let impl_params = decode_param_decls(elab.pool(), hdr.type_params);
                    let cp = elab.inf.checkpoint();
                    let mut p_metas: SmallVec<[semantic_pool::InferTermId; 4]> =
                        SmallVec::with_capacity(impl_params.len());
                    for ip in &impl_params {
                        let m = elab.fresh_meta(ip.sort, false);
                        p_metas.push(elab.inf.meta_term(m));
                    }
                    let inst_subj = if p_metas.is_empty() {
                        elab.inf.frozen(TypeRef::from_closed(hdr.subject))
                    } else {
                        elab.inf
                            .instantiate(hdr.subject, fcu::RuntimeEnvId::EMPTY, &p_metas)
                    };
                    let pool = elab.pool();
                    let tid = elab.tid();
                    let mut w2 = FcuPtcWorld::new(elab.pt.fcu);
                    let mut p2 = FcuPtcAdapter::new(&elab.ptc, &mut w2, tid);
                    let mut b2 = TyBudget::default();
                    let ok = unify_with_ptc(
                        &mut elab.inf,
                        pool,
                        tid,
                        inst_subj,
                        recv_inf,
                        &mut p2,
                        UnifyOptions::default(),
                        &mut b2,
                    )
                    .is_ok();
                    elab.inf.rollback(cp);
                    if ok {
                        matched = Some(impl_decl);
                        break;
                    }
                }
                matched
            }
            _ => None,
        };
        if let Some(impl_decl) = selected_impl {
            if let Ok(hdr) = elab.pt.ensure_impl_header(impl_decl, exec) {
                // Do NOT let an unconstrained blanket `impl Trait for T` steal a `*T` pointer
                // receiver before the auto-deref loop gets a chance to check specific `impl Trait for T`
                // on the pointee `T` (e.g. `(*i64).encode_json` must select `impl JsonEncode for i64`
                // rather than the blanket `impl JsonEncode for T where T :- Serialize`)!
                if fcu_tyres::type_head_key_of_infer(&elab.inf, elab.pool(), recv_inf)
                    == fcu::TypeHeadKey::pointer()
                    && matches!(
                        elab.pool().view(hdr.subject),
                        TermData::Bound { index: 0, .. }
                    )
                {
                    continue;
                }
                let methods = decode_decl_slice(elab.pool(), hdr.methods);
                for m_decl in methods {
                    if let Some(meta) = elab.pt.fcu.decls.meta(m_decl) {
                        if meta.name == method_sym {
                            return Some(m_decl);
                        }
                    }
                }
            }
            // Fall back to default trait method when the selected impl inherits it.
            for &m_decl in &tr_members {
                if let Some(meta) = elab.pt.fcu.decls.meta(m_decl) {
                    if meta.name == method_sym {
                        return Some(m_decl);
                    }
                }
            }
        }
    }
    None
}

fn extract_runtime_identity_of_expr(
    elab: &UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
    ir_expr: ExprId,
    ty: TypeRef,
) -> TypeRef {
    // Check if this is a canonical `DefaultAllocator.default` global singleton, OR a forwarded
    // `quote .allocator` runtime parameter (`Hole(_, Runtime)` / `Rigid(_, Runtime)`)!
    if let body_ir::ExprView::ComptimeValue(tr) = elab.body.expr_view(ir_expr) {
        if matches!(
            elab.pool().view(tr.core),
            TermData::RuntimeGlobal(_)
                | TermData::Hole {
                    sort: Sort::Runtime,
                    ..
                }
                | TermData::Rigid {
                    sort: Sort::Runtime,
                    ..
                }
        ) {
            return tr;
        }
    }
    // Check if this is `&local` or `local` with a tracked `RuntimeAtom`!
    let target_expr = match &file.expr(expr_id).kind {
        OwnedExprKind::Ref(inner) => *inner,
        _ => expr_id,
    };
    if let Some(loc) = lookup_local_from_expr(elab, file, target_expr) {
        let atom = elab
            .locals
            .extra(loc)
            .and_then(|ex| ex.runtime_atom)
            .unwrap_or_else(|| RuntimeAtom::local(elab.owner_decl.0, loc.0));
        let hole = elab.pool().intern_term(
            elab.tid(),
            &TermKey::Hole {
                index: 0,
                sort: Sort::Runtime,
            },
        );
        let env = elab.intern_runtime_env(&[atom]);
        return TypeRef::new(hole, env);
    }
    ty
}

fn lookup_local_from_expr(
    elab: &UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
) -> Option<LocalIdx> {
    match &file.expr(expr_id).kind {
        OwnedExprKind::ResolvedLocal(name, hid) | OwnedExprKind::ResolvedFnParam(name, hid) => {
            elab.locals.lookup_hir(*hid).or_else(|| {
                let s = elab.intern_sym(name);
                elab.locals.lookup_name(s)
            })
        }
        OwnedExprKind::ResolvedClauseParam(name, _) => {
            let s = elab.intern_sym(name);
            elab.locals.lookup_name(s)
        }
        OwnedExprKind::SelfValue => {
            let s = elab.intern_sym("self");
            elab.locals.lookup_name(s)
        }
        OwnedExprKind::UnresolvedIdent(name) => {
            let s = elab.intern_sym(name);
            elab.locals.lookup_name(s)
        }
        OwnedExprKind::Path { segments, .. } if segments.len() == 1 => {
            let s = elab.intern_sym(&segments[0].name);
            elab.locals.lookup_name(s)
        }
        _ => None,
    }
}

fn record_closure_capture_if_needed(elab: &mut UnitElab<'_, '_, '_>, local: LocalIdx, ty: TypeRef) {
    for frame in &mut elab.captures {
        if local.index() < frame.outer_local_cutoff
            && !frame.captured_locals.iter().any(|&(o, _, _)| o == local)
        {
            frame.captured_locals.push((local, local, ty));
        }
    }
}

fn find_loop_target(elab: &UnitElab<'_, '_, '_>, lbl: &str, tgt: Option<u32>) -> LocalIdx {
    if let Some(hid) = tgt {
        for frame in elab.control.iter().rev() {
            if frame.hir_label == Some(hid) {
                return frame.loop_local;
            }
        }
    }
    if !lbl.is_empty() {
        let sym = elab.intern_sym(lbl);
        for frame in elab.control.iter().rev() {
            if frame.label == Some(sym) {
                return frame.loop_local;
            }
        }
    }
    elab.control
        .iter()
        .rev()
        .find(|f| f.is_loop)
        .map_or(LocalIdx(0), |f| f.loop_local)
}

pub(crate) fn current_type_scope(elab: &UnitElab<'_, '_, '_>) -> TypeEvalScope {
    let mut scope = TypeEvalScope::new();
    for &(sym, def_id, term, dom) in &elab.clause_scope {
        let name = elab.pool().sym_str(sym).to_string();
        let sort = elab.pool().sort(term);
        scope.params.push((name, def_id, term, dom, sort));
    }
    // Also expose `comptime` parameters and `const` locals (e.g. `comptime field: Symbol`,
    // `const F = meta.structs.FieldType(Self, sym)`) to type-level expressions!
    for (idx, slot) in elab.locals.slots.iter().enumerate() {
        let Some(sym) = slot.name.get() else {
            continue;
        };
        let loc = LocalIdx(idx as u32);
        let ct_val = elab
            .locals
            .extra(loc)
            .and_then(|ex| ex.comptime_const_val.or(ex.dep_rigid));
        if let Some(val) = ct_val {
            let name = elab.pool().sym_str(sym).to_string();
            let sort = elab.pool().sort(val);
            scope.params.push((name, None, val, slot.ty.core, sort));
        } else if slot.flags.contains(LocalSlotFlags::PARAM) && slot.is_comptime() {
            let name = elab.pool().sym_str(sym).to_string();
            if !scope.params.iter().any(|p| p.0 == name) {
                let rigid = elab
                    .locals
                    .extra(loc)
                    .and_then(|ex| ex.dep_rigid)
                    .unwrap_or_else(|| {
                        elab.pool().intern_term(
                            elab.tid(),
                            &TermKey::Rigid {
                                decl: DeclId(
                                    elab.owner_decl
                                        .0
                                        .wrapping_mul(1024)
                                        .wrapping_add(512 + idx as u32),
                                ),
                                sort: if slot.ty.core == TermId::TYPE {
                                    Sort::Type
                                } else {
                                    Sort::ComptimeValue
                                },
                            },
                        )
                    });
                let sort = elab.pool().sort(rigid);
                scope.params.push((name, None, rigid, slot.ty.core, sort));
            }
        }
    }
    if let Some(meta) = elab.pt.fcu.decls.meta(elab.owner_decl) {
        if let Some(parent) = meta.parent.get() {
            if let Some(pmeta) = elab.pt.fcu.decls.meta(parent) {
                match pmeta.kind {
                    DeclKind::Impl => {
                        if let Some(imp) = elab.pt.fcu.decls.impls.get(parent.0) {
                            let mut subj = imp.subject;
                            if !elab.clause_scope.is_empty() {
                                let rigids: SmallVec<[TermId; 8]> =
                                    elab.clause_scope.iter().map(|c| c.2).collect();
                                subj = subst_term(elab.pool(), elab.tid(), subj, 0, &rigids);
                            }
                            scope.self_ty = Some(subj);
                        }
                    }
                    DeclKind::Trait => {
                        if let Some(tr) = elab.pt.fcu.decls.traits.get(parent.0) {
                            scope.self_ty = Some(tr.self_param);
                        }
                    }
                    DeclKind::CodeGenerator => {
                        scope.self_ty = elab.clause_scope.first().map(|c| c.2);
                    }
                    DeclKind::Struct | DeclKind::Enum | DeclKind::Newtype => {
                        let self_term = elab.pool().intern_term(
                            elab.tid(),
                            &TermKey::Nominal {
                                decl: parent,
                                args: &[],
                            },
                        );
                        scope.self_ty = Some(self_term);
                    }
                    _ => {}
                }
            }
        }
    }
    scope
}

fn is_type_level_expr(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
) -> bool {
    match &file.expr(expr_id).kind {
        OwnedExprKind::TySelf
        | OwnedExprKind::TyPtr(_)
        | OwnedExprKind::TyOptional(_)
        | OwnedExprKind::TyTraitObject(_)
        | OwnedExprKind::LiftType(_)
        | OwnedExprKind::TyFn { .. }
        | OwnedExprKind::TyFnArrow(..)
        | OwnedExprKind::ErrorQualifiedType(..)
        | OwnedExprKind::EffectQualifiedType(..) => true,
        OwnedExprKind::Builtin(b) => crate::ingest::builtin_name_to_primitive(b).is_some(),
        OwnedExprKind::UnresolvedIdent(name) => {
            if name == "Self" || crate::ingest::builtin_name_to_primitive(name).is_some() {
                return true;
            }
            let sym = elab.intern_sym(name);
            if elab.clause_scope.iter().any(|&(s, _, term, dom)| {
                s == sym
                    && !matches!(elab.pool().view(dom), TermData::Lift(_))
                    && (dom == TermId::TYPE || elab.pool().sort(term) == Sort::Type)
            }) {
                return true;
            }
            if let Some(decl) = lookup_module_or_prelude_export(elab.pt, elab.module, elab.pkg, sym)
            {
                return is_type_level_decl(exec, elab, decl);
            }
            false
        }
        OwnedExprKind::ResolvedLocal(name, hid) | OwnedExprKind::ResolvedFnParam(name, hid) => {
            let sym = elab.intern_sym(name);
            let Some(loc) = elab
                .locals
                .lookup_hir(*hid)
                .filter(|&l| {
                    elab.locals
                        .get(l)
                        .and_then(|s| s.name.get())
                        .is_none_or(|n| n == sym)
                })
                .or_else(|| elab.locals.lookup_name(sym))
            else {
                return false;
            };
            elab.current_local_ty(loc).core == TermId::TYPE
        }
        OwnedExprKind::ResolvedClauseParam(name, def_id) => {
            // A clause param whose domain is `Type` (e.g. `T.foo()`) is type-level;
            // a runtime `quote` env parameter (`alloc: lift *A`) is ALWAYS a runtime value!
            let sym = elab.intern_sym(name);
            if elab.locals.lookup_name(sym).is_some_and(|l| {
                elab.locals
                    .get(l)
                    .is_some_and(|s| s.flags.contains(LocalSlotFlags::ENV_PARAM))
            }) {
                return false;
            }
            elab.clause_scope.iter().any(|&(s, did, term, dom)| {
                (did == Some(*def_id) || s == sym)
                    && !matches!(elab.pool().view(dom), TermData::Lift(_))
                    && (dom == TermId::TYPE || elab.pool().sort(term) == Sort::Type)
            })
        }
        OwnedExprKind::ResolvedDef { def_id, .. } => {
            if let Some(decl) = file.resolve_def(def_id.0, def_id.1) {
                is_type_level_decl(exec, elab, decl)
            } else {
                false
            }
        }
        OwnedExprKind::Path { segments, res } => {
            if let Some((p, i)) = res {
                if let Some(decl) = file.resolve_def(*p, *i) {
                    return is_type_level_decl(exec, elab, decl);
                }
            }
            segments.last().is_some_and(|s| {
                s.name == "Self" || crate::ingest::builtin_name_to_primitive(&s.name).is_some()
            })
        }
        OwnedExprKind::NFApplication(head, _) => is_type_level_expr(exec, elab, file, *head),
        OwnedExprKind::Application(head, _) => {
            // `StructName { field: val }` and `Newtype(val)` are value-level construction
            // expressions, NOT type-level expressions! Only applications of type-producing
            // normal-form heads / `const` type constructors are type-level.
            let inner_head = match &file.expr(*head).kind {
                OwnedExprKind::NFApplication(h, _) => *h,
                _ => *head,
            };
            let head_decl = match &file.expr(inner_head).kind {
                OwnedExprKind::ResolvedDef { def_id, .. } => file.resolve_def(def_id.0, def_id.1),
                OwnedExprKind::Path {
                    res: Some((p, i)), ..
                } => file.resolve_def(*p, *i),
                _ => None,
            };
            if let Some(d) = head_decl {
                if let Some(m) = elab.pt.fcu.decls.meta(d) {
                    if matches!(
                        m.kind,
                        DeclKind::Struct
                            | DeclKind::SyntheticStruct
                            | DeclKind::Enum
                            | DeclKind::SyntheticEnum
                            | DeclKind::Newtype
                            | DeclKind::TypeAlias
                    ) {
                        return false;
                    }
                }
            }
            is_type_level_expr(exec, elab, file, *head)
        }
        _ => false,
    }
}

fn is_type_level_decl(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    decl: DeclId,
) -> bool {
    let Some(m) = elab.pt.fcu.decls.meta(decl) else {
        return false;
    };
    match m.kind {
        DeclKind::Struct
        | DeclKind::SyntheticStruct
        | DeclKind::Enum
        | DeclKind::SyntheticEnum
        | DeclKind::Newtype
        | DeclKind::TypeAlias
        | DeclKind::Trait
        | DeclKind::AssocType
        | DeclKind::NormalFormHead => true,
        DeclKind::Const => {
            if elab.pt.fcu.decls.sigs.get(decl.0).is_some_and(|s| {
                let mut cur = s.sig;
                for _ in 0..4 {
                    match elab.pool().view(cur) {
                        TermData::PureFunction(i)
                        | TermData::ComptimeFunction(i)
                        | TermData::NormalFormFunction { inner: i, .. } => cur = i,
                        TermData::Function { result, .. } => return result == TermId::TYPE,
                        _ => return cur == TermId::TYPE,
                    }
                }
                false
            }) {
                return true;
            }
            if let Ok(cv) = elab.pt.ensure_const_val(decl, exec) {
                return cv.ty == TermId::TYPE || elab.pool().sort(cv.val) == Sort::Type;
            }
            false
        }
        _ => false,
    }
}

fn try_eval_type_receiver(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
) -> ElabResult<Option<TermId>> {
    if !is_type_level_expr(exec, elab, file, expr_id) {
        return Ok(None);
    }
    let scope = current_type_scope(elab);
    let ty = eval_type_expr(exec, elab.pt, file, expr_id, &scope)?;
    Ok(Some(ty))
}

fn adapt_method_receiver(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    method_decl: DeclId,
    recv_e: ExprId,
    recv_ty: TypeRef,
    range: body_ir::SourceRange,
) -> (ExprId, TypeRef) {
    let Ok(sig_data) = elab.pt.ensure_decl_sig(method_decl, exec) else {
        return (recv_e, recv_ty);
    };
    let (param_tys, _) = extract_callable_sig(elab.pool(), sig_data.sig);
    let Some(&expected_self) = param_tys.first() else {
        return (recv_e, recv_ty);
    };
    let count_ptr_depth = |mut t: TermId| -> usize {
        let mut d = 0usize;
        while let TermData::Pointer(inner) = elab.pool().view(t) {
            d += 1;
            t = inner;
        }
        d
    };
    let expected_depth = count_ptr_depth(expected_self);
    let mut actual_depth = count_ptr_depth(recv_ty.core);
    if expected_depth > actual_depth {
        // Auto-ref receiver (`x.mut_method()` -> `(&x).mut_method()`,
        // and `self.field.mut_method()` unwraps `ReadPtr(PtrField)` directly!).
        let ptr_core = elab
            .pool()
            .intern_term(elab.tid(), &TermKey::Pointer(recv_ty.core));
        let ptr_ty = TypeRef::new(ptr_core, recv_ty.env);
        if let body_ir::ExprView::ReadPtr(base_ptr) = elab.body.expr_view(recv_e) {
            return (base_ptr, ptr_ty);
        }
        let addr_e = elab.body.emit_address_of(recv_e, ptr_ty, range);
        (addr_e, ptr_ty)
    } else if actual_depth > expected_depth {
        // Auto-deref receiver (`ptr.value_method()` -> `(*ptr).value_method()`,
        // `pp.value_method()` on `**T` -> `(**pp).value_method()`, `pp.mut_method()` -> `(*pp).mut_method()`).
        let mut cur_e = recv_e;
        let mut cur_ty = recv_ty;
        while actual_depth > expected_depth {
            let TermData::Pointer(inner) = elab.pool().view(cur_ty.core) else {
                break;
            };
            let inner_ty = TypeRef::new(inner, cur_ty.env);
            cur_e = elab.body.emit_read_ptr(cur_e, inner_ty, range);
            cur_ty = inner_ty;
            actual_depth -= 1;
        }
        (cur_e, cur_ty)
    } else {
        (recv_e, recv_ty)
    }
}

/// C default argument promotions for trailing variadic arguments passed to C-ABI `...` functions:
/// - `f32` -> `f64`
/// - `i8` / `i16` -> `i32`
/// - `bool` / `u8` / `u16` -> `u32` (zero-extended 32-bit int)
/// - unconstrained `Integer` literal -> `i32`, unconstrained `Float` literal -> `f64`
fn promote_c_variadic_arg(
    elab: &mut UnitElab<'_, '_, '_>,
    arg_e: ExprId,
    arg_ty: TypeRef,
    range: SourceRange,
) -> (ExprId, TypeRef) {
    let promoted_core = match elab.pool().view(arg_ty.core) {
        TermData::Primitive(Primitive::F32 | Primitive::Float) => Some(TermId::F64),
        TermData::Primitive(Primitive::I8 | Primitive::I16 | Primitive::Integer) => {
            Some(TermId::I32)
        }
        TermData::Primitive(Primitive::Bool | Primitive::U8 | Primitive::U16) => Some(TermId::U32),
        _ => None,
    };
    if let Some(target_core) = promoted_core {
        let target_ty = TypeRef::from_closed(target_core);
        let conv = elab.body.emit_unary_conv(
            body_ir::UnaryConvOp::PrimitiveConvert,
            arg_e,
            target_ty,
            range,
        );
        (conv, target_ty)
    } else {
        (arg_e, arg_ty)
    }
}

fn extract_callable_sig(
    pool: &semantic_pool::SemanticPool,
    sig: TermId,
) -> (SmallVec<[TermId; 8]>, TermId) {
    let mut cur = sig;
    loop {
        match pool.view(cur) {
            TermData::PureFunction(inner)
            | TermData::UnsafeFunction(inner)
            | TermData::ComptimeFunction(inner)
            | TermData::AbiFunction { inner, .. }
            | TermData::NormalFormFunction { inner, .. } => cur = inner,
            TermData::Closure { signature, .. } | TermData::ContextualClosure { signature, .. } => {
                cur = signature
            }
            TermData::Function { params, result } => {
                return (params.iter().map(|p| p.ty).collect(), result);
            }
            _ => return (SmallVec::new(), cur),
        }
    }
}

/// Select the best matching inherent member from `candidates` for `subject_ty`:
/// 1. Exact subject match (`impl Mask<4>` over `impl Mask<2>`, `impl BitVec<8>` over `impl BitVec<1>`).
/// 2. Parametric/generic impl block (`impl Mask<N>` for `Mask<4>`).
/// 3. Fallback to first candidate.
fn select_inherent_member(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    candidates: &[DeclId],
    subject_ty: TermId,
) -> Option<DeclId> {
    if candidates.len() <= 1 {
        return candidates.first().copied();
    }
    let mut generic_fallback: Option<DeclId> = None;
    for &cand in candidates {
        let Some(parent_impl) = elab.pt.fcu.decls.meta(cand).and_then(|m| m.parent.get()) else {
            continue;
        };
        if let Ok(hdr) = elab.pt.ensure_impl_header(parent_impl, exec).copied() {
            if hdr.subject == subject_ty {
                return Some(cand);
            }
            if generic_fallback.is_none()
                && term_contains_symbolic_binder(elab.pool(), hdr.subject, 0)
            {
                generic_fallback = Some(cand);
            }
        }
    }
    generic_fallback.or_else(|| candidates.first().copied())
}

fn is_integer_type(pool: &semantic_pool::SemanticPool, ty: TermId) -> bool {
    matches!(
        pool.view(ty),
        TermData::Primitive(
            Primitive::Integer
                | Primitive::I8
                | Primitive::I16
                | Primitive::I32
                | Primitive::I64
                | Primitive::I128
                | Primitive::U8
                | Primitive::U16
                | Primitive::U32
                | Primitive::U64
                | Primitive::U128
                | Primitive::Isize
                | Primitive::Usize
        )
    )
}

fn is_unsigned_int_type(pool: &semantic_pool::SemanticPool, ty: TermId) -> bool {
    matches!(
        pool.view(ty),
        TermData::Primitive(
            Primitive::U8
                | Primitive::U16
                | Primitive::U32
                | Primitive::U64
                | Primitive::U128
                | Primitive::Usize
        )
    )
}

fn is_float_type(pool: &semantic_pool::SemanticPool, ty: TermId) -> bool {
    matches!(
        pool.view(ty),
        TermData::Primitive(
            Primitive::Float | Primitive::F16 | Primitive::Bf16 | Primitive::F32 | Primitive::F64
        )
    )
}

fn is_closed_concrete_term(pool: &semantic_pool::SemanticPool, t: TermId) -> bool {
    is_closed_concrete_term_rec(pool, t, 0)
}

fn is_closed_concrete_term_rec(pool: &semantic_pool::SemanticPool, t: TermId, depth: u32) -> bool {
    if depth > 16 || t == TermId::ANY_TYPE {
        return false;
    }
    match pool.view(t) {
        TermData::Primitive(_)
        | TermData::ValBool(_)
        | TermData::ValChar(_)
        | TermData::ValInt(_)
        | TermData::ValFloat32(_)
        | TermData::ValFloat64(_)
        | TermData::ValString(_)
        | TermData::ValSymbol(_)
        | TermData::ValUnit
        | TermData::RuntimeGlobal(_) => true,
        TermData::Nominal { args, .. } | TermData::NormalForm { args, .. } => args
            .into_iter()
            .all(|a| is_closed_concrete_term_rec(pool, a, depth + 1)),
        TermData::Pointer(inner) | TermData::Optional(inner) | TermData::Lift(inner) => {
            is_closed_concrete_term_rec(pool, inner, depth + 1)
        }
        TermData::Tuple(elems) | TermData::ValTuple(elems) => elems
            .into_iter()
            .all(|e| is_closed_concrete_term_rec(pool, e, depth + 1)),
        _ => false,
    }
}

fn find_member_in_trait_hierarchy(
    exec: &FcuElabExecutor,
    pt: &mut fcu::PerThread<'_>,
    trait_decl: DeclId,
    method_sym: fcu::SymId,
    depth: u32,
) -> Option<DeclId> {
    if depth > 8 {
        return None;
    }
    let hdr = *pt.ensure_trait_header(trait_decl, exec).ok()?;
    let members = decode_decl_slice(&pt.fcu.pool, hdr.members);
    for m_decl in members {
        if pt
            .fcu
            .decls
            .meta(m_decl)
            .is_some_and(|m| m.name == method_sym)
        {
            return Some(m_decl);
        }
    }
    let supers = fcu_tyres::decode_clauses(&pt.fcu.pool, hdr.super_capabilities);
    for cap in supers {
        if let fcu_tyres::ClauseItem::TraitBound { trait_id, .. } = cap {
            if let Some(m) =
                find_member_in_trait_hierarchy(exec, pt, trait_id, method_sym, depth + 1)
            {
                return Some(m);
            }
        }
    }
    None
}

fn replace_term_in_pool(
    pool: &semantic_pool::SemanticPool,
    tid: fcu::ThreadId,
    t: TermId,
    from: TermId,
    to: TermId,
    depth: u32,
) -> TermId {
    if t == from {
        return to;
    }
    if depth > 24 {
        return t;
    }
    let d = depth + 1;
    match pool.view(t) {
        TermData::Optional(i) => {
            let ni = replace_term_in_pool(pool, tid, i, from, to, d);
            if ni == i {
                t
            } else {
                pool.intern_term(tid, &TermKey::Optional(ni))
            }
        }
        TermData::Pointer(i) => {
            let ni = replace_term_in_pool(pool, tid, i, from, to, d);
            if ni == i {
                t
            } else {
                pool.intern_term(tid, &TermKey::Pointer(ni))
            }
        }
        TermData::Lift(i) => {
            let ni = replace_term_in_pool(pool, tid, i, from, to, d);
            if ni == i {
                t
            } else {
                pool.intern_term(tid, &TermKey::Lift(ni))
            }
        }
        TermData::ComptimeFunction(i) => {
            let ni = replace_term_in_pool(pool, tid, i, from, to, d);
            if ni == i {
                t
            } else {
                pool.intern_term(tid, &TermKey::ComptimeFunction(ni))
            }
        }
        TermData::PureFunction(i) => {
            let ni = replace_term_in_pool(pool, tid, i, from, to, d);
            if ni == i {
                t
            } else {
                pool.intern_term(tid, &TermKey::PureFunction(ni))
            }
        }
        TermData::UnsafeFunction(i) => {
            let ni = replace_term_in_pool(pool, tid, i, from, to, d);
            if ni == i {
                t
            } else {
                pool.intern_term(tid, &TermKey::UnsafeFunction(ni))
            }
        }
        TermData::AbiFunction {
            abi,
            variadic,
            inner,
        } => {
            let ni = replace_term_in_pool(pool, tid, inner, from, to, d);
            if ni == inner {
                t
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::AbiFunction {
                        abi,
                        variadic,
                        inner: ni,
                    },
                )
            }
        }
        TermData::NormalFormFunction {
            inner,
            collector_index,
        } => {
            let ni = replace_term_in_pool(pool, tid, inner, from, to, d);
            if ni == inner {
                t
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::NormalFormFunction {
                        inner: ni,
                        collector_index,
                    },
                )
            }
        }
        TermData::Nominal { decl, args } => {
            let mut changed = false;
            let mut nargs: SmallVec<[TermId; 8]> = SmallVec::with_capacity(args.len());
            for a in args {
                let na = replace_term_in_pool(pool, tid, a, from, to, d);
                if na != a {
                    changed = true;
                }
                nargs.push(na);
            }
            if !changed {
                t
            } else {
                pool.intern_term(tid, &TermKey::Nominal { decl, args: &nargs })
            }
        }
        TermData::NormalForm { head, sort, args } => {
            let mut changed = false;
            let mut nargs: SmallVec<[TermId; 8]> = SmallVec::with_capacity(args.len());
            for a in args {
                let na = replace_term_in_pool(pool, tid, a, from, to, d);
                if na != a {
                    changed = true;
                }
                nargs.push(na);
            }
            if !changed {
                t
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::NormalForm {
                        head,
                        sort,
                        args: &nargs,
                    },
                )
            }
        }
        TermData::TraitObject { interface, args } => {
            let mut changed = false;
            let mut nargs: SmallVec<[TermId; 8]> = SmallVec::with_capacity(args.len());
            for a in args {
                let na = replace_term_in_pool(pool, tid, a, from, to, d);
                if na != a {
                    changed = true;
                }
                nargs.push(na);
            }
            if !changed {
                t
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::TraitObject {
                        interface,
                        args: &nargs,
                    },
                )
            }
        }
        TermData::ErrorResult { errors, result } => {
            let mut changed = false;
            let mut nerrs: SmallVec<[TermId; 4]> = SmallVec::with_capacity(errors.len());
            for e in errors {
                let ne = replace_term_in_pool(pool, tid, e, from, to, d);
                if ne != e {
                    changed = true;
                }
                nerrs.push(ne);
            }
            let nr = replace_term_in_pool(pool, tid, result, from, to, d);
            if nr != result {
                changed = true;
            }
            if !changed {
                t
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::ErrorResult {
                        errors: &nerrs,
                        result: nr,
                    },
                )
            }
        }
        TermData::DeferredErrorResult { errors, result } => {
            let ne = replace_term_in_pool(pool, tid, errors, from, to, d);
            let nr = replace_term_in_pool(pool, tid, result, from, to, d);
            if ne == errors && nr == result {
                t
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::DeferredErrorResult {
                        errors: ne,
                        result: nr,
                    },
                )
            }
        }
        TermData::Computation { effects, result } => {
            let nr = replace_term_in_pool(pool, tid, result, from, to, d);
            let mut changed = nr != result;
            let mut op_args_storage: SmallVec<[SmallVec<[TermId; 2]>; 4]> = SmallVec::new();
            let mut op_decls: SmallVec<[DeclId; 4]> = SmallVec::new();
            for op in effects {
                op_decls.push(op.decl);
                let mut nargs: SmallVec<[TermId; 2]> = SmallVec::new();
                for a in op.args {
                    let na = replace_term_in_pool(pool, tid, a, from, to, d);
                    if na != a {
                        changed = true;
                    }
                    nargs.push(na);
                }
                op_args_storage.push(nargs);
            }
            if !changed {
                t
            } else {
                let refs: SmallVec<[semantic_pool::EffectOpRef<'_>; 4]> = op_decls
                    .iter()
                    .zip(op_args_storage.iter())
                    .map(|(&decl, args)| semantic_pool::EffectOpRef { decl, args })
                    .collect();
                pool.intern_term(
                    tid,
                    &TermKey::Computation {
                        effects: &refs,
                        result: nr,
                    },
                )
            }
        }
        TermData::Tuple(elems) => {
            let mut changed = false;
            let mut ne: SmallVec<[TermId; 8]> = SmallVec::with_capacity(elems.len());
            for e in elems {
                let n = replace_term_in_pool(pool, tid, e, from, to, d);
                if n != e {
                    changed = true;
                }
                ne.push(n);
            }
            if !changed {
                t
            } else {
                pool.intern_term(tid, &TermKey::Tuple(&ne))
            }
        }
        TermData::FieldType { subject, field } => {
            let ns = replace_term_in_pool(pool, tid, subject, from, to, d);
            let nf = replace_term_in_pool(pool, tid, field, from, to, d);
            if ns == subject && nf == field {
                t
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::FieldType {
                        subject: ns,
                        field: nf,
                    },
                )
            }
        }
        TermData::AssociatedType {
            interface,
            member,
            subject,
            args,
        } => {
            let ns = replace_term_in_pool(pool, tid, subject, from, to, d);
            let mut changed = ns != subject;
            let mut nargs: SmallVec<[TermId; 4]> = SmallVec::with_capacity(args.len());
            for a in args {
                let na = replace_term_in_pool(pool, tid, a, from, to, d);
                if na != a {
                    changed = true;
                }
                nargs.push(na);
            }
            if !changed {
                t
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::AssociatedType {
                        interface,
                        member,
                        subject: ns,
                        args: &nargs,
                    },
                )
            }
        }
        TermData::Function { params, result } => {
            let mut changed = false;
            let mut nparams: SmallVec<[semantic_pool::ParamSpec; 8]> =
                SmallVec::with_capacity(params.len());
            for p in params {
                let nt = replace_term_in_pool(pool, tid, p.ty, from, to, d);
                if nt != p.ty {
                    changed = true;
                }
                nparams.push(semantic_pool::ParamSpec {
                    ty: nt,
                    sort: p.sort,
                });
            }
            let nr = replace_term_in_pool(pool, tid, result, from, to, d);
            if nr != result {
                changed = true;
            }
            if !changed {
                t
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::Function {
                        params: &nparams,
                        result: nr,
                    },
                )
            }
        }
        TermData::ContextualClosure { context, signature } => {
            let nc = replace_term_in_pool(pool, tid, context, from, to, d);
            let ns = replace_term_in_pool(pool, tid, signature, from, to, d);
            if nc == context && ns == signature {
                t
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::ContextualClosure {
                        context: nc,
                        signature: ns,
                    },
                )
            }
        }
        TermData::ComptimeCall {
            decl,
            ty,
            type_args,
            args,
        } => {
            let nty = replace_term_in_pool(pool, tid, ty, from, to, d);
            let mut changed = nty != ty;
            let mut nta: SmallVec<[TermId; 4]> = SmallVec::with_capacity(type_args.len());
            for a in type_args {
                let na = replace_term_in_pool(pool, tid, a, from, to, d);
                if na != a {
                    changed = true;
                }
                nta.push(na);
            }
            let mut na_vec: SmallVec<[TermId; 4]> = SmallVec::with_capacity(args.len());
            for a in args {
                let na = replace_term_in_pool(pool, tid, a, from, to, d);
                if na != a {
                    changed = true;
                }
                na_vec.push(na);
            }
            if !changed {
                t
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::ComptimeCall {
                        decl,
                        ty: nty,
                        type_args: &nta,
                        args: &na_vec,
                    },
                )
            }
        }
        _ => t,
    }
}

fn split_numeric_suffix(s: &str) -> (&str, Option<TermId>) {
    for (suf, tid) in [
        ("i128", TermId::I128),
        ("u128", TermId::U128),
        ("isize", TermId::ISIZE),
        ("usize", TermId::USIZE),
        ("i64", TermId::I64),
        ("u64", TermId::U64),
        ("i32", TermId::I32),
        ("u32", TermId::U32),
        ("i16", TermId::I16),
        ("u16", TermId::U16),
        ("i8", TermId::I8),
        ("u8", TermId::U8),
    ] {
        if let Some(prefix) = s.strip_suffix(suf) {
            return (prefix, Some(tid));
        }
    }
    (s, None)
}

fn split_float_suffix(s: &str) -> (&str, Option<TermId>) {
    for (suf, tid) in [
        ("bf16", TermId::BF16),
        ("f64", TermId::F64),
        ("f32", TermId::F32),
        ("f16", TermId::F16),
    ] {
        if let Some(prefix) = s.strip_suffix(suf) {
            return (prefix, Some(tid));
        }
    }
    (s, None)
}

/// Re-export helper for tests/callers computing `DecideAllocErr(allocator)` directly.
pub fn decide_alloc_err_for_call(
    pt: &PerThread<'_>,
    allocator_term: TermId,
    alloc_err_ty: TermId,
    inner_result: TermId,
) -> TermId {
    apply_decide_alloc_err(pt.fcu, pt.tid, allocator_term, alloc_err_ty, inner_result)
}

/// Silence unused import warnings if `OwnedPatId` is referenced only in sub-modules.
const _: Option<OwnedPatId> = None;

const _: Option<VmVal> = None;

fn comptime_val_matches_hir_pat(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    val: TermId,
    pat_id: OwnedPatId,
) -> bool {
    if pat_id.is_none() {
        return true;
    }
    match &file.pat(pat_id).kind {
        crate::hir_repr::OwnedPatternKind::Wild => true,
        crate::hir_repr::OwnedPatternKind::Binding { sub: None, .. } => true,
        crate::hir_repr::OwnedPatternKind::Binding { sub: Some(sp), .. } => {
            comptime_val_matches_hir_pat(exec, elab, file, val, *sp)
        }
        crate::hir_repr::OwnedPatternKind::Or(alts) => alts
            .iter()
            .any(|&p| comptime_val_matches_hir_pat(exec, elab, file, val, p)),
        crate::hir_repr::OwnedPatternKind::OptionNull => {
            matches!(
                elab.pool().view(val),
                TermData::ValOptional { value: None, .. }
            )
        }
        crate::hir_repr::OwnedPatternKind::OptionSome(inner) => match elab.pool().view(val) {
            TermData::ValOptional {
                value: Some(iv), ..
            } => comptime_val_matches_hir_pat(exec, elab, file, iv, *inner),
            _ => false,
        },
        crate::hir_repr::OwnedPatternKind::NormalForm { head, args } => {
            let mut pat_head = resolve_expr_to_decl(elab.pt, file, *head);
            // Unwrap transparent type aliases on the pattern head (e.g. `'DefaultAllocator`).
            if let Some(d) = pat_head {
                if elab
                    .pt
                    .fcu
                    .decls
                    .meta(d)
                    .is_some_and(|m| m.kind == DeclKind::TypeAlias)
                {
                    if let Ok(ad) = elab.pt.ensure_alias_def(d, exec) {
                        match elab.pool().view(ad.target_ty) {
                            TermData::Nominal { decl: td, .. }
                            | TermData::NormalForm { head: td, .. } => pat_head = Some(td),
                            _ => {}
                        }
                    }
                }
            }
            let pat_head_name = pat_head
                .and_then(|d| elab.pt.fcu.decls.meta(d))
                .map(|m| elab.pool().sym_str(m.name).to_string());
            let mut matched_nominal_decl: Option<DeclId> = None;
            let val_args: Option<SmallVec<[TermId; 8]>> = match elab.pool().view(val) {
                TermData::Nominal {
                    decl: vh,
                    args: vargs,
                } => {
                    let same_head = pat_head == Some(vh)
                        || pat_head_name.as_deref().is_some_and(|pn| {
                            elab.pt
                                .fcu
                                .decls
                                .meta(vh)
                                .is_some_and(|m| elab.pool().sym_str(m.name) == pn)
                        });
                    if !same_head {
                        None
                    } else {
                        matched_nominal_decl = Some(vh);
                        Some(vargs.into_iter().collect())
                    }
                }
                TermData::NormalForm {
                    head: vh,
                    args: vargs,
                    ..
                } => {
                    let same_head = pat_head == Some(vh)
                        || pat_head_name.as_deref().is_some_and(|pn| {
                            elab.pt
                                .fcu
                                .decls
                                .meta(vh)
                                .is_some_and(|m| elab.pool().sym_str(m.name) == pn)
                        });
                    if !same_head {
                        None
                    } else {
                        let raw: SmallVec<[TermId; 8]> = vargs.into_iter().collect();
                        if raw.len() == 1 && args.len() != 1 {
                            match elab.pool().view(raw[0]) {
                                TermData::ValTuple(elems) => Some(elems.into_iter().collect()),
                                TermData::ValNominal { fields, .. } => {
                                    Some(fields.into_iter().collect())
                                }
                                _ => Some(raw),
                            }
                        } else {
                            Some(raw)
                        }
                    }
                }
                TermData::Tuple(elems) if pat_head_name.as_deref() == Some("Tuple") => {
                    Some(elems.into_iter().collect())
                }
                _ => None,
            };
            let Some(vargs) = val_args else {
                return false;
            };
            // Match positional and named (`.Param = pat`) arguments against `vargs`, validating
            // omitted defaulted trailing parameters (e.g. `'ArenaAllocator<>` matching
            // `ArenaAllocator<.Backing = DefaultAllocator, .backing = DefaultAllocator.default>`).
            let param_decls: SmallVec<[fcu_tyres::ParamDecl; 4]> = matched_nominal_decl
                .and_then(|d| elab.pt.ensure_nominal_header(d, exec).ok().copied())
                .map(|hdr| fcu_tyres::decode_param_decls(elab.pool(), hdr.type_params))
                .or_else(|| {
                    pat_head
                        .and_then(|d| elab.pt.ensure_decl_sig(d, exec).ok().copied())
                        .map(|sig| fcu_tyres::decode_param_decls(elab.pool(), sig.type_params))
                })
                .unwrap_or_default();
            let has_named = args.iter().any(|(n, _)| n.is_some());
            if !has_named && args.len() == vargs.len() {
                return args
                    .iter()
                    .zip(vargs.iter())
                    .all(|((_, ap), &va)| comptime_val_matches_hir_pat(exec, elab, file, va, *ap));
            }
            if !param_decls.is_empty() && param_decls.len() == vargs.len() {
                let mut bound_slots: SmallVec<[Option<OwnedPatId>; 8]> =
                    smallvec::smallvec![None; vargs.len()];
                let mut pos_cursor = 0usize;
                for (name_opt, ap) in args {
                    if let Some(name) = name_opt {
                        let Some(slot) = param_decls.iter().position(|pd| {
                            pd.name
                                .get()
                                .is_some_and(|s| elab.pool().sym_str(s) == name.as_str())
                        }) else {
                            return false;
                        };
                        bound_slots[slot] = Some(*ap);
                    } else {
                        while pos_cursor < bound_slots.len() && bound_slots[pos_cursor].is_some() {
                            pos_cursor += 1;
                        }
                        if pos_cursor >= bound_slots.len() {
                            return false;
                        }
                        bound_slots[pos_cursor] = Some(*ap);
                        pos_cursor += 1;
                    }
                }
                let mut resolved_so_far: SmallVec<[TermId; 8]> =
                    SmallVec::with_capacity(vargs.len());
                for (idx, (&va, pat_opt)) in vargs.iter().zip(bound_slots.iter()).enumerate() {
                    if let Some(ap) = pat_opt {
                        if !comptime_val_matches_hir_pat(exec, elab, file, va, *ap) {
                            return false;
                        }
                        resolved_so_far.push(va);
                    } else {
                        let pd = param_decls[idx];
                        if pd.default_val == TermId::ANY_TYPE {
                            return false;
                        }
                        let expected_def = subst_term(
                            elab.pool(),
                            elab.tid(),
                            pd.default_val,
                            0,
                            &resolved_so_far,
                        );
                        if va != expected_def {
                            return false;
                        }
                        resolved_so_far.push(va);
                    }
                }
                true
            } else {
                false
            }
        }
        crate::hir_repr::OwnedPatternKind::Const(expr_id)
        | crate::hir_repr::OwnedPatternKind::Comptime(expr_id) => {
            let eff = match &file.expr(*expr_id).kind {
                OwnedExprKind::LiteralConversion { literal, .. } => *literal,
                _ => *expr_id,
            };
            let pool = elab.pool();
            match (&file.expr(eff).kind, pool.view(val)) {
                (OwnedExprKind::Lit(OwnedLit::Symbol(s)), TermData::ValSymbol(vs)) => {
                    pool.sym_str(vs) == s.as_str()
                }
                (OwnedExprKind::Lit(OwnedLit::String(s)), TermData::ValString(vs)) => {
                    pool.sym_str(vs) == s.as_str()
                }
                (OwnedExprKind::Lit(OwnedLit::Bool(b)), TermData::ValBool(vb)) => *b == vb,
                (OwnedExprKind::Lit(OwnedLit::Char(c)), TermData::ValChar(vc)) => *c == vc,
                (OwnedExprKind::Lit(OwnedLit::Integer(s)), TermData::ValInt(bi)) => {
                    let parsed = crate::patterns::parse_int_pattern_literal(s).unwrap_or(0);
                    let lo = bi.limbs.first().copied().unwrap_or(0) as u128;
                    let hi = bi.limbs.get(1).copied().unwrap_or(0) as u128;
                    let mag = lo | (hi << 32);
                    let v128 = if bi.negative {
                        -(mag as i128)
                    } else {
                        mag as i128
                    };
                    parsed == v128
                }
                _ => {
                    let scope = current_type_scope(elab);
                    eval_type_in_elab(exec, elab, file, eff, &scope)
                        .is_some_and(|pat_ty| pat_ty == val)
                }
            }
        }
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn bind_comptime_pat_locals(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    val: TermId,
    val_ty: TermId,
    pat_id: OwnedPatId,
    range: SourceRange,
    init_stmts: &mut SmallVec<[ExprId; 4]>,
) {
    if pat_id.is_none() {
        return;
    }
    let pat = file.pat(pat_id);
    match &pat.kind {
        crate::hir_repr::OwnedPatternKind::Binding { name, sub, .. } => {
            let eff_ty = if val_ty != TermId::ANY_TYPE {
                val_ty
            } else {
                match elab.pool().view(val) {
                    TermData::ValString(_) => TermId::STR,
                    TermData::ValSymbol(_) => TermId::SYMBOL,
                    TermData::ValBool(_) => TermId::BOOL,
                    TermData::ValChar(_) => TermId::CHAR,
                    TermData::ValInt(_) => TermId::USIZE,
                    _ => TermId::ANY_TYPE,
                }
            };
            let sym = elab.intern_sym(name);
            let loc_tr = TypeRef::from_closed(eff_ty);
            let loc = elab.alloc_local(
                loc_tr,
                LocalSlotFlags::IMMUTABLE,
                pat.local_id,
                OptSymId::some(sym),
            );
            elab.locals.extra_mut(loc).comptime_const_val = Some(val);
            if eff_ty == TermId::TYPE {
                elab.clause_scope.push((sym, None, val, TermId::TYPE));
            }
            if !is_comptime_only_term(elab.pt.fcu, eff_ty) {
                let cv_e = match elab.pool().view(val) {
                    TermData::ValInt(bi) => {
                        let lo = bi.limbs.first().copied().unwrap_or(0) as u64;
                        let hi = bi.limbs.get(1).copied().unwrap_or(0) as u64;
                        elab.body.emit_lit_u64(lo | (hi << 32), loc_tr, range)
                    }
                    _ => elab
                        .body
                        .emit_comptime_value(TypeRef::from_closed(val), loc_tr, range),
                };
                let void_ty = TypeRef::from_closed(TermId::VOID);
                init_stmts.push(elab.body.emit_let(loc, cv_e, void_ty, range));
            }
            if let Some(sp) = sub {
                bind_comptime_pat_locals(exec, elab, file, val, eff_ty, *sp, range, init_stmts);
            }
        }
        crate::hir_repr::OwnedPatternKind::NormalForm { head, args } => {
            let pat_head = resolve_expr_to_decl(elab.pt, file, *head);
            let (matched_decl, vargs): (Option<DeclId>, SmallVec<[TermId; 8]>) =
                match elab.pool().view(val) {
                    TermData::Nominal { decl, args: va } => (Some(decl), va.into_iter().collect()),
                    TermData::NormalForm {
                        head: vh, args: va, ..
                    } => {
                        let raw: SmallVec<[TermId; 8]> = va.into_iter().collect();
                        let unpacked = if raw.len() == 1 && args.len() != 1 {
                            match elab.pool().view(raw[0]) {
                                TermData::ValTuple(elems) => elems.into_iter().collect(),
                                TermData::ValNominal { fields, .. } => fields.into_iter().collect(),
                                _ => raw,
                            }
                        } else {
                            raw
                        };
                        (Some(vh), unpacked)
                    }
                    TermData::Tuple(elems) => (pat_head, elems.into_iter().collect()),
                    _ => (pat_head, SmallVec::new()),
                };
            let param_decls: SmallVec<[fcu_tyres::ParamDecl; 4]> = matched_decl
                .and_then(|d| elab.pt.ensure_nominal_header(d, exec).ok().copied())
                .map(|hdr| fcu_tyres::decode_param_decls(elab.pool(), hdr.type_params))
                .or_else(|| {
                    pat_head
                        .and_then(|d| elab.pt.ensure_decl_sig(d, exec).ok().copied())
                        .map(|sig| fcu_tyres::decode_param_decls(elab.pool(), sig.type_params))
                })
                .unwrap_or_default();
            let param_doms: SmallVec<[TermId; 8]> = if !param_decls.is_empty() {
                param_decls.iter().map(|pd| pd.domain).collect()
            } else {
                pat_head
                    .and_then(|d| elab.pt.ensure_decl_sig(d, exec).ok())
                    .map(|sd| {
                        let (ps, _) = extract_callable_sig(elab.pool(), sd.sig);
                        ps.into_iter().collect()
                    })
                    .unwrap_or_default()
            };
            let mut pos_cursor = 0usize;
            for (name_opt, ap) in args {
                let slot_idx = if let Some(name) = name_opt {
                    param_decls.iter().position(|pd| {
                        pd.name
                            .get()
                            .is_some_and(|s| elab.pool().sym_str(s) == name.as_str())
                    })
                } else {
                    let s = pos_cursor;
                    pos_cursor += 1;
                    Some(s)
                };
                if let Some(idx) = slot_idx {
                    if let Some(&va) = vargs.get(idx) {
                        let dom = param_doms.get(idx).copied().unwrap_or(TermId::ANY_TYPE);
                        bind_comptime_pat_locals(exec, elab, file, va, dom, *ap, range, init_stmts);
                    }
                }
            }
        }
        crate::hir_repr::OwnedPatternKind::OptionSome(inner) => {
            if let TermData::ValOptional {
                value: Some(iv), ..
            } = elab.pool().view(val)
            {
                let inner_ty = match elab.pool().view(val_ty) {
                    TermData::Optional(t) => t,
                    _ => TermId::ANY_TYPE,
                };
                bind_comptime_pat_locals(exec, elab, file, iv, inner_ty, *inner, range, init_stmts);
            }
        }
        _ => {}
    }
}

/// Extract a concrete comptime `TermId` from a simple elaborated expression (literals,
/// `ComptimeValue`/`TypeValue`, const locals, and constant lists/tuples) for staging and
/// dependent normal-form domain substitution.
pub(crate) fn extract_const_term_for_stage(
    elab: &UnitElab<'_, '_, '_>,
    expr: ExprId,
) -> Option<TermId> {
    match elab.body.expr_view(expr) {
        body_ir::ExprView::LitBool(b) => {
            Some(elab.pool().intern_term(elab.tid(), &TermKey::ValBool(b)))
        }
        body_ir::ExprView::LitChar(c) => {
            Some(elab.pool().intern_term(elab.tid(), &TermKey::ValChar(c)))
        }
        body_ir::ExprView::LitStr(s) => {
            Some(elab.pool().intern_term(elab.tid(), &TermKey::ValString(s)))
        }
        body_ir::ExprView::LitSym(s) => {
            Some(elab.pool().intern_term(elab.tid(), &TermKey::ValSymbol(s)))
        }
        body_ir::ExprView::LitI64(v) => {
            let bi = semantic_pool::BigIntData::from_i128(v as i128);
            Some(if let Some(i32v) = bi.to_i32() {
                elab.pool()
                    .intern_term(elab.tid(), &TermKey::ValIntI32(i32v))
            } else {
                elab.pool().intern_term(
                    elab.tid(),
                    &TermKey::ValIntBig {
                        negative: bi.negative,
                        limbs: &bi.limbs,
                    },
                )
            })
        }
        body_ir::ExprView::LitU64(v) => {
            let bi = semantic_pool::BigIntData::from_u128(v as u128);
            Some(if let Some(i32v) = bi.to_i32() {
                elab.pool()
                    .intern_term(elab.tid(), &TermKey::ValIntI32(i32v))
            } else {
                elab.pool().intern_term(
                    elab.tid(),
                    &TermKey::ValIntBig {
                        negative: bi.negative,
                        limbs: &bi.limbs,
                    },
                )
            })
        }
        body_ir::ExprView::ComptimeValue(tr)
        | body_ir::ExprView::StagedValue(tr)
        | body_ir::ExprView::TypeValue(tr) => Some(tr.core),
        body_ir::ExprView::LitTerm(t) => Some(t),
        body_ir::ExprView::Local(loc) => {
            elab.locals.extra(loc).and_then(|ex| ex.comptime_const_val)
        }
        body_ir::ExprView::TypeList(items) | body_ir::ExprView::Array(items) => {
            let mut parts: SmallVec<[TermId; 8]> = SmallVec::with_capacity(items.len());
            for it in items.iter() {
                parts.push(extract_const_term_for_stage(elab, it)?);
            }
            Some(elab.pool().intern_term(
                elab.tid(),
                &TermKey::ValListConcat {
                    ty: elab.body.expr_ty(expr).core,
                    parts: &parts,
                },
            ))
        }
        body_ir::ExprView::Tuple(items) => {
            let mut elems: SmallVec<[TermId; 8]> = SmallVec::with_capacity(items.len());
            for it in items.iter() {
                elems.push(extract_const_term_for_stage(elab, it)?);
            }
            Some(
                elab.pool()
                    .intern_term(elab.tid(), &TermKey::ValTuple(&elems)),
            )
        }
        _ => None,
    }
}

/// Validate a normal-form application argument's type against its substituted parameter domain,
/// preserving non-unfolding `NormalForm` identity (`Identity<T> != T`) and dependent `Tuple<.Es = Es>`
/// container/arity/element contracts (`AGENTS.md` §5).
fn check_nf_arg_against_domain(
    elab: &mut UnitElab<'_, '_, '_>,
    actual_ty: TermId,
    expected_dom: TermId,
    span: SourceSpan,
) -> ElabResult<()> {
    if actual_ty == expected_dom
        || actual_ty == TermId::ANY_TYPE
        || expected_dom == TermId::ANY_TYPE
        || expected_dom == TermId::TYPE
    {
        return Ok(());
    }
    if matches!(
        elab.pool().view(expected_dom),
        TermData::Bound { .. } | TermData::Rigid { .. } | TermData::Hole { .. }
    ) || matches!(
        elab.pool().view(actual_ty),
        TermData::Bound { .. } | TermData::Rigid { .. } | TermData::Hole { .. }
    ) {
        return Ok(());
    }

    // Dependent `Tuple<.Es = Es>` domain check (container kind, arity, and element types).
    if let TermData::NormalForm { head, args, .. } = elab.pool().view(expected_dom) {
        let is_tuple_head = elab.pt.fcu.decls.meta(head).is_some_and(|m| {
            elab.pool().sym_str(m.name) == "Tuple"
                && elab
                    .pt
                    .fcu
                    .protocols
                    .builtin_implementation_packages
                    .contains(&m.pkg)
        });
        if is_tuple_head {
            let raw_args: SmallVec<[TermId; 8]> = args.into_iter().collect();
            let mut expected_elems: SmallVec<[TermId; 8]> = SmallVec::new();
            let mut resolved_elems = true;
            if raw_args.len() == 1 {
                match elab.pool().view(raw_args[0]) {
                    TermData::ValListConcat { parts, .. } => {
                        expected_elems.extend(parts);
                    }
                    TermData::ValTuple(elems) => {
                        expected_elems.extend(elems);
                    }
                    TermData::Bound { .. } | TermData::Rigid { .. } | TermData::Hole { .. } => {
                        resolved_elems = false;
                    }
                    _ if raw_args[0] == TermId::ANY_TYPE => {
                        resolved_elems = false;
                    }
                    _ => {
                        expected_elems.push(raw_args[0]);
                    }
                }
            } else {
                expected_elems.extend(raw_args);
            }
            let actual_elems_opt: Option<SmallVec<[TermId; 8]>> = match elab.pool().view(actual_ty)
            {
                TermData::Tuple(es) => Some(es.into_iter().collect()),
                TermData::NormalForm {
                    head: ah, args: aa, ..
                } if ah == head => Some(aa.into_iter().collect()),
                _ => None,
            };
            let Some(actual_elems) = actual_elems_opt else {
                let got_str = elab.format_term(actual_ty);
                let diag = elab.emit_error(
                    span,
                    Some(2202),
                    format!("type mismatch in Tuple domain: expected Tuple, found `{got_str}`"),
                );
                return Err(ElabError::Failed(diag));
            };
            if resolved_elems {
                if actual_elems.len() != expected_elems.len() {
                    let diag = elab.emit_error(
                        span,
                        Some(2202),
                        format!(
                            "Tuple arity mismatch: expected {} element(s), found {}",
                            expected_elems.len(),
                            actual_elems.len()
                        ),
                    );
                    return Err(ElabError::Failed(diag));
                }
                for (ae, ee) in actual_elems.into_iter().zip(expected_elems.into_iter()) {
                    check_nf_arg_against_domain(elab, ae, ee, span)?;
                }
            }
            return Ok(());
        }
    }

    // Untyped integer literal (`Integer`) coerces to concrete integer domain types.
    if matches!(
        elab.pool().view(actual_ty),
        TermData::Primitive(Primitive::Integer)
    ) && matches!(
        elab.pool().view(expected_dom),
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
                | Primitive::Usize
                | Primitive::Integer
        )
    ) {
        return Ok(());
    }

    // `meta.List<T>` compatibility when `actual_ty` is `List<...>` and `expected_dom` is `List<...>`.
    if let (
        TermData::Nominal {
            decl: d1, args: a1, ..
        },
        TermData::Nominal {
            decl: d2, args: a2, ..
        },
    ) = (elab.pool().view(actual_ty), elab.pool().view(expected_dom))
    {
        if d1 == d2 && a1.len() == a2.len() {
            let v1: SmallVec<[TermId; 4]> = a1.into_iter().collect();
            let v2: SmallVec<[TermId; 4]> = a2.into_iter().collect();
            for (x, y) in v1.into_iter().zip(v2.into_iter()) {
                check_nf_arg_against_domain(elab, x, y, span)?;
            }
            return Ok(());
        }
    }

    let head_hint = elab.format_term(expected_dom);
    let actual_str = elab.format_term(actual_ty);
    let diag = elab.emit_error(
        span,
        Some(2202),
        format!(
            "type mismatch in normal-form argument: expected `{head_hint}`, found `{actual_str}`"
        ),
    );
    Err(ElabError::Failed(diag))
}
