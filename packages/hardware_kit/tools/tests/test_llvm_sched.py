"""Structural tests, plus optional full replay against cached LLVM 21.1.8 outputs."""

from collections import Counter
import os
from pathlib import Path
import tempfile
import unittest

from upstream import llvm_sched as mc


class ScheduleTests(unittest.TestCase):
    def test_entry_points(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            target = root / "llvm/lib/Target/Example"
            target.mkdir(parents=True)
            cmake = target / "CMakeLists.txt"
            forms = [
                "set(LLVM_TARGET_DEFINITIONS Primary.td)",
                "tablegen(LLVM Subtarget.inc -gen-subtarget)",
                "tablegen(LLVM Instr.inc -gen-instr-info)",
                "set(LLVM_TARGET_DEFINITIONS Global.td)",
                "tablegen(LLVM Global.inc -gen-global-isel)",
                "set(LLVM_TARGET_DEFINITIONS Secondary.td)",
                "tablegen(LLVM OtherInstr.inc -gen-instr-info)",
                "tablegen(LLVM OtherSubtarget.inc -gen-subtarget)",
            ]
            cmake.write_text("\n".join(forms))
            self.assertEqual(list(mc._entries(root, "Example")),
                             [("Primary", ""), ("Secondary", "Secondary.")])
            cmake.write_text("\n".join(forms[:-1]))
            with self.assertRaises(ValueError):
                list(mc._entries(root, "Example"))

    def test_classes(self):
        rows = """
  {DBGFIELD(1) 8191, false, false, false, 0, 0, 0, 0, 0, 0},
  {DBGFIELD(/*Zero*/ 17) 0, true, true, false, 0, 1, 0, 1, 0, 1}, // #1
  {DBGFIELD(/*Variable*/ 21) 8190, false, false, false, 0, 0, 0, 0, 0, 0}, // #2
"""
        tables = {"write_resource": [{"resource": 1}], "write_latency": [{"cycles": 0}],
                  "read_advance": [{"cycles": -1}]}
        invalid, zero, variant = list(mc._classes("Model", rows, 3, tables, 2))
        self.assertEqual(invalid[2]["status"], "invalid")
        self.assertEqual(zero[2]["micro_ops"], 0)
        self.assertEqual(zero[2]["write_latency"], [0, 1])
        self.assertEqual(variant[2]["status"], "variant")
        self.assertIsNone(variant[2]["micro_ops"])
        with self.assertRaises(ValueError):
            list(mc._classes("Model", rows, 3, tables, 1))
        tables["read_advance"] = []
        with self.assertRaises(ValueError):
            list(mc._classes("Model", rows, 3, tables, 2))

    def test_opcode_ids(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "sample.inc"
            desc = """    A = 0,
    B = 1,
    INSTRUCTION_LIST_END = 2
    { 1, 2, 1, 4, 7, 0, 0, 0, Base + 0, 0|(1ULL<<MCID::MayLoad), 0x1ULL },  // Inst #1 = B
    { 0, 1, 0, 0, 0, 0, 0, 0, Base + 0, 0, 0x0ULL },  // Inst #0 = A
"""
            path.write_text(desc)
            b, a = list(mc._opcodes(path))
            self.assertEqual((b[1], b[2]["sched_class"], b[2]["flags"]), ("B", 7, ["MayLoad"]))
            self.assertEqual(a[2]["id"], 0)
            for broken in (desc.replace("#1 = B", "#1 = A"), desc.split("    { 0,")[0]):
                path.write_text(broken)
                with self.assertRaises(ValueError):
                    list(mc._opcodes(path))

    @unittest.skipUnless(os.environ.get("LLVM_MC_CACHE"), "set LLVM_MC_CACHE to replay all TableGen outputs")
    def test_llvm_21_1_8(self):
        root = Path(os.environ.get("LLVM_PROJECT", Path.home() / "gitsrc/llvm-project"))
        cache = Path(os.environ["LLVM_MC_CACHE"])
        counts = Counter()
        x86 = {}
        for directory in sorted((root / "llvm/lib/Target").iterdir()):
            if not directory.is_dir() or not (directory / "CMakeLists.txt").exists():
                continue
            seen = set()
            for kind, key, value in mc.cached_records(root, directory.name, cache):
                self.assertNotIn((kind, key), seen)
                seen.add((kind, key))
                counts[kind] += 1
                if directory.name == "X86":
                    x86[kind, key] = value
        self.assertEqual(counts["mc.opcode"] + counts["R600.mc.opcode"], 135956)
        self.assertEqual(counts["mc.class"], 239771)
        self.assertEqual(counts["mc.flag"] + counts["R600.mc.flag"], 1875)
        for name in ("avx512f", "avx2", "sse2"):
            self.assertIn(x86["mc.flag", name]["bit"], x86["mc.cpu", "znver4"]["feature_closure"])
        self.assertNotIn(x86["mc.flag", "avx512f"]["bit"], x86["mc.cpu", "skylake"]["feature_closure"])
        model = x86["mc.cpu", "znver4"]["model"]
        self.assertEqual(model, x86["mc.cpu", "znver5"]["model"])
        self.assertEqual(x86["mc.model", model]["issue_width"], 6)
        imul = x86["mc.opcode", "IMUL64rr"]
        desc = x86["mc.class", f"{model}/{imul['sched_class']}"]
        self.assertEqual((desc["micro_ops"], desc["name"]), (1, "WriteIMul64Reg"))
        latency, size = desc["write_latency"]
        self.assertEqual((size, x86["mc.write_latency", str(latency)]["cycles"]), (1, 3))
        index, size = desc["write_resource"]
        resources = [x86["mc.write_resource", str(i)]["resource"] for i in range(index, index + size)]
        self.assertIn("Zn4ALU1", [x86["mc.resource", f"{model}/{i}"]["name"] for i in resources])
        xor = x86["mc.opcode", "XOR64rr"]
        self.assertEqual(x86["mc.class", f"{model}/{xor['sched_class']}"]["status"], "variant")


if __name__ == "__main__":
    unittest.main()
