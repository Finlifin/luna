import json
from pathlib import Path
import tempfile
import unittest

import check


class CheckDigestTests(unittest.TestCase):
    def _make_run_dir(self, *, status: str = "completed", exit_code: int = 0, stdout: str = "", stderr: str = "") -> Path:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        d = Path(tmp.name)
        (d / "result.json").write_text(
            json.dumps(
                {
                    "status": status,
                    "exit_code": exit_code,
                    "elapsed_seconds": 3.45,
                }
            ),
            encoding="utf-8",
        )
        (d / "stdout.log").write_text(stdout, encoding="utf-8")
        (d / "stderr.log").write_text(stderr, encoding="utf-8")
        return d

    def test_compile_errors_strip_legacy_warning_spam(self):
        stderr = "\n".join(
            [
                "warning: field `base_pos` is never read",
                "  --> compiler/lex/src/lexer.rs:24:5",
                "   |",
                "24 |     base_pos: BytePos,",
                "   |     ^^^^^^^^",
                "",
                "warning: `lex` (lib) generated 1 warning",
                "error[E0425]: cannot find value `foo` in this scope",
                "  --> compiler/fcu_elab/src/exprs.rs:10:9",
                "   |",
                "10 |         foo",
                "   |         ^^^ not found in this scope",
                "",
                "error: could not compile `fcu_elab` (lib) due to 1 previous error",
            ]
        )
        d = self._make_run_dir(exit_code=101, stderr=stderr)
        digest = check.format_digest(cargo_tail=["check", "-p", "fcu_elab"], code=101, directory=d)
        self.assertIn("FAIL (completed)", digest)
        self.assertIn("warnings: lex(lib):1", digest)
        self.assertNotIn("base_pos", digest)
        self.assertIn("error[E0425]: cannot find value `foo`", digest)
        self.assertIn("could not compile `fcu_elab`", digest)

    def test_nocapture_test_failure_surfaces_panic_and_summary(self):
        stdout = "\n".join(
            [
                "",
                "running 2 tests",
                "test good_case ... ok",
                "test bad_case ... FAILED",
                "",
                "failures:",
                "",
                "failures:",
                "    bad_case",
                "",
                "test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.23s",
            ]
        )
        stderr = "\n".join(
            [
                "warning: unused variable: `x`",
                "  --> compiler/lex/src/lexer.rs:1:1",
                "",
                "warning: `lex` (lib) generated 1 warning",
                "    Finished `test` profile [unoptimized] target(s) in 0.68s",
                "     Running tests/fcu_contract_parity_e2e.rs (target/out/bin)",
                "",
                "thread 'bad_case' (42) panicked at compiler/luna/tests/fcu_contract_parity_e2e.rs:99:5:",
                "assertion `left == right` failed: expected 1, got 2",
                "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace",
                "error: test failed, to rerun pass `-p luna --test fcu_contract_parity_e2e`",
            ]
        )
        d = self._make_run_dir(exit_code=101, stdout=stdout, stderr=stderr)
        digest = check.format_digest(
            cargo_tail=["test", "-p", "luna", "--test", "fcu_contract_parity_e2e", "--", "--nocapture"],
            code=101,
            directory=d,
        )
        self.assertIn("test bad_case ... FAILED", digest)
        self.assertIn("test result: FAILED. 1 passed; 1 failed", digest)
        self.assertIn("thread 'bad_case' (42) panicked", digest)
        self.assertIn("assertion `left == right` failed", digest)
        self.assertNotIn("unused variable: `x`", digest)

    def test_passing_nocapture_surfaces_metrics_and_zero_warnings_for_targeted_crate(self):
        stdout = "\n".join(
            [
                "running 1 test",
                "[fcu] complex_json_bench warm 8t = 242.5ms",
                "test complex_json_bench ... ok",
                "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.00s",
            ]
        )
        stderr = "\n".join(
            [
                "    Finished `test` profile [unoptimized] target(s) in 0.42s",
                "     Running tests/fcu_sysroot_e2e.rs (target/out/bin)",
            ]
        )
        d = self._make_run_dir(exit_code=0, stdout=stdout, stderr=stderr)
        digest = check.format_digest(
            cargo_tail=["test", "-p", "luna", "--test", "fcu_sysroot_e2e", "--", "--nocapture"],
            code=0,
            directory=d,
        )
        self.assertIn("PASS (exit=0, 3.45s)", digest)
        self.assertIn("warnings: 0", digest)
        self.assertIn("[fcu] complex_json_bench warm 8t = 242.5ms", digest)
        self.assertIn("test result: ok. 1 passed; 0 failed", digest)


if __name__ == "__main__":
    unittest.main()
