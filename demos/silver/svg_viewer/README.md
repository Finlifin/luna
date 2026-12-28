# Silver SVG Viewer

A Silver GUI desktop demo for viewing local SVG files on Linux and Wayland.
The toolbar and status bar use Silver widgets. The drawing area renders
vector paths into the software canvas at the display scale. The shared
[CanvasSurface and Viewport](../../../packages/silver_gui/MOUNTING.md) own
input capture, zoom anchoring, invalidation and clipped background restoration.

## Run

From the Luna checkout with a built `target/release/luna` and the
`silver_window` native build dependencies installed, run

```sh
demos/silver/svg_viewer/run.sh
demos/silver/svg_viewer/run.sh "art/my drawing.svg"
```

The first command opens the bundled valley illustration. Relative paths
resolve from the caller's directory. **Open SVG** opens the desktop portal asynchronously.
KDialog or Zenity is used if the portal fails.
A path argument also works without a file picker. Cancelling the picker
or opening an invalid file leaves the current document in place.

Open several paths on the command line, select multiple files in the
portal, or drop local files. Each tab retains its own viewport and grid.
Drag a filename or tab to another application to offer its local file.
Use Ctrl+Tab and Ctrl+Shift+Tab to cycle, Ctrl+W to close a tab, and Escape
to quit. The strip disappears when one document remains.

| Action | Controls |
|---|---|
| Open a local file | Open SVG, Ctrl+O or O |
| Zoom around the pointer | Mouse wheel over the drawing area |
| Zoom around the center | − / + buttons, minus or plus keys |
| Pan | Left or middle drag, arrow keys, Shift+arrows for larger steps |
| Fit and recenter | Fit, F, Home or 0 |
| One source unit per logical pixel | 1:1 or 1 |
| Toggle checkerboard / white backing | Grid or G |
| Close | Esc or window close |

Fit tracks window size changes. Manual zoom keeps its scale on resize.
Only visible pixels are rasterized. Zooming does not create a bitmap the
size of the enlarged document. Very complex paths can still hit the
renderer work limit. See [silver_svg](../../../packages/silver_svg/README.md)
for supported elements, paint and size limits. External resources,
text and gradients are unsupported.

## Headless checks

`--bench [FILE.svg]` replays pointer drags and wheel zooms on a 1540 × 1036
software surface at 1.4×. Each phase skips 12 warmup frames and prints
120 lines of `frame PHASE MICROSECONDS` (0 pan, 1 zoom). Timings cover
input, widget updates and paint, excluding file I/O and presentation.

```sh
demos/silver/svg_viewer/run.sh --snapshot /tmp/silver-svg.ppm
demos/silver/svg_viewer/run.sh --snapshot /tmp/custom.ppm "art/my drawing.svg"
target/release/luna test demos/silver/svg_viewer --sysroot library --cache-dir demos/silver/svg_viewer/target/cache
```
