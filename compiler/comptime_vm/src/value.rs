//! Compact 8-byte `Copy` [`VmVal`] handle for `ComptimeVm` execution.
//!
//! Strictly enforces `03-body-ir-and-comptime.md` §三.3 and `AGENTS.md` §5:
//! - Immutable values are 4-byte `TermId(u32)` handles in `SemanticPool`.
//! - Mutable locals and comptime `self` use `SlotRef(SlotRefId)` value-reference handles
//!   (NEVER comptime pointers, NEVER exported to `SemanticPool`).
//! - CMTT code witnesses use `Code(CodeHandleId)` handles confined to `UnitElab`.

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

/// 1-byte discriminant for [`VmVal`].
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum VmValTag {
    /// Immutable value stored in `SemanticPool` (`payload` = `TermId.0`).
    Term = 0,
    /// Unit-local value-reference handle for comptime `self` / mutable locals
    /// (`payload` = `SlotRefId.0`). Strictly forbidden from escaping into `TermId`.
    SlotRef = 1,
    /// Unit-local CMTT expression or pattern code witness (`payload` = `CodeHandleId.0`).
    Code = 2,
    /// Definition-side abstract comptime parameter (`payload` = `DeclId.0`).
    AbstractParam = 3,
    /// Uninitialized local slot sentinel.
    Uninit = 4,
}

/// Compact 8-byte `Copy` runtime value inside `ComptimeVm` (zero heap allocation).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VmVal {
    pub tag: VmValTag,
    pub payload: u32,
}

impl VmVal {
    pub const UNINIT: Self = Self {
        tag: VmValTag::Uninit,
        payload: 0,
    };

    pub const UNIT: Self = Self::term(TermId::VAL_UNIT);

    pub const FALSE: Self = Self::term(TermId::VAL_FALSE);

    pub const TRUE: Self = Self::term(TermId::VAL_TRUE);

    #[inline(always)]
    pub const fn term(id: TermId) -> Self {
        Self {
            tag: VmValTag::Term,
            payload: id.0,
        }
    }

    #[inline(always)]
    pub const fn slot_ref(id: SlotRefId) -> Self {
        Self {
            tag: VmValTag::SlotRef,
            payload: id.0,
        }
    }

    #[inline(always)]
    pub const fn code(id: CodeHandleId) -> Self {
        Self {
            tag: VmValTag::Code,
            payload: id.0,
        }
    }

    #[inline(always)]
    pub const fn abstract_param(decl: DeclId) -> Self {
        Self {
            tag: VmValTag::AbstractParam,
            payload: decl.0,
        }
    }

    #[inline(always)]
    pub const fn bool(v: bool) -> Self {
        if v { Self::TRUE } else { Self::FALSE }
    }

    #[inline(always)]
    pub const fn as_term(self) -> Option<TermId> {
        match self.tag {
            VmValTag::Term => Some(TermId(self.payload)),
            _ => None,
        }
    }

    #[inline(always)]
    pub const fn as_slot_ref(self) -> Option<SlotRefId> {
        match self.tag {
            VmValTag::SlotRef => Some(SlotRefId(self.payload)),
            _ => None,
        }
    }

    #[inline(always)]
    pub const fn as_code(self) -> Option<CodeHandleId> {
        match self.tag {
            VmValTag::Code => Some(CodeHandleId(self.payload)),
            _ => None,
        }
    }

    #[inline(always)]
    pub const fn as_abstract_param(self) -> Option<DeclId> {
        match self.tag {
            VmValTag::AbstractParam => Some(DeclId(self.payload)),
            _ => None,
        }
    }

    #[inline(always)]
    pub const fn is_uninit(self) -> bool {
        matches!(self.tag, VmValTag::Uninit)
    }

    #[inline(always)]
    pub const fn is_term(self) -> bool {
        matches!(self.tag, VmValTag::Term)
    }

    #[inline(always)]
    pub const fn is_slot_ref(self) -> bool {
        matches!(self.tag, VmValTag::SlotRef)
    }
}

impl fmt::Display for VmVal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.tag {
            VmValTag::Term => write!(f, "(vm-term {:?})", TermId(self.payload)),
            VmValTag::SlotRef => write!(f, "(vm-slot-ref {})", self.payload),
            VmValTag::Code => write!(f, "(vm-code {})", self.payload),
            VmValTag::AbstractParam => write!(f, "(vm-abstract-param {})", self.payload),
            VmValTag::Uninit => f.write_str("(vm-uninit)"),
        }
    }
}

const _: () = {
    assert!(std::mem::size_of::<VmVal>() == 8);
    assert!(std::mem::size_of::<SlotRefId>() == 4);
    assert!(std::mem::size_of::<CodeHandleId>() == 4);
};
