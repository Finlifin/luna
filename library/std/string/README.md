# String Module (`std.string`)

`library/std/string/` implements owned UTF-8 text types exported under
`std.string` in `library/std/lib.fl`:

- `string.fl`: `Utf8Err`, RFC 3629 UTF-8 validation, `String<.A: Type = DefaultAllocator, quote .allocator: lift *A = DefaultAllocator.default>` (zero storage overhead via `Vec<u8, .A, .allocator>`, `as_str`, allocator-polymorphic `equals`/`cmp_ref`/`push_string`/`eq`), `Display`, `Debug`, `Eq`, `Ord`, `ByteWriter`, and `Hash`.
- `cow.fl`: `CowStr<.A, .allocator>` copy-on-write string borrowing `str` or owning `String`.
