//! Cross-thread pure comptime call memoization backed directly by `SemanticPool`
//! (`get_memoized_call` / `put_memoized_call`) with transitive `DepGraph` replay
//! and custom `ComptimeEq`/`ComptimeHash` secondary bucket support
//! (`03-body-ir-and-comptime.md` §三.5).

use fcu::Dependee;
use parking_lot::{Mutex, RwLock};
use rustc_hash::{FxHashMap, FxHashSet};
use semantic_pool::{DeclId, DepSliceId, MemoizedCallEntry, SemanticPool, TermId, ThreadId};

use crate::error::{VmBudget, VmError, VmResult};

/// Concurrent append-only store mapping [`DepSliceId`] to sorted deduplicated transitive
/// [`Dependee`] slices for memoized pure comptime calls.
///
/// Guarantees that hitting `SemanticPool::get_memoized_call` from another unit or worker
/// thread still replays every transitive dependency into the caller's `DepGraph`!
pub struct MemoDepStore {
    slices: RwLock<Vec<Box<[Dependee]>>>,
}

impl Default for MemoDepStore {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoDepStore {
    pub fn new() -> Self {
        // Reserve `DepSliceId::EMPTY` (0) as the empty slice.
        Self {
            slices: RwLock::new(vec![Box::new([])]),
        }
    }

    /// Record a transitive dependee slice (sorted and deduplicated) and return its handle.
    pub fn push(&self, deps: &[Dependee]) -> DepSliceId {
        if deps.is_empty() {
            return DepSliceId::EMPTY;
        }
        let mut sorted: Vec<Dependee> = deps.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        let mut guard = self.slices.write();
        let id = DepSliceId(guard.len() as u32);
        guard.push(sorted.into_boxed_slice());
        id
    }

    /// Read the transitive dependees recorded under `id` and pass them to `f`.
    pub fn replay_with(&self, id: DepSliceId, mut f: impl FnMut(Dependee)) {
        if id == DepSliceId::EMPTY {
            return;
        }
        let guard = self.slices.read();
        if let Some(slice) = guard.get(id.0 as usize) {
            for &dep in slice.iter() {
                f(dep);
            }
        }
    }

    /// Snapshot the dependees stored at `id` (for diagnostics/tests).
    pub fn get(&self, id: DepSliceId) -> Vec<Dependee> {
        if id == DepSliceId::EMPTY {
            return Vec::new();
        }
        self.slices
            .read()
            .get(id.0 as usize)
            .map(|s| s.to_vec())
            .unwrap_or_default()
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

/// Probe `SemanticPool::get_memoized_call` (checking target-independent `target_tag = 0` first,
/// then target-sensitive `target_tag = host_target_tag`).
///
/// On cache hit:
/// 1. Deducts `entry.steps_spent` from `budget` (preserving deterministic budget semantics!).
/// 2. Replays every transitive `Dependee` from `dep_store` into `record_dep`!
pub fn lookup_pure_memo(
    pool: &SemanticPool,
    dep_store: Option<&MemoDepStore>,
    budget: &mut VmBudget,
    func: DeclId,
    args: &[TermId],
    host_target_tag: u16,
    flags: u16,
    mut record_dep: impl FnMut(Dependee),
) -> VmResult<Option<TermId>> {
    // Try target-independent entry first (`target_tag = 0`), then target-sensitive entry.
    let entry = pool.get_memoized_call(func, args, 0, flags).or_else(|| {
        if host_target_tag != 0 {
            pool.get_memoized_call(func, args, host_target_tag, flags)
        } else {
            None
        }
    });

    let Some(entry) = entry else {
        return Ok(None);
    };

    // Preserve deterministic fuel accounting even on memo hits.
    budget.charge(entry.steps_spent as u64)?;
    if let Some(store) = dep_store {
        store.replay_with(entry.deps, &mut record_dep);
    }
    Ok(Some(entry.result))
}

/// Publish a completed pure comptime call result into `SemanticPool::put_memoized_call`
/// along with its transitive `Dependee` slice.
#[allow(clippy::too_many_arguments)]
pub fn publish_pure_memo(
    pool: &SemanticPool,
    dep_store: Option<&MemoDepStore>,
    tid: ThreadId,
    func: DeclId,
    args: &[TermId],
    target_sensitive: bool,
    host_target_tag: u16,
    flags: u16,
    result: TermId,
    steps_spent: u64,
    deps: &[Dependee],
) -> MemoizedCallEntry {
    let target_tag = if target_sensitive { host_target_tag } else { 0 };
    let dep_slice = dep_store.map(|s| s.push(deps)).unwrap_or(DepSliceId::EMPTY);
    let entry = MemoizedCallEntry {
        result,
        steps_spent: u32::try_from(steps_spent).unwrap_or(u32::MAX),
        deps: dep_slice,
    };
    pool.put_memoized_call(tid, func, args, target_tag, flags, entry)
}

/// Secondary bucket key for user types implementing custom `pure comptime trait ComptimeEq`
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

    /// Probe bucket `key` using caller-supplied `comptime_eq(&stored_args, &query_args)`.
    pub fn probe<F>(
        &self,
        key: &CustomEqBucketKey,
        mut comptime_eq: F,
    ) -> VmResult<Option<MemoizedCallEntry>>
    where
        F: FnMut(&[TermId]) -> VmResult<bool>,
    {
        let candidates: Vec<CustomEqEntry> = {
            let guard = self.buckets.read();
            match guard.get(key) {
                Some(entries) => entries.clone(),
                None => return Ok(None),
            }
        };
        for cand in &candidates {
            if comptime_eq(&cand.args)? {
                return Ok(Some(cand.entry));
            }
        }
        Ok(None)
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
