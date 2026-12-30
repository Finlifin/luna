import contextlib
import hashlib
import io
import json
from pathlib import Path
import re
import subprocess
import tempfile
import tomllib
import unittest
from threading import Barrier
from unittest.mock import patch

if __package__:
    from . import run_matrix as matrix
else:
    import run_matrix as matrix


class MatrixTests(unittest.TestCase):
    def test_compiler_replacement_cannot_mix_versions(self):
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "shared"
            snapshot = Path(tmp) / "stage1"
            source.write_bytes(b"first")
            with self.assertRaises(ValueError):
                matrix.pin_compiler(source, snapshot)
            source.chmod(0o700)
            info = matrix.pin_compiler(source, snapshot)
            source.write_bytes(b"second")
            self.assertEqual(snapshot.read_bytes(), b"first")
            self.assertEqual(info["sha256"], hashlib.sha256(b"first").hexdigest())
            self.assertEqual(snapshot.stat().st_mode & 0o777, 0o500)

    def test_only_preflight_refusals_requeue(self):
        refusal = b"[luna-safe] ABORT: MemAvailable=6000 MiB < min 6144 MiB"
        with patch.object(matrix.time, "sleep") as sleep, patch.object(matrix.subprocess, "run") as run:
            run.side_effect = [subprocess.CompletedProcess([], 99, b"", refusal),
                               subprocess.CompletedProcess([], 0, b"ok", b"")]
            self.assertEqual(matrix.invoke("luna", "test")[0], b"ok")
            sleep.assert_called_once_with(1)
            for code, log in [(137, b"KILLED"), (99, refusal + b"\n[luna-safe] exit=99")]:
                run.side_effect = [subprocess.CompletedProcess([], code, b"", log)]
                with self.assertRaises(ValueError):
                    matrix.invoke("luna", "test")

    def test_shrunk_failure_survives_long_test_output(self):
        witness = b"gc-witness DS-11 seed=42 prefix=4 shortest=true keep=[0, 3]"
        with patch.object(matrix.subprocess, "run") as run:
            run.return_value = subprocess.CompletedProcess([], 1, b"ok\n" * 2000 + witness + b"\n", b"")
            with self.assertRaises(ValueError) as failure:
                matrix.invoke("luna", "test")
            self.assertIn(witness.decode(), str(failure.exception))

    def test_owner_rejection_requires_the_right_failure(self):
        case = matrix.catalog()["ALG-019"]
        source = matrix.HERE / case.package / "reject" / case.source.name / "src/main.fl"
        log = f"[E2237] Error: requires clause violated: Id<_> == Id<_> is false\n{source}:9"
        with patch.object(matrix, "invoke") as run:
            run.return_value = (b"", log)
            self.assertEqual(matrix.check_owner_rejection("s0", case, "cache"), "E2237")
            self.assertEqual(run.call_args.kwargs["expected_exit"], 1)
            for diagnostic in [log.replace("2237", "2301"), log.replace("Id", "Int"),
                               log + "\n[E2002] unrelated", log.replace(str(source), "other.fl")]:
                run.return_value = (b"", diagnostic)
                with self.assertRaises(ValueError):
                    matrix.check_owner_rejection("s0", case, "cache")
        with patch.object(matrix.subprocess, "run") as run:
            for code in (0, 137):
                run.return_value = subprocess.CompletedProcess([], code, b"", log.encode())
                with self.assertRaises(ValueError):
                    matrix.check_owner_rejection("s0", case, "cache")

    def test_scoped_callback_cannot_return_a_borrow(self):
        case = matrix.catalog()["DS-44"]
        self.assertTrue(case.reject_escape)
        source = matrix.HERE / case.package / "reject/ds_44_escape/src/main.fl"
        lines = [
            "[E7306] Error: cannot prove `nonescaping_args` for argument 2",
            "[E7306] Error: cannot prove callback satisfies `nonescaping_args(itself)` refinement",
            "[E7304] Error: cannot pass closure returning a view borrowed from parameter #0",
        ]
        log = "".join(f"{line}\n  ╭─[ {source}:7:35 ]\n" for line in lines)
        with patch.object(matrix, "rejection_log", return_value=log) as read:
            self.assertEqual(matrix.check_escape_rejection("s0", case, "cache"),
                             ["E7304", "E7306", "E7306"])
            for wrong in (log.replace("7304", "7301"), log.replace("itself", "other"),
                          log.replace(str(source), "other.fl", 1), log + "[E2202] unrelated",
                          log[:log.index("[E7304]")], log + log):
                read.return_value = wrong
                with self.assertRaises(ValueError):
                    matrix.check_escape_rejection("s0", case, "cache")

    def test_unconsumed_linear_token_is_rejected(self):
        case = matrix.catalog()["DS-22"]
        source = matrix.HERE / case.package / "reject/ds_22_linear/src/main.fl"
        log = f"[E7409] Error: `Linear` local `pending` must be consumed exactly once\n{source}:4"
        with patch.object(matrix, "invoke") as run:
            run.return_value = (b"", log)
            self.assertEqual(matrix.check_linear_rejection("s0", case, "cache"), "E7409")
            self.assertEqual(run.call_args.kwargs["expected_exit"], 1)
            for wrong in [log.replace("7409", "2237"), log.replace("exactly once", "later"),
                          log.replace("_linear", ""), log + "\n[E2237] unrelated"]:
                run.return_value = (b"", wrong)
                with self.assertRaises(ValueError):
                    matrix.check_linear_rejection("s0", case, "cache")

    def test_pipeline_probe_requires_the_specific_error(self):
        probe = matrix.ROOT / "issues/0466-local-pipeline-profile-rejected-as-unknown-attribute/repro.fl"
        self.assertTrue(probe.is_file(), probe)
        diagnostic = f"[E2001] Error: unknown reserved attribute key `__flurry_pipeline_profile`\n{probe}:1:2"
        with patch.object(matrix, "invoke", return_value=(b"", diagnostic)) as run:
            self.assertIn("E2001", matrix.pipeline_blocker("s0", "cache"))
            self.assertEqual(run.call_args.kwargs["expected_exit"], 1)
            for bad in (diagnostic + "\n[E2237] wrong", diagnostic.replace("profile", "other"),
                        diagnostic.replace(":1:2", ":2:2"), ""):
                run.return_value = (b"", bad)
                with self.assertRaises(ValueError):
                    matrix.pipeline_blocker("s0", "cache")

    def test_partial_scan_preserves_other_requirements(self):
        case = matrix.catalog()["DS-23"]
        simd = b"(FileScope (NormalFormHeadApplication (Id Simd) (Id u32)))"
        with (patch.object(matrix, "invoke", return_value=(simd, "")) as run,
              patch.object(matrix, "scan", return_value=case.features - {"F13"}) as scan,
              patch.object(matrix, "suite_calls", return_value={"check_allocators", "check_oracle"}) as calls):
            with self.assertRaises(ValueError):
                matrix.check_features("s0", case)
            held = {}
            self.assertEqual(matrix.check_features("s0", case, held), sorted(case.features - {"F13"}))
            self.assertEqual(held, {"DS-23": ["F13"]})
            scan.return_value = case.features
            self.assertEqual(matrix.check_features("s0", case, {}), sorted(case.features))
            scan.return_value = {"F04"}
            with self.assertRaises(ValueError):
                matrix.check_features("s0", case, {})
            scan.return_value = case.features - {"F13"}
            run.return_value = (b"(FileScope (UseStatement (Id Simd)))", "")
            with self.assertRaises(ValueError):
                matrix.check_features("s0", case, {})
            run.return_value = (simd, "")
            calls.return_value = {"check_oracle"}
            with self.assertRaises(ValueError):
                matrix.check_features("s0", case, {})

    def test_one_target_can_fill_all_slots_across_packages(self):
        barrier = Barrier(4, timeout=5)
        cases = matrix.catalog()
        subset = {key: cases[key] for key in ("DS-11", "DS-23", "DS-46", "ALG-011")}

        def run(compiler, package, backend, arch, expected, *args):
            self.assertEqual({subset[key].package for key in expected}, {package})
            barrier.wait()
            if package == subset["DS-23"].package:
                raise ValueError("deliberate lane failure")
            return dict(package=package, backend=backend, isa=arch,
                        execution="linux-native", elf={"text_bytes": 1})

        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "run"
            argv = ["driver", "--stage0", matrix.sys.executable, "--scope", "stage0", "--out", str(out)]
            with patch.object(matrix.sys, "argv", argv), patch.object(matrix, "catalog", return_value=subset), \
                    patch.object(matrix, "check_tests", return_value="ok"), \
                    patch.object(matrix, "check_features", return_value=[]), \
                    patch.object(matrix, "native_run", run), contextlib.redirect_stderr(io.StringIO()), \
                    contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(matrix.main(), 1)
            summary = json.loads((out / "matrix.json").read_text())
            self.assertEqual(list(summary["compilers"]), ["stage0"])
            self.assertEqual(len(summary["reports"]), 3)
            self.assertEqual(len(summary["failures"]), 1)
            self.assertIn("deliberate lane failure", summary["failures"][0])

    def test_case_selection_preserves_package_output(self):
        cases = matrix.catalog()
        subset = {key: cases[key] for key in ("DS-11", "DS-23", "DS-25", "DS-27")}
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "run"
            argv = ["driver", "--stage0", matrix.sys.executable, "--scope", "stage0",
                    "--case", "DS-25", "--case", "DS-27", "--out", str(out)]
            package = cases["DS-25"].package
            report = dict(package=package, backend="stage0", isa="x86_64",
                          execution="linux-native", elf={"text_bytes": 1})
            with (patch.object(matrix.sys, "argv", argv), patch.object(matrix, "catalog", return_value=subset),
                  patch.object(matrix, "check_tests", return_value="ok"),
                  patch.object(matrix, "check_features", return_value=[]),
                  patch.object(matrix, "check_owner_rejection", return_value="E2237"),
                  patch.object(matrix, "native_run", return_value=report) as run,
                  contextlib.redirect_stdout(io.StringIO())):
                self.assertEqual(matrix.main(), 0)
            summary = json.loads((out / "matrix.json").read_text())
            self.assertTrue(summary["partial"])
            self.assertEqual(set(summary["tests"]), {"gc_harness", package})
            self.assertEqual(summary["selected"], ["DS-25", "DS-27"])
            self.assertEqual(set(summary["features"]), {"DS-25", "DS-27"})
            self.assertEqual(summary["owner_rejections"], {"DS-27": "E2237"})
            run.assert_called_once()
            self.assertEqual(set(run.call_args.args[4]), {"DS-23", "DS-25", "DS-27"})

    def test_explicit_missing_case_is_a_failure(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "run"
            argv = ["driver", "--stage0", matrix.sys.executable, "--scope", "stage0",
                    "--case", "DS-01", "--out", str(out)]
            absent = matrix.Case("DS-01", "absent", 2, frozenset())
            with (patch.object(matrix.sys, "argv", argv), patch.object(matrix, "check_tests", return_value="ok"),
                  patch.object(matrix, "catalog", return_value={"DS-01": absent}),
                  contextlib.redirect_stderr(io.StringIO()), contextlib.redirect_stdout(io.StringIO())):
                self.assertEqual(matrix.main(), 1)
                argv.append("--available")
                with self.assertRaises(SystemExit) as invalid:
                    matrix.main()
                self.assertEqual(invalid.exception.code, 2)
            self.assertEqual(json.loads((out / "matrix.json").read_text())["unimplemented"], ["DS-01"])

    def test_lane_coverage(self):
        full = list(matrix.lanes("full", "x86_64", "s0", "s1"))
        self.assertEqual(len(full), 8)
        for arch in ("aarch64", "x86_64"):
            self.assertIn(("s0", "stage0", arch), full)
            for backend in ("tpde", "max-opt", "llvm"):
                self.assertIn(("s1", backend, arch), full)
        self.assertEqual(list(matrix.lanes("stage0-cross", "x86_64", "s0", None)),
                         [("s0", "stage0", "x86_64"), ("s0", "stage0", "aarch64")])

    def test_catalog(self):
        cases = matrix.catalog()
        self.assertEqual([sum(c.wave == n for c in cases.values()) for n in range(1, 6)],
                         [25, 27, 37, 37, 24])
        self.assertEqual(cases["ALG-011"].features,
                         {"F01", "F03", "F04", "F06", "F11", "F12"})
        self.assertEqual(cases["DS-23"].features, {"F01", "F04", "F06", "F12", "F13"})

    def test_workspace_and_indexes_cover_all_implemented_cases(self):
        # The driver runs packages directly. Also exercise the separate
        # umbrella and index used to discover them from a fresh checkout.
        root = matrix.HERE
        by_package = {}
        for case in matrix.catalog().values():
            if (case.source / "mod.fl").is_file():
                by_package.setdefault(case.package, []).append(case.key)
        members = re.findall(r'"(gc_[a-z_]+)"', (root / "package.fl").read_text())
        self.assertCountEqual(members, [*by_package, "gc_harness"])
        index = (root / "README.md").read_text()
        rows = re.findall(r'\((gc_\w+)/README\.md\) \| ([^|]+) \|', index)
        self.assertCountEqual((name for name, _ in rows), by_package.keys())
        for name, listed in rows:
            ids = sorted(by_package[name])
            self.assertEqual(listed.split("、"), ids, name)
            package = root / name
            sections = re.findall(r"^## ((?:ALG|DS)-\d+) ", (package / "README.md").read_text(), re.M)
            self.assertEqual(sections, ids, name)
            for path in re.findall(r'path:\s*"([^"]+)"', (package / "package.fl").read_text()):
                self.assertTrue((package / path / "package.fl").is_file(), (name, path))

    def test_goldens_and_rejections_cover_the_implemented_catalog(self):
        catalog = matrix.catalog()
        keys = {k for k, c in catalog.items() if (c.source / "mod.fl").is_file()}
        goldens = tomllib.loads((matrix.HERE / "golden_digests.toml").read_text())
        self.assertEqual(keys, goldens.keys())
        for key in keys:
            case = catalog[key]
            self.assertRegex(goldens[key], r"^[0-9a-f]{64}$")
            checks = (("F02" in case.features, ""), ("F07" in case.features, "_linear"),
                      (case.reject_escape, "_escape"))
            for required, suffix in checks:
                if required:
                    root = matrix.HERE / case.package / "reject" / (case.source.name + suffix)
                    self.assertTrue((root / "package.fl").is_file(), key)
                    self.assertTrue((root / "src/main.fl").is_file(), key)

    def test_exact_output(self):
        a, b = "a" * 64, "b" * 64
        one, two = f"ALG-011 {a}\n", f"ALG-014 {b}\n"
        expected = {"ALG-014": b, "ALG-011": a}
        matrix.check_output((one + two).encode(), expected)
        for text in ["", one, two + one, one + one, one + two + "\n", one + two.upper(),
                     one + two.replace("b", "a", 1)]:
            with self.subTest(text=text), self.assertRaises(ValueError):
                matrix.check_output(text.encode(), expected)
        for invalid in [{}, {"ALG-011": "abc"}]:
            with self.assertRaises(ValueError):
                matrix.check_output(one.encode(), invalid)

    def test_missing_projects_do_not_pass(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "run"
            argv = ["driver", "--stage0", matrix.sys.executable, "--scope", "stage0", "--out", str(out)]
            with patch.object(matrix.sys, "argv", argv), patch.object(matrix, "check_tests", return_value="ok"), \
                    patch.object(matrix, "catalog", return_value={
                        "DS-01": matrix.Case("DS-01", "absent", 2, frozenset())}), \
                    contextlib.redirect_stderr(io.StringIO()), contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(matrix.main(), 1)
            self.assertIn("DS-01", json.loads((out / "matrix.json").read_text())["failures"][0])

    def test_package_test_failure_records_package_name(self):
        cases = matrix.catalog()
        subset = {"DS-11": cases["DS-11"]}
        package = subset["DS-11"].package
        report = dict(package=package, backend="stage0", isa="x86_64",
                      execution="linux-native", elf={"text_bytes": 1})

        def fail_package(_stage0, pkg, _cache):
            if pkg == package:
                raise ValueError("stage0 test exit 137\n[luna-safe] KILLED")
            return "ok"

        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "run"
            argv = ["driver", "--stage0", matrix.sys.executable, "--scope", "stage0", "--out", str(out)]
            with (patch.object(matrix.sys, "argv", argv), patch.object(matrix, "catalog", return_value=subset),
                  patch.object(matrix, "check_tests", side_effect=fail_package),
                  patch.object(matrix, "check_features", return_value=[]),
                  patch.object(matrix, "native_run", return_value=report),
                  contextlib.redirect_stderr(io.StringIO()), contextlib.redirect_stdout(io.StringIO())):
                self.assertEqual(matrix.main(), 1)
            failures = json.loads((out / "matrix.json").read_text())["failures"]
            self.assertEqual(len(failures), 1)
            self.assertTrue(failures[0].startswith(f"{package}: "))

    def test_backend_flags_qemu_and_stage1_identity(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(matrix.platform, "machine", return_value="x86_64"), \
                patch.object(matrix, "inspect_elf", return_value={}), \
                patch.object(matrix.shutil, "which", return_value="/bin/qemu-aarch64"), \
                patch.object(matrix, "invoke") as run:
            digest = "1" * 64
            for backend, level in [("tpde", 0), ("max-opt", 3), ("llvm", 2)]:
                run.reset_mock()
                run.side_effect = [(b"", ""), (f"ALG-011 {digest}\n".encode(), "")]
                matrix.native_run("s1", "gc_alg_strings", backend, "aarch64",
                                  {"ALG-011": digest}, Path(tmp), "/arm")
                build, execute = run.call_args_list
                self.assertEqual(build.args[:2], ("s1", "build"))
                self.assertIn("aarch64-unknown-linux-gnu", build.args)
                self.assertEqual(build.args[build.args.index("--backend") + 1], backend)
                self.assertEqual(build.args[build.args.index("--opt-level") + 1], str(level))
                self.assertEqual(execute.args[1:4], ("/bin/qemu-aarch64", "-L", "/arm"))
                self.assertEqual(execute.args[-1], build.args[-1])


if __name__ == "__main__":
    unittest.main()
