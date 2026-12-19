# Issue 0047: Valid `match` Destructuring of `?Linear`, `!E Linear`, and `enum` Holding `Linear` Falsely Rejected with `E7409`

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)
- **Severity**: High (False Rejection Blocking All `match` Consumption of `?Linear`, `!E Linear`, and `enum { some(Linear), none }`)
- **Category**: Resource Verification (`affine_cleanup`) / Linear Type Pattern Matching
- **Tested Binary**: `/home/fin/luna/tmp/formals/deep-audit/luna-wave1` (Post-Wave-1 `dev`)
- **Sysroot**: `/home/fin/luna/tmp/formals/deep-audit/library-wave1`
- **Repro Suite**: `/home/fin/luna/tmp/formals/deep-audit/batch_w1_c/` (`p10_1`, `p10_2`, `p10_3`, `p10_4`)

---

## 1. Summary

Valid, exhaustive `match` expressions that consume a `Linear` payload in every variant that carries one — and match unit/non-linear variants (`null`, `error .E`, `.none`) in the remaining arms — are **always falsely rejected with `E7409`**:
> ``Error: `Linear` local `x` is only consumed on some control-flow paths; every path must consume it (before leaving scope)``

This makes it **impossible** to consume any `?Linear`, `!E Linear` (via `match`), or `enum { some(Linear), none }` value using `match` in Flurry!

---

## 2. Authoritative `docs/` Citations

- `docs/resource-management/once-clone-copy.md` (§Linear, L109–L111):
  - "`?L`、`!E L`……包含 `Linear` 字段/元素的 `struct`、`enum`……自动成为线性值。合法的线性消费方式包括：按值传参、返回、移入另一线性载体、或对线性结构体做完整字段解构……未消费离开作用域、条件分支仅一侧消费、用 `_` 或 `...` 丢弃……均在编译期以 `E7409` 拒绝。"
  - In `x match { t? => consume(t), null => 0 }`, the `t?` arm extracts and consumes `t: Tok`, and the `null` arm proves no `Tok` exists — so **every** path consumes all linear obligations.

---

## 3. Minimal Reproducers & Experimental Matrix

### Repro 1: `?Linear` (`p10_1_valid_opt_linear_match.fl`)

```flurry
struct Tok { id: i32 }
impl Linear for Tok {}

fn main() -> i32 {
    let x: ?Tok = Tok { id: 42 };
    x match {
        t? => { let Tok { id } = t; id },
        null => 0,
    }
}
```

### Repro 2: `!MyErr Linear` (`p10_2_valid_err_linear_match.fl`)

```flurry
struct Tok { id: i32 }
impl Linear for Tok {}
enum MyErr { E }

fn main() -> i32 {
    let x: !MyErr Tok = Tok { id: 42 };
    x match {
        t! => { let Tok { id } = t; id },
        error .E => 0,
    }
}
```

### Repro 3: `enum { some(Linear), none }` (`p10_3_valid_enum_linear_match.fl`)

```flurry
struct Tok { id: i32 }
impl Linear for Tok {}
enum Maybe { some(Tok), none }

fn main() -> i32 {
    let x = Maybe.some(Tok { id: 42 });
    x match {
        .some(t) => { let Tok { id } = t; id },
        .none => 0,
    }
}
```

### Experimental Matrix

| Case | Expression | Expected | Actual `check` (`luna-wave1`) |
|---|---|---|---|
| `p10_1` | `x: ?Tok` matched with `t? => consume(t), null => 0` | PASS -> `42` | **FAIL `E7409` (false reject!)** |
| `p10_2` | `x: !MyErr Tok` matched with `t! => consume(t), error .E => 0` | PASS -> `42` | **FAIL `E7409` (false reject!)** |
| `p10_3` | `x: Maybe` matched with `.some(t) => consume(t), .none => 0` | PASS -> `42` | **FAIL `E7409` (false reject!)** |
| Control `p10_4` | `make()! { .E => Tok { id: 0 } }` (error handler) | PASS | **PASS** (correct) |
| Control `f6_1d` | `Event.network.{ connected, received(Tok) }` matched via `.network => 10` (discards `Tok`) | Reject `E7409` | **REJECT `E7409`** (correct — must remain rejected!) |

---

## 4. Exact Compiler Root Cause

- `compiler/fcu_verify/src/affine_cleanup.rs:1126-1130` (`ExprView::Match`):
  ```rust
  if let Some(scrut_local) = direct_affine_local {
      if pattern_consumes_scrutinee(self.body, arm.pattern) {
          self.use_local_value(&mut arm_state, scrut_local, value);
      }
  }
  ```
- On the payload-binding arm (`t?`, `t!`, `.some(t)`), `pattern_consumes_scrutinee` returns `true` and marks `scrut_local` as `InitState::Moved`.
- On the unit/non-linear variant arm (`null`, `error .E`, `.none`), `pattern_consumes_scrutinee` returns `false`, leaving `scrut_local` in `InitState::Live`.
- Joining `Moved` + `Live` across the arms (`L1139`) produces `InitState::MaybeMoved`. At scope exit, `scrut_local` (`?Tok` / `!MyErr Tok` / `Maybe`) is `Linear` and in `MaybeMoved`, falsely firing `E7409`!
- **Fix**: When `scrut_local` is `Linear` (or non-Copy sum/optional/error), matching a pattern that proves the active variant carries **no** `Linear` payload (`PatView::OptionalNone`, a unit enum variant `.none` or non-linear payload variant, or an `ErrorResult` error arm whose error variant has no `Linear` payload) discharges `scrut_local`'s linear obligation on that arm (transitioning it to `Moved` / consumed once no live `Linear` payload remains), while continuing to reject wildcards `_` or group patterns (like `f6_1d` `.network`) that can match a variant carrying an unconsumed `Linear` payload!

---

## 5. Acceptance Criteria

1. `p10_1` (`?Tok`), `p10_2` (`!MyErr Tok`), and `p10_3` (`enum Maybe { some(Tok), none }`) all pass `check` and execute cleanly returning `42` at both O0 and O2.
2. Negative controls remain strictly rejected with `E7409`:
   - `x: ?Tok` matched with `t? => 1, null => 0` (failing to consume `t`) -> `E7409`;
   - `x: ?Tok` matched with `_ => 0` -> `E7409`;
   - `x: Event` matched with group pattern `.network => 10` when `network.received(Tok)` carries `Linear` (`f6_1d`) -> `E7409`;
   - `x: !LinErr i32` matched with `v! => v, error _ => 0` when `LinErr` carries `Linear` -> `E7409`.
