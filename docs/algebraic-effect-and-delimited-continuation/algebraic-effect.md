# Operation Declarations and Direct Handling

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/algebraic-effect-and-delimited-continuation/algebraic-effect.md)

## Overview

An algebraic effect operation leaves a typed question inside a computation to be answered by the enclosing calling environment. A function can request a configuration value, emit a log message, or ask for an external action without hardcoding how that request is satisfied. Whoever installs the handler chooses the concrete behavior for that dynamic scope.

Direct handling is the simplest and most common handling discipline: the handler arm computes and returns the operation's result `Y`, and the handled computation immediately resumes right after the request site. Because handler arms execute inside the *outer* effect environment surrounding the installation site, handlers compose naturally in layers—an inner handler can intercept, transform, filter, or forward requests to outer handlers without accidentally invoking itself recursively.

## Syntax

```text
algebraic_effect -> async? inline? effect id(parameter*) (-> result)? clauses?
effect_enum -> effect enum id clauses? { effect_variant* }
effect_variant -> attribute* async? inline? id(parameter*) (-> result)?
effect_type -> #expr expr
perform_effect -> expr#
effect_handle -> expr# { case_arm* }
case_arm -> pattern => (block | statement)
resume_statement -> resume expr? (while expr)?
```

Standalone effect declarations have no function body and terminate with a semicolon (`;`). When the return type (`-> result`) is omitted, the operation returns `void`. Entries inside an `effect enum` are separated by commas and declare individual operation signatures (optionally carrying attributes, `async`, or `inline`), rather than tagged data variants of a regular `enum`. Generic parameters and constraints on standalone effects or `effect enum` declarations use standard `where` clauses (for example, `effect read() -> T where T;`).

## Formal Specification

### Operations, Operation Groups, and Permitted Rows

1. **Full operation identity**: Each instantiated operation declaration forms a distinct effect tag. For parameterized effects (whether parameterized via `where` clauses on a standalone `effect` or on an `effect enum`), two tags are identical if and only if their declaration identities and instantiated type/value arguments match under Flurry's type identity rules—never by comparing unqualified source names alone.
2. **Operation groups (`effect enum`)**: An `effect enum E` organizes a cohesive family of related operations under a single namespace. Each variant `E.v` is a full operation with its own parameter list and result type; there is no requirement that variants share a uniform payload or return type. In an effect row, `#E.v` permits only variant `v`, whereas `#E` permits the entire group of variants. The compiler still type-checks every request's arguments and result against the specific variant's signature.
3. **Permitted rows and multiplicity**: An effect row on a computation's type (`#[op1, op2] T` or `#Group T`) states which operations the body is allowed to request. A body may invoke a permitted operation zero times, once, or arbitrarily many times. Sequential composition checks all sub-expressions under their shared permitted environment; repeating the same request never duplicates its tag in the effect row.

### Parameterized Operations and Generic Handlers

Effects and `effect enum` groups may declare generic parameters through standard `where` clauses. Each distinct instantiation forms a separate operation identity in the effect row:

```flurry
effect emit(value: T) where T;

fn emit_both() -> #[emit<u32>, emit<bool>] void {
    emit(42u32)#;
    emit(true)#;
}

test parameterized_effect_identities {
    let _ = (emit_both()# {
        emit<u32>(n) => println("u32: {}", n),
    })# {
        emit<bool>(flag) => println("bool: {}", flag),
    };
}
```

Because `emit<u32>` and `emit<bool>` have distinct instantiated identities, the inner handler eliminates only `emit<u32>` and leaves `emit<bool>` in the residual effect row for the outer handler. Comparing only the source name `emit` would conflate unrelated instantiations and is never done.

### Direct Handler Arms and Control Semantics

Suppose an operation takes arguments `X` and returns `Y`. In a direct handler (an arm that does not bind a `catch` continuation parameter):

- **Result delivery**: The arm must produce a value of type `Y`. Finishing the arm normally returns that `Y` to the request site so the handled body continues executing.
- **Early arm exit with `resume`**: Executing `resume expr;` (or `resume;` when `Y` is `void`) inside a direct arm delivers `Y` to the request site immediately and terminates *only the current arm invocation*. The handled body continues inside the same installed handler, so subsequent requests in the body are still serviced by that handler.
- **Outer environment for handler arms**: Every handler arm is type-checked and executed in the effect environment *outside* the handler installation. Consequently, if an arm for `read_number` itself performs `read_number()#`, that request routes to the next outer `read_number` handler—never recursively back into the same arm.
- **Persistent installation across requests**: Completing one request does not uninstall the handler. After `Y` is delivered to the call site, execution resumes inside the same handler boundary until the handled body exits normally or via non-local control flow.
- **Lexical `return`, `break`, and `continue`**: Explicit `return`, `break`, and `continue` statements inside a handler arm retain their standard lexical targets in the enclosing function or enclosing loop around the installation site. Whenever such a statement exits the actively handled body, the runtime executes the control backend's exit and cleanup protocol for the abandoned body—the compiler must never rewrite a lexical `return`/`break`/`continue` into an ordinary operation return `Y`.

### Non-Local Lexical Exits (`return`, `break`, `continue`) Inside Direct Arms

When a direct handler arm executes `return`, `break`, or `continue`, the statement targets the enclosing function or enclosing loop around the handler installation—not the handled callee:

```flurry
effect check(value: u32) -> bool;

struct ScopeGuard {
    label: str,
}

impl Drop for ScopeGuard {
    fn drop(*self) {
        println("drop: {}", self.label.*);
    }
}

fn inspect_pair() -> #[check] u32 {
    let guard = ScopeGuard { label: "callee" };
    let _ = guard;
    let first_ok = check(10u32)#;
    let second_ok = check(20u32)#;
    if first_ok and second_ok { 2u32 } else { 1u32 }
}

fn exit_from_loop_handler() -> u32 {
    var total = 0u32;
    for :scan round in 0u32..3u32 {
        let count = inspect_pair()# {
            check(value) => {
                if round == 1u32 and value == 10u32 {
                    break scan;
                }
                true
            },
        };
        total += count;
    }
    total
}
```

On `round == 0`, `inspect_pair()` runs to completion, drops `callee`, and adds `2u32` to `total`. On `round == 1`, when `check(10u32)#` hits `break scan;`, the runtime executes the exit-and-cleanup protocol for `inspect_pair()`—running `ScopeGuard.drop` for `callee` cleanly—and breaks out of the `scan` loop, skipping `check(20u32)#` and returning `2u32`.

### Resource Borrowing and Pointer-Slot Stability in Direct Handlers

Flurry's resource checker allows direct handler arms to borrow known pointer sources owned by or visible to the installer, with stability checked precisely over the active installation window rather than conservatively over the installer's entire function body:

```flurry
effect touch() -> bool;

fn pointer_slot_example() -> bool {
    var left = false;
    var right = false;
    var target = left.ref;
    let result = touch()# {
        touch() => do {
            target.* = true;
            target.*
        },
    };
    target = right.ref;
    target.* = true;
    result and left and right
}
```

Key soundness boundaries for direct handler borrowing:

| Pattern | Status | Rule and rationale |
|---|---|---|
| Mutating through a captured pointer (`target.* = true`) during handler execution | Allowed | Direct arm borrows the known target `left` from `target` |
| Rebinding `var target = right.ref;` *before* installing or *after* the handler completes | Allowed | Pointer-slot stability is required only while the handler is active |
| Replacing the captured pointer slot itself (or replacing an aggregate containing that pointer slot) *while* the handler is active | Rejected (pending write-back contract) | Requires handler-environment write-back semantics that are not part of direct borrowing |
| Updating a sibling data field that contains no pointers and no code values | Allowed | Does not invalidate or replace adjacent tracked pointer sources |
| Taking the address of the captured pointer slot itself (`target.ref`) across the installation | Checked against enclosing scope | May create aliasing across the installation boundary; address-exposure checking still runs on the surrounding scope |
| Escaping a local stack address out of its owning scope | Rejected | Origin tracking and target-liveness checking are independent passes; narrowing slot-stability checks never permits dangling local references |

### Handlers Installed Inside Closures

A closure may also install a direct handler that accesses `Copy` scalar storage pointed to by captured values or closure parameters—including pointer fields stored inside aggregate inputs:

- **Conditional body checking + call-site verification**: The closure body is checked parametrically against its conditional inputs, and every call site that invokes the closure verifies the actual concrete targets and full memory-access footprints. Constructing the closure alone does not prove that pointed-to targets remain alive forever.
- **No ownership transfer to the handler**: Installing a handler inside a closure neither takes ownership of pointed-to targets nor drops them when the handler exits.
- **Rebinding between calls vs. during one installation**: If a captured pointer variable is rebound *between* two separate calls to the closure, the next invocation installs its handler using the updated source. This inter-call update does not permit rebinding that pointer slot mid-installation during a single call.
- **Closure outgoing effect row isolation**: Crossing a closure call boundary is governed strictly by the closure's own outgoing effect row:
  - Extra effects permitted in the enclosing outer function do not automatically tighten the handler-borrowing constraints of a closed (effect-free) closure.
  - Effects that are completely handled *inside* the closure body do not escape into the closure's outgoing effect row.
  - Target-liveness checks always run, and any closure whose outgoing row actually requests outer effects must still satisfy the full handler-borrowing contract at its call sites.

```flurry
fn closure_handler_example() -> bool {
    var flag = false;
    let target = flag.ref;
    let callback = || {
        touch()# {
            touch() => do {
                target.* = true;
                target.*
            },
        }
    };
    let result = callback();
    result and flag
}
```

Here `callback` handles `touch` internally and has an empty outgoing effect row. Calling `callback()` verifies that `flag` (reached via `target`) is live and writable, executes the direct handler, and returns `true` while setting `flag` to `true`.

### Error Values Belong to the Operation Result Contract

An effect operation may declare an error-qualified return type `!E T` as its result `Y`. When it does:

- Delivering `error e` from the handler arm is an *ordinary successful delivery of the operation result `Y`*.
- Whether the handled body propagates that error (`!`), eliminates it (`! { ... }`), or matches on it (`match`) is decided entirely inside the body under standard error-handling rules.
- Conversely, if the operation declares a non-error result type such as `u32`, a handler arm cannot return `error InputErr.Missing` as `u32`. Installing an effect handler neither weakens return-type checking nor inserts error types into the effect row.

### Partial Handling and Forwarding

A handler does not have to handle every possible request value or every operation in the row:

- **Uncovered arms or failed guards**: When a request fails to match any arm pattern—or matches a pattern whose `if` guard evaluates to `false`—control forwards the request to the next enclosing handler for that operation.
- **Mandatory outer supply**: Partial handling is legal only if a valid outer handler exists in the enclosing environment. If no outer supply is present for an uncovered request, the compiler rejects the program—a missing arm is never treated as an implicit default or silent no-op.
- **Re-entry preservation across forwarding**: Forwarding a request never uninstalls the inner handler. Once the outer handler returns `Y` to the request site, the body resumes *still inside the inner handler*, so subsequent requests enter the inner handler first.

### `inline effect` and Handler Fusion

The `inline` modifier on an effect declaration (`inline effect ...` or an `inline` variant in an `effect enum`) expresses an inlining intent: the compiler may jointly inline the caller, the handled computation, and the handler arms so that effect requests lower directly into local control flow with zero dynamic dispatch.

Semantic invariants of `inline effect`:

1. **Fallback equivalence**: Whenever fusion cannot complete (for example, across an uninlined callee, recursion bound, or unsupported handler category), the compiler falls back seamlessly to the standard compatible evidence path.
2. **No behavioral drift**: `inline` never alters continuation-capture permissions, `async` child-task ownership, or the eager install-time evaluation contract of `^attrs.effects.direct_passing`.

Consider a partial inner handler that intercepts only `ask(true)` and forwards `ask(false)` to an outer handler:

```flurry
inline effect ask(value: bool) -> bool;

inline fn produce() -> #ask bool {
    let a = ask(true)#;
    let b = ask(false)#;
    let c = ask(true)#;
    not a and b and not c
}

inline fn filtered() -> #ask bool {
    produce()# {
        ask(true) => false,
    }
}

fn entry() -> bool {
    filtered()# {
        ask(value) => not value,
    }
}
```

Evaluating `entry()` returns `true`: `a` receives `false` (inner arm), `b` forwards to the outer arm and receives `true`, and `c` still hits the inner arm (because forwarding `b` did not uninstall `filtered`'s handler) and receives `false`.

The optional fusion pass lowers such partial direct handlers into an ordered local pattern match followed by an explicit outer-forwarding fallback branch:

- When a candidate pattern or guard fails, its speculative bindings are rolled back and the original payload is forwarded intact.
- Request argument expressions are never re-evaluated during candidate retries or forwarding.
- Owned (non-`Copy`) payloads are never silently promoted to `Copy`.
- Non-local `break` or `continue` targeting a loop in the installer cleans up all exited producers and intermediate handler layers in exact lexical reverse order.

#### Current Optimization Pass and Materialization Scope

Understanding the exact division between early elaboration (`BodyIr`), optional function inlining, and post-staging materialization explains how `inline effect` fusion behaves in practice:

1. **Closed direct `inline effect` in the optional optimizer**:
   - Enabled explicitly via `--interpret entry --inline-functions --copy-protocol Copy --drop-protocol Drop` (using the actual `Copy`/`Drop` protocol names from the source).
   - First inlines ordinary `inline` callees, then rewrites each effect request into a hygienically renamed local pattern match.
   - Preserves single evaluation of request arguments; allows arms to read and write outer bindings at the installation site; lowers explicit `resume` through a request-private result boundary that exits only the current arm so subsequent requests continue; preserves lexical `return`, `break`, and `continue` targets without letting the `resume` boundary capture them; preserves local exit and cleanup boundaries for loops and already-inlined `inline`/`quote` calls inside handler arms; preserves independent call boundaries and capture obligations for effect-free closures; and reruns resource checking and drop-plan publication on the transformed IR.
2. **Staged `quote` calls during materialization**:
   - When a `quote` function takes `comptime` parameters, early elaboration (`BodyIr`) has not yet expanded its body.
   - Once staged inputs, `quote` bodies, and concrete types are resolved, the materialization phase re-attempts closed direct `inline` handler elimination automatically—without requiring the general `--inline-functions` pass to have run earlier.
   - Requests and handlers are fused into local control flow, newly created return slots enter the instance graph, and resource verification and cleanup planning run on the resulting graph.
   - Partial handlers inside nested staged `quote` chains may still forward to outer installations. After fusion, an early `return` still leaves resource scopes in exact deterministic order: **Sink -> Payload -> Producer -> Forwarding Layer -> Caller**.
   - If the body still invokes an unexpanded ordinary effectful function, materialization keeps the full installation and that function call intact.
   - Any failed fusion attempt rolls back every speculative return slot, source span marker, and identity allocation so the materialized graph remains clean.
   - Acceptance verification inspects both the materialized IR (confirming that installation/perform nodes are absent) and the exact pre/post-fusion destructor event order—matching final return values alone is never sufficient proof that dispatch was eliminated.
3. **Staged ordinary `inline fn` calls**:
   - Ordinary `inline fn` declarations with `comptime` parameters retry expansion once their staged inputs are bound, and the same materialization step then eliminates closed `inline` handlers:

```flurry
inline effect deliver(value: bool) -> bool;

inline fn produce(comptime enabled: bool, value: bool) -> #deliver bool {
    if enabled {
        return deliver(value)#;
    }
    false
}

fn staged_entry() -> bool {
    produce(true, true)# {
        deliver(value) => do {
            resume value;
        },
    }
}
```

   - First `enabled` is bound to `true`, then `produce`'s body is spliced at the call site, and finally `deliver` and its handler arm fuse away.
   - Ordinary runtime arguments are still evaluated once before precondition checks; preconditions, postconditions, trait interface contracts, and owned-parameter drop obligations remain fully intact after expansion.
   - Nested staged `inline` calls, along with ordinary `inline` direct calls, generic calls, and concrete trait method calls inside their bodies, continue expanding. Method expansion merges interface and implementation contracts and preserves receiver and payload cleanup ordering.
   - This materialization completion applies specifically along staged `inline` expansion chains; non-staged ordinary calls continue to use the optional optimization pass.
   - Unlike `quote` functions (which *require* expansion), an ordinary `inline fn` keeps ordinary function identity: direct recursion, mutual recursion, or hitting the expansion depth budget gracefully leaves a valid runtime call with staged inputs already bound. If that residual recursive call is effectful, its enclosing handler stays alive on a legal runtime path.

4. **Runtime-selected `inline` candidates in staged bodies**:
   - Inside a staged `inline` body, the target `inline` callee may be chosen dynamically by a runtime `if`, `when`, `match`, or block expression. The selection condition still runs at runtime; materialization expands each known candidate branch and then attempts to eliminate the enclosing handler:

```flurry
inline fn positive(value: bool) -> #deliver bool {
    deliver(value)#
}

inline fn negative(value: bool) -> #deliver bool {
    deliver(not value)#
}

inline fn choose(comptime enabled: bool, flag: bool, value: bool) -> #deliver bool {
    if not enabled {
        return false;
    }
    let action = if flag { positive } else { negative };
    action(value)
}

fn run(flag: bool) -> bool {
    choose(true, flag, true)# {
        deliver(value) => do {
            resume value;
        },
    }
}
```

   - `run(true)` returns `true` and `run(false)` returns `false`. When *all* candidate arms are expandable, both the indirect call and handler dispatch can be eliminated while executing only the runtime-selected branch. Resources created inside the selection scope are dropped before argument evaluation, arguments are evaluated once, and `resume` and early `return` preserve their exact exit targets and destructor ordering.
   - If even *one* candidate branch remains a non-`inline` effectful function, the full handler and required call are preserved—the compiler must never drop a handler merely because one branch is expandable.

5. **Nested independently closed installations**:
   - When an inner handler installation is independently closed (for example, its lexical context permits an outer `poll`, yet the inner body requests only its own `read`), the pass fuses the inner installation first and then fuses the outer installation:

```flurry
inline effect read() -> bool;
inline effect poll() -> bool;

inline fn nested() -> #poll bool {
    let inside = read()# {
        read() => true,
    };
    inside and (poll()#)
}

fn nested_entry() -> bool {
    nested()# {
        poll() => true,
    }
}
```

   - Full inner effect rows, slot indices, and operation identities are still verified. If the inner body actually invokes an outer effect or requires dynamic routing through an unexpanded callee, the relevant installation is preserved. A successfully fused inner installation may stay fused even if the outer fusion attempt rolls back its own speculative code and metadata.

6. **Row subset and reordered `EffectRun` slot mapping**:
   - A callee may request only a subset of the caller's effect row or declare operations in a different order:

```flurry
inline fn only_poll() -> #poll bool {
    poll()#
}

inline fn wider() -> #[read, poll] bool {
    only_poll()
}

fn mapped_entry() -> bool {
    wider()# {
        read() => false,
        poll() => true,
    }
}
```

   - Inside `only_poll`, effect slot 0 corresponds to the caller's `poll` slot rather than `read`. Fusion composes `EffectRun` slot mappings layer by layer and verifies both operation declaration identity and instantiated type arguments before selecting a handler template. Subset mapping, slot reordering, and `resume` never change ordinary argument evaluation counts or cleanup order. Any mismatched slot or operation identity rolls back the attempt cleanly without publishing partial code.

7. **Current implementation boundary**:
   - Outside the staged partial-forwarding cases noted above, the current optional fusion pass does not fuse handlers involving outer effect rows, general partial forwarding, `direct_passing`/`capturing`/`async` categories, effectful closures/nested effects, or unexpanded effectful callees. Whenever any unsupported shape or budget limit is encountered, the entire installation cleanly retains its standard runtime path and rolls back all speculative identities and origin records. This is strictly an implementation scope boundary and does not restrict the language semantics defined above.

### Guard Evaluation and Partial Forwarding Example

Handler arms may include pattern guards (`pattern if cond => ...`) and destructuring patterns. When a guard evaluates to `false`, the request falls through to subsequent arms in the same handler, and if none match, forwards to the outer handler without uninstalling the inner handler:

```flurry
effect filter_num(value: u32) -> u32;

fn request_sequence() -> #[filter_num] u32 {
    let a = filter_num(2u32)#;
    let b = filter_num(9u32)#;
    let c = filter_num(4u32)#;
    a + b + c
}

fn handle_small_only() -> #[filter_num] u32 {
    request_sequence()# {
        filter_num(v) if v < 5u32 => v * 10u32,
    }
}

test guarded_partial_forwarding {
    let total = handle_small_only()# {
        filter_num(v) => v + 1u32,
    };
    println("{}", total);
}
```

This prints `70`:
1. `filter_num(2u32)#` satisfies `v < 5u32` and returns `20u32` from the inner handler.
2. `filter_num(9u32)#` fails the guard `v < 5u32`, forwards to the outer handler, and returns `10u32`.
3. `filter_num(4u32)#` still enters the inner handler (forwarding never uninstalls it), satisfies `v < 5u32`, and returns `40u32`.
The sum is `20 + 10 + 40 = 70`.

### Summary of `inline effect` Fusion Eligibility

| Case | Handled by fusion pass? | Notes and rollback guarantee |
|---|---|---|
| Closed direct `inline effect` (via `--inline-functions`) | **Yes** | Inlines ordinary `inline` callees, rewrites requests to hygienically renamed local matches, re-runs resource & drop checks |
| Staged `quote` chain with closed direct `inline` handler | **Yes** (materialization) | Fuses automatically once staged inputs and concrete types settle; preserves Sink -> Payload -> Producer -> Forwarding Layer -> Caller drop order |
| Staged `inline fn` with `comptime` parameters | **Yes** (materialization) | Retries expansion after staged binding; recursion/depth limits gracefully keep runtime call and handler |
| Runtime-selected `inline` candidates (`if`/`when`/`match`/block) | **Yes** (when all candidates expandable) | Expands each known candidate; preserves full handler if *any* branch remains non-`inline` effectful |
| Nested independently closed installations | **Yes** (inner-first) | Inner fusion can persist even if outer fusion rolls back its own speculative code/metadata |
| Callee using subset or reordered `EffectRun` slots | **Yes** | Composes slot mappings layer by layer and verifies declaration identity + type args before selecting arm template |
| Partial forwarding inside staged `quote` / supported direct `inline` chains | **Yes** | Lowers to ordered match + outer forward fallback without re-evaluating request args or promoting owned payloads to `Copy` |
| Outer effect rows (general), `direct_passing`, `capturing`, `async`, effectful closures, unexpanded effectful callees, budget exhaustion | **Preserves runtime path** | Entire speculative attempt rolls back all return slots, spans, and identities with zero partial leakage |

### `inline effect` Fusion Pipeline Diagram

```mermaid
flowchart TD
    Start["Inline Handler Installation"] --> Stage["Resolve staged comptime / quote / inline fn inputs"]
    Stage --> Inner["Fuse independently closed inner installations first"]
    Inner --> Map["Compose EffectRun slot mappings & verify op identities + type args"]
    Map --> Check{"All reachable callees expandable & supported?"}
    Check -->|"Yes"| Fuse["Rewrite requests to hygienic local match + resume boundary"]
    Fuse --> Verify["Re-verify resources, failure paths, & drop event order"]
    Verify -->|"Pass"| Commit["Publish fused IR (no install/perform nodes remain)"]
    Verify -->|"Fail"| Rollback["Roll back speculative slots, spans, & identities"]
    Check -->|"No"| Rollback
    Rollback --> Fallback["Preserve compatible standard evidence runtime path"]
```

## Common Examples

### Effect Groups with Mixed `inline` and Ordinary Variants

Inside an `effect enum`, attributes and modifiers such as `inline` apply per variant rather than forcing every variant in the group into the same optimization or ABI tier:

```flurry
effect enum Telemetry {
    inline tick() -> u32,
    record(label: str, count: u32),
}

inline fn emit_metric(label: str) -> #Telemetry u32 {
    let seq = Telemetry.tick()#;
    Telemetry.record(label, seq)#;
    seq
}

test mixed_group_modifiers {
    var counter = 0u32;
    let slot = counter.ref;
    let seq = emit_metric("batch")# {
        Telemetry.tick() => {
            slot.* += 1u32;
            slot.*
        },
        Telemetry.record(label, count) => {
            println("{}: {}", label, count);
        },
    };
    println("seq={}", seq);
}
```

This prints `batch: 1` followed by `seq=1`. Each variant retains its own independent operation identity, parameter list, result type (`u32` vs. `void`), and `inline` hint while sharing one logical `Telemetry` group row.

### Reusing One Computation with Two Different Handlers

```flurry
effect read_number() -> u32;

fn twice_input() -> #[read_number] u32 {
    let number = read_number()#;
    number * 2u32
}

test two_handlers {
    let first = twice_input()# {
        read_number() => 7u32,
    };
    let second = twice_input()# {
        read_number() => 11u32,
    };
    println("{} {}", first, second);
}
```

This prints `14 22`. `twice_input` is completely decoupled from whether the input comes from a literal, a mock, a file, or interactive I/O.

### Grouped Operations with Independent Signatures (`effect enum`)

```flurry
effect enum Report {
    count() -> u32,
    message(text: str),
}

fn report_twice() -> #Report u32 {
    Report.message("begin")#;
    let count = Report.count()#;
    Report.message("end")#;
    count * 2u32
}

test grouped_report {
    let result = report_twice()# {
        Report.count() => 4u32,
        Report.message(text) => println("{}", text),
    };
    println("{}", result);
}
```

This prints `begin`, `end`, and `8` in order. `Report.message` returns `void` and `Report.count` returns `u32`; grouping operations in an `effect enum` imposes no common payload or return type across variants.

### Shadowing and Forwarding Same-Name Requests Outward

```flurry
fn with_halved_input() -> #[read_number] u32 {
    twice_input()# {
        read_number() => {
            let original = read_number()#;
            original / 2u32
        },
    }
}

test shadowed_outer_request {
    let result = with_halved_input()# {
        read_number() => 12u32,
    };
    println("{}", result);
}
```

This prints `12`. Inside `with_halved_input`, the inner arm intercepts `read_number`, queries the *outer* `read_number` handler to get `12u32`, halves it to `6u32`, and delivers `6u32` to `twice_input` (which doubles it back to `12u32`). The inner arm never recurses into itself.

### Early Result Delivery with `resume` in a Direct Arm

```flurry
effect scale(value: u32) -> u32;

fn use_scale() -> #[scale] u32 {
    let first = scale(0u32)#;
    let second = scale(4u32)#;
    first + second
}

test early_resume_direct {
    let result = use_scale()# {
        scale(value) => {
            if value == 0u32 {
                resume 1u32;
            }
            value * 2u32
        },
    };
    println("{}", result);
}
```

This prints `9`: the first request hits `resume 1u32;` and returns `1u32` early from that arm invocation; the handler stays installed, so the second request executes `value * 2u32` to return `8u32`.

### Effect Operation Returning an Error-Qualified Value

```flurry
enum InputErr {
    Missing,
}

effect try_read() -> !InputErr u32;

fn read_or_zero() -> #[try_read] u32 {
    let input = try_read()#;
    input! {
        .Missing => 0u32,
    }
}

test effect_with_error_return {
    let result = read_or_zero()# {
        try_read() => error InputErr.Missing,
    };
    println("{}", result);
}
```

This prints `0`. The `try_read` handler successfully delivers a `!InputErr u32` value, and `read_or_zero` subsequently eliminates `.Missing` with `! { ... }`. If `try_read`'s return type were changed to plain `u32`, the arm `try_read() => error InputErr.Missing` would be statically rejected.

### Direct Handler Borrowing and Mutating Caller State Safely

```flurry
effect accumulate(delta: u32) -> u32;

fn drive_steps() -> #[accumulate] u32 {
    let a = accumulate(3u32)#;
    let b = accumulate(4u32)#;
    a + b
}

test direct_borrow_state {
    var running = 10u32;
    let slot = running.ref;
    let sum = drive_steps()# {
        accumulate(delta) => {
            slot.* += delta;
            slot.*
        },
    };
    println("{} {}", sum, running);
}
```

This prints `30 17`: the first request updates `running` to `13u32` and returns `13u32`; the second updates `running` to `17u32` and returns `17u32`, yielding `sum = 30u32`. Notice that `let slot = running.ref;` is completely legal for mutating through `slot.*`, because `let` prevents rebinding `slot`, not mutating the pointee through `.ref`.

### Rejected Cases

```flurry
effect ask_u32(value: u32) -> u32;

-- Rejected 1: partial handler with no outer handler to receive forwarded requests.
fn uncovered_without_outer() -> u32 {
    ask_u32(2u32)# {
        ask_u32(0u32) => 10u32,
    }
}

-- Rejected 2: missing effect in function signature.
fn undeclared_effect() -> u32 {
    ask_u32(1u32)#
}
-- Rejected 3: mutating/rebinding a captured pointer slot mid-installation.
fn rebind_slot_during_handler() -> bool {
    var left = false;
    var right = false;
    var target = left.ref;
    let _ = touch()# {
        touch() => do {
            target = right.ref;
            target.*
        },
    };
    left and right
}

-- Rejected 4: returning an error value when the operation returns plain u32.
enum BadErr {
    Failed,
}

fn error_as_u32_rejected() -> u32 {
    ask_u32(1u32)# {
        ask_u32(_) => error BadErr.Failed,
    }
}
```

Summary of the four rejections:
1. `uncovered_without_outer`: `ask_u32(2u32)` is not covered by `ask_u32(0u32)`, and the enclosing function has an empty effect row so no outer `ask_u32` handler exists.
2. `undeclared_effect`: performs `ask_u32` without declaring `#[ask_u32]` (or `#ask_u32`) in its return type.
3. `rebind_slot_during_handler`: attempts to replace the captured pointer slot `target` *while* the handler is active (rebinding before installation or after completion is valid, but mid-installation replacement requires write-back semantics not granted to direct handlers).
4. `error_as_u32_rejected`: attempts to deliver `error BadErr.Failed` for an operation whose declared result type is `u32`, not `!BadErr u32`.

## Key Differences from Rust, Zig, C, and C++

- **No built-in scoped effect rows**: Rust, Zig, C, and C++ do not provide typed effect rows with occurrence-ordered handler installation.
- **Explicit callback and closure encodings**: C passes function pointers paired with `void*` environments; Rust and C++ pass closures or trait/template callbacks; Zig passes functions or comptime interfaces. While all of these express request/response patterns, none automatically tracks scoped occurrence routing, outer-environment re-binding on shadowed names, or partial-handler forwarding. A concrete closure environment is therefore not a drop-in replacement for an algebraic effect row. See [Rust Closures](https://doc.rust-lang.org/reference/types/closure.html).

## Runtime Implementation Design Guide

### Direct Entry Invocation and Context Switching

1. **Entry representation**: A direct handler entry consists of a handler function pointer paired with its environment pointer (or captured state).
2. **Invocation sequence**: Evaluate ordinary request arguments once in left-to-right order, invoke the resolved direct entry, and store the returned `Y` into the request's result slot.
3. **Logical vs. physical context switch**: Entering a direct arm switches the *logical* active handler context to the installation's outer context, and returning to the body restores the inner context. This logical transition does **not** require switching physical stacks. However, if a direct arm itself invokes an outer *capturing* operation, the entire call chain must still obey the suspendable-call ABI contract.
4. **Partial handling and forwarding**: Evaluate arm patterns and guards in source order. On miss, forward the original unconsumed arguments to the outer entry while preserving the relationship that resumes the body inside the current inner handler. A failed candidate match must never consume owned arguments still needed by the outer handler.

### Guards and Sequential Computation Patterns in Handler Arms

Handler guards (`pattern if guard`) and sequential computation patterns inside handler arm parameters follow Flurry's general candidate-observation rules:

- They may call named scalar functions as well as known `Copy` function values obtained from factories, local computation patterns, or `match` expressions.
- Their memory-read footprints merge into the installing function's memory summary, while their local assignments, temporary resources, and call cleanup boundaries belong to the active handler's execution environment.
- When a guard fails, cleanups already executed during candidate evaluation are **not** replayed; the request forwards to the outer handler, and resuming the body restores the original inner handler.
- The cleanup publisher traverses these pattern computations independently and never conflates them with function preconditions.
- Under closed direct `inline effect` fusion, these candidates become each request's own local `match`. Computation patterns in parameters and guard-local bindings are hygienically renamed so that factory/callback evaluation counts, candidate order, temporary resource drops, and request-argument drop order remain identical across both normal arm return and `resume`. Fusion never grants immunity from failure checks: if a factory or returned callable can reject or fail, the fused code must still satisfy the exact same failure-path resource verification.

## Compiler Implementation Guide

1. **Expand operation groups**: Lower `effect enum` declarations into distinct individual operation identities while retaining group projections for name lookup, row expansion, and diagnostics.
2. **Type-check requests**: Check request arguments against ordinary parameter rules and assign the operation's result type `Y` to `op(...)#`.
3. **Track shared environments and occurrences**: Check multiple requests within a shared permitted row while maintaining exact occurrence order for shadowed handlers.
4. **Check handler arms in outer context**: Verify arm patterns, guards, result delivery `Y`, and outer effects/errors; keep error-qualified results strictly on the error-type rules.
5. **Construct forwarding and exit edges**: Build forwarding evidence for uncovered/partial arms and dedicated cleanup successors for lexical `return`, `break`, and `continue` exits.
6. **Attempt `inline` fusion safely**: Perform joint inlining and handler elimination when `inline` intent and closure criteria hold; fall back cleanly with full rollback when they do not.
7. **Verify completeness**: Confirm that no lowered target retains missing entries, mismatched occurrence layers, or unsatisfied result deliveries.

Performance accounting and complexity analyses should separately track evidence routing, argument evaluation, pattern/guard matching, and arm body execution. Eliminating dynamic chain search through static evidence passing removes lookup overhead, but does not make arbitrary handler arm logic free.
