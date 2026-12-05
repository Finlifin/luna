# `lang.flurry.encoding`

Official **Tier 2 thin protocol package** defining non-UTF-8 character set transcoding (`TextCodec<charset: Symbol>`) and wire-format binary/text encoding (`WireEncode<scheme: Symbol>`) protocols, along with their compile-time duals, unified errors, pure value descriptors, and domain attributes.

## Package Boundary

- **Tier**: Tier 2 (`tier2_protocol`), external to Flurry's six Tier 1 builtin packages.
- **Tier 1 Alignment**: `builtin.text` (`str`) and `std.string` (`String`) stay strictly UTF-8 (RFC 3629). All other text charsets and wire encodings live outside Tier 1 through this thin protocol layer.
- **Implicit prelude**: None (`implicit_prelude: false`).
- **Explicitly Excluded (Tier 3 Responsibilities)**:
  - Concrete character encoding lookup tables and state machines (UTF-16LE/BE, UTF-32, Shift-JIS, EUC-JP, GB18030, ISO-8859-1/Latin-1, Windows-1252, WHATWG Encoding Standard tables).
  - Concrete wire encoders/decoders (Base64, Base64URL, Base32, Base58, Hex, Percent/URL encoding, Quoted-Printable).
  - Hardcoded heap allocation or implicit `SystemAllocator`.

## Exported API

- **Errors**: `CodecErr`
- **Descriptors**: `PaddingMode`, `UnmappablePolicy`, `CharsetInfo`
- **Runtime Traits**:
  - `TextCodec<charset: Symbol>` (`decode_to_utf8`, `encode_from_utf8`, `decoded_len_upper_bound`, plus thin allocator-parameterized defaults `decode_to_string` and `encode_to_vec`)
  - `WireEncode<scheme: Symbol>` (`encode_wire`, `decode_wire`, plus thin allocator-parameterized defaults `encode_wire_to_string` and `decode_wire_to_vec`)
- **Comptime Duals** (same method names, `self` value-reference semantics, zero comptime pointers):
  - `ComptimeTextCodec<charset: Symbol>`
  - `ComptimeWireEncode<scheme: Symbol>`
- **Domain Attributes (`encoding.attrs`)** (plain `encoding_*` keys, zero `__flurry_*` keys):
  - `charset(name)`, `wire_scheme(name)`, `padding(mode)`, `unmappable(policy)`

## Tier 3 Usage Sketch

```flurry
use builtin.{Slice, u8}
use builtin.fmt.ByteWriter;
use encoding.{CodecErr, WireEncode}
use std.mem.{AllocErr, Allocator, DefaultAllocator, FixedBufferAllocator}
use std.string.{String, Utf8Err}

-- Provided by a Tier 3 crate such as `base64_lib`:
-- impl WireEncode<.base64_url> for Base64UrlCodec { ... }

fn encode_token(
    codec: *C,
    payload: Slice<u8>,
    arena: *FixedBufferAllocator,
) -> ![CodecErr, AllocErr, Utf8Err] String<.A = FixedBufferAllocator, .allocator = arena>
where
    C :- WireEncode<.base64_url>,
{
    codec.as(WireEncode<.base64_url>).encode_wire_to_string<.A = FixedBufferAllocator, .allocator = arena>(payload)
}
```
