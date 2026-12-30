# Comptime Functions, Purity, and Normal Forms

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/comptime/purity-and-normal-form.md)

## Overview

Compile-time functions (`comptime fn`) use ordinary imperative and functional computation to produce values and types needed by the compiler. When a given call evaluates depends on when its required inputs become concrete—not on a separate, restricted expression sub-language.

This chapter specifies three closely linked pillars of Flurry's compile-time function model:

1. **Stage-typed `comptime` functions and `comptime` parameters**, which separate compile-time execution from runtime execution while enabling staged specialization of runtime functions.
2. **The `pure` commitment on `comptime` functions**, which declares deterministic input-to-output dependence for result reuse without altering execution stage or guaranteeing termination.
3. **Normal-form head definitions (`pure comptime fn Head<...> -> Type`)**, whose applications preserve nominal head identity and explicit arguments instead of unfolding their function bodies into structural aliases.

---

## Syntax

Non-terminals `parameter`, `result`, `clauses`, `expr`, and `block` reuse the [Global Grammar](../grammar/syntax).

```text
comptime_function            -> pure? comptime fn id(parameter*) (-> result)? clauses? (block | (= expr))
normal_form_head_def         -> pure comptime fn id<parameter*> (-> result)? clauses? (block | (= expr))
normal_form_head_application -> expr<argument*>
comptime_parameter           -> comptime parameter
optional_decl_clause         -> .id : expr = expr
defer_expr                   -> defer expr
```

Syntactic distinctions to note:

- **Angle brackets in definitions:** In Flurry, `<...>` in a function declaration belongs *exclusively* to normal-form head definitions (`pure comptime fn Name<...> -> Type`). Ordinary generic functions, structs, enums, and traits declare type and value parameters in `where` clauses.
- **Individual `comptime` parameters:** Prefixing a parameter of an ordinary runtime function with `comptime` requires a compile-time argument for that parameter without converting the whole function into a `comptime fn`.
- **Optional clause parameters:** Optional parameters take the form `.id: Type = default_expr`; the `= default_expr` initializer is always mandatory.

---

## Normative Semantics

### `comptime` Functions and `comptime` Parameters

1. **Dedicated execution stage:** A `comptime fn` executes exclusively at compile time. Every operation inside its body must be valid in the `comptime` stage (for instance, pointer types `*T` and `.ref`/`.*` are rejected, and runtime-only functions cannot be invoked). Passing compile-time constants to an ordinary `runtime` function never circumvents the callee's stage requirement.
2. **Staged runtime functions:** An ordinary `runtime` function may accept one or more `comptime` parameters. Concrete values for those parameters drive instantiation (such as selecting `inline if` branches or unrolling `inline for` loops). In the generated runtime instance, `comptime` parameters are erased from the runtime calling convention while remaining parameters and residual runtime operations are preserved.
3. **Two-phase checking:** A `comptime fn` body is checked under the `loose` regime during `normalization`, and undergoes concrete `instantiation` and execution once its arguments are supplied.

### The `pure` Commitment on `comptime` Functions

A `pure comptime fn` must deliver a result determined by its complete inputs with no other observable change. The compiler checks this contract even when reuse is disabled. Managed reads such as feature lookups record the selected value or its absence. Changing a caller's receiver, capture or alias is forbidden, even if later restored. A fresh list or closure may be updated locally. Returning a frozen result preserves internal sharing and isolates separate materializations.

Check all permitted paths without executing unselected effects. Summarize reads, writes, failures, outward actions and callback invocations relative to parameters and captures. Substitute actual arguments at each call. A checked helper can update fresh local state even if it has no independent reuse privilege. Storing a callback checks capture initialization. Invoking it needs a sufficient contract or a concrete checked target. Unknown host operations remain opaque. Solve recursive groups conservatively and discharge residual obligations before relying on a specialization. A required but unproved promise is an error.

Check the function body on prepared inputs. When checking a call expression, also account for domain formation, arguments, defaults and cleanup in the required order. Resume a suspended preparation at its next operation. A new call prepares fresh state. Check generators and splice operands at comptime, preserving the obligations of quoted runtime code. Check default methods, overrides and generated implementations against the selected contract without restarting lookup.

Ordinary error results are answers. Required failures such as division by zero remain observable even when a result is unused. Emitting warnings, publishing definitions or invoking an external tool requires ordinary `comptime fn`. Discarded candidate trials cannot publish these actions. Purity supplies neither termination nor new PTC axioms.

| Property | Guaranteed by `pure comptime fn`? | Notes |
|---|---|---|
| Executes at `comptime` | Yes | Determined by `comptime fn`, not by `pure`. |
| Deterministic result | Checked | Account for managed inputs as well as explicit arguments. |
| Termination / totality | **No** | General recursion is allowed; resource budgets bound execution. |
| Permission to unfold normal-form head | **No** | Normal-form opacity is invariant regardless of `pure`. |
| Adds logical axioms to PTC | **No** | PTC accepts only well-formed propositional contracts. |

### Normal-Form Heads, Opacity, and Clause Parameters

Normal-form head definitions (`pure comptime fn Head<...> -> Type`) are the foundation of Flurry's nominal type constructors and opaque type-level applications.

1. **Strict head opacity:** A normal-form application `Head<arg1, arg2, ...>` preserves its head identity (`Head`) and evaluated argument values. The compiler **never** unfolds `Head`'s body to simplify `Head<T>` into its return expression. Even when every argument is concrete and `Head` is marked `pure`, angle-bracket application does **not** collapse into ordinary function evaluation.
2. **Naming convention:** Normal-form heads returning `Type` follow `PascalCase` type naming conventions.
3. **Contrast with ordinary `comptime` calls:** Calling an ordinary `comptime fn` with parentheses `f(args)` has execution semantics—when inputs are ready, the compiler executes the body and yields the returned value. Angle-bracket application `Head<args>` follows normal-form identity semantics instead.
4. **Transparency of `typealias`:** A `typealias` introduces another name for its target without changing identity. If `typealias Alias = Identity<i32>`, resolving `Alias` yields `Identity<i32>` with its head intact—it never unfolds `Identity`'s body to `i32`.
5. **Real expression arguments:** Arguments inside `<...>` are real typed Flurry expressions checked and evaluated under normal stage rules, never raw token substitutions.
6. **Uniform comptime-value parameters (no special-case NF slots):** Every normal-form parameter receives an ordinary `comptime` value matching its declared type:
   - `meta.List<Type>` and `meta.List<bool>` obey the exact same parameter binding, type checking, evaluation, substitution, and identity rules; holding `Type` elements does **not** make a parameter a special-case NF category.
   - Earlier `Type` parameters can determine the element type of subsequent list or dependent parameters, and each element is checked against the substituted element type.
   - Built-in `Tuple` (`pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin`) follows this exact generic mechanism. Its name and compiler layout view never bypass standard parameter binding, value checking, or normal-form head identity.
7. **Clause parameters vs. macro expansion:** Parameterization on functions, structs, enums, and traits is expressed with `where` clauses. The compiler validates operations at definition time using clause constraints and substitutes concrete inputs at instantiation; clauses never license textual body duplication that skips definition-site checking.

### Comparing Ordinary `comptime fn` Calls vs. Normal-Form Head Applications

Because both forms start with `pure comptime fn` and may return `Type`, their semantic differences are fundamental and worth contrasting side by side:

| Property | Ordinary Call `f(args)` | Normal-Form Application `Head<args>` |
|---|---|---|
| Declaration syntax | `pure? comptime fn f(params) -> R { ... }` | `pure comptime fn Head<params> -> Type { ... }` |
| Evaluation when inputs are concrete | Executes `f`'s body and returns the computed value (which may be a `Type`). | **Never** unfolds `Head`'s body; preserves `(Head, evaluated_args)` as a nominal normal form. |
| Type equality | Two calls returning `i32` both equal `i32`. | `Head<i32>` equals `Head<i32>` only; `Head<i32> != i32` even if `Head`'s body returns `i32`. |
| Effect of `typealias A = ...` | Aliases the returned `Type` value. | Aliases the preserved `Head<args>` application without unfolding `Head`. |
| Pattern matching (`inline if T is ...`) | Matches against the returned `Type`'s structure. | Matches against `Head` declaration identity and explicit arguments (`Head<X, Y>`). |
| Role of `pure` | Checked determinism and absence of outward actions. | Required syntactically on normal-form heads; does **not** grant permission to unfold the body. |

```flurry
-- 1. Normal-form head: preserves opaque head identity `Wrapper<i32>`.
pure comptime fn Wrapper<T: Type> -> Type {
    T
}

-- 2. Ordinary comptime function returning `Type`: executes its body to yield `i32`.
pure comptime fn unwrap_or_i32(comptime use_u64: bool) -> Type {
    if use_u64 { u64 } else { i32 }
}

typealias OpaqueInt = Wrapper<i32>;
typealias PlainInt = unwrap_or_i32(false);

fn accept_plain(x: i32) -> PlainInt {
    -- Valid: `unwrap_or_i32(false)` executed and produced `i32`.
    x
}

-- Rejected: `Wrapper<i32>` is an opaque normal-form head, NOT equal to `i32`.
-- fn reject_opaque(x: i32) -> OpaqueInt {
--     x
-- }
```

### Uniform Normal-Form Parameters: `meta.List<Type>` and Dependent Lists

Normal-form parameters receive ordinary `comptime` values strictly according to their declared parameter types—never special-cased compiler parameter slots. When an earlier `Type` parameter governs a later list parameter, each element is checked against the substituted element type:

```flurry
pure comptime fn TaggedList<Elem: Type, values: meta.List<Elem>> -> Type {
    Elem
}

typealias BoolFlags = TaggedList<bool, [true, false, true]>;
typealias TypeRow = TaggedList<Type, [u8, u16, u32]>;

-- Rejected: element `1` does not match `Elem = bool`.
-- typealias BadFlags = TaggedList<bool, [true, 1]>;
```

`BoolFlags` and `TypeRow` pass through the exact same parameter binding, value checking, substitution, and normal-form identity machinery. `meta.List<Type>` is simply `meta.List<Elem>` instantiated at `Elem = Type`—it is never given bespoke parsing, special NF slots, or privileged identity rules. Built-in `Tuple` (`pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin`) follows this exact universal mechanism.

### Optional Clause Parameter Defaults

Optional clause parameters (`.name: T = default_expr`) obey a deliberate evaluation rule distinct from runtime optional parameters:

1. **Eager normalization by default:** An optional clause parameter's default expression executes directly during `normalization` and is **not** required to be `pure`.
2. **Explicit deferral with `defer`:** When a default expression depends on earlier parameters whose values are not known until application/instantiation time, it **must** be wrapped explicitly in `defer`. Depending on an unknown earlier parameter does not silently defer the default without `defer`.
3. **Contrast with runtime optional parameters:** Runtime optional parameters require `P3` stable observation and finite completion on valid entry (see [Parameters](../functions/parameters.md)). That runtime rule does not override this section's `comptime` default evaluation rule.
4. **Call-site metadata separation:** Call-site metadata (source location, caller context) is passed through the separate `implicit` parameter mechanism rather than simulated with optional clause defaults.
5. **Lexical scoping:** Name resolution inside a default expression follows standard parameter and lexical scope rules; `defer` never grants extra visibility.
6. **Dependent defaults inside parenthesized/bracketed parameter lists:** Within delimited parameter lists, default expressions may directly construct aggregates, and earlier value parameters may determine the type of later defaults:

```flurry
struct Config where enabled: bool {
    flag: bool,
}

pure comptime fn Packet<
    .enabled: bool = true,
    .value: Config<enabled> = defer Config<enabled> { flag: enabled }
> -> Type {
    bool
}

typealias DefaultPacket = Packet<>;
typealias DisabledPacket = Packet<.enabled = false>;
typealias OverridePacket = Packet<.value = Config<true> { flag: false }>;
```

Trace of the three applications above:

- `Packet<>` uses `.enabled = true`, then evaluates the deferred default `Config<true> { flag: true }`.
- `Packet<.enabled = false>` binds `.enabled = false`, then evaluates the deferred default `Config<false> { flag: false }`, matching the concrete type `Config<false>`.
- `Packet<.value = Config<true> { flag: false }>` supplies `.value` explicitly, so the default constructor for `.value` is **never executed**; both explicit and default paths must still satisfy the concrete `Config<enabled>` instance identity.
- In all three cases, `Packet<...>` retains its normal-form head `Packet` and does **not** unfold its body to `bool`.

#### Rejected Dependent Default and Override Patterns

```flurry
-- Rejected: explicit `.value` has type `Config<true>`, which does not match
-- the substituted parameter type `Config<false>` when `.enabled = false`.
-- typealias BadMismatch = Packet<
--     .enabled = false,
--     .value = Config<true> { flag: true }
-- >;

-- Rejected: optional clause parameter `.flag: bool` without `= default` is invalid;
-- optional parameters always require an explicit default expression.
-- pure comptime fn MissingDefault<.flag: bool> -> Type { bool }
```

#### Evaluation Rules Summary for Optional Clause Defaults

| Default Expression Kind | Wrapped in `defer`? | When Evaluated | Purity Required? |
|---|---|---|---|
| Independent expression (e.g., `true`, `compute_default()`) | No | Directly during `normalization` | **No** |
| Depends on earlier parameters (e.g., `Config<enabled> { flag: enabled }`) | **Yes** (mandatory) | Upon application/instantiation, only if caller omits that parameter | **No** |
| Explicitly overridden by caller | Either | **Never evaluated** for that application | N/A |
| Runtime optional parameter default (for comparison) | N/A | Runtime entry (requires `P3` stable observation & finite completion) | `P3` |

### Resource Budgets and Failure

Because general `comptime` computation permits arbitrary recursion, termination is not guaranteed. Toolchains may enforce distinct resource budgets for comptime interpretation and comptime invocation. Whenever a required evaluation exhausts its budget, compilation must fail cleanly with a diagnostic; the compiler may never continue generating instances from an incomplete or fabricated result.

```flurry
-- `pure` commits that the result depends solely on `n`; it does NOT prove termination.
pure comptime fn collatz_steps(n: Integer) -> Integer {
    var cur = n;
    var steps: Integer = 0;
    while cur > 1 {
        if cur % 2 == 0 {
            cur = cur / 2;
        } else {
            cur = cur * 3 + 1;
        }
        steps = steps + 1;
    }
    steps
}

-- Terminates within budget:
const SMALL_STEPS = collatz_steps(27);
```

If an input causes a `comptime` function—even one marked `pure`—to loop indefinitely or exceed the step/memory budget, compilation aborts with a budget-exhaustion diagnostic and never caches a partial result or falls back to runtime execution.

---

## Common Examples

### Pure Compile-Time Value Function

```flurry
pure comptime fn square(value: Integer) -> Integer {
    value * value
}

const AREA = square(12);
```

`AREA` initializes to `144`. The `pure` annotation commits that `square`'s output depends solely on `value`, enabling memoization across repeated calls with equal inputs while still actually performing the multiplication when uncached.

### Preserving Normal-Form Type Identity

```flurry
pure comptime fn Identity<T: Type> -> Type {
    T
}

typealias Element = Identity<i32>;

fn keep_element(value: Element) -> Element {
    value
}
```

`Element` resolves to the normal-form application `Identity<i32>`. `keep_element` accepts and returns `Element` using the identity relationship declared in its signature. Even though `Identity`'s body returns `T`, `Element` is **not** equal to `i32`:

```flurry
-- Rejected: `Identity<i32>` does not unfold to `i32`.
-- fn bad_coerce(x: i32) -> Element {
--     x
-- }
```

For ordinary parenthesized `comptime fn` calls that *do* execute their body to return a computed `Type` value, see [Parameter Stages and Clauses](../functions/comptime_fn.md).

### Runtime Function Parameterized by a `comptime` Parameter

```flurry
fn choose(comptime left_side: bool, left: i32, right: i32) -> i32 {
    inline if left_side {
        left
    } else {
        right
    }
}
```

Instantiating `choose(true, a, b)` erases `left_side` and produces a runtime function `(i32, i32) -> i32` returning its first argument. Having a `comptime` parameter does not convert `choose` into a `comptime fn`.

### Normal-Form Application with Named `meta.List<Type>` Arguments

When an existing `meta.List<Type>` value is already in hand, pass it directly via named assignment (such as `Tuple<.Es = Es>`) rather than spreading and re-collecting (`Tuple<...Es>`) unless element-wise splicing or concatenation is specifically required:

```flurry
pure comptime fn RecordRow<...Fields: meta.List<Type>> -> Type {
    Tuple<.Es = Fields>
}

pure comptime fn wrap_pair() -> Type {
    let fields: meta.List<Type> = [u32, bool];
    RecordRow<.Fields = fields>
}
```

Both `RecordRow` and `Tuple` bind `Fields`/`Es` as ordinary `meta.List<Type>` comptime values under the same universal rules.

---

## Design Comparison Across Systems Languages

| Language | Comparable Mechanism and Key Architectural Difference |
|---|---|
| Rust | `const fn` bodies are constrained to constant-expression rules verified by the compiler; Flurry's `pure` on `comptime fn` is a checked contract for deterministic results, separate from execution stage. ([Rust `const fn`](https://doc.rust-lang.org/reference/const_eval.html#const-functions)) |
| Zig | Ordinary functions can be invoked at compile time via `comptime` calls; Flurry explicitly separates `comptime fn` from `runtime` `fn` and adds opaque normal-form heads. ([Zig Compile-Time Expressions](https://ziglang.org/documentation/master/#Compile-Time-Expressions)) |
| C11 | Lacks type-returning compile-time functions; type construction relies on `typedef`, macros, or external code generators. ([C11 Draft §6.7.8, §6.10](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)) |
| C++ | Type computations use alias templates and member types inside templates; Flurry's `comptime` functions return first-class `Type` values and preserve normal-form heads explicitly. ([C++ Alias Templates](https://eel.is/c++draft/temp.alias)) |

---

## Runtime Implementation Guidelines

1. **Erase `comptime` inputs:** Concrete runtime instances omit `comptime` parameters from their runtime ABI parameter list.
2. **Preserve runtime signatures and work:** Remaining runtime parameters, return values, and residual runtime operations execute normally.
3. **Cross-stage delivery via `Splice`:** When a `comptime` function's result enters runtime data flow, handle it according to the target type's [Splice contract](./quoting-and-splicing.md) rather than assuming arbitrary compile-time values can be dropped directly into static read-only memory.

### Runtime Invariants

- Target executables never invoke the `comptime` engine at runtime to finish computing required clause arguments.
- The runtime performance cost of a function comes solely from its compiled runtime instance, never directly from a `pure` marker on a `comptime` helper.

---

## Compiler Implementation Guidelines

### Preserving Normal Forms

1. Recognize normal-form head applications (`Head<args>`) and record the head's declaration identity alongside its arguments; type-check and evaluate each argument expression according to normal rules.
2. Keep the application intact in normalized IR. Never inline or substitute `Head`'s body, even when all arguments are concrete values.
3. When resolving a `typealias`, unwrap to its target; if the target is a normal-form application, preserve it unchanged.
4. Type equality, pattern matching, and trait implementation resolution consult the preserved head, explicit arguments, and declared contracts—never ad-hoc equations extracted from the head's body.

Consequently, `Identity<T>` and `T` share no implicit equality in normalized IR: the compiler neither merges them nor transfers `T`'s methods or traits onto `Identity<T>`. This opacity rule is entirely independent of whether `pure` call results are cached.

### Ordinary Function Execution

For parenthesized `comptime fn` calls (distinct from preserved normal-form applications):

1. During `normalization`, check the function signature, immediately evaluable expressions, and contracts, retaining dependencies on unknown inputs.
2. Lower standalone `comptime` functions to engine bytecode and wire their inputs, results, and diagnostics into the query graph.
3. On invocation, bind concrete `comptime` inputs, run the bytecode VM, and return either the resulting value or a structured failure.
4. For ordinary `runtime` functions with `comptime` parameters, bind the `comptime` inputs and emit the specialized runtime instance without attempting to execute body operations that depend on runtime parameters.

For the shared semantics of comptime interpretation and invocation, see [Normalization and Instantiation: Two Execution Backends](./normalization-and-instantiation.md#two-execution-backends-with-identical-semantics).

### Result Reuse, `ComptimeEq`, and `ComptimeHash`

Compile-time values participating in query memoization must have comptime-phase equality and hashing (`meta.ComptimeEq` / `meta.ComptimeHash`). Every query cache must maintain five invariants:

1. **Sufficient key discrimination:** Query identity and recorded input dependencies must distinguish every distinct cached computation.
2. **Collision safety:** `hash` locates candidate entries only; collisions must always be resolved with `eq`.
3. **Semantic compatibility:** Key equality must imply observational equivalence for the cached query—never reuse a cached result across two inputs that the computation can distinguish.
4. **Non-reentrant key formation:** Executing `eq` or `hash` to form a cache key must not recursively demand the same unformed key; implementations provide dedicated internal entry points for key comparison.
5. **Complete invalidation and diagnostics:** A `pure` annotation never waives diagnostic replay, dependency invalidation, or accurate input-binding tracking.

These are architectural invariants rather than a mandate for a single physical key layout. Queries containing impure steps cannot be cached globally merely because their return type implements equality and hashing; doing so would suppress required side effects or diagnostics.

#### Query lookup and logical cost

1. Validate the declaration, formed signature, substitutions, selected witnesses, context, limits and observed dependencies. Validate controlling reads first and abandon the old path on change. Replace observations even if the answer stays equal. A missing record cannot certify an empty read set.
2. Use the bound `ComptimeHash` and `ComptimeEq` only with ready checked implementations on isolated snapshots. Give optional probes a separate bounded compiler budget. On re-entry, waiting, probe failure or exhaustion, discard the probe and evaluate normally. Probes may publish no effects or waits. Explicit source calls incur ordinary costs and failures.
3. Require indistinguishable frozen inputs, including order, binding identities and sharing. Two maps with the same entries in reverse insertion order may compare equal yet return different `keys()`. Narrow the comparison only with proof covering results, dependencies, failures and cost.
4. Charge each logical invocation once as on an uncached run. For a ten-step body, nine steps fail and ten succeed regardless of bucket contents. If remaining depth, memory or steps may change the first failure, evaluate directly unless exact replay is possible.
5. Publish an answer together with fresh observations, including child dependencies on hits. Rebind diagnostics per use. Cancellation of one reader leaves other readers running. A task hit must restore the requested artifacts, associations, conformance evidence and dependencies after checking authorization. A check alone cannot satisfy a build. Discard partial outputs on failure. Apply these requirements through enclosing queries, resident requests and versioned package images.

### Budgets and Failure Paths

The executor must distinguish three non-success outcomes:

1. **Input not yet available:** May legitimately wait behind a permitted deferral boundary.
2. **Programmatic compile error:** Must fail compilation and never enter the cache as a valid result.
3. **Resource budget exhaustion:** Must fail compilation with diagnostic context and never enter the cache or fall back to runtime execution.

General recursion has no uniform finite execution bound. A failure confined to optional optimization never becomes a source-level budget error.
