from math import ceil
from pathlib import Path
from statistics import mean, median
import sys

root = Path(sys.argv[1])


def percentile(values, q):
    return sorted(values)[ceil(q * len(values)) - 1]


def micro(name, key):
    values = []
    counts = []
    batch = 1 if key in ("capture", "raster") else 256
    for r in range(3):
        rows = [line.split() for line in (root / f"{name}-{r}.cpu").read_text().splitlines()
                if line.startswith(key + " ")]
        if len(rows) != (105 if batch == 1 else 55):
            raise ValueError((name, key, len(rows)))
        for _, elapsed, n, check in rows[5:]:
            if int(n) != batch:
                raise ValueError(n)
            values.append(int(elapsed) / batch / 1000)
            counts.append(int(check) // batch)
    if len(set(counts)) != 1:
        raise ValueError(counts)
    print(f"{key:9} {name:13} {median(values):9.3f} {percentile(values, .95):9.3f} {counts[0]:6}")


def gpu(name, marker):
    times = []
    metrics = []
    for r in range(3):
        log = (root / f"{name}-{r}.log").read_text()
        if marker not in log:
            raise ValueError(f"{name} missing {marker}")
        rows = [s.split() for s in log.splitlines() if s.startswith("frame ")]
        if [int(row[2]) for row in rows] != list(range(1200)):
            raise ValueError(name)
        stamps = [int(row[1]) for row in rows[200:1151]]
        times.extend((b - a) / 1e6 for a, b in zip(stamps, stamps[1:]))
        samples = [list(map(float, s.split())) for s in
                   (root / f"{name}-{r}.stat").read_text().splitlines()]
        a, b = samples[0], samples[-1]
        if b[0] - a[0] < 850:
            raise ValueError("Short observation")
        us = 1e6 / (b[0] - a[0])
        metrics.append(((b[1] - a[1]) * us, (b[2] - a[2]) * us,
                        median(s[3] for s in samples)))
    cpu, gfx, rss = map(median, zip(*metrics))
    print(f"{name:9} {cpu:7.1f} {gfx:7.1f} {rss:6.1f} {1000/mean(times):7.2f} "
          f"{median(times):6.3f} {percentile(times,.99):6.3f} {max(times):6.3f} "
          f"{sum(t > 6.25 for t in times):4}/{len(times)}")


print("case      backend         p50_us    p95_us  check")
for case in ("ascii", "mixed", "cjk", "wrap", "raster"):
    for tool in ("silver_bench", "qt", "gtk"):
        micro(tool, case)
for case in ("capture", "tail0", "tail256", "tail1024", "tail2048"):
    micro("silver_bench", case)
if "--cpu" not in sys.argv:
    print("backend    CPU_us  GFX_us    RSS   rate   p50ms  p99ms    max    >6.25ms")
    for tool, marker in (("vulkan", "Silver Vulkan"), ("wgpu", "Silver WebGPU"),
                         ("qt", "Qt Quick Vulkan"), ("gtk", "GskVulkanRenderer")):
        gpu(tool, marker)
