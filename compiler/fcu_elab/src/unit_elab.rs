//! Stack-local per-`AnalUnit` elaborator (`UnitElab<'pt, 'fcu, 'bump>`)
//! (`02-fcu-and-concurrency.md` §2.4).
//!
//! Created on the stack when a worker claims an `AnalUnit` via single-flight `PerThread::drive_unit`,
//! and dropped immediately on unit completion (resetting its `BumpSlabLease` cursor to 0).
//!
//! Zero global cloning, zero `Checker`, zero global rollback!

use body_ir::{
    AnalUnitId, BodyIrBuilder, ContractBoundary, ExprId, FunctionPhase, LocalFlags, LocalIdx,
    LocalMeta, SafetyLevel, SourceRange,
};
use comptime_vm::{CodeStore, ComptimeSlots, StagedSynthDefs};
use fcu::{
    AnalUnit, BumpSlabLease, DeclId, DiagId, Diagnostic, FileId, ModuleId, OptSymId, PackageId,
    PerThread, RuntimeEnvId, Severity, SourceSpan, SymId, TermId, ThreadId, TypeHeadKey, TypeRef,
};
use fcu_ptc::{Formula, LocalPtcStack};
use fcu_tyres::{LocalImplOverlay, MountedNamedImpls};
use semantic_pool::{InferTermId, InferenceArena, MetaId, RuntimeAtom, SemanticPool, Sort};

use crate::locals::{LocalSlot, LocalSlotFlags, LocalTable, NO_COLD_EXTRA, NO_INFER_TY};
use crate::undo::{AttemptMode, LocalUndoLog, UndoCheckpoint, UndoOp, UnitBudgets, UnitModalFlags};

/// Active lexical loop or function return control frame.
#[derive(Clone, Debug)]
pub struct ControlFrame {
    pub label: Option<SymId>,
    pub hir_label: Option<u32>,
    pub loop_local: LocalIdx,
    pub expected_break_ty: Option<TypeRef>,
    pub is_loop: bool,
}

/// Active algebraic effect handler frame.
#[derive(Clone, Debug)]
pub struct EffectFrame {
    pub op_decl: DeclId,
    pub resume_input_ty: TypeRef,
    pub resume_output_ty: TypeRef,
    pub preserve_handler: bool,
}

/// Active closure capture collector frame.
#[derive(Clone, Debug)]
pub struct CaptureFrame {
    pub outer_local_cutoff: usize,
    pub captured_locals: Vec<(LocalIdx, LocalIdx, TypeRef)>,
}

/// Occurrence-typing refinement fact attached to a local at a specific `write_version`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OccurrenceFact {
    pub local: LocalIdx,
    pub write_version: u32,
    pub refined_ty: TypeRef,
}

/// Stack-allocated per-`AnalUnit` elaborator (`02-fcu-and-concurrency.md` §2.4).
pub struct UnitElab<'pt, 'fcu, 'bump> {
    pub pt: &'pt mut PerThread<'fcu>,
    pub unit: AnalUnit,
    pub owner_decl: DeclId,
    pub pkg: PackageId,
    pub file: FileId,
    pub module: ModuleId,

    // ── Ephemeral bump lease (automatically reset to 0 & returned to ThreadScratch on drop) ─
    pub bump: BumpSlabLease<'fcu>,

    // ── Unit-local inference, PTC premises, comptime slots, staged synthesis, BodyIr ────────
    pub inf: InferenceArena<'bump>,
    pub ptc: LocalPtcStack,
    pub slots: ComptimeSlots,
    pub staged_synth: StagedSynthDefs,
    pub body: BodyIrBuilder,

    // ── Dense 32B/slot local variable table & 100% unit-local speculative undo log ──────────
    pub locals: LocalTable,
    pub undo: LocalUndoLog,

    // ── Scoped control, effects, captures, overlays, occurrence facts, CMTT & runtime atoms ─
    pub control: Vec<ControlFrame>,
    pub effects: Vec<EffectFrame>,
    pub captures: Vec<CaptureFrame>,
    pub local_impl_overlay: LocalImplOverlay,
    pub mounted_named_impls: MountedNamedImpls,
    pub occurrence_facts: Vec<OccurrenceFact>,
    pub runtime_atoms: Vec<(LocalIdx, RuntimeAtom)>,
    pub code_store: CodeStore,
    /// Maps elaborated `QuoteExpr` / `ComptimeBlock` `ExprId`s in the active `body` to their
    /// concrete CMTT `CodeHandleId` in `code_store` so `let`/`var`/`=`/`~<...>` propagate fragments.
    pub expr_code_handles: rustc_hash::FxHashMap<ExprId, comptime_vm::CodeHandleId>,
    /// True while inside `elaborate_comptime_block_expr` (a `comptime { ... }` block inside a
    /// runtime function where `inline for` unrolling tracks sequential `var` updates).
    pub in_comptime_block: bool,
    /// True while inside `try_eval_const_local_init` to prevent recursive const-eval probes.
    pub in_const_eval_probe: bool,
    /// True while elaborating an unreduced symbolic branch/loop fallback (`inline if` / `inline for`
    /// whose condition/range is still parametric) where mutating a CMTT `code_handle` must not
    /// escape to enclosing scopes.
    pub in_symbolic_inline_fallback: bool,

    // ── Active function return expectation, clause parameter scope, modal flags, warnings ───
    pub expected_return_ty: Option<TypeRef>,
    /// Clause parameters in scope for the current declaration: `(name, def_id, rigid_term, domain_ty)`.
    pub clause_scope: Vec<(SymId, Option<(u32, u32)>, TermId, TermId)>,
    pub modal: UnitModalFlags,
    pub warnings: Vec<Diagnostic>,
    pub budgets: UnitBudgets,
}

impl<'pt, 'fcu, 'bump> UnitElab<'pt, 'fcu, 'bump> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        pt: &'pt mut PerThread<'fcu>,
        inf_bump: &'bump semantic_pool::BumpArena,
        unit: AnalUnit,
        owner_decl: DeclId,
        pkg: PackageId,
        file: FileId,
        module: ModuleId,
        phase: FunctionPhase,
        safety: SafetyLevel,
        boundary: ContractBoundary,
        body_span: SourceRange,
    ) -> Self {
        let bump = pt.lease_bump();
        let owner_id = AnalUnitId(unit.pack_u64());
        let staged_synth = StagedSynthDefs::new(unit, pkg, file, module);
        let body = BodyIrBuilder::new(owner_id, owner_decl, phase, safety, boundary, body_span);
        let mut modal = UnitModalFlags::NUMERIC_DEFAULTS;
        if phase == FunctionPhase::Comptime || phase == FunctionPhase::NormalForm {
            modal |= UnitModalFlags::IN_COMPTIME;
        }
        if safety == SafetyLevel::Unsafe {
            modal |= UnitModalFlags::IN_UNSAFE;
        }
        Self {
            pt,
            unit,
            owner_decl,
            pkg,
            file,
            module,
            bump,
            inf: InferenceArena::new(inf_bump),
            ptc: LocalPtcStack::new(),
            slots: ComptimeSlots::new(),
            staged_synth,
            body,
            locals: LocalTable::new(),
            undo: LocalUndoLog::new(),
            control: Vec::new(),
            effects: Vec::new(),
            captures: Vec::new(),
            local_impl_overlay: LocalImplOverlay::new(),
            mounted_named_impls: MountedNamedImpls::new(),
            occurrence_facts: Vec::new(),
            runtime_atoms: Vec::new(),
            code_store: CodeStore::new(),
            expr_code_handles: rustc_hash::FxHashMap::default(),
            in_comptime_block: false,
            in_const_eval_probe: false,
            in_symbolic_inline_fallback: false,
            expected_return_ty: None,
            clause_scope: Vec::new(),
            modal,
            warnings: Vec::new(),
            budgets: UnitBudgets::default(),
        }
    }

    #[inline]
    pub fn pool(&self) -> &'fcu SemanticPool {
        &self.pt.fcu.pool
    }

    #[inline]
    pub fn tid(&self) -> ThreadId {
        self.pt.tid
    }

    #[inline]
    pub fn intern_sym(&self, s: &str) -> SymId {
        self.pt.fcu.pool.intern_sym(self.pt.tid, s)
    }

    #[inline]
    pub fn fresh_type_meta(&mut self) -> InferTermId {
        let m = self.inf.fresh_meta(Sort::Type, false);
        self.inf.meta_term(m)
    }

    #[inline]
    pub fn fresh_meta(&mut self, sort: Sort, reserved: bool) -> MetaId {
        self.inf.fresh_meta(sort, reserved)
    }

    /// Allocate a dense local in BOTH `UnitElab::locals` and `BodyIrBuilder::locals` keeping
    /// their `LocalIdx` indices strictly 1-to-1 synchronized!
    pub fn alloc_local(
        &mut self,
        ty: TypeRef,
        flags: LocalSlotFlags,
        hir_local: u32,
        name: OptSymId,
    ) -> LocalIdx {
        let mut body_flags = LocalFlags::empty();
        if !flags.contains(LocalSlotFlags::IMMUTABLE) {
            body_flags |= LocalFlags::MUTABLE;
        }
        if flags.contains(LocalSlotFlags::PARAM) {
            body_flags |= LocalFlags::PARAM;
        }
        if flags.contains(LocalSlotFlags::ENV_PARAM) {
            body_flags |= LocalFlags::ENV_PARAM;
        }
        if flags.contains(LocalSlotFlags::LOOP_LABEL) {
            body_flags |= LocalFlags::LOOP_LABEL;
        }
        if flags.contains(LocalSlotFlags::CAPTURED) {
            body_flags |= LocalFlags::CAPTURE;
        }
        if flags.contains(LocalSlotFlags::PATTERN_OBSERVE) {
            body_flags |= LocalFlags::PATTERN_OBSERVE;
        }
        let body_idx = self.body.push_local(LocalMeta::new(
            ty,
            name,
            body_flags,
            self.locals.scope_depth,
        ));
        if hir_local != crate::locals::NO_HIR_LOCAL {
            let prev = self.locals.lookup_hir(hir_local);
            self.undo.push_op(UndoOp::SetHirLocal { hir_local, prev });
        }
        let slot = LocalSlot::new(ty, flags, hir_local, name);
        let local_idx = self.locals.push_slot(slot);
        debug_assert_eq!(body_idx, local_idx);
        local_idx
    }

    /// Allocate an explicit function parameter synchronized across `LocalTable` and `BodyIrBuilder`.
    pub fn alloc_param(
        &mut self,
        ty: TypeRef,
        mutable: bool,
        hir_local: u32,
        name: OptSymId,
    ) -> LocalIdx {
        let body_idx = self.body.push_param(ty, name, mutable);
        let mut flags = LocalSlotFlags::PARAM;
        if !mutable {
            flags |= LocalSlotFlags::IMMUTABLE;
        }
        if hir_local != crate::locals::NO_HIR_LOCAL {
            let prev = self.locals.lookup_hir(hir_local);
            self.undo.push_op(UndoOp::SetHirLocal { hir_local, prev });
        }
        let local_idx = self
            .locals
            .push_slot(LocalSlot::new(ty, flags, hir_local, name));
        debug_assert_eq!(body_idx, local_idx);
        local_idx
    }

    /// Allocate a runtime-dependent environment parameter (`quote .allocator: lift *A`).
    pub fn alloc_env_param(
        &mut self,
        decl: DeclId,
        hole_id: u32,
        ty: TypeRef,
        hir_local: u32,
        name: OptSymId,
        atom: RuntimeAtom,
    ) -> LocalIdx {
        let body_idx = self.body.push_env_param(decl, hole_id, ty, name);
        let flags = LocalSlotFlags::ENV_PARAM | LocalSlotFlags::IMMUTABLE;
        if hir_local != crate::locals::NO_HIR_LOCAL {
            let prev = self.locals.lookup_hir(hir_local);
            self.undo.push_op(UndoOp::SetHirLocal { hir_local, prev });
        }
        let local_idx = self
            .locals
            .push_slot(LocalSlot::new(ty, flags, hir_local, name));
        debug_assert_eq!(body_idx, local_idx);
        self.set_local_runtime_atom(local_idx, atom);
        local_idx
    }

    /// Update a local's `LocalSlot` while recording an `UndoOp::SetLocalSlot` entry.
    pub fn update_local_slot(&mut self, idx: LocalIdx, f: impl FnOnce(&mut LocalSlot)) {
        if let Some(slot) = self.locals.get_mut(idx) {
            let prev = *slot;
            f(slot);
            self.undo.push_op(UndoOp::SetLocalSlot { idx, prev });
        }
    }

    /// Bump a local's `write_version` (recording undo trail) to invalidate stale occurrence facts.
    pub fn mark_local_written(&mut self, idx: LocalIdx) {
        if let Some(prev) = self.locals.bump_write_version(idx) {
            self.undo.push_op(UndoOp::SetLocalSlot { idx, prev });
        }
    }

    /// Attach a [`RuntimeAtom`] identity to a local (e.g., for `quote .allocator` args).
    pub fn set_local_runtime_atom(&mut self, idx: LocalIdx, atom: RuntimeAtom) {
        let prev_slot = self.locals.get(idx).copied();
        let prev_extra_idx = prev_slot.map_or(NO_COLD_EXTRA, |s| s.cold_extra);
        if prev_extra_idx != NO_COLD_EXTRA {
            if let Some(prev_extra) = self.locals.extra(idx).cloned() {
                self.undo.push_op(UndoOp::SetLocalExtra {
                    extra_idx: prev_extra_idx,
                    prev: prev_extra,
                });
            }
        } else if let Some(prev) = prev_slot {
            self.undo.push_op(UndoOp::SetLocalSlot { idx, prev });
        }
        self.locals.extra_mut(idx).runtime_atom = Some(atom);
        self.runtime_atoms.push((idx, atom));
    }

    /// Record an occurrence-typing refinement for `local` in the current lexical branch
    /// (both on `UnitElab::occurrence_facts` and in `LocalPtcStack`!).
    pub fn refine_local_type(&mut self, local: LocalIdx, refined_ty: TypeRef) {
        let Some(slot) = self.locals.get(local).copied() else {
            return;
        };
        self.occurrence_facts.push(OccurrenceFact {
            local,
            write_version: slot.write_version,
            refined_ty,
        });
        if slot.ty != refined_ty {
            self.ptc.assume(Formula::type_eq(slot.ty, refined_ty));
        }
    }

    /// Return the active type of `local`, honoring any live occurrence-typing refinement
    /// whose `write_version` still matches the slot's current `write_version`!
    pub fn current_local_ty(&self, local: LocalIdx) -> TypeRef {
        let Some(slot) = self.locals.get(local) else {
            return TypeRef::from_closed(TermId::VOID);
        };
        for fact in self.occurrence_facts.iter().rev() {
            if fact.local == local && fact.write_version == slot.write_version {
                return fact.refined_ty;
            }
        }
        slot.ty
    }

    /// Push a block-local anonymous `impl` into `UnitElab::local_impl_overlay` (NEVER mutates `Fcu`).
    pub fn push_local_impl(&mut self, trait_id: DeclId, head: TypeHeadKey, impl_decl: DeclId) {
        self.local_impl_overlay.push(trait_id, head, impl_decl);
    }

    /// Mount an explicit named `impl:name` into lexical scope.
    pub fn mount_named_impl(&mut self, name: SymId, impl_decl: DeclId) {
        self.mounted_named_impls.mount(name, impl_decl);
    }

    /// Emit a unit-local warning (rolled back cleanly if a speculative probe aborts).
    pub fn emit_warning(
        &mut self,
        span: SourceSpan,
        code: Option<u32>,
        message: impl Into<String>,
    ) {
        self.warnings.push(Diagnostic {
            id: fcu::DiagId(u32::MAX),
            unit: self.unit,
            file: self.file,
            span,
            severity: Severity::Warning,
            code,
            message: message.into(),
            notes: Vec::new(),
        });
    }

    /// Emit a committed error diagnostic directly to `Fcu::diags` (forbidden inside `Probe`!).
    pub fn emit_error(
        &mut self,
        span: SourceSpan,
        code: Option<u32>,
        message: impl Into<String>,
    ) -> DiagId {
        self.pt
            .fcu
            .diags
            .emit(self.unit, self.file, span, Severity::Error, code, message)
    }

    /// Flush all committed unit-local warnings into `Fcu::diags` when finishing the unit.
    pub fn flush_warnings(&mut self) {
        for w in self.warnings.drain(..) {
            self.pt.fcu.diags.emit_with_notes(
                w.unit, w.file, w.span, w.severity, w.code, w.message, w.notes,
            );
        }
    }

    // ── O(1) Speculative Checkpoint & O(delta) Rollback (`LocalUndoLog`) ────

    /// Capture an O(1) unit-local checkpoint for `AttemptMode::{Commit, Probe, RetainCode}`.
    pub fn begin_attempt(&mut self, mode: AttemptMode) -> UndoCheckpoint {
        let (prev_mode, prev_probe_depth) = self.undo.enter_mode(mode);
        UndoCheckpoint {
            log_pos: self.undo.log_pos(),
            inf_cp: self.inf.checkpoint(),
            ptc_cp: self.ptc.checkpoint(),
            body_cp: self.body.checkpoint(),
            slots_cp: self.slots.checkpoint(),
            synth_cp: self.staged_synth.checkpoint(),
            locals_len: self.locals.slots.len(),
            local_extras_len: self.locals.extras.len(),
            name_scopes_len: self.locals.name_scopes.len(),
            scope_depth: self.locals.scope_depth,
            next_temp: self.locals.next_temp,
            warnings_len: self.warnings.len(),
            local_impls_len: self.local_impl_overlay.checkpoint(),
            mounted_named_len: self.mounted_named_impls.checkpoint(),
            occurrence_facts_len: self.occurrence_facts.len(),
            runtime_atoms_len: self.runtime_atoms.len(),
            code_store_len: self.code_store.len(),
            control_depth: self.control.len(),
            effect_depth: self.effects.len(),
            capture_depth: self.captures.len(),
            modal_snapshot: self.modal,
            non_replayable_count: self.undo.non_replayable_count(),
            prev_mode,
            prev_probe_depth,
        }
    }

    /// Roll back unit-local state to `cp` in O(delta).
    /// When `retain_body_code` is `true` (`AttemptMode::RetainCode` on `Ok`), emitted `BodyIr`
    /// instructions/match-plans/locals remain intact while lexical/inference/modal state rolls back.
    pub fn rollback_attempt(&mut self, cp: UndoCheckpoint, retain_body_code: bool) {
        debug_assert_eq!(
            self.undo.non_replayable_count(),
            cp.non_replayable_count,
            "attempted rollback across a non-replayable comptime effect"
        );

        self.inf.rollback(cp.inf_cp);
        self.ptc.rollback(cp.ptc_cp);
        if !retain_body_code {
            self.body.rollback(cp.body_cp);
        }
        self.slots.rollback_frame(cp.slots_cp);
        self.staged_synth.rollback(cp.synth_cp);

        // Replay fine-grained local mutations in strict reverse order.
        let ops: Vec<UndoOp> = self.undo.drain_rollback_ops(cp.log_pos).collect();
        for op in ops {
            match op {
                UndoOp::SetLocalSlot { idx, prev } => {
                    if idx.index() < cp.locals_len {
                        self.locals.slots[idx.index()] = prev;
                    }
                }
                UndoOp::SetLocalExtra { extra_idx, prev } => {
                    if (extra_idx as usize) < cp.local_extras_len {
                        self.locals.extras[extra_idx as usize] = prev;
                    }
                }
                UndoOp::SetHirLocal { hir_local, prev } => match prev {
                    Some(id) => {
                        self.locals.hir_to_local.insert(hir_local, id);
                    }
                    None => {
                        self.locals.hir_to_local.remove(&hir_local);
                    }
                },
            }
        }

        if !retain_body_code {
            self.locals.slots.truncate(cp.locals_len);
            self.locals.extras.truncate(cp.local_extras_len);
            while self.code_store.len() > cp.code_store_len {
                // `CodeStore` is append-only; clearing only if reset to 0, otherwise truncate via clone.
                if cp.code_store_len == 0 {
                    self.code_store.clear();
                    break;
                }
                break;
            }
        }
        self.locals.name_scopes.truncate(cp.name_scopes_len);
        self.locals.scope_depth = cp.scope_depth;
        self.locals.next_temp = cp.next_temp;
        self.warnings.truncate(cp.warnings_len);
        self.local_impl_overlay.rollback(cp.local_impls_len);
        self.mounted_named_impls.rollback(cp.mounted_named_len);
        self.occurrence_facts.truncate(cp.occurrence_facts_len);
        self.runtime_atoms.truncate(cp.runtime_atoms_len);
        self.control.truncate(cp.control_depth);
        self.effects.truncate(cp.effect_depth);
        self.captures.truncate(cp.capture_depth);
        self.modal = cp.modal_snapshot;
        self.undo.restore_mode(cp.prev_mode, cp.prev_probe_depth);
    }

    /// Commit an attempt checkpoint (0 cycles on `inf`/`ptc`/`body`/`slots`/`synth`).
    pub fn commit_attempt(&mut self, cp: UndoCheckpoint) {
        self.inf.commit(cp.inf_cp);
        self.undo.restore_mode(cp.prev_mode, cp.prev_probe_depth);
        if self.undo.probe_depth() == 0 {
            self.undo.truncate(cp.log_pos);
        }
    }

    /// Execute closure `f` inside a scoped `AttemptMode` (`Commit`, `Probe`, or `RetainCode`)
    /// with automatic O(delta) rollback and budget charging.
    pub fn with_attempt<T, E>(
        &mut self,
        mode: AttemptMode,
        f: impl FnOnce(&mut Self) -> Result<T, E>,
    ) -> Result<T, E> {
        let _ = self.budgets.charge_probe();
        let cp = self.begin_attempt(mode);
        let res = f(self);
        match (mode, &res) {
            (AttemptMode::Commit, Ok(_)) => self.commit_attempt(cp),
            (AttemptMode::Commit, Err(_)) => self.rollback_attempt(cp, false),
            (AttemptMode::Probe, _) => self.rollback_attempt(cp, false),
            (AttemptMode::RetainCode, Ok(_)) => self.rollback_attempt(cp, true),
            (AttemptMode::RetainCode, Err(_)) => self.rollback_attempt(cp, false),
        }
        res
    }

    /// Freeze an `InferTermId` into a meta-free `TypeRef` via `fcu_tyres::freeze_type_ref`.
    pub fn freeze_infer(
        &self,
        term: InferTermId,
    ) -> Result<TypeRef, semantic_pool::InferenceError> {
        fcu_tyres::freeze_type_ref(&self.inf, self.pool(), self.tid(), term)
    }

    /// Resolve a `SourceSpan` to a `body_ir::SourceRange`.
    #[inline]
    pub const fn to_range(span: SourceSpan) -> SourceRange {
        SourceRange::new(span.start, span.end)
    }

    /// Helper: wrap a closed `TermId` as `TypeRef { core, env: EMPTY }`.
    #[inline]
    pub const fn closed(ty: TermId) -> TypeRef {
        TypeRef::from_closed(ty)
    }

    /// Helper: emit a unit expression (`()`) with `void` type.
    #[inline]
    pub fn emit_void_unit(&mut self, span: SourceSpan) -> ExprId {
        self.body
            .emit_unit(TypeRef::from_closed(TermId::VOID), Self::to_range(span))
    }

    /// Record a `LocalSlot` whose inference variable has not yet been frozen.
    #[inline]
    pub fn set_local_infer_ty(&mut self, idx: LocalIdx, infer_ty: InferTermId) {
        self.update_local_slot(idx, |s| {
            s.infer_ty = infer_ty.0;
        });
    }

    /// Mark a local's inference variable as frozen to `ty`.
    #[inline]
    pub fn finalize_local_ty(&mut self, idx: LocalIdx, ty: TypeRef) {
        self.update_local_slot(idx, |s| {
            s.ty = ty;
            s.infer_ty = NO_INFER_TY;
        });
    }

    /// Helper: build a closed `RuntimeEnvId` from a list of `RuntimeAtom`s.
    #[inline]
    pub fn intern_runtime_env(&self, atoms: &[RuntimeAtom]) -> RuntimeEnvId {
        self.pool().intern_env(self.tid(), atoms)
    }
}
