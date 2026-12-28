//! Compact 32-bit/64-bit Pod handles, headers, flags, and bit-packing helpers for `BodyIr`.
//!
//! Every handle and header type in this module is `#[repr(transparent)]` or `#[repr(C)]`
//! with explicit padding and all-bit-pattern-valid discriminants (`RawOp(u8)`, `RawPatOp(u8)`)
//! so `.flimg` sections can be demand-paged via zero-copy `mmap` without Rust enum UB.

use bitflags::bitflags;
use std::fmt;

pub use semantic_pool::{
    DeclId, ExtraSlice, GlobalRuntimeId, OptDeclId, OptSymId, OptTermId, RuntimeEnvId,
    SemanticPool, Sort, SourceRange, SymId, TermId, TypeRef,
};

/// Raw sentinel for optional `u32` handles (`u32::MAX`).
pub const SENTINEL_U32: u32 = u32::MAX;

/// Dense 0-based expression node index within a single [`crate::BodyIr`].
/// `ExprId::NONE` (`u32::MAX`) represents an absent optional expression.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExprId(pub u32);

impl ExprId {
    pub const NONE: Self = Self(u32::MAX);

    #[inline(always)]
    pub const fn new(index: u32) -> Self {
        Self(index)
    }

    #[inline(always)]
    pub fn from_usize(index: usize) -> Self {
        let raw = u32::try_from(index).expect("ExprId index exceeds u32::MAX - 1");
        assert!(raw != u32::MAX, "ExprId index collides with ExprId::NONE");
        Self(raw)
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
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    #[inline(always)]
    pub const fn to_option(self) -> Option<Self> {
        if self.is_none() { None } else { Some(self) }
    }

    #[inline(always)]
    pub const fn from_option(opt: Option<Self>) -> Self {
        match opt {
            Some(id) => id,
            None => Self::NONE,
        }
    }
}

impl Default for ExprId {
    #[inline(always)]
    fn default() -> Self {
        Self::NONE
    }
}

impl fmt::Display for ExprId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_none() {
            f.write_str("none")
        } else {
            write!(f, "e{}", self.0)
        }
    }
}

/// Dense 0-based pattern node index within a [`crate::PatternStore`].
/// `PatId::NONE` (`u32::MAX`) represents an absent pattern.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PatId(pub u32);

impl PatId {
    pub const NONE: Self = Self(u32::MAX);

    #[inline(always)]
    pub const fn new(index: u32) -> Self {
        Self(index)
    }

    #[inline(always)]
    pub fn from_usize(index: usize) -> Self {
        let raw = u32::try_from(index).expect("PatId index exceeds u32::MAX - 1");
        assert!(raw != u32::MAX, "PatId index collides with PatId::NONE");
        Self(raw)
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
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    #[inline(always)]
    pub const fn to_option(self) -> Option<Self> {
        if self.is_none() { None } else { Some(self) }
    }

    #[inline(always)]
    pub const fn from_option(opt: Option<Self>) -> Self {
        match opt {
            Some(id) => id,
            None => Self::NONE,
        }
    }
}

impl Default for PatId {
    #[inline(always)]
    fn default() -> Self {
        Self::NONE
    }
}

impl fmt::Display for PatId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_none() {
            f.write_str("none")
        } else {
            write!(f, "p{}", self.0)
        }
    }
}

/// Dense 0-based function-local variable / parameter / loop-label / capture index.
/// Replaces the globally coupled `LocalId { owner: u32, index: u32 }`.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LocalIdx(pub u32);

impl LocalIdx {
    pub const NONE: Self = Self(u32::MAX);

    #[inline(always)]
    pub const fn new(index: u32) -> Self {
        Self(index)
    }

    #[inline(always)]
    pub fn from_usize(index: usize) -> Self {
        let raw = u32::try_from(index).expect("LocalIdx exceeds u32::MAX - 1");
        assert!(raw != u32::MAX, "LocalIdx collides with LocalIdx::NONE");
        Self(raw)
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
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    #[inline(always)]
    pub const fn to_option(self) -> Option<Self> {
        if self.is_none() { None } else { Some(self) }
    }

    #[inline(always)]
    pub const fn from_option(opt: Option<Self>) -> Self {
        match opt {
            Some(id) => id,
            None => Self::NONE,
        }
    }
}

impl Default for LocalIdx {
    #[inline(always)]
    fn default() -> Self {
        Self::NONE
    }
}

impl fmt::Display for LocalIdx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_none() {
            f.write_str("none")
        } else {
            write!(f, "%{}", self.0)
        }
    }
}

/// Index into `BodyIr.extra` or `PatternStore.extra`.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExtraIdx(pub u32);

impl ExtraIdx {
    pub const NONE: Self = Self(u32::MAX);

    #[inline(always)]
    pub const fn new(index: u32) -> Self {
        Self(index)
    }

    #[inline(always)]
    pub fn from_usize(index: usize) -> Self {
        let raw = u32::try_from(index).expect("ExtraIdx exceeds u32::MAX - 1");
        assert!(raw != u32::MAX, "ExtraIdx collides with ExtraIdx::NONE");
        Self(raw)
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
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

impl Default for ExtraIdx {
    #[inline(always)]
    fn default() -> Self {
        Self::NONE
    }
}

/// Index into `BodyIr.match_plans`; `MatchPlanIdx::NONE` indicates no decision DAG attached.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MatchPlanIdx(pub u32);

impl MatchPlanIdx {
    pub const NONE: Self = Self(u32::MAX);

    #[inline(always)]
    pub const fn new(index: u32) -> Self {
        Self(index)
    }

    #[inline(always)]
    pub fn from_usize(index: usize) -> Self {
        let raw = u32::try_from(index).expect("MatchPlanIdx exceeds u32::MAX - 1");
        assert!(
            raw != u32::MAX,
            "MatchPlanIdx collides with MatchPlanIdx::NONE"
        );
        Self(raw)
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
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    #[inline(always)]
    pub const fn to_option(self) -> Option<Self> {
        if self.is_none() { None } else { Some(self) }
    }

    #[inline(always)]
    pub const fn from_option(opt: Option<Self>) -> Self {
        match opt {
            Some(id) => id,
            None => Self::NONE,
        }
    }
}

impl Default for MatchPlanIdx {
    #[inline(always)]
    fn default() -> Self {
        Self::NONE
    }
}

/// Index into `BodyIr.quote_fragments`.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FragmentIdx(pub u32);

impl FragmentIdx {
    pub const NONE: Self = Self(u32::MAX);

    #[inline(always)]
    pub const fn new(index: u32) -> Self {
        Self(index)
    }

    #[inline(always)]
    pub fn from_usize(index: usize) -> Self {
        let raw = u32::try_from(index).expect("FragmentIdx exceeds u32::MAX - 1");
        assert!(
            raw != u32::MAX,
            "FragmentIdx collides with FragmentIdx::NONE"
        );
        Self(raw)
    }

    #[inline(always)]
    pub const fn is_none(self) -> bool {
        self.0 == u32::MAX
    }

    #[inline(always)]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

impl Default for FragmentIdx {
    #[inline(always)]
    fn default() -> Self {
        Self::NONE
    }
}

/// Opaque 64-bit owner `AnalUnit` identity (matches `fcu::AnalUnit`'s 8-byte Pod encoding).
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AnalUnitId(pub u64);

impl AnalUnitId {
    pub const ZERO: Self = Self(0);
}

/// 1-byte raw expression opcode tag. All 256 bit patterns are valid Rust values (zero mmap UB).
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RawOp(pub u8);

/// 1-byte raw pattern opcode tag. All 256 bit patterns are valid Rust values (zero mmap UB).
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RawPatOp(pub u8);

/// Contiguous slice `[start .. start + len)` inside a local `extra: [u32]` buffer.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SmallRange {
    pub start: u32,
    pub len: u32,
}

impl SmallRange {
    pub const EMPTY: Self = Self { start: 0, len: 0 };

    #[inline(always)]
    pub const fn new(start: u32, len: u32) -> Self {
        Self { start, len }
    }

    #[inline(always)]
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }

    #[inline(always)]
    pub const fn len(self) -> usize {
        self.len as usize
    }

    #[inline(always)]
    pub fn slice<'a>(self, extra: &'a [u32]) -> &'a [u32] {
        if self.len == 0 {
            &[]
        } else {
            let start = self.start as usize;
            let end = start + self.len as usize;
            &extra[start..end]
        }
    }
}

// ============================================================================
// Zero-cost bit-packing helpers for 64-bit `data` words
// ============================================================================

/// Pack two `u32` values into a `u64`: `lo` in bits `0..32`, `hi` in bits `32..64`.
#[inline(always)]
pub const fn pack2(lo: u32, hi: u32) -> u64 {
    (lo as u64) | ((hi as u64) << 32)
}

/// Unpack a `u64` produced by [`pack2`] into `(lo, hi)`.
#[inline(always)]
pub const fn unpack2(word: u64) -> (u32, u32) {
    (word as u32, (word >> 32) as u32)
}

/// Pack an 8-bit sub-opcode and a 32-bit payload into a `u64`.
#[inline(always)]
pub const fn pack_sub(sub: u8, payload: u32) -> u64 {
    (sub as u64) | ((payload as u64) << 32)
}

/// Unpack a `u64` produced by [`pack_sub`] into `(sub, payload)`.
#[inline(always)]
pub const fn unpack_sub(word: u64) -> (u8, u32) {
    (word as u8, (word >> 32) as u32)
}

/// Pack an 8-bit flags field, a 24-bit unsigned value, and a 32-bit high word into a `u64`.
#[inline(always)]
pub const fn pack_flags24(flags: u8, val24: u32, hi: u32) -> u64 {
    debug_assert!(val24 <= 0x00FF_FFFF);
    (flags as u64) | (((val24 & 0x00FF_FFFF) as u64) << 8) | ((hi as u64) << 32)
}

/// Unpack a `u64` produced by [`pack_flags24`] into `(flags, val24, hi)`.
#[inline(always)]
pub const fn unpack_flags24(word: u64) -> (u8, u32, u32) {
    let lo = word as u32;
    let hi = (word >> 32) as u32;
    (lo as u8, lo >> 8, hi)
}

// ============================================================================
// SourceRange provenance helpers & unit-local ExpansionSource
// ============================================================================

/// Construct a unit-local generated [`SourceRange`] pointing into `BodyIr.expansions[index]`.
#[inline(always)]
pub const fn generated_source_range(index: u32) -> SourceRange {
    SourceRange {
        start: u32::MAX,
        end: index,
    }
}

/// If `range` is a generated provenance marker, return its index into `BodyIr.expansions`.
#[inline(always)]
pub const fn source_range_expansion_index(range: SourceRange) -> Option<u32> {
    if range.start == u32::MAX {
        Some(range.end)
    } else {
        None
    }
}

/// Resolve a potentially generated [`SourceRange`] back to its original non-generated span.
/// Returns `None` on out-of-bounds indices, invalid spans, or provenance cycles.
pub fn resolve_original_source_range(
    mut current: SourceRange,
    expansions: &[ExpansionSource],
) -> Option<SourceRange> {
    for _ in 0..=expansions.len() {
        match source_range_expansion_index(current) {
            Some(index) => {
                current = expansions.get(index as usize)?.original;
            }
            None => return (current.start <= current.end).then_some(current),
        }
    }
    None
}

/// Unit-local hygiene expansion provenance entry (`16 B`, Pod).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ExpansionSource {
    pub original: SourceRange,
    pub site: SourceRange,
}

impl Default for ExpansionSource {
    #[inline]
    fn default() -> Self {
        Self {
            original: SourceRange::DUMMY,
            site: SourceRange::DUMMY,
        }
    }
}

// ============================================================================
// Function phase, safety level, contract boundary, header & local metadata
// ============================================================================

/// Execution phase of a declaration body.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FunctionPhase {
    #[default]
    Runtime = 0,
    Comptime = 1,
    NormalForm = 2,
}

impl FunctionPhase {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Runtime),
            1 => Some(Self::Comptime),
            2 => Some(Self::NormalForm),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Runtime => "runtime",
            Self::Comptime => "comptime",
            Self::NormalForm => "normal-form",
        }
    }
}

impl fmt::Display for FunctionPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Four-tier safety classification of a Flurry function declaration.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SafetyLevel {
    #[default]
    Safe = 0,
    Spec = 1,
    Verified = 2,
    Unsafe = 3,
}

impl SafetyLevel {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Safe),
            1 => Some(Self::Spec),
            2 => Some(Self::Verified),
            3 => Some(Self::Unsafe),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Safe => "safe",
            Self::Spec => "spec",
            Self::Verified => "verified",
            Self::Unsafe => "unsafe",
        }
    }
}

impl fmt::Display for SafetyLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Visibility boundary controlling body-based effect & reachability inference.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ContractBoundary {
    #[default]
    Private = 0,
    Public = 1,
    CaseDef = 2,
    TraitMethod = 3,
}

impl ContractBoundary {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Private),
            1 => Some(Self::Public),
            2 => Some(Self::CaseDef),
            3 => Some(Self::TraitMethod),
            _ => None,
        }
    }

    #[inline]
    pub const fn is_interface_boundary(self) -> bool {
        !matches!(self, Self::Private)
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::Public => "public",
            Self::CaseDef => "case-def",
            Self::TraitMethod => "trait-method",
        }
    }
}

impl fmt::Display for ContractBoundary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

bitflags! {
    /// Summary feature bitflags attached to [`BodyIrHeader`].
    #[repr(transparent)]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub struct BodyFlags: u32 {
        const PURE             = 1 << 0;
        const INLINE           = 1 << 1;
        const HAS_LOOPS        = 1 << 2;
        const HAS_EFFECTS      = 1 << 3;
        const HAS_QUOTES       = 1 << 4;
        const HAS_SPEC_OPS     = 1 << 5;
        const HAS_RUNTIME_ENVS = 1 << 6;
        const MENTIONS_STR     = 1 << 7;
        const HAS_UNSAFE       = 1 << 8;
        const TRANSPARENT_BODY = 1 << 9;
        /// Contains definition-side inline iteration awaiting re-elaboration.
        const DEFERRED_INLINE_FOR = 1 << 10;
        /// A computed receiver requires concrete positional inputs. This
        /// template must be re-elaborated before it can be executed.
        const DEFERRED_TRAIT_GOAL = 1 << 11;
    }
}

bitflags! {
    /// Per-local metadata bitflags stored in [`LocalMeta`].
    #[repr(transparent)]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub struct LocalFlags: u16 {
        const MUTABLE         = 1 << 0;
        const PARAM           = 1 << 1;
        const ENV_PARAM       = 1 << 2;
        const LOOP_LABEL      = 1 << 3;
        const CAPTURE         = 1 << 4;
        const COMPTIME_REF    = 1 << 5;
        const NO_REBIND       = 1 << 6;
        const PATTERN_OBSERVE = 1 << 7;
        /// Previous execution-context stack-pool vtable, restored on lexical exit.
        const STACK_POOL_GUARD = 1 << 8;
        /// Value observed by an entry-time read for a postcondition.
        const ENTRY_OBSERVATION = 1 << 9;
        /// Splicing this capture does not require an initialized input.
        const QUOTE_NO_INPUT = 1 << 10;
        /// Every normal exit of the fragment assigns the whole capture.
        const QUOTE_INITIALIZES = 1 << 11;
        /// A write can invalidate caller refinements even on a single path.
        const QUOTE_MAY_WRITE = 1 << 12;
        /// Storage initialized inside call preparation and owned by the enclosing scope.
        const LEXICAL_STORAGE = 1 << 13;
    }
}

/// Fixed-size Pod header for a single [`crate::BodyIr`] (`40 B`, 8-byte aligned, zero implicit padding).
///
/// Enum fields (`phase_raw`, `safety_raw`, `boundary_raw`) are stored as raw `u8` to guarantee
/// zero invalid-discriminant UB when mapped directly from `.flimg`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BodyIrHeader {
    pub owner: AnalUnitId,
    pub decl: DeclId,
    pub result_local: LocalIdx,
    pub body_span: SourceRange,
    pub param_count: u16,
    pub env_param_count: u16,
    pub phase_raw: u8,
    pub safety_raw: u8,
    pub boundary_raw: u8,
    pub _pad0: u8,
    pub flags: BodyFlags,
    pub _reserved: u32,
}

impl BodyIrHeader {
    pub const fn new(
        owner: AnalUnitId,
        decl: DeclId,
        phase: FunctionPhase,
        safety: SafetyLevel,
        boundary: ContractBoundary,
        body_span: SourceRange,
    ) -> Self {
        Self {
            owner,
            decl,
            result_local: LocalIdx::NONE,
            body_span,
            param_count: 0,
            env_param_count: 0,
            phase_raw: phase as u8,
            safety_raw: safety as u8,
            boundary_raw: boundary as u8,
            _pad0: 0,
            flags: BodyFlags::empty(),
            _reserved: 0,
        }
    }

    #[inline]
    pub const fn phase(self) -> Option<FunctionPhase> {
        FunctionPhase::from_u8(self.phase_raw)
    }

    #[inline]
    pub const fn safety(self) -> Option<SafetyLevel> {
        SafetyLevel::from_u8(self.safety_raw)
    }

    #[inline]
    pub const fn boundary(self) -> Option<ContractBoundary> {
        ContractBoundary::from_u8(self.boundary_raw)
    }

    #[inline]
    pub fn set_phase(&mut self, phase: FunctionPhase) {
        self.phase_raw = phase as u8;
    }

    #[inline]
    pub fn set_safety(&mut self, safety: SafetyLevel) {
        self.safety_raw = safety as u8;
    }

    #[inline]
    pub fn set_boundary(&mut self, boundary: ContractBoundary) {
        self.boundary_raw = boundary as u8;
    }
}

/// Dense local variable metadata (`16 B/local`, Pod, zero heap allocation).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LocalMeta {
    pub ty: TypeRef,
    pub name: OptSymId,
    pub flags: LocalFlags,
    pub scope_depth: u16,
}

impl LocalMeta {
    #[inline]
    pub const fn new(ty: TypeRef, name: OptSymId, flags: LocalFlags, scope_depth: u16) -> Self {
        Self {
            ty,
            name,
            flags,
            scope_depth,
        }
    }
}

/// Implicit or explicit `quote` runtime-dependent environment parameter (`20 B`, Pod).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RuntimeEnvParam {
    pub decl: DeclId,
    /// Runtime identity hole slot (`u32::MAX` when abstract/unbound).
    pub hole_id: u32,
    pub local: LocalIdx,
    /// Runtime carrier type (with `lift` stripped).
    pub ty: TypeRef,
}

/// Function-body runtime identity delivery expression (`8 B`, Pod).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RuntimeDelivery {
    pub hole_id: u32,
    pub expr: ExprId,
}

/// Function-local empty-return replacement site (`12 B`, Pod).
/// Replaces package-wide `BTreeMap<(u32, u32), DeclarationId>`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ReturnEmptyReplacement {
    pub span: SourceRange,
    pub replacement_decl: DeclId,
}

const _: () = {
    assert!(std::mem::size_of::<ExprId>() == 4);
    assert!(std::mem::size_of::<PatId>() == 4);
    assert!(std::mem::size_of::<LocalIdx>() == 4);
    assert!(std::mem::size_of::<ExtraIdx>() == 4);
    assert!(std::mem::size_of::<MatchPlanIdx>() == 4);
    assert!(std::mem::size_of::<RawOp>() == 1);
    assert!(std::mem::size_of::<RawPatOp>() == 1);
    assert!(std::mem::size_of::<SmallRange>() == 8);
    assert!(std::mem::size_of::<ExpansionSource>() == 16);
    assert!(std::mem::size_of::<BodyIrHeader>() == 40);
    assert!(std::mem::size_of::<LocalMeta>() == 16);
    assert!(std::mem::size_of::<RuntimeEnvParam>() == 20);
    assert!(std::mem::size_of::<RuntimeDelivery>() == 8);
    assert!(std::mem::size_of::<ReturnEmptyReplacement>() == 12);
};
