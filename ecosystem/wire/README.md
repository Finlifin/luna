# `wire` (`lang.flurry.wire`)

Official Tier 2 thin protocol package for generic network framing codecs and URI value descriptors in Flurry.

## Package Boundary

`wire` sits above Tier 1 (`builtin` and `std`) and serves as the shared foundation for application-layer wire protocols such as `http`, WebSocket, gRPC, and custom RPC transports.

- **Organization namespace**: `lang.flurry`
- **Tier**: `.tier2_protocol`
- **Tier 1 dependencies**: `builtin`, `std`
- **Tier 2 dependencies**: none
- **No implicit prelude**: imported explicitly via `use wire.{...}`

### Explicitly Excluded (Tier 3 Only)

Per Tier 2 thin-protocol rules (`WL-10` §1.3 & §3.6), this package contains **zero** parsers or protocol engines:

- No RFC 3986 URI parsers, normalizers, or percent-encoding codecs
- No HTTP/1.1, HTTP/2 (HPACK), HTTP/3 (QPACK), WebSocket, gRPC, or TLS/QUIC framing engines
- No concrete length-delimited or line-delimited frame state machines
- No hardcoded `SystemAllocator` (`OwnedUri` accepts Flurry's runtime-dependent allocator clause)
- No `MutSlice` (buffer slices use `builtin.Slice<u8>`)

## Exported API

- **Errors** (`src/errors.fl`): `WireErr` (`IncompleteFrame`, `FrameTooLarge`, `MalformedFrame`, `InvalidUri`, `ProtocolViolation`, `IoFailed(IoErr)`, `AllocFailed`)
- **URI Descriptors** (`src/uri.fl`):
  - `UriView` — borrowed zero-copy URI component view
  - `OwnedUri<.A, .allocator>` — owned URI backed by `std.string.String<.A = A, .allocator = allocator>` with component byte ranges
- **Framing Trait** (`src/codec.fl`): `Codec<proto: Symbol>` (`decode`, `encode`)

## Tier 3 Usage Sketch

```flurry
use builtin.{Slice, Tuple, Type, u8, usize, void}
use builtin.fmt.ByteWriter;
use wire.{Codec, WireErr}

pub struct LineCodec {}
pub enum LineErr {
    LineTooLong,
}

impl Codec<.lines> for LineCodec {
    assoc Item: Type = Slice<u8>;
    assoc FrameErr: Type = LineErr;

    fn decode(*self, src: Slice<u8>) -> ![LineErr, WireErr] ?Tuple<Slice<u8>, usize> {
        -- Tier 3 scans `src` for '\n', returning `null` if incomplete or `(frame, consumed)`.
        let _ = src;
        null
    }

    fn encode(
        *self,
        item: *Slice<u8>,
        dst: *W,
    ) -> ![LineErr, WireErr, W.as(ByteWriter).Err] void where W :- ByteWriter {
        let _ = item;
        dst.write_byte(10u8)
    }
}
```
