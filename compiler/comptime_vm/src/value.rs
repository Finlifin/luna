//! Compact 64-bit `Copy` [`ComptimeVal`] (8 B, 8-byte aligned) for `ComptimeVm v2`
//! (`docs/compilation/fcu-architecture/03-body-ir-and-comptime.md` §三.2).
//!
//! Bit-exact layout aligned with the Tier-2 `x86_64` Baseline + Loop-OSR JIT ABI:
//! - `Tag = 0b000` (`ArenaHandle`): `[63:56] kind_hint (ArenaObjKind) | [55:35] 0 | [34:3] arena_idx (1-based) | [2:0] 0b000`
//! - `Tag = 0b001` (`Immediate`):   `[63:7] data (57 bits) | [6:3] sub (4 bits) | [2:0] 0b001`
//! - `Tag = 0b010..=0b111` (`RotatedF64`): `f64::to_bits().rotate_left(4)` (covers all `|x| >= 2^-511`, `±Inf`, and all `NaN` payloads with ZERO heap allocation!)
//!
//! Strictly enforces `AGENTS.md` §5:
//! - `IMM_SLOT_REF` is an evaluation-local value-reference handle (NEVER a comptime pointer,
//!   NEVER allowed to escape into `SemanticPool`).
//! - `IMM_CODE` is a CMTT `BodyFragment`/`PatternFragment` witness confined to `UnitElab`.
//! - `ArenaHandle` points into the evaluation-local reclaimable [`crate::arena::ComptimeArena`]
//!   so hot comptime loops perform **ZERO** writes to `SemanticPool`.

use std::fmt;

use semantic_pool::{DeclId, TermId};

/// Handle into [`crate::slots::ComptimeSlots`] value-reference table.
///
/// Strictly NOT a pointer type; cannot appear in `SemanticPool` terms or user types.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SlotRefId(pub u32);

impl SlotRefId {
    #[inline(always)]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Handle into unit-local [`crate::cmtt::CodeStore`] for CMTT `BodyFragment` / `PatternFragment`.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CodeHandleId(pub u32);

impl CodeHandleId {
    #[inline(always)]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Narrow inline scalar sub-kind stored in `IMM_NARROW` bits `[42:39]`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NarrowKind {
    U8 = 0,
    U16 = 1,
    U32 = 2,
    I8 = 3,
    I16 = 4,
    I32 = 5,
    F32 = 6,
    F16 = 7,
    Bf16 = 8,
}

impl NarrowKind {
    #[inline(always)]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::U8),
            1 => Some(Self::U16),
            2 => Some(Self::U32),
            3 => Some(Self::I8),
            4 => Some(Self::I16),
            5 => Some(Self::I32),
            6 => Some(Self::F32),
            7 => Some(Self::F16),
            8 => Some(Self::Bf16),
            _ => None,
        }
    }

    #[inline(always)]
    pub const fn is_signed_int(self) -> bool {
        matches!(self, Self::I8 | Self::I16 | Self::I32)
    }

    #[inline(always)]
    pub const fn is_unsigned_int(self) -> bool {
        matches!(self, Self::U8 | Self::U16 | Self::U32)
    }

    #[inline(always)]
    pub const fn is_int(self) -> bool {
        self.is_signed_int() || self.is_unsigned_int()
    }

    #[inline(always)]
    pub const fn is_float(self) -> bool {
        matches!(self, Self::F32 | Self::F16 | Self::Bf16)
    }
}

/// Evaluation-local object kind packed in `ArenaHandle` bits `[63:56]` for zero-deref fast checks.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ArenaObjKind {
    BoxedI64 = 1,
    BoxedU64 = 2,
    BoxedIsize = 3,
    BoxedUsize = 4,
    BoxedI128 = 5,
    BoxedU128 = 6,
    BoxedF64 = 7,
    BigInt = 8,
    DecimalFloat = 9,
    Str = 10,
    List = 11,
    Tuple = 12,
    Struct = 13,
    AnonRecord = 14,
    Enum = 15,
    Object = 16,
    Optional = 17,
    ErrorResult = 18,
    BitVec = 19,
    Closure = 20,
}

impl ArenaObjKind {
    #[inline(always)]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::BoxedI64),
            2 => Some(Self::BoxedU64),
            3 => Some(Self::BoxedIsize),
            4 => Some(Self::BoxedUsize),
            5 => Some(Self::BoxedI128),
            6 => Some(Self::BoxedU128),
            7 => Some(Self::BoxedF64),
            8 => Some(Self::BigInt),
            9 => Some(Self::DecimalFloat),
            10 => Some(Self::Str),
            11 => Some(Self::List),
            12 => Some(Self::Tuple),
            13 => Some(Self::Struct),
            14 => Some(Self::AnonRecord),
            15 => Some(Self::Enum),
            16 => Some(Self::Object),
            17 => Some(Self::Optional),
            18 => Some(Self::ErrorResult),
            19 => Some(Self::BitVec),
            20 => Some(Self::Closure),
            _ => None,
        }
    }
}

/// Exact bit-level tag constants shared between Rust [`ComptimeVal`] and Tier-2 `x86_64` JIT codegen.
pub mod layout {
    pub const TAG_MASK: u64 = 0b111;

    pub const TAG_ARENA: u64 = 0b000;

    pub const TAG_IMM: u64 = 0b001;

    pub const ROT_F64_TAG_MASK: u64 = 0b110;

    pub const IMM_SUB_SHIFT: u32 = 3;

    pub const IMM_DATA_SHIFT: u32 = 7;

    pub const IMM_LOW7_MASK: u64 = 0x7F;

    pub const IMM_I64_SMALL_TAG: u64 = 0x01;

    pub const IMM_U64_SMALL_TAG: u64 = 0x09;

    pub const IMM_F64_TAG: u64 = 0x11;

    pub const TAG_FALSE: u64 = 0x19;

    pub const TAG_TRUE: u64 = 0x99;

    pub const IMM_BOOL_MASK_NO_BIT7: i32 = !0x80;

    pub const TAG_UNINIT: u64 = 0x21;

    pub const TAG_NULL: u64 = 0x29;

    pub const TAG_UNIT: u64 = 0x31;

    pub const IMM_CHAR_TAG: u64 = 0x39;

    pub const IMM_TERM_ID_TAG: u64 = 0x41;

    pub const IMM_SLOT_REF_TAG: u64 = 0x49;

    pub const IMM_CODE_TAG: u64 = 0x51;

    pub const IMM_USIZE_SMALL_TAG: u64 = 0x59;

    pub const IMM_ISIZE_SMALL_TAG: u64 = 0x61;

    pub const IMM_NARROW_TAG: u64 = 0x69;

    pub const IMM_ABSTRACT_PARAM_TAG: u64 = 0x71;

    pub const NARROW_U8: u64 = 0;

    pub const NARROW_U16: u64 = 1;

    pub const NARROW_U32: u64 = 2;

    pub const NARROW_I8: u64 = 3;

    pub const NARROW_I16: u64 = 4;

    pub const NARROW_I32: u64 = 5;

    pub const NARROW_F32: u64 = 6;

    pub const NARROW_F16: u64 = 7;

    pub const NARROW_BF16: u64 = 8;

    /// Inclusive minimum value for 57-bit signed small integer (`-(1 << 56)`).
    pub const SMALL_SIGNED_MIN: i64 = -(1i64 << 56);

    /// Inclusive maximum value for 57-bit signed small integer (`(1 << 56) - 1`).
    pub const SMALL_SIGNED_MAX: i64 = (1i64 << 56) - 1;

    /// Inclusive maximum value for 57-bit unsigned small integer (`(1 << 57) - 1`).
    pub const SMALL_UNSIGNED_MAX: u64 = (1u64 << 57) - 1;

    pub const ARENA_KIND_SHIFT: u32 = 56;

    pub const ARENA_IDX_SHIFT: u32 = 3;

    pub const ARENA_IDX_MASK: u64 = 0xFFFF_FFFF;
}

/// High-level discriminant view of a [`ComptimeVal`] (compatibility + inspection helper).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum VmValTag {
    Arena = 0,
    SmallI64 = 1,
    SmallU64 = 2,
    F64 = 3,
    Bool = 4,
    Uninit = 5,
    Null = 6,
    Unit = 7,
    Char = 8,
    Term = 9,
    SlotRef = 10,
    Code = 11,
    SmallUsize = 12,
    SmallIsize = 13,
    Narrow = 14,
    AbstractParam = 15,
}

/// Compact 64-bit tagged value (`8 B`, `Copy`, zero heap allocation) shared across
/// Tier 0, Tier 1 (`ComptimeBc`), and Tier 2 (`x86_64` W^X JIT).
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ComptimeVal(u64);

/// Backwards-compatible alias used across `fcu_elab` and existing callers.
pub type VmVal = ComptimeVal;

impl ComptimeVal {
    pub const UNINIT: Self = Self(layout::TAG_UNINIT);

    pub const NULL: Self = Self(layout::TAG_NULL);

    pub const UNIT: Self = Self(layout::TAG_UNIT);

    pub const FALSE: Self = Self(layout::TAG_FALSE);

    pub const TRUE: Self = Self(layout::TAG_TRUE);

    #[inline(always)]
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    #[inline(always)]
    pub const fn raw(self) -> u64 {
        self.0
    }

    // ── Constructors ────────────────────────────────────────────────────────

    #[inline(always)]
    pub const fn bool(v: bool) -> Self {
        if v { Self::TRUE } else { Self::FALSE }
    }

    #[inline(always)]
    pub const fn from_char(ch: char) -> Self {
        Self(((ch as u32 as u64) << layout::IMM_DATA_SHIFT) | layout::IMM_CHAR_TAG)
    }

    #[inline(always)]
    pub const fn term(id: TermId) -> Self {
        Self(((id.0 as u64) << layout::IMM_DATA_SHIFT) | layout::IMM_TERM_ID_TAG)
    }

    #[inline(always)]
    pub const fn slot_ref(id: SlotRefId) -> Self {
        Self(((id.0 as u64) << layout::IMM_DATA_SHIFT) | layout::IMM_SLOT_REF_TAG)
    }

    #[inline(always)]
    pub const fn code(id: CodeHandleId) -> Self {
        Self(((id.0 as u64) << layout::IMM_DATA_SHIFT) | layout::IMM_CODE_TAG)
    }

    #[inline(always)]
    pub const fn abstract_param(decl: DeclId) -> Self {
        Self(((decl.0 as u64) << layout::IMM_DATA_SHIFT) | layout::IMM_ABSTRACT_PARAM_TAG)
    }

    /// Construct an `ArenaHandle` (`idx` MUST be non-zero 1-based index into `ComptimeArena`).
    #[inline(always)]
    pub const fn arena_handle(kind: ArenaObjKind, idx: u32) -> Self {
        debug_assert!(idx != 0);
        Self(
            ((kind as u64) << layout::ARENA_KIND_SHIFT)
                | ((idx as u64) << layout::ARENA_IDX_SHIFT)
                | layout::TAG_ARENA,
        )
    }

    #[inline(always)]
    pub const fn from_i64_small_unchecked(v: i64) -> Self {
        Self(((v as u64) << layout::IMM_DATA_SHIFT) | layout::IMM_I64_SMALL_TAG)
    }

    #[inline(always)]
    pub const fn from_i64_small(v: i64) -> Option<Self> {
        if v >= layout::SMALL_SIGNED_MIN && v <= layout::SMALL_SIGNED_MAX {
            Some(Self::from_i64_small_unchecked(v))
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn from_u64_small_unchecked(v: u64) -> Self {
        Self((v << layout::IMM_DATA_SHIFT) | layout::IMM_U64_SMALL_TAG)
    }

    #[inline(always)]
    pub const fn from_u64_small(v: u64) -> Option<Self> {
        if v <= layout::SMALL_UNSIGNED_MAX {
            Some(Self::from_u64_small_unchecked(v))
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn from_usize_small_unchecked(v: usize) -> Self {
        Self(((v as u64) << layout::IMM_DATA_SHIFT) | layout::IMM_USIZE_SMALL_TAG)
    }

    #[inline(always)]
    pub const fn from_usize_small(v: usize) -> Option<Self> {
        if (v as u64) <= layout::SMALL_UNSIGNED_MAX {
            Some(Self::from_usize_small_unchecked(v))
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn from_isize_small_unchecked(v: isize) -> Self {
        Self(((v as i64 as u64) << layout::IMM_DATA_SHIFT) | layout::IMM_ISIZE_SMALL_TAG)
    }

    #[inline(always)]
    pub const fn from_isize_small(v: isize) -> Option<Self> {
        let i = v as i64;
        if i >= layout::SMALL_SIGNED_MIN && i <= layout::SMALL_SIGNED_MAX {
            Some(Self::from_isize_small_unchecked(v))
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn from_f64_bits_inline(bits: u64) -> Option<Self> {
        let rot = bits.rotate_left(4);
        if (rot & layout::ROT_F64_TAG_MASK) != 0 {
            Some(Self(rot))
        } else if (bits & layout::IMM_LOW7_MASK) == 0 {
            Some(Self(bits | layout::IMM_F64_TAG))
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn from_f64_inline(v: f64) -> Option<Self> {
        Self::from_f64_bits_inline(v.to_bits())
    }

    #[inline(always)]
    pub const fn from_f64_inline_unchecked(v: f64) -> Self {
        let bits = v.to_bits();
        let rot = bits.rotate_left(4);
        if (rot & layout::ROT_F64_TAG_MASK) != 0 {
            Self(rot)
        } else {
            Self(bits | layout::IMM_F64_TAG)
        }
    }

    #[inline(always)]
    pub const fn from_narrow(kind: NarrowKind, raw32: u32) -> Self {
        Self(
            ((kind as u64) << 39)
                | ((raw32 as u64) << layout::IMM_DATA_SHIFT)
                | layout::IMM_NARROW_TAG,
        )
    }

    #[inline(always)]
    pub const fn from_u8(v: u8) -> Self {
        Self::from_narrow(NarrowKind::U8, v as u32)
    }

    #[inline(always)]
    pub const fn from_u16(v: u16) -> Self {
        Self::from_narrow(NarrowKind::U16, v as u32)
    }

    #[inline(always)]
    pub const fn from_u32(v: u32) -> Self {
        Self::from_narrow(NarrowKind::U32, v)
    }

    #[inline(always)]
    pub const fn from_i8(v: i8) -> Self {
        Self::from_narrow(NarrowKind::I8, (v as i32) as u32)
    }

    #[inline(always)]
    pub const fn from_i16(v: i16) -> Self {
        Self::from_narrow(NarrowKind::I16, (v as i32) as u32)
    }

    #[inline(always)]
    pub const fn from_i32(v: i32) -> Self {
        Self::from_narrow(NarrowKind::I32, v as u32)
    }

    #[inline(always)]
    pub const fn from_f32_bits(bits: u32) -> Self {
        Self::from_narrow(NarrowKind::F32, bits)
    }

    #[inline(always)]
    pub const fn from_f16_bits(bits: u16) -> Self {
        Self::from_narrow(NarrowKind::F16, bits as u32)
    }

    #[inline(always)]
    pub const fn from_bf16_bits(bits: u16) -> Self {
        Self::from_narrow(NarrowKind::Bf16, bits as u32)
    }

    // ── Predicates & Extractors ─────────────────────────────────────────────

    #[inline(always)]
    pub const fn is_rotated_f64(self) -> bool {
        (self.0 & layout::ROT_F64_TAG_MASK) != 0
    }

    #[inline(always)]
    pub const fn is_arena_handle(self) -> bool {
        (self.0 & layout::TAG_MASK) == layout::TAG_ARENA && self.0 != 0
    }

    #[inline(always)]
    pub const fn is_imm(self) -> bool {
        (self.0 & layout::TAG_MASK) == layout::TAG_IMM
    }

    #[inline(always)]
    pub const fn low7(self) -> u64 {
        self.0 & layout::IMM_LOW7_MASK
    }

    #[inline(always)]
    pub const fn is_uninit(self) -> bool {
        self.0 == layout::TAG_UNINIT
    }

    #[inline(always)]
    pub const fn is_null(self) -> bool {
        self.0 == layout::TAG_NULL
    }

    #[inline(always)]
    pub const fn is_unit(self) -> bool {
        self.0 == layout::TAG_UNIT
    }

    #[inline(always)]
    pub const fn is_bool(self) -> bool {
        ((self.0 as i32) & layout::IMM_BOOL_MASK_NO_BIT7) == (layout::TAG_FALSE as i32)
            && (self.0 & !0x80) == layout::TAG_FALSE
    }

    #[inline(always)]
    pub const fn as_bool(self) -> Option<bool> {
        if self.0 == layout::TAG_FALSE {
            Some(false)
        } else if self.0 == layout::TAG_TRUE {
            Some(true)
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn as_char(self) -> Option<char> {
        if self.low7() == layout::IMM_CHAR_TAG {
            char::from_u32(((self.0 >> layout::IMM_DATA_SHIFT) & 0xFFFF_FFFF) as u32)
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn is_term(self) -> bool {
        self.low7() == layout::IMM_TERM_ID_TAG
    }

    #[inline(always)]
    pub const fn as_term(self) -> Option<TermId> {
        if self.low7() == layout::IMM_TERM_ID_TAG {
            Some(TermId(
                ((self.0 >> layout::IMM_DATA_SHIFT) & 0xFFFF_FFFF) as u32,
            ))
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn is_slot_ref(self) -> bool {
        self.low7() == layout::IMM_SLOT_REF_TAG
    }

    #[inline(always)]
    pub const fn as_slot_ref(self) -> Option<SlotRefId> {
        if self.low7() == layout::IMM_SLOT_REF_TAG {
            Some(SlotRefId(
                ((self.0 >> layout::IMM_DATA_SHIFT) & 0xFFFF_FFFF) as u32,
            ))
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn is_code(self) -> bool {
        self.low7() == layout::IMM_CODE_TAG
    }

    #[inline(always)]
    pub const fn as_code(self) -> Option<CodeHandleId> {
        if self.low7() == layout::IMM_CODE_TAG {
            Some(CodeHandleId(
                ((self.0 >> layout::IMM_DATA_SHIFT) & 0xFFFF_FFFF) as u32,
            ))
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn as_abstract_param(self) -> Option<DeclId> {
        if self.low7() == layout::IMM_ABSTRACT_PARAM_TAG {
            Some(DeclId(
                ((self.0 >> layout::IMM_DATA_SHIFT) & 0xFFFF_FFFF) as u32,
            ))
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn as_arena_handle(self) -> Option<(ArenaObjKind, u32)> {
        if self.is_arena_handle() {
            let kind_raw = (self.0 >> layout::ARENA_KIND_SHIFT) as u8;
            let idx = ((self.0 >> layout::ARENA_IDX_SHIFT) & layout::ARENA_IDX_MASK) as u32;
            if let Some(kind) = ArenaObjKind::from_u8(kind_raw) {
                if idx != 0 {
                    return Some((kind, idx));
                }
            }
        }
        None
    }

    #[inline(always)]
    pub const fn as_i64_small(self) -> Option<i64> {
        if self.low7() == layout::IMM_I64_SMALL_TAG {
            Some((self.0 as i64) >> layout::IMM_DATA_SHIFT)
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn as_u64_small(self) -> Option<u64> {
        if self.low7() == layout::IMM_U64_SMALL_TAG {
            Some(self.0 >> layout::IMM_DATA_SHIFT)
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn as_usize_small(self) -> Option<usize> {
        if self.low7() == layout::IMM_USIZE_SMALL_TAG {
            Some((self.0 >> layout::IMM_DATA_SHIFT) as usize)
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn as_isize_small(self) -> Option<isize> {
        if self.low7() == layout::IMM_ISIZE_SMALL_TAG {
            Some(((self.0 as i64) >> layout::IMM_DATA_SHIFT) as isize)
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn as_f64_bits_inline(self) -> Option<u64> {
        if self.is_rotated_f64() {
            Some(self.0.rotate_right(4))
        } else if self.low7() == layout::IMM_F64_TAG {
            Some(self.0 & !layout::IMM_LOW7_MASK)
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn as_f64_inline(self) -> Option<f64> {
        match self.as_f64_bits_inline() {
            Some(bits) => Some(f64::from_bits(bits)),
            None => None,
        }
    }

    #[inline(always)]
    pub const fn as_narrow(self) -> Option<(NarrowKind, u32)> {
        if self.low7() == layout::IMM_NARROW_TAG {
            let raw32 = ((self.0 >> layout::IMM_DATA_SHIFT) & 0xFFFF_FFFF) as u32;
            let kind_raw = ((self.0 >> 39) & 0xF) as u8;
            if let Some(kind) = NarrowKind::from_u8(kind_raw) {
                return Some((kind, raw32));
            }
        }
        None
    }

    /// Extract any inline integer immediate directly as `i128` (zero heap allocation).
    #[inline(always)]
    pub const fn as_inline_i128(self) -> Option<i128> {
        match self.low7() {
            layout::IMM_I64_SMALL_TAG => Some(((self.0 as i64) >> layout::IMM_DATA_SHIFT) as i128),
            layout::IMM_U64_SMALL_TAG => Some((self.0 >> layout::IMM_DATA_SHIFT) as i128),
            layout::IMM_USIZE_SMALL_TAG => Some((self.0 >> layout::IMM_DATA_SHIFT) as i128),
            layout::IMM_ISIZE_SMALL_TAG => {
                Some(((self.0 as i64) >> layout::IMM_DATA_SHIFT) as i128)
            }
            layout::IMM_NARROW_TAG => {
                let raw32 = ((self.0 >> layout::IMM_DATA_SHIFT) & 0xFFFF_FFFF) as u32;
                let kind_raw = ((self.0 >> 39) & 0xF) as u8;
                match kind_raw {
                    0..=2 => Some(raw32 as i128),
                    3..=5 => Some((raw32 as i32) as i128),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Classify the high-level discriminant tag of this value.
    #[inline(always)]
    pub const fn tag(self) -> VmValTag {
        if self.is_rotated_f64() {
            return VmValTag::F64;
        }
        if (self.0 & layout::TAG_MASK) == layout::TAG_ARENA {
            return VmValTag::Arena;
        }
        match self.low7() {
            layout::IMM_I64_SMALL_TAG => VmValTag::SmallI64,
            layout::IMM_U64_SMALL_TAG => VmValTag::SmallU64,
            layout::IMM_F64_TAG => VmValTag::F64,
            layout::TAG_FALSE => VmValTag::Bool,
            layout::TAG_UNINIT => VmValTag::Uninit,
            layout::TAG_NULL => VmValTag::Null,
            layout::TAG_UNIT => VmValTag::Unit,
            layout::IMM_CHAR_TAG => VmValTag::Char,
            layout::IMM_TERM_ID_TAG => VmValTag::Term,
            layout::IMM_SLOT_REF_TAG => VmValTag::SlotRef,
            layout::IMM_CODE_TAG => VmValTag::Code,
            layout::IMM_USIZE_SMALL_TAG => VmValTag::SmallUsize,
            layout::IMM_ISIZE_SMALL_TAG => VmValTag::SmallIsize,
            layout::IMM_NARROW_TAG => VmValTag::Narrow,
            layout::IMM_ABSTRACT_PARAM_TAG => VmValTag::AbstractParam,
            _ => VmValTag::Uninit,
        }
    }
}

impl fmt::Debug for ComptimeVal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl fmt::Display for ComptimeVal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(bits) = self.as_f64_bits_inline() {
            return write!(f, "(vm-f64 {})", f64::from_bits(bits));
        }
        if let Some((kind, idx)) = self.as_arena_handle() {
            return write!(f, "(vm-arena {kind:?} #{idx})");
        }
        if let Some(b) = self.as_bool() {
            return write!(f, "(vm-bool {b})");
        }
        if let Some(v) = self.as_i64_small() {
            return write!(f, "(vm-i64 {v})");
        }
        if let Some(v) = self.as_u64_small() {
            return write!(f, "(vm-u64 {v})");
        }
        if let Some(v) = self.as_usize_small() {
            return write!(f, "(vm-usize {v})");
        }
        if let Some(v) = self.as_isize_small() {
            return write!(f, "(vm-isize {v})");
        }
        if let Some((kind, raw)) = self.as_narrow() {
            return write!(f, "(vm-narrow {kind:?} 0x{raw:x})");
        }
        if let Some(ch) = self.as_char() {
            return write!(f, "(vm-char {ch:?})");
        }
        if let Some(t) = self.as_term() {
            return write!(f, "(vm-term {t:?})");
        }
        if let Some(r) = self.as_slot_ref() {
            return write!(f, "(vm-slot-ref {})", r.0);
        }
        if let Some(c) = self.as_code() {
            return write!(f, "(vm-code {})", c.0);
        }
        if let Some(d) = self.as_abstract_param() {
            return write!(f, "(vm-abstract-param {})", d.0);
        }
        if self.is_unit() {
            return f.write_str("(vm-unit)");
        }
        if self.is_null() {
            return f.write_str("(vm-null)");
        }
        if self.is_uninit() {
            return f.write_str("(vm-uninit)");
        }
        write!(f, "(vm-raw 0x{:016x})", self.0)
    }
}

// ── Compile-time JIT ABI layout assertions (`03-body-ir-and-comptime.md` §三.2.4) ──
const _: () = {
    assert!(std::mem::size_of::<ComptimeVal>() == 8);
    assert!(std::mem::align_of::<ComptimeVal>() == 8);
    assert!(std::mem::size_of::<SlotRefId>() == 4);
    assert!(std::mem::size_of::<CodeHandleId>() == 4);
    assert!(ComptimeVal::FALSE.raw() == layout::TAG_FALSE);
    assert!(ComptimeVal::TRUE.raw() == layout::TAG_TRUE);
    assert!(
        (ComptimeVal::FALSE.raw() as i32 & layout::IMM_BOOL_MASK_NO_BIT7)
            == layout::TAG_FALSE as i32
    );
    assert!(
        (ComptimeVal::TRUE.raw() as i32 & layout::IMM_BOOL_MASK_NO_BIT7)
            == layout::TAG_FALSE as i32
    );
    assert!(ComptimeVal::UNINIT.raw() == layout::TAG_UNINIT);
    assert!(ComptimeVal::NULL.raw() == layout::TAG_NULL);
    assert!(ComptimeVal::UNIT.raw() == layout::TAG_UNIT);
    assert!(ComptimeVal::from_i64_small_unchecked(0).raw() == layout::IMM_I64_SMALL_TAG);
    assert!(ComptimeVal::from_i64_small_unchecked(1).raw() == (1 << 7) | layout::IMM_I64_SMALL_TAG);
    assert!(
        ComptimeVal::from_i64_small_unchecked(-1)
            .as_i64_small()
            .unwrap()
            == -1
    );
    assert!(ComptimeVal::from_u64_small_unchecked(0).raw() == layout::IMM_U64_SMALL_TAG);
    assert!(ComptimeVal::from_usize_small_unchecked(0).raw() == layout::IMM_USIZE_SMALL_TAG);
    assert!(ComptimeVal::from_isize_small_unchecked(0).raw() == layout::IMM_ISIZE_SMALL_TAG);
    assert!(ComptimeVal::from_f64_inline_unchecked(0.0).raw() == layout::IMM_F64_TAG);
    assert!((1.5_f64.to_bits().rotate_left(4) & layout::ROT_F64_TAG_MASK) != 0);
    assert!(ComptimeVal::from_f64_inline_unchecked(1.5).raw() == 1.5_f64.to_bits().rotate_left(4));
    assert!(ComptimeVal::term(TermId(0)).raw() == layout::IMM_TERM_ID_TAG);
    assert!(ComptimeVal::slot_ref(SlotRefId(0)).raw() == layout::IMM_SLOT_REF_TAG);
    assert!(ComptimeVal::code(CodeHandleId(0)).raw() == layout::IMM_CODE_TAG);
    assert!(ComptimeVal::abstract_param(DeclId(0)).raw() == layout::IMM_ABSTRACT_PARAM_TAG);
};
