# 09. Pointers, Sequential Aliasing, and Reachability

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/09-pointers-aliasing-and-reachability.md)

Moving or cloning values on every call is unnecessary when code only needs to inspect or update existing storage in place. Flurry provides a single runtime pointer type `*T` with machine-word layout, sequential aliasing by default, and static reachability tracking that rejects dangling escapes without introducing abstract lifetime type parameters.

This chapter covers taking addresses (`.ref`), dereferencing (`.*`), pointer field projection, why `let` does not freeze fields or pointees, sequential aliasing, and reachability qualifiers (`&origin T`).

## Taking Addresses, Dereferencing, and Field Projection

Flurry uses postfix `.ref` to take the address of an addressable place and postfix `.*` to dereference a pointer:

```flurry
use std.prelude.*;

struct Counter {
    label: str,
    value: u32,

    fn bump(*self, delta: u32) {
        self.value.* += delta;
    }

    fn current(*self) -> u32 {
        self.value.*
    }
}

test ref_deref_and_field_projection {
    let counter = Counter { label: "hits", value: 10u32 }
    let ptr: *Counter = counter.ref;
    let field_ptr: *u32 = ptr.value;
    field_ptr.* = 15u32;
    ptr.bump(5u32);
    println("{}: {}", counter.label, counter.current()); -- prints: hits: 20
}
```

Notice a crucial rule in `ptr.value` and `self.value.*`:

- **Projecting a field through a pointer yields a field pointer.** When `ptr` has type `*Counter`, `ptr.value` already has type `*u32` (never write `ptr.value.ref`).
- **Explicit dereference reads or writes the field.** Writing `ptr.value.*` reads the `u32`, and `ptr.value.* = 15u32;` mutates it in place without copying `Counter`.
- **Target-guided `Copy` reads.** When a field pointer appears where a concrete `Copy` value type is expected—such as `let n: u32 = ptr.value;` or a typed return position—the compiler inserts a checked `.*` read automatically. Without an explicit value target, `let f = ptr.value;` keeps the `*u32` pointer type.

Ordinary pointers `*T` are `Copy`, occupy the same width as `usize`, and do not unfold `T`'s full by-value layout—allowing recursive structs such as linked-list nodes storing `?*Node`. Pointers exist **only at runtime**; compile-time (`comptime`) code has no pointers and uses value-reference `self` semantics instead (see [Chapter 21](21-compile-time-computation-and-staging.md)).

## Why `let` Does Not Freeze Fields or Pointees

In the example above, `counter` was bound with `let`, yet both `field_ptr.* = 15u32;` and `ptr.bump(5u32)` mutated `counter.value`. This is intentional:

- **`let` restricts only whole-value rebinding of the identifier** (`counter = Counter { ... };` and `count += 1;` are rejected on a `let` binding).
- **`var` permits whole-value rebinding of the identifier.**
- **Storage mutability is governed by the object's storage class and memory contract**, not by whether a local variable was introduced with `let` or `var`.

```flurry
use std.prelude.*;

struct Cell {
    value: u32,
}

derive Sync for Cell;

static READ_ONLY_CELL: Cell = Cell { value: 42u32 }

test let_vs_static_mutability {
    let cell = Cell { value: 1u32 }
    cell.value = 2u32; -- Allowed: local storage is writable.
    let p = cell.ref;
    p.* = Cell { value: 3u32 } -- Allowed through pointer.

    -- Compile-time error: `cell` is a `let` binding and cannot be rebound directly.
    -- cell = Cell { value: 4u32 }

    let ro = READ_ONLY_CELL.ref;
    println("{}", ro.value.*); -- Allowed: reading immutable `static` is safe.
    -- Compile-time error: `READ_ONLY_CELL.ref` carries `.read_only` permission.
    -- ro.value.* = 99u32;
}
```

Immutable `static` declarations carry `.read_only` permission in `safe` code; local `let` bindings hold writable stack storage whose identifier simply cannot be reassigned as a whole.

## Sequential Aliasing and Pointer Validity

Flurry allows multiple `*T` pointers to alias the same storage in sequential code. An ordinary `*T` carries **no** implicit exclusivity assumption:

```flurry
use std.prelude.*;

fn write_then_read(first: *i32, second: *i32) -> i32 {
    first.* = 11i32;
    second.*
}

test sequential_aliasing {
    var number = 3i32;
    let result = write_then_read(number.ref, number.ref);
    println("{}", result); -- prints: 11
}
```

Because `first` and `second` may refer to the same `i32`, writing `first.* = 11i32` updates what `second.*` observes and revokes any earlier content facts about `second.*` (for example, a prior check `second.* < 5`). Whenever an algorithm or optimization needs two pointers to be non-overlapping, it states disjointness explicitly via `MemoryView` contracts, introduced in [Chapter 10](10-memory-views-and-outcomes.md).

### Stale Pointer Handles vs. Illegal Dereferences

Copying a pointer (`let b = a;`) copies the address handle and attaches `b` directly to the **target storage**, not to `a`'s local stack slot. Exiting `a`'s block leaves `b` valid as long as the underlying target stays alive.

Flurry also distinguishes **holding an expired pointer bit-pattern** from **dereferencing a dead target**:

```flurry
use std.prelude.*;

test stale_handle_vs_dereference {
    var saved: ?*i32 = null;
    do {
        let temp = 42i32;
        saved = temp.ref;
        if saved is ptr? do {
            println("inside: {}", ptr.*); -- Valid: `temp` is still live.
        }
    }
    -- `temp` has dropped. Letting `saved` drop trivially is allowed because
    -- discarding `?*i32` does not dereference the stale address.
    -- Compile-time error if uncommented:
    -- if saved is ptr? do { println("{}", ptr.*); }
}
```

If you overwrite a single unambiguous local pointer slot (`var saved`) with a fresh valid pointer (`saved = outer;`), the compiler performs a **strong update** that replaces `saved`'s stale dependency with `outer`'s dependency. When writing through an ambiguous alias (such as a `**i32` that might point to one of two slots), the compiler conservatively performs a **weak update** and retains prior dependencies.

Overwriting an `enum` value as a whole (`v = Value.other(...)`) also invalidates any pointer previously taken to a destructured variant payload, because the variant's layout stability no longer holds.

## Reachability Qualification (`&origin T`)

Rather than introducing abstract lifetime type parameters (`'a`, `'b`), Flurry expresses validity dependencies directly in terms of the storage regions a returned pointer or view depends on, using the prefix reachability qualifier `&origin T`.

### Private Inference vs. Public Signatures

Within package-private functions (`fn`) and local closures, the compiler automatically infers return dependencies from the function body. On **public functions (`pub fn`)**, `trait` methods, and dispatch interfaces, the signature must state its contract explicitly so callers never depend on private implementation bodies:

```flurry
use std.prelude.*;

-- Compile-time error: `pub fn` returning a borrowed view without `&...`
-- pub fn longer_missing(a: str, b: str) -> str {
--     if a.len() > b.len() { a } else { b }
-- }

-- Valid: returned `str` may depend on the backing buffer of `a` or `b`.
pub fn longer(a: str, b: str) -> &a &b str {
    if a.len() > b.len() { a } else { b }
}

-- Equivalent grouped syntax:
pub fn shorter(a: str, b: str) -> &(a, b) str {
    if a.len() < b.len() { a } else { b }
}
```

Both `&a &b T` and `&(a, b) T` mean the same thing: using the returned `T` requires the storage backing `a` and `b` to remain valid. A reachability qualifier is strictly an **obligation**, never a permission grant—it does not extend `a`'s lifetime, does not freeze `a`, and does not grant write or deallocation authority.

### Preventing Dangling Escapes Across Scopes and Containers

When a function exits, Flurry runs all local `Drop` cleanups first and **then** verifies that every dependency carried by the return value still points to live storage:

```flurry
use std.prelude.*;

-- Compile-time error: `local` drops at function exit, invalidating `local.ref`.
-- fn escape_local() -> *i32 {
--     let local = 23i32;
--     local.ref
-- }

-- Compile-time error: heap allocation does not launder stack dependencies.
-- fn escape_via_vec() -> Vec<*i32> {
--     let ptrs: Vec<*i32> = Vec.new();
--     let local = 23i32;
--     ptrs.push(local.ref);
--     ptrs
-- }
```

The same tracking catches buffer invalidation on heap containers. When `String.as_str(*self)` returns `&self.buffer() str`, the view is bound to the string's **heap character buffer**, not to the `String` descriptor variable:

- Moving the `String` into a struct or another binding keeps the heap buffer alive at the same address, so the `str` view survives the move (as long as the `String` itself is not dropped or reallocated).
- Calling `text.push_str(" more")` may reallocate and free the old buffer, so reading a `str` obtained before `push_str` is rejected at compile time:

```flurry
use std.prelude.*;

fn read_after_append() {
    let text = String.from_str("hello");
    let old_view = text.as_str();
    text.push_str(" world");
    -- Compile-time error: `push_str` may reallocate `text.buffer()`, invalidating `old_view`.
    -- println("{}", old_view);
    let fresh_view = text.as_str();
    println("{}", fresh_view);
}
```

### Container Views vs. Element Provenance

In `String.as_str(*self) -> &self.buffer() str`, `self.buffer()` is a named `spec fn` memory view distinguishing the heap buffer from the descriptor slot `self`. By contrast, generic retrieval methods returning an element by value—such as `Vec<T>.get(*self, i: usize) -> ?T`—propagate the external dependencies carried *inside* the stored elements rather than binding the `Vec`'s own heap buffer. As a result, growing a `Vec<str>` does not falsely invalidate a `str` already extracted from it, whereas mutating the underlying `String` that owns those characters is still caught.

## Summary

- Use `.ref` to take an address (`*T`) and `.*` to dereference; projecting a field through a pointer (`p.field`) directly produces a field pointer (`*FieldType`).
- `let` forbids rebinding the identifier as a whole, not mutating fields or writing through `.ref`; read-only storage comes from contracts or immutable `static` (`.read_only`).
- Sequential aliasing of `*T` pointers is permitted by default; aliased writes update shared storage and invalidate stale content facts.
- Holding or trivially dropping a stale `*T` is legal, whereas dereferencing a dead target or returning a pointer to expired local storage is rejected statically.
- Public functions returning borrowed pointers or views annotate their origin dependencies with `&origin T`, `&a &b T`, or `&(a, b) T`; heap containers never hide stack-local dependencies.

---

**Previous:** [08. Affine Values, Copy, Clone, and Deterministic Drop](08-affine-values-copy-clone-and-drop.md) · **Index:** [Tutorial Home](README.md) · **Next:** [10. Memory Views and Everyday outcomes Contracts](10-memory-views-and-outcomes.md)

**Authoritative References:**
- [Pointers and Access](../docs/resource-management/pointers.md)
- [Bindings and Assignment](../docs/resource-management/bindings.md)
- [Reachability Dependencies and Validity](../docs/resource-management/reachability.md)
