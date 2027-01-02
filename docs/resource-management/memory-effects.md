# Memory Effects

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/resource-management/memory-effects.md)

## Overview

A single function call might modify one local counter, mutate a shared field, clear the initialized elements of a vector, or deallocate and replace an entire heap buffer. To reason safely about subsequent reads, writes, aliasing, and cleanup without inspecting every callee body, callers need a precise, modular description of what storage a call can affect and which views remain valid afterward.

**Memory effects** describe those observable state transitions over memory locations and resource lifetimes. Preconditions (`requires`), postconditions (`ensures`), and reachability annotations (`&view T`) complement effect footprints by stating the logical value relationships and validity facts that hold before and after a call. Crucially, declaring a `write` effect states an upper bound on what a function *may* do—it never by itself grants permission to perform an arbitrary write without satisfying mutability, alignment, liveness, and initialization requirements.

## Syntax

Memory effect clauses, conditional outcomes, specification functions, and verification predicates follow these syntactic forms (`expr`, `parameter`, `clauses`, and `block` follow the [global grammar](../grammar/syntax)):

```text
outcome_clause -> outcomes outcome_expr
outcome_expr -> outcome_case (',' outcome_case)* ','? | expr
outcome_case -> case (':' id)? (expr | else) '=>' expr
spec_function -> spec fn id(parameter*) (-> expr)? clauses? (block | '=' expr)
requires_clause -> requires (':' id)? expr
ensures_clause -> ensures (':' id)? expr
```

### Uniform `spec fn` Representation and Higher-Order Projections

Atomic memory effects and composite effect combinators are expressed uniformly through **`spec fn`** declarations rather than a separate `predicate` syntactic category:

- **Region operand typing**: Region parameters have type `verification.MemoryView`. At specification call sites, arguments are adapted automatically via the [`AsCell` target-guided adaptation rule](../type/receiver-adaptation.md#5-ascell-target-guided-adaptation-for-builtinmemoryview) rather than relying on a special-case `quote id: lift Any` parameter mechanism.
- **Higher-order callback projection**: The memory effects of invoking a higher-order callback `f` with arguments `a1, ...` are projected through the uniform postfix take-view syntax `f(a1, ...)'call_outcomes`, which yields a value of type `verification.MemoryEffect`. Inside this projection, the call expression undergoes ordinary call type-checking (verifying argument types, arity, and trait bounds), but it is **never executed at runtime** and **never consumes affine arguments**.

### Diagnostic Labels (`:label`)

To provide precise, stable diagnostic attribution when a contract fails at a call site or inside a function body, verification and contract keywords accept an optional `:label` suffix:

| Keyword | Example with Label | Diagnostic Role |
|---|---|---|
| `case` | `case:need_realloc else => ...` | Identifies which conditional `outcomes` branch was selected or violated |
| `requires` | `requires:in_bounds index < self.length()` | Names the specific entry obligation that failed to prove at a call site |
| `ensures` | `ensures:preserved self.capacity() >= self.capacity()'old` | Identifies the specific exit guarantee that failed to prove on a return path |
| `asserts` | `asserts:non_empty count > 0` | Identifies a static assertion obligation inside a function body |
| `assumes` | `assumes:valid_range value <= 252` | Identifies a checked assumption or runtime guard site |
| `invariant` | `invariant:cursor_bound i <= limit` | Names a loop invariant obligation |
| `decreases` | `decreases:remaining limit - i` | Names a termination measure obligation |

## Ghost Fields in Resource Specifications

Per **DR-0009**, access capabilities on pointers and slices are modeled as logical facts attached to values rather than as separate pointer type constructors:

- **`p.ghost.mutability`** states the current access permission carried by the view (initially `.writable` or `.read_only`).
- **`p.ghost.alignment`** (available on pointers) states the guaranteed lower bound on the address alignment in bytes (a positive power of two).

These ghost facts exist solely in the verification layer: they **do not** participate in nominal or structural type identity, memory layout, or calling-convention ABI. In particular, whether a pointer binding itself can be rebound (`let p` versus `var p`) is completely orthogonal to whether the target referenced through `p` may be mutated (`p.ghost.mutability`).

```flurry
fn set_value(p: *i32, value: i32)
where requires:access p.ghost.mutability == .writable and p.ghost.alignment >= 4
{
    p.* = value;
}
```

In this example, `p` is a `let`-like non-rebindable parameter binding, yet `p.* = value` is legal because the precondition establishes both `.writable` mutability and at least 4-byte alignment on the target view. Conversely, passing a pointer whose ghost mutability is only `.read_only` (such as a pointer derived from an immutable `static`) is statically rejected at the call site:

```flurry
static LIMIT: i32 = 100;

-- Rejected: `LIMIT.ref` carries `.read_only` mutability, violating `requires:access`.
fn invalid_mutation() {
    set_value(LIMIT.ref, 200);
}
```

### The Discrete Capability Lattice (`CapFact`)

Within HO-DOSL (the formal foundation of `safe`-tier verification on Normalized IR), `ghost.mutability` and `ghost.alignment` are unified as elements of a discrete capability lattice `CapFact(ViewTerm, CapKind)`:

| Capability Dimension | Ordering Relation | Meaning |
|---|---|---|
| **Mutability** | `Writable ⊑ ReadOnly` | A writable capability entails read-only access; a read-only capability cannot be upgraded to writable |
| **Alignment** | `Align(M) ⊑ Align(N)` whenever $M \ge N$ (both positive powers of two) | A stricter alignment guarantee (e.g., 8 bytes) entails every weaker power-of-two alignment (e.g., 4, 2, 1 bytes) |

Importantly, `safe`-tier NIR verification does **not** introduce fractional permission arithmetic. This preserves Flurry's sequential mutable aliasing model for `*T` pointers—multiple live `*T` pointers can alias the same mutable storage while contracts and memory effects track accesses and invalidation explicitly. (Fractional permissions belong to the separate `verified` tier on Instantiated IR.)

### Inheritance, Start-Address Semantics, and Propagation Rules

Capability facts obey strict structural and control-flow rules:

1. **Mutability inherits downward along view containment**: If `sub_view(a, b)` holds, then mutability capabilities on `b` propagate downward to `a`. Thus, a `.writable` view of a struct or slice grants `.writable` access to its contained fields or sub-slices, while a `.read_only` outer view propagates `.read_only` restrictions downward.
2. **Alignment applies strictly to the starting address**: Containment `sub_view(a, b)` alone **never** proves that `a` shares `b`'s alignment lower bound (for example, a byte slice starting at offset 1 inside an 8-byte-aligned buffer is only 1-byte aligned). Proving an alignment lower bound on `a` requires proving either that `a` and `b` share the same starting address or that the byte offset from `b` satisfies the required alignment divisor.
3. **Contract boundary discipline**: Function signatures record capability requirements in `requires` clauses. Every call site must discharge each requirement individually; the function body may then assume those facts as entry premises.
4. **Read-only prohibition**: A `.read_only` premise statically forbids writing through, moving out of, or killing the corresponding resource.
5. **Footprint and permission orthogonality**: Access footprints (`read`, `write`, `kill`) and access capabilities (`ghost.mutability`, `ghost.alignment`) are checked separately. Declaring `outcomes write(p)` does not grant `.writable` capability, and holding `.writable` capability does not allow a function whose declared `outcomes` is `read(p)` to perform a write.

### Capability Origins and Current Boundaries

Capability evidence enters the analysis from concrete storage origins and degrades conservatively when evidence is absent:

| Source of Pointer / View | Mutability Evidence | Alignment Evidence |
|---|---|---|
| **Direct address of local slot** (`x.ref`) | Determined by the target slot's mutability rules | Full slot alignment taken from the compilation target's data layout |
| **Immutable `static`** (`S.ref`) | `.read_only` | Static symbol layout alignment |
| **Pointer copy / alias** (`let q = p`) | Inherits from source origin | Inherits from source origin |
| **Control-flow join** (`if c { p } else { q }`) | Intersection (only capabilities satisfied by **every** possible incoming origin survive) | Minimum guaranteed alignment across all incoming origins |
| **Indirect load from pointer slot** (`slot.*` where `slot: **T`) | **Not** inherited from the slot storing the pointer; must come from tracked origin evidence or explicit preconditions | **Not** inherited from the slot storing the pointer |
| **Missing origin evidence** | Unknown (call site cannot assume `.writable`) | Unknown (call site cannot assume alignment beyond target minimum) |

The following examples illustrate the three most important capability boundaries:

```flurry
static READ_ONLY_VAL: i32 = 10;

-- Control-flow join: one branch is `.writable`, the other is `.read_only`.
-- After the `if`, `chosen.ghost.mutability` degrades to `.read_only`.
fn join_degrades_mutability(flag: bool) -> i32 {
    let local: i32 = 20;
    let chosen: *i32 = if flag { local.ref } else { READ_ONLY_VAL.ref };
    -- Valid: `.read_only` permits reading.
    chosen.*
}

-- Rejected: attempting to pass `chosen` to `set_value` after the join fails
-- because `chosen.ghost.mutability` is not provably `.writable` on all paths.
fn join_write_rejected(flag: bool) {
    let local: i32 = 20;
    let chosen: *i32 = if flag { local.ref } else { READ_ONLY_VAL.ref };
    set_value(chosen, 30);
}
```

Similarly, mutability of a pointer-holding slot never implies mutability of the loaded inner pointer, and view inclusion never transfers starting-address alignment by itself:

```flurry
-- Rejected: `slot` itself is a writable `**i32` slot, yet loading `slot.*`
-- does not inherit `.writable` or alignment >= 4 without explicit evidence on `slot.*`.
fn indirect_load_no_inherited_cap(slot: **i32)
where requires:slot_cap slot.ghost.mutability == .writable
{
    let inner: *i32 = slot.*;
    set_value(inner, 99);
}

-- Valid: explicitly requiring capabilities on the loaded target `slot.*`.
fn indirect_load_with_cap(slot: **i32)
where requires:inner_cap slot.*.ghost.mutability == .writable and slot.*.ghost.alignment >= 4
{
    let inner: *i32 = slot.*;
    set_value(inner, 99);
}
```

| Lattice Operation | Input Facts | Resulting Fact in `CapFact` |
|---|---|---|
| **Sub-view projection** (`sub_view(a, b)`) | `b: Writable`, `b: Align(8)` | `a: Writable` (inherited); `a`'s alignment requires address/offset proof |
| **Control-flow join** (`branch1 ⊔ branch2`) | `Writable` and `ReadOnly` | `ReadOnly` (intersection of permitted capabilities) |
| **Control-flow join** (`branch1 ⊔ branch2`) | `Align(8)` and `Align(4)` | `Align(4)` (weaker power-of-two lower bound) |
| **Slot-to-pointee load** (`slot.*`) | `slot: Writable, Align(8)` | No capability inherited onto `slot.*` automatically |

Fine-grained alignment inference across arbitrary struct field offsets and user-defined ghost field declarations remain pending integration into the verification pipeline.

## Formal Definition

### Atomic Effects and `spec fn` Abstraction

Flurry defines six atomic memory effects. All six are provided by the `verification` builtin package (automatically exported via `verification.prelude`) as `spec fn` constructors returning `verification.MemoryEffect`. Common effect combinators—such as `modify` and variadic forms `read(a, b)` or `write(a, b)`—are ordinary `spec fn` definitions built on top of the centralized `.mem_*'builtin` bindings in `verification.bindings`:

```flurry
pub spec fn read(...views: MemoryView) -> MemoryEffect { mem_read(views) }
pub spec fn write(...views: MemoryView) -> MemoryEffect { mem_write(views) }
pub spec fn kill(...views: MemoryView) -> MemoryEffect { mem_kill(views) }
pub spec fn move(...views: MemoryView) -> MemoryEffect { mem_move(views) }
pub spec fn connect(holder: MemoryView, target: MemoryView) -> MemoryEffect { mem_connect(holder, target) }
pub spec fn system() -> MemoryEffect { mem_system() }

pub spec fn modify(...views: MemoryView) -> MemoryEffect { read(views) and write(views) }
```

Three foundational rules govern all `spec fn` effect expressions:

1. **Pure specification-layer semantics**: Every `spec fn` lives strictly in the specification layer. Calling `read(v)`, `write(v)`, or `modify(v)` constructs a formal specification term describing program behavior; it never performs a runtime memory operation and is never constrained by affine resource consumption.
2. **Coarse-grained origin roots**: Coarse memory regions—`.constant`, `.global`, `.immortal`, `.heap`, `.local`, `.tls`, and `.external`—are valid `verification.MemoryView` upper bounds that pass directly into the same `spec fn` interface. Their hierarchy satisfies `.constant ⊆ .immortal` and `.global ⊆ .immortal`:

| Coarse Root | Scope Represented | Containment Relation | Typical Use in Contracts |
|---|---|---|---|
| `.constant` | Immutable compile-time constants and `.rodata` data | `.constant ⊆ .immortal` | Constant lookup tables (surface `read(.constant)` may be omitted when imposing no validity burden) |
| `.global` | Static global storage (`static` / `static var`) | `.global ⊆ .immortal` | Global synchronization primitives or static state |
| `.immortal` | Storage guaranteed to live for the entire process lifetime | Upper bound of `.constant` and `.global` | Views that never dangle for the duration of the program |
| `.heap` | Dynamically allocated memory managed by allocators | Distinct from `.local` | Coarse upper bound for general heap operations |
| `.local` | Current stack frame / local storage roots | Never permitted to escape to `.global`, `.immortal`, or `.external` | Local-only accesses hidden at boundary summary publication |
| `.tls` | Thread-local storage | Bound to the current OS thread | Thread-local state access footprints |
| `.external` | Unspecified external or caller-opaque storage | Conservative upper bound for external state | Escaping publication sinks (e.g., external queues or FFI sinks) |

3. **Explicit `AsCell` adaptation without silent fallback**: Every expression supplied where a `verification.MemoryView` is expected is adapted via the single-step shallowest `AsCell` rule. If the expression's shallowest type does not implement `AsCell`, the programmer must explicitly write `e'cell`, `e'reach`, or invoke a named `spec fn` view; the compiler never defaults silently to `'cell`.

### Six Effects Over the Two Graphs

Memory effects in Flurry are not an unstructured bag of tags. They are precise state-transition operators acting over two coupled graphs maintained by the verification engine:

- **The Resource Graph ($G_R$)** models physical storage and allocation instances: their lifecycle state (`Alive` or `Dead`), hierarchical containment (`contains`, e.g., a heap buffer contains its element range, a struct contains its fields), ownership and cleanup obligations (`owns`), and per-slot initialization state.
- **The Dependency Graph ($G_D$)** models validity edges from holders (pointers, slice views, closures, or aggregate values) to their target `MemoryView`s. Edges distinguish between **liveness dependencies** (`Alive`: the target allocation/slot must remain live) and **layout-stability dependencies** (`LayoutStable`: the enclosing variant/structural layout must additionally not be overwritten).

| Effect | Primary Graph(s) Affected | Semantic Action | Guarantees Explicitly *Not* Provided |
|---|---|---|---|
| `read` | Queries $G_R$ and $G_D$ | Checks dependency preconditions, storage liveness, and slot initialization; records read footprint | Declaring `read` does not waive liveness, initialization, capability, or type-validity checks |
| `write` | $G_R$ state + $G_D$ facts | Modifies the specified region and invalidates stale content facts on overlapping views; overwriting an outer `enum`/variant slot additionally invalidates `LayoutStable` views pointing into its inner payload | Does not automatically `kill` an ordinary live scalar slot and does not automatically deallocate an object |
| `kill` | **$G_R$** (triggers invalidation in $G_D$) | Terminates the current generation of the specified resource node and its entire `contains` subtree; every edge in $G_D$ targeting them becomes invalid | Does not recursively traverse $G_D$ to destruct objects that merely hold pointers to the killed resource |
| `connect` | **$G_D$** | Creates or propagates dependency edges from `holder` to the target `MemoryView` | Does not transfer `owns` ownership of the source and cannot revive an already-dead source |
| `move` | **$G_R$** (and migrates $G_D$ edges) | Transfers `owns` responsibility and external dependencies carried by the moved value; marks the source slot as moved-out | Does not automatically `kill` owned backing heap allocations |
| `system` | External observable boundary | Marks externally observable effects (such as I/O, OS calls, or synchronization events) | Does not substitute for accurate `read`/`write`/`kill` footprints or escape contracts |

#### First-Class `quote` Dependency Roots and Trait Default-Bound Soundness

Two additional soundness invariants govern memory effects across runtime-dependent implementations and trait boundaries:

1. **Runtime-dependent `quote` parameters (`.impl_quote`) are first-class roots**: Any `quote` parameter bound on an `impl` block (for example, `impl Handle<target> where quote target: *Vec<u64>`) participates in `read`, `write`, `kill`, `connect`, cross-root alias invalidation, and local reachability (`check_local`) verification on completely equal footing with explicit function parameters (`.param`) and closure environment parameters (`.env_param`). Omitting `outcomes` on a `pub fn` method inside a `quote`-parameterized `impl` never grants permission to `kill` or alias `target.buffer()`.
2. **Conservative trait `default_bound`**: When a `trait` method omits an explicit `outcomes` clause, its default contract bound strictly **forbids** `kill`ing any parameter or `quote`-bound buffer and **forbids** bypassing indirect `connect` (`indirect > 0`) or global/TLS write checks during trait conformance (`conformance.check_bounds`). Any `impl` that kills a parameter or `quote` target buffer must conform to an explicit `outcomes` declaration on the `trait` method so that both generic (`G :- Trait`) and dynamic (`*dyn Trait`) callers verify modularly without UAF.

#### Precision Rules for `connect`

Because `connect(source, dst)` expresses how dependency edges propagate through pointers, struct fields, and by-value parameters, Flurry specifies three distinct source forms precisely:

1. **Indirect pointer source (`src: **T`, `connect(src.*, dst)`)**:
   - The destination `dst` inherits the external dependencies carried by the `*T` value loaded from `src.*`.
   - The local slot holding that `*T` pointer may safely leave scope before `dst` does, provided the underlying storage pointed to by that `*T` remains alive for all uses of `dst`.
   - This contract **forbids** the callee from storing the address of `src` itself into `dst`.
2. **Aggregate field pointer source (`connect(src.item.*, dst)`)**:
   - When `src` points to an aggregate whose `item` field holds a pointer, `connect(src.item.*, dst)` describes the dependencies carried by the pointer read from `src.item`.
   - A caller can place a pointer to an input buffer inside a temporary local aggregate and hand it to `dst` through `item`; once the local aggregate leaves scope, `dst` remains bound only to the input buffer's lifetime.
   - However, if `item` holds the address of another local variable, passing it into longer-lived external storage `dst` still constitutes an illegal escape and is rejected.
   - This declaration **forbids** the callee from writing either the address of the `item` field slot itself or a pointer read from a different sibling field into `dst`.
3. **By-value parameter slot source (`connect(p'cell, dst)`)**:
   - When the source of `connect` is the parameter slot `p'cell` itself, `dst` inherits the external dependencies carried inside the incoming argument value.
   - At the call site, those dependency edges are propagated from the caller's actual argument value, while the address of the parameter slot `p` remains strictly local to the call frame.
   - Consequently, pushing a pure integer into an external queue introduces no stack dependency, whereas pushing a struct containing a pointer to a caller's local variable is still rejected as an illegal escape to `.external`.
   - This value-dependency interpretation applies **exclusively** to the source position of `connect`. In `read(p'cell)` and `write(p'cell)`, `p'cell` continues to refer strictly to the parameter slot itself.

The following examples contrast all three `connect` source forms and their exact escape boundaries:

```flurry
struct PtrEnvelope {
    item: *u8,
}

-- Form 1: Indirect pointer source (`src: **u8`)
-- `dst` inherits the dependencies of `src.*`, NOT the address of `src` itself.
pub fn forward_ptr(src: **u8, dst: **u8)
where outcomes read(src) and write(dst) and connect(src.*, dst)
{
    dst.* = src.*;
}

-- Form 2: Aggregate field pointer source (`src.item.*`)
-- `dst` inherits the dependencies of the pointer stored in `src.item`.
pub fn extract_envelope(src: *PtrEnvelope, dst: **u8)
where outcomes read(src.item) and write(dst) and connect(src.item.*, dst)
{
    dst.* = src.item.*;
}

-- Valid: the local `envelope` slot ends before `out` is used,
-- yet `buf` outlives `out`, so `connect(src.item.*, dst)` succeeds.
fn valid_envelope_transfer(buf: *u8) -> *u8 {
    var out: *u8 = buf;
    do {
        let envelope = PtrEnvelope { item: buf };
        extract_envelope(envelope.ref, out.ref);
    }
    out
}

-- Rejected: `local_byte` lives only inside the inner block; storing its address
-- inside `envelope.item` and connecting `envelope.item.*` into outer `out` escapes.
fn rejected_envelope_escape(fallback: *u8) -> *u8 {
    var out: *u8 = fallback;
    do {
        let local_byte: u8 = 7;
        let envelope = PtrEnvelope { item: local_byte.ref };
        extract_envelope(envelope.ref, out.ref);
    }
    out
}

-- Form 3: By-value parameter slot source (`connect(item'cell, .external)`)
pub fn publish_external(item: T)
where
    T,
    outcomes write(.external) and connect(item'cell, .external)
{ ... }

fn valid_publish_scalar() {
    let count: u32 = 42;
    -- Valid: `count` carries no external or local pointer dependencies.
    publish_external(count);
}

-- Rejected: `env` carries a pointer to `local_byte`, which cannot connect to `.external`.
fn rejected_publish_local_ptr() {
    let local_byte: u8 = 9;
    let env = PtrEnvelope { item: local_byte.ref };
    publish_external(env);
}
```

For split-by-value handles and shared heap containers—such as `Mpsc*`, `Oneshot*`, `Rc<Mutex<T>>`, and `Arc<Mutex<T>>` (**DR-0011**)—their shared-write entry points, external escape contracts, and non-local view constraints are governed uniformly under HO-DOSL (see [HO-DOSL NIR Verification Proposal](../proposal/0012-ho-dosl-nir-verification.md)).

### Allocator Bulk Reset and Implicit `quote .allocator` View Dependencies (DR-0012 B1)

Allocator-parametric containers carrying a runtime-dependent allocator parameter (`quote .allocator: lift *A`), including `Box`, `Vec`, `String`, and `HashMap`, carry an implicit dependency edge from their heap resource node to the corresponding allocator's state view `allocator.alloc_state_view()`.

Under the target HO-DOSL semantics:

- Bulk reset operations (`reset`, `reset_retain`, `rewind`) on arena-style and pooled allocators—specifically `ArenaAllocator`, `PoolAllocator`, `FixedBufferAllocator`, `ScratchAllocator`, and `CursorAllocator`—declare `outcomes kill(self.alloc_state_view())`.
- Calling a bulk reset while any container or pending `Drop` depending on that allocator is still active is **statically rejected**, because killing `alloc_state_view()` invalidates the live dependency edges of those containers.
- Calling a bulk reset after all dependent containers have exited scope or completed cleanup is **statically accepted** as safe.

```flurry
-- Target HO-DOSL contract shape for bulk arena reset:
-- pub fn reset(*self)
-- where outcomes modify(self) and kill(self.alloc_state_view())

-- Valid under target HO-DOSL: `items` exits scope and drops before `arena.reset()`.
fn valid_arena_phase()
where quote arena: lift *std.mem.ArenaAllocator
{
    do {
        var items = std.collections.Vec<u32, .A = std.mem.ArenaAllocator, .allocator = arena>.new();
        items.push(10);
        items.push(20);
    }
    -- All containers depending on `arena.alloc_state_view()` have already retired.
    -- arena.reset();
}

-- Rejected under target HO-DOSL: `items` is still alive (and has a pending Drop / future use)
-- when `arena.reset()` issues `kill(arena.alloc_state_view())`.
fn rejected_arena_reset_while_live() -> u32
where quote arena: lift *std.mem.ArenaAllocator
{
    var items = std.collections.Vec<u32, .A = std.mem.ArenaAllocator, .allocator = arena>.new();
    items.push(10);
    -- arena.reset();  -- kills `arena.alloc_state_view()` while `items` depends on it
    items.length()
}
```

**Transitional safety boundary**: Until `fcu_verify` and `library/std/mem/` complete full HO-DOSL allocator-view contract wiring, bulk `reset`, `reset_retain`, and `rewind` methods remain gated as `unsafe fn` so that soundness is never weakened in the interim.

### Reachability (`'reach`), Callback (`'call_outcomes`), and Cleanup (`'drop_outcomes`) Projections

Generic and higher-order APIs cannot hardcode concrete regions or assume conservative worst-case effects without losing precision. Flurry provides three specification projections to preserve exactness polymorphically:

#### 1. Value Reachability Projection (`value'reach`)

The postfix take-view `value'reach` has type `verification.MemoryView` and denotes the union of all external dependencies already carried by `value`:

- It **excludes** the storage slot holding `value` itself and never fabricates a borrow of `value`'s own stack location.
- Scalars and pure values proven to carry no external dependencies simplify automatically to `empty_view()`.
- Opaque generic parameters, pointers of unknown origin, and unannotated callbacks remain as an abstract `Reach(value)` term—they are **never** silently collapsed to the empty view.

Common specification forms using `'reach`:

| Specification Form | Meaning |
|---|---|
| `p'reach` | For a pointer `p`, the memory region pointed to by `p` |
| `p.*'reach` | External dependencies carried by the value loaded from `p.*` |
| `read(x'reach)` / `write(x'reach)` | Declares read or write access over the external regions reachable through `x` |
| `requires separated(x'reach, dst)` | Requires all external regions reachable from `x` to be disjoint from `dst` |
| `requires sub_view(x'reach, bound'reach)` | Requires `x`'s external dependencies to be contained within `bound`'s reachability bound |
| `-> &x'reach T` | Allows the returned value of type `T` to inherit the external dependencies carried by `x` |

Declaring any of the forms above describes dependency or footprint bounds only; it never grants move, deallocation, or escape permission by itself.

#### 2. Higher-Order Callback Projections (`'call_outcomes` and `'call_view`)

Higher-order functions forward the true memory effects and return reachability of callback parameters via `f(a1, ...)'call_outcomes` and `f(a1, ...)'call_view`, preventing higher-order helpers from degrading to conservative `.heap`, `.external`, or `system()` upper bounds.

For example, `OptionalOps.map` specifies its exact branch-dependent effect footprint as:

```flurry
outcomes self match {
    value? => f(value)'call_outcomes,
    null => f'drop_outcomes,
}
```

#### 3. Cleanup Effect Projection (`value'drop_outcomes`)

The projection `value'drop_outcomes` has type `verification.MemoryEffect` and represents the exact memory effects required to drop `value`:

- Evaluating `value'drop_outcomes` is purely static: it never moves, invokes, or destructs `value`.
- Types requiring no cleanup project to the empty effect.
- Types with a known `Drop` implementation project to that implementation's actual effect contract.
- Generic values and closures instantiate `value'drop_outcomes` at substitution time using the concrete type and captured environment.
- Unknown destructor behavior can **never** be used to infer purity.

In the `OptionalOps.map` example above, on the `null` branch the closure `f` is never called, yet exiting the function still drops `f` and its captured environment—hence `f'drop_outcomes`. If the same branch also drops a fallback default value, the effects are combined with `and` (e.g., `f'drop_outcomes and default_val'drop_outcomes`). Each projection covers strictly the cleanup of that operand on that specific branch: it never permits extra `system()` calls and never allows using permissions declared in one branch to justify operations in another branch.

```flurry
-- Combining `'reach`, `'call_outcomes`, `'call_view`, and `'drop_outcomes` on a higher-order helper:
pub fn map_or_else(
    input: ?T,
    on_some: %c fn(T) -> R,
    on_null: %d fn() -> R,
) -> &(input match {
    value? => on_some(value)'call_view,
    null => on_null()'call_view,
}) R
where
    T,
    R,
    c: Type.vars.Closure,
    d: Type.vars.Closure,
    outcomes input match {
        value? => on_some(value)'call_outcomes and on_null'drop_outcomes,
        null => on_null()'call_outcomes and on_some'drop_outcomes,
    }
{
    input match {
        value? => on_some(value),
        null => on_null(),
    }
}
```

Notice the exact symmetry: whichever callback runs contributes its `'call_outcomes`, while the *unused* callback still contributes its `'drop_outcomes` because it is owned by `map_or_else` and dropped when `map_or_else` exits. When callers pass pure, non-dropping closures, both projections simplify cleanly to the empty effect; when either closure captures a resource whose `Drop` performs I/O or writes memory, those effects appear accurately in the caller's summary without polluting unrelated branches.

### Three Classic Confusions Eliminated by the Two-Graph Model

Explicitly separating $G_R$ (resource generations, containment, and ownership) from $G_D$ (liveness and layout-stability edges) directly resolves three common sources of confusion in systems programming:

1. **Moving a container versus reallocating its buffer**:
   - `let v2 = v1` executes a `move` in $G_R$: ownership (`owns`) transfers from `v1` to `v2` without issuing `kill` on the heap allocation node. Views pointing into the heap buffer remain valid.
   - A reallocating `v1.push(...)` issues `kill(old_buffer)` in $G_R$ and creates a fresh allocation node for the new generation. Views bound to the old generation node are immediately invalidated, while views obtained after the push bind to the new generation node.
2. **Releasing an allocation versus clearing elements**:
   - A reallocating `Vec.push` issues `kill(self.buffer())`, terminating the entire heap allocation node and its `contains` subtree.
   - `Vec.clear` issues `kill(self.sub_view(0, self.length()))`, terminating only the initialized element values while keeping the heap allocation node itself alive for reuse.
3. **Overwriting an `enum` versus overwriting a scalar**:
   - Overwriting an entire enum variable (`v = NewVariant(...)`) issues `write(v'cell)` regardless of whether the new value happens to carry the same variant tag or a different one. This invalidates all `LayoutStable` pointers previously destructured from `v`'s inner payload.
   - Overwriting an ordinary scalar (`x = 99`) issues `write(x'cell)` without killing `x`'s storage slot; existing `*i32` pointers to `x` remain live and read the new value `99`.

```flurry
-- Confusion 1: Container move preserves heap buffer; reallocating push kills old buffer.
fn move_vs_realloc() {
    var s1 = "hello".to_string();
    let slice = s1.as_str();
    let s2 = s1;
    -- Valid: `move` transferred `owns` to `s2` without killing the heap buffer.
    println("{}", slice);
    -- `s2` drops after `println`, releasing the buffer safely.
}

-- Confusion 3: Scalar overwrite keeps `*i32` valid; enum overwrite invalidates payload pointer.
enum TagVal {
    num(i32),
    flag(bool),
}

fn scalar_vs_enum_overwrite() {
    var x: i32 = 10;
    let px: *i32 = x.ref;
    x = 99;
    -- Valid: `write(x'cell)` on scalar `i32` does not kill `x`; `px.*` reads `99`.
    println("{}", px.*);
}

-- Rejected: overwriting `v` invalidates `LayoutStable` payload pointer `inner`,
-- even when the new value happens to use the same `num` variant.
fn rejected_enum_payload_after_overwrite() {
    var v = TagVal.num(1);
    let inner: ?*i32 = v.ref match {
        .num(p) => p,
        .flag(_) => null,
    };
    v = TagVal.num(2);
    if inner is p? do {
        println("{}", p.*);
    }
}
```

| Operation | Action on $G_R$ | Action on $G_D$ | Effect on Existing Views |
|---|---|---|---|
| `let v2 = v1` (move container) | Transfers `owns` from `v1` to `v2`; marks `v1` moved-out | Migrates carried external dependencies; heap buffer stays `Alive` | Views into heap buffer remain valid; views of `v1'cell` become invalid |
| `v.push(x)` (reallocating) | `kill(old_buffer)` + fresh allocation node `new_buffer` | All edges targeting `old_buffer` become dead | Pre-push buffer/element views invalidated; post-push views bind to `new_buffer` |
| `v.clear()` | `kill(sub_view(0, len))`; `buffer` node remains `Alive` | Edges to cleared element slots become dead | Element views invalidated; buffer allocation itself stays live |
| `x = 99` (scalar overwrite) | `write(x'cell)`; slot stays `Alive` | Invalidates stale value facts on `x`; `Alive` edges survive | `*i32` aliases remain valid and observe `99` |
| `e = TagVal.num(2)` (enum overwrite) | Drops old payload; `write(e'cell)` | Invalidates all `LayoutStable` edges into `e`'s payload | Previously extracted payload pointers become invalid regardless of new variant |

Note on constant reads: `read(.constant)` may be omitted from surface `outcomes` annotations when it imposes no additional validity burden on callers, though the underlying access must still satisfy all value and layout requirements.

### Interface Boundaries, Default Rules, and Ergonomic Signature Conventions

To balance everyday authoring ergonomics, modular separate compilation, and semantic versioning (SemVer) stability across package boundaries, Flurry enforces a strict split between inferred private summaries and signature-determined public contracts:

| Declaration Kind | When `outcomes` Is Omitted | When `outcomes` Is Explicit | When Annotated `pure fn` |
|---|---|---|---|
| **Package-private `fn` and local closures** | Compiler automatically infers the precise two-graph summary from the body and callee contracts | Verified strictly against the declared upper bound | Verified against P4 runtime purity |
| **Public `pub fn`** | **Never inferred from body**; assigned a fixed conservative signature-only upper bound | Disables conservative default; body (including implicit `Drop` and error/exit cleanup) must stay strictly within declared bound | Locks directly to P4 contract without writing an empty `outcomes` clause |
| **`case def`** | Declared once on the main declaration (or takes conservative default if omitted); all dispatch arms inherit and are checked against it | Every dispatch arm inherits and is checked against the main declaration's `outcomes` | Every dispatch arm is checked against P4 |
| **`trait` interface methods** | Follows signature-determined contract (never inferred from an implementer's body); may forward per-impl effects via associated `spec fn` | Every `impl` method must satisfy the trait's declared upper bound | Every `impl` method must satisfy P4 |

Details of each boundary rule:

- **Conservative default upper bound at unannotated interface boundaries**: When a `pub fn`, `case def`, or `trait` method writes neither `outcomes` nor `pure`, the compiler mechanically assigns a signature-determined conservative upper bound: it permits `system()`, reading read-only view parameters, modifying `*T` pointees together with their owned resources (including possible reallocation), and treats non-`Copy` by-value parameters as `move`. The moment a signature begins declaring an explicit `outcomes` clause, this conservative default is **completely disabled**—the compiler will never silently insert omitted effects just to make an implementation pass.
- **Avoiding trait color explosion with associated `spec fn`**: Core standard-library traits such as `Clone`, `Drop`, and `Iterator` declare associated `spec fn` effect members with sensible defaults (for example, `spec fn clone_effect(*self) -> verification.MemoryEffect = modify(self);`). Concrete implementations override these associated `spec fn`s to expose their exact effects (including empty effects for pure implementations), allowing generic callers to stay polymorphic over exact implementation effects without duplicating traits into pure/impure variants.
- **Ergonomic signature shorthand**:
  - Inside `*self` method signatures, method calls such as `self.length()`, `self.buffer()`, and `self.at_view(...)` automatically dereference `self` through ordinary [receiver adaptation](../type/receiver-adaptation.md).
  - By contrast, passing `self` directly to an effect combinator like `modify(self)` stops at the shallowest `AsCell` match for `*T`, referring cleanly to the receiver descriptor cell (`self'refcell`) without cluttering signatures with repeated `self.*.` prefixes.
  - Variadic combinators (`read(a, b, c)`, `modify(a, b)`) consolidate repeated `and` conjunctions into concise lists.

```flurry
-- Example: Trait interface using an associated `spec fn` with a default effect
-- to avoid splitting traits into pure/impure variants.
pub trait Stepper {
    assoc Item: Type;

    spec fn next_effect(*self) -> verification.MemoryEffect = modify(self);

    fn next(*self) -> ?Self.Item
    where outcomes self.next_effect();
}

-- Public function with conservative signature-only default (omits `outcomes` and `pure`):
-- permits `system()` and modifying `counter` (and any owned resources if applicable).
pub fn bump_unannotated(counter: *u32) {
    counter.* += 1;
}

-- Public function with explicit `outcomes`: conservative default is disabled;
-- adding an unpermitted `println` or writing another pointer is statically rejected.
pub fn bump_exact(counter: *u32)
where outcomes modify(counter)
{
    counter.* += 1;
}

-- Public `pure fn`: locks directly to P4 without needing an empty `outcomes` clause.
pub pure fn add_one(x: u32) -> u32
where requires x < 4294967295
{
    x + 1
}
```

### Conditions and Exits

Effect clauses obey strict rules for ordering, conditional branching, and multi-exit reasoning:

1. **Conjunction is an upper bound, not an execution schedule**: Writing `read(v) and kill(v)` in an `outcomes` clause states that both effects are permitted within the call's footprint; it does **not** specify which happens first and **never** legitimizes reading `v` after `v` has been killed.
2. **Entry-snapshot conditional branches (`case:label cond => ...`)**:
   - Conditional `outcomes` cases are evaluated in written source order against the **entry state snapshot $\sigma_0$**.
   - `else` represents the logical complement of all preceding case conditions.
   - **Unproved-true is not proved-false**: When a case condition evaluates to `Unknown` at a call site, the compiler conservatively merges all non-excluded branches—taking the **union** of their effect footprints and retaining only the **intersection** of their postcondition guarantees.
3. **Per-exit verification**: Normal success returns, error exits (`!E`), and empty optional exits (`?T`) are checked separately. Whether a failed container reallocation preserves the old allocation intact is an explicit part of that operation's contract—it is never guessed from the error type name or the function's identifier.

| Condition Result Against $\sigma_0$ | Selected Branches | Resulting Effect Footprint | Resulting Postcondition Guarantee |
|---|---|---|---|
| `case_1` proved `True` | `case_1` only | `footprint(case_1)` | `ensures(case_1)` |
| `case_1` proved `False`, `case_2` proved `True` | `case_2` only | `footprint(case_2)` | `ensures(case_2)` |
| `case_1` is `Unknown`, `case_2` proved `False` | `case_1` and `else` | `footprint(case_1) ∪ footprint(else)` | `ensures(case_1) ∩ ensures(else)` |
| All prior cases `Unknown` | All branches including `else` | Union of all branch footprints | Intersection of all branch postconditions |

```flurry
-- Conditional `outcomes` evaluated against entry snapshot sigma_0:
pub fn clamp_if_high(target: *u32, limit: u32)
where outcomes
    case:in_range target.* <= limit => read(target),
    case:clamp else => modify(target),
    ensures:bounded target.* <= limit
{
    if target.* > limit {
        target.* = limit;
    }
}

-- Call site 1: `x == 5 <= 10` is proved True at entry -> only `case:in_range` (`read(target)`) applies.
fn call_proved_read_only() -> u32 {
    let x: u32 = 5;
    clamp_if_high(x.ref, 10);
    x
}

-- Call site 2: `limit` is unknown -> both `case:in_range` and `case:clamp` remain possible;
-- footprint merges to `read(target) ∪ modify(target) = modify(target)`,
-- while the shared guarantee `target.* <= limit` survives.
fn call_unknown_condition(limit: u32) -> u32 {
    var x: u32 = 50;
    clamp_if_high(x.ref, limit);
    x
}
```

### Specification Layer Membership

Program state, path conditions, the two graphs ($G_R, G_D$), view/region relations, and memory effects belong **exclusively** to the independent program verification layer. Even when written inside qualified types (`&view T`) or function `where` clauses (`where outcomes ...`, `where requires ...`), they never become type-level atomic propositions in PTC (Propositional Type Constraints).

## Common Examples

### Declaring Combined Read and Write Effects

```flurry
pub spec fn modify(target: verification.MemoryView) -> verification.MemoryEffect {
    read(target) and write(target)
}

pub fn set_if_zero(target: *i32, value: i32)
where outcomes modify(target)
{
    if target.* == 0 {
        target.* = value;
    }
}
```

Here, `target` has type `*i32`. Passing `target` to `modify(target)` adapts it via `AsCell` to `target'refcell`. `modify` permits reading and writing the pointed-to `i32` slot without implying `kill`; after the write completes on the still-live `i32` slot, any other valid pointer aliasing that slot observes the new value.

### Rejected: Explicit Upper Bound Cannot Hide an Actual Write

```flurry
-- Rejected: writing through `target.*` exceeds the declared read-only upper bound `read(target)`.
pub fn wrong_read_only(target: *i32)
where outcomes read(target)
{
    target.* = 0;
}
```

Because `wrong_read_only` explicitly declares `outcomes read(target)`, the conservative default upper bound is disabled, and the write `target.* = 0` is statically rejected.

### Reading a Pointer Representation vs. Reading Its Target

```flurry
struct PointerBox {
    pointer: *i32,

    pub fn pointer_value(*self) -> &self.pointer.* *i32
    where outcomes read(self.pointer)
    {
        self.pointer.*
    }
}

test read_pointer_slot_vs_pointee {
    let number = 6i32;
    let holder = PointerBox { pointer: number.ref }
    let pointer = holder.pointer_value();
    println("{}", pointer.*);
}
```

Inside `pointer_value`, `self` has type `*PointerBox`, so field projection `self.pointer` yields type `**i32`. Because `AsCell` stops at the shallowest pointer layer (`*T`), `read(self.pointer)` resolves to `self.pointer'refcell`—reading the field slot that *stores* the `*i32` pointer, **not** dereferencing all the way to the inner `i32`. The actual read of `number` occurs later in the caller when `pointer.*` is evaluated inside `println`.

### Conditional `outcomes` Distinguishing `Vec` Reallocation vs. Clear

```flurry
impl Vec<T, .A = A, .allocator = allocator>
where
    T,
    .A: Type = std.mem.DefaultAllocator,
    requires A :- std.mem.Allocator,
    quote .allocator: lift *A = std.mem.DefaultAllocator.default,
{
    pub fn push(*self, value: T) -> !std.mem.DecideAllocErr(allocator) void
    where outcomes
        case:within_cap self.length() < self.capacity() =>
            modify(self) and write(self.at_view(self.length())),
        case:need_realloc else =>
            modify(self) and kill(self.buffer()),
        ensures:len_inc self.length() == self.length()'old + 1
    { ... }

    pub fn clear(*self)
    where outcomes
        modify(self) and kill(self.sub_view(0, self.length())),
        ensures:empty self.length() == 0
    { ... }
}
```

Notice how each specification construct works together cleanly:

- `modify(self)` adapts `*Vec<...>` via `AsCell` to the descriptor cell itself (allowing length/pointer/capacity updates).
- `self.length()`, `self.capacity()`, `self.at_view(...)`, `self.buffer()`, and `self.sub_view(...)` use normal method receiver adaptation to invoke `spec fn` views on the `Vec`.
- When the caller can statically prove `v.length() < v.capacity()` at entry, `case:within_cap` fires: only the descriptor and the single new slot at `self.length()` are written, so existing views into elements `0..v.length()` remain valid.
- When capacity may be exceeded, `case:need_realloc` kills `self.buffer()` (invalidating old buffer views), whereas `clear` kills only `self.sub_view(0, self.length())` while preserving the backing allocation.

### Cleanup Effects Belong to Function Behavior

```flurry
struct Trace {
    id: u32,
}

impl Drop for Trace {
    fn drop(*self) {
        println("drop {}", self.id.*);
    }
}

fn quiet_body() {
    let value = Trace { id: 7 }
}
```

Although `quiet_body` contains no explicit I/O call in its surface statements, its complete behavior includes `system()` because `value` is dropped at scope exit and `Trace.drop` invokes `println`. An analysis that scanned only explicit calls while omitting elaborated cleanups would unsoundly classify `quiet_body` as free of external effects.

## Comparison with Rust, Zig, C, and C++

Mainstream systems languages do not expose a unified, six-effect two-graph contract system directly in ordinary function signatures:

| Language | Related Mechanism | Scope Difference |
|---|---|---|
| **Rust** | Shared (`&T`) and exclusive (`&mut T`) references with lifetime parameters | Encodes aliasing exclusivity and borrowing scopes in reference types, rather than separating six explicit graph effects (`read`, `write`, `kill`, `move`, `connect`, `system`) and conditional `outcomes` |
| **C** | `const` qualifiers and `restrict` pointer annotations | Expresses local non-aliasing or surface read-only intent, without general ownership transfer, generation invalidation, or multi-exit effect contracts |
| **C++** | RAII wrappers and `const`-qualified member functions | Encapsulates resource cleanup inside classes, without static effect footprints or graph-level dependency tracking across arbitrary calls |
| **Zig** | Explicit allocator parameters and `const` slice/pointer types | Makes allocation explicit at call sites, without an integrated static effect and dependency-graph verification layer |

Optimizing compiler backends also track memory read/write summaries internally—for example, [LLVM Function Attributes](https://llvm.org/docs/LangRef.html#function-attributes) such as `memory(...)`. Those attributes express backend optimization contracts over low-level IR memory, and cannot be treated as one-to-one equivalents of Flurry's source-level resource and dependency effects merely by matching names.

## Runtime Implementation Guidance

Memory effect specifications do **not** require recording a runtime audit log for every `read` or `write`. Statically verified operations execute directly with zero extra instrumentation. Conditions that genuinely depend on dynamic state are enforced through concrete runtime checks (such as checked `assumes`) or explicit runtime protocols.

Every checked call executes only after its entry preconditions are established and delivers its post-state according to the exit path actually taken. Observable `system()` actions and allocator effects may never be eliminated merely because a call has no return value or resides inside a private helper.

## Compiler Implementation Guidance

### Two-Graph Flow-Sensitive State Transfer and Summaries

The compiler performs a forward flow-sensitive analysis over each function's control-flow graph, maintaining a three-component abstract state $\Sigma = (G_R,\ G_D,\ \mathcal{F})$. Across function boundaries, the analyzer instantiates callee summaries rather than inlining or re-analyzing callee bodies:

```text
G_R (Resource Graph)   = Nodes(id, kind, gen, Singleton|Summary, Alive|Dead), contains hierarchy, owns edges, slot initialization state
G_D (Dependency Graph) = holder -> Set<(MemoryView, Alive|LayoutStable, provenance)> + reverse index by root node
F   (Fact Store)       = Path-sensitive symbolic scalar relations, interval relations, and versioned memory observations
Contract               = Entry preconditions, conditional footprint upper bounds, per-exit state relations, result dependencies, remaining responsibilities
```

The intraprocedural transfer loop proceeds in five stages:

1. **Sequential precondition checking**: At each statement in execution order, verify required liveness, initialization, capability, and contract preconditions, strictly distinguishing `True`, `False`, and `Unknown`.
2. **Coupled $G_R$ / $G_D$ state transfer**:
   - `read`: verifies target preconditions and records the read footprint.
   - `write`: drops any overwritten live old value first; performs a **strong update** on `Singleton` nodes and a **weak update** on `Summary` or potentially aliased nodes; queries the $G_D$ reverse index to invalidate overlapping content facts and any `LayoutStable` payload views when overwriting an outer variant slot.
   - `move`: transfers `owns` responsibility and carried dependency edges without killing owned backing heap resources.
   - `kill`: terminates the target node and its `contains` subtree, marking dependent edges invalid and deferring error reporting until an actual subsequent use or escape, where the recorded `provenance` yields a concise causal diagnostic chain.
3. **Control-flow join**: At CFG merge points, effect footprints and $G_D$ dependency edges combine by **union** (may-analysis), whereas storage liveness, slot initialization, and the fact store $\mathcal{F}$ combine by **intersection** (must-analysis).
4. **Exit cleanup and escape verification**: Along every exit edge (normal return, error propagation, early return, and effect exit), elaborate reverse-order `Drop` cleanups for remaining local resources, then verify that every dependency target in $G_D$ for the return value, externally written values, and escaping closure environments remains `Alive`.
5. **Summary publication and boundary verification**: Project away private local nodes proven not to escape to produce the function's reusable summary; verify the inferred summary against any explicit `outcomes` clause or public interface contract.

#### Step-by-Step Two-Graph State Trace Example

To make the interaction among $G_R$, $G_D$, and $\mathcal{F}$ concrete, consider a small sequence that allocates a string, creates a view, moves the descriptor, and overwrites a scalar:

| Step | Statement | $G_R$ Update | $G_D$ Update | $\mathcal{F}$ Update |
|---|---|---|---|---|
| 1 | `let s1 = "abc".to_string();` | Creates local `Singleton` slot `s1` (`Alive`, initialized) and heap node `buf#1` (`Alive`); `owns(s1, buf#1)` | None | `len(s1) == 3` |
| 2 | `let v = s1.as_str();` | Creates local slot `v` (`Alive`, initialized) | Adds edge `v -> (buf#1, Alive, prov:L2)` | `len(v) == 3` |
| 3 | `let s2 = s1;` | `move`: transfers `owns(s2, buf#1)`; marks `s1` moved-out; `buf#1` stays `Alive` | `v -> (buf#1, Alive)` remains valid | `len(s2) == 3` |
| 4 | `println("{}", v);` | `read(buf#1)` + `system()`: verifies `buf#1` is `Alive` via $G_D$ | Unchanged | Unchanged |
| 5 | Scope exit (`Drop` of `s2`) | `kill(buf#1)` then `kill(s2)` | Marks `buf#1` edges invalid (`v` has no remaining uses, so no error) | Local facts projected out |

### Five Hard Boundaries of Symbolic Analysis

To keep verification compile times predictable and diagnostics stable across edits, symbolic analysis enforces five hard boundaries:

| Boundary | Rule | What Stays Precise | What Abstracts Conservatively |
|---|---|---|---|
| **1. Encapsulation expansion** | Unfold `spec fn` to `'cell`/`'refcell` **only** where private fields are visible | Module-internal view proofs | Cross-module / generic trait views reason solely via public or auto-exported `lemma`s |
| **2. Value symbolization** | Track integer/bool SSA snapshots, interval endpoints, and versioned pure `spec fn` observations in $\mathcal{F}$ | Bounds checks, capacities, tags, pure view predicates | Floating-point arithmetic, external I/O, uncontracted FFI, unexpanded recursion abstract to $\top$ |
| **3. Finite loop abstraction** | Apply **1-step recency abstraction** at loop allocation sites (`Singleton` current iteration + `Summary` history) | Current-iteration strong updates; monotonic ranges in counted loops | Prior iterations (`Summary`) take weak updates; general loops widen after bounded rounds |
| **4. No exponential alias splitting** | Never enumerate $2^{k^2}$ aliasing pairs for $k$ pointer parameters | On-demand `separated(V1, V2)` queries where required | Unproven pointer pairs default to potentially overlapping |
| **5. Strict three-valued logic** | Distinguish `True`, `False` (refuted), and `Unknown` (capability/budget exhausted) | Proved facts discharge checks; `False` gives counterexample diagnostics | `Unknown` never becomes `True`: emits residual obligation or connects to runtime checker at `assumes` |

1. **Encapsulation expansion boundary**: A `spec fn` is unfolded into physical `'cell`/`'refcell` primitives **only** inside the module where its private fields are visible. Across private encapsulation boundaries or generic trait boundaries, the analyzer stops at the abstract symbolic view and reasons exclusively via public or automatically exported `lemma`s.
2. **Value symbolization boundary**: Only integer/boolean SSA snapshots, interval endpoints, and versioned pure `spec fn` observations enter the fact store $\mathcal{F}$. Floating-point arithmetic, external I/O, uncontracted FFI calls, and unexpanded recursive results abstract directly to $\top$ (unknown).
3. **Finite loop abstraction**: Static allocation sites inside loops use **1-step recency abstraction**—splitting each allocation site into a `Singleton` node for the current iteration and a `Summary` node representing all prior iterations—preventing unbounded node creation. Counted loops automatically extract monotonic index ranges; general loops perform bounded widening rounds and conservatively over-approximate once the bound is exceeded.
4. **No exponential alias splitting**: For functions taking $k$ pointer parameters, the analyzer never enumerates all $2^{k^2}$ aliasing combinations. Unproven pointer pairs are treated conservatively as potentially overlapping by default; `separated(V1, V2)` is queried on demand only where an operation or contract requires disjointness.
5. **Strict three-valued logic**: Verification strictly distinguishes refutation (`False`) from capability/budget exhaustion (`Unknown`). `Unknown` is **never** silently promoted to `True`: at ordinary verification sites it emits a precise residual proof obligation, and at `assumes` sites it connects cleanly to a valid runtime checker.

---

## Current Compiler Implementation Wiring Record

The sections below document the exact invariants, supported source patterns, and conservative boundaries currently wired into the compiler's memory-summary, resource-analysis, and program-verification passes. Any limitation explicitly noted here reflects current implementation wiring rather than a language-level prohibition.

### Separating Local Storage Roots from Parameter Pointee Roots

Local storage identity and parameter-pointee storage identity must remain strictly distinct throughout intraprocedural analysis. When the address of a local variable or local field is passed to a helper function, the helper's read/write contract must still be checked against the caller's actual local location. Only when publishing the outer function's boundary summary may accesses to private local storage—proven not to escape—be hidden from callers.

The analyzer must never alias local variable indices onto parameter indices, and must never skip owner availability, initialization, or destructor checks merely because an external summary omits a local write:

```flurry
fn flip(pointer: *bool) -> bool {
    pointer.* = not pointer.*;
    pointer.*
}

fn local_result() -> bool {
    let value = false;
    flip(value.ref)
}
```

In this example:
- Inside `local_result`, `flip`'s read and write contract relocates onto the local storage root `value`.
- Because `local_result` returns only a copied `bool`, it hides `value`'s private storage from its own summary.
- If `local_result` instead returned `value.ref`, the escape check rejects the dangling local root; forwarding `value.ref` through an identity helper function cannot sanitize or erase that local origin.

```flurry
fn identity_ptr(p: *bool) -> *bool {
    p
}

-- Rejected: even though `value.ref` passes through `identity_ptr`,
-- its remapped origin remains the local root `value`, which cannot escape.
fn rejected_local_escape() -> *bool {
    let value = false;
    identity_ptr(value.ref)
}
```

| Root Kind | Lifetime Scope | Visibility in Boundary Summary | Legal Return Target? |
|---|---|---|---|
| **Local storage root** (`let x = ...; x.ref`) | Current function frame (or enclosing block) | Projected away once proven non-escaping | **No** (always rejected as dangling escape, even after helper forwarding) |
| **Parameter pointee root** (`fn f(p: *T)`) | Provided by caller across the call | Exported as symbolic parameter path (`param[i]`) | **Yes** (mapped back to caller's argument origin at each call site) |
| **By-value parameter field pointer** (`fn f(link: Link)`) | Stored pointer inside parameter's field | Exported as `input-fields` path (`param[i].field`) | **Yes** (caller selects argument's field origin before appending callee projections) |

#### Current Root-Tracking Coverage and Default-Argument Environments

- **Supported local roots**: The implementation distinguishes local roots from parameter-pointee roots, supports pointer-free owned local storage and field address-taking, relocates callee contracts onto local roots, and rejects publishing local roots in pointer returns. Indirect loads and writes through local pointer slots require additional stored-content contracts not yet supported across every summary path; this is an implementation boundary, not a language ban on local pointer variables.
- **Layout preservation across default-argument environments**: Layout evidence for local roots is stored independently of the current lexical name-binding environment. While analyzing a default argument expression, name lookup switches to the callee's prepared-parameter environment, yet pointers carried in those prepared parameters may still refer to the caller's local storage. Switching environments must neither lose the caller's layout evidence nor use layout evidence to resurrect a moved-out resource.
- **Orthogonality with P3 checks**: Default expressions that read through pointers must separately pass P3 stability and finite-completion checks. Currently, the analyzer supports reads whose result is confirmed `Copy`, checked field projections, and per-helper checks on invoked helper functions. The resource layer continues to verify the liveness and validity of every accessed target—a purity result never substitutes for memory-safety evidence.

### Immediate Closures, Code Captures, and Owned Aggregate Returns

Immediately invoked closures may combine direct pointer captures with known code captures. Memory analysis tracks pointer origins, named-function candidates, and anonymous-closure environments separately:

1. **Pre-argument capture snapshots**: Capture environments are snapshotted *before* ordinary call arguments are evaluated. Reassigning the original callback variable afterward does not retroactively mutate an already-constructed closure environment.
2. **Per-argument callback evidence**: Callback arguments obtain their code evidence at their own evaluation positions. Sharing a function type never establishes code identity; missing callback contracts remain `Unknown`.
3. **Summary capability vs. purity**: Tracking code captures in memory summaries does not automatically make those captures pass independent P3 or P4 purity checks.
4. **Supported return shapes**: Immediate closure calls may return:
   - Pointer-free owned aggregates (such as structs, tuples, or enums constructed after reading pointers), without requiring those aggregates to become `Copy`—the resource layer still enforces move and drop rules.
   - Known code results, preserving both named candidates and anonymous closure environments so subsequent field calls and higher-order forwarding check their real effects.
   - Supported pointer-bearing aggregate layouts, retaining per-field origins under the result-field contract described below. Returning a local address remains illegal even when routed through a closure.

```flurry
fn read_only_cb(p: *bool) -> bool { p.* }
fn write_cb(p: *bool) -> bool { p.* = true; true }

-- Pre-argument capture snapshot: the immediate closure captures `cb` (`read_only_cb`)
-- before ordinary arguments are evaluated; rebinding `cb` afterward does not alter it.
fn snapshot_before_rebind(flag: *bool) -> bool {
    var cb: fn(*bool) -> bool = read_only_cb;
    let invoke = || cb(flag);
    cb = write_cb;
    invoke()
}
```

| Closure Capture Aspect | Timing / Mechanism | Soundness Invariant |
|---|---|---|
| **Direct pointer capture** | Recorded at closure construction | Preserves target origin; never turns a local root into an exportable return target |
| **Named function / anonymous closure capture** | Snapshotted before ordinary argument evaluation | Later reassignment of the outer callback binding never rewrites an already-built environment |
| **Callback parameter argument** | Code evidence obtained at argument evaluation site | Identical function types never confer identical code identity; missing contracts remain `Unknown` |
| **Owned aggregate return** | Layout-checked at return site | Does not require `Copy`; resource layer still enforces affine move and `Drop` |

### Trait Method Summaries and Generic Definition-Site Summaries

#### Trait Method Verification with Associated Types

When verifying a selected trait method's summary against the trait interface signature, associated types appearing in the interface signature may be resolved within the same immutable implementation environment before comparing signatures:

- This resolution supplies **type-identity evidence only**: it never unfolds normal-form heads and never waives program preconditions or actual memory checks at call sites.
- Associated-type queries draw from an independent budget quota, and completed results are reused strictly within the current summary analysis.
- Pointer origins inside by-value arguments still require cross-call origin mapping and liveness verification; resolving an associated type never bypasses those checks.

#### Direct Generic Summaries and Dependent Value Parameters

When summarizing a generic definition directly, type parameters and value parameters are substituted according to their declared kinds, including dependent inputs such as `T, tag: T`:

- The method signature, body types, closure environments, and callback candidates share the same parameter identities; distinct value arguments still yield distinct instances.
- Reading a finalized scalar value parameter does not access runtime memory, whereas reads, writes, and return origins involving pointers continue to enter the memory summary.

```flurry
struct Cell where T, tag: T { value: T }

impl Cell<T, tag> where T, tag: T {
    fn view(*self) -> *T {
        let pass = |pointer: *T| pointer;
        pass(self.*.value.ref)
    }
}
```

#### Compile-Time `bool` Value Parameters and Nested Record Fields

Finalized `bool` value parameters can statically decide `if` branches and short-circuit boolean operators so the summary retains only the reachable branch's pointer origins; ordinary runtime conditions continue to merge all possible branches:

- This decision step never invokes functions and never unfolds normal-form heads.
- Nested record value parameters containing `bool` fields are supported identically—for example, `mode.enabled and not mode.nested.ready`.
- Before projecting any field, the analyzer validates the entire record's field names, structure, and every field's declared domain so one valid field can never mask an error in another field.
- Reading a record that carries solely finalized compile-time data introduces no runtime storage root; pointers and code values still require their own origin contracts.
- Substitution, domain validation, and projection are all subject to the summary budget; budget exhaustion can never be treated as proof that a branch was decided.

In `Cell.view` above, the returned pointer still points to the receiver's `value` field. Forwarding through the closure `pass` does not extend the receiver's lifetime, and known callbacks must still match their substituted signatures—known code identity never overrides type mismatches. None of these value-parameter propositions are routed to PTC; program memory relations remain exclusively in the program verification layer.

```flurry
struct SubMode { ready: bool }
struct Mode { enabled: bool, nested: SubMode }

-- Finalized record value parameters statically prune unreachable branches in generic summaries
-- after validating the entire record's field names, structure, and field domains.
fn select_by_mode(left: *bool, right: *bool) -> *bool
where mode: Mode
{
    if mode.enabled and not mode.nested.ready {
        left
    } else {
        right
    }
}
```

| Branch Condition Source | Branch Pruning in Summary? | Whole-Record Domain Validation Required? | Budget Exhaustion Behavior |
|---|---|---|---|
| **Finalized `comptime` `bool` value parameter** | Yes (retains reachable branch only) | N/A (scalar `bool`) | Falls back conservatively to merging all branches |
| **Nested `comptime` record `bool` fields** (`mode.enabled and not mode.nested.ready`) | Yes (retains reachable branch only) | **Yes** (all fields checked before projection; one valid field never masks another field's error) | Falls back conservatively to merging all branches (never treats exhaustion as proved decision) |
| **Ordinary runtime `bool` condition** | No (merges all reachable branches) | Standard runtime type-checking | Merges all reachable branches |

### By-Value Parameter Pointer Fields (`input-fields`) and Control-Flow Aggregates

The summary generator strictly distinguishes between **a pointer stored inside a field of a by-value parameter** and **a field accessed through a pointer parameter**. In the following example, the dereference reads through the pointer stored inside `link.target`—it must never be interpreted as taking the address of `link` itself and indexing a pointee field:

```flurry
struct Link { target: *bool }

fn read(link: Link) -> bool {
    let saved = link;
    saved.target.*
}
```

To represent this accurately, summaries record an explicit **`input-fields`** path independently of any downstream pointee projection:

- **Supported intraprocedural propagation**: `input-fields` paths track nested struct fields, local variable bindings, whole-value reassignments, and control-flow branch merges. Reassignment replaces the old origin; if any path lacks origin evidence, the merged origin stays `Unknown`.
- **Interprocedural composition order**: When composing caller and callee summaries, the analyzer first uses `input-fields` to select the pointer origin stored inside the caller's actual argument, and only afterward appends the callee's subsequent target-field path. Parameter reordering, nested field projection, and returned pointers all preserve this exact order; default arguments draw from the origins of already-prepared preceding parameters. Input field paths are never collapsed into byte/field offsets on the pointed-to target.

#### Aggregate Results Across `if` and `match`

Control-flow expressions (`if` and `match`) that produce aggregates preserve per-field pointer origins:

1. Each branch is analyzed in its own local environment and snapshots its result origins at completion.
2. Only branches that can actually produce a value contribute to the merged result: branches with guards known to fail and branches that exit early (via `return`, error propagation, etc.) are excluded from the result merge, although any memory accesses they already executed remain in the function's effect footprint.
3. If **any** value-producing path lacks origin evidence for a field, the merged field origin remains `Unknown`—the analyzer never substitutes another branch's known target.

```flurry
fn read_selected(flag: bool, left: *bool, right: *bool) -> bool {
    let link = if flag {
        Link { target: left }
    } else {
        Link { target: right }
    };
    link.target.*
}
```

Nested struct fields and `newtype` wrappers follow the exact same path mapping. Moreover, if a branch constructs and saves an aggregate and subsequently rebinds the original pointer variable, the saved aggregate's field origin remains anchored to the pointer value that was stored at construction time.

| Call / Expression Step | Input Origin Representation | Composed Output / Access Path |
|---|---|---|
| `make_link(target)` | `param[0]` (`*bool`) | `result.target -> param[0]` |
| `forward_link(link)` | `input-fields: param[0].target` | `result.target -> param[0].target` |
| `forward_link(make_link(p))` | Caller arg `p` substituted first into `make_link`, then `input-fields` `.target` selected for `forward_link` | `result.target -> p` |
| `if flag { Link { target: left } } else { Link { target: right } }` | Branch 1: `left`; Branch 2: `right` | Merged `link.target -> { left, right }` (becomes `Unknown` if either value-producing branch lacks origin evidence) |

```flurry
-- Branch merge soundness: if one value-producing branch yields an unknown pointer origin,
-- the merged aggregate field stays Unknown and cannot borrow the known branch's target.
fn select_with_early_exit(flag: bool, left: *bool, right: *bool) -> bool {
    let link = if flag {
        Link { target: left }
    } else {
        -- Early return exits before producing a `Link`, so it does NOT contribute
        -- an unknown origin to `link`, while its read `right.*` still enters the summary.
        return right.*;
    };
    -- Here `link.target` resolves strictly to `left`.
    link.target.*
}
```

#### Aggregate Return Values from Ordinary Functions

Ordinary functions returning pointer-bearing aggregates record origins per result field:

```flurry
fn make_link(target: *bool) -> Link {
    Link { target: target }
}

fn forward_link(link: Link) -> Link {
    link
}

fn read_returned(target: *bool) -> bool {
    let link = forward_link(make_link(target));
    link.target.*
}
```

Here:
- `make_link`'s result field `.target` maps to the storage pointed to by parameter 0 (`target`).
- `forward_link`'s result field `.target` maps to the pointer stored in parameter 0's input field `.target`.
- Callers remap result paths against the origins of already-evaluated arguments—arguments are never re-evaluated during remapping.

The same per-field return rules govern:
- Explicit `return` statements, conditional returns, nested fields, and `newtype` wrappers.
- Escape checking: returning an aggregate containing the address of a function-local variable remains an illegal escape, and an `Unknown` origin can never justify a safe read.
- **Direct calls, local function values, and temporary callees**: The current wiring covers direct calls to ordinary functions, calls through local function variables pointing to one or more known ordinary functions (merging return contracts across all candidates before remapping against the single set of evaluated arguments), and temporary callee expressions producing known ordinary functions (including conditional callee selection and functions projected from temporary structs). In all cases, the callee expression and arguments evaluate once in standard source order, reading the callee value obeys ordinary resource rules, and any temporary callee retains its cleanup obligation until the end of the enclosing full expression.
- **Default arguments**: Default expressions may also construct pointer-bearing aggregates from previously prepared parameters.

### Closure Pointer Captures, Aggregate Captures, and State-Transitioning Environments

#### Direct Pointer Captures via Virtual Input Slots

Closures can construct pointer-bearing return aggregates from either explicit pointer parameters or directly captured pointers:

```flurry
fn link_from_closure(target: *bool) -> Link {
    let make = || Link { target: target };
    make()
}
```

A closure summary represents each captured pointer using a **virtual input slot**. At each call site, the caller maps result fields back to that call's explicit arguments and that closure instance's captured origins:

- Distinct closure candidates map their virtual capture slots independently and are never conflated into one shared origin.
- Immediate invocation, deferred invocation after binding, explicit `return`, and conditional returns all follow this rule.
- Returning the address of a variable local to the closure body remains statically rejected.

#### Capturing Owned Pointer-Bearing Aggregates

Local closures may also capture owned aggregates that contain pointer fields:

```flurry
fn captured_link(target: *bool) -> Link {
    let link = Link { target: target };
    let make = || Link { target: link.target };
    make()
}
```

At capture time, the analyzer records a per-field origin snapshot for the captured aggregate; at call time, those fields act as implicit inputs remapped back to the caller's underlying storage:

- Nested pointer fields and known function fields inside the same aggregate preserve their evidence independently.
- Dereferencing `link.target.*` still requires the underlying target storage to be alive.
- Returning `link.target` returns the captured external pointer—it is **not** conflated with returning the address of the closure's own environment slot.
- The resource layer continues to enforce move and drop obligations on the captured aggregate; modeling captured fields as virtual summary inputs does not change runtime calling or storage conventions.

#### Mutating Scalar and Plain-Data Fields Inside Captured Aggregates

When a captured aggregate contains both pointers and plain data, the closure may mutate scalar fields or replace nested pointer-free, code-free data fields without invalidating or re-specifying the origins of sibling pointer fields:

```flurry
struct Cursor { target: *bool, flipped: bool }

fn toggle_twice(target: *bool) -> bool {
    var cursor = Cursor { target: target, flipped: false };
    let action = || {
        cursor.flipped = not cursor.flipped;
        cursor.target.* = cursor.flipped;
        cursor.flipped
    };
    let first = action();
    let second = action();
    first and not second
}
```

Between calls:
- The second invocation sees the updated `flipped` scalar state while `cursor.target` retains its construction-time origin, and every dereference verifies that the target remains alive.
- If mutable scalar state controls which of multiple pointers is returned, the summary conservatively retains all reachable branch origins rather than freezing the first call's scalar state as a permanent precondition.
- Once a captured owned value is consumed by value, subsequent invocations cannot resurrect its availability.

Plain nested data structs (and `newtype`s or enums whose payloads contain neither pointers nor code) may likewise be replaced as a whole:

```flurry
struct ToggleState { flipped: bool }
struct CursorState { target: *bool, state: ToggleState }

fn replace_state(target: *bool) -> bool {
    var cursor = CursorState {
        target: target, state: ToggleState { flipped: false }
    };
    let action = || {
        cursor.state = ToggleState { flipped: not cursor.state.flipped };
        cursor.target.* = cursor.state.flipped;
        cursor.state.flipped
    };
    action()
}
```

The plain-data check traverses data layouts recursively—inspecting `newtype` underlying representations and every `enum` payload—so pointers or code values hidden inside wrappers are never misclassified as plain data. Dropping the overwritten old field value, moving the new value, and verifying subsequent availability remain under full resource-layer enforcement; layout eligibility never confers `Copy`.

#### Rebinding Captured Pointers, Replacing Aggregates, and Updating Callbacks

The implementation supports state-transitioning closure environments across repeated local invocations:

| Captured Slot Mutation | Supported Wiring Behavior | Boundaries & Restrictions |
|---|---|---|
| **Rebinding a direct captured pointer or pointer field** | New target origin feeds into the next invocation's environment state; old targets are no longer required solely due to stale history | Leaving a call-local address in a capture slot prevents later invocations from reading it as a valid external target; rebinding a capture slot never mutates the caller's original pointer variable |
| **Whole replacement of known-pointer-layout struct, tuple, or `newtype`** | Old value's `Drop` uses old origins; subsequent accesses and final `Drop` use new origins | Does not grant `Copy`; every overwritten field still undergoes resource-layer cleanup |
| **Updating captured code fields or direct callback captures** | Accepts fixed named functions, sibling capture slots, conditional choices, known call-argument callbacks, or anonymous closures satisfying capture layout constraints | Reusable summaries include all reachable callback identities via fixed-point iteration; unknown identities and anonymous callbacks lacking exportable borrow contracts remain rejected |
| **Enum-branch code captures & enum pointer payload switching** | Tracks branch-qualified callback absence and updates active enum tag + pointer origins for subsequent calls | Normal return, failure exit, and effect exit each preserve their own independent tag snapshots |
| **Taking address of capture slot / returning closure-owned storage** | Not yet enabled without explicit writeback & storage contracts | Passing borrow-carrying closures across function boundaries as arbitrary code arguments/returns still requires reusable environment contracts; local-call origin snapshots are not exported directly as reusable code evidence |

#### Exit Snapshots, `input-pointer-exits`, and `input-code-exits`

Closure resource reports and memory summaries separate exit states with strict path precision:

1. **Three-way exit alignment in resource reports**:
   - Resource reports record potentially available captured pointer slots and their target sets separately for **normal return**, **rejection/failure exit**, and **effect exit**, aligned item-for-item with each exit's resource availability state.
   - Fully consumed capture slots emit no surviving origin.
   - Slots retained only on a subset of paths still carry origins for conditional cleanup, but those origins can never authorize unconditional reads or repeated moves.
   - The absence of a slot entry in the report does **not** prove the slot is pointer-free; callers must still consult layout and availability checks.
2. **Closure exit restoration**:
   - On closure exit, the resource layer maps internal borrowed locations back to call arguments and the capture environment, validates pointer slots and pointee types, and restores the caller's origin records separately for each of the three exit kinds.
   - Only paths that still hold a slot contribute to its merged exit origin. Missing origins remain `Unknown`, call-local storage can never be written back as an external capture target, and consumed slots drop their old origins.
   - Restoring an origin never revives already-dead storage; target liveness is always verified at actual access and cleanup sites.
   - S-expression diagnostic dumps display all three exit snapshots separately; normal-return origins are never substituted for rejection or effect exits.
3. **Summary records `input-pointer-exits` and `input-code-exits`**:
   - **`input-pointer-exits`** records, for normal completion only, each parameter pointer slot's exit origins (parameter index, input field path, and target set), merging explicit `return`s and implicit tail completions. Any `Unknown` on any returning path keeps the entry `Unknown`; call-local addresses never export their internal location identity. Transformed aggregate captures retain their original input field paths.
   - **`input-code-exits`** records normal-completion code identities for code parameter slots, distinguishing named functions, anonymous code retaining its environment definition, and `Unknown`. Anonymous code lacking an exportable borrow-environment contract never strips its pointer dependencies to masquerade as plain code. If a function has no normal return, no normal-exit record is emitted.
   - **Per-instance isolation vs. ordinary arguments**: `input-pointer-exits` and `input-code-exits` describe final callee-slot states—they never turn ordinary by-value arguments into writes to the caller's variables. Only capture slots lowered to implicit inputs drive subsequent closure-environment state transitions, and each closure instance maintains an isolated state snapshot (reusing identical states so loops reach a fixed point cleanly) without mutating other instances and without granting closures `Copy`.

| Exit Kind | Resource Report Snapshot | Used for Next Local Call? | S-Expression Dump Treatment |
|---|---|---|---|
| **Normal return** | Surviving captured pointer slots + merged target sets + active enum tags | **Yes** (via `input-pointer-exits` and `input-code-exits`) | Dedicated normal-exit snapshot; never reused for failure/effect exits |
| **Rejection / failure exit** | Captured pointer slots still held on failing paths + failure-point tags | **No** (governs failure-path cleanup only) | Dedicated rejection-exit snapshot |
| **Effect exit** | Captured pointer slots still held on effect-exit paths + effect-point tags | **No** (governs effect-exit cleanup only) | Dedicated effect-exit snapshot |

| Summary Field | Scope | Path Merging Rule | Special Soundness Guard |
|---|---|---|---|
| `input-pointer-exits` | Normal completion only (explicit `return` + implicit tail) | Merges all normal-return paths; any `Unknown` path keeps entry `Unknown` | Call-local addresses never export internal location identity; aggregate captures preserve `input-fields` |
| `input-code-exits` | Normal completion only | Merges all reachable named / anonymous identities; any `Unknown` path keeps entry `Unknown` | Anonymous closures lacking exportable borrow contracts never drop pointer dependencies to impersonate plain code |

#### Examples of State-Transitioning Closure Environments

**Direct captured pointer rebinding:**

```flurry
fn read_then_switch(first: *bool, second: *bool) -> bool {
    var current = first;
    let action = || {
        let seen = current.*;
        current = second;
        seen
    };
    action();
    action()
}
```

The first invocation reads `first.*` and rebinds `current` to `second`; the second invocation checks liveness on `second` and reads `second.*`, no longer requiring `first` to stay alive solely because of `current`'s past value.

**Whole replacement of a captured pointer-bearing struct:**

```flurry
struct Link { target: *bool }

fn replace_link(first: *bool, second: *bool) -> bool {
    var link = Link { target: first };
    let action = || {
        let seen = link.target.*;
        link = Link { target: second };
        seen
    };
    action();
    action()
}
```

If `Link` implements `Drop`, each assignment completes evaluation of the right-hand side before running `Drop` on the overwritten old `Link` using its old origin (`first`), and closure scope exit drops the final retained `Link` using its latest origin (`second`). Tracking field origins never confers `Copy`.

**Combining pointer and callback fields in one captured aggregate:**

```flurry
struct Cursor { target: *bool, action: fn(*bool) -> bool }

fn read_flag(target: *bool) -> bool { target.* }
fn set_flag(target: *bool) -> bool { target.* = true; true }

fn switch_action(target: *bool) -> bool {
    var cursor = Cursor { target: target, action: read_flag };
    let action = || {
        let seen = cursor.action(cursor.target);
        cursor.action = set_flag;
        seen
    };
    action();
    action()
}
```

The second call invokes `set_flag`, writing through `cursor.target`. The reusable memory summary therefore includes both the possible read and the possible write—it never classifies the whole closure as read-only merely because the initial callback `read_flag` is read-only. Pointer origin restoration and callback identity inference proceed independently and jointly determine the access obligations at each call.

A callback field may likewise be replaced from another known callback slot in the same capture environment (for example, `cursor.action = cursor.next`) or via a conditional selection among known slots. All reachable identities enter the fixed point, anonymous callbacks remain subject to capture-layout checks, and reading a callback slot repeatedly still obeys ordinary move/`Copy` rules—known code identity never implies `Copy`.

**Delivering a new callback on each invocation (aggregate and direct forms):**

```flurry
fn install_action(target: *bool) -> bool {
    var cursor = Cursor { target: target, action: read_flag };
    let step = |next: fn(*bool) -> bool| {
        let seen = cursor.action(cursor.target);
        cursor.action = next;
        seen
    };
    step(set_flag);
    step(read_flag)
}
```

The first `step(set_flag)` executes only `read_flag`; storing `set_flag` into `cursor.action` does not execute it. Only the second call executes `set_flag` (performing the write) and installs `read_flag`. Callbacks passed through unknown higher-order interfaces still require sufficient identity or behavioral contracts; function type alone never establishes access obligations.

Callbacks need not be wrapped inside a pointer-bearing struct to use this mechanism:

```flurry
fn switch_direct(target: *bool) -> bool {
    var current = read_flag;
    let step = |next: fn(*bool) -> bool| {
        let seen = current(target);
        current = next;
        seen
    };
    step(set_flag);
    step(read_flag)
}
```

- **Enum callback branch absence**: Callback fields inside enums preserve branch-qualified paths. An explicitly empty candidate set on a variant proves that branch is **absent**, which is kept strictly distinct from an `Unknown` callback. Returning closure evidence restores such absence as conditional tag constraints; if all inner tags of a nested enum are excluded, the absence propagates outward and dead sub-path constraints are pruned. Thus, calling a closure once inside a factory to switch its active callback variant before returning it neither reverts to the pre-call variant nor drops liveness checks for the actual subsequent targets.
- **Stable input numbering**: Direct callback captures and independent pointer captures restore state separately. Internally, pointer capture input indices remain fixed while additional code captures are placed after them; internal index layout never changes source-level argument evaluation or resource delivery order.

### Default Aggregate Origins and Owned Struct Destructuring

#### Default Aggregate Origins

Pointer field origins in default-argument aggregates are inferred inside the default-argument environment and then remapped onto the caller's already-evaluated explicit arguments:

```flurry
fn read_default(target: *bool, .link: Link = do {
    Link { target: target }
}, .pointer: *bool = link.target) -> bool {
    pointer.*
}
```

Key ordering and soundness invariants:
1. Explicit arguments evaluate first in call-site source order; default arguments then evaluate in declaration order, allowing later defaults (`.pointer`) to project fields from earlier default aggregates (`.link`).
2. Rebinding the caller's pointer variable in a later explicit argument does not overwrite origins already captured by earlier prepared parameters.
3. If a later explicit argument moves or invalidates the pointed-to object, the default argument's isolated borrow environment can never mask the fact that the caller's storage is no longer valid.

#### Result-Field Dependencies Persist Past Return

A successful return never discharges pointer dependencies stored inside returned aggregate fields. Once the returned aggregate is bound locally in the caller, moving the underlying source object invalidates any subsequent read through that field—**including** reads performed exclusively inside a `Drop` implementation, which must be checked against the state at the actual cleanup point rather than merely at the moment of return.

#### Owned Struct Destructuring

Destructuring an owned struct propagates the origins stored in its pointer fields:

```flurry
fn read_bound(link: Link) -> bool {
    let { target } = link;
    target.*
}

fn read_matched(link: Link) -> bool {
    link match {
        { target } => target.*,
    }
}
```

In both functions, `target.*` resolves back to parameter `link`'s `.target` input field:
- Nested destructuring projects origin paths layer by layer; whole-value bindings preserve the entire field-origin map.
- `or` patterns merge pointer origins when remapping alternative sub-patterns into shared bindings.
- Computed patterns producing a new pointer carry the computed expression's own origin—they never borrow the scrutinee's origin.
- Origin propagation supplies address provenance only; whether copying, moving, or failure-path cleanup is permitted remains governed by resource checking.

| Destructuring / Pattern Form | Pointer Origin Propagation | Resource / Failure-State Rule |
|---|---|---|
| **Direct struct destructuring** (`let { target } = link`) | Projects `link.target` origin onto `target` | Moves/copies fields per `Copy`/`Once` rules |
| **Nested destructuring** (`let { inner: { target } } = outer`) | Projects `outer.inner.target` layer by layer | Each nested field checked for initialization and move status |
| **Whole binding** (`let saved = link`) | Preserves complete field-origin map of `link` | Transfers ownership of whole struct |
| **`or` pattern** (`.left(p) or .right(p)`) | Merges origins from all alternatives into shared binding `p` | Shared binding must satisfy every alternative's resource and type rules |
| **Computed pattern** (`p and compute(p) is q`) | `q` takes the computed expression's own origin (never borrows scrutinee's origin) | Must pass observation legality and non-rejection rules |
| **`let-else` failure block** | Failure block runs in pre-match environment; preserves its own accesses and return origins | Failed match never commits partial success-path bindings |

### Call Dispatch, Cleanup Scheduling, and Implicit Destructor Accesses

#### Argument Evaluation Snapshots and Call Dispatch

At every call site, resource analysis snapshots the concrete origins of all pointer fields inside each argument at the exact moment that argument finishes evaluating, then maps symbolic callee summary origins onto those resolved locations:

- Location state is still verified immediately before any read or write: even if an aggregate argument was already evaluated and delivered, if a *subsequent* argument moves or invalidates the object pointed to by one of its fields, the access is rejected.
- Default arguments and closure bodies use isolated borrow-analysis environments; hypothetical positions inside those environments never replace actual caller origin checking.
- Current coverage spans binding an aggregate before passing it, constructing aggregate arguments inline, returning field pointers, and default pointer parameters depending on earlier fields.
- Call dispatch checks all sub-expressions evaluated within the current runtime scope (such as pointers taken inside inline struct constructors or argument blocks), while unexecuted closure bodies are excluded from the argument-evaluation step and checked when invoked.

#### Cleanup Scheduling and Implicit `Drop` Accesses

Cleanup scheduling records explicit field-borrow preconditions—identifying the parameter slot, owned field path, and pointee type. Before generating an execution cleanup plan, the scheduler validates the function's memory summary and checks that all preconditions recorded in the analysis report match consistently (checking ordinary functions and concrete callback-specialized contexts separately). Entry functions do not automatically receive borrow preconditions merely because a parameter type contains pointers.

Crucially, implicit destructors can access caller storage through stored pointers, so a function's real memory effects cannot be restricted to explicit reads and writes in its surface body:

```flurry
struct Watch { target: *bool }

impl Drop for Watch {
    fn drop(*self) { self.target.*.* = true; }
}

fn mark_on_exit(p: *bool) {
    let watch = Watch { target: p };
}
```

Although `mark_on_exit` contains no explicit assignment, dropping `watch` on scope exit writes through `p.*`. When building execution cleanup plans:

1. The resource report retains the parameter indices, input-field paths, and indirect load paths corresponding to borrowed locations.
2. Destructor accesses obtained from resolved `Drop` implementations are mapped back onto those origins and merged into the function's summary keyed by complete function-instance identity.
3. Whenever a summary's access set grows, dependent callers must be re-checked; no cleanup plan may be published against a stale summary.
4. Both ordinary named calls and named higher-order call contexts participate, and intermediate forwarding functions cannot strip out destructor writes.

```flurry
-- Forwarding cannot hide implicit destructor writes:
fn forward_mark(p: *bool) {
    mark_on_exit(p);
}

-- Calling `forward_mark(flag.ref)` still records a write to `flag`
-- caused by `Watch.drop` executing inside `mark_on_exit`.
fn observe_forwarded_drop() -> bool {
    let flag = false;
    forward_mark(flag.ref);
    flag
}
```

| Analysis Concern | Explicit Body Only | With Cleanup-Plan Destructor Import |
|---|---|---|
| `mark_on_exit(p)` write footprint | Appears write-free | Records `write(p)` imported from `Watch.drop` |
| `forward_mark(p)` summary | Appears write-free | Propagates `write(p)` through forwarding call |
| Caller scalar facts across unproved user `Drop` | Unsoundly preserved if ignored | Conservatively invalidated until re-established (e.g., via `assumes`) |
| Caller cleanup plan when callee access set grows | Stale summary if not re-run | Caller check is re-executed before publishing any cleanup plan |

#### Current Scope of Cleanup-Plan Wiring and Scalar Invalidation

This wiring currently operates at the execution cleanup-plan generation stage and has clear boundaries:

- **Closures**: Closure calls map actual cleanup accesses back to captured values or explicit arguments and fold them into the outer function's report. Saved local closures retain construction-time origin snapshots (with separate snapshots across aliases and branch selections, and independent mapping per closure candidate). Local-call snapshots remain local analysis and do not replace reusable environment contracts for returning, re-capturing, or arbitrary higher-order passing; handler-capture pointer rebinding and cross-scope cleanup origins also remain in progress.
- **Conservative scalar invalidation before cleanup proof**: Before exact cleanup information is obtained, scalar value analysis conservatively invalidates memory facts across any call that might execute a user destructor—an explicit summary showing no direct writes is insufficient on its own to preserve old memory facts. This invalidation flag is tracked independently of contract-rejection flags and propagates across calls and default arguments; a post-call `assumes` may re-establish facts. Because precise destructor read-only proofs are not yet integrated at this stage, some owned-value calls whose destructors happen not to write memory may still conservatively clear prior scalar facts.

#### Function Factories Reading Field Pointers

When a function factory reads a field pointer to choose a named function to return, callback-result analysis preserves the same field-borrow precondition across forwarding and higher-order passing:

```flurry
fn enabled() -> bool { true }
fn disabled() -> bool { false }

fn choose(link: Link) -> fn() -> bool {
    if link.target.* { enabled } else { disabled }
}
```

The read of `link.target.*` happens during `choose` itself; the returned function value (`enabled` or `disabled`) does not capture `link.target`. Factories parameterized by `comptime Type` continue to keep compile-time type inputs strictly separate from runtime storage.

#### Pointer-Free Aggregate Moves and Local Enum Payload Cleanup

Functions that merely move an aggregate without relying on pointer validity can use a cleanup plan with **no** field-borrow preconditions. The scheduler first attempts this lightweight analysis within a bounded budget so that containing a pointer field does not impose unnecessary borrow preconditions on pure moves; only when field borrows are actually needed does it fetch the full call-summary evidence (with the earlier attempt still charged to the budget).

Local enums with statically known active tags use the exact payload layout and pointer origins for that variant. Nested tags become unconditional cleanup evidence only when every enclosing outer tag is known. Overwriting an enum drops the old value using the old tag and old pointer origins before installing the new value's evidence:

```flurry
enum Pending {
    first(Watch),
    second(bool, Watch),
}

fn mark_both(a: *bool, b: *bool) {
    var pending = Pending.first(Watch { target: a });
    pending = Pending.second(false, Watch { target: b });
}
```

Here, the replacement cleanup writes to `a` and the scope-exit cleanup writes to `b`; both require their respective targets to remain alive. Enum cleanup and join analysis uphold five structural invariants:

1. **Ordinary ownership paths**: Resource locations keep ordinary physical field paths with the active tag selecting the payload layout; branch-qualified paths used for code identity are never mixed into ownership locations.
2. **Reachable tag sets at control-flow joins**: After local joins, cleanup plans retain the set of reachable tags so excluded variants never demand nonexistent pointer origins.
3. **Non-contiguous tag numbers**: Lowering preserves explicit discriminant checks when tag numbers are non-contiguous, rather than compressing tags into array indices that could dispatch the wrong destructor branch.
4. **Dynamic outer-tag qualification and `newtype` recursion**: Nested reachable tag sets depending on a dynamic outer tag stay qualified by that outer tag and are consulted only once cleanup enters the matching outer branch (simplifying to unconditional physical locations only when all outer tags are fixed). Control-flow joins inspect type layouts and tag domains recursively through private `newtype` representations—including instantiated generic newtypes—so wrapped enums obey identical replacement and loop-join rules.
5. **Absent vs. unknown physical fields**: If a physical field cannot hold a pointer on a given branch, its absence never fabricates an `Unknown` origin; if a pointer field may be present yet lacks origin evidence, it stays `Unknown` and rejects accesses depending on its validity. Shared physical paths across variants take a conservative **union** of possible targets (full fine-grained tag-to-target correlation remains future work).

| Enum Cleanup / Join Case | Active Tag Knowledge | Physical Field Origin Treatment | Lowering / Check Outcome |
|---|---|---|---|
| **Single known tag** (and all enclosing outer tags known) | Exact single variant | Uses that variant's exact field layout and pointer origins | Unconditional direct payload cleanup on that variant |
| **Multiple reachable tags at join** | Subset of declared variants | Excluded variants demand no origins; shared physical slots take union of active variants' targets | Explicit tag check preserved (never compresses non-contiguous tag IDs into array indices) |
| **Nested enum under dynamic outer tag** | Outer tag dynamic, inner set per outer branch | Inner tag sets stay qualified by outer tag until cleanup enters matching branch | Simplifies to unconditional physical evidence only when all outer tags are fixed |
| **Enum wrapped in `newtype` (including generic instantiations)** | Resolved recursively through private `newtype` repr | Identical replacement, join, and absent-vs-unknown field rules | Uniform handling across raw enums and `newtype`-wrapped enums |

### Enum Pointer Arguments, Enum Returns, and Closure-Environment Return Summaries

#### Enum Pointer Arguments and Returns

Enum arguments carrying pointers enter call summaries with variant-tagged input paths, mapped at call sites against the argument's reachable tag domain at evaluation time:

```flurry
enum MaybeAddress {
    none,
    some(*bool),
}

fn read_address(value: MaybeAddress) -> bool {
    value match {
        .none => false,
        .some(p) => p.*,
    }
}

fn forward_address(value: MaybeAddress) -> bool {
    read_address(value)
}
```

- Excluded variants produce no access targets; potentially active fields lacking origin evidence stay `Unknown`.
- Ordinary forwarding and named higher-order forwarding preserve variant-tagged input paths.
- Passing `MaybeAddress.some(p)` still requires the caller to prove the target of `p` is alive—wrapping a pointer inside an owned enum never bypasses borrow checking.
- Origins are captured at each argument's own evaluation point so later arguments' side effects cannot overwrite already-prepared inputs.

Returning pointer-bearing enums preserves symbolic input origins and remaps them back to caller physical fields across ordinary forwarding, closure call results, default arguments, and `newtype` wrappers:

```flurry
fn address_when(p: *bool, enabled: bool) -> MaybeAddress {
    if enabled { MaybeAddress.some(p) } else { MaybeAddress.none }
}
```

- When distinct variants share a physical field index, their origins combine by **union** rather than letting one variant overwrite another (a conservative approximation that may require multiple candidates to stay live simultaneously, rather than full tag-target correlation).
- Returning a local address inside an enum remains rejected, and returning an owned enum never extends the lifetime of pointed-to targets.
- **Local closure enum captures**: Read-only enum pointer captures in local closures snapshot both active tags and origins at construction. Capture tags enter the closure value's environment field layout so that even if the closure is never invoked—or is moved into a tuple or other aggregate—scope-exit cleanup selects the exact active payload. Updating the capture updates the exit tag; branch-joined closure values inspect each branch's capture tags to decide whether pointer slots exist (excluding absent payloads while checking all remaining candidates). Repeated calls never re-read an outer same-named variable; failure and effect exits use their own exit-point tags without mixing them with normal-return tags; and `Copy` eligibility remains governed solely by the `Copy` trait.

#### Returned Closures with Explicit Environment Layouts

Closures returned with an explicit environment layout carry per-field pointer summaries for their captured environments:

```flurry
typealias Reader = %{p: *bool} fn() -> bool;

fn make_reader(p: *bool) -> Reader {
    || p.*
}

fn example() -> bool {
    let cell = true;
    let reader = make_reader(cell.ref);
    reader()
}
```

Here `make_reader` returns an owned closure environment whose `p` field still references storage owned by the caller (`cell`):

1. **Mapping and forwarding**: Summaries map environment field origins back to `make_reader`'s parameters and preserve that mapping across ordinary forwarding, closure factories (covering both uncaptured factory pointer parameters and pointers captured by the factory itself), aggregate projections, and branch choices—a returned closure is never treated as a storage-independent bare function pointer.
2. **Escape and pre-return mutation**: Calling a returned closure after its target dies is rejected, as is returning a closure that captures a factory-local variable's address. If a factory invokes the closure once and rebinds its capture before returning it, the return summary reflects the **post-call** snapshot (and updates local environment field origins) rather than reverting to construction time.
3. **Passing known-candidate closures as ordinary parameters**:
   ```flurry
   fn apply(reader: Reader) -> bool {
       reader()
   }

   fn forwarded(reader: Reader) -> bool {
       apply(reader)
   }
   ```
   Call summaries express capture origins via parameter-environment field paths rather than caller lexical bindings. When a function obtains a factory-returned closure, it binds the call-mapped environment origins back to the code candidate before analyzing subsequent invocations.
4. **Recursive and mutually recursive closure factories**:
   - Environment fields initialize to empty origins for fixed-point iteration and accumulate all actual return origins.
   - When bounded resource traversal cannot unroll recursion, code candidates are recovered **only** for copyable capture layouts that provide complete, non-empty return origins for every potentially present pointer field (recovering code identity never proves target liveness and never allows local-address escape).
   - For enum captures, recovery preserves all reachable tags and unions shared physical fields; in a converged summary, an explicit empty origin on a variant-qualified field proves that payload absent and narrows the recovered capture tag domain (propagating absence outward when all inner tags of a nested enum are excluded). Empty origins on unconditional fields, missing entries, or `Unknown` origins never confer validity.
5. **Independent return-tag cleanup evidence for affine closures**:
   - Return-tag evidence is handed separately to cleanup analysis: even when an affine capture fails the `Copy` requirement for recovering callable candidates, an uncalled closure can still be cleaned up using its proven active payload tags (preserved even after moving into an aggregate; empty payloads create no destructor borrows, while live payloads check their `Drop` targets).
   - Ordinary functions that merely move or return a closure need not recover callable candidates up front—they verify cleanup against incoming tags and environment origins and pass the evidence back to callers. Only actually *calling* the closure requires both code identity and matching environment state.
6. **Destructor import, per-instance isolation, and nested re-capture**:
   - If a callee destroys a received closure, destructor accesses from captured payloads import into the call summary via environment field paths (preserving outer struct field prefixes when the closure was wrapped inside a record).
   - Distinct environment instances created from the same closure definition never share capture snapshots merely because they share code identity; multiple same-type closure arguments, closures nested inside aggregate fields, and variant-qualified enum captures all maintain independent origins and conditional borrow preconditions.
   - A callee may invoke a received closure, rebind its environment, and return it with the updated return summary.
   - When an outer closure re-captures an inner closure, conditional borrow preconditions are established for the inner environment's pointer fields while keeping code identity separate (covering local re-capture, factory wrapping and return, repeated calls, inner pointer rebinding across outer calls, and factories invoking the outer closure before returning it).
   - Exit summaries preserve a borrowed closure's code identity **only** when every corresponding environment field already has a pointer exit slot—identity and updated origins are delivered together so old code is never restored without its updated environment state. Arbitrary higher-order borrow-environment contracts remain beyond this wired subset; candidates missing code identity or environment state cannot gain call permission.

| Recursive Factory Closure Scenario | Callable Candidate Recovered? | Cleanup Tag Evidence Available? | Soundness Guard |
|---|---|---|---|
| **Copyable capture layout, all present pointer fields have complete non-empty origins** | **Yes** | **Yes** | Target liveness still checked at call site; local-address escape still rejected |
| **Enum capture with variant-qualified empty origin** | **Yes** (if remaining copyable fields are complete) | **Yes** (proves that variant absent; propagates outward if all inner tags excluded) | Empty origin on an *unconditional* field never grants validity |
| **Affine (non-`Copy`) capture layout with proven return tags** | **No** (cannot recover callable candidate without Copy & full env state) | **Yes** (uncalled closure still drops exact proven active payload, even inside aggregates) | Does not grant `Copy` to affine environments |
| **Ordinary function merely moving or returning closure without calling** | Not required up front | **Yes** (verifies cleanup against incoming tags/origins and forwards evidence) | Actual invocation still requires code identity + matching environment state |
| **Missing entry or `Unknown` origin on any live pointer field** | **No** | Conservative / rejected on dependent access | Missing/unknown origin never upgrades to valid |

#### Generic Forwarding of Opaque Aggregates

Generic functions and generic closures can forward whole aggregates whose field layouts are not yet concrete:

```flurry
struct Box where T { value: T }

pure fn forward(value: Box<T>) -> Box<T> where T {
    let action = |item: Box<T>| item;
    action(value)
}
```

At the definition site, the checker verifies affine move counts on the owned value without demanding pointer-field layouts for an unconstrained type parameter `T`. At instantiation time, concrete field origins and call contracts are resolved against the instantiated type (for instance, if `T` is `*bool`, moving the underlying target before reading through the forwarded result is still rejected). Deferring layout queries neither allows double-consuming a generic value nor unfolds normal-form heads.

#### Candidate-Observation Summaries for Pattern and Handler Guards

Pattern guards and handler guards reuse standard expression evaluation order and code-origin analysis rather than relying on a scalar-only bypass:

```flurry
trait Copy {}
typealias Action = fn(bool) -> bool;
impl Copy for Action {}
struct Packet { flag: bool }
fn accept(value: bool) -> bool { value }
fn produce() -> Action { accept }

fn inspect(packet: Packet, gate: *bool) -> bool {
    packet match {
        item if do {
            let _ and produce() is action = false;
            action(gate.*)
        } => item.flag,
        _ => false
    }
}
```

- The summary preserves both the real read of `gate.*` and the callback contract of `action` (carrying `produce`'s return code origin).
- Observation structural legality is verified first, followed by ordinary memory analysis: local assignments inside an observation block may mutate only variables declared inside that block, and nested branches cannot conceal external writes. Memory summaries still never prove `Copy` or authorize backtracking—potential rejections, candidate-owner delivery, and handler forwarding remain checked by the resource layer.
- **Non-rejection proofs cover implicit `Drop`**: A helper that explicitly returns only a `bool` may still invoke `Drop` on local values, unused parameters, or captured environments on exit, so lack of explicit checks in the surface body never suffices for guard admission. Rejection analysis combines the `Drop` implementations fixed at responsibility acquisition and verifies every component that could be cleaned up. Standalone memory summaries conservatively mark aggregate constructions and non-empty capture environments without such evidence as potentially rejecting (without blanket-banning existing helpers whose destructors are proven safe). Constructing uncaptured code does not execute its body (body checks occur at call sites). Pointer-free owned locals inside observation blocks and generated return regions are wired into this check, while actual retirement still checks remaining fields, access preconditions, and drop order.

### Pointer Pattern Bindings, Failure Exits, and Multi-Candidate Scalar Pointer Proofs

#### Pointer Pattern Bindings and `let-else` Failure Exits

Memory summaries track pointer-valued pattern bindings, including computed patterns (whose new bindings carry the computed expression's origin) and `let-else` failure exits (which execute in the pre-match environment and preserve their own accesses and return origins):

```flurry
fn select(a: *bool, b: *bool) -> *bool {
    let p and p.* is true = a else {
        b.* = true;
        return b;
    };
    p
}
```

Here `select` observes `a.*`, writes `b.*` on the failure path, and may return either `a` or `b`. Callers must retain both candidate origins (not just the success branch); moving or invalidating either target prior to reading the result is caught by resource checking. These summaries neither elevate the function to P4 nor extend any target's lifetime.

#### Result-Binding Origin Association and Multi-Candidate Scalar Proofs

When a function returns a pointer directly, the verification layer binds that return path's storage origin to the result binding so entry preconditions such as `requires p.* < 255` can discharge postconditions such as `ensures result.* < 255`:

- **Tail expressions, explicit `return`, and forwarding**: Tail returns, explicit `return`s, forwarding chains, field-pointer returns, and subsequent field projections on returned pointers all preserve origin associations along with the field's owning type and index (preventing facts from an adjacent field or unrelated object from leaking across projections).
- **Version discipline**: Associations carry both origin and result-binding version stamps. Returning a different pointer, rebinding a local pointer to a different or `Unknown` origin, or mutating the target invalidates prior observations (whereas reassigning to a provably identical origin whose target has not changed preserves the observation).
- **Preserving read-only summaries**: Memory summaries also bind the result identifier to all possible return targets before analyzing postcondition reads, so adding a result contract does not turn a read-only function into an opaque call. Known local-address ranges survive across such read-only calls, while actual writes invalidate stale facts.
- **Collapsing identical candidates and merging distinct candidates**: If substituting actual arguments makes every return candidate resolve to the exact same live address and field path (for example, `choose(flag, p, p)`), the single address observation is preserved directly. Otherwise, distinct addresses or fields remain separate candidates: the verifier fetches the current valid observation for each candidate and computes the **union** of their value ranges. Subsequent operations succeed only when **every** candidate satisfies the required bound; any unknown or invalidated candidate blocks the proof (and no write-before range may be reused after a write).

#### Short-Circuit Boolean Combinations of Scalar Pointer Reads

Multiple scalar pointer reads may be combined with `and`, `or`, and `not` inside program conditions. Before entering short-circuit branches, the verifier allocates unconstrained symbolic observation identities for statically identifiable reads so combined conditions can still reference the same storage observation after control-flow merges:

- Creating a symbolic identity never executes the pointer expression, never executes short-circuited calls, and never grants memory-safety permission.
- Actual memory writes invalidate prior observations.
- Knowing `A or B` establishes only that at least one disjunct held; it never grants the numeric range of either side individually.

```flurry
typealias Byte = u8;

fn choose(flag: bool, p: *Byte, q: *Byte) -> *Byte {
    if flag { p } else { q }
}

fn read(flag: bool, p: *Byte, q: *Byte) -> Byte
where requires p.* <= 250 and q.* <= 252
{
    let selected = choose(flag, p, q);
    selected.* + 3
}
```

Without knowing which branch executes at runtime, both candidates lie within `<= 252`, proving `selected.* + 3` cannot overflow `u8`. Removing either precondition—or mutating either possible target after `choose`—causes the proof to fail. Scalar range proofs remain independent of liveness and capability checks.

```flurry
-- Logical combination boundaries:
-- 1. `and` establishes BOTH scalar observations in the true branch.
fn checked_both(p: *Byte, q: *Byte) -> Byte {
    if p.* <= 250 and q.* <= 252 {
        p.* + 3
    } else {
        0
    }
}

-- 2. Rejected: `or` proves only that at least one disjunct holds;
--    it does NOT prove `p.* <= 250` on its own.
fn rejected_disjunction_range(p: *Byte, q: *Byte) -> Byte {
    if p.* <= 250 or q.* <= 252 {
        p.* + 3
    } else {
        0
    }
}
```

| Boolean Operator on Scalar Reads | Fact Available in True Branch | Short-Circuit Soundness Rule |
|---|---|---|
| `A and B` | Both `A` and `B` hold (shared symbolic observation identity across merge) | If `A` is false, `B` never executes; symbolic identity allocation never evaluates `B` |
| `A or B` | Disjunction `A or B` holds; **neither** `A` nor `B` may be assumed individually | If `A` is true, `B` never executes; cannot borrow `A`'s range to justify `B`-dependent arithmetic |
| `not A` | Negation of `A` holds | Preserves versioned observation; invalidated immediately upon any conflicting write |

#### Aggregate Field Pointer Proofs, Selective Invalidation, and Loops

Aggregate arguments carrying field origins flow through return summaries and selective write invalidation using the exact same input-field vs. pointee-field distinction:

```flurry
struct Links { p: *Byte, q: *Byte }

fn select_link(flag: bool, links: Links) -> *Byte {
    if flag { links.p } else { links.q }
}

fn read_links(flag: bool, p: *Byte, q: *Byte) -> Byte
where requires p.* <= 250 and q.* <= 252
{
    let links = Links { p: p, q: q };
    select_link(flag, links).* + 3
}
```

Constructing `links` snapshots both field origins, and `select_link`'s full return candidate set restores the read range without copying or taking ownership of either pointee.

When a complete summary proves a call writes only to a subset of known local targets, unrelated local ranges survive:

```flurry
fn write_first(links: Links) {
    links.p.* = 255;
}

fn unchanged_second() -> Byte {
    let a: Byte = 10;
    let b: Byte = 20;
    write_first(Links { p: a.ref, q: b.ref });
    b + 3
}
```

Even though both `a` and `b` have had their addresses taken, `write_first`'s complete summary writes exclusively through `links.p` (`a`), so `b == 20` remains valid for `b + 3` while `a`'s old range `10` is invalidated. If a branch may write both fields, both targets invalidate; if *any* write target fails to map to a known local location, partial clearing is forbidden and full conservative invalidation applies. Writing through a pointer still invalidates external read caches because knowing a local target does not prove non-aliasing with all external pointers.

Inside loops, aggregate pointer calls rely on slot stability across the entire loop body:

```flurry
fn loop_read(flag: bool) -> Byte {
    let a: Byte = 10;
    let b: Byte = 20;
    let links = Links { p: a.ref, q: b.ref };
    var again = flag;
    while again {
        write_first(links);
        again = false;
    }
    b + 3
}
```

- Because `write_first` writes `a` without replacing `links.p`, `b`'s range survives the loop.
- If the loop rebinds `links.p` to `b.ref` (even textually *after* the call to `write_first`), the next iteration could write `b`. The fixed-point pre-scan iterates until the set of possibly modified paths stabilizes; replacing a pointer field or its enclosing aggregate revokes the entry origin and falls back to conservative invalidation whenever the complete target set cannot be recovered.
- Loop arguments selected by `if` or `match` (for example, `write_first(if flag { left } else { right })`) union the recovered field origins from **every** branch (invalidating targets of both `left.p` and `right.p`). If any branch's origin is `Unknown` or its pointer slot is mutated in the loop, the remaining known branches cannot be treated as a complete write set. This static origin pre-scan never executes conditions, guards, or branch code; real side effects are still processed during normal loop traversal.

#### Formal Struct Parameters Without Local Construction

Even when a struct parameter is never constructed inside the current function, the verifier reads its declared field layout (including nested structs and instantiated generic structs, without unfolding type-function normal-form heads) and forwards field-pointer observations across calls:

```flurry
fn read_selected(flag: bool, links: Links) -> Byte
where requires links.p.* <= 250 and links.q.* <= 252
{
    select_link(flag, links).* + 3
}
```

When a call precondition reads through pointer fields of an aggregate, the verifier imports current observations **after** all arguments finish evaluating: local addresses read current local storage ranges, external addresses require their evaluation-time origin versions to remain valid, and input-field paths locate the pointer slot before pointee-field paths select fields on the target. Field reads participate in short-circuit symbolic observations without executing skipped expressions or granting extra permissions.

#### Mixed Local and External Return Candidates

A single return candidate set may combine local addresses and external pointer parameters:

```flurry
fn read_mixed(flag: bool, p: *Byte) -> Byte
where requires p.* <= 252
{
    let local: Byte = 10;
    let selected = choose(flag, local.ref, p);
    selected.* + 3
}
```

The verifier retains both categories across local bindings, branch selections, function forwarding, aggregate wrappers, and field projections:

- **Reads and preconditions**: Reads merge the current local storage range with still-valid external observations; preconditions must be satisfied by **every** candidate (a bounded local value can never compensate for an unbounded external candidate).
- **Conservative writes and version expiry**: Mixed-origin proof is not a full alias-separation proof. Writing through a mixed pointer triggers conservative invalidation rather than clearing only the known local candidate. Similarly, once an external candidate's version expires, the verifier never drops that candidate to keep reasoning solely from the remaining local candidate.

```flurry
-- Rejected: writing through `selected` (which mixes local `local.ref` and external `p`)
-- triggers conservative invalidation of external observations—even if `p` is distinct from `q`
-- in some callers, alias separation between `p` and `q` is not proved here.
fn rejected_mixed_write_keeps_external(flag: bool, p: *Byte, q: *Byte) -> Byte
where requires q.* <= 252
{
    let local: Byte = 10;
    let selected = choose(flag, local.ref, p);
    selected.* = 255;
    -- Old observation `q.* <= 252` is invalidated by the mixed-origin write.
    q.* + 3
}
```

| Mixed-Candidate Operation | Candidate Set `{ local.ref, p }` Behavior | Soundness Rationale |
|---|---|---|
| **Read (`selected.*`)** | Merges current local storage range of `local` with valid versioned observation of `p` | Safe only when **every** candidate's range satisfies the downstream bound |
| **Call precondition (`requires x.* <= 252`)** | Checked independently against both `local` and `p` | Bounded local cannot hide unbounded external candidate |
| **Write (`selected.* = 255`)** | Conservative invalidation (clears `local` AND external read facts) | Mixed provenance is not a proof that `p` is disjoint from other external pointers |
| **External version expiry** | Entire candidate set becomes unable to prove external-dependent bounds | Never discards expired external candidate to reason only from `local` |

### Indirect Pointer-Slot Loads (Local and External)

#### Read-Only Functions Loading Return Addresses from Local Pointer Slots

A read-only function may load and return a pointer stored inside a local pointer slot (`**T`), and the verification layer resolves the slot's current origin step by step:

```flurry
fn load_pointer(slot: **Byte) -> *Byte {
    slot.*
}

fn read_loaded() -> Byte {
    let first: Byte = 10;
    let second: Byte = 20;
    var pointer = first.ref;
    let before = load_pointer(pointer.ref).* + 3;
    pointer = second.ref;
    let after = load_pointer(pointer.ref).* + 3;
    after
}
```

The step-by-step slot resolution rules are:

1. **Multi-level and struct-field slots**: Resolution traverses arbitrary chains of known local pointer slots as well as pointer slots stored inside struct fields, resolving to final targets that may be either local addresses or external pointers.
2. **Complete multi-branch resolution**: When a callee has multiple return paths, every single return chain must resolve completely; an unresolved intermediate chain cannot be dropped from the candidate set.
3. **Post-argument slot sampling**: Slot contents are sampled **after** all call arguments finish evaluating, so a later argument that rebinds the slot is always reflected in the resolved target.
4. **Write-free callee requirement**: This return-origin rule strictly requires the callee's complete memory summary to contain **no writes**. If the callee could write the slot before reading it—or save the old pointer before overwriting the slot—more detailed temporal ordering is required, and neither entry-time nor exit-time slot contents may be substituted directly. Loading from an external pointer slot follows the separate versioned storage model below.

#### Memory-Summary Resolution of Local Pointer Slots at Evaluation Points

Memory summaries likewise resolve local pointer slots at the current evaluation point: they look up the slot's already-established origin and then continue along the remaining indirection path:

- When an outer function forwards a read-only access through a local pointer variable, it can still export the actual external read in its boundary summary rather than losing read-only precision merely because a local slot sat in the middle.
- Ordinary variable rebinding or field replacement updates the tracked environment immediately.
- Unknown slot origins continue to reject summary export, and a local address loaded through a local pointer slot can never escape the function via this mechanism.

#### Loop Write Scanning Through Stable Local Pointer Slots

Loop pre-scanning can follow stable local pointer slots across both direct multi-level dereferences and indirect pointers returned by read-only helpers:

- At every indirection level, the scanner verifies that the storage location holding the pointer is disjoint from the loop's possible write set (and for struct-field slots, checks parent paths as well).
- Writing to the *final pointed-to target* through a stable slot invalidates only the target value's scalar facts—it does **not** automatically mark the entire pointer-slot chain as unknown.
- Conversely, if the loop directly rebinds the slot, writes a new pointer through the slot's address, or replaces an enclosing struct containing the slot, a later iteration could target a different location. The scanner recomputes until stability and falls back to conservative invalidation whenever complete candidates cannot be recovered.
- This stability check is independent of textual order inside the loop body (a rebind appearing *after* the use still affects subsequent iterations). Slots newly created inside the loop body without entry origin evidence, as well as unknown external slots, continue to require fuller inference.

#### Symbolic Observations on External Pointer Slots

External pointer slots (`slot: **Byte`) support versioned symbolic observations: each valid load obtains an independent pointer identity, and an uninvalidated observation can be reused across subsequent expressions:

```flurry
fn checked_indirect(slot: **Byte) -> Byte {
    assumes slot.*.* <= 252;
    slot.*.* + 3
}
```

Key invariants for external-slot observations:

1. **Runtime checking preserved**: `assumes` retains its runtime check; only after the check succeeds does the established range prove that `slot.*.* + 3` cannot overflow.
2. **Multi-level and short-circuit consistency**: Multi-level loads and short-circuit boolean expressions follow the same observation model—symbolic observation never executes short-circuited pointer factories and never grants storage access permissions.
3. **Write invalidation and fresh load identities**: Any potentially conflicting write invalidates the read cache, and reloading the slot obtains a fresh symbolic identity. A previously saved pointer can **never** borrow the numeric range of a newly loaded target; once an older origin expires, the verifier keeps it `Unknown` rather than silently reinterpreting it as the slot's current contents.
4. **Current wiring scope**: Intraprocedural observations, conditional derivations, and cross-call fixed indirect-read precondition passing are wired; precise external slot-write tracking remains under development.

#### Read-Only Functions Returning External Slot Pointers

When a read-only function loads and returns a pointer from an external slot, call analysis replays the per-level load types and paths recorded in the callee's summary:

```flurry
fn use_loaded(slot: **Byte) -> Byte {
    assumes slot.*.* <= 252;
    load_pointer(slot).* + 3
}
```

- The summary must supply a matching pointer-read entry for every indirection level—the slot's own address identity can never be conflated with the identity of the pointer stored inside the slot.
- Loads are resolved layer by layer **after** all arguments finish evaluating, preserving full paths across function forwarding, multi-candidate returns, and post-load field projections.
- If any candidate lacks a range bound, has an expired origin version, or targets a written slot, no other candidate's proof may be borrowed to pass the check.
- This rule continues to require a write-free complete callee summary; it does not infer entry/exit temporal ordering for functions that mutate pointer slots.

#### Multi-Level Indirect Preconditions Across Calls

Call preconditions can import caller facts along fixed multi-level pointer loads, including pointers stored inside structs and relational inequalities between two loaded values:

```flurry
fn difference(first: **Byte, second: **Byte) -> Byte
where requires first.*.* <= second.*.*
{
    second.*.* - first.*.*
}

fn checked_difference(first: **Byte, second: **Byte) -> Byte {
    assumes first.*.* <= second.*.*;
    difference(first, second)
}
```

- Pointer origins are snapshotted as each argument evaluates, while pointed-to contents are sampled after all arguments finish evaluating—so a later argument mutating a slot or target cannot rely on a pre-write range.
- Importing establishes independent depth-indexed observation identities for the callee without colliding with caller local-binding indices.
- **Applies even to writing callees**: Unlike read-only return propagation, this entry-precondition check does **not** require a read-only callee body. A callee may require an entry bound on `first.*.*` and later overwrite the slot with a new pointer; the entry proof makes no promise that the fact survives after the call, and unknown writes still conservatively invalidate post-call facts. Arbitrary indirect default computations, full indirect postcondition forwarding for writing callees, and precise slot-write ordering remain incomplete.

```flurry
fn bump_slot_target(slot: **Byte) -> **Byte {
    slot.*.* = 255;
    slot
}

-- Rejected: even though `first.*.* <= second.*.*` held before the call expression began,
-- evaluating the second argument `bump_slot_target(first)` mutates `first.*.*` before
-- `difference` samples its entry preconditions.
fn rejected_intervening_arg_write(first: **Byte, second: **Byte) -> Byte {
    assumes first.*.* <= second.*.*;
    difference(first, bump_slot_target(first))
}
```

| Phase of Call Evaluation | Pointer Origin Tracking | Pointed-To Content Sampling |
|---|---|---|
| **Argument `i` completes** | Snapshots concrete pointer origin of argument `i` | Deferred until all arguments complete |
| **Later argument `j > i` writes memory** | Cannot retroactively rewrite argument `i`'s snapshotted slot address | Invalidates pre-write numeric facts on written targets |
| **All arguments complete (callee entry)** | Maps caller origins onto depth-indexed callee observation IDs | Samples current valid facts to discharge `requires` clauses |
| **Callee returns** | Preserved only if callee satisfies read-only or pointer-storage preservation rules | Invalidated conservatively unless callee summary proves untouched |

#### Default Arguments Copying Evaluated Pointer-Slot Parameters

Default arguments that copy an already-evaluated parameter retain its explicitly recorded caller pointer origin:

```flurry
fn read_default(source: **Byte, .slot: **Byte = source) -> Byte
where requires slot.*.* <= 252
{
    slot.*.* + 3
}
```

- Chained default copies, conditional selections, and default-constructed struct pointer fields follow the same rule.
- Conditional selections require **all** candidates to satisfy the precondition; if an earlier explicit argument already wrote the target, pre-write observations cannot be revived.
- The default expression itself must still pass existing P3 stability and memory checks.
- Internally, caller and default-argument evaluation environments are strictly separated: only pointer origins explicitly tagged with the caller's environment identifier are accepted, so local binding indices inside a default expression are never misread as caller storage. Fixed-path read-only loads and read-only helper calls pass origins according to the rules below, while expressions lacking explicit origin evidence remain `Unknown`.

### Indirect Postconditions, Default-Argument Helper Loads, and Precise Scalar-Only Indirect Writes

#### Read-Only Indirect Postconditions

Postconditions on read-only functions may relate the return value to imported multi-level reads:

```flurry
fn read_indirect(slot: **Byte) -> result: Byte
where ensures result == slot.*.*
{
    slot.*.*
}

fn checked_read(slot: **Byte) -> Byte {
    assumes slot.*.* <= 252;
    read_indirect(slot) + 3
}
```

- Postcondition export follows only already-established pointer observations to locate the final scalar observation, preserving the distinction between slot address identity and loaded pointer identity at every level.
- Field projections, forwarding chains, and arithmetic bounds between two return values derived from input relations are supported under the same mechanism; every postcondition must still be proved at every return point of the callee.
- Export requires both the call and any default arguments to satisfy read-only and parameter-binding stability conditions; export never executes function calls or synthesizes new read facts. Facts belonging to a different slot, facts observed before a later argument write, or facts observed before a callee write can never be reused. Indirect exit relations for writing functions require a separate temporal model.

#### Step-by-Step Default Loads and Read-Only Default Helper Functions

Default arguments may dereference an already-evaluated pointer-slot parameter directly:

```flurry
fn read_loaded(slot: **Byte, .pointer: *Byte = slot.*) -> Byte
where requires pointer.* <= 252
{
    pointer.* + 3
}
```

Origin analysis captures the slot address when explicit arguments evaluate and reads the current slot in actual default-evaluation order (handling chained default loads and known struct fields uniformly). If an earlier argument rebinds the slot to a different pointer, the default receives the new pointer and cannot inherit the old target's range. Only read-only defaults preserving parameter-binding stability qualify; across environments, only origin-tagged pointers are delivered (never raw scalar observation indices from the default environment).

Default expressions may also obtain pointers by calling read-only helper functions:

```flurry
fn load_pointer(slot: **Byte) -> *Byte { slot.* }

fn read_via_helper(slot: **Byte, .pointer: *Byte = load_pointer(slot)) -> Byte
where requires pointer.* <= 252
{
    pointer.* + 3
}
```

- The compiler derives the default expression's complete memory summary and maps every return origin back to already-evaluated arguments across forwarding, local bindings, field loads, and multi-candidate returns (requiring matching per-level read types in the summary). Any candidate missing an origin or range blocks the precondition proof.
- This rule requires the summary to have **no writes** and **no unknown cleanups**, while still passing default P3 and parameter-binding stability checks. Note that reading external memory through a helper does **not** grant the P4 commitment required for runtime `pure fn`. Unknown summaries, arbitrary writes, and untraceable return origins stay `Unknown`.

#### Aggregate Returns from Read-Only Default Helpers and Ordinary Read-Only Calls

Both read-only default helpers and ordinary read-only calls returning pointer-bearing aggregates propagate origins **per field** rather than only for top-level pointer returns:

- For example, a function returning `Outer { link: Link { pointer: slot.* } }`—even across forwarding chains—allows callers to associate `outer.link.pointer.*` with the current target range of `slot`, consulting declared struct layout without unfolding type-function normal-form heads and without conflating the returned aggregate with an input aggregate.
- Each returned field collects its own complete candidate set independently (one field's range never justifies another field, and every candidate must be valid and in range). Pre-call argument writes, post-call target writes, and expired origin versions continue to limit proofs.
- **Orthogonality with nominal protocols**: Per-field origin records live outside the default's private evaluation environment and do not require copying caller storage into default scalar slots, yet nominal `Copy`/`Drop` obligations and default P3 proofs still apply in full—known field origins never authorize copying or dropping an aggregate.
- **Selective local write invalidation vs. mixed/external conservative invalidation**:
  - When **all** candidates for a returned field resolve to known local locations, writing through that field (directly or via a known writing callee) invalidates only those local locations, preserving ranges on unrelated locals. Multiple local candidates merge the untouched old value with the possibly written new value rather than pretending every candidate was overwritten simultaneously.
  - Whenever **any** candidate is external or unmapped, the local subset is never treated as a complete write set—full conservative invalidation applies so aliased writes cannot be missed.
- **Default-argument aggregate preparation for precise call writes**: Precise call-write analysis prepares default aggregate pointer fields in declaration order (so a default factory returning `Link { pointer: p }` lets the callee write `link.pointer` or lets a subsequent default read `link.pointer`, selectively invalidating only mapped local targets once all candidates resolve locally; indirect slot-load write paths remain under the scalar-only rule below).

```flurry
struct IndirectLink { pointer: *Byte }
struct OuterLink { link: IndirectLink }

fn build_outer(slot: **Byte) -> OuterLink {
    OuterLink { link: IndirectLink { pointer: slot.* } }
}

fn forward_outer(slot: **Byte) -> OuterLink {
    build_outer(slot)
}

-- Valid: per-field indirect origin flows through `build_outer` and `forward_outer`
-- so `outer.link.pointer.*` inherits the valid observation of `slot.*.*`.
fn read_forwarded_outer(slot: **Byte) -> Byte {
    assumes slot.*.* <= 252;
    let outer = forward_outer(slot);
    outer.link.pointer.* + 3
}

struct PairLinks { left: IndirectLink, right: IndirectLink }

-- Rejected: a range bound on `left_slot.*.*` applies strictly to `pair.left.pointer.*`
-- and can never be borrowed to prove arithmetic on `pair.right.pointer.*`.
fn rejected_cross_field_range(left_slot: **Byte, right_slot: **Byte) -> Byte {
    assumes left_slot.*.* <= 252;
    let pair = PairLinks {
        left: IndirectLink { pointer: left_slot.* },
        right: IndirectLink { pointer: right_slot.* },
    };
    pair.right.pointer.* + 3
}
```

#### Loop Pre-Scanning Through Read-Only Aggregate Factories and Saved `Tuple`s

Loop write pre-scanning traces directly through temporary aggregates returned by read-only factories—such as `write(make(p))` or `make(slot).link.pointer.* = value`:

- Returned field summaries map onto explicit arguments, indirect loads verify local slot stability at every level, and nested fields compose paths—so callers need not hoist temporary aggregates into local bindings just to preserve ranges on disjoint storage.
- If the loop rebinds an origin pointer or overwrites its slot through an address (regardless of textual order relative to the use), expanding the loop's possible write set revokes that evidence. Unknown calls, writing or unknown-cleanup factories, unresolved default origins, and unstable slots remain conservative.
- **Saved `Tuple`s in loops**: Saved `Tuple` values (including tuples stored inside struct fields) also contribute their pointer element origins. Because the current program-location representation does not assign a dedicated element location kind to tuple positions, invalidation tracks the tuple's enclosing **storage prefix**: replacing the tuple or its parent aggregate revokes the tuple's element origins, whereas writing a disjoint sibling field in the parent struct need not revoke them. This preserves `Tuple`'s normal-form head without reinterpreting `Tuple` as a nominal struct.

```flurry
fn make_indirect_link(slot: **Byte) -> IndirectLink {
    IndirectLink { pointer: slot.* }
}

-- Temporary aggregate returned by a read-only factory inside a loop:
-- `make_indirect_link(p.ref).pointer.* = 255` resolves directly to `a` through stable slot `p`,
-- preserving `b == 20` without needing to hoist the temporary aggregate into a local variable.
fn loop_temporary_factory_write(flag: bool) -> Byte {
    var active = flag;
    var a: Byte = 10;
    let p = a.ref;
    let b: Byte = 20;
    let exposed = b.ref;
    while active {
        make_indirect_link(p.ref).pointer.* = 255;
        active = false;
    }
    b + 3
}

struct TupleHost {
    pair: Tuple<*Byte, *Byte>,
    counter: Byte,
}

-- Storage-prefix invalidation for saved Tuples inside a struct:
-- mutating disjoint sibling field `host.counter` preserves `host.pair`'s pointer element origins,
-- whereas replacing `host.pair` (or `host` as a whole) revokes them.
fn loop_tuple_sibling_write(flag: bool) -> Byte {
    var active = flag;
    var a: Byte = 10;
    let b: Byte = 20;
    let exposed = b.ref;
    var host = TupleHost { pair: (a.ref, b.ref), counter: 0 };
    while active {
        host.counter = 1;
        host.pair.0.* = 255;
        active = false;
    }
    b + 3
}
```

#### Retaining Direct Input-Pointer Origins Across Scalar-Only Writes

Functions that perform scalar writes can still preserve **direct input-pointer address origins** in returned aggregates:

- For example, if `set(p)` writes `p.*` and returns `Link { pointer: p }`, the caller retains the knowledge that `result.pointer` still points to `p`'s storage location, **while the pre-write numeric range on `p.*` is invalidated**. Subsequent arithmetic on `result.pointer.*` requires post-call facts or a checked `assumes`.
- Direct address paths do not read pointer slots; indirect paths require the pointer-storage preservation proof described below. Ordinary pointer returns and aggregate field returns share the same path resolution and complete-candidate checking.

#### Precise Indirect Call Writes and Loop Pre-Scanning for Scalar-Only Summaries

An important subset of indirect call writes admits precise local invalidation:

1. **Preconditions for precise scalar-only indirect writes**:
   - Every write in the callee's complete memory summary targets only `bool` or fixed-width integer types (proving the call cannot overwrite any pointer slot along the indirection chain), with no unknown cleanups.
   - Any default arguments preserve both storage and prepared-parameter binding stability.
   - After all explicit arguments evaluate, resolving every slot chain that has matching per-level read types in the summary yields **exclusively known local final targets**.
2. **Post-argument slot sampling**: If a later explicit argument rebinds a pointer slot to a different target, the callee's write targets the *rebound* location (invalidating the new target rather than mistakenly invalidating only the old target).
3. **Conservative fallback**: If any write target is unknown, includes an external candidate, or the summary permits overwriting pointer storage or running unknown cleanups, the entire call falls back to conservative invalidation. This rule does not constitute a general temporal specification for pointer-slot mutation.
4. **Loop pre-scanning**: Loop pre-scans also resolve scalar-only indirect call writes whenever every local slot level is disjoint from the loop's possible write set. Rebinding a slot, writing through a slot address, or introducing an unknown external candidate immediately revokes the precise mapping on fixpoint re-check; the pre-scan never executes the callee and never mistakes a single iteration's slot contents for a whole-loop invariant.

#### Default Arguments Loading Stable Slots in Loops and Default-Only Field Dependencies

Read-only default arguments may load targets from stable slots and forward them to subsequent default arguments inside loops:

```flurry
typealias Byte = u8;

fn write(slot: **Byte, .target: *Byte = slot.*) {
    target.* = 255;
}

fn checked(flag: bool) -> Byte {
    var active = flag;
    var a: Byte = 10;
    let p = a.ref;
    let b: Byte = 20;
    let exposed = b.ref;
    while active {
        write(p.ref);
        active = false;
    }
    b + 3
}
```

Because `.target = slot.*` reads only the stable local slot `p`, the write set resolves strictly to `a`, so `b == 20` remains valid for `b + 3` even though `b.ref` was taken into `exposed`. Multi-level loads and chained defaults compose in preparation order; if the loop mutates `p` or the default has multiple candidates, all candidates are recomputed and unioned. Defaults that mutate prepared bindings, have incomplete origins, or have unknown cleanups stay conservative.

Aggregate fields referenced **only** by default expressions still count as real call dependencies even if the callee body never mentions the aggregate parameter directly:

```flurry
struct Holder { slot: **Byte }

fn write_holder(holder: Holder, .target: *Byte = holder.slot.*) {
    target.* = 255;
}
```

Calling `write_holder(Holder { slot: p.ref })` inside a loop maps `holder.slot` back to the caller and applies the exact same stable-slot check. The same preparation rules extend to aggregate fields returned by default-assisted factories:

```flurry
struct Link { pointer: *Byte }

fn make_link(slot: **Byte, .target: *Byte = slot.*) -> Link {
    Link { pointer: target }
}
```

In a loop, `make_link(p.ref).pointer.* = 255` resolves cleanly to the target of stable slot `p`, handling nested returned fields, explicit `.target` overrides, and all conditional default candidates uniformly (while still including any scalar writes performed by the callee itself in the loop write set, and revoking the origin if `p` is rebound or overwritten via an alias).

#### Pointer-Storage Preservation Proofs for Returned Indirect Pointers

Returned indirect pointers—including pointer fields inside returned aggregates—can likewise leverage **pointer-storage preservation**:

- When a callee's complete summary writes exclusively `bool` or fixed-width integers and has no unknown cleanups, it is proved incapable of overwriting any pointer slot along a resolvable slot chain.
- Consequently, loading the pointer before a scalar write and loading it after a scalar write refer to the same address origin (usable both outside loops and inside loops such as `set(slot).* = value` or writes through returned aggregate fields, subject to per-level loop slot stability).
- **Address origin only, never stale scalar facts**: Pointer-storage preservation recovers the target *address* only—it never preserves pre-write numeric value facts. If a scalar write sets a `Byte` to `255`, an earlier `<= 252` bound is invalidated and cannot prove `result.* + 3` without fresh post-call facts or a checked `assumes`. Summaries that overwrite pointer slots or lack a storage-preservation proof remain excluded.

```flurry
fn overwrite_and_return(slot: **Byte) -> *Byte {
    slot.*.* = 255;
    slot.*
}

-- Rejected: pointer-storage preservation proves the returned `*Byte` still points to the same
-- storage address, but the pre-call bound `<= 252` was invalidated by `slot.*.* = 255`.
fn rejected_stale_range_after_scalar_write(slot: **Byte) -> Byte {
    assumes slot.*.* <= 252;
    let p = overwrite_and_return(slot);
    p.* + 3
}

-- Valid: re-establishing a fresh checked bound after the scalar write allows `p.* + 3`.
fn valid_rechecked_after_scalar_write(slot: **Byte) -> Byte {
    let p = overwrite_and_return(slot);
    assumes p.* <= 252;
    p.* + 3
}
```

#### Summary Matrix of Indirect Pointer-Slot Rules

| Analysis Path | Callee Write Allowance | Slot Location | Post-Call Address Origin | Post-Call Scalar Value Facts | Loop Pre-Scan Support |
|---|---|---|---|---|---|
| **Read-only local slot return** (`load_pointer(pointer.ref)`) | None (write-free summary) | Known local slot chain | Resolved per level after all args | Preserved for untouched targets | Yes, when every slot level is disjoint from loop writes |
| **Read-only external slot return** (`load_pointer(slot)`) | None (write-free summary) | External `**T` slot | Replayed via per-level read types in summary | Reuses still-valid versioned observations | No (external unknown slot stays conservative) |
| **Multi-level indirect precondition** (`difference(first, second)`) | Any (entry facts only) | Local or external fixed chains | Snapshotted per arg; content sampled post-args | No post-call preservation promise if callee writes | N/A (entry check at call site) |
| **Scalar-only indirect write** (`write(p.ref)` / `write_holder`) | Only `bool` or fixed-width integers; no unknown cleanup | Local slot chains resolving exclusively to local targets | Preserved (pointer storage cannot be overwritten) | Invalidated strictly for mapped local targets | Yes, when every local slot level stays disjoint from loop writes |
| **Pointer-storage preservation return** (`set(slot).*`) | Only `bool` or fixed-width integers; no unknown cleanup | Resolvable local slot chain | Preserved across scalar writes | Invalidated on written targets (must re-establish) | Yes, when every local slot level stays disjoint from loop writes |
| **Arbitrary pointer-slot write or unknown cleanup** | Writes pointers or unknown cleanup | Any | Conservative (`Unknown`) | Conservative full invalidation | Conservative full invalidation |

### Origin-Preserving Whole-Slot Reassignment in Direct Handler Arms

For a **guard-free, non-suspending direct handler arm**, whole-slot reassignment of a captured aggregate is permitted when the callee's complete summary proves field by field that every captured pointer field still originates from the exact same input field across all completion paths:

```flurry
struct State { target: *bool, next: bool }

fn advance(state: State) -> State {
    State { target: state.target, next: not state.next }
}

-- Contrast: a field-swapping helper does NOT preserve per-field origin identity,
-- even though both fields share the exact same type `*bool`.
struct DualState { left: *bool, right: *bool }

fn swap_fields(state: DualState) -> DualState {
    DualState { left: state.right, right: state.left }
}

-- Inside a guard-free, non-suspending direct handler arm:
--   `state = advance(state)`      -> Valid (field `target` originates strictly from `state.target` on all paths).
--   `dual = swap_fields(dual)`    -> Rejected (`left` originates from `right`, violating per-field identity).
```

Inside a qualifying direct handler arm, `state = advance(state)` preserves `state.target`'s original pointer origin while updating `state.next`. This rule is bounded by strict safety conditions:

| Requirement or Exclusion | Normative Rule |
|---|---|
| **Field-by-field origin proof** | Every pointer field must be proved to come from the exact same original input field on **every** completion path; merely having the same field type or "still holding some pointer on exit" is never sufficient |
| **Disallowed origin patterns** | Swapping two pointer fields, producing multiple candidate origins, introducing a local origin, or relying on an unresolved summary all fail the proof |
| **Orthogonal resource rules** | Satisfying origin preservation does not waive `Copy`, move, borrow, or `Drop` checks on the reassigned slot |
| **Restricted to checked arms** | The proof authorizes writes **only** inside checked arms—it never authorizes the handler installer to rebind the capture slot while the handler is active and never authorizes taking the address of the capture slot |
| **Guards and suspension excluded** | Guard failure may exit before restoring a write, and effect suspension may expose intermediate states to another handler; both require stronger writeback contracts and are excluded here |
| **Variant-conditioned & cross-suspension writebacks** | Variant-conditioned fields and general cross-suspension writebacks are not automatically admitted by this rule |
| **Multi-arm installation aggregation** | Multiple arms within the same handler installation (different pattern arms for one effect operation or arms for different operations) may each supply an independent origin-preservation proof. The checker collects all arm proofs before validating the entire installation scope: a valid proof in one arm never legalizes an unknown write in another arm, nor does it grant writeback permission to the installer's body or to any guard |

```flurry
effect tick() -> bool;
effect reset() -> bool;

fn keep_target(state: State) -> State {
    State { target: state.target, next: false }
}

-- Valid multi-arm direct handler installation:
-- both `tick` and `reset` arms are guard-free, non-suspending, and prove field-by-field
-- origin preservation (`state.target` originates strictly from `state.target` on all paths).
fn run_direct_handler(flag: *bool) -> bool {
    var state = State { target: flag, next: false };
    do {
        tick()#
    }# {
        tick() => {
            state = advance(state);
            state.target.*
        },
        reset() => {
            state = keep_target(state);
            state.target.*
        },
    }
}

-- Rejected: adding a guard on a handler arm disqualifies the guard-free direct-arm rule
-- because guard failure can exit or forward before writeback completes.
fn rejected_guarded_handler(flag: *bool, allow: bool) -> bool {
    var state = State { target: flag, next: false };
    do {
        tick()#
    }# {
        tick() if allow => {
            state = advance(state);
            state.target.*
        },
        tick() => state.target.*,
    }
}
```

#### Checklist for Direct Handler Arm Writeback Admission

Before admitting a whole-slot reassignment `slot = f(slot)` inside a handler installation, the verifier confirms every condition in the following checklist:

1. **No arm guard**: The arm carries no guard expression that could fail after partial evaluation or before writeback restoration.
2. **No effect suspension**: The arm executes directly to completion without suspending and exposing intermediate captured state to an outer handler.
3. **Complete per-field identity proof**: Every pointer field in the reassigned slot is proved to originate from the exact same input field on every completion path of `f` (no swaps, no multi-candidate ambiguity, no local origins, and no unresolved summary).
4. **Installation-wide scope check**: Every other arm in the same handler installation passes its own proof independently, and neither the installer body nor any guard attempts to rebind or take the address of the capture slot.
5. **Standard resource clearance**: The reassignment still satisfies all `Copy`, move, borrow-liveness, and `Drop` rules independently of origin preservation.

### Cross-Chapter Integration Map

The memory-effect model interacts directly with the surrounding resource-management and verification specifications:

| Related Specification | Interaction with Memory Effects |
|---|---|
| [Memory Views](memory-views.md) | Defines `'cell`, `'refcell`, `'reach`, `'call_view`, `AsCell`, and named `spec fn` views consumed as operands by `read`, `write`, `kill`, `move`, and `connect` |
| [Reachability and Validity](reachability.md) | Governs `&view T` return dependencies, `G_D` edge liveness vs. `LayoutStable`, and invalidation when `kill` or `enum` `write` fires |
| [Drop Elaboration](drop-elaboration.md) | Supplies the exact cleanup actions whose effects (`'drop_outcomes` and destructor-imported writes) enter every function's complete memory summary |
| [Contracts, Inference, and Verification](contracts-and-verification.md) | Connects `requires`, `ensures`, `asserts`, `assumes`, and three-valued (`True` / `False` / `Unknown`) checking to the fact store $\mathcal{F}$ |
| [Runtime Purity](runtime-purity.md) | Maps P0–P4 purity tiers directly onto allowed memory-effect footprints (e.g., `pure fn` / P4 forbidding `system()` and external mutation) |
| [Receiver Adaptation](../type/receiver-adaptation.md#5-ascell-target-guided-adaptation-for-builtinmemoryview) | Specifies shallowest-layer `AsCell` target-guided adaptation for `MemoryView` operands without implicit dereferencing or `'cell` fallback |
| [HO-DOSL NIR Verification Proposal](../proposal/0012-ho-dosl-nir-verification.md) | Details the formal HO-DOSL architecture unifying `MemoryView`, `CapFact`, higher-order `CallSpec` projection, and $G_R / G_D$ on Normalized IR |
