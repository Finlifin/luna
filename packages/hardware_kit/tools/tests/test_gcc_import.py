"""Exercise the offline GCC adapter with synthetic input, without a checkout."""
import json
from pathlib import Path
import tempfile
import unittest

from upstream.gcc_import import records, targets


class GccImportTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.config = self.root / "gcc/config"
        self.config.mkdir(parents=True)

    def put(self, name, text):
        path = self.config / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    def test_md_unexpanded_patterns(self):
        self.put("arch/nested/insn.md", r"""; (comment)
   (define_insn "a<mode>" [(set:DI (reg 1) (plus:DI (reg 2) (reg 3)))]
     "C && test(\";\")" { if (x) { emit (); } return "\\n"; }
     [(set_attr "kind" "alu")]) /* comment ( ] */
(include "features.md") (define_split [] "" [] "")
(define_insn_reservation "add" 3 (eq_attr "type" "alu") "u0|u1")
(define_bypass 1 "add" "add" "guard")
(future "<x>" [a b])
""")
        data = list(records(self.root, "arch"))
        self.assertEqual([k for k, _, _ in data], [
            "define_insn", "include", "define_split", "define_insn_reservation",
            "define_bypass", "future", "source"])
        insn = data[0][2]
        self.assertEqual((insn["name"], insn["line"], insn["column"]), ("a<mode>", 2, 4))
        self.assertEqual(insn["args"][1][1][1], "set:DI")
        self.assertEqual(insn["args"][2], ["string", r'C && test(\";\")'])
        self.assertEqual(insn["args"][3], ["brace", r' if (x) { emit (); } return "\\n"; '])
        self.assertEqual(insn["args"][4][1][1], "set_attr")
        self.assertEqual(data[4][2]["name"], "add->add")
        self.assertEqual(data[-1][2]["count"], 6)
        self.assertEqual(data, list(records(self.root, "arch")))
        json.dumps(data)

    def test_reject_partial_md(self):
        for bad in ['(def "truncated)', "(def {open)", "(def [a)", "()",
                    "trailing", "/* open", "(ok)\x00"]:
            with self.subTest(bad=bad):
                self.put("arch/input.md", bad)
                with self.assertRaisesRegex(ValueError, r"input\.md:1:\d+:"):
                    list(records(self.root, "arch"))

    def test_all_directories_and_duplicate_directives(self):
        self.put("arch/a.md.in", '(define_attr "type" "") (define_attr "type" "")')
        self.put("arch/b.md", '(define_attr "type" "")')
        self.put("../common/config/sibling/test.h", "#define TABLE 1")
        self.put("common.opt", "; Heading\n\nTarget\nVar(a)\n")
        self.put("arch/t-platform", "unparsed")
        self.assertEqual(targets(self.root), ["arch", "common", "sibling"])
        with self.assertRaises(ValueError):
            list(records(self.root, "../arch"))
        data = list(records(self.root, "arch"))
        self.assertEqual(len({key for kind, key, _ in data if kind == "define_attr"}), 3)
        self.assertEqual({v["mode"] for k, _, v in data if k == "source"},
                         {"md", "md_template", "lines"})
        self.assertEqual(next(records(self.root, "common"))[2]["fields"], ["Var(a)"])

    def test_native_data_is_not_executed(self):
        self.put("arch/cpus.def", r'''
/* CORE(fake) */
#if A
CORE("test", (A, B),
     F("x)/*", 2))
#else
CORE("test", (C), 0)
#endif''')
        self.put("arch/tuning.h", r'''
#define EXTRA(x) \
  foo(x, y)
static const unsigned tuning[] = { 2, { 1, 3 }, ALU(1, 2) };
const core cores[] = { {"test", A}, {"other", B} };
enum kind { A, B = F(1, 3) };
''')
        data = {}
        for k, _, v in records(self.root, "arch"):
            data.setdefault(k, []).append(v)
        self.assertEqual([d["name"] for d in data["def"]], ["test", "test"])
        self.assertEqual(data["def"][0]["args"], ['"test"', "(A, B)", 'F("x)/*", 2)'])
        self.assertIn("foo(x, y)", data["c_macro"][0]["body"])
        self.assertEqual(data["c_initializer"][0]["fields"], ["2", "{ 1, 3 }", "ALU(1, 2)"])
        self.assertEqual(data["c_enum"][0]["fields"], ["A", "B = F(1, 3)"])
        self.assertEqual([d["name"] for d in data["c_row"]], ["test", "other"])

    def test_non_c_definitions(self):
        self.put("arm/arm-cpus.in", "define feature foo\nbegin cpu a\n isa foo\nend cpu a\n")
        self.put("rs6000/rs6000-builtins.def", "[always]\n  void run ();\n    RUN id {}")
        self.assertEqual(next(v for k, _, v in records(self.root, "arm") if k == "arm_cpu")["fields"],
                         ["isa foo"])
        builtin = next(v for k, _, v in records(self.root, "rs6000") if k == "rs6000_builtin")
        self.assertEqual((builtin["name"], builtin["attributes"]), ("run", "RUN id {}"))


if __name__ == "__main__":
    unittest.main()
