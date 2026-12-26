"""Run one arm64 macOS suite over SSH. Called through luna_safe by run_matrix."""
from hashlib import sha256
from pathlib import Path
import shlex
import subprocess
import sys

# All paths are created on the remote machine. Pass only the executable bytes
# on stdin. Keep stdout exclusive to the protocol produced by the test suite.
_RUN = r"""
set -eu
test "$(uname -sm)" = "Darwin arm64"
umask 077
dir=$(mktemp -d /tmp/flurry-grand.XXXXXXXX)
trap 'rm -f "$dir/suite" && rmdir "$dir"' EXIT
cat > "$dir/suite"
actual=$(shasum -a 256 "$dir/suite")
test "${actual%% *}" = "$1"
chmod 700 "$dir/suite"
ulimit -c 0
ulimit -t 60
"$dir/suite" </dev/null
"""


def run(host: str, executable: Path):
    with executable.open("rb") as source:
        digest = sha256(source.read()).hexdigest()
        source.seek(0)
        return subprocess.run(
            ["ssh", "-T", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes",
             "-o", "ConnectTimeout=10", "--", host, f"/bin/sh -c {shlex.quote(_RUN)} sh {digest}"],
            stdin=source,
        ).returncode


if __name__ == "__main__":
    sys.exit(run(sys.argv[1], Path(sys.argv[2])))
