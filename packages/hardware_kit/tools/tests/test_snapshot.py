from pathlib import Path
import re
import tempfile
import unittest

from inventory import verify
from snapshot import Snapshot, write_shard


class CatalogTests(unittest.TestCase):
    def test_reader_fixture(self):
        graph = Snapshot()
        graph.add("d", "z", None)
        graph.add("d", "a", {"x": [-2, True, "str", 42]})
        data = graph.finish("test", "A", "r")
        source = Path(__file__).resolve().parents[2] / "src/tests/reader.fl"
        fixture = source.read_text().split("fn fixture()", 1)[1].split("}", 1)[0]
        self.assertEqual(data, bytes(map(int, re.findall(r"(\d+)u8", fixture))))
        self.assertEqual(verify(data, "test", "A", "r"), {"d": 2})
        with self.assertRaises(ValueError):
            verify(data, "test", "B", "r")
        with self.assertRaises(ValueError):
            verify(data[:-1], "test", "A", "r")
        data[-4:] = (33).to_bytes(4, "little")
        with self.assertRaisesRegex(ValueError, "invalid reference"):
            verify(data, "test", "A", "r")

    def test_publication_and_interning(self):
        graph = Snapshot()
        self.assertEqual(graph.node({"a": [True, 3]}), graph.node({"a": [True, 3]}))
        self.assertNotEqual(graph.node(1), graph.node(True))
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "example.fhdb"
            row = ("def", "k", 1)
            write_shard(path, "llvm", "X", "1", [row])
            original = path.read_bytes()
            for records in [[], [row, row]]:
                with self.assertRaises(ValueError):
                    write_shard(path, "llvm", "X", "1", records)
                self.assertEqual(path.read_bytes(), original)
