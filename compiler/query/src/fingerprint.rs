//! Deterministic FIPS 180-4 SHA-256 fingerprinting for incremental query outputs.

use std::fmt;

/// 256-bit deterministic semantic fingerprint for cached query outputs and slots.
pub type Fingerprint = [u8; 32];

/// Format a 256-bit fingerprint as a 64-character lowercase hexadecimal string.
pub fn format_fingerprint_hex(fp: &Fingerprint) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &byte in fp {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Compute a deterministic SHA-256 fingerprint over arbitrary bytes.
pub fn fingerprint_bytes(bytes: &[u8]) -> Fingerprint {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finish()
}

/// Compute a deterministic SHA-256 fingerprint over a UTF-8 string.
pub fn fingerprint_str(text: &str) -> Fingerprint {
    fingerprint_bytes(text.as_bytes())
}

/// Shared deterministic FIPS 180-4 SHA-256 implementation (with SHA-NI support).
pub use flurry_hash::Sha256;

pub(crate) fn write_escaped_str(f: &mut fmt::Formatter<'_>, text: &str) -> fmt::Result {
    f.write_str("\"")?;
    for ch in text.chars() {
        match ch {
            '"' => f.write_str("\\\"")?,
            '\\' => f.write_str("\\\\")?,
            '\n' => f.write_str("\\n")?,
            '\r' => f.write_str("\\r")?,
            '\t' => f.write_str("\\t")?,
            c if c.is_control() => write!(f, "\\u{:04x}", c as u32)?,
            c => write!(f, "{c}")?,
        }
    }
    f.write_str("\"")
}
