# Memory Views

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/resource-management/memory-views.md)

## Overview

A container's descriptor struct, the heap buffer it points to, and a single element inside that buffer are three distinct memory targets. Only by naming them separately can a contract state that updating a descriptor field does not disturb a borrowed buffer view, or that modifying element `i` preserves element `j`.

A **memory view** (`verification.MemoryView`) describes a region of storage at the specification layer. Constructing or composing a memory view performs zero memory reads at runtime, and naming a region never by itself grants permission to dereference, mutate, or deallocate that memory. Memory views serve as the uniform region vocabulary shared across [Memory Effects](memory-effects.md) (`read`, `write`, `kill`), [Reachability Dependencies and Validity](reachability.md) (`&r T`, `sub_view`, `separated`), and [Contracts, Inference, and Verification](contracts-and-verification.md).

## Syntax

Region descriptions live exclusively in the specification layer and are built uniformly from postfix take-view primitives, the `AsCell` protocol, and named `spec fn` accessors:

```text
cell_view -> expr'cell
refcell_view -> expr'refcell ( '(' expr ')' )?
reach_view -> expr'reach
call_view -> application'call_view
projection -> expr.id
index_application -> expr[expr]
dereference -> expr.*
read_footprint -> read(expr*)
write_footprint -> write(expr*)
```

### Take-View Primitives and Specification Expressions

| Form | Operand Requirement | Resulting Type | Semantics |
|---|---|---|---|
| `place'cell` | Addressable place (local variable, static, struct field, array element) | `verification.MemoryView` | Names the single storage slot of `place` itself. Pure rvalue temporaries cannot take `'cell`. |
| `ptr'refcell` | Raw pointer expression `*T` | `verification.MemoryView` | Names the single element slot pointed to by `ptr` within its allocation. |
| `ptr'refcell(index)` | Raw pointer `*T` and index `usize` | `verification.MemoryView` | Names the element at offset `index` from `ptr` within the same allocation. |
| `ptr'refcell(begin..end)` | Raw pointer `*T` and half-open range `begin..end` | `verification.MemoryView` | Names the contiguous half-open element interval `[begin..end)` starting from `ptr`. |
| `value'reach` | Any typed expression | `verification.MemoryView` | Projects the union of external reachability dependency views carried by `value` (excluding `value`'s own storage slot). |
| `f(a1, ...)'call_view` | Function/closure call application | `verification.MemoryView` | Projects the external reachability view of `f(a1, ...)`'s return value without executing `f` or consuming affine arguments. |

Key semantic rules for these primitives:

1. **Slot vs. multi-element regions (`'cell` vs. `'refcell`)**: `place'cell` always identifies exactly one addressable storage slot (never a pure rvalue temporary). By contrast, `ptr'refcell` starts from a raw pointer and may describe either a single element (`ptr'refcell`, `ptr'refcell(i)`) or a contiguous multi-element interval (`ptr'refcell(begin..end)`).
2. **External reachability projection (`value'reach`)**: Excludes `value`'s own slot. Scalars and pure values proven free of external dependencies simplify to `empty_view()`. Opaque generics, unknown pointers, and unannotated callbacks remain abstract `Reach(value)`—they are never silently approximated as empty.
3. **Call return reachability projection (`f(a1, ...)'call_view`)**: Type-checks the inner call normally in specification context, emits zero runtime execution, and does not consume affine arguments.
4. **Custom container views**: User-defined and standard containers expose named regions via `spec fn` (such as `header`, `buffer`, `at_view`, and `sub_view`) and optionally implement `AsCell` when a single unambiguous default target region exists.

## Formal Definition

### The `AsCell` Protocol and Default Targets

The `verification` package (re-exported via the default `verification.prelude`) defines the `AsCell` trait, delegating the choice of "which memory region a type denotes by default in a memory-effect or reachability position" to the type itself:

```flurry
pub trait AsCell {
    spec fn as_cell(self) -> verification.MemoryView;
}

impl AsCell for verification.MemoryView {
    spec fn as_cell(self) -> verification.MemoryView = self
}

impl AsCell for *T where T {
    spec fn as_cell(self) -> verification.MemoryView = self'refcell
}

impl AsCell for Slice<T> where T {
    spec fn as_cell(self) -> verification.MemoryView = self.data'refcell(0..self.len)
}
```

#### Rules Governing `AsCell` Adaptation

- **Specification-layer execution**: `spec fn` belongs strictly to the specification layer. It produces no runtime code and is exempt from affine resource consumption.
- **Shallowest-layer target-guided adaptation**: Whenever an expression `e` appears in a specification position whose expected type is `verification.MemoryView`—such as `read(e)`, `write(e)`, `kill(e)`, or `&e T`—the compiler applies single-step, shallowest-layer `AsCell` adaptation as specified in [Receiver Adaptation and Implicit Conversions](../type/receiver-adaptation.md#5-ascell-target-guided-adaptation-for-builtinmemoryview).
- **No silent fallback to `'cell`**: Types that do **not** implement `AsCell` never implicitly degrade to `e'cell`. Authors must write `e'cell` explicitly or invoke a named `spec fn` view:
  - **Plain scalar statics**: Given `static var counter: u32 = 0`, `u32` does not implement `AsCell`. Writing `write(counter)` is rejected; the contract must explicitly write `write(counter'cell)` (and the actual read/write of a `static var` must occur inside `unsafe`).
  - **Pointer statics (slot vs. pointee)**: Given `static var global_ptr: *i32`, `*i32` implements `AsCell`, so `write(global_ptr)` refers to the pointed-to `i32` (`global_ptr'refcell`). Updating the static pointer variable slot itself requires writing `write(global_ptr'cell)` explicitly.
  - **Owning containers**: Containers such as `Vec<T>` and `String` contain both a descriptor struct and an independent heap allocation, so they **deliberately omit** `AsCell` to prevent conflating descriptor slots with heap buffers. Inside `*Vec<T>` methods, `self` has type `*Vec<T>` and matches `*T`'s `AsCell`, naturally naming the descriptor slot (`self'refcell`), while the heap buffer is named explicitly through `self.buffer()` or `self.at_view(i)`.

| Expression `e` | Type of `e` | Implements `AsCell`? | Result of `write(e)` | How to Name the Alternative Region |
|---|---|---|---|---|
| `v` | `verification.MemoryView` | Yes (identity) | `v` | N/A |
| `p` | `*i32` | Yes (`*T`) | `p'refcell` (pointee `i32`) | `p'cell` (the pointer variable slot itself) |
| `s` | `Slice<u8>` | Yes (`Slice<T>`) | `s.data'refcell(0..s.len)` (elements) | `s'cell` (the slice descriptor slot) |
| `counter` | `u32` | No | **Rejected** (missing `AsCell`) | `counter'cell` |
| `vec` | `Vec<i32>` | No (by design) | **Rejected** (ambiguous descriptor vs. buffer) | `vec'cell` (descriptor) or `vec.buffer()` (heap storage) |
| `self` in `Vec.push(*self, ...)` | `*Vec<i32>` | Yes (`*T`) | `self'refcell` (descriptor) | `self.buffer()` (heap storage) |

### Target Identity and Two-Layer Representation

`MemoryView` is the region address tag linking the Resource Graph ($G_R$) and the Dependency Graph ($G_D$). A core invariant of Flurry's model is that **state and content facts (`alive`, `initialized`, `valid_type`, currently stored values) are attached *to* a view identity rather than baked *into* the identity itself**. Consequently, an ordinary scalar write updates content facts and advances the content version without altering the `MemoryView` identity of that storage slot.

During analysis, view identities take two forms that share a single unified set algebra—equality (`=`), inclusion (`⊆`), separation (`⊥`), union (`∪`), and empty view (`∅`):

#### 1. Grounded Region

A grounded region is a triple $R = (\rho,\ g,\ \pi)$:

- $\rho$ (**`InstanceId` / `AllocId`**): Identifies the concrete storage or allocation instance—a static slot, a stack slot belonging to a specific scope activation, a specific heap allocation instance, or a symbolic allocation passed in by a caller.
- $g$ (**`GenId`**): Identifies the lifetime generation, separating post-`kill` reuse at the same physical address (such as `realloc`, free-followed-by-alloc, or loop re-entry).
- $\pi$ (**`Path` / `Interval`**): Identifies a field/variant layout path or half-open element interval `[a..b)` within $(\rho, g)$. Dynamic indices appearing inside $\pi$ are frozen to their symbolic snapshot values at the point the view is formed.

On grounded regions, identity is **extensional**: any two views covering the same $(\rho, g, \pi)$ denote the identical region regardless of which alias pointer or helper `spec fn` constructed them.

#### 2. Abstract Symbolic View

Whenever analysis crosses a private-field encapsulation boundary or a generic `trait` boundary, unfolding halts and the view remains a snapshot-anchored symbolic term:

$$\text{ViewTerm}(\text{spec\_fn},\ \text{recv}@\sigma_0,\ \text{args}@\sigma_0)$$

Examples include `vec.buffer()` and `map.node_value(key)`. Inclusion (`⊆`), separation (`⊥`), and containment hierarchies among abstract views are supplied by public `lemma` declarations or verified relational summaries exported when the defining type was compiled.

#### Coarse Origin Root Lattice and Polynomial-Time Closure

Seven coarse origin roots serve as top-element upper bounds for their respective storage classes:

- `.constant`, `.global`, `.immortal`, `.heap`, `.local`, `.tls`, `.external`
- Lattice relations: `.constant ⊆ .immortal` and `.global ⊆ .immortal`, where `.immortal` denotes the stack-frame-independent, program-lifetime root upper bound. (The keyword `.static` is forbidden as a root name.)

The verifier solves both core view relations via a unified polynomial-time relational closure:

- **`sub_view(a, b)` ($a \subseteq b$)**: Reflexive, transitive, union decomposition/introduction, and root-lattice closure.
- **`separated(a, b)` ($a \perp b$)**: Symmetric ($a \perp b \Rightarrow b \perp a$), empty-view laws ($\emptyset \perp a$), and downward monotonicity:
  $$a \subseteq a' \;\land\; b \subseteq b' \;\land\; a' \perp b' \;\Longrightarrow\; a \perp b$$

| Algebra Rule | Formal Statement | Engineering Role |
|---|---|---|
| Reflexivity of inclusion | $a \subseteq a$ | Any view trivially covers itself |
| Transitivity of inclusion | $a \subseteq b \land b \subseteq c \Rightarrow a \subseteq c$ | Chains sub-regions through container views and root bounds |
| Union elimination | $(a \cup b) \subseteq c \iff (a \subseteq c) \land (b \subseteq c)$ | Checks branch-merged reachability against an upper bound |
| Empty identity | $\emptyset \subseteq a \;\land\; \emptyset \perp a$ | Empty intervals and scalar reachability never conflict with any region |
| Root lattice | `.constant ⊆ .immortal` and `.global ⊆ .immortal` | Unifies compile-time constants and immortal global storage |
| Symmetry of separation | $a \perp b \iff b \perp a$ | Disjointness between caller and callee regions is order-independent |
| Downward monotonicity | $a \subseteq a' \land b \subseteq b' \land a' \perp b' \Rightarrow a \perp b$ | Disjointness of parent structs/buffers automatically separates all nested fields/elements |

#### Cardinality and Diagnostic Provenance

Every view record additionally carries two orthogonal annotations:

- **Cardinality (`Singleton` vs. `Summary`)**:
  - `Singleton`: Guaranteed to denote at most one concrete runtime storage instance, enabling strong updates and precise ownership transfer.
  - `Summary`: May aggregate multiple runtime instances (such as prior loop-iteration allocations or an entire collection's elements); writes must perform conservative weak updates (merging dependencies and preserving potential overlap).
- **Provenance**: Records the source expression and source span that constructed the view. Provenance exists solely for clear diagnostics and never participates in extensional equality or separation proofs.

The compiler strictly separates the slot holding a pointer, the allocation pointed to by that pointer, and sub-intervals inside that allocation. Reading a container's descriptor fields (`len`, `cap`) does not count as reading its elements, and mutating an index table does not necessarily move independently allocated nodes.

### Separation and Encapsulation Boundaries

Proving that two regions are disjoint (`separated(a, b)`) requires concrete structural, identity, or arithmetic evidence. Valid sources of separation evidence include:

1. **Disjoint struct fields**: Distinct non-overlapping fields of the same struct layout.
2. **Disjoint array/slice elements or intervals**: Non-overlapping indices (`i != j`) or disjoint half-open sub-intervals (`[a..b)` and `[c..d)` with `b <= c` or `d <= a`) within the same valid array or buffer.
3. **Contract-guaranteed independent allocations**: Distinct allocations or stable nodes delivered by verified constructor or container contracts.

#### Non-Evidence That Never Proves Separation

The verifier explicitly rejects superficial heuristics that are unsound under low-level memory layouts:

- Distinct field names in a `union` do **not** imply disjoint storage.
- Distinct lookup keys (`k1 != k2`) in an arbitrary container do **not** automatically prove that two lookups return disjoint locations (for example, hash collisions, interned values, or aliased storage) unless the container's contract proves injectivity/separation.
- Zero-sized types (ZSTs), shared bitfields, or overlapping representations cannot be proven separated solely from numeric address inequality.

#### Half-Open Intervals and Byte Mapping

Element intervals use half-open bounds `[begin..end)`:

- A split point `mid` with `begin <= mid <= end` may lie at either endpoint (`mid == begin` or `mid == end`), yielding a valid empty interval on one side.
- An empty interval `[k..k)` contains no dereferenceable elements and is trivially separated from every region ($\emptyset \perp v$).
- Mapping a logical element interval to a physical byte range additionally requires valid element size, alignment, and non-overflowing address arithmetic.

#### Encapsulation Boundary for `spec fn` Unfolding

Expansion of `spec fn` views respects module visibility and encapsulation:

- **Inside the defining visibility boundary** (where the struct's private fields are accessible): the compiler automatically unfolds `spec fn` bodies into grounded `'cell` / `'refcell` regions to verify the implementation and export relational summaries.
- **Across encapsulation or generic `trait` boundaries**: unfolding stops, keeping the view as an abstract `ViewTerm`. This shields downstream callers from breaking whenever a library refactors private field layouts while preserving its public view relationships.

### Snapshot Positions

Specification clauses evaluate view selectors against well-defined state snapshots:

- **`requires` and `outcomes` footprints**: Evaluated in the **entry snapshot $\sigma_0$** before the call executes.
- **`ensures` postconditions**: Evaluated in the **exit state $\sigma_1$** of the corresponding return path, with `'old` explicitly referring back to entry values in $\sigma_0$.
- **Result regions**: Bound only on branches that actually return a result; diverging or error branches that do not yield that return value do not vacuously evaluate result selectors.

Two important consequences follow:

1. An append method such as `Vec.push` can describe its written element position using the entry length—`self.at_view(self.length())`—meaning the slot at the pre-call length in $\sigma_0$, without having the post-call incremented length substituted back into the footprint.
2. A previously returned view never re-evaluates its selector when the container mutates later. Calling `vec.at(0)` before and after a reallocating `vec.push` yields two views anchored to distinct generations `g0` and `g1`, which never alias or resurrect one another.

| Clause / Position | Evaluation Snapshot | Special Rules |
|---|---|---|
| `requires` | Entry snapshot $\sigma_0$ | Must hold before any callee effect runs |
| `outcomes` (`read`, `write`, `kill`, `case` guards) | Entry snapshot $\sigma_0$ | Evaluates container lengths, indices, and pointer targets as they exist on entry |
| `ensures` | Exit snapshot $\sigma_1$ | `'old` explicitly references values from $\sigma_0$ |
| Return-value reachability (`&r T`) | Entry snapshot $\sigma_0$ (for input parameters) and return binding on exit | Bound only on returning branches; diverging or error exits do not vacuously evaluate result selectors |

#### Worked Trace: Snapshot Evaluation During Container Append

Consider appending an element to a vector `v` whose length at entry $\sigma_0$ is $L_0$ and whose capacity is $C_0$, backed by allocation $(\rho_0, g_0)$:

| Program Event | Active Snapshot / Generation | Meaning of `v.at_view(v.length())` / Existing Views |
|---|---|---|
| Before call (`let old0 = v.at(0)`) | $(\rho_0, g_0)$ | `old0` binds to grounded region $(\rho_0, g_0, [0..1))$ |
| Entry to `v.push(x)` (`L0 < C0`, fast path) | $\sigma_0$: length $= L_0$, gen $= g_0$ | `outcomes write(v.at_view(v.length()))` writes slot $L_0$ in $(\rho_0, g_0)$; disjoint from `[0..1)` when $L_0 > 0$, so `old0` stays valid |
| Entry to `v.push(x)` (`L0 == C0`, realloc path) | $\sigma_0 \to \sigma_1$: `kill` $(\rho_0, g_0)$, fresh $(\rho_1, g_1)$ | `old0` remains anchored to killed generation $g_0$ and is immediately invalidated (`E7302` on subsequent use) |
| Postcondition `ensures` of `v.push(x)` | $\sigma_1$ (with `'old` in $\sigma_0$) | `v.length() == v.length()'old + 1` compares exit length against entry length |
| After call (`let new0 = v.at(0)`) | $(\rho_1, g_1)$ | `new0` binds to $(\rho_1, g_1, [0..1))$; distinct from `old0` even if physical address $\rho_1 = \rho_0$ |

### Guarantees for Custom Views

Custom `spec fn` views allow a data structure to hide raw pointer offsets and internal indirection while publishing clean field, element, or interval relationships (e.g., `separated(self'refcell, self.buffer())` or `sub_view(self.at_view(i), self.buffer())`).

However, the implementation must **prove** every relationship it claims: merely naming a `spec fn` `buffer` or `node_view` grants zero automatic proof of address stability, non-aliasing, or disjointness. Likewise, while view construction itself is purely specification-layer (with dynamic indices represented symbolically), the runtime addressing, dereferencing, and bounds checking emitted for actual execution remain subject to full runtime verification—view syntax never smuggles unchecked side effects.

## Common Examples

### 1. Precise Field Footprints Across Call Boundaries

```flurry
struct Counters {
    left: i32,
    right: i32,

    pub fn clear_right(*self)
    where outcomes write(self.right)
    {
        self.right.* = 0;
    }
}

fn preserve_left(counters: *Counters) -> i32 {
    let left = counters.left;
    counters.clear_right();
    left.*
}
```

In `clear_right`, `self.right` has type `*i32`, which undergoes `*T`'s `AsCell` target-guided adaptation to `self.right'refcell`. At the call site in `preserve_left`, the caller proves `separated(counters.left'refcell, counters.right'refcell)` from `Counters`'s struct layout and preserves `left` without inspecting `clear_right`'s body. Widening `clear_right`'s footprint to `write(self)` (the entire `Counters` struct) would discard this precision.

### 2. Distinguishing Pointer Slots from Pointees

```flurry
static var total: i32 = 0;
static var target_ptr: *i32 = total.ref;

pub unsafe fn bump_total()
where outcomes read(total'cell) and write(total'cell)
{
    total += 1;
}

pub unsafe fn write_through_global()
where outcomes read(target_ptr'cell) and write(target_ptr)
{
    target_ptr.* = 9;
}
```

- `total` has type `i32`, which does not implement `AsCell`, so its slot must be written explicitly as `total'cell`.
- `target_ptr` has type `*i32`, which implements `AsCell`, so `write(target_ptr)` targets the pointed-to `i32` (`target_ptr'refcell`), while reading the global pointer slot itself must be written explicitly as `read(target_ptr'cell)`.

### 3. Dynamic Indices Require Explicit Separation Relations

```flurry
pub fn write_distinct(values: *Array<i32, n>, first: usize, second: usize) -> i32
where n: usize,
    requires first < n and second < n and first != second,
    outcomes write(values.*[first]'cell) and write(values.*[second]'cell)
        and read(values.*[first]'cell)
{
    values.*[first] = 11;
    values.*[second] = 22;
    values.*[first]
}
```

Combining `i32`'s layout, valid bounds (`first < n`, `second < n`), and index inequality (`first != second`), the verifier establishes `separated(values.*[first]'cell, values.*[second]'cell)` and proves that the final read returns `11`. Without `first != second`, sequential execution remains memory-safe, but the second write may alias the first slot, invalidating the content fact that `values.*[first] == 11`.

### 4. Obtained Pointers Do Not Track Subsequent Index Variable Mutations

```flurry
test {
    var values: Array<i32, 2> = [3, 5];
    var index = 0usize;
    let selected = values[index].ref;
    index = 1usize;
    values[index] = 9;
    println("{}", selected.*);
}
```

This test prints `3`. When `selected` is created, its grounded view freezes the symbolic snapshot value of `index` (`0usize`), binding `selected` permanently to element `0` rather than acting as a deferred selector that re-reads `index`. Updating `values[1]` is therefore proven separated from `selected`.

### 5. Custom Container Views and Rejected Implicit `'cell` Degradation

```flurry
struct Buffer {
    data: *u8,
    len: usize,

    pub spec fn storage(*self) -> verification.MemoryView {
        self.data.*'refcell(0..self.len.*)
    }

    pub spec fn byte_at(*self, idx: usize) -> verification.MemoryView {
        self.data.*'refcell(idx)
    }
}

-- Accepted: explicitly separates descriptor read from buffer element write.
pub unsafe fn write_byte(buf: *Buffer, idx: usize, byte: u8)
where requires idx < buf.len.*,
    outcomes read(buf) and write(buf.byte_at(idx))
{
    -- Implementation writes through buf.data at offset idx
}

-- Rejected: u32 does not implement AsCell, so `write(counter)` is ill-typed.
-- static var counter: u32 = 0;
-- pub unsafe fn bad_bump() where outcomes write(counter) { counter += 1; }
```

Here `buf` has type `*Buffer`, so `read(buf)` adapts via `*T`'s `AsCell` to `buf'refcell` (reading the descriptor fields), while `write(buf.byte_at(idx))` names only the single element at `idx` inside `buf.storage()`. Outside `Buffer`'s module, `buf.storage()` and `buf.byte_at(idx)` remain abstract `ViewTerm`s governed by `Buffer`'s exported lemmas rather than exposing `data` and `len`.

### 6. Half-Open Interval Splitting

```flurry
pub spec fn left_half(s: Slice<u32>, mid: usize) -> verification.MemoryView {
    s.data'refcell(0..mid)
}

pub spec fn right_half(s: Slice<u32>, mid: usize) -> verification.MemoryView {
    s.data'refcell(mid..s.len)
}

pub fn check_split_boundary(s: Slice<u32>, mid: usize) -> bool
where requires mid <= s.len,
    requires separated(left_half(s, mid), right_half(s, mid)),
    outcomes read(left_half(s, mid)) and read(right_half(s, mid))
{
    mid == 0 or mid == s.len
}
```

When `mid == 0`, `left_half(s, mid)` is the empty interval `[0..0)`; when `mid == s.len`, `right_half(s, mid)` is `[s.len..s.len)`. Because `'refcell` lives strictly in the specification layer (`spec fn`, `requires`, `outcomes`), splitting views never executes runtime memory operations, and empty boundary intervals remain disjoint from their counterpart.

### 7. Non-Separation Counter-Examples: Unions and Unproven Lookups

```flurry
union RawWord {
    as_u32: u32,
    as_f32: f32,
}

-- Rejected if treated as separated: distinct union member names share the exact same underlying storage.
pub unsafe fn overwrite_union(word: *RawWord) -> u32
where outcomes write(word.as_u32) and write(word.as_f32) and read(word.as_u32)
{
    word.as_u32.* = 1u32;
    word.as_f32.* = 2.0f32; -- Overlaps word.as_u32; prior content fact (word.as_u32.* == 1u32) is invalidated
    word.as_u32.*
}
```

Even though `as_u32` and `as_f32` have distinct field names, `RawWord` is a `union` whose members occupy overlapping byte ranges. Consequently, the verifier never deduces `separated(word.as_u32, word.as_f32)`, and writing `word.as_f32.*` invalidates any prior content fact about `word.as_u32.*`. The same discipline applies to map lookups `map.get(k1)` and `map.get(k2)`: inequality of keys `k1 != k2` does not establish disjoint storage unless the container exports a verified separation lemma.

### 8. Encapsulation Boundary and Abstract Symbolic Views

```flurry
-- Inside module `ring`: private fields `ptr`, `cap`, `head` are visible, so `spec fn` unfolds to `'refcell`.
-- Outside module `ring`: callers reason solely via abstract ViewTerms `q.slots()` and `q.slot(i)`
-- together with exported lemmas such as `sub_view(q.slot(i), q.slots())` and `separated(q'refcell, q.slots())`.
pub fn inspect_and_write(q: *RingBuffer, i: usize, j: usize)
where requires i != j and i < q.len() and j < q.len(),
    outcomes read(q) and read(q.slot(i)) and write(q.slot(j))
{
    -- Downstream callers do not depend on whether RingBuffer stores a flat array or segmented chunks.
}
```

Stopping `spec fn` expansion at module visibility boundaries ensures that internal representation changes (for example, changing how `RingBuffer` indexes its backing buffer) never break callers whose proofs rely only on the published view algebra and lemmas.

### 9. Pure Rvalue Temporaries Cannot Take `'cell`

```flurry
-- Rejected: `(a + b)` is a pure rvalue temporary, not an addressable place, so `(a + b)'cell` is ill-formed.
-- fn invalid_rvalue_cell(a: i32, b: i32) -> verification.MemoryView { (a + b)'cell }

-- Valid: a named local binding has an addressable slot and may take `'cell` in specification contexts.
fn valid_local_slot(a: i32, b: i32) -> i32 {
    let sum = a + b;
    -- `sum'cell` is a well-formed MemoryView referring to `sum`'s stack slot.
    sum
}
```

## Key Differences from Rust, Zig, C, and C++

- **Rust**: Rust provides field borrow splitting and slice splitting APIs (`split_at_mut`) to obtain non-overlapping mutable references within a function or through dedicated APIs. Flurry's memory views carry region footprints and preservation relations across general function call boundaries without requiring specialized split wrappers for every combination of fields or slices. See [Rust Borrow Splitting](https://doc.rust-lang.org/nomicon/borrow-splitting.html).
- **C**: C's `restrict` qualifier states a caller-side non-aliasing assumption on pointer parameters, which is not automatically derived from arbitrary pointer pairs or struct field accesses and carries undefined behavior if violated.
- **C++ and Zig**: C++'s `std::span` and Zig's slices describe contiguous element ranges at runtime, whereas a range descriptor alone does not constitute formal evidence that one range is disjoint from another across calls.

## Runtime Implementation Guide

Compile-time region descriptions lower to ordinary address offset and length calculations when runtime operations require them (and erase completely when used only in specifications).

Whenever runtime validation is needed, implementations must follow strict check-before-address ordering:

1. Verify index bounds, container capacity, arithmetic non-overflow, and target validity **before** forming a usable element address.
2. Never perform a potentially overflowing pointer addition first and then attempt to use the wrapped result to prove bounds safety.
3. Empty intervals (`[k..k)`) are valid region descriptions, but runtime code must never construct an empty slice or interval by dereferencing a hypothetical first element at index `k`.

## Compiler Implementation Guide

The compiler canonicalizes every memory view into a structured analysis record:

```text
ViewIdentity =
  Grounded(instance_id, gen_id, path_or_interval)
  | Reach(value)
  | Symbolic(spec_fn, receiver_at_snapshot, args_at_snapshot)
  | CallView(call_site)
  | Union(ViewIdentity*) | Empty | RootTop(root_kind)

ViewRecord = (ViewIdentity, cardinality: Singleton | Summary, provenance)
```

Canonicalization and verification proceed in six steps:

1. **Target-guided `AsCell` adaptation**: In every specification context expecting `verification.MemoryView`, apply single-step shallowest-layer `AsCell` adaptation; reject any expression whose type lacks an `AsCell` implementation and lacks an explicit `'cell` or named `spec fn` projection.
2. **Encapsulation-aware unfolding**: Decide by module visibility and generic trait boundaries whether to unfold a `spec fn` into a `Grounded` region or preserve it as a `Symbolic` `ViewTerm`.
3. **Snapshot anchoring**: Freeze the relevant `instance_id`, `gen_id`, and symbolic index expressions in the exact entry ($\sigma_0$) or exit ($\sigma_1$) snapshot so subsequent mutations never rebind the view; keep content facts strictly separate from view identity.
4. **Relational proof**: Prove inclusion (`sub_view`) and disjointness (`separated`) using extensional identity, struct/array layout paths, half-open interval arithmetic, root-lattice rules, and exported `lemma`s.
5. **Cardinality-aware updates**: Conservatively merge effects and dependencies for `Summary` views and potentially overlapping targets; perform strong updates exclusively on proven `Singleton` exact locations.
6. **Provenance-backed diagnostics**: Trace diagnostic messages back along `provenance` to source expressions and construction spans rather than exposing internal instance or generation numbers directly to users.

#### Canonicalization Examples

| Source Specification Expression | `AsCell` Triggered? | Canonical `ViewIdentity` | Default Cardinality |
|---|---|---|---|
| `x'cell` (local `x: i32`) | No (already `MemoryView`) | `Grounded(slot_x, g0, Root)` | `Singleton` |
| `p` (param `p: *i32`) in `read(p)` | Yes (`*T` $\to$ `p'refcell`) | `Grounded(alloc_p, gp, [0..1))` | `Singleton` (or `Summary` if aliased) |
| `p'cell` (param `p: *i32`) | No | `Grounded(slot_p, g0, Root)` | `Singleton` |
| `s` (`s: Slice<u8>`) in `read(s)` | Yes (`Slice<T>` $\to$ `s.data'refcell(0..s.len)`) | `Grounded(alloc_s, gs, [0..len_0))` | `Summary` (multi-element interval) |
| `vec.buffer()` outside `vec` module | No (already `MemoryView`) | `Symbolic(Vec.buffer, vec@σ0, [])` | `Summary` |
| `x'reach` (opaque `x: T`) | No | `Reach(x)` | `Summary` (conservative) |
| `f(a)'call_view` | No | `CallView(call_f_a)` | Per callee summary |
| `.constant` | No | `RootTop(.constant)` | `Summary` |
