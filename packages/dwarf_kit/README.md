# dwarf_kit

Write DWARF 4 debug sections in DWARF32 format with little-endian,
eight-byte machine addresses. Supply a `DebugUnit` containing one source
file and an ordered slice of non-overlapping `Routine` records. A routine
has a scalar result type and rows of (address, line, column). Ranges are
half-open, source lines are one-based and the first row starts at the
routine's low PC. `row_for(pc)` returns the latest applicable source row.

`write_abbrev`, `unit.write_info` and `unit.write_lines` write to caller
buffers and return the used size. Invalid input is rejected before output.
Discard partial output on insufficient buffer space. Use one unit at
section offset zero. Supply resolved addresses. Object insertion and
relocation records are the caller's responsibility.

## Verification

Run `luna test packages/dwarf_kit --sysroot library`. The independent
example maps the three instructions in the x86-64 LLVM arithmetic sample
to lines 6, 7 and 8 of its IR. Verify those offsets if using a different
LLVM version.

```sh
mkdir -p target
luna run packages/llvm_kit/examples/emit --sysroot library
llvm-objdump -d target/weighted.o
luna run packages/dwarf_kit/examples/emit_debug --sysroot library
llvm-objcopy --add-section .debug_abbrev=target/abbrev.bin \
  --add-section .debug_info=target/info.bin --add-section .debug_line=target/line.bin \
  target/weighted.o target/debug.o
llvm-dwarfdump --verify target/debug.o
llvm-dwarfdump --debug-line --debug-info target/debug.o
```

## Attribution & References

- Implements **DWARF Debugging Information Format Version 4** (DWARF32 compilation units, abbreviations, and line number programs; DWARF Debugging Information Format Committee, 2010) in clean-room Flurry.
- See [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md) for repository-wide attributions and license notices.
