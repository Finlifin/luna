# `lang.flurry.compression`

Official **Tier 2 thin protocol package** defining codec-parameterized streaming and allocating compression/decompression traits (`Compress<codec: Symbol>`, `Decompress<codec: Symbol>`, `BoundedCompress<codec: Symbol>`), compile-time duals, unified errors, pure value descriptors, and domain attributes.

## Package Boundary

- **Tier**: Tier 2 (`tier2_protocol`), external to Flurry's six Tier 1 builtin packages.
- **Slice Alignment**: Uses `builtin.Slice<u8>` uniformly for both input and destination chunk buffers (Flurry does not define a separate `MutSlice` type).
- **Implicit prelude**: None (`implicit_prelude: false`).
- **Explicitly Excluded (Tier 3 Responsibilities)**:
  - Concrete compression algorithms and framing engines (gzip, zlib, raw DEFLATE, zstd, LZ4, Brotli, Snappy, LZMA/xz).
  - Huffman/ANS/FSE entropy coders, sliding-window match finders, or dictionary trainers.
  - Hardcoded heap allocation or implicit `SystemAllocator`.

## Exported API

- **Errors**: `CompressErr`
- **Descriptors**: `FlushMode`, `CompressStatus`, `CompressionLevel`
- **Runtime Traits**:
  - `Compress<codec: Symbol>` (`compress_chunk`, allocator-parameterized `compress_to_vec`, `reset`)
  - `Decompress<codec: Symbol>` (`decompress_chunk`, allocator-parameterized `decompress_to_vec`, `reset`)
  - `BoundedCompress<codec: Symbol>` (`max_compressed_len`)
- **Comptime Duals** (same method names, `self` value-reference semantics, zero comptime pointers):
  - `ComptimeCompress<codec: Symbol>`
  - `ComptimeDecompress<codec: Symbol>`
- **Domain Attributes (`compression.attrs`)** (plain `compression_*` keys, zero `__flurry_*` keys):
  - `codec(name)`, `level(value)`, `dictionary(dict_name)`

## Tier 3 Usage Sketch

```flurry
use builtin.{Slice, u8}
use compression.{Compress, CompressErr, Decompress}
use std.collections.Vec;
use std.mem.{AllocErr, Allocator, DefaultAllocator, FixedBufferAllocator}

-- Provided by a Tier 3 crate such as `zstd_flurry`:
-- impl Compress<.zstd> for ZstdEncoder { ... }

fn compress_frame(
    encoder: *E,
    payload: Slice<u8>,
    arena: *FixedBufferAllocator,
) -> ![CompressErr, AllocErr] Vec<u8, .A = FixedBufferAllocator, .allocator = arena>
where
    E :- Compress<.zstd>,
{
    encoder.as(Compress<.zstd>).compress_to_vec<.A = FixedBufferAllocator, .allocator = arena>(payload)
}
```
