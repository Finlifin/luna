# Moves and Initialization

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/resource-management/moves-and-initialization.md)

## Overview

Moving transfers a value from its current place into a new destination place. After the move, the source place no longer holds the value, yet any external allocation owned by that value (such as a heap-allocated string buffer) remains alive at its existing address and now belongs to the destination.

Moving a single field out of an aggregate does not automatically make the rest of the aggregate unusable. Remaining initialized fields stay accessible, and whether a subsequent read, re-initialization, or cleanup is legal depends strictly on which sub-places remain initialized and which sub-places the upcoming operation or destructor actually accesses.

This chapter defines place initialization states, partial moves and re-initialization, field-level `Copy` vs. move behavior during destructuring, and the rule that moving bytes never automatically rewrites internal pointers.

## Syntax

Moving has no dedicated keyword or operator. Whenever a value is delivered in any by-value syntactic position, the compiler selects either bitwise copying or moving based on proven `Copy` capability (see [Once, Clone, and Copy](once-clone-copy.md)):

```text
value_binding -> let pattern (: expr)? = expr
    | var pattern (: expr)? = expr
field -> expr.id
return_statement -> return expr? (while expr)?
application -> expr(argument*)
```

## Formal Definition

### 1. Source and Destination Place States

A move requires the source place to hold a value satisfying its type contract on the current control-flow path. Upon successful delivery:

- **Destination state**: receives the value, its real memory dependencies (e.g., reachability to external buffers), and its transferable cleanup obligations.
- **Source state**: transitions to **moved-out** at the exact granularity of the moved place (a whole binding or a projected sub-place).

Critically, **moved-out does not mean "zeroed"** and does not mean the underlying memory bytes were freed or overwritten. Even if the source memory still holds the identical bit pattern at runtime, the program may no longer treat that place as holding a valid value.

The compiler tracks three distinct initialization states per place node:

| State | Meaning | Permitted Operations |
|---|---|---|
| **Fully initialized** | The place and all of its constituent sub-places hold valid values | Whole-value read/move/copy, pointer access, field access, full cleanup |
| **Partially initialized** | Some sub-places are initialized while one or more sub-places are moved-out or uninitialized | Access or move remaining initialized sub-places; re-initialize empty sub-places; partial cleanup of remaining fields |
| **Moved-out / Uninitialized** | The place holds no valid value | Re-initialization (writing a fresh valid value); no reads, moves, or drops |

Reading or moving an entire aggregate requires every sub-place needed by that operation to be initialized. Conversely, accessing a field that remains initialized—and is independent of any moved-out sibling field—proceeds normally under that field's own contract.

#### Place-Tree State Transitions

| Operation on Place `P` | Required Prior State of `P` | Resulting State of `P` | Effect on Enclosing Parent Aggregate |
|---|---|---|---|
| **Move out of `P`** (non-`Copy`) | `Initialized` | `MovedOut` | Parent becomes `PartiallyInitialized` (or `MovedOut` if all sub-places are empty) |
| **`Copy` read from `P`** | `Initialized` | `Initialized` (unchanged) | Unchanged |
| **Pointer observation (`P.ref`)** | `Initialized` (or valid storage for target-specific ops) | Unchanged | Unchanged |
| **Write to `P` when `MovedOut`** | `MovedOut` | `Initialized` (no old `Drop`) | Parent returns to `Initialized` if all siblings are now `Initialized` |
| **Write to `P` when `Initialized`** | `Initialized` | `Initialized` (runs old `Drop` first) | Unchanged (stays initialized after overwrite) |
| **Branch join (`Initialized` + `MovedOut`)** | Branch-dependent | `PathDependent` | Parent becomes `PathDependent`; runtime drop flag needed if exited in this state |

### 2. Partial Moves, Destructuring, and Re-Initialization

#### Partial Move Semantics

Moving out a field of an aggregate transfers that field's cleanup obligation to the destination while leaving all sibling fields intact in the parent aggregate:

1. **Selective cleanup**: When the partially moved parent later leaves scope, automatic drop elaboration drops only the fields that remain initialized (see [Drop Elaboration](drop-elaboration.md)).
2. **Contract-driven `Drop` interaction**: Merely implementing a custom `Drop` for a type does **not** impose a blanket ban on partial moves out of that type. Instead, acceptability is determined by the **actual preconditions of the user `Drop` and remaining field cleanups**:
   - If the user `Drop` does not read or depend on the moved-out field, the partial move is legal without re-initialization.
   - If the user `Drop` requires the moved-out field, that field must either be legally re-initialized before cleanup runs, or the type must provide a verified contract capable of handling the partial state.

#### Per-Field `Copy` vs. Move in Destructuring

Field bindings inside destructuring patterns distinguish `Copy` and non-`Copy` fields individually. Copying a `Copy` field out of an aggregate leaves the original field in the parent object **initialized**, so the parent's `Drop` can still read it:

```flurry
struct Packet { ready: bool }

impl Drop for Packet {
    fn drop(*self) {
        assumes self.ready.*;
    }
}

fn read_ready() -> bool {
    let { ready } = Packet { ready: true };
    ready
}
```

In `read_ready`, extracting `ready` copies the `bool` field rather than moving it out; when the temporary `Packet` drops at the end of the `let` statement, `self.ready.*` remains initialized and `assumes self.ready.*` holds.

Additional destructuring rules:

- **Mixed fields in one pattern**: A single destructuring pattern may copy a `bool` field while simultaneously moving a non-`Copy` affine field. The remaining parent's `Drop` may read the copied field, but cannot unconditionally read the moved field.
- **Nominal `Copy` required**: A field of a user-defined nominal struct type requires its **own** `Copy` implementation to be copied during destructuring—even if that inner struct contains only a `bool`.
- **Nested destructuring**: Multi-level nested destructuring applies the exact same per-field `Copy`-vs.-move rule recursively to every enclosing parent aggregate.
- **Linear structs**: Note that for `Linear` structs, complete visible field destructuring is required per DR-0020 (see [Once, Clone, and Copy](once-clone-copy.md#6-linear-and-its-inclusion-relation-with-once)).

#### Re-Initializing a Moved-Out Place

Writing a fresh valid value into a moved-out place (or a moved-out field of a partially moved aggregate) restores that place to the initialized state:

- Once all moved-out fields of an aggregate have been re-initialized, the aggregate returns to the **fully initialized** state and may again be moved, passed, or returned as a whole.
- Because the target sub-place was moved-out, re-initialization installs the new value directly without running `Drop` on the previously moved-out value.
- Re-initialization must genuinely construct and write a valid value; an implementation or unsafe bypass cannot "resurrect" a moved-out slot merely by flipping an initialization flag.
- Conversely, assigning to a sub-place that is still initialized triggers ordinary [overwriting assignment](bindings.md#3-overwriting-assignment) and must discharge the old obligation first.

### 3. Moves Do Not Relocate Pointers

Moving an aggregate copies or transfers its descriptor bytes to a new address, but **never rewrites pointers** inside or outside the aggregate:

- **Heap / external allocation views remain valid**: If a view (such as `str`) points into an independent heap allocation owned by a descriptor (such as `String`), moving the `String` descriptor transfers ownership of the heap allocation without moving the heap characters. Provided the allocation and its required invariants remain intact, the view stays valid.
- **Inline field pointers become stale on move**: A pointer obtained via `.ref` to an inline field of a local struct points to the **original stack/object address**. Moving the struct's bytes to a return slot or another binding does not update that pointer to follow the moved bytes.
- **Exit cleanup happens after return-value evaluation**: Returning an expression is valid only if all dependencies of the returned value remain valid **after** the function's remaining local cleanup executes. A pointer or view that happened to be valid at the moment the return expression was evaluated is still rejected if exiting the function drops the owning storage it depends on.

| Pointer / View Source | Survives Moving the Enclosing Struct? | Reason |
|---|---|---|
| Heap allocation view (`str` pointing into owned `String`'s buffer) | **Yes** (if owner moves with it and buffer is not reallocated/freed) | Moving the `String` descriptor does not move the heap buffer address |
| Pointer to external caller-owned storage (`outer: *i32`) | **Yes** (while caller's storage remains live) | Target lives outside the moved struct's stack frame |
| Pointer to inline field of local struct (`local.value.ref`) | **No** | Moving struct bytes does not rewrite the pointer; old stack slot expires at scope exit |
| View into a sibling field left behind in the local frame (`packet.storage` dropped on exit) | **No** | Remaining local cleanup frees the target buffer after return expression evaluation |

## Common Examples

### 1. Moving an Owner Preserves Its External Character Allocation

```flurry
struct TextPacket {
    storage: String,
    view: str,
}

fn make_packet() -> TextPacket {
    let storage = "hello".to_string();
    let view = storage.as_str();
    TextPacket { storage: storage, view: view }
}

fn pass_packet(packet: TextPacket) -> TextPacket {
    packet
}

test move_preserves_heap_allocation {
    let packet = pass_packet(make_packet());
    println("{}", packet.view);
}
```

Here `view` points into the heap character buffer owned by `storage`, not into the local `String` descriptor slot. Moving `storage` into `TextPacket` and moving `TextPacket` across `pass_packet` leaves the character buffer at the same heap address. When `packet` exits scope, fields drop in reverse declaration order: `view`'s trivial cleanup runs first, followed by `storage` freeing the character buffer.

### 2. Returning the Owner vs. Returning a View Into Remaining Storage

```flurry
fn take_storage(packet: TextPacket) -> String {
    packet.storage
}

-- Rejected: remaining cleanup of `packet.storage` invalidates the returned `str`.
fn take_view(packet: TextPacket) -> str {
    packet.view
}
```

- In `take_storage`, moving `packet.storage` out transfers the character buffer's ownership to the return value. On function exit, only `packet.view` remains in `packet`; its trivial cleanup does not read or release the characters, so the returned `String` is sound.
- In `take_view`, `packet.view` is copied/returned while `packet.storage` remains behind in `packet`. When `take_view` exits, `packet.storage` drops and frees the heap buffer, leaving the returned `str` dangling—so the compiler rejects `take_view`.

### 3. Re-Initializing a Moved-Out Field

```flurry
struct TextPair {
    first: String,
    second: String,
}

fn replace_first(pair: TextPair) -> TextPair {
    let previous = pair.first;
    println("{}", previous.as_str());
    pair.first = "replacement".to_string();
    pair
}
```

When `pair.first` is moved into `previous`, `pair` becomes partially initialized (`pair.first` is moved-out, `pair.second` remains initialized). Installing `"replacement".to_string()` into `pair.first` does not run `Drop` on the old `String` because `previous` now owns it (and drops it at function exit). With both fields initialized again, returning `pair` delivers a complete `TextPair`.

### 4. Inline Field Addresses Do Not Follow a Return Move

```flurry
struct InlineLink {
    value: i32,
    pointer: ?*i32,
}

-- Rejected: `pointer` still targets `local.value`'s stack slot,
-- which ends when `escape_inline` returns.
fn escape_inline() -> InlineLink {
    let local = InlineLink { value: 7, pointer: null };
    local.pointer = local.value.ref;
    local
}
```

If a data structure requires address stability (such as intrusive links or pinned self-referential state), that guarantee must be supplied explicitly by its construction, storage, and relocation contracts. Copy-elision or return-value optimization (RVO/NRVO) is **never** accepted as a justification for source-level soundness.

### 5. Conditional Move and Path-Sensitive Re-Initialization

```flurry
fn maybe_refresh(pair: TextPair, refresh: bool) -> TextPair {
    if refresh {
        let old = pair.first;
        println("discarding {}", old.as_str());
        pair.first = "fresh".to_string();
    }
    -- On both branches, `pair.first` and `pair.second` are initialized.
    pair
}

-- Rejected: `pair.first` is moved-out on the `refresh == true` branch
-- and not restored before returning the whole `pair`.
fn broken_conditional(pair: TextPair, refresh: bool) -> TextPair {
    if refresh {
        let old = pair.first;
        println("discarding {}", old.as_str());
    }
    pair
}
```

At the join point after `if`, `maybe_refresh` proves both branches leave `pair` fully initialized. In `broken_conditional`, the join state for `pair.first` is path-dependent (moved-out on one predecessor), so returning the whole `pair` is rejected statically.

### 6. Mixed `Copy` and Affine Fields in One Destructuring Pattern

```flurry
struct Flag {
    ready: bool,
}

struct Job {
    active: bool,
    flag: Flag,
    payload: String,
}

impl Drop for Job {
    fn drop(*self) {
        -- Valid when `active` was copied out: `self.active.*` is still initialized.
        assumes self.active.*;
    }
}

fn take_payload(job: Job) -> String {
    -- `active` (`bool`) is `Copy`, so it is copied and remains initialized in `job`.
    -- `payload` (`String`) is moved out; `job.drop` does not read `payload`.
    let Job { active, payload, ... } = job;
    if active {
        println("active job");
    }
    payload
}

-- Notice that `Flag` is a nominal struct without `Copy`:
-- even though its sole field is `bool`, destructuring `flag` out of `Job`
-- moves `job.flag` rather than copying it.
fn take_flag(job: Job) -> Flag {
    let Job { flag, ... } = job;
    flag
}
```

In `take_payload`, `active` is copied (so `Job.drop` can legally inspect `self.active.*`), while `payload` is moved out and skipped by automatic field cleanup. By contrast, `Flag` has no `Copy` implementation, so extracting `flag` moves it out of `job` despite its single `bool` field.

### 7. Nested Aggregate Partial Move and Selective Cleanup

```flurry
struct Envelope {
    header: TextPair,
    footer: String,
}

fn extract_first_and_footer(env: Envelope) -> Tuple<String, String> {
    -- Moves `env.header.first` and `env.footer`;
    -- only `env.header.second` remains initialized inside `env`.
    let first = env.header.first;
    let footer = env.footer;
    -- At function exit, automatic cleanup drops ONLY `env.header.second`.
    (first, footer)
}
```

Because the compiler tracks initialization at leaf place-tree granularity, moving `env.header.first` leaves `env.header.second` intact and droppable while avoiding any double drop on `env.header.first` or `env.footer`.

### 8. Strong Update Requires a Single Concrete Target

```flurry
fn reinit_direct(initial: TextPair) -> TextPair {
    var pair = initial;
    let old = pair.first;
    println("old {}", old.as_str());
    -- Direct re-initialization of a single unambiguous owned sub-place restores
    -- `pair.first` from `MovedOut` to `Initialized`.
    pair.first = "new".to_string();
    pair
}

-- By contrast, if a pointer `slot` may alias one of several array elements
-- across loop iterations, writing `slot.* = ...` cannot discharge a single
-- static `MovedOut` obligation on an unaliased sibling place.
```

Strong updates apply only when the compiler proves the destination denotes one exact concrete runtime instance; ambiguous aliases or loop-summarized places fall back to conservative state tracking.

## Key Differences from Rust, Zig, C, and C++

| Language | Comparison with Flurry |
|---|---|
| **Rust** | Rust also tracks per-field initialization after partial moves, but prohibits moving out of any type that implements `Drop` (to guarantee `Drop::drop(&mut self)` always observes a fully initialized struct). Flurry instead evaluates partial moves against the actual field accesses and preconditions of the user `Drop` implementation. Reference: [Rust Partial Move](https://doc.rust-lang.org/rust-by-example/scope/move/partial_move.html). |
| **C** | C struct copies duplicate raw bytes and never fix up self-referential pointers or track moved-out fields. |
| **C++** | C++ permits custom move constructors to repair internal pointer relationships during relocation, whereas plain bitwise copies do not. Flurry separates address-stable storage contracts from ordinary moves and verifies pointer targets statically across moves and returns. |
| **Zig** | Zig likewise handles address stability through explicit library protocols (such as pinned init patterns); Flurry integrates these target-address relationships directly into its access and function-exit validity checks. |

## Runtime Implementation Guidance

- **Static vs. dynamic drop flags**: An aggregate's initialization state can be represented per field at runtime using drop flags only on control-flow paths where initialization is dynamically branch-dependent. Whenever initialization state is statically known along every path, **zero** runtime drop flags are emitted.
- **Flags select cleanup, not validity**: Runtime initialization flags exist strictly to decide which fields require `Drop` on dynamic exit paths; they never substitute for static proof of object validity prior to reads or moves.
- **Semantics before copy elision**: Backends may apply direct return-slot construction or move elision as an optimization, **only after** the move has been verified sound under semantic transfer rules. A backend must never allow a program relying on a dangling local stack address to pass checking merely because codegen happened to construct the value in place.

## Compiler Implementation Guidance

The compiler models every local root as a **place tree** where each node (root, struct field, tuple element, active enum payload) tracks at least three states: `Initialized`, `MovedOut`, or `PathDependent`. Moving a sub-place updates only that subtree rather than invalidating sibling fields in the enclosing aggregate.

For each move and exit boundary, the compiler executes six steps:

1. **Check delivery preconditions**: confirm the moved sub-place is `Initialized` and satisfies the destination's type and capability requirements.
2. **Transfer dependencies and obligations**: migrate reachability dependencies and transferable cleanup obligations from the source sub-place to the destination.
3. **Update source place tree**: mark the source sub-place `MovedOut` and propagate partial-initialization status up to enclosing parent nodes.
4. **Verify remaining accesses and cleanups**: confirm that all subsequent reads, mutations, user `Drop` bodies, and remaining field drops do not require any `MovedOut` sub-place.
5. **Restore on re-initialization**: when a valid value is written to a `MovedOut` sub-place, transition it back to `Initialized` and recompute parent completeness.
6. **Check exit order**: at every return or scope exit, transfer the return result first, execute all remaining local cleanups in order, and **then** verify that every memory dependency of the returned result remains valid.

**Strong-update restriction**: Transitioning a place from `MovedOut` to `Initialized` (or replacing old dependencies with new ones via strong update) is sound **only** when the target is proven to denote a single concrete runtime instance. Places behind uncertain aliases or summarized across loop iterations must be updated conservatively and may never clear prior dependencies via a single write.

**Diagnostic classification**: Place-tree diagnostics should separate four concrete failure classes:

| Failure Class | What Went Wrong | Required Diagnostic Details |
|---|---|---|
| **Use after whole move** | Reading or moving a binding that was previously moved out | Show the earlier move site and explain that the type does not implement `Copy` |
| **Whole-aggregate use after partial move** | Moving or passing an aggregate while one or more fields remain `MovedOut` | Identify the exact moved-out field(s) and where they were moved |
| **`Drop` requires a moved-out field** | Scope exit runs a user `Drop` that reads a field moved out earlier | Point to both the field move site and the field access inside `Drop.drop` |
| **Dangling inline pointer on exit** | Returning a value containing a pointer to a local stack field | Distinguish inline stack address capture from heap-backed views and note exit cleanup |
