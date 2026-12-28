#!/usr/bin/env python3
"""Verify native test dispatch, per-test isolation and package-level linking."""
import argparse
import os
from pathlib import Path
import re
import subprocess
import tempfile


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--luna", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="luna-test-link-") as temp:
        root = Path(temp)
        log = root / "links"
        linker = root / "linker"
        linker.write_text('#!/bin/sh\nset -eu\necho link >>"$LINK_LOG"\nexec cc "$@"\n')
        linker.chmod(0o700)
        source = root / "dispatch.fl"
        names = [f"case_{i:03d}" for i in range(133)]
        source.write_text("".join(
            "test " + name + " { " + ("std.process.exit(37i32);" if i == 64 else "") + " }\n"
            for i, name in enumerate(names)
        ))

        def run(*options, status=0):
            log.write_text("")
            result = subprocess.run(
                [args.luna.resolve(), "test", source, "--linker", linker,
                 "--cache-dir", root / "cache", "--sysroot", "library", "-j", "2", *options],
                env=dict(os.environ, LINK_LOG=str(log)), capture_output=True, text=True,
                timeout=120,
            )
            output = result.stdout + result.stderr
            assert result.returncode == status, output
            return output, len(log.read_text().splitlines())

        listed, links = run("--list")
        assert links == 0 and listed.splitlines() == names, listed
        empty, links = run("--filter=missing")
        assert links == 0 and "133 filtered out" in empty, empty
        filtered, links = run("--filter=case_132")
        assert links == 1 and "1 passed; 0 failed; 132 filtered out" in filtered, filtered
        complete, links = run(status=1)
        reports = re.findall(r"^test (case_\d+) \.\.\. (ok|FAILED)", complete, re.M)
        expected = [(name, "FAILED" if i == 64 else "ok") for i, name in enumerate(names)]
        assert reports == expected and "exit code 37" in complete, complete
        assert links == 1, f"linked one package {links} times"
        parallel, links = run("--test-threads=2", status=1)
        assert links == 1 and re.findall(r"^test (case_\d+) \.\.\. (ok|FAILED)", parallel, re.M) == expected, parallel
        assert "exit code 37" in parallel, parallel

        # Neither test can finish before its peer starts. The timeout
        # bounds the failure mode if the dispatch is accidentally serial.
        source.write_text("".join(
            f'test meet_{i} {{\n'
            f'    std.fs.write_str("{root}/ready-{i}", "ok").unwrap();\n'
            f'    while not std.fs.path_exists("{root}/ready-{1-i}") {{\n'
            '        std.sync.thread.yield_now();\n'
            '    }\n'
            '}\n'
            for i in range(2)
        ))
        paired, links = run("--test-threads=2", "--timeout-ms=5000")
        assert links == 1 and "2 passed; 0 failed" in paired, paired
        for i in range(2):
            (root / f"ready-{i}").unlink()
        limited, links = run("--test-threads=1", "--timeout-ms=500", status=1)
        assert links == 1 and "timed out after 500 ms" in limited, limited
        assert "1 passed; 1 failed" in limited, limited
        print("One link, isolated tests, ordered parallel reports and serial timeout passed")


if __name__ == "__main__":
    main()
