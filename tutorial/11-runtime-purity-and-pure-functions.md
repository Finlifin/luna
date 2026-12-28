# 11. Runtime Purity Tiers and pure fn

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/11-runtime-purity-and-pure-functions.md)

Knowing that a function "does not write to memory" is not enough to decide whether its result can be cached, whether an unused call can be deleted, or whether it is safe inside a default parameter expression. A read-only function can still observe changing external memory, and a side-effect-free loop can still run forever.

Flurry separates these guarantees cleanly into a six-tier runtime purity hierarchy (`P0`–`P5`). This chapter explains what each tier guarantees, what `pure fn` allows and forbids, how purity attributes (`^attrs.purity.p5`) and `^attrs.purity.value_receiver` work, and why default parameter expressions require `P3` stability.

## The Six Runtime Purity Tiers (`P0`–`P5`)

Runtime purity tiers are ordered from least constrained (`P0`) to most constrained (`P5`). Every stronger tier satisfies all guarantees of the tiers below it:

| Tier | Name | Attribute Constant | Core Guarantee |
|---|---|---|---|
| **P0** | General / Impure | `^attrs.purity.p0` | Arbitrary I/O, OS calls, `volatile`, atomics, synchronization, or unknown external calls |
| **P1** | Bounded Mutation | `^attrs.purity.p1` | May `read`, `write`, `kill`, or allocate strictly within a declared memory footprint; no `system` / `volatile` / sync |
| **P2** | Read-Only Observation | `^attrs.purity.p2` | Does not modify or kill entry-visible state; may read external mutable memory |
| **P3** | Stable Observation | `^attrs.purity.p3` | Read-only observation whose observed state remains unchanged across the reuse interval |
| **P4** | Value-Pure (`pure fn`) | `^attrs.purity.p4` | Output depends solely on explicit input values and immutable constants; may still diverge |
| **P5** | Total Value-Pure | `^attrs.purity.p5` | All of `P4`, plus guaranteed finite completion without traps or divergence on its valid domain |

Notice that the attribute keys in `attrs.purity` are **constants** (`^attrs.purity.p5`, not callable `^attrs.purity(.p5)`). Ordinary functions without `pure` or a purity attribute still undergo automatic purity analysis, so the compiler derives the strongest provable tier on every subexpression and call.

```flurry
use std.prelude.*;

^attrs.purity.p5
pub pure fn clamp_u32(value: u32, low: u32, high: u32) -> u32
where requires low <= high
{
    if value < low {
        low
    } else if value > high {
        high
    } else {
        value
    }
}
```

### Why `P4` and `P5` Are Separate

A runtime `pure fn` promises **P4** (value purity), not automatic termination:

```flurry
pure fn spin() {
    while true {}
}
```

`spin()` reads no external memory and writes nothing outside itself, so it satisfies `P4`. However, it does not terminate, so it is **not** `P5`: the compiler cannot silently delete a call to `spin()` as dead code because doing so would change whether subsequent code runs. Adding `^attrs.purity.p5` requires proving finite completion on the function's valid domain.

Note also that `pure` on a runtime `fn` does **not** make it a compile-time function—compile-time evaluation requires the `comptime` modifier (`pure comptime fn`), covered in [Chapter 21](21-compile-time-computation-and-staging.md).

## What `pure fn` Permits and Rejects

Value purity (`P4`) describes **externally observable behavior**, not whether the implementation uses functional or imperative style internally.

### Permitted Inside `pure fn`

- **Private local `var` bindings and loops**: Mutating storage that is newly allocated inside the call and never escapes is completely hidden from callers.
- **Private local pointers**: Taking `.ref` to local variables and mutating them through local pointer aliases preserves `P4` as long as every possible pointer target remains private.
- **Reading immutable pure-data `static` tables**: A `static` declaration whose type has no interior mutability (such as `static LUT: Array<u8, 4> = [10u8, 20u8, 30u8, 40u8]`) is treated identically to constant data.
- **Statically proved `assumes`**: An `assumes` statement whose condition is already statically proved on all reaching paths does not disqualify `P4`.

```flurry
use std.prelude.*;

static WEIGHTS: Array<u32, 4> = [1u32, 3u32, 7u32, 11u32];

pure fn weighted_sum(count: usize) -> u32 {
    var acc = 0u32;
    var i = 0usize;
    let p = acc.ref;
    while i < count and i < 4usize {
        p.* += WEIGHTS[i].*;
        i += 1usize;
    }
    acc
}
```

Even though `weighted_sum` uses `var` bindings, a `while` loop, and a pointer write `p.* += ...`, `acc` and `i` are strictly private to the call and `WEIGHTS` is immutable pure data.

### Rejected Inside `pure fn`

- **Reading external mutable pointers**: Dereferencing an ordinary `*i32` parameter depends on external storage whose contents may change between calls (`P2`, not `P4`).
- **Accessing `static var` or `Sync` interior-mutable statics**: Reading `static var` (even inside `unsafe`) or reading an `AtomicU64` / `Mutex` depends on external mutable or synchronized state.
- **Volatile accesses (`^attrs.mem.volatile`)**: Reading or writing hardware/MMIO registers is unconditionally `P0`.
- **I/O and hidden `Drop` side effects**: Creating a local value whose `Drop.drop` prints to stdout or performs I/O makes the enclosing function `P0`, even if the variable never escapes.
- **Unproved `assumes` checks**: A runtime check whose failure branch is still reachable can trap and therefore violates `P4`.

```flurry
static var GLOBAL_TICKS: u64 = 0u64;

-- Compile-time error: reading mutable external `static var` violates P4.
-- pure fn bad_ticks() -> u64 { unsafe { GLOBAL_TICKS } }

-- Compile-time error: reading an arbitrary external pointer is P2, not P4.
-- pure fn bad_deref(p: *i32) -> i32 { p.* }
```

### Read-Only Value Receivers on Traits (`^attrs.purity.value_receiver`)

Sometimes a trait method takes `*self` to avoid copying a struct, yet computes a pure result solely from the direct fields of `*self`. Runtime trait declarations may mark such a `pure fn` with `^attrs.purity.value_receiver`:

```flurry
trait Tagged {
    ^attrs.purity.value_receiver
    pure fn tag(*self) -> u32;
}

struct Header {
    kind: u32,
}

impl Tagged for Header {
    pure fn tag(*self) -> u32 {
        self.kind.*
    }
}
```

Key boundaries of `^attrs.purity.value_receiver`:

1. Allowed **only** on runtime `trait` method declarations starting with `*self` and marked `pure fn` (implementations inherit it and still write `pure fn`; standalone inherent methods cannot attach it directly).
2. Permits reading direct embedded fields of `*self`, but **forbids** mutating `*self` or chasing nested pointers inside `*self` to external storage.
3. Callers still account for reading the receiver, so mutating `hdr.kind` between two calls prevents reusing the earlier result.

## Why Default Parameter Expressions Require `P3` Stability

Flurry's optional parameter defaults (`.name: T = default_expr`) are evaluated at the call site whenever the caller omits that named argument. To keep call sites predictable—so omitting an optional argument cannot silently mutate caller state, trigger hidden I/O, or hang—default expressions must satisfy **`P3` stable observation plus finite completion**:

1. **No external mutation or I/O**: A default expression may read explicit earlier parameters and valid read-only state, but may not write external storage or perform `P0` effects.
2. **Finite completion (including implicit `Drop`)**: Both branches of any `let ... else` inside a default provider—and every destructor run when its temporaries clean up—must be proved finitely terminating. A `pure fn` (`P4`) that contains an infinite loop or drops a value with a non-terminating `Drop` is rejected as a default provider.
3. **Fresh observation per call**: A `P3` default that reads through a pointer parameter observes the pointee's current value at each call site rather than caching an earlier result across calls.
4. **No implicit consumption of caller affine bindings**: A default expression may construct and consume its own fresh temporaries, and may copy caller arguments whose type has complete `Copy` justification, but it can never move out of a caller's non-`Copy` binding.

```flurry
use std.prelude.*;

struct Config {
    retries: u32,
    timeout_ms: u32,
}

derive Clone, Copy for Config;

pure fn default_timeout(cfg: Config) -> u32 {
    cfg.retries *| 250u32
}

-- Valid: `default_timeout` uses saturating multiplication (`*|`), so it is
-- trap-free P5 (stronger than P3), and `Config` is `Copy`, leaving `cfg` intact.
fn connect(cfg: Config, .timeout_ms: u32 = default_timeout(cfg)) -> u32 {
    cfg.timeout_ms + timeout_ms
}

-- Compile-time error if used as a default provider: `spin_or_zero` may diverge.
pure fn spin_or_zero(flag: bool) -> u32 {
    if flag {
        while true {}
    }
    0u32
}
```

## Summary

- Flurry stratifies runtime purity into six ordered tiers: `P0` (general/impure), `P1` (bounded mutation), `P2` (read-only), `P3` (scoped stable observation), `P4` (value-pure, `pure fn`), and `P5` (total value-pure, `^attrs.purity.p5`).
- `pure fn` permits private local `var` mutation, private local pointers, loops, and immutable pure-data `static` reads, while rejecting external mutable reads, `static var`, `volatile`, and observable `Drop` I/O.
- `P4` does not imply termination; `P5` adds guaranteed finite completion on the function's valid domain.
- `^attrs.purity.value_receiver` lets runtime `trait` methods taking `*self` treat the receiver's direct fields as pure value inputs without copying the struct.
- Optional parameter defaults require `P3` stability and finite completion (including destructors) so omitted arguments remain mutation-free, terminating, and freshly observed on every call.

---

**Previous:** [10. Memory Views and Everyday outcomes Contracts](10-memory-views-and-outcomes.md) · **Index:** [Tutorial Home](README.md) · **Next:** [12. BitVec and Bit-Level Pattern Matching](12-bitvec-and-bit-level-patterns.md)

**Authoritative References:**
- [Runtime Purity](../docs/resource-management/runtime-purity.md)
- [Bindings and Assignment](../docs/resource-management/bindings.md)
- [`library/attrs/purity/mod.fl`](../library/attrs/purity/mod.fl)
