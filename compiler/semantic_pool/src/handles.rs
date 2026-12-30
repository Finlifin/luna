//! Unified 32-bit / 64-bit Pod handles, `[lane: 8 | local_idx: 24]` bit layout,
//! pre-interned constants `0..64`, and position-independent `1+31` disk handles.

use std::fmt;

/// Number of globally pre-interned `TermId` slots (`0..64`).
pub const PREINTERNED_COUNT: u32 = 64;

/// Maximum number of concurrent worker threads / dynamic lanes (`0..=127`).
pub const MAX_THREADS: usize = 128;

/// Base lane for zero-copy read-only mounted `.flimg` upstream images (`128..=254`).
pub const MMAP_LANE_BASE: u8 = 128;

/// Maximum number of mounted read-only images (`128..=254` = 127 images).
pub const MAX_MOUNTED_IMAGES: usize = 127;

/// Sentinel lane (`0xFF`) reserved for `NONE` and large-object tags.
pub const SENTINEL_LANE: u8 = 255;

/// Bitmask for the 24-bit local index inside `[lane: 8 | local_idx: 24]`.
pub const LOCAL_IDX_MASK: u32 = 0x00FF_FFFF;

/// Bank index shift for the `ExtraSlice` overflow encoding.
/// When `ExtraSlice.start` has `lane == SENTINEL_LANE`, bits `23..17` encode the
/// storage bank (`0..127`) and bits `16..0` encode its immutable payload index.
pub const LARGE_OWNER_SHIFT: u32 = 17;

pub const LARGE_INDEX_MASK: u32 = (1 << LARGE_OWNER_SHIFT) - 1;

/// Pack `(lane, local_idx)` into the uniform `[lane: 8 | local_idx: 24]` encoding.
#[inline(always)]
pub const fn pack_lane_idx(lane: u8, local_idx: u32) -> u32 {
    debug_assert!(local_idx <= LOCAL_IDX_MASK);
    ((lane as u32) << 24) | (local_idx & LOCAL_IDX_MASK)
}

/// Extract the 8-bit lane from a packed handle.
#[inline(always)]
pub const fn unpack_lane(raw: u32) -> u8 {
    (raw >> 24) as u8
}

/// Extract the 24-bit local index from a packed handle.
#[inline(always)]
pub const fn unpack_local_idx(raw: u32) -> u32 {
    raw & LOCAL_IDX_MASK
}

/// Pack a large-extra handle in `SENTINEL_LANE`: `[0xFF: 8 | bank: 7 | large_idx: 17]`.
#[inline(always)]
pub const fn pack_large_extra(owner_lane: u8, large_idx: u32) -> u32 {
    debug_assert!((owner_lane as usize) < MAX_THREADS);
    debug_assert!(large_idx <= LARGE_INDEX_MASK);
    ((SENTINEL_LANE as u32) << 24) | ((owner_lane as u32) << LARGE_OWNER_SHIFT) | large_idx
}

/// Unpack a large-extra handle into `(owner_lane, large_idx)`.
#[inline(always)]
pub const fn unpack_large_extra(raw: u32) -> (u8, u32) {
    debug_assert!(unpack_lane(raw) == SENTINEL_LANE);
    let local = unpack_local_idx(raw);
    let owner = (local >> LARGE_OWNER_SHIFT) as u8;
    let idx = local & LARGE_INDEX_MASK;
    (owner, idx)
}

/// Interned canonical immutable type / comptime-value / normal-form core handle.
///
/// Structurally forbids call-site local `RuntimeId` and active inference `MetaId`.
/// Bit layout: `[lane: 8 | local_idx: 24]`. Slots `0..64` are pre-interned constants.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TermId(pub u32);

impl TermId {
    // ── Pre-interned primitives (0..30) ──────────────────────────────────────
    pub const TYPE: Self = Self(0);

    pub const OBJECT: Self = Self(1);

    pub const BOOL: Self = Self(2);

    pub const CHAR: Self = Self(3);

    pub const STR: Self = Self(4);

    pub const SYMBOL: Self = Self(5);

    pub const INTEGER: Self = Self(6);

    pub const FLOAT: Self = Self(7);

    pub const UNIT: Self = Self(8);

    pub const VOID: Self = Self(9);

    pub const NEVER: Self = Self(10);

    pub const CONTINUATION: Self = Self(11);

    pub const MEMORY_VIEW: Self = Self(12);

    pub const MEMORY_EFFECT: Self = Self(13);

    pub const I8: Self = Self(14);

    pub const I16: Self = Self(15);

    pub const I32: Self = Self(16);

    pub const I64: Self = Self(17);

    pub const I128: Self = Self(18);

    pub const U8: Self = Self(19);

    pub const U16: Self = Self(20);

    pub const U32: Self = Self(21);

    pub const U64: Self = Self(22);

    pub const U128: Self = Self(23);

    pub const ISIZE: Self = Self(24);

    pub const USIZE: Self = Self(25);

    pub const F16: Self = Self(26);

    pub const BF16: Self = Self(27);

    pub const F32: Self = Self(28);

    pub const F64: Self = Self(29);

    // ── Pre-interned domain markers (30..35) ─────────────────────────────────
    pub const CLOSURE_CONTEXT_TYPE: Self = Self(30);

    pub const EFFECT_ROW_TYPE: Self = Self(31);

    pub const ERROR_ROW_TYPE: Self = Self(32);

    pub const REACHABILITY_TYPE: Self = Self(33);

    pub const ANY_TYPE: Self = Self(34);

    // ── Pre-interned common bit-vector types (35..40) ────────────────────────
    pub const BV1: Self = Self(35);

    pub const BV8: Self = Self(36);

    pub const BV16: Self = Self(37);

    pub const BV32: Self = Self(38);

    pub const BV64: Self = Self(39);

    // ── Pre-interned hot values & compound types (40..55) ────────────────────
    pub const VAL_UNIT: Self = Self(40);

    pub const VAL_FALSE: Self = Self(41);

    pub const VAL_TRUE: Self = Self(42);

    pub const VAL_INT_0: Self = Self(43);

    pub const VAL_INT_1: Self = Self(44);

    pub const VAL_INT_NEG1: Self = Self(45);

    pub const VAL_EMPTY_STR: Self = Self(46);

    pub const VAL_EMPTY_TUPLE: Self = Self(47);

    pub const VAL_EMPTY_CLOSURE_CTX: Self = Self(48);

    pub const TY_EMPTY_TUPLE: Self = Self(49);

    pub const TY_PTR_U8: Self = Self(50);

    pub const TY_PTR_VOID: Self = Self(51);

    pub const TY_OPT_USIZE: Self = Self(52);

    pub const TY_OPT_BOOL: Self = Self(53);

    pub const TY_OPT_U8: Self = Self(54);

    // Convenience aliases matching brief terminology.
    pub const BOOL_FALSE: Self = Self::VAL_FALSE;

    pub const BOOL_TRUE: Self = Self::VAL_TRUE;

    pub const EMPTY_TUPLE: Self = Self::TY_EMPTY_TUPLE;

    pub const EMPTY_ROW: Self = Self::VAL_EMPTY_CLOSURE_CTX;

    #[inline(always)]
    pub const fn from_lane_idx(lane: u8, local_idx: u32) -> Self {
        Self(pack_lane_idx(lane, local_idx))
    }

    #[inline(always)]
    pub const fn lane(self) -> u8 {
        unpack_lane(self.0)
    }

    #[inline(always)]
    pub const fn local_idx(self) -> u32 {
        unpack_local_idx(self.0)
    }

    #[inline(always)]
    pub const fn is_preinterned(self) -> bool {
        self.0 < PREINTERNED_COUNT
    }

    #[inline(always)]
    pub const fn is_mounted(self) -> bool {
        let lane = self.lane();
        lane >= MMAP_LANE_BASE && lane < SENTINEL_LANE
    }

    #[inline(always)]
    pub const fn some(self) -> OptTermId {
        OptTermId(self.0)
    }
}

impl fmt::Debug for TermId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TermId(L{}:{})", self.lane(), self.local_idx())
    }
}

/// Optional `TermId` (`NONE = u32::MAX`).
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OptTermId(pub u32);

impl OptTermId {
    pub const NONE: Self = Self(u32::MAX);

    #[inline(always)]
    pub const fn some(id: TermId) -> Self {
        Self(id.0)
    }

    #[inline(always)]
    pub const fn is_none(self) -> bool {
        self.0 == u32::MAX
    }

    #[inline(always)]
    pub const fn is_some(self) -> bool {
        self.0 != u32::MAX
    }

    #[inline(always)]
    pub const fn get(self) -> Option<TermId> {
        if self.0 == u32::MAX {
            None
        } else {
            Some(TermId(self.0))
        }
    }
}

impl From<Option<TermId>> for OptTermId {
    #[inline(always)]
    fn from(opt: Option<TermId>) -> Self {
        match opt {
            Some(id) => Self(id.0),
            None => Self::NONE,
        }
    }
}

impl From<OptTermId> for Option<TermId> {
    #[inline(always)]
    fn from(opt: OptTermId) -> Self {
        opt.get()
    }
}

impl fmt::Debug for OptTermId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.get() {
            Some(id) => write!(f, "OptTermId({id:?})"),
            None => f.write_str("OptTermId(NONE)"),
        }
    }
}

/// Interned UTF-8 symbol / string literal handle (`EMPTY = 0`).
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SymId(pub u32);

impl SymId {
    pub const EMPTY: Self = Self(0);

    #[inline(always)]
    pub const fn from_lane_idx(lane: u8, local_idx: u32) -> Self {
        Self(pack_lane_idx(lane, local_idx))
    }

    #[inline(always)]
    pub const fn lane(self) -> u8 {
        unpack_lane(self.0)
    }

    #[inline(always)]
    pub const fn local_idx(self) -> u32 {
        unpack_local_idx(self.0)
    }

    #[inline(always)]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[inline(always)]
    pub const fn some(self) -> OptSymId {
        OptSymId(self.0)
    }
}

impl fmt::Debug for SymId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SymId(L{}:{})", self.lane(), self.local_idx())
    }
}

/// Optional `SymId` (`NONE = u32::MAX`).
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OptSymId(pub u32);

impl OptSymId {
    pub const NONE: Self = Self(u32::MAX);

    #[inline(always)]
    pub const fn some(id: SymId) -> Self {
        Self(id.0)
    }

    #[inline(always)]
    pub const fn is_none(self) -> bool {
        self.0 == u32::MAX
    }

    #[inline(always)]
    pub const fn is_some(self) -> bool {
        self.0 != u32::MAX
    }

    #[inline(always)]
    pub const fn get(self) -> Option<SymId> {
        if self.0 == u32::MAX {
            None
        } else {
            Some(SymId(self.0))
        }
    }
}

impl From<Option<SymId>> for OptSymId {
    #[inline(always)]
    fn from(opt: Option<SymId>) -> Self {
        match opt {
            Some(id) => Self(id.0),
            None => Self::NONE,
        }
    }
}

impl From<OptSymId> for Option<SymId> {
    #[inline(always)]
    fn from(opt: OptSymId) -> Self {
        opt.get()
    }
}

impl fmt::Debug for OptSymId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.get() {
            Some(id) => write!(f, "OptSymId({id:?})"),
            None => f.write_str("OptSymId(NONE)"),
        }
    }
}

/// Interned runtime substitution vector handle (`EMPTY = 0`).
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RuntimeEnvId(pub u32);

impl RuntimeEnvId {
    pub const EMPTY: Self = Self(0);

    #[inline(always)]
    pub const fn from_lane_idx(lane: u8, local_idx: u32) -> Self {
        Self(pack_lane_idx(lane, local_idx))
    }

    #[inline(always)]
    pub const fn lane(self) -> u8 {
        unpack_lane(self.0)
    }

    #[inline(always)]
    pub const fn local_idx(self) -> u32 {
        unpack_local_idx(self.0)
    }

    #[inline(always)]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl fmt::Debug for RuntimeEnvId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RuntimeEnvId(L{}:{})", self.lane(), self.local_idx())
    }
}

/// Dense FCU declaration handle.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct DeclId(pub u32);

impl DeclId {
    pub const NONE_RAW: u32 = u32::MAX;

    #[inline(always)]
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    #[inline(always)]
    pub const fn some(self) -> OptDeclId {
        OptDeclId(self.0)
    }
}

/// Optional `DeclId` (`NONE = u32::MAX`).
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OptDeclId(pub u32);

impl OptDeclId {
    pub const NONE: Self = Self(u32::MAX);

    #[inline(always)]
    pub const fn some(id: DeclId) -> Self {
        Self(id.0)
    }

    #[inline(always)]
    pub const fn is_none(self) -> bool {
        self.0 == u32::MAX
    }

    #[inline(always)]
    pub const fn is_some(self) -> bool {
        self.0 != u32::MAX
    }

    #[inline(always)]
    pub const fn get(self) -> Option<DeclId> {
        if self.0 == u32::MAX {
            None
        } else {
            Some(DeclId(self.0))
        }
    }
}

impl From<Option<DeclId>> for OptDeclId {
    #[inline(always)]
    fn from(opt: Option<DeclId>) -> Self {
        match opt {
            Some(id) => Self(id.0),
            None => Self::NONE,
        }
    }
}

impl From<OptDeclId> for Option<DeclId> {
    #[inline(always)]
    fn from(opt: OptDeclId) -> Self {
        opt.get()
    }
}

impl fmt::Debug for OptDeclId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.get() {
            Some(id) => write!(f, "OptDeclId({id:?})"),
            None => f.write_str("OptDeclId(NONE)"),
        }
    }
}

/// Dense package index in topological build order (`0..num_packages`).
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct PackageId(pub u16);

impl PackageId {
    #[inline(always)]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Dense file index within the compilation unit.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct FileId(pub u32);

impl FileId {
    #[inline(always)]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Dense module index within the compilation unit.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct ModuleId(pub u32);

impl ModuleId {
    #[inline(always)]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Content-addressed canonical open-function specialization handle.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct OpenInstanceId(pub u32);

impl OpenInstanceId {
    #[inline(always)]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Canonical global runtime singleton identity (e.g. `std.mem.DefaultAllocator.default`).
/// Cross-callsite and cross-thread deterministic; allowed inside immutable `TermId` cores.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct GlobalRuntimeId(pub u32);

impl GlobalRuntimeId {
    #[inline(always)]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Dense worker thread index (`0..num_threads`, `0` = main thread).
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct ThreadId(pub u16);

impl ThreadId {
    pub const MAIN: Self = Self(0);

    #[inline(always)]
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    #[inline(always)]
    pub const fn lane(self) -> u8 {
        debug_assert!((self.0 as usize) < MAX_THREADS);
        self.0 as u8
    }
}

/// Dense diagnostic entry handle.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct DiagId(pub u32);

/// Reference to a contiguous `[u32]` payload in a lane's `extra` pool (8 bytes, `Copy`).
///
/// Also referred to as `SliceId` in `body_ir` / `comptime_vm`.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ExtraSlice {
    /// `[lane: 8 | local_extra_offset: 24]` (or `SENTINEL_LANE` for overflow payloads).
    /// Always `0` when `len == 0`.
    pub start: u32,
    /// Number of `u32` words.
    pub len: u32,
}

impl ExtraSlice {
    pub const EMPTY: Self = Self { start: 0, len: 0 };

    #[inline(always)]
    pub const fn new(start: u32, len: u32) -> Self {
        if len == 0 {
            Self::EMPTY
        } else {
            Self { start, len }
        }
    }

    #[inline(always)]
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }

    #[inline(always)]
    pub const fn len(self) -> usize {
        self.len as usize
    }
}

/// Alias for `ExtraSlice` used in `03-body-ir-and-comptime.md`.
pub type SliceId = ExtraSlice;

/// Complete runtime-dependent type reference: immutable holed `core` + reference-site `env`.
///
/// `PartialEq` / `Eq` / `Hash` compare BOTH `core` and `env`: sharing a `core` NEVER implies
/// full type equality when `env` differs (AGENTS.md §5).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct TypeRef {
    pub core: TermId,
    pub env: RuntimeEnvId,
}

impl TypeRef {
    #[inline(always)]
    pub const fn new(core: TermId, env: RuntimeEnvId) -> Self {
        Self { core, env }
    }

    #[inline(always)]
    pub const fn from_closed(core: TermId) -> Self {
        Self {
            core,
            env: RuntimeEnvId::EMPTY,
        }
    }

    #[inline(always)]
    pub const fn is_closed(self) -> bool {
        self.env.0 == 0
    }
}

/// 8-byte compact source range (relative byte offsets within item/file).
/// When `start == u32::MAX`, `end` indexes a unit-local hygiene expansion table.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct SourceRange {
    pub start: u32,
    pub end: u32,
}

impl SourceRange {
    pub const DUMMY: Self = Self { start: 0, end: 0 };

    #[inline(always)]
    pub const fn new(start: u32, end: u32) -> Self {
        Self { start, end }
    }

    #[inline(always)]
    pub const fn generated(expansion_idx: u32) -> Self {
        Self {
            start: u32::MAX,
            end: expansion_idx,
        }
    }

    #[inline(always)]
    pub const fn is_generated(self) -> bool {
        self.start == u32::MAX
    }
}

/// Semantic domain sort tag (not a source-level type).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Sort {
    Type = 0,
    ComptimeValue = 1,
    Runtime = 2,
}

impl Sort {
    #[inline(always)]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Type),
            1 => Some(Self::ComptimeValue),
            2 => Some(Self::Runtime),
            _ => None,
        }
    }

    #[inline(always)]
    pub const fn as_u32(self) -> u32 {
        self as u32
    }

    #[inline(always)]
    pub const fn sexpr_name(self) -> &'static str {
        match self {
            Self::Type => "type",
            Self::ComptimeValue => "comptime-value",
            Self::Runtime => "runtime",
        }
    }
}

/// Zero-copy `mmap`-safe tag column element (`0..=255` all valid bit patterns, zero enum UB).
///
/// Active encodings occupy `0..=71`; `72..=255` are reserved.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct RawTag(pub u8);

impl RawTag {
    pub const PRIMITIVE: Self = Self(0);

    pub const PRIMITIVE_BIT_VEC: Self = Self(1);

    pub const DOMAIN_MARKER: Self = Self(2);

    pub const OPTIONAL: Self = Self(3);

    pub const POINTER: Self = Self(4);

    pub const LIFT: Self = Self(5);

    pub const COMPTIME_FUNCTION: Self = Self(6);

    pub const UNSAFE_FUNCTION: Self = Self(7);

    pub const PURE_FUNCTION: Self = Self(8);

    pub const NF_FN_NO_COLLECTOR: Self = Self(9);

    pub const NF_FN_COLLECTED: Self = Self(10);

    pub const NOMINAL_NULLARY: Self = Self(11);

    pub const NOMINAL: Self = Self(12);

    pub const TRAIT_OBJ_NULLARY: Self = Self(13);

    pub const TRAIT_OBJ: Self = Self(14);

    pub const NORMAL_FORM_TYPE: Self = Self(15);

    pub const NORMAL_FORM_VALUE: Self = Self(16);

    pub const NORMAL_FORM_RUNTIME: Self = Self(17);

    pub const FUNCTION: Self = Self(18);

    pub const ERROR_RESULT: Self = Self(19);

    pub const DEFERRED_ERROR_RESULT: Self = Self(20);

    pub const COMPUTATION: Self = Self(21);

    pub const CONTEXTUAL_CLOSURE: Self = Self(22);

    pub const CLOSURE: Self = Self(23);

    pub const CLOSURE_CONTEXT_VALUE: Self = Self(24);

    pub const TUPLE: Self = Self(25);

    pub const RECORD: Self = Self(26);

    pub const FIELD_TYPE: Self = Self(27);

    pub const VARIANT_FIELD_TYPE: Self = Self(28);

    pub const ASSOCIATED_TYPE: Self = Self(30);

    pub const ASSOCIATED_VALUE: Self = Self(31);

    pub const ASSOCIATED_TYPE_CALL: Self = Self(32);

    pub const COMPTIME_CALL: Self = Self(33);

    pub const CODE_EXPR: Self = Self(34);

    pub const CODE_PATTERN: Self = Self(35);

    pub const HOLE: Self = Self(36);

    pub const BOUND: Self = Self(37);

    pub const BOUND_LARGE: Self = Self(38);

    pub const RIGID_TYPE: Self = Self(39);

    pub const RIGID_VALUE: Self = Self(40);

    pub const RIGID_RUNTIME: Self = Self(41);

    pub const RUNTIME_GLOBAL: Self = Self(42);

    pub const RUNTIME_FIELD: Self = Self(43);

    pub const TYPE_CORE: Self = Self(44);

    pub const VAL_UNIT: Self = Self(45);

    pub const VAL_BOOL: Self = Self(46);

    pub const VAL_CHAR: Self = Self(47);

    pub const VAL_FLOAT16: Self = Self(48);

    pub const VAL_BFLOAT16: Self = Self(49);

    pub const VAL_FLOAT32: Self = Self(50);

    pub const VAL_FLOAT64: Self = Self(51);

    pub const VAL_INT_I32: Self = Self(52);

    pub const VAL_INT_BIG: Self = Self(53);

    pub const VAL_DECIMAL: Self = Self(54);

    pub const VAL_BIT_VEC: Self = Self(55);

    pub const VAL_STRING: Self = Self(56);

    pub const VAL_SYMBOL: Self = Self(57);

    pub const VAL_TUPLE: Self = Self(58);

    pub const VAL_RECORD: Self = Self(59);

    pub const VAL_NOMINAL: Self = Self(60);

    pub const VAL_LIST_CONCAT: Self = Self(61);

    pub const VAL_OPT_NONE: Self = Self(62);

    pub const VAL_OPT_SOME: Self = Self(63);

    pub const VAL_ERR_SUCCESS: Self = Self(64);

    pub const VAL_ERR_LABEL: Self = Self(65);

    pub const VAL_FN_NULLARY: Self = Self(66);

    pub const VAL_FN: Self = Self(67);

    pub const VAL_METHOD: Self = Self(68);

    pub const VAL_CLOSURE_SNAP: Self = Self(69);

    pub const VAL_CLOSURE: Self = Self(70);

    pub const VAL_STORE_HANDLE: Self = Self(71);

    pub const REFINED_TRAIT: Self = Self(72);

    pub const ABI_FUNCTION: Self = Self(73);

    pub const REFINED_CALLBACK: Self = Self(74);

    pub const VAL_TYPED_RECORD: Self = Self(75);

    pub const VAL_BUILTIN_ATTR: Self = Self(76);

    /// Highest currently assigned tag value.
    pub const MAX_KNOWN: u8 = 76;

    #[inline(always)]
    pub const fn is_known(self) -> bool {
        self.0 <= Self::MAX_KNOWN
    }

    /// Whether `data: u32` stores an offset into the lane's `extra` pool rather than
    /// an inline payload.
    #[inline(always)]
    pub const fn uses_extra(self) -> bool {
        matches!(
            self.0,
            10 | 12
                | 14
                | 15
                | 16
                | 17
                | 18
                | 19
                | 20
                | 21
                | 22
                | 23
                | 24
                | 25
                | 26
                | 27
                | 28
                | 29
                | 30
                | 31
                | 32
                | 33
                | 34
                | 35
                | 38
                | 43
                | 44
                | 51
                | 53
                | 54
                | 55
                | 58
                | 59
                | 60
                | 61
                | 63
                | 64
                | 65
                | 67
                | 68
                | 69
                | 70
                | 71
                | 72
                | 73
                | 74
                | 75
                | 76
        )
    }
}

// ── Position-independent `1+31` disk handles for `.flimg` ────────────────────

const DISK_IMPORT_BIT: u32 = 0x8000_0000;

const DISK_INDEX_MASK: u32 = 0x7FFF_FFFF;

macro_rules! define_disk_handle {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[repr(transparent)]
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
        pub struct $name(pub u32);

        impl $name {
            #[inline(always)]
            pub const fn local(idx: u32) -> Self {
                debug_assert!((idx & DISK_IMPORT_BIT) == 0);
                Self(idx & DISK_INDEX_MASK)
            }

            #[inline(always)]
            pub const fn import(import_idx: u32) -> Self {
                debug_assert!((import_idx & DISK_IMPORT_BIT) == 0);
                Self(DISK_IMPORT_BIT | (import_idx & DISK_INDEX_MASK))
            }

            #[inline(always)]
            pub const fn is_import(self) -> bool {
                (self.0 & DISK_IMPORT_BIT) != 0
            }

            #[inline(always)]
            pub const fn is_local(self) -> bool {
                (self.0 & DISK_IMPORT_BIT) == 0
            }

            #[inline(always)]
            pub const fn index(self) -> u32 {
                self.0 & DISK_INDEX_MASK
            }
        }
    };
}

define_disk_handle!(
    /// Position-independent `1+31` on-disk `TermId` inside `.flimg`.
    /// Bit 31 = 0: local index (`0..64` pre-interned, `64..N` package-local).
    /// Bit 31 = 1: index into image's `term_imports` table.
    DiskTermId
);

define_disk_handle!(
    /// Position-independent `1+31` on-disk `DeclId` inside `.flimg`.
    DiskDeclId
);

define_disk_handle!(
    /// Position-independent `1+31` on-disk `SymId` inside `.flimg`.
    DiskSymId
);

define_disk_handle!(
    /// Position-independent `1+31` on-disk `RuntimeEnvId` inside `.flimg`.
    DiskRuntimeEnvId
);

const _: () = {
    assert!(std::mem::size_of::<TermId>() == 4);
    assert!(std::mem::size_of::<OptTermId>() == 4);
    assert!(std::mem::size_of::<SymId>() == 4);
    assert!(std::mem::size_of::<OptSymId>() == 4);
    assert!(std::mem::size_of::<RuntimeEnvId>() == 4);
    assert!(std::mem::size_of::<DeclId>() == 4);
    assert!(std::mem::size_of::<OptDeclId>() == 4);
    assert!(std::mem::size_of::<PackageId>() == 2);
    assert!(std::mem::size_of::<FileId>() == 4);
    assert!(std::mem::size_of::<ModuleId>() == 4);
    assert!(std::mem::size_of::<OpenInstanceId>() == 4);
    assert!(std::mem::size_of::<GlobalRuntimeId>() == 4);
    assert!(std::mem::size_of::<ThreadId>() == 2);
    assert!(std::mem::size_of::<ExtraSlice>() == 8);
    assert!(std::mem::size_of::<TypeRef>() == 8);
    assert!(std::mem::size_of::<SourceRange>() == 8);
    assert!(std::mem::size_of::<RawTag>() == 1);
    assert!(std::mem::size_of::<Sort>() == 1);
    assert!(std::mem::size_of::<DiskTermId>() == 4);
    assert!(std::mem::size_of::<DiskDeclId>() == 4);
    assert!(std::mem::size_of::<DiskSymId>() == 4);
    assert!(std::mem::size_of::<DiskRuntimeEnvId>() == 4);
};
