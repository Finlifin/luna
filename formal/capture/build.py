"""Build a private, instrumented copy of Neo with the repository's stage zero."""
from pathlib import Path
import argparse
import shutil
import tempfile
import subprocess
import sys

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
NEO = ROOT / 'compiler-neo'


def replace(text, needle, replacement, count=1):
    if text.count(needle) != count:
        raise ValueError(f"Neo source changed at {needle!r}")
    return text.replace(needle, replacement)


def part(text, start, end, change):
    i = text.index(start)
    j = text.index(end, i)
    return text[:i] + change(text[i:j]) + text[j:]


def include(name):
    return '\n' + (HERE / (name + '.fl.inc')).read_text()


def emit(source, arch):
    start = '    let decl = u.key.decl.*;'
    source = replace(source, start,
                     f'    std.fmt.eprintln("NEO emit {{}} {arch}", item.flow.symbol.*.raw_u32());\n'
                     '    neo_flow(item.flow);\n' + start)
    for token, pad in [('        return Emission {', '        '), ('    Emission {', '    ')]:
        source = replace(source, token, pad + 'neo_product(out.product.ref);\n' + token)
    return source


def prepare(directory):
    packages = directory / 'packages'
    if not packages.exists():
        packages.symlink_to(ROOT / 'packages', target_is_directory=True)
    tree = directory / 'compiler-neo'
    shutil.copytree(NEO, tree, dirs_exist_ok=True,
                    ignore=shutil.ignore_patterns('target', 'tests', 'docs', '.lake', '__pycache__'))
    graph = tree / 'flow_ir/src/graph.fl'
    graph.write_text(replace(graph.read_text(), '    arg_types: Vec<?TypeId, .A = A, .allocator = allocator>,',
                             '    pub arg_types: Vec<?TypeId, .A = A, .allocator = allocator>,'))
    driver = tree / 'driver/src'
    lower = driver / 'native_pipeline_lower.fl'
    token = '        flows.push(low.graph);'
    lower.write_text(replace(lower.read_text(), token,
                             '        std.fmt.eprintln("NEO lower {} {}", sym.raw_u32(), fc.strings.get(sym).unwrap_or(""));\n'
                             '        neo_iir(u);\n        neo_flow(low.graph.ref);\n'
                             '        std.fmt.eprintln("NEO end");\n' + token)
                     + include('iir') + include('flow'))
    codegen = driver / 'native_pipeline_codegen.fl'
    text = codegen.read_text()
    for arch, name, after, end in [(0, 'x86', 'fn build_compiled_user_meta', 'struct Emission'),
                                   (1, 'aarch64', 'fn compile_leaf_tpde_aarch64', 'fn compile_aarch64_synth_unit')]:
        text = part(text, 'fn compile_flow_to_allocated_mach_' + name, after,
                    lambda body: mach_passes(body, arch))
        text = part(text, 'fn emit_user_' + name, end, lambda body: emit(body, arch))
    codegen.write_text(text + include('flow') + include('mach') + include('product'))
    return tree


def guarded(compiler, args, *, leaf=False, **kwargs):
    # Single-function recordings need much less RAM than the stage-zero build.
    # Reserve the entire leaf budget above the same runtime cutoff.
    rss, start = (2048, 8192) if leaf else (9216, 12288)
    subprocess.run([sys.executable, '-B', ROOT / 'development/luna_safe.py',
                    '--timeout', '1200', '--max-rss-mib', str(rss), '--min-avail-mib', str(start),
                    '--kill-avail-mib', '6144', '--luna-bin', compiler, '--', *args],
                   cwd=ROOT, check=True, stdin=subprocess.DEVNULL, **kwargs)


def mach_passes(source, arch):
    def point(phase, indent=4):
        pad = ' ' * indent
        return (pad + f'std.fmt.eprintln("NEO mach {phase}");\n' +
                pad + f'neo_mach(mfunc.ref, {arch}u8);\n')

    def before(anchor, phase):
        nonlocal source
        token = '\n    ' + anchor
        source = replace(source, token, '\n' + point(phase) + token[1:])

    before('let _cprop =', 'selected')
    if arch == 0:
        before('let _ = try_fold_byte_masks', 'propagateCopies')
        before('let _dce_pre =', 'foldMasks')
        before('let threaded =', 'dce')
        before('if threaded {', 'threadJoins')
        token = '        let _ = eliminate_dead_mach_insts(mfunc.ref);\n'
        source = replace(source, token, token + point('dce', 8))
        before('let _ = try_sink_frame_addresses', 'sinkGuards')
        before('mark_immediate_remats(', 'sinkFrame')
    else:
        before('let _dce_pre =', 'propagateCopies')
        before('aarch64_mark_immediate_remats(', 'dce')
    before('if profile_enables_pre_ra_sched(profile) {', 'rematerialize')
    token = '    }\n\n    let uarch' if arch else '    }\n\n    -- Both allocators'
    source = replace(source, token, point('preSchedule', 8) + token)
    for name in ['chordal', 'hybrid']:
        needle = '        if verify_ra {\n'
        idx = source.index(needle, source.index('let _ch =' if name == 'chordal' else 'let _hyb ='))
        source = source[:idx] + point(name, 8) + source[idx:]
    token = '            }\n        }\n    }'
    source = replace(source, token, '            }\n' + point('verify', 12) + token[14:], 2)
    token = '    }\n    let _dce_post'
    source = replace(source, token, point('postSchedule', 8) + token)
    before('if verify_ra {', 'elideMoves')
    token = '    }\n    mfunc\n}'
    return replace(source, token, point('verify', 8) + token)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('stage0', type=Path)
    parser.add_argument('directory', type=Path)
    parser.add_argument('--check', action='store_true')
    args = parser.parse_args()
    out = args.directory.resolve()
    out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=out, prefix="source-") as source:
        project = prepare(Path(source)) / 'luna'
        guarded(args.stage0.resolve(), ['check' if args.check else 'build', project,
            '--sysroot', ROOT / 'library', '--cache-dir', out / 'cache', '-j', '1',
            *([] if args.check else ['--opt-level', '0', '-o', out / 'luna'])])
