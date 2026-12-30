//! Zig-style pooled `DepGraph`, 2-bit `AtomicBitMap2`, Push-Pull `potentially_outdated`
//! refcount Early Cutoff, mutual-recursion cycle breaker, and CSR + high-bit single-edge
//! inline disk snapshots (`02-fcu-and-concurrency.md` §5).

use std::collections::VecDeque;
use std::ptr;
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

use parking_lot::RwLock;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::handles::{DeclId, ModuleId, PackageId, SymId, TypeHeadKey, UnitSlotIdx};
use crate::scratch::LocalDepSink;
use crate::single_flight::UnitTable;
use crate::unit::{AnalUnit, AnalUnitKind, VerifyKey};

// ── All 19 Fine-Grained `Dependee` Variants ─────────────────────────────────

/// Every fine-grained observable semantic fact an `AnalUnit` can depend on
/// (`02-fcu-and-concurrency.md` §5.1). All variants are `Copy`, zero heap strings.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Dependee {
    SrcHeaderHash(DeclId),
    SrcBodyHash(DeclId),
    DeclSig(DeclId),
    NominalHeader(DeclId),
    NominalLayout(DeclId),
    ConstVal(DeclId),
    StaticDecl(DeclId),
    AliasDef(DeclId),
    TraitHeader(DeclId),
    TraitAssoc(DeclId),
    ImplSet { trait_id: DeclId, head: TypeHeadKey },
    BlanketImplSet(DeclId),
    InherentSet { head: TypeHeadKey, name: SymId },
    FnSummary(DeclId),
    ModuleExport { module: ModuleId, name: SymId },
    ModuleExportedTraits(ModuleId),
    BuildConfigKey { pkg: PackageId, key: SymId },
    OpenCandidates(DeclId),
    MacroClosure(DeclId),
    DeclAttributes(DeclId),
}

impl Dependee {
    /// Returns the canonical `Dependee` produced by `unit`, if `unit` maps 1:1 to a `Dependee`.
    pub fn produced_by_unit(unit: AnalUnit) -> Option<Self> {
        match unit.kind {
            AnalUnitKind::DeclAttributes => Some(Self::DeclAttributes(DeclId(unit.id))),
            AnalUnitKind::DeclSig => Some(Self::DeclSig(DeclId(unit.id))),
            AnalUnitKind::NominalHeader => Some(Self::NominalHeader(DeclId(unit.id))),
            AnalUnitKind::NominalLayout => Some(Self::NominalLayout(DeclId(unit.id))),
            AnalUnitKind::ConstVal => Some(Self::ConstVal(DeclId(unit.id))),
            AnalUnitKind::StaticDecl => Some(Self::StaticDecl(DeclId(unit.id))),
            AnalUnitKind::AliasDef => Some(Self::AliasDef(DeclId(unit.id))),
            AnalUnitKind::TraitHeader => Some(Self::TraitHeader(DeclId(unit.id))),
            AnalUnitKind::TraitAssoc => Some(Self::TraitAssoc(DeclId(unit.id))),
            AnalUnitKind::OpenDef => Some(Self::OpenCandidates(DeclId(unit.id))),
            AnalUnitKind::FnVerify => match VerifyKey::from_anal_unit(unit) {
                Some(VerifyKey::Decl(decl)) => Some(Self::FnSummary(decl)),
                _ => None,
            },
            AnalUnitKind::ModuleExports => Some(Self::ModuleExportedTraits(ModuleId(unit.id))),
            _ => None,
        }
    }

    /// Encode this `Dependee` into a compact 3-word Pod triple `(tag, a, b)` for `.flimg` persistence.
    pub const fn to_pod(self) -> [u32; 4] {
        match self {
            Self::SrcHeaderHash(d) => [0, d.0, 0, 0],
            Self::SrcBodyHash(d) => [1, d.0, 0, 0],
            Self::DeclSig(d) => [2, d.0, 0, 0],
            Self::NominalHeader(d) => [3, d.0, 0, 0],
            Self::NominalLayout(d) => [4, d.0, 0, 0],
            Self::ConstVal(d) => [5, d.0, 0, 0],
            Self::StaticDecl(d) => [6, d.0, 0, 0],
            Self::AliasDef(d) => [7, d.0, 0, 0],
            Self::TraitHeader(d) => [8, d.0, 0, 0],
            Self::TraitAssoc(d) => [9, d.0, 0, 0],
            Self::ImplSet { trait_id, head } => [10, trait_id.0, head.kind as u32, head.payload],
            Self::BlanketImplSet(d) => [11, d.0, 0, 0],
            Self::InherentSet { head, name } => [12, head.kind as u32, head.payload, name.0],
            Self::FnSummary(d) => [13, d.0, 0, 0],
            Self::ModuleExport { module, name } => [14, module.0, name.0, 0],
            Self::ModuleExportedTraits(m) => [15, m.0, 0, 0],
            Self::BuildConfigKey { pkg, key } => [16, pkg.0 as u32, key.0, 0],
            Self::OpenCandidates(d) => [17, d.0, 0, 0],
            Self::MacroClosure(d) => [18, d.0, 0, 0],
            Self::DeclAttributes(d) => [19, d.0, 0, 0],
        }
    }

    /// Decode a Pod triple back into a `Dependee`.
    pub fn from_pod(words: [u32; 4]) -> Option<Self> {
        let decode_head = |kind: u32, payload: u32| -> Option<TypeHeadKey> {
            use crate::handles::TypeHeadKind;
            let k = match kind {
                0 => TypeHeadKind::Nominal,
                1 => TypeHeadKind::NormalForm,
                2 => TypeHeadKind::TraitObject,
                3 => TypeHeadKind::Primitive,
                4 => TypeHeadKind::PrimitiveBitVec,
                5 => TypeHeadKind::Pointer,
                6 => TypeHeadKind::Optional,
                7 => TypeHeadKind::ErrorResult,
                8 => TypeHeadKind::Computation,
                9 => TypeHeadKind::Tuple,
                10 => TypeHeadKind::Record,
                11 => TypeHeadKind::Function,
                12 => TypeHeadKind::Closure,
                13 => TypeHeadKind::CodeExpr,
                14 => TypeHeadKind::CodePattern,
                15 => TypeHeadKind::Any,
                _ => return None,
            };
            Some(TypeHeadKey::new(k, payload))
        };
        match words[0] {
            0 => Some(Self::SrcHeaderHash(DeclId(words[1]))),
            1 => Some(Self::SrcBodyHash(DeclId(words[1]))),
            2 => Some(Self::DeclSig(DeclId(words[1]))),
            3 => Some(Self::NominalHeader(DeclId(words[1]))),
            4 => Some(Self::NominalLayout(DeclId(words[1]))),
            5 => Some(Self::ConstVal(DeclId(words[1]))),
            6 => Some(Self::StaticDecl(DeclId(words[1]))),
            7 => Some(Self::AliasDef(DeclId(words[1]))),
            8 => Some(Self::TraitHeader(DeclId(words[1]))),
            9 => Some(Self::TraitAssoc(DeclId(words[1]))),
            10 => Some(Self::ImplSet {
                trait_id: DeclId(words[1]),
                head: decode_head(words[2], words[3])?,
            }),
            11 => Some(Self::BlanketImplSet(DeclId(words[1]))),
            12 => Some(Self::InherentSet {
                head: decode_head(words[1], words[2])?,
                name: SymId(words[3]),
            }),
            13 => Some(Self::FnSummary(DeclId(words[1]))),
            14 => Some(Self::ModuleExport {
                module: ModuleId(words[1]),
                name: SymId(words[2]),
            }),
            15 => Some(Self::ModuleExportedTraits(ModuleId(words[1]))),
            16 => Some(Self::BuildConfigKey {
                pkg: PackageId(words[1] as u16),
                key: SymId(words[2]),
            }),
            17 => Some(Self::OpenCandidates(DeclId(words[1]))),
            18 => Some(Self::MacroClosure(DeclId(words[1]))),
            19 => Some(Self::DeclAttributes(DeclId(words[1]))),
            _ => None,
        }
    }
}

// ── 2-Bit Compact Atomic Status Bitmap (`AtomicBitMap2`) ────────────────────

/// 2-bit per-unit incremental status (`02-fcu-and-concurrency.md` §5.2).
/// 32 units per `AtomicU64`, 256 units per 64-byte cache line.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UnitStatus {
    Clean = 0b00,
    MaybeDirty = 0b01,
    Computing = 0b10,
    Verified = 0b11,
}

impl UnitStatus {
    #[inline(always)]
    pub const fn from_bits(bits: u64) -> Self {
        match bits & 0b11 {
            0b00 => Self::Clean,
            0b01 => Self::MaybeDirty,
            0b10 => Self::Computing,
            _ => Self::Verified,
        }
    }
}

const BITMAP_WORDS_PER_CHUNK: usize = 1024; // 1024 * 32 = 32,768 units per 8 KiB chunk

const BITMAP_UNITS_PER_CHUNK: usize = BITMAP_WORDS_PER_CHUNK * 32;

const BITMAP_MAX_CHUNKS: usize = 64; // 2,097,152 units max

/// Lock-free chunked 2-bit status bitmap indexed by `UnitSlotIdx`.
pub struct AtomicBitMap2 {
    chunks: Box<[AtomicPtr<Box<[AtomicU64]>>; BITMAP_MAX_CHUNKS]>,
}

unsafe impl Send for AtomicBitMap2 {}

unsafe impl Sync for AtomicBitMap2 {}

impl AtomicBitMap2 {
    pub fn new() -> Self {
        let mut vec = Vec::with_capacity(BITMAP_MAX_CHUNKS);
        for _ in 0..BITMAP_MAX_CHUNKS {
            vec.push(AtomicPtr::new(ptr::null_mut()));
        }
        let chunks: Box<[AtomicPtr<Box<[AtomicU64]>>; BITMAP_MAX_CHUNKS]> = vec
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("exact BITMAP_MAX_CHUNKS"));
        Self { chunks }
    }

    #[inline]
    pub fn get(&self, idx: UnitSlotIdx) -> UnitStatus {
        let u = idx.index();
        let chunk_idx = u / BITMAP_UNITS_PER_CHUNK;
        if chunk_idx >= BITMAP_MAX_CHUNKS {
            return UnitStatus::Clean;
        }
        let ptr = self.chunks[chunk_idx].load(Ordering::Acquire);
        if ptr.is_null() {
            return UnitStatus::Clean;
        }
        let in_chunk = u % BITMAP_UNITS_PER_CHUNK;
        let word_idx = in_chunk / 32;
        let shift = (in_chunk % 32) * 2;
        // SAFETY: Chunk stays alive until `Drop`.
        let word = unsafe { (*ptr)[word_idx].load(Ordering::Acquire) };
        UnitStatus::from_bits(word >> shift)
    }

    #[inline]
    pub fn set(&self, idx: UnitSlotIdx, status: UnitStatus) {
        let u = idx.index();
        let chunk_idx = u / BITMAP_UNITS_PER_CHUNK;
        assert!(chunk_idx < BITMAP_MAX_CHUNKS);
        let ptr = self.ensure_chunk(chunk_idx);
        let in_chunk = u % BITMAP_UNITS_PER_CHUNK;
        let word_idx = in_chunk / 32;
        let shift = (in_chunk % 32) * 2;
        let mask = !(0b11u64 << shift);
        let val = (status as u64) << shift;
        // SAFETY: Chunk stays alive until `Drop`.
        let atom = unsafe { &(*ptr)[word_idx] };
        let mut cur = atom.load(Ordering::Relaxed);
        loop {
            let next = (cur & mask) | val;
            match atom.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Snapshot the first `unit_count` 2-bit status entries packed into `Vec<u64>`.
    pub fn snapshot_words(&self, unit_count: usize) -> Vec<u64> {
        let word_count = unit_count.div_ceil(32);
        let mut out = vec![0u64; word_count];
        for (w, dst) in out.iter_mut().enumerate() {
            let chunk_idx = w / BITMAP_WORDS_PER_CHUNK;
            let in_chunk = w % BITMAP_WORDS_PER_CHUNK;
            if chunk_idx < BITMAP_MAX_CHUNKS {
                let ptr = self.chunks[chunk_idx].load(Ordering::Acquire);
                if !ptr.is_null() {
                    // SAFETY: Chunk stays alive until `Drop`.
                    *dst = unsafe { (*ptr)[in_chunk].load(Ordering::Acquire) };
                }
            }
        }
        out
    }

    /// Restore status words from a persisted snapshot.
    pub fn restore_words(&self, words: &[u64]) {
        for (w, &val) in words.iter().enumerate() {
            let chunk_idx = w / BITMAP_WORDS_PER_CHUNK;
            let in_chunk = w % BITMAP_WORDS_PER_CHUNK;
            if chunk_idx < BITMAP_MAX_CHUNKS {
                let ptr = self.ensure_chunk(chunk_idx);
                // SAFETY: Chunk stays alive until `Drop`.
                unsafe { (*ptr)[in_chunk].store(val, Ordering::Release) };
            }
        }
    }

    fn ensure_chunk(&self, chunk_idx: usize) -> *mut Box<[AtomicU64]> {
        let cur = self.chunks[chunk_idx].load(Ordering::Acquire);
        if !cur.is_null() {
            return cur;
        }
        let mut words = Vec::with_capacity(BITMAP_WORDS_PER_CHUNK);
        for _ in 0..BITMAP_WORDS_PER_CHUNK {
            words.push(AtomicU64::new(0));
        }
        let raw = Box::into_raw(Box::new(words.into_boxed_slice()));
        match self.chunks[chunk_idx].compare_exchange(
            ptr::null_mut(),
            raw,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => raw,
            Err(winner) => {
                unsafe { drop(Box::from_raw(raw)) };
                winner
            }
        }
    }
}

impl Default for AtomicBitMap2 {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for AtomicBitMap2 {
    fn drop(&mut self) {
        for slot in self.chunks.iter_mut() {
            let ptr = *slot.get_mut();
            if !ptr.is_null() {
                unsafe { drop(Box::from_raw(ptr)) };
            }
        }
    }
}

// ── 16-Byte Pooled `DepEntry` & `DepGraph` ──────────────────────────────────

#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct DepEntryIdx(pub u32);

impl DepEntryIdx {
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

/// Exact 16-byte pooled bidirectional dependency edge (`02-fcu-and-concurrency.md` §5.2).
/// 4 entries per 64-byte cache line; zero per-edge heap allocations!
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DepEntry {
    /// Depending unit (`UnitSlotIdx::NONE` = sentinel head node for a `Dependee` list).
    pub depender: UnitSlotIdx,
    /// Doubly-linked list of all dependers watching the same `Dependee`.
    pub next_depender: DepEntryIdx,
    pub prev_depender: DepEntryIdx,
    /// Singly-linked list of all `Dependee`s watched by the same `depender`.
    pub next_dependee: DepEntryIdx,
}

/// Whether the dependee being marked outdated was already marked `potentially_outdated` (PO)
/// in an earlier transitive sweep.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OutdatedKind {
    NotMarkedPo,
    MarkedPo,
}

/// Outcome of re-analyzing an outdated unit and comparing its output fingerprint.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EarlyCutoffOutcome {
    /// Output fingerprint was bit-identical: downstream PO dependers were restored to `Clean`!
    Unchanged,
    /// Output fingerprint changed: downstream PO dependers were promoted to `outdated`.
    Changed,
}

struct DepGraphInner {
    entries: Vec<DepEntry>,
    free_entries: Vec<DepEntryIdx>,
    dependee_heads: FxHashMap<Dependee, DepEntryIdx>,
    first_dependency: Vec<DepEntryIdx>,

    /// Zig-style PO refcount tables:
    /// - `potentially_outdated[u]` = number of upstream PO dependees of `u`.
    /// - `outdated[u]` = number of upstream PO dependees of definitely-outdated `u`.
    /// - `outdated_ready` = queue of outdated units whose `po_deps == 0`.
    potentially_outdated: FxHashMap<UnitSlotIdx, u32>,
    outdated: FxHashMap<UnitSlotIdx, u32>,
    outdated_ready: VecDeque<UnitSlotIdx>,

    /// Previous 128-bit output fingerprints per `Dependee` for Early Cutoff.
    dependee_fingerprints: FxHashMap<Dependee, u128>,
    /// Optional explicit unit -> extra produced dependees (e.g. `ModuleExports` -> specific `ModuleExport`s).
    extra_produced: FxHashMap<UnitSlotIdx, Vec<Dependee>>,
}

impl DepGraphInner {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            free_entries: Vec::new(),
            dependee_heads: FxHashMap::default(),
            first_dependency: Vec::new(),
            potentially_outdated: FxHashMap::default(),
            outdated: FxHashMap::default(),
            outdated_ready: VecDeque::new(),
            dependee_fingerprints: FxHashMap::default(),
            extra_produced: FxHashMap::default(),
        }
    }

    #[inline]
    fn alloc_entry(&mut self, entry: DepEntry) -> DepEntryIdx {
        if let Some(idx) = self.free_entries.pop() {
            self.entries[idx.index()] = entry;
            idx
        } else {
            let idx = DepEntryIdx(self.entries.len() as u32);
            self.entries.push(entry);
            idx
        }
    }

    fn get_or_create_dependee_head(&mut self, dependee: Dependee) -> DepEntryIdx {
        if let Some(&head) = self.dependee_heads.get(&dependee) {
            return head;
        }
        let head = self.alloc_entry(DepEntry {
            depender: UnitSlotIdx::NONE,
            next_depender: DepEntryIdx::NONE,
            prev_depender: DepEntryIdx::NONE,
            next_dependee: DepEntryIdx::NONE,
        });
        self.dependee_heads.insert(dependee, head);
        head
    }

    fn ensure_depender_slot(&mut self, depender: UnitSlotIdx) {
        let need = depender.index() + 1;
        if self.first_dependency.len() < need {
            self.first_dependency.resize(need, DepEntryIdx::NONE);
        }
    }

    /// Unlink all existing dependency edges for `depender` in O(deg) and return them to `free_entries`.
    fn unlink_unit_deps(&mut self, depender: UnitSlotIdx) {
        let idx = depender.index();
        if idx >= self.first_dependency.len() {
            return;
        }
        let mut cur = self.first_dependency[idx];
        self.first_dependency[idx] = DepEntryIdx::NONE;

        while !cur.is_none() {
            let entry = self.entries[cur.index()];
            let prev = entry.prev_depender;
            let next = entry.next_depender;
            if !prev.is_none() {
                self.entries[prev.index()].next_depender = next;
            }
            if !next.is_none() {
                self.entries[next.index()].prev_depender = prev;
            }
            self.free_entries.push(cur);
            cur = entry.next_dependee;
        }
    }

    /// Replace all dependencies of `depender` with `deps` in O(old + new) with freelist reuse.
    fn set_unit_deps<I: IntoIterator<Item = Dependee>>(&mut self, depender: UnitSlotIdx, deps: I) {
        self.ensure_depender_slot(depender);
        self.unlink_unit_deps(depender);

        let mut head_dependee = DepEntryIdx::NONE;
        for dependee in deps {
            let sentinel = self.get_or_create_dependee_head(dependee);
            let old_first = self.entries[sentinel.index()].next_depender;
            let new_idx = self.alloc_entry(DepEntry {
                depender,
                next_depender: old_first,
                prev_depender: sentinel,
                next_dependee: head_dependee,
            });
            self.entries[sentinel.index()].next_depender = new_idx;
            if !old_first.is_none() {
                self.entries[old_first.index()].prev_depender = new_idx;
            }
            head_dependee = new_idx;
        }
        self.first_dependency[depender.index()] = head_dependee;
    }

    fn dependers_of(&self, dependee: Dependee) -> Vec<UnitSlotIdx> {
        let Some(&sentinel) = self.dependee_heads.get(&dependee) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut cur = self.entries[sentinel.index()].next_depender;
        while !cur.is_none() {
            let e = self.entries[cur.index()];
            debug_assert!(!e.depender.is_none());
            out.push(e.depender);
            cur = e.next_depender;
        }
        out
    }

    fn depender_fanout(&self, dependee: Dependee) -> usize {
        let Some(&sentinel) = self.dependee_heads.get(&dependee) else {
            return 0;
        };
        let mut count = 0usize;
        let mut cur = self.entries[sentinel.index()].next_depender;
        while !cur.is_none() {
            count += 1;
            cur = self.entries[cur.index()].next_depender;
        }
        count
    }

    fn produced_dependees(&self, unit_idx: UnitSlotIdx, units: &UnitTable) -> Vec<Dependee> {
        let mut out = Vec::new();
        if let Some(d) = Dependee::produced_by_unit(units.unit_of(unit_idx)) {
            out.push(d);
        }
        if let Some(extra) = self.extra_produced.get(&unit_idx) {
            out.extend_from_slice(extra);
        }
        out
    }

    fn mark_transitive_po(
        &mut self,
        unit_idx: UnitSlotIdx,
        units: &UnitTable,
        status_bits: &AtomicBitMap2,
    ) {
        let produced = self.produced_dependees(unit_idx, units);
        for dep in produced {
            let dependers = self.dependers_of(dep);
            for v in dependers {
                if let Some(po) = self.outdated.get_mut(&v) {
                    *po += 1;
                } else if let Some(po) = self.potentially_outdated.get_mut(&v) {
                    *po += 1;
                } else {
                    self.potentially_outdated.insert(v, 1);
                    status_bits.set(v, UnitStatus::MaybeDirty);
                    self.mark_transitive_po(v, units, status_bits);
                }
            }
        }
    }

    fn mark_dependee_outdated(
        &mut self,
        kind: OutdatedKind,
        dependee: Dependee,
        units: &UnitTable,
        status_bits: &AtomicBitMap2,
    ) {
        let dependers = self.dependers_of(dependee);
        for u in dependers {
            match kind {
                OutdatedKind::NotMarkedPo => {
                    if let Some(po) = self.potentially_outdated.remove(&u) {
                        self.outdated.insert(u, po);
                        if po == 0 {
                            self.outdated_ready.push_back(u);
                        }
                    } else if !self.outdated.contains_key(&u) {
                        self.outdated.insert(u, 0);
                        self.outdated_ready.push_back(u);
                        status_bits.set(u, UnitStatus::MaybeDirty);
                        self.mark_transitive_po(u, units, status_bits);
                    }
                }
                OutdatedKind::MarkedPo => {
                    if let Some(po) = self.potentially_outdated.remove(&u) {
                        let new_po = po.saturating_sub(1);
                        self.outdated.insert(u, new_po);
                        if new_po == 0 {
                            self.outdated_ready.push_back(u);
                        }
                    } else if let Some(po) = self.outdated.get_mut(&u) {
                        *po = po.saturating_sub(1);
                        if *po == 0 {
                            self.outdated_ready.push_back(u);
                        }
                    } else {
                        self.outdated.insert(u, 0);
                        self.outdated_ready.push_back(u);
                        status_bits.set(u, UnitStatus::MaybeDirty);
                        self.mark_transitive_po(u, units, status_bits);
                    }
                }
            }
        }
    }

    fn mark_po_dependee_up_to_date(
        &mut self,
        dependee: Dependee,
        units: &UnitTable,
        status_bits: &AtomicBitMap2,
    ) {
        let dependers = self.dependers_of(dependee);
        for d in dependers {
            if let Some(po) = self.outdated.get_mut(&d) {
                *po = po.saturating_sub(1);
                if *po == 0 {
                    self.outdated_ready.push_back(d);
                }
            } else if let Some(po) = self.potentially_outdated.get_mut(&d) {
                *po = po.saturating_sub(1);
                if *po == 0 {
                    self.potentially_outdated.remove(&d);
                    status_bits.set(d, UnitStatus::Clean);
                    let produced = self.produced_dependees(d, units);
                    for child_dep in produced {
                        self.mark_po_dependee_up_to_date(child_dep, units, status_bits);
                    }
                }
            }
        }
    }
}

/// Concurrent Zig-style pooled dependency graph with Early Cutoff and CSR snapshot export.
pub struct DepGraph {
    track_edges: bool,
    inner: RwLock<DepGraphInner>,
    pub status_bits: AtomicBitMap2,
}

impl DepGraph {
    pub fn new(track_edges: bool) -> Self {
        Self {
            track_edges,
            inner: RwLock::new(DepGraphInner::new()),
            status_bits: AtomicBitMap2::new(),
        }
    }

    #[inline(always)]
    pub fn track_edges(&self) -> bool {
        self.track_edges
    }

    #[inline]
    pub fn status(&self, idx: UnitSlotIdx) -> UnitStatus {
        self.status_bits.get(idx)
    }

    #[inline]
    pub fn mark_computing(&self, idx: UnitSlotIdx) {
        self.status_bits.set(idx, UnitStatus::Computing);
    }

    #[inline]
    pub fn mark_verified(&self, idx: UnitSlotIdx) {
        self.status_bits.set(idx, UnitStatus::Verified);
    }

    /// Flush a unit's deduplicated `LocalDepSink` in a single batch lock.
    pub fn set_unit_deps(&self, depender: UnitSlotIdx, sink: &LocalDepSink) {
        if !self.track_edges {
            return;
        }
        self.inner.write().set_unit_deps(depender, sink.iter());
    }

    /// Direct edge registration helper (useful for tests and incremental hydration).
    pub fn set_unit_deps_slice(&self, depender: UnitSlotIdx, deps: &[Dependee]) {
        if !self.track_edges {
            return;
        }
        self.inner
            .write()
            .set_unit_deps(depender, deps.iter().copied());
    }

    /// Associate an additional produced `Dependee` with `unit_idx` (e.g. a specific `ModuleExport`).
    pub fn register_produced_dependee(&self, unit_idx: UnitSlotIdx, dependee: Dependee) {
        let mut inner = self.inner.write();
        let list = inner.extra_produced.entry(unit_idx).or_default();
        if !list.contains(&dependee) {
            list.push(dependee);
        }
    }

    /// Seed or update the stored 128-bit output fingerprint for `dependee`.
    pub fn set_fingerprint(&self, dependee: Dependee, fp: u128) {
        self.inner
            .write()
            .dependee_fingerprints
            .insert(dependee, fp);
    }

    /// Read the stored 128-bit output fingerprint for `dependee`.
    pub fn fingerprint(&self, dependee: Dependee) -> Option<u128> {
        self.inner
            .read()
            .dependee_fingerprints
            .get(&dependee)
            .copied()
    }

    /// Push phase: mark `dependee` outdated (initial input change or post-recompute change).
    pub fn mark_dependee_outdated(
        &self,
        kind: OutdatedKind,
        dependee: Dependee,
        units: &UnitTable,
    ) {
        self.inner
            .write()
            .mark_dependee_outdated(kind, dependee, units, &self.status_bits);
    }

    /// Early-cutoff helper: declare `dependee` unchanged and decrement PO refcounts downstream.
    pub fn mark_po_dependee_up_to_date(&self, dependee: Dependee, units: &UnitTable) {
        self.inner
            .write()
            .mark_po_dependee_up_to_date(dependee, units, &self.status_bits);
    }

    /// Complete re-analysis of a leaf unit (such as an opaque `FnBody` or `CodegenUnit`)
    /// that produces no downstream `Dependee`.
    pub fn finish_leaf_reanalysis(&self, unit_idx: UnitSlotIdx) {
        let mut inner = self.inner.write();
        inner.outdated.remove(&unit_idx);
        inner.potentially_outdated.remove(&unit_idx);
        self.status_bits.set(unit_idx, UnitStatus::Verified);
    }

    /// Complete re-analysis of `unit_idx` producing `dependee` with fingerprint `new_fp`.
    ///
    /// - If `new_fp` matches the stored fingerprint -> **Early Cutoff**: restores downstream PO
    ///   dependers whose refcount hits 0 back to `UnitStatus::Clean`!
    /// - If `new_fp` changed -> updates stored fingerprint and promotes downstream PO dependers
    ///   into `outdated` / `outdated_ready`.
    pub fn finish_reanalysis(
        &self,
        unit_idx: UnitSlotIdx,
        dependee: Dependee,
        new_fp: u128,
        units: &UnitTable,
    ) -> EarlyCutoffOutcome {
        let mut inner = self.inner.write();
        inner.outdated.remove(&unit_idx);
        inner.potentially_outdated.remove(&unit_idx);
        self.status_bits.set(unit_idx, UnitStatus::Verified);

        let unchanged = inner
            .dependee_fingerprints
            .get(&dependee)
            .copied()
            .is_some_and(|old| old == new_fp);

        if unchanged {
            inner.mark_po_dependee_up_to_date(dependee, units, &self.status_bits);
            EarlyCutoffOutcome::Unchanged
        } else {
            inner.dependee_fingerprints.insert(dependee, new_fp);
            inner.mark_dependee_outdated(
                OutdatedKind::MarkedPo,
                dependee,
                units,
                &self.status_bits,
            );
            EarlyCutoffOutcome::Changed
        }
    }

    /// Pull phase + mutual-recursion cycle breaker (`02-fcu-and-concurrency.md` §5.3).
    ///
    /// Returns the next batch of ready outdated units (all with `po_deps == 0`).
    /// - If `outdated` is empty, clears any remaining closed-cycle `potentially_outdated` entries
    ///   back to `Clean` and returns empty.
    /// - If `outdated_ready` is empty while `outdated` is non-empty (mutually recursive cycle),
    ///   selects the unit with highest depender fanout (deferring `FnBody` and `ComptimeBlock`),
    ///   promotes it to ready, and returns it to break the cycle.
    pub fn find_outdated_to_analyze(&self, units: &UnitTable) -> Vec<UnitSlotIdx> {
        let mut inner = self.inner.write();

        // 1. Drain all genuinely ready units (po_deps == 0).
        let mut ready = Vec::new();
        let mut seen = FxHashSet::default();
        while let Some(u) = inner.outdated_ready.pop_front() {
            if inner.outdated.get(&u).copied() == Some(0) && seen.insert(u) {
                ready.push(u);
            }
        }
        if !ready.is_empty() {
            return ready;
        }

        // 2. If `outdated` is empty, any leftover `potentially_outdated` units are closed cycles
        //    with zero changed roots -> restore to Clean and finish!
        if inner.outdated.is_empty() {
            for (u, _) in inner.potentially_outdated.drain() {
                self.status_bits.set(u, UnitStatus::Clean);
            }
            return Vec::new();
        }

        // 3. Mutually recursive cycle breaker: pick candidate in `outdated ∪ potentially_outdated`
        //    with highest depender fanout, skipping `FnBody`/`ComptimeBlock` when other kinds exist.
        let mut best: Option<(bool, usize, AnalUnit, UnitSlotIdx)> = None;
        for &u in inner
            .outdated
            .keys()
            .chain(inner.potentially_outdated.keys())
        {
            let anal = units.unit_of(u);
            let preferred = !anal.kind.is_cycle_breaker_deferred();
            let fanout: usize = inner
                .produced_dependees(u, units)
                .into_iter()
                .map(|d| inner.depender_fanout(d))
                .sum();
            let cand = (preferred, fanout, anal, u);
            let better = match best {
                None => true,
                Some((b_pref, b_fan, b_anal, _)) => {
                    (preferred, fanout) > (b_pref, b_fan)
                        || ((preferred, fanout) == (b_pref, b_fan) && anal < b_anal)
                }
            };
            if better {
                best = Some(cand);
            }
        }

        if let Some((_, _, _, chosen)) = best {
            inner.potentially_outdated.remove(&chosen);
            inner.outdated.insert(chosen, 0);
            vec![chosen]
        } else {
            Vec::new()
        }
    }

    pub fn dependers_of(&self, dependee: Dependee) -> Vec<UnitSlotIdx> {
        self.inner.read().dependers_of(dependee)
    }

    pub fn outdated_count(&self) -> usize {
        self.inner.read().outdated.len()
    }

    pub fn potentially_outdated_count(&self) -> usize {
        self.inner.read().potentially_outdated.len()
    }

    pub fn free_entry_count(&self) -> usize {
        self.inner.read().free_entries.len()
    }

    pub fn total_entry_capacity(&self) -> usize {
        self.inner.read().entries.len()
    }

    // ── CSR + High-Bit Single-Edge Inline Snapshot Export / Import ──────────

    /// Export the live pooled `DepGraph` into a compact CSR + high-bit single-edge inline snapshot.
    pub fn export_csr_snapshot(&self, unit_count: usize) -> CsrDepSnapshot {
        let inner = self.inner.read();
        let mut dependees: Vec<Dependee> = inner.dependee_heads.keys().copied().collect();
        dependees.sort();

        let mut offsets = Vec::with_capacity(dependees.len() + 1);
        let mut edges = Vec::new();
        let mut dependee_pods = Vec::with_capacity(dependees.len());

        for &dep in &dependees {
            dependee_pods.push(dep.to_pod());
            let mut deps = inner.dependers_of(dep);
            deps.sort();
            deps.dedup();
            if deps.len() == 1 && deps[0].0 < CSR_HIGH_BIT_INLINE {
                offsets.push(CSR_HIGH_BIT_INLINE | deps[0].0);
            } else {
                offsets.push(edges.len() as u32);
                for u in deps {
                    edges.push(u.0);
                }
            }
        }
        // Final sentinel offset (guaranteed non-inline because edges.len() < 2^31).
        offsets.push(edges.len() as u32);

        let status_words = self.status_bits.snapshot_words(unit_count);
        CsrDepSnapshot {
            dependees: dependee_pods,
            offsets,
            edges,
            status_words,
        }
    }

    /// Reconstruct live pooled `DepEntry` chains and 2-bit status bits from a CSR snapshot.
    pub fn import_csr_snapshot(&self, snap: &CsrDepSnapshot) {
        let mut by_depender: FxHashMap<UnitSlotIdx, Vec<Dependee>> = FxHashMap::default();
        for (i, &pod) in snap.dependees.iter().enumerate() {
            let Some(dep) = Dependee::from_pod(pod) else {
                continue;
            };
            snap.for_each_depender(i, |u| {
                by_depender.entry(u).or_default().push(dep);
            });
        }
        let mut inner = self.inner.write();
        for (depender, deps) in by_depender {
            inner.set_unit_deps(depender, deps);
        }
        drop(inner);
        self.status_bits.restore_words(&snap.status_words);
    }
}

impl Default for DepGraph {
    fn default() -> Self {
        Self::new(true)
    }
}

// ── CSR + High-Bit Single-Edge Inline Snapshot Structures ───────────────────

/// High-bit flag on CSR `offsets[i]`: when set, dependee `i` has EXACTLY ONE depender
/// stored inline in `offsets[i] & 0x7FFF_FFFF` (zero secondary `edges[]` lookup!).
pub const CSR_HIGH_BIT_INLINE: u32 = 0x8000_0000;

pub const CSR_INLINE_MASK: u32 = 0x7FFF_FFFF;

/// Fixed 20-byte Pod header for `.flimg` `DepGraphCsrSection` (`02-fcu-and-concurrency.md` §5.4).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct CsrDepSnapshotHeader {
    pub dependee_count: u32,
    pub edge_count: u32,
    pub status_word_count: u32,
    pub offsets_byte_offset: u32,
    pub edges_byte_offset: u32,
    pub status_bits_offset: u32,
}

/// Owned CSR + high-bit single-edge inline snapshot of a `DepGraph`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CsrDepSnapshot {
    pub dependees: Vec<[u32; 4]>,
    pub offsets: Vec<u32>,
    pub edges: Vec<u32>,
    pub status_words: Vec<u64>,
}

impl CsrDepSnapshot {
    /// Zero-allocation iteration over all dependers of dependee index `i`.
    #[inline]
    pub fn for_each_depender<F: FnMut(UnitSlotIdx)>(&self, i: usize, mut f: F) {
        csr_for_each_depender(&self.offsets, &self.edges, i, &mut f);
    }

    /// Count how many dependees used the high-bit single-edge inline optimization.
    pub fn inline_single_edge_count(&self) -> usize {
        self.dependees
            .iter()
            .enumerate()
            .filter(|&(i, _)| (self.offsets[i] & CSR_HIGH_BIT_INLINE) != 0)
            .count()
    }
}

/// Zero-copy borrowed CSR helper shared between `CsrDepSnapshot` and `MappedFlimg`.
#[inline]
pub fn csr_for_each_depender<F: FnMut(UnitSlotIdx)>(
    offsets: &[u32],
    edges: &[u32],
    i: usize,
    mut f: F,
) {
    if i + 1 >= offsets.len() {
        return;
    }
    let raw = offsets[i];
    if (raw & CSR_HIGH_BIT_INLINE) != 0 {
        f(UnitSlotIdx(raw & CSR_INLINE_MASK));
        return;
    }
    let start = raw as usize;
    let mut next_j = i + 1;
    while next_j < offsets.len() && (offsets[next_j] & CSR_HIGH_BIT_INLINE) != 0 {
        next_j += 1;
    }
    let end = if next_j < offsets.len() {
        offsets[next_j] as usize
    } else {
        edges.len()
    };
    if start <= end && end <= edges.len() {
        for &u in &edges[start..end] {
            f(UnitSlotIdx(u));
        }
    }
}

const _: () = {
    assert!(std::mem::size_of::<DepEntry>() == 16);
    assert!(std::mem::size_of::<CsrDepSnapshotHeader>() == 24);
};
