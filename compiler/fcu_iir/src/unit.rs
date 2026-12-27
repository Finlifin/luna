//! Compact flat-SoA per-`MonoKey` `IirUnit` (ZERO `iir::Package`!), certified
//! `BehaviorAttributes` from `FnVerificationSummary`, `RuntimeEnvDeliveryPlan`,
//! lowered cleanup sites, and Pod summary-extra codecs (`04-downstream-no-package.md` §3.1).
//!
//! Architectural invariants (`docs/compilation/iir-and-codegen.md`):
//! - High-level concrete IR: does NOT require SSA; preserves structured loops, closures,
//!   `CompactMatchPlan`, `BitSelection`, intrinsics, cleanup scopes, and strictly separate
//!   error-transport (`ErrorWrap`/`ErrorElim`) vs algebraic-effect (`Effect*`) operations.
//! - Every `IirUnit` is completely self-contained and handed independently to a CGU.
//! - Content hash (`[u8; 32]` SHA-256) and external ABI hash (`[u8; 16]`) are computed
//!   deterministically without thread/lane IDs to drive incremental `.flobj`/`.flbc` caching.

use bitflags::bitflags;
use body_ir::{
    BitSelection, CompactDagNodeView, CompactMatchPlan, CompactPlaceStep, CompactSwitchView,
    CompactVariantTag, EffectAbi, ErrorConversion, ExtraIdx, FloatOp, IntegerOp, IntrinsicBinding,
    LocalFlags, LocalIdx, MatchPlanIdx, PatId, PatView, PatternStore, PlaceField, SourceRange,
    UnaryConvOp, decode_bindings, switch_tag, unpack_flags24, unpack_sub, unpack2, view_call_kind,
};
use fcu::{
    ContractBoundary, DeclAttrBits, DeclFlags, DeclId, ExtraSlice, Fcu, FnVerificationSummary,
    GlobalRuntimeId, MemoryEffect, ModuleId, OptDeclId, OptSymId, OptTermId, PackageId, PurityTier,
    RuntimeEnvId, SafetyLevel, StackBoundKind, SymId, TermId, TypeRef, VerifyFlags,
};
use flurry_hash::Sha256;
use smallvec::SmallVec;

use crate::mono::{DropGlueRoot, DynVtableKey, EnvSlotDeliveryKind, MonoKey, PhysicalCodegenKey};

// ── Dense Instruction Handle ─────────────────────────────────────────────────

/// Dense 0-based instruction index within a single [`IirUnit`].
/// `IirId::NONE` (`u32::MAX`) represents an absent optional instruction.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IirId(pub u32);

impl IirId {
    pub const NONE: Self = Self(u32::MAX);

    #[inline(always)]
    pub const fn new(idx: u32) -> Self {
        Self(idx)
    }

    #[inline(always)]
    pub fn from_usize(idx: usize) -> Self {
        let raw = u32::try_from(idx).expect("IirId index exceeds u32::MAX - 1");
        assert!(raw != u32::MAX, "IirId index collides with IirId::NONE");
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

// ── RawIirOp (1-byte Pod) & Typed IirOp ──────────────────────────────────────

/// 1-byte raw IIR instruction tag (all 256 bit patterns valid).
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RawIirOp(pub u8);

/// High-level concrete IIR opcode enum.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IirOp {
    // --- Constants, locals & globals ---
    Unit = 0x00,
    LitBool = 0x01,
    LitChar = 0x02,
    LitF16 = 0x03,
    LitBf16 = 0x04,
    LitF32 = 0x05,
    LitF64 = 0x06,
    LitI64 = 0x07,
    LitU64 = 0x08,
    LitStr = 0x09,
    LitSym = 0x0A,
    LitConstTerm = 0x0B,
    Local = 0x0C,
    FnRef = 0x0D,
    StaticAddr = 0x0E,
    ConstAddr = 0x0F,

    // --- Structured control flow & bindings ---
    Block = 0x10,
    Let = 0x11,
    LetPattern = 0x12,
    AssignLocal = 0x13,
    AssignPlace = 0x14,
    If = 0x15,
    Match = 0x16,
    Loop = 0x17,
    Break = 0x18,
    Continue = 0x19,
    Return = 0x1A,
    Discard = 0x1B,
    UnsafeScope = 0x1C,

    // --- Calls, dynamic dispatch & intrinsics ---
    CallDirect = 0x1D,
    CallIndirect = 0x1E,
    Intrinsic = 0x1F,
    DynCast = 0x20,
    DynCall = 0x21,

    // --- Aggregates, fields & closures ---
    Tuple = 0x22,
    Array = 0x23,
    Record = 0x24,
    AnonRecord = 0x25,
    VariantUnit = 0x26,
    Variant = 0x27,
    Field = 0x28,
    AnonField = 0x29,
    Closure = 0x2A,

    // --- Scalar arithmetic, comparisons, logic & BitVec ---
    IntNeg = 0x2B,
    IntBinary = 0x2C,
    FloatNeg = 0x2D,
    FloatBinary = 0x2E,
    ScalarCmp = 0x2F,
    BitEq = 0x30,
    Not = 0x31,
    And = 0x32,
    Or = 0x33,
    UnaryConv = 0x34,
    BitIndex = 0x35,
    BitConcat = 0x36,
    BitSlice = 0x37,
    BitWindow = 0x38,
    BitAssign = 0x39,
    BitUpdate = 0x3A,
    BitWritePtr = 0x3B,

    // --- Runtime pointers ---
    AddressOf = 0x3C,
    ReadPtr = 0x3D,
    WritePtr = 0x3E,
    PtrField = 0x3F,
    PtrAnonField = 0x40,

    // --- Optional values (independent from Error & Effect!) ---
    OptionalPresent = 0x41,
    OptionalAbsent = 0x42,

    // --- Error results (tagged value transport — strictly separate from Effects!) ---
    ErrorWrap = 0x43,
    ErrorElim = 0x44,

    // --- Algebraic effects (direct / direct-passing / delimited continuation — strictly separate from Errors!) ---
    EffectComputation = 0x45,
    EffectRun = 0x46,
    EffectRequest = 0x47,
    EffectHandle = 0x48,
    EffectResume = 0x49,

    // --- Lowered verified cleanup / drop & runtime safety checks ---
    CleanupScope = 0x4A,
    DropCall = 0x4B,
    DropTraitObject = 0x4C,
    RuntimeCheck = 0x4D,
    AbortOom = 0x4E,
    DropCallPtr = 0x4F,
    PtrElem = 0x50,
    UnionInit = 0x51,
    EnumVariantIndex = 0x52,
}

impl IirOp {
    #[inline(always)]
    pub const fn raw(self) -> RawIirOp {
        RawIirOp(self as u8)
    }

    #[inline]
    pub const fn from_raw(raw: RawIirOp) -> Option<Self> {
        match raw.0 {
            0x00 => Some(Self::Unit),
            0x01 => Some(Self::LitBool),
            0x02 => Some(Self::LitChar),
            0x03 => Some(Self::LitF16),
            0x04 => Some(Self::LitBf16),
            0x05 => Some(Self::LitF32),
            0x06 => Some(Self::LitF64),
            0x07 => Some(Self::LitI64),
            0x08 => Some(Self::LitU64),
            0x09 => Some(Self::LitStr),
            0x0A => Some(Self::LitSym),
            0x0B => Some(Self::LitConstTerm),
            0x0C => Some(Self::Local),
            0x0D => Some(Self::FnRef),
            0x0E => Some(Self::StaticAddr),
            0x0F => Some(Self::ConstAddr),
            0x10 => Some(Self::Block),
            0x11 => Some(Self::Let),
            0x12 => Some(Self::LetPattern),
            0x13 => Some(Self::AssignLocal),
            0x14 => Some(Self::AssignPlace),
            0x15 => Some(Self::If),
            0x16 => Some(Self::Match),
            0x17 => Some(Self::Loop),
            0x18 => Some(Self::Break),
            0x19 => Some(Self::Continue),
            0x1A => Some(Self::Return),
            0x1B => Some(Self::Discard),
            0x1C => Some(Self::UnsafeScope),
            0x1D => Some(Self::CallDirect),
            0x1E => Some(Self::CallIndirect),
            0x1F => Some(Self::Intrinsic),
            0x20 => Some(Self::DynCast),
            0x21 => Some(Self::DynCall),
            0x22 => Some(Self::Tuple),
            0x23 => Some(Self::Array),
            0x24 => Some(Self::Record),
            0x25 => Some(Self::AnonRecord),
            0x26 => Some(Self::VariantUnit),
            0x27 => Some(Self::Variant),
            0x28 => Some(Self::Field),
            0x29 => Some(Self::AnonField),
            0x2A => Some(Self::Closure),
            0x2B => Some(Self::IntNeg),
            0x2C => Some(Self::IntBinary),
            0x2D => Some(Self::FloatNeg),
            0x2E => Some(Self::FloatBinary),
            0x2F => Some(Self::ScalarCmp),
            0x30 => Some(Self::BitEq),
            0x31 => Some(Self::Not),
            0x32 => Some(Self::And),
            0x33 => Some(Self::Or),
            0x34 => Some(Self::UnaryConv),
            0x35 => Some(Self::BitIndex),
            0x36 => Some(Self::BitConcat),
            0x37 => Some(Self::BitSlice),
            0x38 => Some(Self::BitWindow),
            0x39 => Some(Self::BitAssign),
            0x3A => Some(Self::BitUpdate),
            0x3B => Some(Self::BitWritePtr),
            0x3C => Some(Self::AddressOf),
            0x3D => Some(Self::ReadPtr),
            0x3E => Some(Self::WritePtr),
            0x3F => Some(Self::PtrField),
            0x40 => Some(Self::PtrAnonField),
            0x41 => Some(Self::OptionalPresent),
            0x42 => Some(Self::OptionalAbsent),
            0x43 => Some(Self::ErrorWrap),
            0x44 => Some(Self::ErrorElim),
            0x45 => Some(Self::EffectComputation),
            0x46 => Some(Self::EffectRun),
            0x47 => Some(Self::EffectRequest),
            0x48 => Some(Self::EffectHandle),
            0x49 => Some(Self::EffectResume),
            0x4A => Some(Self::CleanupScope),
            0x4B => Some(Self::DropCall),
            0x4C => Some(Self::DropTraitObject),
            0x4D => Some(Self::RuntimeCheck),
            0x4E => Some(Self::AbortOom),
            0x4F => Some(Self::DropCallPtr),
            0x50 => Some(Self::PtrElem),
            0x51 => Some(Self::UnionInit),
            0x52 => Some(Self::EnumVariantIndex),
            _ => None,
        }
    }

    #[inline]
    pub const fn mnemonic(self) -> &'static str {
        match self {
            Self::Unit => "unit",
            Self::LitBool => "lit-bool",
            Self::LitChar => "lit-char",
            Self::LitF16 => "lit-f16",
            Self::LitBf16 => "lit-bf16",
            Self::LitF32 => "lit-f32",
            Self::LitF64 => "lit-f64",
            Self::LitI64 => "lit-i64",
            Self::LitU64 => "lit-u64",
            Self::LitStr => "lit-str",
            Self::LitSym => "lit-sym",
            Self::LitConstTerm => "lit-const-term",
            Self::Local => "local",
            Self::FnRef => "fn-ref",
            Self::StaticAddr => "static-addr",
            Self::ConstAddr => "const-addr",
            Self::Block => "block",
            Self::Let => "let",
            Self::LetPattern => "let-pattern",
            Self::AssignLocal => "assign-local",
            Self::AssignPlace => "assign-place",
            Self::If => "if",
            Self::Match => "match",
            Self::Loop => "loop",
            Self::Break => "break",
            Self::Continue => "continue",
            Self::Return => "return",
            Self::Discard => "discard",
            Self::UnsafeScope => "unsafe-scope",
            Self::CallDirect => "call-direct",
            Self::CallIndirect => "call-indirect",
            Self::Intrinsic => "intrinsic",
            Self::DynCast => "dyn-cast",
            Self::DynCall => "dyn-call",
            Self::Tuple => "tuple",
            Self::Array => "array",
            Self::Record => "record",
            Self::AnonRecord => "anon-record",
            Self::VariantUnit => "variant-unit",
            Self::Variant => "variant",
            Self::Field => "field",
            Self::AnonField => "anon-field",
            Self::Closure => "closure",
            Self::IntNeg => "int-neg",
            Self::IntBinary => "int-binary",
            Self::FloatNeg => "float-neg",
            Self::FloatBinary => "float-binary",
            Self::ScalarCmp => "scalar-cmp",
            Self::BitEq => "bit-eq",
            Self::Not => "not",
            Self::And => "and",
            Self::Or => "or",
            Self::UnaryConv => "unary-conv",
            Self::BitIndex => "bit-index",
            Self::BitConcat => "bit-concat",
            Self::BitSlice => "bit-slice",
            Self::BitWindow => "bit-window",
            Self::BitAssign => "bit-assign",
            Self::BitUpdate => "bit-update",
            Self::BitWritePtr => "bit-write-ptr",
            Self::AddressOf => "address-of",
            Self::ReadPtr => "read-ptr",
            Self::WritePtr => "write-ptr",
            Self::PtrField => "ptr-field",
            Self::PtrAnonField => "ptr-anon-field",
            Self::OptionalPresent => "optional-present",
            Self::OptionalAbsent => "optional-absent",
            Self::ErrorWrap => "error-wrap",
            Self::ErrorElim => "error-elim",
            Self::EffectComputation => "effect-computation",
            Self::EffectRun => "effect-run",
            Self::EffectRequest => "effect-request",
            Self::EffectHandle => "effect-handle",
            Self::EffectResume => "effect-resume",
            Self::CleanupScope => "cleanup-scope",
            Self::DropCall => "drop-call",
            Self::DropTraitObject => "drop-trait-object",
            Self::RuntimeCheck => "runtime-check",
            Self::AbortOom => "abort-oom",
            Self::DropCallPtr => "drop-call-ptr",
            Self::PtrElem => "ptr-elem",
            Self::UnionInit => "union-init",
            Self::EnumVariantIndex => "enum-variant-index",
        }
    }

    #[inline]
    pub const fn is_error_op(self) -> bool {
        matches!(self, Self::ErrorWrap | Self::ErrorElim)
    }

    #[inline]
    pub const fn is_effect_op(self) -> bool {
        matches!(
            self,
            Self::EffectComputation
                | Self::EffectRun
                | Self::EffectRequest
                | Self::EffectHandle
                | Self::EffectResume
        )
    }

    #[inline]
    pub const fn is_raw_pointer_op(self) -> bool {
        matches!(
            self,
            Self::ReadPtr
                | Self::WritePtr
                | Self::PtrField
                | Self::PtrAnonField
                | Self::BitWritePtr
        )
    }
}

/// Scalar comparison sub-opcode packed into `IirOp::ScalarCmp`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScalarCmpOp {
    Eq = 0,
    Ne = 1,
    Lt = 2,
    Le = 3,
    Gt = 4,
    Ge = 5,
}

impl ScalarCmpOp {
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Eq),
            1 => Some(Self::Ne),
            2 => Some(Self::Lt),
            3 => Some(Self::Le),
            4 => Some(Self::Gt),
            5 => Some(Self::Ge),
            _ => None,
        }
    }

    #[inline]
    pub const fn sexpr_name(self) -> &'static str {
        match self {
            Self::Eq => "eq",
            Self::Ne => "ne",
            Self::Lt => "lt",
            Self::Le => "le",
            Self::Gt => "gt",
            Self::Ge => "ge",
        }
    }
}

/// Compact materialized view of a single instruction in an [`IirUnit`]'s SoA arrays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IirInst {
    pub id: IirId,
    pub op: IirOp,
    pub data: u64,
    pub ty: TypeRef,
    pub span: SourceRange,
}

// ── Certified Behavior, Link Attrs & Parameter Contracts ─────────────────────

/// Certified optimization & safety attributes carried straight from [`FnVerificationSummary`]
/// into [`IirUnit`] with zero post-pass whole-program rescan!
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BehaviorAttributes {
    pub flags: VerifyFlags,
    pub safety_level: SafetyLevel,
    pub purity_tier: PurityTier,
    pub memory_effect: MemoryEffect,
    pub boundary: ContractBoundary,
    pub stack_bytes: u32,
    pub stack_bound_kind: StackBoundKind,
}

impl BehaviorAttributes {
    pub fn from_summary(summary: &FnVerificationSummary) -> Self {
        Self {
            flags: summary.flags,
            safety_level: summary.safety_level_enum(),
            purity_tier: summary.purity_tier_enum(),
            memory_effect: summary.memory_effect_enum(),
            boundary: summary.boundary_enum(),
            stack_bytes: summary.stack_bytes,
            stack_bound_kind: summary.stack_bound_kind_enum(),
        }
    }

    #[inline]
    pub const fn terminates(&self) -> bool {
        self.flags.contains(VerifyFlags::TERMINATES)
    }

    #[inline]
    pub const fn no_trap_or_unwind(&self) -> bool {
        self.flags.contains(VerifyFlags::NO_TRAP_OR_UNWIND)
    }

    #[inline]
    pub const fn no_free(&self) -> bool {
        self.flags.contains(VerifyFlags::NO_FREE)
    }

    #[inline]
    pub const fn no_sync(&self) -> bool {
        self.flags.contains(VerifyFlags::NO_SYNC)
    }

    #[inline]
    pub const fn may_abort_oom(&self) -> bool {
        self.flags.contains(VerifyFlags::MAY_ABORT_OOM)
    }

    #[inline]
    pub const fn has_non_direct_effect(&self) -> bool {
        self.flags.contains(VerifyFlags::HAS_NON_DIRECT_EFFECT)
    }

    #[inline]
    pub const fn has_drop_across_unwind(&self) -> bool {
        self.flags.contains(VerifyFlags::HAS_DROP_ACROSS_UNWIND)
    }

    #[inline]
    pub const fn is_unsafe(&self) -> bool {
        self.flags.contains(VerifyFlags::IS_UNSAFE)
            || matches!(self.safety_level, SafetyLevel::Unsafe)
    }

    #[inline]
    pub const fn affine_once_verified(&self) -> bool {
        self.flags.contains(VerifyFlags::AFFINE_ONCE_VERIFIED)
    }
}

/// Calling convention for an [`IirUnit`].
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CallConv {
    #[default]
    FlurryFast = 0,
    C = 1,
    System = 2,
    Stdcall = 3,
    Win64 = 4,
    Sysv64 = 5,
    Cold = 6,
}

impl CallConv {
    #[inline]
    pub const fn from_abi_kind(abi: semantic_pool::AbiKind) -> Self {
        match abi {
            semantic_pool::AbiKind::C => Self::C,
            semantic_pool::AbiKind::System => Self::System,
            semantic_pool::AbiKind::Stdcall => Self::Stdcall,
            semantic_pool::AbiKind::Win64 => Self::Win64,
            semantic_pool::AbiKind::Sysv64 => Self::Sysv64,
        }
    }

    #[inline]
    pub const fn sexpr_name(self) -> &'static str {
        match self {
            Self::FlurryFast => "fastcc",
            Self::C => "ccc",
            Self::System => "system",
            Self::Stdcall => "x86_stdcallcc",
            Self::Win64 => "win64cc",
            Self::Sysv64 => "x86_64_sysvcc",
            Self::Cold => "coldcc",
        }
    }
}

/// Inline hint lowered from `DeclAttrBits`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum InlineHint {
    #[default]
    Default = 0,
    Always = 1,
    Never = 2,
}

impl InlineHint {
    #[inline]
    pub const fn sexpr_name(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Always => "always",
            Self::Never => "never",
        }
    }
}

/// Linking & calling-convention metadata on an [`IirUnit`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FunctionLinkAttrs {
    pub abi: CallConv,
    pub inline_hint: InlineHint,
    pub cold: bool,
    pub no_mangle: bool,
    pub export_c: bool,
    pub is_test: bool,
    pub is_variadic: bool,
    pub is_weak: bool,
}

impl FunctionLinkAttrs {
    pub fn from_decl(flags: DeclFlags, attrs: DeclAttrBits, is_test: bool) -> Self {
        let flags = attrs.function_flags(flags);
        let abi = if flags.contains(DeclFlags::STDCALL_ABI) {
            CallConv::Stdcall
        } else if flags.contains(DeclFlags::WIN64_ABI) {
            CallConv::Win64
        } else if flags.contains(DeclFlags::SYSV64_ABI) {
            CallConv::Sysv64
        } else if flags.contains(DeclFlags::SYSTEM_ABI) {
            CallConv::System
        } else if flags.contains(DeclFlags::C_ABI) || attrs.contains(DeclAttrBits::EXPORT_C) {
            CallConv::C
        } else {
            CallConv::FlurryFast
        };
        let inline_hint = if attrs.contains(DeclAttrBits::INLINE_ALWAYS) {
            InlineHint::Always
        } else if attrs.contains(DeclAttrBits::INLINE_NEVER) {
            InlineHint::Never
        } else {
            InlineHint::Default
        };
        Self {
            abi,
            inline_hint,
            cold: attrs.contains(DeclAttrBits::COLD),
            no_mangle: attrs.contains(DeclAttrBits::NO_MANGLE),
            export_c: attrs.contains(DeclAttrBits::EXPORT_C),
            is_test: is_test || attrs.contains(DeclAttrBits::TEST),
            is_variadic: flags.contains(DeclFlags::C_VARIADIC),
            is_weak: flags.contains(DeclFlags::WEAK_LINKAGE),
        }
    }
}

bitflags! {
    /// Certified pointer parameter attributes derived from `FnVerificationSummary::param_contracts`.
    /// Bit layout matches `fcu_verify::codec::PointerParamAttrs` 1-to-1.
    #[repr(transparent)]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub struct PointerParamAttrs: u32 {
        const NOALIAS         = 1 << 0;
        const READONLY        = 1 << 1;
        const WRITEONLY       = 1 << 2;
        const NO_CAPTURE      = 1 << 3;
        const NONNULL         = 1 << 4;
        const DEREFERENCEABLE = 1 << 5;
    }
}

/// Affine ownership disposition of a parameter certified by `FnVerify`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AffineParamDisposition {
    #[default]
    Copy = 0,
    Move = 1,
    BorrowRead = 2,
    BorrowMut = 3,
}

impl AffineParamDisposition {
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Copy),
            1 => Some(Self::Move),
            2 => Some(Self::BorrowRead),
            3 => Some(Self::BorrowMut),
            _ => None,
        }
    }

    #[inline]
    pub const fn sexpr_name(self) -> &'static str {
        match self {
            Self::Copy => "copy",
            Self::Move => "move",
            Self::BorrowRead => "borrow-read",
            Self::BorrowMut => "borrow-mut",
        }
    }
}

/// Concrete runtime parameter in an [`IirUnit`] (comptime parameters erased).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct IirParam {
    pub local: LocalIdx,
    pub name: OptSymId,
    pub ty: TypeRef,
    pub ptr_attrs: PointerParamAttrs,
    pub disposition: AffineParamDisposition,
}

/// Concrete runtime environment parameter in an [`IirUnit`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct IirEnvParam {
    pub decl: DeclId,
    pub hole_id: u32,
    pub local: LocalIdx,
    pub ty: TypeRef,
    pub delivery_kind: EnvSlotDeliveryKind,
    pub global_id: Option<GlobalRuntimeId>,
}

/// Sentinel `IirLocalMeta::scope_depth` tagging a synthetic unnamed `Drop` temporary local
/// hoisted before a later potentially-suspending sibling operand (Issue 0181).
/// Disjoint from drop-flag locals (`u16::MAX` on `bool`) and lexical depths (`0..u16::MAX-1`).
pub const OSDC_HOISTED_TEMP_DEPTH: u16 = u16::MAX - 1;

/// Concrete local metadata in an [`IirUnit`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct IirLocalMeta {
    pub ty: TypeRef,
    pub name: OptSymId,
    pub flags: LocalFlags,
    pub scope_depth: u16,
}

impl IirLocalMeta {
    /// Returns `true` iff this synthetic temp local holds a `Drop` operand hoisted before a
    /// later potentially-suspending sibling operand (Issue 0181).
    #[inline]
    pub fn is_osdc_hoisted(&self) -> bool {
        self.name.is_none() && self.scope_depth == OSDC_HOISTED_TEMP_DEPTH
    }
}

// ── RuntimeEnvDeliveryPlan ───────────────────────────────────────────────────

/// How a runtime environment identity is physically materialized inside an [`IirUnit`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EnvDeliverySource {
    /// Delivered via physical `unit.env_params[env_param_idx]`.
    EnvParam(u16),
    /// Delivered via an in-scope local binding in `unit.locals[local]`.
    LocalBinding(LocalIdx),
    /// Delivered via a known global runtime singleton (static/const address).
    GlobalSingleton(GlobalRuntimeId),
    /// Delivered via `std.mem.DefaultAllocator.default` (zero-size static, eliminates `AllocErr`).
    DefaultAllocatorZeroSize,
    /// Derived from an earlier delivery entry via struct field offset.
    FieldOf { base_entry: u32, field_index: u32 },
}

/// One resolved runtime-environment delivery binding inside [`RuntimeEnvDeliveryPlan`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RuntimeEnvDeliveryEntry {
    pub hole_id: u32,
    pub carrier_ty: TermId,
    pub source: EnvDeliverySource,
}

/// Verified per-unit delivery plan mapping every runtime-dependent identity referenced by
/// any `TypeRef::env` inside an [`IirUnit`] to a concrete runtime source.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct RuntimeEnvDeliveryPlan {
    pub entries: Vec<RuntimeEnvDeliveryEntry>,
    pub eliminates_alloc_err: bool,
}

impl RuntimeEnvDeliveryPlan {
    pub fn find_by_hole(&self, hole_id: u32) -> Option<&RuntimeEnvDeliveryEntry> {
        self.entries.iter().find(|e| e.hole_id == hole_id)
    }

    pub fn has_local(&self, local: LocalIdx) -> bool {
        self.entries
            .iter()
            .any(|e| matches!(e.source, EnvDeliverySource::LocalBinding(l) if l == local))
    }

    pub fn has_global(&self, gid: GlobalRuntimeId) -> bool {
        self.entries.iter().any(|e| match e.source {
            EnvDeliverySource::GlobalSingleton(g) => g == gid,
            EnvDeliverySource::DefaultAllocatorZeroSize => gid == GlobalRuntimeId(0),
            _ => false,
        })
    }
}

// ── Summary Extra Slice Pod Codecs (Cleanup, Flow Elisions, Param Contracts, Callsite) ──

/// Cleanup action tag encoded in `FnVerificationSummary::cleanup_sites`.
/// Variants `0..=5` match `fcu_verify::codec::CleanupAction` 1-to-1!
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CleanupActionKind {
    /// Unconditional destructor / `Drop::drop` invocation (`fcu_verify::CleanupAction::DropUnconditional = 0`).
    InvokeDrop = 0,
    /// Conditional drop guarded by dynamic drop flag (`fcu_verify::CleanupAction::DropConditional = 1`).
    ConditionalDrop = 1,
    /// Set dynamic drop flag to live (`fcu_verify::CleanupAction::SetDropFlag = 2`).
    SetDropFlag = 2,
    /// Clear dynamic drop flag after move (`fcu_verify::CleanupAction::ClearDropFlag = 3`).
    ClearDropFlag = 3,
    /// Drop remaining live fields of a partially moved aggregate (`fcu_verify::CleanupAction::DropPartialField = 4`).
    DropPartialField = 4,
    /// Unconditional LIFO scope-exit drop (`fcu_verify::CleanupAction::ScopeExitDrop = 5`).
    ScopeExitDrop = 5,
    /// Release resource without custom drop glue.
    Release = 6,
    /// Dynamic vtable drop on a trait object local.
    DropTraitObject = 7,
    /// Variant-switched enum cleanup.
    SwitchVariant = 8,
    /// Restore the prior stack pool before destroying the installed pool.
    RestoreStackPool = 9,
    /// Synchronous scope cleanup serviced by the root dispatcher.
    DropOnRoot = 10,
    /// Marker on a closure expression indicating that invoking it consumes its captures.
    ConsumeClosureEnv = 11,
}

impl CleanupActionKind {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::InvokeDrop),
            1 => Some(Self::ConditionalDrop),
            2 => Some(Self::SetDropFlag),
            3 => Some(Self::ClearDropFlag),
            4 => Some(Self::DropPartialField),
            5 => Some(Self::ScopeExitDrop),
            9 => Some(Self::RestoreStackPool),
            10 => Some(Self::DropOnRoot),
            11 => Some(Self::ConsumeClosureEnv),
            6 => Some(Self::Release),
            7 => Some(Self::DropTraitObject),
            8 => Some(Self::SwitchVariant),
            _ => None,
        }
    }

    #[inline]
    pub const fn sexpr_name(self) -> &'static str {
        match self {
            Self::InvokeDrop => "invoke-drop",
            Self::ConditionalDrop => "conditional-drop",
            Self::SetDropFlag => "set-drop-flag",
            Self::ClearDropFlag => "clear-drop-flag",
            Self::DropPartialField => "drop-partial-field",
            Self::ScopeExitDrop => "scope-exit-drop",
            Self::RestoreStackPool => "restore-stack-pool",
            Self::DropOnRoot => "drop-on-root",
            Self::ConsumeClosureEnv => "consume-closure-env",
            Self::Release => "release",
            Self::DropTraitObject => "drop-trait-object",
            Self::SwitchVariant => "switch-variant",
        }
    }
}

/// Decoded cleanup site entry from `FnVerificationSummary::cleanup_sites` (4 `u32` words each).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SummaryCleanupSite {
    /// `BodyIr` expression index (`ExprId.0`) where cleanup executes upon scope/expression exit.
    pub body_expr_id: u32,
    pub action: CleanupActionKind,
    /// Require a live aggregate in addition to the field's own condition.
    /// Bit 7 of the action word, below the 24-bit field index.
    pub guard_root: bool,
    /// Optional struct field index for `DropPartialField` (decoded from upper 24 bits of word 1).
    pub field_index: Option<u32>,
    pub local: LocalIdx,
    /// Concrete/generic `TermId` to drop (or trait/enum `DeclId.0` for `DropTraitObject`/`SwitchVariant`).
    pub payload: u32,
}

/// Decoded cleanup plan matching `fcu_verify::codec::DecodedCleanupPlan` wire format:
/// `[site_count, drop_glue_root_count, (expr_id, action, local, drop_ty)..., drop_glue_root_ty...]`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SummaryCleanupPlan {
    pub sites: Vec<SummaryCleanupSite>,
    pub drop_glue_roots: Vec<TermId>,
}

/// Encode cleanup sites and optional `DropGlue(TermId)` roots into `summary_extra` `[u32]` words
/// (100% wire-compatible with `fcu_verify::codec::encode_cleanup_plan`).
pub fn encode_cleanup_plan(sites: &[SummaryCleanupSite], drop_glue_roots: &[TermId]) -> Vec<u32> {
    if sites.is_empty() && drop_glue_roots.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(2 + sites.len() * 4 + drop_glue_roots.len());
    out.push(sites.len() as u32);
    out.push(drop_glue_roots.len() as u32);
    for s in sites {
        out.push(s.body_expr_id);
        let f = match s.field_index {
            Some(idx) => (idx + 1) << 8,
            None => 0,
        };
        out.push((s.action as u32) | ((s.guard_root as u32) << 7) | f);
        out.push(s.local.0);
        out.push(s.payload);
    }
    for &ty in drop_glue_roots {
        out.push(ty.0);
    }
    out
}

/// Convenience helper encoding cleanup sites with no separate trailing root list.
pub fn encode_cleanup_sites(sites: &[SummaryCleanupSite]) -> Vec<u32> {
    encode_cleanup_plan(sites, &[])
}

/// Decode cleanup plan (`sites` + `drop_glue_roots`) from `summary_extra` `[u32]` words
/// (100% wire-compatible with `fcu_verify::codec::decode_cleanup_plan`).
pub fn decode_cleanup_plan(words: &[u32]) -> SummaryCleanupPlan {
    if words.len() < 2 {
        return SummaryCleanupPlan::default();
    }
    let site_count = words[0] as usize;
    let root_count = words[1] as usize;
    let mut cursor = 2usize;
    let mut sites = Vec::with_capacity(site_count);
    for _ in 0..site_count {
        if cursor + 4 > words.len() {
            break;
        }
        if let Some(action) = CleanupActionKind::from_u8((words[cursor + 1] & 0x7F) as u8) {
            let raw_f = words[cursor + 1] >> 8;
            let field_index = if raw_f > 0 { Some(raw_f - 1) } else { None };
            sites.push(SummaryCleanupSite {
                body_expr_id: words[cursor],
                guard_root: words[cursor + 1] & 0x80 != 0,
                action,
                field_index,
                local: LocalIdx(words[cursor + 2]),
                payload: words[cursor + 3],
            });
        }
        cursor += 4;
    }
    let mut drop_glue_roots = Vec::with_capacity(root_count);
    for _ in 0..root_count {
        if cursor >= words.len() {
            break;
        }
        drop_glue_roots.push(TermId(words[cursor]));
        cursor += 1;
    }
    SummaryCleanupPlan {
        sites,
        drop_glue_roots,
    }
}

/// Decode cleanup sites from `summary_extra` `[u32]` words.
pub fn decode_cleanup_sites(words: &[u32]) -> Vec<SummaryCleanupSite> {
    decode_cleanup_plan(words).sites
}

/// Encode proven check-elision `BodyIr` `ExprId` indices into a compact `[u32]` bitset.
pub fn encode_flow_elisions(elided_expr_ids: &[u32]) -> Vec<u32> {
    let Some(&max_id) = elided_expr_ids.iter().max() else {
        return Vec::new();
    };
    let word_count = (max_id as usize / 32) + 1;
    let mut words = vec![0u32; word_count];
    for &id in elided_expr_ids {
        words[id as usize / 32] |= 1u32 << (id % 32);
    }
    words
}

/// Query whether `body_expr_id` has a proven check elision in `flow_elisions` bitset words.
#[inline]
pub fn is_flow_check_elided(flow_elisions: &[u32], body_expr_id: u32) -> bool {
    let word_idx = (body_expr_id as usize) / 32;
    let bit = body_expr_id % 32;
    flow_elisions
        .get(word_idx)
        .is_some_and(|&w| ((w >> bit) & 1) != 0)
}

/// Decoded `FnVerificationSummary::param_contracts`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParamContractsSummary {
    pub params: Vec<(PointerParamAttrs, AffineParamDisposition)>,
    pub separated_pairs: Vec<(u16, u16)>,
}

/// Encode `ParamContractsSummary` into `summary_extra` `[u32]` words
/// (100% wire-compatible with `fcu_verify::codec::encode_param_contracts`):
/// `[param_count, sep_count, (param_index | (disp << 16), ptr_attrs_bits)..., ((a << 16) | b)...]`.
pub fn encode_param_contracts(contracts: &ParamContractsSummary) -> Vec<u32> {
    if contracts.params.is_empty() && contracts.separated_pairs.is_empty() {
        return Vec::new();
    }
    let mut out =
        Vec::with_capacity(2 + contracts.params.len() * 2 + contracts.separated_pairs.len());
    out.push(contracts.params.len() as u32);
    out.push(contracts.separated_pairs.len() as u32);
    for (idx, &(attrs, disp)) in contracts.params.iter().enumerate() {
        let w0 = (idx as u32 & 0xFFFF) | ((disp as u32) << 16);
        let w1 = attrs.bits() & 0xFFFF;
        out.push(w0);
        out.push(w1);
    }
    for &(a, b) in &contracts.separated_pairs {
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        out.push(((lo as u32) << 16) | (hi as u32));
    }
    out
}

/// Decode `ParamContractsSummary` from `summary_extra` `[u32]` words
/// (100% wire-compatible with `fcu_verify::codec::decode_param_contracts`).
pub fn decode_param_contracts(words: &[u32]) -> ParamContractsSummary {
    if words.len() < 2 {
        return ParamContractsSummary::default();
    }
    let param_count = words[0] as usize;
    let sep_count = words[1] as usize;
    let mut cursor = 2usize;
    let mut params = Vec::with_capacity(param_count);
    for _ in 0..param_count {
        if cursor + 2 > words.len() {
            break;
        }
        let w0 = words[cursor];
        let w1 = words[cursor + 1];
        let param_idx = (w0 & 0xFFFF) as usize;
        let disp = AffineParamDisposition::from_u8(((w0 >> 16) & 0xFF) as u8)
            .unwrap_or(AffineParamDisposition::Copy);
        let attrs = PointerParamAttrs::from_bits_truncate(w1 & 0xFFFF);
        if param_idx >= params.len() {
            params.resize(
                param_idx + 1,
                (PointerParamAttrs::empty(), AffineParamDisposition::Copy),
            );
        }
        params[param_idx] = (attrs, disp);
        cursor += 2;
    }
    let mut separated_pairs = Vec::with_capacity(sep_count);
    for _ in 0..sep_count {
        if cursor >= words.len() {
            break;
        }
        let w = words[cursor];
        separated_pairs.push(((w >> 16) as u16, (w & 0xFFFF) as u16));
        cursor += 1;
    }
    ParamContractsSummary {
        params,
        separated_pairs,
    }
}

/// Per-callsite certified behavior override from `FnVerificationSummary::callsite_behaviors`
/// (3 `u32` words each).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CallsiteBehaviorEntry {
    pub body_expr_id: u32,
    pub flags: VerifyFlags,
    pub memory_effect: MemoryEffect,
}

pub fn encode_callsite_behaviors(entries: &[CallsiteBehaviorEntry]) -> Vec<u32> {
    let mut out = Vec::with_capacity(entries.len() * 3);
    for e in entries {
        out.push(e.body_expr_id);
        out.push(e.flags.0);
        out.push(e.memory_effect as u32);
    }
    out
}

pub fn decode_callsite_behaviors(words: &[u32]) -> Vec<CallsiteBehaviorEntry> {
    let mut out = Vec::with_capacity(words.len() / 3);
    for chunk in words.chunks_exact(3) {
        // `fcu_verify::codec::CallsiteBehaviorEntry` encodes `[expr_id, CallsiteBehaviorFlags, target_id]`.
        // Never interpret word 2 (`target_id`, a session-local `DeclId`) as `MemoryEffect`; derive
        // `memory_effect` purely from `CallsiteBehaviorFlags::READ_ONLY` (bit 2).
        let memory_effect = if (chunk[1] & (1 << 2)) != 0 {
            MemoryEffect::ReadOnly
        } else {
            MemoryEffect::Unknown
        };
        out.push(CallsiteBehaviorEntry {
            body_expr_id: chunk[0],
            flags: VerifyFlags(chunk[1]),
            memory_effect,
        });
    }
    out
}

/// High bit of `IirOp::CleanupScope`'s extra length word marking a lowering-synthesized
/// temporary cleanup scope (unseen by `fcu_verify::affine_cleanup`, so early exits
/// `Return`/`Break`/`Continue` must flush it in LIFO order).
pub const CLEANUP_SCOPE_SYNTHETIC_BIT: u32 = 0x8000_0000;

/// Mask extracting the drop count from `IirOp::CleanupScope`'s extra length word.
pub const CLEANUP_SCOPE_LEN_MASK: u32 = 0x7fff_ffff;

/// Lowered cleanup site recorded on [`IirUnit`] (bound to concrete `IirId` and `DropGlueRoot`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LoweredCleanupSite {
    pub scope_inst: IirId,
    pub drop_inst: IirId,
    pub action: CleanupActionKind,
    pub local: LocalIdx,
    pub drop_ty: OptTermId,
    pub drop_glue_idx: Option<u32>,
}

// ── Decoded IIR Extra Views ──────────────────────────────────────────────────

/// Decoded match arm inside `IirOp::Match` / `IirOp::ErrorElim` / `IirOp::EffectHandle`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct IirMatchArm {
    pub pattern: body_ir::PatId,
    pub guard: IirId,
    pub body: IirId,
}

/// Decoded closure capture inside `IirOp::Closure`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct IirCapture {
    pub binding: LocalIdx,
    pub ty: TypeRef,
    pub initializer: IirId,
}

/// Decoded algebraic effect handler inside `IirOp::EffectHandle`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IirEffectHandler {
    pub op_decl: DeclId,
    pub op_args: ExtraSlice,
    pub abi: EffectAbi,
    pub is_inline: bool,
    pub fallback: Option<u32>,
    pub signature: TypeRef,
    pub arms: Vec<IirMatchArm>,
}

/// Decoded bit-selection step inside `IirOp::BitUpdate` / `IirOp::BitWritePtr`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IirBitSelection {
    Static {
        start: u32,
        end: u32,
    },
    Index(IirId),
    Window {
        start: IirId,
        end: IirId,
        width: u32,
    },
}

impl IirInstView {
    pub(crate) fn bit_selection_operands(&self) -> impl Iterator<Item = IirId> + '_ {
        let selections: &[IirBitSelection] = match self {
            Self::BitUpdate { selections, .. } | Self::BitWritePtr { selections, .. } => selections,
            _ => &[],
        };
        selections
            .iter()
            .flat_map(|&selection| match selection {
                IirBitSelection::Static { .. } => [None, None],
                IirBitSelection::Index(index) => [Some(index), None],
                IirBitSelection::Window { start, end, .. } => [Some(start), Some(end)],
            })
            .flatten()
    }
}

pub fn encode_iir_bit_selections(extra: &mut Vec<u32>, sels: &[IirBitSelection]) {
    for sel in sels {
        match *sel {
            IirBitSelection::Static { start, end } => extra.extend_from_slice(&[0, start, end]),
            IirBitSelection::Index(idx) => extra.extend_from_slice(&[1, idx.0]),
            IirBitSelection::Window { start, end, width } => {
                extra.extend_from_slice(&[2, start.0, end.0, width])
            }
        }
    }
}

pub fn decode_iir_bit_selections(
    extra: &[u32],
    mut cursor: usize,
    count: usize,
) -> (Vec<IirBitSelection>, usize) {
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        if cursor >= extra.len() {
            break;
        }
        match extra[cursor] {
            0 if cursor + 3 <= extra.len() => {
                out.push(IirBitSelection::Static {
                    start: extra[cursor + 1],
                    end: extra[cursor + 2],
                });
                cursor += 3;
            }
            1 if cursor + 2 <= extra.len() => {
                out.push(IirBitSelection::Index(IirId(extra[cursor + 1])));
                cursor += 2;
            }
            2 if cursor + 4 <= extra.len() => {
                out.push(IirBitSelection::Window {
                    start: IirId(extra[cursor + 1]),
                    end: IirId(extra[cursor + 2]),
                    width: extra[cursor + 3],
                });
                cursor += 4;
            }
            _ => break,
        }
    }
    (out, cursor)
}

/// Helper keeping `BitSelection` & `encode_bit_selections` cleanly referenced.
pub fn convert_bit_selection(
    sel: BitSelection,
    mut map_expr: impl FnMut(body_ir::ExprId) -> IirId,
) -> IirBitSelection {
    match sel {
        BitSelection::Static { start, end } => IirBitSelection::Static { start, end },
        BitSelection::Index(e) => IirBitSelection::Index(map_expr(e)),
        BitSelection::Window { start, end, width } => IirBitSelection::Window {
            start: map_expr(start),
            end: map_expr(end),
            width,
        },
    }
}

/// Structured decoded view of an instruction's operands in [`IirUnit`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IirInstView {
    Unit,
    LitBool(bool),
    LitChar(char),
    LitF16(u16),
    LitBf16(u16),
    LitF32(u32),
    LitF64(u64),
    LitI64(i64),
    LitU64(u64),
    LitStr(SymId),
    LitSym(SymId),
    LitConstTerm(TermId),
    Local(LocalIdx),
    FnRef {
        callee_idx: u32,
    },
    StaticAddr(DeclId),
    ConstAddr {
        decl: DeclId,
        value: IirId,
    },
    Block {
        stmts: SmallVec<[IirId; 8]>,
        result: IirId,
    },
    Let {
        binding: LocalIdx,
        value: IirId,
    },
    LetPattern {
        pattern: body_ir::PatId,
        value: IirId,
        guard: IirId,
        otherwise: IirId,
        drop_wilds: bool,
    },
    AssignLocal {
        root: LocalIdx,
        value: IirId,
    },
    AssignPlace {
        root: LocalIdx,
        fields: SmallVec<[PlaceField; 4]>,
        value: IirId,
    },
    If {
        cond: IirId,
        then_br: IirId,
        else_br: IirId,
    },
    Match {
        value: IirId,
        match_plan: MatchPlanIdx,
        arms: Vec<IirMatchArm>,
    },
    Loop {
        label: LocalIdx,
        body: IirId,
    },
    Break(LocalIdx),
    Continue(LocalIdx),
    Return(IirId),
    Discard(IirId),
    UnsafeScope(IirId),
    CallDirect {
        callee_idx: u32,
        args: SmallVec<[IirId; 8]>,
        env_args: SmallVec<[IirId; 2]>,
        callsite_behavior_idx: Option<u32>,
    },
    CallIndirect {
        callee: IirId,
        args: SmallVec<[IirId; 8]>,
        env_args: SmallVec<[IirId; 2]>,
        callsite_behavior_idx: Option<u32>,
    },
    Intrinsic {
        family: DeclId,
        variant: u32,
        binding: Option<IntrinsicBinding>,
        inputs: SmallVec<[IirId; 4]>,
    },
    DynCast {
        value: IirId,
        vtable_idx: u32,
        by_pointer: bool,
        env_args: SmallVec<[IirId; 2]>,
        method_callees: SmallVec<[u32; 8]>,
        drop_glue_idx: Option<u32>,
    },
    DynCall {
        receiver: IirId,
        interface: DeclId,
        member: DeclId,
        by_value_receiver: bool,
        args: SmallVec<[IirId; 8]>,
    },
    Tuple(SmallVec<[IirId; 4]>),
    Array(SmallVec<[IirId; 4]>),
    Record {
        decl: DeclId,
        fields: SmallVec<[IirId; 4]>,
    },
    AnonRecord(SmallVec<[IirId; 4]>),
    VariantUnit {
        decl: DeclId,
        index: u32,
    },
    Variant {
        decl: DeclId,
        index: u32,
        fields: SmallVec<[IirId; 4]>,
    },
    UnionInit {
        decl: DeclId,
        field_index: u32,
        value: IirId,
    },
    Field {
        value: IirId,
        decl: OptDeclId,
        index: u32,
    },
    AnonField {
        value: IirId,
        index: u32,
    },
    Closure {
        body: IirId,
        params: SmallVec<[LocalIdx; 4]>,
        captures: Vec<IirCapture>,
        is_oneshot: bool,
    },
    IntNeg(IirId),
    IntBinary {
        op: IntegerOp,
        left: IirId,
        right: IirId,
    },
    FloatNeg(IirId),
    FloatBinary {
        op: FloatOp,
        left: IirId,
        right: IirId,
    },
    ScalarCmp {
        op: ScalarCmpOp,
        left: IirId,
        right: IirId,
    },
    BitEq(IirId, IirId),
    Not(IirId),
    And(IirId, IirId),
    Or(IirId, IirId),
    UnaryConv {
        op: UnaryConvOp,
        operand: IirId,
    },
    BitIndex(IirId, IirId),
    BitConcat(IirId, IirId),
    BitSlice {
        value: IirId,
        start: u32,
        end: u32,
    },
    BitWindow {
        value: IirId,
        start: IirId,
        end: IirId,
    },
    BitAssign {
        root: LocalIdx,
        fields: SmallVec<[PlaceField; 2]>,
        storage_type: TypeRef,
        start: u32,
        end: u32,
        value: IirId,
    },
    BitUpdate {
        root: LocalIdx,
        fields: SmallVec<[PlaceField; 2]>,
        storage_type: TypeRef,
        selections: Vec<IirBitSelection>,
        value: IirId,
    },
    BitWritePtr {
        pointer: IirId,
        selections: Vec<IirBitSelection>,
        value: IirId,
    },
    AddressOf(IirId),
    ReadPtr(IirId),
    WritePtr {
        pointer: IirId,
        value: IirId,
    },
    PtrField {
        pointer: IirId,
        decl: OptDeclId,
        index: u32,
    },
    PtrAnonField {
        pointer: IirId,
        index: u32,
    },
    OptionalPresent(IirId),
    OptionalAbsent,
    ErrorWrap {
        conversion: ErrorConversion,
        value: IirId,
    },
    ErrorElim {
        value: IirId,
        match_plan: MatchPlanIdx,
        arms: Vec<IirMatchArm>,
    },
    EffectComputation {
        body: IirId,
        effects: SmallVec<[(DeclId, ExtraSlice); 2]>,
    },
    EffectRun {
        computation: IirId,
        slots: SmallVec<[u32; 4]>,
    },
    EffectRequest {
        op_decl: DeclId,
        op_args: ExtraSlice,
        abi: EffectAbi,
        allowed_index: u32,
        signature: TypeRef,
        args: SmallVec<[IirId; 4]>,
    },
    EffectHandle {
        computation: IirId,
        handlers: Vec<IirEffectHandler>,
        outer: SmallVec<[(DeclId, ExtraSlice); 2]>,
    },
    EffectResume(IirId),
    CleanupScope {
        body: IirId,
        drops: SmallVec<[IirId; 4]>,
        synthetic: bool,
    },
    DropCall {
        local: LocalIdx,
        action: CleanupActionKind,
        drop_ty: TermId,
        drop_glue_idx: u32,
    },
    DropCallPtr {
        ptr: IirId,
        action: CleanupActionKind,
        drop_ty: TermId,
        drop_glue_idx: u32,
    },
    PtrElem {
        pointer: IirId,
        index: IirId,
    },
    EnumVariantIndex {
        pointer: IirId,
    },
    DropTraitObject {
        local: LocalIdx,
        interface: DeclId,
    },
    RuntimeCheck {
        condition: IirId,
    },
    AbortOom,
}

// ── Self-Contained Per-MonoKey IirUnit (Zero iir::Package!) ──────────────────

/// Concrete, verified high-level IR for ONE monomorphized function (`04-downstream-no-package.md` §3.1).
///
/// Replaces monolithic `iir::Package`: every reachable specialization is lowered, validated,
/// content-hashed, and dispatched to a CGU independently.
#[derive(Clone, Debug)]
pub struct IirUnit {
    pub key: MonoKey,
    pub physical_key: PhysicalCodegenKey,
    /// Owning package/module for deterministic module-scoped CGU partitioning.
    pub owner_pkg: PackageId,
    pub owner_module: ModuleId,
    /// Deterministic cross-thread mangled symbol name.
    pub symbol: String,
    /// Full FL3 contract retained for collision detection. Process entry wrappers use zero.
    pub link_digest: [u8; 32],
    /// 256-bit deterministic SHA-256 content hash over canonical unit contents,
    /// types, behavior attrs, callees, vtables, and statics.
    pub content_hash: [u8; 32],
    /// 128-bit external ABI & certified behavior hash used by caller CGU cache keys.
    pub abi_signature_hash: [u8; 16],

    // ── Concrete Completed ABI Signature ─────────────────────────────────────
    pub params: Vec<IirParam>,
    pub env_params: Vec<IirEnvParam>,
    pub return_ty: TypeRef,
    pub error_row: TermId,
    pub effect_row: TermId,
    pub env_delivery_plan: RuntimeEnvDeliveryPlan,

    // ── Certified Behavior & Link Attrs (directly from FnVerificationSummary) ─
    pub behavior: BehaviorAttributes,
    pub separated_params: Vec<(u16, u16)>,
    pub callsite_behaviors: Vec<CallsiteBehaviorEntry>,
    pub link_attrs: FunctionLinkAttrs,
    pub cleanup_sites: Vec<LoweredCleanupSite>,

    // ── Flat SoA Instruction Stream ──────────────────────────────────────────
    pub ops: Vec<RawIirOp>,
    pub data: Vec<u64>,
    pub tys: Vec<TypeRef>,
    pub extra: Vec<u32>,
    pub spans: Vec<SourceRange>,
    pub locals: Vec<IirLocalMeta>,
    pub patterns: PatternStore,
    pub pat_exprs: Vec<(body_ir::PatId, IirId)>,
    pub match_plans: Vec<CompactMatchPlan>,
    pub root: IirId,

    // ── Outgoing Transitive Codegen Dependencies ─────────────────────────────
    pub callees: Vec<MonoKey>,
    /// Concrete `effect_row` for each entry in `callees` (populated after monomorphization
    /// for Evidence Passing ABI; defaults to `TermId::EMPTY_ROW` when empty/unpopulated).
    pub callee_effect_rows: Vec<TermId>,
    /// Whether each entry in `callees` receives the trailing hidden Zero-TLS execution
    /// context `ptr %ctx` parameter (`unit_takes_exec_ctx`).
    pub callee_takes_exec_ctx: Vec<bool>,
    pub drop_glues: Vec<DropGlueRoot>,
    pub vtables: Vec<DynVtableKey>,
    pub nominals: Vec<TermId>,
    pub statics: Vec<DeclId>,
}

impl IirUnit {
    #[inline]
    pub fn inst_count(&self) -> usize {
        self.ops.len()
    }

    #[inline]
    pub fn op(&self, id: IirId) -> Option<IirOp> {
        self.ops.get(id.index()).copied().and_then(IirOp::from_raw)
    }

    #[inline]
    pub fn ty(&self, id: IirId) -> TypeRef {
        self.tys[id.index()]
    }

    #[inline]
    pub fn span(&self, id: IirId) -> SourceRange {
        self.spans[id.index()]
    }

    #[inline]
    pub fn inst(&self, id: IirId) -> Option<IirInst> {
        let idx = id.index();
        let op = IirOp::from_raw(*self.ops.get(idx)?)?;
        Some(IirInst {
            id,
            op,
            data: self.data[idx],
            ty: self.tys[idx],
            span: self.spans[idx],
        })
    }

    /// Push a raw instruction into the SoA columns and return its [`IirId`].
    pub fn push_inst(&mut self, op: IirOp, data: u64, ty: TypeRef, span: SourceRange) -> IirId {
        let id = IirId::from_usize(self.ops.len());
        self.ops.push(op.raw());
        self.data.push(data);
        self.tys.push(ty);
        self.spans.push(span);
        id
    }

    /// Returns `true` if `self.effect_row` includes any capturing effect operation
    /// (an effect operation whose signature carries a trailing `builtin.Continuation`
    /// catch parameter).
    pub fn effect_row_may_capture(&self, fcu: &Fcu) -> bool {
        effect_operations(fcu, self.effect_row).any(|op| effect_decl_is_capturing(fcu, op.decl))
    }

    /// Returns `true` if `self` may execute or propagate a `Direct`/`Async` effect
    /// whose handler might abort via an early `return` out of the enclosing scope.
    /// Pure functions and `DirectPassing`-only units return `false`.
    pub fn may_direct_effect_abort(&self, fcu: &Fcu) -> bool {
        if effect_operations(fcu, self.effect_row).any(|op| {
            matches!(
                effect_decl_abi(fcu, op.decl),
                EffectAbi::Direct | EffectAbi::Async
            )
        }) {
            return true;
        }
        for i in 0..self.ops.len() {
            if IirOp::from_raw(self.ops[i]) == Some(IirOp::EffectRequest) {
                if let Some(IirInstView::EffectRequest {
                    abi: EffectAbi::Direct | EffectAbi::Async,
                    ..
                }) = self.inst_view(IirId(i as u32))
                {
                    return true;
                }
            }
        }
        for &row in &self.callee_effect_rows {
            if effect_operations(fcu, row).any(|op| {
                matches!(
                    effect_decl_abi(fcu, op.decl),
                    EffectAbi::Direct | EffectAbi::Async
                )
            }) {
                return true;
            }
        }
        false
    }

    /// Returns `true` iff this unit requires the pooled-stack delimited continuation
    /// runtime (`EffectAbi::Capturing` requests/handlers, capturing effect row
    /// propagation, or `builtin.Continuation` intrinsics).
    ///
    /// Strictly `false` for pure functions, error-result functions, and `Direct` /
    /// `DirectPassing` effect handlers so zero-overhead effects never link or touch
    /// the pooled-stack runtime.
    pub fn uses_capturing_continuations(&self, fcu: &Fcu) -> bool {
        if self.behavior.has_non_direct_effect()
            || self.effect_row_may_capture(fcu)
            || unit_takes_exec_ctx(fcu, self)
            || self.callee_takes_exec_ctx.iter().any(|&b| b)
        {
            return true;
        }
        for i in 0..self.ops.len() {
            let Some(op) = IirOp::from_raw(self.ops[i]) else {
                continue;
            };
            match op {
                IirOp::EffectRequest => {
                    if let Some(IirInstView::EffectRequest {
                        abi: EffectAbi::Capturing | EffectAbi::Async,
                        ..
                    }) = self.inst_view(IirId(i as u32))
                    {
                        return true;
                    }
                }
                IirOp::EffectHandle => {
                    if let Some(IirInstView::EffectHandle { handlers, .. }) =
                        self.inst_view(IirId(i as u32))
                    {
                        if handlers
                            .iter()
                            .any(|h| matches!(h.abi, EffectAbi::Capturing | EffectAbi::Async))
                        {
                            return true;
                        }
                    }
                }
                IirOp::CallIndirect => {
                    if let Some(IirInstView::CallIndirect { callee, .. }) =
                        self.inst_view(IirId(i as u32))
                        && let Some(ty) = self.tys.get(callee.index())
                        && callable_type_takes_exec_ctx(
                            fcu,
                            ty.core,
                            callable_effect_row(fcu, ty.core),
                        )
                    {
                        return true;
                    }
                }
                IirOp::DynCall => {
                    if let Some(IirInstView::DynCall {
                        receiver, member, ..
                    }) = self.inst_view(IirId(i as u32))
                    {
                        let recv_ty = self
                            .tys
                            .get(receiver.index())
                            .map_or(TermId::ANY_TYPE, |t| t.core);
                        let iface_args = trait_object_interface_args(fcu, recv_ty);
                        let (_, takes_ctx) = trait_method_effect_abi(fcu, member, &iface_args);
                        if takes_ctx {
                            return true;
                        }
                    }
                }
                IirOp::Intrinsic => {
                    if let Some(IirInstView::Intrinsic {
                        family, variant, ..
                    }) = self.inst_view(IirId(i as u32))
                    {
                        let fam_is_cont = (fcu
                            .decls
                            .meta(family)
                            .is_some_and(|m| crate::lower::is_builtin_package(fcu, m.pkg))
                            && matches!(
                                fcu.cold_meta.decl_path(family).as_deref(),
                                Some("builtin.Continuation")
                            ))
                            || (family == DeclId(0x4249_4C54)
                                && matches!(
                                    fcu.pool.try_sym_str(fcu::SymId(variant)),
                                    Some("stack_pool_enter" | "stack_pool_exit")
                                ));
                        if fam_is_cont {
                            return true;
                        }
                        if let Some(vname) = fcu.pool.try_sym_str(SymId(variant)) {
                            if matches!(
                                vname,
                                "resume_raw" | "abort_raw" | "crosses_c_frame" | "origin_thread_id"
                            ) {
                                return true;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        false
    }

    pub fn uses_ev_ctx_intrinsics(&self, fcu: &Fcu) -> bool {
        for raw_idx in 0..self.ops.len() {
            let id = IirId(raw_idx as u32);
            if let Some(IirInstView::Intrinsic { variant, .. }) = self.inst_view(id)
                && let Some(vname) = fcu.pool.try_sym_str(SymId(variant))
            {
                if intrinsic_requires_exec_ctx(vname) {
                    return true;
                }
            }
        }
        false
    }

    /// Decode instruction `id` into a structured [`IirInstView`].
    pub fn inst_view(&self, id: IirId) -> Option<IirInstView> {
        let idx = id.index();
        let op = IirOp::from_raw(*self.ops.get(idx)?)?;
        let data = *self.data.get(idx)?;
        let extra = &self.extra;

        let view = match op {
            IirOp::Unit => IirInstView::Unit,
            IirOp::LitBool => IirInstView::LitBool(data != 0),
            IirOp::LitChar => IirInstView::LitChar(char::from_u32(data as u32)?),
            IirOp::LitF16 => IirInstView::LitF16(data as u16),
            IirOp::LitBf16 => IirInstView::LitBf16(data as u16),
            IirOp::LitF32 => IirInstView::LitF32(data as u32),
            IirOp::LitF64 => IirInstView::LitF64(data),
            IirOp::LitI64 => IirInstView::LitI64(data as i64),
            IirOp::LitU64 => IirInstView::LitU64(data),
            IirOp::LitStr => IirInstView::LitStr(SymId(data as u32)),
            IirOp::LitSym => IirInstView::LitSym(SymId(data as u32)),
            IirOp::LitConstTerm => IirInstView::LitConstTerm(TermId(data as u32)),
            IirOp::Local => IirInstView::Local(LocalIdx(data as u32)),
            IirOp::FnRef => IirInstView::FnRef {
                callee_idx: data as u32,
            },
            IirOp::StaticAddr => IirInstView::StaticAddr(DeclId(data as u32)),
            IirOp::ConstAddr => {
                let (decl, val) = unpack2(data);
                IirInstView::ConstAddr {
                    decl: DeclId(decl),
                    value: IirId(val),
                }
            }
            IirOp::Block => {
                let (res, idx) = unpack2(data);
                let b = idx as usize;
                let len = *extra.get(b)? as usize;
                let stmts = extra
                    .get(b + 1..b + 1 + len)?
                    .iter()
                    .copied()
                    .map(IirId)
                    .collect();
                IirInstView::Block {
                    stmts,
                    result: IirId(res),
                }
            }
            IirOp::Let => {
                let (binding, value) = unpack2(data);
                IirInstView::Let {
                    binding: LocalIdx(binding),
                    value: IirId(value),
                }
            }
            IirOp::LetPattern => {
                let (pat, idx) = unpack2(data);
                let b = idx as usize;
                let s = extra.get(b..b + 4)?;
                IirInstView::LetPattern {
                    pattern: body_ir::PatId(pat),
                    value: IirId(s[0]),
                    guard: IirId(s[1]),
                    otherwise: IirId(s[2]),
                    drop_wilds: s[3] != 0,
                }
            }
            IirOp::AssignLocal => {
                let (root, value) = unpack2(data);
                IirInstView::AssignLocal {
                    root: LocalIdx(root),
                    value: IirId(value),
                }
            }
            IirOp::AssignPlace => {
                let (value, idx) = unpack2(data);
                let b = idx as usize;
                let root = LocalIdx(*extra.get(b)?);
                let flen = *extra.get(b + 1)? as usize;
                let fields = extra
                    .get(b + 2..b + 2 + flen * 2)?
                    .chunks_exact(2)
                    .map(|w| PlaceField {
                        owner: body_ir::FieldOwner::from_raw(w[0]),
                        index: w[1],
                    })
                    .collect();
                IirInstView::AssignPlace {
                    root,
                    fields,
                    value: IirId(value),
                }
            }
            IirOp::If => {
                let (cond, idx) = unpack2(data);
                let b = idx as usize;
                let s = extra.get(b..b + 2)?;
                IirInstView::If {
                    cond: IirId(cond),
                    then_br: IirId(s[0]),
                    else_br: IirId(s[1]),
                }
            }
            IirOp::Match | IirOp::ErrorElim => {
                let (val, idx) = unpack2(data);
                let b = idx as usize;
                let mp = MatchPlanIdx(*extra.get(b)?);
                let alen = *extra.get(b + 1)? as usize;
                let arms = extra
                    .get(b + 2..b + 2 + alen * 3)?
                    .chunks_exact(3)
                    .map(|w| IirMatchArm {
                        pattern: body_ir::PatId(w[0]),
                        guard: IirId(w[1]),
                        body: IirId(w[2]),
                    })
                    .collect();
                if op == IirOp::ErrorElim {
                    IirInstView::ErrorElim {
                        value: IirId(val),
                        match_plan: mp,
                        arms,
                    }
                } else {
                    IirInstView::Match {
                        value: IirId(val),
                        match_plan: mp,
                        arms,
                    }
                }
            }
            IirOp::Loop => {
                let (label, body) = unpack2(data);
                IirInstView::Loop {
                    label: LocalIdx(label),
                    body: IirId(body),
                }
            }
            IirOp::Break => IirInstView::Break(LocalIdx(data as u32)),
            IirOp::Continue => IirInstView::Continue(LocalIdx(data as u32)),
            IirOp::Return => IirInstView::Return(IirId(data as u32)),
            IirOp::Discard => IirInstView::Discard(IirId(data as u32)),
            IirOp::UnsafeScope => IirInstView::UnsafeScope(IirId(data as u32)),
            IirOp::CallDirect | IirOp::CallIndirect => {
                let (target, idx) = unpack2(data);
                let b = idx as usize;
                let alen = *extra.get(b)? as usize;
                let elen = *extra.get(b + 1)? as usize;
                let cs_raw = *extra.get(b + 2)?;
                let cs_idx = (cs_raw != u32::MAX).then_some(cs_raw);
                let a_start = b + 3;
                let e_start = a_start + alen;
                let args = extra
                    .get(a_start..e_start)?
                    .iter()
                    .copied()
                    .map(IirId)
                    .collect();
                let env_args = extra
                    .get(e_start..e_start + elen)?
                    .iter()
                    .copied()
                    .map(IirId)
                    .collect();
                if op == IirOp::CallDirect {
                    IirInstView::CallDirect {
                        callee_idx: target,
                        args,
                        env_args,
                        callsite_behavior_idx: cs_idx,
                    }
                } else {
                    IirInstView::CallIndirect {
                        callee: IirId(target),
                        args,
                        env_args,
                        callsite_behavior_idx: cs_idx,
                    }
                }
            }
            IirOp::Intrinsic => {
                let (flags, op_id, idx) = unpack_flags24(data);
                let b = idx as usize;
                let family = DeclId(*extra.get(b)?);
                let variant = *extra.get(b + 1)?;
                let sig_term_raw = *extra.get(b + 2)?;
                let ilen = *extra.get(b + 3)? as usize;
                let inputs = extra
                    .get(b + 4..b + 4 + ilen)?
                    .iter()
                    .copied()
                    .map(IirId)
                    .collect();
                let binding = if (flags & 1) != 0 {
                    let comptime = (flags & 2) != 0;
                    let sig_kind = body_ir::IntrinsicSigKind::from_u8((flags >> 2) & 0x3)
                        .unwrap_or(body_ir::IntrinsicSigKind::Concrete);
                    Some(IntrinsicBinding {
                        comptime,
                        operation_id: op_id,
                        sig_kind,
                        sig_term: TermId(sig_term_raw),
                    })
                } else {
                    None
                };
                IirInstView::Intrinsic {
                    family,
                    variant,
                    binding,
                    inputs,
                }
            }
            IirOp::DynCast => {
                let (val, idx) = unpack2(data);
                let b = idx as usize;
                let vtable_idx = *extra.get(b)?;
                let by_pointer = *extra.get(b + 1)? != 0;
                let elen = *extra.get(b + 2)? as usize;
                let env_end = b + 3 + elen;
                let env_args = extra
                    .get(b + 3..env_end)?
                    .iter()
                    .copied()
                    .map(IirId)
                    .collect();
                let mlen = *extra.get(env_end)? as usize;
                let m_start = env_end + 1;
                let m_end = m_start + mlen;
                let method_callees = extra.get(m_start..m_end)?.iter().copied().collect();
                let drop_raw = *extra.get(m_end)?;
                let drop_glue_idx = drop_raw.checked_sub(1);
                IirInstView::DynCast {
                    value: IirId(val),
                    vtable_idx,
                    by_pointer,
                    env_args,
                    method_callees,
                    drop_glue_idx,
                }
            }
            IirOp::DynCall => {
                let (recv, idx) = unpack2(data);
                let b = idx as usize;
                let interface = DeclId(*extra.get(b)?);
                let member = DeclId(*extra.get(b + 1)?);
                let by_value_receiver = *extra.get(b + 2)? != 0;
                let alen = *extra.get(b + 3)? as usize;
                let args = extra
                    .get(b + 4..b + 4 + alen)?
                    .iter()
                    .copied()
                    .map(IirId)
                    .collect();
                IirInstView::DynCall {
                    receiver: IirId(recv),
                    interface,
                    member,
                    by_value_receiver,
                    args,
                }
            }
            IirOp::Tuple | IirOp::Array | IirOp::AnonRecord => {
                let (len, idx) = unpack2(data);
                let b = idx as usize;
                let items = extra
                    .get(b..b + len as usize)?
                    .iter()
                    .copied()
                    .map(IirId)
                    .collect();
                match op {
                    IirOp::Tuple => IirInstView::Tuple(items),
                    IirOp::Array => IirInstView::Array(items),
                    _ => IirInstView::AnonRecord(items),
                }
            }
            IirOp::Record => {
                let (decl, idx) = unpack2(data);
                let b = idx as usize;
                let len = *extra.get(b)? as usize;
                let fields = extra
                    .get(b + 1..b + 1 + len)?
                    .iter()
                    .copied()
                    .map(IirId)
                    .collect();
                IirInstView::Record {
                    decl: DeclId(decl),
                    fields,
                }
            }
            IirOp::VariantUnit => {
                let (decl, index) = unpack2(data);
                IirInstView::VariantUnit {
                    decl: DeclId(decl),
                    index,
                }
            }
            IirOp::Variant => {
                let (decl, idx) = unpack2(data);
                let b = idx as usize;
                let index = *extra.get(b)?;
                let len = *extra.get(b + 1)? as usize;
                let fields = extra
                    .get(b + 2..b + 2 + len)?
                    .iter()
                    .copied()
                    .map(IirId)
                    .collect();
                IirInstView::Variant {
                    decl: DeclId(decl),
                    index,
                    fields,
                }
            }
            IirOp::UnionInit => {
                let (decl, idx) = unpack2(data);
                let b = idx as usize;
                let field_index = *extra.get(b)?;
                let value = IirId(*extra.get(b + 1)?);
                IirInstView::UnionInit {
                    decl: DeclId(decl),
                    field_index,
                    value,
                }
            }
            IirOp::Field => {
                let (val, idx) = unpack2(data);
                let b = idx as usize;
                IirInstView::Field {
                    value: IirId(val),
                    decl: OptDeclId(*extra.get(b)?),
                    index: *extra.get(b + 1)?,
                }
            }
            IirOp::AnonField => {
                let (val, index) = unpack2(data);
                IirInstView::AnonField {
                    value: IirId(val),
                    index,
                }
            }
            IirOp::Closure => {
                let (body, idx) = unpack2(data);
                let b = idx as usize;
                let plen = *extra.get(b)? as usize;
                let raw_clen = *extra.get(b + 1)?;
                let is_oneshot = (raw_clen & (1u32 << 31)) != 0;
                let clen = (raw_clen & !(1u32 << 31)) as usize;
                let p_start = b + 2;
                let c_start = p_start + plen;
                let params = extra
                    .get(p_start..c_start)?
                    .iter()
                    .copied()
                    .map(LocalIdx)
                    .collect();
                let captures = extra
                    .get(c_start..c_start + clen * 4)?
                    .chunks_exact(4)
                    .map(|w| IirCapture {
                        binding: LocalIdx(w[0]),
                        ty: TypeRef {
                            core: TermId(w[1]),
                            env: RuntimeEnvId(w[2]),
                        },
                        initializer: IirId(w[3]),
                    })
                    .collect();
                IirInstView::Closure {
                    body: IirId(body),
                    params,
                    captures,
                    is_oneshot,
                }
            }
            IirOp::IntNeg => IirInstView::IntNeg(IirId(data as u32)),
            IirOp::IntBinary => {
                let (sub, idx) = unpack_sub(data);
                let b = idx as usize;
                let op = IntegerOp::from_discriminant(sub)?;
                IirInstView::IntBinary {
                    op,
                    left: IirId(*extra.get(b)?),
                    right: IirId(*extra.get(b + 1)?),
                }
            }
            IirOp::FloatNeg => IirInstView::FloatNeg(IirId(data as u32)),
            IirOp::FloatBinary => {
                let (sub, idx) = unpack_sub(data);
                let b = idx as usize;
                let op = FloatOp::from_raw_op(body_ir::RawOp(body_ir::RawOp::FLOAT_ADD.0 + sub))?;
                IirInstView::FloatBinary {
                    op,
                    left: IirId(*extra.get(b)?),
                    right: IirId(*extra.get(b + 1)?),
                }
            }
            IirOp::ScalarCmp => {
                let (sub, idx) = unpack_sub(data);
                let b = idx as usize;
                let op = ScalarCmpOp::from_u8(sub)?;
                IirInstView::ScalarCmp {
                    op,
                    left: IirId(*extra.get(b)?),
                    right: IirId(*extra.get(b + 1)?),
                }
            }
            IirOp::BitEq => {
                let (l, r) = unpack2(data);
                IirInstView::BitEq(IirId(l), IirId(r))
            }
            IirOp::Not => IirInstView::Not(IirId(data as u32)),
            IirOp::And => {
                let (l, r) = unpack2(data);
                IirInstView::And(IirId(l), IirId(r))
            }
            IirOp::Or => {
                let (l, r) = unpack2(data);
                IirInstView::Or(IirId(l), IirId(r))
            }
            IirOp::UnaryConv => {
                let (sub, operand) = unpack_sub(data);
                IirInstView::UnaryConv {
                    op: UnaryConvOp::from_u8(sub)?,
                    operand: IirId(operand),
                }
            }
            IirOp::BitIndex => {
                let (val, idx) = unpack2(data);
                IirInstView::BitIndex(IirId(val), IirId(idx))
            }
            IirOp::BitConcat => {
                let (l, r) = unpack2(data);
                IirInstView::BitConcat(IirId(l), IirId(r))
            }
            IirOp::BitSlice => {
                let (val, idx) = unpack2(data);
                let b = idx as usize;
                IirInstView::BitSlice {
                    value: IirId(val),
                    start: *extra.get(b)?,
                    end: *extra.get(b + 1)?,
                }
            }
            IirOp::BitWindow => {
                let (val, idx) = unpack2(data);
                let b = idx as usize;
                IirInstView::BitWindow {
                    value: IirId(val),
                    start: IirId(*extra.get(b)?),
                    end: IirId(*extra.get(b + 1)?),
                }
            }
            IirOp::BitAssign => {
                let (val, idx) = unpack2(data);
                let b = idx as usize;
                let storage_type = TypeRef {
                    core: TermId(*extra.get(b)?),
                    env: RuntimeEnvId(*extra.get(b + 1)?),
                };
                let start = *extra.get(b + 2)?;
                let end = *extra.get(b + 3)?;
                let root = LocalIdx(*extra.get(b + 4)?);
                let flen = *extra.get(b + 5)? as usize;
                let fields = extra
                    .get(b + 6..b + 6 + flen * 2)?
                    .chunks_exact(2)
                    .map(|w| PlaceField {
                        owner: body_ir::FieldOwner::from_raw(w[0]),
                        index: w[1],
                    })
                    .collect();
                IirInstView::BitAssign {
                    root,
                    fields,
                    storage_type,
                    start,
                    end,
                    value: IirId(val),
                }
            }
            IirOp::BitUpdate => {
                let (val, idx) = unpack2(data);
                let b = idx as usize;
                let storage_type = TypeRef {
                    core: TermId(*extra.get(b)?),
                    env: RuntimeEnvId(*extra.get(b + 1)?),
                };
                let root = LocalIdx(*extra.get(b + 2)?);
                let flen = *extra.get(b + 3)? as usize;
                let slen = *extra.get(b + 4)? as usize;
                let f_start = b + 5;
                let s_start = f_start + flen * 2;
                let fields = extra
                    .get(f_start..s_start)?
                    .chunks_exact(2)
                    .map(|w| PlaceField {
                        owner: body_ir::FieldOwner::from_raw(w[0]),
                        index: w[1],
                    })
                    .collect();
                let (selections, _) = decode_iir_bit_selections(extra, s_start, slen);
                IirInstView::BitUpdate {
                    root,
                    fields,
                    storage_type,
                    selections,
                    value: IirId(val),
                }
            }
            IirOp::BitWritePtr => {
                let (ptr, idx) = unpack2(data);
                let b = idx as usize;
                let value = IirId(*extra.get(b)?);
                let slen = *extra.get(b + 1)? as usize;
                let (selections, _) = decode_iir_bit_selections(extra, b + 2, slen);
                IirInstView::BitWritePtr {
                    pointer: IirId(ptr),
                    selections,
                    value,
                }
            }
            IirOp::AddressOf => IirInstView::AddressOf(IirId(data as u32)),
            IirOp::ReadPtr => IirInstView::ReadPtr(IirId(data as u32)),
            IirOp::WritePtr => {
                let (ptr, val) = unpack2(data);
                IirInstView::WritePtr {
                    pointer: IirId(ptr),
                    value: IirId(val),
                }
            }
            IirOp::PtrField => {
                let (ptr, idx) = unpack2(data);
                let b = idx as usize;
                IirInstView::PtrField {
                    pointer: IirId(ptr),
                    decl: OptDeclId(*extra.get(b)?),
                    index: *extra.get(b + 1)?,
                }
            }
            IirOp::PtrAnonField => {
                let (ptr, index) = unpack2(data);
                IirInstView::PtrAnonField {
                    pointer: IirId(ptr),
                    index,
                }
            }
            IirOp::OptionalPresent => IirInstView::OptionalPresent(IirId(data as u32)),
            IirOp::OptionalAbsent => IirInstView::OptionalAbsent,
            IirOp::ErrorWrap => {
                let (sub, val) = unpack_sub(data);
                IirInstView::ErrorWrap {
                    conversion: ErrorConversion::from_u8(sub)?,
                    value: IirId(val),
                }
            }
            IirOp::EffectComputation => {
                let (body, idx) = unpack2(data);
                let b = idx as usize;
                let len = *extra.get(b)? as usize;
                let effects = extra
                    .get(b + 1..b + 1 + len * 3)?
                    .chunks_exact(3)
                    .map(|w| (DeclId(w[0]), ExtraSlice::new(w[1], w[2])))
                    .collect();
                IirInstView::EffectComputation {
                    body: IirId(body),
                    effects,
                }
            }
            IirOp::EffectRun => {
                let (comp, idx) = unpack2(data);
                let b = idx as usize;
                let len = *extra.get(b)? as usize;
                let slots = extra.get(b + 1..b + 1 + len)?.iter().copied().collect();
                IirInstView::EffectRun {
                    computation: IirId(comp),
                    slots,
                }
            }
            IirOp::EffectRequest => {
                let (abi_raw, allowed_index, idx) = unpack_flags24(data);
                let abi = EffectAbi::from_u8(abi_raw)?;
                let b = idx as usize;
                let op_decl = DeclId(*extra.get(b)?);
                let op_args = ExtraSlice::new(*extra.get(b + 1)?, *extra.get(b + 2)?);
                let signature = TypeRef {
                    core: TermId(*extra.get(b + 3)?),
                    env: RuntimeEnvId(*extra.get(b + 4)?),
                };
                let alen = *extra.get(b + 5)? as usize;
                let args = extra
                    .get(b + 6..b + 6 + alen)?
                    .iter()
                    .copied()
                    .map(IirId)
                    .collect();
                IirInstView::EffectRequest {
                    op_decl,
                    op_args,
                    abi,
                    allowed_index,
                    signature,
                    args,
                }
            }
            IirOp::EffectHandle => {
                let (comp, idx) = unpack2(data);
                let b = idx as usize;
                let hlen = *extra.get(b)? as usize;
                let olen = *extra.get(b + 1)? as usize;
                let h_offs = extra.get(b + 2..b + 2 + hlen)?;
                let mut handlers = Vec::with_capacity(hlen);
                for &off in h_offs {
                    let hb = off as usize;
                    let op_decl = DeclId(*extra.get(hb)?);
                    let op_args = ExtraSlice::new(*extra.get(hb + 1)?, *extra.get(hb + 2)?);
                    let abi_word = *extra.get(hb + 3)?;
                    let abi = EffectAbi::from_u8((abi_word & 0xFF) as u8)?;
                    let is_inline = (abi_word & (1 << 8)) != 0;
                    let fb_raw = *extra.get(hb + 4)?;
                    let fallback = (fb_raw != u32::MAX).then_some(fb_raw);
                    let signature = TypeRef {
                        core: TermId(*extra.get(hb + 5)?),
                        env: RuntimeEnvId(*extra.get(hb + 6)?),
                    };
                    let alen = *extra.get(hb + 7)? as usize;
                    let arms = extra
                        .get(hb + 8..hb + 8 + alen * 3)?
                        .chunks_exact(3)
                        .map(|w| IirMatchArm {
                            pattern: body_ir::PatId(w[0]),
                            guard: IirId(w[1]),
                            body: IirId(w[2]),
                        })
                        .collect();
                    handlers.push(IirEffectHandler {
                        op_decl,
                        op_args,
                        abi,
                        is_inline,
                        fallback,
                        signature,
                        arms,
                    });
                }
                let o_start = b + 2 + hlen;
                let outer = extra
                    .get(o_start..o_start + olen * 3)?
                    .chunks_exact(3)
                    .map(|w| (DeclId(w[0]), ExtraSlice::new(w[1], w[2])))
                    .collect();
                IirInstView::EffectHandle {
                    computation: IirId(comp),
                    handlers,
                    outer,
                }
            }
            IirOp::EffectResume => IirInstView::EffectResume(IirId(data as u32)),
            IirOp::CleanupScope => {
                let (body, idx) = unpack2(data);
                let b = idx as usize;
                let raw_len = *extra.get(b)?;
                let synthetic = (raw_len & CLEANUP_SCOPE_SYNTHETIC_BIT) != 0;
                let len = (raw_len & CLEANUP_SCOPE_LEN_MASK) as usize;
                let drops = extra
                    .get(b + 1..b + 1 + len)?
                    .iter()
                    .copied()
                    .map(IirId)
                    .collect();
                IirInstView::CleanupScope {
                    body: IirId(body),
                    drops,
                    synthetic,
                }
            }
            IirOp::DropCall => {
                let (action_raw, idx) = unpack_sub(data);
                let action = CleanupActionKind::from_u8(action_raw)?;
                let b = idx as usize;
                IirInstView::DropCall {
                    local: LocalIdx(*extra.get(b)?),
                    action,
                    drop_ty: TermId(*extra.get(b + 1)?),
                    drop_glue_idx: *extra.get(b + 2)?,
                }
            }
            IirOp::DropTraitObject => {
                let (local, iface) = unpack2(data);
                IirInstView::DropTraitObject {
                    local: LocalIdx(local),
                    interface: DeclId(iface),
                }
            }
            IirOp::RuntimeCheck => IirInstView::RuntimeCheck {
                condition: IirId(data as u32),
            },
            IirOp::AbortOom => IirInstView::AbortOom,
            IirOp::DropCallPtr => {
                let (action_raw, idx) = unpack_sub(data);
                let action = CleanupActionKind::from_u8(action_raw)?;
                let b = idx as usize;
                IirInstView::DropCallPtr {
                    ptr: IirId(*extra.get(b)?),
                    action,
                    drop_ty: TermId(*extra.get(b + 1)?),
                    drop_glue_idx: *extra.get(b + 2)?,
                }
            }
            IirOp::PtrElem => {
                let (p, i) = unpack2(data);
                IirInstView::PtrElem {
                    pointer: IirId(p),
                    index: IirId(i),
                }
            }
            IirOp::EnumVariantIndex => IirInstView::EnumVariantIndex {
                pointer: IirId(data as u32),
            },
        };
        Some(view)
    }

    /// Recompute the canonical 256-bit `content_hash` and 128-bit `abi_signature_hash`
    /// deterministically (100% lane- and thread-independent).
    pub fn recompute_hashes(&mut self, fcu: &Fcu) {
        let pool = &fcu.pool;

        // 1. External ABI + certified behavior hash (consumed by caller CGU cache keys).
        let mut abi_h = Sha256::new();
        abi_h.update(b"FLURRY_IIR_ABI_V2");
        abi_h.update_str(&self.symbol);
        abi_h.update_u8(self.link_attrs.abi as u8);
        abi_h.update_u8(self.link_attrs.inline_hint as u8);
        abi_h.update_bool(self.link_attrs.cold);
        abi_h.update_bool(self.link_attrs.no_mangle);
        abi_h.update_bool(self.link_attrs.export_c);
        abi_h.update_u32(self.behavior.flags.0);
        abi_h.update_u8(self.behavior.safety_level as u8);
        abi_h.update_u8(self.behavior.purity_tier as u8);
        abi_h.update_u8(self.behavior.memory_effect as u8);
        abi_h.update_u8(self.behavior.boundary as u8);
        abi_h.update_u32(self.behavior.stack_bytes);
        abi_h.update_u8(self.behavior.stack_bound_kind as u8);
        abi_h.update_u32(self.params.len() as u32);
        for p in &self.params {
            crate::mono::hash_term_canonical(fcu, p.ty.core, &mut abi_h);
            crate::mono::hash_runtime_env_canonical(fcu, p.ty.env, &mut abi_h);
            abi_h.update_u32(p.ptr_attrs.bits());
            abi_h.update_u8(p.disposition as u8);
        }
        abi_h.update_u32(self.env_params.len() as u32);
        for ep in &self.env_params {
            abi_h.update_u32(ep.hole_id);
            abi_h.update_u8(ep.delivery_kind as u8);
            crate::mono::hash_term_canonical(fcu, ep.ty.core, &mut abi_h);
        }
        abi_h.update_u32(self.separated_params.len() as u32);
        for &(a, b) in &self.separated_params {
            abi_h.update_u32(a as u32);
            abi_h.update_u32(b as u32);
        }
        crate::mono::hash_term_canonical(fcu, self.return_ty.core, &mut abi_h);
        crate::mono::hash_runtime_env_canonical(fcu, self.return_ty.env, &mut abi_h);
        crate::mono::hash_term_canonical(fcu, self.error_row, &mut abi_h);
        crate::mono::hash_term_canonical(fcu, self.effect_row, &mut abi_h);
        // Identically typed pointers can serve different ABI roles.
        let slots = collect_evidence_slots(fcu, self.effect_row);
        abi_h.update_u32(slots.len() as u32);
        for slot in slots {
            crate::mono::hash_decl_canonical(fcu, slot.op_decl, &mut abi_h);
            abi_h.update_u64(slot.op_args_hash);
            abi_h.update_u8(slot.abi as u8);
        }
        abi_h.update_bool(unit_takes_exec_ctx(fcu, self));
        let abi_digest = abi_h.finalize();
        self.abi_signature_hash.copy_from_slice(&abi_digest[..16]);

        // 2. Full unit content hash (drives this CGU's .flobj/.flbc cache key).
        let mut h = Sha256::new();
        h.update(b"FLURRY_IIR_UNIT_V3");
        h.update(&self.abi_signature_hash);
        h.update_u32(self.owner_pkg.0 as u32);
        let mut root_mod = self.owner_module;
        while let Some(p) = fcu.modules.parent(root_mod) {
            root_mod = p;
        }
        h.update_u32(self.owner_module.0.saturating_sub(root_mod.0));
        h.update_bool(self.link_attrs.is_test);
        h.update_u32(self.root.0);

        // Delivery plan
        h.update_bool(self.env_delivery_plan.eliminates_alloc_err);
        h.update_u32(self.env_delivery_plan.entries.len() as u32);
        for e in &self.env_delivery_plan.entries {
            h.update_u32(e.hole_id);
            crate::mono::hash_term_canonical(fcu, e.carrier_ty, &mut h);
            match e.source {
                EnvDeliverySource::EnvParam(idx) => {
                    h.update_u8(0);
                    h.update_u32(idx as u32);
                }
                EnvDeliverySource::LocalBinding(l) => {
                    h.update_u8(1);
                    h.update_u32(l.0);
                }
                EnvDeliverySource::GlobalSingleton(g) => {
                    h.update_u8(2);
                    if let Some(origin) = fcu.runtime_origins.origin(g) {
                        match origin {
                            fcu::GlobalRuntimeOrigin::DefaultAllocator => h.update_u8(1),
                            fcu::GlobalRuntimeOrigin::StaticAddr(d) => {
                                h.update_u8(2);
                                hash_decl_stable(fcu, d, &mut h);
                            }
                            fcu::GlobalRuntimeOrigin::ConstAddr { decl, ty } => {
                                h.update_u8(3);
                                hash_decl_stable(fcu, decl, &mut h);
                                crate::mono::hash_term_canonical(fcu, ty, &mut h);
                            }
                        }
                    } else {
                        h.update_u32(g.0);
                    }
                }
                EnvDeliverySource::DefaultAllocatorZeroSize => {
                    h.update_u8(3);
                }
                EnvDeliverySource::FieldOf {
                    base_entry,
                    field_index,
                } => {
                    h.update_u8(4);
                    h.update_u32(base_entry);
                    h.update_u32(field_index);
                }
            }
        }

        // Locals (lane-independent)
        h.update_u32(self.locals.len() as u32);
        for loc in &self.locals {
            crate::mono::hash_term_canonical(fcu, loc.ty.core, &mut h);
            crate::mono::hash_runtime_env_canonical(fcu, loc.ty.env, &mut h);
            h.update_u32(loc.flags.bits() as u32);
            h.update_u32(loc.scope_depth as u32);
        }

        // Instructions (100% structural hashing — never leaks lane-specific TermId/RuntimeEnvId/SymId/DeclId bits!)
        h.update_u32(self.ops.len() as u32);
        for i in 0..self.ops.len() {
            let id = IirId(i as u32);
            let raw_op = self.ops[i];
            h.update_u8(raw_op.0);
            crate::mono::hash_term_canonical(fcu, self.tys[i].core, &mut h);
            crate::mono::hash_runtime_env_canonical(fcu, self.tys[i].env, &mut h);
            if let Some(view) = self.inst_view(id) {
                hash_inst_view_structural(fcu, &view, &mut h);
            } else {
                h.update_u64(self.data[i]);
            }
        }

        // Patterns, pattern-bound expressions, and compiled match plans (100% structural hashing).
        hash_pattern_store_structural(fcu, &self.patterns, &mut h);
        h.update_u32(self.pat_exprs.len() as u32);
        for &(pid, expr) in &self.pat_exprs {
            h.update_u32(pid.0);
            h.update_u32(expr.0);
        }
        h.update_u32(self.match_plans.len() as u32);
        for mp in &self.match_plans {
            hash_match_plan_structural(fcu, mp, &mut h);
        }

        // Callsite behaviors (hash semantic flags & memory effect; `body_expr_id` is pre-lowering
        // provenance and `CallDirect`/`CallIndirect` already hash their dense `callsite_behavior_idx`).
        h.update_u32(self.callsite_behaviors.len() as u32);
        for cs in &self.callsite_behaviors {
            h.update_u32(cs.flags.0);
            h.update_u8(cs.memory_effect as u8);
        }

        // Outgoing dependencies (hashed structurally)
        h.update_u32(self.callees.len() as u32);
        for callee in &self.callees {
            hash_decl_stable(fcu, callee.decl, &mut h);
            let args = pool.term_slice(callee.type_args);
            h.update_u32(args.len() as u32);
            for &a in &args {
                crate::mono::hash_term_canonical(fcu, a, &mut h);
            }
            let shape = crate::mono::resolve_runtime_env_shape(callee.env_shape);
            h.update(&crate::symbol::env(fcu, &shape));
        }
        h.update_u32(self.callee_effect_rows.len() as u32);
        for &row in &self.callee_effect_rows {
            crate::mono::hash_term_canonical(fcu, row, &mut h);
        }
        h.update_u32(self.callee_takes_exec_ctx.len() as u32);
        for &takes_ctx in &self.callee_takes_exec_ctx {
            h.update_bool(takes_ctx);
        }

        h.update_u32(self.drop_glues.len() as u32);
        for dg in &self.drop_glues {
            crate::mono::hash_term_canonical(fcu, dg.ty, &mut h);
            let shape = crate::mono::resolve_runtime_env_shape(dg.env_shape);
            h.update(&crate::symbol::env(fcu, &shape));
        }

        h.update_u32(self.vtables.len() as u32);
        for vt in &self.vtables {
            hash_decl_stable(fcu, vt.interface, &mut h);
            let iface_args = fcu.pool.term_slice(vt.interface_args);
            h.update_u32(iface_args.len() as u32);
            for arg in iface_args {
                crate::mono::hash_term_canonical(fcu, arg, &mut h);
            }
            crate::mono::hash_term_canonical(fcu, vt.subject_ty, &mut h);
            h.update_u8(u8::from(vt.owns_payload));
        }

        h.update_u32(self.nominals.len() as u32);
        for &nom in &self.nominals {
            crate::mono::hash_term_canonical(fcu, nom, &mut h);
        }

        h.update_u32(self.statics.len() as u32);
        for &st in &self.statics {
            hash_decl_stable(fcu, st, &mut h);
            // Each referencing CGU emits a definition with its initializer.
            if let Some(cv) = fcu.decls.consts.get(st.0) {
                h.update_u8(1);
                crate::mono::hash_term_canonical(fcu, cv.ty, &mut h);
                crate::mono::hash_term_canonical(fcu, cv.val, &mut h);
            } else if let Some(data) = fcu.decls.statics.get(st.0) {
                h.update_u8(2);
                crate::mono::hash_term_canonical(fcu, data.ty, &mut h);
                crate::mono::hash_term_canonical(fcu, data.init, &mut h);
            } else {
                h.update_u8(0);
            }
        }

        self.content_hash = h.finalize();
    }
}

fn hash_decl_stable(fcu: &Fcu, decl: DeclId, h: &mut Sha256) {
    if let Some(path) = fcu.cold_meta.decl_path(decl) {
        h.update_u8(1);
        h.update_str(&path);
    } else if let Some(m) = fcu.decls.meta(decl) {
        h.update_u8(2);
        h.update(&m.stable_hash.0);
    } else {
        h.update_u8(0);
        h.update_u32(decl.0);
    }
}

fn hash_pattern_store_structural(fcu: &Fcu, patterns: &PatternStore, h: &mut Sha256) {
    let pool = &fcu.pool;
    h.update_u32(patterns.ops.len() as u32);
    for idx in 0..patterns.ops.len() {
        let pid = PatId(idx as u32);
        h.update_u8(patterns.ops[idx].0);
        match patterns.view(pid) {
            PatView::Wild | PatView::Unit | PatView::OptionalAbsent => {}
            PatView::OptionalPresent(inner) => h.update_u32(inner.0),
            PatView::Binding { local, inner } | PatView::Observe { local, inner } => {
                h.update_u32(local.0);
                h.update_u32(inner.0);
            }
            PatView::ErrorResult { label, inner } => {
                h.update_u32(inner.0);
                if let Some(t) = label.get() {
                    h.update_bool(true);
                    crate::mono::hash_term_canonical(fcu, t, h);
                } else {
                    h.update_bool(false);
                }
            }
            PatView::LitInline(lit) => h.update_u64(lit.encode()),
            PatView::LitTerm(t) => crate::mono::hash_term_canonical(fcu, t, h),
            PatView::LitPending {
                is_float,
                negative,
                spelling,
            } => {
                h.update_bool(is_float);
                h.update_bool(negative);
                h.update_str(pool.sym_str(spelling));
            }
            PatView::VariantUnit { declaration, index } => {
                hash_decl_stable(fcu, declaration, h);
                h.update_u32(index);
            }
            PatView::Variant {
                declaration,
                index,
                fields,
            } => {
                hash_decl_stable(fcu, declaration, h);
                h.update_u32(index);
                h.update_u32(fields.len() as u32);
                for f in fields.iter() {
                    h.update_u32(f.0);
                }
            }
            PatView::Record {
                declaration,
                fields,
            }
            | PatView::NominalType {
                declaration,
                fields,
            } => {
                hash_decl_stable(fcu, declaration, h);
                h.update_u32(fields.len() as u32);
                for f in fields.iter() {
                    h.update_u32(f.0);
                }
            }
            PatView::AnonRecord(fields) => {
                h.update_u32(fields.len() as u32);
                for (sym, pat) in fields.iter() {
                    h.update_str(pool.sym_str(sym));
                    h.update_u32(pat.0);
                }
            }
            PatView::Tuple(ps) | PatView::TypeTuple(ps) | PatView::Or(ps) => {
                h.update_u32(ps.len() as u32);
                for p in ps.iter() {
                    h.update_u32(p.0);
                }
            }
            PatView::NormalForm { head, arguments } => {
                hash_decl_stable(fcu, head, h);
                h.update_u32(arguments.len() as u32);
                for a in arguments.iter() {
                    h.update_u32(a.0);
                }
            }
            PatView::Guard { pattern, condition } => {
                h.update_u32(pattern.0);
                h.update_u32(condition.0);
            }
            PatView::Then { first, value, next } => {
                h.update_u32(first.0);
                h.update_u32(value.0);
                h.update_u32(next.0);
            }
            PatView::Remap { pattern, bindings } => {
                h.update_u32(pattern.0);
                h.update_u32(bindings.len() as u32);
                for (from, to) in bindings.iter() {
                    h.update_u32(from.0);
                    h.update_u32(to.0);
                }
            }
            PatView::CodeEvidence(outputs) => {
                h.update_u32(outputs.len() as u32);
                for (local, tr) in outputs.iter() {
                    h.update_u32(local.0);
                    crate::mono::hash_term_canonical(fcu, tr.core, h);
                    crate::mono::hash_runtime_env_canonical(fcu, tr.env, h);
                }
            }
            PatView::Unknown(op, data) => {
                h.update_u8(op.0);
                h.update_u64(data);
            }
        }
    }
}

fn hash_variant_tag_structural(fcu: &Fcu, tag: CompactVariantTag, h: &mut Sha256) {
    match tag {
        CompactVariantTag::Named(sym) => {
            h.update_u8(0);
            h.update_str(fcu.pool.sym_str(sym));
        }
        CompactVariantTag::Discrete(val) => {
            h.update_u8(1);
            h.update(&val.to_le_bytes());
        }
    }
}

fn hash_place_steps_structural(
    fcu: &Fcu,
    mp: &CompactMatchPlan,
    place_extra: ExtraIdx,
    h: &mut Sha256,
) {
    let steps = mp.as_ref().place_steps(place_extra);
    h.update_u32(steps.len() as u32);
    for step in steps {
        match step {
            CompactPlaceStep::TupleField(i) => {
                h.update_u8(0);
                h.update_u32(i);
            }
            CompactPlaceStep::RecordField(sym) => {
                h.update_u8(1);
                h.update_str(fcu.pool.sym_str(sym));
            }
            CompactPlaceStep::OptionalInner => h.update_u8(2),
            CompactPlaceStep::ErrorOkInner => h.update_u8(3),
            CompactPlaceStep::ErrorErrInner => h.update_u8(4),
            CompactPlaceStep::VariantTupleField { tag, index } => {
                h.update_u8(5);
                hash_variant_tag_structural(fcu, tag, h);
                h.update_u32(index);
            }
            CompactPlaceStep::VariantRecordField { tag, field } => {
                h.update_u8(6);
                hash_variant_tag_structural(fcu, tag, h);
                h.update_str(fcu.pool.sym_str(field));
            }
            CompactPlaceStep::ListElem(i) => {
                h.update_u8(7);
                h.update_u32(i);
            }
            CompactPlaceStep::ListRest(i) => {
                h.update_u8(8);
                h.update_u32(i);
            }
            CompactPlaceStep::BitSlice { lo, hi } => {
                h.update_u8(9);
                h.update_u32(lo);
                h.update_u32(hi);
            }
            CompactPlaceStep::CasePayload(id) => {
                h.update_u8(10);
                h.update_u32(id);
            }
        }
    }
}

fn hash_dag_bindings_structural(
    fcu: &Fcu,
    mp: &CompactMatchPlan,
    bindings_raw: &[u32],
    h: &mut Sha256,
) {
    let bindings = decode_bindings(bindings_raw);
    h.update_u32(bindings.len() as u32);
    for b in bindings {
        h.update_str(fcu.pool.sym_str(b.name));
        hash_place_steps_structural(fcu, mp, b.place_extra, h);
    }
}

fn hash_match_plan_structural(fcu: &Fcu, mp: &CompactMatchPlan, h: &mut Sha256) {
    let pool = &fcu.pool;
    crate::mono::hash_term_canonical(fcu, mp.scrutinee_ty.core, h);
    crate::mono::hash_runtime_env_canonical(fcu, mp.scrutinee_ty.env, h);
    h.update_u8(mp.flags.bits());
    h.update_u32(mp.dag_root);

    let mp_ref = mp.as_ref();
    h.update_u32(mp.dag_nodes.len() as u32);
    for idx in 0..mp.dag_nodes.len() {
        let raw_node = mp.dag_nodes[idx];
        h.update_u8(raw_node.tag);
        h.update_u8(raw_node.flags);
        match mp_ref.node_view(idx as u32) {
            CompactDagNodeView::Fail => {}
            CompactDagNodeView::Leaf {
                arm_index,
                bindings_raw,
            } => {
                h.update_u32(arm_index);
                hash_dag_bindings_structural(fcu, mp, bindings_raw, h);
            }
            CompactDagNodeView::Bind {
                arm_index,
                next,
                bindings_raw,
            } => {
                h.update_u32(arm_index);
                h.update_u32(next);
                hash_dag_bindings_structural(fcu, mp, bindings_raw, h);
            }
            CompactDagNodeView::GuardCheck {
                guard_id,
                on_pass,
                on_fail,
                bindings_raw,
            } => {
                h.update_u32(guard_id);
                h.update_u32(on_pass);
                h.update_u32(on_fail);
                hash_dag_bindings_structural(fcu, mp, bindings_raw, h);
            }
            CompactDagNodeView::Switch { place_extra, kind } => {
                hash_place_steps_structural(fcu, mp, place_extra, h);
                match kind {
                    CompactSwitchView::Bool { on_false, on_true } => {
                        h.update_u32(on_false);
                        h.update_u32(on_true);
                    }
                    CompactSwitchView::Optional {
                        on_null,
                        on_present,
                    } => {
                        h.update_u32(on_null);
                        h.update_u32(on_present);
                    }
                    CompactSwitchView::Error {
                        on_ok, default_err, ..
                    } => {
                        h.update_u32(on_ok);
                        h.update_u32(default_err.unwrap_or(u32::MAX));
                        if let Some(cases) = kind.error_cases() {
                            h.update_u32(cases.len() as u32);
                            for (sym, target) in cases {
                                let s = pool.sym_str(sym);
                                if let Some(raw) =
                                    s.strip_prefix('E').and_then(|d| d.parse::<u32>().ok())
                                {
                                    h.update_u8(1);
                                    crate::mono::hash_term_canonical(fcu, TermId(raw), h);
                                } else {
                                    h.update_u8(0);
                                    h.update_str(s);
                                }
                                h.update_u32(target);
                            }
                        }
                    }
                    CompactSwitchView::Enum { default, .. } => {
                        h.update_u32(default.unwrap_or(u32::MAX));
                        if let Some(cases) = kind.enum_cases() {
                            h.update_u32(cases.len() as u32);
                            for (tag, target) in cases {
                                hash_variant_tag_structural(fcu, tag, h);
                                h.update_u32(target);
                            }
                        }
                    }
                    CompactSwitchView::Int {
                        cases_raw, default, ..
                    } => {
                        h.update_u32(default.unwrap_or(u32::MAX));
                        h.update_u32(cases_raw.len() as u32);
                        for &w in cases_raw {
                            h.update_u32(w);
                        }
                    }
                    CompactSwitchView::Char {
                        cases_raw, default, ..
                    }
                    | CompactSwitchView::ListLen {
                        cases_raw, default, ..
                    } => {
                        h.update_u32(default.unwrap_or(u32::MAX));
                        h.update_u32(cases_raw.len() as u32);
                        for &w in cases_raw {
                            h.update_u32(w);
                        }
                    }
                    CompactSwitchView::BitSlice {
                        lo,
                        hi,
                        width,
                        words_per_bound,
                        cases_raw,
                        default,
                    } => {
                        h.update_u32(lo);
                        h.update_u32(hi);
                        h.update_u32(width);
                        h.update_u32(words_per_bound as u32);
                        h.update_u32(default.unwrap_or(u32::MAX));
                        h.update_u32(cases_raw.len() as u32);
                        for &w in cases_raw {
                            h.update_u32(w);
                        }
                    }
                    CompactSwitchView::Case {
                        id,
                        is_predicate,
                        on_miss,
                        on_hit,
                    } => {
                        h.update_u32(id);
                        h.update_bool(is_predicate);
                        h.update_u32(on_miss);
                        h.update_u32(on_hit);
                    }
                    CompactSwitchView::Unknown(tag) => {
                        h.update_u8(tag);
                        h.update_u32(raw_node.c);
                        let base = raw_node.b as usize;
                        if base < mp.dag_extra.len() {
                            let count = mp.dag_extra[base] as usize;
                            h.update_u32(count as u32);
                            match tag {
                                switch_tag::FLOAT => {
                                    let end = (base + 1 + count * 7).min(mp.dag_extra.len());
                                    for &w in &mp.dag_extra[base + 1..end] {
                                        h.update_u32(w);
                                    }
                                }
                                switch_tag::STR | switch_tag::SYMBOL => {
                                    let end = (base + 1 + count * 2).min(mp.dag_extra.len());
                                    for pair in mp.dag_extra[base + 1..end].chunks_exact(2) {
                                        h.update_str(pool.sym_str(SymId(pair[0])));
                                        h.update_u32(pair[1]);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            CompactDagNodeView::Unknown(tag) => {
                h.update_u8(tag);
                h.update_u32(raw_node.a);
                h.update_u32(raw_node.b);
                h.update_u32(raw_node.c);
            }
        }
    }

    h.update_u32(mp.list_views.len() as u32);
    for lv in &mp.list_views {
        hash_place_steps_structural(fcu, mp, lv.place_extra, h);
        hash_decl_stable(fcu, lv.protocol, h);
        h.update_u8(lv.mode_raw);
        h.update_u8(lv.flags);
        crate::mono::hash_term_canonical(fcu, lv.size_type, h);
        crate::mono::hash_term_canonical(fcu, lv.element_type, h);
        if let Some(rt) = lv.rest_type.get() {
            h.update_bool(true);
            crate::mono::hash_term_canonical(fcu, rt, h);
        } else {
            h.update_bool(false);
        }
        for opt_m in [lv.length_method, lv.element_method, lv.rest_method] {
            if let Some(m) = opt_m.get() {
                h.update_bool(true);
                hash_decl_stable(fcu, m, h);
            } else {
                h.update_bool(false);
            }
        }
    }

    h.update_u32(mp.case_views.len() as u32);
    for cv in &mp.case_views {
        h.update_u32(cv.id);
        hash_place_steps_structural(fcu, mp, cv.place_extra, h);
        hash_decl_stable(fcu, cv.declaration, h);
        let bindings = cv.bindings(&mp.dag_extra);
        h.update_u32(bindings.len() as u32);
        for local in bindings {
            h.update_u32(local.0);
        }
        crate::mono::hash_term_canonical(fcu, cv.payload_type, h);
        h.update_u8(cv.is_predicate);
    }

    h.update_u32(mp.view_calls.len() as u32);
    for vc in &mp.view_calls {
        hash_place_steps_structural(fcu, mp, vc.place_extra, h);
        h.update_u8(vc.kind);
        h.update_u8(vc.flags);
        if matches!(
            vc.kind,
            view_call_kind::STRUCT_FIELD
                | view_call_kind::MAP_FIELD
                | view_call_kind::VARIANT_PAYLOAD
        ) {
            h.update_str(pool.sym_str(SymId(vc.key)));
        } else {
            h.update_u32(vc.key);
        }
        h.update_u32(vc.observe_local.0);
        h.update_u32(vc.call_expr_raw);
    }

    h.update_u32(mp.unreachable_arms.len() as u32);
    for &arm in &mp.unreachable_arms {
        h.update_u32(arm as u32);
    }
}

fn hash_inst_view_structural(fcu: &Fcu, view: &IirInstView, h: &mut Sha256) {
    let pool = &fcu.pool;
    match view {
        IirInstView::Unit | IirInstView::OptionalAbsent | IirInstView::AbortOom => {}
        IirInstView::LitBool(b) => h.update_bool(*b),
        IirInstView::LitChar(c) => h.update_u32(*c as u32),
        IirInstView::LitF16(b) | IirInstView::LitBf16(b) => h.update_u32(*b as u32),
        IirInstView::LitF32(b) => h.update_u32(*b),
        IirInstView::LitF64(b) | IirInstView::LitU64(b) => h.update_u64(*b),
        IirInstView::LitI64(v) => h.update_u64(*v as u64),
        IirInstView::LitStr(s) | IirInstView::LitSym(s) => h.update_str(pool.sym_str(*s)),
        IirInstView::LitConstTerm(t) => crate::mono::hash_term_canonical(fcu, *t, h),
        IirInstView::Local(l) | IirInstView::Break(l) | IirInstView::Continue(l) => {
            h.update_u32(l.0)
        }
        IirInstView::FnRef { callee_idx } => h.update_u32(*callee_idx),
        IirInstView::StaticAddr(d) => hash_decl_stable(fcu, *d, h),
        IirInstView::ConstAddr { decl, value } => {
            hash_decl_stable(fcu, *decl, h);
            h.update_u32(value.0);
        }
        IirInstView::Block { stmts, result } => {
            h.update_u32(stmts.len() as u32);
            for s in stmts {
                h.update_u32(s.0);
            }
            h.update_u32(result.0);
        }
        IirInstView::Let { binding, value }
        | IirInstView::AssignLocal {
            root: binding,
            value,
        } => {
            h.update_u32(binding.0);
            h.update_u32(value.0);
        }
        IirInstView::LetPattern {
            pattern,
            value,
            guard,
            otherwise,
            drop_wilds,
        } => {
            h.update_u32(pattern.0);
            h.update_u32(value.0);
            h.update_u32(guard.0);
            h.update_u32(otherwise.0);
            h.update_u8(u8::from(*drop_wilds));
        }
        IirInstView::AssignPlace {
            root,
            fields,
            value,
        } => {
            h.update_u32(root.0);
            h.update_u32(fields.len() as u32);
            for f in fields {
                match f.owner {
                    body_ir::FieldOwner::Nominal(d) => hash_decl_stable(fcu, d, h),
                    body_ir::FieldOwner::Anonymous => h.update_u32(u32::MAX),
                }
                h.update_u32(f.index);
            }
            h.update_u32(value.0);
        }
        IirInstView::If {
            cond,
            then_br,
            else_br,
        } => {
            h.update_u32(cond.0);
            h.update_u32(then_br.0);
            h.update_u32(else_br.0);
        }
        IirInstView::Match {
            value,
            match_plan,
            arms,
        }
        | IirInstView::ErrorElim {
            value,
            match_plan,
            arms,
        } => {
            h.update_u32(value.0);
            h.update_u32(match_plan.0);
            h.update_u32(arms.len() as u32);
            for arm in arms {
                h.update_u32(arm.pattern.0);
                h.update_u32(arm.guard.0);
                h.update_u32(arm.body.0);
            }
        }
        IirInstView::Loop { label, body } => {
            h.update_u32(label.0);
            h.update_u32(body.0);
        }
        IirInstView::Return(e)
        | IirInstView::Discard(e)
        | IirInstView::UnsafeScope(e)
        | IirInstView::IntNeg(e)
        | IirInstView::FloatNeg(e)
        | IirInstView::Not(e)
        | IirInstView::AddressOf(e)
        | IirInstView::ReadPtr(e)
        | IirInstView::OptionalPresent(e)
        | IirInstView::EffectResume(e)
        | IirInstView::RuntimeCheck { condition: e } => h.update_u32(e.0),
        IirInstView::CallDirect {
            callee_idx,
            args,
            env_args,
            callsite_behavior_idx,
        } => {
            h.update_u32(*callee_idx);
            h.update_u32(args.len() as u32);
            for a in args {
                h.update_u32(a.0);
            }
            h.update_u32(env_args.len() as u32);
            for e in env_args {
                h.update_u32(e.0);
            }
            h.update_u32(callsite_behavior_idx.unwrap_or(u32::MAX));
        }
        IirInstView::CallIndirect {
            callee,
            args,
            env_args,
            callsite_behavior_idx,
        } => {
            h.update_u32(callee.0);
            h.update_u32(args.len() as u32);
            for a in args {
                h.update_u32(a.0);
            }
            h.update_u32(env_args.len() as u32);
            for e in env_args {
                h.update_u32(e.0);
            }
            h.update_u32(callsite_behavior_idx.unwrap_or(u32::MAX));
        }
        IirInstView::Intrinsic {
            family,
            variant,
            binding,
            inputs,
        } => {
            h.update_u32(family.0);
            let sym_variant = matches!(family.0, 0x4249_4C54 | 0x494E_5452 | 0xFFFF_FFFE);
            if sym_variant {
                h.update_str(pool.sym_str(fcu::SymId(*variant)));
            } else {
                h.update_u32(*variant);
            }
            if let Some(b) = binding {
                h.update_bool(true);
                h.update_bool(b.comptime);
                if !sym_variant {
                    h.update_u32(b.operation_id);
                }
                h.update_u8(b.sig_kind as u8);
                crate::mono::hash_term_canonical(fcu, b.sig_term, h);
            } else {
                h.update_bool(false);
            }
            h.update_u32(inputs.len() as u32);
            for i in inputs {
                h.update_u32(i.0);
            }
        }
        IirInstView::DynCast {
            value,
            vtable_idx,
            by_pointer,
            env_args,
            method_callees,
            drop_glue_idx,
        } => {
            h.update_u32(value.0);
            h.update_u32(*vtable_idx);
            h.update_bool(*by_pointer);
            h.update_u32(env_args.len() as u32);
            for e in env_args {
                h.update_u32(e.0);
            }
            h.update_u32(method_callees.len() as u32);
            for &mc in method_callees {
                h.update_u32(mc);
            }
            h.update_u32(drop_glue_idx.map_or(0, |d| d + 1));
        }
        IirInstView::DynCall {
            receiver,
            interface,
            member,
            by_value_receiver,
            args,
        } => {
            h.update_u32(receiver.0);
            hash_decl_stable(fcu, *interface, h);
            hash_decl_stable(fcu, *member, h);
            h.update_bool(*by_value_receiver);
            h.update_u32(args.len() as u32);
            for a in args {
                h.update_u32(a.0);
            }
        }
        IirInstView::Tuple(items) | IirInstView::Array(items) | IirInstView::AnonRecord(items) => {
            h.update_u32(items.len() as u32);
            for it in items {
                h.update_u32(it.0);
            }
        }
        IirInstView::Record { decl, fields } => {
            hash_decl_stable(fcu, *decl, h);
            h.update_u32(fields.len() as u32);
            for f in fields {
                h.update_u32(f.0);
            }
        }
        IirInstView::VariantUnit { decl, index } => {
            hash_decl_stable(fcu, *decl, h);
            h.update_u32(*index);
        }
        IirInstView::Variant {
            decl,
            index,
            fields,
        } => {
            hash_decl_stable(fcu, *decl, h);
            h.update_u32(*index);
            h.update_u32(fields.len() as u32);
            for f in fields {
                h.update_u32(f.0);
            }
        }
        IirInstView::UnionInit {
            decl,
            field_index,
            value,
        } => {
            hash_decl_stable(fcu, *decl, h);
            h.update_u32(*field_index);
            h.update_u32(value.0);
        }
        IirInstView::Field { value, decl, index }
        | IirInstView::PtrField {
            pointer: value,
            decl,
            index,
        } => {
            h.update_u32(value.0);
            if let Some(d) = decl.get() {
                hash_decl_stable(fcu, d, h);
            } else {
                h.update_u32(u32::MAX);
            }
            h.update_u32(*index);
        }
        IirInstView::AnonField { value, index }
        | IirInstView::PtrAnonField {
            pointer: value,
            index,
        } => {
            h.update_u32(value.0);
            h.update_u32(*index);
        }
        IirInstView::Closure {
            body,
            params,
            captures,
            is_oneshot,
        } => {
            h.update_u32(body.0);
            h.update_u8(*is_oneshot as u8);
            h.update_u32(params.len() as u32);
            for p in params {
                h.update_u32(p.0);
            }
            h.update_u32(captures.len() as u32);
            for c in captures {
                h.update_u32(c.binding.0);
                crate::mono::hash_term_canonical(fcu, c.ty.core, h);
                crate::mono::hash_runtime_env_canonical(fcu, c.ty.env, h);
                h.update_u32(c.initializer.0);
            }
        }
        IirInstView::IntBinary { op, left, right } => {
            h.update_u8(*op as u8);
            h.update_u32(left.0);
            h.update_u32(right.0);
        }
        IirInstView::FloatBinary { op, left, right } => {
            h.update_u8(*op as u8);
            h.update_u32(left.0);
            h.update_u32(right.0);
        }
        IirInstView::ScalarCmp { op, left, right } => {
            h.update_u8(*op as u8);
            h.update_u32(left.0);
            h.update_u32(right.0);
        }
        IirInstView::BitEq(l, r)
        | IirInstView::And(l, r)
        | IirInstView::Or(l, r)
        | IirInstView::BitIndex(l, r)
        | IirInstView::BitConcat(l, r)
        | IirInstView::WritePtr {
            pointer: l,
            value: r,
        } => {
            h.update_u32(l.0);
            h.update_u32(r.0);
        }
        IirInstView::UnaryConv { op, operand } => {
            h.update_u8(*op as u8);
            h.update_u32(operand.0);
        }
        IirInstView::BitSlice { value, start, end } => {
            h.update_u32(value.0);
            h.update_u32(*start);
            h.update_u32(*end);
        }
        IirInstView::BitWindow { value, start, end } => {
            h.update_u32(value.0);
            h.update_u32(start.0);
            h.update_u32(end.0);
        }
        IirInstView::BitAssign {
            root,
            fields,
            storage_type,
            start,
            end,
            value,
        } => {
            h.update_u32(root.0);
            h.update_u32(fields.len() as u32);
            for f in fields {
                match f.owner {
                    body_ir::FieldOwner::Nominal(d) => hash_decl_stable(fcu, d, h),
                    body_ir::FieldOwner::Anonymous => h.update_u32(u32::MAX),
                }
                h.update_u32(f.index);
            }
            crate::mono::hash_term_canonical(fcu, storage_type.core, h);
            crate::mono::hash_runtime_env_canonical(fcu, storage_type.env, h);
            h.update_u32(*start);
            h.update_u32(*end);
            h.update_u32(value.0);
        }
        IirInstView::BitUpdate {
            root,
            fields,
            storage_type,
            selections,
            value,
        } => {
            h.update_u32(root.0);
            h.update_u32(fields.len() as u32);
            for f in fields {
                match f.owner {
                    body_ir::FieldOwner::Nominal(d) => hash_decl_stable(fcu, d, h),
                    body_ir::FieldOwner::Anonymous => h.update_u32(u32::MAX),
                }
                h.update_u32(f.index);
            }
            crate::mono::hash_term_canonical(fcu, storage_type.core, h);
            crate::mono::hash_runtime_env_canonical(fcu, storage_type.env, h);
            hash_bit_selections(selections, h);
            h.update_u32(value.0);
        }
        IirInstView::BitWritePtr {
            pointer,
            selections,
            value,
        } => {
            h.update_u32(pointer.0);
            hash_bit_selections(selections, h);
            h.update_u32(value.0);
        }
        IirInstView::ErrorWrap { conversion, value } => {
            h.update_u8(*conversion as u8);
            h.update_u32(value.0);
        }
        IirInstView::EffectComputation { body, effects } => {
            h.update_u32(body.0);
            h.update_u32(effects.len() as u32);
            for &(d, args) in effects {
                hash_decl_stable(fcu, d, h);
                for &t in &pool.term_slice(args) {
                    crate::mono::hash_term_canonical(fcu, t, h);
                }
            }
        }
        IirInstView::EffectRun { computation, slots } => {
            h.update_u32(computation.0);
            h.update_u32(slots.len() as u32);
            for &s in slots {
                h.update_u32(s);
            }
        }
        IirInstView::EffectRequest {
            op_decl,
            op_args,
            abi,
            allowed_index,
            signature,
            args,
        } => {
            hash_decl_stable(fcu, *op_decl, h);
            for &t in &pool.term_slice(*op_args) {
                crate::mono::hash_term_canonical(fcu, t, h);
            }
            h.update_u8(*abi as u8);
            h.update_u32(*allowed_index);
            crate::mono::hash_term_canonical(fcu, signature.core, h);
            crate::mono::hash_runtime_env_canonical(fcu, signature.env, h);
            h.update_u32(args.len() as u32);
            for a in args {
                h.update_u32(a.0);
            }
        }
        IirInstView::EffectHandle {
            computation,
            handlers,
            outer,
        } => {
            h.update_u32(computation.0);
            h.update_u32(handlers.len() as u32);
            for hd in handlers {
                hash_decl_stable(fcu, hd.op_decl, h);
                h.update_u8(hd.abi as u8);
                h.update_u32(hd.fallback.unwrap_or(u32::MAX));
                crate::mono::hash_term_canonical(fcu, hd.signature.core, h);
                crate::mono::hash_runtime_env_canonical(fcu, hd.signature.env, h);
                h.update_u32(hd.arms.len() as u32);
                for arm in &hd.arms {
                    h.update_u32(arm.pattern.0);
                    h.update_u32(arm.guard.0);
                    h.update_u32(arm.body.0);
                }
            }
            h.update_u32(outer.len() as u32);
            for &(d, _) in outer {
                hash_decl_stable(fcu, d, h);
            }
        }
        IirInstView::CleanupScope {
            body,
            drops,
            synthetic,
        } => {
            h.update_u32(body.0);
            h.update_u8(*synthetic as u8);
            h.update_u32(drops.len() as u32);
            for d in drops {
                h.update_u32(d.0);
            }
        }
        IirInstView::DropCall {
            local,
            action,
            drop_ty,
            drop_glue_idx,
        } => {
            h.update_u32(local.0);
            h.update_u8(*action as u8);
            crate::mono::hash_term_canonical(fcu, *drop_ty, h);
            h.update_u32(*drop_glue_idx);
        }
        IirInstView::DropCallPtr {
            ptr,
            action,
            drop_ty,
            drop_glue_idx,
        } => {
            h.update_u32(ptr.0);
            h.update_u8(*action as u8);
            crate::mono::hash_term_canonical(fcu, *drop_ty, h);
            h.update_u32(*drop_glue_idx);
        }
        IirInstView::PtrElem { pointer, index } => {
            h.update_u32(pointer.0);
            h.update_u32(index.0);
        }
        IirInstView::EnumVariantIndex { pointer } => {
            h.update_u32(pointer.0);
        }
        IirInstView::DropTraitObject { local, interface } => {
            h.update_u32(local.0);
            hash_decl_stable(fcu, *interface, h);
        }
    }
}

fn hash_bit_selections(sels: &[IirBitSelection], h: &mut Sha256) {
    h.update_u32(sels.len() as u32);
    for sel in sels {
        match *sel {
            IirBitSelection::Static { start, end } => {
                h.update_u8(0);
                h.update_u32(start);
                h.update_u32(end);
            }
            IirBitSelection::Index(idx) => {
                h.update_u8(1);
                h.update_u32(idx.0);
            }
            IirBitSelection::Window { start, end, width } => {
                h.update_u8(2);
                h.update_u32(start.0);
                h.update_u32(end.0);
                h.update_u32(width);
            }
        }
    }
}

/// Inspect an effect declaration's signature to determine whether it takes a trailing
/// `builtin.Continuation` (`Primitive::Continuation`) catch parameter.
pub fn effect_decl_is_capturing(fcu: &Fcu, op_decl: DeclId) -> bool {
    let Some(sig) = fcu.decls.sigs.get(op_decl.0) else {
        return false;
    };
    let mut cur = sig.sig;
    loop {
        match fcu.pool.view(cur) {
            semantic_pool::TermData::Function { params, .. } => {
                return params.into_iter().last().is_some_and(|p| {
                    matches!(
                        fcu.pool.view(p.ty),
                        semantic_pool::TermData::Primitive(semantic_pool::Primitive::Continuation)
                    )
                });
            }
            semantic_pool::TermData::PureFunction(inner)
            | semantic_pool::TermData::UnsafeFunction(inner)
            | semantic_pool::TermData::ComptimeFunction(inner)
            | semantic_pool::TermData::AbiFunction { inner, .. }
            | semantic_pool::TermData::NormalFormFunction { inner, .. } => cur = inner,
            _ => break,
        }
    }
    false
}

/// Canonical effect ABI classification for an effect operation declaration.
pub fn effect_decl_abi(fcu: &Fcu, op_decl: DeclId) -> EffectAbi {
    if let Some(meta) = fcu.decls.meta(op_decl) {
        if meta.flags.contains(fcu::DeclFlags::IS_ASYNC_EFFECT) {
            return EffectAbi::Async;
        }
        if meta.flags.contains(fcu::DeclFlags::IS_DIRECT_PASSING) {
            return EffectAbi::DirectPassing;
        }
    }
    if effect_decl_is_capturing(fcu, op_decl) {
        return EffectAbi::Capturing;
    }
    EffectAbi::Direct
}

/// Canonical hash of an effect operation's generic argument slice for Evidence Passing keys.
pub fn hash_effect_op_args(fcu: &Fcu, op_args: ExtraSlice) -> u64 {
    hash_effect_arguments(fcu, &fcu.pool.term_slice(op_args))
}

fn hash_effect_arguments(fcu: &Fcu, args: &[TermId]) -> u64 {
    if args.is_empty() {
        return 0;
    }
    let mut digest = Sha256::new();
    digest.update(b"FLURRY_EFFECT_ARGUMENTS_V1");
    digest.update_u32(args.len() as u32);
    for &arg in args {
        crate::mono::hash_term_canonical(fcu, arg, &mut digest);
    }
    let d = digest.finalize();
    u64::from_le_bytes([d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]])
}

/// Deterministic ordered list of runtime dispatchable vtable method declarations
/// for `interface` (slot 0 of the emitted vtable is reserved for the drop thunk,
/// and slot `1 + idx` corresponds to `trait_vtable_methods(fcu, interface)[idx]`).
pub fn trait_vtable_methods(fcu: &Fcu, interface: DeclId) -> SmallVec<[DeclId; 8]> {
    let mut out = SmallVec::new();
    let Some(hdr) = fcu.decls.traits.get(interface.0) else {
        return out;
    };
    let members = fcu.pool.extra_slice(hdr.members);
    let phases = fcu.pool.extra_slice(hdr.member_phases);
    for (idx, &raw_m) in members.iter().enumerate() {
        let member = DeclId(raw_m);
        let Some(meta) = fcu.decls.meta(member) else {
            continue;
        };
        if !matches!(meta.kind, fcu::DeclKind::Method | fcu::DeclKind::Function) {
            continue;
        }
        // `ImplPhase::Comptime` is encoded as `1`.
        if phases.get(idx).copied() == Some(1)
            || meta.flags.contains(fcu::DeclFlags::IS_COMPTIME)
            || meta.flags.contains(fcu::DeclFlags::IS_GENERIC)
        {
            continue;
        }
        if let Some(sig_data) = fcu.decls.sigs.get(member.0) {
            let mut fn_ty = sig_data.sig;
            for _ in 0..4 {
                match fcu.pool.view(fn_ty) {
                    semantic_pool::TermData::PureFunction(inner)
                    | semantic_pool::TermData::UnsafeFunction(inner)
                    | semantic_pool::TermData::AbiFunction { inner, .. } => fn_ty = inner,
                    _ => break,
                }
            }
            if let semantic_pool::TermData::Function { params, .. } = fcu.pool.view(fn_ty) {
                if params.is_empty()
                    || params
                        .iter()
                        .any(|p| p.sort != semantic_pool::Sort::Runtime)
                {
                    continue;
                }
            }
        }
        out.push(member);
    }
    out
}

/// Peel only the callable's qualifiers. A returned function owns a separate ABI.
fn callable_signature(fcu: &Fcu, mut ty: TermId) -> Option<TermId> {
    use semantic_pool::TermData;
    loop {
        ty = match fcu.pool.view(ty) {
            TermData::Function { .. } => return Some(ty),
            TermData::PureFunction(inner)
            | TermData::UnsafeFunction(inner)
            | TermData::ComptimeFunction(inner)
            | TermData::NormalFormFunction { inner, .. }
            | TermData::Lift(inner)
            | TermData::AbiFunction { inner, .. }
            | TermData::RefinedCallback { base: inner, .. }
            | TermData::Closure {
                signature: inner, ..
            }
            | TermData::ContextualClosure {
                signature: inner, ..
            } => inner,
            _ => return None,
        };
    }
}

pub(crate) fn callable_result(fcu: &Fcu, ty: TermId) -> Option<TermId> {
    let semantic_pool::TermData::Function { result, .. } =
        fcu.pool.view(callable_signature(fcu, ty)?)
    else {
        return None;
    };
    Some(result)
}

/// Follow success results only. Error variants, payload fields and nested
/// function signatures do not contribute evidence to the current call.
fn result_effect_row(fcu: &Fcu, mut ty: TermId) -> TermId {
    use semantic_pool::TermData;
    loop {
        match fcu.pool.view(ty) {
            TermData::ErrorResult { result, .. } | TermData::DeferredErrorResult { result, .. } => {
                ty = result
            }
            TermData::Computation { .. } => return ty,
            _ => return TermId::EMPTY_ROW,
        }
    }
}

pub(crate) fn callable_effect_row(fcu: &Fcu, ty: TermId) -> TermId {
    callable_result(fcu, ty).map_or(TermId::EMPTY_ROW, |result| result_effect_row(fcu, result))
}

pub(crate) fn effect_operations(
    fcu: &Fcu,
    mut row: TermId,
) -> impl Iterator<Item = semantic_pool::EffectOp> + '_ {
    std::iter::from_fn(move || {
        if row == TermId::EMPTY_ROW {
            return None;
        }
        row = result_effect_row(fcu, row);
        let semantic_pool::TermData::Computation { effects, result } = fcu.pool.view(row) else {
            return None;
        };
        row = result;
        Some(effects)
    })
    .flatten()
}

/// Canonical key identifying an active evidence slot for `(op_decl, op_args)`.
#[inline]
pub fn evidence_key(fcu: &Fcu, op_decl: DeclId, op_args: ExtraSlice) -> (DeclId, u64) {
    (op_decl, hash_effect_op_args(fcu, op_args))
}

/// One canonically ordered hidden evidence parameter slot in the Evidence Passing ABI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EvidenceSlot {
    pub op_decl: DeclId,
    pub op_args_hash: u64,
    pub abi: EffectAbi,
}

impl EvidenceSlot {
    /// Number of hidden LLVM `ptr` parameters for this evidence slot:
    /// - `DirectPassing`: 1 (`val_ptr`)
    /// - `Direct`: 2 (`fn_ptr`, `env_ptr`)
    #[inline]
    pub const fn param_count(self) -> usize {
        match self.abi {
            EffectAbi::DirectPassing => 1,
            EffectAbi::Direct => 2,
            EffectAbi::Capturing | EffectAbi::Async => 0,
        }
    }
}

/// Extract the canonically sorted, deduplicated list of `Direct` / `DirectPassing`
/// evidence slots required by `effect_row` for the Evidence Passing ABI.
///
/// When `effect_row` contains any `Capturing` or `Async` operation, the callable
/// receives the Zero-TLS `exec_ctx` parameter and resolves all evidence dynamically
/// through `exec_ctx->ev_head` (so handlers re-installed across continuation
/// suspend/resume are always observed). Passing static hidden evidence slots
/// alongside `exec_ctx` would be unused on the callee side and force redundant
/// `flurry_ev_lookup` traversals at every call site.
pub fn collect_evidence_slots(fcu: &Fcu, effect_row: TermId) -> Vec<EvidenceSlot> {
    collect_evidence_slots_with_args(fcu, effect_row, &[])
}

fn instantiate_abi_term(fcu: &Fcu, term: TermId, args: &[TermId]) -> TermId {
    if args.is_empty() {
        term
    } else {
        semantic_pool::subst_term(&fcu.pool, fcu::ThreadId::MAIN, term, 0, args)
    }
}

/// Extract the canonically sorted, deduplicated list of `Direct` / `DirectPassing`
/// evidence slots required by `effect_row`, substituting nested interface
/// arguments against `iface_args` (used for generic trait method signatures).
pub fn collect_evidence_slots_with_args(
    fcu: &Fcu,
    effect_row: TermId,
    iface_args: &[TermId],
) -> Vec<EvidenceSlot> {
    let effect_row = instantiate_abi_term(fcu, effect_row, iface_args);
    if effect_row_needs_exec_ctx(fcu, effect_row) {
        return Vec::new();
    }
    let mut slots = Vec::new();
    for op in effect_operations(fcu, effect_row) {
        let abi = effect_decl_abi(fcu, op.decl);
        if !matches!(abi, EffectAbi::Direct | EffectAbi::DirectPassing) {
            continue;
        }
        let op_args_hash = hash_effect_arguments(fcu, &op.args);
        let slot = EvidenceSlot {
            op_decl: op.decl,
            op_args_hash,
            abi,
        };
        if !slots.contains(&slot) {
            slots.push(slot);
        }
    }
    // Declaration numbers reflect ingestion order, which can differ between
    // sessions. Caller and callee must order slots by the same stable name.
    slots.sort_by_cached_key(|slot| {
        let mut digest = Sha256::new();
        crate::mono::hash_decl_canonical(fcu, slot.op_decl, &mut digest);
        (digest.finalize(), slot.op_args_hash)
    });
    slots
}

/// Returns the trait `DeclId` if `ty` is a bare `dyn Trait` (`TermData::TraitObject`)
/// or a contextual `%c dyn Trait` (`TermData::ContextualClosure { signature: TraitObject, .. }`).
pub fn trait_object_interface(fcu: &Fcu, ty: TermId) -> Option<DeclId> {
    match fcu.pool.view(ty) {
        semantic_pool::TermData::TraitObject { interface, .. } => Some(interface),
        semantic_pool::TermData::ContextualClosure { signature, .. } => {
            match fcu.pool.view(signature) {
                semantic_pool::TermData::TraitObject { interface, .. } => Some(interface),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Extract concrete trait interface arguments from a bare `dyn Trait<Args...>`,
/// borrowed `*dyn Trait<Args...>`, or contextual `%c dyn Trait<Args...>` / `%c *dyn Trait<Args...>` term.
pub fn trait_object_interface_args(fcu: &Fcu, ty: TermId) -> SmallVec<[TermId; 4]> {
    let target = fcu.pool.borrowed_dyn_target(ty).unwrap_or(ty);
    match fcu.pool.view(target) {
        semantic_pool::TermData::TraitObject { args, .. } => args.into_iter().collect(),
        semantic_pool::TermData::ContextualClosure { signature, .. } => {
            let sig_target = fcu.pool.borrowed_dyn_target(signature).unwrap_or(signature);
            match fcu.pool.view(sig_target) {
                semantic_pool::TermData::TraitObject { args, .. } => args.into_iter().collect(),
                _ => SmallVec::new(),
            }
        }
        _ => SmallVec::new(),
    }
}

/// Canonical vtable method thunk effect ABI for a trait method declaration `member_decl`
/// instantiated with `iface_args`.
///
/// Returns `(evidence_slots, takes_exec_ctx)` matching `collect_evidence_slots` and
/// `callable_type_takes_exec_ctx`, used as the single source of truth by both
/// `vtable_method_thunk_sig` / `emit_vtable_thunk` and `IirInstView::DynCall`.
pub fn trait_method_effect_abi(
    fcu: &Fcu,
    member_decl: DeclId,
    iface_args: &[TermId],
) -> (Vec<EvidenceSlot>, bool) {
    let Some(sig_data) = fcu.decls.sigs.get(member_decl.0) else {
        return (Vec::new(), false);
    };
    let Some(fn_ty) = callable_signature(fcu, sig_data.sig) else {
        return (Vec::new(), false);
    };
    let semantic_pool::TermData::Function { params, result, .. } = fcu.pool.view(fn_ty) else {
        return (Vec::new(), false);
    };
    let instantiate = |term| instantiate_abi_term(fcu, term, iface_args);
    let method_eff_row = result_effect_row(fcu, instantiate(result));
    let ev_slots = collect_evidence_slots(fcu, method_eff_row);
    let takes_ctx = effect_row_needs_exec_ctx(fcu, method_eff_row)
        || params
            .into_iter()
            .skip(1)
            .filter(|p| p.sort == semantic_pool::Sort::Runtime)
            .any(|p| type_carries_continuation(fcu, instantiate(p.ty)));
    (ev_slots, takes_ctx)
}

/// Returns `true` iff `ty` (directly or through by-value struct/enum/tuple/optional/error fields)
/// carries a `builtin.Continuation`.
pub fn type_carries_continuation(fcu: &Fcu, ty: TermId) -> bool {
    use semantic_pool::TermData;
    // Follow storage, never pointees or a nested function's signature. Interned
    // nodes can be shared across variants, so process a concrete node once.
    let mut seen = rustc_hash::FxHashSet::default();
    let mut pending = SmallVec::<[TermId; 8]>::from_slice(&[ty]);
    while let Some(term) = pending.pop() {
        if term == TermId::CONTINUATION {
            return true;
        }
        if !seen.insert(term) {
            continue;
        }
        match fcu.pool.view(term) {
            TermData::Primitive(semantic_pool::Primitive::Continuation) => return true,
            TermData::Optional(v)
            | TermData::Lift(v)
            | TermData::Computation { result: v, .. }
            | TermData::DeferredErrorResult { result: v, .. } => pending.push(v),
            TermData::Tuple(elems) | TermData::ValTuple(elems) => pending.extend(elems),
            // Type lists in Tuple applications are ordinary comptime values.
            TermData::ValListConcat { parts, .. } => pending.extend(parts),
            TermData::ValNominal { fields, .. } => pending.extend(fields),
            TermData::NormalForm { head, args, .. } => {
                use crate::lower::{BuiltinNfLayoutKind, classify_builtin_nf_head};
                match classify_builtin_nf_head(fcu, head) {
                    Some(BuiltinNfLayoutKind::Tuple) => pending.extend(args),
                    Some(BuiltinNfLayoutKind::Array) => {
                        if let [elem, len, ..] = args.as_slice()
                            && let TermData::ValInt(n) = fcu.pool.view(*len)
                            && n.to_u64().is_some_and(|count| count > 0)
                        {
                            pending.push(*elem);
                        }
                    }
                    Some(
                        BuiltinNfLayoutKind::MaybeUninitStorage
                        | BuiltinNfLayoutKind::ManuallyDropStorage,
                    ) => {
                        pending.extend(args.first().copied());
                    }
                    _ => {}
                }
            }
            TermData::Record(fields) => pending.extend(fields.into_iter().map(|(_, t)| t)),
            TermData::ErrorResult { errors, result } => {
                pending.push(result);
                pending.extend(errors);
            }
            TermData::Nominal { decl, args } => {
                let Some(hdr) = fcu.decls.nominals.get(decl.0) else {
                    continue;
                };
                // Instantiate the complete field type before visiting it. A nested
                // nominal starts a new binder, with its actual arguments resolved.
                let subst = |ft: TermId| instantiate_abi_term(fcu, ft, &args);
                for pair in fcu.pool.extra_slice(hdr.fields).chunks_exact(2) {
                    pending.push(subst(TermId(pair[1])));
                }
                let variants = fcu.pool.extra_slice(hdr.variants);
                if let Some((&count, mut words)) = variants.split_first() {
                    for _ in 0..count {
                        let Some(header) = words.get(..3) else {
                            break;
                        };
                        let len = (header[2] as usize).saturating_mul(2);
                        let Some((fields, rest)) = words[3..].split_at_checked(len) else {
                            break;
                        };
                        for pair in fields.chunks_exact(2) {
                            pending.push(subst(TermId(pair[1])));
                        }
                        words = rest;
                    }
                }
            }
            _ => {}
        }
    }
    false
}

/// Returns `true` iff `effect_row` contains any `Capturing` or `Async` effect operation.
pub fn effect_row_needs_exec_ctx(fcu: &Fcu, effect_row: TermId) -> bool {
    effect_operations(fcu, effect_row).any(|op| {
        matches!(
            effect_decl_abi(fcu, op.decl),
            EffectAbi::Capturing | EffectAbi::Async
        )
    })
}

/// These operations require the active caller context even in a wrapper
/// whose explicit parameters and effect row do not mention it.
pub fn intrinsic_requires_exec_ctx(name: &str) -> bool {
    matches!(
        name.rsplit('.').next(),
        Some("ev_capture_slice" | "ev_swap_ancestor")
    )
}

/// Can the callable signature itself transport the active execution context?
pub fn signature_takes_exec_ctx(fcu: &Fcu, ty: TermId) -> bool {
    callable_type_takes_exec_ctx(fcu, ty, callable_effect_row(fcu, ty))
}

/// Predicate for whether a `FlurryFast` [`IirUnit`] receives
/// the trailing hidden Zero-TLS execution context parameter `ptr %ctx`.
pub fn unit_takes_exec_ctx(fcu: &Fcu, unit: &IirUnit) -> bool {
    unit.link_attrs.abi == CallConv::FlurryFast
        && (effect_row_needs_exec_ctx(fcu, unit.effect_row)
            || unit
                .params
                .iter()
                .any(|p| type_carries_continuation(fcu, p.ty.core))
            || unit.uses_ev_ctx_intrinsics(fcu))
}

/// Canonical signature-only predicate for whether an indirect callable (`fn` / `%c fn`)
/// receives the trailing hidden Zero-TLS execution context parameter `ptr %ctx`.
pub fn callable_type_takes_exec_ctx(fcu: &Fcu, callee_ty: TermId, eff_row: TermId) -> bool {
    if matches!(
        fcu.pool.view(callee_ty),
        semantic_pool::TermData::AbiFunction { abi, .. }
            if CallConv::from_abi_kind(abi) != CallConv::FlurryFast
    ) {
        return false;
    }
    if effect_row_needs_exec_ctx(fcu, eff_row) {
        return true;
    }
    let Some(signature) = callable_signature(fcu, callee_ty) else {
        return false;
    };
    let semantic_pool::TermData::Function { params, .. } = fcu.pool.view(signature) else {
        return false;
    };
    params
        .into_iter()
        .filter(|p| p.sort == semantic_pool::Sort::Runtime)
        .any(|p| type_carries_continuation(fcu, p.ty))
}
