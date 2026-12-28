# Pattern Matching

**Languages:** English · [简体中文](../../../i18n/zh-CN/docs/control-flow/pattern-matching/index.md)

## Introduction

Patterns describe how to inspect, discriminate, and destructure values across Flurry. Rather than confining patterns to a single branching statement, Flurry treats pattern matching as a core structural mechanism shared across `match` expressions, `if ... is ... do` branches, `while ... is ... do` loops, `let` / `var` bindings, boolean `matches` predicates, and function-level `case` dispatch.

Several core pattern forms are deliberately **dual** to Flurry's expression-level constructors and eliminators:

- `pat?` is dual to optional (`?T`) elimination and propagation (`?`).
- `pat!` is dual to the success-side elimination and propagation (`!`) of an error-qualified type (`!Errors T`).
- `error pat` is dual to error-branch construction (`error expr`).

Multi-arm pattern matching (`match` and `if ... is do { ... }`) must be **exhaustive** (covering every possible inhabitant of the scrutinee type, or terminating with a wildcard `_` fallback); single-arm `if ... is pat do ...` and `while ... is pat do ...` are intentionally refutable and do not require exhaustiveness. User-defined custom matching views are declared with **`case`** or through pattern-view protocol traits. For enclosing control-flow syntax and semantics, see [Basic Control Flow](../basic.md).

---

## Grammar

```text
-- Use sites (aligned with Basic Control Flow)
if_is         -> if expr is pattern do block (else ...)?
if_is_arms    -> if expr is do { case_arm* }
post_match    -> expr match { case_arm* }
while_is      -> while label? expr is pattern do block
while_is_arms -> while label? expr is do { case_arm* }
case_arm      -> pattern => (block | statement)

let_decl      -> let pattern (: type_expr)? = expr (else block)?
var_decl      -> var pattern (: type_expr)? = expr (else block)?

-- Pattern syntax (local summary; confirmed rules in this chapter are authoritative)
pattern -> ... | (pattern) | pattern? | pattern! | error pattern
         | pattern or pattern
         | pattern and expr is pattern
         | pattern as id
         | pattern if expr
         | pattern (pattern*)
         | pattern { ... }
         | list / range / bitvec / symbol / literal / id / _

-- Custom `case` view definition (commonly inside a `struct` or `impl` body)
case_def -> pub? case id (parameter*) -> expr clauses* block
```

In `case_def`, `parameter` typically begins with `self` or `*self`, and `clauses` includes `where` and contract clauses. List separators for `case_arm*` and block statements follow [Grammar Style: Separators](../../grammar/index.md#separators-attributes-and-semicolon-elision): arms are separated by commas `,`, statements are separated by semicolons `;`, and the trailing semicolon is omitted **if and only if** the item's final token is `}`.

---

## Formal Specification

### Use Sites and Exhaustiveness

Each pattern use site defines its own exhaustiveness and fallback contract:

| Construct | Arity | Exhaustiveness Requirement | Failure Behavior |
|-----------|-------|----------------------------|------------------|
| `if expr is pattern do block` | Single pattern | Not required (refutable) | Executes optional `else` branch, or yields `()` |
| `if expr is do { case_arm* }` | Multi-arm | **Required** (exhaustive or `_`) | Static error if non-exhaustive |
| `expr match { case_arm* }` | Multi-arm (postfix) | **Required** (exhaustive or `_`) | Static error if non-exhaustive |
| `while label? expr is pattern do block` | Single pattern | Not required | Exits loop normally when pattern fails |
| `while label? expr is do { case_arm* }` | Multi-arm | Not required | Exits loop normally when no arm matches |
| `let pattern = expr (else block)?` | Single pattern | Irrefutable unless `else` present | Enters diverging `else` block on failure |
| `var pattern = expr (else block)?` | Single pattern | Irrefutable unless `else` present | Enters diverging `else` block on failure |
| `expr matches pattern` | Single pattern (predicate) | Not required | Evaluates to `bool` (`true` on match, `false` otherwise; no bindings exported) |

#### Occurrence Typing and Binding Scope Across Use Sites

All pattern use sites share one elaborator and one occurrence-typing discipline:

- **Inside `match` and `if ... is do` arms:** Each arm sees only its own pattern bindings plus the occurrence-typing facts proved by its pattern (and the negated facts of all earlier pure arms). Bindings go out of scope at the end of the arm body and drop in reverse acquisition order.
- **Inside `if expr is pat do { then_block } else { else_block }`:** `then_block` sees the bindings and positive occurrence facts of `pat`; `else_block` sees the pre-match environment plus the negative fact that `pat` did not match (without any bindings from `pat`).
- **Inside `while expr is pat do { body }`:** Each iteration evaluates `expr` freshly, binds `pat` for `body`, drops `pat`'s bindings at iteration end, and terminates the loop as soon as `pat` fails.
- **Inside `expr matches pat`:** Evaluates to a pure `bool`. When used as an `if` or `when` condition—for example, `if (x matches .ready(flag) if flag) { ... }`—the boolean result feeds occurrence typing while respecting outer brace boundaries (see [Grammar Style: Context and Outer Construct Boundaries](../../grammar/index.md#context-and-outer-construct-boundaries)).
- **Function-level `case` parameters:** Functions may also dispatch directly across multiple pattern clauses via `case` parameters (see [Function-Level Patterns](../../functions/pattern-functions.md)).

---

### Destructuring `let` / `var` and `else` Clauses

The left-hand side of both `let` and `var` is a full **pattern**, enabling direct structural destructuring into immutable or mutable bindings:

```flurry
let (x, y) = position;
var { name, age } = student;
```

When the pattern is **irrefutable** (guaranteed to match every possible value of the initializer's type—such as a plain identifier, an exhaustive tuple unpacking, or a single-constructor struct unpacking), no `else` clause is needed.

When the pattern is **refutable** (matching may fail at runtime), an `else` block may be attached at the end. Its control-flow behavior is analogous to Rust's `let ... else` (referenced here purely as a descriptive anchor, not as a commitment to Rust-specific rules):

- **Syntax:** `let pattern = expr else block` or `var pattern = expr else block` (with an optional `: type_expr` annotation before `=`).
- **Match succeeds:** Every binding introduced by `pattern` enters the enclosing scope following the declaration, and execution continues normally.
- **Match fails:** Control enters the `else` block. That block **must diverge** (for example via `return`, `break`, `continue`, or a `never`-typed expression) so execution can never fall through to subsequent code that references the uninitialized bindings.

```flurry
fn extract_port(config: ?Tuple<str, u16>) -> u16 {
    let (_, port)? = config else {
        return 8080u16;
    }
    port
}

-- Rejected: `else` block does not diverge, so `port` would be uninitialized afterward
-- fn bad_extract(config: ?u16) -> u16 {
--     let port? = config else { log("missing"); }
--     port
-- }
```

Note that because the `else block` ends with `}`, no trailing semicolon is written after `let ... else { ... }`.

---

### Core Pattern Forms

Flurry provides a rich, orthogonal set of foundational patterns that compose recursively:

| Pattern Form | Syntax | Semantics |
|--------------|--------|-----------|
| **Literal** | `42`, `-3`, `-3.5`, `'a'`, `"hi"`, `true` | Matches when the scrutinee equals the literal value. Numeric literals may carry a leading unary `-` (e.g., `-3`, `-3.5`); `(-3) or -4` and `-3..= -1` use ordinary `or` and range rules. Unary `-` attaches **only to numeric literals** and does not allow arbitrary expression patterns. Suffixed literals follow the `LiteralInto` protocol. |
| **Identifier** | `x` | Irrefutably matches and binds the scrutinee to `x`. |
| **Wildcard** | `_` | Irrefutably matches any value without creating a binding. |
| **Symbol** | `.ok`, `.ready` | Matches a `Symbol` value (or a unit enum variant when enum context applies); see [Literals](../../basics/literals.md). |
| **Tuple / List** | `(p1, p2)`, `[p1, p2, ...rest]` | Destructures positional elements; list patterns support a trailing `...rest` or `..._` tail. |
| **Struct / Record** | `{ field: pat, other }` | Matches named fields; `{ field }` is shorthand for `{ field: field }`. |
| **Application** | `pat(pat*)`, `.variant(pat*)`, `.variant { ... }` | Matches an enum variant, custom `case` view, or applicable pattern head with positional or named payloads. |
| **Range** | `a..b`, `a..=b`, `..=b`, `a..` | Matches values within a bounded or half-bounded ordered interval (mirroring expression range forms). |
| **Alternative (`or`)** | `p1 or p2` | Tries `p1`, then `p2` on failure; both branches must export compatible binding sets (names and types). |
| **Sequential (`and is`)** | `pat and expr is pat2` | Chainable; matches `pat` first, then evaluates `expr` (which may observe `pat`'s bindings) and matches the result against `pat2`. |
| **Whole binding (`as`)** | `pat as name` | Matches `pat` while also binding the entire matched subject to `name`. |
| **Guard (`if`)** | `pat if cond` | Succeeds only if `pat` matches and boolean expression `cond` evaluates to `true`. Pattern guards always use `if` (unlike exit statement guards, which use `while`). |

---

### Floating-Point Ranges, Pure Guards, and Exhaustiveness Analysis

#### Floating-Point Range Semantics (`f32` and `f64`)

Range patterns support IEEE 754 `f32` and `f64` using the exact same ordered comparison semantics as ordinary comparison expressions:

| Range Pattern | Equivalent Ordered Condition |
|---------------|------------------------------|
| `lower..upper` | `lower <= value and value < upper` |
| `lower..=upper` | `lower <= value and value <= upper` |
| `..upper` | `value < upper` |
| `..=upper` | `value <= upper` |
| `lower..` | `lower <= value` |

Critical IEEE 754 invariants:

1. **NaN always fails ordered comparisons:** Whenever either the scrutinee or a checked endpoint is `NaN`, the corresponding comparison evaluates to `false` and the range pattern fails to match.
2. **Right-open upper bound cannot be negated:** `value < upper` must **never** be lowered as `not (upper <= value)`, because when `value` or `upper` is `NaN`, `value < upper` is `false` whereas `not (upper <= value)` is `true`.
3. **Signed zeroes and infinities:** `+0.0` and `-0.0` compare equal under IEEE 754 ordering, while `+Infinity` and `-Infinity` obey open vs. closed interval boundaries normally.

```flurry
typealias Float = f64;

fn in_unit_interval(value: Float) -> bool {
    value match {
        0.0..1.0 => true,
        _ => false,
    }
}
```

In `in_unit_interval`:
- `0.0` and `-0.0` match `0.0..1.0` and return `true`.
- `1.0` and `Float.NaN` fail `0.0..1.0` and fall through to `_`, returning `false`.

#### Computed Endpoints, Negation, and NaN Coverage

- **Computed endpoints:** Non-constant endpoints evaluate in source order, **once each**. An early return (or error/effect exit) inside an endpoint follows ordinary control flow and prevents subsequent endpoints from executing.
- **Negation (`not`):** Pattern negation inverts the **entire** match outcome. Therefore, `not (0.0..1.0)` **accepts `NaN`** (since `0.0..1.0` rejects `NaN`). Nested negations apply layer by layer.
- **Covering NaN explicitly:** Writing `..0.0` and `0.0..` alone does **not** cover the `f32` / `f64` domain because `NaN` matches neither arm. Adding an equality pattern against a `NaN` constant also fails to close this gap because `NaN == NaN` is always `false`. Cover the remaining domain either with `_` or with a pure self-comparison guard:

```flurry
fn is_ordered(value: Float) -> bool {
    value match {
        _ as number if number == number => true,
        _ as number if number != number => false,
    }
}
```

#### Scope and Soundness of Static Coverage Proofs

- **What the coverage analyzer proves:** For constant endpoints, pure comparisons, and their boolean combinations (including boolean `if` expressions with a complete `else` branch), the exhaustiveness analyzer explicitly tracks the `NaN` equivalence class alongside ordered intervals. It proves that a range and its `not` negation together cover the full floating-point domain, and it preserves cross-field correlations inside tuples.
- **Comparison-only abstraction:** Coverage proofs rely solely on comparison semantics; they do **not** treat the bit representations of `+0.0` vs. `-0.0` or distinct `NaN` payloads as identical—those representation differences remain observable through other valid operations (such as `'bitvec`).
- **No user-code execution or PTC delegation:** Coverage proofs never execute user functions and are not delegated to PTC. Function calls or other computations that cannot be analyzed symbolically yield no coverage evidence; the fact that a computed endpoint happens to cover all values at runtime does not make it statically provable.

#### Local Boolean Bindings, Nested `match`, and Unreachable Calls in Pure Guards

Across integers, `char`, exact compile-time `Float`, and runtime `f32`/`f64`, the coverage analyzer tracks fine-grained symbolic evidence inside pure guards:

1. **Local boolean `let` bindings:** Alias reads, `not`, `==` / `!=` between boolean results, and conditional branches preserve the truth evidence from the binding's initializer, intersected with the active branch condition. Re-binding (shadowing) a name never alters the meaning of an earlier binding. Storing an unknown function call into a local variable never converts it into coverage evidence.
2. **Nested `match` inside guards:** Pure guards may match further on computed boolean results—and, for exact compile-time `Float`, also on the original numeric scrutinee or a numeric constant.
   - Each arm of the nested `match` analyzes only the cases not yet matched by earlier arms.
   - Pattern bindings on a boolean scrutinee preserve that boolean's symbolic evidence; pattern bindings on a numeric constant scrutinee represent that constant and are never conflated with the outer scrutinee.
   - When an inner arm's guard fails, the remaining cases flow onward to subsequent arms.
   - If the analyzer determines that a nested decision has no matching arm, it yields **no proof** and must **never** treat that failure as `false` to invert it.
3. **Skipping unreachable unknown calls via short-circuiting, `if`, or sequential `match`:**
   - For `f32`/`f64` and exact `Float`, if short-circuiting (`and`/`or`), `if`, or sequential `match` statically bypasses a branch containing an unknown ordinary boolean function call, that skipped call does not invalidate the proof.
   - Any path that actually **reaches** an unknown call remains `Unknown`—neither `not` nor self-equality (`u == u`) can bypass it. For example, `x < 0.0 or x >= 0.0` does **not** skip a subsequent call on the `NaN` path, because `NaN` makes both comparisons `false`.
   - Arguments to skipped or inspected unknown calls may contain tuples, structs, enums, anonymous records, newtypes, and function declaration identities; field construction is preserved recursively so aggregate arguments do not prematurely invalidate a path already eliminated by short-circuiting. The analyzer never inspects or executes the callee body, copying input structures consumes analysis budget, and unsupported call shapes revert conservatively to `Unknown`.
   - Coverage analysis is strictly orthogonal to resource checking: guard argument resource delivery, failure paths, and observation-region checks run independently. Temporarily constructed pointer-free aggregate arguments are supported in observation regions, while consuming the candidate subject, external owners, or potentially rejectable cleanup remains forbidden.

#### Sequential Computation Patterns (`and ... is`) in Coverage Analysis

Integer, `char`, compile-time `Float`, and `f32`/`f64` range analyses all support sequential computation patterns where bindings from the left pattern feed pure comparisons whose boolean results are matched further:

```flurry
fn nonnegative(input: i32) -> bool {
    input match {
        value and (value < 0) is true => false,
        value and (value >= 0) is true => true,
    }
}
```

In `nonnegative`, the two arms partition `i32` into negatives and non-negatives; changing the second condition to `value > 0` leaves `0` uncovered and triggers a non-exhaustiveness error. Every computed result remains constrained by the domain already matched on the left—negating a downstream boolean cannot widen coverage outside the current candidate's domain.

For `f32` / `f64`, sequential computations continue to track the `NaN` path explicitly:

```flurry
typealias Number = f64;

fn nonnegative_float(input: Number) -> bool {
    input match {
        value and (value < 0.0) is true => false,
        value and (value >= 0.0) is true => true,
        value and (not (value == value)) is true => false,
    }
}
```

Here, `+0.0` and `-0.0` enter the second arm, and `NaN` is covered by the third arm.

**Strict evaluation-order preservation:** Reachable unknown computations can **never** be ignored merely because their result is discarded by `_` or an unused local binding:
- `do { let unused = false or decide(x); true }` still reaches `decide(x)` and cannot provide a coverage proof.
- `(false or decide(x)) match { _ => true }` likewise reaches `decide(x)` and remains `Unknown`.
- Only when short-circuiting actually eliminates the call (such as `true or decide(x)`) can the proof proceed.

#### Exact `Float` `or`-Patterns with Exported Computed Booleans

For exact compile-time `Float`, distinct `or` candidates may each compute a same-named boolean binding and feed it to an outer guard:

```flurry
comptime fn nonnegative_exact(input: Float) -> bool {
    input match {
        (((value if value < 0.0) and false is selected) or
         ((value if value >= 0.0) and true is selected))
            if selected == (value >= 0.0) => selected,
    }
}
```

The analyzer preserves the exact association between the **first succeeding candidate** and its exported binding value (including across nested `or`-patterns). Crucially, **outer guard failure never backtracks into subsequent `or` candidates**: if the `< 0.0` guard were removed from the first candidate above, positive inputs would match the first candidate with `selected = false`, fail the outer guard, and leave the `match` non-exhaustive.

#### IEEE 754 Floating-Point Pattern Truth Matrix

To illustrate why Flurry tracks `NaN` as an explicit equivalence class and forbids rewriting `value < upper` as `not (upper <= value)`, the table below compares every key IEEE 754 value against common range, negation, and comparison patterns:

| Scrutinee Value | `0.0..1.0` | `0.0..=1.0` | `..0.0` | `0.0..` | `not (0.0..1.0)` | `x if x == x` | `x if x != x` | `_` |
|-----------------|------------|-------------|---------|---------|------------------|---------------|---------------|-----|
| `-Infinity` | No | No | **Yes** | No | **Yes** | **Yes** | No | **Yes** |
| `-0.0` | **Yes** | **Yes** | No | **Yes** | No | **Yes** | No | **Yes** |
| `+0.0` | **Yes** | **Yes** | No | **Yes** | No | **Yes** | No | **Yes** |
| `0.5` | **Yes** | **Yes** | No | **Yes** | No | **Yes** | No | **Yes** |
| `1.0` | No | **Yes** | No | **Yes** | **Yes** | **Yes** | No | **Yes** |
| `+Infinity` | No | No | No | **Yes** | **Yes** | **Yes** | No | **Yes** |
| `NaN` | No | No | No | No | **Yes** | No | **Yes** | **Yes** |

Look closely at the bottom row (`NaN`):
- `..0.0` and `0.0..` both reject `NaN`, leaving `NaN` uncovered unless a third arm (`_`, `not (0.0..1.0)`, or `x if x != x`) handles it.
- `not (0.0..1.0)` accepts `NaN` because `0.0..1.0` rejected `NaN` and `not` inverts the entire match outcome.

#### Worked Examples: Local Boolean Evidence, Short-Circuit Skipping, and Non-Backtracking

```flurry
-- Valid: local boolean `let` bindings and shadowing in pure guards
fn classify_int_via_locals(x: i32) -> bool {
    x match {
        n if do {
            let is_neg = n < 0;
            let n = is_neg; -- shadowing `n` never alters `is_neg`
            n
        } => false,
        n if n >= 0 => true,
    }
}

-- Valid: `true or decide(x)` short-circuits, skipping the unknown call statically
fn skipped_unknown_call(x: f64) -> bool {
    x match {
        _ if do { let unused = true or decide(x); true } => true,
    }
}

-- Rejected (non-exhaustive): `false or decide(x)` reaches `decide(x)` even though discarded
-- fn reachable_unknown_rejected(x: f64) -> bool {
--     x match {
--         _ if do { let unused = false or decide(x); true } => true,
--     }
-- }

-- Rejected (non-exhaustive): `x < 0.0 or x >= 0.0` is false for NaN, so `decide(x)` is reached on NaN
-- fn nan_reaches_unknown(x: f64) -> bool {
--     x match {
--         v if (v < 0.0 or v >= 0.0) or decide(v) => true,
--     }
-- }

-- Rejected (non-exhaustive): removing `if value < 0.0` causes positive inputs to commit
-- to the first `or` candidate (`selected = false`), fail the outer guard, and NOT retry
-- the second `or` candidate.
-- comptime fn non_backtracking_rejected(input: Float) -> bool {
--     input match {
--         ((value and false is selected) or
--          ((value if value >= 0.0) and true is selected))
--             if selected == (value >= 0.0) => selected,
--     }
-- }
```

#### Summary of Guard Coverage Evidence Rules

| Guard Construct | Contributes Exact Proof? | Key Soundness Condition |
|-----------------|--------------------------|-------------------------|
| Constant range (`0..10`, `0.0..1.0`, `'a'..='z'`) | Yes | Float tracks `NaN` separately; signed zeroes merge |
| Pure comparison (`==`, `!=`, `<`, `<=`, `>`, `>=`) | Yes | No user-defined overload execution; comparison-only |
| Local boolean `let` & `var` updates inside `do { ... }` | Yes | Snapshots before reassignment preserved; no outer writes |
| Nested `match` on bool / exact `Float` / numeric constant | Yes | Unmatched inner decision never inverted as `false` |
| Short-circuited unknown call (`true or f(x)`) | Skipped safely | Aggregate args (`Tuple`, struct, enum, record, newtype, fn id) preserved |
| Reachable unknown call (`false or f(x)`, `f(x)` discarded by `_`) | **No (`Unknown`)** | Cannot be hidden by `_`, `not`, `u == u`, or local reassignment |
| Computed range endpoints (`lo()..hi()`) | **No (`Unknown`)** | Evaluates left-to-right once at runtime; requires fallback `_` |

---

### Observation Patterns, Whole Bindings (`as`), and Affine Ownership

Flurry's affine resource system (`Once`) interacts precisely with pattern matching so that observing a value never duplicates ownership and failed candidates never corrupt live resources.

#### Pure Observation with `as whole`

A pattern that inspects literals, enum tags, or fields without binding owned payloads does **not** acquire a second ownership of those fields. Attaching `as whole` delivers the intact affine value once the structural check succeeds:

```flurry
struct Packet where T {
    ready: bool,
    payload: T,
}

fn retain(packet: Packet<T>) -> Packet<T> where T {
    packet match {
        { ready: true } as whole => whole,
        whole => whole,
    }
}
```

Execution and ownership invariants:

1. The first arm observes only `ready` and does not bind `payload`. On success, the entire `Packet<T>` moves into `whole`; on failure, the next arm receives the intact `Packet<T>`.
2. If an outer guard is attached, delivery commits **only after the guard succeeds**.
3. If a whole value is matched without being moved out (for example, discarded), cleanup responsibility for the parent object and its active payload remains intact.
4. **Field visibility and `Linear` struct rules (DR-0020):**
   - **Pure observation patterns** (those with an outer `as whole` delivering the whole object, or matching a borrowed pointer `*S`) do not tear apart ownership; they may match only visible public fields and omit private or uninteresting fields (omitted fields behave like wildcards without creating bindings).
   - **Owned by-value struct destructuring** (without an outer `as whole`, matching an owned value `S`) requires **every physical field** (including omitted fields) to be visible in the current module. Furthermore, for **`Linear` structs**, `...` and silent omission of any field are **strictly forbidden**—every field must be named explicitly so linear obligations are discharged completely.
5. **Observation `or` vs. overlapping moves:** Pure observation works identically with non-binding `or`-patterns, such as `(.one(true, _) or .two { flag: true }) as whole`. Conversely, `{ payload: item } as whole` simultaneously requests both the owned `payload` and the complete object; `as` does **not** automatically confer `Copy`, so overlapping delivery is rejected unless `Copy` (or another valid sharing rule) is proven.

#### Extracting `Copy` Fields Alongside Moving the Whole Object

When an additionally bound inner field implements `Copy`, Flurry copies that field while moving the entire affine container into `whole`:

```flurry
fn inspect_ready(packet: Packet<T>) -> Tuple<bool, Packet<T>> where T {
    let { ready } as whole = packet;
    (ready, whole)
}
```

Here, only `ready: bool` must satisfy `Copy`; neither `T` nor `Packet<T>` needs to be `Copy`. Because no field is moved out of `packet`, `Packet<T>`'s destructor can still read all of its fields, and copying a pointer preserves reachability dependencies on its pointee. Under nested `as` bindings, every extra extracted value is checked independently for `Copy`—multi-layer `as` bindings cannot bypass affine checks. If an outer guard fails, ownership of the original scrutinee stays intact.

#### Affine Bindings Across `or`-Patterns

An `or`-pattern checks each candidate independently and maps each succeeding candidate's local bindings onto the shared exported binding set.

1. **Same field, different textual order:**

   ```flurry
   fn unpack(packet: Packet<T>) -> T where T {
       packet match {
           { ready: true, payload: item }
               or { payload: item, ready: false } => item,
       }
   }
   ```

   Both candidates draw `item` from `payload`. If the first candidate fails, `payload` is never moved; when the second succeeds, `payload` moves once. Outer guard failure leaves the original `packet` unmoved.

2. **Different fields within the same aggregate layout:**

   ```flurry
   struct Ticket {}

   fn take(value: Ticket) {}

   fn choose(flag: bool) {
       let pair = (flag, Ticket {}, Ticket {});
       pair match {
           (true, item, _) or (false, _, item) => take(item),
       };
   }
   ```

   The winning candidate records which slot supplied `item`, committing the move only after any guard succeeds. The residual subject is cleaned up according to its actual post-move initialization state: the unselected `Ticket` is dropped once, and the moved `Ticket` handed to `take` is never double-dropped. Named struct fields, nested aggregates, nested `or`-patterns, and `let ... else` share this exact mechanism. Failed candidates roll back their tentative bindings and field origins so subsequent arms see the intact scrutinee.

3. **Different enum variants with distinct payload layouts:**

   ```flurry
   struct Ticket {}

   enum Packet {
       pair(Ticket, Ticket),
       tagged(bool, Ticket, Ticket),
   }

   fn take(value: Ticket) {}

   fn choose(value: Packet) {
       value match {
           .pair(item, _) or .tagged(_, _, item) => take(item),
       };
   }
   ```

   `.pair` moves the first `Ticket`, whereas `.tagged` moves the second `Ticket`. Each residual layout is verified independently against ownership and `Drop` contracts; at runtime, the discriminant tag selects the unique cleanup plan:
   - The parent object runs its own cleanup first, followed by cleanup of the remaining live fields in that variant's layout, while the moved `item` belongs to its new owner.
   - Nested enums dispatch from the outermost tag inward so fields of inactive variants are never touched.
   - Within a single tag, conditional initialization-state cleanup can still refine which slots are dropped.
   - Whole-delivering alternatives such as `(.one(_) as whole) or (.two {} as whole)` share a unified plan directly.
   - **Implementation boundary note:** Residual layouts that cannot be separated by mutually exclusive tags, general side-effecting candidate computations, and sequential matching results carrying independent owned resources are current implementation boundaries rather than permanent restrictions on `or` semantics. Conditional layout analysis operates under candidate-count and fuel budgets; at runtime, the original pattern executes without replaying observation expressions.

#### Candidate-Dependent Binding Order and Reverse-Order Cleanup

Candidates in an `or`-pattern may introduce the same set of affine bindings in **different orders**:

```flurry
fn inspect(value: Tuple<bool, Ticket, Ticket>) {
    value match {
        (true, first, second) or (false, second, first) => (),
    };
}
```

Cleanup follows the **winning candidate's actual binding acquisition order** in reverse:
- If the first candidate succeeds, arm exit drops `second`, then `first`.
- If the second candidate succeeds, arm exit drops `first`, then `second`.
- Unifying names onto the arm's shared bindings never rewrites the second candidate's declaration order to match the first.
- Already-moved bindings are skipped; overwriting assignment keeps the binding's original drop slot; surrounding lexical bindings and residual scrutinee cleanup retain their normal positions.
- **Dependency soundness across all winning orders:** Every possible drop order must satisfy memory-dependency contracts. If `second`'s destructor accesses `first`, and *any* succeeding candidate drops `first` before `second`, the program is rejected—the compiler never swaps drop orders silently to make it pass.
- Runtime execution records the winning candidate's binding order only upon commit (after guards succeed); failed candidates and failed guards install no record, and nested calls and loop iterations maintain independent active records.

#### DR-0020 Struct Destructuring Visibility and `Linear` Completeness Matrix

Flurry draws a strict boundary between **pure observation** of a struct (which leaves ownership intact) and **owned by-value destructuring** (which disassembles the struct and discharges its resource obligations):

| Match Mode | Example | Private Fields Allowed to Be Omitted? | `...` / Silent Field Omission Allowed? | Ownership Effect |
|------------|---------|---------------------------------------|----------------------------------------|------------------|
| Pure observation (`as whole`) | `{ ready: true } as whole` | **Yes** (omitted fields act as `_`) | **Yes** | Moves whole struct on commit; does not split fields |
| Borrowed pointer observation (`*S`) | `ptr match { { ready: true } => ... }` | **Yes** (omitted fields act as `_`) | **Yes** | Borrows/observes in place; does not move |
| Owned by-value non-`Linear` struct `S` | `let { ready } = packet;` | **No** — all physical fields (including omitted ones) must be visible in current module | Yes (once all physical fields are visible; omitted fields drop normally) | Moves bound fields; drops residual fields |
| Owned by-value `Linear` struct `S` | `let { handle, token } = linear_res;` | **No** — all physical fields must be visible | **Strictly forbidden** — every field must be named explicitly to discharge linear obligations | Disassembles linear resource completely |

#### Valid vs. Rejected Ownership & `as whole` Examples

```flurry
-- Valid: observes `ready` (Copy) while moving the intact affine Packet<T> into `whole`
fn copy_field_and_move_whole(packet: Packet<T>) -> Tuple<bool, Packet<T>> where T {
    let { ready } as whole = packet;
    (ready, whole)
}

-- Rejected: `payload: T` is affine (not Copy), so binding both `payload` and `whole`
-- requests overlapping ownership of the same non-Copy resource
-- fn overlapping_move_rejected(packet: Packet<T>) -> Tuple<T, Packet<T>> where T {
--     let { payload: item } as whole = packet; -- static error: cannot move both `item` and `whole`
--     (item, whole)
-- }

-- Rejected: nested `as` cannot launder Copy for an affine payload
-- fn nested_as_rejected(packet: Packet<T>) where T {
--     let { payload: (item as copy_attempt) } as whole = packet;
-- }
```

#### Execution and Cleanup Trace for Multi-Variant `or`-Patterns

Consider `choose(value: Packet)` matching `.pair(item, _) or .tagged(_, _, item) => take(item)`:

| Runtime Variant | Matching Step | Move Committed | Cleanup Plan Selected by Tag |
|-----------------|---------------|----------------|------------------------------|
| `Packet.pair(t0, t1)` | Candidate 1 succeeds (`item` ← slot `0`) | `t0` moves into `take(item)` | 1. Run `Packet` parent cleanup (if any)<br>2. Skip slot `0` (moved)<br>3. Drop slot `1` (`t1`) |
| `Packet.tagged(b, t0, t1)` | Candidate 1 fails; Candidate 2 succeeds (`item` ← slot `2`) | `t1` moves into `take(item)` | 1. Run `Packet` parent cleanup (if any)<br>2. Drop slot `1` (`t0`)<br>3. Skip slot `2` (moved) |

And consider candidate-dependent drop order in `(true, first, second) or (false, second, first) => ()`:
- When `flag == true`, Candidate 1 acquires `(first, second)` in that order; arm exit drops `second`, then `first`.
- When `flag == false`, Candidate 2 acquires `(second, first)` in that order; arm exit drops `first`, then `second`.
- If `second` holds a reachability dependency on `first` (so `second` must drop before `first`), Candidate 2's drop order (`first` before `second`) violates the dependency, and the compiler rejects the `match` statically rather than reordering destructors behind the programmer's back.

---

### Guards, Observation Blocks, and Sequential Computation Ownership

#### Function Calls and Pointer Reads in Guards

Guards may invoke functions on scalar fields of uncommitted bindings without consuming the scrutinee:

```flurry
fn accept(ready: bool) -> bool { ready }

fn inspect(packet: Packet<T>) -> bool where T {
    packet match {
        item if accept(item.ready) => true,
        _ => false,
    }
}
```

- `accept(item.ready)` copies only `item.ready: bool`. If it returns `false`, the intact `packet` passes to `_`.
- Guard calls are **never replayed**, and short-circuiting expressions preserve short-circuit evaluation.
- Resources created privately inside the callee follow ordinary call cleanup rules.
- **Currently supported observation calls:** Direct functions and instantiated generics, scalar and `Copy`-evidenced code arguments/results, valid default arguments, known code-pointer calls, nested calls, and read-only pointer arguments with known provenance (checking both the argument expression and the callee's memory summary to reject writes to caller memory, unverified cleanup, or potential specification rejections—and conditional address selection cannot hide writes).
- **Currently rejected in rollbackable guards:** Consuming external affine values, unknown callbacks, capturing closures, and general potentially rejectable calls require full candidate failure-path resource transactions and are explicitly rejected (an implementation boundary, not a permanent language ban).

#### Inner Guards Inside `or` and Field-Level Guards

Observation guards may appear inside an individual `or` candidate or directly on a field sub-pattern, using parentheses to delimit scope cleanly:

```flurry
fn inspect_packets(value: Tuple<Packet<T>, Packet<T>>) -> bool where T {
    value match {
        ((first, second) if accept(first.ready)) or
        ((second, first) if accept(first.ready)) => first.ready,
        _ => false,
    }
}
```

When the first candidate's guard fails, its tentative bindings and origins roll back completely, and the second candidate evaluates in its own lexical environment—where `first` refers to the **second** tuple element. Upon success, bindings still drop in reverse order of the winning candidate's acquisition. Field guards, `Copy` observations inside `as whole`, and `let ... else` share this exact discipline.

#### Field Order and Prior-Binding Visibility

- **Tuples and positional enum payloads:** Matched strictly from left to right. Subsequent field guards and sequential computations may observe any binding introduced by earlier fields (and nested tuples/variants inherit outer prior bindings). Forward references are rejected, and duplicate binding names within a single complete pattern are forbidden. Bindings never leak to subsequent arms, `let ... else` `else` branches, or the initializer expression itself. This scoping rule holds uniformly in both runtime matching and `comptime` generators.

  ```flurry
  fn same_pair(value: Tuple<bool, bool>) -> bool {
      value match {
          (first, (second if first == second)) => true,
          _ => false,
      }
  }
  ```

- **Structs, anonymous records, and named enum payloads:** Fields are looked up by name and matched/executed in the **type's declared field order**:

  ```flurry
  struct Pair { first: bool, second: bool }

  fn same_record(value: Pair) -> bool {
      value match {
          { first: a, second: (b if a == b) } => true,
          _ => false,
      }
  }
  ```

  Because names are lexically visible from left to right in source, any binding referenced in a field guard must also be **already established in actual declaration matching order**—writing a later-declared field earlier in the pattern does not execute it early (so `{ second: b, first: (a if b) }` is rejected). The DR-0020 visibility and `Linear` completeness rules apply here as well, and field guards cannot consume the subject prematurely.

#### Sequential Computation (`and ... is`) Ownership and Memory Summaries

Sequential matching computes derived values from earlier bindings and matches those derived values before committing the arm:

```flurry
fn flip(value: bool) -> bool { not value }

fn inspect_computed(packet: Packet<T>) -> bool where T {
    let item and flip(item.ready) is inverted
        and flip(inverted) is restored = packet;
    restored and not inverted
}
```

- `item` owns the original `packet`; `inverted` and `restored` hold computed values, not fields moved out of `packet`.
- Each computation executes **only if** everything to its left succeeded; if a right-hand match fails, all tentative bindings of the candidate roll back and the next candidate receives the intact scrutinee.
- Chained computations, sequential matching inside `or`, and `let ... else` all participate in resource checking with single evaluation on the original pattern tree.
- Currently supported intermediate values: built-in scalars and capture-free `Copy` code values obeying observation-expression rules. Intermediate results holding owned resources, pointers, or side effects require dedicated failure-path cleanup and provenance transport and are currently rejected.
- **Boolean scrutinee coverage:** Links prior bindings, computed booleans, and downstream patterns (e.g., `flag and not flag is true` together with `flag and not flag is false` exhausts `bool`). When an outer guard follows an `or`-pattern, it uses the first succeeding candidate's bindings and never backtracks to later `or` candidates on guard failure.
- **Memory summaries and callable-bearing aggregates:**
  - Read and call footprints from sequential computation expressions enter the function's memory summary; computed bindings carry their own result type rather than inheriting subject field provenance.
  - `let ... else` checks the `else` branch in the pre-match environment and merges its returned pointer provenance with the success path.
  - Aggregates containing callables use a dedicated identity propagation path: enum fields are keyed by `(variant, field_index)`, preserving named code identities and known closure captures across `match`, `or`, and `let ... else`.
  - Fields absent from inactive variants are tracked distinctly from unknown-provenance live fields (appearing as `(absent-variant)` in summary dumps, grounded strictly in construction or verified tags, never standing in for an unknown callback). Unknown callbacks cannot borrow calling permission from an empty variant branch.
  - Resource checking exports these variant-qualified paths (including anonymous callback payloads and re-captured enums inside closures) to the memory solver; call sites still verify read/write footprints and return aliases against real owners, and moved owners never become live again by being wrapped in an enum.
  - Closures may overwrite a captured enum from one variant to another containing a fixed callback definition: summaries preserve initial inactive-payload facts and aggregate all callback identities reachable across calls while runtime executes only the active variant's callback. Dynamic callback replacement from call arguments still requires an explicit environment state-transition contract. For recoverable `Copy` captures, recursive factories returning updatable closures reconstruct code evidence via a fixed-point-checked cross-call candidate set without reverting already-executed closures to their initial state. When a fixed definition captures a pure-data enum, tag and field values abstract as runtime data and all possible read targets remain in the summary.

#### Observation Blocks (`do { ... }`), Temporaries, Code Values, and Defaults

1. **Observation blocks (`do { ... }`):**

   ```flurry
   fn inspect_block(packet: Packet<T>) -> bool where T {
       let item and do {
           let original = item.ready;
           var result = not original;
           result = not result;
           accept(result)
       } is true = packet else { return false; };
       item.ready
   }
   ```

   Local scalar declarations, nested blocks, branches, scalar calls, and assignments to variables declared **within that block** are supported. Local bindings live only inside the block, never survive candidate failure, and are never replayed to construct cleanup plans. Observation blocks currently forbid writing outer variables, creating live data-pointer bindings, consuming candidate owners, or returning from the enclosing function. Private pointer-free resources created inside the block may be constructed and delivered when both calls and drops are proven non-rejectable.

2. **Expression parsing and owned temporaries in guards:**
   - Struct construction and field/method access inside guards parse as ordinary expressions (e.g., `_ if Probe { flag: value }.flag`) without extra parentheses—across `match`, `let ... else`, `if ... is`, and `inline for` filters—while preserving outer `{` and `do` boundaries.
   - Direct guard calls may construct and pass owned temporary arguments without wrapping in `do`:

     ```flurry
     struct Probe { flag: bool }

     fn inspect(probe: Probe) -> bool { probe.flag }

     fn choose(value: bool) -> bool {
         value match {
             _ if inspect(Probe { flag: value }) => true,
             _ => false,
         }
     }
     ```

   - Temporary aggregate projections (`make_probe().flag`, `inspect_bool(make_probe().flag)`, `make_flag().as(bool)`, `make_choice()'tag_name`) retain full temporary ownership and cleanup responsibility: projecting a scalar field, unwrapping a newtype, or reading an enum's `'tag_name` never erases cleanup of the temporary owner.
   - Compound conditions such as `left().flag and right().flag` treat the whole guard as a single full expression: if `left().flag` is `false`, `right()` is never called; when both evaluate, both observations complete first, temporaries drop in reverse construction order, and control then enters the selected branch (identical both with and without `do`, before and after inlining).
   - Wrapping and unwrapping an existing non-`Copy` binding cannot launder `Copy` or bypass candidate-failure preservation; moving the candidate subject or an external owner into a guard argument is always rejected, even if the guard returns `true`.
   - Any factory, callee, or destructor that may reject is rejected under rollbackable observation guards; memory summary construction records call rejection facts but never overrides resource-check rejections.

   **Worked Trace: Full-Expression Temporary Cleanup Order in Guards**

   Consider a compound guard `_ if left().flag and right().flag => enter_arm()`:

   | Case | Step 1 | Step 2 | Step 3 | Step 4 |
   |------|--------|--------|--------|--------|
   | `left().flag == false` | Construct `tmp_left = left()`; read `tmp_left.flag` (`false`) | Short-circuit: `right()` is **never called** | Drop `tmp_left` at full-expression boundary | Guard fails; proceed to next arm |
   | `left().flag == true`, `right().flag == true` | Construct `tmp_left = left()`; read `tmp_left.flag` (`true`) | Construct `tmp_right = right()`; read `tmp_right.flag` (`true`) | Drop `tmp_right`, then drop `tmp_left` (reverse construction order) | Commit arm and execute `enter_arm()` |
   | `left().flag == true`, `right().flag == false` | Construct `tmp_left = left()`; read `tmp_left.flag` (`true`) | Construct `tmp_right = right()`; read `tmp_right.flag` (`false`) | Drop `tmp_right`, then drop `tmp_left` | Guard fails; proceed to next arm |

   ```flurry
   newtype Flag = bool;
   enum Choice { alpha(u32), beta(u32) }

   fn make_flag() -> Flag { true.as(Flag) }
   fn make_choice() -> Choice { Choice.alpha(1u32) }

   -- Valid: temporary owners from factories are observed via `.as(bool)` and `'tag_name`,
   -- then dropped deterministically at the guard's full-expression boundary.
   fn observe_temporaries(input: u32) -> bool {
       input match {
           _ if make_flag().as(bool) and make_choice()'tag_name == "alpha" => true,
           _ => false,
       }
   }

   -- Rejected: wrapping an existing affine binding into a temporary cannot launder Copy
   -- fn bad_launder(packet: Packet<T>) -> bool where T {
   --     packet match {
   --         p if inspect(Wrap { inner: p }) => true, -- static error: moves candidate `p`
   --         _ => false,
   --     }
   -- }
   ```

3. **`Copy` code values, factories, inner `match`, and local patterns in observations:**
   Observation blocks and guards may store, mutate (locally), and call `Copy` code values whose target identities are statically known (if branches merge multiple targets, every target must satisfy the non-rejectable observation contract):

   ```flurry
   trait Copy {}
   typealias Action = fn(bool) -> bool;
   impl Copy for Action {}

   fn invert(value: bool) -> bool { not value }
   fn produce() -> Action { invert }

   fn inspect_code() -> bool {
       false match {
           _ and produce() is action if action(false) => action(false),
           _ => false,
       }
   }
   ```

   Code identities may also flow directly from factory calls (`produce()(false)`), higher-order arguments, conditional expressions, inner `match` expressions, or irrefutable local `let` patterns inside `do`:

   ```flurry
   fn unchanged(value: bool) -> bool { value }

   fn inspect_choice(flag: bool) -> bool {
       false match {
           _ and (flag match {
               true => produce(),
               false => unchanged,
           }) is action if action(false) => true,
           _ => false,
       }
   }

   fn inspect_local_pattern() -> bool {
       false match {
           _ and do {
               let _ and produce() is action = false;
               action
           } is next => next(false),
       }
   }
   ```

   Both the factory and the returned target are verified for non-rejectability. Temporary callables clean up at the observation expression boundary without re-executing the factory. Ordinary `let ... else` retains already-executed pattern-computation and guard records even when the guard is always `false`.

4. **Default arguments in observation calls:**
   Observation calls may omit scalar or `Copy` code parameters with valid defaults. Explicit arguments evaluate first in the caller's environment; omitted defaults then evaluate in **parameter declaration order** in an isolated parameter environment with access only to already-prepared parameters:

   ```flurry
   fn opposite(value: bool) -> bool { not value }
   fn select(value: bool,
             .second: bool = opposite(value),
             .third: bool = opposite(second)) -> bool {
       third
   }

   fn inspect_defaults() -> bool {
       false match {
           _ if select(true) => true,
           _ => false,
       }
   }
   ```

   Supplying `.second` explicitly skips its default expression so `.third` observes the supplied argument. Default expressions must pass P3 checks, the target call is checked independently for rejectability, and a skipped default callback's known identity never transfers to an explicitly passed unknown callback.

   | Call in Guard | Evaluation Sequence | Callback / Purity Checking |
   |---------------|---------------------|----------------------------|
   | `select(true)` | 1. Prepare `value = true`<br>2. Eval `.second = opposite(true)` (`false`)<br>3. Eval `.third = opposite(false)` (`true`)<br>4. Call `select` | Each default checked for P3; `select` checked separately for rejectability |
   | `select(true, .second = true)` | 1. Prepare `value = true`, `.second = true` in caller env<br>2. Skip `.second` default<br>3. Eval `.third = opposite(true)` (`false`)<br>4. Call `select` | Skipped default's evidence is never inherited by explicit argument |

5. **Preserving earlier field computations when later fields fail:**

   ```flurry
   struct Pair { left: bool, right: bool }

   fn inspect_pair(gate: *bool) -> bool {
       Pair { left: true, right: true } match {
           { left: _ and gate.* is _, right: false } => false,
           _ => true,
       }
   }
   ```

   Even though `right: false` fails, `gate.*` has already executed before reaching `right`; the compiler must preserve the memory-safety obligation of that read (likewise across enum tag mismatches, scrutinees saved in locals, and guard failures). Provably dead arm bodies may be pruned, and pure structural matches with no computation steps may prune based on definite later-field mismatches.

   **Comparison: Field Computation Preservation vs. Pure Structural Pruning**

   ```flurry
   -- Case A (computation present in earlier field): `gate.*` MUST remain checked for
   -- pointer validity and memory effects even though `right: false` guarantees mismatch.
   -- The arm body (`false`) may be pruned as unreachable, but the read obligation stays.

   -- Case B (pure structural match with no field computations):
   fn pure_prunable() -> bool {
       Pair { left: true, right: true } match {
           { left: true, right: false } => false, -- provably unreachable with zero side effects
           _ => true,
       }
   }
   ```

6. **Multi-position `Copy` extraction in `or` without `as`:**

   ```flurry
   enum Signal where T {
       left(bool, T),
       right(T, bool),
   }

   fn enabled(value: Signal<T>) -> bool where T {
       value match {
           .left(flag, _) or .right(_, flag) => flag,
       }
   }
   ```

   When every exported binding is `Copy`, `or` candidates may copy from distinct payload slots without an outer `as`. The compiler checks each candidate independently and merges pointer provenance, callback evidence, and liveness per binding without conflating one candidate's provenance with all others. The intact scrutinee survives to its cleanup boundary without splitting into multiple residual layouts (while affine payloads continue to use the conditional-move residual cleanup plans described above).

#### Observation-Phase Capability Matrix (Guards, `do { ... }` Blocks, and `and ... is`)

The table below summarizes which operations are currently accepted vs. explicitly rejected inside rollbackable candidate observations (guards, observation blocks, and sequential `and ... is` expressions):

| Operation Inside Candidate Observation | Status | Normative / Implementation Reason |
|----------------------------------------|--------|-----------------------------------|
| Reading/copying scalar fields of uncommitted bindings | **Allowed** | Leaves scrutinee intact for subsequent candidates |
| Calling direct / instantiated functions with scalar or `Copy` code args & results | **Allowed** | Must be non-rejectable; evaluated once without replay |
| Passing read-only pointer args with known provenance | **Allowed** | Checked against callee memory summary (no caller writes, no unverified drop, no spec rejection) |
| Constructing owned pointer-free temporaries (`Probe { flag: value }`, `make_probe().flag`, `make_flag().as(bool)`, `make_choice()'tag_name`) | **Allowed** | Full temporary ownership & reverse-order drop preserved across `and`/`or` full expressions |
| Local `let` / `var` scalar or `Copy` code bindings & assignments inside `do { ... }` | **Allowed** | Strictly block-private; discarded cleanly on candidate failure |
| Default scalar / `Copy` code arguments in observation calls | **Allowed** | Explicit args evaluated first; defaults in parameter declaration order (P3 checked) |
| Inner `match` and irrefutable local `let` patterns over scalars / `Copy` code | **Allowed** | Evaluated in own binding scope without leaking outer mutations |
| Moving the candidate scrutinee or an external owner into a guard call | **Rejected** | Would invalidate the scrutinee if the guard returns `false` (rejected even if guard returns `true`) |
| Writing an external `var` or mutating caller memory via pointer | **Rejected** | Violates rollbackable observation; conditional address selection cannot hide writes |
| Returning (`return`) from enclosing function inside an observation `do { ... }` block | **Rejected** | Requires full candidate failure-path transaction |
| Invoking an unknown callback, capturing closure, or potentially rejectable factory/callee/destructor | **Rejected** | Implementation boundary awaiting general candidate failure-path transactions |
| Wrapping & unwrapping a non-`Copy` outer binding in a temporary | **Rejected** | Temporary wrapper never launders `Copy` |
| Forward-referencing a later-declared struct field written earlier in source (`{ second: b, first: (a if b) }`) | **Rejected** | Struct fields execute in declaration order, not source order |

#### Callable-Bearing Enum Provenance in Memory Summaries

When aggregates store function pointers or closures inside `enum` variants and are destructured via `match`, `or`, or `let ... else`, the memory solver tracks exact variant-qualified provenance:

| Provenance Case | Representation in Summary | Safety Guarantee |
|-----------------|---------------------------|------------------|
| Inactive variant field | `(absent-variant)` | Proven absent by construction or verified enum tag; never masks an unknown callback |
| Active variant with known named function / fixed closure | Exact callable identity at `(variant, field_index)` | Call site verifies read/write footprint and return aliases against real owners |
| Closure replacing its captured enum with another fixed-callback variant | Union of initial inactive-payload facts + reachable fixed callback identities | Runtime invokes only the active variant; summary conservatively covers all reachable callbacks |
| Dynamic callback supplied by a call argument replacing captured variant | Requires explicit environment state-transition contract | Not treated as a reusable fixed definition across calls |
| Recoverable `Copy` capture in a recursive factory returning an updatable closure | Fixed-point-checked cross-call candidate set | Reconstructs code evidence without reverting an already-executed closure to its initial state |
| Fixed definition capturing a pure-data enum | Tag and field values abstracted as runtime data | Every possible read target remains accounted for in the summary |

---

### Anonymous Struct Field Patterns

Anonymous structs produced by attribute/property collection (`...properties: T`) can be destructured by field name in any order. Omitted fields are ignored, and field moves plus residual cleanup obey standard ownership rules:

```flurry
fn build(...properties: T) -> T where T { properties }

fn read() -> bool {
    let options = build { enabled: true, nested: build { value: false } };
    let { nested: { value }, enabled } = options;
    enabled and not value
}
```

Nested fields support literals, bindings, and arbitrary sub-patterns. Referencing an unknown field, duplicating a field name, or leaving a `match` non-exhaustive is statically rejected:

```flurry
-- Valid: arbitrary field order, omitted fields, and nested literal matching
fn check_nested_flag() -> bool {
    let cfg = build { retries: 3u32, mode: .fast, nested: build { active: true } };
    cfg match {
        { nested: { active: true }, mode: .fast } => true,
        _ => false,
    }
}

-- Rejected 1: unknown field name in anonymous struct pattern
-- let { nonexistent } = build { enabled: true };

-- Rejected 2: duplicate field name in the same struct pattern
-- let { enabled: a, enabled: b } = build { enabled: true };

-- Rejected 3: non-exhaustive match on anonymous struct boolean field
-- build { enabled: true } match {
--     { enabled: true } => 1,
-- }
```

### Summary of `let ... else` / `var ... else` Edge Cases

When destructuring with `let` or `var` plus an `else` clause:

1. **Divergence requirement:** The `else` block must have type `never` (via `return`, `break`, `continue`, or a diverging call). Reaching the end of the `else` block normally is a static error.
2. **Binding scope isolation:** Bindings introduced by `pattern` are visible **only after** the `let ... else` statement—never inside the initializer expression and never inside the `else` block itself.
3. **Affine preservation on failure:** If the refutable pattern fails, any partial tentative bindings are rolled back and the scrutinee drops cleanly before (or as part of) entering the `else` block; the `else` block observes the pre-match lexical environment.
4. **Loop integration:** Inside a `for` or `while` loop, `else { continue; }` or `else { break outer; }` provides a concise, zero-nesting filter without creating extra indented blocks:

```flurry
fn sum_valid_ports(entries: List<?u16>) -> u32 {
    var total: u32 = 0u32;
    for entry in entries {
        let port? = entry else { continue; }
        total += port.as(u32);
    }
    total
}
```

---

### Pattern Precedence, Grouping Parentheses, and Negation (`not`)

Pattern precedence defines the **syntactic grouping scope** of pattern combinators; it does **not** alter the top-to-bottom evaluation order of `match` arms. The table below lists binding tightness from **tightest (top)** to **loosest (bottom)**. Adjacent operators at the same precedence level associate left-to-right, and parentheses `(...)` always form a complete inner sub-pattern first.

| Tightness Level | Forms | Grouping Rule |
|-----------------|-------|---------------|
| 1. Name projection | `E.variant` | Forms the complete pattern head first |
| 2. Application | `P(...)`, `P{...}`, `E<...>` | Binds payload or type arguments to the head |
| 3. Success wrappers | `p?`, `p!` | Applies to the already-formed pattern on the left |
| 4. Alternative choice | `p or q` | Checks each side independently; exported bindings must match |
| 5. Whole binding | `p as name` | Binds the entire value matched by the left-hand pattern |
| 6. Guards & sequential match | `p if expr`, `p and expr is q` | Attaches after the complete left-hand pattern |

Concrete grouping consequences:

- `1 or 2 as value` parses as `(1 or 2) as value`.
- `n? as whole` binds the unwrapped payload to `n` and the entire present optional `?T` to `whole`.
- Inside `p if expr`, `expr` is parsed under **expression rules**, so boolean `and` / `or` inside `expr` are never parsed as pattern-level `or` or `and ... is`.

#### Prefix Patterns and Ranges

- Prefix pattern operators—`not`, `error`, `ref`, and `async`—capture the complete pattern following them within the current syntactic scope.
- Range endpoints likewise respect the current grammar boundary. Whenever a range pattern is combined with `as`, `or`, or another combinator, **use parentheses explicitly** to delimit the range: `(10..20) as value`, `(10..20) or 30`.
- Neither prefix patterns nor range patterns inherit expression-operator precedence merely because they share spellings with expression operators.

#### Grouping Parentheses vs. Tuples and Unit

Parentheses delimit pattern scope just like expression grouping and do **not** introduce an extra destructuring layer:

| Form | Meaning |
|------|---------|
| `(p)` | Groups `p` to match the original value directly (no tuple unwrapping) |
| `(p,)` | 1-element tuple pattern |
| `(p, q)` | 2-element tuple pattern |
| `()` | Unit (`void`) pattern |

Grouping contrasts:
- `(1 or 2)?` places the choice *inside* the optional payload; `1? or 2?` matches two separate present-optional alternatives.
- `not (1 or 2)` negates the entire alternation; `(not 1) or 2` restricts negation strictly to the first alternative.
- Grouping parentheses **never legalize** an otherwise invalid pattern—for example, wrapping incompatible `or` bindings in parentheses is still rejected.

#### Precedence and Grouping Disambiguation Table

| Written Pattern | Effective Grouping | Explanation |
|-----------------|--------------------|-------------|
| `1 or 2 as value` | `(1 or 2) as value` | `or` binds tighter than `as` |
| `n? as whole` | `(n?) as whole` | `?` binds tighter than `as`; `n` gets payload, `whole` gets `?T` |
| `(1 or 2)?` | Choice inside `?` | Matches present optional whose payload is `1` or `2` |
| `1? or 2?` | `(1?) or (2?)` | Choice between two present-optional patterns |
| `not (1 or 2)` | Negation of whole choice | Rejects both `1` and `2` |
| `(not 1) or 2` | Choice of negated `1` and `2` | Matches everything except `1` (note `2` is already accepted by `not 1`) |
| `p or q if cond` | `(p or q) if cond` | Outer guard attaches after `or`; failing `cond` does NOT retry `q` |
| `(p if c1) or (q if c2)` | Inner guards per candidate | Failing `c1` rolls back `p` and tries `q` |
| `(10..20) as n` | Grouped range with `as` | Parentheses explicitly delimit range before `as` |
| `p if a and b` | `p if (a and b)` | Guard expression uses expression precedence, not pattern `and is` |
| `(p)` vs. `(p,)` | Direct grouping vs. 1-tuple | Trailing comma creates a 1-element tuple pattern |

#### Negation (`not`) Over Scalar Aggregates and Exhaustiveness Complements

`not` may observe structs and enums whose fields are supported scalars (including nested combinations):

```flurry
struct Flag { value: bool }
enum State { idle, ready(Flag) }

fn is_not_ready(state: State) -> bool {
    state match {
        not .ready({ value: true }) => true,
        .ready({ value: true }) => false,
    }
}
```

Normative rules for `not` and complement proofs:

1. **Evaluation and binding isolation:** `not pat` executes the complete inner candidate match (including discriminant checks and guards) and then inverts the boolean outcome. Bindings introduced inside `pat` are **never** exported to the enclosing pattern.
2. **Ownership and `Copy` obligations:** Execution still requires `Copy` evidence for the observed `State` and `Flag` and recursively checks drop obligations; structural observability alone never confers `Copy`. Aggregates containing pointer fields are outside the current `not`-pattern implementation scope. Generic fields may leverage proved type equalities in scope, without unfolding normal-form heads to hunt for field types.
3. **Exact complement proofs across domains:**
   - **Booleans, empty payloads, tuples, structs, enums, and `or`:** The coverage analyzer computes exact complements across nested constructors and `or` alternatives while preserving cross-field correlations. This transformation serves static coverage proofs only—runtime still executes the original candidates and guards in source order and stops at the first matching `or` alternative. Unknown guards, extractor calls, and uncomplementable structures are never treated as "non-matching" to invert; budget exhaustion returns `Unknown` and never accepts an incomplete `match`.
   - **Candidate-local boolean guards and local scalar mutation:** Guards such as `not .ready({ value: flag if flag })` and `.ready({ value: flag if flag })` are proved complementary; on `bool`, `flag if flag` and `flag if not flag` exhaust both values. Guard blocks on `bool`, integers, `char`, exact `Float`, `f32`, and `f64` may declare and update local scalar variables (e.g., `x if do { var selected = x < 10; selected = not selected; selected }`), preserving snapshots saved prior to reassignment while excluding writes to external bindings or projected memory places. Calling an unknown function and subsequently overwriting its local result **never** erases the fact that the unknown call executes, and therefore never produces a coverage proof.
   - **Integer and `char` intervals:** Patterns such as `not (.number(-5..=5) or .letter('a'..='z'))` complement exact interval regions. Complementing requires an **exact** matched region—conservative positive-only coverage cannot be inverted. Range checks use candidate-local subject observations without exporting internal temporary bindings, so multiple range arms under `or` need not align internal temporaries. Guards reading external variables or calling unknown functions still require a fallback branch.
   - **Floating-point fields:** Exact compile-time `Float` keeps exact endpoints, while `f32`/`f64` retain the unordered `NaN` class and merge `+0.0`/`-0.0` in comparisons. Consequently, `not .some(0.0..1.0)` accepts `.some(NaN)` and cannot be rewritten into the union of two reversed comparisons. A `NaN` literal pattern matches nothing, so its complement must still include `NaN`. Self-equality, non-self-equality, and unknown guards check the entire floating-point domain identically whether top-level or nested inside an enum.
   - **Open `Symbol` domain:** The complement of a `Symbol` pattern always includes **all symbols not listed in source**. For instance, `not (.some(.red) or .some(.blue))` matches other enum variants *and* `.some(.green)` and every other symbol name. The analyzer always retains an explicit "other symbols" equivalence class, so listing finitely many symbol literals never exhausts `Symbol`. Self-contained symbol-comparison guards complement accurately; guards depending on external variables or unknown calls do not currently provide aggregate complement evidence.
   - **Error-qualified results (`!Errors T`):**

     ```flurry
     enum Failure { bad(bool) }
     typealias Outcome = ![Failure] bool;

     fn not_bad(value: Outcome) -> bool {
         value match {
             not (error .bad(true)) => true,
             error .bad(true) => false,
         }
     }
     ```

     Here, `not (error .bad(true))` accepts every success value (`true!`, `false!`) as well as `error Failure.bad(false)`, while `not true!` accepts `false!` and every error branch. Coverage analysis preserves full distinct error type identities (e.g., `Failure<bool>` and `Failure<u8>` are never merged) and supports `void` success payloads. These matching rules leave error and algebraic effect ABIs completely separate. Runtime execution still requires `Copy` evidence for the result aggregate and its non-builtin payloads, and checks drop obligations across **all** branches (never skipping inactive payload checks based on the matched tag).

#### Domain-by-Domain Complement (`not`) Coverage Summary

| Domain | Complement Behavior (`not pat`) | Exhaustiveness Caveats |
|--------|----------------------------------|------------------------|
| `bool` | Exact boolean complement | Supports candidate-local guards (`flag if flag` vs. `flag if not flag`) |
| Fixed integers / `char` | Exact complement of finite interval unions | Requires exact inner region; conservative positive coverage cannot be inverted |
| Exact `comptime Float` | Exact interval complement | Preserves exact endpoints; no `NaN` |
| `f32` / `f64` | Complement over ordered intervals **plus** `NaN` class | `not (0.0..1.0)` includes `NaN`; `NaN` literal matches nothing |
| `Symbol` | Complement always retains an explicit `"other symbols"` class | Open domain: listing finitely many symbols never exhausts `Symbol` |
| `BitVec<W>` | Exact bit-region complement (including zero-width & multi-word) | Unknown guards cannot be inverted; `BitVec` `and`/`or` never short-circuit |
| Scalar-only `Tuple` / `struct` / `enum` | Structural product/sum complement preserving cross-field correlations | Requires `Copy` & recursive drop checks; pointer fields not supported in `not` |
| `!Errors T` | Preserves success branch (including `void`) + distinct full error type identities | Distinct generic instantiations (`Failure<bool>` vs. `Failure<u8>`) never merge |

#### Concrete Examples of Exact Complement Proofs Across Domains

```flurry
-- 1. Integer and char interval complement inside an enum
enum Token {
    number(i32),
    letter(char),
}

fn outside_small_token(tok: Token) -> bool {
    tok match {
        not (.number(-5..=5) or .letter('a'..='z')) => true,
        .number(-5..=5) or .letter('a'..='z') => false,
    }
}

-- 2. Floating-point enum complement: `not .some(0.0..1.0)` accepts `.some(f64.NaN)`
enum MaybeFloat {
    none,
    some(f64),
}

fn outside_unit_float(v: MaybeFloat) -> bool {
    v match {
        not .some(0.0..1.0) => true,
        .some(0.0..1.0) => false,
    }
}

-- 3. Open Symbol domain complement: retains an explicit "other symbols" class
enum TaggedSym {
    empty,
    some(Symbol),
}

fn not_red_or_blue(v: TaggedSym) -> bool {
    v match {
        not (.some(.red) or .some(.blue)) => true, -- matches .empty, .some(.green), etc.
        .some(.red) or .some(.blue) => false,
    }
}

-- 4. Guard block with local scalar reassignment preserving pre-update snapshot
fn flipped_range_check(x: i32) -> bool {
    x match {
        v if do {
            var selected = v < 10;
            selected = not selected;
            selected
        } => true,
        v if v < 10 => false,
    }
}

-- 5. Error-qualified type with `void` success payload and distinct generic error types
enum GenericErr where T { Code(T) }

fn classify_void_outcome(res: ![GenericErr<bool>, GenericErr<u8>] void) -> u8 {
    res match {
        not ()! => 1u8, -- matches every GenericErr<bool> and GenericErr<u8> branch
        ()! => 0u8,     -- matches the void success branch
    }
}
```

Notice in example 5 that `GenericErr<bool>` and `GenericErr<u8>` retain completely distinct error type identities in coverage analysis—matching `error GenericErr.Code(true)` never covers `GenericErr<u8>`, and `not ()!` cleanly complements the `void` success branch across the entire error row.

---

### Expression-Dual Patterns (`?`, `!`, `error`)

Flurry maintains a direct visual and semantic duality between value-level constructors/eliminators and pattern-level destructuring:

| Pattern Form | Dual Expression Form | Meaning in Pattern Position |
|--------------|----------------------|-----------------------------|
| `pat?` | Optional elimination / propagation (`expr?`) | Matches a present `?T` and matches its payload against `pat` |
| `pat!` | Error-result success elimination / propagation (`expr!`) | Matches the success branch of `!Errors T` and matches its payload against `pat` |
| `error pat` | Error construction (`error expr`) | Matches an error branch of `!Errors T` and matches the error payload against `pat` |

---

### In-Place Borrowing of Error Results (`*!E T`)

When a runtime match applies success (`value!`) or error (`error err`) patterns directly to a pointer to an error-qualified value (`*!E T` or `*![E1, E2, ...] T`), matching inspects **exactly one pointer indirection in place**:

- `value!` binds `value` to `*T`, pointing directly to the active success payload in storage.
- `error err` binds `err` to `*E` (or the pointer `*Ei` to the specifically matched error type in a multi-error row).
- By-value matching on `!E T` retains its standard move/ownership binding rules unchanged.

```flurry
enum ReadErr { Missing, }

fn success(p: *!ReadErr i32) -> &p ?*i32 {
    p match {
        value! => value,
        error err => null,
    }
}
```

Memory-safety invariants for in-place `*!E T` matching:

1. **Inherited reachability and lifetime:** Both `value` and `err` inherit their reachability set and lifetime directly from `p`.
2. **Tag-only read:** Matching reads only the discriminant tag; it neither copies nor moves the payload.
3. **In-place mutation and invalidation:** Callers may mutate the active payload through the bound pointer, but overwriting the entire error result (`p.* = ...`) invalidates any previously obtained inner payload pointer.
4. **No moving non-`Copy` payloads and no double dereference:** You cannot move a non-`Copy` payload out through the borrowed pointer, and matching never implicitly strips a second pointer layer (`**!E T`).

#### Multi-Error Rows and Explicit Rejections for `*!E T`

When matching a pointer to a multi-error row `*![ReadErr, DecodeErr] Buffer`, each error arm binds a pointer to the specifically selected error type:

```flurry
enum DecodeErr { BadChecksum, Truncated }

fn inspect_multi_in_place(p: *![ReadErr, DecodeErr] i32) -> i32 {
    p match {
        val! => {
            -- Valid: in-place mutation through `*i32` without moving out of `p`
            val.* = val.* + 1;
            val.*
        },
        error ReadErr.Missing as r => -1,       -- `r` has type `*ReadErr`
        error DecodeErr.BadChecksum as d => -2, -- `d` has type `*DecodeErr`
        error DecodeErr.Truncated as d => -3,   -- `d` has type `*DecodeErr`
    }
}
```

```flurry
-- Rejected 1: moving a non-Copy payload out through a borrowed `*T`
-- fn bad_move_out(p: *!ReadErr Handle) -> ?Handle {
--     p match {
--         h! => h.*, -- static error: cannot move affine `Handle` out of `*Handle`
--         error _ => null,
--     }
-- }

-- Rejected 2: overwriting `*p` invalidates the borrowed inner payload pointer
-- fn bad_invalidate(p: *!ReadErr i32) -> i32 {
--     p match {
--         val! => {
--             p.* = error ReadErr.Missing;
--             val.* -- static error: `val` invalidated when whole `*!ReadErr i32` was replaced
--         },
--         error _ => 0,
--     }
-- }

-- Rejected 3: no implicit penetration through a second pointer layer `**!ReadErr i32`
-- fn bad_double_ptr(pp: **!ReadErr i32) -> i32 {
--     pp match {
--         val! => val.*, -- static error: must dereference one layer explicitly (`pp.* match { ... }`)
--         error _ => 0,
--     }
-- }
```

---

### BitVector Patterns

BitVector patterns (`0b...`, `0o...`, `0x...`) slice contiguous bit ranges from `BitVec` values and cross-element layout enums. See [BitVector Patterns](bitvec.md).

---

### Custom Pattern Views via `case`

Custom active/view patterns are declared inside a type or `impl` block with `case`:

```text
case name(self_or_ref_self, ...) -> ReturnType
where ...
{ ... }
```

Normative rules:

- **Receiver:** Typically takes `self` or `*self`.
- **Explicit return type:** Written directly on the signature. Destructuring `case` views conventionally return an **optional tuple** (`?Tuple<...>`): returning `null` signals that the `case` did **not** match, whereas returning a present tuple supplies the extracted payloads to the arm's sub-patterns.
- **Match-site syntax:** Invoked as `.name` or `.name(pat*)`, consistent with symbol and enum variant patterns.
- **Selective field avoidance:** Fields ignored by the caller's pattern need not be materialized or read unconditionally—one of the primary motivations for dedicated `case` views rather than ordinary functions returning eager tuples.
- **Purity and analyzability tiers:** Both purity and analyzability are stratified; purity details live in [Runtime Purity](../../resource-management/runtime-purity.md), while full analyzability tier tables are specified separately.

#### Designing Pure and Efficient `case` Views

Because `case` views participate in the same `pattern_automata` purity classification as built-in pattern protocols, annotating a read-only `*self` view with `^attrs.purity.p3` (or declaring a pointer-free by-value view `pure case`) allows the compiler to cache its observation across arms in a single `match`:

```flurry
struct HttpRequest {
    method: str,
    path: str,
    content_length: usize,

    ^attrs.purity.p3
    pub case post_json(*self) -> ?Tuple<str, usize> {
        if self.method.* == "POST" and self.content_length.* > 0 {
            (self.path.*, self.content_length.*)
        } else {
            null
        }
    }
}

fn route(req: HttpRequest) -> str {
    req match {
        .post_json("/api/items", len) if len <= 4096 => "create_item",
        .post_json("/api/items", _) => "payload_too_large",
        .post_json(path, _) => path,
        _ => "fallback",
    }
}
```

In `route`, because `post_json` is verified `P3`, `CompactViewCall` caches the result of `req.post_json()` once per `match` entry rather than recomputing it three separate times across the three `.post_json(...)` arms. Furthermore, on the second arm where `len` is matched by `_`, the compiler is not forced to materialize unused bindings.

---

## Common Examples

### Literals, Ranges, `or`, Symbols, Enums, Structs, Lists, `as`, and Guards

```flurry
-- Literals, ranges, `or`, and wildcard `_`
fn classify_score(score: i32) -> str {
    score match {
        100 => "perfect",
        90..=99 => "excellent",
        60..=89 => "pass",
        0 or 1 => "near_zero",
        _ => "other",
    }
}

-- Symbols and enum variants
fn status_message(status: Status) -> str {
    status match {
        .ok => "ok",
        .pending => "wait",
        .error => "fail",
    }
}

fn handle_msg(msg: Msg) {
    if msg is do {
        .quit => shutdown(),
        .write(text) => write_all(text),
        .move { x, y } => move_to(x, y),
    }
}

-- Structs, lists, `as`, and guards
fn on_y_axis(point: Point) {
    if point is { x: 0, y } do {
        println("{}", y);
    }
}

fn split_head(items: List<i32>) {
    items match {
        [] => println("empty"),
        [only] => println("{}", only),
        [first, second, ...rest] => println("{}, {}, {}", first, second, rest),
    }
}

fn same_xy(point: Point) {
    if point is { x, y } if x == y do {
        println("diagonal");
    }
}

fn keep_move(msg: Msg) {
    if msg is .move { x, y } as whole do {
        record(whole);
        move_to(x, y);
    }
}
```

### Chained `and ... is`, Dual `?` / `!` / `error`, `let` / `var` Destructuring, and `case`

```flurry
-- `and ... is`: chained dependent matching with a trailing guard
fn enroll(student: Student, course: Course) {
    if student is { class_id: id? }
        and get_class(id) is class?
        and get_major(class.major_id) is major?
        if course.satisfied(major)
    do {
        accept(student, course);
    }
}

-- Expression-dual patterns: `?`, `!`, and `error`
fn from_option(opt: ?i32) -> i32 {
    if opt is n? do {
        n
    } else {
        0
    }
}

fn from_result(result: !IoErr i32) -> i32 {
    if result is v! do {
        v
    } else if result is error e do {
        eprintln("{}", e);
        0
    } else {
        0
    }
}

-- `let` / `var` destructuring and refutable `let ... else` (else must diverge)
fn unpack_pair(pair: Tuple<i32, i32>) -> i32 {
    let (x, y) = pair;
    x + y
}

fn require_adult(student: ?Student) -> str {
    let s? = student else {
        return "missing";
    }
    let .adult(display, _) = s else {
        return "minor";
    }
    display
}

fn mut_coords(start: Point) {
    var { x, y } = start;
    x = x + 1;
    y = y + 1;
    save(x, y);
}

-- Custom `case` view (returns `?Tuple<...>`; `null` signals non-match)
struct Student {
    name: str,
    age: usize,

    pub case adult(*self) -> ?Tuple<str, usize> {
        if self.age.* >= 18 {
            (self.name, self.age)
        } else {
            null
        }
    }
}

fn greet(student: Student) {
    student match {
        .adult(name, age) => greet_adult(name, age),
        _ => greet_minor(),
    }
}
```

*(Host types such as `Status`, `Msg`, `Point`, and `Student` are illustrative; `?Tuple<>` denotes an optional zero-element payload, subject to standard library definitions. Predicate-only `case` views returning `-> bool` are also supported and lowered directly in `pattern_automata`.)*

### Controlling Pattern Scope with Grouping Parentheses

```flurry
fn selected(value: ?u32) -> bool {
    value match {
        (1u32 or 2u32)? => true,
        _ => false,
    }
}

fn selected_number(value: u32) -> u32 {
    value match {
        ((10u32..20u32) or 30u32) as number => number,
        _ => 0u32,
    }
}

fn grouped_value(value: u32) -> u32 {
    let (number) = value;
    number
}

test {
    println("{} {}", selected(2u32), selected(null));
    println("{} {}", selected_number(15u32), selected_number(25u32));
    println("{}", grouped_value(9u32));
}
```

This prints `true false`, `15 0`, and `9`. Notice that `let (number) = value;` groups `number` to match `u32` directly rather than requiring a 1-element tuple `(u32,)`.

---

## Summary of Distinctive Design Choices

| Dimension | Flurry Design |
|-----------|---------------|
| Multi-arm entry forms | Both prefix `if ... is do { ... }` (supports `inline`) and postfix `expr match { ... }` |
| Mandatory `do` keyword | Disambiguates `if expr is pat do { ... }` from `expr { ... }` extension/record forms |
| `?` / `!` / `error` | Pattern forms are direct duals of expression elimination/construction |
| Custom views | `case` declarations inside types/impls, matched via `.name` / `.name(pat*)` |
| `let` / `var` with `else` | Refutable bindings attach a diverging `else` block (behaviorally analogous to Rust `let ... else`) |

---

## Runtime Implementation Guidance

1. **Test-and-bind compilation:** Lower patterns into deterministic sequences of tag/value tests and bindings; `or` implements ordered choice, and `and ... is` implements sequential dependency.
2. **Dual layouts:** `?`, `!`, and `error` patterns inspect the exact tag and payload layout of `?T` and `!Errors T`.
3. **Exhaustive multi-arm dispatch:** Arms are tested in source order; static exhaustiveness guarantees coverage, with `_` acting as the catch-all.
4. **`case` execution:** Invoke (or inline) the `case` body; on `null`, advance to the next arm; on a present value, bind the tuple payload to the sub-patterns while allowing unused fields to be elided.
5. **Static rejections:** Non-exhaustive multi-arm matches, mismatched `or` binding shapes, and invalid bit-vector widths or segments are compile-time errors.

---

## Compiler Implementation Guidance

1. **Precedence and grouping:** Construct pattern AST/HIR trees strictly according to the precedence table above. Grouping parentheses recursively parse a complete inner pattern before participating in outer postfix or infix combinators. Distinguish `(p)`, `(p,)`, and `()` cleanly, and enforce expression boundaries for guards as well as prefix and range extents.
2. **Shared exhaustiveness pipeline:** `if ... is do`, `while ... is do`, and postfix `match` share a single arm-checking and exhaustiveness analysis entry point.
3. **`case` elaboration:** Parse explicit return types and clauses on `case` declarations, check bodies against the optional-tuple contract, and resolve match-site `.name` references to the matching `case` declaration.
4. **Effect, purity, and analyzability hooks:** Keep interfaces open for effect, purity, and analyzability tier integration (the full analyzability tier table is not finalized in this chapter).
5. **`let` / `var` reuse:** Reuse the same pattern checker for `let` and `var` declarations, enforcing that any `else` block on a refutable binding diverges.
6. **Simultaneous renaming when lowering `or` candidates:**
   - When aligning a winning `or` candidate's local bindings onto the shared exported bindings, perform **simultaneous renaming**: read all source values from the current candidate's own successfully exported bindings *before* publishing them to the target binding slots.
   - Pre-existing environment locals with the same slot index—or locals restored after rolling back an earlier failed candidate—must **never** serve as sources for the current candidate.
   - Every source and target must be unique, and renaming must never clobber another exported binding of the same candidate that is not participating in the rename.
   - Both runtime interpretation and compile-time folding obey this exact rule; on guard failure or evaluation-budget exhaustion, all bindings newly created or renamed inside the candidate are rolled back cleanly.

#### Worked Trace: Why Simultaneous Renaming Matters

Consider lowering an `or`-pattern whose two candidates bind the same variables in opposite order:

```flurry
pair match {
    (true, first, second) or (false, second, first) => use_both(first, second),
}
```

Suppose the shared arm slots are `slot_0` (`first`) and `slot_1` (`second`), while Candidate 2 locally binds `second` in `local_a` and `first` in `local_b` (which could even reuse `slot_0` / `slot_1` indices):

| Step | Naive Sequential Rename (Buggy) | Flurry Simultaneous Rename (Required) |
|------|---------------------------------|---------------------------------------|
| 1. Snapshot | *(none)* | Read `tmp_first = candidate2.exported[first]`, `tmp_second = candidate2.exported[second]` strictly from Candidate 2's own exported map |
| 2. Publish | `slot_0 = slot_1` (clobbers `slot_0` before `slot_1 = slot_0` can read it!) | Publish `slot_0 = tmp_first`, `slot_1 = tmp_second` simultaneously without clobbering any untouched binding |
| 3. Guard failure / budget exhaustion | May leave half-overwritten slots or leak Candidate 1's restored bindings | Rolls back every newly created and renamed slot of Candidate 2 cleanly; Candidate 1's prior rolled-back locals are never readable as sources |

This invariant is enforced identically in runtime code generation, MIR/BodyIr interpretation, and compile-time `comptime` folding.

---

## Purity and Analyzability Tiers (Status)

- **Purity tiers (`P0`–`P5`):** Defined and enforced; see [Runtime Purity](../../resource-management/runtime-purity.md).
- **Analyzability tiers:** Stratified in principle; formal tier definitions remain to be finalized.

---

## Pattern View Protocols and `pattern_automata` DAG Compilation

### Runtime `ListPatternView` and `StableListPatternView`

Finite list patterns (`[p0, p1, ...]`, `[p0, ..._]`, `[p0, ...rest]`) are wired to the explicitly bound `ListPatternView` protocol. At runtime, matching follows a strict short-circuiting order:

1. Call the length observer method first.
2. Only if the length check succeeds (exact length for fixed patterns, or `len >= prefix_len` for rest patterns), invoke the element extractor sequentially from index `0` upward and match each element against its sub-pattern.
3. If any step fails, skip all remaining extractions in that candidate.
4. Without a proved stability/purity guarantee, the next candidate performs its own fresh observation rather than reusing cached method results from an earlier candidate.
5. Later element patterns and guards may observe bindings established by earlier elements in the same list pattern.

#### Protocol Structure and Example

Below is a complete self-contained illustration of the list-view protocol contract (using `u64` explicitly as `Size`):

```flurry
typealias Size = u64;

trait ListView {
    assoc Element: Type;
    fn list_pattern_view_get_len(*self) -> Size;
    unsafe fn list_pattern_view_get_element(*self, comptime index: Size) -> Element;
}

struct Repeated { length: Size, value: bool }

impl ListView for Repeated {
    assoc Element: Type = bool;

    fn list_pattern_view_get_len(*self) -> Size { self.length.* }

    unsafe fn list_pattern_view_get_element(*self, comptime index: Size) -> bool {
        self.value.*
    }
}

fn same_pair(value: Repeated) -> bool {
    value match {
        [a, (b if a == b)] => true,
        _ => false,
    }
}
```

#### Driver Binding, Safety Preconditions, and Sysroot Defaults

- **Driver registration:** The driver binds the protocol trait identity via `Protocols.list_pattern` or package-qualified `Selectors.list_pattern`; the sysroot configuration key is `list-pattern-protocol`. Merely naming a trait `ListPatternView` never registers it automatically.
- **Signature validation:** The checker verifies `assoc Element: Type`, `*self` reference receivers on both methods, and the `comptime` index parameter.
- **Built-in sysroot default:** Full sysroot provides and binds `builtin.ListPatternView` by default (re-exported via `builtin.prelude`) using `usize` for length and index, with actual target pointer width supplied by the host compilation path. User types simply `impl ListPatternView` without redeclaring the protocol or passing driver flags. Explicit driver overrides may select an alternative protocol provided length and index share the same supported unsigned integer type (range-checked against that type; `usize` layout is never guessed when target width evidence is absent).
- **`unsafe fn list_pattern_view_get_element` precondition:** On finite lists, `list_pattern_view_get_element` is `unsafe fn`. Callers must uphold `index < self.list_pattern_view_get_len()` at extraction time. List pattern lowering guarantees this precondition by extracting elements **only inside the branch where the length test succeeded**; direct manual calls must discharge the precondition inside `unsafe`. Infinite sequences (`ListPatternViewEndless`) have no length precondition.
- **Seven `unsafe trait` stability markers:** All seven stable-view marker protocols are declared as `unsafe trait`. Writing `unsafe impl` promises that, while relevant state is unchanged, repeated observations return identical results and perform no observable side effects. Views whose required methods all achieve verified purity `>= P3` also qualify for single-observation optimization.
- **`CompactViewCall` single-observation cache boundary:** Single-observation caching may span only unguarded arms or guards proven to have purity `>= P3`. If a guard that may perform writes fails, subsequent candidates **must** re-observe length and elements (or the compiler falls back to sequential per-candidate evaluation for the entire `match`).
- **Resource checking and impure fallback:** View methods remain ordinary checked calls. Resource checking verifies known pointer provenance for candidate inputs, forbids caller-memory writes or unverified cleanup in the callee memory summary, and forbids swallowing specification rejections as "pattern mismatch". Subjects remain valid after candidate failure and drop normally upon arm exit. For general impure `ListPatternView` implementations, coverage analysis never assumes cross-candidate idempotence, preserves per-candidate re-observation, and requires a `_` fallback arm.
- **Default rest slicing and standard library implementations (`builtin.protocols.patterns`):**
  - `builtin.ListPatternView` declares `assoc Rest: Type = Self;` and a default diverging `fn list_pattern_view_rest(*self, comptime start: usize) -> Rest`. Implementations supporting named `...rest` override this method to return a tail view; implementations used only with wildcard `..._` need not override it.
  - `std.collections.Slice<T>` (also exported via `std.prelude`) and `std.collections.Vec<T, .A, .allocator>` (for both default and custom allocators) implement `ListPatternView` when `T :- Copy`, setting `assoc Rest = Slice<T>` and returning an immutable slice starting at `start`.
  - `builtin.StableListPatternView` (`pub unsafe trait StableListPatternView :- ListPatternView {}`, sysroot key `stable-list-pattern-protocol`, CLI flag `--stable-list-pattern-protocol`) certifies side-effect-free cross-arm stability; both `Slice<T>` and `Vec<T, .A, .allocator>` implement it by default.
  - A full end-to-end example using the default sysroot protocol lives in [sysroot-list-patterns.fl](../../../development/examples/sysroot-list-patterns.fl) (run via `python3 -B development/library_check.py --release --stage sysroot-patterns`), covering exact lengths, `..._` prefixes, prior bindings in subsequent guards, empty lists, failed-candidate retries, and single drop of affine subjects with `Drop`. Implementing `ListPatternView` does not automatically grant `Copy` to the subject or elements, nor does it imply that unimplemented tuple/map/string view protocols are already available.

---

### Compile-Time `meta.ComptimeListPatternView` and Two-Phase Rules

Compile-time list patterns use the dedicated `pure comptime trait` **`meta.ComptimeListPatternView`**, imported automatically via `meta.prelude`:

- **Driver binding:** `Protocols.comptime_list_pattern` / `Selectors.comptime_list_pattern`; sysroot key `comptime-list-pattern-protocol`; CLI option `--comptime-list-pattern-protocol`.
- **Two-phase symmetry without name mangling:** Runtime and compile-time protocols share identical method names (`list_pattern_view_get_len`, `list_pattern_view_get_element`) and associated type name (`Element`). Phase and result domain are selected purely by trait identity—never by `_comptime` method suffixes or `ElementComptime`.
- **Receiver and index differences:**
  - Compile-time methods use **value-reference `self`** semantics (no compile-time pointers) and an ordinary value `index` parameter; reading elements requires no runtime `Copy` / `Clone` evidence (while still checking input and output domains).
  - Runtime methods observe the subject via `*self` and receive `comptime index`.
  - Quoted runtime code selects the **runtime** protocol—constructing a quoted pattern inside a `comptime` function never turns its future runtime extractors into compile-time calls.

```flurry
struct PairView { value: bool }

comptime impl ComptimeListPatternView for PairView {
    assoc Element: Type = Integer;

    comptime fn list_pattern_view_get_len(self) -> usize { 2 }

    comptime fn list_pattern_view_get_element(self, index: usize) -> Integer {
        if self.value { 11 } else { 22 }
    }
}

comptime fn inspect(value: PairView) -> bool {
    value match {
        [11, 11] => true,
        _ => false,
    }
}
```

#### Additional Compile-Time, Generic, Aggregate, and Rest Rules

1. **Independent phase implementations:** One type may implement both `ListPatternView` and `ComptimeListPatternView` (even with different `Element` types). Implementing one phase never grants the other. Explicitly bound compile-time protocols have their signatures validated prior to pattern use. Drivers without a separate compile-time binding may continue using supported single-phase or hybrid bindings; full sysroot uses two distinct protocol identities with no `ElementComptime` or `_comptime` suffixes.
2. **`meta.List<T>` built-in implementation:** Full sysroot implements `ComptimeListPatternView` for `meta.List<T>` inside `meta` with `Element = T`, converting lengths and indices accurately via `meta.to_usize` / `meta.from_usize`. Negative values or values exceeding target `usize` range fail cleanly without truncation, and `usize` width is never guessed without target evidence. This gives `meta.List<T>` no runtime layout and never conflates `Integer` with `usize`.
3. **Internal subject observation isolation:** The internal subject observation binding created for a list pattern is scoped strictly to that candidate match and is never exported as a user variable. This lets `or`-patterns try branches independently while unifying only user bindings, across nested tuples, `as whole`, and `inline` / `quote` expansions. The internal subject's address may never escape via extracted bindings, and candidate failure never drops the original subject.
4. **Generic functions over list views:**

   ```flurry
   fn first_of_pair(value: T, fallback: T.as(ListView).Element)
       -> T.as(ListView).Element
   where T :- ListView
   {
       value match {
           [first, _] => first,
           _ => fallback,
       }
   }
   ```

   Distinct implementations instantiate their own `Element` types independently; extraction still requires appropriate `Copy` evidence.
5. **Interaction with `pure`:** `pure` checking never skips implicit pattern view calls. Purity analysis checks both length and element extractors within candidate scope; currently, extractors carrying independent `P4` evidence are accepted, while read-only pointer access alone does not constitute `P4` and cross-function propagation of private target provenance remains conservatively bounded.
6. **`Integer`-indexed compile-time list views:** Compile-time list protocols may also use `Integer` for length and index (matching `meta.List.len` and indexing; compiler-generated lengths and indices are always non-negative), whereas runtime protocols require an unsigned machine-sized integer type:

   ```flurry
   trait ComptimeListView {
       assoc Element: Type;
       comptime fn list_pattern_view_get_len(self) -> Integer;
       comptime fn list_pattern_view_get_element(self, comptime index: Integer) -> Element;
   }

   impl ComptimeListView for meta.List<T> where T {
       assoc Element: Type = T;

       comptime fn list_pattern_view_get_len(self) -> Integer { self.len() }

       comptime fn list_pattern_view_get_element(self, comptime index: Integer) -> T {
           self[index]
       }
   }

   comptime fn First(types: meta.List<Type>) -> Type {
       types match {
           [first, ..._] => first,
           _ => bool,
       }
   }
   ```

   `meta.List<T>` derives user-implementation eligibility from its bound built-in `List` contract without unfolding its body and without transferring eligibility to opaque type factories that happen to return `List`. Element observation uses an immutable snapshot (never conferring runtime `Copy` on `List`), and nested lists invoke the protocol recursively layer by layer (length check before element extraction at every layer). Both protocol methods must belong to the same execution phase; when a single trait binding must serve both phases, use the two-phase trait mechanism with `^attrs.comptime_phase` / phase-annotated members.

   **Nested Compile-Time List Matching Example**

   ```flurry
   -- Nested list matching invokes ComptimeListPatternView recursively layer by layer:
   -- checks outer length == 2 first, then extracts row 0 and checks inner length == 2,
   -- and only extracts row 1 if row 0 matched completely.
   comptime fn diagonal_sum(matrix: meta.List<meta.List<Integer>>) -> Integer {
       matrix match {
           [[a, _], [_, d]] => a + d,
           _ => 0,
       }
   }

   -- Quoted runtime code inside a `comptime` function still selects the RUNTIME
   -- `builtin.ListPatternView` protocol (never turns runtime extractors into comptime calls):
   comptime fn make_head_matcher() -> < xs: Slice<u32> |- u32 > {
       '(
           xs match {
               [head, ..._] => head,
               [] => 0u32,
           }
       )
   }
   ```

   **Step-by-Step Short-Circuit Order for `[p0, p1, ...rest]`:**
   1. Evaluate subject `s` once into an internal candidate-local observation slot (not exported to user code, address never allowed to escape).
   2. Invoke `len = s.list_pattern_view_get_len()`. If `len < 2` (or `len != 2` when no `...` is present), fail immediately—neither `get_element(0)` nor `get_element(1)` runs.
   3. Invoke `e0 = s.list_pattern_view_get_element(0)` (safe because `0 < len` was just established) and match `e0` against `p0`. If `p0` fails, fail immediately—`get_element(1)` and `rest` do not run.
   4. Invoke `e1 = s.list_pattern_view_get_element(1)` (with `p0`'s bindings already visible to guards inside `p1`) and match `e1` against `p1`.
   5. Only if `p1` succeeds **and** a named `...rest` binding is present (with overridden `list_pattern_view_rest`), invoke `rest = s.list_pattern_view_rest(2)`.
   6. Evaluate any arm guard; if the guard fails, roll back tentative bindings and advance to the next arm without dropping the original subject `s`.

7. **Aggregate extracted elements (`Tuple`, structs, enums):**
   - Extracted elements may be aggregates such as `Tuple<bool, bool>` (matched as `[(a, b), (c, d)]`), scalar-only user structs and enums, or compositions such as `Tuple<Item, bool>` (matched as `[({ value: first }, flag)]`).
   - `Copy` checking is **recursive** across outer tuples, inner structs, and all enum variants: declaring `Copy` on an outer type never substitutes for missing inner `Copy` evidence, having scalar fields does not automatically confer `Copy` on a tuple, and `Copy` never duplicates `Drop` cleanup obligations. Structs containing pointer fields remain outside this path. Structural inspection uses `Tuple`'s layout view without unfolding its normal-form head.
8. **Rest patterns (`..._` and `...rest`):**
   - Supported in both compile-time and runtime list matching.
   - Lowering checks `len >= prefix_len`, extracts prefix elements in order, and invokes `list_pattern_view_rest` **only** when a named `...rest` binding is present and the implementation overrides `list_pattern_view_rest`.
   - Implementations that do not override the default rest method continue to work with wildcard `..._`, while attempting a named `...rest` produces the diagnostic `"list rest patterns require a slicing protocol"`.
   - `...rest` / `..._` must appear **at the end** of the list pattern and **at most once**.

#### Rest Pattern and Aggregate Extraction Examples

```flurry
-- Valid: Slice<T> and Vec<T> implement ListPatternView with Rest = Slice<T>
-- and StableListPatternView (no `_` needed: [], [x], [x, y, ...rest] exhaust all lengths!)
fn summarize_slice(xs: Slice<u32>) -> u32 {
    xs match {
        [] => 0u32,
        [only] => only,
        [first, second, ...rest] => first + second + rest.len().as(u32),
    }
}

-- Valid: nested aggregate elements (`Tuple<Item, bool>`) with recursive Copy checks
struct Item { value: u32 }
impl Copy for Item {}

fn inspect_nested(rows: Slice<Tuple<Item, bool>>) -> u32 {
    rows match {
        [({ value: first }, true), ..._] => first,
        _ => 0u32,
    }
}

-- Rejected 1: `...rest` not at end of list pattern
-- xs match { [...prefix, last] => last, _ => 0u32 }

-- Rejected 2: multiple rest patterns in one list pattern
-- xs match { [a, ...r1, ...r2] => a, _ => 0u32 }

-- Rejected 3: named `...rest` on a ListPatternView impl that did not override `list_pattern_view_rest`
-- triggers diagnostic: "list rest patterns require a slicing protocol"
-- (Using wildcard `[a, ..._]` on that same type remains valid.)
```

#### Summary Comparison: Runtime `ListPatternView` vs. Compile-Time `ComptimeListPatternView`

| Property | Runtime (`builtin.ListPatternView`) | Comptime (`meta.ComptimeListPatternView`) |
|----------|-------------------------------------|-------------------------------------------|
| Trait kind | `trait` (runtime) | `pure comptime trait` (in `meta.prelude`) |
| Driver / Sysroot key | `Protocols.list_pattern` / `list-pattern-protocol` | `Protocols.comptime_list_pattern` / `comptime-list-pattern-protocol` |
| CLI flag | `--list-pattern-protocol` | `--comptime-list-pattern-protocol` |
| Stability marker | `builtin.StableListPatternView` (`unsafe trait`, `--stable-list-pattern-protocol`) | Inherently `Comptime` tier (pure & deterministic) |
| Receiver on methods | `*self` (borrowed pointer) | `self` (compile-time value reference; no pointers) |
| Length / index type | `usize` (or unified unsigned integer type on override) | `usize` (or `Integer` on custom `ComptimeListView`) |
| `get_element` safety | `unsafe fn` (precondition `index < len`) | Safe `comptime fn` |
| Element `Copy` requirement | Required for extracted runtime elements | Not required (value-ref snapshot in `U₁`) |
| Selected inside `'(...)` | **Runtime protocol** (never turned into comptime call) | N/A |
| Standard sysroot impls | `Slice<T>`, `Vec<T, .A, .allocator>` (`T :- Copy`) | `meta.List<T>` (via `meta.to_usize`/`meta.from_usize`) |

---

### Custom View Purity/Stability Classification and `pattern_automata` Single-Observation DAG Lowering

`fcu_elab` integrates all **six custom pattern view families**—`ListPatternView` / `ListPatternViewEndless`, `case` custom views, `RangePatternView`, `ConcatPatternView`, `StructPatternView`, and `MapPatternView`—into purity/stability tier analysis and `pattern_automata` decision-DAG compilation, while upholding a strict impure fallback boundary.

#### 1. Three Tiers Eligible for Single-Observation, Lazy Caching, and Decision-DAG Compilation

| Tier | Qualification Criteria |
|------|------------------------|
| **`Comptime`** | Compile-time pattern matching via a compile-time view protocol (such as `meta.ComptimeListPatternView`, including `meta.List<T>`). |
| **`PureMethods`** | Every view method actually invoked during matching satisfies compiler-verified purity **`PurityTier >= P3`** (enforced by `fcu_verify`; forged purity annotations trigger diagnostic **`E7501`**):<br>• Methods observing `*self` read-only may carry `^attrs.purity.p3` (`ArgMemRead` only—no writes, global state mutations, I/O, or algebraic effects).<br>• By-value `self` methods with no pointer dereferences may be declared `pure fn` / `pure case` (`P4` / `P5`). |
| **`StableProtocol`** | Runtime types implementing the corresponding `Stable*PatternView` marker trait (`StableListPatternView`, `StableListPatternViewEndless`, `StableRangePatternView`, `StableConcatPatternView`, `StableMapPatternView`, `StableStructPatternView`—including `Slice<T>`, `Array<T, N>`, `Vec<T>`, `HashMap`, `str`, and user-certified stable views), certifying observation stability even when internal operations use `unsafe` pointers. |

#### 2. Impure (Tainted) Custom Views

If a custom view neither implements its corresponding `Stable*PatternView` marker nor achieves `PurityTier >= P3` across all required methods, that observation site is marked **impure (tainted)**:

- Excluded from single-observation caching and deduplication.
- Modeled in `pattern_automata` as a unique non-exhaustive branch to enforce a `_` fallback arm (missing `_` triggers **`E2301`**).
- Preserves sequential per-arm re-evaluation semantics.
- If a single match path mixes a stable view with an impure view, the compiler conservatively refuses single-observation specialization at that site.

#### Side-by-Side Comparison: Stable/Pure View vs. Impure View

Consider two list views with identical surface patterns:

```flurry
-- 1. Stable view (Slice<u32> implements StableListPatternView):
--    - Single `get_len()` call cached across all arms via `CompactViewCall`
--    - Proved exhaustive WITHOUT `_` via `LenInterval` ({0}, {1}, [2, +inf))
fn stable_dispatch(xs: Slice<u32>) -> u32 {
    xs match {
        [] => 0u32,
        [a] => a,
        [a, b, ..._] => a + b,
    }
}

-- 2. Impure view (CustomVolatileList implements ListPatternView, NOT StableListPatternView,
--    and its `get_len` has PurityTier < P3):
--    - No `CompactViewCall` caching: each arm re-invokes `get_len()` and `get_element()`
--    - Omitting `_` triggers `E2301` because an impure view's length could change between arms
fn impure_dispatch(xs: CustomVolatileList) -> u32 {
    xs match {
        [] => 0u32,
        [a] => a,
        [a, b, ..._] => a + b,
        _ => 999u32, -- required for impure view!
    }
}
```

And if a view method is annotated with `^attrs.purity.p3` while actually mutating state or performing an algebraic effect, `fcu_verify` rejects the forged annotation with **`E7501`**:

```flurry
-- Rejected with E7501: forged P3 purity annotation on a mutating view method
-- struct BadView { counter: *u32 }
-- impl ListPatternView for BadView {
--     assoc Element: Type = u32;
--     ^attrs.purity.p3
--     fn list_pattern_view_get_len(*self) -> usize {
--         self.counter.*.* += 1u32; -- E7501: violates P3 ArgMemRead-only contract!
--         1usize
--     }
--     unsafe fn list_pattern_view_get_element(*self, comptime index: usize) -> u32 { 0u32 }
-- }
```

#### 3. Cross-Element Exhaustiveness, Counterexample Witnesses, and `CompactMatchPlan`

For stable list views, the compiler proves joint exhaustiveness **without requiring `_`** by combining `LenInterval` reasoning with nested `Tuple`, `Optional`, `ErrorRow`, `Enum`, and `Bool` constructors—for example:
- `[]`, `[x]`, `[x, y, ...rest]`
- `(bool, meta.List<bool>)`
- `?meta.List<T>`

```flurry
-- Exhaustive WITHOUT `_`: `LenInterval` + `bool` proves full coverage jointly
comptime fn classify_pair(input: Tuple<bool, meta.List<bool>>) -> u8 {
    input match {
        (true, []) => 1u8,
        (true, [true, ..._]) => 2u8,
        (true, [false, ..._]) => 3u8,
        (false, []) => 4u8,
        (false, [_, ..._]) => 5u8,
    }
}

-- Exhaustive WITHOUT `_`: Optional `?meta.List<T>` combined with list length intervals
comptime fn classify_opt_list(input: ?meta.List<T>) -> u8 where T {
    input match {
        null => 0u8,
        []? => 1u8,
        [_, ..._]? => 2u8,
    }
}
```

If an arm is omitted from a structurally exact `match`, the analyzer synthesizes concrete Flurry-syntax counterexample witnesses in `E2301`:

| Missing Coverage Scenario | Synthesized Counterexample Witness |
|---------------------------|------------------------------------|
| List match covers `[]` and `[x, y, ..._]` on `Slice<u32>` | `missing pattern(s): [0]` |
| List match covers `[]`, `[true, ..._]` on `meta.List<bool>` | `missing pattern(s): [false]` |
| Tuple-list match omits `(false, [])` arm above | `missing pattern(s): (false, [])` |
| Impure custom view omits `_` fallback | `E2301` requiring `_` (impure view modeled as non-exhaustive unique branch) |

Diagnostics and IR artifacts:
- **Redundant arms:** Unreachable dead arms are recorded in metadata as `unreachable_arms`.
- **`CompactMatchPlan` pipeline delivery:** The compiled `CompactMatchPlan`—containing the decision DAG, `MatchPlanFlags` (including `MatchPlanFlags::STRUCTURAL_EXACT`), the `CompactViewCall` pre-evaluated view-call table, `unreachable_arms`, and a deterministic Lisp S-expression `Display` representation for inspection and regression testing—is serialized with function-level `BodyIr` and `.flimg` incremental caches and delivered directly to `fcu_iir` (`IirUnit`).

```text
fcu_elab (pattern checking + purity/stability classification + pattern_automata)
   │
   ├─► Exhaustiveness proof (`LenInterval` + constructors) ─► E2301 witnesses / unreachable_arms
   ├─► Purity verification (`fcu_verify`) ──────────────────► E7501 on forged P3+ annotations
   └─► CompactMatchPlan (DAG + CompactViewCall + flags)
          │
          ▼  (persisted inside function-level BodyIr & .flimg cache)
fcu_iir (IirUnit -> LLVM IR)
   ├─► If MatchPlanFlags::STRUCTURAL_EXACT & Drop/type/binding checks pass:
   │       Direct DAG lowering (Switch / Bind / GuardCheck / shared Leaf / Fail
   │       + per-match zero-initialized CompactViewCall lazy cache slots)
   └─► Otherwise (any form in the fallback table below):
           Lossless fallback to sequential transactional `emit_pattern_match`
```

#### 4. `fcu_iir` LLVM Backend Direct DAG Lowering

When `CompactMatchPlan` carries `MatchPlanFlags::STRUCTURAL_EXACT` and passes structural, type, `Drop`-safety, and binding-path coverage validation, `fcu_iir` lowers the `pattern_automata` decision DAG directly to LLVM IR:

- **Control-flow nodes lowered directly:**
  - `Switch`:
    - `Bool`
    - `Optional` (both `OptionCase` niche and tagged layouts)
    - `Error` (both compact-tag `switch` and open 128-bit type-id dispatch)
    - `Enum` (`ZeroSized`, `SingleVariantPayload`, `UnitTag`, `TaggedUnion`, and fixed-width discrete `pattern_enums` with point-value `switch`, coalesced adjacent-interval comparisons, and same-mask grouped `switch`, including checked `PatternEnum.try_from` construction)
    - `Int` (point-value `switch` and range comparisons)
    - `Char` (point-value `switch` and range comparisons)
    - `BitSlice` (bit-segment extraction with coalesced point-value `switch` and range comparisons)
    - `ListLen` (length point-value `switch` and range comparisons)
    - `Case` (predicate `bool` and `?T` payload presence tests)
  - `Bind`: fixed-width `pattern_enums` bit-field extraction, typed `BitVec` segment bindings, list element/slice extraction, `case` payload bindings, and virtual struct/map field extraction.
  - `GuardCheck`, `Leaf` (sharing a single `dag_arm` basic block per arm body), and `Fail`.
- **Per-`match` lazy cache slots:** Every purity/stability-verified `CompactViewCall` receives a `match`-scoped lazy cache slot whose validity flag is **zeroed on every entry to the `match`** (preventing stale observations across loop iterations), guaranteeing each distinct observation at a given position runs at most once per `match` evaluation.
- **OSDC liveness and `Drop`:** Winning arm entries (after guard commitment) uphold OSDC local liveness flags and `Drop` resource contracts.

#### Complete Six-Family Custom View Protocol Reference

| View Family | Pattern Surface | Stability Marker (`unsafe trait`) | Representative Standard Types |
|-------------|-----------------|-----------------------------------|-------------------------------|
| Finite List View | `[p0, p1, ...rest]` | `StableListPatternView` | `Slice<T>`, `Array<T, N>`, `Vec<T, .A, .allocator>` (runtime); `meta.List<T>` (comptime) |
| Endless Sequence View | `[p0, p1, ...]` (no length bound) | `StableListPatternViewEndless` | Infinite stream / generator views |
| Custom `case` View | `.case_name(pat*)` | Verified `P3` (`^attrs.purity.p3`) or `pure case` (`P4`/`P5`) | User-defined `case` methods on structs/enums/impls |
| Range View | `a..b`, `a..=b`, `..=b`, `a..` | `StableRangePatternView` | Ordered numeric, `char`, and custom comparable ranges |
| Concatenation View | `p ++ q` | `StableConcatPatternView` | `str`, `BitVec`, custom sliceable sequences |
| Virtual Struct View | `{ field: pat, ... }` | `StableStructPatternView` | Encapsulated / virtual-field structs |
| Map / Keyed View | Map key-value patterns | `StableMapPatternView` | `HashMap` and custom associative maps |

*(Note: All seven stability marker traits are `unsafe trait`; implementing them via `unsafe impl` certifies observation stability across repeated arms when underlying state is unchanged.)*

#### `CompactViewCall` Lazy Cache Lifecycle Across Loop Iterations

When `fcu_iir` lowers a `match` containing purity/stability-verified `CompactViewCall`s (for example, `xs.list_pattern_view_get_len()` or `req.post_json()`), the generated LLVM IR maintains one slot `{ valid: bool, value: RetTy }` per distinct `(observation_path, view_call)` inside the `match` frame:

```text
Enter `match` (including every iteration of an enclosing `while` / `for` loop):
  1. Zero all `valid` flags in this `match`'s lazy cache slots.
     (Guarantees mutations between loop iterations NEVER read stale cached results.)
  2. Navigate the decision DAG (`Switch` / `Bind` / `GuardCheck`):
     - First time a `CompactViewCall` slot is needed:
       call view method -> store result -> set `valid = true`.
     - Subsequent arms/nodes needing the same `(observation_path, view_call)`:
       observe `valid == true` -> reuse cached `value` (0 extra calls).
     - If an unguarded arm or a guard proven `PurityTier >= P3` fails:
       cache remains valid across sibling branches.
     - If a potentially mutating guard (`< P3`) is present:
       single-observation cache does NOT span across that guard; subsequent candidates re-observe.
  3. On entering winning `Leaf` (`dag_arm` basic block, after guard passes):
     commit OSDC local liveness flags and execute shared arm body once.
```

#### `fcu_iir` Direct Decision-DAG Node Reference

| DAG Node | Supported Kinds in Direct LLVM Lowering | Emitted Control Flow / Behavior |
|----------|-----------------------------------------|---------------------------------|
| `Switch` (`Bool`) | `true` / `false` | Conditional branch |
| `Switch` (`Optional`) | `OptionCase` niche layout & tagged layout | Niche compare or tag branch |
| `Switch` (`Error`) | Compact tag & open 128-bit type-id | Integer `switch` or 128-bit type-id dispatch |
| `Switch` (`Enum`) | `ZeroSized`, `SingleVariantPayload`, `UnitTag`, `TaggedUnion`, fixed-width discrete `pattern_enums` | Tag `switch`, coalesced adjacent-interval compares, same-mask grouped `switch` (with `PatternEnum.try_from` checked construction) |
| `Switch` (`Int` / `Char`) | Point values & intervals | Point-value `switch` and range comparisons |
| `Switch` (`BitSlice`) | Fixed bit segments (`<= 128` bits) | Bit-segment extraction + coalesced point-value `switch` / range comparisons |
| `Switch` (`ListLen`) | `LenInterval` point values & bounds | Length `switch` and interval comparisons |
| `Switch` (`Case`) | Predicate `bool` & `?T` presence | Branch on `bool` result or `?T` discriminant |
| `Bind` | Fixed-width `pattern_enums` bit fields, typed `BitVec` segments, list elements/slices, `case` payloads, virtual struct/map fields | Direct extraction into arm-local SSA/stack slots |
| `GuardCheck` | Verified guard predicate | Branch to `Leaf` on `true`, continuation/fail edge on `false` |
| `Leaf` | Winning arm body | Single shared `dag_arm` basic block per source arm (prevents code duplication) |
| `Fail` | Unmatched path | Unreachable (when `STRUCTURAL_EXACT` proved exhaustive) or fallthrough |

#### 5. Lossless Fallback to Sequential Transactional Lowering (`emit_pattern_match`)

Forms not yet routed through the direct DAG lowering path fall back **automatically and losslessly** to sequential transactional `emit_pattern_match` lowering, preserving exact source semantics:

| Fallback Category | Why It Routes to `emit_pattern_match` | Observable Semantic Impact |
|-------------------|---------------------------------------|----------------------------|
| Impure custom views | Side effects / non-idempotence disallow caching & DAG merging | Re-evaluates per arm in source order; requires `_` (`E2301`) |
| Cached custom views returning `Drop` types | Cached slot ownership/cleanup requires full transactional drop tracking | Exact per-candidate cleanup preserved |
| `.dst` cross-element variable-width `pattern_enums` | Variable-length multi-element bitstreams need sequential/DST cursor decoding | Matches logical cross-element layout identically |
| `BitVec` patterns `> 128` bits or with `<expr>` segments | Exceeds native 128-bit scalar bit-slice fast path or needs computed slice | Exact arbitrary-width semantics preserved |
| `packed.bit` bit-packed structs | Sub-byte field alignment requires bit-level field extraction | Exact packed-struct reading preserved |
| Pointer auto-deref and `by_ref` / `ref` bindings | Requires place-address preservation & reachability propagation | Exact borrowed place semantics preserved |
| Wildcard `_` cleanup after partial moves (`wild_drop`) | Residual partial-move cleanup needs transactional drop elaboration | No double-drop or leak |
| Multi-error-row wildcard error sub-union covariance | Re-packages remaining unhandled error variants into a narrowed error row | Exact error-row covariance preserved |
| `not`, `and ... is` (`Then`), inner `Guard`, `Remap` | Require candidate rollback, sequential dependencies, and simultaneous renaming | Exact rollback & simultaneous-rename semantics preserved |
| Floating-point, string, and `Type` constant patterns | Require IEEE 754 NaN/signed-zero, UTF-8, or compile-time type comparison | Exact domain equality/ordering semantics preserved |

```flurry
-- Example of multi-error-row error handling (handled via lossless fallback when wildcard
-- re-packages remaining error variants into a narrowed error row):
enum NetErr { Timeout, Reset }
enum ParseErr { BadSyntax }

fn handle_parse_only(res: ![NetErr, ParseErr] u32) -> !NetErr u32 {
    res match {
        value! => value,
        error ParseErr.BadSyntax => 0u32,
        error other => error other, -- narrows remaining error row cleanly to !NetErr
    }
}
```

Any execution result obtained without passing resource checking is **never** treated as an executable commitment.

---

## Diagnostic Quick Reference

| Diagnostic / Condition | Trigger | Resolution |
|------------------------|---------|------------|
| **`E2301`** | Non-exhaustive multi-arm `match` / `if ... is do` (including impure custom views without `_`, or float ranges missing `NaN`) | Cover the reported Flurry counterexample witness(es) (e.g., `missing pattern(s): [0]`, `(false, [])`) or add a `_` arm |
| **`E7501`** | Forged purity annotation (e.g., `^attrs.purity.p3` on a view method that mutates state or performs effects) | Remove the invalid annotation or eliminate the side effect so `fcu_verify` certifies `PurityTier >= P3` |
| **`"list rest patterns require a slicing protocol"`** | Named `...rest` used on a `ListPatternView` implementation that did not override `list_pattern_view_rest` | Override `assoc Rest` and `list_pattern_view_rest`, or switch to wildcard `..._` |
| **Non-diverging `let ... else` / `var ... else`** | The `else` block of a refutable binding can complete normally | End the `else` block with `return`, `break`, `continue`, or a `never`-typed expression |
| **DR-0020 struct destructuring error** | Owned by-value destructuring omits a private field, or uses `...` / silent omission on a `Linear` struct | Match via `as whole` / `*S` for pure observation, or explicitly bind all visible fields (all fields for `Linear`) |
| **Incompatible `or` bindings** | Two branches of `p1 or p2` export different binding names or incompatible types | Align binding names and types across all `or` alternatives |
| **Field guard ordering error** | Struct field guard references a later-declared field written earlier in source (e.g., `{ second: b, first: (a if b) }`) | Move the guard onto the later-declared field or into an outer arm guard |
| **`unreachable_arms` metadata** | An arm is completely shadowed by earlier exhaustive patterns | Remove or reorder the redundant arm |

---

## Interactions with Adjacent Subsystems

Pattern matching sits at the center of Flurry's type, staging, resource, and synthesis pipelines. Keep the following cross-chapter contracts in mind when combining patterns with other language features:

### 1. Compile-Time `inline` Pattern Matching

Prefix `if expr is do { case_arm* }` accepts the `inline` modifier (`inline if expr is do { ... }`) to select a branch statically at compile time when the scrutinee is known in `U₁`. Unlike runtime `match`, arms of an `inline` match are evaluated statically and may produce values of different types depending on the selected compile-time branch. See [Comptime Blocks and `inline` Control Flow](../../comptime/inlining-comptime-code.md).

### 2. CMTT Contextual Quoted Patterns and Quoted Arms

In Contextual Modal Type Theory (CMTT), patterns and match arms are first-class typed code values parameterized by their input context and the bindings they export upon success (`< S -| x: T >`). As noted in [Operators and Suffix Protocols](../../basics/operators.md), the `-|` turnstile inside `< S -| ... >` is parsed as a CMTT context separator rather than saturating subtraction. When a quoted runtime pattern contains a list pattern `[p0, p1]`, it resolves against the **runtime** `builtin.ListPatternView` protocol rather than `meta.ComptimeListPatternView`. See [Patterns and Quoted Arms](../../cmtt/patterns-and-arms.md).

### 3. Program Synthesis and Matching Automata

Ordered multi-arm matches over `BitVec` slices, fixed-width discrete `pattern_enums`, and stable sequences feed directly into Flurry's matching-automata synthesis pass, which derives first-event, finite-window, and block-scan automata while strictly separating mechanical decision-DAG optimization from verified posterior superoptimization. See [Matching Automata and BitVector Synthesis](../../program-synthesis/matching-automata.md) and [BitVec Algebra and Program Synthesis](../../program-synthesis/bitvec-algebra.md).

### 4. Drop Elaboration, Temporaries, and Move Tracking

Every binding introduced by a pattern (including `let`, `var`, `match`, `if ... is ... do`, `while ... is ... do`, and `for`) participates in Flurry's affine ownership (`Once`) and reverse-order cleanup rules:
- Wildcard `_` discards matched values according to [Temporaries and Discards](../../resource-management/temporaries.md).
- Partial moves out of structs, tuples, and enum variants track per-slot initialization states and emit tag-selected residual cleanup plans according to [Moves and Initialization](../../resource-management/moves-and-initialization.md) and [Drop Elaboration](../../resource-management/drop-elaboration.md).
- `or`-pattern arms record the winning candidate's acquisition order so reverse-order drops respect memory dependencies across every reachable path.

### 5. Exhaustiveness vs. Propositional Type Constraints (PTC)

Pattern exhaustiveness analysis (intervals, IEEE 754 `NaN` classes, open `Symbol` classes, `BitVec` bit-region decomposition, `LenInterval` stable lists, and error rows) runs as a dedicated, bounded static coverage solver—it neither executes user functions nor delegates arbitrary guard expressions to PTC. Once a pattern arm is selected, however, the matched shape feeds **occurrence typing** facts into PTC to refine downstream types inside the arm body. See [Occurrence Typing](../../type/propositional-constraints/occurrence-typing.md).

---

## Summary Table of Pattern Syntax Quick Reference

| Category | Representative Syntax | Key Rule |
|----------|-----------------------|----------|
| Wildcard / binding | `_`, `x`, `p as whole` | `_` discards without binding; `as whole` binds entire matched value |
| Literals & symbols | `42`, `-3`, `-3.5`, `'a'`, `"hi"`, `true`, `.ok` | Unary `-` applies only to numeric literals; `.id` resolves enum context before `Symbol` |
| Ranges | `0..10`, `0..=10`, `..10`, `10..`, `0.0..1.0` | Float ranges use ordered comparisons (`NaN` fails); wrap in `(...)` before `as`/`or` |
| Tuples & unit | `()`, `(p,)`, `(p, q)` | `(p)` is grouping only, not a 1-tuple |
| Structs & records | `{ a, b: pat }`, `.variant { x, y }` | Declaration order execution; DR-0020 visibility & `Linear` rules apply |
| Enums & `case` | `.quit`, `.pair(a, b)`, `.adult(name, age)` | Custom `case` returns `?Tuple<...>` (`null` = mismatch) |
| Lists | `[]`, `[a, b]`, `[a, ..._]`, `[a, ...rest]` | Uses `ListPatternView` / `ComptimeListPatternView`; single trailing rest |
| Dual wrappers | `p?`, `p!`, `error e` | Dual to `?`, `!`, `error`; `*!E T` borrows `*T` / `*E` in place (1 ptr layer) |
| BitVectors | `0b101 (f: BitVec<2>) (k: BitVec<3>)` | `BitVec` scrutinee only (or enum with `base_type`); MSB-to-LSB width sum |
| Combinators | `p or q`, `not p`, `p if cond`, `p and e is q` | Simultaneous rename in `or`; outer guard after `or` never backtracks |
