# Tensor Algebra and Static Fusion Synthesis

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/program-synthesis/tensor-algebra.md)

## Overview

Statically shaped tensor programs fix every operator's rank and dimension extents at compile time while executing element-wise mapping, broadcasting, transposition, reduction, and contraction over data at runtime. Evaluating each operator across a naive per-operator buffer boundary allocates and writes back full intermediate tensors at every step, wasting memory capacity and memory bandwidth.

**Flurry's static tensor synthesis discipline establishes compile-time shape validity and runtime purity preconditions first, then reduces multi-stage tensor algebra expressions into semantically equivalent fused kernels. Whenever equivalence cannot be proved or the optimization budget is exceeded, the synthesizer strictly falls back to the unmodified legal baseline implementation.**

This document specifies Flurry's static `Tensor` shape algebra, pure tensor DAG IR, verified fusion rewrite laws (`TF-R1` through `TF-R7`), contraction associativity and tiling cost model, and `Unknown` safe fallback boundary. It connects [Statically Shaped Tensor Addition](../comptime/static-shaped-tensors.md), [Runtime Purity](../resource-management/runtime-purity.md), [BitVec Algebra and Program Synthesis](bitvec-algebra.md), and [Pipeline Projection](../pipeline-projection/index.md).

---

### Three-Tier Ecosystem Anti-Bloat and Normal-Form Boundary

Two architectural invariants keep Flurry's core language and built-in packages lean and semantically uniform:

1. **Zero hardware-driver or vendor runtime bloat in built-in packages:** No concrete BLAS, cuBLAS, CUDA, ROCm, WebGPU, or automatic-differentiation runtime backend may **ever** be placed inside the six built-in packages (`builtin`, `meta`, `build`, `attrs`, `std`, `verification`). The built-in layer and compiler synthesis layer (`bitvec_opt::tensor_fusion`) supply only generic compile-time shape algebra, pure tensor expression IR, machine-checkable fusion rewrites, and the `^attrs.compilation.pipeline` projection hook. Concrete device buffers, allocator policies, and accelerator kernels belong to Tier 2 protocol packages (such as `tensor_protocol`) and Tier 3 ecosystem packages.
2. **Normal-form heads never auto-expand:** Under Flurry's general type-identity rules, `Tensor<T, ...dims>` is a normal-form head that does **not** automatically unfold to `T` via function-body reduction or type-alias hacks. Rank-0 `Tensor<T, .dims = []>` and scalar `T` interact through explicit nominal conversion interfaces (such as `from_scalar` / `into_scalar` or an explicit scalar broadcasting protocol); the compiler introduces zero special-case type-equality rules for `Tensor`.

---

## Static Shape Algebra

Let a static tensor shape be a finite list of strictly positive integers $S = [d_0, d_1, \dots, d_{r-1}]$:

- **Rank:** $r = |S|$ is the tensor's rank (number of axes).
- **Strict positivity:** Every axis extent must satisfy $d_i > 0$.
- **Rank-0 scalar shape:** The empty list $[]$ denotes rank `0`, with total element count $\prod_{i=0}^{r-1} d_i = 1$.
- **Row-major strides:** For a contiguous row-major layout, the stride of axis $k$ is:

$$
\text{stride}_k(S) = \prod_{j=k+1}^{r-1} d_j, \qquad \text{stride}_{r-1}(S) = 1
$$

For example, a 3D tensor with shape $S = [4, 8, 16]$ has total element count $4 \times 8 \times 16 = 512$ and row-major strides $[128, 16, 1]$. The flat memory index of coordinate $(i_0, i_1, i_2)$ is $128 \cdot i_0 + 16 \cdot i_1 + i_2$.

#### Worked Virtual Broadcast Coordinate Projection

Under `Broadcast(x, T)`, no expanded buffer is allocated; instead, an output coordinate $(i_0, \dots, i_{|T|-1})$ projects directly onto `x`'s coordinates from right to left:

| Source Shape $S_x$ | Target Shape $T$ | Output Coordinate $(i_0, i_1)$ | Projected Source Coordinate in `x` | Physical Buffer Copy? |
|---|---|---|---|---|
| `[4, 8]` | `[4, 8]` | `(r, c)` | `(r, c)` | None |
| `[1, 8]` | `[4, 8]` | `(r, c)` | `(0, c)` (extent-1 axis clamped to `0`) | None |
| `[4, 1]` | `[4, 8]` | `(r, c)` | `(r, 0)` (extent-1 axis clamped to `0`) | None |
| `[8]` | `[4, 8]` | `(r, c)` | `(c)` (missing leading axis dropped) | None |
| `[]` (rank-0) | `[4, 8]` | `(r, c)` | `()` (unique scalar element `0`) | None |

### Core Shape Operators and Legality Preconditions

| Operator | Input Shape(s) | Static Legality Precondition | Output Shape |
|---|---|---|---|
| `Map(f, x)` | $S$ | All dimensions of $S$ are strictly positive | $S$ |
| `ZipMap(f, a, b)` | $S_a, S_b$ | $S_a = S_b$ (or explicitly aligned beforehand via `Broadcast`) | $S_a$ |
| `Broadcast(x, T)` | $S \to T$ | $\|T\| \ge \|S\|$, and right-aligned dimensions satisfy $s_i = t_i \lor s_i = 1$ for every trailing axis | $T$ |
| `Transpose(perm, x)` | $S$ | `perm` is a strict bijection (permutation) of $0 \dots (r - 1)$ | $[S[\text{perm}_0], \dots, S[\text{perm}_{r-1}]]$ |
| `Reshape(target, x)` | $S \to T$ | All dimensions of $T$ are strictly positive and $\prod S = \prod T$ | $T$ |
| `Reduce(op, axis, x)` | $S$ | $0 \le \text{axis} < \|S\|$ | $S$ with `axis` removed (reducing a 1D tensor yields rank-0 `[]`) |
| `MatMul(a, b)` | $[B_a, m, k], [B_b, k', n]$ | $\|S_a\| \ge 2$, $\|S_b\| \ge 2$, $k = k'$, and leading batch shapes $B_a, B_b$ are broadcast-compatible to $B$ | $[B, m, n]$ |
| `Contract(a, axis_a, b, axis_b)` | $S_a, S_b$ | $0 \le \text{axis}_a < \|S_a\|$, $0 \le \text{axis}_b < \|S_b\|$, and $S_a[\text{axis}_a] = S_b[\text{axis}_b]$ | ($S_a$ without `axis_a`) concatenated with ($S_b$ without `axis_b`) |

### Immediate Rejection on Shape Violations

Any expression violating a shape precondition is rejected immediately during IR construction—before optimization or code generation ever runs—with a dedicated diagnostic category:

- `ShapeMismatch` (incompatible broadcast or `ZipMap` extents);
- `NonPositiveDimension` ($d_i \le 0$);
- `InvalidRank` (e.g., `MatMul` on rank-1 input or out-of-range reduction axis);
- `InvalidPermutation` (duplicate, missing, or out-of-range axis index in `Transpose`);
- `ReshapeElementCountMismatch` ($\prod S \neq \prod T$);
- `ContractionAxisMismatch` ($S_a[\text{axis}_a] \neq S_b[\text{axis}_b]$).

---

## Tensor Algebra IR and Behavioral Boundaries

Inside `bitvec_opt::tensor_fusion`, the compiler represents statically shaped tensor computations as a finite, explicitly typed, explicitly shaped, deterministically ordered DAG (`TensorExpr` / `TensorOp`). Every expression renders to a deterministic Lisp-style S-expression via `Display` for debugging, verification logs, and regression testing:

Before fusion (`Reduce` over two stacked `Map` stages):

```text
(tensor-expr
  (shape (4 8))
  (op (reduce sum
        (axis 2)
        (map (scale 2)
          (map (add-const 1)
            (source "x" (4 8 16)))))))
```

After applying `TF-R1` (`map-map` fusion) followed by `TF-R4` (`map-reduce` single-pass fusion), both intermediate `[4, 8, 16]` buffers disappear:

```text
(tensor-expr
  (shape (4 8))
  (op (fused-map-reduce
        (reduce sum)
        (axis 2)
        (elem-map (compose (scale 2) (add-const 1)))
        (source "x" (4 8 16)))))
```

### Behavioral Boundaries and Purity Gates

Tensor fusion operates **exclusively over pure value regions** after external side effects have been separated to the region boundary, following [Runtime Purity](../resource-management/runtime-purity.md) and [Matching Automata — Separating Pure Value Computation from External Behavior](matching-automata.md#separating-pure-value-computation-from-external-behavior):

1. **Minimum purity tier:** Every element-wise function `f`, binary kernel `g`, and reduction operator `op` participating in fusion must satisfy at least **`P4` (value-pure)** with no reads from or writes to shared mutable storage. Transformations that alter invocation counts—such as loop-invariant hoisting, broadcast hoisting (`TF-R2`), or dead-branch elimination—additionally require **`P5` (total pure: proved terminating and trap-free)**.
2. **Volatile and external memory isolation:** Whenever a tensor view reads or writes storage annotated with `^attrs.mem.volatile` (tier `P0`), or writes back to an external buffer whose non-aliasing is not proved, the fusion engine must **never** reorder, coalesce, or eliminate memory accesses across that boundary.
3. **Resource and safe initialization conservation:** Eliminating intermediate tensors may never skip original argument evaluation counts, alter evaluation order, suppress error propagation, or omit `Once`/`Drop` cleanup. Final destination buffers are populated through safe initialization models (such as slot-by-slot single-write initialization via `MaybeUninit` or fused loop accumulation), never by exposing unchecked raw `undefined`.

#### Purity-Tier and Arithmetic-Mode Permission Matrix

| Rewrite Rule | Minimum Purity Tier | Volatile (`P0`) Allowed? | Default IEEE-754 Float Allowed? |
|---|---|---|---|
| **TF-R1** (`map-map`) | `P4` (value-pure) | No | Yes (exact per-element order unchanged) |
| **TF-R2** (`broadcast-map`) | **`P5`** (total pure, call-count insensitive) | No | Yes (for total `P5` `f`; call count shrinks safely) |
| **TF-R3** (`transpose` compose/cancel) | Pure index transform (`P5`) | No cross-boundary reorder | Yes (zero arithmetic changes) |
| **TF-R4** (`map-reduce`) | `P4` (value-pure) | No | Yes (reduction accumulation order strictly preserved) |
| **TF-R5** (`zipmap` virtual broadcast) | `P4` (value-pure; `P5` if shrinking leaf calls) | No | Yes |
| **TF-R6** (`reshape` compose/cancel) | Pure view transform (`P5`) | No cross-boundary reorder | Yes (contiguous element sequence invariant) |
| **TF-R7** (contraction associativity) | `P4+` + **strict algebraic associativity** | No | **No** (prohibited by default; requires exact/wrapping ring or explicit associative mode) |

---

## Verified Algebraic Fusion and Rewrite Laws (`TF-R1` – `TF-R7`)

Every rewrite rule requires an explicit proof certificate (`TensorJustification`) verifying its preconditions. Whenever a precondition fails to hold, applying the rule is **strictly prohibited**:

| Rule ID | Rewrite Transformation | Formal Preconditions and Semantic Boundaries |
|---|---|---|
| **TF-R1** (`map-map` fusion) | `Map(g, Map(f, x))` $\to$ `Map(g ∘ f, x)` | `f` and `g` are `P4+` pure element maps. Eliminates the full intermediate tensor while evaluating `f` then `g` in a single pass per output coordinate. |
| **TF-R2** (`broadcast-map` fusion) | `Map(f, Broadcast(x, T))` $\to$ `Broadcast(Map(f, x), T)` | `f` satisfies **`P5`** (total, deterministic, trap-free, and insensitive to call count) and $\|x\| < \|T\|$. Shrinks computation from $\prod T$ evaluations down to $\prod S_x$ with zero broadcast buffer materialization. |
| **TF-R3** (`transpose` composition and cancellation) | `Transpose(p2, Transpose(p1, x))` $\to$ `Transpose(p2 ∘ p1, x)`; when $p = \text{id}$, `Transpose(id, x)` $\to$ `x` | Composed permutation $(p_2 \circ p_1)[i] = p_1[p_2[i]]$ is always a same-rank bijection; pure coordinate remapping with zero data movement. |
| **TF-R4** (`map-reduce` single-pass fusion) | `Reduce(op, axis, Map(f, x))` $\to$ `FusedMapReduce(op, axis, f, x)` | `f` is `P4+` pure and fused element-by-element along the exact original reduction axis order. Because **reduction accumulation order is preserved verbatim**, `TF-R4` is sound for both exact integers and IEEE-754 floating-point values. |
| **TF-R5** (`zipmap` virtual broadcast and leaf-map absorption) | `ZipMap(h, Broadcast(a, T), b)` $\to$ single-pass virtually indexed `ZipMap`, absorbing pure leaf `Map` stages | Broadcast operands remap any extent-1 or missing leading axis to index `0` directly during coordinate projection—never allocating an expanded temporary tensor. |
| **TF-R6** (`reshape` composition and identity elimination) | `Reshape(s2, Reshape(s1, x))` $\to$ `Reshape(s2, x)`; when $\text{shape}(x) = s$, `Reshape(s, x)` $\to$ `x` | Under a contiguous row-major view where $\prod S = \prod s_1 = \prod s_2$, the flattened element sequence is strictly invariant. |
| **TF-R7** (contraction associativity and tiling cost model) | `MatMul(MatMul(A, B), C)` $\leftrightarrow$ `MatMul(A, MatMul(B, C))` (chosen to minimize FLOPs and intermediate buffer size) + cache tiling plan `TileConfig` | **Strict algebraic precondition:** Re-parenthesization is allowed **only** when the element domain is strictly associative and distributive (e.g., exact integer rings, modular wrapping integers, or an explicitly authorized associative-math mode). **IEEE-754 floating-point types prohibit silent contraction reassociation by default.** |

### Contraction Associativity and Cache-Tiling Cost Model (`TF-R7`)

Consider a 2D matrix chain $A \in \mathbb{R}^{m \times k}$, $B \in \mathbb{R}^{k \times n}$, and $C \in \mathbb{R}^{n \times p}$:

- **Left-associated `(A @ B) @ C`:**
  $$\text{cost}_L = mkn + mnp, \qquad \text{mem}_L = mn$$
- **Right-associated `A @ (B @ C)`:**
  $$\text{cost}_R = knp + mkp, \qquad \text{mem}_R = kp$$

Decision and tiling rules:

1. Verify that the element domain carries an explicit associativity proof/authorization (rejecting default IEEE-754 `f32`/`f64`).
2. Select right association when $\text{cost}_R < \text{cost}_L$, or when $\text{cost}_R = \text{cost}_L$ and $\text{mem}_R < \text{mem}_L$, attaching an explicit cost-comparison proof to the `TensorJustification`.
3. Compute static cache-tiling factors `(tile_m, tile_n, tile_k)` matching the target cache capacity, subject to two strict invariants: tiles cover all edge/remainder boundaries without out-of-bounds reads, and inner accumulation order along the contracted axis remains unchanged when order sensitivity applies.

For example, with $m = 64, k = 16, n = 128, p = 8$:
- $\text{cost}_L = 64 \cdot 16 \cdot 128 + 64 \cdot 128 \cdot 8 = 131{,}072 + 65{,}536 = 196{,}608$, $\text{mem}_L = 8{,}192$.
- $\text{cost}_R = 16 \cdot 128 \cdot 8 + 64 \cdot 16 \cdot 8 = 16{,}384 + 8{,}192 = 24{,}576$, $\text{mem}_R = 128$.

Over an associative exact/wrapping integer ring, `TF-R7` yields an 8x operation reduction and a 64x intermediate memory reduction while producing bit-identical results.

### Worked Permutation Composition and Cancellation (`TF-R3`)

Consider a 3D tensor `x` of shape `[2, 3, 4]`:

1. First apply `p1 = [1, 2, 0]`: output shape becomes `[S[1], S[2], S[0]] = [3, 4, 2]`.
2. Next apply `p2 = [2, 0, 1]`: composed permutation is $(p_2 \circ p_1)[i] = p_1[p_2[i]]$:
   - $i = 0 \implies p_1[p_2[0]] = p_1[2] = 0$;
   - $i = 1 \implies p_1[p_2[1]] = p_1[0] = 1$;
   - $i = 2 \implies p_1[p_2[2]] = p_1[1] = 2$.
3. Because $p_2 \circ p_1 = [0, 1, 2] = \text{id}$, `TF-R3` cancels both transposes completely back to `x`—zero loops, zero data movement, and shape `[2, 3, 4]` restored verbatim.

---

## Equivalence Verification and `Unknown` Safe Fallback

Every candidate fusion plan passes through a two-layer verification pipeline enforcing the invariant **"optimizer `Unknown` unconditionally preserves the legal baseline"**:

1. **Structural and algebraic proof checking:** Validates every rewrite step's shape invariant, purity tier (`P4` vs. `P5`), arithmetic associativity flag (exact/wrapping integers vs. IEEE-754 float), and coordinate bounds.
2. **Bounded differential equivalence verification:** Checks symbolically or over bounded test domains that the fused plan and baseline `TensorExpr` agree at every output coordinate $(i_0, \dots, i_{r-1})$:
   $$
   \forall x \in \text{Dom}(P), \quad \text{defined}(\text{fused}, x) \land \text{eval}(\text{fused}, x) = \text{eval}(\text{baseline}, x)
   $$
3. **Safe fallback (`FusionOutcome::FallbackBaseline(reason)`):** The synthesizer immediately abandons the candidate and returns the original unfused legal baseline whenever any of the following occurs:
   - Rewrite iterations or rule applications exceed `FusionBudget`;
   - Any participating stage contains an impure/opaque callback (purity $< \text{P4}$) or a `volatile` (`P0`) memory access;
   - A floating-point contraction attempts an uncertified associative re-parenthesization;
   - Proof or differential checking discovers a counterexample (emitting a `Counterexample` record and rejecting the candidate).

---

## Flurry Language Interface and Valid / Rejected Examples

### Valid Example: Static Shape Computation and Single-Pass Map-Reduce Fusion

```flurry
use builtin.{Array, Copy, Integer, Type, f32, usize};
use meta.{List, to_usize};

pub pure comptime fn shape_count(dims: List<Integer>) -> Integer {
    let n = dims.len();
    var prod: Integer = 1;
    var i: Integer = 0;
    while i < n {
        prod = prod * dims[i];
        i = i + 1;
    }
    prod
}

pub struct StaticTensor
where
    T: Type,
    dims: List<Integer>,
{
    storage: Array<T, to_usize(shape_count(dims))>,
}

-- Pure element transform + ordered reduction: satisfies TF-R1 / TF-R4,
-- allowing single-pass fusion with zero intermediate `StaticTensor` allocation
-- while preserving exact IEEE-754 summation order.
pub pure fn sum_scaled(x: StaticTensor<f32, [4, 8]>, scale: f32) -> f32 {
    var acc: f32 = 0.0;
    var i: usize = 0;
    while i < 32 {
        acc = acc + (x.storage[i] * scale + 1.0);
        i = i + 1;
    }
    acc
}
```

### Valid Example: Virtual Broadcast Indexing Without Buffer Materialization (`TF-R5`)

```flurry
-- Adds a 1D row bias `[8]` broadcast across a `[4, 8]` matrix in a single pass.
-- No expanded `[4, 8]` bias buffer is materialized in memory.
pub pure fn add_row_bias(
    mat: StaticTensor<f32, [4, 8]>,
    bias: StaticTensor<f32, [8]>,
) -> StaticTensor<f32, [4, 8]> {
    var out = mat;
    var row: usize = 0;
    while row < 4 {
        var col: usize = 0;
        while col < 8 {
            let idx = row * 8 + col;
            out.storage[idx] = out.storage[idx] + bias.storage[col];
            col = col + 1;
        }
        row = row + 1;
    }
    out
}
```

### Valid Example: Explicit Nominal Conversion for Rank-0 Tensors

Because `StaticTensor<T, []>` is a normal-form head rather than a transparent alias for `T`, crossing between a rank-0 tensor and a scalar value uses explicit nominal methods:

```flurry
pub pure fn from_scalar(value: T) -> StaticTensor<T, []>
where
    T: Type,
{
    StaticTensor { storage: [value] }
}

pub pure fn into_scalar(tensor: StaticTensor<T, []>) -> T
where
    T: Type,
    T :- Copy,
{
    tensor.storage[0]
}
```

Keeping this conversion explicit preserves uniform normal-form type identity across the compiler without introducing special-case type-equality rules for `Tensor`.

### Boundary with `pipeline-projection`

Tensor kernels destined for GPUs or domain-specific accelerators are annotated with `^attrs.compilation.pipeline` and handed off from the host callback through `meta.compilation.IIR` and `meta.runtime.invoke` to Tier 2 protocol packages (such as `tensor_protocol`). Within the compiler, `bitvec_opt::tensor_fusion` performs strictly device-independent algebraic simplification and fusion at the generic IR layer—never coupling itself to concrete GPU ISAs, CUDA/ROCm drivers, or vendor BLAS libraries.

### Rejected Cases and Disallowed Rewrites

1. **Incompatible broadcast shapes (`ShapeMismatch`):**
   - Attempting to broadcast `[128, 64]` against `[32]` fails immediately at compile-time IR construction because trailing extents `64 != 32` and neither equals `1`.
   ```flurry
   -- Static error during shape validation (`ShapeMismatch`):
   -- trailing dimension 64 != 32 and neither is 1.
   -- broadcast_add(StaticTensor<f32, [128, 64]>, StaticTensor<f32, [32]>)
   ```
2. **Silent IEEE-754 floating-point contraction reassociation (blocked by `TF-R7`):**
   - Given `f32` or `f64` matrices `(A @ B) @ C`, `TF-R7` refuses to re-parenthesize to `A @ (B @ C)` by default because floating-point addition and multiplication are non-associative and reassociation can alter rounding errors, underflow, or overflow behavior relative to the baseline.
   ```flurry
   -- Valid Flurry code, but `TF-R7` MUST NOT silently reassociate `(a @ b) @ c`
   -- into `a @ (b @ c)` when element type is IEEE-754 `f32`:
   -- the synthesizer preserves exact left-associated baseline accumulation order.
   ```
3. **Fusing across `^attrs.mem.volatile` buffers (blocked by purity gate):**
   - Reading from a memory-mapped hardware buffer marked `^attrs.mem.volatile` has purity tier `P0`. The fusion engine must never apply `TF-R2` (`broadcast-map`) or redundant-load elimination to reduce or reorder hardware reads; instead, it returns `FusionOutcome::FallbackBaseline` and preserves every volatile load in exact source order.
   ```flurry
   -- Because hardware MMIO storage is `P0` (`^attrs.mem.volatile`),
   -- broadcast hoisting (`TF-R2`, requiring `P5`) is strictly forbidden;
   -- each element read executes per the unfused baseline semantics.
   ```

---

## Compiler Verification and Acceptance Invariants

To keep static tensor synthesis sound across targets and optimization levels, compiler implementations and regression suites enforce five invariants:

| Invariant | Verification Criterion |
|---|---|
| **1. Early shape rejection** | All six shape violations (`ShapeMismatch`, `NonPositiveDimension`, `InvalidRank`, `InvalidPermutation`, `ReshapeElementCountMismatch`, `ContractionAxisMismatch`) fail deterministically at IR construction before optimization begins. |
| **2. Purity-tier enforcement** | No rewrite may fuse callbacks below `P4`, hoist or shrink call counts (`TF-R2`) below `P5`, or cross `^attrs.mem.volatile` (`P0`) boundaries. |
| **3. Float order fidelity** | `TF-R4` preserves exact reduction axis order, and `TF-R7` never reassociates IEEE-754 `f32`/`f64` matrix chains without explicit algebraic authorization. |
| **4. Safe initialization & resource parity** | Fused kernels populate destination storage via safe initialization (never unchecked `undefined`) and preserve exact input evaluation counts and `Once`/`Drop` lifetimes. |
| **5. Unconditional `Unknown` fallback** | Budget exhaustion, unsupported callbacks, or differential counterexamples unconditionally emit the unmodified legal baseline plan without compile failures. |
