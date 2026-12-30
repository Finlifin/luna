//! Closed compiler-recognized `'builtin` identity tags for host/comptime
//! intrinsic enum families and language-item declaration anchors.
//!
//! Wire codes are shared across Stage-0 (`compiler/`) and Neo (`compiler-neo/`):
//! - `1..=99`   : Host / comptime intrinsic enum identities
//! - `200..=399`: Builtin language-item declaration anchors (`Once`, `Copy`, ...)

/// Closed compiler-recognized identity produced exclusively by `.sym'builtin`.
#[repr(u32)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum BuiltinAttrId {
    // ── Host & Comptime Intrinsic Enum Identities (1..=99) ──────────────────
    HostIntrinsicScalar = 1,
    HostIntrinsicMemory = 2,
    HostIntrinsicAtomic = 3,
    HostIntrinsicControl = 4,
    HostIntrinsicContinuation = 5,
    ComptimeIntrinsicScalar = 6,
    HostIntrinsicSystem = 7,
    HostIntrinsicX86 = 8,
    HostIntrinsicAArch64 = 9,
    HostIntrinsicLlvmSimd = 10,
}

impl BuiltinAttrId {
    /// Resolve a `.sym'builtin` symbol spelling into its closed `BuiltinAttrId`.
    pub fn from_builtin_sym(name: &str) -> Option<Self> {
        match name {
            "host_intrinsic_scalar" => Some(Self::HostIntrinsicScalar),
            "host_intrinsic_memory" => Some(Self::HostIntrinsicMemory),
            "host_intrinsic_atomic" => Some(Self::HostIntrinsicAtomic),
            "host_intrinsic_control" => Some(Self::HostIntrinsicControl),
            "host_intrinsic_continuation" => Some(Self::HostIntrinsicContinuation),
            "comptime_intrinsic_scalar" => Some(Self::ComptimeIntrinsicScalar),
            "host_intrinsic_linux_system" => Some(Self::HostIntrinsicSystem),
            "host_intrinsic_x86" => Some(Self::HostIntrinsicX86),
            "host_intrinsic_aarch64" => Some(Self::HostIntrinsicAArch64),
            "host_intrinsic_llvm_simd" => Some(Self::HostIntrinsicLlvmSimd),
            _ => None,
        }
    }

    /// Decode a persisted `u32` wire code back into `BuiltinAttrId`.
    pub const fn from_code(raw: u32) -> Option<Self> {
        match raw {
            1 => Some(Self::HostIntrinsicScalar),
            2 => Some(Self::HostIntrinsicMemory),
            3 => Some(Self::HostIntrinsicAtomic),
            4 => Some(Self::HostIntrinsicControl),
            5 => Some(Self::HostIntrinsicContinuation),
            6 => Some(Self::ComptimeIntrinsicScalar),
            7 => Some(Self::HostIntrinsicSystem),
            8 => Some(Self::HostIntrinsicX86),
            9 => Some(Self::HostIntrinsicAArch64),
            10 => Some(Self::HostIntrinsicLlvmSimd),
            _ => None,
        }
    }

    /// Stable `u32` wire discriminant shared with `.flimg` and Neo.
    #[inline(always)]
    pub const fn code(self) -> u32 {
        self as u32
    }

    /// Whether this ID anchors a host or comptime intrinsic enum family.
    #[inline(always)]
    pub const fn is_intrinsic_family(self) -> bool {
        matches!(
            self,
            Self::HostIntrinsicScalar
                | Self::HostIntrinsicMemory
                | Self::HostIntrinsicAtomic
                | Self::HostIntrinsicControl
                | Self::HostIntrinsicContinuation
                | Self::ComptimeIntrinsicScalar
                | Self::HostIntrinsicSystem
                | Self::HostIntrinsicX86
                | Self::HostIntrinsicAArch64
                | Self::HostIntrinsicLlvmSimd
        )
    }

    /// Canonical host-pipeline family name for an intrinsic-family `BuiltinAttrId`.
    pub const fn intrinsic_family_name(self) -> Option<&'static str> {
        match self {
            Self::HostIntrinsicScalar | Self::ComptimeIntrinsicScalar => Some("Scalar"),
            Self::HostIntrinsicMemory => Some("Memory"),
            Self::HostIntrinsicAtomic => Some("Atomic"),
            Self::HostIntrinsicControl => Some("Control"),
            Self::HostIntrinsicContinuation => Some("Continuation"),
            Self::HostIntrinsicSystem => Some("System"),
            Self::HostIntrinsicX86 => Some("X86"),
            Self::HostIntrinsicAArch64 => Some("AArch64"),
            Self::HostIntrinsicLlvmSimd => Some("LlvmSimd"),
        }
    }

    /// Whether this intrinsic-family ID is recognized by the comptime VM.
    #[inline(always)]
    pub const fn is_comptime_intrinsic_family(self) -> bool {
        matches!(
            self,
            Self::ComptimeIntrinsicScalar | Self::HostIntrinsicScalar
        )
    }

    /// Canonical `.sym'builtin` spelling for display/diagnostics.
    pub const fn sym_name(self) -> &'static str {
        match self {
            Self::HostIntrinsicScalar => "host_intrinsic_scalar",
            Self::HostIntrinsicMemory => "host_intrinsic_memory",
            Self::HostIntrinsicAtomic => "host_intrinsic_atomic",
            Self::HostIntrinsicControl => "host_intrinsic_control",
            Self::HostIntrinsicContinuation => "host_intrinsic_continuation",
            Self::ComptimeIntrinsicScalar => "comptime_intrinsic_scalar",
            Self::HostIntrinsicSystem => "host_intrinsic_linux_system",
            Self::HostIntrinsicX86 => "host_intrinsic_x86",
            Self::HostIntrinsicAArch64 => "host_intrinsic_aarch64",
            Self::HostIntrinsicLlvmSimd => "host_intrinsic_llvm_simd",
        }
    }
}
