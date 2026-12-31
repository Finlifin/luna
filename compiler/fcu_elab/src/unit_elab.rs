//! Stack-local per-`AnalUnit` elaborator (`UnitElab<'pt, 'fcu, 'bump>`)
//! (`02-fcu-and-concurrency.md` §2.4).
//!
//! Created on the stack when a worker claims an `AnalUnit` via single-flight `PerThread::drive_unit`,
//! and dropped immediately on unit completion (resetting its `BumpSlabLease` cursor to 0).
//!
//! Zero global cloning, zero `Checker`, zero global rollback!

use std::sync::Arc;

use body_ir::{
    AnalUnitId, BodyIr, BodyIrBuilder, ContractBoundary, ExprId, FunctionPhase, LocalFlags,
    LocalIdx, LocalMeta, SafetyLevel, SourceRange,
};
use comptime_vm::{
    CodeStore, ComptimeHost, ComptimeSlots, ComptimeVm, EmittedDiagnostic, FcuComptimeHost,
    HostObserve, HostReply, HostRequest, StagedSynthDefs, VmBudget, VmError, VmResult,
    VmStepOutcome, VmVal,
};
use fcu::{
    AnalUnit, BumpSlabLease, DeclId, DiagId, Diagnostic, ElabError, ElabResult, FileId, ModuleId,
    OptSymId, PackageId, PerThread, RuntimeEnvId, Severity, SourceSpan, SymId, TermId, ThreadId,
    TypeHeadKey, TypeRef,
};
use fcu_ptc::LocalPtcStack;
use fcu_tyres::{LocalImplOverlay, MountedNamedImpls};
use semantic_pool::{
    InferTerm, InferTermId, InferenceArena, InferenceError, MetaId, RuntimeAtom, SemanticPool, Sort,
};
use smallvec::SmallVec;

use crate::executor::FcuElabExecutor;
use crate::locals::{LocalSlot, LocalSlotFlags, LocalTable, NO_COLD_EXTRA, NO_INFER_TY};
use crate::norm_cont::{
    DeferredGoalKind, DeferredResidual, GoalId, GoalStallReason, GoalState, NormContState,
    ResidualMode, ResidualViolation, WaitKey,
};
use crate::undo::{AttemptMode, LocalUndoLog, UndoCheckpoint, UndoOp, UnitBudgets, UnitModalFlags};

/// Active lexical loop or function return control frame.
#[derive(Clone, Debug)]
pub struct ControlFrame {
    pub label: Option<SymId>,
    pub hir_label: Option<u32>,
    pub loop_local: LocalIdx,
    /// When set (e.g. for `for` over `Iterator.iterate` + `EffectHandle`), `continue` breaks out
    /// of this per-iteration one-shot loop instead of restarting the outer `loop_local`.
    pub continue_break_local: Option<LocalIdx>,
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
    /// Positional parameters belong only to the innermost tactic lambda.
    pub tactic_params: Vec<LocalIdx>,
    pub captured_locals: Vec<(LocalIdx, LocalIdx, TypeRef)>,
    /// Explicit returns belonging to this result inference boundary.
    pub pending_returns: Vec<(body_ir::ExprId, SourceSpan)>,
    /// Synthesized early exits whose destination is inferred from the closure body.
    pub pending_propagations: Vec<(body_ir::ExprId, SourceSpan)>,
}

/// Occurrence-typing refinement fact attached to a local at a specific `write_version`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OccurrenceFact {
    pub local: LocalIdx,
    pub write_version: u32,
    pub refined_ty: TypeRef,
}

/// Source provenance of a branch-scoped type equality/inequality refinement (used to attach
/// contextual `DiagNote` labels when a type mismatch occurs in an `else` branch or after a
/// branch exits scope).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RefinementOrigin {
    pub lhs: TermId,
    pub rhs: TermId,
    pub eq_branch: bool,
    pub cond_span: SourceSpan,
    pub branch_label: &'static str,
}

/// Active call-argument context while checking a function/method argument so type-mismatch
/// diagnostics can identify the callee and parameter cleanly.
///
/// Kept `Copy` and zero-allocation on the hot call-checking path; parameter name and span are
/// resolved lazily only when a type-mismatch diagnostic is actually emitted.
#[derive(Clone, Copy, Debug)]
pub struct CallArgDiagContext {
    pub callee_decl: DeclId,
    pub param_index: usize,
}

/// One effect operation layer authorized by an enclosing `# { ... }` handler or synthetic scope.
#[derive(Clone, Debug)]
pub struct HandledEffectEntry {
    pub decl: DeclId,
    pub args: smallvec::SmallVec<[TermId; 4]>,
    /// True when pre-scanned from a handler arm pattern without explicit type arguments
    /// (e.g. `get() => ...` before `comp_id` is elaborated to infer `get<T>`).
    pub args_wild: bool,
}

impl HandledEffectEntry {
    pub fn exact(decl: DeclId, args: smallvec::SmallVec<[TermId; 4]>) -> Self {
        Self {
            decl,
            args,
            args_wild: false,
        }
    }

    pub fn wild(decl: DeclId) -> Self {
        Self {
            decl,
            args: smallvec::SmallVec::new(),
            args_wild: true,
        }
    }
}

/// Paired LIFO snapshot for unit-local fields saved by `begin_attempt` and restored by
/// `rollback_attempt` / popped by `commit_attempt`.
#[derive(Clone, Debug)]
struct AttemptSnapshot {
    uninit_locals: rustc_hash::FxHashSet<LocalIdx>,
    handled_effect_ops_len: usize,
    active_effect_mutated_locals_len: usize,
    expected_return_ty: Option<TypeRef>,
}

/// Active template test body waiting to be spliced at `~<body>` inside the expanded template.
#[derive(Clone, Debug)]
pub struct ActiveTemplateBody {
    pub param_name: String,
    pub inst_file: std::sync::Arc<crate::hir_repr::OwnedFileHir>,
    pub inst_body: crate::hir_repr::OwnedBodyId,
    pub ports: Vec<(String, u32)>,
}

/// Stack-allocated per-`AnalUnit` elaborator (`02-fcu-and-concurrency.md` §2.4).
pub struct UnitElab<'pt, 'fcu, 'bump> {
    pub pt: &'pt mut PerThread<'fcu>,
    pub unit: AnalUnit,
    pub owner_decl: DeclId,
    /// Lexical declaration context while elaborating a callee parameter default or struct field
    /// default inside a caller's body, keeping `owner_decl` anchored to the emitting body.
    pub lexical_owner_decl: Option<DeclId>,
    pub pkg: PackageId,
    pub file: FileId,
    pub module: ModuleId,
    /// When elaborating a specialized `derive fn` (`DeclKind::CodeGenerator`) method for a
    /// concrete `derive ... for Self;` site, records the `(pkg, module)` of the `derive` site
    /// so field/nominal visibility checks on the derived target honor the `derive` site's
    /// access rights (matching a handwritten `impl` at the `derive` site).
    pub derive_site: Option<(PackageId, ModuleId)>,

    // ── Ephemeral bump lease (automatically reset to 0 & returned to ThreadScratch on drop) ─
    pub bump: BumpSlabLease<'fcu>,

    // ── Unit-local inference, PTC premises, comptime slots, staged synthesis, BodyIr ────────
    pub inf: InferenceArena<'bump>,
    pub ptc: LocalPtcStack,
    pub slots: ComptimeSlots,
    pub staged_synth: StagedSynthDefs,
    pub comptime_closures: Vec<comptime_vm::LiveClosure>,
    pub body: BodyIrBuilder,
    /// Interface selected by each value projection in the checked open body.
    pub trait_sources: rustc_hash::FxHashMap<(SourceRange, SymId), DeclId>,

    // ── Dense 32B/slot local variable table & 100% unit-local speculative undo log ──────────
    pub locals: LocalTable,
    pub undo: LocalUndoLog,

    // ── Unit-local normalization continuation (`GoalQueue`/`WaitTicket`) & residuals ──────
    pub norm_cont: NormContState,

    // ── Scoped control, effects, captures, overlays, occurrence facts, CMTT & runtime atoms ─
    pub control: Vec<ControlFrame>,
    pub effects: Vec<EffectFrame>,
    pub captures: Vec<CaptureFrame>,
    pub capabilities: fcu_tyres::CapabilityEnv,
    pub local_impl_overlay: LocalImplOverlay,
    pub mounted_named_impls: MountedNamedImpls,
    pub occurrence_facts: Vec<OccurrenceFact>,
    pub runtime_atoms: Vec<(LocalIdx, RuntimeAtom)>,
    /// Locals whose address has been taken (`x.ref`, address-captured by a closure, or
    /// `emit_local_place_ptr`). Pointer writes, runtime calls, and effects conservatively bump
    /// their `write_version` so stale occurrence-typing refinements are invalidated.
    pub address_taken_locals: smallvec::SmallVec<[LocalIdx; 8]>,
    /// Lexical stack of `(local, ty)` subjects bound to `itself` inside value refinements
    /// (`refines { itself != 0u32 } u32`, Issue #0410 / `docs/type/self-reference.md`).
    pub refinement_value_subjects: Vec<(LocalIdx, TypeRef)>,
    /// Stack of outer locals mutated by handler arms of enclosing `# { ... }` effect handlers.
    /// Any effect request or runtime call inside the handled computation bumps their
    /// `write_version` so stale occurrence-typing refinements cannot survive handler mutations.
    pub active_effect_mutated_locals: Vec<smallvec::SmallVec<[LocalIdx; 4]>>,
    /// Candidate safe by-value reads of non-`Copy` `static` items (or fields projected from
    /// `static` storage). Place consumers (`x.ref`, `*self` auto-ref, field projection, `*self`
    /// operator) cancel the pending read when peeling `ReadPtr`; any surviving entry at body
    /// finalization is a real move out of `static` storage and emits `E2225`.
    pub pending_static_reads: Vec<(ExprId, SourceSpan, TypeRef)>,
    pub code_store: CodeStore,
    /// Maps elaborated `QuoteExpr` / `ComptimeBlock` `ExprId`s in the active `body` to their
    /// concrete CMTT `CodeHandleId` in `code_store` so `let`/`var`/`=`/`~<...>` propagate fragments.
    pub expr_code_handles: rustc_hash::FxHashMap<ExprId, comptime_vm::CodeHandleId>,
    /// Active CMTT quote single-hole tracker: `Some(None)` while inside a quote with 0 holes so
    /// far, `Some(Some(first_span))` after the first explicit `~<...>` splice or implicit
    /// `quote fn` insertion point, and `None` outside any quote.
    pub active_quote_hole: Option<Option<SourceSpan>>,
    /// Locals initialized with `undefined` that have not yet been definitely assigned along all
    /// control-flow paths reaching the current program point.
    pub uninit_locals: rustc_hash::FxHashSet<LocalIdx>,
    /// True while inside `elaborate_comptime_block_expr` (a `comptime { ... }` block inside a
    /// runtime function where `inline for` unrolling tracks sequential `var` updates).
    pub in_comptime_block: bool,
    /// When elaborating inside a `comptime { ... }` block embedded in a runtime function, holds
    /// the number of locals belonging to the enclosing runtime function so quotes inside the
    /// `comptime` block bridge those outer runtime locals (and never comptime-block-local vars).
    pub comptime_block_runtime_local_limit: Option<usize>,
    /// True while inside `try_eval_const_local_init` to prevent recursive const-eval probes.
    pub in_const_eval_probe: bool,
    /// True while elaborating the initializer expression of a local `const` binding
    /// (such as staged `const code: < |- Any > = do { var acc = '(...); ... };`).
    pub in_const_local_init: bool,
    /// True while `try_eval_const_local_init` is probing a `const` local inside a runtime function.
    pub in_runtime_const_probe: bool,
    /// True while elaborating an unreduced symbolic branch/loop fallback (`inline if` / `inline for`
    /// whose condition/range is still parametric) where mutating a CMTT `code_handle` must not
    /// escape to enclosing scopes.
    pub in_symbolic_inline_fallback: bool,
    /// True while elaborating the immediate callee of a typed intrinsic cast `expr'intrinsic(...).as(T)`.
    pub in_typed_intrinsic_cast: bool,
    /// Nesting depth of enclosing whole-value pattern bindings (`pat as whole`) or negations
    /// (`not pat`) where inner struct patterns are purely observational (DR-0020).
    pub pattern_whole_binding_depth: u32,
    /// Shared binding map active while elaborating an `OwnedPatternKind::Or` pattern so all
    /// alternatives write identically-named bindings into the same `LocalIdx`.
    pub(crate) or_pat_bindings: Option<crate::patterns::AlternativeBindings>,
    /// Scoped collector active while elaborating the arm patterns of one `match` expression,
    /// recording pure/stable custom pattern views (`ListPatternView`, `case`, `RangePatternView`,
    /// `ConcatPatternView`, `StructPatternView`, `MapPatternView`) for Decision DAG lowering.
    pub match_view_collector: Option<crate::patterns::MatchViewCollector>,

    // ── Active function return expectation, clause parameter scope, modal flags, warnings ───
    pub expected_return_ty: Option<TypeRef>,
    /// Effect operation layers currently handled by enclosing `# { ... }` handlers.
    pub handled_effect_ops: Vec<HandledEffectEntry>,
    /// Paired LIFO snapshots for `begin_attempt` / `rollback_attempt` / `commit_attempt`.
    attempt_snapshots: Vec<AttemptSnapshot>,
    /// Clause parameters in scope for the current declaration: `(name, def_id, rigid_term, domain_ty)`.
    pub clause_scope: Vec<(SymId, Option<(u32, u32)>, TermId, TermId)>,
    /// Source declaration spans for rigid clause parameters `(rigid_term, name, span)`.
    pub rigid_param_spans: Vec<(TermId, SymId, SourceSpan)>,
    /// Branch-scoped type refinements currently active in the enclosing `then`/`else` branch.
    pub active_refinements: Vec<RefinementOrigin>,
    /// Positive type refinements from recently exited branches in this unit (for diagnostics).
    pub exited_refinements: Vec<RefinementOrigin>,
    /// Active call-argument context for richer type-mismatch notes.
    pub active_call_context: Option<CallArgDiagContext>,
    /// First committed error recorded during multi-error recovery inside this unit body.
    pub had_body_error: Option<DiagId>,
    /// Omitted fields currently being expanded, keyed by nominal instance.
    pub active_field_defaults: Vec<(DeclId, usize, smallvec::SmallVec<[TermId; 4]>)>,
    pub expr_depth: u32,
    pub active_template_body: Option<ActiveTemplateBody>,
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
            lexical_owner_decl: None,
            pkg,
            file,
            module,
            derive_site: None,
            bump,
            inf: InferenceArena::new(inf_bump),
            ptc: LocalPtcStack::new(),
            slots: ComptimeSlots::new(),
            staged_synth,
            comptime_closures: Vec::new(),
            body,
            trait_sources: Default::default(),
            locals: LocalTable::new(),
            undo: LocalUndoLog::new(),
            norm_cont: NormContState::new(),
            control: Vec::new(),
            effects: Vec::new(),
            captures: Vec::new(),
            capabilities: fcu_tyres::CapabilityEnv::new(),
            local_impl_overlay: LocalImplOverlay::new(),
            mounted_named_impls: MountedNamedImpls::new(),
            occurrence_facts: Vec::new(),
            runtime_atoms: Vec::new(),
            address_taken_locals: smallvec::SmallVec::new(),
            refinement_value_subjects: Vec::new(),
            active_effect_mutated_locals: Vec::new(),
            pending_static_reads: Vec::new(),
            code_store: CodeStore::new(),
            expr_code_handles: rustc_hash::FxHashMap::default(),
            active_quote_hole: None,
            uninit_locals: rustc_hash::FxHashSet::default(),
            in_comptime_block: false,
            comptime_block_runtime_local_limit: None,
            in_const_eval_probe: false,
            in_const_local_init: false,
            in_runtime_const_probe: false,
            in_symbolic_inline_fallback: false,
            in_typed_intrinsic_cast: false,
            pattern_whole_binding_depth: 0,
            or_pat_bindings: None,
            match_view_collector: None,
            expected_return_ty: None,
            handled_effect_ops: Vec::new(),
            attempt_snapshots: Vec::new(),
            clause_scope: Vec::new(),
            rigid_param_spans: Vec::new(),
            active_refinements: Vec::new(),
            exited_refinements: Vec::new(),
            active_call_context: None,
            had_body_error: None,
            active_field_defaults: Vec::new(),
            expr_depth: 0,
            active_template_body: None,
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

    /// Record an explicit splice or implicit `quote fn` insertion point inside an active CMTT
    /// quote, enforcing the single-hole rule (`<= 1` code insertion point per quote).
    ///
    /// Per `docs/cmtt/quotation-and-stages.md`, mutually exclusive runtime branches (`if`/`match`)
    /// inside the same quote still count toward the enclosing quote's single-hole limit.
    pub fn record_quote_hole(&mut self, span: SourceSpan, kind: &str) -> ElabResult<()> {
        if !self.modal.contains(UnitModalFlags::IN_QUOTE) || self.undo.in_speculative_probe() {
            return Ok(());
        }
        let existing_first = match &mut self.active_quote_hole {
            Some(slot) => match *slot {
                Some(first_span) if first_span == span => None,
                Some(first_span) => Some(first_span),
                None => {
                    *slot = Some(span);
                    None
                }
            },
            None => None,
        };
        if let Some(first_span) = existing_first {
            let note = fcu::DiagNote {
                file: self.file,
                span: first_span,
                message: "first code insertion point in this enclosing quote is here (mutually exclusive branches still count toward the same quote's single-hole limit)".to_string(),
            };
            let diag = self.emit_error_with_notes(
                span,
                Some(2401),
                format!(
                    "CMTT quote may contain at most one code insertion point (second hole via {kind})"
                ),
                vec![note],
            );
            return Err(ElabError::Failed(diag));
        }
        Ok(())
    }

    /// Reject reads/borrows/moves of locals declared with `undefined` before definite assignment.
    pub fn check_local_initialized(&mut self, local: LocalIdx, span: SourceSpan) -> ElabResult<()> {
        // An earlier statement failed. Never treat a recovery binding as an
        // initialized value, even while probing an overload.
        if self
            .locals
            .get(local)
            .is_some_and(|s| s.flags.contains(LocalSlotFlags::RECOVERY_ONLY))
        {
            return Err(ElabError::TransitiveFail);
        }
        if self.undo.in_speculative_probe() || !self.uninit_locals.contains(&local) {
            return Ok(());
        }
        // A captured read is executed at the splice site. Track its input
        // requirement through the same branch joins as ordinary locals.
        if let Some(slot) = self.locals.get_mut(local) {
            if slot.flags.contains(LocalSlotFlags::QUOTE_CAPTURE) {
                slot.flags.insert(LocalSlotFlags::NEEDS_INPUT);
                return Ok(());
            }
        }
        let name = self
            .locals
            .get(local)
            .and_then(|s| s.name.get())
            .map(|sym| self.pool().sym_str(sym).to_string())
            .unwrap_or_else(|| format!("local_{}", local.0));
        let diag = self.emit_error(
            span,
            Some(2269),
            format!(
                "use of uninitialized variable `{name}` (initialized with `undefined` and not definitely assigned before use)"
            ),
        );
        Err(ElabError::Failed(diag))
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
        if flags.contains(LocalSlotFlags::LEXICAL_STORAGE) {
            body_flags |= LocalFlags::LEXICAL_STORAGE;
        }
        if flags.contains(LocalSlotFlags::STACK_POOL_GUARD) {
            body_flags |= LocalFlags::STACK_POOL_GUARD;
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

    /// Alias an additional HIR local id (e.g. from a subsequent `or`-pattern alternative)
    /// to an already-allocated `LocalIdx` so all `or` branches write to the same slot.
    pub fn alias_hir_local(&mut self, hir_local: u32, existing: LocalIdx) {
        if hir_local != crate::locals::NO_HIR_LOCAL {
            let prev = self.locals.lookup_hir(hir_local);
            self.undo.push_op(UndoOp::SetHirLocal { hir_local, prev });
            self.locals.hir_to_local.insert(hir_local, existing);
        }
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
    /// on `UnitElab::occurrence_facts` (keyed by the local's current `write_version`).
    ///
    /// NOTE: Never globally assume `Formula::type_eq(slot.ty, refined_ty)` in `self.ptc` —
    /// `slot.ty` (e.g. `?*i32`) is NOT equal to `refined_ty` (e.g. `*i32`), and equating them
    /// in `ptc` would defeat `write_version` invalidation after `local` is mutated!
    pub fn refine_local_type(&mut self, local: LocalIdx, refined_ty: TypeRef) {
        let Some(slot) = self.locals.get(local).copied() else {
            return;
        };
        self.occurrence_facts.push(OccurrenceFact {
            local,
            write_version: slot.write_version,
            refined_ty,
        });
    }

    /// Mark `local` as having had its address taken (`x.ref` / pointer capture) and bump its
    /// `write_version` so subsequent pointer writes, calls, or effects invalidate any narrowed
    /// occurrence-typing facts on `local`.
    pub fn mark_local_address_taken(&mut self, local: LocalIdx) {
        if let Some(prev) = self.locals.get(local).copied() {
            let newly_taken = !prev.flags.contains(LocalSlotFlags::ADDRESS_TAKEN);
            self.undo.push_op(UndoOp::SetLocalSlot { idx: local, prev });
            if let Some(slot) = self.locals.get_mut(local) {
                slot.flags.insert(LocalSlotFlags::ADDRESS_TAKEN);
                slot.write_version = slot.write_version.wrapping_add(1);
            }
            if newly_taken {
                self.address_taken_locals.push(local);
            }
        }
    }

    /// Conservatively bump `write_version` on all address-taken locals (e.g. after a pointer
    /// write `*p = ...` or raw memory write that could alias any `&local`).
    pub fn invalidate_address_taken_locals(&mut self) {
        if self.address_taken_locals.is_empty() {
            return;
        }
        let locals: smallvec::SmallVec<[LocalIdx; 8]> = self.address_taken_locals.clone();
        for local in locals {
            self.mark_local_written(local);
        }
    }

    /// Conservatively bump `write_version` on all outer locals mutated by any enclosing
    /// effect handler arm (e.g. after an effect request or runtime call that may invoke a handler).
    pub fn invalidate_effect_mutated_locals(&mut self) {
        if self.active_effect_mutated_locals.is_empty() {
            return;
        }
        let locals: smallvec::SmallVec<[LocalIdx; 8]> = self
            .active_effect_mutated_locals
            .iter()
            .flat_map(|frame| frame.iter().copied())
            .collect();
        for local in locals {
            self.mark_local_written(local);
        }
    }

    /// Invalidate both address-taken locals and locals mutated by active enclosing effect
    /// handlers (called at runtime calls and effect requests).
    pub fn invalidate_mutable_aliases_and_effects(&mut self) {
        self.invalidate_address_taken_locals();
        self.invalidate_effect_mutated_locals();
    }

    /// Record a candidate safe by-value read of a non-`Copy` `static` (or static field).
    pub fn record_pending_static_read(&mut self, expr: ExprId, span: SourceSpan, ty: TypeRef) {
        self.pending_static_reads.push((expr, span, ty));
    }

    /// Cancel a pending static read when a place consumer (`x.ref`, `*self` auto-ref, field
    /// projection, `*self` operator) peels the `ReadPtr` without moving the value.
    pub fn cancel_pending_static_read(&mut self, expr: ExprId) {
        if let Some(pos) = self
            .pending_static_reads
            .iter()
            .rposition(|(eid, _, _)| *eid == expr)
        {
            self.pending_static_reads.swap_remove(pos);
        }
    }

    /// Emit `E2225` for any uncancelled safe by-value read of a non-`Copy` `static` item.
    pub fn flush_pending_static_reads(&mut self) -> ElabResult<()> {
        if self.pending_static_reads.is_empty() {
            return Ok(());
        }
        let reads = std::mem::take(&mut self.pending_static_reads);
        let mut first_diag = None;
        for (_, span, ty) in reads {
            let ty_str = self.format_type_ref(ty);
            let diag = self.emit_error(
                span,
                Some(2225),
                format!(
                    "cannot move out of `static` item: type `{ty_str}` does not implement `Copy`"
                ),
            );
            if first_diag.is_none() {
                first_diag = Some(diag);
            }
        }
        if let Some(diag) = first_diag {
            return Err(ElabError::Failed(diag));
        }
        Ok(())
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

    /// Format a `TermId` into human-readable Flurry syntax for diagnostics.
    pub fn format_term(&self, term: TermId) -> String {
        crate::type_display::format_term_with_scope(self.pt.fcu, &self.clause_scope, term)
    }

    /// Format a `TypeRef` into human-readable Flurry syntax for diagnostics.
    pub fn format_type_ref(&self, tr: TypeRef) -> String {
        crate::type_display::format_type_ref(self.pt.fcu, &self.clause_scope, tr)
    }

    /// Emit a committed error diagnostic directly to `Fcu::diags` (forbidden inside `Probe`!).
    pub fn emit_error(
        &mut self,
        span: SourceSpan,
        code: Option<u32>,
        message: impl Into<String>,
    ) -> DiagId {
        let id = self
            .pt
            .fcu
            .diags
            .emit(self.unit, self.file, span, Severity::Error, code, message);
        if self.had_body_error.is_none() {
            self.had_body_error = Some(id);
        }
        id
    }

    /// Emit a committed error diagnostic with secondary source labels / explanatory notes.
    pub fn emit_error_with_notes(
        &mut self,
        span: SourceSpan,
        code: Option<u32>,
        message: impl Into<String>,
        notes: Vec<fcu::DiagNote>,
    ) -> DiagId {
        let id = self.pt.fcu.diags.emit_with_notes(
            self.unit,
            self.file,
            span,
            Severity::Error,
            code,
            message,
            notes,
        );
        if self.had_body_error.is_none() {
            self.had_body_error = Some(id);
        }
        id
    }

    /// Record a recovered body error so elaboration can continue checking sibling statements
    /// and branches while still failing the unit cleanly at the end.
    pub fn record_recovered_error(&mut self, err: ElabError) {
        if let ElabError::Failed(id) = err
            && self.had_body_error.is_none()
        {
            self.had_body_error = Some(id);
        }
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
        self.attempt_snapshots.push(AttemptSnapshot {
            uninit_locals: self.uninit_locals.clone(),
            handled_effect_ops_len: self.handled_effect_ops.len(),
            active_effect_mutated_locals_len: self.active_effect_mutated_locals.len(),
            expected_return_ty: self.expected_return_ty,
        });
        UndoCheckpoint {
            log_pos: self.undo.log_pos(),
            inf_cp: self.inf.checkpoint(),
            ptc_cp: self.ptc.checkpoint(),
            body_cp: self.body.checkpoint(),
            slots_cp: self.slots.checkpoint(),
            synth_cp: self.staged_synth.checkpoint(),
            norm_cont_cp: self.norm_cont.checkpoint(),
            locals_len: self.locals.slots.len(),
            local_extras_len: self.locals.extras.len(),
            name_scopes_len: self.locals.name_scopes.len(),
            scope_depth: self.locals.scope_depth,
            next_temp: self.locals.next_temp,
            warnings_len: self.warnings.len(),
            local_impls_len: self.local_impl_overlay.checkpoint(),
            mounted_named_len: self.mounted_named_impls.checkpoint(),
            occurrence_facts_len: self.occurrence_facts.len(),
            active_refinements_len: self.active_refinements.len(),
            runtime_atoms_len: self.runtime_atoms.len(),
            address_taken_locals_len: self.address_taken_locals.len(),
            pending_static_reads_len: self.pending_static_reads.len(),
            code_store_len: self.code_store.len(),
            control_depth: self.control.len(),
            effect_depth: self.effects.len(),
            capture_depth: self.captures.len(),
            pending_exit_lengths: self.captures.last().map_or((0, 0), |f| {
                (f.pending_returns.len(), f.pending_propagations.len())
            }),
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
        self.norm_cont.rollback(cp.norm_cont_cp);

        // Replay fine-grained local mutations in strict reverse order.
        let ops: Vec<UndoOp> = self.undo.drain_rollback_ops(cp.log_pos).collect();
        for op in ops {
            match op {
                UndoOp::SetLocalSlot { idx, prev } => {
                    if idx.index() < cp.locals_len {
                        if retain_body_code {
                            // A retained branch (`if`/`match`/`when`) actually executes at runtime:
                            // preserve monotonic `write_version` bumps and `ADDRESS_TAKEN` bits so
                            // mutations or address-taking inside a branch cannot be forgotten on
                            // branch exit!
                            let cur = self.locals.slots[idx.index()];
                            let mut restored = prev;
                            if cur.write_version > restored.write_version {
                                restored.write_version = cur.write_version;
                            }
                            restored.flags |= cur.flags & LocalSlotFlags::ADDRESS_TAKEN;
                            self.locals.slots[idx.index()] = restored;
                        } else {
                            self.locals.slots[idx.index()] = prev;
                        }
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
            self.address_taken_locals
                .truncate(cp.address_taken_locals_len);
            self.pending_static_reads
                .truncate(cp.pending_static_reads_len);
            if self.code_store.len() > cp.code_store_len {
                if cp.code_store_len == 0 {
                    self.code_store.clear();
                } else {
                    let mut trimmed = CodeStore::new();
                    for idx in 0..cp.code_store_len {
                        if let Ok(entry) =
                            self.code_store.get(comptime_vm::CodeHandleId(idx as u32))
                        {
                            match entry {
                                comptime_vm::CodeWitness::Expr(frag) => {
                                    trimmed.insert_expr(std::sync::Arc::clone(frag));
                                }
                                comptime_vm::CodeWitness::Pattern(frag) => {
                                    trimmed.insert_pattern(std::sync::Arc::clone(frag));
                                }
                            }
                        }
                    }
                    self.code_store = trimmed;
                }
            }
        }
        if let Some(snap) = self.attempt_snapshots.pop() {
            if !retain_body_code {
                self.uninit_locals = snap.uninit_locals;
            }
            self.handled_effect_ops
                .truncate(snap.handled_effect_ops_len);
            self.active_effect_mutated_locals
                .truncate(snap.active_effect_mutated_locals_len);
            self.expected_return_ty = snap.expected_return_ty;
        }
        self.locals.name_scopes.truncate(cp.name_scopes_len);
        self.locals.scope_depth = cp.scope_depth;
        self.locals.next_temp = cp.next_temp;
        self.warnings.truncate(cp.warnings_len);
        self.local_impl_overlay.rollback(cp.local_impls_len);
        self.mounted_named_impls.rollback(cp.mounted_named_len);
        self.occurrence_facts.truncate(cp.occurrence_facts_len);
        if self.active_refinements.len() > cp.active_refinements_len {
            let record_exited = cp.prev_probe_depth == 0 && !self.undo.in_speculative_probe();
            for origin in self.active_refinements.drain(cp.active_refinements_len..) {
                if record_exited && origin.eq_branch && !self.exited_refinements.contains(&origin) {
                    self.exited_refinements.push(origin);
                }
            }
        }
        self.runtime_atoms.truncate(cp.runtime_atoms_len);
        self.control.truncate(cp.control_depth);
        self.effects.truncate(cp.effect_depth);
        self.captures.truncate(cp.capture_depth);
        // Branch-local inference can roll back while keeping its emitted
        // code. Exit constraints have the lifetime of that code.
        if !retain_body_code && let Some(frame) = self.captures.last_mut() {
            frame.pending_returns.truncate(cp.pending_exit_lengths.0);
            frame
                .pending_propagations
                .truncate(cp.pending_exit_lengths.1);
        }
        self.modal = cp.modal_snapshot;
        self.undo.restore_mode(cp.prev_mode, cp.prev_probe_depth);
    }

    /// Commit an attempt checkpoint (0 cycles on `inf`/`ptc`/`body`/`slots`/`synth`).
    pub fn commit_attempt(&mut self, cp: UndoCheckpoint) {
        self.attempt_snapshots.pop();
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

    // ── Normalization Continuation (`GoalQueue`/`WaitTicket`) & Freeze Validation ──

    /// Determine this unit's freeze-boundary [`ResidualMode`] from its modal flags and phase
    /// (`docs/compilation/staging-and-freezing.md`, `docs/comptime/normalization-and-instantiation.md`).
    #[inline]
    pub fn residual_mode(&self) -> ResidualMode {
        if self.modal.contains(UnitModalFlags::IN_COMPTIME) {
            ResidualMode::Loose
        } else if self.modal.contains(UnitModalFlags::IN_QUOTE)
            || self.modal.contains(UnitModalFlags::ALLOW_OPEN_DEFER)
        {
            ResidualMode::Defer
        } else {
            ResidualMode::Ordinary
        }
    }

    /// Returns `true` if this unit is parameterized over stable definition-side binders
    /// (`clause_scope`, `ENV_PARAM`, or `COMPTIME` function parameters).
    #[inline]
    pub fn has_parametric_binders(&self) -> bool {
        !self.clause_scope.is_empty()
            || self.locals.slots.iter().any(|s| {
                s.flags
                    .intersects(LocalSlotFlags::ENV_PARAM | LocalSlotFlags::COMPTIME)
            })
    }

    /// Record a deferred/staged residual for freeze-boundary validation.
    #[inline]
    pub fn record_residual(&mut self, residual: DeferredResidual) {
        self.norm_cont.record_residual(residual);
    }

    /// Poll all `MetaId`s currently watched by live [`crate::norm_cont::WaitTicket`]s in
    /// `self.norm_cont.queue`, forwarding meta-to-meta union-find merges and waking goals whose
    /// watched `InferVar`s have been bound!
    ///
    /// Cost is strictly `O(|watched_metas|)` — 0 ns when no tickets are waiting.
    pub fn poll_watched_metas(&mut self) {
        let watched = self.norm_cont.queue.watched_metas();
        if watched.is_empty() {
            return;
        }
        let pool = &self.pt.fcu.pool;
        let tid = self.pt.tid;
        for meta in watched {
            if let Some(target) = self.inf.assigned(meta) {
                match self.inf.term(target) {
                    InferTerm::Meta(other) if other != meta => {
                        self.norm_cont.queue.forward_meta_watcher(meta, other);
                        if self.inf.freeze(pool, tid, target).is_ok() {
                            self.norm_cont
                                .queue
                                .notify_key_updated(WaitKey::InferVar(other));
                        }
                    }
                    _ => {
                        if let Ok(tr) = self.inf.freeze(pool, tid, target) {
                            self.norm_cont
                                .queue
                                .publish_value(WaitKey::InferVar(meta), tr.core);
                        } else {
                            // Progressed structurally (e.g., to `Instantiate`) even if nested metas remain.
                            self.norm_cont
                                .queue
                                .notify_key_updated(WaitKey::InferVar(meta));
                        }
                    }
                }
            }
        }
    }

    /// Attempt to answer a [`HostRequest`] immediately from this unit's live `InferenceArena`,
    /// `GoalQueue::resolved_values`, or `LocalTable`. Returns `None` if the dependency is still
    /// unresolved and must park on a [`crate::norm_cont::WaitTicket`].
    pub fn resolve_host_reply(&self, request: &HostRequest) -> Option<HostReply> {
        resolve_host_reply_parts(
            self.pool(),
            self.tid(),
            &self.inf,
            &self.norm_cont,
            &self.locals,
            request,
        )
    }

    /// Evaluate a comptime `BodyIr` in suspendable continuation mode.
    ///
    /// - If execution finishes immediately, returns `Ok(Ok(term))` (and publishes `term` to all
    ///   `produces` keys and `result_slot`).
    /// - If execution suspends on an unresolved [`HostRequest`], parks a
    ///   [`DeferredGoalKind::SuspendedComptime`] with a lossless [`crate::norm_cont::WaitTicket`]
    ///   in `self.norm_cont.queue` and returns `Ok(Err(goal_id))` — preserving all prefix side
    ///   effects and `ComptimeSlots` without re-execution!
    #[allow(clippy::too_many_arguments)]
    pub fn eval_comptime_body_or_park(
        &mut self,
        exec: &FcuElabExecutor,
        body: &Arc<BodyIr>,
        args: &[VmVal],
        source_order: u32,
        span: SourceSpan,
        produces: SmallVec<[WaitKey; 2]>,
        result_slot: Option<LocalIdx>,
    ) -> VmResult<Result<TermId, GoalId>> {
        let mut vm_diags: Vec<EmittedDiagnostic> = Vec::new();
        let outcome = {
            let mut host = UnitComptimeHost {
                inner: FcuComptimeHost::with_services(self.pt, exec, &exec.comptime_services),
                inf: &self.inf,
                norm_cont: &self.norm_cont,
                locals: &self.locals,
            };
            let mut vm = ComptimeVm::new(
                &mut host,
                self.unit,
                VmBudget::default(),
                &mut self.staged_synth,
                &mut vm_diags,
            );
            vm.eval_body_step(body, args)
        };
        flush_vm_diagnostics(self.pt.fcu, self.unit, self.file, span, vm_diags);
        match outcome? {
            VmStepOutcome::Completed(term) => {
                if let Some(slot) = result_slot {
                    self.locals.extra_mut(slot).comptime_const_val = Some(term);
                    self.norm_cont
                        .queue
                        .publish_value(WaitKey::LocalSlot(slot), term);
                }
                for key in produces {
                    self.norm_cont.queue.publish_value(key, term);
                }
                Ok(Ok(term))
            }
            VmStepOutcome::Suspended { frame, request } => {
                let key = WaitKey::from_host_request(&request);
                let obs_gen = self.norm_cont.queue.observe_generation(key);
                let (gid, _ticket) = self.norm_cont.queue.spawn_parked(
                    source_order,
                    span,
                    produces,
                    key,
                    obs_gen,
                    DeferredGoalKind::SuspendedComptime {
                        frame: Some(frame),
                        request,
                        result_slot,
                        completed_term: None,
                    },
                );
                Ok(Err(gid))
            }
        }
    }

    /// Drive all ready [`DeferredGoalKind::SuspendedComptime`] goals in `self.norm_cont.queue`
    /// to fixed-point, waking downstream goals as each suspended comptime frame completes!
    pub fn drive_comptime_continuations(
        &mut self,
        exec: &FcuElabExecutor,
    ) -> Result<u32, GoalStallReason> {
        let mut run = 0u32;
        loop {
            self.poll_watched_metas();
            let Some(gid) = self.norm_cont.queue.pop_ready() else {
                break;
            };
            if self.norm_cont.queue.steps_executed >= self.norm_cont.queue.max_steps {
                let span = self
                    .norm_cont
                    .queue
                    .goal(gid)
                    .map_or(SourceSpan::DUMMY, |g| g.span);
                return Err(GoalStallReason::BudgetExhausted {
                    steps: self.norm_cont.queue.steps_executed,
                    remaining_goals: self.norm_cont.queue.live_goal_count(),
                    span,
                });
            }
            self.norm_cont.queue.steps_executed =
                self.norm_cont.queue.steps_executed.saturating_add(1);
            run = run.saturating_add(1);

            let (frame_opt, req, result_slot, span) = {
                let Some(g) = self.norm_cont.queue.goal_mut(gid) else {
                    continue;
                };
                match &mut g.kind {
                    DeferredGoalKind::SuspendedComptime {
                        frame,
                        request,
                        result_slot,
                        ..
                    } => (frame.take(), request.clone(), *result_slot, g.span),
                    _ => {
                        // Leave non-comptime goals for their owning call/elab driver.
                        let keys = g.waiting_on.clone();
                        let obs: SmallVec<[(WaitKey, u64); 4]> = keys
                            .iter()
                            .map(|&k| (k, self.norm_cont.queue.observe_generation(k)))
                            .collect();
                        if !obs.is_empty() {
                            self.norm_cont.queue.park_on_many(gid, &obs);
                        } else if let Some(gm) = self.norm_cont.queue.goal_mut(gid) {
                            gm.state = GoalState::Waiting;
                        }
                        continue;
                    }
                }
            };

            let Some(frame) = frame_opt else {
                self.norm_cont.queue.mark_completed(gid);
                continue;
            };

            let Some(reply) = self.resolve_host_reply(&req) else {
                // Dependency not yet concrete (e.g. structural partial progress) — re-park cleanly!
                let key = WaitKey::from_host_request(&req);
                let obs_gen = self.norm_cont.queue.observe_generation(key);
                if let Some(g) = self.norm_cont.queue.goal_mut(gid) {
                    if let DeferredGoalKind::SuspendedComptime { frame: slot, .. } = &mut g.kind {
                        *slot = Some(frame);
                    }
                    g.waiting_on.clear();
                }
                self.norm_cont.queue.park_on(gid, key, obs_gen);
                continue;
            };

            let mut vm_diags: Vec<EmittedDiagnostic> = Vec::new();
            let outcome = {
                let mut host = UnitComptimeHost {
                    inner: FcuComptimeHost::with_services(self.pt, exec, &exec.comptime_services),
                    inf: &self.inf,
                    norm_cont: &self.norm_cont,
                    locals: &self.locals,
                };
                let mut vm = ComptimeVm::new(
                    &mut host,
                    self.unit,
                    VmBudget::default(),
                    &mut self.staged_synth,
                    &mut vm_diags,
                );
                vm.resume_step(frame, reply)
            };
            flush_vm_diagnostics(self.pt.fcu, self.unit, self.file, span, vm_diags);

            match outcome {
                Ok(VmStepOutcome::Completed(term)) => {
                    if let Some(slot) = result_slot {
                        self.locals.extra_mut(slot).comptime_const_val = Some(term);
                        self.norm_cont
                            .queue
                            .publish_value(WaitKey::LocalSlot(slot), term);
                    }
                    let produces = {
                        let g = self.norm_cont.queue.goal_mut(gid).expect("goal exists");
                        if let DeferredGoalKind::SuspendedComptime { completed_term, .. } =
                            &mut g.kind
                        {
                            *completed_term = Some(term);
                        }
                        g.produces.clone()
                    };
                    for pk in produces {
                        self.norm_cont.queue.publish_value(pk, term);
                    }
                    self.norm_cont.queue.mark_completed(gid);
                }
                Ok(VmStepOutcome::Suspended {
                    frame: next_frame,
                    request: next_req,
                }) => {
                    let key = WaitKey::from_host_request(&next_req);
                    let obs_gen = self.norm_cont.queue.observe_generation(key);
                    if let Some(g) = self.norm_cont.queue.goal_mut(gid) {
                        if let DeferredGoalKind::SuspendedComptime {
                            frame: fslot,
                            request: rslot,
                            ..
                        } = &mut g.kind
                        {
                            *fslot = Some(next_frame);
                            *rslot = next_req;
                        }
                        g.waiting_on.clear();
                    }
                    self.norm_cont.queue.park_on(gid, key, obs_gen);
                }
                Err(vm_err) => {
                    let err_msg = crate::type_display::format_vm_error(self.pt.fcu, &vm_err);
                    let diag = self.emit_error(
                        span,
                        Some(2510),
                        format!("resumed comptime continuation failed: {err_msg}"),
                    );
                    self.norm_cont.queue.mark_failed(gid, Some(diag));
                }
            }
        }
        Ok(run)
    }

    /// Run freeze-boundary validation (`docs/compilation/staging-and-freezing.md`):
    /// 1. Ensures ZERO unresolved `WaitTicket`s / stalled goals remain in `self.norm_cont.queue`.
    /// 2. Freezes any remaining `LocalSlot::infer_ty` and validates ZERO active/cyclic `MetaId`s
    ///    leak past the unit freeze boundary into `SemanticPool` or `BodyIr`.
    /// 3. Validates all recorded `DeferredResidual`s against `mode` (`Ordinary` vs `Loose` vs `Defer`).
    pub fn validate_freeze_boundary(
        &mut self,
        mode: ResidualMode,
    ) -> Result<(), Vec<ResidualViolation>> {
        let mut violations = Vec::new();

        // 1. Check `GoalQueue` for stalled / cyclic / producer-failed wait tickets.
        for stall in self.norm_cont.queue.diagnose_stalls() {
            violations.push(ResidualViolation::StalledGoal(stall));
        }

        // 2. Finalize or reject any active `InferVar`s on local slots.
        let slot_count = self.locals.slots.len();
        for idx in 0..slot_count {
            let raw_inf = self.locals.slots[idx].infer_ty;
            if raw_inf != NO_INFER_TY {
                let loc = LocalIdx(idx as u32);
                match self.freeze_infer(InferTermId(raw_inf)) {
                    Ok(frozen) => {
                        self.locals.slots[idx].ty = frozen;
                        self.locals.slots[idx].infer_ty = NO_INFER_TY;
                    }
                    Err(InferenceError::Unresolved(meta)) => {
                        violations.push(ResidualViolation::ActiveInferVar {
                            meta,
                            local: Some(loc),
                            span: SourceSpan::DUMMY,
                        });
                    }
                    Err(InferenceError::Cycle(meta)) => {
                        violations.push(ResidualViolation::CyclicInferVar {
                            meta,
                            local: Some(loc),
                            span: SourceSpan::DUMMY,
                        });
                    }
                    Err(
                        InferenceError::SortMismatch { meta, .. }
                        | InferenceError::AlreadyAssigned(meta),
                    ) => {
                        violations.push(ResidualViolation::ActiveInferVar {
                            meta,
                            local: Some(loc),
                            span: SourceSpan::DUMMY,
                        });
                    }
                }
            }
        }

        // 3. Validate explicitly tracked `InferTermId`s.
        for &(infer_term, span) in &self.norm_cont.tracked_infers {
            match self.freeze_infer(infer_term) {
                Ok(_) => {}
                Err(InferenceError::Unresolved(meta)) => {
                    violations.push(ResidualViolation::ActiveInferVar {
                        meta,
                        local: None,
                        span,
                    });
                }
                Err(InferenceError::Cycle(meta)) => {
                    violations.push(ResidualViolation::CyclicInferVar {
                        meta,
                        local: None,
                        span,
                    });
                }
                Err(
                    InferenceError::SortMismatch { meta, .. }
                    | InferenceError::AlreadyAssigned(meta),
                ) => {
                    violations.push(ResidualViolation::ActiveInferVar {
                        meta,
                        local: None,
                        span,
                    });
                }
            }
        }

        // 4. Validate `Ordinary` vs `Loose` / `Defer` residuals.
        let has_param = self.has_parametric_binders();
        self.norm_cont
            .validate_residuals(self.pool(), mode, has_param, &mut violations);

        if violations.is_empty() {
            Ok(())
        } else {
            Err(violations)
        }
    }

    /// Run [`Self::validate_freeze_boundary`] with this unit's inferred [`ResidualMode`], emitting
    /// structured diagnostics into `Fcu::diags` on any violation.
    pub fn validate_and_emit_freeze_boundary(&mut self) -> ElabResult<()> {
        self.flush_pending_static_reads()?;
        let mode = self.residual_mode();
        match self.validate_freeze_boundary(mode) {
            Ok(()) => Ok(()),
            Err(violations) => {
                let mut first_diag = None;
                for v in violations {
                    let diag = self.emit_error(v.span(), Some(2511), format!("{v}"));
                    if first_diag.is_none() {
                        first_diag = Some(diag);
                    }
                }
                Err(ElabError::Failed(first_diag.unwrap_or(DiagId(0))))
            }
        }
    }
}

/// Resolve a [`HostRequest`] directly from disjoint read-only unit state (`InferenceArena`,
/// `NormContState`, `LocalTable`) without borrowing `&UnitElab`.
fn resolve_host_reply_parts(
    pool: &SemanticPool,
    tid: ThreadId,
    inf: &InferenceArena<'_>,
    norm_cont: &NormContState,
    locals: &LocalTable,
    request: &HostRequest,
) -> Option<HostReply> {
    let key = WaitKey::from_host_request(request);
    if let Some(diag) = norm_cont.queue.failed_producer(key) {
        return Some(HostReply::Failed(VmError::HostError(format!(
            "upstream producer for {key} failed (diag #{})",
            diag.0
        ))));
    }
    if let Some(term) = norm_cont.queue.resolved_value(key) {
        return Some(HostReply::Term(term));
    }
    match *request {
        HostRequest::ResolveInferVar { meta } => {
            let target = inf.assigned(meta)?;
            let frozen = fcu_tyres::freeze_type_ref(inf, pool, tid, target).ok()?;
            Some(HostReply::Term(frozen.core))
        }
        HostRequest::ResolveLocalValue { local } => {
            if let Some(val) = locals.extra(local).and_then(|ex| ex.comptime_const_val) {
                return Some(HostReply::Term(val));
            }
            let slot = locals.get(local)?;
            if slot.infer_ty != NO_INFER_TY {
                let frozen =
                    fcu_tyres::freeze_type_ref(inf, pool, tid, InferTermId(slot.infer_ty)).ok()?;
                return Some(HostReply::Term(frozen.core));
            }
            if slot.ty.core != TermId::ANY_TYPE {
                Some(HostReply::Term(slot.ty.core))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Unit-local [`ComptimeHost`] wrapper over [`FcuComptimeHost`] that immediately satisfies
/// already-resolved [`HostRequest`]s from `UnitElab` and suspends cleanly on unresolved ones!
struct UnitComptimeHost<'a, 'pt, 'fcu, 'bump> {
    inner: FcuComptimeHost<'pt, 'fcu, FcuElabExecutor>,
    inf: &'a InferenceArena<'bump>,
    norm_cont: &'a NormContState,
    locals: &'a LocalTable,
}

impl ComptimeHost for UnitComptimeHost<'_, '_, '_, '_> {
    #[inline]
    fn pool(&self) -> &SemanticPool {
        self.inner.pool()
    }

    #[inline]
    fn tid(&self) -> ThreadId {
        self.inner.tid()
    }

    #[inline]
    fn fcu(&self) -> Option<&fcu::Fcu> {
        self.inner.fcu()
    }

    #[inline]
    fn target_data(&self) -> semantic_pool::TargetData {
        self.inner.target_data()
    }

    #[inline]
    fn record_dep(&mut self, dependee: fcu::Dependee) {
        self.inner.record_dep(dependee);
    }

    fn ensure_decl_meta(&mut self, decl: DeclId) -> VmResult<fcu::DeclMeta> {
        self.inner.ensure_decl_meta(decl)
    }

    fn ensure_decl_sig(&mut self, decl: DeclId) -> VmResult<fcu::DeclSigData> {
        self.inner.ensure_decl_sig(decl)
    }

    fn normalize_projection(&mut self, term: TermId) -> VmResult<TermId> {
        self.inner.normalize_projection(term)
    }

    fn form_nominal_type(
        &mut self,
        decl: DeclId,
        inputs: &[fcu::NominalInput],
    ) -> VmResult<TermId> {
        self.inner.form_nominal_type(decl, inputs)
    }

    fn ensure_decl_attrs(&mut self, decl: DeclId) -> VmResult<fcu::DeclAttrBits> {
        self.inner.ensure_decl_attrs(decl)
    }

    fn ensure_comptime_body(&mut self, decl: DeclId) -> VmResult<Arc<BodyIr>> {
        self.inner.ensure_comptime_body(decl)
    }

    fn ensure_specialized_comptime_body(
        &mut self,
        decl: DeclId,
        type_args: &[TermId],
    ) -> VmResult<Option<Arc<BodyIr>>> {
        self.inner.ensure_specialized_comptime_body(decl, type_args)
    }

    fn ensure_const_val(&mut self, decl: DeclId) -> VmResult<fcu::ConstValData> {
        self.inner.ensure_const_val(decl)
    }

    fn ensure_nominal_header(&mut self, decl: DeclId) -> VmResult<fcu::NominalHeaderData> {
        self.inner.ensure_nominal_header(decl)
    }

    fn ensure_nominal_layout(&mut self, decl: DeclId) -> VmResult<fcu::NominalLayoutData> {
        self.inner.ensure_nominal_layout(decl)
    }

    fn ensure_alias_def(&mut self, decl: DeclId) -> VmResult<fcu::AliasDefData> {
        self.inner.ensure_alias_def(decl)
    }

    fn ensure_trait_header(&mut self, decl: DeclId) -> VmResult<fcu::TraitHeaderData> {
        self.inner.ensure_trait_header(decl)
    }

    fn ensure_impl_bucket(&mut self, trait_id: DeclId, head: TypeHeadKey) -> VmResult<Vec<DeclId>> {
        self.inner.ensure_impl_bucket(trait_id, head)
    }

    fn ensure_impl_header(&mut self, impl_decl: DeclId) -> VmResult<fcu::ImplHeaderData> {
        self.inner.ensure_impl_header(impl_decl)
    }

    fn ensure_trait_assoc(&mut self, decl: DeclId) -> VmResult<fcu::AssociatedRecipeData> {
        self.inner.ensure_trait_assoc(decl)
    }

    fn ensure_fn_verify(&mut self, decl: DeclId) -> VmResult<fcu::FnVerificationSummary> {
        self.inner.ensure_fn_verify(decl)
    }

    fn ensure_code_generator(&mut self, decl: DeclId) -> VmResult<fcu::GeneratorData> {
        self.inner.ensure_code_generator(decl)
    }

    fn ensure_pattern_generator(&mut self, decl: DeclId) -> VmResult<fcu::GeneratorData> {
        self.inner.ensure_pattern_generator(decl)
    }

    fn decl_path(&self, decl: DeclId) -> Option<String> {
        self.inner.decl_path(decl)
    }

    fn package_metadata(&self, pkg: PackageId) -> Option<(String, String)> {
        self.inner.package_metadata(pkg)
    }

    fn source_file_path(&self, file: FileId) -> Option<String> {
        self.inner.source_file_path(file)
    }

    fn decl_reflection_span(&self, decl: DeclId) -> Option<(FileId, SourceSpan)> {
        self.inner.decl_reflection_span(decl)
    }

    fn member_spans(&self, decl: DeclId) -> Option<Vec<(FileId, SourceSpan)>> {
        self.inner.member_spans(decl)
    }

    fn enum_variant_field_spans(&self, decl: DeclId) -> Option<Vec<Vec<(FileId, SourceSpan)>>> {
        self.inner.enum_variant_field_spans(decl)
    }

    fn set_runtime_invoke_sandbox(&mut self, enabled: bool) {
        self.inner.set_runtime_invoke_sandbox(enabled);
    }

    fn decl_code_hash(&mut self, decl: DeclId) -> [u8; 32] {
        self.inner.decl_code_hash(decl)
    }

    fn global_runtime_digest(&self, origin: semantic_pool::GlobalRuntimeId) -> Option<[u8; 32]> {
        self.inner.global_runtime_digest(origin)
    }

    fn jit_engine(&self) -> Option<&comptime_vm::ComptimeJitEngine> {
        self.inner.jit_engine()
    }

    fn normal_form_role(&mut self, head: DeclId) -> Option<semantic_pool::NormalFormRole> {
        self.inner.normal_form_role(head)
    }

    fn has_option_case_impl(&mut self, ty: TermId) -> bool {
        self.inner.has_option_case_impl(ty)
    }

    fn decl_attr_object(&self, decl: DeclId) -> Option<TermId> {
        self.inner.decl_attr_object(decl)
    }

    fn member_attr_objects(&self, decl: DeclId) -> Option<Vec<TermId>> {
        self.inner.member_attr_objects(decl)
    }

    fn member_default_values(&self, decl: DeclId) -> Option<Vec<Option<TermId>>> {
        self.inner.member_default_values(decl)
    }

    fn read_build_config(&mut self, pkg: PackageId, key: SymId) -> Option<SymId> {
        self.inner.read_build_config(pkg, key)
    }

    fn bytecode_cache(&self) -> Option<&comptime_vm::BytecodeCache> {
        self.inner.bytecode_cache()
    }

    fn memo_dep_store(&self) -> Option<&comptime_vm::MemoDepStore> {
        self.inner.memo_dep_store()
    }

    fn observe_host_request(&mut self, request: &HostRequest) -> HostObserve {
        if let Some(reply) = resolve_host_reply_parts(
            self.inner.pool(),
            self.inner.tid(),
            self.inf,
            self.norm_cont,
            self.locals,
            request,
        ) {
            HostObserve::Ready(reply)
        } else {
            HostObserve::Suspend(request.clone())
        }
    }
}

/// Forward comptime VM diagnostics (`emit_diagnostic`) into `Fcu::diags`, honoring
/// each diagnostic's explicit `SourceRange` when present and falling back to
/// `fallback_span` otherwise. Returns the first emitted error `DiagId`, if any.
pub(crate) fn flush_vm_diagnostics(
    fcu: &fcu::Fcu,
    unit: AnalUnit,
    file: FileId,
    fallback_span: SourceSpan,
    diags: Vec<comptime_vm::EmittedDiagnostic>,
) -> Option<fcu::DiagId> {
    let mut first_err: Option<fcu::DiagId> = None;
    for d in diags {
        let sev = match d.severity {
            comptime_vm::DiagnosticSeverity::Error => Severity::Error,
            comptime_vm::DiagnosticSeverity::Warning => Severity::Warning,
            comptime_vm::DiagnosticSeverity::Note => Severity::Note,
        };
        let diag_span = if d.span != body_ir::SourceRange::DUMMY
            && (d.span.start > 0 || d.span.end > 0)
            && d.span.start <= d.span.end
        {
            SourceSpan::new(d.span.start, d.span.end)
        } else {
            fallback_span
        };
        let id = fcu.diags.emit(unit, file, diag_span, sev, None, d.message);
        if sev == Severity::Error && first_err.is_none() {
            first_err = Some(id);
        }
    }
    first_err
}
