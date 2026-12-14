# index_vec

Use one domain tag per group of tables. An `Idx<Tag>` is a dense position
in that domain. The tag is never stored. `OptionCase` reserves the all-ones
representation so both an ID and an optional ID take four bytes.

```flurry
use index_vec.{IndexVec, SecondaryTable}

struct Expr {}

test attach_line_numbers {
    var expressions = IndexVec<Expr, str>.new();
    var lines = SecondaryTable<Expr, u32>.new();
    let id = expressions.push("a + b");
    let _ = lines.insert(id, 42u32);
    assumes lines.get(id).contains(42u32);
}
```

- `IndexVec<Tag, T>` appends and replaces. Growth keeps IDs valid but can
  invalidate outstanding pointers and slices. `get_ref` accepts affine values.
  `get` copies. Bracket indexing returns a pointer and traps out of bounds.
  `next_id` is a prediction. A successful push publishes the ID.
- `IndexRange<Tag>` represents a checked half-open interval. Its exclusive
  end can be one past the last ID. Use `at` and `offset_of`, inline
  `iterate()#`, or the double-ended `next` and `next_back` methods.
- `IndexSlice<Tag, T>` borrows a contiguous range. Nested slices retain
  absolute IDs. Use `as_slice` for zero-based relative access.
- `SecondaryTable<Tag, T>` stores optional slots up to the largest ID
  inserted. `len` counts occupied entries. Insert returns the replaced value.
  Removing or clearing rows leaves the primary table untouched. Growth
  reserves space for all holes before changing the logical table.

The caller controls domain sharing. Two vectors with the same tag accept each
other's IDs. A separate tag, including an allocator-independent runtime
identity type when needed, separates domains. Use `slot_map` for deletion
with generational key reuse.

Both containers accept `.A` and `.allocator`. The default allocator aborts on
allocation errors. Supply a custom allocator or call a `try_*` operation to
recover `AllocErr`. Exceeding the index domain gives `AllocErr.InvalidLayout`.
Never use an untrusted numeric ID as a side-table capacity without a limit.

## Verification

```sh
luna test packages/index_vec --sysroot library
luna check packages/index_vec/tests/wrong_tag --sysroot library
luna check packages/index_vec/tests/stale --sysroot library
```

The second command must reject `Idx<Expr>` passed to a pattern table with
`E2202`. The last command must report `E7302` for all four growth APIs
and for a slice used after growth.
At the bootstrap baseline Luna's generic `for id in range` loop
can lower an index to a machine integer, and the generic `foreach` adapter
can leave a field type unresolved. The push and step protocols above are
covered by native tests.

## Attribution & References

- Typed dense index vector and secondary table design inspired by **`rustc_index::IndexVec`** (The Rust Project Developers; upstream license: `MIT OR Apache-2.0`). Written from scratch in Flurry.
- See [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md) for repository-wide attributions and license notices.
