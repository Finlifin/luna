# 30. Progressive Contracts and Verified Code

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/30-progressive-contracts-and-verified-code.md)

Earlier chapters introduced Flurry's contract vocabulary in two stages: [Chapter 10](10-memory-views-and-outcomes.md) showed everyday `MemoryView` and `outcomes` summaries in `safe` code, and [Chapter 20](20-building-an-allocator-aware-container.md) applied them to allocator-aware container interfaces. This chapter completes **Stage 3**: bringing the same contract vocabulary into Flurry's `verified` safety tier, bridging runtime-checked facts with `assumes`, and sharing contracts and fixtures through `template fn` and `template test`.

## Three-Tier Safety: `safe`, `unsafe`, and `verified`

Flurry organizes code into three explicit safety tiers that coexist in a single codebase:

| Safety Tier | Keyword | Primary Guarantees | Typical Use Cases |
|---|---|---|---|
| **`safe`** (default) | *(none)* | Affine ownership (`Once`), reachability, explicit effects, bounded polynomial bounds/memory contracts (degree <= 3) | Application logic, standard libraries, parsers, compiler passes |
| **`unsafe`** | `unsafe` | Programmer-maintained invariants behind audited opt-in gates (`unsafe { ... }`, `unsafe impl`) | Syscalls, FFI, allocators, hardware intrinsics, lock-free internals |
| **`verified`** | `verified` | Full formal behavioral and heap proofs (`requires`/`ensures`/`outcomes`/`invariant`/`decreases`) via Outcome Logic + Separation Logic (OSL) on concrete instantiations | Cryptography, kernel critical paths, allocator proofs, critical state machines |

Cross-tier calls obey clear boundary rules:

| Caller -> Callee | `safe` | `unsafe` | `verified` |
|---|---|---|---|
| **`safe`** | Allowed directly | Requires `unsafe { ... }` | Allowed directly (caller discharges `requires` and inherits proof dependency) |
| **`unsafe`** | Allowed directly | Allowed directly | Allowed directly |
| **`verified`** | Allowed directly (must prove callee preconditions) | Requires `unsafe { ... }` and proof of boundary invariants | Allowed directly |

Calling a `verified fn` from `safe` code does not turn the caller into `verified` mode; the caller checks only against the callee's declared contract. Conversely, if a `verified fn`'s own proof fails for any reachable concrete instantiation, the build refuses to deliver the final artifact.

## Behavioral Contracts: `requires`, `ensures`, `outcomes`, `invariant`, `decreases`

`verified` reuses the exact same `where` contract clauses and `verification` memory views as `safe`, adding behavioral postconditions, postfix `'old` entry snapshots (never `old(...)`), loop invariants, and termination measures. Every clause and statement accepts an optional `:label` suffix so diagnostics pinpoint the exact failing obligation:

```flurry
verified fn copy_slot(dst: *u64, src: *u64)
where
    requires:distinct separated(dst'refcell, src'refcell),
    outcomes read(src) and write(dst),
    ensures:copied dst.* == src'old.*,
    ensures:src_unchanged src.* == src'old.*,
{
    dst.* = src.*;
}
```

Notice `requires:distinct separated(dst'refcell, src'refcell)`. Because ordinary `*T` pointers in Flurry allow sequential aliasing, the verifier never guesses disjointness from having two pointer parameters—separation must be stated explicitly or proved from distinct fields or disjoint slice ranges.

For loops and recursion, `invariant` states the inductive property preserved across iterations and `decreases` supplies a well-founded termination measure:

```flurry
verified fn sum_prefix(xs: Slice<u32>, count: usize) -> total: u64
where
    requires:in_bounds count <= xs.len(),
    ensures:bounded total <= count.as(u64) * 4294967295u64,
{
    var i: usize = 0usize;
    var acc: u64 = 0u64;
    while i < count {
        invariant:idx_ok i <= count;
        invariant:acc_bound acc <= i.as(u64) * 4294967295u64;
        decreases:remaining count - i;
        acc = acc + xs[i].*.as(u64);
        i = i + 1usize;
    }
    acc
}
```

Named structural invariants are declared with `predicate` and explicitly opened/closed inside `verified` bodies using Flurry's postfix view syntax (`'unfold` / `'fold`):

```flurry
struct Meter {
    used: u32,
    cap: u32,
}

predicate meter_valid(m: *Meter) {
    m.used.* <= m.cap.*
}

verified fn reset_meter(m: *Meter)
where
    requires:valid meter_valid(m),
    outcomes read(m.cap) and write(m.used),
    ensures:still_valid meter_valid(m) and m.used.* == 0u32,
{
    meter_valid(m)'unfold;
    m.used.* = 0u32;
    meter_valid(m)'fold;
}
```

For multi-exit functions returning `!E T`, `outcomes` separates the guarantees of each exit branch (for example, proving that an allocation failure leaves a buffer's pointer and length equal to their `'old` values).

## Checked Facts: `asserts` vs. `assumes` and Effect Boundaries

Flurry separates static proof obligations (`asserts`) from checked preconditions (`assumes`):

| Construct | If Already Proved Statically | If Statically `Unknown` | Stripped in Release Builds? |
|---|---|---|---|
| `asserts P;` | Accepted; keeps `P` in current fact set | **Compile-time error** | N/A (static only) |
| `assumes P;` | Redundant runtime check may be elided | **Mandatory synchronous runtime check** before protected use | **Never** (safety invariant) |

Three rules keep `assumes` sound:

1. **Order matters**: `assumes` must appear *before* the operation that depends on it, and machine-arithmetic overflow checks must hold *before* executing the multiplication or addition.
2. **Version-bound invalidation**: A fact established by `assumes` is bound to the current state version of the memory views it reads; any potentially overlapping write immediately invalidates that fact.
3. **Bridging non-direct-passing effects**: Inside `verified`, pure code and `^attrs.effects.direct_passing` effects are supported statically. General resumable delimited-continuation effects sit outside `verified`'s static model; callers bridge results back into `verified` preconditions with a checked `assumes`:

```flurry
verified fn checked_inc(value: u32) -> result: u32
where
    requires:no_overflow value < 4294967295u32,
    ensures:exact result == value + 1u32,
{
    value + 1u32
}

effect next_sample() -> u32;

fn sample_and_inc() -> #next_sample u32 {
    let raw = next_sample()#;
    assumes:fits raw < 4294967295u32;
    checked_inc(raw)
}
```

Putting `assumes` *after* the protected access is rejected at compile time:

```flurry
-- Compile-time error: `index < n` is Unknown when indexing `values[index]`.
fn bad_late_assumes(values: Array<i32, n>, index: usize) -> i32
where n: usize
{
    let item = values[index].*;
    assumes index < n;
    item
}
```

## Reusing Contracts and Fixtures with `template fn` and `template test`

When multiple implementations share the exact same contract—or multiple tests share the same setup and `Drop`-backed teardown—Flurry provides `template fn` and `template test`.

A **signature template** factors out parameters, return types, and contracts; concrete instances adopt it with `use` while keeping their own function category (`fn`, `inline fn`, `quote fn`, or `verified fn`):

```flurry
template fn bounded_u32(value: u32, limit: u32) -> result: u32
where
    ensures:within_limit result <= limit;

fn clamp_u32 use bounded_u32 {
    if value > limit { limit } else { value }
}

inline fn zero_u32 use bounded_u32 {
    0u32
}
```

A **shared-body template** uses a `quote lambda` contextual code parameter (`< runtime_bindings |- Result >`) and splices each instance's body with `~<body>`. Likewise, a **`template test`** anchors a single `body` clause parameter to share reusable test fixtures:

```flurry
struct GuardFixture {
    id: u32,
}

impl Drop for GuardFixture {
    fn drop(*self) {
        -- Deterministic teardown on every exit path, including early return.
    }
}

template test with_counter
where
    body: < counter: *u32 |- void >,
{
    let guard = GuardFixture { id: 1u32 }
    let _ = guard;
    var value: u32 = 0u32;
    let counter = value.ref;
    ~<body>;
    assumes value > 0u32;
}

test increment_once use with_counter {
    counter.* += 1u32;
}

test increment_twice use with_counter {
    counter.* += 2u32;
}
```

Because generic `verified fn` declarations are verified at their concrete instantiations, `template test` and named `test` cases are also how library authors exercise concrete instantiations of generic `verified` APIs. Note that statements written *after* `~<body>` run only on normal fall-through; unconditional cleanup always belongs in a local `Drop` resource like `GuardFixture`.

## Graduating a Critical Function from `safe` to `verified`

Because `safe` and `verified` share one syntax and memory-view model, graduating a critical routine is incremental rather than a rewrite.

**Step 1 — Everyday `safe` with runtime `assumes`:**

```flurry
pub fn swap_slots_safe(buf: *Array<u32, n>, a: usize, b: usize)
where
    n: usize,
    outcomes modify(buf'refcell(a)) and modify(buf'refcell(b)),
{
    assumes:a_in_bounds a < n;
    assumes:b_in_bounds b < n;
    let tmp = buf[a].*;
    buf[a].* = buf[b].*;
    buf[b].* = tmp;
}
```

**Step 2 — Graduate to `verified` with caller-discharged preconditions and exact `'old` postconditions:**

```flurry
pub verified fn swap_slots_verified(buf: *Array<u32, n>, a: usize, b: usize)
where
    n: usize,
    requires:a_in_bounds a < n,
    requires:b_in_bounds b < n,
    outcomes modify(buf'refcell(a)) and modify(buf'refcell(b)),
    ensures:swapped_a buf[a].* == buf'old[b].*,
    ensures:swapped_b buf[b].* == buf'old[a].*,
{
    let tmp = buf[a].*;
    buf[a].* = buf[b].*;
    buf[b].* = tmp;
}
```

The body did not change at all. Moving the bounds checks from runtime `assumes` into `requires` eliminates redundant checks when callers already know `a` and `b` are in bounds, while adding `ensures` with `'old` lets downstream `verified` code reason directly about the swapped elements—even when `a == b`.

## Key Takeaways

- Flurry's three safety tiers (`safe`, `unsafe`, `verified`) interoperate cleanly across call boundaries without forcing an entire program into one tier.
- Write behavioral contracts with `where requires`, `outcomes`, `ensures`, `invariant`, and `decreases`, using `:label` tags and postfix `'old` snapshots (never `old(...)`), and state pointer disjointness explicitly with `separated`.
- `asserts` demands a static proof; `assumes` supplies a checked precondition whose runtime check is never stripped unless independently proved statically—and serves as the sound bridge from general resumable effects into `verified`.
- Use `template fn` and `template test` to share contracts, contextual setup, and `Drop`-backed fixtures without duplicating signatures or scaffolding.

---

**Navigation:** [← 29. Delimited Continuations and Structured Async](29-delimited-continuations-and-structured-async.md) · [Tutorial Index](README.md) · [31. Heterogeneous Pipeline Projection and Intrinsics →](31-heterogeneous-pipeline-projection-and-intrinsics.md)

**Further Reading:** [Safety Tiers](../docs/program-verification/safety.md) · [Contracts, Inference, and Verification](../docs/resource-management/contracts-and-verification.md) · [Program Verification Vision (OSL + SPO)](../docs/program-verification/design-vision.md) · [Function Templates and Test Templates](../docs/functions/templates.md)
