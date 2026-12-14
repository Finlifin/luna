# mmap_kit

On x86-64 Linux, `Mapping.anonymous(length)` returns zero-filled private
memory. `Mapping.file(file, offset, length, .access = ...)` maps a checked
non-empty, page-aligned range of an open `std.fs.File`. The default is
`.read_only`. Select `.private_copy` for copy-on-write and `.shared_write`
for shared writeback. Other targets return `MapErr.Unsupported`.

```flurry
use mmap_kit.{Mapping, MapErr}

fn last_byte() -> !MapErr ?u8 {
    let pages = Mapping.anonymous(8192usize)!;
    let data = pages.writable()!;
    data.fill(23u8);
    pages.view().get(8191usize)
}
```

`ReadView` borrows the mapping descriptor and supports bounded `slice` and
`get`. `writable()` borrows the underlying storage and rejects read-only
mappings. File mapping is unsafe because callers must prevent file
truncation and conflicting external writes throughout the mapping lifetime.
The descriptor can close once mapped. Use `flush()` for synchronous shared
writeback with error reporting. `Drop` only releases the mapping.

Run `luna test packages/mmap_kit --sysroot library`. The tests use anonymous
pages and a kernel memory file, including descriptor readback after shared
and private writes. `luna check packages/mmap_kit/tests/escape_mapping --sysroot library`
must reject both escaping views with E7306.
