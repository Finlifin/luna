# Pointers and Access

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/resource-management/pointers.md)

## Overview

A pointer records the location of a target place to be accessed. Copying a pointer produces two handles referring to the **same** underlying target: writing through one handle immediately makes the updated value visible through the other.

A pointer type `*T` specifies the expected type of the target, but holding a `*T` value is never by itself sufficient to authorize an access. Every actual read or write is verified against the target's liveness, initialization state, layout/type invariants, and operation permissions at the exact point of access.

This chapter defines pointer representation, address-taking (`.ref`), dereferencing (`.*`), struct field projection, pointer copying and access preconditions, sequential aliasing, stale pointer representations vs. illegal dereferences, and runtime/compiler implementation invariants.

## Syntax

```text
pointer_type -> *expr
reference -> expr.ref
dereference -> expr.*
projection -> expr.id
```

Note that Flurry pointers exist only at **runtime**. Compile-time (`comptime`) evaluation has no pointer types or `.ref`/`.*` operations; `comptime` methods use value-reference `self` semantics instead.

## Formal Definition

### 1. Representation and Field Projection

- **Machine width and incomplete pointees**: An ordinary pointer `*T` has the same bit width as `usize`. Computing the layout of `*T` itself does **not** require unfolding the full by-value layout of `T` (enabling recursive data structures such as linked lists and trees to store `*Self` or `?*Self`).
- **Address-taking and dereferencing**: `value.ref` obtains a pointer (`*T`) to the storage location of `value`; `pointer.*` denotes the target place itself for reading, writing, or moving (subject to ownership rules).
- **Field projection through a pointer**: Projecting a named field through a struct pointer (`pointer.field`) yields a **field pointer** (`*FieldType`), semantically equivalent to dereferencing `pointer`, projecting `.field`, and taking the field's address—without copying the enclosing struct or the field value.
- **Target-guided `Copy` reads**: When a field pointer (or pointer expression) appears in a position with an explicit known value target type—such as `let x: u32 = pointer.value;`, a typed function argument, or a typed return expression—the compiler may insert a finite sequence of valid built-in pointer reads (`.*`) provided the final type satisfies `Copy`. Without an explicit value target, field projection preserves the pointer type `*FieldType`. See [Field Pointers and Target-Guided `Copy` Reads](../type/receiver-adaptation.md#4-field-pointers-and-target-guided-copy-reads) for the complete specification.

| Expression (`pointer: *Cell`, `Cell.value: u32`) | Context | Resulting Type | Semantic Action |
|---|---|---|---|
| `pointer.value` | Unconstrained (`let f = pointer.value;`) | `*u32` | Offset projection; no memory read |
| `pointer.value.*` | Explicit dereference | `u32` | Checked memory read of field `value` |
| `pointer.value` | Explicit `u32` target (`let n: u32 = pointer.value;`) | `u32` | Target-guided built-in `Copy` read |
| `pointer.value.* = 9;` | Write through field pointer | `void` | Checked write to `Cell.value` in place |

### 2. Copying Pointers and Access Preconditions

Ordinary pointers `*T` implement `Copy`, with three strict semantic boundaries:

1. **Copies the handle, not the pointee**: Copying a `*T` duplicates the address representation and propagates the real dependency on the **target storage**; it never copies the pointed-to object.
2. **Grants no ownership or finalization right**: Holding or copying a `*T` never creates a second owner and never acquires the obligation or authority to free or drop the target.
3. **Independent of intermediate pointer slots**: When `let b = a;` copies a pointer out of a local variable `a`, `b` depends directly on the underlying target storage, **not** on `a`'s local stack slot. When `a`'s scope ends, `b` remains valid as long as the underlying target remains alive.

Every actual memory operation through a pointer must satisfy its full access preconditions at the point of use—having a compatible bit width or matching `*T` type never substitutes for these checks:

- **Every read (`pointer.*`) requires**:
  1. The target storage is currently alive (its generation/lifetime has not ended),
  2. The target place (or projected sub-place) is in the `Initialized` state,
  3. Layout alignment and target type invariants hold, and
  4. The current context holds read permission on the target region.
- **Every write (`pointer.* = rhs`) additionally requires**:
  1. Write permission on the target region (for example, immutable `static` `.read_only` pointers cannot be written in `safe` code),
  2. Legal discharge of any previously held value's `Drop` obligation (see [Bindings and Assignment](bindings.md#3-overwriting-assignment)), and
  3. Preservation of all post-write object and enclosing aggregate invariants.

#### Pointer Operation Precondition Summary

| Operation | Target Must Be Alive? | Target Must Be Initialized? | Permission Needed | `Copy` Required? |
|---|---|---|---|---|
| `place.ref` | Yes (storage exists) | Depends on downstream use | Addressable place | No |
| `pointer.field` (projection) | Yes (valid base object) | No (only computes offset) | Valid base address | No |
| `pointer.*` (read) | Yes | Yes | Read | Yes (for by-value copy read) |
| `pointer.* = rhs` (write) | Yes | No (if `MovedOut`, re-inits; if `Initialized`, drops old) | Write | No |
| Copying `*T` handle (`let q = p;`) | No (handle copy only) | Pointer slot `p` must be initialized | Read of pointer slot `p` | `*T` is always `Copy` |

### 3. Aliasing

Having multiple pointers refer to the same object does **not** automatically make sequential accesses illegal in Flurry:

- **Sequential aliasing is legal by default**: Two parameters `first: *i32` and `second: *i32` may point to the exact same `i32` slot. Writing through `first.*` updates the value observed by a subsequent read through `second.*`, and invalidates any previously established facts that depended on the old contents of that slot.
- **No implicit exclusivity or `noalias`**: An ordinary `*T` type does **not** carry an implicit exclusivity guarantee or emit an unconditional LLVM `noalias` attribute.
- **Separation and immutability are opt-in contracts**: Whenever an algorithm requires two pointers to be disjoint, requires a target's value to remain unchanged across an interval, or requires concurrent/parallel access, those stronger guarantees must be explicitly stated and proven via Flurry's [memory effects](memory-effects.md), [memory views](memory-views.md), and [contracts and verification](contracts-and-verification.md) clauses.

This design contrasts intentionally with type-level exclusive/shared reference systems: rather than forbidding multiple mutable pointers to the same object throughout all sequential code, Flurry models disjointness as an on-demand contract so sequential aliasing works naturally while optimization and concurrency boundaries still receive exact proofs where declared.

### 4. Holding a Stale Pointer Representation vs. Dereferencing a Dead Target

Flurry distinguishes cleanly between **holding an expired pointer bit-pattern** and **accessing the expired target**:

- **Holding or trivially dropping a stale `*T` is permitted**: A raw pointer value may remain stored in a variable or struct slot after its target's lifetime ends, provided nothing ever dereferences it. Dropping a plain `*T` (or a struct with no dereferencing `Drop`) does not read the pointee and is therefore legal even if the target is dead.
- **Dereferencing a dead target is rejected**: Any read, write, or user-defined `Drop.drop(*self)` that dereferences a pointer whose target has ended is rejected statically.
- **Strong update can restore validity**: Overwriting a single known pointer slot with a fresh valid pointer replaces its stale target dependency with the new valid dependency—provided the pointer slot itself is still live and overwriting it does not run a destructor that dereferences the old stale pointer.
- **Address reuse does not resurrect a dead generation**: Even if a later allocation or stack frame happens to land at the exact same numeric machine address as a previously freed object, the old pointer remains bound to the dead target generation and cannot legally be dereferenced as the new object.

## Common Examples

### 1. Struct Field Projection Produces a Field Pointer

```flurry
struct Cell {
    value: u32,
}

test field_pointer_projection {
    let cell = Cell { value: 7 };
    let pointer: *Cell = cell.ref;
    let field: *u32 = pointer.value;
    field.* = 9;
    println("{}", cell.value);
}
```

`pointer.value` computes a `*u32` pointing directly into `cell.value` without copying `cell`. Writing `field.* = 9;` mutates `cell.value` in place, printing `9`.

### 2. Sequential Aliasing Observes the Latest Write

```flurry
fn write_then_read(first: *i32, second: *i32) -> i32
where outcomes write(first) and read(second)
{
    first.* = 11;
    second.*
}

test sequential_aliasing {
    var number = 3i32;
    let result = write_then_read(number.ref, number.ref);
    println("{}", result);
}
```

Output: `11`. Because `write_then_read`'s signature does not promise that `first` and `second` are disjoint, both the verifier and the optimizer must account for the aliased case where `first` and `second` refer to the same `i32` storage.

### 3. Intermediate Pointer Slots Do Not Become Target Dependencies

```flurry
test intermediate_slot_ends {
    var number = 5i32;
    let second = do {
        let first = number.ref;
        first
    };
    number = 8i32;
    println("{}", second.*);
}
```

Output: `8`. Although `first`'s local stack slot ends when the `do` block exits, `second` holds a direct dependency on `number`, not on `first`.

### 4. Exact Overwrite Performs a Strong Update on Dependencies

```flurry
fn choose_outer(outer: *i32) -> *i32 {
    let local = 1i32;
    var saved = local.ref;
    saved = outer;
    saved
}
```

`saved` is a single, unambiguous local slot. Overwriting `saved = outer;` replaces `saved`'s dependency on `local` with `outer`'s dependency (a **strong update**), so `saved` no longer carries any dependency on the soon-to-expire `local`. Returning `saved` succeeds while preserving `outer`'s original validity obligations.

### 5. Holding a Stale Pointer vs. Dereferencing It

```flurry
test stale_pointer_not_dereferenced {
    var saved: ?*i32 = null;
    do {
        let temp = 42i32;
        saved = temp.ref;
        -- Legal here: `temp` is still alive.
        if saved is ptr? do {
            println("inside {}", ptr.*);
        }
    }
    -- `temp` is now dead, so `saved` holds a stale representation.
    -- Letting `saved` drop here is legal because `?*i32` has trivial cleanup
    -- and does not dereference the stale address.
    -- Rejected if uncommented:
    -- if saved is ptr? do { println("{}", ptr.*); }
}
```

Inside the `do` block, `temp` is live and dereferencing succeeds. After the `do` block exits, `saved` may sit unaccessed and drop trivially, or be overwritten with a fresh valid pointer, but attempting to dereference `ptr.*` is rejected statically.

### 6. Target-Guided Read vs. Pointer Preservation

```flurry
struct Pair {
    left: u32,
    right: u32,
}

fn sum_pair(p: *Pair) -> u32 {
    -- Explicit `u32` target inserts a checked `Copy` read on each field pointer.
    let a: u32 = p.left;
    let b: u32 = p.right;
    a + b
}

fn borrow_left(p: *Pair) -> *u32 {
    -- No value target conversion; returns the `*u32` field pointer directly.
    let ptr = p.left;
    ptr
}
```

### 7. Incomplete Pointee Layout Enables Recursive Pointer Structs

```flurry
struct Node {
    value: i32,
    next: ?*Node,
}

fn sum_two_nodes(head: *Node) -> i32 {
    let first: i32 = head.value;
    let rest = if head.next.* is next_ptr? do {
        next_ptr.value.*
    } else {
        0i32
    };
    first + rest
}
```

Because `*Node` has fixed `usize` width and does not unfold the full by-value layout of `Node`, `Node` can legally contain `?*Node`.

### 8. Aliased Write Invalidates Prior Content Facts

```flurry
fn checked_update(first: *i32, second: *i32) -> i32
where
    requires second.* > 0,
    outcomes write(first) and read(second),
{
    -- Before the write, `second.* > 0` holds.
    first.* = -1i32;
    -- Because `first` and `second` are NOT proven disjoint,
    -- the prior fact `second.* > 0` is revoked by `first.* = -1i32`.
    -- Re-assuming `second.* > 0` here without a disjointness contract is rejected.
    second.*
}
```

If a caller needs `second.* > 0` to survive the write to `first`, the function signature must explicitly establish disjointness between `first` and `second` (see [Memory Views](memory-views.md) and [Memory Effects](memory-effects.md)).

### 9. Weak Update Through an Ambiguous Pointer Target

```flurry
fn overwrite_selected(flag: bool, a: *i32, b: *i32, replacement: *i32) -> *i32 {
    var slot_a = a;
    var slot_b = b;
    let chosen: **i32 = if flag { slot_a.ref } else { slot_b.ref };
    -- `chosen` may refer to either `slot_a` or `slot_b`:
    -- writing `chosen.* = replacement` performs a conservative weak update,
    -- keeping prior dependencies on whichever slot was not overwritten.
    chosen.* = replacement;
    slot_a
}
```

Unlike `choose_outer` (where `saved` is a single unambiguous local variable permitting a strong update), writing through an ambiguous `**i32` cannot erase all prior dependencies from `slot_a`.

## Key Differences from Rust, Zig, C, and C++

| Language | Comparison with Flurry |
|---|---|
| **Rust** | Rust divides pointers into shared references (`&T`), exclusive mutable references (`&mut T`), and raw pointers (`*const T` / `*mut T`) whose dereference requires `unsafe`. Rust's exclusivity rules on `&mut T` should not be projected onto Flurry's `*T`, which allows sequential aliasing by default and proves disjointness via contracts where needed. Reference: [Rust Pointer Types](https://doc.rust-lang.org/reference/types/pointer.html). |
| **C / C++** | Machine-level representation of `*T` closely matches C/C++ pointers, but ordinary C/C++ pointer types carry no static per-access liveness, initialization, or post-write invalidation checking. |
| **Zig** | Zig encodes properties such as `const`, alignment, and sentinel termination directly inside pointer types. Flurry tracks concrete target identities, liveness generations, and read/write permissions through program contracts and reachability analysis. |

## Runtime Implementation Guidance

- **Zero overhead for ordinary pointers**: Field pointers compute directly from a valid base address plus a constant struct layout offset; copying a pointer copies its machine address without touching pointee memory. Static reachability and validity tracking adds **zero** runtime metadata to ordinary `*T` machine representations.
- **Dynamic validation patterns in libraries**: Libraries that require runtime validity proofs across dynamic object lifecycles (such as ECS arenas or handle tables) can layer generational handles or access leases on top of pointers. A fresh pointer produced by validating a generational handle carries a **new** access qualification distinct from any previously expired pointer; any runtime monitor must preserve the coupling between the validation check and subsequent dereferences.

## Compiler Implementation Guidance

- **Separate slot, target region, and access preconditions**: The analyzer tracks three distinct entities for every pointer expression: (1) the slot holding the pointer value itself, (2) the abstract memory region(s) the pointer targets, and (3) the preconditions required by each dereference or field projection.
- **Explicit read insertion**: Field projection (`p.field`) always produces a field pointer (`*FieldType`) first; reading the pointer value itself or performing a target-guided `Copy` read of the field inserts explicit checked `read` operations in normalized IR.
- **Alias-aware call-site summary instantiation**: Before instantiating a callee's `outcomes` / `requires` / `ensures` summary at a call site, resolve the actual aliasing relations among all pointer arguments. Because two pointer arguments may alias unless explicitly proven disjoint, the checker must never assume distinct objects when applying a function summary.
- **Strong vs. weak dependency updates**: Overwriting a single proven concrete slot performs a **strong update** (replacing its old target set with the new target). When an assignment target may denote multiple slots (via an ambiguous alias or loop-summarized location), perform a **weak update** that conservatively preserves all previously reachable dependencies.
- **Precise four-way diagnostics**: Pointer-access diagnostics should clearly distinguish among four distinct failure modes:

| Failure Mode | Trigger Condition | Diagnostic Focus |
|---|---|---|
| **Invalid pointer slot** | The variable or field holding `*T` itself is uninitialized or expired | Points to the pointer slot's own move/lifetime state |
| **Expired target generation** | The pointed-to allocation or stack frame has ended | Points to where the target dropped and where the pointer captured it |
| **Uninitialized target** | Target storage is still alive, but the accessed place/field is `MovedOut` or uninitialized | Points to the partial move or uninitialized `static var` declaration |
| **Invalidated prior fact** | Target is alive and initialized, but an intervening aliased write revoked a required content invariant | Points to the intervening write and notes the missing disjointness proof |
