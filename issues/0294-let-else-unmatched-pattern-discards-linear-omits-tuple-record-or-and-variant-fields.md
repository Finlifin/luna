# Issue 0294: `unmatched_pattern_discards_linear` Omits `Tuple`, `Record`, `Or`, `Then`, and Matched-`Variant` Inner Fields — 100%-Safe `let ... else` Silently Abandons `Linear` Values (`E7409` Bypass)

- **Severity**: **Sev-0** (Universal `Linear` obligation bypass in 100%-safe `let ... else` statements across tuples, structs, enums with payload sub-patterns, and `or`-patterns)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `52709122`. Originally: `Open` (reproduced on `luna-s1-astra2` / `dev@f5b1ca64`, `--sysroot library-s1-astra2`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/affine_cleanup.rs:5484-5584` (`unmatched_pattern_discards_linear`)

---

## Authoritative Specification

- **`docs/resource-management/linearity.md` & `docs/control-flow/pattern-matching/index.md`**:
  - A value of a `Linear` type (or any aggregate/enum containing a `Linear` payload) MUST be consumed **exactly once** on every control-flow path.
  - A refutable `let pat = expr else { ... };` statement where `pat` can fail to match an expression carrying an unconsumed `Linear` value MUST be rejected with `E7409` (`LINEAR_NOT_CONSUMED`), because taking the `else` branch discards the unmatched `Linear` value without consuming it.

---

## Minimal Self-Contained Repro (`w88_2_let_else_linear.fl`)

```flurry
struct MustUse {
    id: i32,
}

impl Linear for MustUse {}

struct Pair {
    tag: i32,
    tok: MustUse,
}

enum Tagged {
    a(i32, MustUse),
    b,
    c,
}

fn leak_tuple() -> i32 {
    let (0, tok) = (1, MustUse { id: 1 }) else {
        return 10;
    };
    let MustUse { id } = tok;
    id
}

fn leak_record() -> i32 {
    let Pair { tag: 0, tok } = Pair { tag: 1, tok: MustUse { id: 2 } } else {
        return 20;
    };
    let MustUse { id } = tok;
    id
}

fn leak_variant_inner() -> i32 {
    let Tagged.a(0, tok) = Tagged.a(1, MustUse { id: 3 }) else {
        return 30;
    };
    let MustUse { id } = tok;
    id
}

fn leak_or() -> i32 {
    let Tagged.b or Tagged.c = Tagged.a(1, MustUse { id: 4 }) else {
        return 40;
    };
    0
}

fn main() -> i32 {
    leak_tuple() + leak_record() + leak_variant_inner() + leak_or()
}
```

---

## Exact Expected vs Actual Output

Commands executed against `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2`:

- **Expected**: `luna check` and `luna build` MUST fail with `E7409` on ALL FOUR functions (`leak_tuple`, `leak_record`, `leak_variant_inner`, `leak_or`).
- **Actual**:
  - `luna check`: **`CHECK_RC=0`** (ZERO diagnostics!)
  - `luna build --opt-level 0` & `--opt-level 2`: **`BUILD_RC: O0=0 O2=0`**
  - Native execution: **`RUN_O0=100 | RUN_O2=100`** (`10 + 20 + 30 + 40 = 100` — all four `MustUse: Linear` tokens silently abandoned!)

---

## Root Cause Analysis

In `compiler/fcu_verify/src/affine_cleanup.rs:5484-5584`, `unmatched_pattern_discards_linear` only handles `Guard`, `Observe`/`Remap`, `ErrorResult`, `OptionalAbsent`/`OptionalPresent`, and outer variant mismatch of `Variant`/`VariantUnit`:

1. **`PatView::Tuple`, `PatView::Record`, `PatView::AnonRecord`, `PatView::Array`, `PatView::Slice`, `PatView::Or`, `PatView::Then`, `PatView::Not`** are completely missing and fall straight into `_ => false` (line 5582)!
   - Consequently, `let (0, tok) = (1, MustUse { ... }) else { return 10; };`, `let Pair { tag: 0, tok } = ... else { ... };`, and `let Tagged.b or Tagged.c = ... else { ... };` are never flagged!
2. **`PatView::Variant { declaration, index, .. }` (lines 5533-5581)** ignores `fields` (`..`) and ONLY checks `if v_idx as u32 != index`!
   - When `Tagged.a(0, tok)` fails on its inner sub-pattern `0` (while `Tagged.b`/`Tagged.c` carry no `Linear` fields), `unmatched_pattern_discards_linear` only sees that `b` and `c` are non-linear and returns `false`, completely missing that failing to match `0` inside `Tagged.a(1, MustUse { ... })` discards `MustUse`!
3. Similarly, any refutable sub-pattern inside a `Tuple`, `Record`, or `Variant` field that can fail while a **sibling** field in the same aggregate/variant is `Linear` discards the entire aggregate/variant — so `unmatched_pattern_discards_linear` must check BOTH:
   - whether any sub-pattern recursively discards a linear value on mismatch, AND
   - whether the pattern itself is refutable (`pattern_is_refutable(pat, scrut_ty)`) whenever `is_lin(scrut_ty)` holds (for `Tuple`, `Record`, `AnonRecord`, `Or`, `Then`, `Variant` matched arm, etc.).

### Suggested Fix
- Complete `unmatched_pattern_discards_linear` over all `PatView` variants (`Tuple`, `Record`, `AnonRecord`, `Or`, `Then`, `Not`, `Lit*`/`Range*`, `Array`/`Slice`, and `Variant`'s matched `v_idx == index` `fields`): whenever a pattern is refutable on a branch/aggregate whose type (or sibling field) is `Linear`, return `true` so `E7409` is emitted.
- Formal Z3 proof (`tmp/formals/deep-audit/round-84a05d05/w88_wave28/verify_w88_soundness.py`): `[0294] Bug SAT` + `[0294] Fix UNSAT`.
