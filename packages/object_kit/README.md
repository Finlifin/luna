# object_kit

A zero-copy reader for little-endian relocatable ELF64, conventional COFF
(i386, AMD64 and ARM64), and 64-bit little-endian Mach-O objects with one
section-bearing segment. Keep the input unchanged for the lifetime of the
views. Tables are bounded when opened. Payload and name ranges are checked
on demand. Names remain byte sequences so non-UTF-8 names stay usable.

```flurry
use object_kit.{ObjectErr, ObjectFile}
use std.prelude.*;

fn text_size(input: Slice<u8>) -> !ObjectErr ?usize {
    let file = ObjectFile.parse(input)!;
    let text? = file.find_section(".text")! else { return null; }
    text.size()
}
```

Section indexes are zero-based and include ELF section zero. Zero-fill
sections expose an empty payload and their declared logical size. Use
`symbol_slots()` and `symbol(i).next_index()` to walk native symbol indexes,
including skipped COFF auxiliary slots. `find_symbol` does this automatically.
`relocations(section_index)` opens the matching relocation table. Each
record exposes offset, format-specific kind, optional symbol index and an
explicit signed addend for ELF RELA. Local Mach-O section relocations have
no external symbol index. ELF uses the first static symbol table and first
matching REL or RELA table. Extended ELF counts, COFF overflow relocation
tables and scattered Mach-O relocations are outside the supported subset.

Run `luna test packages/object_kit --sysroot library`. The native tests
read Clang-generated objects for Linux, Windows and Darwin and resolve the
external call from `total` to `adjust`. Regenerate the portable hexadecimal
fixtures with `python3 -B packages/object_kit/tests/fixtures.py` and then
`luna fmt packages/object_kit`. The generator normalizes the COFF timestamp.

## Attribution & References

- Clean-room Flurry readers for the public **ELF64** (Tool Interface Standard), **PE/COFF** (Microsoft), and **64-bit Mach-O** (Apple) relocatable object file specifications.
- See [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md) for repository-wide attributions and license notices.
