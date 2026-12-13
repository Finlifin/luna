# intern_kit

Each table assigns dense `index_vec.Idx<Tag>` handles in first-insertion
order. Repeated values reuse their handle. A tag names a domain, so use a
different tag for unrelated tables. The default tag is the value type or
`str` for names. A handle has no pool pointer. Parallel insertion order is
schedule-dependent. For persistence, store the semantic contents or a
stable fingerprint separately.

```flurry
use intern_kit.{HashCons, StringInterner}

struct Symbols {}
struct Terms {}

test share_terms {
    var names = StringInterner<.Tag = Symbols>.new();
    let x = names.intern("x");
    let symbols = names.freeze();
    assumes symbols.resolve(x).contains("x");

    var terms = HashCons<u32, .Tag = Terms>.new();
    let leaf = terms.leaf(1u32);
    let children = [leaf, leaf];
    let pair = terms.intern(2u32, children.as_slice())! { _ => builtin.control.runtime_abort(), }
    assumes terms.child(pair, 1usize).contains(leaf);
}
```

## Choose a table

- `Interner<T>` consumes an `Eq + Hash` value on each insertion. A duplicate
  is dropped. Probe with `lookup(value.ref)` to avoid constructing another
  owner. Retrieve copies with `resolve`, or use `resolve_cloned` for Clone
  values. Equal values must have equal hashes. Keep both behaviors stable
  while interned, including any reachable state.
- `StringInterner` compares UTF-8 bytes exactly. Only a miss copies text.
  `resolve` borrows the stored string. Reacquire after a possible write.
- `HashCons<T>` canonicalizes an ordered DAG using the label and every
  child ID. Edges must name existing nodes. A forward or self reference
  returns `HashConsErr.UnknownChild` before any edge allocation. Child order
  and repetition matter. Inspect nodes using `label`, `arity` and `child`.
- `freeze()` consumes a mutable value or string table in constant time.
  `FrozenInterner<T>` and `FrozenStrings` preserve the ID space and expose
  lookup and resolution without insertion or locking.
- `ConcurrentInterner<T>` and `ConcurrentStrings` protect a table with a
  single mutex. Lookup and insertion of a missing key run in the same
  critical section. The payload must be Send and the allocator Send + Sync.
  Never re-enter the same table from hashing, equality, cloning, destruction
  or allocation. `resolve_owned` copies a name before releasing the lock.
  After workers have joined, consume the concurrent table with `freeze()`.

## Storage and failure

Values reside in an append-only `IndexVec`. A separate linear-probe table
stores compact optional IDs. A hash match always proceeds to full equality.
At 75 percent occupancy the slot array doubles and redistributes IDs using
the cached hashes. Probing is expected constant time for well-distributed
hashes, linear for adversarial collisions. String hashing and DAG comparisons
also depend on input length.

Allocation uses the standard `.A` and `.allocator` clauses. Ordinary calls
abort on default allocation failure. A custom allocator or the `try_*`
entry points expose `AllocErr`. On error all earlier entries remain valid
and no ID is consumed. Internal capacity may change. Stored payloads and
provisional names and edges are released by ownership cleanup.

## Verification

```sh
luna test packages/intern_kit --sysroot library
luna check packages/intern_kit/tests/frozen --sysroot library
luna check packages/intern_kit/tests/stale --sysroot library
```

The two check commands are rejection fixtures. Expect two missing insertion
methods (`E2266`) and two invalidated name views (`E7302`) respectively.
