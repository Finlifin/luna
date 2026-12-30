//! Dense chunked declaration catalog (`DenseDeclTable`) and pointer-stable lock-free
//! `ChunkedOnceSlab<T>` (`02-fcu-and-concurrency.md` §2.2.2).
//!
//! Replaces 40+ `BTreeMap<OwnerId, _>` / `CowArc` tables from legacy `Checker` with dense
//! SoA slabs indexed directly by `DeclId(u32)` — hot and cold columns are strictly separated.

use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
use std::ptr;
use std::sync::atomic::{AtomicPtr, AtomicU8, AtomicU32, AtomicU64, Ordering};

use bitflags::bitflags;
use parking_lot::RwLock;
use rustc_hash::FxHashMap;
use semantic_pool::{NominalKind, TermData};
use smallvec::SmallVec;

use crate::handles::{
    BodyIrHandle, DeclId, ExtraSlice, FileId, FnSummaryId, ModuleId, OptDeclId, OptSymId,
    OptTermId, PackageId, SourceSpan, StableDefHash128, SymId, TermId,
};
use crate::summary::{ContractBoundary, SafetyLevel};
use crate::unit::AnalUnit;

// ── ChunkedOnceSlab<T> ──────────────────────────────────────────────────────

pub const SLAB_CHUNK_SHIFT: u32 = 12;

pub const SLAB_CHUNK_LEN: usize = 1 << SLAB_CHUNK_SHIFT; // 4,096 entries/chunk

pub const MAX_SLAB_CHUNKS: usize = 256; // 1,048,576 decls max

const ONCE_EMPTY: u8 = 0;

const ONCE_WRITING: u8 = 1;

const ONCE_PUBLISHED: u8 = 2;

/// Write-once slot published by the single-flight owner of an `AnalUnit`.
/// Readers that completed `ensure_*` read with a single `Acquire` load — zero locks!
#[repr(C)]
pub struct OnceSlot<T> {
    state: AtomicU8,
    value: UnsafeCell<MaybeUninit<T>>,
}

impl<T> OnceSlot<T> {
    #[inline]
    fn new_empty() -> Self {
        Self {
            state: AtomicU8::new(ONCE_EMPTY),
            value: UnsafeCell::new(MaybeUninit::uninit()),
        }
    }

    #[inline(always)]
    pub fn get(&self) -> Option<&T> {
        if self.state.load(Ordering::Acquire) == ONCE_PUBLISHED {
            // SAFETY: Published via Release store after `value` was fully initialized.
            Some(unsafe { (*self.value.get()).assume_init_ref() })
        } else {
            None
        }
    }

    /// Publish `val` into this slot (idempotent if already published).
    pub fn publish(&self, val: T) -> &T {
        loop {
            match self.state.compare_exchange_weak(
                ONCE_EMPTY,
                ONCE_WRITING,
                Ordering::Acquire,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    // SAFETY: Exclusive writer while `state == ONCE_WRITING`.
                    unsafe {
                        (*self.value.get()).write(val);
                    }
                    self.state.store(ONCE_PUBLISHED, Ordering::Release);
                    // SAFETY: Just initialized and published.
                    return unsafe { (*self.value.get()).assume_init_ref() };
                }
                Err(ONCE_PUBLISHED) => {
                    // SAFETY: Already initialized and published.
                    return unsafe { (*self.value.get()).assume_init_ref() };
                }
                Err(_) => {
                    std::hint::spin_loop();
                }
            }
        }
    }
}

impl<T> Drop for OnceSlot<T> {
    fn drop(&mut self) {
        if *self.state.get_mut() == ONCE_PUBLISHED {
            // SAFETY: Exclusively owned in Drop and was initialized.
            unsafe {
                self.value.get_mut().assume_init_drop();
            }
        }
    }
}

struct OnceChunk<T> {
    slots: Box<[OnceSlot<T>]>,
}

impl<T> OnceChunk<T> {
    fn new_boxed() -> Box<Self> {
        let mut slots = Vec::with_capacity(SLAB_CHUNK_LEN);
        for _ in 0..SLAB_CHUNK_LEN {
            slots.push(OnceSlot::new_empty());
        }
        Box::new(Self {
            slots: slots.into_boxed_slice(),
        })
    }
}

/// Fixed-size chunked append-only slab guaranteeing pointer stability for lock-free concurrent reads.
pub struct ChunkedOnceSlab<T> {
    chunks: Box<[AtomicPtr<OnceChunk<T>>; MAX_SLAB_CHUNKS]>,
    publish_count: AtomicU64,
}

// SAFETY: Slots are synchronized via Acquire/Release `state`; chunks are freed only in `Drop`.
unsafe impl<T: Send + Sync> Send for ChunkedOnceSlab<T> {}

unsafe impl<T: Send + Sync> Sync for ChunkedOnceSlab<T> {}

impl<T> ChunkedOnceSlab<T> {
    pub fn new() -> Self {
        let mut vec = Vec::with_capacity(MAX_SLAB_CHUNKS);
        for _ in 0..MAX_SLAB_CHUNKS {
            vec.push(AtomicPtr::new(ptr::null_mut()));
        }
        let chunks: Box<[AtomicPtr<OnceChunk<T>>; MAX_SLAB_CHUNKS]> = vec
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("exact MAX_SLAB_CHUNKS"));
        Self {
            chunks,
            publish_count: AtomicU64::new(0),
        }
    }

    #[inline(always)]
    pub fn publish_count(&self) -> u64 {
        self.publish_count.load(Ordering::Acquire)
    }

    #[inline(always)]
    pub fn get(&self, index: u32) -> Option<&T> {
        let chunk_idx = (index as usize) >> SLAB_CHUNK_SHIFT;
        if chunk_idx >= MAX_SLAB_CHUNKS {
            return None;
        }
        let chunk_ptr = self.chunks[chunk_idx].load(Ordering::Acquire);
        if chunk_ptr.is_null() {
            return None;
        }
        let offset = (index as usize) & (SLAB_CHUNK_LEN - 1);
        // SAFETY: Chunk pointer is valid until `ChunkedOnceSlab::drop`.
        unsafe { (*chunk_ptr).slots[offset].get() }
    }

    pub fn publish(&self, index: u32, value: T) -> &T {
        let chunk_idx = (index as usize) >> SLAB_CHUNK_SHIFT;
        let offset = (index as usize) & (SLAB_CHUNK_LEN - 1);
        assert!(
            chunk_idx < MAX_SLAB_CHUNKS,
            "ChunkedOnceSlab index {index} exceeds max capacity"
        );
        let chunk_ptr = self.ensure_chunk(chunk_idx);
        // SAFETY: Chunk pointer is valid until `ChunkedOnceSlab::drop`.
        let slot = unsafe { (*chunk_ptr).slots[offset].publish(value) };
        self.publish_count.fetch_add(1, Ordering::Release);
        slot
    }

    fn ensure_chunk(&self, chunk_idx: usize) -> *mut OnceChunk<T> {
        let cur = self.chunks[chunk_idx].load(Ordering::Acquire);
        if !cur.is_null() {
            return cur;
        }
        let raw = Box::into_raw(OnceChunk::new_boxed());
        match self.chunks[chunk_idx].compare_exchange(
            ptr::null_mut(),
            raw,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => raw,
            Err(winner) => {
                // SAFETY: `raw` was never published.
                unsafe { drop(Box::from_raw(raw)) };
                winner
            }
        }
    }
}

impl<T> Default for ChunkedOnceSlab<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Drop for ChunkedOnceSlab<T> {
    fn drop(&mut self) {
        for slot in self.chunks.iter_mut() {
            let ptr = *slot.get_mut();
            if !ptr.is_null() {
                // SAFETY: Exclusively owned in `Drop`.
                unsafe { drop(Box::from_raw(ptr)) };
            }
        }
    }
}

/// Chunked atomic `BodyIrHandle` slab supporting streaming drop in `luna check`.
pub struct ChunkedBodyRefSlab {
    chunks: Box<[AtomicPtr<Box<[AtomicU32]>>; MAX_SLAB_CHUNKS]>,
}

unsafe impl Send for ChunkedBodyRefSlab {}

unsafe impl Sync for ChunkedBodyRefSlab {}

impl ChunkedBodyRefSlab {
    pub fn new() -> Self {
        let mut vec = Vec::with_capacity(MAX_SLAB_CHUNKS);
        for _ in 0..MAX_SLAB_CHUNKS {
            vec.push(AtomicPtr::new(ptr::null_mut()));
        }
        let chunks: Box<[AtomicPtr<Box<[AtomicU32]>>; MAX_SLAB_CHUNKS]> = vec
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("exact MAX_SLAB_CHUNKS"));
        Self { chunks }
    }

    #[inline]
    pub fn get(&self, index: u32) -> BodyIrHandle {
        let chunk_idx = (index as usize) >> SLAB_CHUNK_SHIFT;
        if chunk_idx >= MAX_SLAB_CHUNKS {
            return BodyIrHandle::NONE;
        }
        let ptr = self.chunks[chunk_idx].load(Ordering::Acquire);
        if ptr.is_null() {
            return BodyIrHandle::NONE;
        }
        let offset = (index as usize) & (SLAB_CHUNK_LEN - 1);
        // SAFETY: Valid until `Drop`.
        BodyIrHandle(unsafe { (*ptr)[offset].load(Ordering::Acquire) })
    }

    pub fn set(&self, index: u32, handle: BodyIrHandle) -> BodyIrHandle {
        let chunk_idx = (index as usize) >> SLAB_CHUNK_SHIFT;
        let offset = (index as usize) & (SLAB_CHUNK_LEN - 1);
        assert!(chunk_idx < MAX_SLAB_CHUNKS);
        let ptr = self.ensure_chunk(chunk_idx);
        // SAFETY: Valid until `Drop`.
        BodyIrHandle(unsafe { (*ptr)[offset].swap(handle.0, Ordering::AcqRel) })
    }

    fn ensure_chunk(&self, chunk_idx: usize) -> *mut Box<[AtomicU32]> {
        let cur = self.chunks[chunk_idx].load(Ordering::Acquire);
        if !cur.is_null() {
            return cur;
        }
        let mut slots = Vec::with_capacity(SLAB_CHUNK_LEN);
        for _ in 0..SLAB_CHUNK_LEN {
            slots.push(AtomicU32::new(BodyIrHandle::NONE.0));
        }
        let raw = Box::into_raw(Box::new(slots.into_boxed_slice()));
        match self.chunks[chunk_idx].compare_exchange(
            ptr::null_mut(),
            raw,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => raw,
            Err(winner) => {
                // SAFETY: Never published.
                unsafe { drop(Box::from_raw(raw)) };
                winner
            }
        }
    }
}

impl Default for ChunkedBodyRefSlab {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ChunkedBodyRefSlab {
    fn drop(&mut self) {
        for slot in self.chunks.iter_mut() {
            let ptr = *slot.get_mut();
            if !ptr.is_null() {
                unsafe { drop(Box::from_raw(ptr)) };
            }
        }
    }
}

// ── Declaration Metadata & Per-Column Payload Types ─────────────────────────

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum DeclKind {
    Function = 0,
    Method = 1,
    OpenFn = 2,
    Struct = 3,
    Enum = 4,
    Newtype = 5,
    TypeAlias = 6,
    Trait = 7,
    Impl = 8,
    AssocType = 9,
    AssocConst = 10,
    Const = 11,
    Static = 12,
    Effect = 13,
    EffectOp = 14,
    NormalFormHead = 15,
    CodeGenerator = 16,
    PatternGenerator = 17,
    DataConsumer = 18,
    ComptimeBlock = 19,
    Test = 20,
    Module = 21,
    SyntheticEnum = 22,
    SyntheticStruct = 23,
    Union = 24,
    WhereTemplate = 25,
}

/// Shared classification vocabulary for proposition solving and VM calls.
pub fn type_kind_query(name: &str) -> Option<body_ir::TypeKindQuery> {
    use body_ir::TypeKindQuery as Query;
    match name {
        "is_bool" | "is_boolean" => Some(Query::Boolean),
        "is_char" => Some(Query::Char),
        "is_symbol" => Some(Query::Symbol),
        "is_int" | "is_integer" => Some(Query::Integer),
        "is_signed" | "is_signed_int" | "is_signed_integer" => Some(Query::SignedInteger),
        "is_unsigned" | "is_unsigned_int" | "is_unsigned_integer" => Some(Query::UnsignedInteger),
        "is_float" | "is_floating_point" => Some(Query::FloatingPoint),
        "is_record" | "is_anonymous_record" => Some(Query::Record),
        "is_module" => Some(Query::Module),
        "is_tuple" => Some(Query::Tuple),
        "is_pointer" => Some(Query::Pointer),
        "is_fn" | "is_function" => Some(Query::Function),
        _ => nominal_predicate_kind(name).map(|kind| match kind {
            NominalKind::Struct => Query::NominalStruct,
            NominalKind::Enum => Query::NominalEnum,
            NominalKind::Newtype => Query::NominalNewtype,
            NominalKind::Union => Query::Union,
        }),
    }
}

/// Nominal axis queried by a `Type.predicates` method, before or after specialization.
pub fn nominal_predicate_kind(name: &str) -> Option<NominalKind> {
    match name {
        "is_struct" => Some(NominalKind::Struct),
        "is_enum" => Some(NominalKind::Enum),
        "is_union" => Some(NominalKind::Union),
        "is_newtype" => Some(NominalKind::Newtype),
        _ => None,
    }
}

/// An unresolved head must stay undecided. Arguments need not be closed to
/// classify a known nominal head, and a normal form keeps its own identity.
pub fn matches_nominal_kind(
    subject: TermData,
    expected: NominalKind,
    resolve: impl FnOnce(DeclId) -> Option<NominalKind>,
) -> Option<bool> {
    match subject {
        TermData::Nominal { decl, .. } => resolve(decl).map(|kind| kind == expected),
        TermData::Rigid { .. }
        | TermData::Bound { .. }
        | TermData::Hole { .. }
        | TermData::DomainMarker(_)
        | TermData::ComptimeCall { .. }
        | TermData::AssociatedType { .. }
        | TermData::FieldType { .. } => None,
        _ => Some(false),
    }
}

impl DeclKind {
    pub const fn nominal_kind(self) -> Option<NominalKind> {
        match self {
            Self::Struct | Self::SyntheticStruct => Some(NominalKind::Struct),
            Self::Enum | Self::SyntheticEnum => Some(NominalKind::Enum),
            Self::Union => Some(NominalKind::Union),
            Self::Newtype => Some(NominalKind::Newtype),
            _ => None,
        }
    }

    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Function),
            1 => Some(Self::Method),
            2 => Some(Self::OpenFn),
            3 => Some(Self::Struct),
            4 => Some(Self::Enum),
            5 => Some(Self::Newtype),
            6 => Some(Self::TypeAlias),
            7 => Some(Self::Trait),
            8 => Some(Self::Impl),
            9 => Some(Self::AssocType),
            10 => Some(Self::AssocConst),
            11 => Some(Self::Const),
            12 => Some(Self::Static),
            13 => Some(Self::Effect),
            14 => Some(Self::EffectOp),
            15 => Some(Self::NormalFormHead),
            16 => Some(Self::CodeGenerator),
            17 => Some(Self::PatternGenerator),
            18 => Some(Self::DataConsumer),
            19 => Some(Self::ComptimeBlock),
            20 => Some(Self::Test),
            21 => Some(Self::Module),
            22 => Some(Self::SyntheticEnum),
            23 => Some(Self::SyntheticStruct),
            24 => Some(Self::Union),
            25 => Some(Self::WhereTemplate),
            _ => None,
        }
    }
}

bitflags! {
    /// Dense 32-bit per-declaration flags replacing multiple legacy `BTreeSet<OwnerId>`s.
    #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
    pub struct DeclFlags: u32 {
        const IS_PUBLIC                  = 1 << 0;
        const IS_COMPTIME                = 1 << 1;
        const IS_PURE                    = 1 << 2;
        const IS_UNSAFE                  = 1 << 3;
        const IS_SPEC                    = 1 << 4;
        const IS_INLINE                  = 1 << 5;
        const IS_GENERIC                 = 1 << 6;
        const IS_OPEN                    = 1 << 7;
        const IS_TRANSPARENT             = 1 << 8;
        const IS_OPEN_TRAIT_FORWARDER    = 1 << 9;
        const COMPTIME_FN_LOCAL          = 1 << 10;
        const IS_INTERNAL_RETURN_PACKET  = 1 << 11;
        const IS_FORMED_NULLARY          = 1 << 12;
        const VOLATILE                   = 1 << 13;
        const NAMED_IMPL                 = 1 << 14;
        const C_ABI                      = 1 << 15;
        const PACKED                     = 1 << 16;
        const IS_SYNTHETIC               = 1 << 17;
        const SYSTEM_ABI                 = 1 << 18;
        const C_VARIADIC                 = 1 << 19;
        const WEAK_LINKAGE               = 1 << 20;
        const STDCALL_ABI                = 1 << 21;
        const WIN64_ABI                  = 1 << 22;
        const SYSV64_ABI                 = 1 << 23;
        const IS_DIRECT_PASSING          = 1 << 24;
        const IS_ASYNC_EFFECT            = 1 << 25;
        /// Lexical impl or one of its members. Retain the declaration identity
        /// for checked calls without exporting a global candidate or name.
        const IS_LOCAL_IMPL              = 1 << 26;
        /// Function signature implemented by case arms in its lexical scope.
        const HAS_CASE_BODY              = 1 << 27;
        /// Declaration explicitly marked `private` (restricted to declaring module subtree).
        const IS_PRIVATE                 = 1 << 28;
        /// `newtype` whose underlying representation is explicitly public (`= pub T`, DR-0021).
        const NEWTYPE_PUB_REPR           = 1 << 29;
        /// Explicit negative trait implementation (`impl not C for T where ...`, DR-0013 A1).
        const IS_NEGATIVE_IMPL           = 1 << 30;
        /// Explicitly mutable global static (`static var id: T (= init)?`, DR-0016).
        const IS_MUTABLE_STATIC          = 1 << 31;
    }
}

bitflags! {
    /// Compact 64-bit declaration attribute summary bits (`AnalUnit::DeclSig`).
    #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
    pub struct DeclAttrBits: u64 {
        const INLINE_ALWAYS   = 1 << 0;
        const INLINE_NEVER    = 1 << 1;
        const COLD            = 1 << 2;
        const NO_MANGLE       = 1 << 3;
        const EXPORT_C        = 1 << 4;
        const PURE_COMPTIME   = 1 << 6;
        const VERIFIED        = 1 << 7;
        const TRACK_CALLER    = 1 << 8;
        const MUST_USE        = 1 << 9;
        const DEPRECATED      = 1 << 10;
        const TEST            = 1 << 11;
        const DERIVE_STRATEGY = 1 << 12;
        const PURITY_P0       = 1 << 13;
        const PURITY_P1       = 1 << 14;
        const PURITY_P2       = 1 << 15;
        const PURITY_P3       = 1 << 16;
        const PURITY_P4       = 1 << 17;
        const PURITY_P5       = 1 << 18;
        const PIPELINE        = 1 << 19;
        /// Callable signature has at least one variadic ordinary parameter (`...x`).
        const HAS_VARIADIC_PARAM = 1 << 20;
        /// Callable signature has at least one optional (`.x = ...`) or implicit parameter.
        const HAS_OPTIONAL_OR_IMPLICIT_PARAM = 1 << 21;
        /// Callable signature has at least one variadic clause parameter (`...Ts`).
        const HAS_VARIADIC_CLAUSE = 1 << 22;
        /// Callable declaration carries the `quote` modifier (`quote fn`).
        const IS_QUOTE_FN = 1 << 23;
        /// Callable declaration has a non-empty HIR body (not a pure `extern`/abstract declaration).
        const HAS_HIR_BODY = 1 << 24;
        /// Sentinel indicating signature-shape summary bits (`1 << 20..24`) were populated.
        const HAS_SIG_SHAPE_BITS = 1 << 25;
        /// The direct pointee of runtime parameter zero is a read-only value input.
        const VALUE_RECEIVER  = 1 << 26;
        /// The declared preconditions include value expressions which
        /// require concrete comptime arguments before they can be folded.
        const DEFERRED_PREDICATE = 1 << 27;
        const ABI_C = 1 << 28;
        const ABI_SYSTEM = 1 << 29;
        const ABI_STDCALL = 1 << 30;
        const ABI_WIN64 = 1 << 31;
        const ABI_SYSV64 = 1 << 32;
        const ABI_VARIADIC = 1 << 33;
        /// The complete return view is a single, unprojected formal.
        /// Reach(slot, []) alone can summarize a wider target union.
        const SOLE_PARAMETER_REACH = 1 << 34;
        const DIRECT_PASSING = 1 << 35;
        const VOLATILE = 1 << 36;
    }
}

impl DeclAttrBits {
    /// Combine evaluated source attributes with flags supplied by synthetic
    /// declarations or imported metadata before inspecting the function ABI.
    pub fn function_flags(self, mut flags: DeclFlags) -> DeclFlags {
        for (attr, flag) in [
            (Self::ABI_C, DeclFlags::C_ABI),
            (Self::ABI_SYSTEM, DeclFlags::SYSTEM_ABI),
            (Self::ABI_STDCALL, DeclFlags::STDCALL_ABI),
            (Self::ABI_WIN64, DeclFlags::WIN64_ABI),
            (Self::ABI_SYSV64, DeclFlags::SYSV64_ABI),
            (Self::ABI_VARIADIC, DeclFlags::C_VARIADIC),
            (Self::DIRECT_PASSING, DeclFlags::IS_DIRECT_PASSING),
            (Self::VOLATILE, DeclFlags::VOLATILE),
        ] {
            if self.contains(attr) {
                flags |= flag;
            }
        }
        flags
    }

    /// Returns the strictest explicit `^attrs.purity.{p0..p5}` tier declared on this item, if any.
    #[inline]
    pub const fn declared_purity_tier(self) -> Option<crate::summary::PurityTier> {
        use crate::summary::PurityTier;
        if self.contains(Self::PURITY_P5) {
            Some(PurityTier::P5)
        } else if self.contains(Self::PURITY_P4) {
            Some(PurityTier::P4)
        } else if self.contains(Self::PURITY_P3) {
            Some(PurityTier::P3)
        } else if self.contains(Self::PURITY_P2) {
            Some(PurityTier::P2)
        } else if self.contains(Self::PURITY_P1) {
            Some(PurityTier::P1)
        } else if self.contains(Self::PURITY_P0) {
            Some(PurityTier::P0)
        } else {
            None
        }
    }
}

/// Hot declaration descriptor populated before elaboration (or from `.flimg`).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DeclMeta {
    pub pkg: PackageId,
    pub kind: DeclKind,
    pub boundary: ContractBoundary,
    pub file: FileId,
    pub module: ModuleId,
    pub flags: DeclFlags,
    pub hir_item: u32,
    pub name: SymId,
    pub parent: OptDeclId,
    pub stable_hash: StableDefHash128,
}

/// Published by `AnalUnit::DeclSig`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DeclSigData {
    pub sig: TermId,
    pub type_params: ExtraSlice,
    pub normal_params: ExtraSlice,
    pub param_domains: ExtraSlice,
    pub capabilities: ExtraSlice,
    pub requirements: ExtraSlice,
    pub result_guarantees: ExtraSlice,
    pub defaults: ExtraSlice,
    pub lexical_plan_id: u32,
    pub safety_level: SafetyLevel,
    pub attrs: DeclAttrBits,
}

/// Interface guarantees in `DeclSigData::result_guarantees`. Field paths use
/// declaration-order indices, never worker-local identities or pool symbols.
/// An empty path denotes the complete argument. Keep packet traversal here so
/// field indices cannot be mistaken for the tags of unrelated guarantees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignatureGuarantee<'a> {
    GhostWritable(u32),
    GhostReadOnly(u32),
    GhostAlignment(u32, u32),
    ReachStatic(u32),
    ReachSubset(u32, u32),
    Separated(u32, u32),
    System,
    Kill(u32),
    Reach(u32, &'a [u32]),
    Empty,
    /// The entire result has an explicitly empty reachability bound.
    ReachEmpty,
    KillInterior(u32),
    KillAllocation(u32),
    KillInteriorPath(u32, &'a [u32]),
    KillAllocationPath(u32, &'a [u32]),
    ReachNested(u32),
    /// A result target borrows storage owned by the elements of an inline field.
    ReachNestedPath(u32, &'a [u32]),
    /// A result target borrows the allocation of an inline field.
    ReachAllocation(u32, &'a [u32]),
    /// A sole explicit refcell target denotes an inline slot, not the
    /// independently managed allocation of its descriptor.
    ReachSlot(u32, &'a [u32]),
    ReachDeref(u32, &'a [u32]),
    Read(u32, &'a [u32]),
    Write(u32, &'a [u32]),
    Connect(u32, u32),
    /// A value loaded through the source's inline field path flows into the destination.
    ConnectDeref(u32, u32, &'a [u32]),
    ReadRegion(u32),
    WriteRegion(u32),
    KillRegion(u32),
    ReadEnv(u32),
    WriteEnv(u32),
    /// Return reachability targeting a `quote` runtime environment parameter slot (`-> &alloc *T`).
    ReachEnv(u32),
    /// Parameter slot and view member ordinal within the declaring trait.
    ReadView(u32, u32),
    WriteView(u32, u32),
    /// Parameter slot requires a repeatable callable (`requires repeatable(f)`).
    Repeatable(u32),
    /// Parameter slot requires a callback that does not escape its arguments (`requires nonescaping_args(f)`).
    NonescapingArgs(u32),
    /// Argument dependencies may leave only through declared results.
    ReturnsOnly(u32),
    /// Parameter slots `(a, b)` required separated with carried-view bitmask (bit 0 = `a`, bit 1 = `b`).
    SeparatedCarried(u32, u32, u32),
    /// Return reachability targeting a trait's abstract `spec fn` view (`(slot, member_ordinal)`).
    ReachView(u32, u32),
    /// HO-DOSL view containment between parameter views (`sub_view(a, b)` / `reach_subset(a, b)`).
    SubView(u32, u32),
    /// HO-DOSL view containment against a named origin root (`sub_view(a, .immortal)` / `reach_static(a)`).
    SubViewRoot(u32, u32),
    /// Higher-order `outcomes` projection `f(args...)'call_outcomes`: `(fn_slot, arg_slots)`.
    CallOutcomesParam(u32, &'a [u32]),
    /// Higher-order return reachability projection `f(args...)'call_view`: `(fn_slot, arg_slots)`.
    CallViewParam(u32, &'a [u32]),
    /// Cleanup `outcomes` projection `value'drop_outcomes`: parameter slot `slot`.
    DropOutcomesParam(u32),
    /// Associated `spec fn` effect member ordinal within the declaring trait
    /// (e.g. `outcomes Self.as(Eq<.Rhs = Rhs>).eq_effect(self, other)`).
    TraitEffect(u32),
    /// Direct positional arguments for a trait effect, in the enclosing method's
    /// parameter slots. Absent for nested expressions with no direct slot.
    TraitEffectArgs(u32, &'a [u32]),
    /// An effect on a generic receiver. The first two indices identify
    /// a trait capability and a member of that trait, so this record
    /// needs no process-local DeclId. Arguments are direct parameter slots.
    BoundTraitEffect(u32, u32, &'a [u32]),
    /// Parameter `param_slot` is a callable whose own return type explicitly
    /// declares reachability on its parameter `cb_param_slot`.
    CallbackParamReach(u32, u32),
}

impl<'a> SignatureGuarantee<'a> {
    pub fn encode(self, out: &mut Vec<u32>) {
        match self {
            Self::Separated(a, b) => out.extend([1, a, b]),
            Self::ReadRegion(root) => out.extend([18, root]),
            Self::WriteRegion(root) => out.extend([19, root]),
            Self::KillRegion(root) => out.extend([20, root]),
            Self::ReadEnv(slot) => out.extend([21, slot]),
            Self::WriteEnv(slot) => out.extend([22, slot]),
            Self::ReachEnv(slot) => out.extend([39, slot]),
            Self::ReadView(slot, view) => out.extend([25, slot, view]),
            Self::WriteView(slot, view) => out.extend([26, slot, view]),
            Self::Repeatable(slot) => out.extend([30, slot]),
            Self::NonescapingArgs(slot) => out.extend([31, slot]),
            Self::ReturnsOnly(slot) => out.extend([38, slot]),
            Self::SeparatedCarried(a, b, mask) => out.extend([32, a, b, mask]),
            Self::ReachView(slot, view) => out.extend([33, slot, view]),
            Self::SubView(a, b) => out.extend([34, a, b]),
            Self::SubViewRoot(a, root) => out.extend([35, a, root]),
            Self::CallOutcomesParam(slot, args) | Self::CallViewParam(slot, args) => {
                let tag = if matches!(self, Self::CallOutcomesParam(..)) {
                    36
                } else {
                    37
                };
                out.extend([tag, slot, args.len() as u32]);
                out.extend_from_slice(args);
            }
            Self::DropOutcomesParam(slot) => out.extend([40, slot]),
            Self::TraitEffect(member_ordinal) => out.extend([41, member_ordinal]),
            Self::BoundTraitEffect(capability, member, slots) => {
                out.extend([47, capability, member, slots.len() as u32]);
                out.extend_from_slice(slots);
            }
            Self::CallbackParamReach(param, cb_param) => out.extend([48, param, cb_param]),
            Self::TraitEffectArgs(member, slots) => {
                out.extend([46, member, slots.len() as u32]);
                out.extend_from_slice(slots);
            }
            Self::System => out.push(2),
            Self::Kill(slot) => out.extend([3, slot]),
            Self::Reach(slot, []) => out.extend([4, slot]),
            Self::Empty => out.push(5),
            Self::ReachEmpty => out.push(45),
            Self::KillAllocation(slot) => out.extend([23, slot]),
            Self::ReachNested(slot) => out.extend([24, slot]),
            Self::KillInterior(slot) => out.extend([6, slot]),
            Self::KillInteriorPath(slot, []) => out.extend([6, slot]),
            Self::KillAllocationPath(slot, []) => out.extend([23, slot]),
            Self::KillInteriorPath(slot, path)
            | Self::KillAllocationPath(slot, path)
            | Self::ReachNestedPath(slot, path)
            | Self::ReachAllocation(slot, path)
            | Self::ReachSlot(slot, path) => {
                let tag = match self {
                    Self::KillInteriorPath(..) => 27,
                    Self::KillAllocationPath(..) => 28,
                    Self::ReachSlot(..) => 43,
                    Self::ReachNestedPath(..) => 44,
                    _ => 29,
                };
                out.extend([tag, slot, path.len() as u32]);
                out.extend_from_slice(path);
            }
            Self::ReachDeref(slot, []) => out.extend([7, slot]),
            Self::Connect(src, dst) => out.extend([12, src, dst]),
            Self::ConnectDeref(src, dst, path) => {
                out.extend([42, src, dst, path.len() as u32]);
                out.extend_from_slice(path);
            }
            Self::GhostWritable(a) => out.extend([15, a]),
            Self::GhostReadOnly(a) => out.extend([16, a]),
            Self::GhostAlignment(a, n) => out.extend([17, a, n]),
            Self::ReachStatic(a) => out.extend([13, a]),
            Self::ReachSubset(a, b) => out.extend([14, a, b]),
            Self::Reach(slot, path)
            | Self::Read(slot, path)
            | Self::Write(slot, path)
            | Self::ReachDeref(slot, path) => {
                let tag = match self {
                    Self::Reach(..) => 8,
                    Self::Read(..) => 9,
                    Self::Write(..) => 10,
                    _ => 11,
                };
                out.extend([tag, slot, path.len() as u32]);
                out.extend_from_slice(path);
            }
        }
    }

    pub fn decode(mut words: &'a [u32]) -> impl Iterator<Item = Self> {
        std::iter::from_fn(move || {
            let (&tag, rest) = words.split_first()?;
            words = rest;
            Some(match tag {
                2 => Self::System,
                5 => Self::Empty,
                45 => Self::ReachEmpty,
                _ => {
                    let (&slot, rest) = words.split_first()?;
                    words = rest;
                    match tag {
                        1 => Self::Separated(slot, *words.split_off_first()?),
                        18 => Self::ReadRegion(slot),
                        19 => Self::WriteRegion(slot),
                        20 => Self::KillRegion(slot),
                        21 => Self::ReadEnv(slot),
                        22 => Self::WriteEnv(slot),
                        39 => Self::ReachEnv(slot),
                        3 => Self::Kill(slot),
                        4 => Self::Reach(slot, &[]),
                        6 => Self::KillInterior(slot),
                        23 => Self::KillAllocation(slot),
                        24 => Self::ReachNested(slot),
                        25 => Self::ReadView(slot, *words.split_off_first()?),
                        26 => Self::WriteView(slot, *words.split_off_first()?),
                        30 => Self::Repeatable(slot),
                        31 => Self::NonescapingArgs(slot),
                        38 => Self::ReturnsOnly(slot),
                        32 => {
                            let b = *words.split_off_first()?;
                            let mask = *words.split_off_first()?;
                            Self::SeparatedCarried(slot, b, mask)
                        }
                        33 => Self::ReachView(slot, *words.split_off_first()?),
                        34 => Self::SubView(slot, *words.split_off_first()?),
                        35 => Self::SubViewRoot(slot, *words.split_off_first()?),
                        36 | 37 => {
                            let n = *words.split_off_first()? as usize;
                            let args = words.split_off(..n)?;
                            if tag == 36 {
                                Self::CallOutcomesParam(slot, args)
                            } else {
                                Self::CallViewParam(slot, args)
                            }
                        }
                        40 => Self::DropOutcomesParam(slot),
                        41 => Self::TraitEffect(slot),
                        47 => {
                            let member = *words.split_off_first()?;
                            let n = *words.split_off_first()? as usize;
                            Self::BoundTraitEffect(slot, member, words.split_off(..n)?)
                        }
                        48 => Self::CallbackParamReach(slot, *words.split_off_first()?),
                        46 => {
                            let n = *words.split_off_first()? as usize;
                            Self::TraitEffectArgs(slot, words.split_off(..n)?)
                        }
                        42 => {
                            let dst = *words.split_off_first()?;
                            let n = *words.split_off_first()? as usize;
                            Self::ConnectDeref(slot, dst, words.split_off(..n)?)
                        }
                        7 => Self::ReachDeref(slot, &[]),
                        12 => Self::Connect(slot, *words.split_off_first()?),
                        15 => Self::GhostWritable(slot),
                        16 => Self::GhostReadOnly(slot),
                        17 => Self::GhostAlignment(slot, *words.split_off_first()?),
                        13 => Self::ReachStatic(slot),
                        14 => Self::ReachSubset(slot, *words.split_off_first()?),
                        8..=11 | 27..=29 | 43 | 44 => {
                            let n = *words.split_off_first()? as usize;
                            let path = words.split_off(..n)?;
                            match tag {
                                8 => Self::Reach(slot, path),
                                9 => Self::Read(slot, path),
                                10 => Self::Write(slot, path),
                                11 => Self::ReachDeref(slot, path),
                                27 => Self::KillInteriorPath(slot, path),
                                28 => Self::KillAllocationPath(slot, path),
                                43 => Self::ReachSlot(slot, path),
                                44 => Self::ReachNestedPath(slot, path),
                                _ => Self::ReachAllocation(slot, path),
                            }
                        }
                        _ => return None,
                    }
                }
            })
        })
        .fuse()
    }
}

/// Published by `AnalUnit::NominalHeader`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NominalHeaderData {
    pub kind: DeclKind,
    pub packed_mode: u8,
    pub is_sized: bool,
    pub is_comptime_only: bool,
    pub align_override: u32,
    pub type_params: ExtraSlice,
    pub fields: ExtraSlice,
    pub variants: ExtraSlice,
    pub nf_result_ty: OptTermId,
}

/// Published by `AnalUnit::NominalLayout`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NominalLayoutData {
    pub size_bytes: u64,
    pub align_bytes: u64,
    pub field_offsets: ExtraSlice,
    pub bit_packed_valid: bool,
    pub is_formed_nullary: bool,
}

/// Published by `AnalUnit::TraitHeader`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TraitHeaderData {
    pub self_param: TermId,
    pub type_params: ExtraSlice,
    pub members: ExtraSlice,
    pub member_phases: ExtraSlice,
    pub super_capabilities: ExtraSlice,
}

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum ImplPhase {
    Runtime = 0,
    Comptime = 1,
    Both = 2,
}

/// Published by `AnalUnit::ImplHeader`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ImplHeaderData {
    pub trait_decl: DeclId,
    pub subject: TermId,
    pub type_params: ExtraSlice,
    pub clauses: ExtraSlice,
    pub phase: ImplPhase,
    pub named_impl: OptSymId,
    pub assoc_recipes: ExtraSlice,
    pub methods: ExtraSlice,
}

/// Published by `AnalUnit::TraitAssoc`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct AssociatedRecipeData {
    pub impl_decl: DeclId,
    pub member_decl: DeclId,
    pub equation_term: OptTermId,
    pub init_body: BodyIrHandle,
}

/// Published by `AnalUnit::ConstVal`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ConstValData {
    pub ty: TermId,
    pub val: TermId,
}

/// Published by `AnalUnit::StaticDecl`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct StaticData {
    pub ty: TermId,
    pub init: TermId,
    pub is_mut: bool,
    pub volatile: bool,
}

/// Published by `AnalUnit::AliasDef`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct AliasDefData {
    pub target_ty: TermId,
    pub scope: OptDeclId,
    pub type_views: ExtraSlice,
    pub is_abstract: bool,
}

/// Published by `AnalUnit::OpenDef`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct OpenDefData {
    pub param_annotations: ExtraSlice,
    pub result_annotation: OptTermId,
    pub default_deps: ExtraSlice,
    pub ordinary_behavior_body: BodyIrHandle,
    pub has_default_behavior: bool,
    pub requires_open_instance: bool,
}

/// Published by `AnalUnit::{CodeGenerator, PatternGenerator, DataConsumer}`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GeneratorData {
    pub kind: DeclKind,
    pub signature: TermId,
    pub template_body: BodyIrHandle,
    pub arms: ExtraSlice,
}

/// Cold contract metadata attached to a declaration.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ContractData {
    pub preconditions: ExtraSlice,
    pub postconditions: ExtraSlice,
    pub decreases: ExtraSlice,
    pub outcomes: ExtraSlice,
    pub safety_level: SafetyLevel,
    pub boundary: ContractBoundary,
}

/// Cold diagnostic / reflection metadata attached to a declaration.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ColdDeclDiag {
    pub canonical_path: SymId,
    pub span: SourceSpan,
    pub reflection_span: SourceSpan,
}

/// Deterministic content/provenance key for synthesized declarations (`BuildStruct`, `BuildEnum`,
/// `BuildNewtype`, `PublishLocalDef`, anonymous return packets).
///
/// Guarantees 100% deterministic `DeclId` assignment across any thread count and scheduling order
/// without a global sequential counter!
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum SynthDeclKey {
    /// Produced inside a single-flight `parent` unit at deterministic `site_seq`.
    Provenance { parent: AnalUnit, site_seq: u32 },
    /// Synthesized method owned by a specific committed synthesized `impl_decl`.
    ImplMethod { impl_decl: DeclId, method_idx: u32 },
    /// Synthesized associated type owned by a specific committed synthesized trait `impl_decl`.
    ImplAssoc { impl_decl: DeclId, assoc_idx: u32 },
    /// Pure structural content hash of a synthesized descriptor.
    StructuralHash(StableDefHash128),
}

/// Metadata for a comptime-synthesized inherent/trait method (e.g. published via `meta.ImplBuilder`).
#[derive(Clone, Debug)]
pub struct SynthMethodData {
    pub target_ty: TermId,
    pub params: Vec<(SymId, TermId)>,
    pub param_defaults: Vec<(bool, Option<String>)>,
    pub return_type: TermId,
    pub body_source: String,
    pub type_bindings: Vec<(SymId, TermId)>,
    pub scope_pkg: PackageId,
    pub scope_file: FileId,
    pub scope_module: ModuleId,
}

/// One slot in an elaborated `template where` definition (`Proposal 0016`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WhereTemplateSlot {
    Open {
        name: SymId,
        open_index: u32,
        sort: semantic_pool::Sort,
        domain: TermId,
        default_val: TermId,
        is_variadic: bool,
        is_quote: bool,
        span: SourceSpan,
    },
    Fixed {
        name: SymId,
        term: TermId,
        domain: TermId,
        sort: semantic_pool::Sort,
        is_quote: bool,
        span: SourceSpan,
    },
}

/// Elaborated semantic descriptor of a `template where` declaration (persisted in `.flimg`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WhereTemplateData {
    pub decl: DeclId,
    pub file: FileId,
    pub span: SourceSpan,
    pub slots: Vec<WhereTemplateSlot>,
    pub capabilities: ExtraSlice,
    pub referenced_templates: Vec<DeclId>,
}

/// One expanded clause binding in a host declaration's lexical scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExpandedClauseEntry {
    Open {
        name: SymId,
        def_id: Option<(u32, u32)>,
        open_index: u32,
        domain: TermId,
        sort: semantic_pool::Sort,
        is_quote: bool,
        is_variadic: bool,
    },
    Fixed {
        name: SymId,
        def_id: Option<(u32, u32)>,
        term: TermId,
        domain: TermId,
        sort: semantic_pool::Sort,
        is_quote: bool,
    },
}

/// Expanded host clause bindings (open params + fixed specialized bindings).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExpandedHostClauses {
    pub entries: Vec<ExpandedClauseEntry>,
}

const CHILD_SHARDS: usize = 64;

type NamedChildren = FxHashMap<(DeclId, SymId), SmallVec<[DeclId; 1]>>;

/// Dense SoA declaration catalog indexed by `DeclId(u32)` (`02-fcu-and-concurrency.md` §2.2.2).
pub struct DenseDeclTable {
    next_decl: AtomicU32,
    named_children: Box<[RwLock<NamedChildren>]>,
    synth_map: RwLock<FxHashMap<SynthDeclKey, DeclId>>,
    stable_hash_map: RwLock<FxHashMap<StableDefHash128, DeclId>>,

    pub meta: ChunkedOnceSlab<DeclMeta>,
    pub sigs: ChunkedOnceSlab<DeclSigData>,
    /// Source declarations with explicit attachment edges. Absent on synthesized
    /// and mounted declarations, whose available snapshots are already published.
    pub attribute_targets: ChunkedOnceSlab<()>,
    /// Local reflection snapshot, ordered unmerged entries and checked contract flags.
    pub attributes: ChunkedOnceSlab<(TermId, TermId, DeclAttrBits)>,
    pub member_attributes: ChunkedOnceSlab<Vec<TermId>>,
    /// Lexical modules with local policy attachments, registered before queries begin.
    pub module_attributes: RwLock<FxHashMap<semantic_pool::ModuleId, DeclId>>,
    /// Source position of the control-supplied parameter. Published before
    /// the operation's requester signature, which excludes this parameter.
    pub effect_catch_slots: ChunkedOnceSlab<u32>,
    pub nominals: ChunkedOnceSlab<NominalHeaderData>,
    /// True for nominal `struct`/`newtype` declarations carrying `^attrs.mem.volatile` (`__flurry_volatile: true`).
    pub nominal_volatile: ChunkedOnceSlab<bool>,
    /// True for `enum` declarations carrying `^attrs.compilation.intrinsic_enum`.
    pub intrinsic_enums: ChunkedOnceSlab<bool>,
    /// Closed `'builtin` declaration anchor (`BuiltinAttrId::code()`, 0 = none), populated strictly by `.sym'builtin`.
    pub builtin_anchors: ChunkedOnceSlab<u32>,
    /// Field indices (`ExtraSlice` of `u32`) on a `struct` carrying field-level `^attrs.mem.volatile`.
    pub nominal_volatile_fields: ChunkedOnceSlab<ExtraSlice>,
    /// Per-field alignment overrides (`ExtraSlice` of `(field_idx: u32, align_bytes: u32)` pairs)
    /// on a `struct`/`union` carrying field-level `^attrs.layout.align(N)` (`#0198`).
    pub nominal_field_aligns: ChunkedOnceSlab<ExtraSlice>,
    /// Per-field compact flags for `struct` and `union` nominals:
    /// bits `0..=1` store field visibility (`0 = package`, `1 = pub`, `2 = private`, `3 = protected`),
    /// bit `2` (`0x04`) records whether the field declares a default value.
    pub nominal_field_flags: ChunkedOnceSlab<Box<[u8]>>,
    pub layouts: ChunkedOnceSlab<NominalLayoutData>,
    pub traits: ChunkedOnceSlab<TraitHeaderData>,
    pub impls: ChunkedOnceSlab<ImplHeaderData>,
    pub assoc_recipes: ChunkedOnceSlab<AssociatedRecipeData>,
    pub consts: ChunkedOnceSlab<ConstValData>,
    pub statics: ChunkedOnceSlab<StaticData>,
    pub aliases: ChunkedOnceSlab<AliasDefData>,
    pub open_defs: ChunkedOnceSlab<OpenDefData>,
    pub generators: ChunkedOnceSlab<GeneratorData>,
    pub bodies: ChunkedBodyRefSlab,
    pub verify_summaries: ChunkedOnceSlab<FnSummaryId>,
    pub contracts: ChunkedOnceSlab<ContractData>,
    pub cold_diag: ChunkedOnceSlab<ColdDeclDiag>,
    /// Elaborated `template where` descriptors (`Proposal 0016`).
    pub where_templates: ChunkedOnceSlab<WhereTemplateData>,
    /// Expanded host clause bindings (open params + fixed specialized bindings).
    pub expanded_clauses: ChunkedOnceSlab<ExpandedHostClauses>,
    /// Synthesized method bodies published at comptime (`meta.ImplBuilder.publish`).
    pub synth_methods: RwLock<FxHashMap<DeclId, SynthMethodData>>,
    /// Explicit physical C link symbol names overriding `DeclMeta.name` (e.g. `.link_name`).
    pub external_link_names: RwLock<FxHashMap<DeclId, String>>,
    /// Per-function LLVM target features evaluated from `^attrs.compilation.target_feature`
    /// (`__flurry_target_feature`), normalized as comma-separated feature flags (e.g. `"+avx2,+fma"`).
    pub target_features: RwLock<FxHashMap<DeclId, String>>,
    /// Optional pipeline projection callback `DeclId` evaluated from `__flurry_pipeline_projection`.
    pub pipeline_projections: RwLock<FxHashMap<DeclId, DeclId>>,
    /// Declarations that are concentrated `.BitVec'builtin` type-constructor bindings.
    builtin_bitvec_decls: RwLock<rustc_hash::FxHashSet<DeclId>>,
    /// Declarations that are concentrated `.ArbitraryWidthInteger'builtin` type-constructor bindings.
    builtin_arb_int_decls: RwLock<rustc_hash::FxHashSet<DeclId>>,
}

impl DenseDeclTable {
    pub fn new() -> Self {
        Self {
            next_decl: AtomicU32::new(0),
            named_children: (0..CHILD_SHARDS).map(|_| RwLock::default()).collect(),
            synth_map: RwLock::new(FxHashMap::default()),
            stable_hash_map: RwLock::new(FxHashMap::default()),
            meta: ChunkedOnceSlab::new(),
            sigs: ChunkedOnceSlab::new(),
            attribute_targets: ChunkedOnceSlab::new(),
            attributes: ChunkedOnceSlab::new(),
            member_attributes: ChunkedOnceSlab::new(),
            module_attributes: RwLock::new(FxHashMap::default()),
            effect_catch_slots: ChunkedOnceSlab::new(),
            nominals: ChunkedOnceSlab::new(),
            nominal_volatile: ChunkedOnceSlab::new(),
            intrinsic_enums: ChunkedOnceSlab::new(),
            builtin_anchors: ChunkedOnceSlab::new(),
            nominal_volatile_fields: ChunkedOnceSlab::new(),
            nominal_field_aligns: ChunkedOnceSlab::new(),
            nominal_field_flags: ChunkedOnceSlab::new(),
            layouts: ChunkedOnceSlab::new(),
            traits: ChunkedOnceSlab::new(),
            impls: ChunkedOnceSlab::new(),
            assoc_recipes: ChunkedOnceSlab::new(),
            consts: ChunkedOnceSlab::new(),
            statics: ChunkedOnceSlab::new(),
            aliases: ChunkedOnceSlab::new(),
            open_defs: ChunkedOnceSlab::new(),
            generators: ChunkedOnceSlab::new(),
            bodies: ChunkedBodyRefSlab::new(),
            verify_summaries: ChunkedOnceSlab::new(),
            contracts: ChunkedOnceSlab::new(),
            cold_diag: ChunkedOnceSlab::new(),
            where_templates: ChunkedOnceSlab::new(),
            expanded_clauses: ChunkedOnceSlab::new(),
            synth_methods: RwLock::new(FxHashMap::default()),
            external_link_names: RwLock::new(FxHashMap::default()),
            target_features: RwLock::new(FxHashMap::default()),
            pipeline_projections: RwLock::new(FxHashMap::default()),
            builtin_bitvec_decls: RwLock::new(rustc_hash::FxHashSet::default()),
            builtin_arb_int_decls: RwLock::new(rustc_hash::FxHashSet::default()),
        }
    }

    /// Register `decl` as a concentrated `.BitVec'builtin` type-constructor binding.
    pub fn register_builtin_bitvec(&self, decl: DeclId) {
        self.builtin_bitvec_decls.write().insert(decl);
    }

    /// Returns `true` iff `decl` is a registered `.BitVec'builtin` binding (never matched by name).
    #[inline]
    pub fn is_builtin_bitvec(&self, decl: DeclId) -> bool {
        self.builtin_bitvec_decls.read().contains(&decl)
    }

    /// Register `decl` as a concentrated `.ArbitraryWidthInteger'builtin` type-constructor binding.
    pub fn register_builtin_arb_int(&self, decl: DeclId) {
        self.builtin_arb_int_decls.write().insert(decl);
    }

    /// Returns `true` iff `decl` is a registered `.ArbitraryWidthInteger'builtin` binding.
    #[inline]
    pub fn is_builtin_arb_int(&self, decl: DeclId) -> bool {
        self.builtin_arb_int_decls.read().contains(&decl)
    }

    /// Synthetic declarations carry flags directly. Source declarations and
    /// mounted images use the same checked attribute summary.
    pub fn checked_flags(&self, decl: DeclId) -> DeclFlags {
        let flags = self.meta(decl).map_or(DeclFlags::empty(), |m| m.flags);
        self.attributes
            .get(decl.0)
            .map_or(flags, |a| a.2.function_flags(flags))
    }

    pub fn is_direct_passing(&self, decl: DeclId) -> bool {
        self.checked_flags(decl)
            .contains(DeclFlags::IS_DIRECT_PASSING)
    }

    /// Mark `decl` as an `^attrs.compilation.intrinsic_enum` declaration.
    pub fn set_intrinsic_enum(&self, decl: DeclId) {
        self.intrinsic_enums.publish(decl.0, true);
    }

    /// Returns `true` iff `decl` is marked `^attrs.compilation.intrinsic_enum`.
    #[inline]
    pub fn is_intrinsic_enum(&self, decl: DeclId) -> bool {
        self.intrinsic_enums.get(decl.0).copied().unwrap_or(false)
    }

    /// Anchor `decl` to a closed compiler `'builtin` identity (`BuiltinAttrId`).
    pub fn set_builtin_anchor(&self, decl: DeclId, id: semantic_pool::BuiltinAttrId) {
        self.builtin_anchors.publish(decl.0, id.code());
    }

    /// Observe the closed `'builtin` identity anchored on `decl`, if any.
    #[inline]
    pub fn builtin_anchor(&self, decl: DeclId) -> Option<semantic_pool::BuiltinAttrId> {
        self.builtin_anchors
            .get(decl.0)
            .copied()
            .and_then(semantic_pool::BuiltinAttrId::from_code)
    }

    /// Record normalized comma-separated LLVM target features (`__flurry_target_feature`) for `decl`.
    pub fn set_target_features(&self, decl: DeclId, features: String) {
        self.target_features.write().insert(decl, features);
    }

    /// Look up normalized comma-separated LLVM target features (`__flurry_target_feature`) for `decl`.
    pub fn target_features(&self, decl: DeclId) -> Option<String> {
        self.target_features.read().get(&decl).cloned()
    }

    /// Record a pipeline projection callback declaration (`__flurry_pipeline_projection`) for `decl`.
    pub fn set_pipeline_projection(&self, decl: DeclId, callback: DeclId) {
        self.pipeline_projections.write().insert(decl, callback);
    }

    /// Look up a pipeline projection callback declaration (`__flurry_pipeline_projection`) for `decl`.
    pub fn pipeline_projection(&self, decl: DeclId) -> Option<DeclId> {
        self.pipeline_projections.read().get(&decl).copied()
    }

    #[inline]
    pub fn decl_count(&self) -> u32 {
        self.next_decl.load(Ordering::Acquire)
    }

    /// Returns `true` if `decl` is an explicitly mutable `static var` or mutable static.
    #[inline]
    pub fn is_mutable_static(&self, decl: DeclId) -> bool {
        self.meta(decl)
            .is_some_and(|m| m.flags.contains(DeclFlags::IS_MUTABLE_STATIC))
            || self.statics.get(decl.0).is_some_and(|s| s.is_mut)
    }

    /// Returns `true` if `decl` is an explicit negative trait implementation (`impl not C for T`).
    #[inline]
    pub fn is_negative_impl(&self, decl: DeclId) -> bool {
        self.meta(decl)
            .is_some_and(|m| m.flags.contains(DeclFlags::IS_NEGATIVE_IMPL))
    }

    /// Returns `true` if `decl` is a `struct`/`newtype` marked `^attrs.mem.volatile`.
    #[inline]
    pub fn is_nominal_volatile(&self, decl: DeclId) -> bool {
        self.meta(decl)
            .is_some_and(|m| m.flags.contains(DeclFlags::VOLATILE))
            || self.nominal_volatile.get(decl.0).copied().unwrap_or(false)
    }

    /// Returns `true` if field `field_idx` of nominal `decl` is volatile (either via the
    /// enclosing nominal's `^attrs.mem.volatile` or a field-level `^attrs.mem.volatile`).
    #[inline]
    pub fn is_field_volatile(
        &self,
        pool: &semantic_pool::SemanticPool,
        decl: DeclId,
        field_idx: u32,
    ) -> bool {
        if self.is_nominal_volatile(decl) {
            return true;
        }
        self.nominal_volatile_fields
            .get(decl.0)
            .is_some_and(|sl| pool.extra_slice(*sl).contains(&field_idx))
    }

    /// Returns `true` if nominal `decl` itself or any of its direct fields is volatile.
    #[inline]
    pub fn has_any_volatile_field(&self, pool: &semantic_pool::SemanticPool, decl: DeclId) -> bool {
        if self.is_nominal_volatile(decl) {
            return true;
        }
        self.nominal_volatile_fields
            .get(decl.0)
            .is_some_and(|sl| !pool.extra_slice(*sl).is_empty())
    }

    /// Returns the explicit minimum alignment override in bytes for field `field_idx` of
    /// nominal `decl` (`^attrs.layout.align(N)`), if specified (`#0198`).
    #[inline]
    pub fn field_alignment(
        &self,
        pool: &semantic_pool::SemanticPool,
        decl: DeclId,
        field_idx: u32,
    ) -> Option<u64> {
        let sl = self.nominal_field_aligns.get(decl.0)?;
        for pair in pool.extra_slice(*sl).chunks_exact(2) {
            if pair[0] == field_idx && pair[1] > 0 {
                return Some(pair[1] as u64);
            }
        }
        None
    }

    /// Returns the packed per-field flag slice for `struct`/`union` nominal `decl`, if recorded.
    #[inline]
    pub fn nominal_field_flags_slice(&self, decl: DeclId) -> Option<&[u8]> {
        self.nominal_field_flags.get(decl.0).map(|b| &**b)
    }

    /// Returns the visibility code (`0 = package`, `1 = pub`, `2 = private`, `3 = protected`)
    /// for field `field_idx` of `struct`/`union` nominal `decl`, if recorded.
    #[inline]
    pub fn field_visibility(&self, decl: DeclId, field_idx: usize) -> Option<u8> {
        self.nominal_field_flags
            .get(decl.0)
            .and_then(|flags| flags.get(field_idx).map(|&b| b & 0x03))
    }

    /// Returns whether field `field_idx` of `struct`/`union` nominal `decl` has a default value.
    #[inline]
    pub fn field_has_default(&self, decl: DeclId, field_idx: usize) -> Option<bool> {
        self.nominal_field_flags
            .get(decl.0)
            .and_then(|flags| flags.get(field_idx).map(|&b| (b & 0x04) != 0))
    }

    /// Returns `true` if `static` declaration `decl` is marked `^attrs.mem.volatile`.
    #[inline]
    pub fn is_static_volatile(&self, decl: DeclId) -> bool {
        self.meta(decl)
            .is_some_and(|m| m.flags.contains(DeclFlags::VOLATILE))
            || self.statics.get(decl.0).is_some_and(|s| s.volatile)
    }

    #[inline]
    fn child_shard(&self, parent: DeclId, name: SymId) -> &RwLock<NamedChildren> {
        &self.named_children[(parent.0 ^ name.0) as usize % CHILD_SHARDS]
    }

    /// All direct children with this name, in declaration order. Snapshot
    /// the candidates so callers can elaborate or publish further declarations
    /// without holding the index lock. Visibility and kind are caller-specific.
    pub fn named_children(&self, parent: DeclId, name: SymId) -> impl Iterator<Item = DeclId> {
        self.child_shard(parent, name)
            .read()
            .get(&(parent, name))
            .cloned()
            .unwrap_or_default()
            .into_iter()
    }

    /// Deterministically pre-allocate a static source declaration in canonical order
    /// `(PackageId, sorted FilePath, item_index)` before parallel elaboration begins.
    pub fn alloc_static_decl(&self, meta: DeclMeta) -> DeclId {
        self.alloc_decl(meta)
    }

    fn alloc_decl(&self, meta: DeclMeta) -> DeclId {
        let id = DeclId(self.next_decl.fetch_add(1, Ordering::AcqRel));
        if let Some(parent) = meta.parent.get() {
            // Hold the shard across publication so a lookup that observes
            // this metadata cannot miss the new candidate. Concurrent writers
            // may reserve IDs in a different order from their publication.
            let mut shard = self.child_shard(parent, meta.name).write();
            self.meta.publish(id.0, meta);
            let ids = shard.entry((parent, meta.name)).or_default();
            let pos = ids.partition_point(|&other| other < id);
            ids.insert(pos, id);
        } else {
            self.meta.publish(id.0, meta);
        }
        if meta.stable_hash != StableDefHash128::ZERO {
            self.stable_hash_map.write().insert(meta.stable_hash, id);
        }
        id
    }

    /// Deterministically intern a synthesized declaration (`BuildStruct`, `BuildEnum`, etc.)
    /// by its canonical `SynthDeclKey`. Thread-count and schedule invariant.
    pub fn intern_synth_decl(&self, key: SynthDeclKey, meta: DeclMeta) -> DeclId {
        {
            let map = self.synth_map.read();
            if let Some(&id) = map.get(&key) {
                return id;
            }
        }
        let mut map = self.synth_map.write();
        if let Some(&id) = map.get(&key) {
            return id;
        }
        let id = self.alloc_decl(meta);
        map.insert(key, id);
        id
    }

    /// Lookup a live `DeclId` by its cross-process `StableDefHash128` (used when binding
    /// `.flimg` `ImportTable` entries on mount).
    #[inline]
    pub fn lookup_by_stable_hash(&self, hash: StableDefHash128) -> Option<DeclId> {
        self.stable_hash_map.read().get(&hash).copied()
    }

    /// Evaluate a nominal type predicate against published definitions.
    pub fn eval_nominal_predicate(&self, name: &str, subject: TermData) -> Option<bool> {
        matches_nominal_kind(subject, nominal_predicate_kind(name)?, |decl| {
            self.meta(decl)?.kind.nominal_kind()
        })
    }

    #[inline]
    pub fn meta(&self, decl: DeclId) -> Option<&DeclMeta> {
        self.meta.get(decl.0)
    }
}

impl Default for DenseDeclTable {
    fn default() -> Self {
        Self::new()
    }
}

#[test]
fn named_children_follow_publication_in_decl_order() {
    let table = DenseDeclTable::new();
    let base = DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Trait,
        boundary: ContractBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::empty(),
        hir_item: 0,
        name: SymId(1),
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    };
    let owner = table.alloc_static_decl(base);
    let other = table.alloc_static_decl(base);
    let child = DeclMeta {
        parent: owner.some(),
        kind: DeclKind::AssocType,
        ..base
    };
    table.alloc_static_decl(DeclMeta {
        parent: other.some(),
        ..child
    });
    table.alloc_static_decl(DeclMeta {
        name: SymId(2),
        ..child
    });
    assert!(table.named_children(owner, child.name).next().is_none());

    let first = table.alloc_static_decl(DeclMeta {
        kind: DeclKind::Method,
        ..child
    });
    let snapshot = table.named_children(owner, child.name);
    let key = SynthDeclKey::ImplAssoc {
        impl_decl: owner,
        assoc_idx: 0,
    };
    let second = table.intern_synth_decl(key, child);
    assert_eq!(table.intern_synth_decl(key, child), second);
    assert!(snapshot.eq([first]));
    assert!(table.named_children(owner, child.name).eq([first, second]));

    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for _ in 0..16 {
                    table.alloc_static_decl(child);
                }
            });
        }
    });
    let expected = (0..table.decl_count()).map(DeclId).filter(|&id| {
        table
            .meta(id)
            .is_some_and(|m| m.parent == child.parent && m.name == child.name)
    });
    assert!(table.named_children(owner, child.name).eq(expected));
}

#[test]
fn higher_order_guarantees_have_distinct_wire_tags() {
    use SignatureGuarantee::*;
    let facts = [
        NonescapingArgs(1),
        SeparatedCarried(1, 2, 3),
        ReachView(2, 4),
        SubView(1, 2),
        SubViewRoot(3, 6),
        CallOutcomesParam(2, &[1, 0]),
        CallViewParam(0, &[]),
        ReturnsOnly(1),
    ];
    let mut words = Vec::new();
    for (offset, fact) in facts.iter().enumerate() {
        let start = words.len();
        fact.encode(&mut words);
        assert_eq!(words[start], 31 + offset as u32);
    }
    assert_eq!(
        SignatureGuarantee::decode(&words).collect::<Vec<_>>(),
        facts
    );
    assert!(SignatureGuarantee::decode(&[36, 0, 2, 1]).next().is_none());
}

#[test]
fn projected_connections_preserve_destination_and_following_guarantees() {
    use SignatureGuarantee::*;
    let facts = [
        Connect(0, 1),
        ConnectDeref(0, 2, &[12, 42]),
        ReachDeref(1, &[2]),
        System,
    ];
    let mut words = Vec::new();
    for fact in facts {
        fact.encode(&mut words);
    }
    assert_eq!(
        SignatureGuarantee::decode(&words).collect::<Vec<_>>(),
        facts
    );
    assert!(
        SignatureGuarantee::decode(&[42, 0, 1, 2, 3])
            .next()
            .is_none()
    );
}

#[test]
fn allocation_paths_preserve_independent_depths() {
    use SignatureGuarantee::*;
    let facts = [
        ReachAllocation(0, &[3, 4]),
        ReachNestedPath(0, &[3, 44]),
        ReachNested(1),
        ReachEmpty,
        System,
    ];
    let mut words = Vec::new();
    for fact in facts {
        fact.encode(&mut words);
    }
    assert_eq!(
        SignatureGuarantee::decode(&words).collect::<Vec<_>>(),
        facts
    );
    assert!(SignatureGuarantee::decode(&[44, 0, 2, 3]).next().is_none());
}

#[test]
fn trait_effect_arguments_preserve_parameter_order_and_arity() {
    use SignatureGuarantee::*;
    let facts = [
        TraitEffect(4),
        TraitEffectArgs(4, &[2, 0, 2]),
        Read(1, &[]),
        TraitEffect(5),
        TraitEffectArgs(5, &[]),
        BoundTraitEffect(2, 7, &[1, 3]),
        System,
    ];
    let mut words = Vec::new();
    for fact in facts {
        fact.encode(&mut words);
    }
    assert_eq!(
        SignatureGuarantee::decode(&words).collect::<Vec<_>>(),
        facts
    );
    assert!(
        SignatureGuarantee::decode(&[47, 4, 1, 2, 0])
            .next()
            .is_none()
    );
    assert!(SignatureGuarantee::decode(&[46, 4, 2, 0]).next().is_none());

    let cb_facts = [CallbackParamReach(0, 0), CallbackParamReach(2, 1)];
    let mut cb_words = Vec::new();
    for fact in cb_facts {
        fact.encode(&mut cb_words);
    }
    assert_eq!(
        SignatureGuarantee::decode(&cb_words).collect::<Vec<_>>(),
        cb_facts
    );
}
