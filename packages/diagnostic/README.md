# diagnostic

A terminal diagnostic renderer for Flurry. The layout target is
[Ariadne 0.5.1](https://docs.rs/ariadne/0.5.1/ariadne/), the version used by
the Rust implementation of Luna. The package uses native Flurry data and
`ByteWriter`. It has no Rust runtime dependency.

```flurry
use diagnostic.{Code, Config, Label, Location, Report, SourceMap}

test compare_values {
    var map = SourceMap<>.new();
    let id = map.add("main.fl", "age == name");
    let labels = [
        Label { file: id, start: 0usize, end: 3usize, message: "number", color: .blue },
        Label { file: id, start: 7usize, end: 11usize, message: "string", color: .red },
    ];
    let notes = ["Choose two values of the same type."];
    let report = Report {
        kind: .failure,
        code: Code.number(3usize),
        message: "incompatible types",
        primary: Location { file: id, offset: 4usize },
        labels: labels.as_slice(),
        notes: notes.as_slice(),
        config: Config.new(.color = .never),
    }
    let output = report.render(map.ref);
    assumes output.contains("[03] Error: incompatible types");
}
```

```text
[03] Error: incompatible types
   ╭─[ main.fl:1:5 ]
   │
 1 │ age == name
   │ ─┬─    ──┬─
   │  ╰─────────── number
   │          │
   │          ╰─── string
   │
   │ Note: Choose two values of the same type.
───╯
```

## Sources and labels

Use the re-exported [source_map](../source_map/README.md) to register text,
load a file or cache a custom resolver. Load errors are handled at acquisition.
Keep all report text, the label array and the help and note slices alive until
rendering finishes. File IDs belong to a single map. The renderer groups files
in order of first valid label. The primary location controls the corresponding
file header. Other headers point to the first label in their file. A source
display offset shifts the header line number, leaving the gutter local to the
snippet. Empty file names display as `<unknown>`.

Use zero-based half-open offsets. The default unit is a Unicode scalar. With
`Config.new(.index_type = .byte)`, pass UTF-8 byte offsets or use
`Label.from_span(map.ref, span, .message = "here")` with a
`GlobalSpan<map.ref>`. Convert a file-relative `SourceSpan<map.ref, file>`
with `local.global()` first. Both conversions return `null` for ranges
outside the snapshot. `Label.half_open(file, start, end)` accepts empty insertion
points and rejects reversed bounds. Use `is_valid` to check the snapshot and
index units. `Label.inclusive` converts an inclusive range and
returns `null` on reversal or overflow. A zero-width span marks an
insertion point, including at EOF. To reject malformed input before rendering,
use `label.is_valid(map.ref, units)`. Rendering skips invalid file IDs, reversed
and out-of-range offsets, and byte offsets inside a scalar. This allows the
remaining source sections to print during error recovery. An invalid primary
position prints as `?:?`.

A lower `order` moves a message up. A higher `priority` wins overlapping
highlights. Shorter spans win equal priorities. Labels without messages still
participate in highlighting. Multiple files, nested spans, crossing arrows,
folded lines, tabs, and narrow, wide and combining scalars share the same
layout. A report without valid labels prints only the header. Help appears
before notes after the last source, with independent numbering and aligned
continuation lines.

## Output and configuration

| Operation | Result |
|---|---|
| `report.render(map.ref)` | Owned string using the map's allocator |
| `report.try_render(map.ref)` | Same output, always exposing `AllocErr` |
| `report.write(map.ref, sink.ref)` | Stream to any `ByteWriter`, propagating its first error |
| `report.print(map.ref)`, `report.eprint(map.ref)` | Standard output and standard error with `IoErr` |

`Report` is a copyable descriptor. Its text, labels and annotations stay
borrowed through each call. `Report.write` requires the borrowed data to be
separate from the output writer. For example, a label cannot borrow the
same string that receives the rendered report.

Two scratch vectors scale with the number of labels and are reused for every
line. The map's allocator supplies scratch storage. Its default policy aborts
on allocation failure. Custom allocators propagate `AllocErr`. The caller's
writer may accept a prefix before reporting a failure.

| `Config.new` parameter | Default | Alternatives |
|---|---|---|
| `.index_type` | `.scalar` | `.byte` |
| `.char_set` | `.unicode` | `.ascii` for diagram glyphs |
| `.color` | `.auto` | `.always`, `.never` for the whole stream |
| `.palette` | `true` | `false` disables report colors except an explicit custom title color, like Ariadne's `with_color(false)` |
| `.tab_width` | 4 | A zero width uses one space |
| `.label_attach` | `.middle` | `.start`, `.end` |
| `.compact` | false | Omit spacer rows and shorten arrows |
| `.underlines` | true | Suppress inline underlines |
| `.multiline_arrows` | true | Use vertical stems in expanded mode |
| `.cross_gap` | true | Draw an explicit crossing |

Use `.failure`, `.warning`, `.advice` or `.custom("Lint", .yellow)` as the
report kind. `Code.number` has a two-digit minimum and `Code.text` accepts
arbitrary identifiers. `Paint` implements `Display` with independent foreground
and background colors. `Color` supports the terminal primary color, normal and
bright ANSI palettes, `.fixed(index)` and `.rgb(r, g, b)`. `ColorGenerator.new()`
produces a deterministic palette with optional `.state` and `.min_brightness`.

Automatic color follows the selected terminal, `CLICOLOR_FORCE`, `NO_COLOR`,
`CLICOLOR` and `TERM`. For a redirected sink, `.stream` selects which terminal
to query and defaults to `.stderr`. Explicit color mode controls all generated
styling. Messages themselves pass through as supplied. Use a matching mode for
any preformatted `Paint` fragments. Printable width follows Ariadne's scalar
rules, including scalar-indexed tab stops. The renderer does no grapheme shaping.

The reference layout and palette algorithm are covered by
[the Ariadne license](LICENSE-ariadne).

## Comparison with the Rust renderer

Run `python3 -B development/diagnostic_parity.py` from Luna's repository
root. Pass `--luna PATH` for an existing compiler and `--cache DIR` for a
Cargo target directory containing Luna's Ariadne 0.5.1 build with auto-color.
The script generates paired Rust and Flurry consumers. It compares their
stdout as bytes, including spaces and escape sequences. It covers dense
overlaps, empty labels, wide characters, color, label attachment, compact
mode, multiple files, custom titles, notes and help.
