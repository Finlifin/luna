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
                    code_ctx_pairs.push((sym, ty));
                }
            }
        }
    }

    // Mirror outer comptime locals (e.g. `prev`, `sym`, `fty`, `final_acc`) into `frag_builder` /
    // `frag_locals` (without shadowing explicit quote context ports) so `~[src = src]<prev>` inside
    // the quote resolves both outer splice handles and inner quote context ports cleanly!
    for slot in &elab.locals.slots {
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
    }

    // Swap `elab.body` and `elab.locals` temporarily with the synchronized fragment builder & table!
    let prev_modal = elab.modal;
    elab.modal.remove(crate::undo::UnitModalFlags::IN_COMPTIME);
    elab.modal.insert(crate::undo::UnitModalFlags::IN_QUOTE);
    std::mem::swap(&mut elab.body, &mut frag_builder);
    std::mem::swap(&mut elab.locals, &mut frag_locals);
    let quoted_res = elaborate_expr(exec, elab, file, quoted_expr, None);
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

    let _code_handle = elab.code_store.insert_expr(Arc::new(fragment.clone()));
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
    Ok((expr_id, code_ty))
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
    for sub in subs {
        let (val_e, val_ty) = elaborate_expr(exec, elab, file, sub.binding, None)?;
        let port_sym = elab.intern_sym(&sub.port);
        let local = elab.alloc_local(
            val_ty,
            LocalSlotFlags::IMMUTABLE | LocalSlotFlags::SYNTHETIC,
            crate::locals::NO_HIR_LOCAL,
            OptSymId::some(port_sym),
        );
        let _ = elab
            .body
            .emit_let(local, val_e, TypeRef::from_closed(TermId::VOID), range);
        port_bindings.push(PortBinding {
            port: port_sym,
            local,
        });
    }

    // If splicing a local whose `LocalExtra` holds a concrete `CodeHandleId`, splice directly!
    if let body_ir::ExprView::Local(local_idx) = elab.body.expr_view(code_ir) {
        if let Some(handle) = elab.locals.extra(local_idx).and_then(|ex| ex.code_handle) {
            if let Ok(frag) = elab.code_store.get_expr(handle).cloned() {
                match splice_body_fragment(&mut elab.body, &frag, &port_bindings, range) {
                    Ok(spliced_root) => {
                        let res_ty = frag.result_ty;
                        return Ok((spliced_root, res_ty));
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
    Ok((spliced, result_ty))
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
