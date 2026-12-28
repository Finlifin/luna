# Runtime Purity

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/resource-management/runtime-purity.md)

## Overview

Whether a computation only observes state, whether its result depends on mutable storage contents, and whether it is guaranteed to terminate are three distinct semantic guarantees. Knowing only that a function "performs no writes" is insufficient to justify deleting an unused call, hoisting it out of a loop, or reusing an earlier result.

Flurry's runtime purity model organizes these guarantees into a six-tier hierarchy (`P0`–`P5`), decoupling memory footprint, state stability, value determinism, and termination. Concrete compiler optimizations then combine purity tiers with exact argument evaluation, affine resource responsibilities, failure semantics, and scope-exit cleanup behavior.

## Syntax

```text
pure_function -> pure fn id(parameter*) (-> result)? clauses? block
spec_function -> spec fn id(parameter*) (-> expr)? clauses? block
program_predicate -> predicate id(parameter*) (-> expr)? clauses? block
```

Key syntactic points:

- The `pure` modifier on a runtime `fn` does **not** change execution stage; a `pure fn` remains an ordinary runtime function unless explicitly combined with `comptime`.
- Ordinary runtime expressions and functions without a `pure` annotation still undergo automatic purity analysis; the compiler derives the strongest provable tier and independent guarantees for optimization and verification.

## Formal Definition

### The Six-Tier Purity Hierarchy (`P0`–`P5`)

Runtime purity is classified into six ordered tiers, adding strictly stronger guarantees from bottom (`P0`) to top (`P5`). Classification applies to a specific expression or computation boundary under its known entry preconditions and environment. **`P0`–`P5` are specification tier notations, not six language keywords.**

The goal of this stratification is to match each optimization or verification requirement to its exact semantic precondition—for example, common subexpression elimination (CSE) requires value purity (`P4`) or scoped stable observation (`P3`), whereas hoisting a computation out of a loop that may execute zero times additionally requires termination and domain safety (`P5`). Collapsing these distinct guarantees into a single monolithic "pure" predicate invites unsound optimizations.

| Tier | Name | Guarantees Added Over the Tier Below |
|---|---|---|
| **P5** | **Total Value-Pure** | All of **P4**, plus guaranteed finite completion delivering the declared result under satisfied entry preconditions; no trap, suspension, or undelivered control transfer |
| **P4** | **Value-Pure** | All of **P3**, plus the result and completion behavior depend solely on the value semantics of explicit inputs and immutable constants; independent of mutable storage versions and creates no observable fresh resource identity |
| **P3** | **Stable Observation** | All of **P2**, plus every observed object, lifetime generation (`GenId`), content version, and observation context remains valid and unchanged across the declared reuse interval; identical inputs and dependencies yield identical behavior |
| **P2** | **Read-Only Observation** | All of **P1**, plus neither modifies nor kills any entry-observable state and delivers no new observable resource identity; read footprint is explicit; result may depend on observed mutable state and may return views carrying real dependencies |
| **P1** | **Bounded State Mutation** | May `read`, `write`, `kill`, or allocate resources, but all state effects stay within an explicit contract and memory footprint; no `system` events, synchronization, volatile accesses, or unknown call effects |
| **P0** | **General Behavior** | I/O, unhandled external requests, clock/random environment queries, synchronization observations, volatile accesses, unknown calls, or unclosed effects; only explicitly proved local guarantees apply |

#### Lattice Inclusion and Orthogonal Guarantees

The six tiers form a linear subsumption hierarchy:

$$\text{P5} \;\subseteq\; \text{P4} \;\subseteq\; \text{P3} \;\subseteq\; \text{P2} \;\subseteq\; \text{P1} \;\subseteq\; \text{P0}$$

Any computation proved at `P5` satisfies any context requiring `P4`, `P4` satisfies `P3`, and so forth. At the same time, weaker tiers can independently possess individual guarantees such as termination—for instance, a `P2` read-only traversal or a `P1` bounded buffer clear may independently be proved finitely terminating without being value-pure.

#### Tier-by-Tier Capability and Optimization Matrix

| Property / Allowed Action | P5 | P4 | P3 (Scoped) | P2 | P1 | P0 |
|---|---|---|---|---|---|---|
| Reads explicit inputs & immutable `static` | Yes | Yes | Yes | Yes | Yes | Yes |
| Reads external mutable memory | No | No | Yes (frozen in scope) | Yes | Yes | Yes |
| Mutates private non-escaping local `var` | Yes | Yes | Yes | Yes | Yes | Yes |
| Mutates or kills entry-visible storage | No | No | No | No | Yes (bounded) | Yes |
| Delivers new observable resource identity | No | No | No | No | Yes (bounded) | Yes |
| Performs I/O, `volatile`, `atomic`, or unknown calls | No | No | No | No | No | Yes |
| Guaranteed finite completion on valid domain | **Yes** | No | Optional | Optional | Optional | Optional |
| Eligible for CSE (when dominated & affine-safe) | Yes | Yes | Yes (within scope) | No | No | No |
| Eligible for DCE / zero-trip loop hoisting | **Yes** (if domain holds) | No (may diverge) | No | No | No | No |

#### Scoped Stability (`P3`) and Logical Snapshots

- **`P3` is always relative to a scope**: For a mutable object, stability holds across a specific control-flow interval proven free of `write` and `kill` on the observed region. Across an unknown callback or concurrent mutation, stability does not hold. Stability never attaches permanently to a pointer type.
- **Snapshots are logical versions, not automatic memory copies**: A "snapshot" in verification denotes a state version tag rather than a runtime copy of memory. Naming a state version does not make physical memory immutable; reusing an observation from an earlier snapshot requires either genuine preservation evidence (no conflicting write/kill in the interval) or an actual independent copied value.

#### `P4` vs. Termination and Comptime Purity

- **`P4` does not guarantee termination**: A runtime `pure fn` promises **P4** (value purity), and its implementation must discharge all P4 behavioral constraints, but it may still diverge (e.g., via an infinite loop or non-terminating recursion).
- **Comptime purity is distinct**: Compile-time `pure comptime fn` normalization and termination policies are defined separately in [Comptime Purity and Normal Forms](../comptime/purity-and-normal-form.md).

### Static Storage, Volatile Access, and Verified `assumes` under `P4`

#### Static Storage and `P4` (DR-0016)

| Static Declaration Form | Classification | Permitted Inside Runtime `pure fn` (P4)? | Notes |
|---|---|---|---|
| `static id: T = init` (`T :- Sync`, no interior mutability, e.g., `static Array<u8, 256>`) | Immutable constant storage | **Yes** (read-only) | Treated identically to compile-time immutable constants |
| `static var id: T = init` | Mutable external state | **No** (forbidden) | Actual read/write also requires `unsafe` |
| `static id: T = init` where `T` contains `Sync` interior mutability (`Atomic*`, `Mutex`, `RwLock`, `OnceLock`) | Mutable / synchronized external state | **No** (forbidden) | Reading or modifying depends on external mutable/synchronized state |

#### Volatile Access and `P0` (DR-0015)

- Direct reads or writes of fields annotated with `^attrs.mem.volatile`, as well as dereferencing or writing `*VolatileNewtype` or `*VolatileStruct`, are unconditionally classified as **P0**.
- They are forbidden inside `pure fn`, and code generation must **never** emit `nosync`, `readonly`, or `memory(argmem: read)` backend attributes for functions performing volatile accesses.
- Safe code is also forbidden from projecting an escaping ordinary `*T` pointer out of a `^attrs.mem.volatile` field or struct, preventing bypass of volatile semantics and P0 purity checks.

#### Statically Proved `assumes` Under `P4`

A runtime `assumes` statement whose predicate has already been **statically proved** does not violate `P4` merely because the `assumes` syntax remains present in source:

- Purity analysis may reuse proofs established by the program verification layer on private function instances, preserving conditional evaluation and excluding only rejection branches proved unreachable, without rewriting the original `BodyIr`.
- **Every** analysis context reaching that `assumes` statement must independently support the same proof conclusion.

```flurry
pure fn retain(flag: bool) -> bool {
    if flag {
        assumes flag;
    } else {
        assumes not flag;
    }
    flag
}
```

Strict soundness boundaries apply:

1. Unknown conditions, failing conditions, external writes, and unknown calls can never pass through this rule.
2. In particular, the success fact established *after* a first `assumes flag` may **never** be used circularly to claim that the first `assumes flag` check itself was already proved.
3. Proof search and specialization/duplication draw from the **same** analysis budget; when proof is insufficient, the original check is retained as unproved, and no program-state proposition is ever submitted to PTC.

```flurry
-- Rejected: the first `assumes flag` is statically Unknown; its own success fact cannot justify it circularly.
pure fn bad_self_justified(flag: bool) -> bool {
    assumes flag; -- Rejected in P4: check failure is reachable when flag == false
    assumes flag; -- Only this second check would be redundant, never the first
    flag
}

-- Accepted: private helper instantiated under known caller branch where `flag == true`.
fn helper_requires_true(flag: bool) -> bool {
    assumes flag;
    flag
}

pure fn caller_proves_branch(flag: bool) -> bool {
    if flag {
        helper_requires_true(flag) -- Verification proof reused on private instance: unreachable failure excluded
    } else {
        false
    }
}
```

Similarly, for volatile fields (DR-0015), safe code cannot bypass P0 classification by taking an ordinary pointer to a `^attrs.mem.volatile` member:

```flurry
struct StatusPort {
    ^attrs.mem.volatile
    bits: u32,
}

-- Rejected: projecting an escaping ordinary *u32 from a volatile field is forbidden in safe code.
fn escape_volatile_ptr(port: *StatusPort) -> &port *u32 {
    port.bits
}
```

### Recursive Obligations, Callback Environments, and Code Evidence under `P4`

When checking recursive functions and higher-order closures under `P4`, the analyzer maintains fine-grained environment-sensitive obligations:

1. **Keyed recursive obligations**: Each recursive verification obligation is keyed by the triple `(function, type_args, known_callback_env)`.
2. **Distinct callback environments**: A recursive call may supply a different known callback—including a default closure—than its caller. Each distinct callback environment must verify the complete function body independently and may never borrow a purity conclusion proved for a different callback.
3. **Coinductive back-edge closure**: Only an **exact match** on `(function, type_args, known_callback_env)` may close a recursive back-edge. Exploring new environments is strictly bounded by depth and work budgets; recursion with unboundedly growing types is conservatively rejected.
4. **No termination transfer to `P3`**: `P3` finite-completion checks (such as default-argument supply verification) do **not** reuse this recursive acceptance rule to claim finite termination.
5. **Closure factories and nested captures**:
   - Code evidence returned by a closure factory records the callback identities for every captured slot and forwards that evidence to resource checking; distinct closure environments produced by the same factory may never mix evidence.
   - Nested captures propagate code identity layer by layer through enclosing environments.
   - When matching an `enum` where some variants carry no callback payload, the empty payload evidence on non-callback variants is not misclassified as an unknown function; however, every variant carrying a callback payload must still prove its callback behavior, and any unknown or externally writing candidate is rejected.
6. **Pending solver state vs. callable evidence**: During memory-summary fixpoint solving, an unpopulated "no code result yet" entry represents a pending solver state—never final callable evidence. Any genuinely unknown call target remains rejected.

#### Examples: Callback Environments, Closure Factories, and Enum Callback Payloads

```flurry
pure fn step_a(x: u32) -> u32 { x + 1u32 }
pure fn step_b(x: u32) -> u32 { x * 2u32 }

-- Keyed recursive obligation: (countdown, [], cb = step_a) is checked separately from
-- (countdown, [], cb = step_b). Only an identical obligation tuple closes a back-edge.
pure fn countdown(n: u32, cb: fn(u32) -> u32) -> u32 {
    if n == 0u32 {
        cb(0u32)
    } else if n % 2u32 == 0u32 {
        countdown(n - 1u32, step_b) -- Distinct callback env: must check full body for step_b
    } else {
        countdown(n - 1u32, cb)     -- Identical obligation tuple: closes recursive back-edge
    }
}

-- Enum matching with mixed callback and non-callback variants:
enum Transform {
    identity,
    apply(fn(u32) -> u32),
}

pure fn run_transform(t: Transform, x: u32) -> u32 {
    t match {
        .identity => x,          -- Empty callback payload here is NOT treated as an unknown function
        .apply(f) => f(x),       -- Payload-bearing branch must still prove f is P4
    }
}
```

If a closure factory returns closures capturing different callbacks (for example, `make_runner(step_a)` vs. `make_runner(log_and_return)`), the code evidence tracks each captured slot's callback identity per environment. One call site passing a pure callback never contaminates or validates a sibling environment produced by the same factory with an impure callback.

| Recursive / Higher-Order Case | Obligation / Evidence Handling | Result Under `P4` |
|---|---|---|
| Recursive call with identical `(fn, type_args, callback_env)` | Closes recursive back-edge coinductively | Accepted if body passes P4 (does **not** prove termination) |
| Recursive call supplying a different known callback | Opens a fresh obligation and verifies full body | Accepted only if every explored environment passes within budget |
| Type-growing polymorphic recursion | Exhausts depth / work budget | Conservatively rejected |
| Enum variant without callback payload | No function evidence required on that arm | Not treated as an unknown function |
| Enum variant with unknown or externally writing callback | Fails callback purity proof on that arm | Rejected |
| Unresolved fixpoint entry ("no code result yet") | Pending solver state, not callable evidence | Rejected if never resolved to valid pure candidates |

### Explicit Inputs and Domain-Bounded `P5` Totality

- **Explicit inputs are semantic values, not raw pointer bits**: Two calls receiving the same pointer bit pattern `*i32` do not automatically have the same semantic input if the pointee's content changed between calls. Reading a mutable pointee remains `P2`, upgrading to `P3` only over a proven stable interval. An immutable reference's pointee content participates in `P4` only when its contract folds that content into value semantics; attaching `pure` to a function never freezes external storage.
- **`P5` totality is domain-bounded**: A `P5` guarantee holds only inside the function's declared `requires` domain. Moving a `P5` expression to a new program point requires proving its `requires` preconditions at that new point. Likewise, whole-function `P5` totality does **not** permit hoisting an internal bounds-guarded load above its bounds check. Returning `?T` or `!E T` can itself be a finite, total `P5` result; subsequent `?` or `!` propagation and resulting cleanup are analyzed on the surrounding expression that performs them.

### Read-Only Value Receiver (`^attrs.purity.value_receiver`)

A runtime `trait` may annotate a `pure fn` whose first parameter is `*self` with `^attrs.purity.value_receiver`:

```flurry
trait Inspect {
    ^attrs.purity.value_receiver
    pure fn tag(*self) -> u32;
}

struct Header {
    kind: u32,
}

impl Inspect for Header {
    pure fn tag(*self) -> u32 {
        self.kind.*
    }
}
```

Normative rules for `^attrs.purity.value_receiver`:

1. **Where permitted**: Allowed **only** on runtime `trait` method declarations starting with `*self` and marked `pure fn`. Trait `impl`s and derived implementations inherit the contract from the corresponding trait member and must still write `pure fn`. Inherent methods, free functions, and standalone `impl`s may **not** attach `^attrs.purity.value_receiver` on their own.
2. **Permitted read scope**: Each call treats the direct contents of `*self` during that observation as part of the call's explicit inputs. Read-only access covers the receiver itself, its embedded fields, and aliases proven to point into those exact locations.
3. **Boundary on nested pointers and side effects**: Reading a pointer field inside `*self` yields only the pointer value; dereferencing through that pointer to reach external storage requires independent justification. Writing to the receiver, killing storage, performing volatile accesses, reading pointees of *other* pointer parameters, and calling externally effectful functions remain strictly governed by `P4` checking. Using `unsafe` does **not** lift any of these constraints.
4. **Caller obligations and non-aliasing across writes**:
   - The caller still accounts for reading the receiver argument in its own memory footprint.
   - Calling via an ordinary external pointer does **not** automatically convert that read into a value input of the caller (though reads of private local objects can be absorbed internally by the caller).
   - If the receiver object is modified between two calls, its input value may differ; the compiler must **not** reuse the earlier result based solely on identical pointer address.
   - This contract neither copies the receiver, grants `Copy`, nor requires the receiver to remain immutable between independent calls.

#### Valid vs. Rejected Uses of `^attrs.purity.value_receiver`

```flurry
struct Packet {
    kind: u32,
    payload: *u32,
}

trait ReadKind {
    ^attrs.purity.value_receiver
    pure fn read_kind(*self) -> u32;
}

-- Accepted: reads direct embedded field of `*self` and aliases pointing into `*self`.
impl ReadKind for Packet {
    pure fn read_kind(*self) -> u32 {
        let alias = self.kind;
        alias.*
    }
}

-- Rejected: dereferencing a pointer field (`self.payload.*.*`) reaches storage outside `*self`.
-- impl ReadKind for Packet {
--     pure fn read_kind(*self) -> u32 { self.payload.*.* }
-- }

-- Rejected: mutating `*self` violates P4 even inside `unsafe`.
-- impl ReadKind for Packet {
--     pure fn read_kind(*self) -> u32 { unsafe { self.kind.* = 1u32; }; 1u32 }
-- }

-- Rejected: inherent methods cannot attach `^attrs.purity.value_receiver` directly.
-- struct Standalone { x: u32, ^attrs.purity.value_receiver pure fn get(*self) -> u32 { self.x.* } }

test {
    var hdr = Header { kind: 1u32 };
    let first = hdr.tag();   -- Caller absorbs read of private local `hdr`
    hdr.kind = 2u32;         -- Mutating `hdr` invalidates previous input value
    let second = hdr.tag();  -- Must NOT reuse `first`; evaluates to 2u32
    asserts first == 1u32 and second == 2u32;
}
```

### Computation Boundaries and Private Local Storage

Let boundary $B$ denote an expression, function call, or completely handled effect region. The behavioral summary of $B$ must account for all three categories of observable activity:

1. **Pre-existing observable storage**: Every access (`read`), modification (`write`), termination (`kill`), and external preservation relation affecting regions already alive at entry to $B$.
2. **Control and cleanup**: Every actual call, callback invocation, captured-environment access, effect handler body, and scope-exit cleanup (`Drop`) along every normal or error exit.
3. **Fresh resources**: Every new resource allocation, identity delivery, allocator effect, and every reachability dependency or affine responsibility carried by returned or externally stored values.

#### Hiding Private Temporary Storage

Storage newly allocated inside $B$ that has **no external aliases** and **no escaping identity** may be hidden from $B$'s external summary. Consequently, using local `var` bindings and local pointers inside a function body does not forfeit `P4` or `P5` purity:

```flurry
pure fn local_result() -> bool {
    let value = false;
    let p = value.ref;
    let q = p;
    q.* = true;
    value
}
```

Here `p` and `q` point exclusively to `value`, which belongs strictly to the current invocation's private storage. Writing through `q.*` affects no region observable outside `local_result`.

#### Detailed Rules for Private-Pointer Origin Tracking

The purity analyzer tracks private pointer origins precisely across control flow, patterns, newtypes, multi-level indirection, and aggregate writebacks, subject to strict soundness invariants:

1. **Branching (`if` / `match`) and function pointers**:
   - Selecting an address across `if` or `match` retains the union of all possible private targets.
   - Conditions, guards, and statements inside address initialization undergo normal purity checking, and reading an alias never replays initialization side effects.
   - Reading a function pointer merges **all** target code candidates; one pure candidate never masks an unknown or impure callback in another branch.
2. **Reassignment and monotone loss of privacy**:
   - Local pointer bindings and their copies retain known private origins.
   - Sequential and conditional reassignments conservatively merge old and new origins.
   - Once any assignment introduces an unknown or external origin, that binding loses private status permanently within the analysis—no subsequent branch may restore private status via a single reassignment.
3. **Loops and budgeted fixpoints**:
   - Loops run a budgeted fixpoint analysis that merges back-edge origins and re-checks the entire loop body under the merged origin set. Checking only the first iteration is never sufficient to prove subsequent reads private.
   - The loop is accepted only after deduplicated candidate sets stabilize within budget; budget exhaustion never fabricates missing private evidence.
   - This fixpoint does not prove loop termination and does not alter the language definition of private storage. Copying an external pointer into a local variable never makes its pointee private, and purity origin tracking never replaces resource-layer checks for liveness, initialization, `Copy` legality, or address escape.

```flurry
-- Accepted: both branches point strictly to private locals; merged origin set is {a, b}.
pure fn branch_private(choose_a: bool) -> i32 {
    var a = 10i32;
    var b = 20i32;
    let p = if choose_a { a.ref } else { b.ref };
    p.* = p.* + 1i32;
    a + b
}

-- Rejected: loop back-edge introduces external pointer `ext`; fixpoint merges {local, ext}
-- and rejects `p.* = 1i32` on re-check even though iteration 1 targeted only `local`.
pure fn bad_loop_external_merge(ext: *i32, count: u32) -> i32 {
    var local = 0i32;
    var p = local.ref;
    var i = 0u32;
    while i < count {
        p.* = 1i32; -- Rejected once back-edge merges `ext` into `p`'s origin set
        p = ext;
        i = i + 1u32;
    }
    local
}
```
4. **Pattern bindings, guards, `or` alternatives, and computed patterns**:
   - Pattern bindings preserve known private origins (e.g., `value.ref match { p => p.* }`).
   - Pattern guards are checked independently for purity and effects.
   - `or` pattern alternatives deliver only origin evidence supported by **every** feasible branch.
   - Computed patterns (`and expr is pattern`) yielding a `Copy` pointer result also carry origin: direct address-of, existing pointers, resolvable field projections, and conditional selections forward their actual target origins to downstream bindings.
   - Computed-pattern expressions may invoke calls or local computations passing candidate observation checks, are evaluated strictly once, and may not mutate caller pointer slots or external storage.
   - Field projections and pointer-slot loads following a conditional address continue propagating all possible origins; a slot being private never implies that the pointer stored inside that slot targets private storage.
   - Targets moved or invalidated before a later access remain rejected; complex observation blocks and calls lacking return-origin contracts cannot pass merely by being placed inside a `pure fn`.

```flurry
pure fn computed_address() -> bool {
    let value = true;
    let _ and value.ref is pointer = false;
    pointer.*
}
```

In `computed_address`, `false` is the original scrutinee while `pointer` binds the computed expression `value.ref`, carrying origin `value` rather than the scrutinee. When a pattern combines guards or nested computed patterns—such as `p match { q and q.* is true => q, _ => fallback }`—the memory summary installs the pointer origin first and then checks guards and subsequent computations strictly in evaluation order, never skipping them once an origin is known.

5. **Pointer newtypes**:
   - Wrapping and unwrapping pointer newtypes (`.as(PtrNewtype)` and unwrapping back) preserves the underlying target origin across multi-layer wrappers, local copies, pattern bindings, and branch merges.
   - Wrapping never converts an external target into private storage; in loops, if any back-edge assignment may introduce an external target, the merged origin disqualifies private reads/writes.
   - The legality of copying or unwrapping the newtype itself remains checked by the resource layer.

```flurry
newtype FlagPtr = *bool;

-- Accepted: wrapping via `.as(FlagPtr)` and unwrapping preserves private origin `local`.
pure fn wrap_private_ptr() -> bool {
    var local = false;
    let wrapped = local.ref.as(FlagPtr);
    let unwrapped = wrapped.as(*bool);
    unwrapped.* = true;
    local
}

-- Rejected: wrapping an external pointer never converts its pointee into private storage.
pure fn bad_wrap_external(ext: *bool) -> bool {
    let wrapped = ext.as(FlagPtr);
    let unwrapped = wrapped.as(*bool);
    unwrapped.* -- Rejected in P4: target origin remains external `ext`
}
```
6. **Multi-level pointer slots**:
   - Dereferencing a private pointer slot continues checking the origin of the pointer value stored *inside* that slot:

```flurry
pure fn update_private() -> bool {
    var flag = false;
    let p = flag.ref;
    let slot = p.ref;
    slot.*.* = true;
    flag
}
```

   - If `p` held an external address, only the first dereference (`slot.*`, reading the local slot `p`) would be a private read; the second dereference (`slot.*.*`) would target external storage and fail `P4`.
   - When conditionally choosing among multiple pointer slots, **every** candidate slot's stored target must carry a private origin. Reassigning a slot variable participates in origin merging rather than freezing the value observed at address-of time.
7. **Private aggregate and newtype writebacks**:
   - Private writeback may replace a pure-data newtype or aggregate value that has valid `Copy` justification.
   - Representation checking must exclude pointer and function/code members; the resource layer independently verifies target initialization, `Copy` legality, and cleanup consistency.
   - Writebacks that alter pointer origins or function candidates are excluded from this rule and require explicit state-update tracking rather than retaining pre-writeback evidence.

```flurry
struct Point2D {
    x: i32,
    y: i32,
}
derive Clone, Copy for Point2D;

-- Accepted: Point2D contains only pure scalar data (no pointers or code) and is Copy.
pure fn update_private_aggregate() -> i32 {
    var pt = Point2D { x: 1i32, y: 2i32 };
    let ptr = pt.ref;
    ptr.* = Point2D { x: 5i32, y: 7i32 };
    pt.x + pt.y
}
```

8. **Block expressions and function-slot mutability**:
   - Block results propagate private origins—e.g., `let p = do { let q = value.ref; q };`. Exiting the block destroys only the local alias binding `q`, leaving outer `value`'s lifetime intact. If `value` itself was declared inside that inner block, returning `value.ref` cannot extend `value`'s lifetime.
   - Address evidence identifies a **storage location**, not a frozen snapshot of a function value stored inside it. If a function slot is later overwritten, calling through an alias to that slot must still verify all code candidates currently possible in that slot.

```flurry
pure fn block_propagates_outer_origin() -> bool {
    var outer = false;
    let p = do {
        let q = outer.ref;
        q
    };
    p.* = true; -- Accepted: `outer` is still alive; only alias `q` ended at block exit
    outer
}

fn impure_side_effect() -> u32 {
    println("side effect");
    1u32
}

pure fn pure_zero() -> u32 { 0u32 }

-- Rejected: overwriting the function slot adds `impure_side_effect` to the slot's code candidates;
-- calling through earlier alias `slot_ptr` must still verify the overwritten slot's current candidates.
pure fn bad_function_slot_overwrite() -> u32 {
    var cb: fn() -> u32 = pure_zero;
    let slot_ptr = cb.ref;
    cb = impure_side_effect;
    (slot_ptr.*)() -- Rejected in P4: slot now contains P0 candidate `impure_side_effect`
}
```

9. **By-value parameters, identity leaks, and affine transfer**:
   - Passing an owned value by value does **not** automatically make its pre-existing heap resources hideable scratch: freeing a passed-in `String`'s buffer, mutating an external allocator, or writing logs remain observable effects that must be preserved.
   - Converting a pointer address to an integer and exposing that integer leaks identity and disqualifies the storage from being non-escaping.
   - Transferring an ordinary value and its affine responsibility from parameter to return value is tracked separately in affine flow; moving a descriptor alone is not falsely classified as an external state write, whereas genuine deallocation, observable allocation, and cleanup effects enter purity classification.

| Private-Storage Pattern | Preserves Private Origin? | Reason |
|---|---|---|
| `let p = local.ref; let q = p;` | Yes | Local alias copy targeting private slot |
| `if c { a.ref } else { b.ref }` (both local) | Yes (set `{a, b}`) | All candidates are private |
| `if c { local.ref } else { ext }` | No | Union includes external target `ext` |
| `local.ref.as(PtrWrapper)` | Yes | Newtype wrap/unwrap preserves underlying origin |
| `ext.as(PtrWrapper)` | No | Wrapping never privatizes an external target |
| `slot.*.*` where `slot = p.ref`, `p = local.ref` | Yes | Both levels target private storage |
| `slot.*.*` where `slot = p.ref`, `p = ext` | First `*` only; second `*` **No** | Private slot holding an external address |
| Returning `local.ref` from inside `do { let local = ...; local.ref }` | Rejected (resource layer) | Purity never overrides dangling-address rejection |
| Casting `local.ref` to `usize` and returning it | No (escapes identity) | Leaks allocation identity outside boundary $B$ |

### Guarantees Across Usage Positions

Different language constructs impose different purity and totality requirements:

| Usage Position | Required Guarantee and Semantics |
|---|---|
| Ordinary expression / ordinary `fn` | May sit at any tier (`P0`–`P5`), executing per its actual contract; even a `P0` function can optimize subexpressions that possess stronger local evidence |
| Runtime `pure fn` | Promises **P4**; does not automatically promise termination; all implementation obligations must be verified |
| Executable `spec fn` / truth-computing `predicate` | Requires **P3** plus determinism, totality over valid entry conditions, and specification-compatible results; state parameters may be logical snapshots |
| Pure logical specification | States a mathematical proposition at a well-defined state; declaration does not automatically supply an executable decider, nor are all logical propositions required to be decidable |
| Memory-effect `predicate` / `spec fn` | `read(...)`, `write(...)`, `kill(...)` are specification constructors, not executions of those memory actions; distinguish specification meaning from executable deciders |
| `memory_view` | Constructs region descriptions at the specification layer without secretly executing runtime memory accesses; generated runtime addressing, reading, and checking are analyzed by their own behavior |
| `case` / pattern view | Compile-time elaboration is separate from generated runtime code; generated code may carry declared state effects and is not assumed pure merely because it is named "view" |
| Pattern guard | Eligible for optimizations matching its proved purity tier; legal guards with side effects execute according to generated control flow |
| `assumes` decider body | May only observe valid inputs/state and publishes its fact strictly on success; failure reporting and monitoring hooks account for their own effects |
| `verified` body | May freely perform writes and resource operations; purity is **not** a prerequisite for entering `verified`, whose specification is proved via OSL |
| Callbacks / closures | Construction, invocation, and destruction (`Drop`) are summarized separately; complex relationships rely on explicit contracts and `assumes` rather than unbounded automatic inference in `safe` |

#### Totality and Executability Boundaries for Specifications

- **Domain-scoped totality**: Totality for executable `spec fn` and `predicate` applies strictly to declared valid inputs and states. By default, totality evidence comes from finite straight-line code, bounded traversal, and verified library contracts; `safe` is not required to prove termination for general recursion automatically. When beyond `safe`'s scope, authors supply a `verified` proof or verified decider implementation. A timeout or runtime trap may **never** be reinterpreted as a predicate evaluating to `false`.
- **Logical spec vs. runtime checker**: Proving that a mathematical specification holds does not automatically produce an executable checking algorithm; conversely, an algorithm that mutates the inspected object cannot serve unconditionally as a read-only decider for that specification.

```flurry
-- Executable read-only predicate (P3 + bounded finite loop): usable directly in `assumes`.
predicate is_sorted(s: Slice<i32>) {
    var i = 1usize;
    var ok = true;
    while i < s.len and ok {
        if s[i - 1usize] > s[i] {
            ok = false;
        }
        i = i + 1usize;
    }
    ok
}

-- Rejected as an executable `assumes` decider: mutating the slice in place to sort it
-- cannot serve as a read-only runtime check of whether the slice was already sorted.
fn sort_in_place(s: *Slice<i32>)
where outcomes read(s) and read(s.data.*'refcell(0..s.len.*))
    and write(s.data.*'refcell(0..s.len.*))
{
    -- Performs in-place mutation (P1); ineligible as a read-only `predicate` decider.
}
```

Here `is_sorted` inspects only valid elements within `0..s.len` without mutating external storage, completing finitely in at most `s.len` steps. By contrast, `sort_in_place` is a `P1` mutating operation—even though its postcondition establishes sortedness, it cannot stand in for a read-only decider.

### `unsafe` and Behavioral Guarantees

Audit metadata recording that an implementation internally uses `unsafe` is maintained **separately** from the behavioral purity contract exposed to callers:

- A safe wrapper around `unsafe` code may deliver a strong purity guarantee (`P2`, `P3`, `P4`, or `P5`) when backed by a complete verified proof or an explicitly audited trusted contract; without such a contract, the compiler treats the wrapper conservatively.
- Stopping propagation of an `unsafe` audit marker never erases actual output, writes, or kills. Runtime `pure` is never an unchecked trust bypass; underlying trusted responsibilities must remain explicit and auditable.

## Common Examples

### 1. Local `var` Does Not Impede Value Purity

```flurry
pure fn smaller(left: u32, right: u32) -> u32 {
    var result = left;
    if right < result {
        result = right;
    }
    result
}
```

The slot of `result` is strictly private to each invocation—no escaping address, no allocator interaction, and no hidden cleanup. Its normal result depends solely on `left` and `right` and completes finitely, allowing the analyzer to classify `smaller` all the way up to **P5**.

### 2. Read-Only Results Cannot Be Reused Across Content Updates

```flurry
fn load_value(source: *i32) -> i32
where outcomes read(source)
{
    source.*
}

test {
    var value = 1i32;
    let first = load_value(value.ref);
    value = 2i32;
    let second = load_value(value.ref);
    println("{} {}", first, second);
}
```

The output must be `1 2`. In general, `load_value` is **P2**: both calls pass the exact same pointer bit pattern, but the intervening `value = 2i32` advances the content version of `value'cell`, so `(load_value, pointer_bits)` is not a valid reuse key. Within a separate interval proven free of writes or kills overlapping `value'cell`, the same call qualifies locally for **P3** reuse without copying the target value into a separate argument.

### 3. Divergence Without External Effects Cannot Be Deleted

```flurry
pure fn spin() {
    while true {}
}

fn never_prints() {
    spin();
    println("done");
}
```

`spin` satisfies **P4** (no external reads, writes, or observable events) but **not P5** (it does not terminate). Deleting the unused call to `spin()` would cause `never_prints()` to print `"done"`, changing observable program behavior.

Conversely, when a deterministic `P4` computation has **already returned successfully** on a dominating path, eliminating a later duplicate evaluation with identical inputs and unchanged dependencies does not require proving termination for all possible inputs—dominance plus the already-observed successful return suffices.

### 4. Whole-Function `P5` Totality Does Not Permit Hoisting Guarded Loads

```flurry
pure fn value_or_zero(values: Array<i32, n>, index: usize) -> i32
where n: usize
{
    if index < n {
        values[index]
    } else {
        0
    }
}
```

Given a legally delivered by-value array, `value_or_zero` completes finitely for all inputs and qualifies as **P5**. Nevertheless, the inner element access `values[index]` depends on the branch condition `index < n`. The optimizer may **not** hoist `values[index]` speculatively above `if index < n` simply because the enclosing function is `P5`. Purity annotations apply to a boundary; inner operation preconditions must still be honored individually.

### 5. `predicate` Observes Versioned State

```flurry
predicate below_limit(source: *u32, limit: u32) {
    source.* < limit
}

fn read_bounded(source: *u32) -> u32 {
    assumes below_limit(source, 10);
    source.*
}
```

Dereferencing `source` inside `below_limit` still requires `source` to be valid and readable first—a `predicate` never invents dereference permission. The specification performs a deterministic observation over valid state without requiring the observed storage to live in `.constant`.

A passing `assumes` publishes a fact bound to that specific content version. If `source.*` is subsequently overwritten with `12`, the old fact is invalidated. Reference validity, state versions, and check results are managed by the program verification layer; `predicate` takes no `comptime` keyword and never enters PTC. Furthermore, because check failure has observable reporting, control-transfer, and cleanup effects, the optimizer cannot treat an unproved `assumes` as dead code merely because its decider is read-only.

### 6. Pure Tests Still Have Selection Precedence

```flurry
fn classify(value: u32) -> u32 {
    if value < 10 {
        1
    } else if value < 100 {
        2
    } else {
        3
    }
}
```

Both comparisons are **P5**, yet swapping their evaluation order changes `classify(3)` from `1` to `2`. Pattern-matching optimization must preserve the precedence order established by compile-time elaboration: the compiler may reshape decision trees, merge tests, or prepare independent tests in parallel when justified, provided the winning arm remains identical to original semantics and any downstream test depending on earlier bindings, enum tags, or bounds retains those dependencies. `TuplePatternView` generates these tests and control-flow structures at compile time; runtime purity analysis applies strictly to the generated runtime code.

### 7. Freshly Allocated Owned Values Preserve Resource Identity

```flurry
fn fresh_text() -> String {
    "same".to_string()
}

test {
    let first = fresh_text();
    let second = fresh_text();
    println("{} {}", first.as_str(), second.as_str());
}
```

`fresh_text` is analyzed according to the real `String` and allocator contracts. Because each call delivers ownership of an independent heap buffer—along with distinct allocation failure, allocator state, and destructor obligations—the optimizer may **not** replace `second` with a bitwise copy of `first`. A closed allocation contract belongs at most to **P1** (or **P0** if allocator effects are unknown), never **P4**, regardless of identical character contents. Any library offering shared immutable representations is classified according to its actual sharing and cleanup contract.

### 8. Hidden I/O via `Drop` and Handled Effect Regions

```flurry
struct Trace {
    id: u32,
}

impl Drop for Trace {
    fn drop(*self) {
        println("drop {}", self.id.*);
    }
}

fn apparently_quiet() {
    let local = Trace { id: 7 };
}
```

Although `apparently_quiet` contains no explicit I/O statement in its source text, exiting its scope executes `Trace.drop`, which prints output. Consequently, the entire function is **P0**: non-escaping local ownership never masks an observable `Drop`.

By the same rule, discharging an algebraic effect tag with a handler (`expr# { ... }`) incorporates the handler's own writes, allocations, and system events into the handled region's summary. A handled region earns a stronger purity tier only when the **combined** behavior of body plus handler leaves no unclosed observable effects—not merely because the effect row became empty.

### 9. Affine Transfer Tracked Separately from State Writes

```flurry
fn pass_text(value: String) -> String {
    value
}
```

When `pass_text`'s contract simply transfers the `String` descriptor and its existing heap-buffer ownership straight to the return value without killing the buffer or creating a new identity, the body itself exhibits value-pure behavior. Even so, the caller still consumes its by-value delivery right (`Once`) on `value`: the optimizer may never duplicate a single affine delivery into two, and must preserve exactly who runs `Drop` and when.

### 10. Bounded Writes Can Still Be Locally Reordered When Disjoint

```flurry
struct Pair {
    left: i32,
    right: i32,
}

fn set_left(pair: *Pair, value: i32)
where outcomes write(pair.left)
{
    pair.left.* = value;
}

fn set_right(pair: *Pair, value: i32)
where outcomes write(pair.right)
{
    pair.right.* = value;
}

fn set_both(pair: *Pair) {
    set_left(pair, 1);
    set_right(pair, 2);
}
```

Both `set_left` and `set_right` are **P1**. When `Pair`'s layout proves `separated(pair.left, pair.right)`, all entry preconditions hold, both assignments terminate finitely, and neither introduces other events or cleanups, the compiler may reorder the two calls in `set_both` without altering final memory state or observable behavior. Disjointness must come from `MemoryView` and layout proof—never from distinct field names on a `union` or overlapping views—and sequential reorderability does not by itself authorize concurrent reordering without meeting concurrency protocols.

### 11. Static Storage and Volatile Boundaries (DR-0016 & DR-0015)

```flurry
static LOOKUP: Array<u8, 4> = [10u8, 20u8, 30u8, 40u8];
static var mutable_count: u32 = 0u32;

-- Accepted (DR-0016): read-only immutable static without interior mutability is valid in P4.
pure fn lookup_entry(i: usize) -> u8 {
    if i < 4usize { LOOKUP[i] } else { 0u8 }
}

-- Rejected (DR-0016): static var is mutable external state, forbidden in pure fn.
-- pure fn bad_read_static_var() -> u32 { unsafe { mutable_count } }

struct MmioReg {
    ^attrs.mem.volatile
    status: u32,
}

-- Rejected (DR-0015): volatile field read is P0 and cannot appear in pure fn.
-- pure fn bad_read_mmio(reg: *MmioReg) -> u32 { reg.status.* }
```

## Key Differences from Rust, Zig, C, and C++

- **Compile-time evaluation vs. runtime purity**: Rust's `const fn`, C++'s `constexpr`, and Zig's `comptime` specify compile-time evaluability rather than a general runtime purity and termination hierarchy.
- **C and C++ compiler attributes**: Attributes such as `pure` and `const` in C/C++ compilers encode specific backend optimization assumptions, each with strict undefined-behavior boundaries rather than a verified six-tier source contract.
- **LLVM function attributes**: LLVM similarly separates memory effects (`memory(...)`), forward progress / return guarantees (`willreturn`), and speculation safety (`speculatable`), reflecting that these properties must be justified independently rather than unlocked by a single `readonly` label. See [LLVM Function Attributes](https://llvm.org/docs/LangRef.html#function-attributes).

## Runtime Implementation Guide

- **Zero runtime purity tags**: Purity tiers require no runtime tag or metadata. Calls, resource transfers, and cleanups execute normally unless static verification proves a transformation safe and eliminates or relocates them.
- **Cache keys and version invalidation**: Memoization or caching layers must include every genuine dependency and its validity range in the cache key. Identical pointer addresses at different content versions must never reuse stale cached outputs; whenever dynamic version checking is employed, the check and invalidation maintenance themselves carry observable runtime behavior and cost.
- **Handled effect regions**: A completely handled effect computation derives its runtime purity summary from the **combined** behavior of the handled body, the concrete handler implementation, and the handler's captured environment. Eliminating an effect tag from the row never by itself implies the handler performed no I/O, failure, or ownership transfer.

## Compiler Implementation Guide

### Analysis Summary

Every analyzed boundary $B$ produces a structured summary capturing all dimensions needed to validate transformations:

```text
Summary(B) =
  Read / write / kill footprints and dependent view identities
  Entry preconditions, relevant content versions, and execution-context dependencies
  Result dependencies, affine responsibility transfers, fresh identities, and escapes
  External events and ordering constraints (system, synchronization, volatile, atomic)
  Completion modes: normal result, error value, check failure, suspension, other control transfer, possible divergence
  Justification sources: local inference, verified contract, `verified` proof, checked dynamic evidence, trusted low-level boundary
```

Each guarantee can hold independently. Whenever a specific justification is missing, the compiler remains conservative and never assumes a transformation is legal simply because the headline purity tier looks high.

#### Four Critical Confusions to Prevent

1. **No writes $\ne$ no observable events**: Atomic loads, volatile reads, device register observations, and synchronization primitives carry count or ordering semantics. They classify as **P0** while retaining finer summaries for dedicated concurrency and memory-ordering passes.
2. **No memory effects $\ne$ freely duplicable or deletable**: Inputs or outputs may carry `Once` responsibilities. Deleting a call instruction must never drop argument evaluation, responsibility transfer, or result cleanup.
3. **Identical content $\ne$ identical resource identity**: Two freshly allocated owned values with identical bytes still own distinct allocations and cleanup obligations and cannot be merged into one owner.
4. **Deterministic computation $\ne$ arbitrary algebraic identities**: Floating-point associativity, integer overflow preconditions, and error propagation follow exact operational semantics; `pure` grants no extra algebraic rewrite axioms.

Additionally, keep the three resource traits strictly distinct in purity analysis:

- **`Copy`**: Grants only legal representation duplication; copying a pointer still aliases the same target region.
- **`Clone`**: An ordinary method call with its own explicit contract—it may read memory, allocate, or update reference counts, so purity is never inferred from the trait name `Clone`.
- **`Once`**: Governs affine ownership delivery; multiple valid observations *before* delivery do not count as duplicate consumption.

### Justification Criteria for Program Transformations

The following table states sufficient conditions for common compiler optimizations. Whenever any condition cannot be proved, the original computation is preserved; the compiler never needs to decide general semantic equivalence. **Optimization levels (`-O0` to `-O3`) control only how aggressively the compiler searches for and applies valid transformations—even the highest optimization level may never relax failure, divergence, or cleanup preservation rules.**

| Transformation | Core Conditions That Must Be Proved |
|---|---|
| **Common Subexpression Elimination (CSE)** | Identical inputs, call identity, and dependency content versions; earlier evaluation dominates the new site; no events or fresh identities that must be preserved; result reuse is compatible with affine responsibilities |
| **Dead Code Elimination (DCE)** | No required external behavior or cleanup; observable failure, suspension, and divergence are ruled out (or proved locally equivalent by control flow); argument evaluations are not silently dropped |
| **Loop-Invariant Code Motion (Hoisting)** | Data and state dependencies are stable across the hoisting range; entry preconditions and completion guarantees hold at the preheader even if the loop executes zero times; preserves resource responsibilities and cleanup order |
| **Speculative Hoisting from Branches** | All preconditions of the expression hold at the new location; executing it unconditionally introduces no new failure, divergence, observable event, or identity difference; preserves required preceding checks |
| **Reordering Two Computations (`A; B` $\to$ `B; A`)** | No value dependency between `A` and `B`; `write`/`kill` of each is separated from the other's `read`/`write`/validity requirements; control transfers, external events, and affine responsibility transfers commute |
| **Parallel Execution** | All reordering conditions hold, plus concurrent access eligibility, valid thread/handler context, and compatible cancellation and termination protocols (two ordinary `read`s alone are not a complete proof) |
| **Reordering Pattern Tests** | Preceding safety conditions hold, plus preserves match arm priority order, prefix binding dependencies, failure control flow, and actual cleanup semantics |

For instance, letting $\text{Mut}(A) = \text{write}(A) \cup \text{kill}(A)$ and $\text{Need}(B)$ include all regions read or required alive by $B$, proving $\text{Mut}(A) \perp \text{Need}(B)$ is only **one** part of reordering `A` and `B`; the compiler must still check write-write conflicts bidirectionally, affine resource flow, and external event ordering.

Similarly, mechanically mapping `P4` to LLVM `memory(none)` or `P2` to `readonly` is unsound: backend attributes carry their own rules regarding pointer capture, memory locations, unwinding, and forward progress. The backend must translate each proved guarantee individually. See [LLVM Memory Effects and Function Attributes](https://llvm.org/docs/LangRef.html#function-attributes).

#### Backend Attribute Lowering Requirements

| LLVM Function Attribute | Why Naive Tier Mapping Fails | Exact Flurry Summary Evidence Required |
|---|---|---|
| `memory(none)` | `P4` may still allocate/free private scratch or unwind on unproved checks unless ruled out | Zero entry-visible `read`/`write`/`kill`, zero observable allocation/allocator effects, no external events |
| `memory(read)` (`readonly`) | `P2` permits reading volatile-free memory, whereas `P0` atomic/volatile loads must never receive `readonly` | Zero `write`/`kill`, zero `system`/volatile/synchronizing reads, bounded read footprint |
| `willreturn` | `P4` does **not** guarantee termination (`spin()` is P4 yet diverges) | Explicit termination proof (`P5` or independent termination proof on valid domain) |
| `speculatable` | Even `P5` is domain-bounded (`requires` must hold; guarded loads cannot hoist above checks) | `P5` plus unconditional domain satisfaction (no trap, division by zero, or OOB under any bit pattern) |
| `nosync` | Volatile and atomic accesses (DR-0015 / DR-0016) observe cross-thread or hardware side effects | Zero `volatile`, zero `atomic`/synchronization primitives, zero external `system` calls |

### Computation and Verification Pipeline

1. Collect all primitive operations, calls, and implicit cleanups (`Drop`) on normalized IR (NIR).
2. Identify the computation boundary and isolate unaliased, non-escaping private temporary storage using escape evidence.
3. Compose sequential state transitions; at control-flow joins, take the union of possible effects and the intersection of guaranteed facts.
4. Substitute actual argument `MemoryView`s, captured environments, and context dependencies according to callee contracts.
5. Derive the strongest provable purity tier (`P0`–`P5`) alongside independent guarantees, and verify any explicit `pure` requirement.
6. Before applying any optimization, re-verify state stability, preconditions, control flow, and affine responsibilities across the exact transformation range.

A `P4` function whose termination is unknown remains completely valid in every position requiring only `P4`; lacking termination merely withholds DCE and speculative hoisting. Conversely, ordinary `P0` functions still benefit from optimizing subexpressions that carry stronger local proofs. All purity checks operate under the budgets and proof sources defined in [Contracts, Inference, and Verification](contracts-and-verification.md); the compiler never routes program behavior through PTC and never requires `safe` to prove global purity of arbitrary higher-order functions automatically.

### Purity Paths for `let-else` and Default Arguments

#### Dual-Path Verification of `let-else`

Inside a runtime `pure fn`, a `let-else` statement verifies the matching **success path** and the diverging **failure path** independently:

- The failure branch cannot reference pattern bindings that were never delivered.
- Local code candidates and pointer origins established inside the diverging failure branch do not pollute the success path.
- Both paths remain individually responsible for all implicit `Drop` cleanups and actual calls executed along that path.
- When the failure branch returns a function value early, its code candidates must still be retained on the function's exit summary so callers cannot prove purity solely from the success-path return value.

```flurry
pure fn checked_flag(flag: bool) -> bool {
    let true = flag else {
        return false;
    };
    true
}

-- Early-return function values preserve failure-exit code candidates:
fn impure_fn() -> u32 {
    println("impure");
    1u32
}

pure fn pure_fn_val() -> u32 { 0u32 }

-- The return summary includes BOTH `impure_fn` (failure exit) and `pure_fn_val` (success exit).
-- Calling the returned function inside a `pure fn` is therefore rejected.
fn choose_callback(ok: bool) -> fn() -> u32 {
    let true = ok else {
        return impure_fn;
    };
    pure_fn_val
}
```

#### `let-else` and Finite Completion in Default Arguments

Default argument expressions may also use `let-else`, subject to stricter completion rules:

1. **Both paths must prove finite completion and `P3` observation**: An infinite loop, potentially diverging recursion, or external write inside the `else` branch is never excused by early-return syntax.
2. **Implicit `Drop` included in termination**: Finite completion covers every implicit destructor executed on exit. Even if a default-value provider is marked runtime `pure fn`, if a `Drop` selected at its exit can diverge, it cannot serve as a finite default-argument provider.
3. **Fresh observation on pointer defaults**: A read-only pointer default observes the current storage state at each call site; `P3` evidence for a single evaluation never authorizes caching and reusing a previously read value across distinct calls.

```flurry
struct SpinningDrop {}
impl Drop for SpinningDrop {
    fn drop(*self) {
        while true {} -- Potentially diverging destructor
    }
}

-- Rejected as a default-argument provider: even though no external write occurs,
-- the implicit `SpinningDrop.drop` at function exit is not proved finitely terminating.
pure fn provider_with_diverging_drop() -> bool {
    let guard = SpinningDrop {};
    true
}

-- Rejected: failure branch of `let-else` in a default provider cannot diverge.
fn bad_default_let_else(flag: bool) -> bool {
    let true = flag else {
        while true {}
    };
    true
}
```

#### Affine Temporaries and User-Defined `Copy` in Default Expressions

When the `Drop` protocol is bound and external inputs are safely copyable, a default expression may construct affine arguments directly and pass them to a provider function:

- **Independent resource-verification boundary**: The compiler establishes a dedicated resource-verification boundary around the entire default expression, checking argument preparation, call delivery, intermediate temporaries, and cleanup along every exit—never checking the callee body in isolation.
- **Ownership boundary**: This boundary owns newly created temporaries, never acquires ownership of the caller's affine parameters, and forbids mutating external bindings. External non-`Copy` bindings remain restricted to read-only observation and can never be implicitly consumed during default evaluation.
- **Full `Copy` justification on user types**: Safely copyable external inputs include user-defined types with complete `Copy` justification under the bound `Copy` protocol. Finding `impl Copy` alone is insufficient: every representation component and cleanup responsibility must legally permit copying, so a type with a custom `Drop` cannot pass via a marker implementation.

For example, given bound `Copy` and `Drop` protocols, the default expression below copies `flag` into `consume`, leaving `take`'s body able to read the original `flag`, while the freshly constructed `Owned {}` carries its single cleanup obligation into the provider call:

```flurry
trait Copy {}
trait Drop {
    fn drop(*self);
}

struct Flag {
    value: bool,
}
impl Copy for Flag {}

struct Owned {}
impl Drop for Owned {
    fn drop(*self) {}
}

fn consume(value: Owned, flag: Flag) -> bool {
    flag.value
}

fn take(flag: Flag, .result: bool = consume(Owned {}, flag)) -> bool {
    result and flag.value
}

fn run() -> bool {
    take(Flag { value: true })
}
```

#### Pointer Newtypes and Whole-Value Pointer Loads in Default Expressions

- **Pointer newtypes**: The same rules extend to pointer newtypes with verified `Copy` eligibility, preserving the underlying target origin on copy. While `P3` analysis checks a read-only provider under the assumption that its input pointer is valid, each actual call site must still verify target liveness, initialization, and bounds—passing the address of a moved-out object into a default provider remains an error, writing to an external target violates `P3`, and mutations to the target between two calls are freshly observed on each call.
- **Whole-value loads through pointers**: Loading an entire user-defined value via dereference—such as `let copied = p.*; copied.value`—requires full `Copy` justification on the outer user-defined type. The compiler may **not** skip the outer `Copy` check simply because the final field projection `copied.value` has type `bool`. When the default expression or provider already has a resource-verification boundary, this check is delegated to the resource layer; types lacking `Copy` or carrying custom `Drop` remain rejected.

```flurry
struct TrackedFlag {
    value: bool,
}
impl Drop for TrackedFlag {
    fn drop(*self) {}
}

-- Rejected: `p.*` loads the entire `TrackedFlag`, which carries custom `Drop` and lacks valid `Copy`.
-- The fact that only `.value` (a `bool`) is read afterward does not bypass the outer `Copy` check.
fn bad_whole_load(p: *TrackedFlag) -> bool {
    let copied = p.*;
    copied.value
}

-- Accepted: direct field projection `p.value.*` reads only the `bool` field without copying `TrackedFlag`.
fn good_field_load(p: *TrackedFlag) -> bool {
    p.value.*
}
```

#### Summary of Default-Argument Purity and Resource Boundaries

| Default-Argument Construct | Purity Requirement | Resource / Termination Requirement |
|---|---|---|
| Pure literal or arithmetic expression | `P3` (typically `P5`) | Finite completion |
| `let-else` inside default expression or provider | Both success and `else` paths satisfy `P3` | Both paths—including implicit `Drop`—must prove finite completion |
| Constructing fresh affine temporaries (e.g., `Owned {}`) | Provider call and cleanup within `P3` boundary | Dedicated resource boundary owns temporaries and verifies all exit cleanups |
| Passing caller binding by value to default provider | Read-only observation of external state | Requires full `Copy` justification (representation + no custom `Drop`); non-`Copy` bindings stay read-only |
| Read-only pointer default (`p: *T`) | `P3` per individual evaluation | Call site verifies liveness, init, bounds; re-read freshly on every call (never cached across calls) |
| Whole-value pointer load (`let x = p.*`) | Same as read-only observation | Requires full `Copy` justification on outer type `T` |
