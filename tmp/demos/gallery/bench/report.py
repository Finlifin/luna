"""Summarize traces from run.sh. All durations in milliseconds."""
import math
import sys
from pathlib import Path


def stats(label, values):
    values = sorted(values)
    if not values:
        raise ValueError(f"No samples for {label}")
    print(f"{label:24} {len(values):4d}", *(
        f"{values[math.ceil(q * len(values)) - 1]:8.3f}" for q in (.5, .95, .99, 1)
    ))


def report(path):
    sent = list(map(int, path.with_suffix(".sent").read_text().splitlines()))
    presses, releases, frames, renders = [], [], [], []
    lines = path.read_text().splitlines()
    if any("Validation Error" in line for line in lines):
        raise ValueError(f"GPU validation failed in {path}")
    expected = {"vulkan": "Silver Vulkan ", "wgpu": "Silver WebGPU "}[path.stem]
    adapter = next((line for line in lines if line.startswith(expected)), None)
    if not adapter or "rejected" in adapter:
        raise ValueError(f"Missing hardware adapter in {path}")
    print(adapter)
    for line in lines:
        if not line.startswith("silver "):
            continue
        _, name, number = line.split()
        if name == "render_us":
            if len(releases) == len(presses) and renders:
                renders[-1].append(int(number) / 1000)
        elif name == "release":
            releases.append(int(number))
            renders.append([])
        elif name == "press":
            presses.append(int(number))
        elif name == "presented":
            frames.append(int(number))
    if len(sent) != 100 or len(presses) != 100 or len(releases) != 100:
        raise ValueError(f"Incomplete input trace in {path}")
    print(path, "          n      p50      p95      p99      max")
    # Feedback can be delivered several frames late. Use presentation time.
    for name, indices in (("mark", range(4, 44)), ("page", range(48, 88)),
                          ("layout", range(90, 98))):
        samples, latency, total, gaps = [], [], [], []
        for i in indices:
            t = releases[i]
            stamps = sorted(f for f in frames if t <= f < presses[i+1])
            if not renders[i] or not stamps:
                raise ValueError(f"Missing frame after release {i+1}")
            samples.extend(renders[i])
            latency.append((stamps[0] - t) / 1e6)
            total.append((stamps[0] - sent[i]) / 1e6)
            # Exclude the pointer move just before the next click.
            active = [f for f in stamps if f - t < 700_000_000]
            gaps.extend((b - a) / 1e6 for a, b in zip(active, active[1:]))
        stats(name + " render", samples)
        stats(name + " release-present", latency)
        stats(name + " inject-present", total)
        if name == "layout":
            stats("layout present interval", gaps)
            for limit in (1000 / 240, 1000 / 160):
                print(f"Intervals > {limit:.3f} ms: {sum(x > limit for x in gaps)}/{len(gaps)}")


for arg in sys.argv[1:]:
    report(Path(arg))
