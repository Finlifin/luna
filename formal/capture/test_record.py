"""Negative tests for the boundaries between the independent column readers."""
from collections import deque
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import record


class CaptureTests(unittest.TestCase):
    def test_isolated_sysroot_reuse(self):
        calls = []

        def compile_leaf(compiler, args, stderr, *, leaf):
            self.assertTrue(leaf)
            cache = args[args.index('--cache-dir') + 1]
            target = args[args.index('-o') + 1]
            calls.append({f.name: f.read_bytes() for f in cache.iterdir()})
            (cache / 'platform.sysroot.flst').write_bytes(b'index')
            (cache / 'platform.up.flimg').write_bytes(b'image')
            (cache / 'platform.up.flres').write_bytes(b'result')
            (cache / 'flnative.receipt').write_bytes(b'skip')
            (cache / 'project.flinc').write_bytes(b'skip')
            target.write_bytes(b'text')

        with tempfile.TemporaryDirectory() as tmp:
            src = Path(tmp) / 'input'
            seed = Path(tmp) / 'private'
            src.mkdir()
            seed.mkdir()
            (src / 'other.up.flimg').write_bytes(b'old')
            (src / 'old.flinc').write_bytes(b'skip')
            record.copy_sysroot(src, seed)
            with patch.object(record, 'guarded', compile_leaf), patch.object(record, 'render') as render:
                def collect():
                    return record.record('neo', 'leaf.fl', 'identity', 'x86_64', 'max-opt', 1,
                                         sysroot_cache=seed, collect_sysroot=seed)
                render.side_effect = ValueError('incomplete capture')
                with self.assertRaises(ValueError):
                    collect()
                render.side_effect = None
                collect()
                collect()
            self.assertEqual(calls[0], {'other.up.flimg': b'old'})
            self.assertEqual(calls[0], calls[1])
            self.assertEqual(calls[2], {**calls[0], 'platform.sysroot.flst': b'index',
                                       'platform.up.flimg': b'image', 'platform.up.flres': b'result'})
            self.assertEqual({f.name: f.read_bytes() for f in src.iterdir()},
                             {'other.up.flimg': b'old', 'old.flinc': b'skip'})

    def test_distinct_phases(self):
        rows = record.sections('diagnostic\nNEO lower 4 f\nNEO i.header\nNEO end\n'
                               'NEO emit 4 1\nNEO byte 192\nNEO end')
        self.assertEqual(rows[('lower', 4)], ('f', [['i.header']]))
        self.assertEqual(rows[('emit', 4)], ('1', [['byte', '192']]))

    def test_phase_boundaries(self):
        for fragment in ('NEO lower 0 f', 'NEO end', 'NEO i.header',
                         'NEO lower 0 f\nNEO emit 0 1\nNEO end\nNEO end',
                         'NEO lower 0 f\nNEO end\nNEO lower 0 g\nNEO end',
                         'NEO lower 4294967296 f\nNEO end'):
            with self.subTest(fragment=fragment), self.assertRaises(ValueError):
                record.sections(fragment)

    def test_truncated_columns(self):
        for decoder, tag in [(record.flow.decode, 'f'), (record.mach.decode, 'm'),
                             (record.iir.decode, 'i')]:
            with self.subTest(tag=tag), self.assertRaises(ValueError):
                decoder([[tag + '.header', '0']])

    def test_products(self):
        def read(text):
            return record.product(deque(row.split() for row in text.splitlines()))
        self.assertEqual(read('product 1 0\nsection 0 1\nbyte 195'), b'\xc3')
        for text in ('product 1 0\nsection 0 2\nbyte 0',
                     'product 1 1\nsection 0 1\nbyte 0',
                     'product 1 0\nsection 0 1\nbyte 256',
                     'product 1 0\nsection 0 1\nbyte -1',
                     'product 1 0\nsection 0 1\nbyte 0\nbyte 0'):
            with self.subTest(text=text), self.assertRaises(ValueError):
                read(text)


if __name__ == '__main__':
    unittest.main()
