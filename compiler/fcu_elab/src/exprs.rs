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
    apply_decide_alloc_err, ensure_open_instance_for_call, is_default_allocator_term,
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
            let (rhs_e, rhs_ty) = elaborate_expr(exec, elab, file, *rhs, None)?;
            elaborate_assign_target(exec, elab, file, *lhs, rhs_e, rhs_ty, range)
        }
        OwnedExprKind::AssignOp(op, lhs, rhs) => {
            let (lhs_e, lhs_ty) = elaborate_expr(exec, elab, file, *lhs, None)?;
            let (rhs_e, _rhs_ty) = elaborate_expr(exec, elab, file, *rhs, Some(lhs_ty))?;
            let bin = emit_binary_op(elab, *op, lhs_e, rhs_e, lhs_ty, range);
            elaborate_assign_target(exec, elab, file, *lhs, bin, lhs_ty, range)
        }
        OwnedExprKind::Binary(op, lhs, rhs) => {
            let (l_e, l_ty) = elaborate_expr(exec, elab, file, *lhs, None)?;
            let r_exp = if matches!(op, OwnedBinOp::And | OwnedBinOp::Or | OwnedBinOp::Implies) {
                Some(TypeRef::from_closed(TermId::BOOL))
            } else {
                Some(l_ty)
            };
            let (r_e, _r_ty) = elaborate_expr(exec, elab, file, *rhs, r_exp)?;
            let res_ty = match op {
                OwnedBinOp::Eq
                | OwnedBinOp::Ne
                | OwnedBinOp::Lt
                | OwnedBinOp::Gt
                | OwnedBinOp::Le
                | OwnedBinOp::Ge
                | OwnedBinOp::And
                | OwnedBinOp::Or
                | OwnedBinOp::Implies => TypeRef::from_closed(TermId::BOOL),
                _ => l_ty,
            };
            let e = emit_binary_op(elab, *op, l_e, r_e, res_ty, range);
            Ok((e, res_ty))
        }
        OwnedExprKind::Unary(op, inner) => {
            let (v_e, v_ty) = elaborate_expr(exec, elab, file, *inner, expected)?;
            let e = match op {
                OwnedUnOp::Not => {
                    elab.body
                        .emit_not(v_e, TypeRef::from_closed(TermId::BOOL), range)
                }
                OwnedUnOp::Neg => {
                    if is_float_type(elab.pool(), v_ty.core) {
                        elab.body.emit_float_neg(v_e, v_ty, range)
                    } else {
                        elab.body.emit_int_neg(v_e, v_ty, range)
                    }
                }
            };
            let ty = if *op == OwnedUnOp::Not {
                TypeRef::from_closed(TermId::BOOL)
            } else {
                v_ty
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
                TermData::ErrorResult { result, .. } => TypeRef::new(result, v_ty.env),
                _ => v_ty,
            };
            let e = elab
                .body
                .emit_error_convert(ErrorConversion::Success, v_e, ok_ty, range);
            Ok((e, ok_ty))
        }
        OwnedExprKind::ErrorHandle { value, arms } => {
            elaborate_match_expr(exec, elab, file, *value, arms, expected, span)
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
            elaborate_code_quote(exec, elab, file, *quoted, subs, span)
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
        OwnedExprKind::TakeBitVec(inner) => {
            let (v_e, v_ty) = elaborate_expr(exec, elab, file, *inner, None)?;
            let e = elab
                .body
                .emit_unary_conv(body_ir::UnaryConvOp::TakeBits, v_e, v_ty, range);
            Ok((e, v_ty))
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
            if is_unsigned_int_type(elab.pool(), ty.core) {
                if let Ok(v) = clean.parse::<u64>() {
                    return Ok((elab.body.emit_lit_u64(v, ty, range), ty));
                }
            } else if let Ok(v) = clean.parse::<i64>() {
                return Ok((elab.body.emit_lit_i64(v, ty, range), ty));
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

    let prev_modal = elab.modal;
    elab.modal |= UnitModalFlags::IN_COMPTIME;
    std::mem::swap(&mut elab.body, &mut ct_builder);
    let blk_res = elaborate_block(exec, elab, file, blk, expected);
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

    // 1. Check method-call syntax (`receiver.method(args...)`).
    if let OwnedExprKind::Projection(recv_id, method_name) = &file.expr(callee_id).kind {
        let (recv_e, recv_ty) = elaborate_expr(exec, elab, file, *recv_id, None)?;
        let method_sym = elab.intern_sym(method_name);
        let recv_inf = elab.inf.frozen(recv_ty);

        // Try inherent methods first via `fcu_tyres::resolve_inherent_members` (records `InherentSet` dep!).
        let inherent = resolve_inherent_members(elab.pt, &elab.inf, recv_inf, method_sym);
        let target_method = if let Some(&m) = inherent.first() {
            Some(m)
        } else {
            // Try trait methods via `fcu_tyres::select_impl_driving` (two-phase & `LocalImplOverlay`!).
            find_trait_method_for_receiver(exec, elab, recv_inf, method_sym)
        };

        if let Some(method_decl) = target_method {
            let mut full_args = Vec::with_capacity(1 + args.len());
            full_args.push((recv_e, recv_ty));
            return finish_decl_call(
                exec,
                elab,
                file,
                method_decl,
                full_args,
                args,
                expected,
                span,
            );
        }
    }

    // 2. Direct declaration call (free fn, open fn, normal-form head, comptime fn).
    if let Some(decl) = resolve_expr_to_decl(elab.pt, file, callee_id) {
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
        return finish_decl_call(exec, elab, file, decl, Vec::new(), args, expected, span);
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
    mut pre_args: Vec<(ExprId, TypeRef)>,
    raw_args: &[OwnedArg],
    expected: Option<TypeRef>,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    let range = UnitElab::to_range(span);
    let sig_data = *elab.pt.ensure_decl_sig(decl, exec)?;
    let meta = elab.pt.fcu.decls.meta(decl).copied();
    let type_param_decls = decode_param_decls(elab.pool(), sig_data.type_params);
    let (param_tys, ret_ty) = extract_callable_sig(elab.pool(), sig_data.sig);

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

    // Separate named clause arguments (e.g., `.allocator = &arena`) from positional value args.
    let mut positional_hir: SmallVec<[OwnedExprId; 8]> = SmallVec::new();
    let mut named_args: SmallVec<[(&str, OwnedExprId); 4]> = SmallVec::new();
    for a in raw_args {
        match a {
            OwnedArg::Positional(e) | OwnedArg::PostLambda(e) | OwnedArg::Expand(e) => {
                positional_hir.push(*e);
            }
            OwnedArg::Named(n, e) => named_args.push((n.as_str(), *e)),
            OwnedArg::Implicit(e) => positional_hir.push(*e),
        }
    }

    // Extract any explicit `quote .allocator` runtime argument & its `RuntimeAtom`!
    let mut env_arg_exprs: SmallVec<[ExprId; 4]> = SmallVec::new();
    let mut explicit_runtime_deps: SmallVec<[(TypeRef, TypeRef); 4]> = SmallVec::new();

    for &(name, expr_id) in &named_args {
        if name == "allocator" || has_runtime_quote_param {
            let (val_e, val_ty) = elaborate_expr(exec, elab, file, expr_id, None)?;
            let dep_tr = extract_runtime_identity_of_expr(elab, file, expr_id, val_e, val_ty);
            env_arg_exprs.push(val_e);
            explicit_runtime_deps.push((dep_tr, val_ty));
        }
    }

    // Two-pass cooperative sibling-argument inference (`calls.rs`):
    // Pass 1: Elaborate non-closure positional arguments first so they solve `clause_metas`!
    let mut elaborated_pos: SmallVec<[Option<(ExprId, TypeRef)>; 8]> =
        SmallVec::from_elem(None, positional_hir.len());
    let base_offset = pre_args.len();

    for (i, &arg_expr) in positional_hir.iter().enumerate() {
        if matches!(file.expr(arg_expr).kind, OwnedExprKind::Closure { .. }) {
            continue;
        }
        let param_idx = base_offset + i;
        let param_exp = param_tys.get(param_idx).copied().and_then(|pt| {
            if clause_metas.is_empty() {
                Some(TypeRef::from_closed(pt))
            } else {
                let inst = elab
                    .inf
                    .instantiate(pt, fcu::RuntimeEnvId::EMPTY, &clause_metas);
                freeze_type_ref(&elab.inf, elab.pool(), elab.tid(), inst).ok()
            }
        });
        let (ir_a, a_ty) = elaborate_expr(exec, elab, file, arg_expr, param_exp)?;
        // Unify argument type against instantiated parameter template to solve `clause_metas`!
        if let Some(&param_template) = param_tys.get(param_idx) {
            let param_inf = if clause_metas.is_empty() {
                elab.inf.frozen(TypeRef::from_closed(param_template))
            } else {
                elab.inf
                    .instantiate(param_template, fcu::RuntimeEnvId::EMPTY, &clause_metas)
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
                let inst = elab
                    .inf
                    .instantiate(pt, fcu::RuntimeEnvId::EMPTY, &clause_metas);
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

    // Freeze solved clause arguments.
    let mut frozen_decl_inputs: SmallVec<[TypeRef; 8]> = SmallVec::new();
    let mut frozen_core_inputs: SmallVec<[TermId; 8]> = SmallVec::new();
    let mut rt_idx = 0usize;
    for (idx, &m_id) in clause_metas.iter().enumerate() {
        let pd = type_param_decls[idx];
        let tr = if pd.sort == Sort::Runtime {
            if let Some(&(dep_tr, _)) = explicit_runtime_deps.get(rt_idx) {
                rt_idx += 1;
                dep_tr
            } else {
                // Default to `std.mem.DefaultAllocator.default` (`RuntimeGlobal(0)`)!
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
            freeze_type_ref(&elab.inf, elab.pool(), elab.tid(), m_id)
                .unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE))
        };
        frozen_decl_inputs.push(tr);
        frozen_core_inputs.push(tr.core);
    }

    // Compute instantiated return type.
    let mut inst_ret_core = if frozen_core_inputs.is_empty() {
        ret_ty
    } else {
        subst_term(elab.pool(), elab.tid(), ret_ty, 0, &frozen_core_inputs)
    };

    // Apply `DefaultAllocator` zero-`AllocErr` contract if this call carries a runtime allocator!
    if has_runtime_quote_param {
        if let Some(&alloc_core) = frozen_core_inputs.last() {
            if is_default_allocator_term(elab.pt.fcu, alloc_core) {
                // Strip `AllocErr` if `inst_ret_core` is an `ErrorResult` containing only AllocErr.
                if let TermData::ErrorResult { errors, result } = elab.pool().view(inst_ret_core) {
                    let remaining: SmallVec<[TermId; 4]> = errors
                        .into_iter()
                        .filter(|&e| !is_alloc_err_term(elab.pt.fcu, e))
                        .collect();
                    inst_ret_core = elab.pool().intern_term(
                        elab.tid(),
                        &TermKey::ErrorResult {
                            errors: &remaining,
                            result,
                        },
                    );
                }
            }
        }
    }

    // If this is an open function or carries runtime-dependent `quote` parameters, canonicalize
    // through Hole-canonical `OpenInstanceKey` + single-flight `ensure_open_instance`!
    let is_open = meta
        .is_some_and(|m| m.flags.contains(DeclFlags::IS_OPEN) || m.kind == DeclKind::OpenFn)
        || has_runtime_quote_param;

    let mut call_env = fcu::RuntimeEnvId::EMPTY;
    if is_open && !frozen_decl_inputs.is_empty() {
        let sig_tr = TypeRef::from_closed(sig_data.sig);
        let dep_domains = explicit_runtime_deps.clone();
        let (_inst_id, canon, _body_handle) = ensure_open_instance_for_call(
            exec,
            elab.pt,
            decl,
            &frozen_decl_inputs,
            &[],
            sig_tr,
            |_atom| {
                dep_domains
                    .first()
                    .map(|&(_, ty)| ty)
                    .unwrap_or(TypeRef::from_closed(TermId::TY_PTR_U8))
            },
        )?;
        call_env = canon.call_site_env;
    }

    let final_ret = expected.unwrap_or(TypeRef::new(inst_ret_core, call_env));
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

    let (base_e, base_ty) = elaborate_expr(exec, elab, file, base_id, None)?;
    let field_sym = elab.intern_sym(field_name);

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
    let f_inf = elab.inf.frozen(found);
    let e_inf = elab.inf.frozen(expected);
    let pool = elab.pool();
    let tid = elab.tid();
    let mut world = FcuPtcWorld::new(elab.pt.fcu);
    let mut ptc_adapter = FcuPtcAdapter::new(&elab.ptc, &mut world, tid);
    let mut budget = TyBudget::default();
    match unify_with_ptc(
        &mut elab.inf,
        pool,
        tid,
        f_inf,
        e_inf,
        &mut ptc_adapter,
        UnifyOptions::default(),
        &mut budget,
    ) {
        Ok(()) => Ok(()),
        Err(err) => {
            if !elab.undo.in_speculative_probe() {
                let diag = elab.emit_error(span, Some(2202), format!("type mismatch: {err}"));
                return Err(ElabError::Failed(diag));
            }
            Err(ElabError::TransitiveFail)
        }
    }
}

fn find_trait_method_for_receiver(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    recv_inf: semantic_pool::InferTermId,
    method_sym: fcu::SymId,
) -> Option<DeclId> {
    let traits = elab.pt.fcu.modules.exported_traits(elab.module);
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
    // Check if this is a canonical `DefaultAllocator.default` global singleton!
    if let body_ir::ExprView::ComptimeValue(tr) = elab.body.expr_view(ir_expr) {
        if matches!(elab.pool().view(tr.core), TermData::RuntimeGlobal(_)) {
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
    scope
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

fn is_alloc_err_term(fcu: &fcu::Fcu, t: TermId) -> bool {
    if let TermData::Nominal { decl, .. } = fcu.pool.view(t) {
        if let Some(meta) = fcu.decls.meta(decl) {
            return fcu.pool.sym_str(meta.name) == "AllocErr";
        }
    }
    false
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
