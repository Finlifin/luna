//! Target operation identity, independent of names and host representation.
use crate::{DeclarationId, Primitive, Term, program::Package};
use std::{collections::BTreeMap, fmt};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Tag {
    pub family: DeclarationId,
    pub variant: usize,
}

impl fmt::Display for Tag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(intrinsic-tag (family {}) (variant {}))",
            self.family, self.variant
        )
    }
}

/// Validate identity without inferring any target behavior from the tag.
pub fn validate_tag(package: &crate::program::Package, tag: Tag) -> Result<(), &'static str> {
    let mut families = package.enums.iter().filter(|e| e.declaration == tag.family);
    let family = families.next().ok_or("unknown intrinsic tag family")?;
    if families.next().is_some() {
        return Err("ambiguous intrinsic tag family");
    }
    validate_family(family, tag)
}

pub fn validate_family(family: &crate::program::Enum, tag: Tag) -> Result<(), &'static str> {
    if family.declaration != tag.family {
        return Err("intrinsic tag family identity mismatch");
    }
    if !family.is_intrinsic {
        return Err("intrinsic tag requires an intrinsic_enum declaration");
    }
    if !family.type_parameters.is_empty()
        || !family.parameter_types.is_empty()
        || !family.requirements.is_empty()
        || !family.capabilities.is_empty()
    {
        return Err("intrinsic tag family instances are not implemented");
    }
    let variant = family
        .variants
        .get(tag.variant)
        .ok_or("unknown intrinsic tag variant")?;
    if variant.shape != crate::program::VariantShape::Unit || !variant.fields.is_empty() {
        return Err("intrinsic tag requires a payload-free unit variant");
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Operation {
    FusedMultiplyAdd,
    SquareRoot,
    CopySign,
    Floor,
    Ceiling,
    Truncate,
    RoundEven,
    RoundAway,
    AbsoluteValue,
    Sine,
    Cosine,
    Exponential,
    Exponential2,
    NaturalLog,
    Log2,
    Log10,
    Power,
    IntegerPower,
    ScaleByPowerOfTwo,
    Minimum,
    Maximum,
    MinimumNumber,
    MaximumNumber,
    ByteSwap,
    BitReverse,
    BitAnd,
    BitOr,
    BitXor,
    PopulationCount,
    LeadingZeros,
    TrailingZeros,
    FunnelShiftLeft,
    FunnelShiftRight,
    IsNan,
    IsInfinite,
    IsFinite,
    IsNormal,
    IsSubnormal,
    SignBit,
    SaturatingAdd,
    SaturatingSubtract,
    IntegerMinimum,
    IntegerMaximum,
    WrappingAbsoluteValue,
    LinuxWrite,
    LinuxWriteByte,
    LinuxReadByte,
    LinuxOpen,
    LinuxClose,
    LinuxUnlink,
    LinuxGetPid,
    LinuxAlloc,
    LinuxDealloc,
    LinuxWriteRaw,
    LinuxReadRaw,
    MemRawRead,
    MemRawWrite,
    MemRawPtr,
    MemCopy,
    MemCopyNonOverlapping,
    MemSetBytes,
    MemCompareBytes,
    MemBorrowStr,
    MemPtrAddr,
    MemUninit,
    MemZeroed,
    MemManuallyDropWrap,
    MemManuallyDropUnwrap,
    AtomicLoad,
    AtomicStore,
    AtomicSwap,
    AtomicCompareExchange,
    AtomicCompareExchangeWeak,
    AtomicFetchAdd,
    AtomicFetchSub,
    AtomicFetchAnd,
    AtomicFetchOr,
    AtomicFetchXor,
    AtomicFetchMax,
    AtomicFetchMin,
    AtomicFence,
    AtomicCompilerFence,
    RuntimePanic,
    RuntimeAbort,
    ContinuationResumeRaw,
    ContinuationAbortRaw,
    ContinuationCrossesCFrame,
    ContinuationOriginThreadId,
    Tan,
    Asin,
    Acos,
    Atan,
    Atan2,
    Sinh,
    Cosh,
    Tanh,
    Asinh,
    Acosh,
    Atanh,
    Cbrt,
    Hypot,
    Expm1,
    Log1p,
    Fdim,
    NextAfter,
    Erf,
    Erfc,
    Tgamma,
    Lgamma,
    LgammaSign,
    RemQuoRem,
    RemQuoQuo,
    WrappingAdd,
    WrappingSub,
    WrappingMul,
    AddOverflow,
    SubOverflow,
    MulOverflow,
    WrappingShl,
    WrappingShr,
    MulHigh,
    MemVolatileRead,
    MemVolatileWrite,
    MemReadUnaligned,
    MemWriteUnaligned,
    MemPtrRead,
    MemPtrWrite,
}

impl Operation {
    /// Stable target-operation names used by host configuration, not source tag identities.
    pub const ALL: &'static [Self] = &[
        Self::FusedMultiplyAdd,
        Self::SquareRoot,
        Self::CopySign,
        Self::Floor,
        Self::Ceiling,
        Self::Truncate,
        Self::RoundEven,
        Self::RoundAway,
        Self::AbsoluteValue,
        Self::Sine,
        Self::Cosine,
        Self::Exponential,
        Self::Exponential2,
        Self::NaturalLog,
        Self::Log2,
        Self::Log10,
        Self::Power,
        Self::IntegerPower,
        Self::ScaleByPowerOfTwo,
        Self::Minimum,
        Self::Maximum,
        Self::MinimumNumber,
        Self::MaximumNumber,
        Self::ByteSwap,
        Self::BitReverse,
        Self::BitAnd,
        Self::BitOr,
        Self::BitXor,
        Self::PopulationCount,
        Self::LeadingZeros,
        Self::TrailingZeros,
        Self::FunnelShiftLeft,
        Self::FunnelShiftRight,
        Self::IsNan,
        Self::IsInfinite,
        Self::IsFinite,
        Self::IsNormal,
        Self::IsSubnormal,
        Self::SignBit,
        Self::SaturatingAdd,
        Self::SaturatingSubtract,
        Self::IntegerMinimum,
        Self::IntegerMaximum,
        Self::WrappingAbsoluteValue,
        Self::LinuxWrite,
        Self::LinuxWriteByte,
        Self::LinuxReadByte,
        Self::LinuxOpen,
        Self::LinuxClose,
        Self::LinuxUnlink,
        Self::LinuxGetPid,
        Self::LinuxAlloc,
        Self::LinuxDealloc,
        Self::LinuxWriteRaw,
        Self::LinuxReadRaw,
        Self::MemRawRead,
        Self::MemRawWrite,
        Self::MemRawPtr,
        Self::MemCopy,
        Self::MemCopyNonOverlapping,
        Self::MemSetBytes,
        Self::MemCompareBytes,
        Self::MemBorrowStr,
        Self::MemPtrAddr,
        Self::MemUninit,
        Self::MemZeroed,
        Self::MemManuallyDropWrap,
        Self::MemManuallyDropUnwrap,
        Self::AtomicLoad,
        Self::AtomicStore,
        Self::AtomicSwap,
        Self::AtomicCompareExchange,
        Self::AtomicCompareExchangeWeak,
        Self::AtomicFetchAdd,
        Self::AtomicFetchSub,
        Self::AtomicFetchAnd,
        Self::AtomicFetchOr,
        Self::AtomicFetchXor,
        Self::AtomicFetchMax,
        Self::AtomicFetchMin,
        Self::AtomicFence,
        Self::AtomicCompilerFence,
        Self::RuntimePanic,
        Self::RuntimeAbort,
        Self::ContinuationResumeRaw,
        Self::ContinuationAbortRaw,
        Self::ContinuationCrossesCFrame,
        Self::ContinuationOriginThreadId,
        Self::Tan,
        Self::Asin,
        Self::Acos,
        Self::Atan,
        Self::Atan2,
        Self::Sinh,
        Self::Cosh,
        Self::Tanh,
        Self::Asinh,
        Self::Acosh,
        Self::Atanh,
        Self::Cbrt,
        Self::Hypot,
        Self::Expm1,
        Self::Log1p,
        Self::Fdim,
        Self::NextAfter,
        Self::Erf,
        Self::Erfc,
        Self::Tgamma,
        Self::Lgamma,
        Self::LgammaSign,
        Self::RemQuoRem,
        Self::RemQuoQuo,
        Self::WrappingAdd,
        Self::WrappingSub,
        Self::WrappingMul,
        Self::AddOverflow,
        Self::SubOverflow,
        Self::MulOverflow,
        Self::WrappingShl,
        Self::WrappingShr,
        Self::MulHigh,
        Self::MemVolatileRead,
        Self::MemVolatileWrite,
        Self::MemReadUnaligned,
        Self::MemWriteUnaligned,
        Self::MemPtrRead,
        Self::MemPtrWrite,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::FusedMultiplyAdd => "fma",
            Self::SquareRoot => "sqrt",
            Self::CopySign => "copysign",
            Self::Floor => "floor",
            Self::Ceiling => "ceil",
            Self::Truncate => "trunc",
            Self::RoundEven => "roundeven",
            Self::RoundAway => "round",
            Self::AbsoluteValue => "fabs",
            Self::Sine => "sin",
            Self::Cosine => "cos",
            Self::Exponential => "exp",
            Self::Exponential2 => "exp2",
            Self::NaturalLog => "log",
            Self::Log2 => "log2",
            Self::Log10 => "log10",
            Self::Power => "pow",
            Self::IntegerPower => "powi",
            Self::ScaleByPowerOfTwo => "ldexp",
            Self::Minimum => "minimum",
            Self::Maximum => "maximum",
            Self::MinimumNumber => "minimumnum",
            Self::MaximumNumber => "maximumnum",
            Self::ByteSwap => "bswap",
            Self::BitReverse => "bitreverse",
            Self::BitAnd => "bit_and",
            Self::BitOr => "bit_or",
            Self::BitXor => "bit_xor",
            Self::PopulationCount => "ctpop",
            Self::LeadingZeros => "ctlz",
            Self::TrailingZeros => "cttz",
            Self::FunnelShiftLeft => "fshl",
            Self::FunnelShiftRight => "fshr",
            Self::IsNan => "isnan",
            Self::IsInfinite => "isinf",
            Self::IsFinite => "isfinite",
            Self::IsNormal => "isnormal",
            Self::IsSubnormal => "issubnormal",
            Self::SignBit => "signbit",
            Self::SaturatingAdd => "add_sat",
            Self::SaturatingSubtract => "sub_sat",
            Self::IntegerMinimum => "min",
            Self::IntegerMaximum => "max",
            Self::WrappingAbsoluteValue => "abs",
            Self::LinuxWrite => "linux_write",
            Self::LinuxWriteByte => "linux_write_byte",
            Self::LinuxReadByte => "linux_read_byte",
            Self::LinuxOpen => "linux_open",
            Self::LinuxClose => "linux_close",
            Self::LinuxUnlink => "linux_unlink",
            Self::LinuxGetPid => "linux_getpid",
            Self::LinuxAlloc => "linux_alloc",
            Self::LinuxDealloc => "linux_dealloc",
            Self::LinuxWriteRaw => "linux_write_raw",
            Self::LinuxReadRaw => "linux_read_raw",
            Self::MemRawRead => "mem_raw_read",
            Self::MemRawWrite => "mem_raw_write",
            Self::MemRawPtr => "mem_raw_ptr",
            Self::MemCopy => "mem_copy",
            Self::MemCopyNonOverlapping => "mem_copy_nonoverlapping",
            Self::MemSetBytes => "mem_set_bytes",
            Self::MemCompareBytes => "mem_compare_bytes",
            Self::MemBorrowStr => "mem_borrow_str",
            Self::MemPtrAddr => "mem_ptr_addr",
            Self::MemUninit => "mem_uninit",
            Self::MemZeroed => "mem_zeroed",
            Self::MemManuallyDropWrap => "mem_manually_drop_wrap",
            Self::MemManuallyDropUnwrap => "mem_manually_drop_unwrap",
            Self::AtomicLoad => "atomic_load",
            Self::AtomicStore => "atomic_store",
            Self::AtomicSwap => "atomic_swap",
            Self::AtomicCompareExchange => "atomic_cmpxchg",
            Self::AtomicCompareExchangeWeak => "atomic_cmpxchg_weak",
            Self::AtomicFetchAdd => "atomic_fetch_add",
            Self::AtomicFetchSub => "atomic_fetch_sub",
            Self::AtomicFetchAnd => "atomic_fetch_and",
            Self::AtomicFetchOr => "atomic_fetch_or",
            Self::AtomicFetchXor => "atomic_fetch_xor",
            Self::AtomicFetchMax => "atomic_fetch_max",
            Self::AtomicFetchMin => "atomic_fetch_min",
            Self::AtomicFence => "atomic_fence",
            Self::AtomicCompilerFence => "atomic_compiler_fence",
            Self::RuntimePanic => "runtime_panic",
            Self::RuntimeAbort => "runtime_abort",
            Self::ContinuationResumeRaw => "continuation_resume_raw",
            Self::ContinuationAbortRaw => "continuation_abort_raw",
            Self::ContinuationCrossesCFrame => "continuation_crosses_c_frame",
            Self::ContinuationOriginThreadId => "continuation_origin_thread_id",
            Self::Tan => "tan",
            Self::Asin => "asin",
            Self::Acos => "acos",
            Self::Atan => "atan",
            Self::Atan2 => "atan2",
            Self::Sinh => "sinh",
            Self::Cosh => "cosh",
            Self::Tanh => "tanh",
            Self::Asinh => "asinh",
            Self::Acosh => "acosh",
            Self::Atanh => "atanh",
            Self::Cbrt => "cbrt",
            Self::Hypot => "hypot",
            Self::Expm1 => "expm1",
            Self::Log1p => "log1p",
            Self::Fdim => "fdim",
            Self::NextAfter => "nextafter",
            Self::Erf => "erf",
            Self::Erfc => "erfc",
            Self::Tgamma => "tgamma",
            Self::Lgamma => "lgamma",
            Self::LgammaSign => "lgamma_sign",
            Self::RemQuoRem => "remquo_rem",
            Self::RemQuoQuo => "remquo_quo",
            Self::WrappingAdd => "wrapping_add",
            Self::WrappingSub => "wrapping_sub",
            Self::WrappingMul => "wrapping_mul",
            Self::AddOverflow => "add_overflow",
            Self::SubOverflow => "sub_overflow",
            Self::MulOverflow => "mul_overflow",
            Self::WrappingShl => "wrapping_shl",
            Self::WrappingShr => "wrapping_shr",
            Self::MulHigh => "mul_high",
            Self::MemVolatileRead => "mem_volatile_read",
            Self::MemVolatileWrite => "mem_volatile_write",
            Self::MemReadUnaligned => "mem_read_unaligned",
            Self::MemWriteUnaligned => "mem_write_unaligned",
            Self::MemPtrRead => "mem_ptr_read",
            Self::MemPtrWrite => "mem_ptr_write",
        }
    }

    /// Platform operations observe or change external process state. They
    /// neither retain input text nor expose pointers or allocation ownership.
    pub fn is_platform(self) -> bool {
        matches!(
            self,
            Self::LinuxWrite
                | Self::LinuxWriteByte
                | Self::LinuxReadByte
                | Self::LinuxOpen
                | Self::LinuxClose
                | Self::LinuxUnlink
                | Self::LinuxGetPid
                | Self::LinuxAlloc
                | Self::LinuxDealloc
                | Self::LinuxWriteRaw
                | Self::LinuxReadRaw
        )
    }

    /// Raw host memory primitives execute in runtime `unsafe` blocks only.
    pub fn is_memory(self) -> bool {
        matches!(
            self,
            Self::MemRawRead
                | Self::MemRawWrite
                | Self::MemPtrRead
                | Self::MemPtrWrite
                | Self::MemVolatileRead
                | Self::MemVolatileWrite
                | Self::MemReadUnaligned
                | Self::MemWriteUnaligned
                | Self::MemRawPtr
                | Self::MemCopy
                | Self::MemCopyNonOverlapping
                | Self::MemSetBytes
                | Self::MemCompareBytes
                | Self::MemBorrowStr
                | Self::MemPtrAddr
                | Self::MemUninit
                | Self::MemZeroed
                | Self::MemManuallyDropWrap
                | Self::MemManuallyDropUnwrap
        )
    }

    /// Atomic memory operations and fences execute in runtime code only.
    pub fn is_atomic(self) -> bool {
        matches!(
            self,
            Self::AtomicLoad
                | Self::AtomicStore
                | Self::AtomicSwap
                | Self::AtomicCompareExchange
                | Self::AtomicCompareExchangeWeak
                | Self::AtomicFetchAdd
                | Self::AtomicFetchSub
                | Self::AtomicFetchAnd
                | Self::AtomicFetchOr
                | Self::AtomicFetchXor
                | Self::AtomicFetchMax
                | Self::AtomicFetchMin
                | Self::AtomicFence
                | Self::AtomicCompilerFence
        )
    }

    pub fn is_polymorphic_atomic(self) -> bool {
        self.is_atomic() && !matches!(self, Self::AtomicFence | Self::AtomicCompilerFence)
    }

    /// Runtime panic unwind and process abort operations are runtime-only.
    pub fn is_control_runtime(self) -> bool {
        matches!(self, Self::RuntimePanic | Self::RuntimeAbort)
    }

    /// Pooled-stack delimited continuation runtime operations are runtime-only.
    pub fn is_continuation(self) -> bool {
        matches!(
            self,
            Self::ContinuationResumeRaw
                | Self::ContinuationAbortRaw
                | Self::ContinuationCrossesCFrame
                | Self::ContinuationOriginThreadId
        )
    }

    /// Raw typed reads, writes, and polymorphic atomics accept a `Type` payload instead of a fixed scalar set.
    pub fn is_polymorphic_memory(self) -> bool {
        matches!(
            self,
            Self::MemRawRead
                | Self::MemRawWrite
                | Self::MemPtrRead
                | Self::MemPtrWrite
                | Self::MemVolatileRead
                | Self::MemVolatileWrite
                | Self::MemReadUnaligned
                | Self::MemWriteUnaligned
                | Self::MemRawPtr
                | Self::MemBorrowStr
                | Self::MemPtrAddr
                | Self::MemUninit
                | Self::MemZeroed
                | Self::MemManuallyDropWrap
                | Self::MemManuallyDropUnwrap
        ) || self.is_polymorphic_atomic()
    }

    pub fn supports_payload(self, scalar: &Term) -> bool {
        use Primitive::*;
        if !self.is_polymorphic_atomic() {
            return true;
        }
        match self {
            Self::AtomicFetchAdd
            | Self::AtomicFetchSub
            | Self::AtomicFetchAnd
            | Self::AtomicFetchOr
            | Self::AtomicFetchXor
            | Self::AtomicFetchMax
            | Self::AtomicFetchMin => matches!(
                scalar,
                Term::Primitive(U8 | U16 | U32 | U64 | I8 | I16 | I32 | I64 | Usize | Isize)
            ),
            Self::AtomicLoad
            | Self::AtomicStore
            | Self::AtomicSwap
            | Self::AtomicCompareExchange
            | Self::AtomicCompareExchangeWeak => matches!(
                scalar,
                Term::Pointer(_)
                    | Term::Primitive(
                        Bool | U8 | U16 | U32 | U64 | I8 | I16 | I32 | I64 | Usize | Isize
                    )
            ),
            _ => false,
        }
    }

    /// Runtime-only host operations cannot execute at comptime or satisfy pure observations.
    pub fn is_runtime_only(self) -> bool {
        self.is_platform()
            || self.is_memory()
            || self.is_atomic()
            || self.is_control_runtime()
            || self.is_continuation()
    }

    /// Numeric operations exported by the scalar math libraries. Platform and
    /// raw memory operations have their own declaration families and runtime-only ABI.
    pub fn scalar_math() -> impl Iterator<Item = &'static Self> {
        Self::ALL
            .iter()
            .filter(|operation| !operation.is_runtime_only())
    }

    pub fn is_pure(self) -> bool {
        !self.is_runtime_only()
    }

    pub fn is_float_predicate(self) -> bool {
        matches!(
            self,
            Self::IsNan
                | Self::IsInfinite
                | Self::IsFinite
                | Self::IsNormal
                | Self::IsSubnormal
                | Self::SignBit
        )
    }

    pub fn returns_bool(self) -> bool {
        self.is_float_predicate()
            || matches!(
                self,
                Self::AddOverflow | Self::SubOverflow | Self::MulOverflow
            )
    }

    pub fn returns_i32(self) -> bool {
        matches!(self, Self::LgammaSign | Self::RemQuoQuo)
    }

    pub fn has_integer_exponent(self) -> bool {
        matches!(self, Self::IntegerPower | Self::ScaleByPowerOfTwo)
    }

    pub fn has_u32_shift(self) -> bool {
        matches!(self, Self::WrappingShl | Self::WrappingShr)
    }

    pub fn payload_or_scalar<'a>(self, inputs: &'a [Term], output: &'a Term) -> &'a Term {
        if self.returns_bool() || self.returns_i32() {
            inputs.first().unwrap_or(output)
        } else if self.is_polymorphic_atomic()
            || matches!(
                self,
                Self::MemBorrowStr
                    | Self::MemPtrAddr
                    | Self::MemPtrRead
                    | Self::MemPtrWrite
                    | Self::MemManuallyDropUnwrap
            )
        {
            match inputs.first() {
                Some(Term::Pointer(inner)) => inner.as_ref(),
                Some(inner) if self == Self::MemManuallyDropUnwrap => inner,
                _ => output,
            }
        } else if matches!(self, Self::MemRawPtr) {
            match output {
                Term::Pointer(inner) => inner.as_ref(),
                _ => output,
            }
        } else if matches!(
            self,
            Self::MemRawWrite | Self::MemVolatileWrite | Self::MemWriteUnaligned
        ) {
            inputs.get(1).unwrap_or(output)
        } else {
            output
        }
    }

    /// Concrete operand roles are independent of the result's scalar family.
    /// Integer-exponent operations retain their floating base/result type.
    pub fn operand_type(self, scalar: &Term, index: usize) -> Term {
        if self.is_platform() {
            use Primitive::*;
            Term::Primitive(match (self, index) {
                (Self::LinuxWrite, 0)
                | (Self::LinuxWriteByte, 0)
                | (Self::LinuxReadByte, 0)
                | (Self::LinuxClose, 0)
                | (Self::LinuxOpen, 1)
                | (Self::LinuxWriteRaw, 0)
                | (Self::LinuxReadRaw, 0) => I32,
                (Self::LinuxWrite, 1) | (Self::LinuxOpen, 0) | (Self::LinuxUnlink, 0) => Str,
                (Self::LinuxWrite, 2)
                | (Self::LinuxAlloc, 0)
                | (Self::LinuxAlloc, 1)
                | (Self::LinuxDealloc, 1)
                | (Self::LinuxDealloc, 2)
                | (Self::LinuxWriteRaw, 2)
                | (Self::LinuxReadRaw, 2) => U64,
                (Self::LinuxDealloc, 0) | (Self::LinuxWriteRaw, 1) | (Self::LinuxReadRaw, 1) => {
                    Usize
                }
                (Self::LinuxWriteByte, 1) => U8,
                (Self::LinuxOpen, 2) => U32,
                _ => unreachable!("platform operand index validated by arity"),
            })
        } else if self.is_memory() {
            use Primitive::*;
            match (self, index) {
                (
                    Self::MemRawWrite
                    | Self::MemPtrWrite
                    | Self::MemVolatileWrite
                    | Self::MemWriteUnaligned,
                    1,
                ) => scalar.clone(),
                (Self::MemManuallyDropWrap, 0) => match scalar {
                    Term::NormalForm { arguments, .. } => {
                        arguments.first().cloned().unwrap_or_else(|| scalar.clone())
                    }
                    _ => scalar.clone(),
                },
                (Self::MemManuallyDropUnwrap, 0) => scalar.clone(),
                (
                    Self::MemBorrowStr | Self::MemPtrAddr | Self::MemPtrRead | Self::MemPtrWrite,
                    0,
                ) => Term::Pointer(Box::new(scalar.clone())),
                (Self::MemRawRead, 0)
                | (Self::MemRawWrite, 0)
                | (Self::MemVolatileRead, 0)
                | (Self::MemVolatileWrite, 0)
                | (Self::MemReadUnaligned, 0)
                | (Self::MemWriteUnaligned, 0)
                | (Self::MemRawPtr, 0)
                | (Self::MemCopy, 0 | 1 | 2)
                | (Self::MemCopyNonOverlapping, 0 | 1 | 2)
                | (Self::MemSetBytes, 0 | 2)
                | (Self::MemCompareBytes, 0 | 1 | 2)
                | (Self::MemBorrowStr, 1 | 2) => Term::Primitive(Usize),
                (Self::MemSetBytes, 1) => Term::Primitive(U8),
                _ => unreachable!("memory operand index validated by arity"),
            }
        } else if self.is_atomic() {
            use Primitive::*;
            match (self, index) {
                (Self::AtomicFence | Self::AtomicCompilerFence, 0) => Term::Primitive(U8),
                (Self::AtomicLoad, 0) => Term::Pointer(Box::new(scalar.clone())),
                (Self::AtomicLoad, 1) => Term::Primitive(U8),
                (
                    Self::AtomicStore
                    | Self::AtomicSwap
                    | Self::AtomicFetchAdd
                    | Self::AtomicFetchSub
                    | Self::AtomicFetchAnd
                    | Self::AtomicFetchOr
                    | Self::AtomicFetchXor
                    | Self::AtomicFetchMax
                    | Self::AtomicFetchMin,
                    0,
                ) => Term::Pointer(Box::new(scalar.clone())),
                (
                    Self::AtomicStore
                    | Self::AtomicSwap
                    | Self::AtomicFetchAdd
                    | Self::AtomicFetchSub
                    | Self::AtomicFetchAnd
                    | Self::AtomicFetchOr
                    | Self::AtomicFetchXor
                    | Self::AtomicFetchMax
                    | Self::AtomicFetchMin,
                    1,
                ) => scalar.clone(),
                (
                    Self::AtomicStore
                    | Self::AtomicSwap
                    | Self::AtomicFetchAdd
                    | Self::AtomicFetchSub
                    | Self::AtomicFetchAnd
                    | Self::AtomicFetchOr
                    | Self::AtomicFetchXor
                    | Self::AtomicFetchMax
                    | Self::AtomicFetchMin,
                    2,
                ) => Term::Primitive(U8),
                (Self::AtomicCompareExchange | Self::AtomicCompareExchangeWeak, 0 | 1) => {
                    Term::Pointer(Box::new(scalar.clone()))
                }
                (Self::AtomicCompareExchange | Self::AtomicCompareExchangeWeak, 2) => {
                    scalar.clone()
                }
                (Self::AtomicCompareExchange | Self::AtomicCompareExchangeWeak, 3 | 4) => {
                    Term::Primitive(U8)
                }
                _ => unreachable!("atomic operand index validated by arity"),
            }
        } else if self.is_control_runtime() {
            match (self, index) {
                (Self::RuntimePanic, 0) => Term::Primitive(Primitive::Str),
                _ => unreachable!("runtime control operand index validated by arity"),
            }
        } else if self.is_continuation() {
            use Primitive::*;
            match (self, index) {
                (Self::ContinuationResumeRaw, 0) | (Self::ContinuationAbortRaw, 0) => {
                    Term::Primitive(Continuation)
                }
                (Self::ContinuationResumeRaw, 1 | 2) => Term::Primitive(Usize),
                (Self::ContinuationCrossesCFrame | Self::ContinuationOriginThreadId, 0) => {
                    Term::Pointer(Box::new(Term::Primitive(Continuation)))
                }
                _ => unreachable!("continuation operand index validated by arity"),
            }
        } else if self.has_integer_exponent() && index == 1 {
            Term::Primitive(Primitive::I32)
        } else if self.has_u32_shift() && index == 1 {
            Term::Primitive(Primitive::U32)
        } else {
            scalar.clone()
        }
    }

    pub fn result_type(self, scalar: &Term) -> Term {
        match self {
            Self::LinuxAlloc => Term::Primitive(Primitive::Usize),
            Self::LinuxDealloc
            | Self::MemRawWrite
            | Self::MemPtrWrite
            | Self::MemVolatileWrite
            | Self::MemWriteUnaligned
            | Self::MemCopy
            | Self::MemCopyNonOverlapping
            | Self::MemSetBytes => Term::Primitive(Primitive::Void),
            Self::MemRawRead
            | Self::MemPtrRead
            | Self::MemVolatileRead
            | Self::MemReadUnaligned
            | Self::MemUninit
            | Self::MemZeroed
            | Self::MemManuallyDropWrap => scalar.clone(),
            Self::MemManuallyDropUnwrap => match scalar {
                Term::NormalForm { arguments, .. } => {
                    arguments.first().cloned().unwrap_or_else(|| scalar.clone())
                }
                _ => scalar.clone(),
            },
            Self::MemRawPtr => Term::Pointer(Box::new(scalar.clone())),
            Self::MemCompareBytes => Term::Primitive(Primitive::I32),
            Self::MemBorrowStr => Term::Primitive(Primitive::Str),
            Self::MemPtrAddr => Term::Primitive(Primitive::Usize),
            Self::AtomicStore | Self::AtomicFence | Self::AtomicCompilerFence => {
                Term::Primitive(Primitive::Void)
            }
            Self::AtomicCompareExchange | Self::AtomicCompareExchangeWeak => {
                Term::Primitive(Primitive::Bool)
            }
            Self::AtomicLoad
            | Self::AtomicSwap
            | Self::AtomicFetchAdd
            | Self::AtomicFetchSub
            | Self::AtomicFetchAnd
            | Self::AtomicFetchOr
            | Self::AtomicFetchXor
            | Self::AtomicFetchMax
            | Self::AtomicFetchMin => scalar.clone(),
            Self::RuntimePanic | Self::RuntimeAbort => Term::Primitive(Primitive::Never),
            Self::ContinuationResumeRaw => Term::Primitive(Primitive::Usize),
            Self::ContinuationAbortRaw => Term::Primitive(Primitive::Void),
            Self::ContinuationCrossesCFrame => Term::Primitive(Primitive::Bool),
            Self::ContinuationOriginThreadId => Term::Primitive(Primitive::U64),
            _ if self.is_platform() => Term::Primitive(Primitive::I64),
            _ if self.returns_bool() => Term::Primitive(Primitive::Bool),
            _ if self.returns_i32() => Term::Primitive(Primitive::I32),
            _ => scalar.clone(),
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|op| op.name() == name)
    }

    /// Source type domain, checked before generic target admission.
    pub fn scalar_types(self) -> &'static [Primitive] {
        use Primitive::*;
        match self {
            Self::LinuxWrite
            | Self::LinuxWriteByte
            | Self::LinuxReadByte
            | Self::LinuxOpen
            | Self::LinuxClose
            | Self::LinuxUnlink
            | Self::LinuxGetPid
            | Self::LinuxWriteRaw
            | Self::LinuxReadRaw => &[I64],
            Self::LinuxAlloc
            | Self::MemRawRead
            | Self::MemPtrRead
            | Self::MemVolatileRead
            | Self::MemReadUnaligned
            | Self::MemRawPtr
            | Self::MemPtrAddr
            | Self::MemUninit
            | Self::MemZeroed
            | Self::MemManuallyDropWrap
            | Self::MemManuallyDropUnwrap
            | Self::ContinuationResumeRaw => &[Usize],
            Self::MemCompareBytes => &[I32],
            Self::MemBorrowStr => &[Str],
            Self::LinuxDealloc
            | Self::MemRawWrite
            | Self::MemPtrWrite
            | Self::MemVolatileWrite
            | Self::MemWriteUnaligned
            | Self::MemCopy
            | Self::MemCopyNonOverlapping
            | Self::MemSetBytes
            | Self::AtomicFence
            | Self::AtomicCompilerFence
            | Self::ContinuationAbortRaw => &[Void],
            Self::ContinuationCrossesCFrame => &[Bool],
            Self::ContinuationOriginThreadId => &[U64],
            Self::RuntimePanic | Self::RuntimeAbort => &[Never],
            Self::AtomicFetchAdd
            | Self::AtomicFetchSub
            | Self::AtomicFetchAnd
            | Self::AtomicFetchOr
            | Self::AtomicFetchXor
            | Self::AtomicFetchMax
            | Self::AtomicFetchMin => &[U8, U16, U32, U64, I8, I16, I32, I64, Usize, Isize],
            Self::AtomicLoad
            | Self::AtomicStore
            | Self::AtomicSwap
            | Self::AtomicCompareExchange
            | Self::AtomicCompareExchangeWeak => {
                &[Bool, U8, U16, U32, U64, I8, I16, I32, I64, Usize, Isize]
            }
            Self::WrappingAbsoluteValue => &[I8, I16, I32, I64, I128, Isize],
            Self::BitAnd | Self::BitOr | Self::BitXor => &[
                U8, U16, U32, U64, U128, I8, I16, I32, I64, I128, Usize, Isize,
            ],
            Self::SaturatingAdd
            | Self::SaturatingSubtract
            | Self::IntegerMinimum
            | Self::IntegerMaximum
            | Self::WrappingAdd
            | Self::WrappingSub
            | Self::WrappingMul
            | Self::AddOverflow
            | Self::SubOverflow
            | Self::MulOverflow
            | Self::WrappingShl
            | Self::WrappingShr
            | Self::MulHigh => &[
                U8, U16, U32, U64, U128, I8, I16, I32, I64, I128, Usize, Isize,
            ],
            Self::ByteSwap => &[U16, U32, U64, U128, Usize],
            Self::BitReverse
            | Self::PopulationCount
            | Self::LeadingZeros
            | Self::TrailingZeros
            | Self::FunnelShiftLeft
            | Self::FunnelShiftRight => &[U8, U16, U32, U64, U128, Usize],
            Self::Sine
            | Self::Cosine
            | Self::Exponential
            | Self::Exponential2
            | Self::NaturalLog
            | Self::Log2
            | Self::Log10
            | Self::Power
            | Self::IntegerPower
            | Self::Tan
            | Self::Asin
            | Self::Acos
            | Self::Atan
            | Self::Atan2
            | Self::Sinh
            | Self::Cosh
            | Self::Tanh
            | Self::Asinh
            | Self::Acosh
            | Self::Atanh
            | Self::Cbrt
            | Self::Hypot
            | Self::Expm1
            | Self::Log1p
            | Self::Fdim
            | Self::NextAfter
            | Self::Erf
            | Self::Erfc
            | Self::Tgamma
            | Self::Lgamma
            | Self::LgammaSign
            | Self::RemQuoRem
            | Self::RemQuoQuo
            | Self::FusedMultiplyAdd
            | Self::SquareRoot
            | Self::ScaleByPowerOfTwo
            | Self::Floor
            | Self::Ceiling
            | Self::Truncate
            | Self::RoundEven
            | Self::RoundAway
            | Self::CopySign
            | Self::AbsoluteValue
            | Self::Minimum
            | Self::Maximum
            | Self::MinimumNumber
            | Self::MaximumNumber
            | Self::IsNan
            | Self::IsInfinite
            | Self::IsNormal
            | Self::IsSubnormal
            | Self::SignBit
            | Self::IsFinite => &[F16, Bf16, F32, F64],
        }
    }

    pub fn operand_count(self) -> usize {
        match self {
            Self::AtomicCompareExchange | Self::AtomicCompareExchangeWeak => 5,
            Self::LinuxWrite
            | Self::LinuxOpen
            | Self::LinuxDealloc
            | Self::LinuxWriteRaw
            | Self::LinuxReadRaw
            | Self::MemCopy
            | Self::MemCopyNonOverlapping
            | Self::MemSetBytes
            | Self::MemCompareBytes
            | Self::MemBorrowStr
            | Self::AtomicStore
            | Self::AtomicSwap
            | Self::AtomicFetchAdd
            | Self::AtomicFetchSub
            | Self::AtomicFetchAnd
            | Self::AtomicFetchOr
            | Self::AtomicFetchXor
            | Self::AtomicFetchMax
            | Self::AtomicFetchMin
            | Self::ContinuationResumeRaw => 3,
            Self::LinuxWriteByte
            | Self::LinuxAlloc
            | Self::MemRawWrite
            | Self::MemPtrWrite
            | Self::MemVolatileWrite
            | Self::MemWriteUnaligned
            | Self::AtomicLoad => 2,
            Self::LinuxReadByte
            | Self::LinuxClose
            | Self::LinuxUnlink
            | Self::MemRawRead
            | Self::MemPtrRead
            | Self::MemVolatileRead
            | Self::MemReadUnaligned
            | Self::MemRawPtr
            | Self::MemPtrAddr
            | Self::MemManuallyDropWrap
            | Self::MemManuallyDropUnwrap
            | Self::AtomicFence
            | Self::AtomicCompilerFence
            | Self::RuntimePanic
            | Self::ContinuationAbortRaw
            | Self::ContinuationCrossesCFrame
            | Self::ContinuationOriginThreadId => 1,
            Self::LinuxGetPid | Self::MemUninit | Self::MemZeroed | Self::RuntimeAbort => 0,
            Self::FusedMultiplyAdd | Self::FunnelShiftLeft | Self::FunnelShiftRight => 3,
            Self::SquareRoot
            | Self::WrappingAbsoluteValue
            | Self::Floor
            | Self::Ceiling
            | Self::Truncate
            | Self::RoundEven
            | Self::RoundAway
            | Self::AbsoluteValue
            | Self::Sine
            | Self::Cosine
            | Self::Tan
            | Self::Asin
            | Self::Acos
            | Self::Atan
            | Self::Sinh
            | Self::Cosh
            | Self::Tanh
            | Self::Asinh
            | Self::Acosh
            | Self::Atanh
            | Self::Cbrt
            | Self::Expm1
            | Self::Log1p
            | Self::Erf
            | Self::Erfc
            | Self::Tgamma
            | Self::Lgamma
            | Self::LgammaSign
            | Self::Exponential
            | Self::Exponential2
            | Self::NaturalLog
            | Self::Log2
            | Self::Log10
            | Self::ByteSwap
            | Self::BitReverse
            | Self::PopulationCount
            | Self::LeadingZeros
            | Self::TrailingZeros
            | Self::IsNan
            | Self::IsInfinite
            | Self::IsNormal
            | Self::IsSubnormal
            | Self::SignBit
            | Self::IsFinite => 1,
            Self::BitAnd
            | Self::BitOr
            | Self::BitXor
            | Self::SaturatingAdd
            | Self::SaturatingSubtract
            | Self::IntegerMinimum
            | Self::IntegerMaximum
            | Self::WrappingAdd
            | Self::WrappingSub
            | Self::WrappingMul
            | Self::AddOverflow
            | Self::SubOverflow
            | Self::MulOverflow
            | Self::WrappingShl
            | Self::WrappingShr
            | Self::MulHigh
            | Self::CopySign
            | Self::Power
            | Self::IntegerPower
            | Self::ScaleByPowerOfTwo
            | Self::Atan2
            | Self::Hypot
            | Self::Fdim
            | Self::NextAfter
            | Self::RemQuoRem
            | Self::RemQuoQuo
            | Self::Minimum
            | Self::Maximum
            | Self::MinimumNumber
            | Self::MaximumNumber => 2,
        }
    }
}

/// An immutable registry constructed transactionally from checked declarations.
/// Generic tag families need an instance-aware protocol and are not admitted yet.
#[derive(Debug)]
pub struct Registry {
    bindings: BTreeMap<Tag, Operation>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    UnknownFamily(Tag),
    AmbiguousFamily(Tag),
    NotIntrinsic(Tag),
    UnsupportedFamily(Tag),
    UnknownVariant(Tag),
    PayloadTag(Tag),
    DuplicateBinding(Tag),
    UnsupportedTag(Tag),
    OperandCount {
        tag: Tag,
        actual: usize,
        expected: usize,
    },
    OutputType(Tag),
    OperandType {
        tag: Tag,
        index: usize,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownFamily(tag) => write!(f, "unknown intrinsic family: {tag}"),
            Self::AmbiguousFamily(tag) => write!(f, "duplicate intrinsic family identity: {tag}"),
            Self::NotIntrinsic(tag) => write!(f, "enum lacks intrinsic_enum marker: {tag}"),
            Self::UnsupportedFamily(tag) => write!(
                f,
                "host intrinsic binding requires an unconditional, non-generic family: {tag}"
            ),
            Self::UnknownVariant(tag) => write!(f, "unknown intrinsic variant: {tag}"),
            Self::PayloadTag(tag) => {
                write!(f, "host operation requires a payload-free unit tag: {tag}")
            }
            Self::DuplicateBinding(tag) => write!(f, "duplicate host intrinsic binding: {tag}"),
            Self::UnsupportedTag(tag) => {
                write!(f, "intrinsic tag has no host operation binding: {tag}")
            }
            Self::OperandCount {
                tag,
                actual,
                expected,
            } => write!(
                f,
                "intrinsic requires {expected} operands, found {actual}: {tag}"
            ),
            Self::OutputType(tag) => {
                write!(
                    f,
                    "intrinsic requires an explicit output and operands in its operation type domain: {tag}"
                )
            }
            Self::OperandType { tag, index } => write!(
                f,
                "intrinsic operand {index} must match the requested scalar type: {tag}"
            ),
        }
    }
}

impl std::error::Error for Error {}

impl Registry {
    pub fn for_fma_family(
        family: &crate::program::Enum,
        variant: usize,
    ) -> Result<Self, &'static str> {
        Self::for_family(family, variant, Operation::FusedMultiplyAdd)
    }

    pub fn for_family(
        family: &crate::program::Enum,
        variant: usize,
        operation: Operation,
    ) -> Result<Self, &'static str> {
        let tag = Tag {
            family: family.declaration,
            variant,
        };
        validate_family(family, tag)?;
        Ok(Self {
            bindings: BTreeMap::from([(tag, operation)]),
        })
    }

    pub fn new(package: &Package, bindings: &[(Tag, Operation)]) -> Result<Self, Error> {
        let mut result = BTreeMap::new();
        for &(tag, operation) in bindings {
            let mut families = package.enums.iter().filter(|e| e.declaration == tag.family);
            let family = families.next().ok_or(Error::UnknownFamily(tag))?;
            if families.next().is_some() {
                return Err(Error::AmbiguousFamily(tag));
            }
            if !family.is_intrinsic {
                return Err(Error::NotIntrinsic(tag));
            }
            if !family.type_parameters.is_empty()
                || !family.parameter_types.is_empty()
                || !family.requirements.is_empty()
                || !family.capabilities.is_empty()
            {
                return Err(Error::UnsupportedFamily(tag));
            }
            let variant = family
                .variants
                .get(tag.variant)
                .ok_or(Error::UnknownVariant(tag))?;
            if variant.shape != crate::program::VariantShape::Unit || !variant.fields.is_empty() {
                return Err(Error::PayloadTag(tag));
            }
            if result.insert(tag, operation).is_some() {
                return Err(Error::DuplicateBinding(tag));
            }
        }
        Ok(Self { bindings: result })
    }

    /// Pending bindings are not executable evidence. The source checker must
    /// establish the type domain, and specialization must complete admission.
    pub fn defer(&self, tag: Tag, inputs: &[Term], output: &Term) -> Result<Checked, Error> {
        let operation = *self.bindings.get(&tag).ok_or(Error::UnsupportedTag(tag))?;
        if inputs.len() != operation.operand_count() {
            return Err(Error::OperandCount {
                tag,
                actual: inputs.len(),
                expected: operation.operand_count(),
            });
        }
        let scalar = operation.payload_or_scalar(inputs, output);
        if *output != operation.result_type(scalar) {
            return Err(Error::OutputType(tag));
        }
        if operation.is_polymorphic_memory() {
            if scalar.sort() != crate::Sort::Type || concrete_payload(scalar) {
                return Err(Error::OutputType(tag));
            }
        } else if !parameter(scalar) {
            return Err(Error::OutputType(tag));
        }
        for (index, input) in inputs.iter().enumerate() {
            if *input != operation.operand_type(scalar, index) {
                return Err(Error::OperandType { tag, index });
            }
        }
        let signature = if operation.is_polymorphic_memory() {
            Signature::Payload(scalar.clone())
        } else {
            Signature::Pending(scalar.clone())
        };
        Ok(Checked {
            comptime: false,
            tag,
            operation,
            signature,
        })
    }

    /// Types must be the completed source input/output types. In particular the
    /// output is void when the source omits the immediate `.as(T)` interface.
    pub fn check(&self, tag: Tag, inputs: &[Term], output: &Term) -> Result<Checked, Error> {
        let operation = *self.bindings.get(&tag).ok_or(Error::UnsupportedTag(tag))?;
        if inputs.len() != operation.operand_count() {
            return Err(Error::OperandCount {
                tag,
                actual: inputs.len(),
                expected: operation.operand_count(),
            });
        }
        let scalar = operation.payload_or_scalar(inputs, output);
        if *output != operation.result_type(scalar) {
            return Err(Error::OutputType(tag));
        }
        if operation.is_polymorphic_memory() {
            if !concrete_payload(scalar) || !operation.supports_payload(scalar) {
                return Err(Error::OutputType(tag));
            }
            for (index, input) in inputs.iter().enumerate() {
                if *input != operation.operand_type(scalar, index) {
                    return Err(Error::OperandType { tag, index });
                }
            }
            return Ok(Checked {
                comptime: false,
                tag,
                operation,
                signature: Signature::Payload(scalar.clone()),
            });
        }
        let Term::Primitive(primitive) = scalar else {
            return Err(Error::OutputType(tag));
        };
        if !operation.scalar_types().contains(primitive) {
            return Err(Error::OutputType(tag));
        }
        for (index, input) in inputs.iter().enumerate() {
            if *input != operation.operand_type(scalar, index) {
                return Err(Error::OperandType { tag, index });
            }
        }
        Ok(Checked {
            comptime: false,
            tag,
            operation,
            signature: Signature::Concrete(*primitive),
        })
    }
}

/// A target binding, either pending specialization or checked for a concrete
/// source scalar type. Platform layout is read from the consuming package's
/// explicit target, never cached here or substituted into type identity.
/// Only `validate`/`checked` grant concrete scalar admission; `validate_template`
/// checks a template's shape. Neither grants source unsafe permission.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Checked {
    comptime: bool,
    tag: Tag,
    operation: Operation,
    signature: Signature,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Signature {
    Concrete(Primitive),
    Pending(Term),
    Payload(Term),
}

fn parameter(ty: &Term) -> bool {
    matches!(
        ty,
        Term::Rigid {
            sort: crate::Sort::Type,
            ..
        }
    )
}

pub fn concrete_payload(ty: &Term) -> bool {
    ty.sort() == crate::Sort::Type
        && ty.check_scope(&[]).is_ok()
        && !ty.structural_terms().any(|term| {
            matches!(
                term,
                Term::Rigid { .. }
                    | Term::Bound { .. }
                    | Term::Hole { .. }
                    | Term::AssociatedType { .. }
                    | Term::AssociatedTypeCall(_)
                    | Term::ComptimeCall(_)
                    | Term::DeferredErrorResult { .. }
                    | Term::FieldType { .. }
                    | Term::VariantFieldType { .. }
                    | Term::TupleAppend { .. }
                    | Term::ListConcat { .. }
            )
        })
}

impl Checked {
    pub(crate) fn codec_parts(&self) -> (bool, Tag, Operation, &Signature) {
        (self.comptime, self.tag, self.operation, &self.signature)
    }

    pub(crate) fn from_codec_parts(
        comptime: bool,
        tag: Tag,
        operation: Operation,
        signature: Signature,
    ) -> Self {
        Self {
            comptime,
            tag,
            operation,
            signature,
        }
    }

    /// Bound ownership transfer of checked evidence, including pending and payload types.
    pub fn charge_copy(
        &self,
        fuel: &mut usize,
    ) -> Result<(), crate::copy_budget::CopyBudgetExhausted> {
        *fuel = fuel
            .checked_sub(1)
            .ok_or(crate::copy_budget::CopyBudgetExhausted::Steps)?;
        if let Signature::Pending(ty) | Signature::Payload(ty) = &self.signature {
            crate::copy_budget::charge_type_substitution(ty, &[], &[], fuel)?;
        }
        Ok(())
    }

    pub fn for_comptime(mut self) -> Self {
        self.comptime = true;
        self
    }

    pub fn is_comptime(&self) -> bool {
        self.comptime
    }

    pub fn payload_term(&self) -> Option<&Term> {
        match &self.signature {
            Signature::Concrete(_) => None,
            Signature::Pending(ty) | Signature::Payload(ty) => Some(ty),
        }
    }

    /// Revalidate after every rewrite/instantiation; stored evidence is never
    /// permission to change operand types, tag identity, or the output width.
    pub fn validate(
        &self,
        tag: Tag,
        inputs: &[crate::program::Expr],
        output: &Term,
    ) -> Result<(), &'static str> {
        self.validate_types(tag, inputs.iter().map(|input| &input.ty), output)
    }

    /// Revalidate a linear instruction without retaining operand expressions.
    pub fn validate_types<'t>(
        &self,
        tag: Tag,
        inputs: impl ExactSizeIterator<Item = &'t Term>,
        output: &Term,
    ) -> Result<(), &'static str> {
        self.validate_template_types(tag, inputs, output)?;
        match &self.signature {
            Signature::Concrete(_) => Ok(()),
            Signature::Payload(ty) if concrete_payload(ty) => Ok(()),
            Signature::Pending(_) | Signature::Payload(_) => {
                Err("intrinsic binding requires concrete specialization")
            }
        }
    }

    /// Validate against specialized operand/result types by rewriting any
    /// deferred pending or payload type with `transform` first.
    pub fn validate_specialized<E>(
        &self,
        tag: Tag,
        inputs: &[Term],
        output: &Term,
        mut transform: impl FnMut(&mut Term) -> Result<(), E>,
    ) -> Result<Result<(), &'static str>, E> {
        let mut specialized = self.clone();
        specialized.rewrite_pending(true, &mut transform)?;
        Ok(specialized.validate_types(tag, inputs.iter(), output))
    }

    pub fn validate_template(
        &self,
        tag: Tag,
        inputs: &[crate::program::Expr],
        output: &Term,
    ) -> Result<(), &'static str> {
        self.validate_template_types(tag, inputs.iter().map(|input| &input.ty), output)
    }

    fn validate_template_types<'t>(
        &self,
        tag: Tag,
        inputs: impl ExactSizeIterator<Item = &'t Term>,
        output: &Term,
    ) -> Result<(), &'static str> {
        if self.comptime && self.operation.is_platform() {
            return Err("platform operations are runtime-only");
        }
        if self.comptime && self.operation.is_memory() {
            return Err("raw memory operations are runtime-only");
        }
        if self.comptime && self.operation.is_runtime_only() {
            return Err("host runtime operations are runtime-only");
        }
        if tag != self.tag {
            return Err("intrinsic binding has a different tag identity");
        }
        let expected = match &self.signature {
            Signature::Concrete(primitive)
                if !self.operation.is_polymorphic_memory()
                    && self.operation.scalar_types().contains(primitive) =>
            {
                Term::Primitive(*primitive)
            }
            Signature::Pending(ty) if !self.operation.is_polymorphic_memory() && parameter(ty) => {
                ty.clone()
            }
            Signature::Payload(ty)
                if self.operation.is_polymorphic_memory() && ty.sort() == crate::Sort::Type =>
            {
                if concrete_payload(ty) && !self.operation.supports_payload(ty) {
                    return Err("invalid intrinsic scalar specialization");
                }
                ty.clone()
            }
            _ => return Err("invalid intrinsic scalar specialization"),
        };
        if inputs.len() == self.operation.operand_count()
            && *output == self.operation.result_type(&expected)
            && inputs
                .enumerate()
                .all(|(index, input)| *input == self.operation.operand_type(&expected, index))
        {
            Ok(())
        } else {
            Err("intrinsic binding disagrees with its input/output signature")
        }
    }

    pub fn tag(&self) -> Tag {
        self.tag
    }

    pub fn operation(&self) -> Operation {
        self.operation
    }

    /// Target-independent width, if one exists. A concrete platform type still
    /// needs an explicit target to obtain its layout.
    pub fn width(&self) -> Option<u32> {
        self.width_for_target(None)
    }

    pub fn width_for_target(&self, target: Option<crate::target::TargetData>) -> Option<u32> {
        match &self.signature {
            Signature::Concrete(primitive) => match primitive {
                Primitive::U8 | Primitive::I8 => Some(8),
                Primitive::U16 | Primitive::I16 | Primitive::F16 | Primitive::Bf16 => Some(16),
                Primitive::U32 | Primitive::I32 | Primitive::F32 => Some(32),
                Primitive::U64 | Primitive::I64 | Primitive::F64 => Some(64),
                Primitive::U128 | Primitive::I128 => Some(128),
                Primitive::Usize | Primitive::Isize => target.map(|target| target.pointer_bits()),
                _ => None,
            },
            Signature::Pending(_) | Signature::Payload(_) => None,
        }
    }

    /// Check layout-specific restrictions without selecting a missing target.
    /// Pending scalar types and target-independent platform bindings remain
    /// deferred. Consumers that need a width must also require `Some`.
    pub fn validate_target_layout(
        &self,
        target: Option<crate::target::TargetData>,
    ) -> Result<Option<u32>, &'static str> {
        let width = self.width_for_target(target);
        if self.operation == Operation::ByteSwap && width.is_some_and(|bits| bits % 16 != 0) {
            return Err(
                "bswap requires a positive multiple of 16 bits in the selected target layout",
            );
        }
        Ok(width)
    }

    pub(crate) fn pending_type(&self) -> Option<&Term> {
        match &self.signature {
            Signature::Pending(ty) | Signature::Payload(ty) => Some(ty),
            Signature::Concrete(_) => None,
        }
    }

    /// Concrete evidence is immutable; only pending or payload types may be substituted.
    pub(crate) fn rewrite_pending<E>(
        &mut self,
        specialize: bool,
        transform: &mut impl FnMut(&mut Term) -> Result<(), E>,
    ) -> Result<(), E> {
        match &mut self.signature {
            Signature::Pending(ty) => {
                transform(ty)?;
                if specialize
                    && let Term::Primitive(primitive) = ty
                    && self.operation.scalar_types().contains(primitive)
                {
                    self.signature = Signature::Concrete(*primitive);
                }
            }
            Signature::Payload(ty) => {
                transform(ty)?;
            }
            Signature::Concrete(_) => {}
        }
        Ok(())
    }
}

/// Admitted operations never retain input text or expose pointer/ownership
/// effects. Platform operations still have external effects: purity and
/// observation consumers must inspect `operation().is_pure()` as well.
pub fn checked(expr: &crate::program::Expr) -> Result<&Checked, &'static str> {
    let crate::program::ExprKind::Intrinsic {
        tag,
        inputs,
        binding,
    } = &expr.kind
    else {
        return Err("expected intrinsic node");
    };
    let binding = binding
        .as_ref()
        .ok_or("intrinsic target behavior admission is not implemented")?;
    binding.validate(*tag, inputs, &expr.ty)?;
    Ok(binding)
}

impl fmt::Display for Checked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self.operation {
            Operation::FusedMultiplyAdd => "fused-multiply-add",
            Operation::SquareRoot => "square-root",
            Operation::CopySign => "copy-sign",
            operation => operation.name(),
        };
        write!(
            f,
            "({}-intrinsic {} (operation {name}) ",
            if self.comptime { "comptime" } else { "host" },
            self.tag
        )?;
        match &self.signature {
            Signature::Concrete(Primitive::F32) => write!(f, "(float-width 32))"),
            Signature::Concrete(Primitive::F64) => write!(f, "(float-width 64))"),
            Signature::Concrete(primitive) => {
                write!(f, "(scalar-type {}))", Term::Primitive(*primitive))
            }
            Signature::Pending(ty) => write!(f, "(pending-type {ty}))"),
            Signature::Payload(ty) => write!(f, "(payload-type {ty}))"),
        }
    }
}

#[cfg(test)]
mod operation_names_tests {
    use super::Operation;

    #[test]
    fn operation_names_are_unique_and_round_trip() {
        let mut names = std::collections::BTreeSet::new();
        for &operation in Operation::ALL {
            assert!(names.insert(operation.name()));
            assert_eq!(Operation::from_name(operation.name()), Some(operation));
        }
        for invalid in ["", "FMA", "fma ", "llvm.sqrt.f32", "minnum", "unknown"] {
            assert_eq!(Operation::from_name(invalid), None);
        }
        assert_eq!(Operation::RoundAway.name(), "round");
        assert_eq!(Operation::RoundEven.name(), "roundeven");
    }
}

#[cfg(test)]
mod pending_dependency_tests {
    use super::*;

    #[test]
    fn stored_pending_types_participate_in_dependency_and_copy_checks() {
        let tag = Tag {
            family: DeclarationId {
                package: 1,
                local: 9,
            },
            variant: 0,
        };
        let expression = crate::program::Expr {
            source: crate::program::SourceRange { start: 0, end: 1 },
            ty: Term::Primitive(Primitive::F32),
            kind: crate::program::ExprKind::Intrinsic {
                tag,
                inputs: vec![],
                binding: Some(Checked {
                    comptime: true,
                    tag,
                    operation: Operation::SquareRoot,
                    signature: Signature::Pending(Term::Bound {
                        depth: 0,
                        index: 0,
                        sort: crate::Sort::Type,
                    }),
                }),
            },
        };
        assert!(
            crate::copy_budget::expression_has_contextual_types(&expression, &mut 100).unwrap()
        );
        assert!(crate::copy_budget::charge_expression(&expression, &mut 2).is_err());
        crate::copy_budget::charge_expression(&expression, &mut 100).unwrap();
        let input = DeclarationId {
            package: 1,
            local: 10,
        };
        let mut expression = expression;
        let crate::program::ExprKind::Intrinsic {
            binding: Some(binding),
            ..
        } = &mut expression.kind
        else {
            panic!()
        };
        binding.signature = Signature::Pending(Term::Rigid {
            declaration: input,
            sort: crate::Sort::Type,
        });
        assert_eq!(
            crate::copy_budget::expression_declaration_inputs(&expression, &mut 100).unwrap(),
            std::collections::BTreeSet::from([input]),
        );
    }

    #[test]
    fn validate_specialized_handles_pending_scalar_and_payload_types() {
        let tag = Tag {
            family: DeclarationId {
                package: 1,
                local: 9,
            },
            variant: 0,
        };
        let input_param = DeclarationId {
            package: 1,
            local: 10,
        };
        let rigid_t = Term::Rigid {
            declaration: input_param,
            sort: crate::Sort::Type,
        };
        let f64_ty = Term::Primitive(Primitive::F64);
        let bool_ty = Term::Primitive(Primitive::Bool);
        let pending_sqrt = Checked {
            comptime: false,
            tag,
            operation: Operation::SquareRoot,
            signature: Signature::Pending(rigid_t.clone()),
        };
        assert_eq!(
            pending_sqrt
                .validate_specialized(tag, std::slice::from_ref(&f64_ty), &f64_ty, |ty| {
                    if *ty == rigid_t {
                        *ty = f64_ty.clone();
                    }
                    Ok::<(), ()>(())
                })
                .unwrap(),
            Ok(())
        );
        assert!(
            pending_sqrt
                .validate_specialized(tag, std::slice::from_ref(&bool_ty), &bool_ty, |ty| {
                    if *ty == rigid_t {
                        *ty = bool_ty.clone();
                    }
                    Ok::<(), ()>(())
                })
                .unwrap()
                .is_err()
        );

        let nominal = Term::Nominal {
            declaration: DeclarationId {
                package: 2,
                local: 3,
            },
            arguments: vec![f64_ty.clone()],
        };
        let usize_ty = Term::Primitive(Primitive::Usize);
        let payload_read = Checked {
            comptime: false,
            tag,
            operation: Operation::MemRawRead,
            signature: Signature::Payload(rigid_t.clone()),
        };
        assert_eq!(
            payload_read
                .validate_specialized(tag, std::slice::from_ref(&usize_ty), &nominal, |ty| {
                    if *ty == rigid_t {
                        *ty = nominal.clone();
                    }
                    Ok::<(), ()>(())
                })
                .unwrap(),
            Ok(())
        );
        assert!(
            payload_read
                .validate_specialized(tag, std::slice::from_ref(&usize_ty), &rigid_t, |_| {
                    Ok::<(), ()>(())
                })
                .unwrap()
                .is_err()
        );
    }

    #[test]
    fn concrete_payload_allows_runtime_dependencies_and_rejects_rigid_slots() {
        let tag = Tag {
            family: DeclarationId {
                package: 1,
                local: 9,
            },
            variant: 0,
        };
        let input_param = DeclarationId {
            package: 1,
            local: 10,
        };
        let rigid_t = Term::Rigid {
            declaration: input_param,
            sort: crate::Sort::Type,
        };
        let rigid_rt = Term::Rigid {
            declaration: DeclarationId {
                package: 1,
                local: 11,
            },
            sort: crate::Sort::Runtime,
        };
        let concrete_rt = Term::Runtime(crate::RuntimeId {
            instance: 0,
            local: 1,
        });
        let nominal_decl = DeclarationId {
            package: 2,
            local: 4,
        };
        let concrete_nominal = Term::Nominal {
            declaration: nominal_decl,
            arguments: vec![concrete_rt],
        };
        let rigid_rt_nominal = Term::Nominal {
            declaration: nominal_decl,
            arguments: vec![rigid_rt],
        };
        let rigid_ty_nominal = Term::Nominal {
            declaration: nominal_decl,
            arguments: vec![rigid_t.clone()],
        };

        assert!(concrete_payload(&concrete_nominal));
        assert!(!concrete_payload(&rigid_rt_nominal));
        assert!(!concrete_payload(&rigid_ty_nominal));

        let usize_ty = Term::Primitive(Primitive::Usize);
        let payload_read = Checked {
            comptime: false,
            tag,
            operation: Operation::MemRawRead,
            signature: Signature::Payload(rigid_t.clone()),
        };
        assert_eq!(
            payload_read
                .validate_specialized(
                    tag,
                    std::slice::from_ref(&usize_ty),
                    &concrete_nominal,
                    |ty| {
                        if *ty == rigid_t {
                            *ty = concrete_nominal.clone();
                        }
                        Ok::<(), ()>(())
                    }
                )
                .unwrap(),
            Ok(())
        );
        assert!(
            payload_read
                .validate_specialized(
                    tag,
                    std::slice::from_ref(&usize_ty),
                    &rigid_rt_nominal,
                    |ty| {
                        if *ty == rigid_t {
                            *ty = rigid_rt_nominal.clone();
                        }
                        Ok::<(), ()>(())
                    }
                )
                .unwrap()
                .is_err()
        );
    }
}
