# Combinator Algebra and Stream Fusion Synthesis

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/program-synthesis/combinator-algebra.md)

## Overview

Iteration and data-processing pipelines are naturally expressed as chains of composable stream combinators—applying sequences of `map`, `filter`, `filter_map`, `take`, `skip`, and `flat_map` to a data source before consuming the result with `fold` or `collect`. If each stage were materialized naively as an intermediate collection or a heap-allocated state machine, pipelines would suffer redundant heap allocations, extra copy traffic, and degraded cache locality.

**The goal of combinator fusion (deforestation) is to reduce multi-stage combinator pipelines into semantically equivalent, single-pass execution plans with zero intermediate allocations—while strictly preserving element order, observable side-effect traces, short-circuit timing, and `Once`/`Drop` resource conservation. Whenever equivalence cannot be proved or the search budget is exhausted, the compiler unconditionally preserves the legal baseline execution.**

This specification defines Flurry's two orthogonal language mechanisms for fusion, the structured stream combinator IR, verified fusion rewrite laws (`CF-R1` through `CF-R6`), resource-cleanup invariants, and the `Unknown` fallback boundary. It builds directly on [Runtime Purity](../resource-management/runtime-purity.md), [Direct Passing for Algebraic Effects](../algebraic-effect-and-delimited-continuation/direct-passing.md), [Drop Elaboration](../resource-management/drop-elaboration.md), and [CMTT Patterns and Arm Composition](../cmtt/patterns-and-arms.md).

---

## Two Orthogonal Fusion Mechanisms in Flurry

Rather than introducing a special-purpose stream-subtyping hierarchy or hard-coded iterator magic in the type system, Flurry achieves zero-overhead combinator fusion through two orthogonal, general-purpose language mechanisms:

1. **Mechanism A: `inline fn` + Push-Based One-Shot Algebraic Effect `#emit_item<T>`**
   - Built on `#emit_item<Item>` from `builtin.protocols.iterator` combined with `inline fn` direct passing: an upstream producer pushes items one by one via `emit_item<T>(val)#`, and each downstream stage intercepts them in the same stack frame via `expr# { emit_item<T>(x) => ... }`.
   - Because the effect handler is guaranteed one-shot and statically known at the inline site, inlining and fusion flatten the entire multi-stage pipeline into a single tight loop with local scalar/register state—requiring **no intermediate `Vec`**, **no heap-allocated closure environments**, and **no dynamic vtable dispatch**.
2. **Mechanism B: CMTT Paired Pattern and Expression Combinators (`meta.patterns` + `meta.code`)**
   - Combines contextual pattern code `< T -| Ψ >` with contextual expression code `< Ψ |- U >` at compile time under Flurry's single-hole composition discipline to assemble a single fused inner `match` skeleton.
   - This staged mechanism powers compile-time filter-map pipelines and Tier 2 parser combinator protocols (such as `parser_protocol`) without runtime combinator tree traversal.

| Dimension | Mechanism A (`inline fn` + `#emit_item<T>`) | Mechanism B (CMTT `meta.patterns` + `meta.code`) |
|---|---|---|
| **Primary domain** | Runtime push-stream pipelines (`map`, `filter`, `take`, `fold`, `collect`) | Compile-time staged pattern/parser combinators and fused `match` synthesis |
| **Fusion mechanism** | Direct-passing one-shot effect inlining + combinator rewrite laws | Staged code/pattern splicing into a unified residual `match` |
| **Runtime overhead** | Single stack frame, local loop registers, zero heap allocation | Zero combinator objects at runtime; residual code is plain Flurry control flow |
| **Safety boundary** | One-shot direct passing + `Once`/`Drop` reverse-order cleanup | Hygienic CMTT context typing (`Ψ`) and exhaustiveness checking |

---

## Stream Combinator IR

Within the compiler's synthesis layer (`bitvec_opt::combinator_fusion`), statically analyzable stream pipelines are represented as a structured DAG / pipeline IR (`CombinatorExpr`) covering ten canonical operators. Every `CombinatorExpr` has a deterministic Lisp-style S-expression `Display` representation for inspection, differential testing, and regression snapshots:

| Operator | Semantic Role | Stage, Pull/Push, and Resource Contract |
|---|---|---|
| `Source(id, elem_ty)` | Bounded element input source | Pipeline origin producing a deterministic element sequence $[x_0, x_1, \dots, x_{n-1}]$ of type `elem_ty`. |
| `Map(f, s)` | Element-wise transformation | Applies `f` to every element emitted by `s` and forwards `f(x)` downstream in exact source order. |
| `Filter(p, s)` | Conditional retention | Evaluates predicate `p(x)`; forwards `x` downstream iff `p(x) == true`, otherwise drops `x` and executes its full `Drop` cleanup. |
| `FilterMap(fm, s)` | Fused transform-and-filter | Evaluates `fm(x): ?Out`; forwards `y` on `y?`, skips and cleans up intermediates on `null`. |
| `Take(n, s)` | Prefix truncation | Forwards at most the first `n` elements emitted by `s`; upon reaching `n`, immediately short-circuits and terminates `s` without pulling further elements. |
| `Skip(n, s)` | Prefix discarding | Consumes and discards the first `n` elements of `s` (running full `Once`/`Drop` cleanup on every discarded item), then forwards all remaining elements verbatim. |
| `Zip(a, b)` | Lockstep pairing | Pulls pairs `(a_i, b_i)` in lockstep; terminates as soon as either stream is exhausted and cleans up any unconsumed buffered element or live stream state on the other side. |
| `FlatMap(f, s)` | Nested stream flattening | For each upstream element `x`, expands the inner stream `f(x)` and emits its elements in exact sequential order before advancing `s`. |
| `Fold(init, step, s)` | Terminal single-pass fold | Initializes an accumulator with `init`, applies `step(acc, x)` to each surviving element in order, and returns the final accumulator. |
| `Collect(s)` | Terminal materialization | Collects all surviving output elements in order into the target destination container. |

### Canonical S-Expression Format

```text
(combinator-pipeline
  (source "xs")
  (stages
    (take 8)
    (filter-map (compose-filter-map (add 1) (gt 0)))
    (fold (init 0) (op sum))))
```

Keeping the S-expression textual form canonical and deterministic allows rewrite traces, fusion certificates, and regression fixtures to be compared cleanly across compiler builds.

---

## Verified Fusion Rewrite Laws (`CF-R1` – `CF-R6`)

Every fusion rewrite applied by the synthesizer must carry an explicit proof certificate (`CombinatorJustification`). Each law strictly preserves **side-effect ordering**, **short-circuit behavior**, and **`Once`/`Drop` resource conservation**:

| Law ID | Rewrite Transformation | Formal Preconditions and Resource Boundaries |
|---|---|---|
| **CF-R1** (`map-map` fusion) | `Map(g, Map(f, s))` $\to$ `Map(g ∘ f, s)` | Always sound under one-shot push direct passing: evaluating `let t = f(x); g(t)` per element produces the exact same interleaved side-effect trace (`f(x_0), g(t_0), f(x_1), g(t_1), ...`) as the unfused push pipeline while transferring ownership of each intermediate `t` directly to `g`. |
| **CF-R2** (`filter-filter` fusion) | `Filter(q, Filter(p, s))` $\to$ `Filter(p and q, s)` | Relies strictly on short-circuit conjunction `p(x) and q(x)`: whenever `p(x)` returns `false`, `q(x)` is **never** evaluated, preserving both `q`'s observable side effects and any preconditions on `x` established by `p(x)`. |
| **CF-R3** (`map-filter` / `filter-map` fusion) | `Filter(p, Map(f, s))` $\to$ `FilterMap(x => let y = f(x); if p(y) { y? } else { null }, s)` <br> `Map(g, FilterMap(fm, s))` $\to$ `FilterMap(x => fm(x) match { y? => g(y)?, null => null }, s)` <br> `Filter(p, FilterMap(fm, s))` $\to$ `FilterMap(x => fm(x) match { y? if p(y) => y?, _ => null }, s)` | Whenever a mapped value `y = f(x)` or extracted value `y` is rejected by `p(y)` and holds `Once`/`Drop` resources, the fused `null` branch **must execute complete `Drop` destruction** on `y`—neither leaking resources nor double-dropping them. |
| **CF-R4** (`take` / `skip` fusion and commutation) | `Take(n, Map(f, s))` $\to$ `Map(f, Take(n, s))` <br> `Take(m, Take(n, s))` $\to$ `Take(min(m, n), s)` <br> `Skip(0, s)` $\to$ `s` <br> `Skip(m, Skip(n, s))` $\to$ `Skip(m + n, s)` <br> `Take(0, s)` $\to$ empty stream (only when `s` requires no observable initialization side effects) | **Critical boundary:** `Take(n, Map(f, s))` may push `Take` inside `Map` **only** because `Map` never drops elements—so the original pipeline evaluates `f` on at most the first `n` elements of `s`. By contrast, `Take(n, Filter(p, s))` must **never** be rewritten to `Filter(p, Take(n, s))`, as the two are semantically inequivalent. |
| **CF-R5** (single-pass `Fold` / `Collect` deforestation) | `Fold(init, step, stages(Source))` $\to$ `FusedLoop(Source, stages, Fold(init, step))` (and analogously for `Collect`) | Collapses arbitrary chains of `Map`, `Filter`, `FilterMap`, `Take`, `Skip`, and `FlatMap` into one single-pass state-machine loop with zero intermediate collections. `Take(n)` and `Skip(k)` maintain exact counter registers and execute an immediate `break` upon reaching the limit `n`. |
| **CF-R6** (short-circuit exit and `Once` cleanup conservation) | Downstream `#emit_item` handler exits early via `break`, `return`, `!` error propagation, or `Take(n)` saturation | On every normal and early-exit path, the upstream producer state and any skipped, filtered, or in-flight intermediate values are cleaned up in **strict reverse construction order**. Streams carrying `Once` elements forbid duplicating or consuming any element more than once. |

### Step-by-Step Walkthrough of a Fused Pipeline

Consider the pipeline `Take(8, Filter(gt_zero, Map(add_one, Source("xs"))))` consumed by `Fold(0, sum)`:

1. **Apply `CF-R3` (`map-filter`):** Combine `Filter(gt_zero, Map(add_one, ...))` into a single `FilterMap` stage that computes `let y = x + 1; if y > 0 { y? } else { null }`, eliminating intermediate emission between `map` and `filter`.
2. **Check `CF-R4` boundary:** Notice `Take(8, FilterMap(...))` sits *outside* a filtering stage. The optimizer **refuses** to push `Take(8)` past `FilterMap` because filtered-out elements must not count toward the 8-element limit.
3. **Apply `CF-R5` (`Fold` deforestation):** Fuse `Source("xs")`, `FilterMap`, `Take(8)`, and `Fold(0, sum)` into one loop maintaining `var remaining: usize = 8` and `var acc: i64 = 0`.
4. **Apply `CF-R6` (exit cleanup):** When `remaining == 0`, the loop immediately executes `break`, running reverse-order cleanup on the source cursor without pulling element `i + 1`.

### Side-Effect and Resource Trace Equivalence Table

The table below traces concrete invocation sequences and `Drop` events on input `[1, 2, 3, 4]` to illustrate why valid laws preserve exact traces while illegal commutes diverge:

| Pipeline Expression | Unfused Push Event Trace | Fused Plan Event Trace | Valid? |
|---|---|---|---|
| `Map(g, Map(f, [1, 2]))` | `f(1), g(f(1)), f(2), g(f(2))` | `f(1), g(f(1)), f(2), g(f(2))` (`CF-R1`) | Yes — identical interleaved order |
| `Filter(q, Filter(p, [1, 2]))` (`p(1)=false, p(2)=true`) | `p(1), drop(1), p(2), q(2), emit(2)` | `p(1), drop(1), p(2), q(2), emit(2)` (`CF-R2`) | Yes — `q(1)` skipped via short-circuit `and` |
| `Filter(p, Map(f, [1, 2]))` (`p(f(1))=false`) | `f(1), p(y1), drop(y1), f(2), p(y2), emit(y2)` | `f(1), p(y1), drop(y1), f(2), p(y2), emit(y2)` (`CF-R3`) | Yes — `drop(y1)` mandatory on `null` branch |
| `Take(2, Map(f, [1, 2, 3]))` | `f(1), emit, f(2), emit, break` | `f(1), emit, f(2), emit, break` (`CF-R4`) | Yes — `3` is never pulled or mapped |
| `Take(2, Filter(is_even, [1, 2, 3, 4]))` | `is_even(1), is_even(2), emit(2), is_even(3), is_even(4), emit(4), break` | Pushing `Take` inside yields only `[2]` (`is_even(1), is_even(2), emit(2), break`) | **No** — forbidden illegal rewrite |

### Prohibited Illegal Transformations (Counterexample Checklist)

The synthesizer explicitly forbids the following unsound rewrites:

1. **Never push `Take` past `Filter`:**
   - `Take(2, Filter(is_even, [1, 2, 3, 4]))` produces `[2, 4]`.
   - `Filter(is_even, Take(2, [1, 2, 3, 4]))` produces only `[2]`.
2. **Never push `Skip` past `Filter`:**
   - `Skip(1, Filter(is_even, [1, 2, 4]))` produces `[4]`.
   - `Filter(is_even, Skip(1, [1, 2, 4]))` produces `[2, 4]`.
3. **Never drop observable source initialization in `Take(0)` or reorder `Map` side effects:**
   - If constructing or opening `Source` performs an observable side effect (such as logging, acquiring a handle, or mutating shared state), `Take(0, s)` must not silently erase the source setup step.
   - Transforming a push-stream `Map(g, Map(f, s))` into two sequential batch passes (`all f`, then `all g`) would change side-effect interleaving from `[f0, g0, f1, g1]` to `[f0, f1, g0, g1]` and is strictly prohibited when `f` or `g` has observable effects.
4. **Never perform linear direct-passing fusion across unproved-purity or multi-shot effect handlers:**
   - If a handler can resume its continuation zero, two, or more times (multi-shot delimited continuation), collapsing stages into a single linear frame violates continuation capture semantics and must abort fusion.

---

## Equivalence Verification and `Unknown` Safe Fallback

Before committing any fused plan, the combinator synthesizer verifies four mandatory invariants:

1. **Output value equivalence:** The fused execution plan and the unfused reference evaluator produce element-by-element identical output sequences (for `Collect`) or identical final values (for `Fold`).
2. **Observable event trace equivalence:** The ordered log of side-effecting events triggered by every predicate, transform, and source step—recording callee identity, invocation count, and chronological order—matches event for event.
3. **Truncation and skip pull-count exactness:** `Take(n)`, `Skip(k)`, and `Zip(a, b)` execute the exact same number of upstream pulls across empty streams, out-of-range counts (`n > len`), unequal-length `Zip` inputs, and early short-circuit exits.
4. **Resource conservation:** Every `Once` item produced by the source is either transferred to the downstream consumer exactly once or destructed via `Drop` exactly once; both net leak count and double-consumption count are identically `0`.

### Safe Fallback (`CombinatorFusionOutcome::FallbackBaseline`)

Whenever any of the following conditions occurs, the synthesizer returns `CombinatorFusionOutcome::FallbackBaseline(reason)` and retains the unmodified, legal baseline execution plan:

| Fallback Reason | Triggering Condition | Preserved Baseline Guarantee |
|---|---|---|
| **Budget exhausted** | Rewrite steps or nested combinator depth exceeds `CombinatorBudget`. | Unfused pipeline executes with deterministic compile time. |
| **Non-one-shot handler** | Downstream handler captures a multi-shot continuation (`resume` invoked `!= 1` time). | Full delimited continuation cloning/resumption semantics preserved. |
| **Opaque external effect** | Stage invokes an unanalyzed external effect or FFI call outside direct-passing purity bounds. | Exact inter-stage effect ordering and barriers preserved. |
| **Unbounded `FlatMap` boundary** | Inner stream generator has unproved resource or termination boundary incompatible with frame flattening. | Inner stream lifecycle and cleanup execute per baseline protocol. |
| **Verification counterexample** | Structural proof or bounded differential checker finds an input where value, trace, pull count, or `Once` drop count diverges. | Candidate rejected with counterexample record; baseline emitted unconditionally. |

---

## Flurry Language Interface and Valid / Rejected Examples

### Valid Example: Push-Based `#emit_item` Single-Pass Fusion Stage

```flurry
use builtin.Type;
use builtin.iterator.emit_item;

pub inline fn push_filter_map(
    producer: %c1 fn() -> #emit_item<In> void,
    transform: %c2 fn(In) -> ?Out,
) -> #emit_item<Out> void
where
    In: Type,
    Out: Type,
    c1: Type.vars.Closure,
    c2: Type.vars.Closure,
{
    producer()# {
        emit_item<In>(item) => {
            transform(item) match {
                out? => emit_item<Out>(out)#,
                null => {},
            }
        },
    }
}
```

When `push_filter_map` is composed with a terminal `fold` consumer:

```flurry
pub inline fn fold_stream(
    init: Acc,
    producer: %c1 fn() -> #emit_item<T> void,
    step: %c2 fn(Acc, T) -> Acc,
) -> Acc
where
    T: Type,
    Acc: Type,
    c1: Type.vars.Closure,
    c2: Type.vars.Closure,
{
    var acc = init;
    producer()# {
        emit_item<T>(item) => {
            acc = step(acc, item);
        },
    }
    acc
}
```

After direct-passing inlining and fusion:

- The upstream `producer` loop, `transform` filter-map, and `fold_stream` accumulator update collapse into a single loop in one stack frame with zero heap allocation.
- If `item` (or any intermediate created inside `transform`) carries `Once`/`Drop` resources, the `null => {}` arm automatically executes full drop elaboration before the next iteration begins.

### Valid Example: Short-Circuit `push_take` with Exact `Once`/`Drop` Cleanup (`CF-R6`)

```flurry
use builtin.Type;
use builtin.iterator.emit_item;

pub inline fn push_take(
    limit: usize,
    producer: %c fn() -> #emit_item<T> void,
) -> #emit_item<T> void
where
    T: Type,
    c: Type.vars.Closure,
{
    if limit == 0usize {
        return;
    }
    var remaining = limit;
    producer()# {
        emit_item<T>(item) => {
            emit_item<T>(item)#;
            remaining = remaining - 1usize;
            if remaining == 0usize {
                -- Early exit unwinds the upstream producer frame in reverse
                -- construction order without pulling any further elements.
                return;
            }
        },
    }
}
```

When `remaining` hits `0usize`, `return` aborts the one-shot handler immediately: the already-forwarded `item` has been transferred cleanly downstream, any live local handles inside `producer` are destructed in reverse construction order, and element `limit + 1` is never pulled.

### Valid Example: Mechanism B — Staged CMTT Pattern-Expression Arm Fusion

In Mechanism B, a compile-time combinator pairs a contextual pattern `< In -| x: Mid >` with a contextual expression `< x: Mid |- Out >` to synthesize a single residual `match` arm with zero runtime combinator wrappers:

```flurry
use meta.code;
use meta.patterns;

-- Conceptually splices a pattern stage `< In -| x: Mid >` and a pure mapping
-- expression `< x: Mid |- Out >` into a single staged matcher at compile time.
pub pure comptime fn fuse_match_stage(
    pat: < In -| x: Mid >,
    body: < x: Mid |- Out >,
) -> < scrutinee: In |- ?Out >
where
    In: Type,
    Mid: Type,
    Out: Type,
{
    '(scrutinee match {
        ~<pat> => ~<body>,
        _ => null,
    })
}
```

Because `fuse_match_stage` operates entirely at compile time using typed CMTT quotation `'(...)` and splices `~<...>`, the generated runtime code contains only a flat `match` expression—no heap closures, no trait objects, and no intermediate combinator structs.

### Rejected Example 1: Violating the `Once` Single-Consumption Contract

```flurry
use std.string.String;

fn bad_double_emit(
    producer: %c fn() -> #emit_item<String> void,
) -> #emit_item<String> void
where
    c: Type.vars.Closure,
{
    producer()# {
        emit_item<String>(owned) => {
            emit_item<String>(owned)#;
            -- Compile error: `owned` obeys the affine `Once` contract
            -- and cannot be consumed a second time after moving out.
            emit_item<String>(owned)#;
        },
    }
}
```

Because `String` is affine (`Once`) rather than `Copy`, forwarding `owned` to `emit_item<String>(owned)#` moves it out on the first line; the second emission is statically rejected at compile time.

### Rejected Example 2: Unsound Fusion Across a Multi-Shot Effect Boundary

If a pipeline stage invokes a non-inline, multi-shot effect capable of resuming its continuation multiple times, the compiler does **not** reject valid Flurry source code—instead, the fusion pass rejects the **fusion candidate** and returns `FallbackBaseline`, preserving the exact multi-shot continuation semantics without corrupting `Once` linearity or handler state.
