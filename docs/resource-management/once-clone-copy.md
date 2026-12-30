# Once, Clone, and Copy

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/resource-management/once-clone-copy.md)

## Overview

Consuming a value means either transferring it to a new owner or discharging the cleanup obligations it carries. Once a non-`Copy` value has been transferred out of a place, that source place can no longer deliver the same value again.

When a program needs to keep the source value usable, it has three distinct mechanisms depending on the ownership and sharing contract it wants:

- **Move (`Once` / `Linear`)**: transfer ownership and its transferable cleanup obligations from a source place to a destination place, leaving the source moved-out.
- **Explicit duplication (`Clone`)**: invoke a type's cloning contract to produce a new valid value while keeping the source valid according to the implementation's sharing or allocation semantics.
- **Implicit bitwise copy (`Copy`)**: allow the compiler to copy the value's representation whenever by-value delivery occurs, leaving the source intact without running arbitrary user code.
- **Observation and in-place access**: when a caller only needs to inspect or mutate existing storage without taking ownership, use [pointers](pointers.md) rather than duplicating or moving the owner.

This chapter defines the formal hierarchy connecting `Linear`, `Once`, `Clone`, and `Copy`, their default and opt-in rules, their interactions with built-in compound carriers (`?T`, `!E T`, tuples, aggregates, closures, and `newtype` wrappers), and the compiler and runtime invariants required to enforce them soundly.

## Syntax

```text
trait_bound_decl_clause -> id :- expr
impl_trait_def -> comptime? unsafe? final? impl (':' id)? not? expr for expr clauses? { (assoc_decl | definition | statement)* }
derive_def -> derive expr for expr clauses?
clone_call -> expr.clone()
```

Positive trait bounds can be combined with `+` (for example, `where T :- Clone + Eq`). Full rules for trait declarations, coherence, `impl` blocks, and `derive` resolution are specified in [Traits](../traits/index.md).

## Formal Definition

### 1. `Once` and By-Value Delivery

Runtime values follow the affine usage boundary defined by `Once` by default: a value may be consumed **at most once**, and the programmer is not required to consume every value explicitly. This design draws on affine type theory: bounding consumption to at most one transfer lets the compiler establish unique ownership of each resource statically, preventing double frees and dangling accesses without requiring a tracing garbage collector. Whenever a live `Once` value leaves its cleanup scope without having been moved elsewhere, [automatic drop elaboration](drop-elaboration.md) discharges any remaining obligations.

For any non-`Copy` value, all by-value delivery forms behave uniformly:

- Initializing another by-value binding (`let dst = src;`, `var dst = src;`),
- Passing an argument by value to a function, method, or closure,
- Returning a value from a function or block,
- Placing a value into an aggregate literal, enum payload, or reassignment target.

Each of these transfers the value together with its transferable cleanup obligations and real memory dependencies, transitioning the source place into the **moved-out** state (see [Moves and Initialization](moves-and-initialization.md)). Subsequent reads of the moved-out place, second moves from the same place, or second runs of the same cleanup obligation are all rejected statically.

The "at most once" restriction of `Once` constrains **consumption**, not **observation**. Before a value is consumed, it may be observed arbitrarily many times through valid pointers (`value.ref`) or view methods (`*self`), provided each observation satisfies the object's liveness, initialization, and memory-effect contracts. Observing through a pointer never creates a second owner, and mutating through a pointer remains governed by the object and method contracts.

#### Blanket `Once` Provision in `builtin`

The `builtin` package establishes the trait hierarchy and supplies a blanket `Once` implementation for every type that admits implicit cleanup:

```flurry
pub trait Linear {}
pub trait Once :- Linear {}
impl Once for T where T {}

fn forward(value: T) -> T where T :- Once { value }
```

Because `where T` defaults to permitting implicit cleanup, user-defined structs, enums, tuples, optional values (`?T`), and error-qualified values (`!E T`) do not need boilerplate `impl Once` declarations. Crucially, the blanket `Once` implementation:

- Does **not** grant `Clone` or `Copy`; non-`Copy` types still deliver strictly by move.
- Does **not** bypass or replace field or payload cleanup; it only establishes that automatic cleanup is permitted for that type.
- Preserves exact per-variant cleanup semantics on built-in carriers: a `null` optional value carries no payload cleanup, whereas a present `?T` value, a success `!E T` value, or an error `!E T` value transfers the cleanup obligations of whichever payload is actually live.

#### Built-in Carrier Operations and Phase Separation

Built-in value carriers expose inspecting and transforming operations without requiring `Copy` on their payloads. For error-qualified values `!E T`, the runtime trait `ErrorResultOps<T, E>` provides `inspect` and `inspect_err`. Both take ownership of the entire result, pass a pointer to the active payload (`*T` on success, `*E` on error) to the callback, and return the original branch with its full payload intact:

```flurry
struct Ticket { valid: bool }
struct FailureErr { retryable: bool }

fn check_ticket(ticket: *Ticket) { assumes ticket.valid.*; }
fn check_failure(failure: *FailureErr) { assumes failure.retryable.*; }

fn check(value: !FailureErr Ticket) -> !FailureErr Ticket {
    value.as(ErrorResultOps<Ticket, FailureErr>).inspect(check_ticket)
        .as(ErrorResultOps<Ticket, FailureErr>).inspect_err(check_failure)
}
```

Key semantic invariants of these carrier operations:

1. **No `Copy` requirement on payloads**: neither `Ticket` nor `FailureErr` implements `Copy`, yet ownership flows cleanly through both inspection stages.
2. **At-most-once callback execution**: each call invokes the callback at most once (on the matching branch) and skips it on the other branch; the active payload's cleanup obligation continues with the returned `!E T` value.
3. **Normal callback capture cleanup**: any values captured by the callback itself are cleaned up according to standard resource rules regardless of whether the callback executed.
4. **Pointer non-escape**: operations performed through the pointer passed to the callback must obey Flurry's memory contracts; the callback cannot smuggle the address of the local payload into a longer-lived location.

Optional values (`?T`) provide their runtime methods analogously through `OptionalOps<T>`. At compile time, `meta` provides `ComptimeOptionalOps<T>` and `ComptimeErrorResultOps<T, E>` as `comptime trait` counterparts. Their method names remain identical (`map`, `inspect`, `is_some`, `is_ok`, and so on) with **no `comptime_` prefix**: comptime evaluation selects the `Comptime*` trait automatically. Because comptime has no pointers, comptime callbacks receive values directly and receivers follow comptime value-reference semantics rather than runtime `*T` pointers.

| Carrier Type | Runtime Trait (`builtin`) | Comptime Trait (`meta`) | Callback Argument Form | Receiver Semantics |
|---|---|---|---|---|
| `?T` | `OptionalOps<T>` | `ComptimeOptionalOps<T>` | Runtime `*T` / moved `T`; Comptime value | Runtime value / `*self`; Comptime value-ref `self` |
| `!E T` | `ErrorResultOps<T, E>` | `ComptimeErrorResultOps<T, E>` | Runtime `*T` / `*E` / moved payloads; Comptime value | Runtime value / `*self`; Comptime value-ref `self` |

```flurry
fn inspect_optional(maybe: ?Ticket) -> ?Ticket {
    maybe.as(OptionalOps<Ticket>).inspect(check_ticket)
}
```

When `maybe` is `null`, `check_ticket` is skipped and `null` is returned with no payload drop. When `maybe` holds a `Ticket`, `check_ticket` receives a `*Ticket` pointer, runs its checks without moving `Ticket`, and `inspect_optional` returns the intact `?Ticket` along with its cleanup obligation.

### 2. `Clone`

`Clone` explicitly constructs a second valid value of `Self` while preserving the source as a valid value. Unlike `Copy`, `Clone` is an ordinary trait method (`expr.clone()`) whose allocation behavior, sharing model, effects, and memory dependencies are determined entirely by the type's implementation contract.

Specifically, a valid `Clone` implementation may:

- Copy raw pointers or view descriptors so both values observe the same underlying storage;
- Allocate a fresh, independent heap buffer and copy element data into it;
- Increment a reference count or register another handle under a shared management protocol.

Consequently, calling `.clone()` **never** by itself proves that all data reachable from the source and the clone are disjoint. Downstream analyses and verification contracts must inspect the actual `Clone` implementation's `outcomes` and reachability specification rather than assuming deep independence.

#### Internal Dependencies and Self-Referential Aggregates

For aggregates whose fields carry internal dependencies—such as a struct pairing an owning buffer with a pointer or slice view into that buffer—cloning the owner requires explicitly validating where the cloned view points. Naive field-by-field cloning copies the old pointer verbatim and does **not** automatically retarget it to a newly allocated buffer. An implementation must either:

1. Rebuild the view so it targets the newly cloned owner's allocation, or
2. Explicitly establish and publish a real shared-ownership dependency between the source and the clone.

If neither invariant holds, a derived or hand-written `Clone` implementation is unsound and rejected when its post-clone reachability and drop contracts are checked.

### 3. `Copy`

`Copy` grants permission for **implicit representation copying**. Whenever initialization, assignment, by-value argument passing, or returning requires delivering a value whose type satisfies `Copy`, the compiler copies the value's representation directly and keeps the source place live and usable. The compiler **never** implicitly invokes arbitrary user-defined `clone()` code during a `Copy` transfer.

The trait hierarchy is:

```text
Copy :- Clone :- Once :- Linear
```

While `Copy` refines `Clone` in the capability hierarchy, implicit representation copying retains its own independent semantic contract: copying a `Copy` value duplicates the representation bits verbatim without executing user effects, allocations, or reference-count updates.

#### Opt-in Rules and Soundness Constraints for `Copy`

| Type Category | `Copy` Status | Governing Rule |
|---|---|---|
| Built-in numeric types, `bool`, `void`, ordinary pointers `*T` | `Copy` by built-in definition | Provided directly by `builtin` according to each type's specification |
| User-defined nominal types (`struct`, `enum`, `newtype`) | **Not** `Copy` by default | Must explicitly `impl Copy` or `derive Copy` |
| Aggregates whose fields are all `Copy` | **Not** automatically `Copy` | Field-level `Copy` is a prerequisite check for `derive Copy`, never an automatic grant |
| Types owning unique cleanup or `Drop` responsibilities | Cannot soundly be `Copy` | Representation copying must never duplicate an exclusive finalization obligation |
| `Linear` types (types that opted out of `Once`) | Mutually exclusive with `Copy` | Explicit `impl Linear` excludes `Once`, `Clone`, `Copy`, and `Drop` |

Holding a copyable field such as `*u8` is never sufficient to prove that a wrapper owning the underlying allocation is `Copy`: duplicating the wrapper's representation would create two owners claiming exclusive deallocation authority over the same block. Conversely, copying a non-owning view (such as `*T` or a slice view) preserves the real dependency on the target storage, grants **no** deallocation right over the target, and makes **no** guarantee that the target's contents remain immutable.

### 4. Capability Propagation Across Composite Types

The table below summarizes how `Linear`, `Once`, `Clone`, and `Copy` behave across Flurry's type constructors:

| Composite Construct | `Linear` Inheritance | Blanket `Once` | `Clone` / `Copy` Availability |
|---|---|---|---|
| `struct` / `enum` | `Linear` if declared `impl Linear` or if any owned field/variant payload is `Linear` | Holds unless `Linear` | Must explicitly `impl` or `derive` (forbidden if `Linear`) |
| `Tuple<T1, ..., Tn>` | `Linear` if any element `Ti` is `Linear` | Holds if all `Ti :- Once` | Structural: holds when all `Ti` satisfy `Clone` / `Copy` |
| `Array<T, N>` | `Linear` if `T` is `Linear` (and `N > 0` or structurally owning `T`) | Holds if `T :- Once` | Structural: holds when `T` satisfies `Clone` / `Copy` |
| `?T` | `Linear` if `T` is `Linear` | Holds if `T :- Once` | Structural: holds when `T` satisfies `Clone` / `Copy` |
| `!E T` | `Linear` if `T` or any member of `E` is `Linear` | Holds if `T` and all `E` satisfy `Once` | Structural: holds when `T` and all `E` satisfy `Clone` / `Copy` |
| Closure `%{...} fn(...) -> ...` | `Linear` if any by-value capture is `Linear` | Holds if all captures satisfy `Once` | Holds when all captures satisfy `Clone` / `Copy` |
| Ordinary pointer `*T` | Never `Linear` (non-owning handle) | Always `Once` | Always `Clone` and `Copy` (propagates target dependency only) |
| `newtype Name = Underlying` | `Linear` if declared `impl Linear` or `Underlying` is `Linear` | Holds unless `Linear` | Never inherited automatically; must be explicitly declared or derived |

### 5. Comparison of Delivery Actions

| Action | Source Place After Operation | Destination Value & Obligations | Observable / External Effects |
|---|---|---|---|
| **Non-`Copy` delivery (move)** | Transitions to moved-out (cannot be read, moved again, or dropped) | Receives original value, real dependencies, and transferable cleanup obligations | Recorded per actual operation; does not automatically release target resources |
| **`Copy` delivery** | Remains initialized and usable | Valid bitwise representation copy preserving real target dependencies | Never implicitly runs user-defined `clone()` logic |
| **`Clone` call (`x.clone()`)** | Remains valid per the `Clone` implementation's contract | Newly constructed value with whatever independent or shared obligations the impl establishes | Accounts for all reads, allocations, effects, and management state changes of the selected impl |

### 6. `Linear` and Its Inclusion Relation with `Once`

Every value in Flurry can be delivered **exact-once**, so every type satisfies `Linear`. In generic code, writing an explicit bound `where T :- Linear` **revokes** the default `Once` assumption for `T`:

```flurry
struct Token { id: u32 }
impl Linear for Token {}

fn transfer(value: T) -> T where T :- Linear { value }
```

In `transfer`, the function body must consume its by-value parameter `value` **exactly once on every returnable path**. Because every `Once` type also implements `Linear` (`Once :- Linear`), `transfer` accepts both ordinary affine/copyable values like `i32` and strictly linear transaction tokens like `Token`.

#### Opting Out of `Once`

Writing an explicit `impl Linear for Token {}` declares that `Token` represents an obligation that **must be explicitly discharged** and cannot be silently dropped at scope exit. This declaration has four normative consequences:

1. **Excludes automatic cleanup and duplication**: it excludes the blanket `Once` implementation and likewise excludes `Clone`, `Copy`, and `Drop` for `Token`.
2. **Structural propagation through owning containers**: any `struct`, `enum`, tuple, optional `?T`, error-qualified `!E T`, or by-value-capturing closure that owns a `Linear` field, element, payload, or capture inherits the linear obligation and cannot be implicitly dropped.
3. **Non-owning pointers do not inherit linearity**: an ordinary pointer `*Token` does not own the pointed-to `Token` and therefore remains `Copy`; however, dereferencing or reading through it still cannot move a linear value out without fulfilling the ownership and initialization rules.
4. **Generic subtyping boundary**: an unconstrained type parameter `where T` defaults to allowing implicit cleanup—equivalent to assuming `T :- Once` for resource usage. Consequently, a value whose type is only known to satisfy `T :- Linear` **cannot** be passed by value to a default affine generic (`where U`) or erased into `Any`. Implicit cleanup is permitted only when `Once` (or a subtrait such as `Clone` or `Copy`) is known.

#### Legal Ways to Consume a `Linear` Value

A live `Linear` value may be discharged only through one of the following legal consumption operations:

1. **By-value argument transfer** to a function, method, or closure expecting a `Linear` (or concrete linear) parameter.
2. **Returning** the value from the enclosing function or block to a consumer that continues tracking the obligation.
3. **Moving into another linear carrier** (a struct field, enum payload, tuple element, optional/error wrapper, or closure capture), transferring the obligation to the enclosing value.
4. **Complete field destructuring of a linear struct** (e.g., `let Token { id } = tok;`), decomposing the struct into its fields so that—if all fields are `Once`—the linear obligation of the enclosing struct is discharged.

#### Visibility and Encapsulation Boundaries (DR-0020 and DR-0021)

Linear tokens often serve as unforgeable capability or protocol proofs across module boundaries. Two design resolutions close encapsulation bypasses:

- **Complete visible destructuring (DR-0020)**: By-value destructuring of an owning struct requires **all physical fields** of that struct to be visible in the current module. For a `Linear` struct, wildcard field omission (`...`) and silent omission of any field are **strictly forbidden**—every field must be explicitly listed so no linear obligation can be silently dropped or forged. The only exceptions are pure observation patterns that keep the outer linear obligation wholly intact: binding the whole value via `as whole`, or matching through a pointer `*S`.
- **Module-restricted `newtype` wrapping/unwrapping (DR-0021)**: For a `newtype` that implements `Linear`, wrapping via `.as(Newtype)` and unwrapping via `.as(Underlying)` are permitted **only inside the defining module and its submodules**. External modules cannot manufacture or destroy a cross-module linear `newtype` token through `.as(...)`; they must go through the defining module's public constructor and consumer functions.

#### Compile-Time Rejection of Linear Violations (`E7409`)

All of the following linear-obligation violations are rejected statically at compile time with diagnostic **`E7409`**:

| Violation Category | Example Pattern | Reason Rejected (`E7409`) |
|---|---|---|
| **Scope exit without consumption** | Leaving a block while `tok` is still live | Implicit drop is forbidden for `Linear` types |
| **Asymmetric branch consumption** | Consuming `tok` in the `if` branch but not the `else` branch | Control-flow merge leaves obligation inconsistently discharged |
| **Wildcard or rest discard** | `let _ = tok;` or struct destructuring with `...` | Silently discards a live linear obligation |
| **Ignored expression result** | `make_token();` as a statement | Discards a newly created linear return value |
| **Overwriting a live linear variable** | `var t = make_token(); t = make_token();` | Reassignment would implicitly drop the previously live linear value |

#### Interaction with Algebraic Effects

While holding an unconsumed `Linear` value, code **may** read pre-delivered `direct_passing` effect slots because those reads cannot suspend or abort control flow. By contrast, any effect request or call that may **abort** or **suspend** (capturing or discarding continuations) requires all live `Linear` values to be discharged or transferred beforehand, ensuring that an aborted or multi-shot continuation cannot drop or duplicate a linear obligation. See [Effect ABI](../algebraic-effect-and-delimited-continuation/effect-abi.md) for the complete protocol.

## Common Examples

### 1. A Moved Value Cannot Be Read or Delivered Again

```flurry
struct Ticket {
    number: u32,
}

fn finish(ticket: Ticket) {
    println("{}", ticket.number);
}

test move_prevents_reuse {
    let ticket = Ticket { number: 7 };
    finish(ticket);
    -- Rejected: `ticket` was already moved into `finish`;
    -- a second `finish(ticket)` or reading `ticket.number` is illegal.
}
```

Even though `Ticket` contains only a single `u32` field, `Ticket` did not opt into `Copy`. By-value delivery therefore moves `ticket`, transitioning the binding to the moved-out state.

### 2. Explicitly Opting Into `Copy`

```flurry
struct Point {
    x: i32,
    y: i32,
}

derive Clone for Point;
derive Copy for Point;

test copy_keeps_source_live {
    let first = Point { x: 3, y: 4 };
    let second = first;
    println("{} {}", first.x, second.x);
}
```

Both `first` and `second` hold independent inline `i32` fields. The `derive Copy` check verifies both that every field is `Copy` and that bitwise duplication is compatible with the aggregate's overall resource contract.

### 3. `Clone` May Preserve a Shared Target

```flurry
struct NumberView {
    pointer: *i32,

    fn read(*self) -> i32 {
        self.*.pointer.*
    }
}

impl Clone for NumberView {
    fn clone(*self) -> Self {
        Self { pointer: self.pointer.* }
    }
}

test clone_with_shared_target {
    var number = 3i32;
    let first = NumberView { pointer: number.ref };
    let second = first.clone();
    number = 4i32;
    println("{} {}", first.read(), second.read());
}
```

This prints `4 4`. Both `first` and `second` depend directly on `number`'s storage, not on each other's local stack slots. Updating `number` is visible through both views, illustrating that `Clone` does not imply deep isolation.

### 4. Generic Duplication Requires Explicit `Copy` Evidence

```flurry
fn duplicate(value: T) -> Tuple<T, T>
where T :- Copy
{
    (value, value)
}
```

Without the `T :- Copy` bound, delivering `value` twice by value is rejected at the definition site. In Flurry's open-world trait system, the compiler never speculates that a type lacks `Copy` merely because no `Copy` implementation is currently in scope, nor can it synthesize `Copy` without an explicit bound.

### 5. Linear Transaction Token Consumption and Rejection (`E7409`)

```flurry
struct TxToken {
    tx_id: u64,
}

impl Linear for TxToken {}

fn commit(tok: TxToken) {
    -- Complete field destructuring inside the defining module discharges
    -- the linear obligation because `u64` satisfies `Once`.
    let TxToken { tx_id } = tok;
    println("committed tx {}", tx_id);
}

fn pass_through(tok: T) -> T
where T :- Linear
{
    tok
}

test linear_round_trip {
    let tok = TxToken { tx_id: 42u64 };
    let forwarded = pass_through(tok);
    commit(forwarded);
}

-- Rejected (E7409): `tok` is consumed on only one branch of the `if`.
fn bad_branch(cond: bool, tok: TxToken) {
    if cond {
        commit(tok);
    }
}
```

In `linear_round_trip`, `tok` moves cleanly through the `Linear`-polymorphic `pass_through` and is discharged by `commit`. In `bad_branch`, the `else` path exits the function without consuming `tok`, triggering `E7409`.

### 6. Cross-Module Linear `newtype` Encapsulation (DR-0021)

```flurry
-- Inside module `ledger`:
pub newtype Receipt = u64;
impl Linear for Receipt {}

pub fn issue(id: u64) -> Receipt {
    id.as(Receipt)
}

pub fn settle(receipt: Receipt) -> u64 {
    -- Permitted inside defining module: unwraps and discharges `Receipt`.
    receipt.as(u64)
}

-- Outside module `ledger`:
-- Rejected (DR-0021): external callers cannot forge `1u64.as(Receipt)`
-- or bypass `settle` with `receipt.as(u64)`.
```

### 7. Complete Destructuring vs. Pointer Observation on `Linear` Structs (DR-0020)

```flurry
struct AuditToken {
    sequence: u64,
    checksum: u32,
}

impl Linear for AuditToken {}

fn peek_sequence(tok: *AuditToken) -> u64 {
    -- Valid: matching through `*AuditToken` is pure observation;
    -- the caller retains the complete linear obligation.
    tok match {
        { sequence, ... } => sequence.*,
    }
}

fn finish_audit(tok: AuditToken) -> u64 {
    -- Valid inside defining module: every physical field is explicitly listed.
    let AuditToken { sequence, checksum } = tok;
    sequence + checksum.as(u64)
}

-- Rejected (DR-0020 / E7409): `...` cannot silently omit fields when
-- destructuring an owned `Linear` struct by value.
fn bad_partial_destructure(tok: AuditToken) -> u64 {
    let AuditToken { sequence, ... } = tok;
    sequence
}
```

### 8. Rejecting `Copy` on an Owning Wrapper and Checking Internal Dependencies on `Clone`

```flurry
struct OwnedBytes {
    ptr: *u8,
    len: usize,
}

impl Drop for OwnedBytes {
    fn drop(*self) {
        -- Releases the allocation owned by `self.ptr`.
    }
}

-- Rejected: although `*u8` and `usize` are individually `Copy`,
-- `OwnedBytes` owns an exclusive deallocation obligation via `Drop`;
-- duplicating its representation would cause a double free.
-- derive Copy for OwnedBytes;
```

Likewise, if an aggregate combines an owned buffer with a view into that buffer:

```flurry
struct IndexedBuffer {
    storage: String,
    prefix: str,
}

impl Clone for IndexedBuffer {
    fn clone(*self) -> Self {
        let cloned_storage = self.storage.clone();
        -- Rebuilds `prefix` against `cloned_storage` rather than copying
        -- a stale pointer into `self.storage`.
        let cloned_prefix = cloned_storage.as_str();
        Self { storage: cloned_storage, prefix: cloned_prefix }
    }
}
```

### 9. Holding a `Linear` Value Across `direct_passing` vs. Suspending Effects

```flurry
^attrs.effects.direct_passing
effect current_epoch() -> u64;

effect yield_control() -> void;

fn stamp_and_commit(tok: TxToken) -> #current_epoch u64 {
    -- Valid: reading a pre-delivered `direct_passing` slot cannot suspend
    -- or abort control flow while `tok` is still live.
    let epoch = current_epoch()#;
    commit(tok);
    epoch
}

-- Rejected: `yield_control()#` may abort or suspend the continuation while
-- `tok` is still live and unconsumed.
fn bad_suspend_while_holding_linear(tok: TxToken) -> #yield_control void {
    yield_control()#;
    commit(tok);
}
```

## Key Differences from Rust, Zig, C, and C++

| Language | Comparison with Flurry |
|---|---|
| **Rust** | Rust's `Copy` is likewise an implicit bitwise copy and `Clone` allows custom behavior including shared references (such as `Rc.clone`). Similar naming should not be misread as requiring deep copying. Unlike Rust, Flurry separates `Linear` from `Once` explicitly in the trait hierarchy so must-consume tokens are checked statically rather than approximated via runtime panics in `Drop`. References: [Rust Copy](https://doc.rust-lang.org/std/marker/trait.Copy.html), [Rust Clone](https://doc.rust-lang.org/std/clone/trait.Clone.html). |
| **C** | Struct assignment in C performs a shallow bitwise copy of fields and does not transfer deallocation obligations for owned pointers or prevent reuse of a logically moved source. |
| **C++** | C++ models copying and moving through user-definable copy/move constructors and assignment operators, leaving moved-from objects in a valid-but-unspecified state that still runs destructors. In Flurry, ordinary non-`Copy` delivery is a static state transition that marks the source moved-out and skips cleanup on that source. |
| **Zig** | Zig's ordinary value assignment copies representations without an affine delivery checker, relying on library conventions and `defer`/`errdefer` protocols to coordinate resource ownership. |

## Runtime Implementation Guidance

- **Physical lowering of `Copy` and move**: Both `Copy` and move may lower to register copies, `memcpy`-style layout copies, or direct destination construction (copy elision). The semantic distinction is purely in ownership accounting: for a move, cleanup obligations live exclusively at the destination.
- **No zeroing required for moved-out slots**: The runtime does not need to scrub or zero the source memory bytes to represent the moved-out state. Static tracking (or drop flags on conditionally moved paths) prevents the source from being read or dropped again.
- **`Clone` is a full semantic call**: `Clone.clone` executes according to the selected implementation's full calling convention and contract. Allocation failures, reference-count updates, captured environments, and intermediate cleanups must all run faithfully; optimizers may not coalesce, reorder, or eliminate `clone()` calls as if they were side-effect-free bitwise copies unless purity and equivalence are independently proven (see [Runtime Purity](runtime-purity.md)).

## Compiler Implementation Guidance

For every by-value delivery site, the compiler executes a five-step pipeline:

1. **Verify source liveness and initialization**: confirm that the source place holds a valid, initialized value on the current control-flow path.
2. **Select copy vs. move via trait evidence**: consult the proven `Copy` evidence for the source's type; if `Copy` holds, emit a representation copy, otherwise apply affine (`Once`) or exact-once (`Linear`) delivery.
3. **Update source place state**: keep the source live on `Copy`; transition the source place (or projected sub-place) to **moved-out** on a move.
4. **Install destination state**: record the value's real memory dependencies, source-region identities, and transferable cleanup obligations at the destination place.
5. **Update drop elaboration**: ensure subsequent scope-exit and error-path cleanups discharge only the obligations still owned by live places (and emit `E7409` if any `Linear` obligation remains undischarged at scope exit, overwrite, discard, or branch merge).

For `derive Clone` and `derive Copy`:

- Collect field-level capabilities (`Clone` or `Copy`) and resource obligations across all fields or variants, then verify the aggregate's **whole-type invariants**.
- When fields have cross-dependencies (for example, a view field targeting an owning field), per-field derivation succeeding does **not** imply the whole aggregate's derivation is sound.
- When verification rejects a `derive` or delivery, diagnostics must pinpoint the exact root cause—duplicated exclusive cleanup obligation, unrebuilt internal target pointer, missing `Copy` bound, or undischarged `Linear` obligation (`E7409`)—rather than reporting a generic "cannot copy" message.
