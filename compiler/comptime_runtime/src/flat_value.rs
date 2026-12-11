//! Flat versioned binary value codec (`FLV1`) for `meta.runtime.invoke`
//! (Proposal 0002: Cross-Boundary Data Exchange Protocol).
//!
//! Enforces strict single-side ownership and ABI independence:
//! - Never exposes compiler internal `TermId`, `DeclId`, or raw Rust pointers.
//! - Uses a deterministic little-endian, length-prefixed, tagged binary wire
//!   format (`FLV1`) with strict nesting-depth and output-size bounds.

use flurry_hash::Sha256;

/// Magic header for Proposal 0002 flat binary value snapshots (`"FLV1"`).
pub const FLAT_VALUE_MAGIC: [u8; 4] = *b"FLV1";

/// Current wire format version.
pub const FLAT_VALUE_VERSION: u16 = 1;

/// Maximum structural recursion depth allowed during encoding/decoding.
pub const MAX_FLAT_DEPTH: usize = 64;

/// Maximum serialized payload size (64 MiB safety cap).
pub const MAX_FLAT_BYTES: usize = 64 * 1024 * 1024;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FlatTag {
    Void = 0x00,
    Bool = 0x01,
    Char = 0x02,
    I64 = 0x03,
    U64 = 0x04,
    I128 = 0x05,
    U128 = 0x06,
    F64 = 0x07,
    Str = 0x08,
    Symbol = 0x09,
    Bytes = 0x0A,
    List = 0x0B,
    Tuple = 0x0C,
    Record = 0x0D,
    Enum = 0x0E,
    OptionalNone = 0x0F,
    OptionalSome = 0x10,
    ErrorOk = 0x11,
    ErrorErr = 0x12,
}

impl FlatTag {
    fn from_byte(b: u8) -> Result<Self, FlatCodecError> {
        match b {
            0x00 => Ok(Self::Void),
            0x01 => Ok(Self::Bool),
            0x02 => Ok(Self::Char),
            0x03 => Ok(Self::I64),
            0x04 => Ok(Self::U64),
            0x05 => Ok(Self::I128),
            0x06 => Ok(Self::U128),
            0x07 => Ok(Self::F64),
            0x08 => Ok(Self::Str),
            0x09 => Ok(Self::Symbol),
            0x0A => Ok(Self::Bytes),
            0x0B => Ok(Self::List),
            0x0C => Ok(Self::Tuple),
            0x0D => Ok(Self::Record),
            0x0E => Ok(Self::Enum),
            0x0F => Ok(Self::OptionalNone),
            0x10 => Ok(Self::OptionalSome),
            0x11 => Ok(Self::ErrorOk),
            0x12 => Ok(Self::ErrorErr),
            other => Err(FlatCodecError::UnknownTag(other)),
        }
    }
}

/// Self-contained, ABI-independent frozen value snapshot exchanged across
/// `meta.runtime.invoke` boundaries (Tier 1 sandbox / Tier 2 trusted host).
#[derive(Clone, Debug, PartialEq)]
pub enum FlatValue {
    Void,
    Bool(bool),
    Char(char),
    I64(i64),
    U64(u64),
    I128(i128),
    U128(u128),
    /// IEEE-754 f64 stored as raw bits for exact NaN/signed-zero preservation.
    F64Bits(u64),
    Str(String),
    Symbol(String),
    Bytes(Vec<u8>),
    List(Vec<FlatValue>),
    Tuple(Vec<FlatValue>),
    /// Named struct/record fields in canonical source order.
    Record {
        type_name: String,
        fields: Vec<(String, FlatValue)>,
    },
    /// Enum variant with optional tuple payload.
    Enum {
        type_name: String,
        variant: String,
        payload: Vec<FlatValue>,
    },
    Optional(Option<Box<FlatValue>>),
    ErrorResult {
        is_ok: bool,
        value: Box<FlatValue>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlatCodecError {
    InvalidMagic,
    UnsupportedVersion(u16),
    UnexpectedEof,
    TrailingBytes(usize),
    UnknownTag(u8),
    InvalidBool(u8),
    InvalidChar(u32),
    InvalidUtf8,
    DepthLimitExceeded,
    SizeLimitExceeded,
}

impl std::fmt::Display for FlatCodecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidMagic => write!(f, "invalid FLV1 magic header"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported FLV1 version {v}"),
            Self::UnexpectedEof => write!(f, "unexpected end of FLV1 buffer"),
            Self::TrailingBytes(n) => write!(f, "{n} trailing unread byte(s) in FLV1 buffer"),
            Self::UnknownTag(t) => write!(f, "unknown FLV1 value tag 0x{t:02x}"),
            Self::InvalidBool(b) => write!(f, "invalid FLV1 bool byte 0x{b:02x}"),
            Self::InvalidChar(c) => write!(f, "invalid FLV1 Unicode scalar 0x{c:x}"),
            Self::InvalidUtf8 => write!(f, "invalid UTF-8 string in FLV1 buffer"),
            Self::DepthLimitExceeded => write!(f, "FLV1 nesting depth exceeds {MAX_FLAT_DEPTH}"),
            Self::SizeLimitExceeded => write!(f, "FLV1 buffer size exceeds {MAX_FLAT_BYTES} bytes"),
        }
    }
}

impl std::error::Error for FlatCodecError {}

/// Encode a [`FlatValue`] into a versioned `FLV1` byte buffer.
pub fn encode_flat_value(val: &FlatValue) -> Result<Vec<u8>, FlatCodecError> {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(&FLAT_VALUE_MAGIC);
    out.extend_from_slice(&FLAT_VALUE_VERSION.to_le_bytes());
    encode_rec(val, &mut out, 0)?;
    Ok(out)
}

fn push_len(out: &mut Vec<u8>, len: usize) -> Result<(), FlatCodecError> {
    let len_u32 = u32::try_from(len).map_err(|_| FlatCodecError::SizeLimitExceeded)?;
    out.extend_from_slice(&len_u32.to_le_bytes());
    Ok(())
}

fn push_str(out: &mut Vec<u8>, s: &str) -> Result<(), FlatCodecError> {
    push_len(out, s.len())?;
    if out.len().saturating_add(s.len()) > MAX_FLAT_BYTES {
        return Err(FlatCodecError::SizeLimitExceeded);
    }
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

fn encode_rec(val: &FlatValue, out: &mut Vec<u8>, depth: usize) -> Result<(), FlatCodecError> {
    if depth > MAX_FLAT_DEPTH {
        return Err(FlatCodecError::DepthLimitExceeded);
    }
    if out.len() > MAX_FLAT_BYTES {
        return Err(FlatCodecError::SizeLimitExceeded);
    }
    match val {
        FlatValue::Void => out.push(FlatTag::Void as u8),
        FlatValue::Bool(b) => {
            out.push(FlatTag::Bool as u8);
            out.push(u8::from(*b));
        }
        FlatValue::Char(c) => {
            out.push(FlatTag::Char as u8);
            out.extend_from_slice(&(*c as u32).to_le_bytes());
        }
        FlatValue::I64(n) => {
            out.push(FlatTag::I64 as u8);
            out.extend_from_slice(&n.to_le_bytes());
        }
        FlatValue::U64(n) => {
            out.push(FlatTag::U64 as u8);
            out.extend_from_slice(&n.to_le_bytes());
        }
        FlatValue::I128(n) => {
            out.push(FlatTag::I128 as u8);
            out.extend_from_slice(&n.to_le_bytes());
        }
        FlatValue::U128(n) => {
            out.push(FlatTag::U128 as u8);
            out.extend_from_slice(&n.to_le_bytes());
        }
        FlatValue::F64Bits(bits) => {
            out.push(FlatTag::F64 as u8);
            out.extend_from_slice(&bits.to_le_bytes());
        }
        FlatValue::Str(s) => {
            out.push(FlatTag::Str as u8);
            push_str(out, s)?;
        }
        FlatValue::Symbol(s) => {
            out.push(FlatTag::Symbol as u8);
            push_str(out, s)?;
        }
        FlatValue::Bytes(b) => {
            out.push(FlatTag::Bytes as u8);
            push_len(out, b.len())?;
            if out.len().saturating_add(b.len()) > MAX_FLAT_BYTES {
                return Err(FlatCodecError::SizeLimitExceeded);
            }
            out.extend_from_slice(b);
        }
        FlatValue::List(items) => {
            out.push(FlatTag::List as u8);
            push_len(out, items.len())?;
            for item in items {
                encode_rec(item, out, depth + 1)?;
            }
        }
        FlatValue::Tuple(items) => {
            out.push(FlatTag::Tuple as u8);
            push_len(out, items.len())?;
            for item in items {
                encode_rec(item, out, depth + 1)?;
            }
        }
        FlatValue::Record { type_name, fields } => {
            out.push(FlatTag::Record as u8);
            push_str(out, type_name)?;
            push_len(out, fields.len())?;
            for (k, v) in fields {
                push_str(out, k)?;
                encode_rec(v, out, depth + 1)?;
            }
        }
        FlatValue::Enum {
            type_name,
            variant,
            payload,
        } => {
            out.push(FlatTag::Enum as u8);
            push_str(out, type_name)?;
            push_str(out, variant)?;
            push_len(out, payload.len())?;
            for p in payload {
                encode_rec(p, out, depth + 1)?;
            }
        }
        FlatValue::Optional(None) => out.push(FlatTag::OptionalNone as u8),
        FlatValue::Optional(Some(inner)) => {
            out.push(FlatTag::OptionalSome as u8);
            encode_rec(inner, out, depth + 1)?;
        }
        FlatValue::ErrorResult { is_ok, value } => {
            out.push(if *is_ok {
                FlatTag::ErrorOk as u8
            } else {
                FlatTag::ErrorErr as u8
            });
            encode_rec(value, out, depth + 1)?;
        }
    }
    Ok(())
}

/// Decode a versioned `FLV1` byte buffer into a [`FlatValue`], rejecting any
/// malformed header, unknown tag, truncated payload, or trailing garbage.
pub fn decode_flat_value(bytes: &[u8]) -> Result<FlatValue, FlatCodecError> {
    if bytes.len() > MAX_FLAT_BYTES {
        return Err(FlatCodecError::SizeLimitExceeded);
    }
    if bytes.len() < 6 {
        return Err(FlatCodecError::UnexpectedEof);
    }
    if bytes[0..4] != FLAT_VALUE_MAGIC {
        return Err(FlatCodecError::InvalidMagic);
    }
    let version = u16::from_le_bytes([bytes[4], bytes[5]]);
    if version != FLAT_VALUE_VERSION {
        return Err(FlatCodecError::UnsupportedVersion(version));
    }
    let mut cursor = 6usize;
    let val = decode_rec(bytes, &mut cursor, 0)?;
    if cursor != bytes.len() {
        return Err(FlatCodecError::TrailingBytes(bytes.len() - cursor));
    }
    Ok(val)
}

fn read_bytes<'a>(buf: &'a [u8], cursor: &mut usize, n: usize) -> Result<&'a [u8], FlatCodecError> {
    let end = cursor.checked_add(n).ok_or(FlatCodecError::UnexpectedEof)?;
    if end > buf.len() {
        return Err(FlatCodecError::UnexpectedEof);
    }
    let slice = &buf[*cursor..end];
    *cursor = end;
    Ok(slice)
}

fn read_u8(buf: &[u8], cursor: &mut usize) -> Result<u8, FlatCodecError> {
    Ok(read_bytes(buf, cursor, 1)?[0])
}

fn read_u32(buf: &[u8], cursor: &mut usize) -> Result<u32, FlatCodecError> {
    let b = read_bytes(buf, cursor, 4)?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_u64(buf: &[u8], cursor: &mut usize) -> Result<u64, FlatCodecError> {
    let b = read_bytes(buf, cursor, 8)?;
    Ok(u64::from_le_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

fn read_u128(buf: &[u8], cursor: &mut usize) -> Result<u128, FlatCodecError> {
    let b = read_bytes(buf, cursor, 16)?;
    let mut arr = [0u8; 16];
    arr.copy_from_slice(b);
    Ok(u128::from_le_bytes(arr))
}

fn read_str(buf: &[u8], cursor: &mut usize) -> Result<String, FlatCodecError> {
    let len = read_u32(buf, cursor)? as usize;
    let raw = read_bytes(buf, cursor, len)?;
    std::str::from_utf8(raw)
        .map(str::to_owned)
        .map_err(|_| FlatCodecError::InvalidUtf8)
}

fn decode_rec(buf: &[u8], cursor: &mut usize, depth: usize) -> Result<FlatValue, FlatCodecError> {
    if depth > MAX_FLAT_DEPTH {
        return Err(FlatCodecError::DepthLimitExceeded);
    }
    let tag = FlatTag::from_byte(read_u8(buf, cursor)?)?;
    match tag {
        FlatTag::Void => Ok(FlatValue::Void),
        FlatTag::Bool => match read_u8(buf, cursor)? {
            0 => Ok(FlatValue::Bool(false)),
            1 => Ok(FlatValue::Bool(true)),
            other => Err(FlatCodecError::InvalidBool(other)),
        },
        FlatTag::Char => {
            let code = read_u32(buf, cursor)?;
            char::from_u32(code)
                .map(FlatValue::Char)
                .ok_or(FlatCodecError::InvalidChar(code))
        }
        FlatTag::I64 => Ok(FlatValue::I64(read_u64(buf, cursor)? as i64)),
        FlatTag::U64 => Ok(FlatValue::U64(read_u64(buf, cursor)?)),
        FlatTag::I128 => Ok(FlatValue::I128(read_u128(buf, cursor)? as i128)),
        FlatTag::U128 => Ok(FlatValue::U128(read_u128(buf, cursor)?)),
        FlatTag::F64 => Ok(FlatValue::F64Bits(read_u64(buf, cursor)?)),
        FlatTag::Str => Ok(FlatValue::Str(read_str(buf, cursor)?)),
        FlatTag::Symbol => Ok(FlatValue::Symbol(read_str(buf, cursor)?)),
        FlatTag::Bytes => {
            let len = read_u32(buf, cursor)? as usize;
            Ok(FlatValue::Bytes(read_bytes(buf, cursor, len)?.to_vec()))
        }
        FlatTag::List => {
            let len = read_u32(buf, cursor)? as usize;
            if len > buf.len().saturating_sub(*cursor) {
                return Err(FlatCodecError::UnexpectedEof);
            }
            let mut items = Vec::with_capacity(len);
            for _ in 0..len {
                items.push(decode_rec(buf, cursor, depth + 1)?);
            }
            Ok(FlatValue::List(items))
        }
        FlatTag::Tuple => {
            let len = read_u32(buf, cursor)? as usize;
            if len > buf.len().saturating_sub(*cursor) {
                return Err(FlatCodecError::UnexpectedEof);
            }
            let mut items = Vec::with_capacity(len);
            for _ in 0..len {
                items.push(decode_rec(buf, cursor, depth + 1)?);
            }
            Ok(FlatValue::Tuple(items))
        }
        FlatTag::Record => {
            let type_name = read_str(buf, cursor)?;
            let len = read_u32(buf, cursor)? as usize;
            if len > buf.len().saturating_sub(*cursor) {
                return Err(FlatCodecError::UnexpectedEof);
            }
            let mut fields = Vec::with_capacity(len);
            for _ in 0..len {
                let k = read_str(buf, cursor)?;
                let v = decode_rec(buf, cursor, depth + 1)?;
                fields.push((k, v));
            }
            Ok(FlatValue::Record { type_name, fields })
        }
        FlatTag::Enum => {
            let type_name = read_str(buf, cursor)?;
            let variant = read_str(buf, cursor)?;
            let len = read_u32(buf, cursor)? as usize;
            if len > buf.len().saturating_sub(*cursor) {
                return Err(FlatCodecError::UnexpectedEof);
            }
            let mut payload = Vec::with_capacity(len);
            for _ in 0..len {
                payload.push(decode_rec(buf, cursor, depth + 1)?);
            }
            Ok(FlatValue::Enum {
                type_name,
                variant,
                payload,
            })
        }
        FlatTag::OptionalNone => Ok(FlatValue::Optional(None)),
        FlatTag::OptionalSome => Ok(FlatValue::Optional(Some(Box::new(decode_rec(
            buf,
            cursor,
            depth + 1,
        )?)))),
        FlatTag::ErrorOk => Ok(FlatValue::ErrorResult {
            is_ok: true,
            value: Box::new(decode_rec(buf, cursor, depth + 1)?),
        }),
        FlatTag::ErrorErr => Ok(FlatValue::ErrorResult {
            is_ok: false,
            value: Box::new(decode_rec(buf, cursor, depth + 1)?),
        }),
    }
}

/// Compute the deterministic SHA-256 content hash of a serialized `FLV1` buffer.
pub fn flat_bytes_sha256(flv1_bytes: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"FLURRY-FLV1-VALUE:");
    h.update(flv1_bytes);
    h.finalize()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_complex_nested_flat_value() {
        let original = FlatValue::Record {
            type_name: "IrSnapshot".into(),
            fields: vec![
                ("version".into(), FlatValue::U64(2)),
                ("name".into(), FlatValue::Str("kernel_gemm".into())),
                ("tag".into(), FlatValue::Symbol("cuda".into())),
                ("flags".into(), FlatValue::Bool(true)),
                ("signed".into(), FlatValue::I128(-999_999_999_999)),
                ("nan_bits".into(), FlatValue::F64Bits(f64::NAN.to_bits())),
                (
                    "ops".into(),
                    FlatValue::List(vec![
                        FlatValue::Enum {
                            type_name: "Op".into(),
                            variant: "Fma".into(),
                            payload: vec![FlatValue::U64(0), FlatValue::U64(1), FlatValue::U64(2)],
                        },
                        FlatValue::Optional(Some(Box::new(FlatValue::Char('λ')))),
                        FlatValue::Optional(None),
                    ]),
                ),
                (
                    "outcome".into(),
                    FlatValue::ErrorResult {
                        is_ok: false,
                        value: Box::new(FlatValue::Str("budget".into())),
                    },
                ),
            ],
        };
        let bytes = encode_flat_value(&original).expect("encode");
        assert_eq!(&bytes[0..4], &FLAT_VALUE_MAGIC);
        let decoded = decode_flat_value(&bytes).expect("decode");
        assert_eq!(original, decoded);
        assert_eq!(flat_bytes_sha256(&bytes), flat_bytes_sha256(&bytes));
    }

    #[test]
    fn adversarial_rejects_corrupt_truncated_trailing_and_deep_buffers() {
        let valid = encode_flat_value(&FlatValue::Str("hello".into())).unwrap();
        // Bad magic
        let mut bad_magic = valid.clone();
        bad_magic[0] = b'X';
        assert_eq!(
            decode_flat_value(&bad_magic),
            Err(FlatCodecError::InvalidMagic)
        );
        // Unsupported version
        let mut bad_ver = valid.clone();
        bad_ver[4] = 99;
        assert_eq!(
            decode_flat_value(&bad_ver),
            Err(FlatCodecError::UnsupportedVersion(99))
        );
        // Truncated
        assert_eq!(
            decode_flat_value(&valid[..valid.len() - 1]),
            Err(FlatCodecError::UnexpectedEof)
        );
        // Trailing bytes
        let mut trailing = valid.clone();
        trailing.push(0xAA);
        assert_eq!(
            decode_flat_value(&trailing),
            Err(FlatCodecError::TrailingBytes(1))
        );
        // Excessive nesting depth
        let mut deep = FlatValue::Void;
        for _ in 0..=MAX_FLAT_DEPTH + 2 {
            deep = FlatValue::Optional(Some(Box::new(deep)));
        }
        assert_eq!(
            encode_flat_value(&deep),
            Err(FlatCodecError::DepthLimitExceeded)
        );
    }
}
