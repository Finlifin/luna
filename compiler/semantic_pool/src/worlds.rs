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
}

impl TargetData {
    /// Construct validated target data (byte-aligned `8..=128` pointer width).
    pub fn new(pointer_bits: u32) -> Result<Self, &'static str> {
        if pointer_bits == 0 || pointer_bits > 128 || pointer_bits % 8 != 0 {
            return Err("unsupported target pointer width (expected byte-aligned 8..=128 bits)");
        }
        Ok(Self { pointer_bits })
    }

    pub const fn x86_64() -> Self {
        Self { pointer_bits: 64 }
    }

    pub const fn wasm32() -> Self {
        Self { pointer_bits: 32 }
    }

    #[inline(always)]
    pub const fn pointer_bits(self) -> u32 {
        self.pointer_bits
    }

    #[inline(always)]
    pub const fn pointer_bytes(self) -> u64 {
        (self.pointer_bits / 8) as u64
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
        write!(f, "(target-data (pointer-bits {}))", self.pointer_bits)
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
