# Silver Markdown GPU Viewer Demo

Interactive Wayland GPU Markdown viewer & benchmark demo built on `silver_markdown` and `silver_gui`.

## Run (Desktop GPU Window)

```sh
tmp/demos/markdown_viewer/run.sh --vulkan
tmp/demos/markdown_viewer/run.sh --wgpu
tmp/demos/markdown_viewer/run.sh --cpu
```

## Headless Single-Pass GPU SDF Benchmark & Snapshot

```sh
./target/release/luna build tmp/demos/markdown_viewer --sysroot library --release
./tmp/demos/markdown_viewer/target/luna/markdown_viewer --bench
./tmp/demos/markdown_viewer/target/luna/markdown_viewer --snapshot /tmp/silver_markdown.ppm
```

## Features

- Switch between **Showcase (GFM)**, **Architecture (CJK)**, and **Stress (300 Blocks)**.
- Click headings in the left **Outline** to jump directly to sections.
- Click GFM task checkboxes to toggle completion live, click `Copy` on code blocks to copy to clipboard, and click links to inspect URL sanitization.
- Switch **Light / Dark** mode and **4 OKLCH Accent Swatches** in real time.
