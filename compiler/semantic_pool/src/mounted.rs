//! Zero-copy read-only mounted `.flimg` lane support (`lane 128..=254`).
//!
//! Each mounted upstream package occupies one read-only lane (`MMAP_LANE_BASE + idx`).
//! Its `TermSection` is topologically split into:
//! - `[0..64)`: globally pre-interned constants (`TermId(0..64)`)
//! - `[64..structural_end)`: pure structural terms remapped on mount into `structural_remap`
//! - `[structural_end..term_count)`: package-anchored terms addressed directly with ZERO copies
//!   and ZERO page modification via `TermId::from_lane_idx(lane, idx)`.
//!
//! Static open-addressed SwissTable-style control-byte tables allow O(1) lock-free
//! deduplication probes directly against mounted images without pre-warming dynamic shards.

use crate::handles::{
    DeclId, DiskDeclId, DiskRuntimeEnvId, DiskSymId, DiskTermId, MMAP_LANE_BASE, PREINTERNED_COUNT,
    RawTag, RuntimeEnvId, SymId, TermId, pack_lane_idx,
};
use crate::local::{EnvMeta, SymMeta};
use std::sync::Arc;

/// Read-only control-byte static hash table (SwissTable-inspired 1-byte H2 tags + u32 slots)
/// suitable for zero-copy `.flimg` mapping.
#[derive(Clone, Debug)]
pub struct StaticSwissTable {
    /// Power-of-two slot count (`0` means empty table).
    capacity: u32,
    /// Control bytes: `0x00` = EMPTY, `0x80 | h2_7bit` = OCCUPIED.
    ctrl: Box<[u8]>,
    /// Local index stored at each occupied slot (valid when `ctrl[i] != 0`).
    indices: Box<[u32]>,
}

const CTRL_EMPTY: u8 = 0x00;

#[inline(always)]
const fn h2_ctrl(full_hash: u64) -> u8 {
    0x80 | (((full_hash >> 57) as u8) & 0x7F)
}

impl StaticSwissTable {
    pub fn empty() -> Self {
        Self {
            capacity: 0,
            ctrl: Box::new([]),
            indices: Box::new([]),
        }
    }

    /// Build a static read-only probe table from `(full_hash, local_idx)` pairs.
    pub fn build(entries: &[(u64, u32)]) -> Self {
        if entries.is_empty() {
            return Self::empty();
        }
        // Keep load factor <= 62.5%.
        let min_cap = ((entries.len() * 8) / 5).max(16);
        let cap = min_cap.next_power_of_two();
        let mask = cap - 1;
        let mut ctrl = vec![CTRL_EMPTY; cap];
        let mut indices = vec![0u32; cap];

        for &(hash, local_idx) in entries {
            let tag = h2_ctrl(hash);
            let mut slot = ((hash >> 32) as usize) & mask;
            while ctrl[slot] != CTRL_EMPTY {
                slot = (slot + 1) & mask;
            }
            ctrl[slot] = tag;
            indices[slot] = local_idx;
        }

        Self {
            capacity: cap as u32,
            ctrl: ctrl.into_boxed_slice(),
            indices: indices.into_boxed_slice(),
        }
    }

    /// Construct directly from pre-built zero-copy sections (e.g. mapped `.flimg`).
    pub fn from_raw(ctrl: Box<[u8]>, indices: Box<[u32]>) -> Result<Self, &'static str> {
        if ctrl.len() != indices.len() {
            return Err("static swiss table ctrl/indices length mismatch");
        }
        if !ctrl.is_empty() && !ctrl.len().is_power_of_two() {
            return Err("static swiss table capacity must be a power of two");
        }
        Ok(Self {
            capacity: ctrl.len() as u32,
            ctrl,
            indices,
        })
    }

    /// Probe all candidates matching `full_hash`'s H2 tag until `predicate(local_idx)` returns true.
    #[inline]
    pub fn find(&self, full_hash: u64, mut predicate: impl FnMut(u32) -> bool) -> Option<u32> {
        if self.capacity == 0 {
            return None;
        }
        let mask = (self.capacity as usize) - 1;
        let tag = h2_ctrl(full_hash);
        let mut slot = ((full_hash >> 32) as usize) & mask;
        loop {
            let c = self.ctrl[slot];
            if c == CTRL_EMPTY {
                return None;
            }
            if c == tag {
                let idx = self.indices[slot];
                if predicate(idx) {
                    return Some(idx);
                }
            }
            slot = (slot + 1) & mask;
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity as usize
    }
}

/// Zero-copy read-only backing slice for a mounted `.flimg` section.
///
/// Supports both owned memory buffers and OS `mmap` wrappers via `Arc<dyn AsRef<[u8]> + Send + Sync>`
/// without coupling `semantic_pool` to `memmap2`.
#[derive(Clone)]
pub struct MountedBuffer {
    backing: Arc<dyn AsRef<[u8]> + Send + Sync>,
    offset: usize,
    len: usize,
}

impl std::fmt::Debug for MountedBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MountedBuffer")
            .field("offset", &self.offset)
            .field("len", &self.len)
            .finish()
    }
}

impl MountedBuffer {
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        let len = bytes.len();
        Self {
            backing: Arc::new(bytes),
            offset: 0,
            len,
        }
    }

    pub fn from_arc(
        backing: Arc<dyn AsRef<[u8]> + Send + Sync>,
        offset: usize,
        len: usize,
    ) -> Result<Self, &'static str> {
        let total = (*backing).as_ref().len();
        let end = offset.checked_add(len).ok_or("mounted buffer overflow")?;
        if end > total {
            return Err("mounted buffer range out of bounds");
        }
        Ok(Self {
            backing,
            offset,
            len,
        })
    }

    #[inline(always)]
    pub fn as_bytes(&self) -> &[u8] {
        let full = (*self.backing).as_ref();
        &full[self.offset..self.offset + self.len]
    }
}

/// Mounted read-only upstream `.flimg` lane (`lane 128..=254`).
#[derive(Debug)]
pub struct MountedImage {
    /// Assigned read-only lane (`MMAP_LANE_BASE..SENTINEL_LANE`).
    pub lane: u8,
    /// Boundary between pure-structural terms (`[64..structural_end)`) and
    /// package-anchored terms (`[structural_end..term_count)`).
    pub structural_end: u32,
    /// Remap side-table for `[0..structural_end)` filled once at mount time.
    pub structural_remap: Box<[TermId]>,
    /// Upstream resolved import tables for bit-31 `Disk*Id` handles.
    pub term_imports: Box<[TermId]>,
    pub sym_imports: Box<[SymId]>,
    pub decl_imports: Box<[DeclId]>,
    pub env_imports: Box<[RuntimeEnvId]>,

    // ── Read-only SoA columns (zero-copy or slice-backed) ────────────────────
    pub tags: Box<[RawTag]>,
    pub data: Box<[u32]>,
    pub hashes: Box<[u64]>,
    pub extra: Box<[u32]>,

    pub sym_meta: Box<[SymMeta]>,
    pub sym_bytes: MountedBuffer,

    pub env_meta: Box<[EnvMeta]>,

    // ── Read-only static probe tables for O(1) interning hits ────────────────
    pub term_table: StaticSwissTable,
    pub sym_table: StaticSwissTable,
    pub env_table: StaticSwissTable,
}

impl MountedImage {
    /// Resolve a `1+31` position-independent `DiskTermId` in 4 inline branches.
    #[inline(always)]
    pub fn resolve_disk_term(&self, raw: DiskTermId) -> TermId {
        let bits = raw.0;
        if bits < PREINTERNED_COUNT {
            return TermId(bits);
        }
        if raw.is_import() {
            return self.term_imports[raw.index() as usize];
        }
        if bits < self.structural_end {
            return self.structural_remap[bits as usize];
        }
        TermId(pack_lane_idx(self.lane, bits))
    }

    #[inline(always)]
    pub fn resolve_disk_sym(&self, raw: DiskSymId) -> SymId {
        if raw.0 == 0 {
            return SymId::EMPTY;
        }
        if raw.is_import() {
            return self.sym_imports[raw.index() as usize];
        }
        SymId::from_lane_idx(self.lane, raw.index())
    }

    #[inline(always)]
    pub fn resolve_disk_decl(&self, raw: DiskDeclId) -> DeclId {
        if raw.is_import() {
            return self.decl_imports[raw.index() as usize];
        }
        DeclId(raw.index())
    }

    #[inline(always)]
    pub fn resolve_disk_env(&self, raw: DiskRuntimeEnvId) -> RuntimeEnvId {
        if raw.0 == 0 {
            return RuntimeEnvId::EMPTY;
        }
        if raw.is_import() {
            return self.env_imports[raw.index() as usize];
        }
        RuntimeEnvId::from_lane_idx(self.lane, raw.index())
    }

    #[inline(always)]
    pub fn raw_tag(&self, local_idx: u32) -> RawTag {
        self.tags[local_idx as usize]
    }

    #[inline(always)]
    pub fn raw_data(&self, local_idx: u32) -> u32 {
        self.data[local_idx as usize]
    }

    #[inline(always)]
    pub fn raw_hash(&self, local_idx: u32) -> u64 {
        self.hashes[local_idx as usize]
    }

    #[inline(always)]
    pub fn term_header(&self, local_idx: u32) -> (RawTag, u32) {
        let idx = local_idx as usize;
        (self.tags[idx], self.data[idx])
    }

    #[inline(always)]
    pub fn extra_word_at(&self, offset: u32) -> u32 {
        self.extra[offset as usize]
    }

    #[inline(always)]
    pub fn extra_slice(&self, offset: u32, len: u32) -> &[u32] {
        if len == 0 {
            return &[];
        }
        let start = offset as usize;
        &self.extra[start..start + len as usize]
    }

    #[inline]
    pub fn sym_meta(&self, local_idx: u32) -> SymMeta {
        self.sym_meta[local_idx as usize]
    }

    #[inline]
    pub fn sym_str(&self, local_idx: u32) -> &str {
        let meta = self.sym_meta[local_idx as usize];
        if meta.byte_len == 0 {
            return "";
        }
        let bytes = self.sym_bytes.as_bytes();
        let start = meta.byte_start as usize;
        let end = start + meta.byte_len as usize;
        std::str::from_utf8(&bytes[start..end]).expect("validated UTF-8 in mounted image")
    }

    #[inline]
    pub fn env_meta(&self, local_idx: u32) -> EnvMeta {
        self.env_meta[local_idx as usize]
    }

    #[inline]
    pub fn term_count(&self) -> u32 {
        self.tags.len() as u32
    }

    #[inline]
    pub fn sym_count(&self) -> u32 {
        self.sym_meta.len() as u32
    }

    #[inline]
    pub fn env_count(&self) -> u32 {
        self.env_meta.len() as u32
    }
}

/// Builder to construct a valid [`MountedImage`] (used by `.flimg` loaders and unit tests).
pub struct MountedImageBuilder {
    lane: u8,
    structural_end: u32,
    structural_remap: Vec<TermId>,
    term_imports: Vec<TermId>,
    sym_imports: Vec<SymId>,
    decl_imports: Vec<DeclId>,
    env_imports: Vec<RuntimeEnvId>,
    tags: Vec<RawTag>,
    data: Vec<u32>,
    hashes: Vec<u64>,
    extra: Vec<u32>,
    sym_meta: Vec<SymMeta>,
    sym_bytes: Vec<u8>,
    env_meta: Vec<EnvMeta>,
}

impl MountedImageBuilder {
    /// Start building a mounted image for `image_index` (`0..127` -> lane `128..=254`).
    pub fn new(image_index: u8) -> Self {
        let lane = MMAP_LANE_BASE
            .checked_add(image_index)
            .expect("mounted image index overflow");
        assert!(
            lane < crate::handles::SENTINEL_LANE,
            "mounted lane overflow"
        );

        // Reserve pre-interned slots `0..PREINTERNED_COUNT` so local indices match `DiskTermId`.
        let pre = PREINTERNED_COUNT as usize;
        let mut structural_remap = Vec::with_capacity(pre);
        for i in 0..PREINTERNED_COUNT {
            structural_remap.push(TermId(i));
        }

        // Slot 0 of sym_meta is empty string; slot 0 of env_meta is EMPTY.
        let sym_meta = vec![SymMeta {
            byte_start: 0,
            byte_len: 0,
            hash: crate::hash::stable_hash_bytes(crate::hash::domains::SYM, b""),
        }];
        let env_meta = vec![EnvMeta {
            extra_start: 0,
            len: 0,
            flags: 0,
            hash: crate::hash::stable_hash_u32_slice(crate::hash::domains::RUNTIME_ENV, &[]),
        }];

        Self {
            lane,
            structural_end: PREINTERNED_COUNT,
            structural_remap,
            term_imports: Vec::new(),
            sym_imports: Vec::new(),
            decl_imports: Vec::new(),
            env_imports: Vec::new(),
            tags: vec![RawTag(0); pre],
            data: vec![0; pre],
            hashes: vec![0; pre],
            extra: Vec::new(),
            sym_meta,
            sym_bytes: Vec::new(),
            env_meta,
        }
    }

    pub fn lane(&self) -> u8 {
        self.lane
    }

    pub fn add_term_import(&mut self, id: TermId) -> DiskTermId {
        let idx = self.term_imports.len() as u32;
        self.term_imports.push(id);
        DiskTermId::import(idx)
    }

    pub fn add_sym_import(&mut self, id: SymId) -> DiskSymId {
        let idx = self.sym_imports.len() as u32;
        self.sym_imports.push(id);
        DiskSymId::import(idx)
    }

    pub fn add_decl_import(&mut self, id: DeclId) -> DiskDeclId {
        let idx = self.decl_imports.len() as u32;
        self.decl_imports.push(id);
        DiskDeclId::import(idx)
    }

    pub fn add_env_import(&mut self, id: RuntimeEnvId) -> DiskRuntimeEnvId {
        let idx = self.env_imports.len() as u32;
        self.env_imports.push(id);
        DiskRuntimeEnvId::import(idx)
    }

    /// Add a pure-structural remapped entry in `[64..structural_end)`.
    pub fn add_structural_remap(&mut self, canonical: TermId) -> DiskTermId {
        assert_eq!(
            self.tags.len() as u32,
            self.structural_end,
            "all structural terms must precede package-anchored terms"
        );
        let idx = self.structural_end;
        self.structural_remap.push(canonical);
        self.tags.push(RawTag(0));
        self.data.push(0);
        self.hashes.push(0);
        self.structural_end += 1;
        DiskTermId::local(idx)
    }

    /// Push a string into the mounted image's read-only UTF-8 table.
    pub fn push_sym(&mut self, text: &str) -> (DiskSymId, SymId) {
        if text.is_empty() {
            return (DiskSymId::local(0), SymId::EMPTY);
        }
        let byte_start = self.sym_bytes.len() as u32;
        self.sym_bytes.extend_from_slice(text.as_bytes());
        let hash = crate::hash::stable_hash_bytes(crate::hash::domains::SYM, text.as_bytes());
        let local_idx = self.sym_meta.len() as u32;
        self.sym_meta.push(SymMeta {
            byte_start,
            byte_len: text.len() as u32,
            hash,
        });
        (
            DiskSymId::local(local_idx),
            SymId::from_lane_idx(self.lane, local_idx),
        )
    }

    /// Push raw `u32` words into the mounted image's `extra` pool and return the local offset.
    pub fn push_extra(&mut self, words: &[u32]) -> u32 {
        let offset = self.extra.len() as u32;
        self.extra.extend_from_slice(words);
        offset
    }

    /// Push a package-anchored term (stored directly at `lane`, zero-copy addressed).
    pub fn push_anchored_term(
        &mut self,
        tag: RawTag,
        inline_data: u32,
        extra_words: &[u32],
        hash: u64,
    ) -> (DiskTermId, TermId) {
        let data = if extra_words.is_empty() {
            inline_data
        } else {
            self.push_extra(extra_words)
        };
        let local_idx = self.tags.len() as u32;
        self.tags.push(tag);
        self.data.push(data);
        self.hashes.push(hash);
        (
            DiskTermId::local(local_idx),
            TermId::from_lane_idx(self.lane, local_idx),
        )
    }

    /// Push a runtime environment into the mounted image.
    pub fn push_env(
        &mut self,
        words: &[u32],
        atom_len: u16,
        flags: u16,
        hash: u64,
    ) -> (DiskRuntimeEnvId, RuntimeEnvId) {
        let offset = self.push_extra(words);
        let extra_start = pack_lane_idx(self.lane, offset);
        let local_idx = self.env_meta.len() as u32;
        self.env_meta.push(EnvMeta {
            extra_start,
            len: atom_len,
            flags,
            hash,
        });
        (
            DiskRuntimeEnvId::local(local_idx),
            RuntimeEnvId::from_lane_idx(self.lane, local_idx),
        )
    }

    /// Finalize into an immutable [`MountedImage`] with built static SwissTables.
    pub fn finish(self) -> MountedImage {
        let term_entries: Vec<(u64, u32)> = (self.structural_end..self.tags.len() as u32)
            .map(|idx| (self.hashes[idx as usize], idx))
            .collect();
        let sym_entries: Vec<(u64, u32)> = (1..self.sym_meta.len() as u32)
            .map(|idx| (self.sym_meta[idx as usize].hash, idx))
            .collect();
        let env_entries: Vec<(u64, u32)> = (1..self.env_meta.len() as u32)
            .map(|idx| (self.env_meta[idx as usize].hash, idx))
            .collect();

        MountedImage {
            lane: self.lane,
            structural_end: self.structural_end,
            structural_remap: self.structural_remap.into_boxed_slice(),
            term_imports: self.term_imports.into_boxed_slice(),
            sym_imports: self.sym_imports.into_boxed_slice(),
            decl_imports: self.decl_imports.into_boxed_slice(),
            env_imports: self.env_imports.into_boxed_slice(),
            tags: self.tags.into_boxed_slice(),
            data: self.data.into_boxed_slice(),
            hashes: self.hashes.into_boxed_slice(),
            extra: self.extra.into_boxed_slice(),
            sym_meta: self.sym_meta.into_boxed_slice(),
            sym_bytes: MountedBuffer::from_bytes(self.sym_bytes),
            env_meta: self.env_meta.into_boxed_slice(),
            term_table: StaticSwissTable::build(&term_entries),
            sym_table: StaticSwissTable::build(&sym_entries),
            env_table: StaticSwissTable::build(&env_entries),
        }
    }
}
