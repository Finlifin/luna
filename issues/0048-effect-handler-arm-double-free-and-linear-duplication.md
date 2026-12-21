# Issue 0048: Effect Handler Arms Allow Moving Outer Non-Copy Locals Across Multiple Invocations (Safe Triple-Free & `Linear` Triplication)

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)
- **Severity**: Critical (Safe Heap Double/Triple-Free on `std.collections.Vec` & `Drop` Types + Safe `Linear` Resource Triplication)
- **Category**: Resource Verification (`affine_cleanup`) / Effect Handler Multi-Shot Capture Soundness
- **Tested Binary**: `/home/fin/luna/tmp/formals/deep-audit/luna-wave1` (Post-Wave-1 `dev`)
- **Sysroot**: `/home/fin/luna/tmp/formals/deep-audit/library-wave1`
- **Repro Suite**: `/home/fin/luna/tmp/formals/deep-audit/batch_r7_b/` (`r7b_1a`, `r7b_1d`, `r7b_3a`, `r7b_3b`, `r7b_3c`, `r7b_3f`, `r7b_3g`)

---

## 1. Summary

In `compiler/fcu_verify/src/affine_cleanup.rs:1748-1799` (`ExprView::EffectHandle`), every handler arm (`direct`, `capturing`, and `async`) is checked against a **throwaway clone** `arm_state = base_state.clone()`, with **neither**:
1. multi-shot / loop-move checking (`E7406` — a handler arm may execute `0`, `1`, or `N` times, just like a loop body!), **nor**
2. propagation of moved outer locals back into the enclosing `state` after `EffectHandle` completes!

As a result, in **100% safe code**, moving an outer non-Copy local inside a handler arm compiles with **zero diagnostics** and causes:
- **Safe double/triple-free on `Drop` types (`r7b_1a`, `r7b_1d`, `r7b_3a`)**: `outer: Trace { id: 10 }` constructed once is dropped **2–3 times** (`O0: log == 20` / `log == 30`)!
- **Safe heap triple-free on real `std.collections.Vec<i32>` (`r7b_3f`)**: a single `Vec<i32>` (64 elements) is moved by value into `consume_vec(v)` **three times** (twice in `ask() => consume_vec(v)` and a third time after the handler!), returning `O0/O2: rc=192` (`64 * 3`) and freeing the same heap buffer three times!
- **Safe `Linear` triplication (`r7b_3b`, `r7b_3c`)**: a single `Linear` `Tok { id: 7 }` is consumed **three times** (`O0/O2: rc=21`, i.e., `7 + 7 + 7`) across both `direct` and `capturing` handlers!
- **Safe `async` handler arm double-drop (`r7b_3g`)**: moving `outer: Trace` inside `async ask() => consume(outer)` AND after the handler passes `check` (`rc=0`)!

---

## 2. Authoritative `docs/` Citations

- `docs/resource-management/once-clone-copy.md` (§Once, L26; §Linear, L95–L111):
  - "对于非 Copy 值……读取已移出的值、再次移出或再次销毁同一责任均非法。"
  - `Linear` values MUST be consumed **exactly once** (not 0 times, not 2+ times).
- `docs/algebraic-effect-and-delimited-continuation/async-algebraic-effect.md` (L45):
  - "handler 的捕获可能被多个子工作访问。共享、复制、所有权转交或串行执行必须满足实际对象契约；**不能因为它们来自同一个 handler，就复制 `Once` 资源或允许冲突写入**。"
- `docs/type/handlers.md` (L75, L123):
  - Deep handlers reinstall themselves after every request; an arm body may execute 0, 1, or arbitrarily many times.

---

## 3. Minimal Reproducers & Experimental Matrix

### Repro 1: Safe Triple-Free of `Drop` Struct (`r7b_3a_direct_handler_triple_drop_outer.fl`)

```flurry
effect ask() -> i32;

struct Trace { id: i32, log: *i32 }
impl Drop for Trace {
    fn drop(*self) {
        let cur = self.log.*.*;
        self.log.*.* = cur + self.id.*;
    }
}
fn consume(t: Trace) -> i32 { t.id }

fn call_twice() -> #[ask] i32 {
    let a = ask()#;
    let b = ask()#;
    a + b
}

fn main() -> i32 {
    var log = 0i32;
    let outer = Trace { id: 10, log: log.ref };
    let _ = call_twice()# {
        ask() => consume(outer),
    };
    let _ = consume(outer);
    log
}
```
- **Expected**: Compile error (`E7406` / `E7401`: cannot move outer non-Copy local `outer` inside a repeatable effect handler arm).
- **Actual (`luna-wave1`)**: `CHECK OK`, **`O0: rc=30`** (1 `Trace` dropped **3 times**!).

### Repro 2: Safe `Linear` Triplication (`r7b_3b_direct_handler_triples_linear_tok.fl`)

```flurry
effect ask() -> i32;

struct Tok { id: i32 }
impl Linear for Tok {}
fn eat(t: Tok) -> i32 { let Tok { id } = t; id }

fn call_twice() -> #[ask] i32 {
    let a = ask()#;
    let b = ask()#;
    a + b
}

fn main() -> i32 {
    let tok = Tok { id: 7 };
    let r = call_twice()# {
        ask() => eat(tok),
    };
    let r2 = eat(tok);
    r + r2
}
```
- **Expected**: Compile error (`E7406` / `E7409`).
- **Actual (`luna-wave1`)**: `CHECK OK`, **`O0: rc=21, O2: rc=21`** (1 `Linear` `Tok` consumed **3 times**!).

### Repro 3: Safe Real Heap Triple-Free on `std.collections.Vec<i32>` (`r7b_3f_vec_triple_free_sigabrt.fl`)

```flurry
use std.collections.Vec;
effect ask() -> i32;
fn consume_vec(v: Vec<i32>) -> i32 { v.len().as(i32) }
fn call_twice() -> #[ask] i32 { ask()# + ask()# }

fn main() -> i32 {
    var v = Vec<i32>.new();
    var i = 0i32;
    while i < 64 { v.push(i); i = i + 1; }
    let r = call_twice()# {
        ask() => consume_vec(v),
    };
    r + consume_vec(v)
}
```

### Experimental Matrix (`luna-wave1`)

| Case | Description | Expected | Actual `check` | O0 Exit | O2 Exit |
|---|---|---|---|---|---|
| `r7b_1a` | Direct handler moves `outer: Trace` across 2 calls | Reject (`E7406`) | **PASS (bug)** | **`20` (2× Drop!)** | **`20` (2× Drop!)** |
| `r7b_3a` | Direct handler moves `outer: Trace` + caller moves `outer` | Reject (`E7406`) | **PASS (bug)** | **`30` (3× Drop!)** | `10` (+ Issue 0032) |
| `r7b_1d` | Capturing handler moves `outer: Trace` across 2 calls | Reject (`E7406`) | **PASS (bug)** | **`20` (2× Drop!)** | **`20` (2× Drop!)** |
| `r7b_3b` | Direct handler moves `tok: Tok` (`Linear`) + caller moves `tok` | Reject (`E7406`/`E7409`) | **PASS (bug)** | **`21` (3× Linear!)** | **`21` (3× Linear!)** |
| `r7b_3c` | Capturing handler moves `tok: Tok` (`Linear`) + caller moves `tok` | Reject (`E7406`/`E7409`) | **PASS (bug)** | **`21` (3× Linear!)** | **`21` (3× Linear!)** |
| `r7b_3f` | Direct handler moves real `std.collections.Vec<i32>` 3× | Reject (`E7406`) | **PASS (bug)** | **`192` (3× heap free!)** | **`192` (3× heap free!)** |
| `r7b_3g` | `async` handler moves `outer: Trace` + caller moves `outer` | Reject (`E7406`) | **PASS (bug)** | `0` (`check` accepted!) | `0` |

---

## 4. Exact Compiler Root Cause

- `compiler/fcu_verify/src/affine_cleanup.rs:1748-1805` (`ExprView::EffectHandle`):
  ```rust
  let base_state = state.clone();
  for h in handlers.iter() {
      for arm in h.arms() {
          let mut arm_state = base_state.clone();
          ...
          self.check_expr(&mut arm_state, arm.body);
          ...
          // `arm_state` is dropped here! Neither checked for outer affine moves nor joined into `state`!
      }
  }
  ```
- Because handler arms for `Direct`, `Capturing` (when resuming or handling multiple requests), and `Async` effects may run **0, 1, or arbitrarily many times**:
  1. Any move out of an outer non-`Copy` local (`local < arm_scope_start`) inside a handler arm (except a provably one-shot `DirectPassing` installer, which executes once at handler installation!) MUST be rejected with `E7406` (mirroring the loop move rule in `ExprView::Loop`, since an outer local moved in invocation #1 would be moved again in invocation #2 without reinitialization — and if the arm runs 0 times, a `Linear` local wouldn't be consumed at all!).
  2. For a `DirectPassing` handler arm (which evaluates exactly once on installation), `arm_state` MUST update `state` (propagating moves of outer locals so the caller cannot move them a second time after installation!).

---

## 5. Acceptance Criteria

1. Moving any outer non-`Copy` (`Once`/`Drop`/`Linear`) local (or field thereof) inside a `direct`, `capturing`, or `async` effect handler arm is statically rejected with `E7406` (rejecting all 7 repros `r7b_1a`, `r7b_1d`, `r7b_3a`, `r7b_3b`, `r7b_3c`, `r7b_3f`, `r7b_3g`).
2. Capturing outer `Copy` values (including explicit pointers `p: *T` subject to reachability checks) in handler arms continues to work cleanly.
3. Moving an outer non-`Copy` local inside a `^attrs.effects.direct_passing` handler installation updates the enclosing `state` so the caller cannot move the same local again after the `EffectHandle`.
