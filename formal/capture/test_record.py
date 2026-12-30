"""Negative tests for the boundaries between the independent column readers."""
from collections import deque
import unittest

import record


class CaptureTests(unittest.TestCase):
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
