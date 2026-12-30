//! Cross-thread pure comptime call memoization backed directly by `SemanticPool`
//! (`get_memoized_call` / `put_memoized_call`) with transitive `DepGraph` replay
//! and custom `ComptimeEq`/`ComptimeHash` secondary bucket support
//! (`03-body-ir-and-comptime.md` §三.5).

use body_ir::{BodyIr, ExprId, ExprView};
use fcu::Dependee;
use parking_lot::{Mutex, RwLock};
use rustc_hash::{FxHashMap, FxHashSet};
use semantic_pool::{DeclId, DepSliceId, MemoizedCallEntry, SemanticPool, TermId, ThreadId};
use std::sync::{Arc, Weak};

use crate::error::{VmBudget, VmError, VmResult};

/// Evidence for a hit is local to a compiler session. A semantic pool may
/// outlive its owner, so an unrecognized index must never mean "no reads".
struct Observation {
    body: Weak<BodyIr>,
    args: Box<[TermId]>,
    limits: Limits,
    deps: Box<[Dependee]>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Limits {
    arena: usize,
    slots: usize,
    depth: u32,
    limbs: usize,
    synth_defs: usize,
}

impl From<&VmBudget> for Limits {
    fn from(b: &VmBudget) -> Self {
        Self {
            arena: b.max_arena_bytes,
            slots: b.max_slots,
            depth: b.max_call_depth,
            limbs: b.max_limbs,
            synth_defs: b.max_synth_defs,
        }
    }
}

/// Only reuse closed value computations whose complete input is represented
/// by the body, target and immutable argument terms. Calls, deferred demands,
/// callbacks, host reads and mutable snapshots require additional evidence.
/// This is an optimization gate, independent of language purity checking.
pub(crate) fn closed_computation(body: &BodyIr) -> bool {
    body.ops.iter().enumerate().all(|(i, _)| {
        matches!(
            body.expr_view(ExprId(i as u32)),
            ExprView::Unit
                | ExprView::LitBool(_)
                | ExprView::LitChar(_)
                | ExprView::LitI64(_)
                | ExprView::LitU64(_)
                | ExprView::LitSym(_)
                | ExprView::LitStr(_)
                | ExprView::LitTerm(_)
                | ExprView::TypeValue(_)
                | ExprView::ComptimeValue(_)
                | ExprView::Local(_)
                | ExprView::Let { .. }
                | ExprView::AssignLocal { .. }
                | ExprView::If { .. }
                | ExprView::Block { .. }
                | ExprView::Discard(_)
                | ExprView::Return(_)
                | ExprView::IntNeg(_)
                | ExprView::IntBinary { .. }
                | ExprView::Not(_)
                | ExprView::And(..)
                | ExprView::Or(..)
                | ExprView::TypeEqual(..)
                | ExprView::ScalarEq(..)
                | ExprView::ScalarLt(..)
                | ExprView::ScalarLe(..)
                | ExprView::ScalarGt(..)
                | ExprView::ScalarGe(..)
                | ExprView::OptionalPresent(_)
                | ExprView::OptionalAbsent
                | ExprView::Tuple(_)
                | ExprView::Array(_)
                | ExprView::TypeList(_)
                | ExprView::Record { .. }
                | ExprView::Field { .. }
                | ExprView::Variant { .. }
                | ExprView::VariantUnit { .. }
        )
    })
}

#[derive(Default)]
pub struct MemoDepStore {
    observations: RwLock<Vec<Observation>>,
}

impl MemoDepStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, id: DepSliceId) -> Option<Vec<Dependee>> {
        let index = id.0.checked_sub(1)?;
        self.observations
            .read()
            .get(index as usize)
            .map(|o| o.deps.to_vec())
    }
}

/// Eligibility check for `SemanticPool` pure comptime memoization (`03` §三.5.2).
#[inline]
pub fn is_memo_eligible(
    is_pure_comptime: bool,
    all_closed_terms: bool,
    has_implicit_call_site: bool,
    allow_memoize: bool,
) -> bool {
    is_pure_comptime && all_closed_terms && !has_implicit_call_site && allow_memoize
}

/// A smaller fuel budget must execute down to the original failure point.
/// Missing observations, stale bodies and incompatible limits are misses.
pub(crate) fn lookup_pure_memo(
    pool: &SemanticPool,
    dep_store: Option<&MemoDepStore>,
    budget: &mut VmBudget,
    body: &Arc<BodyIr>,
    args: &[TermId],
    target_tag: u16,
    flags: u16,
    mut record_dep: impl FnMut(Dependee),
) -> Option<TermId> {
    let entry = pool.get_memoized_call(body.header.decl, args, target_tag, flags)?;
    let index = entry.deps.0.checked_sub(1)?;
    let observations = dep_store?.observations.read();
    let evidence = observations.get(index as usize)?;
    if !Weak::ptr_eq(&evidence.body, &Arc::downgrade(body))
        || &*evidence.args != args
        || evidence.limits != Limits::from(&*budget)
        || budget.remaining_steps < u64::from(entry.steps_spent)
    {
        return None;
    }
    budget.charge(u64::from(entry.steps_spent)).ok()?;
    for &dep in &evidence.deps {
        record_dep(dep);
    }
    Some(entry.result)
}

/// Never truncate a logical charge or publish without replay evidence.
pub(crate) fn publish_pure_memo(
    pool: &SemanticPool,
    dep_store: Option<&MemoDepStore>,
    tid: ThreadId,
    body: &Arc<BodyIr>,
    args: &[TermId],
    target_tag: u16,
    flags: u16,
    result: TermId,
    steps_spent: u64,
    deps: &[Dependee],
    budget: &VmBudget,
) {
    let (Some(store), Ok(steps_spent)) = (dep_store, u32::try_from(steps_spent)) else {
        return;
    };
    let func = body.header.decl;
    if pool
        .get_memoized_call(func, args, target_tag, flags)
        .is_some()
    {
        return;
    }
    let mut observations = store.observations.write();
    let Ok(id) = u32::try_from(observations.len() + 1) else {
        return;
    };
    observations.push(Observation {
        body: Arc::downgrade(body),
        args: args.into(),
        limits: Limits::from(budget),
        deps: deps.into(),
    });
    drop(observations);
    let entry = MemoizedCallEntry {
        result,
        steps_spent,
        deps: DepSliceId(id),
    };
    pool.put_memoized_call(tid, func, args, target_tag, flags, entry);
}

/// Secondary bucket key for user types implementing custom `comptime trait ComptimeEq`
/// and `ComptimeHash` (`03-body-ir-and-comptime.md` §三.5.3).
///
/// Replaces the legacy single-threaded `comptime_executor` crate while keeping `TermId`
/// structural identity as the lock-free O(1) fast path (>99.9% of calls).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CustomEqBucketKey {
    pub func: DeclId,
    pub target_tag: u16,
    pub custom_hash: u64,
}

#[derive(Clone, Debug)]
struct CustomEqEntry {
    args: Vec<TermId>,
    entry: MemoizedCallEntry,
}

/// Thread-safe secondary memoization table for custom `ComptimeEq`/`ComptimeHash` types,
/// complete with `forming_keys` reentrancy guard (preventing infinite recursion if
/// `ComptimeEq`/`ComptimeHash` calls back into a memoized function).
pub struct CustomEqMemoTable {
    buckets: RwLock<FxHashMap<CustomEqBucketKey, Vec<CustomEqEntry>>>,
    forming: Mutex<FxHashSet<CustomEqBucketKey>>,
}

impl Default for CustomEqMemoTable {
    fn default() -> Self {
        Self::new()
    }
}

impl CustomEqMemoTable {
    pub fn new() -> Self {
        Self {
            buckets: RwLock::new(FxHashMap::default()),
            forming: Mutex::new(FxHashSet::default()),
        }
    }

    /// Acquire a reentrancy guard for `key`; returns `Err` if already forming on the stack.
    pub fn try_enter_forming(&self, key: CustomEqBucketKey) -> VmResult<FormingKeyGuard<'_>> {
        let mut forming = self.forming.lock();
        if !forming.insert(key.clone()) {
            return Err(VmError::InvalidOperation(
                "reentrant custom ComptimeEq/ComptimeHash memo key formation".into(),
            ));
        }
        Ok(FormingKeyGuard {
            table: self,
            key: Some(key),
        })
    }

    /// Secondary equality is only a filter. An optional probe cannot replace
    /// structural identity, consume source fuel or propagate a probe failure.
    /// The supplied probe must already have a checked, isolated implementation.
    pub fn probe<F>(
        &self,
        key: &CustomEqBucketKey,
        args: &[TermId],
        mut comptime_eq: F,
    ) -> Option<MemoizedCallEntry>
    where
        F: FnMut(&[TermId], &mut VmBudget) -> VmResult<bool>,
    {
        let _forming = self.try_enter_forming(key.clone()).ok()?;
        let mut budget = VmBudget::with_steps(4096);
        let candidate = {
            let guard = self.buckets.read();
            let mut found = None;
            for candidate in guard.get(key)? {
                budget.charge(1 + candidate.args.len() as u64).ok()?;
                if candidate.args == args {
                    found = Some(candidate.entry);
                    break;
                }
            }
            found?
        };
        comptime_eq(args, &mut budget).ok()?.then_some(candidate)
    }

    /// Insert an entry into bucket `key`.
    pub fn insert(&self, key: CustomEqBucketKey, args: Vec<TermId>, entry: MemoizedCallEntry) {
        let mut guard = self.buckets.write();
        let bucket = guard.entry(key).or_default();
        if !bucket.iter().any(|e| e.args == args) {
            bucket.push(CustomEqEntry { args, entry });
        }
    }
}

/// RAII guard clearing an active custom-key formation entry even on error/unwind.
pub struct FormingKeyGuard<'a> {
    table: &'a CustomEqMemoTable,
    key: Option<CustomEqBucketKey>,
}

impl Drop for FormingKeyGuard<'_> {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            self.table.forming.lock().remove(&key);
        }
    }
}
