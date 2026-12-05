# `lang.flurry.color` (Tier 2 Official Thin Protocol Package)

## Package Boundary

`color` provides the official Tier 2 thin protocol contracts for color spaces, gamut mapping, and pixel memory layouts (serving graphics/UI frameworks and `lang.flurry.media` without pulling color math or codecs into Tier 1):

- **Parameterized Color Protocols**: `ColorSpace<space: Symbol>`, `ColorConvert<from_space: Symbol, to_space: Symbol>`, `GamutMap<strategy: Symbol>`, and the compile-time dual `ComptimeColorSpace<space: Symbol>` (`pure comptime trait`, `self` value-reference semantics, identical method names).
- **Pixel & Color Descriptors**: `PixelLayout` (`rgba8_unorm`, `bgra8_unorm`, `rgb8_unorm`, `rgba16_unorm`, `rgba16_float`, `rgba32_float`, `r8_unorm`, `rg8_unorm`, `yuv420_planar`, `yuv422_planar`, `yuv444_planar`, `nv12_biplanar`), `AlphaMode`, `TransferFunction`, `ColorPrimaries`, `Chromaticity`, `WhitePoint`, `ColorSpaceDescriptor`, `LinearXyz`, `Rgba8`.
- **Domain Error**: `ColorErr`.

## Explicitly Excluded (Tier 1 / Tier 3 Boundary)

- **Tier 1 (`std.simd`, `builtin.math`)**: portable SIMD vectors and scalar math intrinsics stay in Tier 1 without color-space knowledge.
- **Tier 2 (`media`)**: image and audio codec protocols live in `lang.flurry.media` (which depends on `color`).
- **Tier 3 (community/vendor implementations)**: sRGB/OKLCH/Display-P3/ACEScg transformation matrices, transfer-curve approximations, ICC profile parsers, and 3D LUT/CMS engines live strictly in Tier 3 packages (e.g., `color_math`).

## Exported APIs

| Module | Public Exports |
|---|---|
| `errors` | `ColorErr` |
| `layout` | `PixelLayout`, `AlphaMode`, `TransferFunction`, `ColorPrimaries`, `Chromaticity`, `WhitePoint`, `ColorSpaceDescriptor`, `LinearXyz`, `Rgba8` |
| `space` | `ColorSpace`, `ColorConvert`, `GamutMap`, `ComptimeColorSpace` |

All public symbols are re-exported at the package root (`color.*`).

## Tier 3 Usage Sketch

```flurry
-- In a Tier 3 package `color_math`:
use builtin.{Array, f32, usize}
use color.{ColorErr, ColorSpace, ColorSpaceDescriptor};

pub struct LinearSrgbSpace {}

impl ColorSpace<.linear_srgb> for LinearSrgbSpace {
    assoc CHANNELS: usize = 3usize;

    fn to_linear_xyz(*self, channels: Array<f32, 3usize>) -> Array<f32, 3usize> {
        let r = channels.ref[0usize].*;
        let g = channels.ref[1usize].*;
        let b = channels.ref[2usize].*;
        [
            0.4124564f32 * r + 0.3575761f32 * g + 0.1804375f32 * b,
            0.2126729f32 * r + 0.7151522f32 * g + 0.0721750f32 * b,
            0.0193339f32 * r + 0.1191920f32 * g + 0.9503041f32 * b,
        ]
    }

    fn from_linear_xyz(*self, xyz: Array<f32, 3usize>) -> !ColorErr Array<f32, 3usize> {
        let x = xyz.ref[0usize].*;
        let y = xyz.ref[1usize].*;
        let z = xyz.ref[2usize].*;
        [
            3.2404542f32 * x - 1.5371385f32 * y - 0.4985314f32 * z,
            -0.9692660f32 * x + 1.8760108f32 * y + 0.0415560f32 * z,
            0.0556434f32 * x - 0.2040259f32 * y + 1.0572252f32 * z,
        ]
    }

    fn descriptor(*self) -> ColorSpaceDescriptor {
        ColorSpaceDescriptor.LINEAR_SRGB
    }
}
```
