# Silver text and renderer comparison

Run from the repository root with a built Luna, Qt6 Quick, GTK4, DejaVu Sans,
YRDZST, ImageMagick, grim, Sway and a Vulkan capable Linux render node.
The AMD graphics counter requires DRM fdinfo access. The reference executables
are separate processes. Silver draws the benchmark scene using its own renderer.
The Wayland window library uses PangoCairo for native menus and its default title
bar. Right-click the GPU window to copy frame statistics or stop a run (exit 130).
Leave the menu closed for timing comparisons.

```bash
set -eu
d=demos/silver/silver_bench
out=$(mktemp -d)
echo "$out"
SILVER_WEBGPU=1 packages/silver_window/native/build.sh
target/release/luna build "$d" --release --cache-dir "$out/cache"
cp "$d/target/luna/silver_bench" "$out/"
cp packages/silver_window/target/native/{libsilver_window,libsilver_webgpu,libwgpu_native-release}.so "$out/"
bash "$d/build.sh" "$out"
bash "$d/cpu.sh" "$out"
bash "$d/gpu.sh" "$out"
python3 "$d/report.py" "$out"
```

For CPU only, skip gpu.sh and pass `--cpu` to report.py. Keep the trials
serial. Three rounds rotate process order. Inspect all four PNGs for visible
text. The GPU harness starts its own headless Wayland session at 1200×800,
nominally 240 Hz. Check outputs.json for the actual mode.

## What is timed

- Layout creates a fresh layout with warm fonts and glyph caches. Each sample
  averages 256 calls. Drop five warmup batches per process, retain 150 batches
  per case. The checksum encodes line count × 1000 plus integer width. The
  mixed sample includes Hebrew, Cyrillic and Latin. CJK uses YRDZST at 16 px.
  Layout features differ, especially shaping, bidi and fallback coverage.
- `tailN` inserts N distinct unrelated glyph keys before shaping the ASCII
  sample in a new atlas. Warmup ensures subsequent queries hit the cache.
- CPU raster clears the full surface and draws 128 cached layouts at moving
  positions using RasterCanvas, QPainter on QImage or PangoCairo on an image
  surface. Drop five warmup frames per process, retain 300. Pixel formats,
  blending and output transfer differ. Silver uses linear blending. Its
  pixel_srgb white check reads 232 versus 255 in the two ARGB32 paths.
  Readback is outside timing. Capture measures Silver stream reuse and
  FrameArena capture separately.
- GPU uses a retained block of 32 × 4 labels moving by one pixel per frame.
  Silver samples a compositor tween and refreshes the arena at each reversal.
  Its backend container starts with a software canvas but submit_arena sends
  instances through the selected native GPU queue. Qt Quick moves a QSG text
  node via its parent item. GTK moves a retained GSK node. Each process runs
  1200 frames. Frames 200–1150 yield 950 intervals per run at the Silver
  present return, Qt queued frameSwapped or GTK after-paint. These are
  application pacing proxies. They do not measure display latency or peak FPS.
- CPU and GFX are process CPU time and DRM graphics-engine time, divided
  by frames over the steady interval. Deduplicate DRM client IDs. RSS includes
  shared mappings. Report the median of three run-level resource measurements.
  Frame percentiles pool all three runs. A gap above 6.25 ms exceeds 1.5 nominal
  intervals. Compositor cost, physical scan-out and input processing are outside
  the comparison.

## Local baseline on 2026-12-16

Ryzen 9 8945H, Radeon 780M (RADV PHOENIX), Qt 6.12.1, GTK 4.24.2,
Pango 1.58.2 and Cairo 1.18.6. Three release rounds with Silver at cf42ea7ae.

| Median time in µs | Silver | Qt | GTK stack |
|---|---:|---:|---:|
| ASCII | 1.031 | 2.362 | 4.311 |
| Mixed | 1.373 | 5.210 | 7.815 |
| CJK | 1.506 | 2.800 | 4.537 |
| Four lines at 300 px | 8.788 | 9.102 | 27.212 |
| Software raster | 1157 | 460 | 473 |

Silver captured a frame in 41.1 µs at the median. ASCII with 0, 256,
1024 and 2048 preceding glyph entries took 1.045, 3.838, 12.345 and
22.887 µs respectively. This baseline predates the open-addressed glyph index.
The tail cases now measure probe costs as unrelated entries accumulate.

| GPU path | CPU µs/frame | GFX µs/frame | RSS MiB | p99 interval ms | max ms |
|---|---:|---:|---:|---:|---:|
| Silver Vulkan | 178 | 193 | 41.4 | 4.357 | 4.612 |
| Silver wgpu | 288 | 201 | 73.0 | 4.364 | 5.272 |
| Qt Quick Vulkan | 330 | 161 | 84.0 | 4.390 | 4.588 |
| GTK GSK Vulkan | 470 | 137 | 80.2 | 4.608 | 5.070 |

Each path recorded zero intervals above 6.25 ms in 2850 samples.
