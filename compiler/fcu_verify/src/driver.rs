//! Per-`AnalUnit` `FnVerify` single-flight driver, `VerifyExecutor`, interface-boundary
//! short-circuit oracle, and streaming `BodyIr` drop hook (`04-downstream-no-package.md` §2.3–2.4).

use std::sync::Arc;

use body_ir::{BodyIr, BodyIrRef};
use fcu::{
    AnalUnit, BodyIrHandle, ContractBoundary, DeclFlags, DeclId, Dependee, DiagId, ElabError,
    ElabResult, Fcu, FileId, FnSummaryId, MemoryEffect, ModuleId, PerThread, PurityTier,
    SafetyLevel, Severity, SourceSpan, StackBoundKind, TermId, UnitExecutor, VerifyFlags,
    VerifyKey,
};

use crate::affine_cleanup::verify_affine_and_cleanup;
use crate::codec::{SummaryDraft, diag_code};
use crate::flow_behavior::verify_flow_and_certify_summary;
use crate::memory_effects::verify_memory_effects;
use crate::provider::{
    CalleeContractView, CalleeOracle, VerifyBodyProvider, resolve_body_contract_header,
};
use crate::scc::{discover_private_scc, discover_same_pkg_mutual_cycle, run_scc_kleene_fixpoint};

/// Single-unit `FnVerify` entry point (`04-downstream-no-package.md` §2.3).
///
/// Drives single-flight execution on `pt.fcu.units`, ensuring identical behavior whether called
/// directly on a single `PerThread` or concurrently across `N` worker threads via `Fcu::run_units`.
pub fn verify_unit(
    pt: &mut PerThread<'_>,
    key: VerifyKey,
    provider: &dyn VerifyBodyProvider,
) -> Result<FnSummaryId, DiagId> {
    let unit = AnalUnit::fn_verify(key);
    if pt.active_unit == unit {
        return verify_unit_claimed(pt, key, provider);
    }
    ensure_fn_verify_or_diag(pt, key, provider)
}

/// `fcu::UnitExecutor` adapter for driving parallel `FnVerify` batches through `Fcu::run_units`.
pub struct VerifyExecutor<'a, P: VerifyBodyProvider> {
    provider: &'a P,
}

impl<'a, P: VerifyBodyProvider> VerifyExecutor<'a, P> {
    #[inline]
    pub const fn new(provider: &'a P) -> Self {
        Self { provider }
    }
}

impl<P: VerifyBodyProvider> UnitExecutor for VerifyExecutor<'_, P> {
    fn execute_unit(&self, pt: &mut PerThread<'_>, unit: AnalUnit) -> ElabResult<u32> {
        let Some(key) = VerifyKey::from_anal_unit(unit) else {
            return Err(ElabError::MissingData(unit));
        };
        match verify_unit_claimed(pt, key, self.provider) {
            Ok(id) => Ok(id.0),
            Err(diag) => Err(ElabError::Failed(diag)),
        }
    }
}

/// Internal trait-object `UnitExecutor` wrapper used when demanding callees or SCC leaders.
pub(crate) struct DynVerifyExecutor<'a>(pub &'a dyn VerifyBodyProvider);

impl UnitExecutor for DynVerifyExecutor<'_> {
    fn execute_unit(&self, pt: &mut PerThread<'_>, unit: AnalUnit) -> ElabResult<u32> {
        let Some(key) = VerifyKey::from_anal_unit(unit) else {
            return Err(ElabError::MissingData(unit));
        };
        match verify_unit_claimed(pt, key, self.0) {
            Ok(id) => Ok(id.0),
            Err(diag) => Err(ElabError::Failed(diag)),
        }
    }
}

/// Demand `AnalUnit::FnVerify(key)` through `PerThread::drive_unit` (single-flight + cooperative
/// work-stealing + `DepGraph` `Dependee::FnSummary` recording), mapping errors cleanly to `DiagId`.
pub(crate) fn ensure_fn_verify_or_diag(
    pt: &mut PerThread<'_>,
    key: VerifyKey,
    provider: &dyn VerifyBodyProvider,
) -> Result<FnSummaryId, DiagId> {
    if let VerifyKey::Decl(decl) = key {
        pt.record_dep(Dependee::FnSummary(decl));
    }
    let unit = AnalUnit::fn_verify(key);
    let exec = DynVerifyExecutor(provider);
    match pt.drive_unit(unit, &exec) {
        Ok(raw_id) => Ok(FnSummaryId(raw_id)),
        Err(ElabError::Failed(diag)) => Err(diag),
        Err(ElabError::Cycle(cycle)) => {
            let u_min = cycle.first().copied().unwrap_or(unit);
            Err(pt.fcu.diags.record_cycle_once(u_min, &cycle))
        }
        Err(_) => Err(first_or_synth_diag(
            pt.fcu,
            unit,
            "verification failed due to transitive error",
        )),
    }
}

/// Execute `FnVerify` for a `unit` that has ALREADY been claimed on `pt` by `PerThread::drive_unit`.
fn verify_unit_claimed(
    pt: &mut PerThread<'_>,
    key: VerifyKey,
    provider: &dyn VerifyBodyProvider,
) -> Result<FnSummaryId, DiagId> {
    // Lease thread-local scratch bump arena (reset O(1) on scope exit, zero fragmentation).
    let _scratch_lease = pt.lease_bump();

    match key {
        VerifyKey::Decl(decl) => verify_decl_claimed(pt, decl, provider),
        VerifyKey::Instance(inst_id) => verify_instance_claimed(pt, inst_id, provider),
        VerifyKey::DropGlue(ty) => verify_drop_glue_claimed(pt, ty, provider),
    }
}

fn verify_decl_claimed(
    pt: &mut PerThread<'_>,
    decl: DeclId,
    provider: &dyn VerifyBodyProvider,
) -> Result<FnSummaryId, DiagId> {
    let unit = AnalUnit::fn_verify(VerifyKey::Decl(decl));

    // 1. Fast check: already published by an SCC leader?
    if let Some(&existing) = pt.fcu.decls.verify_summaries.get(decl.0) {
        return if !existing.is_none() {
            Ok(existing)
        } else {
            Err(first_or_synth_diag(
                pt.fcu,
                unit,
                "SCC verification failed for declaration",
            ))
        };
    }

    // 2. Check if `decl` belongs to a cyclic same-module `Private` SCC (Tarjan discovery).
    if let Some(scc) = discover_private_scc(pt, decl, provider) {
        if scc.leader == decl {
            return run_scc_kleene_fixpoint(pt, &scc, provider);
        }
        // Non-leader member: drive deterministic `scc.leader = min(DeclId)`.
        // Leader runs the entire SCC locally without ever waiting on us (strict DAG -> zero deadlock!).
        let _leader_res = ensure_fn_verify_or_diag(pt, VerifyKey::Decl(scc.leader), provider);
        if let Some(&published) = pt.fcu.decls.verify_summaries.get(decl.0) {
            return if !published.is_none() {
                Ok(published)
            } else {
                Err(first_or_synth_diag(
                    pt.fcu,
                    unit,
                    "verification failed inside mutually recursive private SCC",
                ))
            };
        }
        return Err(first_or_synth_diag(
            pt.fcu,
            unit,
            "SCC leader failed to publish summary",
        ));
    }

    // 3. Acyclic or interface-boundary function: single-pass verification!
    let key = VerifyKey::Decl(decl);
    let body_opt = provider.body_for(pt, key)?;
    let Some(body_arc) = body_opt.filter(|b| b.root.is_some()) else {
        // Re-check in case a racing SCC leader published and dropped this body in `check_mode`.
        if let Some(&published) = pt.fcu.decls.verify_summaries.get(decl.0) {
            return if !published.is_none() {
                Ok(published)
            } else {
                Err(first_or_synth_diag(
                    pt.fcu,
                    unit,
                    "verification failed for declaration",
                ))
            };
        }
        // Body-less declaration (extern / abstract trait method): synthesize summary from interface sig.
        let meta = provider.resolve_meta(pt.fcu, decl);
        let sig = provider.resolve_decl_sig(pt, decl);
        let contract = provider.resolve_contract(pt, decl);
        let view = CalleeContractView::from_interface_signature(pt.fcu, meta, sig, contract);
        let mut draft = SummaryDraft {
            flags: view.flags.with(VerifyFlags::AFFINE_ONCE_VERIFIED),
            safety_level: view.safety_level,
            purity_tier: view.purity_tier,
            memory_effect: view.memory_effect,
            boundary: view.boundary,
            stack_bytes: view.stack_bytes,
            stack_bound_kind: view.stack_bound_kind,
            error_row: view.error_row,
            effect_row: view.effect_row,
            footprint: view.footprint,
            reachability: view.reachability,
            param_contracts: view.param_contracts,
            separated_pairs: view.separated_pairs,
            cleanup_sites: Vec::new(),
            drop_glue_roots: Vec::new(),
            flow_elisions: Default::default(),
            text_regions: view.text_regions,
            callsite_behaviors: Vec::new(),
        };
        let id = draft.publish_to(pt.fcu);
        pt.fcu.decls.verify_summaries.publish(decl.0, id);
        return Ok(id);
    };

    let in_mutual_cycle = discover_same_pkg_mutual_cycle(pt, decl, provider);
    let caller_pkg = provider.resolve_meta(pt.fcu, decl).map(|m| m.pkg);
    let mut oracle = SingleFlightOracle {
        provider,
        in_mutual_cycle,
        caller_pkg,
    };
    let (mut draft, first_err) =
        verify_body_with_oracle(pt, unit, decl, (*body_arc).as_ref(), provider, &mut oracle);

    if let Some(diag) = first_err {
        pt.fcu
            .decls
            .verify_summaries
            .publish(decl.0, FnSummaryId::NONE);
        if !in_mutual_cycle {
            maybe_drop_opaque_body(pt.fcu, key, body_arc, provider);
        }
        return Err(diag);
    }

    let id = draft.publish_to(pt.fcu);
    pt.fcu.decls.verify_summaries.publish(decl.0, id);

    // 4. Streaming `BodyIr` drop hook (`check_mode = true`) IMMEDIATELY after summary publication!
    if !in_mutual_cycle {
        maybe_drop_opaque_body(pt.fcu, key, body_arc, provider);
    }
    Ok(id)
}

fn verify_instance_claimed(
    pt: &mut PerThread<'_>,
    inst_id: fcu::OpenInstanceId,
    provider: &dyn VerifyBodyProvider,
) -> Result<FnSummaryId, DiagId> {
    let key = VerifyKey::Instance(inst_id);
    let unit = AnalUnit::fn_verify(key);
    let owner_decl = pt
        .fcu
        .open_instances
        .key(inst_id)
        .map_or(DeclId(0), |k| k.owner);

    let Some(body_arc) = provider.body_for(pt, key)?.filter(|b| b.root.is_some()) else {
        let meta = provider.resolve_meta(pt.fcu, owner_decl);
        let sig = provider.resolve_decl_sig(pt, owner_decl);
        let contract = provider.resolve_contract(pt, owner_decl);
        let view = CalleeContractView::from_interface_signature(pt.fcu, meta, sig, contract);
        let mut draft = SummaryDraft {
            flags: view.flags.with(VerifyFlags::AFFINE_ONCE_VERIFIED),
            safety_level: view.safety_level,
            purity_tier: view.purity_tier,
            memory_effect: view.memory_effect,
            boundary: view.boundary,
            stack_bytes: view.stack_bytes,
            stack_bound_kind: view.stack_bound_kind,
            error_row: view.error_row,
            effect_row: view.effect_row,
            footprint: view.footprint,
            reachability: view.reachability,
            param_contracts: view.param_contracts,
            separated_pairs: view.separated_pairs,
            cleanup_sites: Vec::new(),
            drop_glue_roots: Vec::new(),
            flow_elisions: Default::default(),
            text_regions: view.text_regions,
            callsite_behaviors: Vec::new(),
        };
        return Ok(draft.publish_to(pt.fcu));
    };

    let in_mutual_cycle = discover_same_pkg_mutual_cycle(pt, owner_decl, provider);
    let caller_pkg = provider.resolve_meta(pt.fcu, owner_decl).map(|m| m.pkg);
    let mut oracle = SingleFlightOracle {
        provider,
        in_mutual_cycle,
        caller_pkg,
    };
    let (mut draft, first_err) = verify_body_with_oracle(
        pt,
        unit,
        owner_decl,
        (*body_arc).as_ref(),
        provider,
        &mut oracle,
    );

    if let Some(diag) = first_err {
        maybe_drop_opaque_body(pt.fcu, key, body_arc, provider);
        return Err(diag);
    }

    let id = draft.publish_to(pt.fcu);
    maybe_drop_opaque_body(pt.fcu, key, body_arc, provider);
    Ok(id)
}

fn verify_drop_glue_claimed(
    pt: &mut PerThread<'_>,
    ty: TermId,
    provider: &dyn VerifyBodyProvider,
) -> Result<FnSummaryId, DiagId> {
    let key = VerifyKey::DropGlue(ty);
    let unit = AnalUnit::fn_verify(key);

    if let Some(body_arc) = provider.body_for(pt, key)? {
        let decl = body_arc.header.decl;
        let mut oracle = SingleFlightOracle {
            provider,
            in_mutual_cycle: false,
            caller_pkg: provider.resolve_meta(pt.fcu, decl).map(|m| m.pkg),
        };
        let (mut draft, first_err) =
            verify_body_with_oracle(pt, unit, decl, (*body_arc).as_ref(), provider, &mut oracle);
        if let Some(diag) = first_err {
            maybe_drop_opaque_body(pt.fcu, key, body_arc, provider);
            return Err(diag);
        }
        let id = draft.publish_to(pt.fcu);
        maybe_drop_opaque_body(pt.fcu, key, body_arc, provider);
        return Ok(id);
    }

    // Check for unconstrained generic parameter (`Rigid` / `Bound`): unknown `Drop` is NOT pure!
    if matches!(
        pt.fcu.pool.view(ty),
        semantic_pool::TermData::Rigid { .. } | semantic_pool::TermData::Bound { .. }
    ) && !provider.is_copy_type(pt, ty)
    {
        let mut draft = SummaryDraft {
            flags: VerifyFlags::EMPTY
                .with(VerifyFlags::NO_SYNC)
                .with(VerifyFlags::AFFINE_ONCE_VERIFIED),
            safety_level: SafetyLevel::Safe,
            purity_tier: PurityTier::P1,
            memory_effect: MemoryEffect::Unknown,
            boundary: ContractBoundary::Private,
            stack_bytes: 0,
            stack_bound_kind: StackBoundKind::Unbounded,
            error_row: TermId::EMPTY_ROW,
            effect_row: TermId::EMPTY_ROW,
            footprint: Vec::new(),
            reachability: Vec::new(),
            param_contracts: Vec::new(),
            separated_pairs: Vec::new(),
            cleanup_sites: Vec::new(),
            drop_glue_roots: Vec::new(),
            flow_elisions: Default::default(),
            text_regions: Vec::new(),
            callsite_behaviors: Vec::new(),
        };
        return Ok(draft.publish_to(pt.fcu));
    }

    // If `ty` is a nominal type with an explicit `impl Drop for ty`, inspect its `drop` method
    // summary/interface contract so `DropGlue(ty)` accurately propagates `system()`, `Write`,
    // and pure `outcomes empty_effect()` drops (`p5_e7301_implicit_drop_system`, `p6_pure_impure_drop`).
    if let Some(drop_fn) = crate::provider::nominal_drop_method(pt.fcu, ty, &[], &[]) {
        // An interface-boundary destructor can re-enter the function currently
        // waiting for this glue. Its declared P5 cannot certify that cycle.
        // Local private SCC edges are served from SccOracle's iteration table.
        let drop_view = if discover_same_pkg_mutual_cycle(pt, drop_fn, provider) {
            let meta = provider.resolve_meta(pt.fcu, drop_fn);
            let sig = provider.resolve_decl_sig(pt, drop_fn);
            let contract = provider.resolve_contract(pt, drop_fn);
            let mut view =
                CalleeContractView::from_interface_signature(pt.fcu, meta, sig, contract);
            view.flags = view.flags.without(VerifyFlags::TERMINATES);
            view.stack_bound_kind = StackBoundKind::Unbounded;
            view.purity_tier = crate::codec::join_purity_tier(view.purity_tier, PurityTier::P4);
            view
        } else {
            let sid = ensure_fn_verify_or_diag(pt, VerifyKey::Decl(drop_fn), provider)?;
            let Some(summary) = pt.fcu.summaries.get(sid) else {
                return Err(first_or_synth_diag(
                    pt.fcu,
                    unit,
                    "missing destructor summary",
                ));
            };
            CalleeContractView::from_published(pt.fcu, summary)
        };
        let mut relocated_footprint = Vec::with_capacity(drop_view.footprint.len());
        for mut fp in drop_view.footprint {
            if fp.root_kind == crate::codec::FootprintRootKind::EnvParam
                && let Some(actual) = crate::provider::drop_env_param_term(pt.fcu, ty, fp.slot)
                && let semantic_pool::TermData::RuntimeGlobal(gid) = pt.fcu.pool.view(actual)
            {
                match pt.fcu.runtime_origins.origin(gid) {
                    Some(fcu::GlobalRuntimeOrigin::DefaultAllocator) => continue,
                    Some(fcu::GlobalRuntimeOrigin::StaticAddr(decl)) => {
                        fp.root_kind = crate::codec::FootprintRootKind::GlobalStatic;
                        fp.slot = decl.0;
                    }
                    Some(fcu::GlobalRuntimeOrigin::ConstAddr { .. }) => {}
                    None => {
                        if let Some(info) = pt.fcu.pool.global_runtime_info(gid) {
                            fp.root_kind = crate::codec::FootprintRootKind::GlobalStatic;
                            fp.slot = info.owner.0;
                        }
                    }
                }
            }
            relocated_footprint.push(fp);
        }
        let mut draft = SummaryDraft {
            flags: drop_view.flags.with(VerifyFlags::AFFINE_ONCE_VERIFIED),
            safety_level: drop_view.safety_level,
            purity_tier: drop_view.purity_tier,
            memory_effect: drop_view.memory_effect,
            boundary: ContractBoundary::Private,
            stack_bytes: drop_view.stack_bytes,
            stack_bound_kind: drop_view.stack_bound_kind,
            error_row: TermId::EMPTY_ROW,
            effect_row: TermId::EMPTY_ROW,
            footprint: relocated_footprint,
            reachability: Vec::new(),
            param_contracts: drop_view.param_contracts,
            separated_pairs: Vec::new(),
            cleanup_sites: Vec::new(),
            drop_glue_roots: Vec::new(),
            flow_elisions: Default::default(),
            text_regions: drop_view.text_regions,
            callsite_behaviors: Vec::new(),
        };
        return Ok(draft.publish_to(pt.fcu));
    }

    // Trivial Copy / no-drop type vs structural non-Copy drop glue.
    let trivial = provider.is_copy_type(pt, ty) || !provider.needs_drop_type(pt, ty);
    let mut draft = if trivial {
        SummaryDraft {
            flags: VerifyFlags::EMPTY
                .with(VerifyFlags::IS_PURE)
                .with(VerifyFlags::TERMINATES)
                .with(VerifyFlags::NO_TRAP_OR_UNWIND)
                .with(VerifyFlags::NO_FREE)
                .with(VerifyFlags::NO_SYNC)
                .with(VerifyFlags::AFFINE_ONCE_VERIFIED),
            safety_level: SafetyLevel::Safe,
            purity_tier: PurityTier::P5,
            memory_effect: MemoryEffect::None,
            boundary: ContractBoundary::Private,
            stack_bytes: 0,
            stack_bound_kind: StackBoundKind::ExactBounded,
            error_row: TermId::EMPTY_ROW,
            effect_row: TermId::EMPTY_ROW,
            footprint: Vec::new(),
            reachability: Vec::new(),
            param_contracts: Vec::new(),
            separated_pairs: Vec::new(),
            cleanup_sites: Vec::new(),
            drop_glue_roots: Vec::new(),
            flow_elisions: Default::default(),
            text_regions: Vec::new(),
            callsite_behaviors: Vec::new(),
        }
    } else {
        // Non-trivial structural drop glue without an explicit top-level `impl Drop`
        // may invoke arbitrary field destructors (which may dereference pointers stored
        // inside fields, abort/trap, or perform synchronization; Issue 0032 / 0037).
        SummaryDraft {
            flags: VerifyFlags::EMPTY.with(VerifyFlags::AFFINE_ONCE_VERIFIED),
            safety_level: SafetyLevel::Safe,
            purity_tier: PurityTier::P2,
            memory_effect: MemoryEffect::Unknown,
            boundary: ContractBoundary::Private,
            stack_bytes: 0,
            // Structural glue without a body or a verified chain of field
            // destructors has no established stack bound.
            stack_bound_kind: StackBoundKind::Unbounded,
            error_row: TermId::EMPTY_ROW,
            effect_row: TermId::EMPTY_ROW,
            footprint: Vec::new(),
            reachability: Vec::new(),
            param_contracts: Vec::new(),
            separated_pairs: Vec::new(),
            cleanup_sites: Vec::new(),
            drop_glue_roots: Vec::new(),
            flow_elisions: Default::default(),
            text_regions: Vec::new(),
            callsite_behaviors: Vec::new(),
        }
    };
    Ok(draft.publish_to(pt.fcu))
}

/// Verify a concrete specialized [`body_ir::BodyIr`] (e.g. from monomorphization in `build`/`test`)
/// and publish its [`fcu::FnVerificationSummary`] without overwriting the generic declaration's
/// cached summary.
pub fn verify_specialized_body_summary(
    pt: &mut PerThread<'_>,
    decl: DeclId,
    body: BodyIrRef<'_>,
    provider: &dyn VerifyBodyProvider,
) -> FnSummaryId {
    let unit = AnalUnit::fn_verify(VerifyKey::Decl(decl));
    let mut oracle = SingleFlightOracle {
        provider,
        in_mutual_cycle: discover_same_pkg_mutual_cycle(pt, decl, provider),
        caller_pkg: provider.resolve_meta(pt.fcu, decl).map(|m| m.pkg),
    };
    let (mut draft, _first_err) =
        verify_body_with_oracle(pt, unit, decl, body, provider, &mut oracle);
    draft.publish_to(pt.fcu)
}

/// Run all three sub-verifiers (`affine_cleanup`, `memory_effects`, `flow_behavior`) on `body`.
pub(crate) fn verify_body_with_oracle(
    pt: &mut PerThread<'_>,
    unit: AnalUnit,
    decl: DeclId,
    body: BodyIrRef<'_>,
    provider: &dyn VerifyBodyProvider,
    oracle: &mut dyn CalleeOracle,
) -> (SummaryDraft, Option<DiagId>) {
    let meta = provider.resolve_meta(pt.fcu, decl);
    let sig = provider.resolve_decl_sig(pt, decl);
    let contract = provider.resolve_contract(pt, decl);
    let file = meta.map_or(FileId(0), |m| m.file);
    let caller_module = meta.map_or(ModuleId(0), |m| m.module);
    let declared_purity = sig.and_then(|s| s.attrs.declared_purity_tier());
    let declared_pure = meta.is_some_and(|m| m.flags.contains(DeclFlags::IS_PURE))
        || declared_purity.is_some_and(|t| (t as u8) >= (PurityTier::P4 as u8));
    let (boundary, safety_level, is_spec) = resolve_body_contract_header(body, meta, contract);

    // Comptime, NormalForm, and ghost `spec fn` functions do not execute as runtime code
    // (`AGENTS.md` §5: comptime has no pointers, and `spec fn` returns ghost `MemoryView`
    // expressions without runtime `&param` lifetime obligations or affine moves).
    if is_spec
        || body.header.safety() == Some(body_ir::SafetyLevel::Spec)
        || matches!(
            body.header.phase(),
            Some(body_ir::FunctionPhase::Comptime | body_ir::FunctionPhase::NormalForm)
        )
    {
        let mut flags = VerifyFlags::EMPTY
            .with(VerifyFlags::AFFINE_ONCE_VERIFIED)
            .with(VerifyFlags::NO_SYNC)
            .with(VerifyFlags::NO_FREE);
        if declared_pure {
            flags = flags.with(VerifyFlags::IS_PURE);
        }
        let draft = SummaryDraft {
            flags,
            safety_level,
            purity_tier: PurityTier::P4,
            memory_effect: fcu::MemoryEffect::None,
            boundary,
            stack_bytes: 0,
            stack_bound_kind: StackBoundKind::ExactBounded,
            error_row: TermId::EMPTY_ROW,
            effect_row: TermId::EMPTY_ROW,
            footprint: Vec::new(),
            reachability: Vec::new(),
            param_contracts: Vec::new(),
            separated_pairs: Vec::new(),
            cleanup_sites: Vec::new(),
            drop_glue_roots: Vec::new(),
            flow_elisions: Default::default(),
            text_regions: Vec::new(),
            callsite_behaviors: Vec::new(),
        };
        return (draft, None);
    }

    // Sub-Verifier 1: Affine `Once`, Move/Borrow Checking & `CleanupPlan`
    let affine = verify_affine_and_cleanup(pt, unit, file, body, provider, oracle);

    // Sub-Verifier 2: Two-Graph Memory Effects, Reachability `&r T` & Contract Boundaries
    let mem = verify_memory_effects(
        pt,
        unit,
        file,
        caller_module,
        boundary,
        declared_pure,
        body,
        &affine,
        provider,
        oracle,
    );

    // Sub-Verifier 3: Flow / Check-Elision, Stack Bound, Text Provenance & LLVM Behavior
    let (mut draft, error) = verify_flow_and_certify_summary(
        pt,
        unit,
        file,
        boundary,
        safety_level,
        is_spec,
        declared_pure,
        sig,
        body,
        affine,
        mem,
        provider,
        oracle,
    );
    if body.ops.contains(&body_ir::RawOp::PENDING_MEMBER_CALL) {
        // The inferred footprint omits dispatch obligations. Even a private
        // caller can rely only on the declared interface until replay.
        let interface = CalleeContractView::from_interface_signature(pt.fcu, meta, sig, contract);
        draft.flags = interface.flags;
        draft.purity_tier = interface.purity_tier;
        draft.memory_effect = interface.memory_effect;
        draft.footprint = interface.footprint;
        draft.reachability = interface.reachability;
        draft.param_contracts = interface.param_contracts;
        draft.separated_pairs = interface.separated_pairs;
        draft.stack_bytes = interface.stack_bytes;
        draft.stack_bound_kind = interface.stack_bound_kind;
        draft.flow_elisions = Default::default();
        draft.callsite_behaviors.clear();
    }
    (draft, error)
}

/// Standard single-flight oracle used for acyclic & interface-boundary verification.
struct SingleFlightOracle<'a> {
    provider: &'a dyn VerifyBodyProvider,
    in_mutual_cycle: bool,
    caller_pkg: Option<fcu::PackageId>,
}

impl CalleeOracle for SingleFlightOracle<'_> {
    fn resolve_callee(
        &mut self,
        pt: &mut PerThread<'_>,
        caller_module: ModuleId,
        callee: DeclId,
    ) -> Result<CalleeContractView, DiagId> {
        let meta = self.provider.resolve_meta(pt.fcu, callee);
        // Issue 0120: never inline a generic/blanket trait impl's private body summary
        // (e.g. `memory(none)` / `NO_TRAP_OR_UNWIND` / `TERMINATES`) because a more specific
        // specialization may override it at monomorphization time. Keep `callee`'s own concrete
        // interface signature for parametric reachability (e.g. `OptionalOps.unwrap_or` on `?T`),
        // while reconciling behavioral flags/purity/memory_effect with the trait declaration!
        if let Some(interface_decl) =
            crate::provider::overridable_trait_impl_method_target(pt.fcu, callee, meta)
        {
            pt.record_dep(Dependee::DeclSig(callee));
            let sig = self.provider.resolve_decl_sig(pt, callee);
            let contract = self.provider.resolve_contract(pt, callee);
            let mut view =
                CalleeContractView::from_interface_signature(pt.fcu, meta, sig, contract);
            if interface_decl != callee {
                pt.record_dep(Dependee::DeclSig(interface_decl));
                let iface_meta = self.provider.resolve_meta(pt.fcu, interface_decl);
                let iface_sig = self.provider.resolve_decl_sig(pt, interface_decl);
                let iface_contract = self.provider.resolve_contract(pt, interface_decl);
                let iface_view = CalleeContractView::from_interface_signature(
                    pt.fcu,
                    iface_meta,
                    iface_sig,
                    iface_contract,
                );
                crate::provider::reconcile_overridable_trait_contract(&mut view, &iface_view);
            }
            return Ok(view);
        }
        let is_same_module_private = meta
            .is_some_and(|m| m.boundary == ContractBoundary::Private && m.module == caller_module);

        // Strict interface boundary isolation (`04-downstream-no-package.md` §2.3):
        // Public / CaseDef / TraitMethod / cross-module callees read ONLY declared `DeclSig` /
        // `ContractData` without inspecting or waiting on the callee's body! Using the interface
        // view identically for both in-session source packages and mounted `.flimg` packages also
        // guarantees 100% cold-vs-warm `IirUnit`/`CguCacheKey` determinism.
        if !is_same_module_private {
            pt.record_dep(Dependee::DeclSig(callee));
            let sig = self.provider.resolve_decl_sig(pt, callee);
            let contract = self.provider.resolve_contract(pt, callee);
            let mut view =
                CalleeContractView::from_interface_signature(pt.fcu, meta, sig, contract);
            // Issue 0086: never trust a same-package cyclic callee's declared `P5` `TERMINATES`
            // circularly across `pub` / cross-module boundaries.
            if view.flags.contains(VerifyFlags::TERMINATES)
                && meta.is_some_and(|m| self.caller_pkg.map_or(true, |p| p == m.pkg))
                && discover_same_pkg_mutual_cycle(pt, callee, self.provider)
            {
                view.flags = VerifyFlags(view.flags.0 & !VerifyFlags::TERMINATES);
                view.stack_bound_kind = StackBoundKind::Unbounded;
            }
            return Ok(view);
        }

        // Same-module private callee: demand its `FnVerificationSummary` via single-flight!
        let summary_id = ensure_fn_verify_or_diag(pt, VerifyKey::Decl(callee), self.provider)?;
        let Some(summary) = pt.fcu.summaries.get(summary_id) else {
            return Err(first_or_synth_diag(
                pt.fcu,
                pt.active_unit,
                "missing published summary for private callee",
            ));
        };
        Ok(CalleeContractView::from_published(pt.fcu, summary))
    }

    fn resolve_concrete_trait_impl_callee(
        &mut self,
        pt: &mut PerThread<'_>,
        _caller_module: fcu::ModuleId,
        callee: DeclId,
    ) -> Result<CalleeContractView, DiagId> {
        pt.record_dep(Dependee::DeclSig(callee));
        let meta = self.provider.resolve_meta(pt.fcu, callee);
        let sig = self.provider.resolve_decl_sig(pt, callee);
        let contract = self.provider.resolve_contract(pt, callee);
        let mut view =
            CalleeContractView::from_interface_signature(pt.fcu, meta, sig, contract);
        if view.flags.contains(VerifyFlags::TERMINATES)
            && meta.is_some_and(|m| self.caller_pkg.map_or(true, |p| p == m.pkg))
            && discover_same_pkg_mutual_cycle(pt, callee, self.provider)
        {
            view.flags = VerifyFlags(view.flags.0 & !VerifyFlags::TERMINATES);
            view.stack_bound_kind = StackBoundKind::Unbounded;
        }
        Ok(view)
    }

    fn resolve_drop_glue(
        &mut self,
        pt: &mut PerThread<'_>,
        ty: TermId,
    ) -> Result<CalleeContractView, DiagId> {
        let summary_id = ensure_fn_verify_or_diag(pt, VerifyKey::DropGlue(ty), self.provider)?;
        let Some(summary) = pt.fcu.summaries.get(summary_id) else {
            return Err(first_or_synth_diag(
                pt.fcu,
                pt.active_unit,
                "missing published summary for drop glue",
            ));
        };
        Ok(CalleeContractView::from_published(pt.fcu, summary))
    }

    fn suppress_diagnostics(&self) -> bool {
        false
    }

    fn is_in_cyclic_scc(&self) -> bool {
        self.in_mutual_cycle
    }
}

/// Streaming `BodyIr` drop hook (`04-downstream-no-package.md` §2.4):
/// in `check_mode = true`, immediately releases opaque `BodyIr` from `Fcu::body_store`,
/// reclaiming `BodyIrBudget` bytes so RSS stays bounded to O(`num_threads`).
fn maybe_drop_opaque_body(
    fcu: &Fcu,
    key: VerifyKey,
    body_arc: Arc<BodyIr>,
    provider: &dyn VerifyBodyProvider,
) {
    if !provider.options().check_mode {
        return;
    }
    let is_opaque = provider.is_opaque_body(fcu, key, &body_arc);
    drop(body_arc);
    if !is_opaque {
        return;
    }
    if let Some(handle) = provider.body_handle(fcu, key) {
        fcu.body_store.drop_body(handle);
        if let VerifyKey::Decl(decl) = key {
            fcu.decls.bodies.set(decl.0, BodyIrHandle::DROPPED);
        }
    }
}

fn first_or_synth_diag(fcu: &Fcu, unit: AnalUnit, fallback_msg: &str) -> DiagId {
    if let Some(d) = fcu
        .diags
        .sorted_diagnostics()
        .into_iter()
        .find(|d| d.unit == unit)
    {
        return d.id;
    }
    fcu.diags.emit(
        unit,
        FileId(0),
        SourceSpan::DUMMY,
        Severity::Error,
        Some(diag_code::BUDGET_EXCEEDED),
        fallback_msg,
    )
}
