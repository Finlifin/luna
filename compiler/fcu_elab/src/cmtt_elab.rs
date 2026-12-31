//! CMTT (`quote` / `splice` / `CodeGenerator` / `PatternGenerator` / `DataConsumer`) elaboration
//! directly onto [`body_ir::BodyFragment`] and [`comptime_vm::CodeStore`] with ZERO
//! `nir::Package` synthesis and ZERO global hygiene cursors (`03-body-ir-and-comptime.md` §三.6.3).

use std::sync::Arc;

use body_ir::{
    AnalUnitId, BodyFlags, BodyFragment, BodyIrBuilder, ContractBoundary, ExprId,
    FragmentCaptureEntry, FragmentContextEntry, FragmentPortEntry, FunctionPhase, LocalIdx,
    PatternFragment, PatternOutputEntry, PortBinding, SafetyLevel,
};
use comptime_vm::{FcuComptimeHost, splice_body_fragment, validate_runtime_interface};
use fcu::{
    BodyIrHandle, DeclId, DeclKind, ElabError, ElabResult, ExtraSlice, GeneratorData, OptSymId,
    PerThread, SourceSpan, TermId, TypeRef,
};
use semantic_pool::{TermData, TermKey};
use smallvec::SmallVec;

use crate::executor::FcuElabExecutor;
use crate::exprs::elaborate_expr;
use crate::hir_repr::{OwnedCodeSub, OwnedExprId, OwnedFileHir, OwnedPatId};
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

    // Seed contextual quote binders from expected `CodeExpr { context, .. }` (`< src: *Self |- Any >`),
    // unwrapping `ErrorResult` (`!ParseErr < input: str |- !ParseErr i32 >`) and falling back to the
    // enclosing function's return type when a local `let stage1 = '(...)` omits a redundant annotation.
    let mut ctx_source = expected.or(elab.expected_return_ty);
    if let Some(exp) = ctx_source {
        if let TermData::ErrorResult { result, .. } = elab.pool().view(exp.core) {
            ctx_source = Some(TypeRef::new(result, exp.env));
        }
    }
    let mut code_result_exp: Option<TypeRef> = None;
    if let Some(exp) = ctx_source {
        if let TermData::CodeExpr { context, result } = elab.pool().view(exp.core) {
            if result != TermId::ANY_TYPE {
                code_result_exp = Some(TypeRef::new(result, exp.env));
            }
            let ctx_vec: SmallVec<[(fcu::SymId, TermId); 4]> = context.into_iter().collect();
            for (sym, ty) in ctx_vec {
                if !code_ctx_pairs.iter().any(|&(s, _)| s == sym) {
                    let tr = TypeRef::from_closed(ty);
                    let frag_local = frag_builder.push_param(tr, OptSymId::some(sym), false);
                    let tbl_idx = frag_locals.push_slot(crate::locals::LocalSlot::new(
                        tr,
                        LocalSlotFlags::PARAM
                            | LocalSlotFlags::IMMUTABLE
                            | LocalSlotFlags::CONTEXT_PORT,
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

    // Detect an explicit closed code type annotation `< |- R >` so we never silently
    // capture outer runtime locals into a closed quote's `port_entries` or `capture_entries`.
    let explicit_closed_expected = expected.is_some_and(|exp| {
        let core = match elab.pool().view(exp.core) {
            TermData::ErrorResult { result, .. } => result,
            _ => exp.core,
        };
        matches!(
            elab.pool().view(core),
            TermData::CodeExpr { context, .. } if context.is_empty()
        )
    });
    // Mirror outer locals into `frag_builder` / `frag_locals` (preserving `LocalExtra` such as
    // `code_handle` and `comptime_const_val`, and registering `FragmentPortEntry` with
    // `default_caller_local` ONLY for outer runtime locals — never for standalone `comptime fn`
    // locals or locals declared inside a `comptime { ... }` block, while bridging outer runtime
    // locals like `reader`/`fptr`/`depth` into quotes inside `comptime { ... }` blocks!).
    let bridge_runtime_local_limit: usize = if !matches!(
        elab.body.header.phase(),
        Some(FunctionPhase::Comptime | FunctionPhase::NormalForm)
    ) {
        elab.locals.slots.len()
    } else {
        elab.comptime_block_runtime_local_limit.unwrap_or(0)
    };
    // Only mirror outer locals reachable via active lexical scopes (`name_scopes`) or live HIR
    // bindings (`hir_to_local`). Skipping dead locals from popped scopes and prior splices keeps
    // fragment local tables O(active_locals) instead of amplifying across repeated quote/splice
    // iterations (e.g. `derive Clone` over large enums).
    let mut reachable_outer = vec![false; elab.locals.slots.len()];
    let mut active_scope_outer = vec![false; elab.locals.slots.len()];
    for &(_, loc, _) in &elab.locals.name_scopes {
        if let Some(flag) = active_scope_outer.get_mut(loc.index()) {
            *flag = true;
            reachable_outer[loc.index()] = true;
        }
    }
    for &loc in elab.locals.hir_to_local.values() {
        if let Some(flag) = reachable_outer.get_mut(loc.index()) {
            *flag = true;
        }
    }
    let in_loop = elab.control.iter().any(|c| c.is_loop);
    let mut outer_to_frag = vec![LocalIdx::NONE; elab.locals.slots.len()];
    let mut capture_entries: Vec<FragmentCaptureEntry> = Vec::new();
    for (outer_idx, slot) in elab.locals.slots.iter().enumerate() {
        if !reachable_outer[outer_idx] {
            continue;
        }
        let shadowed = slot
            .name
            .get()
            .is_some_and(|s| code_ctx_pairs.iter().any(|&(ps, _)| ps == s));
        if shadowed {
            continue;
        }
        let outer_extra = elab.locals.extra(LocalIdx(outer_idx as u32)).cloned();
        let has_ct_or_code = !in_loop
            && outer_extra
                .as_ref()
                .is_some_and(|ex| ex.comptime_const_val.is_some() || ex.code_handle.is_some());
        if explicit_closed_expected && outer_idx < bridge_runtime_local_limit && !has_ct_or_code {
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
        outer_to_frag[outer_idx] = tbl_idx;
        capture_entries.push(FragmentCaptureEntry {
            fragment_local: body_idx,
            outer_local: LocalIdx(outer_idx as u32),
        });
        if let Some(mut ex) = outer_extra {
            if in_loop {
                ex.code_handle = None;
                ex.comptime_const_val = None;
            }
            *frag_locals.extra_mut(tbl_idx) = ex;
        }
        if !explicit_closed_expected
            && outer_idx < bridge_runtime_local_limit
            && active_scope_outer[outer_idx]
            && !has_ct_or_code
            && slot.ty.core != TermId::ANY_TYPE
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
    // Reconstruct `frag_locals.name_scopes` strictly from live enclosing lexical scopes
    // (preventing popped inner locals still present in `hir_to_local` from shadowing live outer
    // locals) followed by explicit quote context ports on top so context ports win by name.
    frag_locals.name_scopes.clear();
    for &(sym, loc, depth) in &elab.locals.name_scopes {
        if let Some(&mapped) = outer_to_frag.get(loc.index())
            && mapped.is_some()
        {
            frag_locals.name_scopes.push((sym, mapped, depth));
        }
    }
    frag_locals.scope_depth = elab.locals.scope_depth;
    for &(sym, _) in &code_ctx_pairs {
        if let Some(pe) = port_entries.iter().find(|p| p.name == sym) {
            frag_locals
                .name_scopes
                .push((sym, pe.fragment_local, frag_locals.scope_depth));
        }
    }
    frag_locals.hir_to_local.clear();
    for (&hir_id, &loc) in &elab.locals.hir_to_local {
        if let Some(&mapped) = outer_to_frag.get(loc.index())
            && mapped.is_some()
        {
            frag_locals.hir_to_local.insert(hir_id, mapped);
        }
    }

    // Swap `elab.body`, `elab.locals`, `elab.expr_code_handles`, `elab.control`,
    // `elab.captures`, `elab.effects`, `elab.handled_effect_ops`, `elab.expected_return_ty`,
    // `elab.uninit_locals`, and `elab.active_quote_hole` temporarily with isolated fragment state!
    let prev_modal = elab.modal;
    let prev_in_comptime_block = elab.in_comptime_block;
    let prev_in_const_local_init = elab.in_const_local_init;
    let prev_quote_hole = elab.active_quote_hole.replace(None);
    let prev_expected_return = elab.expected_return_ty.take();
    let prev_had_body_error = elab.had_body_error;
    let mut frag_expr_handles = rustc_hash::FxHashMap::default();
    let mut frag_control = Vec::new();
    let mut frag_captures = Vec::new();
    let mut frag_effects = Vec::new();
    let mut frag_handled_ops = Vec::new();
    let mut frag_uninit = rustc_hash::FxHashSet::default();
    // Start captures without an input. A read before definite assignment
    // records a requirement to discharge when the fragment is actually used.
    for port in &port_entries {
        if port.default_caller_local.is_none() {
            continue;
        }
        let slot = &mut frag_locals.slots[port.fragment_local.index()];
        slot.flags.remove(LocalSlotFlags::NEEDS_INPUT);
        slot.flags.insert(LocalSlotFlags::QUOTE_CAPTURE);
        frag_uninit.insert(port.fragment_local);
    }
    elab.modal.remove(crate::undo::UnitModalFlags::IN_COMPTIME);
    elab.modal.remove(crate::undo::UnitModalFlags::IN_UNSAFE);
    elab.modal.insert(crate::undo::UnitModalFlags::IN_QUOTE);
    elab.in_comptime_block = false;
    elab.in_const_local_init = false;
    std::mem::swap(&mut elab.body, &mut frag_builder);
    std::mem::swap(&mut elab.locals, &mut frag_locals);
    std::mem::swap(&mut elab.expr_code_handles, &mut frag_expr_handles);
    std::mem::swap(&mut elab.control, &mut frag_control);
    std::mem::swap(&mut elab.captures, &mut frag_captures);
    std::mem::swap(&mut elab.effects, &mut frag_effects);
    std::mem::swap(&mut elab.handled_effect_ops, &mut frag_handled_ops);
    std::mem::swap(&mut elab.uninit_locals, &mut frag_uninit);
    let quoted_res = elaborate_expr(exec, elab, file, quoted_expr, code_result_exp);
    std::mem::swap(&mut elab.uninit_locals, &mut frag_uninit);
    std::mem::swap(&mut elab.handled_effect_ops, &mut frag_handled_ops);
    std::mem::swap(&mut elab.effects, &mut frag_effects);
    std::mem::swap(&mut elab.captures, &mut frag_captures);
    std::mem::swap(&mut elab.control, &mut frag_control);
    std::mem::swap(&mut elab.expr_code_handles, &mut frag_expr_handles);
    std::mem::swap(&mut elab.locals, &mut frag_locals);
    std::mem::swap(&mut elab.body, &mut frag_builder);
    elab.expected_return_ty = prev_expected_return;
    elab.active_quote_hole = prev_quote_hole;
    elab.in_const_local_init = prev_in_const_local_init;
    elab.in_comptime_block = prev_in_comptime_block;
    elab.modal = prev_modal;

    let (frag_root, raw_result_ty) = quoted_res?;
    if prev_had_body_error.is_none()
        && let Some(diag) = elab.had_body_error
    {
        return Err(ElabError::Failed(diag));
    }
    let result_ty = if raw_result_ty.core == TermId::NEVER {
        code_result_exp.unwrap_or(raw_result_ty)
    } else {
        raw_result_ty
    };
    let mut frag_ir = frag_builder.finish(frag_root);
    let frag_is_unsafe = fragment_contains_unsafe(elab.pool(), &frag_ir);
    for port in &port_entries {
        if port.default_caller_local.is_none() {
            continue;
        }
        let idx = port.fragment_local.index();
        let slot = &frag_locals.slots[idx];
        let flags = &mut frag_ir.locals[idx].flags;
        flags.set(
            body_ir::LocalFlags::QUOTE_NO_INPUT,
            !slot.flags.contains(LocalSlotFlags::NEEDS_INPUT),
        );
        flags.set(
            body_ir::LocalFlags::QUOTE_INITIALIZES,
            !frag_uninit.contains(&port.fragment_local),
        );
        flags.set(
            body_ir::LocalFlags::QUOTE_MAY_WRITE,
            slot.write_version != 0,
        );
    }
    let referenced_locals = collect_fragment_referenced_locals(&frag_ir, &frag_expr_handles);
    port_entries.retain(|entry| {
        entry.default_caller_local.is_none() || referenced_locals.contains(&entry.fragment_local)
    });
    capture_entries.retain(|entry| {
        referenced_locals.contains(&entry.fragment_local)
            && !port_entries
                .iter()
                .any(|p| p.fragment_local == entry.fragment_local)
    });

    let fragment = BodyFragment {
        result_ty,
        context: ctx_entries.into_boxed_slice(),
        ports: port_entries.into_boxed_slice(),
        capture_outer_locals: capture_entries.into_boxed_slice(),
        ir: frag_ir,
    };

    // Validate duplicate port names and recursively reject comptime-only types in runtime code
    // interfaces before validating against `FcuComptimeHost`.
    {
        let mut seen_ports = rustc_hash::FxHashSet::default();
        for &(port_sym, port_ty) in &code_ctx_pairs {
            if !seen_ports.insert(port_sym) {
                if !elab.undo.in_speculative_probe() {
                    let pname = elab.pool().sym_str(port_sym).to_string();
                    let diag = elab.emit_error(
                        span,
                        Some(2401),
                        format!("duplicate port `{pname}` in CMTT code type"),
                    );
                    return Err(ElabError::Failed(diag));
                }
                return Err(ElabError::TransitiveFail);
            }
            if contains_comptime_only_type(elab.pt.fcu, port_ty, 0) {
                if !elab.undo.in_speculative_probe() {
                    let ty_desc = crate::type_display::format_term(elab.pt.fcu, port_ty);
                    let diag = elab.emit_error(
                        span,
                        Some(2401),
                        format!(
                            "CMTT runtime code interface cannot contain comptime-only type `{ty_desc}`"
                        ),
                    );
                    return Err(ElabError::Failed(diag));
                }
                return Err(ElabError::TransitiveFail);
            }
        }
        if contains_comptime_only_type(elab.pt.fcu, result_ty.core, 0) {
            if !elab.undo.in_speculative_probe() {
                let ty_desc = crate::type_display::format_term(elab.pt.fcu, result_ty.core);
                let diag = elab.emit_error(
                    span,
                    Some(2401),
                    format!(
                        "CMTT runtime code interface cannot contain comptime-only type `{ty_desc}`"
                    ),
                );
                return Err(ElabError::Failed(diag));
            }
            return Err(ElabError::TransitiveFail);
        }
    }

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

    let code_ty_core =
        elab.pool()
            .intern_code_expr(elab.tid(), &code_ctx_pairs, result_ty.core, frag_is_unsafe);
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

/// An enclosing code interface grants a default correspondence. Ordinary
/// lexical locals, including later shadows, must be supplied explicitly.
fn bind_context_port(
    elab: &mut UnitElab<'_, '_, '_>,
    port: fcu::SymId,
    required: TypeRef,
    span: SourceSpan,
) -> ElabResult<PortBinding> {
    let local = elab
        .locals
        .name_scopes
        .iter()
        .rev()
        .find_map(|&(name, idx, _)| {
            (name == port
                && elab.locals.slots[idx.index()]
                    .flags
                    .contains(LocalSlotFlags::CONTEXT_PORT))
            .then_some(idx)
        });
    let Some(local) = local else {
        let name = elab.pool().sym_str(port).to_string();
        let diag = elab.emit_error(
            span,
            Some(2402),
            format!("CMTT splice failed: missing required splice port binding for `{name}`"),
        );
        return Err(ElabError::Failed(diag));
    };
    elab.check_local_initialized(local, span)?;
    let found = elab.current_local_ty(local);
    crate::exprs::unify_binding_type(elab, found, required, span)?;
    Ok(PortBinding { port, local })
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
    expected: Option<TypeRef>,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    let range = UnitElab::to_range(span);

    // Direct template-body splice (`~<body>`) when expanding a `TestTemplateInstance`:
    // bind each declared instance port to the template's live local in scope and elaborate the
    // instance body directly so it sees setup locals and runs template cleanup on exit/return.
    if let Some(atb) = elab.active_template_body.clone() {
        let matches_param = match &file.expr(code_expr).kind {
            crate::hir_repr::OwnedExprKind::UnresolvedIdent(n)
            | crate::hir_repr::OwnedExprKind::ResolvedLocal(n, _)
            | crate::hir_repr::OwnedExprKind::ResolvedClauseParam(n, _)
            | crate::hir_repr::OwnedExprKind::ResolvedDef { name: n, .. } => n == &atb.param_name,
            crate::hir_repr::OwnedExprKind::Path { segments, .. } => {
                segments.len() == 1 && segments[0].name == atb.param_name
            }
            _ => false,
        };
        if matches_param {
            let prev_atb = elab.active_template_body.take();
            let prev_loc = (elab.file, elab.pkg, elab.module);
            elab.locals.push_scope();
            let mut saved_hir: SmallVec<[(u32, Option<LocalIdx>); 4]> = SmallVec::new();
            for (port_name, port_hir_local) in &atb.ports {
                let sym = elab.intern_sym(port_name);
                if let Some(outer_loc) = elab.locals.lookup_name(sym) {
                    let prev = elab.locals.hir_to_local.insert(*port_hir_local, outer_loc);
                    saved_hir.push((*port_hir_local, prev));
                }
            }
            elab.file = atb.inst_file.file_id;
            elab.pkg = atb.inst_file.pkg;
            elab.module = atb.inst_file.module;
            let val_expr = atb.inst_file.body(atb.inst_body).value;
            let res = elaborate_expr(exec, elab, &atb.inst_file, val_expr, expected);
            elab.file = prev_loc.0;
            elab.pkg = prev_loc.1;
            elab.module = prev_loc.2;
            for (hir_id, prev) in saved_hir.into_iter().rev() {
                if let Some(old) = prev {
                    elab.locals.hir_to_local.insert(hir_id, old);
                } else {
                    elab.locals.hir_to_local.remove(&hir_id);
                }
            }
            elab.locals.pop_scope();
            elab.active_template_body = prev_atb;
            return res;
        }
    }

    elab.record_quote_hole(span, "explicit splice `~<...>`")?;

    let (code_ir, code_ty) = elaborate_expr(exec, elab, file, code_expr, None)?;
    let code_ty_is_unsafe = elab.pool().is_code_expr_unsafe(code_ty.core);
    if code_ty_is_unsafe
        && !crate::exprs::is_in_unsafe_or_exempt(elab)
        && !elab.undo.in_speculative_probe()
    {
        let diag = elab.emit_error(
            span,
            Some(2262),
            "splicing `unsafe` code fragment requires an `unsafe` block or function",
        );
        return Err(ElabError::Failed(diag));
    }

    // Validate splice context bindings against `CodeExpr { context, .. }`:
    // Check explicit names first. Remaining ports use their original bindings
    // or the enclosing code interface once the fragment is resolved.
    let expected_ctx: SmallVec<[(fcu::SymId, TermId); 4]> = match elab.pool().view(code_ty.core) {
        TermData::CodeExpr { context, .. } => context.into_iter().collect(),
        _ => SmallVec::new(),
    };
    if !expected_ctx.is_empty() {
        for sub in subs {
            let port_sym = elab.intern_sym(&sub.port);
            if !expected_ctx.iter().any(|&(s, _)| s == port_sym) {
                let diag = elab.emit_error(
                    span,
                    Some(2403),
                    format!(
                        "invalid CMTT splice context binding `{}`: not declared in code context",
                        sub.port
                    ),
                );
                return Err(ElabError::Failed(diag));
            }
        }
    } else if !subs.is_empty()
        && matches!(elab.pool().view(code_ty.core), TermData::CodeExpr { .. })
    {
        let diag = elab.emit_error(
            span,
            Some(2403),
            format!(
                "invalid CMTT splice context binding `{}`: code fragment has empty context",
                subs[0].port
            ),
        );
        return Err(ElabError::Failed(diag));
    }

    let mut port_bindings: SmallVec<[PortBinding; 4]> = SmallVec::with_capacity(subs.len());
    let mut preamble_stmts: SmallVec<[ExprId; 4]> = SmallVec::new();
    for sub in subs {
        let port_sym = elab.intern_sym(&sub.port);
        if port_bindings.iter().any(|binding| binding.port == port_sym) {
            let diag = elab.emit_error(
                span,
                Some(2403),
                format!("duplicate CMTT splice binding for `{}`", sub.port),
            );
            return Err(ElabError::Failed(diag));
        }
        let expected_port_ty = expected_ctx
            .iter()
            .find(|&&(s, _)| s == port_sym)
            .map(|&(_, ty)| TypeRef::from_closed(ty))
            .filter(|t| t.core != TermId::ANY_TYPE);
        let (val_e, val_ty) = elaborate_expr(exec, elab, file, sub.binding, expected_port_ty)?;
        if let Some(exp_ty) = expected_port_ty {
            if val_ty.core != TermId::ANY_TYPE {
                crate::exprs::unify_binding_type(elab, val_ty, exp_ty, span)?;
            }
        }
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
            let fragment = elab.code_store.get_expr(handle).ok().cloned();
            if !code_ty_is_unsafe
                && fragment
                    .as_ref()
                    .is_some_and(|frag| fragment_contains_unsafe(elab.pool(), &frag.ir))
                && !crate::exprs::is_in_unsafe_or_exempt(elab)
                && !elab.undo.in_speculative_probe()
            {
                let diag = elab.emit_error(
                    span,
                    Some(2262),
                    "splicing `unsafe` code fragment requires an `unsafe` block or function",
                );
                return Err(ElabError::Failed(diag));
            }
            // An inner quote with free comptime locals is still a template.
            // The generator VM must bind those captures in the original
            // lexical frame before composing it into the surrounding quote.
            if let Some(frag) = fragment
                && (frag.capture_outer_locals.is_empty()
                    || !elab.modal.contains(crate::undo::UnitModalFlags::IN_QUOTE))
            {
                let mut effective_bindings: SmallVec<[PortBinding; 8]> =
                    port_bindings.iter().copied().collect();
                let mut writes = SmallVec::<[(LocalIdx, body_ir::LocalFlags); 4]>::new();
                for port in frag.ports.iter() {
                    if port.name == fcu::SymId(0)
                        || effective_bindings.iter().any(|b| b.port == port.name)
                    {
                        continue;
                    }
                    if let Some(dl) = port.default_caller_local.to_option() {
                        let still_live = elab.locals.is_local_in_active_scope(dl)
                            && elab
                                .locals
                                .get(dl)
                                .is_some_and(|s| s.name == OptSymId::some(port.name));
                        if !still_live {
                            let port_name = elab.pool().sym_str(port.name).to_string();
                            let diag = elab.emit_error(
                                span,
                                Some(2403),
                                format!(
                                    "CMTT scope extrusion: quoted code references local `{port_name}` whose lexical scope has already ended"
                                ),
                            );
                            return Err(ElabError::Failed(diag));
                        }
                        let flags = frag.ir.local_meta(port.fragment_local).flags;
                        if !flags.contains(body_ir::LocalFlags::QUOTE_NO_INPUT) {
                            elab.check_local_initialized(dl, span)?;
                        }
                        if flags.intersects(
                            body_ir::LocalFlags::QUOTE_MAY_WRITE
                                | body_ir::LocalFlags::QUOTE_INITIALIZES,
                        ) {
                            writes.push((dl, flags));
                        }
                    } else {
                        let required = frag
                            .context
                            .iter()
                            .find(|c| c.local == port.fragment_local)
                            .map(|c| c.ty)
                            .unwrap_or_else(|| frag.ir.local_meta(port.fragment_local).ty);
                        effective_bindings
                            .push(bind_context_port(elab, port.name, required, span)?);
                    }
                }
                match splice_body_fragment(&mut elab.body, &frag, &effective_bindings, range) {
                    Ok(spliced_root) => {
                        // The generator has consumed this exact local read.
                        // It remains in the append-only builder but is no
                        // longer a runtime dependency of the enclosing quote.
                        if matches!(elab.body.expr_view(code_ir), body_ir::ExprView::Local(_)) {
                            elab.expr_code_handles.insert(code_ir, handle);
                        }
                        // All inputs see the pre-splice state, including aliases.
                        if !elab.undo.in_speculative_probe() {
                            for (local, flags) in writes {
                                elab.mark_local_written(local);
                                if flags.contains(body_ir::LocalFlags::QUOTE_INITIALIZES) {
                                    elab.uninit_locals.remove(&local);
                                }
                            }
                        }
                        // Keep `elab.locals.slots` synchronized with any fresh hygienic locals pushed
                        // onto `elab.body` by `splice_fragment`.
                        while elab.locals.slots.len() < elab.body.local_count() {
                            elab.locals.push_slot(crate::locals::LocalSlot::new(
                                TypeRef::from_closed(TermId::ANY_TYPE),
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

    // A deferred splice also needs a checked mapping before VM composition.
    for &(port, ty) in &expected_ctx {
        if !port_bindings.iter().any(|b| b.port == port) {
            port_bindings.push(bind_context_port(
                elab,
                port,
                TypeRef::from_closed(ty),
                span,
            )?);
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

/// Elaborate a `'<pattern>` pattern-code quote expression (`OwnedExprKind::CodePatternQuote`),
/// producing a [`PatternFragment`] stored in `elab.code_store` and typed as
/// `TermKey::CodePattern { subject, context }`.
pub fn elaborate_code_pattern_quote(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    quoted_pat: OwnedPatId,
    subs: &[OwnedCodeSub],
    expected: Option<TypeRef>,
    span: SourceSpan,
) -> ElabResult<(ExprId, TypeRef)> {
    elab.body.header.flags |= BodyFlags::HAS_QUOTES;
    let frag_span = UnitElab::to_range(span);

    let mut ctx_source = expected.or(elab.expected_return_ty);
    if let Some(exp) = ctx_source {
        if let TermData::ErrorResult { result, .. } = elab.pool().view(exp.core) {
            ctx_source = Some(TypeRef::new(result, exp.env));
        }
    }
    let (subject_ty, expected_outputs): (TypeRef, SmallVec<[(fcu::SymId, TermId); 4]>) =
        match ctx_source.map(|e| (e, elab.pool().view(e.core))) {
            Some((exp, TermData::CodePattern { subject, context })) => (
                TypeRef::new(subject, exp.env),
                context.into_iter().collect(),
            ),
            _ => (TypeRef::from_closed(TermId::ANY_TYPE), SmallVec::new()),
        };

    let owner_id = AnalUnitId(elab.unit.pack_u64());
    let mut frag_builder = BodyIrBuilder::new(
        owner_id,
        elab.owner_decl,
        FunctionPhase::Runtime,
        SafetyLevel::Safe,
        ContractBoundary::Private,
        frag_span,
    );
    let mut frag_locals = crate::locals::LocalTable::new();

    // Mirror outer comptime locals (`min_val`, etc.) so pattern guards evaluate cross-stage values!
    for (outer_idx, slot) in elab.locals.slots.iter().enumerate() {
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
    }
    let mirror_count = frag_locals.slots.len();

    let prev_modal = elab.modal;
    let prev_in_comptime_block = elab.in_comptime_block;
    let prev_in_const_local_init = elab.in_const_local_init;
    let prev_quote_hole = elab.active_quote_hole.replace(None);
    let prev_expected_return = elab.expected_return_ty.take();
    let prev_had_body_error = elab.had_body_error;
    let mut frag_expr_handles = rustc_hash::FxHashMap::default();
    let mut frag_control = Vec::new();
    let mut frag_captures = Vec::new();
    let mut frag_effects = Vec::new();
    let mut frag_handled_ops = Vec::new();
    let mut frag_uninit = rustc_hash::FxHashSet::default();
    elab.modal.remove(crate::undo::UnitModalFlags::IN_COMPTIME);
    elab.modal.remove(crate::undo::UnitModalFlags::IN_UNSAFE);
    elab.modal.insert(crate::undo::UnitModalFlags::IN_QUOTE);
    elab.in_comptime_block = false;
    elab.in_const_local_init = false;
    std::mem::swap(&mut elab.body, &mut frag_builder);
    std::mem::swap(&mut elab.locals, &mut frag_locals);
    std::mem::swap(&mut elab.expr_code_handles, &mut frag_expr_handles);
    std::mem::swap(&mut elab.control, &mut frag_control);
    std::mem::swap(&mut elab.captures, &mut frag_captures);
    std::mem::swap(&mut elab.effects, &mut frag_effects);
    std::mem::swap(&mut elab.handled_effect_ops, &mut frag_handled_ops);
    std::mem::swap(&mut elab.uninit_locals, &mut frag_uninit);
    let pat_res =
        crate::patterns::elaborate_pattern(exec, elab, file, quoted_pat, subject_ty, false);
    std::mem::swap(&mut elab.uninit_locals, &mut frag_uninit);
    std::mem::swap(&mut elab.handled_effect_ops, &mut frag_handled_ops);
    std::mem::swap(&mut elab.effects, &mut frag_effects);
    std::mem::swap(&mut elab.captures, &mut frag_captures);
    std::mem::swap(&mut elab.control, &mut frag_control);
    std::mem::swap(&mut elab.expr_code_handles, &mut frag_expr_handles);
    std::mem::swap(&mut elab.locals, &mut frag_locals);
    std::mem::swap(&mut elab.body, &mut frag_builder);
    elab.expected_return_ty = prev_expected_return;
    elab.active_quote_hole = prev_quote_hole;
    elab.in_const_local_init = prev_in_const_local_init;
    elab.in_comptime_block = prev_in_comptime_block;
    elab.modal = prev_modal;

    let elab_pat = pat_res?;
    if prev_had_body_error.is_none()
        && let Some(diag) = elab.had_body_error
    {
        return Err(ElabError::Failed(diag));
    }

    let mut outputs: Vec<PatternOutputEntry> = Vec::new();
    let mut code_ctx_pairs: SmallVec<[(fcu::SymId, TermId); 4]> = SmallVec::new();
    for idx in mirror_count..frag_locals.slots.len() {
        let slot = &frag_locals.slots[idx];
        if slot.flags.contains(LocalSlotFlags::SYNTHETIC) {
            continue;
        }
        if let Some(raw_sym) = slot.name.get() {
            if frag_locals.lookup_name(raw_sym) != Some(LocalIdx(idx as u32)) {
                continue;
            }
            let raw_name = elab.pool().sym_str(raw_sym).to_string();
            // Apply explicit pattern-quote output port renames (`'[out = inner]<inner>`).
            let exported_sym = subs
                .iter()
                .find_map(|sub| {
                    let src_matches = match &file.expr(sub.binding).kind {
                        crate::hir_repr::OwnedExprKind::UnresolvedIdent(n)
                        | crate::hir_repr::OwnedExprKind::ResolvedLocal(n, _)
                        | crate::hir_repr::OwnedExprKind::ResolvedFnParam(n, _) => n == &raw_name,
                        _ => false,
                    };
                    src_matches.then(|| elab.intern_sym(&sub.port))
                })
                .unwrap_or(raw_sym);
            outputs.push(PatternOutputEntry {
                name: exported_sym,
                local: LocalIdx(idx as u32),
                ty: slot.ty,
            });
            code_ctx_pairs.push((exported_sym, slot.ty.core));
        }
    }

    // If an expected pattern output context was given, validate output binder names match.
    if !expected_outputs.is_empty() && !code_ctx_pairs.is_empty() {
        for &(actual_sym, _) in &code_ctx_pairs {
            if !expected_outputs.iter().any(|&(es, _)| es == actual_sym) {
                let actual_name = elab.pool().sym_str(actual_sym).to_string();
                let diag = elab.emit_error(
                    span,
                    Some(2404),
                    format!(
                        "pattern code output binder `{actual_name}` does not match expected pattern context"
                    ),
                );
                return Err(ElabError::Failed(diag));
            }
        }
    }

    let has_guard_exprs = frag_builder.expr_count() > 0;
    let dummy_root = frag_builder.emit_unit(TypeRef::from_closed(TermId::VOID), frag_span);
    let frag_ir = frag_builder.finish(dummy_root);
    let patterns = frag_ir.patterns.clone();
    let guard_ir = if has_guard_exprs { Some(frag_ir) } else { None };

    let pfrag = PatternFragment {
        patterns,
        guard_ir,
        root: elab_pat.pat_id,
        subject_ty,
        outputs: outputs.into_boxed_slice(),
    };

    let code_handle = elab.code_store.insert_pattern(Arc::new(pfrag));
    let code_ty_core = elab.pool().intern_term(
        elab.tid(),
        &TermKey::CodePattern {
            subject: subject_ty.core,
            context: &code_ctx_pairs,
        },
    );
    let code_ty = TypeRef::from_closed(code_ty_core);
    let expr_id = elab.body.emit_unit(code_ty, frag_span);
    elab.expr_code_handles.insert(expr_id, code_handle);
    Ok((expr_id, code_ty))
}

/// Specialize-elaborate a call to a `comptime fn` that produces a CMTT code fragment
/// (`CodeExpr` or `CodePattern`), keeping `elab.code_store` shared so nested multi-stage
/// quotes and splices (`compose_plus_one(AFFINE_CODE)`, `guarded_pair(10u32)`,
/// `quoted_ptr_update()`) preserve their live `CodeHandleId`s across stages.
pub fn eval_code_producing_comptime_call(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    callee_decl: DeclId,
    clause_bindings: &[(fcu::SymId, TermId, TermId)],
    pre_args: &[(ExprId, TypeRef)],
    final_ret: TypeRef,
    span: SourceSpan,
) -> ElabResult<Option<(ExprId, TypeRef)>> {
    let Some((callee_file, callee_item)) = exec.load_decl_hir(elab.pt.fcu, callee_decl) else {
        return Ok(None);
    };
    let crate::hir_repr::OwnedItemKind::Fn(fn_sig, body_id) = &callee_item.kind else {
        return Ok(None);
    };

    // Extract argument comptime values and/or live CMTT `CodeHandleId`s from `pre_args`.
    let mut arg_handles: SmallVec<[Option<comptime_vm::CodeHandleId>; 4]> =
        SmallVec::with_capacity(pre_args.len());
    let mut arg_ct_vals: SmallVec<[Option<TermId>; 4]> = SmallVec::with_capacity(pre_args.len());
    for &(arg_e, _) in pre_args {
        let h = resolve_expr_code_handle(elab, arg_e);
        let ct = crate::exprs::extract_const_term_for_stage(elab, arg_e);
        arg_handles.push(h);
        arg_ct_vals.push(ct);
    }

    // If any positional argument is still symbolic (e.g. inside an unspecialized runtime function
    // parameterized by `comptime pattern: str`), defer evaluation until specialization instead of
    // splicing an unmaterialized fragment with uninitialized captured locals.
    let has_symbolic_arg = pre_args.len() != fn_sig.params.len()
        || arg_handles
            .iter()
            .zip(arg_ct_vals.iter())
            .any(|(h, ct)| h.is_none() && ct.is_none());
    if has_symbolic_arg {
        return Ok(None);
    }

    let range = UnitElab::to_range(span);
    let owner_id = AnalUnitId(elab.unit.pack_u64());
    let mut callee_builder = BodyIrBuilder::new(
        owner_id,
        callee_decl,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Private,
        range,
    );
    let mut callee_locals = crate::locals::LocalTable::new();
    let mut scope = crate::sigs::TypeEvalScope::new();
    let mut new_clause_scope: Vec<(fcu::SymId, Option<(u32, u32)>, TermId, TermId)> =
        Vec::with_capacity(clause_bindings.len());
    for &(sym, val_term, dom_term) in clause_bindings {
        let name_str = elab.pool().sym_str(sym).to_string();
        let sort = elab.pool().sort(val_term);
        scope
            .params
            .push((name_str, None, val_term, dom_term, sort));
        new_clause_scope.push((sym, None, val_term, dom_term));
    }
    let callee_body_hir = callee_file.body(*body_id);
    for (idx, p) in fn_sig.params.iter().enumerate() {
        let p_ty = pre_args
            .get(idx)
            .map(|&(_, t)| t)
            .or_else(|| {
                let ty_e = match p.ty.kind {
                    crate::hir_repr::OwnedTyParamKind::Positional(e)
                    | crate::hir_repr::OwnedTyParamKind::PositionalDependencyCatched(_, e)
                    | crate::hir_repr::OwnedTyParamKind::Optional(_, e, _)
                    | crate::hir_repr::OwnedTyParamKind::Variadic(_, e) => Some(e),
                    _ => None,
                }?;
                crate::sigs::eval_type_expr(exec, elab.pt, &callee_file, ty_e, &scope)
                    .ok()
                    .map(TypeRef::from_closed)
            })
            .unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE));
        let p_sym = elab.intern_sym(&p.name);
        let p_hir_local = callee_body_hir
            .params
            .get(idx)
            .map_or(crate::locals::NO_HIR_LOCAL, |bp| bp.local_id);
        let body_idx = callee_builder.push_param(p_ty, OptSymId::some(p_sym), false);
        let tbl_idx = callee_locals.push_slot(crate::locals::LocalSlot::new(
            p_ty,
            LocalSlotFlags::PARAM | LocalSlotFlags::IMMUTABLE,
            p_hir_local,
            OptSymId::some(p_sym),
        ));
        debug_assert_eq!(body_idx, tbl_idx);
        if let Some(Some(h)) = arg_handles.get(idx) {
            callee_locals.extra_mut(tbl_idx).code_handle = Some(*h);
        }
        if let Some(Some(cv)) = arg_ct_vals.get(idx) {
            callee_locals.extra_mut(tbl_idx).comptime_const_val = Some(*cv);
        }
    }

    let prev_modal = elab.modal;
    let prev_exp_ret = elab.expected_return_ty;
    let prev_ct_block = elab.in_comptime_block;
    let prev_had_body_error = elab.had_body_error;
    let prev_loc = (elab.file, elab.pkg, elab.module);
    let prev_clause_scope = std::mem::replace(&mut elab.clause_scope, new_clause_scope);
    let mut callee_expr_handles = rustc_hash::FxHashMap::default();
    let mut callee_control = Vec::new();
    let mut callee_captures = Vec::new();
    let mut callee_effects = Vec::new();
    let mut callee_handled_ops = Vec::new();
    let mut callee_uninit = rustc_hash::FxHashSet::default();
    elab.file = callee_file.file_id;
    elab.pkg = callee_file.pkg;
    elab.module = callee_file.module;
    elab.modal |= crate::undo::UnitModalFlags::IN_COMPTIME;
    elab.modal.remove(crate::undo::UnitModalFlags::IN_QUOTE);
    elab.in_comptime_block = true;
    elab.expected_return_ty = Some(final_ret);
    std::mem::swap(&mut elab.body, &mut callee_builder);
    std::mem::swap(&mut elab.locals, &mut callee_locals);
    std::mem::swap(&mut elab.expr_code_handles, &mut callee_expr_handles);
    std::mem::swap(&mut elab.control, &mut callee_control);
    std::mem::swap(&mut elab.captures, &mut callee_captures);
    std::mem::swap(&mut elab.effects, &mut callee_effects);
    std::mem::swap(&mut elab.handled_effect_ops, &mut callee_handled_ops);
    std::mem::swap(&mut elab.uninit_locals, &mut callee_uninit);
    let body_res = elaborate_expr(
        exec,
        elab,
        &callee_file,
        callee_body_hir.value,
        Some(final_ret),
    );
    std::mem::swap(&mut elab.uninit_locals, &mut callee_uninit);
    std::mem::swap(&mut elab.handled_effect_ops, &mut callee_handled_ops);
    std::mem::swap(&mut elab.effects, &mut callee_effects);
    std::mem::swap(&mut elab.captures, &mut callee_captures);
    std::mem::swap(&mut elab.control, &mut callee_control);
    std::mem::swap(&mut elab.expr_code_handles, &mut callee_expr_handles);
    std::mem::swap(&mut elab.locals, &mut callee_locals);
    std::mem::swap(&mut elab.body, &mut callee_builder);
    elab.clause_scope = prev_clause_scope;
    elab.file = prev_loc.0;
    elab.pkg = prev_loc.1;
    elab.module = prev_loc.2;
    elab.expected_return_ty = prev_exp_ret;
    elab.in_comptime_block = prev_ct_block;
    elab.modal = prev_modal;

    let (ret_expr, ret_ty) = body_res?;
    if prev_had_body_error.is_none()
        && let Some(diag) = elab.had_body_error
    {
        return Err(ElabError::Failed(diag));
    }
    let static_handle = resolve_expr_code_handle_in(
        &callee_builder,
        &callee_locals,
        &callee_expr_handles,
        ret_expr,
    );

    // Execute the elaborated `comptime fn` body in `ComptimeVm` when concrete comptime
    // arguments / CMTT code handles are available so loops, branches, captured comptime locals,
    // checked code combinators, and nested splices evaluate dynamically.
    let vm_args: Vec<comptime_vm::ComptimeVal> = arg_handles
        .iter()
        .zip(arg_ct_vals.iter())
        .map(|(h, ct)| {
            if let Some(handle) = h {
                comptime_vm::ComptimeVal::code(*handle)
            } else {
                comptime_vm::ComptimeVal::term(ct.unwrap_or(TermId::VAL_UNIT))
            }
        })
        .collect();

    let callee_ir = Arc::new(callee_builder.finish(ret_expr));
    let mut diags = Vec::new();
    let eval_res = {
        let mut host = FcuComptimeHost::with_services(elab.pt, exec, &exec.comptime_services);
        let mut vm = comptime_vm::ComptimeVm::new(
            &mut host,
            elab.unit,
            comptime_vm::VmBudget::default(),
            &mut elab.staged_synth,
            &mut diags,
        );
        std::mem::swap(&mut vm.code_store, &mut elab.code_store);
        let res = vm.eval_body_val(&callee_ir, &vm_args);
        std::mem::swap(&mut vm.code_store, &mut elab.code_store);
        res
    };

    let mut first_err_diag = None;
    for d in diags {
        let diag_span = if d.span != body_ir::SourceRange::DUMMY
            && (d.span.start > 0 || d.span.end > 0)
            && d.span.start <= d.span.end
        {
            SourceSpan::new(d.span.start, d.span.end)
        } else {
            span
        };
        match d.severity {
            comptime_vm::DiagnosticSeverity::Error => {
                if elab.undo.in_speculative_probe() {
                    return Err(ElabError::TransitiveFail);
                }
                let id = elab.emit_error(diag_span, Some(2503), d.message);
                first_err_diag.get_or_insert(id);
            }
            comptime_vm::DiagnosticSeverity::Warning => {
                if !elab.undo.in_speculative_probe() {
                    elab.emit_warning(diag_span, Some(2503), d.message);
                }
            }
            comptime_vm::DiagnosticSeverity::Note => {
                if !elab.undo.in_speculative_probe() {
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
    }
    if let Some(id) = first_err_diag {
        return Err(ElabError::Failed(id));
    }

    // A static handle can represent a successful staged result, but cannot
    // establish that the generator reached its quote without failing.
    let value = eval_res.map_err(|vm_err| {
        if elab.undo.in_speculative_probe() {
            return ElabError::TransitiveFail;
        }
        let msg = crate::type_display::format_vm_error(elab.pt.fcu, &vm_err);
        ElabError::Failed(elab.emit_error(
            span,
            Some(2503),
            format!("CMTT code generation failed: {msg}"),
        ))
    })?;
    let vm_res_handle = value.as_code();

    let Some(res_handle) = vm_res_handle.or(static_handle) else {
        return Ok(None);
    };

    let eff_ty = if matches!(
        elab.pool().view(final_ret.core),
        TermData::CodeExpr { .. } | TermData::CodePattern { .. }
    ) {
        final_ret
    } else {
        ret_ty
    };
    let expr_id = elab.body.emit_unit(eff_ty, range);
    elab.expr_code_handles.insert(expr_id, res_handle);
    Ok(Some((expr_id, eff_ty)))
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

fn collect_fragment_referenced_locals(
    ir: &body_ir::BodyIr,
    handles: &rustc_hash::FxHashMap<ExprId, comptime_vm::CodeHandleId>,
) -> rustc_hash::FxHashSet<LocalIdx> {
    let mut used = rustc_hash::FxHashSet::default();
    let r = ir.as_ref();
    for idx in 0..r.node_count() {
        let expr = ExprId(idx as u32);
        match r.expr_view(expr) {
            body_ir::ExprView::Local(l) if !handles.contains_key(&expr) => {
                used.insert(l);
            }
            body_ir::ExprView::AssignLocal { root, .. } => {
                used.insert(root);
            }
            body_ir::ExprView::AssignPlace { place, .. } => {
                used.insert(place.root);
            }
            body_ir::ExprView::QuoteExpr { ports, .. }
            | body_ir::ExprView::SpliceExpr { ports, .. } => {
                for pb in ports.iter() {
                    used.insert(pb.local);
                }
            }
            body_ir::ExprView::PublishLocalDef { captures, .. } => {
                for (loc, _) in captures.iter() {
                    used.insert(loc);
                }
            }
            _ => {}
        }
    }
    for frag in &ir.quote_fragments {
        for port in frag.ports.iter() {
            if let Some(dl) = port.default_caller_local.to_option() {
                used.insert(dl);
            }
        }
        for cap in frag.capture_outer_locals.iter() {
            if let Some(ol) = cap.outer_local.to_option() {
                used.insert(ol);
            }
        }
    }
    used
}

/// Returns `true` if a quoted runtime fragment executes any `unsafe { ... }` scope,
/// raw intrinsic, or splices an `unsafe` code fragment (DR-0019 item 3).
pub(crate) fn fragment_contains_unsafe(
    pool: &semantic_pool::SemanticPool,
    ir: &body_ir::BodyIr,
) -> bool {
    let r = ir.as_ref();
    for idx in 0..r.node_count() {
        match r.expr_view(ExprId(idx as u32)) {
            body_ir::ExprView::UnsafeScope(_) | body_ir::ExprView::Intrinsic { .. } => return true,
            body_ir::ExprView::SpliceExpr { code, .. }
                if pool.is_code_expr_unsafe(r.ty(code).core) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

/// Recursively checks whether `ty` is or contains a comptime-only type (`Object`, `Symbol`,
/// `Type`, `meta.List<T>`, `CodeExpr`, `ComptimeFunction`, etc.) that cannot cross a CMTT
/// runtime code interface.
pub(crate) fn contains_comptime_only_type(fcu: &fcu::Fcu, ty: TermId, depth: u32) -> bool {
    if depth > 32 || ty == TermId::ANY_TYPE || ty == TermId::VOID || ty == TermId::UNIT {
        return false;
    }
    match fcu.pool.view(ty) {
        TermData::Primitive(p) => p.is_comptime_only(),
        TermData::DomainMarker(d) => d != semantic_pool::DomainMarker::Any,
        TermData::ComptimeFunction(_)
        | TermData::NormalFormFunction { .. }
        | TermData::CodeExpr { .. }
        | TermData::CodePattern { .. } => true,
        TermData::Optional(inner)
        | TermData::Pointer(inner)
        | TermData::Lift(inner)
        | TermData::UnsafeFunction(inner)
        | TermData::PureFunction(inner)
        | TermData::AbiFunction { inner, .. }
        | TermData::RefinedTrait { base: inner, .. }
        | TermData::RefinedCallback { base: inner, .. }
        | TermData::TypeCore { body: inner, .. }
        | TermData::DeferredErrorResult { result: inner, .. }
        | TermData::Computation { result: inner, .. } => {
            contains_comptime_only_type(fcu, inner, depth + 1)
        }
        TermData::ErrorResult { errors, result } => {
            contains_comptime_only_type(fcu, result, depth + 1)
                || errors
                    .iter()
                    .any(|&e| contains_comptime_only_type(fcu, e, depth + 1))
        }
        TermData::Tuple(elems) | TermData::ValTuple(elems) => elems
            .iter()
            .any(|&e| contains_comptime_only_type(fcu, e, depth + 1)),
        TermData::Record(fields) => fields
            .iter()
            .any(|&(_, fty)| contains_comptime_only_type(fcu, fty, depth + 1)),
        TermData::Function { params, result } => {
            contains_comptime_only_type(fcu, result, depth + 1)
                || params
                    .iter()
                    .any(|p| contains_comptime_only_type(fcu, p.ty, depth + 1))
        }
        TermData::Closure {
            environment,
            signature,
        } => {
            contains_comptime_only_type(fcu, signature, depth + 1)
                || environment
                    .iter()
                    .any(|&e| contains_comptime_only_type(fcu, e, depth + 1))
        }
        TermData::ContextualClosure { context, signature } => {
            contains_comptime_only_type(fcu, context, depth + 1)
                || contains_comptime_only_type(fcu, signature, depth + 1)
        }
        TermData::Nominal { decl, args } => {
            if fcu
                .decls
                .nominals
                .get(decl.0)
                .is_some_and(|hdr| hdr.is_comptime_only)
                || fcu.cold_meta.decl_path(decl).is_some_and(|p| {
                    p.starts_with("meta.")
                        && !p.ends_with(".SourceSpan")
                        && !p.ends_with(".CallerLocation")
                        && !p.ends_with(".StructInit")
                        && !p.ends_with(".InPlaceStructInit")
                        && !p.ends_with(".TupleInit")
                        && !p.ends_with(".VariantInit")
                })
            {
                return true;
            }
            args.iter()
                .any(|&a| contains_comptime_only_type(fcu, a, depth + 1))
        }
        TermData::NormalForm { head, args, .. } => {
            if fcu
                .cold_meta
                .decl_path(head)
                .is_some_and(|p| p.starts_with("meta."))
            {
                return true;
            }
            args.iter()
                .any(|&a| contains_comptime_only_type(fcu, a, depth + 1))
        }
        _ => false,
    }
}

fn validate_cmtt_code_types_walk(
    fcu: &fcu::Fcu,
    unit: fcu::AnalUnit,
    file_id: fcu::FileId,
    span: SourceSpan,
    term: TermId,
    visited: &mut rustc_hash::FxHashSet<TermId>,
    depth: u32,
) -> ElabResult<()> {
    if depth > 48 || !visited.insert(term) {
        return Ok(());
    }
    match fcu.pool.view(term) {
        TermData::CodeExpr { context, result } => {
            let mut seen = rustc_hash::FxHashSet::default();
            for &(sym, ty) in &context {
                if !seen.insert(sym) {
                    let pname = fcu.pool.sym_str(sym);
                    return Err(crate::sigs::sig_error(
                        fcu,
                        unit,
                        file_id,
                        span,
                        format!("duplicate port `{pname}` in CMTT code type"),
                    ));
                }
                if contains_comptime_only_type(fcu, ty, 0) {
                    let ty_desc = crate::type_display::format_term(fcu, ty);
                    return Err(crate::sigs::sig_error(
                        fcu,
                        unit,
                        file_id,
                        span,
                        format!(
                            "CMTT runtime code interface cannot contain comptime-only type `{ty_desc}`"
                        ),
                    ));
                }
            }
            if contains_comptime_only_type(fcu, result, 0) {
                let ty_desc = crate::type_display::format_term(fcu, result);
                return Err(crate::sigs::sig_error(
                    fcu,
                    unit,
                    file_id,
                    span,
                    format!(
                        "CMTT runtime code interface cannot contain comptime-only type `{ty_desc}`"
                    ),
                ));
            }
        }
        TermData::CodePattern { subject, context } => {
            if contains_comptime_only_type(fcu, subject, 0) {
                let ty_desc = crate::type_display::format_term(fcu, subject);
                return Err(crate::sigs::sig_error(
                    fcu,
                    unit,
                    file_id,
                    span,
                    format!(
                        "CMTT runtime code interface cannot contain comptime-only type `{ty_desc}`"
                    ),
                ));
            }
            let mut seen = rustc_hash::FxHashSet::default();
            for &(sym, ty) in &context {
                if !seen.insert(sym) {
                    let pname = fcu.pool.sym_str(sym);
                    return Err(crate::sigs::sig_error(
                        fcu,
                        unit,
                        file_id,
                        span,
                        format!("duplicate port `{pname}` in CMTT code pattern type"),
                    ));
                }
                if contains_comptime_only_type(fcu, ty, 0) {
                    let ty_desc = crate::type_display::format_term(fcu, ty);
                    return Err(crate::sigs::sig_error(
                        fcu,
                        unit,
                        file_id,
                        span,
                        format!(
                            "CMTT runtime code interface cannot contain comptime-only type `{ty_desc}`"
                        ),
                    ));
                }
            }
        }
        TermData::Optional(inner)
        | TermData::Pointer(inner)
        | TermData::Lift(inner)
        | TermData::ComptimeFunction(inner)
        | TermData::UnsafeFunction(inner)
        | TermData::PureFunction(inner)
        | TermData::AbiFunction { inner, .. }
        | TermData::NormalFormFunction { inner, .. }
        | TermData::RefinedTrait { base: inner, .. }
        | TermData::RefinedCallback { base: inner, .. }
        | TermData::TypeCore { body: inner, .. }
        | TermData::DeferredErrorResult { result: inner, .. }
        | TermData::Computation { result: inner, .. } => {
            validate_cmtt_code_types_walk(fcu, unit, file_id, span, inner, visited, depth + 1)?;
        }
        TermData::ErrorResult { errors, result } => {
            validate_cmtt_code_types_walk(fcu, unit, file_id, span, result, visited, depth + 1)?;
            for e in errors {
                validate_cmtt_code_types_walk(fcu, unit, file_id, span, e, visited, depth + 1)?;
            }
        }
        TermData::Function { params, result } => {
            for p in params {
                validate_cmtt_code_types_walk(fcu, unit, file_id, span, p.ty, visited, depth + 1)?;
            }
            validate_cmtt_code_types_walk(fcu, unit, file_id, span, result, visited, depth + 1)?;
        }
        TermData::Closure {
            environment,
            signature,
        } => {
            for e in environment {
                validate_cmtt_code_types_walk(fcu, unit, file_id, span, e, visited, depth + 1)?;
            }
            validate_cmtt_code_types_walk(fcu, unit, file_id, span, signature, visited, depth + 1)?;
        }
        TermData::ContextualClosure { context, signature } => {
            validate_cmtt_code_types_walk(fcu, unit, file_id, span, context, visited, depth + 1)?;
            validate_cmtt_code_types_walk(fcu, unit, file_id, span, signature, visited, depth + 1)?;
        }
        TermData::Tuple(elems) | TermData::ValTuple(elems) => {
            for e in elems {
                validate_cmtt_code_types_walk(fcu, unit, file_id, span, e, visited, depth + 1)?;
            }
        }
        TermData::Record(fields) => {
            for (_, fty) in fields {
                validate_cmtt_code_types_walk(fcu, unit, file_id, span, fty, visited, depth + 1)?;
            }
        }
        TermData::Nominal { args, .. } | TermData::NormalForm { args, .. } => {
            for a in args {
                validate_cmtt_code_types_walk(fcu, unit, file_id, span, a, visited, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn validate_cmtt_types_in_decl_sig(pt: &PerThread<'_>, decl: DeclId) -> ElabResult<()> {
    let Some(sig) = pt.fcu.decls.sigs.get(decl.0) else {
        return Ok(());
    };
    let Some(meta) = pt.fcu.decls.meta(decl) else {
        return Ok(());
    };
    let span = pt
        .fcu
        .decls
        .cold_diag
        .get(decl.0)
        .map_or(SourceSpan::DUMMY, |d| d.span);
    let mut visited = rustc_hash::FxHashSet::default();
    validate_cmtt_code_types_walk(
        pt.fcu,
        pt.active_unit,
        meta.file,
        span,
        sig.sig,
        &mut visited,
        0,
    )
}

pub(crate) fn validate_cmtt_types_in_alias(pt: &PerThread<'_>, decl: DeclId) -> ElabResult<()> {
    let Some(alias) = pt.fcu.decls.aliases.get(decl.0) else {
        return Ok(());
    };
    let Some(meta) = pt.fcu.decls.meta(decl) else {
        return Ok(());
    };
    let span = pt
        .fcu
        .decls
        .cold_diag
        .get(decl.0)
        .map_or(SourceSpan::DUMMY, |d| d.span);
    let mut visited = rustc_hash::FxHashSet::default();
    validate_cmtt_code_types_walk(
        pt.fcu,
        pt.active_unit,
        meta.file,
        span,
        alias.target_ty,
        &mut visited,
        0,
    )
}
