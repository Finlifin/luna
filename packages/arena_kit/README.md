# arena_kit

Use `ChunkedArena<T>` for append-only storage with dense indices. Use
`TypedArena<T>` for speculative work where an index may be reused after
rollback. Use `StringArena` to own many UTF-8 strings in a small number of
slabs. All three use the caller's allocator for both directory and content.

```flurry
use arena_kit.{StringArena, TypedArena}
use std.prelude.*;

test speculative_nodes {
    var text = StringArena.new();
    var nodes = TypedArena<usize>.new(.chunk_len = 32usize);
    let name = text.insert("雪");
    let root = nodes.insert(10usize);
    let saved = nodes.checkpoint();
    let abandoned = nodes.insert(20usize);
    nodes.rollback(saved).unwrap();
    let child = nodes.insert(30usize);

    let values = nodes.freeze();
    let labels = text.freeze();
    if values.contains(abandoned) or not values.get(root).contains(10usize)
        or not values.get(child).contains(30usize) or not labels.get(name).contains("雪")
    {
        builtin.control.runtime_abort();
    }
}
```

## Storage and identity

- `ChunkedArena<T>.new(.chunk_len = 256usize)` allocates on demand. Zero
  selects one slot per chunk. `push` returns a dense index. `get_ref` and
  `chunk` borrow a slot and a contiguous initialized slice respectively.
  Growing the directory moves only descriptors. Existing pointers stay valid
  across append. A given index belongs to its originating arena by convention.
- `TypedArena<T>` adds a checked `ArenaKey<T>` with an instance identifier,
  dense position and insertion serial. `key_at` enumerates live keys by index.
  `get_ref` supports affine payloads. `get` copies only `Copy` values.
  Keys are process-local. Each arena takes one atomic identifier at creation,
  and each insertion advances the arena's own serial. Identifier exhaustion
  terminates the process. Serial or layout exhaustion returns
  `AllocErr.InvalidLayout` through the fallible API.
- `StringArena.new(.slab_bytes = 4096usize, .chunk_len = 128usize)` copies
  each input once and returns a `StringKey`. Strings share a slab until the
  next input would exceed capacity. A large input gets a dedicated slab.
  `get` returns a borrowed `?str`. Equal strings can have distinct keys.
- Construction and checkpoints require no heap allocation. Key lookup takes
  constant time. Inserting an element takes amortized constant time. Text
  insertion also copies the incoming bytes.

## Checkpoints and ownership

`checkpoint()` records a prefix. `rollback(mark)` removes only later
insertions, in reverse order. Writes to retained values persist. The same
mark remains usable while its prefix survives. A foreign mark returns
`ArenaErr.ForeignCheckpoint`. A discarded prefix returns
`ArenaErr.ExpiredCheckpoint`, even after its indices have been reused.
Neither error changes the arena. `clear()` removes all entries. Arena
destruction also runs element destructors in reverse insertion order.

Retain keys across rollback and reacquire borrowed views afterwards.
`rollback` and `clear` conservatively invalidate all borrowed views. Stop
using pointers before dropping their owner. The compiler may miss an
explicit `std.mem.drop` followed by an access through an old pointer.

`freeze()` transfers ownership without copying. `FrozenArena<T>` exposes
`get` for `Copy` and `cloned` for `Clone`, alongside key lookup and length.
`FrozenStrings` offers zero-copy text lookup. Both expose a read-only API.
Freezing preserves storage and existing aliases. It applies to methods only.
Current Luna also permits direct field projection across packages. Treat
storage fields as internal, and end writable borrows before freezing if a
reader needs an immutable snapshot. Payloads with interior mutation retain
their own semantics.

## Allocation failures

`try_push` and `try_insert` always expose `AllocErr`. The normal `push` and
`insert` methods use `DecideAllocErr`. The default allocator aborts on
allocation failure. Custom allocators return the error to the caller.
Failure consumes and drops the incoming owned value and leaves the previous
keys, checkpoint and contents intact. Directory capacity may be retained.
The allocator must outlive the arena, including any frozen owner.

Run the native suite from the repository root with
`luna test packages/arena_kit --sysroot library`.
