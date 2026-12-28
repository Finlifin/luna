# Inline and `quote fn`

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/functions/inline-and-quote.md)

## Introduction

There are two fundamentally different reasons a caller may want a callee's body expanded at a call site:

- **`inline fn`** expresses an optimization and lowering **intent** on an ordinary callable interface: the compiler may expand the body when profitable and permitted, while preserving exact ordinary-call semantics if expansion stops or is declined.
- **`quote fn`** makes **parameterized code splicing mandatory** as part of application semantics: every application MUST complete code splicing at compile time rather than leaving a runtime call to the `quote fn`.

Even when code is expanded into the call site, it remains a parameterized computation with strict call semantics—not textual macro substitution. Ordinary runtime arguments are evaluated **once** in source order before entering the expanded body, never duplicated by syntactic occurrence count.

## Syntax

```text
inline_function -> inline fn id(parameter*) (-> result)? clauses? (block | (= expr))
quote_function -> quote fn id(parameter*) (-> result)? clauses? (block | (= expr))
implicit_quote_parameter -> implicit quote parameter
application -> expr(argument*)
```

Ordinary calls to a `quote fn` reuse standard call argument syntax; contextual runtime inputs are declared via `implicit quote`. Complete rules for quoted code values, the single-hole restriction, and context substitutions are defined in [CMTT](../cmtt/index.md). Cross-stage value splicing for ordinary values is defined in [Cross-Stage Value Passing](../comptime/quoting-and-splicing.md).

## Formal Definition

### Capturing Container Value Parameters

A `quote` method declared inside a generic type or trait may directly read resolved value parameters belonging to its enclosing type or trait. During expansion, the compiler distinguishes `Type` inputs from value inputs according to the declaration, substituting earlier type parameters into dependent domains first.

```flurry
struct Switch where enabled: bool {
    pub quote fn choose(value: bool) -> bool {
        enabled and value
    }
}

fn run() -> bool {
    Switch<true>.choose(true) and not Switch<false>.choose(true)
}
```

`run()` evaluates to `true`. Key normative rules for container value-parameter captures:

1. **Mandatory expansion and single evaluation**: Both `choose` calls MUST expand, and each ordinary argument is evaluated exactly once. Even when `enabled` is `false`, any side effects of evaluating `value` MUST NOT be dropped before entering the expanded body.
2. **Trait defaults and implementations**: A trait default `quote` method uses the value parameters of the selected trait instance. After expanding an implementation method, the public interface's preconditions and postconditions MUST still be checked—erasing the call boundary never erases the contract.
3. **Unresolved values and normal-form heads**: Undetermined values are NOT treated as known constants, and expansion MUST NOT unfold normal-form type heads.
4. **Integer range and polynomial reasoning**: Resolved integer captures may participate in program-contract range and polynomial proofs—for example, when `amount = 3`, proving `value <= 255 - amount` from `value <= 252`.
5. **Domain validation and prover budgets**: Before establishing any fact, the integer's declared domain MUST be verified (`256` for `u8` or `-129` for `i8` cannot establish a valid input fact). Arbitrary-precision integers are additionally bounded by the prover's compute and size budgets; exhausting a budget never counts as proving a contract valid.

```flurry
struct Offset where amount: u8 {
    pub quote fn add_checked(value: u8) -> u8
    where requires value <= 255 - amount
    {
        value + amount
    }
}

fn bump(value: u8) -> u8
where requires value <= 252
{
    -- Resolved `amount = 3` lets the prover discharge `value <= 255 - 3` from `value <= 252`.
    Offset<3>.add_checked(value)
}
```

```flurry
-- Rejected: 256 violates the declared `u8` domain of `amount` and cannot establish any contract fact.
fn invalid_domain(value: u8) -> u8 {
    Offset<256>.add_checked(value)
}
```

#### Container Value-Capture Boundary Table

| Captured Container Input | Treated as Known Constant? | Contract / Prover Treatment |
|---|---|---|
| Resolved scalar (`bool`, `u8`, `i32`, etc.) within declared domain | Yes | Participates in range and polynomial contract proofs |
| Out-of-domain integer (e.g., `256` for `u8`, `-129` for `i8`) | No (rejected) | Rejected at domain check; never enters prover facts |
| Undetermined generic value parameter | No | Remains symbolic; never assumed equal to any constant |
| Normal-form type head (`Identity<T>`) | No | Retains head identity; body is never unfolded |
| Arbitrary-precision integer hitting prover budget | Bounded | Budget exhaustion rejects proof; never treated as valid |

### Own Value Clauses on `quote fn`

A `quote fn` may declare its own value clauses, whose values are either inferred from the type identity of ordinary arguments or supplied explicitly at the application site. Dependent defaults are evaluated only after preceding inputs resolve.

```flurry
struct Flag where enabled: bool {}
quote fn read(value: Flag<flag>) -> bool
where flag: bool, .fallback: bool = flag { fallback }

fn run() -> bool {
    read(Flag<true>{}) and not read(Flag<false>{})
        and read<false, .fallback = true>(Flag<false>{})
}
```

All three `read` calls expand at splice time, leaving zero runtime calls to `read`:
- `read(Flag<true>{})` infers `flag = true` and defaults `.fallback = true`.
- `read(Flag<false>{})` infers `flag = false` and defaults `.fallback = false`.
- `read<false, .fallback = true>(Flag<false>{})` explicitly overrides `.fallback` to `true`.

Value clauses still validate their declared domains. Crucially, accepting value clauses does **not** turn a `quote fn` into a `comptime fn`.

### Three Distinct Mechanisms

Flurry strictly separates ordinary/inline calls, compile-time execution, and mandatory code splicing:

| Construct | Mandatory Compile-Time Work | Runtime Body Behavior |
|---|---|---|
| Plain / `inline fn` | Call checked against interface; `inline` records inlining intent | May remain a valid runtime call; any optimization must preserve observable behavior |
| `comptime fn` | Result MUST be computed at compile time | Cannot leave a runtime fallback call to finish the computation |
| `quote fn` | Parameterized code splicing MUST complete | Spliced code executes its runtime operations at the call site |

Two critical distinctions follow from this table:

1. **`quote fn` is NOT `comptime fn`**: All quoted code is itself a comptime value, yet the computation described *inside* that quoted code may be completely runtime. A `comptime fn` returning a code description and a `quote fn` guaranteeing splice-on-application obey different application rules.
2. **Three orthogonal axes**: `inline if` and other compile-time control-flow constructs perform branch selection at instantiation time. A plain `fn` can contain `inline if` while remaining an ordinary runtime call; conversely, a `quote fn` can splice code containing an ordinary runtime `if` whose branch waits for a runtime condition. Function expansion, compile-time branch selection, and runtime evaluation are three independent mechanisms.

### `inline fn` Preservation, Mid-End Expansion, and Effect Elimination

This section specifies the exact pipeline semantics of `inline fn` from parsing through mid-end `BodyIr` transformation.

#### 1. Intent Preservation Across Phases

- The `inline fn` declaration intent is preserved through parsing, HIR, `BodyIr`/FCU, and concrete IIR instances, appearing as `(inline true)` in IR dumps.
- Generic instances, comptime-argument instances, deferred-signature instances, and selected trait methods each preserve their own declaration's inline intent.
- `pure` and `comptime` stages continue to be checked independently.
- On the default non-staged path, an `inline fn` starts as an ordinary call; calls carrying `comptime` arguments attempt expansion once materialized (see below).

#### 2. Mid-End `BodyIr` Inlining of Direct Calls

Mid-end inlining operates on `BodyIr` for ordinary runtime direct calls:

- **Reused lowering machinery**: Expansion reuses hygienic renaming, default-argument preparation, contract lowering, and return-boundary lowering.
- **Iterative chain expansion**: Within the same pass, non-recursive `inline` calls appearing inside the copied body continue to expand.
- **Termination and fallback**: When the active expansion chain encounters a declaration already on the chain (recursion cycle), reaches the depth limit, or exhausts its expansion budget, the remaining call stays an ordinary runtime call.
- **Transactional rollback**: If a candidate expansion fails, all code and metadata changes for that candidate are rolled back cleanly and the original call is preserved.
- **Post-transform re-verification**: After transformation, the caller re-runs resource verification and cleanup-plan publication over the resulting `BodyIr`.

#### 3. Comptime-Argument `inline fn` Calls

An `inline fn` with `comptime` parameters waits until its comptime inputs are bound, then retries expansion:

- Plain `inline` direct calls, generic calls, and concrete trait method calls inside its body may continue expanding, followed by closed direct inline handler elimination.
- Type requirements, interface contracts, single evaluation of arguments, and resource cleanup boundaries are all preserved.
- Encountering the same declaration in a recursive chain or hitting the depth limit preserves an ordinary call; `inline fn` never acquires `quote fn`'s mandatory-expansion semantics (see [Algebraic Effects](../algebraic-effect-and-delimited-continuation/algebraic-effect.md)).

#### 4. Concrete Trait Method Selection, Contract Merging, and Associated Type Normalization

When expanding a concrete trait method call:

1. **Checked impl selection**: Retrieve the `inline` method body through checked trait-implementation selection and merge the interface's program contracts before expansion.
2. **Contract deduplication**: Under the implementation's parameter, result, and entry-snapshot bindings, inherited predicates that are syntactically/semantically identical are not inserted twice. When an implementation relaxes preconditions, inherited guarantees guarded by entry snapshots are recognized and preserved, while distinct predicates declared by the implementation itself are checked separately.
3. **Pass-local selection cache**: Within one transformation round, selection results are cached by the full representation of `(interface, member, Self, interface_args, method_args)`. Opaque normal-form heads are never unfolded to manufacture cache hits.
4. **Open and indirect calls**: Selections with still-open type inputs and indirect calls remain ordinary calls.
5. **Associated type normalization**: Once generic type arguments are resolved, candidate expansion normalizes associated type annotations in the signature, body, default values, and contracts using checked implementations (for example, `emit<T.as(Producer).Item>` aligns with `emit<bool>` once `Item` resolves to `bool`). This step neither invokes type functions, nor unfolds normal-form heads, nor treats still-open projections as resolved instances.

```flurry
trait Producer {
    assoc Item: Type;
    inline fn produce(*self) -> Self.Item;
}

struct FlagProducer {
    flag: bool,
}

impl Producer for FlagProducer {
    assoc Item: Type = bool;
    inline fn produce(*self) -> bool { self.flag.* }
}

inline fn emit(value: V) -> V where V { value }

inline fn forward(p: *T) -> T.as(Producer).Item
where T, requires T :- Producer
{
    emit<T.as(Producer).Item>(p.produce())
}
```

When `forward` expands for `T = FlagProducer`, `T.as(Producer).Item` normalizes to `bool` using the checked `impl Producer for FlagProducer`, aligning the inner `emit<T.as(Producer).Item>` call directly with `emit<bool>`.

#### Mid-End Inlining Continuation vs. Fallback Matrix

| Condition Encountered During `BodyIr` Inlining | Action Taken |
|---|---|
| Direct non-recursive `inline fn` call inside expanded body | Continues expanding within the same pass |
| Recursive call to a declaration already active on the expansion chain | Stops chain and preserves ordinary runtime call |
| Expansion depth limit or code-size budget exhausted | Stops expansion and preserves remaining ordinary calls |
| Candidate expansion fails any lowering/checking precondition | Rolls back candidate code & metadata; retains ordinary call |
| Open generic/associated type input or indirect call target | Retains ordinary call without speculative expansion |
| Concrete trait method with checked `inline` impl | Expands impl body with deduplicated interface contracts |
| Effectful closure or unexpanded effectful callee | Preserves ordinary effect handler execution path |

#### 5. Closed Direct Inline Effect Lowering

Once a callee has been expanded, requests and handler arms of a closed direct inline effect can be lowered together into local pattern matching:

| Feature | Required Lowering Invariant |
|---|---|
| Request arguments | Evaluated once in source order; arm order and local cleanup preserved |
| Explicit `resume` | Uses a request-private result delivery boundary returning directly to the request site; any `return` inside the request argument itself stays outside that boundary |
| Handler `return` | Targets the enclosing caller function, executing cleanup across the expanded callee |
| Handler `break` / `continue` | Targets the lexical loop enclosing the handler installation, executing cleanup across the expanded callee |
| Handler-local loops | Receive fresh loop identities per expanded copy; previously expanded inline/quote calls copy together with their result-slot cleanup evidence |
| Effect-free closures | Preserve their own call and `return` boundaries; capture identities re-establish against new bindings, and owned captures plus pointer sources are re-checked during post-transform verification |
| Nested closed installations | Expand inner-first; callee's effect row may be a subset or reordered relative to the current row, verified per-slot against full operation identity |
| Outer-effect forwarding arms | Normalize the handler against the installation site's outer row and remap outer slots in the body; requesting the same operation outward MUST NOT re-enter the current handler, allowing multi-layer map/filter pipelines to eliminate layer-by-layer |
| Partial direct handlers | Append a final outer-request arm forwarding the original payload via the checked fallback slot; arms whose pattern or guard fails roll back cleanly without re-evaluating arguments; once the outer handler returns, subsequent requests still enter the original inner arms |
| Effectful closures & unexpanded effectful callees | Retain ordinary handler execution paths; general joint control-flow transforms remain future work |

#### Multi-Layer Direct Effect Pipelines and Partial Handlers

Consider a layered pipeline where an inner `inline` stage emits events into an outer handler (map/filter style):

1. The inner closed installation expands first, turning its effect requests into local pattern matching against the inner handler arms.
2. When an inner arm directly requests an operation from an outer effect row, the pass normalizes the handler against the installation site's outer row and remaps outer slots into the body.
3. Because requesting the same operation outward does NOT re-enter the current handler, each layer eliminates cleanly in sequence without infinite re-entry.
4. For a **partial** direct handler that handles only a subset of payloads (e.g., matching specific variants or guarded cases), expansion appends a final fallback arm that forwards the original payload through the checked outer slot. Any inner arm whose pattern or guard fails rolls back cleanly without re-evaluating request arguments, and once the outer handler returns, subsequent requests continue entering the original inner handler arms.

```flurry
inline effect emit(value: u32) -> u32;

inline fn emit_doubled(x: u32) -> #emit u32 {
    let first = emit(x)#;
    let second = emit(x + 1)#;
    first + second
}

fn run_closed_direct(input: u32) -> u32 {
    var scale: u32 = 2;
    emit_doubled(input)# {
        emit(v) => resume (v * scale),
    }
}
```

Once `emit_doubled` expands inside `run_closed_direct`, both `emit(...)#` requests become closed direct inline effect requests:
- Each request's argument (`input`, then `input + 1`) evaluates once in source order before entering the lowered pattern match.
- `resume (v * scale)` delivers its value through a request-private boundary back to `first` (and then `second`).
- If a handler arm instead executed `return 0`, that `return` would exit `run_closed_direct` directly while running cleanup for any locals alive inside the expanded `emit_doubled` scope.
- Because the handler installation is completely closed after lowering, no dynamic effect frame or indirect handler dispatch remains at runtime.

Similarly, a **partial** direct handler intercepts selected payloads and forwards all remaining payloads outward without re-evaluating request arguments:

```flurry
inline fn forward_small(x: u32) -> #emit u32 {
    emit_doubled(x)# {
        emit(v) if v == 0 => resume 100,
    }
}

fn run_layered(input: u32) -> u32 {
    forward_small(input)# {
        emit(v) => resume (v + 1),
    }
}
```

Tracing `run_layered(0)`:
1. The inner partial handler intercepts `emit(0)#` (`v == 0` succeeds) and resumes with `100`.
2. For the second request `emit(1)#`, the inner guard `v == 0` fails, rolling back cleanly without re-evaluating `x + 1`.
3. The synthesized fallback arm forwards the original payload `1` through the checked outer slot to `run_layered`'s handler, which resumes with `2`.
4. After the outer handler resumes, any further requests inside `emit_doubled` still enter the original inner handler arms first.
5. `run_layered(0)` evaluates to `102`, with both handler layers completely eliminated into local control flow.

#### 6. Immediate Tail-Call Local Function Alias Reconnection

Within the inline expansion chain, a local alias immediately consumed by a tail call can be reconnected to its known target—for example:

```flurry
let first = leaf;
let action = first;
action(item)
```

Effect-call row-mapping wrappers are preserved across this reconnection.

**Strict safety condition**: Reconnection is permitted ONLY when there are **no** intervening operations between acquiring the alias and invoking it, AND the argument expressions neither read, mutate, nor capture that alias binding. When any such observation exists, the original call MUST be preserved. For example:

```flurry
var action = leaf;
action(do {
    action = other;
    item
})
```

Here evaluation MUST acquire the original callee (`leaf`) before executing the argument's assignment (`action = other`); rewriting the call to `other` would violate evaluation order and is forbidden.

| Alias Pattern | Reconnectable? | Reason |
|---|---|---|
| `let a = leaf; let b = a; b(x)` | Yes | Straight-line immutable alias chain with no intervening operations |
| `let a = leaf; log(); a(x)` | No | Intervening operation between alias acquisition and call |
| `var a = leaf; a(do { a = other; x })` | No | Argument mutates `a`; callee must be acquired before argument runs |
| `let a = leaf; a(inspect(a))` | No | Argument reads/observes the alias binding `a` |
| `let a = leaf; a(make_cb(\|\| a(0)))` | No | Argument captures the alias binding `a` |

#### 7. Return Boundaries and Pattern-Guard Expansion

Return lowering inside an expanded body follows exact boundary rules:

- **No lexical `return`**: The tail expression delivers the result directly while retaining ordinary block scopes and cleanup.
- **Tail-position explicit `return` without postconditions**: Including tail-position `if`/`match` branches, may deliver directly without a private return slot.
- **Early exit skipping subsequent statements**: Requires a generated private return storage slot and explicit exit boundary.
- **Explicit `return` with postconditions**: Preserves the exit boundary so postcondition checks execute **before** local cleanup runs.
- **Closures inside expanded bodies**: A `return` inside a closure body targets the closure itself, whereas capture-initializer expressions belong to the outer function.

This boundary model allows scalar-observation functions—including those with early returns—to expand directly inside pattern guards, with default arguments still evaluated once:

```flurry
inline fn accepts(value: bool) -> bool {
    if value { return true; }
    false
}

fn select(input: bool) -> bool {
    input match {
        value if accepts(value) => true,
        _ => false,
    }
}
```

When ordinary function expansion is enabled, `accepts`'s early `return true` ends only that expanded call; if the guard evaluates to `false`, matching proceeds to the next arm. Both the private return slot and parameter bindings receive fresh identities. Local computed patterns, guarded bindings, `or`-exported bindings, and `let-else` inside expanded bodies use ordinary matching and cleanup plans—for instance, replacing `accepts` with:

```flurry
inline fn accepts(value: bool) -> bool {
    let ready if ready = value else { return false; };
    ready
}
```

Here `return false` exits only the expanded `accepts` call. Scalar or `Copy` code bindings exported by a succeeding arm may participate in further local computations, and `var` bindings may update within the observation region. Renamed bindings must originate from bindings actually exported by that arm and must never overwrite existing caller variables.

#### 8. Owned Local Values, Factories, and Observation Verification in Pattern Guards

Guard verification validates local bindings, loop targets, and the observation contract of every concrete call in the region, then publishes cleanup plans through ordinary resource analysis. Expanding inside a guard never grants permission to mutate caller variables, write through pointers, or move/consume caller-owned resources.

Ordinary observation blocks (`do` blocks in guards) and generated return regions share the same checker:

- **Permitted owned locals**: Allowed when the type's layout contains **no data pointers** and its statically fixed `Drop` implementation is proven **non-rejecting**. This precondition is verified at responsibility acquisition; actual exit still runs the normal cleanup plan (covering nested fields, enum arms, overwriting old values, and early exits).
- **Not yet wired**: Delivering caller-owned inputs into guard helpers, capturing closures inside guard observation regions, pointer-bearing owned locals, and potentially-rejecting pre/postconditions (which require failure-path resource transfer). Known-tautological pre/postconditions keep their check positions.

Example with an owned local cleaned up on every call and every failed guard arm:

```flurry
struct Scratch {}
impl Drop for Scratch {
    fn drop(*self) {}
}

inline fn accepts(value: bool) -> bool {
    let scratch = Scratch {};
    if value { return true; }
    false
}
```

The same local responsibility may also be written directly inside a guard's `do` block without generating a private return slot:

```flurry
fn select(input: bool) -> bool {
    input match {
        value if do {
            let scratch = Scratch {};
            value
        } => true,
        _ => false,
    }
}
```

**Transitive `Drop` and factory checking**:

1. **Nested `Drop` locals**: A `Drop` implementation inside an observation region may create and clean up its own local objects. Verification follows the selected `Drop` implementation recursively, instantiating generic calls with their concrete type arguments; safety of one instantiation never substitutes for another. Cyclic cleanup dependencies or exhausted analysis budgets fail verification rather than counting as a non-rejecting proof. All of this belongs to program/resource verification, not PTC.
2. **Known factories**: Local owned objects may be produced by known factory calls when both the factory call and the returned object's `Drop` carry non-rejecting evidence. Checked observation calls may accept scalars, `Copy` code values, and pointer-free owned values newly created inside the region (temporaries, factory outputs, or local fields)—they MUST never consume preexisting owners from outside the observation region.

```flurry
fn make_scratch() -> Scratch { Scratch {} }

fn select_from_factory(input: bool) -> bool {
    input match {
        value if do {
            let scratch = make_scratch();
            value
        } => true,
        _ => false,
    }
}
```

3. **Factory result manipulation**: Factory outputs may be bound, field-projected, or used to overwrite existing local variables. Overwriting evaluates the new value first and cleans up the old value afterward; when a match arm fails, the newly acquired result is cleaned up before trying the next arm. Expanding factory calls MUST preserve these exact orders. A `Copy` function pointer with complete candidate evidence may act as a factory target; an unknown target is never allowed merely because its return type has a pointer-free layout.
4. **Helper calls consuming region-local owned values**: Ownership transfers once per standard call rules. Default arguments may read scalar fields of already-prepared arguments, but MUST NOT consume an argument that still needs to be delivered to the callee; default expressions still require stability and termination evidence.

```flurry
fn inspect_scratch(scratch: Scratch, .selected: bool = true) -> bool {
    selected
}

fn select_with_helper(input: bool) -> bool {
    input match {
        value if do {
            let scratch = make_scratch();
            inspect_scratch(scratch, .selected = value)
        } => true,
        _ => false,
    }
}
```

Here `scratch` moves into `inspect_scratch` and drops when `inspect_scratch` exits; if the guard returns `false`, `scratch` is NOT dropped a second time, and any subsequent read or re-pass of `scratch` after the move remains a compile-time error. Code fields stored inside objects retain concrete provenance; an unknown callback is never assumed non-rejecting based on its function type alone.

5. **Generic factories and cache identity**: Generic factories are verified per concrete instantiation:

```flurry
struct Box where T { value: T }
fn wrap(value: T) -> Box<T> where T { Box<T> { value: value } }

fn select_generic(input: bool) -> bool {
    input match {
        value if do {
            let boxed = wrap(value);
            boxed.value
        } => true,
        _ => false,
    }
}
```

Non-rejection cache keys include both the declaration and its **complete type arguments**—two instantiations with identical field layouts may select different `Drop` implementations and CANNOT share cached results by declaration alone. Nested generic calls substitute type arguments layer-by-layer while preserving normal-form heads; substitution and recursive checking obey budgets and never publish success evidence upon exhaustion. Caching analysis conclusions never reduces actual runtime call counts.

6. **Non-trivial `Drop` obligations**: In the `Scratch` examples above, the empty destructor establishes non-rejection evidence. If `Drop` instead performed a potentially failing check, observation verification MUST preserve that rejection obligation and MUST NOT delete `scratch` merely because its fields were never read.
7. **`void`-returning observation helpers**: Observation regions may call helpers returning `void` (including indirect calls via known code pointers, default arguments, and local bindings). Omitting a return value does NOT mean "side-effect-free": the actual body must still satisfy observation contracts, and potentially rejecting or unknown-origin calls remain forbidden. If a match arm fails, already-executed helper calls are NOT rolled back; if the next arm calls the helper again, that is a separate execution. Expansion MUST preserve exact call counts and ordering.
8. **Shared finite CFG facts**: Observation checking, rejection analysis, and memory summaries share finite control-flow facts—constant-selected branches, boolean short-circuiting, and unreachable block suffixes after definite exits follow actual reachability. Return expressions and evaluated default arguments still undergo full checking, while paths reachable under unknown conditions retain all read, write, and rejection obligations.

#### Pattern-Guard Observation Region Eligibility Matrix

| Construct Inside Guard / Expanded Guard Helper | Permitted? | Governing Rule |
|---|---|---|
| Local scalar `let` / `var` computations & `let-else` | Yes | Fresh identities; updates stay confined to the observation region |
| Pointer-free owned local with statically fixed non-rejecting `Drop` | Yes | Checked at acquisition; normal cleanup runs on arm exit/failure |
| Known factory returning pointer-free owned local | Yes | Both factory body and returned type's `Drop` require non-rejecting evidence |
| Known `Copy` function pointer with complete candidate evidence | Yes | Checked per concrete candidate; unknown target rejected |
| `void`-returning helper satisfying observation contract | Yes | Call count and ordering preserved; NOT rolled back if arm fails |
| Mutating an outer caller variable or writing through a pointer | **No** | Observation regions cannot modify caller state |
| Moving/consuming a caller-owned resource from outside the guard | **No** | Guards cannot consume preexisting outer owners |
| Pointer-bearing owned locals or capturing closures inside guard | Not yet wired | Rejected until full observation-region support is connected |
| Potentially-rejecting pre/postcondition or cyclic `Drop` check | **No** | Requires failure-path resource transfer; cycle/budget exhaustion fails |

The following standalone rejection illustrates the strict isolation of caller state inside a guard:

```flurry
-- Rejected: expanding an inline helper inside a match guard never grants
-- permission to mutate an outer caller variable.
fn invalid_guard_mutation(input: bool) -> bool {
    var count: u32 = 0;
    let p = count.ref;
    input match {
        value if do {
            p.* += 1;
            value
        } => true,
        _ => false,
    }
}
```

### Arguments Evaluated Once

Ordinary runtime arguments to `quote fn` (and `inline fn`) obey strict call-by-value preparation:

1. **Exact evaluation count**: Every explicit runtime argument evaluates **once** in source order and binds to a fresh formal parameter binding.
2. **No duplication**: Referencing a formal parameter multiple times inside the body reads the bound value rather than re-evaluating the caller's argument expression.
3. **No elision**: Failing to reference a formal parameter inside the body does NOT automatically suppress the caller's argument evaluation or its side effects.
4. **Fresh binding identity, preserved pointee identity**: Only the parameter binding identity is fresh—pointers passed as arguments retain their original target object identities, aliasing relationships, and resource dependencies.
5. **No mixing ordinary and contextual inputs**: Ordinary parameters receive values delivered by the current call; contextual (`implicit quote`) inputs denote runtime bindings that the generated code will access. Code splicing copies checked code structure—it does not implicitly copy captured resources or pointees.
6. **Preserved interface obligations**: Splicing preserves the function's return contract, control-flow targets, error propagation, and local cleanup. Expansion never extends a local address's lifetime and never cancels exit responsibilities.

### Contextual Inputs

`implicit quote` declares a runtime contextual variable required by a `quote fn`:

- It connects through a valid context correspondence; routine call sites do not need to write an explicit substitution map at every splice.
- The correspondence MUST preserve binding identity, type, and dependencies—merely matching an identifier name in scope is insufficient when type or dependency requirements do not align.
- Explicit named supply (`.context = binding`) must likewise deliver a valid symbol/binding rather than pretending an already-read value is a contextual variable.
- Compile-time splicing constructs the access descriptor; actual runtime reads and writes happen in the generated program.

### Code Splicing Boundaries

CMTT code in Flurry uses a **rank-1, two-stage, runtime-only** context model:

- Each `quote` unit may contain **at most one splice point** (single-hole rule).
- Calling a `quote fn` inside a `quote` counts as **one implicit splice point**.
- An ordinary runtime function body is **not** automatically a `quote`, so it may contain multiple independent `quote fn` applications.
- Code transported through `Any`/`any`, containers, or aliases retains its original category (`expr`, `pattern`, or `arm`), context, and splice restrictions. Before its concrete interface is recovered, it CANNOT be assumed callable as an ordinary runtime function pointer.
- Every `quote fn` application MUST complete expansion. Arbitrary code generation is not guaranteed to terminate; if mandatory splicing fails or exhausts compiler resources, compilation fails with an error—the compiler MUST never silently fall back to emitting an ordinary runtime call to the `quote fn`. Calls to ordinary `fn`s inside the spliced body remain normal runtime calls.

#### Splice-Point Counting Table

| Location | How Splice Points Are Counted |
|---|---|
| A `quote` with no explicit splice and no `quote fn` call | 0 holes — allowed |
| A `quote` with one explicit `~<...>` splice | 1 splice point — allowed |
| A `quote` with one `quote fn` application | 1 implicit splice point — allowed |
| One `quote` whose two runtime `if`/`else` branches each contain a splice | 2 splice points — **rejected** (branch mutual exclusion does NOT waive the single-hole rule) |
| Two independent `quote fn` calls inside an ordinary runtime `fn` body | Enclosing body is not a `quote`; each application is checked independently — allowed |

#### Three Code Categories

- **`expr` code**: Consumes bindings provided by its contextual interface.
- **`pattern` code**: Produces fresh bindings upon a successful match.
- **`arm` code**: Pairs a pattern with a body consuming that pattern's success bindings.

`quote fn` and [Function-Level Patterns](pattern-functions.md) provide the surface syntax for `arm` code; none of the three categories can be treated as an ordinary environment-free runtime function value.

## Common Examples

### Inlining Intent vs. Mandatory Splicing

```flurry
inline fn smaller(left: u32, right: u32) -> u32 {
    if left < right {
        left
    } else {
        right
    }
}

quote fn smaller_code(left: u32, right: u32) -> u32 {
    if left < right {
        left
    } else {
        right
    }
}

test {
    println("{} {}", smaller(8, 3), smaller_code(8, 3));
}
```

**Output:** `3 3`.

Both produce the same numeric result, yet `smaller` merely signals inlining intent whereas `smaller_code` MUST complete code splicing. Expanding `smaller_code` does not require knowing `left` or `right` at comptime—the spliced `if left < right` remains a runtime comparison.

### Repeated Parameter Use Does Not Re-Evaluate the Argument

```flurry
quote fn twice(value: u32) -> u32 {
    value + value
}

fn produce() -> u32 {
    println("produce");
    21
}

test {
    println("{}", twice(produce()));
}
```

**Output:** `produce`, then `42`.

Its argument-delivery behavior corresponds to the following standalone test:

```flurry
test {
    let result = do {
        let argument = produce();
        argument + argument
    }
    println("{}", result);
}
```

Actual splicing creates a hygienic fresh binding that cannot collide with or capture a caller variable that happens to be named `argument`.

### Unused Ordinary Arguments Still Execute

```flurry
quote fn constant(value: u32) -> u32 {
    5
}

test {
    println("{}", constant(produce()));
}
```

**Output:** `produce`, then `5`.

Dropping `produce()` simply because `constant`'s expanded body ignores `value` would alter observable program behavior.

### Contextual Variables Preserve the Actual Runtime Object

```flurry
struct Context {
    base: u32,
}

quote fn shifted(value: u32, implicit quote context: *Context) -> u32 {
    value + context.base.*
}

test {
    let state = Context { base: 10 }
    let context = state.ref;
    let first = shifted(1, .context = context);
    state.base = 20;
    let second = shifted(1, .context = context);
    println("{} {}", first, second);
}
```

**Output:** `11 21`.

Contextual splicing binds to the live `context` pointer without reading or freezing `state.base` at comptime. Explicit `.context = context` shows the supplied source; when omitted, implicit substitution supplies the valid binding in scope.

### Automatic Splicing from a Template's Known Context

```flurry
quote fn read_current(implicit quote current: *u32) -> u32 {
    current.*
}

template fn with_current(
    value: u32,
    quote lambda body: < current: *u32 |- u32 >,
) -> u32 {
    let stored = value;
    let current = stored.ref;
    ~<body>
}

fn selected_value use with_current {
    read_current()
}

test {
    println("{}", selected_value(7));
}
```

**Output:** `7`.

`body`'s contextual interface already provides `current: *u32`, so `read_current()` splices against that correspondence with no manual substitution map at the call site. `stored` is created at runtime during each call to `selected_value`; `read_current` never reads `stored` at comptime. See [CMTT-Based Body Reuse](templates.md#cmtt-based-body-reuse) for full template mechanics.

### Fresh Parameter Bindings Preserve Real Aliasing

```flurry
quote fn store_then_read(target: *u32, source: *u32) -> u32 {
    target.* = 9;
    source.*
}

test {
    let value: u32 = 3;
    let result = store_then_read(value.ref, value.ref);
    println("{} {}", result, value);
}
```

**Output:** `9 9`.

Although `target` and `source` are distinct fresh parameter bindings, both point to the exact same runtime object `value`. Expansion MUST NOT treat them as disjoint storage and MUST NOT hoist `source.*` before `target.* = 9`.

### Multiple Independent Splices Inside an Ordinary Runtime Body

```flurry
fn combine(left: u32, right: u32) -> u32 {
    let first = twice(left);
    let second = twice(right);
    first + second
}

test {
    println("{}", combine(2, 3));
}
```

**Output:** `10`.

`combine` is a plain runtime function body, not a `quote` expression, so its two calls to `twice` are not subject to the single-hole quote restriction.

By contrast, placing two splices inside a single `quote` expression—even in mutually exclusive runtime branches—is rejected:

```flurry
-- Rejected: a single quote contains two splice points across runtime branches.
comptime fn invalid_two_holes(
    a: <|- u32>,
    b: <|- u32>,
) -> <flag: bool |- u32> {
    '(if flag { ~<a> } else { ~<b> })
}
```

### Code Expansion Preserves Local Cleanup Scope

```flurry
struct Trace {
    id: u32,
}

impl Drop for Trace {
    fn drop(*self) {
        println("drop {}", self.id.*);
    }
}

quote fn observed(value: u32) -> u32 {
    let trace = Trace { id: value }
    value
}

test {
    let result = observed(7);
    println("result {}", result);
}
```

**Output:** `drop 7`, then `result 7`.

`trace` belongs to the semantic scope of the spliced `observed(7)` invocation. Its `Drop` MUST run at the end of that invocation—neither delayed until the end of the enclosing `test` block nor elided merely because the return value ignores `trace`.

### Named Arguments Preserve Source Evaluation Order and Parameter Cleanup Order

Continuing with `Trace`:

```flurry
fn make_trace(id: u32) -> Trace {
    println("make {}", id);
    Trace { id: id }
}

quote fn take_pair(first: Trace, second: Trace) -> u32 {
    first.id + second.id
}

test {
    let sum = take_pair(.second = make_trace(2), .first = make_trace(1));
    println("sum {}", sum);
}
```

**Output:**
1. `make 2` — explicit arguments evaluate in **source order** (`.second` first).
2. `make 1` — then `.first` evaluates.
3. `drop 2` — inside the spliced body, parameters bind in declaration order (`first`, `second`) and clean up in reverse declaration order (`second`, then `first`).
4. `drop 1` — `first` drops next.
5. `sum 3` — caller continues after the invocation's scope has finished cleaning up.

### Rejected: Passing a Read Value as a Contextual Input

Continuing with `Context` and `shifted`:

```flurry
-- Rejected: `implicit quote context: *Context` requires a valid contextual binding,
-- not an unrelated scalar value or mismatched type.
fn invalid_contextual_supply() -> u32 {
    let state = Context { base: 10 }
    shifted(1, .context = state.base)
}
```

Explicit named supply to an `implicit quote` parameter must deliver a valid contextual binding matching both the required type (`*Context`) and dependency contract.

### Comptime-Parameterized `inline fn` vs. Recursive Fallback

```flurry
inline fn step(comptime add_one: bool, value: u32) -> u32 {
    inline if add_one {
        value + 1
    } else {
        value
    }
}

inline fn countdown(n: u32) -> u32 {
    if n == 0 {
        0
    } else {
        countdown(n - 1)
    }
}

test {
    let a = step(true, 41);
    let b = countdown(3);
    println("{} {}", a, b);
}
```

**Output:** `42 0`.

- `step(true, 41)` waits for `comptime add_one = true` to bind, materializes the `inline if` branch (`value + 1`), and retries mid-end expansion.
- `countdown(3)` is a recursive `inline fn`: when the expansion chain encounters `countdown` again (or reaches the configured depth limit), expansion stops cleanly and leaves an ordinary runtime call to `countdown`.

### Rejected: Recursive `quote fn` Cannot Silently Fall Back to a Runtime Call

```flurry
-- Rejected: `quote fn` mandates compile-time splicing completion.
-- Unbounded recursion exhausts splicing limits and fails compilation rather than
-- emitting a runtime recursive call to `bad_quote_loop`.
quote fn bad_quote_loop(n: u32) -> u32 {
    if n == 0 {
        0
    } else {
        bad_quote_loop(n - 1)
    }
}
```

Whereas `inline fn` degrades gracefully to an ordinary runtime call upon recursion or budget exhaustion, `quote fn` guarantees that no runtime call to the `quote fn` itself can ever remain; an unexpandable `quote fn` is always a compile-time error.

## Key Differences from Rust, Zig, C, and C++

- **C++ `inline`**: C++ `inline` governs linkage and provides an optimization hint without requiring call-site expansion ([C++ inline](https://eel.is/c++draft/dcl.inline)). Flurry separates optimization intent (`inline fn`) from mandatory contextual code splicing (`quote fn`).
- **Zig `inline fn`**: Zig integrates mandatory inlining directly into function call semantics ([Zig inline functions](https://ziglang.org/documentation/master/#inline-fn)). Flurry's `quote fn` additionally carries typed CMTT code contexts, explicit stage interfaces, and single-hole guarantees rather than acting solely as an inline directive or token macro.
- **C function-like macros**: C preprocessor macros expand argument tokens textually, risking repeated evaluation unless manually guarded ([C11 §6.10.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)). Flurry's `quote fn` binds every ordinary argument once in source order with hygienic fresh bindings and preserves full scope cleanup.

## Runtime Implementation Guide

### Two-Stage Preparation and Delivery

In the generated program, an expanded `inline fn` or `quote fn` call MUST preserve the two-stage call boundary:

1. **Argument preparation**: Evaluate all explicit runtime arguments in **source order**, preparing each value and its responsibilities inside a preparation frame. Default arguments read earlier inputs from that preparation frame.
2. **Formal delivery**: Once every argument is prepared, transfer ownership/values into the spliced body's fresh parameter slots in **parameter declaration order**.

Parameter slots may later be eliminated by optimization, provided evaluation counts, object identities, and the boundary between argument preparation and body entry remain intact throughout analysis.

### Failure and Temporary Cleanup Boundaries

| Exit Point | Cleanup Sequence Required | Forbidden Distortion |
|---|---|---|
| Failure during argument preparation (e.g., 2nd arg returns error) | Clean up already-prepared arguments (e.g., 1st arg) and caller temporaries from arg expressions in reverse order | Must not run callee parameter drops for undelivered slots |
| Failure inside expanded body (early return / `?` / `!`) | Clean up callee locals -> callee formal parameters (reverse declaration order) -> caller argument temporaries | Must not interleave callee locals with caller preparation temporaries |
| Normal exit with temporary parent object in argument (`f(make_box().field, g())`) | Evaluate `make_box().field`, evaluate `g()`, execute `f`, deliver result, then drop temporary `Box` at enclosing expression boundary | Must not promote argument binding into an isolated statement that drops `Box` before `g()` or `f` |
| Failed pattern guard arm | Clean up guard observation locals and factory outputs before entering next match arm | Must not leak guard locals or defer their cleanup past arm selection |

- **Failure during preparation**: Clean up only already-prepared inputs and caller temporaries created during argument evaluation.
- **Failure inside the expanded body**: Clean up the callee's locals and formal parameters first, then clean up caller argument temporaries. Expansion MUST NOT flatten these two layers into a single interleaved acquisition order merely because both become local bindings.
- **Named arguments**: The source order of named arguments controls **evaluation order**, while parameter declaration order controls **callee cleanup order**.
- **Internal argument temporaries**: Temporary parent objects created inside an argument expression keep their enclosing expression lifetime. For example, passing a scalar field of a temporary factory result (`f(make_box().field, next_arg())`) does NOT drop the temporary `Box` before `next_arg()` and `f` finish; the temporary drops at the enclosing expression boundary. Expansion MUST NOT turn each argument binding into a standalone full statement that drops temporaries prematurely. In the compiler, `CallPreparation` preserves this relationship, giving generated parameter bindings independent slots that do not collide with source argument projections or temporary-cleanup locations. After a failed pattern arm, observation cleanup completes before trying the next arm.

### Contextual Bindings and Logical Scope

- Contextual (`implicit quote`) inputs may bind directly to existing storage locations without copying a runtime object per name; access permissions and content versions still update along actual execution.
- Compared with a regular call, `quote fn` eliminates the call instruction while preserving identical logical boundaries: prepare inputs -> execute spliced body -> deliver result -> finalize the spliced body's local responsibilities -> resume caller. Expanding a call boundary never merges the callee's semantic scope into the caller's outer scope.

## Compiler Implementation Guide

1. **Classify and instantiate**: Determine the definition kind (`inline fn` vs. `quote fn`) and concrete parameter instantiation, separating ordinary runtime inputs from contextual inputs.
2. **Verify code interface and splice counts**: Check code categories, stages, and single-hole splice counts; unresolved sources retain their pending obligations rather than counting as zero holes.
3. **Bind ordinary arguments hygienically**: Create fresh bindings ordered by source evaluation sequence, preserving side effects even for unreferenced parameters.
4. **Resolve contextual substitution**: Obtain the context substitution, verify types, dependencies, and object identities, and substitute the body at the binding level (never by raw token/text replacement).
5. **Verify and plan cleanup**: Hand the resulting control flow, result delivery, and resource contracts to FCU elaboration and `fcu_verify` for resource safety and exit-cleanup planning.
6. **Confirm completion**: Verify that every `quote fn` application has finished splicing. Subsequent optimization passes may only transform already-valid lowered code and MUST NOT try to finish semantically incomplete `quote fn` expansions.

### Hole-Counting, Termination, and Anti-Text-Substitution Invariants

- **Per-source counting**: Single-hole splice counting applies to each source `quote` unit as written; an optimizer later eliminating dead code MUST NOT be used to bypass the single-hole rule.
- **Expansion chains and budgets**: Maintain an explicit expansion stack, cycle detection, and size/depth budgets. Diagnostics on failure MUST identify both the call/application site and the generating source definition.
- **Three mandatory invariants**: To prevent text-macro bugs, verify that:
  1. Every ordinary runtime argument has **exactly one** evaluation node.
  2. Every original runtime object retains its **object identity** across substitution.
  3. Every local resource responsibility has **exactly one** cleanup path matching each actual exit.
- **Code arriving through `Any`/`any`**: Recover the concrete code category (`expr`/`pattern`/`arm`), context interface, and result type before performing any of the checks above; a compatible type description by itself does not supply an expandable code body.

### Three-Invariant Verification Checklist

Before emitting lowered IR for any spliced `quote fn` or expanded `inline fn`, verify all three anti-text-substitution invariants together:

| Invariant | What It Guarantees | Failure Mode Prevented |
|---|---|---|
| Single evaluation node per ordinary argument | Side effects, allocations, and I/O in `f(produce())` execute exactly once in source order | Duplicate execution or silent elision of unused arguments |
| Object identity preservation across substitution | Two parameters aliasing the same runtime pointer (`store_then_read(x.ref, x.ref)`) remain aliased | Unsound load/store reordering across aliased pointers |
| Unique exit-matched cleanup path per local responsibility | Every `Drop` local inside the expanded scope finalizes on every normal, error, and early-return exit | Double-drop, leaked local resources, or premature caller-temporary drops |

Checking these three invariants directly on `BodyIr` guarantees that neither `inline fn` expansion nor `quote fn` splicing can introduce macro-style semantic drift.
