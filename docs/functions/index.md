# Functions and Closures

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/functions/index.md)

## Introduction

A function establishes an explicit computational interface: the caller supplies inputs, the function uses those inputs under agreed preconditions, and the function delivers a result along with any remaining resource obligations. Reading a Flurry function interface therefore requires looking beyond parameter types and return types alone—it requires knowing **when** each input becomes available, **what environment** the computation needs, **which effects or errors** may occur, and **what cleanup or validity responsibilities** remain after the call exits.

A closure lets a computation leave its creation site together with the local values it depends on. In Flurry, **creating the environment**, **invoking the body**, and **cleaning up the environment** are three distinct moments in time. Separating these three moments explains why a callback can safely capture a snapshot of a numeric value and outlive its enclosing scope, yet cannot carry an invalidated pointer to a local stack variable after that variable has been destroyed.

### Reading Roadmap

This chapter is organized as a progressive specification. Each sub-chapter addresses one slice of the function and closure model using concrete running examples:

| Reader Goal | Sub-Chapter | Running Examples |
|---|---|---|
| Define functions and understand the full lifecycle of a call | [Definitions, Calls, and Returns](calls-and-returns.md) | Byte decoding, receiver mutation, call-preparation failure and cleanup |
| Design positional, named, default, and collector interfaces | [Parameters and Defaults](parameters.md) | Pagination configs, heterogeneous tuples, attribute bags, direct supply |
| Connect call-site syntax to parameter protocols | [Parameter Elaboration](parameter-elaboration.md) | Comparators, `post do`, nested tactic lambdas, `implicit` inputs |
| Separate type inputs, compile-time inputs, and runtime inputs | [Parameter Stages and Clauses](comptime_fn.md) | Array interfaces, compile-time selection, normal forms, ordinary execution |
| Specify preconditions, postconditions, and permitted behaviors | [Function Contracts and Effects](contracts-and-effects.md) | Safe division, state mutation, error propagation, effect handling |
| Create callbacks and choose what to capture | [Lambdas and Captures](lambdas.md) | Value snapshots, pointer observation, explicit cloning, field delivery |
| Determine whether a callback can still be called and how it ends | [Closure Environments, Invocation, and Cleanup](closure-environments.md) | Repeatable reads, one-shot delivery, uninvoked cleanup, escaping closures |
| Accept, forward, or return environment-carrying callbacks | [Function Values and Higher-Order Interfaces](higher-order-functions.md) | Dynamic selection, complete environment forwarding, callback composition |
| Determine when evaluation and code expansion take place | [Inline and Quote Functions](inline-and-quote.md) | Single evaluation of ordinary arguments, contextual access, post-expansion cleanup |
| Reuse signatures, bodies, and test contexts | [Function Templates and Test Templates](templates.md) | Checked request handlers, multiple bodies, test resource cleanup |
| Dispatch different input shapes to distinct bodies | [Function-Level Patterns and Distributed Definitions](pattern-functions.md) | Command dispatch, multi-parameter patterns, binding direction in quoted arms |

### Document Conventions

Each sub-chapter presents normative rules first, followed by complete, self-contained examples together with their observable behavior. Code blocks labeled **Rejected** are read independently as negative test cases—they do not belong to the same program as adjacent valid examples. Whenever a later code block relies on declarations introduced earlier in the same document, that dependency is stated explicitly.

## Syntax

The core surface grammar for functions, calls, lambdas, closure types, quote functions, and template instances is:

~~~text
function -> pure? comptime? inline? (unsafe | spec | verified | atomic)? fn id(parameter*) (-> result)? clauses? (block | (= expr))?
application -> expr(argument*)
lambda -> |anchored_parameter*| (-> expr)? expr
closure_type -> %closure_context expr
closure_context -> expr | { environment_binding* }
environment_binding -> id : expr (= expr)?
result -> (id :)? expr
quote_function -> quote fn id(parameter*) (-> result)? clauses? (block | (= expr))?
template_instance -> fn id use expr block
    | quote fn id use expr block
~~~

Parameter roles (`lambda`, `implicit`, `quote`, `catch`, optional defaults, and variadic collectors), function modifiers, and `where` clauses are specified in their dedicated sub-chapters and in the [Global Grammar](../grammar/syntax). Calling-convention ABIs are specified through typed attributes rather than dedicated ABI keywords—for example, `^attrs.abi(.c)` attaches the C ABI to a function declaration.

### Modifier Quick Reference

The prefix modifiers on a `fn` declaration belong to distinct semantic axes and appear in a fixed syntactic order:

| Modifier | Axis | Normative Role | Primary Reference |
|---|---|---|---|
| `pure` | Purity / normal form | Restricts side effects and enables normal-form type-level usage for `pure comptime fn` | [Parameter Stages and Clauses](comptime_fn.md), [Function Contracts and Effects](contracts-and-effects.md) |
| `comptime` | Stage | Declares a compile-time function whose parameters and evaluation live in the compile-time stage | [Parameter Stages and Clauses](comptime_fn.md) |
| `inline` | Execution / specialization | Controls inlining semantics without changing ordinary argument evaluation count or order | [Inline and Quote Functions](inline-and-quote.md) |
| `unsafe` / `spec` / `verified` / `atomic` | Safety & verification mode | Selects the proof/safety obligations and verification tier for the function body | [Function Contracts and Effects](contracts-and-effects.md) |
| `quote` | Code construction | Declares a deterministic code-splicing function (`quote fn`), distinct from `comptime fn` | [Inline and Quote Functions](inline-and-quote.md) |
| `use` | Template instantiation | Instantiates a function or quote-function template with a concrete body block | [Function Templates and Test Templates](templates.md) |

## Formal Definition

### From Interface to Result

An ordinary runtime function call executes a deterministic, well-ordered sequence of phases from argument preparation through body exit:

| Phase | Action | Ordering Rule | Ownership & Failure Semantics |
|---|---|---|---|
| 1. Target Acquisition | Evaluate the callee expression; for method calls, acquire the receiver first | Strictly before all explicit arguments | If target or receiver evaluation exits early, no argument expressions execute |
| 2. Explicit Arguments | Evaluate every explicit runtime argument expression | Left-to-right in **source order**, each evaluated exactly once | Named arguments `.name = expr` reroute the binding slot only; they never alter source evaluation order |
| 3. Missing Inputs | Compute omitted `implicit` and `optional` runtime inputs | Parameter **declaration dependency order** | Defaults and implicit suppliers may depend on earlier acquired parameters; failures clean up already acquired inputs |
| 4. Delivery & Entry | Transfer prepared values into parameter slots and verify preconditions | After all required inputs succeed | `Copy` values duplicate while keeping the source intact; non-`Copy` values move ownership responsibility |
| 5. Body & Exit | Execute body; exit via tail expression, `return`, error, or effect | Normal return or early exit | Every exit path cleans up remaining live local obligations; returned pointers or closures must carry validity evidence |

Two foundational invariants hold throughout this lifecycle:

1. **Single evaluation of ordinary arguments**: Every ordinary runtime argument expression is evaluated once before entering the body, even if the parameter is unused in the body or the call is later inlined or specialized.
2. **Complete responsibility accounting**: Delivering a `Copy` value preserves the caller's source binding; delivering a non-`Copy` (`Once`) value moves cleanup responsibility to the callee. Normal result delivery, error propagation (`!`), optional propagation (`?`), and early `return` must all account for every live resource actually acquired up to the point of exit. Returning a pointer or a closure additionally requires delivering evidence that every object the returned value depends on remains valid after the function frame ends.

### Four Orthogonal Dimensions

Flurry separates function-interface properties into four independent dimensions. Confusing these dimensions leads to broken mental models; keeping them distinct makes complex signatures straightforward to read:

| Dimension | Question Answered | Concrete Examples |
|---|---|---|
| **Input Supply** | Who supplies this parameter, and by what syntax or protocol? | Positional arguments, `optional` defaults (`.x: T = expr`), `implicit` protocol supply, variadic tuple/attribute collection (`...args`) |
| **Stage** | Does this input hold a value now, or describe runtime code to run later? | `comptime` parameters, ordinary runtime parameters, `quote` code inputs |
| **Execution Strategy** | How does the generated program execute the function body? | Ordinary call, optimization/forced `inline`, deterministic `quote fn` splicing |
| **Behavioral Contract** | What is the function permitted to do, and what does it guarantee on exit? | `requires`, `ensures`, `outcomes`, closure environment obligations, error rows, algebraic effects, resource states |

#### Valid and Restricted Dimension Combinations

Although all four dimensions can appear together in a single signature, modifiers cannot be combined arbitrarily. The specification enforces strict structural boundaries between them:

| Combination / Construct | Allowed? | Normative Rule |
|---|---|---|
| `comptime` parameter inside a runtime `fn` | Allowed | Instantiates/specializes the runtime function at compile time while ordinary parameters still evaluate once at runtime |
| `lambda` call parameters with `optional` / `implicit` / variadic roles | **Rejected** | Lambda call parameter lists (`\|...\|`) accept **anchored parameters only** |
| Treating `quote fn` as a `comptime fn` | **Rejected** | `quote fn` is a deterministic code-splicing construct, not a compile-time value function |
| Expanding a type normal form because it accepts `comptime` arguments | **Rejected** | Applying a `pure comptime fn` that forms a type normal form keeps its normal-form head; it does not collapse into its body's return expression for type identity |
| Combining `implicit` with `comptime` or `quote` | Allowed | Supply protocol runs at elaboration time while preserving the parameter's stage (`comptime` value vs. contextual `quote` binding) |
| Combining `^attrs.abi(.c)` with ordinary runtime `fn` | Allowed | Specifies the boundary calling convention without exempting the function from stage, validity, or resource rules |

### Environment as Part of the Complete Interface

In Flurry, a closure's captured environment is an explicit component of its complete type rather than an erased implementation detail.

- **Plain function type `fn(A) -> R`**: Accepts only callables that require **no environment** (top-level functions, stateless methods, or non-capturing lambdas).
- **Environment-qualified function type `%c fn(A) -> R`**: Retains both the call signature `(A) -> R` and the environment context `c`.
- **Empty environment elimination**: When `c` is statically known to be empty (`%{}`), the qualification `%{} fn(A) -> R` can be eliminated to plain `fn(A) -> R`.
- **No implicit boxing or capture erasure**: A closure with a non-empty environment cannot be coerced into plain `fn(A) -> R` by silently heap-allocating an environment or discarding its captures. If an interface intends to accept capturing callbacks, it must either parameterize over the environment (`where c: Type.vars.Closure`) or declare the concrete environment context explicitly.

| Callable Type | Accepted Callables | Environment Storage | Coercible to `fn(A) -> R`? |
|---|---|---|---|
| `fn(A) -> R` | Top-level `fn`, non-capturing lambdas | None | Already plain `fn` |
| `%{} fn(A) -> R` | Callables with empty environment | Empty | Yes (empty qualification eliminated) |
| `%{ limit: u32 } fn(A) -> R` | Closures whose environment matches `{ limit: u32 }` | Inline/passed concrete fields | No (non-empty environment) |
| `%c fn(A) -> R` (`where c: Type.vars.Closure`) | Any callable with compatible signature and arbitrary environment `c` | Polymorphic over `c` (specialized or environment-passed) | Only when `c` instantiates to empty |

#### Type Equality vs. Runtime Identity and Contracts

Two closures sharing the exact same environment-qualified type `%c fn(A) -> R` do **not** necessarily represent the same runtime value or behavior:

1. **Distinct runtime values**: Two closures of type `%{ offset: u32 } fn(u32) -> u32` can hold different `offset` values (`10` vs. `25`).
2. **Distinct referenced objects**: Two closures capturing `*Counter` can point to completely different `Counter` instances in memory.
3. **Distinct post-call states**: One closure may preserve its environment for repeated calls while another consumes a non-`Copy` capture on its first invocation.
4. **Behavioral contract compatibility**: Substituting one callback for another requires satisfying not only the function type and environment type, but also any preconditions, effect rows, error rows, and post-call resource contracts required by the interface.

## Common Examples

### A Complete Environment-Qualified Interface

The following example computes a price quote using a caller-provided adjustment callback. The discount cap travels inside the callback's environment, and `quote_price` invokes the callback once:

~~~flurry
fn quote_price(price: u32, lambda adjust: %c fn(u32) -> u32) -> u32
where c: Type.vars.Closure
{
    adjust(price)
}

test {
    let discount: u32 = 10;
    let reduced = quote_price(80) do |price: u32| {
        if price < discount {
            0
        } else {
            price - discount
        }
    }
    let unchanged = quote_price(80, |price: u32| price);
    println("{} {}", reduced, unchanged);
}
~~~

Observable output: `70 80`.

Step-by-step execution:
1. In the first call, `discount` (`u32`, which is `Copy`) is copied into the closure environment when the callback is created during argument preparation. The comparison `price < discount` and subtraction `price - discount` do not execute until `quote_price` invokes `adjust(price)`.
2. In the second call, `|price: u32| price` captures nothing; its environment context `c` instantiates to empty `{}`.
3. Parameterizing the interface over `c: Type.vars.Closure` allows `quote_price` to accept both the capturing closure and the non-capturing lambda without heap allocation or erasure.
4. The `lambda` parameter marker on `adjust` designates it as the target slot for the trailing `post do` syntax in the first call.

#### Rejected Counter-Example: Passing a Capturing Closure to Plain `fn`

~~~flurry
-- Rejected: plain `fn(u32) -> u32` requires an empty environment.
-- A closure capturing `discount` cannot be implicitly boxed or stripped of its environment.
fn apply_stateless(price: u32, adjust: fn(u32) -> u32) -> u32 {
    adjust(price)
}

fn bad_capture() -> u32 {
    let discount: u32 = 10;
    apply_stateless(80, |price: u32| price - discount)
}
~~~

### Multiple Stages in a Single Interface

A single runtime function can accept compile-time parameters alongside ordinary runtime parameters. Here `use_first` selects which branch is generated at compile time, while `first` and `second` remain ordinary runtime parameters:

~~~flurry
fn choose(comptime use_first: bool, first: u32, second: u32) -> u32 {
    inline if use_first {
        first
    } else {
        second
    }
}

fn input(value: u32) -> u32 {
    println("input {}", value);
    value
}

test {
    println("chosen {}", choose(true, input(4), input(9)));
}
~~~

Observable output (in exact order):
~~~text
input 4
input 9
chosen 4
~~~

Why both `input(4)` and `input(9)` execute:
1. `use_first` is a `comptime` parameter, so `true` selects the `first` branch during instantiation.
2. `first` and `second` are ordinary runtime parameters—they are neither `quote` parameters nor `lambda` callbacks.
3. By the runtime call-order rule, every explicit runtime argument is evaluated once in source order before entering the instantiated body of `choose`.
4. The fact that the selected branch only reads `first` does **not** authorize eliding the observable side effects (`println`) of `input(9)`. To defer evaluation until a branch is chosen, the interface must explicitly use a callback (`fn() -> u32`) or a `quote` parameter.

#### Rejected Counter-Example: Supplying a Runtime Value to a `comptime` Parameter

~~~flurry
-- Rejected: `flag` is only known at runtime and cannot satisfy `comptime use_first: bool`.
fn dynamic_choose(flag: bool) -> u32 {
    choose(flag, 4, 9)
}
~~~

### The Three Moments of a Closure: Safe Capture vs. Escaping Local Pointer

This pair of examples contrasts capturing a value snapshot with attempting to return a closure whose environment depends on a destroyed local variable:

~~~flurry
-- Valid: `offset` is copied into the closure environment at creation time.
-- When `make_adder` returns, the environment owns its own `u32` copy and remains valid.
fn make_adder(offset: u32) -> %{ offset: u32 } fn(u32) -> u32 {
    |x: u32| x + offset
}

test {
    let add5 = make_adder(5);
    println("{}", add5(12));
}
~~~

Observable output: `17`.

~~~flurry
-- Rejected: the closure environment stores a pointer to local `local_offset`.
-- Exiting `dangling_adder` destroys `local_offset`, invalidating the returned closure's validity evidence.
fn dangling_adder(seed: u32) -> %{ ptr: *u32 } fn(u32) -> u32 {
    let local_offset = seed + 1;
    let ptr = local_offset.ref;
    |x: u32| x + ptr.*
}
~~~

Even though both closures are created inside a function and returned to the caller, the second is rejected because returning a closure requires delivering validity evidence for every object referenced by its environment.

## Key Differences from Rust, Zig, C, and C++

| Aspect | Flurry | C / C++ | Rust | Zig |
|---|---|---|---|---|
| Function pointers & context | Environment is part of the complete type (`%c fn(...) -> R`); empty environment reduces to `fn(...) -> R` | C passes raw function pointers paired with a separate `void*` context pointer ([C11 §6.7.6.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)) | `fn(...) -> R` covers non-capturing callables; capturing closures implement `Fn` / `FnMut` / `FnOnce` traits | Function pointers carry no implicit capture environment |
| Closure type identity | Compared by signature and environment context relation rather than unique nominal identity per expression site | Each C++ lambda expression produces a unique unnamed closure class type ([C++ lambda](https://eel.is/c++draft/expr.prim.lambda)) | Each closure expression has its own unique anonymous type ([Rust closure](https://doc.rust-lang.org/reference/types/closure.html)) | Closures are typically represented explicitly via structs and methods |
| Compile-time parameters & staging | Distinct `comptime` function category, runtime environment qualification, and parameter elaboration roles (`lambda`, `implicit`, `quote`) | Templates / `constexpr` / `consteval` operate through C++ template instantiation rules | Const generics and macros are separate mechanisms from ordinary parameter lists | `comptime` parameters specialize functions directly ([Zig functions](https://ziglang.org/documentation/master/#Functions)) |

In summary:
- In C, callbacks requiring state pair a function pointer with a separate context pointer ([C11 §6.7.6.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)); Flurry incorporates the environment requirement directly into the complete callable type.
- In Rust and C++, each closure or lambda expression carries a unique nominal type tied to its creation site ([Rust closure](https://doc.rust-lang.org/reference/types/closure.html), [C++ lambda](https://eel.is/c++draft/expr.prim.lambda)); Flurry compares closure types by their body signature and environment context relationship rather than assigning site-nominal identity.
- In Zig, `comptime` parameters participate in function instantiation ([Zig functions](https://ziglang.org/documentation/master/#Functions)); Flurry additionally distinguishes dedicated `comptime fn` categories, runtime environment qualifications, and parameter elaboration roles.

## Runtime Implementation Guidance

Implement every runtime call through four explicit operational steps:

1. **Prepare**: Acquire the callee (or receiver), evaluate explicit arguments in source order, and compute missing defaults/implicit inputs in declaration dependency order. Track each actually acquired value and its resource obligation as soon as it is initialized.
2. **Deliver**: Transfer acquired values and ownership responsibilities into the callee's parameter bindings. Once ownership moves to the callee, the caller must not destroy that value again.
3. **Execute**: Run the callee body with its bound parameters and closure environment (if any).
4. **Exit**: Deliver the result value (and any returned validity obligations) to the caller, then clean up remaining live local obligations in reverse or specified cleanup order.

If failure or early exit occurs during preparation, unwind from the exact current preparation state: slots that were never evaluated carry no cleanup responsibility, while already acquired non-`Copy` values are cleaned up along the active exit edge.

### Closure Representations and Optimization Boundaries

A runtime closure may be represented either as a pair `(code_entry, env_location)` or, after specialization/monomorphization, by passing captured fields directly in registers or stack slots. Decisions about ABI register assignment, struct layout, and devirtualization belong to downstream lowering and optimization stages, subject to strict semantic preservation:

- Argument evaluation order and single-evaluation guarantees must be preserved.
- Environment identity (including pointer identity and mutable state visibility) must be preserved.
- Return-value validity dependencies and cleanup order must be preserved.
- Zero-overhead optimizations must never expand the set of operations permitted by the source program or mask a contract violation.

## Compiler Implementation Guidance

For every function or closure definition, the compiler maintains four interrelated semantic records:

1. **Input Description**: Binding identities, parameter roles (`lambda`, `implicit`, `quote`, `catch`, optional, variadic), supply sources, stages, and antecedent parameter dependencies.
2. **Complete Type**: Core function signature, closure environment context `%c`, result dependencies, error row qualifications, and effect row qualifications.
3. **Behavioral Contract**: Entry preconditions (`requires`), permitted effects and errors, per-exit state transitions (`ensures`, `outcomes`), and resource obligation transfers.
4. **Execution Plan**: Concrete control flow, argument preparation sequence, code-splicing sites or template instantiation bindings, and explicit cleanup edges.

### Checking and Lowering Pipeline

1. **Definition Resolution & Parameter Elaboration**: Locate the target definition and run parameter elaboration (routing `post do`, resolving tactic lambda placeholders, expanding variadic/attribute protocols, and resolving `implicit` supply).
2. **Stage-Specific Input Checking**: Check each argument according to its declared stage (`comptime`, runtime, or `quote`) without prematurely evaluating runtime expressions during compile-time checks.
3. **Ordered Capture Analysis**: For lambdas, analyze captured bindings and construct an ordered environment context preserving capture mode and dependency relationships.
4. **Provenance-Preserving Splicing**: Template instantiation and `quote fn` splicing preserve original binding provenance and lexical hygiene.
5. **Normalization**: Normalize signatures and expressions **without** expanding the bodies of type normal forms. Perform `safe` checking on normalized IR.
6. **Instantiation & Proof Checking**: Instantiate concrete specializations and perform `verified` implementation proofs on instantiated IR.

### Verification Boundary and Codegen Readiness

Verification responsibilities split cleanly across two layers, both of which deliver checkable evidence:
- **PTC (Propositional Type Constraints)**: Handles type-level propositions and type equality/refinement obligations.
- **Program Verification Layer**: Handles runtime memory access validity, memory versions, reachability, and post-call resource states.

Before final code generation begins, the compiler must confirm that every binding, value representation, code splice, and proof dependency required by the concrete instance is deliverable.
