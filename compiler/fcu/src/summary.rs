//! Exact 96-byte Pod `FnVerificationSummary`, lock-free `SummaryStore`, and deterministic
//! Lisp-style S-expression `DisplayWithFcu` formatting (`04-downstream-no-package.md` §2.2).

use std::cell::UnsafeCell;
use std::fmt;
use std::ptr;
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

use parking_lot::Mutex;

use crate::decl_table::ChunkedOnceSlab;
use crate::fcu::Fcu;
use crate::handles::{ExtraSlice, FnSummaryId, TermId};
use crate::hash::FingerprintBuilder;

/// Callsite behavior word shared by the verifier and concrete call graph.
/// A verifier proof for this direct self edge cannot be inferred from the
/// final target alone, since resolving a trait method may introduce a cycle.
pub const CALLSITE_PROVEN_SELF_DECREASE: u32 = 1 << 8;

/// Bitflags packed into a single `u32` inside `FnVerificationSummary`.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct VerifyFlags(pub u32);

impl VerifyFlags {
    pub const EMPTY: Self = Self(0);

    pub const IS_PURE: u32 = 1 << 0;

    pub const IS_UNSAFE: u32 = 1 << 1;

    pub const IS_SPEC: u32 = 1 << 2;

    pub const HAS_TEXT_PROVENANCE: u32 = 1 << 3;

    pub const TERMINATES: u32 = 1 << 4;

    pub const NO_TRAP_OR_UNWIND: u32 = 1 << 5;

    pub const NO_FREE: u32 = 1 << 6;

    pub const NO_SYNC: u32 = 1 << 7;

    pub const MAY_ABORT_OOM: u32 = 1 << 8;

    pub const HAS_NON_DIRECT_EFFECT: u32 = 1 << 9;

    pub const HAS_DYNAMIC_CALL: u32 = 1 << 10;

    pub const CONSERVATIVE_FALLBACK: u32 = 1 << 11;

    pub const AFFINE_ONCE_VERIFIED: u32 = 1 << 12;

    pub const NEEDS_DROP_GLUE: u32 = 1 << 13;

    pub const HAS_DROP_ACROSS_UNWIND: u32 = 1 << 14;

    #[inline(always)]
    pub const fn contains(self, bits: u32) -> bool {
        (self.0 & bits) == bits
    }

    #[inline(always)]
    pub const fn with(self, bits: u32) -> Self {
        Self(self.0 | bits)
    }

    #[inline(always)]
    pub const fn without(self, bits: u32) -> Self {
        Self(self.0 & !bits)
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum SafetyLevel {
    #[default]
    Safe = 0,
    Verified = 1,
    Unsafe = 2,
}

impl SafetyLevel {
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Safe),
            1 => Some(Self::Verified),
            2 => Some(Self::Unsafe),
            _ => None,
        }
    }

    pub const fn sexpr_name(self) -> &'static str {
        match self {
            Self::Safe => "safe",
            Self::Verified => "verified",
            Self::Unsafe => "unsafe",
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum PurityTier {
    #[default]
    P0 = 0,
    P1 = 1,
    P2 = 2,
    P3 = 3,
    P4 = 4,
    P5 = 5,
}

impl PurityTier {
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::P0),
            1 => Some(Self::P1),
            2 => Some(Self::P2),
            3 => Some(Self::P3),
            4 => Some(Self::P4),
            5 => Some(Self::P5),
            _ => None,
        }
    }

    pub const fn sexpr_name(self) -> &'static str {
        match self {
            Self::P0 => "p0",
            Self::P1 => "p1",
            Self::P2 => "p2",
            Self::P3 => "p3",
            Self::P4 => "p4",
            Self::P5 => "p5",
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum MemoryEffect {
    #[default]
    None = 0,
    ArgMemRead = 1,
    ArgMemReadWrite = 2,
    ReadOnly = 3,
    Unknown = 4,
}

impl MemoryEffect {
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::None),
            1 => Some(Self::ArgMemRead),
            2 => Some(Self::ArgMemReadWrite),
            3 => Some(Self::ReadOnly),
            4 => Some(Self::Unknown),
            _ => None,
        }
    }

    pub const fn sexpr_name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ArgMemRead => "arg-mem-read",
            Self::ArgMemReadWrite => "arg-mem-read-write",
            Self::ReadOnly => "read-only",
            Self::Unknown => "unknown",
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum ContractBoundary {
    #[default]
    Private = 0,
    Public = 1,
    CaseDef = 2,
    TraitMethod = 3,
}

impl ContractBoundary {
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Private),
            1 => Some(Self::Public),
            2 => Some(Self::CaseDef),
            3 => Some(Self::TraitMethod),
            _ => None,
        }
    }

    pub const fn sexpr_name(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::Public => "public",
            Self::CaseDef => "case-def",
            Self::TraitMethod => "trait-method",
        }
    }
}

/// Stack images shared by continuation lowering and the FCU estimate.
/// Sizes follow the context switch assembly and the initial trampoline image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContinuationStackLayout {
    pub initial_image_bytes: u32,
    pub context_save_bytes: u32,
}

impl ContinuationStackLayout {
    pub const ALIGNMENT: u32 = 16;

    pub const CALL_BRIDGE_BYTES: u32 = 32;

    // SysV saves six registers, the control word area and the return address.
    // Initial entry also needs a dummy address for the ABI stack alignment.
    pub const X86_64: Self = Self {
        initial_image_bytes: 72,
        context_save_bytes: 64,
    };

    pub const AARCH64: Self = Self {
        initial_image_bytes: 176,
        context_save_bytes: 176,
    };

    pub fn suspension_bytes(self, payload_bytes: u32) -> Option<u32> {
        self.context_save_bytes
            .checked_add(Self::CALL_BRIDGE_BYTES)?
            .checked_add(payload_bytes)?
            .checked_next_multiple_of(Self::ALIGNMENT)
    }
}

impl Fcu {
    /// Unsupported continuation ABIs cannot borrow a bound from the host.
    pub fn continuation_stack_layout(&self) -> Option<ContinuationStackLayout> {
        if self.target_pointer_bits != 64 || !(self.is_target_unix() || self.target_os == "ios") {
            return None;
        }
        match self.target_arch.as_str() {
            "x86_64" | "amd64" => Some(ContinuationStackLayout::X86_64),
            "aarch64" | "aarch64_be" | "arm64" => Some(ContinuationStackLayout::AARCH64),
            _ => None,
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum StackBoundKind {
    #[default]
    Unbounded = 0,
    ExactBounded = 1,
    UpperBounded = 2,
}

impl StackBoundKind {
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Unbounded),
            1 => Some(Self::ExactBounded),
            2 => Some(Self::UpperBounded),
            _ => None,
        }
    }

    pub const fn sexpr_name(self) -> &'static str {
        match self {
            Self::Unbounded => "unbounded",
            Self::ExactBounded => "exact",
            Self::UpperBounded => "upper-bounded",
        }
    }
}

/// Exact 96-byte Pod per-function verification certificate stored in `Fcu::summaries` and
/// verbatim in `.flimg`'s `FnSummarySection` (`04-downstream-no-package.md` §2.2).
///
/// Error row (`error_row`) and algebraic effect row (`effect_row`) are strictly separated.
/// Zero heap pointers; all `u8` enum tags are raw bytes (safe for zero-copy `mmap`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FnVerificationSummary {
    /// 128-bit content hash for `DepGraph` `Dependee::FnSummary` Early Cutoff.
    pub summary_hash: [u8; 16],
    pub flags: VerifyFlags,
    pub safety_level: u8,
    pub purity_tier: u8,
    pub memory_effect: u8,
    pub boundary: u8,
    /// Certified bounded stack frame estimate in bytes (`ReflectUnary(BoundedStackBytes)`).
    pub stack_bytes: u32,
    /// `0 = Unbounded/Recursive`, `1 = ExactBounded`, `2 = UpperBounded`.
    pub stack_bound_kind: u8,
    pub _pad0: [u8; 3],

    /// Canonical interned error row & algebraic effect row (strictly separate ABIs!).
    pub error_row: TermId,
    pub effect_row: TermId,

    /// 7 compact payload slices in `SummaryStore::extra`:
    pub footprint: ExtraSlice,
    pub reachability: ExtraSlice,
    pub param_contracts: ExtraSlice,
    pub cleanup_sites: ExtraSlice,
    pub flow_elisions: ExtraSlice,
    pub text_regions: ExtraSlice,
    pub callsite_behaviors: ExtraSlice,
}

impl FnVerificationSummary {
    pub const EMPTY_SLICE: ExtraSlice = ExtraSlice { start: 0, len: 0 };

    pub const fn zeroed() -> Self {
        Self {
            summary_hash: [0u8; 16],
            flags: VerifyFlags::EMPTY,
            safety_level: SafetyLevel::Safe as u8,
            purity_tier: PurityTier::P0 as u8,
            memory_effect: MemoryEffect::None as u8,
            boundary: ContractBoundary::Private as u8,
            stack_bytes: 0,
            stack_bound_kind: StackBoundKind::Unbounded as u8,
            _pad0: [0; 3],
            error_row: TermId(0),
            effect_row: TermId(0),
            footprint: Self::EMPTY_SLICE,
            reachability: Self::EMPTY_SLICE,
            param_contracts: Self::EMPTY_SLICE,
            cleanup_sites: Self::EMPTY_SLICE,
            flow_elisions: Self::EMPTY_SLICE,
            text_regions: Self::EMPTY_SLICE,
            callsite_behaviors: Self::EMPTY_SLICE,
        }
    }

    #[inline]
    pub const fn safety_level_enum(&self) -> SafetyLevel {
        match SafetyLevel::from_u8(self.safety_level) {
            Some(v) => v,
            None => SafetyLevel::Unsafe,
        }
    }

    #[inline]
    pub const fn purity_tier_enum(&self) -> PurityTier {
        match PurityTier::from_u8(self.purity_tier) {
            Some(v) => v,
            None => PurityTier::P0,
        }
    }

    #[inline]
    pub const fn memory_effect_enum(&self) -> MemoryEffect {
        match MemoryEffect::from_u8(self.memory_effect) {
            Some(v) => v,
            None => MemoryEffect::Unknown,
        }
    }

    #[inline]
    pub const fn boundary_enum(&self) -> ContractBoundary {
        match ContractBoundary::from_u8(self.boundary) {
            Some(v) => v,
            None => ContractBoundary::Private,
        }
    }

    #[inline]
    pub const fn stack_bound_kind_enum(&self) -> StackBoundKind {
        match StackBoundKind::from_u8(self.stack_bound_kind) {
            Some(v) => v,
            None => StackBoundKind::Unbounded,
        }
    }

    #[inline]
    pub const fn hash_u128(&self) -> u128 {
        u128::from_le_bytes(self.summary_hash)
    }

    /// Recompute the canonical 128-bit `summary_hash` over all fields and resolved extra slices.
    pub fn compute_hash_with_extra<'a>(
        &self,
        resolve: impl Fn(ExtraSlice) -> &'a [u32],
    ) -> [u8; 16] {
        let mut fb = FingerprintBuilder::new();
        fb.update_u32(self.flags.0);
        fb.update_u8(self.safety_level);
        fb.update_u8(self.purity_tier);
        fb.update_u8(self.memory_effect);
        fb.update_u8(self.boundary);
        fb.update_u32(self.stack_bytes);
        fb.update_u8(self.stack_bound_kind);
        fb.update_u32(self.error_row.0);
        fb.update_u32(self.effect_row.0);
        fb.update_u32_slice(resolve(self.footprint));
        fb.update_u32_slice(resolve(self.reachability));
        fb.update_u32_slice(resolve(self.param_contracts));
        fb.update_u32_slice(resolve(self.cleanup_sites));
        fb.update_u32_slice(resolve(self.flow_elisions));
        fb.update_u32_slice(resolve(self.text_regions));
        fb.update_u32_slice(resolve(self.callsite_behaviors));
        fb.finish_128()
    }

    /// Serialize this 96-byte Pod struct verbatim to little-endian bytes.
    pub fn to_bytes(&self) -> [u8; 96] {
        let mut out = [0u8; 96];
        out[0..16].copy_from_slice(&self.summary_hash);
        out[16..20].copy_from_slice(&self.flags.0.to_le_bytes());
        out[20] = self.safety_level;
        out[21] = self.purity_tier;
        out[22] = self.memory_effect;
        out[23] = self.boundary;
        out[24..28].copy_from_slice(&self.stack_bytes.to_le_bytes());
        out[28] = self.stack_bound_kind;
        out[29..32].copy_from_slice(&self._pad0);
        out[32..36].copy_from_slice(&self.error_row.0.to_le_bytes());
        out[36..40].copy_from_slice(&self.effect_row.0.to_le_bytes());
        let slices = [
            self.footprint,
            self.reachability,
            self.param_contracts,
            self.cleanup_sites,
            self.flow_elisions,
            self.text_regions,
            self.callsite_behaviors,
        ];
        for (i, s) in slices.iter().enumerate() {
            let base = 40 + i * 8;
            out[base..base + 4].copy_from_slice(&s.start.to_le_bytes());
            out[base + 4..base + 8].copy_from_slice(&s.len.to_le_bytes());
        }
        out
    }

    /// Decode a 96-byte Pod slice into `FnVerificationSummary` safely (zero UB).
    pub fn from_bytes(bytes: &[u8; 96]) -> Self {
        let read_u32 = |off: usize| -> u32 {
            u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
        };
        let read_slice = |off: usize| -> ExtraSlice {
            ExtraSlice {
                start: read_u32(off),
                len: read_u32(off + 4),
            }
        };
        let mut summary_hash = [0u8; 16];
        summary_hash.copy_from_slice(&bytes[0..16]);
        Self {
            summary_hash,
            flags: VerifyFlags(read_u32(16)),
            safety_level: bytes[20],
            purity_tier: bytes[21],
            memory_effect: bytes[22],
            boundary: bytes[23],
            stack_bytes: read_u32(24),
            stack_bound_kind: bytes[28],
            _pad0: [bytes[29], bytes[30], bytes[31]],
            error_row: TermId(read_u32(32)),
            effect_row: TermId(read_u32(36)),
            footprint: read_slice(40),
            reachability: read_slice(48),
            param_contracts: read_slice(56),
            cleanup_sites: read_slice(64),
            flow_elisions: read_slice(72),
            text_regions: read_slice(80),
            callsite_behaviors: read_slice(88),
        }
    }
}

/// Input specification for publishing a new `FnVerificationSummary` into `SummaryStore`.
#[derive(Clone, Debug)]
pub struct SummaryInput<'a> {
    pub flags: VerifyFlags,
    pub safety_level: SafetyLevel,
    pub purity_tier: PurityTier,
    pub memory_effect: MemoryEffect,
    pub boundary: ContractBoundary,
    pub stack_bytes: u32,
    pub stack_bound_kind: StackBoundKind,
    pub error_row: TermId,
    pub effect_row: TermId,
    pub footprint: &'a [u32],
    pub reachability: &'a [u32],
    pub param_contracts: &'a [u32],
    pub cleanup_sites: &'a [u32],
    pub flow_elisions: &'a [u32],
    pub text_regions: &'a [u32],
    pub callsite_behaviors: &'a [u32],
}

impl Default for SummaryInput<'_> {
    fn default() -> Self {
        Self {
            flags: VerifyFlags::EMPTY,
            safety_level: SafetyLevel::Safe,
            purity_tier: PurityTier::P0,
            memory_effect: MemoryEffect::None,
            boundary: ContractBoundary::Private,
            stack_bytes: 0,
            stack_bound_kind: StackBoundKind::Unbounded,
            error_row: TermId(0),
            effect_row: TermId(0),
            footprint: &[],
            reachability: &[],
            param_contracts: &[],
            cleanup_sites: &[],
            flow_elisions: &[],
            text_regions: &[],
            callsite_behaviors: &[],
        }
    }
}

// ── Chunked Append-Only `summary_extra` Pool + `SummaryStore` ───────────────

const EXTRA_CHUNK_SHIFT: u32 = 14;

const EXTRA_CHUNK_LEN: usize = 1 << EXTRA_CHUNK_SHIFT; // 16,384 u32s = 64 KiB

const MAX_EXTRA_CHUNKS: usize = 1024; // 16M u32 words = 64 MiB

/// Bit 31 in `ExtraSlice.start` marks oversized slices stored in `large_extras`
/// (normal chunked offsets fit strictly in `0..(1 << 24)`).
const LARGE_EXTRA_FLAG: u32 = 1 << 31;

struct ExtraWordChunk {
    words: Box<[UnsafeCell<u32>]>,
}

impl ExtraWordChunk {
    fn new_boxed() -> Box<Self> {
        let mut v = Vec::with_capacity(EXTRA_CHUNK_LEN);
        for _ in 0..EXTRA_CHUNK_LEN {
            v.push(UnsafeCell::new(0));
        }
        Box::new(Self {
            words: v.into_boxed_slice(),
        })
    }
}

/// Concurrent append-only storage for `FnVerificationSummary` headers and contiguous `summary_extra`
/// `[u32]` payload slices (`04-downstream-no-package.md` §2.2).
///
/// Readers access published summaries and extra slices 100% lock-free.
pub struct SummaryStore {
    summaries: ChunkedOnceSlab<FnVerificationSummary>,
    next_id: AtomicU32,
    extra_chunks: Box<[AtomicPtr<ExtraWordChunk>; MAX_EXTRA_CHUNKS]>,
    extra_write_lock: Mutex<u32>, // guarded write cursor for `summary_extra`
    large_extras: ChunkedOnceSlab<Box<[u32]>>,
    next_large_extra: AtomicU32,
}

unsafe impl Send for SummaryStore {}

unsafe impl Sync for SummaryStore {}

impl SummaryStore {
    pub fn new() -> Self {
        let mut vec = Vec::with_capacity(MAX_EXTRA_CHUNKS);
        for _ in 0..MAX_EXTRA_CHUNKS {
            vec.push(AtomicPtr::new(ptr::null_mut()));
        }
        let extra_chunks: Box<[AtomicPtr<ExtraWordChunk>; MAX_EXTRA_CHUNKS]> = vec
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("exact MAX_EXTRA_CHUNKS"));
        Self {
            summaries: ChunkedOnceSlab::new(),
            next_id: AtomicU32::new(0),
            extra_chunks,
            extra_write_lock: Mutex::new(0),
            large_extras: ChunkedOnceSlab::new(),
            next_large_extra: AtomicU32::new(0),
        }
    }

    #[inline]
    pub fn len(&self) -> u32 {
        self.next_id.load(Ordering::Acquire)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Append a contiguous `[u32]` slice to `summary_extra` (never straddling chunk boundaries).
    /// Slices larger than `EXTRA_CHUNK_LEN` (or beyond normal chunk capacity) are stored in the
    /// lock-free `large_extras` slab (issues/0380).
    pub fn push_extra(&self, words: &[u32]) -> ExtraSlice {
        if words.is_empty() {
            return FnVerificationSummary::EMPTY_SLICE;
        }
        if words.len() > EXTRA_CHUNK_LEN {
            return self.push_large_extra(words);
        }
        let mut cursor = self.extra_write_lock.lock();
        let mut pos = *cursor as usize;
        let in_chunk = pos & (EXTRA_CHUNK_LEN - 1);
        if in_chunk + words.len() > EXTRA_CHUNK_LEN {
            // Advance to next chunk boundary so the returned slice is always contiguous!
            pos = ((pos >> EXTRA_CHUNK_SHIFT) + 1) << EXTRA_CHUNK_SHIFT;
        }
        let chunk_idx = pos >> EXTRA_CHUNK_SHIFT;
        if chunk_idx >= MAX_EXTRA_CHUNKS {
            drop(cursor);
            return self.push_large_extra(words);
        }
        let offset = pos & (EXTRA_CHUNK_LEN - 1);
        let chunk_ptr = self.ensure_extra_chunk(chunk_idx);
        // SAFETY: Holding `extra_write_lock` guarantees exclusive write to `[offset..offset+len)`.
        // `UnsafeCell<u32>` is `#[repr(transparent)]` over `u32`.
        unsafe {
            let chunk = &*chunk_ptr;
            std::ptr::copy_nonoverlapping(words.as_ptr(), chunk.words[offset].get(), words.len());
        }
        *cursor = (pos + words.len()) as u32;
        ExtraSlice {
            start: pos as u32,
            len: words.len() as u32,
        }
    }

    fn push_large_extra(&self, words: &[u32]) -> ExtraSlice {
        let idx = self.next_large_extra.fetch_add(1, Ordering::AcqRel);
        assert!(idx < LARGE_EXTRA_FLAG, "SummaryStore large_extras overflow");
        self.large_extras
            .publish(idx, words.to_vec().into_boxed_slice());
        ExtraSlice {
            start: LARGE_EXTRA_FLAG | idx,
            len: words.len() as u32,
        }
    }

    /// Lock-free O(1) read of a previously published `ExtraSlice` in `summary_extra`.
    #[inline]
    pub fn extra_slice(&self, slice: ExtraSlice) -> &[u32] {
        if slice.len == 0 {
            return &[];
        }
        if (slice.start & LARGE_EXTRA_FLAG) != 0 {
            let idx = slice.start & !LARGE_EXTRA_FLAG;
            return self
                .large_extras
                .get(idx)
                .map(|b| b.as_ref())
                .expect("published large summary_extra slice");
        }
        let pos = slice.start as usize;
        let chunk_idx = pos >> EXTRA_CHUNK_SHIFT;
        let offset = pos & (EXTRA_CHUNK_LEN - 1);
        let len = slice.len as usize;
        let chunk_ptr = self.extra_chunks[chunk_idx].load(Ordering::Acquire);
        debug_assert!(!chunk_ptr.is_null());
        debug_assert!(offset + len <= EXTRA_CHUNK_LEN);
        // SAFETY: Written before `FnVerificationSummary` was Release-published; chunks live until `Drop`.
        unsafe {
            let base = (*chunk_ptr).words[offset].get() as *const u32;
            std::slice::from_raw_parts(base, len)
        }
    }

    /// Publish a new `FnVerificationSummary`, computing its canonical 128-bit `summary_hash`
    /// and returning its dense `FnSummaryId`.
    pub fn publish(&self, input: &SummaryInput<'_>) -> FnSummaryId {
        let footprint = self.push_extra(input.footprint);
        let reachability = self.push_extra(input.reachability);
        let param_contracts = self.push_extra(input.param_contracts);
        let cleanup_sites = self.push_extra(input.cleanup_sites);
        let flow_elisions = self.push_extra(input.flow_elisions);
        let text_regions = self.push_extra(input.text_regions);
        let callsite_behaviors = self.push_extra(input.callsite_behaviors);

        let mut summary = FnVerificationSummary {
            summary_hash: [0u8; 16],
            flags: input.flags,
            safety_level: input.safety_level as u8,
            purity_tier: input.purity_tier as u8,
            memory_effect: input.memory_effect as u8,
            boundary: input.boundary as u8,
            stack_bytes: input.stack_bytes,
            stack_bound_kind: input.stack_bound_kind as u8,
            _pad0: [0; 3],
            error_row: input.error_row,
            effect_row: input.effect_row,
            footprint,
            reachability,
            param_contracts,
            cleanup_sites,
            flow_elisions,
            text_regions,
            callsite_behaviors,
        };
        summary.summary_hash = summary.compute_hash_with_extra(|s| self.extra_slice(s));
        let id = FnSummaryId(self.next_id.fetch_add(1, Ordering::AcqRel));
        self.summaries.publish(id.0, summary);
        id
    }

    /// Lock-free O(1) lookup of an immutable `FnVerificationSummary`.
    #[inline(always)]
    pub fn get(&self, id: FnSummaryId) -> Option<&FnVerificationSummary> {
        if id.is_none() {
            return None;
        }
        self.summaries.get(id.0)
    }

    fn ensure_extra_chunk(&self, chunk_idx: usize) -> *mut ExtraWordChunk {
        let cur = self.extra_chunks[chunk_idx].load(Ordering::Acquire);
        if !cur.is_null() {
            return cur;
        }
        let raw = Box::into_raw(ExtraWordChunk::new_boxed());
        match self.extra_chunks[chunk_idx].compare_exchange(
            ptr::null_mut(),
            raw,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => raw,
            Err(winner) => {
                unsafe { drop(Box::from_raw(raw)) };
                winner
            }
        }
    }
}

impl Default for SummaryStore {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for SummaryStore {
    fn drop(&mut self) {
        for slot in self.extra_chunks.iter_mut() {
            let ptr = *slot.get_mut();
            if !ptr.is_null() {
                unsafe { drop(Box::from_raw(ptr)) };
            }
        }
    }
}

// ── Deterministic Lisp-Style S-Expression `DisplayWithFcu` ──────────────────

/// Context-carrying S-expression formatter (`AGENTS.md` §5 & `04-downstream-no-package.md` §1.2).
pub struct DisplayWithFcu<'a, T: ?Sized>(pub &'a Fcu, pub &'a T);

fn write_flag_list(f: &mut fmt::Formatter<'_>, flags: VerifyFlags) -> fmt::Result {
    const NAMES: &[(u32, &str)] = &[
        (VerifyFlags::IS_PURE, "pure"),
        (VerifyFlags::IS_UNSAFE, "unsafe"),
        (VerifyFlags::IS_SPEC, "spec"),
        (VerifyFlags::HAS_TEXT_PROVENANCE, "text-provenance"),
        (VerifyFlags::TERMINATES, "terminates"),
        (VerifyFlags::NO_TRAP_OR_UNWIND, "no-trap-or-unwind"),
        (VerifyFlags::NO_FREE, "no-free"),
        (VerifyFlags::NO_SYNC, "no-sync"),
        (VerifyFlags::MAY_ABORT_OOM, "may-abort-oom"),
        (VerifyFlags::HAS_NON_DIRECT_EFFECT, "non-direct-effect"),
        (VerifyFlags::HAS_DYNAMIC_CALL, "dynamic-call"),
        (VerifyFlags::CONSERVATIVE_FALLBACK, "conservative-fallback"),
        (VerifyFlags::AFFINE_ONCE_VERIFIED, "affine-once-verified"),
        (VerifyFlags::NEEDS_DROP_GLUE, "needs-drop-glue"),
        (VerifyFlags::HAS_DROP_ACROSS_UNWIND, "drop-across-unwind"),
    ];
    f.write_str("(flags")?;
    for &(bit, name) in NAMES {
        if flags.contains(bit) {
            write!(f, " {name}")?;
        }
    }
    f.write_str(")")
}

fn write_u32_slice_sexpr(f: &mut fmt::Formatter<'_>, label: &str, words: &[u32]) -> fmt::Result {
    write!(f, "({label}")?;
    for &w in words {
        write!(f, " {w}")?;
    }
    f.write_str(")")
}

impl fmt::Display for FnVerificationSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(fn-verification-summary ")?;
        f.write_str("(hash \"")?;
        for b in self.summary_hash {
            write!(f, "{b:02x}")?;
        }
        f.write_str("\") ")?;
        write_flag_list(f, self.flags)?;
        write!(
            f,
            " (safety {}) (purity {}) (memory-effect {}) (boundary {}) (stack {} {}) (error-row {}) (effect-row {}))",
            self.safety_level_enum().sexpr_name(),
            self.purity_tier_enum().sexpr_name(),
            self.memory_effect_enum().sexpr_name(),
            self.boundary_enum().sexpr_name(),
            self.stack_bytes,
            self.stack_bound_kind_enum().sexpr_name(),
            self.error_row.0,
            self.effect_row.0,
        )
    }
}

impl fmt::Display for DisplayWithFcu<'_, FnVerificationSummary> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let fcu = self.0;
        let s = self.1;
        f.write_str("(fn-verification-summary ")?;
        f.write_str("(hash \"")?;
        for b in s.summary_hash {
            write!(f, "{b:02x}")?;
        }
        f.write_str("\") ")?;
        write_flag_list(f, s.flags)?;
        write!(
            f,
            " (safety {}) (purity {}) (memory-effect {}) (boundary {}) (stack {} {}) (error-row {}) (effect-row {}) ",
            s.safety_level_enum().sexpr_name(),
            s.purity_tier_enum().sexpr_name(),
            s.memory_effect_enum().sexpr_name(),
            s.boundary_enum().sexpr_name(),
            s.stack_bytes,
            s.stack_bound_kind_enum().sexpr_name(),
            s.error_row.0,
            s.effect_row.0,
        )?;
        write_u32_slice_sexpr(f, "footprint", fcu.summaries.extra_slice(s.footprint))?;
        f.write_str(" ")?;
        write_u32_slice_sexpr(f, "reachability", fcu.summaries.extra_slice(s.reachability))?;
        f.write_str(" ")?;
        write_u32_slice_sexpr(
            f,
            "param-contracts",
            fcu.summaries.extra_slice(s.param_contracts),
        )?;
        f.write_str(" ")?;
        write_u32_slice_sexpr(
            f,
            "cleanup-sites",
            fcu.summaries.extra_slice(s.cleanup_sites),
        )?;
        f.write_str(" ")?;
        write_u32_slice_sexpr(
            f,
            "flow-elisions",
            fcu.summaries.extra_slice(s.flow_elisions),
        )?;
        f.write_str(" ")?;
        write_u32_slice_sexpr(f, "text-regions", fcu.summaries.extra_slice(s.text_regions))?;
        f.write_str(" ")?;
        write_u32_slice_sexpr(
            f,
            "callsite-behaviors",
            fcu.summaries.extra_slice(s.callsite_behaviors),
        )?;
        f.write_str(")")
    }
}

const _: () = {
    assert!(std::mem::size_of::<FnVerificationSummary>() == 96);
    assert!(std::mem::align_of::<FnVerificationSummary>() == 4);
};
