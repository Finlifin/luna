# archive_kit

`Archive.parse` borrows a conventional GNU ar archive. Use `first_offset`,
`member_at` and `Member.next_offset` to walk members, `find(name)` for the
first matching name and `lookup(symbol)` for the 32-bit GNU big-endian
symbol index. Long names from the GNU `//` table are supported on input.
Payloads and names stay in the input. The reader checks member lengths,
trailer and odd-byte padding as members are visited.

`Entry.new(name, data, exports)` receives the linker-visible symbols supplied
by the caller. `write_into(output, entries)` validates lengths and capacity
before writing and returns the used byte count. Use disjoint input and
output storage. The deterministic writer emits ordinary names of up to 15
bytes without spaces, slashes or NUL, and a GNU symbol index if requested.
The size limit is 4 GiB minus one byte. Thin archives, BSD extension names
and 64-bit symbol indexes are outside this format.

## Interoperability

Run `luna test packages/archive_kit --sysroot library`. With LLVM installed
on x86-64 Linux, the following commands read a library made by llvm-ar,
extract the member by symbol, repack it and link a C caller through the
new archive index.

```sh
mkdir -p target
luna run packages/llvm_kit/examples/emit --sysroot library
cp target/weighted.o target/longer-member-name.o
llvm-ar rcs target/libsample.a target/longer-member-name.o
luna run packages/archive_kit/examples/repack --sysroot library
nm -s target/libweighted.a
clang packages/llvm_kit/examples/emit/caller.c target/libweighted.a -o target/ar-test
./target/ar-test
```

## Attribution & References

- Implements the **GNU `ar` / System V archive format** and 32-bit big-endian symbol index specification (GNU Binutils) in clean-room Flurry.
- See [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md) for repository-wide attributions and license notices.
