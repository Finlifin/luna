//! Flat unit-local [`ComptimeSlots`] implementing no-pointer comptime value-reference
//! semantics (`03-body-ir-and-comptime.md` §三.3.2 & `AGENTS.md` §5).
//!
//! Key invariants:
//! - ZERO comptime pointers (`*self`, `.ref`, `.*` never exist here).
//! - ZERO `Arc<Mutex<_>>` heap locks per local variable.
//! - ZERO runtime `Copy`/`Clone` trait requirements for comptime `self` mutable receivers.
//! - In-place mutation of nested struct/record/tuple/list slots via lazy `MutAggregate`
//!   promotion, eliminating O(N^2) re-interning on loops while freezing cleanly back to
//!   canonical `TermId` on boundary crossing (`freeze_to_term`).

use body_ir::{FieldOwner, LocalIdx, PlaceField};
use semantic_pool::{
    DeclId, OptDeclId, SemanticPool, Sort, SymId, TermData, TermId, TermKey, ThreadId, TypeRef,
};
use smallvec::SmallVec;

use crate::error::{VmError, VmResult};
use crate::value::{SlotRefId, VmVal, VmValTag};

/// Maximum nested projection depth for a [`SlotRefMeta`] path (matching legacy depth budget).
pub const MAX_REF_PATH_DEPTH: usize = 128;

/// Index into [`ComptimeSlots::mut_aggs`].
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MutAggId(pub u32);

impl MutAggId {
    #[inline(always)]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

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

/// Descriptor for an active comptime value-reference (`16 B`, Pod).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotRefMeta {
    pub cell: u32,
    pub path_start: u32,
    pub path_len: u16,
    /// `false` for `ArgumentPassing::ComptimeReferenceNoRebind` (forbids whole-slot rebind,
    /// permits field/element mutation).
    pub rebind: bool,
    pub _pad: u8,
}

/// Storage state of a [`SlotCell`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellState {
    Uninit,
    Frozen(TermId),
    Mutable(MutAggId),
}

/// Single mutable local cell in [`ComptimeSlots`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotCell {
    pub state: CellState,
    pub ty: TypeRef,
    pub frame_depth: u16,
    /// Anti-reentrancy borrow lock (replaces `Mutex::try_lock` with an O(1) boolean).
    pub locked: bool,
}

/// Child element stored inside an in-place mutable [`MutAggregate`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MutFieldVal {
    Frozen(TermId),
    Nested(MutAggId),
}

/// Lazily promoted in-place mutable aggregate container inside [`ComptimeSlots`].
///
/// Allows O(1) field/element writes and list pushes in comptime loops without
/// O(N^2) re-interning into `SemanticPool` on every step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MutAggregate {
    Nominal {
        ty: TermId,
        decl: OptDeclId,
        variant: Option<u32>,
        fields: Vec<MutFieldVal>,
    },
    Record {
        names: SmallVec<[SymId; 4]>,
        fields: Vec<MutFieldVal>,
    },
    Tuple {
        elems: Vec<MutFieldVal>,
    },
    List {
        ty: TermId,
        elems: Vec<MutFieldVal>,
    },
}

/// Policy controlling how [`ComptimeSlots::freeze_to_term`] handles [`VmValTag::SlotRef`]
/// and [`VmValTag::AbstractParam`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreezeMode {
    /// Strict boundary (e.g. escaping return value of non-value position, memo key, or
    /// asserting no raw `SlotRef` leaks): rejects `SlotRef`, `Code`, `AbstractParam`, `Uninit`.
    StrictClosed,
    /// Strict boundary allowing definition-side `AbstractParam` (encoded as `TermKey::Rigid`),
    /// but strictly rejecting `SlotRef` and `Code`.
    StrictAllowAbstract,
    /// Reads/materializes a `SlotRef` by value into an immutable `TermId`, caching the frozen
    /// `TermId` on full-cell freeze; still strictly rejects `Code`, `AbstractParam`, `Uninit`.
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
    mut_aggs: Vec<MutAggregate>,
}

impl ComptimeSlots {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.cells.clear();
        self.refs.clear();
        self.path_segs.clear();
        self.mut_aggs.clear();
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
    ///
    /// Note: `mut_aggs` may be referenced by surviving caller cells updated during the callee,
    /// so `mut_aggs` lives until the top-level unit completes (or `clear()`).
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

    /// Allocate a new mutable local cell in the current frame.
    pub fn alloc_cell(
        &mut self,
        initial: CellState,
        ty: TypeRef,
        frame_depth: u16,
        max_slots: usize,
    ) -> VmResult<SlotCellId> {
        if self.cells.len() >= max_slots {
            return Err(VmError::SlotLimitExceeded { limit: max_slots });
        }
        let id = SlotCellId(self.cells.len() as u32);
        self.cells.push(SlotCell {
            state: initial,
            ty,
            frame_depth,
            locked: false,
        });
        Ok(id)
    }

    /// Create a root [`SlotRefId`] pointing directly to `cell` with empty projection path.
    pub fn make_root_ref(&mut self, cell: SlotCellId, rebind: bool) -> SlotRefId {
        let id = SlotRefId(self.refs.len() as u32);
        self.refs.push(SlotRefMeta {
            cell: cell.0,
            path_start: self.path_segs.len() as u32,
            path_len: 0,
            rebind,
            _pad: 0,
        });
        id
    }

    /// Project a nested field/element reference from an existing [`SlotRefId`].
    ///
    /// Preserves the root cell and concatenates `extra_segs`, enforcing `MAX_REF_PATH_DEPTH`.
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
        self.refs.push(SlotRefMeta {
            cell: meta.cell,
            path_start,
            path_len: new_len as u16,
            rebind,
            _pad: 0,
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
        let path_start = self.path_segs.len() as u32;
        self.path_segs.extend_from_slice(path);
        let id = SlotRefId(self.refs.len() as u32);
        self.refs.push(SlotRefMeta {
            cell: cell.0,
            path_start,
            path_len: path.len() as u16,
            rebind,
            _pad: 0,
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

    /// Read the immutable `TermId` currently held in a whole [`SlotCellId`].
    ///
    /// If the cell is `Mutable(agg)`, freezes it into `SemanticPool` and caches `Frozen(term)`.
    pub fn read_cell_term(
        &mut self,
        pool: &SemanticPool,
        tid: ThreadId,
        cell_id: SlotCellId,
        local_hint: LocalIdx,
    ) -> VmResult<TermId> {
        let cell = *self
            .cells
            .get(cell_id.index())
            .ok_or(VmError::UninitLocal(local_hint))?;
        match cell.state {
            CellState::Uninit => Err(VmError::UninitLocal(local_hint)),
            CellState::Frozen(term) => Ok(term),
            CellState::Mutable(agg_id) => {
                let term = self.freeze_agg(pool, tid, agg_id)?;
                self.cells[cell_id.index()].state = CellState::Frozen(term);
                Ok(term)
            }
        }
    }

    /// Write a whole immutable `TermId` directly into a [`SlotCellId`].
    pub fn write_cell_term(&mut self, cell_id: SlotCellId, value: TermId) -> VmResult<()> {
        let cell = self
            .cells
            .get_mut(cell_id.index())
            .ok_or(VmError::EscapedValueReference)?;
        if cell.locked {
            return Err(VmError::AliasedMutableBorrow);
        }
        cell.state = CellState::Frozen(value);
        Ok(())
    }

    /// Read the current immutable `TermId` at a [`SlotRefId`] (following any field path).
    pub fn read_ref_term(
        &mut self,
        pool: &SemanticPool,
        tid: ThreadId,
        ref_id: SlotRefId,
    ) -> VmResult<TermId> {
        let meta = self.ref_meta(ref_id)?;
        let cell_id = SlotCellId(meta.cell);
        if meta.path_len == 0 {
            return self.read_cell_term(pool, tid, cell_id, LocalIdx::NONE);
        }
        let path: SmallVec<[FieldPathSeg; 8]> = self.ref_path(meta).iter().copied().collect();
        self.read_cell_path_term(pool, tid, cell_id, &path)
    }

    /// Read a nested field path from `cell_id` as an immutable `TermId`.
    pub fn read_cell_path_term(
        &mut self,
        pool: &SemanticPool,
        tid: ThreadId,
        cell_id: SlotCellId,
        path: &[FieldPathSeg],
    ) -> VmResult<TermId> {
        let state = self
            .cells
            .get(cell_id.index())
            .ok_or(VmError::EscapedValueReference)?
            .state;
        match state {
            CellState::Uninit => Err(VmError::UninitLocal(LocalIdx::NONE)),
            CellState::Frozen(mut cur) => {
                for &seg in path {
                    cur = read_term_field(pool, cur, seg)?;
                }
                Ok(cur)
            }
            CellState::Mutable(mut agg_id) => {
                for (i, &seg) in path.iter().enumerate() {
                    let child = self.read_agg_field(agg_id, seg)?;
                    match child {
                        MutFieldVal::Frozen(mut cur) => {
                            for &rest_seg in &path[i + 1..] {
                                cur = read_term_field(pool, cur, rest_seg)?;
                            }
                            return Ok(cur);
                        }
                        MutFieldVal::Nested(next_agg) => {
                            agg_id = next_agg;
                        }
                    }
                }
                self.freeze_agg(pool, tid, agg_id)
            }
        }
    }

    /// Assign `value` through a [`SlotRefId`] (optionally appending `extra_path` field steps).
    ///
    /// Enforces `rebind` permission when writing the whole reference (`path_len == 0 && extra_path.is_empty()`),
    /// checks anti-aliasing lock, validates every `FieldOwner` + index step, and mutates in-place!
    pub fn write_ref(
        &mut self,
        pool: &SemanticPool,
        ref_id: SlotRefId,
        extra_path: &[FieldPathSeg],
        value: TermId,
        local_hint: LocalIdx,
    ) -> VmResult<()> {
        let meta = self.ref_meta(ref_id)?;
        let total_len = (meta.path_len as usize) + extra_path.len();
        if total_len > MAX_REF_PATH_DEPTH {
            return Err(VmError::ReferenceDepthExceeded);
        }
        if total_len == 0 {
            if !meta.rebind {
                return Err(VmError::NoRebindAllowed(local_hint));
            }
            return self.write_cell_term(SlotCellId(meta.cell), value);
        }
        let mut full_path: SmallVec<[FieldPathSeg; 8]> = SmallVec::with_capacity(total_len);
        full_path.extend_from_slice(self.ref_path(meta));
        full_path.extend_from_slice(extra_path);
        self.write_cell_path(pool, SlotCellId(meta.cell), &full_path, value)
    }

    /// Mutate a nested field/element path inside `cell_id` in-place (promoting `Frozen`
    /// aggregates lazily into `MutAggregate` without copying unrelated fields or re-interning).
    pub fn write_cell_path(
        &mut self,
        pool: &SemanticPool,
        cell_id: SlotCellId,
        path: &[FieldPathSeg],
        value: TermId,
    ) -> VmResult<()> {
        if path.is_empty() {
            return self.write_cell_term(cell_id, value);
        }
        if path.len() > MAX_REF_PATH_DEPTH {
            return Err(VmError::ReferenceDepthExceeded);
        }

        let cell_idx = cell_id.index();
        if cell_idx >= self.cells.len() {
            return Err(VmError::EscapedValueReference);
        }
        if self.cells[cell_idx].locked {
            return Err(VmError::AliasedMutableBorrow);
        }
        self.cells[cell_idx].locked = true;

        let res = self.write_cell_path_locked(pool, cell_idx, path, value);
        self.cells[cell_idx].locked = false;
        res
    }

    fn write_cell_path_locked(
        &mut self,
        pool: &SemanticPool,
        cell_idx: usize,
        path: &[FieldPathSeg],
        value: TermId,
    ) -> VmResult<()> {
        let root_agg = match self.cells[cell_idx].state {
            CellState::Uninit => return Err(VmError::UninitLocal(LocalIdx::NONE)),
            CellState::Mutable(id) => id,
            CellState::Frozen(term) => {
                let agg_id = self.promote_term_to_mut_agg(pool, term)?;
                self.cells[cell_idx].state = CellState::Mutable(agg_id);
                agg_id
            }
        };

        let mut cur_agg = root_agg;
        for &seg in &path[..path.len() - 1] {
            let child = self.read_agg_field(cur_agg, seg)?;
            let next_agg = match child {
                MutFieldVal::Nested(id) => id,
                MutFieldVal::Frozen(child_term) => {
                    let promoted = self.promote_term_to_mut_agg(pool, child_term)?;
                    self.write_agg_field(cur_agg, seg, MutFieldVal::Nested(promoted))?;
                    promoted
                }
            };
            cur_agg = next_agg;
        }

        let last = path[path.len() - 1];
        self.write_agg_field(cur_agg, last, MutFieldVal::Frozen(value))
    }

    /// Push an element in-place onto a comptime list stored in a `SlotRef` (O(1) amortized,
    /// zero O(N^2) re-interning, zero runtime `Copy`/`Clone`).
    pub fn list_push_ref(
        &mut self,
        pool: &SemanticPool,
        ref_id: SlotRefId,
        elem: TermId,
    ) -> VmResult<()> {
        let meta = self.ref_meta(ref_id)?;
        let cell_idx = meta.cell as usize;
        if cell_idx >= self.cells.len() {
            return Err(VmError::EscapedValueReference);
        }
        if self.cells[cell_idx].locked {
            return Err(VmError::AliasedMutableBorrow);
        }
        let path: SmallVec<[FieldPathSeg; 8]> = self.ref_path(meta).iter().copied().collect();
        self.cells[cell_idx].locked = true;
        let res = self.list_push_locked(pool, cell_idx, &path, elem);
        self.cells[cell_idx].locked = false;
        res
    }

    fn list_push_locked(
        &mut self,
        pool: &SemanticPool,
        cell_idx: usize,
        path: &[FieldPathSeg],
        elem: TermId,
    ) -> VmResult<()> {
        let target_agg = self.ensure_mut_agg_at_path(pool, cell_idx, path)?;
        match &mut self.mut_aggs[target_agg.index()] {
            MutAggregate::List { elems, .. } => {
                elems.push(MutFieldVal::Frozen(elem));
                Ok(())
            }
            MutAggregate::Tuple { elems } => {
                elems.push(MutFieldVal::Frozen(elem));
                Ok(())
            }
            _ => Err(VmError::TypeMismatch {
                expected: "list or tuple aggregate",
                detail: "cannot push element to non-list aggregate".into(),
            }),
        }
    }

    /// Pop the last element in-place from a comptime list stored in a `SlotRef`.
    pub fn list_pop_ref(
        &mut self,
        pool: &SemanticPool,
        tid: ThreadId,
        ref_id: SlotRefId,
    ) -> VmResult<Option<TermId>> {
        let meta = self.ref_meta(ref_id)?;
        let cell_idx = meta.cell as usize;
        if cell_idx >= self.cells.len() {
            return Err(VmError::EscapedValueReference);
        }
        if self.cells[cell_idx].locked {
            return Err(VmError::AliasedMutableBorrow);
        }
        let path: SmallVec<[FieldPathSeg; 8]> = self.ref_path(meta).iter().copied().collect();
        self.cells[cell_idx].locked = true;
        let popped = (|| -> VmResult<Option<MutFieldVal>> {
            let target_agg = self.ensure_mut_agg_at_path(pool, cell_idx, &path)?;
            match &mut self.mut_aggs[target_agg.index()] {
                MutAggregate::List { elems, .. } | MutAggregate::Tuple { elems } => Ok(elems.pop()),
                _ => Err(VmError::TypeMismatch {
                    expected: "list or tuple aggregate",
                    detail: "cannot pop element from non-list aggregate".into(),
                }),
            }
        })();
        self.cells[cell_idx].locked = false;
        match popped? {
            None => Ok(None),
            Some(MutFieldVal::Frozen(t)) => Ok(Some(t)),
            Some(MutFieldVal::Nested(agg)) => Ok(Some(self.freeze_agg(pool, tid, agg)?)),
        }
    }

    /// Return the current length of a list/tuple/aggregate stored behind a `SlotRef` without
    /// forcing full re-interning.
    pub fn list_len_ref(&self, pool: &SemanticPool, ref_id: SlotRefId) -> VmResult<usize> {
        let meta = self.ref_meta(ref_id)?;
        let cell = self.cell(SlotCellId(meta.cell))?;
        let path = self.ref_path(meta);
        match cell.state {
            CellState::Uninit => Err(VmError::UninitLocal(LocalIdx::NONE)),
            CellState::Frozen(mut cur) => {
                for &seg in path {
                    cur = read_term_field(pool, cur, seg)?;
                }
                term_sequence_len(pool, cur)
            }
            CellState::Mutable(mut agg_id) => {
                for (i, &seg) in path.iter().enumerate() {
                    match self.read_agg_field(agg_id, seg)? {
                        MutFieldVal::Frozen(mut cur) => {
                            for &rest in &path[i + 1..] {
                                cur = read_term_field(pool, cur, rest)?;
                            }
                            return term_sequence_len(pool, cur);
                        }
                        MutFieldVal::Nested(next) => agg_id = next,
                    }
                }
                match &self.mut_aggs[agg_id.index()] {
                    MutAggregate::List { elems, .. } | MutAggregate::Tuple { elems } => {
                        Ok(elems.len())
                    }
                    MutAggregate::Nominal { fields, .. } | MutAggregate::Record { fields, .. } => {
                        Ok(fields.len())
                    }
                }
            }
        }
    }

    fn ensure_mut_agg_at_path(
        &mut self,
        pool: &SemanticPool,
        cell_idx: usize,
        path: &[FieldPathSeg],
    ) -> VmResult<MutAggId> {
        let root_agg = match self.cells[cell_idx].state {
            CellState::Uninit => return Err(VmError::UninitLocal(LocalIdx::NONE)),
            CellState::Mutable(id) => id,
            CellState::Frozen(term) => {
                let agg_id = self.promote_term_to_mut_agg(pool, term)?;
                self.cells[cell_idx].state = CellState::Mutable(agg_id);
                agg_id
            }
        };
        let mut cur_agg = root_agg;
        for &seg in path {
            let child = self.read_agg_field(cur_agg, seg)?;
            let next_agg = match child {
                MutFieldVal::Nested(id) => id,
                MutFieldVal::Frozen(child_term) => {
                    let promoted = self.promote_term_to_mut_agg(pool, child_term)?;
                    self.write_agg_field(cur_agg, seg, MutFieldVal::Nested(promoted))?;
                    promoted
                }
            };
            cur_agg = next_agg;
        }
        Ok(cur_agg)
    }

    /// Strict freeze boundary converting a [`VmVal`] to a canonical immutable [`TermId`].
    ///
    /// Enforces `03-body-ir-and-comptime.md` §三.3.2 & `AGENTS.md` §5:
    /// - Rejects escaped `SlotRef` under `Strict*` modes (`VmError::EscapedValueReference`).
    /// - Rejects `Code` handles unconditionally (`VmError::EscapedCodeHandle`).
    /// - Rejects `Uninit` unconditionally.
    pub fn freeze_to_term(
        &mut self,
        pool: &SemanticPool,
        tid: ThreadId,
        val: VmVal,
        mode: FreezeMode,
    ) -> VmResult<TermId> {
        match val.tag {
            VmValTag::Term => Ok(TermId(val.payload)),
            VmValTag::SlotRef => match mode {
                FreezeMode::StrictClosed | FreezeMode::StrictAllowAbstract => {
                    Err(VmError::EscapedValueReference)
                }
                FreezeMode::MaterializeClosed | FreezeMode::MaterializeAllowAbstract => {
                    self.read_ref_term(pool, tid, SlotRefId(val.payload))
                }
            },
            VmValTag::Code => Err(VmError::EscapedCodeHandle),
            VmValTag::AbstractParam => match mode {
                FreezeMode::StrictAllowAbstract | FreezeMode::MaterializeAllowAbstract => Ok(pool
                    .intern_term(
                        tid,
                        &TermKey::Rigid {
                            decl: DeclId(val.payload),
                            sort: Sort::ComptimeValue,
                        },
                    )),
                FreezeMode::StrictClosed | FreezeMode::MaterializeClosed => {
                    Err(VmError::AbstractParameterNotClosed(DeclId(val.payload)))
                }
            },
            VmValTag::Uninit => Err(VmError::UninitLocal(LocalIdx::NONE)),
        }
    }

    fn promote_term_to_mut_agg(&mut self, pool: &SemanticPool, term: TermId) -> VmResult<MutAggId> {
        let agg = match pool.view(term) {
            TermData::ValNominal {
                ty,
                variant,
                fields,
            } => {
                let decl = match pool.view(ty) {
                    TermData::Nominal { decl, .. } => decl.some(),
                    _ => OptDeclId::NONE,
                };
                MutAggregate::Nominal {
                    ty,
                    decl,
                    variant,
                    fields: fields.into_iter().map(MutFieldVal::Frozen).collect(),
                }
            }
            TermData::ValRecord(entries) => {
                let mut names = SmallVec::with_capacity(entries.len());
                let mut fields = Vec::with_capacity(entries.len());
                for (name, val) in entries {
                    names.push(name);
                    fields.push(MutFieldVal::Frozen(val));
                }
                MutAggregate::Record { names, fields }
            }
            TermData::ValTuple(items) => MutAggregate::Tuple {
                elems: items.into_iter().map(MutFieldVal::Frozen).collect(),
            },
            TermData::ValListConcat { ty, parts } => {
                let mut elems = Vec::new();
                flatten_list_parts(pool, &parts, &mut elems);
                MutAggregate::List { ty, elems }
            }
            other => {
                return Err(VmError::TypeMismatch {
                    expected: "mutable aggregate (struct/record/tuple/list)",
                    detail: format!("cannot project/mutate into {other:?}"),
                });
            }
        };
        let id = MutAggId(self.mut_aggs.len() as u32);
        self.mut_aggs.push(agg);
        Ok(id)
    }

    fn read_agg_field(&self, agg_id: MutAggId, seg: FieldPathSeg) -> VmResult<MutFieldVal> {
        let agg = self
            .mut_aggs
            .get(agg_id.index())
            .ok_or(VmError::EscapedValueReference)?;
        let idx = seg.field_index as usize;
        match agg {
            MutAggregate::Nominal { decl, fields, .. } => {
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
            MutAggregate::Record { fields, .. } => {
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
            MutAggregate::Tuple { elems } | MutAggregate::List { elems, .. } => {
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
        }
    }

    fn write_agg_field(
        &mut self,
        agg_id: MutAggId,
        seg: FieldPathSeg,
        val: MutFieldVal,
    ) -> VmResult<()> {
        let agg = self
            .mut_aggs
            .get_mut(agg_id.index())
            .ok_or(VmError::EscapedValueReference)?;
        let idx = seg.field_index as usize;
        match agg {
            MutAggregate::Nominal { decl, fields, .. } => {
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
            MutAggregate::Record { fields, .. } => {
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
            MutAggregate::Tuple { elems } | MutAggregate::List { elems, .. } => {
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
        }
    }

    fn freeze_agg(&self, pool: &SemanticPool, tid: ThreadId, agg_id: MutAggId) -> VmResult<TermId> {
        let agg = self
            .mut_aggs
            .get(agg_id.index())
            .ok_or(VmError::EscapedValueReference)?;
        match agg {
            MutAggregate::Nominal {
                ty,
                variant,
                fields,
                ..
            } => {
                let mut frozen: SmallVec<[TermId; 8]> = SmallVec::with_capacity(fields.len());
                for &fv in fields {
                    frozen.push(self.freeze_field_val(pool, tid, fv)?);
                }
                Ok(pool.intern_term(
                    tid,
                    &TermKey::ValNominal {
                        ty: *ty,
                        variant: *variant,
                        fields: &frozen,
                    },
                ))
            }
            MutAggregate::Record { names, fields } => {
                let mut pairs: SmallVec<[(SymId, TermId); 8]> =
                    SmallVec::with_capacity(fields.len());
                for (&name, &fv) in names.iter().zip(fields.iter()) {
                    pairs.push((name, self.freeze_field_val(pool, tid, fv)?));
                }
                Ok(pool.intern_term(tid, &TermKey::ValRecord(&pairs)))
            }
            MutAggregate::Tuple { elems } => {
                let mut items: SmallVec<[TermId; 8]> = SmallVec::with_capacity(elems.len());
                for &fv in elems {
                    items.push(self.freeze_field_val(pool, tid, fv)?);
                }
                Ok(pool.intern_term(tid, &TermKey::ValTuple(&items)))
            }
            MutAggregate::List { ty, elems } => {
                let mut items: SmallVec<[TermId; 8]> = SmallVec::with_capacity(elems.len());
                for &fv in elems {
                    items.push(self.freeze_field_val(pool, tid, fv)?);
                }
                Ok(pool.intern_term(
                    tid,
                    &TermKey::ValListConcat {
                        ty: *ty,
                        parts: &items,
                    },
                ))
            }
        }
    }

    fn freeze_field_val(
        &self,
        pool: &SemanticPool,
        tid: ThreadId,
        fv: MutFieldVal,
    ) -> VmResult<TermId> {
        match fv {
            MutFieldVal::Frozen(t) => Ok(t),
            MutFieldVal::Nested(agg_id) => self.freeze_agg(pool, tid, agg_id),
        }
    }
}

fn flatten_list_parts(pool: &SemanticPool, parts: &[TermId], out: &mut Vec<MutFieldVal>) {
    for &p in parts {
        match pool.view(p) {
            TermData::ValListConcat { parts: nested, .. } => {
                flatten_list_parts(pool, &nested, out);
            }
            _ => out.push(MutFieldVal::Frozen(p)),
        }
    }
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
            flatten_list_parts(pool, &parts, &mut flat);
            match flat.get(idx) {
                Some(&MutFieldVal::Frozen(t)) => Ok(t),
                _ => Err(VmError::FieldOutOfBounds {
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

fn term_sequence_len(pool: &SemanticPool, term: TermId) -> VmResult<usize> {
    match pool.view(term) {
        TermData::ValListConcat { parts, .. } => {
            let mut flat = Vec::new();
            flatten_list_parts(pool, &parts, &mut flat);
            Ok(flat.len())
        }
        TermData::ValTuple(items) => Ok(items.len()),
        TermData::ValRecord(entries) => Ok(entries.len()),
        TermData::ValNominal { fields, .. } => Ok(fields.len()),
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
