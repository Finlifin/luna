# Issue 0097: Partial-Move & Full-Destructure Silently Skip User `Drop.drop(*self)` (Violating `drop-elaboration.md` `LabeledText`), and `E7408` Is Bypassed via `var s = self` Aliasing

- **Severity**: Critical (Silent User `Drop` Omission / Resource Leak + `E7408` Alias Bypass Leading to Safe Heap UAF)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (reproduced on `sound/fixes@5992ce01`, `luna-s1-w12`, `--sysroot tmp/formals/deep-audit/library-s1-w12`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/lower.rs:2865-2930` (partial-move cleanup drops only remaining sibling fields and omits the parent's user `impl Drop`)
  - `compiler/fcu_elab/src/patterns.rs:1616-1652` (`E2236` check only runs `if *has_rest`, allowing full destructuring `let Guard { b, log: _ } = g;` to silently bypass `Drop`)
  - `compiler/fcu_verify/src/affine_cleanup.rs:4140-4244` (`check_partial_move_user_drop` checks only direct `Local(0)` field accesses, bypassed by `var s = self;` or tuple alias `let pair = (self, 0);`)
- **Formal Z3 Proof**: `tmp/formals/deep-audit/round-84a05d05/verify_w12_soundness.py` (`0097A-buggy` SAT, `0097B-buggy` SAT / `0097B-fixed` UNSAT)

## Authoritative `docs/` Citations

- `docs/resource-management/drop-elaboration.md` (L30, L117-L136):
  - L30: “1. 若该对象有用户 Drop，先执行它。”
  - L117-L136 (`### 部分移出依实际 Drop 判断` — canonical `LabeledText { text: String, label: u32 }` example):
    > “用户 Drop 只读取仍在的 label，text 的责任交给返回值。编译器不能仅因为 LabeledText 有 Drop 就拒绝这次移出；但若 Drop 改为读取 text，编译器则必须重新检查。”
- `docs/control-flow/pattern-matching/index.md` (L236):
  > “父对象先清理，再按该布局清理剩余字段；交付出去的 `item` 由其新所有者负责。”

## Root Cause Analysis

Two coupled defects break Flurry's partial-move and destructuring `Drop` contract:

### Defect A: User `Drop.drop(*self)` Is Silently Skipped on BOTH Partial Move (`value.text`) AND Full Struct Destructuring (`let Guard { b, log: _ } = g;`)

1. In `compiler/fcu_iir/src/lower.rs:2869-2930`, when a field (`value.text`) is moved out of a struct, IIR lowering iterates over `sibling_tys` to drop remaining droppable fields **and never emits a call to the parent's user `Drop.drop(*self)`**. Even the literal `LabeledText` example from `docs/resource-management/drop-elaboration.md:117-136` silently skips `LabeledText.drop` at runtime (`log == 0` instead of `1`)!
2. In `compiler/fcu_elab/src/patterns.rs:1616-1652`, the `E2236` check only guards `if *has_rest` (`let Guard { b, ... } = g;`). Writing a full struct pattern without `...` (`let Guard { b, log: _ } = g;` or `g match { Guard { v: moved_v, log: _ } => ... }`) bypasses both `E2236` and `E7408` (even when `Guard.drop` reads `self.b`!) and marks `g` as wholly moved in `affine_cleanup.rs`, silently skipping `Guard.drop` (`log == 0`)!

### Defect B: `check_partial_move_user_drop` (`E7408`) Is Completely Bypassed by Aliasing `self` (`var s = self;` / `let pair = (self, 0);`)

In `compiler/fcu_verify/src/affine_cleanup.rs:4197-4230`, `check_partial_move_user_drop` scans `Drop.drop`'s body for `ExprView::PtrField` / `PtrAnonField` / `AnonField` / `Call` whose receiver is **literally `ExprView::Local(LocalIdx(0))`** (`self`):

```rust
let base_is_self = matches!(b.expr_view(pointer), ExprView::Local(l) if l.0 == 0)
    || matches!(b.expr_view(pointer), ExprView::ReadPtr(inner) if matches!(b.expr_view(inner), ExprView::Local(l) if l.0 == 0));
```

It does **not** track aliases of `Local(0)` through `var s = self;` or tuple/struct construction `let pair = (self, 0); let (s, _) = pair;`! Thus `Guard.drop(*self)` reading `s.b.as_ptr().*` after `g.b` was moved out and freed passes `luna check` (`rc=0`) without `E7408`. Once Defect A is fixed so `Drop.drop` actually executes on partial moves, Defect B immediately turns into a 100%-safe heap UAF inside `Drop.drop`!

## Minimal Self-Contained Repros

### Repro A1: Canonical `LabeledText` from `drop-elaboration.md:117-136` Skips `Drop` (`p12h_labeled_text_drop_skipped.fl`)

```flurry
use std.prelude.*;

pub struct LabeledText {
    text: String,
    log: *i32,
}

impl Drop for LabeledText {
    fn drop(*self) {
        self.log.*.* = self.log.*.* + 1;
    }
}

fn take_text(value: LabeledText) -> String {
    value.text
}

pub fn main() -> i32 {
    var log: i32 = 0;
    do {
        var s = String.new();
        s.push_str("hello");
        let lt = LabeledText { text: s, log: log.ref };
        let taken = take_text(lt);
        let _ = taken.len();
    };
    log -- Expected: 1; Actual: 0 (user Drop silently skipped!)
}
```

### Repro A2: Full Destructuring Skips `Drop` Even When `Drop` Reads Moved Field (`p12a_drop_struct_full_destructure.fl`)

```flurry
use std.prelude.*;

pub struct Guard {
    b: Box<i32>,
    log: *i32,
}

impl Drop for Guard {
    fn drop(*self) {
        self.log.*.* = self.log.*.* + self.b.as_ptr().*;
    }
}

pub fn main() -> i32 {
    var log: i32 = 0;
    do {
        let g = Guard { b: Box<i32>.new(42), log: log.ref };
        let Guard { b, log: _ } = g;
        let _ = b.as_ptr().*;
    };
    log -- Expected: E7408 error; Actual: check rc=0, O0/O2 exit 0 (Drop silently skipped!)
}
```

### Repro B: `var s = self;` Completely Bypasses `E7408` (`p12e_var_alias.fl`)

```flurry
use std.prelude.*;

pub struct Guard {
    b: Box<i32>,
    log: *i32,
}

impl Drop for Guard {
    fn drop(*self) {
        var s = self;
        self.log.*.* = s.b.as_ptr().*;
    }
}

pub fn main() -> i32 {
    var log: i32 = 0;
    do {
        let g = Guard { b: Box<i32>.new(42), log: log.ref };
        do {
            let moved = g.b;
            let _ = moved.as_ptr().*;
        };
    };
    log
}
```

## Exact Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current --sysroot tmp/formals/deep-audit/library-s1-w12 --cache-dir tmp/formals/deep-audit/cache-s1-w12`:

- **Repro A1 (`p12h_labeled_text_drop_skipped.fl`)**:
  - **Expected**: `check rc=0`; O0 and O2 exit **`1`** (`LabeledText.drop` runs on remaining `log` field).
  - **Actual**: `check rc=0`; **O0 exits `0`**, **O2 exits `0`** (user `Drop` completely omitted!).
- **Repro A2 (`p12a_drop_struct_full_destructure.fl`, `p12b_drop_struct_match_full_destructure.fl`)**:
  - **Expected**: `check rc=1` with `[E7408]` (or `[E2236]`, since `Guard.drop` reads `self.b`).
  - **Actual**: `check rc=0`; **O0 exits `0`**, **O2 exits `0`**.
- **Repro B (`p12e_var_alias.fl`, `p12g_tuple_alias.fl`)**:
  - **Expected**: `check rc=1` with `[E7408]` (matching `p12c_drop_struct_direct_field_move.fl`, which rejects direct `self.b` with `E7408`).
  - **Actual**: `check rc=0`; both `var s = self;` and `let pair = (self, 0); let (s, _) = pair;` bypass `E7408`!

## Recommended Fix

1. **Fix Defect B FIRST (`affine_cleanup.rs:4140-4244`)**: Make `check_partial_move_user_drop` conservatively treat ANY escape or non-projection use of `Local(0)` (`var s = self;`, `let pair = (self, 0);`, indirect calls, assignments, closures) as `reads_whole_self = true` (or perform fixed-point alias propagation across `self`-derived locals), so `E7408` cannot be bypassed by aliasing `self`.
2. **Fix Defect A (`patterns.rs:1616-1652` + `affine_cleanup.rs` + `fcu_iir/src/lower.rs:2865-2930`)**:
   - Full struct destructuring of a custom `Drop` type MUST NOT silently skip `Drop.drop(*self)`: route it through the exact same `check_partial_move_user_drop` (`E7408`) verification and execute user `Drop.drop(*self)` before dropping remaining unmoved fields per `docs/resource-management/drop-elaboration.md:30, 117-136`.
   - In `fcu_iir/src/lower.rs:2865-2930`, emit the parent's user `Drop.drop(*self)` call on valid partial moves (before dropping unmoved sibling fields), ensuring `LabeledText` runs `Drop` once (`log == 1`) without double-dropping the moved-out field.
