//! Push-Pull Hybrid Incremental Query Engine with Early Cutoff and Sharded Slot Keys.
//!
//! Architecture (see `docs/compilation/incremental-architecture.md`):
//! - **Push phase**: [`PushPullEngine::mark_input_changed`] / [`PushPullEngine::push_dirty`]
//!   marks the mutated root [`NodeState::Dirty`] and propagates lightweight
//!   [`NodeState::MaybeDirty`] marks strictly along reverse dependency edges without
//!   executing any provider computation.
//! - **Pull phase + Early Cutoff**: [`PushPullEngine::get_or_verify`] /
//!   [`PushPullEngine::get`] returns cached [`NodeState::Clean`] results immediately;
//!   for [`NodeState::MaybeDirty`] nodes it verifies recorded dependencies in evaluation
//!   order and flips the node back to [`NodeState::Clean`] with zero recomputation
//!   whenever all observed dependency fingerprints match (**Early Cutoff**).
//! - **Sharded slot keys** ([`SlotKey`]): fine-grained dependency boundaries including
//!   `ExportSlot`, `NegativeExportSlot` (negative dependencies for `use M.*`),
//!   `ExportedTraits`, `ImplSlot`, `BlanketList`, `BuildConfigKey`, `ItemHeader`,
//!   `ItemBody`, `MacroClosure`, and `Custom(DepNode)`.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::ThreadId;

use crate::QueryFailure;
use crate::cycle::CycleError;
use crate::dep::DepNode;
use crate::fingerprint::{
    Fingerprint, fingerprint_bytes, format_fingerprint_hex, write_escaped_str,
};
use crate::stack::{ActiveQuery, QueryDesc};

fn absent_slot_fingerprint() -> Fingerprint {
    static FP: OnceLock<Fingerprint> = OnceLock::new();
    *FP.get_or_init(|| fingerprint_bytes(b"flurry:query:slot-absent:v1"))
}

fn negative_export_absent_fingerprint() -> Fingerprint {
    static FP: OnceLock<Fingerprint> = OnceLock::new();
    *FP.get_or_init(|| fingerprint_bytes(b"flurry:query:negative-export:absent:v1"))
}

fn negative_export_present_fingerprint() -> Fingerprint {
    static FP: OnceLock<Fingerprint> = OnceLock::new();
    *FP.get_or_init(|| fingerprint_bytes(b"flurry:query:negative-export:present:v1"))
}

/// Lifecycle state of a node in the Push-Pull incremental dependency graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NodeState {
    /// Cached value and fingerprint are known up to date.
    Clean,
    /// An upstream dependency may have changed; pull verification may still
    /// flip this node back to [`NodeState::Clean`] via Early Cutoff.
    MaybeDirty,
    /// Node must be recomputed before its value/fingerprint can be trusted.
    Dirty,
}

impl fmt::Display for NodeState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Clean => "clean",
            Self::MaybeDirty => "maybe-dirty",
            Self::Dirty => "dirty",
        })
    }
}

/// Fine-grained sharded dependency keys for Flurry's five-stage incremental funnel.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SlotKey {
    /// Point-to-point export slot for a single symbol in a module.
    ExportSlot { module: u64, name: String },
    /// Negative dependency asserting that `ExportSlot(module, name)` is absent.
    /// Remains [`NodeState::Clean`] (or triggers Early Cutoff) as long as the
    /// corresponding `ExportSlot` stays absent.
    NegativeExportSlot { module: u64, name: String },
    /// Sharded set of exported trait declarations in a module, isolated from
    /// ordinary value/type exports.
    ExportedTraits { module: u64 },
    /// Double-keyed anonymous implementation slot `(TraitID, TypeHeadID)`.
    ImplSlot { trait_id: u64, type_head_id: u64 },
    /// Blanket implementation list for a trait (`BlanketList(TraitID)`).
    BlanketList { trait_id: u64 },
    /// Single tracked `build.*` configuration key read during compilation.
    BuildConfigKey { package: u64, key: String },
    /// Top-level item header fingerprint (Stage 4/5 interface boundary).
    ItemHeader { def_id: u64 },
    /// Top-level item body fingerprint (opaque vs transparent body boundary).
    ItemBody { def_id: u64 },
    /// Single constructive macro + transitive dependency closure fingerprint.
    MacroClosure { macro_id: u64 },
    /// Generic caller-defined dependency key.
    Custom(DepNode),
}

impl SlotKey {
    pub fn query_name(&self) -> &'static str {
        match self {
            Self::ExportSlot { .. } => "export_slot",
            Self::NegativeExportSlot { .. } => "negative_export_slot",
            Self::ExportedTraits { .. } => "exported_traits",
            Self::ImplSlot { .. } => "impl_slot",
            Self::BlanketList { .. } => "blanket_list",
            Self::BuildConfigKey { .. } => "build_config_key",
            Self::ItemHeader { .. } => "item_header",
            Self::ItemBody { .. } => "item_body",
            Self::MacroClosure { .. } => "macro_closure",
            Self::Custom(node) => node.query,
        }
    }

    fn to_active_query(&self) -> ActiveQuery {
        ActiveQuery {
            desc: QueryDesc::new(self.query_name()),
            key: self.to_string(),
        }
    }
}

impl fmt::Display for SlotKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ExportSlot { module, name } => {
                write!(f, "(export-slot {module} ")?;
                write_escaped_str(f, name)?;
                f.write_str(")")
            }
            Self::NegativeExportSlot { module, name } => {
                write!(f, "(negative-export-slot {module} ")?;
                write_escaped_str(f, name)?;
                f.write_str(")")
            }
            Self::ExportedTraits { module } => write!(f, "(exported-traits {module})"),
            Self::ImplSlot {
                trait_id,
                type_head_id,
            } => write!(f, "(impl-slot {trait_id} {type_head_id})"),
            Self::BlanketList { trait_id } => write!(f, "(blanket-list {trait_id})"),
            Self::BuildConfigKey { package, key } => {
                write!(f, "(build-config-key {package} ")?;
                write_escaped_str(f, key)?;
                f.write_str(")")
            }
            Self::ItemHeader { def_id } => write!(f, "(item-header {def_id})"),
            Self::ItemBody { def_id } => write!(f, "(item-body {def_id})"),
            Self::MacroClosure { macro_id } => write!(f, "(macro-closure {macro_id})"),
            Self::Custom(node) => {
                f.write_str("(custom (query ")?;
                write_escaped_str(f, node.query)?;
                f.write_str(") (key ")?;
                write_escaped_str(f, &node.key)?;
                f.write_str("))")
            }
        }
    }
}

/// Deterministic observability counters for Push-Pull incremental execution.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IncrementalStats {
    pub clean_hits: u64,
    pub early_cutoffs: u64,
    pub recomputations: u64,
    pub push_marked: u64,
}

impl fmt::Display for IncrementalStats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(incremental-stats (clean-hits {}) (early-cutoffs {}) (recomputations {}) (push-marked {}))",
            self.clean_hits, self.early_cutoffs, self.recomputations, self.push_marked
        )
    }
}

#[derive(Clone)]
struct ErasedValue {
    value: Arc<dyn Any + Send + Sync>,
    fingerprint: Fingerprint,
}

impl ErasedValue {
    fn new<T: Send + Sync + 'static>(value: T, fingerprint: Fingerprint) -> Self {
        Self {
            value: Arc::new(value),
            fingerprint,
        }
    }

    fn downcast_clone<T: Clone + Send + Sync + 'static>(&self) -> Option<T> {
        self.value.downcast_ref::<T>().cloned()
    }
}

type ErasedProvider =
    Arc<dyn Fn(&PushPullEngine, &SlotKey) -> Result<ErasedValue, QueryFailure> + Send + Sync>;

#[derive(Clone)]
struct NodeEntry {
    state: NodeState,
    cached: Option<ErasedValue>,
    /// True when the node explicitly represents an absent input/export slot.
    absent_marker: bool,
    /// Ordered forward dependencies `(dep_key, observed_output_fingerprint)`.
    deps: Vec<(SlotKey, Fingerprint)>,
    /// Reverse dependency edges (`consumers` that read this node).
    users: BTreeSet<SlotKey>,
    /// Monotonic counter incremented on every push/mutation to detect concurrent
    /// invalidation during lock-free verification.
    epoch: u64,
}

impl Default for NodeEntry {
    fn default() -> Self {
        Self {
            state: NodeState::Dirty,
            cached: None,
            absent_marker: false,
            deps: Vec::new(),
            users: BTreeSet::new(),
            epoch: 0,
        }
    }
}

impl NodeEntry {
    fn current_fingerprint(&self) -> Option<Fingerprint> {
        if let Some(cached) = &self.cached {
            Some(cached.fingerprint)
        } else if self.absent_marker {
            Some(absent_slot_fingerprint())
        } else {
            None
        }
    }
}

enum ActiveFrameMode {
    Verifying,
    Computing { deps: Vec<(SlotKey, Fingerprint)> },
}

struct ActiveFrame {
    key: SlotKey,
    mode: ActiveFrameMode,
}

#[derive(Default)]
struct GraphState {
    nodes: BTreeMap<SlotKey, NodeEntry>,
    providers: BTreeMap<SlotKey, ErasedProvider>,
    fallback_provider: Option<ErasedProvider>,
    active_stack: Vec<ActiveFrame>,
    stats: IncrementalStats,
}

impl GraphState {
    fn is_active(&self, key: &SlotKey) -> bool {
        self.active_stack.iter().any(|frame| &frame.key == key)
    }

    fn cycle_error(&self, reentrant: &SlotKey) -> QueryFailure {
        let mut frames: Vec<ActiveQuery> = self
            .active_stack
            .iter()
            .map(|frame| frame.key.to_active_query())
            .collect();
        frames.push(reentrant.to_active_query());
        QueryFailure::Cycle(CycleError { frames })
    }

    fn record_dep_in_active(&mut self, dep: SlotKey, fp: Fingerprint) {
        if let Some(frame) = self.active_stack.last_mut()
            && let ActiveFrameMode::Computing { deps } = &mut frame.mode
        {
            if let Some(existing) = deps.iter_mut().find(|(k, _)| k == &dep) {
                existing.1 = fp;
            } else {
                deps.push((dep, fp));
            }
        }
    }

    fn push_maybe_dirty_to_users(&mut self, root: &SlotKey) {
        let initial_users: Vec<SlotKey> = self
            .nodes
            .get(root)
            .map(|n| n.users.iter().cloned().collect())
            .unwrap_or_default();
        let mut worklist = initial_users;
        let mut visited = BTreeSet::new();
        while let Some(user_key) = worklist.pop() {
            if !visited.insert(user_key.clone()) {
                continue;
            }
            let next_users: Vec<SlotKey> = {
                let entry = self.nodes.entry(user_key.clone()).or_default();
                if entry.state == NodeState::Clean {
                    entry.state = NodeState::MaybeDirty;
                    entry.epoch = entry.epoch.wrapping_add(1);
                    self.stats.push_marked += 1;
                    entry.users.iter().cloned().collect()
                } else {
                    // Already MaybeDirty or Dirty; downstream consumers are
                    // already marked, but walk them defensively in case edges
                    // were registered manually.
                    entry.users.iter().cloned().collect()
                }
            };
            worklist.extend(next_users);
        }
    }

    fn commit_edges(&mut self, key: &SlotKey, new_deps: Vec<(SlotKey, Fingerprint)>) {
        let old_deps = {
            let entry = self.nodes.entry(key.clone()).or_default();
            std::mem::replace(&mut entry.deps, new_deps.clone())
        };
        for (old_dep, _) in old_deps {
            if let Some(dep_entry) = self.nodes.get_mut(&old_dep) {
                dep_entry.users.remove(key);
            }
        }
        for (new_dep, _) in new_deps {
            self.nodes
                .entry(new_dep)
                .or_default()
                .users
                .insert(key.clone());
        }
    }
}

/// Push-Pull Hybrid Incremental Query Engine with Early Cutoff.
///
/// Safe for shared multi-threaded access via a reentrant thread ownership gate
/// (matching [`crate::QueryEngine`]): recursive queries on the owning thread
/// proceed immediately while other threads wait for the active evaluation to finish.
pub struct PushPullEngine {
    state: Mutex<GraphState>,
    owner: Mutex<Option<(ThreadId, usize)>>,
    available: Condvar,
}

/// Convenience alias for [`PushPullEngine`].
pub type IncrementalGraph = PushPullEngine;

struct GateGuard<'a> {
    engine: &'a PushPullEngine,
}

impl Drop for GateGuard<'_> {
    fn drop(&mut self) {
        let mut owner = self.engine.owner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, depth)) = owner.as_mut() {
            *depth -= 1;
            if *depth == 0 {
                *owner = None;
                self.engine.available.notify_all();
            }
        }
    }
}

struct ActiveFrameGuard<'a> {
    engine: &'a PushPullEngine,
    key: SlotKey,
    mark_dirty_on_unwind: bool,
    completed: bool,
}

impl<'a> ActiveFrameGuard<'a> {
    fn pop_computing(mut self) -> Result<Vec<(SlotKey, Fingerprint)>, QueryFailure> {
        self.completed = true;
        let mut guard = self.engine.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(frame) = guard.active_stack.pop() else {
            return Err(QueryFailure::DependencyInvariant {
                detail: "missing active push-pull computing frame",
            });
        };
        match frame.mode {
            ActiveFrameMode::Computing { deps } => Ok(deps),
            ActiveFrameMode::Verifying => Err(QueryFailure::DependencyInvariant {
                detail: "expected computing frame, found verifying frame",
            }),
        }
    }

    fn pop_verifying(mut self) -> Result<(), QueryFailure> {
        self.completed = true;
        let mut guard = self.engine.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(frame) = guard.active_stack.pop() else {
            return Err(QueryFailure::DependencyInvariant {
                detail: "missing active push-pull verifying frame",
            });
        };
        match frame.mode {
            ActiveFrameMode::Verifying => Ok(()),
            ActiveFrameMode::Computing { .. } => Err(QueryFailure::DependencyInvariant {
                detail: "expected verifying frame, found computing frame",
            }),
        }
    }
}

impl Drop for ActiveFrameGuard<'_> {
    fn drop(&mut self) {
        if !self.completed {
            let mut guard = self.engine.state.lock().unwrap_or_else(|e| e.into_inner());
            let _ = guard.active_stack.pop();
            if self.mark_dirty_on_unwind {
                let entry = guard.nodes.entry(self.key.clone()).or_default();
                entry.state = NodeState::Dirty;
                entry.epoch = entry.epoch.wrapping_add(1);
            }
        }
    }
}

impl PushPullEngine {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(GraphState::default()),
            owner: Mutex::new(None),
            available: Condvar::new(),
        }
    }

    fn enter(&self) -> GateGuard<'_> {
        let current = std::thread::current().id();
        let mut owner = self.owner.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            match owner.as_mut() {
                None => {
                    *owner = Some((current, 1));
                    break;
                }
                Some((thread, depth)) if *thread == current => {
                    *depth += 1;
                    break;
                }
                Some(_) => {
                    owner = self
                        .available
                        .wait(owner)
                        .unwrap_or_else(|e| e.into_inner());
                }
            }
        }
        GateGuard { engine: self }
    }

    /// **Push phase**: mark `key` as [`NodeState::Dirty`] and propagate lightweight
    /// [`NodeState::MaybeDirty`] marks strictly along reverse dependency edges
    /// WITHOUT executing any provider computation.
    pub fn mark_input_changed(&self, key: &SlotKey) {
        self.push_dirty(key);
    }

    /// Alias for [`Self::mark_input_changed`]: mark `key` [`NodeState::Dirty`]
    /// and push [`NodeState::MaybeDirty`] to all reverse dependents without computing.
    pub fn push_dirty(&self, key: &SlotKey) {
        let _gate = self.enter();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        {
            let entry = state.nodes.entry(key.clone()).or_default();
            entry.state = NodeState::Dirty;
            entry.epoch = entry.epoch.wrapping_add(1);
        }
        state.push_maybe_dirty_to_users(key);
    }

    /// Update an input slot's value and fingerprint.
    ///
    /// Returns `true` if the fingerprint changed (and reverse dependents were
    /// marked [`NodeState::MaybeDirty`]), or `false` if the input fingerprint
    /// was identical (instant Early Cutoff at the input boundary).
    pub fn set_input<T: Clone + Send + Sync + 'static>(
        &self,
        key: SlotKey,
        value: T,
        fingerprint: Fingerprint,
    ) -> bool {
        let _gate = self.enter();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let old_fp = state
            .nodes
            .get(&key)
            .and_then(NodeEntry::current_fingerprint);
        let changed = old_fp != Some(fingerprint);
        {
            let entry = state.nodes.entry(key.clone()).or_default();
            entry.cached = Some(ErasedValue::new(value, fingerprint));
            entry.absent_marker = false;
            entry.state = NodeState::Clean;
            entry.epoch = entry.epoch.wrapping_add(1);
        }
        if changed {
            state.push_maybe_dirty_to_users(&key);
        }
        changed
    }

    /// Set or remove an [`SlotKey::ExportSlot`] entry for `(module, name)`.
    ///
    /// Automatically notifies any subscribed [`SlotKey::NegativeExportSlot`]
    /// and direct `ExportSlot` consumers whenever the slot's presence or
    /// fingerprint changes.
    pub fn set_export_slot<T: Clone + Send + Sync + 'static>(
        &self,
        module: u64,
        name: impl Into<String>,
        value: Option<(T, Fingerprint)>,
    ) -> bool {
        let _gate = self.enter();
        let key = SlotKey::ExportSlot {
            module,
            name: name.into(),
        };
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let old_fp = state
            .nodes
            .get(&key)
            .and_then(NodeEntry::current_fingerprint);
        let new_fp = match &value {
            Some((_, fp)) => *fp,
            None => absent_slot_fingerprint(),
        };
        let changed =
            old_fp.is_some() && old_fp != Some(new_fp) || (old_fp.is_none() && value.is_some());
        {
            let entry = state.nodes.entry(key.clone()).or_default();
            match value {
                Some((val, fp)) => {
                    entry.cached = Some(ErasedValue::new(val, fp));
                    entry.absent_marker = false;
                }
                None => {
                    entry.cached = None;
                    entry.absent_marker = true;
                }
            }
            entry.state = NodeState::Clean;
            entry.epoch = entry.epoch.wrapping_add(1);
        }
        if changed {
            state.push_maybe_dirty_to_users(&key);
        }
        changed
    }

    /// Register a reusable provider for `key` so Pull verification can
    /// automatically recompute `key` when an upstream dependency changes.
    pub fn register_provider<T, F>(&self, key: SlotKey, provider: F)
    where
        T: Clone + Send + Sync + 'static,
        F: Fn(&PushPullEngine) -> Result<(T, Fingerprint), QueryFailure> + Send + Sync + 'static,
    {
        let _gate = self.enter();
        let erased: ErasedProvider = Arc::new(move |engine, _k| {
            let (val, fp) = provider(engine)?;
            Ok(ErasedValue::new(val, fp))
        });
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .providers
            .insert(key, erased);
    }

    /// Read an input slot (or any cached/provided slot), recording a dependency
    /// edge in the currently evaluating query. Returns `Ok(None)` if absent.
    pub fn read_input<T: Clone + Send + Sync + 'static>(
        &self,
        key: &SlotKey,
    ) -> Result<Option<(T, Fingerprint)>, QueryFailure> {
        let _gate = self.enter();
        let (state_opt, has_provider) = {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.is_active(key) {
                return Err(state.cycle_error(key));
            }
            let st = state.nodes.get(key).map(|n| n.state);
            let prov = state.providers.contains_key(key) || state.fallback_provider.is_some();
            (st, prov)
        };

        if matches!(
            state_opt,
            Some(NodeState::MaybeDirty) | Some(NodeState::Dirty)
        ) && has_provider
        {
            let _ = self.verify_or_recompute_erased(key)?;
        }

        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let entry = state.nodes.entry(key.clone()).or_default();
        if let Some(cached) = entry.cached.clone() {
            let fp = cached.fingerprint;
            if entry.state == NodeState::Clean {
                state.stats.clean_hits += 1;
            }
            state.record_dep_in_active(key.clone(), fp);
            let Some(val) = cached.downcast_clone::<T>() else {
                return Err(QueryFailure::DependencyInvariant {
                    detail: "push-pull slot value type mismatch",
                });
            };
            Ok(Some((val, fp)))
        } else {
            entry.absent_marker = true;
            entry.state = NodeState::Clean;
            let fp = absent_slot_fingerprint();
            state.record_dep_in_active(key.clone(), fp);
            Ok(None)
        }
    }

    /// Record a direct dependency on `key` from the currently evaluating query.
    pub fn record_dependency(&self, key: SlotKey) -> Result<Fingerprint, QueryFailure> {
        let _gate = self.enter();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.is_active(&key) {
            return Err(state.cycle_error(&key));
        }
        let fp = {
            let entry = state.nodes.entry(key.clone()).or_default();
            if let Some(fp) = entry.current_fingerprint() {
                fp
            } else {
                entry.absent_marker = true;
                entry.state = NodeState::Clean;
                absent_slot_fingerprint()
            }
        };
        state.record_dep_in_active(key, fp);
        Ok(fp)
    }

    /// Check whether `ExportSlot(module, name)` is currently absent by pulling
    /// [`SlotKey::NegativeExportSlot`].
    ///
    /// Returns `Ok(true)` if the export is absent, `Ok(false)` if present.
    /// Automatically records the negative dependency edge on the active query
    /// and triggers Early Cutoff whenever the export stays absent.
    pub fn check_export_absent(&self, module: u64, name: &str) -> Result<bool, QueryFailure> {
        let neg_key = SlotKey::NegativeExportSlot {
            module,
            name: name.to_string(),
        };
        let (absent, _) = self.eval_negative_export(&neg_key, module, name)?;
        Ok(absent)
    }

    /// Alias for [`Self::check_export_absent`].
    pub fn record_negative_export(&self, module: u64, name: &str) -> Result<bool, QueryFailure> {
        self.check_export_absent(module, name)
    }

    /// Pull `key` using its registered provider (or cached input value).
    pub fn get<T: Clone + Send + Sync + 'static>(
        &self,
        key: &SlotKey,
    ) -> Result<(T, Fingerprint), QueryFailure> {
        let _gate = self.enter();
        let erased = self.verify_or_recompute_erased(key)?;
        let fp = erased.fingerprint;
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.record_dep_in_active(key.clone(), fp);
        }
        let Some(val) = erased.downcast_clone::<T>() else {
            return Err(QueryFailure::DependencyInvariant {
                detail: "push-pull slot value type mismatch",
            });
        };
        Ok((val, fp))
    }

    /// **Pull phase + Early Cutoff**:
    /// - If `key` is [`NodeState::Clean`], returns the cached `(T, Fingerprint)` immediately.
    /// - If `key` is [`NodeState::MaybeDirty`], verifies recorded dependencies in order;
    ///   if ALL dependency fingerprints match what `key` last observed, flips `key` back
    ///   to [`NodeState::Clean`] (**Early Cutoff**, zero recomputation!).
    /// - Otherwise runs `compute(self)` in a fresh dependency-tracking scope, updates
    ///   edges and cached output/fingerprint, and returns the result.
    pub fn get_or_verify<T, F>(
        &self,
        key: SlotKey,
        compute: F,
    ) -> Result<(T, Fingerprint), QueryFailure>
    where
        T: Clone + Send + Sync + 'static,
        F: FnOnce(&PushPullEngine) -> (T, Fingerprint),
    {
        self.get_or_verify_result(key, |engine| Ok(compute(engine)))
    }

    /// Fallible variant of [`Self::get_or_verify`] whose `compute` closure may
    /// propagate a [`QueryFailure`] (such as a nested query cycle).
    pub fn get_or_verify_result<T, F>(
        &self,
        key: SlotKey,
        compute: F,
    ) -> Result<(T, Fingerprint), QueryFailure>
    where
        T: Clone + Send + Sync + 'static,
        F: FnOnce(&PushPullEngine) -> Result<(T, Fingerprint), QueryFailure>,
    {
        let _gate = self.enter();

        // Step 1: fast-path check for Cycle, Clean hit, or MaybeDirty verification.
        let maybe_dirty_snapshot = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.is_active(&key) {
                return Err(state.cycle_error(&key));
            }
            if let Some(entry) = state.nodes.get(&key) {
                match entry.state {
                    NodeState::Clean => {
                        if let Some(cached) = entry.cached.clone() {
                            if let Some(val) = cached.downcast_clone::<T>() {
                                let fp = cached.fingerprint;
                                state.stats.clean_hits += 1;
                                state.record_dep_in_active(key, fp);
                                return Ok((val, fp));
                            }
                        }
                        None
                    }
                    NodeState::MaybeDirty => {
                        if entry
                            .cached
                            .as_ref()
                            .and_then(ErasedValue::downcast_clone::<T>)
                            .is_some()
                        {
                            Some((entry.deps.clone(), entry.epoch))
                        } else {
                            None
                        }
                    }
                    NodeState::Dirty => None,
                }
            } else {
                None
            }
        };

        // Step 2: if MaybeDirty, verify dependencies in order for Early Cutoff.
        if let Some((deps, observed_epoch)) = maybe_dirty_snapshot {
            if self.verify_dependencies(&key, &deps)? {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let cutoff_result = state.nodes.get_mut(&key).and_then(|entry| {
                    if entry.state == NodeState::MaybeDirty && entry.epoch == observed_epoch {
                        if let Some(cached) = entry.cached.clone() {
                            if let Some(val) = cached.downcast_clone::<T>() {
                                entry.state = NodeState::Clean;
                                return Some((val, cached.fingerprint));
                            }
                        }
                    }
                    None
                });
                if let Some((val, fp)) = cutoff_result {
                    state.stats.early_cutoffs += 1;
                    state.record_dep_in_active(key, fp);
                    return Ok((val, fp));
                }
            }
        }

        // Step 3: recompute in a fresh dependency-tracking scope.
        self.recompute_with(key, compute)
    }

    fn eval_negative_export(
        &self,
        neg_key: &SlotKey,
        module: u64,
        name: &str,
    ) -> Result<(bool, Fingerprint), QueryFailure> {
        let export_key = SlotKey::ExportSlot {
            module,
            name: name.to_string(),
        };
        self.get_or_verify_result(neg_key.clone(), |engine| {
            let export_fp = engine.observe_export_slot_fp(&export_key)?;
            let is_absent = export_fp == absent_slot_fingerprint();
            let neg_fp = if is_absent {
                negative_export_absent_fingerprint()
            } else {
                negative_export_present_fingerprint()
            };
            Ok((is_absent, neg_fp))
        })
    }

    fn observe_export_slot_fp(&self, export_key: &SlotKey) -> Result<Fingerprint, QueryFailure> {
        let (needs_verify, has_provider) = {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.is_active(export_key) {
                return Err(state.cycle_error(export_key));
            }
            let st = state.nodes.get(export_key).map(|n| n.state);
            let prov =
                state.providers.contains_key(export_key) || state.fallback_provider.is_some();
            (
                matches!(st, Some(NodeState::MaybeDirty) | Some(NodeState::Dirty)),
                prov,
            )
        };
        if needs_verify && has_provider {
            let erased = self.verify_or_recompute_erased(export_key)?;
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.record_dep_in_active(export_key.clone(), erased.fingerprint);
            return Ok(erased.fingerprint);
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let fp = {
            let entry = state.nodes.entry(export_key.clone()).or_default();
            if let Some(cached) = &entry.cached {
                cached.fingerprint
            } else {
                entry.absent_marker = true;
                entry.state = NodeState::Clean;
                absent_slot_fingerprint()
            }
        };
        state.record_dep_in_active(export_key.clone(), fp);
        Ok(fp)
    }

    /// Verify all recorded dependencies of `key` in order.
    /// Returns `Ok(true)` iff EVERY dependency is verified and has the exact
    /// same output fingerprint that `key` last observed.
    fn verify_dependencies(
        &self,
        key: &SlotKey,
        deps: &[(SlotKey, Fingerprint)],
    ) -> Result<bool, QueryFailure> {
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.is_active(key) {
                return Err(state.cycle_error(key));
            }
            state.active_stack.push(ActiveFrame {
                key: key.clone(),
                mode: ActiveFrameMode::Verifying,
            });
        }
        let guard = ActiveFrameGuard {
            engine: self,
            key: key.clone(),
            mark_dirty_on_unwind: false,
            completed: false,
        };

        for (dep_key, observed_fp) in deps {
            match self.verify_single_dependency(dep_key)? {
                Some(current_fp) if current_fp == *observed_fp => {}
                _ => {
                    guard.pop_verifying()?;
                    return Ok(false);
                }
            }
        }

        guard.pop_verifying()?;
        Ok(true)
    }

    /// Ensure `dep_key` is up to date (via Clean hit, recursive Early Cutoff,
    /// built-in negative-export verification, or registered provider) and return
    /// its current fingerprint if determinable.
    fn verify_single_dependency(
        &self,
        dep_key: &SlotKey,
    ) -> Result<Option<Fingerprint>, QueryFailure> {
        let (node_state, cached_fp, deps_opt, epoch, is_absent_export, provider) = {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.is_active(dep_key) {
                return Err(state.cycle_error(dep_key));
            }
            let provider = state
                .providers
                .get(dep_key)
                .cloned()
                .or_else(|| state.fallback_provider.clone());
            if let Some(entry) = state.nodes.get(dep_key) {
                let is_absent_export = entry.cached.is_none()
                    && (entry.absent_marker || matches!(dep_key, SlotKey::ExportSlot { .. }));
                (
                    Some(entry.state),
                    entry.current_fingerprint(),
                    Some(entry.deps.clone()),
                    entry.epoch,
                    is_absent_export,
                    provider,
                )
            } else {
                (None, None, None, 0, true, provider)
            }
        };

        match node_state {
            Some(NodeState::Clean) => Ok(Some(cached_fp.unwrap_or_else(absent_slot_fingerprint))),
            Some(NodeState::MaybeDirty) => {
                if let Some(deps) = deps_opt {
                    if self.verify_dependencies(dep_key, &deps)? {
                        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(entry) = state.nodes.get_mut(dep_key)
                            && entry.state == NodeState::MaybeDirty
                            && entry.epoch == epoch
                        {
                            entry.state = NodeState::Clean;
                            let fp = entry
                                .current_fingerprint()
                                .unwrap_or_else(absent_slot_fingerprint);
                            state.stats.early_cutoffs += 1;
                            return Ok(Some(fp));
                        }
                    }
                }
                // A dependency of `dep_key` changed; recompute `dep_key` if possible.
                if let SlotKey::NegativeExportSlot { module, name } = dep_key {
                    let (_, fp) = self.eval_negative_export(dep_key, *module, name)?;
                    return Ok(Some(fp));
                }
                if let Some(prov) = provider {
                    let erased = self.recompute_erased(dep_key.clone(), prov)?;
                    return Ok(Some(erased.fingerprint));
                }
                Ok(None)
            }
            Some(NodeState::Dirty) => {
                if let SlotKey::NegativeExportSlot { module, name } = dep_key {
                    let (_, fp) = self.eval_negative_export(dep_key, *module, name)?;
                    return Ok(Some(fp));
                }
                if let Some(prov) = provider {
                    let erased = self.recompute_erased(dep_key.clone(), prov)?;
                    return Ok(Some(erased.fingerprint));
                }
                if is_absent_export && matches!(dep_key, SlotKey::ExportSlot { .. }) {
                    // ExportSlot was marked dirty while remaining absent.
                    let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    let entry = state.nodes.entry(dep_key.clone()).or_default();
                    if entry.cached.is_none() {
                        entry.absent_marker = true;
                        entry.state = NodeState::Clean;
                        return Ok(Some(absent_slot_fingerprint()));
                    }
                }
                Ok(None)
            }
            None => {
                if let SlotKey::NegativeExportSlot { module, name } = dep_key {
                    let (_, fp) = self.eval_negative_export(dep_key, *module, name)?;
                    return Ok(Some(fp));
                }
                if let Some(prov) = provider {
                    let erased = self.recompute_erased(dep_key.clone(), prov)?;
                    return Ok(Some(erased.fingerprint));
                }
                Ok(Some(absent_slot_fingerprint()))
            }
        }
    }

    fn verify_or_recompute_erased(&self, key: &SlotKey) -> Result<ErasedValue, QueryFailure> {
        let (node_state, cached, deps_opt, epoch, provider) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.is_active(key) {
                return Err(state.cycle_error(key));
            }
            let provider = state
                .providers
                .get(key)
                .cloned()
                .or_else(|| state.fallback_provider.clone());
            if let Some(entry) = state.nodes.get(key) {
                if entry.state == NodeState::Clean
                    && let Some(cached) = entry.cached.clone()
                {
                    state.stats.clean_hits += 1;
                    return Ok(cached);
                }
                (
                    Some(entry.state),
                    entry.cached.clone(),
                    Some(entry.deps.clone()),
                    entry.epoch,
                    provider,
                )
            } else {
                (None, None, None, 0, provider)
            }
        };

        if node_state == Some(NodeState::MaybeDirty)
            && let (Some(cached), Some(deps)) = (cached, deps_opt)
            && self.verify_dependencies(key, &deps)?
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = state.nodes.get_mut(key)
                && entry.state == NodeState::MaybeDirty
                && entry.epoch == epoch
            {
                entry.state = NodeState::Clean;
                state.stats.early_cutoffs += 1;
                return Ok(cached);
            }
        }

        if let SlotKey::NegativeExportSlot { module, name } = key {
            let (absent, fp) = self.eval_negative_export(key, *module, name)?;
            return Ok(ErasedValue::new(absent, fp));
        }

        let Some(prov) = provider else {
            return Err(QueryFailure::DependencyInvariant {
                detail: "no provider registered for push-pull slot",
            });
        };
        self.recompute_erased(key.clone(), prov)
    }

    fn recompute_with<T, F>(
        &self,
        key: SlotKey,
        compute: F,
    ) -> Result<(T, Fingerprint), QueryFailure>
    where
        T: Clone + Send + Sync + 'static,
        F: FnOnce(&PushPullEngine) -> Result<(T, Fingerprint), QueryFailure>,
    {
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.is_active(&key) {
                return Err(state.cycle_error(&key));
            }
            state.active_stack.push(ActiveFrame {
                key: key.clone(),
                mode: ActiveFrameMode::Computing { deps: Vec::new() },
            });
        }
        let guard = ActiveFrameGuard {
            engine: self,
            key: key.clone(),
            mark_dirty_on_unwind: true,
            completed: false,
        };

        let outcome = catch_unwind(AssertUnwindSafe(|| compute(self)));
        match outcome {
            Ok(Ok((value, fp))) => {
                let recorded_deps = guard.pop_computing()?;
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.commit_edges(&key, recorded_deps);
                {
                    let entry = state.nodes.entry(key.clone()).or_default();
                    entry.cached = Some(ErasedValue::new(value.clone(), fp));
                    entry.absent_marker = false;
                    entry.state = NodeState::Clean;
                    entry.epoch = entry.epoch.wrapping_add(1);
                }
                state.stats.recomputations += 1;
                state.record_dep_in_active(key, fp);
                Ok((value, fp))
            }
            Ok(Err(failure)) => {
                drop(guard);
                Err(failure)
            }
            Err(payload) => {
                drop(guard);
                std::panic::resume_unwind(payload);
            }
        }
    }

    fn recompute_erased(
        &self,
        key: SlotKey,
        provider: ErasedProvider,
    ) -> Result<ErasedValue, QueryFailure> {
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.is_active(&key) {
                return Err(state.cycle_error(&key));
            }
            state.active_stack.push(ActiveFrame {
                key: key.clone(),
                mode: ActiveFrameMode::Computing { deps: Vec::new() },
            });
        }
        let guard = ActiveFrameGuard {
            engine: self,
            key: key.clone(),
            mark_dirty_on_unwind: true,
            completed: false,
        };

        let outcome = catch_unwind(AssertUnwindSafe(|| provider(self, &key)));
        match outcome {
            Ok(Ok(erased)) => {
                let recorded_deps = guard.pop_computing()?;
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.commit_edges(&key, recorded_deps);
                {
                    let entry = state.nodes.entry(key.clone()).or_default();
                    entry.cached = Some(erased.clone());
                    entry.absent_marker = false;
                    entry.state = NodeState::Clean;
                    entry.epoch = entry.epoch.wrapping_add(1);
                }
                state.stats.recomputations += 1;
                Ok(erased)
            }
            Ok(Err(failure)) => {
                drop(guard);
                Err(failure)
            }
            Err(payload) => {
                drop(guard);
                std::panic::resume_unwind(payload);
            }
        }
    }

    /// Inspect a node's current [`NodeState`].
    pub fn node_state(&self, key: &SlotKey) -> Option<NodeState> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .nodes
            .get(key)
            .map(|entry| entry.state)
    }

    /// Inspect a node's last known [`Fingerprint`].
    pub fn node_fingerprint(&self, key: &SlotKey) -> Option<Fingerprint> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .nodes
            .get(key)
            .and_then(NodeEntry::current_fingerprint)
    }

    /// Inspect a node's forward dependencies.
    pub fn node_dependencies(&self, key: &SlotKey) -> Vec<(SlotKey, Fingerprint)> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .nodes
            .get(key)
            .map(|entry| entry.deps.clone())
            .unwrap_or_default()
    }

    /// Inspect a node's reverse dependents.
    pub fn node_dependents(&self, key: &SlotKey) -> Vec<SlotKey> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .nodes
            .get(key)
            .map(|entry| entry.users.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Snapshot deterministic observability counters.
    pub fn stats(&self) -> IncrementalStats {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).stats
    }

    /// Reset observability counters to zero without altering cached values or edges.
    pub fn reset_stats(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).stats = IncrementalStats::default();
    }

    /// Format the full incremental graph as a deterministic Lisp S-expression.
    pub fn dump_graph(&self) -> String {
        self.to_string()
    }
}

impl Default for PushPullEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for PushPullEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        write!(f, "(incremental-graph {} (nodes", state.stats)?;
        for (key, entry) in &state.nodes {
            write!(f, " (node (key {key}) (state {})", entry.state)?;
            if let Some(fp) = entry.current_fingerprint() {
                write!(f, " (fingerprint \"{}\")", format_fingerprint_hex(&fp))?;
            } else {
                f.write_str(" (fingerprint none)")?;
            }
            f.write_str(" (deps")?;
            for (dep, dep_fp) in &entry.deps {
                write!(f, " ({dep} \"{}\")", format_fingerprint_hex(dep_fp))?;
            }
            f.write_str(") (users")?;
            for user in &entry.users {
                write!(f, " {user}")?;
            }
            f.write_str("))")?;
        }
        f.write_str("))")
    }
}
