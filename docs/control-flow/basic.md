# Basic Control Flow

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/control-flow/basic.md)

## Introduction

Control flow determines how expressions and statements branch, iterate, and exit early. Flurry draws a crisp distinction between value-producing conditional constructs and effectful loop constructs:

- **`if` and `when` are expressions**: their branch results unify to a common type and can be bound directly to variables or returned from functions.
- **`while` and `for` are statements**: they control repetition and do not yield values through `break`.
- **Early exits** use `return`, `break`, and `continue`. When an early exit should execute only conditionally, append **`while cond`** (for example, `return x while ready`) rather than `if cond`, preventing syntactic ambiguity with expression-initial `if` and `when`.

This chapter specifies the surface syntax and control-flow semantics of `if`, `when`, `for`, `while`, labeled exits, and the control-flow forms of pattern matching (`if ... is ... do`, postfix `match`, `while ... is ... do`). Complete pattern syntax, custom `PatternView`s, and exhaustiveness rules are specified in [Pattern Matching](./pattern-matching/index.md). Compile-time `inline` control flow (`inline if`, `inline when`, `inline for`) is specified in [Comptime Blocks and `inline` Control Flow](../comptime/inlining-comptime-code.md).

---

## Grammar

```text
if_expr       -> if expr block (else (block | if_expr))?
when_expr     -> when { when_arm* }
when_arm      -> expr => (block | statement)
               | else => (block | statement)

for_stmt      -> for label? pattern in expr block
while_stmt    -> while label? expr block
label         -> : id

while_is      -> while label? expr is pattern do block
while_is_arms -> while label? expr is do { case_arm* }

if_is         -> if expr is pattern do block (else (block | if_is))?
if_is_arms    -> if expr is do { case_arm* }
post_match    -> expr match { case_arm* }

case_arm      -> pattern => (block | statement)

return_stmt   -> return expr? (while expr)?
break_stmt    -> break id? (while expr)?
continue_stmt -> continue id? (while expr)?
```

List separators follow [Grammar Style: Separators](../grammar/index.md#separators-attributes-and-semicolon-elision): arms (`when_arm`, `case_arm`) are separated by commas `,`; statements within a block are separated by semicolons `;`, with the trailing `;` **omitted when and only when the statement's last token is `}`**.

---

## Formal Specification

### `if` / `else`

- **Condition:** Must have type `bool`. If `true`, the `then` block executes; otherwise the `else` branch executes (if present).
- **Branch unification:** When `if` is used as a value-producing expression, all written branches must unify to a compatible result type.
- **`if` without `else`:** Valid both as a statement and as an expression.
  - When it can complete normally, its type is `void` (yielding `()`).
  - When static analysis proves that the selected branch never completes normally (for instance, `if true { return true; }`), its type is `never`.
- **`else if` chains:** `else if cond { ... }` is simply `else` followed directly by another `if` expression.

#### Constant Boolean Conditions and Definite Divergence

Constant boolean conditions propagate definite-exit information through control-flow analysis:

- `if true { return true; }` does not complete normally; its type is `never`, so no trailing fallback return expression is required afterward.
- Boolean `and` and `or` obey short-circuit semantics:
  - `true and do { return true; }` definitely diverges (`never`).
  - `false and do { return true; }` short-circuits and completes normally with value `false`.
  - An unknown left-hand operand cannot establish definite exit on the right-hand side.
- By contrast, bitwise `and` and `or` on `BitVec` **always evaluate both operands** and do **not** use boolean short-circuiting.
- **Untaken branches are still type-checked:** Even when a condition is statically constant (`if false { ... }`), the untaken branch is still checked for type, name, and resource validity (use `inline if` when static branch elimination before type-checking is desired).

#### Truth Table for Definite Divergence (`never`)

| Expression | Evaluates RHS / Body? | Resulting Type | Explanation |
|------------|-----------------------|----------------|-------------|
| `if true { return 1; }` | Always enters `then` | `never` | Selected branch diverges; no `else` needed |
| `if false { return 1; }` | Never enters `then` | `void` | Completes normally with `()`; `then` still type-checked |
| `if flag { return 1; }` | Runtime dependent | `void` | May fall through when `flag == false` |
| `true and do { return true; }` | Always evaluates RHS | `never` | Short-circuit does not trigger |
| `false and do { return true; }` | Skips RHS | `bool` (`false`) | Short-circuits immediately to `false` |
| `false or do { return true; }` | Always evaluates RHS | `never` | Short-circuit does not trigger |
| `true or do { return true; }` | Skips RHS | `bool` (`true`) | Short-circuits immediately to `true` |
| `flag and do { return true; }` | Runtime dependent | `bool` | Unknown LHS prevents static divergence proof |
| `when { false => false, true => return true }` | Reaches second arm | `never` | All reachable arms diverge |
| `when { flag => (), true => return true }` | May complete at arm 1 | `void` | Earlier reachable normal arm is not overridden |

---

### `when`

`when` is a flat, expression-oriented multi-way conditional that eliminates deep `else if` nesting:

- **Evaluation order:** The boolean condition on the left side of each arm is evaluated sequentially in source order; the **first** arm whose condition evaluates to `true` executes, and no subsequent conditions are evaluated.
- **Fallback arm:** Written `else => ...`, matching unconditionally if no earlier arm matched.
- **Result typing:** All arms must unify to a consistent result type when `when` produces a value.
- **`when` without `else`:** Valid and follows the same rule as `if` without `else`:
  - Normally completes with type `void` (`()`).
  - Has type `never` when the condition sequence statically guarantees that every reachable path exits—for example, `when { false => false, true => return true }`.
  - An earlier arm that is reachable and completes normally is **never** overridden by a later diverging arm.

---

### `for` and `while` Loops

- **`for label? pattern in expr block`:** Iterates over `expr`, matching each yielded element against `pattern`. Containers implement `IntoIterator` to provide default iteration; iterators implement `Iterator`.
- **`while label? expr block`:** Repeatedly evaluates `expr` (must be `bool`) and executes `block` while `true`.
- Both `for` and `while` are **statements** (not value-returning expressions).

#### Loop Labels and Unified Namespace Resolution

Loops may carry an explicit label prefixed with `:`: `for:outer ...` or `while:scan ...`.

- `break name` and `continue name` target the enclosing loop labeled `:name`.
- Unlabeled `break` and `continue` target the innermost enclosing loop.
- **Unified namespace:** Loop labels share the **same namespace** as ordinary lexical names (see [Paths and Shadowing](../code-organization/scope-and-paths.md)).
  - An inner local binding with the same name **shadows** an outer loop label.
  - If `break name` or `continue name` resolves to a non-label binding (such as a local variable), the compiler **statically rejects** it; name resolution never skips over a shadowing binding to hunt for an outer label.

```flurry
-- Rejected: local binding `row` shadows loop label `:row`
fn shadowed_label_rejected() {
    for:row r in 0..4 {
        let row = r;
        -- break row; -- static error: `row` resolves to local variable, not a loop label
    }
}
```

#### Push-Based `Iterator` Protocol for `for` Loops

Ordinary `for` loops are wired directly to source-defined `Iterator` implementations rather than a hardcoded pull-based `__next__` ABI:

1. **Single evaluation:** The iterable expression is evaluated **once**, outside the element scope and outside the generated delivery handler.
2. **Evidence-based dispatch:** The loop invokes `iterate(self)` using ordinary `Iterator` trait evidence. Generic loops require explicit `Iterator` (or `IntoIterator`) trait evidence; having a method coincidentally named `iterate` does not confer iteration capability.
3. **Zero-overhead fusion:** The generated delivery handler and the iterator producer can be inlined and fused jointly; no `__next__` call or optional-pull ABI is generated.
4. **Pattern matching, guards, and per-iteration scope:**
   - Element patterns and guards follow standard handler observation, match commitment, and failure cleanup rules.
   - If the element pattern (or its guard) fails to match, that element is skipped and iteration advances to the next element.
   - When matching succeeds, execution enters a fresh scope for that iteration's loop body.
5. **Control transfers and resource cleanup:**
   - `continue` ends the current iteration and resumes delivery of the next element.
   - `break` terminates the producer and exits the target loop.
   - `return` returns from the lexically enclosing function.
   - Nested loop labels always refer to the source-level loops.
   - On any early exit (`break`, `return`, error/effect exit), both the currently bound element and any undelivered resources held by the producer are deterministically cleaned up according to Flurry's drop protocol.

```flurry
fn contains_true() -> bool {
    let first: ?bool = false;
    let second: ?bool = true;
    for true in first.as(Iterator).chain(second) {
        return true;
    }
    false
}
```

#### Driver Configuration and Trait Shape of `Iterator` and `IntoIterator`

- **`Iterator` protocol:**
  - Brought into scope by `builtin.prelude`.
  - The driver binds the protocol declaration via `--iterator-protocol package.module.Trait` or the sysroot `iterator-protocol` configuration entry; the built-in default is `builtin.iterator.Iterator`.
  - Required shape: an associated type `Item: Type` and a runtime method `iterate(self)` taking `self` by value and returning a computation whose sole effect operation is a direct inline effect taking one `Item` and returning `void`, with the computation itself returning `void`.
  - The effect operation identity is obtained from the `iterate` method signature; it is **not** required to be named `emit_item`.
- **`IntoIterator` protocol:**
  - Containers provide default conversion to an iterator by implementing `IntoIterator`:

    ```flurry
    struct Container { value: ?bool }

    impl IntoIterator for Container {
        assoc Iter: Type = ?bool;

        fn into_iter(self) -> ?bool { self.value }
    }

    fn visit(container: Container) {
        for value in container {
            assumes value;
        }
    }
    ```

  - The driver selects this protocol via `--into-iterator-protocol` or `into-iterator-protocol`, defaulting to `builtin.iterator.IntoIterator`.
  - Required shape: an associated type `Iter: Type` and a runtime method `into_iter(self) -> Iter` taking `self` by value, where `Iter` must itself possess `Iterator` evidence at the loop site.
  - Consequently, iterating over a generic container type `I` requires **both** constraints: `I :- IntoIterator` and `I.as(IntoIterator).Iter :- Iterator`.

#### Resolution Priority Between `Iterator` and `IntoIterator`

| Context | Resolution Rule |
|---------|-----------------|
| **Generic body** | Uses declared `Iterator` evidence first. If only `IntoIterator` evidence is declared, uses `into_iter`—this choice stays fixed and does **not** change later if a concrete instantiation type happens to implement both `Iterator` and `IntoIterator`. |
| **Concrete type (no declared generic evidence)** | Queries `Iterator` first. Queries `IntoIterator` **only** when no `Iterator` implementation exists. A pending or conflicting concrete `Iterator` query reports an error immediately and is **never** masked by falling back to `IntoIterator`. |

Additional conversion invariants:
- Both the source expression and `into_iter` execute **exactly once**, before the loop target and delivery handler are installed.
- Resources transferred or consumed during `into_iter` follow normal function-call move and drop rules.
- The resulting iterator installs its delivery handler **once**; the compiler never recursively chains multiple `IntoIterator` conversions.

#### Lifecycle Timeline of a Push-Based `for` Loop

Every `for pattern in source { body }` executes through five strictly ordered phases:

1. **Source evaluation:** `source` evaluates once in the enclosing scope (outside any per-element scope or delivery handler).
2. **Optional conversion:** If `IntoIterator` was selected, `into_iter(source)` runs once, consuming `source` and yielding the `Iterator` value `iter`.
3. **Delivery handler installation:** A direct inline delivery handler is installed for the single `(Item) -> void` effect operation declared by `iter`'s `Iterator.iterate` signature, and `iter.iterate()` begins pushing elements.
4. **Per-element match and body execution:** For each pushed `Item`:
   - Match `Item` against `pattern` (including any pattern guard under observation-phase restrictions).
   - If the pattern fails, drop the unmatched `Item` cleanly and return `()` to the producer to request the next element.
   - If the pattern succeeds, enter a fresh lexical scope for `body`. `continue` exits this iteration's scope (running drops in reverse order) and yields control back to the producer; `break` unwinds the producer cleanly and jumps to the target loop exit; `return` unwinds both the iteration scope and the producer before returning from the function.
5. **Normal exhaustion:** When `iterate(self)` returns `void`, the delivery handler tears down and execution continues after the `for` statement.

#### Generic Iteration Example

```flurry
-- Generic function over any container implementing IntoIterator
fn count_matching(container: C) -> usize
where
    C :- IntoIterator,
    requires C.as(IntoIterator).Iter :- Iterator,
    requires C.as(IntoIterator).Iter.as(Iterator).Item == bool,
{
    var count: usize = 0;
    for true in container {
        count += 1;
    }
    count
}
```

Note how both `C :- IntoIterator` and `C.as(IntoIterator).Iter :- Iterator` are stated explicitly in the `where` clause so normalization verifies the generic body completely at its definition site.

#### Guard, Comptime, and `resume` Boundaries in `for` Loops

- **Not a comptime effect entry:** Ordinary `for` is not a compile-time effect execution entry point. For bounded `Integer` ranges or compile-time unrolling/iteration, see [Comptime Blocks and `inline` Control Flow](../comptime/inlining-comptime-code.md).
- **Guard observation discipline:** Guards on a `for` element pattern retain pattern-observation restrictions—they may not smuggle external state mutations or unproven failure cleanup into the post-match loop body. To count or trace deliveries, use a producer `inspect` adapter or logic inside the loop body. An always-false guard never suppresses type or stage errors in the loop body.
- **`resume` boundary across generated delivery handler:** Because current IR `resume` does not carry an explicit lexical handler target, a `for` loop body cannot `resume` an **enclosing outer handler** across the generated iterator delivery handler; such a path is rejected to prevent resuming the wrong handler. An explicit handler installed *inside* the `for` loop body may still use its own `resume` freely.

---

#### Diverging Loops and Conservative Exit Analysis

When a loop has **no reachable normal exit**, its internal control-flow type is `never`. This does **not** give `while` a value-producing result or allow `break` to carry a value; rather, it informs downstream type-checking that code following the loop is unreachable, so enclosing functions need not supply a dummy trailing return expression:

```flurry
fn spin() -> bool {
    while true {}
}

fn ready() -> bool {
    while true {
        return true;
    }
}
```

The compiler applies a **sound, conservative exit analysis**:

- Literal boolean conditions and their `not` / `and` / `or` combinations eliminate unreachable branches.
- Any `break` guarded by an unknown condition is treated as a possible normal exit.
- `break` inside nested loops is matched precisely against its target loop label; a `break` inside an effect handler that jumps out of the installer's loop counts as a normal exit of that loop.
- A `match` on a known literal or constructed tuple, struct, or enum value eliminates unmatched **pure** patterns in arm order—for example, `true match { true => continue, false => break }` does **not** create a normal exit for its enclosing loop.
- Any executable computation inside a pattern, an unknown scrutinee, or a pattern that cannot be statically decided is handled conservatively so no potential exit is missed.
- Scrutinee evaluation and guard checking are **never** skipped even when the selected arm is statically known.
- Unnormalized numeric spellings and structures exceeding the analysis budget are treated conservatively as unknown.
- This analysis does **not** attempt to prove general program termination, nor does it waive type checking or resource checking inside the loop body.

| Loop Construct | Static Exit Analysis Result | Requires Trailing Return? |
|----------------|-----------------------------|---------------------------|
| `while true {}` | No normal exit (`never`) | No |
| `while true { return true; }` | No normal exit (`never`) | No |
| `while true { break while cond; }` (unknown `cond`) | Possible normal exit (`void`) | Yes |
| `while true { true match { true => continue, false => break } }` | No normal exit (`never`) | No |
| `while true { Signal.ready((true, false)) match { .ready((true, false)) => continue, _ => break } }` | No normal exit (`never`) | No |
| `while true { Signal.ready(pair) match { .ready((true, false)) => continue, _ => break } }` (unknown `pair`) | Possible normal exit (`void`) | Yes |
| `while:outer true { while true { break; } }` (inner unlabeled `break`) | Outer has no normal exit (`never`) | No |
| `while:outer true { while true { break outer; } }` (labeled `break outer`) | Outer has normal exit (`void`) | Yes |
| `while true { comp.use(handler_with_break); }` (handler breaks installer loop) | Possible normal exit (`void`) | Yes |

```flurry
enum Signal { idle, ready(Tuple<bool, bool>) }

fn wait_forever() -> bool {
    while true {
        Signal.ready((true, false)) match {
            .ready((true, false)) => continue,
            _ => break,
        }
    }
}
```

In `wait_forever`, the compiler proves that the first arm always matches, so the loop has no reachable normal exit and the function requires no trailing `bool` value. If the payload is replaced by a runtime parameter, exit remains possible and a trailing return value is required.

---

### `while ... is ... do`

Pattern-driven loops evaluate and match on every iteration before executing the loop body:

- **`while label? expr is pattern do block`:** Evaluates `expr` and matches against `pattern` at the start of each iteration; if matching succeeds, enters `block` with the pattern bindings in scope; if matching fails, exits the loop normally.
- **`while label? expr is do { case_arm* }`:** Multi-arm pattern loop; repeats as long as any arm matches, exiting when no arm matches (or on `break`).

```flurry
-- Multi-arm `while ... is do`: processes distinct events until `null`
fn pump_events(stream: *EventStream) {
    while:pump stream.poll() is do {
        .data(chunk)? => handle_chunk(chunk),
        .flush? => flush_output(),
        .shutdown? => break pump,
    }
}
```

Notice that `while ... is do { ... }` is **not** required to be exhaustive: any value that matches none of the listed arms (such as `null` when all arms use `...?`) simply terminates the loop cleanly.

---

### `if ... is ... do` and Postfix `match`

Pattern-driven branching is available in three unified forms:

- **`if expr is pattern do block (else ...)?`:** Single-pattern branch with optional `else` (or `else if ... is ...`).
- **`if expr is do { case_arm* }`:** Prefix multi-arm match form. Accepts the `inline` modifier (`inline if expr is do { ... }`, see comptime chapter) and degenerates cleanly to the single-pattern form when a single `pattern` appears before `do`.
- **`expr match { case_arm* }`:** Postfix multi-arm match form designed for left-to-right chaining.

All three share the same `case_arm` semantics, occurrence typing, and exhaustiveness rules specified in [Pattern Matching](./pattern-matching/index.md).

#### Choosing Between `if`, `when`, `if ... is ... do`, and `match`

| Construct | Best Used When | Exhaustive? | Value-Producing? |
|-----------|----------------|-------------|------------------|
| `if cond { ... } else { ... }` | Binary boolean condition | Yes (with `else`); `void` without `else` | Yes |
| `when { c1 => ..., else => ... }` | Three or more independent boolean predicates | `void` without `else`, or `never` if all reachable arms diverge | Yes |
| `if expr is pat do { ... }` | Single refutable pattern extraction with optional fallback | Not required | Yes (with `else`) / `void` |
| `if expr is do { ... }` | Multi-arm pattern dispatch, or `inline if expr is do` | **Required** | Yes |
| `expr match { ... }` | Postfix/chained multi-arm pattern dispatch | **Required** | Yes |

---

### `return`, `break`, and `continue`

| Statement | Behavior | Carries Value? | Optional Condition |
|-----------|----------|----------------|--------------------|
| `return expr?` | Returns from the lexically enclosing function | Yes (`expr`, or implicit `()`) | `while cond` |
| `break label?` | Exits the target (or innermost) loop | **No** | `while cond` |
| `continue label?` | Proceeds to the next iteration of the target (or innermost) loop | **No** | `while cond` |

Appending **`while cond`** makes any of these transfers conditional—the transfer executes **only when `cond` evaluates to `true`**:

```flurry
return x while ready;
break outer while done;
continue while item.is_empty();
```

When `while cond` is present on `return expr while cond`, the condition controls whether the return transfer occurs. Using `while` rather than `if` as the guard keyword avoids syntactic collisions with prefix `if` expressions when a statement is malformed or edited incrementally.

#### Common Rejected Control-Flow Forms

Understanding what Flurry statically rejects clarifies the exact boundaries between expressions, statements, labels, and guards:

```flurry
-- Rejected 1: `while` and `for` are statements, not value-producing expressions
-- let bad = while true { break 42; }; -- static error: `break` carries no value and `while` is a statement

-- Rejected 2: conditional exit guard uses `while`, NOT `if`
-- fn bad_guard(x: i32) -> i32 {
--     return x if x > 0; -- syntax error: write `return x while x > 0;`
--     0
-- }

-- Rejected 3: `if` branches in expression position have incompatible types
-- fn bad_if(flag: bool) -> i32 {
--     if flag { 1 } else { "two" } -- static error: branch type mismatch (i32 vs str)
-- }

-- Rejected 4: `if` without `else` used where a non-void value is expected
-- fn missing_else(flag: bool) -> i32 {
--     if flag { 1 } -- static error: `if` without `else` has type `void`, expected `i32`
-- }

-- Rejected 5: `break` or `continue` outside any enclosing loop
-- fn stray_break() {
--     break; -- static error: no enclosing loop target
-- }

-- Rejected 6: missing `do` in `if ... is` or `while ... is`
-- fn missing_do(opt: ?i32) {
--     if opt is n? { println("{}", n); } -- syntax error: write `if opt is n? do { ... }`
-- }
```

#### Cleanup Order on Early Exits

When `return`, `break`, or `continue` executes (either unconditionally or after its `while cond` guard evaluates to `true`), Flurry runs deterministic drop elaboration for every initialized live local binding belonging to scopes exited by the transfer, strictly in reverse declaration order:

```flurry
fn early_exit_cleanup(flag: bool) {
    let outer_guard = acquire("outer");
    for:scan i in 0..10 {
        let iter_guard = acquire("iter");
        if flag and i == 3 {
            -- Drops `iter_guard`, unwinds the `for` producer, then exits `:scan`;
            -- `outer_guard` remains live until `early_exit_cleanup` returns.
            break scan;
        }
        -- Normal iteration end drops `iter_guard` here.
    }
    -- Function exit drops `outer_guard` here.
}
```

---

## Common Examples

```flurry
-- `if` as an expression: branch results feed directly into the return value
fn letter_grade(score: i32) -> str {
    if score >= 90 {
        "A"
    } else if score >= 80 {
        "B"
    } else if score >= 60 {
        "C"
    } else {
        "F"
    }
}

-- `if` without `else`: type is `void` when completing normally
fn maybe_log(ready: bool) {
    if ready {
        println("ready");
    }
}

-- `when`: flat multi-condition expression, first matching arm wins, `else` fallback
fn http_class(code: i32) -> str {
    when {
        code >= 200 and code < 300 => "success",
        code >= 300 and code < 400 => "redirect",
        code >= 400 and code < 500 => "client_error",
        code >= 500 and code < 600 => "server_error",
        else => "unknown",
    }
}

-- `for` / `while` as statements with labeled `break` / `continue`
fn find_cell(grid: List<List<i32>>, target: i32) -> ?Tuple<i32, i32> {
    for:row r in 0..grid.len() {
        for:col c in 0..grid.get(r).len() {
            continue col while grid.get(r).get(c) < 0;
            if grid.get(r).get(c) == target {
                return (r, c); -- non-null payload lifted into ?Tuple<i32, i32>
            }
        }
    }
    null
}

fn drain_queue(q: *Queue<Event>) {
    while not q.is_empty() {
        let ev = q.pop();
        handle(ev);
    }
}

-- Conditional early exits using `while` (not `if`)
fn first_even(nums: List<i32>) -> ?i32 {
    for n in nums {
        return n while n % 2 == 0;
    }
    null
}

fn skip_noise(lines: List<str>) {
    for line in lines {
        continue while line.len() == 0;
        process_line(line);
    }
}

-- `while is`: exits loop as soon as pattern match fails (`do` is required)
fn sum_available(iter: *Iter<?i32>) -> i32 {
    var total = 0;
    while iter.next() is n? do {
        total = total + n;
    }
    total
}

-- `if is` and postfix `match` control-flow forms
fn describe_shape(shape: Shape) -> str {
    shape match {
        .circle(r) => "circle",
        .rectangle(w, h) => "rectangle",
        .point => "point",
    }
}

fn use_circle_only(shape: Shape) {
    if shape is .circle(r) do {
        draw_circle(r);
    } else {
        eprintln("not a circle");
    }
}

fn dispatch(shape: Shape) {
    if shape is do {
        .circle(r) => draw_circle(r),
        .rectangle(w, h) => draw_rect(w, h),
        .point => draw_point(),
    }
}
```

*(Host container types such as `List`, `Queue`, `Iter`, and `Shape` above are illustrative; refer to `std` for concrete standard library definitions.)*

---

## Summary of Design Choices

| Aspect | Flurry Rule |
|--------|-------------|
| Expressions vs. statements | `if` and `when` are expressions; `for` and `while` are statements |
| Multi-way branching | `when { expr => ..., else => ... }` with comma-separated arms |
| Conditional exits | `return` / `break` / `continue` guarded with trailing `while cond` |
| Pattern branching | Prefix `if ... is ... do` (supports `inline`) and postfix `expr match { ... }` coexist |
| Infinite loops | `while true { ... }` (no separate `loop` keyword) |
| Loop exits | `break` and `continue` carry no value |

---

## Runtime Implementation Guidance

1. **`if` and `when`:** Evaluate conditions sequentially (`when` short-circuits on the first `true` arm) and enter the selected block. In expression position, write the selected branch result to the destination; an `if` or `when` without `else` that completes normally yields `()`.
2. **`while` and `for`:** Construct loop headers and exits for conditions or push-based `Iterator` delivery handlers; bind labels to their corresponding exit and continuation targets.
3. **`while is`:** Evaluate the scrutinee and run pattern matching at each iteration; leave the loop cleanly when matching fails.
4. **`return`, `break`, and `continue`:** Evaluate any optional `while cond` guard before performing the jump, running deterministic drop elaboration for all live bindings along the exited scopes. `break` and `continue` carry no value channel.
5. **Static rejections:** Incompatible branch result types in expression position, invalid or shadowed non-label jump targets, and `break` / `continue` outside any enclosing loop are compile-time errors.

### Interaction with Occurrence Typing, Effects, and Verification

Basic control flow integrates directly with three adjacent Flurry subsystems:

- **Occurrence typing (PTC):** Inside the `then` branch of `if x != null { ... }`, an `if x is pat do { ... }` body, or a `when` arm, PTC records the proved path condition (and the negated conditions of all prior `when` arms) to refine type-level propositions and narrow qualified types. See [Occurrence Typing](../type/propositional-constraints/occurrence-typing.md).
- **Algebraic effects and handlers:** A `break` or `return` executed inside a handler installed within a loop or function unwinds active frames cleanly according to the [Effect ABI](../algebraic-effect-and-delimited-continuation/effect-abi.md), running drop elaboration on every exited scope. As noted in the `for` specification above, `resume` inside a `for` body cannot currently cross the synthesized iterator delivery handler to resume an enclosing outer handler, while explicit inner handlers installed inside the loop body may resume themselves normally.
- **Verification and loop invariants:** In `verified` functions, `while` and `for` loops may carry `invariant` and `decreases` specifications to prove functional correctness and termination statically; see [Function Contracts and Effects](../functions/contracts-and-effects.md) and [Safety Tiers](../program-verification/safety.md).

### Summary of `for` Loop Protocol Binding Configuration

| Protocol | Default Identity | Sysroot Config Key | CLI Override Flag | Required Members |
|----------|------------------|--------------------|-------------------|------------------|
| `Iterator` | `builtin.iterator.Iterator` | `iterator-protocol` | `--iterator-protocol` | `assoc Item: Type`, runtime `fn iterate(self)` returning computation with single `(Item) -> void` direct inline effect and `void` result |
| `IntoIterator` | `builtin.iterator.IntoIterator` | `into-iterator-protocol` | `--into-iterator-protocol` | `assoc Iter: Type`, runtime `fn into_iter(self) -> Iter` with `Iter :- Iterator` at loop site |

### Guarded Exit Evaluation Order

For `return expr while cond`, `break label while cond`, and `continue label while cond`:

```flurry
-- Idiomatic flat guard returns (avoids nested `if` blocks)
fn validate_and_scale(input: i32, limit: i32) -> i32 {
    return 0 while input <= 0;
    return limit while input >= limit;
    input * 2
}
```

When `cond` evaluates to `false`, the transfer does not execute and control proceeds immediately to the next statement. When `cond` evaluates to `true`, the control transfer executes immediately after running reverse-order drops for every live local binding exited by the jump.

### Nested Loop Labels and `while` / `for` Interaction Patterns

Labels attach directly to `for` and `while` (including `while ... is ... do`) via `:name` and can target any enclosing loop regardless of whether inner loops are `for`, `while`, or `while ... is ... do`:

```flurry
fn find_first_matching_token(batches: List<Batch>, needle: u32) -> ?u32 {
    for:outer batch in batches {
        var cursor = batch.cursor();
        while:inner cursor.next() is tok? do {
            -- Skip blank padding inside the inner `while is` loop
            continue inner while tok == 0u32;
            -- Abort the outer `for` loop immediately on an end-of-stream sentinel
            break outer while tok == 0xFFFF_FFFFu32;
            -- Return directly from the function when the target is found
            return tok while tok == needle;
        }
    }
    null
}
```

In this example:
- `continue inner` advances only the inner `while:inner` loop, preserving the current `batch`.
- `break outer` drops `cursor` and any live per-iteration bindings, cleanly unwinds the `for:outer` producer handler, and exits straight to `null`.
- `return tok` drops `cursor`, unwinds the `for:outer` producer handler, and delivers `tok` as the `?u32` return value.

### Expression-Block vs. Statement-Block Semicolon Interaction

Because `if`, `when`, and postfix `match` end with a closing brace `}` while `return`, `break`, and `continue` typically end with an identifier or expression, remember the single lexical rule from [Lexical Structure](../basics/lexical.md):

```flurry
fn dispatch_code(code: i32) -> str {
    let category = when {
        code < 0 => "negative",
        code == 0 => "zero",
        else => "positive",
    } -- ends with '}': no trailing semicolon

    if code == 0 {
        return "exact_zero"; -- ends with literal: semicolon required
    } -- ends with '}': no trailing semicolon

    category -- final block expression: no trailing semicolon
}
```

### Summary of `for` Element Pattern vs. Loop Body Restrictions

| Position in `for pat in iter { body }` | Allowed Operations | Rejected Operations |
|----------------------------------------|--------------------|---------------------|
| `iter` (source expression) | Evaluated once before handler installation; may move/convert via `into_iter` | Recursive `IntoIterator` chaining |
| `pat` and its guard `if cond` | Pure/observation pattern checks; failed match skips element cleanly | Smuggling external state mutation or unproven failure cleanup into body; hiding body type/stage errors behind always-false guard |
| `body` | Arbitrary statements, `continue`, `break`, `return`, inner effect handlers using their own `resume` | Crossing the synthesized delivery handler to `resume` an enclosing outer handler |

---

## Compiler Implementation Guidance

1. **Parsing:** Follow the productions in this chapter strictly: `when` arms use `expr =>`, exit guards use `while`, `is` requires `do`, and list separators follow `,` (arms) vs. `;` (statements with `}` elision).
2. **Type checking:** Check `if` and `when` as expressions (including `never` propagation for statically diverging conditions/arms) and `while` / `for` as statements (with conservative exit analysis for `never` loops).
3. **Label resolution:** Resolve named `break` / `continue` targets through the unified lexical name lookup, then verify the resolved symbol is an enclosing loop label; unlabeled jumps select the innermost enclosing loop.
4. **Shared pattern pipeline:** `if is do`, `while is do`, and postfix `match` share the same `case_arm` checking and exhaustiveness entry points defined in [Pattern Matching](./pattern-matching/index.md).
5. **Grammar alignment:** Wherever [docs/grammar/syntax](../grammar/syntax) diverges from the confirmed rules in this chapter, this chapter is authoritative and the draft grammar file should be updated to match.
6. **Protocol lowering for `for` loops:**
   - Resolve `Iterator` and `IntoIterator` declaration identities strictly from driver configuration (`--iterator-protocol` / `iterator-protocol` and `--into-iterator-protocol` / `into-iterator-protocol`) rather than hardcoding trait names.
   - Extract the delivery effect operation identity directly from `Iterator.iterate`'s signature without assuming the name `emit_item`.
   - Enforce the current `resume` boundary check rejecting `resume` targeting an outer handler across the synthesized delivery handler while still allowing explicit inner handlers inside the loop body to `resume` themselves.
   - Preserve exact source evaluation order: iterable expression once, optional `into_iter` once, delivery handler installation once, and full drop elaboration for both current elements and undelivered producer state along every `continue`, `break`, `return`, and error exit path.
