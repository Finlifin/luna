#!/usr/bin/env python3
"""Exercise the real Linux editor. See STRESS.md for workloads and metrics."""

import argparse
from contextlib import contextmanager
from dataclasses import asdict, dataclass
import hashlib
import json
import math
import os
from pathlib import Path
import pty
import resource
import select
import signal
import subprocess
import sys
import tempfile
import termios
import time

from accept import COPPER, environment

MIB = 1 << 20
CSI = b'\033['


@dataclass(frozen=True)
class Scale:
    lines: int
    long_line: int
    revisions: int
    moves: int
    files: int
    resizes: int
    keystrokes: int
    paste_rows: int


SCALES = {
    'smoke': Scale(50_000, 32_768, 128, 512, 512, 32, 1024, 2048),
    'regular': Scale(200_000, 262_144, 1024, 2048, 4096, 128, 8192, 16384),
    'soak': Scale(700_000, 1_048_576, 4096, 8192, 16384, 512, 32768, 65536),
}


def digest(data):
    return hashlib.sha256(data).hexdigest()


def require(condition, reason):
    if not condition:
        raise AssertionError(reason)


def check_file(path, expected):
    got = path.read_bytes()
    if got != expected:
        index = next((i for i, (a, b) in enumerate(zip(got, expected)) if a != b),
                     min(len(got), len(expected)))
        raise AssertionError(f'{path.name} offset {index}, '
                             f'expected {len(expected)} B {expected[index:index+32]!r}, '
                             f'got {len(got)} B {got[index:index+32]!r}')
    return digest(got)


def headroom():
    data = Path('/proc/meminfo').read_text().splitlines()
    mem = {line.split(':')[0]: int(line.split()[1]) for line in data
           if line.startswith(('MemTotal:', 'MemAvailable:'))}
    if mem['MemAvailable'] * 10 < mem['MemTotal']:
        raise RuntimeError('less than 10% system memory available')


def limits():
    # Guard the editor even if it stops responding to termination signals.
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    cap = options.memory_mib * MIB
    resource.setrlimit(resource.RLIMIT_AS, (cap, cap))


class Process:
    """Simultaneously drain PTY output and pump input under a single deadline."""

    def __init__(self, child, master, stats):
        self.child = child
        self.master = master
        self.stats = stats
        self.pending = bytearray()
        self.queued = 0
        self.output = 0
        self.start = time.monotonic()
        self.probe_at = self.start
        self.pidfd = None

    def reap(self, blocking=False):
        if self.child.returncode is not None:
            return True
        pid, status, usage = os.wait4(self.child.pid, 0 if blocking else os.WNOHANG)
        if not pid:
            return False
        self.child.returncode = os.waitstatus_to_exitcode(status)
        self.stats.update(rc=self.child.returncode, wall_s=round(time.monotonic() - self.start, 4),
                          cpu_s=round(usage.ru_utime + usage.ru_stime, 4),
                          rss_kib=usage.ru_maxrss, tty_bytes=self.output, queued_bytes=self.queued)
        return True

    def close(self):
        try:
            if not self.reap():
                try:
                    os.killpg(self.child.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                self.reap(blocking=True)
        finally:
            if self.pidfd is not None:
                os.close(self.pidfd)

    def pump(self, data=b''):
        now = time.monotonic()
        remain = options.timeout - (now - self.start)
        if remain <= 0:
            raise TimeoutError(f'time limit {options.timeout}s')
        if now >= self.probe_at:
            headroom()
            self.probe_at = now + 0.2
        read = [self.pidfd]
        if self.master is not None:
            read.append(self.master)
        ready, writable, _ = select.select(read, [self.master] if data else [], [], min(remain, 0.2))
        if self.master in ready:
            chunk = os.read(self.master, 65536)
            self.output += len(chunk)
            self.pending.extend(chunk)
            # Retain boundaries across reads without accumulating entire screens.
            if len(self.pending) > 256 * 1024:
                del self.pending[:128 * 1024]
        elif self.pidfd in ready:
            self.reap(blocking=True)
        if writable and self.child.returncode is None:
            count = os.write(self.master, data[:4096])
            self.queued += count
            return count
        return 0

    def send(self, data):
        self.pending.clear()
        buf = memoryview(data)
        while buf:
            require(self.child.returncode is None, 'unexpected exit during PTY write')
            buf = buf[self.pump(buf):]

    def expect(self, token):
        while token not in self.pending:
            require(self.child.returncode is None, f'editor exited before {token!r}')
            try:
                self.pump()
            except TimeoutError as exc:
                raise TimeoutError(f'{exc} waiting for {token!r}, tail {self.pending[-120:]!r}') from exc
        del self.pending[:self.pending.index(token) + len(token)]

    def finish(self):
        while self.child.returncode is None:
            self.pump()
        require(self.child.returncode == 0, f'editor exited {self.child.returncode}')


@contextmanager
def launch(work, stats, args, tty=False):
    headroom()
    master = slave = None
    if tty:
        master, slave = pty.openpty()
        os.set_blocking(master, False)
        termios.tcsetwinsize(slave, (24, 80))
        saved = termios.tcgetattr(slave)
    try:
        with tempfile.TemporaryFile(dir=work.parent) as log:
            cmd = [options.bin, '-q', '--workspace', work, *args]
            child = subprocess.Popen(cmd, cwd=work, env=environment(work.parent),
                                     stdin=slave if tty else subprocess.DEVNULL,
                                     stdout=slave if tty else log, stderr=log,
                                     preexec_fn=limits, start_new_session=True)
            run = Process(child, master, stats)
            try:
                run.pidfd = os.pidfd_open(child.pid)
                if tty:
                    run.expect(CSI + b'?1049h')
                    run.expect(CSI + b'?2004h')
                    run.expect(CSI + b'24;1H')
                yield run
                if tty:
                    run.expect(CSI + b'?2004l')
                    run.expect(CSI + b'?1049l')
                run.finish()
                if tty:
                    require(termios.tcgetattr(slave) == saved, 'termios was not restored')
            except BaseException:
                log.seek(max(0, log.tell() - 300))
                stats['tail'] = log.read(300).decode(errors='replace')
                raise
            finally:
                run.close()
    finally:
        if tty:
            os.close(master)
            os.close(slave)


def replay(work, stats, path, keys, marker):
    dump = work.parent / 'frame'
    stats.update(input_bytes=path.stat().st_size, key_notation_bytes=len(keys.encode()))
    args = ['--headless', '--cols', '72', '--rows', '10', '--dump-frame', dump, '--keys', keys, path]
    with launch(work, stats, args):
        pass
    frame = dump.read_text(encoding='utf-8')
    require(len(frame.splitlines()) == 10 and marker in frame and '\033' not in frame,
            f'bad final screen, expected {marker!r} in {frame[:800]!r}')


def large(w, s, n):
    path = w / 'large.txt'
    row = 'row contents 铜 λ text here.........0123456789\n'.encode()
    path.write_bytes(row * n.lines)
    replay(w, s, path, 'G0iEND<Escape>:w<Return>', 'ENDrow')
    s['sha256'] = check_file(path, row * (n.lines - 1) + b'END' + row)


def long_line(w, s, n):
    path = w / 'long.txt'
    unit = '铜abλ'.encode()
    path.write_bytes(unit * n.long_line + b'\n')
    replay(w, s, path, 'AEND<Escape>:w<Return>', 'END')
    s['sha256'] = check_file(path, unit * n.long_line + b'END\n')


def history(w, s, n):
    path = w / 'branch.txt'
    path.write_bytes(b'seed\n')
    edits = [f'{i:05}' for i in range(n.revisions)]
    keys = ''.join(f'o{entry}<Escape>' for entry in edits)
    keys += ':w<Return>' + 'u' * (len(edits) // 2) + '<C-r>' * (len(edits) // 4)
    keys += 'oBranch<Escape>u<C-r>:w<Return>'
    result = '\n'.join(['seed', *edits[:3 * len(edits) // 4], 'Branch', ''])
    replay(w, s, path, keys, 'Branch')
    s['sha256'] = check_file(path, result.encode())


def redraw(w, s, n):
    path = w / 'still.txt'
    path.write_bytes(b'seed\n')
    replay(w, s, path, 'lh' * n.moves + 'll', 'Ln 1, Col 3')
    s['sha256'] = check_file(path, b'seed\n')


def picker(w, s, n):
    # Many decoys share the key prefix. Open via Orderless, then live grep
    # a distinct file, save an edit and ensure the first buffer survived.
    for i in range(n.files):
        folder = w / f'd{i // 128:04}'
        if i % 128 == 0:
            folder.mkdir()
        (folder / f'copper{i:06}.txt').write_text(f'token{i:06} report\n')
    last = folder / 'copperzircon.txt'
    last.write_bytes(b'zircon\n')
    target = folder / 'copperzzzz.txt'
    target.write_bytes(b'heading\nuniquepayload\n')
    keys = '<Space>sfzircon<Space>copper<Return>Ihit<Escape>:w<Return>'
    keys += '<Space>sguniquepayload<Return>Igot<Escape>:w<Return>'
    initial = w / 'start.txt'
    initial.write_bytes(b'untouched\n')
    replay(w, s, initial, keys, 'gotuniquepayload')
    check_file(initial, b'untouched\n')
    check_file(last, b'hitzircon\n')
    s['sha256'] = check_file(target, b'heading\ngotuniquepayload\n')


def resize(w, s, n):
    path = w / 'resize.txt'
    path.write_bytes(b'seed\n')
    latencies = []
    with launch(w, s, [path], tty=True) as p:
        for i in range(n.resizes):
            h, width = ((8, 30), (53, 165), (3, 10), (24, 80))[i % 4]
            begin = time.monotonic()
            p.pending.clear()
            termios.tcsetwinsize(p.master, (h, width))
            os.kill(p.child.pid, signal.SIGWINCH)
            p.expect(CSI + b'2J')
            p.expect(CSI + f'{h};1H'.encode())
            latencies.append(1000 * (time.monotonic() - begin))
        p.send(b'x:wq\r')
    s['sha256'] = check_file(path, b'eed\n')
    s['p95_resize_ms'] = round(sorted(latencies)[math.ceil(.95 * len(latencies)) - 1], 2)


def storm(w, s, n):
    path = w / 'burst.txt'
    path.write_bytes(b'seed\n')
    # Number both tap blocks and pasted rows so a dropped/reordered chunk
    # cannot silently pass by cancelling an equal number of deletions.
    tags = [f'{i:03}|'.encode() for i in range(n.keystrokes // 64)]
    taps = b''.join(b'x\x7f' * 64 + tag for tag in tags)
    data = ''.join(f'铜λ🌋:q! {i:04x}\n' for i in range(n.paste_rows)).encode()
    payload = taps + b'\033[200~' + data + b'\033[201~' + b'DONE'
    s.update(typed_bytes=len(payload), paste_bytes=len(data))
    with launch(w, s, [path], tty=True) as p:
        p.send(b'i')
        p.expect(b'INSERT')
        p.send(payload)
        p.expect(b'DONE')
        p.send(b'\033')
        p.expect(b'NORMAL')
        p.send(b':wq\r')
    s['sha256'] = check_file(path, b''.join(tags) + data + b'DONEseed\n')


CASES = {fn.__name__: fn for fn in (large, long_line, history, redraw, picker, resize, storm)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bin', type=Path, default=COPPER)
    parser.add_argument('--scale', choices=SCALES, default='smoke')
    parser.add_argument('--case', action='append', choices=CASES)
    parser.add_argument('--repeat', type=int, choices=range(1, 11), default=1)
    parser.add_argument('--timeout', type=int, default=45)
    parser.add_argument('--memory-mib', type=int, default=768)
    global options
    options = parser.parse_args()
    options.bin = options.bin.resolve(strict=True)
    if not 1 <= options.timeout <= 600 or not 64 <= options.memory_mib <= 2048:
        parser.error('specify timeout 1..600, memory 64..2048 MiB')
    scale = SCALES[options.scale]
    print(json.dumps(dict(binary=str(options.bin), sha256=digest(options.bin.read_bytes()),
                          scale=options.scale, workload=asdict(scale), timeout_s=options.timeout,
                          memory_mib=options.memory_mib)), flush=True)
    failed = 0
    for iteration in range(options.repeat):
        for name in options.case or CASES:
            stats = dict(case=name, run=iteration + 1)
            try:
                headroom()
                with tempfile.TemporaryDirectory(prefix='copper-stress-') as home:
                    work = Path(home).resolve() / 'work'
                    work.mkdir()
                    CASES[name](work, stats, scale)
            except (OSError, AssertionError, RuntimeError, UnicodeError, subprocess.SubprocessError) as error:
                stats['error'] = str(error)[:800]
                failed += 1
            print(json.dumps(stats, ensure_ascii=False), flush=True)
    return int(bool(failed))


if __name__ == '__main__':
    # A timeout wrapper may signal the Python runner alone. Unwind launch()
    # so its detached editor is still killed and reaped in that case.
    signal.signal(signal.SIGTERM, lambda sig, frame: sys.exit(128 + sig))
    sys.exit(main())
