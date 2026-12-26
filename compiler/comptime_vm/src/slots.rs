//! Flat unit-local [`ComptimeSlots`] implementing no-pointer comptime value-reference
//! semantics (`03-body-ir-and-comptime.md` §三.3.4 & `AGENTS.md` §5).
//!
//! Key invariants:
//! - ZERO comptime pointers (`*self`, `.ref`, `.*` never exist here).
//! - ZERO `Arc<Mutex<_>>` heap locks per local variable.
//! - ZERO runtime `Copy`/`Clone` trait requirements for comptime `self` mutable receivers.
//! - Direct 64-bit [`ComptimeVal`] storage in [`SlotCell`]; nested struct/record/tuple/list
//!   mutations promote lazily ONCE from immutable `TermId` into the evaluation-local
//!   [`ComptimeArena`], eliminating O(N^2) re-interning and `SemanticPool` pollution in loops!

use body_ir::{FieldOwner, LocalIdx, PlaceField};
use semantic_pool::{DeclId, OptDeclId, SemanticPool, TermData, TermId, ThreadId, TypeRef};
use smallvec::SmallVec;

use crate::arena::{ArenaObj, ComptimeArena};
use crate::error::{VmError, VmResult};
use crate::value::{ArenaObjKind, ComptimeVal, SlotRefId, VmVal};

/// Maximum nested projection depth for a [`SlotRefMeta`] path (matching legacy depth budget).
pub const MAX_REF_PATH_DEPTH: usize = 128;

/// Index into [`ComptimeSlots::cells`].
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SlotCellId(pub u32);

impl SlotCellId {
    #[inline(always)]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// One field/element projection step inside a [`SlotRefMeta`] path (`8 B`, Pod).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FieldPathSeg {
    /// `DeclId::NONE_RAW` (`u32::MAX`) denotes `FieldOwner::Anonymous` / tuple / list index.
    pub owner: DeclId,
    pub field_index: u32,
}

impl FieldPathSeg {
    #[inline(always)]
    pub const fn anonymous(index: u32) -> Self {
        Self {
            owner: DeclId(DeclId::NONE_RAW),
            field_index: index,
        }
    }

    #[inline(always)]
    pub const fn nominal(decl: DeclId, index: u32) -> Self {
        Self {
            owner: decl,
            field_index: index,
        }
    }

    #[inline(always)]
    pub const fn from_place_field(pf: PlaceField) -> Self {
        match pf.owner {
            FieldOwner::Nominal(d) => Self::nominal(d, pf.index),
            FieldOwner::Anonymous => Self::anonymous(pf.index),
        }
    }

    #[inline(always)]
    pub const fn owner_opt(self) -> Option<DeclId> {
        if self.owner.0 == DeclId::NONE_RAW {
            None
        } else {
            Some(self.owner)
        }
    }
}

/// Descriptor for an active comptime value-reference (`12 B`, Pod).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotRefMeta {
    pub cell: u32,
    pub path_start: u32,
    pub path_len: u16,
    /// `false` for `ArgumentPassing::ComptimeReferenceNoRebind` (forbids whole-slot rebind,
    /// permits field/element mutation).
    pub rebind: bool,
    /// `false` when rooted at an immutable (`let`/`const`) binding (permits reads, rejects writes).
    pub writable: bool,
}

/// Compatibility initial-state wrapper for [`ComptimeSlots::alloc_cell`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellState {
    Uninit,
    Frozen(TermId),
    Val(ComptimeVal),
}

impl CellState {
    #[inline(always)]
    pub const fn into_val(self) -> ComptimeVal {
        match self {
            Self::Uninit => ComptimeVal::UNINIT,
            Self::Frozen(t) => ComptimeVal::term(t),
            Self::Val(v) => v,
        }
    }
}

/// Single mutable local cell in [`ComptimeSlots`], holding a 64-bit [`ComptimeVal`] directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotCell {
    pub val: ComptimeVal,
    pub ty: TypeRef,
    pub frame_depth: u16,
    /// Anti-reentrancy borrow lock (replaces `Mutex::try_lock` with an O(1) boolean).
    pub locked: bool,
    /// Whether this cell backs a mutable (`var`) binding (`false` for immutable `let`/`const`).
    pub writable: bool,
}

/// Policy controlling how [`ComptimeSlots::freeze_to_term`] handles `IMM_SLOT_REF`
/// and `IMM_ABSTRACT_PARAM`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreezeMode {
    /// Strict boundary (e.g. escaping return value of non-value position, memo key, or
    /// asserting no raw `SlotRef` leaks): rejects `SlotRef`, `Code`, `AbstractParam`, `Uninit`.
    StrictClosed,
    /// Strict boundary allowing definition-side `AbstractParam` (encoded as `TermKey::Rigid`),
    /// but strictly rejecting `SlotRef` and `Code`.
    StrictAllowAbstract,
    /// Reads/materializes a `SlotRef` by value into an immutable `TermId`; still strictly
    /// rejects `Code`, `AbstractParam`, `Uninit`.
    MaterializeClosed,
    /// Reads/materializes a `SlotRef` by value and permits `AbstractParam` as `Rigid`.
    MaterializeAllowAbstract,
}

/// Frame truncation watermark for O(1) slot/ref cleanup on call exit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotsCheckpoint {
    pub cells_len: usize,
    pub refs_len: usize,
    pub path_segs_len: usize,
}

/// Unit-local flat mutable storage for comptime locals & value-reference `self` mutation.
#[derive(Clone, Debug, Default)]
pub struct ComptimeSlots {
    cells: Vec<SlotCell>,
    refs: Vec<SlotRefMeta>,
    path_segs: Vec<FieldPathSeg>,
}

impl ComptimeSlots {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.cells.clear();
        self.refs.clear();
        self.path_segs.clear();
    }

    #[inline]
    pub fn checkpoint(&self) -> SlotsCheckpoint {
        SlotsCheckpoint {
            cells_len: self.cells.len(),
            refs_len: self.refs.len(),
            path_segs_len: self.path_segs.len(),
        }
    }

    /// Reclaim cells/refs allocated by an exiting frame in O(1).
    #[inline]
    pub fn rollback_frame(&mut self, cp: SlotsCheckpoint) {
        self.cells.truncate(cp.cells_len);
        self.refs.truncate(cp.refs_len);
        self.path_segs.truncate(cp.path_segs_len);
    }

    #[inline]
    pub fn cell_count(&self) -> usize {
        self.cells.len()
    }

    #[inline]
    pub fn ref_count(&self) -> usize {
        self.refs.len()
    }

    /// Read a cell's raw [`ComptimeVal`] without taking `&mut self` (used for GC root scanning
    /// and positional `comptime` parameter substitution in `resolve_active_type_term`).
    #[inline]
    pub fn peek_cell_val(&self, cell: SlotCellId) -> Option<ComptimeVal> {
        self.cells.get(cell.index()).map(|c| c.val)
    }

    /// Visit every live [`ComptimeVal`] stored in active local slot cells (GC root enumeration).
    #[inline]
    pub fn for_each_cell_val(&self, mut f: impl FnMut(ComptimeVal)) {
        for cell in &self.cells {
            if !cell.val.is_uninit() {
                f(cell.val);
            }
        }
    }

    /// Allocate a new mutable local cell holding `initial` [`ComptimeVal`].
    pub fn alloc_cell_val(
        &mut self,
        initial: ComptimeVal,
        ty: TypeRef,
        frame_depth: u16,
        max_slots: usize,
    ) -> VmResult<SlotCellId> {
        self.alloc_cell_val_with_mutability(initial, ty, frame_depth, max_slots, true)
    }

    /// Allocate a new local cell with explicit `writable` mutability (`true` for `var`,
    /// `false` for immutable `let`/`const`).
    pub fn alloc_cell_val_with_mutability(
        &mut self,
        initial: ComptimeVal,
        ty: TypeRef,
        frame_depth: u16,
        max_slots: usize,
        writable: bool,
    ) -> VmResult<SlotCellId> {
        if self.cells.len() >= max_slots {
            return Err(VmError::SlotLimitExceeded { limit: max_slots });
        }
        let id = SlotCellId(self.cells.len() as u32);
        self.cells.push(SlotCell {
            val: initial,
            ty,
            frame_depth,
            locked: false,
            writable,
        });
        Ok(id)
    }

    /// Compatibility constructor taking [`CellState`].
    pub fn alloc_cell(
        &mut self,
        initial: CellState,
        ty: TypeRef,
        frame_depth: u16,
        max_slots: usize,
    ) -> VmResult<SlotCellId> {
        self.alloc_cell_val(initial.into_val(), ty, frame_depth, max_slots)
    }

    /// Create a root [`SlotRefId`] pointing directly to `cell` with empty projection path.
    pub fn make_root_ref(&mut self, cell: SlotCellId, rebind: bool) -> SlotRefId {
        let writable = self.cells.get(cell.index()).is_none_or(|c| c.writable);
        let id = SlotRefId(self.refs.len() as u32);
        self.refs.push(SlotRefMeta {
            cell: cell.0,
            path_start: self.path_segs.len() as u32,
            path_len: 0,
            rebind: rebind && writable,
            writable,
        });
        id
    }

    /// Project a nested field/element reference from an existing [`SlotRefId`].
    pub fn project_ref(
        &mut self,
        base: SlotRefId,
        extra_segs: &[FieldPathSeg],
        rebind: bool,
    ) -> VmResult<SlotRefId> {
        let meta = self.ref_meta(base)?;
        let new_len = (meta.path_len as usize) + extra_segs.len();
        if new_len > MAX_REF_PATH_DEPTH {
            return Err(VmError::ReferenceDepthExceeded);
        }
        let path_start = self.path_segs.len() as u32;
        let old_start = meta.path_start as usize;
        let old_end = old_start + (meta.path_len as usize);
        self.path_segs.reserve(new_len);
        for i in old_start..old_end {
            let seg = self.path_segs[i];
            self.path_segs.push(seg);
        }
        self.path_segs.extend_from_slice(extra_segs);

        let id = SlotRefId(self.refs.len() as u32);
        let eff_rebind = if extra_segs.is_empty() {
            rebind && meta.rebind && meta.writable
        } else {
            rebind && meta.writable
        };
        self.refs.push(SlotRefMeta {
            cell: meta.cell,
            path_start,
            path_len: new_len as u16,
            rebind: eff_rebind,
            writable: meta.writable,
        });
        Ok(id)
    }

    /// Create a reference directly to `(cell, path)` with `rebind` permission.
    pub fn make_path_ref(
        &mut self,
        cell: SlotCellId,
        path: &[FieldPathSeg],
        rebind: bool,
    ) -> VmResult<SlotRefId> {
        if path.len() > MAX_REF_PATH_DEPTH {
            return Err(VmError::ReferenceDepthExceeded);
        }
        let writable = self.cells.get(cell.index()).is_none_or(|c| c.writable);
        let path_start = self.path_segs.len() as u32;
        self.path_segs.extend_from_slice(path);
        let id = SlotRefId(self.refs.len() as u32);
        self.refs.push(SlotRefMeta {
            cell: cell.0,
            path_start,
            path_len: path.len() as u16,
            rebind: rebind && writable,
            writable,
        });
        Ok(id)
    }

    #[inline]
    pub fn ref_meta(&self, id: SlotRefId) -> VmResult<SlotRefMeta> {
        self.refs
            .get(id.index())
            .copied()
            .ok_or(VmError::EscapedValueReference)
    }

    #[inline]
    pub fn cell(&self, id: SlotCellId) -> VmResult<&SlotCell> {
        self.cells
            .get(id.index())
            .ok_or(VmError::EscapedValueReference)
    }

    #[inline]
    pub fn ref_path(&self, meta: SlotRefMeta) -> &[FieldPathSeg] {
        let start = meta.path_start as usize;
        let end = start + meta.path_len as usize;
        &self.path_segs[start..end]
    }

    // ── Direct ComptimeVal Read / Write (ZERO SemanticPool Interning!) ──────

    /// Read the raw [`ComptimeVal`] stored in `cell_id` (ZERO `SemanticPool` interning!).
    #[inline]
    pub fn read_cell_val(
        &self,
        cell_id: SlotCellId,
        local_hint: LocalIdx,
    ) -> VmResult<ComptimeVal> {
        let cell = self
            .cells
            .get(cell_id.index())
            .ok_or(VmError::UninitLocal(local_hint))?;
        if cell.val.is_uninit() {
            return Err(VmError::UninitLocal(local_hint));
        }
        Ok(cell.val)
    }

    /// Write a whole [`ComptimeVal`] directly into `cell_id` (ZERO `SemanticPool` interning!).
    #[inline]
    pub fn write_cell_val(&mut self, cell_id: SlotCellId, value: ComptimeVal) -> VmResult<()> {
        let cell = self
            .cells
            .get_mut(cell_id.index())
            .ok_or(VmError::EscapedValueReference)?;
        if !cell.writable {
            return Err(VmError::ImmutableSlotWrite(LocalIdx::NONE));
        }
        if cell.locked {
            return Err(VmError::AliasedMutableBorrow);
        }
        cell.val = value;
        Ok(())
    }

    /// Read the current [`ComptimeVal`] at a [`SlotRefId`] without interning into `SemanticPool`.
    pub fn read_ref_val(
        &self,
        arena: &ComptimeArena,
        pool: &SemanticPool,
        ref_id: SlotRefId,
    ) -> VmResult<ComptimeVal> {
        let meta = self.ref_meta(ref_id)?;
        let cell_id = SlotCellId(meta.cell);
        let mut cur = self.read_cell_val(cell_id, LocalIdx::NONE)?;
        if meta.path_len == 0 {
            return Ok(cur);
        }
        for &seg in self.ref_path(meta) {
            cur = read_val_field(arena, pool, cur, seg)?;
        }
        Ok(cur)
    }

    /// Read a nested field path from `cell_id` as a [`ComptimeVal`] (ZERO interning).
    pub fn read_cell_path_val(
        &self,
        arena: &ComptimeArena,
        pool: &SemanticPool,
        cell_id: SlotCellId,
        path: &[FieldPathSeg],
    ) -> VmResult<ComptimeVal> {
        let mut cur = self.read_cell_val(cell_id, LocalIdx::NONE)?;
        for &seg in path {
            cur = read_val_field(arena, pool, cur, seg)?;
        }
        Ok(cur)
    }

    /// Assign a [`ComptimeVal`] through a [`SlotRefId`] (optionally appending `extra_path`).
    ///
    /// Mutates in place inside `ComptimeArena` (promoting immutable `IMM_TERM_ID` ONCE on first write),
    /// with ZERO `SemanticPool` writes!
    pub fn write_ref_val(
        &mut self,
        arena: &mut ComptimeArena,
        pool: &SemanticPool,
        ref_id: SlotRefId,
        extra_path: &[FieldPathSeg],
        value: ComptimeVal,
        local_hint: LocalIdx,
    ) -> VmResult<()> {
        let meta = self.ref_meta(ref_id)?;
        if !meta.writable {
            return Err(VmError::ImmutableSlotWrite(local_hint));
        }
        let total_len = (meta.path_len as usize) + extra_path.len();
        if total_len > MAX_REF_PATH_DEPTH {
            return Err(VmError::ReferenceDepthExceeded);
        }
        if total_len == 0 {
            if !meta.rebind {
                return Err(VmError::NoRebindAllowed(local_hint));
            }
            return self.write_cell_val(SlotCellId(meta.cell), value);
        }
        let mut full_path: SmallVec<[FieldPathSeg; 8]> = SmallVec::with_capacity(total_len);
        full_path.extend_from_slice(self.ref_path(meta));
        full_path.extend_from_slice(extra_path);
        self.write_cell_path_val(arena, pool, SlotCellId(meta.cell), &full_path, value)
    }

    /// Mutate a nested field/element path inside `cell_id` in place in `ComptimeArena`.
    pub fn write_cell_path_val(
        &mut self,
        arena: &mut ComptimeArena,
        pool: &SemanticPool,
        cell_id: SlotCellId,
        path: &[FieldPathSeg],
        value: ComptimeVal,
    ) -> VmResult<()> {
        if path.is_empty() {
            return self.write_cell_val(cell_id, value);
        }
        if path.len() > MAX_REF_PATH_DEPTH {
            return Err(VmError::ReferenceDepthExceeded);
        }
        let cell_idx = cell_id.index();
        if cell_idx >= self.cells.len() {
            return Err(VmError::EscapedValueReference);
        }
        if !self.cells[cell_idx].writable {
            return Err(VmError::ImmutableSlotWrite(LocalIdx::NONE));
        }
        if self.cells[cell_idx].locked {
            return Err(VmError::AliasedMutableBorrow);
        }
        self.cells[cell_idx].locked = true;
        let res = self.write_cell_path_locked(arena, pool, cell_idx, path, value);
        self.cells[cell_idx].locked = false;
        res
    }

    fn write_cell_path_locked(
        &mut self,
        arena: &mut ComptimeArena,
        pool: &SemanticPool,
        cell_idx: usize,
        path: &[FieldPathSeg],
        value: ComptimeVal,
    ) -> VmResult<()> {
        let root_val = self.cells[cell_idx].val;
        if root_val.is_uninit() {
            return Err(VmError::UninitLocal(LocalIdx::NONE));
        }
        let root_handle = ensure_arena_mutable_agg(arena, pool, root_val)?;
        if root_handle != root_val {
            self.cells[cell_idx].val = root_handle;
        }

        let mut cur = root_handle;
        for &seg in &path[..path.len() - 1] {
            let child = read_arena_agg_field(arena, cur, seg)?;
            let next = ensure_arena_mutable_agg(arena, pool, child)?;
            if next != child {
                write_arena_agg_field(arena, cur, seg, next)?;
            }
            cur = next;
        }
        let last = path[path.len() - 1];
        write_arena_agg_field(arena, cur, last, value)
    }

    /// Push a [`ComptimeVal`] in place onto a comptime list behind a `SlotRef` (O(1) amortized,
    /// ZERO `SemanticPool` writes, enforced by `ComptimeArena` memory guardrail).
    pub fn list_push_ref_val(
        &mut self,
        arena: &mut ComptimeArena,
        pool: &SemanticPool,
        ref_id: SlotRefId,
        elem: ComptimeVal,
    ) -> VmResult<()> {
        let meta = self.ref_meta(ref_id)?;
        if !meta.writable {
            return Err(VmError::ImmutableSlotWrite(LocalIdx::NONE));
        }
        let cell_idx = meta.cell as usize;
        if cell_idx >= self.cells.len() {
            return Err(VmError::EscapedValueReference);
        }
        if !self.cells[cell_idx].writable {
            return Err(VmError::ImmutableSlotWrite(LocalIdx::NONE));
        }
        if self.cells[cell_idx].locked {
            return Err(VmError::AliasedMutableBorrow);
        }
        let path: SmallVec<[FieldPathSeg; 8]> = self.ref_path(meta).iter().copied().collect();
        self.cells[cell_idx].locked = true;
        let res = (|| -> VmResult<()> {
            let target = self.ensure_arena_agg_at_path(arena, pool, cell_idx, &path)?;
            arena.charge_bytes(std::mem::size_of::<ComptimeVal>())?;
            match arena.get_mut(target) {
                Some(ArenaObj::List { elems, .. }) | Some(ArenaObj::Tuple { elems }) => {
                    elems.push(elem);
                    Ok(())
                }
                _ => Err(VmError::TypeMismatch {
                    expected: "list or tuple aggregate",
                    detail: "cannot push element to non-list aggregate".into(),
                }),
            }
        })();
        self.cells[cell_idx].locked = false;
        res
    }

    /// Pop the last [`ComptimeVal`] in place from a comptime list behind a `SlotRef` (ZERO interning).
    pub fn list_pop_ref_val(
        &mut self,
        arena: &mut ComptimeArena,
        pool: &SemanticPool,
        ref_id: SlotRefId,
    ) -> VmResult<Option<ComptimeVal>> {
        let meta = self.ref_meta(ref_id)?;
        if !meta.writable {
            return Err(VmError::ImmutableSlotWrite(LocalIdx::NONE));
        }
        let cell_idx = meta.cell as usize;
        if cell_idx >= self.cells.len() {
            return Err(VmError::EscapedValueReference);
        }
        if !self.cells[cell_idx].writable {
            return Err(VmError::ImmutableSlotWrite(LocalIdx::NONE));
        }
        if self.cells[cell_idx].locked {
            return Err(VmError::AliasedMutableBorrow);
        }
        let path: SmallVec<[FieldPathSeg; 8]> = self.ref_path(meta).iter().copied().collect();
        self.cells[cell_idx].locked = true;
        let res = (|| -> VmResult<Option<ComptimeVal>> {
            let target = self.ensure_arena_agg_at_path(arena, pool, cell_idx, &path)?;
            match arena.get_mut(target) {
                Some(ArenaObj::List { elems, .. }) | Some(ArenaObj::Tuple { elems }) => {
                    Ok(elems.pop())
                }
                _ => Err(VmError::TypeMismatch {
                    expected: "list or tuple aggregate",
                    detail: "cannot pop element from non-list aggregate".into(),
                }),
            }
        })();
        self.cells[cell_idx].locked = false;
        res
    }

    /// Return the current length of a list/tuple/aggregate behind a `SlotRef` (ZERO interning).
    pub fn list_len_ref_val(
        &self,
        arena: &ComptimeArena,
        pool: &SemanticPool,
        ref_id: SlotRefId,
    ) -> VmResult<usize> {
        let cur = self.read_ref_val(arena, pool, ref_id)?;
        val_sequence_len(arena, pool, cur)
    }

    fn ensure_arena_agg_at_path(
        &mut self,
        arena: &mut ComptimeArena,
        pool: &SemanticPool,
        cell_idx: usize,
        path: &[FieldPathSeg],
    ) -> VmResult<ComptimeVal> {
        let root_val = self.cells[cell_idx].val;
        if root_val.is_uninit() {
            return Err(VmError::UninitLocal(LocalIdx::NONE));
        }
        let root_handle = ensure_arena_mutable_agg(arena, pool, root_val)?;
        if root_handle != root_val {
            self.cells[cell_idx].val = root_handle;
        }
        let mut cur = root_handle;
        for &seg in path {
            let child = read_arena_agg_field(arena, cur, seg)?;
            let next = ensure_arena_mutable_agg(arena, pool, child)?;
            if next != child {
                write_arena_agg_field(arena, cur, seg, next)?;
            }
            cur = next;
        }
        Ok(cur)
    }

    // ── Boundary Freeze & Term Compatibility Wrappers ───────────────────────

    /// Read the immutable `TermId` currently held in `cell_id` (freezes via `arena` if needed).
    pub fn read_cell_term(
        &mut self,
        arena: &ComptimeArena,
        pool: &SemanticPool,
        tid: ThreadId,
        cell_id: SlotCellId,
        local_hint: LocalIdx,
    ) -> VmResult<TermId> {
        let val = self.read_cell_val(cell_id, local_hint)?;
        arena.freeze_val_to_term(pool, tid, val, false)
    }

    /// Write a whole `TermId` into `cell_id`.
    pub fn write_cell_term(&mut self, cell_id: SlotCellId, value: TermId) -> VmResult<()> {
        self.write_cell_val(cell_id, ComptimeVal::term(value))
    }

    /// Read the current immutable `TermId` at a [`SlotRefId`].
    pub fn read_ref_term(
        &mut self,
        arena: &ComptimeArena,
        pool: &SemanticPool,
        tid: ThreadId,
        ref_id: SlotRefId,
    ) -> VmResult<TermId> {
        let val = self.read_ref_val(arena, pool, ref_id)?;
        arena.freeze_val_to_term(pool, tid, val, false)
    }

    /// Strict freeze boundary converting a [`VmVal`] to a canonical immutable [`TermId`].
    ///
    /// Enforces `03-body-ir-and-comptime.md` §三.3.3 & `AGENTS.md` §5:
    /// - Rejects escaped `SlotRef` under `Strict*` modes (`VmError::EscapedValueReference`).
    /// - Rejects `Code` handles unconditionally (`VmError::EscapedCodeHandle`).
    /// - Rejects `Uninit` unconditionally.
    pub fn freeze_to_term(
        &mut self,
        arena: &ComptimeArena,
        pool: &SemanticPool,
        tid: ThreadId,
        val: VmVal,
        mode: FreezeMode,
    ) -> VmResult<TermId> {
        if let Some(ref_id) = val.as_slot_ref() {
            return match mode {
                FreezeMode::StrictClosed | FreezeMode::StrictAllowAbstract => {
                    Err(VmError::EscapedValueReference)
                }
                FreezeMode::MaterializeClosed => {
                    let v = self.read_ref_val(arena, pool, ref_id)?;
                    arena.freeze_val_to_term(pool, tid, v, false)
                }
                FreezeMode::MaterializeAllowAbstract => {
                    let v = self.read_ref_val(arena, pool, ref_id)?;
                    arena.freeze_val_to_term(pool, tid, v, true)
                }
            };
        }
        let allow_abstract = matches!(
            mode,
            FreezeMode::StrictAllowAbstract | FreezeMode::MaterializeAllowAbstract
        );
        arena.freeze_val_to_term(pool, tid, val, allow_abstract)
    }
}

/// Promote a `ComptimeVal` representing an aggregate (`IMM_TERM_ID` or `ArenaHandle`)
/// into a mutable `ComptimeArena` object (idempotent if already an arena aggregate!).
fn ensure_arena_mutable_agg(
    arena: &mut ComptimeArena,
    pool: &SemanticPool,
    val: ComptimeVal,
) -> VmResult<ComptimeVal> {
    if let Some((kind, _)) = val.as_arena_handle() {
        if matches!(
            kind,
            ArenaObjKind::Struct
                | ArenaObjKind::AnonRecord
                | ArenaObjKind::Tuple
                | ArenaObjKind::List
                | ArenaObjKind::Enum
                | ArenaObjKind::Object
        ) {
            if arena.is_shared(val) {
                return arena.clone_agg_shallow(val);
            }
            return Ok(val);
        }
    }
    if let Some(term) = val.as_term() {
        return match pool.view(term) {
            TermData::ValNominal {
                ty,
                variant,
                fields,
            } => {
                let decl = match pool.view(ty) {
                    TermData::Nominal { decl, .. } => decl.some(),
                    _ => OptDeclId::NONE,
                };
                let fvals: Vec<ComptimeVal> = fields.into_iter().map(ComptimeVal::term).collect();
                if let Some(vidx) = variant {
                    arena.alloc_enum(ty, decl, vidx, fvals)
                } else {
                    arena.alloc_struct(ty, decl, fvals)
                }
            }
            TermData::ValRecord(entries) => {
                let mut names = SmallVec::with_capacity(entries.len());
                let mut fields = Vec::with_capacity(entries.len());
                for (name, v) in entries {
                    names.push(name);
                    fields.push(ComptimeVal::term(v));
                }
                arena.alloc_anon_record(names, fields)
            }
            TermData::ValTuple(items) => {
                let elems: Vec<ComptimeVal> = items.into_iter().map(ComptimeVal::term).collect();
                arena.alloc_tuple(elems)
            }
            TermData::ValListConcat { ty, parts } => {
                let mut elems = Vec::new();
                flatten_list_parts_to_vals(pool, &parts, &mut elems);
                arena.alloc_list(ty, elems)
            }
            other => Err(VmError::TypeMismatch {
                expected: "mutable aggregate (struct/record/tuple/list)",
                detail: format!("cannot project/mutate into {other:?}"),
            }),
        };
    }
    Err(VmError::TypeMismatch {
        expected: "mutable aggregate (struct/record/tuple/list)",
        detail: format!("cannot project/mutate into {val}"),
    })
}

fn flatten_list_parts_to_vals(pool: &SemanticPool, parts: &[TermId], out: &mut Vec<ComptimeVal>) {
    for &p in parts {
        match pool.view(p) {
            TermData::ValListConcat { parts: nested, .. } => {
                flatten_list_parts_to_vals(pool, &nested, out);
            }
            _ => out.push(ComptimeVal::term(p)),
        }
    }
}

fn read_arena_agg_field(
    arena: &ComptimeArena,
    handle: ComptimeVal,
    seg: FieldPathSeg,
) -> VmResult<ComptimeVal> {
    let obj = arena.get(handle).ok_or(VmError::EscapedValueReference)?;
    let idx = seg.field_index as usize;
    match obj {
        ArenaObj::Struct { decl, fields, .. } | ArenaObj::Enum { decl, fields, .. } => {
            if let (Some(expected), Some(actual)) = (seg.owner_opt(), decl.get()) {
                if expected != actual {
                    return Err(VmError::FieldOwnerMismatch {
                        expected: Some(expected),
                        found: Some(actual),
                    });
                }
            }
            fields.get(idx).copied().ok_or(VmError::FieldOutOfBounds {
                index: seg.field_index,
                len: fields.len(),
            })
        }
        ArenaObj::AnonRecord { fields, .. } | ArenaObj::Object { fields, .. } => {
            if let Some(expected) = seg.owner_opt() {
                return Err(VmError::FieldOwnerMismatch {
                    expected: Some(expected),
                    found: None,
                });
            }
            fields.get(idx).copied().ok_or(VmError::FieldOutOfBounds {
                index: seg.field_index,
                len: fields.len(),
            })
        }
        ArenaObj::Tuple { elems } | ArenaObj::List { elems, .. } => {
            if let Some(expected) = seg.owner_opt() {
                return Err(VmError::FieldOwnerMismatch {
                    expected: Some(expected),
                    found: None,
                });
            }
            elems.get(idx).copied().ok_or(VmError::FieldOutOfBounds {
                index: seg.field_index,
                len: elems.len(),
            })
        }
        other => Err(VmError::TypeMismatch {
            expected: "aggregate with fields",
            detail: format!("cannot project field {} on {other:?}", seg.field_index),
        }),
    }
}

fn write_arena_agg_field(
    arena: &mut ComptimeArena,
    handle: ComptimeVal,
    seg: FieldPathSeg,
    val: ComptimeVal,
) -> VmResult<()> {
    let obj = arena
        .get_mut(handle)
        .ok_or(VmError::EscapedValueReference)?;
    let idx = seg.field_index as usize;
    match obj {
        ArenaObj::Struct { decl, fields, .. } | ArenaObj::Enum { decl, fields, .. } => {
            if let (Some(expected), Some(actual)) = (seg.owner_opt(), decl.get()) {
                if expected != actual {
                    return Err(VmError::FieldOwnerMismatch {
                        expected: Some(expected),
                        found: Some(actual),
                    });
                }
            }
            let len = fields.len();
            let slot = fields.get_mut(idx).ok_or(VmError::FieldOutOfBounds {
                index: seg.field_index,
                len,
            })?;
            *slot = val;
            Ok(())
        }
        ArenaObj::AnonRecord { fields, .. } | ArenaObj::Object { fields, .. } => {
            if let Some(expected) = seg.owner_opt() {
                return Err(VmError::FieldOwnerMismatch {
                    expected: Some(expected),
                    found: None,
                });
            }
            let len = fields.len();
            let slot = fields.get_mut(idx).ok_or(VmError::FieldOutOfBounds {
                index: seg.field_index,
                len,
            })?;
            *slot = val;
            Ok(())
        }
        ArenaObj::Tuple { elems } | ArenaObj::List { elems, .. } => {
            if let Some(expected) = seg.owner_opt() {
                return Err(VmError::FieldOwnerMismatch {
                    expected: Some(expected),
                    found: None,
                });
            }
            let len = elems.len();
            let slot = elems.get_mut(idx).ok_or(VmError::FieldOutOfBounds {
                index: seg.field_index,
                len,
            })?;
            *slot = val;
            Ok(())
        }
        other => Err(VmError::TypeMismatch {
            expected: "aggregate with fields",
            detail: format!("cannot write field {} on {other:?}", seg.field_index),
        }),
    }
}

pub(crate) fn read_val_field(
    arena: &ComptimeArena,
    pool: &SemanticPool,
    val: ComptimeVal,
    seg: FieldPathSeg,
) -> VmResult<ComptimeVal> {
    if val.is_arena_handle() {
        return read_arena_agg_field(arena, val, seg);
    }
    if let Some(term) = val.as_term() {
        return Ok(ComptimeVal::term(read_term_field(pool, term, seg)?));
    }
    Err(VmError::TypeMismatch {
        expected: "aggregate with fields",
        detail: format!("cannot project field {} on {val}", seg.field_index),
    })
}

fn read_term_field(pool: &SemanticPool, term: TermId, seg: FieldPathSeg) -> VmResult<TermId> {
    let idx = seg.field_index as usize;
    match pool.view(term) {
        TermData::ValNominal { ty, fields, .. } => {
            if let Some(expected) = seg.owner_opt() {
                if let TermData::Nominal { decl, .. } = pool.view(ty) {
                    if decl != expected {
                        return Err(VmError::FieldOwnerMismatch {
                            expected: Some(expected),
                            found: Some(decl),
                        });
                    }
                }
            }
            fields.get(idx).copied().ok_or(VmError::FieldOutOfBounds {
                index: seg.field_index,
                len: fields.len(),
            })
        }
        TermData::ValRecord(entries) => {
            if let Some(expected) = seg.owner_opt() {
                return Err(VmError::FieldOwnerMismatch {
                    expected: Some(expected),
                    found: None,
                });
            }
            entries
                .get(idx)
                .map(|&(_, v)| v)
                .ok_or(VmError::FieldOutOfBounds {
                    index: seg.field_index,
                    len: entries.len(),
                })
        }
        TermData::ValTuple(items) => {
            if let Some(expected) = seg.owner_opt() {
                return Err(VmError::FieldOwnerMismatch {
                    expected: Some(expected),
                    found: None,
                });
            }
            items.get(idx).copied().ok_or(VmError::FieldOutOfBounds {
                index: seg.field_index,
                len: items.len(),
            })
        }
        TermData::ValListConcat { parts, .. } => {
            if let Some(expected) = seg.owner_opt() {
                return Err(VmError::FieldOwnerMismatch {
                    expected: Some(expected),
                    found: None,
                });
            }
            let mut flat = Vec::new();
            flatten_list_parts_to_vals(pool, &parts, &mut flat);
            match flat.get(idx).and_then(|v| v.as_term()) {
                Some(t) => Ok(t),
                None => Err(VmError::FieldOutOfBounds {
                    index: seg.field_index,
                    len: flat.len(),
                }),
            }
        }
        other => Err(VmError::TypeMismatch {
            expected: "aggregate with fields",
            detail: format!("cannot project field {} on {other:?}", seg.field_index),
        }),
    }
}

pub(crate) fn val_sequence_len(
    arena: &ComptimeArena,
    pool: &SemanticPool,
    val: ComptimeVal,
) -> VmResult<usize> {
    if let Some(obj) = arena.get(val) {
        return match obj {
            ArenaObj::List { elems, .. } | ArenaObj::Tuple { elems } => Ok(elems.len()),
            ArenaObj::Struct { fields, .. }
            | ArenaObj::AnonRecord { fields, .. }
            | ArenaObj::Enum { fields, .. }
            | ArenaObj::Object { fields, .. } => Ok(fields.len()),
            ArenaObj::Str { len, .. } => Ok(*len as usize),
            other => Err(VmError::TypeMismatch {
                expected: "sequence/aggregate",
                detail: format!("cannot get length of {other:?}"),
            }),
        };
    }
    if let Some(term) = val.as_term() {
        return term_sequence_len(pool, term);
    }
    Err(VmError::TypeMismatch {
        expected: "sequence/aggregate",
        detail: format!("cannot get length of {val}"),
    })
}

fn term_sequence_len(pool: &SemanticPool, term: TermId) -> VmResult<usize> {
    match pool.view(term) {
        TermData::ValListConcat { parts, .. } => {
            let mut flat = Vec::new();
            flatten_list_parts_to_vals(pool, &parts, &mut flat);
            Ok(flat.len())
        }
        TermData::ValTuple(items) => Ok(items.len()),
        TermData::ValRecord(entries) => Ok(entries.len()),
        TermData::ValNominal { fields, .. } => Ok(fields.len()),
        TermData::ValString(sym) => Ok(pool.sym_str(sym).len()),
        other => Err(VmError::TypeMismatch {
            expected: "sequence/aggregate",
            detail: format!("cannot get length of {other:?}"),
        }),
    }
}

const _: () = {
    assert!(std::mem::size_of::<FieldPathSeg>() == 8);
    assert!(std::mem::size_of::<SlotRefMeta>() == 12);
};
