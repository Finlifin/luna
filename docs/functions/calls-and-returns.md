# Definitions, Calls, and Returns

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/functions/calls-and-returns.md)

## Introduction

Every function call in Flurry follows a deterministic execution order. Writing one argument expression before another establishes the exact relative order in which their observable effects occur, while the callee's parameter list determines which slot receives each resulting value. Decoupling *evaluation order* (source order) from *binding destination* (parameter order or named slots) prevents call-site rewrites and ABI register assignments from silently changing program behavior.

Returning from a function simultaneously transfers control flow and settles ownership and validity responsibilities. A function may deliver a value back to its caller, yet it must never allow that returned value to keep depending on local storage that has already been destroyed when the function frame exits.

## Syntax

The surface grammar for function definitions, calls, named results, return statements, receivers, and attribute attachment is:

~~~text
function -> pure? comptime? inline? (unsafe | spec | verified | atomic)? fn id(parameter*) (-> result)? clauses? (block | (= expr))
application -> expr(argument*)
result -> (id :)? expr
return_statement -> return expr? (while expr)?
self_param -> self
self_ref_param -> *self
attr_def -> ^expr definition
~~~

Key syntactic details:

- **Function bodies**: A concrete function definition terminates either with a block `{ ... }` or with an expression body `= expr;` (terminated by a semicolon). Bodyless signatures omit both and terminate with `;`.
- **Result annotation**: Omitting `-> result` declares a function with no return value (`void`). Writing `-> name: Type` binds `name` for use in result contracts (`ensures`, `outcomes`) without introducing a mutable local slot.
- **Conditional return**: `return expr? while condition` evaluates `condition` and returns only when it holds; omitting `expr` is valid in `void`-returning functions.
- **Receiver parameters**: Method definitions accept either a by-value receiver `self` or a pointer receiver `*self` as their first parameter.
- **Attribute attachment**: Typed attributes (`^expr`) attach directly to the immediately following definition, including ABI specifications such as `^attrs.abi(.c)`.

## Formal Definition

### Definitions and Results

A `fn` declaration specifies its parameter list, result specification, optional `where` clauses, and body. Inside a block body, the final tail expression delivers the function's result; a `return` statement completes the current function early. When the return type is omitted, the function follows the rules for `void` (no-result) functions.

A **named result** (`-> result: T`) introduces an immutable specification name visible inside result contracts (`ensures`, `outcomes`). Naming the result does **not** automatically allocate an uninitialized local variable that the body can assign to or read before returning.

A **conditional return** (`return value while condition`) decides dynamically whether to exit the function:
- If `condition` evaluates to `false`, execution continues normally with the next statement in the body.
- If `condition` evaluates to `true`, `value` is delivered as the function's result, and all required exit cleanup for remaining local obligations runs before control returns to the caller.

Block bodies and `= expr` expression bodies define the **exact same** declaration interface:
- A block body allows introducing local bindings and executing intermediate statements before delivering its tail expression.
- An `= expr` body expresses direct value computation concisely while preserving identical parameter delivery, result typing, and contract checking.
- A **bodyless signature** describes an interface whose implementation provenance must still satisfy the enclosing construct (such as a trait item or an explicitly declared foreign interface). Not every bodyless signature may be treated as an external linkage declaration.

| Return / Body Form | Source of Delivered Result | Normative Boundary to Preserve |
|---|---|---|
| Block tail expression | Value delivered normally by the final expression | Clean up all remaining live local obligations upon leaving the block |
| `= expr` body | Value produced by `expr` | Identical parameter delivery, result type, and contracts as a block body |
| `return value` | `value` delivered early | Skip all subsequent statements in the body, yet still run exit cleanup |
| `return value while cond` | `value` along the taken exit path when `cond` is `true` | Untaken path (`cond` is `false`) continues static checking and runtime execution |
| Named result (`-> r: T`) | Same result delivered by whichever exit path completes | `r` is a specification name for contracts, not a freely assignable local slot |

### Function ABI

A function's calling-convention ABI is declared through typed attributes—for example, `^attrs.abi(.c)` specifies the C ABI. Attribute name resolution, compile-time evaluation, and attachment semantics follow the general [Attribute System](../comptime/attribute.md).

Specifying an ABI governs **only** the binary calling convention at the foreign boundary. It never relaxes or alters Flurry's stage, safety, or resource contracts:

| Property | Controlled by `^attrs.abi(...)`? | Normative Requirement |
|---|---|---|
| Calling convention / entry stub | Yes | Selects how arguments, results, and control words cross the boundary |
| Parameter stages (`comptime` vs. runtime) | No | Attaching C ABI does not turn a function into a `comptime` function |
| Pointer validity & memory contracts | No | Raw pointer parameters under C ABI still require valid access contracts |
| Result dependencies & cleanup | No | Return provenance and resource obligations remain fully enforced |

### Explicit Arguments

Every ordinary runtime call executes in four strict phases:

1. **Callee / Receiver Acquisition**: Evaluate the callee expression. For a method call (`receiver.method(...)`), acquire the receiver first.
2. **Explicit Argument Evaluation**: Evaluate every explicit runtime argument expression in **left-to-right source order**, each exactly once.
3. **Missing Input Completion**: Evaluate omitted `implicit` and `optional` runtime inputs in **parameter declaration dependency order**.
4. **Precondition Fulfillment and Entry**: Fulfill access and call preconditions at the points where they are actually required, then enter the callee body.

Important normative consequences of this ordering:

- **Stage checking vs. runtime execution**: Compile-time stage checking may complete before runtime evaluation starts, but it must never execute runtime argument expressions early.
- **Named arguments**: Writing `.right = expr1, .left = expr2` changes which parameter slot receives each value, **never** the source evaluation order—`expr1` still evaluates before `expr2`.
- **Variadic collection**: Positional and spread arguments collected into a variadic parameter preserve their exact source order.
- **Unused ordinary parameters**: Even if the callee body never reads a parameter, its runtime argument expression must still be evaluated once. Inlining, template instantiation, or code expansion cannot drop an argument's observable outputs, memory writes, or resource cleanup solely because the parameter is unread; any elision requires independent behavioral proof.
- **Separation from struct construction**: Function call evaluation order does not supersede struct literal field initialization rules; each construct adheres to its own specification.

| Ordering Axis | Governed Order | Example Effect |
|---|---|---|
| Callee vs. arguments | Callee / receiver strictly before explicit arguments | `select()(a(), b())` runs `select()` first |
| Explicit runtime arguments | Left-to-right source order | `show(.right = f(), .left = g())` runs `f()` before `g()` |
| Omitted `optional` / `implicit` inputs | Parameter declaration dependency order (after all explicit arguments) | Default `.end: u32 = start + 1` reads already-acquired `start` |
| Variadic / spread arguments | Source order across spreads and interleaved named args | Producers execute once each in written order |
| Struct literal fields | Struct construction rules (independent of call rules) | Governed by struct initialization semantics |

### Methods and Receivers

Method parameters accept either a value receiver `self` or a pointer receiver `*self`:

- **`self` (by value)**: Follows ordinary value-delivery rules—a `Copy` receiver is copied while preserving the caller's binding, whereas a non-`Copy` (`Once`) receiver moves ownership responsibility into the method. By-value `self` can therefore transfer ownership out of an object or consume it.
- **`*self` (by pointer)**: Receives an ordinary pointer to the target object, enabling in-place mutation. Every read or write through `*self` must still fulfill Flurry's access and memory-effect contracts.
- **Lookup and adaptation**: Method resolution and automatic receiver adaptation (`value` to `*value`, dereferencing, etc.) follow [Receiver Adaptation](../type/receiver-adaptation.md). The receiver's type, the selected `impl`, and automatic adaptation jointly identify the entry point; a method call cannot fall back to an unrelated free function merely because it shares the same name.

#### Receiver Acquisition Timing and Non-Freezing Semantics

Receiver acquisition occurs **before** explicit arguments are evaluated. Crucially, acquiring a pointer through receiver adaptation does **not** freeze the underlying object with an exclusive lock:

1. In `counter.set(change_then_supply(counter.ref))`, the pointer to `counter` for `set` is acquired first.
2. Next, `change_then_supply(counter.ref)` executes and mutates `counter.value`.
3. Finally, `set` enters and must satisfy its preconditions against the **post-mutation** state of `counter`.

Every access along the way must still satisfy Flurry's memory-effect and reachability contracts, but receiver adaptation itself imposes no artificial freeze across argument evaluation.

### Failure and Cleanup

Error and effect handling capabilities are expressed through trait protocols and connected to concrete handlers during elaboration; see [Handling Capabilities](../traits/protocols.md#handling-capabilities-errors-and-algebraic-effects). Once a handler is connected, the resulting value, any residual error row, and any residual effect row continue to obey their respective type and control-flow contracts.

When an evaluation fails to deliver a normal value—whether via `?` optional propagation, `!` error propagation, early `return`, loop `break`/`continue`, or an algebraic effect transfer—the call obeys strict partial-initialization cleanup:

1. **Immediate halt**: Subsequent arguments, omitted default/implicit computations, and the callee body do **not** execute.
2. **Cleanup of acquired resources**: Every non-`Copy` value already acquired prior to the failure retains its cleanup obligation and is destroyed along the active exit path.
3. **No cleanup of unacquired slots**: Argument slots that were never evaluated carry no cleanup responsibility and must not be dropped.
4. **In-body exits**: Once execution enters the callee body, moves and destruction of locals, parameters, and return values follow [Automatic Cleanup (Drop Elaboration)](../resource-management/drop-elaboration.md). Error values, effect transfers, and early returns cannot bypass drop elaboration.
5. **Return provenance**: Any pointer, view, or closure contained in a returned value must preserve a valid provenance that outlives the exited frame.

### Dynamic Callees, Brace Calls, and Staged Call Selection

Call preparation rules generalize uniformly beyond direct calls to statically named functions. Because Flurry allows callees to come from arbitrary expressions, blocks, closures, and compile-time/runtime selection trees, the specification defines exact boundaries for each combination.

#### Function Values, Blocks, and Brace Calls

Brace-syntax calls (`callee { ... }`) carrying ordinary inputs or spread inputs (`...expr`) follow the exact same evaluation order as parenthesized calls, and the callee may be any expression—not only a function identifier:

- Blocks (`do { ... }`) and conditional expressions (`if`, `when`, `match`) can deliver a callee.
- Capturing closures delivered as callees retain their true runtime environment rather than losing or re-binding captures.
- Early exit while evaluating the callee skips all argument preparation; early exit while evaluating an argument skips all subsequent arguments and the callee body.
- **No recovery of declaration-only protocols on function values**: Even if an implementation can statically see which declared function produced a function value, a plain function value does **not** regain the original declaration's parameter names, default expressions, or attribute-collection protocols. Function-value carriers for those protocols are not connected.

#### Runtime Selection Among Staged Functions (Functions with `comptime` Parameters)

A runtime control-flow expression may select among concrete runtime functions that themselves declare `comptime` parameters. The current materializer supports concrete targets delivered by `if`, `when`, `match`, and blocks under the following strict rules:

1. **Single evaluation of staged arguments during materialization**: During materialization, any staged (`comptime`) arguments requiring computation are evaluated first in source order, calling each producer **once**, and the resulting frozen data is used to instantiate each candidate target. Supported frozen inputs include scalars, `Type`, tuples, structs, enums, and other values that call preparation can freeze.
2. **No premature runtime execution**: Materialization never evaluates the runtime selection condition or ordinary runtime arguments. At runtime, the callee is still selected first, and only the ordinary runtime arguments along the chosen path execute.
3. **Independent candidate boundaries**: Duplicated candidate paths maintain independent local bindings and cleanup boundaries while keeping references to existing caller variables connected. Unselected paths neither construct nor destroy resources.
4. **Atomic candidate duplication**: If duplicating or materializing a candidate fails, no partial code, source markers, or identity allocations are published.
5. **Shared comptime computations**: A staged argument may be a comptime computation such as `prepare(config)` reading an outer resolved `comptime` parameter. That computation executes **once** rather than once per candidate branch in the selection tree. If it fails, no partial parameter substitutions are published; ordinary runtime values still cannot cross stages into that computation.
6. **Nested selection and local resources**:
   - `match` guards preserve candidate order.
   - Arms of `match`, branches of `if`/`when`, and `do` blocks may acquire local resources, execute ordinary statements, or perform further nested `if`/`match` selection before yielding a concrete target.
   - The `match` scrutinee and any arm-local or branch-local resources are cleaned up **before** call argument evaluation begins—their lifetimes are never extended across the callee's execution.
   - Early exits (`return`, `break`, etc.) during the selection phase prevent argument evaluation from running.
   - Local resources in argument blocks, owning closure captures, and exits targeting outer loops continue to obey ordinary call rules.
7. **Adjacent local callee alias preservation**: Capturing other caller variables inside a closure argument does not block resolving an immediately adjacent local callee alias; however, if the closure captures, reads, or mutates that alias itself, its observable binding is preserved rather than folded away.

Step-by-step lifecycle for a runtime-selected staged call `let action = <selection>; action(staged_arg, runtime_arg)`:

| Phase | Time | Exact Behavior |
|---|---|---|
| 1. Staged Arg Freezing | Materialization (comptime) | Evaluate `staged_arg` once in source order; freeze result (`bool`, `u32`, `Type`, tuple, struct, enum, etc.) |
| 2. Candidate Instantiation | Materialization (comptime) | Instantiate every reachable concrete callee candidate using the same frozen staged data; roll back completely on any failure |
| 3. Candidate Selection | Runtime (first) | Evaluate `<selection>` (scrutinee, guards, branch statements); clean up scrutinee and branch-local resources before proceeding |
| 4. Ordinary Arg Preparation | Runtime (second) | Only if selection completed normally without `return`/`break`, evaluate `runtime_arg` along the chosen path |
| 5. Body Execution & Exit | Runtime (third) | Enter the chosen instantiated candidate and settle result + cleanup |

#### Disambiguating Brace Calls vs. Object Construction

Flurry uses brace syntax (`head { ... }`) for both brace calls and object construction. Disambiguation relies strictly on the actual type of `head`:

- If a compile-time computation delivers a `Type`, `head` is consumed as an object construction type without first converting it to runtime data.
- If `head` evaluates to an ordinary function value (or callable definition), it enters call preparation.
- This disambiguation does **not** waive `Splice` checks whenever ordinary compile-time constants cross stages into runtime positions.

#### Immediately Invoked `comptime` Function Values and `inline` Selection

Two closely related staging rules govern conditional expressions that yield callables:

- **Immediately invoked `comptime` function values via `if` / `when` / `match`**: An immediately invoked `comptime` function value may be delivered by the tail values of `if`, `when`, or `match` branches. Branch tail values preserve the compile-time call stage, and only the final call result crosses into runtime via `Splice`. Crucially, this call-stage context does **not** leak into the selection condition, pattern guards, or ordinary statements inside the branches. If selection depends on a runtime value unavailable at compile time, the call is rejected—enclosing parentheses or braces cannot force premature evaluation of that runtime dependency.
- **`inline if` / `inline when` / `inline` pattern selection inside open functions**: Definition checking validates the callable domain of **every** branch as well as the stage of the selection condition. Instantiation chooses the active branch only after receiving concrete `comptime` inputs and delivers that branch's true closure environment. Even when a particular instantiation never selects a given branch, type or stage errors inside unselected branches are never hidden. Both parenthesized calls and brace calls obey identical rules.

| Selection / Call Form | Staged Inputs Evaluated | Ordinary Runtime Args Evaluated | Error / Rejection Boundary |
|---|---|---|---|
| Direct call `f(args...)` | At instantiation | Once in source order | Stage mismatch or type/contract error |
| Runtime-selected staged `fn` (`if`/`when`/`match`/block) | Once during materialization, frozen across candidates | Only after selection, on taken path | Partial duplication publishes nothing; runtime value cannot enter staged arg |
| Brace head `head { ... }` | Disambiguated by `head`'s type (`Type` vs. callable) | Per construction or call rules | `Splice` checks still enforced on cross-stage constants |
| Immediate call to `comptime` fn from `if`/`when`/`match` | Tail keeps comptime stage; result crosses via `Splice` | N/A (comptime call) | Rejected if selection depends on unavailable runtime value |
| Open fn with `inline if`/`when`/match | Selected after instantiation receives `comptime` inputs | On selected path | Definition checking validates **all** branches unconditionally |

## Common Examples

### Decoding Two Bytes with an Expression Body

An expression body (`= expr;`) is suited to direct value transformations with no intermediate statements:

~~~flurry
fn decode_word(high: u8, low: u8) -> u32 =
    high.as(u32) * 256u32 + low.as(u32);

test {
    println("{}", decode_word(1, 2));
}
~~~

Observable output: `258`.

Both byte inputs widen to `u32` before multiplication and addition, ensuring the arithmetic stays within `0..=65535` without overflow. The expression after `=` is an ordinary expression terminated by `;`, and the function satisfies the exact same calling and contract rules as a block body.

### Specifying the C ABI with an Attribute

Attach `^attrs.abi(.c)` directly above a function definition to request a C-compatible entry point:

~~~flurry
^attrs.abi(.c)
fn identity(value: u32) -> u32 {
    value
}
~~~

Normative behavior and tooling notes:
- The ABI attribute attaches to `identity`'s definition and is resolved and evaluated at compile time as a typed attribute object.
- Running with `--emit attributes` inspects the attribute's name resolution and compile-time `Object` evaluation result.
- On the LLVM host backend, any `^attrs.abi(.c)` function that passes resource checking and enters the concrete instance graph gets a generated C entry point. That entry point establishes a stack-allocated task context, returns the declared result on normal completion, and traps if an unhandled control transfer escapes across the C boundary.
- Inside Flurry code, `identity` retains its native Flurry function-value entry point. For C-deliverable representations and control-word conventions, see [Effect ABI](../algebraic-effect-and-delimited-continuation/effect-abi.md).

### Named Binding vs. Source Evaluation Order

Named arguments bind values to parameters by name while leaving runtime evaluation strictly in source order:

~~~flurry
fn mark(value: u32) -> u32 {
    println("arg {}", value);
    value
}

fn show(.left: u32 = 0, .right: u32 = 0) {
    println("body {} {}", left, right);
}

test {
    show(.right = mark(2), .left = mark(1));
}
~~~

Observable output (in exact order):
~~~text
arg 2
arg 1
body 1 2
~~~

`mark(2)` appears first in source and runs first, binding its value `2` to `.right`; `mark(1)` runs second, binding `1` to `.left`. Inside `show`, `left` is `1` and `right` is `2`.

### Callee Expression Evaluates Before Arguments

Because the callee expression itself may perform observable work, it is evaluated strictly before any explicit argument:

~~~flurry
fn combine(first: u32, second: u32) -> u32 {
    first * 10 + second
}

fn select() -> fn(u32, u32) -> u32 {
    println("callee");
    combine
}

fn produce(value: u32) -> u32 {
    println("value {}", value);
    value
}

test {
    let result = select()(produce(3), produce(4));
    println("result {}", result);
}
~~~

Observable output:
~~~text
callee
value 3
value 4
result 34
~~~

The same ordering holds for brace calls containing ordinary or spread inputs, regardless of whether the callee is a direct name or an arbitrary expression:

~~~flurry
test {
    let result = select() { ...do { (produce(3), produce(4)) } };
    println("result {}", result);
}
~~~

This also prints `callee`, `value 3`, `value 4`, `result 34`. `select()` runs first, then `produce(3)`, then `produce(4)`, and finally `combine(3, 4)`.

### Runtime Selection Among Staged Functions

A runtime `match` can choose between two functions that take a `comptime` parameter, binding the staged argument during materialization while deferring branch selection to runtime:

~~~flurry
fn same(comptime enabled: bool, value: bool) -> bool {
    enabled and value
}

fn opposite(comptime enabled: bool, value: bool) -> bool {
    not (enabled and value)
}

fn choose(flag: bool, value: bool) -> bool {
    let action = flag match {
        true => same,
        false => opposite,
    };
    action(true, value)
}
~~~

Step-by-step analysis:
1. `true` is frozen once during materialization and instantiates both `same(true, ...)` and `opposite(true, ...)`.
2. At runtime, `flag` selects the concrete instantiated target first.
3. Only the chosen candidate executes with `value`.

#### Shared Comptime Preparation Across Multiple Candidates

When the staged argument is itself a compile-time computation reading an outer resolved `comptime` parameter, that producer runs **once** during materialization rather than once per candidate branch:

~~~flurry
comptime fn prepare(config: u32) -> bool {
    config > 0
}

fn dispatch(comptime config: u32, flag: bool, value: bool) -> bool {
    let action = flag match {
        true => same,
        false => opposite,
    };
    action(prepare(config), value)
}
~~~

Here `prepare(config)` executes once, freezes its `bool` result, and instantiates both `same` and `opposite` from that single frozen value. If `prepare(config)` fails at compile time, no partial parameter substitutions are published.

#### Arm-Local Resources Drop Before Call Arguments Run

When a selection branch acquires local resources before yielding a callee, those resources drop at the end of the selection expression—strictly before the call's arguments begin evaluating:

~~~flurry
struct ScopeTag {
    id: u32,
}

impl Drop for ScopeTag {
    fn drop(*self) {
        println("drop tag {}", self.id.*);
    }
}

fn produce_arg() -> bool {
    println("eval arg");
    true
}

fn choose_with_local(flag: bool) -> bool {
    let action = if flag {
        let tag = ScopeTag { id: 1 }
        println("selected same");
        same
    } else {
        let tag = ScopeTag { id: 2 }
        println("selected opposite");
        opposite
    };
    action(true, produce_arg())
}

test {
    let result = choose_with_local(true);
    println("{}", result);
}
~~~

Observable output:
~~~text
selected same
drop tag 1
eval arg
true
~~~

`tag` (id 1) is dropped as soon as the `if` branch completes—before `produce_arg()` runs and well before `same` executes. The unselected `else` branch never constructs or drops `ScopeTag { id: 2 }`.

### Unused Ordinary Parameters Still Evaluate Once

An ordinary runtime argument expression cannot be skipped simply because the callee ignores that parameter:

~~~flurry
fn side_effect(tag: u32) -> u32 {
    println("effect {}", tag);
    tag
}

fn keep_first(first: u32, unused: u32) -> u32 {
    first
}

test {
    let result = keep_first(side_effect(1), side_effect(2));
    println("result {}", result);
}
~~~

Observable output:
~~~text
effect 1
effect 2
result 1
~~~

Even if `keep_first` is later inlined by the optimizer, `side_effect(2)` has observable output and must remain evaluated after `side_effect(1)` and before `keep_first` produces `1`.

### Mutating an Existing Object via a Pointer Receiver

A method taking `*self` receives a pointer to the receiver; field projection preserves the pointer, and reading or writing the field value uses `.*`:

~~~flurry
struct Counter {
    value: u32,

    fn set(*self, next: u32) {
        self.value.* = next;
    }

    fn read(*self) -> u32 {
        self.value.*
    }
}

test {
    let counter = Counter { value: 4 }
    counter.set(9);
    println("{}", counter.read());
}
~~~

Observable output: `9`.

### Receiver Acquisition Before Argument Mutation

Continuing the `Counter` definition above, acquiring the receiver for `set` does not freeze `counter` against mutations performed during argument evaluation:

~~~flurry
fn change_then_supply(target: *Counter) -> u32 {
    target.value.* = 12;
    18
}

test {
    let counter = Counter { value: 4 }
    counter.set(change_then_supply(counter.ref));
    println("{}", counter.read());
}
~~~

Observable output: `18`.

Execution trace:
1. Receiver acquisition obtains the pointer to `counter` for `set`.
2. Argument evaluation runs `change_then_supply(counter.ref)`, writing `12` into `counter.value` and returning `18`.
3. `set` enters with the pointer to `counter` and `next = 18`, overwriting `counter.value` with `18`.
4. Each access still obeys Flurry's memory-effect contracts, and `set`'s preconditions are checked against the post-argument state of `counter`.

### Early Conditional Return and Result Contracts

Named results and `return ... while ...` let multiple exit paths share a single postcondition:

~~~flurry
fn smaller(first: u32, second: u32) -> result: u32
where ensures result <= first and result <= second
{
    return first while first < second;
    second
}

test {
    println("{} {}", smaller(3, 8), smaller(9, 2));
}
~~~

Observable output: `3 2`.

Both the conditional early exit (`first`) and the tail exit (`second`) deliver the same `result` contract `result <= first and result <= second`.

#### Rejected Counter-Example: Treating a Named Result as a Local Variable

~~~flurry
-- Rejected: `result` in `-> result: u32` names the contract output only;
-- it does not create an assignable local variable slot.
fn bad_named_result(x: u32) -> result: u32 {
    result = x + 1;
    result
}
~~~

### Argument Preparation Short-Circuiting

When an argument expression propagates absence (`?`), all later arguments and the callee body are skipped:

~~~flurry
fn unavailable() -> ?u32 {
    println("stop");
    null
}

fn later() -> u32 {
    println("later");
    9
}

fn add(first: u32, second: u32) -> u32 {
    first + second
}

fn attempt() -> ?u32 {
    add(unavailable()?, later())
}

test {
    let result = attempt();
    result match {
        null => println("absent"),
        value? => println("{}", value),
    }
}
~~~

Observable output:
~~~text
stop
absent
~~~

`unavailable()?` exits `attempt` during argument preparation. Neither `later()` nor `add`'s body ever runs.

### Cleaning Up Already Acquired Resources on Preparation Failure

This standalone example uses `Trace`'s `Drop` implementation to observe exactly when and where an already acquired non-`Copy` resource is cleaned up when a later argument aborts call preparation:

~~~flurry
struct Trace {
    id: u32,
}

impl Drop for Trace {
    fn drop(*self) {
        println("drop {}", self.id.*);
    }
}

fn acquire() -> Trace {
    println("acquire");
    Trace { id: 1 }
}

fn unavailable() -> ?u32 {
    println("unavailable");
    null
}

fn submit(resource: Trace, value: u32) {
    println("submitted {}", value);
}

fn attempt() -> ?u32 {
    submit(acquire(), unavailable()?);
    1
}

test {
    attempt() match {
        null => println("cancelled"),
        value? => println("{}", value),
    }
}
~~~

Observable output:
~~~text
acquire
unavailable
drop 1
cancelled
~~~

`acquire()` succeeds and registers `Trace { id: 1 }` as an initialized preparation temporary owned by the caller. Next, `unavailable()?` exits `attempt` early. Because `submit` was never entered, cleanup **cannot** live exclusively in `submit`'s exit path—the call-preparation failure edge in `attempt` drops `Trace { id: 1 }` before returning `null`.

### Error Propagation (`!`) During Call Preparation

The exact same short-circuiting and partial-cleanup rule applies to native error propagation (`!`) alongside optional propagation (`?`). Continuing the `Trace` definition above:

~~~flurry
enum DecodeErr {
    Truncated,
}

fn read_header() -> !DecodeErr u32 {
    println("header failed");
    error DecodeErr.Truncated
}

fn submit_checked(resource: Trace, header: u32) {
    println("submitted {}", header);
}

fn attempt_decode() -> !DecodeErr u32 {
    submit_checked(acquire(), read_header()!);
    1
}

test {
    let outcome = attempt_decode()! {
        DecodeErr.Truncated => {
            println("caught truncated");
            0
        },
    };
    println("outcome {}", outcome);
}
~~~

Observable output:
~~~text
acquire
header failed
drop 1
caught truncated
outcome 0
~~~

`acquire()` initializes `Trace { id: 1 }`; `read_header()!` propagates `DecodeErr.Truncated` before entering `submit_checked`, triggering `drop 1` on the preparation failure edge before the caller's `! { ... }` handler handles the error.

### Moving Ownership on Return While Cleaning Up Remaining Locals

Continuing the `Trace` definition above:

~~~flurry
fn select_resource() -> Trace {
    let unused = Trace { id: 2 }
    let selected = Trace { id: 3 }
    return selected;
}

test {
    let result = select_resource();
    println("received {}", result.id);
}
~~~

Observable output:
~~~text
drop 2
received 3
drop 3
~~~

Returning `selected` transfers its ownership responsibility out of `select_resource` to `result` in the caller. Exit cleanup destroys only the remaining live local `unused` (`drop 2`), never destroying `selected` before returning its bytes. Later, when `test` exits, `result` is dropped (`drop 3`).

### Rejected Boundary Cases

The following standalone snippets illustrate boundaries enforced by call and return semantics:

~~~flurry
-- Rejected: returning a pointer to a local stack variable.
-- Exiting `dangling_ptr` destroys `local`, leaving no valid provenance for the result.
fn dangling_ptr() -> *u32 {
    let local: u32 = 42;
    local.ref
}
~~~

~~~flurry
-- Rejected: a plain function value does not retain declared parameter names or defaults.
fn greet(.left: u32 = 0, .right: u32 = 0) -> u32 {
    left + right
}

fn bad_fn_value_named() -> u32 {
    let f: fn(u32, u32) -> u32 = greet;
    f(.right = 2, .left = 1)
}
~~~

~~~flurry
-- Rejected: runtime value `dynamic_flag` cannot cross stages into a `comptime` parameter
-- during runtime callee selection.
fn bad_staged_arg(select_first: bool, dynamic_flag: bool, value: bool) -> bool {
    let action = if select_first { same } else { opposite };
    action(dynamic_flag, value)
}
~~~

~~~flurry
-- Rejected: immediately invoking a `comptime` function selected by a runtime condition.
-- Enclosing parentheses or braces cannot force premature evaluation of `runtime_flag`.
comptime fn pick_a() -> u32 { 10 }
comptime fn pick_b() -> u32 { 20 }

fn bad_comptime_selection(runtime_flag: bool) -> u32 {
    (if runtime_flag { pick_a } else { pick_b })()
}
~~~

~~~flurry
-- Rejected: definition checking of open functions validates EVERY `inline if` branch,
-- even if a particular instantiation only selects the `true` branch.
fn bad_inline_branch(comptime flag: bool, x: u32) -> u32 {
    inline if flag {
        x
    } else {
        -- Type error: `bool` does not match declared return type `u32`
        true
    }
}
~~~

~~~flurry
-- Rejected: attaching C ABI does not turn a function into a `comptime` function
-- or permit passing an invalid/dangling pointer across the boundary.
^attrs.abi(.c)
fn c_read(ptr: *u32) -> u32 {
    ptr.*
}

const BAD_COMPTIME_CALL: u32 = c_read(0);
~~~

## Key Differences from Rust, Zig, C, and C++

| Feature | Flurry | Rust | C (C11) | C++ |
|---|---|---|---|---|
| Argument evaluation order | Strictly left-to-right in source order (including named args) | Left-to-right operand evaluation ([Rust operand order](https://doc.rust-lang.org/reference/expressions.html#evaluation-order-of-operands)) | Unspecified relative order between function arguments ([C11 §6.5.2.2](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)) | Indeterminately sequenced in general |
| Default argument dependencies | Defaults may depend on earlier acquired parameters in declaration dependency order | No default parameters | No default parameters | Default arguments may not refer to earlier parameters in evaluated contexts ([C++ default arguments](https://eel.is/c++draft/dcl.fct.default)) |
| Receiver adaptation & mutation | Pointer receiver acquisition does not freeze the object across later argument evaluation; memory contracts check post-mutation state | Two-phase borrows handle common method-receiver patterns under borrow-checker rules | Explicit pointer passing | Explicit `this` pointer; no borrow freeze |

In short:
- Like Rust ([Rust operand order](https://doc.rust-lang.org/reference/expressions.html#evaluation-order-of-operands)), Flurry evaluates call operands strictly left-to-right in source order. By contrast, C11 leaves the order among function arguments unspecified ([C11 §6.5.2.2](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)), requiring separate statements when order matters.
- Unlike C++, where default arguments cannot read earlier parameters in evaluated expressions ([C++ default arguments](https://eel.is/c++draft/dcl.fct.default)), Flurry evaluates omitted defaults after explicit arguments in parameter dependency order and permits defaults to read earlier parameters.

## Runtime Implementation Guidance

Implement call preparation by maintaining an ordered sequence of preparation temporaries matching actual acquisition order. Each preparation slot transitions to the **initialized** state only after its expression delivers normally; on any early exit, unwind and clean up only the live obligations still owned by the caller.

~~~text
prepare callee
for explicit input in source order:
    evaluate once
    register value and obligations
for missing input in parameter dependency order:
    evaluate supplier or default
    register value and obligations
validate and transfer prepared inputs
execute body
receive result and remaining state
~~~

### Ownership Transfer and Zero Double-Drop Guarantee

Transferring prepared temporaries into the callee's parameters shifts cleanup ownership from caller to callee. An implementation must guarantee that neither the caller nor the callee destroys the same resource twice. Likewise, once a return value moves out of a local binding into the return slot, local exit cleanup must skip that moved binding.

| Exit Location | Who Owns Already-Acquired Inputs | Required Runtime Action |
|---|---|---|
| Callee evaluation fails | Outer temporaries already live before the call | Do not start argument evaluation; unwind along the active exit edge |
| An explicit argument fails | Call preparation owns all previously succeeded explicit inputs | Stop evaluating remaining arguments; clean up acquired obligations |
| A default or `implicit` supplier fails | Call preparation owns all explicit inputs plus previously succeeded defaults | Do not enter callee body; clean up all acquired obligations |
| Body returns normally or early | Callee owns delivered parameters and live locals | Settle result delivery first, then clean up remaining live local obligations |

### In-Place Construction (Destination Passing)

A runtime or code generator may construct argument values directly into their final parameter locations or construct return values directly into the caller's destination slot, provided that the observable initialization and cleanup states remain indistinguishable from the abstract sequence above. Preserving semantic evaluation order does not require copying every input through redundant temporaries.

## Compiler Implementation Guidance

### ABI Metadata and Source-Order Planning

1. **ABI reading**: Read function ABI specifications through the general attribute evaluation pipeline and record the resulting ABI metadata on the function signature and lowering plan.
2. **Decouple mapping from execution order**: First construct the logical mapping from call-site arguments to target parameters; then emit the call preparation plan in **source order**. Never reorder source expressions with observable effects merely to match machine calling-convention register order—marshal values into ABI registers or stack slots only after the values have been acquired.

### Preparation Step Records

Each step in the call preparation plan must record at minimum:

| Field | Purpose | Notes |
|---|---|---|
| `source_expr` | Origin expression or default/supplier reference | Preserves span and diagnostics |
| `target_param` | Bound parameter identity | Links source order to callee parameter slot |
| `stage` | `comptime`, `runtime`, or `quote` | Prevents cross-stage leakage |
| `adaptation` | Receiver adaptation or coercion (if any) | E.g., `val` -> `val.ref` for `*self` |
| `init_state` | State machine: `uninit` -> `live` -> `transferred` | Controls exact drop set on any exit edge |
| `failure_edge` | Cleanup successor when this step exits early | Drops strictly the prefix of `live` non-`Copy` slots |
| `default_scope` / `antecedent_deps` | Defining lexical scope and earlier parameter dependencies | Present for omitted `optional` / `implicit` steps |

### Checking Phases, Complexity, and Acceptance Checklist

- **Normalization vs. Instantiation**: Normalization checks statically determinable signatures and call requirements; instantiation resolves concrete parameter values and closure environment delivery. Resource checking spans call preparation, body execution, and return delivery. Missing call contracts cannot be bypassed merely because two types are structurally equal—type equality never substitutes for access proof.
- **Algorithmic complexity**: When no custom elaboration protocols execute, building the argument-to-parameter mapping and source-order execution plan for `n` arguments takes `O(n)` time using a prebuilt parameter-name index. Constraint solving, protocol execution, and program verification costs are accounted for separately.
- **Required acceptance coverage**: Compiler test suites for calls and returns should verify at minimum:

| Acceptance Category | Required Verification Case |
|---|---|
| Named argument reordering | `.right = a(), .left = b()` runs `a()` then `b()` and binds `left=b, right=a` |
| Preparation short-circuit & partial cleanup | Earlier `Trace` drops when a later `?` or `!` argument aborts preparation |
| Unused ordinary parameters | Unread parameter's observable side effects remain executed once even under inlining |
| Receiver mutation across arguments | `obj.method(mutate(obj.ref))` checks preconditions against post-mutation state |
| Dynamic / staged selection | Shared comptime producer runs once; arm-local resources drop before arguments evaluate |
| Result escape & provenance | Returning a pointer or closure referencing destroyed local storage is rejected |
