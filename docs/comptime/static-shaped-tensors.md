# Case Study: Statically Shaped Tensor Addition

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/comptime/static-shaped-tensors.md)

## Overview

Statically shaped tensor addition illustrates how Flurry's compile-time pillars—type-level computation, executable Propositional Type Constraints (PTC), `ordinary` normalization, and staged runtime code generation—work together in a single, realistic systems and numerical computing problem.

When adding a matrix and a vector (or a matrix and a scalar), the **result shape** and **broadcasting strategy** depend solely on compile-time dimensions, never on the floating-point values stored inside the buffers. Flurry lets the compiler:

1. Verify broadcasting compatibility and compute the resulting tensor shape entirely at compile time.
2. Check generic tensor operations during `ordinary` normalization using PTC contracts before concrete dimensions are known.
3. Emit specialized runtime loops and projections that execute element-wise arithmetic directly—without allocating temporary broadcast copies or checking shapes dynamically at runtime.

---

## Syntax

This chapter uses a pedagogical `Tensor` interface where `random()` constructs a tensor of the given shape with arbitrary data and `zeros()` constructs a zero-initialized tensor. Their backing storage and random source do not affect the stage analysis below.

```text
tensor_type -> Tensor<expr*>
             | Tensor<expr, .dims = expr>
addition    -> expr + expr
```

Type application, ordinary calls, `+` addition, and `test` blocks reuse the [Global Grammar](../grammar/syntax). Algorithmic descriptions later in this chapter use mathematical pseudocode rather than introducing new Flurry syntax or standard library functions.

---

## Normative Design and Semantics

### Domain of Shapes and Rank-0 Equivalence

Throughout this chapter, a **shape** is a finite list of positive integers (written in mathematical notation as $[d_0, d_1, \dots, d_{r-1}]$ outside Flurry code blocks):

- **Rank:** The length $r$ of the shape list is the tensor's rank.
- **Rank-0 scalar equivalence:** The empty shape list $[]$ represents rank `0`. For any element type `T`, a rank-0 tensor `Tensor<T>` is **type-equal to `T`**.
  - **Stage distinction:** Rank-0 type equivalence is purely a *type relationship*. A rank-0 value (a scalar `f64`) can still be produced only at `runtime`; having rank `0` never converts a runtime scalar into a `comptime` constant.

### Element Contract and Broadcasting Rules

Tensor addition requires the element type `T` to support addition producing `T` (`T + T -> T`). Given two input shapes $A$ and $B$, Flurry aligns their dimensions **from right to left** (trailing dimension to leading dimension):

| Dimension Pairing (Right-to-Left) | Broadcasting Rule | Storage Implication |
|---|---|---|
| $d_A = d_B$ | Pair dimensions directly; result dimension is $d_A$. | Standard element-wise traversal along this axis. |
| $d_A = 1$ (or $d_B = 1$) | Reuse the length-1 operand's single slice across the other operand's extent; result dimension is the larger extent. | Index `0` is reused along that axis; **no physical expansion or buffer copy**. |
| One side has no remaining leading dimension | Hold the shorter-rank operand intact at this outer axis; result dimension comes from the higher-rank operand. | Virtual leading padding only; **no extra storage inserted**. |
| $d_A \neq d_B$ and neither is `1` | **Incompatible shapes.** | Compile-time shape check fails immediately. |

Crucially, the **result type always carries the broadcast shape**—never fixed to the left-hand operand's shape:

- $[128, 128] + [128, 128] \Rightarrow [128, 128]$
- $[128, 128] + [] \Rightarrow [128, 128]$
- $[128] + [128, 128] \Rightarrow [128, 128]$ (the right-hand operand has higher rank, so the result has shape $[128, 128]$)
- $[128, 64] + [32] \Rightarrow$ **compile error** (trailing dimensions `64` and `32` are unequal and neither is `1`)

### Separating Predicates from Shape Construction (`broadcastable` vs. `broadcast_shape`)

Two distinct compile-time functions model broadcasting cleanly in PTC:

1. **`broadcastable(A, B)`:** An executable `comptime predicate` asserting whether shapes $A$ and $B$ satisfy the right-to-left pairing rules.
2. **`broadcast_shape(A, B)`:** A compile-time function computing the concrete output shape list $S$, requiring `broadcastable(A, B)` as its precondition and guaranteeing structural postconditions (output rank, tail compatibility, etc.) via `ensures`.

When shapes are still symbolic (inside a generic function or an open `impl`), `ordinary` normalization relies on the contracts of `broadcastable` and `broadcast_shape` to validate recursive calls and slice writes—without already knowing the numerical size of every dimension. Any computation that genuinely needs concrete numeric extents waits cleanly for `instantiation`.

```flurry
-- Illustrative contract showing how a PTC predicate inspects shapes
-- right-to-left using compile-time `meta.List<usize>` values:
comptime predicate broadcastable(a: meta.List<usize>, b: meta.List<usize>) {
    let ra = a.len();
    let rb = b.len();
    let r = if ra > rb { ra } else { rb };
    var ok = true;
    var offset: usize = 1usize;
    while offset <= r {
        let x = if offset <= ra { a[ra - offset] } else { 1usize };
        let y = if offset <= rb { b[rb - offset] } else { 1usize };
        if not (x == y or x == 1usize or y == 1usize) {
            ok = false;
        }
        offset = offset + 1usize;
    }
    ok
}

pure comptime fn broadcast_shape(
    a: meta.List<usize>,
    b: meta.List<usize>
) -> s: meta.List<usize>
where
    requires broadcastable(a, b),
    ensures s.len() == (if a.len() > b.len() { a.len() } else { b.len() })
{
    -- Computes the concrete right-to-left broadcast shape list `s`.
    compute_broadcast_dims(a, b)
}
```

#### Shape Pairing Walkthrough Across Multi-Rank Cases

| Left Shape $A$ | Right Shape $B$ | Aligned Pairs (Left-to-Right) | `broadcastable(A, B)` | Result Shape $S$ |
|---|---|---|---|---|
| $[128, 128]$ | $[128, 128]$ | $(128, 128), (128, 128)$ | `true` | $[128, 128]$ |
| $[128, 128]$ | $[]$ | $(128, 1), (128, 1)$ | `true` | $[128, 128]$ |
| $[128]$ | $[128, 128]$ | $(1, 128), (128, 128)$ | `true` | $[128, 128]$ |
| $[4, 1, 64]$ | $[8, 64]$ | $(4, 1), (1, 8), (64, 64)$ | `true` | $[4, 8, 64]$ |
| $[128, 64]$ | $[32]$ | $(128, 1), (64, 32)$ | `false` | Compile error |
| $[2, 3]$ | $[3, 2]$ | $(2, 3), (3, 2)$ | `false` | Compile error |

Notice row 3 ($[128] + [128, 128]$) and row 4 ($[4, 1, 64] + [8, 64]$): broadcasting is symmetric across both operands, and singleton dimensions (`1`) can expand on *either* side independently at different axes.

### Check Placement and Diagnostic Quality (`where` vs. `assumes`)

Library authors face a deliberate design choice in where to place preconditions on an `Add` implementation for `Tensor`:

- **Element addability belongs in the `impl` applicability clause (`where`):** Whether `T` supports `+` determines whether the `Add` implementation applies at all.
- **Shape compatibility may be checked inside the selected `impl` via PTC `assumes broadcastable(A, B);`:** Placing shape checking in `assumes` produces a markedly clearer diagnostic boundary:
  - If `broadcastable(A, B)` were solely an `impl` selection constraint, adding incompatible tensors would report a generic "no matching `Add` implementation found".
  - Checking `assumes broadcastable(A, B);` inside the chosen `impl` means trait resolution selects tensor addition cleanly, and instantiation executes `broadcastable(A, B)` directly, diagnosing the exact incompatible shapes at the triggering call site.
- **Strict compile-time failure:** Incompatible shapes always fail at compile time; an invalid pair of tensors is never passed through to runtime addition.

| Check Placement Strategy | Trait Selection Outcome on Incompatible Shapes | Diagnostic Experience |
|---|---|---|
| `requires broadcastable(A, B)` in `impl ... where` | `Add` implementation becomes inapplicable | Generic "no `Add` impl for `Tensor<f64, 128, 64>` and `Tensor<f64, 32>`" |
| `assumes broadcastable(A, B);` inside `impl` body | `Add` implementation is selected cleanly | Specific PTC `assumes` failure pointing to `broadcastable([128, 64], [32])` and call site |

### Division of Labor Across Compilation Phases and Execution Stages

| Responsibility | Compilation Process / Execution Stage | Required Inputs |
|---|---|---|
| Legality check of generic tensor addition body | `normalization` (`ordinary`) | Element trait bounds + PTC contracts of shape & projection ops |
| Broadcasting compatibility check & result shape computation | `comptime` (upon shape instantiation) | Concrete shapes $A$ and $B$ |
| Virtual padding counts, projection branch selection, recursion depth | `comptime` (upon shape instantiation) | Concrete shapes $A$, $B$, and $S$ |
| Element fetching, floating-point addition, writing result buffer | `runtime` | Actual runtime tensor buffers / scalar values |

Specializing by static shape does **not** force the compiler to unroll ordinary runtime loops over large extents (such as `0..128`), nor does it mandate inlining every recursive helper call. Only explicitly `inline` constructs carry mandatory unrolling obligations.

---

## Common Examples

### Same-Shape Matrix Addition

```flurry
test same_shape_add {
    let xs = Tensor<f64, 128, 128>.random();
    let ys = Tensor<f64, 128, 128>.random();
    let zs = xs + ys;
}
```

Both operands share shape $[128, 128]$. Each dimension pairs directly, yielding `zs: Tensor<f64, 128, 128>`.

### Scalar Broadcasting

```flurry
test scalar_broadcast_add {
    let zeros = Tensor<f64, 128, 128>.zeros();
    let ones = zeros + 1.0;
}
```

The scalar `1.0` participates as rank-0 shape $[]$. While descending through rows and columns of `zeros`, the scalar operand stays untouched—no temporary $128 \times 128$ buffer of `1.0`s is ever allocated—and each element receives `+ 1.0` directly at the rank-0 base case.

### Vector Broadcasting Against a Matrix

```flurry
test vector_broadcast_add {
    let matrix = Tensor<f64, 128, 128>.random();
    let vec = Tensor<f64, 128>.random();
    let matrix_e = matrix + vec;
}
```

`vec` lacks the leading outer dimension. While iterating over the `128` rows of `matrix`, `vec` remains whole (`pad_b = 1 > 0`). Once recursion enters a row (`[128]` vs. `[128]`), both operands descend together element by element.

### Rank-0 Type Equivalence vs. Runtime Value Stage

Because rank-0 `Tensor<f64>` is type-equal to `f64`, functions accepting `f64` interoperate directly with rank-0 tensors without changing execution stage:

```flurry
fn add_runtime_scalar(matrix: Tensor<f64, 128, 128>, bias: f64) -> Tensor<f64, 128, 128> {
    -- `bias` is a runtime `f64` (rank-0 `Tensor<f64>`).
    -- Shape broadcasting resolves `[128, 128] + [] -> [128, 128]` at compile time,
    -- while `bias`'s actual floating-point bits remain purely runtime data.
    matrix + bias
}
```

### Asymmetric Operand Order (`[128] + [128, 128]`)

The output shape is always the broadcast of both inputs rather than the left operand's shape:

```flurry
test rhs_higher_rank {
    let vec = Tensor<f64, 128>.random();
    let matrix = Tensor<f64, 128, 128>.random();
    -- Left shape [128] receives virtual leading padding `pad_a = 1`,
    -- yielding output type `Tensor<f64, 128, 128>`.
    let combined: Tensor<f64, 128, 128> = vec + matrix;
}
```

If an implementation naively fixed its return type to the left operand's shape, `vec + matrix` would either be rejected spuriously or mis-typed as `Tensor<f64, 128>`. Computing `broadcast_shape(A, B)` cleanly handles both operand orders symmetrically.

### Trace of First-Level Recursive Specialization

| Input Shapes ($A$ and $B$) | First-Level Recursive Call | Output Shape ($S$) |
|---|---|---|
| $[128, 128]$ and $[128, 128]$ | Row $[128]$ + Row $[128]$ | $[128, 128]$ |
| $[128, 128]$ and $[]$ | Row $[128]$ + same scalar $[]$ | $[128, 128]$ |
| $[128, 128]$ and $[128]$ | Row $[128]$ + original vector $[128]$ | $[128, 128]$ |
| $[128, 1]$ and $[1, 64]$ | Slice $[1]$ (index `i`) + Slice $[64]$ (index `0` reused) | $[128, 64]$ |

### Rejected Incompatible Shapes

```flurry
-- Rejected at instantiation when PTC `assumes broadcastable([128, 64], [32])` fails:
-- Trailing dimensions 64 and 32 are neither equal nor 1.
-- test bad_broadcast {
--     let a = Tensor<f64, 128, 64>.zeros();
--     let b = Tensor<f64, 32>.zeros();
--     let c = a + b;
-- }
```

### Generic Tensor Helper Checked Under `ordinary` Normalization

Because `broadcastable` and `broadcast_shape` carry explicit PTC contracts, higher-level generic numerical helpers check cleanly during `ordinary` normalization before any concrete dimensions are supplied:

```flurry
-- Generic helper parameterized by compile-time dimension lists `A` and `B`.
-- `ordinary` normalization verifies `lhs + rhs` and the return type using
-- `requires broadcastable(A, B)` without yet knowing the numeric extents.
fn biased_add(
    lhs: Tensor<f64, .dims = A>,
    rhs: Tensor<f64, .dims = B>,
    bias: f64
) -> Tensor<f64, .dims = defer broadcast_shape(A, B)>
where A: meta.List<usize>, B: meta.List<usize>, requires broadcastable(A, B)
{
    (lhs + rhs) + bias
}
```

Trace of `biased_add`:
1. **`lhs + rhs`** succeeds under `ordinary` normalization because `requires broadcastable(A, B)` is already in scope, yielding `Tensor<f64, .dims = defer broadcast_shape(A, B)>`.
2. **`... + bias`** pairs `defer broadcast_shape(A, B)` with rank-0 `[]` (scalar `f64`), which is always broadcastable and leaves the output shape unchanged.
3. At a concrete call site (e.g., `A = [128, 1]`, `B = [1, 64]`), instantiation computes `broadcast_shape([128, 1], [1, 64]) = [128, 64]` and emits specialized runtime loops for `[128, 64]` with zero dynamic shape checks.

### Detailed Multi-Level Recursion Trace (`[4, 1, 64] + [8, 64]`)

To see how virtual leading padding (`pad_b`) and singleton-axis reuse (`head(A) == 1`) cooperate in `AddData`:

| Recursion Depth | Active Output Shape $S$ | Left Operand $(A, \text{pad}_A)$ | Right Operand $(B, \text{pad}_B)$ | Per-Iteration Projection Action |
|---|---|---|---|---|
| 0 | $[4, 8, 64]$ | $[4, 1, 64]$, `pad_a = 0` | $[8, 64]$, `pad_b = 1` | Left projects axis `0` at index `i` (`0..4`); right stays whole (`[8, 64]`). |
| 1 | $[8, 64]$ | $[1, 64]$, `pad_a = 0` | $[8, 64]$, `pad_b = 0` | Left has `head(A) == 1`, so projects index `0` repeatedly; right projects index `i` (`0..8`). |
| 2 | $[64]$ | $[64]$, `pad_a = 0` | $[64]$, `pad_b = 0` | Both project index `i` (`0..64`) down to rank-0 scalars. |
| 3 (base) | $[]$ | $[]$ (`f64`) | $[]$ (`f64`) | Performs scalar `element_add(a, b)` directly. |

---

## Design Comparison Across Systems Languages

| Language | Comparable Mechanism and Key Architectural Difference |
|---|---|
| Rust | `const` generics encode fixed scalar dimensions in types, though arbitrary shape-list values are not native const-generic parameters; higher-rank tensor libraries typically encode ranks via nested arrays or type-level lists. ([Rust Const Generics](https://doc.rust-lang.org/reference/items/generics.html#const-generics)) |
| Zig | `comptime` type functions and parameters similarly compute shape-indexed tensor types; Flurry additionally uses PTC contracts to check generic operations before concrete shapes are supplied. ([Zig `comptime`](https://ziglang.org/documentation/master/#comptime)) |
| C11 | Lacks arbitrary-rank compile-time type computation; multidimensional operations rely on fixed arrays, runtime dimension descriptors, macros, or code generators. ([C11 Draft §6.7.6.2](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)) |
| C++ | Variadic template parameter packs combine with `constexpr` to encode and compute multi-dimensional shapes; Flurry expresses shapes directly as compile-time values validated via PTC contracts. ([C++ Parameter Packs](https://eel.is/c++draft/temp.variadic)) |

---

## Runtime Implementation Guidelines

The algorithm below specifies tensor addition over the abstract `Tensor` interface without prescribing a specific memory layout, borrowing strategy, or allocator API. Projection views and output construction must satisfy the concrete `Tensor` type's ownership and initialization contracts.

**Preconditions:** Shapes $A$ and $B$ have passed compile-time broadcasting verification, result shape $S$ is resolved, and element addition `T + T -> T` is available.

```text
AddData(a, A, b, B, S):
    if S is empty:
        return element_add(a, b)

    pad_a = length(S) - length(A)
    pad_b = length(S) - length(B)
    result = allocate_tensor_container(S)

    for i in 0 .. head(S):
        if pad_a > 0:
            (a_slice, A_next) = (a, A)
        else:
            idx_a = 0 if head(A) == 1 else i
            a_slice = project_leading_axis(a, idx_a)
            A_next = tail(A)

        if pad_b > 0:
            (b_slice, B_next) = (b, B)
        else:
            idx_b = 0 if head(B) == 1 else i
            b_slice = project_leading_axis(b, idx_b)
            B_next = tail(B)

        sub_result = AddData(a_slice, A_next, b_slice, B_next, tail(S))
        write_slice(result, i, sub_result)

    return result
```

This pseudocode captures the mathematical recursion terminating at rank `0` without requiring scalar `T` to expose tensor indexing operations. How rank-0 vs. positive-rank cases are factored across trait implementations is determined by the library's `Tensor` and `Add` contracts.

### Runtime Invariants and Complexity

- **Zero physical padding:** Virtual leading padding (`pad_a > 0` / `pad_b > 0`) alters only projection choices and never allocates expanded copies of either input.
- **Strict rank descent:** Each recursive call outputs shape $\text{tail}(S)$, and $\max(\text{rank}(A), \text{rank}(B))$ decreases by exactly `1` per recursion level, guaranteeing termination at rank `0`.
- **Complete initialization:** Every slice index $i \in [0, \text{head}(S))$ receives a fully initialized value matching $\text{tail}(S)$, satisfying output initialization invariants before `result` returns.
- **Asymptotic cost:** Let $N = \prod_{k=0}^{r-1} S_k$ be the total number of output elements and $r = \text{length}(S)$ be the output rank. The algorithm performs exactly $N$ element additions. Assuming $O(1)$ view projection, naive recursive traversal has conservative upper bound $O(Nr)$ time and $O(r)$ call-stack depth. Concrete strided layouts and loop optimizations (e.g., RVSDG cursor scheduling or SIMD vectorization) can eliminate projection overhead, yet zero-overhead storage cost cannot be inferred solely from the presence of `comptime`.

---

## Compiler Implementation Guidelines

### Compile-Time Shape Computation Algorithm

Computing $S = \text{broadcast\_shape}(A, B)$ via right-to-left index scanning avoids copying list prefixes on every step:

```text
compute_broadcast_shape(A, B):
    r = max(length(A), length(B))
    S = array of length r
    for offset from 1 to r:
        x = A[length(A) - offset] if offset <= length(A) else 1
        y = B[length(B) - offset] if offset <= length(B) else 1
        if x == y:
            S[r - offset] = x
        else if x == 1:
            S[r - offset] = y
        else if y == 1:
            S[r - offset] = x
        else:
            fail("incompatible tensor shapes", A, B)
    return S
```

- **Complexity:** $O(r)$ time and $O(r)$ output space.
- **Predicate reuse:** The `broadcastable(A, B)` predicate runs the identical right-to-left scan without allocating `S`.

### PTC Properties Supporting `ordinary` Normalization

To check the generic recursive tensor-addition body during `ordinary` normalization without concrete dimension numbers, the contracts of shape calculation and slice projection must expose four provable properties:

1. **Rank preservation:** Whenever `broadcastable(A, B)` holds, $\text{length}(\text{broadcast\_shape}(A, B)) = \max(\text{length}(A), \text{length}(B))$.
2. **Recursive compatibility:** For any non-empty result shape $S$, the two sub-shapes $(A_{\text{next}}, B_{\text{next}})$ chosen by the virtual-padding and axis-projection rules still satisfy `broadcastable(A_next, B_next)`.
3. **Tail equivalence:** $\text{broadcast\_shape}(A_{\text{next}}, B_{\text{next}}) = \text{tail}(S)$.
4. **Element result closure:** Adding two elements of type `T` yields a valid value of type `T`.

Merely knowing `broadcastable(A, B) == true` does **not** automatically inform the compiler about the return contract of an arbitrary user function; every checking step must rest on explicit PTC `ensures` / `requires` evidence.

#### How Each PTC Property Discharges a Step of `AddData` During Normalization

| Step Inside Generic `AddData` | Obligation Faced by `ordinary` Checker | Discharged By Property |
|---|---|---|
| Base case: `S` is empty -> `element_add(a, b)` | Prove both `A` and `B` are also empty (rank `0`), so `a: T`, `b: T`, and `a + b: T` | **Property 1** (rank preservation: $\max(\text{len}(A), \text{len}(B)) = 0 \implies \text{len}(A) = \text{len}(B) = 0$) + **Property 4** |
| Non-empty `S`: `pad_a = length(S) - length(A)` | Prove subtraction never underflows (`length(A) <= length(S)`) | **Property 1** ($\text{length}(S) = \max(\text{len}(A), \text{len}(B)) \ge \text{len}(A)$) |
| Recursive call `AddData(a_slice, A_next, b_slice, B_next, tail(S))` | Prove recursive call satisfies precondition `broadcastable(A_next, B_next)` | **Property 2** (recursive compatibility) |
| Writing `sub_result` into `result[i]` | Prove `sub_result`'s shape `broadcast_shape(A_next, B_next)` equals slice shape `tail(S)` | **Property 3** (tail equivalence) |

Without these four explicit contracts, `ordinary` normalization would be forced to reject the recursive implementation until instantiation; with them, the generic implementation verifies **once** for all possible ranks and dimension lists.

### Instantiation and Code Generation Pipeline

1. Substitute the concrete element type `T` and concrete shapes $A$ and $B$.
2. Execute the applicable PTC shape checks (`assumes broadcastable(A, B)`); on mismatch, report both input shapes and the triggering call site.
3. Compute $S = \text{broadcast\_shape}(A, B)$ together with per-axis padding flags and broadcast-index choices (`0` vs. `i`).
4. Instantiate the recursive rank-by-rank addition functions down to the rank-0 element-addition base case, resolving each level's concrete return type.
5. Emit runtime loops, view projections, and element additions; enforce mandatory unrolling strictly where `inline` control flow was written.

#### Specialization Caching vs. Runtime Independence

Distinct call sites operating on the same shapes may safely share cached compile-time shape queries and compiled code instances, while their runtime input buffers and arithmetic executions remain completely independent. Caching, recursion reuse, and loop optimizations must never conflate distinct runtime operands.

| Artifact | Shareable Across Calls with Equal $(T, A, B)$? | Must Stay Per-Call / Per-Operand? |
|---|---|---|
| `broadcastable(A, B)` & `broadcast_shape(A, B)` query results | **Yes** (pure comptime shape queries) | — |
| Specialized machine code for `AddData<T, A, B>` | **Yes** (identical concrete shape specialization) | — |
| Input tensor buffers `a`, `b` and output container `result` | **No** | Distinct runtime pointers, storage, and ownership lifecycles |
| Runtime arithmetic execution and side effects | **No** | Executed independently for every runtime call |
