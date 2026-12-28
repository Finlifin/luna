# Silver Markdown GPU Viewer Demo

Interactive Wayland GPU Markdown viewer & benchmark demo built on `silver_markdown` and `silver_gui`.

## Run (Desktop GPU Window)

```sh
demos/silver/markdown_viewer/run.sh --vulkan
demos/silver/markdown_viewer/run.sh --wgpu
demos/silver/markdown_viewer/run.sh --cpu
```

## Headless Single-Pass GPU SDF Benchmark & Snapshot

```sh
./target/release/luna build demos/silver/markdown_viewer --sysroot library --release
./demos/silver/markdown_viewer/target/luna/markdown_viewer --bench
./demos/silver/markdown_viewer/target/luna/markdown_viewer --snapshot /tmp/silver_markdown.ppm
./demos/silver/markdown_viewer/target/luna/markdown_viewer --window-snapshot /tmp/reading.ppm --scale 1.4
```

Use `--bench-window --scale 1.4` for the full reader UI on the CPU backend.
After 12 warm-up frames it prints `frame <direction> <microseconds>` for 60
downward (0) and 60 upward (1) scrolls on the stress document. This includes
tree construction, mounting and rasterization. The separate `--bench` path
measures parsing, document layout and building the visible SDF batch.

## Features

- Switch between **Markdown guide**, **Architecture (中文)**, and **Long document (300 blocks)**.
- **Full interactive text selection**: drag across paragraphs, tables, and code blocks to highlight and select text; double-click selects a word; triple-click selects a block; press `Ctrl+A` to select all and `Ctrl+C` (or click **Copy**) to copy to clipboard.
- **Smooth pixel scrolling** with a draggable, auto-hiding scroll bar and click-to-page track (`mouse wheel`, `Up`/`Down`, `PageUp`/`PageDown`, `Home`/`End`, or click headings in **On this page**).
- Click GFM task checkboxes to toggle completion live, click `Copy` on code blocks to copy to clipboard, and click links to inspect URL sanitization.
- Switch **Light / Dark** mode and **4 accent colors** in real time.
