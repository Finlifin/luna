# Proposal 0012 — HO-DOSL: Higher-Order Decidable OSL Projection on NIR and Refactoring of the `verification` Built-In Package

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/proposal/0012-ho-dosl-nir-verification.md)

2026-12-19 · Prototype implementation and design review · Targeted at the pure-FCU compilation pipeline (`fcu_elab` / `fcu_verify` / `.flimg`) and `library/verification`, building directly on [Resource Management](../resource-management/index.md) and the [Program Verification Design Vision](../program-verification/design-vision.md).

**Current Scope.** This proposal introduces **HO-DOSL (Higher-Order Decidable Outcome Separation Logic Projection on NIR)**—a unified, orthogonal, polynomial-time decidable algebraic core that restructures memory views, capability constraints, higher-order callback specifications, and the `verification` built-in package boundary in Flurry's `safe` tier (see [Safety Tiers](../program-verification/safety.md)), while preserving an exact, lossless 1-to-1 embedding into the future IIR `verified`-tier full Outcome Separation Logic (OSL) with fractional permissions ($p \mapsto\{\pi\} v$; see [Lean OSL Formalization](../program-verification/lean-osl.md)).

---

## 1. Motivation and Structural Problems to Solve

Flurry's NIR `safe` verifier already maintains two core static graphs—the resource graph $G_R$ (ownership, generations, containment, initialization, and partial moves) and the dependency graph $G_D$ (liveness, layout stability, and reachability edges)—and has incrementally integrated specification primitives including `carried_view`, `reach_subset`, `reach_static`, `separated`, `repeatable`, `nonescaping_args`, `ghost.mutability`, and `ghost.alignment` (see [Memory Views](../resource-management/memory-views.md), [Memory Effects](../resource-management/memory-effects.md), [Reachability](../resource-management/reachability.md), and [Contracts and Verification](../resource-management/contracts-and-verification.md)).

As standard-library and ecosystem higher-order APIs—most notably `OptionalOps`, `ErrorResultOps`, `Iterator`, `std.sync`, and `std.mem`—are authored in final-design Flurry rather than simplified subsets, four structural limitations surface:

1. **Conservative Pollution of Higher-Order Effects and Reachability**
   Without first-class syntax to project a callback invocation's memory effects and returned reachability view, higher-order combinators such as `OptionalOps.map` and `ErrorResultOps.map` are forced to declare worst-case over-approximations:

   ```flurry
   outcomes modify(carried_view(self), carried_view(f), .heap, .external)
       and connect(carried_view(self), .external)
       and system()
   ```

   Because this upper bound unconditionally claims `.heap`, `.external`, and `system()`, passing an entirely pure closure such as `|x: i32| x + 1` still pollutes the call site with external mutation and system effects. That breaks P4 runtime purity (see [Runtime Purity](../resource-management/runtime-purity.md)), blocks dead-code and alias optimizations, and degrades local borrowing precision for every caller of standard combinators.

2. **Fragmented Ad-Hoc Predicates Without a Shared Lattice Algebra**
   Previously, `reach_subset`, `reach_static`, `separated`, and `ghost.*` each maintained separate data structures and isolated checking branches. Because no shared view-inclusion lattice connected them, obvious algebraic consequences failed to discharge:
   - Knowing `sub_view(a, b)` and `separated(b, c)` could not deduce `separated(a, c)`;
   - Knowing `sub_view(a, b)` and `b.ghost.mutability == .writable` could not propagate write capability downward to `a`;
   - Adding each new view relationship required bespoke pairwise rules in the verifier rather than a single closure solver.

3. **Function-Call Syntax Holes in Specification Combinators**
   Free-function forms like `carried_view(x)` do not scale cleanly to higher-order invocations. Extending that pattern to `call_outcomes(f, a1, ...)` or `call_view(f, a1, ...)` would force the specification layer to add ad-hoc variadic compiler special cases that bypass ordinary call elaboration and type checking—directly violating Flurry's general-mechanism design principle. By contrast, Flurry's native postfix take-view syntax (`expr'view`) attaches directly to any ordinarily type-checked expression or call.

4. **Inverted Built-In Package Responsibilities**
   Specification and verification primitives—`MemoryView`, `MemoryEffect`, `AsCell`, `read`/`write`/`kill`/`move`/`connect`/`system`, `separated`, `repeatable`, and `nonescaping_args`—historically lived in `library/builtin/protocols/{memory,resources}.fl`, while `library/verification` remained an empty placeholder. This blurred the boundary between core value semantics (`Once`, `Linear`, `Clone`, `Copy`, `Drop`) and program verification specifications, preventing a clean layered sysroot architecture.

---

## 2. Author-Confirmed Core Design Decisions

### 2.1 Unified Postfix Take-View Syntax (`expr'view`) — Zero Variadic Hacks, Zero Type-System Holes

Extending Flurry's native postfix take-view mechanism (already used by `'cell`, `'refcell`, `'old`, `'unfold`, and `'fold`), HO-DOSL introduces three specification-layer view projections. They supersede `carried_view(x)` and permanently eliminate any need for variadic pseudo-functions such as `call_outcomes(f, ...)` or `call_view(f, ...)`:

| Syntax | Spec Type | Semantics |
|---|---|---|
| `x'reach` | `MemoryView` | Projects the union of external dependency views currently carried by value `x` (excluding `x`'s own storage slot). Scalars and pure values proven to carry no external references simplify directly to `empty_view()`. Opaque generic parameters, raw pointers, or callbacks of unknown provenance remain abstract `Reach(x)` and are never silently treated as empty. |
| `f(a1, ...)'call_outcomes` | `MemoryEffect` | Projects the memory-effect specification of the call expression `f(a1, ...)`. The inner call `f(a1, ...)` undergoes **complete, standard call elaboration and type checking** (arity, argument types, generic instantiation, trait bounds, and return type—zero type-system holes). In specification context, `f` is **not executed** and **none of the affine arguments `a1, ...` are consumed**. |
| `f(a1, ...)'call_view` | `MemoryView` | Projects the external reachability view carried by the return value of `f(a1, ...)`. Like `'call_outcomes`, the inner call passes through full standard type checking with zero runtime execution and zero affine consumption. |

**Elaboration and Non-Consumption Boundary:**

Because the inner expression of `f(a1, ...)'call_outcomes` and `f(a1, ...)'call_view` is type-checked as a real call expression before specification lowering, ill-typed projections are caught deterministically at elaboration time (`E6xxx`):

```flurry
-- Rejected at elaboration time: `f` expects `i32`, not `bool`, so the spec projection fails normal call checking
fn bad_projection(x: bool, f: %c fn(i32) -> i32) -> i32
where
    c: Type.vars.Closure,
    outcomes f(x)'call_outcomes, -- ERROR: type mismatch `bool` vs `i32`
{
    0i32
}
```

Conversely, referencing an affine (`Once`) parameter inside a specification projection does NOT move or consume that parameter in the function body:

```flurry
-- Valid: `value` is affine (`Once`); projecting `f(value)'call_outcomes` and `f(value)'call_view`
-- does not consume `value`, so the runtime body can still move `value` into `f(value)` once.
pub fn apply_once(value: T, f: %c fn(T) -> U) -> &f(value)'call_view U
where
    T,
    U,
    c: Type.vars.Closure,
    outcomes f(value)'call_outcomes,
{
    f(value)
}
```

**Type-Safe Higher-Order Container Methods:**

For `OptionalOps<T>.map(self, f: %c fn(T) -> U)`, `self` has type `?T` whereas `f` expects `T`. Binding the unwrapped payload via `match` inside both the return reachability annotation `&(...)` and the `outcomes` clause keeps types 100% exact while giving the `null` branch an exact empty effect and empty view:

```flurry
fn map(self, f: %c fn(T) -> U)
    -> &(self match { value? => f(value)'call_view, null => empty_view() }) ?U
where
    U,
    c: Type.vars.Closure,
    outcomes self match {
        value? => f(value)'call_outcomes,
        null => empty_effect(),
    };
```

The identical pattern extends directly to `ErrorResultOps`, matching the success payload against the error arm so that error-carrying results propagate only their existing error view (`e'reach`) with zero callback execution:

```flurry
fn map(self, f: %c fn(T) -> U)
    -> &(self match {
        value! => f(value)'call_view,
        error _ as e => e'reach,
    }) !E U
where
    U,
    c: Type.vars.Closure,
    outcomes self match {
        value! => f(value)'call_outcomes,
        error _ => empty_effect(),
    };
```

This eliminates conservative `.external`/`system()` upper bounds across both native optional and error-qualified combinators.

### 2.2 Non-Keyword Provenance Root `.immortal` and the Complete Root Lattice

Because `static` is a reserved language keyword (`kw_static`), `.static` is forbidden as a symbol literal. HO-DOSL introduces the non-keyword provenance root **`.immortal`** to denote the upper bound of storage independent of the active call stack that lives for the entire program lifetime. The complete set of seven provenance roots and their lattice ordering is:

```text
                .immortal
                 /      \
          .constant    .global

Independent classification roots: .local   .heap   .tls   .external
```

**Normative Root Containment Rules:**

| Root Relationship | Holds? | Rationale |
|---|---|---|
| `.constant ⊆ .immortal` | Yes | Immutable program-lifetime read-only data (e.g., string literals, `const` tables) outlives every stack frame. |
| `.global ⊆ .immortal` | Yes | Static global storage (`static` items) lives for the entire process lifetime independent of stack frames. |
| `.local ⊆ .immortal` | **No** | Stack-frame locals are destroyed on function return and MUST NOT satisfy `reach_static`. |
| `.heap ⊆ .immortal` | **No** | Heap allocations may be deallocated before program termination; only immortal roots outlive all deallocations unconditionally. |
| `.tls ⊆ .immortal` | **No** | Thread-local storage is bound to thread lifetime, not process lifetime, and cannot safely escape across thread exit. |
| `.external ⊆ .immortal` | **No** | Foreign or opaque external storage carries no lifetime guarantee and may be invalidated externally. |

In specification contexts, `.immortal` has type `MemoryView` identically to the other six provenance roots and lowers to `body_ir::MemoryRootKind::Immortal`.

### 2.3 Migrating Verification Primitives to `library/verification` and the Strictly Acyclic Sysroot DAG

Following the acyclic layering convention established by `library/attrs` (`attrs/bindings.fl`), the sysroot package dependency DAG is updated to:

```text
attrs <- verification <- builtin <- meta <- build <- std
```

**Package Responsibilities and Boundary Contracts:**

- **Default Prelude Injection**: `verification.prelude` is already one of the five automatically imported built-in preludes (`builtin`, `meta`, `build`, `attrs`, `verification`; never injected into `verification` itself). Consequently, `builtin`, `meta`, `build`, `std`, and all user packages use every memory-view, memory-effect, and callback-contract primitive directly without manual imports.
- **Centralized Raw Builtin Binding Layer (`library/verification/bindings.fl`)**: Serves as the sole legal home for raw compiler symbols `.MemoryView'builtin`, `.MemoryEffect'builtin`, `.bool'builtin`, `.str'builtin`, `.usize'builtin`, and `.mem_*'builtin`. All other files inside `library/verification` and every downstream package refer exclusively to the named bindings exported here, strictly upholding the rule against raw `.symbol'builtin` usage at call sites.
- **Memory Specification Module (`library/verification/memory.fl`)**:
  - `AsCell` trait and built-in implementations for `MemoryView`, `*T`, `str`, and `?T`;
  - Six atomic memory effects: `read`, `write`, `kill`, `move`, `connect`, and `system`;
  - Effect and view combinators: `modify`, `empty_effect`, `empty_view`, and `union_view`;
  - The two core relational primitives: `sub_view` and `separated`;
  - Low-level pointer specification helpers: `ptr_from_addr` and `spec_ptr_cast`;
  - Pure library `spec fn` sugar: `reach_subset` and `reach_static`.
- **Callback Contract Module (`library/verification/contracts.fl`)**: Hosts callback contract predicates `repeatable` and `nonescaping_args` (and related contract helpers).
- **Retained in `library/builtin/protocols/resources.fl`**: `Once`, `Linear`, `Clone`, `Copy`, and `Drop` remain in `builtin.protocols.resources` because they define core value semantics, ownership, and cleanup protocols rather than program-verification specifications.

---

## 3. The Four Orthogonal Subsystems of HO-DOSL

### Core 1: Unified `MemoryView` Lattice Algebra and Polynomial-Time Relational Closure Solver

Every view expression in the verifier normalizes into a single canonical algebraic representation `ViewTerm`:

```text
ViewTerm ::= Empty
           | Union(ViewTerm*)
           | Cell(Place)
           | RefCell(Ptr, Range?)
           | Reach(Value)                  -- x'reach
           | Abstract(spec_fn, recv, args) -- symbolic view across encapsulation / trait boundaries
           | CallView(call_site)           -- f(a1, ...)'call_view
           | Root(.constant | .global | .immortal | .tls | .heap | .local | .external)
```

**Canonicalization Invariants:**

- `Union([])` collapses to `Empty`; `Union([v])` collapses to `v`.
- Nested `Union` terms are flattened, deduplicated, and sorted by canonical term order so structural equality is deterministic.
- `Reach(x)` simplifies to `Empty` only when `x`'s type is statically proven to carry no external references (such as pure scalars or structs recursively composed of pure scalars); opaque type variables `T`, pointers `*T`, and opaque closures preserve `Reach(x)`.

The verifier retains **exactly two** core relational primitives, both discharged by a single polynomial-time closure solver (`ViewRelationSolver`):

#### 1. Inclusion Relation `sub_view(a, b)` (a ⊆ b)

The solver computes transitive inclusion closure over the active finite set of `ViewTerm` nodes in the function context ($O(V^3)$ worst-case on small per-function term graphs, typically near-linear via adjacency bitsets):

| Law | Rule |
|---|---|
| **Reflexivity** | $a \subseteq a$ |
| **Transitivity** | $a \subseteq b \land b \subseteq c \implies a \subseteq c$ |
| **Bottom Element** | $\emptyset \subseteq v$ for every view $v$ |
| **Union Left (Universal)** | $a_1 \cup a_2 \subseteq b \iff a_1 \subseteq b \land a_2 \subseteq b$ |
| **Union Right (Sufficient)** | $a \subseteq b_1 \lor a \subseteq b_2 \implies a \subseteq b_1 \cup b_2$ |
| **Root Lattice** | `.constant` $\subseteq$ `.immortal` and `.global` $\subseteq$ `.immortal` |
| **Concrete Base Containment** | Field projections and sub-ranges under the same root belong to their parent region: $R(\rho, g, \pi \cdot f) \subseteq R(\rho, g, \pi)$ and $R(\rho, g, [b', e')) \subseteq R(\rho, g, [b, e))$ whenever $b \le b' \land e' \le e$ |

#### 2. Separation Relation `separated(a, b)` (a ⊥ b)

| Law | Rule |
|---|---|
| **Symmetry** | $a \perp b \iff b \perp a$ |
| **Empty Neutrality** | $\emptyset \perp v$ for every view $v$ |
| **Union Decomposition** | $(a_1 \cup a_2) \perp b \iff a_1 \perp b \land a_2 \perp b$ |
| **Downward Monotonicity** | $a \subseteq a' \land b \subseteq b' \land a' \perp b' \implies a \perp b$ |
| **Concrete Base Separation** | Distinct local stack slots; distinct `static` globals; a direct local stack slot vs. any incoming parameter or global root; distinct non-overlapping fields of the same `struct`; provably disjoint index ranges on the same buffer; and explicit signature assumptions `requires separated(p, q)` |

**Concrete Base Separation and Downward Monotonicity Derivation Example:**

Suppose a function owns a struct `pair` with two distinct fields `left: i32` and `right: i32`, and receives a pointer `p` with precondition `requires sub_view(p, pair.left.ref)`:

1. Concrete base separation records `pair.left` $\perp$ `pair.right` (distinct non-overlapping fields of the same `struct`).
2. The precondition supplies `sub_view(p, pair.left.ref)` ($p \subseteq \text{pair.left}$), and reflexivity gives $\text{pair.right} \subseteq \text{pair.right}$.
3. Applying downward monotonicity ($p \subseteq \text{pair.left} \land \text{pair.right} \subseteq \text{pair.right} \land \text{pair.left} \perp \text{pair.right}$) yields `separated(p, pair.right.ref)` in a single closure step without any user lemma.

**Strict Default-Deny Soundness (`E7307`):**

Views of unknown provenance or without an explicit derivation in the closure graph are never silently assumed separated. Passing two potentially aliasing pointers to a function requiring `separated(p, q)` triggers `E7307`:

```flurry
pub fn swap_disjoint(a: *i32, b: *i32) -> void
where
    requires separated(a, b)
        and a.ghost.mutability == .writable
        and b.ghost.mutability == .writable,
    outcomes modify(a, b),
{
    let tmp = a.*;
    a.* = b.*;
    b.* = tmp;
}

pub fn rejected_alias_call(p: *i32, q: *i32) -> void
where
    requires p.ghost.mutability == .writable
        and q.ghost.mutability == .writable,
    outcomes modify(p, q),
{
    -- REJECTED (E7307): no `separated(p, q)` evidence in ViewRelationSolver
    swap_disjoint(p, q);
}
```

**Eliminating Hard-Coded Compiler Special Cases:**

`reach_subset` and `reach_static` require zero dedicated compiler intrinsics; they are defined directly in `library/verification/memory.fl` as pure library `spec fn` sugar over `sub_view` and `'reach`:

```flurry
pub spec fn reach_subset(value: T, bound: U) -> bool where T, U {
    sub_view(value'reach, bound'reach)
}

pub spec fn reach_static(value: T) -> bool where T {
    sub_view(value'reach, .immortal)
}
```

Signature collection and call-site obligation checking lower both forms uniformly to `sub_view` (`SubView` / `SubViewRoot` guarantees) and discharge them through `ViewRelationSolver`.

---

### Core 2: Discrete Capability Lattice `CapFact` (No Fractional Arithmetic, Preserving Sequential Mutable Aliasing)

HO-DOSL unifies the previously separate `ghost.mutability` and `ghost.alignment` checks into a single discrete capability representation `CapFact(ViewTerm, CapKind)` managed by `CapStore`:

```text
CapKind ::= ReadOnly
          | Writable        -- Lattice order: Writable ⊑ ReadOnly (writable implies readable)
          | Align(N)        -- N is a positive power of two; Align(M) ⊑ Align(N) iff M >= N
```

**Downward Inheritance Rules (and Explicit Alignment Boundary):**

1. **Access Permissions Propagate Downward Along `sub_view`**:
   Whenever `cap` is `ReadOnly` or `Writable`, if `CapStore` holds `CapFact(v_sup, cap)` and `ViewRelationSolver` proves `sub_view(v, v_sup)`, then `CapStore` automatically deduces `CapFact(v, cap)` (and via `Writable ⊑ ReadOnly`, also `CapFact(v, ReadOnly)`).
   - Example: Knowing `sub_view(p, buf)` and `buf.ghost.mutability == .writable` immediately justifies writing through `p.* = ...` and satisfies a callee's precondition `requires p.ghost.mutability == .writable`.

2. **`Align(N)` Does NOT Propagate Downward Along Arbitrary `sub_view`**:
   `Align(N)` constrains the **starting address** of a pointer ($\text{addr}(p) \bmod N = 0$). A sub-view contained inside a parent view may start at an unaligned byte offset (for example `p = buf + 1`), even though every byte of `p` lies inside `buf`. Therefore:
   - `Align(M)` implies `Align(N)` on the **same** view whenever $M \ge N$ (both powers of two), e.g., `Align(16) ⊑ Align(8) ⊑ Align(4) ⊑ Align(1)`.
   - `sub_view(p, buf)` + `CapFact(buf, Align(8))` MUST NOT deduce `CapFact(p, Align(8))`.

   ```flurry
   pub fn require_aligned8(p: *u64) -> u64
   where
       requires p.ghost.alignment >= 8usize,
       outcomes read(p),
   {
       p.*
   }

   pub fn rejected_subview_align(p: *u64, buf: *u64) -> u64
   where
       requires sub_view(p, buf) and buf.ghost.alignment >= 8usize,
       outcomes read(p),
   {
       -- REJECTED: sub_view(p, buf) guarantees spatial containment, NOT start-address alignment!
       require_aligned8(p)
   }
   ```

3. **Deliberate Omission of Rational Fractional Permissions $\pi \in (0, 1]$**:
   Flurry's `safe`-tier pointers `*T` intentionally permit **sequential mutable aliasing** within a single execution thread, provided liveness and layout-stability invariants hold:

   ```flurry
   pub fn sequential_alias_write() -> i32 {
       let x: i32 = 0i32;
       let a: *i32 = x.ref;
       let b: *i32 = x.ref;
       a.* = 1i32;
       b.* = 2i32;
       x
   }
   ```

   Introducing exclusive fractional permissions ($\pi = 1$ for writes, splitting into $\pi_1 + \pi_2 = 1$ for aliases) into NIR `safe` would falsely reject legal sequential aliasing. Fractional permissions belong strictly to the future IIR `verified`-tier OSL layer for parallel frame isolation and concurrent sharing, leaving NIR `safe` simple, fast, and aligned with Flurry's sequential pointer model.

---

### Core 3: Higher-Order `CallSpec` and `'call_outcomes` / `'call_view` Polymorphism

Every callable entity—concrete closures, named functions, opaque callback parameters, and callback parameters or struct fields refined with `refines { ... }`—receives a uniform verification-time summary `CallSpec`. **`CallSpec` has zero runtime ABI impact and zero intrusion into PTC type checking.**

```text
CallMode ::= Once | Repeatable

CallSpec ::= {
    mode:             CallMode,
    nonescaping_args: bool,
    returns_only:     bool,
    req:              CapFact* ∧ ViewRel*,
    outcomes:         EffectExpr,   -- read/write/kill/move/connect/system over param slots & captures
    ret_view:         ViewTerm,     -- external dependencies carried by the return value
}
```

#### 1. HOF Definition-Body Verification

When verifying the body of a higher-order function such as `OptionalOps.map` or a user-defined combinator:

- An actual invocation `f(arg)` of callback parameter `f` in the body is discharged by the matching `f(arg)'call_outcomes` term declared in the function's `outcomes` clause.
- Return-value dependencies originating from `f(arg)` are discharged by the matching `f(arg)'call_view` term in the function's return reachability annotation `&(...)`.
- **Strict Scope Boundary**: A projection `f(arg)'call_outcomes` covers **only** the invocation of `f` with the corresponding argument(s). Any additional `write`, `kill`, `connect`, or `system` operations performed directly by the wrapper function itself MUST still be declared independently in the wrapper's `outcomes` clause.

```flurry
-- REJECTED: `f(x)'call_outcomes` only accounts for calling `f(x)`;
-- the wrapper's own write to `counter` is undeclared!
pub fn bad_wrapper(x: i32, counter: *i32, f: %c fn(i32) -> i32) -> i32
where
    c: Type.vars.Closure,
    requires counter.ghost.mutability == .writable,
    outcomes f(x)'call_outcomes, -- ERROR: missing `write(counter)`
{
    counter.* = counter.* + 1i32;
    f(x)
}
```

#### 2. HOF Call-Site Polymorphic Instantiation

At any call site such as `opt.map(cb)` or `apply(cb, x)`, the verifier substitutes the actual callable `cb`'s `CallSpec` into every `f(arg)'call_outcomes` and `f(arg)'call_view` occurrence, mapping formal parameter slots to the caller's actual argument views:

| Actual Callback Class | Example | Instantiated `outcomes` | Instantiated `ret_view` | Verification Consequence |
|---|---|---|---|---|
| **Pure closure** | `\|x: i32\| x + 1i32` | `empty_effect()` | `empty_view()` | Preserves P4 purity; usable directly inside `pure fn` with zero `.external`/`system()` pollution. |
| **Reading / borrowing closure** | `\|p: *i32\| p.*` or `\|p: *i32\| p` | `read(p)` or `empty_effect()` | `empty_view()` or `&p` | Propagates exact `read` effect or exact returned dependency `&p`. |
| **Capturing / mutating / escaping closure** | `\|p: *i32\| do { global_slot.* = p; 0i32 }` | `write(global_slot)` and `connect(p, global_slot)` | `empty_view()` | Accurately flags undeclared mutation of `global_slot` and soundly rejects escaping a local pointer through `connect`. |
| **Opaque unknown callback** | Unconstrained callback parameter `g: %c fn(T) -> U` | Conservative upper bound | Conservative upper bound | When no stronger `CallSpec` is known, falls back safely without ever admitting unproven side effects or escapes. |

#### 3. Unified Sub-Contract Checking (`actual_spec ⊑ required_spec`)

Higher-order contract predicates and refined callback types reduce uniformly to a single partial-order check `actual_spec ⊑ required_spec`:

- **`repeatable(f)`**: Requires `actual_spec.mode == Repeatable` (satisfied by functions and closures that do not consume `Once`-only captured state on invocation; rejected for single-shot consuming closures).
- **`nonescaping_args(f)`**: Requires `actual_spec.nonescaping_args == true`, meaning:
  1. `actual_spec.outcomes` does NOT `connect` any constrained argument's `'reach` to external storage or captured environments; AND
  2. `actual_spec.ret_view` does NOT contain any constrained argument's `'reach`.
- **`returns_only(f)`**: Permits transferring argument dependencies solely through declared normal return values or error results, while forbidding storing argument views into captured environments, globals, or other memory locations. **`nonescaping_args(f)` strictly implies `returns_only(f)`** (`nonescaping_args => returns_only`).
- **Refined Callback Parameters and Struct Fields**: Types annotated with `refines { repeatable(itself) and nonescaping_args(itself) } (%c fn(...))`—whether appearing in function parameters or stored inside struct fields—are checked identically by `actual_spec ⊑ required_spec` at construction and call sites.

```flurry
-- Valid: non-escaping callback receives a stack-local pointer safely inside a loop
pub fn for_each_twice(
    val: *i32,
    f: refines { repeatable(itself) and nonescaping_args(itself) } (%c fn(*i32) -> void),
) -> void
where
    c: Type.vars.Closure,
    outcomes f(val)'call_outcomes,
{
    f(val);
    f(val);
}

-- Struct field storing a refined callback: verified at construction by actual_spec ⊑ required_spec
pub struct Observer
where
    c: Type.vars.Closure,
{
    callback: refines { repeatable(itself) and nonescaping_args(itself) } (%c fn(*i32) -> void),
}

impl Observer<c>
where
    c: Type.vars.Closure,
{
    pub fn notify(*self, value: *i32) -> void
    where
        outcomes self.callback(value)'call_outcomes,
    {
        -- Safe: `self.callback` is guaranteed repeatable and non-escaping by its field refinement
        self.callback(value);
    }
}
```

**Distinguishing `nonescaping_args(f)` vs. `returns_only(f)` vs. Rejected Escape:**

| Callback Behavior | Satisfies `returns_only(f)`? | Satisfies `nonescaping_args(f)`? | Reason |
|---|---|---|---|
| `\|p: *i32\| p.*` (reads `p`, returns `i32`) | Yes | Yes | Neither stores `p` into external/captured state nor returns `p'reach`. |
| `\|p: *i32\| p` (returns `p` directly) | Yes | **No** | `ret_view` contains `p'reach`; legal under `returns_only`, rejected under `nonescaping_args`. |
| `\|p: *i32\| do { sink.* = p; 0i32 }` (stores `p` into captured `sink`) | **No** | **No** | `outcomes` contains `connect(p, sink)`, leaking `p` into external/captured memory. |

Similarly, passing a single-shot closure that moves a captured `Once`-only resource out of its environment produces `actual_spec.mode == Once`, which fails `actual_spec ⊑ required_spec` whenever `repeatable(f)` is required (`Once ⋢ Repeatable`).

---

### Core 4: Preserving `G_R` / `G_D` and Lossless NIR → IIR OSL Embedding

HO-DOSL does **not** replace the existing resource graph $G_R$ (`owns`, `GenId`, `contains`, initialization, and partial moves) or dependency graph $G_D$ (`Alive`, `LayoutStable`, and root-indexed reverse edges). Instead, it forms an algebraic view, capability, and higher-order specification interface layered cleanly atop $G_R$ and $G_D$:

- $G_R$ continues to own storage identity, generation invalidation (`GenId`), ownership transfer, partial-move tracking, and `Drop` elaboration.
- $G_D$ continues to enforce liveness (`Alive`) and layout stability (`LayoutStable`) across borrows and container mutations.
- HO-DOSL feeds exact `ViewTerm` containment, separation, capabilities, and instantiated `CallSpec` effects/views into $G_R$ and $G_D$ without duplicating graph state.

Every construct in NIR `safe` HO-DOSL embeds 1-to-1 into the future IIR `verified` Outcome Separation Logic with fractional permissions (see [Lean OSL Formalization](../program-verification/lean-osl.md)), ensuring that proofs written in `safe` transfer directly to `verified` with zero semantic reinterpretation:

| NIR `safe` (HO-DOSL) | IIR `verified` (OSL + Fractional Permissions) |
|---|---|
| `Cell(place)` / `RefCell(p)` | Points-to assertion $p \mapsto\{\pi\} v$ |
| `RefCell(p, b..e)` | Iterated separating conjunction $\bigast_{i \in [b, e)} (p + i \mapsto\{\pi\} v_i)$ |
| `Reach(x)` (`x'reach`) | Abstract footprint predicate $\text{Reach}(x)$ for external heap fragments reachable from `x` |
| `Abstract(spec_fn, recv, args)` | Encapsulated abstract separation predicate (unfolded internally via `'unfold`/`'fold`, bridged externally via `lemma`) |
| `Root(.immortal)` (`.constant`/`.global`) | Persistent read-only / process-lifetime shared heap region $\mathcal{H}_{\text{immortal}}$ |
| `sub_view(a, b)` | Footprint inclusion entailment $\text{Foot}(a) \subseteq \text{Foot}(b)$ |
| `separated(a, b)` | Separating conjunction $P(a) * Q(b)$, enabling the OSL Frame Rule |
| `CapFact(v, ReadOnly)` | Fractional read permission $\exists \pi \in (0, 1].\; v \mapsto\{\pi\} \_$ |
| `CapFact(v, Writable)` | Exclusive write permission $v \mapsto\{1\} \_$ |
| `CapFact(v, Align(N))` | Pure arithmetic precondition $\text{addr}(v) \bmod N = 0$ |
| `CallSpec` + `'call_outcomes` / `'call_view` | Higher-order OSL specification triple $\langle P_{\text{req}} \rangle\; f(\bar{a})\; \langle \Phi_{\text{outcomes},\,\text{ret\_view}} \rangle$ |
| `outcomes case c => E1, else => E2` | Multi-branch OSL outcome disjunction $\Phi_1 \oplus_o \Phi_2$ |

**Soundness Preservation Under Embedding:**

Because `sub_view` translates to footprint subset inclusion and `separated` translates to separating conjunction, downward monotonicity ($a \subseteq a' \land b \subseteq b' \land a' \perp b' \implies a \perp b$) is a direct theorem of separation logic footprint monotonicity. Similarly, downward inheritance of `ReadOnly`/`Writable` corresponds to splitting points-to footprints over sub-regions, while withholding downward inheritance from `Align(N)` avoids deriving the unsound arithmetic claim $\text{addr}(p) \bmod N = 0$ from $\text{addr}(p) \ge \text{addr}(\text{buf})$.

---

## 4. Unified IR and `.flimg` Serialization Architecture

HO-DOSL flows cleanly through every stage of the pure-FCU pipeline with compact Pod encodings and zero new lexer keywords:

| Compiler Layer | Added / Unified Representation | Serialization & Compatibility Notes |
|---|---|---|
| `parse` / `ast` / `fmt` | Reuses generic `NodeKind::TakeView` (`expr'id`) and `Symbol` literal `.immortal`; adds parser and formatter round-trip tests. | Zero new reserved keywords; existing source code unaffected. |
| `hir` & `OwnedFileHir` | Adds `TakeReach(expr)`, `TakeCallOutcomes(call)`, and `TakeCallView(call)`. | Synchronizes binary encode/decode and bumps `FLIMG_COMPILER_ABI_HASH` so stale `.flimg` caches rebuild cleanly. |
| `body_ir` | Adds `MemoryRootKind::Immortal = 6`; extends `MemSpecUnaryOp::{ReachView, CallOutcomes, CallView}`; adds `RawOp::MEM_SUB_VIEW` (`ExprView::MemSubView(a, b)`). | Compact fixed-width opcodes preserving cache-friendly SoA body representation. |
| `fcu::SignatureGuarantee` | Adds higher-order and lattice-relation encodings: `SubView`, `SubViewRoot`, `NonescapingArgs`, `CallOutcomesParam`, `CallViewParam`, and related variants. | Zero extra heap pointers; stored inline in `DeclSigData::result_guarantees` and zero-copy `.flimg` images. |
| `fcu_verify::ho_dosl` | Dedicated verification module implementing `ViewTerm`, `ViewRelationSolver`, `CapFact`/`CapStore`, `CallSpec`, and `sub_contract`. | Consumed directly by `fcu_verify` and surfaced in `FnVerificationSummary` (see [Proposal 0011](0011-luna-agent-cli-and-mcp.md)). |

**Pipeline Data Flow:**

1. `parse` parses `x'reach`, `f(a)'call_outcomes`, `f(a)'call_view`, and `.immortal` through existing grammar productions (`take_view` and `symbol`).
2. `hir` lowers the three take-view identifiers in specification context into `TakeReach`, `TakeCallOutcomes`, and `TakeCallView`.
3. `fcu_elab` type-checks the inner expression or call normally, lowers signature clauses into compact `fcu::SignatureGuarantee` entries on `DeclSigData::result_guarantees`, and emits `body_ir` ops (`MemoryRootKind::Immortal`, `MemSpecUnaryOp`, `RawOp::MEM_SUB_VIEW`).
4. `fcu_verify::ho_dosl` constructs `ViewTerm` graphs, solves `sub_view`/`separated` closures via `ViewRelationSolver`, propagates `ReadOnly`/`Writable` capabilities in `CapStore`, synthesizes `CallSpec` summaries for closures and functions, instantiates higher-order call sites, and enforces `actual_spec ⊑ required_spec`.

---

## 5. Before-and-After Comparison Examples

### 5.1 `OptionalOps.map`: From Conservative `.external`/`system()` Pollution to Exact Higher-Order Polymorphism

**Before Refactoring (Conservative Upper Bound):**

```flurry
fn map(self, f: %c fn(T) -> U) -> &(carried_view(self), carried_view(f)) ?U
where
    U, c: Type.vars.Closure,
    outcomes
        modify(carried_view(self), carried_view(f), .heap, .external)
            and connect(carried_view(self), .external)
            and system();
```

**After Refactoring (HO-DOSL):**

```flurry
fn map(self, f: %c fn(T) -> U)
    -> &(self match { value? => f(value)'call_view, null => empty_view() }) ?U
where
    U, c: Type.vars.Closure,
    outcomes self match {
        value? => f(value)'call_outcomes,
        null => empty_effect(),
    };
```

**Call-Site Instantiation Traces:**

1. **Pure transformation**:
   ```flurry
   let y = opt.map(|x: i32| x + 1i32);
   ```
   Instantiates to `empty_effect()` and `empty_view()`. Valid inside a `pure fn` with zero effect pollution.

2. **Pointer dereference without escape**:
   ```flurry
   let y = opt.map(|p: *i32| p.*);
   ```
   Instantiates to `read(opt'reach)` and `empty_view()`. Caller needs only read access to `opt'reach`; `y` carries no dependency on `opt`.

3. **Returning borrowed pointer (liveness preserved)**:
   ```flurry
   let y = opt.map(|p: *i32| p);
   ```
   Instantiates to `empty_effect()` and `&opt'reach`. If `opt` contains a pointer to a local stack variable, attempting to return `y` from the enclosing function is still soundly rejected by $G_D$ liveness checking.

4. **Attempting to smuggle local pointer into global storage**:
   ```flurry
   let y = opt.map(|p: *i32| do { global_slot.* = p; 0i32 });
   ```
   Instantiates to `write(global_slot)` and `connect(p, global_slot)`. Both undeclared mutation of `global_slot` and escaping a stack-local pointer into `.global` are soundly rejected.

### 5.2 Unified Lattice Monotonicity and Downward Capability Inheritance

```flurry
pub fn write_sub_and_disjoint(a: *i32, b: *i32, c: *i32) -> i32
where
    requires sub_view(a, b)
        and separated(b, c)
        and b.ghost.mutability == .writable,
    outcomes write(a) and read(c),
{
    -- 1. From sub_view(a, b) + b.ghost.mutability == .writable,
    --    CapStore inherits CapFact(a, Writable), authorizing `a.* = 42i32`.
    -- 2. From sub_view(a, b) + separated(b, c),
    --    ViewRelationSolver deduces separated(a, c) by downward monotonicity,
    --    guaranteeing the write to `a` cannot alias the read of `c`.
    a.* = 42i32;
    c.*
}
```

### 5.3 `reach_subset` and `reach_static` as Pure Library `spec fn` Sugar

```flurry
-- Defined in library/verification/memory.fl; requires zero compiler built-in special cases:
pub spec fn reach_subset(value: T, bound: U) -> bool where T, U {
    sub_view(value'reach, bound'reach)
}

pub spec fn reach_static(value: T) -> bool where T {
    sub_view(value'reach, .immortal)
}
```

Any caller writing `requires reach_static(payload)` expands transparently to `sub_view(payload'reach, .immortal)`. Because `.constant ⊆ .immortal` and `.global ⊆ .immortal`, passing string literals, global constants, or pure scalars satisfies `reach_static(payload)` automatically through `ViewRelationSolver`, while passing a pointer rooted in `.local`, `.heap`, `.tls`, or `.external` is rejected deterministically.

---

## 6. Boundaries and Evolution

- **Zero Type-System or ABI Changes**: HO-DOSL operates strictly inside the program verification layer (`fcu_verify`). It makes zero changes to PTC type equality, type layout, [FL3 symbol mangling](0009-symbol-mangling.md), or LLVM calling conventions/ABI.
- **Non-Direct-Passing Algebraic Effects and Rich Arithmetic Quantifiers**: Multi-shot / non-direct-passing delimited continuations, unbounded inductive predicates, and nonlinear arithmetic quantifiers remain outside NIR `safe` polynomial-time decidability. Those obligations belong to the future IIR `verified` OSL + SMT layer and gradual verification via `assumes` (see [Program Verification Design Vision](../program-verification/design-vision.md)).

| Capability / Obligation | NIR `safe` (HO-DOSL) | IIR `verified` (OSL + SMT) |
|---|---|---|
| View inclusion (`sub_view`) and separation (`separated`) | Polynomial-time closure solver (`ViewRelationSolver`) | Full separation logic frame rule and footprint entailment |
| Mutability (`ReadOnly`/`Writable`) and alignment (`Align(N)`) | Discrete `CapFact` lattice (sequential mutable aliasing preserved) | Fractional permissions $p \mapsto\{\pi\} v$ and arithmetic address invariants |
| Higher-order callbacks (`'call_outcomes`, `'call_view`, `repeatable`, `nonescaping_args`, `returns_only`) | Polymorphic `CallSpec` instantiation and `actual_spec ⊑ required_spec` | Higher-order OSL triples $\langle P \rangle\; f(\bar{a})\; \langle \Phi \rangle$ |
| Non-direct-passing / multi-shot effects & inductive arithmetic quantifiers | Out of scope (safe conservative bounds or `assumes`) | Discharged via OSL + SMT and explicit `lemma` / `'unfold` / `'fold` |

- **Alignment with the Self-Hosting Compiler (`compiler-neo`)**: As the self-hosting `compiler-neo` evolves alongside Stage-0 `luna`, the sysroot DAG (`attrs <- verification <- builtin <- meta <- build <- std`) and verification modules are synchronized in lockstep to maintain full semantic parity with Stage-0 `fcu_verify::ho_dosl`.
