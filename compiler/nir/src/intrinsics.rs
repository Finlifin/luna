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
    X86Syscall0,
    X86Syscall1,
    X86Syscall2,
    X86Syscall3,
    X86Syscall4,
    X86Syscall5,
    X86Syscall6,
    X86Pause,
    X86Rdtsc,
    X86Lfence,
    X86Sfence,
    X86Mfence,
    X86PrefetchT0,
    X86Sse2Loadu128,
    X86Sse2Loada128,
    X86Sse2Storeu128,
    X86Sse2Storea128,
    X86Sse2SplatEpi8,
    X86Sse2SplatEpi32,
    X86Sse2SplatEpi64,
    X86Sse2Pcmpeqb,
    X86Sse2Pcmpgtb,
    X86Sse2Pcmpltu8,
    X86Sse2Pand,
    X86Sse2Por,
    X86Sse2Pxor,
    X86Sse2Pandn,
    X86Sse2Paddb,
    X86Sse2Psubb,
    X86Sse2Pminub,
    X86Sse2Pmaxub,
    X86Sse2Pmovmskb,
    X86Sse2PsrlNibble,
    X86Sse2Paddd,
    X86Sse2Psubd,
    X86Sse2Addpd,
    X86Sse2Subpd,
    X86Sse2Mulpd,
    X86Sse2Divpd,
    X86Ssse3Pshufb,
    X86PclmulClmulPrefixXor,
    X86PclmulPclmulqdq,
    X86Avx2Loadu256,
    X86Avx2Loada256,
    X86Avx2Storeu256,
    X86Avx2Storea256,
    X86Avx2SplatEpi8,
    X86Avx2SplatEpi32,
    X86Avx2SplatEpi64,
    X86Avx2Vpcmpeqb,
    X86Avx2Vpcmpgtb,
    X86Avx2Vpcmpltu8,
    X86Avx2Vpand,
    X86Avx2Vpor,
    X86Avx2Vpxor,
    X86Avx2Vpandn,
    X86Avx2Vpaddb,
    X86Avx2Vpsubb,
    X86Avx2Vpminub,
    X86Avx2Vpmaxub,
    X86Avx2Vpshufb,
    X86Avx2Vpmovmskb,
    X86Avx2VpsrlNibble,
    X86Avx2Vpaddd,
    X86Avx2Vpsubd,
    X86Avx2Vaddpd,
    X86Avx2Vsubpd,
    X86Avx2Vmulpd,
    X86Avx2Vdivpd,
    X86Avx512Loadu512,
    X86Avx512Loada512,
    X86Avx512Storeu512,
    X86Avx512Storea512,
    X86Avx512SplatEpi8,
    X86Avx512SplatEpi32,
    X86Avx512SplatEpi64,
    X86Avx512VpcmpeqbMask,
    X86Avx512Vpcmpltu8Mask,
    X86Avx512Vpcmpgtu8Mask,
    X86Avx512VpcmpgtbMask,
    X86Avx512Vpandq,
    X86Avx512Vporq,
    X86Avx512Vpxorq,
    X86Avx512Vpaddb,
    X86Avx512Vpsubb,
    X86Avx512Vpminub,
    X86Avx512Vpmaxub,
    X86Avx512Vpshufb,
    X86Avx512Vmovb2m,
    X86Avx512VpsrlNibble,
    X86Avx512Vpaddd,
    X86Avx512Vpsubd,
    X86Avx512Vaddpd,
    X86Avx512Vsubpd,
    X86Avx512Vmulpd,
    X86Avx512Vdivpd,
    X86Bmi1Tzcnt64,
    X86Bmi1Blsr64,
    X86Bmi1Blsi64,
    X86Bmi2Pext64,
    X86Bmi2Pdep64,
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
        Self::X86Syscall0,
        Self::X86Syscall1,
        Self::X86Syscall2,
        Self::X86Syscall3,
        Self::X86Syscall4,
        Self::X86Syscall5,
        Self::X86Syscall6,
        Self::X86Pause,
        Self::X86Rdtsc,
        Self::X86Lfence,
        Self::X86Sfence,
        Self::X86Mfence,
        Self::X86PrefetchT0,
        Self::X86Sse2Loadu128,
        Self::X86Sse2Loada128,
        Self::X86Sse2Storeu128,
        Self::X86Sse2Storea128,
        Self::X86Sse2SplatEpi8,
        Self::X86Sse2SplatEpi32,
        Self::X86Sse2SplatEpi64,
        Self::X86Sse2Pcmpeqb,
        Self::X86Sse2Pcmpgtb,
        Self::X86Sse2Pcmpltu8,
        Self::X86Sse2Pand,
        Self::X86Sse2Por,
        Self::X86Sse2Pxor,
        Self::X86Sse2Pandn,
        Self::X86Sse2Paddb,
        Self::X86Sse2Psubb,
        Self::X86Sse2Pminub,
        Self::X86Sse2Pmaxub,
        Self::X86Sse2Pmovmskb,
        Self::X86Sse2PsrlNibble,
        Self::X86Sse2Paddd,
        Self::X86Sse2Psubd,
        Self::X86Sse2Addpd,
        Self::X86Sse2Subpd,
        Self::X86Sse2Mulpd,
        Self::X86Sse2Divpd,
        Self::X86Ssse3Pshufb,
        Self::X86PclmulClmulPrefixXor,
        Self::X86PclmulPclmulqdq,
        Self::X86Avx2Loadu256,
        Self::X86Avx2Loada256,
        Self::X86Avx2Storeu256,
        Self::X86Avx2Storea256,
        Self::X86Avx2SplatEpi8,
        Self::X86Avx2SplatEpi32,
        Self::X86Avx2SplatEpi64,
        Self::X86Avx2Vpcmpeqb,
        Self::X86Avx2Vpcmpgtb,
        Self::X86Avx2Vpcmpltu8,
        Self::X86Avx2Vpand,
        Self::X86Avx2Vpor,
        Self::X86Avx2Vpxor,
        Self::X86Avx2Vpandn,
        Self::X86Avx2Vpaddb,
        Self::X86Avx2Vpsubb,
        Self::X86Avx2Vpminub,
        Self::X86Avx2Vpmaxub,
        Self::X86Avx2Vpshufb,
        Self::X86Avx2Vpmovmskb,
        Self::X86Avx2VpsrlNibble,
        Self::X86Avx2Vpaddd,
        Self::X86Avx2Vpsubd,
        Self::X86Avx2Vaddpd,
        Self::X86Avx2Vsubpd,
        Self::X86Avx2Vmulpd,
        Self::X86Avx2Vdivpd,
        Self::X86Avx512Loadu512,
        Self::X86Avx512Loada512,
        Self::X86Avx512Storeu512,
        Self::X86Avx512Storea512,
        Self::X86Avx512SplatEpi8,
        Self::X86Avx512SplatEpi32,
        Self::X86Avx512SplatEpi64,
        Self::X86Avx512VpcmpeqbMask,
        Self::X86Avx512Vpcmpltu8Mask,
        Self::X86Avx512Vpcmpgtu8Mask,
        Self::X86Avx512VpcmpgtbMask,
        Self::X86Avx512Vpandq,
        Self::X86Avx512Vporq,
        Self::X86Avx512Vpxorq,
        Self::X86Avx512Vpaddb,
        Self::X86Avx512Vpsubb,
        Self::X86Avx512Vpminub,
        Self::X86Avx512Vpmaxub,
        Self::X86Avx512Vpshufb,
        Self::X86Avx512Vmovb2m,
        Self::X86Avx512VpsrlNibble,
        Self::X86Avx512Vpaddd,
        Self::X86Avx512Vpsubd,
        Self::X86Avx512Vaddpd,
        Self::X86Avx512Vsubpd,
        Self::X86Avx512Vmulpd,
        Self::X86Avx512Vdivpd,
        Self::X86Bmi1Tzcnt64,
        Self::X86Bmi1Blsr64,
        Self::X86Bmi1Blsi64,
        Self::X86Bmi2Pext64,
        Self::X86Bmi2Pdep64,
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
            Self::X86Syscall0 => "x86_syscall0",
            Self::X86Syscall1 => "x86_syscall1",
            Self::X86Syscall2 => "x86_syscall2",
            Self::X86Syscall3 => "x86_syscall3",
            Self::X86Syscall4 => "x86_syscall4",
            Self::X86Syscall5 => "x86_syscall5",
            Self::X86Syscall6 => "x86_syscall6",
            Self::X86Pause => "x86_pause",
            Self::X86Rdtsc => "x86_rdtsc",
            Self::X86Lfence => "x86_lfence",
            Self::X86Sfence => "x86_sfence",
            Self::X86Mfence => "x86_mfence",
            Self::X86PrefetchT0 => "x86_prefetch_t0",
            Self::X86Sse2Loadu128 => "x86_sse2_loadu_128",
            Self::X86Sse2Loada128 => "x86_sse2_loada_128",
            Self::X86Sse2Storeu128 => "x86_sse2_storeu_128",
            Self::X86Sse2Storea128 => "x86_sse2_storea_128",
            Self::X86Sse2SplatEpi8 => "x86_sse2_splat_epi8",
            Self::X86Sse2SplatEpi32 => "x86_sse2_splat_epi32",
            Self::X86Sse2SplatEpi64 => "x86_sse2_splat_epi64",
            Self::X86Sse2Pcmpeqb => "x86_sse2_pcmpeqb",
            Self::X86Sse2Pcmpgtb => "x86_sse2_pcmpgtb",
            Self::X86Sse2Pcmpltu8 => "x86_sse2_pcmpltu8",
            Self::X86Sse2Pand => "x86_sse2_pand",
            Self::X86Sse2Por => "x86_sse2_por",
            Self::X86Sse2Pxor => "x86_sse2_pxor",
            Self::X86Sse2Pandn => "x86_sse2_pandn",
            Self::X86Sse2Paddb => "x86_sse2_paddb",
            Self::X86Sse2Psubb => "x86_sse2_psubb",
            Self::X86Sse2Pminub => "x86_sse2_pminub",
            Self::X86Sse2Pmaxub => "x86_sse2_pmaxub",
            Self::X86Sse2Pmovmskb => "x86_sse2_pmovmskb",
            Self::X86Sse2PsrlNibble => "x86_sse2_psrl_nibble",
            Self::X86Sse2Paddd => "x86_sse2_paddd",
            Self::X86Sse2Psubd => "x86_sse2_psubd",
            Self::X86Sse2Addpd => "x86_sse2_addpd",
            Self::X86Sse2Subpd => "x86_sse2_subpd",
            Self::X86Sse2Mulpd => "x86_sse2_mulpd",
            Self::X86Sse2Divpd => "x86_sse2_divpd",
            Self::X86Ssse3Pshufb => "x86_ssse3_pshufb",
            Self::X86PclmulClmulPrefixXor => "x86_pclmul_clmul_prefix_xor",
            Self::X86PclmulPclmulqdq => "x86_pclmul_pclmulqdq",
            Self::X86Avx2Loadu256 => "x86_avx2_loadu_256",
            Self::X86Avx2Loada256 => "x86_avx2_loada_256",
            Self::X86Avx2Storeu256 => "x86_avx2_storeu_256",
            Self::X86Avx2Storea256 => "x86_avx2_storea_256",
            Self::X86Avx2SplatEpi8 => "x86_avx2_splat_epi8",
            Self::X86Avx2SplatEpi32 => "x86_avx2_splat_epi32",
            Self::X86Avx2SplatEpi64 => "x86_avx2_splat_epi64",
            Self::X86Avx2Vpcmpeqb => "x86_avx2_vpcmpeqb",
            Self::X86Avx2Vpcmpgtb => "x86_avx2_vpcmpgtb",
            Self::X86Avx2Vpcmpltu8 => "x86_avx2_vpcmpltu8",
            Self::X86Avx2Vpand => "x86_avx2_vpand",
            Self::X86Avx2Vpor => "x86_avx2_vpor",
            Self::X86Avx2Vpxor => "x86_avx2_vpxor",
            Self::X86Avx2Vpandn => "x86_avx2_vpandn",
            Self::X86Avx2Vpaddb => "x86_avx2_vpaddb",
            Self::X86Avx2Vpsubb => "x86_avx2_vpsubb",
            Self::X86Avx2Vpminub => "x86_avx2_vpminub",
            Self::X86Avx2Vpmaxub => "x86_avx2_vpmaxub",
            Self::X86Avx2Vpshufb => "x86_avx2_vpshufb",
            Self::X86Avx2Vpmovmskb => "x86_avx2_vpmovmskb",
            Self::X86Avx2VpsrlNibble => "x86_avx2_vpsrl_nibble",
            Self::X86Avx2Vpaddd => "x86_avx2_vpaddd",
            Self::X86Avx2Vpsubd => "x86_avx2_vpsubd",
            Self::X86Avx2Vaddpd => "x86_avx2_vaddpd",
            Self::X86Avx2Vsubpd => "x86_avx2_vsubpd",
            Self::X86Avx2Vmulpd => "x86_avx2_vmulpd",
            Self::X86Avx2Vdivpd => "x86_avx2_vdivpd",
            Self::X86Avx512Loadu512 => "x86_avx512_loadu_512",
            Self::X86Avx512Loada512 => "x86_avx512_loada_512",
            Self::X86Avx512Storeu512 => "x86_avx512_storeu_512",
            Self::X86Avx512Storea512 => "x86_avx512_storea_512",
            Self::X86Avx512SplatEpi8 => "x86_avx512_splat_epi8",
            Self::X86Avx512SplatEpi32 => "x86_avx512_splat_epi32",
            Self::X86Avx512SplatEpi64 => "x86_avx512_splat_epi64",
            Self::X86Avx512VpcmpeqbMask => "x86_avx512_vpcmpeqb_mask",
            Self::X86Avx512Vpcmpltu8Mask => "x86_avx512_vpcmpltu8_mask",
            Self::X86Avx512Vpcmpgtu8Mask => "x86_avx512_vpcmpgtu8_mask",
            Self::X86Avx512VpcmpgtbMask => "x86_avx512_vpcmpgtb_mask",
            Self::X86Avx512Vpandq => "x86_avx512_vpandq",
            Self::X86Avx512Vporq => "x86_avx512_vporq",
            Self::X86Avx512Vpxorq => "x86_avx512_vpxorq",
            Self::X86Avx512Vpaddb => "x86_avx512_vpaddb",
            Self::X86Avx512Vpsubb => "x86_avx512_vpsubb",
            Self::X86Avx512Vpminub => "x86_avx512_vpminub",
            Self::X86Avx512Vpmaxub => "x86_avx512_vpmaxub",
            Self::X86Avx512Vpshufb => "x86_avx512_vpshufb",
            Self::X86Avx512Vmovb2m => "x86_avx512_vmovb2m",
            Self::X86Avx512VpsrlNibble => "x86_avx512_vpsrl_nibble",
            Self::X86Avx512Vpaddd => "x86_avx512_vpaddd",
            Self::X86Avx512Vpsubd => "x86_avx512_vpsubd",
            Self::X86Avx512Vaddpd => "x86_avx512_vaddpd",
            Self::X86Avx512Vsubpd => "x86_avx512_vsubpd",
            Self::X86Avx512Vmulpd => "x86_avx512_vmulpd",
            Self::X86Avx512Vdivpd => "x86_avx512_vdivpd",
            Self::X86Bmi1Tzcnt64 => "x86_bmi1_tzcnt64",
            Self::X86Bmi1Blsr64 => "x86_bmi1_blsr64",
            Self::X86Bmi1Blsi64 => "x86_bmi1_blsi64",
            Self::X86Bmi2Pext64 => "x86_bmi2_pext64",
            Self::X86Bmi2Pdep64 => "x86_bmi2_pdep64",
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

    /// Raw x86-64 Linux syscall intrinsics (`std.asm.X86.syscall0..6`).
    pub fn is_x86_syscall(self) -> bool {
        matches!(
            self,
            Self::X86Syscall0
                | Self::X86Syscall1
                | Self::X86Syscall2
                | Self::X86Syscall3
                | Self::X86Syscall4
                | Self::X86Syscall5
                | Self::X86Syscall6
        )
    }

    /// Scalar architectural x86-64 instructions (`pause`, `rdtsc`, fences, `prefetch_t0`).
    pub fn is_x86_scalar_asm(self) -> bool {
        matches!(
            self,
            Self::X86Pause
                | Self::X86Rdtsc
                | Self::X86Lfence
                | Self::X86Sfence
                | Self::X86Mfence
                | Self::X86PrefetchT0
        )
    }

    /// x86-64 SIMD vector loads (`loadu_*`, `loada_*`).
    pub fn is_x86_simd_load(self) -> bool {
        matches!(
            self,
            Self::X86Sse2Loadu128
                | Self::X86Sse2Loada128
                | Self::X86Avx2Loadu256
                | Self::X86Avx2Loada256
                | Self::X86Avx512Loadu512
                | Self::X86Avx512Loada512
        )
    }

    /// x86-64 SIMD vector stores (`storeu_*`, `storea_*`).
    pub fn is_x86_simd_store(self) -> bool {
        matches!(
            self,
            Self::X86Sse2Storeu128
                | Self::X86Sse2Storea128
                | Self::X86Avx2Storeu256
                | Self::X86Avx2Storea256
                | Self::X86Avx512Storeu512
                | Self::X86Avx512Storea512
        )
    }

    /// x86-64 SIMD operations whose signature involves a vector `Array<T, N>` payload.
    pub fn is_x86_simd_array_payload(self) -> bool {
        self.is_x86()
            && !self.is_x86_syscall()
            && !self.is_x86_scalar_asm()
            && !matches!(
                self,
                Self::X86PclmulClmulPrefixXor
                    | Self::X86Bmi1Tzcnt64
                    | Self::X86Bmi1Blsr64
                    | Self::X86Bmi1Blsi64
                    | Self::X86Bmi2Pext64
                    | Self::X86Bmi2Pdep64
            )
    }

    /// All x86-64 target intrinsics under `std.asm.X86`.
    pub fn is_x86(self) -> bool {
        matches!(
            self,
            Self::X86Syscall0
                | Self::X86Syscall1
                | Self::X86Syscall2
                | Self::X86Syscall3
                | Self::X86Syscall4
                | Self::X86Syscall5
                | Self::X86Syscall6
                | Self::X86Pause
                | Self::X86Rdtsc
                | Self::X86Lfence
                | Self::X86Sfence
                | Self::X86Mfence
                | Self::X86PrefetchT0
                | Self::X86Sse2Loadu128
                | Self::X86Sse2Loada128
                | Self::X86Sse2Storeu128
                | Self::X86Sse2Storea128
                | Self::X86Sse2SplatEpi8
                | Self::X86Sse2SplatEpi32
                | Self::X86Sse2SplatEpi64
                | Self::X86Sse2Pcmpeqb
                | Self::X86Sse2Pcmpgtb
                | Self::X86Sse2Pcmpltu8
                | Self::X86Sse2Pand
                | Self::X86Sse2Por
                | Self::X86Sse2Pxor
                | Self::X86Sse2Pandn
                | Self::X86Sse2Paddb
                | Self::X86Sse2Psubb
                | Self::X86Sse2Pminub
                | Self::X86Sse2Pmaxub
                | Self::X86Sse2Pmovmskb
                | Self::X86Sse2PsrlNibble
                | Self::X86Sse2Paddd
                | Self::X86Sse2Psubd
                | Self::X86Sse2Addpd
                | Self::X86Sse2Subpd
                | Self::X86Sse2Mulpd
                | Self::X86Sse2Divpd
                | Self::X86Ssse3Pshufb
                | Self::X86PclmulClmulPrefixXor
                | Self::X86PclmulPclmulqdq
                | Self::X86Avx2Loadu256
                | Self::X86Avx2Loada256
                | Self::X86Avx2Storeu256
                | Self::X86Avx2Storea256
                | Self::X86Avx2SplatEpi8
                | Self::X86Avx2SplatEpi32
                | Self::X86Avx2SplatEpi64
                | Self::X86Avx2Vpcmpeqb
                | Self::X86Avx2Vpcmpgtb
                | Self::X86Avx2Vpcmpltu8
                | Self::X86Avx2Vpand
                | Self::X86Avx2Vpor
                | Self::X86Avx2Vpxor
                | Self::X86Avx2Vpandn
                | Self::X86Avx2Vpaddb
                | Self::X86Avx2Vpsubb
                | Self::X86Avx2Vpminub
                | Self::X86Avx2Vpmaxub
                | Self::X86Avx2Vpshufb
                | Self::X86Avx2Vpmovmskb
                | Self::X86Avx2VpsrlNibble
                | Self::X86Avx2Vpaddd
                | Self::X86Avx2Vpsubd
                | Self::X86Avx2Vaddpd
                | Self::X86Avx2Vsubpd
                | Self::X86Avx2Vmulpd
                | Self::X86Avx2Vdivpd
                | Self::X86Avx512Loadu512
                | Self::X86Avx512Loada512
                | Self::X86Avx512Storeu512
                | Self::X86Avx512Storea512
                | Self::X86Avx512SplatEpi8
                | Self::X86Avx512SplatEpi32
                | Self::X86Avx512SplatEpi64
                | Self::X86Avx512VpcmpeqbMask
                | Self::X86Avx512Vpcmpltu8Mask
                | Self::X86Avx512Vpcmpgtu8Mask
                | Self::X86Avx512VpcmpgtbMask
                | Self::X86Avx512Vpandq
                | Self::X86Avx512Vporq
                | Self::X86Avx512Vpxorq
                | Self::X86Avx512Vpaddb
                | Self::X86Avx512Vpsubb
                | Self::X86Avx512Vpminub
                | Self::X86Avx512Vpmaxub
                | Self::X86Avx512Vpshufb
                | Self::X86Avx512Vmovb2m
                | Self::X86Avx512VpsrlNibble
                | Self::X86Avx512Vpaddd
                | Self::X86Avx512Vpsubd
                | Self::X86Avx512Vaddpd
                | Self::X86Avx512Vsubpd
                | Self::X86Avx512Vmulpd
                | Self::X86Avx512Vdivpd
                | Self::X86Bmi1Tzcnt64
                | Self::X86Bmi1Blsr64
                | Self::X86Bmi1Blsi64
                | Self::X86Bmi2Pext64
                | Self::X86Bmi2Pdep64
        )
    }

    /// Operations that carry a general `Signature::Payload(Term)` rather than a primitive scalar.
    pub fn uses_payload_signature(self) -> bool {
        self.is_polymorphic_memory() || self.is_x86_simd_array_payload()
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
        if self.is_x86_simd_array_payload() {
            let Term::NormalForm {
                sort: crate::Sort::Type,
                arguments,
                ..
            } = scalar
            else {
                return false;
            };
            let [Term::Primitive(elem), Term::Integer(len_val)] = arguments.as_slice() else {
                return false;
            };
            let Ok(len_u128) = len_val.to_unsigned(64) else {
                return false;
            };
            let Ok(len) = u64::try_from(len_u128) else {
                return false;
            };
            let elem_bytes: Option<u64> = match elem {
                U8 | I8 => Some(1),
                U16 | I16 | F16 | Bf16 => Some(2),
                U32 | I32 | F32 => Some(4),
                U64 | I64 | F64 => Some(8),
                _ => None,
            };
            return match self {
                Self::X86Sse2Loadu128
                | Self::X86Sse2Loada128
                | Self::X86Sse2Storeu128
                | Self::X86Sse2Storea128 => elem_bytes
                    .and_then(|b| b.checked_mul(len))
                    .is_some_and(|total| total == 16),
                Self::X86Avx2Loadu256
                | Self::X86Avx2Loada256
                | Self::X86Avx2Storeu256
                | Self::X86Avx2Storea256 => elem_bytes
                    .and_then(|b| b.checked_mul(len))
                    .is_some_and(|total| total == 32),
                Self::X86Avx512Loadu512
                | Self::X86Avx512Loada512
                | Self::X86Avx512Storeu512
                | Self::X86Avx512Storea512 => elem_bytes
                    .and_then(|b| b.checked_mul(len))
                    .is_some_and(|total| total == 64),
                Self::X86Sse2SplatEpi8
                | Self::X86Sse2Pcmpeqb
                | Self::X86Sse2Pcmpgtb
                | Self::X86Sse2Pcmpltu8
                | Self::X86Sse2Pand
                | Self::X86Sse2Por
                | Self::X86Sse2Pxor
                | Self::X86Sse2Pandn
                | Self::X86Sse2Paddb
                | Self::X86Sse2Psubb
                | Self::X86Sse2Pminub
                | Self::X86Sse2Pmaxub
                | Self::X86Sse2Pmovmskb
                | Self::X86Sse2PsrlNibble
                | Self::X86Ssse3Pshufb => *elem == U8 && len == 16,
                Self::X86Sse2SplatEpi32 | Self::X86Sse2Paddd | Self::X86Sse2Psubd => {
                    *elem == I32 && len == 4
                }
                Self::X86Sse2SplatEpi64 | Self::X86PclmulPclmulqdq => *elem == U64 && len == 2,
                Self::X86Sse2Addpd
                | Self::X86Sse2Subpd
                | Self::X86Sse2Mulpd
                | Self::X86Sse2Divpd => *elem == F64 && len == 2,
                Self::X86Avx2SplatEpi8
                | Self::X86Avx2Vpcmpeqb
                | Self::X86Avx2Vpcmpgtb
                | Self::X86Avx2Vpcmpltu8
                | Self::X86Avx2Vpand
                | Self::X86Avx2Vpor
                | Self::X86Avx2Vpxor
                | Self::X86Avx2Vpandn
                | Self::X86Avx2Vpaddb
                | Self::X86Avx2Vpsubb
                | Self::X86Avx2Vpminub
                | Self::X86Avx2Vpmaxub
                | Self::X86Avx2Vpshufb
                | Self::X86Avx2Vpmovmskb
                | Self::X86Avx2VpsrlNibble => *elem == U8 && len == 32,
                Self::X86Avx2SplatEpi32 | Self::X86Avx2Vpaddd | Self::X86Avx2Vpsubd => {
                    *elem == I32 && len == 8
                }
                Self::X86Avx2SplatEpi64 => *elem == U64 && len == 4,
                Self::X86Avx2Vaddpd
                | Self::X86Avx2Vsubpd
                | Self::X86Avx2Vmulpd
                | Self::X86Avx2Vdivpd => *elem == F64 && len == 4,
                Self::X86Avx512SplatEpi8
                | Self::X86Avx512VpcmpeqbMask
                | Self::X86Avx512Vpcmpltu8Mask
                | Self::X86Avx512Vpcmpgtu8Mask
                | Self::X86Avx512VpcmpgtbMask
                | Self::X86Avx512Vpandq
                | Self::X86Avx512Vporq
                | Self::X86Avx512Vpxorq
                | Self::X86Avx512Vpaddb
                | Self::X86Avx512Vpsubb
                | Self::X86Avx512Vpminub
                | Self::X86Avx512Vpmaxub
                | Self::X86Avx512Vpshufb
                | Self::X86Avx512Vmovb2m
                | Self::X86Avx512VpsrlNibble => *elem == U8 && len == 64,
                Self::X86Avx512SplatEpi32 | Self::X86Avx512Vpaddd | Self::X86Avx512Vpsubd => {
                    *elem == I32 && len == 16
                }
                Self::X86Avx512SplatEpi64 => *elem == U64 && len == 8,
                Self::X86Avx512Vaddpd
                | Self::X86Avx512Vsubpd
                | Self::X86Avx512Vmulpd
                | Self::X86Avx512Vdivpd => *elem == F64 && len == 8,
                _ => false,
            };
        }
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
            || self.is_x86()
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
        ) || self.is_x86_simd_store()
        {
            inputs.get(1).unwrap_or(output)
        } else if matches!(
            self,
            Self::X86Sse2Pmovmskb
                | Self::X86Avx2Vpmovmskb
                | Self::X86Avx512Vmovb2m
                | Self::X86Avx512VpcmpeqbMask
                | Self::X86Avx512Vpcmpltu8Mask
                | Self::X86Avx512Vpcmpgtu8Mask
                | Self::X86Avx512VpcmpgtbMask
        ) {
            inputs.first().unwrap_or(output)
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
        } else if self.is_x86() {
            use Primitive::*;
            if self.is_x86_syscall() {
                Term::Primitive(U64)
            } else if self.is_x86_simd_load() || matches!(self, Self::X86PrefetchT0) {
                Term::Primitive(Usize)
            } else if self.is_x86_simd_store() {
                match index {
                    0 => Term::Primitive(Usize),
                    1 => scalar.clone(),
                    _ => unreachable!("x86 simd store operand index validated by arity"),
                }
            } else {
                match (self, index) {
                    (
                        Self::X86Sse2SplatEpi8 | Self::X86Avx2SplatEpi8 | Self::X86Avx512SplatEpi8,
                        0,
                    ) => Term::Primitive(U8),
                    (
                        Self::X86Sse2SplatEpi32
                        | Self::X86Avx2SplatEpi32
                        | Self::X86Avx512SplatEpi32,
                        0,
                    ) => Term::Primitive(I32),
                    (
                        Self::X86Sse2SplatEpi64
                        | Self::X86Avx2SplatEpi64
                        | Self::X86Avx512SplatEpi64,
                        0,
                    ) => Term::Primitive(U64),
                    (Self::X86PclmulPclmulqdq, 2) => Term::Primitive(U8),
                    (
                        Self::X86PclmulClmulPrefixXor
                        | Self::X86Bmi1Tzcnt64
                        | Self::X86Bmi1Blsr64
                        | Self::X86Bmi1Blsi64
                        | Self::X86Bmi2Pext64
                        | Self::X86Bmi2Pdep64,
                        _,
                    ) => Term::Primitive(U64),
                    _ => scalar.clone(),
                }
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
            _ if self.is_x86_syscall() => Term::Primitive(Primitive::I64),
            Self::X86Pause
            | Self::X86Lfence
            | Self::X86Sfence
            | Self::X86Mfence
            | Self::X86PrefetchT0 => Term::Primitive(Primitive::Void),
            Self::X86Rdtsc
            | Self::X86PclmulClmulPrefixXor
            | Self::X86Bmi1Tzcnt64
            | Self::X86Bmi1Blsr64
            | Self::X86Bmi1Blsi64
            | Self::X86Bmi2Pext64
            | Self::X86Bmi2Pdep64
            | Self::X86Avx512VpcmpeqbMask
            | Self::X86Avx512Vpcmpltu8Mask
            | Self::X86Avx512Vpcmpgtu8Mask
            | Self::X86Avx512VpcmpgtbMask
            | Self::X86Avx512Vmovb2m => Term::Primitive(Primitive::U64),
            Self::X86Sse2Pmovmskb | Self::X86Avx2Vpmovmskb => Term::Primitive(Primitive::U32),
            _ if self.is_x86_simd_store() => Term::Primitive(Primitive::Void),
            _ if self.is_x86_simd_array_payload() => scalar.clone(),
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
            Self::ContinuationOriginThreadId
            | Self::X86Rdtsc
            | Self::X86PclmulClmulPrefixXor
            | Self::X86Bmi1Tzcnt64
            | Self::X86Bmi1Blsr64
            | Self::X86Bmi1Blsi64
            | Self::X86Bmi2Pext64
            | Self::X86Bmi2Pdep64 => &[U64],
            Self::X86Syscall0
            | Self::X86Syscall1
            | Self::X86Syscall2
            | Self::X86Syscall3
            | Self::X86Syscall4
            | Self::X86Syscall5
            | Self::X86Syscall6 => &[I64],
            Self::X86Pause
            | Self::X86Lfence
            | Self::X86Sfence
            | Self::X86Mfence
            | Self::X86PrefetchT0 => &[Void],
            Self::X86Sse2Loadu128
            | Self::X86Sse2Loada128
            | Self::X86Sse2Storeu128
            | Self::X86Sse2Storea128
            | Self::X86Sse2SplatEpi8
            | Self::X86Sse2SplatEpi32
            | Self::X86Sse2SplatEpi64
            | Self::X86Sse2Pcmpeqb
            | Self::X86Sse2Pcmpgtb
            | Self::X86Sse2Pcmpltu8
            | Self::X86Sse2Pand
            | Self::X86Sse2Por
            | Self::X86Sse2Pxor
            | Self::X86Sse2Pandn
            | Self::X86Sse2Paddb
            | Self::X86Sse2Psubb
            | Self::X86Sse2Pminub
            | Self::X86Sse2Pmaxub
            | Self::X86Sse2Pmovmskb
            | Self::X86Sse2PsrlNibble
            | Self::X86Sse2Paddd
            | Self::X86Sse2Psubd
            | Self::X86Sse2Addpd
            | Self::X86Sse2Subpd
            | Self::X86Sse2Mulpd
            | Self::X86Sse2Divpd
            | Self::X86Ssse3Pshufb
            | Self::X86PclmulPclmulqdq
            | Self::X86Avx2Loadu256
            | Self::X86Avx2Loada256
            | Self::X86Avx2Storeu256
            | Self::X86Avx2Storea256
            | Self::X86Avx2SplatEpi8
            | Self::X86Avx2SplatEpi32
            | Self::X86Avx2SplatEpi64
            | Self::X86Avx2Vpcmpeqb
            | Self::X86Avx2Vpcmpgtb
            | Self::X86Avx2Vpcmpltu8
            | Self::X86Avx2Vpand
            | Self::X86Avx2Vpor
            | Self::X86Avx2Vpxor
            | Self::X86Avx2Vpandn
            | Self::X86Avx2Vpaddb
            | Self::X86Avx2Vpsubb
            | Self::X86Avx2Vpminub
            | Self::X86Avx2Vpmaxub
            | Self::X86Avx2Vpshufb
            | Self::X86Avx2Vpmovmskb
            | Self::X86Avx2VpsrlNibble
            | Self::X86Avx2Vpaddd
            | Self::X86Avx2Vpsubd
            | Self::X86Avx2Vaddpd
            | Self::X86Avx2Vsubpd
            | Self::X86Avx2Vmulpd
            | Self::X86Avx2Vdivpd
            | Self::X86Avx512Loadu512
            | Self::X86Avx512Loada512
            | Self::X86Avx512Storeu512
            | Self::X86Avx512Storea512
            | Self::X86Avx512SplatEpi8
            | Self::X86Avx512SplatEpi32
            | Self::X86Avx512SplatEpi64
            | Self::X86Avx512VpcmpeqbMask
            | Self::X86Avx512Vpcmpltu8Mask
            | Self::X86Avx512Vpcmpgtu8Mask
            | Self::X86Avx512VpcmpgtbMask
            | Self::X86Avx512Vpandq
            | Self::X86Avx512Vporq
            | Self::X86Avx512Vpxorq
            | Self::X86Avx512Vpaddb
            | Self::X86Avx512Vpsubb
            | Self::X86Avx512Vpminub
            | Self::X86Avx512Vpmaxub
            | Self::X86Avx512Vpshufb
            | Self::X86Avx512Vmovb2m
            | Self::X86Avx512VpsrlNibble
            | Self::X86Avx512Vpaddd
            | Self::X86Avx512Vpsubd
            | Self::X86Avx512Vaddpd
            | Self::X86Avx512Vsubpd
            | Self::X86Avx512Vmulpd
            | Self::X86Avx512Vdivpd => &[],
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
            Self::X86Syscall6 => 7,
            Self::X86Syscall5 => 6,
            Self::X86Syscall4 | Self::AtomicCompareExchange | Self::AtomicCompareExchangeWeak => 5,
            Self::X86Syscall3 => 4,
            Self::X86Syscall2 | Self::X86PclmulPclmulqdq => 3,
            Self::X86Syscall1
            | Self::X86Sse2Storeu128
            | Self::X86Sse2Storea128
            | Self::X86Avx2Storeu256
            | Self::X86Avx2Storea256
            | Self::X86Avx512Storeu512
            | Self::X86Avx512Storea512
            | Self::X86Sse2Pcmpeqb
            | Self::X86Sse2Pcmpgtb
            | Self::X86Sse2Pcmpltu8
            | Self::X86Sse2Pand
            | Self::X86Sse2Por
            | Self::X86Sse2Pxor
            | Self::X86Sse2Pandn
            | Self::X86Sse2Paddb
            | Self::X86Sse2Psubb
            | Self::X86Sse2Pminub
            | Self::X86Sse2Pmaxub
            | Self::X86Sse2Paddd
            | Self::X86Sse2Psubd
            | Self::X86Sse2Addpd
            | Self::X86Sse2Subpd
            | Self::X86Sse2Mulpd
            | Self::X86Sse2Divpd
            | Self::X86Ssse3Pshufb
            | Self::X86Avx2Vpcmpeqb
            | Self::X86Avx2Vpcmpgtb
            | Self::X86Avx2Vpcmpltu8
            | Self::X86Avx2Vpand
            | Self::X86Avx2Vpor
            | Self::X86Avx2Vpxor
            | Self::X86Avx2Vpandn
            | Self::X86Avx2Vpaddb
            | Self::X86Avx2Vpsubb
            | Self::X86Avx2Vpminub
            | Self::X86Avx2Vpmaxub
            | Self::X86Avx2Vpshufb
            | Self::X86Avx2Vpaddd
            | Self::X86Avx2Vpsubd
            | Self::X86Avx2Vaddpd
            | Self::X86Avx2Vsubpd
            | Self::X86Avx2Vmulpd
            | Self::X86Avx2Vdivpd
            | Self::X86Avx512VpcmpeqbMask
            | Self::X86Avx512Vpcmpltu8Mask
            | Self::X86Avx512Vpcmpgtu8Mask
            | Self::X86Avx512VpcmpgtbMask
            | Self::X86Avx512Vpandq
            | Self::X86Avx512Vporq
            | Self::X86Avx512Vpxorq
            | Self::X86Avx512Vpaddb
            | Self::X86Avx512Vpsubb
            | Self::X86Avx512Vpminub
            | Self::X86Avx512Vpmaxub
            | Self::X86Avx512Vpshufb
            | Self::X86Avx512Vpaddd
            | Self::X86Avx512Vpsubd
            | Self::X86Avx512Vaddpd
            | Self::X86Avx512Vsubpd
            | Self::X86Avx512Vmulpd
            | Self::X86Avx512Vdivpd
            | Self::X86Bmi2Pext64
            | Self::X86Bmi2Pdep64 => 2,
            Self::X86Syscall0
            | Self::X86PrefetchT0
            | Self::X86Sse2Loadu128
            | Self::X86Sse2Loada128
            | Self::X86Sse2SplatEpi8
            | Self::X86Sse2SplatEpi32
            | Self::X86Sse2SplatEpi64
            | Self::X86Sse2Pmovmskb
            | Self::X86Sse2PsrlNibble
            | Self::X86PclmulClmulPrefixXor
            | Self::X86Avx2Loadu256
            | Self::X86Avx2Loada256
            | Self::X86Avx2SplatEpi8
            | Self::X86Avx2SplatEpi32
            | Self::X86Avx2SplatEpi64
            | Self::X86Avx2Vpmovmskb
            | Self::X86Avx2VpsrlNibble
            | Self::X86Avx512Loadu512
            | Self::X86Avx512Loada512
            | Self::X86Avx512SplatEpi8
            | Self::X86Avx512SplatEpi32
            | Self::X86Avx512SplatEpi64
            | Self::X86Avx512Vmovb2m
            | Self::X86Avx512VpsrlNibble
            | Self::X86Bmi1Tzcnt64
            | Self::X86Bmi1Blsr64
            | Self::X86Bmi1Blsi64 => 1,
            Self::X86Pause
            | Self::X86Rdtsc
            | Self::X86Lfence
            | Self::X86Sfence
            | Self::X86Mfence => 0,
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
        if operation.uses_payload_signature() {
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
        let signature = if operation.uses_payload_signature() {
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
        if operation.uses_payload_signature() {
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
                if !self.operation.uses_payload_signature()
                    && self.operation.scalar_types().contains(primitive) =>
            {
                Term::Primitive(*primitive)
            }
            Signature::Pending(ty)
                if !self.operation.uses_payload_signature() && parameter(ty) =>
            {
                ty.clone()
            }
            Signature::Payload(ty)
                if self.operation.uses_payload_signature() && ty.sort() == crate::Sort::Type =>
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
