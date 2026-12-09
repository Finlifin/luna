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
    PerThread, Sort, SourceSpan, TermId, TypeRef,
};
use fcu_ptc::{Budget as PtcBudget, FcuPtcWorld, Formula, QueryOutcome};
use fcu_tyres::{
    Budget as TyBudget, CapabilityEnv, FcuPtcAdapter, ImplQueryContext, ImplSelection, QueryPhase,
    UnifyOptions, decode_decl_slice, decode_param_decls, freeze_type_ref, resolve_inherent_members,
    select_impl_driving, unify_with_ptc,
};
use pattern_automata::MatchArm as PaMatchArm;
use semantic_pool::{Primitive, RuntimeAtom, TermData, TermKey, subst_term};
use smallvec::SmallVec;

use crate::cmtt_elab::{elaborate_code_quote, elaborate_code_splice};
use crate::executor::FcuElabExecutor;
use crate::hir_repr::{
    OwnedArg, OwnedBinOp, OwnedBlock, OwnedBodyId, OwnedCondArm, OwnedExprId, OwnedExprKind,
    OwnedFileHir, OwnedLit, OwnedObjectEntry, OwnedPatId, OwnedPatternArm, OwnedPatternKind,
    OwnedUnOp,
};
use crate::locals::LocalSlotFlags;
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
    let expected = elab.expected_return_ty;
    let (root, _ty) = elaborate_expr(exec, elab, file, body.value, expected)?;
    Ok(root)
}

/// Core bidirectional expression elaborator emitting flat SoA `BodyIr` instructions.
pub fn elaborate_expr(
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
                _ => {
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
        OwnedExprKind::Lit(lit) => elaborate_literal(elab, lit, expected, range),
        OwnedExprKind::LiteralConversion { literal, suffix } => {
            let suffix_ty = crate::ingest::builtin_name_to_primitive(suffix).map(|prim| {
                let t = elab
                    .pool()
                    .intern_term(elab.tid(), &TermKey::Primitive(prim));
                TypeRef::from_closed(t)
            });
            let (e, ty) = elaborate_expr(exec, elab, file, *literal, suffix_ty.or(expected))?;
            if let Some(exp) = expected {
                unify_expected(elab, ty, exp, span)?;
            }
            Ok((e, ty))
        }

        OwnedExprKind::ResolvedLocal(name, hir_local)
        | OwnedExprKind::ResolvedFnParam(name, hir_local) => {
            if let Some(local) = elab.locals.lookup_hir(*hir_local).or_else(|| {
                let sym = elab.intern_sym(name);
                elab.locals.lookup_name(sym)
            }) {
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
            for &(csym, cdid, term, dom) in elab.clause_scope.iter().rev() {
                if cdid == Some(*did) || csym == sym {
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
            let ty = TypeRef::from_closed(TermId::ANY_TYPE);
            let e = elab.body.emit_type_value(ty, ty, range);
            Ok((e, ty))
        }
        OwnedExprKind::ResolvedDef { name, def_id, .. } => {
            if let Some(decl) = file.resolve_def(def_id.0, def_id.1) {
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
                    Some(TypeRef::from_closed(eval_type_expr(
                        exec, elab.pt, file, ty_expr, &scope,
                    )?))
                }
                None => None,
            };
            let (init_expr, init_ty) = match decl.init {
                Some(init_id) => elaborate_expr(exec, elab, file, init_id, ann_ty)?,
                None => {
                    let ty = ann_ty.unwrap_or(TypeRef::from_closed(TermId::VOID));
                    (elab.body.emit_unit(ty, range), ty)
                }
            };
            let bind_ty = ann_ty.unwrap_or(init_ty);
            let pat = file.pat(decl.pat);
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
                    let local = elab.alloc_local(bind_ty, flags, pat.local_id, OptSymId::some(sym));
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
            let (e, _) = elaborate_expr(exec, elab, file, *inner, None)?;
            let d = elab
                .body
                .emit_discard(e, TypeRef::from_closed(TermId::VOID), range);
            Ok((d, TypeRef::from_closed(TermId::VOID)))
        }
        OwnedExprKind::Assign(lhs, rhs) => {
            let lhs_expected = match &file.expr(*lhs).kind {
                OwnedExprKind::ResolvedLocal(_, lid) | OwnedExprKind::ResolvedFnParam(_, lid) => {
                    elab.locals
                        .lookup_hir(*lid)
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
            let (rhs_e, rhs_ty) = elaborate_expr(exec, elab, file, *rhs, lhs_expected)?;
            elaborate_assign_target(exec, elab, file, *lhs, rhs_e, rhs_ty, range)
        }
        OwnedExprKind::AssignOp(op, lhs, rhs) => {
            let (lhs_e, lhs_ty) = elaborate_expr(exec, elab, file, *lhs, None)?;
            let (rhs_e, _rhs_ty) = elaborate_expr(exec, elab, file, *rhs, Some(lhs_ty))?;
            let bin = emit_binary_op(elab, *op, lhs_e, rhs_e, lhs_ty, range);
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
            let (l_e, l_ty, r_e) = if !is_logical
                && lhs_exp.is_none()
                && is_unsuffixed_lit(*lhs)
                && !is_unsuffixed_lit(*rhs)
            {
                // Bidirectional literal inference (`18446744073709551615 - padding`, `0 < len`):
                // elaborate `rhs` first so unsuffixed `lhs` adopts `rhs`'s numeric type!
                let (re, r_ty) = elaborate_expr(exec, elab, file, *rhs, None)?;
                let (le, lty) = elaborate_expr(exec, elab, file, *lhs, Some(r_ty))?;
                (le, lty, re)
            } else {
                let (le, lty) = elaborate_expr(exec, elab, file, *lhs, lhs_exp)?;
                let lhs_is_bitvec = matches!(
                    elab.pool().view(lty.core),
                    TermData::Primitive(Primitive::BitVec(_))
                );
                let r_exp = if is_logical && !lhs_is_bitvec {
                    Some(TypeRef::from_closed(TermId::BOOL))
                } else {
                    Some(lty)
                };
                let (re, _) = elaborate_expr(exec, elab, file, *rhs, r_exp)?;
                (le, lty, re)
            };
            let lhs_is_bitvec = matches!(
                elab.pool().view(l_ty.core),
                TermData::Primitive(Primitive::BitVec(_))
            );
            let res_ty = if is_cmp || (is_logical && !lhs_is_bitvec) {
                TypeRef::from_closed(TermId::BOOL)
            } else {
                l_ty
            };
            let e = emit_binary_op(elab, *op, l_e, r_e, res_ty, range);
            Ok((e, res_ty))
        }
        OwnedExprKind::Unary(op, inner) => {
            let inner_exp = if *op == OwnedUnOp::Not {
                None
            } else {
                expected
            };
            let (v_e, v_ty) = elaborate_expr(exec, elab, file, *inner, inner_exp)?;
            let is_bitvec = matches!(
                elab.pool().view(v_ty.core),
                TermData::Primitive(Primitive::BitVec(_))
            );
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
        } => elaborate_inline_if_expr(
            exec, elab, file, *cond, *then_expr, *else_expr, expected, span,
        ),
        OwnedExprKind::InlineControl(inner) => {
            let prev = elab.modal;
            elab.modal |= UnitModalFlags::IN_INLINE_CONTROL;
            let res = match &file.expr(*inner).kind {
                OwnedExprKind::When(arms) => {
                    elaborate_when_expr(exec, elab, file, arms, expected, true, span)
                }
                OwnedExprKind::If(cond, then_blk, else_opt) => elaborate_if_expr(
                    exec, elab, file, *cond, then_blk, *else_opt, expected, true, span,
                ),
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
            elab.body.header.flags |= BodyFlags::HAS_LOOPS;
            let label_local = elab.alloc_local(
                TypeRef::from_closed(TermId::VOID),
                LocalSlotFlags::LOOP_LABEL | LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
                blk.local_id,
                OptSymId::NONE,
            );
            elab.control.push(ControlFrame {
                label: None,
                hir_label: Some(blk.local_id),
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
            let ret_exp = elab.expected_return_ty;
            let val_e = match opt_val {
                Some(v) => elaborate_expr(exec, elab, file, *v, ret_exp)?.0,
                None => ExprId::NONE,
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
            let e = elab.body.emit_address_of(inner_e, ptr_ty, range);
            Ok((e, ptr_ty))
        }
        OwnedExprKind::Deref(inner) => {
            let (ptr_e, ptr_ty) = elaborate_expr(exec, elab, file, *inner, None)?;
            let pointee = match elab.pool().view(ptr_ty.core) {
                TermData::Pointer(t) => TypeRef::new(t, ptr_ty.env),
                _ => ptr_ty,
            };
            let e = elab.body.emit_read_ptr(ptr_e, pointee, range);
            Ok((e, pointee))
        }
        OwnedExprKind::Tuple(items) => {
            let mut ir_items = SmallVec::<[ExprId; 8]>::with_capacity(items.len());
            let mut item_tys = SmallVec::<[TermId; 8]>::with_capacity(items.len());
            for &it in items {
                let (ie, ity) = elaborate_expr(exec, elab, file, it, None)?;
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
            let mut elem_ty = None;
            for &it in items {
                let (ie, ity) = elaborate_expr(exec, elab, file, it, elem_ty)?;
                if elem_ty.is_none() {
                    elem_ty = Some(ity);
                }
                ir_items.push(ie);
            }
            let arr_ty = expected.unwrap_or_else(|| {
                let et = elem_ty.map_or(TermId::ANY_TYPE, |t| t.core);
                TypeRef::from_closed(elab.pool().intern_term(elab.tid(), &TermKey::Tuple(&[et])))
            });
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
            let e = elab.body.emit_object(&out_entries, obj_ty, range);
            Ok((e, obj_ty))
        }
        OwnedExprKind::Closure {
            params,
            ret_ty,
            body,
        } => elaborate_closure_expr(exec, elab, file, params, *ret_ty, *body, expected, span),

        OwnedExprKind::ErrorNew(inner) => {
            let (v_e, v_ty) = elaborate_expr(exec, elab, file, *inner, None)?;
            let err_ty = expected.unwrap_or_else(|| {
                TypeRef::from_closed(elab.pool().intern_term(
                    elab.tid(),
                    &TermKey::ErrorResult {
                        errors: &[v_ty.core],
                        result: TermId::NEVER,
                    },
                ))
            });
            let e = elab
                .body
                .emit_error_convert(ErrorConversion::Failure, v_e, err_ty, range);
            Ok((e, err_ty))
        }
        OwnedExprKind::ErrorPropagate(inner) => {
            let (v_e, v_ty) = elaborate_expr(exec, elab, file, *inner, None)?;
            let ok_ty = match elab.pool().view(v_ty.core) {
                TermData::ErrorResult { result, .. }
                | TermData::DeferredErrorResult { result, .. } => TypeRef::new(result, v_ty.env),
                _ => v_ty,
            };
            let e = elab
                .body
                .emit_error_convert(ErrorConversion::Success, v_e, ok_ty, range);
            Ok((e, ok_ty))
        }
        OwnedExprKind::ErrorHandle { value, arms } => {
            elaborate_error_handle_expr(exec, elab, file, *value, arms, expected, span)
        }
        OwnedExprKind::OptionPropagate(inner) => {
            let (v_e, v_ty) = elaborate_expr(exec, elab, file, *inner, None)?;
            let inner_ty = match elab.pool().view(v_ty.core) {
                TermData::Optional(t) => TypeRef::new(t, v_ty.env),
                _ => v_ty,
            };
            let e = elab.body.emit_optional_present(v_e, inner_ty, range);
            Ok((e, inner_ty))
        }
        OwnedExprKind::EffectRequest(inner) => {
            elab.body.header.flags |= BodyFlags::HAS_EFFECTS;
            let (v_e, v_ty) = elaborate_expr(exec, elab, file, *inner, expected)?;
            let res_ty = match elab.pool().view(v_ty.core) {
                TermData::Computation { result, .. } => TypeRef::new(result, v_ty.env),
                _ => v_ty,
            };
            let e = elab.body.emit_effect_run(v_e, &[], res_ty, range);
            Ok((e, res_ty))
        }
        OwnedExprKind::EffectHandle(comp, arms) => {
            elab.body.header.flags |= BodyFlags::HAS_EFFECTS;
            elaborate_match_expr(exec, elab, file, *comp, arms, expected, span)
        }
        OwnedExprKind::Resume(opt) => {
            let (v_e, v_ty) = match opt {
                Some(v) => elaborate_expr(exec, elab, file, *v, None)?,
                None => {
                    let t = TypeRef::from_closed(TermId::VOID);
                    (elab.body.emit_unit(t, range), t)
                }
            };
            let e = elab.body.emit_effect_resume(v_e, v_ty, range);
            Ok((e, v_ty))
        }
        OwnedExprKind::CodeQuote(quoted, subs) => {
            elaborate_code_quote(exec, elab, file, *quoted, subs, expected, span)
        }
        OwnedExprKind::CodeSplice(code_e, subs) => {
            elaborate_code_splice(exec, elab, file, *code_e, subs, span)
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
            let (t_e, _) = elaborate_expr(exec, elab, file, *target, None)?;
            let ty = TypeRef::from_closed(TermId::MEMORY_VIEW);
            let e = elab
                .body
                .emit_mem_spec_unary(MemSpecUnaryOp::CellView, t_e, ty, range);
            Ok((e, ty))
        }
        OwnedExprKind::TakeRefCell { target, range: rng } => {
            elab.body.header.flags |= BodyFlags::HAS_SPEC_OPS;
            let (t_e, _) = elaborate_expr(exec, elab, file, *target, None)?;
            let r_e = match rng {
                Some(re) => elaborate_expr(exec, elab, file, *re, None)?.0,
                None => ExprId::NONE,
            };
            let ty = TypeRef::from_closed(TermId::MEMORY_VIEW);
            let e = elab.body.emit_mem_ref_cell_view(t_e, r_e, ty, range);
            Ok((e, ty))
        }
        OwnedExprKind::TakeTagName(inner) => {
            let (v_e, _) = elaborate_expr(exec, elab, file, *inner, None)?;
            let str_ty = TypeRef::from_closed(TermId::STR);
            let e = elab.body.emit_unary_conv(
                body_ir::UnaryConvOp::PrimitiveConvert,
                v_e,
                str_ty,
                range,
            );
            Ok((e, str_ty))
        }
        OwnedExprKind::TakeOld(inner) => elaborate_expr(exec, elab, file, *inner, expected),
        OwnedExprKind::TakeBitVec(inner) => {
            let (v_e, v_ty) = elaborate_expr(exec, elab, file, *inner, None)?;
            let width = match elab.pool().view(v_ty.core) {
                TermData::Primitive(Primitive::Bool | Primitive::I8 | Primitive::U8) => 8u32,
                TermData::Primitive(
                    Primitive::I16 | Primitive::U16 | Primitive::F16 | Primitive::Bf16,
                ) => 16u32,
                TermData::Primitive(
                    Primitive::I32 | Primitive::U32 | Primitive::F32 | Primitive::Char,
                ) => 32u32,
                TermData::Primitive(
                    Primitive::I64
                    | Primitive::U64
                    | Primitive::F64
                    | Primitive::Isize
                    | Primitive::Usize,
                ) => 64u32,
                TermData::Primitive(Primitive::I128 | Primitive::U128) => 128u32,
                TermData::Primitive(Primitive::BitVec(w)) => w,
                _ => 64u32,
            };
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
            let target_ty =
                TypeRef::from_closed(eval_type_expr(exec, elab.pt, file, *ty_expr, &scope)?);
            let (v_e, _) = elaborate_expr(exec, elab, file, *val, None)?;
            let e = elab.body.emit_unary_conv(
                body_ir::UnaryConvOp::PrimitiveConvert,
                v_e,
                target_ty,
                range,
            );
            Ok((e, target_ty))
        }
        OwnedExprKind::TypeOf(inner) => {
            let (_, inner_ty) = elaborate_expr(exec, elab, file, *inner, None)?;
            let ty_ty = TypeRef::from_closed(TermId::TYPE);
            let e = elab.body.emit_type_value(inner_ty, ty_ty, range);
            Ok((e, ty_ty))
        }
        OwnedExprKind::TyPtr(_)
        | OwnedExprKind::TyOptional(_)
        | OwnedExprKind::TyTraitObject(_)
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
        _ => {
            let ty = expected.unwrap_or(TypeRef::from_closed(TermId::VOID));
            let e = elab.body.emit_unit(ty, range);
            Ok((e, ty))
        }
    }
}

// ── Expression Sub-Elaborators ──────────────────────────────────────────────

fn elaborate_literal(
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
            let ty = TypeRef::from_closed(TermId::SYMBOL);
            Ok((elab.body.emit_lit_sym(sym, ty, range), ty))
        }
        OwnedLit::Integer(raw) => {
            let (digits, suffix_ty) = split_numeric_suffix(raw);
            let ty = suffix_ty
                .map(TypeRef::from_closed)
                .or_else(|| expected.filter(|e| is_integer_type(elab.pool(), e.core)))
                .unwrap_or_else(|| {
                    if elab.modal.contains(UnitModalFlags::IN_COMPTIME) {
                        TypeRef::from_closed(TermId::INTEGER)
                    } else {
                        TypeRef::from_closed(TermId::I32)
                    }
                });
            let clean = digits.replace('_', "");
            let (neg, body) = match clean.strip_prefix('-') {
                Some(rest) => (true, rest),
                None => (false, clean.as_str()),
            };
            let (radix, num_digits) = if let Some(h) =
                body.strip_prefix("0x").or_else(|| body.strip_prefix("0X"))
            {
                (16, h)
            } else if let Some(b) = body.strip_prefix("0b").or_else(|| body.strip_prefix("0B")) {
                (2, b)
            } else if let Some(o) = body.strip_prefix("0o").or_else(|| body.strip_prefix("0O")) {
                (8, o)
            } else {
                (10, body)
            };
            if is_unsigned_int_type(elab.pool(), ty.core) {
                if !neg {
                    if let Ok(v) = u64::from_str_radix(num_digits, radix) {
                        return Ok((elab.body.emit_lit_u64(v, ty, range), ty));
                    }
                }
            } else if let Ok(mag) = u64::from_str_radix(num_digits, radix) {
                if !neg && mag <= i64::MAX as u64 {
                    return Ok((elab.body.emit_lit_i64(mag as i64, ty, range), ty));
                } else if neg && mag <= (i64::MAX as u64) + 1 {
                    let v = (-(mag as i128)) as i64;
                    return Ok((elab.body.emit_lit_i64(v, ty, range), ty));
                }
            }
            let sym = elab.intern_sym(&clean);
            Ok((
                elab.body
                    .emit_lit_pending_num(false, clean.starts_with('-'), sym, ty, range),
                ty,
            ))
        }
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
        let (se, _) = elaborate_expr(exec, elab, file, s, None)?;
        stmts.push(se);
    }
    let (tail, ty) = match blk.expr {
        Some(te) => {
            let (e, t) = elaborate_expr(exec, elab, file, te, expected)?;
            (e, t)
        }
        None => (ExprId::NONE, TypeRef::from_closed(TermId::VOID)),
    };
    elab.locals.pop_scope();
    let e = elab
        .body
        .emit_block(&stmts, tail, ty, UnitElab::to_range(blk.span));
    Ok((e, ty))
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
    for slot in &elab.locals.slots {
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
    }

    let prev_modal = elab.modal;
    elab.modal |= UnitModalFlags::IN_COMPTIME;
    std::mem::swap(&mut elab.body, &mut ct_builder);
    std::mem::swap(&mut elab.locals, &mut ct_locals);
    let blk_res = elaborate_block(exec, elab, file, blk, expected);
    std::mem::swap(&mut elab.locals, &mut ct_locals);
    std::mem::swap(&mut elab.body, &mut ct_builder);
    elab.modal = prev_modal;

    let (root, ty) = blk_res?;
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
            Err(vm_err) => {
                if !elab.undo.in_speculative_probe() {
                    let diag = elab.emit_error(
                        span,
                        Some(2501),
                        format!("comptime evaluation failed: {vm_err}"),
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
    if is_inline {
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
    }

    let (cond_e, _) = elaborate_expr(
        exec,
        elab,
        file,
        cond_id,
        Some(TypeRef::from_closed(TermId::BOOL)),
    )?;

    // Elaborate `then` branch with occurrence-typing refinements scoped via `LocalUndoLog`!
    let then_cp = elab.begin_attempt(AttemptMode::RetainCode);
    apply_occurrence_refinement(exec, elab, file, cond_id, true);
    let then_res = elaborate_block(exec, elab, file, then_blk, expected);
    let (then_e, then_ty) = match then_res {
        Ok(v) => {
            elab.rollback_attempt(then_cp, true);
            v
        }
        Err(e) => {
            elab.rollback_attempt(then_cp, false);
            return Err(e);
        }
    };

    let (else_e, res_ty) = match else_opt {
        Some(el_id) => {
            let else_cp = elab.begin_attempt(AttemptMode::RetainCode);
            apply_occurrence_refinement(exec, elab, file, cond_id, false);
            let else_res = elaborate_expr(exec, elab, file, el_id, expected.or(Some(then_ty)));
            match else_res {
                Ok((ee, _ety)) => {
                    elab.rollback_attempt(else_cp, true);
                    (ee, expected.unwrap_or(then_ty))
                }
                Err(e) => {
                    elab.rollback_attempt(else_cp, false);
                    return Err(e);
                }
            }
        }
        None => (ExprId::NONE, TypeRef::from_closed(TermId::VOID)),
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
    // Dynamic fallback when condition is open/parametric.
    let (cond_e, _) = elaborate_expr(
        exec,
        elab,
        file,
        cond_id,
        Some(TypeRef::from_closed(TermId::BOOL)),
    )?;
    let (then_e, then_ty) = elaborate_expr(exec, elab, file, then_id, expected)?;
    let (else_e, res_ty) = match else_opt {
        Some(el) => (
            elaborate_expr(exec, elab, file, el, expected.or(Some(then_ty)))?.0,
            expected.unwrap_or(then_ty),
        ),
        None => (ExprId::NONE, TypeRef::from_closed(TermId::VOID)),
    };
    let e = elab
        .body
        .emit_if(cond_e, then_e, else_e, res_ty, UnitElab::to_range(span));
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

    if is_inline {
        // `inline when`: evaluate arm conditions in source order at comptime; select the FIRST
        // arm whose condition is provably true (or fallback `cond == None`), pushing negations
        // of prior arms into `LocalPtcStack` for full occurrence typing!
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
                        None => break, // Open condition: fall back to dynamic nested `if`.
                    }
                }
            }
        }
        elab.rollback_attempt(outer_cp, false);
    }

    // Dynamic `when` chain -> nested `Op::If` right-to-left.
    let mut cur: Option<(ExprId, TypeRef)> = None;
    for arm in arms.iter().rev() {
        let arm_range = UnitElab::to_range(arm.span);
        match arm.cond {
            None => {
                cur = Some(elaborate_expr(exec, elab, file, arm.body, expected)?);
            }
            Some(cond_id) => {
                let (c_e, _) = elaborate_expr(
                    exec,
                    elab,
                    file,
                    cond_id,
                    Some(TypeRef::from_closed(TermId::BOOL)),
                )?;
                let (b_e, b_ty) = elaborate_expr(exec, elab, file, arm.body, expected)?;
                let (else_e, res_ty) = match cur {
                    Some((ee, ety)) => (
                        ee,
                        expected.unwrap_or(if b_ty.core != TermId::NEVER {
                            b_ty
                        } else {
                            ety
                        }),
                    ),
                    None => (ExprId::NONE, TypeRef::from_closed(TermId::VOID)),
                };
                let if_e = elab.body.emit_if(c_e, b_e, else_e, res_ty, arm_range);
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
    let (scrut_e, scrut_ty) = elaborate_expr(exec, elab, file, scrut_id, None)?;

    let mut ir_arms = SmallVec::<[MatchArmRef; 8]>::with_capacity(arms.len());
    let mut pa_arms = Vec::with_capacity(arms.len());
    let mut res_ty = expected;

    for (idx, arm) in arms.iter().enumerate() {
        elab.locals.push_scope();
        let el_pat = elaborate_pattern(exec, elab, file, arm.pat, scrut_ty, false)?;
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
        let (body_e, body_ty) = elaborate_expr(exec, elab, file, arm.body, res_ty)?;
        if res_ty.is_none() && body_ty.core != TermId::NEVER {
            res_ty = Some(body_ty);
        }
        elab.locals.pop_scope();

        ir_arms.push(MatchArmRef {
            pattern: el_pat.pat_id,
            guard: guard_e,
            body: body_e,
        });
        if let Ok(pa_arm) = PaMatchArm::new(idx, el_pat.pa_pat, arm.guard.is_some()) {
            pa_arms.push(pa_arm);
        }
    }

    let plan_idx = compile_match_plan(exec, elab, scrut_ty, pa_arms, arms, span);
    let final_ty = res_ty.unwrap_or(TypeRef::from_closed(TermId::VOID));
    let e = elab
        .body
        .emit_match(scrut_e, plan_idx, &ir_arms, final_ty, range);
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
    arms: &[OwnedPatternArm],
    expected: Option<TypeRef>,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    let range = UnitElab::to_range(span);
    let (scrut_e, scrut_ty) = elaborate_expr(exec, elab, file, value_id, None)?;

    // Determine success / remaining-error result type from `scrut_ty` and `expected`.
    let (err_pat_ty, ok_ty) = match elab.pool().view(scrut_ty.core) {
        TermData::DeferredErrorResult { result, .. } => {
            let res_tr = TypeRef::new(result, scrut_ty.env);
            let out_ty = match expected {
                Some(exp) if exp.core != TermId::ANY_TYPE => exp,
                _ => res_tr,
            };
            (TypeRef::from_closed(TermId::ANY_TYPE), out_ty)
        }
        TermData::ErrorResult { errors, result } => {
            let pat_ty = if errors.len() == 1 {
                TypeRef::from_closed(errors[0])
            } else {
                TypeRef::from_closed(TermId::ANY_TYPE)
            };
            let res_tr = TypeRef::new(result, scrut_ty.env);
            let out_ty = match expected {
                Some(exp) if exp.core != TermId::ANY_TYPE => exp,
                _ => res_tr,
            };
            (pat_ty, out_ty)
        }
        _ => (
            TypeRef::from_closed(TermId::ANY_TYPE),
            expected.unwrap_or(scrut_ty),
        ),
    };

    let mut ir_arms = SmallVec::<[MatchArmRef; 8]>::with_capacity(arms.len());
    let mut pa_arms = Vec::with_capacity(arms.len());

    for (idx, arm) in arms.iter().enumerate() {
        elab.locals.push_scope();
        let el_pat = elaborate_pattern(exec, elab, file, arm.pat, err_pat_ty, false)?;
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
        let (body_e, _body_ty) = elaborate_expr(exec, elab, file, arm.body, Some(ok_ty))?;
        elab.locals.pop_scope();

        ir_arms.push(MatchArmRef {
            pattern: el_pat.pat_id,
            guard: guard_e,
            body: body_e,
        });
        if let Ok(pa_arm) = PaMatchArm::new(idx, el_pat.pa_pat, arm.guard.is_some()) {
            pa_arms.push(pa_arm);
        }
    }

    // Error-handling (`catch`, `expr! { arms }`) is a partial handler: any unhandled error
    // variants propagate into the surrounding error row, so skip exhaustiveness E2301 without
    // injecting a synthetic wildcard arm (preserving real reachability diagnostics on user arms).
    let plan_idx = crate::patterns::compile_match_plan_opts(
        exec, elab, err_pat_ty, pa_arms, arms, span, false,
    );
    let e = elab
        .body
        .emit_match(scrut_e, plan_idx, &ir_arms, ok_ty, range);
    Ok((e, ok_ty))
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
    for a in args {
        let ae = match a {
            OwnedArg::Positional(e)
            | OwnedArg::Named(_, e)
            | OwnedArg::Implicit(e)
            | OwnedArg::Expand(e)
            | OwnedArg::PostLambda(e) => *e,
        };
        let (ir_a, _) = elaborate_expr(exec, elab, file, ae, None)?;
        idx_exprs.push(ir_a);
    }
    let idx0 = idx_exprs.first().copied().unwrap_or(ExprId::NONE);

    // Peel pointer auto-deref on base.
    let inner_core = match elab.pool().view(base_ty.core) {
        TermData::Pointer(inner) => inner,
        _ => base_ty.core,
    };

    // 1. `BitVec<N>` bit indexing / slicing (`bits[15..16]`, `bits[0]`).
    if let TermData::Primitive(Primitive::BitVec(w)) = elab.pool().view(inner_core) {
        let res_ty = expected.unwrap_or_else(|| {
            TypeRef::from_closed(
                elab.pool()
                    .intern_term(elab.tid(), &TermKey::Primitive(Primitive::BitVec(w))),
            )
        });
        let e = elab
            .body
            .emit_binary(body_ir::RawOp::BIT_INDEX, base_e, idx0, res_ty, range);
        return Ok((e, res_ty));
    }

    // 2. Try inherent/trait `index` method on receiver (e.g., `Slice`, `Vec`, `Array`, `List`).
    let idx_sym = elab.intern_sym("index");
    let inner_inf = elab.inf.frozen(TypeRef::new(inner_core, base_ty.env));
    let inherent = resolve_inherent_members(elab.pt, &elab.inf, inner_inf, idx_sym);
    if let Some(&method_decl) = inherent.first() {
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

    // 3. Structural fallback for `List<T>` / `Array<T, N>` / `Slice<T>` / `Vec<T>` / `Tuple`.
    let elem_core = match elab.pool().view(inner_core) {
        TermData::Nominal { args: targs, .. } | TermData::NormalForm { args: targs, .. } => {
            targs.first().copied()
        }
        TermData::Tuple(ts) => ts.first().copied(),
        _ => None,
    };
    let is_comptime = elab.modal.contains(UnitModalFlags::IN_COMPTIME)
        || matches!(
            elab.body.header.phase(),
            Some(body_ir::FunctionPhase::Comptime | body_ir::FunctionPhase::NormalForm)
        );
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

    let mut explicit_clause_terms: SmallVec<[TermId; 4]> = SmallVec::new();
    let mut explicit_named_clauses: SmallVec<[(&str, OwnedExprId); 4]> = SmallVec::new();
    if !explicit_clause_hir.is_empty() {
        let scope = current_type_scope(elab);
        for a in explicit_clause_hir {
            match a {
                OwnedArg::Positional(ae) | OwnedArg::Implicit(ae) | OwnedArg::Expand(ae) => {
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
                        let subj_inf = elab.inf.frozen(TypeRef::from_closed(subj_ty));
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
                            let mut combined_clauses: SmallVec<[TermId; 4]> = SmallVec::new();
                            if let TermData::Nominal { args: nom_args, .. } =
                                elab.pool().view(subj_ty)
                            {
                                combined_clauses.extend_from_slice(&nom_args);
                            }
                            combined_clauses.extend_from_slice(&trait_args_vec);
                            combined_clauses.extend_from_slice(&explicit_clause_terms);
                            return finish_decl_call_full(
                                exec,
                                elab,
                                file,
                                method_decl,
                                Vec::new(),
                                &combined_clauses,
                                &explicit_named_clauses,
                                &[],
                                args,
                                expected,
                                Some(subj_ty),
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

        // 1a. Type-level receiver: `Type.align_of(T)`, `Layout.new(...)`, `Self.of()`, `Enum.Variant(...)`.
        if let Some(target_ty) = try_eval_type_receiver(exec, elab, file, *recv_id)? {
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
                            let mut payload_exprs = SmallVec::<[ExprId; 4]>::new();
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
                                        subst_term(elab.pool(), elab.tid(), f.ty, 0, &enum_args_vec)
                                    };
                                    TypeRef::from_closed(inst_ty)
                                });
                                let (ir_a, _) = elaborate_expr(exec, elab, file, ae, f_exp)?;
                                payload_exprs.push(ir_a);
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
            let mut target_method = if let Some(&m) = inherent.first() {
                Some(m)
            } else {
                find_trait_method_for_receiver(exec, elab, target_inf, method_sym)
            };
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
                // Prepend ONLY the receiver's explicitly written generic arguments (e.g.
                // `Slice<T>.from_raw_parts(...)` or `Vec<u8, .A = A, .allocator = a>.new()`)
                // — NEVER defaulted trailing optional params (`.A = DefaultAllocator`) — so
                // `PathBuf.new()` and `Vec<JsonNode>.with_capacity(...)` infer `A, allocator`
                // from arguments / expected type before falling back to defaults!
                let explicit_recv_count = match &file.expr(*recv_id).kind {
                    OwnedExprKind::NFApplication(_, rargs)
                    | OwnedExprKind::Application(_, rargs) => rargs.len(),
                    OwnedExprKind::Path { segments, .. } => {
                        segments.last().map_or(0, |s| s.args.len())
                    }
                    _ => 0,
                };
                let mut combined_clauses: SmallVec<[TermId; 4]> = SmallVec::new();
                let mut fallback_clauses: SmallVec<[TermId; 4]> = SmallVec::new();
                if let TermData::Nominal { args: nom_args, .. } = elab.pool().view(target_ty) {
                    let take_n = explicit_recv_count.min(nom_args.len());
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
                    &explicit_named_clauses,
                    &fallback_clauses,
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
                        let search_inf = elab.inf.frozen(TypeRef::new(search_ty, inner_ty.env));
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
                        if let ImplSelection::Selected(s) = select_impl_driving(
                            elab.pt,
                            exec,
                            &mut elab.inf,
                            &qctx,
                            &caps,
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
                        if let TermData::Pointer(inner) = elab.pool().view(search_ty) {
                            search_ty = inner;
                        } else {
                            break;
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
                        combined_clauses.extend_from_slice(&trait_args_vec);
                        combined_clauses.extend_from_slice(&explicit_clause_terms);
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
            let search_inf = elab.inf.frozen(TypeRef::new(search_ty, recv_ty.env));
            let inherent = resolve_inherent_members(elab.pt, &elab.inf, search_inf, method_sym);
            if let Some(&m) = inherent.first() {
                target_method = Some(m);
                break;
            }
            if let Some(m) = find_trait_method_for_receiver(exec, elab, search_inf, method_sym) {
                target_method = Some(m);
                break;
            }
            if let TermData::Pointer(inner) = elab.pool().view(search_ty) {
                search_ty = inner;
            } else {
                break;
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
                    let e = elab.body.emit_unary_conv(
                        body_ir::UnaryConvOp::PrimitiveConvert,
                        recv_e,
                        target_ty,
                        range,
                    );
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
        let res_ty = expected.unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE));
        // Use a high variant namespace (0x1000_0000 | expr_id) so target intrinsics never collide
        // with `comptime_intrinsic::LIST_*` (1..=4) or `TYPE_*` (101..=109).
        let e = elab.body.emit_intrinsic(
            DeclId(u32::MAX),
            0x1000_0000 | intr_expr.0,
            None,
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
        let e = elab.body.emit_intrinsic(
            DeclId(u32::MAX - 1),
            0x2000_0000 | bsym.0,
            None,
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
                        let mut eff_args: SmallVec<[TermId; 4]> = nom_args;
                        if eff_args.is_empty() && !explicit_clause_terms.is_empty() {
                            eff_args.extend_from_slice(&explicit_clause_terms);
                        }
                        let mut ordered_exprs: Vec<Option<OwnedExprId>> = vec![None; fields.len()];
                        let mut fallback_pos: Vec<OwnedExprId> = Vec::new();
                        if args.len() == 1 {
                            if let OwnedArg::Positional(arg0) = args[0] {
                                if let OwnedExprKind::Object(entries) = &file.expr(arg0).kind {
                                    for (ei, ent) in entries.iter().enumerate() {
                                        match ent {
                                            OwnedObjectEntry::Property(fname, ve, _) => {
                                                let fsym = elab.intern_sym(fname);
                                                if let Some(pos) =
                                                    fields.iter().position(|f| f.name == fsym)
                                                {
                                                    ordered_exprs[pos] = Some(*ve);
                                                } else {
                                                    fallback_pos.push(*ve);
                                                }
                                            }
                                            OwnedObjectEntry::Value(ve) => {
                                                if ei < ordered_exprs.len() {
                                                    ordered_exprs[ei] = Some(*ve);
                                                } else {
                                                    fallback_pos.push(*ve);
                                                }
                                            }
                                        }
                                    }
                                } else {
                                    fallback_pos.push(arg0);
                                }
                            }
                        } else {
                            for (ai, a) in args.iter().enumerate() {
                                match a {
                                    OwnedArg::Named(fname, ve) => {
                                        let fsym = elab.intern_sym(fname);
                                        if let Some(pos) =
                                            fields.iter().position(|f| f.name == fsym)
                                        {
                                            ordered_exprs[pos] = Some(*ve);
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
                                        } else {
                                            fallback_pos.push(*ve);
                                        }
                                    }
                                }
                            }
                        }
                        let mut ir_fields = SmallVec::<[ExprId; 8]>::new();
                        for (fi, f) in fields.iter().enumerate() {
                            let fty_core = if eff_args.is_empty() {
                                f.ty
                            } else {
                                subst_term(elab.pool(), elab.tid(), f.ty, 0, &eff_args)
                            };
                            let f_exp = TypeRef::from_closed(fty_core);
                            if let Some(ve) = ordered_exprs[fi] {
                                let (fe, _) = elaborate_expr(exec, elab, file, ve, Some(f_exp))?;
                                ir_fields.push(fe);
                            } else {
                                ir_fields.push(elab.body.emit_unit(f_exp, range));
                            }
                        }
                        for ve in fallback_pos {
                            let (fe, _) = elaborate_expr(exec, elab, file, ve, None)?;
                            ir_fields.push(fe);
                        }
                        let res_core = elab.pool().intern_term(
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
                            .unwrap_or_else(|| TypeRef::from_closed(res_core));
                        let e = elab.body.emit_record(nom_decl, &ir_fields, res_ty, range);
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
            // Normal-form head application (NEVER unfolds!).
            if is_nf_app || meta.kind == DeclKind::NormalFormHead {
                let scope = current_type_scope(elab);
                let mut nf_args = SmallVec::<[TermId; 8]>::with_capacity(args.len());
                for a in args {
                    if let OwnedArg::Positional(ae) | OwnedArg::Named(_, ae) = a {
                        nf_args.push(eval_type_expr(exec, elab.pt, file, *ae, &scope)?);
                    }
                }
                let nf_term = elab.pool().intern_term(
                    elab.tid(),
                    &TermKey::NormalForm {
                        head: decl,
                        sort: Sort::Type,
                        args: &nf_args,
                    },
                );
                let ty_ty = TypeRef::from_closed(TermId::TYPE);
                let e = elab
                    .body
                    .emit_type_value(TypeRef::from_closed(nf_term), ty_ty, range);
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
            args,
            expected,
            None,
            span,
        );
    }

    // 3. Indirect / closure / function-value call.
    let (callee_e, callee_ty) = elaborate_expr(exec, elab, file, callee_id, None)?;
    let (param_tys, ret_ty) = extract_callable_sig(elab.pool(), callee_ty.core);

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
        let (ir_a, _) = elaborate_expr(exec, elab, file, ae, p_exp)?;
        arg_exprs.push(ir_a);
    }

    let final_ret = expected.unwrap_or(TypeRef::new(ret_ty, callee_ty.env));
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
        raw_args,
        expected,
        self_override,
        span,
    )
}

#[allow(clippy::too_many_arguments)]
fn finish_decl_call_full(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    decl: DeclId,
    mut pre_args: Vec<(ExprId, TypeRef)>,
    explicit_clause_terms: &[TermId],
    explicit_named_clauses: &[(&str, OwnedExprId)],
    fallback_clauses: &[TermId],
    raw_args: &[OwnedArg],
    expected: Option<TypeRef>,
    self_override: Option<TermId>,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    let range = UnitElab::to_range(span);
    let sig_data = *elab.pt.ensure_decl_sig(decl, exec)?;
    let meta = elab.pt.fcu.decls.meta(decl).copied();
    let type_param_decls = decode_param_decls(elab.pool(), sig_data.type_params);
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

    for &(name, expr_id) in &named_args {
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
                }
            } else {
                let scope = current_type_scope(elab);
                if let Ok(cterm) = eval_type_expr(exec, elab.pt, file, expr_id, &scope) {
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
                }
            }
        } else {
            // Ordinary named optional value parameter (e.g. `.max_depth = 64usize`).
            let _ = elaborate_expr(exec, elab, file, expr_id, None)?;
        }
    }

    // Two-pass cooperative sibling-argument inference (`calls.rs`):
    // Pass 1: Elaborate non-closure positional arguments first so they solve `clause_metas`!
    let mut elaborated_pos: SmallVec<[Option<(ExprId, TypeRef)>; 8]> =
        SmallVec::from_elem(None, positional_hir.len());
    let base_offset = pre_args.len();
    // Track dependent value/type arguments (`comptime T: Type, values: List<T>`) to substitute
    // `Bound(0, k)` in subsequent parameter types and return types.
    let mut dep_param_vals: SmallVec<[TermId; 8]> =
        SmallVec::from_elem(TermId::ANY_TYPE, param_tys.len());
    let mut has_dep_param_val = false;

    for (i, &arg_expr) in positional_hir.iter().enumerate() {
        if matches!(
            file.expr(arg_expr).kind,
            OwnedExprKind::Closure { .. }
                | OwnedExprKind::Lit(OwnedLit::Integer(_) | OwnedLit::Float(_))
        ) {
            continue;
        }
        let param_idx = base_offset + i;
        let param_exp = param_tys.get(param_idx).copied().and_then(|pt| {
            let pt_dep = if has_dep_param_val {
                subst_term(elab.pool(), elab.tid(), pt, 0, &dep_param_vals)
            } else {
                pt
            };
            if clause_metas.is_empty() {
                Some(TypeRef::from_closed(pt_dep))
            } else {
                let shifted = semantic_pool::shift_bound(elab.pool(), elab.tid(), pt_dep, -1, 1);
                let inst = elab
                    .inf
                    .instantiate(shifted, fcu::RuntimeEnvId::EMPTY, &clause_metas);
                freeze_type_ref(&elab.inf, elab.pool(), elab.tid(), inst).ok()
            }
        });
        let (ir_a, a_ty) = elaborate_expr(exec, elab, file, arg_expr, param_exp)?;
        if param_idx < dep_param_vals.len() {
            match elab.body.expr_view(ir_a) {
                body_ir::ExprView::TypeValue(tr) | body_ir::ExprView::ComptimeValue(tr) => {
                    dep_param_vals[param_idx] = tr.core;
                    has_dep_param_val = true;
                }
                _ => {}
            }
        }
        // Unify argument type against instantiated parameter template to solve `clause_metas`!
        if let Some(&param_template) = param_tys.get(param_idx) {
            let pt_dep = if has_dep_param_val {
                subst_term(elab.pool(), elab.tid(), param_template, 0, &dep_param_vals)
            } else {
                param_template
            };
            let param_inf = if clause_metas.is_empty() {
                elab.inf.frozen(TypeRef::from_closed(pt_dep))
            } else {
                let shifted = semantic_pool::shift_bound(elab.pool(), elab.tid(), pt_dep, -1, 1);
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
        elaborated_pos[i] = Some((ir_a, a_ty));
    }

    // Pass 2: Now elaborate deferred closure arguments using the solved parameter types!
    for (i, &arg_expr) in positional_hir.iter().enumerate() {
        if elaborated_pos[i].is_some() {
            continue;
        }
        let param_idx = base_offset + i;
        let param_exp = param_tys.get(param_idx).copied().and_then(|pt| {
            if clause_metas.is_empty() {
                Some(TypeRef::from_closed(pt))
            } else {
                let shifted = semantic_pool::shift_bound(elab.pool(), elab.tid(), pt, -1, 1);
                let inst = elab
                    .inf
                    .instantiate(shifted, fcu::RuntimeEnvId::EMPTY, &clause_metas);
                freeze_type_ref(&elab.inf, elab.pool(), elab.tid(), inst).ok()
            }
        });
        let (ir_a, a_ty) = elaborate_expr(exec, elab, file, arg_expr, param_exp)?;
        elaborated_pos[i] = Some((ir_a, a_ty));
    }

    // Combine receiver + positional args in source order.
    for opt in elaborated_pos {
        if let Some(pair) = opt {
            pre_args.push(pair);
        }
    }

    // Bidirectional return-type inference: unify instantiated `ret_ty` against `expected`
    // (including lifted `ErrorResult.result` / `Optional.inner`) so calls like `HashMap.new()`
    // or `Vec.new()` solve their unsolved `clause_metas` (`K, V, H, A, allocator`)!
    if let Some(exp) = expected {
        if !clause_metas.is_empty() && exp.core != TermId::ANY_TYPE {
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
                    solved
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
            } else if pd.default_val != TermId::ANY_TYPE {
                let def_core = subst_term(
                    elab.pool(),
                    elab.tid(),
                    pd.default_val,
                    0,
                    &frozen_core_inputs,
                );
                TypeRef::from_closed(def_core)
            } else if let Some(&fb) = fallback_clauses
                .get(idx)
                .filter(|&&t| t != TermId::ANY_TYPE)
            {
                // Inherit struct-level default clause argument (e.g. `Vec<u8>.with_capacity(n)`
                // where `struct Vec` defines `.A: Type = DefaultAllocator` even if `impl Vec`
                // declares `A: Type` generically)!
                TypeRef::from_closed(fb)
            } else {
                TypeRef::from_closed(TermId::ANY_TYPE)
            }
        };
        frozen_decl_inputs.push(tr);
        frozen_core_inputs.push(tr.core);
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
        let already_active = elab.pt.fcu.units.lookup(inst_unit).is_some_and(|slot_idx| {
            matches!(
                elab.pt.fcu.units.slot(slot_idx).load_decoded(),
                fcu::DecodedState::InProgress { .. } | fcu::DecodedState::Done { .. }
            )
        });
        let is_mounted_upstream =
            meta.is_some_and(|m| elab.pt.fcu.packages.mounted_flimg(m.pkg).is_some());
        if !already_active && !is_mounted_upstream && inst_unit != elab.unit {
            let _ = elab.pt.ensure_open_instance(inst_id, exec)?;
        }
    }

    // Only attach a non-empty `call_env` if `inst_ret_core` actually contains runtime `Hole`s!
    // Closed primitives (`u64`, `usize`, `bool`, `void`) NEVER depend on a `RuntimeEnvId`.
    let ret_env = if call_env != fcu::RuntimeEnvId::EMPTY
        && term_contains_hole(elab.pool(), inst_ret_core, 0)
    {
        call_env
    } else {
        fcu::RuntimeEnvId::EMPTY
    };
    let final_ret = expected.unwrap_or(TypeRef::new(inst_ret_core, ret_env));
    let callee_fn = elab
        .body
        .emit_function(decl, TypeRef::from_closed(sig_data.sig), range);

    let call_e = if env_arg_exprs.is_empty() {
        let simple_args: SmallVec<[ExprId; 8]> = pre_args.iter().map(|&(e, _)| e).collect();
        elab.body
            .emit_call_simple(callee_fn, &simple_args, final_ret, range)
    } else {
        let call_args: SmallVec<[CallArgument; 8]> = pre_args
            .iter()
            .enumerate()
            .map(|(idx, &(value, _))| CallArgument {
                parameter: idx as u32,
                passing: ArgumentPassing::Value,
                is_default: false,
                value,
            })
            .collect();
        elab.body
            .emit_call(callee_fn, &call_args, &env_arg_exprs, &[], final_ret, range)
    };

    Ok((call_e, final_ret))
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

    // Type-level projection: `u64.MAX`, `Self.MIN`, `MyEnum.UnitVariant`, associated const/fn ref!
    let field_sym = elab.intern_sym(field_name);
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
        let assoc_decl = if let Some(&m) = inherent.first() {
            Some(m)
        } else {
            find_trait_method_for_receiver(exec, elab, target_inf, field_sym)
        };
        if let Some(member_decl) = assoc_decl {
            return elaborate_decl_ref(exec, elab, member_decl, expected, span);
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
                        let fty = TypeRef::new(fty_core, base_ty.env);
                        let e = if is_ptr {
                            let ptr_fty = TypeRef::new(
                                elab.pool()
                                    .intern_term(elab.tid(), &TermKey::Pointer(fty.core)),
                                fty.env,
                            );
                            elab.body.emit_ptr_field(
                                base_e,
                                OptDeclId::some(decl),
                                idx as u32,
                                ptr_fty,
                                range,
                            )
                        } else {
                            elab.body.emit_field(
                                base_e,
                                OptDeclId::some(decl),
                                idx as u32,
                                fty,
                                range,
                            )
                        };
                        return Ok((e, fty));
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
            TypeRef::from_closed(eval_type_expr(exec, elab.pt, file, ty_e, &scope)?)
        } else if let Some((ref exp_params, _)) = expected_sig {
            exp_params
                .get(idx)
                .copied()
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
        Some(rt) => Some(TypeRef::from_closed(eval_type_expr(
            exec, elab.pt, file, rt, &scope,
        )?)),
        None => expected_sig.map(|(_, r)| TypeRef::from_closed(r)),
    };

    let (body_e, body_ty) = if !body_id.is_none() {
        elaborate_expr(exec, elab, file, file.body(body_id).value, ret_exp)?
    } else {
        let t = ret_exp.unwrap_or(TypeRef::from_closed(TermId::VOID));
        (elab.body.emit_unit(t, range), t)
    };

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

    let sig_core = elab.pool().intern_term(
        elab.tid(),
        &TermKey::Function {
            params: &param_specs,
            result: body_ty.core,
        },
    );
    let clos_core = if env_tys.is_empty() {
        sig_core
    } else {
        elab.pool().intern_term(
            elab.tid(),
            &TermKey::Closure {
                environment: &env_tys,
                signature: sig_core,
            },
        )
    };
    let clos_ty = TypeRef::from_closed(clos_core);
    let e = elab
        .body
        .emit_closure(&param_locals, &cap_specs, body_e, clos_ty, range);
    Ok((e, clos_ty))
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
            let ty = TypeRef::from_closed(cv.ty);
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
            let e = elab.body.emit_static_address(decl, ptr_ty, range);
            Ok((e, ptr_ty))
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
            let sig = elab.pt.ensure_decl_sig(decl, exec)?.sig;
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
    _rhs_ty: TypeRef,
    range: SourceRange,
) -> ElabResult<(ExprId, TypeRef)> {
    let void_ty = TypeRef::from_closed(TermId::VOID);
    match &file.expr(lhs_id).kind {
        OwnedExprKind::ResolvedLocal(name, hid) | OwnedExprKind::ResolvedFnParam(name, hid) => {
            if let Some(local) = elab.locals.lookup_hir(*hid).or_else(|| {
                let s = elab.intern_sym(name);
                elab.locals.lookup_name(s)
            }) {
                elab.mark_local_written(local);
                let e = elab.body.emit_assign(local, &[], rhs_e, void_ty, range);
                return Ok((e, void_ty));
            }
        }
        OwnedExprKind::UnresolvedIdent(name) => {
            let sym = elab.intern_sym(name);
            if let Some(local) = elab.locals.lookup_name(sym) {
                elab.mark_local_written(local);
                let e = elab.body.emit_assign(local, &[], rhs_e, void_ty, range);
                return Ok((e, void_ty));
            }
        }
        OwnedExprKind::Deref(ptr_expr) => {
            let (ptr_e, _) = elaborate_expr(exec, elab, file, *ptr_expr, None)?;
            let e = elab.body.emit_write_ptr(ptr_e, rhs_e, void_ty, range);
            return Ok((e, void_ty));
        }
        _ => {}
    }
    Ok((elab.body.emit_unit(void_ty, range), void_ty))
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
            elab.body
                .emit_binary(body_ir::RawOp::LIST_CONCAT, lhs, rhs, ty, range)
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
/// `is_default_allocator(alloc)`, or a `comptime` call) to a concrete `bool`.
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
        OwnedExprKind::Binary(OwnedBinOp::Eq | OwnedBinOp::Ne, l, r) => {
            let is_eq = matches!(
                file.expr(cond_id).kind,
                OwnedExprKind::Binary(OwnedBinOp::Eq, _, _)
            );
            let scope = current_type_scope(elab);
            let lt = eval_type_expr(exec, elab.pt, file, *l, &scope).ok()?;
            let rt = eval_type_expr(exec, elab.pt, file, *r, &scope).ok()?;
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
                    // Direct structural check on closed concrete types (never unfolds NormalForm!).
                    if lt == rt {
                        Some(is_eq)
                    } else if is_closed_concrete_term(elab.pool(), lt)
                        && is_closed_concrete_term(elab.pool(), rt)
                    {
                        Some(!is_eq)
                    } else {
                        None
                    }
                }
            }
        }
        OwnedExprKind::Application(callee, args) => {
            // Recognize `is_default_allocator(alloc)`!
            if matches!(
                &file.expr(*callee).kind,
                OwnedExprKind::UnresolvedIdent(_) | OwnedExprKind::Path { .. }
            ) {
                let name = match &file.expr(*callee).kind {
                    OwnedExprKind::UnresolvedIdent(n) => n.as_str(),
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
            None
        }
        _ => None,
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

            // Case 2: Type proposition `T == U` / `T != U` pushed directly into `LocalPtcStack`!
            let scope = current_type_scope(elab);
            if let (Ok(lt), Ok(rt)) = (
                eval_type_expr(exec, elab.pt, file, *l, &scope),
                eval_type_expr(exec, elab.pt, file, *r, &scope),
            ) {
                let lhs = TypeRef::from_closed(lt);
                let rhs = TypeRef::from_closed(rt);
                if eq_branch {
                    elab.ptc.assume(Formula::type_eq(lhs, rhs));
                } else {
                    elab.ptc.assume(Formula::type_neq(lhs, rhs));
                }
            }
        }
        _ => {}
    }
}

fn unify_expected(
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
    // Unwrap `Lift(inner)` transparency for runtime-dependent types.
    let found_unwrapped = match elab.pool().view(found.core) {
        TermData::Lift(inner) => TypeRef::new(inner, found.env),
        _ => found,
    };
    let expected_unwrapped = match elab.pool().view(expected.core) {
        TermData::Lift(inner) => TypeRef::new(inner, expected.env),
        _ => expected,
    };
    if found_unwrapped == expected_unwrapped {
        return Ok(());
    }
    // `Object` (`TermId::OBJECT`) is Flurry's structural top type for attribute/macro descriptors.
    if expected_unwrapped.core == TermId::OBJECT {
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
        Err(err) => {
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
                if fnd_errs.iter().all(|fe| exp_errs.contains(fe)) {
                    let cp = elab.begin_attempt(AttemptMode::Probe);
                    let ok = unify_expected(
                        elab,
                        TypeRef::new(fnd_res, found_unwrapped.env),
                        TypeRef::new(exp_res, expected_unwrapped.env),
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
                let Some(inner_exp) = next_inner else {
                    break;
                };
                if inner_exp == found_unwrapped
                    || try_unify(elab, inner_exp, found_unwrapped).is_ok()
                {
                    return Ok(());
                }
                cur_exp = inner_exp;
            }
            if !elab.undo.in_speculative_probe() {
                let exp_view = elab.pool().view(expected_unwrapped.core);
                let fnd_view = elab.pool().view(found_unwrapped.core);
                let diag = elab.emit_error(
                    span,
                    Some(2202),
                    format!("type mismatch: {err} (expected {exp_view:?}, found {fnd_view:?})"),
                );
                return Err(ElabError::Failed(diag));
            }
            Err(ElabError::TransitiveFail)
        }
    }
}

fn term_contains_hole(pool: &semantic_pool::SemanticPool, term: TermId, depth: u32) -> bool {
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

fn find_trait_method_for_receiver(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    recv_inf: semantic_pool::InferTermId,
    method_sym: fcu::SymId,
) -> Option<DeclId> {
    // Collect traits in lexical scope: current module, parent modules, AND auto-imported builtin
    // preludes (`builtin`, `meta`, `build`, `attrs`, `verification` — per `AGENTS.md` §5, never `std`).
    let mut traits: SmallVec<[DeclId; 32]> = SmallVec::new();
    let mut push_traits = |ts: Vec<DeclId>| {
        for t in ts {
            if !traits.contains(&t) {
                traits.push(t);
            }
        }
    };
    let mut cur_mod = Some(elab.module);
    while let Some(m) = cur_mod {
        push_traits(elab.pt.fcu.modules.exported_traits(m));
        cur_mod = elab.pt.fcu.modules.parent(m);
    }
    // Scan package root modules (each package registers its root module with `is_pkg_root = true`
    // in topological order, while submodules have `parent(m).is_some()`).
    let mut mod_idx = 0u32;
    loop {
        let m = fcu::ModuleId(mod_idx);
        let is_root = elab.pt.fcu.modules.is_pkg_root(m);
        if is_root {
            push_traits(elab.pt.fcu.modules.exported_traits(m));
        } else if elab.pt.fcu.modules.parent(m).is_none() {
            break;
        }
        mod_idx += 1;
    }
    let phase = if elab.modal.contains(UnitModalFlags::IN_COMPTIME) {
        QueryPhase::Comptime
    } else {
        QueryPhase::Runtime
    };
    let qctx = ImplQueryContext::new(&elab.local_impl_overlay, &elab.mounted_named_impls);
    let caps = CapabilityEnv::new();

    for trait_id in traits {
        let mut world = FcuPtcWorld::new(elab.pt.fcu);
        let mut ptc_adapter = FcuPtcAdapter::new(&elab.ptc, &mut world, elab.tid());
        let mut budget = TyBudget::default();
        let sel = select_impl_driving(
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
        if let ImplSelection::Selected(s) = sel {
            if let Ok(hdr) = elab.pt.ensure_impl_header(s.impl_decl, exec) {
                let methods = decode_decl_slice(elab.pool(), hdr.methods);
                for m_decl in methods {
                    if let Some(meta) = elab.pt.fcu.decls.meta(m_decl) {
                        if meta.name == method_sym {
                            return Some(m_decl);
                        }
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
    if let Some(frame) = elab.captures.last_mut() {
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

fn current_type_scope(elab: &UnitElab<'_, '_, '_>) -> TypeEvalScope {
    let mut scope = TypeEvalScope::new();
    for &(sym, def_id, term, dom) in &elab.clause_scope {
        let name = elab.pool().sym_str(sym).to_string();
        let sort = elab.pool().sort(term);
        scope.params.push((name, def_id, term, dom, sort));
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
    elab: &UnitElab<'_, '_, '_>,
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
            name == "Self" || crate::ingest::builtin_name_to_primitive(name).is_some()
        }
        OwnedExprKind::ResolvedClauseParam(name, def_id) => {
            // A clause param whose domain is `Type` (e.g. `T.foo()`) is type-level!
            let sym = elab.intern_sym(name);
            elab.clause_scope.iter().any(|&(s, did, term, dom)| {
                (did == Some(*def_id) || s == sym)
                    && (dom == TermId::TYPE || elab.pool().sort(term) == Sort::Type)
            })
        }
        OwnedExprKind::ResolvedDef { def_id, .. } => {
            if let Some(decl) = file.resolve_def(def_id.0, def_id.1) {
                elab.pt.fcu.decls.meta(decl).is_some_and(|m| {
                    matches!(
                        m.kind,
                        DeclKind::Struct
                            | DeclKind::SyntheticStruct
                            | DeclKind::Enum
                            | DeclKind::SyntheticEnum
                            | DeclKind::Newtype
                            | DeclKind::TypeAlias
                            | DeclKind::Trait
                            | DeclKind::NormalFormHead
                    )
                })
            } else {
                false
            }
        }
        OwnedExprKind::Path { segments, res } => {
            if let Some((p, i)) = res {
                if let Some(decl) = file.resolve_def(*p, *i) {
                    return elab.pt.fcu.decls.meta(decl).is_some_and(|m| {
                        matches!(
                            m.kind,
                            DeclKind::Struct
                                | DeclKind::SyntheticStruct
                                | DeclKind::Enum
                                | DeclKind::SyntheticEnum
                                | DeclKind::Newtype
                                | DeclKind::TypeAlias
                                | DeclKind::Trait
                                | DeclKind::NormalFormHead
                        )
                    });
                }
            }
            segments.last().is_some_and(|s| {
                s.name == "Self" || crate::ingest::builtin_name_to_primitive(&s.name).is_some()
            })
        }
        OwnedExprKind::Application(head, _) | OwnedExprKind::NFApplication(head, _) => {
            is_type_level_expr(elab, file, *head)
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
    if !is_type_level_expr(elab, file, expr_id) {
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
    let expected_is_ptr = matches!(elab.pool().view(expected_self), TermData::Pointer(_));
    let actual_is_ptr = matches!(elab.pool().view(recv_ty.core), TermData::Pointer(_));
    if expected_is_ptr && !actual_is_ptr {
        // Auto-ref receiver (`x.mut_method()` -> `(&x).mut_method()`).
        let ptr_core = elab
            .pool()
            .intern_term(elab.tid(), &TermKey::Pointer(recv_ty.core));
        let ptr_ty = TypeRef::new(ptr_core, recv_ty.env);
        let addr_e = elab.body.emit_address_of(recv_e, ptr_ty, range);
        (addr_e, ptr_ty)
    } else if !expected_is_ptr && actual_is_ptr {
        // Auto-deref receiver (`ptr.value_method()` -> `(*ptr).value_method()`).
        let TermData::Pointer(inner) = elab.pool().view(recv_ty.core) else {
            return (recv_e, recv_ty);
        };
        let inner_ty = TypeRef::new(inner, recv_ty.env);
        let deref_e = elab.body.emit_read_ptr(recv_e, inner_ty, range);
        (deref_e, inner_ty)
    } else {
        (recv_e, recv_ty)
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
    matches!(
        pool.view(t),
        TermData::Primitive(_) | TermData::Nominal { .. } | TermData::NormalForm { .. }
    )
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
