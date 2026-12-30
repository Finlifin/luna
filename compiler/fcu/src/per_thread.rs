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
    BodyIrHandle, BucketId, DeclId, FnSummaryId, ModuleId, OpenInstanceId, SymId, TermId, ThreadId,
    TypeHeadKey,
};
use crate::scheduler::MAX_STEAL_NESTING;
use crate::scratch::{BumpSlabLease, LocalDepSink, ThreadScratch, ThreadStats};
use crate::single_flight::{DecodedState, InFlightGuard, terminal_state_to_result};
use crate::summary::FnVerificationSummary;
use crate::unit::{AnalUnit, ElabError, ElabResult, VerifyKey};
use crate::wait_graph::{WaitDecision, WaitEdge, canonicalize_intra_thread_cycle};

/// An evaluated argument of a nominal type constructor. The slot is assigned
/// during elaboration, before values are available to instantiate the signature.
#[derive(Clone, Copy, Debug)]
pub struct NominalInput {
    pub slot: u32,
    pub value: TermId,
    pub domain: TermId,
}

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

    /// Complete omitted arguments and check formation after invocation has
    /// supplied the actual inputs. Only an elaborator can discharge the bounds.
    fn form_nominal_type(
        &self,
        _pt: &mut PerThread<'_>,
        _decl: DeclId,
        _inputs: &[NominalInput],
    ) -> Result<TermId, String> {
        Err("nominal type formation requires an elaborator".into())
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

#[derive(Clone, Copy)]
enum DriveMode {
    Wait,
    WaitAllowCycle,
    DeferBusyRoot,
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
        self.drive_unit_inner(unit, exec, DriveMode::Wait)
            .expect("blocking queries never defer")
    }

    /// Drive a root unless another worker already owns it. A deferred root
    /// must be retried with `drive_unit` before completing the wave. Nested
    /// dependencies still wait, including when called through this entry.
    pub fn try_drive_root<E: UnitExecutor>(
        &mut self,
        unit: AnalUnit,
        exec: &E,
    ) -> Option<ElabResult<u32>> {
        self.drive_unit_inner(unit, exec, DriveMode::DeferBusyRoot)
    }

    fn drive_unit_inner<E: UnitExecutor>(
        &mut self,
        unit: AnalUnit,
        exec: &E,
        mode: DriveMode,
    ) -> Option<ElabResult<u32>> {
        let record_cycle_diag = !matches!(mode, DriveMode::WaitAllowCycle);
        // SAFETY: `PerThread` has exclusive thread-affine access to `self.scratch`.
        let slot_idx = unsafe { self.scratch.get_or_alloc_unit_slot(&self.fcu.units, unit) };
        let slot = self.fcu.units.slot(slot_idx);

        loop {
            // 1. Lock-free fast path (1 Acquire load on UnitSlot::state).
            match slot.load_decoded() {
                DecodedState::Done { handle, .. } => {
                    self.stats.units_hit_fast += 1;
                    return Some(Ok(handle));
                }
                DecodedState::Failed { diag } => {
                    self.stats.units_hit_fast += 1;
                    return Some(Err(ElabError::Failed(diag)));
                }
                DecodedState::TransitiveFail => {
                    self.stats.units_hit_fast += 1;
                    return Some(Err(ElabError::TransitiveFail));
                }
                DecodedState::Poisoned => {
                    return Some(Err(ElabError::Poisoned));
                }
                DecodedState::Unstarted => {
                    // 2. Attempt atomic single-flight claim.
                    let generation = self.fcu.units.next_generation();
                    match slot.try_claim(self.tid, generation) {
                        Ok(_) => {
                            return Some(self.execute_claimed_unit(unit, slot_idx, exec));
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
                        if record_cycle_diag {
                            let _diag = self.fcu.diags.record_cycle_once(u_min, &cycle);
                        }
                        return Some(Err(ElabError::Cycle(cycle)));
                    }

                    // Only a contended root can defer. Check after the claim
                    // loop so a lost CAS follows the same path, and before
                    // registering an edge for a worker that will keep running.
                    if matches!(mode, DriveMode::DeferBusyRoot)
                        && self.active_unit.is_none()
                        && self.dep_sink.is_null()
                    {
                        // SAFETY: Thread-affine access to this worker's scratch.
                        if unsafe { self.scratch.active_stack() }.is_empty() {
                            return None;
                        }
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
                            if record_cycle_diag {
                                let _diag = self.fcu.diags.record_cycle_once(u_min, &cycle);
                            }
                            return Some(Err(ElabError::Cycle(cycle)));
                        }
                        WaitDecision::Registered => {
                            // 4. Cooperative work-stealing + intrusive parking wait loop.
                            let wait_res = self.wait_for_in_progress(
                                slot_idx,
                                generation,
                                edge,
                                exec,
                                record_cycle_diag,
                            );
                            // Always clear our wait edge before returning or retrying.
                            self.fcu.wait_graph.lock().clear_wait(self.tid);
                            match wait_res {
                                Ok(terminal) => {
                                    if let Some(res) = terminal_state_to_result(terminal) {
                                        return Some(res);
                                    }
                                    continue;
                                }
                                Err(cycle_err) => return Some(Err(cycle_err)),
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

        // Keep a wide red zone before invoking `exec.execute_unit` (especially in unoptimized
        // debug builds where a single elaboration/verification frame can exceed 256 KiB) and
        // grow onto a heap-backed stack segment on demand so arbitrarily deep acyclic
        // dependency chains never overflow the OS stack and never reject valid programs
        // depending on worker count or declaration order; true cycles remain caught by the
        // O(1) intra-thread check and cross-thread WaitGraph.
        const UNIT_STACK_RED_ZONE: usize = if cfg!(debug_assertions) {
            4 * 1024 * 1024
        } else {
            1024 * 1024
        };
        const UNIT_STACK_GROW_SIZE: usize = if cfg!(debug_assertions) {
            16 * 1024 * 1024
        } else {
            4 * 1024 * 1024
        };

        let result = {
            let _restore = ActiveScopeRestore {
                pt: self as *mut Self,
                prev_unit,
                prev_sink,
                _marker: std::marker::PhantomData,
            };
            stacker::maybe_grow(UNIT_STACK_RED_ZONE, UNIT_STACK_GROW_SIZE, || {
                exec.execute_unit(self, unit)
            })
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
        record_cycle_diag: bool,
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
                        if record_cycle_diag {
                            let _diag = self.fcu.diags.record_cycle_once(cycle[0], &cycle);
                        }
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
        // Reflection on a nominal, module or trait must never manufacture a
        // function signature, nor demand a body before its attributes are ready.
        self.record_dep(Dependee::SrcHeaderHash(decl));
        self.record_dep(Dependee::DeclAttributes(decl));
        if self.fcu.decls.attribute_targets.get(decl.0).is_some() {
            self.drive_unit(AnalUnit::decl_attributes(decl), exec)?;
        }
        if let Some(attrs) = self.fcu.decls.attributes.get(decl.0) {
            return Ok(attrs.2);
        }
        if self.fcu.decls.meta(decl).is_none() {
            return Err(ElabError::MissingData(AnalUnit::decl_attributes(decl)));
        }
        Ok(self
            .fcu
            .decls
            .sigs
            .get(decl.0)
            .map_or(DeclAttrBits::empty(), |sig| sig.attrs))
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

    /// Ensure all `ImplHeader`s relevant to resolving `ty :- trait_id` (including bucket impls,
    /// blanket impls, and recursively any `where` constraint traits referenced in their `clauses`)
    /// are published in `self.fcu.decls.impls`.
    pub fn ensure_trait_impl_headers_for_term<E: UnitExecutor>(
        &mut self,
        trait_id: DeclId,
        ty: TermId,
        exec: &E,
    ) {
        if let Some(deps) = self.fcu.lookup_ensured_trait(trait_id, ty) {
            if !self.dep_sink.is_null() {
                for dep in deps {
                    self.record_dep(dep);
                }
            }
            return;
        }
        let epoch = self.fcu.trait_resolution_epoch();
        let prev_sink = self.dep_sink;
        let mut local_sink = LocalDepSink::new();
        self.dep_sink = &mut local_sink;
        let mut visited = smallvec::SmallVec::<[(DeclId, TermId); 16]>::new();
        self.ensure_trait_impl_headers_rec(trait_id, ty, exec, 0, &mut visited);
        self.dep_sink = prev_sink;
        let deps: smallvec::SmallVec<[Dependee; 4]> = local_sink.iter().collect();
        if !prev_sink.is_null() {
            for &dep in &deps {
                self.record_dep(dep);
            }
        }
        self.fcu.record_ensured_trait(epoch, trait_id, ty, deps);
    }

    /// Ensure `ImplHeader`s and concrete `COMPTIME_PRED` evaluations for `Copy`, `Linear`,
    /// `Drop`, and `OptionCase` (and their `where` constraint traits) are published for every
    /// nominal type occurring inside `ty`.
    pub fn ensure_protocol_impl_headers_for_term<E: UnitExecutor>(&mut self, ty: TermId, exec: &E) {
        if let Some(deps) = self.fcu.lookup_ensured_protocol(ty) {
            if !self.dep_sink.is_null() {
                for dep in deps {
                    self.record_dep(dep);
                }
            }
            return;
        }
        let epoch = self.fcu.type_props_epoch();
        let prev_sink = self.dep_sink;
        let mut local_sink = LocalDepSink::new();
        self.dep_sink = &mut local_sink;
        let mut visited_terms = smallvec::SmallVec::<[TermId; 16]>::new();
        let mut visited_pairs = smallvec::SmallVec::<[(DeclId, TermId); 16]>::new();
        self.ensure_protocol_impl_headers_rec(ty, exec, 0, &mut visited_terms, &mut visited_pairs);
        self.dep_sink = prev_sink;
        let deps: smallvec::SmallVec<[Dependee; 4]> = local_sink.iter().collect();
        if !prev_sink.is_null() {
            for &dep in &deps {
                self.record_dep(dep);
            }
        }
        self.fcu.record_ensured_protocol(epoch, ty, deps);
    }

    fn ensure_protocol_impl_headers_rec<E: UnitExecutor>(
        &mut self,
        ty: TermId,
        exec: &E,
        depth: usize,
        visited_terms: &mut smallvec::SmallVec<[TermId; 16]>,
        visited_pairs: &mut smallvec::SmallVec<[(DeclId, TermId); 16]>,
    ) {
        if depth > 12 || visited_terms.contains(&ty) {
            return;
        }
        visited_terms.push(ty);
        let proto_traits = [
            self.fcu.protocols.copy_trait,
            self.fcu.protocols.linear_trait,
            self.fcu.protocols.drop_trait,
            self.fcu.protocols.option_case_trait,
        ];
        match self.fcu.pool.view(ty) {
            semantic_pool::TermData::Nominal { decl, args } => {
                for tr in proto_traits.into_iter().flatten() {
                    self.ensure_trait_impl_headers_rec(tr, ty, exec, 0, visited_pairs);
                }
                let args_vec: smallvec::SmallVec<[TermId; 4]> = args.into_iter().collect();
                for &a in &args_vec {
                    self.ensure_protocol_impl_headers_rec(
                        a,
                        exec,
                        depth + 1,
                        visited_terms,
                        visited_pairs,
                    );
                }
                // Also inspect instantiated field types of already-published struct/newtype
                // headers so structural checks (e.g. `Wrapper { v: Simd<u8, 16> }`) have
                // their nested protocol impl headers & comptime predicates cached too.
                if let Some(nhdr) = self.fcu.decls.nominals.get(decl.0).copied()
                    && !nhdr.fields.is_empty()
                {
                    let field_tys: smallvec::SmallVec<[TermId; 8]> = self
                        .fcu
                        .pool
                        .extra_slice(nhdr.fields)
                        .chunks_exact(2)
                        .map(|w| TermId(w[1]))
                        .collect();
                    for fty in field_tys {
                        let inst_fty = if args_vec.is_empty() {
                            fty
                        } else {
                            semantic_pool::subst_term(&self.fcu.pool, self.tid, fty, 0, &args_vec)
                        };
                        self.ensure_protocol_impl_headers_rec(
                            inst_fty,
                            exec,
                            depth + 1,
                            visited_terms,
                            visited_pairs,
                        );
                    }
                }
            }
            semantic_pool::TermData::Optional(inner)
            | semantic_pool::TermData::Pointer(inner)
            | semantic_pool::TermData::Lift(inner)
            | semantic_pool::TermData::Computation { result: inner, .. } => {
                self.ensure_protocol_impl_headers_rec(
                    inner,
                    exec,
                    depth + 1,
                    visited_terms,
                    visited_pairs,
                );
            }
            semantic_pool::TermData::Tuple(es) => {
                let ev: smallvec::SmallVec<[TermId; 4]> = es.into_iter().collect();
                for e in ev {
                    self.ensure_protocol_impl_headers_rec(
                        e,
                        exec,
                        depth + 1,
                        visited_terms,
                        visited_pairs,
                    );
                }
            }
            semantic_pool::TermData::Record(fs) => {
                let fv: smallvec::SmallVec<[TermId; 4]> = fs.into_iter().map(|(_, t)| t).collect();
                for f in fv {
                    self.ensure_protocol_impl_headers_rec(
                        f,
                        exec,
                        depth + 1,
                        visited_terms,
                        visited_pairs,
                    );
                }
            }
            semantic_pool::TermData::ErrorResult { errors, result } => {
                let ev: smallvec::SmallVec<[TermId; 4]> = errors.into_iter().collect();
                self.ensure_protocol_impl_headers_rec(
                    result,
                    exec,
                    depth + 1,
                    visited_terms,
                    visited_pairs,
                );
                for e in ev {
                    self.ensure_protocol_impl_headers_rec(
                        e,
                        exec,
                        depth + 1,
                        visited_terms,
                        visited_pairs,
                    );
                }
            }
            semantic_pool::TermData::NormalForm { args, .. } => {
                let av: smallvec::SmallVec<[TermId; 4]> = args.into_iter().collect();
                for a in av {
                    self.ensure_protocol_impl_headers_rec(
                        a,
                        exec,
                        depth + 1,
                        visited_terms,
                        visited_pairs,
                    );
                }
            }
            _ => {}
        }
    }

    fn ensure_trait_impl_headers_rec<E: UnitExecutor>(
        &mut self,
        trait_id: DeclId,
        ty: TermId,
        exec: &E,
        depth: usize,
        visited: &mut smallvec::SmallVec<[(DeclId, TermId); 16]>,
    ) {
        if depth > 8 || visited.contains(&(trait_id, ty)) {
            return;
        }
        visited.push((trait_id, ty));

        let head_opt = match self.fcu.pool.view(ty) {
            semantic_pool::TermData::Nominal { decl, .. } => Some(TypeHeadKey::nominal(decl)),
            semantic_pool::TermData::NormalForm { head, .. } => {
                Some(TypeHeadKey::normal_form(head))
            }
            semantic_pool::TermData::Primitive(p) => p.fixed_id().map(TypeHeadKey::primitive),
            semantic_pool::TermData::Pointer(_) => Some(TypeHeadKey::pointer()),
            semantic_pool::TermData::Optional(_) => Some(TypeHeadKey::optional()),
            _ => None,
        };

        let mut impls = smallvec::SmallVec::<[DeclId; 8]>::new();
        if let Some(head) = head_opt {
            if let Ok(bucket) = self.ensure_impl_bucket(trait_id, head, exec) {
                impls.extend(bucket);
            } else {
                impls.extend(self.fcu.impl_index.lookup_bucket_small(trait_id, head));
            }
        }
        for d in self.fcu.impl_index.lookup_blankets_small(trait_id) {
            if !impls.contains(&d) {
                impls.push(d);
            }
        }

        for impl_decl in impls {
            if self.fcu.decls.is_negative_impl(impl_decl) {
                continue;
            }
            if self.fcu.decls.impls.get(impl_decl.0).is_none()
                && self.fcu.decls.meta(impl_decl).is_some()
            {
                let _ = self.ensure_impl_header(impl_decl, exec);
            }
            let Some(hdr) = self.fcu.decls.impls.get(impl_decl.0).copied() else {
                continue;
            };
            let Some(subst_args) = self.fcu.match_impl_subject_closed(impl_decl, ty) else {
                continue;
            };
            let words = self.fcu.pool.extra_slice(hdr.clauses);
            let mut next_bounds = smallvec::SmallVec::<[(DeclId, TermId); 4]>::new();
            let mut pred_exprs = smallvec::SmallVec::<[TermId; 2]>::new();
            let mut wi = 0usize;
            while wi < words.len() {
                match words[wi] {
                    1 if wi + 1 < words.len() => wi += 2,
                    2 | 6 if wi + 3 < words.len() => {
                        let b_subj = TermId(words[wi + 1]);
                        let b_trait = DeclId(words[wi + 2]);
                        let n = words[wi + 3] as usize;
                        if wi + 4 + n > words.len() {
                            break;
                        }
                        let resolved_subj = if subst_args.is_empty() {
                            b_subj
                        } else {
                            semantic_pool::subst_term(
                                &self.fcu.pool,
                                self.tid,
                                b_subj,
                                0,
                                &subst_args,
                            )
                        };
                        next_bounds.push((b_trait, resolved_subj));
                        wi += 4 + n;
                    }
                    3..=5 if wi + 2 < words.len() => wi += 3,
                    7 if wi + 2 < words.len() => {
                        pred_exprs.push(TermId(words[wi + 1]));
                        wi += 3;
                    }
                    _ => break,
                }
            }
            for pred_expr in pred_exprs {
                if self
                    .fcu
                    .lookup_comptime_pred(impl_decl, pred_expr, &subst_args)
                    .is_none()
                {
                    let inst_pred = if subst_args.is_empty() {
                        pred_expr
                    } else {
                        semantic_pool::subst_term(
                            &self.fcu.pool,
                            self.tid,
                            pred_expr,
                            0,
                            &subst_args,
                        )
                    };
                    let evaled = exec.normalize_term(self, inst_pred);
                    if let semantic_pool::TermData::ValBool(actual) = self.fcu.pool.view(evaled) {
                        self.fcu.cache_comptime_pred(
                            impl_decl,
                            pred_expr,
                            subst_args.clone(),
                            actual,
                        );
                    }
                }
            }
            for (b_trait, b_subj) in next_bounds {
                self.ensure_trait_impl_headers_rec(b_trait, b_subj, exec, depth + 1, visited);
            }
        }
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

    /// Cycle-tolerant demand for mutually recursive runtime `OpenInstance` elaboration
    /// (issues/0369): returns `Err(ElabError::Cycle(_))` without recording fatal `E9001`
    /// when multiple workers concurrently elaborate mutually recursive `quote` methods.
    pub fn try_ensure_open_instance_allow_cycle<E: UnitExecutor>(
        &mut self,
        id: OpenInstanceId,
        exec: &E,
    ) -> ElabResult<BodyIrHandle> {
        let unit = AnalUnit::open_instance(id);
        let handle = self
            .drive_unit_inner(unit, exec, DriveMode::WaitAllowCycle)
            .expect("blocking queries never defer")?;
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
