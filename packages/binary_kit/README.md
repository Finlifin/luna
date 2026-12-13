# binary_kit

`Cursor.new(buffer, .endian = .little)` borrows a `Slice<u8>`. Use `read(width)` and
`put(width, value)` for unsigned integers of 1–8 bytes. The default order is
little endian. Select `.big` for network order. `read_at`, `write_at` and
`view(offset, count)` leave the cursor in place. `take(count)` advances over a
zero-copy view. Both views alias the supplied storage. `write(slice)` accepts
overlapping slices. `align(n)` skips to a multiple of any positive byte
boundary and leaves padding untouched. The cursor also implements `ByteWriter`.

```flurry
use binary_kit.{Cursor, BinaryErr}
use std.prelude.*;

fn frame(out: Slice<u8>, body: Slice<u8>) -> !BinaryErr usize {
    let stream = Cursor.new(out, .endian = .big);
    stream.put(2usize, body.len().as(u64))!;
    stream.write(body)!;
    stream.position()
}
```

`BitCursor.new(buffer)` uses LSB-first fields of 0–64 bits. Its `seek` and
`position` count bits. Writes preserve adjacent fields. Each cursor operation
checks bounds, width and representability before changing storage or position.
Composite `ByteWriter` methods may accept a prefix on failure.

Run `luna test packages/binary_kit --sysroot library` from the repository root.
