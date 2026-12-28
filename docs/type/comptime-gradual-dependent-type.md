# Parameterization, `Any`, and Contextual Checking

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/type/comptime-gradual-dependent-type.md)

## Overview

When authoring parameterized code in Flurry, a signature first specifies what operations and contracts the body requires, and callers supply concrete types and compile-time values at use sites. Type information becomes progressively more precise across elaboration and instantiation, yet an operation is **never** accepted without valid supporting evidence.

Flurry integrates two complementary descriptors into this model:

- **`Any`**: the descriptor for an arbitrary type.
- **`any`**: the descriptor for an arbitrary compile-time value.

Both participate directly in compile-time computation and type checking. Critically, relaxing a type description to `Any` **never** automatically introduces runtime dynamic dispatch, boxing, or type-erased vtables. This gradual-typing design lets programs move smoothly between maximally precise type contracts and highly generic abstractions while preserving full static soundness and predictable zero-overhead delivery.

## Syntax

The grammar subset directly governing parameterized signatures, constraints, and normal-form applications in this chapter is:

```text
fn_def                       -> fn id(parameter*) (-> expr)? clauses? { statement* }
clauses                      -> where clause*
type_decl_clause             -> id
type_bound_decl_clause       -> id : expr
trait_bound_decl_clause      -> id :- expr
requires_clause              -> requires expr
normal_form_head_application -> expr<argument*>
```

For full parameter categories (`comptime`, `.id: T = default`, `quote`, `implicit`, variadics), function prefixes, and additional verification/outcome clauses, see [Functions](../functions/index.md) and [Purity and Normal Form](../comptime/purity-and-normal-form.md).

## Formal Definition

### Information Availability and Usage Requirements

`Any` describes an arbitrary type; `any` describes an arbitrary compile-time value. Flurry's **compatibility** relation allows type checking to accept an unknown description where permitted, without merging distinct concrete types or values into a single unified type.

| Fact Available | What Is Authorized | What Is **Not** Authorized |
|---|---|---|
| `T: Type` | `T` is a valid compile-time type value | Fixed size, concrete layout, arbitrary fields, or unstated trait implementations |
| `x: Any` | Passing `x` where `Any` is accepted, or forwarding through unconstrained contracts | Calling methods, reading fields, arithmetic, or assuming a runtime box |
| `v: any` | Holding/forwarding a compile-time value description | Performing type-specific compile-time operations without domain evidence |

Two rules govern missing vs. derivable requirements:

1. **Unwritten facts may still be proved:** Omitting an explicit `requires` clause does not forbid the compiler from deriving a fact that logically follows from declarations, patterns, or other active constraints.
2. **Unproved facts are never assumed:** If the compiler cannot derive a fact from valid provenance, it must not default that fact to true.

Runtime parameters containing `Any` are instantiated at call sites. Once an instantiation supplies concrete inputs, checking continues with full type precision. Call-site monomorphization **never** relaxes definition-site checking to allow arbitrary unknown member accesses inside a runtime function body. The exact boundary between **ordinary normalization** and **loose normalization** is defined in [Normalization and Instantiation](../comptime/normalization-and-instantiation.md).

---

### Deferred Domains and Trailing `comptime` Parameters

In Flurry, a parameter whose type expression depends on an earlier `comptime` parameter is annotated with `defer`. A deferred parameter domain does **not** force the rest of the signature into runtime-only mode and does **not** collapse parameter slot positions.

#### 1. Trailing `comptime` Parameters After `defer` Runtime Domains

A runtime parameter whose domain is still deferred retains its original slot in the signature while allowing subsequent `comptime` parameters (with known domains) to appear afterward and drive later parameter and return types:

```flurry
comptime fn Pick(flag: bool) -> Type {
    if flag { bool } else { u8 }
}

fn select(
    comptime first: bool,
    unused: defer Pick(first),
    comptime second: bool,
    value: defer Pick(second),
) -> defer Pick(second) {
    value
}

fn run() -> bool {
    let flag = select(false, 7, true, true);
    let byte = select(true, false, false, 9);
    flag and byte == 9
}
```

Key invariants for trailing `comptime` parameters:

- Trailing `comptime T: Type` parameters, `comptime` default values, and type constraints referencing those parameters all retain their original declaration slots.
- Compile-time type computations may capture **only** known-domain `comptime` inputs.
- An unformed runtime domain is **not** a placeholder type, and a runtime parameter's value can never be read by a compile-time type computation.
- Once all inputs at a call site are available, every deferred type constraint must be completely discharged; a constraint whose inputs were not yet formed may never be treated as satisfied.

#### 2. `defer` Domains on `comptime` Parameters Themselves

A `comptime` parameter may itself carry a `defer` domain. At a call site, the compiler forms parameter domains in declaration order, then type-checks and evaluates the argument against its newly formed domain. Being in the `comptime` stage never bypasses domain checking:

```flurry
fn staged(
    comptime flag: bool,
    comptime value: defer Pick(flag),
) -> defer Pick(flag) {
    value
}

fn flag_value() -> bool { staged(true, true) }
fn byte_value() -> u8 { staged(false, 9) }
```

Default values on such parameters are likewise checked against the instantiated domain, and explicit call-site arguments override defaults cleanly. Once a deferred `comptime` parameter's domain resolves:

- If the resolved domain is `Type`, the completed signature records the parameter as a **`Type` input**.
- If the resolved domain is any other type (such as `bool` or `u8`), the completed signature records it as a **compile-time value input**.
- While the domain remains unformed, the compiler retains only its stage and parameter position; it must never speculatively assume the domain is `Type` or capture the parameter into already-checked `comptime` code.

#### 3. Directly Referencing an Earlier `comptime` Parameter (`defer T`)

A deferred annotation may reference an earlier `comptime` parameter directly, even when that earlier parameter's own domain is deferred:

```flurry
comptime fn Domain(flag: bool) -> Type {
    if flag { Type } else { bool }
}

fn deliver(
    comptime flag: bool,
    comptime T: defer Domain(flag),
    value: defer T,
) -> defer T {
    value
}

fn delivered() -> bool { deliver(true, bool, true) }
```

Evaluation proceeds strictly left to right:

1. Form `T`'s domain from `Domain(flag)`.
2. Evaluate `T`'s value against that domain.
3. Verify that `T` delivers a valid `Type` before forming the domains of `value` and the return type.

Calling `deliver(false, true, true)` satisfies `T`'s resolved `bool` domain (`true: bool`), yet is **still rejected** because `true` is not a `Type` and cannot serve as the domain of `value` or the return type. This chaining works across arbitrarily many `comptime` parameters and default values; it may never reference runtime parameters or parameters declared later in the signature.

```flurry
-- Rejected calls demonstrating exact left-to-right domain staging:
-- 1. `deliver(false, true, true)`:
--    Step 1: `Domain(false)` evaluates to `bool`.
--    Step 2: `T = true` satisfies `bool` (valid comptime value input).
--    Step 3: Forming `value: defer T` checks that `T` delivers a `Type` -> FAILS (`true` is not a `Type`).
-- 2. `deliver(true, 42, 42)`:
--    Step 1: `Domain(true)` evaluates to `Type`.
--    Step 2: `T = 42` fails `Type` domain check immediately.
```

| Call | `Domain(flag)` | `T` Domain Check | `defer T` Domain Check | Outcome |
|---|---|---|---|---|
| `deliver(true, bool, true)` | `Type` | `bool: Type` (OK) | `bool` is a `Type`; `true: bool` (OK) | **Accepted (`bool`)** |
| `deliver(false, true, true)` | `bool` | `true: bool` (OK) | `true` is **not** a `Type` | **Rejected** |
| `deliver(true, 42, 42)` | `Type` | `42` is not a `Type` | Not reached | **Rejected** |

#### 4. Downstream `comptime` Calls and Control Flow Inside `defer`

A deferred annotation may also invoke downstream `comptime` functions—for example, replacing both `defer T` occurrences above with `defer Identity(T)` where:

```flurry
pure comptime fn Identity(value: Type) -> Type { value }
```

Checking discipline for deferred expressions:

- At the definition site, the deferred expression is checked under **ordinary description rules**, which still reject unsupported operations such as `T.missing`.
- When inputs are incomplete, the compiler records a **resumable source location** rather than capturing unknown-domain inputs into frozen compiled code.
- At a call site, once upstream domains and values are resolved, elaboration resumes and executes the checked type computation.
- Supported deferred expression forms include ordinary `comptime` calls, nested calls, `if`/`when` branches, `match` expressions, and blocks with local bindings. Unknown-domain parameters may represent non-`Type` compile-time values (such as `bool`), not just `Type`.
- Inside `match`, scrutinees and patterns must still have valid matching evidence at the definition site, and guarded matches must still satisfy exhaustiveness checks; suspending branch evaluation never waives these requirements.

#### 5. Deferred Function, Pointer, and Optional Type Constructors

Compound type constructors may appear inside deferred annotations—for example, `callback: defer fn(U) -> T` following `comptime U: defer Domain(flag)`.

At the definition site:

- Every parameter-domain and return-domain expression inside `fn(...) -> ...` is independently checked to ensure it delivers a `Type`, while allowing `U`'s concrete value to remain pending.
- Invalid type expressions such as `fn(true) -> T`, `fn(U) -> true`, and `fn(U.missing) -> T` are rejected immediately at the definition site.
- If a concrete call reveals that `U` is not a `Type` or that the supplied `callback` does not match the formed function type, the call is rejected.
- Pointer (`*U`) and optional (`?U`) constructors similarly require their inner expression to deliver a `Type`, and may nest freely inside deferred function domains (`fn(*U) -> T`, `fn(?U) -> T`, `fn(*?U) -> T`).
- Optional types still require the compiler driver to bind a valid `Optional` declaration; an unknown description never bypasses that protocol.
- Deferred compound types may also reference already-resolved named types that carry no unapplied clauses (for example, an alias `Result` in `fn(U, T) -> Result`). Upon resumption, the standard type-expression checker resolves the name; if an alias points to a normal-form application, its normal-form head identity is preserved (`Identity<Byte>` never collapses to `Byte`).
- This path currently covers ordinary positional parameters in function type constructors. It describes the constructed function `Type` without granting permission to call an unknown-domain `callback` directly inside the generic body.

Forward domain formation allows call sites to recover generic type arguments from structured deferred domains:

```flurry
comptime fn Domain(flag: bool) -> Type {
    if flag { Type } else { bool }
}

fn number(value: bool) -> Byte {
    if value { 9 } else { 7 }
}

fn accepts(
    comptime flag: bool,
    comptime U: defer Domain(flag),
    callback: defer fn(U) -> T,
    value: defer U,
) -> bool
where T
{
    false
}

let accepted = accepts(true, bool, number, true);
```

Trace how `accepts(true, bool, number, true)` elaborates:

1. Prepare `flag = true` and execute `Domain(true)` (which does not depend on any pending declared parameter) to confirm `U`'s domain is `Type`.
2. Obtain `U = bool`, forming `callback`'s domain as `fn(bool) -> T`.
3. Match `number: fn(bool) -> Byte` against `fn(bool) -> T` to infer `T = Byte`.
4. Reuse all already-formed parameter domains in the finalized call preparation, substitute `T = Byte`, and check all arguments.

**Unrelated earlier deferred domains and prerequisites:**

- An unrelated earlier runtime parameter with a deferred domain (for example, inserting `earlier: defer Select(flag, T)` before `U`) does **not** block `U` and `callback` from forming first to infer `T`; once `T` is inferred, `earlier`'s domain and argument are completed and checked.
- Annotation resumption uses a position-preserving optional domain table: unknown slots remain intact without compacting indices or fabricating placeholder types.
- Ordinary definition-site checking never executes deferred computations. Early forward formation requires every relevant type obligation to be provable first—for example, if an earlier `comptime S: Type` has `requires S == bool`, the compiler resolves `S` and verifies `S == bool` before running later deferred annotations (rejecting immediately if false).
- Obligations that still mention an unresolved declared parameter `T` wait; they may never self-justify using definition-site assumptions.
- Forward-formed computations must already be checked and must not reference unresolved declared parameters. Resumable source restoration currently covers simple function, pointer, and optional type structures; Flurry performs **no inverse solving** on type computations containing unknown declared parameters, and more complex constrained combinations remain an area of ongoing extension.

The table below summarizes definition-site checking for deferred compound type constructors when `U` has pending domain `Domain(flag)`:

| Deferred Annotation | Definition-Site Check | Rationale |
|---|---|---|
| `callback: defer fn(U) -> T` | **Accepted (deferred)** | Both `U` and `T` are valid pending type expressions; concrete call verifies `U: Type` |
| `callback: defer fn(*?U) -> T` | **Accepted (deferred)** | Nested `*` and `?` each verify their inner expression delivers `Type` and require valid `Optional` binding |
| `callback: defer fn(true) -> T` | **Rejected immediately** | `true` is provably `bool`, never `Type` |
| `callback: defer fn(U) -> true` | **Rejected immediately** | Return domain `true` is provably not `Type` |
| `callback: defer fn(U.missing) -> T` | **Rejected immediately** | `U` has no evidence supporting `.missing` |
| `earlier: defer Select(flag, T)` before `U` and `callback` | **Accepted (slot preserved)** | Optional domain table keeps `earlier`'s slot empty while `U` and `callback` form and infer `T`, then completes `earlier` |

#### 6. Forward Return Domains and Contextual Targets Before Numeric Defaulting

The exact same forward formation applies to **return domains**, allowing an expected return type at the call site to constrain `T` *before* numeric literals fall back to default integer types:

```flurry
fn factory(
    comptime flag: bool,
    comptime U: defer Domain(flag),
    callback: defer fn(U) -> T,
) -> defer fn(U) -> T
where T
{
    callback
}

fn make() -> fn(bool) -> Byte {
    factory(true, bool, |value| if value { 9 } else { 7 })
}
```

Here, the return target `fn(bool) -> Byte` constrains `T = Byte` first, which then supplies the contextual domain for the lambda's parameter (`bool`) and body (`Byte`). Changing the lambda to return `bool` or an integer outside `Byte`'s range (`u8`) is rejected—the checker never defaults `9` and `7` to `i32` and then pretends `fn(bool) -> i32` implicitly converts to `fn(bool) -> Byte`. Distinct expected return targets produce distinct valid instances, and the newly formed return domain is reused by call preparation.

#### 7. Generic `comptime` Calls in Deferred Annotations

A generic `comptime` call inside a deferred annotation can draw type information from its expected result type or known arguments. For example, when `comptime fn identity(value: T) -> T where T { value }` is called inside `defer identity(T)`, the type-annotation context requires a `Type` result, inferring `identity`'s generic parameter accordingly.

Rules for this description-level inference path:

- Unknown arguments remain undetermined descriptions; they are never fed into the solver as a concrete type literally named `Any`.
- Nested calls missing context may wait for sibling arguments to resolve; **only** missing-context failures permit retry, whereas genuine type conflicts and constraint violations are reported immediately.
- Concrete call instantiation re-checks every argument and every generic constraint in full.
- This path currently covers ordinary positional parameters, ordinary default parameters, default type clauses, and known explicit type arguments within already-formed signatures; full combination with arbitrarily dependent signatures remains under active refinement.

#### 8. Default Type Clauses

Default type clauses reuse standard generic call resolution rules:

- In `where T, .U: Type = Identity(T)`, `U`'s default computation waits until `T` is inferred, then feeds the resulting `U` into subsequent argument checks.
- Explicitly supplying `keep<.T = Type>(value)` overrides the default completely; **even if the overridden default expression would not terminate, it must never be evaluated**.
- Structural similarity between `T` and `U` never authorizes skipping a default invocation or unfolding a normal-form head.

```flurry
pure comptime fn Identity(T: Type) -> Type { T }

fn pair_default(x: T, y: U) -> U
where T, .U: Type = Identity(T)
{
    y
}

-- `U` waits until `T = u32` is inferred from `x`, then computes `Identity(u32) = u32`.
fn use_default() -> u32 {
    pair_default(10u32, 20u32)
}

-- Explicitly overriding `.U = bool` skips evaluating `Identity(T)` entirely.
fn override_default() -> bool {
    pair_default<.U = bool>(10u32, true)
}
```

#### 9. Deferred Runtime Functions with `where` Type Clauses and Explicit Type Arguments

A runtime function carrying `defer` annotations may declare `where` type clauses and be invoked with explicit type arguments:

```flurry
typealias Byte = u8;

comptime fn Select(flag: bool, T: Type) -> Type {
    if flag { T } else { bool }
}

fn choose(comptime flag: bool, value: defer Select(flag, T))
    -> defer Select(flag, T)
where T
{
    value
}

fn byte() -> Byte { choose<Byte>(true, 9) }
fn boolean() -> bool { choose<bool>(true, true) }
fn alternate() -> bool { choose<Byte>(false, true) }

fn forward(value: T) -> T where T { choose<T>(true, value) }
```

Normative rules:

- Type clauses pass ordinary parameter and constraint checking first, then participate in forming each deferred annotation.
- Default type clauses and explicit overrides apply uniformly; known domains containing `T`, the function body, and output type constraints must all share the **exact same substitution**.
- **Instance identity** includes both declared type arguments and ordinary `comptime` inputs: `choose<Byte>(true, ...)` and `choose<bool>(true, ...)` are distinct instances and may never be conflated because `flag` matches.
- **Abstract forwarding:** Inside `forward(value: T)`, `T` remains the caller's abstract `Type` parameter rather than a guessed concrete type. Both the deferred type computation and the generated runtime template preserve that binding for later concrete instantiation, without unfolding normal-form heads. (Abstract declared value capture, method receivers, and full higher-order combinations remain independent ongoing extensions.)

#### 10. Implicit Type-Argument Inference from Inputs, Results, and Staged Arguments

When the call site provides enough evidence through already-formed parameter domains or the expected return type, declared type arguments may be omitted:

```flurry
fn from_input(comptime flag: bool, value: T) -> defer Select(flag, T)
where T
{
    value
}

fn from_result(comptime flag: bool, value: defer Select(flag, T)) -> T
where T
{
    value
}

fn inferred() -> Byte {
    let n: Byte = 9;
    from_input(true, n)
}

fn contextual() -> Byte { from_result(true, 9) }
```

- `inferred` infers `T = Byte` from `n`'s type; `contextual` infers `T = Byte` from the expected return type before forming `value`'s domain.
- Default type clauses wait for their dependencies; numeric literal defaulting triggers **only** when no other contextual evidence can make progress.
- Already-checked arguments are retained into call preparation, and runtime evaluation occurs **once** in source order.

Formed-domain `comptime` arguments can supply inference evidence in the same way, without relaxing stage boundaries:

```flurry
comptime fn number() -> Byte { 9 }

fn staged_value(
    comptime flag: bool,
    comptime value: T,
    comptime .other: T = value,
) -> defer Select(flag, T)
where T
{
    other
}

fn staged_byte() -> Byte { staged_value(true, number()) }
fn staged_bool() -> bool { staged_value(true, true, .other = false) }
```

Inference reads `number()`'s result type (`Byte`), then parameter preparation evaluates its compile-time value and forms the output domain. Checked argument expressions pass straight into preparation without re-elaboration; `.other` defaults to the prepared `value` unless explicitly overridden. Changing `number` to a runtime function or passing a runtime variable is still rejected as an illegal stage crossing.

#### 11. Preparing Known-Domain `comptime` Inputs and Default Chains for Inference

Unformed `defer` domains never participate directly as concrete types in this inference step, and the compiler never runs `Select` in reverse to guess `T`. Accordingly, `choose(true, true)` still requires an explicit `T` because neither its parameter domain nor its return domain is formed yet.

However, when an already-formed domain depends on earlier ordinary `comptime` inputs, a concrete call may prepare explicit known-domain `comptime` inputs first and infer from the substituted domain:

```flurry
fn apply(
    comptime U: Type,
    comptime flag: bool,
    f: fn(U) -> T,
    value: U,
) -> defer Select(flag, T)
where T
{
    f(value)
}

fn number(value: bool) -> Byte {
    if value { 9 } else { 7 }
}

-- Prepares `U = bool`, then infers `T = Byte` from `fn(bool) -> Byte`.
let n = apply(bool, true, number, true);
```

Rules for staged preparation and recursive default chains:

- Prepared `comptime` values and symbols are **reused** by the final call without re-invoking input provider functions.
- Runtime values cannot satisfy these staged inputs, and mismatched function domains are still rejected.
- If a staged input needed by a formed domain is omitted (e.g., `comptime .U: Type = bool`), its default value may be prepared and reused; if explicitly overridden via `.U = ...`, the default provider is never executed.
- Dependencies of default expressions are prepared recursively in chain order—both across uniform domains (`.seed: bool = true`, `.Base: Type = Domain(seed)`, `.U: Type = Base`) and across dependent value domains (`S: Type`, `seed: S`, `.U: Type = TypeOf(seed)`, which resolves `S`, checks and prepares `seed`, then runs `TypeOf(seed)`).
- Dependencies are gathered from local and type references inside already-checked expressions; overridden defaults contribute no dependencies.
- Earlier unrelated deferred runtime domains do **not** block default preparation; default scopes retain original parameter indices and empty slots for unknown domains. Once declared type arguments are resolved, all deferred domains are completed and checked normally.
- No inverse solving is performed on deferred annotations; patterns requiring evaluation of deferred annotations during inference or full combinations with unknown definition-site descriptions should supply explicit declared arguments.

```flurry
-- Recursive default chain prepared before inferring `T` (using `Pick` from earlier,
-- where `Pick(true) == bool` and `Pick(false) == u8`):
fn apply_chain(
    comptime .seed: bool = true,
    comptime .Base: Type = Pick(seed),
    comptime .U: Type = Base,
    comptime .flag: bool = true,
    f: fn(U) -> T,
    value: U,
) -> defer Select(flag, T)
where T
{
    f(value)
}
-- Omitting `.seed`, `.Base`, and `.U` prepares `seed = true` -> `Base = bool` -> `U = bool`
-- in dependency order, forming `f: fn(bool) -> T` and `value: bool`; passing `.U = u8`
-- overrides `.U` without evaluating `.Base` or `.seed`.
```

#### 12. Omitted Ordinary Parameter Defaults as Inference Evidence

When an ordinary optional parameter is omitted, the checked independent type of its default expression can also supply inference evidence:

```flurry
fn default_bool(comptime flag: bool, .value: T = true) -> defer Select(flag, T)
where T, requires T == bool
{
    value
}

fn default_result() -> bool { default_bool(true) }
```

Rules governing default-expression evidence:

1. The definition-site constraint (`requires T == bool`) validates `true`, and `true`'s concrete `bool` description is recorded **only after the entire definition checks successfully**, and **only for slots not overridden by an explicit argument**.
2. A default expression referencing an earlier `bool` parameter may use that parameter's type description without reading its runtime value.
3. **No circular self-proof:** A default expression whose checked type still contains the undetermined `T` itself cannot prove `T`.
4. **Substituted dependencies:** Ordinary input bindings are substituted with currently prepared symbols before acting as caller evidence; still-pending bindings wait. For example, with `comptime U: Type`, `comptime seed: U`, `comptime .value: T = seed`, and `requires T == U`, resolving `U` allows `seed`'s type to infer `T`. The constraint must justify delivery of the default at the definition site and be re-proved at the call site after substituting ordinary inputs; supplying an explicit `value` of a different type never bypasses the constraint.
5. **No speculative evaluation:** Inference never executes default provider functions. Even if a `comptime` default provider would diverge, overriding it skips execution; if its checked type is merely undetermined `T`, omitting the argument reports insufficient inference evidence rather than running the provider to search for an answer.

#### 13. Open Forwarding, Unknown-Domain Operands, and Suspended Generic Calls

**Implicit forwarding from known descriptions:**

```flurry
fn forward_inferred(comptime flag: bool, value: T) -> defer Select(flag, T)
where T
{
    from_input(flag, value)
}
```

At the definition site, `from_input`'s declared parameter is inferred from `value`'s known description `T` without evaluating `flag` or forming the deferred return domain. `T` stays abstract until concrete instantiation. Every callee constraint must be provable from the caller's definition-site evidence, stage rules still forbid passing a runtime `value` to a `comptime` parameter, and a bare `Any` description without formed type evidence never fabricates a declared type argument.

**Retaining pending descriptions when an unknown-domain operand is the inference source:**

```flurry
fn forward_unknown(comptime flag: bool, value: defer Pick(flag)) -> defer Pick(flag) {
    from_input(true, value)
}
```

Here `from_input`'s parameter domain is directly `T`, so `T` waits on `value`'s actual domain (unlike inverting a deferred `Select(flag, T)`). At the definition site, `T` stays undetermined and active solver state is **never** frozen; concrete instantiation forms `value`'s domain and completes the generic call. Default type clauses depending on `T` wait alongside `T`; phantom parameters with no source and cyclic default dependencies are rejected.

Current constraints on this suspended call path:

- The callee must carry **no** type constraints or capability obligations, and every undetermined parameter must have an explicit unknown-domain operand source.
- All other arguments are still checked immediately (invalid member accesses cannot hide behind a pending parameter).
- Known return descriptions independent of undetermined parameters remain usable (e.g., a `bool` return can drive `and`); pending return descriptions grant no arbitrary member operations.

**Forwarding with deferred parameter domains and explicit type arguments:**

```flurry
fn forward_deferred(
    comptime flag: bool,
    value: defer Select(flag, T),
) -> defer Select(flag, T)
where T
{
    choose<T>(flag, value)
}
```

At the definition site, explicit `T` substitutes into the callee's known descriptions while deferred parameter and return domains remain pending (never evaluating `Select`). Callee constraints (such as `requires T == bool`) must still be justified by the enclosing definition's evidence; the pending return value supplies no evidence for `.missing`. Concrete instantiation completes all domains and checks every argument.

**Declaration-site bindings in ordinary parameter defaults:**
In `comptime fn keep(value: T, .other: T = value) -> T where T { other }`, `.other`'s default references the call's `value`. Description checking reuses the checked default expression, obeys the same non-circularity rule (types still mentioning `T` cannot prove `T`), and never evaluates overridden defaults.

#### 14. Trailing Trait-Bounded `Type` Parameters and Type-Constructor Defaults

- **Trailing trait bounds:** A trailing `Type` parameter may carry `requires T :- Source` and support trait method calls or `T.as(Source).Item` associated types. The definition site relies on declared trait evidence; call sites must resolve a concrete implementation. After instantiation, parameters and results use that implementation's associated-type view without conflating views across distinct instances. When checking local fragments that omit unknown runtime domains, type references and contracts must be remapped synchronously so trailing `Type` identities never shift.
- **Comptime invocations in type-constructor defaults:** In `Tagged<T, .Other: Type = Identity(T)>`, the default computes using the caller's `T` even when an unknown runtime parameter precedes `T`. Default expansion resolves names lexically at the declaration site while preserving the caller's scope for substituted inputs, propagating that environment through nested defaults. Evaluating the default never unfolds `Tagged`'s own normal-form head and never equates `Tagged` with another constructor returning the same type.

#### 15. Unconstrained Generic Forwarding at Runtime and in Suspended `comptime` Blocks

**Result-target description for unconstrained runtime generics:**

```flurry
fn identity(value: T) -> T where T { value }

fn choose_bool(comptime flag: bool, value: defer Pick(flag)) -> bool {
    identity(identity(value))
}
```

At the definition site, the `bool` return target propagates inward to describe both `identity` calls while `value` stays an unknown description. `choose_bool(true, true)` succeeds; `choose_bool(false, 9)` is rejected at instantiation because `u8` cannot deliver `bool`. This path applies strictly to unconstrained generic signatures (no propositional or capability constraints): a constrained call still requires known argument domains at the definition site and never treats a return target as proof that an unknown argument satisfies a trait.

**Target-less forwarding through unconstrained runtime generics:**

```flurry
fn forward_any(comptime flag: bool, value: defer Pick(flag)) -> defer Pick(flag) {
    let saved = identity(value);
    identity(saved)
}
```

At the definition site, `saved` holds an `Any` description (granting no fields, arithmetic, or traits). Known return types independent of unknown type parameters (such as `bool`) remain usable; extra generic parameters lacking operand, target, and default evidence remain ambiguous errors. Only the description is saved—never active inference variables or unfinalized `BodyIr` calls—and concrete instantiation re-runs generic inference, argument checking, and resource checking in full.

**Suspended `comptime` generic forwarding and dependent default chains:**

```flurry
comptime fn comptime_identity(value: T) -> T where T { value }

fn choose_staged(
    comptime flag: bool,
    comptime seed: defer Domain(flag),
    value: defer do { let saved = comptime_identity(seed); comptime_identity(saved) },
) -> defer do { let saved = comptime_identity(seed); comptime_identity(saved) } {
    value
}
```

While `seed`'s domain is pending, `saved` stays an unknown description; once the call resolves `seed`'s domain and value, the entire block is re-checked and executed (rejecting concrete calls where `seed` is `bool` and the block fails to produce a `Type`). Runtime inputs, wrong-stage calls, unknown member operations, and constrained generic calls remain rejected.

Default type chains such as `where T, .U: Type = Identity(T), .V: Type = Identity(U)` may also wait together when `T` awaits an unknown argument's domain: dependency analysis confirms their source without executing defaults or equating `U`/`V` with `T`, consumes elaboration budget, and still requires computing every needed default at concrete instantiation even if unused in the return type.

#### 16. Local Values, `match`, `var`, Loops, and Closures in Suspended `comptime` Blocks

Suspended `comptime` blocks support rich local control flow while preserving strict stage and type soundness:

- **Checked local bindings (`let`):**
  ```flurry
  fn choose_local(
      comptime flag: bool,
      comptime seed: defer Domain(flag),
      value: defer do {
          let condition = flag;
          if not condition { bool } else { seed }
      },
  ) -> defer do {
      let condition = flag;
      if not condition { bool } else { seed }
  } {
      value
  }
  ```
  `condition` has both a known `bool` domain and proven `comptime` provenance, authorizing `not condition`. Nested blocks and checked destructuring bindings preserve provenance and restore outer scopes on exit. Description checking places referenced known locals only in a temporary verification environment (never authorizing capture into frozen code). Unknown-domain locals still cannot enter boolean operations, runtime parameters cannot sneak into `comptime` via local rebinding, and concrete instantiation still checks **every** branch (never ignoring an ill-typed untaken branch).

- **`match` pattern bindings:**
  In `flag match { condition => if not condition { bool } else { seed } }`, the scrutinee's stage is verified first before pattern bindings inherit that provenance (including nested matches and tuple destructuring). Each arm's bindings live strictly in that arm; guards undergo full verification (no runtime parameter smuggling), and exhaustiveness is preserved.
  ```flurry
  fn choose_match(
      comptime flag: bool,
      comptime seed: defer Domain(flag),
      value: defer do {
          flag match {
              condition => if not condition { bool } else { seed },
          }
      },
  ) -> defer do {
      flag match {
          condition => if not condition { bool } else { seed },
      }
  } {
      value
  }
  ```

- **Mutable `var` locals:**
  A suspended block may write `var saved = seed; saved = comptime_identity(seed); saved`. Assignment targets must be mutable `var` locals established in the same stage (`let` remains non-reassignable). Definition-site checking never guesses a concrete type for `saved`; concrete instantiation checks every assignment against `saved`'s resolved type (so if `seed` has domain `Type`, `saved = bool` succeeds and changes the produced type, whereas `saved = true` is a type error). Stage provenance never replaces type or operation evidence.
  ```flurry
  fn choose_var(
      comptime flag: bool,
      comptime seed: defer Domain(flag),
      value: defer do {
          var saved = seed;
          saved = comptime_identity(seed);
          saved
      },
  ) -> defer do {
      var saved = seed;
      saved = comptime_identity(seed);
      saved
  } {
      value
  }
  ```

- **Loops and assignment RHS dependency discovery:**
  In `defer do { var saved = bool; while flag { saved = seed; break; } saved }`, even though `seed` appears only inside the loop body, dependency discovery detects `seed` and waits for its domain. `saved` has known domain `Type`, so assignments are checked against `Type` at instantiation; local updates, `continue`, and labeled `break` preserve normal control flow, and an unexecuted loop never makes an inner type error valid.
  ```flurry
  fn choose_loop(
      comptime flag: bool,
      comptime seed: defer Domain(flag),
      value: defer do {
          var saved = bool;
          while flag {
              saved = seed;
              break;
          }
          saved
      },
  ) -> defer do {
      var saved = bool;
      while flag {
          saved = seed;
          break;
      }
      saved
  } {
      value
  }
  ```

- **Local closures in suspended blocks:**
  Suspended blocks may create and invoke local closures capturing known-domain `comptime` values. By-value captures take a snapshot at closure creation time (subsequent updates to outer `var` locals do not alter the snapshot), and nested closure factories preserve each layer's environment. Runtime parameters cannot enter `comptime` through closures. Because the `comptime` stage has no source-level pointer types, mutating local state uses `comptime` method `self` value-reference semantics; active value references can never freeze into constants or escape into closure snapshots (see [Comptime Overview](../comptime/index.md)).

  ```flurry
  fn choose_closure(
      comptime flag: bool,
      comptime seed: defer Domain(flag),
      value: defer do {
          var current = flag;
          -- Snapshot `current` by value at closure creation time:
          let pick = || if current { seed } else { bool };
          -- Subsequent reassignment to `current` does NOT alter `pick`'s captured snapshot:
          current = not flag;
          pick()
      },
  ) -> defer do {
      var current = flag;
      let pick = || if current { seed } else { bool };
      current = not flag;
      pick()
  } {
      value
  }
  ```

### Trailing Trait Bounds and Type-Constructor Default Environments

To see how trailing `where` / `comptime` `Type` parameters interact with trait associated types and type-constructor default arguments:

```flurry
trait Source {
    assoc Item: Type;
    fn read(*self) -> Self.Item;
}

-- A trailing `comptime T: Type` after a deferred runtime parameter still supports
-- trait bounds and associated type projection (`T.as(Source).Item`), keeping each
-- instantiation's associated-type view distinct.
pure comptime fn Tagged<T: Type, .Other: Type = Identity(T)> -> Type {
    Tuple<T, Other>
}

-- Calling `Tagged<u32>` computes `.Other = Identity(u32)` using caller's `u32`,
-- resolving `Identity` lexically at `Tagged`'s declaration site while preserving
-- `Tagged`'s own normal-form head (`Tagged<u32, u32>` does not unfold to `Tuple<u32, u32>`).
```

#### Summary: When Declared Type Arguments Infer vs. Require Explicit `<...>`

| Call Pattern | Can Infer `T` Without `<T>`? | Reason |
|---|---|---|
| `from_input(true, n)` where `value: T` | **Yes** | `value`'s parameter domain is already formed (`T`) |
| `from_result(true, 9)` with return target `Byte` | **Yes** | Return domain `T` is formed and receives target `Byte` |
| `factory(true, bool, \|v\| ...)` with return target `fn(bool) -> Byte` | **Yes** | Forward-formed return domain `fn(bool) -> T` constrains `T = Byte` before numeric defaulting |
| `apply(bool, true, number, true)` where `f: fn(U) -> T` | **Yes** | Known-domain `comptime` input `U = bool` prepares first, forming `fn(bool) -> T` |
| `default_bool(true)` with `.value: T = true` and `requires T == bool` | **Yes** | Checked independent type `bool` of omitted default supplies `T` |
| `choose(true, true)` where both param & return are `defer Select(flag, T)` | **No** | Neither domain is formed; Flurry never inversely executes `Select` to guess `T` |
| `forward_unknown(flag, value)` calling unconstrained `from_input(true, value)` | **Deferred to instantiation** | Unknown-domain operand `value` directly feeds `from_input`'s `T` with no constraints on callee |

---

### Branch Joins and Target Contexts

Control-flow joins (`if`/`else`, `when`, `match`) behave differently depending on whether an expected **target type** is supplied by the surrounding context:

| Context | Branch Types | Join Result |
|---|---|---|
| **No target context** | All normally completing branches have the **same** proved type `T` | `T` |
| **No target context** | Normally completing branches have **different** (or unproved-equal) types | `Any` (no automatic union or common supertype synthesis) |
| **With target type `Target`** | Propagate `Target` into every branch; check each branch against `Target` via defined conversions | `Target` (if all branches validly deliver `Target`) |

#### `NoReturn` vs. `void` in Branch Joins

Joins consider **only paths that complete normally** and deliver a value:

- A branch proven to diverge (for example, via `return`, `break`, or `continue`) does **not** widen a sibling branch's type `T` to `Any`. This control-flow exclusion rule does **not** assert the type equality `NoReturn == T`.
- **`void` is a normal completion result**, not divergence. If one branch evaluates to `u32` and another evaluates to `void` without a target type, the join widens to `Any` (or fails under a target type that rejects `void`).

#### Target Contexts and `Any` in Return Descriptions

- A target type provides **checking direction**, not a switch authorizing arbitrary implicit casts. Every branch must satisfy a formally defined conversion or injection into the target.
- `Any` is permitted in return type descriptions. Legality depends on whether each concrete instantiation can deliver the required type, operations, and representation—neither rejecting `Any` purely on sight nor assuming universal runtime boxing.

---

### Handling Distinct Adaptations Separately

Different coercions and injections follow distinct semantic and representational rules and must never be conflated:

| Source and Target | Verification & Conversion Requirement |
|---|---|
| Plain value $\to$ optional (`?T`) | Success injection directed by target `?T` |
| Existing optional (`?T`) $\to$ nested optional (`??T`) | Preserves the entire source `?T` value and wraps an outer layer |
| Bare `null` (no concrete source type) $\to$ `?T` | Constructs the outer absent state of the target optional |
| Plain success value $\to$ error-qualified type (`!E T`) | Success injection into the error-qualified return channel |
| Existing error value (`!E1 T`) $\to$ wider error row (`!E2 T`) | Requires explicit row embedding and error-payload mapping |
| `Any` with member requirements | Every invoked operation still requires a valid member origin and signature proof |

Both **acceptability checking** (static proof that the boundary permits the value) and **concrete value conversion** (producing the actual target representation) must hold simultaneously. Proving a propositional property alone never manufactures the representation needed to pass a value.

## Common Examples

### Generic Identity vs. `Any` Pass-Through

Signatures can either preserve an explicit input-to-output type relationship (`T -> T`) or accept/return `Any` with call-site instantiation:

```flurry
fn identity(value: T) -> T
where T
{
    value
}

fn pass_through(value: Any) -> Any {
    value
}

test {
    let integer: u32 = identity(7);
    let flag: bool = identity(true);
    let forwarded_integer: u32 = pass_through(integer);
    let forwarded_flag: bool = pass_through(flag);

    println("integer: {}", forwarded_integer);
    println("flag: {}", forwarded_flag);
}
```

Output: `integer: 7`, `flag: true`. `identity` states the equality contract explicitly in its signature; `pass_through` instantiates cleanly at each concrete call site to deliver `u32` and `bool` without boxing either value into a uniform runtime container.

### Target-Driven Branch Checking with Optional Injection

When a return type provides a target context (`?u32`), each branch checks directly against that target:

```flurry
fn selected_limit(enabled: bool) -> ?u32 {
    if enabled {
        8
    } else {
        null
    }
}

test {
    selected_limit(true) match {
        limit? => println("limit: {}", limit),
        null => println("disabled"),
    }

    selected_limit(false) match {
        limit? => println("limit: {}", limit),
        null => println("disabled"),
    }
}
```

Output: `limit: 8`, `disabled`. Because both branches know the expected target is `?u32`, `8` performs success injection into `?u32` and `null` constructs the absent value. This does **not** mean heterogeneous branches automatically synthesize optional types in the absence of a target context.

### Diverging Branch (`return`) vs. `void` Branch in Target-Free Joins

```flurry
fn clamp_positive(x: i32) -> u32 {
    -- Branch 1 diverges (`NoReturn`); Branch 2 completes normally with `u32`.
    -- Join type is `u32` (not widened to `Any`, and without asserting `NoReturn == u32`).
    let valid: u32 = if x < 0 {
        return 0;
    } else {
        x.as(u32)
    };
    valid
}

fn void_is_normal(flag: bool) {
    -- Branch 1 completes normally with `u32`; Branch 2 completes normally with `void`.
    -- Because `void` is NOT divergence, the target-free join widens to `Any`.
    let joined = if flag {
        42u32
    } else {
        println("nothing")
    };
    -- `joined` has description `Any` (cannot be used as `u32` without a valid unified contract).
}
```

### Rejected Example: Unconstrained Member Access on `T` or `Any`

Naming a generic type parameter `T` (or writing `Any`) never grants access to arbitrary methods or fields:

```flurry
fn unspecified_length(value: T) -> usize
where T
{
    -- Compile error: no trait bound or structural contract establishes `len` on `T`.
    value.len()
}
```

To make this valid, either constrain `T` with a trait providing `len` (`where T :- HasLen`) or inspect a concrete type via a compile-time function that legally observes its structure. Replacing `T` with `Any` does not supply the missing member contract.

## Key Differences from Rust, Zig, C, and C++

- **Rust generics and C++ constrained templates:** Both check generic operations against declared parameter constraints, providing the closest model for Flurry's `where` bounds. See [Rust Reference: Generic Parameters](https://doc.rust-lang.org/reference/items/generics.html) and [Type System Overview: Key Differences](index.md#key-differences-from-rust-zig-c-and-c).
- **C `void*`:** C's `void*` erases type information into an untyped pointer requiring manual runtime protocols to reinterpret bytes; it does not correspond to Flurry's `Any`, which instantiates statically at call sites with full representation checking.
- **Zig `anytype`:** Zig's `anytype` is a useful comparison for call-site-inferred parameter types, but Zig defers body checking until monomorphization and does not share Flurry's bidirectional branch-join rules, `defer` signature staging, or definition-site checking discipline.

## Runtime Implementation Guide

For every instantiated function, the backend must determine the concrete primary representation and required runtime environment for each parameter and return value.

If a specialized instance still contains heterogeneous runtime branches (for example, joined under `Any`), the compiler must verify that downstream uses have a formally defined unified delivery representation:

- Proving that both branches implement a `Display` trait satisfies only the **capability** side of the contract; runtime execution still requires a concrete calling convention, receiver adaptation, and value representation (such as an explicit `dyn Display` interface conversion).
- Implementations must **never** synthesize an unspecified boxed dynamic object solely from a boolean trait satisfaction fact.

## Compiler Implementation Guide

Structure bidirectional type checking as two entry points—**target-free synthesis** and **target-guided checking**—sharing a single underlying semantic rule set:

1. **Propagate targets downward:** Target-guided checking pushes the expected target type into sub-expressions and branch arms before evaluating numeric defaults.
2. **Track per-branch facts and conversions:** Check each control-flow branch in its own path fact environment, recording exact conversion/injection actions rather than discarding them.
3. **Strict target-free joins:** Combine normally completing branches using same-type equality or `Any` fallback; never treat unproved equality (`Unknown`) as same-type.
4. **Separate fact joins from type joins:** Facts surviving past a control-flow join must hold on **all** reachable predecessor paths; joining branch types never substitutes for intersecting path facts.
5. **Preserve member origins across instantiation:** Substitute instantiation arguments at instantiation boundaries while retaining every member origin resolved at the definition site.
6. **Verify full delivery readiness:** Before code generation, validate concrete layouts, runtime environments, call entry points, and postcondition contracts.

Diagnostics must clearly distinguish **"this operation lacks supporting evidence"** (missing trait bound, refinement, or structural fact at the definition site) from **"these known branches lack a unified delivery representation"** (heterogeneous `Any` join reaching a concrete runtime boundary). Both errors can arise near `Any`, yet they require completely different user fixes:

| Diagnostic Class | Typical Trigger | Recommended Fix |
|---|---|---|
| **Missing operation evidence** | Calling `value.len()` on unconstrained `T` or `Any` | Add a trait bound (`where T :- HasLen`), refinement, or compile-time structural branch |
| **Missing unified delivery representation** | Heterogeneous `if`/`match` branches joined to `Any` returning into a concrete runtime slot | Supply an explicit target type (`?T`, `enum`, `dyn Trait`) or unify branch result types |
| **Stage violation in `defer`** | Referencing a runtime parameter or calling a runtime `fn` inside a `defer` type computation | Move the input to `comptime` or encode runtime identity via `quote` without reading runtime contents |
| **Missing inference evidence** | Omitting `<T>` when all domains mentioning `T` are still deferred | Pass explicit `<T>` or provide a formed parameter/return context |

### Fact Join vs. Type Join Verification Rule

When merging control-flow paths after an `if` or `match`, type synthesis and propositional fact propagation obey separate lattice operations:

- **Type join:** Same proved type `T` stays `T`; differing normally completing types widen to `Any`; diverging branches (`NoReturn`) do not widen sibling types, whereas `void` counts as a normal result.
- **Fact join:** Only propositions established on **every** reachable predecessor path survive past the join point. A refinement or pattern fact established inside a single branch never leaks out past the join unless every other normally completing branch establishes it too.
