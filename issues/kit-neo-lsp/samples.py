"""Attribute Linux perf self samples to completed Neo LSP requests."""
import argparse
from bisect import bisect_right
from collections import Counter
from dataclasses import dataclass, field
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


@dataclass
class Span:
    name: str
    start: float
    stop: float
    counts: Counter = field(default_factory=Counter)
    threads: set = field(default_factory=set)
    stages: list = field(default_factory=list)

    def record(self, tid, symbol):
        self.counts[symbol] += 1
        self.threads.add(tid)

    def show(self, prefix=""):
        total = sum(self.counts.values())
        print(f"{prefix}{self.name} {self.stop-self.start:.3f}s {total} samples, "
              f"{len(self.threads)} threads")
        for symbol, n in self.counts.most_common(12):
            print(f"{prefix}  {n/total:6.2%}  {symbol}")


def intervals(lines):
    requests = []
    request = None
    active = None
    for line in lines:
        if line.startswith("BEGIN "):
            _, name, start = line.split()
            if request or (requests and requests[-1].stop > float(start)):
                raise ValueError(f"overlapping request boundary: {line}")
            request = Span(name, float(start), float("inf"))
        elif line.startswith("END "):
            _, method, stop = line.split()
            if not request or method != request.name or float(stop) < request.start:
                raise ValueError(f"unmatched request boundary: {line}")
            request.stop = float(stop)
            # Ignore incomplete stages on cancellation or frontend errors.
            request.stages = [stage for stage in request.stages
                              if request.start <= stage.start <= stage.stop <= request.stop]
            requests.append(request)
            request = None
            active = None
        elif request and line.startswith("[analysis] "):
            mark = re.search(r"stage=(\w+).*monotonic_us=(\d+)", line)
            if not mark:
                continue
            stage, stamp = mark.groups()
            now = int(stamp) / 1_000_000
            if active:
                if now < active[1]:
                    raise ValueError("non-monotonic analysis trace")
                request.stages.append(Span(*active, now))
            active = None if stage in ("finished", "returned") else (stage, now)
    return requests


def bucket(starts, intervals, timestamp):
    index = bisect_right(starts, timestamp) - 1
    if index >= 0 and timestamp < intervals[index].stop:
        return index
    return None


def report(trace, samples, *, stages=False):
    requests = intervals(trace.read_text().splitlines())
    phases = [phase for request in requests for phase in request.stages]
    if stages and not phases:
        raise ValueError("missing stage timestamps, use LUNA_TIMINGS=1 with a current Neo build")
    starts = [request.start for request in requests]
    phase_starts = [phase.start for phase in phases]
    output = subprocess.check_output(
        ["perf", "script", "-i", samples, "-F", "time,tid,ip,sym"], text=True)
    for row in output.splitlines():
        match = re.match(r"\s*(\d+)\s+([0-9.]+):\s+\S+\s+(\S+)", row)
        if not match:
            continue
        tid, stamp, raw = match.groups()
        when = float(stamp)
        index = bucket(starts, requests, when)
        if index is None:
            continue
        symbol = label(raw)
        requests[index].record(tid, symbol)
        if stages:
            phase = bucket(phase_starts, phases, when)
            if phase is not None:
                phases[phase].record(tid, symbol)
    if not any(request.counts for request in requests):
        raise ValueError("no matching samples, check the clock and the trace")
    for request in requests:
        if not request.counts:
            continue
        request.show()
        if stages and request.stages:
            remaining = sum(request.counts.values())
            for phase in request.stages:
                phase.show("  ")
                remaining -= sum(phase.counts.values())
            print(f"  outside recorded stages: {remaining} samples")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("trace", type=Path)
    parser.add_argument("samples", type=Path)
    parser.add_argument("--stages", action="store_true",
                        help="also report monotonic analysis intervals from LUNA_TIMINGS=1")
    args = parser.parse_args()
    try:
        report(args.trace, args.samples, stages=args.stages)
    except ValueError as error:
        parser.error(str(error))
