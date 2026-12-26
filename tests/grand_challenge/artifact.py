"""Read static footprint evidence from a final Luna Linux or macOS executable.

The sizes are ELF file/virtual extents, not page-rounded RSS. PT_GNU_STACK
describes the linker's stack request, never actual per-function stack usage.
Digests identify artifact bytes and must not replace the logical trace digest.
"""
from hashlib import sha256
from mmap import ACCESS_READ, mmap
from pathlib import Path
from struct import Struct


_MACHINES = {"x86_64": 62, "aarch64": 183}
_EHDR = Struct("<16sHHIQQQIHHHHHH")
_PHDR = Struct("<IIQQQQQQ")
_SHDR = Struct("<IIQQQQIIQQ")
_SYM = Struct("<IBBHQQ")
_PT_LOAD = 1
_PT_INTERP = 3
_PT_TLS = 7
_PT_GNU_STACK = 0x6474E551
_SHF_ALLOC_EXEC = 0x6


def _extent(image, offset, size, name):
    if offset + size > len(image):
        raise ValueError(f"{name} exceeds ELF file")


def _permissions(flags):
    return "".join(c if flags & bit else "-" for bit, c in ((4, "r"), (2, "w"), (1, "x")))


def _segments(image, offset, count, entry):
    _extent(image, offset, count * _PHDR.size, "program headers")
    loads = []
    stack = None
    interp = False
    tls = 0
    for i in range(count):
        tag, flags, start, addr, _, filesz, memsz, align = _PHDR.unpack_from(image, offset + i * _PHDR.size)
        if filesz:
            _extent(image, start, filesz, f"program header {i}")
        if tag == _PT_LOAD:
            if filesz > memsz or addr + memsz > 1 << 64:
                raise ValueError(f"invalid PT_LOAD extent at header {i}")
            if align > 1 and (align & (align - 1) or (addr - start) % align):
                raise ValueError(f"invalid PT_LOAD alignment at header {i}")
            loads.append(dict(offset=start, vaddr=addr, permissions=_permissions(flags),
                              file_bytes=filesz, memory_bytes=memsz, alignment=align))
        elif tag == _PT_GNU_STACK:
            if stack is not None:
                raise ValueError("duplicate PT_GNU_STACK")
            stack = dict(permissions=_permissions(flags), requested_bytes=memsz, alignment=align)
        elif tag == _PT_INTERP:
            interp = True
        elif tag == _PT_TLS:
            tls += memsz

    code = [s for s in loads if "x" in s["permissions"]]
    if not entry or not any(0 <= entry - s["vaddr"] < s["file_bytes"] for s in code):
        raise ValueError("entry point outside executable PT_LOAD file bytes")
    return dict(program_headers=count, load_segments=loads, gnu_stack=stack,
                has_interp=interp, tls_memory_bytes=tls,
                executable_file_bytes=sum(s["file_bytes"] for s in code))


def _functions(image, offset, count, code, table):
    """Measure sized ELF functions. Aliased and overlapping code counts only once."""
    if table is None:
        return None
    pos, size, link, _, _, stride = table[4:]
    if stride != _SYM.size or size % stride or not 0 < link < count:
        raise ValueError("invalid ELF symbol table")
    _extent(image, pos, size, "symbol table")
    strings = _SHDR.unpack_from(image, offset + link * _SHDR.size)
    base, length = strings[4:6]
    _extent(image, base, length, "symbol strings")
    if strings[1] != 3 or not length or image[base] or image[base + length - 1]:
        raise ValueError("invalid ELF symbol strings")
    regions = {}
    for i in range(pos, pos + size, stride):
        name, info, _, section, address, width = _SYM.unpack_from(image, i)
        if info & 15 != 2 or section not in code or not width:  # STT_FUNC
            continue
        label, begin, extent = code[section]
        start = address - begin
        if start < 0 or start + width > extent or name >= length:
            raise ValueError(f"invalid function range or name in {label}")
        end = image.find(b"\0", base + name, base + length)
        symbol = image[base + name:end].decode("utf-8", errors="replace")
        key = (label, start, width)
        if key not in regions or symbol < regions[key]:
            regions[key] = symbol
    covered = 0
    cursor = {}
    for label, start, width in sorted(regions):
        previous = cursor.get(label, 0)
        covered += max(0, start + width - max(previous, start))
        cursor[label] = max(previous, start + width)
    largest = sorted(regions, key=lambda row: (-row[2], row[0], row[1]))[:10]
    return dict(distinct_ranges=len(regions), covered_bytes=covered,
                largest=[dict(section=key[0], offset=key[1], size=key[2], symbol=regions[key])
                         for key in largest])


def _sections(image, offset, count, names_index, loads):
    _extent(image, offset, count * _SHDR.size, "section headers")
    names = _SHDR.unpack_from(image, offset + names_index * _SHDR.size)
    start, length = names[4:6]
    _extent(image, start, length, "section name table")
    if names[1] != 3 or not length or image[start] or image[start + length - 1]:
        raise ValueError("invalid ELF section name table")

    # compiler-neo/hydrate may split cold functions into .text.cold. Keep
    # these separate from the RX mapping, which can also include PLT/padding.
    sections = {}
    code = {}
    symtab = None
    for i in range(1, count):
        section = _SHDR.unpack_from(image, offset + i * _SHDR.size)
        name, kind, flags, addr, pos, size, _, _, align, _ = section
        if kind == 2:  # SHT_SYMTAB
            symtab = section
        if name >= length:
            raise ValueError(f"invalid ELF section name index at section {i}")
        prefix = image[start + name:min(start + length, start + name + 11)]
        if prefix.startswith(b".text\0"):
            key = "text"
        elif prefix == b".text.cold\0":
            key = "cold_text"
        else:
            continue
        if key in sections or kind != 1 or flags & _SHF_ALLOC_EXEC != _SHF_ALLOC_EXEC or not size:
            raise ValueError(f"invalid or duplicate {key} section")
        _extent(image, pos, size, key)
        if not any("x" in s["permissions"] and 0 <= pos - s["offset"] == addr - s["vaddr"]
                   and pos + size <= s["offset"] + s["file_bytes"] for s in loads):
            raise ValueError(f"{key} section outside executable PT_LOAD")
        code[i] = (key, addr, size)
        with memoryview(image)[pos:pos + size] as data:
            sections[key] = (size, sha256(data).hexdigest(), align)
    if "text" not in sections:
        raise ValueError("missing .text section")
    text, digest, alignment = sections["text"]
    cold, cold_digest, _ = sections.get("cold_text", (0, None, None))
    return dict(text_bytes=text, text_sha256=digest, text_alignment=alignment,
                cold_text_bytes=cold, cold_text_sha256=cold_digest,
                functions=_functions(image, offset, count, code, symtab))


def inspect_elf(path: Path, arch: str) -> dict:
    """Validate a Luna executable and return path-independent JSON metrics.

    Accept ET_EXEC and PIE with regular ELF64 tables and a named .text.
    A missing GNU stack header yields None, distinct from a zero byte request.
    """
    if arch not in _MACHINES:
        raise ValueError(f"unsupported target architecture {arch!r}")
    with path.open("rb") as stream:
        header = stream.read(_EHDR.size)
        if len(header) != _EHDR.size or not header.startswith(b"\x7fELF\x02\x01\x01"):
            raise ValueError("expected a little-endian ELF64 executable")
        (_, kind, machine, version, entry, phoff, shoff, _, ehsize, phsize,
         phnum, shsize, shnum, names) = _EHDR.unpack(header)
        if machine != _MACHINES[arch]:
            raise ValueError(f"ELF machine {machine} does not match {arch}")
        if kind not in (2, 3) or version != 1 or ehsize != _EHDR.size:
            raise ValueError("invalid executable ELF header")
        if phoff < ehsize or phsize != _PHDR.size or not 0 < phnum < 65535:
            raise ValueError("missing or unsupported ELF program headers")
        if shoff < ehsize or shsize != _SHDR.size or not 0 < names < shnum:
            raise ValueError("missing or unsupported ELF section headers")
        with mmap(stream.fileno(), 0, access=ACCESS_READ) as image:
            segments = _segments(image, phoff, phnum, entry)
            sections = _sections(image, shoff, shnum, names, segments["load_segments"])
            return dict(arch=arch, elf_type="ET_EXEC" if kind == 2 else "ET_DYN", entry=entry,
                        size_bytes=len(image), sha256=sha256(image).hexdigest(),
                        **segments, **sections)


def inspect_macho(path: Path) -> dict:
    """Check a thin arm64 macOS executable before sending it to the native runner."""
    image = path.read_bytes()
    header = Struct("<8I")
    if len(image) < header.size:
        raise ValueError("truncated Mach-O header")
    magic, cpu, _, kind, count, length, _, _ = header.unpack_from(image)
    if (magic, cpu, kind) != (0xFEEDFACF, 0x0100000C, 2):
        raise ValueError("expected an arm64 Mach-O executable")
    pos, end = header.size, header.size + length
    if end > len(image) or count > length // 8:
        raise ValueError("truncated Mach-O load commands")
    text = entry = version = signature = None
    for _ in range(count):
        if pos + 8 > end:
            raise ValueError("missing Mach-O command")
        cmd, size = Struct("<II").unpack_from(image, pos)
        if size < 8 or size % 8 or pos + size > end:
            raise ValueError("invalid Mach-O command size")
        if cmd == 0x19:  # LC_SEGMENT_64
            if size < 72:
                raise ValueError("short Mach-O segment")
            name, addr, span, start, extent, _, prot, n = Struct("<16s4Q3I").unpack_from(image, pos + 8)
            if size != 72 + n * 80 or extent > span or start + extent > len(image):
                raise ValueError("invalid Mach-O segment extent")
            if name.rstrip(b"\0") == b"__TEXT":
                for i in range(n):
                    section, segment, va, length, offset, align = Struct("<16s16sQQII").unpack_from(
                        image, pos + 72 + i * 80)
                    if section.rstrip(b"\0") != b"__text":
                        continue
                    if (text or segment != name or not prot & 4 or not length or align > 31
                            or not 0 <= offset - start == va - addr or offset < end
                            or offset + length > start + extent):
                        raise ValueError("invalid Mach-O __text section")
                    text = (offset, length, 1 << align)
        elif cmd == 0x80000028:  # LC_MAIN
            if size != 24 or entry is not None:
                raise ValueError("invalid LC_MAIN")
            entry, stack = Struct("<QQ").unpack_from(image, pos + 8)
        elif cmd == 0x32:  # LC_BUILD_VERSION
            if size < 24 or version is not None:
                raise ValueError("invalid LC_BUILD_VERSION")
            platform, version = Struct("<II").unpack_from(image, pos + 8)
            if platform != 1:
                raise ValueError("not a macOS executable")
        elif cmd == 0x1D:  # LC_CODE_SIGNATURE
            if size != 16 or signature is not None:
                raise ValueError("invalid LC_CODE_SIGNATURE")
            offset, signature = Struct("<II").unpack_from(image, pos + 8)
            if not signature or offset + signature > len(image):
                raise ValueError("truncated signature data")
        pos += size
    if pos != end or not text or version is None or entry is None:
        raise ValueError("missing macOS version, entry or code section")
    start, size, alignment = text
    if not start <= entry < start + size:
        raise ValueError("entry outside Mach-O __text")
    return dict(arch="aarch64", min_macos=f"{version >> 16}.{version >> 8 & 255}.{version & 255}",
                entry_offset=entry, stack_request=stack, signature_bytes=signature,
                size_bytes=len(image), sha256=sha256(image).hexdigest(), text_bytes=size,
                text_alignment=alignment, text_sha256=sha256(memoryview(image)[start:start + size]).hexdigest())
