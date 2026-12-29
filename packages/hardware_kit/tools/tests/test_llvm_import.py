import io
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from upstream import llvm_import


class TableGenDumpTests(unittest.TestCase):
    def test_buffer_boundaries_and_instance_lists(self):
        data = {
            "!tablegen_json_version": 1,
            "!instanceof": {"Empty": [], "Class": ["anonymous_0"]},
            "anonymous_0": {
                "!name": "anonymous_0",
                "!fields": ["payload"],
                "!anonymous": True,
                "!superclasses": ["Class"],
                "!locs": ["entry.td:15"],
                "payload": [None, -14, {"kind": "varbit", "index": 7}],
                "large": 'Ω"\\' * 600000,
            },
        }
        stream = io.StringIO(json.dumps(data, ensure_ascii=False))
        records = list(llvm_import._read(stream, "Extra."))
        self.assertEqual(records, [
            ("Extra.meta", "!tablegen_json_version", 1),
            ("Extra.class", "Empty", []),
            ("Extra.class", "Class", ["anonymous_0"]),
            ("Extra.def", "anonymous_0", data["anonymous_0"]),
        ])

    def test_malformed_dumps(self):
        start = '{"!tablegen_json_version":1,"!instanceof":{}'
        for text in [
            '{}',
            start,
            start + '} garbage',
            start + ',"!instanceof":{}}',
            start + ',"def":{"!name":"other"}}',
            start + ',"\\u0000":{"!name":"\\u0000"}}',
            start.replace(':1,', ':2,') + '}',
            start.replace(':{}', ':{"A":null}') + '}',
        ]:
            with self.subTest(text=text), self.assertRaises(ValueError):
                list(llvm_import._read(io.StringIO(text), ""))

    def test_unknown_entry_is_an_error(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            directory = root / "llvm/lib/Target/Unexpected"
            directory.mkdir(parents=True)
            (directory / "a.td").touch()
            (directory / "CMakeLists.txt").write_text("set(LLVM_TARGET_DEFINITIONS ${INPUT})")
            with self.assertRaises(ValueError):
                llvm_import.targets(root)

    def test_low_memory(self):
        with patch.object(Path, "read_text", return_value="MemTotal: 1000 kB\nMemAvailable: 99 kB\n"):
            with self.assertRaises(MemoryError):
                llvm_import._check_memory()

    @unittest.skipUnless(shutil.which("llvm-tblgen-21"), "requires LLVM 21 TableGen")
    def test_round_trip_all_entries(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            llvm = root / "llvm"
            folder = Path("lib/Target/Sample")
            directory = llvm / folder
            directory.mkdir(parents=True)
            (llvm / "include").mkdir()
            (directory / "CMakeLists.txt").write_text(
                "set(LLVM_TARGET_DEFINITIONS Primary.td)\n"
                "set(LLVM_TARGET_DEFINITIONS Secondary.td)\n"
            )
            (directory / "Primary.td").write_text(
                'class Empty; class Node { int cost = ?; }\n'
                'def A : Node; def : Node { Node Ref = A; }\n'
            )
            (directory / "Secondary.td").write_text('include "Primary.td"\ndef B : Node;\n')
            self.assertEqual(llvm_import.targets(root), ["Sample"])
            records = list(llvm_import.records(root, "Sample"))
            self.assertEqual(len(records), len({(kind, key) for kind, key, _ in records}))
            for prefix, entry in [("", "Primary.td"), ("Secondary.", "Secondary.td")]:
                raw = subprocess.check_output([
                    "llvm-tblgen-21", "--dump-json", "-I", "include", "-I", str(folder),
                    str(folder / entry),
                ], cwd=llvm)
                restored = {k: v for kind, k, v in records if kind in (prefix + "def", prefix + "meta")}
                restored["!instanceof"] = {k: v for kind, k, v in records if kind == prefix + "class"}
                self.assertEqual(restored, json.loads(raw))


if __name__ == "__main__":
    unittest.main()
