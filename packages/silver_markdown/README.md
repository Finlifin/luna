# Silver Markdown (`silver_markdown`)

GPU-accelerated CommonMark 0.31.2 + GitHub Flavored Markdown (GFM) + modern Markdown renderer component for Silver GUI.

## Highlights

- **Best Compatibility (CommonMark 0.31.2 + GFM + Extensions)**
  - **Blocks**: ATX & Setext headings (with automatic deduplicated GitHub-style anchor slugs), thematic breaks, fenced (` ``` ` / `~~~`) & indented code blocks, nested blockquotes, GitHub callouts (`[!NOTE]`, `[!TIP]`, `[!IMPORTANT]`, `[!WARNING]`, `[!CAUTION]`), ordered/unordered lists (tight & loose), interactive GFM task lists (`[ ]`, `[x]`, `[-]`), GFM pipe tables (with alignment, escaped pipes, and inline code), link reference definitions, footnotes (`[^id]:`), display math (`$$ ... $$`), YAML front matter, and safe HTML blocks.
  - **Inlines**: O(N) linear-time CommonMark §6.2 flanking delimiter stack (Rule of 3 + opener-bottom tracking — ReDoS-immune), emphasis & strong, GFM strikethrough (`~`/`~~`), highlight marks (`==...==`), multi-backtick code spans, inline math (`$...$`), inline/reference links & images, GFM extended autolinks, HTML5 named & numeric character references (`&mdash;`, `&#x1F600;`), smart inline HTML (`<br>`, `<kbd>`, `<u>`, `<mark>`, `<sup>`, `<sub>`, ...), and URL scheme sanitization.
- **Highest Performance (Flat DOD Arena + O(log N) Virtualized GPU SDF Pipeline)**
  - Flat allocator-parametric `MarkdownDoc` arena with 4-byte `OptionCase` niche handles, `^attrs.packed.bit` flags, comptime-baked ASCII tables, and zero-copy source slices.
  - Zero-regex O(N) multi-language syntax highlighter (Flurry, Rust, C/C++, Python, JS/TS, JSON, TOML/YAML, SQL, Shell, Diff) emitting sorted `silver_text.InkSpans`.
  - `MarkdownScene` pre-layouts all blocks with `silver_text.TextShaper` + `GlyphAtlas` (UAX #14 + CJK Kinsoku + BiDi) and performs **O(log N) binary-search viewport culling & hit-testing**.
  - `MarkdownGpuRenderer` emits only visible blocks into `silver_draw.PrimitiveStream` and compiles them into a single contiguous std430 `SdfInstance` SSBO (`draw_call_count == 1`) for Vulkan 1.3 Dynamic Rendering, WebGPU, or deterministic offscreen rasterization.
- **Best Visual Quality & Silver GUI Integration**
  - `MarkdownTheme` adapts automatically to `silver_gui.Theme` / `ColorScheme` (light & dark modes) with WCAG 4.5:1 contrast verified via `readable()`.
  - Provides both direct GPU `MarkdownGpuRenderer` and declarative `silver_gui.Component` (`MarkdownView` / `render_markdown_ui`) with `#theme_ctx` and interactive tag routing.

## Quick Usage

### 1. Direct Single-Pass GPU Renderer

```flurry
use silver_markdown.{MarkdownGpuRenderer, MarkdownTheme, parse_markdown}
use std.prelude.*;

let doc = parse_markdown("# Hello **Silver** GPU\n\n```flurry\npub fn main() -> i32 = 0i32;\n```")!;
var gpu = MarkdownGpuRenderer.new(960u32, 640u32, .theme = MarkdownTheme.dark())!;
gpu.prepare(doc.ref)!;
let frame = gpu.render_frame()!; -- Single instanced GPU SDF draw call!
```

### 2. Declarative `silver_gui.Component`

```flurry
use silver_gui.{SilverApp, Theme, window_config}
use silver_markdown.{MarkdownView, parse_markdown}

let doc = parse_markdown("> [!TIP]\n> Renders natively with `#theme_ctx`.")!;
var view = MarkdownView.new(doc, 800.0f32);
let frame = app.render_component(view.ref)!;
```

## Verification

```sh
./target/release/luna check packages/silver_markdown --sysroot library
./target/release/luna test packages/silver_markdown --sysroot library
./target/release/luna fmt --check packages/silver_markdown
```
