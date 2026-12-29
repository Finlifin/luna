"""Import every LLVM target's TableGen v1 JSON dump, one definition at a time.

The first LLVM_TARGET_DEFINITIONS in each target's CMakeLists.txt is the
primary dataset. Additional TableGen invocations have separate namespaces,
even when they include the primary input, because their anonymous record
numbers and class memberships can differ.
"""

from collections.abc import Iterator
import json
from pathlib import Path
import re
import subprocess
import tempfile
import time
from typing import TextIO

Record = tuple[str, str, object]
_ENTRY = re.compile(
    r'^[ \t]*set\(\s*LLVM_TARGET_DEFINITIONS\s+"?([\w.-]+\.td)"?\s*\)',
    re.MULTILINE,
)


def targets(root: Path) -> list[str]:
    """Return target directory names, including experimental backends."""
    base = root / "llvm/lib/Target"
    result = []
    for directory in sorted(base.iterdir()):
        if directory.is_dir() and any(directory.rglob("*.td")):
            _entries(directory)
            result.append(directory.name)
    if not result:
        raise ValueError(f"no LLVM targets found in {base}")
    return result


def _entries(directory: Path) -> list[str]:
    cmake = (directory / "CMakeLists.txt").read_text(encoding="utf-8")
    names = _ENTRY.findall(cmake)
    if not names or len(names) != len(re.findall(r"(?m)^\s*set\(\s*LLVM_TARGET_DEFINITIONS\b", cmake)):
        raise ValueError(f"unrecognized LLVM_TARGET_DEFINITIONS in {directory}")
    return list(dict.fromkeys(names))


class _Reader:
    """Keep the working buffer proportional to the largest record or class."""

    def __init__(self, stream: TextIO):
        self.stream = stream
        self.decoder = json.JSONDecoder()
        self.buffer = ""
        self.pos = 0

    def _fill(self) -> bool:
        self.buffer = self.buffer[self.pos:]
        self.pos = 0
        chunk = self.stream.read(max(1 << 20, len(self.buffer)))
        self.buffer += chunk
        return bool(chunk)

    def _peek(self) -> str:
        while True:
            self.pos = json.decoder.WHITESPACE.match(self.buffer, self.pos).end()
            if self.pos < len(self.buffer):
                return self.buffer[self.pos]
            if not self._fill():
                return ""

    def _expect(self, token: str) -> None:
        if self._peek() != token:
            raise ValueError(f"expected {token!r} in TableGen JSON")
        self.pos += 1

    def value(self) -> object:
        if not self._peek():
            raise ValueError("missing value in TableGen JSON")
        while True:
            try:
                obj, end = self.decoder.raw_decode(self.buffer, self.pos)
            except json.JSONDecodeError:
                if not self._fill():
                    raise
                continue
            if end == len(self.buffer) and isinstance(obj, int) and self._fill():
                continue
            self.pos = end
            return obj

    def keys(self) -> Iterator[str]:
        self._expect("{")
        seen = set()
        if self._peek() != "}":
            while True:
                key = self.value()
                if not isinstance(key, str) or "\0" in key or key in seen:
                    raise ValueError(f"invalid or duplicate TableGen key {key!r}")
                seen.add(key)
                self._expect(":")
                yield key
                if self._peek() != ",":
                    break
                self.pos += 1
        self._expect("}")


def _read(stream: TextIO, prefix: str) -> Iterator[Record]:
    reader = _Reader(stream)
    version = classes = False
    for name in reader.keys():
        if name == "!instanceof":
            classes = True
            for cls in reader.keys():
                members = reader.value()
                if not isinstance(members, list):
                    raise ValueError(f"invalid instance list for {cls}")
                yield prefix + "class", cls, members
        elif name == "!tablegen_json_version":
            value = reader.value()
            if type(value) is not int or value != 1:
                raise ValueError(f"unsupported TableGen JSON version {value!r}")
            version = True
            yield prefix + "meta", name, value
        else:
            obj = reader.value()
            if not isinstance(obj, dict) or obj.get("!name") != name:
                raise ValueError(f"invalid TableGen definition {name!r}")
            yield prefix + "def", name, obj
    if not (version and classes) or reader._peek():
        raise ValueError("incomplete or trailing TableGen JSON")


def _check_memory() -> None:
    # Large targets retain their full LLVM JSON tree in the child process.
    try:
        lines = Path("/proc/meminfo").read_text().splitlines()
    except FileNotFoundError:
        return
    memory = {k: int(v.split()[0]) for k, v in (line.split(":", 1) for line in lines)}
    if memory["MemAvailable"] * 10 < memory["MemTotal"]:
        raise MemoryError("llvm-tblgen requires at least 10% available memory")


def _dump(llvm: Path, folder: Path, entry: str, dump: TextIO) -> None:
    cmd = ["llvm-tblgen-21", "--dump-json", "-I", "include", "-I", str(folder), str(folder / entry)]
    _check_memory()
    deadline = time.monotonic() + 600
    with subprocess.Popen(cmd, cwd=llvm, stdout=dump) as proc:
        try:
            while proc.poll() is None:
                try:
                    proc.wait(timeout=0.25)
                except subprocess.TimeoutExpired:
                    _check_memory()
                    if time.monotonic() >= deadline:
                        raise subprocess.TimeoutExpired(cmd, 600)
            if proc.returncode:
                raise subprocess.CalledProcessError(proc.returncode, cmd)
        finally:
            if proc.poll() is None:
                proc.kill()


def records(root: Path, target: str) -> Iterator[Record]:
    """Yield (kind, name, value), preserving all fields and original names."""
    if not re.fullmatch(r"[A-Za-z0-9_]+", target):
        raise ValueError(f"invalid target name {target!r}")
    llvm = root / "llvm"
    folder = Path("lib/Target") / target
    for index, entry in enumerate(_entries(llvm / folder)):
        prefix = Path(entry).stem + "." if index else ""
        # Let TableGen finish before decoding so its peak memory is released.
        with tempfile.TemporaryFile(mode="w+", encoding="utf-8") as dump:
            _dump(llvm, folder, entry, dump)
            dump.seek(0)
            yield from _read(dump, prefix)
