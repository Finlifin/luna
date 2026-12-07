"""Library integration orchestration and output contracts, without a build."""
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import library_check


class LibraryCheckTests(unittest.TestCase):
    def check_stages(
        self,
        release=False,
        failing=None,
        wrong_value=False,
        native_output=None,
        native_stage='native-math',
        selected=None,
        luna_bin=None,
        strict_ecosystem=False,
        ecosystem_failing=None,
        packages_failing=None,
    ):
        ecosystem_failing = set(ecosystem_failing or ())
        packages_failing = set(packages_failing or ())
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            calls = []

            def run(command, **kwargs):
                label = kwargs['label']
                calls.append((label, command))
                evidence = kwargs['directory']
                evidence.mkdir(parents=True, exist_ok=True)
                if label == 'build-driver':
                    if failing != 'build-driver':
                        (root / 'luna').write_bytes(b'driver')
                    (evidence / 'stdout.log').write_text('')
                    return (1 if failing == 'build-driver' else 0), evidence
                if label.startswith('ecosystem-'):
                    pkg = label[len('ecosystem-'):]
                    (evidence / 'stdout.log').write_text('')
                    return (1 if pkg in ecosystem_failing else 0), evidence
                if label == 'packages-workspace-tree':
                    (evidence / 'stdout.log').write_text('tree ok')
                    return (1 if failing == 'packages-workspace-tree' else 0), evidence
                if label.startswith('packages-'):
                    pkg = label[len('packages-'):]
                    (evidence / 'stdout.log').write_text('')
                    return (1 if pkg in packages_failing else 0), evidence

                text = '(bool false)' if wrong_value else '(bool true)'
                if label in ('attributes', 'merged-attributes'):
                    text = '(evaluated-attribute (property "__flurry_abi") (symbol "c"))'
                    if label == 'merged-attributes':
                        text = (
                            f'(attribute-inspection (evaluated {text}) '
                            '(selected (merged-attributes (key "__flurry_abi") (entry 0))))'
                        )
                    if native_output is not None and label == native_stage:
                        text = native_output
                if label in library_check.NATIVE_COUNTS:
                    text = f'(count {library_check.NATIVE_COUNTS[label]}) (failures 0)'
                    if native_output is not None and label == native_stage:
                        text = native_output
                (evidence / 'stdout.log').write_text(text)
                return (1 if failing == label else 0), evidence

            argv = ['library_check.py']
            if release:
                argv.append('--release')
            if luna_bin is not None:
                argv.extend(['--luna-bin', str(luna_bin)])
            if strict_ecosystem:
                argv.append('--strict-ecosystem')
            for stage in selected or []:
                argv.extend(['--stage', stage])
            with patch.object(library_check.tempfile, 'mkdtemp', return_value=str(root)), \
                    patch.object(library_check, 'run', side_effect=run), \
                    patch('sys.argv', argv), patch('builtins.print'):
                status = library_check.main()
            summary = json.loads((root / 'summary.json').read_text())

            # Private driver must always be cleaned up after completion.
            if luna_bin is None:
                self.assertFalse((root / 'luna').exists())

            driver_builds = [cmd for label, cmd in calls if label == 'build-driver']
            if luna_bin is not None:
                self.assertEqual(driver_builds, [])
            else:
                # At most ONE driver build regardless of how many luna stages run!
                self.assertLessEqual(len(driver_builds), 1)
                if driver_builds:
                    self.assertEqual('--release' in driver_builds[0], release)

            # No stage may invoke `cargo.py run -p luna` anymore.
            for label, cmd in calls:
                if len(cmd) >= 4 and cmd[2].endswith('cargo.py'):
                    self.assertEqual(cmd[3], 'test', f'unexpected cargo invocation for {label}: {cmd}')
                    self.assertEqual('--release' in cmd[3:], release)
                    if release:
                        self.assertEqual(cmd[4], '--release')

            self.assertEqual(summary['scope'], 'selected' if selected else 'all')
            self.assertEqual(len(summary['stages']), len(set(selected)) if selected else len(library_check.STAGES))

            for name in ('option', 'result'):
                if selected and f'native-{name}' not in selected:
                    continue
                if failing == 'build-driver':
                    continue
                command = next(cmd for label, cmd in calls if label == f'native-{name}')
                self.assertIn(str(library_check.ROOT / f'library/builtin/types/{name}.fl'), command)
                self.assertIn(str(library_check.ROOT / 'library/builtin/protocols/resources.fl'), command)
                self.assertIn('test', command[1:])
                self.assertIn('resources.Copy', command)
                self.assertIn('resources.Drop', command)
                if name == 'option':
                    self.assertNotIn('--optional-type', command)
                    self.assertIn('optional', command)

            if (not selected or 'native-math' in selected) and failing != 'build-driver':
                command = next(cmd for label, cmd in calls if label == 'native-math')
                self.assertIn('--sysroot', command)
                self.assertIn(str(library_check.ROOT / 'library'), command)
                self.assertNotIn('--packages-v1', command)
                self.assertNotIn('--host-intrinsic', command)
                self.assertNotIn('--copy-protocol', command)
                self.assertEqual(command[1], 'test')

            if (not selected or 'sysroot' in selected) and failing != 'build-driver':
                build = next(cmd for label, cmd in calls if label == 'sysroot')
                self.assertEqual(build[1], 'build')
                executable = build[build.index('--output') + 1]
                executions = [cmd for label, cmd in calls if label == 'sysroot-run']
                self.assertEqual(executions, [] if failing == 'sysroot' else [[executable]])
                stage = next(item for item in summary['stages'] if item['stage'] == 'sysroot')
                self.assertTrue(stage['build_report'].endswith('/sysroot/result.json'))
                if failing != 'sysroot':
                    self.assertTrue(stage['report'].endswith('/sysroot-run/result.json'))

            self.assertEqual(summary['passed'], status == 0)
            return status, summary, calls

    def test_single_luna_driver_is_reused_across_all_luna_stages(self):
        status, summary, calls = self.check_stages(release=True)
        self.assertEqual(status, 0)
        driver_builds = [c for label, c in calls if label == 'build-driver']
        self.assertEqual(len(driver_builds), 1)
        cargo_calls = [c for label, c in calls if len(c) >= 3 and c[2].endswith('cargo.py')]
        # Only Rust integration test stages use cargo.py (`declarations`, `sysroot-hygiene`,
        # `inline-iteration`, `manifest`, `build-context`, `hash-protocols`, `std-tests`).
        self.assertEqual(len(cargo_calls), 7)

    def test_prebuilt_luna_bin_skips_driver_build(self):
        status, summary, calls = self.check_stages(
            selected=['native-math', 'std-smoke'],
            luna_bin=Path('/opt/prebuilt/luna'),
        )
        self.assertEqual(status, 0)
        self.assertIsNone(summary['driver_build'])
        self.assertEqual(calls[0][1][0], '/opt/prebuilt/luna')
        self.assertEqual(calls[1][1][0], '/opt/prebuilt/luna')

    def test_sysroot_hygiene_and_std_stages_are_wired(self):
        status, summary, calls = self.check_stages(
            selected=['sysroot-hygiene', 'std-smoke', 'std-tests'],
            luna_bin=Path('/opt/prebuilt/luna'),
        )
        self.assertEqual(status, 0)
        by_label = dict(calls)
        self.assertIn('gap08_sysroot_hygiene', by_label['sysroot-hygiene'])
        self.assertIn('library_std', by_label['std-tests'])
        self.assertIn('std_allocators_collections_io', by_label['std-tests'])
        self.assertEqual(by_label['std-smoke'][1], 'check')
        self.assertTrue(by_label['std-smoke'][2].endswith('host-println.fl'))

    def test_ecosystem_covers_all_27_packages_and_enforces_zero_regressions(self):
        # All 13 known blockers failing, all 14 expected-passing passing -> PASS (non-strict).
        status, summary, _ = self.check_stages(
            selected=['ecosystem'],
            luna_bin=Path('/opt/prebuilt/luna'),
            ecosystem_failing=library_check.ECOSYSTEM_KNOWN_BLOCKERS.keys(),
        )
        self.assertEqual(status, 0)
        eco = summary['stages'][0]
        self.assertEqual(eco['total'], 27)
        self.assertEqual(eco['passed_count'], 14)
        self.assertEqual(eco['failed_count'], 13)
        self.assertEqual(eco['regressions'], [])
        self.assertEqual(len(eco['known_blocked']), 13)

        # Strict mode requires 27/27 pass.
        status_strict, summary_strict, _ = self.check_stages(
            selected=['ecosystem'],
            luna_bin=Path('/opt/prebuilt/luna'),
            strict_ecosystem=True,
            ecosystem_failing=library_check.ECOSYSTEM_KNOWN_BLOCKERS.keys(),
        )
        self.assertEqual(status_strict, 1)
        self.assertFalse(summary_strict['stages'][0]['passed'])

        # Any regression in the 14 expected-passing packages fails even in non-strict mode!
        status_reg, summary_reg, _ = self.check_stages(
            selected=['ecosystem'],
            luna_bin=Path('/opt/prebuilt/luna'),
            ecosystem_failing=['cli'],
        )
        self.assertEqual(status_reg, 1)
        self.assertEqual(summary_reg['stages'][0]['regressions'], ['cli'])

    def test_packages_workspace_checks_tree_and_all_members(self):
        status, summary, calls = self.check_stages(
            selected=['packages-workspace'],
            luna_bin=Path('/opt/prebuilt/luna'),
        )
        self.assertEqual(status, 0)
        ws = summary['stages'][0]
        self.assertGreaterEqual(ws['total'], 25)
        self.assertEqual(ws['passed_count'], ws['total'])
        self.assertEqual(calls[0][0], 'packages-workspace-tree')

        # Failing one workspace member fails the stage and reports the member name.
        status_fail, summary_fail, _ = self.check_stages(
            selected=['packages-workspace'],
            luna_bin=Path('/opt/prebuilt/luna'),
            packages_failing=['json_kit'],
        )
        self.assertEqual(status_fail, 1)
        self.assertEqual(summary_fail['stages'][0]['failed_members'], ['json_kit'])

    def test_driver_build_failure_reports_and_skips_luna_stages(self):
        status, summary, calls = self.check_stages(
            selected=['declarations', 'native-math'],
            failing='build-driver',
        )
        self.assertEqual(status, 1)
        self.assertTrue(summary['stages'][0]['passed'])
        self.assertFalse(summary['stages'][1]['passed'])
        self.assertTrue(summary['stages'][1]['skipped_due_to_driver_build'])
        self.assertEqual([label for label, _ in calls], ['declarations', 'build-driver'])

    def test_sysroot_suites_require_all_native_cases(self):
        for stage, count in [
            ('sysroot-fallible-iteration', 13), ('sysroot-iteration', 30),
            ('sysroot-resources', 3), ('sysroot-patterns', 3),
            ('sysroot-meta-patterns', 3), ('sysroot-hash', 9),
            ('sysroot-meta', 3), ('sysroot-builders', 6),
            ('sysroot-enum-builder', 3), ('sysroot-object-enum-builder', 1),
            ('sysroot-symbol-enum', 3), ('sysroot-fixed-enum', 3),
            ('sysroot-build-mode', 1), ('sysroot-build-target', 2),
        ]:
            for output in [
                '(count 0) (failures 0)',
                f'(count {count - 1}) (failures 0)',
                '(count 99) (failures 0)',
                f'(count {count}) (failures 1)',
            ]:
                with self.subTest(stage=stage, output=output):
                    status, summary, _ = self.check_stages(
                        selected=[stage], native_stage=stage, native_output=output,
                    )
                    self.assertEqual(status, 1)
                    self.assertFalse(summary['stages'][0]['value_matches'])

    def test_sysroot_build_and_run_failures_are_distinct(self):
        for failing in ['sysroot', 'sysroot-run']:
            with self.subTest(failing=failing):
                status, summary, _ = self.check_stages(selected=['sysroot'], failing=failing)
                self.assertEqual(status, 1)
                stage = summary['stages'][0]
                self.assertFalse(stage['passed'])
                self.assertIsNone(stage['value_matches'])
                self.assertTrue(stage['report'].endswith(f'/{failing}/result.json'))

    def test_inline_iteration_failure_is_reported(self):
        status, summary, _ = self.check_stages(
            release=True, failing='inline-iteration', selected=['inline-iteration'],
        )
        self.assertEqual(status, 1)
        self.assertFalse(summary['stages'][0]['passed'])

    def test_meta_values_requires_the_expected_comptime_result(self):
        for label in ['meta-values', 'sysroot-meta-object']:
            for wrong_value in [False, True]:
                status, summary, _ = self.check_stages(selected=[label], wrong_value=wrong_value)
                self.assertEqual(status, int(wrong_value))
                self.assertEqual(summary['stages'][0]['value_matches'], not wrong_value)

    def test_attribute_stages_require_evaluation_and_merge_evidence(self):
        raw = '(evaluated-attribute (property "__flurry_abi") (symbol "c"))'
        for label, output in [
            ('attributes', ''),
            ('attributes', raw + raw),
            ('attributes', raw.replace('"c"', '"other"')),
            ('merged-attributes', raw),
            ('merged-attributes', '(attribute-inspection (evaluated) (selected))'),
        ]:
            with self.subTest(label=label, output=output):
                status, summary, _ = self.check_stages(
                    selected=[label], native_stage=label, native_output=output,
                )
                self.assertEqual(status, 1)
                self.assertFalse(summary['stages'][0]['value_matches'])

    def test_profiles_apply_to_every_cargo_stage(self):
        for release in [False, True]:
            with self.subTest(release=release):
                status, _, _ = self.check_stages(release=release)
                self.assertEqual(status, 0)

    def test_failed_stage_does_not_skip_independent_checks(self):
        status, summary, _ = self.check_stages(release=True, failing='declarations')
        self.assertEqual(status, 1)
        self.assertFalse(summary['stages'][0]['passed'])
        self.assertTrue(summary['stages'][-1]['passed'])

    def test_successful_process_with_wrong_result_is_failure(self):
        status, summary, _ = self.check_stages(
            release=True, selected=['sysroot'], wrong_value=True,
        )
        self.assertEqual(status, 1)
        self.assertFalse(summary['stages'][0]['value_matches'])

    def test_native_math_requires_all_thirteen_tests_and_zero_failures(self):
        for output in ['(count 8) (failures 0)', '(count 13) (failures 1)']:
            with self.subTest(output=output):
                status, summary, _ = self.check_stages(release=True, native_output=output)
                self.assertEqual(status, 1)
                math_stage = next(s for s in summary['stages'] if s['stage'] == 'native-math')
                self.assertFalse(math_stage['value_matches'])

    def test_value_type_stages_require_a_real_passing_native_test(self):
        for label in ['native-option', 'native-result', 'sysroot-qualified-methods']:
            for output in ['(count 0) (failures 0)', '(count 1) (failures 1)']:
                with self.subTest(label=label, output=output):
                    status, summary, _ = self.check_stages(
                        native_output=output, native_stage=label,
                    )
                    self.assertEqual(status, 1)
                    stage = next(item for item in summary['stages'] if item['stage'] == label)
                    self.assertFalse(stage['value_matches'])
                    self.assertTrue(summary['stages'][-1]['passed'])

    def test_selected_stages_are_explicit_and_deduplicated(self):
        status, summary, _ = self.check_stages(
            release=True, selected=['native-tuple', 'native-math', 'native-tuple'],
        )
        self.assertEqual(status, 0)
        self.assertEqual(summary['selected_stages'], ['native-math', 'native-tuple'])

    def test_tuple_suite_cannot_pass_with_an_empty_or_partial_test_set(self):
        for output in ['(count 0) (failures 0)', '(count 3) (failures 0)', '(count 4) (failures 1)']:
            status, summary, _ = self.check_stages(
                native_stage='native-tuple', native_output=output, selected=['native-tuple'],
            )
            self.assertEqual(status, 1)
            self.assertFalse(summary['stages'][0]['value_matches'])

    def test_conversion_suite_requires_all_three_tests(self):
        for output in ['(count 0) (failures 0)', '(count 2) (failures 0)', '(count 3) (failures 1)']:
            status, summary, _ = self.check_stages(
                native_stage='native-conversion', native_output=output, selected=['native-conversion'],
            )
            self.assertEqual(status, 1)
            self.assertFalse(summary['stages'][0]['value_matches'])
