"""Tests for tiered CI gate orchestration in development/ci.py."""
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import ci


class CiGateTests(unittest.TestCase):
    def run_tier(self, tier, *, release=False, luna_bin=None, strict_ecosystem=False, failing=None):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            calls = []

            def fake_run(command, **kwargs):
                label = kwargs['label']
                calls.append((label, command))
                evidence = kwargs['directory']
                evidence.mkdir(parents=True, exist_ok=True)
                return (1 if label == failing else 0), evidence

            argv = ['ci.py', '--tier', tier]
            if release:
                argv.append('--release')
            if luna_bin is not None:
                argv.extend(['--luna-bin', str(luna_bin)])
            if strict_ecosystem:
                argv.append('--strict-ecosystem')
            with patch.object(ci.tempfile, 'mkdtemp', return_value=str(root)), \
                    patch.object(ci, 'run', side_effect=fake_run), \
                    patch('sys.argv', argv), patch('builtins.print'):
                status = ci.main()
            summary = json.loads((root / 'summary.json').read_text())
            return status, summary, calls

    def test_smoke_tier_runs_hygiene_and_fast_unit_gates(self):
        status, summary, calls = self.run_tier('smoke', release=True)
        self.assertEqual(status, 0)
        labels = [label for label, _ in calls]
        self.assertEqual(
            labels,
            ['dev-python-tests', 'sysroot-hygiene', 'anar-tests', 'elaboration-lib-tests'],
        )
        hygiene_cmd = dict(calls)['sysroot-hygiene']
        self.assertIn('--release', hygiene_cmd)
        self.assertIn('gap08_sysroot_hygiene', hygiene_cmd)
        self.assertTrue(summary['passed'])

    def test_library_tier_forwards_luna_bin_and_strict_flags(self):
        status, summary, calls = self.run_tier(
            'library',
            release=True,
            luna_bin=Path('/opt/luna'),
            strict_ecosystem=True,
        )
        self.assertEqual(status, 0)
        self.assertEqual([label for label, _ in calls], ['library-check'])
        cmd = calls[0][1]
        self.assertIn('--release', cmd)
        self.assertIn('--luna-bin', cmd)
        self.assertIn('/opt/luna', cmd)
        self.assertIn('--strict-ecosystem', cmd)
        self.assertTrue(summary['passed'])

    def test_full_tier_includes_smoke_library_and_compiler_crates(self):
        status, summary, calls = self.run_tier('full')
        self.assertEqual(status, 0)
        labels = [label for label, _ in calls]
        self.assertIn('sysroot-hygiene', labels)
        self.assertIn('library-check', labels)
        self.assertIn('crate-nir', labels)
        self.assertIn('crate-program_verification', labels)
        self.assertTrue(summary['passed'])

    def test_failed_gate_fails_summary_without_skipping_later_gates(self):
        status, summary, calls = self.run_tier('smoke', failing='sysroot-hygiene')
        self.assertEqual(status, 1)
        self.assertFalse(summary['passed'])
        self.assertEqual(len(calls), 4)
        by_gate = {item['gate']: item['passed'] for item in summary['gates']}
        self.assertFalse(by_gate['sysroot-hygiene'])
        self.assertTrue(by_gate['anar-tests'])
