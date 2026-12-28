# Receiver Adaptation and Implicit Conversions

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/type/receiver-adaptation.md)

## Overview

When calling a method on an expression, the receiver's current surface form does not always match the exact parameter form declared by the method—for example, a caller might hold a value `Counter` or a double pointer `**Counter` when invoking a method expecting `*self`, or might access a field through a pointer `*Counter` where the surrounding context expects a copied `u32`.

Flurry handles these mismatches through a deterministic, strictly ordered **receiver adaptation** pipeline along explicit type views, dereference paths, and targeted address-taking or `Copy` reads. These adaptations eliminate mechanical `.ref` and `.*` boilerplate while preserving complete soundness:

- Adaptation **never** waives object liveness, aliasing, effect rows, or `Once` / `Copy` resource rules.
- Every adaptation step maps to an explicit, inspectable sequence of operations.
- Callers can always override or specify exact views and interfaces explicitly via `.as(...)`.

## Syntax

```text
take_reference               -> expr.ref
dereference                  -> expr.*
as_expr                      -> expr.as(expr)
projection                   -> expr.id
application                  -> expr(argument*)
normal_form_head_application -> expr<argument*>
```

Notice that `.as(...)` serves two distinct roles that share surface syntax while selecting different semantic entities:

1. **Type view annotations** (e.g., `u32.as(DecimalCode).as(ProtocolCode)`): attach ordered cast candidates to a value binding's type while keeping the underlying binding type intact.
2. **Explicit interface views** (e.g., `status.as(WireCode)`): restrict trait member lookup to a single specified trait instance.

## Formal Definition

### 1. Type Views (`A.as(B).as(C).as(D)`)

When a binding has a chained view type such as `A.as(B).as(C).as(D)`:

- **Underlying type remains `A`:** The stored value itself still has type `A`.
- **Direct cast candidates, not a transitive chain:** `D`, `C`, and `B` are independent **cast candidates relative to `A`**. Each candidate `X` must have a valid **bidirectional cast relation directly with `A`**—Flurry does **not** treat this as an adjacent conversion chain `A -> B -> C -> D`.
- **Outer-to-inner search order:** Views are consulted in the order **`D`, `C`, `B`, `A`**. When `D` wins, the compiler applies the direct adaptation between `A` and `D` without stepping through `B` or `C`.
- **Newtype isolation:** A `newtype`'s representation identity with its underlying type does **not** automatically inherit the underlying type's methods or fields; accessing members through a view still requires the corresponding cast relationship.
- **Explicit interface views:** Writing `expr.as(Trait)` or `expr.as(Trait<args>)` narrows trait lookup immediately to that exact trait instance; competing traits with the same member name are excluded before method search begins.

### 2. Method Receiver Search Within a View

Within a single active type view, method lookup searches receiver forms in a fixed sequence:

1. Start from the current receiver form as-is.
2. Step outward through **built-in pointer dereferences** (`.*`) and **uniquely determined `Deref` trait paths**.
3. At each receiver form along the path, resolve candidate members according to [Member Projection](member-projection.md) and [Implementation Resolution](../traits/implementation-resolution.md).

Once a method is selected:

- **Terminal address-taking / `Reference` adaptation:** If the selected method expects a pointer receiver (`*self`), the compiler inserts a single terminal built-in address-take (`.ref`) or `Reference` adaptation as required. `Reference` adaptation is strictly **demand-driven** by the selected method's known receiver requirement—it never runs speculatively to spawn infinite new search subjects. If multiple custom conversions tie at the same priority, the compiler rejects the call and requires explicit disambiguation.
- **No spurious copying of existing pointers:** When the caller already holds a pointer that directly satisfies `*self`, the compiler uses that pointer directly rather than copying the pointee into a temporary and taking the temporary's address.
- **Resource authority preserved:** If a selected method consumes `self` by value, the caller must still possess legal move or `Copy` permission on the target object; automatic receiver search never manufactures ownership or bypasses `Once` move rules.

### 3. The Three-Tier Precedence Hierarchy

All method lookup decisions follow a strict three-tier hierarchy:

| Tier | Ordering Dimension | Normative Rule |
|---|---|---|
| **Tier 1** | **Explicit view order** | Search views from outermost to innermost (`D`, then `C`, then `B`, then `A`). |
| **Tier 2** | **Dereference depth within a view** | Within the active view, inspect receiver forms from shallowest (0 derefs) to deepest. |
| **Tier 3** | **Implementation structural specificity** | For the same receiver form and the same trait query, select the most specific implementation per trait resolution rules. |

Critical anti-fallback invariants:

- **No cross-trait depth tie-breaking:** Two competing traits defining the same method name can **never** be disambiguated merely because one requires one fewer `.ref` or `.*`.
- **No premature commit past pending higher-priority sources:** While a higher-priority source remains unresolved (`Unknown`), the checker must **not** commit to a lower-priority source.
- **No silent fallback on downstream errors:** Once a unique member origin is selected, any subsequent argument type mismatch, missing runtime environment, or resource error is reported directly against that call—lookup never backtracks to another origin to hide the error.
- **Definition-site lock:** The definition site fixes the symbolic contract for both the member origin and its adaptation path. Instantiation fulfills that contract without re-opening competition if a concrete type happens to expose another same-named method.

### 4. Field Pointers and Target-Guided `Copy` Reads

Projecting a struct field through a pointer (`pointer.field`) produces a **field pointer** (`*FieldType`), not an immediate copy of the field. Pattern matching through struct pointers likewise treats field projections according to pointer rules.

When an expression sits in a position with an **explicit known target type**—specifically variable initialization (`let x: T = ...`), function call arguments, or function return expressions—Flurry permits a **target-guided built-in pointer read**:

| Context | Expression (`pointer: *Counter`, `value: u32`) | Resulting Type | Behavior |
|---|---|---|---|
| **No target context** (`let f = pointer.value;`) | `pointer.value` | `*u32` | Preserves raw field pointer; no read inserted |
| **Unknown meta-variable target** (unconstrained inference) | `pointer.value` | `*u32` | Never prematurely fixes an unknown type variable to a deeper pointee for convenience |
| **Explicit target `u32`** (`let n: u32 = pointer.value;`) | `pointer.value` | `u32` | Inserts a finite sequence of valid built-in pointer reads (`.*`), requiring the final read type to satisfy `Copy` |

Strict boundaries on target-guided reads:

- Every inserted built-in read step must be memory- and resource-valid.
- The final value read out **must implement `Copy`**. Target-guided reads can **never** silently move a non-`Copy` (`Once`-only) object out from behind a pointer.
- Target-guided reads **never** search arbitrary user-defined casts to satisfy the target type.

### 5. `AsCell` Target-Guided Adaptation for `builtin.MemoryView`

Inside specification contexts—such as `read` / `write` / `kill` entries in `outcomes` clauses, `&e T` reachability qualifiers, and calls to `spec fn` parameters of type `builtin.MemoryView`—when the explicit expected target type is **`builtin.MemoryView`**, Flurry applies an independent target-guided adaptation rule:

1. **Shallowest layer first, before any built-in pointer read:**
   If the expression already has type `builtin.MemoryView`, it passes immediately. Otherwise, the checker looks up an `AsCell` implementation on the **shallowest type** (following the current explicit view order) and inserts a single `.as_cell()` adaptation step.
2. **No automatic dereferencing and no silent `'cell` fallback:**
   The checker must **never** insert an automatic `*T` dereference in order to hunt for an `AsCell` implementation on an inner pointee type. If the shallowest type does not implement `AsCell`, report a type error guiding the author to write an explicit `'cell` view or a named `spec fn` view—never fall back implicitly to `'cell`.
3. **Explicit `builtin.MemoryView` target required:**
   This adaptation triggers **only** when the expected target type is concretely `builtin.MemoryView`. It does not trigger when the target is an unresolved type meta-variable.
4. **Orthogonal to ordinary method receiver lookup:**
   Calling a method *inside* a specification expression (such as `self.length()` or `self.buffer()` on `*Vec<T>`) still uses ordinary method receiver adaptation and automatic dereferencing. Only when the expression *itself* is delivered directly to a `builtin.MemoryView` slot (such as `modify(self)`) does lookup stop at the shallowest layer and apply `AsCell`. Consequently:
   - `*Slice<T>` matches `AsCell` for `*T` (referring to the slice descriptor cell itself); writing `self.*` explicitly targets `Slice<T>` (the element span).
   - `**i32` unwraps only a single pointer layer via `*T` (referring to the inner pointer slot itself).
5. **Pure specification-layer execution:**
   `AsCell.as_cell` is a `spec fn`. This adaptation executes solely within the specification and verification layer: it generates zero runtime instructions and never triggers affine moves or resource consumption.

### 6. Single Evaluation and Separation from Other Coercions

- **Evaluate receiver exactly once:** The receiver expression is evaluated a single time. Only the casts and dereferences along the **winning** path execute, in the exact order of their explicit expansion; rejected search candidates never run any runtime code. All effects, dependencies, and temporary cleanups along the winning path are preserved.
- **No conflation with unrelated coercions:** Converting a `Symbol` literal into an explicit `enum` target, optional/error success injection, and error-row embedding each follow their own dedicated rules and are never folded into arbitrary receiver casts. Moreover, a valid cast never by itself proves that the resulting value preserves the original object's storage identity.

## Common Examples

### Multi-Level Pointers and Target-Guided Field Reads

```flurry
struct Counter {
    value: u32,

    fn read(*self) -> u32 {
        self.value
    }
}

test {
    let counter = Counter { value: 7 };
    let pointer = counter.ref;
    let outer = pointer.ref;

    let field = pointer.value;
    let snapshot: u32 = pointer.value;
    println("{} {} {}", field.*, snapshot, outer.read());
}
```

Output: `7 7 7`.

Notice each adaptation step:

- `let field = pointer.value;` has no target annotation, so `field` keeps type `*u32` (a pointer to the `value` field).
- `let snapshot: u32 = pointer.value;` has explicit target `u32`, which satisfies `Copy`, so the compiler inserts a built-in pointer read.
- Inside `fn read(*self) -> u32`, returning `self.value` (of type `*u32`) against return target `u32` triggers the same target-guided `Copy` read.
- `outer` has type `**Counter`. Calling `outer.read()` steps through one built-in dereference to obtain `*Counter` and invokes `Counter.read` without copying `Counter`.

### Rejected Example: Target-Guided Read on a Non-`Copy` Field

```flurry
struct UniqueToken {
    id: u64,
}
-- Suppose `UniqueToken` is affine (`Once`) and does NOT implement `Copy`.

struct Holder {
    token: UniqueToken,
}

fn bad_read(holder: *Holder) -> UniqueToken {
    -- Compile error: `holder.token` has type `*UniqueToken`; target-guided pointer read
    -- requires `UniqueToken :- Copy` and cannot move an affine value out of a pointer.
    holder.token
}
```

### Explicit Type Views Select Priority Order Directly Against the Base Type

```flurry
newtype DecimalCode = u32;
newtype ProtocolCode = u32;

impl DecimalCode {
    fn category(self) -> u32 {
        10
    }
}

impl ProtocolCode {
    fn category(self) -> u32 {
        16
    }
}

test {
    let decimal: u32.as(DecimalCode) = 7;
    let protocol: u32.as(DecimalCode).as(ProtocolCode) = 7;
    println("{} {}", decimal.category(), protocol.category());
}
```

Output: `10 16`.

For `protocol`, the outer view `ProtocolCode` is consulted before `DecimalCode` and `u32`. Its cast adapts directly from the underlying `u32` to `ProtocolCode` without converting through `DecimalCode`. Whenever a cast carries runtime behavior, executing the call executes that behavior faithfully.

### Definition-Site Origin Lock Prevents Instantiation-Time Ambiguity

```flurry
trait WireCode {
    fn code(*self) -> u32;
}

trait DisplayCode {
    fn code(*self) -> u32;
}

struct Status {}

impl WireCode for Status {
    fn code(*self) -> u32 {
        7
    }
}

impl DisplayCode for Status {
    fn code(*self) -> u32 {
        107
    }
}

fn protocol_code(value: *T) -> u32
where T :- WireCode
{
    value.code()
}

test {
    let status = Status {};
    println("{}", protocol_code(status.ref));
    println("{}", status.as(DisplayCode).code());
}
```

Output: `7`, then `107`. Even though `Status` implements both `WireCode` and `DisplayCode`, `protocol_code` locked its member origin to `WireCode` at definition time, so instantiating `T = Status` never becomes ambiguous or switches origins.

### Shallowest-Layer `AsCell` Adaptation in Specification Contexts

```flurry
-- Inside an `outcomes` clause where `modify` expects `builtin.MemoryView`:
-- For `self: *Slice<u32>`:
--   modify(self)    -> adapts at `*Slice<u32>` via `*T`'s `AsCell` (the slice descriptor cell)
--   modify(self.*)  -> adapts at `Slice<u32>` via `Slice<T>`'s `AsCell` (the element range)
```

Because `AsCell` lookup stops at the shallowest layer without auto-dereferencing, callers never accidentally confuse mutating a pointer/descriptor cell with mutating the pointee elements.

| Expression in `builtin.MemoryView` Position | Shallowest Type | Adaptation Applied | Target Memory Region |
|---|---|---|---|
| `view` (already `builtin.MemoryView`) | `builtin.MemoryView` | None (direct pass) | The view itself |
| `self` where `self: *Slice<u32>` | `*Slice<u32>` | `*T`'s `AsCell.as_cell()` | The slice descriptor cell |
| `self.*` where `self: *Slice<u32>` | `Slice<u32>` | `Slice<T>`'s `AsCell.as_cell()` | The slice's element span |
| `pp` where `pp: **i32` | `**i32` | Single `*T` `AsCell.as_cell()` | The inner `*i32` pointer slot |
| `plain` where `plain: PlainStruct` (no `AsCell`) | `PlainStruct` | **Compile error** (no auto-deref, no implicit `'cell` fallback) | Author writes `plain'cell` or a named `spec fn` view |

### Rejected Example: Cross-Trait Depth Never Breaks Ties

Two competing traits providing the same method name cannot be disambiguated by receiver depth (for example, one expecting `self` and another expecting `*self`):

```flurry
trait ByValue {
    fn inspect(self) -> u32;
}

trait ByPointer {
    fn inspect(*self) -> u32;
}

struct Item {
    tag: u32,
}

impl ByValue for Item {
    fn inspect(self) -> u32 { self.tag }
}

impl ByPointer for Item {
    fn inspect(*self) -> u32 { self.tag.* }
}

fn bad_call(item: Item) -> u32 {
    -- Compile error: `ByValue.inspect` and `ByPointer.inspect` belong to distinct traits.
    -- Having zero `.ref` steps on `ByValue` does NOT defeat `ByPointer`; write
    -- `item.as(ByValue).inspect()` or `item.as(ByPointer).inspect()`.
    item.inspect()
}
```

### Rejected Example: No Fallback After Selecting an Origin with Bad Arguments

Once the three-tier hierarchy selects a unique member origin (for instance, an outer type view `ProtocolCode` exposing `fn parse(self, mode: u8) -> u32`), passing an argument of the wrong type (`protocol.parse(true)`) reports a type error against `ProtocolCode.parse`. Lookup **never** silently abandons `ProtocolCode` to search an inner view `DecimalCode` or base type `u32` that happened to accept `bool`.

### Complete Three-Tier Search Trace

Consider `x.f()` where `x` has type `(*Outer).as(ViewB)` and `Outer` implements `Deref` with `Target = Inner`:

| Step | Tier 1 (Active View) | Tier 2 (Receiver Form & Depth) | Tier 3 (In-Form Lookup) | Action if Nothing Found |
|---|---|---|---|---|
| 1 | `ViewB` (outermost view) | `ViewB` (depth 0) | Inherent + active traits (specificity order) | Try deref inside `ViewB` if applicable |
| 2 | `ViewB` | Dereferenced `ViewB` forms (depth 1, 2, ...) | Inherent + active traits | Only after confirming no pending (`Unknown`) match in `ViewB`, advance to base view |
| 3 | Base (`*Outer`) | `*Outer` (depth 0) | Inherent + active traits on `*Outer` | Step through built-in pointer deref `.*` |
| 4 | Base (`*Outer`) | `Outer` (depth 1) | Inherent + active traits on `Outer` | Step through uniquely determined `Deref` (`Outer -> Inner`) |
| 5 | Base (`*Outer`) | `Inner` (depth 2) | Inherent + active traits on `Inner`; terminal `.ref` if method takes `*self` | Report "member `f` not found" (or budget/cycle diagnostic if cyclic) |

### Single-Evaluation Guarantee for Receiver Expressions

Even when adaptation chains a view cast, one or more dereferences, and a terminal `.ref`, the receiver expression itself evaluates **strictly once**:

```flurry
struct BoxedCounter {
    inner: Counter,
}

fn next_counter(box_ptr: *BoxedCounter) -> *Counter {
    println("computing receiver");
    box_ptr.inner
}

test {
    let boxed = BoxedCounter { inner: Counter { value: 9 } };
    -- `next_counter(boxed.ref)` runs ONCE; its resulting `*Counter` directly
    -- satisfies `Counter.read(*self)` without copying `Counter` or re-calling `next_counter`.
    let n = next_counter(boxed.ref).read();
    println("read: {}", n);
}
```

Output: `computing receiver` once, followed by `read: 9`.

### Distinguishing Receiver Adaptation from Orthogonal Coercions

| Conversion / Coercion | Governed By | Synthesized by Receiver Search? |
|---|---|---|
| Type view cast (`A.as(B)`) & built-in / `Deref` / `Reference` | Receiver adaptation (this chapter) | **Yes** (within strict 3-tier order) |
| Target-guided `Copy` pointer read (`*u32` $\to$ `u32`) | Explicit target-type checking (this chapter) | Only at explicit target positions; never moves non-`Copy` |
| `AsCell` adaptation (`builtin.MemoryView` target) | Specification-layer shallowest adaptation (this chapter) | Only on explicit `builtin.MemoryView` target; no auto-deref |
| `Symbol` literal $\to$ `enum` variant | Enum literal coercion rules | **No** (separate rule) |
| `T` $\to$ `?T` / `T` $\to$ `!E T` / `!E1 T` $\to$ `!E2 T` | Qualified-type injection & row embedding | **No** (separate rules) |

## Key Differences from Rust, Zig, C, and C++

- **Rust:** Rust method calls construct a candidate list via auto-deref (`Deref`) and auto-ref (`&self` / `&mut self`). Flurry organizes lookup into the explicit three-tier hierarchy (type views $\to$ deref depth $\to$ implementation specificity), keeps field projection through pointers as field pointers unless a `Copy` target triggers a read, and isolates specification-layer `AsCell` adaptation. See [Rust Reference: Method-Call Expressions](https://doc.rust-lang.org/reference/expressions/method-call-expr.html).
- **C and C++:** C and C++ implicitly perform lvalue-to-rvalue conversion when reading struct fields through `->`. Flurry separates field-pointer projection (`pointer.field` yielding `*Field`) from target-guided `Copy` reads so pointer arithmetic, address-taking, and affine move safety remain explicit. See [C11 Draft §6.5.2.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf) and [C++ Draft: Lvalue-to-rvalue Conversion](https://eel.is/c++draft/conv.lval).
- **Zig:** Zig automatically dereferences single-item pointers on field access (`ptr.field`), without Flurry's multi-tier type views, trait `Deref` paths, or `Copy`-gated pointer reads. See [Zig Documentation: Pointers](https://ziglang.org/documentation/master/#Pointers).

## Runtime Implementation Guide

Lower every adapted method call or field read in five strict steps:

1. **Single stable evaluation:** Evaluate the receiver expression once into a stable place or temporary.
2. **Execute winning view and dereference path:** Run the selected view's cast (if any), followed by the concrete sequence of built-in pointer dereferences and `Deref` calls.
3. **Terminal address acquisition:** If the method takes `*self`, take the address of the final receiver place directly—never copy the object into an unrelated temporary just to take its address.
4. **Invoke and clean up:** Call the resolved method and run destructors for any temporaries created during adaptation along **all** exit paths (normal return, error propagation, and effect unwinding).
5. **Preserve read contracts:** Enforce identical memory validity, aliasing, and effect obligations for target-guided implicit reads as for explicit `.*` dereferences.

Because field-pointer projection (`pointer.field`) and value reading (`.*`) are distinct semantic steps, codegen optimizations may fuse them into a single load instruction **only** when every validity, aliasing, and effect contract of both steps is preserved.

## Compiler Implementation Guide

Represent each search candidate with a complete state record: `(original_subject, active_view, current_form, action_path, member_origin, obligations)`.

Execute candidate search in seven stages:

1. **Collect without executing:** At the current `(active_view, current_form)`, gather all valid members without evaluating any runtime conversion or deref actions.
2. **Check implementation applicability:** If an implementation check returns `Unknown`, preserve its dependencies and pause; advance to a deeper deref form **only** after confirming no member exists at the shallower depth.
3. **Follow unique `Deref` transitions:** Advance through `Deref` only when `Deref.Target` resolves uniquely; an unresolved associated type never fabricates a speculative next receiver form.
4. **Apply terminal `Reference` / `.ref`:** After a method is uniquely selected, verify whether a terminal built-in address-take or `Reference` adaptation satisfies its receiver parameter.
5. **Commit inference and record exclusions:** Merge type inference bindings from the winning candidate while retaining refutation records for excluded higher-priority candidates.
6. **Run target-guided `Copy` / `AsCell` separately:** Handle target-guided built-in `Copy` reads (and `builtin.MemoryView` `AsCell` adaptation in spec contexts) as dedicated passes after projection typing.
7. **Final verification before lowering:** Check stage validity, error/effect rows, and affine/pointer resource states on every action in `action_path` before lowering to IR.

**Termination and caching safeguards:**

- **Cycle detection:** Revisiting an identical `(active_view, current_form)` state must be diagnosed immediately as a dereference/adaptation cycle.
- **Expansion budget:** Chains that construct endlessly growing wrapper types (such as `Wrap<Wrap<...>>`) must be bounded by an explicit search budget. Exhausting the budget is a **budget-exceeded diagnostic**, never a "no member found" result, and must **never** trigger fallback to a lower-priority view or trait.
- **Separate program-state checks from type caches:** Lookup caches may key on `(origin, view_order, impl_world, symbolic_type_deps)`, but runtime object validity, liveness, and affine move state must always be verified freshly at each use site—never granted from a cached type-match hit.

### Diagnostic Distinctions for Adaptation Failures

| Failure Condition | Required Diagnostic Behavior | Prohibited Behavior |
|---|---|---|
| **Higher-priority candidate is `Unknown`** | Pause or report unresolved constraint on higher-priority tier | Committing prematurely to a lower-priority view or deeper deref |
| **Selected method has argument/resource error** | Report the error directly on the selected method | Backtracking to another view/trait to hide the error |
| **Infinite `Deref` or wrapper expansion** | Report dereference cycle or expansion-budget exhaustion | Treating budget exhaustion as "member not found" |
| **Missing `AsCell` in `MemoryView` slot** | Report missing `AsCell` and suggest `'cell` or named `spec fn` view | Auto-dereferencing `*T` or silently falling back to `'cell` |
| **Target-guided read on non-`Copy` field** | Report missing `Copy` bound on `*Field -> Field` read | Silently moving an affine (`Once`) field out through a pointer |

### Cast Legality Does Not Prove Storage Identity Preservation

Even when a type view cast (`A.as(B)`) or custom `Reference` adaptation is statically legal, validity of the cast itself never proves that the adapted result aliases the exact original storage address of `A`. Aliasing, mutability, and lifetime obligations are always checked against the concrete adaptation steps recorded in `action_path`:

- Built-in pointer dereferencing (`.*`) and `.ref` preserve exact place relationships tracked by memory views.
- Custom user-defined casts or `Deref` implementations introduce their own call effects, memory views, and temporary lifetimes, all of which remain enforced along every normal and unwinding exit path.

### Summary of Field Projection vs. Target-Guided Read Rules

- **Untargeted projection (`let p = ptr.field;`):** Always keeps `*Field` so callers can take addresses, mutate through pointers, or avoid copying large structs.
- **Targeted `Copy` projection (`let v: u32 = ptr.field;`):** Inserts finite valid built-in reads only when the target is concrete and satisfies `Copy`.
- **Unresolved meta-variable target:** Never speculatively inserts reads to pick a deeper pointee type.
