//! Read-only `SemanticPool`-based world traits (`PtcWorld`, `LayoutWorld`, `TypeIdWorld`)
//! and target/declaration metadata types with ZERO dependency on `nir::Package`.

use crate::handles::{DeclId, GlobalRuntimeId, PackageId, Sort, SymId, TermId};
use crate::layout::{FieldLookup, LayoutError, NominalLayoutIds};
use crate::pool::SemanticPool;
use crate::term::Primitive;
use crate::type_id::{ConcreteEnumInfoIds, ConcreteStructInfoIds, TypeIdError};
use std::fmt;

/// Explicit target-dependent scalar representation facts.
///
/// Describes physical storage, NOT type equality (`usize` remains `usize` even on
/// 64-bit targets where its representation matches `u64`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TargetData {
    pointer_bits: u32,
    i64_align: u32,
    f64_align: u32,
    i128_align: u32,
}

impl TargetData {
    /// Construct validated target data (byte-aligned `8..=128` pointer width) with
    /// default scalar ABI alignments (`i64 = 8`, `f64 = 8`, `i128 = 16`).
    pub fn new(pointer_bits: u32) -> Result<Self, &'static str> {
        Self::with_scalar_aligns(pointer_bits, 8, 8, 16)
    }

    /// Construct validated target data with explicit ABI alignments (in bytes) for
    /// 64-bit integers, 64-bit floats, and 128-bit integers.
    pub fn with_scalar_aligns(
        pointer_bits: u32,
        i64_align: u32,
        f64_align: u32,
        i128_align: u32,
    ) -> Result<Self, &'static str> {
        if pointer_bits == 0 || pointer_bits > 128 || pointer_bits % 8 != 0 {
            return Err("unsupported target pointer width (expected byte-aligned 8..=128 bits)");
        }
        if !i64_align.is_power_of_two()
            || !f64_align.is_power_of_two()
            || !i128_align.is_power_of_two()
        {
            return Err("target scalar alignments must be powers of two");
        }
        Ok(Self {
            pointer_bits,
            i64_align,
            f64_align,
            i128_align,
        })
    }

    /// Derive ABI scalar alignments from Flurry/LLVM `(arch, os, pointer_bits)` matching
    /// LLVM's target `DataLayout` (e.g. System V i386 Linux/BSD/macOS uses 4-byte ABI
    /// alignment for `i64`/`u64`/`f64`, while Win32 and 64-bit targets use 8-byte; #0207).
    pub fn for_arch_os(arch: &str, os: &str, pointer_bits: u32) -> Result<Self, &'static str> {
        let a = arch.to_ascii_lowercase();
        let o = os.to_ascii_lowercase();
        let is_x86_32 =
            pointer_bits == 32 && matches!(a.as_str(), "x86" | "i386" | "i486" | "i586" | "i686");
        let is_windows = o.contains("windows") || o.contains("msvc") || o.contains("mingw");
        if is_x86_32 && !is_windows {
            // LLVM `i686-unknown-linux-gnu` DataLayout: `i128:128-f64:32:64` + default `i64:32:64`.
            Self::with_scalar_aligns(32, 4, 4, 16)
        } else {
            Self::new(pointer_bits)
        }
    }

    /// Derive ABI scalar alignments from an LLVM target triple (e.g. `i686-unknown-linux-gnu`).
    pub fn for_triple(triple: &str) -> Result<Self, &'static str> {
        let lower = triple.to_ascii_lowercase();
        let arch = lower.split('-').next().unwrap_or("");
        let pointer_bits = if matches!(
            arch,
            "x86"
                | "i386"
                | "i486"
                | "i586"
                | "i686"
                | "wasm32"
                | "arm"
                | "armv7"
                | "armv7a"
                | "thumbv7m"
                | "riscv32"
                | "mips"
                | "mipsel"
                | "powerpc"
        ) {
            32
        } else {
            64
        };
        Self::for_arch_os(arch, &lower, pointer_bits)
    }

    pub const fn x86_64() -> Self {
        Self {
            pointer_bits: 64,
            i64_align: 8,
            f64_align: 8,
            i128_align: 16,
        }
    }

    pub const fn i686_linux() -> Self {
        Self {
            pointer_bits: 32,
            i64_align: 4,
            f64_align: 4,
            i128_align: 16,
        }
    }

    pub const fn wasm32() -> Self {
        Self {
            pointer_bits: 32,
            i64_align: 8,
            f64_align: 8,
            i128_align: 16,
        }
    }

    #[inline(always)]
    pub const fn pointer_bits(self) -> u32 {
        self.pointer_bits
    }

    #[inline(always)]
    pub const fn pointer_bytes(self) -> u64 {
        (self.pointer_bits / 8) as u64
    }

    #[inline(always)]
    pub const fn i64_align(self) -> u64 {
        self.i64_align as u64
    }

    #[inline(always)]
    pub const fn f64_align(self) -> u64 {
        self.f64_align as u64
    }

    #[inline(always)]
    pub const fn i128_align(self) -> u64 {
        self.i128_align as u64
    }

    /// `(signed, bit_width)` for machine integer primitives including `isize` / `usize`.
    pub const fn integer_layout(self, primitive: Primitive) -> Option<(bool, u32)> {
        match primitive {
            Primitive::Isize => Some((true, self.pointer_bits)),
            Primitive::Usize => Some((false, self.pointer_bits)),
            other => other.fixed_integer_layout(),
        }
    }
}

impl fmt::Display for TargetData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.i64_align == 8 && self.f64_align == 8 && self.i128_align == 16 {
            write!(f, "(target-data (pointer-bits {}))", self.pointer_bits)
        } else {
            write!(
                f,
                "(target-data (pointer-bits {}) (i64-align {}) (f64-align {}) (i128-align {}))",
                self.pointer_bits, self.i64_align, self.f64_align, self.i128_align
            )
        }
    }
}

/// Classification of a nominal type declaration.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NominalKind {
    Struct = 0,
    Enum = 1,
    Newtype = 2,
    Union = 3,
}

/// Optional physical layout/lowering role attached to a canonical builtin normal-form
/// declaration in `Fcu::DenseDeclTable`.
///
/// Strictly scoped to physical layout and code generation (`AGENTS.md` §5):
/// `SemanticPool`, `fcu_ptc`, and `fcu_elab` NEVER inspect declaration names or grant
/// `Tuple` / `List` special type-identity, occurs-check, or variadic-collector routing.
/// User-defined types named `Tuple` or `List` never receive any builtin `NormalFormRole`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NormalFormRole {
    Tuple = 0,
    List = 1,
    Array = 2,
    MaybeUninitStorage = 3,
    ManuallyDropStorage = 4,
    SimdVector = 5,
    Other = 6,
    Pointer = 7,
    Optional = 8,
    ErrorQualified = 9,
}

/// Struct packing mode (`attrs.packed.byte` / `attrs.packed.bit`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum PackedMode {
    #[default]
    None = 0,
    Byte = 1,
    Bit = 2,
}

/// Shape of one nominal enum variant.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum VariantShape {
    Unit = 0,
    Tuple = 1,
    Struct = 2,
}

/// Borrowed summary of a nominal struct's fields for `PtcWorld`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StructFieldSummaryRef<'a> {
    pub names: &'a [SymId],
    pub types: &'a [TermId],
}

/// Borrowed type-predicate rule summary for `PtcWorld`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PredicateRuleRef<'a> {
    pub decl: DeclId,
    pub param_sorts: &'a [Sort],
    pub body: TermId,
}

/// Immutable package metadata used for ABI `type_id` versioning and canonical naming.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PackageMetadata {
    pub name: String,
    pub version: String,
}

/// Borrowed canonical declaration path `(package, [module..., item])`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CanonicalPathRef<'a> {
    pub package: PackageId,
    pub segments: &'a [SymId],
}

/// Read-only world interface for the type-proposition solver (`ptc`), replacing
/// `DeclarationTheory::from_package_metered(&nir::Package)`.
///
/// Implemented by `&mut PerThread<'fcu>` (automatically invoking `ensure_*` and recording
/// `DepGraph` edges) and lightweight test worlds.
pub trait PtcWorld {
    fn pool(&self) -> &SemanticPool;

    fn nominal_kind(&mut self, decl: DeclId) -> Option<NominalKind>;

    fn normal_form_role(&mut self, decl: DeclId) -> Option<NormalFormRole>;

    fn struct_fields(&mut self, decl: DeclId) -> Option<StructFieldSummaryRef<'_>>;

    fn enum_variants(&mut self, decl: DeclId) -> Option<&[SymId]>;

    fn is_sized_nominal(&mut self, decl: DeclId) -> Option<bool>;

    fn is_comptime_only_nominal(&mut self, decl: DeclId) -> Option<bool>;

    fn is_formed_nullary_nominal(&mut self, decl: DeclId) -> bool;

    fn predicate_rule(&mut self, decl: DeclId) -> Option<PredicateRuleRef<'_>>;
}

/// Read-only world interface for target-aware physical layout and niche calculation,
/// replacing `nir::layout::LayoutWorld` with zero dependency on `&nir::Package`.
pub trait LayoutWorld {
    fn pool(&self) -> &SemanticPool;

    fn target(&self) -> Option<TargetData>;

    fn normal_form_role(&mut self, head: DeclId) -> Option<NormalFormRole>;

    fn declaration_alignment(&mut self, _decl: DeclId) -> Option<u64> {
        None
    }

    fn field_alignment(&mut self, _decl: DeclId, _index: u32) -> Option<u64> {
        None
    }

    fn is_c_abi_nominal(&mut self, _decl: DeclId) -> bool {
        false
    }

    /// Returns `true` when `ty` implements the zero-overhead `builtin.OptionCase`
    /// niche protocol so `?ty` elides its outer discriminant tag (`size_of(?ty) == size_of(ty)`).
    fn has_option_case_impl(&mut self, _ty: TermId) -> bool {
        false
    }

    fn drop_trait(&mut self) -> Option<DeclId> {
        None
    }

    fn nominal_implements_drop(
        &mut self,
        _ty: TermId,
        _fuel: &mut usize,
    ) -> Result<Option<bool>, LayoutError> {
        Ok(None)
    }

    fn nominal_kind(&mut self, decl: DeclId) -> Option<NominalKind>;

    fn is_template_identity(&mut self, _ty: TermId) -> bool {
        false
    }

    fn nominal_layout(
        &mut self,
        ty: TermId,
        fuel: &mut usize,
    ) -> Result<Option<NominalLayoutIds>, LayoutError>;

    fn nominal_field_index(
        &mut self,
        _ty: TermId,
        _field: SymId,
        _fuel: &mut usize,
    ) -> Result<FieldLookup, LayoutError> {
        Ok(FieldLookup::Unavailable)
    }
}

/// Read-only world interface for deterministic 128-bit Merkle ABI `type_id` computation.
pub trait TypeIdWorld: LayoutWorld {
    fn package_metadata(&self, pkg: PackageId) -> Option<&PackageMetadata>;

    fn declaration_path(&self, decl: DeclId) -> Option<CanonicalPathRef<'_>>;

    fn stable_since_attr(&mut self, decl: DeclId) -> Result<Option<SymId>, TypeIdError>;

    fn global_runtime_origin_digest(&mut self, origin: GlobalRuntimeId) -> Option<[u8; 32]>;

    fn concrete_struct_info(
        &mut self,
        ty: TermId,
        fuel: &mut usize,
    ) -> Result<Option<ConcreteStructInfoIds>, LayoutError>;

    fn concrete_enum_info(
        &mut self,
        ty: TermId,
        fuel: &mut usize,
    ) -> Result<Option<ConcreteEnumInfoIds>, LayoutError>;
}
