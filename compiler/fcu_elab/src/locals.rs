//! Dense per-unit local variable table (`LocalSlot`, 32 bytes/slot) replacing 9 separate
//! `BTreeMap<LocalId, _>` / `BTreeSet<LocalId>` tables from legacy `Checker`
//! (`02-fcu-and-concurrency.md` §2.4).

use bitflags::bitflags;
use body_ir::LocalIdx;
use comptime_vm::{CodeHandleId, SlotCellId};
use rustc_hash::FxHashMap;
use semantic_pool::{InferTermId, OptSymId, RuntimeAtom, SymId, TermId, TypeRef};

/// Sentinel indicating no cold extra entry is attached to a [`LocalSlot`].
pub const NO_COLD_EXTRA: u32 = u32::MAX;

/// Sentinel indicating a [`LocalSlot`]'s type is already frozen (not an active [`InferTermId`]).
pub const NO_INFER_TY: u32 = u32::MAX;

/// Sentinel indicating a synthetic temporary local with no source `ItemLocalId`.
pub const NO_HIR_LOCAL: u32 = u32::MAX;

bitflags! {
    /// Compact 32-bit flags for a single [`LocalSlot`].
    #[repr(transparent)]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub struct LocalSlotFlags: u32 {
        const IMMUTABLE        = 1 << 0;
        const PARAM            = 1 << 1;
        const ENV_PARAM        = 1 << 2;
        const COMPTIME         = 1 << 3;
        const OPEN_STAGED      = 1 << 4;
        const OPEN_MEMBER      = 1 << 5;
        const ANY_RESULT_CODE  = 1 << 6;
        const QUOTE_HOLE       = 1 << 7;
        const CAPTURED         = 1 << 8;
        const LOOP_LABEL       = 1 << 9;
        const SYNTHETIC        = 1 << 10;
        const PATTERN_OBSERVE  = 1 << 11;
        const STACK_POOL_GUARD = 1 << 12;
        const ADDRESS_TAKEN    = 1 << 13;
        const RECOVERY_ONLY        = 1 << 14;
        const CONTEXT_PORT         = 1 << 15;
        const QUOTE_CAPTURE        = 1 << 16;
        const NEEDS_INPUT          = 1 << 17;
        const LEXICAL_STORAGE      = 1 << 18;
        const IMMUTABLE_STATIC_PTR = 1 << 19;
    }
}

/// Exact 32-byte dense per-local slot (2 slots per 64B cache line, zero heap indirection).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalSlot {
    /// Frozen or current `TypeRef { core, env }` (8B).
    pub ty: TypeRef,
    /// Active unit-local `InferTermId.0` during bidirectional elaboration, or `NO_INFER_TY` (4B).
    pub infer_ty: u32,
    /// Monotonic write version incremented on assignment/addr-of/capture to invalidate
    /// occurrence-typing and input facts (4B).
    pub write_version: u32,
    /// Dense bitflags replacing legacy boolean/set maps (4B).
    pub flags: LocalSlotFlags,
    /// Index into sparse `LocalTable::extras`, or `NO_COLD_EXTRA` (4B).
    pub cold_extra: u32,
    /// Source `ItemLocalId` within current HIR owner, or `NO_HIR_LOCAL` (4B).
    pub hir_local: u32,
    /// Optional interned local variable name (4B).
    pub name: OptSymId,
}

const _: () = {
    assert!(std::mem::size_of::<LocalSlot>() == 32);
    assert!(std::mem::align_of::<LocalSlot>() == 4);
};

impl LocalSlot {
    #[inline]
    pub fn new(ty: TypeRef, flags: LocalSlotFlags, hir_local: u32, name: OptSymId) -> Self {
        Self {
            ty,
            infer_ty: NO_INFER_TY,
            write_version: 0,
            flags,
            cold_extra: NO_COLD_EXTRA,
            hir_local,
            name,
        }
    }

    #[inline]
    pub fn infer_term_id(&self) -> Option<InferTermId> {
        (self.infer_ty != NO_INFER_TY).then_some(InferTermId(self.infer_ty))
    }

    #[inline]
    pub fn is_mutable(&self) -> bool {
        !self.flags.contains(LocalSlotFlags::IMMUTABLE)
    }

    #[inline]
    pub fn is_comptime(&self) -> bool {
        self.flags.contains(LocalSlotFlags::COMPTIME)
    }
}

/// Sparse cold side payload for rare local annotations (CMTT handles, refined occurrence-typing
/// views, runtime dependency atoms, comptime mutable value-reference cells).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalExtra {
    pub code_handle: Option<CodeHandleId>,
    pub pattern_handle: Option<CodeHandleId>,
    pub type_views: Vec<TypeRef>,
    pub refined_ty: Option<TypeRef>,
    pub runtime_atom: Option<RuntimeAtom>,
    /// Constructor supplying a field's original stable runtime binding.
    /// Only valid while the record is unmodified and has no aliases.
    pub record_init: Option<body_ir::ExprId>,
    pub comptime_cell: Option<SlotCellId>,
    pub comptime_const_val: Option<TermId>,
    /// Symbolic rigid identity for a `comptime` parameter local in an open `FnBody`, used to
    /// propagate dependent-parameter substitutions across forwarding calls (`defer Parse(format)`).
    pub dep_rigid: Option<TermId>,
}

/// Per-unit dense local variable table with lexical name scope stack.
#[derive(Clone, Debug, Default)]
pub struct LocalTable {
    pub slots: Vec<LocalSlot>,
    pub extras: Vec<LocalExtra>,
    /// Maps HIR `ItemLocalId.raw()` within the current owner to dense `LocalIdx`.
    pub hir_to_local: FxHashMap<u32, LocalIdx>,
    /// Lexical name stack (`(SymId, LocalIdx, scope_depth)`) supporting shadowing & O(1) scope pop.
    pub name_scopes: Vec<(SymId, LocalIdx, u16)>,
    pub scope_depth: u16,
    pub next_temp: u32,
}

impl LocalTable {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    #[inline]
    pub fn get(&self, idx: LocalIdx) -> Option<&LocalSlot> {
        self.slots.get(idx.index())
    }

    #[inline]
    pub fn get_mut(&mut self, idx: LocalIdx) -> Option<&mut LocalSlot> {
        self.slots.get_mut(idx.index())
    }

    pub fn push_scope(&mut self) {
        self.scope_depth = self.scope_depth.saturating_add(1);
    }

    pub fn pop_scope(&mut self) {
        let cur = self.scope_depth;
        while let Some(&(_, _, depth)) = self.name_scopes.last() {
            if depth >= cur {
                self.name_scopes.pop();
            } else {
                break;
            }
        }
        self.scope_depth = self.scope_depth.saturating_sub(1);
    }

    /// Allocate a new dense local slot and register its `hir_local` & lexical `name` bindings.
    pub fn push_slot(&mut self, slot: LocalSlot) -> LocalIdx {
        let idx = LocalIdx::from_usize(self.slots.len());
        if slot.hir_local != NO_HIR_LOCAL {
            self.hir_to_local.insert(slot.hir_local, idx);
        }
        if let Some(sym) = slot.name.get() {
            self.name_scopes.push((sym, idx, self.scope_depth));
        }
        self.slots.push(slot);
        idx
    }

    /// Look up a local by its HIR `ItemLocalId`.
    #[inline]
    pub fn lookup_hir(&self, hir_local: u32) -> Option<LocalIdx> {
        self.hir_to_local.get(&hir_local).copied()
    }

    /// Look up the innermost visible lexical local bound to `name`.
    #[inline]
    pub fn lookup_name(&self, name: SymId) -> Option<LocalIdx> {
        for &(sym, idx, _) in self.name_scopes.iter().rev() {
            if sym == name {
                return Some(idx);
            }
        }
        None
    }

    /// Returns `true` iff `idx` is still live in an active enclosing lexical scope
    /// (preserving hygienic shadowing while rejecting locals from popped blocks).
    #[inline]
    pub fn is_local_in_active_scope(&self, idx: LocalIdx) -> bool {
        self.name_scopes.iter().any(|&(_, loc, _)| loc == idx)
    }

    /// Bump a local's `write_version` (on mutation, capture, or address-of) and return the
    /// previous slot snapshot for [`crate::undo::LocalUndoLog`].
    pub fn bump_write_version(&mut self, idx: LocalIdx) -> Option<LocalSlot> {
        let slot = self.slots.get_mut(idx.index())?;
        let prev = *slot;
        slot.write_version = slot.write_version.saturating_add(1);
        Some(prev)
    }

    /// Return or allocate the sparse [`LocalExtra`] payload for `idx`.
    pub fn extra_mut(&mut self, idx: LocalIdx) -> &mut LocalExtra {
        let slot = &mut self.slots[idx.index()];
        if slot.cold_extra == NO_COLD_EXTRA {
            let extra_idx = self.extras.len() as u32;
            self.extras.push(LocalExtra::default());
            slot.cold_extra = extra_idx;
        }
        let extra_idx = slot.cold_extra as usize;
        &mut self.extras[extra_idx]
    }

    #[inline]
    pub fn extra(&self, idx: LocalIdx) -> Option<&LocalExtra> {
        let slot = self.slots.get(idx.index())?;
        if slot.cold_extra == NO_COLD_EXTRA {
            None
        } else {
            self.extras.get(slot.cold_extra as usize)
        }
    }

    /// Return the effective type of `idx`, honoring any active occurrence-typing refinement.
    #[inline]
    pub fn effective_ty(&self, idx: LocalIdx) -> Option<TypeRef> {
        let slot = self.slots.get(idx.index())?;
        if let Some(extra) = self.extra(idx) {
            if let Some(refined) = extra.refined_ty {
                return Some(refined);
            }
        }
        Some(slot.ty)
    }

    #[inline]
    pub fn alloc_temp_id(&mut self) -> u32 {
        let id = self.next_temp;
        self.next_temp = self.next_temp.saturating_add(1);
        id
    }
}
