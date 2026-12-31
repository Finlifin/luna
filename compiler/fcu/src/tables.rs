//! Core `Fcu` concurrent & frozen tables:
//! - Fixed-seed `SwissTable` (16-byte control-byte group probing, zero-copy `mmap` compatible)
//! - `PackageTable` & `ModuleTree` (with 6-builtin-package impl exemption & named `ExportSlot`s)
//! - `HirStore` (per-file immutable `Arc<FileHir>` / `.flimg` backing — zero whole-world `hir::Package` merge!)
//! - `FrozenImplIndex` & `FrozenInherentIndex`
//! - `OpenInstanceTable` (64-way sharded content-addressed `OpenInstanceKey -> OpenInstanceId`)
//! - `BodyStore` (integrated with `BodyIrBudget` streaming drop!)
//! - `ComptimeMemoTable`, `GlobalRuntimeOrigins`, `RefinementPool`, `Protocols`,
//!   `BuildConfigTracker`, and `ColdMetaStore`.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use bitflags::bitflags;
use body_ir::{BodyIr, BodyIrBudget};
use parking_lot::{Mutex, RwLock};
use rustc_hash::{FxHashMap, FxHashSet};
use semantic_pool::{BuiltinAttrId, OpenInstanceKey, SemanticPool};
use smallvec::SmallVec;

use crate::decl_table::ChunkedOnceSlab;
use crate::flimg::MappedFlimg;
use crate::handles::{
    BodyIrHandle, BucketId, DeclId, ExtraSlice, FileId, GlobalRuntimeId, ModuleId, OpenInstanceId,
    PackageId, SourceSpan, SymId, TermId, TypeHeadKey,
};
use crate::hash::{hash_u64_pair, stable_hash64};

// ── Fixed-Seed Open-Addressed SwissTable (16-Byte Group Probing) ────────────

pub const SWISS_GROUP_WIDTH: usize = 16;

pub const SWISS_CTRL_EMPTY: u8 = 0x80;

pub const SWISS_CTRL_DELETED: u8 = 0xFE;

#[inline(always)]
pub const fn swiss_h1(hash: u64) -> usize {
    (hash >> 7) as usize
}

#[inline(always)]
pub const fn swiss_h2(hash: u64) -> u8 {
    (hash & 0x7F) as u8
}

/// Pure SWAR 16-byte group match for a target control byte (`h2` or `SWISS_CTRL_EMPTY`).
/// Works identically across all targets with zero unsafe SIMD assumptions and compiles to
/// optimal vector/SWAR instructions.
#[inline(always)]
pub fn swiss_match_group(ctrl: &[u8], group_offset: usize, byte: u8) -> u16 {
    let mut mask = 0u16;
    let slice = &ctrl[group_offset..group_offset + SWISS_GROUP_WIDTH];
    let mut i = 0usize;
    while i < SWISS_GROUP_WIDTH {
        if slice[i] == byte {
            mask |= 1u16 << i;
        }
        i += 1;
    }
    mask
}

/// Probe a read-only SwissTable control array (`ctrl.len() == cap + 16`, `cap` power of 2)
/// using a fixed-seed `hash`. Calls `matches(slot_idx)` for every H2 candidate; returns the
/// first matching `slot_idx`.
#[inline]
pub fn probe_swiss_ctrl<F>(ctrl: &[u8], capacity: usize, hash: u64, mut matches: F) -> Option<usize>
where
    F: FnMut(usize) -> bool,
{
    if capacity == 0 || !capacity.is_power_of_two() || ctrl.len() < capacity + SWISS_GROUP_WIDTH {
        return None;
    }
    let mask = capacity - 1;
    let tag = swiss_h2(hash);
    let mut pos = swiss_h1(hash) & mask;
    let mut step = 0usize;

    loop {
        let mut candidates = swiss_match_group(ctrl, pos, tag);
        while candidates != 0 {
            let bit = candidates.trailing_zeros() as usize;
            let slot = (pos + bit) & mask;
            if matches(slot) {
                return Some(slot);
            }
            candidates &= candidates - 1;
        }
        if swiss_match_group(ctrl, pos, SWISS_CTRL_EMPTY) != 0 {
            return None;
        }
        step += SWISS_GROUP_WIDTH;
        pos = (pos + step) & mask;
        if step >= capacity {
            return None;
        }
    }
}

/// Build control bytes (`cap + 16` with tail mirror) and parallel slot storage for a static
/// fixed-seed SwissTable (`load factor <= 75%`, power-of-two capacity `>= 16`).
pub fn build_static_swiss_table<T: Copy>(
    items: &[(u64, T)],
    empty_slot: T,
) -> (Vec<u8>, Vec<T>, usize) {
    if items.is_empty() {
        return (vec![SWISS_CTRL_EMPTY; SWISS_GROUP_WIDTH], Vec::new(), 0);
    }
    let min_cap = ((items.len() * 4) / 3 + 1).max(SWISS_GROUP_WIDTH);
    let cap = min_cap.next_power_of_two();
    let mask = cap - 1;

    let mut ctrl = vec![SWISS_CTRL_EMPTY; cap + SWISS_GROUP_WIDTH];
    let mut slots = vec![empty_slot; cap];

    for &(hash, val) in items {
        let tag = swiss_h2(hash);
        let mut pos = swiss_h1(hash) & mask;
        let mut step = 0usize;
        loop {
            let empty_mask = swiss_match_group(&ctrl, pos, SWISS_CTRL_EMPTY);
            if empty_mask != 0 {
                let bit = empty_mask.trailing_zeros() as usize;
                let slot = (pos + bit) & mask;
                ctrl[slot] = tag;
                if slot < SWISS_GROUP_WIDTH {
                    ctrl[cap + slot] = tag;
                }
                slots[slot] = val;
                break;
            }
            step += SWISS_GROUP_WIDTH;
            pos = (pos + step) & mask;
        }
    }

    (ctrl, slots, cap)
}

/// In-memory frozen SwissTable with fixed-seed hashing for O(1) lock-free reads.
pub struct FrozenSwissTable<K: Copy + Eq, V: Copy> {
    ctrl: Box<[u8]>,
    entries: Box<[(K, V)]>,
    capacity: usize,
}

impl<K: Copy + Eq, V: Copy> FrozenSwissTable<K, V> {
    pub fn empty() -> Self {
        Self {
            ctrl: vec![SWISS_CTRL_EMPTY; SWISS_GROUP_WIDTH].into_boxed_slice(),
            entries: Box::new([]),
            capacity: 0,
        }
    }

    pub fn build(items: &[(u64, K, V)], empty_entry: (K, V)) -> Self {
        let keyed: Vec<(u64, (K, V))> = items.iter().map(|&(h, k, v)| (h, (k, v))).collect();
        let (ctrl, entries, capacity) = build_static_swiss_table(&keyed, empty_entry);
        Self {
            ctrl: ctrl.into_boxed_slice(),
            entries: entries.into_boxed_slice(),
            capacity,
        }
    }

    #[inline]
    pub fn get(&self, hash: u64, key: K) -> Option<V> {
        let idx = probe_swiss_ctrl(&self.ctrl, self.capacity, hash, |slot| {
            self.entries[slot].0 == key
        })?;
        Some(self.entries[idx].1)
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.capacity
    }
}

// ── PackageTable ────────────────────────────────────────────────────────────

bitflags! {
    #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
    pub struct PackageFlags: u32 {
        /// True for the 6 builtin packages (`builtin`, `meta`, `build`, `attrs`, `std`, `verification`),
        /// granting builtin-type `impl` exemption without extending it to user packages.
        const BUILTIN_IMPL_EXEMPT = 1 << 0;
        /// Upstream immutable package (backed by `.flimg` mmap when cached).
        const IS_UPSTREAM         = 1 << 1;
        /// Primary package being compiled/checked.
        const IS_PRIMARY          = 1 << 2;
        /// Prelude is auto-imported into dependents (true for all builtins except `std`).
        const AUTO_PRELUDE        = 1 << 3;
    }
}

pub struct PackageEntry {
    pub id: PackageId,
    pub name: SymId,
    pub semantic_id: u64,
    pub flags: PackageFlags,
    pub merkle_key: [u8; 32],
    pub root_module: ModuleId,
    pub tests: Box<[DeclId]>,
    pub mounted_flimg: Option<Arc<MappedFlimg>>,
}

/// Dense package catalog indexed by topological `PackageId(u16)`.
pub struct PackageTable {
    entries: RwLock<Vec<PackageEntry>>,
}

impl PackageTable {
    pub fn new() -> Self {
        Self {
            entries: RwLock::new(Vec::new()),
        }
    }

    pub fn push_package(&self, mut entry: PackageEntry) -> PackageId {
        let mut entries = self.entries.write();
        let id = PackageId(entries.len() as u16);
        entry.id = id;
        entries.push(entry);
        id
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.read().len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.read().is_empty()
    }

    pub fn is_builtin_impl_exempt(&self, pkg: PackageId) -> bool {
        self.entries
            .read()
            .get(pkg.0 as usize)
            .map(|p| p.flags.contains(PackageFlags::BUILTIN_IMPL_EXEMPT))
            .unwrap_or(false)
    }

    pub fn root_module(&self, pkg: PackageId) -> Option<ModuleId> {
        self.entries
            .read()
            .get(pkg.0 as usize)
            .map(|p| p.root_module)
    }

    pub fn package_semantic_id(&self, pkg: PackageId) -> Option<u64> {
        self.entries
            .read()
            .get(pkg.0 as usize)
            .map(|p| p.semantic_id)
    }

    pub fn pkg_tests(&self, pkg: PackageId) -> Vec<DeclId> {
        self.entries
            .read()
            .get(pkg.0 as usize)
            .map(|p| p.tests.to_vec())
            .unwrap_or_default()
    }

    pub fn mounted_flimg(&self, pkg: PackageId) -> Option<Arc<MappedFlimg>> {
        self.entries
            .read()
            .get(pkg.0 as usize)
            .and_then(|p| p.mounted_flimg.clone())
    }

    pub fn attach_flimg(&self, pkg: PackageId, flimg: Arc<MappedFlimg>) {
        if let Some(entry) = self.entries.write().get_mut(pkg.0 as usize) {
            entry.mounted_flimg = Some(flimg);
        }
    }

    pub fn find_by_name(&self, name: SymId) -> Option<(PackageId, ModuleId)> {
        self.entries
            .read()
            .iter()
            .find(|p| p.name == name)
            .map(|p| (p.id, p.root_module))
    }

    pub fn package_name(&self, pkg: PackageId) -> Option<SymId> {
        self.entries.read().get(pkg.0 as usize).map(|p| p.name)
    }
}

impl Default for PackageTable {
    fn default() -> Self {
        Self::new()
    }
}

// ── ModuleTree ──────────────────────────────────────────────────────────────

pub struct ModuleEntry {
    pub id: ModuleId,
    pub pkg: PackageId,
    pub parent: Option<ModuleId>,
    pub is_pkg_root: bool,
    pub name: SymId,
    /// Point-to-point export slots (`ExportSlot(Module, Name)`), including named `impl:name` / `derive:name`.
    pub exports: RwLock<FxHashMap<SymId, DeclId>>,
    /// Isolated set of exported traits for dot-method resolution.
    pub exported_traits: RwLock<SmallVec<[DeclId; 8]>>,
}

struct FrozenModuleEntry {
    parent: Option<ModuleId>,
    is_pkg_root: bool,
    exported_traits: Box<[DeclId]>,
}

struct FrozenModuleTree {
    entries: Box<[FrozenModuleEntry]>,
    all_exported_traits: Box<[DeclId]>,
}

pub struct ModuleTree {
    modules: RwLock<Vec<Arc<ModuleEntry>>>,
    /// Optional immutable snapshot populated via [`Self::freeze`] after ingestion completes,
    /// allowing lock-free, allocation-free lookups during parallel elaboration.
    frozen: std::sync::OnceLock<FrozenModuleTree>,
    exported_trait_count: AtomicU64,
}

impl ModuleTree {
    pub fn new() -> Self {
        Self {
            modules: RwLock::new(Vec::new()),
            frozen: std::sync::OnceLock::new(),
            exported_trait_count: AtomicU64::new(0),
        }
    }

    #[inline(always)]
    pub fn exported_trait_count(&self) -> u64 {
        self.exported_trait_count.load(Ordering::Acquire)
    }

    /// Freeze module hierarchy & exported traits into a lock-free read-only snapshot.
    /// Safe to call once after all packages/modules have been ingested or mounted.
    pub fn freeze(&self) {
        let _ = self.frozen.get_or_init(|| {
            let mods = self.modules.read();
            let mut entries = Vec::with_capacity(mods.len());
            let mut all_traits: Vec<DeclId> = Vec::new();
            let mut seen: rustc_hash::FxHashSet<DeclId> = rustc_hash::FxHashSet::default();
            for m in mods.iter() {
                let traits = m.exported_traits.read();
                for &t in traits.iter() {
                    if seen.insert(t) {
                        all_traits.push(t);
                    }
                }
                entries.push(FrozenModuleEntry {
                    parent: m.parent,
                    is_pkg_root: m.is_pkg_root,
                    exported_traits: traits.as_slice().into(),
                });
            }
            FrozenModuleTree {
                entries: entries.into_boxed_slice(),
                all_exported_traits: all_traits.into_boxed_slice(),
            }
        });
    }

    pub fn add_module(
        &self,
        pkg: PackageId,
        parent: Option<ModuleId>,
        is_pkg_root: bool,
        name: SymId,
    ) -> ModuleId {
        let mut mods = self.modules.write();
        let id = ModuleId(mods.len() as u32);
        mods.push(Arc::new(ModuleEntry {
            id,
            pkg,
            parent,
            is_pkg_root,
            name,
            exports: RwLock::new(FxHashMap::default()),
            exported_traits: RwLock::new(SmallVec::new()),
        }));
        id
    }

    pub fn insert_export(&self, module: ModuleId, name: SymId, decl: DeclId) {
        if let Some(m) = self.modules.read().get(module.0 as usize) {
            m.exports.write().insert(name, decl);
        }
    }

    pub fn lookup_export(&self, module: ModuleId, name: SymId) -> Option<DeclId> {
        let m = self.modules.read().get(module.0 as usize)?.clone();
        let found = m.exports.read().get(&name).copied();
        found
    }

    pub fn add_exported_trait(&self, module: ModuleId, trait_decl: DeclId) {
        if let Some(m) = self.modules.read().get(module.0 as usize) {
            let mut traits = m.exported_traits.write();
            if !traits.contains(&trait_decl) {
                traits.push(trait_decl);
                self.exported_trait_count.fetch_add(1, Ordering::Release);
            }
        }
    }

    pub fn exported_traits(&self, module: ModuleId) -> Vec<DeclId> {
        if let Some(frozen) = self.frozen.get() {
            return frozen
                .entries
                .get(module.0 as usize)
                .map(|m| m.exported_traits.to_vec())
                .unwrap_or_default();
        }
        self.modules
            .read()
            .get(module.0 as usize)
            .map(|m| m.exported_traits.read().to_vec())
            .unwrap_or_default()
    }

    /// Zero-allocation, lock-free (when frozen) iteration over a module's exported traits.
    #[inline]
    pub fn for_each_exported_trait(&self, module: ModuleId, mut f: impl FnMut(DeclId)) {
        if let Some(frozen) = self.frozen.get() {
            if let Some(m) = frozen.entries.get(module.0 as usize) {
                for &t in m.exported_traits.iter() {
                    f(t);
                }
            }
            return;
        }
        if let Some(m) = self.modules.read().get(module.0 as usize) {
            for &t in m.exported_traits.read().iter() {
                f(t);
            }
        }
    }

    /// Zero-allocation, lock-free (when frozen) iteration over all unique exported traits
    /// across every registered module.
    #[inline]
    pub fn for_each_all_exported_trait(&self, mut f: impl FnMut(DeclId)) {
        if let Some(frozen) = self.frozen.get() {
            for &t in frozen.all_exported_traits.iter() {
                f(t);
            }
            return;
        }
        let mods = self.modules.read();
        for m in mods.iter() {
            for &t in m.exported_traits.read().iter() {
                f(t);
            }
        }
    }

    #[inline]
    pub fn is_pkg_root(&self, module: ModuleId) -> bool {
        if let Some(frozen) = self.frozen.get() {
            return frozen
                .entries
                .get(module.0 as usize)
                .map(|m| m.is_pkg_root)
                .unwrap_or(false);
        }
        self.modules
            .read()
            .get(module.0 as usize)
            .map(|m| m.is_pkg_root)
            .unwrap_or(false)
    }

    #[inline]
    pub fn parent(&self, module: ModuleId) -> Option<ModuleId> {
        if let Some(frozen) = self.frozen.get() {
            return frozen.entries.get(module.0 as usize).and_then(|m| m.parent);
        }
        self.modules
            .read()
            .get(module.0 as usize)
            .and_then(|m| m.parent)
    }

    pub fn find_child(&self, parent: ModuleId, name: SymId) -> Option<ModuleId> {
        self.modules
            .read()
            .iter()
            .find(|m| m.parent == Some(parent) && m.name == name)
            .map(|m| m.id)
    }

    pub fn package_modules(&self, pkg: PackageId) -> Vec<(ModuleId, Option<ModuleId>, SymId)> {
        self.modules
            .read()
            .iter()
            .filter(|m| m.pkg == pkg)
            .map(|m| (m.id, m.parent, m.name))
            .collect()
    }

    /// Source names from the package root down, preserving segment boundaries.
    pub fn segments(&self, module: ModuleId) -> Vec<SymId> {
        let mods = self.modules.read();
        let mut out = Vec::new();
        let mut current = Some(module);
        while let Some(m) = current.and_then(|id| mods.get(id.0 as usize)) {
            if m.is_pkg_root {
                break;
            }
            out.push(m.name);
            current = m.parent;
        }
        out.reverse();
        out
    }

    pub fn module_path(&self, module: ModuleId, pool: &SemanticPool) -> String {
        let mods = self.modules.read();
        let mut segments: Vec<String> = Vec::new();
        let mut cur = Some(module);
        let mut guard = 0usize;
        while let Some(mid) = cur {
            if guard > 64 {
                break;
            }
            guard += 1;
            let Some(entry) = mods.get(mid.0 as usize) else {
                break;
            };
            let seg = pool.sym_str(entry.name);
            if !seg.is_empty() {
                segments.push(seg.to_string());
            }
            cur = entry.parent;
        }
        segments.reverse();
        segments.join(".")
    }
}

impl Default for ModuleTree {
    fn default() -> Self {
        Self::new()
    }
}

// ── HirStore (Per-File Immutable `Arc<FileHir>` / `.flimg` — Zero Whole-World Merge) ─

/// Compact item header stored inside a per-file immutable `FileHir`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FileHirItem {
    pub decl_id: DeclId,
    pub header_hash: [u8; 16],
    pub body_hash: [u8; 16],
    pub span: SourceSpan,
    pub body_weight: u32,
}

/// Backing representation for a single source file's HIR.
pub enum FileHirBacking {
    /// Source-lowered per-file HIR payload (immutable once constructed, strictly `Send + Sync`).
    InMemory {
        items: Box<[FileHirItem]>,
        /// Raw serialized/arena bytes for on-demand item & body access.
        raw_payload: Box<[u8]>,
    },
    /// Closed upstream package backed directly by a zero-copy `.flimg` `mmap` (zero HIR RAM!).
    MappedFlimg {
        flimg: Arc<MappedFlimg>,
        local_decl_start: u32,
        local_decl_count: u32,
    },
}

/// Self-contained, immutable, `Send + Sync` per-file HIR unit (`02-fcu-and-concurrency.md` §2.2.1).
pub struct FileHir {
    pub file_id: FileId,
    pub pkg: PackageId,
    pub module: ModuleId,
    pub path: SymId,
    pub backing: FileHirBacking,
}

impl FileHir {
    pub fn item_count(&self) -> usize {
        match &self.backing {
            FileHirBacking::InMemory { items, .. } => items.len(),
            FileHirBacking::MappedFlimg {
                local_decl_count, ..
            } => *local_decl_count as usize,
        }
    }

    pub fn item(&self, local_idx: u32) -> Option<FileHirItem> {
        match &self.backing {
            FileHirBacking::InMemory { items, .. } => items.get(local_idx as usize).copied(),
            FileHirBacking::MappedFlimg { .. } => None,
        }
    }
}

/// Append-only chunk for comptime-synthesized HIR items (`derive`, `BuildStruct`, etc.).
pub struct GeneratedHirChunk {
    pub origin_unit: crate::unit::AnalUnit,
    pub decl_id: DeclId,
    pub payload: Box<[u8]>,
}

/// Per-file / per-package immutable HIR store eliminating whole-world `hir::Package` merge.
pub struct HirStore {
    files: RwLock<Vec<Arc<FileHir>>>,
    generated_chunks: ChunkedOnceSlab<GeneratedHirChunk>,
    next_generated: AtomicU32,
    /// Lightweight syntactic impl head pre-index `(TraitDeclId, TypeHeadKey) -> candidate impl DeclIds`
    /// populated during Stage 5 HIR lowering so `ensure_impl_bucket` only elaborates matching impls.
    syntactic_impl_heads: RwLock<FxHashMap<(DeclId, TypeHeadKey), SmallVec<[DeclId; 4]>>>,
    syntactic_blanket_impls: RwLock<FxHashMap<DeclId, SmallVec<[DeclId; 4]>>>,
}

impl HirStore {
    pub fn new() -> Self {
        Self {
            files: RwLock::new(Vec::new()),
            generated_chunks: ChunkedOnceSlab::new(),
            next_generated: AtomicU32::new(0),
            syntactic_impl_heads: RwLock::new(FxHashMap::default()),
            syntactic_blanket_impls: RwLock::new(FxHashMap::default()),
        }
    }

    pub fn add_file(&self, file: Arc<FileHir>) -> FileId {
        let mut files = self.files.write();
        let id = FileId(files.len() as u32);
        files.push(file);
        id
    }

    pub fn file(&self, file: FileId) -> Option<Arc<FileHir>> {
        self.files.read().get(file.0 as usize).cloned()
    }

    pub fn file_count(&self) -> usize {
        self.files.read().len()
    }

    pub fn push_generated(&self, chunk: GeneratedHirChunk) -> u32 {
        let idx = self.next_generated.fetch_add(1, Ordering::AcqRel);
        self.generated_chunks.publish(idx, chunk);
        idx
    }

    pub fn generated(&self, idx: u32) -> Option<&GeneratedHirChunk> {
        self.generated_chunks.get(idx)
    }

    pub fn register_syntactic_impl_head(
        &self,
        trait_id: DeclId,
        head: TypeHeadKey,
        impl_decl: DeclId,
    ) {
        let mut map = self.syntactic_impl_heads.write();
        let list = map.entry((trait_id, head)).or_default();
        if !list.contains(&impl_decl) {
            list.push(impl_decl);
        }
    }

    /// Enumerate only declared heads when the subject family is known but
    /// its parameters are still being inferred.
    pub fn syntactic_impl_heads_of_kind(
        &self,
        trait_id: DeclId,
        kind: crate::TypeHeadKind,
    ) -> Vec<TypeHeadKey> {
        let mut heads: Vec<_> = self
            .syntactic_impl_heads
            .read()
            .keys()
            .filter_map(|&(id, head)| (id == trait_id && head.kind == kind).then_some(head))
            .collect();
        heads.sort_unstable();
        heads
    }

    pub fn syntactic_impl_candidates(&self, trait_id: DeclId, head: TypeHeadKey) -> Vec<DeclId> {
        self.syntactic_impl_heads
            .read()
            .get(&(trait_id, head))
            .map(|v| v.to_vec())
            .unwrap_or_default()
    }

    pub fn register_syntactic_blanket_impl(&self, trait_id: DeclId, impl_decl: DeclId) {
        let mut map = self.syntactic_blanket_impls.write();
        let list = map.entry(trait_id).or_default();
        if !list.contains(&impl_decl) {
            list.push(impl_decl);
        }
    }

    pub fn syntactic_blanket_candidates(&self, trait_id: DeclId) -> Vec<DeclId> {
        self.syntactic_blanket_impls
            .read()
            .get(&trait_id)
            .map(|v| v.to_vec())
            .unwrap_or_default()
    }
}

impl Default for HirStore {
    fn default() -> Self {
        Self::new()
    }
}

// ── FrozenImplIndex & FrozenInherentIndex ───────────────────────────────────

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ImplBucketKey {
    pub trait_id: DeclId,
    pub head: TypeHeadKey,
}

impl ImplBucketKey {
    #[inline]
    pub fn stable_hash(self) -> u64 {
        hash_u64_pair(self.trait_id.0 as u64, self.head.pack_u64())
    }
}

// A single worker can serve several FCUs. Never key local hits by address:
// the index can move, and later sessions can reuse the same allocation.
static NEXT_IMPL_DOMAIN: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy)]
struct ShortList {
    values: [DeclId; 4],
    len: u8,
}

type IndexSlot<K, V> = std::cell::Cell<Option<(u64, K, V)>>;

thread_local! {
    // Bucket IDs never change. Candidate lists, including empty lists,
    // additionally depend on the publication generation.
    static BUCKET_IDS: [IndexSlot<ImplBucketKey, BucketId>; 512] =
        const { [const { std::cell::Cell::new(None) }; 512] };
    static CANDIDATES: [IndexSlot<(u64, ImplBucketKey), ShortList>; 512] =
        const { [const { std::cell::Cell::new(None) }; 512] };
    static BLANKETS: [IndexSlot<(u64, DeclId), ShortList>; 64] =
        const { [const { std::cell::Cell::new(None) }; 64] };
}

impl ShortList {
    fn as_slice(&self) -> &[DeclId] {
        &self.values[..self.len as usize]
    }

    fn save<K: Copy>(slot: &IndexSlot<K, Self>, domain: u64, key: K, entries: &[DeclId]) {
        let mut values = [DeclId(0); 4];
        if entries.len() <= values.len() {
            values[..entries.len()].copy_from_slice(entries);
            slot.set(Some((
                domain,
                key,
                Self {
                    values,
                    len: entries.len() as u8,
                },
            )));
        }
    }
}

/// Demand-populated & freeze-capable head-indexed trait impl catalog (`02-fcu-and-concurrency.md` §2.2.3).
///
/// Named `impl:name` / `derive:name` NEVER enter `FrozenImplIndex`; they live in `ModuleTree::exports`.
pub struct FrozenImplIndex {
    domain: u64,
    bucket_ids: RwLock<FxHashMap<ImplBucketKey, BucketId>>,
    bucket_keys: RwLock<Vec<ImplBucketKey>>,
    /// Demand-published buckets (used during incremental/on-demand elaboration).
    dynamic_buckets: RwLock<FxHashMap<ImplBucketKey, Box<[DeclId]>>>,
    /// Optional frozen fixed-seed SwissTable mapping `ImplBucketKey -> (start, len)` paired with
    /// its backing `DeclId` array under a single read lock.
    frozen: RwLock<(FrozenSwissTable<ImplBucketKey, (u32, u32)>, Box<[DeclId]>)>,
    /// True whenever `publish_bucket` has inserted/updated a bucket since the last `freeze()`.
    has_post_freeze_dynamic: AtomicBool,
    /// Per-trait blanket impl lists (positive impls only).
    blankets: RwLock<FxHashMap<DeclId, Box<[DeclId]>>>,
    /// Explicit negative trait impls (`impl not C for T`, DR-0013 A1), kept strictly
    /// disjoint from positive `lookup_bucket`/`lookup_blankets` so no positive solver
    /// or oracle (`fcu_tyres`, `fcu_ptc`, `fcu_verify`, `fcu_iir`) can ever observe a
    /// negative impl as a positive witness.
    negative_buckets: RwLock<FxHashMap<ImplBucketKey, Box<[DeclId]>>>,
    /// Per-trait negative blanket impl lists (`impl not C for T where T`).
    negative_blankets: RwLock<FxHashMap<DeclId, Box<[DeclId]>>>,
    publish_count: AtomicU64,
}

impl FrozenImplIndex {
    pub fn new() -> Self {
        Self {
            domain: NEXT_IMPL_DOMAIN.fetch_add(1, Ordering::Relaxed),
            bucket_ids: RwLock::new(FxHashMap::default()),
            bucket_keys: RwLock::new(Vec::new()),
            dynamic_buckets: RwLock::new(FxHashMap::default()),
            frozen: RwLock::new((FrozenSwissTable::empty(), Box::new([]))),
            has_post_freeze_dynamic: AtomicBool::new(false),
            blankets: RwLock::new(FxHashMap::default()),
            negative_buckets: RwLock::new(FxHashMap::default()),
            negative_blankets: RwLock::new(FxHashMap::default()),
            publish_count: AtomicU64::new(0),
        }
    }

    #[inline(always)]
    pub fn publish_count(&self) -> u64 {
        self.publish_count.load(Ordering::Acquire)
    }

    pub fn get_or_alloc_bucket_id(&self, trait_id: DeclId, head: TypeHeadKey) -> BucketId {
        let key = ImplBucketKey { trait_id, head };
        BUCKET_IDS.with(|slots| {
            let slot = &slots[key.stable_hash() as usize % slots.len()];
            if let Some((domain, saved, id)) = slot.get()
                && domain == self.domain
                && saved == key
            {
                return id;
            }
            let id = self.allocate_bucket_id(key);
            slot.set(Some((self.domain, key, id)));
            id
        })
    }

    fn allocate_bucket_id(&self, key: ImplBucketKey) -> BucketId {
        {
            let map = self.bucket_ids.read();
            if let Some(&id) = map.get(&key) {
                return id;
            }
        }
        let mut map = self.bucket_ids.write();
        if let Some(&id) = map.get(&key) {
            return id;
        }
        let mut keys = self.bucket_keys.write();
        let id = BucketId(keys.len() as u32);
        keys.push(key);
        map.insert(key, id);
        id
    }

    pub fn bucket_key(&self, id: BucketId) -> Option<ImplBucketKey> {
        self.bucket_keys.read().get(id.0 as usize).copied()
    }

    pub fn publish_bucket(&self, trait_id: DeclId, head: TypeHeadKey, impls: Vec<DeclId>) {
        let key = ImplBucketKey { trait_id, head };
        self.publish_list(&self.dynamic_buckets, key, impls, true);
    }

    pub fn publish_blankets(&self, trait_id: DeclId, impls: Vec<DeclId>) {
        self.publish_list(&self.blankets, trait_id, impls, false);
    }

    pub fn publish_negative_bucket(&self, trait_id: DeclId, head: TypeHeadKey, impls: Vec<DeclId>) {
        let key = ImplBucketKey { trait_id, head };
        self.publish_list(&self.negative_buckets, key, impls, false);
    }

    pub fn publish_negative_blankets(&self, trait_id: DeclId, impls: Vec<DeclId>) {
        self.publish_list(&self.negative_blankets, trait_id, impls, false);
    }

    // Driving a previously unseen empty bucket is common. Missing and empty
    // have identical lookup results. Only changes to the ordered candidate
    // list invalidate the generation shared by structural queries.
    fn publish_list<K: std::hash::Hash + Eq>(
        &self,
        table: &RwLock<FxHashMap<K, Box<[DeclId]>>>,
        key: K,
        impls: Vec<DeclId>,
        affects_frozen: bool,
    ) {
        let mut entries = table.write();
        if entries.get(&key).map(Box::as_ref).unwrap_or_default() == impls.as_slice() {
            return;
        }
        if impls.is_empty() {
            entries.remove(&key);
        } else {
            entries.insert(key, impls.into_boxed_slice());
        }
        if affects_frozen {
            self.has_post_freeze_dynamic.store(true, Ordering::Release);
        }
        self.publish_count.fetch_add(1, Ordering::Release);
    }

    /// Freeze all currently published buckets into a fixed-seed SwissTable for zero-lock fast lookup.
    pub fn freeze(&self) {
        let dyn_map = self.dynamic_buckets.read();
        let mut flat_decls = Vec::new();
        let mut entries = Vec::with_capacity(dyn_map.len());
        for (&key, slice) in dyn_map.iter() {
            let start = flat_decls.len() as u32;
            flat_decls.extend_from_slice(slice);
            entries.push((key.stable_hash(), key, (start, slice.len() as u32)));
        }
        let empty = (
            ImplBucketKey {
                trait_id: DeclId(u32::MAX),
                head: TypeHeadKey::new(crate::handles::TypeHeadKind::Any, u32::MAX),
            },
            (0, 0),
        );
        let mut frozen = self.frozen.write();
        *frozen = (
            FrozenSwissTable::build(&entries, empty),
            flat_decls.into_boxed_slice(),
        );
        self.has_post_freeze_dynamic.store(false, Ordering::Release);
    }

    fn with_bucket<R>(
        &self,
        trait_id: DeclId,
        head: TypeHeadKey,
        read: impl FnOnce(&[DeclId]) -> R,
    ) -> R {
        let key = ImplBucketKey { trait_id, head };
        CANDIDATES.with(|slots| {
            let slot = &slots[key.stable_hash() as usize % slots.len()];
            let tag = (self.publish_count(), key);
            if let Some((domain, saved, list)) = slot.get()
                && domain == self.domain
                && saved == tag
            {
                return read(list.as_slice());
            }
            self.read_bucket(key, |entries| {
                ShortList::save(slot, self.domain, tag, entries);
                read(entries)
            })
        })
    }

    fn read_bucket<R>(&self, key: ImplBucketKey, read: impl FnOnce(&[DeclId]) -> R) -> R {
        if !self.has_post_freeze_dynamic.load(Ordering::Acquire) {
            let frozen = self.frozen.read();
            if frozen.0.capacity() > 0 {
                let entries = frozen
                    .0
                    .get(key.stable_hash(), key)
                    .and_then(|(start, len)| {
                        let start = start as usize;
                        frozen.1.get(start..start.checked_add(len as usize)?)
                    });
                return read(entries.unwrap_or_default());
            }
        }
        let buckets = self.dynamic_buckets.read();
        read(buckets.get(&key).map(|s| &s[..]).unwrap_or_default())
    }

    pub fn has_bucket_entries(&self, trait_id: DeclId, head: TypeHeadKey) -> bool {
        self.with_bucket(trait_id, head, |entries| !entries.is_empty())
    }

    pub fn lookup_bucket(&self, trait_id: DeclId, head: TypeHeadKey) -> Vec<DeclId> {
        self.with_bucket(trait_id, head, <[DeclId]>::to_vec)
    }

    /// Stack-allocated variant of [`Self::lookup_bucket`] avoiding heap allocation for small buckets.
    pub fn lookup_bucket_small(
        &self,
        trait_id: DeclId,
        head: TypeHeadKey,
    ) -> SmallVec<[DeclId; 4]> {
        self.with_bucket(trait_id, head, SmallVec::from_slice)
    }

    pub fn lookup_blankets(&self, trait_id: DeclId) -> Vec<DeclId> {
        self.blankets
            .read()
            .get(&trait_id)
            .map(|s| s.to_vec())
            .unwrap_or_default()
    }

    /// Stack-allocated variant of [`Self::lookup_blankets`] avoiding heap allocation for small lists.
    pub fn lookup_blankets_small(&self, trait_id: DeclId) -> SmallVec<[DeclId; 4]> {
        BLANKETS.with(|slots| {
            let slot = &slots[trait_id.0 as usize % slots.len()];
            let tag = (self.publish_count(), trait_id);
            if let Some((domain, saved, list)) = slot.get()
                && domain == self.domain
                && saved == tag
            {
                return SmallVec::from_slice(list.as_slice());
            }
            let guard = self.blankets.read();
            let entries = guard.get(&trait_id).map(Box::as_ref).unwrap_or_default();
            ShortList::save(slot, self.domain, tag, entries);
            SmallVec::from_slice(entries)
        })
    }

    pub fn lookup_negative_bucket(&self, trait_id: DeclId, head: TypeHeadKey) -> Vec<DeclId> {
        let key = ImplBucketKey { trait_id, head };
        self.negative_buckets
            .read()
            .get(&key)
            .map(|s| s.to_vec())
            .unwrap_or_default()
    }

    pub fn lookup_negative_blankets(&self, trait_id: DeclId) -> Vec<DeclId> {
        self.negative_blankets
            .read()
            .get(&trait_id)
            .map(|s| s.to_vec())
            .unwrap_or_default()
    }
}

impl Default for FrozenImplIndex {
    fn default() -> Self {
        Self::new()
    }
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct InherentBucketKey {
    pub head: TypeHeadKey,
    pub name: SymId,
}

impl InherentBucketKey {
    #[inline]
    pub fn stable_hash(self) -> u64 {
        hash_u64_pair(self.head.pack_u64(), self.name.0 as u64)
    }
}

/// Head-indexed inherent method/const index keyed by `(TypeHeadKey, SymId)`.
pub struct FrozenInherentIndex {
    /// Syntactic alias subjects whose semantic head is computed during elaboration.
    /// Keep the declaration identity, never the name of a type-producing function.
    alias_members: RwLock<FxHashMap<DeclId, Vec<(SymId, DeclId)>>>,
    dynamic: RwLock<FxHashMap<InherentBucketKey, SmallVec<[DeclId; 2]>>>,
    post_freeze: RwLock<FxHashMap<InherentBucketKey, SmallVec<[DeclId; 2]>>>,
    frozen_table: RwLock<FrozenSwissTable<InherentBucketKey, (u32, u32)>>,
    frozen_decls: RwLock<Box<[DeclId]>>,
    is_frozen: std::sync::atomic::AtomicBool,
}

impl FrozenInherentIndex {
    pub fn new() -> Self {
        Self {
            alias_members: RwLock::new(FxHashMap::default()),
            dynamic: RwLock::new(FxHashMap::default()),
            post_freeze: RwLock::new(FxHashMap::default()),
            frozen_table: RwLock::new(FrozenSwissTable::empty()),
            frozen_decls: RwLock::new(Box::new([])),
            is_frozen: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub fn register_alias_member(&self, alias: DeclId, name: SymId, member: DeclId) {
        self.alias_members
            .write()
            .entry(alias)
            .or_default()
            .push((name, member));
    }

    /// Publish under the actual result of a transparent alias, without changing
    /// the canonical identity of a normal-form head or a generated nominal.
    pub fn bind_alias(&self, alias: DeclId, head: TypeHeadKey) {
        if head.kind == crate::TypeHeadKind::Any {
            return;
        }
        if let Some(members) = self.alias_members.read().get(&alias) {
            for &(name, member) in members {
                self.insert(head, name, member);
            }
        }
    }

    pub fn insert(&self, head: TypeHeadKey, name: SymId, decl: DeclId) {
        let key = InherentBucketKey { head, name };
        {
            let mut map = self.dynamic.write();
            let list = map.entry(key).or_default();
            if !list.contains(&decl) {
                list.push(decl);
            }
        }
        if self.is_frozen.load(Ordering::Acquire) {
            let mut pf = self.post_freeze.write();
            let list = pf.entry(key).or_default();
            if !list.contains(&decl) {
                list.push(decl);
            }
        }
    }

    pub fn freeze(&self) {
        let dyn_map = self.dynamic.read();
        let mut flat = Vec::new();
        let mut entries = Vec::with_capacity(dyn_map.len());
        for (&key, list) in dyn_map.iter() {
            let start = flat.len() as u32;
            flat.extend_from_slice(list);
            entries.push((key.stable_hash(), key, (start, list.len() as u32)));
        }
        let empty = (
            InherentBucketKey {
                head: TypeHeadKey::new(crate::handles::TypeHeadKind::Any, u32::MAX),
                name: SymId(u32::MAX),
            },
            (0, 0),
        );
        *self.frozen_decls.write() = flat.into_boxed_slice();
        *self.frozen_table.write() = FrozenSwissTable::build(&entries, empty);
        self.is_frozen.store(true, Ordering::Release);
    }

    pub fn lookup(&self, head: TypeHeadKey, name: SymId) -> Vec<DeclId> {
        let key = InherentBucketKey { head, name };
        let mut out = Vec::new();
        let table = self.frozen_table.read();
        if table.capacity() > 0 {
            if let Some((start, len)) = table.get(key.stable_hash(), key) {
                let decls = self.frozen_decls.read();
                let s = start as usize;
                let e = s + len as usize;
                if e <= decls.len() {
                    out.extend_from_slice(&decls[s..e]);
                }
            }
            drop(table);
            if let Some(extra) = self.post_freeze.read().get(&key) {
                for &d in extra {
                    if !out.contains(&d) {
                        out.push(d);
                    }
                }
            }
            return out;
        }
        drop(table);
        self.dynamic
            .read()
            .get(&key)
            .map(|v| v.to_vec())
            .unwrap_or_default()
    }
}

impl Default for FrozenInherentIndex {
    fn default() -> Self {
        Self::new()
    }
}

// ── OpenInstanceTable (64-Way Sharded Content-Addressed Open Specializations) ─

const OPEN_SHARDS: usize = 64;

// A digest selects candidates, never identity. Keep the common single
// candidate inline and store the full key just once in the publication slab.
type OpenInstanceIndex = FxHashMap<u64, SmallVec<[OpenInstanceId; 1]>>;

/// Content-addressed canonical open-function specialization table (`01` §5.2 & `02` §2.2.4).
///
/// Maps Hole-canonical `OpenInstanceKey` -> `OpenInstanceId(u32)` across 64 sharded buckets
/// with zero global sequential `GeneratedFunctions::next` merge/remap overhead!
/// Structural comparison uses `SemanticPool` slice contents so distinct worker lanes'
/// `ExtraSlice`s for identical argument lists deduplicate to the exact same `OpenInstanceId`.
pub struct OpenInstanceTable {
    shards: Box<[RwLock<OpenInstanceIndex>]>,
    next_id: AtomicU32,
    keys: ChunkedOnceSlab<OpenInstanceKey>,
}

impl OpenInstanceTable {
    pub fn new() -> Self {
        let mut shards = Vec::with_capacity(OPEN_SHARDS);
        for _ in 0..OPEN_SHARDS {
            shards.push(RwLock::new(OpenInstanceIndex::default()));
        }
        Self {
            shards: shards.into_boxed_slice(),
            next_id: AtomicU32::new(0),
            keys: ChunkedOnceSlab::new(),
        }
    }

    #[inline]
    fn raw_key_hash(key: &OpenInstanceKey) -> u64 {
        let bytes = [
            key.owner.0,
            key.decl_inputs.start,
            key.decl_inputs.len,
            key.ordinary_inputs.start,
            key.ordinary_inputs.len,
            key.signature.0,
            key.hole_domains.start,
            key.hole_domains.len,
        ];
        let mut raw = [0u8; 32];
        for (i, &w) in bytes.iter().enumerate() {
            raw[i * 4..(i + 1) * 4].copy_from_slice(&w.to_le_bytes());
        }
        stable_hash64(0x4f50_454e_494e_5354, &raw)
    }

    #[inline]
    fn structural_eq(pool: &SemanticPool, a: &OpenInstanceKey, b: &OpenInstanceKey) -> bool {
        a.owner == b.owner
            && a.signature == b.signature
            && a.decl_inputs.len == b.decl_inputs.len
            && a.ordinary_inputs.len == b.ordinary_inputs.len
            && a.hole_domains.len == b.hole_domains.len
            && pool.extra_slice(a.decl_inputs) == pool.extra_slice(b.decl_inputs)
            && pool.extra_slice(a.ordinary_inputs) == pool.extra_slice(b.ordinary_inputs)
            && pool.extra_slice(a.hole_domains) == pool.extra_slice(b.hole_domains)
    }

    /// Lane-independent content-addressed interning using `SemanticPool` for structural
    /// hashing and equality across worker lanes.
    pub fn get_or_intern_in(&self, pool: &SemanticPool, key: OpenInstanceKey) -> OpenInstanceId {
        self.intern(key.stable_hash(pool), key, |other| {
            Self::structural_eq(pool, other, &key)
        })
    }

    /// Direct content-addressed interning when `ExtraSlice`s are empty or already canonical.
    pub fn get_or_intern(&self, key: OpenInstanceKey) -> OpenInstanceId {
        self.intern(Self::raw_key_hash(&key), key, |other| *other == key)
    }

    fn intern(
        &self,
        hash: u64,
        key: OpenInstanceKey,
        matches: impl Fn(&OpenInstanceKey) -> bool,
    ) -> OpenInstanceId {
        let shard = &self.shards[(hash as usize) & (OPEN_SHARDS - 1)];
        // The shard already consumes the low bits. Feed the remaining
        // bits to the per-shard map so they can select independent buckets.
        let bucket = hash >> OPEN_SHARDS.trailing_zeros();
        let lookup = |index: &OpenInstanceIndex| {
            index.get(&bucket)?.iter().copied().find(|id| {
                matches(
                    self.keys
                        .get(id.0)
                        .expect("indexed instance must be published"),
                )
            })
        };
        if let Some(id) = lookup(&shard.read()) {
            return id;
        }
        let mut index = shard.write();
        // A racing lane may have won after the shared lookup. Publish the
        // immutable key before making its ID visible in this bucket.
        if let Some(id) = lookup(&index) {
            return id;
        }
        let id = OpenInstanceId(self.next_id.fetch_add(1, Ordering::AcqRel));
        self.keys.publish(id.0, key);
        index.entry(bucket).or_default().push(id);
        id
    }

    #[inline]
    pub fn key(&self, id: OpenInstanceId) -> Option<&OpenInstanceKey> {
        self.keys.get(id.0)
    }

    #[inline]
    pub fn len(&self) -> u32 {
        self.next_id.load(Ordering::Acquire)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
#[test]
fn open_instance_hash_collision_preserves_key_equality() {
    let table = OpenInstanceTable::new();
    let insert = |owner| {
        let key = OpenInstanceKey {
            owner: DeclId(owner),
            decl_inputs: ExtraSlice::EMPTY,
            ordinary_inputs: ExtraSlice::EMPTY,
            signature: TermId::VOID,
            hole_domains: ExtraSlice::EMPTY,
        };
        table.intern(42, key, |other| *other == key)
    };
    let ids: Vec<_> = (0..9).map(insert).collect();
    for (owner, id) in ids.into_iter().enumerate().rev() {
        assert_eq!(insert(owner as u32), id);
        assert_eq!(table.key(id).unwrap().owner, DeclId(owner as u32));
    }
    assert_eq!(table.len(), 9);
}

impl Default for OpenInstanceTable {
    fn default() -> Self {
        Self::new()
    }
}

// ── BodyStore with `BodyIrBudget` Streaming Drop ────────────────────────────

struct BodySlot {
    body: RwLock<Option<Arc<BodyIr>>>,
    tracked_bytes: AtomicUsize,
}

impl BodySlot {
    fn new(body: Arc<BodyIr>, tracked_bytes: usize) -> Self {
        Self {
            body: RwLock::new(Some(body)),
            tracked_bytes: AtomicUsize::new(tracked_bytes),
        }
    }
}

/// Concurrent `BodyIr` store integrated with `BodyIrBudget` streaming drop (`03` §7.2 & `04` §2.4).
///
/// In `luna check`, opaque function bodies are dropped immediately after `FnVerify` succeeds,
/// keeping peak `BodyIr` RSS bounded to O(`num_threads`).
pub struct BodyStore {
    slots: ChunkedOnceSlab<BodySlot>,
    next_handle: AtomicU32,
    pub budget: BodyIrBudget,
    live_count: AtomicUsize,
    dropped_count: AtomicUsize,
}

impl BodyStore {
    /// Default 64 MiB in-flight `BodyIr` budget (matching `03-body-ir-and-comptime.md` §7.2).
    pub const DEFAULT_BUDGET_BYTES: usize = 64 * 1024 * 1024;

    pub fn new(max_budget_bytes: usize) -> Self {
        Self {
            slots: ChunkedOnceSlab::new(),
            next_handle: AtomicU32::new(0),
            budget: BodyIrBudget::new(max_budget_bytes),
            live_count: AtomicUsize::new(0),
            dropped_count: AtomicUsize::new(0),
        }
    }

    /// Insert a finalized `BodyIr` into the store and account its memory against `BodyIrBudget`.
    pub fn insert(&self, body: Arc<BodyIr>) -> BodyIrHandle {
        let bytes = body.approx_bytes();
        self.budget.record_push(bytes);
        let handle = BodyIrHandle(self.next_handle.fetch_add(1, Ordering::AcqRel));
        self.slots.publish(handle.0, BodySlot::new(body, bytes));
        self.live_count.fetch_add(1, Ordering::Relaxed);
        handle
    }

    /// Borrow a live `Arc<BodyIr>` by handle. Returns `None` if already dropped or invalid.
    #[inline]
    pub fn get(&self, handle: BodyIrHandle) -> Option<Arc<BodyIr>> {
        if !handle.is_live() {
            return None;
        }
        self.slots.get(handle.0)?.body.read().clone()
    }

    /// Streaming release of an opaque `BodyIr` (called immediately post-`FnVerify` in `luna check`
    /// or post-CGU emission in `luna build`). Releases bytes back to `BodyIrBudget` immediately!
    pub fn drop_body(&self, handle: BodyIrHandle) -> bool {
        if !handle.is_live() {
            return false;
        }
        let Some(slot) = self.slots.get(handle.0) else {
            return false;
        };
        let taken = slot.body.write().take();
        if taken.is_some() {
            let bytes = slot.tracked_bytes.swap(0, Ordering::AcqRel);
            if bytes > 0 {
                self.budget.release(bytes);
            }
            self.live_count.fetch_sub(1, Ordering::Relaxed);
            self.dropped_count.fetch_add(1, Ordering::Relaxed);
            drop(taken);
            true
        } else {
            false
        }
    }

    /// Retire bodies at a phase boundary after all producers have joined.
    /// Handles are monotonic and holes are normal after streaming verification.
    pub fn release_except(&self, keep: impl IntoIterator<Item = BodyIrHandle>) {
        if self.live_count() == 0 {
            return;
        }
        let end = self.next_handle.load(Ordering::Acquire);
        let mut retained = Vec::new();
        for handle in keep {
            if handle.0 < end {
                if retained.is_empty() {
                    retained.resize(end as usize, false);
                }
                retained[handle.index()] = true;
            }
        }
        for raw in 0..end {
            if retained.is_empty() || !retained[raw as usize] {
                self.drop_body(BodyIrHandle(raw));
            }
        }
    }

    #[inline]
    pub fn live_count(&self) -> usize {
        self.live_count.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn dropped_count(&self) -> usize {
        self.dropped_count.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn in_flight_bytes(&self) -> usize {
        self.budget.in_flight_bytes()
    }

    #[inline]
    pub fn is_over_budget(&self) -> bool {
        self.budget.is_over_budget()
    }
}

impl Default for BodyStore {
    fn default() -> Self {
        Self::new(Self::DEFAULT_BUDGET_BYTES)
    }
}

// ── Supporting Fcu Sub-Tables ───────────────────────────────────────────────

/// Key for cross-thread pure comptime function / alias memoization.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ComptimeMemoKey {
    pub func: DeclId,
    pub args: ExtraSlice,
    pub target_tag: u16,
}

/// 64-way sharded pure comptime memoization table (`02` §2.2 & `03` §3).
pub struct ComptimeMemoTable {
    shards: Box<[RwLock<FxHashMap<ComptimeMemoKey, TermId>>]>,
}

impl ComptimeMemoTable {
    pub fn new() -> Self {
        let mut shards = Vec::with_capacity(OPEN_SHARDS);
        for _ in 0..OPEN_SHARDS {
            shards.push(RwLock::new(FxHashMap::default()));
        }
        Self {
            shards: shards.into_boxed_slice(),
        }
    }

    #[inline]
    fn shard_for(key: ComptimeMemoKey) -> usize {
        let h = hash_u64_pair(
            ((key.func.0 as u64) << 16) | (key.target_tag as u64),
            ((key.args.start as u64) << 32) | (key.args.len as u64),
        );
        (h as usize) & (OPEN_SHARDS - 1)
    }

    #[inline]
    pub fn get(&self, key: ComptimeMemoKey) -> Option<TermId> {
        self.shards[Self::shard_for(key)].read().get(&key).copied()
    }

    #[inline]
    pub fn insert(&self, key: ComptimeMemoKey, value: TermId) {
        self.shards[Self::shard_for(key)].write().insert(key, value);
    }
}

impl Default for ComptimeMemoTable {
    fn default() -> Self {
        Self::new()
    }
}

/// Content-addressed global runtime origin identity (`&STATIC`, `&CONST`, `DefaultAllocator.default`).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum GlobalRuntimeOrigin {
    StaticAddr(DeclId),
    ConstAddr { decl: DeclId, ty: TermId },
    DefaultAllocator,
}

/// Content-addressed registry mapping canonical global runtime origins to `GlobalRuntimeId`.
pub struct GlobalRuntimeOrigins {
    map: RwLock<FxHashMap<GlobalRuntimeOrigin, GlobalRuntimeId>>,
    origins: ChunkedOnceSlab<GlobalRuntimeOrigin>,
    next_id: AtomicU32,
}

impl GlobalRuntimeOrigins {
    pub fn new() -> Self {
        let table = Self {
            map: RwLock::new(FxHashMap::default()),
            origins: ChunkedOnceSlab::new(),
            next_id: AtomicU32::new(0),
        };
        // Pre-intern `DefaultAllocator` at deterministic `GlobalRuntimeId(0)`.
        let _ = table.get_or_intern(GlobalRuntimeOrigin::DefaultAllocator);
        table
    }

    pub fn get_or_intern(&self, origin: GlobalRuntimeOrigin) -> GlobalRuntimeId {
        if let Some(&id) = self.map.read().get(&origin) {
            return id;
        }
        let mut map = self.map.write();
        if let Some(&id) = map.get(&origin) {
            return id;
        }
        let id = GlobalRuntimeId(self.next_id.fetch_add(1, Ordering::AcqRel));
        self.origins.publish(id.0, origin);
        map.insert(origin, id);
        id
    }

    #[inline]
    pub fn origin(&self, id: GlobalRuntimeId) -> Option<GlobalRuntimeOrigin> {
        self.origins.get(id.0).copied()
    }
}

impl Default for GlobalRuntimeOrigins {
    fn default() -> Self {
        Self::new()
    }
}

/// Sharded refinement predicate interner.
pub struct RefinementPool {
    predicates: RwLock<FxHashMap<TermId, u32>>,
    list: ChunkedOnceSlab<TermId>,
    next_id: AtomicU32,
}

impl RefinementPool {
    pub fn new() -> Self {
        Self {
            predicates: RwLock::new(FxHashMap::default()),
            list: ChunkedOnceSlab::new(),
            next_id: AtomicU32::new(0),
        }
    }

    pub fn intern(&self, pred: TermId) -> u32 {
        if let Some(&id) = self.predicates.read().get(&pred) {
            return id;
        }
        let mut map = self.predicates.write();
        if let Some(&id) = map.get(&pred) {
            return id;
        }
        let id = self.next_id.fetch_add(1, Ordering::AcqRel);
        self.list.publish(id, pred);
        map.insert(pred, id);
        id
    }

    #[inline]
    pub fn get(&self, id: u32) -> Option<TermId> {
        self.list.get(id).copied()
    }
}

impl Default for RefinementPool {
    fn default() -> Self {
        Self::new()
    }
}

/// Immutable language-item and protocol bindings resolved during `Fcu` initialization.
#[derive(Clone, Debug, Default)]
pub struct Protocols {
    // A conflict cannot be resolved by a later registration or a different
    // mounting order. Aliases of one declaration are idempotent.
    trait_anchors: FxHashMap<BuiltinAttrId, Option<DeclId>>,
    pub iterator_trait: Option<DeclId>,
    pub into_iterator_trait: Option<DeclId>,
    pub comptime_iterator_trait: Option<DeclId>,
    pub comptime_into_iterator_trait: Option<DeclId>,
    pub union_view: Option<DeclId>,
    pub empty_view: Option<DeclId>,
    pub carried_view: Option<DeclId>,
    pub as_cell_trait: Option<DeclId>,
    pub copy_trait: Option<DeclId>,
    pub clone_trait: Option<DeclId>,
    pub drop_trait: Option<DeclId>,
    pub once_trait: Option<DeclId>,
    pub linear_trait: Option<DeclId>,
    pub send_trait: Option<DeclId>,
    pub sync_trait: Option<DeclId>,
    pub option_case_trait: Option<DeclId>,
    pub implicit_passing_trait: Option<DeclId>,
    pub call_context_type: Option<DeclId>,
    pub call_description_type: Option<DeclId>,
    pub range_end_type: Option<DeclId>,
    pub tuple_pattern_trait: Option<DeclId>,
    pub code_binding_type: Option<DeclId>,
    pub expr_code_type: Option<DeclId>,
    pub pattern_shape_type: Option<DeclId>,
    pub pattern_input_type: Option<DeclId>,
    pub match_preparation_type: Option<DeclId>,
    pub tuple_pattern_prefix_type: Option<DeclId>,
    pub tuple_pattern_start_type: Option<DeclId>,
    pub tuple_pattern_slot_type: Option<DeclId>,
    /// LEGACY (Stage-0 only, scheduled for retirement): Neo has removed all
    /// allocator privileges and uses general `RuntimeAtom` / `Id<x> == Id<y>` /
    /// `stateless_global_singleton`. Do not invest further refactoring here
    /// unless a concrete bootstrap regression arises.
    pub default_allocator_decl: Option<DeclId>,
    pub runtime_abort_fn: Option<DeclId>,
    pub await_trait: Option<DeclId>,
    pub async_runtime_trait: Option<DeclId>,
    pub async_handle_type: Option<DeclId>,
    pub async_scope_guard_type: Option<DeclId>,
    pub async_runtime_ops_effect: Option<DeclId>,
    pub async_spawn_task_fn: Option<DeclId>,
    pub handle_error_trait: Option<DeclId>,
    pub stack_pool_trait: Option<DeclId>,
    pub stack_pool_vtable_acquire_fn: Option<DeclId>,
    pub stack_pool_vtable_release_fn: Option<DeclId>,
    pub array_nf_decl: Option<DeclId>,
    pub tuple_nf_decl: Option<DeclId>,
    pub list_nf_decl: Option<DeclId>,
    pub pointer_nf_decl: Option<DeclId>,
    pub optional_nf_decl: Option<DeclId>,
    pub error_qualified_nf_decl: Option<DeclId>,
    pub add_trait: Option<DeclId>,
    pub sub_trait: Option<DeclId>,
    pub mul_trait: Option<DeclId>,
    pub div_trait: Option<DeclId>,
    pub rem_trait: Option<DeclId>,
    pub lt_trait: Option<DeclId>,
    pub gt_trait: Option<DeclId>,
    pub ord_trait: Option<DeclId>,
    pub eq_trait: Option<DeclId>,
    pub comptime_add_trait: Option<DeclId>,
    pub comptime_sub_trait: Option<DeclId>,
    pub comptime_mul_trait: Option<DeclId>,
    pub comptime_div_trait: Option<DeclId>,
    pub comptime_rem_trait: Option<DeclId>,
    pub comptime_lt_trait: Option<DeclId>,
    pub comptime_gt_trait: Option<DeclId>,
    pub comptime_ord_trait: Option<DeclId>,
    pub comptime_eq_trait: Option<DeclId>,
    pub builtin_implementation_packages: BTreeSet<PackageId>,
}

impl Protocols {
    pub fn bind_trait(&mut self, id: BuiltinAttrId, decl: DeclId) {
        let binding = self.trait_anchors.entry(id).or_insert(Some(decl));
        if *binding != Some(decl) {
            *binding = None;
        }
    }

    pub fn trait_decl(&self, id: BuiltinAttrId) -> Option<DeclId> {
        self.trait_anchors.get(&id).copied().flatten()
    }
}

#[cfg(test)]
mod protocol_tests {
    use super::*;

    #[test]
    fn independent_trait_bindings_keep_aliases_and_reject_conflicting_owners() {
        let mut p = Protocols::default();
        let rt = BuiltinAttrId::LangListPatternView;
        let ct = BuiltinAttrId::LangComptimeListPatternView;
        p.bind_trait(rt, DeclId(1));
        assert_eq!(p.trait_decl(ct), None);
        p.bind_trait(ct, DeclId(2));
        p.bind_trait(ct, DeclId(2));
        assert_eq!(p.trait_decl(ct), Some(DeclId(2)));
        p.bind_trait(ct, DeclId(3));
        p.bind_trait(ct, DeclId(2));
        assert_eq!(p.trait_decl(ct), None);
        assert_eq!(p.trait_decl(rt), Some(DeclId(1)));
    }
}

/// Exact integer domain kind preserved by [`BuildFeatureValue`] across configuration
/// evaluation, `BuildInstanceTable`, and `.flimg` observation revalidation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BuildIntKind {
    Integer,
    I8,
    I16,
    I32,
    I64,
    I128,
    Isize,
    U8,
    U16,
    U32,
    U64,
    U128,
    Usize,
}

impl BuildIntKind {
    pub const fn type_name(self) -> &'static str {
        match self {
            Self::Integer => "Integer",
            Self::I8 => "i8",
            Self::I16 => "i16",
            Self::I32 => "i32",
            Self::I64 => "i64",
            Self::I128 => "i128",
            Self::Isize => "isize",
            Self::U8 => "u8",
            Self::U16 => "u16",
            Self::U32 => "u32",
            Self::U64 => "u64",
            Self::U128 => "u128",
            Self::Usize => "usize",
        }
    }

    pub const fn to_primitive(self) -> semantic_pool::Primitive {
        use semantic_pool::Primitive;
        match self {
            Self::Integer => Primitive::Integer,
            Self::I8 => Primitive::I8,
            Self::I16 => Primitive::I16,
            Self::I32 => Primitive::I32,
            Self::I64 => Primitive::I64,
            Self::I128 => Primitive::I128,
            Self::Isize => Primitive::Isize,
            Self::U8 => Primitive::U8,
            Self::U16 => Primitive::U16,
            Self::U32 => Primitive::U32,
            Self::U64 => Primitive::U64,
            Self::U128 => Primitive::U128,
            Self::Usize => Primitive::Usize,
        }
    }

    pub const fn from_primitive(p: semantic_pool::Primitive) -> Option<Self> {
        use semantic_pool::Primitive;
        match p {
            Primitive::Integer => Some(Self::Integer),
            Primitive::I8 => Some(Self::I8),
            Primitive::I16 => Some(Self::I16),
            Primitive::I32 => Some(Self::I32),
            Primitive::I64 => Some(Self::I64),
            Primitive::I128 => Some(Self::I128),
            Primitive::Isize => Some(Self::Isize),
            Primitive::U8 => Some(Self::U8),
            Primitive::U16 => Some(Self::U16),
            Primitive::U32 => Some(Self::U32),
            Primitive::U64 => Some(Self::U64),
            Primitive::U128 => Some(Self::U128),
            Primitive::Usize => Some(Self::Usize),
            _ => None,
        }
    }

    pub const fn to_tag(self) -> u8 {
        match self {
            Self::Integer => 0,
            Self::I8 => 1,
            Self::I16 => 2,
            Self::I32 => 3,
            Self::I64 => 4,
            Self::I128 => 5,
            Self::Isize => 6,
            Self::U8 => 7,
            Self::U16 => 8,
            Self::U32 => 9,
            Self::U64 => 10,
            Self::U128 => 11,
            Self::Usize => 12,
        }
    }

    pub const fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            0 => Some(Self::Integer),
            1 => Some(Self::I8),
            2 => Some(Self::I16),
            3 => Some(Self::I32),
            4 => Some(Self::I64),
            5 => Some(Self::I128),
            6 => Some(Self::Isize),
            7 => Some(Self::U8),
            8 => Some(Self::U16),
            9 => Some(Self::U32),
            10 => Some(Self::U64),
            11 => Some(Self::U128),
            12 => Some(Self::Usize),
            _ => None,
        }
    }
}

/// Session-independent typed comptime value stored inside a package's [`BuildInstance`]
/// (e.g., `Dependency.features` and `Package.extra`), preserving exact Flurry types.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BuildFeatureValue {
    Unit,
    Bool(bool),
    Char(char),
    Int {
        kind: BuildIntKind,
        value: i128,
    },
    Float64Bits(u64),
    Str(String),
    Symbol(String),
    List {
        elem_type: Option<String>,
        items: Vec<BuildFeatureValue>,
    },
    Object(Vec<(Option<String>, BuildFeatureValue)>),
    Optional {
        inner_type: Option<String>,
        value: Option<Box<BuildFeatureValue>>,
    },
}

impl BuildFeatureValue {
    /// Canonical Flurry type key matching [`canonical_type_key_of_term`].
    pub fn canonical_type_key(&self) -> String {
        match self {
            Self::Unit => "unit".to_string(),
            Self::Bool(_) => "bool".to_string(),
            Self::Char(_) => "char".to_string(),
            Self::Int { kind, .. } => kind.type_name().to_string(),
            Self::Float64Bits(_) => "f64".to_string(),
            Self::Str(_) => "str".to_string(),
            Self::Symbol(_) => "Symbol".to_string(),
            Self::List {
                elem_type: Some(et),
                ..
            } => format!("List<{et}>"),
            Self::List {
                elem_type: None,
                items,
            } => {
                if let Some(first) = items.first() {
                    format!("List<{}>", first.canonical_type_key())
                } else {
                    "List".to_string()
                }
            }
            Self::Object(_) => "Object".to_string(),
            Self::Optional {
                inner_type: Some(it),
                ..
            } => format!("?{it}"),
            Self::Optional {
                inner_type: None,
                value: Some(v),
            } => format!("?{}", v.canonical_type_key()),
            Self::Optional {
                inner_type: None,
                value: None,
            } => "?Any".to_string(),
        }
    }

    pub fn hash_into(&self, h: &mut flurry_hash::Sha256) {
        match self {
            Self::Unit => h.update(&[0u8]),
            Self::Bool(b) => {
                h.update(&[1u8, u8::from(*b)]);
            }
            Self::Char(c) => {
                h.update(&[2u8]);
                h.update(&(*c as u32).to_le_bytes());
            }
            Self::Int { kind, value } => {
                h.update(&[3u8, kind.to_tag()]);
                h.update(&value.to_le_bytes());
            }
            Self::Float64Bits(bits) => {
                h.update(&[4u8]);
                h.update(&bits.to_le_bytes());
            }
            Self::Str(s) => {
                h.update(&[5u8]);
                h.update(&(s.len() as u64).to_le_bytes());
                h.update(s.as_bytes());
            }
            Self::Symbol(s) => {
                h.update(&[6u8]);
                h.update(&(s.len() as u64).to_le_bytes());
                h.update(s.as_bytes());
            }
            Self::List { elem_type, items } => {
                h.update(&[7u8]);
                match elem_type {
                    Some(et) => {
                        h.update(&[1u8]);
                        h.update(&(et.len() as u64).to_le_bytes());
                        h.update(et.as_bytes());
                    }
                    None => h.update(&[0u8]),
                }
                h.update(&(items.len() as u64).to_le_bytes());
                for it in items {
                    it.hash_into(h);
                }
            }
            Self::Object(entries) => {
                h.update(&[8u8]);
                h.update(&(entries.len() as u64).to_le_bytes());
                for (k, v) in entries {
                    match k {
                        Some(ks) => {
                            h.update(&[1u8]);
                            h.update(&(ks.len() as u64).to_le_bytes());
                            h.update(ks.as_bytes());
                        }
                        None => h.update(&[0u8]),
                    }
                    v.hash_into(h);
                }
            }
            Self::Optional { inner_type, value } => {
                h.update(&[9u8]);
                match inner_type {
                    Some(it) => {
                        h.update(&[1u8]);
                        h.update(&(it.len() as u64).to_le_bytes());
                        h.update(it.as_bytes());
                    }
                    None => h.update(&[0u8]),
                }
                match value {
                    Some(v) => {
                        h.update(&[1u8]);
                        v.hash_into(h);
                    }
                    None => h.update(&[0u8]),
                }
            }
        }
    }

    pub fn fingerprint16(&self) -> [u8; 16] {
        let mut h = flurry_hash::Sha256::new();
        h.update(b"flurry-build-feat-val-v1:");
        self.hash_into(&mut h);
        let full = h.finalize();
        let mut out = [0u8; 16];
        out.copy_from_slice(&full[..16]);
        out
    }

    /// Intern this typed feature value into `pool`, returning `(exact_type_term, value_term)`.
    pub fn intern_into_pool(
        &self,
        pool: &semantic_pool::SemanticPool,
        tid: semantic_pool::ThreadId,
        list_nf_decl: Option<DeclId>,
    ) -> (TermId, TermId) {
        use semantic_pool::{TermId as Tid, TermKey};
        match self {
            Self::Unit => (Tid::UNIT, Tid::VAL_UNIT),
            Self::Bool(b) => (Tid::BOOL, if *b { Tid::VAL_TRUE } else { Tid::VAL_FALSE }),
            Self::Char(c) => (Tid::CHAR, pool.intern_term(tid, &TermKey::ValChar(*c))),
            Self::Int { kind, value } => {
                let ty = pool.intern_term(tid, &TermKey::Primitive(kind.to_primitive()));
                let val = if let Ok(v32) = i32::try_from(*value) {
                    pool.intern_term(tid, &TermKey::ValIntI32(v32))
                } else {
                    let negative = *value < 0;
                    let mag = value.unsigned_abs();
                    let mut limbs = Vec::new();
                    let mut cur = mag;
                    while cur > 0 {
                        limbs.push((cur & 0xFFFF_FFFF) as u32);
                        cur >>= 32;
                    }
                    pool.intern_term(
                        tid,
                        &TermKey::ValIntBig {
                            negative,
                            limbs: &limbs,
                        },
                    )
                };
                (ty, val)
            }
            Self::Float64Bits(bits) => {
                (Tid::F64, pool.intern_term(tid, &TermKey::ValFloat64(*bits)))
            }
            Self::Str(s) => {
                let sym = pool.intern_sym(tid, s);
                (Tid::STR, pool.intern_term(tid, &TermKey::ValString(sym)))
            }
            Self::Symbol(s) => {
                let sym = pool.intern_sym(tid, s);
                (Tid::SYMBOL, pool.intern_term(tid, &TermKey::ValSymbol(sym)))
            }
            Self::List { elem_type, items } => {
                let mut elem_ty_term = elem_type
                    .as_deref()
                    .and_then(|et| resolve_basic_type_key_term(pool, tid, et))
                    .unwrap_or(Tid::ANY_TYPE);
                let mut vals = Vec::with_capacity(items.len());
                for item in items {
                    let (it_ty, it_val) = item.intern_into_pool(pool, tid, list_nf_decl);
                    if elem_ty_term == Tid::ANY_TYPE && it_ty != Tid::ANY_TYPE {
                        elem_ty_term = it_ty;
                    }
                    vals.push(it_val);
                }
                let list_ty = if let Some(head) = list_nf_decl {
                    pool.intern_term(
                        tid,
                        &TermKey::NormalForm {
                            head,
                            sort: semantic_pool::Sort::Type,
                            args: &[elem_ty_term],
                        },
                    )
                } else {
                    Tid::ANY_TYPE
                };
                let val = pool.intern_term(
                    tid,
                    &TermKey::ValListConcat {
                        ty: list_ty,
                        parts: &vals,
                    },
                );
                (list_ty, val)
            }
            Self::Object(entries) => {
                let mut triples = Vec::with_capacity(entries.len());
                for (k, v) in entries {
                    let sym = match k {
                        Some(ks) => pool.intern_sym(tid, ks),
                        None => SymId::EMPTY,
                    };
                    let (et, ev) = v.intern_into_pool(pool, tid, list_nf_decl);
                    triples.push((sym, et, ev));
                }
                let val = pool.intern_term(tid, &TermKey::ValTypedRecord(&triples));
                (Tid::OBJECT, val)
            }
            Self::Optional { inner_type, value } => {
                let mut inner_ty_term = inner_type
                    .as_deref()
                    .and_then(|it| resolve_basic_type_key_term(pool, tid, it))
                    .unwrap_or(Tid::ANY_TYPE);
                let inner_val = value.as_ref().map(|v| {
                    let (vt, vv) = v.intern_into_pool(pool, tid, list_nf_decl);
                    if inner_ty_term == Tid::ANY_TYPE && vt != Tid::ANY_TYPE {
                        inner_ty_term = vt;
                    }
                    vv
                });
                let opt_ty = pool.intern_term(tid, &TermKey::Optional(inner_ty_term));
                let val = pool.intern_term(
                    tid,
                    &TermKey::ValOptional {
                        ty: opt_ty,
                        value: inner_val,
                    },
                );
                (opt_ty, val)
            }
        }
    }

    /// Decode a `(type_term, value_term)` pair from `SemanticPool` into a session-independent
    /// [`BuildFeatureValue`].
    pub fn from_pool_term(
        pool: &semantic_pool::SemanticPool,
        ty: TermId,
        val: TermId,
        list_nf_decl: Option<DeclId>,
    ) -> Option<Self> {
        use semantic_pool::TermData;
        if let Some(typed) = pool.view_typed_record(val) {
            let mut entries = Vec::with_capacity(typed.len());
            for (k, et, ev) in typed {
                let key = if k == SymId::EMPTY {
                    None
                } else {
                    Some(pool.sym_str(k).to_string())
                };
                let decoded = Self::from_pool_term(pool, et, ev, list_nf_decl)?;
                entries.push((key, decoded));
            }
            return Some(Self::Object(entries));
        }
        match pool.view(val) {
            TermData::ValUnit => Some(Self::Unit),
            TermData::ValBool(b) => Some(Self::Bool(b)),
            TermData::ValChar(c) => Some(Self::Char(c)),
            TermData::ValInt(bi) => {
                let kind = match pool.view(ty) {
                    TermData::Primitive(p) => {
                        BuildIntKind::from_primitive(p).unwrap_or(BuildIntKind::Integer)
                    }
                    _ => BuildIntKind::Integer,
                };
                let mut mag: u128 = 0;
                for (idx, &limb) in bi.limbs.iter().enumerate() {
                    if idx < 4 {
                        mag |= (limb as u128) << (idx * 32);
                    }
                }
                let signed = if bi.negative {
                    -(mag as i128)
                } else {
                    mag as i128
                };
                Some(Self::Int {
                    kind,
                    value: signed,
                })
            }
            TermData::ValFloat64(bits) => Some(Self::Float64Bits(bits)),
            TermData::ValFloat32(bits) => {
                Some(Self::Float64Bits((f32::from_bits(bits) as f64).to_bits()))
            }
            TermData::ValString(s) => Some(Self::Str(pool.sym_str(s).to_string())),
            TermData::ValSymbol(s) => Some(Self::Symbol(pool.sym_str(s).to_string())),
            TermData::ValRecord(pairs) => {
                let mut entries = Vec::with_capacity(pairs.len());
                for (k, ev) in pairs {
                    let key = if k == SymId::EMPTY {
                        None
                    } else {
                        Some(pool.sym_str(k).to_string())
                    };
                    let decoded = Self::from_pool_term(pool, TermId::ANY_TYPE, ev, list_nf_decl)?;
                    entries.push((key, decoded));
                }
                Some(Self::Object(entries))
            }
            TermData::ValListConcat { ty: lty, parts } => {
                let elem_ty_term = match pool.view(lty) {
                    TermData::NormalForm { args, .. } if !args.is_empty() => args[0],
                    _ => TermId::ANY_TYPE,
                };
                let elem_type = (elem_ty_term != TermId::ANY_TYPE)
                    .then(|| canonical_type_key_of_term_basic(pool, elem_ty_term, list_nf_decl));
                let mut items = Vec::with_capacity(parts.len());
                for part in parts {
                    items.push(Self::from_pool_term(
                        pool,
                        elem_ty_term,
                        part,
                        list_nf_decl,
                    )?);
                }
                Some(Self::List { elem_type, items })
            }
            TermData::ValOptional { ty: oty, value } => {
                let inner_ty_term = match pool.view(oty) {
                    TermData::Optional(inner) => inner,
                    _ => TermId::ANY_TYPE,
                };
                let inner_type = (inner_ty_term != TermId::ANY_TYPE)
                    .then(|| canonical_type_key_of_term_basic(pool, inner_ty_term, list_nf_decl));
                let decoded_inner = match value {
                    Some(v) => Some(Box::new(Self::from_pool_term(
                        pool,
                        inner_ty_term,
                        v,
                        list_nf_decl,
                    )?)),
                    None => None,
                };
                Some(Self::Optional {
                    inner_type,
                    value: decoded_inner,
                })
            }
            _ => None,
        }
    }
}

fn resolve_basic_type_key_term(
    pool: &semantic_pool::SemanticPool,
    tid: semantic_pool::ThreadId,
    key: &str,
) -> Option<TermId> {
    use semantic_pool::{Primitive, TermKey};
    let prim = match key {
        "unit" => Primitive::Unit,
        "bool" => Primitive::Bool,
        "char" => Primitive::Char,
        "str" => Primitive::Str,
        "Symbol" => Primitive::Symbol,
        "Integer" => Primitive::Integer,
        "Float" => Primitive::Float,
        "Object" => Primitive::Object,
        "Type" => Primitive::Type,
        "i8" => Primitive::I8,
        "i16" => Primitive::I16,
        "i32" => Primitive::I32,
        "i64" => Primitive::I64,
        "i128" => Primitive::I128,
        "isize" => Primitive::Isize,
        "u8" => Primitive::U8,
        "u16" => Primitive::U16,
        "u32" => Primitive::U32,
        "u64" => Primitive::U64,
        "u128" => Primitive::U128,
        "usize" => Primitive::Usize,
        "f16" => Primitive::F16,
        "bf16" => Primitive::Bf16,
        "f32" => Primitive::F32,
        "f64" => Primitive::F64,
        _ => return None,
    };
    Some(pool.intern_term(tid, &TermKey::Primitive(prim)))
}

/// Canonical Flurry type key string for a `TermId`, matching [`BuildFeatureValue::canonical_type_key`].
pub fn canonical_type_key_of_term_basic(
    pool: &semantic_pool::SemanticPool,
    ty: TermId,
    list_nf_decl: Option<DeclId>,
) -> String {
    use semantic_pool::{Primitive, TermData};
    match pool.view(ty) {
        TermData::Primitive(p) => match p {
            Primitive::Unit => "unit".to_string(),
            Primitive::Void => "void".to_string(),
            Primitive::Bool => "bool".to_string(),
            Primitive::Char => "char".to_string(),
            Primitive::Str => "str".to_string(),
            Primitive::Symbol => "Symbol".to_string(),
            Primitive::Integer => "Integer".to_string(),
            Primitive::Float => "Float".to_string(),
            Primitive::Object => "Object".to_string(),
            Primitive::Type => "Type".to_string(),
            Primitive::I8 => "i8".to_string(),
            Primitive::I16 => "i16".to_string(),
            Primitive::I32 => "i32".to_string(),
            Primitive::I64 => "i64".to_string(),
            Primitive::I128 => "i128".to_string(),
            Primitive::Isize => "isize".to_string(),
            Primitive::U8 => "u8".to_string(),
            Primitive::U16 => "u16".to_string(),
            Primitive::U32 => "u32".to_string(),
            Primitive::U64 => "u64".to_string(),
            Primitive::U128 => "u128".to_string(),
            Primitive::Usize => "usize".to_string(),
            Primitive::F16 => "f16".to_string(),
            Primitive::Bf16 => "bf16".to_string(),
            Primitive::F32 => "f32".to_string(),
            Primitive::F64 => "f64".to_string(),
            Primitive::BitVec(w) => format!("BitVec<{w}>"),
            Primitive::SizedInt { signed, width } => {
                format!("{}{width}", if signed { 'i' } else { 'u' })
            }
            other => format!("{other:?}"),
        },
        TermData::Optional(inner) => {
            format!(
                "?{}",
                canonical_type_key_of_term_basic(pool, inner, list_nf_decl)
            )
        }
        TermData::NormalForm { head, args, .. } if Some(head) == list_nf_decl => {
            if let Some(&elem) = args.first() {
                format!(
                    "List<{}>",
                    canonical_type_key_of_term_basic(pool, elem, list_nf_decl)
                )
            } else {
                "List".to_string()
            }
        }
        other => format!("{other:?}"),
    }
}

/// Immutable per-package build instance mounted into an [`crate::Fcu`] for contextual `build.*`
/// queries (Proposal 0019 §4–§5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildInstance {
    /// Stable cross-build semantic identity of this package (`PackageEntry::semantic_id`).
    pub pkg_semantic_id: u64,
    pub pkg_name: String,
    /// Build mode symbol (e.g. `"debug"`, `"release"`).
    pub mode: String,
    /// Effective compilation target snapshot for this package instance.
    pub target: crate::fcu::FcuTargetSpec,
    /// Ordered accepted package parameters with exact Flurry types (`build.features`).
    pub accepted_features: Vec<(Option<String>, BuildFeatureValue)>,
    /// Direct dependency table local to this package: `alias -> provider pkg_semantic_id`.
    pub direct_deps: std::collections::BTreeMap<String, u64>,
}

impl BuildInstance {
    pub fn default_from_target(
        pkg_semantic_id: u64,
        pkg_name: impl Into<String>,
        mode: impl Into<String>,
        target: crate::fcu::FcuTargetSpec,
    ) -> Self {
        Self {
            pkg_semantic_id,
            pkg_name: pkg_name.into(),
            mode: mode.into(),
            target,
            accepted_features: Vec::new(),
            direct_deps: std::collections::BTreeMap::new(),
        }
    }

    pub fn target_feature_get(&self, key: &str) -> Option<bool> {
        self.target
            .features
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| *v)
    }

    pub fn target_feature_has(&self, key: &str) -> bool {
        self.target.features.iter().any(|(k, _)| k == key)
    }

    pub fn target_feature_keys(&self) -> Vec<String> {
        self.target
            .features
            .iter()
            .map(|(k, _)| k.clone())
            .collect()
    }

    pub fn target_whole_fingerprint(&self) -> [u8; 16] {
        let mut h = flurry_hash::Sha256::new();
        h.update(b"flurry-target-whole-v1:");
        h.update(&(self.target.arch.len() as u32).to_le_bytes());
        h.update(self.target.arch.as_bytes());
        h.update(&(self.target.os.len() as u32).to_le_bytes());
        h.update(self.target.os.as_bytes());
        h.update(&self.target.pointer_bits.to_le_bytes());
        h.update(&(self.target.features.len() as u32).to_le_bytes());
        for (k, v) in &self.target.features {
            h.update(&(k.len() as u32).to_le_bytes());
            h.update(k.as_bytes());
            h.update(&[u8::from(*v)]);
        }
        let full = h.finalize();
        let mut out = [0u8; 16];
        out.copy_from_slice(&full[..16]);
        out
    }

    /// Last-write-wins typed lookup matching `MetadataFeatures.get(key, T)`.
    pub fn feature_get_fingerprint(&self, key: &str, type_key: &str) -> Option<[u8; 16]> {
        for (k, v) in self.accepted_features.iter().rev() {
            if k.as_deref() == Some(key) {
                return if type_key == "Any" || v.canonical_type_key() == type_key {
                    Some(v.fingerprint16())
                } else {
                    None
                };
            }
        }
        None
    }

    pub fn feature_has(&self, key: &str) -> bool {
        self.accepted_features
            .iter()
            .any(|(k, _)| k.as_deref() == Some(key))
    }

    pub fn feature_keys(&self) -> Vec<String> {
        self.accepted_features
            .iter()
            .filter_map(|(k, _)| k.clone())
            .collect()
    }

    pub fn features_whole_fingerprint(&self) -> [u8; 16] {
        let mut h = flurry_hash::Sha256::new();
        h.update(b"flurry-features-whole-v1:");
        h.update(&(self.accepted_features.len() as u32).to_le_bytes());
        for (k, v) in &self.accepted_features {
            match k {
                Some(ks) => {
                    h.update(&[1u8]);
                    h.update(&(ks.len() as u32).to_le_bytes());
                    h.update(ks.as_bytes());
                }
                None => h.update(&[0u8]),
            }
            v.hash_into(&mut h);
        }
        let full = h.finalize();
        let mut out = [0u8; 16];
        out.copy_from_slice(&full[..16]);
        out
    }

    pub fn direct_dep(&self, alias: &str) -> Option<u64> {
        self.direct_deps.get(alias).copied()
    }
}

/// Immutable-after-mount per-`PackageId` build instance table for an [`crate::Fcu`].
pub struct BuildInstanceTable {
    by_pkg: RwLock<FxHashMap<PackageId, Arc<BuildInstance>>>,
    by_semantic_id: RwLock<FxHashMap<u64, Arc<BuildInstance>>>,
    semantic_to_pkg: RwLock<FxHashMap<u64, PackageId>>,
    default_instance: RwLock<Arc<BuildInstance>>,
    config_eval_mode: AtomicBool,
    frozen: AtomicBool,
}

impl BuildInstanceTable {
    pub fn new(default_target: crate::fcu::FcuTargetSpec) -> Self {
        Self {
            by_pkg: RwLock::new(FxHashMap::default()),
            by_semantic_id: RwLock::new(FxHashMap::default()),
            semantic_to_pkg: RwLock::new(FxHashMap::default()),
            default_instance: RwLock::new(Arc::new(BuildInstance::default_from_target(
                0,
                "<default>",
                "debug",
                default_target,
            ))),
            config_eval_mode: AtomicBool::new(false),
            frozen: AtomicBool::new(false),
        }
    }

    pub fn set_config_eval_mode(&self, enabled: bool) {
        self.config_eval_mode.store(enabled, Ordering::Release);
    }

    pub fn is_config_eval_mode(&self) -> bool {
        self.config_eval_mode.load(Ordering::Acquire)
    }

    pub fn set_default_instance(&self, inst: BuildInstance) {
        if self.frozen.load(Ordering::Acquire) {
            return;
        }
        *self.default_instance.write() = Arc::new(inst);
    }

    /// Register a mounted package's [`BuildInstance`] before elaboration begins.
    pub fn register(&self, pkg: PackageId, inst: BuildInstance) {
        if self.frozen.load(Ordering::Acquire) {
            return;
        }
        let sem = inst.pkg_semantic_id;
        let arc = Arc::new(inst);
        self.by_pkg.write().insert(pkg, Arc::clone(&arc));
        self.by_semantic_id.write().insert(sem, arc);
        self.semantic_to_pkg.write().insert(sem, pkg);
    }

    /// Register a package instance by semantic identity alone (used for pre-mount `.flimg`
    /// candidate revalidation before session-local `PackageId`s exist).
    pub fn register_detached(&self, inst: BuildInstance) {
        let sem = inst.pkg_semantic_id;
        self.by_semantic_id.write().insert(sem, Arc::new(inst));
    }

    /// Freeze this table so no subsequent mutation can occur during parallel elaboration.
    pub fn freeze(&self) {
        self.frozen.store(true, Ordering::Release);
    }

    pub fn is_frozen(&self) -> bool {
        self.frozen.load(Ordering::Acquire)
    }

    pub fn get(&self, pkg: PackageId) -> Arc<BuildInstance> {
        self.by_pkg
            .read()
            .get(&pkg)
            .cloned()
            .unwrap_or_else(|| Arc::clone(&self.default_instance.read()))
    }

    pub fn get_by_semantic_id(&self, semantic_id: u64) -> Option<Arc<BuildInstance>> {
        self.by_semantic_id.read().get(&semantic_id).cloned()
    }

    pub fn pkg_for_semantic_id(&self, semantic_id: u64) -> Option<PackageId> {
        self.semantic_to_pkg.read().get(&semantic_id).copied()
    }
}

/// Fine-grained observation of a contextual `build.*` input (Proposal 0019 §6.2).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BuildObservationKind {
    Mode {
        observed_mode: String,
    },
    TargetArch {
        observed: String,
    },
    TargetOs {
        observed: String,
    },
    TargetPointerBits {
        observed: u32,
    },
    TargetFeatureGet {
        key: String,
        observed: Option<bool>,
    },
    TargetFeatureHas {
        key: String,
        present: bool,
    },
    TargetFeatureKeys {
        keys: Vec<String>,
    },
    TargetWhole {
        fingerprint: [u8; 16],
    },
    SelfFeatureGet {
        key: String,
        type_key: String,
        value_fingerprint: Option<[u8; 16]>,
    },
    SelfFeatureHas {
        key: String,
        present: bool,
    },
    SelfFeatureKeys {
        keys: Vec<String>,
    },
    SelfFeatureWhole {
        fingerprint: [u8; 16],
    },
    DepAlias {
        alias: String,
        provider_semantic_id: Option<u64>,
    },
    DepFeatureGet {
        alias: String,
        provider_semantic_id: u64,
        key: String,
        type_key: String,
        value_fingerprint: Option<[u8; 16]>,
    },
    DepFeatureHas {
        alias: String,
        provider_semantic_id: u64,
        key: String,
        present: bool,
    },
    DepFeatureKeys {
        alias: String,
        provider_semantic_id: u64,
        keys: Vec<String>,
    },
    DepFeatureWhole {
        alias: String,
        provider_semantic_id: u64,
        fingerprint: [u8; 16],
    },
}

/// A single cross-build-stable build input observation persisted in `.flimg` and config caches.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BuildObservation {
    /// Stable semantic identity of the defining package whose `BuildInstance` was consulted.
    pub owner_pkg_semantic_id: u64,
    pub kind: BuildObservationKind,
}

/// Thread-safe observation log recording fine-grained [`BuildObservation`]s per package and per unit.
pub struct BuildObservationLog {
    by_pkg: Mutex<FxHashMap<PackageId, Vec<BuildObservation>>>,
    by_unit: Mutex<FxHashMap<crate::unit::AnalUnit, Vec<BuildObservation>>>,
}

impl BuildObservationLog {
    pub fn new() -> Self {
        Self {
            by_pkg: Mutex::new(FxHashMap::default()),
            by_unit: Mutex::new(FxHashMap::default()),
        }
    }

    pub fn record(
        &self,
        observer_pkg: PackageId,
        observer_unit: Option<crate::unit::AnalUnit>,
        obs: BuildObservation,
    ) {
        self.by_pkg
            .lock()
            .entry(observer_pkg)
            .or_default()
            .push(obs.clone());
        if let Some(unit) = observer_unit {
            self.by_unit.lock().entry(unit).or_default().push(obs);
        }
    }

    pub fn record_pkg_batch(&self, observer_pkg: PackageId, batch: &[BuildObservation]) {
        if batch.is_empty() {
            return;
        }
        self.by_pkg
            .lock()
            .entry(observer_pkg)
            .or_default()
            .extend_from_slice(batch);
    }

    pub fn observations_for_pkg(&self, pkg: PackageId) -> Vec<BuildObservation> {
        let mut list = self.by_pkg.lock().get(&pkg).cloned().unwrap_or_default();
        list.sort();
        list.dedup();
        list
    }

    pub fn observations_for_unit(&self, unit: crate::unit::AnalUnit) -> Vec<BuildObservation> {
        let mut list = self.by_unit.lock().get(&unit).cloned().unwrap_or_default();
        list.sort();
        list.dedup();
        list
    }

    pub fn all_observations(&self) -> Vec<BuildObservation> {
        let mut list: Vec<BuildObservation> = self
            .by_pkg
            .lock()
            .values()
            .flat_map(|v| v.iter().cloned())
            .collect();
        list.sort();
        list.dedup();
        list
    }
}

impl Default for BuildObservationLog {
    fn default() -> Self {
        Self::new()
    }
}

/// Replay a slice of recorded [`BuildObservation`]s against the current mounted
/// [`BuildInstanceTable`]. Returns `true` iff EVERY observation still agrees with the
/// current mount (fail-closed on missing instances or mismatches).
pub fn revalidate_build_observations(
    obs: &[BuildObservation],
    instances: &BuildInstanceTable,
) -> bool {
    for item in obs {
        let Some(inst) = instances.get_by_semantic_id(item.owner_pkg_semantic_id) else {
            return false;
        };
        let ok = match &item.kind {
            BuildObservationKind::Mode { observed_mode } => &inst.mode == observed_mode,
            BuildObservationKind::TargetArch { observed } => &inst.target.arch == observed,
            BuildObservationKind::TargetOs { observed } => &inst.target.os == observed,
            BuildObservationKind::TargetPointerBits { observed } => {
                inst.target.pointer_bits == *observed
            }
            BuildObservationKind::TargetFeatureGet { key, observed } => {
                inst.target_feature_get(key) == *observed
            }
            BuildObservationKind::TargetFeatureHas { key, present } => {
                inst.target_feature_has(key) == *present
            }
            BuildObservationKind::TargetFeatureKeys { keys } => &inst.target_feature_keys() == keys,
            BuildObservationKind::TargetWhole { fingerprint } => {
                inst.target_whole_fingerprint() == *fingerprint
            }
            BuildObservationKind::SelfFeatureGet {
                key,
                type_key,
                value_fingerprint,
            } => inst.feature_get_fingerprint(key, type_key) == *value_fingerprint,
            BuildObservationKind::SelfFeatureHas { key, present } => {
                inst.feature_has(key) == *present
            }
            BuildObservationKind::SelfFeatureKeys { keys } => &inst.feature_keys() == keys,
            BuildObservationKind::SelfFeatureWhole { fingerprint } => {
                inst.features_whole_fingerprint() == *fingerprint
            }
            BuildObservationKind::DepAlias {
                alias,
                provider_semantic_id,
            } => inst.direct_dep(alias) == *provider_semantic_id,
            BuildObservationKind::DepFeatureGet {
                alias,
                provider_semantic_id,
                key,
                type_key,
                value_fingerprint,
            } => {
                inst.direct_dep(alias) == Some(*provider_semantic_id)
                    && instances
                        .get_by_semantic_id(*provider_semantic_id)
                        .is_some_and(|prov| {
                            prov.feature_get_fingerprint(key, type_key) == *value_fingerprint
                        })
            }
            BuildObservationKind::DepFeatureHas {
                alias,
                provider_semantic_id,
                key,
                present,
            } => {
                inst.direct_dep(alias) == Some(*provider_semantic_id)
                    && instances
                        .get_by_semantic_id(*provider_semantic_id)
                        .is_some_and(|prov| prov.feature_has(key) == *present)
            }
            BuildObservationKind::DepFeatureKeys {
                alias,
                provider_semantic_id,
                keys,
            } => {
                inst.direct_dep(alias) == Some(*provider_semantic_id)
                    && instances
                        .get_by_semantic_id(*provider_semantic_id)
                        .is_some_and(|prov| &prov.feature_keys() == keys)
            }
            BuildObservationKind::DepFeatureWhole {
                alias,
                provider_semantic_id,
                fingerprint,
            } => {
                inst.direct_dep(alias) == Some(*provider_semantic_id)
                    && instances
                        .get_by_semantic_id(*provider_semantic_id)
                        .is_some_and(|prov| prov.features_whole_fingerprint() == *fingerprint)
            }
        };
        if !ok {
            return false;
        }
    }
    true
}

pub const BUILD_OBS_CODEC_VERSION: u32 = 1;

fn write_obs_str(buf: &mut Vec<u8>, s: &str) {
    buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
}

fn read_obs_u8(bytes: &[u8], cursor: &mut usize) -> Option<u8> {
    let b = *bytes.get(*cursor)?;
    *cursor += 1;
    Some(b)
}

fn read_obs_u32(bytes: &[u8], cursor: &mut usize) -> Option<u32> {
    let end = cursor.checked_add(4)?;
    let slice = bytes.get(*cursor..end)?;
    *cursor = end;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_obs_u64(bytes: &[u8], cursor: &mut usize) -> Option<u64> {
    let end = cursor.checked_add(8)?;
    let slice = bytes.get(*cursor..end)?;
    *cursor = end;
    Some(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

fn read_obs_fp16(bytes: &[u8], cursor: &mut usize) -> Option<[u8; 16]> {
    let end = cursor.checked_add(16)?;
    let slice = bytes.get(*cursor..end)?;
    *cursor = end;
    let mut out = [0u8; 16];
    out.copy_from_slice(slice);
    Some(out)
}

fn read_obs_str(bytes: &[u8], cursor: &mut usize) -> Option<String> {
    let len = read_obs_u32(bytes, cursor)? as usize;
    let end = cursor.checked_add(len)?;
    let slice = bytes.get(*cursor..end)?;
    *cursor = end;
    std::str::from_utf8(slice).ok().map(str::to_owned)
}

fn read_obs_str_vec(bytes: &[u8], cursor: &mut usize) -> Option<Vec<String>> {
    let len = read_obs_u32(bytes, cursor)? as usize;
    let mut out = Vec::with_capacity(len.min(1024));
    for _ in 0..len {
        out.push(read_obs_str(bytes, cursor)?);
    }
    Some(out)
}

/// Deterministic versioned binary encoder for `.flimg` Section 12 (`BuildObservationsSection`).
pub fn encode_build_observations(obs: &[BuildObservation]) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(&BUILD_OBS_CODEC_VERSION.to_le_bytes());
    buf.extend_from_slice(&(obs.len() as u32).to_le_bytes());
    for item in obs {
        buf.extend_from_slice(&item.owner_pkg_semantic_id.to_le_bytes());
        match &item.kind {
            BuildObservationKind::Mode { observed_mode } => {
                buf.push(1);
                write_obs_str(&mut buf, observed_mode);
            }
            BuildObservationKind::TargetArch { observed } => {
                buf.push(2);
                write_obs_str(&mut buf, observed);
            }
            BuildObservationKind::TargetOs { observed } => {
                buf.push(3);
                write_obs_str(&mut buf, observed);
            }
            BuildObservationKind::TargetPointerBits { observed } => {
                buf.push(4);
                buf.extend_from_slice(&observed.to_le_bytes());
            }
            BuildObservationKind::TargetFeatureGet { key, observed } => {
                buf.push(5);
                write_obs_str(&mut buf, key);
                buf.push(match observed {
                    None => 0,
                    Some(false) => 1,
                    Some(true) => 2,
                });
            }
            BuildObservationKind::TargetFeatureHas { key, present } => {
                buf.push(6);
                write_obs_str(&mut buf, key);
                buf.push(u8::from(*present));
            }
            BuildObservationKind::TargetFeatureKeys { keys } => {
                buf.push(7);
                buf.extend_from_slice(&(keys.len() as u32).to_le_bytes());
                for k in keys {
                    write_obs_str(&mut buf, k);
                }
            }
            BuildObservationKind::TargetWhole { fingerprint } => {
                buf.push(8);
                buf.extend_from_slice(fingerprint);
            }
            BuildObservationKind::SelfFeatureGet {
                key,
                type_key,
                value_fingerprint,
            } => {
                buf.push(9);
                write_obs_str(&mut buf, key);
                write_obs_str(&mut buf, type_key);
                match value_fingerprint {
                    Some(fp) => {
                        buf.push(1);
                        buf.extend_from_slice(fp);
                    }
                    None => buf.push(0),
                }
            }
            BuildObservationKind::SelfFeatureHas { key, present } => {
                buf.push(10);
                write_obs_str(&mut buf, key);
                buf.push(u8::from(*present));
            }
            BuildObservationKind::SelfFeatureKeys { keys } => {
                buf.push(11);
                buf.extend_from_slice(&(keys.len() as u32).to_le_bytes());
                for k in keys {
                    write_obs_str(&mut buf, k);
                }
            }
            BuildObservationKind::SelfFeatureWhole { fingerprint } => {
                buf.push(12);
                buf.extend_from_slice(fingerprint);
            }
            BuildObservationKind::DepAlias {
                alias,
                provider_semantic_id,
            } => {
                buf.push(13);
                write_obs_str(&mut buf, alias);
                match provider_semantic_id {
                    Some(id) => {
                        buf.push(1);
                        buf.extend_from_slice(&id.to_le_bytes());
                    }
                    None => buf.push(0),
                }
            }
            BuildObservationKind::DepFeatureGet {
                alias,
                provider_semantic_id,
                key,
                type_key,
                value_fingerprint,
            } => {
                buf.push(14);
                write_obs_str(&mut buf, alias);
                buf.extend_from_slice(&provider_semantic_id.to_le_bytes());
                write_obs_str(&mut buf, key);
                write_obs_str(&mut buf, type_key);
                match value_fingerprint {
                    Some(fp) => {
                        buf.push(1);
                        buf.extend_from_slice(fp);
                    }
                    None => buf.push(0),
                }
            }
            BuildObservationKind::DepFeatureHas {
                alias,
                provider_semantic_id,
                key,
                present,
            } => {
                buf.push(15);
                write_obs_str(&mut buf, alias);
                buf.extend_from_slice(&provider_semantic_id.to_le_bytes());
                write_obs_str(&mut buf, key);
                buf.push(u8::from(*present));
            }
            BuildObservationKind::DepFeatureKeys {
                alias,
                provider_semantic_id,
                keys,
            } => {
                buf.push(16);
                write_obs_str(&mut buf, alias);
                buf.extend_from_slice(&provider_semantic_id.to_le_bytes());
                buf.extend_from_slice(&(keys.len() as u32).to_le_bytes());
                for k in keys {
                    write_obs_str(&mut buf, k);
                }
            }
            BuildObservationKind::DepFeatureWhole {
                alias,
                provider_semantic_id,
                fingerprint,
            } => {
                buf.push(17);
                write_obs_str(&mut buf, alias);
                buf.extend_from_slice(&provider_semantic_id.to_le_bytes());
                buf.extend_from_slice(fingerprint);
            }
        }
    }
    buf
}

/// Fail-closed decoder for `.flimg` Section 12 (`BuildObservationsSection`).
pub fn decode_build_observations(bytes: &[u8]) -> Option<Vec<BuildObservation>> {
    if bytes.is_empty() {
        return Some(Vec::new());
    }
    let mut cursor = 0usize;
    let ver = read_obs_u32(bytes, &mut cursor)?;
    if ver != BUILD_OBS_CODEC_VERSION {
        return None;
    }
    let count = read_obs_u32(bytes, &mut cursor)? as usize;
    let mut out = Vec::with_capacity(count.min(4096));
    for _ in 0..count {
        let owner_pkg_semantic_id = read_obs_u64(bytes, &mut cursor)?;
        let tag = read_obs_u8(bytes, &mut cursor)?;
        let kind = match tag {
            1 => BuildObservationKind::Mode {
                observed_mode: read_obs_str(bytes, &mut cursor)?,
            },
            2 => BuildObservationKind::TargetArch {
                observed: read_obs_str(bytes, &mut cursor)?,
            },
            3 => BuildObservationKind::TargetOs {
                observed: read_obs_str(bytes, &mut cursor)?,
            },
            4 => BuildObservationKind::TargetPointerBits {
                observed: read_obs_u32(bytes, &mut cursor)?,
            },
            5 => {
                let key = read_obs_str(bytes, &mut cursor)?;
                let observed = match read_obs_u8(bytes, &mut cursor)? {
                    0 => None,
                    1 => Some(false),
                    2 => Some(true),
                    _ => return None,
                };
                BuildObservationKind::TargetFeatureGet { key, observed }
            }
            6 => BuildObservationKind::TargetFeatureHas {
                key: read_obs_str(bytes, &mut cursor)?,
                present: read_obs_u8(bytes, &mut cursor)? != 0,
            },
            7 => BuildObservationKind::TargetFeatureKeys {
                keys: read_obs_str_vec(bytes, &mut cursor)?,
            },
            8 => BuildObservationKind::TargetWhole {
                fingerprint: read_obs_fp16(bytes, &mut cursor)?,
            },
            9 => {
                let key = read_obs_str(bytes, &mut cursor)?;
                let type_key = read_obs_str(bytes, &mut cursor)?;
                let value_fingerprint = match read_obs_u8(bytes, &mut cursor)? {
                    0 => None,
                    1 => Some(read_obs_fp16(bytes, &mut cursor)?),
                    _ => return None,
                };
                BuildObservationKind::SelfFeatureGet {
                    key,
                    type_key,
                    value_fingerprint,
                }
            }
            10 => BuildObservationKind::SelfFeatureHas {
                key: read_obs_str(bytes, &mut cursor)?,
                present: read_obs_u8(bytes, &mut cursor)? != 0,
            },
            11 => BuildObservationKind::SelfFeatureKeys {
                keys: read_obs_str_vec(bytes, &mut cursor)?,
            },
            12 => BuildObservationKind::SelfFeatureWhole {
                fingerprint: read_obs_fp16(bytes, &mut cursor)?,
            },
            13 => {
                let alias = read_obs_str(bytes, &mut cursor)?;
                let provider_semantic_id = match read_obs_u8(bytes, &mut cursor)? {
                    0 => None,
                    1 => Some(read_obs_u64(bytes, &mut cursor)?),
                    _ => return None,
                };
                BuildObservationKind::DepAlias {
                    alias,
                    provider_semantic_id,
                }
            }
            14 => {
                let alias = read_obs_str(bytes, &mut cursor)?;
                let provider_semantic_id = read_obs_u64(bytes, &mut cursor)?;
                let key = read_obs_str(bytes, &mut cursor)?;
                let type_key = read_obs_str(bytes, &mut cursor)?;
                let value_fingerprint = match read_obs_u8(bytes, &mut cursor)? {
                    0 => None,
                    1 => Some(read_obs_fp16(bytes, &mut cursor)?),
                    _ => return None,
                };
                BuildObservationKind::DepFeatureGet {
                    alias,
                    provider_semantic_id,
                    key,
                    type_key,
                    value_fingerprint,
                }
            }
            15 => BuildObservationKind::DepFeatureHas {
                alias: read_obs_str(bytes, &mut cursor)?,
                provider_semantic_id: read_obs_u64(bytes, &mut cursor)?,
                key: read_obs_str(bytes, &mut cursor)?,
                present: read_obs_u8(bytes, &mut cursor)? != 0,
            },
            16 => BuildObservationKind::DepFeatureKeys {
                alias: read_obs_str(bytes, &mut cursor)?,
                provider_semantic_id: read_obs_u64(bytes, &mut cursor)?,
                keys: read_obs_str_vec(bytes, &mut cursor)?,
            },
            17 => BuildObservationKind::DepFeatureWhole {
                alias: read_obs_str(bytes, &mut cursor)?,
                provider_semantic_id: read_obs_u64(bytes, &mut cursor)?,
                fingerprint: read_obs_fp16(bytes, &mut cursor)?,
            },
            _ => return None,
        };
        out.push(BuildObservation {
            owner_pkg_semantic_id,
            kind,
        });
    }
    Some(out)
}

/// Concurrent tracker of `build.*` config keys read per `PackageId`.
pub struct BuildConfigTracker {
    values: RwLock<FxHashMap<(PackageId, SymId), SymId>>,
    observed: Mutex<FxHashSet<(PackageId, SymId)>>,
}

impl BuildConfigTracker {
    pub fn new() -> Self {
        Self {
            values: RwLock::new(FxHashMap::default()),
            observed: Mutex::new(FxHashSet::default()),
        }
    }

    pub fn set(&self, pkg: PackageId, key: SymId, value: SymId) {
        self.values.write().insert((pkg, key), value);
    }

    pub fn read_and_record(&self, pkg: PackageId, key: SymId) -> Option<SymId> {
        self.observed.lock().insert((pkg, key));
        self.values.read().get(&(pkg, key)).copied()
    }

    pub fn observed_keys(&self) -> Vec<(PackageId, SymId)> {
        self.observed.lock().iter().copied().collect()
    }
}

impl Default for BuildConfigTracker {
    fn default() -> Self {
        Self::new()
    }
}

/// Cold metadata store (declaration canonical paths, reflection spans, expansion provenance).
/// Never touched on hot elaboration or verification paths!
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpansionRecord {
    pub origin_file: FileId,
    pub call_span: SourceSpan,
    pub macro_decl: DeclId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceFileLineIndex {
    pub file_path: String,
    pub start_pos: u32,
    pub end_pos: u32,
    pub line_starts: Vec<u32>,
}

struct FlimgDeclPathRange {
    base_decl: u32,
    count: u32,
    flimg: Arc<crate::flimg::MappedFlimg>,
    pkg_name: String,
}

/// Navigation evidence for a suffixed literal. Primitive conversions bypass
/// protocol dispatch, so retain their signature for a source lookup in the IDE.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LiteralTarget {
    Selected(DeclId),
    Primitive {
        subject: TermId,
        suffix: SymId,
        result: TermId,
        comptime: bool,
    },
}

pub struct ColdMetaStore {
    /// Optional editor metadata. Keep resolved conversions even when folded away.
    pub literal_impls: Option<RwLock<FxHashMap<SourceSpan, LiteralTarget>>>,
    pub package_versions: RwLock<FxHashMap<PackageId, String>>,
    pub link_target: Option<String>,
    decl_paths: RwLock<FxHashMap<DeclId, String>>,
    flimg_path_ranges: RwLock<Vec<FlimgDeclPathRange>>,
    reflection_spans: RwLock<FxHashMap<DeclId, (FileId, SourceSpan)>>,
    expansions: RwLock<Vec<ExpansionRecord>>,
    source_line_indices: RwLock<Vec<SourceFileLineIndex>>,
}

impl ColdMetaStore {
    pub fn new() -> Self {
        Self {
            literal_impls: None,
            package_versions: RwLock::default(),
            link_target: None,
            decl_paths: RwLock::new(FxHashMap::default()),
            flimg_path_ranges: RwLock::new(Vec::new()),
            reflection_spans: RwLock::new(FxHashMap::default()),
            expansions: RwLock::new(Vec::new()),
            source_line_indices: RwLock::new(Vec::new()),
        }
    }

    pub fn set_decl_path(&self, decl: DeclId, path: String) {
        self.decl_paths.write().insert(decl, path);
    }

    /// Register a demand-paged `.flimg` declaration range so cold canonical paths
    /// (`Section 11`) are only faulted in and allocated when `decl_path` is actually queried.
    pub fn register_flimg_decl_paths(
        &self,
        base_decl: u32,
        count: u32,
        flimg: Arc<crate::flimg::MappedFlimg>,
        pkg_name: String,
    ) {
        if count == 0 {
            return;
        }
        self.flimg_path_ranges.write().push(FlimgDeclPathRange {
            base_decl,
            count,
            flimg,
            pkg_name,
        });
    }

    pub fn decl_path(&self, decl: DeclId) -> Option<String> {
        if let Some(p) = self.decl_paths.read().get(&decl) {
            return Some(p.clone());
        }
        let ranges = self.flimg_path_ranges.read();
        for r in ranges.iter() {
            if decl.0 >= r.base_decl && decl.0 - r.base_decl < r.count {
                let local_idx = decl.0 - r.base_decl;
                if let Ok(Some(path_str)) = r.flimg.cold_decl_path(local_idx) {
                    return Some(path_str.to_string());
                }
                if let Ok(pod) = r.flimg.decl_entry(local_idx) {
                    if let Ok(name_str) = r.flimg.string_at(pod.name_str_idx) {
                        return Some(format!("{}.{name_str}", r.pkg_name));
                    }
                }
                return Some(format!("{}.upstream_{local_idx}", r.pkg_name));
            }
        }
        None
    }

    pub fn set_reflection_span(&self, decl: DeclId, file: FileId, span: SourceSpan) {
        self.reflection_spans.write().insert(decl, (file, span));
    }

    pub fn reflection_span(&self, decl: DeclId) -> Option<(FileId, SourceSpan)> {
        self.reflection_spans.read().get(&decl).copied()
    }

    pub fn push_expansion(&self, rec: ExpansionRecord) -> u32 {
        let mut exps = self.expansions.write();
        let idx = exps.len() as u32;
        exps.push(rec);
        idx
    }

    pub fn expansion(&self, idx: u32) -> Option<ExpansionRecord> {
        self.expansions.read().get(idx as usize).cloned()
    }

    pub fn source_files(&self) -> Vec<SourceFileLineIndex> {
        self.source_line_indices.read().clone()
    }

    pub fn register_source_file_lines(&self, idx: SourceFileLineIndex) {
        self.source_line_indices.write().push(idx);
    }

    pub fn lookup_file_and_line(&self, byte_pos: u32) -> Option<(String, u32)> {
        let indices = self.source_line_indices.read();
        for idx in indices.iter() {
            if byte_pos >= idx.start_pos && byte_pos <= idx.end_pos {
                let line = match idx.line_starts.binary_search(&byte_pos) {
                    Ok(i) => (i + 1) as u32,
                    Err(i) => i.max(1) as u32,
                };
                return Some((idx.file_path.clone(), line));
            }
        }
        None
    }
}

impl Default for ColdMetaStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod swiss_tests {
    use super::*;

    #[test]
    fn static_swiss_table_handles_multi_group_triangular_overflow() {
        // Force 60 distinct keys into the exact same starting H1 bucket (bucket 0) with a
        // 128-slot table (8 groups of 16), overflowing the initial 16-slot group 3+ times.
        let mut items: Vec<(u64, u32, u32)> = Vec::new();
        for i in 0u32..60 {
            // swiss_h1(hash) = hash >> 7 -> 0 when top bits are 0; vary H2 in low 7 bits
            // (and repeat H2 tags too to verify collision chains).
            let h = u64::from(i & 0x7F);
            items.push((h, i, i * 10 + 1));
        }
        let table = FrozenSwissTable::build(&items, (u32::MAX, 0));
        assert!(table.capacity() >= 64);
        for &(h, k, expected) in &items {
            assert_eq!(
                table.get(h, k),
                Some(expected),
                "lost entry k={k} after 3+ group overflows"
            );
        }
        assert_eq!(table.get(0, 9999), None);
    }
}
