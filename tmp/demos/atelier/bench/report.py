# Copyright (c) 2026 Finlifin
# SPDX-License-Identifier: MPL-2.0
"""Read one or more Atelier --profile logs with optional Wayland traces."""

import argparse
from pathlib import Path


def stats(name, samples):
    ordered = sorted(samples)
    if not ordered:
        return
    points = [ordered[int(q * (len(ordered) - 1))] for q in (.5, .95, .99, 1)]
    print(f"{name:24} {len(ordered):5}", *(f"{v:8.3f}" for v in points))


def report(path):
    render, presented = [], []
    for line in path.read_text().splitlines():
        if "Validation Error" in line or "VK_ERROR" in line:
            raise ValueError(f"Renderer error in {path}: {line}")
        if line.startswith("silver render_us "):
            render.append(int(line.split()[2]) / 1000)
        elif line.startswith("silver presented "):
            presented.append(int(line.split()[2]))
    if len(render) < 2:
        raise ValueError(f"Need at least two render samples from {path}")
    print(f"{path.name}  first render {render[0]:.3f} ms")
    print("ms                           n      p50      p95      p99      max")
    stats("render", render[1:])
    if len(presented) >= 2:
        gaps = [(b - a) / 1e6 for a, b in zip(presented, presented[1:]) if b > a]
        stats("present, all gaps", gaps)
        stats("present, gaps < 100 ms", [dt for dt in gaps if dt < 100][1:])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("logs", nargs="+", type=Path)
    for log in parser.parse_args().logs:
        report(log)
