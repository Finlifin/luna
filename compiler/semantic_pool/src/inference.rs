//! Unit-local temporary inference arena (`InferenceArena<'bump>`) with O(1)
//! checkpoint, O(writes) rollback, and static freeze barrier to [`SemanticPool`].
//!
//! Guarantees `01-semantic-pool.md` §6:
//! - No active `MetaId` can ever enter `SemanticPool` (`RawTag` has no `Meta` variant).
//! - Candidate probing (`checkpoint` / `rollback`) does zero heap clones (replaces
//!   `Arc<BTreeMap<MetaId, Variable>>`).
//! - `freeze` recursively resolves all `Meta` and `Instantiate` nodes and rejects any
//!   unresolved `MetaId` without polluting the pool.

use crate::handles::{RuntimeEnvId, Sort, TermId, ThreadId, TypeRef};
use crate::pool::SemanticPool;
use crate::runtime_env::{subst_term, subst_type_ref};
use std::cell::UnsafeCell;
use std::fmt;

/// Dense unit-local inference variable handle (scoped strictly to one `UnitElab`).
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MetaId(pub u32);

impl MetaId {
    #[inline(always)]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Dense handle into an [`InferenceArena`]'s `terms` vector.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InferTermId(pub u32);

impl InferTermId {
    #[inline(always)]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Resettable bump allocator for unit-local temporary slices (`InferTermId` arg lists).
///
/// Resetting at the end of an `AnalUnit` zeroes cursors in O(1) with zero per-node drop glue.
pub struct BumpArena {
    chunks: UnsafeCell<Vec<Vec<InferTermId>>>,
    chunk_capacity: usize,
}

impl BumpArena {
    pub fn new() -> Self {
        Self::with_chunk_capacity(4096)
    }

    pub fn with_chunk_capacity(chunk_capacity: usize) -> Self {
        let cap = chunk_capacity.max(64);
        Self {
            chunks: UnsafeCell::new(vec![Vec::with_capacity(cap)]),
            chunk_capacity: cap,
        }
    }

    /// Allocate a slice of `InferTermId`s that stays valid until `&mut self` calls `reset()`.
    pub fn alloc_slice(&self, src: &[InferTermId]) -> &[InferTermId] {
        if src.is_empty() {
            return &[];
        }
        // SAFETY: `BumpArena` is `!Sync` (unit-local single-threaded) and never reallocates
        // an existing chunk once pushed (new slices that don't fit start a fresh chunk).
        let chunks = unsafe { &mut *self.chunks.get() };
        let need = src.len();
        let last = chunks.last_mut().expect("at least one bump chunk");
        if last.len() + need > last.capacity() {
            let next_cap = self.chunk_capacity.max(need);
            chunks.push(Vec::with_capacity(next_cap));
        }
        let chunk = chunks.last_mut().expect("fresh chunk");
        let start = chunk.len();
        chunk.extend_from_slice(src);
        let ptr = unsafe { chunk.as_ptr().add(start) };
        unsafe { std::slice::from_raw_parts(ptr, need) }
    }

    /// O(1) reset between `AnalUnit`s (retains first chunk capacity, drops extra chunks).
    pub fn reset(&mut self) {
        let chunks = self.chunks.get_mut();
        chunks.truncate(1);
        chunks[0].clear();
    }
}

impl Default for BumpArena {
    fn default() -> Self {
        Self::new()
    }
}

/// Temporary inference term living exclusively inside one `UnitElab`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InferTerm<'bump> {
    /// Already frozen canonical `TypeRef` borrowed from `SemanticPool`.
    Frozen(TypeRef),
    /// Active unit-local unification variable.
    Meta(MetaId),
    /// Deferred frame instantiation (`template` has `Bound` slots; `args` still being inferred).
    Instantiate {
        template: TermId,
        env: RuntimeEnvId,
        args: &'bump [InferTermId],
    },
}

const UNASSIGNED: u32 = u32::MAX;

const FLAG_RESERVED_PRODUCER: u8 = 1 << 0;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct MetaSlot {
    sort: Sort,
    flags: u8,
    _pad: u16,
    assigned: u32, // UNASSIGNED or InferTermId.0
}

/// Zero-allocation checkpoint for speculative candidate probing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InferenceCheckpoint {
    undo_len: usize,
    vars_len: usize,
    terms_len: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InferenceError {
    Unresolved(MetaId),
    Cycle(MetaId),
    SortMismatch {
        meta: MetaId,
        expected: Sort,
        found: Sort,
    },
    AlreadyAssigned(MetaId),
}

impl fmt::Display for InferenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unresolved(id) => write!(f, "unresolved inference variable ?{}", id.0),
            Self::Cycle(id) => write!(f, "cyclic inference assignment at ?{}", id.0),
            Self::SortMismatch {
                meta,
                expected,
                found,
            } => write!(
                f,
                "inference sort mismatch on ?{}: expected {expected:?}, found {found:?}",
                meta.0
            ),
            Self::AlreadyAssigned(id) => write!(f, "inference variable ?{} already assigned", id.0),
        }
    }
}

impl std::error::Error for InferenceError {}

/// Zero-clone, O(writes)-rollback unit-local inference arena.
pub struct InferenceArena<'bump> {
    bump: &'bump BumpArena,
    vars: Vec<MetaSlot>,
    terms: Vec<InferTerm<'bump>>,
    undo_log: Vec<(MetaId, u32)>,
}

impl<'bump> InferenceArena<'bump> {
    pub fn new(bump: &'bump BumpArena) -> Self {
        Self {
            bump,
            vars: Vec::new(),
            terms: Vec::new(),
            undo_log: Vec::new(),
        }
    }

    pub fn fresh_meta(&mut self, sort: Sort, reserved_for_producer: bool) -> MetaId {
        let id = MetaId(self.vars.len() as u32);
        self.vars.push(MetaSlot {
            sort,
            flags: if reserved_for_producer {
                FLAG_RESERVED_PRODUCER
            } else {
                0
            },
            _pad: 0,
            assigned: UNASSIGNED,
        });
        id
    }

    #[inline]
    pub fn meta_sort(&self, meta: MetaId) -> Sort {
        self.vars[meta.index()].sort
    }

    #[inline]
    pub fn is_reserved_for_producer(&self, meta: MetaId) -> bool {
        (self.vars[meta.index()].flags & FLAG_RESERVED_PRODUCER) != 0
    }

    pub fn frozen(&mut self, ty_ref: TypeRef) -> InferTermId {
        let id = InferTermId(self.terms.len() as u32);
        self.terms.push(InferTerm::Frozen(ty_ref));
        id
    }

    pub fn meta_term(&mut self, meta: MetaId) -> InferTermId {
        let id = InferTermId(self.terms.len() as u32);
        self.terms.push(InferTerm::Meta(meta));
        id
    }

    pub fn instantiate(
        &mut self,
        template: TermId,
        env: RuntimeEnvId,
        args: &[InferTermId],
    ) -> InferTermId {
        let bumped = self.bump.alloc_slice(args);
        let id = InferTermId(self.terms.len() as u32);
        self.terms.push(InferTerm::Instantiate {
            template,
            env,
            args: bumped,
        });
        id
    }

    #[inline]
    pub fn term(&self, id: InferTermId) -> InferTerm<'bump> {
        self.terms[id.index()]
    }

    #[inline]
    pub fn assigned(&self, meta: MetaId) -> Option<InferTermId> {
        let raw = self.vars[meta.index()].assigned;
        if raw == UNASSIGNED {
            None
        } else {
            Some(InferTermId(raw))
        }
    }

    /// Assign `meta := term`, logging the previous value for O(1) rollback.
    pub fn assign(&mut self, meta: MetaId, value: InferTermId) -> Result<(), InferenceError> {
        let slot = &mut self.vars[meta.index()];
        if slot.assigned != UNASSIGNED {
            return Err(InferenceError::AlreadyAssigned(meta));
        }
        let prev = slot.assigned;
        slot.assigned = value.0;
        self.undo_log.push((meta, prev));
        Ok(())
    }

    /// Zero-allocation speculative checkpoint.
    #[inline]
    pub fn checkpoint(&self) -> InferenceCheckpoint {
        InferenceCheckpoint {
            undo_len: self.undo_log.len(),
            vars_len: self.vars.len(),
            terms_len: self.terms.len(),
        }
    }

    /// O(writes) rollback to `cp`.
    pub fn rollback(&mut self, cp: InferenceCheckpoint) {
        while self.undo_log.len() > cp.undo_len {
            let (meta, prev) = self.undo_log.pop().expect("undo entry");
            if meta.index() < cp.vars_len {
                self.vars[meta.index()].assigned = prev;
            }
        }
        self.vars.truncate(cp.vars_len);
        self.terms.truncate(cp.terms_len);
    }

    /// Commit a speculative probe (0 cycles).
    #[inline]
    pub fn commit(&mut self, _cp: InferenceCheckpoint) {}

    /// Freeze an `InferTermId` into a permanent, meta-free [`TypeRef`] in `pool`.
    ///
    /// Returns `Err(InferenceError::Unresolved(meta))` or `Err(InferenceError::Cycle(meta))`
    /// without mutating `pool` if any reachable `MetaId` is unresolved or cyclic.
    pub fn freeze(
        &self,
        pool: &SemanticPool,
        tid: ThreadId,
        root: InferTermId,
    ) -> Result<TypeRef, InferenceError> {
        let mut active_metas = Vec::new();
        self.freeze_inner(pool, tid, root, &mut active_metas)
    }

    fn freeze_inner(
        &self,
        pool: &SemanticPool,
        tid: ThreadId,
        node: InferTermId,
        active_metas: &mut Vec<MetaId>,
    ) -> Result<TypeRef, InferenceError> {
        match self.terms[node.index()] {
            InferTerm::Frozen(tr) => Ok(tr),
            InferTerm::Meta(meta) => {
                if active_metas.contains(&meta) {
                    return Err(InferenceError::Cycle(meta));
                }
                let Some(target) = self.assigned(meta) else {
                    return Err(InferenceError::Unresolved(meta));
                };
                active_metas.push(meta);
                let res = self.freeze_inner(pool, tid, target, active_metas);
                active_metas.pop();
                let tr = res?;
                let found_sort = pool.sort(tr.core);
                let expected_sort = self.meta_sort(meta);
                if found_sort != expected_sort {
                    return Err(InferenceError::SortMismatch {
                        meta,
                        expected: expected_sort,
                        found: found_sort,
                    });
                }
                Ok(tr)
            }
            InferTerm::Instantiate {
                template,
                env,
                args,
            } => {
                // First freeze ALL args before touching the pool for the outer substitution
                // so any unresolved meta aborts cleanly before interning the instantiated core.
                let mut frozen_args = Vec::with_capacity(args.len());
                for &arg in args {
                    frozen_args.push(self.freeze_inner(pool, tid, arg, active_metas)?);
                }
                let core_args: Vec<TermId> = frozen_args.iter().map(|tr| tr.core).collect();
                if env == RuntimeEnvId::EMPTY {
                    let core = subst_term(pool, tid, template, 0, &core_args);
                    Ok(TypeRef::from_closed(core))
                } else {
                    let rt_args: Vec<Option<crate::runtime_env::RuntimeAtom>> = frozen_args
                        .iter()
                        .map(|tr| {
                            if tr.env != RuntimeEnvId::EMPTY {
                                pool.env_atoms(tr.env).first().copied()
                            } else {
                                None
                            }
                        })
                        .collect();
                    Ok(subst_type_ref(
                        pool,
                        tid,
                        TypeRef::new(template, env),
                        0,
                        &core_args,
                        &rt_args,
                    ))
                }
            }
        }
    }
}
