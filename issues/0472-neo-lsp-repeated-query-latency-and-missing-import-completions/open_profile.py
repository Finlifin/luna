"""Bucket CPU self samples for the first didOpen, including an interrupted run."""
import argparse
from collections import Counter
from pathlib import Path
import re
import subprocess

from samples import label


def summarize(title, rows):
    counts = Counter(sym for _, _, sym in rows)
    threads = len({tid for _, tid, _ in rows})
    sort_records = sum(n for sym, n in counts.items()
                       if sym.endswith(("<Dependee>", "<SortRoot>")))
    print(f"{title}  n={len(rows)} tids={threads} Dependee/SortRoot={sort_records}")
    for sym, n in counts.most_common(3):
        print(f"  {n:5} {sym}")


def report(trace, samples, seconds):
    data = trace.read_text().split("BEGIN textDocument/didOpen ", 1)
    if len(data) != 2:
        raise ValueError("missing didOpen marker")
    section, end, rest = data[1].partition("END textDocument/didOpen ")
    start = float(section.split()[0])
    stop = float(rest.split()[0]) if end else float("inf")
    rows = []
    output = subprocess.check_output(
        ["perf", "script", "-i", samples, "-F", "time,tid,ip,sym"], text=True)
    for line in output.splitlines():
        match = re.match(r"\s*(\d+)\s+([0-9.]+):\s+\S+\s+(\S+)", line)
        if match:
            tid, stamp, sym = match.groups()
            when = float(stamp)
            if start <= when < stop:
                rows.append((when - start, tid, label(sym)))
    if not rows:
        raise ValueError("no matching samples")
    if not end:
        print("incomplete didOpen, through last sample only")
    windows = {}
    for row in rows:
        bucket = int(row[0] // seconds) * seconds
        windows.setdefault(bucket, []).append(row)
    for begin, group in sorted(windows.items()):
        summarize(f"[{begin},{begin + seconds}) s", group)
    phases = re.findall(r"^  (?:project-read|resolve\+lex\+parse|hir|elab\+verify) +([0-9.]+) ms",
                        section, re.MULTILINE)
    if end and len(phases) == 4:
        # Cumulative phase time approximates the boundary, not a nested span.
        cutoff = sum(map(float, phases)) / 1000
        summarize(f"estimated tail from {cutoff:.3f} s", [r for r in rows if r[0] >= cutoff])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("trace", type=Path)
    parser.add_argument("samples", type=Path)
    parser.add_argument("--seconds", type=int, default=5)
    args = parser.parse_args()
    if args.seconds <= 0:
        parser.error("--seconds must be positive")
    report(args.trace, args.samples, args.seconds)
