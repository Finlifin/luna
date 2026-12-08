//! Core flat SoA [`BodyIr`], zero-copy [`BodyIrRef<'a>`], [`TypeRefColumn`], and
//! Zig-style bounded in-flight [`BodyIrBudget`].
//!
//! Hot/cold separation invariant (`03-body-ir-and-comptime.md` §二.2 & §二.7):
//! - Hot fixed arrays: `ops` (1 B) + `data` (8 B) + `tys.cores` (4 B; +4 B `tys.envs` only when
//!   runtime-dependent envs are present) = **13 B/node** (>95% of functions) or **17 B/node**.
//! - Amortized `extra` adds ~4–5 B/node, keeping the hot working set **<= 18–22 B/node**
//!   (vs ~301 B/node in legacy heap-tree `nir::Expr`).
//! - Cold diagnostic tables (`spans`, `pat_spans`, `expansions`) sit in separate allocations
//!   and separate `.flimg` sections so hot verification/VM/lowering passes never fault them in.

use crate::contracts::{BodyContracts, BodyContractsRef, BodyFragment, BodyFragmentRef};
use crate::handles::{
    BodyFlags, BodyIrHeader, ExpansionSource, ExprId, LocalIdx, LocalMeta, MatchPlanIdx, PatId,
    RawOp, ReturnEmptyReplacement, RuntimeDelivery, RuntimeEnvId, RuntimeEnvParam, SourceRange,
    TermId, TypeRef,
};
use crate::match_plan::{CompactMatchPlan, CompactMatchPlanRef};
use crate::ops::{ExprView, decode_expr};
use crate::patterns::{PatView, PatternStore, PatternStoreRef};
use crate::pod::{FragmentPodDirEntry, MatchPlanPodDirEntry, PodError};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

// ============================================================================
// TypeRefColumn: 4B/node fast path when all envs are EMPTY, 8B/node otherwise
// ============================================================================

/// Columnar storage for per-expression [`TypeRef`]s.
///
/// When all nodes have `RuntimeEnvId::EMPTY` (>95% of functions, including default-allocator
/// containers), `envs` remains empty (`0 B`), shrinking the hot type column to **4 B/node**.
/// The moment any node carries a non-empty `RuntimeEnvId`, `envs` is lazily materialized to
/// match `cores.len()` (`8 B/node`), presenting an identical [`TypeRef`] contract to all readers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TypeRefColumn {
    pub cores: Vec<TermId>,
    /// Empty iff every node has `RuntimeEnvId::EMPTY`; otherwise `envs.len() == cores.len()`.
    pub envs: Vec<RuntimeEnvId>,
}

/// Zero-copy borrowed view of a [`TypeRefColumn`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TypeRefColumnRef<'a> {
    pub cores: &'a [TermId],
    pub envs: &'a [RuntimeEnvId],
}

impl TypeRefColumnRef<'_> {
    #[inline(always)]
    pub const fn len(&self) -> usize {
        self.cores.len()
    }

    #[inline(always)]
    pub const fn is_empty(&self) -> bool {
        self.cores.is_empty()
    }

    #[inline(always)]
    pub const fn has_runtime_envs(&self) -> bool {
        !self.envs.is_empty()
    }

    #[inline(always)]
    pub fn get(&self, id: ExprId) -> TypeRef {
        let idx = id.index();
        let core = self.cores[idx];
        let env = if self.envs.is_empty() {
            RuntimeEnvId::EMPTY
        } else {
            self.envs[idx]
        };
        TypeRef { core, env }
    }

    pub fn to_owned(&self) -> TypeRefColumn {
        TypeRefColumn {
            cores: self.cores.to_vec(),
            envs: self.envs.to_vec(),
        }
    }
}

impl TypeRefColumn {
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            cores: Vec::with_capacity(cap),
            envs: Vec::new(),
        }
    }

    #[inline]
    pub fn as_ref(&self) -> TypeRefColumnRef<'_> {
        TypeRefColumnRef {
            cores: &self.cores,
            envs: &self.envs,
        }
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        self.cores.len()
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.cores.is_empty()
    }

    #[inline(always)]
    pub fn has_runtime_envs(&self) -> bool {
        !self.envs.is_empty()
    }

    #[inline(always)]
    pub fn get(&self, id: ExprId) -> TypeRef {
        self.as_ref().get(id)
    }

    /// Append a [`TypeRef`], keeping `envs` elided until the first non-empty `RuntimeEnvId`.
    #[inline]
    pub fn push(&mut self, ty: TypeRef) {
        let prev_len = self.cores.len();
        self.cores.push(ty.core);
        if !self.envs.is_empty() {
            self.envs.push(ty.env);
        } else if ty.env != RuntimeEnvId::EMPTY {
            self.envs.reserve(prev_len + 1);
            self.envs.resize(prev_len, RuntimeEnvId::EMPTY);
            self.envs.push(ty.env);
        }
    }

    /// Overwrite the [`TypeRef`] at `id` (materializing `envs` if needed).
    #[inline]
    pub fn set(&mut self, id: ExprId, ty: TypeRef) {
        let idx = id.index();
        self.cores[idx] = ty.core;
        if !self.envs.is_empty() {
            self.envs[idx] = ty.env;
        } else if ty.env != RuntimeEnvId::EMPTY {
            self.envs.resize(self.cores.len(), RuntimeEnvId::EMPTY);
            self.envs[idx] = ty.env;
        }
    }

    /// Truncate to `len` (for O(1) rollback); if all remaining envs are empty, drops `envs`.
    #[inline]
    pub fn truncate(&mut self, len: usize) {
        self.cores.truncate(len);
        if !self.envs.is_empty() {
            self.envs.truncate(len);
            if self.envs.iter().all(|&e| e == RuntimeEnvId::EMPTY) {
                self.envs.clear();
            }
        }
    }

    #[inline]
    pub fn approx_bytes(&self) -> usize {
        self.cores.len() * std::mem::size_of::<TermId>()
            + self.envs.len() * std::mem::size_of::<RuntimeEnvId>()
    }
}

// ============================================================================
// Owned `BodyIr`
// ============================================================================

/// Self-contained flat SoA IR for a single `AnalUnit` (`FnBody` / `OpenInstance` /
/// `ConstVal` / `QuoteTemplate`). Contains zero `MetaId`, active inference variables,
/// waiters, or package-wide pointers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BodyIr {
    pub header: BodyIrHeader,

    // ======================== HOT ARRAYS (L1d-friendly) ========================
    /// Length = N: 1 B/node raw opcode.
    pub ops: Vec<RawOp>,
    /// Length = N: 8 B/node fixed payload (packed u32 pair / ExtraIdx / scalar imm).
    pub data: Vec<u64>,
    /// Length = N: 4 B/node (when empty env) or 8 B/node (when runtime envs present).
    pub tys: TypeRefColumn,
    /// Shared variable-length operand pool (`u32` words).
    pub extra: Vec<u32>,

    // ======================== FUNCTION-LOCAL TABLES ============================
    pub patterns: PatternStore,
    /// Dense local table indexed by `LocalIdx(0..locals.len())`.
    /// Convention: `[0..param_count)` explicit params,
    /// `[param_count..param_count + env_param_count)` runtime env params,
    /// followed by local lets / temporaries / loop labels / captures.
    pub locals: Vec<LocalMeta>,
    pub env_params: Vec<RuntimeEnvParam>,
    pub runtime_deliveries: Vec<RuntimeDelivery>,
    pub return_empty_replacements: Vec<ReturnEmptyReplacement>,
    pub match_plans: Vec<CompactMatchPlan>,
    pub contracts: BodyContracts,
    pub quote_fragments: Vec<BodyFragment>,
    pub root: ExprId,

    // ======================== COLD SIDE TABLES (diagnostic/debug/reflection) ===
    /// Length = N: 8 B/node source ranges (cold).
    pub spans: Vec<SourceRange>,
    /// Length = patterns.len(): 8 B/pat pattern source ranges (cold).
    pub pat_spans: Vec<SourceRange>,
    /// Unit-local hygiene expansion provenance (zero global counter coupling).
    pub expansions: Vec<ExpansionSource>,
}

impl BodyIr {
    /// Borrow this `BodyIr` as a zero-copy [`BodyIrRef<'_>`].
    #[inline]
    pub fn as_ref(&self) -> BodyIrRef<'_> {
        BodyIrRef {
            header: self.header,
            ops: &self.ops,
            data: &self.data,
            tys: self.tys.as_ref(),
            extra: &self.extra,
            patterns: self.patterns.as_ref(),
            locals: &self.locals,
            env_params: &self.env_params,
            runtime_deliveries: &self.runtime_deliveries,
            return_empty_replacements: &self.return_empty_replacements,
            match_plans: MatchPlansRef::Owned(&self.match_plans),
            contracts: self.contracts.as_ref(),
            quote_fragments: FragmentsRef::Owned(&self.quote_fragments),
            root: self.root,
            spans: &self.spans,
            pat_spans: &self.pat_spans,
            expansions: &self.expansions,
        }
    }

    #[inline]
    pub fn node_count(&self) -> usize {
        self.ops.len()
    }

    #[inline]
    pub fn op(&self, id: ExprId) -> RawOp {
        self.ops[id.index()]
    }

    #[inline]
    pub fn raw_data(&self, id: ExprId) -> u64 {
        self.data[id.index()]
    }

    #[inline]
    pub fn ty(&self, id: ExprId) -> TypeRef {
        self.tys.get(id)
    }

    #[inline]
    pub fn span(&self, id: ExprId) -> SourceRange {
        self.spans[id.index()]
    }

    #[inline]
    pub fn pat_span(&self, id: PatId) -> SourceRange {
        self.pat_spans[id.index()]
    }

    #[inline]
    pub fn local_meta(&self, id: LocalIdx) -> LocalMeta {
        self.locals[id.index()]
    }

    #[inline]
    pub fn expr_view(&self, id: ExprId) -> ExprView<'_> {
        decode_expr(self.ops[id.index()], self.data[id.index()], &self.extra)
    }

    #[inline]
    pub fn pat_view(&self, id: PatId) -> PatView<'_> {
        self.patterns.view(id)
    }

    /// Hot expression-array bytes (`ops + data + tys + extra`).
    pub fn hot_bytes(&self) -> usize {
        self.ops.len() * std::mem::size_of::<RawOp>()
            + self.data.len() * std::mem::size_of::<u64>()
            + self.tys.approx_bytes()
            + self.extra.len() * std::mem::size_of::<u32>()
    }

    /// Cold side-table bytes (`spans + pat_spans + expansions`).
    pub fn cold_bytes(&self) -> usize {
        self.spans.len() * std::mem::size_of::<SourceRange>()
            + self.pat_spans.len() * std::mem::size_of::<SourceRange>()
            + self.expansions.len() * std::mem::size_of::<ExpansionSource>()
    }

    /// Average hot bytes per expression node (`0.0` if empty).
    pub fn hot_bytes_per_node(&self) -> f64 {
        if self.ops.is_empty() {
            0.0
        } else {
            self.hot_bytes() as f64 / self.ops.len() as f64
        }
    }

    /// Approximate total owned heap + inline bytes (used by [`BodyIrBudget`]).
    pub fn approx_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.hot_bytes()
            + self.patterns.approx_bytes()
            + self.locals.len() * std::mem::size_of::<LocalMeta>()
            + self.env_params.len() * std::mem::size_of::<RuntimeEnvParam>()
            + self.runtime_deliveries.len() * std::mem::size_of::<RuntimeDelivery>()
            + self.return_empty_replacements.len() * std::mem::size_of::<ReturnEmptyReplacement>()
            + self
                .match_plans
                .iter()
                .map(CompactMatchPlan::approx_bytes)
                .sum::<usize>()
            + self.contracts.approx_bytes()
            + self
                .quote_fragments
                .iter()
                .map(BodyFragment::approx_bytes)
                .sum::<usize>()
            + self.cold_bytes()
    }

    /// Returns whether `header.flags` indicates runtime-dependent environments are present.
    #[inline]
    pub fn has_runtime_envs(&self) -> bool {
        self.tys.has_runtime_envs() || self.header.flags.contains(BodyFlags::HAS_RUNTIME_ENVS)
    }
}

// ============================================================================
// Zero-copy `BodyIrRef<'a>` (works identically on `&BodyIr` and `.flimg` mmap)
// ============================================================================

/// Backing representation for `match_plans` inside [`BodyIrRef<'a>`].
#[derive(Clone, Copy, Debug)]
pub enum MatchPlansRef<'a> {
    Owned(&'a [CompactMatchPlan]),
    Pod {
        dir: &'a [MatchPlanPodDirEntry],
        blob: &'a [u8],
    },
}

impl<'a> MatchPlansRef<'a> {
    #[inline]
    pub fn len(&self) -> usize {
        match self {
            Self::Owned(s) => s.len(),
            Self::Pod { dir, .. } => dir.len(),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn get(&self, idx: MatchPlanIdx) -> Result<Option<CompactMatchPlanRef<'a>>, PodError> {
        if idx.is_none() {
            return Ok(None);
        }
        let i = idx.index();
        match *self {
            Self::Owned(s) => Ok(s.get(i).map(CompactMatchPlan::as_ref)),
            Self::Pod { dir, blob } => match dir.get(i) {
                None => Ok(None),
                Some(entry) => crate::pod::decode_match_plan_pod(*entry, blob).map(Some),
            },
        }
    }
}

/// Backing representation for `quote_fragments` inside [`BodyIrRef<'a>`].
#[derive(Clone, Copy, Debug)]
pub enum FragmentsRef<'a> {
    Owned(&'a [BodyFragment]),
    Pod {
        dir: &'a [FragmentPodDirEntry],
        blob: &'a [u8],
    },
}

impl<'a> FragmentsRef<'a> {
    #[inline]
    pub fn len(&self) -> usize {
        match self {
            Self::Owned(s) => s.len(),
            Self::Pod { dir, .. } => dir.len(),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn get(&self, idx: usize) -> Result<Option<BodyFragmentRef<'a>>, PodError> {
        match *self {
            Self::Owned(s) => Ok(s.get(idx).map(BodyFragment::as_ref)),
            Self::Pod { dir, blob } => match dir.get(idx) {
                None => Ok(None),
                Some(entry) => crate::pod::decode_fragment_pod(*entry, blob).map(Some),
            },
        }
    }
}

/// Zero-copy read view over a [`BodyIr`], whether backed by an owned [`BodyIr`] or
/// demand-paged straight from a `.flimg` `mmap` section.
#[derive(Clone, Copy, Debug)]
pub struct BodyIrRef<'a> {
    pub header: BodyIrHeader,
    pub ops: &'a [RawOp],
    pub data: &'a [u64],
    pub tys: TypeRefColumnRef<'a>,
    pub extra: &'a [u32],
    pub patterns: PatternStoreRef<'a>,
    pub locals: &'a [LocalMeta],
    pub env_params: &'a [RuntimeEnvParam],
    pub runtime_deliveries: &'a [RuntimeDelivery],
    pub return_empty_replacements: &'a [ReturnEmptyReplacement],
    pub match_plans: MatchPlansRef<'a>,
    pub contracts: BodyContractsRef<'a>,
    pub quote_fragments: FragmentsRef<'a>,
    pub root: ExprId,
    pub spans: &'a [SourceRange],
    pub pat_spans: &'a [SourceRange],
    pub expansions: &'a [ExpansionSource],
}

impl<'a> BodyIrRef<'a> {
    /// Zero-copy decode of a serialized Pod `BodyIr` blob (validating magic, version,
    /// alignment, and bounds without copying hot arrays).
    #[inline]
    pub fn from_bytes(bytes: &'a [u8]) -> Result<Self, PodError> {
        crate::pod::body_ir_ref_from_bytes(bytes)
    }

    #[inline]
    pub const fn node_count(&self) -> usize {
        self.ops.len()
    }

    #[inline]
    pub fn op(&self, id: ExprId) -> RawOp {
        self.ops[id.index()]
    }

    #[inline]
    pub fn raw_data(&self, id: ExprId) -> u64 {
        self.data[id.index()]
    }

    #[inline]
    pub fn ty(&self, id: ExprId) -> TypeRef {
        self.tys.get(id)
    }

    #[inline]
    pub fn span(&self, id: ExprId) -> SourceRange {
        self.spans[id.index()]
    }

    #[inline]
    pub fn pat_span(&self, id: PatId) -> SourceRange {
        self.pat_spans[id.index()]
    }

    #[inline]
    pub fn local_meta(&self, id: LocalIdx) -> LocalMeta {
        self.locals[id.index()]
    }

    #[inline]
    pub fn expr_view(&self, id: ExprId) -> ExprView<'a> {
        decode_expr(self.ops[id.index()], self.data[id.index()], self.extra)
    }

    #[inline]
    pub fn pat_view(&self, id: PatId) -> PatView<'a> {
        self.patterns.view(id)
    }

    #[inline]
    pub fn match_plan(
        &self,
        idx: MatchPlanIdx,
    ) -> Result<Option<CompactMatchPlanRef<'a>>, PodError> {
        self.match_plans.get(idx)
    }

    #[inline]
    pub fn quote_fragment(&self, idx: usize) -> Result<Option<BodyFragmentRef<'a>>, PodError> {
        self.quote_fragments.get(idx)
    }

    /// Materialize an owned [`BodyIr`] copy (used for round-trip testing or mutation).
    pub fn to_owned(&self) -> BodyIr {
        let match_plans = (0..self.match_plans.len())
            .map(|i| {
                self.match_plans
                    .get(MatchPlanIdx::from_usize(i))
                    .expect("validated Pod match plan")
                    .expect("in-bounds match plan")
                    .to_owned()
            })
            .collect();
        let quote_fragments = (0..self.quote_fragments.len())
            .map(|i| {
                self.quote_fragments
                    .get(i)
                    .expect("validated Pod quote fragment")
                    .expect("in-bounds quote fragment")
                    .to_owned()
            })
            .collect();
        BodyIr {
            header: self.header,
            ops: self.ops.to_vec(),
            data: self.data.to_vec(),
            tys: self.tys.to_owned(),
            extra: self.extra.to_vec(),
            patterns: self.patterns.to_owned(),
            locals: self.locals.to_vec(),
            env_params: self.env_params.to_vec(),
            runtime_deliveries: self.runtime_deliveries.to_vec(),
            return_empty_replacements: self.return_empty_replacements.to_vec(),
            match_plans,
            contracts: self.contracts.to_owned(),
            quote_fragments,
            root: self.root,
            spans: self.spans.to_vec(),
            pat_spans: self.pat_spans.to_vec(),
            expansions: self.expansions.to_vec(),
        }
    }
}

// ============================================================================
// BodyIrBudget: Zig `air_bytes`-style bounded in-flight byte tracker
// ============================================================================

/// Default in-flight `BodyIr` memory cap for `luna build` / `luna test` (`64 MiB`).
pub const DEFAULT_BODY_IR_BUDGET_BYTES: usize = 64 * 1024 * 1024;

/// Thread-safe bounded in-flight byte tracker for streaming `BodyIr` handoff (`03` §二.7.2).
///
/// Tracks total bytes of live `BodyIr` instances queued for downstream codegen so `luna build`
/// caps peak `BodyIr` RAM regardless of project size.
#[derive(Debug)]
pub struct BodyIrBudget {
    in_flight_bytes: AtomicUsize,
    peak_bytes: AtomicUsize,
    max_bytes: usize,
    notify: Condvar,
    gate: Mutex<()>,
}

impl Default for BodyIrBudget {
    fn default() -> Self {
        Self::new(DEFAULT_BODY_IR_BUDGET_BYTES)
    }
}

impl BodyIrBudget {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            in_flight_bytes: AtomicUsize::new(0),
            peak_bytes: AtomicUsize::new(0),
            max_bytes,
            notify: Condvar::new(),
            gate: Mutex::new(()),
        }
    }

    #[inline]
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    #[inline]
    pub fn in_flight_bytes(&self) -> usize {
        self.in_flight_bytes.load(Ordering::Acquire)
    }

    #[inline]
    pub fn peak_bytes(&self) -> usize {
        self.peak_bytes.load(Ordering::Acquire)
    }

    #[inline]
    pub fn is_over_budget(&self) -> bool {
        self.in_flight_bytes() >= self.max_bytes
    }

    /// Account for `bytes` of in-flight `BodyIr` immediately (non-blocking), returning `true`
    /// if the total stays within `max_bytes` or `false` if back-pressure is now active
    /// (signaling the caller to steal a codegen task before producing more bodies).
    pub fn record_push(&self, bytes: usize) -> bool {
        let next = self
            .in_flight_bytes
            .fetch_add(bytes, Ordering::AcqRel)
            .saturating_add(bytes);
        self.peak_bytes.fetch_max(next, Ordering::Relaxed);
        next <= self.max_bytes
    }

    /// Try to reserve `bytes` strictly within `max_bytes` without blocking.
    /// Allows a single oversized body (`bytes > max_bytes`) when `in_flight == 0` so progress
    /// never deadlocks.
    pub fn try_acquire(&self, bytes: usize) -> Option<BodyIrBudgetLease<'_>> {
        let mut cur = self.in_flight_bytes.load(Ordering::Acquire);
        loop {
            let fits = cur.saturating_add(bytes) <= self.max_bytes || cur == 0;
            if !fits {
                return None;
            }
            let next = cur.saturating_add(bytes);
            match self.in_flight_bytes.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.peak_bytes.fetch_max(next, Ordering::Relaxed);
                    return Some(BodyIrBudgetLease {
                        budget: self,
                        bytes,
                    });
                }
                Err(observed) => cur = observed,
            }
        }
    }

    /// Block until `bytes` can be reserved within `max_bytes` (or `in_flight == 0`).
    pub fn acquire_blocking(&self, bytes: usize) -> BodyIrBudgetLease<'_> {
        if let Some(lease) = self.try_acquire(bytes) {
            return lease;
        }
        let mut guard = self.gate.lock().expect("BodyIrBudget mutex poisoned");
        loop {
            if let Some(lease) = self.try_acquire(bytes) {
                return lease;
            }
            guard = self
                .notify
                .wait(guard)
                .expect("BodyIrBudget condvar wait poisoned");
        }
    }

    /// Release `bytes` previously accounted via [`Self::record_push`], waking any blocked waiters.
    pub fn release(&self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        let prev = self.in_flight_bytes.fetch_sub(bytes, Ordering::AcqRel);
        debug_assert!(
            prev >= bytes,
            "BodyIrBudget::release underflow: prev={prev}, bytes={bytes}"
        );
        let _guard = self.gate.lock().expect("BodyIrBudget mutex poisoned");
        self.notify.notify_all();
    }
}

/// RAII lease releasing accounted bytes back to [`BodyIrBudget`] on drop.
#[derive(Debug)]
pub struct BodyIrBudgetLease<'a> {
    budget: &'a BodyIrBudget,
    bytes: usize,
}

impl BodyIrBudgetLease<'_> {
    #[inline]
    pub const fn bytes(&self) -> usize {
        self.bytes
    }

    /// Disarm this lease without releasing bytes (for manual handoff to [`BodyIrBudget::release`]).
    #[inline]
    pub fn into_raw_bytes(self) -> usize {
        let b = self.bytes;
        std::mem::forget(self);
        b
    }
}

impl Drop for BodyIrBudgetLease<'_> {
    fn drop(&mut self) {
        self.budget.release(self.bytes);
    }
}
