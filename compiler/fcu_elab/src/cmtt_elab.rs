//! CMTT (`quote` / `splice` / `CodeGenerator` / `PatternGenerator` / `DataConsumer`) elaboration
//! directly onto [`body_ir::BodyFragment`] and [`comptime_vm::CodeStore`] with ZERO
//! `nir::Package` synthesis and ZERO global hygiene cursors (`03-body-ir-and-comptime.md` §三.6.3).

use std::sync::Arc;

use body_ir::{
    AnalUnitId, BodyFlags, BodyFragment, BodyIrBuilder, ContractBoundary, ExprId,
    FragmentContextEntry, FragmentPortEntry, FunctionPhase, LocalIdx, PortBinding, SafetyLevel,
};
use comptime_vm::{FcuComptimeHost, splice_body_fragment, validate_runtime_interface};
use fcu::{
    BodyIrHandle, DeclId, DeclKind, ElabError, ElabResult, ExtraSlice, GeneratorData, OptSymId,
    PerThread, SourceSpan, TermId, TypeRef,
};
use semantic_pool::TermKey;
use smallvec::SmallVec;

use crate::executor::FcuElabExecutor;
use crate::exprs::elaborate_expr;
use crate::hir_repr::{OwnedCodeSub, OwnedExprId, OwnedFileHir};
use crate::locals::LocalSlotFlags;
use crate::unit_elab::UnitElab;

/// Elaborate a `quote { body }` expression (`OwnedExprKind::CodeQuote`), producing a
/// unit-local [`BodyFragment`] pushed onto `elab.body.quote_fragments` and emitting `Op::QuoteExpr`.
///
/// Validates runtime interface storage types directly against `FcuComptimeHost` (ZERO fake
/// `nir::Package`!).
pub fn elaborate_code_quote(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    quoted_expr: OwnedExprId,
    subs: &[OwnedCodeSub],
    expected: Option<TypeRef>,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    elab.body.header.flags |= BodyFlags::HAS_QUOTES;

    // Evaluate port substitutions in the surrounding scope.
    let mut port_bindings: SmallVec<[PortBinding; 4]> = SmallVec::with_capacity(subs.len());
    let mut ctx_entries: Vec<FragmentContextEntry> = Vec::with_capacity(subs.len());
    let mut port_entries: Vec<FragmentPortEntry> = Vec::with_capacity(subs.len());
    let mut code_ctx_pairs: SmallVec<[(fcu::SymId, TermId); 4]> =
        SmallVec::with_capacity(subs.len());

    // Build an isolated nested `BodyIrBuilder` for the quoted runtime fragment.
    let owner_id = AnalUnitId(elab.unit.pack_u64());
    let frag_span = UnitElab::to_range(span);
    let mut frag_builder = BodyIrBuilder::new(
        owner_id,
        elab.owner_decl,
        FunctionPhase::Runtime,
        SafetyLevel::Safe,
        ContractBoundary::Private,
        frag_span,
    );

    let mut frag_locals = crate::locals::LocalTable::new();

    // Seed fragment ports from explicit substitutions.
    for sub in subs {
        let (val_expr, val_ty) = elaborate_expr(exec, elab, file, sub.binding, None)?;
        let port_sym = elab.intern_sym(&sub.port);
        let caller_local = elab.alloc_local(
            val_ty,
            LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
            crate::locals::NO_HIR_LOCAL,
            OptSymId::some(port_sym),
        );
        let _let_e = elab.body.emit_let(
            caller_local,
            val_expr,
            TypeRef::from_closed(TermId::VOID),
            frag_span,
        );
        let frag_local = frag_builder.push_param(val_ty, OptSymId::some(port_sym), false);
        let tbl_idx = frag_locals.push_slot(crate::locals::LocalSlot::new(
            val_ty,
            LocalSlotFlags::PARAM | LocalSlotFlags::IMMUTABLE,
            crate::locals::NO_HIR_LOCAL,
            OptSymId::some(port_sym),
        ));
        debug_assert_eq!(frag_local, tbl_idx);
        port_bindings.push(PortBinding {
            port: port_sym,
            local: caller_local,
        });
        ctx_entries.push(FragmentContextEntry {
            local: frag_local,
            ty: val_ty,
        });
        port_entries.push(FragmentPortEntry {
            name: port_sym,
            fragment_local: frag_local,
            default_caller_local: caller_local,
        });
        code_ctx_pairs.push((port_sym, val_ty.core));
    }

    // Seed contextual quote binders from expected `CodeExpr { context, .. }` (`< src: *Self |- Any >`)
    // that are not already supplied by explicit `subs`, so `'( ... src ... )` resolves them!
    if let Some(exp) = expected {
        if let semantic_pool::TermData::CodeExpr { context, .. } = elab.pool().view(exp.core) {
            let ctx_vec: SmallVec<[(fcu::SymId, TermId); 4]> = context.into_iter().collect();
            for (sym, ty) in ctx_vec {
                if !code_ctx_pairs.iter().any(|&(s, _)| s == sym) {
                    let tr = TypeRef::from_closed(ty);
                    let frag_local = frag_builder.push_param(tr, OptSymId::some(sym), false);
                    let tbl_idx = frag_locals.push_slot(crate::locals::LocalSlot::new(
                        tr,
                        LocalSlotFlags::PARAM | LocalSlotFlags::IMMUTABLE,
                        crate::locals::NO_HIR_LOCAL,
                        OptSymId::some(sym),
                    ));
                    debug_assert_eq!(frag_local, tbl_idx);
                    ctx_entries.push(FragmentContextEntry {
                        local: frag_local,
                        ty: tr,
                    });
                    port_entries.push(FragmentPortEntry {
                        name: sym,
                        fragment_local: frag_local,
                        default_caller_local: LocalIdx::NONE,
                    });
                    code_ctx_pairs.push((sym, ty));
                }
            }
        }
    }

    // Mirror outer locals into `frag_builder` / `frag_locals` (preserving `LocalExtra` such as
    // `code_handle` and `comptime_const_val`, and registering `FragmentPortEntry` with
    // `default_caller_local` so runtime references like `reader`, `fptr`, `writer` map straight
    // back to the caller's live stack slots when spliced!).
    for (outer_idx, slot) in elab.locals.slots.iter().enumerate() {
        let shadowed = slot
            .name
            .get()
            .is_some_and(|s| code_ctx_pairs.iter().any(|&(ps, _)| ps == s));
        if shadowed {
            continue;
        }
        let body_idx = frag_builder.push_local(body_ir::LocalMeta::new(
            slot.ty,
            slot.name,
            body_ir::LocalFlags::empty(),
            0,
        ));
        let tbl_idx = frag_locals.push_slot(crate::locals::LocalSlot::new(
            slot.ty,
            slot.flags,
            slot.hir_local,
            slot.name,
        ));
        debug_assert_eq!(body_idx, tbl_idx);
        if let Some(ex) = elab.locals.extra(LocalIdx(outer_idx as u32)).cloned() {
            *frag_locals.extra_mut(tbl_idx) = ex;
        }
        // Only expose runtime-representable outer locals as `FragmentPortEntry` ports;
        // comptime locals (`Integer`, `Type`, `CodeExpr`, `meta.*`) are substituted/spliced
        // at elaboration time and must not pollute the fragment's runtime interface!
        if slot.ty.core != TermId::ANY_TYPE
            && slot.ty.core != TermId::TYPE
            && !crate::exprs::is_comptime_only_term(elab.pt.fcu, slot.ty.core)
        {
            port_entries.push(FragmentPortEntry {
                name: slot.name.get().unwrap_or(fcu::SymId(0)),
                fragment_local: body_idx,
                default_caller_local: LocalIdx(outer_idx as u32),
            });
        }
    }
    if subs.is_empty() && code_ctx_pairs.is_empty() {
        frag_locals.name_scopes = elab.locals.name_scopes.clone();
        frag_locals.scope_depth = elab.locals.scope_depth;
        frag_locals.hir_to_local = elab.locals.hir_to_local.clone();
    }

    // Swap `elab.body`, `elab.locals`, and `elab.expr_code_handles` temporarily with the
    // synchronized fragment builder & table!
    let prev_modal = elab.modal;
    let mut frag_expr_handles = rustc_hash::FxHashMap::default();
    elab.modal.remove(crate::undo::UnitModalFlags::IN_COMPTIME);
    elab.modal.insert(crate::undo::UnitModalFlags::IN_QUOTE);
    std::mem::swap(&mut elab.body, &mut frag_builder);
    std::mem::swap(&mut elab.locals, &mut frag_locals);
    std::mem::swap(&mut elab.expr_code_handles, &mut frag_expr_handles);
    let quoted_res = elaborate_expr(exec, elab, file, quoted_expr, None);
    std::mem::swap(&mut elab.expr_code_handles, &mut frag_expr_handles);
    std::mem::swap(&mut elab.locals, &mut frag_locals);
    std::mem::swap(&mut elab.body, &mut frag_builder);
    elab.modal = prev_modal;

    let (frag_root, result_ty) = quoted_res?;
    let frag_ir = frag_builder.finish(frag_root);

    let fragment = BodyFragment {
        result_ty,
        context: ctx_entries.into_boxed_slice(),
        ports: port_entries.into_boxed_slice(),
        ir: frag_ir,
    };

    // Validate runtime storage interface directly on `FcuComptimeHost` (ZERO `nir::Package`!).
    {
        let mut host = FcuComptimeHost::with_services(elab.pt, exec, &exec.comptime_services);
        if let Err(vm_err) = validate_runtime_interface(&mut host, &elab.staged_synth, &fragment) {
            if !elab.undo.in_speculative_probe() {
                let diag = elab.emit_error(
                    span,
                    Some(2401),
                    format!("invalid CMTT quote runtime interface: {vm_err}"),
                );
                return Err(ElabError::Failed(diag));
            }
            return Err(ElabError::TransitiveFail);
        }
    }

    let code_handle = elab.code_store.insert_expr(Arc::new(fragment.clone()));
    let frag_idx = elab.body.push_quote_fragment(fragment);

    let code_ty_core = elab.pool().intern_term(
        elab.tid(),
        &TermKey::CodeExpr {
            context: &code_ctx_pairs,
            result: result_ty.core,
        },
    );
    let code_ty = TypeRef::from_closed(code_ty_core);
    let expr_id = elab
        .body
        .emit_quote_expr(frag_idx, &port_bindings, code_ty, frag_span);
    elab.expr_code_handles.insert(expr_id, code_handle);
    elab.record_residual(crate::norm_cont::DeferredResidual {
        kind: crate::norm_cont::DeferredResidualKind::QuoteFragment,
        expr: Some(expr_id),
        term: Some(code_ty.core),
        span,
        detail: "CMTT quote BodyFragment".into(),
    });
    Ok((expr_id, code_ty))
}

/// Resolve a concrete CMTT [`comptime_vm::CodeHandleId`] produced by `expr` in `body` / `locals`.
pub fn resolve_expr_code_handle_in(
    body: &BodyIrBuilder,
    locals: &crate::locals::LocalTable,
    expr_handles: &rustc_hash::FxHashMap<ExprId, comptime_vm::CodeHandleId>,
    expr: ExprId,
) -> Option<comptime_vm::CodeHandleId> {
    let mut cur = expr;
    for _ in 0..16 {
        if cur.is_none() {
            return None;
        }
        if let Some(&h) = expr_handles.get(&cur) {
            return Some(h);
        }
        match body.expr_view(cur) {
            body_ir::ExprView::Local(loc) => {
                return locals.extra(loc).and_then(|ex| ex.code_handle);
            }
            body_ir::ExprView::Block { result, .. }
            | body_ir::ExprView::CallPrep { result, .. } => {
                cur = result;
            }
            _ => return None,
        }
    }
    None
}

/// Resolve a concrete CMTT [`comptime_vm::CodeHandleId`] from `elab`'s active builder & locals.
pub fn resolve_expr_code_handle(
    elab: &UnitElab<'_, '_, '_>,
    expr: ExprId,
) -> Option<comptime_vm::CodeHandleId> {
    resolve_expr_code_handle_in(&elab.body, &elab.locals, &elab.expr_code_handles, expr)
}

/// Elaborate a `splice(code_expr)` expression (`OwnedExprKind::CodeSplice`).
///
/// If `code_expr` resolves to a known local CMTT `CodeHandleId`, splices hygienically via
/// [`comptime_vm::splice_body_fragment`] (pure-local `LocalIdx` rebasing, zero global cursor!);
/// otherwise emits a first-class `Op::SpliceExpr` boundary.
pub fn elaborate_code_splice(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    code_expr: OwnedExprId,
    subs: &[OwnedCodeSub],
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    let range = UnitElab::to_range(span);
    let (code_ir, code_ty) = elaborate_expr(exec, elab, file, code_expr, None)?;

    let mut port_bindings: SmallVec<[PortBinding; 4]> = SmallVec::with_capacity(subs.len());
    let mut preamble_stmts: SmallVec<[ExprId; 4]> = SmallVec::new();
    for sub in subs {
        let (val_e, val_ty) = elaborate_expr(exec, elab, file, sub.binding, None)?;
        let port_sym = elab.intern_sym(&sub.port);
        let local = if let body_ir::ExprView::Local(existing_loc) = elab.body.expr_view(val_e) {
            existing_loc
        } else {
            let loc = elab.alloc_local(
                val_ty,
                LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
                crate::locals::NO_HIR_LOCAL,
                OptSymId::some(port_sym),
            );
            let let_e = elab
                .body
                .emit_let(loc, val_e, TypeRef::from_closed(TermId::VOID), range);
            preamble_stmts.push(let_e);
            loc
        };
        port_bindings.push(PortBinding {
            port: port_sym,
            local,
        });
    }

    // If `code_ir` resolves to a concrete CMTT `CodeHandleId` (from a local binding, `const`,
    // `comptime { ... }` block, or inline quote) and we are not inside an unreduced symbolic
    // `inline if`/`inline for` template fallback, splice its `BodyFragment` hygienically right now!
    if !elab.in_symbolic_inline_fallback {
        if let Some(handle) = resolve_expr_code_handle(elab, code_ir) {
            if let Ok(frag) = elab.code_store.get_expr(handle).cloned() {
                let mut effective_bindings: SmallVec<[PortBinding; 8]> =
                    port_bindings.iter().copied().collect();
                for port in frag.ports.iter() {
                    if port.name == fcu::SymId(0)
                        || effective_bindings.iter().any(|b| b.port == port.name)
                    {
                        continue;
                    }
                    let def_ok = port.default_caller_local.to_option().is_some_and(|dl| {
                        elab.locals
                            .get(dl)
                            .is_some_and(|s| s.name == OptSymId::some(port.name))
                    });
                    if !def_ok {
                        if let Some(cur_loc) = elab.locals.lookup_name(port.name) {
                            effective_bindings.push(PortBinding {
                                port: port.name,
                                local: cur_loc,
                            });
                        }
                    }
                }
                match splice_body_fragment(&mut elab.body, &frag, &effective_bindings, range) {
                    Ok(spliced_root) => {
                        // Keep `elab.locals.slots` synchronized with any fresh hygienic locals pushed
                        // onto `elab.body` by `splice_fragment`.
                        while elab.locals.slots.len() < elab.body.local_count() {
                            let idx = elab.locals.slots.len();
                            let meta_ty = frag
                                .ir
                                .locals
                                .iter()
                                .find(|_| false)
                                .map_or(TypeRef::from_closed(TermId::ANY_TYPE), |m| m.ty);
                            let _ = idx;
                            elab.locals.push_slot(crate::locals::LocalSlot::new(
                                meta_ty,
                                LocalSlotFlags::SYNTHETIC,
                                crate::locals::NO_HIR_LOCAL,
                                OptSymId::NONE,
                            ));
                        }
                        let res_ty = frag.result_ty;
                        let final_e = if preamble_stmts.is_empty() {
                            spliced_root
                        } else {
                            elab.body
                                .emit_block(&preamble_stmts, spliced_root, res_ty, range)
                        };
                        return Ok((final_e, res_ty));
                    }
                    Err(vm_err) => {
                        let diag = elab.emit_error(
                            span,
                            Some(2402),
                            format!("CMTT splice failed: {vm_err}"),
                        );
                        return Err(ElabError::Failed(diag));
                    }
                }
            }
        }
    }

    // Unwrap `< ctx |- R >` result type from `CodeExpr` if present.
    let result_ty = match elab.pool().view(code_ty.core) {
        semantic_pool::TermData::CodeExpr { result, .. } => TypeRef::new(result, code_ty.env),
        _ => code_ty,
    };

    let spliced = elab
        .body
        .emit_splice_expr(code_ir, &port_bindings, result_ty, range);
    elab.record_residual(crate::norm_cont::DeferredResidual {
        kind: crate::norm_cont::DeferredResidualKind::UnreducedSplice,
        expr: Some(spliced),
        term: Some(result_ty.core),
        span,
        detail: "unreduced CMTT splice expression".into(),
    });
    let final_e = if preamble_stmts.is_empty() {
        spliced
    } else {
        elab.body
            .emit_block(&preamble_stmts, spliced, result_ty, range)
    };
    Ok((final_e, result_ty))
}

/// Elaborate `AnalUnit::{CodeGenerator, PatternGenerator, DataConsumer}(decl)` and publish
/// [`GeneratorData`] into `Fcu::decls.generators`.
pub fn elaborate_generator_unit(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    decl: DeclId,
) -> ElabResult<u32> {
    if pt.fcu.decls.generators.get(decl.0).is_some() {
        return Ok(decl.0);
    }
    let sig = pt.ensure_decl_sig(decl, exec)?.sig;
    let kind = pt
        .fcu
        .decls
        .meta(decl)
        .map_or(DeclKind::CodeGenerator, |m| m.kind);
    let data = GeneratorData {
        kind,
        signature: sig,
        template_body: BodyIrHandle::NONE,
        arms: ExtraSlice::EMPTY,
    };
    pt.fcu.decls.generators.publish(decl.0, data);
    Ok(decl.0)
}

/// Helper: attach a CMTT [`comptime_vm::CodeHandleId`] to a local slot for subsequent splicing.
pub fn bind_local_code_handle(
    elab: &mut UnitElab<'_, '_, '_>,
    local: LocalIdx,
    handle: comptime_vm::CodeHandleId,
) {
    elab.locals.extra_mut(local).code_handle = Some(handle);
}
