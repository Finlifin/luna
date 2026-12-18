# silver_svg

Pure Flurry renderer for small, static SVG illustrations and icons.

- `render_svg(source: str, width: u32, height: u32) -> !SvgErr RasterCanvas`
  creates a transparent Silver canvas. Cache it for repeated draws at the same
  size. The output dimensions define the viewport.
- `render_into(source: str, canvas: *RasterCanvas) -> !SvgErr void` composites
  over existing pixels using the canvas clip and damage tracking. Earlier
  elements remain visible on error. Use a fresh canvas for atomic replacement.
- `intrinsic_size(source: str) -> !SvgErr Size` reads the opening tag. Explicit
  pixel dimensions take priority. Missing dimensions use the viewBox aspect
  ratio or, without a viewBox, defaults of 300 by 150 user units.
- `render_in(source: str, canvas: *RasterCanvas, viewport: Rect) -> !SvgErr void`
  maps that coordinate space into a destination in canvas pixels. The viewport
  may extend offscreen. Drawing respects both the viewport and canvas clip,
  without allocating an image the size of the zoomed document. As with
  `render_into`, a later error can leave earlier elements visible.

Run from the repository root with a built Luna. The example reads an SVG file
and exports a 960 × 540 binary PPM image.

```sh
target/release/luna test packages/silver_svg --sysroot library
target/release/luna build packages/silver_svg/examples/landscape --release --sysroot library -o /tmp/landscape
/tmp/landscape packages/silver_svg/examples/landscape/valley.svg /tmp/landscape.ppm
```

## Supported subset

- One root `svg` with `viewBox`, centered meet or `preserveAspectRatio="none"`.
  Without a viewBox, root width and height default to the output size.
  Lengths use user units or px.
- Nested `g`, rounded `rect`, `circle`, `ellipse`, `line`, `polyline`, `polygon`
  and `path` with absolute and relative M L H V Q T C S A Z. Affine transforms
  include translate, scale, rotate and matrix.
- Inherited presentation attributes and inline style, nonzero and evenodd
  fills, solid strokes with butt or round caps. Paints include none,
  currentColor, hex RGB/RGBA in short or long form, rgb(), rgba() and common
  lowercase color names. Fill and stroke opacity apply separately.
- Curves flatten in user space with a transform-dependent tolerance. Scanlines
  integrate horizontal coverage over four vertical samples per pixel.

## Limits

All joins are rounded, including the default. Shape opacity scales each paint
separately where fill and stroke overlap. Group opacity other than 1, gradients,
images, text, external references, filters, masks and stylesheets are unsupported.
The parser accepts quoted attributes, comments and an XML declaration. It does
not validate general XML or expand entities.

Limits include 4 MiB of input, 64 levels, 16,384 elements, 128 attributes per
element, 32,768 flattened edges per path or stroke outline, and 16,777,216
pixels for a new canvas. Excessive geometry or scan conversion work can return
`SvgErr.LimitExceeded` even on smaller inputs.
