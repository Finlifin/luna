#!/usr/bin/env python3
"""Check real library declarations, std, ecosystem, packages workspace, and sysroot smoke."""
import argparse
import json
import math
from pathlib import Path
import sys
import tempfile

from process_tools import ROOT, run, save_summary
from host_examples import EXAMPLES, MATH_OPERATIONS

STAGES = (
    'declarations',
    'sysroot-hygiene',
    'attributes',
    'merged-attributes',
    'meta-values',
    'inline-iteration',
    'manifest',
    'native-resources',
    'native-comparison',
    'sysroot-template-inputs',
    'native-math',
    'sysroot-meta-math',
    'sysroot-meta-object',
    'sysroot-qualified-methods',
    'native-option',
    'native-result',
    'native-tuple',
    'native-conversion',
    'hash-protocols',
    'sysroot-hash',
    'sysroot-qualified-equality',
    'sysroot-meta',
    'sysroot-comptime-ordering',
    'sysroot-builders',
    'sysroot-object-struct-builder',
    'sysroot-enum-builder',
    'sysroot-object-enum-builder',
    'sysroot-newtype-builder',
    'sysroot-symbol-enum',
    'sysroot-fixed-enum',
    'sysroot-build-mode',
    'sysroot-build-target',
    'build-context',
    'sysroot',
    'sysroot-iteration',
    'sysroot-fallible-iteration',
    'sysroot-resources',
    'sysroot-patterns',
    'sysroot-meta-patterns',
    'std-smoke',
    'std-tests',
    'ecosystem',
    'packages-workspace',
)

# Baseline passing Tier 2 ecosystem protocol packages (locked against regression).
ECOSYSTEM_EXPECTED_PASSING = (
    'cli',
    'compression',
    'config',
    'database',
    'datetime',
    'encoding',
    'ffi_bridge',
    'numerics',
    'schema',
    'serialization',
    'telemetry',
    'unicode_protocol',
    'validation',
    'wire',
)

# Known compiler/protocol blockers from grand-audit 00 & 11 (checked & reported, never masked).
ECOSYSTEM_KNOWN_BLOCKERS = {
    'async_runtime': 'R1: Abi::Async and .await lowering',
    'collections_ext': 'R4: parent trait associated type scope import',
    'color': 'R3: suffixed integer literal in type argument position',
    'crypto': 'R2 cascade: blocked on digest/random',
    'digest': 'R2: abstract associated constant length in trait signature',
    'http': 'R1 cascade: blocked on async_runtime',
    'media': 'R3 cascade: blocked on color',
    'parser_protocol': 'R5: contextual code type on typealias RHS',
    'plugin_abi': 'R6: open generic T.type_id() member resolution',
    'random': 'R2: abstract associated constant length in trait signature',
    'regex_protocol': 'R7: same-trait associated dependent factory deadlock',
    'tensor_protocol': 'R8: missing &self view annotation on slice getters',
    'testing': 'R2 cascade: blocked on random',
}


def discover_manifest_packages(base_dir):
    """Return sorted `(name, package_dir)` for every subdirectory containing `package.fl`."""
    base = Path(base_dir)
    if not base.is_dir():
        return []
    found = []
    for entry in sorted(base.iterdir(), key=lambda p: p.name):
        if entry.is_dir() and (entry / 'package.fl').is_file():
            found.append((entry.name, entry))
    return found


def build_stage_definitions(sysroot_executable):
    """Build ordered `(label, kind, command)` definitions.

    Kinds:
      - `'cargo'`: Cargo subcommand executed through `development/cargo.py`.
      - `'luna'`: Direct `luna` CLI arguments executed with the single built binary.
      - `'ecosystem'`: Checks all 27 `ecosystem/*` packages with the built `luna` binary.
      - `'packages-workspace'`: Checks `packages/*` workspace tree and members with `luna`.
    """
    attributes_args = [
        'packages', 'dump',
        '--package', '1', '101', 'app',
        str(ROOT / 'development/examples/library-attributes.fl'),
        '--package', '2', '202', 'attrs', str(ROOT / 'library/attrs/lib.fl'),
        '--package', '3', '303', 'builtin', str(ROOT / 'library/builtin/primitives.fl'),
        '--dependency', '1', 'attrs', '2',
        '--dependency', '1', 'builtin', '3', '--primary', '1',
        '--emit', 'attributes',
    ]
    stages = [
        ('declarations', 'cargo', ['test', '-p', 'luna', '--test', 'library_protocols']),
        ('sysroot-hygiene', 'cargo', ['test', '-p', 'luna', '--test', 'gap08_sysroot_hygiene']),
        ('attributes', 'luna', attributes_args),
        ('merged-attributes', 'luna', [*attributes_args[:-1], 'merged-attributes']),
        ('meta-values', 'luna', [
            'packages', 'comptime',
            '--package', '1', '101', 'app',
            str(ROOT / 'development/examples/library-meta-values.fl'),
            '--package', '2', '202', 'meta', str(ROOT / 'library/meta/lib.fl'),
            '--package', '3', '303', 'builtin', str(ROOT / 'library/builtin/primitives.fl'),
            '--dependency', '1', 'meta', '2', '--dependency', '1', 'builtin', '3',
            '--dependency', '2', 'builtin', '3', '--builtin-impl-package', '2',
            *[arg for operation in MATH_OPERATIONS for arg in
              ('--comptime-intrinsic', f'{operation}=meta.numeric.scalar_math.target.Scalar.{operation}')],
            '--primary', '1', '--meta-list-type', 'meta.List', '--entry', 'run',
        ]),
        ('inline-iteration', 'cargo', ['test', '-p', 'luna', '--test', 'library_iteration']),
        ('manifest', 'cargo', ['test', '-p', 'luna', '--lib', 'repository_sysroot']),
        ('native-resources', 'luna', [
            'packages', 'test',
            '--package', '1', '101', 'app',
            str(ROOT / 'development/examples/host-library-resources.fl'),
            '--package', '2', '202', 'resources',
            str(ROOT / 'library/builtin/protocols/resources.fl'),
            '--package', '3', '303', 'primitives',
            str(ROOT / 'library/builtin/primitives.fl'),
            '--dependency', '2', 'primitives', '3',
            '--dependency', '1', 'resources', '2',
            '--dependency', '1', 'builtin', '3', '--primary', '1',
            '--copy-protocol', 'resources.Copy',
            '--drop-protocol', 'resources.Drop',
        ]),
        ('native-comparison', 'luna', [
            'packages', 'test',
            '--package', '1', '101', 'app',
            str(ROOT / 'development/examples/host-library-comparison.fl'),
            '--package', '2', '202', 'comparison', str(ROOT / 'library/builtin/numeric/comparison.fl'),
            '--package', '3', '303', 'resources', str(ROOT / 'library/builtin/protocols/resources.fl'),
            '--package', '4', '404', 'attrs', str(ROOT / 'library/attrs/lib.fl'),
            '--package', '5', '505', 'primitives',
            str(ROOT / 'library/builtin/primitives.fl'),
            '--dependency', '3', 'primitives', '5',
            '--dependency', '2', 'primitives', '5',
            '--dependency', '2', 'attrs', '4',
            '--dependency', '1', 'comparison', '2',
            '--dependency', '1', 'resources', '3',
            '--dependency', '1', 'builtin', '5', '--primary', '1',
            '--copy-protocol', 'resources.Copy',
            '--drop-protocol', 'resources.Drop',
        ]),
        ('sysroot-meta-math', 'luna', [
            'comptime',
            str(ROOT / 'development/examples/sysroot-meta-math.fl'),
            '--sysroot', str(ROOT / 'library'),
            '--build-target', 'x86_64', 'linux', '64',
            '--entry', 'run',
        ]),
        ('native-math', 'luna', [
            'test',
            str(ROOT / 'development/examples/host-math-tests.fl'),
            '--sysroot', str(ROOT / 'library'),
            '--fuel', '2000000',
        ]),
        ('sysroot-build-target', 'luna', [
            'test',
            str(ROOT / 'development/examples/sysroot-build-target.fl'),
            '--sysroot', str(ROOT / 'library'),
            '--build-target', 'configured_arch', 'configured_os', '64',
            '--build-feature', 'vector=true', '--build-feature', 'disabled=false',
        ]),
        ('build-context', 'cargo', ['test', '-p', 'luna', '--test', 'build_context']),
        ('sysroot-build-mode', 'luna', [
            'test',
            str(ROOT / 'development/examples/sysroot-build-mode.fl'),
            '--sysroot', str(ROOT / 'library'), '--build-mode', 'debug',
        ]),
        ('sysroot-fixed-enum', 'luna', [
            'test',
            str(ROOT / 'development/examples/sysroot-fixed-enum.fl'),
            '--sysroot', str(ROOT / 'library'),
        ]),
        ('sysroot-symbol-enum', 'luna', [
            'test',
            str(ROOT / 'development/examples/sysroot-symbol-enum.fl'),
            '--sysroot', str(ROOT / 'library'),
        ]),
        ('sysroot-enum-builder', 'luna', [
            'test',
            str(ROOT / 'development/examples/sysroot-edited-enum.fl'),
            '--sysroot', str(ROOT / 'library'),
        ]),
        ('sysroot-newtype-builder', 'luna', [
            'test',
            str(ROOT / 'development/examples/sysroot-newtype-builder.fl'),
            '--sysroot', str(ROOT / 'library'),
        ]),
        ('sysroot-object-enum-builder', 'luna', [
            'test',
            str(ROOT / 'development/examples/sysroot-object-enum-builder.fl'),
            '--sysroot', str(ROOT / 'library'),
        ]),
        ('sysroot-object-struct-builder', 'luna', [
            'test',
            str(ROOT / 'development/examples/sysroot-object-struct-builder.fl'),
            '--sysroot', str(ROOT / 'library'),
        ]),
        ('sysroot-builders', 'luna', [
            'test',
            str(ROOT / 'development/examples/sysroot-edited-struct.fl'),
            '--sysroot', str(ROOT / 'library'),
        ]),
        ('sysroot-comptime-ordering', 'luna', [
            'test',
            str(ROOT / 'development/examples/sysroot-comptime-ordering.fl'),
            '--sysroot', str(ROOT / 'library'),
        ]),
        ('sysroot-meta', 'luna', [
            'test',
            str(ROOT / 'development/examples/sysroot-meta-lists.fl'),
            '--sysroot', str(ROOT / 'library'),
        ]),
        ('hash-protocols', 'cargo', ['test', '-p', 'luna', '--test', 'library_hash']),
        ('sysroot-qualified-equality', 'luna', [
            'test',
            str(ROOT / 'development/examples/sysroot-qualified-equality.fl'),
            '--sysroot', str(ROOT / 'library'),
        ]),
        ('sysroot-hash', 'luna', [
            'test',
            str(ROOT / 'development/examples/sysroot-hash.fl'),
            '--sysroot', str(ROOT / 'library'),
        ]),
        ('sysroot-meta-patterns', 'luna', [
            'test',
            str(ROOT / 'development/examples/sysroot-meta-list-patterns.fl'),
            '--sysroot', str(ROOT / 'library'),
        ]),
        ('sysroot-patterns', 'luna', [
            'test',
            str(ROOT / 'development/examples/sysroot-list-patterns.fl'),
            '--sysroot', str(ROOT / 'library'),
        ]),
        ('sysroot-resources', 'luna', [
            'test',
            str(ROOT / 'development/examples/sysroot-native-wrapper-copy.fl'),
            '--sysroot', str(ROOT / 'library'),
        ]),
        ('sysroot-fallible-iteration', 'luna', [
            'test',
            str(ROOT / 'development/examples/sysroot-fallible-iteration.fl'),
            '--dispatch-fuel', '1000000',
            '--sysroot', str(ROOT / 'library'),
            '--inline-functions', '--fuel', '1000000',
        ]),
        ('sysroot-iteration', 'luna', [
            'test',
            str(ROOT / 'development/examples/sysroot-iteration.fl'),
            '--dispatch-fuel', '1000000',
            '--sysroot', str(ROOT / 'library'),
            '--inline-functions', '--fuel', '1000000',
        ]),
        ('sysroot-template-inputs', 'luna', [
            'test',
            str(ROOT / 'development/examples/sysroot-template-inputs.fl'),
            '--sysroot', str(ROOT / 'library'),
        ]),
        ('sysroot-meta-object', 'luna', [
            'comptime',
            str(ROOT / 'development/examples/sysroot-meta-object-methods.fl'),
            '--sysroot', str(ROOT / 'library'),
            '--build-target', 'x86_64', 'linux', '64',
            '--entry', 'run',
        ]),
        ('sysroot-qualified-methods', 'luna', [
            'test',
            str(ROOT / 'development/examples/sysroot-qualified-methods.fl'),
            '--sysroot', str(ROOT / 'library'),
        ]),
    ]
    for name in ['option', 'result', 'tuple', 'conversion']:
        example = EXAMPLES[f'library-{name}']
        stages.append((f'native-{name}', 'luna', [
            *example.inputs(ROOT / f'development/examples/host-library-{name}.fl', 'test'),
            *example.options,
        ]))
    stages.extend([
        ('sysroot', 'luna', [
            'build',
            str(ROOT / 'development/examples/library-smoke.fl'),
            '--sysroot', str(ROOT / 'library'), '--entry', 'run',
            '--output', str(sysroot_executable),
        ]),
        ('std-smoke', 'luna', [
            'check',
            str(ROOT / 'development/examples/host-println.fl'),
            '--sysroot', str(ROOT / 'library'),
        ]),
        ('std-tests', 'cargo', [
            'test', '-p', 'luna',
            '--test', 'library_std',
            '--test', 'library_std_format',
            '--test', 'std_allocators_collections_io',
            '--test', 'std_net',
            '--test', 'std_sync_and_runtime',
        ]),
        ('ecosystem', 'ecosystem', []),
        ('packages-workspace', 'packages-workspace', []),
    ])
    return stages


NATIVE_COUNTS = {
    'native-resources': 4,
    'native-comparison': 6,
    'native-math': 13,
    'sysroot-template-inputs': 3,
    'sysroot-qualified-methods': 1,
    'native-option': 1,
    'native-result': 1,
    'native-tuple': 4,
    'native-conversion': 3,
    'sysroot-iteration': 30,
    'sysroot-fallible-iteration': 13,
    'sysroot-resources': 3,
    'sysroot-patterns': 3,
    'sysroot-meta-patterns': 3,
    'sysroot-qualified-equality': 4,
    'sysroot-hash': 9,
    'sysroot-meta': 3,
    'sysroot-comptime-ordering': 1,
    'sysroot-builders': 6,
    'sysroot-object-struct-builder': 1,
    'sysroot-enum-builder': 3,
    'sysroot-object-enum-builder': 1,
    'sysroot-newtype-builder': 1,
    'sysroot-symbol-enum': 3,
    'sysroot-fixed-enum': 3,
    'sysroot-build-mode': 1,
    'sysroot-build-target': 2,
}


def run_ecosystem_stage(luna_bin, directory, timeout, *, strict=False):
    """Check all ecosystem/* packages using the single built luna binary."""
    packages = discover_manifest_packages(ROOT / 'ecosystem')
    expected_passing = set(ECOSYSTEM_EXPECTED_PASSING)
    results = []
    regressions = []
    newly_unblocked = []
    known_blocked = []
    for name, pkg_dir in packages:
        entry = pkg_dir / 'src' / 'lib.fl'
        target = entry if entry.is_file() else pkg_dir
        code, evidence = run(
            [str(luna_bin), 'check', str(target), '--sysroot', str(ROOT / 'library')],
            cwd=ROOT,
            timeout=timeout,
            label=f'ecosystem-{name}',
            directory=directory / 'ecosystem' / name,
        )
        passed = code == 0
        blocker = ECOSYSTEM_KNOWN_BLOCKERS.get(name)
        if passed:
            status = 'newly-unblocked' if blocker else 'passed'
            if blocker:
                newly_unblocked.append(name)
        else:
            if name in expected_passing or blocker is None:
                status = 'regression'
                regressions.append(name)
            else:
                status = 'known-blocked'
                known_blocked.append(name)
        results.append({
            'package': name,
            'exit_code': code,
            'passed': passed,
            'status': status,
            'report': str(evidence / 'result.json'),
            **({'expected_blocker': blocker} if blocker else {}),
        })
    passed_count = sum(1 for item in results if item['passed'])
    failed_count = len(results) - passed_count
    stage_passed = (
        len(results) > 0
        and (failed_count == 0 if strict else len(regressions) == 0)
    )
    return {
        'stage': 'ecosystem',
        'exit_code': 0 if stage_passed else 1,
        'value_matches': stage_passed,
        'passed': stage_passed,
        'strict': strict,
        'total': len(results),
        'passed_count': passed_count,
        'failed_count': failed_count,
        'regressions': regressions,
        'newly_unblocked': newly_unblocked,
        'known_blocked': known_blocked,
        'packages': results,
    }


def run_packages_workspace_stage(luna_bin, directory, timeout):
    """Verify `packages/` umbrella tree and check every member package."""
    tree_code, tree_evidence = run(
        [str(luna_bin), 'tree', str(ROOT / 'packages'), '--workspace'],
        cwd=ROOT,
        timeout=timeout,
        label='packages-workspace-tree',
        directory=directory / 'packages-workspace' / 'tree',
    )
    members = discover_manifest_packages(ROOT / 'packages')
    member_results = []
    for name, pkg_dir in members:
        code, evidence = run(
            [str(luna_bin), 'check', str(pkg_dir), '--sysroot', str(ROOT / 'library')],
            cwd=ROOT,
            timeout=timeout,
            label=f'packages-{name}',
            directory=directory / 'packages-workspace' / name,
        )
        member_results.append({
            'package': name,
            'exit_code': code,
            'passed': code == 0,
            'report': str(evidence / 'result.json'),
        })
    passed_count = sum(1 for item in member_results if item['passed'])
    failed_members = [item['package'] for item in member_results if not item['passed']]
    stage_passed = tree_code == 0 and len(member_results) > 0 and not failed_members
    return {
        'stage': 'packages-workspace',
        'exit_code': 0 if stage_passed else 1,
        'value_matches': stage_passed,
        'passed': stage_passed,
        'tree_exit_code': tree_code,
        'tree_report': str(tree_evidence / 'result.json'),
        'total': len(member_results),
        'passed_count': passed_count,
        'failed_count': len(failed_members),
        'failed_members': failed_members,
        'packages': member_results,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--timeout', type=float, default=300,
                        help='deadline for each check in seconds')
    parser.add_argument('--release', action='store_true',
                        help='reuse the release compiler and test cache')
    parser.add_argument('--luna-bin', type=Path, default=None,
                        help='path to a pre-built luna executable (skips building luna)')
    parser.add_argument('--strict-ecosystem', action='store_true',
                        help='require all 27 ecosystem/* packages to pass (no known-blocker allowance)')
    parser.add_argument('--stage', action='append', choices=STAGES,
                        help='run selected stages only; repeat to select more (default: all)')
    args = parser.parse_args()
    if not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error('--timeout must be positive and finite')
    directory = Path(tempfile.mkdtemp(prefix='luna-library-'))
    sysroot_executable = directory / 'sysroot-smoke'
    cargo = [sys.executable, '-B', str(ROOT / 'development/cargo.py')]
    stages = build_stage_definitions(sysroot_executable)
    if args.stage:
        selected_set = set(args.stage)
        stages = [(label, kind, command) for label, kind, command in stages if label in selected_set]

    private_driver = None
    driver_path = args.luna_bin
    driver_built = driver_path is not None
    driver_build_outcome = None
    outcomes = []

    def ensure_luna_driver():
        nonlocal private_driver, driver_path, driver_built, driver_build_outcome
        if driver_built:
            return driver_path
        driver_built = True
        private_driver = directory / 'luna'
        build_cmd = [
            sys.executable, '-B', str(ROOT / 'development/build_host_driver.py'),
            str(private_driver),
        ]
        if args.release:
            build_cmd.append('--release')
        code, evidence = run(
            build_cmd,
            cwd=ROOT,
            timeout=args.timeout,
            label='build-driver',
            directory=directory / 'build-driver',
        )
        driver_build_outcome = {
            'exit_code': code,
            'passed': code == 0,
            'report': str(evidence / 'result.json'),
        }
        if code == 0:
            driver_path = private_driver
        else:
            driver_path = None
        return driver_path

    def make_summary():
        selected_labels = [label for label, _, _ in stages]
        return {
            'scope': 'selected' if args.stage else 'all',
            'selected_stages': selected_labels,
            'driver_build': driver_build_outcome,
            'passed': (
                len(outcomes) == len(stages)
                and (driver_build_outcome is None or driver_build_outcome['passed'])
                and all(item['passed'] for item in outcomes)
            ),
            'stages': outcomes,
        }

    summary = make_summary()
    try:
        for label, kind, command in stages:
            if kind == 'cargo':
                cargo_cmd = [command[0], '--release', *command[1:]] if args.release else list(command)
                code, evidence = run(
                    cargo + cargo_cmd,
                    cwd=ROOT,
                    timeout=args.timeout,
                    label=label,
                    directory=directory / label,
                )
                outcomes.append({
                    'stage': label,
                    'exit_code': code,
                    'value_matches': None,
                    'passed': code == 0,
                    'report': str(evidence / 'result.json'),
                })
            else:
                luna_bin = ensure_luna_driver()
                if luna_bin is None:
                    outcomes.append({
                        'stage': label,
                        'exit_code': driver_build_outcome['exit_code'],
                        'value_matches': None,
                        'passed': False,
                        'report': driver_build_outcome['report'],
                        'skipped_due_to_driver_build': True,
                    })
                elif kind == 'ecosystem':
                    outcomes.append(
                        run_ecosystem_stage(
                            luna_bin,
                            directory,
                            args.timeout,
                            strict=args.strict_ecosystem,
                        )
                    )
                elif kind == 'packages-workspace':
                    outcomes.append(
                        run_packages_workspace_stage(luna_bin, directory, args.timeout)
                    )
                else:
                    code, evidence = run(
                        [str(luna_bin), *command],
                        cwd=ROOT,
                        timeout=args.timeout,
                        label=label,
                        directory=directory / label,
                    )
                    build_report = None
                    if label == 'sysroot':
                        build_report = str(evidence / 'result.json')
                        if code == 0:
                            code, evidence = run(
                                [str(sysroot_executable)],
                                cwd=ROOT,
                                timeout=args.timeout,
                                label='sysroot-run',
                                directory=directory / 'sysroot-run',
                            )
                    # A successful compiler or runner is insufficient: validate the value.
                    matches = None
                    if code == 0:
                        output = (evidence / 'stdout.log').read_text().strip()
                        if label in ('sysroot', 'meta-values', 'sysroot-meta-math', 'sysroot-meta-object'):
                            matches = output == '(bool true)'
                        elif label in ('attributes', 'merged-attributes'):
                            matches = (
                                output.count('(evaluated-attribute ') == 1
                                and '(property "__flurry_abi")' in output
                                and '(symbol "c")' in output
                            )
                            if label == 'merged-attributes':
                                matches = (
                                    matches
                                    and output.startswith('(attribute-inspection (evaluated ')
                                    and output.count('(merged-attributes ') == 1
                                    and '(key "__flurry_abi") (entry 0)' in output
                                )
                        elif label in NATIVE_COUNTS:
                            count = NATIVE_COUNTS[label]
                            matches = f'(count {count}) (failures 0)' in output
                    outcomes.append({
                        'stage': label,
                        'exit_code': code,
                        'value_matches': matches,
                        'passed': code == 0 and matches is not False,
                        'report': str(evidence / 'result.json'),
                        **({'build_report': build_report} if build_report else {}),
                    })
            summary = make_summary()
            if not save_summary(directory / 'summary.json', summary):
                return 125
    finally:
        if private_driver is not None:
            private_driver.unlink(missing_ok=True)

    print(json.dumps({
        'summary_saved': True,
        'passed': summary['passed'],
        'scope': summary['scope'],
        'selected_stages': summary['selected_stages'],
        'summary': str(directory / 'summary.json'),
    }), flush=True)
    return 0 if summary['passed'] else 1


if __name__ == '__main__':
    sys.exit(main())
