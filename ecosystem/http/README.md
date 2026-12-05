# `http` (`lang.flurry.http`)

Official Tier 2 thin protocol package for version-independent HTTP types, streaming bodies, services, and middleware in Flurry.

## Package Boundary

`http` builds directly on Tier 2 `wire` (`wire.OwnedUri`) and `async_runtime` (`async_runtime.{PollState, WakerHandle}`), plus Tier 1 `builtin` and `std` (`std.collections.Vec`, `std.string.String`, `std.mem.{Allocator, DefaultAllocator}`).

- **Organization namespace**: `lang.flurry`
- **Tier**: `.tier2_protocol`
- **Tier 1 dependencies**: `builtin`, `std`
- **Tier 2 dependencies**: `wire`, `async_runtime`
- **No implicit prelude**: imported explicitly via `use http.{...}`

### Explicitly Excluded (Tier 3 Only)

Per Tier 2 thin-protocol rules (`WL-10` §1.3 & §3.6), this package contains **zero** wire parsers, servers, or clients:

- No HTTP/1.0 or HTTP/1.1 lexers, parsers, or chunked transfer-encoding state machines
- No HTTP/2 framing, stream multiplexing, or HPACK encoders/decoders
- No HTTP/3 QUIC transport or QPACK encoders/decoders
- No TLS/SSL handshake or certificate verification
- No connection pools, HTTP clients, servers, or URL routers
- No hardcoded `SystemAllocator` (`HeaderEntry`, `Headers`, `HttpRequest`, `HttpResponse`, and `HttpService.call` all propagate Flurry's runtime-dependent allocator clause)

## Exported API

- **Errors** (`src/errors.fl`): `HttpErr` (`InvalidMethod`, `InvalidStatus`, `InvalidHeaderName`, `InvalidHeaderValue`, `BodyTooLarge`, `ConnectionClosed`, `Timeout`, `CodecFailed`, `AllocFailed`)
- **Core Value Types** (`src/types.fl`): `Method`, `Version`, `StatusCode`
- **Headers** (`src/headers.fl`): `HeaderEntry<.A, .allocator>`, `Headers<.A, .allocator>`
- **Messages & Body** (`src/message.fl`): `HttpBody`, `HttpRequest<B, .A, .allocator>`, `HttpResponse<B, .A, .allocator>`
- **Service & Middleware** (`src/service.fl`): `HttpService`, `Middleware`

## Tier 3 Usage Sketch

```flurry
use async_runtime.{PollState, WakerHandle}
use builtin.{Slice, Type, bool, u64, u8}
use http.{Headers, HttpBody, HttpErr, HttpRequest, HttpResponse, HttpService, StatusCode, Version}
use std.mem.{Allocator, DefaultAllocator}

pub struct EmptyBody {}

impl HttpBody for EmptyBody {
    assoc Data: Type = Slice<u8>;

    fn is_end_stream(*self) -> bool {
        true
    }

    fn size_hint(*self) -> ?u64 {
        0u64
    }

    fn next_chunk(*self, _waker: *dyn WakerHandle) -> !HttpErr PollState<?Slice<u8>> {
        PollState<?Slice<u8>>.ready(null)
    }
}

pub struct HealthService {}

impl HttpService for HealthService {
    assoc ReqBody: Type = EmptyBody;
    assoc ResBody: Type = EmptyBody;
    assoc Err: Type = HttpErr;

    fn call(
        *self,
        _req: HttpRequest<EmptyBody, .A = A, .allocator = allocator>,
    ) -> !HttpErr HttpResponse<EmptyBody, .A = A, .allocator = allocator>
    where
        .A: Type = DefaultAllocator,
        requires A :- Allocator,
        quote .allocator: lift *A = DefaultAllocator.GLOBAL.ref,
    {
        HttpResponse<EmptyBody, .A = A, .allocator = allocator>.new(
            StatusCode.OK,
            Version.http_1_1,
            Headers<.A = A, .allocator = allocator>.new(),
            EmptyBody {},
        )
    }
}
```
