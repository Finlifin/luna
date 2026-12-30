//! Sub-Verifier 1 — Affine `Once`, Move/Borrow Checking & `CleanupPlan` (`04-downstream-no-package.md` §2.3).
//!
//! Tracks local initialization, moves, partial field moves, read/mut borrows, `Copy` vs affine
//! `Once` types, control-flow join states (`If`, `Match`, `Loop`, `Break`, `Continue`, `Return`,
//! error & algebraic effect exits), dynamic drop flags, and compact `CleanupSite` + `DropGlue(TermId)`
//! emission directly into `FnVerificationSummary::cleanup_sites`.

mod linear_coverage;

use body_ir::{BodyIrRef, ErrorConversion, ExprId, ExprView, LocalFlags, LocalIdx, PatId, PatView};
use fcu::{
    AnalUnit, DiagId, FileId, MemoryEffect, PerThread, PurityTier, Severity, SourceSpan, TermId,
    VerifyFlags,
};
use smallvec::SmallVec;
use std::rc::Rc;

use crate::codec::{
    AffineParamDisposition, CleanupAction, CleanupSite, FootprintEntry, ParamContractEntry,
    PointerParamAttrs, diag_code, join_memory_effect, join_purity_tier,
};
use crate::provider::{CalleeOracle, VerifyBodyProvider, type_is_pointer};

/// Keep the cleanup responsible for a lost guarantee. A single Drop
/// implementation can be shared by several different enclosing values.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DropEffectOrigin {
    pub ty: TermId,
    pub site: Option<(LocalIdx, ExprId)>,
}

/// `EnvParam` footprint from an implicit `Drop.drop(*self)` that must be relocated
/// through `component_ty`'s runtime-environment bindings in `verify_memory_effects`.
#[derive(Clone, Debug)]
pub struct DropEnvFootprint {
    pub footprint: FootprintEntry,
    pub component_ty: TermId,
    pub root_ty: TermId,
    pub drop_site: Option<(LocalIdx, ExprId)>,
}

/// Output produced by Sub-Verifier 1 (`affine_cleanup`).
#[derive(Clone, Debug)]
pub struct AffineCleanupOutput {
    pub(crate) proven_copy_rigids: SmallVec<[TermId; 4]>,
    pub cleanup_sites: Vec<CleanupSite>,
    pub drop_glue_roots: Vec<TermId>,
    /// Retain receiver effects from this iteration of the cleanup graph.
    pub drop_receivers: rustc_hash::FxHashMap<TermId, PointerParamAttrs>,
    /// A partial parent cleanup invokes only the user method. Remaining
    /// fields have their own independent cleanup sites.
    pub direct_receivers: rustc_hash::FxHashMap<TermId, PointerParamAttrs>,
    /// Ordinary scope exit, early return and overwrite cleanup run on the
    /// caller's stack. Only abandoned continuations unwind on the outer stack.
    pub drop_stack_bound: fcu::StackBoundKind,
    pub drop_max_stack_bytes: u32,
    pub param_contracts: Vec<ParamContractEntry>,
    /// Aggregated memory effect contributed by implicit `DropGlue(TermId)` invocations.
    pub drop_memory_effect: MemoryEffect,
    /// Aggregated purity tier ceiling contributed by implicit `DropGlue(TermId)` invocations.
    pub drop_purity_tier: PurityTier,
    /// Aggregated flags contributed by implicit `DropGlue` (e.g. clearing `NO_FREE`, `NO_SYNC`,
    /// `NO_TRAP_OR_UNWIND`, setting `MAY_ABORT_OOM`, `HAS_TEXT_PROVENANCE`).
    pub(crate) free_drop: Option<DropEffectOrigin>,
    pub(crate) sync_drop: Option<DropEffectOrigin>,
    pub drop_clears_no_trap: bool,
    pub drop_clears_terminates: bool,
    pub drop_may_abort_oom: bool,
    pub drop_has_text_provenance: bool,
    pub drop_footprints: Vec<FootprintEntry>,
    /// Diagnostic provenance for implicit `DropGlue` footprints: `(entry, dropped_ty, local_drop_site)`.
    pub drop_footprint_sources: Vec<(FootprintEntry, TermId, Option<(LocalIdx, ExprId)>)>,
    /// `EnvParam` footprints from `Drop.drop(*self)` pending caller-env relocation.
    pub drop_env_footprints: Vec<DropEnvFootprint>,
    /// First implicit `DropGlue` whose purity tier falls below P4 (for precise `E7501` spans).
    pub impure_drop_site: Option<(TermId, Option<(LocalIdx, ExprId)>)>,
    /// True iff at least one live droppable local spans an effect request, effect handle, or
    /// potentially unwinding/suspending call (gates OSDCU `DropNode` + cold thunk generation).
    pub has_drop_across_unwind_point: bool,
    /// A discarded value may require glue outside any local cleanup site,
    /// even if its type also occurs in a scheduled exit cleanup.
    pub has_implicit_drop: bool,
    pub first_error: Option<DiagId>,
}

impl Default for AffineCleanupOutput {
    fn default() -> Self {
        Self {
            proven_copy_rigids: SmallVec::new(),
            cleanup_sites: Vec::new(),
            drop_glue_roots: Vec::new(),
            drop_receivers: Default::default(),
            direct_receivers: Default::default(),
            drop_stack_bound: fcu::StackBoundKind::ExactBounded,
            drop_max_stack_bytes: 0,
            param_contracts: Vec::new(),
            drop_memory_effect: MemoryEffect::None,
            drop_purity_tier: PurityTier::P5,
            free_drop: None,
            sync_drop: None,
            drop_clears_no_trap: false,
            drop_clears_terminates: false,
            drop_may_abort_oom: false,
            drop_has_text_provenance: false,
            drop_footprints: Vec::new(),
            drop_footprint_sources: Vec::new(),
            drop_env_footprints: Vec::new(),
            impure_drop_site: None,
            has_drop_across_unwind_point: false,
            has_implicit_drop: false,
            first_error: None,
        }
    }
}

impl std::fmt::Display for AffineCleanupOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "(affine-cleanup :sites {} :drop-roots {} :drop-purity {:?} :err {})",
            self.cleanup_sites.len(),
            self.drop_glue_roots.len(),
            self.drop_purity_tier,
            self.first_error.is_some()
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum InitState {
    Uninitialized,
    Live,
    Moved {
        move_expr: ExprId,
    },
    MaybeMoved {
        move_expr: ExprId,
    },
    PartialMoved {
        moved_fields: SmallVec<[u32; 4]>,
        /// Issue 0026 (D26-A): fields moved on SOME but not all control-flow paths; require
        /// per-field dynamic drop flags (`SetDropFlag`/`ClearDropFlag`/`DropConditional` with
        /// `field_index = Some(fi)`).
        maybe_moved_fields: SmallVec<[(u32, ExprId); 4]>,
        first_move: ExprId,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BorrowTarget {
    owner: LocalIdx,
    is_mut: bool,
    field: Option<u32>,
}

/// A product owns the loans of its fields, including repeated loans of
/// one owner. Keep their paths so a projected pointer can outlive the
/// aggregate without pinning unrelated siblings.
#[derive(Clone, Debug, PartialEq, Eq)]
enum BorrowedValue {
    Direct(BorrowTarget),
    Fields(std::sync::Arc<[(u32, BorrowedValue)]>),
}

impl BorrowedValue {
    fn each(&self, visit: &mut impl FnMut(BorrowTarget)) {
        match self {
            Self::Direct(slot) => visit(*slot),
            Self::Fields(items) => {
                for (_, item) in items.iter() {
                    item.each(visit);
                }
            }
        }
    }

    fn project(&self, steps: &[Option<u32>]) -> Option<Self> {
        let mut item = self;
        for index in steps {
            let Self::Fields(fields) = item else {
                return None;
            };
            let Some(index) = index else {
                // Keep every possible target for an unresolved field.
                return Some(item.clone());
            };
            item = &fields.iter().find(|(i, _)| i == index)?.1;
        }
        Some(item.clone())
    }
}

impl From<BorrowTarget> for BorrowedValue {
    fn from(value: BorrowTarget) -> Self {
        Self::Direct(value)
    }
}

/// Cold per-local tracking vectors allocated only when a local participates in partial field
/// moves, deferred multi-path drop flags, or field-granular borrows. A detached
/// local page copies these vectors only for the few rows that need them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct LocalTrackExtra {
    /// Moves merged before a live predecessor required a dynamic flag.
    /// The diagnostic move_expr alone cannot describe every path.
    pending_moves: SmallVec<[ExprId; 2]>,
    /// Per-field move expressions `(field_index, move_expr)` recorded for conditional partial
    /// move drop-flag emission (Issue 0026 D26-A).
    field_move_exprs: SmallVec<[(u32, ExprId); 4]>,
    /// Field indices for which per-field dynamic drop flags have been emitted.
    field_drop_flags_emitted: SmallVec<[u32; 4]>,
    borrowed_fields: SmallVec<[u32; 4]>,
    /// Outer locals pinned by this local's runtime-dependent `TypeRef.env` (`HAS_LOCAL`,
    /// e.g. custom allocator `a.ref` in `Box<T, .allocator = a.ref>`; Issue 0190).
    env_borrows: SmallVec<[LocalIdx; 2]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LocalTrack {
    state: InitState,
    init_expr: Option<ExprId>,
    drop_flag_emitted: bool,
    /// True iff this local was observed live across a potential unwind/suspend point (OSDCU).
    live_across_unwind: bool,
    shared_borrows: u16,
    mut_borrows: u16,
    whole_borrows: u16,
    last_borrow_expr: ExprId,
    /// Active loans held directly by this local or by its fields.
    holds_borrow: Option<BorrowedValue>,
    /// True if this local holds a one-shot (`FnOnce`-like) closure that consumes an affine capture.
    is_oneshot_closure: bool,
    /// True if this local is statically proven to hold a repeatable callable (e.g. non-consuming closure literal,
    /// plain function, `requires repeatable(p)`, or `refines { repeatable(itself) }`).
    is_proven_repeatable_closure: bool,
    /// True if this local holds a closure that captures a `Linear` value (must be called once).
    is_linear_closure: bool,
    /// All alternatives still possible for this value lack a linear payload.
    /// This refines the obligation, not ownership or readability of the local.
    linear_payload_absent: bool,
    /// True iff this local is statically proven to hold an owned by-value `dyn Trait` constructed
    /// via `ExprView::DynCast { by_pointer: false }` (and NOT a borrowed `x.ref.dyn(Trait)` view
    /// or non-owning parameter/field/return; Issue 0152).
    is_owned_dyn: bool,
    /// Saturated count of invocations on this local when called as a callable parameter (`>= 2` => multi-call).
    callable_invocations: u8,
    /// Parameter slot that supplied this callable value (for tracking aliases like `let g = f`).
    callable_origin_param: Option<u32>,
    extra: Option<Box<LocalTrackExtra>>,
}

impl Default for LocalTrack {
    fn default() -> Self {
        Self {
            state: InitState::Uninitialized,
            init_expr: None,
            drop_flag_emitted: false,
            live_across_unwind: false,
            shared_borrows: 0,
            mut_borrows: 0,
            whole_borrows: 0,
            last_borrow_expr: ExprId::NONE,
            holds_borrow: None,
            is_oneshot_closure: false,
            is_proven_repeatable_closure: false,
            is_linear_closure: false,
            linear_payload_absent: false,
            is_owned_dyn: false,
            callable_invocations: 0,
            callable_origin_param: None,
            extra: None,
        }
    }
}

impl LocalTrack {
    fn initialize(&mut self, site: ExprId) {
        self.state = InitState::Live;
        self.init_expr = Some(site);
        self.linear_payload_absent = false;
    }

    fn requires_linear_use(&self, linear_type: bool) -> bool {
        self.is_linear_closure || (linear_type && !self.linear_payload_absent)
    }

    #[inline]
    fn extra_mut(&mut self) -> &mut LocalTrackExtra {
        self.extra
            .get_or_insert_with(|| Box::new(LocalTrackExtra::default()))
    }

    #[inline]
    fn pending_moves_slice(&self) -> &[ExprId] {
        self.extra.as_deref().map_or(&[], |e| &e.pending_moves)
    }

    #[inline]
    fn field_move_exprs_slice(&self) -> &[(u32, ExprId)] {
        self.extra.as_deref().map_or(&[], |e| &e.field_move_exprs)
    }

    #[inline]
    fn field_drop_flags_slice(&self) -> &[u32] {
        self.extra
            .as_deref()
            .map_or(&[], |e| &e.field_drop_flags_emitted)
    }

    #[inline]
    fn clear_pending_moves(&mut self) {
        if let Some(e) = self.extra.as_deref_mut() {
            e.pending_moves.clear();
        }
    }

    #[inline]
    fn is_borrowed(&self) -> bool {
        self.shared_borrows > 0 || self.mut_borrows > 0
    }

    #[inline]
    fn is_field_borrowed(&self, field: u32) -> bool {
        self.whole_borrows > 0
            || self
                .extra
                .as_deref()
                .is_some_and(|e| e.borrowed_fields.contains(&field))
    }
}

#[derive(Clone, Debug)]
struct ScopeFrame {
    locals: SmallVec<[LocalIdx; 8]>,
    /// Non-owning `PatView::Observe` locals registered solely so their `env_borrows`
    /// are released on scope exit / guard-false / return without running drop or linear checks.
    observe_locals: SmallVec<[LocalIdx; 4]>,
}

// Forks of an affine flow belong to the same verification worker. Share
// immutable pages between branches, handler snapshots and loop probes.
// A write detaches just the containing page, including its cold move and
// borrow lists. A short function needs no heap-allocated page directory.
const LOCALS_PER_PAGE: usize = 16;

#[derive(Clone, Debug)]
struct LocalTracks {
    pages: SmallVec<[Rc<[LocalTrack]>; 1]>,
    len: usize,
}

impl LocalTracks {
    fn new(len: usize) -> Self {
        let mut pages = SmallVec::with_capacity(len.div_ceil(LOCALS_PER_PAGE));
        for start in (0..len).step_by(LOCALS_PER_PAGE) {
            let count = (len - start).min(LOCALS_PER_PAGE);
            let page: Rc<[LocalTrack]> = (0..count).map(|_| LocalTrack::default()).collect();
            pages.push(page);
        }
        Self { pages, len }
    }

    #[inline]
    fn len(&self) -> usize {
        self.len
    }

    #[inline]
    fn get(&self, i: usize) -> Option<&LocalTrack> {
        self.pages
            .get(i / LOCALS_PER_PAGE)?
            .get(i % LOCALS_PER_PAGE)
    }

    #[inline]
    fn get_mut(&mut self, i: usize) -> Option<&mut LocalTrack> {
        if i < self.len {
            Some(&mut self[i])
        } else {
            None
        }
    }

    fn iter(&self) -> impl Iterator<Item = &LocalTrack> {
        self.pages.iter().flat_map(|page| page.iter())
    }
}

impl std::ops::Index<usize> for LocalTracks {
    type Output = LocalTrack;

    #[inline]
    fn index(&self, i: usize) -> &Self::Output {
        &self.pages[i / LOCALS_PER_PAGE][i % LOCALS_PER_PAGE]
    }
}

impl std::ops::IndexMut<usize> for LocalTracks {
    #[inline]
    fn index_mut(&mut self, i: usize) -> &mut Self::Output {
        &mut Rc::make_mut(&mut self.pages[i / LOCALS_PER_PAGE])[i % LOCALS_PER_PAGE]
    }
}

#[derive(Clone, Debug)]
struct FlowState {
    locals: LocalTracks,
    scopes: Vec<ScopeFrame>,
    prep_scopes: SmallVec<[usize; 4]>,
    /// Affine/linear consumption state of active non-`Copy` `DirectPassing` effect slots
    /// (Issue 0034). Each entry tracks whether the installed slot is still `Live` or has been
    /// consumed (`Moved` / `MaybeMoved`).
    dp_slots: SmallVec<[(fcu::DeclId, InitState); 2]>,
    diverged: bool,
}

impl FlowState {
    fn new(local_count: usize) -> Self {
        Self {
            locals: LocalTracks::new(local_count),
            prep_scopes: SmallVec::new(),
            scopes: vec![ScopeFrame {
                locals: SmallVec::new(),
                observe_locals: SmallVec::new(),
            }],
            dp_slots: SmallVec::new(),
            diverged: false,
        }
    }

    fn dp_slot_state(&self, op: fcu::DeclId) -> Option<&InitState> {
        self.dp_slots.iter().find(|(d, _)| *d == op).map(|(_, s)| s)
    }

    fn set_dp_slot(&mut self, op: fcu::DeclId, st: InitState) -> Option<InitState> {
        if let Some((_, cur)) = self.dp_slots.iter_mut().find(|(d, _)| *d == op) {
            return Some(std::mem::replace(cur, st));
        }
        self.dp_slots.push((op, st));
        None
    }

    fn restore_dp_slot(&mut self, op: fcu::DeclId, prev: Option<InitState>) {
        match prev {
            Some(old) => {
                if let Some((_, cur)) = self.dp_slots.iter_mut().find(|(d, _)| *d == op) {
                    *cur = old;
                } else {
                    self.dp_slots.push((op, old));
                }
            }
            None => {
                if let Some(pos) = self.dp_slots.iter().position(|(d, _)| *d == op) {
                    self.dp_slots.swap_remove(pos);
                }
            }
        }
    }

    fn push_scope(&mut self) {
        self.scopes.push(ScopeFrame {
            locals: SmallVec::new(),
            observe_locals: SmallVec::new(),
        });
    }

    fn declare_observe_in_scope(&mut self, local: LocalIdx) {
        if let Some(top) = self.scopes.last_mut()
            && !top.observe_locals.contains(&local)
        {
            top.observe_locals.push(local);
        }
    }

    fn declare_in_scope(&mut self, local: LocalIdx) {
        self.declare_at(local, false);
    }

    fn declare_at(&mut self, local: LocalIdx, lexical: bool) {
        let mut depth = self.scopes.len();
        while lexical && depth > 1 && self.prep_scopes.contains(&depth) {
            depth -= 1;
        }
        if let Some(top) = self.scopes[..depth].last_mut() {
            if !top.locals.contains(&local) {
                top.locals.push(local);
            }
        }
    }

    fn acquire_borrow(
        &mut self,
        owner: LocalIdx,
        is_mut: bool,
        field: Option<u32>,
        borrow_expr: ExprId,
    ) {
        if let Some(track) = self.locals.get_mut(owner.index()) {
            if is_mut {
                track.mut_borrows = track.mut_borrows.saturating_add(1);
            } else {
                track.shared_borrows = track.shared_borrows.saturating_add(1);
            }
            match field {
                Some(f) => track.extra_mut().borrowed_fields.push(f),
                None => track.whole_borrows = track.whole_borrows.saturating_add(1),
            }
            track.last_borrow_expr = borrow_expr;
        }
    }

    fn clone_held_borrow(
        &mut self,
        local: LocalIdx,
        steps: &[Option<u32>],
        expr: ExprId,
    ) -> Option<BorrowedValue> {
        let value = self
            .locals
            .get(local.index())?
            .holds_borrow
            .as_ref()?
            .project(steps)?;
        value.each(&mut |bt| self.acquire_borrow(bt.owner, bt.is_mut, bt.field, expr));
        Some(value)
    }

    fn release_borrow_target(&mut self, target: impl Into<BorrowedValue>) {
        target
            .into()
            .each(&mut |slot| self.release_borrow_slot(slot));
    }

    fn release_borrow_slot(&mut self, target: BorrowTarget) {
        if let Some(owner_track) = self.locals.get_mut(target.owner.index()) {
            if target.is_mut {
                owner_track.mut_borrows = owner_track.mut_borrows.saturating_sub(1);
            } else {
                owner_track.shared_borrows = owner_track.shared_borrows.saturating_sub(1);
            }
            match target.field {
                Some(f) => {
                    if let Some(extra) = owner_track.extra.as_deref_mut()
                        && let Some(pos) = extra.borrowed_fields.iter().position(|&x| x == f)
                    {
                        extra.borrowed_fields.swap_remove(pos);
                    }
                }
                None => owner_track.whole_borrows = owner_track.whole_borrows.saturating_sub(1),
            }
        }
    }

    fn release_env_borrows_held_by(&mut self, holder: LocalIdx) {
        let envs: SmallVec<[LocalIdx; 2]> = self
            .locals
            .get_mut(holder.index())
            .and_then(|t| t.extra.as_deref_mut())
            .map(|e| std::mem::take(&mut e.env_borrows))
            .unwrap_or_default();
        for owner in envs {
            self.release_borrow_target(BorrowTarget {
                owner,
                is_mut: false,
                field: None,
            });
        }
    }

    fn release_borrow_held_by(&mut self, holder: LocalIdx) {
        let held = self
            .locals
            .get_mut(holder.index())
            .and_then(|t| t.holds_borrow.take());
        if let Some(target) = held {
            self.release_borrow_target(target);
        }
        self.release_env_borrows_held_by(holder);
    }
}

#[derive(Clone, Debug)]
struct LoopFrame {
    label: LocalIdx,
    /// Snapshot of local states at loop entry (used to detect outer-local moves across iterations).
    entry_locals: LocalTracks,
    /// Snapshot of active `DirectPassing` slot states at loop entry (Issue 0034).
    entry_dp_slots: SmallVec<[(fcu::DeclId, InitState); 2]>,
    /// Depth of `scopes` at loop entry.
    entry_scope_depth: usize,
    /// States observed on `Break(label)`.
    break_states: Vec<FlowState>,
    /// States observed on `Continue(label)`.
    continue_states: Vec<FlowState>,
}

#[derive(Clone, Debug)]
struct ClosureCaptureFrame {
    /// Non-Copy captures belonging to this closure frame.
    non_copy_captures: SmallVec<[LocalIdx; 4]>,
    /// Set whenever any capture in `non_copy_captures` is moved (whole or partial) on any
    /// reachable execution path inside the closure body, including diverging branches.
    moved_any_capture: bool,
    /// Callable captures invoked on any reachable path inside the closure body.
    invoked_captures: SmallVec<[LocalIdx; 4]>,
}

/// Evaluates an expression and returns an optional `BorrowTarget` if the expression directly
/// evaluates to a borrow (`AddressOf`) or copies a pointer local that holds an active borrow.
struct AffineChecker<'a, 'fcu> {
    pt: &'a mut PerThread<'fcu>,
    unit: AnalUnit,
    file: FileId,
    body: BodyIrRef<'a>,
    provider: &'a dyn VerifyBodyProvider,
    oracle: &'a mut dyn CalleeOracle,
    local_is_copy: Vec<bool>,
    local_is_linear: Vec<bool>,
    local_needs_drop: Vec<bool>,
    proven_copy_rigids: SmallVec<[TermId; 4]>,
    proven_linear_rigids: SmallVec<[TermId; 4]>,
    param_dispositions: Vec<AffineParamDisposition>,
    param_callable_multi: Vec<bool>,
    cleanup_sites: Vec<CleanupSite>,
    drop_glue_roots: Vec<TermId>,
    full_roots: rustc_hash::FxHashSet<TermId>,
    loop_stack: Vec<LoopFrame>,
    // An unnamed or direct inner arm must still mask the outer resume target.
    active_handler_continuations: Vec<Option<LocalIdx>>,
    /// Minimum scope depth for `return` cleanup inside direct/async effect handler arms.
    /// Outer enclosing scopes are unwound and dropped by the `EffectHandle` site after
    /// the handled computation unwinds, so handler-arm `return` must only drop arm-local scopes.
    effect_handler_min_scope_depth: Vec<usize>,
    /// Active repeatable (non-`DirectPassing`) handler arm frames:
    /// `(min_scope_depth, pre_arm_locals, already_reported_outer_moves, is_capturing)`.
    /// `verify_handler_arm_moves` runs at `ExprView::EffectResume` for all repeatable
    /// handler arms (Issue 0048 & Issue 0259); arm-scope stack-switch cleanup runs when
    /// `is_capturing` is true (Issue 0043A).
    capturing_handler_frames: Vec<(usize, LocalTracks, SmallVec<[LocalIdx; 4]>, bool)>,
    /// Function-entry `Linear` `DirectPassing` ops declared on this function's own effect row
    /// (`(op_decl, site_expr)`), checked at function exit / `return` / early error exit (Issue 0034).
    entry_linear_dp_ops: SmallVec<[(fcu::DeclId, ExprId); 2]>,
    /// Stack of enclosing `EffectHandle` `DirectPassing` frames:
    /// `(handler_scope_depth, installed_slots)` where each slot is
    /// `(op_decl, prev_dp_state, is_linear, install_site)` (Issues 0034 & 0068).
    active_dp_handler_frames: Vec<(
        usize,
        SmallVec<[(fcu::DeclId, Option<InitState>, bool, ExprId); 2]>,
    )>,
    /// Nesting depth of `ExprView::UnsafeScope` (Issue 0040 Defect A).
    unsafe_depth: u32,
    /// When `true`, suppress diagnostics, cleanup site emission, and drop-root recording
    /// while probing whether a closure body moves any non-Copy capture on any reachable path.
    probe_mode: bool,
    /// Stack of active closure frames tracking capture moves and invocations across all paths.
    closure_capture_frames: Vec<ClosureCaptureFrame>,
    last_expr_is_oneshot_closure: bool,
    last_expr_is_proven_repeatable: bool,
    last_expr_is_linear_closure: bool,
    last_expr_is_owned_dyn: bool,
    has_drop_across_unwind_point: bool,
    has_implicit_drop: bool,
    first_error: Option<DiagId>,
}

impl<'a, 'fcu> AffineChecker<'a, 'fcu> {
    fn local_label(&self, local: LocalIdx) -> String {
        if let Some(meta) = self.body.locals.get(local.index())
            && let Some(sym) = meta.name.get()
        {
            return format!("`{}`", self.pt.fcu.pool.sym_str(sym));
        }
        format!("local #{}", local.0)
    }

    fn callee_returns_allocation_only(&mut self, callee_decl: Option<fcu::DeclId>) -> bool {
        let Some(cd) = callee_decl else {
            return false;
        };
        let Some(sig) = self.provider.resolve_decl_sig(self.pt, cd) else {
            return false;
        };
        if sig.result_guarantees.is_empty() {
            return false;
        }
        let words = self.pt.fcu.pool.extra_slice(sig.result_guarantees);
        let mut alloc_targets: SmallVec<[(u32, &[u32]); 4]> = SmallVec::new();
        for g in fcu::decl_table::SignatureGuarantee::decode(words) {
            if let fcu::decl_table::SignatureGuarantee::ReachAllocation(slot, path) = g {
                alloc_targets.push((slot, path));
            }
        }
        if alloc_targets.is_empty() {
            return false;
        }
        for g in fcu::decl_table::SignatureGuarantee::decode(words) {
            match g {
                fcu::decl_table::SignatureGuarantee::Reach(slot, path) => {
                    if !alloc_targets.iter().any(|&(s, p)| s == slot && p == path) {
                        return false;
                    }
                }
                fcu::decl_table::SignatureGuarantee::ReachSlot(..)
                | fcu::decl_table::SignatureGuarantee::ReachDeref(..)
                | fcu::decl_table::SignatureGuarantee::ReachView(..)
                | fcu::decl_table::SignatureGuarantee::ReachEnv(..)
                | fcu::decl_table::SignatureGuarantee::CallViewParam(..) => return false,
                _ => {}
            }
        }
        true
    }

    fn note_local_moved(&mut self, local: LocalIdx) {
        for frame in &mut self.closure_capture_frames {
            if frame.non_copy_captures.contains(&local) {
                frame.moved_any_capture = true;
            }
        }
    }

    fn note_callable_invoked(&mut self, local: LocalIdx) {
        for frame in &mut self.closure_capture_frames {
            if !frame.invoked_captures.contains(&local) {
                frame.invoked_captures.push(local);
            }
        }
    }

    fn emit_move_error(
        &mut self,
        expr: ExprId,
        secondary_expr: ExprId,
        code: u32,
        message: impl Into<String>,
        secondary_label: impl Into<String>,
    ) -> DiagId {
        if self.probe_mode {
            return DiagId(u32::MAX - 1);
        }
        let span = self.expr_span(expr);
        let id = if self.oracle.suppress_diagnostics() {
            DiagId(u32::MAX - 1)
        } else {
            let mut notes = Vec::new();
            if secondary_expr.is_some() && secondary_expr != expr {
                notes.push(fcu::DiagNote {
                    file: self.file,
                    span: self.expr_span(secondary_expr),
                    message: secondary_label.into(),
                });
            }
            self.pt.fcu.diags.emit_with_notes(
                self.unit,
                self.file,
                span,
                Severity::Error,
                Some(code),
                message,
                notes,
            )
        };
        if self.first_error.is_none() {
            self.first_error = Some(id);
        }
        id
    }

    fn emit_error(&mut self, expr: ExprId, code: u32, message: impl Into<String>) -> DiagId {
        if self.probe_mode {
            return DiagId(u32::MAX - 1);
        }
        let span = self.expr_span(expr);
        let id = if self.oracle.suppress_diagnostics() {
            DiagId(u32::MAX - 1)
        } else {
            self.pt.fcu.diags.emit(
                self.unit,
                self.file,
                span,
                Severity::Error,
                Some(code),
                message,
            )
        };
        if self.first_error.is_none() {
            self.first_error = Some(id);
        }
        id
    }

    #[inline]
    fn expr_span(&self, expr: ExprId) -> SourceSpan {
        if expr.is_some() && expr.index() < self.body.spans.len() {
            let r = self.body.span(expr);
            SourceSpan::new(r.start, r.end)
        } else {
            SourceSpan::new(
                self.body.header.body_span.start,
                self.body.header.body_span.end,
            )
        }
    }

    #[inline]
    fn check_local_readable(
        &mut self,
        state: &FlowState,
        local: LocalIdx,
        field: Option<u32>,
        expr: ExprId,
    ) {
        if let Some(track) = state.locals.get(local.index()) {
            match &track.state {
                InitState::Moved { move_expr } | InitState::MaybeMoved { move_expr } => {
                    self.emit_error(
                        expr,
                        diag_code::DOUBLE_MOVE,
                        format!(
                            "use of moved affine local %{} (previously moved at e{})",
                            local.0, move_expr.0
                        ),
                    );
                }
                InitState::PartialMoved {
                    moved_fields,
                    maybe_moved_fields,
                    ..
                } => {
                    if let Some(fi) = field {
                        if moved_fields.contains(&fi)
                            || maybe_moved_fields.iter().any(|&(mf, _)| mf == fi)
                        {
                            self.emit_error(
                                expr,
                                diag_code::DOUBLE_MOVE,
                                format!("field {fi} of local %{} was already moved out", local.0),
                            );
                        }
                    }
                }
                InitState::Live | InitState::Uninitialized => {}
            }
        }
        self.record_param_use(local, AffineParamDisposition::BorrowRead);
    }

    fn record_drop_root(&mut self, ty: TermId) {
        if self.probe_mode {
            return;
        }
        self.full_roots.insert(ty);
        if !self.drop_glue_roots.contains(&ty) {
            self.drop_glue_roots.push(ty);
        }
    }

    fn emit_cleanup_site(
        &mut self,
        expr_id: ExprId,
        action: CleanupAction,
        local: LocalIdx,
        ty: TermId,
    ) {
        self.emit_cleanup_site_field(expr_id, action, None, local, ty);
    }

    fn emit_cleanup_site_field(
        &mut self,
        expr_id: ExprId,
        action: CleanupAction,
        field_index: Option<u32>,
        local: LocalIdx,
        ty: TermId,
    ) {
        if self.probe_mode {
            return;
        }
        self.cleanup_sites.push(CleanupSite {
            guard_root: false,
            expr_id: expr_id.0,
            action,
            field_index,
            local,
            drop_ty: ty,
        });
        if matches!(
            action,
            CleanupAction::DropUnconditional
                | CleanupAction::DropConditional
                | CleanupAction::DropPartialField
                | CleanupAction::ScopeExitDrop
        ) {
            if action == CleanupAction::DropPartialField && field_index.is_none() {
                if !self.drop_glue_roots.contains(&ty) {
                    self.drop_glue_roots.push(ty);
                }
            } else {
                self.record_drop_root(ty);
            }
        }
    }

    /// Extract `(optional_field_sym, field_ty)` for tuple / non-opaque struct / anonymous record
    /// aggregates, along with whether the nominal type declares a custom `impl Drop`.
    fn extract_aggregate_field_tys(
        &self,
        ty: TermId,
    ) -> (SmallVec<[(Option<fcu::SymId>, TermId); 8]>, bool) {
        let mut field_tys: SmallVec<[(Option<fcu::SymId>, TermId); 8]> = SmallVec::new();
        let mut has_custom_drop = false;
        match self.pt.fcu.pool.view(ty) {
            semantic_pool::TermData::Nominal { decl, args } => {
                if let Some(hdr) = self.pt.fcu.decls.nominals.get(decl.0)
                    && matches!(
                        hdr.kind,
                        fcu::DeclKind::Struct | fcu::DeclKind::SyntheticStruct
                    )
                {
                    has_custom_drop = self.pt.fcu.protocols.drop_trait.is_some_and(|dt| {
                        self.pt
                            .fcu
                            .find_matching_trait_impl(
                                dt,
                                ty,
                                &self.proven_copy_rigids,
                                &self.proven_linear_rigids,
                            )
                            .is_some()
                    });
                    let arg_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
                    let words = self.pt.fcu.pool.extra_slice(hdr.fields);
                    for chunk in words.chunks_exact(2) {
                        let fsym = fcu::SymId(chunk[0]);
                        let raw_ft = TermId(chunk[1]);
                        let ft = if arg_vec.is_empty() {
                            raw_ft
                        } else {
                            semantic_pool::subst_term(
                                &self.pt.fcu.pool,
                                self.pt.tid,
                                raw_ft,
                                0,
                                &arg_vec,
                            )
                        };
                        field_tys.push((Some(fsym), ft));
                    }
                }
            }
            semantic_pool::TermData::Tuple(elems) => {
                for e in elems {
                    field_tys.push((None, e));
                }
            }
            semantic_pool::TermData::NormalForm { head, args, .. }
                if self.pt.fcu.protocols.tuple_nf_decl == Some(head) =>
            {
                let (elems, _) = crate::provider::owned_nf_elements(self.pt.fcu, head, &args, None);
                for e in elems {
                    field_tys.push((None, e));
                }
            }
            semantic_pool::TermData::Record(entries) => {
                for (fsym, ft) in entries {
                    field_tys.push((Some(fsym), ft));
                }
            }
            _ => {}
        }
        (field_tys, has_custom_drop)
    }

    // A whole move on one predecessor still prevents any subsequent use of
    // the local. On the other predecessors only its surviving fields are
    // owned. Guard the parent destructor and every field by the root flag,
    // retaining the independent field guards inside that condition.
    fn emit_maybe_moved_drop(
        &mut self,
        expr: ExprId,
        local: LocalIdx,
        ty: TermId,
        track: &LocalTrack,
    ) {
        let moves = track.field_move_exprs_slice();
        if moves.is_empty() {
            self.emit_cleanup_site(expr, CleanupAction::DropConditional, local, ty);
            return;
        }
        let mut fields = SmallVec::<[u32; 4]>::new();
        for &(fi, _) in moves {
            if !fields.contains(&fi) {
                fields.push(fi);
            }
        }
        self.check_partial_move_user_drop(local, ty, &fields, expr);
        let start = self.cleanup_sites.len();
        self.emit_partial_field_drops(expr, local, ty, &[], moves);
        for site in &mut self.cleanup_sites[start..] {
            site.guard_root = true;
        }
    }

    /// Emit per-field `DropPartialField` / `DropConditional` cleanup sites for every remaining
    /// live or conditionally moved field of a partially moved struct/tuple in reverse declaration
    /// order (`docs/resource-management/moves-and-initialization.md`, Issue 0026 D26-A).
    fn emit_partial_field_drops(
        &mut self,
        exit_expr: ExprId,
        local: LocalIdx,
        ty: TermId,
        moved_fields: &[u32],
        maybe_moved_fields: &[(u32, ExprId)],
    ) {
        let (agg_fields, has_custom_drop) = self.extract_aggregate_field_tys(ty);
        if agg_fields.is_empty() {
            self.emit_cleanup_site(exit_expr, CleanupAction::DropPartialField, local, ty);
            return;
        }
        // Issue 0097 (`docs/resource-management/drop-elaboration.md:30, 117-136`):
        // If the partially moved / destructured aggregate has a user `impl Drop`, emit a
        // parent-level `DropPartialField` (`field_index: None`) FIRST so `fcu_iir` invokes
        // ONLY user `Drop.drop(*self)` before dropping remaining unmoved sibling fields.
        if has_custom_drop {
            self.emit_cleanup_site(exit_expr, CleanupAction::DropPartialField, local, ty);
        }
        for (fi_usize, (_, ft)) in agg_fields.into_iter().enumerate().rev() {
            let fi = fi_usize as u32;
            if moved_fields.contains(&fi) {
                continue;
            }
            if !is_copy_with_proven_rigids(self.pt, ft, self.provider, &self.proven_copy_rigids, 0)
                && self.provider.needs_drop_type(self.pt, ft)
            {
                let action = if maybe_moved_fields.iter().any(|&(mf, _)| mf == fi) {
                    CleanupAction::DropConditional
                } else {
                    CleanupAction::DropPartialField
                };
                self.emit_cleanup_site_field(exit_expr, action, Some(fi), local, ft);
            }
        }
    }

    fn record_param_use(&mut self, local: LocalIdx, disp: AffineParamDisposition) {
        let idx = local.index();
        if idx < self.param_dispositions.len() {
            self.param_dispositions[idx] = self.param_dispositions[idx].join(disp);
        }
    }

    /// Carry only bindings that exist at the entry of a repeatable region.
    /// A probe also visits transient owners whose lifetimes have already ended.
    fn widen_reentry(
        &mut self,
        header_state: &mut FlowState,
        back_edges: &[LocalTracks],
        expr: ExprId,
    ) {
        if back_edges.is_empty() {
            return;
        }
        let owners = header_state.scopes.iter().flat_map(|scope| &scope.locals);
        for &local in owners {
            let i = local.index();
            if i >= header_state.locals.len()
                || (self.local_is_copy[i] && !header_state.locals[i].is_oneshot_closure)
            {
                continue;
            }
            if header_state.locals[i].linear_payload_absent {
                header_state.locals[i].linear_payload_absent = back_edges
                    .iter()
                    .all(|edge| edge.get(i).is_some_and(|t| t.linear_payload_absent));
            }
            let needs_drop = self.local_needs_drop[i];
            let local_ty = self.body.locals[i].ty.core;
            match header_state.locals[i].state.clone() {
                InitState::Moved { move_expr } => {
                    let reinitialized = back_edges.iter().any(|bl| {
                        bl.get(i).is_some_and(|t| {
                            matches!(
                                t.state,
                                InitState::Live
                                    | InitState::MaybeMoved { .. }
                                    | InitState::PartialMoved { .. }
                            )
                        })
                    });
                    if reinitialized {
                        if needs_drop && !header_state.locals[i].drop_flag_emitted {
                            if let Some(init_e) = header_state.locals[i].init_expr {
                                self.emit_cleanup_site(
                                    init_e,
                                    CleanupAction::SetDropFlag,
                                    local,
                                    local_ty,
                                );
                            }
                            let mut clear_sites: SmallVec<[ExprId; 2]> = SmallVec::new();
                            clear_sites.push(move_expr);
                            for &s in header_state.locals[i].pending_moves_slice() {
                                if !clear_sites.contains(&s) {
                                    clear_sites.push(s);
                                }
                            }
                            for s in clear_sites {
                                self.emit_cleanup_site(
                                    s,
                                    CleanupAction::ClearDropFlag,
                                    local,
                                    local_ty,
                                );
                            }
                            header_state.locals[i].clear_pending_moves();
                            header_state.locals[i].drop_flag_emitted = true;
                        }
                        header_state.locals[i].state = InitState::MaybeMoved { move_expr };
                    }
                }
                InitState::Uninitialized => {
                    let reinitialized = back_edges.iter().any(|bl| {
                        bl.get(i).is_some_and(|t| {
                            matches!(
                                t.state,
                                InitState::Live
                                    | InitState::MaybeMoved { .. }
                                    | InitState::PartialMoved { .. }
                            )
                        })
                    });
                    if reinitialized {
                        if needs_drop {
                            header_state.locals[i].drop_flag_emitted = true;
                        }
                        header_state.locals[i].state = InitState::MaybeMoved { move_expr: expr };
                    }
                }
                InitState::PartialMoved {
                    mut moved_fields,
                    mut maybe_moved_fields,
                    first_move,
                } => {
                    let mut promoted: SmallVec<[u32; 4]> = SmallVec::new();
                    for &fi in &moved_fields {
                        let field_reinit = back_edges.iter().any(|bl| {
                            bl.get(i).is_some_and(|t| match &t.state {
                                InitState::Live | InitState::MaybeMoved { .. } => true,
                                InitState::PartialMoved {
                                    moved_fields: bm, ..
                                } => !bm.contains(&fi),
                                _ => false,
                            })
                        });
                        if field_reinit {
                            promoted.push(fi);
                        }
                    }
                    if !promoted.is_empty() {
                        let init_e = header_state.locals[i].init_expr;
                        for fi in &promoted {
                            moved_fields.retain(|m| m != fi);
                            if !maybe_moved_fields.iter().any(|&(mf, _)| mf == *fi) {
                                let mexpr = header_state.locals[i]
                                    .field_move_exprs_slice()
                                    .iter()
                                    .find(|&&(f, _)| f == *fi)
                                    .map_or(first_move, |&(_, e)| e);
                                maybe_moved_fields.push((*fi, mexpr));
                                if needs_drop
                                    && !header_state.locals[i].field_drop_flags_slice().contains(fi)
                                {
                                    if let Some(ie) = init_e {
                                        self.emit_cleanup_site_field(
                                            ie,
                                            CleanupAction::SetDropFlag,
                                            Some(*fi),
                                            local,
                                            local_ty,
                                        );
                                    }
                                    self.emit_cleanup_site_field(
                                        mexpr,
                                        CleanupAction::ClearDropFlag,
                                        Some(*fi),
                                        local,
                                        local_ty,
                                    );
                                    header_state.locals[i]
                                        .extra_mut()
                                        .field_drop_flags_emitted
                                        .push(*fi);
                                }
                            }
                        }
                        header_state.locals[i].state = InitState::PartialMoved {
                            moved_fields,
                            maybe_moved_fields,
                            first_move,
                        };
                    }
                }
                InitState::Live | InitState::MaybeMoved { .. } => {}
            }
        }
    }

    /// After a direct operation returns, the same computation can request
    /// any of its operations again. Probe for reinstallations before planning
    /// conditional replacement and exit drops, including the zero-request path.
    fn widen_direct_handlers(
        &mut self,
        state: &mut FlowState,
        handlers: body_ir::EffectHandlersSlice<'_>,
        expr: ExprId,
    ) {
        if self.probe_mode
            || !handlers.iter().any(|h| h.abi == body_ir::EffectAbi::Direct)
            || !state.scopes.iter().flat_map(|s| &s.locals).any(|l| {
                let i = l.index();
                !self.local_is_copy[i]
                    && matches!(
                        state.locals[i].state,
                        InitState::Moved { .. }
                            | InitState::PartialMoved { .. }
                            | InitState::Uninitialized
                    )
            })
        {
            return;
        }

        // Only the normal return states escape the probe. A lexical exit
        // must not publish jumps, capture consumption or argument dispositions.
        let mut probe = AffineChecker {
            pt: self.pt,
            unit: self.unit,
            file: self.file,
            body: self.body,
            provider: self.provider,
            oracle: self.oracle,
            local_is_copy: self.local_is_copy.clone(),
            local_is_linear: self.local_is_linear.clone(),
            local_needs_drop: self.local_needs_drop.clone(),
            proven_copy_rigids: self.proven_copy_rigids.clone(),
            proven_linear_rigids: self.proven_linear_rigids.clone(),
            param_dispositions: self.param_dispositions.clone(),
            param_callable_multi: self.param_callable_multi.clone(),
            cleanup_sites: Vec::new(),
            full_roots: Default::default(),
            drop_glue_roots: Vec::new(),
            loop_stack: self.loop_stack.clone(),
            active_handler_continuations: self.active_handler_continuations.clone(),
            effect_handler_min_scope_depth: self.effect_handler_min_scope_depth.clone(),
            capturing_handler_frames: self.capturing_handler_frames.clone(),
            entry_linear_dp_ops: self.entry_linear_dp_ops.clone(),
            active_dp_handler_frames: self.active_dp_handler_frames.clone(),
            unsafe_depth: self.unsafe_depth,
            probe_mode: true,
            closure_capture_frames: self.closure_capture_frames.clone(),
            last_expr_is_oneshot_closure: false,
            last_expr_is_proven_repeatable: false,
            last_expr_is_linear_closure: false,
            last_expr_is_owned_dyn: false,
            has_drop_across_unwind_point: false,
            has_implicit_drop: false,
            first_error: None,
        };
        let mut returns = Vec::new();
        for handler in handlers
            .iter()
            .filter(|h| h.abi == body_ir::EffectAbi::Direct)
        {
            for arm in handler.arms() {
                let mut path = state.clone();
                path.push_scope();
                probe.bind_pattern(&mut path, arm.pattern, arm.body);
                if arm.guard.is_some() {
                    probe.check_expr(&mut path, arm.guard);
                    if !path.diverged {
                        returns.push(path.locals.clone());
                    }
                }
                if !path.diverged {
                    probe.check_expr(&mut path, arm.body);
                }
                if !path.diverged {
                    returns.push(path.locals);
                }
            }
        }
        self.widen_reentry(state, &returns, expr);
    }

    fn check_expr(&mut self, state: &mut FlowState, expr: ExprId) -> Option<BorrowedValue> {
        if expr.is_none() || expr.index() >= self.body.node_count() || state.diverged {
            return None;
        }
        match self.body.expr_view(expr) {
            // ── Literals & unit ─────────────────────────────────────────────
            ExprView::Unit
            | ExprView::LitBool(_)
            | ExprView::LitChar(_)
            | ExprView::LitF16(_)
            | ExprView::LitBf16(_)
            | ExprView::LitF32(_)
            | ExprView::LitF64(_)
            | ExprView::LitI64(_)
            | ExprView::LitU64(_)
            | ExprView::LitStr(_)
            | ExprView::LitSym(_)
            | ExprView::LitTerm(_)
            | ExprView::LitPendingNum { .. }
            | ExprView::Function(_)
            | ExprView::TypeValue(_)
            | ExprView::ComptimeValue(_)
            | ExprView::StagedValue(_)
            | ExprView::OptionalAbsent
            | ExprView::VariantUnit { .. }
            | ExprView::StaticAddress(_)
            | ExprView::FunctionInstance { .. }
            | ExprView::TraitMethod { .. }
            | ExprView::AssociatedValue { .. }
            | ExprView::MemoryViewRoot(_)
            | ExprView::MemoryViewEmpty
            | ExprView::Unknown(_, _) => None,

            // ── Local read / move (affine `Once` vs `Copy`) ─────────────────
            ExprView::Local(local) => {
                self.last_expr_is_owned_dyn = state
                    .locals
                    .get(local.index())
                    .is_some_and(|t| t.is_owned_dyn);
                self.last_expr_is_oneshot_closure = state
                    .locals
                    .get(local.index())
                    .is_some_and(|t| t.is_oneshot_closure);
                self.last_expr_is_linear_closure = state
                    .locals
                    .get(local.index())
                    .is_some_and(|t| t.is_linear_closure);
                self.use_local_value(state, local, expr)
            }

            // ── Block & CallPrep (lexical scope + reverse-order exit cleanup)
            ExprView::Block { statements, result } | ExprView::CallPrep { statements, result } => {
                state.push_scope();
                if matches!(self.body.expr_view(expr), ExprView::CallPrep { .. }) {
                    state.prep_scopes.push(state.scopes.len());
                }
                for stmt in statements.iter() {
                    if let Some(bt) = self.check_expr(state, stmt) {
                        state.release_borrow_target(bt);
                    }
                    if state.diverged {
                        break;
                    }
                    if stmt.is_some()
                        && stmt.index() < self.body.node_count()
                        && !matches!(
                            self.body.expr_view(stmt),
                            ExprView::Let { .. }
                                | ExprView::LetPattern { .. }
                                | ExprView::AssignLocal { .. }
                                | ExprView::AssignPlace { .. }
                                | ExprView::Discard(_)
                                | ExprView::Return(_)
                                | ExprView::Break(_)
                                | ExprView::Continue(_)
                                | ExprView::Loop { .. }
                        )
                    {
                        let stmt_ty = self.body.ty(stmt).core;
                        if self
                            .pt
                            .fcu
                            .requires_exact_use(stmt_ty, &self.proven_linear_rigids)
                        {
                            self.emit_error(
                                stmt,
                                diag_code::LINEAR_NOT_CONSUMED,
                                "linear value discarded by statement; linear values must be consumed exactly once",
                            );
                        }
                    }
                }
                self.last_expr_is_owned_dyn = false;
                let res_borrow = if !state.diverged && result.is_some() {
                    self.check_expr(state, result)
                } else {
                    None
                };
                // Issue #0412: verify `refines { repeatable(itself) }` proof boundaries emitted
                // as empty-statements blocks wrapping a callable value.
                if statements.is_empty()
                    && !state.diverged
                    && result.is_some()
                    && expr.index() < self.body.node_count()
                    && result.index() < self.body.node_count()
                {
                    let block_ty = self.body.ty(expr).core;
                    let inner_ty = self.body.ty(result).core;
                    let req = semantic_pool::callback_guarantee::REPEATABLE;
                    if self.pt.fcu.pool.has_callback_guarantee(block_ty, req)
                        && !self.pt.fcu.pool.has_callback_guarantee(inner_ty, req)
                    {
                        self.verify_repeatable_value(state, result, expr);
                    }
                }
                self.exit_top_scope(state, expr);
                res_borrow
            }

            // ── Let binding ─────────────────────────────────────────────────
            ExprView::Let { binding, value } => {
                self.last_expr_is_oneshot_closure = false;
                self.last_expr_is_proven_repeatable = false;
                self.last_expr_is_linear_closure = false;
                self.last_expr_is_owned_dyn = false;
                let borrow = self.check_expr(state, value);
                let is_owned_dyn = std::mem::take(&mut self.last_expr_is_owned_dyn);
                let is_oneshot = std::mem::take(&mut self.last_expr_is_oneshot_closure)
                    || matches!(
                        self.body.expr_view(value),
                        ExprView::Local(src)
                            if state
                                .locals
                                .get(src.index())
                                .is_some_and(|t| t.is_oneshot_closure)
                    );
                let val_has_repeatable_ty = value.is_some()
                    && value.index() < self.body.node_count()
                    && self.pt.fcu.pool.has_callback_guarantee(
                        self.body.ty(value).core,
                        semantic_pool::callback_guarantee::REPEATABLE,
                    );
                let is_proven_rep = std::mem::take(&mut self.last_expr_is_proven_repeatable)
                    || val_has_repeatable_ty
                    || matches!(
                        self.body.expr_view(value),
                        ExprView::Local(src)
                            if state
                                .locals
                                .get(src.index())
                                .is_some_and(|t| t.is_proven_repeatable_closure)
                    );
                let is_lin_closure = std::mem::take(&mut self.last_expr_is_linear_closure)
                    || matches!(
                        self.body.expr_view(value),
                        ExprView::Local(src)
                            if state
                                .locals
                                .get(src.index())
                                .is_some_and(|t| t.is_linear_closure)
                    );
                let origin_param = match self.body.expr_view(value) {
                    ExprView::Local(src) => state
                        .locals
                        .get(src.index())
                        .and_then(|t| t.callable_origin_param),
                    _ => None,
                };
                if state.diverged {
                    return None;
                }
                state.declare_at(
                    binding,
                    self.body.locals[binding.index()]
                        .flags
                        .contains(body_ir::LocalFlags::LEXICAL_STORAGE),
                );
                if let Some(track) = state.locals.get_mut(binding.index()) {
                    track.initialize(expr);
                    track.clear_pending_moves();
                    track.holds_borrow = borrow;
                    track.is_oneshot_closure = is_oneshot;
                    track.is_proven_repeatable_closure = is_proven_rep;
                    track.is_linear_closure = is_lin_closure;
                    track.is_owned_dyn = is_owned_dyn;
                    track.callable_invocations = 0;
                    track.callable_origin_param = origin_param;
                }
                self.acquire_env_borrows(state, binding, expr);
                None
            }

            // ── LetPattern ──────────────────────────────────────────────────
            ExprView::LetPattern {
                pattern,
                value,
                guard,
                otherwise,
            } => {
                // When destructuring a local struct (`let Bag { keep, ... } = bag;` or
                // `let Guarded { flag, ... } = guarded;`) where all bound fields are `Copy`:
                // - If the struct implements `Drop`, copying only `Copy` fields leaves the parent
                //   intact so its `Drop` runs at scope exit.
                // - If the struct has NO custom `Drop` but has omitted droppable field(s), drop
                //   the omitted field(s) immediately upon consuming the struct!
                let mut immediate_drop_local: Option<(LocalIdx, TermId)> = None;
                let mut kept_drop_parent_live = false;
                if let ExprView::Local(src_local) = self.body.expr_view(value) {
                    let src_idx = src_local.index();
                    let pat_sub_info = match self.body.pat_view(pattern) {
                        PatView::Tuple(fs) | PatView::Record { fields: fs, .. } => {
                            let has_wild = fs
                                .iter()
                                .any(|sp| matches!(self.body.pat_view(sp), PatView::Wild));
                            Some((fs.len(), has_wild))
                        }
                        PatView::AnonRecord(fs) => {
                            let has_wild = fs
                                .iter()
                                .any(|(_, sp)| matches!(self.body.pat_view(sp), PatView::Wild));
                            Some((fs.len(), has_wild))
                        }
                        _ => None,
                    };
                    if src_idx < self.local_needs_drop.len()
                        && self.local_needs_drop[src_idx]
                        && let Some((pat_sub_count, has_wild)) = pat_sub_info
                        && pattern_all_bindings_copy(self, pattern)
                    {
                        let src_ty = self.body.locals[src_idx].ty.core;
                        let (is_partial_rest, has_custom_drop) = match self.pt.fcu.pool.view(src_ty)
                        {
                            semantic_pool::TermData::Nominal { decl, .. } => {
                                let total_fields =
                                    self.pt.fcu.decls.nominals.get(decl.0).map_or(0, |h| {
                                        self.pt.fcu.pool.extra_slice(h.fields).len() / 2
                                    });
                                let custom_drop =
                                    self.pt.fcu.protocols.drop_trait.is_some_and(|dt| {
                                        self.pt
                                            .fcu
                                            .find_matching_trait_impl(
                                                dt,
                                                src_ty,
                                                &self.proven_copy_rigids,
                                                &self.proven_linear_rigids,
                                            )
                                            .is_some()
                                    });
                                (pat_sub_count < total_fields || has_wild, custom_drop)
                            }
                            _ => (false, false),
                        };
                        if has_custom_drop {
                            self.check_local_readable(state, src_local, None, value);
                            kept_drop_parent_live = true;
                        } else if is_partial_rest {
                            immediate_drop_local = Some((src_local, src_ty));
                        }
                    } else if src_idx < self.local_needs_drop.len()
                        && self.local_needs_drop[src_idx]
                        && let Some((pat_sub_count, has_wild)) = pat_sub_info
                    {
                        // Partial destructuring of a local aggregate (or any destructuring of a
                        // custom-`Drop` struct, Issue 0097): move only the fields bound to
                        // non-wildcard subpatterns so unmoved droppable fields (and user `Drop`)
                        // remain tracked on `src_local` (`InitState::PartialMoved`) and are
                        // checked via `check_partial_move_user_drop` (`E7408`) + dropped at scope exit.
                        let src_ty = self.body.locals[src_idx].ty.core;
                        let (agg_fields, has_custom_drop) =
                            self.extract_aggregate_field_tys(src_ty);
                        if !agg_fields.is_empty()
                            && (has_custom_drop || has_wild || pat_sub_count < agg_fields.len())
                        {
                            let mut moved_any_field = false;
                            match self.body.pat_view(pattern) {
                                PatView::Tuple(fs) | PatView::Record { fields: fs, .. } => {
                                    let sub_pats: SmallVec<[PatId; 8]> = fs.iter().collect();
                                    for (fi, &(_, ft)) in agg_fields.iter().enumerate() {
                                        if let Some(&sp) = sub_pats.get(fi)
                                            && !matches!(self.body.pat_view(sp), PatView::Wild)
                                        {
                                            let f_copy = is_copy_with_proven_rigids(
                                                self.pt,
                                                ft,
                                                self.provider,
                                                &self.proven_copy_rigids,
                                                0,
                                            );
                                            self.use_local_field(
                                                state, src_local, fi as u32, f_copy, expr,
                                            );
                                            if !f_copy {
                                                moved_any_field = true;
                                            }
                                        }
                                    }
                                }
                                PatView::AnonRecord(fs) => {
                                    let named_pats: SmallVec<[(fcu::SymId, PatId); 8]> =
                                        fs.iter().collect();
                                    for (fi, &(fsym, ft)) in agg_fields.iter().enumerate() {
                                        if let Some(&(_, sp)) =
                                            named_pats.iter().find(|&&(s, _)| Some(s) == fsym)
                                            && !matches!(self.body.pat_view(sp), PatView::Wild)
                                        {
                                            let f_copy = is_copy_with_proven_rigids(
                                                self.pt,
                                                ft,
                                                self.provider,
                                                &self.proven_copy_rigids,
                                                0,
                                            );
                                            self.use_local_field(
                                                state, src_local, fi as u32, f_copy, expr,
                                            );
                                            if !f_copy {
                                                moved_any_field = true;
                                            }
                                        }
                                    }
                                }
                                _ => {}
                            }
                            if moved_any_field || has_custom_drop {
                                kept_drop_parent_live = true;
                            }
                        }
                    }
                }
                self.last_expr_is_owned_dyn = false;
                // Issue 0256: when `let pat = local else { ... }` has an `else` branch and matches
                // an affine local directly, keep `src_local` live on `otherwise_state` (the
                // unmatched / guard-false path) while moving it on the matched path, so unmatched
                // locals are properly dropped in `else` instead of leaked.
                let deferred_affine_scrut = if otherwise.is_some()
                    && !kept_drop_parent_live
                    && let ExprView::Local(src_local) = self.body.expr_view(value)
                    && !self
                        .local_is_copy
                        .get(src_local.index())
                        .copied()
                        .unwrap_or(true)
                {
                    self.check_local_readable(state, src_local, None, value);
                    Some(src_local)
                } else {
                    if !kept_drop_parent_live {
                        self.check_expr(state, value);
                    }
                    None
                };
                let val_is_owned_dyn = std::mem::take(&mut self.last_expr_is_owned_dyn);
                if state.diverged {
                    return None;
                }
                let mut otherwise_state = state.clone();
                if let Some(src_local) = deferred_affine_scrut {
                    if pattern_consumes_scrutinee(self, pattern) {
                        self.use_local_value(state, src_local, expr);
                    }
                }
                let vty = self.body.ty(value).core;
                if matches!(self.body.pat_view(pattern), PatView::Wild) {
                    if self
                        .pt
                        .fcu
                        .requires_exact_use(vty, &self.proven_linear_rigids)
                    {
                        self.emit_error(
                            expr,
                            diag_code::LINEAR_NOT_CONSUMED,
                            "cannot discard `Linear` value with wildcard pattern `_`; linear values must be consumed exactly once",
                        );
                    } else if !is_copy_with_proven_rigids(
                        self.pt,
                        vty,
                        self.provider,
                        &self.proven_copy_rigids,
                        0,
                    ) && self.provider.needs_drop_type(self.pt, vty)
                    {
                        self.has_implicit_drop = true;
                        self.record_drop_root(vty);
                    }
                } else {
                    self.check_pattern_wild_discards_linear(pattern, vty, expr);
                    // Issue 0097 & Issue 0145: recursively check custom-`Drop` destructuring at
                    // EVERY pattern nesting depth (`let (Guard { b, tag: _ }, _) = (g, 0);`,
                    // `let Some(Guard { .. }) = opt;`, `let Guard { .. } = make_guard();`) so
                    // neither `E7408` nor `Drop.drop(*self)` is ever bypassed!
                    self.check_nested_custom_drop_pattern(
                        pattern,
                        vty,
                        expr,
                        kept_drop_parent_live,
                    );
                }
                let pat_locals_before = state.scopes.last().map_or(0, |f| f.locals.len());
                let pat_observe_before = state.scopes.last().map_or(0, |f| f.observe_locals.len());
                self.bind_pattern(state, pattern, expr);
                let pat_locals_after = state.scopes.last().map_or(0, |f| f.locals.len());
                let pat_observe_after = state.scopes.last().map_or(0, |f| f.observe_locals.len());
                if val_is_owned_dyn
                    && let PatView::Binding { local, inner } = self.body.pat_view(pattern)
                    && inner.is_none()
                    && let Some(track) = state.locals.get_mut(local.index())
                {
                    track.is_owned_dyn = true;
                }
                if let Some((drop_loc, drop_ty)) = immediate_drop_local {
                    self.emit_cleanup_site(expr, CleanupAction::ScopeExitDrop, drop_loc, drop_ty);
                }
                if guard.is_some() {
                    let guard_scrut_borrow = deferred_affine_scrut.and_then(|sl| {
                        if state
                            .locals
                            .get(sl.index())
                            .is_some_and(|t| matches!(t.state, InitState::Live))
                        {
                            state.acquire_borrow(sl, false, None, guard);
                            Some(BorrowTarget {
                                owner: sl,
                                is_mut: false,
                                field: None,
                            })
                        } else {
                            None
                        }
                    });
                    self.check_expr(state, guard);
                    if let Some(bt) = guard_scrut_borrow {
                        state.release_borrow_target(bt);
                    }
                    // Issue 0256: moving a non-Copy pattern binding inside a `let ... if guard`
                    // leaves the scrutinee / `else` branch inconsistent; reject with `E7401`.
                    if let Some(pat_frame) = state.scopes.last() {
                        let end = pat_locals_after.min(pat_frame.locals.len());
                        let start = pat_locals_before.min(end);
                        let pat_slice: SmallVec<[LocalIdx; 4]> =
                            pat_frame.locals[start..end].iter().copied().collect();
                        for pat_local in pat_slice {
                            let idx = pat_local.index();
                            if idx < self.local_is_copy.len()
                                && !self.local_is_copy[idx]
                                && !matches!(state.locals[idx].state, InitState::Live)
                            {
                                let name = self.local_label(pat_local);
                                self.emit_error(
                                    guard,
                                    diag_code::USE_AFTER_MOVE,
                                    format!(
                                        "cannot move non-Copy pattern binding {name} inside a `let` guard"
                                    ),
                                );
                            }
                        }
                    }
                    // Issue 0256: propagate outer-local moves performed by `guard` into
                    // `otherwise_state` (the guard-false path) while restoring the tentative
                    // pattern bindings and deferred scrutinee back to `otherwise_state`.
                    if otherwise.is_some() && !state.diverged {
                        let mut guard_fail = state.clone();
                        if let Some(pat_frame) = state.scopes.last() {
                            let end = pat_locals_after.min(pat_frame.locals.len());
                            let start = pat_locals_before.min(end);
                            for &pat_local in &pat_frame.locals[start..end] {
                                guard_fail.release_borrow_held_by(pat_local);
                                if let Some(orig) = otherwise_state.locals.get(pat_local.index()) {
                                    guard_fail.locals[pat_local.index()] = orig.clone();
                                }
                            }
                            let obs_end = pat_observe_after.min(pat_frame.observe_locals.len());
                            let obs_start = pat_observe_before.min(obs_end);
                            for &obs_local in &pat_frame.observe_locals[obs_start..obs_end] {
                                guard_fail.release_borrow_held_by(obs_local);
                                if let Some(orig) = otherwise_state.locals.get(obs_local.index()) {
                                    guard_fail.locals[obs_local.index()] = orig.clone();
                                }
                            }
                        }
                        if let Some(sl) = deferred_affine_scrut
                            && let Some(orig) = otherwise_state.locals.get(sl.index())
                        {
                            guard_fail.locals[sl.index()] = orig.clone();
                        }
                        self.join_flow_states(&mut otherwise_state, &guard_fail, guard);
                    }
                }
                if otherwise.is_some() {
                    // Issue 0113: when `let pat = expr else { ... }` fails to match `pat`,
                    // the unmatched branch(es) of `vty` are discarded when entering `otherwise` —
                    // reject if any discarded branch carries an unconsumed `Linear` payload (`E7409`).
                    if self.unmatched_pattern_discards_linear(pattern, vty, guard) {
                        self.emit_error(
                            expr,
                            diag_code::LINEAR_NOT_CONSUMED,
                            "`let ... else` discards an unmatched `Linear` payload in its `else` branch; linear values must be consumed exactly once",
                        );
                    } else if let Some(local) = deferred_affine_scrut
                        && self
                            .local_is_linear
                            .get(local.index())
                            .copied()
                            .unwrap_or(false)
                        && self.body.locals[local.index()].ty.core == vty
                        && let Some(track) = otherwise_state.locals.get_mut(local.index())
                        && matches!(track.state, InitState::Live)
                    {
                        // Coverage excluded every resource-bearing alternative. The
                        // original value is still usable on failure (Issue 0256).
                        track.linear_payload_absent = true;
                    }
                    self.check_expr(&mut otherwise_state, otherwise);
                    // Issue 0256: per `docs/control-flow/pattern-matching/index.md:62-64`, the
                    // `else` block of `let pat = expr else { ... }` must diverge so control never
                    // falls through with uninitialized pattern bindings.
                    if !otherwise_state.diverged {
                        self.emit_error(
                            otherwise,
                            diag_code::USE_BEFORE_INIT,
                            "`let ... else` block must diverge; falling through leaves pattern bindings uninitialized",
                        );
                        self.join_flow_states(state, &otherwise_state, expr);
                    }
                }
                None
            }

            // ── Assignment to local (drops old live value, reinitializes!) ──
            ExprView::AssignLocal { root, value } => {
                self.last_expr_is_oneshot_closure = false;
                self.last_expr_is_proven_repeatable = false;
                self.last_expr_is_linear_closure = false;
                self.last_expr_is_owned_dyn = false;
                let new_borrow = self.check_expr(state, value);
                let is_owned_dyn = std::mem::take(&mut self.last_expr_is_owned_dyn);
                let is_oneshot = std::mem::take(&mut self.last_expr_is_oneshot_closure)
                    || matches!(
                        self.body.expr_view(value),
                        ExprView::Local(src)
                            if state
                                .locals
                                .get(src.index())
                                .is_some_and(|t| t.is_oneshot_closure)
                    );
                let val_has_repeatable_ty = value.is_some()
                    && value.index() < self.body.node_count()
                    && self.pt.fcu.pool.has_callback_guarantee(
                        self.body.ty(value).core,
                        semantic_pool::callback_guarantee::REPEATABLE,
                    );
                let is_proven_rep = std::mem::take(&mut self.last_expr_is_proven_repeatable)
                    || val_has_repeatable_ty
                    || matches!(
                        self.body.expr_view(value),
                        ExprView::Local(src)
                            if state
                                .locals
                                .get(src.index())
                                .is_some_and(|t| t.is_proven_repeatable_closure)
                    );
                let is_lin_closure = std::mem::take(&mut self.last_expr_is_linear_closure)
                    || matches!(
                        self.body.expr_view(value),
                        ExprView::Local(src)
                            if state
                                .locals
                                .get(src.index())
                                .is_some_and(|t| t.is_linear_closure)
                    );
                let origin_param = match self.body.expr_view(value) {
                    ExprView::Local(src) => state
                        .locals
                        .get(src.index())
                        .and_then(|t| t.callable_origin_param),
                    _ => None,
                };
                let same_self_assign =
                    matches!(self.body.expr_view(value), ExprView::Local(src) if src == root);
                if state.diverged {
                    return None;
                }
                let is_copy = self
                    .local_is_copy
                    .get(root.index())
                    .copied()
                    .unwrap_or(true);
                let needs_drop = self
                    .local_needs_drop
                    .get(root.index())
                    .copied()
                    .unwrap_or(false);
                let root_ty = self
                    .body
                    .locals
                    .get(root.index())
                    .map(|m| m.ty.core)
                    .unwrap_or(TermId::UNIT);

                // Releasing any old borrow held by `root` before overwriting it.
                state.release_borrow_held_by(root);

                if let Some(track) = state.locals.get(root.index()) {
                    if track.requires_linear_use(
                        self.local_is_linear
                            .get(root.index())
                            .copied()
                            .unwrap_or(false),
                    ) {
                        self.check_linear_local_consumed(
                            root,
                            root_ty,
                            &track.state,
                            expr,
                            "before overwriting",
                        );
                    }
                    if !is_copy && track.is_borrowed() {
                        let b_expr = track.last_borrow_expr;
                        let name = self.local_label(root);
                        self.emit_move_error(
                            expr,
                            b_expr,
                            diag_code::MOVE_WHILE_BORROWED,
                            format!("cannot overwrite local {name} while it is actively borrowed"),
                            "borrow occurs here",
                        );
                    }
                    if needs_drop {
                        match &track.state {
                            InitState::Live => {
                                self.emit_cleanup_site(
                                    expr,
                                    CleanupAction::DropUnconditional,
                                    root,
                                    root_ty,
                                );
                            }
                            InitState::MaybeMoved { .. } => {
                                self.emit_maybe_moved_drop(expr, root, root_ty, track);
                            }
                            InitState::PartialMoved {
                                moved_fields,
                                maybe_moved_fields,
                                ..
                            } => {
                                let mut all_moved: SmallVec<[u32; 4]> = moved_fields.clone();
                                for &(mf, _) in maybe_moved_fields {
                                    if !all_moved.contains(&mf) {
                                        all_moved.push(mf);
                                    }
                                }
                                let moved_copy = moved_fields.clone();
                                let maybe_copy = maybe_moved_fields.clone();
                                self.check_partial_move_user_drop(root, root_ty, &all_moved, expr);
                                self.emit_partial_field_drops(
                                    expr,
                                    root,
                                    root_ty,
                                    &moved_copy,
                                    &maybe_copy,
                                );
                            }
                            InitState::Uninitialized | InitState::Moved { .. } => {}
                        }
                    }
                }

                if let Some(track) = state.locals.get_mut(root.index()) {
                    track.initialize(expr);
                    track.clear_pending_moves();
                    track.holds_borrow = new_borrow;
                    track.is_oneshot_closure = is_oneshot;
                    track.is_proven_repeatable_closure = is_proven_rep;
                    track.is_linear_closure = is_lin_closure;
                    track.is_owned_dyn = is_owned_dyn;
                    if !same_self_assign {
                        track.callable_invocations = 0;
                        track.callable_origin_param = origin_param;
                    }
                    if let Some(e) = track.extra.as_deref_mut() {
                        e.field_move_exprs.clear();
                    }
                    let emit_whole_flag = track.drop_flag_emitted && needs_drop;
                    let field_flags: SmallVec<[u32; 4]> = if needs_drop {
                        SmallVec::from_slice(track.field_drop_flags_slice())
                    } else {
                        SmallVec::new()
                    };
                    if emit_whole_flag {
                        self.emit_cleanup_site(expr, CleanupAction::SetDropFlag, root, root_ty);
                    }
                    for fi in field_flags {
                        self.emit_cleanup_site_field(
                            expr,
                            CleanupAction::SetDropFlag,
                            Some(fi),
                            root,
                            root_ty,
                        );
                    }
                }
                self.acquire_env_borrows(state, root, expr);
                None
            }

            // ── Assignment to projected place (partial field reinit) ────────
            ExprView::AssignPlace { place, value } => {
                self.check_expr(state, value);
                if state.diverged {
                    return None;
                }
                let root = place.root;
                let first_field = place.fields().next().map(|f| f.index);
                // Issue 0235 / 0262: assigning to a field of a moved/maybe-moved/uninitialized
                // root, or assigning to a nested subfield (depth >= 2) whose parent field is
                // moved or conditionally moved, would either emit an unconditional drop on an
                // already-moved parent or silently leak/discard the newly written `Drop`/`Linear`
                // value. Require a live root (or live parent field for depth >= 2).
                let root_state = state.locals.get(root.index()).map(|t| t.state.clone());
                let field_status = match (first_field, &root_state) {
                    (Some(_), Some(InitState::Live)) => 2u8,
                    (
                        Some(fidx),
                        Some(InitState::PartialMoved {
                            moved_fields,
                            maybe_moved_fields,
                            ..
                        }),
                    ) => {
                        if moved_fields.contains(&fidx) {
                            0u8
                        } else if maybe_moved_fields.iter().any(|&(mf, _)| mf == fidx) {
                            1u8
                        } else {
                            2u8
                        }
                    }
                    _ => 0u8,
                };
                if place.field_count() >= 1 {
                    match &root_state {
                        Some(InitState::Moved { move_expr }) => {
                            let name = self.local_label(root);
                            self.emit_move_error(
                                expr,
                                *move_expr,
                                diag_code::USE_AFTER_MOVE,
                                format!("cannot assign to field of moved local {name}"),
                                "value moved here",
                            );
                            return None;
                        }
                        Some(InitState::MaybeMoved { move_expr }) => {
                            let name = self.local_label(root);
                            self.emit_move_error(
                                expr,
                                *move_expr,
                                diag_code::USE_AFTER_MOVE,
                                format!(
                                    "cannot assign to field of conditionally moved local {name}"
                                ),
                                "value may have been moved here",
                            );
                            return None;
                        }
                        Some(InitState::Uninitialized) => {
                            let name = self.local_label(root);
                            self.emit_error(
                                expr,
                                diag_code::USE_BEFORE_INIT,
                                format!("cannot assign to field of uninitialized local {name}"),
                            );
                            return None;
                        }
                        Some(InitState::PartialMoved { first_move, .. })
                            if place.field_count() >= 2 && field_status < 2 =>
                        {
                            let name = self.local_label(root);
                            let (code, msg) = if field_status == 0 {
                                (
                                    diag_code::USE_AFTER_MOVE,
                                    format!(
                                        "cannot assign to nested field of moved parent field in {name}"
                                    ),
                                )
                            } else {
                                (
                                    diag_code::USE_AFTER_MOVE,
                                    format!(
                                        "cannot assign to nested field of conditionally moved parent field in {name}"
                                    ),
                                )
                            };
                            self.emit_move_error(
                                expr,
                                *first_move,
                                code,
                                msg,
                                "parent field moved here",
                            );
                            return None;
                        }
                        _ => {}
                    }
                }
                if field_status > 0 && place.field_count() >= 1 {
                    let field_ty = self.body.ty(value).core;
                    if self
                        .pt
                        .fcu
                        .requires_exact_use(field_ty, &self.proven_linear_rigids)
                    {
                        self.emit_error(
                            expr,
                            diag_code::LINEAR_NOT_CONSUMED,
                            "cannot overwrite live `Linear` field before consuming its previous value",
                        );
                    }
                    if let Some(fidx) = first_field
                        && field_ty != TermId::ANY_TYPE
                        && !is_copy_with_proven_rigids(
                            self.pt,
                            field_ty,
                            self.provider,
                            &self.proven_copy_rigids,
                            0,
                        )
                        && self.provider.needs_drop_type(self.pt, field_ty)
                    {
                        let action = if field_status == 1 && place.field_count() == 1 {
                            CleanupAction::DropConditional
                        } else {
                            CleanupAction::DropPartialField
                        };
                        self.emit_cleanup_site_field(expr, action, Some(fidx), root, field_ty);
                    }
                }
                let mut reinit_field_flag: Option<u32> = None;
                if let Some(track) = state.locals.get_mut(root.index()) {
                    let conflict = match first_field {
                        Some(fidx) => track.is_field_borrowed(fidx),
                        None => track.is_borrowed(),
                    };
                    if conflict {
                        let b_expr = track.last_borrow_expr;
                        let name = self.local_label(root);
                        self.emit_move_error(
                            expr,
                            b_expr,
                            diag_code::MOVE_WHILE_BORROWED,
                            format!("cannot mutate place rooted at {name} while actively borrowed"),
                            "borrow occurs here",
                        );
                    }
                    if track.linear_payload_absent
                        && self.pt.fcu.requires_exact_use(
                            self.body.ty(value).core,
                            &self.proven_linear_rigids,
                        )
                    {
                        track.linear_payload_absent = false;
                    }
                    if place.field_count() == 1
                        && let Some(fidx) = first_field
                    {
                        if let InitState::PartialMoved {
                            moved_fields,
                            maybe_moved_fields,
                            ..
                        } = &mut track.state
                        {
                            moved_fields.retain(|m| *m != fidx);
                            maybe_moved_fields.retain(|(m, _)| *m != fidx);
                            if moved_fields.is_empty() && maybe_moved_fields.is_empty() {
                                track.state = InitState::Live;
                            }
                        }
                        if let Some(e) = track.extra.as_deref_mut() {
                            e.field_move_exprs.retain(|entry| entry.0 != fidx);
                        }
                        if track.field_drop_flags_slice().contains(&fidx) {
                            reinit_field_flag = Some(fidx);
                        }
                    }
                }
                if let Some(fidx) = reinit_field_flag {
                    let root_ty = self
                        .body
                        .locals
                        .get(root.index())
                        .map_or(TermId::VOID, |m| m.ty.core);
                    self.emit_cleanup_site_field(
                        expr,
                        CleanupAction::SetDropFlag,
                        Some(fidx),
                        root,
                        root_ty,
                    );
                }
                None
            }

            // ── Conditional branch (`If`) with join & drop flags ────────────
            ExprView::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.check_expr(state, condition);
                if state.diverged {
                    return None;
                }
                let mut then_state = state.clone();
                let mut else_state = state.clone();

                self.last_expr_is_owned_dyn = false;
                let then_borrow = self.check_expr(&mut then_state, then_branch);
                let then_owned_dyn = std::mem::take(&mut self.last_expr_is_owned_dyn);
                self.last_expr_is_owned_dyn = false;
                let else_borrow = if else_branch.is_some() {
                    self.check_expr(&mut else_state, else_branch)
                } else {
                    None
                };
                let else_owned_dyn = std::mem::take(&mut self.last_expr_is_owned_dyn);

                match (then_state.diverged, else_state.diverged) {
                    (true, true) => {
                        state.diverged = true;
                        self.last_expr_is_owned_dyn = false;
                        None
                    }
                    (true, false) => {
                        *state = else_state;
                        self.last_expr_is_owned_dyn = else_owned_dyn;
                        else_borrow
                    }
                    (false, true) => {
                        *state = then_state;
                        self.last_expr_is_owned_dyn = then_owned_dyn;
                        then_borrow
                    }
                    (false, false) => {
                        *state = then_state;
                        self.join_flow_states(state, &else_state, expr);
                        self.last_expr_is_owned_dyn = then_owned_dyn && else_owned_dyn;
                        then_borrow.or(else_borrow)
                    }
                }
            }

            // ── Pattern Match ───────────────────────────────────────────────
            ExprView::Match {
                value, arms_raw, ..
            } => {
                // If matching directly on an affine local (`x match { .equal => ..., _ => x }`),
                // discriminant-only / wildcard arms inspect the tag without moving `x` out;
                // only arms whose pattern actually binds a payload consume `x`!
                let arms: Vec<_> = ExprView::match_arms(arms_raw).collect();
                let unconditional_wild_match = arms.first().is_some_and(|arm| {
                    arm.guard.is_none() && matches!(self.body.pat_view(arm.pattern), PatView::Wild)
                });
                let direct_affine_local = match self.body.expr_view(value) {
                    ExprView::Local(l)
                        if !self.local_is_copy.get(l.index()).copied().unwrap_or(true) =>
                    {
                        let synthetic_error_scrutinee =
                            self.body.locals.get(l.index()).is_some_and(|slot| {
                                slot.name.is_none()
                                    && !slot.flags.contains(body_ir::LocalFlags::PARAM)
                            });
                        if !(unconditional_wild_match && synthetic_error_scrutinee) {
                            self.check_local_readable(state, l, None, value);
                        }
                        Some(l)
                    }
                    _ => {
                        if let Some(bt) = self.check_expr(state, value) {
                            state.release_borrow_target(bt);
                        }
                        None
                    }
                };
                if state.diverged {
                    return None;
                }
                if arms.is_empty() {
                    return None;
                }
                let mut fallthrough_state = state.clone();
                let mut joined: Option<FlowState> = None;
                let mut joined_borrow: Option<BorrowedValue> = None;
                let mut joined_owned_dyn: Option<bool> = None;
                let scrut_ty_for_exhaust = direct_affine_local
                    .map(|l| self.body.locals[l.index()].ty.core)
                    .unwrap_or_else(|| {
                        if value.is_some() && value.index() < self.body.node_count() {
                            self.body.ty(value).core
                        } else {
                            TermId::ANY_TYPE
                        }
                    });
                let scrut_closed_errors: Option<SmallVec<[TermId; 4]>> =
                    match self.pt.fcu.pool.view(scrut_ty_for_exhaust) {
                        semantic_pool::TermData::ErrorResult { errors, .. } => {
                            let all_concrete = errors.iter().all(|&e| {
                                e != TermId::ANY_TYPE
                                    && !matches!(
                                        self.pt.fcu.pool.view(e),
                                        semantic_pool::TermData::Bound { .. }
                                            | semantic_pool::TermData::Rigid { .. }
                                            | semantic_pool::TermData::Hole { .. }
                                    )
                            });
                            all_concrete.then(|| errors.iter().copied().collect())
                        }
                        _ => None,
                    };
                let mut covered_ok = false;
                let mut covered_any_error = false;
                let mut covered_error_tys: SmallVec<[TermId; 4]> = SmallVec::new();

                for arm in arms {
                    if fallthrough_state.diverged {
                        break;
                    }
                    let has_pat_expr = pattern_has_embedded_expr(self.body, arm.pattern);
                    let has_guard = arm.guard.is_some() || has_pat_expr;
                    let pat_irrefutable =
                        !has_pat_expr && pattern_is_irrefutable(self.body, arm.pattern);
                    let mut arm_state = fallthrough_state.clone();
                    arm_state.push_scope();
                    let mut discharge_linear_scrut: Option<LocalIdx> = None;
                    let mut pre_consume_scrut: Option<(LocalIdx, LocalTrack)> = None;
                    if let Some(scrut_local) = direct_affine_local {
                        let scrut_ty = self.body.locals[scrut_local.index()].ty.core;
                        let (agg_fields, has_custom_drop) =
                            self.extract_aggregate_field_tys(scrut_ty);
                        let is_custom_drop_struct_destructure = has_custom_drop
                            && !agg_fields.is_empty()
                            && matches!(
                                self.body.pat_view(arm.pattern),
                                PatView::Record { .. } | PatView::AnonRecord(_) | PatView::Tuple(_)
                            );
                        if is_custom_drop_struct_destructure {
                            // Issue 0097: destructuring a custom-`Drop` local in `match`
                            // (`g match { Guard { b, log: _ } => ... }`) must move only the
                            // bound fields so `g` stays `PartialMoved` and runs
                            // `check_partial_move_user_drop` (`E7408`) + user `Drop.drop(*self)`!
                            pre_consume_scrut = arm_state
                                .locals
                                .get(scrut_local.index())
                                .cloned()
                                .map(|t| (scrut_local, t));
                            let move_site = if arm.body.is_some() { arm.body } else { expr };
                            match self.body.pat_view(arm.pattern) {
                                PatView::Tuple(fs) | PatView::Record { fields: fs, .. } => {
                                    let sub_pats: SmallVec<[PatId; 8]> = fs.iter().collect();
                                    for (fi, &(_, ft)) in agg_fields.iter().enumerate() {
                                        if let Some(&sp) = sub_pats.get(fi)
                                            && !matches!(self.body.pat_view(sp), PatView::Wild)
                                        {
                                            let f_copy = is_copy_with_proven_rigids(
                                                self.pt,
                                                ft,
                                                self.provider,
                                                &self.proven_copy_rigids,
                                                0,
                                            );
                                            self.use_local_field(
                                                &mut arm_state,
                                                scrut_local,
                                                fi as u32,
                                                f_copy,
                                                move_site,
                                            );
                                        }
                                    }
                                }
                                PatView::AnonRecord(fs) => {
                                    let named_pats: SmallVec<[(fcu::SymId, PatId); 8]> =
                                        fs.iter().collect();
                                    for (fi, &(fsym, ft)) in agg_fields.iter().enumerate() {
                                        if let Some(&(_, sp)) =
                                            named_pats.iter().find(|&&(s, _)| Some(s) == fsym)
                                            && !matches!(self.body.pat_view(sp), PatView::Wild)
                                        {
                                            let f_copy = is_copy_with_proven_rigids(
                                                self.pt,
                                                ft,
                                                self.provider,
                                                &self.proven_copy_rigids,
                                                0,
                                            );
                                            self.use_local_field(
                                                &mut arm_state,
                                                scrut_local,
                                                fi as u32,
                                                f_copy,
                                                move_site,
                                            );
                                        }
                                    }
                                }
                                _ => {}
                            }
                            self.check_pattern_wild_discards_linear(arm.pattern, scrut_ty, expr);
                            self.check_nested_custom_drop_pattern(
                                arm.pattern,
                                scrut_ty,
                                expr,
                                true,
                            );
                        } else if pattern_consumes_scrutinee(self, arm.pattern) {
                            pre_consume_scrut = arm_state
                                .locals
                                .get(scrut_local.index())
                                .cloned()
                                .map(|t| (scrut_local, t));
                            // Issue 0113: attach the move / `ClearDropFlag` site to the consuming
                            // arm's body (NOT the pre-branch scrutinee `value`) so non-consuming
                            // sibling arms (`error _ => 10`) keep the drop flag set and still run
                            // `Drop` at enclosing scope exit!
                            let move_site = if arm.body.is_some() { arm.body } else { expr };
                            self.use_local_value(&mut arm_state, scrut_local, move_site);
                            self.check_pattern_wild_discards_linear(arm.pattern, scrut_ty, expr);
                            self.check_nested_custom_drop_pattern(
                                arm.pattern,
                                scrut_ty,
                                expr,
                                false,
                            );
                        } else if self
                            .local_is_linear
                            .get(scrut_local.index())
                            .copied()
                            .unwrap_or(false)
                        {
                            let scrut_ty = self.body.locals[scrut_local.index()].ty.core;
                            if self.pattern_discharges_linear_scrutinee(arm.pattern, scrut_ty) {
                                discharge_linear_scrut = Some(scrut_local);
                            }
                        }
                    } else if value.is_some() && value.index() < self.body.node_count() {
                        let scrut_ty = self.body.ty(value).core;
                        if self
                            .pt
                            .fcu
                            .requires_exact_use(scrut_ty, &self.proven_linear_rigids)
                            && self.pattern_drops_linear_payload(arm.pattern, scrut_ty)
                        {
                            self.emit_error(
                                expr,
                                diag_code::LINEAR_NOT_CONSUMED,
                                "`Linear` temporary matched by wildcard pattern without consuming its linear payload",
                            );
                        }
                        self.check_nested_custom_drop_pattern(arm.pattern, scrut_ty, expr, false);
                    }
                    let arm_init_site = if arm.body.is_some() { arm.body } else { expr };
                    self.bind_pattern(&mut arm_state, arm.pattern, arm_init_site);
                    let pat_binding_count = arm_state.scopes.last().map_or(0, |f| f.locals.len());
                    if arm.guard.is_some() {
                        // Issue 0192: pin `direct_affine_local` with a temporary borrow during
                        // match guard evaluation so wildcard/non-consuming arms cannot overwrite
                        // or move the matched scrutinee (`e = ...`) before subsequent arms run.
                        let guard_scrut_borrow = direct_affine_local.and_then(|sl| {
                            if arm_state
                                .locals
                                .get(sl.index())
                                .is_some_and(|t| matches!(t.state, InitState::Live))
                            {
                                arm_state.acquire_borrow(sl, false, None, arm.guard);
                                Some(BorrowTarget {
                                    owner: sl,
                                    is_mut: false,
                                    field: None,
                                })
                            } else {
                                None
                            }
                        });
                        self.check_expr(&mut arm_state, arm.guard);
                        if let Some(bt) = guard_scrut_borrow {
                            arm_state.release_borrow_target(bt);
                        }
                    }
                    if has_guard {
                        let guard_site = if arm.guard.is_some() { arm.guard } else { expr };
                        // Issue 0076: moving a non-Copy pattern binding inside a match guard leaves
                        // the scrutinee holding an already-moved/freed payload on guard-false
                        // fallthrough (UAF / double-drop). Reject moving any non-Copy pattern
                        // binding inside a guard!
                        let mut moved_pat_binding = false;
                        if let Some(pat_frame) = arm_state.scopes.last() {
                            let check_len = pat_binding_count.min(pat_frame.locals.len());
                            for &pat_local in &pat_frame.locals[..check_len] {
                                let idx = pat_local.index();
                                if idx < self.local_is_copy.len()
                                    && !self.local_is_copy[idx]
                                    && !matches!(arm_state.locals[idx].state, InitState::Live)
                                {
                                    moved_pat_binding = true;
                                    let name = self.local_label(pat_local);
                                    self.emit_error(
                                        guard_site,
                                        diag_code::USE_AFTER_MOVE,
                                        format!(
                                            "cannot move non-Copy pattern binding {name} inside a match guard"
                                        ),
                                    );
                                }
                            }
                        }
                        // Issue 0076: when a guard evaluates to `false`, every outer move, borrow,
                        // and `DirectPassing` consumption executed by the guard has ALREADY
                        // occurred before arm `i + 1` is tested; propagate `guard_false_state`
                        // into `fallthrough_state` without emitting cleanup sites on `arm.guard`.
                        if !arm_state.diverged {
                            let mut guard_false_state = arm_state.clone();
                            if let Some(popped) = guard_false_state.scopes.pop() {
                                for obs in popped.observe_locals.into_iter().rev() {
                                    guard_false_state.release_borrow_held_by(obs);
                                }
                                for loc in popped.locals.into_iter().rev() {
                                    guard_false_state.release_borrow_held_by(loc);
                                }
                            }
                            if !moved_pat_binding
                                && let Some((scrut_local, prev_track)) = pre_consume_scrut
                                && let Some(slot) =
                                    guard_false_state.locals.get_mut(scrut_local.index())
                            {
                                *slot = prev_track;
                            }
                            if pat_irrefutable {
                                fallthrough_state = guard_false_state;
                            } else {
                                self.join_flow_states(
                                    &mut fallthrough_state,
                                    &guard_false_state,
                                    guard_site,
                                );
                            }
                        } else if pat_irrefutable {
                            fallthrough_state.diverged = true;
                        }
                    }
                    if let Some(scrut_local) = discharge_linear_scrut
                        && let Some(track) = arm_state.locals.get_mut(scrut_local.index())
                        && matches!(track.state, InitState::Live)
                    {
                        track.state = InitState::Moved { move_expr: value };
                        self.note_local_moved(scrut_local);
                    }
                    self.last_expr_is_owned_dyn = false;
                    let arm_borrow = self.check_expr(&mut arm_state, arm.body);
                    let arm_owned_dyn = std::mem::take(&mut self.last_expr_is_owned_dyn);
                    self.exit_top_scope(&mut arm_state, arm.body);
                    if !arm_state.diverged {
                        if let Some(ref mut acc) = joined {
                            self.join_flow_states(acc, &arm_state, expr);
                        } else {
                            joined = Some(arm_state);
                        }
                        if joined_borrow.is_none() {
                            joined_borrow = arm_borrow;
                        }
                        joined_owned_dyn =
                            Some(joined_owned_dyn.map_or(arm_owned_dyn, |a| a && arm_owned_dyn));
                    }
                    if !has_guard {
                        if pat_irrefutable {
                            fallthrough_state.diverged = true;
                        } else {
                            let mut pat_work: SmallVec<[PatId; 4]> =
                                smallvec::smallvec![arm.pattern];
                            while let Some(p) = pat_work.pop() {
                                if p.is_none() || p.index() >= self.body.patterns.len() {
                                    continue;
                                }
                                match self.body.pat_view(p) {
                                    PatView::Or(alts) => pat_work.extend(alts.iter()),
                                    PatView::Binding { inner, .. }
                                    | PatView::Observe { inner, .. }
                                        if inner.is_some() =>
                                    {
                                        pat_work.push(inner);
                                    }
                                    PatView::ErrorResult { label, inner }
                                        if inner.is_none()
                                            || pattern_is_irrefutable(self.body, inner) =>
                                    {
                                        match label.get() {
                                            None => covered_ok = true,
                                            Some(err_ty) if err_ty == TermId::ANY_TYPE => {
                                                covered_any_error = true;
                                            }
                                            Some(err_ty) => {
                                                if !covered_error_tys.contains(&err_ty) {
                                                    covered_error_tys.push(err_ty);
                                                }
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            if covered_ok
                                && (covered_any_error
                                    || scrut_closed_errors.as_ref().is_some_and(|errs| {
                                        errs.iter().all(|et| covered_error_tys.contains(et))
                                    }))
                            {
                                fallthrough_state.diverged = true;
                            }
                        }
                    }
                }

                if let Some(final_state) = joined {
                    *state = final_state;
                    self.last_expr_is_owned_dyn = joined_owned_dyn.unwrap_or(false);
                } else {
                    state.diverged = true;
                    self.last_expr_is_owned_dyn = false;
                }
                joined_borrow
            }

            // ── Loop + Break + Continue (Loop Move Rule E7406) ──────────────
            ExprView::Loop { identity, body } => {
                // Issue 0194: if an outer non-Copy local enters the loop in `Moved`,
                // `Uninitialized`, or `PartialMoved` and becomes (partially) reinitialized on
                // any back-edge (fallthrough or `Continue`), widen the loop header state so
                // top-of-loop `Break` and subsequent-iteration overwrites see `MaybeMoved`
                // and emit conditional drops / `E7409` checks accurately.
                let mut header_state = state.clone();
                let entry_scope_depth = header_state.scopes.len();
                if !self.probe_mode {
                    let prev_probe = self.probe_mode;
                    self.probe_mode = true;
                    self.loop_stack.push(LoopFrame {
                        label: identity,
                        entry_locals: header_state.locals.clone(),
                        entry_dp_slots: header_state.dp_slots.clone(),
                        entry_scope_depth,
                        break_states: Vec::new(),
                        continue_states: Vec::new(),
                    });
                    let mut probe_state = header_state.clone();
                    probe_state.push_scope();
                    self.check_expr(&mut probe_state, body);
                    self.exit_top_scope(&mut probe_state, body);
                    let probe_frame = self.loop_stack.pop();
                    self.probe_mode = prev_probe;

                    let mut back_edges: Vec<LocalTracks> = Vec::new();
                    if !probe_state.diverged {
                        back_edges.push(probe_state.locals);
                    }
                    if let Some(pf) = probe_frame {
                        for cont in pf.continue_states {
                            back_edges.push(cont.locals);
                        }
                    }
                    self.widen_reentry(&mut header_state, &back_edges, expr);
                }

                let entry_locals = header_state.locals.clone();
                let entry_dp_slots = header_state.dp_slots.clone();
                self.loop_stack.push(LoopFrame {
                    label: identity,
                    entry_locals: entry_locals.clone(),
                    entry_dp_slots,
                    entry_scope_depth,
                    break_states: Vec::new(),
                    continue_states: Vec::new(),
                });

                let mut loop_state = header_state;
                loop_state.push_scope();
                self.check_expr(&mut loop_state, body);
                self.exit_top_scope(&mut loop_state, body);

                let Some(frame) = self.loop_stack.pop() else {
                    return None;
                };

                // Check back-edge: normal fallthrough AND every `Continue(identity)`.
                if !loop_state.diverged {
                    self.verify_loop_back_edge(
                        &frame.entry_locals,
                        &loop_state.locals,
                        &frame.entry_dp_slots,
                        &loop_state.dp_slots,
                        expr,
                    );
                }
                for cont in &frame.continue_states {
                    self.verify_loop_back_edge(
                        &frame.entry_locals,
                        &cont.locals,
                        &frame.entry_dp_slots,
                        &cont.dp_slots,
                        expr,
                    );
                }

                // Post-loop state is the join of all `Break(identity)` paths.
                if frame.break_states.is_empty() {
                    state.diverged = true;
                } else {
                    let mut iter = frame.break_states.into_iter();
                    if let Some(mut acc) = iter.next() {
                        for other in iter {
                            self.join_flow_states(&mut acc, &other, expr);
                        }
                        *state = acc;
                    } else {
                        state.diverged = true;
                    }
                }
                None
            }

            ExprView::Break(label) => {
                let target_depth = self
                    .loop_stack
                    .iter()
                    .rev()
                    .find(|f| f.label == label)
                    .map(|f| f.entry_scope_depth);
                if let Some(depth) = target_depth {
                    let mut exit_state = state.clone();
                    self.unwind_dp_frames_for_jump(
                        &mut exit_state,
                        depth,
                        expr,
                        "before breaking out of loop",
                    );
                    while exit_state.scopes.len() > depth {
                        self.exit_top_scope_with_mode(&mut exit_state, expr, false);
                    }
                    if let Some(frame) = self.loop_stack.iter_mut().rev().find(|f| f.label == label)
                    {
                        frame.break_states.push(exit_state);
                    }
                }
                state.diverged = true;
                None
            }

            ExprView::Continue(label) => {
                let target_depth = self
                    .loop_stack
                    .iter()
                    .rev()
                    .find(|f| f.label == label)
                    .map(|f| f.entry_scope_depth);
                if let Some(depth) = target_depth {
                    let mut cont_state = state.clone();
                    self.unwind_dp_frames_for_jump(
                        &mut cont_state,
                        depth,
                        expr,
                        "before continuing loop",
                    );
                    while cont_state.scopes.len() > depth {
                        self.exit_top_scope_with_mode(&mut cont_state, expr, false);
                    }
                    if let Some(frame) = self.loop_stack.iter_mut().rev().find(|f| f.label == label)
                    {
                        frame.continue_states.push(cont_state);
                    }
                }
                state.diverged = true;
                None
            }

            ExprView::Return(val) => {
                self.check_expr(state, val);
                if !state.diverged {
                    self.exit_all_scopes_for_return(state, expr);
                }
                state.diverged = true;
                None
            }

            ExprView::Discard(inner) => {
                if let Some(bt) = self.check_expr(state, inner) {
                    state.release_borrow_target(bt);
                }
                // Linear values cannot be silently discarded by an expression statement.
                if inner.is_some() && inner.index() < self.body.node_count() {
                    let inner_ty = self.body.ty(inner).core;
                    if self
                        .pt
                        .fcu
                        .requires_exact_use(inner_ty, &self.proven_linear_rigids)
                    {
                        self.emit_error(
                            expr,
                            diag_code::LINEAR_NOT_CONSUMED,
                            "linear value discarded by expression statement; linear values must be consumed exactly once",
                        );
                    } else if self.provider.needs_drop_type(self.pt, inner_ty) {
                        self.has_implicit_drop = true;
                        self.record_drop_root(inner_ty);
                    }
                }
                None
            }

            ExprView::UnsafeScope(inner) => {
                self.unsafe_depth += 1;
                let res = self.check_expr(state, inner);
                self.unsafe_depth -= 1;
                res
            }

            // ── Runtime Pointers & Borrows ──────────────────────────────────
            ExprView::AddressOf(target) => {
                let root_local = self.resolve_root_local(target);
                if let Some((local, field_opt)) = root_local {
                    let is_mut = self
                        .body
                        .locals
                        .get(local.index())
                        .is_some_and(|m| m.flags.contains(LocalFlags::MUTABLE));
                    // Validate target is live and not moved before taking its address.
                    if let Some(track) = state.locals.get(local.index()) {
                        match &track.state {
                            InitState::Uninitialized => {
                                self.emit_error(
                                    expr,
                                    diag_code::USE_BEFORE_INIT,
                                    format!(
                                        "cannot take address of uninitialized local %{}",
                                        local.0
                                    ),
                                );
                            }
                            InitState::Moved { .. } | InitState::MaybeMoved { .. } => {
                                self.emit_error(
                                    expr,
                                    diag_code::USE_AFTER_MOVE,
                                    format!("cannot take address of moved local %{}", local.0),
                                );
                            }
                            InitState::PartialMoved {
                                moved_fields,
                                maybe_moved_fields,
                                ..
                            } => {
                                if let Some(f) = field_opt {
                                    if moved_fields.contains(&f)
                                        || maybe_moved_fields.iter().any(|&(mf, _)| mf == f)
                                    {
                                        self.emit_error(
                                            expr,
                                            diag_code::USE_AFTER_MOVE,
                                            format!(
                                                "cannot take address of moved field {} of local %{}",
                                                f, local.0
                                            ),
                                        );
                                    }
                                } else {
                                    self.emit_error(
                                        expr,
                                        diag_code::PARTIAL_MOVE_USE,
                                        format!(
                                            "cannot take address of partially moved local %{}",
                                            local.0
                                        ),
                                    );
                                }
                            }
                            InitState::Live => {}
                        }
                    }
                    state.acquire_borrow(local, is_mut, field_opt, expr);
                    self.record_param_use(
                        local,
                        if is_mut {
                            AffineParamDisposition::BorrowMut
                        } else {
                            AffineParamDisposition::BorrowRead
                        },
                    );
                    Some(BorrowedValue::Direct(BorrowTarget {
                        owner: local,
                        is_mut,
                        field: field_opt,
                    }))
                } else {
                    self.check_expr(state, target)
                }
            }

            ExprView::ConstAddress { value, .. } => {
                if let Some(bt) = self.check_expr(state, value) {
                    state.release_borrow_target(bt);
                }
                None
            }

            ExprView::ReadPtr(ptr) => {
                let borrow = self.check_expr(state, ptr);
                if let Some(bt) = borrow {
                    bt.each(&mut |slot| {
                        self.record_param_use(slot.owner, AffineParamDisposition::BorrowRead)
                    });
                    state.release_borrow_target(bt);
                } else if let Some((local, _)) = self.resolve_root_local(ptr) {
                    if type_is_pointer(
                        self.pt.fcu,
                        self.body
                            .locals
                            .get(local.index())
                            .map(|m| m.ty.core)
                            .unwrap_or(TermId::UNIT),
                    ) {
                        self.record_param_use(local, AffineParamDisposition::BorrowRead);
                    }
                }
                None
            }

            ExprView::WritePtr { pointer, value } => {
                if let Some(bt) = self.check_expr(state, pointer) {
                    state.release_borrow_target(bt);
                }
                if let Some(bt) = self.check_expr(state, value) {
                    state.release_borrow_target(bt);
                }
                if let Some((local, _)) = self.resolve_root_local(pointer) {
                    self.record_param_use(local, AffineParamDisposition::BorrowMut);
                }
                // Issue 0040 Defect A: overwriting a live `*Linear` pointee in safe code destroys
                // the previous linear value without consuming it (`E7409`).
                if self.unsafe_depth == 0 {
                    let val_ty = if value.is_some() && value.index() < self.body.node_count() {
                        self.body.ty(value).core
                    } else {
                        TermId::VOID
                    };
                    let pointee_ty =
                        if pointer.is_some() && pointer.index() < self.body.node_count() {
                            match self.pt.fcu.pool.view(self.body.ty(pointer).core) {
                                semantic_pool::TermData::Pointer(inner) => inner,
                                _ => TermId::VOID,
                            }
                        } else {
                            TermId::VOID
                        };
                    if self
                        .pt
                        .fcu
                        .requires_exact_use(val_ty, &self.proven_linear_rigids)
                        || self
                            .pt
                            .fcu
                            .requires_exact_use(pointee_ty, &self.proven_linear_rigids)
                    {
                        self.emit_error(
                            expr,
                            diag_code::LINEAR_NOT_CONSUMED,
                            "cannot overwrite live `Linear` value through pointer dereference in safe code; consume or swap the previous value explicitly",
                        );
                    }
                }
                None
            }

            ExprView::PtrField { pointer, .. } | ExprView::PtrAnonField { pointer, .. } => {
                self.check_expr(state, pointer)
            }

            // ── Field Projection (supports multi-level chains, partial moves & temp drops) ─
            ExprView::Field { .. } | ExprView::AnonField { .. } | ExprView::NamedField { .. } => {
                if let ExprView::NamedField { value, .. } = self.body.expr_view(expr)
                    && value.is_some()
                    && value.index() < self.body.node_count()
                    && type_is_pointer(self.pt.fcu, self.body.ty(value).core)
                {
                    if let Some(bt) = self.check_expr(state, value) {
                        state.release_borrow_target(bt);
                    }
                    return None;
                }
                let (root_expr, steps) = self.resolve_field_chain(expr);
                let leaf_ty = self.body.ty(expr).core;
                let root_carries_oneshot = matches!(self.body.expr_view(root_expr), ExprView::Local(local) if state
                    .locals
                    .get(local.index())
                    .is_some_and(|t| t.is_oneshot_closure))
                    && type_may_contain_closure(self.pt.fcu, leaf_ty, 0);
                let leaf_is_copy = !root_carries_oneshot
                    && is_copy_with_proven_rigids(
                        self.pt,
                        leaf_ty,
                        self.provider,
                        &self.proven_copy_rigids,
                        0,
                    );
                if let ExprView::Local(local) = self.body.expr_view(root_expr) {
                    let first_field = steps.first().copied().flatten();
                    if leaf_is_copy {
                        // Reading a Copy leaf through a multi-level chain (`w.inner.id`, `s.a.id`)
                        // checks readability of the root/prefix without moving intermediate fields
                        // (Issue 0033).
                        if let Some(fidx) = first_field {
                            self.use_local_field(state, local, fidx, true, expr);
                        } else {
                            self.check_local_readable(state, local, None, expr);
                        }
                        return state.clone_held_borrow(local, &steps, expr);
                    }
                    if steps.len() == 1 {
                        if let Some(fidx) = first_field {
                            self.use_local_field(state, local, fidx, false, expr);
                            if root_carries_oneshot {
                                self.last_expr_is_oneshot_closure = true;
                            }
                            return state.clone_held_borrow(local, &steps, expr);
                        }
                    } else if let Some(fidx) = first_field {
                        // Issue 0234 / 0263: walk the entire projection chain `steps` across
                        // arbitrary nesting depth. A single top-level `PartialMoved` index cannot
                        // track deeper siblings, so reject if ANY aggregate along `steps` has
                        // custom `Drop` or ANY unmoved sibling at depth >= 1 requires `Drop` or
                        // `Linear` consumption.
                        let local_ty = self
                            .body
                            .locals
                            .get(local.index())
                            .map_or(TermId::VOID, |m| m.ty.core);
                        let mut cur_ty = local_ty;
                        let mut has_custom_drop = false;
                        let mut has_linear_sibling = false;
                        let mut has_drop_sibling = false;
                        for (depth, step_opt) in steps.iter().enumerate() {
                            let (fields, agg_has_drop) = self.extract_aggregate_field_tys(cur_ty);
                            if agg_has_drop {
                                has_custom_drop = true;
                            }
                            let step_fidx = *step_opt;
                            if depth >= 1 {
                                for (i, &(_, ft)) in fields.iter().enumerate() {
                                    if step_fidx != Some(i as u32) {
                                        if self
                                            .pt
                                            .fcu
                                            .requires_exact_use(ft, &self.proven_linear_rigids)
                                        {
                                            has_linear_sibling = true;
                                        }
                                        if self.provider.needs_drop_type(self.pt, ft) {
                                            has_drop_sibling = true;
                                        }
                                    }
                                }
                            }
                            cur_ty = step_fidx
                                .and_then(|fi| fields.get(fi as usize).map(|&(_, ft)| ft))
                                .unwrap_or(TermId::VOID);
                        }
                        if has_linear_sibling {
                            self.emit_error(
                                expr,
                                diag_code::LINEAR_NOT_CONSUMED,
                                format!(
                                    "cannot move nested field out of local %{} while sibling `Linear` field would remain unconsumed",
                                    local.0
                                ),
                            );
                        }
                        if has_custom_drop || has_drop_sibling {
                            self.emit_error(
                                expr,
                                diag_code::PARTIAL_MOVE_USE,
                                format!(
                                    "cannot move nested non-Copy field out of local %{} while parent/sibling requires cleanup",
                                    local.0
                                ),
                            );
                        }
                        self.use_local_field(state, local, fidx, false, expr);
                        return state.clone_held_borrow(local, &steps, expr);
                    }
                    self.use_local_value(state, local, expr);
                    return None;
                }

                // Temporary rvalue projection (`make(7, log.ref).id`, `make_tok().id`, Issue 0045):
                // evaluate `root_expr` once, enforce `Linear` consumption (`E7409`), and record
                // implicit `Drop` root(s) for the discarded temporary or unmoved sibling fields.
                let projected = self.check_expr(state, root_expr).and_then(|value| {
                    let field = value.project(&steps);
                    if let Some(selected) = &field {
                        selected.each(&mut |bt| {
                            state.acquire_borrow(bt.owner, bt.is_mut, bt.field, expr)
                        });
                    }
                    state.release_borrow_target(value);
                    field
                });
                if root_expr.is_some() && root_expr.index() < self.body.node_count() {
                    let root_ty = self.body.ty(root_expr).core;
                    if !type_is_pointer(self.pt.fcu, root_ty) {
                        if leaf_is_copy {
                            if self
                                .pt
                                .fcu
                                .requires_exact_use(root_ty, &self.proven_linear_rigids)
                            {
                                self.emit_error(
                                    expr,
                                    diag_code::LINEAR_NOT_CONSUMED,
                                    "cannot project field from temporary `Linear` value without consuming it",
                                );
                            } else if self.provider.needs_drop_type(self.pt, root_ty) {
                                self.has_implicit_drop = true;
                                self.record_drop_root(root_ty);
                            }
                        } else {
                            // Issue 0263: walk every level of `steps` on temporary rvalue
                            // projections so intermediate custom `Drop`, `Linear` siblings, and
                            // intermediate `Drop` siblings at depth >= 1 are never skipped.
                            let mut unmoved_linear = false;
                            let mut cur_ty = root_ty;
                            for (depth, step_opt) in steps.iter().enumerate() {
                                let (agg_fields, has_custom_drop) =
                                    self.extract_aggregate_field_tys(cur_ty);
                                if has_custom_drop {
                                    self.emit_error(
                                        expr,
                                        diag_code::PARTIAL_MOVE_USE,
                                        "cannot move non-Copy field out of temporary value that implements `Drop`",
                                    );
                                }
                                if agg_fields.is_empty() {
                                    if self
                                        .pt
                                        .fcu
                                        .requires_exact_use(cur_ty, &self.proven_linear_rigids)
                                    {
                                        unmoved_linear = true;
                                    }
                                    break;
                                }
                                let step_fidx = *step_opt;
                                for (fi, &(_, ft)) in agg_fields.iter().enumerate() {
                                    if step_fidx == Some(fi as u32) {
                                        continue;
                                    }
                                    if self
                                        .pt
                                        .fcu
                                        .requires_exact_use(ft, &self.proven_linear_rigids)
                                    {
                                        unmoved_linear = true;
                                    }
                                    if !is_copy_with_proven_rigids(
                                        self.pt,
                                        ft,
                                        self.provider,
                                        &self.proven_copy_rigids,
                                        0,
                                    ) && self.provider.needs_drop_type(self.pt, ft)
                                    {
                                        if depth >= 1 {
                                            self.emit_error(
                                                expr,
                                                diag_code::PARTIAL_MOVE_USE,
                                                "cannot move nested non-Copy field out of temporary value while intermediate sibling requires `Drop`",
                                            );
                                        } else {
                                            self.has_implicit_drop = true;
                                            self.record_drop_root(ft);
                                        }
                                    }
                                }
                                cur_ty = step_fidx
                                    .and_then(|fi| agg_fields.get(fi as usize).map(|&(_, ft)| ft))
                                    .unwrap_or(TermId::VOID);
                            }
                            if unmoved_linear {
                                self.emit_error(
                                    expr,
                                    diag_code::LINEAR_NOT_CONSUMED,
                                    "temporary `Linear` value has unconsumed linear field(s) after projection",
                                );
                            }
                        }
                    }
                }
                projected
            }

            // ── Calls & Intrinsics ──────────────────────────────────────────
            ExprView::Call {
                callee,
                arguments,
                env_arguments,
                ..
            } => {
                // Calling a closure/fn value borrows the callee rather than consuming/moving it.
                if let Some((local, field)) = self.resolve_root_local(callee) {
                    self.check_local_readable(state, local, field, callee);
                    if field.is_none() {
                        if let Some(track) = state.locals.get_mut(local.index()) {
                            track.callable_invocations =
                                track.callable_invocations.saturating_add(1);
                            if track.callable_invocations >= 2 {
                                let origin = track
                                    .callable_origin_param
                                    .map(|p| p as usize)
                                    .unwrap_or(local.index());
                                if origin < self.param_callable_multi.len() {
                                    self.param_callable_multi[origin] = true;
                                }
                            }
                            if track.is_oneshot_closure && matches!(track.state, InitState::Live) {
                                track.state = InitState::Moved { move_expr: expr };
                                self.note_local_moved(local);
                            }
                        }
                        self.note_callable_invoked(local);
                    }
                } else if let Some(bt) = self.check_expr(state, callee) {
                    state.release_borrow_target(bt);
                }
                let callee_decl = crate::provider::extract_direct_callee_decl(self.body, callee);
                let is_async_spawn = callee_decl.is_some()
                    && self.pt.fcu.protocols.async_spawn_task_fn == callee_decl;
                let caller_module = self
                    .pt
                    .fcu
                    .decls
                    .meta(fcu::DeclId(self.unit.id))
                    .map_or(fcu::ModuleId(0), |m| m.module);
                let callee_contract = if !is_async_spawn {
                    callee_decl
                        .and_then(|cd| self.oracle.resolve_callee(self.pt, caller_module, cd).ok())
                } else {
                    None
                };
                let mut temp_borrows: SmallVec<[BorrowedValue; 4]> = SmallVec::new();
                let mut any_arg_oneshot = false;
                for (arg_idx, arg) in arguments.iter().enumerate() {
                    let arg_local_root = self.resolve_root_local(arg.value);
                    let arg_local_is_oneshot = arg_local_root.is_some_and(|(l, f)| {
                        f.is_none()
                            && state
                                .locals
                                .get(l.index())
                                .is_some_and(|t| t.is_oneshot_closure)
                    });
                    let arg_local_is_linear = arg_local_root.is_some_and(|(l, f)| {
                        f.is_none()
                            && state
                                .locals
                                .get(l.index())
                                .is_some_and(|t| t.is_linear_closure)
                    });
                    self.last_expr_is_oneshot_closure = false;
                    self.last_expr_is_linear_closure = false;
                    if let Some(bt) = self.check_expr(state, arg.value) {
                        temp_borrows.push(bt);
                    }
                    let arg_is_oneshot = arg_local_is_oneshot || self.last_expr_is_oneshot_closure;
                    if arg_is_oneshot {
                        any_arg_oneshot = true;
                    }
                    let arg_is_linear = arg_local_is_linear || self.last_expr_is_linear_closure;
                    let param_is_multi = if is_async_spawn {
                        false
                    } else if let Some(ref contract) = callee_contract {
                        contract.param_contracts.get(arg_idx).is_some_and(|pc| {
                            pc.ptr_attrs.contains(PointerParamAttrs::CALLABLE_MULTI)
                        })
                    } else {
                        true
                    };
                    if param_is_multi {
                        if let Some((l, None)) = arg_local_root {
                            let origin = state
                                .locals
                                .get(l.index())
                                .and_then(|t| t.callable_origin_param)
                                .map(|p| p as usize)
                                .unwrap_or(l.index());
                            if origin < self.param_callable_multi.len() {
                                self.param_callable_multi[origin] = true;
                            }
                        }
                        if arg_is_oneshot && !self.checked_repeatable_boundary(arg.value) {
                            self.emit_error(
                                arg.value,
                                diag_code::USE_AFTER_MOVE,
                                "cannot pass closure consuming an affine capture to multi-callable parameter",
                            );
                        }
                    } else {
                        if arg_is_linear {
                            self.emit_error(
                                arg.value,
                                diag_code::LINEAR_NOT_CONSUMED,
                                "cannot pass closure capturing a `Linear` value to a function parameter without exact-once invocation guarantee",
                            );
                        }
                        if let Some((l, None)) = arg_local_root
                            && self
                                .body
                                .locals
                                .get(l.index())
                                .is_some_and(|m| type_is_callable(self.pt.fcu, m.ty.core))
                            && let Some(track) = state.locals.get_mut(l.index())
                        {
                            track.callable_invocations =
                                track.callable_invocations.saturating_add(1);
                            if track.callable_invocations >= 2 {
                                let origin = track
                                    .callable_origin_param
                                    .map(|p| p as usize)
                                    .unwrap_or(l.index());
                                if origin < self.param_callable_multi.len() {
                                    self.param_callable_multi[origin] = true;
                                }
                            }
                        }
                    }
                }
                for env_arg in env_arguments.iter() {
                    if let Some(bt) = self.check_expr(state, env_arg) {
                        temp_borrows.push(bt);
                    }
                }
                self.last_expr_is_oneshot_closure = any_arg_oneshot
                    && type_may_contain_closure(self.pt.fcu, self.body.ty(expr).core, 0);
                self.check_call_effects(
                    state,
                    expr,
                    callee,
                    callee_contract.as_ref().map(|c| c.effect_row),
                    callee_contract
                        .as_ref()
                        .is_some_and(|c| c.flags.contains(VerifyFlags::HAS_NON_DIRECT_EFFECT)),
                );
                let call_may_unwind = callee_contract.as_ref().is_none_or(|c| {
                    !c.flags.contains(VerifyFlags::NO_TRAP_OR_UNWIND)
                        || c.flags.contains(VerifyFlags::HAS_NON_DIRECT_EFFECT)
                });
                if call_may_unwind {
                    self.mark_live_drops_across_unwind(state);
                }
                // Release temporary borrows created solely for call arguments once the call returns.
                if self.body.ty(expr).core == TermId::NEVER {
                    for bt in temp_borrows {
                        state.release_borrow_target(bt);
                    }
                    state.diverged = true;
                    return None;
                }
                let returns_ptr = type_is_pointer(self.pt.fcu, self.body.ty(expr).core)
                    && !self.callee_returns_allocation_only(callee_decl);
                if returns_ptr {
                    let mut temps = temp_borrows.into_iter();
                    let propagated = temps.next();
                    for bt in temps {
                        state.release_borrow_target(bt);
                    }
                    propagated
                } else {
                    for bt in temp_borrows {
                        state.release_borrow_target(bt);
                    }
                    None
                }
            }

            ExprView::CallSimple { callee, arguments } => {
                // Calling a closure/fn value borrows the callee unless it is a one-shot closure
                // that consumes an affine capture by move, in which case calling it consumes it!
                if let Some((local, field)) = self.resolve_root_local(callee) {
                    self.check_local_readable(state, local, field, callee);
                    if field.is_none() {
                        if let Some(track) = state.locals.get_mut(local.index()) {
                            track.callable_invocations =
                                track.callable_invocations.saturating_add(1);
                            if track.callable_invocations >= 2 {
                                let origin = track
                                    .callable_origin_param
                                    .map(|p| p as usize)
                                    .unwrap_or(local.index());
                                if origin < self.param_callable_multi.len() {
                                    self.param_callable_multi[origin] = true;
                                }
                            }
                            if track.is_oneshot_closure && matches!(track.state, InitState::Live) {
                                track.state = InitState::Moved { move_expr: expr };
                                self.note_local_moved(local);
                            }
                        }
                        self.note_callable_invoked(local);
                    }
                } else if let Some(bt) = self.check_expr(state, callee) {
                    state.release_borrow_target(bt);
                }
                let callee_decl = crate::provider::extract_direct_callee_decl(self.body, callee);
                let is_async_spawn = callee_decl.is_some()
                    && self.pt.fcu.protocols.async_spawn_task_fn == callee_decl;
                let caller_module = self
                    .pt
                    .fcu
                    .decls
                    .meta(fcu::DeclId(self.unit.id))
                    .map_or(fcu::ModuleId(0), |m| m.module);
                let callee_contract = if !is_async_spawn {
                    callee_decl
                        .and_then(|cd| self.oracle.resolve_callee(self.pt, caller_module, cd).ok())
                } else {
                    None
                };
                let mut temp_borrows: SmallVec<[BorrowedValue; 4]> = SmallVec::new();
                let mut any_arg_oneshot = false;
                for (arg_idx, arg) in arguments.iter().enumerate() {
                    let arg_local_root = self.resolve_root_local(arg);
                    let arg_local_is_oneshot = arg_local_root.is_some_and(|(l, f)| {
                        f.is_none()
                            && state
                                .locals
                                .get(l.index())
                                .is_some_and(|t| t.is_oneshot_closure)
                    });
                    let arg_local_is_linear = arg_local_root.is_some_and(|(l, f)| {
                        f.is_none()
                            && state
                                .locals
                                .get(l.index())
                                .is_some_and(|t| t.is_linear_closure)
                    });
                    self.last_expr_is_oneshot_closure = false;
                    self.last_expr_is_linear_closure = false;
                    if let Some(bt) = self.check_expr(state, arg) {
                        temp_borrows.push(bt);
                    }
                    let arg_is_oneshot = arg_local_is_oneshot || self.last_expr_is_oneshot_closure;
                    if arg_is_oneshot {
                        any_arg_oneshot = true;
                    }
                    let arg_is_linear = arg_local_is_linear || self.last_expr_is_linear_closure;
                    let param_is_multi = if is_async_spawn {
                        false
                    } else if let Some(ref contract) = callee_contract {
                        contract.param_contracts.get(arg_idx).is_some_and(|pc| {
                            pc.ptr_attrs.contains(PointerParamAttrs::CALLABLE_MULTI)
                        })
                    } else {
                        true
                    };
                    if param_is_multi {
                        if let Some((l, None)) = arg_local_root {
                            let origin = state
                                .locals
                                .get(l.index())
                                .and_then(|t| t.callable_origin_param)
                                .map(|p| p as usize)
                                .unwrap_or(l.index());
                            if origin < self.param_callable_multi.len() {
                                self.param_callable_multi[origin] = true;
                            }
                        }
                        if arg_is_oneshot && !self.checked_repeatable_boundary(arg) {
                            self.emit_error(
                                arg,
                                diag_code::USE_AFTER_MOVE,
                                "cannot pass closure consuming an affine capture to multi-callable parameter",
                            );
                        }
                    } else {
                        if arg_is_linear {
                            self.emit_error(
                                arg,
                                diag_code::LINEAR_NOT_CONSUMED,
                                "cannot pass closure capturing a `Linear` value to a function parameter without exact-once invocation guarantee",
                            );
                        }
                        if let Some((l, None)) = arg_local_root
                            && self
                                .body
                                .locals
                                .get(l.index())
                                .is_some_and(|m| type_is_callable(self.pt.fcu, m.ty.core))
                            && let Some(track) = state.locals.get_mut(l.index())
                        {
                            track.callable_invocations =
                                track.callable_invocations.saturating_add(1);
                            if track.callable_invocations >= 2 {
                                let origin = track
                                    .callable_origin_param
                                    .map(|p| p as usize)
                                    .unwrap_or(l.index());
                                if origin < self.param_callable_multi.len() {
                                    self.param_callable_multi[origin] = true;
                                }
                            }
                        }
                    }
                }
                self.last_expr_is_oneshot_closure = any_arg_oneshot
                    && type_may_contain_closure(self.pt.fcu, self.body.ty(expr).core, 0);
                self.check_call_effects(
                    state,
                    expr,
                    callee,
                    callee_contract.as_ref().map(|c| c.effect_row),
                    callee_contract
                        .as_ref()
                        .is_some_and(|c| c.flags.contains(VerifyFlags::HAS_NON_DIRECT_EFFECT)),
                );
                let call_may_unwind = callee_contract.as_ref().is_none_or(|c| {
                    !c.flags.contains(VerifyFlags::NO_TRAP_OR_UNWIND)
                        || c.flags.contains(VerifyFlags::HAS_NON_DIRECT_EFFECT)
                });
                if call_may_unwind {
                    self.mark_live_drops_across_unwind(state);
                }
                if self.body.ty(expr).core == TermId::NEVER {
                    for bt in temp_borrows {
                        state.release_borrow_target(bt);
                    }
                    state.diverged = true;
                    return None;
                }
                let returns_ptr = type_is_pointer(self.pt.fcu, self.body.ty(expr).core)
                    && !self.callee_returns_allocation_only(callee_decl);
                if returns_ptr {
                    let mut temps = temp_borrows.into_iter();
                    let propagated = temps.next();
                    for bt in temps {
                        state.release_borrow_target(bt);
                    }
                    propagated
                } else {
                    for bt in temp_borrows {
                        state.release_borrow_target(bt);
                    }
                    None
                }
            }

            ExprView::Intrinsic { inputs, .. } => {
                for inp in inputs.iter() {
                    if let Some(bt) = self.check_expr(state, inp) {
                        state.release_borrow_target(bt);
                    }
                }
                None
            }

            ExprView::DynCast {
                value,
                subject,
                by_pointer,
                env_arguments,
                ..
            } => {
                // Issue 0061: erasing a `Linear` concrete type into a non-linear `dyn Trait`
                // by value silently discards its linear consumption obligation (`E7409`).
                if !by_pointer {
                    let val_ty = if value.is_some() && value.index() < self.body.node_count() {
                        self.body.ty(value).core
                    } else {
                        TermId::VOID
                    };
                    if is_linear_with_proven_rigids(
                        self.pt.fcu,
                        subject.core,
                        &self.proven_linear_rigids,
                        0,
                    ) || is_linear_with_proven_rigids(
                        self.pt.fcu,
                        val_ty,
                        &self.proven_linear_rigids,
                        0,
                    ) {
                        self.emit_error(
                            expr,
                            diag_code::LINEAR_NOT_CONSUMED,
                            "cannot erase `Linear` value into non-linear `dyn` trait object by value; consume the linear value explicitly or borrow it via `.ref.dyn(...)`",
                        );
                    }
                }
                if let Some(bt) = self.check_expr(state, value) {
                    state.release_borrow_target(bt);
                }
                for e in env_arguments.iter() {
                    if e.is_some() && e.index() < self.body.node_count() {
                        let ety = self.body.ty(e).core;
                        if is_linear_with_proven_rigids(
                            self.pt.fcu,
                            ety,
                            &self.proven_linear_rigids,
                            0,
                        ) {
                            self.emit_error(
                                e,
                                diag_code::LINEAR_NOT_CONSUMED,
                                "cannot capture `Linear` value into `dyn` trait object environment",
                            );
                        }
                    }
                    if let Some(bt) = self.check_expr(state, e) {
                        state.release_borrow_target(bt);
                    }
                }
                self.last_expr_is_owned_dyn = !by_pointer;
                None
            }

            ExprView::DynCall {
                receiver,
                interface,
                member,
                by_value_receiver,
                arguments,
                ..
            } => {
                let mut recv_borrow: Option<BorrowedValue> = None;
                if !by_value_receiver {
                    // `*self` trait method dispatch borrows the trait-object receiver without
                    // moving it, so `p: dyn Trait` remains live for subsequent calls and scope-exit
                    // `DropTraitObject` cleanup (Issue 0061).
                    if let Some((local, field_opt)) = self.resolve_root_local(receiver) {
                        if let Some(track) = state.locals.get(local.index()) {
                            match &track.state {
                                InitState::Uninitialized => {
                                    self.emit_error(
                                        receiver,
                                        diag_code::USE_BEFORE_INIT,
                                        format!(
                                            "cannot call method on uninitialized local %{}",
                                            local.0
                                        ),
                                    );
                                }
                                InitState::Moved { .. } | InitState::MaybeMoved { .. } => {
                                    self.emit_error(
                                        receiver,
                                        diag_code::USE_AFTER_MOVE,
                                        format!("cannot call method on moved local %{}", local.0),
                                    );
                                }
                                InitState::PartialMoved {
                                    moved_fields,
                                    maybe_moved_fields,
                                    ..
                                } => {
                                    if let Some(f) = field_opt {
                                        if moved_fields.contains(&f)
                                            || maybe_moved_fields.iter().any(|&(mf, _)| mf == f)
                                        {
                                            self.emit_error(
                                                receiver,
                                                diag_code::USE_AFTER_MOVE,
                                                format!(
                                                    "cannot call method on moved field {} of local %{}",
                                                    f, local.0
                                                ),
                                            );
                                        }
                                    } else {
                                        self.emit_error(
                                            receiver,
                                            diag_code::PARTIAL_MOVE_USE,
                                            format!(
                                                "cannot call method on partially moved local %{}",
                                                local.0
                                            ),
                                        );
                                    }
                                }
                                InitState::Live => {}
                            }
                        }
                        let is_mut = self
                            .body
                            .locals
                            .get(local.index())
                            .is_some_and(|m| m.flags.contains(LocalFlags::MUTABLE));
                        state.acquire_borrow(local, is_mut, field_opt, expr);
                        self.record_param_use(
                            local,
                            if is_mut {
                                AffineParamDisposition::BorrowMut
                            } else {
                                AffineParamDisposition::BorrowRead
                            },
                        );
                        recv_borrow = Some(BorrowedValue::Direct(BorrowTarget {
                            owner: local,
                            is_mut,
                            field: field_opt,
                        }));
                    } else {
                        if let Some(bt) = self.check_expr(state, receiver) {
                            recv_borrow = Some(bt);
                        }
                        if receiver.is_some() && receiver.index() < self.body.node_count() {
                            let rty = self.body.ty(receiver).core;
                            if !is_copy_with_proven_rigids(
                                self.pt,
                                rty,
                                self.provider,
                                &self.proven_copy_rigids,
                                0,
                            ) && self.provider.needs_drop_type(self.pt, rty)
                            {
                                self.has_implicit_drop = true;
                                self.record_drop_root(rty);
                            }
                        }
                    }
                } else {
                    // Issue 0152: by-value `self` dispatch on a `dyn Trait` value bitwise-loads
                    // and moves/consumes the concrete `Self` value. Invoking it on a borrowed
                    // `x.ref.dyn(Trait)` view or non-owning `dyn Trait` parameter/field/return
                    // causes double-free, double/triple-drop, and `Linear` double-consumption
                    // unless the trait requires `Copy`!
                    self.last_expr_is_owned_dyn = false;
                    let recv_local_owned = matches!(
                        self.body.expr_view(receiver),
                        ExprView::Local(l)
                            if state
                                .locals
                                .get(l.index())
                                .is_some_and(|t| t.is_owned_dyn)
                    );
                    if let Some(bt) = self.check_expr(state, receiver) {
                        state.release_borrow_target(bt);
                    }
                    let recv_owned_dyn =
                        recv_local_owned || std::mem::take(&mut self.last_expr_is_owned_dyn);
                    if !recv_owned_dyn && !trait_implies_copy(self.pt.fcu, interface, 0) {
                        let method_name = self.decl_short_name(member);
                        self.emit_error(
                            expr,
                            diag_code::MOVE_WHILE_BORROWED,
                            format!(
                                "cannot invoke by-value `self` method `{method_name}` on borrowed or non-owning `dyn` trait object: borrowed `dyn` views cannot move or consume their referent"
                            ),
                        );
                    }
                }
                for arg in arguments.iter() {
                    if let Some(bt) = self.check_expr(state, arg.value) {
                        state.release_borrow_target(bt);
                    }
                }
                if let Some(bt) = recv_borrow {
                    state.release_borrow_target(bt);
                }
                self.last_expr_is_owned_dyn = false;
                // Issue 0193: enforce `Linear` consumption across `dyn Trait` calls whose
                // trait method signature declares non-`DirectPassing` (capturing/abortable) effects.
                let member_row = self
                    .pt
                    .fcu
                    .decls
                    .sigs
                    .get(member.0)
                    .map(|s| crate::provider::inspect_fn_signature(self.pt.fcu, s.sig).2);
                self.check_call_effects(state, expr, ExprId::NONE, member_row, false);
                self.mark_live_drops_across_unwind(state);
                if self.body.ty(expr).core == TermId::NEVER {
                    state.diverged = true;
                }
                None
            }

            // ── Optional, Error Results & Algebraic Effects ─────────────────
            ExprView::OptionalPresent(inner) => self.check_expr(state, inner),

            ExprView::ErrorConvert { conversion, value } => {
                if let Some(bt) = self.check_expr(state, value) {
                    state.release_borrow_target(bt);
                }
                if conversion == ErrorConversion::Failure {
                    // Failure conversion unwinds current scope chain on error exit.
                    self.record_exit_cleanup_roots(
                        state,
                        expr,
                        "before early error/optional propagation",
                    );
                }
                None
            }

            ExprView::EffectResume(inner) => {
                let res = self.check_expr(state, inner);
                let active_k = self.active_handler_continuations.last().copied().flatten();
                if let Some(k_local) = active_k {
                    if let Some(track) = state.locals.get(k_local.index()) {
                        if matches!(
                            track.state,
                            InitState::Moved { .. } | InitState::MaybeMoved { .. }
                        ) {
                            self.emit_error(
                                expr,
                                diag_code::USE_AFTER_MOVE,
                                format!(
                                    "cannot resume continuation %{}: continuation was already moved or resumed",
                                    k_local.0
                                ),
                            );
                        }
                    }
                    self.use_local_value(state, k_local, expr);
                }
                // Issue 0043 Defect A, Issue 0048 & Issue 0259: `resume(...)` in ANY repeatable
                // (non-`DirectPassing`) handler arm re-enters the handled computation (which may
                // invoke the handler arm again), so verify no outer non-Copy local was moved
                // without reinitialization BEFORE resuming (even if a diverging tail follows).
                // For `Capturing` handlers, also emit arm-scope cleanup sites (plus `Linear`
                // consumption checks) before switching stacks.
                if let Some((min_depth, pre_arm_locals, already_reported, is_capturing)) =
                    self.capturing_handler_frames.last().cloned()
                {
                    let newly_reported = self.verify_handler_arm_moves(
                        &pre_arm_locals,
                        &state.locals,
                        &already_reported,
                        expr,
                    );
                    if let Some(frame) = self.capturing_handler_frames.last_mut() {
                        frame.2.extend(newly_reported);
                    }
                    if is_capturing {
                        let start = min_depth.min(state.scopes.len());
                        let arm_scopes: Vec<ScopeFrame> = state.scopes[start..].to_vec();
                        for frame in arm_scopes.iter().rev() {
                            for &obs in frame.observe_locals.iter().rev() {
                                state.release_borrow_held_by(obs);
                            }
                            for &local in frame.locals.iter().rev() {
                                if Some(local) == active_k {
                                    continue;
                                }
                                state.release_borrow_held_by(local);
                                let idx = local.index();
                                if idx >= state.locals.len() {
                                    continue;
                                }
                                let ty = self.body.locals[idx].ty.core;
                                if state.locals[idx].requires_linear_use(self.local_is_linear[idx])
                                {
                                    let st_clone = state.locals[idx].state.clone();
                                    self.check_linear_local_consumed(
                                        local,
                                        ty,
                                        &st_clone,
                                        expr,
                                        "before resuming continuation",
                                    );
                                }
                                if self.body.locals[idx]
                                    .flags
                                    .contains(LocalFlags::STACK_POOL_GUARD)
                                {
                                    if matches!(state.locals[idx].state, InitState::Live) {
                                        self.emit_cleanup_site(
                                            expr,
                                            CleanupAction::RestoreStackPool,
                                            local,
                                            ty,
                                        );
                                        state.locals[idx].state =
                                            InitState::Moved { move_expr: expr };
                                    }
                                    continue;
                                }
                                if !self.local_needs_drop[idx] {
                                    continue;
                                }
                                match state.locals[idx].state.clone() {
                                    InitState::Live => {
                                        self.emit_cleanup_site(
                                            expr,
                                            CleanupAction::ScopeExitDrop,
                                            local,
                                            ty,
                                        );
                                        state.locals[idx].state =
                                            InitState::Moved { move_expr: expr };
                                    }
                                    InitState::MaybeMoved { .. } => {
                                        self.emit_maybe_moved_drop(
                                            expr,
                                            local,
                                            ty,
                                            &state.locals[idx],
                                        );
                                        state.locals[idx].state =
                                            InitState::Moved { move_expr: expr };
                                    }
                                    InitState::PartialMoved {
                                        moved_fields,
                                        maybe_moved_fields,
                                        ..
                                    } => {
                                        let mut all_moved: SmallVec<[u32; 4]> =
                                            moved_fields.clone();
                                        for &(mf, _) in &maybe_moved_fields {
                                            if !all_moved.contains(&mf) {
                                                all_moved.push(mf);
                                            }
                                        }
                                        self.check_partial_move_user_drop(
                                            local, ty, &all_moved, expr,
                                        );
                                        self.emit_partial_field_drops(
                                            expr,
                                            local,
                                            ty,
                                            &moved_fields,
                                            &maybe_moved_fields,
                                        );
                                        state.locals[idx].state =
                                            InitState::Moved { move_expr: expr };
                                    }
                                    InitState::Moved { .. } | InitState::Uninitialized => {}
                                }
                            }
                        }
                    }
                }
                res
            }

            ExprView::EffectComputation { body, .. } => {
                let mut inner_state = state.clone();
                self.check_expr(&mut inner_state, body);
                None
            }

            ExprView::EffectRun { computation, .. } => self.check_expr(state, computation),

            ExprView::EffectRequest {
                operation,
                abi,
                arguments,
                ..
            } => {
                for arg in arguments.iter() {
                    if let Some(bt) = self.check_expr(state, arg) {
                        state.release_borrow_target(bt);
                    }
                }
                if abi == body_ir::EffectAbi::DirectPassing {
                    // Issue 0040 Defect E: `direct_passing` reads a pre-installed value and cannot
                    // suspend or abort, so live `Linear` / `Drop` locals remain valid across it.
                    // Issue 0034 (DP34-A): if the delivered value is non-`Copy`, requesting it
                    // consumes the installed slot (at most once).
                    let res_ty = self.body.ty(expr).core;
                    if res_ty != TermId::VOID
                        && res_ty != TermId::UNIT
                        && !is_copy_with_proven_rigids(
                            self.pt,
                            res_ty,
                            self.provider,
                            &self.proven_copy_rigids,
                            0,
                        )
                    {
                        self.consume_direct_passing_slot(state, operation.declaration, expr);
                    }
                } else {
                    // Effect request may suspend or abort to handler: ensure live locals have drop roots
                    // and mark them as live across an unwind/suspend point for OSDCU.
                    self.mark_live_drops_across_unwind(state);
                    self.record_exit_cleanup_roots(
                        state,
                        expr,
                        "before a potentially aborting effect request",
                    );
                }
                None
            }

            ExprView::EffectHandle {
                computation,
                handlers,
                ..
            } => {
                // Phase 1 (Issues 0034, 0048 & 0068): `DirectPassing` handlers evaluate ONCE at
                // installation time BEFORE `computation`, mutating `state` (so moves of outer
                // non-Copy locals propagate) and installing affine/linear/drop tracking slots
                // tagged with this handler's scope depth so `break`/`continue`/`return`/diverging
                // later arms check and unwind them accurately.
                let handler_scope_depth = state.scopes.len();
                self.active_dp_handler_frames
                    .push((handler_scope_depth, SmallVec::new()));
                let mut has_non_dp = false;
                for h in handlers.iter() {
                    if h.abi != body_ir::EffectAbi::DirectPassing {
                        has_non_dp = true;
                        continue;
                    }
                    let mut install_site = expr;
                    let mut arm_ret_ty = TermId::VOID;
                    for arm in h.arms() {
                        install_site = arm.body;
                        if arm.body.is_some() && arm.body.index() < self.body.node_count() {
                            arm_ret_ty = self.body.ty(arm.body).core;
                        }
                        state.push_scope();
                        let arm_init_site = if arm.body.is_some() { arm.body } else { expr };
                        self.bind_pattern(state, arm.pattern, arm_init_site);
                        if arm.guard.is_some() {
                            self.check_expr(state, arm.guard);
                        }
                        if let Some(bt) = self.check_expr(state, arm.body) {
                            state.release_borrow_target(bt);
                        }
                        self.exit_top_scope(state, arm.body);
                        if state.diverged {
                            break;
                        }
                    }
                    if state.diverged {
                        break;
                    }
                    let op_args_slice: SmallVec<[TermId; 8]> =
                        self.pt.fcu.pool.term_slice(h.operation.arguments);
                    let ret_ty = self
                        .direct_passing_op_return_ty(h.operation.declaration, &op_args_slice)
                        .unwrap_or(arm_ret_ty);
                    let is_lin = self
                        .pt
                        .fcu
                        .requires_exact_use(ret_ty, &self.proven_linear_rigids);
                    let is_cp = !is_lin
                        && is_copy_with_proven_rigids(
                            self.pt,
                            ret_ty,
                            self.provider,
                            &self.proven_copy_rigids,
                            0,
                        );
                    if !is_cp && ret_ty != TermId::VOID && ret_ty != TermId::UNIT {
                        if !is_lin && self.provider.needs_drop_type(self.pt, ret_ty) {
                            self.has_implicit_drop = true;
                            self.record_drop_root(ret_ty);
                        }
                        let prev = state.set_dp_slot(h.operation.declaration, InitState::Live);
                        if let Some((_, frame_slots)) = self.active_dp_handler_frames.last_mut() {
                            frame_slots.push((h.operation.declaration, prev, is_lin, install_site));
                        }
                    }
                }

                let dp_diverged = state.diverged;

                // Phase 2: evaluate handled computation.
                if has_non_dp && !state.diverged {
                    self.mark_live_drops_across_unwind(state);
                }
                let mut pre_comp_state = state.clone();
                if !state.diverged {
                    self.check_expr(state, computation);
                }
                let comp_diverged = state.diverged;

                // Phase 3 (Issue 0034 DP34-C & Issue 0068): pop this handler's DP frame, record
                // any unconsumed `Linear` `DirectPassing` slots (enforced below whenever any exit
                // path from `EffectHandle` returns normally), and restore shadowed slots on both
                // `state` and `pre_comp_state`.
                let installed_dp_slots = self
                    .active_dp_handler_frames
                    .pop()
                    .map(|(_, slots)| slots)
                    .unwrap_or_default();
                let mut unconsumed_linear_dp: SmallVec<[(fcu::DeclId, ExprId); 2]> =
                    SmallVec::new();
                for (op_decl, prev, is_lin, install_site) in installed_dp_slots.into_iter().rev() {
                    if is_lin
                        && !matches!(state.dp_slot_state(op_decl), Some(InitState::Moved { .. }))
                    {
                        unconsumed_linear_dp.push((op_decl, install_site));
                    }
                    state.restore_dp_slot(op_decl, prev.clone());
                    pre_comp_state.restore_dp_slot(op_decl, prev);
                }

                if dp_diverged {
                    state.diverged = true;
                    return None;
                }

                // Phase 4 (Issue 0048, 0043A & 0135): check repeatable handlers (`Direct`,
                // `Capturing`, `Async`). Every arm may execute 0, 1, or N times, so moving an
                // outer non-Copy local without reinitializing it is rejected with `E7406`.
                // For `Capturing` handlers, soundly join EVERY reachable normal exit state
                // (`computation` if `!comp_diverged`, plus every non-diverging `Capturing` arm)
                // so a diverging `computation` (e.g. `runtime_abort()`) NEVER leaves
                // `state.diverged = true` and disables subsequent `E7401`/`E7409` or `Drop` glue!
                let mut base_state = if comp_diverged {
                    let mut joined_base = pre_comp_state;
                    self.join_flow_states(&mut joined_base, state, expr);
                    joined_base.diverged = false;
                    joined_base
                } else {
                    state.clone()
                };
                self.widen_direct_handlers(&mut base_state, handlers, expr);
                let mut joined_exit: Option<FlowState> = if !comp_diverged {
                    Some(base_state.clone())
                } else {
                    None
                };
                for h in handlers.iter() {
                    if h.abi == body_ir::EffectAbi::DirectPassing {
                        continue;
                    }
                    let mut running_base = base_state.clone();
                    for arm in h.arms() {
                        let mut arm_state = running_base.clone();
                        arm_state.diverged = false;
                        let pre_arm_locals = arm_state.locals.clone();
                        let arm_min_depth = arm_state.scopes.len();
                        let is_capturing_arm = h.abi == body_ir::EffectAbi::Capturing;
                        self.capturing_handler_frames.push((
                            arm_min_depth,
                            pre_arm_locals.clone(),
                            SmallVec::new(),
                            is_capturing_arm,
                        ));
                        arm_state.push_scope();
                        self.check_handler_arm_pattern(
                            arm.pattern,
                            h.signature.core,
                            is_capturing_arm,
                            expr,
                        );
                        let arm_init_site = if arm.body.is_some() { arm.body } else { expr };
                        self.bind_pattern(&mut arm_state, arm.pattern, arm_init_site);
                        let k_local = if is_capturing_arm {
                            self.body.patterns.handler_continuation(arm.pattern)
                        } else {
                            None
                        };
                        self.active_handler_continuations.push(k_local);
                        if arm.guard.is_some() {
                            self.check_expr(&mut arm_state, arm.guard);
                            // Issue 0259: a handler guard can evaluate to `false` and fall
                            // through to subsequent arms or post-handle flow regardless of
                            // whether `arm.body` diverges. Verify outer-local moves after the
                            // guard immediately and join guard-false outer-local state into
                            // `running_base` and `joined_exit`.
                            if !arm_state.diverged {
                                let already_rep = self
                                    .capturing_handler_frames
                                    .last()
                                    .map(|f| f.2.clone())
                                    .unwrap_or_default();
                                let newly_reported = self.verify_handler_arm_moves(
                                    &pre_arm_locals,
                                    &arm_state.locals,
                                    &already_rep,
                                    arm.guard,
                                );
                                if let Some(frame) = self.capturing_handler_frames.last_mut() {
                                    frame.2.extend(newly_reported);
                                }
                                let mut guard_outer = arm_state.clone();
                                for frame in &arm_state.scopes[arm_min_depth..] {
                                    for &loc in &frame.locals {
                                        if let Some(base_track) =
                                            running_base.locals.get(loc.index())
                                        {
                                            guard_outer.locals[loc.index()] = base_track.clone();
                                        }
                                    }
                                }
                                self.join_flow_states(&mut running_base, &guard_outer, arm.guard);
                                if let Some(ref mut acc) = joined_exit {
                                    self.join_flow_states(acc, &guard_outer, arm.guard);
                                }
                            }
                        }
                        self.check_expr(&mut arm_state, arm.body);
                        self.active_handler_continuations.pop();
                        let already_reported = self
                            .capturing_handler_frames
                            .pop()
                            .map(|(_, _, rep, _)| rep)
                            .unwrap_or_default();
                        let arm_diverged = arm_state.diverged;
                        if !arm_diverged {
                            self.verify_handler_arm_moves(
                                &pre_arm_locals,
                                &arm_state.locals,
                                &already_reported,
                                arm.body,
                            );
                        }
                        self.exit_top_scope(&mut arm_state, arm.body);
                        if h.abi == body_ir::EffectAbi::Capturing && !arm_diverged {
                            if let Some(ref mut acc) = joined_exit {
                                self.join_flow_states(acc, &arm_state, expr);
                            } else {
                                joined_exit = Some(arm_state);
                            }
                        }
                    }
                }
                if let Some(mut final_state) = joined_exit {
                    final_state.diverged = false;
                    *state = final_state;
                } else {
                    state.diverged = true;
                }
                if !state.diverged {
                    for (op_decl, install_site) in unconsumed_linear_dp {
                        let op_name = self.decl_short_name(op_decl);
                        self.emit_error(
                            install_site,
                            diag_code::LINEAR_NOT_CONSUMED,
                            format!(
                                "`Linear` direct_passing effect `{op_name}` must be consumed exactly once before handler exit"
                            ),
                        );
                    }
                }
                None
            }

            // ── Aggregates & Closures ───────────────────────────────────────
            ExprView::Tuple(items)
            | ExprView::Array(items)
            | ExprView::TypeList(items)
            | ExprView::AnonRecord(items) => {
                let mut any_oneshot = false;
                let mut any_linear = false;
                let mut borrowed = Vec::new();
                for (index, it) in items.iter().enumerate() {
                    self.last_expr_is_oneshot_closure = false;
                    self.last_expr_is_linear_closure = false;
                    if let Some(target) = self.check_expr(state, it) {
                        borrowed.push((index as u32, target));
                    }
                    any_oneshot |= self.last_expr_is_oneshot_closure;
                    any_linear |= self.last_expr_is_linear_closure;
                }
                self.last_expr_is_oneshot_closure = any_oneshot;
                self.last_expr_is_linear_closure = any_linear;
                (!borrowed.is_empty()).then(|| BorrowedValue::Fields(borrowed.into()))
            }

            ExprView::Record { fields, .. } | ExprView::Variant { fields, .. } => {
                let mut any_oneshot = false;
                let mut any_linear = false;
                let mut borrowed = Vec::new();
                for (index, f) in fields.iter().enumerate() {
                    self.last_expr_is_oneshot_closure = false;
                    self.last_expr_is_linear_closure = false;
                    if let Some(target) = self.check_expr(state, f) {
                        borrowed.push((index as u32, target));
                    }
                    any_oneshot |= self.last_expr_is_oneshot_closure;
                    any_linear |= self.last_expr_is_linear_closure;
                }
                self.last_expr_is_oneshot_closure = any_oneshot;
                self.last_expr_is_linear_closure = any_linear;
                (!borrowed.is_empty()).then(|| BorrowedValue::Fields(borrowed.into()))
            }

            ExprView::Object(entries) => {
                for e in entries.iter() {
                    self.check_expr(state, e.value);
                }
                None
            }

            ExprView::Closure {
                body,
                parameters,
                captures,
            } => {
                // Capture initializers execute in the outer scope (consuming affine captures!).
                for cap in captures.iter() {
                    self.check_expr(state, cap.initializer);
                }
                let captures_linear = captures.iter().any(|cap| {
                    let cidx = cap.binding.index();
                    self.local_is_linear.get(cidx).copied().unwrap_or(false)
                        || state.locals.get(cidx).is_some_and(|t| t.is_linear_closure)
                });
                let non_copy_captures: SmallVec<[LocalIdx; 4]> = captures
                    .iter()
                    .filter_map(|cap| {
                        let cidx = cap.binding.index();
                        let is_copy = self.local_is_copy.get(cidx).copied().unwrap_or(false);
                        (!is_copy).then_some(cap.binding)
                    })
                    .collect();

                let make_closure_state = |declare_captures_in_scope: bool| -> FlowState {
                    let mut cs = state.clone();
                    cs.scopes.clear();
                    cs.diverged = false;
                    cs.push_scope();
                    if declare_captures_in_scope {
                        for cap in captures.iter() {
                            cs.declare_in_scope(cap.binding);
                        }
                    }
                    for p in parameters.iter() {
                        cs.declare_in_scope(p);
                        if let Some(t) = cs.locals.get_mut(p.index()) {
                            t.initialize(expr);
                        }
                    }
                    for cap in captures.iter() {
                        if let Some(t) = cs.locals.get_mut(cap.binding.index()) {
                            t.initialize(expr);
                        }
                    }
                    cs
                };

                // Determine whether this closure consumes any non-Copy capture on ANY reachable
                // path (including diverging `return` branches) BEFORE running the real body check,
                // so one-shot closures declare `cap.binding` in `scopes[0]` before early returns
                // are checked and dropped (Issues 0280 & 0281).
                let consumes_affine_capture = if captures_linear {
                    true
                } else if non_copy_captures.is_empty() {
                    false
                } else {
                    let prev_probe = self.probe_mode;
                    let prev_param_disps = self.param_dispositions.clone();
                    let prev_param_multi = self.param_callable_multi.clone();
                    let prev_implicit_drop = self.has_implicit_drop;
                    let prev_unwind_drop = self.has_drop_across_unwind_point;
                    let prev_oneshot = self.last_expr_is_oneshot_closure;
                    let prev_repeatable = self.last_expr_is_proven_repeatable;
                    let prev_linear = self.last_expr_is_linear_closure;
                    let prev_owned_dyn = self.last_expr_is_owned_dyn;
                    self.probe_mode = true;
                    let mut probe_state = make_closure_state(false);
                    self.closure_capture_frames.push(ClosureCaptureFrame {
                        non_copy_captures: non_copy_captures.clone(),
                        moved_any_capture: false,
                        invoked_captures: SmallVec::new(),
                    });
                    self.effect_handler_min_scope_depth.push(0);
                    self.check_expr(&mut probe_state, body);
                    self.effect_handler_min_scope_depth.pop();
                    let probe_frame = self.closure_capture_frames.pop();
                    self.probe_mode = prev_probe;
                    self.param_dispositions = prev_param_disps;
                    self.param_callable_multi = prev_param_multi;
                    self.has_implicit_drop = prev_implicit_drop;
                    self.has_drop_across_unwind_point = prev_unwind_drop;
                    self.last_expr_is_oneshot_closure = prev_oneshot;
                    self.last_expr_is_proven_repeatable = prev_repeatable;
                    self.last_expr_is_linear_closure = prev_linear;
                    self.last_expr_is_owned_dyn = prev_owned_dyn;
                    probe_frame.is_some_and(|f| f.moved_any_capture)
                        || non_copy_captures.iter().any(|&cap_loc| {
                            probe_state
                                .locals
                                .get(cap_loc.index())
                                .is_some_and(|t| !matches!(t.state, InitState::Live))
                        })
                };

                // Verify closure body in a nested frame where params & captures are live.
                // Clear outer function scopes so `return` inside the closure only drops
                // locals belonging to the closure's own frame, never outer locals.
                let mut closure_state = make_closure_state(consumes_affine_capture);
                self.closure_capture_frames.push(ClosureCaptureFrame {
                    non_copy_captures,
                    moved_any_capture: false,
                    invoked_captures: SmallVec::new(),
                });
                self.effect_handler_min_scope_depth.push(0);
                self.check_expr(&mut closure_state, body);
                self.effect_handler_min_scope_depth.pop();
                let real_frame = self.closure_capture_frames.pop();
                if consumes_affine_capture {
                    // One-shot closure owns its captures during the single invocation: mark the
                    // closure expression so codegen nulls slot 0 (`fn_ptr`) before running the body.
                    self.emit_cleanup_site(
                        expr,
                        CleanupAction::ConsumeClosureEnv,
                        LocalIdx(0),
                        TermId::VOID,
                    );
                }
                self.exit_top_scope(&mut closure_state, body);
                if consumes_affine_capture {
                    self.last_expr_is_oneshot_closure = true;
                } else {
                    let invokes_unproven_callable_cap = captures.iter().any(|cap| {
                        let cidx = cap.binding.index();
                        let cap_ty = self
                            .body
                            .locals
                            .get(cidx)
                            .map(|m| m.ty.core)
                            .unwrap_or(TermId::VOID);
                        let cap_is_closure = matches!(
                            self.pt
                                .fcu
                                .pool
                                .view(self.pt.fcu.pool.callback_base(cap_ty)),
                            semantic_pool::TermData::ContextualClosure { .. }
                                | semantic_pool::TermData::Closure { .. }
                        );
                        let cap_proven = self.pt.fcu.pool.has_callback_guarantee(
                            cap_ty,
                            semantic_pool::callback_guarantee::REPEATABLE,
                        ) || state
                            .locals
                            .get(cidx)
                            .is_some_and(|t| t.is_proven_repeatable_closure);
                        let invoked = closure_state
                            .locals
                            .get(cidx)
                            .is_some_and(|t| t.callable_invocations > 0)
                            || real_frame
                                .as_ref()
                                .is_some_and(|f| f.invoked_captures.contains(&cap.binding));
                        cap_is_closure && !cap_proven && invoked
                    });
                    if !invokes_unproven_callable_cap {
                        self.last_expr_is_proven_repeatable = true;
                    }
                }
                if captures_linear {
                    self.last_expr_is_linear_closure = true;
                }
                None
            }

            // ── Scalar / BitVec / Conversions ───────────────────────────────
            ExprView::IntNeg(e)
            | ExprView::FloatNeg(e)
            | ExprView::Not(e)
            | ExprView::UnaryConv { operand: e, .. }
            | ExprView::BitSlice { value: e, .. }
            | ExprView::TypeUnary { operand: e, .. }
            | ExprView::ReflectUnary { operand: e, .. }
            | ExprView::ImplicitQuery { operand: e, .. }
            | ExprView::EnumStructure { subject: e, .. }
            | ExprView::TypeKind { operand: e, .. }
            | ExprView::TypeQualified { operand: e, .. }
            | ExprView::TypeLayout { operand: e, .. }
            | ExprView::ObjectEdit { subject: e, .. }
            | ExprView::ObjectQuery { subject: e, .. }
            | ExprView::TextQuery { subject: e, .. }
            | ExprView::ConstructStruct { fields: e }
            | ExprView::CompileError(e)
            | ExprView::EmitDiagnostic(e)
            | ExprView::BuildNominal { packet: e, .. }
            | ExprView::SpliceExpr { code: e, .. } => {
                self.check_expr(state, e);
                None
            }

            ExprView::BitIndex(left, right) | ExprView::TypeListIndex(left, right) => {
                // Indexing borrows the container rather than moving it out!
                if let Some((local, field)) = self.resolve_root_local(left) {
                    self.check_local_readable(state, local, field, left);
                } else {
                    self.check_expr(state, left);
                }
                self.check_expr(state, right);
                None
            }

            ExprView::IntBinary {
                op:
                    body_ir::IntegerOp::Equal
                    | body_ir::IntegerOp::NotEqual
                    | body_ir::IntegerOp::Less
                    | body_ir::IntegerOp::LessEqual
                    | body_ir::IntegerOp::Greater
                    | body_ir::IntegerOp::GreaterEqual,
                left,
                right,
            }
            | ExprView::ScalarEq(left, right)
            | ExprView::TemplateEq(left, right)
            | ExprView::ScalarLe(left, right)
            | ExprView::ScalarLt(left, right)
            | ExprView::ScalarGt(left, right)
            | ExprView::ScalarGe(left, right)
            | ExprView::BitEq(left, right) => {
                // Issue 0185: equality and comparison expressions inspect/borrow local operands
                // (`check_local_readable`) rather than moving affine/`Linear` ownership; non-local
                // temporaries are evaluated and checked for discarded `Linear` / `Drop` values.
                self.check_borrowed_cmp_operand(state, left, expr);
                self.check_borrowed_cmp_operand(state, right, expr);
                None
            }

            ExprView::IntBinary { left, right, .. }
            | ExprView::FloatBinary { left, right, .. }
            | ExprView::BitConcat(left, right)
            | ExprView::TypeEqual(left, right)
            | ExprView::ListConcat(left, right)
            | ExprView::TypeHasField {
                subject: left,
                field: right,
            }
            | ExprView::TypeFieldType {
                subject: left,
                field: right,
            }
            | ExprView::StructFieldType {
                subject: left,
                field: right,
            }
            | ExprView::FieldPtr {
                pointer: left,
                field: right,
            }
            | ExprView::FieldValue {
                value: left,
                field: right,
            }
            | ExprView::ConstructEnum {
                variant: left,
                fields: right,
            }
            | ExprView::FunctionResultType {
                signature: left,
                result: right,
            } => {
                self.check_expr(state, left);
                self.check_expr(state, right);
                None
            }

            ExprView::BitWindow { value, start, end } => {
                self.check_expr(state, value);
                self.check_expr(state, start);
                self.check_expr(state, end);
                None
            }

            ExprView::BitAssign { value, .. } => {
                self.check_expr(state, value);
                None
            }

            ExprView::BitUpdate {
                selections, value, ..
            } => {
                self.check_expr(state, value);
                for sel in selections {
                    match sel {
                        body_ir::BitSelection::Index(i) => {
                            self.check_expr(state, i);
                        }
                        body_ir::BitSelection::Window { start, end, .. } => {
                            self.check_expr(state, start);
                            self.check_expr(state, end);
                        }
                        body_ir::BitSelection::Static { .. } => {}
                    }
                }
                None
            }

            ExprView::BitWritePtr {
                pointer,
                selections,
                value,
            } => {
                self.check_expr(state, pointer);
                self.check_expr(state, value);
                for sel in selections {
                    match sel {
                        body_ir::BitSelection::Index(i) => {
                            self.check_expr(state, i);
                        }
                        body_ir::BitSelection::Window { start, end, .. } => {
                            self.check_expr(state, start);
                            self.check_expr(state, end);
                        }
                        body_ir::BitSelection::Static { .. } => {}
                    }
                }
                None
            }

            ExprView::VariantFieldType {
                subject,
                variant,
                field,
            }
            | ExprView::EnumVariantFieldPtr {
                pointer: subject,
                variant,
                field,
            } => {
                self.check_expr(state, subject);
                self.check_expr(state, variant);
                self.check_expr(state, field);
                None
            }

            ExprView::ComptimeFieldEntry { value, field, ty } => {
                self.check_expr(state, value);
                self.check_expr(state, field);
                self.check_expr(state, ty);
                None
            }

            ExprView::BuildMetadata { selector, .. } => {
                self.check_expr(state, selector);
                None
            }

            ExprView::PublishLocalDef { captures, .. } => {
                for (_, init) in captures.iter() {
                    self.check_expr(state, init);
                }
                None
            }

            // ── Spec-layer ops do NOT consume affine runtime resources (`memory-effects.md`) ─
            ExprView::Predicate { .. }
            | ExprView::MemSpecUnary { .. }
            | ExprView::MemRefCellView { .. }
            | ExprView::MemViewUnion(_)
            | ExprView::MemEffectAtomic { .. }
            | ExprView::MemEffectJoin(_, _)
            | ExprView::MemSeparated(_, _)
            | ExprView::MemSubView(_, _)
            | ExprView::QuoteExpr { .. } => None,

            ExprView::AssertReachability { value, .. } => self.check_expr(state, value),

            // ── Type-construction ops ───────────────────────────────────────
            ExprView::TraitObjectType { arguments, .. }
            | ExprView::FunctionType {
                parameters: arguments,
                ..
            } => {
                for a in arguments.iter() {
                    self.check_expr(state, a);
                }
                None
            }

            ExprView::And(left, right) | ExprView::Or(left, right) => {
                self.check_expr(state, left);
                if !state.diverged {
                    let mut rhs_state = state.clone();
                    self.check_expr(&mut rhs_state, right);
                    if !rhs_state.diverged {
                        self.join_flow_states(state, &rhs_state, expr);
                    }
                }
                None
            }

            ExprView::ClosureType {
                environment,
                signature,
            } => {
                for e in environment.iter() {
                    self.check_expr(state, e);
                }
                self.check_expr(state, signature);
                None
            }

            ExprView::WithTypeInputs { body, .. } | ExprView::CheckTypeAlias { body, .. } => {
                self.check_expr(state, body)
            }

            ExprView::NominalType { .. }
            | ExprView::NormalFormType { .. }
            | ExprView::ApplyNormalForm { .. }
            | ExprView::ComptimeFnInstance { .. }
            | ExprView::PlannedFnInstance { .. } => None,
        }
    }

    fn use_local_value(
        &mut self,
        state: &mut FlowState,
        local: LocalIdx,
        expr: ExprId,
    ) -> Option<BorrowedValue> {
        let idx = local.index();
        if idx >= state.locals.len() {
            return None;
        }
        let is_copy = self.local_is_copy[idx] && !state.locals[idx].is_oneshot_closure;
        let needs_drop = self.local_needs_drop[idx];
        let local_ty = self.body.locals[idx].ty.core;

        match &state.locals[idx].state {
            InitState::Uninitialized => {
                let name = self.local_label(local);
                self.emit_error(
                    expr,
                    diag_code::USE_BEFORE_INIT,
                    format!("use of uninitialized local {name}"),
                );
                return None;
            }
            InitState::Moved { move_expr } => {
                let code = if is_copy {
                    diag_code::USE_AFTER_MOVE
                } else {
                    diag_code::DOUBLE_MOVE
                };
                let name = self.local_label(local);
                self.emit_move_error(
                    expr,
                    *move_expr,
                    code,
                    format!("use of moved affine local {name}"),
                    "value moved here",
                );
                return None;
            }
            InitState::MaybeMoved { move_expr } => {
                let name = self.local_label(local);
                self.emit_move_error(
                    expr,
                    *move_expr,
                    diag_code::USE_AFTER_MOVE,
                    format!("use of conditionally moved local {name}"),
                    "value may be moved on this path",
                );
                return None;
            }
            InitState::PartialMoved { first_move, .. } => {
                let name = self.local_label(local);
                self.emit_move_error(
                    expr,
                    *first_move,
                    diag_code::PARTIAL_MOVE_USE,
                    format!("use of partially moved local {name}"),
                    "field moved here",
                );
                return None;
            }
            InitState::Live => {}
        }

        if is_copy {
            self.record_param_use(local, AffineParamDisposition::Copy);
            // Copying a pointer local propagates the borrow target it holds (if any).
            return state.clone_held_borrow(local, &[], expr);
        }

        // Affine `Once` move!
        if state.locals[idx].is_borrowed() {
            let b_expr = state.locals[idx].last_borrow_expr;
            let name = self.local_label(local);
            self.emit_move_error(
                expr,
                b_expr,
                diag_code::MOVE_WHILE_BORROWED,
                format!("cannot move affine local {name} while actively borrowed"),
                "borrow occurs here",
            );
        }

        state.locals[idx].state = InitState::Moved { move_expr: expr };
        state.locals[idx].clear_pending_moves();
        self.note_local_moved(local);
        self.record_param_use(local, AffineParamDisposition::Move);

        if needs_drop
            && state.locals[idx].live_across_unwind
            && !state.locals[idx].drop_flag_emitted
        {
            if let Some(init_e) = state.locals[idx].init_expr {
                self.emit_cleanup_site(init_e, CleanupAction::SetDropFlag, local, local_ty);
            }
            state.locals[idx].drop_flag_emitted = true;
        }
        if state.locals[idx].drop_flag_emitted && needs_drop {
            self.emit_cleanup_site(expr, CleanupAction::ClearDropFlag, local, local_ty);
        }

        state.release_env_borrows_held_by(local);
        state.locals[idx].holds_borrow.take()
    }

    /// Issue 0190: pin outer locals referenced by `binding`'s runtime-dependent `TypeRef.env`
    /// (`HAS_LOCAL`, e.g. custom allocator `a.ref` in `Box<T, .allocator = a.ref>`) with a shared
    /// borrow for as long as `binding` remains live, rejecting moving/overwriting the allocator
    /// before `binding` is moved or dropped (`E7403`).
    fn acquire_env_borrows(&mut self, state: &mut FlowState, binding: LocalIdx, site: ExprId) {
        let Some(meta) = self.body.locals.get(binding.index()) else {
            return;
        };
        let env_id = meta.ty.env;
        if env_id == semantic_pool::RuntimeEnvId::EMPTY
            || !self
                .pt
                .fcu
                .pool
                .env_flags(env_id)
                .contains(semantic_pool::RuntimeEnvFlags::HAS_LOCAL)
        {
            return;
        }
        let atoms: SmallVec<[semantic_pool::RuntimeAtom; 4]> =
            self.pt.fcu.pool.env_atoms(env_id).iter().copied().collect();
        let mut pinned: SmallVec<[LocalIdx; 2]> = SmallVec::new();
        for atom in atoms {
            if let semantic_pool::RuntimeAtomKind::Local { slot, .. } = atom.as_entry() {
                let env_loc = LocalIdx(slot);
                if env_loc != binding && env_loc.index() < state.locals.len() {
                    if !pinned.contains(&env_loc) {
                        pinned.push(env_loc);
                    }
                    if let Some(value) = &state.locals[env_loc.index()].holds_borrow {
                        value.each(&mut |bt| {
                            if bt.owner != binding
                                && bt.owner.index() < state.locals.len()
                                && !pinned.contains(&bt.owner)
                            {
                                pinned.push(bt.owner);
                            }
                        });
                    }
                }
            }
        }
        if pinned.is_empty() {
            return;
        }
        for &env_loc in &pinned {
            state.acquire_borrow(env_loc, false, None, site);
        }
        if let Some(track) = state.locals.get_mut(binding.index()) {
            let dst = &mut track.extra_mut().env_borrows;
            for env_loc in pinned {
                dst.push(env_loc);
            }
        }
    }

    fn check_borrowed_cmp_operand(&mut self, state: &mut FlowState, operand: ExprId, site: ExprId) {
        if let Some((local, field)) = self.resolve_root_local(operand) {
            let is_copy = self
                .local_is_copy
                .get(local.index())
                .copied()
                .unwrap_or(true)
                && !state
                    .locals
                    .get(local.index())
                    .is_some_and(|t| t.is_oneshot_closure);
            if !is_copy {
                self.check_local_readable(state, local, field, operand);
                return;
            }
        }
        if let Some(bt) = self.check_expr(state, operand) {
            state.release_borrow_target(bt);
        }
        if operand.is_some() && operand.index() < self.body.node_count() {
            let oty = self.body.ty(operand).core;
            if self
                .pt
                .fcu
                .requires_exact_use(oty, &self.proven_linear_rigids)
            {
                self.emit_error(
                    site,
                    diag_code::LINEAR_NOT_CONSUMED,
                    "cannot discard temporary `Linear` value in comparison; linear values must be consumed exactly once",
                );
            } else if !is_copy_with_proven_rigids(
                self.pt,
                oty,
                self.provider,
                &self.proven_copy_rigids,
                0,
            ) && self.provider.needs_drop_type(self.pt, oty)
            {
                self.has_implicit_drop = true;
                self.record_drop_root(oty);
            }
        }
    }

    fn resolve_field_chain(&self, mut expr: ExprId) -> (ExprId, SmallVec<[Option<u32>; 4]>) {
        let mut rev_steps: SmallVec<[Option<u32>; 4]> = SmallVec::new();
        for _ in 0..32 {
            if expr.is_none() || expr.index() >= self.body.node_count() {
                break;
            }
            match self.body.expr_view(expr) {
                ExprView::Field { value, index, .. } | ExprView::AnonField { value, index, .. } => {
                    rev_steps.push(Some(index));
                    expr = value;
                }
                ExprView::NamedField { value, name } => {
                    if value.is_some()
                        && value.index() < self.body.node_count()
                        && type_is_pointer(self.pt.fcu, self.body.ty(value).core)
                    {
                        break;
                    }
                    let fidx = if value.is_some() && value.index() < self.body.node_count() {
                        let val_ty = self.body.ty(value).core;
                        let (fields, _) = self.extract_aggregate_field_tys(val_ty);
                        fields
                            .iter()
                            .position(|&(fsym, _)| fsym == Some(name))
                            .map(|i| i as u32)
                    } else {
                        None
                    };
                    rev_steps.push(fidx);
                    expr = value;
                }
                _ => break,
            }
        }
        rev_steps.reverse();
        (expr, rev_steps)
    }

    fn pattern_drops_linear_payload(&self, pat: PatId, scrut_ty: TermId) -> bool {
        if pat.is_none() || pat.index() >= self.body.patterns.len() {
            return false;
        }
        let fcu = self.pt.fcu;
        match self.body.pat_view(pat) {
            PatView::Wild => fcu.requires_exact_use(scrut_ty, &self.proven_linear_rigids),
            PatView::Binding { .. } => false,
            PatView::Observe { inner, .. }
            | PatView::Guard { pattern: inner, .. }
            | PatView::Remap { pattern: inner, .. } => {
                self.pattern_drops_linear_payload(inner, scrut_ty)
            }
            PatView::Or(alts) => alts
                .iter()
                .any(|a| self.pattern_drops_linear_payload(a, scrut_ty)),
            PatView::Then { first, value, next } => {
                self.pattern_drops_linear_payload(first, scrut_ty)
                    || (value.is_some()
                        && value.index() < self.body.node_count()
                        && self.pattern_drops_linear_payload(next, self.body.ty(value).core))
            }
            PatView::OptionalPresent(inner) => match fcu.pool.view(scrut_ty) {
                semantic_pool::TermData::Optional(inner_ty) => {
                    self.pattern_drops_linear_payload(inner, inner_ty)
                }
                _ => false,
            },
            PatView::ErrorResult { label, inner } => {
                if matches!(fcu.pool.view(scrut_ty), semantic_pool::TermData::Pointer(_)) {
                    return false;
                }
                if let Some(err_ty) = label.get() {
                    if err_ty == TermId::ANY_TYPE {
                        match fcu.pool.view(scrut_ty) {
                            semantic_pool::TermData::ErrorResult { errors, .. } => errors
                                .iter()
                                .any(|&e| self.pattern_drops_linear_payload(inner, e)),
                            _ => false,
                        }
                    } else {
                        self.pattern_drops_linear_payload(inner, err_ty)
                    }
                } else {
                    match fcu.pool.view(scrut_ty) {
                        semantic_pool::TermData::ErrorResult { result, .. }
                        | semantic_pool::TermData::DeferredErrorResult { result, .. } => {
                            self.pattern_drops_linear_payload(inner, result)
                        }
                        _ => false,
                    }
                }
            }
            PatView::Tuple(fields) | PatView::Record { fields, .. } => {
                let (ftys, _) = self.extract_aggregate_field_tys(scrut_ty);
                fields
                    .iter()
                    .zip(ftys.iter())
                    .any(|(p, &(_, ft))| self.pattern_drops_linear_payload(p, ft))
            }
            PatView::Variant {
                declaration,
                index,
                fields,
            } => {
                if let Some(hdr) = fcu.decls.nominals.get(declaration.0) {
                    let arg_vec: SmallVec<[TermId; 4]> = match fcu.pool.view(scrut_ty) {
                        semantic_pool::TermData::Nominal { args, .. } => args.into_iter().collect(),
                        _ => SmallVec::new(),
                    };
                    let words = fcu.pool.extra_slice(hdr.variants);
                    if !words.is_empty() {
                        let count = words[0] as usize;
                        let mut cursor = 1usize;
                        for v_idx in 0..count {
                            if cursor + 3 > words.len() {
                                break;
                            }
                            let fcount = words[cursor + 2] as usize;
                            cursor += 3;
                            if cursor + fcount * 2 > words.len() {
                                break;
                            }
                            if v_idx as u32 == index {
                                for (fi, p) in fields.iter().enumerate() {
                                    if fi >= fcount {
                                        break;
                                    }
                                    let raw_ft = TermId(words[cursor + fi * 2 + 1]);
                                    let ft = if arg_vec.is_empty() {
                                        raw_ft
                                    } else {
                                        semantic_pool::subst_term(
                                            &fcu.pool,
                                            self.pt.tid,
                                            raw_ft,
                                            0,
                                            &arg_vec,
                                        )
                                    };
                                    if self.pattern_drops_linear_payload(p, ft) {
                                        return true;
                                    }
                                }
                                break;
                            }
                            cursor += fcount * 2;
                        }
                    }
                }
                false
            }
            _ => false,
        }
    }

    /// Issue 0047: returns `true` iff matching `pat` against a `Linear` scrutinee of type
    /// `scrut_ty` proves that NO unconsumed `Linear` payload remains inside the matched value
    /// (e.g. `null` on `?Tok`, `error .E` on `!MyErr Tok`, `.none` on `enum Maybe { some(Tok), none }`),
    /// while returning `false` for wildcards (`_`, `_?`, `error _`) or group patterns (`.network`)
    /// that could match a variant carrying an unconsumed `Linear` payload.
    fn pattern_discharges_linear_scrutinee(&self, pat: PatId, scrut_ty: TermId) -> bool {
        if pat.is_none() || pat.index() >= self.body.patterns.len() {
            return false;
        }
        let fcu = self.pt.fcu;
        match self.body.pat_view(pat) {
            PatView::Binding { .. } => true,
            PatView::Wild => !fcu.requires_exact_use(scrut_ty, &self.proven_linear_rigids),
            PatView::OptionalAbsent => {
                matches!(
                    fcu.pool.view(scrut_ty),
                    semantic_pool::TermData::Optional(_)
                )
            }
            PatView::OptionalPresent(inner) => match fcu.pool.view(scrut_ty) {
                semantic_pool::TermData::Optional(inner_ty) => {
                    self.pattern_discharges_linear_scrutinee(inner, inner_ty)
                }
                _ => false,
            },
            PatView::ErrorResult { label, inner } => {
                if let Some(err_ty) = label.get() {
                    if err_ty == TermId::ANY_TYPE {
                        match fcu.pool.view(scrut_ty) {
                            semantic_pool::TermData::ErrorResult { errors, .. } => errors
                                .iter()
                                .all(|&e| self.pattern_discharges_linear_scrutinee(inner, e)),
                            _ => false,
                        }
                    } else if !fcu.requires_exact_use(err_ty, &self.proven_linear_rigids) {
                        true
                    } else {
                        self.pattern_discharges_linear_scrutinee(inner, err_ty)
                    }
                } else {
                    match fcu.pool.view(scrut_ty) {
                        semantic_pool::TermData::ErrorResult { result, .. }
                        | semantic_pool::TermData::DeferredErrorResult { result, .. } => {
                            self.pattern_discharges_linear_scrutinee(inner, result)
                        }
                        _ => false,
                    }
                }
            }
            PatView::VariantUnit { declaration, index } => {
                let Some(hdr) = fcu.decls.nominals.get(declaration.0) else {
                    return false;
                };
                let arg_vec: SmallVec<[TermId; 4]> = match fcu.pool.view(scrut_ty) {
                    semantic_pool::TermData::Nominal { args, .. } => args.into_iter().collect(),
                    _ => SmallVec::new(),
                };
                let words = fcu.pool.extra_slice(hdr.variants);
                if words.is_empty() {
                    return false;
                }
                let count = words[0] as usize;
                let mut cursor = 1usize;
                for v_idx in 0..count {
                    if cursor + 3 > words.len() {
                        break;
                    }
                    let fcount = words[cursor + 2] as usize;
                    cursor += 3;
                    if cursor + fcount * 2 > words.len() {
                        break;
                    }
                    if v_idx as u32 == index {
                        // A unit variant (0 fields) or variant with only non-linear fields
                        // leaves no unconsumed Linear payload.
                        for fi in 0..fcount {
                            let raw_ft = TermId(words[cursor + fi * 2 + 1]);
                            let ft = if arg_vec.is_empty() {
                                raw_ft
                            } else {
                                semantic_pool::subst_term(
                                    &fcu.pool,
                                    self.pt.tid,
                                    raw_ft,
                                    0,
                                    &arg_vec,
                                )
                            };
                            if fcu.requires_exact_use(ft, &self.proven_linear_rigids) {
                                return false;
                            }
                        }
                        return true;
                    }
                    cursor += fcount * 2;
                }
                false
            }
            PatView::Variant {
                declaration,
                index,
                fields,
            } => {
                let Some(hdr) = fcu.decls.nominals.get(declaration.0) else {
                    return false;
                };
                let arg_vec: SmallVec<[TermId; 4]> = match fcu.pool.view(scrut_ty) {
                    semantic_pool::TermData::Nominal { args, .. } => args.into_iter().collect(),
                    _ => SmallVec::new(),
                };
                let words = fcu.pool.extra_slice(hdr.variants);
                if words.is_empty() {
                    return false;
                }
                let count = words[0] as usize;
                let mut cursor = 1usize;
                for v_idx in 0..count {
                    if cursor + 3 > words.len() {
                        break;
                    }
                    let fcount = words[cursor + 2] as usize;
                    cursor += 3;
                    if cursor + fcount * 2 > words.len() {
                        break;
                    }
                    if v_idx as u32 == index {
                        if fcount == 0 {
                            return true;
                        }
                        let pat_fields: SmallVec<[PatId; 4]> = fields.iter().collect();
                        for fi in 0..fcount {
                            let raw_ft = TermId(words[cursor + fi * 2 + 1]);
                            let ft = if arg_vec.is_empty() {
                                raw_ft
                            } else {
                                semantic_pool::subst_term(
                                    &fcu.pool,
                                    self.pt.tid,
                                    raw_ft,
                                    0,
                                    &arg_vec,
                                )
                            };
                            if let Some(&fp) = pat_fields.get(fi) {
                                if !self.pattern_discharges_linear_scrutinee(fp, ft) {
                                    return false;
                                }
                            } else if fcu.requires_exact_use(ft, &self.proven_linear_rigids) {
                                return false;
                            }
                        }
                        return true;
                    }
                    cursor += fcount * 2;
                }
                false
            }
            PatView::Tuple(fields) | PatView::Record { fields, .. } => {
                let (ftys, _) = self.extract_aggregate_field_tys(scrut_ty);
                let pats: SmallVec<[PatId; 4]> = fields.iter().collect();
                !ftys.is_empty()
                    && ftys.iter().enumerate().all(|(i, &(_, ft))| {
                        pats.get(i).map_or(
                            !fcu.requires_exact_use(ft, &self.proven_linear_rigids),
                            |&p| self.pattern_discharges_linear_scrutinee(p, ft),
                        )
                    })
            }
            PatView::Or(alts) => {
                let mut any = false;
                for a in alts.iter() {
                    any = true;
                    if !self.pattern_discharges_linear_scrutinee(a, scrut_ty) {
                        return false;
                    }
                }
                any
            }
            PatView::Guard { pattern: inner, .. } | PatView::Remap { pattern: inner, .. } => {
                self.pattern_discharges_linear_scrutinee(inner, scrut_ty)
            }
            _ => !fcu.requires_exact_use(scrut_ty, &self.proven_linear_rigids),
        }
    }

    fn decl_short_name(&self, decl: fcu::DeclId) -> String {
        self.pt
            .fcu
            .decls
            .meta(decl)
            .map(|m| self.pt.fcu.pool.sym_str(m.name).to_string())
            .unwrap_or_else(|| format!("decl#{}", decl.0))
    }

    fn direct_passing_op_return_ty(
        &mut self,
        op_decl: fcu::DeclId,
        op_args: &[TermId],
    ) -> Option<TermId> {
        let meta = self.pt.fcu.decls.meta(op_decl)?;
        if meta.kind != fcu::DeclKind::EffectOp || !self.pt.fcu.decls.is_direct_passing(op_decl) {
            return None;
        }
        let sig = self.provider.resolve_decl_sig(self.pt, op_decl)?;
        let raw_ret = extract_effect_op_ret_ty(self.pt.fcu, sig.sig)?;
        let ret = if op_args.is_empty() {
            raw_ret
        } else {
            semantic_pool::subst_term(&self.pt.fcu.pool, self.pt.tid, raw_ret, 0, op_args)
        };
        Some(ret)
    }

    fn consume_direct_passing_slot(
        &mut self,
        state: &mut FlowState,
        op_decl: fcu::DeclId,
        expr: ExprId,
    ) {
        if let Some(cur) = state.dp_slot_state(op_decl).cloned() {
            match cur {
                InitState::Moved { move_expr } | InitState::MaybeMoved { move_expr } => {
                    let op_name = self.decl_short_name(op_decl);
                    self.emit_move_error(
                        expr,
                        move_expr,
                        diag_code::DOUBLE_MOVE,
                        format!(
                            "cannot request non-Copy direct_passing effect `{op_name}` more than once"
                        ),
                        "effect slot previously consumed here",
                    );
                    return;
                }
                _ => {}
            }
        }
        state.set_dp_slot(op_decl, InitState::Moved { move_expr: expr });
    }

    fn check_call_effects(
        &mut self,
        state: &mut FlowState,
        expr: ExprId,
        callee: ExprId,
        contract_row: Option<TermId>,
        force_may_abort: bool,
    ) {
        use semantic_pool::TermData;
        let mut row = contract_row.unwrap_or_else(|| {
            if callee.is_none() || callee.index() >= self.body.node_count() {
                return TermId::EMPTY_ROW;
            }
            let mut sig = self.pt.fcu.pool.callback_base(self.body.ty(callee).core);
            if let TermData::Closure { signature, .. }
            | TermData::ContextualClosure { signature, .. } = self.pt.fcu.pool.view(sig)
            {
                sig = signature;
            }
            crate::provider::inspect_fn_signature(self.pt.fcu, sig).2
        });
        let mut may_abort = force_may_abort;
        while row != TermId::EMPTY_ROW {
            let TermData::Computation { effects, result } = self.pt.fcu.pool.view(row) else {
                may_abort = true;
                break;
            };
            for op in effects {
                if !self.pt.fcu.decls.is_direct_passing(op.decl) {
                    may_abort = true;
                } else if let Some(ret_ty) = self.direct_passing_op_return_ty(op.decl, &op.args)
                    && ret_ty != TermId::VOID
                    && ret_ty != TermId::UNIT
                    && !is_copy_with_proven_rigids(
                        self.pt,
                        ret_ty,
                        self.provider,
                        &self.proven_copy_rigids,
                        0,
                    )
                {
                    self.consume_direct_passing_slot(state, op.decl, expr);
                }
            }
            row = crate::provider::extract_result_rows(self.pt.fcu, result).1;
        }
        if may_abort {
            self.record_exit_cleanup_roots(
                state,
                expr,
                "before a potentially aborting effect call",
            );
        }
    }

    fn verify_handler_arm_moves(
        &mut self,
        pre_arm_locals: &LocalTracks,
        post_arm_locals: &LocalTracks,
        already_reported: &[LocalIdx],
        arm_expr: ExprId,
    ) -> SmallVec<[LocalIdx; 4]> {
        let mut newly_reported = SmallVec::new();
        for (i, (before, after)) in pre_arm_locals
            .iter()
            .zip(post_arm_locals.iter())
            .enumerate()
        {
            if self.local_is_copy[i] {
                continue;
            }
            let local = LocalIdx(i as u32);
            if already_reported.contains(&local) {
                continue;
            }
            if matches!(before.state, InitState::Live) {
                match &after.state {
                    InitState::Moved { move_expr }
                    | InitState::MaybeMoved { move_expr }
                    | InitState::PartialMoved {
                        first_move: move_expr,
                        ..
                    } => {
                        let name = self.local_label(local);
                        self.emit_move_error(
                            *move_expr,
                            arm_expr,
                            diag_code::LOOP_MOVE_VIOLATION,
                            format!(
                                "affine local {name} moved inside repeatable effect handler arm without reinitialization"
                            ),
                            "inside this effect handler arm",
                        );
                        newly_reported.push(local);
                    }
                    InitState::Live | InitState::Uninitialized => {}
                }
            }
        }
        newly_reported
    }

    fn use_local_field(
        &mut self,
        state: &mut FlowState,
        local: LocalIdx,
        field_index: u32,
        field_is_copy: bool,
        expr: ExprId,
    ) {
        let idx = local.index();
        if idx >= state.locals.len() {
            return;
        }
        match &state.locals[idx].state {
            InitState::Uninitialized => {
                self.emit_error(
                    expr,
                    diag_code::USE_BEFORE_INIT,
                    format!("field access on uninitialized local %{}", local.0),
                );
                return;
            }
            InitState::Moved { move_expr } | InitState::MaybeMoved { move_expr } => {
                self.emit_error(
                    expr,
                    diag_code::USE_AFTER_MOVE,
                    format!(
                        "field {} accessed after local %{} was moved at e{}",
                        field_index, local.0, move_expr.0
                    ),
                );
                return;
            }
            InitState::PartialMoved {
                moved_fields,
                maybe_moved_fields,
                ..
            } => {
                if moved_fields.contains(&field_index)
                    || maybe_moved_fields.iter().any(|&(mf, _)| mf == field_index)
                {
                    let code = if field_is_copy {
                        diag_code::USE_AFTER_MOVE
                    } else {
                        diag_code::DOUBLE_MOVE
                    };
                    self.emit_error(
                        expr,
                        code,
                        format!(
                            "field {} of local %{} was already moved out",
                            field_index, local.0
                        ),
                    );
                    return;
                }
            }
            InitState::Live => {}
        }

        if field_is_copy {
            return;
        }

        if state.locals[idx].is_borrowed() {
            let b_expr = state.locals[idx].last_borrow_expr;
            let name = self.local_label(local);
            self.emit_move_error(
                expr,
                b_expr,
                diag_code::MOVE_WHILE_BORROWED,
                format!("cannot move field {field_index} out of local {name} while borrowed"),
                "borrow occurs here",
            );
        }

        {
            let fmes = &mut state.locals[idx].extra_mut().field_move_exprs;
            fmes.push((field_index, expr));
        }
        let emit_field_clear = self.local_needs_drop[idx]
            && state.locals[idx]
                .field_drop_flags_slice()
                .contains(&field_index);
        if emit_field_clear {
            let local_ty = self.body.locals[idx].ty.core;
            self.emit_cleanup_site_field(
                expr,
                CleanupAction::ClearDropFlag,
                Some(field_index),
                local,
                local_ty,
            );
        }

        match &mut state.locals[idx].state {
            InitState::Live => {
                let mut fields = SmallVec::new();
                fields.push(field_index);
                state.locals[idx].state = InitState::PartialMoved {
                    moved_fields: fields,
                    maybe_moved_fields: SmallVec::new(),
                    first_move: expr,
                };
                self.note_local_moved(local);
            }
            InitState::PartialMoved {
                moved_fields,
                maybe_moved_fields,
                ..
            } => {
                maybe_moved_fields.retain(|(mf, _)| *mf != field_index);
                if !moved_fields.contains(&field_index) {
                    moved_fields.push(field_index);
                }
                self.note_local_moved(local);
            }
            _ => {}
        }
    }

    fn pat_binds_non_copy(&self, pat: PatId) -> bool {
        if pat.is_none() || pat.index() >= self.body.patterns.len() {
            return false;
        }
        match self.body.pat_view(pat) {
            PatView::Binding { local, inner } => {
                let is_non_copy = !self
                    .local_is_copy
                    .get(local.index())
                    .copied()
                    .unwrap_or(true);
                is_non_copy || (inner.is_some() && self.pat_binds_non_copy(inner))
            }
            PatView::Observe { inner, .. }
            | PatView::OptionalPresent(inner)
            | PatView::ErrorResult { inner, .. }
            | PatView::Remap { pattern: inner, .. }
            | PatView::Guard { pattern: inner, .. } => self.pat_binds_non_copy(inner),
            PatView::Variant { fields, .. }
            | PatView::Record { fields, .. }
            | PatView::Tuple(fields)
            | PatView::TypeTuple(fields)
            | PatView::NominalType { fields, .. }
            | PatView::NormalForm {
                arguments: fields, ..
            }
            | PatView::Or(fields) => fields.iter().any(|f| self.pat_binds_non_copy(f)),
            PatView::AnonRecord(fields) => fields.iter().any(|(_, p)| self.pat_binds_non_copy(p)),
            PatView::Then { first, next, .. } => {
                self.pat_binds_non_copy(first) || self.pat_binds_non_copy(next)
            }
            _ => false,
        }
    }

    fn bind_pattern(&mut self, state: &mut FlowState, pat: PatId, site: ExprId) {
        if pat.is_none() || pat.index() >= self.body.patterns.len() {
            return;
        }
        match self.body.pat_view(pat) {
            PatView::Binding { local, inner } => {
                if inner.is_some()
                    && !self
                        .local_is_copy
                        .get(local.index())
                        .copied()
                        .unwrap_or(true)
                    && self.pat_binds_non_copy(inner)
                {
                    self.emit_error(
                        site,
                        diag_code::DOUBLE_MOVE,
                        format!(
                            "cannot bind both whole non-Copy value %{} and non-Copy subpattern in `as` pattern",
                            local.0
                        ),
                    );
                }
                state.declare_in_scope(local);
                if let Some(track) = state.locals.get_mut(local.index()) {
                    track.initialize(site);
                }
                self.acquire_env_borrows(state, local, site);
                if inner.is_some() {
                    self.bind_pattern(state, inner, site);
                }
            }
            PatView::Observe { local, inner } => {
                // `Observe` is a non-owning alias of the scrutinee: mark it live for
                // reads/borrows inside pattern guards/`Then` expressions and register it
                // in `observe_locals` so its `env_borrows` release cleanly on scope exit,
                // guard-false, and return without emitting drop or linear consumption checks.
                state.declare_observe_in_scope(local);
                if let Some(track) = state.locals.get_mut(local.index()) {
                    track.initialize(site);
                }
                self.acquire_env_borrows(state, local, site);
                if inner.is_some() {
                    self.bind_pattern(state, inner, site);
                }
            }
            PatView::OptionalPresent(inner)
            | PatView::ErrorResult { inner, .. }
            | PatView::Remap { pattern: inner, .. } => {
                self.bind_pattern(state, inner, site);
            }
            PatView::Variant { fields, .. }
            | PatView::Record { fields, .. }
            | PatView::Tuple(fields)
            | PatView::TypeTuple(fields)
            | PatView::NominalType { fields, .. }
            | PatView::NormalForm {
                arguments: fields, ..
            }
            | PatView::Or(fields) => {
                for f in fields.iter() {
                    self.bind_pattern(state, f, site);
                }
            }
            PatView::AnonRecord(fields) => {
                for (_, p) in fields.iter() {
                    self.bind_pattern(state, p, site);
                }
            }
            PatView::Guard { pattern, condition } => {
                self.bind_pattern(state, pattern, site);
                self.check_expr(state, condition);
            }
            PatView::Then { first, value, next } => {
                self.bind_pattern(state, first, site);
                self.check_expr(state, value);
                // Issue 0257 (per `docs/control-flow/pattern-matching/index.md:326`):
                // computed `and ... is` intermediate results currently support Copy values;
                // owning `Linear` or `Drop` intermediate results lack fail-path/wildcard drop
                // glue and must be rejected rather than silently discarding linear values or
                // leaking resources.
                if value.is_some() && value.index() < self.body.node_count() {
                    let vty = self.body.ty(value).core;
                    if self
                        .pt
                        .fcu
                        .requires_exact_use(vty, &self.proven_linear_rigids)
                    {
                        self.emit_error(
                            value,
                            diag_code::LINEAR_NOT_CONSUMED,
                            "computed `and ... is` pattern does not support owning `Linear` intermediate values",
                        );
                    } else if !is_copy_with_proven_rigids(
                        self.pt,
                        vty,
                        self.provider,
                        &self.proven_copy_rigids,
                        0,
                    ) && self.provider.needs_drop_type(self.pt, vty)
                    {
                        self.emit_error(
                            value,
                            diag_code::PARTIAL_MOVE_USE,
                            "computed `and ... is` pattern does not support owning `Drop` intermediate values",
                        );
                    }
                }
                self.bind_pattern(state, next, site);
            }
            PatView::CodeEvidence(outputs) => {
                for (local, _) in outputs.iter() {
                    state.declare_in_scope(local);
                    if let Some(track) = state.locals.get_mut(local.index()) {
                        track.initialize(site);
                    }
                }
            }
            PatView::Wild
            | PatView::Unit
            | PatView::OptionalAbsent
            | PatView::LitInline(_)
            | PatView::LitTerm(_)
            | PatView::LitPending { .. }
            | PatView::VariantUnit { .. }
            | PatView::Unknown(_, _) => {}
        }
    }

    fn resolve_root_local(&self, expr: ExprId) -> Option<(LocalIdx, Option<u32>)> {
        if expr.is_none() || expr.index() >= self.body.node_count() {
            return None;
        }
        match self.body.expr_view(expr) {
            ExprView::Local(l) => Some((l, None)),
            ExprView::Field { value, index, .. } | ExprView::AnonField { value, index, .. } => {
                let (root, _) = self.resolve_root_local(value)?;
                Some((root, Some(index)))
            }
            _ => None,
        }
    }

    fn join_flow_states(&mut self, acc: &mut FlowState, other: &FlowState, join_expr: ExprId) {
        let len = acc.locals.len().min(other.locals.len());
        for i in 0..len {
            let src = &other.locals[i];
            // Joining identical untouched live/uninitialized rows is an
            // identity. Moved paths must still merge their cleanup sites,
            // even if both reference the very same predecessor.
            if std::ptr::eq(&acc.locals[i], src)
                && matches!(src.state, InitState::Live | InitState::Uninitialized)
            {
                continue;
            }
            let dst = &mut acc.locals[i];
            let local = LocalIdx::new(i as u32);
            let needs_drop = self.local_needs_drop[i];
            let local_ty = self.body.locals[i].ty.core;

            dst.linear_payload_absent &= src.linear_payload_absent;
            let a = dst.state.clone();
            let b = src.state.clone();
            let joined = match (a, b) {
                (InitState::Uninitialized, InitState::Uninitialized) => InitState::Uninitialized,
                (InitState::Live, InitState::Live) => InitState::Live,
                (InitState::Moved { move_expr }, InitState::Moved { .. }) => {
                    InitState::Moved { move_expr }
                }
                (InitState::Live, InitState::Moved { move_expr })
                | (InitState::Moved { move_expr }, InitState::Live)
                | (InitState::Live, InitState::MaybeMoved { move_expr })
                | (InitState::MaybeMoved { move_expr }, InitState::Live)
                | (InitState::Moved { move_expr }, InitState::MaybeMoved { .. })
                | (InitState::MaybeMoved { move_expr }, InitState::Moved { .. })
                | (InitState::MaybeMoved { move_expr }, InitState::MaybeMoved { .. }) => {
                    if needs_drop && !dst.drop_flag_emitted && !src.drop_flag_emitted {
                        if let Some(init_e) = dst.init_expr.or(src.init_expr) {
                            self.emit_cleanup_site(
                                init_e,
                                CleanupAction::SetDropFlag,
                                local,
                                local_ty,
                            );
                        }
                    }
                    InitState::MaybeMoved { move_expr }
                }
                (
                    InitState::PartialMoved {
                        moved_fields: f1,
                        maybe_moved_fields: mb1,
                        first_move,
                    },
                    InitState::PartialMoved {
                        moved_fields: f2,
                        maybe_moved_fields: mb2,
                        first_move: second_move,
                    },
                ) => {
                    // Issue 0026 (D26-A): fields moved on BOTH paths stay in `moved_fields`;
                    // fields moved on ONLY ONE path (or already maybe-moved) enter
                    // `maybe_moved_fields` with per-field dynamic drop flags!
                    let is_lin = dst.requires_linear_use(self.local_is_linear[i]);
                    let mut both_moved: SmallVec<[u32; 4]> = SmallVec::new();
                    let mut maybe_moved: SmallVec<[(u32, ExprId); 4]> = SmallVec::new();
                    let lookup_move = |track: &LocalTrack, fi: u32, fallback: ExprId| {
                        track
                            .field_move_exprs_slice()
                            .iter()
                            .find(|&&(f, _)| f == fi)
                            .map_or(fallback, |&(_, e)| e)
                    };
                    for &fi in &f1 {
                        if f2.contains(&fi) {
                            if !both_moved.contains(&fi) {
                                both_moved.push(fi);
                            }
                        } else if !maybe_moved.iter().any(|&(mf, _)| mf == fi) {
                            let mexpr = lookup_move(dst, fi, first_move);
                            maybe_moved.push((fi, mexpr));
                        }
                    }
                    for &fi in &f2 {
                        if !f1.contains(&fi) && !maybe_moved.iter().any(|&(mf, _)| mf == fi) {
                            let mexpr = lookup_move(src, fi, second_move);
                            maybe_moved.push((fi, mexpr));
                        }
                    }
                    for &(fi, mexpr) in mb1.iter().chain(mb2.iter()) {
                        if !both_moved.contains(&fi) && !maybe_moved.iter().any(|&(mf, _)| mf == fi)
                        {
                            maybe_moved.push((fi, mexpr));
                        }
                    }
                    if is_lin && !maybe_moved.is_empty() {
                        InitState::MaybeMoved {
                            move_expr: first_move,
                        }
                    } else {
                        InitState::PartialMoved {
                            moved_fields: both_moved,
                            maybe_moved_fields: maybe_moved,
                            first_move,
                        }
                    }
                }
                (InitState::Uninitialized, InitState::Live)
                | (InitState::Live, InitState::Uninitialized) => {
                    if needs_drop && !dst.drop_flag_emitted {
                        self.emit_cleanup_site(
                            join_expr,
                            CleanupAction::SetDropFlag,
                            local,
                            local_ty,
                        );
                        dst.drop_flag_emitted = true;
                    }
                    InitState::MaybeMoved {
                        move_expr: join_expr,
                    }
                }
                (
                    InitState::PartialMoved {
                        moved_fields,
                        maybe_moved_fields: prev_maybe,
                        first_move,
                    },
                    InitState::Live,
                )
                | (
                    InitState::Live,
                    InitState::PartialMoved {
                        moved_fields,
                        maybe_moved_fields: prev_maybe,
                        first_move,
                    },
                ) => {
                    // Issue 0026 (D26-A): conditional partial move (`if flag { eat(p.a); }`).
                    // Every field moved on one branch is live on the other, so promote it to
                    // `maybe_moved_fields` and emit per-field dynamic drop flags.
                    let mut maybe_moved: SmallVec<[(u32, ExprId); 4]> = prev_maybe;
                    for fi in moved_fields {
                        if !maybe_moved.iter().any(|&(mf, _)| mf == fi) {
                            let mexpr = dst
                                .field_move_exprs_slice()
                                .iter()
                                .chain(src.field_move_exprs_slice().iter())
                                .find(|&&(f, _)| f == fi)
                                .map_or(first_move, |&(_, e)| e);
                            maybe_moved.push((fi, mexpr));
                        }
                    }
                    InitState::PartialMoved {
                        moved_fields: SmallVec::new(),
                        maybe_moved_fields: maybe_moved,
                        first_move,
                    }
                }
                (InitState::PartialMoved { first_move, .. }, _)
                | (_, InitState::PartialMoved { first_move, .. }) => InitState::MaybeMoved {
                    move_expr: first_move,
                },
                (InitState::Uninitialized, InitState::Moved { .. })
                | (InitState::Moved { .. }, InitState::Uninitialized) => InitState::Uninitialized,
                (InitState::Uninitialized, InitState::MaybeMoved { move_expr })
                | (InitState::MaybeMoved { move_expr }, InitState::Uninitialized) => {
                    InitState::MaybeMoved { move_expr }
                }
            };
            // Arm conditional fields on *each* predecessor. A sibling may
            // already have a flag, or both subtrees may have moved the same
            // field at different expressions before a later join needs it.
            if needs_drop
                && matches!(
                    joined,
                    InitState::PartialMoved { .. } | InitState::MaybeMoved { .. }
                )
            {
                let left = &*dst;
                let right = src;
                let mut fields = SmallVec::<[u32; 4]>::new();
                match &joined {
                    InitState::PartialMoved {
                        maybe_moved_fields, ..
                    } => {
                        fields.extend(maybe_moved_fields.iter().map(|&(f, _)| f));
                    }
                    InitState::MaybeMoved { .. } => {
                        for source in [left, right] {
                            for &(fi, _) in source.field_move_exprs_slice() {
                                if !fields.contains(&fi) {
                                    fields.push(fi);
                                }
                            }
                        }
                        if !fields.is_empty() {
                            for source in [left, right] {
                                if !source.drop_flag_emitted
                                    && let Some(init) = source.init_expr
                                {
                                    self.emit_cleanup_site(
                                        init,
                                        CleanupAction::SetDropFlag,
                                        local,
                                        local_ty,
                                    );
                                }
                            }
                        }
                    }
                    _ => unreachable!(),
                }
                for &fi in &fields {
                    for source in [left, right] {
                        if source.field_drop_flags_slice().contains(&fi) {
                            continue;
                        }
                        if let Some(init) = source.init_expr {
                            self.emit_cleanup_site_field(
                                init,
                                CleanupAction::SetDropFlag,
                                Some(fi),
                                local,
                                local_ty,
                            );
                        }
                        for &(f, site) in source.field_move_exprs_slice() {
                            if f == fi {
                                self.emit_cleanup_site_field(
                                    site,
                                    CleanupAction::ClearDropFlag,
                                    Some(fi),
                                    local,
                                    local_ty,
                                );
                            }
                        }
                    }
                }
                for fi in fields {
                    if !dst.field_drop_flags_slice().contains(&fi) {
                        dst.extra_mut().field_drop_flags_emitted.push(fi);
                    }
                }
            }
            // Keep each predecessor's move site until cleanup becomes conditional.
            // A flag already used on one path says nothing about a sibling path.
            if needs_drop
                && matches!(
                    joined,
                    InitState::Moved { .. } | InitState::MaybeMoved { .. }
                )
            {
                let mut sites: SmallVec<[ExprId; 2]> = dst
                    .extra
                    .as_deref_mut()
                    .map(|e| std::mem::take(&mut e.pending_moves))
                    .unwrap_or_default();
                for source in [&*dst, src] {
                    if source.drop_flag_emitted {
                        continue;
                    }
                    if let InitState::Moved { move_expr } = source.state {
                        for site in std::iter::once(move_expr)
                            .chain(source.pending_moves_slice().iter().copied())
                        {
                            if !sites.contains(&site) {
                                sites.push(site);
                            }
                        }
                    }
                }
                if matches!(joined, InitState::MaybeMoved { .. })
                    || dst.drop_flag_emitted
                    || src.drop_flag_emitted
                {
                    for site in sites {
                        self.emit_cleanup_site(site, CleanupAction::ClearDropFlag, local, local_ty);
                    }
                    dst.drop_flag_emitted = true;
                } else if !sites.is_empty() {
                    dst.extra_mut().pending_moves = sites;
                }
            }
            dst.state = joined;
            dst.shared_borrows = dst.shared_borrows.max(src.shared_borrows);
            dst.mut_borrows = dst.mut_borrows.max(src.mut_borrows);
            dst.drop_flag_emitted |= src.drop_flag_emitted;
            if let Some(o_extra) = src.extra.as_deref() {
                if !o_extra.field_drop_flags_emitted.is_empty() {
                    let merged = &mut dst.extra_mut().field_drop_flags_emitted;
                    for &fi in &o_extra.field_drop_flags_emitted {
                        if !merged.contains(&fi) {
                            merged.push(fi);
                        }
                    }
                }
                if !o_extra.field_move_exprs.is_empty() {
                    let merged = &mut dst.extra_mut().field_move_exprs;
                    for &(fi, mexpr) in &o_extra.field_move_exprs {
                        if !merged.contains(&(fi, mexpr)) {
                            merged.push((fi, mexpr));
                        }
                    }
                }
                if !o_extra.env_borrows.is_empty() {
                    let merged = &mut dst.extra_mut().env_borrows;
                    for &env_loc in &o_extra.env_borrows {
                        if !merged.contains(&env_loc) {
                            merged.push(env_loc);
                        }
                    }
                }
            }
            dst.live_across_unwind |= src.live_across_unwind;
            dst.is_owned_dyn &= src.is_owned_dyn;
            dst.is_proven_repeatable_closure &= src.is_proven_repeatable_closure;
            dst.callable_invocations = dst.callable_invocations.max(src.callable_invocations);
            if dst.callable_origin_param != src.callable_origin_param {
                dst.callable_origin_param = dst.callable_origin_param.or(src.callable_origin_param);
            }
        }
        // Join active `DirectPassing` slot consumption states across branches (Issue 0034).
        for (op_decl, a_st) in acc.dp_slots.iter_mut() {
            if let Some(b_st) = other.dp_slot_state(*op_decl) {
                *a_st = match (a_st.clone(), b_st.clone()) {
                    (InitState::Live, InitState::Live) => InitState::Live,
                    (InitState::Moved { move_expr }, InitState::Moved { .. }) => {
                        InitState::Moved { move_expr }
                    }
                    (InitState::Moved { move_expr }, _)
                    | (_, InitState::Moved { move_expr })
                    | (InitState::MaybeMoved { move_expr }, _)
                    | (_, InitState::MaybeMoved { move_expr }) => {
                        InitState::MaybeMoved { move_expr }
                    }
                    _ => InitState::MaybeMoved {
                        move_expr: join_expr,
                    },
                };
            }
        }
        for (op_decl, b_st) in &other.dp_slots {
            if acc.dp_slot_state(*op_decl).is_none() {
                let joined = match b_st {
                    InitState::Live => InitState::Live,
                    InitState::Moved { move_expr } | InitState::MaybeMoved { move_expr } => {
                        InitState::MaybeMoved {
                            move_expr: *move_expr,
                        }
                    }
                    _ => InitState::MaybeMoved {
                        move_expr: join_expr,
                    },
                };
                acc.dp_slots.push((*op_decl, joined));
            }
        }
    }

    // The empty block inserted by elaboration checks the refinement
    // while visiting its result. Do not diagnose that same boundary again.
    fn checked_repeatable_boundary(&self, expr: ExprId) -> bool {
        let ExprView::Block {
            statements, result, ..
        } = self.body.expr_view(expr)
        else {
            return false;
        };
        let flag = semantic_pool::callback_guarantee::REPEATABLE;
        statements.is_empty()
            && result.is_some()
            && self
                .pt
                .fcu
                .pool
                .has_callback_guarantee(self.body.ty(expr).core, flag)
            && !self
                .pt
                .fcu
                .pool
                .has_callback_guarantee(self.body.ty(result).core, flag)
    }

    fn verify_repeatable_value(&mut self, state: &FlowState, operand: ExprId, site: ExprId) {
        let mut actual = operand;
        for _ in 0..8 {
            if actual.is_none() || actual.index() >= self.body.node_count() {
                break;
            }
            let ty = self.body.ty(actual).core;
            if self
                .pt
                .fcu
                .pool
                .has_callback_guarantee(ty, semantic_pool::callback_guarantee::REPEATABLE)
            {
                return;
            }
            if let ExprView::Block { statements, result } = self.body.expr_view(actual)
                && statements.is_empty()
                && result.is_some()
                && result.0 < actual.0
            {
                actual = result;
                continue;
            }
            break;
        }
        if actual.is_none() || actual.index() >= self.body.node_count() {
            return;
        }
        let actual_ty = self.body.ty(actual).core;
        let base_ty = self.pt.fcu.pool.callback_base(actual_ty);
        if matches!(
            self.pt.fcu.pool.view(base_ty),
            semantic_pool::TermData::Function { .. }
                | semantic_pool::TermData::PureFunction(_)
                | semantic_pool::TermData::UnsafeFunction(_)
                | semantic_pool::TermData::AbiFunction { .. }
        ) {
            return;
        }
        match self.body.expr_view(actual) {
            ExprView::Function(_) | ExprView::FunctionInstance { .. } => return,
            ExprView::Closure { .. } => {
                if self.last_expr_is_proven_repeatable && !self.last_expr_is_oneshot_closure {
                    return;
                }
                self.emit_error(
                    site,
                    diag_code::USE_AFTER_MOVE,
                    "cannot store closure consuming an affine capture into `refines { repeatable(itself) }` callback",
                );
                return;
            }
            ExprView::Local(l) => {
                if let Some(track) = state.locals.get(l.index()) {
                    if track.is_oneshot_closure {
                        self.emit_error(
                            site,
                            diag_code::USE_AFTER_MOVE,
                            "cannot store one-shot closure into `refines { repeatable(itself) }` callback",
                        );
                        return;
                    }
                    if track.is_proven_repeatable_closure {
                        return;
                    }
                    let origin = track
                        .callable_origin_param
                        .map(|p| p as usize)
                        .unwrap_or(l.index());
                    if origin < self.param_callable_multi.len() {
                        self.param_callable_multi[origin] = true;
                        return;
                    }
                }
            }
            _ => {}
        }
        self.emit_error(
            site,
            diag_code::USE_AFTER_MOVE,
            "cannot prove callback satisfies `repeatable(itself)` refinement",
        );
    }

    fn verify_loop_back_edge(
        &mut self,
        entry_locals: &LocalTracks,
        back_locals: &LocalTracks,
        entry_dp_slots: &[(fcu::DeclId, InitState)],
        back_dp_slots: &[(fcu::DeclId, InitState)],
        loop_expr: ExprId,
    ) {
        for (i, (entry, back)) in entry_locals.iter().zip(back_locals.iter()).enumerate() {
            // Issue #0411: a callable invoked on any path that can reach the loop header again
            // (normal fallthrough or `continue`) may execute more than once across iterations.
            // Calls that exit immediately (e.g. `return f();` or `break`) never reach this back-edge.
            if back.callable_invocations > entry.callable_invocations {
                let origin = entry
                    .callable_origin_param
                    .or(back.callable_origin_param)
                    .map(|p| p as usize)
                    .unwrap_or(i);
                if origin < self.param_callable_multi.len() {
                    self.param_callable_multi[origin] = true;
                }
            }
            if self.local_is_copy[i] && !entry.is_oneshot_closure {
                continue;
            }
            match &entry.state {
                InitState::Live => match &back.state {
                    InitState::Moved { move_expr }
                    | InitState::MaybeMoved { move_expr }
                    | InitState::PartialMoved {
                        first_move: move_expr,
                        ..
                    } => {
                        let name = self.local_label(LocalIdx(i as u32));
                        self.emit_move_error(
                            *move_expr,
                            loop_expr,
                            diag_code::LOOP_MOVE_VIOLATION,
                            format!(
                                "affine local {name} moved inside loop without reinitialization before next iteration"
                            ),
                            "inside this loop",
                        );
                    }
                    InitState::Live | InitState::Uninitialized => {}
                },
                // Issue 0194: a `PartialMoved` local at loop entry still has live fields;
                // moving any previously-live field (or the whole local) without reinitializing
                // it before the back-edge would move and drop the same field on every iteration.
                InitState::PartialMoved {
                    moved_fields: entry_moved,
                    maybe_moved_fields: entry_maybe,
                    ..
                } => match &back.state {
                    InitState::Moved { move_expr } | InitState::MaybeMoved { move_expr } => {
                        let name = self.local_label(LocalIdx(i as u32));
                        self.emit_move_error(
                            *move_expr,
                            loop_expr,
                            diag_code::LOOP_MOVE_VIOLATION,
                            format!(
                                "affine local {name} moved inside loop without reinitialization before next iteration"
                            ),
                            "inside this loop",
                        );
                    }
                    InitState::PartialMoved {
                        moved_fields: back_moved,
                        maybe_moved_fields: back_maybe,
                        first_move,
                    } => {
                        let newly_moved = back_moved.iter().any(|fi| !entry_moved.contains(fi))
                            || back_maybe.iter().any(|&(fi, _)| {
                                !entry_moved.contains(&fi)
                                    && !entry_maybe.iter().any(|&(ef, _)| ef == fi)
                            });
                        if newly_moved {
                            let move_expr = back
                                .field_move_exprs_slice()
                                .iter()
                                .rev()
                                .find(|&&(fi, _)| !entry_moved.contains(&fi))
                                .map_or(*first_move, |&(_, e)| e);
                            let name = self.local_label(LocalIdx(i as u32));
                            self.emit_move_error(
                                move_expr,
                                loop_expr,
                                diag_code::LOOP_MOVE_VIOLATION,
                                format!(
                                    "field of affine local {name} moved inside loop without reinitialization before next iteration"
                                ),
                                "inside this loop",
                            );
                        }
                    }
                    InitState::Live | InitState::Uninitialized => {}
                },
                InitState::Moved { .. }
                | InitState::MaybeMoved { .. }
                | InitState::Uninitialized => {}
            }
        }
        for (op_decl, entry_st) in entry_dp_slots {
            if matches!(entry_st, InitState::Live)
                && let Some((_, back_st)) = back_dp_slots.iter().find(|(d, _)| d == op_decl)
            {
                match back_st {
                    InitState::Moved { move_expr } | InitState::MaybeMoved { move_expr } => {
                        let op_name = self.decl_short_name(*op_decl);
                        self.emit_move_error(
                            *move_expr,
                            loop_expr,
                            diag_code::LOOP_MOVE_VIOLATION,
                            format!(
                                "non-Copy direct_passing effect `{op_name}` consumed inside loop; slot cannot be requested across multiple iterations"
                            ),
                            "inside this loop",
                        );
                    }
                    _ => {}
                }
            }
        }
    }

    fn exit_top_scope(&mut self, state: &mut FlowState, exit_expr: ExprId) {
        self.exit_top_scope_with_mode(state, exit_expr, true);
    }

    fn exit_top_scope_with_mode(
        &mut self,
        state: &mut FlowState,
        exit_expr: ExprId,
        include_moved_unwind_drops: bool,
    ) {
        if state.prep_scopes.last() == Some(&state.scopes.len()) {
            state.prep_scopes.pop();
        }
        let Some(frame) = state.scopes.pop() else {
            return;
        };
        // Release non-owning `PatView::Observe` borrows first, then LIFO owned cleanup.
        for &obs in frame.observe_locals.iter().rev() {
            state.release_borrow_held_by(obs);
        }
        // LIFO reverse-order cleanup per Flurry resource specification.
        for &local in frame.locals.iter().rev() {
            state.release_borrow_held_by(local);
            let idx = local.index();
            if idx >= state.locals.len() {
                continue;
            }
            let ty = self.body.locals[idx].ty.core;
            if state.locals[idx].requires_linear_use(self.local_is_linear[idx]) {
                let st_clone = state.locals[idx].state.clone();
                self.check_linear_local_consumed(
                    local,
                    ty,
                    &st_clone,
                    exit_expr,
                    "before leaving scope",
                );
            }
            if self.body.locals[idx]
                .flags
                .contains(LocalFlags::STACK_POOL_GUARD)
            {
                if matches!(state.locals[idx].state, InitState::Live) {
                    self.emit_cleanup_site(exit_expr, CleanupAction::RestoreStackPool, local, ty);
                }
                continue;
            }
            if !self.local_needs_drop[idx] {
                continue;
            }
            match &state.locals[idx].state {
                InitState::Live => {
                    self.emit_cleanup_site(exit_expr, CleanupAction::ScopeExitDrop, local, ty);
                }
                InitState::MaybeMoved { .. } => {
                    self.emit_maybe_moved_drop(exit_expr, local, ty, &state.locals[idx]);
                }
                InitState::PartialMoved {
                    moved_fields,
                    maybe_moved_fields,
                    ..
                } => {
                    let mut all_moved: SmallVec<[u32; 4]> = moved_fields.clone();
                    for &(mf, _) in maybe_moved_fields {
                        if !all_moved.contains(&mf) {
                            all_moved.push(mf);
                        }
                    }
                    let moved_copy = moved_fields.clone();
                    let maybe_copy = maybe_moved_fields.clone();
                    self.check_partial_move_user_drop(local, ty, &all_moved, exit_expr);
                    self.emit_partial_field_drops(exit_expr, local, ty, &moved_copy, &maybe_copy);
                }
                InitState::Moved { .. }
                    if include_moved_unwind_drops
                        && state.locals[idx].live_across_unwind
                        && state.locals[idx].drop_flag_emitted =>
                {
                    self.emit_cleanup_site(exit_expr, CleanupAction::DropConditional, local, ty);
                }
                InitState::Moved { .. } | InitState::Uninitialized => {}
            }
        }
    }

    /// Per `docs/resource-management/moves-and-initialization.md` ("部分移出与恢复") and
    /// `drop-elaboration.md`: if a partially moved local has a user `impl Drop`, verify that
    /// `Drop.drop(*self)` does not read any moved-out field.
    fn check_partial_move_user_drop(
        &mut self,
        local: LocalIdx,
        ty: TermId,
        moved_fields: &[u32],
        exit_expr: ExprId,
    ) {
        if moved_fields.is_empty() {
            return;
        }
        let Some(drop_fn) = crate::provider::nominal_drop_method(
            self.pt.fcu,
            ty,
            &self.proven_copy_rigids,
            &self.proven_linear_rigids,
        ) else {
            return;
        };
        // Inspect the user `Drop.drop(*self)` body to determine which fields of `self` (`Local(0)`)
        // it accesses. Track direct local aliases (`var s = self; s = self;`) via fixed-point
        // propagation, and conservatively set `reads_whole_self = true` for ANY use of `self` or
        // an alias outside direct single-field projections (`self.f`, `s.f`) or simple local
        // aliasing — closing tuple/struct aliasing (`let pair = (self, 0)`), helper calls,
        // closures, and whole-`self` derefs (Issue 0097 Defect B).
        let mut reads_whole_self = false;
        let mut accessed_fields: SmallVec<[u32; 8]> = SmallVec::new();
        if let Ok(Some(drop_body)) = self
            .provider
            .body_for(self.pt, fcu::VerifyKey::Decl(drop_fn))
        {
            let b = drop_body.as_ref();
            let mut self_aliases: rustc_hash::FxHashSet<LocalIdx> =
                rustc_hash::FxHashSet::default();
            self_aliases.insert(LocalIdx(0));
            let mut changed = true;
            while changed {
                changed = false;
                for i in 0..b.node_count() {
                    let eid = ExprId(i as u32);
                    match b.expr_view(eid) {
                        ExprView::Let { binding, value }
                        | ExprView::AssignLocal {
                            root: binding,
                            value,
                        } => {
                            if matches!(b.expr_view(value), ExprView::Local(l) if self_aliases.contains(&l))
                                && self_aliases.insert(binding)
                            {
                                changed = true;
                            }
                        }
                        _ => {}
                    }
                }
            }
            // Mark every `ExprId` that is a direct single-field projection operand or simple
            // alias RHS of a `self_aliases` local; any OTHER occurrence of a `self_aliases`
            // local means `self` escaped into a tuple/struct/call/closure/whole-deref.
            let mut safe_self_exprs: rustc_hash::FxHashSet<ExprId> =
                rustc_hash::FxHashSet::default();
            for i in 0..b.node_count() {
                let eid = ExprId(i as u32);
                match b.expr_view(eid) {
                    ExprView::PtrField { pointer, index, .. }
                    | ExprView::PtrAnonField { pointer, index, .. } => match b.expr_view(pointer) {
                        ExprView::Local(l) if self_aliases.contains(&l) => {
                            safe_self_exprs.insert(pointer);
                            if !accessed_fields.contains(&index) {
                                accessed_fields.push(index);
                            }
                        }
                        ExprView::ReadPtr(inner) if matches!(b.expr_view(inner), ExprView::Local(l) if self_aliases.contains(&l)) =>
                        {
                            safe_self_exprs.insert(pointer);
                            safe_self_exprs.insert(inner);
                            if !accessed_fields.contains(&index) {
                                accessed_fields.push(index);
                            }
                        }
                        _ => {}
                    },
                    ExprView::Field { value, index, .. }
                    | ExprView::AnonField { value, index, .. } => match b.expr_view(value) {
                        ExprView::Local(l) if self_aliases.contains(&l) => {
                            safe_self_exprs.insert(value);
                            if !accessed_fields.contains(&index) {
                                accessed_fields.push(index);
                            }
                        }
                        ExprView::ReadPtr(inner) if matches!(b.expr_view(inner), ExprView::Local(l) if self_aliases.contains(&l)) =>
                        {
                            safe_self_exprs.insert(value);
                            safe_self_exprs.insert(inner);
                            if !accessed_fields.contains(&index) {
                                accessed_fields.push(index);
                            }
                        }
                        _ => {}
                    },
                    ExprView::Let { binding, value }
                    | ExprView::AssignLocal {
                        root: binding,
                        value,
                    } => {
                        if self_aliases.contains(&binding)
                            && matches!(b.expr_view(value), ExprView::Local(l) if self_aliases.contains(&l))
                        {
                            safe_self_exprs.insert(value);
                        }
                    }
                    _ => {}
                }
            }
            for i in 0..b.node_count() {
                let eid = ExprId(i as u32);
                if let ExprView::Local(l) = b.expr_view(eid)
                    && self_aliases.contains(&l)
                    && !safe_self_exprs.contains(&eid)
                {
                    reads_whole_self = true;
                    break;
                }
            }
        } else {
            reads_whole_self = true;
        }
        if reads_whole_self || moved_fields.iter().any(|f| accessed_fields.contains(f)) {
            self.emit_error(
                exit_expr,
                diag_code::PARTIAL_MOVE_USE,
                format!(
                    "cannot drop partially moved local %{}: `Drop.drop` accesses moved-out field(s)",
                    local.0
                ),
            );
        }
    }

    fn exit_all_scopes_for_return(&mut self, state: &mut FlowState, return_expr: ExprId) {
        let min_depth = self
            .effect_handler_min_scope_depth
            .last()
            .copied()
            .unwrap_or(0);
        let scopes = state.scopes.clone();
        let start = min_depth.min(scopes.len());
        // Even inside a direct effect handler arm (where outer `Drop` cleanup is handled by the
        // outer frame), returning from the enclosing function abandons any live outer `Linear`
        // locals or `Linear` `DirectPassing` slots, so we MUST still enforce `E7409`.
        self.check_dp_frames_on_full_exit(state, return_expr, "before returning");
        for frame in scopes[..start].iter().rev() {
            for &local in frame.locals.iter().rev() {
                let idx = local.index();
                if idx >= state.locals.len() {
                    continue;
                }
                let ty = self.body.locals[idx].ty.core;
                if state.locals[idx].requires_linear_use(self.local_is_linear[idx]) {
                    let st_clone = state.locals[idx].state.clone();
                    self.check_linear_local_consumed(
                        local,
                        ty,
                        &st_clone,
                        return_expr,
                        "before returning",
                    );
                }
            }
        }
        for frame in scopes[start..].iter().rev() {
            for &obs in frame.observe_locals.iter().rev() {
                state.release_borrow_held_by(obs);
            }
            for &local in frame.locals.iter().rev() {
                state.release_borrow_held_by(local);
                let idx = local.index();
                if idx >= state.locals.len() {
                    continue;
                }
                let ty = self.body.locals[idx].ty.core;
                if state.locals[idx].requires_linear_use(self.local_is_linear[idx]) {
                    let st_clone = state.locals[idx].state.clone();
                    self.check_linear_local_consumed(
                        local,
                        ty,
                        &st_clone,
                        return_expr,
                        "before returning",
                    );
                }
                if self.body.locals[idx]
                    .flags
                    .contains(LocalFlags::STACK_POOL_GUARD)
                {
                    if matches!(state.locals[idx].state, InitState::Live) {
                        self.emit_cleanup_site(
                            return_expr,
                            CleanupAction::RestoreStackPool,
                            local,
                            ty,
                        );
                    }
                    continue;
                }
                if !self.local_needs_drop[idx] {
                    continue;
                }
                match state.locals[idx].state {
                    InitState::Live => {
                        self.emit_cleanup_site(
                            return_expr,
                            CleanupAction::ScopeExitDrop,
                            local,
                            ty,
                        );
                    }
                    InitState::MaybeMoved { .. } => {
                        self.emit_maybe_moved_drop(return_expr, local, ty, &state.locals[idx]);
                    }
                    InitState::PartialMoved {
                        ref moved_fields,
                        ref maybe_moved_fields,
                        ..
                    } => {
                        let mut all_moved: SmallVec<[u32; 4]> = moved_fields.clone();
                        for &(mf, _) in maybe_moved_fields {
                            if !all_moved.contains(&mf) {
                                all_moved.push(mf);
                            }
                        }
                        let moved_copy = moved_fields.clone();
                        let maybe_copy = maybe_moved_fields.clone();
                        self.check_partial_move_user_drop(local, ty, &all_moved, return_expr);
                        self.emit_partial_field_drops(
                            return_expr,
                            local,
                            ty,
                            &moved_copy,
                            &maybe_copy,
                        );
                    }
                    InitState::Moved { .. } | InitState::Uninitialized => {}
                }
            }
        }
    }

    fn mark_live_drops_across_unwind(&mut self, state: &mut FlowState) {
        for frame in state.scopes.iter().rev() {
            for &local in frame.locals.iter().rev() {
                let idx = local.index();
                if idx < state.locals.len()
                    && self.local_needs_drop[idx]
                    && !matches!(
                        state.locals[idx].state,
                        InitState::Moved { .. } | InitState::Uninitialized
                    )
                {
                    self.has_drop_across_unwind_point = true;
                    if !state.locals[idx].live_across_unwind {
                        state.locals[idx].live_across_unwind = true;
                    }
                }
            }
        }
    }

    fn unwind_dp_frames_for_jump(
        &mut self,
        exit_state: &mut FlowState,
        target_depth: usize,
        jump_expr: ExprId,
        context: &str,
    ) {
        let frames = self.active_dp_handler_frames.clone();
        for (frame_depth, slots) in frames.into_iter().rev() {
            if frame_depth <= target_depth {
                break;
            }
            for (op_decl, prev, is_lin, _site) in slots.into_iter().rev() {
                if is_lin
                    && !matches!(
                        exit_state.dp_slot_state(op_decl),
                        Some(InitState::Moved { .. })
                    )
                {
                    let op_name = self.decl_short_name(op_decl);
                    self.emit_error(
                        jump_expr,
                        diag_code::LINEAR_NOT_CONSUMED,
                        format!(
                            "`Linear` direct_passing effect `{op_name}` must be consumed exactly once ({context})"
                        ),
                    );
                }
                exit_state.restore_dp_slot(op_decl, prev);
            }
        }
    }

    fn check_dp_frames_on_full_exit(
        &mut self,
        state: &FlowState,
        exit_expr: ExprId,
        context: &str,
    ) {
        let mut check_state = state.clone();
        let frames = self.active_dp_handler_frames.clone();
        for (_depth, slots) in frames.into_iter().rev() {
            for (op_decl, prev, is_lin, _site) in slots.into_iter().rev() {
                if is_lin
                    && !matches!(
                        check_state.dp_slot_state(op_decl),
                        Some(InitState::Moved { .. })
                    )
                {
                    let op_name = self.decl_short_name(op_decl);
                    self.emit_error(
                        exit_expr,
                        diag_code::LINEAR_NOT_CONSUMED,
                        format!(
                            "`Linear` direct_passing effect `{op_name}` must be consumed exactly once ({context})"
                        ),
                    );
                }
                check_state.restore_dp_slot(op_decl, prev);
            }
        }
        let entry_lin_dp = self.entry_linear_dp_ops.clone();
        for (op_decl, _site) in entry_lin_dp {
            if !matches!(
                check_state.dp_slot_state(op_decl),
                Some(InitState::Moved { .. })
            ) {
                let op_name = self.decl_short_name(op_decl);
                self.emit_error(
                    exit_expr,
                    diag_code::LINEAR_NOT_CONSUMED,
                    format!(
                        "`Linear` direct_passing effect `{op_name}` must be consumed exactly once ({context})"
                    ),
                );
            }
        }
    }

    fn record_exit_cleanup_roots(&mut self, state: &FlowState, exit_expr: ExprId, reason: &str) {
        self.check_dp_frames_on_full_exit(state, exit_expr, reason);
        for frame in state.scopes.iter().rev() {
            for &local in frame.locals.iter().rev() {
                let idx = local.index();
                if idx < state.locals.len() {
                    let ty = self.body.locals[idx].ty.core;
                    if state.locals[idx].requires_linear_use(self.local_is_linear[idx]) {
                        let st_clone = state.locals[idx].state.clone();
                        self.check_linear_local_consumed(local, ty, &st_clone, exit_expr, reason);
                    }
                    if self.local_needs_drop[idx]
                        && !matches!(
                            state.locals[idx].state,
                            InitState::Moved { .. } | InitState::Uninitialized
                        )
                    {
                        self.record_drop_root(ty);
                    }
                }
            }
        }
    }

    fn check_linear_local_consumed(
        &mut self,
        local: LocalIdx,
        ty: TermId,
        st: &InitState,
        site_expr: ExprId,
        context: &str,
    ) {
        let name = self.local_label(local);
        match st {
            InitState::Live => {
                self.emit_error(
                    site_expr,
                    diag_code::LINEAR_NOT_CONSUMED,
                    format!("`Linear` local {name} must be consumed exactly once ({context})"),
                );
            }
            InitState::MaybeMoved { .. } => {
                self.emit_error(
                    site_expr,
                    diag_code::LINEAR_NOT_CONSUMED,
                    format!(
                        "`Linear` local {name} is only consumed on some control-flow paths; every path must consume it ({context})"
                    ),
                );
            }
            InitState::PartialMoved {
                moved_fields,
                maybe_moved_fields,
                ..
            } => {
                if !maybe_moved_fields.is_empty() || self.has_unmoved_linear_field(ty, moved_fields)
                {
                    self.emit_error(
                        site_expr,
                        diag_code::LINEAR_NOT_CONSUMED,
                        format!(
                            "`Linear` local {name} still has unconsumed linear field(s) ({context})"
                        ),
                    );
                }
            }
            InitState::Moved { .. } | InitState::Uninitialized => {}
        }
    }

    fn has_unmoved_linear_field(&self, ty: TermId, moved_fields: &[u32]) -> bool {
        let fcu = self.pt.fcu;
        match fcu.pool.view(ty) {
            semantic_pool::TermData::NormalForm { head, .. }
                if fcu.protocols.tuple_nf_decl != Some(head) =>
            {
                true
            }
            semantic_pool::TermData::Tuple(_)
            | semantic_pool::TermData::Record(_)
            | semantic_pool::TermData::NormalForm { .. } => {
                let (fields, _) = self.extract_aggregate_field_tys(ty);
                fields.iter().enumerate().any(|(i, &(_, ft))| {
                    !moved_fields.contains(&(i as u32))
                        && fcu.requires_exact_use(ft, &self.proven_linear_rigids)
                })
            }
            semantic_pool::TermData::Nominal { decl, args } => {
                let Some(nh) = fcu.decls.nominals.get(decl.0) else {
                    return true;
                };
                if !matches!(
                    nh.kind,
                    fcu::DeclKind::Struct | fcu::DeclKind::SyntheticStruct | fcu::DeclKind::Newtype
                ) {
                    return true;
                }
                let fw = fcu.pool.extra_slice(nh.fields);
                let field_count = fw.len() / 2;
                let direct_linear = fcu.protocols.linear_trait.is_some_and(|lt| {
                    fcu.find_matching_trait_impl(
                        lt,
                        ty,
                        &self.proven_copy_rigids,
                        &self.proven_linear_rigids,
                    )
                    .is_some()
                });
                // If the struct itself directly implements `Linear`, ALL of its fields must be
                // destructured/moved (partial field move leaves the linear struct shell unconsumed).
                if direct_linear && (0..field_count).any(|i| !moved_fields.contains(&(i as u32))) {
                    return true;
                }
                let arg_vec: SmallVec<[TermId; 8]> = args.iter().copied().collect();
                for i in 0..field_count {
                    if moved_fields.contains(&(i as u32)) {
                        continue;
                    }
                    let raw_ft = TermId(fw[i * 2 + 1]);
                    let ft = if arg_vec.is_empty() {
                        raw_ft
                    } else {
                        semantic_pool::subst_term(&fcu.pool, self.pt.tid, raw_ft, 0, &arg_vec)
                    };
                    if fcu.requires_exact_use(ft, &self.proven_linear_rigids) {
                        return true;
                    }
                }
                false
            }
            _ => true,
        }
    }

    /// Issue 0097 & Issue 0145: recursively inspect nested destructuring patterns for structs
    /// implementing custom `Drop`.
    ///
    /// When `skip_top_custom_drop` is `false` (i.e. nested inside a tuple/struct/variant/optional
    /// or destructuring an rvalue temporary where no parent local stays alive to run
    /// `Drop.drop(*self)`), ANY destructuring of a custom-`Drop` struct MUST check
    /// `check_partial_move_user_drop` (`E7408`) and reject silently skipping `Drop.drop(*self)`!
    fn check_nested_custom_drop_pattern(
        &mut self,
        pat: PatId,
        scrut_ty: TermId,
        site_expr: ExprId,
        skip_top_custom_drop: bool,
    ) {
        if pat.is_none() || pat.index() >= self.body.patterns.len() {
            return;
        }
        match self.body.pat_view(pat) {
            PatView::Binding { inner, .. } => {
                if inner.is_some() {
                    self.check_nested_custom_drop_pattern(
                        inner,
                        scrut_ty,
                        site_expr,
                        skip_top_custom_drop,
                    );
                }
            }
            PatView::Guard { pattern, .. } => {
                self.check_nested_custom_drop_pattern(
                    pattern,
                    scrut_ty,
                    site_expr,
                    skip_top_custom_drop,
                );
            }
            PatView::Or(alts) => {
                let alt_vec: SmallVec<[PatId; 4]> = alts.iter().collect();
                for a in alt_vec {
                    self.check_nested_custom_drop_pattern(
                        a,
                        scrut_ty,
                        site_expr,
                        skip_top_custom_drop,
                    );
                }
            }
            PatView::OptionalPresent(inner) => {
                if let semantic_pool::TermData::Optional(inner_ty) = self.pt.fcu.pool.view(scrut_ty)
                {
                    self.check_nested_custom_drop_pattern(inner, inner_ty, site_expr, false);
                }
            }
            PatView::ErrorResult { label, inner } => {
                if matches!(
                    self.pt.fcu.pool.view(scrut_ty),
                    semantic_pool::TermData::Pointer(_)
                ) {
                    return;
                }
                if let Some(err_ty) = label.get() {
                    if err_ty == TermId::ANY_TYPE {
                        if let semantic_pool::TermData::ErrorResult { errors, .. } =
                            self.pt.fcu.pool.view(scrut_ty)
                        {
                            let err_vec: SmallVec<[TermId; 4]> = errors.iter().copied().collect();
                            for e in err_vec {
                                self.check_nested_custom_drop_pattern(inner, e, site_expr, false);
                            }
                        }
                    } else {
                        self.check_nested_custom_drop_pattern(inner, err_ty, site_expr, false);
                    }
                } else if let semantic_pool::TermData::ErrorResult { result, .. }
                | semantic_pool::TermData::DeferredErrorResult { result, .. } =
                    self.pt.fcu.pool.view(scrut_ty)
                {
                    self.check_nested_custom_drop_pattern(inner, result, site_expr, false);
                }
            }
            PatView::Variant {
                declaration,
                index,
                fields,
            } => {
                if let Some(hdr) = self.pt.fcu.decls.nominals.get(declaration.0) {
                    let arg_vec: SmallVec<[TermId; 4]> = match self.pt.fcu.pool.view(scrut_ty) {
                        semantic_pool::TermData::Nominal { args, .. } => args.into_iter().collect(),
                        _ => SmallVec::new(),
                    };
                    let words = self.pt.fcu.pool.extra_slice(hdr.variants);
                    if !words.is_empty() {
                        let count = words[0] as usize;
                        let mut cursor = 1usize;
                        let mut variant_ftys: SmallVec<[TermId; 8]> = SmallVec::new();
                        for v_idx in 0..count {
                            if cursor + 3 > words.len() {
                                break;
                            }
                            let fcount = words[cursor + 2] as usize;
                            cursor += 3;
                            if cursor + fcount * 2 > words.len() {
                                break;
                            }
                            if v_idx as u32 == index {
                                for fi in 0..fcount {
                                    let raw_ft = TermId(words[cursor + fi * 2 + 1]);
                                    let ft = if arg_vec.is_empty() {
                                        raw_ft
                                    } else {
                                        semantic_pool::subst_term(
                                            &self.pt.fcu.pool,
                                            self.pt.tid,
                                            raw_ft,
                                            0,
                                            &arg_vec,
                                        )
                                    };
                                    variant_ftys.push(ft);
                                }
                                break;
                            }
                            cursor += fcount * 2;
                        }
                        let p_vec: SmallVec<[PatId; 8]> = fields.iter().collect();
                        for (fi, p) in p_vec.into_iter().enumerate() {
                            if let Some(&ft) = variant_ftys.get(fi) {
                                self.check_nested_custom_drop_pattern(p, ft, site_expr, false);
                            }
                        }
                    }
                }
            }
            PatView::Tuple(fs) | PatView::Record { fields: fs, .. } => {
                let sub_pats: SmallVec<[PatId; 8]> = fs.iter().collect();
                let (agg_fields, has_custom_drop) = self.extract_aggregate_field_tys(scrut_ty);
                if !skip_top_custom_drop && has_custom_drop && !agg_fields.is_empty() {
                    let mut moved_fields: SmallVec<[u32; 4]> = SmallVec::new();
                    for (fi, &(_, ft)) in agg_fields.iter().enumerate() {
                        if let Some(&sp) = sub_pats.get(fi)
                            && !matches!(self.body.pat_view(sp), PatView::Wild)
                            && !is_copy_with_proven_rigids(
                                self.pt,
                                ft,
                                self.provider,
                                &self.proven_copy_rigids,
                                0,
                            )
                        {
                            moved_fields.push(fi as u32);
                        }
                    }
                    if !moved_fields.is_empty() {
                        let prev_err = self.first_error;
                        let prev_count = self.pt.fcu.diags.sorted_diagnostics().len();
                        self.check_partial_move_user_drop(
                            LocalIdx(0),
                            scrut_ty,
                            &moved_fields,
                            site_expr,
                        );
                        let emitted = self.first_error != prev_err
                            || self.pt.fcu.diags.sorted_diagnostics().len() > prev_count;
                        if !emitted {
                            self.emit_error(
                                site_expr,
                                diag_code::PARTIAL_MOVE_USE,
                                "cannot destructure nested or temporary struct implementing custom `Drop`; bind it to a local variable first so `Drop.drop(*self)` is not skipped",
                            );
                        }
                    }
                }
                for (fi, &(_, ft)) in agg_fields.iter().enumerate() {
                    if let Some(&sp) = sub_pats.get(fi) {
                        self.check_nested_custom_drop_pattern(sp, ft, site_expr, false);
                    }
                }
            }
            PatView::AnonRecord(fs) => {
                let named_pats: SmallVec<[(fcu::SymId, PatId); 8]> = fs.iter().collect();
                let (agg_fields, has_custom_drop) = self.extract_aggregate_field_tys(scrut_ty);
                if !skip_top_custom_drop && has_custom_drop && !agg_fields.is_empty() {
                    let mut moved_fields: SmallVec<[u32; 4]> = SmallVec::new();
                    for (fi, &(fsym, ft)) in agg_fields.iter().enumerate() {
                        if let Some(&(_, sp)) = named_pats.iter().find(|&&(s, _)| Some(s) == fsym)
                            && !matches!(self.body.pat_view(sp), PatView::Wild)
                            && !is_copy_with_proven_rigids(
                                self.pt,
                                ft,
                                self.provider,
                                &self.proven_copy_rigids,
                                0,
                            )
                        {
                            moved_fields.push(fi as u32);
                        }
                    }
                    if !moved_fields.is_empty() {
                        let prev_err = self.first_error;
                        let prev_count = self.pt.fcu.diags.sorted_diagnostics().len();
                        self.check_partial_move_user_drop(
                            LocalIdx(0),
                            scrut_ty,
                            &moved_fields,
                            site_expr,
                        );
                        let emitted = self.first_error != prev_err
                            || self.pt.fcu.diags.sorted_diagnostics().len() > prev_count;
                        if !emitted {
                            self.emit_error(
                                site_expr,
                                diag_code::PARTIAL_MOVE_USE,
                                "cannot destructure nested or temporary struct implementing custom `Drop`; bind it to a local variable first so `Drop.drop(*self)` is not skipped",
                            );
                        }
                    }
                }
                for &(fsym, ft) in &agg_fields {
                    if let Some(&(_, sp)) = named_pats.iter().find(|&&(s, _)| Some(s) == fsym) {
                        self.check_nested_custom_drop_pattern(sp, ft, site_expr, false);
                    }
                }
            }
            _ => {}
        }
    }

    fn check_handler_arm_pattern(
        &mut self,
        pat: PatId,
        op_sig: TermId,
        capturing: bool,
        site_expr: ExprId,
    ) {
        if pat.is_none() || pat.index() >= self.body.patterns.len() {
            return;
        }
        let (mut op_param_tys, _, _, _, _) =
            crate::provider::inspect_fn_signature(self.pt.fcu, op_sig);
        if capturing {
            op_param_tys.push(TermId::CONTINUATION);
        }
        if op_param_tys.is_empty() {
            return;
        }
        if op_param_tys.len() == 1 {
            let pty = op_param_tys[0];
            self.check_pattern_wild_discards_linear(pat, pty, site_expr);
            self.check_nested_custom_drop_pattern(pat, pty, site_expr, false);
            if !self.pat_binds_non_copy(pat) && self.provider.needs_drop_type(self.pt, pty) {
                self.has_implicit_drop = true;
                self.record_drop_root(pty);
            }
            return;
        }
        match self.body.pat_view(pat) {
            PatView::Tuple(sub_pats) => {
                let pats: SmallVec<[PatId; 8]> = sub_pats.iter().collect();
                for (sp, &pty) in pats.into_iter().zip(op_param_tys.iter()) {
                    self.check_pattern_wild_discards_linear(sp, pty, site_expr);
                    self.check_nested_custom_drop_pattern(sp, pty, site_expr, false);
                    if !self.pat_binds_non_copy(sp) && self.provider.needs_drop_type(self.pt, pty) {
                        self.has_implicit_drop = true;
                        self.record_drop_root(pty);
                    }
                }
            }
            PatView::Wild => {
                for &pty in &op_param_tys {
                    self.check_pattern_wild_discards_linear(pat, pty, site_expr);
                    if self.provider.needs_drop_type(self.pt, pty) {
                        self.has_implicit_drop = true;
                        self.record_drop_root(pty);
                    }
                }
            }
            _ => {}
        }
    }

    fn check_pattern_wild_discards_linear(
        &mut self,
        pat: PatId,
        scrut_ty: TermId,
        site_expr: ExprId,
    ) {
        if pat.is_none() || pat.index() >= self.body.patterns.len() {
            return;
        }
        let fcu = self.pt.fcu;
        match self.body.pat_view(pat) {
            PatView::Wild => {
                if fcu.requires_exact_use(scrut_ty, &self.proven_linear_rigids) {
                    self.emit_error(
                        site_expr,
                        diag_code::LINEAR_NOT_CONSUMED,
                        "cannot discard `Linear` field or value with wildcard `_` or `...`",
                    );
                }
            }
            PatView::Tuple(fields)
            | PatView::Record { fields, .. }
            | PatView::NominalType { fields, .. } => {
                let f_vec: SmallVec<[PatId; 8]> = fields.iter().collect();
                for (i, fp) in f_vec.into_iter().enumerate() {
                    if let Some(ft) = self.project_field_ty_for_linear(scrut_ty, i) {
                        self.check_pattern_wild_discards_linear(fp, ft, site_expr);
                    }
                }
            }
            PatView::AnonRecord(fields) => {
                let f_vec: SmallVec<[PatId; 8]> = fields.iter().map(|(_, p)| p).collect();
                for (i, fp) in f_vec.into_iter().enumerate() {
                    if let Some(ft) = self.project_field_ty_for_linear(scrut_ty, i) {
                        self.check_pattern_wild_discards_linear(fp, ft, site_expr);
                    }
                }
            }
            PatView::OptionalPresent(inner) => {
                if let semantic_pool::TermData::Optional(inner_ty) = fcu.pool.view(scrut_ty) {
                    self.check_pattern_wild_discards_linear(inner, inner_ty, site_expr);
                }
            }
            PatView::ErrorResult { label, inner } => {
                if matches!(fcu.pool.view(scrut_ty), semantic_pool::TermData::Pointer(_)) {
                    return;
                }
                if let Some(err_ty) = label.get() {
                    if err_ty == TermId::ANY_TYPE {
                        if let semantic_pool::TermData::ErrorResult { errors, .. } =
                            fcu.pool.view(scrut_ty)
                        {
                            let err_vec: SmallVec<[TermId; 4]> = errors.iter().copied().collect();
                            for e in err_vec {
                                self.check_pattern_wild_discards_linear(inner, e, site_expr);
                            }
                        }
                    } else {
                        self.check_pattern_wild_discards_linear(inner, err_ty, site_expr);
                    }
                } else if let semantic_pool::TermData::ErrorResult { result, .. }
                | semantic_pool::TermData::DeferredErrorResult { result, .. } =
                    fcu.pool.view(scrut_ty)
                {
                    self.check_pattern_wild_discards_linear(inner, result, site_expr);
                }
            }
            PatView::Variant {
                declaration,
                index,
                fields,
            } => {
                if let Some(hdr) = fcu.decls.nominals.get(declaration.0) {
                    let arg_vec: SmallVec<[TermId; 4]> = match fcu.pool.view(scrut_ty) {
                        semantic_pool::TermData::Nominal { args, .. } => args.into_iter().collect(),
                        _ => SmallVec::new(),
                    };
                    let words = fcu.pool.extra_slice(hdr.variants);
                    if !words.is_empty() {
                        let count = words[0] as usize;
                        let mut cursor = 1usize;
                        for v_idx in 0..count {
                            if cursor + 3 > words.len() {
                                break;
                            }
                            let fcount = words[cursor + 2] as usize;
                            cursor += 3;
                            if cursor + fcount * 2 > words.len() {
                                break;
                            }
                            if v_idx as u32 == index {
                                let p_vec: SmallVec<[PatId; 8]> = fields.iter().collect();
                                for (fi, p) in p_vec.into_iter().enumerate() {
                                    if fi >= fcount {
                                        break;
                                    }
                                    let raw_ft = TermId(words[cursor + fi * 2 + 1]);
                                    let ft = if arg_vec.is_empty() {
                                        raw_ft
                                    } else {
                                        semantic_pool::subst_term(
                                            &fcu.pool,
                                            self.pt.tid,
                                            raw_ft,
                                            0,
                                            &arg_vec,
                                        )
                                    };
                                    self.check_pattern_wild_discards_linear(p, ft, site_expr);
                                }
                                break;
                            }
                            cursor += fcount * 2;
                        }
                    }
                }
            }
            PatView::Or(alts) => {
                let alt_vec: SmallVec<[PatId; 4]> = alts.iter().collect();
                for a in alt_vec {
                    self.check_pattern_wild_discards_linear(a, scrut_ty, site_expr);
                }
            }
            PatView::Observe { inner, .. }
            | PatView::Guard { pattern: inner, .. }
            | PatView::Remap { pattern: inner, .. } => {
                self.check_pattern_wild_discards_linear(inner, scrut_ty, site_expr);
            }
            _ => {}
        }
    }

    fn project_field_ty_for_linear(&self, scrut_ty: TermId, idx: usize) -> Option<TermId> {
        let fcu = self.pt.fcu;
        match fcu.pool.view(scrut_ty) {
            semantic_pool::TermData::Tuple(elems) => elems.get(idx).copied(),
            semantic_pool::TermData::NormalForm { head, args, .. }
                if fcu.protocols.tuple_nf_decl == Some(head) =>
            {
                let (fields, _) = crate::provider::owned_nf_elements(fcu, head, &args, None);
                fields.get(idx).copied()
            }
            semantic_pool::TermData::Record(fields) => fields.get(idx).map(|&(_, ft)| ft),
            semantic_pool::TermData::Nominal { decl, args } => {
                let nh = fcu.decls.nominals.get(decl.0)?;
                let fw = fcu.pool.extra_slice(nh.fields);
                let raw_ft = TermId(*fw.get(idx * 2 + 1)?);
                if args.is_empty() {
                    Some(raw_ft)
                } else {
                    let arg_vec: SmallVec<[TermId; 8]> = args.iter().copied().collect();
                    Some(semantic_pool::subst_term(
                        &fcu.pool,
                        self.pt.tid,
                        raw_ft,
                        0,
                        &arg_vec,
                    ))
                }
            }
            _ => None,
        }
    }
}

/// Run Sub-Verifier 1 (affine `Once`, move/borrow checking & compact `CleanupPlan` emission)
/// on a single `BodyIrRef`.
pub fn verify_affine_and_cleanup(
    pt: &mut PerThread<'_>,
    unit: AnalUnit,
    file: FileId,
    body: BodyIrRef<'_>,
    provider: &dyn VerifyBodyProvider,
    oracle: &mut dyn CalleeOracle,
) -> AffineCleanupOutput {
    let local_count = body.locals.len();
    let param_count = (body.header.param_count as usize).min(local_count);

    // Collect rigid type parameters proven `Copy` / `Linear` either by:
    // 1. Signature-level `requires T :- Copy` / `requires T :- Linear` (or any trait with
    //    transitive `Copy` / `Linear` supertraits), resolved canonically from `OpenInstanceKey`
    //    `decl_inputs` and structural signature-to-body type matching (zero magic-number
    //    `DeclId` arithmetic; `GAP-05-08` / `DIV-05-01`), OR
    // 2. Disjunctive type-equality preconditions `requires T == u8 or T == u16 ...`.
    let mut proven_copy_rigids: SmallVec<[TermId; 4]> = SmallVec::new();
    let mut proven_linear_rigids: SmallVec<[TermId; 4]> = SmallVec::new();
    let mut proven_trait_bounds: SmallVec<[(TermId, fcu::DeclId); 4]> = SmallVec::new();
    let mut bound_subst: SmallVec<[(u32, TermId); 8]> = SmallVec::new();
    if let Some(fcu::VerifyKey::Instance(inst_id)) = fcu::VerifyKey::from_anal_unit(unit)
        && let Some(inst_key) = pt.fcu.open_instances.key(inst_id)
    {
        for (idx, &raw_term) in pt
            .fcu
            .pool
            .extra_slice(inst_key.decl_inputs)
            .iter()
            .enumerate()
        {
            record_bound_subst(&mut bound_subst, idx as u32, TermId(raw_term));
        }
    }
    if let Some(sig) = provider.resolve_decl_sig(pt, body.header.decl) {
        collect_bound_subst_from_sig_and_body(&pt.fcu.pool, sig.sig, body, &mut bound_subst);
        for (i, p) in fcu_tyres::decode_param_decls(&pt.fcu.pool, sig.type_params)
            .iter()
            .enumerate()
        {
            if !bound_subst.iter().any(|&(idx, _)| idx == i as u32) {
                let rigid = pt.fcu.pool.intern_term(
                    pt.tid,
                    &semantic_pool::TermKey::Rigid {
                        decl: fcu::runtime_env::clause_rigid(body.header.decl, i),
                        sort: p.sort,
                    },
                );
                record_bound_subst(&mut bound_subst, i as u32, rigid);
            }
        }
        let env = fcu_tyres::CapabilityEnv::from_signature(pt, sig.capabilities);
        let mut args = Vec::new();
        for &(index, ty) in &bound_subst {
            args.resize(args.len().max(index as usize + 1), TermId::ANY_TYPE);
            args[index as usize] = ty;
        }
        let resolve = |subject| match pt.fcu.pool.view(subject) {
            semantic_pool::TermData::Bound {
                depth: 0, index, ..
            } => bound_subst
                .iter()
                .find(|(idx, _)| *idx == index)
                .map(|&(_, ty)| ty),
            semantic_pool::TermData::Rigid { .. } => Some(subject),
            _ if !args.contains(&TermId::ANY_TYPE) => Some(semantic_pool::subst_term(
                &pt.fcu.pool,
                pt.tid,
                subject,
                0,
                &args,
            )),
            _ => None,
        };
        for (_, goal, _) in env.expand_super_traits(pt) {
            if let Some(ty) = resolve(goal.subject.core) {
                if !proven_trait_bounds.contains(&(ty, goal.trait_id)) {
                    proven_trait_bounds.push((ty, goal.trait_id));
                }
                if pt.fcu.protocols.copy_trait == Some(goal.trait_id)
                    && !proven_copy_rigids.contains(&ty)
                {
                    proven_copy_rigids.push(ty);
                }
            }
        }
        for clause in fcu_tyres::decode_clauses(&pt.fcu.pool, sig.capabilities) {
            if let fcu_tyres::ClauseItem::TypePred {
                pred,
                subject,
                expected: true,
            } = clause
                && type_pred_implies_copy(pt.fcu.pool.sym_str(pred))
                && let Some(ty) = resolve(subject)
                && !proven_copy_rigids.contains(&ty)
            {
                proven_copy_rigids.push(ty);
            }
        }
        proven_linear_rigids.extend(env.exact_use_inputs(pt).into_iter().filter_map(resolve));
    }
    let pre_range = body.contracts.preconditions;
    let pre_start = pre_range.start as usize;
    let pre_end = (pre_start + pre_range.len as usize).min(body.extra.len());
    for &raw_pre in &body.extra[pre_start..pre_end] {
        let pre = ExprId(raw_pre);
        collect_copy_rigids_from_precondition(pt, body, pre, provider, &mut proven_copy_rigids);
    }

    let mut local_is_copy = Vec::with_capacity(local_count);
    let mut local_is_linear = Vec::with_capacity(local_count);
    let mut local_needs_drop = Vec::with_capacity(local_count);
    let is_comptime_erased_ty = |fcu: &fcu::Fcu, ty: TermId| -> bool {
        match fcu.pool.view(ty) {
            semantic_pool::TermData::Primitive(p) => p.is_comptime_only(),
            semantic_pool::TermData::DomainMarker(d) => d != semantic_pool::DomainMarker::Any,
            semantic_pool::TermData::ComptimeFunction(_)
            | semantic_pool::TermData::NormalFormFunction { .. }
            | semantic_pool::TermData::CodeExpr { .. }
            | semantic_pool::TermData::CodePattern { .. } => true,
            semantic_pool::TermData::Nominal { decl, .. } => {
                fcu.decls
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
            }
            semantic_pool::TermData::NormalForm { head, .. } => fcu
                .cold_meta
                .decl_path(head)
                .is_some_and(|p| p.starts_with("meta.")),
            _ => false,
        }
    };
    for meta in body.locals {
        let ty = meta.ty.core;
        if meta.flags.contains(body_ir::LocalFlags::COMPTIME_REF)
            || is_comptime_erased_ty(pt.fcu, ty)
        {
            local_is_copy.push(true);
            local_is_linear.push(false);
            local_needs_drop.push(false);
            continue;
        }
        let is_lin = pt.fcu.requires_exact_use(ty, &proven_linear_rigids);
        let is_cp = !is_lin
            && (is_copy_with_proven_rigids(pt, ty, provider, &proven_copy_rigids, 0)
                || is_copy_with_proven_bounds(
                    pt,
                    ty,
                    provider,
                    &proven_copy_rigids,
                    &proven_trait_bounds,
                    0,
                ));
        local_is_copy.push(is_cp);
        local_is_linear.push(is_lin);
        // Exact-use and structural cleanup are independent. An enum may
        // carry a linear token in one variant and an affine owner requiring
        // Drop in another. Coverage can rule out the former, not the latter.
        local_needs_drop.push(!is_cp && provider.needs_drop_type(pt, ty));
    }

    let mut param_dispositions = Vec::with_capacity(param_count);
    for i in 0..param_count {
        let ty = body.locals[i].ty.core;
        let default_disp = if type_is_pointer(pt.fcu, ty) {
            AffineParamDisposition::BorrowRead
        } else if local_is_copy[i] {
            AffineParamDisposition::Copy
        } else {
            AffineParamDisposition::Move
        };
        param_dispositions.push(default_disp);
    }

    let mut state = FlowState::new(local_count);
    // Issue 0034: seed active non-Copy `DirectPassing` slots from this function's declared
    // effect row so multiple requests inside the function (`take_two`) emit `E7401` and
    // unconsumed `Linear` `DirectPassing` effects (`unused`) emit `E7409`.
    let mut entry_linear_dp_ops: SmallVec<[(fcu::DeclId, ExprId); 2]> = SmallVec::new();
    let fn_effect_row = provider
        .resolve_decl_sig(pt, body.header.decl)
        .map(|sig| crate::provider::inspect_fn_signature(pt.fcu, sig.sig).2)
        .unwrap_or(TermId::EMPTY_ROW);
    if fn_effect_row != TermId::EMPTY_ROW {
        let dp_ops: SmallVec<[(fcu::DeclId, SmallVec<[TermId; 2]>); 4]> =
            match pt.fcu.pool.view(fn_effect_row) {
                semantic_pool::TermData::Computation { effects, .. } => effects
                    .iter()
                    .map(|op| (op.decl, op.args.iter().copied().collect()))
                    .collect(),
                _ => SmallVec::new(),
            };
        for (op_decl, op_args) in dp_ops {
            if let Some(meta) = pt.fcu.decls.meta(op_decl)
                && meta.kind == fcu::DeclKind::EffectOp
                && pt.fcu.decls.is_direct_passing(op_decl)
                && let Some(op_sig) = provider.resolve_decl_sig(pt, op_decl)
                && let Some(raw_ret) = extract_effect_op_ret_ty(pt.fcu, op_sig.sig)
            {
                let ret_ty = if op_args.is_empty() {
                    raw_ret
                } else {
                    semantic_pool::subst_term(&pt.fcu.pool, pt.tid, raw_ret, 0, &op_args)
                };
                if ret_ty != TermId::VOID && ret_ty != TermId::UNIT {
                    let is_lin = pt.fcu.requires_exact_use(ret_ty, &proven_linear_rigids);
                    let is_cp = !is_lin
                        && is_copy_with_proven_rigids(pt, ret_ty, provider, &proven_copy_rigids, 0);
                    if !is_cp {
                        state.set_dp_slot(op_decl, InitState::Live);
                        if is_lin {
                            entry_linear_dp_ops.push((op_decl, body.root));
                        }
                    }
                }
            }
        }
    }
    // Parameters, runtime env params, and enclosing deriver/environment config params start Live
    // in the outermost function scope.
    let init_params = (param_count + body.header.env_param_count as usize).min(local_count);
    for i in 0..local_count {
        if i < init_params
            || body.locals[i]
                .flags
                .intersects(body_ir::LocalFlags::PARAM | body_ir::LocalFlags::ENV_PARAM)
        {
            let l = LocalIdx::new(i as u32);
            state.declare_in_scope(l);
            state.locals[i].initialize(body.root);
            if i < param_count {
                state.locals[i].callable_origin_param = Some(i as u32);
            }
        }
    }

    let mut checker = AffineChecker {
        pt,
        unit,
        file,
        body,
        provider,
        oracle,
        local_is_copy,
        local_is_linear,
        local_needs_drop,
        proven_copy_rigids,
        proven_linear_rigids,
        param_dispositions,
        param_callable_multi: vec![false; param_count],
        cleanup_sites: Vec::new(),
        full_roots: Default::default(),
        drop_glue_roots: Vec::new(),
        loop_stack: Vec::new(),
        active_handler_continuations: Vec::new(),
        effect_handler_min_scope_depth: Vec::new(),
        capturing_handler_frames: Vec::new(),
        entry_linear_dp_ops,
        active_dp_handler_frames: Vec::new(),
        unsafe_depth: 0,
        probe_mode: false,
        closure_capture_frames: Vec::new(),
        last_expr_is_oneshot_closure: false,
        last_expr_is_proven_repeatable: false,
        last_expr_is_linear_closure: false,
        last_expr_is_owned_dyn: false,
        has_drop_across_unwind_point: false,
        has_implicit_drop: false,
        first_error: None,
    };

    if body.root.is_some() {
        checker.check_expr(&mut state, body.root);
    }
    if !state.diverged {
        let entry_lin_dp = checker.entry_linear_dp_ops.clone();
        for (op_decl, site) in entry_lin_dp {
            if !matches!(state.dp_slot_state(op_decl), Some(InitState::Moved { .. })) {
                let op_name = checker.decl_short_name(op_decl);
                checker.emit_error(
                    site,
                    diag_code::LINEAR_NOT_CONSUMED,
                    format!(
                        "`Linear` direct_passing effect `{op_name}` must be consumed exactly once (before leaving function)"
                    ),
                );
            }
        }
        checker.exit_top_scope(&mut state, body.root);
    }

    // Enforce `requires repeatable(f)` at non-private contract boundaries for closure parameters
    // invoked multiple times or stored into `refines { repeatable(itself) }` fields (Issues #0408, #0412).
    let (boundary, _, is_spec) = crate::provider::resolve_body_contract_header(
        body,
        checker.pt.fcu.decls.meta(body.header.decl).copied(),
        checker
            .pt
            .fcu
            .decls
            .contracts
            .get(body.header.decl.0)
            .copied(),
    );
    let sig_guarantees = checker
        .provider
        .resolve_decl_sig(checker.pt, body.header.decl)
        .map(|sig| {
            checker
                .pt
                .fcu
                .pool
                .extra_slice(sig.result_guarantees)
                .to_vec()
        });
    let sig_words = sig_guarantees.as_deref().unwrap_or_default();
    let param_declared_repeatable = |idx: usize| -> bool {
        let pty = body
            .locals
            .get(idx)
            .map(|m| m.ty.core)
            .unwrap_or(TermId::UNIT);
        checker
            .pt
            .fcu
            .pool
            .has_callback_guarantee(pty, semantic_pool::callback_guarantee::REPEATABLE)
            || fcu::decl_table::SignatureGuarantee::decode(sig_words).any(
                |g| matches!(g, fcu::decl_table::SignatureGuarantee::Repeatable(slot) if slot == idx as u32),
            )
    };
    if !is_spec && boundary != fcu::ContractBoundary::Private {
        for i in 0..param_count {
            if !checker
                .param_callable_multi
                .get(i)
                .copied()
                .unwrap_or(false)
            {
                continue;
            }
            let pty = body
                .locals
                .get(i)
                .map(|m| m.ty.core)
                .unwrap_or(TermId::UNIT);
            let pbase = checker.pt.fcu.pool.callback_base(pty);
            if !matches!(
                checker.pt.fcu.pool.view(pbase),
                semantic_pool::TermData::ContextualClosure { .. }
                    | semantic_pool::TermData::Closure { .. }
            ) {
                continue;
            }
            if !param_declared_repeatable(i) {
                let pname = body
                    .locals
                    .get(i)
                    .and_then(|m| m.name.get())
                    .map(|s| checker.pt.fcu.pool.sym_str(s).to_string())
                    .unwrap_or_else(|| format!("param #{i}"));
                checker.emit_error(
                    body.root,
                    diag_code::USE_AFTER_MOVE,
                    format!(
                        "public/interface function uses closure parameter `{pname}` as repeatable without `requires repeatable({pname})`"
                    ),
                );
            }
        }
    }

    // Resolve `DropGlue(TermId)` summaries for all required drop roots and fold their effects.
    let mut out = AffineCleanupOutput {
        proven_copy_rigids: checker.proven_copy_rigids,
        cleanup_sites: checker.cleanup_sites,
        drop_glue_roots: checker.drop_glue_roots,
        has_drop_across_unwind_point: checker.has_drop_across_unwind_point,
        has_implicit_drop: checker.has_implicit_drop,
        param_contracts: checker
            .param_dispositions
            .into_iter()
            .enumerate()
            .map(|(i, disposition)| ParamContractEntry {
                param_index: i as u16,
                disposition,
                ptr_attrs: if checker
                    .param_callable_multi
                    .get(i)
                    .copied()
                    .unwrap_or(false)
                    || param_declared_repeatable(i)
                {
                    PointerParamAttrs::CALLABLE_MULTI
                } else {
                    PointerParamAttrs::empty()
                },
            })
            .collect(),
        first_error: checker.first_error,
        ..AffineCleanupOutput::default()
    };

    let roots_snapshot = out.drop_glue_roots.clone();
    for ty in roots_snapshot {
        let drop_site = out
            .cleanup_sites
            .iter()
            .find_map(|site| {
                if matches!(
                    site.action,
                    CleanupAction::ScopeExitDrop
                        | CleanupAction::DropUnconditional
                        | CleanupAction::DropConditional
                        | CleanupAction::DropPartialField
                ) && body
                    .locals
                    .get(site.local.index())
                    .is_some_and(|meta| meta.ty.core == ty)
                {
                    Some((site.local, ExprId(site.expr_id)))
                } else {
                    None
                }
            })
            .or_else(|| {
                body.locals.iter().enumerate().find_map(|(idx, meta)| {
                    if meta.ty.core == ty {
                        Some((LocalIdx::new(idx as u32), body.root))
                    } else {
                        None
                    }
                })
            });
        let components = if checker.full_roots.contains(&ty) {
            crate::provider::cleanup_summary_types(checker.pt, ty)
        } else {
            Some(vec![ty])
        };
        let Some(components) = components else {
            if !checker.oracle.suppress_diagnostics() {
                let diag = checker.pt.fcu.diags.emit(
                    unit,
                    file,
                    SourceSpan::new(body.header.body_span.start, body.header.body_span.end),
                    Severity::Error,
                    Some(diag_code::BUDGET_EXCEEDED),
                    "structural cleanup exceeds the verification depth budget",
                );
                out.first_error.get_or_insert(diag);
            }
            continue;
        };
        for component in components {
            match checker.oracle.resolve_drop_glue(checker.pt, component) {
                Ok(drop_summary) => {
                    if let Some(receiver) = drop_summary.param_contracts.first() {
                        if component == ty {
                            out.direct_receivers.insert(ty, receiver.ptr_attrs);
                        }
                        out.drop_receivers
                            .entry(ty)
                            .and_modify(|attrs| {
                                *attrs |= receiver.ptr_attrs & PointerParamAttrs::INDIRECT;
                                if !receiver.ptr_attrs.contains(PointerParamAttrs::NOCAPTURE) {
                                    attrs.remove(PointerParamAttrs::NOCAPTURE);
                                }
                            })
                            .or_insert(
                                receiver.ptr_attrs
                                    & (PointerParamAttrs::INDIRECT | PointerParamAttrs::NOCAPTURE),
                            );
                    }
                    out.drop_stack_bound = crate::codec::join_stack_bound_kind(
                        out.drop_stack_bound,
                        drop_summary.stack_bound_kind,
                    );
                    out.drop_max_stack_bytes =
                        out.drop_max_stack_bytes.max(drop_summary.stack_bytes);
                    out.drop_memory_effect =
                        join_memory_effect(out.drop_memory_effect, drop_summary.memory_effect);
                    out.drop_purity_tier =
                        join_purity_tier(out.drop_purity_tier, drop_summary.purity_tier);
                    if (drop_summary.purity_tier as u8) < (PurityTier::P4 as u8)
                        && out.impure_drop_site.is_none()
                    {
                        out.impure_drop_site = Some((ty, drop_site));
                    }
                    if !drop_summary.flags.contains(VerifyFlags::NO_FREE) {
                        out.free_drop.get_or_insert(DropEffectOrigin {
                            ty,
                            site: drop_site,
                        });
                    }
                    if !drop_summary.flags.contains(VerifyFlags::NO_SYNC) {
                        out.sync_drop.get_or_insert(DropEffectOrigin {
                            ty,
                            site: drop_site,
                        });
                    }
                    if !drop_summary.flags.contains(VerifyFlags::NO_TRAP_OR_UNWIND) {
                        out.drop_clears_no_trap = true;
                    }
                    if !drop_summary.flags.contains(VerifyFlags::TERMINATES) {
                        out.drop_clears_terminates = true;
                    }
                    if drop_summary.flags.contains(VerifyFlags::MAY_ABORT_OOM) {
                        out.drop_may_abort_oom = true;
                    }
                    if drop_summary
                        .flags
                        .contains(VerifyFlags::HAS_TEXT_PROVENANCE)
                    {
                        out.drop_has_text_provenance = true;
                    }
                    for fp in drop_summary.footprint {
                        // `Param(0)` of `Drop.drop(*self)` accesses the dropped local's own private
                        // storage slot, NOT parameter 0 of the enclosing caller!
                        if fp.root_kind == crate::codec::FootprintRootKind::Param {
                            continue;
                        }
                        // `EnvParam(k)` of `Drop.drop(*self)` refers to the `k`-th `quote`
                        // runtime parameter of `impl Drop`, NOT `caller.env_params[k]`.
                        // Defer it to `verify_memory_effects` where `component`'s bindings and
                        // the dropped local's `TypeRef.env` are relocated soundly.
                        if fp.root_kind == crate::codec::FootprintRootKind::EnvParam {
                            out.drop_env_footprints.push(DropEnvFootprint {
                                footprint: fp,
                                component_ty: component,
                                root_ty: ty,
                                drop_site,
                            });
                            continue;
                        }
                        out.drop_footprint_sources.push((fp.clone(), ty, drop_site));
                        out.drop_footprints.push(fp);
                    }
                }
                Err(diag) => {
                    out.drop_stack_bound = fcu::StackBoundKind::Unbounded;
                    if !checker.oracle.suppress_diagnostics() {
                        let span =
                            SourceSpan::new(body.header.body_span.start, body.header.body_span.end);
                        let missing = checker.pt.fcu.diags.emit(
                            unit,
                            file,
                            span,
                            Severity::Error,
                            Some(diag_code::MISSING_CLEANUP),
                            format!(
                                "missing or invalid Drop cleanup obligation for type term {}",
                                ty.0
                            ),
                        );
                        if out.first_error.is_none() {
                            out.first_error = Some(missing);
                        }
                    } else if out.first_error.is_none() {
                        out.first_error = Some(diag);
                    }
                }
            }
        }
    }

    out
}

fn extract_effect_op_ret_ty(fcu: &fcu::Fcu, mut sig: TermId) -> Option<TermId> {
    for _ in 0..6 {
        match fcu.pool.view(sig) {
            semantic_pool::TermData::Function { result, .. } => {
                let ret = match fcu.pool.view(result) {
                    semantic_pool::TermData::Computation { result: inner, .. } => inner,
                    _ => result,
                };
                return Some(ret);
            }
            semantic_pool::TermData::PureFunction(inner)
            | semantic_pool::TermData::UnsafeFunction(inner)
            | semantic_pool::TermData::ComptimeFunction(inner)
            | semantic_pool::TermData::AbiFunction { inner, .. }
            | semantic_pool::TermData::NormalFormFunction { inner, .. }
            | semantic_pool::TermData::TypeCore { body: inner, .. } => sig = inner,
            _ => return None,
        }
    }
    None
}

fn pattern_all_bindings_copy(checker: &AffineChecker<'_, '_>, pat: PatId) -> bool {
    if pat.is_none() || pat.index() >= checker.body.patterns.len() {
        return true;
    }
    match checker.body.pat_view(pat) {
        PatView::Binding { local, inner } => {
            let is_cp = checker
                .local_is_copy
                .get(local.index())
                .copied()
                .unwrap_or(false);
            is_cp && (inner.is_none() || pattern_all_bindings_copy(checker, inner))
        }
        PatView::Observe { inner, .. }
        | PatView::OptionalPresent(inner)
        | PatView::ErrorResult { inner, .. }
        | PatView::Remap { pattern: inner, .. }
        | PatView::Guard { pattern: inner, .. } => pattern_all_bindings_copy(checker, inner),
        PatView::Tuple(fs)
        | PatView::TypeTuple(fs)
        | PatView::Record { fields: fs, .. }
        | PatView::Variant { fields: fs, .. }
        | PatView::NominalType { fields: fs, .. }
        | PatView::NormalForm { arguments: fs, .. }
        | PatView::Or(fs) => fs.iter().all(|f| pattern_all_bindings_copy(checker, f)),
        PatView::AnonRecord(fs) => fs
            .iter()
            .all(|(_, f)| pattern_all_bindings_copy(checker, f)),
        PatView::Then { first, next, .. } => {
            pattern_all_bindings_copy(checker, first) && pattern_all_bindings_copy(checker, next)
        }
        _ => true,
    }
}

fn pattern_consumes_scrutinee(checker: &AffineChecker<'_, '_>, pat: PatId) -> bool {
    pattern_moves_value(checker, pat, false)
}

fn pattern_moves_value(checker: &AffineChecker<'_, '_>, pat: PatId, projected: bool) -> bool {
    let body = checker.body;
    if pat.is_none() || pat.index() >= body.patterns.len() {
        return false;
    }
    match body.pat_view(pat) {
        // A direct payload binding takes delivery of the selected case.
        // Only field projections leave the aggregate intact when all
        // extracted fields are Copy, including inside a result pattern.
        PatView::Binding { local, inner } => {
            !projected
                || !checker
                    .local_is_copy
                    .get(local.index())
                    .copied()
                    .unwrap_or(false)
                || pattern_moves_value(checker, inner, projected)
        }
        PatView::Observe { .. } => false,
        PatView::Variant { fields, .. }
        | PatView::Record { fields, .. }
        | PatView::Tuple(fields)
        | PatView::TypeTuple(fields)
        | PatView::NominalType { fields, .. }
        | PatView::NormalForm {
            arguments: fields, ..
        } => fields.iter().any(|f| pattern_moves_value(checker, f, true)),
        PatView::AnonRecord(fields) => fields
            .iter()
            .any(|(_, p)| pattern_moves_value(checker, p, true)),
        PatView::Or(fields) => fields
            .iter()
            .any(|f| pattern_moves_value(checker, f, projected)),
        PatView::OptionalPresent(inner)
        | PatView::ErrorResult { inner, .. }
        | PatView::Guard { pattern: inner, .. }
        | PatView::Remap { pattern: inner, .. } => pattern_moves_value(checker, inner, projected),
        PatView::Then { first, .. } => pattern_moves_value(checker, first, projected),
        _ => false,
    }
}

fn pattern_has_embedded_expr(body: BodyIrRef<'_>, pat: PatId) -> bool {
    if pat.is_none() || pat.index() >= body.patterns.len() {
        return false;
    }
    match body.pat_view(pat) {
        PatView::Guard { .. } | PatView::Then { .. } => true,
        PatView::Binding { inner, .. } | PatView::Observe { inner, .. } => {
            inner.is_some() && pattern_has_embedded_expr(body, inner)
        }
        PatView::OptionalPresent(inner)
        | PatView::ErrorResult { inner, .. }
        | PatView::Remap { pattern: inner, .. } => pattern_has_embedded_expr(body, inner),
        PatView::Variant { fields, .. }
        | PatView::Record { fields, .. }
        | PatView::Tuple(fields)
        | PatView::TypeTuple(fields)
        | PatView::NominalType { fields, .. }
        | PatView::NormalForm {
            arguments: fields, ..
        }
        | PatView::Or(fields) => fields.iter().any(|f| pattern_has_embedded_expr(body, f)),
        PatView::AnonRecord(fields) => fields
            .iter()
            .any(|(_, p)| pattern_has_embedded_expr(body, p)),
        _ => false,
    }
}

fn pattern_is_irrefutable(body: BodyIrRef<'_>, pat: PatId) -> bool {
    if pat.is_none() || pat.index() >= body.patterns.len() {
        return false;
    }
    match body.pat_view(pat) {
        PatView::Wild | PatView::Unit => true,
        PatView::Binding { inner, .. } | PatView::Observe { inner, .. } => {
            inner.is_none() || pattern_is_irrefutable(body, inner)
        }
        PatView::Tuple(fields) => fields.iter().all(|f| pattern_is_irrefutable(body, f)),
        _ => false,
    }
}

fn record_bound_subst(out: &mut SmallVec<[(u32, TermId); 8]>, index: u32, ty: TermId) {
    if ty == TermId::ANY_TYPE {
        return;
    }
    if !out.iter().any(|(i, _)| *i == index) {
        out.push((index, ty));
    }
}

fn collect_bound_subst_from_sig_and_body(
    pool: &semantic_pool::SemanticPool,
    mut sig_ty: TermId,
    body: BodyIrRef<'_>,
    out: &mut SmallVec<[(u32, TermId); 8]>,
) {
    loop {
        match pool.view(sig_ty) {
            semantic_pool::TermData::PureFunction(inner)
            | semantic_pool::TermData::UnsafeFunction(inner)
            | semantic_pool::TermData::ComptimeFunction(inner)
            | semantic_pool::TermData::NormalFormFunction { inner, .. }
            | semantic_pool::TermData::AbiFunction { inner, .. } => sig_ty = inner,
            _ => break,
        }
    }
    let semantic_pool::TermData::Function { params, result } = pool.view(sig_ty) else {
        return;
    };
    let param_count = (body.header.param_count as usize).min(body.locals.len());
    for (i, param) in params.iter().enumerate() {
        if i < param_count {
            collect_bound_subst_from_pair(pool, param.ty, body.locals[i].ty.core, 1, out, 0);
        }
    }
    if body.root.is_some() && body.root.index() < body.node_count() {
        collect_bound_subst_from_pair(pool, result, body.ty(body.root).core, 1, out, 0);
    }
}

fn collect_bound_subst_from_pair(
    pool: &semantic_pool::SemanticPool,
    sig_ty: TermId,
    body_ty: TermId,
    target_depth: u32,
    out: &mut SmallVec<[(u32, TermId); 8]>,
    depth: u32,
) {
    use semantic_pool::TermData;
    if depth > 16 || body_ty == TermId::ANY_TYPE {
        return;
    }
    if let TermData::Bound {
        depth: bd, index, ..
    } = pool.view(sig_ty)
    {
        if bd == target_depth && !matches!(pool.view(body_ty), TermData::Bound { .. }) {
            record_bound_subst(out, index, body_ty);
        }
        return;
    }
    match (pool.view(sig_ty), pool.view(body_ty)) {
        (TermData::Pointer(s), TermData::Pointer(b))
        | (TermData::Optional(s), TermData::Optional(b))
        | (TermData::Lift(s), TermData::Lift(b))
        | (TermData::PureFunction(s), TermData::PureFunction(b))
        | (TermData::UnsafeFunction(s), TermData::UnsafeFunction(b))
        | (TermData::ComptimeFunction(s), TermData::ComptimeFunction(b))
        | (TermData::AbiFunction { inner: s, .. }, TermData::AbiFunction { inner: b, .. }) => {
            collect_bound_subst_from_pair(pool, s, b, target_depth, out, depth + 1);
        }
        (TermData::Nominal { decl: sd, args: sa }, TermData::Nominal { decl: bd, args: ba })
            if sd == bd =>
        {
            for (&s, &b) in sa.iter().zip(ba.iter()) {
                collect_bound_subst_from_pair(pool, s, b, target_depth, out, depth + 1);
            }
        }
        (
            TermData::NormalForm {
                head: sh, args: sa, ..
            },
            TermData::NormalForm {
                head: bh, args: ba, ..
            },
        ) if sh == bh => {
            for (&s, &b) in sa.iter().zip(ba.iter()) {
                collect_bound_subst_from_pair(pool, s, b, target_depth, out, depth + 1);
            }
        }
        (TermData::Tuple(sa), TermData::Tuple(ba))
        | (TermData::ValTuple(sa), TermData::ValTuple(ba)) => {
            for (&s, &b) in sa.iter().zip(ba.iter()) {
                collect_bound_subst_from_pair(pool, s, b, target_depth, out, depth + 1);
            }
        }
        (TermData::Record(sf), TermData::Record(bf)) => {
            for (&(_, s), &(_, b)) in sf.iter().zip(bf.iter()) {
                collect_bound_subst_from_pair(pool, s, b, target_depth, out, depth + 1);
            }
        }
        (TermData::ValNominal { fields: sf, .. }, TermData::ValNominal { fields: bf, .. }) => {
            for (&s, &b) in sf.iter().zip(bf.iter()) {
                collect_bound_subst_from_pair(pool, s, b, target_depth, out, depth + 1);
            }
        }
        (TermData::ValListConcat { parts: sp, .. }, TermData::ValListConcat { parts: bp, .. }) => {
            for (&s, &b) in sp.iter().zip(bp.iter()) {
                collect_bound_subst_from_pair(pool, s, b, target_depth, out, depth + 1);
            }
        }
        (
            TermData::ErrorResult {
                errors: se,
                result: sr,
            },
            TermData::ErrorResult {
                errors: be,
                result: br,
            },
        ) => {
            collect_bound_subst_from_pair(pool, sr, br, target_depth, out, depth + 1);
            for (&s, &b) in se.iter().zip(be.iter()) {
                collect_bound_subst_from_pair(pool, s, b, target_depth, out, depth + 1);
            }
        }
        (
            TermData::DeferredErrorResult {
                errors: se,
                result: sr,
            },
            TermData::DeferredErrorResult {
                errors: be,
                result: br,
            },
        ) => {
            collect_bound_subst_from_pair(pool, sr, br, target_depth, out, depth + 1);
            collect_bound_subst_from_pair(pool, se, be, target_depth, out, depth + 1);
        }
        (
            TermData::DeferredErrorResult { result: sr, .. },
            TermData::ErrorResult { result: br, .. },
        ) => {
            collect_bound_subst_from_pair(pool, sr, br, target_depth, out, depth + 1);
        }
        (TermData::DeferredErrorResult { result: sr, .. }, _) => {
            collect_bound_subst_from_pair(pool, sr, body_ty, target_depth, out, depth + 1);
        }
        (TermData::Computation { result: sr, .. }, TermData::Computation { result: br, .. }) => {
            collect_bound_subst_from_pair(pool, sr, br, target_depth, out, depth + 1);
        }
        (TermData::Computation { result: sr, .. }, _) => {
            collect_bound_subst_from_pair(pool, sr, body_ty, target_depth, out, depth + 1);
        }
        (
            TermData::Function {
                params: sp,
                result: sr,
            },
            TermData::Function {
                params: bp,
                result: br,
            },
        ) => {
            for (s, b) in sp.iter().zip(bp.iter()) {
                collect_bound_subst_from_pair(pool, s.ty, b.ty, target_depth + 1, out, depth + 1);
            }
            collect_bound_subst_from_pair(pool, sr, br, target_depth + 1, out, depth + 1);
        }
        (
            TermData::Closure {
                environment: se,
                signature: ss,
            },
            TermData::Closure {
                environment: be,
                signature: bs,
            },
        ) => {
            for (&s, &b) in se.iter().zip(be.iter()) {
                collect_bound_subst_from_pair(pool, s, b, target_depth, out, depth + 1);
            }
            collect_bound_subst_from_pair(pool, ss, bs, target_depth, out, depth + 1);
        }
        (
            TermData::ContextualClosure {
                context: sc,
                signature: ss,
            },
            TermData::ContextualClosure {
                context: bc,
                signature: bs,
            },
        ) => {
            collect_bound_subst_from_pair(pool, sc, bc, target_depth, out, depth + 1);
            collect_bound_subst_from_pair(pool, ss, bs, target_depth, out, depth + 1);
        }
        _ => {}
    }
}

fn trait_implies_copy(fcu: &fcu::Fcu, trait_id: fcu::DeclId, depth: u32) -> bool {
    if depth > 12 {
        return false;
    }
    if fcu.protocols.copy_trait == Some(trait_id) {
        return true;
    }
    if let Some(meta) = fcu.decls.meta(trait_id) {
        if fcu.pool.sym_str(meta.name) == "Copy" {
            return true;
        }
    }
    if let Some(hdr) = fcu.decls.traits.get(trait_id.0) {
        let words = fcu.pool.extra_slice(hdr.super_capabilities);
        let mut i = 0;
        while i < words.len() {
            match words[i] {
                1 if i + 1 < words.len() => i += 2,
                2 if i + 3 < words.len() => {
                    let sup_trait = fcu::DeclId(words[i + 2]);
                    let arg_len = words[i + 3] as usize;
                    if trait_implies_copy(fcu, sup_trait, depth + 1) {
                        return true;
                    }
                    i += 4 + arg_len;
                }
                3 | 4 | 5 if i + 2 < words.len() => i += 3,
                _ => break,
            }
        }
    }
    false
}

fn is_linear_with_proven_rigids(
    fcu: &fcu::Fcu,
    ty: TermId,
    proven: &[TermId],
    _depth: u32,
) -> bool {
    fcu.requires_exact_use(ty, proven)
}

fn type_pred_implies_copy(pred: &str) -> bool {
    // Only builtin type predicates whose matching types are unconditionally `Copy` and
    // drop-free in `provider::default_is_copy_rec` / `default_needs_drop_rec`.
    // Excludes `is_primitive` (which includes affine `Continuation`) and `is_function`/`is_closure`.
    matches!(
        pred,
        "is_integer"
            | "is_int"
            | "is_signed_integer"
            | "is_signed_int"
            | "is_signed"
            | "is_unsigned_integer"
            | "is_unsigned_int"
            | "is_unsigned"
            | "is_float"
            | "is_bool"
            | "is_char"
            | "is_str"
            | "is_bitvec"
            | "is_void"
            | "is_unit"
            | "is_never"
            | "is_type"
            | "is_pointer"
            | "is_code_expr"
            | "is_code_pattern"
    )
}

pub(crate) fn is_copy_with_proven_rigids(
    pt: &mut PerThread<'_>,
    ty: TermId,
    provider: &dyn VerifyBodyProvider,
    proven: &[TermId],
    depth: u32,
) -> bool {
    if depth > 12 {
        return false;
    }
    if ty == TermId::CONTINUATION
        || matches!(
            pt.fcu.pool.view(ty),
            semantic_pool::TermData::Primitive(semantic_pool::Primitive::Continuation)
        )
    {
        return false;
    }
    if proven.contains(&ty) || provider.is_copy_type(pt, ty) {
        return true;
    }
    match pt.fcu.pool.view(ty) {
        semantic_pool::TermData::Rigid {
            sort: semantic_pool::Sort::ComptimeValue,
            ..
        }
        | semantic_pool::TermData::Bound {
            sort: semantic_pool::Sort::ComptimeValue,
            ..
        } => true,
        semantic_pool::TermData::Optional(inner) => {
            is_copy_with_proven_rigids(pt, inner, provider, proven, depth + 1)
        }
        semantic_pool::TermData::Tuple(elems) => elems
            .iter()
            .all(|&e| is_copy_with_proven_rigids(pt, e, provider, proven, depth + 1)),
        semantic_pool::TermData::Nominal { .. } => {
            !is_linear_with_proven_rigids(pt.fcu, ty, &[], depth + 1)
                && pt.fcu.protocols.copy_trait.is_some_and(|ct| {
                    pt.fcu
                        .find_matching_trait_impl(ct, ty, proven, &[])
                        .is_some()
                })
        }
        semantic_pool::TermData::NormalForm { args, .. } => {
            !args.is_empty()
                && args
                    .iter()
                    .all(|&a| is_copy_with_proven_rigids(pt, a, provider, proven, depth + 1))
        }
        _ => false,
    }
}

fn match_copy_impl_pattern(
    pool: &semantic_pool::SemanticPool,
    pat: TermId,
    target: TermId,
    subst: &mut SmallVec<[Option<TermId>; 4]>,
    depth: u32,
) -> bool {
    use semantic_pool::TermData;
    if depth > 16 {
        return false;
    }
    match pool.view(pat) {
        TermData::Bound {
            depth: 0, index, ..
        } => {
            let idx = index as usize;
            if subst.len() <= idx {
                subst.resize(idx + 1, None);
            }
            if let Some(prev) = subst[idx] {
                prev == target
            } else {
                subst[idx] = Some(target);
                true
            }
        }
        _ if pat == target => true,
        TermData::Nominal {
            decl: pd,
            args: pargs,
        } => {
            let TermData::Nominal {
                decl: td,
                args: targs,
            } = pool.view(target)
            else {
                return false;
            };
            pd == td
                && pargs.len() == targs.len()
                && pargs
                    .iter()
                    .zip(targs.iter())
                    .all(|(&p, &t)| match_copy_impl_pattern(pool, p, t, subst, depth + 1))
        }
        TermData::Pointer(p) => {
            matches!(pool.view(target), TermData::Pointer(t) if match_copy_impl_pattern(pool, p, t, subst, depth + 1))
        }
        TermData::Optional(p) => {
            matches!(pool.view(target), TermData::Optional(t) if match_copy_impl_pattern(pool, p, t, subst, depth + 1))
        }
        TermData::Lift(p) => {
            matches!(pool.view(target), TermData::Lift(t) if match_copy_impl_pattern(pool, p, t, subst, depth + 1))
        }
        TermData::Tuple(ps) => {
            matches!(pool.view(target), TermData::Tuple(ts) if ps.len() == ts.len() && ps.iter().zip(ts.iter()).all(|(&p, &t)| match_copy_impl_pattern(pool, p, t, subst, depth + 1)))
        }
        _ => false,
    }
}

fn subst_copy_impl_term(
    pool: &semantic_pool::SemanticPool,
    tid: semantic_pool::ThreadId,
    term: TermId,
    subst: &[Option<TermId>],
) -> TermId {
    match pool.view(term) {
        semantic_pool::TermData::Bound {
            depth: 0, index, ..
        } => subst.get(index as usize).and_then(|&o| o).unwrap_or(term),
        _ => {
            let args: SmallVec<[TermId; 4]> = subst
                .iter()
                .map(|o| o.unwrap_or(TermId::ANY_TYPE))
                .collect();
            if args.is_empty() {
                term
            } else {
                semantic_pool::subst_term(pool, tid, term, 0, &args)
            }
        }
    }
}

fn is_copy_with_proven_bounds(
    pt: &mut PerThread<'_>,
    ty: TermId,
    provider: &dyn VerifyBodyProvider,
    proven_copy: &[TermId],
    proven_bounds: &[(TermId, fcu::DeclId)],
    depth: u32,
) -> bool {
    if depth > 8 || proven_bounds.is_empty() {
        return false;
    }
    match pt.fcu.pool.view(ty) {
        semantic_pool::TermData::Optional(inner) => {
            is_copy_with_proven_rigids(pt, inner, provider, proven_copy, depth + 1)
                || is_copy_with_proven_bounds(
                    pt,
                    inner,
                    provider,
                    proven_copy,
                    proven_bounds,
                    depth + 1,
                )
        }
        semantic_pool::TermData::Tuple(elems) => elems.iter().all(|&e| {
            is_copy_with_proven_rigids(pt, e, provider, proven_copy, depth + 1)
                || is_copy_with_proven_bounds(
                    pt,
                    e,
                    provider,
                    proven_copy,
                    proven_bounds,
                    depth + 1,
                )
        }),
        semantic_pool::TermData::Nominal { decl, .. } => {
            if is_linear_with_proven_rigids(pt.fcu, ty, &[], depth + 1) {
                return false;
            }
            let Some(copy_trait) = pt.fcu.protocols.copy_trait else {
                return false;
            };
            let head = fcu::TypeHeadKey::nominal(decl);
            let mut candidates: SmallVec<[fcu::DeclId; 8]> = SmallVec::new();
            for d in pt.fcu.impl_index.lookup_bucket_small(copy_trait, head) {
                candidates.push(d);
            }
            for d in pt.fcu.impl_index.lookup_blankets_small(copy_trait) {
                if !candidates.contains(&d) {
                    candidates.push(d);
                }
            }
            for impl_decl in candidates {
                if pt.fcu.decls.is_negative_impl(impl_decl) {
                    continue;
                }
                let Some(hdr) = pt.fcu.decls.impls.get(impl_decl.0) else {
                    continue;
                };
                if hdr.named_impl.is_some() || hdr.phase == fcu::ImplPhase::Comptime {
                    continue;
                }
                let mut subst: SmallVec<[Option<TermId>; 4]> = SmallVec::new();
                if !match_copy_impl_pattern(&pt.fcu.pool, hdr.subject, ty, &mut subst, 0) {
                    continue;
                }
                let words = pt.fcu.pool.extra_slice(hdr.clauses);
                let mut ok = true;
                let mut wi = 0usize;
                while wi < words.len() {
                    match words[wi] {
                        1 if wi + 1 < words.len() => {
                            ok = false;
                            break;
                        }
                        2 if wi + 3 < words.len() => {
                            let b_subj = subst_copy_impl_term(
                                &pt.fcu.pool,
                                pt.tid,
                                TermId(words[wi + 1]),
                                &subst,
                            );
                            let b_trait = fcu::DeclId(words[wi + 2]);
                            let n = words[wi + 3] as usize;
                            if wi + 4 + n > words.len() || n > 0 {
                                ok = false;
                                break;
                            }
                            let satisfied = proven_bounds.contains(&(b_subj, b_trait))
                                || pt
                                    .fcu
                                    .find_matching_trait_impl(b_trait, b_subj, proven_copy, &[])
                                    .is_some();
                            if !satisfied {
                                ok = false;
                                break;
                            }
                            wi += 4 + n;
                        }
                        3 if wi + 2 < words.len() => {
                            let l = subst_copy_impl_term(
                                &pt.fcu.pool,
                                pt.tid,
                                TermId(words[wi + 1]),
                                &subst,
                            );
                            let r = subst_copy_impl_term(
                                &pt.fcu.pool,
                                pt.tid,
                                TermId(words[wi + 2]),
                                &subst,
                            );
                            if l != r {
                                ok = false;
                                break;
                            }
                            wi += 3;
                        }
                        _ => {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok {
                    return true;
                }
            }
            false
        }
        _ => false,
    }
}

fn collect_copy_rigids_from_precondition(
    pt: &mut PerThread<'_>,
    body: BodyIrRef<'_>,
    expr: ExprId,
    provider: &dyn VerifyBodyProvider,
    out: &mut SmallVec<[TermId; 4]>,
) {
    for r in collect_copy_rigids_from_precondition_inner(pt, body, expr, provider, 0) {
        if !out.contains(&r) {
            out.push(r);
        }
    }
}

fn collect_copy_rigids_from_precondition_inner(
    pt: &mut PerThread<'_>,
    body: BodyIrRef<'_>,
    expr: ExprId,
    provider: &dyn VerifyBodyProvider,
    depth: u32,
) -> SmallVec<[TermId; 4]> {
    if depth > 64 || expr.is_none() || expr.index() >= body.node_count() {
        return SmallVec::new();
    }
    match body.expr_view(expr) {
        // Conjunction: `l and r` proves every rigid proven by `l` OR proven by `r` (union).
        ExprView::And(l, r) => {
            let mut res =
                collect_copy_rigids_from_precondition_inner(pt, body, l, provider, depth + 1);
            for t in collect_copy_rigids_from_precondition_inner(pt, body, r, provider, depth + 1) {
                if !res.contains(&t) {
                    res.push(t);
                }
            }
            res
        }
        // Disjunction: `l or r` proves a rigid `R` ONLY when BOTH branches prove `R` (intersection).
        ExprView::Or(l, r) => {
            let left =
                collect_copy_rigids_from_precondition_inner(pt, body, l, provider, depth + 1);
            if left.is_empty() {
                return left;
            }
            let right =
                collect_copy_rigids_from_precondition_inner(pt, body, r, provider, depth + 1);
            left.into_iter().filter(|t| right.contains(t)).collect()
        }
        ExprView::Block { statements, result } if statements.is_empty() => {
            collect_copy_rigids_from_precondition_inner(pt, body, result, provider, depth + 1)
        }
        ExprView::TypeEqual(l, r)
        | ExprView::ScalarEq(l, r)
        | ExprView::TemplateEq(l, r)
        | ExprView::IntBinary {
            op: body_ir::IntegerOp::Equal,
            left: l,
            right: r,
        } => {
            if l.is_none()
                || l.index() >= body.node_count()
                || r.is_none()
                || r.index() >= body.node_count()
            {
                return SmallVec::new();
            }
            let (lt, rt) = match (body.expr_view(l), body.expr_view(r)) {
                (ExprView::TypeValue(a), ExprView::TypeValue(b)) => (a.core, b.core),
                _ => return SmallVec::new(),
            };
            let (rigid, concrete) =
                if matches!(pt.fcu.pool.view(lt), semantic_pool::TermData::Rigid { .. }) {
                    (lt, rt)
                } else if matches!(pt.fcu.pool.view(rt), semantic_pool::TermData::Rigid { .. }) {
                    (rt, lt)
                } else {
                    return SmallVec::new();
                };
            if provider.is_copy_type(pt, concrete) {
                let mut res = SmallVec::new();
                res.push(rigid);
                res
            } else {
                SmallVec::new()
            }
        }
        _ => SmallVec::new(),
    }
}

fn type_is_callable(fcu: &fcu::Fcu, ty: TermId) -> bool {
    matches!(
        fcu.pool.view(fcu.pool.callback_base(ty)),
        semantic_pool::TermData::ContextualClosure { .. }
            | semantic_pool::TermData::Closure { .. }
            | semantic_pool::TermData::Function { .. }
            | semantic_pool::TermData::PureFunction(_)
            | semantic_pool::TermData::UnsafeFunction(_)
            | semantic_pool::TermData::AbiFunction { .. }
    )
}

fn type_may_contain_closure(fcu: &fcu::Fcu, ty: TermId, depth: u8) -> bool {
    if depth > 4 {
        return false;
    }
    match fcu.pool.view(fcu.pool.callback_base(ty)) {
        semantic_pool::TermData::ContextualClosure { .. }
        | semantic_pool::TermData::Closure { .. }
        | semantic_pool::TermData::ClosureContextValue { .. } => true,
        semantic_pool::TermData::Optional(inner) => type_may_contain_closure(fcu, inner, depth + 1),
        semantic_pool::TermData::ErrorResult { result, errors } => {
            type_may_contain_closure(fcu, result, depth + 1)
                || errors
                    .iter()
                    .any(|&e| type_may_contain_closure(fcu, e, depth + 1))
        }
        semantic_pool::TermData::Tuple(items) => items
            .iter()
            .any(|&t| type_may_contain_closure(fcu, t, depth + 1)),
        semantic_pool::TermData::Record(fields) => fields
            .iter()
            .any(|&(_, t)| type_may_contain_closure(fcu, t, depth + 1)),
        semantic_pool::TermData::Nominal { decl, args } => {
            if args
                .iter()
                .any(|&a| type_may_contain_closure(fcu, a, depth + 1))
            {
                return true;
            }
            if let Some(nh) = fcu.decls.nominals.get(decl.0) {
                let fw = fcu.pool.extra_slice(nh.fields);
                for i in 0..(fw.len() / 2) {
                    let ft = TermId(fw[i * 2 + 1]);
                    if type_may_contain_closure(fcu, ft, depth + 1) {
                        return true;
                    }
                }
            }
            false
        }
        _ => false,
    }
}

#[cfg(test)]
mod flow_state_tests {
    use super::*;

    #[test]
    fn branches_isolate_moves_and_borrows_on_both_sides_of_a_page_boundary() {
        let boundary = LOCALS_PER_PAGE;
        let mut entry = FlowState::new(boundary * 2 + 1);
        let owner = boundary - 1;
        let borrowed = boundary;
        entry.locals[owner].initialize(ExprId(1));
        entry.locals[owner]
            .extra_mut()
            .pending_moves
            .push(ExprId(2));
        entry.locals[borrowed].shared_borrows = 1;
        let mut left = entry.clone();
        let mut right = entry.clone();
        left.locals[owner].state = InitState::Moved {
            move_expr: ExprId(3),
        };
        left.locals[owner].clear_pending_moves();
        right.locals.get_mut(borrowed).unwrap().shared_borrows = 0;

        assert_eq!(entry.locals[owner].state, InitState::Live);
        assert_eq!(right.locals[owner].pending_moves_slice(), &[ExprId(2)]);
        assert!(left.locals[owner].pending_moves_slice().is_empty());
        assert!(left.locals[borrowed].is_borrowed());
        assert!(!right.locals[borrowed].is_borrowed());
        assert!(entry.locals[borrowed].is_borrowed());

        // An untouched tail page stays shared until the first actual write.
        let tail = boundary * 2;
        assert!(left.locals.get_mut(tail + 1).is_none());
        assert!(std::ptr::eq(&left.locals[tail], &right.locals[tail]));
        right.locals[tail].initialize(ExprId(4));
        assert_eq!(left.locals[tail].state, InitState::Uninitialized);
        assert_eq!(right.locals.iter().count(), tail + 1);
        assert_eq!(right.locals.iter().last().unwrap().state, InitState::Live);
        assert!(LocalTracks::new(0).get(0).is_none());
    }
}
