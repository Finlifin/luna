"""Capture one host leaf, its committed columns and the executable from the same run."""
from collections import deque
from pathlib import Path
import argparse
import re
import shutil
import tempfile

import flow
import iir
import mach
from build import ROOT, guarded

ARCHES = ('x86_64', 'aarch64')
PASSES = {tag: '.' + tag for tag in (
    'propagateCopies', 'foldMasks', 'dce', 'threadJoins', 'sinkGuards',
    'sinkFrame', 'rematerialize', 'preSchedule', 'verify', 'postSchedule', 'elideMoves')}
PASSES.update(chordal='.allocate .chordal', hybrid='.allocate (.hybrid true)')


def sections(trace):
    # Reject interleaving and premature EOF even in a different function.
    result = {}
    body = None
    for line in trace.splitlines():
        if not line.startswith('NEO '):
            continue
        words = line.split()[1:]
        if not words:
            raise ValueError('empty record')
        if words[0] in ('lower', 'emit'):
            if body is not None or len(words) != 3 or not re.fullmatch('[0-9]+', words[1]):
                raise ValueError(f'invalid header {words!r}')
            key = words[0], int(words[1])
            if key in result or key[1] >= 2**32:
                raise ValueError(f'duplicate or invalid key {key}')
            body = []
            result[key] = words[2], body
        elif body is None:
            raise ValueError('record outside a unit')
        elif words == ['end']:
            body = None
        else:
            body.append(words)
    if body is not None:
        raise ValueError('partial capture')
    return result


def column(rows, prefix):
    values = []
    while rows and rows[0][0].startswith(prefix + '.'):
        values.append(rows.popleft())
    if not values:
        raise ValueError(f'no {prefix} columns')
    return values


def chunks(image):
    runs = []
    for i in range(0, len(image), 256):
        data = image[i:i + 256]
        size, value = len(data), int.from_bytes(data, 'little')
        if not value and runs and not runs[-1][1]:
            size += runs.pop()[0]
        runs.append((size, value))
    return '[\n    ' + ',\n    '.join(f'({n}, {v:#x})' for n, v in runs) + ']'


def product(rows):
    if not rows or rows.popleft() != ['product', '1', '0']:
        raise ValueError('expected one section without relocations')
    if not rows or rows.popleft() != ['section', '0', str(len(rows))] or not rows:
        raise ValueError('missing or truncated section')
    values = []
    for row in rows:
        if len(row) != 2 or row[0] != 'byte' or not re.fullmatch('[0-9]{1,3}', row[1]):
            raise ValueError(f'invalid byte record {row!r}')
        values.append(int(row[1]))
    return bytes(values)


def render(trace, binary, symbol, arch, group=None, system="linux"):
    if not re.fullmatch('[a-zA-Z_][a-zA-Z_0-9]*', symbol):
        raise ValueError('expected a plain symbol name')
    records = sections(trace)
    selected = [k for k, (name, _) in records.items() if k[0] == 'lower' and name == symbol]
    if len(selected) != 1:
        raise ValueError('missing or ambiguous lower record')
    key, = selected
    lower = deque(records[key][1])
    unit = column(lower, 'i')
    before = flow.decode(column(lower, 'f'))
    if lower:
        raise ValueError('extra lowering data')
    target, rest = records.get(('emit', key[1]), (None, []))
    if target != str(ARCHES.index(arch)):
        raise ValueError('missing or wrong target emission')
    rows = deque(rest)
    after = flow.decode(column(rows, 'f'))
    changes = []
    images = {}
    while rows and rows[0][0] == 'mach':
        tag = rows.popleft()
        if len(tag) != 2:
            raise ValueError('invalid Mach stage')
        name = tag[1]
        if not changes and name != 'selected' or changes and name not in PASSES:
            raise ValueError(f'unknown Mach stage {name!r}')
        state = mach.decode(column(rows, 'm'))
        ref = images.setdefault(state, 'mach' + str(len(images)))
        changes.append((name, ref))
    text = product(rows)
    path = '.direct'
    if changes:
        pairs = ', '.join(f'({PASSES[p]}, {v})' for p, v in changes[1:])
        path = f'.mach {changes[0][1]} [{pairs}]'
    suffix = 'AMD64' if arch == 'x86_64' else 'ARM64'
    if group is not None:
        if not re.fullmatch('[A-Z][a-zA-Z0-9]*', group):
            raise ValueError('expected a namespace identifier')
        suffix = group + '.' + suffix
    ns = 'Flurry.Neo.Recorded.' + suffix
    decls = '\n\n'.join(f'def {ref} : Mach.Raw.MachFunc :=\n  {expr}' for expr, ref in images.items())
    if system == 'macos' and arch == 'aarch64':
        reader = 'MachORead'
        fetch = f'Hydrate.MachORead.fetch image "_{symbol}" code.length'
    elif system == 'linux':
        reader = 'ELFRead'
        fetch = f'Hydrate.ELFRead.fetch .{arch} image "{symbol}"'
    else:
        raise ValueError('unsupported readback target')
    return f'''import Flurry.Neo.Flow.Capture
import Flurry.Neo.Hydrate.{reader}
import Flurry.Neo.Pipeline.Capture

-- Generated from a single compiler invocation by formal/capture/record.py.
namespace {ns}

set_option maxRecDepth 8192
set_option maxHeartbeats 3000000

def raw : IIR.RawBody :=
  {iir.decode(unit)}

def source : IIR.IirUnit :=
  {iir.unit(unit)}

def lowered : Flow.Columns.Image :=
  {before}

def optimized : Flow.Columns.Image :=
  {after}

{decls}

def path : Pipeline.Capture.Path := {path}

def image : Hydrate.ELFRead.Image :=
  {chunks(binary)}

def code : Hydrate.Bytes := [{", ".join(hex(v) for v in text)}]

theorem fetched : {fetch} = some code := by decide

end {ns}
'''


def copy_sysroot(source, destination):
    # Never transfer project receipts. A receipt can skip the codegen hooks.
    for item in source.iterdir():
        if item.name.endswith(('.up.flimg', '.up.flres', '.sysroot.flst')) and item.is_file():
            shutil.copyfile(item, destination / item.name)


def record(compiler, source, symbol, arch, backend, level, group=None, sysroot_cache=None,
           system="linux", *, collect_sysroot=None):
    (ROOT / 'formal/.lake').mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="neo-record-", dir=ROOT / 'formal/.lake') as tmp:
        # Project receipts can bypass the instrumented code generator.
        # Seed only sysroot data and never write into the supplied directory.
        cache = Path(tmp) / 'cache'
        cache.mkdir()
        if sysroot_cache is not None:
            copy_sysroot(sysroot_cache, cache)
        dest = Path(tmp) / f'{system}-{backend}-{level}'
        log = Path(tmp) / 'trace'
        with log.open('wb') as stream:
            try:
                guarded(compiler, ['build', source, '-Z', f'backend={backend}', '-O', str(level),
                        '-j', '1', '--target', arch + '-' + system, '--sysroot', ROOT / 'library',
                        '--cache-dir', cache, '-o', dest], leaf=True, stderr=stream)
            finally:
                import sys
                for line in log.read_text().splitlines():
                    if not line.startswith('NEO '):
                        print(line, file=sys.stderr)
        result = render(log.read_text(), dest.read_bytes(), symbol, arch, group, system)
        if collect_sysroot is not None:
            copy_sysroot(cache, collect_sysroot)
        return result


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('compiler', type=Path)
    parser.add_argument('source', type=Path)
    parser.add_argument('symbol')
    parser.add_argument('arch', choices=ARCHES)
    parser.add_argument('--system', choices=('linux', 'macos'), default='linux')
    parser.add_argument('--backend', choices=('max-opt', 'tpde'), default='max-opt')
    parser.add_argument('-O', type=int, choices=range(4), default=1)
    parser.add_argument('--sysroot-cache', type=Path)
    parser.add_argument('--group', help='optional Lean namespace for a second capture')
    args = parser.parse_args()
    print(record(args.compiler.resolve(), args.source.resolve(), args.symbol,
                 args.arch, args.backend, args.O,
                 args.group, args.sysroot_cache, args.system), end='')
