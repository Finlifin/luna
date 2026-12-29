"""Source locations and lexical indexes shared by both upstream readers."""

from bisect import bisect_right
from collections.abc import Iterator
from hashlib import sha256
from pathlib import Path
import re

Record = tuple[str, str, object]


class Source:
    def __init__(self, path: str, text: str):
        self.path = path
        self.text = text
        self.starts = [0, *(m.end() for m in re.finditer("\n", text))]

    def position(self, offset: int) -> tuple[int, int]:
        line = bisect_right(self.starts, offset)
        return line, offset - self.starts[line - 1] + 1

    def fail(self, offset: int, message: str) -> None:
        line, col = self.position(offset)
        raise ValueError(f"{self.path}:{line}:{col}: {message}")

    def record(self, kind: str, name: str, start: int, **fields) -> Record:
        line, col = self.position(start)
        label = " ".join(name.split())[:128] or "_"
        key = f"{label}@{self.path}:{line}:{col}"
        return kind, key, dict(path=self.path, line=line, column=col, name=name, **fields)


_C_LEX = re.compile(
    r'/\*.*?\*/|//[^\n]*|R"([^()\s]{0,16})\(.*?\)\1"|"(?:[^"\\]|\\.)*"|'
    r"(?<!\w)'(?:[^'\\\n]|\\.)*'", re.S)
_CPP = re.compile(r"^[ \t]*#[ \t]*(\w+)[^\n]*(?:\n(?<=\\\n)[^\n]*)*", re.M)
_INITIALIZER = re.compile(
    r"\b(\w+)\s*(?:\[[^][;{}]*\]\s*)*=\s*\{"
    r"|^[ \t]*(?:(?:static|const|constexpr|struct)\s+)+\w+\s+(\w+)\s*\{", re.M)
_CALL = re.compile(r"\b([A-Za-z_]\w*)\s*\(")
_PUNCT = re.compile(r"[{}\[\](),]")
_CLOSE = {"(": ")", "[": "]", "{": "}"}


def _mask(text: str) -> str:
    return re.sub(r"[^\n]", " ", text)


def _native_parts(text: str, code: str, begin: int):
    """Split one initializer or call at outer commas. Never execute macros."""
    stack = [_CLOSE[code[begin]]]
    fields = []
    pos = begin + 1
    for match in _PUNCT.finditer(code, pos):
        ch = match[0]
        if ch in _CLOSE:
            stack.append(_CLOSE[ch])
        elif ch == ",":
            if len(stack) == 1:
                fields.append(text[pos:match.start()].strip())
                pos = match.end()
        elif stack.pop() != ch:
            return None
        elif not stack:
            tail = text[pos:match.start()].strip()
            if tail:
                fields.append(tail)
            return fields, match.end()
    return None


def native(source: Source) -> Iterator[Record]:
    # Keep both sides of conditionals. A later consumer may evaluate them
    # for a concrete target, but the index never guesses an active branch.
    text = _C_LEX.sub(lambda m: _mask(m[0]) if m[0].startswith("/") else m[0], source.text)
    if source.path.endswith("/i386-builtin-types.def"):
        text = re.sub(r"(?m)^[ \t]*#.*", lambda m: _mask(m[0]), text)
    code = _C_LEX.sub(lambda m: _mask(m[0]), text)
    for match in _CPP.finditer(code):
        line = text[match.start():match.end()].strip()
        parts = re.split(r"\s+", line[1:].strip(), maxsplit=1)
        body = parts[1] if len(parts) > 1 else ""
        label = re.match(r"\w+", body)
        if match[1] == "define" and label:
            yield source.record("c_macro", label[0], match.start(), body=body[label.end():].strip())
        else:
            yield source.record("c_directive", match[1], match.start(), body=body)
    code = _CPP.sub(lambda m: _mask(m[0]), code)
    for match in re.finditer(r"\benum\s+(?:class\s+)?(\w+)\s*(?::[\w\s]+)?\{", code):
        result = _native_parts(text, code, match.end() - 1)
        if result is None:
            yield source.record("c_unresolved", match[1], match.start(), reason="conditional enum")
        else:
            yield source.record("c_enum", match[1], match.start(), fields=result[0])
    for match in _INITIALIZER.finditer(code):
        name = match[1] or match[2]
        result = _native_parts(text, code, match.end() - 1)
        if result is None:
            yield source.record("c_unresolved", name, match.start(), reason="conditional initializer")
        else:
            fields, _ = result
            yield source.record("c_initializer", name, match.start(), fields=fields)
            # Give named aggregate entries a direct key (e.g. processor_alias_table).
            cursor = match.end()
            for index, field in enumerate(fields):
                row = re.match(r'\{\s*"([^"]+)"\s*,', field)
                if row:
                    cursor = text.index(field, cursor)
                    yield source.record("c_row", row[1], cursor, table=name, index=index, expression=field)
                    cursor += len(field)
    if source.path.endswith(".def"):
        pos = 0
        def residual(begin, end):
            for m in re.finditer(r"[^\n]+", text[begin:end]):
                index = begin + m.start()
                if code[index:index + len(m[0])].strip(" ;,\t"):
                    yield source.record("def_fragment", m[0].strip(), index)

        while match := _CALL.search(code, pos):
            yield from residual(pos, match.start())
            result = _native_parts(text, code, match.end() - 1)
            if result is None:
                yield source.record("c_unresolved", match[1], match.start(), reason="unbalanced call")
                pos = match.end()
                continue
            fields, pos = result
            name = fields[0].strip('"') if fields else ""
            yield source.record("def", name, match.start(), macro=match[1], args=fields)
        yield from residual(pos, len(code))


def index(root: Path, path: Path, parse) -> Iterator[Record]:
    data = path.read_bytes()
    source = Source(path.relative_to(root).as_posix(), data.decode("utf-8"))
    if "\0" in source.text:
        source.fail(source.text.index("\0"), "unexpected NUL")
    mode, items = parse(source)
    count = 0
    for item in items:
        count += 1
        yield item
    # Preserve line boundaries and original spelling even when preprocessing
    # or a target-specific generator is needed to interpret the description.
    yield source.record("source", path.name, 0, mode=mode, count=count,
                        lines=source.text.splitlines(keepends=True),
                        sha256=sha256(data).hexdigest())
