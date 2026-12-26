"""Mach-O checks and native ARM64 execution protocol."""
from hashlib import sha256
from pathlib import Path
import struct
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

if __package__:
    from . import macos_runner, run_matrix
    from .artifact import inspect_macho
else:
    import macos_runner
    import run_matrix
    from artifact import inspect_macho


def executable():
    data = bytearray(256)
    struct.pack_into("<8I", data, 0, 0xFEEDFACF, 0x0100000C, 0, 2, 3, 200, 0, 0)
    struct.pack_into("<II16s4Q4I", data, 32, 0x19, 152, b"__TEXT", 4096, 256, 0, 256, 5, 5, 1, 0)
    struct.pack_into("<16s16sQQII", data, 104, b"__text", b"__TEXT", 4096 + 240, 16, 240, 2)
    struct.pack_into("<IIQQ", data, 184, 0x80000028, 24, 244, 0)
    struct.pack_into("<6I", data, 208, 0x32, 24, 1, 15 << 16, 0, 0)
    return data


class MacTests(unittest.TestCase):
    def test_load_commands(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "suite"
            path.write_bytes(executable())
            report = inspect_macho(path)
            self.assertEqual(report["min_macos"], "15.0.0")
            self.assertEqual(report["text_bytes"], 16)
            self.assertEqual(report["text_sha256"], sha256(bytes(16)).hexdigest())
            for offset, value in [(4, 7), (20, 256), (36, 64), (92, 1), (152, 0),
                                  (192, 239), (192, 256), (216, 2)]:
                with self.subTest(offset=offset, value=value), self.assertRaises(ValueError):
                    data = executable()
                    struct.pack_into("<I", data, offset, value)
                    path.write_bytes(data)
                    inspect_macho(path)

    def test_macos_lane(self):
        with TemporaryDirectory() as tmp, patch.object(run_matrix, "invoke") as invoke, \
                patch.object(run_matrix, "inspect_macho", return_value={"text_bytes": 16}):
            digest = "a" * 64
            invoke.side_effect = [(b"", ""), (f"ALG-015 {digest}\n".encode(), "")]
            report = run_matrix.native_run("s1", "pkg", "max-opt", "aarch64",
                                           {"ALG-015": digest}, Path(tmp), None, "mac")
            build, run = invoke.call_args_list
            self.assertIn("apple-m1", build.args)
            self.assertIn("aarch64-apple-darwin", build.args)
            self.assertIn("max-opt", build.args)
            self.assertEqual(run.args[-2:], ("mac", build.args[-1]))
            self.assertEqual(report["execution"], "macos-native")
            self.assertNotIn("elf", report)

    def test_upload_and_exit_status(self):
        def receive(argv, stdin):
            self.assertEqual(argv[-2], "mac")
            self.assertIn("StrictHostKeyChecking=yes", argv)
            self.assertEqual(stdin.read(), executable())
            self.assertTrue(argv[-1].endswith(sha256(executable()).hexdigest()))
            return macos_runner.subprocess.CompletedProcess(argv, 7)

        with TemporaryDirectory() as tmp, patch.object(macos_runner.subprocess, "run", receive):
            path = Path(tmp) / "suite"
            path.write_bytes(executable())
            self.assertEqual(macos_runner.run("mac", path), 7)
