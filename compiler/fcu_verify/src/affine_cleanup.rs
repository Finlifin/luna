//! Sub-Verifier 1 — Affine `Once`, Move/Borrow Checking & `CleanupPlan` (`04-downstream-no-package.md` §2.3).
//!
//! Tracks local initialization, moves, partial field moves, read/mut borrows, `Copy` vs affine
//! `Once` types, control-flow join states (`If`, `Match`, `Loop`, `Break`, `Continue`, `Return`,
//! error & algebraic effect exits), dynamic drop flags, and compact `CleanupSite` + `DropGlue(TermId)`
//! emission directly into `FnVerificationSummary::cleanup_sites`.

use body_ir::{BodyIrRef, ErrorConversion, ExprId, ExprView, LocalFlags, LocalIdx, PatId, PatView};
use fcu::{
    AnalUnit, DiagId, FileId, MemoryEffect, PerThread, PurityTier, Severity, SourceSpan, TermId,
    VerifyFlags,
};
use smallvec::SmallVec;

use crate::codec::{
    AffineParamDisposition, CleanupAction, CleanupSite, FootprintEntry, ParamContractEntry,
    PointerParamAttrs, diag_code, join_memory_effect, join_purity_tier,
};
use crate::provider::{CalleeOracle, VerifyBodyProvider, type_is_pointer};

/// Output produced by Sub-Verifier 1 (`affine_cleanup`).
#[derive(Clone, Debug)]
pub struct AffineCleanupOutput {
    pub cleanup_sites: Vec<CleanupSite>,
    pub drop_glue_roots: Vec<TermId>,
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
    pub drop_clears_no_free: bool,
    pub drop_clears_no_sync: bool,
    pub drop_clears_no_trap: bool,
    pub drop_clears_terminates: bool,
    pub drop_may_abort_oom: bool,
    pub drop_has_text_provenance: bool,
    pub drop_footprints: Vec<FootprintEntry>,
    /// Diagnostic provenance for implicit `DropGlue` footprints: `(entry, dropped_ty, local_drop_site)`.
    pub drop_footprint_sources: Vec<(FootprintEntry, TermId, Option<(LocalIdx, ExprId)>)>,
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
            cleanup_sites: Vec::new(),
            drop_glue_roots: Vec::new(),
            drop_stack_bound: fcu::StackBoundKind::ExactBounded,
            drop_max_stack_bytes: 0,
            param_contracts: Vec::new(),
            drop_memory_effect: MemoryEffect::None,
            drop_purity_tier: PurityTier::P5,
            drop_clears_no_free: false,
            drop_clears_no_sync: false,
            drop_clears_no_trap: false,
            drop_clears_terminates: false,
            drop_may_abort_oom: false,
            drop_has_text_provenance: false,
            drop_footprints: Vec::new(),
            drop_footprint_sources: Vec::new(),
            impure_drop_site: None,
            has_drop_across_unwind_point: false,
            has_implicit_drop: false,
            first_error: None,
        }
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
        first_move: ExprId,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BorrowTarget {
    owner: LocalIdx,
    is_mut: bool,
    field: Option<u32>,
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
    borrowed_fields: SmallVec<[u32; 4]>,
    last_borrow_expr: ExprId,
    /// Active borrow held BY this local (when this local is a pointer referencing another local).
    holds_borrow: Option<BorrowTarget>,
    /// True if this local holds a one-shot (`FnOnce`-like) closure that consumes an affine capture.
    is_oneshot_closure: bool,
    /// True if this local holds a closure that captures a `Linear` value (must be called once).
    is_linear_closure: bool,
    /// Saturated count of invocations on this local when called as a callable parameter (`>= 2` => multi-call).
    callable_invocations: u8,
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
            borrowed_fields: SmallVec::new(),
            last_borrow_expr: ExprId::NONE,
            holds_borrow: None,
            is_oneshot_closure: false,
            is_linear_closure: false,
            callable_invocations: 0,
        }
    }
}

impl LocalTrack {
    #[inline]
    fn is_borrowed(&self) -> bool {
        self.shared_borrows > 0 || self.mut_borrows > 0
    }

    #[inline]
    fn is_field_borrowed(&self, field: u32) -> bool {
        self.whole_borrows > 0 || self.borrowed_fields.contains(&field)
    }
}

#[derive(Clone, Debug)]
struct ScopeFrame {
    locals: SmallVec<[LocalIdx; 8]>,
}

#[derive(Clone, Debug)]
struct FlowState {
    locals: Vec<LocalTrack>,
    scopes: Vec<ScopeFrame>,
    diverged: bool,
}

impl FlowState {
    fn new(local_count: usize) -> Self {
        Self {
            locals: vec![LocalTrack::default(); local_count],
            scopes: vec![ScopeFrame {
                locals: SmallVec::new(),
            }],
            diverged: false,
        }
    }

    fn push_scope(&mut self) {
        self.scopes.push(ScopeFrame {
            locals: SmallVec::new(),
        });
    }

    fn declare_in_scope(&mut self, local: LocalIdx) {
        if let Some(top) = self.scopes.last_mut() {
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
                Some(f) => track.borrowed_fields.push(f),
                None => track.whole_borrows = track.whole_borrows.saturating_add(1),
            }
            track.last_borrow_expr = borrow_expr;
        }
    }

    fn release_borrow_target(&mut self, target: BorrowTarget) {
        if let Some(owner_track) = self.locals.get_mut(target.owner.index()) {
            if target.is_mut {
                owner_track.mut_borrows = owner_track.mut_borrows.saturating_sub(1);
            } else {
                owner_track.shared_borrows = owner_track.shared_borrows.saturating_sub(1);
            }
            match target.field {
                Some(f) => {
                    if let Some(pos) = owner_track.borrowed_fields.iter().position(|&x| x == f) {
                        owner_track.borrowed_fields.swap_remove(pos);
                    }
                }
                None => owner_track.whole_borrows = owner_track.whole_borrows.saturating_sub(1),
            }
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
    }
}

#[derive(Clone, Debug)]
struct LoopFrame {
    label: LocalIdx,
    /// Snapshot of local states at loop entry (used to detect outer-local moves across iterations).
    entry_locals: Vec<LocalTrack>,
    /// Depth of `scopes` at loop entry.
    entry_scope_depth: usize,
    /// States observed on `Break(label)`.
    break_states: Vec<FlowState>,
    /// States observed on `Continue(label)`.
    continue_states: Vec<FlowState>,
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
    loop_stack: Vec<LoopFrame>,
    active_handler_continuations: Vec<LocalIdx>,
    /// Minimum scope depth for `return` cleanup inside direct/async effect handler arms.
    /// Outer enclosing scopes are unwound and dropped by the `EffectHandle` site after
    /// the handled computation unwinds, so handler-arm `return` must only drop arm-local scopes.
    effect_handler_min_scope_depth: Vec<usize>,
    last_expr_is_oneshot_closure: bool,
    last_expr_is_linear_closure: bool,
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

    fn emit_move_error(
        &mut self,
        expr: ExprId,
        secondary_expr: ExprId,
        code: u32,
        message: impl Into<String>,
        secondary_label: impl Into<String>,
    ) -> DiagId {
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
                InitState::PartialMoved { moved_fields, .. } => {
                    if let Some(fi) = field {
                        if moved_fields.contains(&fi) {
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
        self.cleanup_sites.push(CleanupSite {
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
            self.record_drop_root(ty);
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
                        !self
                            .pt
                            .fcu
                            .impl_index
                            .lookup_bucket(dt, fcu::TypeHeadKey::nominal(decl))
                            .is_empty()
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
                let mut elems: SmallVec<[TermId; 8]> = SmallVec::new();
                if args.len() == 1 {
                    match self.pt.fcu.pool.view(args[0]) {
                        semantic_pool::TermData::ValNominal {
                            variant: None,
                            fields,
                            ..
                        } => elems.extend(fields.into_iter()),
                        semantic_pool::TermData::ValTuple(ts)
                        | semantic_pool::TermData::ValListConcat { parts: ts, .. } => {
                            elems.extend(ts.into_iter())
                        }
                        _ => elems.push(args[0]),
                    }
                } else {
                    elems.extend(args.into_iter());
                }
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

    /// Emit per-field `DropPartialField` cleanup sites for every remaining initialized field of a
    /// partially moved struct/tuple in reverse declaration order (`docs/resource-management/moves-and-initialization.md`).
    fn emit_partial_field_drops(
        &mut self,
        exit_expr: ExprId,
        local: LocalIdx,
        ty: TermId,
        moved_fields: &[u32],
    ) {
        let (agg_fields, _) = self.extract_aggregate_field_tys(ty);
        if agg_fields.is_empty() {
            self.emit_cleanup_site(exit_expr, CleanupAction::DropPartialField, local, ty);
            return;
        }
        for (fi_usize, (_, ft)) in agg_fields.into_iter().enumerate().rev() {
            let fi = fi_usize as u32;
            if moved_fields.contains(&fi) {
                continue;
            }
            if !is_copy_with_proven_rigids(self.pt, ft, self.provider, &self.proven_copy_rigids, 0)
                && self.provider.needs_drop_type(self.pt, ft)
            {
                self.emit_cleanup_site_field(
                    exit_expr,
                    CleanupAction::DropPartialField,
                    Some(fi),
                    local,
                    ft,
                );
            }
        }
    }

    fn record_param_use(&mut self, local: LocalIdx, disp: AffineParamDisposition) {
        let idx = local.index();
        if idx < self.param_dispositions.len() {
            self.param_dispositions[idx] = self.param_dispositions[idx].join(disp);
        }
    }

    fn check_expr(&mut self, state: &mut FlowState, expr: ExprId) -> Option<BorrowTarget> {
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
            ExprView::Local(local) => self.use_local_value(state, local, expr),

            // ── Block & CallPrep (lexical scope + reverse-order exit cleanup)
            ExprView::Block { statements, result } | ExprView::CallPrep { statements, result } => {
                state.push_scope();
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
                        if is_linear_with_proven_rigids(
                            self.pt.fcu,
                            stmt_ty,
                            &self.proven_linear_rigids,
                            0,
                        ) {
                            self.emit_error(
                                stmt,
                                diag_code::LINEAR_NOT_CONSUMED,
                                "linear value discarded by statement; linear values must be consumed exactly once",
                            );
                        }
                    }
                }
                let res_borrow = if !state.diverged && result.is_some() {
                    self.check_expr(state, result)
                } else {
                    None
                };
                self.exit_top_scope(state, expr);
                res_borrow
            }

            // ── Let binding ─────────────────────────────────────────────────
            ExprView::Let { binding, value } => {
                self.last_expr_is_oneshot_closure = false;
                self.last_expr_is_linear_closure = false;
                let borrow = self.check_expr(state, value);
                let is_oneshot = std::mem::take(&mut self.last_expr_is_oneshot_closure)
                    || matches!(
                        self.body.expr_view(value),
                        ExprView::Local(src)
                            if state
                                .locals
                                .get(src.index())
                                .is_some_and(|t| t.is_oneshot_closure)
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
                if state.diverged {
                    return None;
                }
                state.declare_in_scope(binding);
                if let Some(track) = state.locals.get_mut(binding.index()) {
                    track.state = InitState::Live;
                    track.init_expr = Some(expr);
                    track.holds_borrow = borrow;
                    track.is_oneshot_closure = is_oneshot;
                    track.is_linear_closure = is_lin_closure;
                }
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
                                        !self
                                            .pt
                                            .fcu
                                            .impl_index
                                            .lookup_bucket(dt, fcu::TypeHeadKey::nominal(decl))
                                            .is_empty()
                                    });
                                (pat_sub_count < total_fields || has_wild, custom_drop)
                            }
                            _ => (false, false),
                        };
                        if is_partial_rest {
                            if has_custom_drop {
                                self.check_local_readable(state, src_local, None, value);
                                kept_drop_parent_live = true;
                            } else {
                                immediate_drop_local = Some((src_local, src_ty));
                            }
                        }
                    } else if src_idx < self.local_needs_drop.len()
                        && self.local_needs_drop[src_idx]
                        && let Some((pat_sub_count, has_wild)) = pat_sub_info
                    {
                        // Partial destructuring of a local aggregate (tuple / non-Drop struct /
                        // anonymous record) with at least one wildcard `_` or omitted field:
                        // move only the fields bound to non-wildcard subpatterns so unmoved
                        // droppable fields remain owned by `src_local` (`InitState::PartialMoved`)
                        // and are dropped in reverse declaration order at scope exit.
                        let src_ty = self.body.locals[src_idx].ty.core;
                        let (agg_fields, has_custom_drop) =
                            self.extract_aggregate_field_tys(src_ty);
                        if !has_custom_drop
                            && !agg_fields.is_empty()
                            && (has_wild || pat_sub_count < agg_fields.len())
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
                            if moved_any_field {
                                kept_drop_parent_live = true;
                            }
                        }
                    }
                }
                if !kept_drop_parent_live {
                    self.check_expr(state, value);
                }
                if state.diverged {
                    return None;
                }
                let mut otherwise_state = state.clone();
                let vty = self.body.ty(value).core;
                if matches!(self.body.pat_view(pattern), PatView::Wild) {
                    if is_linear_with_proven_rigids(self.pt.fcu, vty, &self.proven_linear_rigids, 0)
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
                }
                self.bind_pattern(state, pattern, expr);
                if let Some((drop_loc, drop_ty)) = immediate_drop_local {
                    self.emit_cleanup_site(expr, CleanupAction::ScopeExitDrop, drop_loc, drop_ty);
                }
                if guard.is_some() {
                    self.check_expr(state, guard);
                }
                if otherwise.is_some() {
                    self.check_expr(&mut otherwise_state, otherwise);
                    // Only join if `otherwise` does not diverge (usually it returns/breaks).
                    if !otherwise_state.diverged {
                        self.join_flow_states(state, &otherwise_state, expr);
                    }
                }
                None
            }

            // ── Assignment to local (drops old live value, reinitializes!) ──
            ExprView::AssignLocal { root, value } => {
                let new_borrow = self.check_expr(state, value);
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
                    let is_lin = self
                        .local_is_linear
                        .get(root.index())
                        .copied()
                        .unwrap_or(false)
                        || track.is_linear_closure;
                    if is_lin {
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
                                self.emit_cleanup_site(
                                    expr,
                                    CleanupAction::DropConditional,
                                    root,
                                    root_ty,
                                );
                            }
                            InitState::PartialMoved { moved_fields, .. } => {
                                let moved_copy = moved_fields.clone();
                                self.check_partial_move_user_drop(root, root_ty, &moved_copy, expr);
                                self.emit_partial_field_drops(expr, root, root_ty, &moved_copy);
                            }
                            InitState::Uninitialized | InitState::Moved { .. } => {}
                        }
                    }
                }

                if let Some(track) = state.locals.get_mut(root.index()) {
                    track.state = InitState::Live;
                    track.init_expr = Some(expr);
                    track.holds_borrow = new_borrow;
                    if track.drop_flag_emitted && needs_drop {
                        self.emit_cleanup_site(expr, CleanupAction::SetDropFlag, root, root_ty);
                    }
                }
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
                let field_was_live = state.locals.get(root.index()).is_some_and(|track| {
                    match (first_field, &track.state) {
                        (Some(_), InitState::Live) => true,
                        (Some(fidx), InitState::PartialMoved { moved_fields, .. }) => {
                            !moved_fields.contains(&fidx)
                        }
                        _ => false,
                    }
                });
                if field_was_live && place.field_count() == 1 {
                    let field_ty = self.body.ty(value).core;
                    if is_linear_with_proven_rigids(
                        self.pt.fcu,
                        field_ty,
                        &self.proven_linear_rigids,
                        0,
                    ) {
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
                        self.emit_cleanup_site_field(
                            expr,
                            CleanupAction::DropPartialField,
                            Some(fidx),
                            root,
                            field_ty,
                        );
                    }
                }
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
                    if let (Some(fidx), InitState::PartialMoved { moved_fields, .. }) =
                        (first_field, &mut track.state)
                    {
                        moved_fields.retain(|m| *m != fidx);
                        if moved_fields.is_empty() {
                            track.state = InitState::Live;
                        }
                    }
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

                let then_borrow = self.check_expr(&mut then_state, then_branch);
                let else_borrow = if else_branch.is_some() {
                    self.check_expr(&mut else_state, else_branch)
                } else {
                    None
                };

                match (then_state.diverged, else_state.diverged) {
                    (true, true) => {
                        state.diverged = true;
                        None
                    }
                    (true, false) => {
                        *state = else_state;
                        else_borrow
                    }
                    (false, true) => {
                        *state = then_state;
                        then_borrow
                    }
                    (false, false) => {
                        *state = then_state;
                        self.join_flow_states(state, &else_state, expr);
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
                let direct_affine_local = match self.body.expr_view(value) {
                    ExprView::Local(l)
                        if !self.local_is_copy.get(l.index()).copied().unwrap_or(true) =>
                    {
                        self.check_local_readable(state, l, None, value);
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
                let arms: Vec<_> = ExprView::match_arms(arms_raw).collect();
                if arms.is_empty() {
                    return None;
                }
                let base_state = state.clone();
                let mut joined: Option<FlowState> = None;
                let mut joined_borrow: Option<BorrowTarget> = None;

                for arm in arms {
                    let mut arm_state = base_state.clone();
                    arm_state.push_scope();
                    if let Some(scrut_local) = direct_affine_local {
                        if pattern_consumes_scrutinee(self.body, arm.pattern) {
                            self.use_local_value(&mut arm_state, scrut_local, value);
                        }
                    } else if value.is_some() && value.index() < self.body.node_count() {
                        let scrut_ty = self.body.ty(value).core;
                        if is_linear_with_proven_rigids(
                            self.pt.fcu,
                            scrut_ty,
                            &self.proven_linear_rigids,
                            0,
                        ) && self.pattern_drops_linear_payload(arm.pattern, scrut_ty)
                        {
                            self.emit_error(
                                expr,
                                diag_code::LINEAR_NOT_CONSUMED,
                                "`Linear` temporary matched by wildcard pattern without consuming its linear payload",
                            );
                        }
                    }
                    self.bind_pattern(&mut arm_state, arm.pattern, expr);
                    if arm.guard.is_some() {
                        self.check_expr(&mut arm_state, arm.guard);
                    }
                    let arm_borrow = self.check_expr(&mut arm_state, arm.body);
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
                    }
                }

                if let Some(final_state) = joined {
                    *state = final_state;
                } else {
                    state.diverged = true;
                }
                joined_borrow
            }

            // ── Loop + Break + Continue (Loop Move Rule E7406) ──────────────
            ExprView::Loop { identity, body } => {
                let entry_locals = state.locals.clone();
                let entry_scope_depth = state.scopes.len();
                self.loop_stack.push(LoopFrame {
                    label: identity,
                    entry_locals: entry_locals.clone(),
                    entry_scope_depth,
                    break_states: Vec::new(),
                    continue_states: Vec::new(),
                });

                let mut loop_state = state.clone();
                loop_state.push_scope();
                self.check_expr(&mut loop_state, body);
                self.exit_top_scope(&mut loop_state, body);

                let frame = self.loop_stack.pop().expect("balanced loop_stack");

                // Check back-edge: normal fallthrough AND every `Continue(identity)`.
                if !loop_state.diverged {
                    self.verify_loop_back_edge(&frame.entry_locals, &loop_state.locals, expr);
                }
                for cont in &frame.continue_states {
                    self.verify_loop_back_edge(&frame.entry_locals, &cont.locals, expr);
                }

                // Post-loop state is the join of all `Break(identity)` paths.
                if frame.break_states.is_empty() {
                    state.diverged = true;
                } else {
                    let mut iter = frame.break_states.into_iter();
                    let mut acc = iter.next().expect("non-empty break_states");
                    for other in iter {
                        self.join_flow_states(&mut acc, &other, expr);
                    }
                    *state = acc;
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
                    while exit_state.scopes.len() > depth {
                        self.exit_top_scope(&mut exit_state, expr);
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
                    while cont_state.scopes.len() > depth {
                        self.exit_top_scope(&mut cont_state, expr);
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
                    if is_linear_with_proven_rigids(
                        self.pt.fcu,
                        inner_ty,
                        &self.proven_linear_rigids,
                        0,
                    ) {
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

            ExprView::UnsafeScope(inner) => self.check_expr(state, inner),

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
                            InitState::PartialMoved { moved_fields, .. } => {
                                if let Some(f) = field_opt {
                                    if moved_fields.contains(&f) {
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
                    Some(BorrowTarget {
                        owner: local,
                        is_mut,
                        field: field_opt,
                    })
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
                    self.record_param_use(bt.owner, AffineParamDisposition::BorrowRead);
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
                let leaf_is_copy = is_copy_with_proven_rigids(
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
                        return None;
                    }
                    if steps.len() == 1 {
                        if let Some(fidx) = first_field {
                            self.use_local_field(state, local, fidx, false, expr);
                            return None;
                        }
                    } else if let Some(fidx) = first_field {
                        // Multi-level non-Copy field move: check if intermediate aggregate has
                        // explicit `Drop` or other droppable/linear sibling fields that cannot be
                        // tracked by a single top-level `PartialMoved` index.
                        let local_ty = self
                            .body
                            .locals
                            .get(local.index())
                            .map_or(TermId::VOID, |m| m.ty.core);
                        let (top_fields, top_has_drop) = self.extract_aggregate_field_tys(local_ty);
                        let inter_ty = top_fields
                            .get(fidx as usize)
                            .map_or(TermId::VOID, |&(_, ft)| ft);
                        let (inter_fields, inter_has_drop) =
                            self.extract_aggregate_field_tys(inter_ty);
                        let second_field = steps.get(1).copied().flatten();
                        let sibling_needs_cleanup =
                            inter_fields.iter().enumerate().any(|(i, &(_, ft))| {
                                second_field != Some(i as u32)
                                    && (self.provider.needs_drop_type(self.pt, ft)
                                        || is_linear_with_proven_rigids(
                                            self.pt.fcu,
                                            ft,
                                            &self.proven_linear_rigids,
                                            0,
                                        ))
                            });
                        if top_has_drop || inter_has_drop || sibling_needs_cleanup {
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
                        return None;
                    }
                    self.use_local_value(state, local, expr);
                    return None;
                }

                // Temporary rvalue projection (`make(7, log.ref).id`, `make_tok().id`, Issue 0045):
                // evaluate `root_expr` once, enforce `Linear` consumption (`E7409`), and record
                // implicit `Drop` root(s) for the discarded temporary or unmoved sibling fields.
                if let Some(bt) = self.check_expr(state, root_expr) {
                    state.release_borrow_target(bt);
                }
                if root_expr.is_some() && root_expr.index() < self.body.node_count() {
                    let root_ty = self.body.ty(root_expr).core;
                    if !type_is_pointer(self.pt.fcu, root_ty) {
                        if leaf_is_copy {
                            if is_linear_with_proven_rigids(
                                self.pt.fcu,
                                root_ty,
                                &self.proven_linear_rigids,
                                0,
                            ) {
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
                            let first_field = steps.first().copied().flatten();
                            let unmoved_linear = match first_field {
                                Some(fidx) if steps.len() == 1 => {
                                    self.has_unmoved_linear_field(root_ty, &[fidx])
                                }
                                _ => is_linear_with_proven_rigids(
                                    self.pt.fcu,
                                    root_ty,
                                    &self.proven_linear_rigids,
                                    0,
                                ),
                            };
                            if unmoved_linear {
                                self.emit_error(
                                    expr,
                                    diag_code::LINEAR_NOT_CONSUMED,
                                    "temporary `Linear` value has unconsumed linear field(s) after projection",
                                );
                            }
                            if self.provider.needs_drop_type(self.pt, root_ty) {
                                let (agg_fields, has_custom_drop) =
                                    self.extract_aggregate_field_tys(root_ty);
                                if has_custom_drop {
                                    self.emit_error(
                                        expr,
                                        diag_code::PARTIAL_MOVE_USE,
                                        "cannot move non-Copy field out of temporary value that implements `Drop`",
                                    );
                                }
                                for (fi, (_, ft)) in agg_fields.into_iter().enumerate() {
                                    if first_field == Some(fi as u32) {
                                        continue;
                                    }
                                    if !is_copy_with_proven_rigids(
                                        self.pt,
                                        ft,
                                        self.provider,
                                        &self.proven_copy_rigids,
                                        0,
                                    ) && self.provider.needs_drop_type(self.pt, ft)
                                    {
                                        self.has_implicit_drop = true;
                                        self.record_drop_root(ft);
                                    }
                                }
                            }
                        }
                    }
                }
                None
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
                            track.callable_invocations = if !self.loop_stack.is_empty() {
                                2
                            } else {
                                track.callable_invocations.saturating_add(1)
                            };
                            if track.callable_invocations >= 2
                                && local.index() < self.param_callable_multi.len()
                            {
                                self.param_callable_multi[local.index()] = true;
                            }
                        }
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
                let mut temp_borrows: SmallVec<[BorrowTarget; 4]> = SmallVec::new();
                for (arg_idx, arg) in arguments.iter().enumerate() {
                    let arg_local_root = self.resolve_root_local(arg.value);
                    let arg_local_is_oneshot = arg_local_root.is_some_and(|(l, f)| {
                        f.is_none()
                            && state
                                .locals
                                .get(l.index())
                                .is_some_and(|t| t.is_oneshot_closure)
                    });
                    self.last_expr_is_oneshot_closure = false;
                    if let Some(bt) = self.check_expr(state, arg.value) {
                        temp_borrows.push(bt);
                    }
                    let arg_is_oneshot = arg_local_is_oneshot || self.last_expr_is_oneshot_closure;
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
                        if let Some((l, None)) = arg_local_root
                            && l.index() < self.param_callable_multi.len()
                        {
                            self.param_callable_multi[l.index()] = true;
                        }
                        if arg_is_oneshot {
                            self.emit_error(
                                arg.value,
                                diag_code::USE_AFTER_MOVE,
                                "cannot pass closure consuming an affine capture to multi-callable parameter",
                            );
                        }
                    }
                }
                for env_arg in env_arguments.iter() {
                    if let Some(bt) = self.check_expr(state, env_arg) {
                        temp_borrows.push(bt);
                    }
                }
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
                let returns_ptr = type_is_pointer(self.pt.fcu, self.body.ty(expr).core);
                if returns_ptr {
                    let propagated = temp_borrows.first().copied();
                    for bt in temp_borrows.iter().skip(1) {
                        state.release_borrow_target(*bt);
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
                            track.callable_invocations = if !self.loop_stack.is_empty() {
                                2
                            } else {
                                track.callable_invocations.saturating_add(1)
                            };
                            if track.callable_invocations >= 2
                                && local.index() < self.param_callable_multi.len()
                            {
                                self.param_callable_multi[local.index()] = true;
                            }
                            if track.is_oneshot_closure && matches!(track.state, InitState::Live) {
                                track.state = InitState::Moved { move_expr: expr };
                            }
                        }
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
                let mut temp_borrows: SmallVec<[BorrowTarget; 4]> = SmallVec::new();
                for (arg_idx, arg) in arguments.iter().enumerate() {
                    let arg_local_root = self.resolve_root_local(arg);
                    let arg_local_is_oneshot = arg_local_root.is_some_and(|(l, f)| {
                        f.is_none()
                            && state
                                .locals
                                .get(l.index())
                                .is_some_and(|t| t.is_oneshot_closure)
                    });
                    self.last_expr_is_oneshot_closure = false;
                    if let Some(bt) = self.check_expr(state, arg) {
                        temp_borrows.push(bt);
                    }
                    let arg_is_oneshot = arg_local_is_oneshot || self.last_expr_is_oneshot_closure;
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
                        if let Some((l, None)) = arg_local_root
                            && l.index() < self.param_callable_multi.len()
                        {
                            self.param_callable_multi[l.index()] = true;
                        }
                        if arg_is_oneshot {
                            self.emit_error(
                                arg,
                                diag_code::USE_AFTER_MOVE,
                                "cannot pass closure consuming an affine capture to multi-callable parameter",
                            );
                        }
                    }
                }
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
                let returns_ptr = type_is_pointer(self.pt.fcu, self.body.ty(expr).core);
                if returns_ptr {
                    let propagated = temp_borrows.first().copied();
                    for bt in temp_borrows.iter().skip(1) {
                        state.release_borrow_target(*bt);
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
                env_arguments,
                ..
            } => {
                if let Some(bt) = self.check_expr(state, value) {
                    state.release_borrow_target(bt);
                }
                for e in env_arguments.iter() {
                    if let Some(bt) = self.check_expr(state, e) {
                        state.release_borrow_target(bt);
                    }
                }
                None
            }

            ExprView::DynCall {
                receiver,
                arguments,
                ..
            } => {
                if let Some(bt) = self.check_expr(state, receiver) {
                    state.release_borrow_target(bt);
                }
                for arg in arguments.iter() {
                    if let Some(bt) = self.check_expr(state, arg.value) {
                        state.release_borrow_target(bt);
                    }
                }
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
                    self.record_exit_cleanup_roots(state, expr);
                }
                None
            }

            ExprView::EffectResume(inner) => {
                let res = self.check_expr(state, inner);
                if let Some(&k_local) = self.active_handler_continuations.last() {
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
                res
            }

            ExprView::EffectComputation { body, .. } => {
                let mut inner_state = state.clone();
                self.check_expr(&mut inner_state, body);
                None
            }

            ExprView::EffectRun { computation, .. } => self.check_expr(state, computation),

            ExprView::EffectRequest { arguments, .. } => {
                for arg in arguments.iter() {
                    if let Some(bt) = self.check_expr(state, arg) {
                        state.release_borrow_target(bt);
                    }
                }
                // Effect request may suspend or abort to handler: ensure live locals have drop roots
                // and mark them as live across an unwind/suspend point for OSDCU.
                self.mark_live_drops_across_unwind(state);
                self.record_exit_cleanup_roots(state, expr);
                None
            }

            ExprView::EffectHandle {
                computation,
                handlers,
                ..
            } => {
                self.mark_live_drops_across_unwind(state);
                self.check_expr(state, computation);
                let base_state = state.clone();
                for h in handlers.iter() {
                    for arm in h.arms() {
                        let mut arm_state = base_state.clone();
                        let pushed_min_depth = h.abi != body_ir::EffectAbi::Capturing;
                        if pushed_min_depth {
                            self.effect_handler_min_scope_depth
                                .push(arm_state.scopes.len());
                        }
                        arm_state.push_scope();
                        let scope_before = arm_state.scopes.last().map_or(0, |f| f.locals.len());
                        self.bind_pattern(&mut arm_state, arm.pattern, expr);
                        let k_local_opt = if h.abi == body_ir::EffectAbi::Capturing {
                            arm_state.scopes.last().and_then(|f| {
                                f.locals[scope_before..].iter().rev().copied().find(|l| {
                                    let ty = self
                                        .body
                                        .locals
                                        .get(l.index())
                                        .map_or(TermId::VOID, |m| m.ty.core);
                                    ty == TermId::CONTINUATION
                                        || matches!(
                                            self.pt.fcu.pool.view(ty),
                                            semantic_pool::TermData::Primitive(
                                                semantic_pool::Primitive::Continuation
                                            )
                                        )
                                })
                            })
                        } else {
                            None
                        };
                        if let Some(kl) = k_local_opt {
                            self.active_handler_continuations.push(kl);
                        }
                        if arm.guard.is_some() {
                            self.check_expr(&mut arm_state, arm.guard);
                        }
                        self.check_expr(&mut arm_state, arm.body);
                        if k_local_opt.is_some() {
                            self.active_handler_continuations.pop();
                        }
                        if pushed_min_depth {
                            self.effect_handler_min_scope_depth.pop();
                        }
                        self.exit_top_scope(&mut arm_state, arm.body);
                    }
                }
                None
            }

            // ── Aggregates & Closures ───────────────────────────────────────
            ExprView::Tuple(items)
            | ExprView::Array(items)
            | ExprView::TypeList(items)
            | ExprView::AnonRecord(items) => {
                for it in items.iter() {
                    self.check_expr(state, it);
                }
                None
            }

            ExprView::Record { fields, .. } | ExprView::Variant { fields, .. } => {
                for f in fields.iter() {
                    self.check_expr(state, f);
                }
                None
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
                // Verify closure body in a nested frame where params & captures are live.
                // Clear outer function scopes so `return` inside the closure only drops
                // locals belonging to the closure's own frame, never outer locals.
                let mut closure_state = state.clone();
                closure_state.scopes.clear();
                closure_state.diverged = false;
                closure_state.push_scope();
                for p in parameters.iter() {
                    closure_state.declare_in_scope(p);
                    if let Some(t) = closure_state.locals.get_mut(p.index()) {
                        t.state = InitState::Live;
                        t.init_expr = Some(expr);
                    }
                }
                for cap in captures.iter() {
                    closure_state.declare_in_scope(cap.binding);
                    if let Some(t) = closure_state.locals.get_mut(cap.binding.index()) {
                        t.state = InitState::Live;
                        t.init_expr = Some(expr);
                    }
                }
                self.effect_handler_min_scope_depth.push(0);
                self.check_expr(&mut closure_state, body);
                self.effect_handler_min_scope_depth.pop();
                let captures_linear = captures.iter().any(|cap| {
                    let cidx = cap.binding.index();
                    self.local_is_linear.get(cidx).copied().unwrap_or(false)
                        || state.locals.get(cidx).is_some_and(|t| t.is_linear_closure)
                });
                let consumes_affine_capture = captures_linear
                    || captures.iter().any(|cap| {
                        let cidx = cap.binding.index();
                        let is_copy = self.local_is_copy.get(cidx).copied().unwrap_or(false);
                        !is_copy
                            && closure_state
                                .locals
                                .get(cidx)
                                .is_some_and(|t| !matches!(t.state, InitState::Live))
                    });
                self.exit_top_scope(&mut closure_state, body);
                if consumes_affine_capture {
                    self.last_expr_is_oneshot_closure = true;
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

            ExprView::IntBinary { left, right, .. }
            | ExprView::FloatBinary { left, right, .. }
            | ExprView::ScalarEq(left, right)
            | ExprView::TemplateEq(left, right)
            | ExprView::ScalarLe(left, right)
            | ExprView::ScalarLt(left, right)
            | ExprView::ScalarGt(left, right)
            | ExprView::ScalarGe(left, right)
            | ExprView::BitEq(left, right)
            | ExprView::BitConcat(left, right)
            | ExprView::TypeEqual(left, right)
            | ExprView::ListConcat(left, right)
            | ExprView::TupleAppend {
                tuple: left,
                element: right,
            }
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
    ) -> Option<BorrowTarget> {
        let idx = local.index();
        if idx >= state.locals.len() {
            return None;
        }
        let is_copy = self.local_is_copy[idx];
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
            if let Some(bt) = state.locals[idx].holds_borrow {
                state.acquire_borrow(bt.owner, bt.is_mut, bt.field, expr);
                return Some(bt);
            }
            return None;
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

        state.locals[idx].holds_borrow.take()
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
            PatView::Wild => {
                is_linear_with_proven_rigids(fcu, scrut_ty, &self.proven_linear_rigids, 0)
            }
            PatView::Binding { .. } => false,
            PatView::Observe { inner, .. }
            | PatView::Guard { pattern: inner, .. }
            | PatView::Remap { pattern: inner, .. } => {
                self.pattern_drops_linear_payload(inner, scrut_ty)
            }
            PatView::Or(alts) => alts
                .iter()
                .any(|a| self.pattern_drops_linear_payload(a, scrut_ty)),
            PatView::OptionalPresent(inner) => match fcu.pool.view(scrut_ty) {
                semantic_pool::TermData::Optional(inner_ty) => {
                    self.pattern_drops_linear_payload(inner, inner_ty)
                }
                _ => false,
            },
            PatView::Tuple(elems) => match fcu.pool.view(scrut_ty) {
                semantic_pool::TermData::Tuple(tys) => elems
                    .iter()
                    .zip(tys.iter())
                    .any(|(p, &t)| self.pattern_drops_linear_payload(p, t)),
                _ => false,
            },
            PatView::Record { fields, .. } => {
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
                    let mut pos = 0usize;
                    let mut v_idx = 0u32;
                    while pos + 2 <= words.len() {
                        let fcount = words[pos + 1] as usize;
                        let fstart = pos + 2;
                        if fstart + fcount > words.len() {
                            break;
                        }
                        if v_idx == index {
                            for (p, &raw_ft) in
                                fields.iter().zip(words[fstart..fstart + fcount].iter())
                            {
                                let ft = if arg_vec.is_empty() {
                                    TermId(raw_ft)
                                } else {
                                    semantic_pool::subst_term(
                                        &fcu.pool,
                                        self.pt.tid,
                                        TermId(raw_ft),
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
                        pos = fstart + fcount;
                        v_idx += 1;
                    }
                }
                false
            }
            _ => false,
        }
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
            InitState::PartialMoved { moved_fields, .. } => {
                if moved_fields.contains(&field_index) {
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

        match &mut state.locals[idx].state {
            InitState::Live => {
                let mut fields = SmallVec::new();
                fields.push(field_index);
                state.locals[idx].state = InitState::PartialMoved {
                    moved_fields: fields,
                    first_move: expr,
                };
            }
            InitState::PartialMoved { moved_fields, .. } => {
                if !moved_fields.contains(&field_index) {
                    moved_fields.push(field_index);
                }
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
            PatView::Then { first, .. } => self.pat_binds_non_copy(first),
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
                    track.state = InitState::Live;
                    track.init_expr = Some(site);
                }
                if inner.is_some() {
                    self.bind_pattern(state, inner, site);
                }
            }
            PatView::Observe { local, inner } => {
                // `Observe` is a non-owning alias of the scrutinee: mark it live for
                // reads/borrows inside pattern guards/`Then` expressions, but do NOT
                // register it in scope cleanup (the scrutinee retains ownership and drop).
                if let Some(track) = state.locals.get_mut(local.index()) {
                    track.state = InitState::Live;
                    track.init_expr = Some(site);
                }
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
                self.bind_pattern(state, next, site);
            }
            PatView::CodeEvidence(outputs) => {
                for (local, _) in outputs.iter() {
                    state.declare_in_scope(local);
                    if let Some(track) = state.locals.get_mut(local.index()) {
                        track.state = InitState::Live;
                        track.init_expr = Some(site);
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
            let local = LocalIdx::new(i as u32);
            let needs_drop = self.local_needs_drop[i];
            let local_ty = self.body.locals[i].ty.core;

            let a = acc.locals[i].state.clone();
            let b = other.locals[i].state.clone();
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
                    // Emit dynamic drop-flag management sites when transitioning to MaybeMoved!
                    if needs_drop && !acc.locals[i].drop_flag_emitted {
                        if let Some(init_e) = acc.locals[i].init_expr {
                            self.emit_cleanup_site(
                                init_e,
                                CleanupAction::SetDropFlag,
                                local,
                                local_ty,
                            );
                        }
                        self.emit_cleanup_site(
                            move_expr,
                            CleanupAction::ClearDropFlag,
                            local,
                            local_ty,
                        );
                        acc.locals[i].drop_flag_emitted = true;
                    }
                    InitState::MaybeMoved { move_expr }
                }
                (
                    InitState::PartialMoved {
                        moved_fields: mut f1,
                        first_move,
                    },
                    InitState::PartialMoved {
                        moved_fields: f2, ..
                    },
                ) => {
                    let is_lin = self.local_is_linear.get(i).copied().unwrap_or(false)
                        || acc.locals[i].is_linear_closure;
                    let same_set = f1.len() == f2.len() && f1.iter().all(|x| f2.contains(x));
                    if is_lin && !same_set {
                        InitState::MaybeMoved {
                            move_expr: first_move,
                        }
                    } else {
                        for f in f2 {
                            if !f1.contains(&f) {
                                f1.push(f);
                            }
                        }
                        InitState::PartialMoved {
                            moved_fields: f1,
                            first_move,
                        }
                    }
                }
                (InitState::Uninitialized, InitState::Live)
                | (InitState::Live, InitState::Uninitialized) => {
                    if needs_drop && !acc.locals[i].drop_flag_emitted {
                        self.emit_cleanup_site(
                            join_expr,
                            CleanupAction::SetDropFlag,
                            local,
                            local_ty,
                        );
                        acc.locals[i].drop_flag_emitted = true;
                    }
                    InitState::MaybeMoved {
                        move_expr: join_expr,
                    }
                }
                (
                    InitState::PartialMoved {
                        moved_fields,
                        first_move,
                    },
                    InitState::Live,
                )
                | (
                    InitState::Live,
                    InitState::PartialMoved {
                        moved_fields,
                        first_move,
                    },
                ) => InitState::PartialMoved {
                    moved_fields,
                    first_move,
                },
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
            acc.locals[i].state = joined;
            acc.locals[i].shared_borrows = acc.locals[i]
                .shared_borrows
                .max(other.locals[i].shared_borrows);
            acc.locals[i].mut_borrows = acc.locals[i].mut_borrows.max(other.locals[i].mut_borrows);
            acc.locals[i].drop_flag_emitted |= other.locals[i].drop_flag_emitted;
            acc.locals[i].live_across_unwind |= other.locals[i].live_across_unwind;
            acc.locals[i].callable_invocations = acc.locals[i]
                .callable_invocations
                .max(other.locals[i].callable_invocations);
        }
    }

    fn verify_loop_back_edge(
        &mut self,
        entry_locals: &[LocalTrack],
        back_locals: &[LocalTrack],
        loop_expr: ExprId,
    ) {
        for (i, (entry, back)) in entry_locals.iter().zip(back_locals.iter()).enumerate() {
            if self.local_is_copy[i] {
                continue;
            }
            if matches!(entry.state, InitState::Live) {
                match &back.state {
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
                }
            }
        }
    }

    fn exit_top_scope(&mut self, state: &mut FlowState, exit_expr: ExprId) {
        let Some(frame) = state.scopes.pop() else {
            return;
        };
        // LIFO reverse-order cleanup per Flurry resource specification.
        for &local in frame.locals.iter().rev() {
            state.release_borrow_held_by(local);
            let idx = local.index();
            if idx >= state.locals.len() {
                continue;
            }
            let ty = self.body.locals[idx].ty.core;
            let is_lin = self.local_is_linear[idx] || state.locals[idx].is_linear_closure;
            if is_lin {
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
                    self.emit_cleanup_site(exit_expr, CleanupAction::DropConditional, local, ty);
                }
                InitState::PartialMoved { moved_fields, .. } => {
                    let moved_copy = moved_fields.clone();
                    self.check_partial_move_user_drop(local, ty, &moved_copy, exit_expr);
                    self.emit_partial_field_drops(exit_expr, local, ty, &moved_copy);
                }
                InitState::Moved { .. }
                    if state.locals[idx].live_across_unwind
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
        let semantic_pool::TermData::Nominal { decl, .. } = self.pt.fcu.pool.view(ty) else {
            return;
        };
        let Some(drop_trait) = self.pt.fcu.protocols.drop_trait else {
            return;
        };
        let impl_decls = self
            .pt
            .fcu
            .impl_index
            .lookup_bucket(drop_trait, fcu::TypeHeadKey::nominal(decl));
        let mut drop_method_decl = None;
        for imp_decl in impl_decls {
            if let Some(hdr) = self.pt.fcu.decls.impls.get(imp_decl.0) {
                for &raw_m in self.pt.fcu.pool.extra_slice(hdr.methods) {
                    let m_decl = fcu::DeclId(raw_m);
                    if self
                        .pt
                        .fcu
                        .decls
                        .meta(m_decl)
                        .is_some_and(|m| self.pt.fcu.pool.sym_str(m.name) == "drop")
                    {
                        drop_method_decl = Some(m_decl);
                        break;
                    }
                }
            }
            if drop_method_decl.is_some() {
                break;
            }
        }
        let Some(drop_fn) = drop_method_decl else {
            return;
        };
        // Inspect the user `Drop.drop(*self)` body to determine which fields of `self` (`Local(0)`)
        // it accesses. If the body isn't available, conservatively reject dropping a partially moved
        // value with a custom `Drop`.
        let mut reads_whole_self = false;
        let mut accessed_fields: SmallVec<[u32; 8]> = SmallVec::new();
        if let Ok(Some(drop_body)) = self
            .provider
            .body_for(self.pt, fcu::VerifyKey::Decl(drop_fn))
        {
            let b = drop_body.as_ref();
            for i in 0..b.node_count() {
                let eid = ExprId(i as u32);
                match b.expr_view(eid) {
                    ExprView::PtrField { pointer, index, .. }
                    | ExprView::PtrAnonField { pointer, index, .. } => {
                        let base_is_self = matches!(b.expr_view(pointer), ExprView::Local(l) if l.0 == 0)
                            || matches!(
                                b.expr_view(pointer),
                                ExprView::ReadPtr(inner) if matches!(b.expr_view(inner), ExprView::Local(l) if l.0 == 0)
                            );
                        if base_is_self && !accessed_fields.contains(&index) {
                            accessed_fields.push(index);
                        }
                    }
                    ExprView::AnonField { value, index, .. } => {
                        let val_is_self = matches!(b.expr_view(value), ExprView::Local(l) if l.0 == 0)
                            || matches!(
                                b.expr_view(value),
                                ExprView::ReadPtr(inner) if matches!(b.expr_view(inner), ExprView::Local(l) if l.0 == 0)
                            );
                        if val_is_self && !accessed_fields.contains(&index) {
                            accessed_fields.push(index);
                        }
                    }
                    ExprView::Call { arguments, .. } => {
                        for arg in arguments.iter() {
                            if matches!(b.expr_view(arg.value), ExprView::Local(l) if l.0 == 0) {
                                reads_whole_self = true;
                            }
                        }
                    }
                    _ => {}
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
        // locals, so we MUST still enforce `E7409` on `scopes[..start]`.
        for frame in scopes[..start].iter().rev() {
            for &local in frame.locals.iter().rev() {
                let idx = local.index();
                if idx >= state.locals.len() {
                    continue;
                }
                let ty = self.body.locals[idx].ty.core;
                let is_lin = self.local_is_linear[idx] || state.locals[idx].is_linear_closure;
                if is_lin {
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
            for &local in frame.locals.iter().rev() {
                state.release_borrow_held_by(local);
                let idx = local.index();
                if idx >= state.locals.len() {
                    continue;
                }
                let ty = self.body.locals[idx].ty.core;
                let is_lin = self.local_is_linear[idx] || state.locals[idx].is_linear_closure;
                if is_lin {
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
                        self.emit_cleanup_site(
                            return_expr,
                            CleanupAction::DropConditional,
                            local,
                            ty,
                        );
                    }
                    InitState::PartialMoved {
                        ref moved_fields, ..
                    } => {
                        let moved_copy = moved_fields.clone();
                        self.check_partial_move_user_drop(local, ty, &moved_copy, return_expr);
                        self.emit_partial_field_drops(return_expr, local, ty, &moved_copy);
                    }
                    InitState::Moved { .. }
                        if state.locals[idx].live_across_unwind
                            && state.locals[idx].drop_flag_emitted =>
                    {
                        self.emit_cleanup_site(
                            return_expr,
                            CleanupAction::DropConditional,
                            local,
                            ty,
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
                    state.locals[idx].live_across_unwind = true;
                }
            }
        }
    }

    fn record_exit_cleanup_roots(&mut self, state: &FlowState, exit_expr: ExprId) {
        for frame in state.scopes.iter().rev() {
            for &local in frame.locals.iter().rev() {
                let idx = local.index();
                if idx < state.locals.len() {
                    let ty = self.body.locals[idx].ty.core;
                    let is_lin = self.local_is_linear[idx] || state.locals[idx].is_linear_closure;
                    if is_lin {
                        let st_clone = state.locals[idx].state.clone();
                        self.check_linear_local_consumed(
                            local,
                            ty,
                            &st_clone,
                            exit_expr,
                            "before early error/optional propagation",
                        );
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
            InitState::PartialMoved { moved_fields, .. } => {
                if self.has_unmoved_linear_field(ty, moved_fields) {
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
            semantic_pool::TermData::Tuple(elems) => elems.iter().enumerate().any(|(i, &et)| {
                !moved_fields.contains(&(i as u32))
                    && is_linear_with_proven_rigids(fcu, et, &self.proven_linear_rigids, 0)
            }),
            semantic_pool::TermData::Record(fields) => {
                fields.iter().enumerate().any(|(i, &(_, ft))| {
                    !moved_fields.contains(&(i as u32))
                        && is_linear_with_proven_rigids(fcu, ft, &self.proven_linear_rigids, 0)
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
                    !fcu.impl_index
                        .lookup_bucket(lt, fcu::TypeHeadKey::nominal(decl))
                        .is_empty()
                });
                // If the struct itself directly implements `Linear`, ALL of its fields must be
                // destructured/moved (partial field move leaves the linear struct shell unconsumed).
                if direct_linear && (0..field_count).any(|i| !moved_fields.contains(&(i as u32))) {
                    return true;
                }
                for i in 0..field_count {
                    if moved_fields.contains(&(i as u32)) {
                        continue;
                    }
                    let raw_ft = TermId(fw[i * 2 + 1]);
                    let ft = match fcu.pool.view(raw_ft) {
                        semantic_pool::TermData::Bound { index, .. } => {
                            args.get(index as usize).copied().unwrap_or(raw_ft)
                        }
                        _ => raw_ft,
                    };
                    if is_linear_with_proven_rigids(fcu, ft, &self.proven_linear_rigids, 0) {
                        return true;
                    }
                }
                false
            }
            _ => true,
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
                if is_linear_with_proven_rigids(fcu, scrut_ty, &self.proven_linear_rigids, 0) {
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
                if let semantic_pool::TermData::ErrorResult { result, .. } = fcu.pool.view(scrut_ty)
                {
                    if label.is_none() {
                        self.check_pattern_wild_discards_linear(inner, result, site_expr);
                    }
                }
            }
            PatView::Guard { pattern: inner, .. } | PatView::Remap { pattern: inner, .. } => {
                self.check_pattern_wild_discards_linear(inner, scrut_ty, site_expr);
            }
            _ => {}
        }
    }

    fn project_field_ty_for_linear(&self, scrut_ty: TermId, idx: usize) -> Option<TermId> {
        let fcu = self.pt.fcu;
        match fcu.pool.view(scrut_ty) {
            semantic_pool::TermData::Tuple(elems) => elems.get(idx).copied(),
            semantic_pool::TermData::Record(fields) => fields.get(idx).map(|&(_, ft)| ft),
            semantic_pool::TermData::Nominal { decl, args } => {
                let nh = fcu.decls.nominals.get(decl.0)?;
                let fw = fcu.pool.extra_slice(nh.fields);
                let raw_ft = TermId(*fw.get(idx * 2 + 1)?);
                Some(match fcu.pool.view(raw_ft) {
                    semantic_pool::TermData::Bound { index, .. } => {
                        args.get(index as usize).copied().unwrap_or(raw_ft)
                    }
                    _ => raw_ft,
                })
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

    // Collect rigid type parameters proven `Copy` either by:
    // 1. Signature-level `requires T :- Copy` (or any trait with transitive `Copy` supertrait,
    //    e.g., `T :- AtomicScalar` where `trait AtomicScalar :- Copy + Eq`), OR
    // 2. Disjunctive type-equality preconditions `requires T == u8 or T == u16 ...`.
    let mut proven_copy_rigids: SmallVec<[TermId; 4]> = SmallVec::new();
    let mut proven_linear_rigids: SmallVec<[TermId; 4]> = SmallVec::new();
    if let Some(sig) = provider.resolve_decl_sig(pt, body.header.decl) {
        collect_copy_rigids_from_capabilities(
            pt,
            body.header.decl,
            sig.capabilities,
            &mut proven_copy_rigids,
        );
        collect_linear_rigids_from_capabilities(
            pt,
            body.header.decl,
            sig.capabilities,
            &mut proven_linear_rigids,
        );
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
    for meta in body.locals {
        let ty = meta.ty.core;
        let is_lin = is_linear_with_proven_rigids(pt.fcu, ty, &proven_linear_rigids, 0);
        let is_cp = !is_lin && is_copy_with_proven_rigids(pt, ty, provider, &proven_copy_rigids, 0);
        local_is_copy.push(is_cp);
        local_is_linear.push(is_lin);
        local_needs_drop.push(!is_cp && !is_lin && provider.needs_drop_type(pt, ty));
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
            state.locals[i].state = InitState::Live;
            state.locals[i].init_expr = Some(body.root);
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
        drop_glue_roots: Vec::new(),
        loop_stack: Vec::new(),
        active_handler_continuations: Vec::new(),
        effect_handler_min_scope_depth: Vec::new(),
        last_expr_is_oneshot_closure: false,
        last_expr_is_linear_closure: false,
        has_drop_across_unwind_point: false,
        has_implicit_drop: false,
        first_error: None,
    };

    if body.root.is_some() {
        checker.check_expr(&mut state, body.root);
    }
    if !state.diverged {
        checker.exit_top_scope(&mut state, body.root);
    }

    // Resolve `DropGlue(TermId)` summaries for all required drop roots and fold their effects.
    let mut out = AffineCleanupOutput {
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
        match checker.oracle.resolve_drop_glue(checker.pt, ty) {
            Ok(drop_summary) => {
                out.drop_stack_bound = crate::codec::join_stack_bound_kind(
                    out.drop_stack_bound,
                    drop_summary.stack_bound_kind,
                );
                out.drop_max_stack_bytes = out.drop_max_stack_bytes.max(drop_summary.stack_bytes);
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
                    out.drop_clears_no_free = true;
                }
                if !drop_summary.flags.contains(VerifyFlags::NO_SYNC) {
                    out.drop_clears_no_sync = true;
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
                    // storage slot, NOT parameter 0 of the enclosing caller! Only non-param
                    // footprints (`system()`, `alloc(.heap)`, global static accesses, etc.) escape.
                    if fp.root_kind == crate::codec::FootprintRootKind::Param {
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

    out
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

fn pattern_consumes_scrutinee(body: BodyIrRef<'_>, pat: PatId) -> bool {
    if pat.is_none() || pat.index() >= body.patterns.len() {
        return false;
    }
    match body.pat_view(pat) {
        PatView::Binding { .. } => true,
        PatView::Observe { .. } => false,
        PatView::Variant { fields, .. }
        | PatView::Record { fields, .. }
        | PatView::Tuple(fields)
        | PatView::TypeTuple(fields)
        | PatView::NominalType { fields, .. }
        | PatView::NormalForm {
            arguments: fields, ..
        }
        | PatView::Or(fields) => fields.iter().any(|f| pattern_consumes_scrutinee(body, f)),
        PatView::AnonRecord(fields) => fields
            .iter()
            .any(|(_, p)| pattern_consumes_scrutinee(body, p)),
        PatView::OptionalPresent(inner)
        | PatView::ErrorResult { inner, .. }
        | PatView::Guard { pattern: inner, .. }
        | PatView::Remap { pattern: inner, .. } => pattern_consumes_scrutinee(body, inner),
        PatView::Then { first, .. } => pattern_consumes_scrutinee(body, first),
        _ => false,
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

fn collect_copy_rigids_from_capabilities(
    pt: &mut PerThread<'_>,
    owner_decl: fcu::DeclId,
    caps: fcu::ExtraSlice,
    out: &mut SmallVec<[TermId; 4]>,
) {
    if caps.is_empty() {
        return;
    }
    let words: Vec<u32> = pt.fcu.pool.extra_slice(caps).to_vec();
    let mut i = 0;
    while i < words.len() {
        match words[i] {
            1 if i + 1 < words.len() => i += 2,
            2 if i + 3 < words.len() => {
                let subject = TermId(words[i + 1]);
                let trait_id = fcu::DeclId(words[i + 2]);
                let arg_len = words[i + 3] as usize;
                if trait_implies_copy(pt.fcu, trait_id, 0) {
                    if let semantic_pool::TermData::Bound { index, sort, .. } =
                        pt.fcu.pool.view(subject)
                    {
                        let rigid = pt.fcu.pool.intern_term(
                            pt.tid,
                            &semantic_pool::TermKey::Rigid {
                                decl: fcu::DeclId(
                                    owner_decl.0.wrapping_mul(1024).wrapping_add(index + 1),
                                ),
                                sort,
                            },
                        );
                        if !out.contains(&rigid) {
                            out.push(rigid);
                        }
                    } else if matches!(
                        pt.fcu.pool.view(subject),
                        semantic_pool::TermData::Rigid { .. }
                    ) && !out.contains(&subject)
                    {
                        out.push(subject);
                    }
                }
                i += 4 + arg_len;
            }
            3 | 4 | 5 if i + 2 < words.len() => i += 3,
            _ => break,
        }
    }
}

fn trait_implies_linear(fcu: &fcu::Fcu, trait_id: fcu::DeclId, depth: u32) -> bool {
    if depth > 12 {
        return false;
    }
    if fcu.protocols.linear_trait == Some(trait_id) {
        return true;
    }
    if let Some(meta) = fcu.decls.meta(trait_id) {
        if fcu.pool.sym_str(meta.name) == "Linear" {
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
                    if trait_implies_linear(fcu, sup_trait, depth + 1) {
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

fn collect_linear_rigids_from_capabilities(
    pt: &mut PerThread<'_>,
    owner_decl: fcu::DeclId,
    caps: fcu::ExtraSlice,
    out: &mut SmallVec<[TermId; 4]>,
) {
    if caps.is_empty() {
        return;
    }
    let words: Vec<u32> = pt.fcu.pool.extra_slice(caps).to_vec();
    let mut i = 0;
    while i < words.len() {
        match words[i] {
            1 if i + 1 < words.len() => i += 2,
            2 if i + 3 < words.len() => {
                let subject = TermId(words[i + 1]);
                let trait_id = fcu::DeclId(words[i + 2]);
                let arg_len = words[i + 3] as usize;
                if trait_implies_linear(pt.fcu, trait_id, 0) {
                    if let semantic_pool::TermData::Bound { index, sort, .. } =
                        pt.fcu.pool.view(subject)
                    {
                        let rigid = pt.fcu.pool.intern_term(
                            pt.tid,
                            &semantic_pool::TermKey::Rigid {
                                decl: fcu::DeclId(
                                    owner_decl.0.wrapping_mul(1024).wrapping_add(index + 1),
                                ),
                                sort,
                            },
                        );
                        if !out.contains(&rigid) {
                            out.push(rigid);
                        }
                    } else if matches!(
                        pt.fcu.pool.view(subject),
                        semantic_pool::TermData::Rigid { .. }
                    ) && !out.contains(&subject)
                    {
                        out.push(subject);
                    }
                }
                i += 4 + arg_len;
            }
            3 | 4 | 5 if i + 2 < words.len() => i += 3,
            _ => break,
        }
    }
}

fn is_linear_with_proven_rigids(fcu: &fcu::Fcu, ty: TermId, proven: &[TermId], depth: u32) -> bool {
    if depth > 12 {
        return false;
    }
    if proven.contains(&ty) {
        return true;
    }
    if crate::provider::default_is_linear_type(fcu, ty) {
        return true;
    }
    match fcu.pool.view(ty) {
        semantic_pool::TermData::Optional(inner) => {
            is_linear_with_proven_rigids(fcu, inner, proven, depth + 1)
        }
        semantic_pool::TermData::Tuple(elems) => elems
            .iter()
            .any(|&e| is_linear_with_proven_rigids(fcu, e, proven, depth + 1)),
        semantic_pool::TermData::Record(fields) => fields
            .iter()
            .any(|&(_, ft)| is_linear_with_proven_rigids(fcu, ft, proven, depth + 1)),
        semantic_pool::TermData::ErrorResult { errors, result } => {
            is_linear_with_proven_rigids(fcu, result, proven, depth + 1)
                || errors
                    .iter()
                    .any(|&e| is_linear_with_proven_rigids(fcu, e, proven, depth + 1))
        }
        semantic_pool::TermData::Nominal { decl, args } => {
            if let Some(nh) = fcu.decls.nominals.get(decl.0) {
                let resolve_field_ty = |fty: TermId| -> TermId {
                    match fcu.pool.view(fty) {
                        semantic_pool::TermData::Bound { index, .. } => {
                            args.get(index as usize).copied().unwrap_or(fty)
                        }
                        _ => fty,
                    }
                };
                match nh.kind {
                    fcu::DeclKind::Struct
                    | fcu::DeclKind::SyntheticStruct
                    | fcu::DeclKind::Newtype => {
                        let fw = fcu.pool.extra_slice(nh.fields);
                        let mut i = 0;
                        while i + 1 < fw.len() {
                            if is_linear_with_proven_rigids(
                                fcu,
                                resolve_field_ty(TermId(fw[i + 1])),
                                proven,
                                depth + 1,
                            ) {
                                return true;
                            }
                            i += 2;
                        }
                    }
                    fcu::DeclKind::Enum | fcu::DeclKind::SyntheticEnum => {
                        let words = fcu.pool.extra_slice(nh.variants);
                        if !words.is_empty() {
                            let count = words[0] as usize;
                            let mut cursor = 1usize;
                            for _ in 0..count {
                                if cursor + 3 > words.len() {
                                    break;
                                }
                                let field_count = words[cursor + 2] as usize;
                                cursor += 3;
                                for _ in 0..field_count {
                                    if cursor + 2 > words.len() {
                                        break;
                                    }
                                    let fty = resolve_field_ty(TermId(words[cursor + 1]));
                                    cursor += 2;
                                    if is_linear_with_proven_rigids(fcu, fty, proven, depth + 1) {
                                        return true;
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            false
        }
        semantic_pool::TermData::NormalForm { args, .. } => {
            if args.len() == 1 {
                if let semantic_pool::TermData::ValTuple(elems) = fcu.pool.view(args[0]) {
                    return elems
                        .iter()
                        .any(|&e| is_linear_with_proven_rigids(fcu, e, proven, depth + 1));
                }
            }
            args.iter()
                .any(|&a| is_linear_with_proven_rigids(fcu, a, proven, depth + 1))
        }
        _ => false,
    }
}

fn is_copy_with_proven_rigids(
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
        semantic_pool::TermData::NormalForm { args, .. } => {
            !args.is_empty()
                && args
                    .iter()
                    .all(|&a| is_copy_with_proven_rigids(pt, a, provider, proven, depth + 1))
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
    // Flatten `a or b or c` disjunctions; if EVERY disjunct is `Rigid(R) == CopyTy` for the
    // SAME rigid `R`, then `R` is guaranteed `Copy` along every valid execution path!
    let mut disjuncts: SmallVec<[ExprId; 8]> = SmallVec::new();
    let mut stack: SmallVec<[ExprId; 8]> = SmallVec::new();
    stack.push(expr);
    while let Some(cur) = stack.pop() {
        if cur.is_none() || cur.index() >= body.node_count() {
            continue;
        }
        match body.expr_view(cur) {
            ExprView::Or(l, r) => {
                stack.push(r);
                stack.push(l);
            }
            ExprView::And(l, r) => {
                collect_copy_rigids_from_precondition(pt, body, l, provider, out);
                collect_copy_rigids_from_precondition(pt, body, r, provider, out);
                return;
            }
            _ => disjuncts.push(cur),
        }
    }
    if disjuncts.is_empty() {
        return;
    }
    let mut target_rigid: Option<TermId> = None;
    for d in disjuncts {
        let pair = match body.expr_view(d) {
            ExprView::TypeEqual(l, r) | ExprView::ScalarEq(l, r) | ExprView::TemplateEq(l, r) => {
                Some((l, r))
            }
            ExprView::IntBinary {
                op: body_ir::IntegerOp::Equal,
                left,
                right,
            } => Some((left, right)),
            _ => None,
        };
        let Some((l, r)) = pair else {
            return;
        };
        let (lt, rt) = match (body.expr_view(l), body.expr_view(r)) {
            (ExprView::TypeValue(a), ExprView::TypeValue(b)) => (a.core, b.core),
            _ => return,
        };
        let (rigid, concrete) =
            if matches!(pt.fcu.pool.view(lt), semantic_pool::TermData::Rigid { .. }) {
                (lt, rt)
            } else if matches!(pt.fcu.pool.view(rt), semantic_pool::TermData::Rigid { .. }) {
                (rt, lt)
            } else {
                return;
            };
        if !provider.is_copy_type(pt, concrete) {
            return;
        }
        match target_rigid {
            None => target_rigid = Some(rigid),
            Some(prev) if prev == rigid => {}
            Some(_) => return,
        }
    }
    if let Some(r) = target_rigid {
        if !out.contains(&r) {
            out.push(r);
        }
    }
}
