# Reachability Dependencies and Validity

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/resource-management/reachability.md)

## Overview

Whether a view or pointer can be safely used depends on the underlying resource it actually points to, not on the local variable currently holding the view. Copying a view into another local binding, storing it inside a container, or passing it across a function boundary does not change the resource on which that view depends.

Reading an independent scalar value out of a view behaves differently: once the value has been read and delivered, it no longer requires the original storage to remain alive. Separating **external validity dependencies** from **internal resource ownership** and **independent value delivery** is the foundation of Flurry's reachability model. Rather than introducing abstract lifetime type parameters, Flurry expresses validity requirements directly in terms of specification-layer [`MemoryView`](memory-views.md) regions, tracked uniformly on two distinct graphs—the **Resource Graph** ($G_R$) and the **Dependency Graph** ($G_D$)—and solved by the HO-DOSL verification engine.

## Syntax

```text
reachability_type -> '&' reach_target expr
reach_target -> '(' expr (',' expr)* ','? ')' | expr
reference -> expr.ref
projection -> expr.id
```

### Syntactic Rules and Composition

- **Reachability qualifier (`&r T`)**: Annotates type `T` with an external validity requirement on region `r`. It is a specification-level type qualification, not an address-of operator (taking an address uses postfix `expr.ref`).
- **Specification target context**: Inside `&r T`, the target expression `r` is elaborated in a specification context whose expected type is `verification.MemoryView`. Consequently, `r` undergoes single-step, shallowest-layer `AsCell` target-guided adaptation as defined in [Receiver Adaptation and Implicit Conversions](../type/receiver-adaptation.md#5-ascell-target-guided-adaptation-for-builtinmemoryview).
  - If `r` has type `str` or `Slice<U>`, `AsCell` maps `r` to its underlying character or element buffer rather than its descriptor slot.
  - If `r` has type `*U`, `AsCell` maps `r` to `r'refcell` (the pointee region).
  - If `r` is a container that deliberately omits `AsCell` (such as `String` or `Vec<U>`), the author names the intended region explicitly via a `spec fn` view such as `self.buffer()`, or writes `place'cell` to refer to a slot directly.
- **Chained and grouped qualifiers**: Multiple requirements may be chained sequentially as `&a &b T` or grouped using tuple-like syntax as `&(a, b) T` (with an optional trailing comma). Both forms have identical semantics: the return or target value depends on the **union** of all listed region dependencies ($a \cup b$).
- **Higher-order callback reachability (`'call_view`)**: When a higher-order function returns a value produced by invoking a callback `f`, the callback's external reachability dependency is projected at the specification layer using `f(a1, ...)'call_view`. This projection composes cleanly with `match` expressions on container or optional methods, for example:
  ```flurry
  &(self match {
      value? => f(value)'call_view,
      null => empty_view(),
  }) ?U
  ```
  Evaluating `f(a1, ...)'call_view` performs normal call type-checking without executing `f` at runtime and without consuming affine arguments.

| Syntax Form | Category | Meaning |
|---|---|---|
| `x.ref` | Runtime expression | Takes the address of addressable place `x`, establishing an `Alive` (or `LayoutStable`) dependency edge on `x`'s current `MemoryView`. |
| `x.field` | Projection | Projects a struct field; on a pointer `*S`, yields a field pointer `*Field` whose dependency targets the field sub-region. |
| `&r T` | Reachability-qualified type | Declares that using a value of type `T` requires the `MemoryView` denoted by `r` (after shallowest `AsCell` adaptation) to remain valid. |
| `&a &b T` / `&(a, b) T` | Union reachability qualifier | Declares dependency on the union of regions `a` and `b`. |
| `value'reach` | Specification projection | Projects the union of external `MemoryView` dependencies carried inside `value` (excluding `value`'s own slot). |
| `f(a1, ...)'call_view` | Specification projection | Projects the external `MemoryView` dependencies of the return value of calling `f(a1, ...)`. |

## Formal Definition

### Reachability Sets and the Unified View-Inclusion Predicate

Let `value'reach` denote the external validity dependency view of `value`, with type `verification.MemoryView`. A value's own storage slot and any ownership transferred together with the value do **not** automatically become part of `value'reach`. For instance:

- An `i32` local variable has `x'reach = empty_view()`.
- A pointer `p = local.ref` has `p'reach = local'cell` (not `p'cell`).
- An owned `String` holding its own heap allocation has `s'reach = empty_view()` (assuming its allocator is immortal; for a local allocator, `s`'s resource node depends on that allocator's state view).
- A `Vec<*i32>` containing pointers to local variable `local` has `v'reach = local'cell`, even though the `Vec`'s own element buffer lives on the heap.

Inside the HO-DOSL verifier, reachability and separation are unified under two core relational primitives:

- `sub_view(a, b)` ($a \subseteq b$): region inclusion.
- `separated(a, b)` ($a \perp b$): region disjointness.

The user-facing reachability predicates `reach_subset` and `reach_static` are not special compiler keywords; they are defined directly in `library/verification/memory.fl` as pure library `spec fn` syntactic sugar over `sub_view`:

```flurry
pub spec fn reach_subset(value: T, bound: U) -> bool where T, U {
    sub_view(value'reach, bound'reach)
}

pub spec fn reach_static(value: T) -> bool where T {
    sub_view(value'reach, .immortal)
}
```

#### Algebraic Laws of `sub_view`, `reach_subset`, and `reach_static`

1. **Unified Inclusion (`sub_view(a, b)`)**:
   - **Reflexivity**: $a \subseteq a$.
   - **Transitivity**: $a \subseteq b \land b \subseteq c \Rightarrow a \subseteq c$.
   - **Union decomposition**: $(a \cup b) \subseteq c \iff (a \subseteq c) \land (b \subseteq c)$, and $a \subseteq b \Rightarrow a \subseteq (b \cup c)$.
   - **Root lattice**: `.constant ⊆ .immortal` and `.global ⊆ .immortal`.
   - **Downward monotonicity for separation**: $a \subseteq a' \land b \subseteq b' \land a' \perp b' \Rightarrow a \perp b$.
   - **Capability inheritance**: `sub_view` drives `CapFact` inheritance so capabilities proven for a parent view propagate downward to proven sub-views where permitted.
2. **Relative Reachability Bound (`reach_subset(x, y)`)**:
   - Expands to `sub_view(x'reach, y'reach)`, expressing $R(x) \subseteq R(y)$.
   - Sharing a common root upper bound does **not** imply that `x` and `y` project the same sub-region, nor does it grant read, write, aliasing, or deallocation permissions on either target.
3. **Stack-Independent Reachability (`reach_static(x)`)**:
   - Expands to `sub_view(x'reach, .immortal)`, requiring every root in `x'reach` to live independently of the current call stack.
   - `.constant` and `.global` satisfy `sub_view(root, .immortal)`.
   - `.local`, `.heap`, `.tls`, and `.external` do **not** satisfy `sub_view(root, .immortal)`.
   - By transitivity of `sub_view`, if both `reach_subset(x, y)` and `reach_static(y)` hold, the verifier automatically deduces `reach_static(x)`.

```flurry
fn read_first(p: *i32, owner: *i32) -> i32
where requires:roots reach_subset(p, owner) and reach_static(owner)
{
    p.*
}
```

#### Conservative Boundaries on Merge and Opaque Values

- **Branch merges**: When control-flow join merges multiple possible origins (e.g., `x` may point to `a` or `b`, so `x'reach = a'reach ∪ b'reach`), that disjunction cannot serve as proof that a specific single root on the right-hand side is guaranteed to cover an unrelated origin.
- **Opaque values**: Any opaque generic value, unknown pointer, or unannotated callback whose provenance is unknown retains an abstract symbolic view `Reach(x)`. It is **never** silently approximated as `empty_view()`.
- **Zero runtime / PTC separation**: Reachability sets and view-inclusion predicates exist purely in the program verification layer. They generate no runtime metadata or traversal, and they are **not** PTC (Propositional Type Constraints) type propositions.

| Scenario | Resulting `value'reach` | May Discharge `reach_static(value)`? |
|---|---|---|
| Plain scalar (`i32`, `bool`, `f64`) | `empty_view()` | Yes ($\emptyset \subseteq \text{.immortal}$) |
| Pointer to immutable constant (`"abc"`) | `.constant` | Yes (`.constant ⊆ .immortal`) |
| Pointer from `DefaultAllocator.default` | `.global` | Yes (`.global ⊆ .immortal`) |
| Pointer to local variable `x.ref` | `x'cell` ($\subseteq \text{.local}$) | No |
| Branch merge `if c { a } else { b }` | `a'reach ∪ b'reach` | Only if **both** `reach_static(a)` and `reach_static(b)` hold |
| Unconstrained opaque `x: T` | `Reach(x)` (abstract) | No, unless caller supplies `requires reach_static(x)` |

### Requirements vs. Ownership

A qualification `&r T` states that corresponding uses of a value of type `T` require the `MemoryView` named by `r`—along with its owning resource node and required structural preconditions—to remain valid. Multiple qualifiers combine their requirements by set union. Crucially, a reachability qualifier is an **obligation**, never a mechanism that mutates lifetime or permissions:

- It does **not** extend the lifetime of `r`.
- It does **not** grant write, mutation, or deallocation rights over `r`.
- It does **not** prevent other code from holding compatible views to `r` unless memory-effect or separation contracts prohibit conflict.

This mechanism plays a role analogous to Rust's lifetime parameters, with a structural difference: Flurry names concrete specification-layer `MemoryView` targets directly (resolved via `AsCell`), so functions do not introduce abstract lifetime type-variable names (`'a`, `'b`), and cross-call validity dependencies remain directly visible at every signature boundary.

#### Strict Separation Between the Resource Graph and the Dependency Graph

Flurry strictly separates resources **owned** by a value (recorded as `owns` edges in the **Resource Graph** $G_R$) from external validity **requirements** needed by a value (recorded as edges in the **Dependency Graph** $G_D$):

| Aspect | Resource Graph ($G_R$) | Dependency Graph ($G_D$) |
|---|---|---|
| Edge meaning | `owns` / `contains` responsibility for allocation and cleanup (`Drop`) | `Alive` / `LayoutStable` validity requirement on a target `MemoryView` |
| On `move` of `String` | Transfers `owns` of the heap buffer to the destination; does **not** `kill` the buffer | Existing `str` views pointing to `s.buffer()` remain valid |
| On `Vec<*i32>` | `Vec` owns its element buffer on `.heap` | `Vec` still exposes its elements' external dependencies (e.g., `local'cell`); heap allocation never launders local addresses |
| On `kill` | Terminates the resource node and its `contains` subtree | Invalidates all incoming dependency edges targeting killed nodes; never triggers recursive `Drop` along $G_D$ |

Two consequences follow directly from this separation:

1. Moving an owning `String` transfers heap-buffer ownership in $G_R$ without killing the buffer, so a `str` view pointing to `s.buffer()` survives the move of the `String` descriptor.
2. Storing `*i32` pointers to a stack variable inside a heap-allocated `Vec<*i32>` does not hide the dependency on that stack variable: the `Vec` owns its buffer in $G_R$, while $G_D$ still records the elements' dependence on `.local`, rejecting any attempt to return the `Vec` past the local's scope.

### Interface Boundaries and Inference Boundaries

Reachability inference and explicit annotation requirements follow the same visibility boundary as [Memory Effects](memory-effects.md):

#### 1. Package-Private Functions and Local Closures

For non-`pub` functions within a package and local closures, the compiler automatically infers exact return reachability dependencies directly from the function body—including branch-conditional dependency summaries keyed by entry conditions. Authors do not need to annotate `&...` manually on private helpers unless they wish to document or tighten a contract.

#### 2. Public and Dispatch Interfaces (`pub fn`, `case def`, `trait` Interfaces)

Public functions (`pub fn`), dispatch definitions (`case def`), and `trait` method signatures perform **no body-based reachability inference**. The interface contract must be fully determined by the signature alone to guarantee SemVer stability and modular checking:

- **Unqualified return type**: Omitting `&...` on the return type is a positive promise that the returned value borrows **no storage** from any input parameter (for example, it returns an independently owned value or a view pointing exclusively into `.constant` / `.immortal` storage).
- **Diagnostic rejection (`E7304`)**: If the body of a public interface actually returns a view depending on input parameter storage without declaring it (such as `pub fn longer(a: str, b: str) -> str` or `pub fn longest(...strs: Slice<str>) -> str`), the compiler rejects the function with error `E7304` and emits a concrete fix-it suggestion computed from body analysis (e.g., `-> &a &b str` or `-> &strs str`).
- **No implicit single-parameter elision rule**: Flurry deliberately does **not** adopt an implicit "single input implies `&self` / `&arg`" rule. For container methods that mint fresh views or pointers into owned storage—such as `String.as_str(*self)` or `Vec.get_ref(*self, i)`—implicitly defaulting to `&self` would bind the returned view to the descriptor slot (`self'refcell`) rather than the heap buffer (`self.buffer()`). Moving the `String` would then falsely invalidate the `str` view even though the heap buffer stayed alive. Writing `-> &self.buffer() str` explicitly is concise, accurate, and completely unambiguous.

#### 3. Parametric Element Provenance

When a public or dispatch interface's return type contains an opaque type parameter `T` in a **non-pointer value position**—such as:
- `Vec<T>.get(*self, i: usize) -> ?T`
- `Slice<T>.get(*self, i: usize) -> ?T`
- `OptionalOps<T>.unwrap_or(self, fallback: T) -> T`

and the signature does **not** declare an explicit parameter reachability qualifier, the compiler applies **Parametric Element Provenance**, automatically propagating internal element/value provenance from every input parameter slot carrying `T` to the return value:

1. **Pointer-to-container or pointer-to-value input (`*Container<T>` or `*T`)**: For methods such as `Vec<T>.get(*self, i) -> ?T`, the compiler propagates the external view provenance carried by the container's elements (equivalent to `&self.*`), and does **not** bind the container's own heap buffer. Consequently, if `v` has type `Vec<str>`, calling `v.push(...)` (which may reallocate `v`'s own buffer) does **not** falsely invalidate a `str` previously extracted via `v.get(0)`, whereas calling `s.push_str(...)` on the underlying `String` that owns that `str`'s bytes accurately triggers `E7302`.
2. **Direct value input (`?T` or `T`)**: For methods such as `OptionalOps<T>.unwrap_or(self, fallback: T) -> T`, the compiler directly propagates the view dependencies carried inside both `self` and `fallback`.
3. **Zero-overhead scalar instantiation**: At call sites where `T` is instantiated with a scalar or view-free type (such as `Vec<i32>` or `?u64`), Parametric Element Provenance is skipped at zero cost and introduces no dependency edges.
4. **Explicit annotation overrides**: If the author writes an explicit, narrower reachability annotation—for example:
   ```flurry
   pub fn first_only(a: T, b: T) -> &a T
   where T
   {
       a
   }
   ```
   the explicit declaration takes precedence, and provenance from `b` is not automatically merged.
5. **Trait implementation inheritance**: When a `trait` `impl` method omits a return reachability qualifier of its own, it inherits the return reachability contract declared on the `trait` member (for example, `VariadicCollector.variadic_collect`'s `&args` automatically propagates element view provenance from variadic arguments).

#### 4. Unsafe Raw-Read Reachability Propagation and View-Free Constraints

Generic containers and allocators (such as `Array`, `Vec`, `SmallVec`, `ThinVec`, `TypedArena`, and `Interner`) often extract an element `T` internally using `unsafe { raw.read(...) }`. Because `raw.read` operates on raw memory addresses, it **never** launders or erases reachability:

1. **Explicit provenance propagation (`raw.read_reaching`)**: When extracting a generic `T` that may carry internal views (such as `str` or `*U`) from container storage, library implementations use a reachability-propagating raw read (e.g., `builtin.raw.read_reaching`) and declare the corresponding `&self` / `&self.buffer()` reachability on the public signature unless Parametric Element Provenance applies.
2. **View-free pure-value constraint (`NoBorrow` / `PlainData`)**: Value extractors whose contract intentionally omits `&self` / `&self.buffer()` reachability (delivering an independent value that may outlive the container or its inline storage) must constrain `T` to be view-free (`NoBorrow`).
3. **Verifier rejection of provenance erasure**: If a public extractor reads a generic `T` from `*self` or `self.buffer()` via `unsafe raw.read` and returns `T` (or a composite containing `T`) without either declaring `&self`/`&self.buffer()` reachability or constraining `T` to be view-free, the verifier rejects the definition rather than permitting safe-code UAF.

#### 5. Conservative Upper Bounds

Across function boundaries, a contract may always state a conservative upper bound that includes the actual dependencies (for example, `&a &b str` when only one of `a` or `b` is returned along a given path). Conversely, a signature may never drop a genuinely needed origin without proof.

### Two Dependency Strengths and Three Kinds of Validity

Every edge in the dependency graph $G_D$ carries a required **dependency strength**, enabling precise interaction with memory effects (`read`, `write`, `kill`) while keeping factual assertions decoupled in the fact base $\mathcal{F}$:

| Dependency / Validity Kind | Required Validity Condition | Operations That Invalidate It | Consequence of Invalidation |
|---|---|---|---|
| `Alive` (Dependency edge in $G_D$) | Storage and its current lifetime generation (`GenId`) remain alive, and the location holds a valid value | `kill` (free, reallocation, scope exit), move-out, or uninitialized state | Further dereference or cleanup read is rejected; an ordinary scalar `write` does **not** break `Alive` |
| `LayoutStable` (Dependency edge in $G_D$) | In addition to `Alive`, the enclosing structural or tag layout has not been overwritten as a whole | Whole-slot `write(v'cell)` on an enclosing `enum`, or breaking a view's structural invariant (such as UTF-8 boundaries) | Previously destructured variant payload pointers or structurally constrained views become invalid |
| Content Facts (Entries in fact base $\mathcal{F}$) | Equalities, bounds, or ordering facts about the currently stored value hold at the current content version | Any `write` that cannot be proven `separated` from the target region | Prior equality, shape, or search conclusions become stale and must be re-established |

#### Generations vs. Content Versions

This three-tier split sharply distinguishes **storage lifetime** from **stored content**:

- **Ordinary scalar write**: Preserves the storage generation `GenId` (so `Alive` edges remain valid) while advancing the content version (invalidating stale facts in $\mathcal{F}$ that depended on the old value).
- **Buffer reallocation**: Executes `kill(old_buffer)` in $G_R$ and allocates a fresh generation node `g1`. Any view captured before reallocation remains bound to `g0` and is immediately invalidated, while a view obtained after reallocation binds to `g1` and is valid. Even if both views arise from the identical source expression `vec.at(0)` and the allocator happens to reuse the exact same physical memory address, generation separation ensures the old view is never confused with the new one and never silently resurrected.

### Dependency Propagation and Removal

Reachability dependencies propagate mechanically along data flow and are removed only when strong-update conditions are satisfied:

1. **Address-of (`place.ref`)**: Creates an edge in $G_D$ pointing to the target's actual `MemoryView` and current `GenId` (`Alive` for ordinary slots, `LayoutStable` for destructured `enum` payloads).
2. **View copy**: Copies the outgoing dependency edges of the source view directly to the destination, without introducing a spurious dependency on the intermediate variable's own slot.
3. **Scalar read**: Reading a view-free scalar value from a pointer or view delivers the independent value without attaching the source slot permanently to the resulting scalar.
4. **Strong vs. weak updates on overwrite**:
   - **Strong update (`Singleton`)**: When overwriting a `Singleton` (proven single runtime instance) exact location in full, after legal cleanup of the old value, the compiler replaces the slot's old dependency edges with those of the new value.
   - **Weak update (`Summary` / aliased / partial)**: When writing through a `Summary` (potentially multiple runtime instances), an unknown alias, or a partial sub-range overwrite, the compiler performs a weak update (retaining the union of old and new dependencies). A weak update can never prove that an older dependency has disappeared.

### Cross-Scope Delivery

Every value leaving a scope—whether through a function return value, a write into an externally visible object, or a closure capture—must have all of its $G_D$ dependencies satisfied **after** scope-exit cleanup (including reverse-order `Drop` execution of all remaining local bindings).

- Storing a local address inside a heap-allocated container does not extend the local variable's lifetime.
- Type erasure (e.g., trait objects or existential wrappers) does not erase or weaken reachability requirements.

#### Runtime-Dependent Allocators and Raw-Pointer Handout (DR-0012 C1)

Containers parameterized by a runtime-dependent allocator (`quote .allocator: lift *A`) whose operations hand out raw pointers managed by that allocator—such as `Box.leak(self) -> &alloc *T` or `Box.into_raw(self) -> &alloc *T`—must declare `&alloc` reachability on their return type:

- When `alloc` is the global static `std.mem.DefaultAllocator.default`, the allocator's view sits in `.global ⊆ .immortal` and remains writable for the duration of the program; the returned pointer can therefore escape across function boundaries freely.
- When `alloc` points to a local allocator such as `ArenaAllocator` or `ScratchAllocator`, attempting to return or store the leaked/raw pointer past `alloc`'s scope is rejected at compile time with diagnostic **`E7306`**.

#### Split Handles and Shared-Heap Containers (DR-0011)

For handles and containers that split by value and communicate through a shared heap control block—such as `MpscSender`/`MpscReceiver`, `Oneshot*`, `Rc<Mutex<T>>`, and `Arc<Mutex<T>>`—payload local-view escape and shared-storage lifetime boundaries are governed uniformly under HO-DOSL (see [HO-DOSL NIR Verification](../proposal/0012-ho-dosl-nir-verification.md)). By combining `reach_static` (`sub_view(x'reach, .immortal)`) with external-escape contracts on shared write/send entry points, the verifier prevents a by-value split handle from smuggling a short-lived local view across the shared control block to a sibling handle.

#### Coarse-Grained Origin Roots

Flurry defines seven coarse-grained origin roots representing storage-class upper bounds:

| Root | Meaning | Satisfies `reach_static` (`⊆ .immortal`)? |
|---|---|---|
| `.constant` | Immutable compile-time / read-only static storage | Yes (`.constant ⊆ .immortal`) |
| `.global` | Program-lifetime global storage (including `DefaultAllocator.default`) | Yes (`.global ⊆ .immortal`) |
| `.immortal` | Top element for stack-independent, program-lifetime storage | Yes (reflexive) |
| `.heap` | Dynamically allocated heap storage with finite lifetime | No |
| `.local` | Function-local stack storage bound to a specific call activation | No |
| `.tls` | Thread-local storage bound to thread lifetime | No |
| `.external` | Foreign or caller-opaque external storage | No |

Coarse roots provide upper bounds only; belonging to `.heap` or `.local` never proves that a specific allocation remains alive forever. Furthermore, local storage from distinct calls or loop activations must never be collapsed into a single whole-program `.local` object.

## Common Examples

### 1. Scalar Values Can Outlive Their Storage

```flurry
fn make_number() -> i32 {
    let local = 23i32;
    local
}

-- Rejected: returned pointer requires a local slot that ends at function exit.
fn escape_address() -> *i32 {
    let local = 23i32;
    local.ref
}
```

In `make_number`, reading `local` yields an independent `i32` with `local'reach = empty_view()`, so returning it is valid. In `escape_address`, `local.ref` carries an `Alive` dependency on `local'cell`; when `local` is killed on function exit, the return dependency fails verification.

### 2. Copying a View Does Not Depend on Intermediate Variables

```flurry
test {
    let text = "hello".to_string();
    let view = do {
        let first = text.as_str();
        let second = first;
        second
    };
    println("{}", view);
}
```

Both `first` and `second` carry the dependency on `text.buffer()`, not on `first'cell` or `second'cell`. Exiting the inner `do` block destroys `first` and `second`'s local slots without affecting `text.buffer()`, so `view` remains valid.

### 3. Container-Owned Storage Differs from Element Pointees

```flurry
fn make_values() -> Vec<i32> {
    let values = Vec.new();
    let local = 23i32;
    values.push(local);
    values
}

-- Rejected: heap-stored elements still depend on local'cell.
fn make_addresses() -> Vec<*i32> {
    let values = Vec.new();
    let local = 23i32;
    values.push(local.ref);
    values
}
```

Both functions transfer ownership of the `Vec`'s heap buffer in $G_R$. Only `make_addresses` attaches an external $G_D$ dependency on `local'cell` to the container's elements, which cannot survive `local`'s destruction at function exit.

### 4. Stale Views Cannot Be Rescued by Post-Growth Capacity

```flurry
-- Rejected (E7302): if push_str reallocates the character buffer, old_view's target is killed.
fn read_after_growth() {
    let text = "hello".to_string();
    let old_view = text.as_str();
    text.push_str(" more");
    println("{}", old_view);
}

fn read_current() {
    let text = "hello".to_string();
    text.push_str(" more");
    let current = text.as_str();
    println("{}", current);
}
```

`read_current` acquires a view bound to the post-growth generation `g1`. Whether reallocation occurs must be deduced from the operation's contract and entry state; the verifier never infers retroactively from post-call length or capacity that an old allocation survived.

### 5. Public Interfaces with Return Dependencies and Diagnostic Guidance

```flurry
-- Rejected (E7304): pub fn performs no body-based inference; omitting &... promises no borrowed input views.
-- Compiler diagnostic suggests completing the return type as `-> &a &b str`.
pub fn longer_missing(a: str, b: str) -> str {
    if a.len() > b.len() { a } else { b }
}

-- Accepted: a and b normalize via str's AsCell to their character buffers without lifetime type parameters.
pub fn longer(a: str, b: str) -> &a &b str {
    if a.len() > b.len() {
        a
    } else {
        b
    }
}
```

Because `a.len()` and `b.len()` inspect only the callee's local descriptor slots and do not read external character buffers, `longer` needs neither `read(a)` nor `read(b)` in its memory-effect footprint. Writing `&a &b str` (or `&(a, b) str`) declares a SemVer-stable conservative union bound without introducing generic reachability-set boilerplate. If `longer` were package-private (`fn` rather than `pub fn`), omitting `&a &b` would allow the compiler to infer the exact dependency—including branch-conditional summaries—directly from the body.

### 6. Overwriting an `enum` Invalidates Prior Variant Payload Pointers

```flurry
enum Value {
    num(i32),
    text(String),
}

test {
    var v = Value.num(42);
    let p: *i32 = v match {
        .num(n) => n.ref,
        .text(_) => return,
    };
    v = Value.text("hello".to_string()); -- write(v'cell) invalidates p's LayoutStable dependency
    -- println("{}", p.*); -- Rejected: old .num payload was invalidated by overwriting v
}
```

Regardless of which variant is assigned as the replacement, whole-slot assignment to an `enum` produces `write(v'cell)`, immediately invalidating all `LayoutStable` edges derived from destructuring `v`. By contrast, overwriting a plain scalar `var x = 42i32` with `x = 99i32` revokes content facts in $\mathcal{F}$ without breaking the `Alive` validity of `x.ref`.

### 7. Parametric Element Provenance vs. Buffer Reallocation

```flurry
fn extract_and_grow(s1: *String, s2: *String) {
    let views: Vec<str> = Vec.new();
    views.push(s1.as_str());
    let first: ?str = views.get(0); -- Parametric Element Provenance: inherits s1.buffer(), NOT views.buffer()
    views.push(s2.as_str());        -- Reallocating views.buffer() does NOT kill `first`
    if first is text? do {
        println("{}", text);        -- Accepted: s1.buffer() is still Alive
    }
}

-- Rejected (E7302): mutating s1 kills s1.buffer(), which `first` depends on.
fn extract_and_mutate_source(s1: *String) {
    let views: Vec<str> = Vec.new();
    views.push(s1.as_str());
    let first: ?str = views.get(0);
    s1.push_str("!");               -- kills s1.buffer()
    if first is text? do {
        println("{}", text);        -- Rejected (E7302)
    }
}
```

Because `Vec<T>.get(*self, i: usize) -> ?T` returns `T` in a non-pointer value position, Parametric Element Provenance propagates element dependencies (`&self.*`) rather than `self.buffer()`, keeping container growth orthogonal to element-view validity while accurately catching mutations of the true backing resource `s1`.

### 8. Strong Update on `Singleton` vs. Weak Update on `Summary`

```flurry
fn strong_update_replaces_dependency(outer: *i32) -> &outer *i32 {
    var ptr: *i32 = outer;
    do {
        let local = 10i32;
        ptr = local.ref; -- ptr (Singleton) now depends on local'cell
        ptr = outer;     -- Strong update on Singleton replaces local'cell with outer'refcell
    };
    ptr -- Accepted: local'cell dependency was replaced before local exited scope
}
```

Here `ptr` is a `Singleton` local slot. Assigning `ptr = outer` completely overwrites `ptr`'s value after cleaning up the old trivial pointer, performing a strong update that discards the earlier dependency on `local'cell`. If `ptr` were updated conditionally along only one branch, or written through a `Summary` array element `ptrs[i] = outer`, the compiler would perform a weak update (union), retaining `local'cell` and rejecting the escape.

### 9. Runtime-Dependent Allocators and Escape Checking (`E7306`)

```flurry
-- Accepted: DefaultAllocator.default lives in .global ⊆ .immortal.
pub fn leak_global(val: i32) -> *i32 {
    let b = Box.new(val);
    b.into_raw()
}

-- Rejected (E7306): local arena's alloc view cannot escape the function.
pub fn leak_local_arena(val: i32) -> *i32 {
    let arena = ArenaAllocator.new(1024);
    let b = Box.new(val, .allocator = arena.ref);
    b.into_raw() -- Return type has &arena dependency; arena is dropped on exit -> E7306
}
```

### 10. Higher-Order Callback Reachability Projection (`'call_view`)

```flurry
pub fn map_optional(opt: ?T, f: fn(T) -> U) -> &(opt match {
    value? => f(value)'call_view,
    null => empty_view(),
}) ?U
where T, U
{
    opt match {
        value? => f(value),
        null => null,
    }
}
```

Here `map_optional` neither drops the callback's return reachability nor forces a conservative `.external` upper bound. If `f` returns a `str` borrowed from a `String` captured by `f` or passed via `value`, the caller receives the exact `'call_view` dependency; if `opt` is statically known to be `null`, the branch simplifies to `empty_view()`.

### 11. Split Handles and Shared-Heap Escape Prevention (DR-0011)

```flurry
-- Shared-channel send requires payload reachability to outlive the sender's call frame.
pub fn send_static(tx: *MpscSender<T>, payload: T)
where T, requires:roots reach_static(payload)
{
    -- Transfers payload into the shared control block
}

-- Rejected: local_view depends on local_buf.buffer() (.local / local lifetime), violating reach_static.
fn smuggle_local_view(tx: *MpscSender<str>) {
    let local_buf = "ephemeral".to_string();
    let local_view = local_buf.as_str();
    send_static(tx, local_view); -- Rejected: local_view'reach is not ⊆ .immortal
}
```

Without the `reach_static(payload)` requirement, a by-value split handle such as `MpscSender<str>` could deposit `local_view` into the shared heap control block while its sibling `MpscReceiver<str>` outlives `local_buf`. Expressing the constraint directly via `reach_static` (`sub_view(payload'reach, .immortal)`) handles both channel endpoints and shared interior-mutable containers uniformly under HO-DOSL.

### Summary of Reachability Diagnostics

| Diagnostic | Trigger Condition | Typical Fix |
|---|---|---|
| `E7302` | Use of a view or pointer whose target `MemoryView` generation was invalidated by `kill` (reallocation, free, or scope exit) or `LayoutStable` overwrite | Re-acquire the view after mutation, or avoid mutating/reallocating the backing storage while the view is live |
| `E7304` | Public or dispatch interface (`pub fn`, `case def`, `trait`) returns a view dependent on input storage without declaring `&...` in its signature | Add the suggested `&arg` or `&self.buffer()` reachability qualifier to the return type |
| `E7306` | Raw pointer or allocator-dependent resource escapes the scope of its runtime-dependent local allocator (`quote .allocator`) | Keep the pointer within the allocator's scope, or allocate with an allocator whose lifetime covers the return scope |

## Key Differences from Rust, Zig, C, and C++

- **Rust**: Rust's lifetime parameters (`'a`) and borrow-checking rules serve the corresponding role of constraining reference validity against resource origins. Flurry replaces abstract lifetime parameters with concrete specification-layer `MemoryView` regions (resolved through `AsCell`) and separates content modification, structural overwrite, target termination, and preservation relations across two explicit graphs ($G_R$ and $G_D$). See [Rust Pointer Types](https://doc.rust-lang.org/reference/types/pointer.html).
- **C and C++**: Owners, handles, and API conventions can document resource provenance in C/C++, but raw pointer types carry no compiler-enforced proof obligations across call or scope boundaries.
- **Zig**: Zig similarly encourages explicit allocator passing and structured ownership conventions, while Flurry elevates region reachability (`&r T` and `quote .allocator`) into checked cross-boundary validity contracts verified statically at compile time.

## Runtime Implementation Guide

Static reachability analysis does **not** require every runtime pointer to carry a dependency table or shadow metadata. Validated pointers lower to plain machine addresses (or fat slice/trait descriptors where the type itself carries length/vtable metadata).

When a dependency cannot be discharged statically and must be checked dynamically, the runtime check follows the concrete protocol of that abstraction—such as generation counters on arena handles, dynamic borrow leases, or explicit container state checks:

- A dynamic check publishes **only** the fact it actually verified.
- Observing once that a raw address equals an earlier numeric address is never sufficient to prove that the object's generation (`GenId`) did not change, nor does it prevent concurrent termination immediately afterward.

## Compiler Implementation Guide

The compiler maintains two separate graphs—the **Resource Graph** $G_R$ and the **Dependency Graph** $G_D$—alongside an independent **Fact Base** $\mathcal{F}$:

- **View identity**: Each view is identified by a grounded triple `(InstanceId/AllocId, GenId, Path/Interval)` or an abstract symbolic `ViewTerm`, annotated with cardinality (`Singleton | Summary`) and diagnostic `provenance`. Content facts live in $\mathcal{F}$ indexed by content version and are **never** folded into view identity.
- **Transfer rules**:
  1. **Address-of (`place.ref`)**: Adds an edge in $G_D$ to the target's current `MemoryView` and `GenId` (`Alive` for ordinary slots; `LayoutStable` for destructured `enum` payloads).
  2. **Copy**: Propagates outgoing dependency edges directly from source to destination without introducing a dependency on the intermediate slot and without duplicating `owns` edges in $G_R$.
  3. **Move**: Migrates `owns` edges in $G_R$ and dependency edges in $G_D$ to the destination, marks the source slot `MovedOut`, and does **not** `kill` the underlying heap allocation.
  4. **Write**: Performs a strong update on `Singleton` exact targets and a weak update (union) on `Summary` or aliased targets; consults the reverse dependency index to invalidate overlapping content facts in $\mathcal{F}$ and any affected `LayoutStable` edges in $G_D$.
  5. **Kill**: Terminates the target resource node and its `contains` subtree in $G_R$, invalidates all incoming edges in $G_D$ pointing to those nodes, and never walks $G_D$ to perform recursive destruction.
  6. **Scope exit**: Executes `Drop` in reverse declaration order for all remaining local resources in $G_R$, then verifies that every dependency edge in $G_D$ reachable from return values, external writes, and escaping closures still targets an `Alive` (and, where required, `LayoutStable`) node.
- **Indexing and loop abstraction**:
  - The compiler maintains a reverse dependency index keyed by top-level resource node so writes invalidate affected facts and `LayoutStable` edges without scanning all live values.
  - Loop allocations use **1-step recency abstraction** (modeling the current iteration's fresh allocation as `Singleton` and collapsing prior iterations into a `Summary` node). Whenever summarization loses precision, the verifier retains conservative upper bounds and concrete residual obligations, never manufacturing false validity by merging distinct allocations.
