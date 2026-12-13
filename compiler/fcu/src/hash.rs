//! Fixed-seed, cross-process deterministic hashing utilities for `Fcu`, `SwissTable`,
//! `DepGraph`, `FnVerificationSummary`, and `.flimg` integrity checksums.
//!
//! Never uses `RandomState`; produces identical digests across processes, thread counts,
//! and runs.

pub mod term;

use flurry_hash::Sha256;

const SECRET0: u64 = 0xa076_1d64_78bd_642f;

const SECRET1: u64 = 0xe703_7ed1_a0b4_28db;

const SECRET2: u64 = 0x8ebc_6af0_9c88_c6e3;

const SECRET3: u64 = 0x5899_65cc_7537_4cc3;

const SEED_EXPORT: u64 = 0x464c_5552_5259_4558; // "FLURRYEX"

const SEED_IMPL: u64 = 0x464c_5552_5259_494d; // "FLURRYIM"

const SEED_CHUNK: u64 = 0x464c_494d_4348_4b31; // "FLIMCHK1"

const SEED_HEADER: u64 = 0x464c_494d_4844_5231; // "FLIMHDR1"

#[inline(always)]
fn wymix(a: u64, b: u64) -> u64 {
    let full = (a as u128).wrapping_mul(b as u128);
    (full as u64) ^ ((full >> 64) as u64)
}

#[inline(always)]
fn read_u64_le(bytes: &[u8]) -> u64 {
    u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ])
}

#[inline(always)]
fn read_u32_le(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

/// Fast fixed-seed deterministic 64-bit hash (wyhash-style 128-bit multiply-xor mix).
#[inline]
pub fn stable_hash64(seed: u64, bytes: &[u8]) -> u64 {
    let mut s = seed ^ wymix(seed ^ SECRET0, SECRET1);
    let len = bytes.len();
    let (a, b) = if len <= 16 {
        if len >= 4 {
            let lo = read_u32_le(&bytes[0..4]) as u64;
            let hi = read_u32_le(&bytes[len - 4..len]) as u64;
            let mid_off = (len >> 3) << 2;
            let mid_lo = read_u32_le(&bytes[mid_off..mid_off + 4]) as u64;
            let mid_hi = read_u32_le(&bytes[len - 4 - mid_off..len - mid_off]) as u64;
            ((lo << 32) | mid_lo, (hi << 32) | mid_hi)
        } else if len > 0 {
            let x = ((bytes[0] as u64) << 16)
                | ((bytes[len >> 1] as u64) << 8)
                | (bytes[len - 1] as u64);
            (x, 0)
        } else {
            (0, 0)
        }
    } else {
        let mut idx = 0usize;
        let mut rem = len;
        if rem > 48 {
            let mut s1 = s;
            let mut s2 = s;
            while rem > 48 {
                s = wymix(
                    read_u64_le(&bytes[idx..idx + 8]) ^ SECRET1,
                    read_u64_le(&bytes[idx + 8..idx + 16]) ^ s,
                );
                s1 = wymix(
                    read_u64_le(&bytes[idx + 16..idx + 24]) ^ SECRET2,
                    read_u64_le(&bytes[idx + 24..idx + 32]) ^ s1,
                );
                s2 = wymix(
                    read_u64_le(&bytes[idx + 32..idx + 40]) ^ SECRET3,
                    read_u64_le(&bytes[idx + 40..idx + 48]) ^ s2,
                );
                idx += 48;
                rem -= 48;
            }
            s ^= s1 ^ s2;
        }
        while rem > 16 {
            s = wymix(
                read_u64_le(&bytes[idx..idx + 8]) ^ SECRET1,
                read_u64_le(&bytes[idx + 8..idx + 16]) ^ s,
            );
            idx += 16;
            rem -= 16;
        }
        (
            read_u64_le(&bytes[len - 16..len - 8]),
            read_u64_le(&bytes[len - 8..len]),
        )
    };
    let a = a ^ SECRET1;
    let b = b ^ s;
    let full = (a as u128).wrapping_mul(b as u128);
    wymix(
        (full as u64) ^ SECRET0 ^ (len as u64),
        ((full >> 64) as u64) ^ SECRET1,
    )
}

/// Deterministic 128-bit hash (two domain-separated independent 64-bit lanes).
#[inline]
pub fn stable_hash128(seed: u64, bytes: &[u8]) -> [u8; 16] {
    let lo = stable_hash64(seed, bytes);
    let hi = stable_hash64(seed ^ SECRET2 ^ (bytes.len() as u64).rotate_left(17), bytes);
    let mut out = [0u8; 16];
    out[0..8].copy_from_slice(&lo.to_le_bytes());
    out[8..16].copy_from_slice(&hi.to_le_bytes());
    out
}

/// Deterministic 64-bit hash for a `(mod_local: u32, name: &str)` export SwissTable key.
#[inline]
pub fn hash_export_key(mod_local: u32, name: &str) -> u64 {
    let seed = SEED_EXPORT ^ wymix(mod_local as u64, SECRET1);
    stable_hash64(seed, name.as_bytes())
}

/// Deterministic 64-bit hash for an `(trait_hash: [u8; 16], head_hash: [u8; 16])` impl SwissTable key.
#[inline]
pub fn hash_impl_key(trait_hash: [u8; 16], head_hash: [u8; 16]) -> u64 {
    let mut buf = [0u8; 32];
    buf[0..16].copy_from_slice(&trait_hash);
    buf[16..32].copy_from_slice(&head_hash);
    stable_hash64(SEED_IMPL, &buf)
}

/// Deterministic 64-bit hash for two `u64` words (e.g. `(trait_id, head_key)` in-memory lookup).
#[inline(always)]
pub fn hash_u64_pair(a: u64, b: u64) -> u64 {
    wymix(a ^ SECRET0, b ^ SECRET1) ^ SECRET2
}

/// Deterministic 64-bit checksum for a 64 KiB `.flimg` page block.
#[inline]
pub fn flimg_chunk_checksum(chunk_index: u32, bytes: &[u8]) -> u64 {
    let seed = SEED_CHUNK ^ ((chunk_index as u64).wrapping_mul(SECRET3));
    stable_hash64(seed, bytes)
}

/// Deterministic 128-bit checksum for `.flimg` header bytes.
#[inline]
pub fn flimg_header_checksum(header_prefix: &[u8]) -> [u8; 16] {
    stable_hash128(SEED_HEADER, header_prefix)
}

/// Cryptographic 256-bit SHA-256 digest via `flurry_hash` for content-addressed file keys.
#[inline]
pub fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes)
}

/// Incremental deterministic 128-bit fingerprint builder for `FnVerificationSummary` and `DepGraph`.
#[derive(Clone, Debug)]
pub struct FingerprintBuilder {
    hasher: Sha256,
}

impl Default for FingerprintBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl FingerprintBuilder {
    #[inline]
    pub fn new() -> Self {
        Self {
            hasher: Sha256::new(),
        }
    }

    #[inline]
    pub fn update_bytes(&mut self, bytes: &[u8]) {
        self.hasher.update(bytes);
    }

    #[inline]
    pub fn update_u8(&mut self, v: u8) {
        self.hasher.update_u8(v);
    }

    #[inline]
    pub fn update_u32(&mut self, v: u32) {
        self.hasher.update_u32(v);
    }

    #[inline]
    pub fn update_u64(&mut self, v: u64) {
        self.hasher.update_u64(v);
    }

    #[inline]
    pub fn update_u32_slice(&mut self, words: &[u32]) {
        self.hasher.update_u32(words.len() as u32);
        for &w in words {
            self.hasher.update_u32(w);
        }
    }

    #[inline]
    pub fn finish_128(self) -> [u8; 16] {
        let digest = self.hasher.finalize();
        let mut out = [0u8; 16];
        out.copy_from_slice(&digest[0..16]);
        out
    }

    #[inline]
    pub fn finish_256(self) -> [u8; 32] {
        self.hasher.finalize()
    }
}
