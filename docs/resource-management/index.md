# Resource Management

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/resource-management/index.md)

## Overview

When a value is transferred from one location to another in Flurry, the cleanup responsibility carried by that value moves with it. When a program needs to keep using data without relinquishing ownership, it chooses explicitly among three distinct mechanisms: bitwise copying for `Copy` types, explicit cloning via `Clone`, or indirect observation and mutation through pointers to still-living objects.

Flurry's resource management system enforces two fundamental invariants across every safe program:

1. **Unique discharge of responsibility**: A cleanup obligation (such as releasing a heap allocation, closing a handle, or running `Drop`) is executed at most once per resource instance—never skipped on an early exit and never executed twice.
2. **Valid backing storage at every access**: Every read, write, move, or cleanup operation executes only when the storage it depends on is still alive, properly initialized, and structurally valid for that operation.

Crucially, these two invariants are tracked **independently**. Copying a pointer multiple times produces multiple views of the same target, but it never multiplies the responsibility to release that target. Conversely, holding a pointer or view never extends the lifetime of the object that owns the underlying storage.

## Syntax

The syntactic entry points for resource management are summarized below and defined in detail in the subsequent chapters. `expr` and `pattern` follow the [global grammar](../grammar/syntax).

```text
binding -> let pattern (: expr)? = expr (else block)?
    | var pattern (: expr)? = expr (else block)?
reference -> expr.ref
dereference -> expr.*
reachability_type -> &expr expr
resource_clause -> requires expr
    | ensures expr
    | outcomes expr
```

Each form plays a distinct role in the resource model:

- `let` and `var` bind values to names and establish deterministic cleanup positions within their enclosing scope (see [Bindings and Assignment](bindings.md)).
- `expr.ref` forms a pointer to a location without transferring ownership of the value stored there, while `expr.*` dereferences a pointer to access its target storage (see [Pointers and Access](pointers.md)).
- `&expr expr` attaches an explicit reachability dependency to a type, expressing which backing views a returned or stored value depends upon (see [Reachability and Validity](reachability.md)).
- `requires`, `ensures`, and `outcomes` declare preconditions, postconditions, and memory-effect upper bounds at function and interface boundaries (see [Memory Effects](memory-effects.md) and [Contracts, Inference, and Verification](contracts-and-verification.md)).

## Formal Definition

### Reading Order

The resource management specification is structured progressively from value-level ownership rules to whole-function effect contracts and optimization purity:

| Chapter | Core Question |
|---|---|
| [Once, Clone, Copy](once-clone-copy.md) | How is a value consumed, explicitly cloned, or trivially copied? |
| [Bindings and Assignment](bindings.md) | What do `let` and `var` restrict, and what state remains when an overwrite fails? |
| [Moves and Initialization](moves-and-initialization.md) | After moving one field out of an aggregate, which remaining parts stay usable? |
| [Drop Elaboration](drop-elaboration.md) | Who cleans up, when does cleanup run, and in what order? |
| [Temporaries and Discards](temporaries.md) | How long does an unnamed owner live, and what does `_` discard? |
| [Pointers and Access](pointers.md) | How do address-taking, field projection, and aliasing work? |
| [Reachability and Validity](reachability.md) | What does a view depend on, and what operations invalidate it? |
| [Memory Views](memory-views.md) | How are descriptors, allocations, fields, and element ranges distinguished? |
| [Memory Effects](memory-effects.md) | What does an operation read, write, terminate, move, connect, or observe externally? |
| [Contracts, Inference, and Verification](contracts-and-verification.md) | Which conditions are inferred by default, and which require explicit proofs or runtime checks? |
| [Runtime Purity](runtime-purity.md) | Which computations can be deduplicated, eliminated, reordered, or executed in parallel? |

### Values, Locations, and Responsibility

Flurry's ownership model rests on three distinct concepts drawn from affine type theory:

- A **location** (also called a place or slot) is a region of storage that holds a current value—such as a local variable slot, a struct field, a dereferenced pointer target, or a temporary slot.
- A **value** is the logical content residing in a location. A value may own external storage (such as a heap buffer owned by a `String` or `Vec`), or it may merely store an address referencing storage owned elsewhere (such as a `*T` pointer or a `str` slice view).
- **Cleanup responsibility** determines which actions must execute when a value is consumed or leaves its cleanup scope without having been transferred elsewhere.

Because the model is affine, each non-`Copy` value is delivered by value at most once. Tracking unique ownership statically allows the compiler to place every cleanup obligation at a single well-defined point, preventing both double-frees and dangling references without requiring garbage collection.

A central consequence of separating locations from owned allocations is the distinction between a **descriptor** and its **backing storage**:

| Operation | What Moves or Is Referenced | Effect on Backing Allocation |
|---|---|---|
| Moving a `String` value (`let s2 = s1`) | The descriptor moves to `s2`, transferring ownership of the heap buffer | The heap allocation stays alive at the same address; views of its character buffer remain valid |
| Taking the descriptor's address (`s1.ref`) | Yields a `*String` pointing to `s1`'s stack slot | Depends on `s1`'s slot remaining live and unmoved; does not own the heap buffer |
| Taking a buffer view (`s1.as_str()`) | Yields a `str` slice pointing into the heap buffer | Depends on the heap allocation's generation remaining alive, not on any intermediate local holding the view |

Conflating the descriptor's address with the backing allocation's address simultaneously misclassifies valid moves (falsely invalidating buffer views when the descriptor moves) and illegal escapes (failing to reject a pointer to a local descriptor slot that escapes its stack frame). Flurry models both explicitly through [Memory Views](memory-views.md) and the two-graph effect system in [Memory Effects](memory-effects.md).

When a non-`Copy` value is delivered by value to another binding, parameter, or return slot, the source location no longer holds an initialized value and cannot be read or moved again unless it is reinitialized. By contrast, an existing valid observation (such as calling a `*self` method or dereferencing a valid pointer) does not consume another copy of the value. Whether a given observation is legal depends on four independent properties at the program point of access:

1. **Liveness** of the backing storage (the owning resource node has not been killed or gone out of scope).
2. **Initialization** of the accessed location (the slot or field has not been moved out of or left uninitialized).
3. **Type and structural validity** (for example, an `enum` payload pointer remains valid only while the outer enum slot has not been overwritten).
4. **Operation contract** (permissions such as `.read_only` vs `.writable`, alignment guarantees, and any explicit `requires` predicates).

### Responsibility and Access Constrain Programs Separately

Ownership responsibility and access validity form two orthogonal planes of program safety:

1. **Owning a container does not confer ownership of pointed-to targets.** An object may bear cleanup responsibility for an internal buffer (for example, a `Vec<*Record>` that owns the heap array of pointers), while the `*Record` elements inside that buffer still depend on external `Record` owners. Dropping the container frees the pointer array; it does not free the external records, and the external records must still outlive every read through the pointers stored in the container.
2. **Holding a view never extends the lifetime of its source.** Creating a pointer (`owner.ref`) or a slice view (`owner.as_str()`) creates a dependency edge toward the backing storage, not a lifetime extension. The program must arrange for the source owner to remain alive across every actual use of the view.
3. **Hidden reads inside `Drop` count as actual uses.** Even if user code stops reading a view before the end of a block, if a value holding that view implements `Drop` and dereferences the view during cleanup, the source must remain alive until after that `Drop` completes.

The table below summarizes how these two planes interact:

| Scenario | Responsibility Transfer? | Access Dependency Created? | Required Guarantee |
|---|---|---|---|
| `let dst = src` (non-`Copy`) | Yes (`src` relinquishes cleanup; `dst` assumes it) | Preserves any external dependencies carried inside `src` | `src` is not used again; external targets of pointers inside `dst` stay alive |
| `let p = x.ref` | No (`x` retains cleanup) | Yes (`p` depends on `x`'s slot) | `x` remains alive and valid across all dereferences of `p` |
| `let q = p` (pointer copy) | No | Yes (`q` inherits `p`'s dependency set) | Target of `p` stays alive across all uses of both `p` and `q` |
| Dropping an owner `x` | Executes `x`'s cleanup | Invalidates views depending on `x`'s killed storage | No live view is accessed (explicitly or via `Drop`) after `x` is killed |

## Common Examples

### Observe First, Then Transfer

Multiple pointer-based observations can inspect a live owner before ownership is finally transferred by value to a consuming function:

```flurry
struct Ticket {
    code: u32,

    fn inspect(*self) -> u32 {
        self.code.*
    }
}

fn finish(ticket: Ticket) {
    println("finished {}", ticket.code);
}

test observe_then_transfer {
    let ticket = Ticket { code: 7 }
    println("{}", ticket.inspect());
    println("{}", ticket.inspect());
    finish(ticket);
}
```

Both calls to `ticket.inspect()` observe the same live `Ticket` via `*self` without consuming it. When `finish(ticket)` is called, `Ticket` is transferred by value (since `Ticket` does not implement `Copy`). After that call, the caller's `ticket` slot is in the moved-out state: reading `ticket.code`, calling `ticket.inspect()`, or passing `ticket` to `finish` a second time is statically rejected.

### Intermediate View Ends While Target Remains Alive

Because views depend on the underlying storage rather than on intermediate local variables that merely held copies of the view, returning a view from an inner block is valid as long as the true owner outlives the outer use:

```flurry
test intermediate_view_outlives_block {
    let owner = "hello".to_string();
    let view = do {
        let intermediate = owner.as_str();
        intermediate
    }
    println("{}", view);
}
```

Here, `intermediate` is a local binding holding a `str` slice view into `owner`'s heap-allocated character buffer. Returning `intermediate` out of the `do` block copies the slice descriptor into `view`; `view` depends on `owner`'s character buffer, not on `intermediate`'s local stack slot. Because `owner` is not dropped until after `println("{}", view)` finishes, the read through `view` is valid.

### Rejected: Use After Move

Attempting to observe or transfer a non-`Copy` value after it has already been moved out of its binding violates the affine uniqueness invariant:

```flurry
-- Rejected: `ticket` was already moved into `finish`.
fn double_finish() {
    let ticket = Ticket { code: 9 }
    finish(ticket);
    println("{}", ticket.inspect());
}
```

At the `println` statement, `ticket`'s slot is uninitialized (moved-out). Even a read-only observation via `inspect()` requires an initialized, live target, so the compiler rejects the second use statically.

### Rejected: View Outliving Its Owner (Including Cleanup Reads)

A view must not outlive the storage it depends on, whether the final access occurs explicitly in user code or implicitly inside a `Drop` implementation:

```flurry
struct Reader {
    ptr: *u32,
}

impl Drop for Reader {
    fn drop(*self) {
        println("final {}", self.ptr.*.*);
    }
}

fn valid_drop_order() {
    let target = 42u32;
    let reader = Reader { ptr: target.ref }
    -- Valid: `reader` drops first (reading `target`), then `target` ends.
}

-- Rejected: `source` ends at the end of the `do` block while `holder` outlives it.
fn invalid_drop_order() {
    var holder: ?Reader = null;
    do {
        let source = 42u32;
        holder = Reader { ptr: source.ref };
    }
    -- `source` has already ended here; dropping `holder` at function exit would read dangling storage.
}
```

Because `holder` outlives `source`, the implicit cleanup of `holder` at the end of `invalid_drop_order` would dereference a pointer to dead storage. Flurry's resource checker rejects the escape of `source.ref` into `holder` statically.

### Container Ownership vs. Element Pointer Targets

Owning a container transfers responsibility for the container's own storage buffer, while any pointers stored inside that container remain governed by the lifetimes of their external targets:

```flurry
struct Entry {
    tag: u32,
}

struct Pair {
    first: *Entry,
    second: *Entry,

    fn sum(*self) -> u32 {
        self.first.*.tag.* + self.second.*.tag.*
    }
}

test container_vs_target_ownership {
    let a = Entry { tag: 10 }
    let b = Entry { tag: 20 }
    let pair = Pair { first: a.ref, second: b.ref }
    let moved_pair = pair;
    println("sum {}", moved_pair.sum());
}
```

Moving `pair` into `moved_pair` transfers ownership of the `Pair` struct descriptor without affecting `a` or `b`. Both `a` and `b` stay alive across `moved_pair.sum()`, and neither `a` nor `b` is dropped when `moved_pair` goes out of scope. If either `a` or `b` were moved out or destroyed prior to `moved_pair.sum()`, the read through `moved_pair` would be statically rejected even though `moved_pair` itself is live and initialized.

## Comparison with Rust, Zig, C, and C++

Different systems languages divide ownership, cleanup, and pointer validity across different mechanisms. The table below summarizes the direct counterparts and structural differences:

| Language | Direct Counterpart and Key Difference |
|---|---|
| **C** | Raw pointers and explicit `free`/cleanup calls are the direct operational counterparts; Flurry brings by-value delivery, remaining cleanup obligations, and access preconditions under language-level static checking. |
| **C++** | RAII destructors correspond to automatic cleanup; in Flurry, affine by-value delivery additionally transitions the source location out of its usable initialized state rather than leaving a moved-from object behind for later destruction. |
| **Rust** | `Copy`/`Clone` and ownership transfer provide a familiar value-delivery model; for pointer access, Flurry relies on program-level contracts, memory views, and effect checking rather than partitioning all pointers into shared (`&T`) and exclusive (`&mut T`) reference categories. |
| **Zig** | `defer` and `errdefer` provide lexical scope-based cleanup; Flurry derives cleanup automatically from remaining resource responsibilities across all normal and early-exit control-flow edges. |

Detailed chapter-by-chapter comparisons appear in each sub-specification. For reference on Zig's lexical cleanup construct, see the [Zig Language Reference on `defer`](https://ziglang.org/documentation/master/#defer).

## Runtime Implementation Guidance

An ordinary move in Flurry does not prescribe a single machine-level representation. Depending on ABI, type size, and optimization level, the code generator may implement a move via:

- Register-to-register transfer;
- Bitwise memory copy (`memcpy` / scalar loads and stores);
- Direct in-place construction at the destination location (copy elision / return-value optimization).

Whichever lowering strategy is selected, it must preserve three semantic invariants:

1. **Source exhaustion**: The source location can no longer be delivered again unless reinitialized, and no duplicate cleanup runs for the transferred value.
2. **Responsibility handoff**: The destination assumes all remaining cleanup obligations that belonged to the moved value.
3. **Target address stability**: Pointer-to-target relationships established by the program semantics (such as pointers into a heap buffer owned by a moved container descriptor) are never silently rewritten in ways that violate their documented view semantics.

Flurry's runtime does **not** require attaching a runtime region table or dynamic borrow counter to every value. Statically proven facts about liveness, disjointness, initialization, and capabilities allow the compiler to elide corresponding runtime checks completely. Dynamic checks retain metadata only for conditions that genuinely depend on runtime state and cannot be discharged statically (such as checked `assumes` conditions or dynamic drop flags on partially moved conditional paths). However, representation or check elision must never delete observable cleanup side effects or suppress a mandated runtime check failure.

## Compiler Implementation Guidance

Resource checking operates over a single unified program state that spans all chapters of this specification. Across a function body, the compiler executes six coordinated stages:

1. **Location and initialization tracking**: Identify every storage location and track which parts (whole bindings, individual struct fields, enum payloads, or temporaries) are currently initialized.
2. **Delivery classification**: Classify every value delivery as either a `Copy` or a `move`, recording both the cleanup responsibilities transferred and the external reachability dependencies carried by the resulting value.
3. **Cleanup elaboration**: Insert semantic cleanup actions (`Drop` and remaining field drops) along every actual control-flow exit edge—including normal scope exits, `return`, error propagation (`!`), and non-resuming effect exits.
4. **Sequential state and precondition checking**: Walk the control-flow graph in execution order, verifying access preconditions (liveness, initialization, capabilities, alignment), applying state transitions for reads/writes/moves/kills, and checking preconditions required by elaborated cleanup actions.
5. **Boundary contract delivery**: At function and interface boundaries, verify or synthesize the memory-effect upper bound (`outcomes`), result reachability dependencies (`&view T`), and per-exit postconditions (`ensures`).
6. **Optimization and lowering constraints**: Feed the established memory-effect and purity guarantees downstream to constrain reordering, deduplication, dead-code elimination, and LLVM/native lowering.

### Verification Architecture Boundary

Flurry separates type-level reasoning from statement-level resource verification across two distinct verification tiers and IR levels:

| Tier / Subsystem | IR Level | Formal Foundation | Responsibility |
|---|---|---|---|
| **PTC (Propositional Type Constraints)** | Frontend / Elaboration | Type-level propositional solver | Type propositions, occurrence typing, and type-identity/refinement constraints |
| **`safe` tier checking** | Normalized IR (NIR) | **HO-DOSL**: unified `MemoryView` lattice algebra, discrete capability lattice `CapFact`, higher-order `CallSpec` projection, and the two graphs $G_R / G_D$ (core primitives in the `verification` builtin package) | Affine ownership, initialization, drop elaboration, pointer validity, reachability, capabilities, and `outcomes` verification |
| **`verified` tier checking** | Instantiated IR | **OSL + fractional permissions** | Full functional correctness proofs, deep aliasing/permission arithmetic, and verified contracts |

Types, memory layouts, and resolved trait implementations serve as **inputs** to program checking. Per-statement memory state, effect footprints, two-graph transitions, and verification proof obligations belong strictly to the program verification layer and are **never** delegated to PTC.
