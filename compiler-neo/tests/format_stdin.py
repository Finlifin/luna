"""Check the formatter's public stdin contract, including VS Code's fallback argv."""

import argparse
import subprocess
import tempfile
from pathlib import Path


def check(binary: Path, cwd: Path) -> None:
    project = cwd / "project with spaces"
    live = project / "src/live.fl"
    virtual = project / "src/virtual.fl"
    ignored = project / "vendor/third_party.fl"
    live.parent.mkdir(parents=True)
    (project / "flurryfmt.fl").write_text('.tab_spaces 2,\n.ignore ["vendor/**"],\n')
    disk = "fn disk(){1}\n"
    live.write_text(disk)
    source = "fn demo(){call()}\n"
    formatted = "fn demo() {\n  call()\n}\n"

    def run(*args, code=0, stdin=source):
        result = subprocess.run(
            [binary, "fmt", *args],
            input=stdin, cwd=cwd, capture_output=True, text=True, timeout=10,
        )
        assert live.read_text() == disk, args
        assert not virtual.exists() and not ignored.exists(), args
        assert result.returncode == code, (args, result)
        return result.stdout

    assert run("--emit", "stdout", "--stdin-filepath", live, "-") == formatted
    assert run("-", "--stdin-filepath", virtual) == formatted
    assert run("--emit", "files", "--stdin-filepath", live.relative_to(cwd), "-") == formatted
    assert run("--stdin-filepath", ignored, "-") == source
    assert run("-", "--check", "--stdin-filepath", ignored) == ""
    assert run("--check", "--stdin-filepath", live, "-", stdin=formatted) == ""
    assert str(virtual) in run("--check", "--stdin-filepath", virtual, "-", code=1)
    assert run("--check", "-l", "--stdin-filepath", live, "-", code=1) == f"{live}\n"

    for args in [
        ("--stdin-filepath", virtual),
        ("--stdin-filepath", virtual, live),
        (live, "-"),
        ("-", live),
        ("-", "-"),
    ]:
        run(*args, code=2)

    # Anonymous stdin discovers the style, but has no filename to ignore.
    (cwd / "flurryfmt.fl").write_text('.tab_spaces 2,\n.ignore ["*"],\n')
    assert run("-") == formatted


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    options = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="luna-fmt-stdin-") as root:
        check(options.binary.resolve(), Path(root))
    print("fmt stdin CLI passed")
