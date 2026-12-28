# Drop Elaboration and Automatic Cleanup

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/resource-management/drop-elaboration.md)

## Overview

When a value leaves its cleanup scope, the program automatically discharges any resource obligations that value still owns. If ownership was transferred elsewhere before scope exit, the source place is no longer dropped; if only some fields of an aggregate were moved out, automatic cleanup drops strictly the remaining initialized fields.

Because a destructor (`Drop.drop`) can produce observable output, release external allocations, update shared state, or read other objects, Flurry defines a deterministic, strictly ordered cleanup semantics and verifies that every environment and memory region needed by a future destructor remains valid until that destructor completes.

This chapter specifies local scope drop ordering, aggregate and partial-construction cleanup rules, `newtype` drop-bypass restrictions (DR-0021), access-precondition checking on destructors, environment binding across moves and algebraic effect handlers, and runtime/compiler elaboration guidance.

## Syntax

```text
drop_implementation -> impl Drop for expr clauses? { definition* }
drop_method -> fn drop(*self) block
```

The return type of `Drop.drop` is fixed to `void`. A `Drop` implementation may not add error rows or effect requirements beyond what the `Drop` trait interface permits.

## Formal Definition

### 1. Local Scope Cleanup Order

When control exits a lexical scope, automatic cleanup discharges every live local obligation belonging to that scope in **strict reverse order of binding declaration**:

- **Declaration order is immutable**: Overwriting a `var` binding changes the value stored in the slot, never its position in the scope's cleanup sequence (see [Bindings and Assignment](bindings.md#5-fixed-cleanup-slot-ordering)).
- **Uninitialized and moved-out slots are skipped**: Places that are uninitialized or have been moved out along the active control-flow path execute no cleanup.
- **Unwinding across nested scopes**: Control transfers via `return`, error propagation (`!`), `break`, and `continue` walk every lexical scope actually being exited from **innermost to outermost**, running each scope's remaining cleanups in reverse declaration order.
- **Last explicit read does not define drop timing**: Dropping is anchored to lexical scope exit (or explicit move/overwrite), not to the last explicit read of a binding. Releasing storage earlier than scope exit is permissible solely as a semantics-preserving optimization when no observable behavior, memory dependency, or destructor interaction can distinguish the earlier release.

#### Control-Flow Exit Cleanup Matrix

| Exit Mechanism | Scopes Unwound | Cleanup Order | Result Validity Check |
|---|---|---|---|
| **Normal block fallthrough** | Current block scope | Reverse declaration order of live bindings | Block tail value checked **after** block locals drop |
| **`return expr`** | All scopes inside enclosing function | Innermost scope to outermost scope; reverse declaration order per scope | Returned `expr` checked **after** all function locals drop |
| **Error propagation (`!`)** | All scopes up to enclosing function / error boundary | Innermost to outermost, skipping unconstructed temporaries | Propagated error payload checked **after** exited scopes drop |
| **`break` / labeled `break`** | All scopes up to target loop/block boundary | Innermost to outermost | Any broken value checked **after** exited scopes drop |
| **`continue` / labeled `continue`** | All scopes inside current loop iteration body | Innermost to outermost before next iteration starts | Loop-carried outer bindings stay live across iterations |
| **Aborting algebraic effect** | All scopes up to enclosing handler boundary | Innermost to outermost while handler environment remains live | Handler result checked **after** aborted scopes clean up |

### 2. Aggregate Cleanup Order

Dropping a complete aggregate object executes in three fixed phases:

1. **User `Drop` first**: If the object's type implements `Drop`, invoke `Drop.drop(*self)` first.
2. **Remaining initialized sub-places next**: After `Drop.drop` finishes, automatically drop every sub-place that remains initialized.
3. **Deterministic reverse sub-place order**:
   - **Struct fields**: reverse order of field declaration.
   - **Tuple elements**: reverse index order (from last element down to index `0`).
   - **Fixed-size arrays**: reverse index order (from `len - 1` down to `0`).
   - **Enums**: drop only the currently active variant's payload (in reverse field order if the variant has multiple fields).

| Aggregate Form | User `Drop` Timing | Sub-Element Cleanup Order |
|---|---|---|
| `struct` | Runs first, before field drops | Reverse field declaration order |
| `Tuple<...>` | N/A (built-in structural type) | Reverse positional order (`n - 1` down to `0`) |
| `Array<T, N>` | N/A (built-in structural type) | Reverse index order (`N - 1` down to `0`) |
| `enum` | Runs first, before active variant payload drop | Active variant only (reverse field order within variant) |
| `?T` | N/A | Payload dropped if present; no-op if `null` |
| `!E T` | N/A | Active branch payload (`T` on success, `E` on error) |

#### Interaction Between User `Drop` and Field Cleanup

- Implementing `Drop` performs custom teardown logic and does **not** implicitly suppress automatic cleanup of the struct's fields.
- If `Drop.drop(*self)` legally moves a field out of `self` (for example, returning or handing off an owned handle), subsequent automatic field cleanup recognizes that field as moved-out and skips it—preventing double cleanup.

#### Partial Construction Failures

If constructing an aggregate fails partway through (for example, evaluating the second field initializer propagates an error):

- Cleanup drops **only** the sub-expressions and local bindings whose initialization already succeeded before the failure.
- Because the enclosing aggregate never finished constructing, the compiler **never** calls the enclosing aggregate's whole-object `Drop.drop`.
- Even when an optimization constructs fields directly into the destination memory slot, the implementation must preserve this exact step-by-step observable cleanup behavior on failure.

#### `newtype` Drop Protection (DR-0021)

For a `newtype` that implements `Drop` (per DR-0021), `safe` code is **forbidden** from unwrapping it back to its underlying representation via `value.as(Underlying)` because doing so would silently discard the `newtype`'s `Drop.drop` obligation. Such an unwrap is rejected at compile time. When code genuinely needs to relinquish destruction and extract the raw underlying representation, it must do so inside the defining module (where the underlying representation is visible) via an explicitly checked cleanup contract, `unsafe`, or explicit `forget`.

### 3. Access Preconditions Apply to Future Cleanups

Automatic cleanup is a real operation on program state, not an unchecked magic step. Before accepting a program, the compiler checks every memory read and write performed by every scheduled cleanup action:

- **Trivial pointer drop vs. dereferencing `Drop`**: Simply discarding a raw pointer `*T` whose target has already ended does **not** read the pointee and is therefore harmless. By contrast, if a user-defined `Drop.drop(*self)` dereferences a stored pointer or reads a stored `str` view, the target storage **must still be alive and valid** at the exact point where that `Drop.drop` executes.
- **No silent reordering to satisfy dependencies**: If the fixed reverse-declaration cleanup order violates a destructor's access preconditions (for example, the target allocation drops before an observer whose `Drop` reads it, or an intervening mutation invalidates the target before exit), the compiler **rejects the program**. The compiler must **never** silently swap two destructors with observable behavior merely to make a failing lifetime check pass.

### 4. Captured Cleanup Environments and Control Flow

#### Environment Binding at Obligation Creation

The trait implementation and runtime environment evidence required by a value's cleanup (such as a runtime-dependent allocator parameter or direct-passing context captured by the value's type) are **fixed when the obligation is created** and travel with the value across moves:

- Cleanup at the eventual destruction site does **not** re-resolve a different allocator or environment by lexical name lookup.
- Changing views or interface perspectives (for example, via `.as(...)` or passing across module boundaries) does not alter an already-established cleanup obligation.

#### Errors, Effects, and Effect Handlers

- **No new recoverable error returns**: Automatic `Drop` cannot introduce new recoverable error returns into an enclosing scope's error row.
- **Permitted effects and non-termination**: `Drop.drop` may perform effects allowed by the `Drop` interface and satisfiable by the cleanup site's active environment. Its `void` return type does **not** imply runtime purity (`pure fn`) or guarantee normal termination.
- **Handler lifetime strictly encloses inner resource drops**: Resources created inside an effect-handler scope must complete their cleanup **while the handler environment they rely on is still active**, before the handler itself tears down its own resources.
- **Suspended, cancelled, or discarded continuations**: Suspending a computation mid-cleanup, cancelling a task, or discarding a captured continuation requires a control protocol that preserves every required environment and guarantees all remaining cleanup obligations are eventually discharged. Entering `Drop.drop` is not equivalent to completing the entire cleanup obligation.

#### Three-State Runtime Cleanup Lifecycle

| Cleanup State | Meaning | Permitted Transitions & Guarantees |
|---|---|---|
| **`NotStarted`** | Obligation is live; `Drop.drop` has not begun | Moves transfer obligation away; scope exit transitions to `InProgress` |
| **`InProgress`** | `Drop.drop` (or sub-field drop sequence) is currently executing | Cannot be re-entered or marked dropped early; suspension must preserve remaining sub-obligations and environments |
| **`Completed`** | User `Drop` and all remaining field drops have finished | No further cleanup actions run on this slot |

## Common Examples

### 1. Local Binding and Struct Field Cleanup Order

```flurry
struct Trace {
    id: u32,
}

impl Drop for Trace {
    fn drop(*self) {
        println("drop {}", self.id.*);
    }
}

struct Bundle {
    first: Trace,
    second: Trace,
}

impl Drop for Bundle {
    fn drop(*self) {
        println("bundle");
    }
}

test local_and_field_drop_order {
    let outside = Trace { id: 0 };
    let bundle = Bundle {
        first: Trace { id: 1 },
        second: Trace { id: 2 },
    };
}
```

Output order:

1. `bundle` (`bundle` was declared after `outside`, and `Bundle.drop` runs before its fields),
2. `drop 2` (`bundle.second` drops before `bundle.first` in reverse field order),
3. `drop 1` (`bundle.first` drops next),
4. `drop 0` (`outside` drops last).

### 2. Future Reads Inside `Drop` Keep Dependencies Checked

```flurry
struct PrintOnDrop {
    text: str,
}

impl Drop for PrintOnDrop {
    fn drop(*self) {
        println("{}", self.text.*);
    }
}

fn valid_cleanup() {
    let text = "hello".to_string();
    let observer = PrintOnDrop { text: text.as_str() };
}

-- Rejected: `text.push_str` may reallocate `text`'s buffer,
-- invalidating the `str` that `observer.drop` will read at scope exit.
fn invalid_cleanup() {
    let text = "hello".to_string();
    let observer = PrintOnDrop { text: text.as_str() };
    text.push_str(" more");
}
```

In `valid_cleanup`, reverse declaration order drops `observer` first (printing `"hello"` while `text`'s buffer is still live) and drops `text` second. In `invalid_cleanup`, `text.push_str(" more")` has no contract preserving the old character buffer across reallocation; even though the function body never explicitly reads `observer` after constructing it, the compiler must verify `observer.drop`'s future read and reject `invalid_cleanup`.

### 3. Partial Moves Checked Against Actual `Drop` Reads

```flurry
struct LabeledText {
    text: String,
    label: u32,
}

impl Drop for LabeledText {
    fn drop(*self) {
        println("label {}", self.label.*);
    }
}

fn take_text(value: LabeledText) -> String {
    value.text
}
```

Here `LabeledText.drop` reads only `self.label.*`, which remains initialized after `value.text` is moved into the return value. Because `value.text`'s ownership transferred to the caller, automatic field cleanup skips `value.text` and runs `LabeledText.drop` safely. If `LabeledText.drop` were later edited to read `self.text`, the compiler would immediately re-check and reject `take_text`.

### 4. Partial Initialization Failure Drops Only Constructed Parts

Continuing with `Trace` and `Bundle`:

```flurry
enum BuildErr {
    Refused,
}

fn make_trace(id: u32, fail: bool) -> !BuildErr Trace {
    if fail {
        error BuildErr.Refused
    } else {
        Trace { id: id }
    }
}

fn make_bundle(fail: bool) -> !BuildErr Bundle {
    let first = make_trace(1, false)!;
    let second = make_trace(2, fail)!;
    Bundle { first: first, second: second }
}

fn attempt_bundle(fail: bool) -> !BuildErr void {
    let bundle = make_bundle(fail)!;
}

test partial_construction_failure {
    attempt_bundle(true)! {
        BuildErr.Refused => println("failed"),
    }
}
```

On the failing path, `make_trace(1, false)` succeeds and binds `first`, then `make_trace(2, true)!` propagates `BuildErr.Refused`. Leaving `make_bundle` drops `first` (printing `drop 1`), and the error elimination arm in `test` prints `failed`. Neither `bundle` nor `drop 2` ever prints because `second` and `Bundle` were never constructed.

### 5. Rejecting `Drop` Bypass on `newtype` (DR-0021)

```flurry
newtype GuardedFd = i32;

impl Drop for GuardedFd {
    fn drop(*self) {
        -- Releases the underlying descriptor without moving out of `*self` or unwrapping in safe code.
        println("closing guarded fd");
    }
}

-- Rejected (DR-0021): safe code cannot unwrap a `Drop` newtype via `.as(i32)`
-- and silently skip `GuardedFd.drop`.
fn leak_fd(fd: GuardedFd) -> i32 {
    fd.as(i32)
}
```

Because `GuardedFd` implements `Drop`, `.as(i32)` in `safe` code is rejected at compile time so the file-descriptor teardown obligation cannot be silently discarded.

### 6. Inner Cleanup Runs Before Outer Handler Teardown

```flurry
effect log(msg: str) -> void;

struct AuditScope {
    tag: str,
}

impl Drop for AuditScope {
    fn drop(*self) {
        -- If `AuditScope.drop` reads or interacts with an enclosing environment,
        -- that environment must still be active when `AuditScope` exits.
        println("end {}", self.tag.*);
    }
}

test handler_encloses_cleanup {
    do {
        let scope = AuditScope { tag: "request" };
        log("processing")#;
    }# {
        log(msg) => {
            println("log: {}", msg);
            resume ();
        },
    }
}
```

`scope` exits inside the `do` block while the enclosing `# { ... }` handler is still active, and only after `scope` finishes dropping does the handler scope itself conclude.

### 7. Tuple, Array, and Active Enum Variant Cleanup Order

```flurry
enum Entry {
    pair(Trace, Trace),
    single(Trace),
}

test aggregate_reverse_drop_order {
    let pair: Tuple<Trace, Trace> = (Trace { id: 10 }, Trace { id: 11 });
    let items: Array<Trace, 3> = [Trace { id: 20 }, Trace { id: 21 }, Trace { id: 22 }];
    let active = Entry.pair(Trace { id: 30 }, Trace { id: 31 });
}
```

Output order on exit:
1. `drop 31`, `drop 30` (`active` drops first; only the active `Entry.pair` variant runs, in reverse field order),
2. `drop 22`, `drop 21`, `drop 20` (`items` drops in reverse index order `2 -> 1 -> 0`),
3. `drop 11`, `drop 10` (`pair` drops in reverse tuple element order `1 -> 0`).

### 8. User `Drop` Observes Fields Before Automatic Field Teardown

```flurry
struct Handoff {
    payload: Trace,
    tag: u32,
}

fn inspect_before_release(item: *Trace) {
    println("handoff payload {}", item.id.*);
}

impl Drop for Handoff {
    fn drop(*self) {
        println("handoff {}", self.tag.*);
        -- Observes `self.payload` via pointer without moving a non-Copy field out of `*self`.
        -- Automatic field cleanup drops `self.payload` once after `Handoff.drop` finishes.
        inspect_before_release(self.payload);
    }
}

test drop_observes_then_cleans_field_once {
    let h = Handoff { payload: Trace { id: 99 }, tag: 1 };
}
```

Output order: `handoff 1`, `handoff payload 99`, `drop 99` (executed once during `Handoff`'s post-`Drop` field teardown after `Handoff.drop` completes).

### 9. Captured Cleanup Environment Travels Across Moves

```flurry
fn move_to_other_scope(
    item: std.collections.Vec<u8, .A = A, .allocator = allocator>
) -> usize
where
    A: Type,
    requires A :- std.mem.Allocator,
    quote allocator: lift *A
{
    -- Even if this function has a different local lexical scope,
    -- `item` drops using the exact `allocator` bound when `item` was created.
    item.len()
}
```

Cleanup never performs ad-hoc lexical name lookup at the drop point: the allocator identity and `Drop` implementation fixed at construction travel with the value through moves, returns, and view conversions.

### 10. Fixed Drop Order Refuses Silent Reordering

```flurry
-- Rejected: `observer` is declared BEFORE `text`, so at scope exit
-- `text` drops first and frees the character buffer before `observer.drop`
-- runs and reads `self.text.*`.
fn bad_declaration_order() {
    var observer: ?PrintOnDrop = null;
    let text = "hello".to_string();
    observer = PrintOnDrop { text: text.as_str() };
}
```

Even though swapping the drop order of `text` and `observer` would make `observer.drop` observe valid characters, both types have observable cleanup behavior. Flurry therefore rejects `bad_declaration_order` rather than silently reordering destructors; the fix is to declare `text` before `observer` so lexical reverse declaration order matches the dependency direction.

## Key Differences from Rust, Zig, C, and C++

| Language | Comparison with Flurry |
|---|---|
| **Rust** | Rust drops local variables in reverse declaration order, **but** drops struct fields in forward declaration order and array elements in ascending index order (`0` to `N - 1`). Flurry consistently drops both locals and aggregate sub-elements (struct fields, tuple elements, array elements) in **reverse order**, ensuring later fields that depend on earlier fields drop first. Reference: [Rust Destructors](https://doc.rust-lang.org/reference/destructors.html). |
| **C++** | C++ runs the class destructor body first and then destroys base classes and non-static data members in reverse declaration order, closely matching Flurry's aggregate cleanup order. Reference: [C++ Destructors](https://eel.is/c++draft/class.dtor). |
| **C** | C has no automatic scope-based destructors; all teardown is written along explicit cleanup paths (such as `goto cleanup` labels). |
| **Zig** | Zig schedules lexical and error-path cleanups explicitly via `defer` and `errdefer`. Flurry derives automatic cleanup sequences from tracked ownership obligations and partial-initialization states. Reference: [Zig defer](https://ziglang.org/documentation/master/#defer). |

## Runtime Implementation Guidance

- **Ordered cleanup sequences per exit edge**: Emit deterministic reverse-order cleanup sequences for every normal and abnormal exit path. When initialization is statically known, call drop routines directly; when initialization depends on runtime control flow, consult path-specific drop blocks or boolean drop flags. Update a drop flag **only after** delivery or ownership transfer has completed.
- **Three-state cleanup lifecycle**: Runtime cleanup tracking must distinguish at least three states: **not started**, **in progress**, and **completed**. If a computation suspends during cleanup, the runtime saves all remaining undischarged obligations along with their required environments. Without a continuation-safe cleanup protocol, codegen must never place a cleanup action in a region that can suspend or discard its remaining steps.
- **Cleanup suffix sharing**: Multiple exit edges may branch to a shared cleanup landing pad to reduce code size, **only when** every shared entry has the exact same set of live obligations, initialization states, captured environments, and observable drop order. For example:
  - **Eligible**: two early `return` paths inside the same inner block that leave the exact same live bindings `a`, `b`, `c` initialized under the same handler scope may jump to one shared landing pad dropping `c`, `b`, `a`.
  - **Ineligible**: a path where `b` was already moved out cannot share a static landing pad with a path where `b` is still live unless a runtime drop flag explicitly guards `b`'s destructor.

## Compiler Implementation Guidance

Drop elaboration runs as a first-class pass on normalized IR **before** low-level code generation, participating directly in `safe` verification rather than being patched in as a backend detail:

1. **Register scopes and obligations**: Assign every local binding, temporary, and aggregate sub-place a lexical cleanup scope and obligation record.
2. **Track flow-sensitive transitions**: Update obligation states on every move, overwriting assignment, re-initialization, and partial-construction step.
3. **Elaborate exit edges**: For each control-flow exit (fallthrough, `return`, `!`, `break`, `continue`, aborting effect), enumerate the exact scopes exited from innermost to outermost and emit reverse-order drop actions.
4. **Expand aggregate drops**: Emit the user `Drop.drop` contract first, then emit drops only for fields that remain initialized after `Drop.drop` completes (using the delivered operation contract whenever a callee's body is opaque).
5. **Verify cleanup preconditions**: Check memory reads/writes, liveness, aliasing, permitted effects, and active environments for every elaborated drop action.
6. **Verify post-cleanup outputs**: After all exit cleanups are elaborated, check that the return value and every externally retained value remain valid.

**Diagnostic quality**: When a future destructor's preconditions fail (as in `invalid_cleanup`), diagnostics must identify (a) the exact intervening operation that invalidated the target, (b) the specific field read or access inside `Drop.drop` that requires it, and (c) where the dependency originated—never merely pointing at the closing brace `}` of the enclosing block.

For example, rejecting `invalid_cleanup` above should report:
1. Where `observer.text` acquired its dependency on `text`'s character buffer (`let observer = PrintOnDrop { text: text.as_str() };`),
2. The intervening invalidating operation (`text.push_str(" more");`), and
3. The scheduled exit cleanup (`observer.drop`) that reads `self.text.*` after the invalidation.
