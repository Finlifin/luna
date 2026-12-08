//! Fixed-seed deterministic 64-bit hashing (zero external dependencies) plus
//! 128-bit / 256-bit cryptographic digests via `flurry_hash::Sha256`.
//!
//! All hashes are endian-independent and completely independent of thread IDs,
//! lane numbers, memory addresses, or process-random `RandomState` seeds so
//! single-threaded, multi-threaded, and `.flimg` mounted lookups produce
//! bit-identical digests.

pub use flurry_hash::Sha256;

const SECRET_0: u64 = 0x2d35_8dcc_aa6c_78a5;

const SECRET_1: u64 = 0x8bb8_4b93_962e_acc9;

const SECRET_2: u64 = 0x4b33_a62e_d433_d4a3;

const SECRET_3: u64 = 0x4d5a_2da5_1de1_aa47;

const FIXED_SEED: u64 = 0x9e37_79b9_7f4a_7c15;

#[inline(always)]
fn wymix(a: u64, b: u64) -> u64 {
    let full = (a as u128).wrapping_mul(b as u128);
    (full as u64) ^ ((full >> 64) as u64)
}

/// Fast deterministic 64-bit finalizer (SplitMix64-style full avalanche).
#[inline(always)]
pub const fn mix64(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Streaming fixed-seed deterministic 64-bit hasher for `SemanticPool` keys,
/// static `.flimg` SwissTables, and content fingerprints.
#[derive(Clone, Copy, Debug)]
pub struct StableHasher {
    acc: u64,
    len: u64,
}

impl StableHasher {
    /// Create a hasher initialized with a domain separation tag.
    #[inline(always)]
    pub const fn new(domain: u64) -> Self {
        Self {
            acc: FIXED_SEED ^ mix64(domain ^ SECRET_0),
            len: 0,
        }
    }

    #[inline(always)]
    pub fn write_u8(&mut self, v: u8) {
        self.write_u64(v as u64);
    }

    #[inline(always)]
    pub fn write_u16(&mut self, v: u16) {
        self.write_u64(v as u64);
    }

    #[inline(always)]
    pub fn write_u32(&mut self, v: u32) {
        self.write_u64(v as u64);
    }

    #[inline(always)]
    pub fn write_u64(&mut self, v: u64) {
        self.len = self.len.wrapping_add(1);
        self.acc = wymix(self.acc ^ v.wrapping_add(SECRET_1), SECRET_2 ^ self.len);
    }

    #[inline(always)]
    pub fn write_u32_slice(&mut self, words: &[u32]) {
        self.write_u64(words.len() as u64);
        let mut chunks = words.chunks_exact(2);
        for pair in &mut chunks {
            let combined = (pair[0] as u64) | ((pair[1] as u64) << 32);
            self.write_u64(combined);
        }
        if let Some(&last) = chunks.remainder().first() {
            self.write_u64((last as u64) | (1u64 << 63));
        }
    }

    #[inline]
    pub fn write_bytes(&mut self, bytes: &[u8]) {
        self.write_u64(bytes.len() as u64);
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            let word = u64::from_le_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
            ]);
            self.write_u64(word);
        }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            let mut tail = 0u64;
            for (i, &b) in rem.iter().enumerate() {
                tail |= (b as u64) << (i * 8);
            }
            self.write_u64(tail ^ SECRET_3);
        }
    }

    #[inline(always)]
    pub fn finish(self) -> u64 {
        wymix(self.acc ^ SECRET_3, self.len ^ SECRET_0)
    }
}

/// Deterministic 64-bit hash of an arbitrary byte slice (used for `SymId` interning).
#[inline]
pub fn stable_hash_bytes(domain: u64, bytes: &[u8]) -> u64 {
    let mut h = StableHasher::new(domain);
    h.write_bytes(bytes);
    h.finish()
}

/// Deterministic 64-bit hash of a `u32` slice.
#[inline]
pub fn stable_hash_u32_slice(domain: u64, words: &[u32]) -> u64 {
    let mut h = StableHasher::new(domain);
    h.write_u32_slice(words);
    h.finish()
}

/// Deterministic 256-bit SHA-256 content digest.
#[inline]
pub fn content_sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes)
}

/// Deterministic 128-bit truncated SHA-256 content digest (big-endian head of SHA-256).
#[inline]
pub fn content_hash128(bytes: &[u8]) -> u128 {
    let digest = Sha256::digest(bytes);
    let mut head = [0u8; 16];
    head.copy_from_slice(&digest[..16]);
    u128::from_be_bytes(head)
}

/// Domain constants for distinct hash namespaces inside `SemanticPool`.
pub mod domains {
    pub const TERM: u64 = 0x5445_524d_0001; // "TERM"

    pub const SYM: u64 = 0x5359_4d42_0002; // "SYMB"

    pub const RUNTIME_ENV: u64 = 0x5245_4e56_0003; // "RENV"

    pub const MEMO_CALL: u64 = 0x4d45_4d4f_0004; // "MEMO"

    pub const OPEN_KEY: u64 = 0x4f50_454e_0005; // "OPEN"
}
