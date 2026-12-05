# `lang.flurry.media` (Tier 2 Official Thin Protocol Package)

## Package Boundary

`media` defines the official Tier 2 thin protocol contracts for format-parameterized image and audio encoding/decoding, streaming decode, and media descriptors. It depends on Tier 1 (`builtin`, `meta`, `std`) and Tier 2 `lang.flurry.color`.

- **Image Protocols**: `ImageEncode<fmt: Symbol>`, `ImageDecode<fmt: Symbol>`, `StreamingImageDecode<fmt: Symbol>`, `DecodeStep`.
- **Audio & Container Protocols**: `AudioCodec<fmt: Symbol>`, `MediaContainerProbe`.
- **Descriptors**: `ImageDescriptor` (integrating `color.PixelLayout` and optional `?color.ColorSpaceDescriptor`), `AudioDescriptor`, `AudioSampleFormat`, `ChannelLayout`, `FrameTimestamp`, `MediaKind`.
- **Domain Error**: `MediaErr` (bridging `color.ColorErr` and `std.io.IoErr`).
- **Slice & Allocator Conventions**: uses `builtin.Slice` (`*Slice<u8>` for caller-owned mutable output buffers; Flurry has no `MutSlice`), zero-allocation `ByteWriter` sinks for encoding, and Flurry's runtime-dependent allocator clause (`where .A: Type = DefaultAllocator, requires A :- Allocator, quote .allocator: lift *A = DefaultAllocator.GLOBAL.ref`) for `decode_vec` / `decode_frames_vec`.

## Explicitly Excluded (Tier 1 / Tier 3 Boundary)

- **Tier 1 (`builtin.fmt.ByteWriter`, `std.io`, `std.simd`)**: byte sinks, OS I/O, and portable SIMD remain in Tier 1 without media format awareness.
- **Tier 2 (`color`)**: color spaces, primaries, transfer functions, and `PixelLayout` live in `lang.flurry.color`.
- **Tier 3 (community/vendor codecs)**: PNG, JPEG, WebP, QOI, AVIF, WAV, FLAC, Opus, Vorbis, MP3, MP4/MKV demuxers, resamplers, and hardware video decode/encode pipelines live strictly in Tier 3 packages (e.g., `png_flurry`, `qoi_flurry`, `opus_flurry`).

## Exported APIs

| Module | Public Exports |
|---|---|
| `errors` | `MediaErr` |
| `descriptors` | `ImageDescriptor`, `AudioSampleFormat`, `ChannelLayout`, `AudioDescriptor`, `FrameTimestamp`, `MediaKind` |
| `image` | `DecodeStep`, `ImageEncode`, `ImageDecode`, `StreamingImageDecode` |
| `audio` | `AudioCodec`, `MediaContainerProbe` |

All public symbols are re-exported at the package root (`media.*`).

## Tier 3 Usage Sketch

```flurry
-- In a Tier 3 package `qoi_flurry`:
use builtin.fmt.ByteWriter;
use builtin.{Slice, Tuple, Type, u8, void}
use color.PixelLayout;
use media.{ImageDecode, ImageDescriptor, ImageEncode, MediaErr};
use std.collections.Vec;
use std.mem.{AllocErr, Allocator, DefaultAllocator};

pub struct QoiCodec {}

impl ImageEncode<.qoi> for QoiCodec {
    fn encode_image(
        *self,
        desc: ImageDescriptor,
        pixels: Slice<u8>,
        out: *W,
    ) -> ![MediaErr, W.as(ByteWriter).Err] void
    where
        W :- ByteWriter,
    {
        -- Write 14-byte QOI header + run/index/diff/luma chunks straight into `out`
        out.write_str("qoif")
    }
}

impl ImageDecode<.qoi> for QoiCodec {
    fn probe_header(*self, input: Slice<u8>) -> !MediaErr ImageDescriptor {
        if input.len() < 14usize {
            return error MediaErr.InvalidHeader;
        }
        ImageDescriptor {
            width: 0u32,
            height: 0u32,
            layout: PixelLayout.rgba8_unorm,
            stride_bytes: 0usize,
        }
    }

    fn decode_into(*self, input: Slice<u8>, dst: *Slice<u8>) -> !MediaErr ImageDescriptor {
        let desc = self.probe_header(input)!;
        desc
    }

    fn decode_vec(
        *self,
        input: Slice<u8>,
    ) -> ![MediaErr, AllocErr] Tuple<ImageDescriptor, Vec<u8, .A = A, .allocator = allocator>>
    where
        .A: Type = DefaultAllocator,
        requires A :- Allocator,
        quote .allocator: lift *A = DefaultAllocator.GLOBAL.ref,
    {
        let desc = self.probe_header(input)!;
        let pixels = Vec<u8, .A = A, .allocator = allocator>.new();
        (desc, pixels)
    }
}
```
