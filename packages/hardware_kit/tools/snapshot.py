"""Offline writer for hardware_kit's target-local, little-endian value graph."""

from hashlib import sha256
from pathlib import Path
from struct import Struct, pack
from tempfile import NamedTemporaryFile

MAGIC = b"FHWDB\x01\r\n"
HEADER = Struct("<8s6I")
ENTRY = Struct("<III")
PREFIX = Struct("<BI")


class Snapshot:
    """Intern equal nodes including entire vectors and records within one shard."""

    def __init__(self):
        self.data = bytearray(HEADER.size)
        self.pool = {}
        self.strings = {}
        self.index = {}

    def intern(self, encoded):
        offset = self.pool.get(encoded)
        if offset is None:
            offset = len(self.data)
            self.data.extend(encoded)
            self.pool[encoded] = offset
        return offset

    def string(self, value):
        offset = self.strings.get(value)
        if offset is None:
            encoded = value.encode("utf-8")
            offset = self.intern(PREFIX.pack(4, len(encoded)) + encoded)
            self.strings[value] = offset
        return offset

    def node(self, value):
        if isinstance(value, str):
            return self.string(value)
        if value is None:
            return self.intern(b"\0")
        if isinstance(value, bool):
            return self.intern(b"\2" if value else b"\1")
        if isinstance(value, int):
            digits = str(value).encode("ascii")
            return self.intern(PREFIX.pack(3, len(digits)) + digits)
        if isinstance(value, list):
            items = [self.node(item) for item in value]
            return self.intern(PREFIX.pack(5, len(items)) + pack(f"<{len(items)}I", *items))
        if isinstance(value, dict):
            cells = []
            for name in sorted(value):
                cells.append(self.string(name))
                cells.append(self.node(value[name]))
            return self.intern(PREFIX.pack(6, len(value)) + pack(f"<{len(cells)}I", *cells))
        raise TypeError(f"unsupported hardware value {type(value)}")

    def add(self, kind, key, value):
        if (kind, key) in self.index:
            raise ValueError(f"duplicate record {kind!r} {key!r}")
        self.index[kind, key] = self.string(kind), self.string(key), self.node(value)

    def finish(self, project, target, revision):
        metadata = [self.string(s) for s in (project, target, revision)]
        start = len(self.data)
        for name in sorted(self.index):
            self.data.extend(ENTRY.pack(*self.index[name]))
        HEADER.pack_into(self.data, 0, MAGIC, len(self.data), start, len(self.index), *metadata)
        return self.data


def publish(path: Path, data):
    """Do not expose partial output or mutate a snapshot being read."""
    path.parent.mkdir(parents=True, exist_ok=True)
    with NamedTemporaryFile(dir=path.parent, delete=False) as output:
        temp = Path(output.name)
        try:
            output.write(data)
            output.close()
            temp.replace(path)
        finally:
            temp.unlink(missing_ok=True)


def write_shard(path: Path, project, target, revision, records):
    snapshot = Snapshot()
    for kind, key, value in records:
        snapshot.add(kind, key, value)
    if not snapshot.index:
        raise ValueError(f"no records for {project}/{target}")
    data = snapshot.finish(project, target, revision)
    result = (len(snapshot.index), len(data), sha256(data).hexdigest())
    publish(path, data)
    return result
