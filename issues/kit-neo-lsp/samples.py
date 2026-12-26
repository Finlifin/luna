"""Attribute Linux perf self samples to completed Neo LSP requests."""
import argparse
from collections import Counter
from pathlib import Path
import re
import subprocess


def label(symbol):
    # Group generic instantiations by declaration, skipping suffix hashes.
    if not symbol.startswith("_FL3"):
        return symbol
    result = []
    offset = 4
    while match := re.search(r"([PMINLT])(\d+)_", symbol[offset:]):
        offset += match.end()
        end = offset + int(match.group(2))
        result.append(symbol[offset:end])
        if match.group(1) == "N":
            arg = re.match(r"G\d+_tdP\d+_\w+?N\d+_(\w+?)G\d+_", symbol[end:])
            return ".".join(result) + (f"<{arg[1]}>" if arg else "")
        offset = end
    return symbol


def report(trace, samples):
    ranges = []
    for line in trace.read_text().splitlines():
        if line.startswith("BEGIN "):
            _, name, start = line.split()
        elif line.startswith("END "):
            _, method, stop = line.split()
            assert method == name
            ranges.append((name, float(start), float(stop), Counter()))
    output = subprocess.check_output(
        ["perf", "script", "-i", samples, "-F", "time,ip,sym"], text=True)
    for row in output.splitlines():
        match = re.match(r"\s*([0-9.]+):\s+\S+\s+(\S+)", row)
        if match:
            when = float(match.group(1))
            for name, begin, end, counts in ranges:
                if begin <= when < end:
                    counts[label(match.group(2))] += 1
                    break
    if not any(counts for _, _, _, counts in ranges):
        raise ValueError("no matching samples, check the clock and the trace")
    for name, begin, end, counts in ranges:
        if counts:
            total = sum(counts.values())
            print(f"{name} {end-begin:.3f}s {total} samples")
            for key, n in counts.most_common(12):
                print(f"  {n/total:6.2%}  {key}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("trace", type=Path)
    parser.add_argument("samples", type=Path)
    args = parser.parse_args()
    report(args.trace, args.samples)
