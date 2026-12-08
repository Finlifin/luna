//! Compact Copy handle types and keys specific to the Flurry Compilation Unit (`Fcu`).
//!
//! All handles are 16-bit, 32-bit, or 64-bit value types with zero heap indirection,
//! aligning across specifications `00`–`04`.

use std::fmt;

pub use semantic_pool::{
    DeclId, DiagId, ExtraSlice, FileId, GlobalRuntimeId, MAX_THREADS, ModuleId, OpenInstanceId,
    OptDeclId, OptSymId, OptTermId, PackageId, RawTag, RuntimeEnvId, Sort, SourceRange, SymId,
    TermId, ThreadId, TypeRef,
};

/// Dense slot index inside `UnitTable` and `DepGraph` (2-bit status bitmap index).
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct UnitSlotIdx(pub u32);

impl UnitSlotIdx {
    pub const NONE: Self = Self(u32::MAX);

    #[inline(always)]
    pub const fn is_none(self) -> bool {
        self.0 == u32::MAX
    }

    #[inline(always)]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Pooled handle referencing a `BodyIr` in `BodyStore`.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct BodyIrHandle(pub u32);

impl BodyIrHandle {
    pub const NONE: Self = Self(u32::MAX);

    pub const DROPPED: Self = Self(u32::MAX - 1);

    #[inline(always)]
    pub const fn is_live(self) -> bool {
        self.0 < Self::DROPPED.0
    }

    #[inline(always)]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Dense handle referencing an immutable `FnVerificationSummary` in `SummaryStore`.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct FnSummaryId(pub u32);

impl FnSummaryId {
    pub const NONE: Self = Self(u32::MAX);

    #[inline(always)]
    pub const fn is_none(self) -> bool {
        self.0 == u32::MAX
    }

    #[inline(always)]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Dense handle identifying an `(TraitDeclId, TypeHeadKey)` impl bucket.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct BucketId(pub u32);

/// Dense handle identifying a Codegen Unit (`CGU`).
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct CguId(pub u32);

/// Compact 8-byte source byte-offset range (item-relative or file-relative).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub struct SourceSpan {
    pub start: u32,
    pub end: u32,
}

impl SourceSpan {
    pub const DUMMY: Self = Self { start: 0, end: 0 };

    #[inline(always)]
    pub const fn new(start: u32, end: u32) -> Self {
        Self { start, end }
    }
}

/// Deterministic 128-bit identity hash for declarations and type heads across processes.
/// Never derived from process-local `TermId`/`DeclId` raw integers.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub struct StableDefHash128(pub [u8; 16]);

impl StableDefHash128 {
    pub const ZERO: Self = Self([0u8; 16]);

    #[inline]
    pub const fn from_u128(v: u128) -> Self {
        Self(v.to_le_bytes())
    }

    #[inline]
    pub const fn to_u128(self) -> u128 {
        u128::from_le_bytes(self.0)
    }
}

impl fmt::Display for StableDefHash128 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in self.0 {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

/// Compact 8-byte type-head discriminant used as the secondary key in `FrozenImplIndex`,
/// `FrozenInherentIndex`, and `Dependee::{ImplSet, InherentSet}`.
///
/// Zero special-casing for `Tuple` or `meta.List<Type>`: normal forms all use `NormalForm(decl)`.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct TypeHeadKey {
    pub kind: TypeHeadKind,
    pub _pad: [u8; 3],
    pub payload: u32,
}

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum TypeHeadKind {
    Nominal = 0,
    NormalForm = 1,
    TraitObject = 2,
    Primitive = 3,
    PrimitiveBitVec = 4,
    Pointer = 5,
    Optional = 6,
    ErrorResult = 7,
    Computation = 8,
    Tuple = 9,
    Record = 10,
    Function = 11,
    Closure = 12,
    CodeExpr = 13,
    CodePattern = 14,
    Any = 15,
}

impl TypeHeadKey {
    #[inline(always)]
    pub const fn new(kind: TypeHeadKind, payload: u32) -> Self {
        Self {
            kind,
            _pad: [0; 3],
            payload,
        }
    }

    #[inline(always)]
    pub const fn nominal(decl: DeclId) -> Self {
        Self::new(TypeHeadKind::Nominal, decl.0)
    }

    #[inline(always)]
    pub const fn normal_form(head: DeclId) -> Self {
        Self::new(TypeHeadKind::NormalForm, head.0)
    }

    #[inline(always)]
    pub const fn trait_object(iface: DeclId) -> Self {
        Self::new(TypeHeadKind::TraitObject, iface.0)
    }

    #[inline(always)]
    pub const fn primitive(prim_id: u32) -> Self {
        Self::new(TypeHeadKind::Primitive, prim_id)
    }

    #[inline(always)]
    pub const fn pointer() -> Self {
        Self::new(TypeHeadKind::Pointer, 0)
    }

    #[inline(always)]
    pub const fn optional() -> Self {
        Self::new(TypeHeadKind::Optional, 0)
    }

    #[inline(always)]
    pub const fn pack_u64(self) -> u64 {
        (self.kind as u64) | ((self.payload as u64) << 32)
    }
}

impl fmt::Display for TypeHeadKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            TypeHeadKind::Nominal => write!(f, "(head nominal {})", self.payload),
            TypeHeadKind::NormalForm => write!(f, "(head normal-form {})", self.payload),
            TypeHeadKind::TraitObject => write!(f, "(head trait-obj {})", self.payload),
            TypeHeadKind::Primitive => write!(f, "(head primitive {})", self.payload),
            TypeHeadKind::PrimitiveBitVec => write!(f, "(head bitvec {})", self.payload),
            TypeHeadKind::Pointer => write!(f, "(head pointer)"),
            TypeHeadKind::Optional => write!(f, "(head optional)"),
            TypeHeadKind::ErrorResult => write!(f, "(head error-result)"),
            TypeHeadKind::Computation => write!(f, "(head computation)"),
            TypeHeadKind::Tuple => write!(f, "(head tuple)"),
            TypeHeadKind::Record => write!(f, "(head record)"),
            TypeHeadKind::Function => write!(f, "(head function)"),
            TypeHeadKind::Closure => write!(f, "(head closure)"),
            TypeHeadKind::CodeExpr => write!(f, "(head code-expr)"),
            TypeHeadKind::CodePattern => write!(f, "(head code-pattern)"),
            TypeHeadKind::Any => write!(f, "(head any)"),
        }
    }
}

const _: () = {
    assert!(std::mem::size_of::<ThreadId>() == 2);
    assert!(std::mem::size_of::<DiagId>() == 4);
    assert!(std::mem::size_of::<UnitSlotIdx>() == 4);
    assert!(std::mem::size_of::<BodyIrHandle>() == 4);
    assert!(std::mem::size_of::<FnSummaryId>() == 4);
    assert!(std::mem::size_of::<SourceSpan>() == 8);
    assert!(std::mem::size_of::<TypeHeadKey>() == 8);
    assert!(std::mem::size_of::<StableDefHash128>() == 16);
};
