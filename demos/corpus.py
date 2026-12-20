"""Prepare reusable inputs, run standalone executables, or check their outputs."""

import argparse
import csv
import json
import math
from pathlib import Path
import random
import shutil
import sqlite3
import subprocess

ROOT = Path(__file__).resolve().parents[1]
# Orders, terrain subdivisions, district side, ticks, output pixels.
SIZES = {
    "small": (12_000, 64, 48, 300, 512),
    "standard": (300_000, 320, 160, 1_500, 1280),
    "large": (1_500_000, 768, 320, 4_000, 2048),
}


def relations(data, count, rng):
    products = max(100, count // 25)
    labels = max(20, products // 6)
    with (data / "tags.csv").open("w", newline="") as stream:
        rows = csv.writer(stream)
        rows.writerow(["product", "tag"])
        for product in range(products):
            for label in rng.sample(range(labels), rng.randint(1, 3)):
                rows.writerow([f"item-{product}", f'区 {label % 12}, shelf "{label}"'])
    with (data / "orders.csv").open("w", newline="") as stream:
        rows = csv.writer(stream)
        rows.writerow(["order", "sku", "units", "net", "note"])
        for row in range(count):
            # Popular items, a long tail, and some discontinued SKUs.
            sku = int((products * 1.05) * rng.random() ** 2)
            units = rng.randrange(0, 12)
            price = rng.randint(5, 8000)
            refund = rng.random() < 0.08
            rows.writerow([row, f"item-{sku}", units, units * (-price if refund else price),
                           'return\n"opened"' if refund else ""])
    shutil.copyfile(ROOT / "demos/rollup/example/report.query", data / "report.query")


def terrain(path, n, rng):
    # Sample a continuous height field at several spatial frequencies.
    waves = [(2 ** k, rng.uniform(0, math.tau), rng.uniform(0, math.tau)) for k in range(6)]
    with path.open("w") as mesh:
        for j in range(n + 1):
            z = (j / n - 0.5) * 6
            for i in range(n + 1):
                x = (i / n - 0.5) * 6
                y = sum(math.sin(x * f + a) * math.cos(z * f + b) / f for f, a, b in waves)
                mesh.write(f"v {x:.7f} {y:.7f} {z:.7f}\n")
        for j in range(n):
            for i in range(n):
                a = j * (n + 1) + i + 1
                b = a + n + 1
                mesh.write(f"f {a} {b} {b+1} {a+1}\n")


def district(path, side, rng):
    blocks = []
    for y in range(side):
        row = []
        for x in range(side):
            if x % 64 == 8 and y % 64 == 8:
                tile = "D"
            elif x % 8 == 0 or y % 8 == 0:
                tile = "="
            elif x % 8 in range(2, 7) and y % 8 in range(2, 7):
                tile = "#"
            elif rng.random() < 0.15:
                tile = str(rng.randint(1, 9))
            else:
                tile = "."
            row.append(tile)
        blocks.append("".join(row))
    path.write_text("\n".join(blocks) + "\n")


def sources(data, size):
    groups = ["compiler-neo/base", "compiler-neo/lex", "compiler-neo/syntax",
              "compiler-neo/hir", "packages/ecs_path", "packages/csv_kit"]
    docs = ["packages/README.md"]
    if size != "small":
        groups = ["compiler-neo/*"]
        docs += ["compiler-neo/README.md", "library/std/README.md"]
    if size == "large":
        groups.append("packages/*")
        docs += ["library/meta/README.md", "docs/README.md"]
    files = sorted(p.relative_to(ROOT) for group in groups
                   for p in ROOT.glob(group + "/src/**/*.fl"))
    for name in files:
        dest = data / name
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(ROOT / name, dest)
    (data / "sources.txt").write_text("".join(f"{p}\n" for p in files))
    (data / "manual.md").write_text("\n\n".join((ROOT / name).read_text() for name in docs))


def prepare(data, size, seed):
    data.mkdir(parents=True)
    count, n, side, ticks, pixels = SIZES[size]
    rng = random.Random(seed)
    relations(data, count, rng)
    district(data / "city.map", side, rng)
    terrain(data / "land.obj", n, rng)
    sources(data, size)
    config = dict(seed=seed, size=size, pixels=pixels, ticks=ticks, rate=256)
    (data / "config.json").write_text(json.dumps(config, indent=2) + "\n")


def commands(config, out):
    pixels = str(config["pixels"])
    return {
        "rollup": ["orders.csv", "tags.csv", "report.query", out / "totals.csv"],
        "freight": ["city.map", str(config["ticks"]), str(config["rate"]), out / "ledger.csv"],
        "relief": ["land.obj", out / "land.ppm", pixels, pixels, "-0.47", "0.74"],
        "folio": ["manual.md", out / "page", "960", "640", "light"],
        "catalog": ["sources.txt", out / "index"],
    }


def require(condition, message):
    if not condition:
        raise ValueError(message)


def table(path):
    with path.open(newline="") as stream:
        return list(csv.DictReader(stream))


def rollup(data, out, config):
    # Independent SQL oracle. Keep the large sales table out of Python lists.
    db = sqlite3.connect(":memory:")
    db.execute("CREATE TABLE tags(product TEXT, tag TEXT)")
    db.execute("CREATE TABLE orders(id INTEGER, sku TEXT, units INTEGER, net INTEGER, note TEXT)")
    for name, width in [("tags", 2), ("orders", 5)]:
        with (data / f"{name}.csv").open(newline="") as stream:
            rows = csv.reader(stream)
            next(rows)
            db.executemany(f"INSERT INTO {name} VALUES ({','.join('?' * width)})", rows)
    expected = db.execute("""
        SELECT tag, COUNT(*), SUM(net) AS total
        FROM orders JOIN tags ON sku = product WHERE units > 0
        GROUP BY tag ORDER BY total DESC, tag
    """).fetchall()
    db.close()
    rows = table(out / "totals.csv")
    actual = [(r["key"], int(r["count"]), int(r["sum"])) for r in rows]
    require(actual == expected, "grouped output differs from SQLite")
    return f"{len(rows)} groups, {sum(r[1] for r in expected)} joined rows"


def freight(data, out, config):
    grid = (data / "city.map").read_text()
    rate = grid.count("D") * config["rate"]
    demand = sum(int(c) for c in grid if c.isdigit())
    rows = table(out / "ledger.csv")
    require(len(rows) == config["ticks"], "wrong simulation duration")
    last = {}
    for tick, row in enumerate(rows, 1):
        r = {key: int(value) for key, value in row.items()}
        valid = (r["tick"] == tick and min(r.values()) >= 0
                 and r["produced"] == tick * rate == r["depot"] + r["transit"] + r["delivered"]
                 and r["delivered"] == r["inventory"] + r["consumed"]
                 and r["consumed"] + r["unmet"] == tick * demand
                 and all(r[k] >= last.get(k, 0) for k in ("consumed", "blocked", "unmet", "delivered")))
        require(valid, f"invalid ledger at tick {tick}")
        last = r
    require(last["delivered"] > 0 and last["blocked"] > 0, "no trips or contention")
    return f"{len(rows)} ticks, {last['delivered']} units delivered"


def ppm(path, w, h):
    magic, dimensions, limit, pixels = path.read_bytes().split(b"\n", 3)
    require((magic, dimensions, limit) == (b"P6", f"{w} {h}".encode(), b"255"), path)
    require(len(pixels) == w * h * 3 and len(set(pixels[::51])) > 8, path)
    return pixels


def relief(data, out, config):
    n = config["pixels"]
    pixels = ppm(out / "land.ppm", n, n)
    # The copper terrain is redder than the blue background.
    covered = sum(a > b for a, b in zip(pixels[0::3], pixels[2::3]))
    require(0.06 < covered / (n * n) < 0.8, "invalid terrain coverage")
    return f"{covered} shaded pixels"


def folio(data, out, config):
    rows = table(out / "page.csv")
    require(len(rows) > 1, "expected a scrollable document")
    previous = None
    scroll = -1.0
    for i, row in enumerate(rows):
        image = ppm(out / f"page-{i}.ppm", 960, 640)
        require(int(row["frame"]) == i and float(row["scroll_y"]) > scroll
                and int(row["visible_blocks"]) > 0 and int(row["instances"]) > 0
                and image != previous, f"invalid viewport {i}")
        previous, scroll = image, float(row["scroll_y"])
    return f"{len(rows)} frames"


def catalog(data, out, config):
    names = (data / "sources.txt").read_text().splitlines()
    files = table(out / "index-files.csv")
    require([r["file"] for r in files] == names, "source coverage")
    counts = {name: 0 for name in names}
    sizes = {name: (data / name).stat().st_size for name in names}
    for row in table(out / "index-symbols.csv"):
        name = row["file"]
        counts[name] += 1
        start, span = int(row["offset"]), int(row["length"])
        require(0 <= start <= start + span <= sizes[name], f"invalid span in {name}")
    for row in files:
        require(counts[row["file"]] == int(row["owners"]), row["file"])
    require(sum(counts.values()) > 0, "empty symbol table")
    totals = {k: sum(int(r[k]) for r in files) for k in ("lex", "parse", "resolve", "lower")}
    return f"{len(files)} files, {sum(counts.values())} owners, diagnostics {totals}"


CHECKS = {f.__name__: f for f in (rollup, freight, relief, folio, catalog)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    actions = parser.add_subparsers(dest="action", required=True)
    generate = actions.add_parser("prepare")
    generate.add_argument("data", type=Path)
    generate.add_argument("--size", choices=SIZES, default="small")
    generate.add_argument("--seed", type=int, default=42)
    for operation in ("run", "verify"):
        cmd = actions.add_parser(operation)
        cmd.add_argument("data", type=Path)
        cmd.add_argument("out", type=Path)
        cmd.add_argument("--only", choices=CHECKS)
        if operation == "run":
            cmd.add_argument("--bin", type=Path, required=True)
    args = parser.parse_args()
    if args.action == "prepare":
        prepare(args.data, args.size, args.seed)
        return
    config = json.loads((args.data / "config.json").read_text())
    out = args.out.resolve()
    if args.action == "run":
        out.mkdir(parents=True, exist_ok=True)
    for name, argv in commands(config, out).items():
        if args.only and args.only != name:
            continue
        if args.action == "run":
            subprocess.run([args.bin.resolve() / name, *argv], cwd=args.data,
                           check=True, timeout=600)
        else:
            print(name, CHECKS[name](args.data, out, config))


if __name__ == "__main__":
    main()
