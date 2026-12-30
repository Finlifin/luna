//! Complete lossless encoding and decoding of all 62 `Term` variants (`RawTag(0..=71)`).
//!
//! Strict AGENTS.md §5 invariants enforced here:
//! - ZERO special-casing for `Tuple` or `meta.List<Type>`: `NormalForm` stays generic
//!   and its head never unfolds.
//! - Call-site local `RuntimeId` and active inference `MetaId` are structurally absent.
//! - `ErrorResult` flattens nested error rows, deduplicates, sorts in canonical
//!   thread-independent order, and collapses empty rows to `result`.
//! - `ContextualClosure` collapses empty closure contexts to `signature`.
//! - `FieldType` reduces closed `Record` + `ValSymbol` directly; `ValListConcat` flattens
//!   nested list concatenations of the same list type.
//! - `ValIntI32` vs `ValIntBig` picks zero-extra `ValIntI32` whenever a value fits in `i32`,
//!   strips leading zero limbs, and normalizes `-0` to `+0`.
//! - `ValBitVec` masks high padding bits above `width` to zero.

use crate::handles::{DeclId, GlobalRuntimeId, RawTag, Sort, SymId, TermId};
use smallvec::SmallVec;

/// Primitive built-in types (30 pre-interned primitives plus width-dependent types).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Primitive {
    Type,
    Object,
    Bool,
    Char,
    Str,
    Symbol,
    Integer,
    Float,
    Unit,
    Void,
    Never,
    Continuation,
    MemoryView,
    MemoryEffect,
    I8,
    I16,
    I32,
    I64,
    I128,
    U8,
    U16,
    U32,
    U64,
    U128,
    Isize,
    Usize,
    F16,
    Bf16,
    F32,
    F64,
    BitVec(u32),
    /// Nonstandard machine widths. Use `fixed_integer` to canonicalize standard widths.
    SizedInt {
        signed: bool,
        width: u8,
    },
}

impl Primitive {
    /// Machine integer domains have the same bounds as comptime_runtime::MachineInteger.
    pub const fn fixed_integer(signed: bool, width: u8) -> Option<Self> {
        Some(match (signed, width) {
            (true, 8) => Self::I8,
            (true, 16) => Self::I16,
            (true, 32) => Self::I32,
            (true, 64) => Self::I64,
            (true, 128) => Self::I128,
            (false, 8) => Self::U8,
            (false, 16) => Self::U16,
            (false, 32) => Self::U32,
            (false, 64) => Self::U64,
            (false, 128) => Self::U128,
            (_, 1..=128) => Self::SizedInt { signed, width },
            _ => return None,
        })
    }

    /// Primitive IDs also serve as trait lookup keys. Only 0..=29 are TermIds.
    const INT_BASE: u32 = 32;

    #[inline]
    pub const fn from_fixed_id(id: u32) -> Option<Self> {
        match id {
            0 => Some(Self::Type),
            1 => Some(Self::Object),
            2 => Some(Self::Bool),
            3 => Some(Self::Char),
            4 => Some(Self::Str),
            5 => Some(Self::Symbol),
            6 => Some(Self::Integer),
            7 => Some(Self::Float),
            8 => Some(Self::Unit),
            9 => Some(Self::Void),
            10 => Some(Self::Never),
            11 => Some(Self::Continuation),
            12 => Some(Self::MemoryView),
            13 => Some(Self::MemoryEffect),
            14 => Some(Self::I8),
            15 => Some(Self::I16),
            16 => Some(Self::I32),
            17 => Some(Self::I64),
            18 => Some(Self::I128),
            19 => Some(Self::U8),
            20 => Some(Self::U16),
            21 => Some(Self::U32),
            22 => Some(Self::U64),
            23 => Some(Self::U128),
            24 => Some(Self::Isize),
            25 => Some(Self::Usize),
            26 => Some(Self::F16),
            27 => Some(Self::Bf16),
            28 => Some(Self::F32),
            29 => Some(Self::F64),
            id if id >= Self::INT_BASE && id < Self::INT_BASE + 256 => {
                let n = id - Self::INT_BASE;
                match Self::fixed_integer(n & 1 != 0, (n / 2 + 1) as u8) {
                    Some(p @ Self::SizedInt { .. }) => Some(p),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Stable ID for non-`BitVec` primitives.
    #[inline]
    pub const fn fixed_id(self) -> Option<u32> {
        match self {
            Self::Type => Some(0),
            Self::Object => Some(1),
            Self::Bool => Some(2),
            Self::Char => Some(3),
            Self::Str => Some(4),
            Self::Symbol => Some(5),
            Self::Integer => Some(6),
            Self::Float => Some(7),
            Self::Unit => Some(8),
            Self::Void => Some(9),
            Self::Never => Some(10),
            Self::Continuation => Some(11),
            Self::MemoryView => Some(12),
            Self::MemoryEffect => Some(13),
            Self::I8 => Some(14),
            Self::I16 => Some(15),
            Self::I32 => Some(16),
            Self::I64 => Some(17),
            Self::I128 => Some(18),
            Self::U8 => Some(19),
            Self::U16 => Some(20),
            Self::U32 => Some(21),
            Self::U64 => Some(22),
            Self::U128 => Some(23),
            Self::Isize => Some(24),
            Self::Usize => Some(25),
            Self::F16 => Some(26),
            Self::Bf16 => Some(27),
            Self::F32 => Some(28),
            Self::F64 => Some(29),
            Self::SizedInt { signed, width } => {
                Some(Self::INT_BASE + 2 * (width as u32 - 1) + signed as u32)
            }
            Self::BitVec(_) => None,
        }
    }

    /// Pre-interned `TermId` if this primitive is in slots `0..40`.
    #[inline]
    pub const fn preinterned_term_id(self) -> Option<TermId> {
        match self {
            Self::BitVec(1) => Some(TermId::BV1),
            Self::BitVec(8) => Some(TermId::BV8),
            Self::BitVec(16) => Some(TermId::BV16),
            Self::BitVec(32) => Some(TermId::BV32),
            Self::BitVec(64) => Some(TermId::BV64),
            Self::BitVec(_) | Self::SizedInt { .. } => None,
            other => match other.fixed_id() {
                Some(id) => Some(TermId(id)),
                None => None,
            },
        }
    }

    /// `(signed, bit_width)` for fixed-width integer primitives (excluding `isize`/`usize`).
    #[inline]
    pub const fn fixed_integer_layout(self) -> Option<(bool, u32)> {
        match self {
            Self::I8 => Some((true, 8)),
            Self::I16 => Some((true, 16)),
            Self::I32 => Some((true, 32)),
            Self::I64 => Some((true, 64)),
            Self::I128 => Some((true, 128)),
            Self::U8 => Some((false, 8)),
            Self::U16 => Some((false, 16)),
            Self::U32 => Some((false, 32)),
            Self::U64 => Some((false, 64)),
            Self::U128 => Some((false, 128)),
            Self::SizedInt { signed, width } => Some((signed, width as u32)),
            _ => None,
        }
    }

    /// Whether this primitive is strictly comptime-only (no runtime physical storage).
    #[inline]
    pub const fn is_comptime_only(self) -> bool {
        matches!(
            self,
            Self::Type
                | Self::Object
                | Self::Integer
                | Self::Float
                | Self::Unit
                | Self::MemoryView
                | Self::MemoryEffect
        )
    }

    /// Canonical S-expression name of a fixed primitive.
    #[inline]
    pub fn sexpr_name(self) -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed(match self {
            Self::SizedInt { signed, width } => {
                return format!("{}{width}", if signed { 'i' } else { 'u' }).into();
            }
            Self::Type => "type",
            Self::Object => "object",
            Self::Bool => "bool",
            Self::Char => "char",
            Self::Str => "str",
            Self::Symbol => "symbol",
            Self::Integer => "integer",
            Self::Float => "float",
            Self::Unit => "unit",
            Self::Void => "void",
            Self::Never => "never",
            Self::Continuation => "continuation",
            Self::MemoryView => "memory-view",
            Self::MemoryEffect => "memory-effect",
            Self::I8 => "i8",
            Self::I16 => "i16",
            Self::I32 => "i32",
            Self::I64 => "i64",
            Self::I128 => "i128",
            Self::U8 => "u8",
            Self::U16 => "u16",
            Self::U32 => "u32",
            Self::U64 => "u64",
            Self::U128 => "u128",
            Self::Isize => "isize",
            Self::Usize => "usize",
            Self::F16 => "f16",
            Self::Bf16 => "bf16",
            Self::F32 => "f32",
            Self::F64 => "f64",
            Self::BitVec(_) => "bitvec",
        })
    }
}

/// Domain markers (5 built-in quantification domains, pre-interned at `TermId(30..35)`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DomainMarker {
    ClosureContext = 0,
    EffectRow = 1,
    ErrorRow = 2,
    Reachability = 3,
    Any = 4,
}

impl DomainMarker {
    #[inline]
    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::ClosureContext),
            1 => Some(Self::EffectRow),
            2 => Some(Self::ErrorRow),
            3 => Some(Self::Reachability),
            4 => Some(Self::Any),
            _ => None,
        }
    }

    #[inline]
    pub const fn preinterned_term_id(self) -> TermId {
        TermId(30 + (self as u32))
    }

    #[inline]
    pub const fn sexpr_name(self) -> &'static str {
        match self {
            Self::ClosureContext => "closure-context-type",
            Self::EffectRow => "effect-row-type",
            Self::ErrorRow => "error-row-type",
            Self::Reachability => "reachability-type",
            Self::Any => "any-type",
        }
    }
}

/// Parameter entry for `Function` and `TypeCore` telescopes.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ParamSpec {
    pub ty: TermId,
    pub sort: Sort,
}

/// One algebraic effect operation entry inside `Computation`.
///
/// `layer` distinguishes explicitly stacked prefixes (`#ask<T> #ask<U> A`, where `ask<U>` has
/// `layer = 1` relative to `ask<T>` at `layer = 0`) from independent single-layer demands
/// (`#[ask<T>, ask<U>] A`, where both have `layer = 0` and share the nearest entry when `U = T`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EffectOp {
    pub decl: DeclId,
    pub args: SmallVec<[TermId; 2]>,
    pub layer: u32,
}

/// Borrowed effect operation entry for zero-allocation interning.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EffectOpRef<'a> {
    pub decl: DeclId,
    pub args: &'a [TermId],
}

/// Arbitrary-precision signed integer in little-endian base-`2^32` limbs.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BigIntData {
    pub negative: bool,
    pub limbs: SmallVec<[u32; 4]>,
}

impl BigIntData {
    pub fn from_i128(v: i128) -> Self {
        if v == 0 {
            return Self {
                negative: false,
                limbs: SmallVec::new(),
            };
        }
        let negative = v < 0;
        let mag: u128 = v.unsigned_abs();
        let mut limbs = SmallVec::new();
        let mut rem = mag;
        while rem != 0 {
            limbs.push((rem & 0xFFFF_FFFF) as u32);
            rem >>= 32;
        }
        Self { negative, limbs }
    }

    pub fn from_u128(v: u128) -> Self {
        let mut limbs = SmallVec::new();
        let mut rem = v;
        while rem != 0 {
            limbs.push((rem & 0xFFFF_FFFF) as u32);
            rem >>= 32;
        }
        Self {
            negative: false,
            limbs,
        }
    }

    /// Check mathematical magnitude before conversion to a machine integer.
    pub fn fits_integer(&self, signed: bool, width: u32) -> bool {
        let limbs = trim_zero_limbs(&self.limbs);
        let Some((&high, rest)) = limbs.split_last() else {
            return true;
        };
        if self.negative && !signed {
            return false;
        }
        let bits = rest.len() * 32 + (32 - high.leading_zeros()) as usize;
        if !signed {
            return bits <= width as usize;
        }
        // The one extra negative value is exactly -2^(width - 1).
        bits < width as usize
            || (self.negative
                && bits == width as usize
                && high.is_power_of_two()
                && rest.iter().all(|&x| x == 0))
    }

    /// Try converting this integer to an `i32` (for the zero-extra `ValIntI32` fast path).
    pub fn to_i32(&self) -> Option<i32> {
        let trimmed = trim_zero_limbs(&self.limbs);
        if trimmed.is_empty() {
            return Some(0);
        }
        if trimmed.len() > 1 {
            return None;
        }
        let mag = trimmed[0];
        if !self.negative {
            i32::try_from(mag).ok()
        } else if mag == (i32::MIN as u32) {
            Some(i32::MIN)
        } else {
            i32::try_from(mag).ok().map(|x| -x)
        }
    }

    /// Try converting to `u64` (used by fixed-size array length extraction).
    pub fn to_u64(&self) -> Option<u64> {
        if self.negative {
            let trimmed = trim_zero_limbs(&self.limbs);
            return if trimmed.is_empty() { Some(0) } else { None };
        }
        let trimmed = trim_zero_limbs(&self.limbs);
        match trimmed.len() {
            0 => Some(0),
            1 => Some(trimmed[0] as u64),
            2 => Some((trimmed[0] as u64) | ((trimmed[1] as u64) << 32)),
            _ => None,
        }
    }
}

/// Exact decimal float literal value (`digits * 10^exponent`, preserving `-0.0`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DecimalData {
    /// Interned ASCII decimal digit string (without sign or decimal point).
    pub digits: SymId,
    pub negative: bool,
    pub exp_negative: bool,
    /// Little-endian base-`2^32` magnitude of exponent.
    pub exp_limbs: SmallVec<[u32; 2]>,
}

/// Fixed-width bit-vector value (high padding bits above `width` are always cleared).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BitVecData {
    pub width: u32,
    pub words: SmallVec<[u32; 2]>,
}

/// Foreign calling convention attached to a function pointer type (`^attrs.abi(...) fn(...)`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AbiKind {
    C = 0,
    System = 1,
    Stdcall = 2,
    Win64 = 3,
    Sysv64 = 4,
}

impl AbiKind {
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::C),
            1 => Some(Self::System),
            2 => Some(Self::Stdcall),
            3 => Some(Self::Win64),
            4 => Some(Self::Sysv64),
            _ => None,
        }
    }

    #[inline]
    pub fn from_sym_str(s: &str) -> Option<Self> {
        match s {
            "c" => Some(Self::C),
            "system" => Some(Self::System),
            "stdcall" => Some(Self::Stdcall),
            "win64" => Some(Self::Win64),
            "sysv64" => Some(Self::Sysv64),
            _ => None,
        }
    }

    #[inline]
    pub const fn sym_str(self) -> &'static str {
        match self {
            Self::C => "c",
            Self::System => "system",
            Self::Stdcall => "stdcall",
            Self::Win64 => "win64",
            Self::Sysv64 => "sysv64",
        }
    }
}

/// Callback value-refinement guarantee bitflags carried on [`TermKey::RefinedCallback`].
pub mod callback_guarantee {
    pub const REPEATABLE: u8 = 1 << 0;

    pub const NONESCAPING_ARGS: u8 = 1 << 1;

    pub const RETURNS_ONLY: u8 = 1 << 2;
}

/// Borrowed input key for zero-allocation term interning into [`crate::SemanticPool`].
#[derive(Clone, Debug)]
pub enum TermKey<'a> {
    Primitive(Primitive),
    DomainMarker(DomainMarker),
    Optional(TermId),
    Pointer(TermId),
    Lift(TermId),
    ComptimeFunction(TermId),
    UnsafeFunction(TermId),
    PureFunction(TermId),
    AbiFunction {
        abi: AbiKind,
        variadic: bool,
        inner: TermId,
    },
    NormalFormFunction {
        inner: TermId,
        collector_index: Option<u32>,
    },
    Nominal {
        decl: DeclId,
        args: &'a [TermId],
    },
    TraitObject {
        interface: DeclId,
        args: &'a [TermId],
    },
    RefinedTrait {
        base: TermId,
        interface: DeclId,
        args: &'a [TermId],
    },
    RefinedCallback {
        base: TermId,
        guarantees: u8,
    },
    NormalForm {
        head: DeclId,
        sort: Sort,
        args: &'a [TermId],
    },
    Function {
        params: &'a [ParamSpec],
        result: TermId,
    },
    ErrorResult {
        errors: &'a [TermId],
        result: TermId,
    },
    DeferredErrorResult {
        errors: TermId,
        result: TermId,
    },
    Computation {
        effects: &'a [EffectOpRef<'a>],
        result: TermId,
    },
    ContextualClosure {
        context: TermId,
        signature: TermId,
    },
    Closure {
        environment: &'a [TermId],
        signature: TermId,
    },
    ClosureContextValue(&'a [TermId]),
    Tuple(&'a [TermId]),
    Record(&'a [(SymId, TermId)]),
    FieldType {
        subject: TermId,
        field: TermId,
    },
    VariantFieldType {
        subject: TermId,
        variant: TermId,
        field: TermId,
    },
    AssociatedType {
        interface: DeclId,
        member: DeclId,
        subject: TermId,
        args: &'a [TermId],
    },
    AssociatedValue {
        interface: DeclId,
        member: DeclId,
        subject: TermId,
        args: &'a [TermId],
    },
    AssociatedTypeCall {
        interface: DeclId,
        member: DeclId,
        subject: TermId,
        args: &'a [TermId],
        call_args: &'a [TermId],
    },
    ComptimeCall {
        decl: DeclId,
        ty: TermId,
        type_args: &'a [TermId],
        args: &'a [TermId],
    },
    CodeExpr {
        context: &'a [(SymId, TermId)],
        result: TermId,
    },
    UnsafeCodeExpr {
        context: &'a [(SymId, TermId)],
        result: TermId,
    },
    CodePattern {
        subject: TermId,
        context: &'a [(SymId, TermId)],
    },
    Hole {
        index: u16,
        sort: Sort,
    },
    Bound {
        depth: u32,
        index: u32,
        sort: Sort,
    },
    Rigid {
        decl: DeclId,
        sort: Sort,
    },
    RuntimeGlobal(GlobalRuntimeId),
    RuntimeField {
        base: TermId,
        field_index: u32,
    },
    TypeCore {
        holes: &'a [ParamSpec],
        body: TermId,
    },
    ValUnit,
    ValBool(bool),
    ValChar(char),
    ValFloat16(u16),
    ValBFloat16(u16),
    ValFloat32(u32),
    ValFloat64(u64),
    ValIntI32(i32),
    ValIntBig {
        negative: bool,
        limbs: &'a [u32],
    },
    ValDecimal {
        digits: SymId,
        negative: bool,
        exp_negative: bool,
        exp_limbs: &'a [u32],
    },
    ValBitVec {
        width: u32,
        words: &'a [u32],
    },
    ValString(SymId),
    ValSymbol(SymId),
    ValTuple(&'a [TermId]),
    ValRecord(&'a [(SymId, TermId)]),
    /// Typed ordered `meta.Object` entries preserving exact Flurry `(key, entry_type, value)`.
    ValTypedRecord(&'a [(SymId, TermId, TermId)]),
    /// Unforgeable compiler-recognized `'builtin` attribute / declaration anchor value.
    ValBuiltinAttr {
        id: crate::builtin_ids::BuiltinAttrId,
        payload: TermId,
    },
    ValNominal {
        ty: TermId,
        variant: Option<u32>,
        fields: &'a [TermId],
    },
    ValListConcat {
        ty: TermId,
        parts: &'a [TermId],
    },
    ValOptional {
        ty: TermId,
        value: Option<TermId>,
    },
    ValError {
        ty: TermId,
        label: Option<TermId>,
        value: TermId,
    },
    ValFunction {
        decl: DeclId,
        args: &'a [TermId],
    },
    ValMethod {
        interface: DeclId,
        member: DeclId,
        subject: TermId,
        interface_args: &'a [TermId],
        method_args: &'a [TermId],
    },
    ValClosureSnapshot {
        factory: DeclId,
        args: &'a [TermId],
    },
    ValClosure {
        ty: TermId,
        body_sexpr: SymId,
        captures: &'a [TermId],
    },
    ValStoreHandle {
        store: u64,
        index: u64,
    },
}

/// Decoded structured view of any interned `TermId`.
///
/// Uses inline `SmallVec` buffers so decoding typical terms (0..4 children) incurs
/// zero heap allocation, while seamlessly supporting both dynamic lanes and zero-copy
/// mounted `.flimg` lanes (with disk-handle remapping already resolved).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TermData {
    Primitive(Primitive),
    DomainMarker(DomainMarker),
    Optional(TermId),
    Pointer(TermId),
    Lift(TermId),
    ComptimeFunction(TermId),
    UnsafeFunction(TermId),
    PureFunction(TermId),
    AbiFunction {
        abi: AbiKind,
        variadic: bool,
        inner: TermId,
    },
    NormalFormFunction {
        inner: TermId,
        collector_index: Option<u32>,
    },
    Nominal {
        decl: DeclId,
        args: SmallVec<[TermId; 4]>,
    },
    TraitObject {
        interface: DeclId,
        args: SmallVec<[TermId; 4]>,
    },
    RefinedTrait {
        base: TermId,
        interface: DeclId,
        args: SmallVec<[TermId; 2]>,
    },
    RefinedCallback {
        base: TermId,
        guarantees: u8,
    },
    NormalForm {
        head: DeclId,
        sort: Sort,
        args: SmallVec<[TermId; 4]>,
    },
    Function {
        params: SmallVec<[ParamSpec; 4]>,
        result: TermId,
    },
    ErrorResult {
        errors: SmallVec<[TermId; 4]>,
        result: TermId,
    },
    DeferredErrorResult {
        errors: TermId,
        result: TermId,
    },
    Computation {
        effects: SmallVec<[EffectOp; 2]>,
        result: TermId,
    },
    ContextualClosure {
        context: TermId,
        signature: TermId,
    },
    Closure {
        environment: SmallVec<[TermId; 4]>,
        signature: TermId,
    },
    ClosureContextValue(SmallVec<[TermId; 4]>),
    Tuple(SmallVec<[TermId; 4]>),
    Record(SmallVec<[(SymId, TermId); 4]>),
    FieldType {
        subject: TermId,
        field: TermId,
    },
    VariantFieldType {
        subject: TermId,
        variant: TermId,
        field: TermId,
    },
    AssociatedType {
        interface: DeclId,
        member: DeclId,
        subject: TermId,
        args: SmallVec<[TermId; 4]>,
    },
    AssociatedValue {
        interface: DeclId,
        member: DeclId,
        subject: TermId,
        args: SmallVec<[TermId; 4]>,
    },
    AssociatedTypeCall {
        interface: DeclId,
        member: DeclId,
        subject: TermId,
        args: SmallVec<[TermId; 2]>,
        call_args: SmallVec<[TermId; 2]>,
    },
    ComptimeCall {
        decl: DeclId,
        ty: TermId,
        type_args: SmallVec<[TermId; 2]>,
        args: SmallVec<[TermId; 4]>,
    },
    CodeExpr {
        context: SmallVec<[(SymId, TermId); 4]>,
        result: TermId,
    },
    CodePattern {
        subject: TermId,
        context: SmallVec<[(SymId, TermId); 4]>,
    },
    Hole {
        index: u16,
        sort: Sort,
    },
    Bound {
        depth: u32,
        index: u32,
        sort: Sort,
    },
    Rigid {
        decl: DeclId,
        sort: Sort,
    },
    RuntimeGlobal(GlobalRuntimeId),
    RuntimeField {
        base: TermId,
        field_index: u32,
    },
    TypeCore {
        holes: SmallVec<[ParamSpec; 4]>,
        body: TermId,
    },
    ValUnit,
    ValBool(bool),
    ValChar(char),
    ValFloat16(u16),
    ValBFloat16(u16),
    ValFloat32(u32),
    ValFloat64(u64),
    ValInt(BigIntData),
    ValDecimal(DecimalData),
    ValBitVec(BitVecData),
    ValString(SymId),
    ValSymbol(SymId),
    ValTuple(SmallVec<[TermId; 4]>),
    ValRecord(SmallVec<[(SymId, TermId); 4]>),
    ValBuiltinAttr {
        id: crate::builtin_ids::BuiltinAttrId,
        payload: TermId,
    },
    ValNominal {
        ty: TermId,
        variant: Option<u32>,
        fields: SmallVec<[TermId; 4]>,
    },
    ValListConcat {
        ty: TermId,
        parts: SmallVec<[TermId; 4]>,
    },
    ValOptional {
        ty: TermId,
        value: Option<TermId>,
    },
    ValError {
        ty: TermId,
        label: Option<TermId>,
        value: TermId,
    },
    ValFunction {
        decl: DeclId,
        args: SmallVec<[TermId; 4]>,
    },
    ValMethod {
        interface: DeclId,
        member: DeclId,
        subject: TermId,
        interface_args: SmallVec<[TermId; 2]>,
        method_args: SmallVec<[TermId; 2]>,
    },
    ValClosureSnapshot {
        factory: DeclId,
        args: SmallVec<[TermId; 4]>,
    },
    ValClosure {
        ty: TermId,
        body_sexpr: SymId,
        captures: SmallVec<[TermId; 4]>,
    },
    ValStoreHandle {
        store: u64,
        index: u64,
    },
}

// ── Bit-packing helpers shared by encoder and decoder ────────────────────────

#[inline(always)]
pub(crate) fn pack_hole(index: u16, sort: Sort) -> u32 {
    (sort.as_u32() << 16) | (index as u32)
}

#[inline(always)]
pub(crate) fn unpack_hole(data: u32) -> (u16, Sort) {
    let index = (data & 0xFFFF) as u16;
    let sort = Sort::from_u8(((data >> 16) & 0x3) as u8).unwrap_or(Sort::Runtime);
    (index, sort)
}

#[inline(always)]
pub(crate) fn can_pack_bound(depth: u32, index: u32) -> bool {
    depth <= 0xFFFF && index <= 0x3FFF
}

#[inline(always)]
pub(crate) fn pack_bound(depth: u32, index: u32, sort: Sort) -> u32 {
    debug_assert!(can_pack_bound(depth, index));
    (sort.as_u32() << 30) | ((depth & 0xFFFF) << 14) | (index & 0x3FFF)
}

#[inline(always)]
pub(crate) fn unpack_bound(data: u32) -> (u32, u32, Sort) {
    let sort = Sort::from_u8((data >> 30) as u8).unwrap_or(Sort::Type);
    let depth = (data >> 14) & 0xFFFF;
    let index = data & 0x3FFF;
    (depth, index, sort)
}

#[inline]
pub(crate) fn pack_sorts(params: &[ParamSpec], out: &mut SmallVec<[u32; 16]>) {
    let word_count = params.len().div_ceil(16);
    for w in 0..word_count {
        let mut bits = 0u32;
        for j in 0..16 {
            let idx = w * 16 + j;
            if idx >= params.len() {
                break;
            }
            bits |= (params[idx].sort.as_u32() & 0x3) << (j * 2);
        }
        out.push(bits);
    }
}

#[inline]
pub(crate) fn unpack_sort(packed_words: &[u32], param_idx: usize) -> Sort {
    let w = packed_words[param_idx / 16];
    let shift = (param_idx % 16) * 2;
    Sort::from_u8(((w >> shift) & 0x3) as u8).unwrap_or(Sort::Type)
}

#[inline]
pub(crate) fn trim_zero_limbs(limbs: &[u32]) -> &[u32] {
    let mut len = limbs.len();
    while len > 0 && limbs[len - 1] == 0 {
        len -= 1;
    }
    &limbs[..len]
}

/// Normalize bit-vector words to exact `ceil(width / 32)` length with unused top bits zeroed.
pub(crate) fn normalize_bitvec_words(width: u32, words: &[u32]) -> SmallVec<[u32; 4]> {
    let expected = (width as usize).div_ceil(32);
    let mut out = SmallVec::with_capacity(expected);
    for i in 0..expected {
        out.push(words.get(i).copied().unwrap_or(0));
    }
    if expected > 0 {
        let rem = width % 32;
        if rem != 0 {
            let mask = (1u32 << rem) - 1;
            out[expected - 1] &= mask;
        }
    }
    out
}

/// Determine `Sort::of_comptime_domain(ty)` for `ComptimeCall`:
/// if `ty` is `TermId::TYPE`, the result sort is `Sort::Type`;
/// if `ty` is `Lift(_)` it is `Sort::Runtime`; otherwise `Sort::ComptimeValue`.
#[inline]
pub(crate) fn sort_of_comptime_domain(ty: TermId, ty_tag: RawTag) -> Sort {
    if ty == TermId::TYPE {
        Sort::Type
    } else if ty_tag == RawTag::LIFT {
        Sort::Runtime
    } else {
        Sort::ComptimeValue
    }
}
