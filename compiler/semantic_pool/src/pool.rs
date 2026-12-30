//! Sharded concurrent SoA [`SemanticPool`]: lock-free Acquire/Release reads,
//! per-thread append-only chunks, 64-way sharded hash tables, mounted read-only
//! `.flimg` lane integration, and cross-thread pure comptime call memoization.

use crate::handles::{
    DeclId, DiskDeclId, DiskSymId, DiskTermId, ExtraSlice, GlobalRuntimeId, LOCAL_IDX_MASK,
    MAX_MOUNTED_IMAGES, MAX_THREADS, MMAP_LANE_BASE, PREINTERNED_COUNT, RawTag, RuntimeEnvId,
    SENTINEL_LANE, Sort, SymId, TermId, ThreadId, unpack_lane, unpack_large_extra,
    unpack_local_idx,
};
use crate::hash::{StableHasher, domains, stable_hash_bytes};
use crate::local::{ExtraOverflow, GlobalRuntimeDescriptor, GlobalRuntimeRegistry, PoolLocal};
use crate::mounted::MountedImage;
use crate::runtime_env::{RuntimeAtom, RuntimeEnvFlags};
use crate::shard::{
    DEFAULT_SHARD_COUNT, INITIAL_SHARD_CAPACITY, MemoShard, MemoizedCallEntry, MemoizedCallKey,
    Shard,
};
use crate::term::{
    BigIntData, BitVecData, DecimalData, DomainMarker, EffectOp, ParamSpec, Primitive, TermData,
    TermKey, can_pack_bound, normalize_bitvec_words, pack_bound, pack_hole, pack_sorts,
    sort_of_comptime_domain, trim_zero_limbs, unpack_bound, unpack_hole, unpack_sort,
};
use smallvec::SmallVec;
use std::cmp::Ordering as CmpOrdering;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

/// Telemetry snapshot for diagnostics and memory budget verification.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PoolStats {
    pub dynamic_terms: u64,
    pub dynamic_extra_words: u64,
    pub dynamic_syms: u64,
    pub dynamic_envs: u64,
    pub mounted_images: usize,
    pub memo_entries: usize,
}

/// Process-wide concurrent semantic interning pool (`Send + Sync`, zero `RwLock` on reads).
pub struct SemanticPool {
    locals: Box<[PoolLocal]>,
    overflow: Arc<ExtraOverflow>,
    term_shards: Box<[Shard<TermId>]>,
    sym_shards: Box<[Shard<SymId>]>,
    env_shards: Box<[Shard<RuntimeEnvId>]>,
    memo_shards: Box<[MemoShard]>,
    // Positive flatness proofs for immutable list terms. An exact handle
    // match is required. Eviction only costs another scan of the parts.
    flat_lists: [AtomicU32; DEFAULT_SHARD_COUNT],
    mounted_images: Box<[MountedImage]>,
    global_runtimes: GlobalRuntimeRegistry,
}

impl Default for SemanticPool {
    fn default() -> Self {
        Self::new()
    }
}

impl SemanticPool {
    /// Create a fresh `SemanticPool` supporting up to `MAX_THREADS` (128) lanes
    /// with 64-way sharded tables and pre-interned constants `0..64`.
    pub fn new() -> Self {
        Self::with_config(MAX_THREADS, DEFAULT_SHARD_COUNT, Vec::new())
    }

    /// Create a `SemanticPool` sized for `num_threads` worker lanes (`1..=128`).
    pub fn with_threads(num_threads: usize) -> Self {
        Self::with_config(num_threads, DEFAULT_SHARD_COUNT, Vec::new())
    }

    /// Create a `SemanticPool` with pre-mounted read-only `.flimg` images (`lane 128..=254`).
    pub fn with_mounted_images(num_threads: usize, images: Vec<MountedImage>) -> Self {
        Self::with_config(num_threads, DEFAULT_SHARD_COUNT, images)
    }

    pub fn with_config(
        num_threads: usize,
        shard_count: usize,
        mounted_images: Vec<MountedImage>,
    ) -> Self {
        let num_threads = num_threads.clamp(1, MAX_THREADS);
        let shard_count = shard_count.max(1).next_power_of_two();
        assert!(
            mounted_images.len() <= MAX_MOUNTED_IMAGES,
            "exceeded maximum mounted images ({MAX_MOUNTED_IMAGES})"
        );
        for (i, img) in mounted_images.iter().enumerate() {
            assert_eq!(
                img.lane,
                MMAP_LANE_BASE + (i as u8),
                "mounted images must have contiguous lanes starting at {MMAP_LANE_BASE}"
            );
        }

        let overflow = Arc::new(ExtraOverflow::new());
        let locals: Vec<PoolLocal> = (0..num_threads)
            .map(|i| PoolLocal::with_overflow(i as u8, overflow.clone()))
            .collect();
        let term_shards: Vec<Shard<TermId>> = (0..shard_count)
            .map(|_| Shard::new(INITIAL_SHARD_CAPACITY))
            .collect();
        let sym_shards: Vec<Shard<SymId>> = (0..shard_count)
            .map(|_| Shard::new(INITIAL_SHARD_CAPACITY))
            .collect();
        let env_shards: Vec<Shard<RuntimeEnvId>> = (0..shard_count)
            .map(|_| Shard::new(INITIAL_SHARD_CAPACITY / 2))
            .collect();
        let memo_shards: Vec<MemoShard> = (0..shard_count)
            .map(|_| MemoShard::new(INITIAL_SHARD_CAPACITY / 2))
            .collect();

        let pool = Self {
            locals: locals.into_boxed_slice(),
            overflow,
            term_shards: term_shards.into_boxed_slice(),
            sym_shards: sym_shards.into_boxed_slice(),
            env_shards: env_shards.into_boxed_slice(),
            memo_shards: memo_shards.into_boxed_slice(),
            flat_lists: [const { AtomicU32::new(u32::MAX) }; DEFAULT_SHARD_COUNT],
            mounted_images: mounted_images.into_boxed_slice(),
            global_runtimes: GlobalRuntimeRegistry::new(),
        };
        pool.init_preinterned();
        pool
    }

    fn init_preinterned(&self) {
        let l0 = &self.locals[0];

        // 1. Pre-intern SymId::EMPTY (0) = "".
        let empty_sym_hash = stable_hash_bytes(domains::SYM, b"");
        let empty_sym = l0.push_sym("", empty_sym_hash);
        debug_assert_eq!(empty_sym, SymId::EMPTY);
        self.sym_shard(empty_sym_hash).insert_existing(
            empty_sym_hash,
            SymId::EMPTY,
            SymId,
            |s| s.0,
            |s| s == SymId::EMPTY,
        );

        // 2. Pre-intern RuntimeEnvId::EMPTY (0) = [].
        let empty_env_hash = self.hash_runtime_atoms(&[]);
        let empty_env = l0.push_env(&[], 0, 0, empty_env_hash);
        debug_assert_eq!(empty_env, RuntimeEnvId::EMPTY);
        self.env_shard(empty_env_hash).insert_existing(
            empty_env_hash,
            RuntimeEnvId::EMPTY,
            RuntimeEnvId,
            |e| e.0,
            |e| e == RuntimeEnvId::EMPTY,
        );

        // 3. Reserve extra[0] = 0 so zero-length pre-interned compound terms
        //    (VAL_EMPTY_TUPLE, VAL_EMPTY_CLOSURE_CTX, TY_EMPTY_TUPLE) all share offset 0.
        let zero_extra = l0.push_extra(&[0u32]);
        debug_assert_eq!(zero_extra.start, 0);

        // 4. Reserve TermId(0..PREINTERNED_COUNT) on lane 0.
        l0.reserve_preinterned(PREINTERNED_COUNT);

        let register = |idx: u32, tag: RawTag, data: u32, hash: u64| {
            l0.write_preinterned(idx, tag, data, hash);
            let id = TermId(idx);
            self.term_shard(hash)
                .insert_existing(hash, id, TermId, |t| t.0, |t| t == id);
        };

        // 0..30: fixed primitives.
        for prim_id in 0..30u32 {
            let h = self.hash_inline_term(RawTag::PRIMITIVE, prim_id);
            register(prim_id, RawTag::PRIMITIVE, prim_id, h);
        }

        // 30..35: domain markers.
        for marker in 0..5u32 {
            let h = self.hash_inline_term(RawTag::DOMAIN_MARKER, marker);
            register(30 + marker, RawTag::DOMAIN_MARKER, marker, h);
        }

        // 35..40: common bit-vectors (1, 8, 16, 32, 64).
        for (i, &w) in [1u32, 8, 16, 32, 64].iter().enumerate() {
            let h = self.hash_inline_term(RawTag::PRIMITIVE_BIT_VEC, w);
            register(35 + i as u32, RawTag::PRIMITIVE_BIT_VEC, w, h);
        }

        // 40: VAL_UNIT.
        register(
            40,
            RawTag::VAL_UNIT,
            0,
            self.hash_inline_term(RawTag::VAL_UNIT, 0),
        );
        // 41..43: VAL_FALSE, VAL_TRUE.
        register(
            41,
            RawTag::VAL_BOOL,
            0,
            self.hash_inline_term(RawTag::VAL_BOOL, 0),
        );
        register(
            42,
            RawTag::VAL_BOOL,
            1,
            self.hash_inline_term(RawTag::VAL_BOOL, 1),
        );
        // 43..46: VAL_INT_0, VAL_INT_1, VAL_INT_NEG1.
        register(
            43,
            RawTag::VAL_INT_I32,
            0,
            self.hash_inline_term(RawTag::VAL_INT_I32, 0),
        );
        register(
            44,
            RawTag::VAL_INT_I32,
            1,
            self.hash_inline_term(RawTag::VAL_INT_I32, 1),
        );
        register(
            45,
            RawTag::VAL_INT_I32,
            (-1i32) as u32,
            self.hash_inline_term(RawTag::VAL_INT_I32, (-1i32) as u32),
        );
        // 46: VAL_EMPTY_STR.
        let empty_str_term_hash = {
            let mut h = StableHasher::new(domains::TERM);
            h.write_u8(RawTag::VAL_STRING.0);
            h.write_u64(empty_sym_hash);
            h.finish()
        };
        register(46, RawTag::VAL_STRING, SymId::EMPTY.0, empty_str_term_hash);

        // 47: VAL_EMPTY_TUPLE, 48: VAL_EMPTY_CLOSURE_CTX, 49: TY_EMPTY_TUPLE.
        for &(idx, tag) in &[
            (47u32, RawTag::VAL_TUPLE),
            (48u32, RawTag::CLOSURE_CONTEXT_VALUE),
            (49u32, RawTag::TUPLE),
        ] {
            let mut h = StableHasher::new(domains::TERM);
            h.write_u8(tag.0);
            h.write_u32(0);
            register(idx, tag, 0, h.finish());
        }

        // 50..52: TY_PTR_U8, TY_PTR_VOID.
        for &(idx, inner) in &[(50u32, TermId::U8), (51u32, TermId::VOID)] {
            let mut h = StableHasher::new(domains::TERM);
            h.write_u8(RawTag::POINTER.0);
            h.write_u64(self.stable_hash(inner));
            register(idx, RawTag::POINTER, inner.0, h.finish());
        }

        // 52..55: TY_OPT_USIZE, TY_OPT_BOOL, TY_OPT_U8.
        for &(idx, inner) in &[
            (52u32, TermId::USIZE),
            (53u32, TermId::BOOL),
            (54u32, TermId::U8),
        ] {
            let mut h = StableHasher::new(domains::TERM);
            h.write_u8(RawTag::OPTIONAL.0);
            h.write_u64(self.stable_hash(inner));
            register(idx, RawTag::OPTIONAL, inner.0, h.finish());
        }
    }

    #[inline(always)]
    fn local(&self, tid: ThreadId) -> &PoolLocal {
        &self.locals[tid.index() % self.locals.len()]
    }

    #[inline(always)]
    fn local_by_lane(&self, lane: u8) -> &PoolLocal {
        &self.locals[lane as usize]
    }

    #[inline(always)]
    fn mounted_by_lane(&self, lane: u8) -> &MountedImage {
        debug_assert!(lane >= MMAP_LANE_BASE && lane < SENTINEL_LANE);
        &self.mounted_images[(lane - MMAP_LANE_BASE) as usize]
    }

    #[inline(always)]
    fn term_shard(&self, hash: u64) -> &Shard<TermId> {
        &self.term_shards[(hash as usize) & (self.term_shards.len() - 1)]
    }

    #[inline(always)]
    fn sym_shard(&self, hash: u64) -> &Shard<SymId> {
        &self.sym_shards[(hash as usize) & (self.sym_shards.len() - 1)]
    }

    #[inline(always)]
    fn env_shard(&self, hash: u64) -> &Shard<RuntimeEnvId> {
        &self.env_shards[(hash as usize) & (self.env_shards.len() - 1)]
    }

    #[inline(always)]
    fn memo_shard(&self, hash: u64) -> &MemoShard {
        &self.memo_shards[(hash as usize) & (self.memo_shards.len() - 1)]
    }

    #[inline]
    fn hash_inline_term(&self, tag: RawTag, inline_data: u32) -> u64 {
        let mut h = StableHasher::new(domains::TERM);
        h.write_u8(tag.0);
        h.write_u32(inline_data);
        h.finish()
    }

    /// Number of mounted read-only upstream `.flimg` images.
    pub fn mounted_image_count(&self) -> usize {
        self.mounted_images.len()
    }

    /// Borrow a mounted image by index (`0..mounted_image_count()`).
    pub fn mounted_image(&self, index: usize) -> Option<&MountedImage> {
        self.mounted_images.get(index)
    }

    // ── Global Runtime Singleton Registry ────────────────────────────────────

    /// Register or fetch a canonical global runtime singleton identity
    /// (e.g. `std.mem.DefaultAllocator.default`).
    pub fn register_global_runtime(&self, desc: GlobalRuntimeDescriptor) -> GlobalRuntimeId {
        self.global_runtimes.intern(desc)
    }

    pub fn global_runtime_info(&self, id: GlobalRuntimeId) -> Option<GlobalRuntimeDescriptor> {
        self.global_runtimes.get(id)
    }

    pub fn global_runtime_digest(&self, id: GlobalRuntimeId) -> Option<[u8; 32]> {
        self.global_runtimes.digest(id)
    }

    // ── ExtraSlice Allocation & Read ─────────────────────────────────────────

    /// Allocate a contiguous `[u32]` slice in `tid`'s `extra` pool.
    pub fn alloc_extra(&self, tid: ThreadId, words: &[u32]) -> ExtraSlice {
        self.local(tid).push_extra(words)
    }

    /// Allocate a contiguous `[TermId]` slice in `tid`'s `extra` pool.
    pub fn alloc_term_slice(&self, tid: ThreadId, terms: &[TermId]) -> ExtraSlice {
        if terms.is_empty() {
            return ExtraSlice::EMPTY;
        }
        let mut buf: SmallVec<[u32; 8]> = SmallVec::with_capacity(terms.len());
        buf.extend(terms.iter().map(|t| t.0));
        self.alloc_extra(tid, &buf)
    }

    /// Read any [`ExtraSlice`] (dynamic lane, overflow bank, or mounted lane) lock-free.
    #[inline]
    pub fn extra_slice(&self, slice: ExtraSlice) -> &[u32] {
        if slice.len == 0 {
            return &[];
        }
        let lane = unpack_lane(slice.start);
        if lane == SENTINEL_LANE {
            let (owner_lane, large_idx) = unpack_large_extra(slice.start);
            return &self.overflow.get(owner_lane, large_idx)[..slice.len as usize];
        }
        let offset = unpack_local_idx(slice.start);
        if lane >= MMAP_LANE_BASE {
            self.mounted_by_lane(lane).extra_slice(offset, slice.len)
        } else {
            self.local_by_lane(lane)
                .extra_slice_local(offset, slice.len)
        }
    }

    /// Read an `ExtraSlice` of `TermId`s (for `OpenInstanceKey`, `MemoizedCallKey`, etc.).
    pub fn term_slice(&self, slice: ExtraSlice) -> SmallVec<[TermId; 8]> {
        let words = self.extra_slice(slice);
        let lane = unpack_lane(slice.start);
        if slice.len > 0 && lane >= MMAP_LANE_BASE && lane < SENTINEL_LANE {
            let img = self.mounted_by_lane(lane);
            words
                .iter()
                .map(|&w| img.resolve_disk_term(DiskTermId(w)))
                .collect()
        } else {
            words.iter().map(|&w| TermId(w)).collect()
        }
    }

    // ── SymId Interning & Read ───────────────────────────────────────────────

    /// Intern a UTF-8 string and return its canonical `SymId` (deduplicated across
    /// all dynamic threads AND mounted read-only images).
    pub fn intern_sym(&self, tid: ThreadId, text: &str) -> SymId {
        if text.is_empty() {
            return SymId::EMPTY;
        }
        let hash = stable_hash_bytes(domains::SYM, text.as_bytes());
        let shard = self.sym_shard(hash);

        if let Some(found) = shard.lookup(hash, SymId, |id| self.sym_str(id) == text) {
            return found;
        }

        // Probe mounted read-only upstream images before allocating dynamically.
        for img in self.mounted_images.iter() {
            if let Some(local_idx) = img.sym_table.find(hash, |idx| img.sym_str(idx) == text) {
                let mounted_id = SymId::from_lane_idx(img.lane, local_idx);
                return shard.insert_existing(
                    hash,
                    mounted_id,
                    SymId,
                    |s| s.0,
                    |s| self.sym_str(s) == text,
                );
            }
        }

        shard.get_or_insert(
            hash,
            SymId,
            |s| s.0,
            |id| self.sym_str(id) == text,
            || self.local(tid).push_sym(text, hash),
        )
    }

    /// Lock-free read of an interned string (`""` for `SymId::EMPTY`).
    #[inline]
    pub fn sym_str(&self, sym: SymId) -> &str {
        if sym == SymId::EMPTY {
            return "";
        }
        let lane = sym.lane();
        let idx = sym.local_idx();
        if lane >= MMAP_LANE_BASE && lane < SENTINEL_LANE {
            self.mounted_by_lane(lane).sym_str(idx)
        } else {
            self.local_by_lane(lane).sym_str(idx)
        }
    }

    /// Bounds-checked read of an interned string; returns `None` if `sym` is not a valid `SymId`.
    #[inline]
    pub fn try_sym_str(&self, sym: SymId) -> Option<&str> {
        if sym == SymId::EMPTY {
            return Some("");
        }
        let lane = sym.lane();
        let idx = sym.local_idx();
        if lane >= MMAP_LANE_BASE && lane < SENTINEL_LANE {
            let img = self.mounted_images.get((lane - MMAP_LANE_BASE) as usize)?;
            if idx < img.sym_count() {
                Some(img.sym_str(idx))
            } else {
                None
            }
        } else {
            self.locals.get(lane as usize)?.try_sym_str(idx)
        }
    }

    /// Deterministic 64-bit hash of an interned string (lane-independent).
    #[inline]
    pub fn sym_hash(&self, sym: SymId) -> u64 {
        let lane = sym.lane();
        let idx = sym.local_idx();
        if lane >= MMAP_LANE_BASE && lane < SENTINEL_LANE {
            self.mounted_by_lane(lane).sym_meta(idx).hash
        } else {
            self.local_by_lane(lane).sym_meta(idx).hash
        }
    }

    // ── RuntimeEnvId Interning & Read ────────────────────────────────────────

    pub(crate) fn hash_runtime_atoms(&self, atoms: &[RuntimeAtom]) -> u64 {
        let mut h = StableHasher::new(domains::RUNTIME_ENV);
        h.write_u64(atoms.len() as u64);
        for atom in atoms {
            h.write_u32(atom.kind);
            h.write_u32(atom.payload_a);
            h.write_u32(atom.payload_b);
        }
        h.finish()
    }

    /// Intern a slice of [`RuntimeAtom`]s into a canonical [`RuntimeEnvId`].
    pub fn intern_env(&self, tid: ThreadId, atoms: &[RuntimeAtom]) -> RuntimeEnvId {
        if atoms.is_empty() {
            return RuntimeEnvId::EMPTY;
        }
        assert!(atoms.len() <= u16::MAX as usize, "runtime env too large");
        let hash = self.hash_runtime_atoms(atoms);
        let shard = self.env_shard(hash);

        let matches = |id: RuntimeEnvId| self.env_matches_atoms(id, atoms);

        if let Some(found) = shard.lookup(hash, RuntimeEnvId, matches) {
            return found;
        }

        // Probe mounted read-only upstream images.
        for img in self.mounted_images.iter() {
            if let Some(local_idx) = img.env_table.find(hash, |idx| {
                let candidate = RuntimeEnvId::from_lane_idx(img.lane, idx);
                self.env_matches_atoms(candidate, atoms)
            }) {
                let mounted_id = RuntimeEnvId::from_lane_idx(img.lane, local_idx);
                return shard.insert_existing(hash, mounted_id, RuntimeEnvId, |e| e.0, matches);
            }
        }

        let mut words: SmallVec<[u32; 12]> = SmallVec::with_capacity(atoms.len() * 3);
        let mut flags = RuntimeEnvFlags::empty();
        for atom in atoms {
            words.push(atom.kind);
            words.push(atom.payload_a);
            words.push(atom.payload_b);
            flags |= atom.env_flag();
        }

        shard.get_or_insert(
            hash,
            RuntimeEnvId,
            |e| e.0,
            matches,
            || {
                self.local(tid)
                    .push_env(&words, atoms.len() as u16, flags.bits(), hash)
            },
        )
    }

    fn env_matches_atoms(&self, env: RuntimeEnvId, expected: &[RuntimeAtom]) -> bool {
        if env == RuntimeEnvId::EMPTY {
            return expected.is_empty();
        }
        let meta = self.env_meta(env);
        if meta.len as usize != expected.len() {
            return false;
        }
        let words = self.extra_slice(ExtraSlice::new(meta.extra_start, (meta.len as u32) * 3));
        for (i, atom) in expected.iter().enumerate() {
            let base = i * 3;
            if words[base] != atom.kind
                || words[base + 1] != atom.payload_a
                || words[base + 2] != atom.payload_b
            {
                return false;
            }
        }
        true
    }

    #[inline]
    fn env_meta(&self, env: RuntimeEnvId) -> crate::local::EnvMeta {
        let lane = env.lane();
        let idx = env.local_idx();
        if lane >= MMAP_LANE_BASE && lane < SENTINEL_LANE {
            self.mounted_by_lane(lane).env_meta(idx)
        } else {
            self.local_by_lane(lane).env_meta(idx)
        }
    }

    /// Decode all [`RuntimeAtom`] entries of a [`RuntimeEnvId`].
    pub fn env_atoms(&self, env: RuntimeEnvId) -> SmallVec<[RuntimeAtom; 4]> {
        if env == RuntimeEnvId::EMPTY {
            return SmallVec::new();
        }
        let meta = self.env_meta(env);
        let words = self.extra_slice(ExtraSlice::new(meta.extra_start, (meta.len as u32) * 3));
        let mut out = SmallVec::with_capacity(meta.len as usize);
        for i in 0..(meta.len as usize) {
            let base = i * 3;
            out.push(RuntimeAtom {
                kind: words[base],
                payload_a: words[base + 1],
                payload_b: words[base + 2],
            });
        }
        out
    }

    /// Number of runtime atoms bound in `env`.
    #[inline]
    pub fn env_len(&self, env: RuntimeEnvId) -> usize {
        if env == RuntimeEnvId::EMPTY {
            0
        } else {
            self.env_meta(env).len as usize
        }
    }

    /// Summary flags of `env`.
    #[inline]
    pub fn env_flags(&self, env: RuntimeEnvId) -> RuntimeEnvFlags {
        if env == RuntimeEnvId::EMPTY {
            RuntimeEnvFlags::empty()
        } else {
            RuntimeEnvFlags::from_bits_truncate(self.env_meta(env).flags)
        }
    }

    /// Deterministic 64-bit structural hash of `env`.
    #[inline]
    pub fn env_hash(&self, env: RuntimeEnvId) -> u64 {
        self.env_meta(env).hash
    }

    /// Check the bounds of a decoded term handle before reading its slot.
    /// Dynamic lanes use their append cursor, not allocated chunk capacity.
    pub fn contains_term(&self, id: TermId) -> bool {
        if id.is_preinterned() {
            // The remaining reserved slots have no entry in init_preinterned.
            return id.0 <= TermId::TY_OPT_U8.0;
        }
        if id.is_mounted() {
            return self
                .mounted_image((id.lane() - MMAP_LANE_BASE) as usize)
                .is_some_and(|image| id.local_idx() < image.term_count());
        }
        self.locals
            .get(id.lane() as usize)
            .is_some_and(|lane| id.local_idx() < lane.counts().0)
    }

    // ── TermId Low-Level Lock-Free Reads ─────────────────────────────────────

    #[inline(always)]
    pub fn raw_tag(&self, id: TermId) -> RawTag {
        let lane = id.lane();
        let idx = id.local_idx();
        if lane >= MMAP_LANE_BASE && lane < SENTINEL_LANE {
            self.mounted_by_lane(lane).raw_tag(idx)
        } else {
            self.local_by_lane(lane).raw_tag(idx)
        }
    }

    #[inline(always)]
    pub fn raw_data(&self, id: TermId) -> u32 {
        let lane = id.lane();
        let idx = id.local_idx();
        if lane >= MMAP_LANE_BASE && lane < SENTINEL_LANE {
            self.mounted_by_lane(lane).raw_data(idx)
        } else {
            self.local_by_lane(lane).raw_data(idx)
        }
    }

    #[inline(always)]
    pub fn term_header(&self, id: TermId) -> (RawTag, u32) {
        let lane = id.lane();
        let idx = id.local_idx();
        if lane >= MMAP_LANE_BASE && lane < SENTINEL_LANE {
            self.mounted_by_lane(lane).term_header(idx)
        } else {
            self.local_by_lane(lane).term_header(idx)
        }
    }

    /// Deterministic 64-bit structural hash of `id` (completely independent of thread/lane).
    #[inline(always)]
    pub fn stable_hash(&self, id: TermId) -> u64 {
        let lane = id.lane();
        let idx = id.local_idx();
        if lane >= MMAP_LANE_BASE && lane < SENTINEL_LANE {
            self.mounted_by_lane(lane).raw_hash(idx)
        } else {
            self.local_by_lane(lane).raw_hash(idx)
        }
    }

    /// O(1) semantic sort classification of `id` (no recursive traversal).
    #[inline]
    pub fn sort(&self, id: TermId) -> Sort {
        let (tag, data) = self.term_header(id);
        match tag {
            RawTag::PRIMITIVE
            | RawTag::PRIMITIVE_BIT_VEC
            | RawTag::DOMAIN_MARKER
            | RawTag::OPTIONAL
            | RawTag::POINTER
            | RawTag::LIFT
            | RawTag::COMPTIME_FUNCTION
            | RawTag::UNSAFE_FUNCTION
            | RawTag::PURE_FUNCTION
            | RawTag::ABI_FUNCTION
            | RawTag::NF_FN_NO_COLLECTOR
            | RawTag::NF_FN_COLLECTED
            | RawTag::NOMINAL_NULLARY
            | RawTag::NOMINAL
            | RawTag::TRAIT_OBJ_NULLARY
            | RawTag::TRAIT_OBJ
            | RawTag::REFINED_TRAIT
            | RawTag::REFINED_CALLBACK
            | RawTag::NORMAL_FORM_TYPE
            | RawTag::FUNCTION
            | RawTag::ERROR_RESULT
            | RawTag::DEFERRED_ERROR_RESULT
            | RawTag::COMPUTATION
            | RawTag::CONTEXTUAL_CLOSURE
            | RawTag::CLOSURE
            | RawTag::TUPLE
            | RawTag::RECORD
            | RawTag::FIELD_TYPE
            | RawTag::VARIANT_FIELD_TYPE
            | RawTag::ASSOCIATED_TYPE
            | RawTag::ASSOCIATED_TYPE_CALL
            | RawTag::CODE_EXPR
            | RawTag::CODE_PATTERN
            | RawTag::RIGID_TYPE
            | RawTag::TYPE_CORE => Sort::Type,

            RawTag::NORMAL_FORM_VALUE
            | RawTag::CLOSURE_CONTEXT_VALUE
            | RawTag::ASSOCIATED_VALUE
            | RawTag::RIGID_VALUE
            | RawTag::VAL_UNIT
            | RawTag::VAL_BOOL
            | RawTag::VAL_CHAR
            | RawTag::VAL_FLOAT16
            | RawTag::VAL_BFLOAT16
            | RawTag::VAL_FLOAT32
            | RawTag::VAL_FLOAT64
            | RawTag::VAL_INT_I32
            | RawTag::VAL_INT_BIG
            | RawTag::VAL_DECIMAL
            | RawTag::VAL_BIT_VEC
            | RawTag::VAL_STRING
            | RawTag::VAL_SYMBOL
            | RawTag::VAL_TUPLE
            | RawTag::VAL_RECORD
            | RawTag::VAL_TYPED_RECORD
            | RawTag::VAL_BUILTIN_ATTR
            | RawTag::VAL_NOMINAL
            | RawTag::VAL_LIST_CONCAT
            | RawTag::VAL_OPT_NONE
            | RawTag::VAL_OPT_SOME
            | RawTag::VAL_ERR_SUCCESS
            | RawTag::VAL_ERR_LABEL
            | RawTag::VAL_FN_NULLARY
            | RawTag::VAL_FN
            | RawTag::VAL_METHOD
            | RawTag::VAL_CLOSURE_SNAP
            | RawTag::VAL_CLOSURE
            | RawTag::VAL_STORE_HANDLE => Sort::ComptimeValue,

            RawTag::NORMAL_FORM_RUNTIME
            | RawTag::RIGID_RUNTIME
            | RawTag::RUNTIME_GLOBAL
            | RawTag::RUNTIME_FIELD => Sort::Runtime,

            RawTag::HOLE => unpack_hole(data).1,
            RawTag::BOUND => unpack_bound(data).2,
            RawTag::BOUND_LARGE => {
                let words = self.read_term_extra_exact(id, data, 3);
                Sort::from_u8(words[2] as u8).unwrap_or(Sort::Type)
            }
            RawTag::COMPTIME_CALL => {
                // extra = [decl, ty, ty_arg_len, arg_len, ...]
                let ty_raw = self.read_term_extra_word(id, data, 1);
                let ty = self.resolve_child_term(id.lane(), ty_raw);
                sort_of_comptime_domain(ty, self.raw_tag(ty))
            }
            _ => Sort::Type,
        }
    }

    #[inline]
    fn resolve_child_term(&self, parent_lane: u8, raw: u32) -> TermId {
        if parent_lane >= MMAP_LANE_BASE && parent_lane < SENTINEL_LANE {
            self.mounted_by_lane(parent_lane)
                .resolve_disk_term(DiskTermId(raw))
        } else {
            TermId(raw)
        }
    }

    #[inline]
    fn resolve_child_sym(&self, parent_lane: u8, raw: u32) -> SymId {
        if parent_lane >= MMAP_LANE_BASE && parent_lane < SENTINEL_LANE {
            self.mounted_by_lane(parent_lane)
                .resolve_disk_sym(DiskSymId(raw))
        } else {
            SymId(raw)
        }
    }

    #[inline]
    fn resolve_child_decl(&self, parent_lane: u8, raw: u32) -> DeclId {
        if parent_lane >= MMAP_LANE_BASE && parent_lane < SENTINEL_LANE {
            self.mounted_by_lane(parent_lane)
                .resolve_disk_decl(DiskDeclId(raw))
        } else {
            DeclId(raw)
        }
    }

    #[inline]
    fn read_term_extra_word(&self, id: TermId, data: u32, rel_index: u32) -> u32 {
        if unpack_lane(data) == SENTINEL_LANE {
            let (owner_lane, large_idx) = unpack_large_extra(data);
            return self.overflow.get(owner_lane, large_idx)[rel_index as usize];
        }
        let lane = id.lane();
        let offset = data + rel_index;
        if lane >= MMAP_LANE_BASE && lane < SENTINEL_LANE {
            self.mounted_by_lane(lane).extra_word_at(offset)
        } else {
            self.local_by_lane(lane).extra_word_at(offset)
        }
    }

    #[inline]
    fn read_term_extra_exact(&self, id: TermId, data: u32, len: u32) -> &[u32] {
        if len == 0 {
            return &[];
        }
        if unpack_lane(data) == SENTINEL_LANE {
            let (owner_lane, large_idx) = unpack_large_extra(data);
            return &self.overflow.get(owner_lane, large_idx)[..len as usize];
        }
        let lane = id.lane();
        if lane >= MMAP_LANE_BASE && lane < SENTINEL_LANE {
            self.mounted_by_lane(lane).extra_slice(data, len)
        } else {
            self.local_by_lane(lane).extra_slice_local(data, len)
        }
    }

    /// Borrow the elements of a flat comptime list. Indexing with `nth`
    /// resolves just that child, including any mounted-image relocation.
    /// Untyped lists never splice their children. Typed lists may still
    /// have same-typed sublists after bounded normalization or mounting.
    pub fn flat_list_elements(
        &self,
        id: TermId,
    ) -> Option<impl ExactSizeIterator<Item = TermId> + '_> {
        let (tag, data) = self.term_header(id);
        if tag != RawTag::VAL_LIST_CONCAT {
            return None;
        }
        let len = self.read_term_extra_word(id, data, 1);
        let words = self.read_term_extra_exact(id, data, 2 + len);
        let ty = self.resolve_child_term(id.lane(), words[0]);
        let items = words[2..]
            .iter()
            .map(move |&raw| self.resolve_child_term(id.lane(), raw));
        if ty != TermId::ANY_TYPE {
            let slot = &self.flat_lists[id.local_idx() as usize % self.flat_lists.len()];
            // The pool already published the term. This hint publishes no
            // data of its own and never refers to a different pool.
            if slot.load(Ordering::Relaxed) != id.0 {
                for child in items.clone() {
                    let (tag, data) = self.term_header(child);
                    if tag == RawTag::VAL_LIST_CONCAT
                        && self.resolve_child_term(
                            child.lane(),
                            self.read_term_extra_word(child, data, 0),
                        ) == ty
                    {
                        return None;
                    }
                }
                slot.store(id.0, Ordering::Relaxed);
            }
        }
        Some(items)
    }

    /// Decode a typed `Object` (`RawTag::VAL_TYPED_RECORD`) into exact `(key, entry_type, value)`
    /// triples, preserving mounted-lane symbol and term remapping. Returns `None` for non-typed
    /// records or other term kinds.
    pub fn view_typed_record(&self, id: TermId) -> Option<SmallVec<[(SymId, TermId, TermId); 4]>> {
        let lane = id.lane();
        let (tag, data) = self.term_header(id);
        if tag != RawTag::VAL_TYPED_RECORD {
            return None;
        }
        let rt = |raw: u32| self.resolve_child_term(lane, raw);
        let rs = |raw: u32| self.resolve_child_sym(lane, raw);
        let len = self.read_term_extra_word(id, data, 0);
        let w = self.read_term_extra_exact(id, data, 1 + len * 3);
        let mut fields = SmallVec::with_capacity(len as usize);
        for i in 0..len as usize {
            fields.push((rs(w[1 + i * 3]), rt(w[2 + i * 3]), rt(w[3 + i * 3])));
        }
        Some(fields)
    }

    /// Decode any `TermId` (dynamic or mounted) into a lossless structured [`TermData`].
    pub fn view(&self, id: TermId) -> TermData {
        let lane = id.lane();
        let (tag, data) = self.term_header(id);
        let rt = |raw: u32| self.resolve_child_term(lane, raw);
        let rs = |raw: u32| self.resolve_child_sym(lane, raw);
        let rd = |raw: u32| self.resolve_child_decl(lane, raw);

        match tag {
            RawTag::PRIMITIVE => {
                TermData::Primitive(Primitive::from_fixed_id(data).expect("valid primitive id"))
            }
            RawTag::PRIMITIVE_BIT_VEC => TermData::Primitive(Primitive::BitVec(data)),
            RawTag::DOMAIN_MARKER => {
                TermData::DomainMarker(DomainMarker::from_u32(data).expect("valid domain marker"))
            }
            RawTag::OPTIONAL => TermData::Optional(rt(data)),
            RawTag::POINTER => TermData::Pointer(rt(data)),
            RawTag::LIFT => TermData::Lift(rt(data)),
            RawTag::COMPTIME_FUNCTION => TermData::ComptimeFunction(rt(data)),
            RawTag::UNSAFE_FUNCTION => TermData::UnsafeFunction(rt(data)),
            RawTag::PURE_FUNCTION => TermData::PureFunction(rt(data)),
            RawTag::ABI_FUNCTION => {
                let w = self.read_term_extra_exact(id, data, 2);
                let flags = w[0];
                let abi =
                    crate::AbiKind::from_u8((flags & 0xFF) as u8).unwrap_or(crate::AbiKind::C);
                let variadic = ((flags >> 8) & 1) != 0;
                TermData::AbiFunction {
                    abi,
                    variadic,
                    inner: rt(w[1]),
                }
            }
            RawTag::NF_FN_NO_COLLECTOR => TermData::NormalFormFunction {
                inner: rt(data),
                collector_index: None,
            },
            RawTag::NF_FN_COLLECTED => {
                let w = self.read_term_extra_exact(id, data, 2);
                TermData::NormalFormFunction {
                    inner: rt(w[0]),
                    collector_index: Some(w[1]),
                }
            }
            RawTag::NOMINAL_NULLARY => TermData::Nominal {
                decl: rd(data),
                args: SmallVec::new(),
            },
            RawTag::NOMINAL => {
                let len = self.read_term_extra_word(id, data, 1);
                let w = self.read_term_extra_exact(id, data, 2 + len);
                TermData::Nominal {
                    decl: rd(w[0]),
                    args: w[2..].iter().map(|&x| rt(x)).collect(),
                }
            }
            RawTag::TRAIT_OBJ_NULLARY => TermData::TraitObject {
                interface: rd(data),
                args: SmallVec::new(),
            },
            RawTag::TRAIT_OBJ => {
                let len = self.read_term_extra_word(id, data, 1);
                let w = self.read_term_extra_exact(id, data, 2 + len);
                TermData::TraitObject {
                    interface: rd(w[0]),
                    args: w[2..].iter().map(|&x| rt(x)).collect(),
                }
            }
            RawTag::REFINED_TRAIT => {
                let len = self.read_term_extra_word(id, data, 2);
                let w = self.read_term_extra_exact(id, data, 3 + len);
                TermData::RefinedTrait {
                    base: rt(w[0]),
                    interface: rd(w[1]),
                    args: w[3..].iter().map(|&x| rt(x)).collect(),
                }
            }
            RawTag::REFINED_CALLBACK => {
                let w = self.read_term_extra_exact(id, data, 2);
                TermData::RefinedCallback {
                    base: rt(w[0]),
                    guarantees: w[1] as u8,
                }
            }
            RawTag::NORMAL_FORM_TYPE | RawTag::NORMAL_FORM_VALUE | RawTag::NORMAL_FORM_RUNTIME => {
                let sort = match tag {
                    RawTag::NORMAL_FORM_TYPE => Sort::Type,
                    RawTag::NORMAL_FORM_VALUE => Sort::ComptimeValue,
                    _ => Sort::Runtime,
                };
                let len = self.read_term_extra_word(id, data, 1);
                let w = self.read_term_extra_exact(id, data, 2 + len);
                TermData::NormalForm {
                    head: rd(w[0]),
                    sort,
                    args: w[2..].iter().map(|&x| rt(x)).collect(),
                }
            }
            RawTag::FUNCTION => {
                let param_len = self.read_term_extra_word(id, data, 1);
                let sort_words = (param_len as usize).div_ceil(16) as u32;
                let w = self.read_term_extra_exact(id, data, 2 + param_len + sort_words);
                let result = rt(w[0]);
                let param_tys = &w[2..2 + param_len as usize];
                let packed = &w[2 + param_len as usize..];
                let mut params = SmallVec::with_capacity(param_len as usize);
                for i in 0..param_len as usize {
                    params.push(ParamSpec {
                        ty: rt(param_tys[i]),
                        sort: unpack_sort(packed, i),
                    });
                }
                TermData::Function { params, result }
            }
            RawTag::ERROR_RESULT => {
                let err_len = self.read_term_extra_word(id, data, 1);
                let w = self.read_term_extra_exact(id, data, 2 + err_len);
                TermData::ErrorResult {
                    result: rt(w[0]),
                    errors: w[2..].iter().map(|&x| rt(x)).collect(),
                }
            }
            RawTag::DEFERRED_ERROR_RESULT => {
                let w = self.read_term_extra_exact(id, data, 2);
                TermData::DeferredErrorResult {
                    errors: rt(w[0]),
                    result: rt(w[1]),
                }
            }
            RawTag::COMPUTATION => {
                let result = rt(self.read_term_extra_word(id, data, 0));
                let op_count = self.read_term_extra_word(id, data, 1);
                let mut effects = SmallVec::with_capacity(op_count as usize);
                let mut cursor = 2u32;
                for _ in 0..op_count {
                    let op_decl = rd(self.read_term_extra_word(id, data, cursor));
                    let layer = self.read_term_extra_word(id, data, cursor + 1);
                    let arg_len = self.read_term_extra_word(id, data, cursor + 2);
                    let mut args = SmallVec::with_capacity(arg_len as usize);
                    for j in 0..arg_len {
                        args.push(rt(self.read_term_extra_word(id, data, cursor + 3 + j)));
                    }
                    effects.push(EffectOp {
                        decl: op_decl,
                        args,
                        layer,
                    });
                    cursor += 3 + arg_len;
                }
                TermData::Computation { effects, result }
            }
            RawTag::CONTEXTUAL_CLOSURE => {
                let w = self.read_term_extra_exact(id, data, 2);
                TermData::ContextualClosure {
                    context: rt(w[0]),
                    signature: rt(w[1]),
                }
            }
            RawTag::CLOSURE => {
                let env_len = self.read_term_extra_word(id, data, 1);
                let w = self.read_term_extra_exact(id, data, 2 + env_len);
                TermData::Closure {
                    signature: rt(w[0]),
                    environment: w[2..].iter().map(|&x| rt(x)).collect(),
                }
            }
            RawTag::CLOSURE_CONTEXT_VALUE => {
                let len = self.read_term_extra_word(id, data, 0);
                let w = self.read_term_extra_exact(id, data, 1 + len);
                TermData::ClosureContextValue(w[1..].iter().map(|&x| rt(x)).collect())
            }
            RawTag::TUPLE => {
                let len = self.read_term_extra_word(id, data, 0);
                let w = self.read_term_extra_exact(id, data, 1 + len);
                TermData::Tuple(w[1..].iter().map(|&x| rt(x)).collect())
            }
            RawTag::RECORD => {
                let len = self.read_term_extra_word(id, data, 0);
                let w = self.read_term_extra_exact(id, data, 1 + len * 2);
                let mut fields = SmallVec::with_capacity(len as usize);
                for i in 0..len as usize {
                    fields.push((rs(w[1 + i * 2]), rt(w[2 + i * 2])));
                }
                TermData::Record(fields)
            }
            RawTag::FIELD_TYPE => {
                let w = self.read_term_extra_exact(id, data, 2);
                TermData::FieldType {
                    subject: rt(w[0]),
                    field: rt(w[1]),
                }
            }
            RawTag::VARIANT_FIELD_TYPE => {
                let w = self.read_term_extra_exact(id, data, 3);
                TermData::VariantFieldType {
                    subject: rt(w[0]),
                    variant: rt(w[1]),
                    field: rt(w[2]),
                }
            }
            RawTag::ASSOCIATED_TYPE => {
                let arg_len = self.read_term_extra_word(id, data, 3);
                let w = self.read_term_extra_exact(id, data, 4 + arg_len);
                TermData::AssociatedType {
                    interface: rd(w[0]),
                    member: rd(w[1]),
                    subject: rt(w[2]),
                    args: w[4..].iter().map(|&x| rt(x)).collect(),
                }
            }
            RawTag::ASSOCIATED_VALUE => {
                let arg_len = self.read_term_extra_word(id, data, 3);
                let w = self.read_term_extra_exact(id, data, 4 + arg_len);
                TermData::AssociatedValue {
                    interface: rd(w[0]),
                    member: rd(w[1]),
                    subject: rt(w[2]),
                    args: w[4..].iter().map(|&x| rt(x)).collect(),
                }
            }
            RawTag::ASSOCIATED_TYPE_CALL => {
                let arg_len = self.read_term_extra_word(id, data, 3);
                let call_len = self.read_term_extra_word(id, data, 4);
                let w = self.read_term_extra_exact(id, data, 5 + arg_len + call_len);
                let a_end = 5 + arg_len as usize;
                TermData::AssociatedTypeCall {
                    interface: rd(w[0]),
                    member: rd(w[1]),
                    subject: rt(w[2]),
                    args: w[5..a_end].iter().map(|&x| rt(x)).collect(),
                    call_args: w[a_end..].iter().map(|&x| rt(x)).collect(),
                }
            }
            RawTag::COMPTIME_CALL => {
                let ty_arg_len = self.read_term_extra_word(id, data, 2);
                let arg_len = self.read_term_extra_word(id, data, 3);
                let w = self.read_term_extra_exact(id, data, 4 + ty_arg_len + arg_len);
                let ta_end = 4 + ty_arg_len as usize;
                TermData::ComptimeCall {
                    decl: rd(w[0]),
                    ty: rt(w[1]),
                    type_args: w[4..ta_end].iter().map(|&x| rt(x)).collect(),
                    args: w[ta_end..].iter().map(|&x| rt(x)).collect(),
                }
            }
            RawTag::CODE_EXPR => {
                let ctx_len = self.read_term_extra_word(id, data, 1) & !CODE_EXPR_UNSAFE_BIT;
                let w = self.read_term_extra_exact(id, data, 2 + ctx_len * 2);
                let mut context = SmallVec::with_capacity(ctx_len as usize);
                for i in 0..ctx_len as usize {
                    context.push((rs(w[2 + i * 2]), rt(w[3 + i * 2])));
                }
                TermData::CodeExpr {
                    result: rt(w[0]),
                    context,
                }
            }
            RawTag::CODE_PATTERN => {
                let ctx_len = self.read_term_extra_word(id, data, 1);
                let w = self.read_term_extra_exact(id, data, 2 + ctx_len * 2);
                let mut context = SmallVec::with_capacity(ctx_len as usize);
                for i in 0..ctx_len as usize {
                    context.push((rs(w[2 + i * 2]), rt(w[3 + i * 2])));
                }
                TermData::CodePattern {
                    subject: rt(w[0]),
                    context,
                }
            }
            RawTag::HOLE => {
                let (index, sort) = unpack_hole(data);
                TermData::Hole { index, sort }
            }
            RawTag::BOUND => {
                let (depth, index, sort) = unpack_bound(data);
                TermData::Bound { depth, index, sort }
            }
            RawTag::BOUND_LARGE => {
                let w = self.read_term_extra_exact(id, data, 3);
                TermData::Bound {
                    depth: w[0],
                    index: w[1],
                    sort: Sort::from_u8(w[2] as u8).unwrap_or(Sort::Type),
                }
            }
            RawTag::RIGID_TYPE => TermData::Rigid {
                decl: rd(data),
                sort: Sort::Type,
            },
            RawTag::RIGID_VALUE => TermData::Rigid {
                decl: rd(data),
                sort: Sort::ComptimeValue,
            },
            RawTag::RIGID_RUNTIME => TermData::Rigid {
                decl: rd(data),
                sort: Sort::Runtime,
            },
            RawTag::RUNTIME_GLOBAL => TermData::RuntimeGlobal(GlobalRuntimeId(data)),
            RawTag::RUNTIME_FIELD => {
                let w = self.read_term_extra_exact(id, data, 2);
                TermData::RuntimeField {
                    base: rt(w[0]),
                    field_index: w[1],
                }
            }
            RawTag::TYPE_CORE => {
                let hole_len = self.read_term_extra_word(id, data, 1);
                let sort_words = (hole_len as usize).div_ceil(16) as u32;
                let w = self.read_term_extra_exact(id, data, 2 + hole_len + sort_words);
                let body = rt(w[0]);
                let hole_tys = &w[2..2 + hole_len as usize];
                let packed = &w[2 + hole_len as usize..];
                let mut holes = SmallVec::with_capacity(hole_len as usize);
                for i in 0..hole_len as usize {
                    holes.push(ParamSpec {
                        ty: rt(hole_tys[i]),
                        sort: unpack_sort(packed, i),
                    });
                }
                TermData::TypeCore { holes, body }
            }
            RawTag::VAL_UNIT => TermData::ValUnit,
            RawTag::VAL_BOOL => TermData::ValBool(data != 0),
            RawTag::VAL_CHAR => TermData::ValChar(char::from_u32(data).expect("valid char")),
            RawTag::VAL_FLOAT16 => TermData::ValFloat16(data as u16),
            RawTag::VAL_BFLOAT16 => TermData::ValBFloat16(data as u16),
            RawTag::VAL_FLOAT32 => TermData::ValFloat32(data),
            RawTag::VAL_FLOAT64 => {
                let w = self.read_term_extra_exact(id, data, 2);
                TermData::ValFloat64((w[0] as u64) | ((w[1] as u64) << 32))
            }
            RawTag::VAL_INT_I32 => TermData::ValInt(BigIntData::from_i128((data as i32) as i128)),
            RawTag::VAL_INT_BIG => {
                let sign_len = self.read_term_extra_word(id, data, 0);
                let negative = (sign_len & 0x8000_0000) != 0;
                let limb_len = sign_len & 0x7FFF_FFFF;
                let w = self.read_term_extra_exact(id, data, 1 + limb_len);
                TermData::ValInt(BigIntData {
                    negative,
                    limbs: SmallVec::from_slice(&w[1..]),
                })
            }
            RawTag::VAL_DECIMAL => {
                let flags_exp = self.read_term_extra_word(id, data, 1);
                let negative = (flags_exp & 0x8000_0000) != 0;
                let exp_negative = (flags_exp & 0x4000_0000) != 0;
                let exp_len = flags_exp & 0x3FFF_FFFF;
                let w = self.read_term_extra_exact(id, data, 2 + exp_len);
                TermData::ValDecimal(DecimalData {
                    digits: rs(w[0]),
                    negative,
                    exp_negative,
                    exp_limbs: SmallVec::from_slice(&w[2..]),
                })
            }
            RawTag::VAL_BIT_VEC => {
                let width = self.read_term_extra_word(id, data, 0);
                let word_len = (width as usize).div_ceil(32) as u32;
                let w = self.read_term_extra_exact(id, data, 1 + word_len);
                TermData::ValBitVec(BitVecData {
                    width,
                    words: SmallVec::from_slice(&w[1..]),
                })
            }
            RawTag::VAL_STRING => TermData::ValString(rs(data)),
            RawTag::VAL_SYMBOL => TermData::ValSymbol(rs(data)),
            RawTag::VAL_TUPLE => {
                let len = self.read_term_extra_word(id, data, 0);
                let w = self.read_term_extra_exact(id, data, 1 + len);
                TermData::ValTuple(w[1..].iter().map(|&x| rt(x)).collect())
            }
            RawTag::VAL_RECORD => {
                let len = self.read_term_extra_word(id, data, 0);
                let w = self.read_term_extra_exact(id, data, 1 + len * 2);
                let mut fields = SmallVec::with_capacity(len as usize);
                for i in 0..len as usize {
                    fields.push((rs(w[1 + i * 2]), rt(w[2 + i * 2])));
                }
                TermData::ValRecord(fields)
            }
            RawTag::VAL_TYPED_RECORD => {
                let len = self.read_term_extra_word(id, data, 0);
                let w = self.read_term_extra_exact(id, data, 1 + len * 3);
                let mut fields = SmallVec::with_capacity(len as usize);
                for i in 0..len as usize {
                    fields.push((rs(w[1 + i * 3]), rt(w[3 + i * 3])));
                }
                TermData::ValRecord(fields)
            }
            RawTag::VAL_BUILTIN_ATTR => {
                let w = self.read_term_extra_exact(id, data, 2);
                let aid = crate::builtin_ids::BuiltinAttrId::from_code(w[0])
                    .unwrap_or(crate::builtin_ids::BuiltinAttrId::HostIntrinsicScalar);
                TermData::ValBuiltinAttr {
                    id: aid,
                    payload: rt(w[1]),
                }
            }
            RawTag::VAL_NOMINAL => {
                let len = self.read_term_extra_word(id, data, 2);
                let w = self.read_term_extra_exact(id, data, 3 + len);
                TermData::ValNominal {
                    ty: rt(w[0]),
                    variant: if w[1] == u32::MAX { None } else { Some(w[1]) },
                    fields: w[3..].iter().map(|&x| rt(x)).collect(),
                }
            }
            RawTag::VAL_LIST_CONCAT => {
                let len = self.read_term_extra_word(id, data, 1);
                let w = self.read_term_extra_exact(id, data, 2 + len);
                TermData::ValListConcat {
                    ty: rt(w[0]),
                    parts: w[2..].iter().map(|&x| rt(x)).collect(),
                }
            }
            RawTag::VAL_OPT_NONE => TermData::ValOptional {
                ty: rt(data),
                value: None,
            },
            RawTag::VAL_OPT_SOME => {
                let w = self.read_term_extra_exact(id, data, 2);
                TermData::ValOptional {
                    ty: rt(w[0]),
                    value: Some(rt(w[1])),
                }
            }
            RawTag::VAL_ERR_SUCCESS => {
                let w = self.read_term_extra_exact(id, data, 2);
                TermData::ValError {
                    ty: rt(w[0]),
                    label: None,
                    value: rt(w[1]),
                }
            }
            RawTag::VAL_ERR_LABEL => {
                let w = self.read_term_extra_exact(id, data, 3);
                TermData::ValError {
                    ty: rt(w[0]),
                    label: Some(rt(w[1])),
                    value: rt(w[2]),
                }
            }
            RawTag::VAL_FN_NULLARY => TermData::ValFunction {
                decl: rd(data),
                args: SmallVec::new(),
            },
            RawTag::VAL_FN => {
                let len = self.read_term_extra_word(id, data, 1);
                let w = self.read_term_extra_exact(id, data, 2 + len);
                TermData::ValFunction {
                    decl: rd(w[0]),
                    args: w[2..].iter().map(|&x| rt(x)).collect(),
                }
            }
            RawTag::VAL_METHOD => {
                let iface_len = self.read_term_extra_word(id, data, 3);
                let method_len = self.read_term_extra_word(id, data, 4);
                let w = self.read_term_extra_exact(id, data, 5 + iface_len + method_len);
                let i_end = 5 + iface_len as usize;
                TermData::ValMethod {
                    interface: rd(w[0]),
                    member: rd(w[1]),
                    subject: rt(w[2]),
                    interface_args: w[5..i_end].iter().map(|&x| rt(x)).collect(),
                    method_args: w[i_end..].iter().map(|&x| rt(x)).collect(),
                }
            }
            RawTag::VAL_CLOSURE_SNAP => {
                let len = self.read_term_extra_word(id, data, 1);
                let w = self.read_term_extra_exact(id, data, 2 + len);
                TermData::ValClosureSnapshot {
                    factory: rd(w[0]),
                    args: w[2..].iter().map(|&x| rt(x)).collect(),
                }
            }
            RawTag::VAL_CLOSURE => {
                let cap_len = self.read_term_extra_word(id, data, 2);
                let w = self.read_term_extra_exact(id, data, 3 + cap_len);
                TermData::ValClosure {
                    ty: rt(w[0]),
                    body_sexpr: rs(w[1]),
                    captures: w[3..].iter().map(|&x| rt(x)).collect(),
                }
            }
            RawTag::VAL_STORE_HANDLE => {
                let w = self.read_term_extra_exact(id, data, 4);
                TermData::ValStoreHandle {
                    store: (w[0] as u64) | ((w[1] as u64) << 32),
                    index: (w[2] as u64) | ((w[3] as u64) << 32),
                }
            }
            other => panic!("unknown RawTag({}) in SemanticPool::view", other.0),
        }
    }

    /// The two words of a borrowed dynamic interface travel together.
    /// Further indirection (a pointer to such a view) is an ordinary pointer.
    pub fn borrowed_dyn_target(&self, ty: TermId) -> Option<TermId> {
        match self.view(ty) {
            TermData::Pointer(target)
                if matches!(self.view(target), TermData::TraitObject { .. }) =>
            {
                Some(target)
            }
            _ => None,
        }
    }

    // ── Deterministic Thread-Independent Structural Ordering ─────────────────

    /// Canonical, thread-independent, lane-independent total ordering over `TermId`s.
    /// Used to canonically sort `ErrorResult` rows regardless of interning order or thread ID.
    pub fn cmp_term(&self, a: TermId, b: TermId) -> CmpOrdering {
        if a == b {
            return CmpOrdering::Equal;
        }
        // Fast path: deterministic structural hash separates 99.99999999% of pairs in O(1).
        let ha = self.stable_hash(a);
        let hb = self.stable_hash(b);
        if ha != hb {
            return ha.cmp(&hb);
        }
        let ta = self.raw_tag(a);
        let tb = self.raw_tag(b);
        if ta != tb {
            return ta.cmp(&tb);
        }
        // Deterministic structural tie-breaker (only on 64-bit hash collision).
        let sa = format!("{}", crate::display::TermDisplay(self, a));
        let sb = format!("{}", crate::display::TermDisplay(self, b));
        sa.cmp(&sb)
    }

    /// Canonical, thread-independent total ordering over `EffectOp`s within this pool.
    pub fn cmp_effect_op(&self, a: &EffectOp, b: &EffectOp) -> CmpOrdering {
        if a.decl != b.decl {
            return a.decl.0.cmp(&b.decl.0);
        }
        let len_ord = a.args.len().cmp(&b.args.len());
        if len_ord != CmpOrdering::Equal {
            return len_ord;
        }
        for (&x, &y) in a.args.iter().zip(b.args.iter()) {
            let ord = self.cmp_term(x, y);
            if ord != CmpOrdering::Equal {
                return ord;
            }
        }
        a.layer.cmp(&b.layer)
    }

    /// Conservative, sound structural distinctness check between two interned terms.
    ///
    /// Returns `true` ONLY when `a` and `b` are provably distinct closed heads/values that can
    /// never become equal under substitution of symbolic binders/rigids/holes or comptime
    /// reduction. Returns `false` whenever either side is symbolic, reducible, or ambiguous.
    pub fn terms_provably_distinct(&self, a: TermId, b: TermId) -> bool {
        self.terms_provably_distinct_depth(a, b, 0)
    }

    fn terms_provably_distinct_depth(&self, a: TermId, b: TermId, depth: u8) -> bool {
        if a == b || depth >= 32 {
            return false;
        }
        // Closed disjoint constructor category (only for heads that cannot reduce to another head).
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum ClosedHead {
            Primitive,
            Optional,
            Pointer,
            ComptimeFn,
            UnsafeFn,
            PureFn,
            AbiFn,
            NfFn,
            Nominal,
            TraitObject,
            Function,
            ErrorResult,
            Computation,
            Closure,
            Tuple,
            Record,
            CodeExpr,
            CodePattern,
            ValUnit,
            ValBool,
            ValChar,
            ValFloat16,
            ValBFloat16,
            ValFloat32,
            ValFloat64,
            ValInt,
            ValDecimal,
            ValBitVec,
            ValString,
            ValSymbol,
            ValTuple,
            ValRecord,
            ValBuiltinAttr,
            ValNominal,
            ValOptional,
            ValError,
            ValFunction,
            ValMethod,
            RuntimeGlobal,
        }

        let head_of = |td: &TermData| -> Option<ClosedHead> {
            match td {
                TermData::Primitive(Primitive::Integer | Primitive::Float) => None,
                TermData::Primitive(_) => Some(ClosedHead::Primitive),
                TermData::Optional(_) => Some(ClosedHead::Optional),
                TermData::Pointer(_) => Some(ClosedHead::Pointer),
                TermData::ComptimeFunction(_) => Some(ClosedHead::ComptimeFn),
                TermData::UnsafeFunction(_) => Some(ClosedHead::UnsafeFn),
                TermData::PureFunction(_) => Some(ClosedHead::PureFn),
                TermData::AbiFunction { .. } => Some(ClosedHead::AbiFn),
                TermData::NormalFormFunction { .. } => Some(ClosedHead::NfFn),
                TermData::Nominal { .. } => Some(ClosedHead::Nominal),
                TermData::TraitObject { .. } => Some(ClosedHead::TraitObject),
                TermData::Function { .. } => Some(ClosedHead::Function),
                TermData::ErrorResult { errors, .. } if !errors.is_empty() => {
                    Some(ClosedHead::ErrorResult)
                }
                TermData::Computation { effects, .. } if !effects.is_empty() => {
                    Some(ClosedHead::Computation)
                }
                TermData::Closure { .. } => Some(ClosedHead::Closure),
                TermData::Tuple(_) => Some(ClosedHead::Tuple),
                TermData::Record(_) => Some(ClosedHead::Record),
                TermData::CodeExpr { .. } => Some(ClosedHead::CodeExpr),
                TermData::CodePattern { .. } => Some(ClosedHead::CodePattern),
                TermData::ValUnit => Some(ClosedHead::ValUnit),
                TermData::ValBool(_) => Some(ClosedHead::ValBool),
                TermData::ValChar(_) => Some(ClosedHead::ValChar),
                TermData::ValFloat16(_) => Some(ClosedHead::ValFloat16),
                TermData::ValBFloat16(_) => Some(ClosedHead::ValBFloat16),
                TermData::ValFloat32(_) => Some(ClosedHead::ValFloat32),
                TermData::ValFloat64(_) => Some(ClosedHead::ValFloat64),
                TermData::ValInt(_) => Some(ClosedHead::ValInt),
                TermData::ValDecimal(_) => Some(ClosedHead::ValDecimal),
                TermData::ValBitVec(_) => Some(ClosedHead::ValBitVec),
                TermData::ValString(_) => Some(ClosedHead::ValString),
                TermData::ValSymbol(_) => Some(ClosedHead::ValSymbol),
                TermData::ValTuple(_) => Some(ClosedHead::ValTuple),
                TermData::ValRecord(_) => Some(ClosedHead::ValRecord),
                TermData::ValBuiltinAttr { .. } => Some(ClosedHead::ValBuiltinAttr),
                TermData::ValNominal { .. } => Some(ClosedHead::ValNominal),
                TermData::ValOptional { .. } => Some(ClosedHead::ValOptional),
                TermData::ValError { .. } => Some(ClosedHead::ValError),
                TermData::ValFunction { .. } => Some(ClosedHead::ValFunction),
                TermData::ValMethod { .. } => Some(ClosedHead::ValMethod),
                TermData::RuntimeGlobal(_) => Some(ClosedHead::RuntimeGlobal),
                // Symbolic / open / reducible / normal-form heads are never assumed distinct.
                _ => None,
            }
        };

        let va = self.view(a);
        let vb = self.view(b);
        let (Some(ha), Some(hb)) = (head_of(&va), head_of(&vb)) else {
            return false;
        };
        if ha != hb {
            // Do not assert `Primitive::Void` distinct from empty `Tuple([])` conservatively.
            if matches!(
                (&va, &vb),
                (TermData::Primitive(Primitive::Void), TermData::Tuple(es))
                | (TermData::Tuple(es), TermData::Primitive(Primitive::Void))
                    if es.is_empty()
            ) {
                return false;
            }
            return true;
        }

        match (va, vb) {
            (TermData::Primitive(p1), TermData::Primitive(p2)) => p1 != p2,
            (TermData::Optional(x), TermData::Optional(y))
            | (TermData::Pointer(x), TermData::Pointer(y))
            | (TermData::ComptimeFunction(x), TermData::ComptimeFunction(y))
            | (TermData::UnsafeFunction(x), TermData::UnsafeFunction(y))
            | (TermData::PureFunction(x), TermData::PureFunction(y)) => {
                self.terms_provably_distinct_depth(x, y, depth + 1)
            }
            (
                TermData::AbiFunction {
                    abi: a1,
                    variadic: v1,
                    inner: i1,
                },
                TermData::AbiFunction {
                    abi: a2,
                    variadic: v2,
                    inner: i2,
                },
            ) => a1 != a2 || v1 != v2 || self.terms_provably_distinct_depth(i1, i2, depth + 1),
            (
                TermData::NormalFormFunction {
                    inner: i1,
                    collector_index: c1,
                },
                TermData::NormalFormFunction {
                    inner: i2,
                    collector_index: c2,
                },
            ) => c1 != c2 || self.terms_provably_distinct_depth(i1, i2, depth + 1),
            (
                TermData::Nominal { decl: d1, args: a1 },
                TermData::Nominal { decl: d2, args: a2 },
            ) => {
                d1 != d2
                    || a1.len() != a2.len()
                    || a1
                        .iter()
                        .zip(a2.iter())
                        .any(|(&x, &y)| self.terms_provably_distinct_depth(x, y, depth + 1))
            }
            (
                TermData::TraitObject {
                    interface: i1,
                    args: a1,
                },
                TermData::TraitObject {
                    interface: i2,
                    args: a2,
                },
            ) => {
                i1 != i2
                    || a1.len() != a2.len()
                    || a1
                        .iter()
                        .zip(a2.iter())
                        .any(|(&x, &y)| self.terms_provably_distinct_depth(x, y, depth + 1))
            }
            (
                TermData::Function {
                    params: p1,
                    result: r1,
                },
                TermData::Function {
                    params: p2,
                    result: r2,
                },
            ) => {
                p1.len() != p2.len()
                    || p1.iter().zip(p2.iter()).any(|(x, y)| {
                        x.sort != y.sort
                            || self.terms_provably_distinct_depth(x.ty, y.ty, depth + 1)
                    })
                    || self.terms_provably_distinct_depth(r1, r2, depth + 1)
            }
            (TermData::Tuple(xs), TermData::Tuple(ys))
            | (TermData::ValTuple(xs), TermData::ValTuple(ys)) => {
                xs.len() != ys.len()
                    || xs
                        .iter()
                        .zip(ys.iter())
                        .any(|(&x, &y)| self.terms_provably_distinct_depth(x, y, depth + 1))
            }
            (
                TermData::ErrorResult {
                    errors: e1,
                    result: r1,
                },
                TermData::ErrorResult {
                    errors: e2,
                    result: r2,
                },
            ) => {
                let closed_r1 =
                    head_of(&self.view(r1)).is_some_and(|h| h != ClosedHead::ErrorResult);
                let closed_r2 =
                    head_of(&self.view(r2)).is_some_and(|h| h != ClosedHead::ErrorResult);
                if closed_r1 && closed_r2 {
                    if self.terms_provably_distinct_depth(r1, r2, depth + 1) {
                        return true;
                    }
                    let absent_l = e1.iter().any(|&x| {
                        e2.iter()
                            .all(|&y| self.terms_provably_distinct_depth(x, y, depth + 1))
                    });
                    let absent_r = e2.iter().any(|&y| {
                        e1.iter()
                            .all(|&x| self.terms_provably_distinct_depth(x, y, depth + 1))
                    });
                    absent_l || absent_r
                } else {
                    false
                }
            }
            (
                TermData::Computation {
                    effects: ef1,
                    result: r1,
                },
                TermData::Computation {
                    effects: ef2,
                    result: r2,
                },
            ) => {
                let closed_r1 =
                    head_of(&self.view(r1)).is_some_and(|h| h != ClosedHead::Computation);
                let closed_r2 =
                    head_of(&self.view(r2)).is_some_and(|h| h != ClosedHead::Computation);
                if closed_r1 && closed_r2 {
                    if self.terms_provably_distinct_depth(r1, r2, depth + 1) {
                        return true;
                    }
                    // Compute sound `[min, max]` post-substitution multiplicity bounds per `DeclId`.
                    let decl_bounds = |ops: &[EffectOp], decl: DeclId| -> (usize, usize) {
                        let matching: SmallVec<[&EffectOp; 8]> =
                            ops.iter().filter(|o| o.decl == decl).collect();
                        let max_mult = matching.len();
                        if max_mult == 0 {
                            return (0, 0);
                        }
                        let mut seen_layers: SmallVec<[u32; 8]> = SmallVec::new();
                        let mut min_mult = 0usize;
                        for op in &matching {
                            if !seen_layers.contains(&op.layer) {
                                seen_layers.push(op.layer);
                                let at_layer: SmallVec<[&EffectOp; 4]> = matching
                                    .iter()
                                    .copied()
                                    .filter(|o| o.layer == op.layer)
                                    .collect();
                                let all_distinct = at_layer.iter().enumerate().all(|(i, a)| {
                                    at_layer[i + 1..].iter().all(|b| {
                                        self.effect_ops_provably_distinct_depth(a, b, depth + 1)
                                    })
                                });
                                min_mult += if all_distinct { at_layer.len() } else { 1 };
                            }
                        }
                        (min_mult, max_mult)
                    };
                    for op in ef1.iter().chain(ef2.iter()) {
                        let (min1, max1) = decl_bounds(&ef1, op.decl);
                        let (min2, max2) = decl_bounds(&ef2, op.decl);
                        if min1 > max2 || min2 > max1 {
                            return true;
                        }
                    }
                    let absent_l = ef1.iter().any(|x| {
                        ef2.iter()
                            .all(|y| self.effect_ops_provably_distinct_depth(x, y, depth + 1))
                    });
                    let absent_r = ef2.iter().any(|y| {
                        ef1.iter()
                            .all(|x| self.effect_ops_provably_distinct_depth(x, y, depth + 1))
                    });
                    absent_l || absent_r
                } else {
                    false
                }
            }
            (TermData::ValUnit, TermData::ValUnit) => false,
            (TermData::ValBool(x), TermData::ValBool(y)) => x != y,
            (TermData::ValChar(x), TermData::ValChar(y)) => x != y,
            (TermData::ValFloat16(x), TermData::ValFloat16(y)) => x != y,
            (TermData::ValBFloat16(x), TermData::ValBFloat16(y)) => x != y,
            (TermData::ValFloat32(x), TermData::ValFloat32(y)) => x != y,
            (TermData::ValFloat64(x), TermData::ValFloat64(y)) => x != y,
            (TermData::ValInt(x), TermData::ValInt(y)) => x != y,
            (TermData::ValDecimal(x), TermData::ValDecimal(y)) => x != y,
            (TermData::ValBitVec(x), TermData::ValBitVec(y)) => x != y,
            (TermData::ValString(x), TermData::ValString(y)) => x != y,
            (TermData::ValSymbol(x), TermData::ValSymbol(y)) => x != y,
            (TermData::RuntimeGlobal(x), TermData::RuntimeGlobal(y)) => x != y,
            (
                TermData::ValNominal {
                    ty: t1,
                    variant: v1,
                    fields: f1,
                },
                TermData::ValNominal {
                    ty: t2,
                    variant: v2,
                    fields: f2,
                },
            ) => {
                v1 != v2
                    || f1.len() != f2.len()
                    || self.terms_provably_distinct_depth(t1, t2, depth + 1)
                    || f1
                        .iter()
                        .zip(f2.iter())
                        .any(|(&x, &y)| self.terms_provably_distinct_depth(x, y, depth + 1))
            }
            (
                TermData::ValFunction { decl: d1, args: a1 },
                TermData::ValFunction { decl: d2, args: a2 },
            ) => {
                d1 != d2
                    || a1.len() != a2.len()
                    || a1
                        .iter()
                        .zip(a2.iter())
                        .any(|(&x, &y)| self.terms_provably_distinct_depth(x, y, depth + 1))
            }
            _ => false,
        }
    }

    /// Returns `true` iff two algebraic effect operation instances are provably distinct and
    /// therefore safe to commute in a closed effect row without changing scoped-label semantics.
    pub fn effect_ops_provably_distinct(&self, a: &EffectOp, b: &EffectOp) -> bool {
        self.effect_ops_provably_distinct_depth(a, b, 0)
    }

    fn effect_ops_provably_distinct_depth(&self, a: &EffectOp, b: &EffectOp, depth: u8) -> bool {
        if a.decl != b.decl || a.args.len() != b.args.len() {
            return true;
        }
        a.args
            .iter()
            .zip(b.args.iter())
            .any(|(&x, &y)| self.terms_provably_distinct_depth(x, y, depth + 1))
    }

    // ── TermId Interning (Pre-interned Fast Path + Canonicalization + Shards) ─

    /// Intern a [`TermKey`] into the pool with full canonicalization and lock-free read
    /// fast path. Returns the globally unique [`TermId`].
    pub fn intern_term(&self, tid: ThreadId, key: &TermKey<'_>) -> TermId {
        // 1. O(1) zero-hash pre-interned fast paths + canonical reductions.
        match *key {
            TermKey::Primitive(p) => {
                if let Some(id) = p.preinterned_term_id() {
                    return id;
                }
                let (tag, data) = match p {
                    Primitive::BitVec(w) => (RawTag::PRIMITIVE_BIT_VEC, w),
                    Primitive::SizedInt { signed, width } => {
                        let prim =
                            Primitive::fixed_integer(signed, width).expect("valid integer width");
                        if let Some(id) = prim.preinterned_term_id() {
                            return id;
                        }
                        (RawTag::PRIMITIVE, prim.fixed_id().unwrap())
                    }
                    _ => unreachable!(),
                };
                let hash = self.hash_inline_term(tag, data);
                return self.intern_encoded(tid, tag, data, &[], hash);
            }
            TermKey::DomainMarker(m) => return m.preinterned_term_id(),
            TermKey::ValUnit => return TermId::VAL_UNIT,
            TermKey::ValBool(false) => return TermId::VAL_FALSE,
            TermKey::ValBool(true) => return TermId::VAL_TRUE,
            TermKey::ValIntI32(0) => return TermId::VAL_INT_0,
            TermKey::ValIntI32(1) => return TermId::VAL_INT_1,
            TermKey::ValIntI32(-1) => return TermId::VAL_INT_NEG1,
            TermKey::ValString(SymId::EMPTY) => return TermId::VAL_EMPTY_STR,
            TermKey::ValTuple([]) => return TermId::VAL_EMPTY_TUPLE,
            TermKey::ClosureContextValue([]) => return TermId::VAL_EMPTY_CLOSURE_CTX,
            TermKey::Tuple([]) => return TermId::TY_EMPTY_TUPLE,
            TermKey::Pointer(TermId::U8) => return TermId::TY_PTR_U8,
            TermKey::Pointer(TermId::VOID) => return TermId::TY_PTR_VOID,
            TermKey::Optional(TermId::USIZE) => return TermId::TY_OPT_USIZE,
            TermKey::Optional(TermId::BOOL) => return TermId::TY_OPT_BOOL,
            TermKey::Optional(TermId::U8) => return TermId::TY_OPT_U8,

            // Canonical reductions required by spec §4.1:
            TermKey::ErrorResult { errors, result } => {
                return self.intern_error_result_canonical(tid, errors, result);
            }
            TermKey::DeferredErrorResult { errors, result } => {
                return self.intern_deferred_error_result_canonical(tid, errors, result);
            }
            TermKey::Computation { effects, result } => {
                return self.intern_computation_canonical(tid, effects, result);
            }
            TermKey::ContextualClosure { context, signature } => {
                if context == TermId::VAL_EMPTY_CLOSURE_CTX {
                    return signature;
                }
            }
            TermKey::RefinedCallback {
                mut base,
                mut guarantees,
            } => {
                while let TermData::RefinedCallback {
                    base: inner,
                    guarantees: g,
                } = self.view(base)
                {
                    base = inner;
                    guarantees |= g;
                }
                if guarantees == 0 {
                    return base;
                }
                let mut extra = SmallVec::<[u32; 16]>::new();
                let mut h = StableHasher::new(domains::TERM);
                let (tag, data) = self.encode_term_key(
                    &TermKey::RefinedCallback { base, guarantees },
                    &mut extra,
                    &mut h,
                );
                return self.intern_encoded(tid, tag, data, &extra, h.finish());
            }
            TermKey::FieldType { subject, field } => {
                if self.raw_tag(subject) == RawTag::RECORD
                    && self.raw_tag(field) == RawTag::VAL_SYMBOL
                {
                    if let (TermData::Record(fields), TermData::ValSymbol(sym)) =
                        (self.view(subject), self.view(field))
                    {
                        if let Some((_, ty)) = fields.iter().find(|(name, _)| *name == sym) {
                            return *ty;
                        }
                    }
                }
            }
            TermKey::ValListConcat { ty, parts } if ty != TermId::ANY_TYPE => {
                // An untyped list literal (`ty == ANY_TYPE`, e.g. `[E]` substituted into
                // `As ++ Bs` of type `List<Type>`) can never be a single element of a
                // list whose element type is a concrete non-`Any` primitive (like `Type`,
                // `Symbol`, `Integer`), so flatten it alongside same-typed sub-lists.
                let flatten_untyped = match self.view(ty) {
                    TermData::NormalForm { args, .. } if args.len() == 1 => {
                        matches!(
                            self.view(args[0]),
                            TermData::Primitive(p) if p != crate::Primitive::Object
                        )
                    }
                    _ => false,
                };
                let needs_flatten = parts.iter().any(|&p| {
                    matches!(
                        self.view(p),
                        TermData::ValListConcat { ty: p_ty, .. }
                            if p_ty == ty || (flatten_untyped && p_ty == TermId::ANY_TYPE)
                    )
                });
                if needs_flatten {
                    let mut flat: SmallVec<[TermId; 8]> = SmallVec::with_capacity(parts.len());
                    fn flatten_same_ty(
                        pool: &SemanticPool,
                        list_ty: TermId,
                        flatten_untyped: bool,
                        items: &[TermId],
                        out: &mut SmallVec<[TermId; 8]>,
                        depth: u32,
                    ) {
                        for &p in items {
                            if depth < 16
                                && let TermData::ValListConcat {
                                    ty: p_ty,
                                    parts: sub,
                                } = pool.view(p)
                                && (p_ty == list_ty
                                    || (flatten_untyped && p_ty == TermId::ANY_TYPE))
                            {
                                flatten_same_ty(
                                    pool,
                                    list_ty,
                                    flatten_untyped,
                                    &sub,
                                    out,
                                    depth + 1,
                                );
                            } else {
                                out.push(p);
                            }
                        }
                    }
                    flatten_same_ty(self, ty, flatten_untyped, parts, &mut flat, 0);
                    let mut extra: SmallVec<[u32; 16]> = SmallVec::new();
                    let mut h = StableHasher::new(domains::TERM);
                    let (tag, inline_data) = self.encode_term_key(
                        &TermKey::ValListConcat { ty, parts: &flat },
                        &mut extra,
                        &mut h,
                    );
                    return self.intern_encoded(tid, tag, inline_data, &extra, h.finish());
                }
            }
            TermKey::ValIntBig { negative, limbs } => {
                let trimmed = trim_zero_limbs(limbs);
                let tmp = BigIntData {
                    negative: negative && !trimmed.is_empty(),
                    limbs: SmallVec::from_slice(trimmed),
                };
                if let Some(small) = tmp.to_i32() {
                    return self.intern_term(tid, &TermKey::ValIntI32(small));
                }
            }
            _ => {}
        }

        // 2. Encode key to (RawTag, inline_data, extra_words, deterministic_hash).
        let mut extra: SmallVec<[u32; 16]> = SmallVec::new();
        let mut h = StableHasher::new(domains::TERM);
        let (tag, inline_data) = self.encode_term_key(key, &mut extra, &mut h);
        let full_hash = h.finish();

        self.intern_encoded(tid, tag, inline_data, &extra, full_hash)
    }

    fn intern_error_result_canonical(
        &self,
        tid: ThreadId,
        errors: &[TermId],
        mut result: TermId,
    ) -> TermId {
        let mut flat: SmallVec<[TermId; 8]> = SmallVec::with_capacity(errors.len());
        fn push_err_items(
            pool: &SemanticPool,
            items: &[TermId],
            out: &mut SmallVec<[TermId; 8]>,
            depth: u32,
        ) {
            for &e in items {
                if depth < 16
                    && let TermData::ValListConcat { parts, .. } = pool.view(e)
                {
                    push_err_items(pool, &parts, out, depth + 1);
                } else {
                    out.push(e);
                }
            }
        }
        push_err_items(self, errors, &mut flat, 0);
        while self.raw_tag(result) == RawTag::ERROR_RESULT {
            if let TermData::ErrorResult {
                errors: inner_errs,
                result: inner_res,
            } = self.view(result)
            {
                push_err_items(self, &inner_errs, &mut flat, 0);
                result = inner_res;
            } else {
                break;
            }
        }
        if flat.is_empty() {
            return result;
        }
        flat.sort_by(|&a, &b| self.cmp_term(a, b));
        flat.dedup();
        if flat.is_empty() {
            return result;
        }

        let mut extra: SmallVec<[u32; 16]> = SmallVec::with_capacity(2 + flat.len());
        extra.push(result.0);
        extra.push(flat.len() as u32);
        let mut h = StableHasher::new(domains::TERM);
        h.write_u8(RawTag::ERROR_RESULT.0);
        h.write_u64(self.stable_hash(result));
        h.write_u32(flat.len() as u32);
        for &e in &flat {
            extra.push(e.0);
            h.write_u64(self.stable_hash(e));
        }
        self.intern_encoded(tid, RawTag::ERROR_RESULT, 0, &extra, h.finish())
    }

    fn intern_deferred_error_result_canonical(
        &self,
        tid: ThreadId,
        errors: TermId,
        mut result: TermId,
    ) -> TermId {
        if let TermData::ValListConcat { parts, .. } = self.view(errors) {
            return self.intern_error_result_canonical(tid, &parts, result);
        }
        // Lift known outer `ErrorResult` layers above `DeferredErrorResult`.
        let mut lifted: SmallVec<[TermId; 4]> = SmallVec::new();
        while self.raw_tag(result) == RawTag::ERROR_RESULT {
            if let TermData::ErrorResult {
                errors: inner_errs,
                result: inner_res,
            } = self.view(result)
            {
                lifted.extend_from_slice(&inner_errs);
                result = inner_res;
            } else {
                break;
            }
        }

        let mut extra: SmallVec<[u32; 16]> = SmallVec::with_capacity(2);
        extra.push(errors.0);
        extra.push(result.0);
        let mut h = StableHasher::new(domains::TERM);
        h.write_u8(RawTag::DEFERRED_ERROR_RESULT.0);
        h.write_u64(self.stable_hash(errors));
        h.write_u64(self.stable_hash(result));
        let deferred =
            self.intern_encoded(tid, RawTag::DEFERRED_ERROR_RESULT, 0, &extra, h.finish());
        if lifted.is_empty() {
            deferred
        } else {
            self.intern_error_result_canonical(tid, &lifted, deferred)
        }
    }

    /// Intern a computation with explicit per-operation layer tags (preserving `#ask<T> #ask<U> A`
    /// distinct from `#[ask<T>, ask<U>] A` across substitution and serialization).
    pub fn intern_computation_layered(
        &self,
        tid: ThreadId,
        effects: &[(crate::term::EffectOpRef<'_>, u32)],
        result: TermId,
    ) -> TermId {
        let mut ops: SmallVec<[EffectOp; 8]> = SmallVec::with_capacity(effects.len());
        for &(op, layer) in effects {
            ops.push(EffectOp {
                decl: op.decl,
                args: SmallVec::from_slice(op.args),
                layer,
            });
        }
        self.intern_computation_ops_canonical(tid, ops, result)
    }

    /// Rebuild a computation after argument substitution.
    ///
    /// Per Proposal 0017 §3:
    /// - Independent single-layer demands (`#[ask<T>, ask<U>] A`, both at `layer = 0`) share
    ///   the nearest entry when `U = T` (`#[ask<T>] A`).
    /// - Explicitly stacked layers (`#ask<T> #ask<U> A`, at `layer = 0` and `layer = 1`)
    ///   retain two layers even after `U = T` (`#ask<T> #ask<T> A`).
    /// - When two stacked ops become provably distinct (`T = i32, U = bool`), layer compression
    ///   restores the independent op to `layer = 0`.
    pub fn instantiate_effect_row(
        &self,
        tid: ThreadId,
        source: &[EffectOp],
        mapped: &[EffectOp],
        result: TermId,
    ) -> TermId {
        assert_eq!(source.len(), mapped.len());
        let mut joined: SmallVec<[EffectOp; 8]> = SmallVec::with_capacity(mapped.len());
        for (idx, op) in mapped.iter().enumerate() {
            debug_assert_eq!(op.decl, source[idx].decl);
            let layer = source[idx].layer;
            if !joined
                .iter()
                .any(|prev| prev.decl == op.decl && prev.args == op.args && prev.layer == layer)
            {
                joined.push(EffectOp {
                    decl: op.decl,
                    args: op.args.clone(),
                    layer,
                });
            }
        }
        self.intern_computation_ops_canonical(tid, joined, result)
    }

    #[inline]
    pub fn callback_base(&self, mut term: TermId) -> TermId {
        while let TermData::RefinedCallback { base, .. } = self.view(term) {
            term = base;
        }
        term
    }

    #[inline]
    pub fn callback_guarantees(&self, mut term: TermId) -> u8 {
        let mut bits = 0u8;
        while let TermData::RefinedCallback { base, guarantees } = self.view(term) {
            bits |= guarantees;
            term = base;
        }
        bits
    }

    #[inline]
    pub fn has_callback_guarantee(&self, term: TermId, required: u8) -> bool {
        (self.callback_guarantees(term) & required) == required
    }

    /// Canonicalize an algebraic effect `Computation` row per `docs/type/rows.md`,
    /// `docs/type/qualified-types/effect-type.md`, and Proposal 0017 §3:
    /// - Eliminate empty effect qualifiers (`#[] T == T`).
    /// - Flatten adjacent `Computation` prefixes (`#ε (#δ A) ≡ #(ε · δ) A`) while preserving
    ///   explicit layer separation across non-provably-distinct labels (`#ask<T> #ask<U> A`
    ///   keeps `layer = 0, 1`, whereas single-layer `#[ask<T>, ask<U>] A` keeps `layer = 0, 0`).
    /// - Compute the unique lexicographically smallest topological sort of the dependence DAG
    ///   (provably distinct operations commute; non-distinct operations preserve relative order).
    fn intern_computation_canonical(
        &self,
        tid: ThreadId,
        effects: &[crate::term::EffectOpRef<'_>],
        result: TermId,
    ) -> TermId {
        let mut outer: SmallVec<[EffectOp; 8]> = SmallVec::with_capacity(effects.len());
        for op in effects {
            let mut layer = 0u32;
            while outer.iter().any(|prev| {
                prev.decl == op.decl && prev.args.as_slice() == op.args && prev.layer == layer
            }) {
                layer += 1;
            }
            outer.push(EffectOp {
                decl: op.decl,
                args: SmallVec::from_slice(op.args),
                layer,
            });
        }
        self.intern_computation_ops_canonical(tid, outer, result)
    }

    fn intern_computation_ops_canonical(
        &self,
        tid: ThreadId,
        mut flat: SmallVec<[EffectOp; 8]>,
        mut result: TermId,
    ) -> TermId {
        while self.raw_tag(result) == RawTag::COMPUTATION {
            if let TermData::Computation {
                effects: inner_effects,
                result: inner_res,
            } = self.view(result)
            {
                let prefix_len = flat.len();
                for inner_op in inner_effects {
                    let shift = flat[..prefix_len]
                        .iter()
                        .filter(|o| !self.effect_ops_provably_distinct(o, &inner_op))
                        .map(|o| o.layer + 1)
                        .max()
                        .unwrap_or(0);
                    flat.push(EffectOp {
                        decl: inner_op.decl,
                        args: inner_op.args,
                        layer: inner_op.layer + shift,
                    });
                }
                result = inner_res;
            } else {
                break;
            }
        }
        if flat.is_empty() {
            return result;
        }

        // Compress layer indices relative to earlier non-provably-distinct ops so that
        // ops which became provably distinct after substitution normalize back to `layer = 0`.
        let raw_layers: SmallVec<[u32; 8]> = flat.iter().map(|op| op.layer).collect();
        for i in 0..flat.len() {
            if raw_layers[i] == 0 {
                flat[i].layer = 0;
                continue;
            }
            let mut compressed = 0u32;
            for j in 0..i {
                if raw_layers[j] < raw_layers[i]
                    && !self.effect_ops_provably_distinct(&flat[j], &flat[i])
                {
                    compressed = compressed.max(flat[j].layer + 1);
                }
            }
            flat[i].layer = compressed;
        }

        let ordered: SmallVec<[EffectOp; 8]> = if flat.len() <= 1 {
            flat
        } else {
            let n = flat.len();
            let mut in_degree: SmallVec<[u32; 8]> = smallvec::smallvec![0; n];
            let mut adj: Vec<SmallVec<[u32; 4]>> = vec![SmallVec::new(); n];
            for i in 0..n {
                for j in (i + 1)..n {
                    if !self.effect_ops_provably_distinct(&flat[i], &flat[j]) {
                        adj[i].push(j as u32);
                        in_degree[j] += 1;
                    }
                }
            }
            let mut picked: SmallVec<[bool; 8]> = smallvec::smallvec![false; n];
            let mut order: SmallVec<[usize; 8]> = SmallVec::with_capacity(n);
            for _ in 0..n {
                let mut best: Option<usize> = None;
                for i in 0..n {
                    if picked[i] || in_degree[i] != 0 {
                        continue;
                    }
                    let is_better = match best {
                        None => true,
                        Some(b) => self.cmp_effect_op(&flat[i], &flat[b]) == CmpOrdering::Less,
                    };
                    if is_better {
                        best = Some(i);
                    }
                }
                let idx = best.expect("effect dependence graph is a strict DAG");
                picked[idx] = true;
                order.push(idx);
                for &nxt in &adj[idx] {
                    in_degree[nxt as usize] -= 1;
                }
            }
            order.into_iter().map(|i| flat[i].clone()).collect()
        };

        let mut extra: SmallVec<[u32; 16]> = SmallVec::with_capacity(2 + ordered.len() * 3);
        let mut h = StableHasher::new(domains::TERM);
        h.write_u8(RawTag::COMPUTATION.0);
        h.write_u64(self.stable_hash(result));
        h.write_u32(ordered.len() as u32);
        extra.push(result.0);
        extra.push(ordered.len() as u32);
        for op in &ordered {
            extra.push(op.decl.0);
            extra.push(op.layer);
            extra.push(op.args.len() as u32);
            h.write_u32(op.decl.0);
            h.write_u32(op.layer);
            h.write_u32(op.args.len() as u32);
            for &a in &op.args {
                extra.push(a.0);
                h.write_u64(self.stable_hash(a));
            }
        }
        self.intern_encoded(tid, RawTag::COMPUTATION, 0, &extra, h.finish())
    }

    fn encode_term_key(
        &self,
        key: &TermKey<'_>,
        extra: &mut SmallVec<[u32; 16]>,
        h: &mut StableHasher,
    ) -> (RawTag, u32) {
        match *key {
            TermKey::Primitive(Primitive::BitVec(w)) => {
                h.write_u8(RawTag::PRIMITIVE_BIT_VEC.0);
                h.write_u32(w);
                (RawTag::PRIMITIVE_BIT_VEC, w)
            }
            TermKey::Primitive(p) => {
                let id = p.fixed_id().expect("fixed primitive");
                h.write_u8(RawTag::PRIMITIVE.0);
                h.write_u32(id);
                (RawTag::PRIMITIVE, id)
            }
            TermKey::DomainMarker(m) => {
                let id = m as u32;
                h.write_u8(RawTag::DOMAIN_MARKER.0);
                h.write_u32(id);
                (RawTag::DOMAIN_MARKER, id)
            }
            TermKey::Optional(inner) => {
                h.write_u8(RawTag::OPTIONAL.0);
                h.write_u64(self.stable_hash(inner));
                (RawTag::OPTIONAL, inner.0)
            }
            TermKey::Pointer(inner) => {
                h.write_u8(RawTag::POINTER.0);
                h.write_u64(self.stable_hash(inner));
                (RawTag::POINTER, inner.0)
            }
            TermKey::Lift(inner) => {
                h.write_u8(RawTag::LIFT.0);
                h.write_u64(self.stable_hash(inner));
                (RawTag::LIFT, inner.0)
            }
            TermKey::ComptimeFunction(inner) => {
                h.write_u8(RawTag::COMPTIME_FUNCTION.0);
                h.write_u64(self.stable_hash(inner));
                (RawTag::COMPTIME_FUNCTION, inner.0)
            }
            TermKey::UnsafeFunction(inner) => {
                h.write_u8(RawTag::UNSAFE_FUNCTION.0);
                h.write_u64(self.stable_hash(inner));
                (RawTag::UNSAFE_FUNCTION, inner.0)
            }
            TermKey::PureFunction(inner) => {
                h.write_u8(RawTag::PURE_FUNCTION.0);
                h.write_u64(self.stable_hash(inner));
                (RawTag::PURE_FUNCTION, inner.0)
            }
            TermKey::AbiFunction {
                abi,
                variadic,
                inner,
            } => {
                let flags = (abi as u32) | ((variadic as u32) << 8);
                h.write_u8(RawTag::ABI_FUNCTION.0);
                h.write_u32(flags);
                h.write_u64(self.stable_hash(inner));
                extra.push(flags);
                extra.push(inner.0);
                (RawTag::ABI_FUNCTION, 0)
            }
            TermKey::NormalFormFunction {
                inner,
                collector_index: None,
            } => {
                h.write_u8(RawTag::NF_FN_NO_COLLECTOR.0);
                h.write_u64(self.stable_hash(inner));
                (RawTag::NF_FN_NO_COLLECTOR, inner.0)
            }
            TermKey::NormalFormFunction {
                inner,
                collector_index: Some(cidx),
            } => {
                h.write_u8(RawTag::NF_FN_COLLECTED.0);
                h.write_u64(self.stable_hash(inner));
                h.write_u32(cidx);
                extra.push(inner.0);
                extra.push(cidx);
                (RawTag::NF_FN_COLLECTED, 0)
            }
            TermKey::Nominal { decl, args } if args.is_empty() => {
                h.write_u8(RawTag::NOMINAL_NULLARY.0);
                h.write_u32(decl.0);
                (RawTag::NOMINAL_NULLARY, decl.0)
            }
            TermKey::Nominal { decl, args } => {
                h.write_u8(RawTag::NOMINAL.0);
                h.write_u32(decl.0);
                h.write_u32(args.len() as u32);
                extra.push(decl.0);
                extra.push(args.len() as u32);
                for &a in args {
                    extra.push(a.0);
                    h.write_u64(self.stable_hash(a));
                }
                (RawTag::NOMINAL, 0)
            }
            TermKey::TraitObject { interface, args } if args.is_empty() => {
                h.write_u8(RawTag::TRAIT_OBJ_NULLARY.0);
                h.write_u32(interface.0);
                (RawTag::TRAIT_OBJ_NULLARY, interface.0)
            }
            TermKey::TraitObject { interface, args } => {
                h.write_u8(RawTag::TRAIT_OBJ.0);
                h.write_u32(interface.0);
                h.write_u32(args.len() as u32);
                extra.push(interface.0);
                extra.push(args.len() as u32);
                for &a in args {
                    extra.push(a.0);
                    h.write_u64(self.stable_hash(a));
                }
                (RawTag::TRAIT_OBJ, 0)
            }
            TermKey::RefinedTrait {
                base,
                interface,
                args,
            } => {
                h.write_u8(RawTag::REFINED_TRAIT.0);
                h.write_u64(self.stable_hash(base));
                h.write_u32(interface.0);
                h.write_u32(args.len() as u32);
                extra.push(base.0);
                extra.push(interface.0);
                extra.push(args.len() as u32);
                for &a in args {
                    extra.push(a.0);
                    h.write_u64(self.stable_hash(a));
                }
                (RawTag::REFINED_TRAIT, 0)
            }
            TermKey::RefinedCallback { base, guarantees } => {
                h.write_u8(RawTag::REFINED_CALLBACK.0);
                h.write_u64(self.stable_hash(base));
                h.write_u8(guarantees);
                extra.push(base.0);
                extra.push(guarantees as u32);
                (RawTag::REFINED_CALLBACK, 0)
            }
            TermKey::NormalForm { head, sort, args } => {
                let tag = match sort {
                    Sort::Type => RawTag::NORMAL_FORM_TYPE,
                    Sort::ComptimeValue => RawTag::NORMAL_FORM_VALUE,
                    Sort::Runtime => RawTag::NORMAL_FORM_RUNTIME,
                };
                h.write_u8(tag.0);
                h.write_u32(head.0);
                h.write_u32(args.len() as u32);
                extra.push(head.0);
                extra.push(args.len() as u32);
                for &a in args {
                    extra.push(a.0);
                    h.write_u64(self.stable_hash(a));
                }
                (tag, 0)
            }
            TermKey::Function { params, result } => {
                h.write_u8(RawTag::FUNCTION.0);
                h.write_u64(self.stable_hash(result));
                h.write_u32(params.len() as u32);
                extra.push(result.0);
                extra.push(params.len() as u32);
                for p in params {
                    extra.push(p.ty.0);
                    h.write_u64(self.stable_hash(p.ty));
                    h.write_u8(p.sort as u8);
                }
                pack_sorts(params, extra);
                (RawTag::FUNCTION, 0)
            }
            TermKey::Computation { .. } => {
                unreachable!("handled by canonicalization fast path")
            }
            TermKey::ContextualClosure { context, signature } => {
                h.write_u8(RawTag::CONTEXTUAL_CLOSURE.0);
                h.write_u64(self.stable_hash(context));
                h.write_u64(self.stable_hash(signature));
                extra.push(context.0);
                extra.push(signature.0);
                (RawTag::CONTEXTUAL_CLOSURE, 0)
            }
            TermKey::Closure {
                environment,
                signature,
            } => {
                h.write_u8(RawTag::CLOSURE.0);
                h.write_u64(self.stable_hash(signature));
                h.write_u32(environment.len() as u32);
                extra.push(signature.0);
                extra.push(environment.len() as u32);
                for &e in environment {
                    extra.push(e.0);
                    h.write_u64(self.stable_hash(e));
                }
                (RawTag::CLOSURE, 0)
            }
            TermKey::ClosureContextValue(tys) => {
                h.write_u8(RawTag::CLOSURE_CONTEXT_VALUE.0);
                h.write_u32(tys.len() as u32);
                extra.push(tys.len() as u32);
                for &t in tys {
                    extra.push(t.0);
                    h.write_u64(self.stable_hash(t));
                }
                (RawTag::CLOSURE_CONTEXT_VALUE, 0)
            }
            TermKey::Tuple(items) => {
                h.write_u8(RawTag::TUPLE.0);
                h.write_u32(items.len() as u32);
                extra.push(items.len() as u32);
                for &t in items {
                    extra.push(t.0);
                    h.write_u64(self.stable_hash(t));
                }
                (RawTag::TUPLE, 0)
            }
            TermKey::Record(fields) => {
                h.write_u8(RawTag::RECORD.0);
                h.write_u32(fields.len() as u32);
                extra.push(fields.len() as u32);
                for &(name, ty) in fields {
                    extra.push(name.0);
                    extra.push(ty.0);
                    h.write_u64(self.sym_hash(name));
                    h.write_u64(self.stable_hash(ty));
                }
                (RawTag::RECORD, 0)
            }
            TermKey::FieldType { subject, field } => {
                h.write_u8(RawTag::FIELD_TYPE.0);
                h.write_u64(self.stable_hash(subject));
                h.write_u64(self.stable_hash(field));
                extra.push(subject.0);
                extra.push(field.0);
                (RawTag::FIELD_TYPE, 0)
            }
            TermKey::VariantFieldType {
                subject,
                variant,
                field,
            } => {
                h.write_u8(RawTag::VARIANT_FIELD_TYPE.0);
                h.write_u64(self.stable_hash(subject));
                h.write_u64(self.stable_hash(variant));
                h.write_u64(self.stable_hash(field));
                extra.push(subject.0);
                extra.push(variant.0);
                extra.push(field.0);
                (RawTag::VARIANT_FIELD_TYPE, 0)
            }
            TermKey::AssociatedType {
                interface,
                member,
                subject,
                args,
            } => {
                h.write_u8(RawTag::ASSOCIATED_TYPE.0);
                h.write_u32(interface.0);
                h.write_u32(member.0);
                h.write_u64(self.stable_hash(subject));
                h.write_u32(args.len() as u32);
                extra.push(interface.0);
                extra.push(member.0);
                extra.push(subject.0);
                extra.push(args.len() as u32);
                for &a in args {
                    extra.push(a.0);
                    h.write_u64(self.stable_hash(a));
                }
                (RawTag::ASSOCIATED_TYPE, 0)
            }
            TermKey::AssociatedValue {
                interface,
                member,
                subject,
                args,
            } => {
                h.write_u8(RawTag::ASSOCIATED_VALUE.0);
                h.write_u32(interface.0);
                h.write_u32(member.0);
                h.write_u64(self.stable_hash(subject));
                h.write_u32(args.len() as u32);
                extra.push(interface.0);
                extra.push(member.0);
                extra.push(subject.0);
                extra.push(args.len() as u32);
                for &a in args {
                    extra.push(a.0);
                    h.write_u64(self.stable_hash(a));
                }
                (RawTag::ASSOCIATED_VALUE, 0)
            }
            TermKey::AssociatedTypeCall {
                interface,
                member,
                subject,
                args,
                call_args,
            } => {
                h.write_u8(RawTag::ASSOCIATED_TYPE_CALL.0);
                h.write_u32(interface.0);
                h.write_u32(member.0);
                h.write_u64(self.stable_hash(subject));
                h.write_u32(args.len() as u32);
                h.write_u32(call_args.len() as u32);
                extra.push(interface.0);
                extra.push(member.0);
                extra.push(subject.0);
                extra.push(args.len() as u32);
                extra.push(call_args.len() as u32);
                for &a in args {
                    extra.push(a.0);
                    h.write_u64(self.stable_hash(a));
                }
                for &ca in call_args {
                    extra.push(ca.0);
                    h.write_u64(self.stable_hash(ca));
                }
                (RawTag::ASSOCIATED_TYPE_CALL, 0)
            }
            TermKey::ComptimeCall {
                decl,
                ty,
                type_args,
                args,
            } => {
                h.write_u8(RawTag::COMPTIME_CALL.0);
                h.write_u32(decl.0);
                h.write_u64(self.stable_hash(ty));
                h.write_u32(type_args.len() as u32);
                h.write_u32(args.len() as u32);
                extra.push(decl.0);
                extra.push(ty.0);
                extra.push(type_args.len() as u32);
                extra.push(args.len() as u32);
                for &ta in type_args {
                    extra.push(ta.0);
                    h.write_u64(self.stable_hash(ta));
                }
                for &a in args {
                    extra.push(a.0);
                    h.write_u64(self.stable_hash(a));
                }
                (RawTag::COMPTIME_CALL, 0)
            }
            TermKey::CodeExpr { context, result } => {
                h.write_u8(RawTag::CODE_EXPR.0);
                h.write_u64(self.stable_hash(result));
                h.write_u32(context.len() as u32);
                extra.push(result.0);
                extra.push(context.len() as u32);
                for &(name, ty) in context {
                    extra.push(name.0);
                    extra.push(ty.0);
                    h.write_u64(self.sym_hash(name));
                    h.write_u64(self.stable_hash(ty));
                }
                (RawTag::CODE_EXPR, 0)
            }
            TermKey::UnsafeCodeExpr { context, result } => {
                h.write_u8(RawTag::CODE_EXPR.0);
                h.write_u8(1);
                h.write_u64(self.stable_hash(result));
                h.write_u32(context.len() as u32);
                extra.push(result.0);
                extra.push((context.len() as u32) | CODE_EXPR_UNSAFE_BIT);
                for &(name, ty) in context {
                    extra.push(name.0);
                    extra.push(ty.0);
                    h.write_u64(self.sym_hash(name));
                    h.write_u64(self.stable_hash(ty));
                }
                (RawTag::CODE_EXPR, 0)
            }
            TermKey::CodePattern { subject, context } => {
                h.write_u8(RawTag::CODE_PATTERN.0);
                h.write_u64(self.stable_hash(subject));
                h.write_u32(context.len() as u32);
                extra.push(subject.0);
                extra.push(context.len() as u32);
                for &(name, ty) in context {
                    extra.push(name.0);
                    extra.push(ty.0);
                    h.write_u64(self.sym_hash(name));
                    h.write_u64(self.stable_hash(ty));
                }
                (RawTag::CODE_PATTERN, 0)
            }
            TermKey::Hole { index, sort } => {
                let packed = pack_hole(index, sort);
                h.write_u8(RawTag::HOLE.0);
                h.write_u32(packed);
                (RawTag::HOLE, packed)
            }
            TermKey::Bound { depth, index, sort } => {
                if can_pack_bound(depth, index) {
                    let packed = pack_bound(depth, index, sort);
                    h.write_u8(RawTag::BOUND.0);
                    h.write_u32(packed);
                    (RawTag::BOUND, packed)
                } else {
                    h.write_u8(RawTag::BOUND_LARGE.0);
                    h.write_u32(depth);
                    h.write_u32(index);
                    h.write_u32(sort.as_u32());
                    extra.push(depth);
                    extra.push(index);
                    extra.push(sort.as_u32());
                    (RawTag::BOUND_LARGE, 0)
                }
            }
            TermKey::Rigid { decl, sort } => {
                let tag = match sort {
                    Sort::Type => RawTag::RIGID_TYPE,
                    Sort::ComptimeValue => RawTag::RIGID_VALUE,
                    Sort::Runtime => RawTag::RIGID_RUNTIME,
                };
                h.write_u8(tag.0);
                h.write_u32(decl.0);
                (tag, decl.0)
            }
            TermKey::RuntimeGlobal(origin) => {
                h.write_u8(RawTag::RUNTIME_GLOBAL.0);
                h.write_u32(origin.0);
                (RawTag::RUNTIME_GLOBAL, origin.0)
            }
            TermKey::RuntimeField { base, field_index } => {
                h.write_u8(RawTag::RUNTIME_FIELD.0);
                h.write_u64(self.stable_hash(base));
                h.write_u32(field_index);
                extra.push(base.0);
                extra.push(field_index);
                (RawTag::RUNTIME_FIELD, 0)
            }
            TermKey::TypeCore { holes, body } => {
                h.write_u8(RawTag::TYPE_CORE.0);
                h.write_u64(self.stable_hash(body));
                h.write_u32(holes.len() as u32);
                extra.push(body.0);
                extra.push(holes.len() as u32);
                for p in holes {
                    extra.push(p.ty.0);
                    h.write_u64(self.stable_hash(p.ty));
                    h.write_u8(p.sort as u8);
                }
                pack_sorts(holes, extra);
                (RawTag::TYPE_CORE, 0)
            }
            TermKey::ValUnit => {
                h.write_u8(RawTag::VAL_UNIT.0);
                h.write_u32(0);
                (RawTag::VAL_UNIT, 0)
            }
            TermKey::ValBool(b) => {
                let v = u32::from(b);
                h.write_u8(RawTag::VAL_BOOL.0);
                h.write_u32(v);
                (RawTag::VAL_BOOL, v)
            }
            TermKey::ValChar(c) => {
                let v = c as u32;
                h.write_u8(RawTag::VAL_CHAR.0);
                h.write_u32(v);
                (RawTag::VAL_CHAR, v)
            }
            TermKey::ValFloat16(bits) => {
                h.write_u8(RawTag::VAL_FLOAT16.0);
                h.write_u32(bits as u32);
                (RawTag::VAL_FLOAT16, bits as u32)
            }
            TermKey::ValBFloat16(bits) => {
                h.write_u8(RawTag::VAL_BFLOAT16.0);
                h.write_u32(bits as u32);
                (RawTag::VAL_BFLOAT16, bits as u32)
            }
            TermKey::ValFloat32(bits) => {
                h.write_u8(RawTag::VAL_FLOAT32.0);
                h.write_u32(bits);
                (RawTag::VAL_FLOAT32, bits)
            }
            TermKey::ValFloat64(bits) => {
                let lo = bits as u32;
                let hi = (bits >> 32) as u32;
                h.write_u8(RawTag::VAL_FLOAT64.0);
                h.write_u64(bits);
                extra.push(lo);
                extra.push(hi);
                (RawTag::VAL_FLOAT64, 0)
            }
            TermKey::ValIntI32(v) => {
                let bits = v as u32;
                h.write_u8(RawTag::VAL_INT_I32.0);
                h.write_u32(bits);
                (RawTag::VAL_INT_I32, bits)
            }
            TermKey::ValIntBig { negative, limbs } => {
                let trimmed = trim_zero_limbs(limbs);
                let neg = negative && !trimmed.is_empty();
                let sign_len = ((u32::from(neg)) << 31) | (trimmed.len() as u32 & 0x7FFF_FFFF);
                h.write_u8(RawTag::VAL_INT_BIG.0);
                h.write_u32(sign_len);
                extra.push(sign_len);
                for &limb in trimmed {
                    extra.push(limb);
                    h.write_u32(limb);
                }
                (RawTag::VAL_INT_BIG, 0)
            }
            TermKey::ValDecimal {
                digits,
                negative,
                exp_negative,
                exp_limbs,
            } => {
                let trimmed = trim_zero_limbs(exp_limbs);
                let exp_neg = exp_negative && !trimmed.is_empty();
                let flags_exp = ((u32::from(negative)) << 31)
                    | ((u32::from(exp_neg)) << 30)
                    | (trimmed.len() as u32 & 0x3FFF_FFFF);
                h.write_u8(RawTag::VAL_DECIMAL.0);
                h.write_u64(self.sym_hash(digits));
                h.write_u32(flags_exp);
                extra.push(digits.0);
                extra.push(flags_exp);
                for &limb in trimmed {
                    extra.push(limb);
                    h.write_u32(limb);
                }
                (RawTag::VAL_DECIMAL, 0)
            }
            TermKey::ValBitVec { width, words } => {
                let norm = normalize_bitvec_words(width, words);
                h.write_u8(RawTag::VAL_BIT_VEC.0);
                h.write_u32(width);
                extra.push(width);
                for &w in &norm {
                    extra.push(w);
                    h.write_u32(w);
                }
                (RawTag::VAL_BIT_VEC, 0)
            }
            TermKey::ValString(sym) => {
                h.write_u8(RawTag::VAL_STRING.0);
                h.write_u64(self.sym_hash(sym));
                (RawTag::VAL_STRING, sym.0)
            }
            TermKey::ValSymbol(sym) => {
                h.write_u8(RawTag::VAL_SYMBOL.0);
                h.write_u64(self.sym_hash(sym));
                (RawTag::VAL_SYMBOL, sym.0)
            }
            TermKey::ValTuple(items) => {
                h.write_u8(RawTag::VAL_TUPLE.0);
                h.write_u32(items.len() as u32);
                extra.push(items.len() as u32);
                for &item in items {
                    extra.push(item.0);
                    h.write_u64(self.stable_hash(item));
                }
                (RawTag::VAL_TUPLE, 0)
            }
            TermKey::ValRecord(fields) => {
                h.write_u8(RawTag::VAL_RECORD.0);
                h.write_u32(fields.len() as u32);
                extra.push(fields.len() as u32);
                for &(name, val) in fields {
                    extra.push(name.0);
                    extra.push(val.0);
                    h.write_u64(self.sym_hash(name));
                    h.write_u64(self.stable_hash(val));
                }
                (RawTag::VAL_RECORD, 0)
            }
            TermKey::ValTypedRecord(fields) => {
                h.write_u8(RawTag::VAL_TYPED_RECORD.0);
                h.write_u32(fields.len() as u32);
                extra.push(fields.len() as u32);
                for &(name, entry_ty, val) in fields {
                    extra.push(name.0);
                    extra.push(entry_ty.0);
                    extra.push(val.0);
                    h.write_u64(self.sym_hash(name));
                    h.write_u64(self.stable_hash(entry_ty));
                    h.write_u64(self.stable_hash(val));
                }
                (RawTag::VAL_TYPED_RECORD, 0)
            }
            TermKey::ValBuiltinAttr { id, payload } => {
                h.write_u8(RawTag::VAL_BUILTIN_ATTR.0);
                h.write_u32(id.code());
                h.write_u64(self.stable_hash(payload));
                extra.push(id.code());
                extra.push(payload.0);
                (RawTag::VAL_BUILTIN_ATTR, 0)
            }
            TermKey::ValNominal {
                ty,
                variant,
                fields,
            } => {
                let var_word = variant.unwrap_or(u32::MAX);
                h.write_u8(RawTag::VAL_NOMINAL.0);
                h.write_u64(self.stable_hash(ty));
                h.write_u32(var_word);
                h.write_u32(fields.len() as u32);
                extra.push(ty.0);
                extra.push(var_word);
                extra.push(fields.len() as u32);
                for &f in fields {
                    extra.push(f.0);
                    h.write_u64(self.stable_hash(f));
                }
                (RawTag::VAL_NOMINAL, 0)
            }
            TermKey::ValListConcat { ty, parts } => {
                h.write_u8(RawTag::VAL_LIST_CONCAT.0);
                h.write_u64(self.stable_hash(ty));
                h.write_u32(parts.len() as u32);
                extra.push(ty.0);
                extra.push(parts.len() as u32);
                for &p in parts {
                    extra.push(p.0);
                    h.write_u64(self.stable_hash(p));
                }
                (RawTag::VAL_LIST_CONCAT, 0)
            }
            TermKey::ValOptional { ty, value: None } => {
                h.write_u8(RawTag::VAL_OPT_NONE.0);
                h.write_u64(self.stable_hash(ty));
                (RawTag::VAL_OPT_NONE, ty.0)
            }
            TermKey::ValOptional {
                ty,
                value: Some(val),
            } => {
                h.write_u8(RawTag::VAL_OPT_SOME.0);
                h.write_u64(self.stable_hash(ty));
                h.write_u64(self.stable_hash(val));
                extra.push(ty.0);
                extra.push(val.0);
                (RawTag::VAL_OPT_SOME, 0)
            }
            TermKey::ValError {
                ty,
                label: None,
                value,
            } => {
                h.write_u8(RawTag::VAL_ERR_SUCCESS.0);
                h.write_u64(self.stable_hash(ty));
                h.write_u64(self.stable_hash(value));
                extra.push(ty.0);
                extra.push(value.0);
                (RawTag::VAL_ERR_SUCCESS, 0)
            }
            TermKey::ValError {
                ty,
                label: Some(lbl),
                value,
            } => {
                h.write_u8(RawTag::VAL_ERR_LABEL.0);
                h.write_u64(self.stable_hash(ty));
                h.write_u64(self.stable_hash(lbl));
                h.write_u64(self.stable_hash(value));
                extra.push(ty.0);
                extra.push(lbl.0);
                extra.push(value.0);
                (RawTag::VAL_ERR_LABEL, 0)
            }
            TermKey::ValFunction { decl, args } if args.is_empty() => {
                h.write_u8(RawTag::VAL_FN_NULLARY.0);
                h.write_u32(decl.0);
                (RawTag::VAL_FN_NULLARY, decl.0)
            }
            TermKey::ValFunction { decl, args } => {
                h.write_u8(RawTag::VAL_FN.0);
                h.write_u32(decl.0);
                h.write_u32(args.len() as u32);
                extra.push(decl.0);
                extra.push(args.len() as u32);
                for &a in args {
                    extra.push(a.0);
                    h.write_u64(self.stable_hash(a));
                }
                (RawTag::VAL_FN, 0)
            }
            TermKey::ValMethod {
                interface,
                member,
                subject,
                interface_args,
                method_args,
            } => {
                h.write_u8(RawTag::VAL_METHOD.0);
                h.write_u32(interface.0);
                h.write_u32(member.0);
                h.write_u64(self.stable_hash(subject));
                h.write_u32(interface_args.len() as u32);
                h.write_u32(method_args.len() as u32);
                extra.push(interface.0);
                extra.push(member.0);
                extra.push(subject.0);
                extra.push(interface_args.len() as u32);
                extra.push(method_args.len() as u32);
                for &a in interface_args {
                    extra.push(a.0);
                    h.write_u64(self.stable_hash(a));
                }
                for &a in method_args {
                    extra.push(a.0);
                    h.write_u64(self.stable_hash(a));
                }
                (RawTag::VAL_METHOD, 0)
            }
            TermKey::ValClosureSnapshot { factory, args } => {
                h.write_u8(RawTag::VAL_CLOSURE_SNAP.0);
                h.write_u32(factory.0);
                h.write_u32(args.len() as u32);
                extra.push(factory.0);
                extra.push(args.len() as u32);
                for &a in args {
                    extra.push(a.0);
                    h.write_u64(self.stable_hash(a));
                }
                (RawTag::VAL_CLOSURE_SNAP, 0)
            }
            TermKey::ValClosure {
                ty,
                body_sexpr,
                captures,
            } => {
                h.write_u8(RawTag::VAL_CLOSURE.0);
                h.write_u64(self.stable_hash(ty));
                h.write_u64(self.sym_hash(body_sexpr));
                h.write_u32(captures.len() as u32);
                extra.push(ty.0);
                extra.push(body_sexpr.0);
                extra.push(captures.len() as u32);
                for &c in captures {
                    extra.push(c.0);
                    h.write_u64(self.stable_hash(c));
                }
                (RawTag::VAL_CLOSURE, 0)
            }
            TermKey::ValStoreHandle { store, index } => {
                h.write_u8(RawTag::VAL_STORE_HANDLE.0);
                h.write_u64(store);
                h.write_u64(index);
                extra.push(store as u32);
                extra.push((store >> 32) as u32);
                extra.push(index as u32);
                extra.push((index >> 32) as u32);
                (RawTag::VAL_STORE_HANDLE, 0)
            }
            TermKey::ErrorResult { .. } | TermKey::DeferredErrorResult { .. } => {
                unreachable!("handled by canonicalization fast path")
            }
        }
    }

    fn intern_encoded(
        &self,
        tid: ThreadId,
        tag: RawTag,
        inline_data: u32,
        extra: &[u32],
        full_hash: u64,
    ) -> TermId {
        let shard = self.term_shard(full_hash);
        let matches = |cand: TermId| self.term_matches_encoded(cand, tag, inline_data, extra);

        // 1. Lock-free read probe in dynamic shard.
        if let Some(found) = shard.lookup(full_hash, TermId, matches) {
            return found;
        }

        // 2. Read-only static SwissTable probe across mounted upstream `.flimg` images.
        for img in self.mounted_images.iter() {
            if let Some(local_idx) = img.term_table.find(full_hash, |idx| {
                let cand = TermId::from_lane_idx(img.lane, idx);
                self.term_matches_encoded(cand, tag, inline_data, extra)
            }) {
                let mounted_id = TermId::from_lane_idx(img.lane, local_idx);
                return shard.insert_existing(full_hash, mounted_id, TermId, |t| t.0, matches);
            }
        }

        // 3. Per-shard mutex write slow path.
        shard.get_or_insert(
            full_hash,
            TermId,
            |t| t.0,
            matches,
            || {
                self.local(tid)
                    .push_term(tag, inline_data, extra, full_hash)
            },
        )
    }

    /// Compute the exact published `extra` word count for `id` strictly from its own
    /// published header words, preventing any out-of-bounds read on `hash_hi` collisions.
    fn term_extra_len(&self, id: TermId, tag: RawTag, data: u32) -> u32 {
        let w = |rel: u32| self.read_term_extra_word(id, data, rel);
        match tag {
            RawTag::NF_FN_COLLECTED
            | RawTag::DEFERRED_ERROR_RESULT
            | RawTag::CONTEXTUAL_CLOSURE
            | RawTag::FIELD_TYPE
            | RawTag::RUNTIME_FIELD
            | RawTag::VAL_FLOAT64
            | RawTag::VAL_OPT_SOME
            | RawTag::VAL_ERR_SUCCESS
            | RawTag::VAL_BUILTIN_ATTR => 2,
            RawTag::VARIANT_FIELD_TYPE | RawTag::BOUND_LARGE | RawTag::VAL_ERR_LABEL => 3,
            RawTag::VAL_STORE_HANDLE => 4,
            RawTag::CLOSURE_CONTEXT_VALUE | RawTag::TUPLE | RawTag::VAL_TUPLE => 1 + w(0),
            RawTag::RECORD | RawTag::VAL_RECORD => 1 + w(0) * 2,
            RawTag::VAL_TYPED_RECORD => 1 + w(0) * 3,
            RawTag::NOMINAL
            | RawTag::TRAIT_OBJ
            | RawTag::NORMAL_FORM_TYPE
            | RawTag::NORMAL_FORM_VALUE
            | RawTag::NORMAL_FORM_RUNTIME
            | RawTag::ERROR_RESULT
            | RawTag::CLOSURE
            | RawTag::VAL_LIST_CONCAT
            | RawTag::VAL_FN
            | RawTag::VAL_CLOSURE_SNAP => 2 + w(1),
            RawTag::CODE_EXPR => 2 + (w(1) & !CODE_EXPR_UNSAFE_BIT) * 2,
            RawTag::CODE_PATTERN => 2 + w(1) * 2,
            RawTag::FUNCTION | RawTag::TYPE_CORE => {
                let n = w(1);
                2 + n + (n as usize).div_ceil(16) as u32
            }
            RawTag::VAL_NOMINAL | RawTag::VAL_CLOSURE => 3 + w(2),
            RawTag::ASSOCIATED_TYPE | RawTag::ASSOCIATED_VALUE => 4 + w(3),
            RawTag::COMPTIME_CALL => 4 + w(2) + w(3),
            RawTag::ASSOCIATED_TYPE_CALL | RawTag::VAL_METHOD => 5 + w(3) + w(4),
            RawTag::VAL_INT_BIG => 1 + (w(0) & 0x7FFF_FFFF),
            RawTag::VAL_DECIMAL => 2 + (w(1) & 0x3FFF_FFFF),
            RawTag::VAL_BIT_VEC => 1 + (w(0) as usize).div_ceil(32) as u32,
            RawTag::COMPUTATION => {
                let op_count = w(1);
                let mut cur = 2u32;
                for _ in 0..op_count {
                    let arg_len = w(cur + 2);
                    cur += 3 + arg_len;
                }
                cur
            }
            _ => 0,
        }
    }

    /// Compare a stored `TermId` (dynamic or mounted) against an encoded candidate
    /// `(tag, inline_data, extra)`.
    fn term_matches_encoded(
        &self,
        cand: TermId,
        tag: RawTag,
        inline_data: u32,
        extra: &[u32],
    ) -> bool {
        let (cand_tag, cand_data) = self.term_header(cand);
        if cand_tag != tag {
            return false;
        }
        let lane = cand.lane();
        if lane < MMAP_LANE_BASE {
            // Dynamic lane: all child handles are already canonical runtime handles!
            if extra.is_empty() {
                return cand_data == inline_data;
            }
            let cand_len = self.term_extra_len(cand, cand_tag, cand_data);
            if cand_len as usize != extra.len() {
                return false;
            }
            let cand_extra = self.read_term_extra_exact(cand, cand_data, cand_len);
            return cand_extra == extra;
        }

        // Mounted lane: resolve Disk*Id handles before comparing.
        let img = self.mounted_by_lane(lane);
        if extra.is_empty() {
            let resolved = match tag {
                RawTag::OPTIONAL
                | RawTag::POINTER
                | RawTag::LIFT
                | RawTag::COMPTIME_FUNCTION
                | RawTag::UNSAFE_FUNCTION
                | RawTag::PURE_FUNCTION
                | RawTag::NF_FN_NO_COLLECTOR
                | RawTag::VAL_OPT_NONE => img.resolve_disk_term(DiskTermId(cand_data)).0,
                RawTag::NOMINAL_NULLARY
                | RawTag::TRAIT_OBJ_NULLARY
                | RawTag::RIGID_TYPE
                | RawTag::RIGID_VALUE
                | RawTag::RIGID_RUNTIME
                | RawTag::VAL_FN_NULLARY => img.resolve_disk_decl(DiskDeclId(cand_data)).0,
                RawTag::VAL_STRING | RawTag::VAL_SYMBOL => {
                    img.resolve_disk_sym(DiskSymId(cand_data)).0
                }
                _ => cand_data,
            };
            return resolved == inline_data;
        }

        // Extra-bearing mounted term: decode `cand` and compare semantically via re-encoding.
        let decoded = self.view(cand);
        let mut re_extra: SmallVec<[u32; 16]> = SmallVec::new();
        let mut dummy_h = StableHasher::new(domains::TERM);
        let (re_tag, re_inline) = self.encode_term_data(&decoded, &mut re_extra, &mut dummy_h);
        if re_tag == RawTag::CODE_EXPR && self.is_code_expr_unsafe(cand) && re_extra.len() >= 2 {
            re_extra[1] |= CODE_EXPR_UNSAFE_BIT;
        }
        re_tag == tag && re_inline == inline_data && re_extra.as_slice() == extra
    }

    fn encode_term_data(
        &self,
        data: &TermData,
        extra: &mut SmallVec<[u32; 16]>,
        h: &mut StableHasher,
    ) -> (RawTag, u32) {
        match data {
            TermData::Primitive(p) => self.encode_term_key(&TermKey::Primitive(*p), extra, h),
            TermData::DomainMarker(m) => self.encode_term_key(&TermKey::DomainMarker(*m), extra, h),
            TermData::Optional(t) => self.encode_term_key(&TermKey::Optional(*t), extra, h),
            TermData::Pointer(t) => self.encode_term_key(&TermKey::Pointer(*t), extra, h),
            TermData::Lift(t) => self.encode_term_key(&TermKey::Lift(*t), extra, h),
            TermData::ComptimeFunction(t) => {
                self.encode_term_key(&TermKey::ComptimeFunction(*t), extra, h)
            }
            TermData::UnsafeFunction(t) => {
                self.encode_term_key(&TermKey::UnsafeFunction(*t), extra, h)
            }
            TermData::PureFunction(t) => self.encode_term_key(&TermKey::PureFunction(*t), extra, h),
            TermData::AbiFunction {
                abi,
                variadic,
                inner,
            } => self.encode_term_key(
                &TermKey::AbiFunction {
                    abi: *abi,
                    variadic: *variadic,
                    inner: *inner,
                },
                extra,
                h,
            ),
            TermData::NormalFormFunction {
                inner,
                collector_index,
            } => self.encode_term_key(
                &TermKey::NormalFormFunction {
                    inner: *inner,
                    collector_index: *collector_index,
                },
                extra,
                h,
            ),
            TermData::Nominal { decl, args } => {
                self.encode_term_key(&TermKey::Nominal { decl: *decl, args }, extra, h)
            }
            TermData::TraitObject { interface, args } => self.encode_term_key(
                &TermKey::TraitObject {
                    interface: *interface,
                    args,
                },
                extra,
                h,
            ),
            TermData::RefinedTrait {
                base,
                interface,
                args,
            } => self.encode_term_key(
                &TermKey::RefinedTrait {
                    base: *base,
                    interface: *interface,
                    args,
                },
                extra,
                h,
            ),
            TermData::RefinedCallback { base, guarantees } => self.encode_term_key(
                &TermKey::RefinedCallback {
                    base: *base,
                    guarantees: *guarantees,
                },
                extra,
                h,
            ),
            TermData::NormalForm { head, sort, args } => self.encode_term_key(
                &TermKey::NormalForm {
                    head: *head,
                    sort: *sort,
                    args,
                },
                extra,
                h,
            ),
            TermData::Function { params, result } => self.encode_term_key(
                &TermKey::Function {
                    params,
                    result: *result,
                },
                extra,
                h,
            ),
            TermData::ErrorResult { errors, result } => {
                extra.push(result.0);
                extra.push(errors.len() as u32);
                for &e in errors {
                    extra.push(e.0);
                }
                (RawTag::ERROR_RESULT, 0)
            }
            TermData::DeferredErrorResult { errors, result } => {
                extra.push(errors.0);
                extra.push(result.0);
                (RawTag::DEFERRED_ERROR_RESULT, 0)
            }
            TermData::Computation { effects, result } => {
                extra.push(result.0);
                extra.push(effects.len() as u32);
                for op in effects {
                    extra.push(op.decl.0);
                    extra.push(op.layer);
                    extra.push(op.args.len() as u32);
                    for &a in &op.args {
                        extra.push(a.0);
                    }
                }
                (RawTag::COMPUTATION, 0)
            }
            TermData::ContextualClosure { context, signature } => self.encode_term_key(
                &TermKey::ContextualClosure {
                    context: *context,
                    signature: *signature,
                },
                extra,
                h,
            ),
            TermData::Closure {
                environment,
                signature,
            } => self.encode_term_key(
                &TermKey::Closure {
                    environment,
                    signature: *signature,
                },
                extra,
                h,
            ),
            TermData::ClosureContextValue(v) => {
                self.encode_term_key(&TermKey::ClosureContextValue(v), extra, h)
            }
            TermData::Tuple(v) => self.encode_term_key(&TermKey::Tuple(v), extra, h),
            TermData::Record(v) => self.encode_term_key(&TermKey::Record(v), extra, h),
            TermData::FieldType { subject, field } => self.encode_term_key(
                &TermKey::FieldType {
                    subject: *subject,
                    field: *field,
                },
                extra,
                h,
            ),
            TermData::VariantFieldType {
                subject,
                variant,
                field,
            } => self.encode_term_key(
                &TermKey::VariantFieldType {
                    subject: *subject,
                    variant: *variant,
                    field: *field,
                },
                extra,
                h,
            ),
            TermData::AssociatedType {
                interface,
                member,
                subject,
                args,
            } => self.encode_term_key(
                &TermKey::AssociatedType {
                    interface: *interface,
                    member: *member,
                    subject: *subject,
                    args,
                },
                extra,
                h,
            ),
            TermData::AssociatedValue {
                interface,
                member,
                subject,
                args,
            } => self.encode_term_key(
                &TermKey::AssociatedValue {
                    interface: *interface,
                    member: *member,
                    subject: *subject,
                    args,
                },
                extra,
                h,
            ),
            TermData::AssociatedTypeCall {
                interface,
                member,
                subject,
                args,
                call_args,
            } => self.encode_term_key(
                &TermKey::AssociatedTypeCall {
                    interface: *interface,
                    member: *member,
                    subject: *subject,
                    args,
                    call_args,
                },
                extra,
                h,
            ),
            TermData::ComptimeCall {
                decl,
                ty,
                type_args,
                args,
            } => self.encode_term_key(
                &TermKey::ComptimeCall {
                    decl: *decl,
                    ty: *ty,
                    type_args,
                    args,
                },
                extra,
                h,
            ),
            TermData::CodeExpr { context, result } => self.encode_term_key(
                &TermKey::CodeExpr {
                    context,
                    result: *result,
                },
                extra,
                h,
            ),
            TermData::CodePattern { subject, context } => self.encode_term_key(
                &TermKey::CodePattern {
                    subject: *subject,
                    context,
                },
                extra,
                h,
            ),
            TermData::Hole { index, sort } => self.encode_term_key(
                &TermKey::Hole {
                    index: *index,
                    sort: *sort,
                },
                extra,
                h,
            ),
            TermData::Bound { depth, index, sort } => self.encode_term_key(
                &TermKey::Bound {
                    depth: *depth,
                    index: *index,
                    sort: *sort,
                },
                extra,
                h,
            ),
            TermData::Rigid { decl, sort } => self.encode_term_key(
                &TermKey::Rigid {
                    decl: *decl,
                    sort: *sort,
                },
                extra,
                h,
            ),
            TermData::RuntimeGlobal(g) => {
                self.encode_term_key(&TermKey::RuntimeGlobal(*g), extra, h)
            }
            TermData::RuntimeField { base, field_index } => self.encode_term_key(
                &TermKey::RuntimeField {
                    base: *base,
                    field_index: *field_index,
                },
                extra,
                h,
            ),
            TermData::TypeCore { holes, body } => {
                self.encode_term_key(&TermKey::TypeCore { holes, body: *body }, extra, h)
            }
            TermData::ValUnit => self.encode_term_key(&TermKey::ValUnit, extra, h),
            TermData::ValBool(b) => self.encode_term_key(&TermKey::ValBool(*b), extra, h),
            TermData::ValChar(c) => self.encode_term_key(&TermKey::ValChar(*c), extra, h),
            TermData::ValFloat16(b) => self.encode_term_key(&TermKey::ValFloat16(*b), extra, h),
            TermData::ValBFloat16(b) => self.encode_term_key(&TermKey::ValBFloat16(*b), extra, h),
            TermData::ValFloat32(b) => self.encode_term_key(&TermKey::ValFloat32(*b), extra, h),
            TermData::ValFloat64(b) => self.encode_term_key(&TermKey::ValFloat64(*b), extra, h),
            TermData::ValInt(big) => {
                if let Some(i) = big.to_i32() {
                    self.encode_term_key(&TermKey::ValIntI32(i), extra, h)
                } else {
                    self.encode_term_key(
                        &TermKey::ValIntBig {
                            negative: big.negative,
                            limbs: &big.limbs,
                        },
                        extra,
                        h,
                    )
                }
            }
            TermData::ValDecimal(d) => self.encode_term_key(
                &TermKey::ValDecimal {
                    digits: d.digits,
                    negative: d.negative,
                    exp_negative: d.exp_negative,
                    exp_limbs: &d.exp_limbs,
                },
                extra,
                h,
            ),
            TermData::ValBitVec(bv) => self.encode_term_key(
                &TermKey::ValBitVec {
                    width: bv.width,
                    words: &bv.words,
                },
                extra,
                h,
            ),
            TermData::ValString(s) => self.encode_term_key(&TermKey::ValString(*s), extra, h),
            TermData::ValSymbol(s) => self.encode_term_key(&TermKey::ValSymbol(*s), extra, h),
            TermData::ValTuple(v) => self.encode_term_key(&TermKey::ValTuple(v), extra, h),
            TermData::ValRecord(v) => self.encode_term_key(&TermKey::ValRecord(v), extra, h),
            TermData::ValBuiltinAttr { id, payload } => self.encode_term_key(
                &TermKey::ValBuiltinAttr {
                    id: *id,
                    payload: *payload,
                },
                extra,
                h,
            ),
            TermData::ValNominal {
                ty,
                variant,
                fields,
            } => self.encode_term_key(
                &TermKey::ValNominal {
                    ty: *ty,
                    variant: *variant,
                    fields,
                },
                extra,
                h,
            ),
            TermData::ValListConcat { ty, parts } => {
                self.encode_term_key(&TermKey::ValListConcat { ty: *ty, parts }, extra, h)
            }
            TermData::ValOptional { ty, value } => self.encode_term_key(
                &TermKey::ValOptional {
                    ty: *ty,
                    value: *value,
                },
                extra,
                h,
            ),
            TermData::ValError { ty, label, value } => self.encode_term_key(
                &TermKey::ValError {
                    ty: *ty,
                    label: *label,
                    value: *value,
                },
                extra,
                h,
            ),
            TermData::ValFunction { decl, args } => {
                self.encode_term_key(&TermKey::ValFunction { decl: *decl, args }, extra, h)
            }
            TermData::ValMethod {
                interface,
                member,
                subject,
                interface_args,
                method_args,
            } => self.encode_term_key(
                &TermKey::ValMethod {
                    interface: *interface,
                    member: *member,
                    subject: *subject,
                    interface_args,
                    method_args,
                },
                extra,
                h,
            ),
            TermData::ValClosureSnapshot { factory, args } => self.encode_term_key(
                &TermKey::ValClosureSnapshot {
                    factory: *factory,
                    args,
                },
                extra,
                h,
            ),
            TermData::ValClosure {
                ty,
                body_sexpr,
                captures,
            } => self.encode_term_key(
                &TermKey::ValClosure {
                    ty: *ty,
                    body_sexpr: *body_sexpr,
                    captures,
                },
                extra,
                h,
            ),
            TermData::ValStoreHandle { store, index } => self.encode_term_key(
                &TermKey::ValStoreHandle {
                    store: *store,
                    index: *index,
                },
                extra,
                h,
            ),
        }
    }

    // ── Convenience Interning Helpers ────────────────────────────────────────

    /// Intern an owned [`TermData`] directly.
    pub fn intern_term_data(&self, tid: ThreadId, data: &TermData) -> TermId {
        match data {
            TermData::Primitive(p) => self.intern_term(tid, &TermKey::Primitive(*p)),
            TermData::DomainMarker(m) => self.intern_term(tid, &TermKey::DomainMarker(*m)),
            TermData::Optional(t) => self.intern_term(tid, &TermKey::Optional(*t)),
            TermData::Pointer(t) => self.intern_term(tid, &TermKey::Pointer(*t)),
            TermData::Lift(t) => self.intern_term(tid, &TermKey::Lift(*t)),
            TermData::ComptimeFunction(t) => self.intern_term(tid, &TermKey::ComptimeFunction(*t)),
            TermData::UnsafeFunction(t) => self.intern_term(tid, &TermKey::UnsafeFunction(*t)),
            TermData::PureFunction(t) => self.intern_term(tid, &TermKey::PureFunction(*t)),
            TermData::AbiFunction {
                abi,
                variadic,
                inner,
            } => self.intern_term(
                tid,
                &TermKey::AbiFunction {
                    abi: *abi,
                    variadic: *variadic,
                    inner: *inner,
                },
            ),
            TermData::NormalFormFunction {
                inner,
                collector_index,
            } => self.intern_term(
                tid,
                &TermKey::NormalFormFunction {
                    inner: *inner,
                    collector_index: *collector_index,
                },
            ),
            TermData::Nominal { decl, args } => {
                self.intern_term(tid, &TermKey::Nominal { decl: *decl, args })
            }
            TermData::TraitObject { interface, args } => self.intern_term(
                tid,
                &TermKey::TraitObject {
                    interface: *interface,
                    args,
                },
            ),
            TermData::RefinedTrait {
                base,
                interface,
                args,
            } => self.intern_term(
                tid,
                &TermKey::RefinedTrait {
                    base: *base,
                    interface: *interface,
                    args,
                },
            ),
            TermData::RefinedCallback { base, guarantees } => self.intern_term(
                tid,
                &TermKey::RefinedCallback {
                    base: *base,
                    guarantees: *guarantees,
                },
            ),
            TermData::NormalForm { head, sort, args } => self.intern_term(
                tid,
                &TermKey::NormalForm {
                    head: *head,
                    sort: *sort,
                    args,
                },
            ),
            TermData::Function { params, result } => self.intern_term(
                tid,
                &TermKey::Function {
                    params,
                    result: *result,
                },
            ),
            TermData::ErrorResult { errors, result } => self.intern_term(
                tid,
                &TermKey::ErrorResult {
                    errors,
                    result: *result,
                },
            ),
            TermData::DeferredErrorResult { errors, result } => self.intern_term(
                tid,
                &TermKey::DeferredErrorResult {
                    errors: *errors,
                    result: *result,
                },
            ),
            TermData::Computation { effects, result } => {
                let refs: SmallVec<[(crate::term::EffectOpRef<'_>, u32); 4]> = effects
                    .iter()
                    .map(|op| {
                        (
                            crate::term::EffectOpRef {
                                decl: op.decl,
                                args: &op.args,
                            },
                            op.layer,
                        )
                    })
                    .collect();
                self.intern_computation_layered(tid, &refs, *result)
            }
            TermData::ContextualClosure { context, signature } => self.intern_term(
                tid,
                &TermKey::ContextualClosure {
                    context: *context,
                    signature: *signature,
                },
            ),
            TermData::Closure {
                environment,
                signature,
            } => self.intern_term(
                tid,
                &TermKey::Closure {
                    environment,
                    signature: *signature,
                },
            ),
            TermData::ClosureContextValue(v) => {
                self.intern_term(tid, &TermKey::ClosureContextValue(v))
            }
            TermData::Tuple(v) => self.intern_term(tid, &TermKey::Tuple(v)),
            TermData::Record(v) => self.intern_term(tid, &TermKey::Record(v)),
            TermData::FieldType { subject, field } => self.intern_term(
                tid,
                &TermKey::FieldType {
                    subject: *subject,
                    field: *field,
                },
            ),
            TermData::VariantFieldType {
                subject,
                variant,
                field,
            } => self.intern_term(
                tid,
                &TermKey::VariantFieldType {
                    subject: *subject,
                    variant: *variant,
                    field: *field,
                },
            ),
            TermData::AssociatedType {
                interface,
                member,
                subject,
                args,
            } => self.intern_term(
                tid,
                &TermKey::AssociatedType {
                    interface: *interface,
                    member: *member,
                    subject: *subject,
                    args,
                },
            ),
            TermData::AssociatedValue {
                interface,
                member,
                subject,
                args,
            } => self.intern_term(
                tid,
                &TermKey::AssociatedValue {
                    interface: *interface,
                    member: *member,
                    subject: *subject,
                    args,
                },
            ),
            TermData::AssociatedTypeCall {
                interface,
                member,
                subject,
                args,
                call_args,
            } => self.intern_term(
                tid,
                &TermKey::AssociatedTypeCall {
                    interface: *interface,
                    member: *member,
                    subject: *subject,
                    args,
                    call_args,
                },
            ),
            TermData::ComptimeCall {
                decl,
                ty,
                type_args,
                args,
            } => self.intern_term(
                tid,
                &TermKey::ComptimeCall {
                    decl: *decl,
                    ty: *ty,
                    type_args,
                    args,
                },
            ),
            TermData::CodeExpr { context, result } => self.intern_term(
                tid,
                &TermKey::CodeExpr {
                    context,
                    result: *result,
                },
            ),
            TermData::CodePattern { subject, context } => self.intern_term(
                tid,
                &TermKey::CodePattern {
                    subject: *subject,
                    context,
                },
            ),
            TermData::Hole { index, sort } => self.intern_term(
                tid,
                &TermKey::Hole {
                    index: *index,
                    sort: *sort,
                },
            ),
            TermData::Bound { depth, index, sort } => self.intern_term(
                tid,
                &TermKey::Bound {
                    depth: *depth,
                    index: *index,
                    sort: *sort,
                },
            ),
            TermData::Rigid { decl, sort } => self.intern_term(
                tid,
                &TermKey::Rigid {
                    decl: *decl,
                    sort: *sort,
                },
            ),
            TermData::RuntimeGlobal(g) => self.intern_term(tid, &TermKey::RuntimeGlobal(*g)),
            TermData::RuntimeField { base, field_index } => self.intern_term(
                tid,
                &TermKey::RuntimeField {
                    base: *base,
                    field_index: *field_index,
                },
            ),
            TermData::TypeCore { holes, body } => {
                self.intern_term(tid, &TermKey::TypeCore { holes, body: *body })
            }
            TermData::ValUnit => TermId::VAL_UNIT,
            TermData::ValBool(b) => self.intern_term(tid, &TermKey::ValBool(*b)),
            TermData::ValChar(c) => self.intern_term(tid, &TermKey::ValChar(*c)),
            TermData::ValFloat16(b) => self.intern_term(tid, &TermKey::ValFloat16(*b)),
            TermData::ValBFloat16(b) => self.intern_term(tid, &TermKey::ValBFloat16(*b)),
            TermData::ValFloat32(b) => self.intern_term(tid, &TermKey::ValFloat32(*b)),
            TermData::ValFloat64(b) => self.intern_term(tid, &TermKey::ValFloat64(*b)),
            TermData::ValInt(big) => self.intern_term(
                tid,
                &TermKey::ValIntBig {
                    negative: big.negative,
                    limbs: &big.limbs,
                },
            ),
            TermData::ValDecimal(d) => self.intern_term(
                tid,
                &TermKey::ValDecimal {
                    digits: d.digits,
                    negative: d.negative,
                    exp_negative: d.exp_negative,
                    exp_limbs: &d.exp_limbs,
                },
            ),
            TermData::ValBitVec(bv) => self.intern_term(
                tid,
                &TermKey::ValBitVec {
                    width: bv.width,
                    words: &bv.words,
                },
            ),
            TermData::ValString(s) => self.intern_term(tid, &TermKey::ValString(*s)),
            TermData::ValSymbol(s) => self.intern_term(tid, &TermKey::ValSymbol(*s)),
            TermData::ValTuple(v) => self.intern_term(tid, &TermKey::ValTuple(v)),
            TermData::ValRecord(v) => self.intern_term(tid, &TermKey::ValRecord(v)),
            TermData::ValBuiltinAttr { id, payload } => self.intern_term(
                tid,
                &TermKey::ValBuiltinAttr {
                    id: *id,
                    payload: *payload,
                },
            ),
            TermData::ValNominal {
                ty,
                variant,
                fields,
            } => self.intern_term(
                tid,
                &TermKey::ValNominal {
                    ty: *ty,
                    variant: *variant,
                    fields,
                },
            ),
            TermData::ValListConcat { ty, parts } => {
                self.intern_term(tid, &TermKey::ValListConcat { ty: *ty, parts })
            }
            TermData::ValOptional { ty, value } => self.intern_term(
                tid,
                &TermKey::ValOptional {
                    ty: *ty,
                    value: *value,
                },
            ),
            TermData::ValError { ty, label, value } => self.intern_term(
                tid,
                &TermKey::ValError {
                    ty: *ty,
                    label: *label,
                    value: *value,
                },
            ),
            TermData::ValFunction { decl, args } => {
                self.intern_term(tid, &TermKey::ValFunction { decl: *decl, args })
            }
            TermData::ValMethod {
                interface,
                member,
                subject,
                interface_args,
                method_args,
            } => self.intern_term(
                tid,
                &TermKey::ValMethod {
                    interface: *interface,
                    member: *member,
                    subject: *subject,
                    interface_args,
                    method_args,
                },
            ),
            TermData::ValClosureSnapshot { factory, args } => self.intern_term(
                tid,
                &TermKey::ValClosureSnapshot {
                    factory: *factory,
                    args,
                },
            ),
            TermData::ValClosure {
                ty,
                body_sexpr,
                captures,
            } => self.intern_term(
                tid,
                &TermKey::ValClosure {
                    ty: *ty,
                    body_sexpr: *body_sexpr,
                    captures,
                },
            ),
            TermData::ValStoreHandle { store, index } => self.intern_term(
                tid,
                &TermKey::ValStoreHandle {
                    store: *store,
                    index: *index,
                },
            ),
        }
    }

    // ── Sharded Pure Comptime Call Memoization ───────────────────────────────

    fn hash_memo_key(&self, func: DeclId, args: &[TermId], target_tag: u16, flags: u16) -> u64 {
        let mut h = StableHasher::new(domains::MEMO_CALL);
        h.write_u32(func.0);
        h.write_u16(target_tag);
        h.write_u16(flags);
        h.write_u32(args.len() as u32);
        for &arg in args {
            h.write_u64(self.stable_hash(arg));
        }
        h.finish()
    }

    fn memo_key_eq(
        &self,
        stored: MemoizedCallKey,
        func: DeclId,
        args: &[TermId],
        target_tag: u16,
        flags: u16,
    ) -> bool {
        if stored.func != func
            || stored.target_tag != target_tag
            || stored.flags != flags
            || stored.args.len() != args.len()
        {
            return false;
        }
        let stored_args = self.term_slice(stored.args);
        stored_args.as_slice() == args
    }

    /// Look up a memoized `pure comptime fn` call by `(func, args, target_tag, flags)`.
    pub fn get_memoized_call(
        &self,
        func: DeclId,
        args: &[TermId],
        target_tag: u16,
        flags: u16,
    ) -> Option<MemoizedCallEntry> {
        let hash = self.hash_memo_key(func, args, target_tag, flags);
        self.memo_shard(hash)
            .get(hash, |k| self.memo_key_eq(k, func, args, target_tag, flags))
    }

    /// Look up a memoized `pure comptime fn` call using a pre-allocated [`MemoizedCallKey`].
    pub fn get_memoized_call_by_key(&self, key: MemoizedCallKey) -> Option<MemoizedCallEntry> {
        let args = self.term_slice(key.args);
        self.get_memoized_call(key.func, &args, key.target_tag, key.flags)
    }

    /// Publish a memoized `pure comptime fn` result atomically across all threads.
    /// If another thread already published the same key, returns the existing entry.
    pub fn put_memoized_call(
        &self,
        tid: ThreadId,
        func: DeclId,
        args: &[TermId],
        target_tag: u16,
        flags: u16,
        entry: MemoizedCallEntry,
    ) -> MemoizedCallEntry {
        let hash = self.hash_memo_key(func, args, target_tag, flags);
        let shard = self.memo_shard(hash);
        if let Some(existing) =
            shard.get(hash, |k| self.memo_key_eq(k, func, args, target_tag, flags))
        {
            return existing;
        }
        let args_slice = self.alloc_term_slice(tid, args);
        let key = MemoizedCallKey {
            func,
            args: args_slice,
            target_tag,
            flags,
        };
        shard.put(hash, key, entry, |k| {
            self.memo_key_eq(k, func, args, target_tag, flags)
        })
    }

    /// Publish a memoized `pure comptime fn` result using an already-allocated [`MemoizedCallKey`].
    pub fn put_memoized_call_by_key(
        &self,
        key: MemoizedCallKey,
        entry: MemoizedCallEntry,
    ) -> MemoizedCallEntry {
        let args = self.term_slice(key.args);
        let hash = self.hash_memo_key(key.func, &args, key.target_tag, key.flags);
        self.memo_shard(hash).put(hash, key, entry, |k| {
            self.memo_key_eq(k, key.func, &args, key.target_tag, key.flags)
        })
    }

    /// Collect pool statistics across all dynamic lanes and memo shards.
    pub fn stats(&self) -> PoolStats {
        let mut stats = PoolStats {
            mounted_images: self.mounted_images.len(),
            ..PoolStats::default()
        };
        for local in self.locals.iter() {
            let (t, e, s, r) = local.counts();
            stats.dynamic_terms += t as u64;
            stats.dynamic_extra_words += e as u64;
            stats.dynamic_syms += s as u64;
            stats.dynamic_envs += r as u64;
        }
        for shard in self.memo_shards.iter() {
            stats.memo_entries += shard.len();
        }
        stats
    }

    /// Verify that a `TermId`'s local index fits within 24-bit bounds (for diagnostics/tests).
    #[inline(always)]
    pub fn is_valid_local_idx(idx: u32) -> bool {
        idx <= LOCAL_IDX_MASK
    }

    /// Returns `true` if `id` is an `unsafe < Ψ |- R >` contextual expression code type (DR-0019).
    #[inline]
    pub fn is_code_expr_unsafe(&self, id: TermId) -> bool {
        let (tag, data) = self.term_header(id);
        if tag != RawTag::CODE_EXPR {
            return false;
        }
        (self.read_term_extra_word(id, data, 1) & CODE_EXPR_UNSAFE_BIT) != 0
    }

    /// Intern a `CodeExpr` term preserving `is_unsafe` (`< Ψ |- R >` vs `unsafe < Ψ |- R >`).
    #[inline]
    pub fn intern_code_expr(
        &self,
        tid: ThreadId,
        context: &[(SymId, TermId)],
        result: TermId,
        is_unsafe: bool,
    ) -> TermId {
        if is_unsafe {
            self.intern_term(tid, &TermKey::UnsafeCodeExpr { context, result })
        } else {
            self.intern_term(tid, &TermKey::CodeExpr { context, result })
        }
    }
}

const CODE_EXPR_UNSAFE_BIT: u32 = 1 << 31;
