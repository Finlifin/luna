# Function Contracts and Effects

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/functions/contracts-and-effects.md)

## Overview

A function signature states **what** values cross the call boundary; a contract states **under what conditions** those values may be produced, mutated, and relied upon. Callers must know four things before invoking a function: what preconditions must hold at entry, what observable changes or effects the callee may perform, what resource and memory dependencies travel with the result, and what postconditions remain valid along each exit path.

Type correctness alone does not guarantee memory or resource safety. A function whose return type matches its signature can still dereference an invalidated pointer, divide by zero, or consume an affine resource twice. In Flurry, the type system and the program-contract layer constrain calls **jointly**—and evidence established in one layer can never masquerade as evidence in the other.

This specification defines:

1. The four contract dimensions (`requires`, `ensures`, `outcomes`, and result/environment dependencies) and how they compose across normal, error, effect, and early-exit paths.
2. The distinction between by-value and pointer parameters with respect to ownership, mutability, and memory-effect bounds.
3. The strict architectural boundary between **Propositional Type Constraints (PTC)** and **Program Verification**, including associated constants, deferred implementation proofs, and container value parameters.
4. The verification tiers (`safe`, `verified`, `unsafe`) and behavioral modifiers (`fn`, `pure fn`, `spec fn`, `verified fn`, `unsafe fn`, `comptime pure fn`).
5. Concrete behavioral, resource, higher-order, closure, factory, loop, affine-replacement, and `BitVec` analysis rules enforced by the compiler.

---

## Syntax

```text
result -> (id :)? expr
verification_clause -> requires expr
    | ensures expr
    | decreases expr
outcome_clause -> outcomes expr
assumes_statement -> assumes expr
error_qualified_type -> !expr expr
effect_qualified_type -> #expr expr
program_predicate -> predicate id(parameter*) (-> expr)? clauses? block
```

Complete productions for functions, `where` clauses, `pure`, `spec`, and `verified` declarations are specified in the [Global Syntax](../grammar/syntax).

Key structural rules of the syntax:

- **Named results (`result: T`)**: Naming the result introduces a specification binder bound to the value delivered along every normal completion path. It is **not** a local variable initialized at function entry.
- **Error and effect qualifications (`!E T`, `#Eff T`)**: Error rows and effect rows qualify the **result type** itself. Handling capabilities (catching errors, installing effect handlers, elaborating handler environments) are provided by [trait protocols and elaboration](../traits/protocols.md).
- **Program predicates (`predicate`)**: Declare specification-level boolean or effect predicates usable in `safe` contracts without requiring a `comptime` modifier.
- **`decreases` clauses**: Express well-founded termination measures for recursive or iterative verification obligations.

---

## Formal Definition

### Four Kinds of Information Available to Callers

| Information | Role at the Call Boundary | What It Does **Not** Replace |
|---|---|---|
| `requires` | Entry conditions that must hold **before** invoking the callee (or before executing a hazardous operation) | Cannot be deferred and checked retroactively after a hazardous operation runs |
| `ensures` | Postconditions guaranteed along the corresponding normal completion path | Does **not** imply that the function always terminates or always succeeds |
| `outcomes` | Upper bound on permitted memory/observable behaviors and specification conditions | Does **not** by itself specify read/write ordering, ownership transfer, or final result contents |
| Result & environment dependencies | Which objects, memory states, and resource responsibilities the returned value relies upon | Does **not** automatically extend local stack storage lifetimes merely because the return type can represent a pointer or closure |

#### Summary Inference vs. Explicit Upper Bounds

- **Omitted `outcomes`**: When a function does not write an explicit `outcomes` clause, the compiler infers its behavioral summary from the function body and the contracts of all operations it invokes (including implicit adaptations and `Drop` cleanups).
- **Explicit `outcomes`**: When a function declares an explicit `outcomes` upper bound, the implementation must stay strictly **within** that bound. The compiler never silently widens a declared `outcomes` clause to absorb an omitted write or side effect so that verification will pass.

#### Path-Sensitive Composition

Entry obligations and exit guarantees compose strictly along **actual control-flow paths**:

| Exit Path | `requires` Checked? | Normal `ensures` Applied? | Cleanup / State Effect |
|---|---|---|---|
| Normal return (tail expression or `return expr`) | Yes (before entry) | **Yes** (must hold on every normal return path) | Local remaining resources dropped; return ownership transferred |
| Early error propagation (`!`) or `error e` | Yes (before failing op) | **No** (normal result was never delivered) | Only already-acquired resources dropped; error row propagates |
| Effect handler lexical `return` | Yes (prior to handler exit) | **No** (suspended computation never completed normally); encloses handler's own function contract instead | Unwound frames clean up along the lexical return edge |
| Aborted argument preparation | Prior ops only; callee `requires` not reached | **No** (callee never entered) | Only already-evaluated argument temporaries dropped |

Consider a function that may fail with an error while promising a postcondition on its normal return value:

```flurry
enum ParseErr {
    EmptyInput,
}

fn parse_positive(count: u32) -> result: !ParseErr u32
where ensures result > 0
{
    if count == 0 {
        error ParseErr.EmptyInput
    } else {
        count
    }
}
```

- On the normal path (`count > 0`), `ensures result > 0` holds and is available to callers after unwrapping or handling.
- On the error path (`count == 0`), `parse_positive` exits via `error ParseErr.EmptyInput`; no `result` is delivered, so the caller's error-handler arm **cannot** assume `result > 0` or any normal-exit memory postcondition.
- Similarly, if a function declares an explicit `outcomes read<target>` while its body drops a local resource whose `Drop` writes through `target`, the implicit cleanup write is still accounted for and rejected against the explicit upper bound.

---

### Value Parameters vs. Pointer Parameters

Passing a value versus passing a pointer communicates fundamentally different ownership and mutation contracts:

- **By-value parameters (`x: T`)**: Deliver either a `Copy` duplicate or a non-`Copy` ownership responsibility (`Once`). Inside the callee, a private by-value parameter whose address is never exposed cannot be mutated by external callers or effect handlers.
- **Pointer parameters (`p: *T`)**: Deliver the capability to access an object together with its provenance/reachability dependencies. A pointer parameter does **not** imply exclusive ownership of the pointee, nor does it guarantee that the pointee remains immutable across the duration of the call.

Memory effects such as `read<p>` and `write<p>` describe **which locations** an operation may touch—not the exact sequence of accesses or the final values stored there:

- Whether the returned value still depends on an input pointer, which memory regions remain unchanged, and which ownership responsibilities move out require explicit state, reachability, and resource relations (`ensures`, memory views, resource contracts).
- Two implementations that both satisfy `outcomes read<p> and write<p>`—one performing write-then-read and the other performing read-then-write—share the exact same effect upper bound yet produce completely different return values and post-states.

| Parameter Kind | Ownership / Responsibility | Mutability Across Call | What `outcomes` Alone Tells the Caller |
|---|---|---|---|
| By-value `Copy` (`x: u32`) | Callee receives an independent copy | External callers / handlers cannot mutate callee's private copy (unless address-taken) | Callee cannot mutate caller's original binding through `x` |
| By-value affine (`x: Owned`) | Callee assumes `Once` ownership responsibility | Private to callee; must be moved out or cleaned up (`Drop`) before exit | Cleanup (`Drop`) effects are included in callee's `outcomes` |
| Pointer (`p: *T`) | Access capability + provenance/reachability; **not** exclusive ownership | Pointee may change if `write<p>` (or aliasing write) is permitted | Upper bound on touched locations only; not access order or resulting value |

```flurry
-- Both functions share the exact same `outcomes` upper bound yet deliver different results.
fn read_then_write(target: *u32, next: u32) -> previous: u32
where outcomes read<target> and write<target>,
      ensures previous == target.*'old and target.* == next
{
    let old_value = target.*;
    target.* = next;
    old_value
}

fn write_then_read(target: *u32, next: u32) -> current: u32
where outcomes read<target> and write<target>,
      ensures current == next and target.* == next
{
    target.* = next;
    target.*
}
```

A caller relying solely on `outcomes read<target> and write<target>` knows only that `target` may be read and written; distinguishing `read_then_write` from `write_then_read` requires the `ensures` postconditions.

---

### Two Specification Systems: PTC vs. Program Verification

Flurry strictly separates **Propositional Type Constraints (PTC)** from **Program Verification** because the two layers use different decision procedures and uphold different trust boundaries:

| Dimension | Propositional Type Constraints (PTC) | Program Verification |
|---|---|---|
| **Domain** | Type propositions: trait conformance (`T :- Trait`), type equality (`T == U`), structural type-parameter constraints | Runtime indices, numeric bounds, memory validity, pointer aliasing, access legality, callback behavioral impact |
| **Surface syntax** | Shares `where requires ...` syntax | Shares `where requires ...`, plus `ensures`, `outcomes`, `decreases`, `assumes`, `predicate` |
| **Solver & timing** | Type/elaboration solver; participates in type identity and trait resolution | Program verifier on normalized IR (`safe`) and instantiated IR (`verified`) |
| **Cross-layer rule** | Never consumes runtime value facts or failed program proofs | Never fabricates type equality or trait satisfaction |

Sharing `requires` as surface syntax never merges the two solvers. Classification into PTC vs. program verification happens **before** proving—a failed type equality or trait proof never falls back to a program-verification interpretation, and vice versa.

#### Executable Specifications vs. Memory-Effect Specifications

A program `predicate` can be used in `safe` specifications without a `comptime` prefix. Within the specification layer itself, two constructs have distinct semantics:

- **Executable truth-computing specifications** (such as `spec fn` and boolean `predicate`s): evaluate a finite, deterministic boolean predicate over values.
- **Memory-effect specification constructs** (such as `read<p>`, `write<p>`): describe permitted memory regions; writing `read<p>` in an `outcomes` clause does **not** eagerly dereference `p`.

#### Deep Value-Dependence Classification

Classification cannot inspect only the outermost operator of a `requires` clause—value dependence may be nested inside conditional branches, local blocks, or call arguments:

```flurry
fn checked(flag: bool) -> bool
where requires do { let selected = flag; selected }
{
    true
}
```

Here, `flag` is referenced inside a `do { ... }` block, so the entire `requires` clause classifies as a **program precondition**. Calling `checked(false)` is rejected at entry before entering the body.

Additional classification rules:

1. **Value arguments in calls**: Value arguments inside call expressions participate in classifying a clause as a program predicate. However, being classified as a program predicate does **not** automatically mean that an arbitrary function call inside `requires` is a legal runtime decider.
2. **Normal-form comptime value indices**: A `comptime` value index embedded in a normal-form type (such as `Holder<true> :- Flags<true>`) does **not** turn the enclosing trait constraint into a program predicate. Type formation is checked independently, and the normal-form type retains its original head identity.
3. **Associated scalar equality vs. associated `Type` equality**: Comparing two associated scalars with `==` or `!=` is always a **program condition**, even when the expression references no ordinary function parameter. The compiler distinguishes associated scalar equality from associated `Type` equality using the member's declared type—never by attempting PTC first and falling back upon failure.

#### Clause Classification Decision Table

| Clause Expression Shape | Target Solver | Reason |
|---|---|---|
| `T :- Flip` | **PTC** | Trait conformance proposition over types |
| `T == Tagged<enabled>` | **PTC** | Type equality; `enabled` is a nominal type index on `Tagged` |
| `Holder<true> :- Flags<true>` | **PTC** | Normal-form `comptime` value indices do not turn trait bounds into program predicates |
| `A.as(Tr).Item == B.as(Tr).Item` (where `assoc Item: Type`) | **PTC** | Member declaration type is `Type` |
| `A.as(Tr).bound == B.as(Tr).bound` (where `assoc bound: u8`) | **Program Verification** | Member declaration type is scalar (`u8`), even with no ordinary function parameters |
| `do { let selected = flag; selected }` | **Program Verification** | Nested runtime value dependence inside block |
| `Holder<false>.as(Flags<false>).flag` | **Program Verification** | Associated boolean constant evaluated as a program condition, never a PTC assumption |
| `denominator != 0` | **Program Verification** | Runtime arithmetic constraint |

---

#### Associated Constants in Program Predicates

Program predicates may read checked **associated constants** from trait implementations. Because an associated constant's initializer is a `comptime` invocation, reading that constant does **not** open predicates to calling arbitrary functions:

```flurry
comptime fn invert(value: bool) -> bool { not value }

trait Flags where enabled: bool {
    assoc flag: bool = invert(enabled);
}

struct Holder where enabled: bool {}
impl Flags<enabled> for Holder<enabled> where enabled: bool {}

comptime fn checked(value: bool) -> bool
where requires value or Holder<false>.as(Flags<false>).flag
{
    true
}

fn decide(comptime value: bool) -> bool { value }
fn example() -> bool { decide(checked(true)) }
```

Normative rules governing associated constants in contracts:

1. **Invocation dependency closure**: When collecting required compile-time invocations, any associated constant initializer (and its helper functions, such as `invert`) referenced by a `requires` or `ensures` clause enters the dependency closure.
2. **Uncompleted values**: For any associated constant whose compile-time evaluation has not yet completed, program analysis retains only its **type range** and never guesses the initializer result.
3. **Short-circuit join invalidation**: After merging short-circuit branches (`and` / `or`), if a local observation's identity has become invalidated along one path, the verifier keeps the boolean result range and drops stale relational facts rather than reusing an invalidated proof.

For example, in `flag_a or helper_mutating_b()`, the right-hand side executes only when `flag_a` is `false`. At the join point after `or`:
- The combined expression has a known `bool` result range.
- Any local observation invalidated inside the right-hand branch cannot be assumed valid across the merged continuation, even though the left-hand short-circuit edge did not execute that branch.

A program condition need not reference any ordinary parameter at all. Reusing the declarations above:

```flurry
comptime fn guarded() -> bool
where requires Holder<false>.as(Flags<false>).flag
{
    true
}
```

This condition—along with its `not`, comparisons against boolean literals, local blocks, or conditional branches—remains a **program precondition**. Its truth value is handled by program verification and call-site checking; it is never added to PTC type assumptions.

When a call site cannot yet prove an associated condition statically, it may establish the checked fact using `assumes`:

```flurry
fn staged() -> bool {
    decide(do {
        assumes Holder<false>.as(Flags<false>).flag;
        guarded()
    })
}
```

#### Associated-Scalar Identity Keying and Integer Bounds

Program verification identifies an associated scalar observation by the exact triple:

```text
(TraitInstance, Member, SelfType)
```

Facts established for one triple transfer to callees expecting the exact same triple. Changing any component—a different trait argument, a different associated member, or a different `Self` type—prevents reusing the fact. Moreover, `assumes` is always actually checked: if the associated condition evaluates to `false`, the invocation fails rather than introducing an unsound assumption.

The same keying rule applies to associated integer bounds, allowing a producer's `ensures` postcondition to discharge a consumer's `requires` precondition directly:

```flurry
typealias Byte = u8;

comptime fn keep(value: Byte) -> Byte { value }

trait Limits where maximum: Byte {
    assoc bound: Byte = keep(maximum);
}

struct Holder where maximum: Byte {}
impl Limits<maximum> for Holder<maximum> where maximum: Byte {}

comptime fn produce() -> result: Byte
where ensures result < Holder<9>.as(Limits<9>).bound
{
    let value: Byte = 8;
    assumes value < Holder<9>.as(Limits<9>).bound;
    value
}

comptime fn checked(value: Byte) -> Byte
where requires value < Holder<9>.as(Limits<9>).bound
{
    value
}

fn decide(comptime value: Byte) -> Byte { value }
fn example() -> Byte { decide(checked(produce())) }
```

Key versioning and transfer invariants:
- An associated constant's observation identity is immutable and does **not** become invalidated by ordinary function calls.
- A mutable local variable **does** carry versions: mutating `value` invalidates any range proof established for `value` prior to the mutation.
- A postcondition transfers the **already-proven relation**; program analysis neither re-executes the associated initializer nor infers that a distinct instance (such as `Holder<10>.as(Limits<10>).bound`) shares the same bound.

```flurry
-- Rejected: mutating `value` invalidates the range fact established before the write.
comptime fn invalid_stale_version() -> Byte {
    var value: Byte = produce();
    value = value + 1;
    checked(value)
}

-- Rejected: a fact keyed on `Holder<9>.as(Limits<9>).bound` does not transfer to `Holder<10>`.
comptime fn checked_ten(value: Byte) -> Byte
where requires value < Holder<10>.as(Limits<10>).bound
{
    value
}

comptime fn invalid_cross_instance() -> Byte {
    checked_ten(produce())
}
```

---

#### Deferred Trait Proofs for Generic Member Contracts

A generic member's program contract may read associated values provided by an implementation of its enclosing type without redundantly repeating a `where Self :- Trait` bound that the compiler can prove from the implementation declaration itself:

```flurry
typealias Byte = u8;

trait Bounds where limit: Byte {
    assoc bound: Byte = limit;
}

struct Holder where limit: Byte {
    pub comptime fn checked(value: Byte) -> result: Byte
    where requires value < Self.as(Bounds<limit>).bound,
          ensures result < Self.as(Bounds<limit>).bound
    {
        value
    }
}

impl Bounds<limit> for Holder<limit> where limit: Byte {}
```

Normative rules for deferred member-contract trait proofs:

1. **Identity preservation**: During initial signature inspection, the associated read records its `(TraitInstance, Member, Self)` identity.
2. **Deferred proof after impl checking**: Once implementation checking completes, the compiler proves that the required trait holds in the member's declaration context. Declaration order (whether `impl Bounds<limit> for Holder<limit>` appears before or after `struct Holder`) does not change the result.
3. **Uniform applicability**: Trait default methods and explicit `impl` methods follow the exact same rule.
4. **Call-site identity**: Call-site reads of the associated scalar retain the same observation identity even when the initializer is a plain literal, so a checked `assumes` still transfers facts into the method contract.
5. **No hidden bounds and no unproved assumptions**: Deferred checking neither injects implicit public trait bounds into the signature nor assumes the implementation exists while checking contracts. If the required implementation is missing, the **entire declaration is rejected even if the member is never called**.
6. **Subtrait strictness**: Reading an inherited associated member through a subtrait view (`Self.as(SubTrait).member`) requires proving the requested **subtrait**—having an implementation of the supertrait alone is insufficient.

```flurry
trait SuperBounds where limit: Byte {
    assoc bound: Byte = limit;
}

trait SubBounds :- SuperBounds<limit> where limit: Byte {}

-- Rejected even if `checked` is never called: `MissingHolder` implements `SuperBounds`
-- only, not the requested `SubBounds`.
struct MissingHolder where limit: Byte {
    pub comptime fn checked(value: Byte) -> Byte
    where requires value < Self.as(SubBounds<limit>).bound
    {
        value
    }
}

impl SuperBounds<limit> for MissingHolder<limit> where limit: Byte {}
```

---

#### Immutable Container Value Parameters in Method Contracts

An immutable value parameter declared on a container may appear directly inside its methods' program contracts. Definition-site verification assigns each declared scalar capture a distinct **symbolic identity** without guessing a concrete constant value. At call sites, contracts substitute parameters strictly according to their `Type` or value kind and forward still-valid capture facts alongside explicit argument facts:

```flurry
struct Limit where maximum: u8 {
    pub fn keep(value: u8) -> result: u8
    where requires value <= maximum,
          ensures result <= maximum
    {
        value
    }

    pub fn forward(value: u8) -> result: u8
    where requires value <= maximum,
          ensures result <= maximum
    {
        Self.keep(value)
    }
}
```

Boundary properties:

| Scenario | Verification Outcome |
|---|---|
| `Limit<10>.forward(9)` | Accepted (`9 <= 10`) |
| `Limit<10>.forward(11)` | **Rejected** (`11 <= 10` fails call-site precondition) |
| Two distinct value parameters `left: u8`, `right: u8` | Keep distinct symbolic identities; knowing `value <= left` never proves `value <= right` |
| Short-circuit conditions (`and` / `or`), branches, returns | Both sides of a short-circuit operator share the same capture identity; branches and returns preserve proved relations |
| Dependent value binding after `Type` substitution | Reusing a declaration's own value binding requires its dependent domain to remain unchanged; substituting an earlier `Type` parameter cannot pass off an old-domain symbolic value as a value in the new domain |

```flurry
-- Rejected: `11 <= 10` violates `Limit<10>.forward`'s substituted precondition.
fn invalid_limit_call() -> u8 {
    Limit<10>.forward(11)
}

struct Window where left: u8, right: u8 {
    pub fn check_right(value: u8) -> u8
    where requires value <= right
    {
        value
    }

    -- Rejected: `value <= left` does NOT prove `value <= right` because
    -- `left` and `right` maintain distinct symbolic identities.
    pub fn invalid_swap(value: u8) -> u8
    where requires value <= left
    {
        Self.check_right(value)
    }
}
```

---

### Checked Preconditions and Verification Tiers (`safe` vs. `verified`)

Flurry distinguishes two primary verification modes with clear compilation stages and composition boundaries:

1. **`safe` checking (on Normalized IR)**:
   - Discharges standard safety obligations (bounds, non-zero divisors, valid field/pointer accesses, resource ownership, and `outcomes`) automatically on normalized IR.
   - When a condition exceeds automatic proving power yet possesses a **legal runtime decider**, the programmer may establish it prior to the dependent operation via `assumes expr;`.
   - A runtime check proves **only** the boolean condition it actually evaluates. It can never resurrect a moved-out ownership responsibility or make an invalidated pointer valid again.
2. **`verified` proofs (on Instantiated IR)**:
   - A `verified fn` carries a full implementation proof obligation discharged on instantiated IR.
   - Callers verify their calls against the `verified fn`'s **declared contract** (without re-verifying the callee's body at every call site).
   - Calling a `verified fn` does **not** turn the caller into a `verified fn`—a `safe` caller remains checked under `safe` rules.
   - Before a program can be linked and delivered, every transitive `verified` proof obligation it depends on must succeed.

#### Verification Tier Matrix

| Tier | Primary Verification IR | Role of `assumes` | Effect on Caller Tier | Program Delivery Gate |
|---|---|---|---|---|
| `safe` | Normalized IR | Establishes checked runtime facts for conditions with legal deciders | Caller remains `safe` | Normalized safety & contract checks must pass |
| `verified` | Instantiated IR | Discharged inside proof or replaced by static invariants | Caller remains `safe` (checks callee's declared contract) | **All** reachable `verified` proofs must succeed before linking |
| `unsafe` | Unchecked boundary inside `unsafe` | Caller explicitly assumes unchecked obligations across boundary | Call site must reside inside an explicit `unsafe` scope | Type well-formedness & non-unsafe checks still enforced |

#### Boundary of `assumes`

`assumes` can establish only a **runtime-decidable predicate**; it cannot fabricate ownership or pointer liveness:

```flurry
struct Handle { id: u32 }
fn consume(handle: Handle) -> u32 { handle.id }

-- Rejected: `assumes` checks a boolean condition; it can never resurrect a moved-out `Handle`.
fn invalid_resurrect(handle: Handle) -> u32 {
    let first = consume(handle);
    assumes first == first;
    consume(handle)
}
```

---

### Behavioral Commitments of Function Modifiers

Different function modifiers express distinct behavioral guarantees; none should be conflated with calling conventions or optimization hints:

| Modifier / Form | Behavioral Commitment | Key Limitation / Non-Implication |
|---|---|---|
| Ordinary `fn` | Checked against its declared/inferred contract; may read/write memory, perform I/O, and use effects | No implicit purity or termination promise |
| Runtime `pure fn` | Commits to **P4 value-deterministic computation** (no observable external mutation or I/O) | Does **not** automatically guarantee termination (loops or recursion may diverge) |
| Executable `spec fn` | Commits to **P3 stable observation**, determinism, and **totality (finite completion)** on valid entry | Restricted to specification-safe finite operations |
| `verified fn` | Undertakes full implementation proof for its declared contract (`requires` / `ensures` / `decreases` / `outcomes`) | Does not upgrade callers to `verified` |
| `unsafe fn` | Requires an explicit `unsafe` boundary at call sites to assume responsibility for unchecked contract obligations | Does not waive well-formedness of types or non-unsafe checks |
| `comptime pure fn` | Follows the compile-time purity and trusted-commitment policy | Governed by compile-time policy, distinct from runtime P4 |

For the complete purity hierarchy (`P1`–`P4`), see [Runtime Purity](../resource-management/runtime-purity.md). ABI attributes and `inline` attributes never substitute for behavioral commitments.

---

## Common Examples

### Division Precondition and Normal Result

```flurry
fn quotient(numerator: u32, denominator: u32) -> result: u32
where requires denominator != 0,
      ensures result <= numerator
{
    numerator / denominator
}

fn checked_quotient(numerator: u32, denominator: u32) -> u32 {
    assumes denominator != 0;
    quotient(numerator, denominator)
}

test {
    println("{}", checked_quotient(20, 3));
}
```

Output: `6`.
- When the caller cannot statically prove `denominator != 0`, the checked fact `assumes denominator != 0;` must precede the call to `quotient`.
- If the runtime check fails, execution takes the failure path and **never enters** `quotient`.
- `result` names the delivered return value solely for specification clauses; the body returns `numerator / denominator` directly.

---

### Post-Effect Result Guarantees

```flurry
effect poll() -> bool;

fn keep(flag: bool) -> result: #poll bool
where ensures result == flag'old
{
    poll()#;
    flag
}

fn checked_keep() -> result: bool
where ensures result
{
    keep(true)# { poll() => false, }
}
```

`checked_keep()` returns `true` and discharges `ensures result`:

- `result` in `keep`'s signature binds the `bool` delivered when the computation **completes normally**. The `false` supplied by the `poll()` handler arm is the response to `poll()`, not the return value of `keep`.
- A function's private by-value parameter (`flag`) cannot be mutated behind its back by an external effect handler.
- By contrast, lexical variables writable by the handler, addresses exposed before the effect request, and memory observations reachable from those addresses **cannot** retain stale pre-effect facts across `poll()#`.
- Identical rules govern deterministic expansion of `quote fn`.
- If a handler arm performs a lexical `return` out of the enclosing function, the verifier checks the **enclosing function's** return contract; the suspended computation that did not complete normally provides **no** `ensures` guarantee.
- Postconditions must be proved on **every** normal return path; any path lacking automatic proof must follow the standard checked-precondition rules.

#### Handler Exit and Variable-Survival Summary

| Item Across `op()#` / Handler Arm | Survives Unchanged? | Contract Checked |
|---|---|---|
| Callee's private by-value parameter (`flag`) | **Yes** (unexposed address) | `result == flag'old` remains provable |
| Handler-writable outer lexical `var` | **No** (invalidated across `op()#`) | Must re-establish facts after handler returns |
| Exposed pointer / aliased memory observation | **No** (invalidated across `op()#`) | Must re-verify memory state after resumption |
| Normal resumption of suspended computation | Completes computation | Computation's `ensures` applies to delivered `result` |
| Lexical `return expr` inside handler arm | Aborts computation | **Enclosing function's** return contract applies; computation's `ensures` does **not** apply |

```flurry
-- Valid: lexical `return` inside the handler arm exits `early_exit_keep` directly;
-- the verifier checks `early_exit_keep`'s own return contract (`ensures result == 0`),
-- NOT `keep`'s normal-completion postcondition.
fn early_exit_keep() -> result: u32
where ensures result == 0
{
    let _ = keep(true)# {
        poll() => return 0,
    };
    1
}

-- Rejected: `shared` is mutated by the enclosing handler arm, so pre-effect facts
-- about `shared` do NOT survive across the handled computation.
fn invalid_stale_lexical() -> result: bool
where ensures result
{
    var shared = true;
    let _ = keep(true)# {
        poll() => do {
            shared = false;
            false
        },
    };
    shared
}
```

#### Open Functions with Complete Declared Effect Rows

When an open function's signature already declares a complete effect row, definition-site verification checks the body within that row. A `comptime` parameter controls instantiation later—it never lets an unselected branch bypass effect-row eligibility:

```flurry
effect read() -> bool;

fn selected(comptime enabled: bool) -> #read bool {
    inline if enabled { read()# } else { false }
}

fn forward(comptime enabled: bool) -> #read bool {
    let value = selected(enabled);
    if value { true } else { false }
}

fn run() -> bool {
    forward(true)# { read() => true, }
}
```

Normative boundaries for open effectful functions:
- Inside `forward`, `let value = selected(enabled);` executes in-row and yields a plain `bool`, while `#read` remains on `forward`'s public interface.
- A function's declared effect row authorizes effect requests inside the **function body only**. It does **not** automatically authorize parameter default expressions or `comptime` branch-selection conditions to emit effect requests.
- Open factory functions that return closures follow the same rules: the factory's own effects, handler installations, and subsequent invocations of the returned closure each preserve their distinct execution boundaries, and owned captures clean up exactly once along either normal completion or early exit.

```flurry
-- Rejected: the declared `#read` row authorizes `read()#` in the function body,
-- NOT inside the parameter default expression.
fn invalid_effect_in_default(.flag: bool = read()#) -> #read bool {
    flag
}
```

#### Generic Calls Inside Declared Effect Rows

When a generic call executes inside an already-declared effect row, the expected result context constrains the **delivered value type** rather than equating the entire effectful computation type to a plain value type:

```flurry
effect obtain() -> T where T;

fn fetch(comptime enabled: bool) -> #obtain<T> T where T {
    inline if enabled { obtain<T>()# } else { obtain<T>()# }
}

fn fetch_flag(comptime enabled: bool) -> #obtain<bool> bool {
    fetch(enabled)
}
```

- In `fetch_flag`, the expected delivered value domain `bool` suffices to infer `T = bool` for `fetch(enabled)` (alongside any ordinary arguments or computed tuple packs when present).
- After inferring `T`, the verifier still checks that the concrete effect operation and its type arguments belong to the allowed row: neither `obtain<char>` nor a different effect operation that merely happens to return `bool` can substitute for `obtain<bool>`.
- When a context explicitly requests a full computation type, the full type is preserved without applying in-row value-delivery inference.
- **Implementation boundary**: This rule does **not** imply support for first-class stored computations; saving a suspended computation into a local variable and resuming it later is not yet completely wired through the interpreter and IIR paths.

```flurry
effect other_flag() -> bool;

-- Rejected: `other_flag` returns `bool`, but `#obtain<bool>` does NOT authorize `other_flag`.
fn invalid_wrong_effect_op() -> #obtain<bool> bool {
    other_flag()#
}

-- Rejected: `obtain<char>` does not belong to `#obtain<bool>` even though both instantiate `obtain`.
fn invalid_wrong_effect_type_arg() -> #obtain<bool> bool {
    let _ = obtain<char>()#;
    true
}
```

---

### Expressing Recoverable Failures via Error-Qualified Results

When zero-division should be a recoverable domain outcome rather than an entry-contract violation, model it in the error row using a `PascalCase` `*Err` type and `PascalCase` error variants:

```flurry
enum DivideErr {
    ZeroDivisor,
}

fn divide(numerator: u32, denominator: u32) -> !DivideErr u32 {
    if denominator == 0 {
        error DivideErr.ZeroDivisor
    } else {
        numerator / denominator
    }
}

fn half_quotient(numerator: u32, denominator: u32) -> !DivideErr u32 {
    let value = divide(numerator, denominator)!;
    value / 2
}

test {
    let first = half_quotient(20, 2)! {
        DivideErr.ZeroDivisor => 0,
    };
    let second = half_quotient(20, 0)! {
        DivideErr.ZeroDivisor => 0,
    };
    println("{} {}", first, second);
}
```

Output: `5 0`.
- On the second call, `divide(20, 0)` returns `DivideErr.ZeroDivisor`; the `!` propagation operator immediately exits `half_quotient` without executing `value / 2`.
- The error row (`!DivideErr`) and success type (`u32`) are part of the function's interface; concrete recovery behavior is decided at the handler site.

#### Choosing Between `requires`, `!Err T`, and `#Eff T`

| Mechanism | When to Use | Caller Obligation | Can Resume After Signaling? |
|---|---|---|---|
| `where requires P` | Invariants that callers must establish **before** entry (e.g., index in bounds, non-zero divisor for unchecked fast path) | Prove `P` statically or discharge via `assumes P;` before call | No — check failure aborts before entry |
| `!Err T` (error row) | Expected, recoverable domain failures (e.g., `DivideErr.ZeroDivisor`, `IoErr`) | Propagate with `!` or handle exhaustively with `! { ... }` | No — unwinds to handler site |
| `#Eff T` (effect row) | Contextual operations delegated to an enclosing handler (e.g., reading input, logging, state, scheduling) | Propagate in own `#Eff` row or discharge with `# { ... }` | **Yes** — handler may resume computation with a response value or abort |

---

### Separating Allowed Mutation Bounds from Result Contents

```flurry
fn replace(target: *u32, next: u32) -> previous: u32
where outcomes read<target> and write<target>,
      ensures target.* == next
{
    let saved = target.*;
    target.* = next;
    saved
}

test {
    var current: u32 = 4;
    let previous = replace(current.ref, 9);
    println("{} {}", previous, current);
}
```

Output: `4 9`.
- `outcomes read<target> and write<target>` authorizes reading and writing `*target`.
- `ensures target.* == next` guarantees the post-state on normal completion.
- `previous` captures the pre-write value saved into `saved`.
- Without `ensures target.* == next`, `outcomes read<target> and write<target>` alone would **not** let the caller deduce that `target.*` equals `next` after return.

Exceeding an explicit `outcomes` upper bound is rejected statically:

```flurry
-- Rejected: a read-only `outcomes` upper bound forbids writing through `target`.
fn invalid_read_only(target: *u32)
where outcomes read<target>
{
    target.* = 0;
}
```

---

### Preserving Effect Requests on Function Interfaces

```flurry
effect read_number() -> u32;

fn bounded_input() -> #[read_number] u32 {
    let value = read_number()#;
    if value > 10 {
        10
    } else {
        value
    }
}

test {
    let value = bounded_input()# {
        read_number() => 12,
    };
    println("{}", value);
}
```

Output: `10`.
- The handler arm supplies the `u32` expected by `read_number()` (`12`).
- `bounded_input()` resumes with `value = 12`, clamps it to `10`, and delivers `10` as the handler expression's final result.
- Operation result type, computation body result type, and handler expression result type are three distinct typing positions; for full resumption and handler typing rules, see [Handler Types and Resumption Contracts](../type/handlers.md).

---

### `pure` Permits Private Internal State; `spec` Provides Executable Specifications

```flurry
pure fn smaller(left: u32, right: u32) -> u32 {
    var result = left;
    if right < result {
        result = right;
    }
    result
}

spec fn within(index: usize, length: usize) -> bool {
    index < length
}

test {
    println("{}", smaller(8, 3));
    assumes within(2usize, 4usize);
}
```

Output: `3`.
- A `pure fn` may allocate and mutate its own private local variables (`var result`), because `pure` (P4) constrains **observable behavior and result determinism**, not internal local mutation.
- `spec fn within` is a finite, deterministic comparison predicate suitable for establishing specification facts before indexed accesses.
- Marking an arbitrary recursive function `pure` does **not** grant it a finite-completion guarantee.

---

### Calling a `verified` Implementation

```flurry
verified fn increment(value: u32) -> result: u32
where requires value < 4294967295u32,
      ensures result == value + 1
{
    value + 1
}

fn next(value: u32) -> u32 {
    assumes value < 4294967295u32;
    increment(value)
}

test {
    println("{}", next(41));
}
```

Output: `42`.

How `safe` and `verified` compose across the call boundary:

1. Inside `next`, `assumes value < 4294967295u32;` emits a runtime check (unless `value` is already statically known to be below `u32` max) and publishes `value < 4294967295u32` on the success edge.
2. At `increment(value)`, `next` checks only `increment`'s **declared** `requires` clause, then assumes `increment`'s declared `ensures result == value + 1` on return—without re-verifying `increment`'s body.
3. Independently, the instantiated-IR verifier proves `increment`'s body satisfies `ensures result == value + 1` for **all** legal inputs satisfying `requires value < 4294967295u32`.
4. Before linking the final program, the build gate requires every reachable `verified` proof to succeed. If `increment`'s body fails its proof, the build cannot deliver the program even though `next` passed its own `safe` checks:

```flurry
-- Rejected at verification / build gate: body returns `value`, violating `ensures result == value + 1`.
verified fn broken_increment(value: u32) -> result: u32
where requires value < 4294967295u32,
      ensures result == value + 1
{
    value
}
```

---

### Purity Commitments on Trait Methods

A runtime `pure fn` declared in a `trait` commits every implementation of that method to **P4**. Even if an `impl` omits the `pure` keyword syntactically, the compiler enforces the trait's P4 commitment on the implementation body, on default methods, and on overriding methods. Generic functions can therefore compose purity directly from trait bounds without knowing the concrete implementation type at definition time:

```flurry
trait Flip {
    pure fn flip(self) -> Self;
}

impl Flip for bool {
    fn flip(self) -> Self { not self }
}

pure fn flipped(value: T) -> T
where T :- Flip
{
    value.flip()
}

test {
    println("{}", flipped(false));
}
```

Output: `true`.

Key boundaries:
- If `trait Flip` declared `fn flip(self) -> Self;` (without `pure`), then having `impl Flip for bool` happen to be pure would **not** prove `pure fn flipped(value: T) -> T where T :- Flip` legal for arbitrary `T`.
- A trait method's `pure` (P4) commitment does **not** include termination; using a trait call inside a runtime default expression still requires independent finiteness evidence.

```flurry
trait UnmarkedFlip {
    fn flip(self) -> Self;
}

impl UnmarkedFlip for bool {
    fn flip(self) -> Self { not self }
}

-- Rejected: `UnmarkedFlip.flip` does not commit every `impl` to P4,
-- so generic `pure fn` cannot assume arbitrary `T :- UnmarkedFlip` is pure.
pure fn invalid_generic_flip(value: T) -> T
where T :- UnmarkedFlip
{
    value.flip()
}
```

---

## Comparison with Other Languages

C programs guard operations like division through explicit runtime conditionals and assertions; Rust, Zig, and C++ each provide combinations of assertions, type wrappers, and error-handling mechanisms. Flurry's distinction is that function contracts actively compose with memory effects, reachability, and affine resource lifecycles across every control-flow path while keeping **type propositions (PTC)** and **program verification** strictly separated. For detailed comparisons, see [Contracts and Verification](../resource-management/contracts-and-verification.md) and [Error Types](../type/qualified-types/error-type.md).

---

## Runtime Implementation Design Guide

At runtime, a verified/safe call executes through five ordered stages:

1. **Argument acquisition and pre-hazard discharge**: Evaluate explicit arguments and omitted defaults in call-preparation order; discharge each hazardous operation's precondition **before** executing that operation.
2. **Static elimination vs. dynamic retention**: Strip checks already proved statically; retain only legal runtime deciders still needed to guard unproved assumptions (`assumes` or unproved preconditions).
3. **Branching on check outcomes**: On the **success** edge, publish the newly proved facts for downstream operations; on the **failure** edge, transition to the failure path and clean up all acquired responsibilities.
4. **Body execution across exit edges**: Run the callee body, applying distinct state transformations along normal return, error propagation, effect resumption, and early-exit paths.
5. **Result delivery and residual cleanup**: Deliver the return value together with its dependencies, dropping **only** the responsibilities that remain owned inside the leaving scope.

Additional runtime design principles:
- Specifications do **not** require allocating or passing runtime contract objects on each call.
- How many dynamic checks remain in machine code depends strictly on static proof coverage and the selected verification mode.
- Read-hoisting and redundant-load optimizations must respect **memory content versions**: knowing two reads target the same address does not prove they observe the same value if an intervening write or effect may have updated that location.

#### Five-Stage Runtime Execution Trace

| Stage | Runtime Action | Statically Proved Case | Dynamically Checked Case (`assumes`) |
|---|---|---|---|
| 1. Acquire arguments | Evaluate explicit args in source order, then omitted defaults in dependency order | Same | Same |
| 2. Pre-hazard checks | Verify `requires` and arithmetic/bounds preconditions before hazardous ops | Check elided completely (zero overhead) | Emits compact branch guarding the hazard |
| 3. Edge dispatch | Split into success vs. failure control edge | Unconditional fallthrough | Success publishes fact; failure cleans up acquired temps and aborts/unwinds |
| 4. Body & exits | Execute callee body across normal, error, effect, and early-exit paths | Per-path state & row lowering | Same |
| 5. Delivery & cleanup | Transfer return ownership and dependencies; drop residual local resources | Only remaining owned locals dropped | Same |

#### Content-Version Read-Optimization Boundary

```flurry
fn observe_twice(target: *u32, bump: fn(*u32)) -> Tuple<u32, u32> {
    let before = target.*;
    bump(target);
    let after = target.*;
    (before, after)
}
```

Even though `before` and `after` dereference the exact same pointer value `target`, the intervening call `bump(target)` may advance `target`'s content version. An optimizer must not replace `after` with `before` unless `bump`'s `outcomes` contract statically excludes writing to `target` (or any alias of `target`).

---

## Compiler Implementation Guide

### Signature Registration and Call-Check Generation

During signature checking:
- Register **type requirements** (for PTC) and **program requirements** (for program verification) in separate buckets.
- Create a specification result binder for any named result (`result: T`) and bind it to every normal return exit. Never register `result` as an initialized variable at function entry.

When lowering and checking a call site, execute five steps in order:

1. **Establish object mapping**: Map callee parameters, captured environments, and implicit arguments to actual caller objects and storage versions.
2. **Verify entry obligations**: Check all `requires` clauses in the current post-preparation state—accounting for any mutations caused while evaluating earlier arguments.
3. **Compose behavioral summary & invalidate stale facts**: Apply the callee's `outcomes` summary and invalidate every caller fact whose backing storage is reachable from the callee's write/effect set.
4. **Apply per-exit post-states**: Along each exit edge (normal, error, effect, early exit), introduce the applicable `ensures` relations, residual error/effect rows, and updated resource-ownership states.
5. **Track cross-definition proof obligations**: Preserve dependencies on `verified` functions (and deferred proofs) in the build graph; forbid linking or delivering any artifact that depends on a failed proof.

#### Solver Scope and `safe` Arithmetic Budget

- `outcomes` checking always incorporates implicit adaptations and `Drop` cleanups.
- PTC accepts **only** type propositions.
- Program verification receives memory state, runtime scalar values, and path-sensitive facts.
- `safe` arithmetic deduction operates within a **multivariate polynomial fragment of total degree at most 3** subject to a bounded solver budget. When an obligation exceeds that fragment or budget, the compiler reports the missing relation cleanly and never fabricates an unsound proof.

```flurry
-- Within degree <= 3 polynomial fragment: linear/quadratic/cubic arithmetic relations
-- (such as `width * height <= limit` or `a * b * c <= bound`) are handled automatically
-- within solver budget.
fn bounded_area(width: u32, height: u32, limit: u32) -> result: u32
where requires width <= 1000 and height <= 1000 and width * height <= limit,
      ensures result <= limit
{
    width * height
}
```

When a nonlinear obligation exceeds degree 3 or exhausts the `safe` solver budget, the author either introduces a legal runtime check (`assumes expr;`) before the dependent operation or moves the proof obligation into a `verified fn` discharged on instantiated IR:

```flurry
-- Beyond degree <= 3 polynomial fragment: caller establishes a legal runtime check
-- via `assumes` before invoking an operation requiring a quartic bound.
fn quartic_guarded(side: u32, limit: u32) -> result: u32
where requires side <= 255
{
    let sq = side * side;
    assumes sq * sq <= limit;
    sq * sq
}
```

The verifier never silently drops an unproved nonlinear obligation or fabricates an unsound algebraic identity when the polynomial budget is exceeded.

#### Critical Acceptance Matrix

Every compiler regression suite covering contracts and effects must verify rejection of five classic soundness holes:

| Soundness Hole | Expected Compiler Behavior |
|---|---|
| Entry precondition holds, but a normal exit violates `ensures` | Reject implementation |
| Explicit `outcomes` upper bound omits a write performed by an implicit `Drop` cleanup | Reject implementation |
| Error or early-exit path uses a fact from normal-return `ensures` | Reject caller's reliance on that fact |
| Pre-call memory fact survives a mutating or unknown call without invalidation | Reject stale-fact reuse |
| Caller checks pass, callee's `verified` proof fails, yet build links and delivers artifact | Block linking and delivery |

---

### Concrete Trait Implementation Behavioral Evidence

When a trait call resolves to a **concrete** implementation, behavioral analysis can extract stronger behavioral guarantees from the selected implementation body than the trait interface itself promises. In the example below, `trait Flip` does not declare `pure`, yet `impl Flip for bool` and the default method `twice` are both proved value-stable and finitely completing, enabling `value.as(Flip).twice()` to supply a runtime default value:

```flurry
trait Flip {
    fn flip(self) -> Self;
    fn twice(self) -> Self { self.flip().flip() }
}

impl Flip for bool {
    fn flip(self) -> Self { not self }
}

fn choose(value: bool, .same: bool = value.as(Flip).twice()) -> bool {
    same
}

fn run() -> bool { choose(true) }
```

Boundaries of concrete-implementation evidence:
- Reuses standard trait implementation selection and type-argument substitution.
- Still verifies every precondition declared on the trait interface.
- **Never** generalizes evidence from one concrete `impl` to an unresolved generic trait call.
- **Never** infers that a loop or recursive function terminates solely because the interface declares `pure`.

| Trait Call Form | Interface Declares `pure`? | Concrete `impl` Known? | Can Prove P4? | Can Prove Default Finiteness (P3)? |
|---|---|---|---|---|
| Generic `x.flip()` (`T :- Flip`) | Yes | No | **Yes** (from trait commitment) | **No** (P4 does not imply termination) |
| Generic `x.flip()` (`T :- UnmarkedFlip`) | No | No | **No** | **No** |
| Concrete `b.as(Flip).twice()` (`bool`) | No | Yes (`impl Flip for bool`) | **Yes** (from concrete impl body) | **Yes** (when impl body + call graph prove finiteness) |
| Concrete `b.as(LoopingFlip).flip()` | Yes | Yes (contains unproved loop) | **Yes** (P4 allows non-termination) | **No** (loop lacks finiteness proof) |

---

### `Copy` and `Drop` Resource Protocols Inside `pure fn`

#### Representation Copying (`Copy`)

Duplicating values inside a `pure fn` is constrained by resource protocols. Once the `Copy` and `Drop` language items are bound by the driver, purity analysis can reuse the resource verifier's representation evidence:

```flurry
trait Copy {}
trait Drop { fn drop(*self); }

struct Flag { value: bool }
impl Copy for Flag {}

pure fn duplicate(value: Flag) -> Tuple<Flag, Flag> {
    (value, value)
}
```

Normative constraints on `Copy` inside `pure`:
1. Writing `impl Copy for Flag {}` alone is insufficient: **every nested field and every enum variant** must also satisfy copyability.
2. `Copy` can never duplicate a custom or undetermined `Drop` responsibility.
3. Protocol identity is **driver-bound**: declaring a user trait that merely happens to be named `Copy` or `Drop` does not automatically activate these rules.
4. Proving that a user `Drop` body is pure does **not** relax `Copy`'s prohibition on custom `Drop`, nor does it treat `Clone` as bitwise representation copying.

```flurry
struct Resource { id: u32 }
impl Drop for Resource { fn drop(*self) {} }

struct Wrapper { inner: Resource }

-- Rejected: `Resource` carries a custom `Drop` responsibility; even though its
-- destructor body is empty (pure), `Copy` cannot duplicate a custom `Drop`.
impl Copy for Wrapper {}
```

#### Cleanup Without `Copy` (Affine Values in `pure fn`)

Cleanup is **not** copying. With `Drop` bound, if the resource verifier confirms that an aggregate value and all of its nested fields and enum variants have **no custom destructor**, leaving scope merely retires construction responsibility and is completely legal inside a `pure fn`—while the type remains strictly affine (non-`Copy`):

```flurry
struct Owned { value: bool }
struct Pair { first: Owned, second: Owned }

pure fn first(value: Pair) -> bool {
    value.first.value
}
```

- Neither `Owned` nor `Pair` implements `Copy`.
- Even after a partial move (e.g., moving a payload out of a struct or enum), the remaining outer shell must still be checked—moving a payload never lets the checker ignore an outer type's `Drop`.
- If any remaining responsibility may invoke a custom `Drop`, the compiler inspects the **actual selected destructor implementation and its transitive call graph**, rather than checking only for a `pure` modifier.

#### Custom `Drop` Verified via Implementation Body

```flurry
struct Ticket {}

impl Drop for Ticket {
    fn drop(*self) { finish() }
}

fn finish() {
    var complete = false;
    complete = true;
}

pure fn retire(value: Ticket) {}
```

- `finish()` mutates only its own private local variable `complete`, so `Ticket`'s destructor passes P4 verification and `retire` is accepted.
- Generic destructors are analyzed at their concrete instantiated type arguments; nested fields and enum variants must satisfy the same requirements.
- P4 still does **not** guarantee termination; memory accesses, call preconditions, and runtime environment acquisition inside `Drop` remain verified by the resource-verification layer.
- **Current implementation boundary**: Behavioral analysis cannot yet recognize field reads or writes performed through a destructor's `*self` pointer receiver as private resource operations, so custom `Drop` implementations that mutate or read fields through `self` may still be conservatively rejected.

```flurry
struct AuditTicket {}

impl Drop for AuditTicket {
    fn drop(*self) {
        println("retired");
    }
}

-- Rejected: dropping `AuditTicket` performs observable output inside `Drop`,
-- which violates `pure fn`'s P4 guarantee.
pure fn invalid_retire(value: AuditTicket) {}
```

---

### Higher-Order Calls, Closures, Factories, Branches, and Loops

#### Named Function Code Identity Through Higher-Order Functions

Behavioral proofs for higher-order calls can rely on the **concrete code identity** passed at the call site. Even though `apply` accepts an ordinary `fn(bool) -> bool` without promising purity for arbitrary callbacks, passing the known `invert` function lets the concrete call satisfy P4:

```flurry
fn invert(value: bool) -> bool { not value }

fn apply(callback: fn(bool) -> bool, value: bool) -> bool {
    callback(value)
}

pure fn run() -> bool {
    let action = invert;
    apply(action, false)
}
```

Core tracking rules for callable values:

| Capability / Case | Normative Tracking Rule |
|---|---|
| Local aliases & multi-layer forwarding | Named function identity propagates through local bindings and nested parameter passing; behavior and resource checkers share the same code-identity assumptions. |
| Proof cache keying | Keyed on the concrete callback identity—never reused across distinct callbacks that merely share a function type. |
| Use in runtime defaults | Eligible when the entire call chain also proves **finite completion**. |
| Unknown callbacks | Require explicit behavioral contracts on their parameter/interface type. |
| Reassignment | Reassigning a callback variable merges all possible candidate code sources; stale single-candidate identity cannot survive reassignment. |
| Loop reassignments | Compute a budgeted candidate fixed-point closure from loop entry values, assignment sources, and local aliases; unknown sources remain `Unknown`. |
| Capture-free anonymous closures | Preserve full code identity and parameter assumptions just like named functions. |
| Read-only value-capture closures | By-value captures of built-in copyable values and their structural aggregates used read-only participate in P4 proofs. |
| Affine resource captures | Usable in P4 when delivery, consumption, and cleanup evidence are complete. |
| Mutable owned by-value environments | May mutate their own owned scalar capture slots and scalar fields once resource verification passes. |
| Factory-returned callables | Recovered via callable return summaries (detailed below). |

#### Capture-Free Anonymous Closures

```flurry
fn apply(callback: fn(bool) -> bool, value: bool) -> bool {
    callback(value)
}

pure fn run() -> bool {
    let action = |value: bool| not value;
    apply(action, false)
}

fn choose(.value: bool = apply(|value| not value, false)) -> bool {
    value
}
```

- An anonymous closure's body is checked at **invocation**—constructing a closure value does not execute its body.
- Anonymous callbacks may themselves receive known code arguments.
- Cleanup of temporary resources inside an anonymous closure still passes through resource analysis; a closure boundary can never hide a side-effecting `Drop`.
- Invoking a closure inside a runtime default additionally requires finite-completion evidence (`pure`'s P4 alone does not prove termination).

#### By-Value Snapshot Captures

```flurry
fn twice(callback: %{flag: bool} fn() -> bool) -> bool {
    callback() and callback()
}

pure fn snapshot() -> bool {
    var flag = true;
    let action = || flag;
    flag = false;
    twice(action) and not flag
}
```

- `action` snapshots `flag = true` by value; mutating the outer `flag = false` afterward does not affect `action`'s environment.
- Read-only captures may be invoked repeatedly (`callback() and callback()`).
- Environment delivery and cleanup still require resource evidence, so verification runs through the driver-bound `Copy`/`Drop` checking entry.
- Capturing a pointer copies only the pointer representation—it never authorizes reading the pointed-to target inside `pure`.
- An owned by-value environment may update its own scalar captures and scalar fields, but that privacy **never** extends through captured pointers to external memory.
- Delivery, aliasing, and cleanup remain verified by the resource verifier. Using capturing closure environments inside runtime default expressions still awaits complete integration of finiteness and resource proofs.

```flurry
-- Rejected: capturing `ptr` copies only the pointer value; dereferencing `ptr.*`
-- inside the closure reads external storage and cannot satisfy `pure fn`'s P4 guarantee.
pure fn invalid_pointer_capture(flag: *bool) -> bool {
    let reader = || flag.*;
    reader()
}
```

#### Callable Behavioral Proof Matrix

| Callable Form | P4 (`pure fn`) Eligibility | Runtime Default (P3 + Finite) Eligibility | Resource Protocol & Cache Requirements |
|---|---|---|---|
| Named function (`invert`) | Yes (when body proves P4) | Yes (when call graph also proves finiteness) | Cache keyed by concrete declaration + type args |
| Capture-free anonymous closure (`\|v\| not v`) | Yes (body checked at invocation) | Yes (when body + temps prove finiteness) | Internal temp `Drop` still checked |
| Read-only value-capture closure (`\|\| flag`) | Yes (builtin copyables & structural aggregates) | Pending full finiteness + env resource integration | Driver-bound `Copy`/`Drop` entry checks env delivery & cleanup |
| Mutable owned-capture closure (`\|\| do { flag = not flag; flag }`) | Yes (own scalar slots & scalar fields only) | Pending full finiteness + env resource integration | Privacy does not extend to captured pointers; resource verifier checks env |
| Affine non-`Copy` capture closure (`\|\| token`) | Yes (with complete pass/consume/cleanup evidence) | Pending full finiteness + env resource integration | Single consumption enforced; partial moves check remaining fields & shell |
| Factory-returned callable (`factory()`) | Yes (when factory + every returned candidate prove P4) | Yes (when factory + every returned candidate prove finiteness) | Multi-candidate sets prove **every** candidate; `Unknown` blocks proof |

#### Code Factories and Multi-Candidate Summaries

A code factory's own behavior and the behavior of the code it returns are verified **separately**:

```flurry
fn factory() -> fn(bool) -> bool {
    |value| not value
}

pure fn run() -> bool {
    let action = factory();
    action(false) and factory()(false)
}

fn choose(.value: bool = factory()(false)) -> bool { value }
```

- When a callable summary determines the set of possible returned code candidates, purity analysis restores each candidate's definition and concrete type arguments and checks every call against all candidates.
- Supported returned candidates include named functions, capture-free closures, supported read-only value-capture closures, and code parameters forwarded directly by the factory.
- The factory itself must pass behavioral checking first; for runtime defaults, **both** the factory and every returned candidate must prove finite completion.
- `Unknown` and no-normal-return outcomes are never treated as known code.
- Multi-candidate sets must prove **every** candidate individually—never pick one favorable candidate to represent the set.

#### Branch and `match` Candidate Merging

```flurry
fn keep(value: bool) -> bool { value }
fn invert(value: bool) -> bool { not value }
fn apply(callback: fn(bool) -> bool, value: bool) -> bool { callback(value) }

pure fn select(flag: bool) -> bool {
    let action = if flag { keep } else { invert };
    apply(action, flag)
}
```

- Both `keep` and `invert` satisfy P4, so `apply(action, flag)` passes (and if used in a default, both must also prove finiteness).
- Candidate sets may freely combine named functions, capture-free closures, and supported read-only value-capture closures.
- Resource analysis preserves each candidate's environment evidence and verifies cleanup for every candidate.
- Any `Unknown` branch removes complete code evidence for the merged set; identical function signatures never substitute for a missing implementation identity.

```flurry
-- Rejected: `unknown_cb` has no concrete code identity; merging `{keep, Unknown}`
-- prevents proving P4 even though `unknown_cb` has the exact same signature as `keep`.
pure fn invalid_select(flag: bool, unknown_cb: fn(bool) -> bool) -> bool {
    let action = if flag { keep } else { unknown_cb };
    apply(action, flag)
}
```

#### Loop-Invariant Callbacks and Storage-Reachability Fact Invalidation

```flurry
fn repeat(callback: fn(bool) -> bool, value: bool, count: u8) -> bool {
    var remaining = count;
    var result = value;
    while remaining > 0 {
        result = callback(result);
        remaining = remaining - 1;
    }
    result
}

pure fn run() -> bool { repeat(|value| not value, true, 2) }
```

Two distinct compiler analyses cooperate here:

1. **Loop-invariant callback checking**: The analyzer scans nested loops, branches, and argument-preparation subexpressions for any assignment to `callback`. It never assumes the first iteration's code identity persists if a later iteration could overwrite it. Loop-invariant candidate sets cover both named and anonymous callables, though they do **not** automatically supply finiteness proofs for runtime defaults.
2. **Reachability-based post-call fact invalidation**: After a function call, program facts are invalidated by **storage reachability**, not by wiping the entire fact store. Even when `callback` has completely **unknown** behavior (no `pure` modifier required), it cannot mutate a by-value scalar local (`remaining`) whose address has never been exposed. Thus `remaining > 0` survives `callback(result)` and discharges the underflow check on `remaining - 1`. Conversely, any address-taken local, pointer binding, or read through external storage **is** invalidated across an unknown call so required runtime checks are never unsoundly dropped.

#### Post-Call Storage-Reachability Invalidation Table

| Local / Memory Observation | Address Exposed Prior to Call? | Survives Unknown Call? | Rationale |
|---|---|---|---|
| Private by-value scalar (`remaining > 0`) | No | **Yes** | Unreachable from any callee pointer or global state |
| Local whose `.ref` was taken (`counter.ref`) | Yes | **No** | Callee may hold or reach an alias to `counter` |
| Dereference of pointer parameter (`ptr.* == 5`) | Yes (external storage) | **No** (unless callee `outcomes` excludes `write<ptr>` / aliasing writes) | Unknown call may mutate pointee |
| Associated constant (`Holder<9>.as(Limits<9>).bound`) | Immutable `comptime` value | **Yes** | Constant identity never changes across runtime calls |

#### Loop Callback Rebinding and Factory Updates

Reassigning a callback inside a loop can still satisfy P4 via fixed-point candidate closure:

```flurry
pure fn alternate() -> bool {
    var action = |value: bool| value;
    var remaining: u8 = 2;
    var value = false;
    while remaining > 0 {
        value = action(value);
        action = |value: bool| not value;
        remaining = remaining - 1;
    }
    value
}
```

Before verifying the first iteration, the analyzer merges the entry code identity with all assignment sources inside the loop and propagates across local aliases until reaching a fixed point, then checks **every** candidate across all loop positions and early-exit paths (never just the syntactically last assignment).

Supported assignment sources for the fixed-point closure:
- Direct named functions and closures;
- Local aliases;
- `if` / `match` and block results;
- Factory calls with complete callable return summaries (where the factory itself may be a known function parameter or candidate set).

Indeterminate sources remain `Unknown`. This analysis neither executes the loop nor proves termination.

Factory calls may participate directly in loop updates:

```flurry
fn next(previous: fn(bool) -> bool, keep: bool) -> fn(bool) -> bool {
    if keep { previous } else { |value| not value }
}

pure fn rotate() -> bool {
    var action = |value: bool| value;
    var remaining: u8 = 2;
    var value = false;
    while remaining > 0 {
        value = action(value);
        action = next(action, false);
        remaining = remaining - 1;
    }
    value
}
```

Candidate-closure computation extracts only the set of code identities `next` may return; afterward, the verifier still independently checks `next` itself, its argument evaluations, and every returned candidate. It never speculatively executes `next`, never assumes an unknown code parameter resolves to a known function, and conservatively rejects unestablished recursive code assumptions.

#### Fixed-Point Candidate Closure Walkthrough (`rotate`)

| Solver Pass | Candidate Set for `action` | New Sources Discovered |
|---|---|---|
| Entry | `{ \|v\| v }` | Loop entry binding |
| Pass 1 | `{ \|v\| v, \|v\| not v }` | `next(action, false)` may return either `previous` (`action`) or `\|v\| not v` |
| Pass 2 (Fixed Point) | `{ \|v\| v, \|v\| not v }` | No new candidates added; closure stabilizes |
| Verification | Check `next`, `\|v\| v`, and `\|v\| not v` | All candidates satisfy P4 -> `rotate` accepted (still no termination proof for defaults) |

---

### Owned Non-`Copy` Captures, Mutable Capture Slots, and Affine Field Replacement

#### Owned Non-`Copy` Resource Captures

A closure environment inside `pure fn` does not need its captured resources to implement `Copy`. Below, the environment moves an affine `Token` out when invoked once:

```flurry
struct Token { flag: bool }

fn make(token: Token) -> %{token: Token} fn() -> Token { || token }
fn invoke(action: %{token: Token} fn() -> Token) -> Token { action() }

pure fn run() -> bool {
    let action = make(Token { flag: true });
    invoke(action).flag
}
```

- Requires the bound resource protocol to verify cleanup behavior.
- Purity analysis reuses the resource verifier's evidence for environment delivery, capture consumption, and residual cleanup.
- Passing P4 never permits consuming the moved `Token` a second time, nor does non-`Copy` alone cause P4 rejection.
- Partially moving fields out of an aggregate capture still verifies cleanup of remaining fields and the enclosing shell; a side-effecting destructor can never hide inside a closure environment.

```flurry
-- Rejected: `action` moves its affine `Token` capture on the first invocation;
-- passing P4 never grants a second consumption of the same resource.
pure fn invalid_double_invoke() -> bool {
    let action = make(Token { flag: true });
    let first = action();
    let second = action();
    first.flag and second.flag
}
```

#### Mutable Owned Capture Slots

```flurry
fn twice(callback: %{flag: bool} fn() -> bool) -> bool {
    let first = callback();
    let second = callback();
    first and not second
}

pure fn toggle() -> bool {
    var flag = false;
    let action = || do { flag = not flag; flag };
    twice(action) and not flag
}
```

- When resource-protocol verification passes, `action` mutates its **own** owned capture slot while the outer `flag` remains `false`.
- `twice` receives the environment by value, so the second call observes the updated capture state from the first call (`first = true`, `second = false`, outer `not flag = true`).
- Independently constructed closures own disjoint capture slots.
- Scalar fields inside an owned struct capture may likewise be updated. Replacing general affine fields, borrowing environments, or writing through pointers still require their own resource and memory proofs—slot privacy alone does not establish them.

#### Replacing Owned Affine Fields

An owned affine field may be replaced inside a `pure fn` when both retiring the old value and delivering the new value pass resource verification:

```flurry
struct Token { flag: bool }
impl Drop for Token { fn drop(*self) {} }
struct State { item: Token }

pure fn update(state: State) -> bool {
    state.item = Token { flag: true };
    state.item.flag
}
```

Assignment evaluation and retirement rules:
1. **Protocol proof**: Under the bound resource protocol, `Token`'s empty `Drop` is provably P4; replacing it with a destructor that writes external state causes `update` to fail P4.
2. **RHS before retirement**: Assignment always evaluates the right-hand side completely **before** retiring the live old value.
3. **Early exit in RHS**: If the right-hand side returns or exits early, no replacement cleanup occurs at the assignment site; the old value's responsibility stays on the normal scope-exit cleanup path.
4. **Self-assignment (`value = value`)**: Moves the value out and places it back without spuriously destroying the transferred value.
5. **Discards and `never`**: Statements that discard an owned value verify its `Drop` cleanup; statements producing `never` never need to fabricate `Copy`.

#### Affine Assignment and Statement Lifecycle Matrix

| Statement Form | Evaluation Sequence | Old-Value `Drop` Behavior | Purity / Resource Check |
|---|---|---|---|
| `state.item = new_token;` | Evaluate `new_token` -> retire old `state.item` -> install `new_token` | Runs `Drop` on live old `state.item` once | Both `new_token` and old `Drop` must satisfy P4 & resource checks |
| `state.item = fallible_token()!;` (error taken) | `fallible_token()` exits early | **No** replacement drop at assignment; scope-exit unwind drops old `state.item` once | Prevents double-drop across early exit |
| `value = value;` | Move `value` out -> move back into `value` | **No** spurious destructor call | Preserves single live ownership |
| `make_token();` (discard statement) | Evaluate `make_token()` -> drop temporary | Runs `Drop` on discarded owned value | Discarded `Drop` must satisfy P4 inside `pure fn` |
| `return expr;` / diverging `never` statement | Transfer control immediately | Unwinds live locals along exit path | Does **not** require fabricating `Copy` for `never` |

---

### `BitVec` Dynamic Indexing, Slicing, and Private Write-Back

Dynamic indexing, slicing, and private write-back on `BitVec` views (`expr'bitvec[...]`) participate fully in behavioral and contract verification:

```flurry
typealias Word = u16;
typealias Byte = u8;

pure fn insert_nibble(word: Word, offset: Byte) -> Word
where requires offset <= 12
{
    word'bitvec[offset..(offset + 4)] = 0b1010;
    word
}

fn take(.word: Word = insert_nibble(0x1234, 4)) -> Word { word }
```

Normative rules for `BitVec` views in purity and contract checking:

1. **Private storage scope**: `insert_nibble` mutates its private by-value parameter `word`. Owned struct fields and closure-owned capture slots may use the same private write-back rule provided their delivery and cleanup pass resource checks.
2. **Independent sub-expression checking**: Every dynamically computed index, slice endpoint, right-hand side expression, and nested callee must independently satisfy behavioral requirements; bit operations can never conceal external memory accesses or side effects.
3. **Contract obligations preserved**: Program verification still checks bit widths, slice bounds (`offset <= 12` ensuring `offset + 4 <= 16`), and call preconditions; `pure` never supplies those arithmetic facts.
4. **Strict evaluation order**:
   - **Read (`word'bitvec[lo..hi]`)**: Snapshots the base value first, then evaluates slice endpoints in order.
   - **Write-back (`word'bitvec[lo..hi] = rhs`)**: Fixes the target location and endpoints first, evaluates `rhs`, and then updates the selected bits while preserving any legal mutations `rhs` made to other bits. If an endpoint or `rhs` exits early, **no write-back occurs**.
5. **Defaults and pointer boundaries**: Finite bit operations (such as `insert_nibble`) can supply runtime default parameters; a P4 function containing loops still does **not** automatically gain the finite-completion proof required for defaults. Accessing a `BitVec` view through a **pointer** cannot derive P4 purity merely from the pointer binding itself being a private local slot.

#### `BitVec` Evaluation Order and Early-Exit Matrix

| Operation Form | Step 1 | Step 2 | Step 3 | Effect of Early Exit in Endpoint or RHS |
|---|---|---|---|---|
| Read: `word'bitvec[lo..hi]` | Snapshot base value `word` | Evaluate `lo`, then `hi` in order | Extract bits `[lo..hi]` after verifying bounds | Abort immediately; no partial result delivered |
| Write-back: `word'bitvec[lo..hi] = rhs` | Fix target storage location and evaluate `lo`, then `hi` | Evaluate `rhs` (legal mutations by `rhs` to other bits of `word` are preserved) | Write `rhs` into bits `[lo..hi]` of the updated storage | **No write-back occurs**; prior legal side effects remain |

```flurry
-- Rejected: mutating a `BitVec` view through a pointer writes external storage;
-- having `ptr` itself be a private local binding does not make `*ptr` private.
pure fn invalid_pointer_bitvec(ptr: *Word) -> Word {
    ptr.*'bitvec[0..4] = 0b1010;
    ptr.*
}
```

---

### Diagnostic Anchor Requirements

To make contract and effect failures actionable without forcing callers to inspect lowered IR, compiler diagnostics must anchor directly to the source-level cause:

| Rejection Category | Required Primary Anchor | Required Secondary Context |
|---|---|---|
| Unsatisfied `requires` at call site | Call expression (or hazardous op) | The callee's failing `requires` clause and any invalidated/missing fact |
| Violated `ensures` on a normal return | Returning expression / `return` site | The declared `ensures` clause and the path missing proof |
| `outcomes` upper-bound overflow | Violating read/write/call or implicit `Drop` site | The explicit `outcomes` clause on the enclosing function |
| PTC vs. program-clause mismatch | Failing `requires` expression | Member declaration kind (associated `Type` vs. associated scalar) |
| Missing deferred impl on generic member | Associated read inside member contract | Enclosing type declaration (noting declaration rejected even if uncalled) |
| Failed P4 / P3 callback or `Drop` proof | Call site, closure invocation, or drop point | Concrete violating candidate (or `Unknown` branch) in the candidate set |
| Failed `verified` proof blocking delivery | `verified fn` declaration & failing obligation | Downstream artifact / caller blocked from linking |
