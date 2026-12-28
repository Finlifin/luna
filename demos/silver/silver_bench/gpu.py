import os
import re
import subprocess
import time
from pathlib import Path


def sample(pid):
    base = Path(f"/proc/{pid}")
    stat = (base / "stat").read_text().split()
    cpu = (int(stat[13]) + int(stat[14])) / os.sysconf("SC_CLK_TCK")
    clients = {}
    for fd in (base / "fdinfo").glob("*"):
        try:
            data = fd.read_text()
        except FileNotFoundError:
            continue
        ident = re.search(r"drm-client-id:\s+(\d+)", data)
        gfx = re.search(r"drm-engine-gfx:\s+(\d+) ns", data)
        if ident and gfx:
            clients[ident[1]] = int(gfx[1])
    rss = int(stat[23]) * os.sysconf("SC_PAGE_SIZE") / 1048576
    return cpu, sum(clients.values()) / 1e9, rss


def measure(name, r):
    cmd = "./" + name if name in ("qt", "gtk") else "./silver_bench"
    path = Path(f"{name}-{r}.log")
    with path.open("w") as out:
        p = subprocess.Popen([cmd, name], stderr=out, stdout=out)
        start = time.monotonic()
        snaps = []
        shot = False
        try:
            while p.poll() is None:
                time.sleep(.075)
                if time.monotonic() - start > 32:
                    raise TimeoutError(name)
                n = path.read_bytes().count(b"\nframe ")
                if r == 0 and n >= 90 and not shot:
                    subprocess.run(["grim", name + ".png"], check=True)
                    shot = True
                if 180 <= n <= 1150:
                    snaps.append((n, *sample(p.pid)))
        finally:
            if p.poll() is None:
                p.kill()
                p.wait()
    print(name, r, p.returncode, len(snaps), flush=True)
    if p.returncode or len(snaps) < 2 or snaps[-1][2] <= snaps[0][2]:
        raise RuntimeError(path.read_text()[:1300])
    if r == 0:
        colors = subprocess.check_output(["magick", name + ".png", "-format", "%k", "info:"])
        if int(colors) < 16:
            raise RuntimeError(f"Empty screenshot for {name}")
    Path(f"{name}-{r}.stat").write_text(
        "".join(" ".join(map(str, s)) + "\n" for s in snaps)
    )


for r in range(3):
    names = ["vulkan", "wgpu", "qt", "gtk"]
    for name in names[r:] + names[:r]:
        measure(name, r)
