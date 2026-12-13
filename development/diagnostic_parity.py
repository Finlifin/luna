#!/usr/bin/env python3
"""Compare public Flurry diagnostic output byte for byte with Luna's Ariadne.

Use an existing Luna binary and its Cargo dependency cache. No network, Cargo
invocation, golden file updates or writes to either package are needed.
"""

import argparse
from dataclasses import dataclass
import difflib
import json
import os
from pathlib import Path
import random
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]


@dataclass(frozen=True)
class Case:
    text: str
    spans: list
    # None exercises Unicode offsets. The other cases vary the arrow routing.
    layout: tuple | None = None
    byte: bool = False
    compact: bool = False


def cases():
    text = ("function outer(arg) {\n    if cond {\n        x = bad_call(arg);\n"
            "        y = x + 4;\n    }\n    other();\n    return y;\n}\n")
    spans = [
        [(0, 117), (10, 61), (26, 87), (44, 75), (48, 56), (57, 60), (102, 111)],
        [(0, 22), (0, 62), (22, 23), (32, 59), (26, 50), (40, 51), (41, 44), (55, 101)],
        [(5, 13), (1, 6), (0, 10), (4, 5), (0, 12), (4, 4), (18, 18)],
        [(0, 22), (24, 27), (24, 48), (79, 110), (54, 62), (98, 111)],
        [(0, 1), (0, 1), (0, 21), (1, 20), (2, 34), (3, 82), (4, 114), (5, 116)],
        [(3, 4), (38, 38), (90, 94), (102, 108)],
    ]
    rng = random.Random(321)
    for _ in range(24):
        spans.append([sorted(rng.choices(range(len(text) + 1), k=2))
                      for _ in range(rng.randint(1, 10))])
    for labels in spans:
        for layout in [('unicode', 'middle', True, False, True, True),
                       ('ascii', 'start', False, False, False, True),
                       ('unicode', 'end', True, True, True, False),
                       ('ascii', 'middle', False, True, True, True),
                       ('unicode', 'start', True, False, True, False)]:
            yield Case(text, labels, layout)

    rng = random.Random(2136)
    for text in ['', 'ab', 'ab\n', '\r\n', '🧱\t水 🌟\n    é\r\nλ = fun 👌\n',
                 'ab\tcd\ncd\tfg\n', '', '\n' * 3, 'this\t\tis\tmy\ttext\n\thello\nend',
                 '🌟开心Óxy\nZ😀水\t. end\n', 'one\n   two\n three \n', 'a\n' * 15] * 2:
        for compact in (False, True):
            for byte in (False, True):
                labels = [sorted(rng.choices(range(len(text) + 1), k=2))
                          for _ in range(rng.randint(1, 6))]
                yield Case(text, labels, byte=byte, compact=compact)


def render_case(case, number, color):
    def offset(i):
        return len(case.text[:i].encode()) if case.byte else i

    options = {'compact': case.compact}
    if case.layout:
        charset, attach, gap, compact, underline, arrows = case.layout
        options.update(char_set=charset, label_attach=attach, cross_gap=gap,
                       compact=compact, underlines=underline, multiline_arrows=arrows)
    else:
        options.update(index_type='byte' if case.byte else 'char', tab_width=3)

    rc = 'Config::default().with_color(' + str(color).lower() + ')'
    fc = ['.color = .always' if color else '.color = .never']
    for name, value in options.items():
        if isinstance(value, str):
            rv = ''.join(word.title() for word in name.split('_')) + '::' + value.title()
            fv = '.scalar' if value == 'char' else '.' + value
        else:
            rv = fv = str(value).lower()
        rc += f'.with_{name}({rv})'
        fc.append(f'.{name} = {fv}')

    text = json.dumps(case.text, ensure_ascii=False)
    start = 1 if case.layout else offset(case.spans[0][0])
    rk, fk = ('Error', 'failure') if case.layout else ('Warning', 'warning')
    rust = [f'println!("===={number}");',
            f'Report::build(ReportKind::{rk}, ("input.fl", {start}..{start}))',
            f'.with_config({rc}).with_message("test").with_code(7)']
    fl = [f'fn sample_{number}() {{', 'var map = SourceMap<>.new();',
          f'let file = map.add("input.fl", {text});', 'let labels = [']
    for i, (a, b) in enumerate(case.spans):
        lo, hi = offset(a), offset(b)
        order = [0, 0, 0, -1, 1, 0, 0, 2, 1, -2][i] if case.layout else 0
        priority = [2, 1, 0][i % 3] if case.layout else 0
        colors = ['red', 'blue', 'yellow'] if case.layout else ['green', 'blue', 'yellow', 'red']
        ink = colors[i % len(colors)]
        message = case.layout or i % 3 != 2
        rm = f'.with_message("L{i}")' if message else ''
        fm = f'message: "L{i}",' if message else ''
        rust.append(f'.with_label(Label::new(("input.fl", {lo}..{hi}))'
                    f'.with_order({order}).with_priority({priority}).with_color(Color::{ink.title()}){rm})')
        fl.append(f'Label {{ file: file, start: {lo}usize, end: {hi}usize, '
                  f'order: {order}i32, priority: {priority}i32, color: .{ink}, {fm} }},')
    rust.append(f'.finish().write_for_stdout(("input.fl", Source::from({text})), std::io::stdout()).unwrap();')
    fl.extend(['];', f'println("===={number}")! {{ _ => std.process.abort() }}',
               f'let report = Report {{ kind: .{fk}, code: Code.number(7usize), message: "test",',
               f'primary: Location {{ file: file, offset: {start}usize }}, labels: labels.as_slice(),',
               f'config: Config.new({", ".join(fc)}) }}',
               'report.print(map.ref)! { _ => std.process.abort() }', '}'])
    return '\n'.join(rust), '\n'.join(fl)


def multifile(number, color, custom, compact):
    rk = 'Custom("Check", Color::Cyan)' if custom else 'Advice'
    fk = '.custom("Check", .cyan)' if custom else '.advice'
    compact = str(compact).lower()
    rust = f"""
    println!("===={number}");
    Report::build(ReportKind::{rk}, ("main.fl", 4..7))
        .with_config(Config::default().with_color({str(color).lower()}).with_compact({compact}))
        .with_code("W3").with_message("shadowed name")
        .with_label(Label::new(("main.fl", 4..7)).with_message("new").with_color(Color::Red))
        .with_label(Label::new(("库.fl", 4..7)).with_message("old").with_color(Color::Blue))
        .with_label(Label::new(("main.fl", 10..11)).with_message("value"))
        .with_help("rename it").with_help("or remove it")
        .with_note("first\\nsecond").with_note("third")
        .finish().write_for_stdout(sources([("main.fl", "let foo = 2"), ("库.fl", "let foo = 1")]),
                                   std::io::stdout()).unwrap();
    """
    flurry = f"""
    fn sample_{number}() {{
        println("===={number}")! {{ _ => std.process.abort() }}
        var map = SourceMap<>.new();
        let a = map.add("main.fl", "let foo = 2");
        let b = map.add("库.fl", "let foo = 1");
        let labels = [
            Label {{ file: a, start: 4usize, end: 7usize, message: "new", color: .red }},
            Label {{ file: b, start: 4usize, end: 7usize, message: "old", color: .blue }},
            Label {{ file: a, start: 10usize, end: 11usize, message: "value" }},
        ];
        let help = ["rename it", "or remove it"];
        let notes = ["first\\nsecond", "third"];
        let report = Report {{
            kind: {fk}, code: Code.text("W3"), message: "shadowed name",
            primary: Location {{ file: a, offset: 4usize }}, labels: labels.as_slice(),
            help: help.as_slice(), notes: notes.as_slice(),
            config: Config.new(.compact = {compact}, .color = .always, .palette = {str(color).lower()}),
        }}
        report.print(map.ref)! {{ _ => std.process.abort() }}
    }}
    """
    return rust, flurry


def rust_flags(cache):
    # Cargo uses either a shared deps directory or per-crate build outputs.
    for lib in sorted(cache.rglob('libariadne-*.rlib'), key=lambda p: p.stat().st_mtime, reverse=True):
        dep = lib.with_name(lib.stem[3:] + '.d')
        if not dep.exists() or 'ariadne-0.5.1/' not in dep.read_text():
            continue
        dirs = ([lib.parent] if lib.parent.name != 'out'
                else sorted(lib.parents[3].glob('*/*/out')))
        return ['--extern', f'ariadne={lib}', *(f'-Ldependency={d}' for d in dirs)]
    raise SystemExit('No cached Ariadne 0.5.1 rlib found. Pass --cache pointing at the Cargo target.')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--luna', type=Path, default=ROOT / 'target/release/luna')
    parser.add_argument('--cache', type=Path, default=ROOT / 'target/cargo')
    args = parser.parse_args()
    flags = rust_flags(args.cache.resolve())
    env = dict(os.environ, CLICOLOR_FORCE='1')
    env.pop('NO_COLOR', None)
    env.pop('CLICOLOR', None)
    (ROOT / 'tmp').mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='report-', dir=ROOT / 'tmp') as directory:
        work = Path(directory)
        (work / 'src').mkdir()
        (work / 'package.fl').write_text("""pub const PACKAGE = {
    namespace: "lang.flurry.packages",
    name: "report_test",
    version: "0.1.0",
    entry: "src/lib.fl",
    implicit_prelude: false,
    dependencies: {
        std: { namespace: "lang.flurry" },
        diagnostic: { path: "../../packages/diagnostic" },
    },
}
""")
        samples = list(cases())
        for color in (False, True):
            pairs = [render_case(c, i, color) for i, c in enumerate(samples)]
            for custom in (False, True):
                for compact in (False, True):
                    pairs.append(multifile(len(pairs), color, custom, compact))
            rs, fl = zip(*pairs)
            (work / 'oracle.rs').write_text('use ariadne::*;\nfn main(){\n' + '\n'.join(rs) + '\n}\n')
            calls = '\n'.join(f'    sample_{i}();' for i in range(len(pairs)))
            (work / 'src/lib.fl').write_text(
                'use std.prelude.*;\nuse diagnostic.{SourceMap, Label, Report, Config, Code, Location}\n'
                + '\n'.join(fl) + '\npub fn main() {\n' + calls + '\n}\n')
            subprocess.run(['rustc', '--edition=2021', *flags, work / 'oracle.rs', '-o', work / 'oracle'],
                           check=True, timeout=90)
            expected = subprocess.check_output([work / 'oracle'], env=env, timeout=20)
            if color and b"\x1b[" not in expected:
                raise SystemExit('Rust color selection is unavailable in this environment')
            actual = subprocess.check_output([args.luna, 'run', work, '--sysroot', ROOT / 'library',
                                              '-j', '2', '--cache-dir', work / 'cache'], env=env, timeout=120)
            if expected != actual:
                diff = difflib.unified_diff(expected.decode().splitlines(True), actual.decode().splitlines(True),
                                            'ariadne', 'diagnostic')
                raise SystemExit(''.join(diff)[:5000])
            print(f'{len(pairs)} matching reports, color={color}')


if __name__ == '__main__':
    main()
