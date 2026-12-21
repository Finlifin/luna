# Issue 0341 · `Tuple` and `List` patterns skip scrutinee type & arity checks, enabling 1-line universal `Linear` leak and silent `Drop` skip

- **Severity**: Sev-0 (1-line universal `Linear` resource leak and silent `Drop.drop` skip for any type in 100%-safe code)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `e8c9a978`. Originally: Open (reproduced on `luna-s1-astra4` / `dev@f9e2bf73`)
- **Affected Subsystem**: `compiler/fcu_elab/src/patterns.rs:1215-1266` (`OwnedPatternKind::Tuple`) and `patterns.rs:2023-2066` (`OwnedPatternKind::List`)
- **Authoritative Spec**:
  - `docs/control-flow/pattern-matching/index.md` §基本模式 (L74) & §列表模式视图 (L809-949): tuple patterns destructure tuples element-by-element with matching arity (or `TuplePatternView`); list patterns `[p0, ...]` require `ListPatternView`.
  - `docs/resource-management/once-clone-copy.md` §Linear (L111): "未消费离开作用域、条件分支仅一侧消费、用 `_` 或 `...` 丢弃、表达式语句丢弃返回值、以及覆写存活线性变量均在编译期以 `E7409` 拒绝。"
  - `docs/resource-management/drop-elaboration.md` §正式定义 (L20-34): every initialized local and tuple element must execute `Drop.drop` when leaving scope unless moved out.

---

## Root Cause Analysis

1. **`OwnedPatternKind::Tuple(elems)` (`compiler/fcu_elab/src/patterns.rs:1215-1266`)**:
   ```rust
   if !is_native_tuple && scrutinee_ty.core != TermId::ANY_TYPE {
       if let Some(tpv_res) = try_elaborate_tuple_pattern_view(...)? {
           return Ok(tpv_res);
       }
   }
   let elem_tys = extract_tuple_elem_tys(elab.pool(), scrutinee_ty.core);
   let mut all_exact = elem_tys.len() == elems.len();
   for (i, &ep) in elems.iter().enumerate() {
       let ety = elem_tys.get(i).copied()...unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE));
       ...
   }
   Ok(ElabPattern {
       pat_id: elab.body.pat_tuple(&body_pats, span),
       ...
   })
   ```
   Two missing checks:
   - When `scrutinee_ty` is **not** a native tuple and does **not** implement `TuplePatternView`, `try_elaborate_tuple_pattern_view` returns `Ok(None)`, `elem_tys` is empty, and **no type error is emitted**! Writing `let () = any_val;` emits `pat_tuple(&[])` on **any** type (including `Linear` or `Drop` structs!), which `fcu_verify::affine_cleanup` treats as having destructured the scrutinee into 0 remaining sub-patterns — **silently extinguishing both `Linear` obligations and `Drop.drop` calls**!
   - Even when `scrutinee_ty` **is** a native tuple, `elems.len() != elem_tys.len()` is **never rejected**:
     - A **shorter** pattern `let (a,) = (42i32, ticket);` omits element `1` entirely, silently leaking `Linear` or skipping `Drop` on every trailing tuple element!
     - A **longer** pattern `let (a, b, c) = (42i32,);` silently assigns `TermId::ANY_TYPE` to out-of-bounds elements `b` and `c` and passes `luna check` + builds!

2. **`OwnedPatternKind::List { elems, rest }` (`compiler/fcu_elab/src/patterns.rs:2023-2066`)**:
   ```rust
   if let Some(res) = try_elaborate_list_pattern_view(...)? {
       return Ok(res);
   }
   for &ep in elems {
       let el = elaborate_pattern(..., TypeRef::from_closed(TermId::ANY_TYPE), mutable)?;
       ...
   }
   Ok(ElabPattern::approx(elab.body.pat_tuple(&body_elems, span), ...))
   ```
   When `scrutinee_ty` does **not** implement `ListPatternView`, `try_elaborate_list_pattern_view` returns `Ok(None)` and **no error is emitted** — it silently degrades to `pat_tuple(&body_elems)` with `ANY_TYPE` elements! Thus `let [] = linear_ticket;` passes `luna check` and silently destroys any `Linear` value in one line, and `let [a, b] = 42i32;` passes `luna check` and builds!

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: 1-Line Universal `Linear` Leak via `let () = t;` and `let [] = t;` (`w100_5c_tuple_empty_leak_linear.fl` & `w100_5b_list_leak_linear.fl`)
```flurry
struct Ticket {
    code: i32,
}
impl Linear for Ticket {}

fn main() -> i32 {
    let t = Ticket { code: 99 };
    let () = t;   // or: let [] = t;
    42
}
```
- **Expected**: Compile-time type error (`Ticket` is not a tuple / does not implement `TuplePatternView` or `ListPatternView`), and `Ticket` (`Linear`) must be rejected if not consumed (`E7409`).
- **Actual (`luna-s1-perf2`)**:
  - `let () = t;`: `CHECK=0 | B0=0 B2=0 | O0_RC=42 | O2_RC=42` (`Linear` resource silently leaked!)
  - `let [] = t;`: `CHECK=0 | B0=0 B2=0 | O0_RC=42 | O2_RC=42` (`Linear` resource silently leaked!)

### Repro 2: Short Tuple Pattern Leaks `Linear` Element (`w100_5a_tuple_short_leak_linear.fl`)
```flurry
struct Ticket {
    code: i32,
}
impl Linear for Ticket {}

fn main() -> i32 {
    let tup = (42i32, Ticket { code: 99 });
    let (a,) = tup;
    a
}
```
- **Expected**: Compile-time tuple arity mismatch error (expected 2 elements, found 1).
- **Actual (`luna-s1-perf2`)**: `CHECK=0 | B0=0 B2=0 | O0_RC=42 | O2_RC=42` (`Ticket` silently leaked!).

### Repro 3: Silent `Drop.drop` Skip via `let () = g;` and `let (a,) = (1i32, g);` (`w100_5k_tuple_empty_skip_drop.fl` & `w100_5d_tuple_skip_drop.fl`)
```flurry
struct Guard {
    out: *i32,
}

impl Drop for Guard {
    fn drop(*self) -> void {
        let p: *i32 = self.*.out;
        p.* = p.* + 42;
    }
}

fn main() -> i32 {
    var dropped: i32 = 0;
    do {
        let tup = (1i32, Guard { out: dropped.ref });
        let (a,) = tup;   // or: let g = Guard { out: dropped.ref }; let () = g;
        let _ = a;
    };
    dropped
}
```
- **Expected**: Compile-time error (and if `Guard` goes out of scope, `Guard.drop` must set `dropped = 42`).
- **Actual (`luna-s1-perf2`)**:
  - `let (a,) = tup;`: `CHECK=0 | B0=0 B2=0 | O0_RC=0 | O2_RC=0` (`Guard.drop` NEVER ran!)
  - `let () = g;`: `CHECK=0 | B0=0 B2=0 | O0_RC=0 | O2_RC=0` (`Guard.drop` NEVER ran!)

### Repro 4: Over-Long Tuple Pattern & List Pattern on `i32` (`w100_4d_tuple_arity_oob.fl` & `w100_4e_list_on_int.fl`)
- `let (a, b, c) = (42i32,); let _ = b; let _ = c; a`: `CHECK=0 | B0=0 B2=0 | O0_RC=42 | O2_RC=42`.
- `let x: i32 = 42; let [a, b] = x; let _ = a; let _ = b; 0`: `CHECK=0 | B0=0 B2=0 | O0_RC=0 | O2_RC=0`.

---

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w100_wave40/verify_w100_soundness.py`:
- `0341-A`: **SAT** witness (`scrut_arity=2, pat_arity=1, elem_idx=1 => unmatched_leaked=True`); **UNSAT** when `pat_arity == scrut_arity` is enforced.
- `0341-B`: **SAT** witness (`impls_list_view=False, scrut_is_linear=True, pat_list_accepted=True`); **UNSAT** when `List` pattern requires `ListPatternView`.

---

## Recommended Fix

1. In `compiler/fcu_elab/src/patterns.rs:1215-1266` (`OwnedPatternKind::Tuple`):
   - If `!is_native_tuple` (and concrete non-symbolic `scrutinee_ty` != `ANY_TYPE` and not in speculative probe) and `try_elaborate_tuple_pattern_view` returned `None`: emit `E2202` (`expected tuple or TuplePatternView type, found ...`).
   - If `is_native_tuple` and `elems.len() != elem_tys.len()`: emit `E2202` (`tuple pattern has N elements, but scrutinee has M elements`). (Note: allow `()` on `void` only if `void` is explicitly treated as the 0-tuple in Flurry.)
2. In `compiler/fcu_elab/src/patterns.rs:2023-2066` (`OwnedPatternKind::List`):
   - When `try_elaborate_list_pattern_view` returns `Ok(None)` for a concrete non-symbolic `scrutinee_ty` != `ANY_TYPE` (outside speculative probe), emit `E2201` (`type ... does not implement ListPatternView`) instead of silently falling through to `pat_tuple` with `ANY_TYPE`.
