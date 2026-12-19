# Issue 0288: `runtime_env_for_type_inputs` (`cb64b058`) Misaligns Mixed `ENV_PARAM` + Local `quote` Arguments — Safe Cross-Type Pointer Type Confusion `SIGSEGV`

- **Severity**: Sev-0 (100%-safe cross-type pointer type confusion `SIGSEGV` at both `-O0` and `-O2`, plus silent runtime-dependent argument swap; regression/edge-case in `cb64b058`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `52709122`. Originally: Open on `luna-s1-astra2` (`dev@f5b1ca64`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:19007-19044` (`runtime_env_for_type_inputs` introduced in `cb64b058`)

## Authoritative Specification
- `docs/type/runtime-dependent-type.md` & `docs/compilation/runtime-dependent-types.md`:
  - Every `TermData::Hole(k)` in a `TypeRef.core` MUST index the exact `RuntimeAtom` at slot `k` of `TypeRef.env`.
  - Mixing an enclosing function's `quote` environment parameter (e.g. `b` at physical slot 1) with an ordinary local pointer (`num_c.ref`) in `Pair<b, num_c.ref>` MUST preserve the identity and type of both slots — never swapping `*PtrCtx` and `*NumCtx`!

## Minimal Self-Contained Repros

### Repro A — Cross-Type Pointer Type Confusion `SIGSEGV` (`w87_2d_cb64b058_cross_type_ptr_confusion_sigsegv.fl`)
```flurry
struct DummyCtx {
    x: u64,
}

struct PtrCtx {
    p: *u64,
}

struct NumCtx {
    val: usize,
}

struct Pair
where
    quote ptr_c: lift *PtrCtx,
    quote num_c: lift *NumCtx,
{
    tag: i32,
}

impl Pair<ptr_c, num_c>
where
    quote ptr_c: lift *PtrCtx,
    quote num_c: lift *NumCtx,
{
    fn deref_ptr(*self) -> u64 {
        return ptr_c.p.*.*;
    }
}

^attrs.compilation.inline_never
fn smash_via_cb64b058() -> u64
where
    quote a: lift *DummyCtx,
    quote b: lift *PtrCtx,
{
    var num_c = NumCtx { val: 0x4141414141414141usize };
    let p: Pair<b, num_c.ref> = Pair<b, num_c.ref> { tag: 0i32 };
    return p.deref_ptr();
}

fn main() -> i32 {
    var d = DummyCtx { x: 1u64 };
    var target: u64 = 42u64;
    var pc = PtrCtx { p: target.ref };
    return smash_via_cb64b058<d.ref, pc.ref>().as(i32);
}
```

### Repro B — Silent Same-Type Value Swap (`w87_2b_cb64b058_mixed_pair_swap.fl`)
```flurry
struct Ctx { id: i32 }
struct Pair where quote x: lift *Ctx, quote y: lift *Ctx { tag: i32 }
impl Pair<x, y> where quote x: lift *Ctx, quote y: lift *Ctx {
    fn read_ids(*self) -> i32 { return x.id.* * 10i32 + y.id.*; }
}
fn test_mixed_pair() -> i32 where quote a: lift *Ctx, quote b: lift *Ctx {
    var local_c = Ctx { id: 3i32 };
    let p: Pair<b, local_c.ref> = Pair<b, local_c.ref> { tag: 0i32 };
    return p.read_ids();
}
fn main() -> i32 {
    var c1 = Ctx { id: 1i32 };
    var c2 = Ctx { id: 2i32 };
    return test_mixed_pair<c1.ref, c2.ref>();
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`, which includes `cb64b058`):
- **Repro A (`w87_2d`)**:
  - **Expected**: `check_rc=0`, `O0=42 | O2=42` (`ptr_c` points to `pc`, `pc.p.* == 42`).
  - **Actual**: `check_rc=0`, **`O0=139 (SIGSEGV) | O2=139 (SIGSEGV)`** — `ptr_c` receives `num_c.ref` (`*NumCtx`) and dereferences `0x4141414141414141usize` as `*u64`!
- **Repro B (`w87_2b`)**:
  - **Expected**: `O0=23 | O2=23` (`b.id = 2`, `local_c.id = 3` -> `2 * 10 + 3 = 23`).
  - **Actual**: `check_rc=0`, **`O0=32 | O2=32`** — `x` and `y` are silently swapped (`3 * 10 + 2 = 32`)!

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w87_wave27/verify_w87_soundness.py::verify_0288_cb64b058_mixed_quote_slot_swap`:
- Counterexample: `[x_runtime_ty = 2 (NUM_CTX != PTR_CTX), aligned_env = False]` (SAT).
- Fix soundness: aligning `TypeRef.env` slot indices with `TypeRef.core`'s `Hole(k)` indices proves `type_confusion` UNSAT.

## Root Cause Analysis
In `compiler/fcu_elab/src/exprs.rs:19027-19032` (`cb64b058`):
```rust
if !explicit.is_empty() {
    if explicit.iter().all(|atom| physical.contains(atom)) {
        return elab.intern_runtime_env(&physical);
    }
    return elab.intern_runtime_env(&explicit);
}
```
When the enclosing function has `physical = [a (slot 0), b (slot 1)]`, evaluating `Pair<b, num_c.ref>` encodes `b` in `TypeRef.core` as `Hole(1)` (its physical slot index in the enclosing specialization) and `num_c.ref` as `Hole(0)`. Because `num_c.ref` is an ordinary local (NOT in `physical`), `explicit.iter().all(|atom| physical.contains(atom))` evaluates to `false`, so `runtime_env_for_type_inputs` returns `env = [b, num_c]` (`env[0] = b`, `env[1] = num_c`). Consequently:
- `Hole(1)` (`ptr_c`, expected `*PtrCtx`) indexes `env[1]` = **`num_c.ref` (`*NumCtx`)**!
- `Hole(0)` (`num_c`, expected `*NumCtx`) indexes `env[0]` = **`b` (`*PtrCtx`)**!
(And with 3+ `ENV_PARAM`s `[a, b, c]` mixing `c` (`Hole(2)`) with a local, `env` has length 2 while `Hole(2)` is out of bounds!)

## Recommended Fix
Ensure `TypeRef.core` hole numbering and `TypeRef.env` slot ordering are constructed from the **same** mapping table: either append non-physical explicit local atoms onto a copy of `physical` (so `physical` slots `0..physical.len()` keep their exact indices and locals get `physical.len()..`, matching `core`'s hole indices), or re-index `Hole(k)` in `core` to match the final compacted `env` slice so every `Hole(k)` unconditionally points to the exact `RuntimeAtom` that produced it.
