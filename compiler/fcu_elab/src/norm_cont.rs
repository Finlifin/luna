//! Unit-local Compile-time Normalization Continuation (`GoalQueue` / `WaitTicket`)
//! and `ordinary` vs `loose` / `defer` Residual Validation
//! (`docs/compilation/local-dependencies.md`, `docs/compilation/staging-and-freezing.md`,
//! `docs/comptime/normalization-and-instantiation.md`).
//!
//! Strictly stack-local inside [`crate::unit_elab::UnitElab`]:
//! - ZERO global locks, ZERO global mutable tables, ZERO `nir::Package`.
//! - Lossless wait registration (generation check prevents lost wakeups even under single-threaded
//!   re-entrancy), deduplicated ready queue in deterministic `(source_order, goal_id)` order,
//!   epoch-checked tickets (preventing stale wakeups on cancelled/rolled-back slots), union-find
//!   meta forwarding (`forward_meta_watcher`), producer-failure propagation, and exact DFS
//!   local-cycle detection (never panics, never infinite-loops).
//! - Clean freeze-boundary residual validator separating `ResidualMode::Ordinary`,
//!   `ResidualMode::Loose`, and `ResidualMode::Defer` while unconditionally forbidding active
//!   `MetaId`s or unresolved `WaitTicket`s from escaping into `SemanticPool` or `BodyIr`.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::fmt;

use body_ir::{ExprId, LocalIdx};
use comptime_vm::{HostRequest, SuspendedVmFrame};
use fcu::{DeclId, DiagId, SourceSpan, TermId};
use rustc_hash::{FxHashMap, FxHashSet};
use semantic_pool::{InferTermId, MetaId, SemanticPool, TermData};
use smallvec::SmallVec;

use crate::hir_repr::OwnedExprId;

/// Default maximum ready-goal wakeups per fixed-point drain to guarantee termination.
pub const DEFAULT_MAX_GOAL_STEPS: u32 = 16_384;

// ── Wait Keys & Tickets ─────────────────────────────────────────────────────

/// Unit-local watchable dependency identity for [`WaitTicket`] registration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WaitKey {
    /// Active `InferenceArena` unification variable (`MetaId`).
    InferVar(MetaId),
    /// Unit-local variable slot (`LocalIdx`) whose inferred type or comptime value is pending.
    LocalSlot(LocalIdx),
    /// Clause or type-input slot produced by a sibling argument at `(call_site, slot)`.
    TypeInputSlot { call_site: u32, slot: u32 },
    /// Pending declaration (`DeclId`) awaiting demand resolution.
    PendingDecl(DeclId),
    /// Deferred trait obligation awaiting subject/clause constraint resolution.
    TraitObligation(u32),
    /// Extensible host observation key.
    Custom { tag: u32, payload: u32 },
}

impl WaitKey {
    /// Map a suspended [`HostRequest`] from `ComptimeVm` to its canonical [`WaitKey`].
    pub fn from_host_request(req: &HostRequest) -> Self {
        match *req {
            HostRequest::ResolveInferVar { meta } => Self::InferVar(meta),
            HostRequest::ResolvePendingDecl { decl } => Self::PendingDecl(decl),
            HostRequest::ResolveTraitObligation {
                trait_decl,
                subject,
                ..
            } => Self::TraitObligation(trait_decl.0.wrapping_mul(31).wrapping_add(subject.0)),
            HostRequest::ResolveTypeInput {
                call_site, slot, ..
            } => Self::TypeInputSlot { call_site, slot },
            HostRequest::ResolveLocalValue { local } => Self::LocalSlot(local),
            HostRequest::Custom { tag, payload } => Self::Custom {
                tag,
                payload: payload.0,
            },
        }
    }
}

impl fmt::Display for WaitKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InferVar(m) => write!(f, "?{}", m.0),
            Self::LocalSlot(l) => write!(f, "local#{}", l.0),
            Self::TypeInputSlot { call_site, slot } => {
                write!(f, "type-input({call_site}:{slot})")
            }
            Self::PendingDecl(d) => write!(f, "decl#{}", d.0),
            Self::TraitObligation(id) => write!(f, "trait-obl#{id}"),
            Self::Custom { tag, payload } => write!(f, "custom({tag}:{payload})"),
        }
    }
}

/// Dense identifier for a [`DeferredGoal`] inside a unit's [`GoalQueue`].
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GoalId(pub u32);

impl GoalId {
    #[inline(always)]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Epoch-guarded registration receipt linking a [`DeferredGoal`] to a [`WaitKey`] at the
/// generation observed before parking (`docs/compilation/local-dependencies.md`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WaitTicket {
    pub goal: GoalId,
    pub epoch: u32,
    pub key: WaitKey,
    pub observed_generation: u64,
}

/// Lifecycle state of a [`DeferredGoal`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoalState {
    Ready,
    Waiting,
    Completed,
    Failed(Option<DiagId>),
    Cancelled,
}

/// Payload describing the kind of deferred unit-local normalization work.
#[derive(Clone, Debug)]
pub enum DeferredGoalKind {
    /// Suspended `ComptimeVm` continuation frame awaiting a [`HostReply`].
    SuspendedComptime {
        frame: Option<SuspendedVmFrame>,
        request: HostRequest,
        result_slot: Option<LocalIdx>,
        completed_term: Option<TermId>,
    },
    /// Deferred call argument (e.g. unannotated lambda or contextual literal/list) awaiting
    /// sibling arguments to constrain its contextual expected parameter type.
    DeferredArgCheck {
        call_site: u32,
        arg_index: u32,
        param_index: u32,
        hir_expr: OwnedExprId,
        blocking_metas: SmallVec<[MetaId; 4]>,
    },
    /// Deferred clause/type-input evaluation awaiting a later type-producing sibling argument
    /// (`type_input_execution_order.rs`).
    DeferredTypeInput {
        call_site: u32,
        slot: u32,
        hir_expr: OwnedExprId,
        blocking_keys: SmallVec<[WaitKey; 4]>,
        resolved_term: Option<TermId>,
    },
    /// Deferred `requires` / trait / PTC clause check awaiting inference unification.
    DeferredClauseCheck {
        call_site: u32,
        clause_index: u32,
        blocking_metas: SmallVec<[MetaId; 4]>,
    },
    /// Extensible unit-local deferred goal (usable by subsystems and tests).
    Custom { tag: u32, payload: u64 },
}

/// Single unit-local deferred normalization goal managed by [`GoalQueue`].
#[derive(Clone, Debug)]
pub struct DeferredGoal {
    pub id: GoalId,
    pub epoch: u32,
    pub source_order: u32,
    pub span: SourceSpan,
    pub state: GoalState,
    pub in_ready_queue: bool,
    pub waiting_on: SmallVec<[WaitKey; 4]>,
    pub produces: SmallVec<[WaitKey; 2]>,
    pub kind: DeferredGoalKind,
}

impl DeferredGoal {
    #[inline]
    pub fn is_live(&self) -> bool {
        matches!(self.state, GoalState::Ready | GoalState::Waiting)
    }
}

/// Action returned by a goal driver closure to [`GoalQueue::drive_ready`].
#[derive(Clone, Debug)]
pub enum GoalStepAction {
    /// Goal completed cleanly; notifies all `produces` keys.
    Complete,
    /// Goal completed and produced a resolved `TermId` for `key`.
    CompleteWithValue { key: WaitKey, term: TermId },
    /// Goal still needs more information; re-park on `(key, observed_generation)`.
    Repark(SmallVec<[(WaitKey, u64); 4]>),
    /// Goal failed with an optional committed diagnostic.
    Fail(Option<DiagId>),
}

/// Structured diagnosis of a stalled or failed [`GoalQueue`] goal (zero panics, zero hangs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoalStallReason {
    /// A watched dependency's producer already failed (propagate root cause!).
    ProducerFailed {
        goal: GoalId,
        key: WaitKey,
        producer_diag: DiagId,
        span: SourceSpan,
    },
    /// Local cyclic dependency among waiting goals.
    LocalCycle {
        cycle_goals: Vec<GoalId>,
        cycle_keys: Vec<WaitKey>,
        span: SourceSpan,
    },
    /// No active producer can constrain the watched dependency.
    UnderConstrained {
        goal: GoalId,
        waiting_on: Vec<WaitKey>,
        span: SourceSpan,
    },
    /// Fixed-point wakeup budget exhausted.
    BudgetExhausted {
        steps: u32,
        remaining_goals: usize,
        span: SourceSpan,
    },
}

impl fmt::Display for GoalStallReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProducerFailed {
                goal,
                key,
                producer_diag,
                ..
            } => write!(
                f,
                "deferred goal #{} blocked on failed dependency {} (diagnostic #{})",
                goal.0, key, producer_diag.0
            ),
            Self::LocalCycle {
                cycle_goals,
                cycle_keys,
                ..
            } => {
                write!(f, "cyclic local dependency across deferred goals [")?;
                for (i, g) in cycle_goals.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" -> ")?;
                    }
                    write!(f, "#{}", g.0)?;
                }
                f.write_str("] on keys [")?;
                for (i, k) in cycle_keys.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{k}")?;
                }
                f.write_str("]")
            }
            Self::UnderConstrained {
                goal, waiting_on, ..
            } => {
                write!(
                    f,
                    "cannot infer required type/input for deferred goal #{} (still waiting on ",
                    goal.0
                )?;
                for (i, k) in waiting_on.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{k}")?;
                }
                f.write_str(")")
            }
            Self::BudgetExhausted {
                steps,
                remaining_goals,
                ..
            } => write!(
                f,
                "normalization continuation wakeup budget exhausted after {steps} steps ({remaining_goals} goals remaining)"
            ),
        }
    }
}

/// Speculative rollback checkpoint for [`NormContState`] (integrated with `LocalUndoLog`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NormContCheckpoint {
    pub goals_len: usize,
    pub tracked_infers_len: usize,
    pub residuals_len: usize,
    pub next_call_site: u32,
    pub next_epoch: u32,
}

/// Unit-local `GoalQueue` + `WaitTicket` scheduler (100% private to one `UnitElab`).
#[derive(Clone, Debug)]
pub struct GoalQueue {
    goals: Vec<DeferredGoal>,
    /// Monotonic generation per watched [`WaitKey`] (used for lossless wait registration).
    generations: FxHashMap<WaitKey, u64>,
    /// Active watchers `(goal_id, epoch)` registered on each [`WaitKey`].
    watchers: FxHashMap<WaitKey, SmallVec<[(GoalId, u32); 4]>>,
    /// Keys whose producer has failed (propagated immediately to watchers).
    failed_producers: FxHashMap<WaitKey, DiagId>,
    /// Resolved unit-local semantic values published for `TypeInputSlot` / `LocalSlot` / `Custom`.
    resolved_values: FxHashMap<WaitKey, TermId>,
    /// Deterministic min-heap ordered by `(source_order, goal_id, epoch)`.
    ready_heap: BinaryHeap<Reverse<(u32, u32, u32)>>,
    next_epoch: u32,
    pub max_steps: u32,
    pub steps_executed: u32,
}

impl Default for GoalQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl GoalQueue {
    pub fn new() -> Self {
        Self {
            goals: Vec::new(),
            generations: FxHashMap::default(),
            watchers: FxHashMap::default(),
            failed_producers: FxHashMap::default(),
            resolved_values: FxHashMap::default(),
            ready_heap: BinaryHeap::new(),
            next_epoch: 1,
            max_steps: DEFAULT_MAX_GOAL_STEPS,
            steps_executed: 0,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.goals.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.goals.is_empty()
    }

    #[inline]
    pub fn has_live_goals(&self) -> bool {
        self.goals.iter().any(DeferredGoal::is_live)
    }

    #[inline]
    pub fn live_goal_count(&self) -> usize {
        self.goals.iter().filter(|g| g.is_live()).count()
    }

    #[inline]
    pub fn goal(&self, id: GoalId) -> Option<&DeferredGoal> {
        self.goals.get(id.index())
    }

    #[inline]
    pub fn goal_mut(&mut self, id: GoalId) -> Option<&mut DeferredGoal> {
        self.goals.get_mut(id.index())
    }

    #[inline]
    pub fn goals(&self) -> &[DeferredGoal] {
        &self.goals
    }

    /// Observe the current monotonic generation of `key` BEFORE registering a waiter
    /// (`local-dependencies.md`: "观察时保存依赖的身份和版本").
    #[inline]
    pub fn observe_generation(&self, key: WaitKey) -> u64 {
        self.generations.get(&key).copied().unwrap_or(0)
    }

    /// Look up a resolved value previously published for `key`.
    #[inline]
    pub fn resolved_value(&self, key: WaitKey) -> Option<TermId> {
        self.resolved_values.get(&key).copied()
    }

    /// Look up whether the producer of `key` has already failed.
    #[inline]
    pub fn failed_producer(&self, key: WaitKey) -> Option<DiagId> {
        self.failed_producers.get(&key).copied()
    }

    /// Iterate all `MetaId`s currently watched by at least one live [`DeferredGoal`].
    pub fn watched_metas(&self) -> SmallVec<[MetaId; 8]> {
        let mut out = SmallVec::new();
        for (&key, list) in &self.watchers {
            if let WaitKey::InferVar(meta) = key {
                if list.iter().any(|&(gid, ep)| {
                    self.goals
                        .get(gid.index())
                        .is_some_and(|g| g.is_live() && g.epoch == ep)
                }) {
                    out.push(meta);
                }
            }
        }
        out
    }

    /// Spawn a new deferred goal in `Ready` state (not yet parked on any wait key).
    pub fn spawn_goal(
        &mut self,
        source_order: u32,
        span: SourceSpan,
        produces: SmallVec<[WaitKey; 2]>,
        kind: DeferredGoalKind,
    ) -> GoalId {
        let id = GoalId(self.goals.len() as u32);
        let epoch = self.next_epoch;
        self.next_epoch = self.next_epoch.wrapping_add(1).max(1);
        self.goals.push(DeferredGoal {
            id,
            epoch,
            source_order,
            span,
            state: GoalState::Ready,
            in_ready_queue: true,
            waiting_on: SmallVec::new(),
            produces,
            kind,
        });
        self.ready_heap.push(Reverse((source_order, id.0, epoch)));
        id
    }

    /// Spawn a goal that starts immediately parked on `(key, observed_generation)`.
    pub fn spawn_parked(
        &mut self,
        source_order: u32,
        span: SourceSpan,
        produces: SmallVec<[WaitKey; 2]>,
        key: WaitKey,
        observed_generation: u64,
        kind: DeferredGoalKind,
    ) -> (GoalId, WaitTicket) {
        let id = GoalId(self.goals.len() as u32);
        let epoch = self.next_epoch;
        self.next_epoch = self.next_epoch.wrapping_add(1).max(1);
        self.goals.push(DeferredGoal {
            id,
            epoch,
            source_order,
            span,
            state: GoalState::Waiting,
            in_ready_queue: false,
            waiting_on: SmallVec::new(),
            produces,
            kind,
        });
        let ticket = self.park_on(id, key, observed_generation);
        (id, ticket)
    }

    /// Spawn a goal that starts immediately parked on multiple `(key, observed_generation)` keys.
    pub fn spawn_parked_many(
        &mut self,
        source_order: u32,
        span: SourceSpan,
        produces: SmallVec<[WaitKey; 2]>,
        keys: &[(WaitKey, u64)],
        kind: DeferredGoalKind,
    ) -> (GoalId, SmallVec<[WaitTicket; 4]>) {
        let id = GoalId(self.goals.len() as u32);
        let epoch = self.next_epoch;
        self.next_epoch = self.next_epoch.wrapping_add(1).max(1);
        self.goals.push(DeferredGoal {
            id,
            epoch,
            source_order,
            span,
            state: GoalState::Waiting,
            in_ready_queue: false,
            waiting_on: SmallVec::new(),
            produces,
            kind,
        });
        let tickets = self.park_on_many(id, keys);
        (id, tickets)
    }

    /// Losslessly park `goal` on `key` using the generation observed prior to registration.
    ///
    /// If `key`'s generation has ALREADY changed since `observed_generation` (or its producer
    /// already failed), `goal` is immediately enqueued on the ready queue so NO wakeup is ever lost!
    pub fn park_on(&mut self, goal: GoalId, key: WaitKey, observed_generation: u64) -> WaitTicket {
        let (epoch, source_order) = {
            let g = &mut self.goals[goal.index()];
            if matches!(
                g.state,
                GoalState::Completed | GoalState::Failed(_) | GoalState::Cancelled
            ) {
                return WaitTicket {
                    goal,
                    epoch: g.epoch,
                    key,
                    observed_generation,
                };
            }
            if g.state == GoalState::Ready {
                if g.in_ready_queue {
                    // Invalidate any stale un-popped ready_heap entry before transitioning to Waiting.
                    g.epoch = self.next_epoch;
                    self.next_epoch = self.next_epoch.wrapping_add(1).max(1);
                    g.in_ready_queue = false;
                }
                g.state = GoalState::Waiting;
            }
            if !g.waiting_on.contains(&key) {
                g.waiting_on.push(key);
            }
            (g.epoch, g.source_order)
        };

        let entry = self.watchers.entry(key).or_default();
        if !entry.contains(&(goal, epoch)) {
            entry.push((goal, epoch));
        }

        // Lossless re-check: if `key` already progressed or failed between observation and park,
        // wake immediately!
        let cur_gen = self.observe_generation(key);
        if cur_gen != observed_generation || self.failed_producers.contains_key(&key) {
            self.enqueue_ready(goal, epoch, source_order);
        }

        WaitTicket {
            goal,
            epoch,
            key,
            observed_generation,
        }
    }

    /// Park `goal` on multiple `(key, observed_generation)` dependencies at once.
    pub fn park_on_many(
        &mut self,
        goal: GoalId,
        keys: &[(WaitKey, u64)],
    ) -> SmallVec<[WaitTicket; 4]> {
        let mut tickets = SmallVec::with_capacity(keys.len());
        for &(k, gen_obs) in keys {
            tickets.push(self.park_on(goal, k, gen_obs));
        }
        tickets
    }

    /// Enqueue `goal` into `ready_heap` with deduplication by `in_ready_queue` and `epoch`.
    fn enqueue_ready(&mut self, goal: GoalId, epoch: u32, source_order: u32) {
        let Some(g) = self.goals.get_mut(goal.index()) else {
            return;
        };
        if g.epoch != epoch || !g.is_live() {
            return;
        }
        g.state = GoalState::Ready;
        if !g.in_ready_queue {
            g.in_ready_queue = true;
            self.ready_heap.push(Reverse((source_order, goal.0, epoch)));
        }
    }

    /// Notify the queue that `key` has progressed (e.g. an `InferVar` was unified or a sibling
    /// type-input was resolved). Bumps `key`'s generation and wakes all valid registered watchers.
    pub fn notify_key_updated(&mut self, key: WaitKey) {
        let gen_slot = self.generations.entry(key).or_insert(0);
        *gen_slot = gen_slot.saturating_add(1);

        let Some(waiters) = self.watchers.remove(&key) else {
            return;
        };
        for (gid, epoch) in waiters {
            if let Some(g) = self.goals.get(gid.index()) {
                if g.epoch == epoch && g.is_live() {
                    let order = g.source_order;
                    self.enqueue_ready(gid, epoch, order);
                }
            }
        }
    }

    /// Publish a resolved unit-local `TermId` for `key` and wake all watchers.
    pub fn publish_value(&mut self, key: WaitKey, term: TermId) {
        self.resolved_values.insert(key, term);
        self.notify_key_updated(key);
    }

    /// Migrate watchers when union-find merges `from` into `into` (`local-dependencies.md`:
    /// "Union-find 合并必须迁移或等价转发观察关系"), waking watchers whose observed key changed.
    pub fn forward_meta_watcher(&mut self, from: MetaId, into: MetaId) {
        if from == into {
            return;
        }
        let from_key = WaitKey::InferVar(from);
        let into_key = WaitKey::InferVar(into);

        // Bump `from_key`'s generation so any concurrent observer sees the merge.
        let gen_from = self.generations.entry(from_key).or_insert(0);
        *gen_from = gen_from.saturating_add(1);

        let Some(waiters) = self.watchers.remove(&from_key) else {
            return;
        };
        let into_failed = self.failed_producers.contains_key(&into_key);
        let into_gen = self.observe_generation(into_key);
        for (gid, epoch) in waiters {
            if let Some(g) = self.goals.get_mut(gid.index()) {
                if g.epoch != epoch || !g.is_live() {
                    continue;
                }
                // Rewrite `from_key` -> `into_key` in the goal's `waiting_on` list.
                for wk in &mut g.waiting_on {
                    if *wk == from_key {
                        *wk = into_key;
                    }
                }
                let order = g.source_order;
                let dest = self.watchers.entry(into_key).or_default();
                if !dest.contains(&(gid, epoch)) {
                    dest.push((gid, epoch));
                }
                // If `into_key` already has progress or failed, wake immediately!
                if into_gen > 0 || into_failed {
                    self.enqueue_ready(gid, epoch, order);
                }
            }
        }
    }

    /// Record that the producer of `key` failed with `diag` and wake all watchers immediately
    /// so they propagate the root failure instead of stalling (`local-dependencies.md`).
    pub fn notify_producer_failed(&mut self, key: WaitKey, diag: DiagId) {
        self.failed_producers.insert(key, diag);
        self.notify_key_updated(key);
    }

    /// Pop the next live ready goal in deterministic `(source_order, goal_id)` order.
    pub fn pop_ready(&mut self) -> Option<GoalId> {
        while let Some(Reverse((_, raw_id, epoch))) = self.ready_heap.pop() {
            let gid = GoalId(raw_id);
            let Some(g) = self.goals.get_mut(gid.index()) else {
                continue;
            };
            if g.epoch != epoch || g.state != GoalState::Ready {
                continue;
            }
            g.in_ready_queue = false;
            return Some(gid);
        }
        None
    }

    /// Pop the next live ready goal satisfying `pred` in deterministic `(source_order, goal_id)`
    /// order, leaving non-matching ready goals untouched for their owning nested call site.
    pub fn pop_ready_matching(
        &mut self,
        mut pred: impl FnMut(&DeferredGoal) -> bool,
    ) -> Option<GoalId> {
        let mut skipped: SmallVec<[Reverse<(u32, u32, u32)>; 4]> = SmallVec::new();
        let mut found = None;
        while let Some(entry @ Reverse((_, raw_id, epoch))) = self.ready_heap.pop() {
            let gid = GoalId(raw_id);
            let Some(g) = self.goals.get(gid.index()) else {
                continue;
            };
            if g.epoch != epoch || g.state != GoalState::Ready {
                continue;
            }
            if pred(g) {
                self.goals[gid.index()].in_ready_queue = false;
                found = Some(gid);
                break;
            }
            skipped.push(entry);
        }
        for s in skipped {
            self.ready_heap.push(s);
        }
        found
    }

    /// Mark `goal` completed, clear its wait registrations, and notify every `produces` key.
    pub fn mark_completed(&mut self, goal: GoalId) {
        let produces = {
            let Some(g) = self.goals.get_mut(goal.index()) else {
                return;
            };
            g.state = GoalState::Completed;
            g.in_ready_queue = false;
            g.waiting_on.clear();
            g.produces.clone()
        };
        for key in produces {
            self.notify_key_updated(key);
        }
    }

    /// Mark `goal` failed, clear its wait registrations, and propagate producer failure if `diag`
    /// is provided.
    pub fn mark_failed(&mut self, goal: GoalId, diag: Option<DiagId>) {
        let produces = {
            let Some(g) = self.goals.get_mut(goal.index()) else {
                return;
            };
            g.state = GoalState::Failed(diag);
            g.in_ready_queue = false;
            g.waiting_on.clear();
            g.produces.clone()
        };
        if let Some(d) = diag {
            for key in produces {
                self.notify_producer_failed(key, d);
            }
        }
    }

    /// Cancel `goal` cleanly (stale tickets with its old epoch will be ignored).
    pub fn cancel_goal(&mut self, goal: GoalId) {
        if let Some(g) = self.goals.get_mut(goal.index()) {
            g.state = GoalState::Cancelled;
            g.in_ready_queue = false;
            g.waiting_on.clear();
        }
    }

    /// Drive all ready goals to fixed-point using `step_fn`, respecting `self.max_steps`.
    ///
    /// Returns `Ok(steps_run)` if the ready queue drained within budget, or `Err(BudgetExhausted)`
    /// if the wakeup limit was exceeded (guaranteed zero infinite loops!).
    pub fn drive_ready<F>(&mut self, mut step_fn: F) -> Result<u32, GoalStallReason>
    where
        F: FnMut(&mut Self, GoalId) -> GoalStepAction,
    {
        let mut run = 0u32;
        while let Some(gid) = self.pop_ready() {
            if self.steps_executed >= self.max_steps {
                let span = self
                    .goals
                    .get(gid.index())
                    .map_or(SourceSpan::DUMMY, |g| g.span);
                return Err(GoalStallReason::BudgetExhausted {
                    steps: self.steps_executed,
                    remaining_goals: self.live_goal_count(),
                    span,
                });
            }
            self.steps_executed = self.steps_executed.saturating_add(1);
            run = run.saturating_add(1);

            // Clear `waiting_on` before re-running so the goal re-registers only live blockers.
            if let Some(g) = self.goals.get_mut(gid.index()) {
                g.waiting_on.clear();
            }

            match step_fn(self, gid) {
                GoalStepAction::Complete => self.mark_completed(gid),
                GoalStepAction::CompleteWithValue { key, term } => {
                    self.publish_value(key, term);
                    self.mark_completed(gid);
                }
                GoalStepAction::Repark(keys) => {
                    if keys.is_empty() {
                        // Re-parked with no blockers -> mark waiting without keys so stall check catches it.
                        if let Some(g) = self.goals.get_mut(gid.index()) {
                            g.state = GoalState::Waiting;
                        }
                    } else {
                        self.park_on_many(gid, &keys);
                    }
                }
                GoalStepAction::Fail(diag) => self.mark_failed(gid, diag),
            }
        }
        Ok(run)
    }

    /// Classify all remaining live (waiting/stalled) goals into structured [`GoalStallReason`]s:
    /// 1. Producer failures take precedence (preventing cascading "type unknown" noise).
    /// 2. Exact local dependency cycles across `goal -> waiting_on -> producer_of(key)` are
    ///    detected via deterministic DFS.
    /// 3. Remaining goals with no active producer are reported as `UnderConstrained`.
    pub fn diagnose_stalls(&self) -> Vec<GoalStallReason> {
        let mut stalls = Vec::new();
        let mut live_ids: Vec<GoalId> = self
            .goals
            .iter()
            .filter(|g| g.is_live())
            .map(|g| g.id)
            .collect();
        if live_ids.is_empty() {
            return stalls;
        }
        live_ids.sort_by_key(|id| (self.goals[id.index()].source_order, id.0));

        // Map each key -> live goal(s) that produce it for cycle detection.
        let mut producers_of: FxHashMap<WaitKey, SmallVec<[GoalId; 2]>> = FxHashMap::default();
        for &gid in &live_ids {
            for &pk in &self.goals[gid.index()].produces {
                producers_of.entry(pk).or_default().push(gid);
            }
        }

        let mut reported: FxHashSet<GoalId> = FxHashSet::default();

        // Pass 1: Producer failures.
        for &gid in &live_ids {
            let g = &self.goals[gid.index()];
            for &wk in &g.waiting_on {
                if let Some(&diag) = self.failed_producers.get(&wk) {
                    stalls.push(GoalStallReason::ProducerFailed {
                        goal: gid,
                        key: wk,
                        producer_diag: diag,
                        span: g.span,
                    });
                    reported.insert(gid);
                    break;
                }
            }
        }

        // Pass 2: Exact cycle detection among remaining live goals.
        let mut visit_state: FxHashMap<GoalId, u8> = FxHashMap::default(); // 1 = on stack, 2 = done
        let mut path_goals: Vec<GoalId> = Vec::new();
        let mut path_keys: Vec<WaitKey> = Vec::new();

        for &start in &live_ids {
            if reported.contains(&start) || visit_state.get(&start).copied().unwrap_or(0) != 0 {
                continue;
            }
            if let Some((cyc_goals, cyc_keys)) = self.dfs_find_cycle(
                start,
                &producers_of,
                &reported,
                &mut visit_state,
                &mut path_goals,
                &mut path_keys,
            ) {
                let span = cyc_goals
                    .first()
                    .map_or(SourceSpan::DUMMY, |g| self.goals[g.index()].span);
                for &cg in &cyc_goals {
                    reported.insert(cg);
                }
                stalls.push(GoalStallReason::LocalCycle {
                    cycle_goals: cyc_goals,
                    cycle_keys: cyc_keys,
                    span,
                });
            }
        }

        // Pass 3: Genuinely under-constrained goals.
        for &gid in &live_ids {
            if reported.contains(&gid) {
                continue;
            }
            let g = &self.goals[gid.index()];
            stalls.push(GoalStallReason::UnderConstrained {
                goal: gid,
                waiting_on: g.waiting_on.to_vec(),
                span: g.span,
            });
        }

        stalls
    }

    fn dfs_find_cycle(
        &self,
        node: GoalId,
        producers_of: &FxHashMap<WaitKey, SmallVec<[GoalId; 2]>>,
        reported: &FxHashSet<GoalId>,
        visit_state: &mut FxHashMap<GoalId, u8>,
        path_goals: &mut Vec<GoalId>,
        path_keys: &mut Vec<WaitKey>,
    ) -> Option<(Vec<GoalId>, Vec<WaitKey>)> {
        visit_state.insert(node, 1);
        path_goals.push(node);

        let g = &self.goals[node.index()];
        for &wk in &g.waiting_on {
            if let Some(prods) = producers_of.get(&wk) {
                for &next in prods {
                    if reported.contains(&next) {
                        continue;
                    }
                    let st = visit_state.get(&next).copied().unwrap_or(0);
                    if st == 1 {
                        // Found a cycle starting at `next`!
                        let pos = path_goals.iter().position(|&x| x == next).unwrap_or(0);
                        let mut cyc_goals = path_goals[pos..].to_vec();
                        cyc_goals.push(next);
                        let mut cyc_keys = path_keys[pos..].to_vec();
                        cyc_keys.push(wk);
                        path_goals.pop();
                        visit_state.insert(node, 2);
                        return Some((cyc_goals, cyc_keys));
                    } else if st == 0 {
                        path_keys.push(wk);
                        if let Some(found) = self.dfs_find_cycle(
                            next,
                            producers_of,
                            reported,
                            visit_state,
                            path_goals,
                            path_keys,
                        ) {
                            path_keys.pop();
                            path_goals.pop();
                            visit_state.insert(node, 2);
                            return Some(found);
                        }
                        path_keys.pop();
                    }
                }
            }
        }

        path_goals.pop();
        visit_state.insert(node, 2);
        None
    }

    /// Truncate goals spawned after `goals_len` during speculative rollback (`LocalUndoLog`).
    pub fn rollback(&mut self, goals_len: usize, next_epoch: u32) {
        if self.goals.len() > goals_len {
            for g in &mut self.goals[goals_len..] {
                g.state = GoalState::Cancelled;
            }
            self.goals.truncate(goals_len);
            // Prune watcher entries pointing past `goals_len`.
            for list in self.watchers.values_mut() {
                list.retain(|(gid, _)| gid.index() < goals_len);
            }
            self.watchers.retain(|_, list| !list.is_empty());
        }
        self.next_epoch = next_epoch;
    }
}

// ── Ordinary vs Loose / Defer Residual Validation ───────────────────────────

/// Residual validation discipline at the [`crate::unit_elab::UnitElab`] freeze boundary
/// (`docs/compilation/staging-and-freezing.md`, `docs/comptime/normalization-and-instantiation.md`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ResidualMode {
    /// Strict ordinary normalization (`fn`, `const`, `static`, runtime bodies):
    /// - ZERO active `InferVar`s (`MetaId`)
    /// - ZERO unresolved `WaitTicket`s / stalled goals
    /// - ZERO un-frozen loose residuals or unjustified un-reduced splices
    Ordinary,
    /// Loose checking context (`comptime fn`, `comptime { ... }`, `derive fn`):
    /// - Still forbids active `InferVar`s and stalled `WaitTicket`s from escaping
    /// - Permits symbolic loose obligations and staged CMTT fragments over stable binders
    Loose,
    /// Explicit `defer` / open-generic template / `BodyFragment` staging context:
    /// - Still forbids active `InferVar`s and stalled `WaitTicket`s from escaping
    /// - Permits legally justified deferred residuals over stable `Rigid` / `Bound` / `Hole` binders
    /// - Still rejects unjustified `LooseObligation`s (`defer` does not downgrade `ordinary` to `loose`)
    Defer,
}

impl fmt::Display for ResidualMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ordinary => f.write_str("ordinary"),
            Self::Loose => f.write_str("loose"),
            Self::Defer => f.write_str("defer"),
        }
    }
}

/// Classification of a residual computation retained in a unit during normalization.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DeferredResidualKind {
    /// Explicit `defer expr` residual preserved for instantiation.
    DeferExpr,
    /// Staged CMTT `quote { ... }` / `BodyFragment` residual.
    QuoteFragment,
    /// Open-generic `OpenDef` / `OpenInstance` template residual carrying stable rigid/hole binders.
    OpenGenericTemplate,
    /// Parametric `DeferredErrorResult` (e.g. `!DecideAllocErr(allocator) T` referencing rigid/hole).
    ParametricDeferredError,
    /// Unchecked loose obligation or deferred comptime evaluation only valid under `loose` rules.
    LooseObligation,
    /// Un-spliced `Op::SpliceExpr` residual.
    UnreducedSplice,
}

impl fmt::Display for DeferredResidualKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DeferExpr => f.write_str("defer-expr"),
            Self::QuoteFragment => f.write_str("quote-fragment"),
            Self::OpenGenericTemplate => f.write_str("open-generic-template"),
            Self::ParametricDeferredError => f.write_str("parametric-deferred-error"),
            Self::LooseObligation => f.write_str("loose-obligation"),
            Self::UnreducedSplice => f.write_str("unreduced-splice"),
        }
    }
}

/// A deferred residual recorded during elaboration of a single `AnalUnit`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeferredResidual {
    pub kind: DeferredResidualKind,
    pub expr: Option<ExprId>,
    pub term: Option<TermId>,
    pub span: SourceSpan,
    pub detail: String,
}

/// Structured violation produced by freeze-boundary residual validation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResidualViolation {
    /// An unresolved `MetaId` survived to the unit freeze boundary (FORBIDDEN in all modes!).
    ActiveInferVar {
        meta: MetaId,
        local: Option<LocalIdx>,
        span: SourceSpan,
    },
    /// A cyclic `MetaId` assignment was detected at the freeze boundary.
    CyclicInferVar {
        meta: MetaId,
        local: Option<LocalIdx>,
        span: SourceSpan,
    },
    /// A `GoalQueue` `WaitTicket` stalled without resolving (FORBIDDEN in all modes!).
    StalledGoal(GoalStallReason),
    /// A [`DeferredResidual`] is not permitted in the unit's [`ResidualMode`].
    IllegalResidual {
        mode: ResidualMode,
        kind: DeferredResidualKind,
        span: SourceSpan,
        detail: String,
    },
    /// A concrete (non-parametric) `DeferredErrorResult` escaped un-normalized into an `Ordinary` unit.
    UnnormalizedConcreteDeferredError {
        expr: Option<ExprId>,
        term: TermId,
        span: SourceSpan,
    },
}

impl ResidualViolation {
    pub fn span(&self) -> SourceSpan {
        match self {
            Self::ActiveInferVar { span, .. }
            | Self::CyclicInferVar { span, .. }
            | Self::IllegalResidual { span, .. }
            | Self::UnnormalizedConcreteDeferredError { span, .. } => *span,
            Self::StalledGoal(reason) => match reason {
                GoalStallReason::ProducerFailed { span, .. }
                | GoalStallReason::LocalCycle { span, .. }
                | GoalStallReason::UnderConstrained { span, .. }
                | GoalStallReason::BudgetExhausted { span, .. } => *span,
            },
        }
    }
}

impl fmt::Display for ResidualViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ActiveInferVar { meta, local, .. } => match local {
                Some(loc) => write!(
                    f,
                    "unresolved inference variable ?{} leaked into frozen local #{}",
                    meta.0, loc.0
                ),
                None => write!(
                    f,
                    "unresolved inference variable ?{} leaked past unit freeze boundary",
                    meta.0
                ),
            },
            Self::CyclicInferVar { meta, local, .. } => match local {
                Some(loc) => write!(
                    f,
                    "cyclic inference variable ?{} in frozen local #{}",
                    meta.0, loc.0
                ),
                None => write!(
                    f,
                    "cyclic inference variable ?{} at unit freeze boundary",
                    meta.0
                ),
            },
            Self::StalledGoal(reason) => write!(f, "{reason}"),
            Self::IllegalResidual {
                mode, kind, detail, ..
            } => write!(
                f,
                "illegal {kind} residual cannot escape {mode} freeze boundary: {detail}"
            ),
            Self::UnnormalizedConcreteDeferredError { term, .. } => write!(
                f,
                "unnormalized concrete DeferredErrorResult (term #{}) leaked into ordinary unit",
                term.0
            ),
        }
    }
}

/// Complete unit-local normalization continuation & residual tracking state owned by `UnitElab`.
#[derive(Clone, Debug)]
pub struct NormContState {
    pub queue: GoalQueue,
    /// Active inference terms explicitly registered for freeze-boundary verification.
    pub tracked_infers: Vec<(InferTermId, SourceSpan)>,
    /// Deferred/staged residuals encountered in this unit for `ResidualMode` validation.
    pub residuals: Vec<DeferredResidual>,
    /// Monotonic unit-local call-site ID generator for `WaitKey::TypeInputSlot`.
    next_call_site: u32,
}

impl Default for NormContState {
    fn default() -> Self {
        Self::new()
    }
}

impl NormContState {
    pub fn new() -> Self {
        Self {
            queue: GoalQueue::new(),
            tracked_infers: Vec::new(),
            residuals: Vec::new(),
            next_call_site: 1,
        }
    }

    #[inline]
    pub fn alloc_call_site(&mut self) -> u32 {
        let id = self.next_call_site;
        self.next_call_site = self.next_call_site.saturating_add(1);
        id
    }

    #[inline]
    pub fn track_infer_term(&mut self, term: InferTermId, span: SourceSpan) {
        self.tracked_infers.push((term, span));
    }

    #[inline]
    pub fn record_residual(&mut self, residual: DeferredResidual) {
        self.residuals.push(residual);
    }

    #[inline]
    pub fn checkpoint(&self) -> NormContCheckpoint {
        NormContCheckpoint {
            goals_len: self.queue.len(),
            tracked_infers_len: self.tracked_infers.len(),
            residuals_len: self.residuals.len(),
            next_call_site: self.next_call_site,
            next_epoch: self.queue.next_epoch,
        }
    }

    #[inline]
    pub fn rollback(&mut self, cp: NormContCheckpoint) {
        self.queue.rollback(cp.goals_len, cp.next_epoch);
        self.tracked_infers.truncate(cp.tracked_infers_len);
        self.residuals.truncate(cp.residuals_len);
        self.next_call_site = cp.next_call_site;
    }

    /// Validate all recorded residuals against `mode` (`Ordinary` vs `Loose` vs `Defer`).
    pub fn validate_residuals(
        &self,
        pool: &SemanticPool,
        mode: ResidualMode,
        has_parametric_binders: bool,
        violations: &mut Vec<ResidualViolation>,
    ) {
        for res in &self.residuals {
            match res.kind {
                DeferredResidualKind::QuoteFragment => {
                    // CMTT `quote` fragments are self-contained values once frozen (metas checked separately).
                }
                DeferredResidualKind::ParametricDeferredError => {
                    if mode == ResidualMode::Ordinary {
                        if let Some(term) = res.term {
                            if !term_contains_symbolic_binder(pool, term, 0) {
                                violations.push(
                                    ResidualViolation::UnnormalizedConcreteDeferredError {
                                        expr: res.expr,
                                        term,
                                        span: res.span,
                                    },
                                );
                            }
                        }
                    }
                }
                DeferredResidualKind::DeferExpr => match mode {
                    ResidualMode::Loose | ResidualMode::Defer => {}
                    ResidualMode::Ordinary => {
                        if !has_parametric_binders {
                            violations.push(ResidualViolation::IllegalResidual {
                                mode,
                                kind: res.kind,
                                span: res.span,
                                detail: res.detail.clone(),
                            });
                        }
                    }
                },
                DeferredResidualKind::OpenGenericTemplate => match mode {
                    ResidualMode::Loose | ResidualMode::Defer => {}
                    ResidualMode::Ordinary => {
                        if !has_parametric_binders {
                            violations.push(ResidualViolation::IllegalResidual {
                                mode,
                                kind: res.kind,
                                span: res.span,
                                detail: res.detail.clone(),
                            });
                        }
                    }
                },
                DeferredResidualKind::UnreducedSplice => match mode {
                    ResidualMode::Loose | ResidualMode::Defer => {}
                    ResidualMode::Ordinary => {
                        if !has_parametric_binders {
                            violations.push(ResidualViolation::IllegalResidual {
                                mode,
                                kind: res.kind,
                                span: res.span,
                                detail: res.detail.clone(),
                            });
                        }
                    }
                },
                DeferredResidualKind::LooseObligation => match mode {
                    ResidualMode::Loose => {}
                    ResidualMode::Ordinary | ResidualMode::Defer => {
                        // `defer` never downgrades `ordinary` checking to `loose`!
                        violations.push(ResidualViolation::IllegalResidual {
                            mode,
                            kind: res.kind,
                            span: res.span,
                            detail: res.detail.clone(),
                        });
                    }
                },
            }
        }
    }
}

/// Returns `true` iff `term` contains a stable symbolic binder (`Rigid`, `Bound`, or `Hole`)
/// that justifies retaining a parametric residual across unit freeze.
pub fn term_contains_symbolic_binder(pool: &SemanticPool, term: TermId, depth: usize) -> bool {
    if depth > 48 || term.0 == u32::MAX {
        return false;
    }
    match pool.view(term) {
        TermData::Rigid { .. } | TermData::Bound { .. } | TermData::Hole { .. } => true,
        TermData::Optional(inner)
        | TermData::Pointer(inner)
        | TermData::Lift(inner)
        | TermData::ComptimeFunction(inner)
        | TermData::UnsafeFunction(inner)
        | TermData::PureFunction(inner)
        | TermData::AbiFunction { inner, .. }
        | TermData::NormalFormFunction { inner, .. } => {
            term_contains_symbolic_binder(pool, inner, depth + 1)
        }
        TermData::Nominal { args, .. }
        | TermData::NormalForm { args, .. }
        | TermData::TraitObject { args, .. } => args
            .iter()
            .any(|&a| term_contains_symbolic_binder(pool, a, depth + 1)),
        TermData::ComptimeCall {
            ty,
            type_args,
            args,
            ..
        } => {
            term_contains_symbolic_binder(pool, ty, depth + 1)
                || type_args
                    .iter()
                    .any(|&a| term_contains_symbolic_binder(pool, a, depth + 1))
                || args
                    .iter()
                    .any(|&a| term_contains_symbolic_binder(pool, a, depth + 1))
        }
        TermData::Tuple(elems) => elems
            .iter()
            .any(|&e| term_contains_symbolic_binder(pool, e, depth + 1)),
        TermData::ErrorResult { errors, result } => {
            term_contains_symbolic_binder(pool, result, depth + 1)
                || errors
                    .iter()
                    .any(|&e| term_contains_symbolic_binder(pool, e, depth + 1))
        }
        TermData::DeferredErrorResult { errors, result } => {
            term_contains_symbolic_binder(pool, errors, depth + 1)
                || term_contains_symbolic_binder(pool, result, depth + 1)
        }
        TermData::Computation { effects, result } => {
            term_contains_symbolic_binder(pool, result, depth + 1)
                || effects.iter().any(|op| {
                    op.args
                        .iter()
                        .any(|&a| term_contains_symbolic_binder(pool, a, depth + 1))
                })
        }
        TermData::Function { params, result } => {
            term_contains_symbolic_binder(pool, result, depth + 1)
                || params
                    .iter()
                    .any(|p| term_contains_symbolic_binder(pool, p.ty, depth + 1))
        }
        TermData::Closure {
            environment,
            signature,
        } => {
            term_contains_symbolic_binder(pool, signature, depth + 1)
                || environment
                    .iter()
                    .any(|&e| term_contains_symbolic_binder(pool, e, depth + 1))
        }
        TermData::ContextualClosure { context, signature } => {
            term_contains_symbolic_binder(pool, context, depth + 1)
                || term_contains_symbolic_binder(pool, signature, depth + 1)
        }
        TermData::Record(fields) => fields
            .iter()
            .any(|&(_, t)| term_contains_symbolic_binder(pool, t, depth + 1)),
        TermData::CodeExpr { context, result } => {
            term_contains_symbolic_binder(pool, result, depth + 1)
                || context
                    .iter()
                    .any(|&(_, t)| term_contains_symbolic_binder(pool, t, depth + 1))
        }
        TermData::CodePattern {
            context, subject, ..
        } => {
            term_contains_symbolic_binder(pool, subject, depth + 1)
                || context
                    .iter()
                    .any(|&(_, t)| term_contains_symbolic_binder(pool, t, depth + 1))
        }
        _ => false,
    }
}
