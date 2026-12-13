//! Layer 2: `PerThread<'fcu>` (~64 bytes, 1 cache line) and uniform `drive_unit` /
//! `ensure_*` single-flight query execution engine (`02-fcu-and-concurrency.md` §2.3 & §4).

use std::ptr;

use crate::decl_table::{
    AliasDefData, AssociatedRecipeData, ConstValData, DeclAttrBits, DeclSigData, GeneratorData,
    ImplHeaderData, NominalHeaderData, NominalLayoutData, OpenDefData, StaticData, TraitHeaderData,
};
use crate::dep_graph::Dependee;
use crate::fcu::Fcu;
use crate::handles::{
    BodyIrHandle, BucketId, DeclId, FnSummaryId, ModuleId, OpenInstanceId, SymId, ThreadId,
    TypeHeadKey,
};
use crate::scheduler::MAX_STEAL_NESTING;
use crate::scratch::{BumpSlabLease, LocalDepSink, ThreadScratch, ThreadStats};
use crate::single_flight::{DecodedState, InFlightGuard, terminal_state_to_result};
use crate::summary::FnVerificationSummary;
use crate::unit::{AnalUnit, ElabError, ElabResult, VerifyKey};
use crate::wait_graph::{WaitDecision, WaitEdge, canonicalize_intra_thread_cycle};

/// Provider trait implemented by downstream compilation stages (`elaboration`, `program_verification`,
/// `comptime_vm`, tests) to compute an `AnalUnit` when claimed by single-flight execution.
///
/// Returning `Ok(handle)` publishes `UnitSlot::Done { handle }`. Returning `Err(e)` transitions the
/// slot to `Failed(diag)` / `TransitiveFail` accordingly.
pub trait UnitExecutor: Sync {
    fn execute_unit(&self, pt: &mut PerThread<'_>, unit: AnalUnit) -> ElabResult<u32>;

    fn elaborate_specialized_comptime_body(
        &self,
        _pt: &mut PerThread<'_>,
        _decl: DeclId,
        _type_args: &[crate::TermId],
    ) -> ElabResult<Option<std::sync::Arc<body_ir::BodyIr>>> {
        Ok(None)
    }

    /// Normalize a semantic term (e.g. deferred `FieldType` projections, associated comptime
    /// calls, or `DeferredErrorResult`) after clause substitution.
    fn normalize_term(&self, _pt: &mut PerThread<'_>, term: crate::TermId) -> crate::TermId {
        term
    }
}

impl<F> UnitExecutor for F
where
    F: Fn(&mut PerThread<'_>, AnalUnit) -> ElabResult<u32> + Sync,
{
    #[inline]
    fn execute_unit(&self, pt: &mut PerThread<'_>, unit: AnalUnit) -> ElabResult<u32> {
        (self)(pt, unit)
    }
}

/// Tiny thread-affine execution handle passed down the elaboration/verification call stack.
///
/// Exact size: **64 bytes** (1 CPU cache line). Zero cloning of global `Fcu` tables.
#[repr(C)]
pub struct PerThread<'fcu> {
    /// Immutable shared reference to the Flurry Compilation Unit (8 bytes).
    pub fcu: &'fcu Fcu,
    /// Dense worker thread index `0..N-1` (2 bytes).
    pub tid: ThreadId,
    /// Current cooperative work-stealing nesting depth (2 bytes, capped at `MAX_STEAL_NESTING = 8`).
    pub steal_depth: u16,
    /// Reserved alignment padding / debug flags (4 bytes).
    pub flags: u32,
    /// Currently executing `AnalUnit` on this thread (8 bytes).
    pub active_unit: AnalUnit,
    /// Active dependency collector pointer for `active_unit` (8 bytes, null outside unit elab).
    pub dep_sink: *mut LocalDepSink,
    /// Pointer to this thread's cache-line-aligned reusable scratch slabs (8 bytes).
    pub scratch: &'fcu ThreadScratch,
    /// Per-thread cumulative telemetry counters (24 bytes).
    pub stats: ThreadStats,
}

impl<'fcu> PerThread<'fcu> {
    /// Create a `PerThread` handle bound to worker `tid` on `fcu`.
    ///
    /// # Safety contract (logical)
    /// At most one `PerThread` may exist concurrently for any given `tid` on the same `fcu`.
    #[inline]
    pub fn new(fcu: &'fcu Fcu, tid: ThreadId) -> Self {
        let scratch = fcu.thread_scratch(tid);
        Self {
            fcu,
            tid,
            steal_depth: 0,
            flags: 0,
            active_unit: AnalUnit::NONE,
            dep_sink: ptr::null_mut(),
            scratch,
            stats: ThreadStats::default(),
        }
    }

    /// Lease a reusable `BumpArena` from this thread's scratch pool (reset to 0 on drop).
    #[inline]
    pub fn lease_bump(&mut self) -> BumpSlabLease<'fcu> {
        // SAFETY: `PerThread` has exclusive thread-affine access to `self.scratch`.
        unsafe { self.scratch.lease_bump() }
    }

    /// Record a fine-grained `Dependee` edge on the currently active `AnalUnit` (if any).
    #[inline(always)]
    pub fn record_dep(&mut self, dependee: Dependee) {
        if self.fcu.deps.track_edges() && !self.dep_sink.is_null() {
            // SAFETY: `self.dep_sink` points to a live stack-local `LocalDepSink` owned by `drive_unit`.
            unsafe {
                (*self.dep_sink).record(dependee);
            }
        }
    }

    /// Drive single-flight execution of `unit` with automatic cycle detection, cooperative
    /// work-stealing, unwind-safe poisoning, and `DepGraph` edge flushing.
    pub fn drive_unit<E: UnitExecutor>(&mut self, unit: AnalUnit, exec: &E) -> ElabResult<u32> {
        // SAFETY: `PerThread` has exclusive thread-affine access to `self.scratch`.
        let slot_idx = unsafe { self.scratch.get_or_alloc_unit_slot(&self.fcu.units, unit) };
        let slot = self.fcu.units.slot(slot_idx);

        loop {
            // 1. Lock-free fast path (1 Acquire load on UnitSlot::state).
            match slot.load_decoded() {
                DecodedState::Done { handle, .. } => {
                    self.stats.units_hit_fast += 1;
                    return Ok(handle);
                }
                DecodedState::Failed { diag } => {
                    self.stats.units_hit_fast += 1;
                    return Err(ElabError::Failed(diag));
                }
                DecodedState::TransitiveFail => {
                    self.stats.units_hit_fast += 1;
                    return Err(ElabError::TransitiveFail);
                }
                DecodedState::Poisoned => {
                    return Err(ElabError::Poisoned);
                }
                DecodedState::Unstarted => {
                    // 2. Attempt atomic single-flight claim.
                    let generation = self.fcu.units.next_generation();
                    match slot.try_claim(self.tid, generation) {
                        Ok(_) => {
                            return self.execute_claimed_unit(unit, slot_idx, exec);
                        }
                        Err(_) => continue,
                    }
                }
                DecodedState::InProgress {
                    owner_tid,
                    generation,
                    ..
                } => {
                    // 3a. O(1) zero-lock intra-thread cycle check.
                    if owner_tid == self.tid {
                        let cycle = {
                            // SAFETY: Thread-affine access to `self.scratch`.
                            let stack = unsafe { self.scratch.active_stack() };
                            canonicalize_intra_thread_cycle(stack, unit)
                        };
                        let u_min = cycle[0];
                        let _diag = self.fcu.diags.record_cycle_once(u_min, &cycle);
                        return Err(ElabError::Cycle(cycle));
                    }

                    // 3b. Cross-thread WaitGraph cycle check (slow path only).
                    let edge = WaitEdge {
                        target_owner: owner_tid,
                        target_unit: unit,
                        target_slot: slot_idx,
                        target_gen: generation,
                        requester_unit: self.active_unit,
                    };
                    let units = &self.fcu.units;
                    let is_edge_live = |e: WaitEdge| {
                        matches!(
                            units.slot(e.target_slot).load_decoded(),
                            DecodedState::InProgress {
                                owner_tid: cur_owner,
                                generation: cur_gen,
                                ..
                            } if cur_owner == e.target_owner && cur_gen == e.target_gen
                        )
                    };
                    let decision = {
                        let mut wg = self.fcu.wait_graph.lock();
                        // Re-verify slot is STILL owned by `owner_tid` with same `generation`
                        // under lock to avoid stale races.
                        match slot.load_decoded() {
                            DecodedState::InProgress {
                                owner_tid: cur_owner,
                                generation: cur_gen,
                                ..
                            } if cur_owner == owner_tid && cur_gen == generation => {
                                // SAFETY: Thread-affine access to `self.scratch`.
                                let stack = unsafe { self.scratch.active_stack() };
                                wg.register_or_detect_cycle(self.tid, stack, edge, is_edge_live)
                            }
                            _ => {
                                drop(wg);
                                continue;
                            }
                        }
                    };

                    match decision {
                        WaitDecision::Cycle(cycle) => {
                            let u_min = cycle[0];
                            let _diag = self.fcu.diags.record_cycle_once(u_min, &cycle);
                            return Err(ElabError::Cycle(cycle));
                        }
                        WaitDecision::Registered => {
                            // 4. Cooperative work-stealing + intrusive parking wait loop.
                            let wait_res =
                                self.wait_for_in_progress(slot_idx, generation, edge, exec);
                            // Always clear our wait edge before returning or retrying.
                            self.fcu.wait_graph.lock().clear_wait(self.tid);
                            match wait_res {
                                Ok(terminal) => {
                                    if let Some(res) = terminal_state_to_result(terminal) {
                                        return res;
                                    }
                                    continue;
                                }
                                Err(cycle_err) => return Err(cycle_err),
                            }
                        }
                    }
                }
            }
        }
    }

    fn execute_claimed_unit<E: UnitExecutor>(
        &mut self,
        unit: AnalUnit,
        slot_idx: crate::handles::UnitSlotIdx,
        exec: &E,
    ) -> ElabResult<u32> {
        let slot = self.fcu.units.slot(slot_idx);
        let guard = InFlightGuard::new(slot);

        // Guard against pathological declaration evaluation chains (e.g. 10,000-deep `const`
        // reference chains) overflowing the native Rust call stack.
        const MAX_ACTIVE_UNIT_DEPTH: usize = 256;
        let current_depth = unsafe { self.scratch.active_stack().len() };
        if current_depth >= MAX_ACTIVE_UNIT_DEPTH {
            let file = self
                .fcu
                .decls
                .meta(crate::handles::DeclId(unit.id))
                .map_or(crate::handles::FileId(0), |m| m.file);
            let diag = self.fcu.diags.emit(
                unit,
                file,
                crate::handles::SourceSpan::DUMMY,
                crate::diagnostics::Severity::Error,
                Some(2291),
                format!(
                    "declaration evaluation recursion depth exceeded limit ({MAX_ACTIVE_UNIT_DEPTH})"
                ),
            );
            guard.commit_failed(diag);
            return Err(ElabError::Failed(diag));
        }

        // Save outer active unit & dep sink for nested calls.
        let prev_unit = self.active_unit;
        let prev_sink = self.dep_sink;

        // SAFETY: Thread-affine access to `self.scratch`.
        let mut local_sink = unsafe { self.scratch.take_dep_sink() };
        unsafe { self.scratch.push_active(unit) };

        self.active_unit = unit;
        self.dep_sink = &mut local_sink as *mut LocalDepSink;
        self.fcu.deps.mark_computing(slot_idx);

        // Ensure stack & pointers are ALWAYS restored even if `exec.execute_unit` panics!
        struct ActiveScopeRestore<'a, 'fcu> {
            pt: *mut PerThread<'fcu>,
            prev_unit: AnalUnit,
            prev_sink: *mut LocalDepSink,
            _marker: std::marker::PhantomData<&'a mut PerThread<'fcu>>,
        }
        impl Drop for ActiveScopeRestore<'_, '_> {
            fn drop(&mut self) {
                // SAFETY: Valid during the lifetime of `execute_claimed_unit`.
                unsafe {
                    let pt = &mut *self.pt;
                    pt.scratch.pop_active();
                    pt.active_unit = self.prev_unit;
                    pt.dep_sink = self.prev_sink;
                }
            }
        }

        let result = {
            let _restore = ActiveScopeRestore {
                pt: self as *mut Self,
                prev_unit,
                prev_sink,
                _marker: std::marker::PhantomData,
            };
            exec.execute_unit(self, unit)
        };

        self.stats.units_executed += 1;

        // Flush observed dependencies to DepGraph in a single batch lock (if tracking enabled).
        if self.fcu.deps.track_edges() {
            self.fcu.deps.set_unit_deps(slot_idx, &local_sink);
        }
        // SAFETY: Thread-affine access to `self.scratch`.
        unsafe { self.scratch.return_dep_sink(local_sink) };

        match result {
            Ok(handle) => {
                self.fcu.deps.mark_verified(slot_idx);
                let epoch = self.fcu.units.current_epoch();
                guard.commit_done(epoch, handle);
                Ok(handle)
            }
            Err(ElabError::Failed(diag)) => {
                guard.commit_failed(diag);
                Err(ElabError::Failed(diag))
            }
            Err(ElabError::Cycle(cycle)) => {
                let diag = self.fcu.diags.record_cycle_once(cycle[0], &cycle);
                guard.commit_failed(diag);
                Err(ElabError::Cycle(cycle))
            }
            Err(ElabError::TransitiveFail) => {
                guard.commit_transitive_fail();
                Err(ElabError::TransitiveFail)
            }
            Err(ElabError::Poisoned) => {
                drop(guard);
                Err(ElabError::Poisoned)
            }
            Err(ElabError::MissingData(u)) => {
                guard.commit_transitive_fail();
                Err(ElabError::MissingData(u))
            }
        }
    }

    fn wait_for_in_progress<E: UnitExecutor>(
        &mut self,
        slot_idx: crate::handles::UnitSlotIdx,
        expected_gen: u64,
        saved_edge: WaitEdge,
        exec: &E,
    ) -> ElabResult<DecodedState> {
        let slot = self.fcu.units.slot(slot_idx);

        loop {
            let cur = slot.load_decoded();
            match cur {
                DecodedState::InProgress { generation, .. } if generation == expected_gen => {}
                other => return Ok(other),
            }

            // Try cooperative work-stealing ONLY when our active stack holds no unit that a
            // stolen unit could transitively depend on (otherwise stealing onto this thread's
            // call stack can invert a valid DAG edge into a false intra-thread cycle!).
            let can_steal_safely = {
                // SAFETY: Thread-affine access to `self.scratch`.
                let stack = unsafe { self.scratch.active_stack() };
                stack
                    .iter()
                    .all(|u| u.kind == crate::unit::AnalUnitKind::CodegenUnit)
            };
            if can_steal_safely && self.steal_depth < MAX_STEAL_NESTING {
                if let Some(stolen_unit) = self.fcu.scheduler.steal_ready_root(self.tid) {
                    // Clear wait edge while executing independent stolen root work.
                    self.fcu.wait_graph.lock().clear_wait(self.tid);
                    self.steal_depth += 1;
                    self.stats.steals += 1;
                    let _ = self.drive_unit(stolen_unit, exec);
                    self.steal_depth -= 1;

                    // Re-check if target finished while we ran stolen work!
                    let after = slot.load_decoded();
                    match after {
                        DecodedState::InProgress { generation, .. }
                            if generation == expected_gen => {}
                        other => return Ok(other),
                    }

                    // Re-install our wait edge and re-validate against WaitGraph.
                    let units = &self.fcu.units;
                    let is_edge_live = |e: WaitEdge| {
                        matches!(
                            units.slot(e.target_slot).load_decoded(),
                            DecodedState::InProgress {
                                owner_tid: cur_owner,
                                generation: cur_gen,
                                ..
                            } if cur_owner == e.target_owner && cur_gen == e.target_gen
                        )
                    };
                    let redecision = {
                        let mut wg = self.fcu.wait_graph.lock();
                        match slot.load_decoded() {
                            DecodedState::InProgress {
                                owner_tid: cur_owner,
                                generation: cur_gen,
                                ..
                            } if cur_owner == saved_edge.target_owner
                                && cur_gen == expected_gen =>
                            {
                                // SAFETY: Thread-affine access to `self.scratch`.
                                let stack = unsafe { self.scratch.active_stack() };
                                wg.register_or_detect_cycle(
                                    self.tid,
                                    stack,
                                    saved_edge,
                                    is_edge_live,
                                )
                            }
                            other => return Ok(other),
                        }
                    };
                    if let WaitDecision::Cycle(cycle) = redecision {
                        let _diag = self.fcu.diags.record_cycle_once(cycle[0], &cycle);
                        return Err(ElabError::Cycle(cycle));
                    }
                    continue;
                }
            }

            // No stealable work (or steal_depth cap reached): park on slot's WaitNode.
            self.stats.parks += 1;
            let woke_state = slot.park_until_done(expected_gen);
            return Ok(woke_state);
        }
    }

    // ── Uniform `ensure_*` Cross-Unit Semantic Query API ────────────────────

    pub fn ensure_decl_sig<E: UnitExecutor>(
        &mut self,
        decl: DeclId,
        exec: &E,
    ) -> ElabResult<&'fcu DeclSigData> {
        self.record_dep(Dependee::DeclSig(decl));
        let unit = AnalUnit::decl_sig(decl);
        self.drive_unit(unit, exec)?;
        self.fcu
            .decls
            .sigs
            .get(decl.0)
            .ok_or(ElabError::MissingData(unit))
    }

    pub fn ensure_decl_attrs<E: UnitExecutor>(
        &mut self,
        decl: DeclId,
        exec: &E,
    ) -> ElabResult<DeclAttrBits> {
        let sig = self.ensure_decl_sig(decl, exec)?;
        Ok(sig.attrs)
    }

    pub fn ensure_nominal_header<E: UnitExecutor>(
        &mut self,
        decl: DeclId,
        exec: &E,
    ) -> ElabResult<&'fcu NominalHeaderData> {
        self.record_dep(Dependee::NominalHeader(decl));
        let unit = AnalUnit::nominal_header(decl);
        self.drive_unit(unit, exec)?;
        self.fcu
            .decls
            .nominals
            .get(decl.0)
            .ok_or(ElabError::MissingData(unit))
    }

    pub fn ensure_nominal_layout<E: UnitExecutor>(
        &mut self,
        decl: DeclId,
        exec: &E,
    ) -> ElabResult<&'fcu NominalLayoutData> {
        self.record_dep(Dependee::NominalLayout(decl));
        let unit = AnalUnit::nominal_layout(decl);
        self.drive_unit(unit, exec)?;
        self.fcu
            .decls
            .layouts
            .get(decl.0)
            .ok_or(ElabError::MissingData(unit))
    }

    pub fn ensure_const_val<E: UnitExecutor>(
        &mut self,
        decl: DeclId,
        exec: &E,
    ) -> ElabResult<ConstValData> {
        self.record_dep(Dependee::ConstVal(decl));
        let unit = AnalUnit::const_val(decl);
        self.drive_unit(unit, exec)?;
        self.fcu
            .decls
            .consts
            .get(decl.0)
            .copied()
            .ok_or(ElabError::MissingData(unit))
    }

    pub fn ensure_static_decl<E: UnitExecutor>(
        &mut self,
        decl: DeclId,
        exec: &E,
    ) -> ElabResult<&'fcu StaticData> {
        self.record_dep(Dependee::StaticDecl(decl));
        let unit = AnalUnit::static_decl(decl);
        self.drive_unit(unit, exec)?;
        self.fcu
            .decls
            .statics
            .get(decl.0)
            .ok_or(ElabError::MissingData(unit))
    }

    pub fn ensure_trait_header<E: UnitExecutor>(
        &mut self,
        decl: DeclId,
        exec: &E,
    ) -> ElabResult<&'fcu TraitHeaderData> {
        self.record_dep(Dependee::TraitHeader(decl));
        let unit = AnalUnit::trait_header(decl);
        self.drive_unit(unit, exec)?;
        self.fcu
            .decls
            .traits
            .get(decl.0)
            .ok_or(ElabError::MissingData(unit))
    }

    pub fn ensure_trait_assoc<E: UnitExecutor>(
        &mut self,
        decl: DeclId,
        exec: &E,
    ) -> ElabResult<&'fcu AssociatedRecipeData> {
        self.record_dep(Dependee::TraitAssoc(decl));
        let unit = AnalUnit::trait_assoc(decl);
        self.drive_unit(unit, exec)?;
        self.fcu
            .decls
            .assoc_recipes
            .get(decl.0)
            .ok_or(ElabError::MissingData(unit))
    }

    pub fn ensure_impl_header<E: UnitExecutor>(
        &mut self,
        decl: DeclId,
        exec: &E,
    ) -> ElabResult<&'fcu ImplHeaderData> {
        let unit = AnalUnit::impl_header(decl);
        self.drive_unit(unit, exec)?;
        self.fcu
            .decls
            .impls
            .get(decl.0)
            .ok_or(ElabError::MissingData(unit))
    }

    pub fn ensure_impl_bucket<E: UnitExecutor>(
        &mut self,
        trait_id: DeclId,
        head: TypeHeadKey,
        exec: &E,
    ) -> ElabResult<Vec<DeclId>> {
        self.record_dep(Dependee::ImplSet { trait_id, head });
        self.record_dep(Dependee::BlanketImplSet(trait_id));
        let bucket_id: BucketId = self.fcu.impl_index.get_or_alloc_bucket_id(trait_id, head);
        let unit = AnalUnit::impl_bucket(bucket_id);
        self.drive_unit(unit, exec)?;
        Ok(self.fcu.impl_index.lookup_bucket(trait_id, head))
    }

    pub fn ensure_alias_def<E: UnitExecutor>(
        &mut self,
        decl: DeclId,
        exec: &E,
    ) -> ElabResult<&'fcu AliasDefData> {
        self.record_dep(Dependee::AliasDef(decl));
        let unit = AnalUnit::alias_def(decl);
        self.drive_unit(unit, exec)?;
        self.fcu
            .decls
            .aliases
            .get(decl.0)
            .ok_or(ElabError::MissingData(unit))
    }

    pub fn ensure_open_def<E: UnitExecutor>(
        &mut self,
        decl: DeclId,
        exec: &E,
    ) -> ElabResult<&'fcu OpenDefData> {
        self.record_dep(Dependee::OpenCandidates(decl));
        let unit = AnalUnit::open_def(decl);
        self.drive_unit(unit, exec)?;
        self.fcu
            .decls
            .open_defs
            .get(decl.0)
            .ok_or(ElabError::MissingData(unit))
    }

    pub fn ensure_fn_body<E: UnitExecutor>(
        &mut self,
        decl: DeclId,
        exec: &E,
    ) -> ElabResult<BodyIrHandle> {
        self.record_dep(Dependee::SrcBodyHash(decl));
        let unit = AnalUnit::fn_body(decl);
        let handle = self.drive_unit(unit, exec)?;
        Ok(BodyIrHandle(handle))
    }

    pub fn ensure_comptime_body<E: UnitExecutor>(
        &mut self,
        decl: DeclId,
        exec: &E,
    ) -> ElabResult<BodyIrHandle> {
        self.ensure_fn_body(decl, exec)
    }

    pub fn ensure_open_instance<E: UnitExecutor>(
        &mut self,
        id: OpenInstanceId,
        exec: &E,
    ) -> ElabResult<BodyIrHandle> {
        let unit = AnalUnit::open_instance(id);
        let handle = self.drive_unit(unit, exec)?;
        Ok(BodyIrHandle(handle))
    }

    pub fn ensure_fn_verify<E: UnitExecutor>(
        &mut self,
        key: VerifyKey,
        exec: &E,
    ) -> ElabResult<&'fcu FnVerificationSummary> {
        if let VerifyKey::Decl(decl) = key {
            self.record_dep(Dependee::FnSummary(decl));
        }
        let unit = AnalUnit::fn_verify(key);
        let raw_id = self.drive_unit(unit, exec)?;
        self.fcu
            .summaries
            .get(FnSummaryId(raw_id))
            .ok_or(ElabError::MissingData(unit))
    }

    pub fn ensure_code_generator<E: UnitExecutor>(
        &mut self,
        decl: DeclId,
        exec: &E,
    ) -> ElabResult<&'fcu GeneratorData> {
        let unit = AnalUnit::code_generator(decl);
        self.drive_unit(unit, exec)?;
        self.fcu
            .decls
            .generators
            .get(decl.0)
            .ok_or(ElabError::MissingData(unit))
    }

    pub fn ensure_pattern_generator<E: UnitExecutor>(
        &mut self,
        decl: DeclId,
        exec: &E,
    ) -> ElabResult<&'fcu GeneratorData> {
        let unit = AnalUnit::pattern_generator(decl);
        self.drive_unit(unit, exec)?;
        self.fcu
            .decls
            .generators
            .get(decl.0)
            .ok_or(ElabError::MissingData(unit))
    }

    pub fn ensure_data_consumer<E: UnitExecutor>(
        &mut self,
        decl: DeclId,
        exec: &E,
    ) -> ElabResult<&'fcu GeneratorData> {
        let unit = AnalUnit::data_consumer(decl);
        self.drive_unit(unit, exec)?;
        self.fcu
            .decls
            .generators
            .get(decl.0)
            .ok_or(ElabError::MissingData(unit))
    }

    pub fn ensure_module_export<E: UnitExecutor>(
        &mut self,
        module: ModuleId,
        name: SymId,
        exec: &E,
    ) -> ElabResult<Option<DeclId>> {
        self.record_dep(Dependee::ModuleExport { module, name });
        let unit = AnalUnit::module_exports(module);
        self.drive_unit(unit, exec)?;
        Ok(self.fcu.modules.lookup_export(module, name))
    }
}

const _: () = {
    assert!(std::mem::size_of::<PerThread<'static>>() == 64);
};
