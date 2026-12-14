//! Shared deterministic FIPS 180-4 SHA-256 implementation with optional x86_64
//! SHA-NI hardware acceleration. Zero external or internal crate dependencies.

use std::ffi::OsStr;

const INITIAL_STATE: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Incremental FIPS 180-4 SHA-256 hasher with runtime x86_64 SHA-NI dispatch.
#[derive(Clone, Debug)]
pub struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffer_len: usize,
    total_len_bytes: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub fn new() -> Self {
        Self {
            state: INITIAL_STATE,
            buffer: [0u8; 64],
            buffer_len: 0,
            total_len_bytes: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len_bytes = self.total_len_bytes.wrapping_add(data.len() as u64);

        if self.buffer_len > 0 {
            let take = (64 - self.buffer_len).min(data.len());
            self.buffer[self.buffer_len..self.buffer_len + take].copy_from_slice(&data[..take]);
            self.buffer_len += take;
            data = &data[take..];
            if self.buffer_len == 64 {
                let block = self.buffer;
                compress_block(&mut self.state, &block);
                self.buffer_len = 0;
            }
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

    #[inline]
    pub fn update_u8(&mut self, value: u8) {
        self.update(&[value]);
    }

    #[inline]
    pub fn update_u32(&mut self, value: u32) {
        self.update(&value.to_le_bytes());
    }

    #[inline]
    pub fn update_u64(&mut self, value: u64) {
        self.update(&value.to_le_bytes());
    }

    #[inline]
    pub fn update_bool(&mut self, value: bool) {
        self.update(&[u8::from(value)]);
    }

    #[inline]
    pub fn update_len_prefixed(&mut self, bytes: &[u8]) {
        self.update_u64(bytes.len() as u64);
        self.update(bytes);
    }

    #[inline]
    pub fn update_str(&mut self, value: &str) {
        self.update_len_prefixed(value.as_bytes());
    }

    #[inline]
    pub fn update_os_str(&mut self, value: &OsStr) {
        self.update_len_prefixed(value.as_encoded_bytes());
    }

    pub fn finalize(mut self) -> [u8; 32] {
        let total_bits = self.total_len_bytes.wrapping_mul(8);
        self.buffer[self.buffer_len] = 0x80;
        self.buffer_len += 1;

        if self.buffer_len > 56 {
            self.buffer[self.buffer_len..64].fill(0);
            let block = self.buffer;
            compress_block(&mut self.state, &block);
            self.buffer_len = 0;
        }

        self.buffer[self.buffer_len..56].fill(0);
        self.buffer[56..64].copy_from_slice(&total_bits.to_be_bytes());
        let block = self.buffer;
        compress_block(&mut self.state, &block);

        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    #[inline]
    pub fn finish(self) -> [u8; 32] {
        self.finalize()
    }

    #[inline]
    pub fn digest(data: &[u8]) -> [u8; 32] {
        let mut h = Self::new();
        h.update(data);
        h.finalize()
    }

    #[inline]
    pub fn hash(data: &[u8]) -> [u8; 32] {
        Self::digest(data)
    }
}

/// Reference pure-scalar SHA-256 digest (primarily for hardware-vs-scalar verification).
pub fn digest_scalar(data: &[u8]) -> [u8; 32] {
    let mut state = INITIAL_STATE;
    let mut padded = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bits.to_be_bytes());
    for chunk in padded.chunks_exact(64) {
        compress_scalar(&mut state, chunk.try_into().expect("64-byte chunk"));
    }
    let mut out = [0u8; 32];
    for (i, w) in state.iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&w.to_be_bytes());
    }
    out
}

/// Format a 32-byte SHA-256 digest as lowercase hexadecimal.
pub fn hex_encode(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[inline]
fn compress_block(state: &mut [u32; 8], block: &[u8; 64]) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("sha")
        && std::arch::is_x86_feature_detected!("ssse3")
        && std::arch::is_x86_feature_detected!("sse4.1")
    {
        // SAFETY: CPU feature flags `sha`, `ssse3`, and `sse4.1` were just verified.
        unsafe {
            compress_shani(state, block);
        }
        return;
    }
    compress_scalar(state, block);
}

fn compress_scalar(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0u32; 64];
    for (i, slot) in w[..16].iter_mut().enumerate() {
        let base = i * 4;
        *slot = u32::from_be_bytes([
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
            .wrapping_add(K[i])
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
unsafe fn compress_shani(state: &mut [u32; 8], block: &[u8; 64]) {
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

        rounds4!(msg0, K[0], K[1], K[2], K[3]);
        schedule!(msg0, msg1, msg2, msg3);
        rounds4!(msg1, K[4], K[5], K[6], K[7]);
        schedule!(msg1, msg2, msg3, msg0);
        rounds4!(msg2, K[8], K[9], K[10], K[11]);
        schedule!(msg2, msg3, msg0, msg1);
        rounds4!(msg3, K[12], K[13], K[14], K[15]);
        schedule!(msg3, msg0, msg1, msg2);

        rounds4!(msg0, K[16], K[17], K[18], K[19]);
        schedule!(msg0, msg1, msg2, msg3);
        rounds4!(msg1, K[20], K[21], K[22], K[23]);
        schedule!(msg1, msg2, msg3, msg0);
        rounds4!(msg2, K[24], K[25], K[26], K[27]);
        schedule!(msg2, msg3, msg0, msg1);
        rounds4!(msg3, K[28], K[29], K[30], K[31]);
        schedule!(msg3, msg0, msg1, msg2);

        rounds4!(msg0, K[32], K[33], K[34], K[35]);
        schedule!(msg0, msg1, msg2, msg3);
        rounds4!(msg1, K[36], K[37], K[38], K[39]);
        schedule!(msg1, msg2, msg3, msg0);
        rounds4!(msg2, K[40], K[41], K[42], K[43]);
        schedule!(msg2, msg3, msg0, msg1);
        rounds4!(msg3, K[44], K[45], K[46], K[47]);
        schedule!(msg3, msg0, msg1, msg2);

        rounds4!(msg0, K[48], K[49], K[50], K[51]);
        rounds4!(msg1, K[52], K[53], K[54], K[55]);
        rounds4!(msg2, K[56], K[57], K[58], K[59]);
        rounds4!(msg3, K[60], K[61], K[62], K[63]);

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_nist_sha256_vectors() {
        assert_eq!(
            hex_encode(&Sha256::digest(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex_encode(&Sha256::digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex_encode(&Sha256::digest(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn hardware_and_scalar_agree_across_lengths_and_chunkings() {
        for len in [0usize, 1, 31, 55, 56, 63, 64, 65, 127, 128, 129, 1025] {
            let data: Vec<u8> = (0..len)
                .map(|i| (i.wrapping_mul(31) ^ 0x5a) as u8)
                .collect();
            let got = Sha256::hash(&data);
            let expected = digest_scalar(&data);
            assert_eq!(got, expected, "mismatch at len {len}");

            // Streaming chunked update must agree with one-shot digest.
            let mut streamed = Sha256::new();
            for chunk in data.chunks(13) {
                streamed.update(chunk);
            }
            assert_eq!(
                streamed.finish(),
                expected,
                "streamed mismatch at len {len}"
            );
        }
    }
}
