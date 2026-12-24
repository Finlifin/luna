"""Black-box tests for a directory of already built Flurry executables."""

import csv
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


class Applications(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)

    def invoke(self, app, *args, status=0):
        process = subprocess.run([self.bin / app, *args], cwd=self.root, timeout=30,
                                 capture_output=True)
        self.assertEqual(process.returncode, status, process.stderr)

    def rows(self, name):
        with (self.root / name).open(newline="") as stream:
            return list(csv.reader(stream))[1:]

    def test_join_multiplicity_filters_ties_and_quotes(self):
        (self.root / "facts").write_text("k,x,n\n1,9,8\n2,-3,2\n2,6,8\n3,1,9\n4,2,7\n")
        (self.root / "tags").write_text('k,label\n1,"A,B"\n1,C\n2,C\n2,D\n')
        (self.root / "query").write_text(
            "join k k where n >= 2 where n < 9 group by label sum x order by count desc")
        self.invoke("rollup", "facts", "tags", "query", "out")
        self.assertEqual(self.rows("out"), [["C", "3", "12"], ["D", "2", "3"], ["A,B", "1", "9"]])
        (self.root / "query").write_text("join k k group by label sum missing order by sum asc")
        self.invoke("rollup", "facts", "tags", "query", "bad", status=4)
        self.assertFalse((self.root / "bad").exists())

    def test_repeated_join_keys_keep_all_label_contributions(self):
        (self.root / "facts").write_text("k,x\n1,7\n2,3\n1,-2\n4,20\n")
        (self.root / "tags").write_text("id,label\n1,A\n1,B\n1,A\n2,B\n3,C\n")
        (self.root / "query").write_text("join k id group by label sum x order by sum desc")
        self.invoke("rollup", "facts", "tags", "query", "out")
        self.assertEqual(self.rows("out"), [["A", "4", "10"], ["B", "3", "8"]])

    def test_checked_sum_and_lexicographic_tie_break(self):
        (self.root / "facts").write_text("k,x\n1,10\n2,10\n")
        (self.root / "tags").write_text("id,label\n1,z\n2,a\n")
        (self.root / "query").write_text("join k id group by label sum x order by sum desc")
        self.invoke("rollup", "facts", "tags", "query", "out")
        self.assertEqual(self.rows("out"), [["a", "1", "10"], ["z", "1", "10"]])
        (self.root / "facts").write_text(f"k,x\n1,{2**127 - 1}\n1,1\n")
        self.invoke("rollup", "facts", "tags", "query", "overflow", status=5)

    def test_loading_travel_and_unreachable_demand(self):
        (self.root / "map").write_text("D1#9\n")
        self.invoke("freight", "map", "5", "128", "out")
        rows = self.rows("out")
        self.assertEqual([int(row[3]) for row in rows], [0, 0, 128, 0, 0])
        self.assertEqual(rows[-1], ["5", "640", "512", "0", "128", "127", "1", "49", "0"])
        (self.root / "map").write_text("D1\n#\n")
        self.invoke("freight", "map", "5", "128", "bad", status=4)

    def test_rotating_priority_and_road_capacity(self):
        # Three trucks share a single lane. The second store goes first on
        # tick two. With four lanes all three pass. At the two-lane depot
        # on tick three, stores three and one have priority.
        for road, blocked, consumed in ((".", [0, 2, 3, 3], 2), ("=", [0, 0, 1, 1], 4)):
            with self.subTest(road=road):
                (self.root / "map").write_text(f"#1#\n2{road}3\n#D#\n")
                self.invoke("freight", "map", "7", "512", "out")
                rows = self.rows("out")
                self.assertEqual([int(row[8]) for row in rows[:4]], blocked)
                self.assertEqual(int(rows[6][6]), consumed)

    def test_depth_is_independent_of_face_order(self):
        vertices = "v -1 -1 0\nv 1 -1 0\nv 0 1 0\nv -1 -1 1\nv 1 -1 1\nv 0 1 0.5\n"
        back, front = "f 1 2 3\n", "f -3/1 -2/2 -1/3\n"
        for name, faces in [("a", back + front), ("b", front + back), ("far", back)]:
            (self.root / "obj").write_text(vertices + faces)
            self.invoke("relief", "obj", name, "128", "128", "0", "0")
        a, b, far = [(self.root / name).read_bytes() for name in ("a", "b", "far")]
        self.assertEqual(a, b)
        self.assertNotEqual(a, far)
        (self.root / "obj").write_text(vertices + "f 1 2 7\n")
        self.invoke("relief", "obj", "bad", "128", "128", "0", "0", status=4)

    def test_document_themes_and_viewport_bounds(self):
        (self.root / "md").write_text("# Heading\n\nSee the **index**.\n")
        for theme in ["light", "dark"]:
            self.invoke("folio", "md", theme, "480", "360", theme)
            self.assertEqual(len(self.rows(theme + ".csv")), 1)
        self.assertNotEqual((self.root / "light-0.ppm").read_bytes(),
                            (self.root / "dark-0.ppm").read_bytes())
        self.invoke("folio", "md", "bad", "0", "360", "dark", status=2)

    def test_source_identity_spans_and_missing_input(self):
        source = "-- 测试\npub fn increment(x: u32) -> u32 { x + 1u32 }\n"
        (self.root / "a,b.fl").write_text(source)
        (self.root / "manifest").write_text("a,b.fl\n")
        self.invoke("catalog", "manifest", "out")
        symbol, = self.rows("out-symbols.csv")
        self.assertEqual(symbol[:2], ["a,b.fl", "increment"])
        start, length = map(int, symbol[4:])
        self.assertIn(b"increment", source.encode()[start:start + length])
        self.assertEqual(self.rows("out-files.csv")[0][3:], ["0"] * 4)
        (self.root / "manifest").write_text("absent.fl\n")
        self.invoke("catalog", "manifest", "bad", status=4)


if __name__ == "__main__":
    Applications.bin = Path(sys.argv.pop(1)).resolve()
    unittest.main()
