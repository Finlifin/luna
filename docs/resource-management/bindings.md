# Bindings and Assignment

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/resource-management/bindings.md)

## Overview

A binding gives a name to a storage location or compile-time value. In Flurry, `let` restricts whole-value reassignment through that binding name, while `var` permits whole-value reassignment. Neither keyword replaces an object's access, mutation, or cleanup contracts.

When an assignment overwrites a place that already owns a resource, Flurry enforces a strict evaluation and cleanup order: the replacement value is constructed **first**, and only after it succeeds is the old value dropped and replaced. If computing the new value fails or exits early, the assignment never destroys the old value prematurely.

This chapter specifies the semantics of `let`, `var`, `const`, `static`, and `static var` declarations, shadowing, overwriting assignment, compound assignment (including `BitVec` sub-views), and binding drop-slot ordering.

## Syntax

```text
let_decl -> let pattern (: expr)? = expr (else block)?
var_decl -> var pattern (: expr)? = expr (else block)?
const_decl -> const id (: expr)? = expr
static_def -> static var? id : expr (= expr)?
assignment -> expr = expr
```

Pattern matching and `else` refutable-binding rules are defined in [Pattern Matching](../control-flow/pattern-matching/index.md). Compile-time evaluation of `const` bindings is specified in [Compile-Time Computation](../comptime/index.md).

## Formal Definition

### 1. Declaration Forms: `let`, `var`, `const`, `static`, and `static var`

| Declaration | Storage & Phase | Core Constraint |
|---|---|---|
| `let` | Local runtime (or comptime) binding | Forbids using this binding name directly as the target of a whole-value assignment (`name = ...`) |
| `var` | Local runtime (or comptime) binding | Permits using this binding name directly as the target of a whole-value assignment (`name = ...`) |
| `const` | Compile-time constant value | Establishes a compile-time value evaluated and substituted per comptime rules; has no runtime storage identity |
| `static` | Runtime global storage (static lifetime) | Immutable global storage; requires both an explicit type annotation and an initializer, and requires `T :- Sync` |
| `static var` | Runtime global storage (static lifetime) | Mutable global storage; requires an explicit type annotation; initializer may be omitted; all reads, writes, and mutable references require `unsafe` |

#### `let` Restricts Rebinding, Not Object Mutability

`let` does **not** freeze the contents of the bound object. Flurry deliberately separates "binding cannot be reassigned as a whole" from "object storage is read-only":

- `let x = ...` forbids whole-value assignment through the identifier itself (`x = new_val` and compound assignment `x += 1` are rejected).
- Writing to fields (`x.field = new_val`), mutating through a pointer (`let p = x.ref; p.* = new_val`), and calling mutating methods via `*self` remain governed strictly by the object's memory and safety contracts—not by whether the local binding was introduced with `let` or `var`.
- Consequently, the compiler and programmer must **never** deduce read-only storage, immutability, or concurrent read-only safety solely from the presence of `let`.

#### Binding Assignability and Mutability Matrix

| Operation | `let x` | `var x` | `static X` | `static var X` |
|---|---|---|---|---|
| Direct whole-value reassignment (`x = v`) | **Rejected** | Allowed | **Rejected** | Allowed in `unsafe` |
| Compound whole-value assignment (`x += 1`) | **Rejected** | Allowed | **Rejected** | Allowed in `unsafe` |
| Named field write (`x.field = v`) | Allowed (per object contract) | Allowed (per object contract) | **Rejected** in `safe` | Allowed in `unsafe` |
| Taking address (`x.ref`) | Allowed (`*T`) | Allowed (`*T`) | Allowed (`.read_only` in `safe`) | Allowed in `unsafe` |
| Writing through pointer (`let p = x.ref; p.* = v`) | Allowed (per object contract) | Allowed (per object contract) | **Rejected** in `safe` | Allowed in `unsafe` |
| Reading in runtime `pure fn` (P4) | Allowed if local / pure | Allowed if local / pure | Allowed if pure data (no interior mutability) | **Rejected** |

#### Mandatory Initializers on `let` and `var`

Both `let` and `var` declarations **must** carry an initializer expression. A type annotation cannot substitute for an initializer: writing `var value: u32;` is **not** a deferred-initialization syntax. Although Flurry's resource analysis models an "uninitialized place" state across control flow (for instance, after a move or in an uninitialized `static var`), that internal state does not introduce an initializer-less `let`/`var` declaration form.

#### Patterns, Wildcards, and Shadowing

The left-hand side of `let` and `var` is a general pattern:

- Ordinary identifier bindings take by-value delivery (moving or copying per [Once, Clone, and Copy](once-clone-copy.md)).
- The wildcard pattern `_` does not create a by-value binding; its interaction with existing places and newly produced temporaries is specified in [Temporaries and Discards](temporaries.md).
- **Shadowing** creates a brand-new binding with its own independent storage slot and cleanup obligation. Shadowing neither assigns to nor drops the shadowed binding early; the old binding retains its original cleanup slot at scope exit.
- Within a sequential block, a new binding shadows an identically named earlier binding only **after its initializer completes**. Thus `let x = transform(x);` resolves the `x` inside `transform(x)` to the older binding. Full lexical name-resolution rules appear in [Scope and Paths](../code-organization/scope-and-paths.md).

### 2. `static` Global Storage (DR-0016)

`static id : expr = expr` and `static var id : expr (= expr)?` declare global storage locations with static lifetime. Unlike `const`, which denotes a compile-time value without a guaranteed unique runtime address, every read of or `.ref` taken on a `static` / `static var` refers to the **same runtime storage entity**. Flurry strictly separates read-only and mutable global storage:

- **Default immutable `static`**: `static id : T = init` declares immutable static storage (pure data may be placed in `.rodata`). It **requires `T :- Sync`**, forbids direct assignment `id = ...`, and forbids mutable writes in `safe` code (a pointer obtained via `id.ref` carries `.read_only` permission and cannot be written through in `safe` regions). Pure-data read-only `static` items without interior mutability—such as `static LUT: Array<u8, 256> = [...]`—may be safely read inside runtime `pure fn` (P4) functions (see [Runtime Purity](runtime-purity.md)).
- **Thread-safe mutable global state**: When a program needs mutable global state shared safely across threads, it must store a `Sync` interior-mutability synchronization primitive (such as `Atomic*`, `Mutex<T>`, `RwLock<T>`, or `OnceLock<T>`) inside an **immutable `static`**. The synchronization primitive itself enforces concurrent safety and defines the P0 / non-P4 effect boundary.
- **Explicit mutable `static var`**: `static var id : T (= init)?` declares raw mutable global storage. If `= init` is omitted, the storage starts in the **uninitialized** state, and reading it before initialization is proven constitutes an uninitialized-access error. Because any thread can access a global symbol directly without closure capture, **every read, write, and mutable reference to a `static var` must appear inside an `unsafe` block**. Accessing a `static var` carries an external-mutable-state effect and disqualifies the enclosing function from `pure fn` (P4).
- **Phase and lifetime**: Both `static` and `static var` are strictly **runtime** storage. They **cannot** be read, written, or have their addresses taken during `comptime` evaluation. Their initializer expressions are evaluated as compile-time constants and laid out statically before program startup. Static bindings never run automatic `Drop` on scope or program exit.

| Property | `const` | `static` | `static var` |
|---|---|---|---|
| Unique runtime address (`.ref`) | No (compile-time value) | Yes (`.read_only` view in `safe`) | Yes (`unsafe` required) |
| Type annotation required | Optional | Required | Required |
| Initializer required | Required | Required | Optional (uninitialized if omitted) |
| `T :- Sync` required | No | Yes | No (caller upholds sync in `unsafe`) |
| Usable in `comptime` | Yes | No | No |
| Readable in runtime `pure fn` (P4) | Yes | Yes (if pure data, no interior mutability) | No |
| Automatic `Drop` at program exit | N/A | No | No |

### 3. Overwriting Assignment

The rules below govern overwriting assignment (`target = rhs`) for ordinary places carrying known cleanup obligations. Assignments into `union` shared storage follow their own separate contract and do not implicitly invoke `Drop` on an inactive or previous member; see [Unions](../type/user-defined-types/unions.md).

For a valid assignment `target = rhs`, both the target place expression and the right-hand side expression obey normal evaluation order and are each evaluated **exactly once**. Resource transitions occur in four strict steps:

1. **Evaluate and acquire the replacement value**: `rhs` is evaluated and delivers the new value; the current computation holds its temporary cleanup obligation until installation completes.
2. **Re-verify target writability**: the compiler confirms that the already-located target place remains valid and writable after `rhs` has run (for example, `rhs` has not freed or invalidated the container holding `target`).
3. **Discharge any remaining old obligation**: if the target place still holds an initialized old value, its cleanup (`Drop` + field drops) runs now. If evaluating `rhs` legally moved the old value out of the target place, the old obligation is already gone and must **not** be dropped a second time.
4. **Verify post-drop preconditions and install**: the compiler verifies the final installation preconditions, writes the new value into the target place, and transfers the temporary cleanup obligation to the target.

#### Failure and Non-Normal Completion Boundaries

- **When `rhs` fails (error propagation, panic, early return, or aborting effect)**: cleanup discharges only the temporaries that finished constructing during `rhs` and remain owned by the current computation. The target's old value stays **untouched** by the assignment itself. However, this failure guarantee does **not** roll back side effects, mutations, I/O, or external calls that `rhs` already performed before failing.
- **When dropping the old value fails to complete normally**: the compiler cannot treat the new value as installed in the target place. Any remaining obligations (including the already-constructed new value held as a temporary) are handled along the real control-flow path; assignment does **not** synthesize transactional rollback around arbitrary destructors.

#### Overwriting Assignment State-Transition Matrix

| Scenario During `target = rhs` | Target State After `rhs` | Old-Value Drop Executed? | New-Value Disposition | Resulting Target State |
|---|---|---|---|---|
| **Normal overwrite** (target live, `rhs` succeeds) | Still initialized & writable | Yes (step 3) | Installed into `target` (step 4) | Initialized with new value; keeps original drop slot |
| **Overwrite of moved-out place** (`target` already moved out) | Moved-out | No (skipped) | Installed into `target` (step 4) | Restored to initialized; keeps original drop slot |
| **`rhs` moves old value out of `target`** | Moved-out by `rhs` | No (already moved) | Installed into `target` (step 4) | Initialized with new value; no double drop |
| **`rhs` fails / propagates `!` / early `return`** | Unchanged by assignment (retains any explicit writes `rhs` made) | No | Partial `rhs` temporaries dropped on exit edge | Old value remains intact in `target` |
| **Old `Drop.drop` aborts / exits non-normally** | Indeterminate / not installed | Began, did not complete normally | Staged new value dropped along abnormal exit path | New value is **not** marked installed |

### 4. Compound Assignment

The compound assignment operators `+=`, `-=`, `*=`, `/=`, and `%=` reuse the corresponding arithmetic trait protocols together with ordinary write-back checks:

1. **Locate target once**: the target place expression is evaluated **once** so function calls or side effects inside the target path never execute twice (once for read, once for write).
2. **Read, compute, write back**: the compiler reads the old value from the located place, evaluates the right-hand side, invokes the arithmetic protocol, and writes the resulting value back to the same target place.
3. **Early exit on RHS**: if the right-hand side returns early or propagates an error, the write-back does not occur, while any side effects already executed by the right-hand side remain in effect.

```flurry
typealias Byte = u8;

fn increment(pointer: *Byte) {
    assumes pointer.* < 255;
    pointer.* += 1;
}

fn example() -> bool {
    var count: Byte = 3;
    count *= 2;
    increment(count.ref);
    count == 7
}
```

All ordinary safety and type checks apply in full: arithmetic overflow checks, whole-binding assignability (`let count: Byte = 3; count += 1;` is still rejected), the arithmetic protocol's return type, and resource delivery. Directly supported targets include local bindings, named struct fields, explicit dereferences (`pointer.*`), and `BitVec` sub-views over those places; general indexed places require the corresponding place-preparation protocol.

#### `BitVec` Sub-View Compound Write-Back

Compound assignment onto a `BitVec` sub-view obeys an exact snapshot-free read-modify-write discipline:

1. **Pin base and indices first**: fix the target base pointer, then evaluate and save all indexing / range bounds in order.
2. **Read current slice, evaluate RHS, compute**: read the selected bit slice, evaluate the right-hand side, and invoke the arithmetic protocol.
3. **Write back only the selected slice**: write the computed bit pattern back to the pinned target slice.

Important consequences of this sequence:

- **No stale overwrite of unselected bits**: if evaluating the right-hand side mutates bits **outside** the selected range, writing back the computed slice preserves those mutations rather than overwriting the surrounding word with an outdated snapshot.
- **Target pointer rebinding immunity**: if evaluating the range expression rebinds a local pointer variable, the already-pinned target base is unaffected.
- **Empty ranges and early exits**: an empty bit range still evaluates the right-hand side and invokes the arithmetic operation; if either the range expression or the right-hand side exits early, no write-back occurs.
- **Width preservation and RHS contextual typing**: the computed result must match the target bit-slice width (for dynamic ranges, the width must be inferable or supplied by a known `BitVec` type context). However, the right-hand side operand does **not** have to be a `BitVec` itself: its expected type comes strictly from the selected arithmetic protocol, so contextual enum variants, blocks, or conditionals on the RHS receive the protocol's parameter type without being prematurely forced to `BitVec`.
- **Comptime parity**: these exact rules apply identically in `comptime` invocations and do not grant `BitVec` any ad-hoc built-in arithmetic semantics outside ordinary trait protocols.

### 5. Fixed Cleanup Slot Ordering

A binding's cleanup position in its lexical scope is fixed permanently by its **declaration order**, never by its most recent assignment. Overwriting a `var` binding ends the old value's obligation immediately at the assignment site, and the newly installed value inherits the binding's original cleanup slot rather than moving to the end of the scope's drop list.

## Common Examples

### 1. `let` Does Not Freeze Object Contents

```flurry
struct Cell {
    value: u32,
}

test let_allows_field_and_pointer_writes {
    let cell = Cell { value: 1 };
    cell.value = 2;
    let pointer = cell.ref;
    pointer.* = Cell { value: 3 };
    println("{}", cell.value);
    -- Rejected: direct whole-value reassignment `cell = Cell { value: 4 };`
    -- violates `let` binding assignability.
}
```

This prints `3`. Both `cell.value = 2` and `pointer.* = Cell { value: 3 }` are legal as long as they preserve `Cell`'s object and field contracts.

### 2. Overwriting Assignment Preserves Scope-Exit Drop Order

```flurry
struct Trace {
    id: u32,
}

impl Drop for Trace {
    fn drop(*self) {
        println("drop {}", self.id.*);
    }
}

test overwrite_keeps_declaration_drop_order {
    var first = Trace { id: 1 };
    let second = Trace { id: 2 };
    first = Trace { id: 3 };
    println("body");
}
```

Output order:

1. `drop 1` (old value of `first` dropped when overwritten),
2. `body`,
3. `drop 2` (`second` was declared after `first`, so it drops first at scope exit),
4. `drop 3` (`first`'s current value drops at `first`'s original declaration slot).

### 3. Failed RHS Construction Preserves the Old Value

Continuing with `Trace` above:

```flurry
enum BuildErr {
    Refused,
}

fn build_trace(id: u32, fail: bool) -> !BuildErr Trace {
    println("build {}", id);
    if fail {
        error BuildErr.Refused
    } else {
        Trace { id: id }
    }
}

fn replace_trace(target: *Trace, fail: bool) -> !BuildErr void {
    target.* = build_trace(2, fail)!;
}

test failed_rhs_keeps_old_value {
    var value = Trace { id: 1 };
    replace_trace(value.ref, true)! {
        BuildErr.Refused => println("kept {}", value.id),
    }
}
```

Output order: `build 2`, `kept 1`, and finally `drop 1` at scope exit. If `build_trace` also mutated `target` before returning `error BuildErr.Refused`, the post-failure state reflects those real mutations.

### 4. Shadowing Maintains Two Independent Cleanup Obligations

```flurry
test shadowing_independent_drops {
    let value = Trace { id: 4 };
    do {
        let value = Trace { id: 5 };
        println("inner {}", value.id);
    }
    println("outer {}", value.id);
}
```

The inner binding prints `inner 5` and executes `drop 5` when the `do` block exits. The outer binding remains live throughout, printing `outer 4` and executing `drop 4` when `test` exits.

### 5. `static` vs. `static var` (DR-0016)

```flurry
static TABLE: Array<u8, 4> = [10u8, 20u8, 30u8, 40u8];
static var GLOBAL_COUNTER: u64 = 0u64;

pure fn lookup(index: usize) -> u8 {
    assumes index < 4;
    TABLE[index]
}

fn bump_global() -> u64 {
    unsafe {
        GLOBAL_COUNTER += 1u64;
        GLOBAL_COUNTER
    }
}

-- Rejected: writing to immutable `static` in safe code is forbidden.
-- fn bad_write() { TABLE[0] = 99u8; }

-- Rejected: reading `static var` outside `unsafe` is forbidden.
-- fn bad_read() -> u64 { GLOBAL_COUNTER }
```

`TABLE` is immutable pure data and can be read directly from a `pure fn`. `GLOBAL_COUNTER` requires `unsafe` on every access and disqualifies `bump_global` from `pure fn`.

### 6. RHS Moving the Old Value Out Before Overwrite

```flurry
test rhs_moves_old_before_overwrite {
    var target = Trace { id: 1 };
    -- Step 1 evaluates the RHS, moving the old `Trace` out of `target` to build a new one.
    -- Step 3 sees `target` is already moved-out, so it does NOT double-drop id 1.
    target = do {
        let old = target;
        Trace { id: old.id + 10 }
    };
    println("now {}", target.id);
}
```

Output order: `drop 1` (when `old` exits the inner `do` block), `now 11`, then `drop 11` at test exit. Because the RHS expression itself transferred the old value out of `target` while constructing the new value, step 3 of the overwrite sequence recognizes the moved-out state and skips old-value cleanup instead of double-dropping.

### 7. Shadowing Resolves the Initializer in the Outer Environment

```flurry
test shadowing_initializer_uses_outer_binding {
    let x = Trace { id: 10 };
    -- The `x.id` inside the RHS resolves to the outer `x` (id 10).
    -- The new `x` (id 11) shadows the outer name only after initialization finishes.
    let x = Trace { id: x.id + 1 };
    println("current {}", x.id);
}
```

Output order: `current 11`, `drop 11`, `drop 10`. Both bindings remain distinct local slots in reverse declaration order; shadowing neither drops nor overwrites the first `Trace { id: 10 }`.

### 8. Single Target Evaluation in Compound Assignment

```flurry
struct CounterPair {
    first: u32,
    second: u32,
}

fn pick_slot(pair: *CounterPair, calls: *u32) -> *u32 {
    calls.* += 1;
    pair.first
}

test compound_assignment_evaluates_target_once {
    var pair = CounterPair { first: 10, second: 20 };
    var calls = 0u32;
    -- `pick_slot` is called exactly ONCE even though `+=` both reads and writes.
    pick_slot(pair.ref, calls.ref).* += 5;
    println("{} {}", pair.first, calls);
}
```

Output: `15 1`. Evaluating the target place once guarantees side effects inside `pick_slot` do not repeat between reading `10` and writing back `15`.

### 9. `BitVec` Sub-View Compound Write-Back Without Clobbering Sibling Bits

```flurry
fn bump_low_nibble(word: *BitVec<8>, side_effect_target: *BitVec<8>) {
    -- 1. Pin `word` and range `0..4`.
    -- 2. Even if evaluating the RHS modifies upper bits `4..8` of `word`
    --    (when `side_effect_target` aliases `word`), writing back bits `0..4`
    --    preserves the updated upper bits instead of restoring an old snapshot.
    word.*[0..4] += do {
        side_effect_target.*[4..8] = 0b1010;
        1u8
    };
}
```

Notice two properties illustrated here:
1. Only the pinned slice `0..4` is written back after the arithmetic protocol finishes, so the RHS write to `4..8` survives intact even when `side_effect_target` aliases `word`.
2. The RHS yields `1u8` (determined by the arithmetic protocol's right-hand parameter type) rather than being prematurely forced to `BitVec<4>`.

### 10. Thread-Safe Global State Using Immutable `static` Plus `Sync` Primitive

```flurry
-- Valid: immutable `static` holding a `Sync` interior-mutability primitive.
-- Synchronization and non-P4 effect boundaries are governed by `AtomicU64`.
static REQUEST_COUNT: std.sync.AtomicU64 = std.sync.AtomicU64.new(0u64);

fn record_request() -> u64 {
    REQUEST_COUNT.fetch_add(1u64)
}

-- Rejected (DR-0016): reading `static` inside `comptime` is forbidden because
-- `static` denotes runtime storage.
-- const COMPTIME_SNAP: u8 = TABLE[0];
```

### 11. Refutable Pattern Bindings with `else`

```flurry
fn extract_or_zero(maybe: ?Trace) -> u32 {
    let value? = maybe else {
        return 0u32;
    };
    value.id
}
```

When `maybe` is `null`, the `else` block diverges immediately and `value` is never initialized or registered for cleanup. When `maybe` holds a `Trace`, ownership moves into `value`, which prints and drops at the end of `extract_or_zero`.

### 12. Common Rejected Binding Declarations

```flurry
-- Rejected: `var` requires an explicit initializer; type annotation alone
-- does not create a deferred-initialization binding.
-- var uninit_local: u32;

-- Rejected (DR-0016): `static` requires `T :- Sync` and an initializer.
-- static MISSING_INIT: u32;

-- Rejected: `let` forbids compound whole-value assignment just like `=`.
fn bad_let_compound() {
    let count: u8 = 3;
    -- count += 1;
}
```

Each of these is rejected statically at the declaration or assignment site rather than relying on runtime checks.

## Key Differences from Rust, Zig, C, and C++

| Language | Comparison with Flurry |
|---|---|
| **Rust** | Rust's non-`mut` bindings forbid both direct reassignment and taking `&mut` references to the bound place; that model does not transfer directly to Flurry's `let`, which only blocks direct whole-value reassignment through the binding name while permitting field and pointer mutation under object contracts. Reference: [Rust Assignment Expressions](https://doc.rust-lang.org/reference/expressions/operator-expr.html#assignment-expressions). |
| **C** | C distinguishes a `const` pointer (`int * const p`) from a pointer to `const` (`const int *p`). Flurry's `let` similarly constrains only rebinding the identifier, not target read/write permissions. |
| **C++** | C++ allows arbitrary types to overload `operator=`, intertwining destruction and assignment arbitrarily. Flurry's overwriting assignment follows a single uniform resource protocol: construct new value, drop old value if live, install new value. |
| **Zig** | Zig's `const`/`var` distinction governs binding mutability and pointer constness differently and should not be used to infer deep object immutability in Flurry. |

## Runtime Implementation Guidance

- **Temporary staging vs. direct construction**: A runtime backend may evaluate `rhs` into a temporary stack slot, run the old value's `Drop`, and then move the new value into `target`. It may also eliminate the temporary copy when safe, provided the observable evaluation order and post-failure state remain identical.
- **Liveness of the staged new value during old `Drop`**: While the old value's `Drop` is running, the newly constructed value is already a live resource with its own cleanup obligation. Implementations must neither forget to drop the new value if the old `Drop` exits non-normally, nor overwrite `target` before dropping the old value (which would leak or clobber the old resource handle).
- **Single target address computation**: Compute the target place address once and hold it across `rhs` evaluation and write-back (subject to static verification that `rhs` does not invalidate that address).

## Compiler Implementation Guidance

The compiler lowers overwriting assignment into three explicit semantic actions, retaining both normal and abnormal control-flow edges at every step:

1. **Prepare replacement (`rhs`)**: evaluate the right-hand side and bind its temporary cleanup obligation.
2. **Discharge old obligation**: verify the located target is still writable; emit conditional or static cleanup of the old value only if the target remains initialized after step 1.
3. **Install replacement**: verify post-drop installation preconditions, write the new value into the target place, and transfer the temporary obligation to the target.

State-tracking and verification invariants:

- **Stable declaration order vs. mutable initialization state**: Each local binding keeps an immutable declaration index (governing scope-exit drop order) and a flow-sensitive initialization state (updated by moves and assignments).
- **Path-sensitive merge**: At control-flow joins, preserve each branch's actual ownership obligations. Never collapse a conditional initialization on one branch into an unconditional "initialized" state across all paths.
- **Re-verification after `rhs`**: Even though the target place expression is evaluated only once, its memory-access preconditions must be re-verified after `rhs` runs because `rhs` may have mutated aliasing state or invoked effects.
- **Required acceptance matrix**: Compiler verification and test suites must cover all five corner cases: (a) `rhs` failing with an error, (b) `rhs` mutating the target before returning or failing, (c) `rhs` moving the old value out of the target, (d) the old value's `Drop` reading surrounding environment state, and (e) fixed declaration-order drop sequencing after an overwrite.
