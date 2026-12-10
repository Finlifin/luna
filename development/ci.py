#!/usr/bin/env python3
"""Tiered CI regression gates for Flurry / Luna (smoke, library, full)."""
import argparse
import json
import math
from pathlib import Path
import sys
import tempfile

from process_tools import ROOT, run, save_summary

TIERS = ('smoke', 'library', 'full')

DEV_UNIT_TESTS = (
    'test_build_host_driver.py',
    'test_ci.py',
    'test_commit.py',
    'test_comptime_bench.py',
    'test_host_examples.py',
    'test_library_check.py',
    'test_process_tools.py',
    'test_rebase.py',
    'test_run_host.py',
    'test_summary_evidence.py',
)

FULL_COMPILER_UNIT_CRATES = (
    'ast',
    'parse',
    'resolve',
    'hir',
    'ast_lowering',
    'semantic_pool',
    'body_ir',
    'fcu',
    'comptime_vm',
    'fcu_ptc',
    'fcu_tyres',
    'fcu_verify',
    'fcu_elab',
    'fcu_iir',
    'anar',
)


def build_gate_commands(tier, *, release=False, luna_bin=None, strict_ecosystem=False, timeout=300):
    """Build ordered `(label, command)` gates for the selected CI tier."""
    cargo = [sys.executable, '-B', str(ROOT / 'development/cargo.py')]
    rel = ['--release'] if release else []

    def cargo_test(*extra):
        return [*cargo, 'test', *rel, *extra]

    gates = []
    if tier in ('smoke', 'full'):
        gates.extend([
            ('dev-python-tests', [
                sys.executable, '-B', '-m', 'unittest',
                *[str(ROOT / 'development' / name) for name in DEV_UNIT_TESTS],
            ]),
            ('sysroot-e2e', cargo_test('-p', 'luna', '--test', 'fcu_sysroot_e2e')),
            ('anar-tests', cargo_test('-p', 'anar')),
            ('fcu-elab-lib-tests', cargo_test('-p', 'fcu_elab', '--lib')),
        ])

    if tier in ('library', 'full'):
        lib_cmd = [
            sys.executable, '-B', str(ROOT / 'development/library_check.py'),
            '--timeout', str(timeout),
        ]
        if release:
            lib_cmd.append('--release')
        if luna_bin is not None:
            lib_cmd.extend(['--luna-bin', str(luna_bin)])
        if strict_ecosystem:
            lib_cmd.append('--strict-ecosystem')
        gates.append(('library-check', lib_cmd))

    if tier == 'full':
        for crate in FULL_COMPILER_UNIT_CRATES:
            if crate in ('anar', 'fcu_elab'):
                continue
            gates.append((f'crate-{crate}', cargo_test('-p', crate, '--lib')))

    return gates


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--tier', choices=TIERS, default='smoke',
                        help='CI gate tier to execute (default: smoke)')
    parser.add_argument('--timeout', type=float, default=600,
                        help='deadline for each gate in seconds')
    parser.add_argument('--release', action='store_true',
                        help='build and test using Cargo release profile')
    parser.add_argument('--luna-bin', type=Path, default=None,
                        help='path to a pre-built luna executable passed to library_check.py')
    parser.add_argument('--strict-ecosystem', action='store_true',
                        help='require all 27 ecosystem/* packages to pass in library/full tiers')
    args = parser.parse_args()
    if not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error('--timeout must be positive and finite')

    directory = Path(tempfile.mkdtemp(prefix=f'luna-ci-{args.tier}-'))
    gates = build_gate_commands(
        args.tier,
        release=args.release,
        luna_bin=args.luna_bin,
        strict_ecosystem=args.strict_ecosystem,
        timeout=args.timeout,
    )
    outcomes = []
    summary = {'tier': args.tier, 'passed': False, 'gates': outcomes}
    for label, command in gates:
        gate_env = {'PYTHONPATH': str(ROOT / 'development')} if label == 'dev-python-tests' else None
        code, evidence = run(
            command,
            cwd=ROOT,
            timeout=args.timeout,
            label=label,
            directory=directory / label,
            env=gate_env,
        )
        outcomes.append({
            'gate': label,
            'exit_code': code,
            'passed': code == 0,
            'report': str(evidence / 'result.json'),
        })
        summary = {
            'tier': args.tier,
            'passed': len(outcomes) == len(gates) and all(g['passed'] for g in outcomes),
            'gates': outcomes,
        }
        if not save_summary(directory / 'summary.json', summary):
            return 125

    print(json.dumps({
        'summary_saved': True,
        'tier': args.tier,
        'passed': summary['passed'],
        'summary': str(directory / 'summary.json'),
    }), flush=True)
    return 0 if summary['passed'] else 1


if __name__ == '__main__':
    sys.exit(main())
