# Copper Surface

`copper_surface` composes a frame in terminal cells. It uses Flurry's standard
library and the in-tree `source_map` Unicode width table. It opens no terminal,
invokes no programs and introduces no native dependencies.

```flurry
use copper_surface.{Rect, Screen, Style}
use std.prelude.*;

pub fn example() -> String {
    let paper = Style.new(0xd4d8e1u32, 0x171922u32);
    let accent = Style { fg: 0xf79663u32, bg: paper.bg, bold: true }
    var scene = Screen.new(24usize, 3usize, paper);
    scene.border(Rect.new(0usize, 0usize, 24usize, 3usize), paper);
    scene.text(2usize, 1usize, 20usize, "Lava · 铜", accent);
    scene.ansi(null)
}
```

## Frame contract

- Use zero-based cell coordinates and half-open rectangles. All drawing clips
  to the screen. A clipped border retains the original edge positions.
  `fill` paints spaces. `style_at` returns the style at either half of a wide
  glyph, or `null` outside the screen.
- `text(x, y, limit, text, style)` paints at most `limit` cells on one row.
  `width(text)` uses the same measurement. Tabs expand to stops every four
  columns relative to the beginning of the run. Other C0/C1 controls and DEL
  become spaces, including line breaks. Pass distinct logical lines separately.
- `cluster_end(text, byte)` advances over combining marks, emoji modifiers,
  regional pairs and joiner sequences. Invalid or end offsets stay put.
  A wide cluster that cannot fit remains unpainted. Overwriting either half
  removes its other half. A leading combining mark receives a dotted circle.
  This is a terminal width policy, with no full Unicode segmentation or
  bidirectional shaping. Individual emulators may disagree on emoji widths.
- `plain()` joins complete rows with LF, preserving trailing spaces and omitting
  the final LF. A surface with no cells yields empty text.
- `ansi(null)` paints a complete frame with absolute cursor addressing and
  truecolor SGR. `ansi(previous.ref)` emits only changed runs, or clears and
  redraws if the size changed. Identical frames emit no bytes. The host owns
  cursor visibility, the final cursor position and terminal restoration.
  Advance the previous frame only after the complete write succeeds.

Reuse two screens, calling `clear(style)` before composing each frame. This
also resets storage for multi-scalar glyphs. `try_plain_into(out.ref)` and
`try_ansi_into(previous, out.ref)` append to an existing string, including a
string backed by a different allocator. On allocation failure discard the
partial output before retrying.

`Screen` accepts `.A` and `.allocator` like `std.collections.Vec`.
`try_new` and `try_text` expose `AllocErr` even with the default allocator.
The regular methods use `DecideAllocErr`. A failed paint preserves complete
clusters up to the failing one. Public drawing wrappers can compose
`screen.paint_effect()` with their own input reads and other effects.

## Cell storage

On Linux x86-64 the dense cell array uses **24 bytes per cell**, down from
40 bytes with inline start and end offsets. This saves 40% of the dense
array before counting optional storage. A four-byte nullable `TailId`
selects a suffix for a multi-scalar cluster. A fresh screen displaying only
single scalars (including double-width CJK) allocates no suffix storage.

Each suffix adds its UTF-8 bytes to one frame-local string and one 64-bit
end offset to a separate vector. Its start is the preceding end, or zero.
The renderer compares suffix contents across frames, since IDs are local to
one frame. Overwriting a cell retains its old suffix until `clear`, which
resets both lengths and keeps capacity. The end slot is reserved before
appending bytes, so failure leaves the prior cluster and both logical
lengths intact. Exhausting the usable ID range returns `AllocErr.InvalidLayout`
through `try_text`.
