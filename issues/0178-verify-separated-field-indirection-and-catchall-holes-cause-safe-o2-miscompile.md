# Issue 0178: `verify_separated` has field-indirection confusion and catch-all `_ => {}` holes, letting 5 distinct 100%-safe aliasing patterns pass `requires separated(p0, p1)` and silently miscompile at `-O2`

- **Severity**: **Sev-0** (100%-safe silent `-O2` miscompilation across 5 independent vectors: `O0=42 | O2=31` where all 5 vectors silently return stale values!)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (reproduced on `luna-s1-wave15`, `sound/fixes@3cfbb86c`)
- **Affected Subsystem**: `compiler/fcu_verify/src/memory_effects.rs:8875-9093` (`verify_separated`)

## Authoritative `docs/` Citations

- `docs/resource-management/reachability.md` & `docs/resource-management/memory-effects.md`: `requires separated(a, b)` is a strict soundness contract (checked at every call site with `E7307` and relied upon to certify LLVM `noalias`). A call site may pass arguments `(arg0, arg1)` to a `requires separated(p0, p1)` callee **if and only if** the verifier **positively proves** that the memory regions reachable through `arg0` and `arg1` are disjoint. Any unproven origin pair or indirection MUST be rejected (`E7307`), never silently accepted!

## Root Cause Analysis

`compiler/fcu_verify/src/memory_effects.rs:8875-9093` (`verify_separated`) contains **three independent soundness flaws** that turn a must-prove separation obligation into a porous blocklist:

### Flaw 1 — Field-Indirection Confusion (`memory_effects.rs:8905-8908` & `9034-9036`)
```rust
(Some(ResourceOrigin::Param(a)), Some(ResourceOrigin::Param(b))) => {
    if a == b {
        // Same parameter: disjoint only if distinct non-whole fields!
        let distinct_fields = ld.field.disjoint(&rd.field);
        if !distinct_fields { ... }
    }
}
...
(Some(a), Some(b)) if a == b => {
    let distinct_fields = ld.field.disjoint(&rd.field);
    if !distinct_fields { ... }
}
```
When two pointer **values** are loaded from distinct fields of the same struct (`struct Pair { a: *i32, b: *i32 }`; `need_sep(pr.a, pr.b)`):
- `pr.a` carries `field = Field(0)` and `pr.b` carries `field = Field(1)` on the same struct root (`Local(pr)` or `Param(pr)`).
- `ld.field.disjoint(&rd.field)` returns **`true`** because the **storage slots** `&pr.a` and `&pr.b` are distinct fields — completely ignoring that the **pointer values loaded out of `pr.a` and `pr.b`** can point to the **exact same memory** (`let pr = Pair { a: x.ref, b: x.ref };`)!
- Disjoint field slots imply disjoint target views **only** when the expressions take the address of direct non-pointer subfields (`pr.x.ref` vs `pr.y.ref` where `!indirect_deref` and the field itself is the target cell, NOT a pointer/view value loaded from the field!).
- Even worse, for a local struct `let pr = Pair { a: x.ref, b: x.ref };`, `pr.a` and `pr.b` appear to either omit `x`'s transitive dependency or keep only disjoint field projections on `pr`, so `need_sep(pr.a, pr.b)` passes with 0 errors (and `fn v2(pr: Pair) { need_sep(pr.a, pr.b) }` passes with 0 errors for any parameter struct `pr: Pair`!).

### Flaw 2 — Catch-All `_ => {}` Silently Accepts Unproven Origin Pairs (`memory_effects.rs:9089`)
```rust
match (l_orig, r_orig) {
    (Some(ResourceOrigin::Local(a)), Some(ResourceOrigin::Local(b))) if a != b => { ... }
    (Some(ResourceOrigin::Param(a)), Some(ResourceOrigin::Param(b))) => { ... }
    (Some(ResourceOrigin::Local(_)), Some(ResourceOrigin::Param(_)))
    | (Some(ResourceOrigin::Param(_)), Some(ResourceOrigin::Local(_))) => { ... }
    (Some(a), Some(b)) if a == b => { ... }
    _ => {}   // <-- UNSOUND! Accepts ANY other pair without proof!
}
```
Any pair not matching `(Local, Local)`, `(Param, Param)`, `(Local, Param)`, or `a == b` falls straight into `_ => {}` and is **silently accepted as separated**:
- **`Param` vs `EnvParam` (`quote env_q: lift *i32`)**: `need_sep(p, env_q)` passes with 0 errors even when caller passes `x.ref` for both `p` and `.env_q`!
- **`EnvParam(a)` vs `EnvParam(b)`**: `need_sep(e0, e1)` passes with 0 errors even when caller passes `x.ref` for both `.e0` and `.e1`!
- **`Global` (`static G`) vs `Param`**: `need_sep(G.ref, p)` passes with 0 errors even when caller passes `G.ref` for `p`!
- Similarly `Global` vs `EnvParam`, `Heap`/`External`/`Opaque` vs `Param`/`EnvParam`/`Global`/`Heap`, etc.!

### Flaw 3 — Empty Dependency Sets Silently Pass (`memory_effects.rs:8896-8897`)
`for ld in left { for rd in right { ... } }` performs **zero checks** if either `left.is_empty()` or `right.is_empty()` (e.g., an opaque/unknown pointer origin with no tracked `ViewDep`s). If an argument to a pointer-typed `separated` parameter has no proven provenance deps (empty `left` or `right`), separation is NOT proven and MUST be rejected (`E7307`), not vacuously accepted!

## Formal Z3 Counterexamples (`tmp/formals/deep-audit/round-84a05d05/w48/verify_w48_soundness.py`)

- **Hole A (Field-indirection confusion)**: `field_a_slot != field_b_slot` while `ptr_a_val == ptr_b_val` (SAT).
- **Hole B (Catch-all `_ => {}`)**: `orig_l = Param(1), orig_r = EnvParam(2)` with `addr_l == addr_r` (SAT).

## Minimal Self-Contained Repro (`tmp/formals/deep-audit/round-84a05d05/w48/w48_3j_separated_5vectors_o2.fl`)

100% safe Flurry (zero `unsafe`). ALL 5 vectors pass `luna check` with 0 errors and ALL 5 silently miscompile at `-O2`!

```flurry
^attrs.compilation.inline_never
fn need_sep(p0: *i32, p1: *i32) -> i32
where
    requires separated(p0, p1),
{
    let before = p0.*;
    p1.* = 42;
    let after = p0.*;
    if before == 10 { after } else { 0 }
}

struct Pair {
    a: *i32,
    b: *i32,
}

-- Vector 1: local struct with two pointer fields aliasing the same local `x`
fn v1_local_struct_fields() -> i32 {
    var x: i32 = 10;
    let pr = Pair { a: x.ref, b: x.ref };
    need_sep(pr.a, pr.b)
}

-- Vector 2: parameter struct with two pointer fields
fn v2_param_struct_fields(pr: Pair) -> i32 {
    need_sep(pr.a, pr.b)
}

-- Vector 3: regular param `p` vs `quote` runtime-dependent `env_q`
fn v3_param_vs_quote_env(p: *i32) -> i32
where
    quote env_q: lift *i32,
{
    need_sep(p, env_q)
}

-- Vector 4: two `quote` runtime-dependent `env_params`
fn v4_two_quote_envs() -> i32
where
    quote e0: lift *i32,
    quote e1: lift *i32,
{
    need_sep(e0, e1)
}

-- Vector 5: static global `G.ref` vs parameter `p: *i32`
static G: i32 = 10;
fn v5_global_vs_param(p: *i32) -> i32 {
    need_sep(G.ref, p)
}

pub fn main() -> i32 {
    let r1 = v1_local_struct_fields();
    var x2: i32 = 10;
    let r2 = v2_param_struct_fields(Pair { a: x2.ref, b: x2.ref });
    var x3: i32 = 10;
    let r3 = v3_param_vs_quote_env<.env_q = x3.ref>(x3.ref);
    var x4: i32 = 10;
    let r4 = v4_two_quote_envs<.e0 = x4.ref, .e1 = x4.ref>();
    let r5 = v5_global_vs_param(G.ref);

    var bad: i32 = 0;
    if r1 != 42 { bad = bad + 1; }
    if r2 != 42 { bad = bad + 2; }
    if r3 != 42 { bad = bad + 4; }
    if r4 != 42 { bad = bad + 8; }
    if r5 != 42 { bad = bad + 16; }
    if bad == 0 { 42 } else { bad }
}
```

## Exact Expected vs Actual Output

Tested on `luna-s1-wave15` (`sound/fixes@3cfbb86c`, `--sysroot library-s1-wave15`):
- **Expected**: `luna check` MUST reject all 5 call sites (`v1`–`v5`) with `[E7307]` (none of the 5 pairs is provably disjoint!).
- **Actual**:
  - `luna check`: **`EXIT=0`** (0 errors, 0 warnings!)
  - `-O0` binary: **`EXIT=42`** (all 5 return `42`)
  - `-O2` binary: **`EXIT=31`** (`1 + 2 + 4 + 8 + 16 = 31` — **ALL FIVE vectors silently return stale `10` instead of `42` at `-O2`!**)

## Recommended Fix

In `compiler/fcu_verify/src/memory_effects.rs::verify_separated` (`8875-9093`):
1. **Default-deny (`E7307`) instead of `_ => {}`**: Only accept a `(ld, rd)` pair when it is **positively proven disjoint**, namely:
   - `(Local(a), Local(b))` with `a != b` **AND** neither dep came through an indirect pointer load (i.e., `!ld.indirect_deref && !rd.indirect_deref`; check that a local `let w = Wrap { ptr: x.ref }` propagates `x`'s dep AND marks `indirect_deref` when reading a pointer-typed field!).
   - `(Local(_), Param(_) | EnvParam(_) | Global(_))` (and symmetric) ONLY when the `Local` dep is a direct stack address (`!indirect_deref`, not a pointer value loaded out of a local struct/var!).
   - `(Global(a), Global(b))` with `a != b` ONLY when both are direct static storage addresses (`!indirect_deref`).
   - `(Param(a), Param(b))` with `a != b` ONLY when `SeparatedPair::canonical(a, b)` is in `self.assumed_separated` (and neither was widened through an unrelated opaque indirection).
   - Same root `a == b`: ONLY when `ld.field.disjoint(&rd.field)` **AND** `!ld.indirect_deref && !rd.indirect_deref` **AND** the argument expressions are taking direct sub-addresses of distinct fields (e.g., `s.x.ref` vs `s.y.ref` where `x, y: i32`), **NEVER** when reading pointer/view values stored inside fields (`pr.a` vs `pr.b` where `a, b: *i32`)!
   - **ALL other pairs** — including `(Param, EnvParam)`, `(EnvParam, EnvParam)`, `(Global, Param)`, `(Global, EnvParam)`, `(Heap/External/Opaque, anything)`, and same-root pointer-field loads (`pr.a` vs `pr.b`) — MUST emit `[E7307]`!
2. **Reject empty provenance**: If either `left.is_empty()` or `right.is_empty()` when verifying `separated(...)`, emit `[E7307]` (cannot prove separation for unknown/untracked view provenance), rather than vacuously succeeding!
3. Also verify that struct field projection on a pointer-typed field (`pr.a` where `a: *T`) sets `indirect_deref = true` (or records the loaded pointee's origin rather than treating the struct field slot `Field(0)` as the target address!), while preserving positive controls like `need_sep(s.x.ref, s.y.ref)` for `struct Point { x: i32, y: i32 }` and `need_sep(a, b)` when `requires separated(a, b)` is declared!
