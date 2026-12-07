//! Content-addressed package snapshot caching, closed-upstream partitioning,
//! and parallel SCC wave scheduling for package-level incremental builds.
//!
//! This module provides Layer 1 of package-level incremental compilation:
//! - Deterministic FIPS 180-4 SHA-256 fingerprinting (no external crate deps)
//! - Checked length-bounded binary encoding helpers for `.flpkg` snapshots
//! - Closed-upstream DAG partitioning (`partition_closed_upstream`)
//! - Tarjan SCC condensation + topological wave scheduling (`schedule_package_waves`)
//! - Scoped multi-threaded wave & source-hashing execution (`parallel_map_ordered`,
//!   `execute_build_plan_parallel`) with deterministic output ordering and first-error
//!   reporting regardless of worker thread count
//! - Two-tier storage: thread-safe in-process LRU (`MemoryPackageCache`) and
//!   atomic content-addressed `.flpkg` disk cache (`DiskPackageCache`).

use crate::packages::SourcePackage;
use lex::Symbol;
use parse::ast::{Ast, NodeKind};
use rustc_span::{BytePos, DUMMY_SP, Span};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

const MAX_CODEC_BYTES: usize = 256 * 1024 * 1024;

const MAX_CODEC_ELEMENTS: usize = MAX_CODEC_BYTES / 4;

const DISK_MAGIC: [u8; 4] = *b"FLPK";

const DISK_FORMAT_VERSION: u32 = 2;

const KEY_DOMAIN_V1: &[u8] = b"flurry-pkg-snapshot-key-v1";

const PARSED_PKG_KEY_DOMAIN_V2: &[u8] = b"flurry-parsed-pkg-v2";

const PARSED_PKG_CODEC_VERSION: u32 = 1;

const VERIFIED_UPSTREAM_CODEC_VERSION: u32 = 4;

const VERIFIED_CHECK_CODEC_VERSION: u32 = 2;

const STAGE4_AST_CACHE_CODEC_VERSION: u32 = 1;

const RESOLVED_EXPORT_SNAPSHOT_CODEC_VERSION: u32 = 1;

const STAGE4_KEY_DOMAIN_V1: &[u8] = b"flurry-stage4-ast-cache-v1";

const RESOLVED_BASE_KEY_DOMAIN_V1: &[u8] = b"flurry-resolved-base-v1";

const HIR_BASE_KEY_DOMAIN_V1: &[u8] = b"flurry-hir-base-v1";

const RESOLVED_EXPORT_KEY_DOMAIN_V1: &[u8] = b"flurry-resolved-export-snapshot-v1";

const ELABORATED_BASE_KEY_DOMAIN_V1: &[u8] = b"flurry-elaborated-base-v1";

const VERIFIED_CHECK_KEY_DOMAIN_V1: &[u8] = b"flurry-verified-check-v1";

const WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Deterministic FIPS 180-4 SHA-256
// ---------------------------------------------------------------------------

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

#[derive(Clone, Debug)]
pub struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffer_len: usize,
    total_len: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buffer: [0u8; 64],
            buffer_len: 0,
            total_len: 0,
        }
    }

    pub fn hash(data: &[u8]) -> [u8; 32] {
        let mut hasher = Self::new();
        hasher.update(data);
        hasher.finalize()
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self
            .total_len
            .checked_add(data.len() as u64)
            .expect("sha256 total byte length overflow");
        if self.buffer_len > 0 {
            let needed = 64 - self.buffer_len;
            if data.len() < needed {
                self.buffer[self.buffer_len..self.buffer_len + data.len()].copy_from_slice(data);
                self.buffer_len += data.len();
                return;
            }
            self.buffer[self.buffer_len..64].copy_from_slice(&data[..needed]);
            let block = self.buffer;
            compress_block(&mut self.state, &block);
            self.buffer_len = 0;
            data = &data[needed..];
        }
        while data.len() >= 64 {
            let (block, rest) = data.split_at(64);
            let block: &[u8; 64] = block.try_into().expect("64-byte slice");
            compress_block(&mut self.state, block);
            data = rest;
        }
        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
            self.buffer_len = data.len();
        }
    }

    pub fn update_len_prefixed(&mut self, bytes: &[u8]) {
        self.update(&(bytes.len() as u64).to_le_bytes());
        self.update(bytes);
    }

    pub fn update_str(&mut self, text: &str) {
        self.update_len_prefixed(text.as_bytes());
    }

    pub fn update_os_str(&mut self, value: &std::ffi::OsStr) {
        self.update_len_prefixed(value.as_encoded_bytes());
    }

    pub fn update_u8(&mut self, value: u8) {
        self.update(&[value]);
    }

    pub fn update_u32(&mut self, value: u32) {
        self.update(&value.to_le_bytes());
    }

    pub fn update_u64(&mut self, value: u64) {
        self.update(&value.to_le_bytes());
    }

    pub fn update_bool(&mut self, value: bool) {
        self.update(&[u8::from(value)]);
    }

    pub fn finalize(mut self) -> [u8; 32] {
        let total_bits = self.total_len.wrapping_mul(8);
        self.update(&[0x80]);
        if self.buffer_len > 56 {
            self.buffer[self.buffer_len..64].fill(0);
            let block = self.buffer;
            compress_block(&mut self.state, &block);
            self.buffer_len = 0;
        }
        self.buffer[self.buffer_len..56].fill(0);
        self.buffer[56..64].copy_from_slice(&total_bits.to_be_bytes());
        let final_block = self.buffer;
        compress_block(&mut self.state, &final_block);

        let mut digest = [0u8; 32];
        for (index, word) in self.state.iter().enumerate() {
            digest[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        digest
    }
}

fn compress_block(state: &mut [u32; 8], block: &[u8; 64]) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("sha")
        && std::arch::is_x86_feature_detected!("ssse3")
        && std::arch::is_x86_feature_detected!("sse4.1")
    {
        // SAFETY: CPU feature flags `sha`, `ssse3`, and `sse4.1` were just verified.
        unsafe {
            compress_block_shani(state, block);
        }
        return;
    }
    compress_block_scalar(state, block);
}

fn compress_block_scalar(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0u32; 64];
    for (i, word) in w.iter_mut().take(16).enumerate() {
        let base = i * 4;
        *word = u32::from_be_bytes([
            block[base],
            block[base + 1],
            block[base + 2],
            block[base + 3],
        ]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let temp1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(SHA256_K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let temp2 = s0.wrapping_add(maj);

        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(temp1);
        d = c;
        c = b;
        b = a;
        a = temp1.wrapping_add(temp2);
    }

    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
    state[5] = state[5].wrapping_add(f);
    state[6] = state[6].wrapping_add(g);
    state[7] = state[7].wrapping_add(h);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sha,ssse3,sse4.1")]
unsafe fn compress_block_shani(state: &mut [u32; 8], block: &[u8; 64]) {
    use core::arch::x86_64::*;

    unsafe {
        let shuf_mask = _mm_set_epi64x(
            0x0c0d_0e0f_0809_0a0b_u64 as i64,
            0x0405_0607_0001_0203_u64 as i64,
        );
        let tmp = _mm_loadu_si128(state.as_ptr() as *const __m128i);
        let mut state1 = _mm_loadu_si128(state.as_ptr().add(4) as *const __m128i);

        let tmp = _mm_shuffle_epi32(tmp, 0xB1);
        state1 = _mm_shuffle_epi32(state1, 0x1B);
        let mut state0 = _mm_alignr_epi8(tmp, state1, 8);
        state1 = _mm_blend_epi16(state1, tmp, 0xF0);

        let abef_save = state0;
        let cdgh_save = state1;

        let mut msg0 =
            _mm_shuffle_epi8(_mm_loadu_si128(block.as_ptr() as *const __m128i), shuf_mask);
        let mut msg1 = _mm_shuffle_epi8(
            _mm_loadu_si128(block.as_ptr().add(16) as *const __m128i),
            shuf_mask,
        );
        let mut msg2 = _mm_shuffle_epi8(
            _mm_loadu_si128(block.as_ptr().add(32) as *const __m128i),
            shuf_mask,
        );
        let mut msg3 = _mm_shuffle_epi8(
            _mm_loadu_si128(block.as_ptr().add(48) as *const __m128i),
            shuf_mask,
        );

        macro_rules! rounds4 {
            ($msg:expr, $k0:expr, $k1:expr, $k2:expr, $k3:expr) => {{
                let msg = _mm_add_epi32(
                    $msg,
                    _mm_set_epi32($k3 as i32, $k2 as i32, $k1 as i32, $k0 as i32),
                );
                state1 = _mm_sha256rnds2_epu32(state1, state0, msg);
                let msg = _mm_shuffle_epi32(msg, 0x0E);
                state0 = _mm_sha256rnds2_epu32(state0, state1, msg);
            }};
        }

        macro_rules! schedule {
            ($m0:ident, $m1:ident, $m2:ident, $m3:ident) => {{
                $m0 = _mm_sha256msg1_epu32($m0, $m1);
                let t = _mm_alignr_epi8($m3, $m2, 4);
                $m0 = _mm_add_epi32($m0, t);
                $m0 = _mm_sha256msg2_epu32($m0, $m3);
            }};
        }

        rounds4!(msg0, SHA256_K[0], SHA256_K[1], SHA256_K[2], SHA256_K[3]);
        schedule!(msg0, msg1, msg2, msg3);
        rounds4!(msg1, SHA256_K[4], SHA256_K[5], SHA256_K[6], SHA256_K[7]);
        schedule!(msg1, msg2, msg3, msg0);
        rounds4!(msg2, SHA256_K[8], SHA256_K[9], SHA256_K[10], SHA256_K[11]);
        schedule!(msg2, msg3, msg0, msg1);
        rounds4!(msg3, SHA256_K[12], SHA256_K[13], SHA256_K[14], SHA256_K[15]);
        schedule!(msg3, msg0, msg1, msg2);

        rounds4!(msg0, SHA256_K[16], SHA256_K[17], SHA256_K[18], SHA256_K[19]);
        schedule!(msg0, msg1, msg2, msg3);
        rounds4!(msg1, SHA256_K[20], SHA256_K[21], SHA256_K[22], SHA256_K[23]);
        schedule!(msg1, msg2, msg3, msg0);
        rounds4!(msg2, SHA256_K[24], SHA256_K[25], SHA256_K[26], SHA256_K[27]);
        schedule!(msg2, msg3, msg0, msg1);
        rounds4!(msg3, SHA256_K[28], SHA256_K[29], SHA256_K[30], SHA256_K[31]);
        schedule!(msg3, msg0, msg1, msg2);

        rounds4!(msg0, SHA256_K[32], SHA256_K[33], SHA256_K[34], SHA256_K[35]);
        schedule!(msg0, msg1, msg2, msg3);
        rounds4!(msg1, SHA256_K[36], SHA256_K[37], SHA256_K[38], SHA256_K[39]);
        schedule!(msg1, msg2, msg3, msg0);
        rounds4!(msg2, SHA256_K[40], SHA256_K[41], SHA256_K[42], SHA256_K[43]);
        schedule!(msg2, msg3, msg0, msg1);
        rounds4!(msg3, SHA256_K[44], SHA256_K[45], SHA256_K[46], SHA256_K[47]);
        schedule!(msg3, msg0, msg1, msg2);

        rounds4!(msg0, SHA256_K[48], SHA256_K[49], SHA256_K[50], SHA256_K[51]);
        rounds4!(msg1, SHA256_K[52], SHA256_K[53], SHA256_K[54], SHA256_K[55]);
        rounds4!(msg2, SHA256_K[56], SHA256_K[57], SHA256_K[58], SHA256_K[59]);
        rounds4!(msg3, SHA256_K[60], SHA256_K[61], SHA256_K[62], SHA256_K[63]);

        state0 = _mm_add_epi32(state0, abef_save);
        state1 = _mm_add_epi32(state1, cdgh_save);

        let tmp = _mm_shuffle_epi32(state0, 0x1B);
        state1 = _mm_shuffle_epi32(state1, 0xB1);
        state0 = _mm_blend_epi16(tmp, state1, 0xF0);
        state1 = _mm_alignr_epi8(state1, tmp, 8);

        _mm_storeu_si128(state.as_mut_ptr() as *mut __m128i, state0);
        _mm_storeu_si128(state.as_mut_ptr().add(4) as *mut __m128i, state1);
    }
}

#[inline]
fn mix64(x: u64, k: u64) -> u64 {
    let full = (x as u128).wrapping_mul(k as u128);
    (full as u64) ^ ((full >> 64) as u64)
}

/// Fast 256-bit (4-lane 64-bit) non-cryptographic integrity checksum for `.flpkg`
/// v2 disk payloads. Cache addressing still uses SHA-256 `PackageSnapshotKey`;
/// this checksum verifies on-disk payload integrity with full avalanche at ~100x
/// lower CPU cost than scalar SHA-256.
fn fast_payload_checksum(payload: &[u8]) -> [u8; 32] {
    const K0: u64 = 0x9e37_79b9_7f4a_7c15;
    const K1: u64 = 0xbf58_476d_1ce4_e5b9;
    const K2: u64 = 0x94d0_49bb_1331_11eb;
    const K3: u64 = 0xd6e8_feb8_6659_fd93;

    let len = payload.len() as u64;
    let mut h0 = len ^ K0;
    let mut h1 = len.rotate_left(17) ^ K1;
    let mut h2 = len.rotate_left(33) ^ K2;
    let mut h3 = len.rotate_left(49) ^ K3;

    let mut chunks = payload.chunks_exact(32);
    for chunk in &mut chunks {
        let w0 = u64::from_le_bytes(chunk[0..8].try_into().unwrap());
        let w1 = u64::from_le_bytes(chunk[8..16].try_into().unwrap());
        let w2 = u64::from_le_bytes(chunk[16..24].try_into().unwrap());
        let w3 = u64::from_le_bytes(chunk[24..32].try_into().unwrap());
        h0 = mix64(h0 ^ w0, K1).rotate_left(27).wrapping_add(h1);
        h1 = mix64(h1 ^ w1, K2).rotate_left(31).wrapping_add(h2);
        h2 = mix64(h2 ^ w2, K3).rotate_left(29).wrapping_add(h3);
        h3 = mix64(h3 ^ w3, K0).rotate_left(23).wrapping_add(h0);
    }

    let mut rem = chunks.remainder();
    let mut lane = 0usize;
    while rem.len() >= 8 {
        let w = u64::from_le_bytes(rem[..8].try_into().unwrap());
        match lane & 3 {
            0 => h0 = mix64(h0 ^ w, K1),
            1 => h1 = mix64(h1 ^ w, K2),
            2 => h2 = mix64(h2 ^ w, K3),
            _ => h3 = mix64(h3 ^ w, K0),
        }
        lane += 1;
        rem = &rem[8..];
    }
    if !rem.is_empty() {
        let mut tail = [0u8; 8];
        tail[..rem.len()].copy_from_slice(rem);
        let w = u64::from_le_bytes(tail);
        h0 = mix64(h0 ^ w ^ ((rem.len() as u64) << 56), K2);
    }

    let m0 = mix64(h0 ^ h2.rotate_left(13) ^ len, K1);
    let m1 = mix64(h1 ^ h3.rotate_left(19) ^ m0, K2);
    let m2 = mix64(h2 ^ m0.rotate_left(23) ^ m1, K3);
    let m3 = mix64(h3 ^ m1.rotate_left(29) ^ m2, K0);
    let f0 = mix64(m0 ^ m3, K3);
    let f1 = mix64(m1 ^ m2, K0);
    let f2 = mix64(m2 ^ f0, K1);
    let f3 = mix64(m3 ^ f1, K2);

    let mut out = [0u8; 32];
    out[0..8].copy_from_slice(&f0.to_le_bytes());
    out[8..16].copy_from_slice(&f1.to_le_bytes());
    out[16..24].copy_from_slice(&f2.to_le_bytes());
    out[24..32].copy_from_slice(&f3.to_le_bytes());
    out
}

// ---------------------------------------------------------------------------
// Checked Binary Codec
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CodecError {
    UnexpectedEof,
    InvalidUtf8,
    LengthLimitExceeded,
    InvalidTag(u8),
    InvalidStructure(&'static str),
}

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof => f.write_str("unexpected end of package cache stream"),
            Self::InvalidUtf8 => f.write_str("invalid UTF-8 string in package cache stream"),
            Self::LengthLimitExceeded => {
                f.write_str("slice length exceeds maximum allowed snapshot bound")
            }
            Self::InvalidTag(tag) => write!(f, "invalid enum tag {tag} in package cache stream"),
            Self::InvalidStructure(reason) => {
                write!(f, "invalid package snapshot structure: {reason}")
            }
        }
    }
}

impl std::error::Error for CodecError {}

#[derive(Clone, Debug, Default)]
pub struct BinaryWriter {
    buf: Vec<u8>,
}

impl BinaryWriter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn into_vec(self) -> Vec<u8> {
        self.buf
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.buf
    }

    pub fn write_u8(&mut self, value: u8) {
        self.buf.push(value);
    }

    pub fn write_bool(&mut self, value: bool) {
        self.write_u8(u8::from(value));
    }

    pub fn write_u32(&mut self, value: u32) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    pub fn write_u64(&mut self, value: u64) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    pub fn write_array32(&mut self, value: &[u8; 32]) {
        self.buf.extend_from_slice(value);
    }

    pub fn write_bytes(&mut self, bytes: &[u8]) {
        self.write_u64(bytes.len() as u64);
        self.buf.extend_from_slice(bytes);
    }

    pub fn write_str(&mut self, text: &str) {
        self.write_bytes(text.as_bytes());
    }
}

pub struct BinaryReader<'a> {
    data: &'a [u8],
    offset: usize,
}

impl<'a> BinaryReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, offset: 0 }
    }

    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.offset)
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], CodecError> {
        let end = self
            .offset
            .checked_add(len)
            .ok_or(CodecError::LengthLimitExceeded)?;
        if end > self.data.len() {
            return Err(CodecError::UnexpectedEof);
        }
        let slice = &self.data[self.offset..end];
        self.offset = end;
        Ok(slice)
    }

    pub fn read_u8(&mut self) -> Result<u8, CodecError> {
        Ok(self.take(1)?[0])
    }

    pub fn read_bool(&mut self) -> Result<bool, CodecError> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(CodecError::InvalidTag(other)),
        }
    }

    pub fn read_u32(&mut self) -> Result<u32, CodecError> {
        let bytes: [u8; 4] = self
            .take(4)?
            .try_into()
            .map_err(|_| CodecError::UnexpectedEof)?;
        Ok(u32::from_le_bytes(bytes))
    }

    pub fn read_u64(&mut self) -> Result<u64, CodecError> {
        let bytes: [u8; 8] = self
            .take(8)?
            .try_into()
            .map_err(|_| CodecError::UnexpectedEof)?;
        Ok(u64::from_le_bytes(bytes))
    }

    pub fn read_array32(&mut self) -> Result<[u8; 32], CodecError> {
        self.take(32)?
            .try_into()
            .map_err(|_| CodecError::UnexpectedEof)
    }

    pub fn read_bytes(&mut self) -> Result<&'a [u8], CodecError> {
        let raw_len = self.read_u64()?;
        let len = usize::try_from(raw_len).map_err(|_| CodecError::LengthLimitExceeded)?;
        if len > MAX_CODEC_BYTES {
            return Err(CodecError::LengthLimitExceeded);
        }
        self.take(len)
    }

    pub fn read_str(&mut self) -> Result<&'a str, CodecError> {
        let bytes = self.read_bytes()?;
        std::str::from_utf8(bytes).map_err(|_| CodecError::InvalidUtf8)
    }
}

// ---------------------------------------------------------------------------
// Deterministic Parallel Execution Primitives
// ---------------------------------------------------------------------------

/// Determine worker concurrency from explicit override, `LUNA_JOBS`, or host CPU count.
pub fn resolve_jobs(explicit: Option<usize>) -> usize {
    explicit
        .filter(|&jobs| jobs > 0)
        .or_else(|| {
            std::env::var("LUNA_JOBS")
                .ok()
                .and_then(|raw| raw.trim().parse::<usize>().ok())
                .filter(|&jobs| jobs > 0)
        })
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(usize::from)
                .unwrap_or(1)
        })
        .clamp(1, 64)
}

struct ActivePoolJob {
    generation: u64,
    trampoline: fn(*const ()),
    data: *const (),
    target_helpers: usize,
    claimed_helpers: usize,
    remaining_helpers: usize,
}

// SAFETY: `data` points to a `Sync` closure reference on the calling thread's
// stack, and `ScopedWorkerPool::run` blocks on `done_cvar` until every helper
// has finished executing `trampoline(data)` (even if the caller or a helper
// panics).
unsafe impl Send for ActivePoolJob {}

struct PoolState {
    generation: u64,
    active: Option<ActivePoolJob>,
    panic: Option<Box<dyn std::any::Any + Send>>,
}

struct ScopedWorkerPool {
    dispatch_lock: Mutex<()>,
    spawned: Mutex<usize>,
    shared: Arc<(Mutex<PoolState>, Condvar, Condvar)>,
}

thread_local! {
    static IN_SCOPED_POOL_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl ScopedWorkerPool {
    fn global() -> &'static Self {
        static POOL: OnceLock<ScopedWorkerPool> = OnceLock::new();
        POOL.get_or_init(|| Self {
            dispatch_lock: Mutex::new(()),
            spawned: Mutex::new(0),
            shared: Arc::new((
                Mutex::new(PoolState {
                    generation: 0,
                    active: None,
                    panic: None,
                }),
                Condvar::new(),
                Condvar::new(),
            )),
        })
    }

    fn ensure_workers(&self, needed: usize) -> usize {
        let mut spawned = self
            .spawned
            .lock()
            .expect("worker pool spawn lock poisoned");
        while *spawned < needed {
            let shared = Arc::clone(&self.shared);
            let builder = std::thread::Builder::new().stack_size(WORKER_STACK_BYTES);
            let Ok(_) = builder.spawn(move || {
                IN_SCOPED_POOL_WORKER.with(|flag| flag.set(true));
                let (state_lock, work_cvar, done_cvar) = &*shared;
                let mut last_gen = 0u64;
                loop {
                    let (trampoline, data, job_gen) = {
                        let mut guard = state_lock.lock().expect("worker pool state poisoned");
                        loop {
                            if let Some(job) = guard.active.as_mut()
                                && job.generation != last_gen
                                && job.claimed_helpers < job.target_helpers
                            {
                                job.claimed_helpers += 1;
                                break (job.trampoline, job.data, job.generation);
                            }
                            guard = work_cvar
                                .wait(guard)
                                .expect("worker pool work_cvar poisoned");
                        }
                    };
                    last_gen = job_gen;
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        trampoline(data);
                    }));
                    let mut guard = state_lock.lock().expect("worker pool state poisoned");
                    if let Err(payload) = result
                        && guard.panic.is_none()
                    {
                        guard.panic = Some(payload);
                    }
                    if let Some(job) = guard.active.as_mut() {
                        job.remaining_helpers -= 1;
                        if job.remaining_helpers == 0 {
                            done_cvar.notify_one();
                        }
                    }
                }
            }) else {
                break;
            };
            *spawned += 1;
        }
        *spawned
    }

    /// Try to run `f` across `worker_count` threads (the calling thread plus
    /// `worker_count - 1` persistent helper threads). Returns `false` if this
    /// call is re-entrant or another thread is already dispatching on the pool,
    /// allowing the caller to fall back cleanly to `std::thread::scope`.
    fn try_run<F: Fn() + Sync>(&self, worker_count: usize, f: &F) -> bool {
        if IN_SCOPED_POOL_WORKER.with(|flag| flag.get()) {
            return false;
        }
        let Ok(_dispatch_guard) = self.dispatch_lock.try_lock() else {
            return false;
        };
        let requested_helpers = worker_count.saturating_sub(1);
        if requested_helpers == 0 {
            f();
            return true;
        }
        let available_helpers = self.ensure_workers(requested_helpers);
        let helpers = requested_helpers.min(available_helpers);
        if helpers == 0 {
            f();
            return true;
        }

        fn call_fn<F: Fn() + Sync>(ptr: *const ()) {
            // SAFETY: `ptr` originates from `f: &F` in `try_run` and remains
            // valid until `remaining_helpers == 0` is signaled on `done_cvar`.
            let func = unsafe { &*(ptr as *const F) };
            func();
        }

        struct ActiveJobGuard<'a> {
            shared: &'a (Mutex<PoolState>, Condvar, Condvar),
            completed: bool,
        }

        impl<'a> ActiveJobGuard<'a> {
            fn finish_and_take_panic(&mut self) -> Option<Box<dyn std::any::Any + Send>> {
                self.completed = true;
                let (state_lock, _, done_cvar) = self.shared;
                let mut guard = state_lock
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                while guard
                    .active
                    .as_ref()
                    .is_some_and(|job| job.remaining_helpers > 0)
                {
                    guard = done_cvar
                        .wait(guard)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                guard.active = None;
                guard.panic.take()
            }
        }

        impl Drop for ActiveJobGuard<'_> {
            fn drop(&mut self) {
                if !self.completed {
                    let _ = self.finish_and_take_panic();
                }
            }
        }

        let (state_lock, work_cvar, _done_cvar) = &*self.shared;
        {
            let mut guard = state_lock.lock().expect("worker pool state poisoned");
            guard.generation = guard.generation.wrapping_add(1).max(1);
            let generation = guard.generation;
            guard.panic = None;
            guard.active = Some(ActivePoolJob {
                generation,
                trampoline: call_fn::<F>,
                data: (f as *const F) as *const (),
                target_helpers: helpers,
                claimed_helpers: 0,
                remaining_helpers: helpers,
            });
            work_cvar.notify_all();
        }
        // RAII guard ensures helper threads finish before stack-borrowed `f: &F`
        // can ever be invalidated, even if an unexpected unwind occurs.
        let mut active_guard = ActiveJobGuard {
            shared: &self.shared,
            completed: false,
        };

        let caller_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        let worker_panic = active_guard.finish_and_take_panic();

        if let Err(payload) = caller_result {
            std::panic::resume_unwind(payload);
        }
        if let Some(payload) = worker_panic {
            std::panic::resume_unwind(payload);
        }
        true
    }
}

/// Run `f` across `worker_count` threads (the calling thread plus
/// `worker_count - 1` persistent pool workers), falling back cleanly to
/// `std::thread::scope` when nested or contended.
pub(crate) fn run_in_scoped_pool<F: Fn() + Sync>(worker_count: usize, f: &F) {
    if worker_count <= 1 {
        f();
        return;
    }
    if !ScopedWorkerPool::global().try_run(worker_count, f) {
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(worker_count.saturating_sub(1));
            for _ in 1..worker_count {
                let builder = std::thread::Builder::new().stack_size(WORKER_STACK_BYTES);
                let handle = builder
                    .spawn_scoped(scope, f)
                    .expect("failed to spawn package-cache worker thread");
                handles.push(handle);
            }
            f();
            for handle in handles {
                handle.join().expect("package-cache worker thread panicked");
            }
        });
    }
}

/// Execute `f` over `items` with up to `jobs` scoped worker threads while
/// guaranteeing output order and returning the deterministic earliest-index error.
pub fn parallel_map_ordered<T, R, E, F>(items: &[T], jobs: usize, f: F) -> Result<Vec<R>, E>
where
    T: Sync,
    R: Send,
    E: Send,
    F: Fn(&T) -> Result<R, E> + Sync,
{
    if items.is_empty() {
        return Ok(Vec::new());
    }
    if jobs <= 1 || items.len() == 1 {
        let mut results = Vec::with_capacity(items.len());
        for item in items {
            results.push(f(item)?);
        }
        return Ok(results);
    }

    let worker_count = jobs.min(items.len()).max(1);
    let next_index = AtomicUsize::new(0);
    let earliest_error = AtomicUsize::new(usize::MAX);
    let slots: Vec<Mutex<Option<Result<R, E>>>> =
        (0..items.len()).map(|_| Mutex::new(None)).collect();

    let run_worker = || loop {
        let idx = next_index.fetch_add(1, Ordering::Relaxed);
        if idx >= items.len() {
            break;
        }
        if idx > earliest_error.load(Ordering::Acquire) {
            break;
        }
        let outcome = f(&items[idx]);
        let failed = outcome.is_err();
        *slots[idx].lock().expect("parallel slot lock poisoned") = Some(outcome);
        if failed {
            earliest_error.fetch_min(idx, Ordering::Release);
        }
    };

    run_in_scoped_pool(worker_count, &run_worker);

    let mut ordered = Vec::with_capacity(items.len());
    for slot in slots {
        let item = slot
            .into_inner()
            .expect("parallel slot lock poisoned")
            .expect("completed item slot must be populated unless an earlier error aborted it");
        ordered.push(item?);
    }
    Ok(ordered)
}

// ---------------------------------------------------------------------------
// Closed-Upstream Partitioner & Tarjan SCC Parallel Wave Scheduler
// ---------------------------------------------------------------------------

/// Result of splitting a package graph around `primary` into an upward-closed
/// upstream set `B` (zero transitive dependencies on `primary`) and downstream `D`.
#[derive(Clone, Debug)]
pub struct UpstreamPartition {
    pub upstream: Vec<u32>,
    pub downstream: Vec<u32>,
    pub upstream_edges: Vec<resolve::DependencyEdge>,
    pub cross_and_downstream_edges: Vec<resolve::DependencyEdge>,
}

/// Partition `packages` into `(upstream, downstream)` around `primary`.
///
/// Any package that is `primary` or transitively depends on `primary` belongs to
/// `downstream`. All remaining packages have no dependency path to `primary`
/// or `downstream` and form an upward-closed cacheable upstream base.
pub fn partition_closed_upstream(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
    primary: u32,
) -> UpstreamPartition {
    let mut reverse_deps: HashMap<u32, Vec<u32>> = HashMap::new();
    for edge in dependencies {
        reverse_deps
            .entry(edge.provider)
            .or_default()
            .push(edge.requester);
    }

    let mut downstream_set = BTreeSet::new();
    let mut queue = VecDeque::new();
    if packages.iter().any(|p| p.resolution_id == primary) {
        downstream_set.insert(primary);
        queue.push_back(primary);
    }
    while let Some(node) = queue.pop_front() {
        if let Some(dependents) = reverse_deps.get(&node) {
            for &dependent in dependents {
                if downstream_set.insert(dependent) {
                    queue.push_back(dependent);
                }
            }
        }
    }

    let mut upstream = Vec::new();
    let mut downstream = Vec::new();
    for package in packages {
        if downstream_set.contains(&package.resolution_id) {
            downstream.push(package.resolution_id);
        } else {
            upstream.push(package.resolution_id);
        }
    }

    let mut upstream_edges = Vec::new();
    let mut cross_and_downstream_edges = Vec::new();
    for edge in dependencies {
        if !downstream_set.contains(&edge.requester) && !downstream_set.contains(&edge.provider) {
            upstream_edges.push(edge.clone());
        } else {
            debug_assert!(
                downstream_set.contains(&edge.requester),
                "upstream package {} cannot depend on downstream package {}",
                edge.requester,
                edge.provider
            );
            cross_and_downstream_edges.push(edge.clone());
        }
    }

    UpstreamPartition {
        upstream,
        downstream,
        upstream_edges,
        cross_and_downstream_edges,
    }
}

/// One strongly connected component (often a single package, or a mutually
/// importing group like the 6 sysroot packages) scheduled as an atomic build unit.
#[derive(Clone, Debug)]
pub struct PackageUnit {
    pub unit_id: usize,
    pub packages: Vec<u32>,
    pub internal_edges: Vec<resolve::DependencyEdge>,
    pub dependency_units: Vec<usize>,
    pub wave: usize,
}

/// Condensed DAG of `PackageUnit`s grouped into parallel execution waves.
#[derive(Clone, Debug)]
pub struct PackageBuildPlan {
    pub units: Vec<PackageUnit>,
    pub waves: Vec<Vec<usize>>,
}

/// Condense `(packages, dependencies)` via Tarjan's SCC algorithm and assign
/// deterministic topological waves so independent units run in parallel.
pub fn schedule_package_waves(
    packages: &[SourcePackage],
    dependencies: &[resolve::DependencyEdge],
) -> PackageBuildPlan {
    let mut nodes: Vec<u32> = packages.iter().map(|p| p.resolution_id).collect();
    nodes.sort_unstable();
    nodes.dedup();
    let n = nodes.len();
    if n == 0 {
        return PackageBuildPlan {
            units: Vec::new(),
            waves: Vec::new(),
        };
    }

    let index_by_id: HashMap<u32, usize> =
        nodes.iter().enumerate().map(|(i, &id)| (id, i)).collect();
    let mut adj = vec![Vec::<usize>::new(); n];
    for edge in dependencies {
        if let (Some(&u), Some(&v)) = (
            index_by_id.get(&edge.requester),
            index_by_id.get(&edge.provider),
        ) {
            adj[u].push(v);
        }
    }
    for list in &mut adj {
        list.sort_unstable();
        list.dedup();
    }

    struct Tarjan<'a> {
        adj: &'a [Vec<usize>],
        next_index: usize,
        indices: Vec<Option<usize>>,
        lowlink: Vec<usize>,
        on_stack: Vec<bool>,
        stack: Vec<usize>,
        sccs: Vec<Vec<usize>>,
    }

    impl<'a> Tarjan<'a> {
        fn visit(&mut self, v: usize) {
            let idx = self.next_index;
            self.next_index += 1;
            self.indices[v] = Some(idx);
            self.lowlink[v] = idx;
            self.stack.push(v);
            self.on_stack[v] = true;

            for &w in &self.adj[v] {
                if self.indices[w].is_none() {
                    self.visit(w);
                    self.lowlink[v] = self.lowlink[v].min(self.lowlink[w]);
                } else if self.on_stack[w] {
                    self.lowlink[v] = self.lowlink[v].min(self.indices[w].unwrap());
                }
            }

            if self.lowlink[v] == idx {
                let mut component = Vec::new();
                while let Some(w) = self.stack.pop() {
                    self.on_stack[w] = false;
                    component.push(w);
                    if w == v {
                        break;
                    }
                }
                component.sort_unstable();
                self.sccs.push(component);
            }
        }
    }

    let mut tarjan = Tarjan {
        adj: &adj,
        next_index: 0,
        indices: vec![None; n],
        lowlink: vec![0; n],
        on_stack: vec![false; n],
        stack: Vec::new(),
        sccs: Vec::new(),
    };
    for v in 0..n {
        if tarjan.indices[v].is_none() {
            tarjan.visit(v);
        }
    }

    let scc_count = tarjan.sccs.len();
    let mut node_to_raw_scc = vec![0usize; n];
    for (scc_idx, component) in tarjan.sccs.iter().enumerate() {
        for &node in component {
            node_to_raw_scc[node] = scc_idx;
        }
    }

    let mut raw_deps: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); scc_count];
    for (u, neighbors) in adj.iter().enumerate() {
        let su = node_to_raw_scc[u];
        for &v in neighbors {
            let sv = node_to_raw_scc[v];
            if su != sv {
                raw_deps[su].insert(sv);
            }
        }
    }

    // In Tarjan's post-order, a dependency `sv` of `su` always appears before `su`.
    let mut raw_waves = vec![0usize; scc_count];
    for su in 0..scc_count {
        let wave = raw_deps[su]
            .iter()
            .map(|&sv| raw_waves[sv] + 1)
            .max()
            .unwrap_or(0);
        raw_waves[su] = wave;
    }

    let mut order: Vec<usize> = (0..scc_count).collect();
    order.sort_by_key(|&raw_id| (raw_waves[raw_id], nodes[tarjan.sccs[raw_id][0]]));

    let mut raw_to_unit = vec![0usize; scc_count];
    for (unit_id, &raw_id) in order.iter().enumerate() {
        raw_to_unit[raw_id] = unit_id;
    }

    let mut pkg_to_unit: HashMap<u32, usize> = HashMap::new();
    for (unit_id, &raw_id) in order.iter().enumerate() {
        for &node in &tarjan.sccs[raw_id] {
            pkg_to_unit.insert(nodes[node], unit_id);
        }
    }

    let max_wave = order.iter().map(|&r| raw_waves[r]).max().unwrap_or(0);
    let mut waves = vec![Vec::new(); max_wave + 1];
    let mut units = Vec::with_capacity(scc_count);

    for (unit_id, &raw_id) in order.iter().enumerate() {
        let wave = raw_waves[raw_id];
        waves[wave].push(unit_id);

        let pkg_ids: Vec<u32> = tarjan.sccs[raw_id].iter().map(|&idx| nodes[idx]).collect();
        let mut dependency_units: Vec<usize> =
            raw_deps[raw_id].iter().map(|&sv| raw_to_unit[sv]).collect();
        dependency_units.sort_unstable();
        dependency_units.dedup();

        let mut internal_edges: Vec<resolve::DependencyEdge> = dependencies
            .iter()
            .filter(|edge| {
                pkg_to_unit.get(&edge.requester) == Some(&unit_id)
                    && pkg_to_unit.get(&edge.provider) == Some(&unit_id)
            })
            .cloned()
            .collect();
        internal_edges.sort_by(|a, b| {
            (a.requester, &a.alias, a.provider).cmp(&(b.requester, &b.alias, b.provider))
        });

        units.push(PackageUnit {
            unit_id,
            packages: pkg_ids,
            internal_edges,
            dependency_units,
            wave,
        });
    }

    PackageBuildPlan { units, waves }
}

/// Execute every wave in `plan` in topological order, running units within the
/// same wave in parallel with up to `jobs` worker threads.
///
/// If any unit in wave `k` returns an error, wave `k + 1` is never launched and
/// the deterministic first-failing unit's error in wave `k` is returned.
pub fn execute_build_plan_parallel<R, E, F>(
    plan: &PackageBuildPlan,
    jobs: usize,
    execute_unit: F,
) -> Result<Vec<R>, E>
where
    R: Send + Sync,
    E: Send,
    F: Fn(&PackageUnit, &[&R]) -> Result<R, E> + Sync,
{
    let mut completed: Vec<Option<R>> = (0..plan.units.len()).map(|_| None).collect();
    for wave_units in &plan.waves {
        let wave_results = parallel_map_ordered(wave_units, jobs, |&unit_id| {
            let unit = &plan.units[unit_id];
            let mut dep_refs = Vec::with_capacity(unit.dependency_units.len());
            for &dep_id in &unit.dependency_units {
                let dep_out = completed[dep_id]
                    .as_ref()
                    .expect("dependency unit must finish in an earlier wave");
                dep_refs.push(dep_out);
            }
            execute_unit(unit, &dep_refs)
        })?;

        for (&unit_id, result) in wave_units.iter().zip(wave_results) {
            completed[unit_id] = Some(result);
        }
    }

    Ok(completed
        .into_iter()
        .map(|slot| slot.expect("every scheduled unit must complete"))
        .collect())
}

// ---------------------------------------------------------------------------
// Content-Addressed Package Snapshot Key & Parallel Fingerprinting
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PackageSnapshotKey(pub [u8; 32]);

impl PackageSnapshotKey {
    pub fn to_hex(self) -> String {
        let mut out = String::with_capacity(64);
        for byte in self.0 {
            use std::fmt::Write;
            let _ = write!(&mut out, "{byte:02x}");
        }
        out
    }

    pub fn prefix_dir(self) -> String {
        format!("{:02x}", self.0[0])
    }
}

impl fmt::Debug for PackageSnapshotKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PackageSnapshotKey({})", self.to_hex())
    }
}

impl fmt::Display for PackageSnapshotKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// Return a deterministic SHA-256 fingerprint for the currently running compiler
/// binary (falling back to build metadata only if the executable cannot be read).
fn read_elf_gnu_build_id(path: &Path) -> Option<Vec<u8>> {
    use std::io::Seek;

    const PT_NOTE: u32 = 4;
    const NT_GNU_BUILD_ID: u32 = 3;
    const MAX_PHDR_BYTES: usize = 64 * 1024;
    const MAX_NOTE_BYTES: usize = 64 * 1024;

    let mut file = File::open(path).ok()?;
    let mut ehdr = [0u8; 64];
    file.read_exact(&mut ehdr).ok()?;
    if &ehdr[0..4] != b"\x7fELF" {
        return None;
    }
    let ei_class = ehdr[4];
    let little_endian = match ehdr[5] {
        1 => true,
        2 => false,
        _ => return None,
    };
    let read_u16 = |b: &[u8]| -> u16 {
        let arr: [u8; 2] = b[..2].try_into().unwrap();
        if little_endian {
            u16::from_le_bytes(arr)
        } else {
            u16::from_be_bytes(arr)
        }
    };
    let read_u32 = |b: &[u8]| -> u32 {
        let arr: [u8; 4] = b[..4].try_into().unwrap();
        if little_endian {
            u32::from_le_bytes(arr)
        } else {
            u32::from_be_bytes(arr)
        }
    };
    let read_u64 = |b: &[u8]| -> u64 {
        let arr: [u8; 8] = b[..8].try_into().unwrap();
        if little_endian {
            u64::from_le_bytes(arr)
        } else {
            u64::from_be_bytes(arr)
        }
    };

    let (e_phoff, e_phentsize, e_phnum) = match ei_class {
        1 => {
            let phoff = u64::from(read_u32(&ehdr[28..32]));
            let phentsize = usize::from(read_u16(&ehdr[42..44]));
            let phnum = usize::from(read_u16(&ehdr[44..46]));
            if phentsize < 32 {
                return None;
            }
            (phoff, phentsize, phnum)
        }
        2 => {
            let phoff = read_u64(&ehdr[32..40]);
            let phentsize = usize::from(read_u16(&ehdr[54..56]));
            let phnum = usize::from(read_u16(&ehdr[56..58]));
            if phentsize < 56 {
                return None;
            }
            (phoff, phentsize, phnum)
        }
        _ => return None,
    };

    if e_phnum == 0 || e_phnum > 512 {
        return None;
    }
    let total_ph_bytes = e_phentsize.checked_mul(e_phnum)?;
    if total_ph_bytes > MAX_PHDR_BYTES {
        return None;
    }
    file.seek(std::io::SeekFrom::Start(e_phoff)).ok()?;
    let mut ph_buf = vec![0u8; total_ph_bytes];
    file.read_exact(&mut ph_buf).ok()?;

    for i in 0..e_phnum {
        let ph = &ph_buf[i * e_phentsize..(i + 1) * e_phentsize];
        if read_u32(&ph[0..4]) != PT_NOTE {
            continue;
        }
        let (p_offset, p_filesz, p_align) = if ei_class == 1 {
            (
                u64::from(read_u32(&ph[4..8])),
                u64::from(read_u32(&ph[16..20])),
                u64::from(read_u32(&ph[28..32])),
            )
        } else {
            (
                read_u64(&ph[8..16]),
                read_u64(&ph[32..40]),
                read_u64(&ph[48..56]),
            )
        };
        if p_filesz == 0 || p_filesz > MAX_NOTE_BYTES as u64 {
            continue;
        }
        if file.seek(std::io::SeekFrom::Start(p_offset)).is_err() {
            continue;
        }
        let mut note_buf = vec![0u8; p_filesz as usize];
        if file.read_exact(&mut note_buf).is_err() {
            continue;
        }
        let align = if ei_class == 2 && p_align == 8 { 8 } else { 4 };
        let align_up = |n: usize| n.checked_add(align - 1).map(|v| (v / align) * align);
        let mut off = 0usize;
        while off
            .checked_add(12)
            .is_some_and(|hdr_end| hdr_end <= note_buf.len())
        {
            let namesz = read_u32(&note_buf[off..off + 4]) as usize;
            let descsz = read_u32(&note_buf[off + 4..off + 8]) as usize;
            let ntype = read_u32(&note_buf[off + 8..off + 12]);
            let name_start = off + 12;
            let Some(name_end) = name_start.checked_add(namesz) else {
                break;
            };
            let Some(desc_start) = align_up(name_end) else {
                break;
            };
            let Some(desc_end) = desc_start.checked_add(descsz) else {
                break;
            };
            if desc_end > note_buf.len() {
                break;
            }
            if ntype == NT_GNU_BUILD_ID
                && (1..=64).contains(&descsz)
                && &note_buf[name_start..name_end] == b"GNU\0"
            {
                return Some(note_buf[desc_start..desc_end].to_vec());
            }
            let Some(next_off) = align_up(desc_end) else {
                break;
            };
            off = next_off;
        }
    }
    None
}

fn host_platform_fingerprint() -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update_str("flurry-host-platform-v1");
    hasher.update_str(env!("CARGO_PKG_VERSION"));
    hasher.update_str(std::env::consts::ARCH);
    hasher.update_str(std::env::consts::OS);
    hasher.finalize()
}

fn hash_file_streaming(path: &Path) -> Option<[u8; 32]> {
    let mut file = File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(hasher.finalize())
}

pub fn compiler_fingerprint() -> [u8; 32] {
    static FINGERPRINT: OnceLock<[u8; 32]> = OnceLock::new();
    *FINGERPRINT.get_or_init(|| {
        let platform = host_platform_fingerprint();
        if let Ok(exe) = std::env::current_exe() {
            if let Some(build_id) = read_elf_gnu_build_id(&exe) {
                let mut hasher = Sha256::new();
                hasher.update_str("flurry-compiler-elf-build-id-v3");
                hasher.update(&build_id);
                hasher.update(&platform);
                return hasher.finalize();
            }
            if let Some(exe_hash) = hash_file_streaming(&exe) {
                let mut hasher = Sha256::new();
                hasher.update_str("flurry-compiler-exe-sha256-v3");
                hasher.update(&exe_hash);
                hasher.update(&platform);
                return hasher.finalize();
            }
            if let Ok(meta) = fs::metadata(&exe) {
                let mut hasher = Sha256::new();
                hasher.update_str("flurry-compiler-stat-v3");
                hasher.update_u64(meta.len());
                match meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                {
                    Some(dur) => {
                        hasher.update_bool(true);
                        hasher.update_u64(dur.as_secs());
                        hasher.update_u32(dur.subsec_nanos());
                    }
                    None => hasher.update_bool(false),
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    hasher.update_u64(meta.dev());
                    hasher.update_u64(meta.ino());
                    hasher.update_u64(meta.ctime() as u64);
                    hasher.update_u64(meta.ctime_nsec() as u64);
                }
                hasher.update(&platform);
                return hasher.finalize();
            }
        }
        let mut fallback = Sha256::new();
        fallback.update_str("flurry-compiler-fallback-v3");
        if let Some(argv0) = std::env::args_os().next() {
            fallback.update_bool(true);
            fallback.update_os_str(&argv0);
        } else {
            fallback.update_bool(false);
        }
        fallback.update(&platform);
        fallback.finalize()
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredPackageSources {
    pub resolution_id: u32,
    pub root: PathBuf,
    pub files: Vec<PathBuf>,
    pub directories: Vec<PathBuf>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UpstreamSourceManifest {
    pub packages: Vec<DiscoveredPackageSources>,
}

pub struct UpstreamKeyInputs<'a> {
    pub all_packages: &'a [SourcePackage],
    pub upstream_ids: &'a [u32],
    pub upstream_edges: &'a [resolve::DependencyEdge],
    pub builtin: Option<u32>,
    pub preludes: &'a [u32],
    pub extra_config_files: &'a [PathBuf],
    pub target: Option<nir::target::TargetData>,
    pub protocols: &'a elaboration::program::Protocols,
    pub selector_tag: &'a [u8],
    pub compiler_override: Option<[u8; 32]>,
}

/// Pre-discovered and pre-read sources for a single package, enabling zero
/// duplicate filesystem traversal or disk reads during Merkle key hashing.
pub(crate) struct PreloadedPackageSources {
    pub canonical_entry: PathBuf,
    pub canonical_root: PathBuf,
    pub files: Vec<PathBuf>,
    pub directories: Vec<PathBuf>,
    pub file_texts: HashMap<PathBuf, Arc<str>>,
}

struct HashedPackageData {
    resolution_id: u32,
    discovered: DiscoveredPackageSources,
    digest: [u8; 32],
}

fn package_boundary_path(package: &SourcePackage) -> Result<(u32, PathBuf), String> {
    let entry = fs::canonicalize(&package.entry)
        .map_err(|e| format!("cannot inspect package {}: {e}", package.name))?;
    let path = if matches!(
        package.entry.file_name().and_then(|n| n.to_str()),
        Some("lib.fl" | "main.fl")
    ) {
        entry
            .parent()
            .ok_or_else(|| format!("package {} entry has no parent", package.name))?
            .to_path_buf()
    } else {
        entry
    };
    Ok((package.resolution_id, path))
}

fn hash_single_package_sources(
    package: &SourcePackage,
    boundaries: &[(u32, PathBuf)],
    is_builtin: bool,
    is_prelude: bool,
    preloaded: Option<&PreloadedPackageSources>,
) -> Result<HashedPackageData, String> {
    let mut hasher = Sha256::new();
    hasher.update_u32(package.resolution_id);
    hasher.update_u64(package.identity);
    hasher.update_str(&package.name);
    hasher.update_bool(is_builtin);
    hasher.update_bool(is_prelude);

    let canonical_entry = if let Some(pre) = preloaded {
        pre.canonical_entry.clone()
    } else {
        fs::canonicalize(&package.entry)
            .map_err(|e| format!("cannot canonicalize package {}: {e}", package.name))?
    };
    hasher.update_os_str(canonical_entry.as_os_str());

    let directory = package
        .entry
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .to_path_buf();
    let filename = package
        .entry
        .file_name()
        .ok_or_else(|| format!("package {} entry has no filename", package.name))?;

    let (mut files, mut directories, root) = if let Some(pre) = preloaded {
        let mut files = pre.files.clone();
        if !files.contains(&PathBuf::from(filename)) {
            files.push(PathBuf::from(filename));
        }
        (files, pre.directories.clone(), pre.canonical_root.clone())
    } else {
        let mut files = vec![PathBuf::from(filename)];
        let mut directories = Vec::new();
        if matches!(filename.to_str(), Some("lib.fl" | "main.fl")) {
            let mut exclusions: Vec<PathBuf> = boundaries
                .iter()
                .filter(|(id, _)| *id != package.resolution_id)
                .map(|(_, path)| path.clone())
                .collect();
            if let Some(scripts_dir) = crate::macro_host::scripts_exclusion(&package.entry) {
                exclusions.push(scripts_dir);
            }
            if let Some(bin_dir) = crate::pkg::manifest::package_bin_dir_exclusion(&package.entry) {
                exclusions.push(bin_dir);
            }
            let (discovered_files, discovered_dirs) =
                crate::frontend::discover_sources_excluding(&directory, &exclusions)?;
            files = discovered_files;
            directories = discovered_dirs;
            if !files.contains(&PathBuf::from(filename)) {
                files.push(PathBuf::from(filename));
            }
        }
        let root = fs::canonicalize(&directory).unwrap_or_else(|_| directory.clone());
        (files, directories, root)
    };

    directories.sort();
    directories.dedup();
    files.sort();
    files.dedup();

    hasher.update_u64(directories.len() as u64);
    for dir in &directories {
        hasher.update_os_str(dir.as_os_str());
    }

    hasher.update_u64(files.len() as u64);
    for rel in &files {
        hasher.update_os_str(rel.as_os_str());
        if let Some(text) = preloaded.and_then(|pre| pre.file_texts.get(rel)) {
            hasher.update_len_prefixed(text.as_bytes());
        } else {
            let full = directory.join(rel);
            let bytes = fs::read(&full)
                .map_err(|e| format!("cannot read source '{}': {e}", full.display()))?;
            hasher.update_len_prefixed(&bytes);
        }
    }

    if let Some(scripts_dir) = crate::macro_host::find_package_scripts_dir(&package.entry) {
        hasher.update_bool(true);
        let (mut script_files, mut script_dirs) =
            crate::frontend::discover_sources_excluding(&scripts_dir, &[])?;
        script_dirs.sort();
        script_dirs.dedup();
        script_files.sort();
        script_files.dedup();
        hasher.update_u64(script_dirs.len() as u64);
        for dir in &script_dirs {
            hasher.update_os_str(dir.as_os_str());
        }
        hasher.update_u64(script_files.len() as u64);
        for rel in &script_files {
            let full = scripts_dir.join(rel);
            let bytes = fs::read(&full)
                .map_err(|e| format!("cannot read macro script '{}': {e}", full.display()))?;
            hasher.update_os_str(rel.as_os_str());
            hasher.update_len_prefixed(&bytes);
        }
    } else {
        hasher.update_bool(false);
    }

    Ok(HashedPackageData {
        resolution_id: package.resolution_id,
        discovered: DiscoveredPackageSources {
            resolution_id: package.resolution_id,
            root,
            files,
            directories,
        },
        digest: hasher.finalize(),
    })
}

/// Compute a deterministic, content-addressed `PackageSnapshotKey` for an
/// upward-closed upstream package subset using default parallelism (`resolve_jobs(None)`).
pub fn compute_upstream_key(
    inputs: &UpstreamKeyInputs<'_>,
) -> Result<(PackageSnapshotKey, UpstreamSourceManifest), String> {
    compute_upstream_key_with_jobs(inputs, resolve_jobs(None))
}

/// Compute a deterministic `PackageSnapshotKey` using up to `jobs` threads to hash
/// upstream packages concurrently while folding results in canonical order.
pub fn compute_upstream_key_with_jobs(
    inputs: &UpstreamKeyInputs<'_>,
    jobs: usize,
) -> Result<(PackageSnapshotKey, UpstreamSourceManifest), String> {
    compute_unit_merkle_key_with_preloaded(inputs, &[], jobs, None, None, None)
}

/// Variant of [`compute_upstream_key_with_jobs`] that reuses pre-discovered and
/// pre-read package files in memory, producing a bit-for-bit identical digest
/// without re-walking or re-reading source files from disk.
pub(crate) fn compute_upstream_key_with_preloaded(
    inputs: &UpstreamKeyInputs<'_>,
    jobs: usize,
    boundaries: Option<&[(u32, PathBuf)]>,
    preloaded: Option<&HashMap<u32, PreloadedPackageSources>>,
) -> Result<(PackageSnapshotKey, UpstreamSourceManifest), String> {
    compute_unit_merkle_key_with_preloaded(inputs, &[], jobs, boundaries, preloaded, None)
}

/// Variant of [`compute_upstream_key_with_preloaded`] that reuses and/or
/// populates per-package source digests so Stage 1 closure hashing and
/// closed-upstream base key hashing never SHA-256 the same upstream package twice.
pub(crate) fn compute_upstream_key_with_preloaded_digests(
    inputs: &UpstreamKeyInputs<'_>,
    jobs: usize,
    boundaries: Option<&[(u32, PathBuf)]>,
    preloaded: Option<&HashMap<u32, PreloadedPackageSources>>,
    digest_cache: &mut HashMap<u32, [u8; 32]>,
) -> Result<PackageSnapshotKey, String> {
    let (key, _) = compute_unit_merkle_key_with_preloaded(
        inputs,
        &[],
        jobs,
        boundaries,
        preloaded,
        Some(digest_cache),
    )?;
    Ok(key)
}

/// Normalize an external config path (canonicalizing when possible, otherwise
/// resolving against `cwd` and cleaning `.` / `..` lexically).
pub(crate) fn normalize_config_path(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(path)
    } else {
        path.to_path_buf()
    };
    let mut normalized = PathBuf::new();
    for component in abs.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !normalized.pop() {
                    normalized.push(component);
                }
            }
            _ => normalized.push(component),
        }
    }
    normalized
}

/// Extend [`compute_upstream_key_with_jobs`] with Merkle keys of direct dependency
/// units so multi-wave package graphs propagate upstream invalidations transitively.
pub fn compute_unit_merkle_key(
    inputs: &UpstreamKeyInputs<'_>,
    dependency_keys: &[(usize, PackageSnapshotKey)],
    jobs: usize,
) -> Result<(PackageSnapshotKey, UpstreamSourceManifest), String> {
    compute_unit_merkle_key_with_preloaded(inputs, dependency_keys, jobs, None, None, None)
}

fn compute_unit_merkle_key_with_preloaded(
    inputs: &UpstreamKeyInputs<'_>,
    dependency_keys: &[(usize, PackageSnapshotKey)],
    jobs: usize,
    preloaded_boundaries: Option<&[(u32, PathBuf)]>,
    preloaded: Option<&HashMap<u32, PreloadedPackageSources>>,
    mut digest_cache: Option<&mut HashMap<u32, [u8; 32]>>,
) -> Result<(PackageSnapshotKey, UpstreamSourceManifest), String> {
    let owned_boundaries;
    let boundaries: &[(u32, PathBuf)] = match preloaded_boundaries {
        Some(existing) => existing,
        None => {
            owned_boundaries = inputs
                .all_packages
                .iter()
                .map(package_boundary_path)
                .collect::<Result<Vec<_>, _>>()?;
            &owned_boundaries
        }
    };

    let upstream_set: BTreeSet<u32> = inputs.upstream_ids.iter().copied().collect();
    let prelude_set: BTreeSet<u32> = inputs.preludes.iter().copied().collect();

    let mut upstream_packages: Vec<&SourcePackage> = inputs
        .all_packages
        .iter()
        .filter(|pkg| upstream_set.contains(&pkg.resolution_id))
        .collect();
    upstream_packages.sort_by_key(|pkg| pkg.resolution_id);

    let mut hasher = Sha256::new();
    hasher.update_str(std::str::from_utf8(KEY_DOMAIN_V1).expect("ASCII domain tag"));
    let compiler = inputs
        .compiler_override
        .unwrap_or_else(compiler_fingerprint);
    hasher.update(&compiler);

    // 1. Canonical upstream package source & directory digests.
    hasher.update_u64(upstream_packages.len() as u64);
    let mut manifest_packages = Vec::with_capacity(upstream_packages.len());
    if let Some(cache) = digest_cache.as_deref_mut() {
        let missing: Vec<&SourcePackage> = upstream_packages
            .iter()
            .copied()
            .filter(|pkg| !cache.contains_key(&pkg.resolution_id))
            .collect();
        if !missing.is_empty() {
            let computed = parallel_map_ordered(&missing, jobs, |&pkg| {
                hash_single_package_sources(
                    pkg,
                    boundaries,
                    inputs.builtin == Some(pkg.resolution_id),
                    prelude_set.contains(&pkg.resolution_id),
                    preloaded.and_then(|map| map.get(&pkg.resolution_id)),
                )
            })?;
            for entry in computed {
                cache.insert(entry.resolution_id, entry.digest);
            }
        }
        for pkg in &upstream_packages {
            let digest = cache[&pkg.resolution_id];
            hasher.update_u32(pkg.resolution_id);
            hasher.update(&digest);
        }
    } else {
        let hashed_packages = parallel_map_ordered(&upstream_packages, jobs, |&pkg| {
            hash_single_package_sources(
                pkg,
                boundaries,
                inputs.builtin == Some(pkg.resolution_id),
                prelude_set.contains(&pkg.resolution_id),
                preloaded.and_then(|map| map.get(&pkg.resolution_id)),
            )
        })?;
        for entry in hashed_packages {
            hasher.update_u32(entry.resolution_id);
            hasher.update(&entry.digest);
            manifest_packages.push(entry.discovered);
        }
    }

    // 2. Canonical upstream dependency edges (filtering out any accidental non-upstream edge).
    let mut sorted_edges: Vec<(u32, &str, u32)> = inputs
        .upstream_edges
        .iter()
        .filter(|e| upstream_set.contains(&e.requester) && upstream_set.contains(&e.provider))
        .map(|e| (e.requester, e.alias.as_str(), e.provider))
        .collect();
    sorted_edges.sort();
    hasher.update_u64(sorted_edges.len() as u64);
    for (requester, alias, provider) in sorted_edges {
        hasher.update_u32(requester);
        hasher.update_str(alias);
        hasher.update_u32(provider);
    }

    // 3. Direct dependency unit Merkle keys (sorted by unit_id).
    let mut sorted_dep_keys = dependency_keys.to_vec();
    sorted_dep_keys.sort();
    sorted_dep_keys.dedup();
    hasher.update_u64(sorted_dep_keys.len() as u64);
    for (unit_id, key) in sorted_dep_keys {
        hasher.update_u64(unit_id as u64);
        hasher.update(&key.0);
    }

    // 4. Extra config files (e.g. language-items.conf), hashed by full normalized
    // path (raw OsStr bytes) and distinguishing Present(hash) vs Missing vs IoError.
    let mut configs: Vec<(PathBuf, &PathBuf)> = inputs
        .extra_config_files
        .iter()
        .map(|path| (normalize_config_path(path), path))
        .collect();
    configs.sort_by(|(a, _), (b, _)| a.as_os_str().cmp(b.as_os_str()));
    configs.dedup_by(|a, b| a.0 == b.0);
    hasher.update_u64(configs.len() as u64);
    for (normalized, raw_path) in configs {
        hasher.update_os_str(normalized.as_os_str());
        match fs::read(raw_path) {
            Ok(bytes) => {
                hasher.update_u8(0);
                let digest = Sha256::hash(&bytes);
                hasher.update(&digest);
                hasher.update_len_prefixed(&bytes);
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                hasher.update_u8(1);
            }
            Err(err) => {
                hasher.update_u8(2);
                hasher.update_str(&format!("{:?}", err.kind()));
                hasher.update_u32(err.raw_os_error().unwrap_or(0) as u32);
            }
        }
    }

    // 5. Semantic target data.
    match inputs.target {
        Some(target) => {
            hasher.update_bool(true);
            hasher.update_u32(target.pointer_bits());
        }
        None => hasher.update_bool(false),
    }

    // 6. Protocols scoped strictly to upstream semantic identities (never downstream build.mode!).
    let upstream_identities: BTreeSet<u64> = upstream_packages.iter().map(|p| p.identity).collect();
    hash_scoped_protocols(&mut hasher, inputs.protocols, &upstream_identities);

    // 7. Caller-encoded selector tag (e.g. CLI protocol/selector overrides).
    hasher.update_len_prefixed(inputs.selector_tag);

    Ok((
        PackageSnapshotKey(hasher.finalize()),
        UpstreamSourceManifest {
            packages: manifest_packages,
        },
    ))
}

fn hash_scoped_protocols(
    hasher: &mut Sha256,
    protocols: &elaboration::program::Protocols,
    upstream_identities: &BTreeSet<u64>,
) {
    match protocols.dispatch_fuel {
        Some(fuel) => {
            hasher.update_bool(true);
            hasher.update_u64(fuel as u64);
        }
        None => hasher.update_bool(false),
    }

    let impl_pkgs: BTreeSet<u64> = protocols
        .builtin_implementation_packages
        .intersection(upstream_identities)
        .copied()
        .collect();
    hasher.update_u64(impl_pkgs.len() as u64);
    for id in impl_pkgs {
        hasher.update_u64(id);
    }

    let names: BTreeMap<u64, &str> = protocols
        .package_names
        .iter()
        .filter(|(id, _)| upstream_identities.contains(id))
        .map(|(&id, name)| (id, name.as_str()))
        .collect();
    hasher.update_u64(names.len() as u64);
    for (id, name) in names {
        hasher.update_u64(id);
        hasher.update_str(name);
    }

    let versions: BTreeMap<u64, &str> = protocols
        .package_versions
        .iter()
        .filter(|(id, _)| upstream_identities.contains(id))
        .map(|(&id, ver)| (id, ver.as_str()))
        .collect();
    hasher.update_u64(versions.len() as u64);
    for (id, ver) in versions {
        hasher.update_u64(id);
        hasher.update_str(ver);
    }

    let modes: BTreeMap<u64, &str> = protocols
        .build_modes
        .iter()
        .filter(|(id, _)| upstream_identities.contains(id))
        .map(|(&id, mode)| (id, mode.as_str()))
        .collect();
    hasher.update_u64(modes.len() as u64);
    for (id, mode) in modes {
        hasher.update_u64(id);
        hasher.update_str(mode);
    }

    let targets: BTreeMap<u64, &elaboration::program::build_context::Target> = protocols
        .build_targets
        .iter()
        .filter(|(id, _)| upstream_identities.contains(id))
        .map(|(&id, target)| (id, target))
        .collect();
    hasher.update_u64(targets.len() as u64);
    for (id, target) in targets {
        hasher.update_u64(id);
        hasher.update_str(&target.arch);
        hasher.update_str(&target.os);
        hasher.update_u32(target.layout.pointer_bits());
        hasher.update_u64(target.features.len() as u64);
        for (feat, enabled) in &target.features {
            hasher.update_str(feat);
            hasher.update_bool(*enabled);
        }
    }

    match &protocols.build_metadata {
        Some(meta) => {
            hasher.update_bool(true);
            let aliases: BTreeMap<u64, &BTreeMap<String, u64>> = meta
                .aliases
                .iter()
                .filter(|(id, _)| upstream_identities.contains(id))
                .map(|(&id, map)| (id, map))
                .collect();
            hasher.update_u64(aliases.len() as u64);
            for (pkg, map) in aliases {
                hasher.update_u64(pkg);
                hasher.update_u64(map.len() as u64);
                for (alias, provider) in map {
                    hasher.update_str(alias);
                    hasher.update_u64(*provider);
                }
            }

            let inputs: BTreeMap<u64, &BTreeMap<String, (nir::Term, nir::Term)>> = meta
                .inputs
                .iter()
                .filter(|(id, _)| upstream_identities.contains(id))
                .map(|(&id, map)| (id, map))
                .collect();
            hasher.update_u64(inputs.len() as u64);
            for (pkg, map) in inputs {
                hasher.update_u64(pkg);
                hasher.update_u64(map.len() as u64);
                for (key, (ty, val)) in map {
                    hasher.update_str(key);
                    hasher.update_str(&ty.to_string());
                    hasher.update_str(&val.to_string());
                }
            }
        }
        None => hasher.update_bool(false),
    }

    let hash_decl = |hasher: &mut Sha256, decl: Option<nir::DeclarationId>| match decl {
        Some(d) => {
            hasher.update_bool(true);
            hasher.update_u64(d.package);
            hasher.update_u32(d.local);
        }
        None => hasher.update_bool(false),
    };
    let hash_decl_str =
        |hasher: &mut Sha256, item: &Option<(nir::DeclarationId, String)>| match item {
            Some((d, variant)) => {
                hasher.update_bool(true);
                hasher.update_u64(d.package);
                hasher.update_u32(d.local);
                hasher.update_str(variant);
            }
            None => hasher.update_bool(false),
        };
    let hash_intrinsic_list =
        |hasher: &mut Sha256,
         items: &[((nir::DeclarationId, String), nir::intrinsics::Operation)]| {
            let mut entries: Vec<(u64, u32, &str, String)> = items
                .iter()
                .map(|((d, v), op)| (d.package, d.local, v.as_str(), format!("{op:?}")))
                .collect();
            entries.sort();
            hasher.update_u64(entries.len() as u64);
            for (pkg, local, variant, op) in entries {
                hasher.update_u64(pkg);
                hasher.update_u32(local);
                hasher.update_str(variant);
                hasher.update_str(&op);
            }
        };

    hash_decl_str(hasher, &protocols.host_fma);
    hash_decl_str(hasher, &protocols.host_sqrt);
    hash_decl_str(hasher, &protocols.host_copysign);
    hash_intrinsic_list(hasher, &protocols.comptime_intrinsics);
    hash_intrinsic_list(hasher, &protocols.host_intrinsics);

    for decl in [
        protocols.clone,
        protocols.copy,
        protocols.default_trait,
        protocols.drop,
        protocols.index,
        protocols.index_mut,
        protocols.space_apply,
        protocols.comptime_index,
        protocols.iterator,
        protocols.into_iterator,
        protocols.variadic_collector,
        protocols.try_variadic_collector,
        protocols.extended_variadic_collector,
        protocols.ordering,
        protocols.equality,
        protocols.comptime_ordering,
        protocols.comptime_equality,
        protocols.list_pattern,
        protocols.comptime_list_pattern,
        protocols.stable_list_pattern,
        protocols.list_pattern_endless,
        protocols.stable_list_pattern_endless,
        protocols.range_full,
        protocols.range_from,
        protocols.range_to,
        protocols.range_to_inclusive,
        protocols.range,
        protocols.range_inclusive,
        protocols.range_end,
        protocols.range_pattern,
        protocols.stable_range_pattern,
        protocols.concat,
        protocols.comptime_concat,
        protocols.concat_pattern,
        protocols.stable_concat_pattern,
        protocols.map_pattern,
        protocols.stable_map_pattern,
        protocols.struct_pattern,
        protocols.stable_struct_pattern,
        protocols.type_pattern,
        protocols.literal_into,
        protocols.implies,
        protocols.comptime_implies,
        protocols.handle_error,
        protocols.deref,
        protocols.deref_mut,
        protocols.reference,
        protocols.implicit_passing,
        protocols.call_context,
        protocols.call_description,
        protocols.source_span,
        protocols.splice,
        protocols.meta_list,
        protocols.tuple,
        protocols.array,
        protocols.maybe_uninit_storage,
        protocols.manually_drop_storage,
        protocols.as_cell,
    ] {
        hash_decl(hasher, decl);
    }
    for decl in protocols.arithmetic {
        hash_decl(hasher, decl);
    }
    for decl in protocols.compound_arithmetic {
        hash_decl(hasher, decl);
    }
    for decl in protocols.comptime_compound_arithmetic {
        hash_decl(hasher, decl);
    }
    for decl in protocols.comptime_arithmetic {
        hash_decl(hasher, decl);
    }
}

// ---------------------------------------------------------------------------
// Two-Tier Storage: DiskPackageCache (.flpkg) & MemoryPackageCache<T>
// ---------------------------------------------------------------------------

/// Driver-level configuration for package snapshot caching and parallel workers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IncrementalConfig {
    pub cache_dir: Option<PathBuf>,
    pub no_cache: bool,
    pub jobs: Option<usize>,
    /// True for one-shot CLI invocations (`luna check`/`build`/`test`/`dump`)
    /// where the process exits right after one compilation: enables zero-copy
    /// owned world hydration and skips inserting decoded artifacts into
    /// process-global in-memory LRU caches.
    pub single_shot: bool,
}

impl IncrementalConfig {
    pub fn cache_enabled(&self) -> bool {
        if self.no_cache {
            return false;
        }
        if let Ok(raw) = std::env::var("LUNA_NO_CACHE") {
            let trimmed = raw.trim();
            if trimmed == "1"
                || trimmed.eq_ignore_ascii_case("true")
                || trimmed.eq_ignore_ascii_case("yes")
            {
                return false;
            }
        }
        true
    }

    pub fn effective_jobs(&self) -> usize {
        resolve_jobs(self.jobs)
    }

    pub fn disk_cache(&self) -> DiskPackageCache {
        if !self.cache_enabled() {
            return DiskPackageCache::disabled();
        }
        DiskPackageCache::new(
            self.cache_dir
                .clone()
                .unwrap_or_else(DiskPackageCache::default_location),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum ArtifactKind {
    ResolvedBase = 1,
    ElaboratedBase = 2,
    ParsedPackage = 3,
    VerifiedUpstream = 4,
    Stage4AstCache = 5,
    ResolvedExportSnapshot = 6,
    VerifiedCheck = 7,
    HirBase = 8,
}

impl ArtifactKind {
    fn from_u32(raw: u32) -> Option<Self> {
        match raw {
            1 => Some(Self::ResolvedBase),
            2 => Some(Self::ElaboratedBase),
            3 => Some(Self::ParsedPackage),
            4 => Some(Self::VerifiedUpstream),
            5 => Some(Self::Stage4AstCache),
            6 => Some(Self::ResolvedExportSnapshot),
            7 => Some(Self::VerifiedCheck),
            8 => Some(Self::HirBase),
            _ => None,
        }
    }
}

static TMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Content-addressed `.flpkg` on-disk package snapshot store with integrity
/// checks (magic + version + kind + key + SHA-256 payload checksum + atomic rename).
#[derive(Clone, Debug)]
pub struct DiskPackageCache {
    root: PathBuf,
    enabled: bool,
}

impl DiskPackageCache {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            enabled: true,
        }
    }

    pub fn disabled() -> Self {
        Self {
            root: PathBuf::new(),
            enabled: false,
        }
    }

    pub fn default_location() -> PathBuf {
        if let Some(dir) = std::env::var_os("LUNA_CACHE_DIR").filter(|s| !s.is_empty()) {
            return PathBuf::from(dir);
        }
        if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME").filter(|s| !s.is_empty()) {
            return PathBuf::from(xdg).join("luna").join("pkg-cache");
        }
        if let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty()) {
            return PathBuf::from(home)
                .join(".cache")
                .join("luna")
                .join("pkg-cache");
        }
        std::env::temp_dir().join("luna-pkg-cache")
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn entry_path(&self, key: &PackageSnapshotKey) -> PathBuf {
        self.root
            .join(format!("v{DISK_FORMAT_VERSION}"))
            .join(key.prefix_dir())
            .join(format!("{}.flpkg", key.to_hex()))
    }

    /// Load, validate, and decode a cached payload directly from a read-only
    /// memory mapping when possible (zero-copy payload slice), falling back to
    /// buffered `fs::read` if `mmap` is unavailable. Any I/O error, header
    /// mismatch, truncation, or checksum mismatch cleanly returns `None`.
    pub fn load_with<T>(
        &self,
        key: &PackageSnapshotKey,
        expected_kind: ArtifactKind,
        decode: impl FnOnce(&[u8]) -> Option<T>,
    ) -> Option<T> {
        if !self.enabled {
            return None;
        }
        const HEADER_LEN: usize = 4 + 4 + 4 + 32 + 8 + 32;
        let path = self.entry_path(key);
        let file = File::open(&path).ok()?;
        let file_len = usize::try_from(file.metadata().ok()?.len()).ok()?;
        if file_len < HEADER_LEN || file_len > HEADER_LEN + MAX_CODEC_BYTES {
            return None;
        }
        let validate_and_decode = |bytes: &[u8]| -> Option<T> {
            if bytes.len() < HEADER_LEN {
                return None;
            }
            if bytes[0..4] != DISK_MAGIC {
                return None;
            }
            let version = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
            if version != DISK_FORMAT_VERSION {
                return None;
            }
            let kind = ArtifactKind::from_u32(u32::from_le_bytes(bytes[8..12].try_into().ok()?))?;
            if kind != expected_kind {
                return None;
            }
            if bytes[12..44] != key.0 {
                return None;
            }
            let payload_len =
                usize::try_from(u64::from_le_bytes(bytes[44..52].try_into().ok()?)).ok()?;
            if payload_len > MAX_CODEC_BYTES || bytes.len() != HEADER_LEN + payload_len {
                return None;
            }
            let expected_hash: [u8; 32] = bytes[52..84].try_into().ok()?;
            let payload = &bytes[84..];
            if fast_payload_checksum(payload) != expected_hash {
                return None;
            }
            decode(payload)
        };
        // SAFETY: `.flpkg` entries are published strictly via write-to-temp +
        // atomic rename and never mutated in place after publication; the map
        // lives strictly within this function call.
        if let Ok(mapped) = unsafe { memmap2::Mmap::map(&file) } {
            return validate_and_decode(&mapped);
        }
        let bytes = fs::read(path).ok()?;
        validate_and_decode(&bytes)
    }

    /// Load and validate a cached payload into an owned buffer. Any I/O error,
    /// header mismatch, truncation, or checksum mismatch cleanly returns `None`
    /// so the caller rebuilds from source.
    pub fn load(&self, key: &PackageSnapshotKey, expected_kind: ArtifactKind) -> Option<Vec<u8>> {
        self.load_with(key, expected_kind, |payload| Some(payload.to_vec()))
    }

    /// Atomically write `(key, kind, payload)` using a same-directory temp file + rename.
    pub fn store(
        &self,
        key: &PackageSnapshotKey,
        kind: ArtifactKind,
        payload: &[u8],
    ) -> Result<Option<PathBuf>, String> {
        if !self.enabled {
            return Ok(None);
        }
        if payload.len() > MAX_CODEC_BYTES {
            return Err("snapshot payload exceeds maximum cache size".into());
        }
        let target = self.entry_path(key);
        let parent = target
            .parent()
            .ok_or_else(|| "cache target path has no parent directory".to_string())?;
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create cache dir '{}': {e}", parent.display()))?;

        let seq = TMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let tmp = parent.join(format!(
            ".{}.{}.{}.tmp",
            key.to_hex(),
            std::process::id(),
            seq
        ));

        let payload_hash = fast_payload_checksum(payload);
        let write_result = (|| -> std::io::Result<()> {
            let mut file = File::create(&tmp)?;
            file.write_all(&DISK_MAGIC)?;
            file.write_all(&DISK_FORMAT_VERSION.to_le_bytes())?;
            file.write_all(&(kind as u32).to_le_bytes())?;
            file.write_all(&key.0)?;
            file.write_all(&(payload.len() as u64).to_le_bytes())?;
            file.write_all(&payload_hash)?;
            file.write_all(payload)?;
            file.sync_data()?;
            Ok(())
        })();
        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp);
            return Err(format!(
                "cannot write cache entry '{}': {err}",
                tmp.display()
            ));
        }

        if let Err(err) = fs::rename(&tmp, &target) {
            let _ = fs::remove_file(&tmp);
            return Err(format!(
                "cannot publish cache entry '{}': {err}",
                target.display()
            ));
        }

        Ok(Some(target))
    }

    /// Remove cached `.flpkg` snapshots and stale temp files under this cache root.
    pub fn clean(&self) -> Result<CleanReport, String> {
        if !self.enabled {
            return Ok(CleanReport {
                root: self.root.clone(),
                removed_files: 0,
                removed_bytes: 0,
            });
        }
        let mut report = CleanReport {
            root: self.root.clone(),
            removed_files: 0,
            removed_bytes: 0,
        };
        if !self.root.exists() {
            return Ok(report);
        }
        let entries = fs::read_dir(&self.root).map_err(|e| {
            format!(
                "cannot inspect cache directory '{}': {e}",
                self.root.display()
            )
        })?;
        for entry in entries {
            let entry = entry.map_err(|e| {
                format!("cannot read cache directory '{}': {e}", self.root.display())
            })?;
            let path = entry.path();
            let name = entry.file_name();
            let is_version_dir = name
                .to_str()
                .is_some_and(|s| s.starts_with('v') && s[1..].bytes().all(|b| b.is_ascii_digit()));
            if is_version_dir && path.is_dir() {
                clean_version_dir(&path, &mut report)?;
                let _ = fs::remove_dir(&path);
            }
        }
        Ok(report)
    }
}

fn clean_version_dir(dir: &Path, report: &mut CleanReport) -> Result<(), String> {
    let entries = fs::read_dir(dir)
        .map_err(|e| format!("cannot inspect cache directory '{}': {e}", dir.display()))?;
    for entry in entries {
        let entry =
            entry.map_err(|e| format!("cannot read cache directory '{}': {e}", dir.display()))?;
        let path = entry.path();
        if path.is_dir() {
            clean_version_dir(&path, report)?;
            let _ = fs::remove_dir(&path);
        } else if path.is_file() {
            let is_cache_artifact = path.extension().is_some_and(|ext| ext == "flpkg")
                || path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with('.') && n.ends_with(".tmp"));
            if is_cache_artifact {
                let bytes = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                fs::remove_file(&path).map_err(|e| {
                    format!("cannot remove cache artifact '{}': {e}", path.display())
                })?;
                report.removed_files += 1;
                report.removed_bytes = report.removed_bytes.saturating_add(bytes);
            }
        }
    }
    Ok(())
}

/// Summary of a cache cleanup pass (`luna clean`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CleanReport {
    pub root: PathBuf,
    pub removed_files: usize,
    pub removed_bytes: u64,
}

impl fmt::Display for CleanReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(clean (path {}) (removed-files {}) (removed-bytes {}))",
            nir::program::Literal::String(self.root.to_string_lossy().into_owned()),
            self.removed_files,
            self.removed_bytes
        )
    }
}

/// Clear in-process package caches and remove `.flpkg` artifacts from disk.
pub fn clean_cache(cache_dir: Option<&Path>) -> Result<CleanReport, String> {
    global_parsed_cache().clear();
    global_resolved_base_cache().clear();
    global_hir_base_cache().clear();
    global_verified_cache().clear();
    global_verified_check_cache().clear();
    global_elaborated_cache().clear();
    global_stage4_cache().clear();
    global_resolved_export_cache().clear();
    let root = cache_dir
        .map(PathBuf::from)
        .unwrap_or_else(DiskPackageCache::default_location);
    DiskPackageCache::new(root).clean()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
}

struct MemoryCacheInner<T> {
    capacity: usize,
    entries: HashMap<(PackageSnapshotKey, ArtifactKind), Arc<T>>,
    order: VecDeque<(PackageSnapshotKey, ArtifactKind)>,
    stats: CacheStats,
}

/// Thread-safe bounded in-process LRU cache for deserialized/frozen package bases.
pub struct MemoryPackageCache<T> {
    inner: Mutex<MemoryCacheInner<T>>,
}

impl<T> MemoryPackageCache<T> {
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(MemoryCacheInner {
                capacity,
                entries: HashMap::new(),
                order: VecDeque::new(),
                stats: CacheStats::default(),
            }),
        }
    }

    pub fn get(&self, key: PackageSnapshotKey, kind: ArtifactKind) -> Option<Arc<T>> {
        let mut inner = self.inner.lock().expect("memory cache lock poisoned");
        let full_key = (key, kind);
        if let Some(value) = inner.entries.get(&full_key).cloned() {
            inner.stats.hits += 1;
            if let Some(pos) = inner.order.iter().position(|k| *k == full_key) {
                inner.order.remove(pos);
                inner.order.push_back(full_key);
            }
            Some(value)
        } else {
            inner.stats.misses += 1;
            None
        }
    }

    pub fn insert(&self, key: PackageSnapshotKey, kind: ArtifactKind, value: Arc<T>) {
        let mut inner = self.inner.lock().expect("memory cache lock poisoned");
        if inner.capacity == 0 {
            return;
        }
        let full_key = (key, kind);
        if inner.entries.contains_key(&full_key) {
            inner.entries.insert(full_key, value);
            if let Some(pos) = inner.order.iter().position(|k| *k == full_key) {
                inner.order.remove(pos);
            }
            inner.order.push_back(full_key);
            return;
        }
        if inner.entries.len() == inner.capacity {
            if let Some(evicted) = inner.order.pop_front() {
                inner.entries.remove(&evicted);
            }
        }
        inner.entries.insert(full_key, value);
        inner.order.push_back(full_key);
    }

    pub fn clear(&self) {
        let mut inner = self.inner.lock().expect("memory cache lock poisoned");
        inner.entries.clear();
        inner.order.clear();
    }

    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .expect("memory cache lock poisoned")
            .entries
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn stats(&self) -> CacheStats {
        self.inner.lock().expect("memory cache lock poisoned").stats
    }
}

// ---------------------------------------------------------------------------
// Portable ParsedPackage & VerifiedUpstream Snapshot Codecs + Global Caches
// ---------------------------------------------------------------------------

/// Compute a deterministic key for a package's parsed AST snapshot from
/// precomputed per-file SHA-256 digests, preserving raw `OsStr` path bytes
/// and empty discovered `source_directories`.
pub fn compute_parsed_package_key_from_hashes(
    package_name: &str,
    files: &[(&Path, [u8; 32])],
    source_directories: &[PathBuf],
) -> PackageSnapshotKey {
    let mut sorted_dirs: Vec<&Path> = source_directories.iter().map(PathBuf::as_path).collect();
    sorted_dirs.sort_by(|a, b| a.as_os_str().cmp(b.as_os_str()));
    sorted_dirs.dedup_by(|a, b| a.as_os_str() == b.as_os_str());

    let mut sorted: Vec<(&Path, [u8; 32])> = files.to_vec();
    sorted.sort_by(|(a, _), (b, _)| a.as_os_str().cmp(b.as_os_str()));

    let mut hasher = Sha256::new();
    hasher.update_str(std::str::from_utf8(PARSED_PKG_KEY_DOMAIN_V2).expect("ASCII domain tag"));
    let compiler = compiler_fingerprint();
    hasher.update(&compiler);
    hasher.update_str(package_name);
    hasher.update_u64(sorted_dirs.len() as u64);
    for dir in sorted_dirs {
        hasher.update_os_str(dir.as_os_str());
    }
    hasher.update_u64(sorted.len() as u64);
    for (rel, digest) in sorted {
        hasher.update_os_str(rel.as_os_str());
        hasher.update(&digest);
    }
    PackageSnapshotKey(hasher.finalize())
}

/// Compute a deterministic key for a package's parsed AST snapshot, preserving
/// raw `OsStr` path bytes and empty discovered `source_directories`.
pub fn compute_parsed_package_key(
    package_name: &str,
    files: &[(PathBuf, &[u8])],
    source_directories: &[PathBuf],
) -> PackageSnapshotKey {
    let hashed: Vec<(&Path, [u8; 32])> = files
        .iter()
        .map(|(path, bytes)| (path.as_path(), Sha256::hash(bytes)))
        .collect();
    compute_parsed_package_key_from_hashes(package_name, &hashed, source_directories)
}

/// Deterministic byte tag for protocol selectors so upstream verification caches
/// invalidate when any source protocol or intrinsic selector changes.
pub fn encode_selectors_tag(
    selectors: &crate::protocols::type_constructors::Selectors<'_>,
) -> Vec<u8> {
    let crate::protocols::type_constructors::Selectors {
        dispatch_fuel,
        host_fma,
        host_sqrt,
        host_copysign,
        comptime_intrinsics,
        host_intrinsics,
        clone,
        copy,
        default_trait,
        drop,
        index,
        index_mut,
        space_apply,
        comptime_index,
        iterator,
        into_iterator,
        variadic_collector,
        try_variadic_collector,
        extended_variadic_collector,
        ordering,
        equality,
        comptime_ordering,
        comptime_equality,
        list_pattern,
        comptime_list_pattern,
        stable_list_pattern,
        list_pattern_endless,
        stable_list_pattern_endless,
        range_full,
        range_from,
        range_to,
        range_to_inclusive,
        range,
        range_inclusive,
        range_end,
        range_pattern,
        stable_range_pattern,
        concat,
        comptime_concat,
        concat_pattern,
        stable_concat_pattern,
        map_pattern,
        stable_map_pattern,
        struct_pattern,
        stable_struct_pattern,
        type_pattern,
        literal_into,
        implies,
        comptime_implies,
        handle_error,
        deref,
        deref_mut,
        reference,
        implicit_passing,
        call_context,
        call_description,
        source_span,
        arithmetic,
        compound_arithmetic,
        comptime_compound_arithmetic,
        comptime_arithmetic,
        splice,
        meta_list,
        tuple,
        array,
        maybe_uninit_storage,
        manually_drop_storage,
        as_cell,
    } = selectors;

    let mut writer = BinaryWriter::new();
    let write_opt_str = |w: &mut BinaryWriter, value: Option<&str>| match value {
        Some(s) => {
            w.write_bool(true);
            w.write_str(s);
        }
        None => w.write_bool(false),
    };
    let write_intrinsics =
        |w: &mut BinaryWriter, items: &[(nir::intrinsics::Operation, String)]| {
            let mut entries: Vec<(&str, &str)> = items
                .iter()
                .map(|(op, sel)| (op.name(), sel.as_str()))
                .collect();
            entries.sort();
            w.write_u64(entries.len() as u64);
            for (op, sel) in entries {
                w.write_str(op);
                w.write_str(sel);
            }
        };

    match dispatch_fuel {
        Some(fuel) => {
            writer.write_bool(true);
            writer.write_u64(*fuel as u64);
        }
        None => writer.write_bool(false),
    }
    write_opt_str(&mut writer, *host_fma);
    write_opt_str(&mut writer, *host_sqrt);
    write_opt_str(&mut writer, *host_copysign);
    write_intrinsics(&mut writer, comptime_intrinsics);
    write_intrinsics(&mut writer, host_intrinsics);
    for opt in [
        *clone,
        *copy,
        *default_trait,
        *drop,
        *index,
        *index_mut,
        *space_apply,
        *comptime_index,
        *iterator,
        *into_iterator,
        *variadic_collector,
        *try_variadic_collector,
        *extended_variadic_collector,
        *ordering,
        *equality,
        *comptime_ordering,
        *comptime_equality,
        *list_pattern,
        *comptime_list_pattern,
        *stable_list_pattern,
        *list_pattern_endless,
        *stable_list_pattern_endless,
        *range_full,
        *range_from,
        *range_to,
        *range_to_inclusive,
        *range,
        *range_inclusive,
        *range_end,
        *range_pattern,
        *stable_range_pattern,
        *concat,
        *comptime_concat,
        *concat_pattern,
        *stable_concat_pattern,
        *map_pattern,
        *stable_map_pattern,
        *struct_pattern,
        *stable_struct_pattern,
        *type_pattern,
        *literal_into,
        *implies,
        *comptime_implies,
        *handle_error,
        *deref,
        *deref_mut,
        *reference,
        *implicit_passing,
        *call_context,
        *call_description,
        *source_span,
        *splice,
        *meta_list,
        *tuple,
        *array,
        *maybe_uninit_storage,
        *manually_drop_storage,
        *as_cell,
    ] {
        write_opt_str(&mut writer, opt);
    }
    for opt in arithmetic {
        write_opt_str(&mut writer, *opt);
    }
    for opt in compound_arithmetic {
        write_opt_str(&mut writer, *opt);
    }
    for opt in comptime_compound_arithmetic {
        write_opt_str(&mut writer, *opt);
    }
    for opt in comptime_arithmetic {
        write_opt_str(&mut writer, *opt);
    }
    writer.into_vec()
}

#[derive(Clone, Debug)]
pub struct CachedParsedFile {
    pub rel_path: String,
    pub content_hash: [u8; 32],
    pub ast: Option<Ast>,
}

#[derive(Clone, Debug, Default)]
pub struct CachedParsedPackage {
    pub files: Vec<CachedParsedFile>,
}

fn bounded_count(
    reader: &mut BinaryReader<'_>,
    min_item_bytes: usize,
) -> Result<usize, CodecError> {
    let raw = reader.read_u64()?;
    let count = usize::try_from(raw).map_err(|_| CodecError::LengthLimitExceeded)?;
    if count > MAX_CODEC_ELEMENTS {
        return Err(CodecError::LengthLimitExceeded);
    }
    if min_item_bytes > 0 {
        let needed = count
            .checked_mul(min_item_bytes)
            .ok_or(CodecError::LengthLimitExceeded)?;
        if needed > reader.remaining() {
            return Err(CodecError::UnexpectedEof);
        }
    }
    Ok(count)
}

fn encode_ast(writer: &mut BinaryWriter, ast: &Ast) -> Result<(), CodecError> {
    ast.validate_structure()
        .map_err(|_| CodecError::InvalidStructure("invalid AST layout before encoding"))?;
    if ast.nodes.is_empty()
        || ast.nodes.len() != ast.spans.len()
        || ast.nodes.len() != ast.children_start.len()
        || ast.nodes.len() != ast.children_len.len()
    {
        return Err(CodecError::InvalidStructure(
            "mismatched AST parallel vector lengths",
        ));
    }

    let mut children = ast.children.clone();
    let mut strings: Vec<String> = Vec::new();
    let mut string_ids: HashMap<Symbol, u32> = HashMap::new();

    for (idx, &kind) in ast.nodes.iter().enumerate().skip(1) {
        if kind == NodeKind::Id {
            let start = ast.children_start[idx] as usize;
            let len = ast.children_len[idx] as usize;
            if len != 2 || start.checked_add(1).is_none_or(|end| end >= children.len()) {
                return Err(CodecError::InvalidStructure(
                    "invalid NodeKind::Id storage slots",
                ));
            }
            let hi = children[start];
            let lo = children[start + 1];
            // SAFETY: Validated AST `NodeKind::Id` nodes produced by Parser (or
            // decoded in this process) store `(hi, lo)` from `Symbol::to_raw_parts`.
            let sym = unsafe { Symbol::from_raw_parts(hi, lo) };
            let table_idx = match string_ids.get(&sym) {
                Some(&existing) => existing,
                None => {
                    let next = u32::try_from(strings.len())
                        .map_err(|_| CodecError::LengthLimitExceeded)?;
                    strings.push(sym.as_str().to_owned());
                    string_ids.insert(sym, next);
                    next
                }
            };
            children[start] = table_idx;
            children[start + 1] = 0;
        }
    }

    writer.write_u64(strings.len() as u64);
    for text in &strings {
        writer.write_str(text);
    }

    writer.write_u32(ast.root);
    writer.write_u64(ast.nodes.len() as u64);
    let base = ast.file_byte_pos.0;
    for i in 0..ast.nodes.len() {
        writer.write_u32(ast.nodes[i] as u32);
        let span = ast.spans[i];
        if i == 0 || span == DUMMY_SP {
            writer.write_bool(true);
        } else {
            let rel_lo = span
                .lo()
                .0
                .checked_sub(base)
                .ok_or(CodecError::InvalidStructure("span lo precedes file start"))?;
            let rel_hi = span
                .hi()
                .0
                .checked_sub(base)
                .ok_or(CodecError::InvalidStructure("span hi precedes file start"))?;
            writer.write_bool(false);
            writer.write_u32(rel_lo);
            writer.write_u32(rel_hi);
        }
        writer.write_u32(ast.children_start[i]);
        writer.write_u32(ast.children_len[i]);
    }

    writer.write_u64(children.len() as u64);
    for word in children {
        writer.write_u32(word);
    }
    Ok(())
}

fn decode_ast(reader: &mut BinaryReader<'_>) -> Result<Ast, CodecError> {
    let string_count = bounded_count(reader, 8)?;
    let mut interned_parts = Vec::with_capacity(string_count);
    for _ in 0..string_count {
        let sym = Symbol::intern(reader.read_str()?);
        interned_parts.push(sym.to_raw_parts());
    }

    let root = reader.read_u32()?;
    // Minimum per node: u32 kind (4) + bool is_dummy (1) + u32 start (4) + u32 len (4) = 13 bytes.
    let node_count = bounded_count(reader, 13)?;
    if node_count == 0 {
        return Err(CodecError::InvalidStructure("missing AST sentinel node 0"));
    }

    let mut nodes = Vec::with_capacity(node_count);
    let mut spans = Vec::with_capacity(node_count);
    let mut children_start = Vec::with_capacity(node_count);
    let mut children_len = Vec::with_capacity(node_count);
    for idx in 0..node_count {
        let kind_raw = reader.read_u32()?;
        let kind = NodeKind::from_u32(kind_raw).ok_or(CodecError::InvalidStructure(
            "unknown AST NodeKind discriminant",
        ))?;
        if idx == 0 && kind != NodeKind::Invalid {
            return Err(CodecError::InvalidStructure(
                "AST sentinel node 0 must be Invalid",
            ));
        }
        let is_dummy = reader.read_bool()?;
        let span = if is_dummy {
            DUMMY_SP
        } else {
            let rel_lo = reader.read_u32()?;
            let rel_hi = reader.read_u32()?;
            if rel_lo > rel_hi {
                return Err(CodecError::InvalidStructure("inverted AST span bounds"));
            }
            let lo = rel_lo.checked_add(1).ok_or(CodecError::InvalidStructure(
                "AST span lo overflows BytePos(1) base",
            ))?;
            let hi = rel_hi.checked_add(1).ok_or(CodecError::InvalidStructure(
                "AST span hi overflows BytePos(1) base",
            ))?;
            Span::new(BytePos(lo), BytePos(hi))
        };
        let start = reader.read_u32()?;
        let len = reader.read_u32()?;
        nodes.push(kind);
        spans.push(span);
        children_start.push(start);
        children_len.push(len);
    }

    let children_count = bounded_count(reader, 4)?;
    if children_count == 0 {
        return Err(CodecError::InvalidStructure(
            "missing AST children sentinel 0",
        ));
    }
    let mut children = Vec::with_capacity(children_count);
    for _ in 0..children_count {
        children.push(reader.read_u32()?);
    }

    for (idx, &kind) in nodes.iter().enumerate().skip(1) {
        if kind == NodeKind::Id {
            let start = children_start[idx] as usize;
            let len = children_len[idx] as usize;
            if len != 2 || start.checked_add(1).is_none_or(|end| end >= children.len()) {
                return Err(CodecError::InvalidStructure(
                    "invalid decoded NodeKind::Id storage slots",
                ));
            }
            let sym_idx = children[start] as usize;
            if children[start + 1] != 0 {
                return Err(CodecError::InvalidStructure(
                    "corrupt NodeKind::Id symbol sentinel",
                ));
            }
            let &(hi, lo) = interned_parts
                .get(sym_idx)
                .ok_or(CodecError::InvalidStructure(
                    "AST NodeKind::Id string table index out of bounds",
                ))?;
            children[start] = hi;
            children[start + 1] = lo;
        }
    }

    let ast = Ast {
        nodes,
        spans,
        children_start,
        children_len,
        children,
        root,
        file_byte_pos: BytePos(1),
    };
    if root != 0 && ast.get_node_kind(root).is_none() {
        return Err(CodecError::InvalidStructure("AST root out of bounds"));
    }
    ast.validate_structure()
        .map_err(|_| CodecError::InvalidStructure("AST failed structural validation"))?;
    Ok(ast)
}

pub fn encode_parsed_package(pkg: &CachedParsedPackage) -> Result<Vec<u8>, CodecError> {
    let mut writer = BinaryWriter::new();
    writer.write_u32(PARSED_PKG_CODEC_VERSION);
    writer.write_u64(pkg.files.len() as u64);
    for file in &pkg.files {
        writer.write_str(&file.rel_path);
        writer.write_array32(&file.content_hash);
        match &file.ast {
            Some(ast) => {
                writer.write_bool(true);
                encode_ast(&mut writer, ast)?;
            }
            None => writer.write_bool(false),
        }
        if writer.as_slice().len() > MAX_CODEC_BYTES {
            return Err(CodecError::LengthLimitExceeded);
        }
    }
    Ok(writer.into_vec())
}

pub fn decode_parsed_package(data: &[u8]) -> Result<CachedParsedPackage, CodecError> {
    if data.len() > MAX_CODEC_BYTES {
        return Err(CodecError::LengthLimitExceeded);
    }
    let mut reader = BinaryReader::new(data);
    let version = reader.read_u32()?;
    if version != PARSED_PKG_CODEC_VERSION {
        return Err(CodecError::InvalidStructure(
            "unsupported parsed package codec version",
        ));
    }
    // Minimum per file: 8-byte path len + 32-byte hash + 1-byte has_ast flag = 41 bytes.
    let file_count = bounded_count(&mut reader, 41)?;
    let mut files = Vec::with_capacity(file_count);
    for _ in 0..file_count {
        let rel_path = reader.read_str()?.to_owned();
        let content_hash = reader.read_array32()?;
        let has_ast = reader.read_bool()?;
        let ast = if has_ast {
            Some(decode_ast(&mut reader)?)
        } else {
            None
        };
        files.push(CachedParsedFile {
            rel_path,
            content_hash,
            ast,
        });
    }
    if reader.remaining() != 0 {
        return Err(CodecError::InvalidStructure(
            "trailing bytes in parsed package snapshot",
        ));
    }
    Ok(CachedParsedPackage { files })
}

/// Cached selector-resolved protocol declaration IDs and host intrinsic tags
/// for a verified closed-upstream prefix, allowing warm downstream compiles to
/// skip scanning all upstream HIR owners during `protocols::resolve_source`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedUpstreamProtocols {
    pub dispatch_fuel: Option<usize>,
    pub host_fma: Option<(nir::DeclarationId, String)>,
    pub host_sqrt: Option<(nir::DeclarationId, String)>,
    pub host_copysign: Option<(nir::DeclarationId, String)>,
    pub comptime_intrinsics: Vec<((nir::DeclarationId, String), nir::intrinsics::Operation)>,
    pub host_intrinsics: Vec<((nir::DeclarationId, String), nir::intrinsics::Operation)>,
    pub single_decls: Vec<Option<nir::DeclarationId>>,
    pub arithmetic: [Option<nir::DeclarationId>; 7],
    pub compound_arithmetic: [Option<nir::DeclarationId>; 5],
    pub comptime_compound_arithmetic: [Option<nir::DeclarationId>; 5],
    pub comptime_arithmetic: [Option<nir::DeclarationId>; 7],
}

impl CachedUpstreamProtocols {
    const SINGLE_DECL_COUNT: usize = 58;

    pub fn from_protocols(p: &elaboration::program::Protocols) -> Self {
        let single_decls = vec![
            p.clone,
            p.copy,
            p.default_trait,
            p.drop,
            p.index,
            p.index_mut,
            p.space_apply,
            p.comptime_index,
            p.iterator,
            p.into_iterator,
            p.variadic_collector,
            p.try_variadic_collector,
            p.extended_variadic_collector,
            p.ordering,
            p.equality,
            p.comptime_ordering,
            p.comptime_equality,
            p.list_pattern,
            p.comptime_list_pattern,
            p.stable_list_pattern,
            p.list_pattern_endless,
            p.stable_list_pattern_endless,
            p.range_full,
            p.range_from,
            p.range_to,
            p.range_to_inclusive,
            p.range,
            p.range_inclusive,
            p.range_end,
            p.range_pattern,
            p.stable_range_pattern,
            p.concat,
            p.comptime_concat,
            p.concat_pattern,
            p.stable_concat_pattern,
            p.map_pattern,
            p.stable_map_pattern,
            p.struct_pattern,
            p.stable_struct_pattern,
            p.type_pattern,
            p.literal_into,
            p.implies,
            p.comptime_implies,
            p.handle_error,
            p.deref,
            p.deref_mut,
            p.reference,
            p.implicit_passing,
            p.call_context,
            p.call_description,
            p.source_span,
            p.splice,
            p.meta_list,
            p.tuple,
            p.array,
            p.maybe_uninit_storage,
            p.manually_drop_storage,
            p.as_cell,
        ];
        debug_assert_eq!(single_decls.len(), Self::SINGLE_DECL_COUNT);
        Self {
            dispatch_fuel: p.dispatch_fuel,
            host_fma: p.host_fma.clone(),
            host_sqrt: p.host_sqrt.clone(),
            host_copysign: p.host_copysign.clone(),
            comptime_intrinsics: p.comptime_intrinsics.clone(),
            host_intrinsics: p.host_intrinsics.clone(),
            single_decls,
            arithmetic: p.arithmetic,
            compound_arithmetic: p.compound_arithmetic,
            comptime_compound_arithmetic: p.comptime_compound_arithmetic,
            comptime_arithmetic: p.comptime_arithmetic,
        }
    }

    pub fn apply_to(&self, p: &mut elaboration::program::Protocols) -> bool {
        if self.single_decls.len() != Self::SINGLE_DECL_COUNT {
            return false;
        }
        p.dispatch_fuel = self.dispatch_fuel;
        p.host_fma = self.host_fma.clone();
        p.host_sqrt = self.host_sqrt.clone();
        p.host_copysign = self.host_copysign.clone();
        p.comptime_intrinsics = self.comptime_intrinsics.clone();
        p.host_intrinsics = self.host_intrinsics.clone();
        let mut it = self.single_decls.iter().copied();
        let mut next = || it.next().expect("validated single_decls len");
        p.clone = next();
        p.copy = next();
        p.default_trait = next();
        p.drop = next();
        p.index = next();
        p.index_mut = next();
        p.space_apply = next();
        p.comptime_index = next();
        p.iterator = next();
        p.into_iterator = next();
        p.variadic_collector = next();
        p.try_variadic_collector = next();
        p.extended_variadic_collector = next();
        p.ordering = next();
        p.equality = next();
        p.comptime_ordering = next();
        p.comptime_equality = next();
        p.list_pattern = next();
        p.comptime_list_pattern = next();
        p.stable_list_pattern = next();
        p.list_pattern_endless = next();
        p.stable_list_pattern_endless = next();
        p.range_full = next();
        p.range_from = next();
        p.range_to = next();
        p.range_to_inclusive = next();
        p.range = next();
        p.range_inclusive = next();
        p.range_end = next();
        p.range_pattern = next();
        p.stable_range_pattern = next();
        p.concat = next();
        p.comptime_concat = next();
        p.concat_pattern = next();
        p.stable_concat_pattern = next();
        p.map_pattern = next();
        p.stable_map_pattern = next();
        p.struct_pattern = next();
        p.stable_struct_pattern = next();
        p.type_pattern = next();
        p.literal_into = next();
        p.implies = next();
        p.comptime_implies = next();
        p.handle_error = next();
        p.deref = next();
        p.deref_mut = next();
        p.reference = next();
        p.implicit_passing = next();
        p.call_context = next();
        p.call_description = next();
        p.source_span = next();
        p.splice = next();
        p.meta_list = next();
        p.tuple = next();
        p.array = next();
        p.maybe_uninit_storage = next();
        p.manually_drop_storage = next();
        p.as_cell = next();
        p.arithmetic = self.arithmetic;
        p.compound_arithmetic = self.compound_arithmetic;
        p.comptime_compound_arithmetic = self.comptime_compound_arithmetic;
        p.comptime_arithmetic = self.comptime_arithmetic;
        true
    }
}

fn write_opt_decl(writer: &mut BinaryWriter, decl: Option<nir::DeclarationId>) {
    match decl {
        Some(id) => {
            writer.write_u8(1);
            writer.write_u64(id.package);
            writer.write_u32(id.local);
        }
        None => writer.write_u8(0),
    }
}

fn read_opt_decl(reader: &mut BinaryReader<'_>) -> Result<Option<nir::DeclarationId>, CodecError> {
    match reader.read_u8()? {
        0 => Ok(None),
        1 => Ok(Some(nir::DeclarationId {
            package: reader.read_u64()?,
            local: reader.read_u32()?,
        })),
        _ => Err(CodecError::InvalidStructure(
            "invalid Option<DeclarationId> tag",
        )),
    }
}

fn write_opt_host_pair(writer: &mut BinaryWriter, pair: &Option<(nir::DeclarationId, String)>) {
    match pair {
        Some((id, name)) => {
            writer.write_u8(1);
            writer.write_u64(id.package);
            writer.write_u32(id.local);
            writer.write_str(name);
        }
        None => writer.write_u8(0),
    }
}

fn read_opt_host_pair(
    reader: &mut BinaryReader<'_>,
) -> Result<Option<(nir::DeclarationId, String)>, CodecError> {
    match reader.read_u8()? {
        0 => Ok(None),
        1 => {
            let package = reader.read_u64()?;
            let local = reader.read_u32()?;
            let name = reader.read_str()?.to_owned();
            Ok(Some((nir::DeclarationId { package, local }, name)))
        }
        _ => Err(CodecError::InvalidStructure("invalid host pair tag")),
    }
}

fn write_intrinsic_list(
    writer: &mut BinaryWriter,
    items: &[((nir::DeclarationId, String), nir::intrinsics::Operation)],
) {
    writer.write_u64(items.len() as u64);
    for ((id, name), op) in items {
        writer.write_u64(id.package);
        writer.write_u32(id.local);
        writer.write_str(name);
        let idx = nir::intrinsics::Operation::ALL
            .iter()
            .position(|cand| cand == op)
            .expect("intrinsic operation in ALL") as u32;
        writer.write_u32(idx);
    }
}

fn read_intrinsic_list(
    reader: &mut BinaryReader<'_>,
) -> Result<Vec<((nir::DeclarationId, String), nir::intrinsics::Operation)>, CodecError> {
    let count = bounded_count(reader, 16)?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let package = reader.read_u64()?;
        let local = reader.read_u32()?;
        let name = reader.read_str()?.to_owned();
        let op_idx = reader.read_u32()? as usize;
        let op = *nir::intrinsics::Operation::ALL
            .get(op_idx)
            .ok_or(CodecError::InvalidStructure("invalid intrinsic op index"))?;
        out.push(((nir::DeclarationId { package, local }, name), op));
    }
    Ok(out)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedUpstreamCertificate {
    pub upstream_identities: Vec<u64>,
    pub resolved_protocols: Option<CachedUpstreamProtocols>,
}

pub fn encode_verified_upstream(cert: &VerifiedUpstreamCertificate) -> Vec<u8> {
    let mut writer = BinaryWriter::new();
    writer.write_u32(VERIFIED_UPSTREAM_CODEC_VERSION);
    writer.write_u64(cert.upstream_identities.len() as u64);
    for &id in &cert.upstream_identities {
        writer.write_u64(id);
    }
    match &cert.resolved_protocols {
        Some(proto) => {
            writer.write_u8(1);
            match proto.dispatch_fuel {
                Some(fuel) => {
                    writer.write_u8(1);
                    writer.write_u64(fuel as u64);
                }
                None => writer.write_u8(0),
            }
            write_opt_host_pair(&mut writer, &proto.host_fma);
            write_opt_host_pair(&mut writer, &proto.host_sqrt);
            write_opt_host_pair(&mut writer, &proto.host_copysign);
            write_intrinsic_list(&mut writer, &proto.comptime_intrinsics);
            write_intrinsic_list(&mut writer, &proto.host_intrinsics);
            writer.write_u64(proto.single_decls.len() as u64);
            for &decl in &proto.single_decls {
                write_opt_decl(&mut writer, decl);
            }
            for &decl in &proto.arithmetic {
                write_opt_decl(&mut writer, decl);
            }
            for &decl in &proto.compound_arithmetic {
                write_opt_decl(&mut writer, decl);
            }
            for &decl in &proto.comptime_compound_arithmetic {
                write_opt_decl(&mut writer, decl);
            }
            for &decl in &proto.comptime_arithmetic {
                write_opt_decl(&mut writer, decl);
            }
        }
        None => writer.write_u8(0),
    }
    writer.into_vec()
}

pub fn decode_verified_upstream(data: &[u8]) -> Result<VerifiedUpstreamCertificate, CodecError> {
    let mut reader = BinaryReader::new(data);
    let version = reader.read_u32()?;
    if version != VERIFIED_UPSTREAM_CODEC_VERSION {
        return Err(CodecError::InvalidStructure(
            "unsupported verified upstream certificate version",
        ));
    }
    let count = bounded_count(&mut reader, 8)?;
    let mut upstream_identities = Vec::with_capacity(count);
    for _ in 0..count {
        upstream_identities.push(reader.read_u64()?);
    }
    let resolved_protocols = match reader.read_u8()? {
        0 => None,
        1 => {
            let dispatch_fuel = match reader.read_u8()? {
                0 => None,
                1 => Some(
                    usize::try_from(reader.read_u64()?)
                        .map_err(|_| CodecError::InvalidStructure("dispatch_fuel overflow"))?,
                ),
                _ => return Err(CodecError::InvalidStructure("invalid dispatch_fuel tag")),
            };
            let host_fma = read_opt_host_pair(&mut reader)?;
            let host_sqrt = read_opt_host_pair(&mut reader)?;
            let host_copysign = read_opt_host_pair(&mut reader)?;
            let comptime_intrinsics = read_intrinsic_list(&mut reader)?;
            let host_intrinsics = read_intrinsic_list(&mut reader)?;
            let single_len = bounded_count(&mut reader, 1)?;
            let mut single_decls = Vec::with_capacity(single_len);
            for _ in 0..single_len {
                single_decls.push(read_opt_decl(&mut reader)?);
            }
            let mut arithmetic = [None; 7];
            for slot in &mut arithmetic {
                *slot = read_opt_decl(&mut reader)?;
            }
            let mut compound_arithmetic = [None; 5];
            for slot in &mut compound_arithmetic {
                *slot = read_opt_decl(&mut reader)?;
            }
            let mut comptime_compound_arithmetic = [None; 5];
            for slot in &mut comptime_compound_arithmetic {
                *slot = read_opt_decl(&mut reader)?;
            }
            let mut comptime_arithmetic = [None; 7];
            for slot in &mut comptime_arithmetic {
                *slot = read_opt_decl(&mut reader)?;
            }
            Some(CachedUpstreamProtocols {
                dispatch_fuel,
                host_fma,
                host_sqrt,
                host_copysign,
                comptime_intrinsics,
                host_intrinsics,
                single_decls,
                arithmetic,
                compound_arithmetic,
                comptime_compound_arithmetic,
                comptime_arithmetic,
            })
        }
        _ => {
            return Err(CodecError::InvalidStructure(
                "invalid resolved_protocols tag",
            ));
        }
    };
    if reader.remaining() != 0 {
        return Err(CodecError::InvalidStructure(
            "trailing bytes in verified upstream certificate",
        ));
    }
    Ok(VerifiedUpstreamCertificate {
        upstream_identities,
        resolved_protocols,
    })
}

pub fn global_parsed_cache() -> &'static MemoryPackageCache<CachedParsedPackage> {
    static CACHE: OnceLock<MemoryPackageCache<CachedParsedPackage>> = OnceLock::new();
    CACHE.get_or_init(|| MemoryPackageCache::new(256))
}

pub fn global_verified_cache() -> &'static MemoryPackageCache<VerifiedUpstreamCertificate> {
    static CACHE: OnceLock<MemoryPackageCache<VerifiedUpstreamCertificate>> = OnceLock::new();
    CACHE.get_or_init(|| MemoryPackageCache::new(64))
}

/// Stage 1 full-closure verification certificate for `luna check`.
///
/// Keyed by the complete closure Merkle hash (all packages including primary,
/// all dependency edges, config files, target layout, build modes/targets,
/// selectors including Copy/Drop, and compiler fingerprint). Recorded only when
/// elaboration, flow, purity, and Copy/Drop resource verification all succeed
/// with zero diagnostics and zero warnings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedCheckCertificate {
    pub primary: u32,
    pub primary_identity: u64,
    pub package_identities: Vec<u64>,
    pub observed_macro_inputs: macro_expander::ObservedMacroInputs,
}

impl VerifiedCheckCertificate {
    /// Returns true when the certificate matches the expected package identity
    /// set AND every recorded impure built-in macro input (`@builtin.env`,
    /// `@builtin.include_str`, `@builtin.include_bytes`) still matches the
    /// current environment and filesystem.
    pub fn matches_and_valid(&self, expected: &Self) -> bool {
        self.primary == expected.primary
            && self.primary_identity == expected.primary_identity
            && self.package_identities == expected.package_identities
            && self.observed_macro_inputs.validate_current()
    }
}

pub fn derive_verified_check_key(
    closure_key: PackageSnapshotKey,
    primary: u32,
    primary_identity: u64,
    builtin: Option<u32>,
    preludes: &[u32],
    force_directory_discovery_for_primary: bool,
) -> PackageSnapshotKey {
    let mut hasher = Sha256::new();
    hasher.update_str(std::str::from_utf8(VERIFIED_CHECK_KEY_DOMAIN_V1).expect("ASCII domain tag"));
    hasher.update(&closure_key.0);
    hasher.update_u32(primary);
    hasher.update_u64(primary_identity);
    match builtin {
        Some(id) => {
            hasher.update_bool(true);
            hasher.update_u32(id);
        }
        None => hasher.update_bool(false),
    }
    let mut sorted_preludes = preludes.to_vec();
    sorted_preludes.sort_unstable();
    sorted_preludes.dedup();
    hasher.update_u64(sorted_preludes.len() as u64);
    for id in sorted_preludes {
        hasher.update_u32(id);
    }
    hasher.update_bool(force_directory_discovery_for_primary);
    PackageSnapshotKey(hasher.finalize())
}

pub fn encode_verified_check(cert: &VerifiedCheckCertificate) -> Vec<u8> {
    let mut writer = BinaryWriter::new();
    writer.write_u32(VERIFIED_CHECK_CODEC_VERSION);
    writer.write_u32(cert.primary);
    writer.write_u64(cert.primary_identity);
    writer.write_u64(cert.package_identities.len() as u64);
    for &id in &cert.package_identities {
        writer.write_u64(id);
    }
    writer.write_u64(cert.observed_macro_inputs.env_vars.len() as u64);
    for (name, digest) in &cert.observed_macro_inputs.env_vars {
        writer.write_str(name);
        match digest {
            Some(d) => {
                writer.write_bool(true);
                writer.write_array32(d);
            }
            None => writer.write_bool(false),
        }
    }
    writer.write_u64(cert.observed_macro_inputs.included_files.len() as u64);
    for (path, digest) in &cert.observed_macro_inputs.included_files {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            writer.write_bytes(path.as_os_str().as_bytes());
        }
        #[cfg(not(unix))]
        {
            writer.write_str(&path.to_string_lossy());
        }
        writer.write_array32(digest);
    }
    writer.into_vec()
}

pub fn decode_verified_check(bytes: &[u8]) -> Result<VerifiedCheckCertificate, CodecError> {
    let mut reader = BinaryReader::new(bytes);
    let version = reader.read_u32()?;
    if version != VERIFIED_CHECK_CODEC_VERSION {
        return Err(CodecError::InvalidStructure(
            "unsupported verified check certificate version",
        ));
    }
    let primary = reader.read_u32()?;
    let primary_identity = reader.read_u64()?;
    let count = bounded_count(&mut reader, 8)?;
    let mut package_identities = Vec::with_capacity(count);
    for _ in 0..count {
        package_identities.push(reader.read_u64()?);
    }
    let mut observed_macro_inputs = macro_expander::ObservedMacroInputs::default();
    let env_count = bounded_count(&mut reader, 9)?;
    for _ in 0..env_count {
        let name = reader.read_str()?.to_owned();
        let is_set = reader.read_bool()?;
        let digest = if is_set {
            Some(reader.read_array32()?)
        } else {
            None
        };
        observed_macro_inputs.env_vars.insert(name, digest);
    }
    let file_count = bounded_count(&mut reader, 40)?;
    for _ in 0..file_count {
        let raw_path = reader.read_bytes()?;
        #[cfg(unix)]
        let path = {
            use std::os::unix::ffi::OsStringExt;
            PathBuf::from(std::ffi::OsString::from_vec(raw_path.to_vec()))
        };
        #[cfg(not(unix))]
        let path = {
            let s = std::str::from_utf8(raw_path).map_err(|_| CodecError::InvalidUtf8)?;
            PathBuf::from(s)
        };
        let digest = reader.read_array32()?;
        observed_macro_inputs.included_files.insert(path, digest);
    }
    if reader.remaining() != 0 {
        return Err(CodecError::InvalidStructure(
            "trailing bytes in verified check certificate",
        ));
    }
    Ok(VerifiedCheckCertificate {
        primary,
        primary_identity,
        package_identities,
        observed_macro_inputs,
    })
}

pub fn global_verified_check_cache() -> &'static MemoryPackageCache<VerifiedCheckCertificate> {
    static CACHE: OnceLock<MemoryPackageCache<VerifiedCheckCertificate>> = OnceLock::new();
    CACHE.get_or_init(|| MemoryPackageCache::new(64))
}

pub fn global_resolved_base_cache() -> &'static MemoryPackageCache<resolve::PackageSetBase> {
    static CACHE: OnceLock<MemoryPackageCache<resolve::PackageSetBase>> = OnceLock::new();
    CACHE.get_or_init(|| MemoryPackageCache::new(32))
}

pub fn global_hir_base_cache() -> &'static MemoryPackageCache<Arc<[u8]>> {
    static CACHE: OnceLock<MemoryPackageCache<Arc<[u8]>>> = OnceLock::new();
    CACHE.get_or_init(|| MemoryPackageCache::new(32))
}

pub fn global_elaborated_cache()
-> &'static MemoryPackageCache<elaboration::program::CachedUpstreamBodies> {
    static CACHE: OnceLock<MemoryPackageCache<elaboration::program::CachedUpstreamBodies>> =
        OnceLock::new();
    CACHE.get_or_init(|| MemoryPackageCache::new(32))
}

// ---------------------------------------------------------------------------
// Stage 4 AST Hash Cache & Stage 5 Resolved Export Snapshot Codecs
// ---------------------------------------------------------------------------

/// Derive a domain-separated `.flpkg` key for [`ArtifactKind::ResolvedBase`].
pub fn derive_resolved_base_key(base: PackageSnapshotKey) -> PackageSnapshotKey {
    let mut hasher = Sha256::new();
    hasher.update_str(std::str::from_utf8(RESOLVED_BASE_KEY_DOMAIN_V1).expect("ASCII domain tag"));
    hasher.update(&base.0);
    PackageSnapshotKey(hasher.finalize())
}

/// Derive a domain-separated `.flpkg` key for [`ArtifactKind::HirBase`].
pub fn derive_hir_base_key(base: PackageSnapshotKey) -> PackageSnapshotKey {
    let mut hasher = Sha256::new();
    hasher.update_str(std::str::from_utf8(HIR_BASE_KEY_DOMAIN_V1).expect("ASCII domain tag"));
    hasher.update(&base.0);
    PackageSnapshotKey(hasher.finalize())
}

/// Derive a domain-separated `.flpkg` key for [`ArtifactKind::Stage4AstCache`]
/// so it never collides on disk with [`ArtifactKind::ParsedPackage`] or
/// [`ArtifactKind::VerifiedUpstream`] stored under the same base key.
pub fn derive_stage4_ast_key(base: PackageSnapshotKey) -> PackageSnapshotKey {
    let mut hasher = Sha256::new();
    hasher.update_str(std::str::from_utf8(STAGE4_KEY_DOMAIN_V1).expect("ASCII domain tag"));
    hasher.update(&base.0);
    PackageSnapshotKey(hasher.finalize())
}

/// Derive a domain-separated `.flpkg` key for [`ArtifactKind::ResolvedExportSnapshot`].
pub fn derive_resolved_export_key(base: PackageSnapshotKey) -> PackageSnapshotKey {
    let mut hasher = Sha256::new();
    hasher
        .update_str(std::str::from_utf8(RESOLVED_EXPORT_KEY_DOMAIN_V1).expect("ASCII domain tag"));
    hasher.update(&base.0);
    PackageSnapshotKey(hasher.finalize())
}

/// Derive a domain-separated `.flpkg` key for [`ArtifactKind::ElaboratedBase`].
pub fn derive_elaborated_base_key(base: PackageSnapshotKey) -> PackageSnapshotKey {
    let mut hasher = Sha256::new();
    hasher
        .update_str(std::str::from_utf8(ELABORATED_BASE_KEY_DOMAIN_V1).expect("ASCII domain tag"));
    hasher.update(&base.0);
    PackageSnapshotKey(hasher.finalize())
}

/// Persisted Stage 4 semantic hash for one top-level AST item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedStage4ItemHash {
    pub item_index: usize,
    pub header_hash: [u8; 32],
    pub body_hash: [u8; 32],
    pub item_kind: u32,
    pub name: Option<String>,
}

/// Persisted Stage 3 top-level byte span for one top-level item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedTopLevelSpan {
    pub item_index: usize,
    pub start: u32,
    pub end: u32,
    pub balanced: bool,
}

/// Persisted Stage 3/4 per-file summary (top-level spans + Stage 4 header/body hashes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedStage4File {
    pub rel_path: String,
    pub content_hash: [u8; 32],
    pub file_header_hash: [u8; 32],
    pub file_body_hash: [u8; 32],
    pub items: Vec<CachedStage4ItemHash>,
    pub top_level_spans: Vec<CachedTopLevelSpan>,
}

/// Persisted Stage 4 AST hash cache for a package (`ArtifactKind::Stage4AstCache`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stage4AstCacheSnapshot {
    pub files: Vec<CachedStage4File>,
}

impl Stage4AstCacheSnapshot {
    pub fn from_file_hashes<'a>(
        entries: impl IntoIterator<
            Item = (
                String,
                [u8; 32],
                &'a parse::AstFileHashes,
                &'a parse::TopLevelSpanTable,
            ),
        >,
    ) -> Self {
        let files = entries
            .into_iter()
            .map(|(rel_path, content_hash, hashes, table)| CachedStage4File {
                rel_path,
                content_hash,
                file_header_hash: hashes.file_header_hash,
                file_body_hash: hashes.file_body_hash,
                items: hashes
                    .items
                    .iter()
                    .map(|item| CachedStage4ItemHash {
                        item_index: item.item_index,
                        header_hash: item.header_hash,
                        body_hash: item.body_hash,
                        item_kind: item.item_kind as u32,
                        name: item.name.map(|s| s.as_str().to_owned()),
                    })
                    .collect(),
                top_level_spans: table
                    .items
                    .iter()
                    .map(|span| CachedTopLevelSpan {
                        item_index: span.item_index,
                        start: span.start,
                        end: span.end,
                        balanced: span.balanced,
                    })
                    .collect(),
            })
            .collect();
        Self { files }
    }
}

pub fn encode_stage4_ast_cache(snapshot: &Stage4AstCacheSnapshot) -> Result<Vec<u8>, CodecError> {
    let mut writer = BinaryWriter::new();
    writer.write_u32(STAGE4_AST_CACHE_CODEC_VERSION);
    writer.write_u64(snapshot.files.len() as u64);
    for file in &snapshot.files {
        writer.write_str(&file.rel_path);
        writer.write_array32(&file.content_hash);
        writer.write_array32(&file.file_header_hash);
        writer.write_array32(&file.file_body_hash);

        writer.write_u64(file.items.len() as u64);
        for item in &file.items {
            writer.write_u64(item.item_index as u64);
            writer.write_array32(&item.header_hash);
            writer.write_array32(&item.body_hash);
            writer.write_u32(item.item_kind);
            match &item.name {
                Some(name) => {
                    writer.write_bool(true);
                    writer.write_str(name);
                }
                None => writer.write_bool(false),
            }
        }

        writer.write_u64(file.top_level_spans.len() as u64);
        for span in &file.top_level_spans {
            writer.write_u64(span.item_index as u64);
            writer.write_u32(span.start);
            writer.write_u32(span.end);
            writer.write_bool(span.balanced);
        }

        if writer.as_slice().len() > MAX_CODEC_BYTES {
            return Err(CodecError::LengthLimitExceeded);
        }
    }
    Ok(writer.into_vec())
}

pub fn decode_stage4_ast_cache(data: &[u8]) -> Result<Stage4AstCacheSnapshot, CodecError> {
    if data.len() > MAX_CODEC_BYTES {
        return Err(CodecError::LengthLimitExceeded);
    }
    let mut reader = BinaryReader::new(data);
    let version = reader.read_u32()?;
    if version != STAGE4_AST_CACHE_CODEC_VERSION {
        return Err(CodecError::InvalidStructure(
            "unsupported stage4 ast cache codec version",
        ));
    }
    // Minimum per file: 8 (path len) + 32*3 (hashes) + 8 (items len) + 8 (spans len) = 120 bytes.
    let file_count = bounded_count(&mut reader, 120)?;
    let mut files = Vec::with_capacity(file_count);
    for _ in 0..file_count {
        let rel_path = reader.read_str()?.to_owned();
        let content_hash = reader.read_array32()?;
        let file_header_hash = reader.read_array32()?;
        let file_body_hash = reader.read_array32()?;

        // Minimum per item: 8 + 32 + 32 + 4 + 1 = 77 bytes.
        let item_count = bounded_count(&mut reader, 77)?;
        let mut items = Vec::with_capacity(item_count);
        for _ in 0..item_count {
            let item_index =
                usize::try_from(reader.read_u64()?).map_err(|_| CodecError::LengthLimitExceeded)?;
            let header_hash = reader.read_array32()?;
            let body_hash = reader.read_array32()?;
            let item_kind = reader.read_u32()?;
            if NodeKind::from_u32(item_kind).is_none() {
                return Err(CodecError::InvalidStructure(
                    "unknown NodeKind in stage4 ast cache",
                ));
            }
            let name = if reader.read_bool()? {
                Some(reader.read_str()?.to_owned())
            } else {
                None
            };
            items.push(CachedStage4ItemHash {
                item_index,
                header_hash,
                body_hash,
                item_kind,
                name,
            });
        }

        // Minimum per span: 8 + 4 + 4 + 1 = 17 bytes.
        let span_count = bounded_count(&mut reader, 17)?;
        let mut top_level_spans = Vec::with_capacity(span_count);
        for _ in 0..span_count {
            let item_index =
                usize::try_from(reader.read_u64()?).map_err(|_| CodecError::LengthLimitExceeded)?;
            let start = reader.read_u32()?;
            let end = reader.read_u32()?;
            if start > end {
                return Err(CodecError::InvalidStructure(
                    "inverted top-level span bounds in stage4 ast cache",
                ));
            }
            let balanced = reader.read_bool()?;
            top_level_spans.push(CachedTopLevelSpan {
                item_index,
                start,
                end,
                balanced,
            });
        }

        files.push(CachedStage4File {
            rel_path,
            content_hash,
            file_header_hash,
            file_body_hash,
            items,
            top_level_spans,
        });
    }
    if reader.remaining() != 0 {
        return Err(CodecError::InvalidStructure(
            "trailing bytes in stage4 ast cache snapshot",
        ));
    }
    Ok(Stage4AstCacheSnapshot { files })
}

/// Persisted Stage 5 resolved export slot & HIR semantic hash snapshot
/// (`ArtifactKind::ResolvedExportSnapshot`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedExportSnapshot {
    /// `(scope_raw, name) -> (slot_fingerprint, is_trait)`
    pub export_slots: BTreeMap<(u32, String), ([u8; 32], bool)>,
    /// `scope_raw -> (exported_traits_fingerprint, sorted trait names)`
    pub exported_traits: BTreeMap<u32, ([u8; 32], BTreeSet<String>)>,
    /// `consumer_scope_raw -> {(source_module_raw, name)}`
    pub negative_export_deps: BTreeMap<u32, BTreeSet<(u32, String)>>,
    /// Stage 5 HIR semantic hashes keyed by `(decl.package, decl.local)`
    pub hir_item_hashes: BTreeMap<(u64, u32), ([u8; 32], [u8; 32], bool)>,
    /// Fine-grained `build.*` configuration keys actually read during compilation.
    pub tracked_build_keys: BTreeSet<String>,
}

impl ResolvedExportSnapshot {
    pub fn from_compile_artifacts(
        export_table: &resolve::ExportSlotTable,
        negative_deps: &BTreeMap<resolve::ScopeId, BTreeSet<resolve::NegativeExportDep>>,
        item_hashes: &BTreeMap<nir::DeclarationId, hir::HirItemHash>,
        tracked_build_keys: &BTreeSet<String>,
    ) -> Self {
        let export_slots = export_table
            .slots
            .iter()
            .map(|(k, v)| {
                (
                    (k.module.raw(), k.name.as_str().to_owned()),
                    (v.fingerprint, v.is_trait),
                )
            })
            .collect();
        let exported_traits = export_table
            .exported_traits
            .iter()
            .map(|(&scope, traits)| {
                (
                    scope.raw(),
                    (
                        export_table.exported_traits_fingerprint(scope),
                        traits.clone(),
                    ),
                )
            })
            .collect();
        let negative_export_deps = negative_deps
            .iter()
            .map(|(&consumer, deps)| {
                (
                    consumer.raw(),
                    deps.iter()
                        .map(|d| (d.source_module.raw(), d.name.as_str().to_owned()))
                        .collect(),
                )
            })
            .collect();
        let hir_item_hashes = item_hashes
            .iter()
            .map(|(decl, h)| {
                (
                    (decl.package, decl.local),
                    (
                        h.header_hash,
                        h.body_hash,
                        h.transparency == hir::BodyTransparency::Transparent,
                    ),
                )
            })
            .collect();
        Self {
            export_slots,
            exported_traits,
            negative_export_deps,
            hir_item_hashes,
            tracked_build_keys: tracked_build_keys.clone(),
        }
    }

    pub fn to_hir_item_hashes(&self) -> BTreeMap<nir::DeclarationId, hir::HirItemHash> {
        self.hir_item_hashes
            .iter()
            .map(
                |(&(package, local), &(header_hash, body_hash, is_transparent))| {
                    (
                        nir::DeclarationId { package, local },
                        hir::HirItemHash {
                            header_hash,
                            body_hash,
                            transparency: if is_transparent {
                                hir::BodyTransparency::Transparent
                            } else {
                                hir::BodyTransparency::Opaque
                            },
                        },
                    )
                },
            )
            .collect()
    }
}

pub fn encode_resolved_export_snapshot(
    snapshot: &ResolvedExportSnapshot,
) -> Result<Vec<u8>, CodecError> {
    let mut writer = BinaryWriter::new();
    writer.write_u32(RESOLVED_EXPORT_SNAPSHOT_CODEC_VERSION);

    writer.write_u64(snapshot.export_slots.len() as u64);
    for ((scope_raw, name), (fp, is_trait)) in &snapshot.export_slots {
        writer.write_u32(*scope_raw);
        writer.write_str(name);
        writer.write_array32(fp);
        writer.write_bool(*is_trait);
    }

    writer.write_u64(snapshot.exported_traits.len() as u64);
    for (&scope_raw, (fp, names)) in &snapshot.exported_traits {
        writer.write_u32(scope_raw);
        writer.write_array32(fp);
        writer.write_u64(names.len() as u64);
        for name in names {
            writer.write_str(name);
        }
    }

    writer.write_u64(snapshot.negative_export_deps.len() as u64);
    for (&consumer_raw, deps) in &snapshot.negative_export_deps {
        writer.write_u32(consumer_raw);
        writer.write_u64(deps.len() as u64);
        for (src_raw, name) in deps {
            writer.write_u32(*src_raw);
            writer.write_str(name);
        }
    }

    writer.write_u64(snapshot.hir_item_hashes.len() as u64);
    for (&(pkg, local), &(header_hash, body_hash, is_transparent)) in &snapshot.hir_item_hashes {
        writer.write_u64(pkg);
        writer.write_u32(local);
        writer.write_array32(&header_hash);
        writer.write_array32(&body_hash);
        writer.write_bool(is_transparent);
    }

    writer.write_u64(snapshot.tracked_build_keys.len() as u64);
    for key in &snapshot.tracked_build_keys {
        writer.write_str(key);
    }

    if writer.as_slice().len() > MAX_CODEC_BYTES {
        return Err(CodecError::LengthLimitExceeded);
    }
    Ok(writer.into_vec())
}

pub fn decode_resolved_export_snapshot(data: &[u8]) -> Result<ResolvedExportSnapshot, CodecError> {
    if data.len() > MAX_CODEC_BYTES {
        return Err(CodecError::LengthLimitExceeded);
    }
    let mut reader = BinaryReader::new(data);
    let version = reader.read_u32()?;
    if version != RESOLVED_EXPORT_SNAPSHOT_CODEC_VERSION {
        return Err(CodecError::InvalidStructure(
            "unsupported resolved export snapshot codec version",
        ));
    }

    // Export slots: min 4 (scope) + 8 (str len) + 32 (fp) + 1 (bool) = 45 bytes.
    let slot_count = bounded_count(&mut reader, 45)?;
    let mut export_slots = BTreeMap::new();
    for _ in 0..slot_count {
        let scope_raw = reader.read_u32()?;
        let name = reader.read_str()?.to_owned();
        let fp = reader.read_array32()?;
        let is_trait = reader.read_bool()?;
        export_slots.insert((scope_raw, name), (fp, is_trait));
    }

    // Exported traits: min 4 + 32 + 8 = 44 bytes.
    let trait_scope_count = bounded_count(&mut reader, 44)?;
    let mut exported_traits = BTreeMap::new();
    for _ in 0..trait_scope_count {
        let scope_raw = reader.read_u32()?;
        let fp = reader.read_array32()?;
        let name_count = bounded_count(&mut reader, 8)?;
        let mut names = BTreeSet::new();
        for _ in 0..name_count {
            names.insert(reader.read_str()?.to_owned());
        }
        exported_traits.insert(scope_raw, (fp, names));
    }

    // Negative export deps: min 4 + 8 = 12 bytes.
    let neg_count = bounded_count(&mut reader, 12)?;
    let mut negative_export_deps = BTreeMap::new();
    for _ in 0..neg_count {
        let consumer_raw = reader.read_u32()?;
        let dep_count = bounded_count(&mut reader, 12)?;
        let mut deps = BTreeSet::new();
        for _ in 0..dep_count {
            let src_raw = reader.read_u32()?;
            let name = reader.read_str()?.to_owned();
            deps.insert((src_raw, name));
        }
        negative_export_deps.insert(consumer_raw, deps);
    }

    // HIR item hashes: min 8 + 4 + 32 + 32 + 1 = 77 bytes.
    let hir_count = bounded_count(&mut reader, 77)?;
    let mut hir_item_hashes = BTreeMap::new();
    for _ in 0..hir_count {
        let pkg = reader.read_u64()?;
        let local = reader.read_u32()?;
        let header_hash = reader.read_array32()?;
        let body_hash = reader.read_array32()?;
        let is_transparent = reader.read_bool()?;
        hir_item_hashes.insert((pkg, local), (header_hash, body_hash, is_transparent));
    }

    // Tracked build keys: min 8 bytes per string.
    let key_count = bounded_count(&mut reader, 8)?;
    let mut tracked_build_keys = BTreeSet::new();
    for _ in 0..key_count {
        tracked_build_keys.insert(reader.read_str()?.to_owned());
    }

    if reader.remaining() != 0 {
        return Err(CodecError::InvalidStructure(
            "trailing bytes in resolved export snapshot",
        ));
    }
    Ok(ResolvedExportSnapshot {
        export_slots,
        exported_traits,
        negative_export_deps,
        hir_item_hashes,
        tracked_build_keys,
    })
}

pub fn global_stage4_cache() -> &'static MemoryPackageCache<Stage4AstCacheSnapshot> {
    static CACHE: OnceLock<MemoryPackageCache<Stage4AstCacheSnapshot>> = OnceLock::new();
    CACHE.get_or_init(|| MemoryPackageCache::new(128))
}

pub fn global_resolved_export_cache() -> &'static MemoryPackageCache<ResolvedExportSnapshot> {
    static CACHE: OnceLock<MemoryPackageCache<ResolvedExportSnapshot>> = OnceLock::new();
    CACHE.get_or_init(|| MemoryPackageCache::new(64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiler_fingerprint_is_deterministic_and_non_zero() {
        let first = compiler_fingerprint();
        let second = compiler_fingerprint();
        assert_eq!(first, second);
        assert_ne!(first, [0u8; 32]);

        #[cfg(target_os = "linux")]
        {
            let exe = std::env::current_exe().unwrap();
            let build_id = read_elf_gnu_build_id(&exe)
                .expect("Linux test binary should expose NT_GNU_BUILD_ID");
            assert!(!build_id.is_empty());
        }
    }

    #[test]
    fn sha256_hardware_matches_scalar_across_lengths() {
        for len in [0usize, 1, 31, 55, 56, 63, 64, 65, 128, 1025] {
            let data: Vec<u8> = (0..len)
                .map(|i| (i.wrapping_mul(29) ^ 0xa5) as u8)
                .collect();
            let got = Sha256::hash(&data);
            let mut state = [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ];
            let mut padded = data.clone();
            let bits = (data.len() as u64) * 8;
            padded.push(0x80);
            while padded.len() % 64 != 56 {
                padded.push(0);
            }
            padded.extend_from_slice(&bits.to_be_bytes());
            for chunk in padded.chunks_exact(64) {
                compress_block_scalar(&mut state, chunk.try_into().unwrap());
            }
            let mut expected = [0u8; 32];
            for (i, w) in state.iter().enumerate() {
                expected[i * 4..(i + 1) * 4].copy_from_slice(&w.to_be_bytes());
            }
            assert_eq!(got, expected, "sha256 mismatch at len {len}");
        }
    }

    #[test]
    fn fast_payload_checksum_detects_single_bit_flips() {
        let base: Vec<u8> = (0usize..137)
            .map(|i| (i.wrapping_mul(17) ^ 0x3c) as u8)
            .collect();
        let baseline = fast_payload_checksum(&base);
        for pos in [0usize, 7, 15, 31, 32, 64, 127, 128, 136] {
            let mut flipped = base.clone();
            flipped[pos] ^= 0x01;
            assert_ne!(
                fast_payload_checksum(&flipped),
                baseline,
                "checksum failed to detect bit flip at {pos}"
            );
        }
        let mut extended = base.clone();
        extended.push(0);
        assert_ne!(fast_payload_checksum(&extended), baseline);
    }

    #[test]
    fn scoped_worker_pool_recovers_cleanly_after_panic_unwind() {
        let counter = AtomicUsize::new(0);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let work = || {
                let n = counter.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    panic!("intentional unwind test");
                }
            };
            run_in_scoped_pool(2, &work);
        }));
        assert!(outcome.is_err(), "expected panic to propagate");

        // Subsequent pool use must succeed without deadlock or lingering active job.
        let sum = AtomicUsize::new(0);
        let follow_up = || {
            sum.fetch_add(1, Ordering::SeqCst);
        };
        run_in_scoped_pool(2, &follow_up);
        assert_eq!(sum.load(Ordering::SeqCst), 2);
    }
}
