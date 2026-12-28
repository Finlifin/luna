# Comptime Blocks and Inline Control Flow

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/comptime/inlining-comptime-code.md)

## Overview

Many systems programs know their *structural control flow* at compile time—which algorithm variant to emit, how many fields a tuple contains, or which bit-width specialized loop to unroll—while the *values* flowing through that structure arrive only at runtime. Flurry separates those two concerns with **`comptime` blocks** and **`inline` control flow**:

- **`comptime { ... }` blocks** execute arbitrary compile-time computations directly inside an enclosing scope (including inside a runtime function) without ever accessing unavailable runtime values.
- **`inline` branches (`inline if`, `inline when`, `inline if ... is ...`) and `inline for` loops** resolve branch selection and loop unrolling at compile time, emitting only the chosen residual runtime operations into the compiled program.

Unlike purely textual conditional compilation, Flurry's `inline` control flow integrates tightly with `ordinary` definition-site checking, propositional type constraints (PTC), resource cleanup analysis, and runtime purity verification.

---

## Syntax

Non-terminals `expr`, `pattern`, `label`, `block`, and `case_arm` reuse the [Global Grammar](../grammar/syntax). The local forms introduced by this chapter are:

```text
comptime_block  -> comptime { (definition | statement)* }
inline_if       -> inline if expr block (else block)?
inline_when     -> inline when { condition_arm* else_arm? }
inline_if_is    -> inline if expr is pattern do block (else block)?
inline_if_match -> inline if expr is do { case_arm* }
inline_for      -> inline for label? pattern in expr block
condition_arm   -> expr => (block | statement)
else_arm        -> else => (block | statement)
```

List items are separated by commas and ordinary statements terminate with semicolons; statements ending in `}` omit a trailing semicolon (see [Grammar Style](../grammar/index.md)). For runtime control flow, see [Basic Control Flow](../control-flow/basic.md).

---

## Normative Semantics

### `comptime` Blocks

1. **Stage and checking regime:** A `comptime { ... }` block executes in the `comptime` stage under the `loose` checking regime.
2. **Enclosing and nested scopes:** A `comptime` block may appear inside a `runtime` definition; the enclosing runtime definition remains under `ordinary` checking. If a `runtime` function is defined *inside* a `comptime` block, that nested runtime function also reverts to `ordinary` checking.
3. **Result flow:** The block's value may feed subsequent compile-time expressions directly. When its result enters runtime data flow, it follows the target type's cross-stage protocol ([Cross-Stage Value Passing](./quoting-and-splicing.md)).
4. **Strict stage barrier:** Writing `comptime { ... }` inside a runtime function never grants permission to read the runtime function's runtime parameters or runtime locals.

### `inline` Branching (`inline if`, `inline when`, and `inline` Pattern Matching)

`inline if`, `inline when`, `inline if ... is pattern do ...`, and `inline if ... is do { ... }` choose their active branch at compile time. Operations inside the selected branch that belong to the runtime stage survive into the generated instance; unselected branches do not emit runtime code.

#### Definition-Site Checking and Proposition Extraction

1. **Checking unselected branches in `ordinary` context:** Under `ordinary` normalization, the compiler validates operations across branches at definition time rather than postponing all type checking until a concrete instantiation selects a branch.
2. **Condition flexibility:** An `inline` condition may be any `comptime bool` expression. The compiler attempts to extract a well-formed PTC proposition from the condition:
   - When extraction succeeds, the positive proposition enters the `then` branch's fact environment and its negation enters the `else` branch's fact environment.
   - When extraction cannot produce a well-formed proposition, each branch is checked with the condition treated as an unknown `bool`, adding no synthetic path facts.
3. **Unknown condition invariants:** An unknown condition is **never** treated as `false`, and checking both branches never triggers evaluation side effects of either branch.

#### `inline when` Evaluation Order

- Conditions in `inline when` are evaluated strictly in source order.
- Once an arm's condition evaluates to `true`, its body is selected and **no subsequent arm conditions are evaluated**.
- A trailing `else => ...` acts as the fallback when no earlier arm matches.
- If no arm matches and no `else` arm is present, the expression produces `void`.
- Nested `inline` branches inside an unselected outer arm are still checked for typing and stage legality, without evaluating their conditions.

```flurry
pure comptime fn check_step(n: Integer) -> bool {
    n == 1
}

fn dispatch_level(comptime level: Integer, payload: i32) -> i32 {
    inline when {
        level == 0 => payload,
        check_step(level) => payload * 2,
        else => inline if level == 2 {
            payload * 4
        } else {
            payload * 8
        },
    }
}
```

When instantiated with `level = 0`, `dispatch_level` hits the first arm immediately: `check_step(0)` is never evaluated, and the nested `inline if level == 2` inside `else` is checked during normalization for type/stage legality without executing its condition.

#### `inline` Condition Proposition Extraction Matrix

| Condition Shape in `inline if` / `inline when` | Proposition Extracted for `then` / `else`? | Behavior During `ordinary` Normalization |
|---|---|---|
| Well-formed PTC predicate (e.g., `T == bool`, `Type.predicates.is_tuple(T)`) | Yes (`P` on `then`, `not P` on `else`) | Enables type-refined operations in each respective branch. |
| Arbitrary `comptime bool` expression (e.g., user `comptime fn` without extractable PTC form) | No (treated as unknown `bool`) | Both branches checked conservatively without synthetic path facts; unknown is never treated as `false`. |
| Runtime `bool` expression (depends on runtime parameter/local) | **Rejected** | Stage error: dynamic runtime values must use ordinary `if` / `when`. |

#### Closed-Type `comptime` Functions and Dynamic VM Control Flow

Inside a closed-type `comptime fn`, ordinary parameters and mutable local variables are supplied per invocation. Consequently, `inline if`, `inline when`, and `inline` pattern matches may remain checked control flow inside `ComptimeVm`: selection runs during each invocation without requiring call-site arguments during definition checking or altering the parameter's ABI:

```flurry
comptime fn choose(flag: bool) -> bool {
    inline if flag { true } else { false }
}

comptime fn check_choices() -> bool {
    var flag = true;
    let first = choose(flag);
    flag = false;
    first and not choose(flag)
}
```

Each invocation observes the current value of `flag`; conditions evaluate strictly along taken control flow, and unselected branches never execute. All branches remain type-checked and stage-checked—for example, an unselected branch still cannot call a runtime-only function. Quoted runtime code and open definitions producing residual runtime instances continue to use specialized inline lowering.

#### `inline` Pattern Matching, Type-Tuple Patterns, and Normal-Form Head Patterns

`inline if scrutinee is do { ... }` and `inline if scrutinee is pat do ...` follow deterministic compile-time matching rules:

1. **Scrutinee and arm order:** The scrutinee is evaluated once. Arms are tested in source order.
2. **Guards and sequential pattern computations (`and ... is ...`):** Nested guards and `and ... is ...` transformations execute in matching order via required invocation. If a guard fails, candidate bindings roll back and matching continues with the next arm. Once an arm succeeds, no subsequent arm guards or computations execute.
3. **Constant delivery:** Bound values from the winning arm are delivered to the residual runtime body as compile-time constants. Exact `Integer` and `Float` bindings remain compile-time constants usable in nested `inline` decisions without allocating runtime storage—even if unused—while preserving the stage rule that exact `Integer`/`Float` values cannot be returned as ordinary runtime function results.
4. **Exhaustiveness and freezing:** Every arm is checked for types and exhaustiveness. If a bound result cannot be frozen into a supported immutable constant, the compiler reports a diagnostic rather than silently skipping the arm.
5. **Type-tuple patterns:** Matching a `Type` against a tuple pattern reads the bound `Tuple` protocol's element view (and behaves identically for internal structural tuples), checking nesting and arity. Bound `Type` and `meta.List<Type>` bindings are delivered as compile-time constants with zero runtime storage:

```flurry
typealias Pair = Tuple<bool, Tuple<bool, bool>>;

fn has_expected_elements() -> bool {
    inline if Pair is do {
        (A, (B, C)) if A == bool and B == bool and C == bool => true,
        _ => false,
    }
}
```

   Here the type equality comparisons execute in the compile-time guard, leaving only the boolean literal in the residual runtime body. Definite non-tuple types fall through cleanly to fallback arms. By contrast, an **unknown normal-form head** lacking a tuple view emits a diagnostic—the compiler neither unfolds its body nor treats `Unknown` as a negative match to fall through silently.
6. **Normal-form head patterns:** A normal-form head pattern compares strictly against preserved declaration identity:
   - Definite primitives, pointers, function types, structural tuples, ordinary nominal types, or distinct known normal-form heads are definite mismatches; matching skips that arm and its guard.
   - Unresolved `Type` parameters, type holes, and unevaluated associated-type queries do **not** constitute negative match evidence.
   - Matching the same head with malformed arity is a compile error, never an ordinary mismatch that falls through to later arms.

#### Normal-Form and Type-Tuple Pattern Matching Decision Matrix

| Scrutinee `Type` | Pattern | Outcome | Diagnostic / Control Flow |
|---|---|---|---|
| `Tuple<bool, u8>` | `(A, B)` | **Match** | Binds `A = bool`, `B = u8` as comptime constants with zero runtime storage. |
| `i32` (definite non-tuple) | `(A, B)` | **Definite mismatch** | Skips arm & guard cleanly; proceeds to next arm (e.g., `_ => ...`). |
| Unknown NF head `Opaque<i32>` lacking `Tuple` view | `(A, B)` | **Diagnostic (error)** | Never unfolds `Opaque`'s body and never treats `Unknown` as a mismatch. |
| `Boxed<u32>` (known NF head) | `OtherHead<T>` | **Definite mismatch** | Distinct declared heads; skips arm & guard cleanly. |
| `Boxed<u32>` (known NF head) | `Boxed<A, B>` (wrong arity) | **Compile error** | Malformed arity on the matching head is diagnosed, never treated as a fallthrough mismatch. |
| Unresolved generic `T` or `T.as(Tr).Assoc` | `Boxed<A>` | **Pending / No negative evidence** | Cannot conclude mismatch before `T` or the associated type resolves. |

```flurry
pure comptime fn Boxed<T: Type> -> Type {
    T
}

fn describe_boxed(comptime Target: Type) -> i32 {
    inline if Target is do {
        Boxed<bool> => 1,
        Boxed<u32> => 2,
        _ => 0,
    }
}
```

When instantiated with `Target = i32`, `i32` is a definite primitive (not `Boxed`), so both `Boxed<...>` arms mismatch cleanly and `describe_boxed` emits the fallback `0`. When instantiated with `Target = Boxed<bool>`, the first arm matches strictly by `Boxed`'s head identity and argument `bool`.

### `inline for` Loops

`inline for` resolves loop iteration structure at compile time and emits one instantiated body per retained iteration.

#### Semantic Distinction from Runtime `for`

An ordinary `for` loop whose bounds happen to be compile-time constants is **not** an `inline for`: ordinary `for` carries no mandatory unrolling contract and does not expose iteration indices or tuple element types as compile-time constants.

#### Bounded `Integer` Ranges (`..` and `..=`)

1. **Supported patterns and guards:** `inline for` over bounded `Integer` ranges (`..` exclusive upper bound, `..=` inclusive upper bound) supports patterns proved irrefutable by exhaustiveness analysis—including simple bindings, wildcards, `_ as index`, consistent `or` patterns, sequential computed patterns (`index and f(index) is next`), and optional guards (`inline for i if keep(i) in 0..count { ... }`).
2. **Per-iteration unrolling and cleanup:**
   - Each unrolled iteration replaces the index binding with its concrete compile-time constant while retaining only the residual runtime body.
   - Ordinary runtime conditionals, state mutations, nested loops, labeled `break`/`continue`, and `return` work naturally inside unrolled bodies.
   - Each unrolled iteration wrapper scope and source body preserves its own resource cleanup boundary: resources acquired during an iteration clean up in proper scope order on normal completion, `continue`, `break`, or `return`. Filtered-out iterations neither construct nor drop resources.
3. **Sequential computed range patterns:**

```flurry
pure comptime fn increment(value: Integer) -> Integer {
    value + 1
}

fn visit() {}

fn run() {
    inline for (index and increment(index) is next) if next != 2 in 0..4 {
        inline if next == index + 1 {
            visit();
        }
    }
}
```

   On each iteration, `index` binds first, `increment(index)` executes at compile time to bind `next`, and the guard filters out `index == 1` (`next == 2`), leaving three runtime `visit()` calls. Pattern computations never leak into runtime execution.
4. **Empty ranges and open definitions:**
   - In open definitions, pattern types, exhaustiveness, and stages are checked at definition time without invoking pattern computations or guards; actual evaluation happens during instantiation.
   - An empty range invokes neither pattern computations, guards, nor nested `inline` conditions/bounds inside the body, yet the body is still checked for typing, stages, and purity. Empty ranges can never conceal illegal runtime-to-comptime stage crossings.
5. **Closed-type `comptime` functions:** Inside a closed-type `comptime fn`, a bounded `Integer` range supplied by an ordinary parameter executes directly in `ComptimeVm` without duplicating the body at definition time:

```flurry
comptime fn sum_before(end: Integer) -> Integer {
    var sum: Integer = 0;
    inline for index in 0..end {
        sum = sum + index;
    }
    sum
}
```

   Start and end bounds evaluate once each in source order using exact `Integer` arithmetic, bounded by the `ComptimeVm` execution budget. Each iteration binds an immutable `index`, evaluates pattern observations and guards, and runs the body; guard failure or `continue` advances to the next iteration, and labeled jumps preserve their targets.

#### Tuple Iteration (`'tuple_enumerate` and `'tuple_indexed`)

Flurry provides two dedicated tuple-view forms for compile-time structural iteration over tuples (for the complete taxonomy of view-taking forms, see [View Taking](../others/view-taking.md)):

| View Form | HIR Representation | Iteration Pattern Binding | Typical Use |
|---|---|---|---|
| `values'tuple_enumerate` | `(take-tuple-enumerate (value ...))` | Directly binds each element `element` (not wrapped in a pair) | Iterating heterogeneous tuple elements with their own static types and ownership |
| `values'tuple_indexed` | `(take-tuple-indexed (value ...))` | `(index_pat, element_pat)` or `_`, where `index_pat` is a `comptime` `Integer` (`0, 1, ...`) and `element_pat` preserves static type and ownership | Combining zero-based compile-time field index with element operations |

Example using `'tuple_indexed` to pair a compile-time field index with each heterogeneous element:

```flurry
fn pick_second_flag(values: Tuple<u32, bool, i64>) -> bool {
    var found = false;
    inline for (idx, elem) in values'tuple_indexed {
        inline if idx == 1 {
            -- Inside this unrolled arm, `idx == 1` selects the `bool` element
            -- while preserving its exact static type `bool`.
            found = elem;
        }
    }
    found
}
```

In `pick_second_flag`, `idx` is a compile-time `Integer` (`0`, `1`, `2`), while `elem` has type `u32` on iteration `0`, `bool` on iteration `1`, and `i64` on iteration `2`—never unified into a single common type.

#### Ownership Cleanup Matrix for `inline for` Over Tuples

| Exit Path During Iteration $k$ | Unmoved Resource of Iteration $k$ | Remaining Unvisited Elements ($k+1 \dots n-1$) |
|---|---|---|
| Normal completion of iteration body | Dropped at end of iteration $k$ | Proceed to iteration $k+1$ |
| Guard evaluates to `false` (filtered) | Dropped at end of iteration $k$ (body resources never created) | Proceed to iteration $k+1$ |
| `continue` targeting the loop | Dropped before advancing | Proceed to iteration $k+1$ |
| `break` targeting the loop | Dropped on exit | **Dropped** on loop exit in cleanup order |
| `return` / cross-layer exit | Dropped on unwind/exit | **Dropped** before leaving function scope |
| Inner loop's own `break` | Remains live in outer iteration $k$ | Unaffected; outer iteration $k$ continues |

Normative rules for tuple iteration:

1. **Required tuple evidence:** The operand must either have a structurally known tuple type or have `Type.predicates.is_tuple(T)` proved in PTC (for example via `ensures Type.predicates.is_tuple(R)`, `requires`, `refines`, or `assumes`). The compiler **never** peeks into a type-producing function's body to guess whether it returns a tuple; non-tuple operands emit an explicit diagnostic.
2. **Heterogeneous per-element typing:** Each unrolled iteration checks the body against that element's own static type and leaves element operations in runtime. Heterogeneous elements are **never** unified into a common supertype.
3. **Single scrutinee evaluation and opaque head preservation:** The tuple expression evaluates exactly once, and the original `Tuple` normal-form head identity is preserved.
4. **Generic and abstract tuples:** Structural knowledge does not require concrete machine types. A generic `Tuple<A, B>` unrolls per field using each type parameter's own trait bounds:

```flurry
trait Ready {
    fn ready(self) -> bool;
}

fn last_ready(values: Tuple<A, B>) -> bool where A :- Ready, B :- Ready {
    var answer = false;
    inline for element in values'tuple_enumerate {
        answer = element.ready();
    }
    answer
}
```

   Equivalences such as `requires T == Tuple<A, B>` or `requires Type.predicates.is_tuple(T)` also qualify `T` for tuple iteration. Empty tuples `()` execute zero iterations while still checking the loop body once against a strict abstract element type.
5. **Per-element ownership and cleanup:**
   Each element extracted from the tuple retains independent ownership:
   - Normal completion of an iteration, guard filtering, and `continue` drop any unmoved resources belonging to that iteration at the end of the iteration.
   - `break`, `return`, or cross-layer exits drop both unmoved resources of the current iteration **and** all remaining unvisited tuple elements.
   - Bindings are scoped strictly to their iteration and never shadow or overwrite across unrolled iterations.

```flurry
fn choose(value: bool) -> bool {
    if value { true } else { false }
}

fn visit(values: Tuple<bool, bool>) {
    inline for (value and choose(value) is selected) in values'tuple_enumerate {
        let result = selected;
    }
}
```

6. **Unrolling does not waive trait requirements:** Extracting an element's static type inside `inline for` does not prove that the element implements any trait; every operation on the element must still be justified by concrete types or active constraints.

---

## Integration with Compound Expressions, Spread Packs, Purity, and Divergence

### Compound Expression Positions Supporting `inline` Control Flow

`inline` selection is permitted inside compound runtime expressions while preserving strict evaluation order, single evaluation, and resource safety:

- **Dereference and `tag_name`:** e.g., `do { inline if flag { left(p) } else { right(q) } }.*`. Definition checking uses the established operand type; concrete instances evaluate only the selected branch without substituting type checks for memory accesses.
- **Compound assignment RHS:** Preserves normal target preparation, arithmetic protocol dispatch, and range checking. Without a bound arithmetic protocol, the target type guides the branches; with a bound protocol, the protocol determines the RHS type.
- **Pointer and field write RHS:** e.g., `p.* = do { inline if flag { yes() } else { no() } };`. Definition checking forms the target address only to determine storage type without reading the old value; concrete execution evaluates target and selected RHS once each in order while enforcing full resource, memory, and purity checks.
- **Destructuring initializers:** e.g., `let (a, b) = do { inline if flag { left() } else { right() } };`. Definition checking checks all branches, establishes the aggregate type, and validates the destructuring pattern (including refutability, `let` non-rebindability, and `let-else` divergence); instantiation executes only the chosen branch once.
- **Ordinary `match` and nested `inline` `match` scrutinees:** An ordinary `match` may take `do { inline if ... }` as scrutinee, checking patterns, exhaustiveness, and all arms once at definition time and evaluating the chosen scrutinee once at runtime. Inside an outer `inline` `match`, an abstract scrutinee preserves its verified `comptime` stage while arm bodies stay `runtime`; nesting never lifts a runtime parameter into `comptime`.
- **Other supported compound positions:** RHS of local/field assignments, `'bitvec` view and explicit conversion inputs, index/slice/field projection receivers, call arguments, tuple elements, unary `not`/negation operands, `BitVec` concatenation, arithmetic/comparison operands, and `and`/`or` operands (where ordinary boolean short-circuiting remains runtime).

#### Worked Examples of Compound `inline` Selection

```flurry
fn write_selected(comptime use_first: bool, target: *i32, a: i32, b: i32) {
    -- Pointer write RHS: forms `target` address once without reading old value,
    -- then evaluates only the selected branch at runtime.
    target.* = do {
        inline if use_first { a } else { b }
    };
}

fn destructure_selected(comptime swap: bool, x: i32, y: i32) -> i32 {
    -- Destructuring initializer: checks all branches and pattern refutability
    -- at definition time; executes only the chosen branch once at runtime.
    let (first, second) = do {
        inline if swap { (y, x) } else { (x, y) }
    };
    first - second
}

fn deref_selected(comptime pick_left: bool, p: *i32, q: *i32) -> i32 {
    -- Dereference of an inline-selected pointer: only the selected pointer is read.
    do {
        inline if pick_left { p } else { q }
    }.*
}
```

#### Literal Tuple Spread Mixing `comptime` and `runtime` Arguments

```flurry
fn scaled_add(comptime double_it: bool, base: i32) -> i32 {
    inline if double_it { base * 2 } else { base }
}

fn forward_mixed(comptime flag: bool, value: i32) -> i32 {
    -- Literal tuple spread preserves each slot's stage and type context:
    -- slot 0 forwards `comptime flag`, slot 1 passes runtime `value`.
    scaled_add(...(flag, value))
}
```

Because the literal tuple pack `(flag, value)` is routed per slot rather than materialized as a runtime `Tuple`, `flag` retains its `comptime` stage while `value` stays `runtime`.

### Tuple Spread Arguments (`...pack`) in Open Functions

Open functions calling signed ordinary functions—including generic targets, default parameters, and explicit named overrides—support tuple spread arguments whenever a definite tuple structure is available:

```flurry
fn second(first: bool, second: bool) -> bool {
    second
}

pure fn choose(comptime enabled: bool, values: Tuple<bool, bool>) -> bool {
    inline if enabled {}
    second(...values)
}
```

Key spread-pack rules:

1. **Unified call routing:** The pack evaluates once; default arguments are prepared after explicit inputs; explicit named overrides skip their corresponding default computations; owned fields move once; `pure` definitions verify the full call behavior. `Any` supplies no pack structure, and mismatched shapes, widths, or field types are rejected.
2. **Literal tuple packs for open targets:** When spreading a literal tuple pack into an open target, the compiler preserves each element's source expression and checks it under its target slot's stage and type context. A single literal pack can therefore forward `comptime` arguments alongside `runtime` values without first packing them into a runtime tuple. Multiple literal packs, empty packs, and positional arguments compose freely, and `comptime` forwarding through local aliases and multi-layer calls propagates instantiation requirements.
3. **Computed packs and `inline` selection inside spread packs:** Computed packs may call open targets whose staged inputs can already resolve (including formable deferred parameter/result types); still-unknown `comptime` inputs cannot be invoked prematurely. A spread pack may itself be produced by an `inline` branch, and because inline inputs check after ordinary argument routing establishes target contexts, unannotated closures inside branches infer their parameter types from the callee signature:

```flurry
typealias Callback = fn(bool) -> bool;

fn apply(f: Callback, value: bool) -> bool {
    f(value)
}

fn choose_callback(comptime flag: bool) -> bool {
    apply(...do {
        inline if flag {
            (|x| x, true)
        } else {
            (|x| not x, true)
        }
    })
}
```

   When every branch of an `inline` spread expression shares the same tuple arity, layout analysis propagates per-slot contexts into each branch without executing the branch condition or substituting one branch's width for dissimilar branches. Named arguments containing `inline` selection receive their parameter context identically.

### Purity Evidence (`P4`) for Open `pure` Definitions

When a `pure` open definition already has resolved input and result signatures, the compiler constructs a dedicated **behavior IR** covering its ordinary branches for the `P4` purity analyzer (this evidence IR is used solely for verification and never emitted into executable artifacts):

- **Direct recursion and mutual recursion:** Calls between known-signature `pure` open functions retain call edges to the ordinary definitions with original stage tags rather than forcing recursive instantiation. `P4` can therefore analyze self-recursive and mutually recursive `pure` open definitions (preserving type-clause bindings), while actual code generation still instantiates normally. Note that `P4` purity does not grant `P3` finite-termination guarantees to general recursion.
- **Abstracting stage-checked `comptime` selectors:** Stage-checked ordinary boolean selectors appear as abstract inputs in purity evidence so compile-time calls are never misclassified as runtime effects (while conditions supplying type facts keep their normal checking path). Similarly, `inline` `match` scrutinees, guards, and `and ... is ...` computations first complete stage checking, path-fact extraction, and exhaustiveness checks before being abstracted (recursively across nested and `or` patterns) in purity evidence.
- **No hiding impurity behind unselected paths:** Unselected branches, empty `inline for` loops, and constant-false guards still submit their bodies to purity verification. Loop indices appear as abstract inputs, and loop bounds verified during staged `ordinary` checking are not re-invoked when building runtime purity evidence.
- **Strict rejection of unverifiable combinations:** `pure` open definitions with deferred signatures retain explicit diagnostics; any combination for which sound behavior evidence cannot be constructed is never accepted merely because one selected instantiation happens to pass.

#### Summary of `P4` Purity Evidence Abstraction Rules

| Construct in `pure` Open Definition | How It Appears in `P4` Behavior Evidence IR | Executable Artifact Impact |
|---|---|---|
| Ordinary `comptime bool` selector (`inline if flag`) | Abstract boolean input (no `comptime` call treated as runtime effect) | Evidence IR never emitted; real specialization chooses branch. |
| Type-fact condition (`T == bool`) | Retains original type-refined checking path | Real specialization eliminates unselected branch. |
| `inline match` scrutinee, guards, `and ... is ...` | Checked first for stage/types/exhaustiveness, then abstracted recursively across nested & `or` patterns | Real specialization evaluates scrutinee/guards at `comptime`. |
| Unselected branches, empty `inline for`, constant-false guards | Bodies **retained** in purity evidence (cannot hide runtime side effects) | Omitted from final specialized runtime code. |
| Known-signature recursive / mutually recursive `pure` open calls | Retained as call edge + original stage (no forced infinite instantiation; does not grant `P3` termination) | Instantiated normally when called with concrete inputs. |
| `inline for` loop index & bounds | Index represented as abstract input; verified bounds not re-invoked | Unrolled normally at instantiation. |

### Conservative Completion (`NoReturn` / Divergence) Analysis

Open-definition checking and concrete FCU/`BodyIr` checking share one conservative completion analysis:

1. **Non-empty, unfiltered, known-arity tuple loops:** If every element's body diverges and contains no reachable `break` targeting the loop, the entire `inline for` diverges, eliminating redundant trailing returns:

```flurry
fn first(comptime checked: bool, values: Tuple<bool, bool>) -> bool {
    inline for element in values'tuple_enumerate {
        return element;
    }
}
```

   By contrast, empty tuples, `Type.predicates.is_tuple(T)` loops of unknown arity, or filtered loops with guards may execute zero iterations and therefore still require a returning continuation after the loop. An inner loop's own `break` does not exit the outer tuple loop, whereas a labeled `break` targeting the tuple loop does.
2. **Literal boolean and `when` short-circuiting:** Constant boolean expressions (`if not false { return value; }`, `(not true) or do { return value; }`) and `when` arms apply conservative completion without calling functions or peeking at concrete `comptime` parameter values. All branches remain type-checked.
3. **Ordinary `match` and `while` loops:** Known-literal `match` scrutinees without observation code (for `bool` and structural tuples) retain the chosen arm's `NoReturn` after checking exhaustiveness and all arms. Ordinary `while` loops distinguish `break` from `continue` by exact loop identity: only a reachable `break` targeting that specific loop lets an unconditional loop complete normally; unreachable `break`s after `return` or inside nested loops never create an outer exit, and a diverging `while` condition removes the need for a post-loop value.
4. **Source-order evaluation in calls, operators, and aggregates:**
   - Call arguments propagate `NoReturn` strictly in **source order** (never reordered by parameter declaration order or generic inference retry order); once an argument diverges, later arguments still type-check without contributing reachable loop exits, already-prepared resources clean up once, and the callee does not run.
   - Non-short-circuit binary operators stop collecting RHS exits after a diverging LHS.
   - Aggregate constructions (tuples, structs, anonymous records, enum payloads, type lists) stop collecting transfers after the first diverging field while cleaning up already-initialized fields according to partial-construction rules.
   - `let`/`var` initializers and `if` conditions propagate `NoReturn` directly rather than erasing `return` into `void`.

#### Completion Analysis Quick Reference

| Control-Flow Form | Considered Diverging (`NoReturn`) When... | Never Assumed Diverging When... |
|---|---|---|
| `inline for x in values'tuple_enumerate` | Known non-empty arity, no filter guard, every element body diverges with no reachable `break` to this loop | Empty tuple `()`, unknown-arity `is_tuple(T)`, or has a filter guard |
| `if cond { a } else { b }` | `cond` diverges, OR `cond` is literal `true`/`not false` and `a` diverges, OR both `a` and `b` diverge | `cond` is an unknown variable or calls a function |
| `while cond { body }` | `cond` diverges, OR `cond` is literal `true` with no reachable `break` targeting this exact loop | Reachable `break` targets this loop, or `cond` is non-constant |
| `f(arg1, arg2)` | Any `arg_k` diverges (evaluated strictly in source order, even for named arguments) | Diverging code appears only inside an uninvoked closure |
| `(e1, e2)` / `Struct { a: e1, b: e2 }` | Any field initializer diverges in evaluation order (prior fields clean up; later fields still type-check) | All field initializers can complete normally |

```flurry
-- Valid: `while true` has no reachable `break` targeting it (`continue` does not exit).
fn spin_until_return(flag: bool) -> i32 {
    while true {
        if flag {
            return 1;
        } else {
            continue;
        }
    }
}

-- Rejected: an empty tuple executes zero iterations, so a trailing return value is still required.
-- fn bad_empty_tuple(values: Tuple<>) -> bool {
--     inline for item in values'tuple_enumerate {
--         return true;
--     }
-- }

-- Rejected: `Type.predicates.is_tuple(T)` proves `T` is a tuple, NOT that `T` is non-empty;
-- because `T` could be instantiated with `Tuple<>`, a fallback return after the loop is required.
-- fn bad_unknown_arity(values: T) -> bool where T, requires Type.predicates.is_tuple(T) {
--     inline for _ in values'tuple_enumerate {
--         return true;
--     }
-- }
```

By contrast, when `requires T == Tuple<A, B>` fixes a non-empty arity of `2` and there is no guard or reachable loop `break`, the loop body is guaranteed to execute at least once and its `NoReturn` propagates out of the `inline for`.

---

## Failure Boundaries

1. **Unresolvable compile-time decision:** If an `inline` branch condition or `inline for` structure cannot legally evaluate once its required inputs are bound, compilation fails with an error. Dynamic runtime conditions must use ordinary runtime control flow (`if`, `when`, `match`, `for`).
2. **Definition checking survives branch elimination:** An unselected branch is omitted from the concrete runtime instance, yet any type or stage violation inside it is still reported during `ordinary` normalization.

---

## Common Examples

### Compile-Time Branch Selection on a Runtime Operand

```flurry
fn signed_value(comptime negate: bool, value: i32) -> i32 {
    inline if negate {
        -value
    } else {
        value
    }
}
```

`negate` chooses whether the negation instruction exists in the specialized function; `value` is passed at runtime.

### Multi-Way Compile-Time Dispatch (`inline when`)

```flurry
fn mark(comptime kind: Integer, value: i32) {
    inline when {
        kind == 0 => println("plain: {}", value),
        kind == 1 => println("marked: {}", value),
        else => println("other: {}", value),
    }
}
```

Format selection completes at compile time; only the chosen `println` call executes at runtime.

### Computing a Constant with a `comptime` Block

```flurry
fn print_area() {
    const AREA = comptime {
        12 * 12
    }
    println("{}", AREA);
}
```

The trailing value initializes `AREA` at compile time. Because the initializer ends with `}`, no semicolon is written after the binding.

### Unrolling a Fixed Range (`inline for`)

```flurry
fn print_indices() {
    inline for i in 0..3 {
        println("{}", i);
    }
}
```

Unrolling produces three sequential runtime `println` calls with constants `0`, `1`, and `2`; the runtime calls do not move to compile time merely because they appear inside `inline for`.

### Iterating a Concrete Tuple with `'tuple_enumerate`

```flurry
fn last(values: Tuple<bool, bool>) -> bool {
    var result = false;
    inline for value in values'tuple_enumerate {
        result = value;
    }
    result
}
```

### Inclusive Ranges (`..=`), Guards, and Labeled Exits in `inline for`

Unrolled `inline for` loops preserve standard labeled `break` and `continue` semantics across nested loops while keeping per-iteration cleanup scopes intact:

```flurry
fn first_match(limit: i32) -> i32 {
    var found: i32 = -1;
    inline for :outer i in 0..=3 {
        inline for j if j != 1 in 0..3 {
            let candidate: i32 = (i * 10 + j).as(i32);
            if candidate > limit {
                found = candidate;
                break outer;
            }
        }
    }
    found
}
```

Here `0..=3` includes `3`, the inner guard `if j != 1` filters out `j == 1` at compile time before emitting runtime code, and `break outer` exits directly to the end of the outer unrolled loop while cleaning up any resources acquired inside the active inner and outer iteration scopes.

### Ordinary `match` With an `inline`-Selected Scrutinee vs. Rejected Stage Lifting

```flurry
-- Valid: ordinary runtime `match` whose scrutinee is chosen at compile time.
-- Definition checking validates patterns, exhaustiveness, and all arms once;
-- instantiation evaluates only the chosen scrutinee once at runtime.
fn match_selected(comptime pick_a: bool, a: bool, b: bool) -> i32 {
    let scrutinee = do {
        inline if pick_a { a } else { b }
    };
    scrutinee match {
        true => 1,
        false => 0,
    }
}

-- Rejected: nesting `do { inline if ... }` inside an `inline` pattern match
-- cannot lift a runtime parameter (`runtime_flag`) into the `comptime` stage.
-- fn bad_nested_inline_match(comptime pick_a: bool, runtime_flag: bool) -> i32 {
--     inline if do { inline if pick_a { runtime_flag } else { true } } is do {
--         true => 1,
--         false => 0,
--     }
-- }
```

### Compiler Boundary Matrix: Unselected Branches and Empty Loops

| Scenario | Type & Stage Checked? | Purity (`P4`) Checked? | Comptime Side Effects / Guards Executed? | Emitted to Runtime? |
|---|---|---|---|---|
| Selected `inline if` / `inline when` arm | Yes | Yes | Yes | Yes (residual runtime ops) |
| Unselected `inline if` / `inline when` arm | Yes (`ordinary`) | Yes (`P4` evidence) | **No** (nested conditions not called) | **No** |
| Empty `inline for` (`0..0` or `()`) | Yes | Yes (`P4` evidence) | **No** (guards/pattern calls not invoked) | **No** |
| Guard-filtered `inline for` iteration | Yes | Yes (`P4` evidence) | Guard runs; body nested inline skipped | **No** |

---

## Design Comparison Across Systems Languages

| Language | Comparable Mechanism and Key Architectural Difference |
|---|---|
| Rust | `const { ... }` blocks evaluate constants; fixed-structure unrolling typically uses declarative macros rather than typed `inline for` loops with definition-site checking. ([Rust Const Context](https://doc.rust-lang.org/reference/const_eval.html#const-context), [Macro Repetitions](https://doc.rust-lang.org/reference/macros-by-example.html#repetitions)) |
| Zig | `inline for` similarly unrolls loops and skips semantic analysis of untaken compile-time branches; Flurry's `ordinary` regime additionally validates branches at definition time using PTC contracts. ([Zig Reference](https://ziglang.org/documentation/master/#Compile-Time-Parameters)) |
| C11 | `#if` selects source text during preprocessing without type-checking unselected regions or propagating type propositions. ([C11 Draft §6.10.1](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)) |
| C++ | `if constexpr` discards untaken template statements under template instantiation rules; Flurry's `inline` branches follow uniform `ordinary`/`loose` contract checking and PTC propagation. ([C++ `if constexpr`](https://eel.is/c++draft/stmt.if)) |

---

## Runtime Implementation Guidelines

1. **Emit only selected branches:** For a resolved `inline` branch, emit runtime code solely for the chosen branch.
2. **Emit per-iteration bodies:** For an `inline for` with $n$ retained iterations, emit $n$ instantiated runtime bodies, each wired to its compile-time index or field metadata.
3. **Preserve residual runtime semantics:** Keep all remaining runtime branches, loops, calls, and data/resource dependencies intact.
4. **No re-execution of `comptime` blocks:** Never re-evaluate completed `comptime` blocks at runtime; apply only required cross-stage conversions (`Splice`) where results enter runtime data flow.

If each unrolled body has size $B$, direct unrolling may expand code size to $O(nB)$. Backends may apply semantics-preserving optimizations afterward, but may never hoist untaken runtime side effects to compile time. Exceeding unrolling or compilation budgets must fail compilation cleanly.

---

## Compiler Implementation Guidelines

### Branch Checking and Selection Pipeline

1. Construct the pre-branch fact environment during `normalization`.
2. Analyze the condition's stage and dependencies; when a well-formed PTC proposition can be extracted, derive separate positive and negative branch environments.
3. Check all branches under `ordinary` rules (or conservatively without synthetic facts when proposition extraction does not apply).
4. Once condition inputs are bound and control dependencies allow, evaluate the condition and select the winning branch.
5. Continue instantiating the chosen branch while preserving its residual runtime operations.

**Invariant:** Checking a branch never equals executing that branch. Traversing IR for type, purity, or completion analysis must never trigger compile-time evaluation side effects inside an unselected branch.

### Loop Unrolling Pipeline

1. Verify that the iterated expression satisfies the traversal operation's precondition (`Integer` range or structurally/PTC-known tuple).
2. Extract only stage-permitted structural metadata (range bounds or tuple element types/arity) without reading runtime element values.
3. For each iteration item, bind compile-time variables, check guards and sequential pattern computations, and instantiate the body.
4. Stitch residual runtime control flow in original source order while preserving labeled `break`, `continue`, `return`, and per-iteration resource cleanup scopes.

Tuple structural iteration must never degrade into reading runtime values to infer types, and ordinary `for` loops must never be silently promoted to mandatory `inline for` unrolling merely because their bounds are constant.
