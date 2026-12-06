//! Sharded implementation slot keys (`ImplSlot(TraitID, TypeHeadID)` and
//! `BlanketList(TraitID)`) shared across `type_resolution`, `elaboration`, and `luna`.
//!
//! Architecture (see `docs/compilation/incremental-architecture.md` §三.3):
//! - Anonymous trait implementations enter double-keyed sharded slots
//!   `(TraitID, ImplTypeHead)` or `BlanketList(TraitID)` (when `type_head` is
//!   [`ImplTypeHead::Blanket`]).
//! - Named implementations (`impl:name`) do NOT enter global `ImplSlot`s; they
//!   are tracked in [`crate::program::Package::named_implementations`] and
//!   resolved explicitly via `ExportSlot(Module, Name)` / `.as(name)`.

use std::fmt;

use crate::type_id::Sha256;
use crate::{DeclarationId, Primitive, Sort, Term};

/// Canonical head classification of an implementation's `self` subject type
/// used to shard anonymous trait implementations into `ImplSlot(TraitID, TypeHeadID)`
/// vs `BlanketList(TraitID)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ImplTypeHead {
    /// Nominal type (`struct`, `enum`, `newtype`), opaque type-level normal-form
    /// head (`Tuple`, `meta.List`, …), or `dyn Trait` interface head.
    Nominal(DeclarationId),
    /// Built-in primitive scalar / domain type (`i32`, `bool`, `str`, `BitVec(N)`, …).
    Primitive(Primitive),
    /// Structural tuple type (`Term::Tuple`).
    Tuple,
    /// Raw pointer type (`*T`).
    Pointer,
    /// Callable / closure type (`fn`, `comptime fn`, `pure fn`, `unsafe fn`, closure).
    Function,
    /// Blanket / unnarrowed subject (`T`, rigid/bound/hole parameter, associated
    /// type projection, or other structural wrapper). Routes to `BlanketList(TraitID)`.
    Blanket,
}

impl ImplTypeHead {
    /// Returns `true` iff this head routes to `BlanketList(TraitID)` rather than
    /// a concrete `ImplSlot(TraitID, TypeHeadID)`.
    pub const fn is_blanket(self) -> bool {
        matches!(self, Self::Blanket)
    }

    /// Compute a deterministic 64-bit stable slot identifier for connecting
    /// `ImplTypeHead` to `query::SlotKey::ImplSlot { trait_id, type_head_id }`.
    pub fn stable_id(self) -> u64 {
        let mut sha = Sha256::new();
        sha.update(b"flurry:nir:impl-type-head:v1\0");
        match self {
            Self::Nominal(decl) => {
                sha.update(&[1]);
                sha.update(&decl.package.to_le_bytes());
                sha.update(&decl.local.to_le_bytes());
            }
            Self::Primitive(prim) => {
                sha.update(&[2]);
                hash_primitive_tag(&mut sha, prim);
            }
            Self::Tuple => sha.update(&[3]),
            Self::Pointer => sha.update(&[4]),
            Self::Function => sha.update(&[5]),
            Self::Blanket => sha.update(&[6]),
        }
        digest_prefix_u64(&sha.finish())
    }
}

impl fmt::Display for ImplTypeHead {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Nominal(decl) => write!(f, "(nominal {decl})"),
            Self::Primitive(prim) => write!(f, "(primitive {prim})"),
            Self::Tuple => f.write_str("tuple"),
            Self::Pointer => f.write_str("pointer"),
            Self::Function => f.write_str("function"),
            Self::Blanket => f.write_str("blanket"),
        }
    }
}

/// Double-keyed sharding identity `(trait_id, type_head)` for an anonymous
/// trait implementation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ImplSlotKey {
    pub trait_id: DeclarationId,
    pub type_head: ImplTypeHead,
}

impl ImplSlotKey {
    pub const fn new(trait_id: DeclarationId, type_head: ImplTypeHead) -> Self {
        Self {
            trait_id,
            type_head,
        }
    }

    /// Derive the canonical [`ImplSlotKey`] for a trait implementation over `subject`.
    pub fn from_subject(trait_id: DeclarationId, subject: &Term) -> Self {
        Self {
            trait_id,
            type_head: type_head(subject),
        }
    }

    /// Returns `true` if this key targets `BlanketList(trait_id)` rather than a
    /// concrete `ImplSlot(trait_id, type_head)`.
    pub const fn is_blanket(&self) -> bool {
        self.type_head.is_blanket()
    }

    /// Deterministic 64-bit slot identifier for `self.trait_id`, suitable for
    /// `query::SlotKey::ImplSlot` / `query::SlotKey::BlanketList`.
    pub fn trait_slot_id(&self) -> u64 {
        declaration_slot_id(self.trait_id)
    }

    /// Deterministic 64-bit slot identifier for `self.type_head`.
    pub fn type_head_slot_id(&self) -> u64 {
        self.type_head.stable_id()
    }
}

impl fmt::Display for ImplSlotKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(impl-slot (trait {}) (head {}))",
            self.trait_id, self.type_head
        )
    }
}

/// Deterministic 64-bit slot identifier for any [`DeclarationId`].
pub fn declaration_slot_id(declaration: DeclarationId) -> u64 {
    let mut sha = Sha256::new();
    sha.update(b"flurry:nir:decl-slot-id:v1\0");
    sha.update(&declaration.package.to_le_bytes());
    sha.update(&declaration.local.to_le_bytes());
    digest_prefix_u64(&sha.finish())
}

/// Extract the canonical [`ImplTypeHead`] for a NIR [`Term`].
///
/// Guarantees a sound over-approximation: concrete nominal, primitive, tuple,
/// pointer, and callable heads shard into their respective `ImplSlot`; bare
/// type parameters, associated projections, and other structural forms route
/// to [`ImplTypeHead::Blanket`] (`BlanketList(TraitID)`) so lookup never misses
/// an applicable implementation.
pub fn type_head(term: &Term) -> ImplTypeHead {
    match term {
        Term::Nominal { declaration, .. } => ImplTypeHead::Nominal(*declaration),
        Term::NormalForm {
            head,
            sort: Sort::Type,
            ..
        } => ImplTypeHead::Nominal(*head),
        Term::TraitObject { interface, .. } => ImplTypeHead::Nominal(*interface),
        Term::Primitive(prim) => ImplTypeHead::Primitive(*prim),
        Term::Tuple(_) => ImplTypeHead::Tuple,
        Term::Pointer(_) => ImplTypeHead::Pointer,
        Term::Function { .. }
        | Term::ComptimeFunction(_)
        | Term::NormalFormFunction(..)
        | Term::UnsafeFunction(_)
        | Term::PureFunction(_)
        | Term::Closure { .. }
        | Term::ContextualClosure { .. } => ImplTypeHead::Function,
        _ => ImplTypeHead::Blanket,
    }
}

fn digest_prefix_u64(digest: &[u8; 32]) -> u64 {
    u64::from_le_bytes([
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
    ])
}

fn hash_primitive_tag(sha: &mut Sha256, prim: Primitive) {
    match prim {
        Primitive::BitVec(width) => {
            sha.update(&[0]);
            sha.update(&(width as u64).to_le_bytes());
        }
        Primitive::Type => sha.update(&[1]),
        Primitive::Object => sha.update(&[2]),
        Primitive::Bool => sha.update(&[3]),
        Primitive::Char => sha.update(&[4]),
        Primitive::Str => sha.update(&[5]),
        Primitive::Symbol => sha.update(&[6]),
        Primitive::Integer => sha.update(&[7]),
        Primitive::Float => sha.update(&[8]),
        Primitive::Unit => sha.update(&[9]),
        Primitive::Void => sha.update(&[10]),
        Primitive::Never => sha.update(&[11]),
        Primitive::Continuation => sha.update(&[12]),
        Primitive::I8 => sha.update(&[13]),
        Primitive::I16 => sha.update(&[14]),
        Primitive::I32 => sha.update(&[15]),
        Primitive::I64 => sha.update(&[16]),
        Primitive::I128 => sha.update(&[17]),
        Primitive::U8 => sha.update(&[18]),
        Primitive::U16 => sha.update(&[19]),
        Primitive::U32 => sha.update(&[20]),
        Primitive::U64 => sha.update(&[21]),
        Primitive::U128 => sha.update(&[22]),
        Primitive::Isize => sha.update(&[23]),
        Primitive::Usize => sha.update(&[24]),
        Primitive::F16 => sha.update(&[25]),
        Primitive::Bf16 => sha.update(&[26]),
        Primitive::F32 => sha.update(&[27]),
        Primitive::F64 => sha.update(&[28]),
        Primitive::MemoryView => sha.update(&[29]),
        Primitive::MemoryEffect => sha.update(&[30]),
    }
}
