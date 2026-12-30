//! Evaluation-local reclaimable [`ComptimeArena`] (`03-body-ir-and-comptime.md` §三.3).
//!
//! Core architectural invariants:
//! - **Zero `SemanticPool` pollution in loops**: All intermediate integers (`BigInt`, boxed 64/128-bit),
//!   floats (`BoxedF64`, `DecimalFloat`), strings (`byte_slab`), lists, tuples, structs, enums,
//!   records, objects, optionals, error results, bitvecs, and closures allocate exclusively in this
//!   private per-evaluation arena.
//! - **Strict pre-allocation guardrail**: Every allocation checks `live_bytes + need <= max_bytes`
//!   BEFORE allocating, returning deterministic [`VmError::ArenaBudgetExhausted`].
//! - **O(1) reclamation**: [`ComptimeArena::reset`] reclaims 100% of temporary objects, recycles
//!   `BigInt` limb buffers into `limb_pool`, and shrinks excess capacity above `retain_cap_bytes`
//!   (default `4 MiB`).
//! - **Boundary-only interning**: Only [`ComptimeArena::freeze_to_term`] crosses into `SemanticPool`.

use comptime_runtime::{Integer, bitvec::BitVec, decimal::DecimalValue};
use semantic_pool::{
    BigIntData, OptDeclId, SemanticPool, SymId, TermData, TermId, TermKey, ThreadId,
};
use smallvec::SmallVec;

use crate::error::{DEFAULT_MAX_ARENA_BYTES, VmError, VmResult};
use crate::value::{ArenaObjKind, ComptimeVal, NarrowKind};

/// Default maximum buffer capacity retained across [`ComptimeArena::reset`] calls (`4 MiB`).
pub const DEFAULT_RETAIN_CAP_BYTES: usize = 4 * 1024 * 1024;

/// Maximum cached `Vec<u32>` buffers held in `limb_pool` across resets.
const MAX_LIMB_POOL_ENTRIES: usize = 64;

/// Evaluation-local object stored in [`ComptimeArena::objs`] (1-based index; index 0 is `Sentinel`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArenaObj {
    Sentinel,
    BoxedI64(i64),
    BoxedU64(u64),
    BoxedIsize(isize),
    BoxedUsize(usize),
    BoxedI128(i128),
    BoxedU128(u128),
    BoxedF64(u64),
    BigInt {
        negative: bool,
        limbs: Vec<u32>,
    },
    DecimalFloat(DecimalValue),
    Str {
        start: u32,
        len: u32,
    },
    List {
        ty: TermId,
        elems: Vec<ComptimeVal>,
    },
    Tuple {
        elems: Vec<ComptimeVal>,
    },
    Struct {
        ty: TermId,
        decl: OptDeclId,
        fields: Vec<ComptimeVal>,
    },
    AnonRecord {
        names: SmallVec<[SymId; 4]>,
        fields: Vec<ComptimeVal>,
    },
    Enum {
        ty: TermId,
        decl: OptDeclId,
        variant: u32,
        fields: Vec<ComptimeVal>,
    },
    Object {
        names: Vec<Option<SymId>>,
        types: Vec<TermId>,
        fields: Vec<ComptimeVal>,
    },
    Optional {
        ty: TermId,
        inner: Option<ComptimeVal>,
    },
    ErrorResult {
        ty: TermId,
        label: Option<TermId>,
        payload: ComptimeVal,
    },
    BitVec {
        width: u32,
        words: Vec<u32>,
    },
    Closure {
        closure_id: u32,
    },
}

impl ArenaObj {
    #[inline]
    pub const fn kind(&self) -> Option<ArenaObjKind> {
        match self {
            Self::Sentinel => None,
            Self::BoxedI64(_) => Some(ArenaObjKind::BoxedI64),
            Self::BoxedU64(_) => Some(ArenaObjKind::BoxedU64),
            Self::BoxedIsize(_) => Some(ArenaObjKind::BoxedIsize),
            Self::BoxedUsize(_) => Some(ArenaObjKind::BoxedUsize),
            Self::BoxedI128(_) => Some(ArenaObjKind::BoxedI128),
            Self::BoxedU128(_) => Some(ArenaObjKind::BoxedU128),
            Self::BoxedF64(_) => Some(ArenaObjKind::BoxedF64),
            Self::BigInt { .. } => Some(ArenaObjKind::BigInt),
            Self::DecimalFloat(_) => Some(ArenaObjKind::DecimalFloat),
            Self::Str { .. } => Some(ArenaObjKind::Str),
            Self::List { .. } => Some(ArenaObjKind::List),
            Self::Tuple { .. } => Some(ArenaObjKind::Tuple),
            Self::Struct { .. } => Some(ArenaObjKind::Struct),
            Self::AnonRecord { .. } => Some(ArenaObjKind::AnonRecord),
            Self::Enum { .. } => Some(ArenaObjKind::Enum),
            Self::Object { .. } => Some(ArenaObjKind::Object),
            Self::Optional { .. } => Some(ArenaObjKind::Optional),
            Self::ErrorResult { .. } => Some(ArenaObjKind::ErrorResult),
            Self::BitVec { .. } => Some(ArenaObjKind::BitVec),
            Self::Closure { .. } => Some(ArenaObjKind::Closure),
        }
    }

    /// Exact byte cost charged to `ComptimeArena::live_bytes` for this object.
    #[inline]
    pub fn accounted_bytes(&self) -> usize {
        let base = std::mem::size_of::<Self>();
        match self {
            Self::Sentinel => 0,
            Self::BoxedI64(_)
            | Self::BoxedU64(_)
            | Self::BoxedIsize(_)
            | Self::BoxedUsize(_)
            | Self::BoxedI128(_)
            | Self::BoxedU128(_)
            | Self::BoxedF64(_)
            | Self::Optional { .. }
            | Self::ErrorResult { .. }
            | Self::Closure { .. } => base,
            Self::BigInt { limbs, .. } => base.saturating_add(limbs.len().saturating_mul(4)),
            Self::DecimalFloat(_) => base.saturating_add(32),
            Self::Str { len, .. } => base.saturating_add(*len as usize),
            Self::List { elems, .. } | Self::Tuple { elems } => base.saturating_add(
                elems
                    .len()
                    .saturating_mul(std::mem::size_of::<ComptimeVal>()),
            ),
            Self::Struct { fields, .. } | Self::Enum { fields, .. } => base.saturating_add(
                fields
                    .len()
                    .saturating_mul(std::mem::size_of::<ComptimeVal>()),
            ),
            Self::AnonRecord { fields, .. } => base.saturating_add(
                fields
                    .len()
                    .saturating_mul(std::mem::size_of::<ComptimeVal>() + 4),
            ),
            Self::Object { fields, .. } => base.saturating_add(
                fields
                    .len()
                    .saturating_mul(std::mem::size_of::<ComptimeVal>() + 8),
            ),
            Self::BitVec { words, .. } => base.saturating_add(words.len().saturating_mul(4)),
        }
    }

    /// Visit every child [`ComptimeVal`] directly referenced by this arena object.
    #[inline]
    pub fn visit_children(&self, mut f: impl FnMut(ComptimeVal)) {
        match self {
            Self::List { elems, .. } | Self::Tuple { elems } => {
                for &v in elems {
                    f(v);
                }
            }
            Self::Struct { fields, .. }
            | Self::AnonRecord { fields, .. }
            | Self::Enum { fields, .. }
            | Self::Object { fields, .. } => {
                for &v in fields {
                    f(v);
                }
            }
            Self::Optional { inner: Some(v), .. } => f(*v),
            Self::ErrorResult { payload, .. } => f(*payload),
            _ => {}
        }
    }
}

/// Minimum live-byte watermark before proactive mark-and-sweep runs (capped to `max_bytes / 2`).
const MIN_GC_THRESHOLD_BYTES: usize = 256 * 1024;

#[inline]
fn initial_gc_threshold(max_bytes: usize) -> usize {
    let half = max_bytes / 2;
    if half == 0 {
        max_bytes
    } else {
        MIN_GC_THRESHOLD_BYTES.min(half)
    }
}

/// Private per-evaluation reclaimable memory arena (`0` locks, `0` `SemanticPool` writes in loops).
#[derive(Clone, Debug)]
pub struct ComptimeArena {
    /// 1-based object table (`objs[0] == ArenaObj::Sentinel`).
    objs: Vec<ArenaObj>,
    /// 1-based Copy-On-Write sharing flags (`true` once an aggregate handle is read by value).
    shared: Vec<bool>,
    /// Recycled 1-based object indices freed by mark-and-sweep GC (keeps live handles stable).
    free_list: Vec<u32>,
    /// Contiguous UTF-8 byte slab for temporary strings (`ArenaObj::Str`).
    byte_slab: Vec<u8>,
    /// Recycled `Vec<u32>` limb buffers for zero-malloc `BigInt` loops.
    limb_pool: Vec<Vec<u32>>,
    /// Exact accounted live bytes for hard budget enforcement.
    live_bytes: usize,
    /// Hard upper bound (`VmBudget::max_arena_bytes`, default `64 MiB`).
    max_bytes: usize,
    /// Next live-byte watermark at which proactive GC triggers.
    gc_threshold: usize,
    /// Maximum buffer capacity retained across [`Self::reset`] (`4 MiB`).
    retain_cap_bytes: usize,
}

impl Default for ComptimeArena {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_ARENA_BYTES)
    }
}

impl ComptimeArena {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            objs: vec![ArenaObj::Sentinel],
            shared: vec![false],
            free_list: Vec::new(),
            byte_slab: Vec::new(),
            limb_pool: Vec::new(),
            live_bytes: 0,
            max_bytes,
            gc_threshold: initial_gc_threshold(max_bytes),
            retain_cap_bytes: DEFAULT_RETAIN_CAP_BYTES,
        }
    }

    #[inline]
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    #[inline]
    pub fn set_max_bytes(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes;
        self.gc_threshold = self
            .gc_threshold
            .min(initial_gc_threshold(max_bytes).max(max_bytes / 2));
    }

    #[inline]
    pub fn should_gc(&self) -> bool {
        self.live_bytes >= self.gc_threshold && self.live_bytes > 0
    }

    /// Reclaim unreachable objects and dead string slab bytes while keeping every live
    /// `ArenaHandle` index stable (ZERO handle relocation, strict value semantics preserved).
    /// Returns the number of accounted bytes reclaimed.
    pub fn collect_garbage(&mut self, roots: &[ComptimeVal]) -> usize {
        let n = self.objs.len();
        if n <= 1 {
            return 0;
        }
        let before = self.live_bytes;
        let mut marked = vec![false; n];
        let mut worklist: Vec<u32> = Vec::new();
        for &v in roots {
            if let Some((_, idx)) = v.as_arena_handle() {
                let i = idx as usize;
                if i > 0 && i < n && !marked[i] {
                    marked[i] = true;
                    worklist.push(idx);
                }
            }
        }
        while let Some(idx) = worklist.pop() {
            if let Some(obj) = self.objs.get(idx as usize) {
                obj.visit_children(|child| {
                    if let Some((_, cidx)) = child.as_arena_handle() {
                        let ci = cidx as usize;
                        if ci > 0 && ci < n && !marked[ci] {
                            marked[ci] = true;
                            worklist.push(cidx);
                        }
                    }
                });
            }
        }

        let mut new_live_bytes: usize = 0;
        let mut live_str_bytes: usize = 0;
        let mut last_live: usize = 0;
        for i in 1..n {
            if marked[i] {
                let obj = &self.objs[i];
                if !matches!(obj, ArenaObj::Sentinel) {
                    new_live_bytes = new_live_bytes.saturating_add(obj.accounted_bytes());
                    if let ArenaObj::Str { len, .. } = obj {
                        live_str_bytes = live_str_bytes.saturating_add(*len as usize);
                    }
                    last_live = i;
                }
            } else if !matches!(self.objs[i], ArenaObj::Sentinel) {
                let old = std::mem::replace(&mut self.objs[i], ArenaObj::Sentinel);
                self.shared[i] = false;
                if let ArenaObj::BigInt { mut limbs, .. } = old {
                    if self.limb_pool.len() < MAX_LIMB_POOL_ENTRIES && limbs.capacity() <= 1024 {
                        limbs.clear();
                        self.limb_pool.push(limbs);
                    }
                }
            }
        }

        // Trim trailing dead slots and rebuild the free-list over remaining internal holes.
        let new_len = last_live + 1;
        self.objs.truncate(new_len);
        self.shared.truncate(new_len);
        self.free_list.clear();
        for i in 1..new_len {
            if matches!(self.objs[i], ArenaObj::Sentinel) {
                self.free_list.push(i as u32);
            }
        }

        // Compact `byte_slab` in place whenever dead string bytes exist (handles stay identical).
        if live_str_bytes < self.byte_slab.len() {
            let mut compacted = Vec::with_capacity(live_str_bytes);
            for i in 1..new_len {
                if let ArenaObj::Str { start, len } = &mut self.objs[i] {
                    let s = *start as usize;
                    let e = s + (*len as usize);
                    let new_start = compacted.len() as u32;
                    compacted.extend_from_slice(&self.byte_slab[s..e]);
                    *start = new_start;
                }
            }
            self.byte_slab = compacted;
        }

        self.live_bytes = new_live_bytes;
        let grown = new_live_bytes
            .saturating_mul(2)
            .max(initial_gc_threshold(self.max_bytes));
        self.gc_threshold = grown.min(self.max_bytes);
        before.saturating_sub(new_live_bytes)
    }

    #[inline]
    pub fn live_bytes(&self) -> usize {
        self.live_bytes
    }

    #[inline]
    pub fn obj_count(&self) -> usize {
        self.objs.len().saturating_sub(1)
    }

    #[inline]
    pub fn charge_bytes(&mut self, need: usize) -> VmResult<()> {
        let next = self
            .live_bytes
            .checked_add(need)
            .ok_or(VmError::ArenaBudgetExhausted {
                requested: need,
                live: self.live_bytes,
                limit: self.max_bytes,
            })?;
        if next > self.max_bytes {
            return Err(VmError::ArenaBudgetExhausted {
                requested: need,
                live: self.live_bytes,
                limit: self.max_bytes,
            });
        }
        self.live_bytes = next;
        Ok(())
    }

    /// Reclaim 100% of allocated objects in O(1) amortized time, recycling `BigInt` limb buffers
    /// and shrinking slabs back below `retain_cap_bytes` if an evaluation spiked.
    pub fn reset(&mut self) {
        for obj in self.objs.drain(1..) {
            if let ArenaObj::BigInt { mut limbs, .. } = obj {
                if self.limb_pool.len() < MAX_LIMB_POOL_ENTRIES && limbs.capacity() <= 1024 {
                    limbs.clear();
                    self.limb_pool.push(limbs);
                }
            }
        }
        self.shared.truncate(1);
        self.free_list.clear();
        self.byte_slab.clear();
        self.live_bytes = 0;
        self.gc_threshold = initial_gc_threshold(self.max_bytes);

        let objs_bytes = self
            .objs
            .capacity()
            .saturating_mul(std::mem::size_of::<ArenaObj>());
        let total_cap = objs_bytes.saturating_add(self.byte_slab.capacity());
        if total_cap > self.retain_cap_bytes {
            let max_objs = (self.retain_cap_bytes / 2) / std::mem::size_of::<ArenaObj>().max(1);
            if self.objs.capacity() > max_objs.max(64) {
                self.objs.shrink_to(max_objs.max(64));
                self.shared.shrink_to(max_objs.max(64));
            }
            let max_bytes_cap = self.retain_cap_bytes / 2;
            if self.byte_slab.capacity() > max_bytes_cap {
                self.byte_slab.shrink_to(max_bytes_cap);
            }
        }
    }

    #[inline]
    fn alloc_slot(&mut self, obj: ArenaObj, cost: usize) -> VmResult<u32> {
        if let Some(idx) = self.free_list.pop() {
            let i = idx as usize;
            self.objs[i] = obj;
            self.shared[i] = false;
            return Ok(idx);
        }
        let idx = u32::try_from(self.objs.len()).map_err(|_| VmError::ArenaBudgetExhausted {
            requested: cost,
            live: self.live_bytes,
            limit: self.max_bytes,
        })?;
        self.objs.push(obj);
        self.shared.push(false);
        Ok(idx)
    }

    #[inline]
    fn push_obj(
        &mut self,
        kind: ArenaObjKind,
        obj: ArenaObj,
        extra_bytes: usize,
    ) -> VmResult<ComptimeVal> {
        let cost = std::mem::size_of::<ArenaObj>().saturating_add(extra_bytes);
        self.charge_bytes(cost)?;
        let idx = self.alloc_slot(obj, cost)?;
        Ok(ComptimeVal::arena_handle(kind, idx))
    }

    /// Mark an `ArenaHandle` as Copy-On-Write shared (called when copied by value).
    #[inline]
    pub fn mark_shared(&mut self, val: ComptimeVal) {
        if let Some((_, idx)) = val.as_arena_handle() {
            if let Some(flag) = self.shared.get_mut(idx as usize) {
                *flag = true;
            }
        }
    }

    /// Returns `true` if `val` is an `ArenaHandle` that may have value-semantic aliases.
    #[inline]
    pub fn is_shared(&self, val: ComptimeVal) -> bool {
        if let Some((_, idx)) = val.as_arena_handle() {
            self.shared.get(idx as usize).copied().unwrap_or(false)
        } else {
            false
        }
    }

    /// Copy-On-Write shallow clone of a mutable aggregate, marking its immediate children
    /// as shared so subsequent nested mutations preserve strict Flurry value semantics.
    pub fn clone_agg_shallow(&mut self, val: ComptimeVal) -> VmResult<ComptimeVal> {
        let (_, idx) = val.as_arena_handle().ok_or_else(|| VmError::TypeMismatch {
            expected: "arena aggregate",
            detail: format!("got {val}"),
        })?;
        let cloned = match self.objs.get(idx as usize) {
            Some(ArenaObj::Struct { ty, decl, fields }) => {
                let ty = *ty;
                let decl = *decl;
                let fields = fields.clone();
                for &f in &fields {
                    self.mark_shared(f);
                }
                self.alloc_struct(ty, decl, fields)?
            }
            Some(ArenaObj::AnonRecord { names, fields }) => {
                let names = names.clone();
                let fields = fields.clone();
                for &f in &fields {
                    self.mark_shared(f);
                }
                self.alloc_anon_record(names, fields)?
            }
            Some(ArenaObj::Tuple { elems }) => {
                let elems = elems.clone();
                for &e in &elems {
                    self.mark_shared(e);
                }
                self.alloc_tuple(elems)?
            }
            Some(ArenaObj::List { ty, elems }) => {
                let ty = *ty;
                let elems = elems.clone();
                for &e in &elems {
                    self.mark_shared(e);
                }
                self.alloc_list(ty, elems)?
            }
            Some(ArenaObj::Enum {
                ty,
                decl,
                variant,
                fields,
            }) => {
                let ty = *ty;
                let decl = *decl;
                let variant = *variant;
                let fields = fields.clone();
                for &f in &fields {
                    self.mark_shared(f);
                }
                self.alloc_enum(ty, decl, variant, fields)?
            }
            Some(ArenaObj::Object {
                names,
                types,
                fields,
            }) => {
                let names = names.clone();
                let types = types.clone();
                let fields = fields.clone();
                for &f in &fields {
                    self.mark_shared(f);
                }
                self.alloc_typed_object(names, types, fields)?
            }
            other => {
                return Err(VmError::TypeMismatch {
                    expected: "mutable arena aggregate",
                    detail: format!("cannot CoW-clone {other:?}"),
                });
            }
        };
        Ok(cloned)
    }

    #[inline]
    pub fn get(&self, val: ComptimeVal) -> Option<&ArenaObj> {
        let (_, idx) = val.as_arena_handle()?;
        self.objs.get(idx as usize)
    }

    #[inline]
    pub fn get_by_idx(&self, idx: u32) -> Option<&ArenaObj> {
        if idx == 0 {
            return None;
        }
        self.objs.get(idx as usize)
    }

    #[inline]
    pub fn get_mut(&mut self, val: ComptimeVal) -> Option<&mut ArenaObj> {
        let (_, idx) = val.as_arena_handle()?;
        self.objs.get_mut(idx as usize)
    }

    #[inline]
    pub fn get_mut_by_idx(&mut self, idx: u32) -> Option<&mut ArenaObj> {
        if idx == 0 {
            return None;
        }
        self.objs.get_mut(idx as usize)
    }

    /// Borrow a UTF-8 string slice from `byte_slab` for an `ArenaObj::Str`.
    #[inline]
    pub fn str_slice(&self, start: u32, len: u32) -> &str {
        let s = start as usize;
        let e = s + (len as usize);
        // SAFETY: all bytes pushed via `alloc_str` / `alloc_str_concat` are valid UTF-8.
        std::str::from_utf8(&self.byte_slab[s..e]).unwrap_or("")
    }

    // ── Smart Value Constructors (Inline Fast-Path -> Arena Fallback) ───────

    #[inline]
    pub fn from_i64(&mut self, v: i64) -> VmResult<ComptimeVal> {
        if let Some(imm) = ComptimeVal::from_i64_small(v) {
            return Ok(imm);
        }
        self.push_obj(ArenaObjKind::BoxedI64, ArenaObj::BoxedI64(v), 0)
    }

    #[inline]
    pub fn from_u64(&mut self, v: u64) -> VmResult<ComptimeVal> {
        if let Some(imm) = ComptimeVal::from_u64_small(v) {
            return Ok(imm);
        }
        self.push_obj(ArenaObjKind::BoxedU64, ArenaObj::BoxedU64(v), 0)
    }

    #[inline]
    pub fn from_usize(&mut self, v: usize) -> VmResult<ComptimeVal> {
        if let Some(imm) = ComptimeVal::from_usize_small(v) {
            return Ok(imm);
        }
        self.push_obj(ArenaObjKind::BoxedUsize, ArenaObj::BoxedUsize(v), 0)
    }

    #[inline]
    pub fn from_isize(&mut self, v: isize) -> VmResult<ComptimeVal> {
        if let Some(imm) = ComptimeVal::from_isize_small(v) {
            return Ok(imm);
        }
        self.push_obj(ArenaObjKind::BoxedIsize, ArenaObj::BoxedIsize(v), 0)
    }

    #[inline]
    pub fn from_i128(&mut self, v: i128) -> VmResult<ComptimeVal> {
        self.push_obj(ArenaObjKind::BoxedI128, ArenaObj::BoxedI128(v), 0)
    }

    #[inline]
    pub fn from_u128(&mut self, v: u128) -> VmResult<ComptimeVal> {
        self.push_obj(ArenaObjKind::BoxedU128, ArenaObj::BoxedU128(v), 0)
    }

    #[inline]
    pub fn from_f64_bits(&mut self, bits: u64) -> VmResult<ComptimeVal> {
        if let Some(imm) = ComptimeVal::from_f64_bits_inline(bits) {
            return Ok(imm);
        }
        self.push_obj(ArenaObjKind::BoxedF64, ArenaObj::BoxedF64(bits), 0)
    }

    #[inline]
    pub fn from_f64(&mut self, v: f64) -> VmResult<ComptimeVal> {
        self.from_f64_bits(v.to_bits())
    }

    /// Allocate an arbitrary-precision `Integer` in the arena (reusing `limb_pool`, ZERO `SemanticPool` writes).
    pub fn alloc_bigint(&mut self, int: &Integer) -> VmResult<ComptimeVal> {
        let src_limbs = int.limbs();
        let extra = src_limbs.len().saturating_mul(4);
        let mut limbs = self.limb_pool.pop().unwrap_or_default();
        limbs.clear();
        let cost = std::mem::size_of::<ArenaObj>().saturating_add(extra);
        if let Err(err) = self.charge_bytes(cost) {
            if self.limb_pool.len() < MAX_LIMB_POOL_ENTRIES {
                self.limb_pool.push(limbs);
            }
            return Err(err);
        }
        limbs.extend_from_slice(src_limbs);
        let idx = self.alloc_slot(
            ArenaObj::BigInt {
                negative: int.is_negative(),
                limbs,
            },
            cost,
        )?;
        Ok(ComptimeVal::arena_handle(ArenaObjKind::BigInt, idx))
    }

    /// Encode a machine integer with exact signedness & width into an inline immediate or arena object
    /// (ZERO `SemanticPool` writes!).
    pub fn from_machine_int(
        &mut self,
        signed: bool,
        width: u32,
        is_ptr_sized: bool,
        val_i128: i128,
        val_u128: u128,
    ) -> VmResult<ComptimeVal> {
        if is_ptr_sized {
            return if signed {
                self.from_isize(val_i128 as isize)
            } else {
                self.from_usize(val_u128 as usize)
            };
        }
        match (signed, width) {
            (true, 8) => Ok(ComptimeVal::from_i8(val_i128 as i8)),
            (true, 16) => Ok(ComptimeVal::from_i16(val_i128 as i16)),
            (true, 32) => Ok(ComptimeVal::from_i32(val_i128 as i32)),
            (true, 64) => self.from_i64(val_i128 as i64),
            (true, 128) => self.from_i128(val_i128),
            (false, 8) => Ok(ComptimeVal::from_u8(val_u128 as u8)),
            (false, 16) => Ok(ComptimeVal::from_u16(val_u128 as u16)),
            (false, 32) => Ok(ComptimeVal::from_u32(val_u128 as u32)),
            (false, 64) => self.from_u64(val_u128 as u64),
            (false, 128) => self.from_u128(val_u128),
            (true, _) => {
                let int = Integer::from_i128(val_i128);
                self.alloc_bigint(&int)
            }
            (false, _) => {
                let int = Integer::from_u128(val_u128);
                self.alloc_bigint(&int)
            }
        }
    }

    pub fn alloc_decimal(&mut self, dec: DecimalValue) -> VmResult<ComptimeVal> {
        self.push_obj(ArenaObjKind::DecimalFloat, ArenaObj::DecimalFloat(dec), 32)
    }

    pub fn alloc_str(&mut self, s: &str) -> VmResult<ComptimeVal> {
        let len = s.len();
        let cost = std::mem::size_of::<ArenaObj>().saturating_add(len);
        self.charge_bytes(cost)?;
        let start =
            u32::try_from(self.byte_slab.len()).map_err(|_| VmError::ArenaBudgetExhausted {
                requested: cost,
                live: self.live_bytes,
                limit: self.max_bytes,
            })?;
        let len_u32 = u32::try_from(len).map_err(|_| VmError::ArenaBudgetExhausted {
            requested: cost,
            live: self.live_bytes,
            limit: self.max_bytes,
        })?;
        self.byte_slab.extend_from_slice(s.as_bytes());
        let idx = self.alloc_slot(
            ArenaObj::Str {
                start,
                len: len_u32,
            },
            cost,
        )?;
        Ok(ComptimeVal::arena_handle(ArenaObjKind::Str, idx))
    }

    pub fn alloc_str_concat(&mut self, a: &str, b: &str) -> VmResult<ComptimeVal> {
        let len = a.len().saturating_add(b.len());
        let cost = std::mem::size_of::<ArenaObj>().saturating_add(len);
        self.charge_bytes(cost)?;
        let start =
            u32::try_from(self.byte_slab.len()).map_err(|_| VmError::ArenaBudgetExhausted {
                requested: cost,
                live: self.live_bytes,
                limit: self.max_bytes,
            })?;
        let len_u32 = u32::try_from(len).map_err(|_| VmError::ArenaBudgetExhausted {
            requested: cost,
            live: self.live_bytes,
            limit: self.max_bytes,
        })?;
        self.byte_slab.reserve(len);
        self.byte_slab.extend_from_slice(a.as_bytes());
        self.byte_slab.extend_from_slice(b.as_bytes());
        let idx = self.alloc_slot(
            ArenaObj::Str {
                start,
                len: len_u32,
            },
            cost,
        )?;
        Ok(ComptimeVal::arena_handle(ArenaObjKind::Str, idx))
    }

    pub fn alloc_list(&mut self, ty: TermId, elems: Vec<ComptimeVal>) -> VmResult<ComptimeVal> {
        let extra = elems
            .len()
            .saturating_mul(std::mem::size_of::<ComptimeVal>());
        self.push_obj(ArenaObjKind::List, ArenaObj::List { ty, elems }, extra)
    }

    pub fn alloc_tuple(&mut self, elems: Vec<ComptimeVal>) -> VmResult<ComptimeVal> {
        let extra = elems
            .len()
            .saturating_mul(std::mem::size_of::<ComptimeVal>());
        self.push_obj(ArenaObjKind::Tuple, ArenaObj::Tuple { elems }, extra)
    }

    pub fn alloc_struct(
        &mut self,
        ty: TermId,
        decl: OptDeclId,
        fields: Vec<ComptimeVal>,
    ) -> VmResult<ComptimeVal> {
        let extra = fields
            .len()
            .saturating_mul(std::mem::size_of::<ComptimeVal>());
        self.push_obj(
            ArenaObjKind::Struct,
            ArenaObj::Struct { ty, decl, fields },
            extra,
        )
    }

    pub fn alloc_anon_record(
        &mut self,
        names: SmallVec<[SymId; 4]>,
        fields: Vec<ComptimeVal>,
    ) -> VmResult<ComptimeVal> {
        let extra = fields
            .len()
            .saturating_mul(std::mem::size_of::<ComptimeVal>() + 4);
        self.push_obj(
            ArenaObjKind::AnonRecord,
            ArenaObj::AnonRecord { names, fields },
            extra,
        )
    }

    pub fn alloc_enum(
        &mut self,
        ty: TermId,
        decl: OptDeclId,
        variant: u32,
        fields: Vec<ComptimeVal>,
    ) -> VmResult<ComptimeVal> {
        let extra = fields
            .len()
            .saturating_mul(std::mem::size_of::<ComptimeVal>());
        self.push_obj(
            ArenaObjKind::Enum,
            ArenaObj::Enum {
                ty,
                decl,
                variant,
                fields,
            },
            extra,
        )
    }

    pub fn alloc_object(
        &mut self,
        names: Vec<Option<SymId>>,
        fields: Vec<ComptimeVal>,
    ) -> VmResult<ComptimeVal> {
        let types = vec![TermId::ANY_TYPE; fields.len()];
        self.alloc_typed_object(names, types, fields)
    }

    pub fn alloc_typed_object(
        &mut self,
        names: Vec<Option<SymId>>,
        types: Vec<TermId>,
        fields: Vec<ComptimeVal>,
    ) -> VmResult<ComptimeVal> {
        let extra = fields
            .len()
            .saturating_mul(std::mem::size_of::<ComptimeVal>() + 12);
        self.push_obj(
            ArenaObjKind::Object,
            ArenaObj::Object {
                names,
                types,
                fields,
            },
            extra,
        )
    }

    /// Infer the exact Flurry `TermId` type of a live [`ComptimeVal`], preserving
    /// narrow integer (`u8`..`u32`, `i8`..`i32`), boxed 64/128-bit integer, `Integer`,
    /// float, string, symbol, nominal, list, optional, error, and object domains.
    pub fn infer_val_type(&self, pool: &SemanticPool, tid: ThreadId, val: ComptimeVal) -> TermId {
        if val.is_unit() {
            return TermId::UNIT;
        }
        if val.as_bool().is_some() {
            return TermId::BOOL;
        }
        if val.as_char().is_some() {
            return TermId::CHAR;
        }
        if let Some((nk, _)) = val.as_narrow() {
            return match nk {
                NarrowKind::U8 => TermId::U8,
                NarrowKind::U16 => TermId::U16,
                NarrowKind::U32 => TermId::U32,
                NarrowKind::I8 => TermId::I8,
                NarrowKind::I16 => TermId::I16,
                NarrowKind::I32 => TermId::I32,
                NarrowKind::F32 => TermId::F32,
                NarrowKind::F16 => TermId::F16,
                NarrowKind::Bf16 => TermId::BF16,
            };
        }
        if val.as_i64_small().is_some() {
            return TermId::I64;
        }
        if val.as_u64_small().is_some() {
            return TermId::U64;
        }
        if val.as_usize_small().is_some() {
            return TermId::USIZE;
        }
        if val.as_isize_small().is_some() {
            return TermId::ISIZE;
        }
        if val.as_f64_bits_inline().is_some() {
            return TermId::F64;
        }
        if let Some(t) = val.as_term() {
            return crate::reflection::infer_value_type_basic(pool, tid, t);
        }
        if let Some(obj) = self.get(val) {
            return match obj {
                ArenaObj::BoxedI64(_) => TermId::I64,
                ArenaObj::BoxedU64(_) => TermId::U64,
                ArenaObj::BoxedIsize(_) => TermId::ISIZE,
                ArenaObj::BoxedUsize(_) => TermId::USIZE,
                ArenaObj::BoxedI128(_) => TermId::I128,
                ArenaObj::BoxedU128(_) => TermId::U128,
                ArenaObj::BoxedF64(_) => TermId::F64,
                ArenaObj::BigInt { .. } => TermId::INTEGER,
                ArenaObj::DecimalFloat(_) => TermId::FLOAT,
                ArenaObj::Str { .. } => TermId::STR,
                ArenaObj::List { ty, .. }
                | ArenaObj::Struct { ty, .. }
                | ArenaObj::Enum { ty, .. }
                | ArenaObj::Optional { ty, .. }
                | ArenaObj::ErrorResult { ty, .. } => *ty,
                ArenaObj::Tuple { elems } => {
                    let tys: SmallVec<[TermId; 4]> = elems
                        .iter()
                        .map(|&e| self.infer_val_type(pool, tid, e))
                        .collect();
                    pool.intern_term(tid, &TermKey::Tuple(&tys))
                }
                ArenaObj::Object { .. } | ArenaObj::AnonRecord { .. } => TermId::OBJECT,
                ArenaObj::BitVec { width, .. } => pool.intern_term(
                    tid,
                    &TermKey::Primitive(semantic_pool::Primitive::BitVec(*width)),
                ),
                ArenaObj::Closure { .. } | ArenaObj::Sentinel => TermId::ANY_TYPE,
            };
        }
        TermId::ANY_TYPE
    }

    pub fn alloc_optional(
        &mut self,
        ty: TermId,
        inner: Option<ComptimeVal>,
    ) -> VmResult<ComptimeVal> {
        self.push_obj(ArenaObjKind::Optional, ArenaObj::Optional { ty, inner }, 0)
    }

    pub fn alloc_error_result(
        &mut self,
        ty: TermId,
        label: Option<TermId>,
        payload: ComptimeVal,
    ) -> VmResult<ComptimeVal> {
        self.push_obj(
            ArenaObjKind::ErrorResult,
            ArenaObj::ErrorResult { ty, label, payload },
            0,
        )
    }

    pub fn alloc_bitvec(&mut self, bv: &BitVec) -> VmResult<ComptimeVal> {
        let width = bv.width() as u32;
        let words = bv.words().to_vec();
        let extra = words.len().saturating_mul(4);
        self.push_obj(
            ArenaObjKind::BitVec,
            ArenaObj::BitVec { width, words },
            extra,
        )
    }

    pub fn alloc_closure(&mut self, closure_id: u32) -> VmResult<ComptimeVal> {
        self.push_obj(ArenaObjKind::Closure, ArenaObj::Closure { closure_id }, 0)
    }

    /// Push a value onto an existing `ArenaObj::List` in place, charging exact element bytes first.
    pub fn list_push(&mut self, handle: ComptimeVal, item: ComptimeVal) -> VmResult<()> {
        let (kind, idx) = handle
            .as_arena_handle()
            .ok_or_else(|| VmError::TypeMismatch {
                expected: "arena list",
                detail: format!("got {handle}"),
            })?;
        if kind != ArenaObjKind::List {
            return Err(VmError::TypeMismatch {
                expected: "arena list",
                detail: format!("got {kind:?}"),
            });
        }
        self.charge_bytes(std::mem::size_of::<ComptimeVal>())?;
        match self.objs.get_mut(idx as usize) {
            Some(ArenaObj::List { elems, .. }) => {
                elems.push(item);
                Ok(())
            }
            _ => Err(VmError::TypeMismatch {
                expected: "arena list",
                detail: "invalid arena handle".into(),
            }),
        }
    }

    // ── Direct Readers (Zero SemanticPool Interning) ────────────────────────

    /// Read any boolean `ComptimeVal` (inline `TRUE`/`FALSE` or `TermData::ValBool`).
    #[inline]
    pub fn read_bool(&self, pool: &SemanticPool, val: ComptimeVal) -> Option<bool> {
        if let Some(b) = val.as_bool() {
            return Some(b);
        }
        if let Some(t) = val.as_term() {
            if t == TermId::VAL_TRUE {
                return Some(true);
            }
            if t == TermId::VAL_FALSE {
                return Some(false);
            }
            if let TermData::ValBool(b) = pool.view(t) {
                return Some(b);
            }
        }
        None
    }

    /// Read any integer `ComptimeVal` as `i128` if it fits in `i128` (zero allocation fast path).
    #[inline]
    pub fn read_i128(&self, pool: &SemanticPool, val: ComptimeVal) -> Option<i128> {
        if let Some(v) = val.as_inline_i128() {
            return Some(v);
        }
        if let Some((_, idx)) = val.as_arena_handle() {
            return match self.objs.get(idx as usize)? {
                ArenaObj::BoxedI64(v) => Some(i128::from(*v)),
                ArenaObj::BoxedU64(v) => Some(i128::from(*v)),
                ArenaObj::BoxedIsize(v) => Some(*v as i128),
                ArenaObj::BoxedUsize(v) => Some(*v as i128),
                ArenaObj::BoxedI128(v) => Some(*v),
                ArenaObj::BoxedU128(v) => i128::try_from(*v).ok(),
                ArenaObj::BigInt { negative, limbs } => {
                    let int = Integer::from_sign_and_limbs(*negative, limbs.clone());
                    int.to_i128().ok()
                }
                _ => None,
            };
        }
        if let Some(t) = val.as_term() {
            if let TermData::ValInt(big) = pool.view(t) {
                let int = Integer::from_sign_and_limbs(big.negative, big.limbs.to_vec());
                return int.to_i128().ok();
            }
        }
        None
    }

    /// Read any integer `ComptimeVal` as an exact arbitrary-precision [`Integer`].
    pub fn read_integer(&self, pool: &SemanticPool, val: ComptimeVal) -> VmResult<Integer> {
        if let Some(v) = val.as_inline_i128() {
            return Ok(Integer::from_i128(v));
        }
        if let Some((_, idx)) = val.as_arena_handle() {
            match self.objs.get(idx as usize) {
                Some(ArenaObj::BoxedI64(v)) => return Ok(Integer::from_i128(i128::from(*v))),
                Some(ArenaObj::BoxedU64(v)) => return Ok(Integer::from_u128(u128::from(*v))),
                Some(ArenaObj::BoxedIsize(v)) => return Ok(Integer::from_i128(*v as i128)),
                Some(ArenaObj::BoxedUsize(v)) => return Ok(Integer::from_u128(*v as u128)),
                Some(ArenaObj::BoxedI128(v)) => return Ok(Integer::from_i128(*v)),
                Some(ArenaObj::BoxedU128(v)) => return Ok(Integer::from_u128(*v)),
                Some(ArenaObj::BigInt { negative, limbs }) => {
                    return Ok(Integer::from_sign_and_limbs(*negative, limbs.clone()));
                }
                other => {
                    return Err(VmError::TypeMismatch {
                        expected: "integer value",
                        detail: format!("got arena {other:?}"),
                    });
                }
            }
        }
        if let Some(t) = val.as_term() {
            if let TermData::ValInt(big) = pool.view(t) {
                return Ok(Integer::from_sign_and_limbs(
                    big.negative,
                    big.limbs.to_vec(),
                ));
            }
        }
        Err(VmError::TypeMismatch {
            expected: "integer value",
            detail: format!("got {val}"),
        })
    }

    /// Read any `f64` `ComptimeVal` as raw IEEE-754 `u64` bits.
    #[inline]
    pub fn read_f64_bits(&self, pool: &SemanticPool, val: ComptimeVal) -> Option<u64> {
        if let Some(bits) = val.as_f64_bits_inline() {
            return Some(bits);
        }
        if let Some((ArenaObjKind::BoxedF64, idx)) = val.as_arena_handle() {
            if let Some(ArenaObj::BoxedF64(bits)) = self.objs.get(idx as usize) {
                return Some(*bits);
            }
        }
        if let Some(t) = val.as_term() {
            if let TermData::ValFloat64(bits) = pool.view(t) {
                return Some(bits);
            }
        }
        None
    }

    /// Read any UTF-8 string `ComptimeVal` (`ArenaObj::Str` or `TermData::ValString`).
    #[inline]
    pub fn read_str<'a>(&'a self, pool: &'a SemanticPool, val: ComptimeVal) -> Option<&'a str> {
        if let Some((ArenaObjKind::Str, idx)) = val.as_arena_handle() {
            if let Some(ArenaObj::Str { start, len }) = self.objs.get(idx as usize) {
                return Some(self.str_slice(*start, *len));
            }
        }
        if let Some(t) = val.as_term() {
            if let TermData::ValString(sym) = pool.view(t) {
                return Some(pool.sym_str(sym));
            }
        }
        None
    }

    // ── Boundary-Only Freezing (`ComptimeVal` -> canonical `TermId`) ────────

    /// Freeze a non-`SlotRef` [`ComptimeVal`] into its canonical `SemanticPool` [`TermId`].
    ///
    /// Called ONLY at evaluation boundaries (`eval_body`, `call_decl`, `MemoizedCall` cache,
    /// `StagedSynthDefs`, host queries). `SlotRef` handling is performed by `ComptimeSlots::freeze_to_term`.
    pub fn freeze_val_to_term(
        &self,
        pool: &SemanticPool,
        tid: ThreadId,
        val: ComptimeVal,
        allow_abstract: bool,
    ) -> VmResult<TermId> {
        if let Some(t) = val.as_term() {
            return Ok(t);
        }
        if let Some(bits) = val.as_f64_bits_inline() {
            return Ok(pool.intern_term(tid, &TermKey::ValFloat64(bits)));
        }
        if let Some(b) = val.as_bool() {
            return Ok(if b {
                TermId::VAL_TRUE
            } else {
                TermId::VAL_FALSE
            });
        }
        if val.is_unit() {
            return Ok(TermId::VAL_UNIT);
        }
        if val.is_uninit() {
            return Err(VmError::UninitLocal(body_ir::LocalIdx::NONE));
        }
        if val.is_null() {
            return Ok(pool.intern_term(
                tid,
                &TermKey::ValOptional {
                    ty: TermId::ANY_TYPE,
                    value: None,
                },
            ));
        }
        if let Some(ch) = val.as_char() {
            return Ok(pool.intern_term(tid, &TermKey::ValChar(ch)));
        }
        if let Some(v) = val.as_i64_small() {
            return Ok(intern_i64_term(pool, tid, v));
        }
        if let Some(v) = val.as_u64_small() {
            return Ok(intern_u64_term(pool, tid, v));
        }
        if let Some(v) = val.as_usize_small() {
            return Ok(intern_u64_term(pool, tid, v as u64));
        }
        if let Some(v) = val.as_isize_small() {
            return Ok(intern_i64_term(pool, tid, v as i64));
        }
        if let Some((kind, raw32)) = val.as_narrow() {
            return Ok(match kind {
                NarrowKind::U8 | NarrowKind::U16 => {
                    pool.intern_term(tid, &TermKey::ValIntI32(raw32 as i32))
                }
                NarrowKind::U32 => intern_u64_term(pool, tid, u64::from(raw32)),
                NarrowKind::I8 | NarrowKind::I16 | NarrowKind::I32 => {
                    pool.intern_term(tid, &TermKey::ValIntI32(raw32 as i32))
                }
                NarrowKind::F32 => pool.intern_term(tid, &TermKey::ValFloat32(raw32)),
                NarrowKind::F16 => pool.intern_term(tid, &TermKey::ValFloat16(raw32 as u16)),
                NarrowKind::Bf16 => pool.intern_term(tid, &TermKey::ValBFloat16(raw32 as u16)),
            });
        }
        if val.is_slot_ref() {
            return Err(VmError::EscapedValueReference);
        }
        if val.is_code() {
            return Err(VmError::EscapedCodeHandle);
        }
        if let Some(decl) = val.as_abstract_param() {
            if allow_abstract {
                return Ok(pool.intern_term(
                    tid,
                    &TermKey::Rigid {
                        decl,
                        sort: semantic_pool::Sort::ComptimeValue,
                    },
                ));
            }
            return Err(VmError::AbstractParameterNotClosed(decl));
        }

        // Arena object recursive freeze
        let (_, idx) = val
            .as_arena_handle()
            .ok_or_else(|| VmError::InvalidOperation(format!("invalid ComptimeVal {val}")))?;
        let obj = self
            .objs
            .get(idx as usize)
            .ok_or_else(|| VmError::InvalidOperation(format!("dangling arena handle #{idx}")))?;
        match obj {
            ArenaObj::Sentinel => Err(VmError::InvalidOperation("sentinel arena object".into())),
            ArenaObj::BoxedI64(v) => Ok(intern_i64_term(pool, tid, *v)),
            ArenaObj::BoxedU64(v) => Ok(intern_u64_term(pool, tid, *v)),
            ArenaObj::BoxedIsize(v) => Ok(intern_i64_term(pool, tid, *v as i64)),
            ArenaObj::BoxedUsize(v) => Ok(intern_u64_term(pool, tid, *v as u64)),
            ArenaObj::BoxedI128(v) => Ok(intern_i128_term(pool, tid, *v)),
            ArenaObj::BoxedU128(v) => Ok(intern_u128_term(pool, tid, *v)),
            ArenaObj::BoxedF64(bits) => Ok(pool.intern_term(tid, &TermKey::ValFloat64(*bits))),
            ArenaObj::BigInt { negative, limbs } => {
                if limbs.is_empty() {
                    return Ok(TermId::VAL_INT_0);
                }
                let int = Integer::from_sign_and_limbs(*negative, limbs.clone());
                if let Ok(i) = int
                    .to_i128()
                    .and_then(|v| i32::try_from(v).map_err(|_| comptime_runtime::Error::OutOfRange))
                {
                    return Ok(pool.intern_term(tid, &TermKey::ValIntI32(i)));
                }
                Ok(pool.intern_term(
                    tid,
                    &TermKey::ValIntBig {
                        negative: *negative,
                        limbs,
                    },
                ))
            }
            ArenaObj::DecimalFloat(dec) => {
                let digits_sym = pool.intern_sym(tid, dec.digits());
                let exp = dec.exponent();
                Ok(pool.intern_term(
                    tid,
                    &TermKey::ValDecimal {
                        digits: digits_sym,
                        negative: dec.is_negative(),
                        exp_negative: exp.is_negative(),
                        exp_limbs: exp.limbs(),
                    },
                ))
            }
            ArenaObj::Str { start, len } => {
                let s = self.str_slice(*start, *len);
                let sym = pool.intern_sym(tid, s);
                Ok(pool.intern_term(tid, &TermKey::ValString(sym)))
            }
            ArenaObj::List { ty, elems } => {
                let mut frozen = Vec::with_capacity(elems.len());
                for &e in elems {
                    frozen.push(self.freeze_val_to_term(pool, tid, e, allow_abstract)?);
                }
                Ok(pool.intern_term(
                    tid,
                    &TermKey::ValListConcat {
                        ty: *ty,
                        parts: &frozen,
                    },
                ))
            }
            ArenaObj::Tuple { elems } => {
                let mut frozen = Vec::with_capacity(elems.len());
                for &e in elems {
                    frozen.push(self.freeze_val_to_term(pool, tid, e, allow_abstract)?);
                }
                Ok(pool.intern_term(tid, &TermKey::ValTuple(&frozen)))
            }
            ArenaObj::Struct { ty, fields, .. } => {
                let mut frozen = Vec::with_capacity(fields.len());
                for &f in fields {
                    frozen.push(self.freeze_val_to_term(pool, tid, f, allow_abstract)?);
                }
                Ok(pool.intern_term(
                    tid,
                    &TermKey::ValNominal {
                        ty: *ty,
                        variant: None,
                        fields: &frozen,
                    },
                ))
            }
            ArenaObj::AnonRecord { names, fields } => {
                let mut pairs = Vec::with_capacity(fields.len());
                for (&name, &f) in names.iter().zip(fields.iter()) {
                    let ft = self.freeze_val_to_term(pool, tid, f, allow_abstract)?;
                    pairs.push((name, ft));
                }
                Ok(pool.intern_term(tid, &TermKey::ValRecord(&pairs)))
            }
            ArenaObj::Enum {
                ty,
                variant,
                fields,
                ..
            } => {
                let mut frozen = Vec::with_capacity(fields.len());
                for &f in fields {
                    frozen.push(self.freeze_val_to_term(pool, tid, f, allow_abstract)?);
                }
                Ok(pool.intern_term(
                    tid,
                    &TermKey::ValNominal {
                        ty: *ty,
                        variant: Some(*variant),
                        fields: &frozen,
                    },
                ))
            }
            ArenaObj::Object {
                names,
                types,
                fields,
            } => {
                let mut triples = Vec::with_capacity(fields.len());
                for (i, &f) in fields.iter().enumerate() {
                    let sym = names.get(i).and_then(|n| *n).unwrap_or(SymId::EMPTY);
                    let ft = self.freeze_val_to_term(pool, tid, f, allow_abstract)?;
                    let ety = types
                        .get(i)
                        .copied()
                        .filter(|&t| t != TermId::ANY_TYPE)
                        .unwrap_or_else(|| self.infer_val_type(pool, tid, f));
                    triples.push((sym, ety, ft));
                }
                Ok(pool.intern_term(tid, &TermKey::ValTypedRecord(&triples)))
            }
            ArenaObj::Optional { ty, inner } => {
                let value = match inner {
                    Some(v) => Some(self.freeze_val_to_term(pool, tid, *v, allow_abstract)?),
                    None => None,
                };
                Ok(pool.intern_term(tid, &TermKey::ValOptional { ty: *ty, value }))
            }
            ArenaObj::ErrorResult { ty, label, payload } => {
                let value = self.freeze_val_to_term(pool, tid, *payload, allow_abstract)?;
                Ok(pool.intern_term(
                    tid,
                    &TermKey::ValError {
                        ty: *ty,
                        label: *label,
                        value,
                    },
                ))
            }
            ArenaObj::BitVec { width, words } => Ok(pool.intern_term(
                tid,
                &TermKey::ValBitVec {
                    width: *width,
                    words,
                },
            )),
            ArenaObj::Closure { closure_id } => Ok(pool.intern_term(
                tid,
                &TermKey::ValStoreHandle {
                    store: crate::vm::CLOSURE_STORE_TAG,
                    index: u64::from(*closure_id),
                },
            )),
        }
    }
}

#[inline]
pub fn intern_i64_term(pool: &SemanticPool, tid: ThreadId, v: i64) -> TermId {
    if v == 0 {
        return TermId::VAL_INT_0;
    }
    if let Ok(i) = i32::try_from(v) {
        return pool.intern_term(tid, &TermKey::ValIntI32(i));
    }
    let big = BigIntData::from_i128(i128::from(v));
    pool.intern_term(
        tid,
        &TermKey::ValIntBig {
            negative: big.negative,
            limbs: &big.limbs,
        },
    )
}

#[inline]
pub fn intern_u64_term(pool: &SemanticPool, tid: ThreadId, v: u64) -> TermId {
    if v == 0 {
        return TermId::VAL_INT_0;
    }
    if let Ok(i) = i32::try_from(v) {
        return pool.intern_term(tid, &TermKey::ValIntI32(i));
    }
    let big = BigIntData::from_u128(u128::from(v));
    pool.intern_term(
        tid,
        &TermKey::ValIntBig {
            negative: false,
            limbs: &big.limbs,
        },
    )
}

#[inline]
pub fn intern_i128_term(pool: &SemanticPool, tid: ThreadId, v: i128) -> TermId {
    if v == 0 {
        return TermId::VAL_INT_0;
    }
    if let Ok(i) = i32::try_from(v) {
        return pool.intern_term(tid, &TermKey::ValIntI32(i));
    }
    let big = BigIntData::from_i128(v);
    pool.intern_term(
        tid,
        &TermKey::ValIntBig {
            negative: big.negative,
            limbs: &big.limbs,
        },
    )
}

#[inline]
pub fn intern_u128_term(pool: &SemanticPool, tid: ThreadId, v: u128) -> TermId {
    if v == 0 {
        return TermId::VAL_INT_0;
    }
    if let Ok(i) = i32::try_from(v) {
        return pool.intern_term(tid, &TermKey::ValIntI32(i));
    }
    let big = BigIntData::from_u128(v);
    pool.intern_term(
        tid,
        &TermKey::ValIntBig {
            negative: false,
            limbs: &big.limbs,
        },
    )
}
