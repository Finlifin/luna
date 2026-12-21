# Issue 0185: Equality & `null` Comparison (`==` / `!=`) Silently Moves Affine/`Linear` Locals and Drops Zero Times for Locals & Temporaries

- **Severity**: Sev-0 (Unsoundness: breaks `Linear` type safety by silently discharging unconsumed `Linear` obligations, leaks `Drop` resources including permanent `std.sync.Mutex` lock leaks/deadlocks in 100%-safe code, and falsely rejects valid occurrence-typed uses after `if o != null`)
- **Status**: Resolved — `fcu_verify` borrow-on-comparison & temporary `Linear`/`Drop` checks (`c0053164`) + `fcu_iir::lower` rvalue-only comparison temporary drop hoisting (`6c915073`, `42519a57`) landed on `dev` with O0/O2 E2E regression tests.
- **Affected Subsystems**:
  - `compiler/fcu_verify/src/affine_cleanup.rs:3157-3204` (`ExprView::IntBinary` / `ExprView::ScalarEq` / `ExprView::TemplateEq`)
  - `compiler/fcu_iir/src/lower.rs:8708-8723` (`lower_cmp` missing temporary `Drop` cleanup)

## Authoritative Specification Citations
- `docs/resource-management/once-clone-copy.md:26-28`:
  > 对于非 Copy 值，初始化另一个按值绑定、按值传参和返回，均转移该值及其可转移责任，并且源位置成为已移出状态。... Once 的一次限制针对消耗，不限制消耗前满足契约的观察次数。
- `docs/resource-management/once-clone-copy.md:95-109`:
  > 当某项资源要求**必须恰好显式消费一次**... 通过显式实现 `builtin.Linear` 声明**线性类型**... 结构传播：包含 `Linear` 字段/元素的 `struct`、`enum`、`Tuple`、`?L`、`!E L`、以及按值捕获线性变量的闭包自动成为线性值。
- `docs/resource-management/drop-elaboration.md:22`:
  > 退出词法作用域时，程序按局部绑定的声明逆序清理仍持有的值。
- `docs/resource-management/temporaries.md:24-28`:
  > 未交付到 owner 绑定或返回值的临时责任，在所属完整表达式结束时清理。... 普通 bool 条件求值产生的临时值，在进入选定分支正文前结束。
- `library/builtin/numeric/comparison.fl:6-13`:
  > `pub trait Eq where .Rhs: Type = Self { fn eq(*self, other: *Rhs) -> bool; fn ne(*self, other: *Rhs) -> bool ... }` (equality borrows operands by pointer, never moving ownership).

## Minimal Self-Contained Repros

### Repro 1: `Linear` obligation silently discharged + `std.sync.Mutex` permanent lock leak + `Drop + Eq` struct leak (`w53_2b_mutex_and_linear_probe.fl`)
```flurry
use std.prelude.*;
use std.sync.Mutex;
use std.sync.MutexGuard;

static DROPS: i32 = 0;

struct LinToken {}
impl Linear for LinToken {}

struct DropEq {
    v: i32,
}

impl Drop for DropEq {
    fn drop(*self) {
        DROPS = DROPS + 1;
    }
}

impl Eq for DropEq {
    fn eq(*self, other: *Self) -> bool {
        self.v.* == other.v.*
    }
}

-- Vector 1: Linear obligation SILENTLY DISCHARGED by `tok == null`!
fn test_linear_discharge() -> i32 {
    let tok: ?LinToken = LinToken {};
    if tok == null {
        return 1;
    }
    0
}

-- Vector 2: `MutexGuard` NEVER dropped after `g == null` -> permanent lock leak!
fn test_mutex_lock_leak() -> i32 {
    let m = Mutex<i32>.new(10);
    do {
        let g: ?MutexGuard<i32> = m.lock();
        if g == null {
            return 99;
        }
    };
    -- MutexGuard MUST have been dropped! try_lock() MUST succeed!
    m.try_lock() match {
        error _ => 1,
        _ => 0,
    }
}

-- Vector 3: `a == b` on `Drop + Eq` struct leaks BOTH `a` AND `b` (0 drops instead of 2)!
fn test_drop_eq_struct_leak() -> i32 {
    DROPS = 0;
    do {
        let a = DropEq { v: 7 };
        let b = DropEq { v: 7 };
        if a == b {
            let _z = 1;
        }
    };
    DROPS
}

fn main() -> i32 {
    let r1 = test_linear_discharge();
    let r2 = test_mutex_lock_leak();
    let r3 = test_drop_eq_struct_leak();
    var fails = 0;
    if r1 == 0 { fails = fails + 1; }
    if r2 == 1 { fails = fails + 2; }
    if r3 != 2 { fails = fails + 4; }
    if fails == 0 { return 42; }
    fails
}
```

### Repro 2: All `null` comparison forms (`o == null`, `o != null`, `null == o`, `v.ref.pop()` + `if p == null`, ZST `?ZstDrop`, and temporary `make_track_opt() == null`) drop 0 times (`w53_1d_opt_null_cmp_drop.fl` & `w53_2a_eq_mega_probe.fl`)
```flurry
static DROPS: i32 = 0;
struct Track { id: i32 }
impl Drop for Track { fn drop(*self) { DROPS = DROPS + 1; } }

fn make_track_opt() -> ?Track { Track { id: 3 } }

fn test_local_ne_null() -> i32 {
    DROPS = 0;
    do {
        let o: ?Track = Track { id: 1 };
        if o != null { let _z = 1; }
    };
    DROPS -- ACTUAL: 0 (EXPECTED: 1)
}

fn test_temp_eq_null() -> i32 {
    DROPS = 0;
    do {
        if make_track_opt() == null { return 99; }
    };
    DROPS -- ACTUAL: 0 (EXPECTED: 1)
}
```

### Repro 3: False rejection of valid occurrence-typed use after `if o != null` and `String` use after `s1 == s2` (`w53_2c_occurrence_and_eq_matrix.fl`)
```flurry
use std.prelude.*;
use std.string.String;

struct Track { id: i32 }
impl Drop for Track { fn drop(*self) {} }

fn test_occ_narrow_use() -> i32 {
    let o: ?Track = Track { id: 7 };
    if o != null {
        let t: Track = o;
        return t.id;
    }
    0
}

fn test_string_use_after_eq() -> i32 {
    let s1 = String.from_str("hello");
    let s2 = String.from_str("hello");
    let eq = s1 == s2;
    let n = s1.len();
    if eq { n.as(i32) } else { 0 }
}
```

## Expected vs Actual Output
- **Repro 1 (`w53_2b_mutex_and_linear_probe.fl`)**:
  - **Expected**: `test_linear_discharge` MUST fail `luna check` with a `Linear` unconsumed-value diagnostic; `test_mutex_lock_leak` MUST drop `g` at block exit so `m.try_lock()` succeeds (`r2 == 0`); `test_drop_eq_struct_leak` MUST drop both `a` and `b` (`DROPS == 2`).
  - **Actual (`luna-s1-wave17`)**:
    - `luna check`: exit `0` (accepts unconsumed `Linear` `?LinToken`!)
    - `-O0` exit code: `7` (`1 + 2 + 4`: `Linear` discharged + `Mutex` permanently locked + `DropEq` `DROPS == 0`)
    - `-O2` exit code: `7`
- **Repro 2 (`w53_1d_opt_null_cmp_drop.fl`)**:
  - **Expected**: exit `42` (`DROPS == 1` for `Track`, `1` for `ZstDrop`, `2` for `Vec.pop()` with `if p == null`, `2` for `let _ = v.ref.pop()`).
  - **Actual (`luna-s1-wave17`)**: `-O0` exit `7` (`+1 +2 +4` all dropped 0 times; only `let _ = v.ref.pop()` without `== null` dropped!). `luna dump --emit iir` confirms `(cleanups)` and `(drop-glues)` are completely empty for `test_track_opt_null_cmp`, `test_opt_ne_null_drop`, `test_null_eq_opt_drop`, and `test_temp_opt_eq_null_drop`.
- **Repro 3 (`w53_2c_occurrence_and_eq_matrix.fl`)**:
  - **Expected**: `luna check` succeeds (exit `0`).
  - **Actual**: exit `1`:
    - `[E7402] Error: use of moved affine local 'o'` pointing to `if o != null` (`value moved here`)!
    - `[E7401] Error: cannot take address of moved local %0` pointing to `s1.len()` after `s1 == s2`!

## Formal Verification (Z3)
`tmp/formals/deep-audit/round-84a05d05/w53/verify_w53_soundness.py`:
- `[0185] Z3 SAT (Linear discharge): [needs_drop = False, is_linear = True, init_state = 0]`
- `[0185] Z3 SAT (Drop/Mutex leak):  [needs_drop = True, is_linear = False, init_state = 0]`

## Root Cause Analysis
1. **`compiler/fcu_verify/src/affine_cleanup.rs:3157-3204`**:
   `ExprView::IntBinary { left, right, .. }`, `ExprView::ScalarEq(left, right)`, and `ExprView::TemplateEq(left, right)` blindly call `self.check_expr(state, left)` and `self.check_expr(state, right)`. Because `check_expr` on `ExprView::Local(local)` calls `self.use_local_value(state, local, expr)`, any non-`Copy` local (`?Track`, `?ZstDrop`, `?MutexGuard<T>`, `?LinToken`, `String`, `Vec<T>`, `DropEq`) compared with `==` or `!=` is marked `Moved`!
   - When the local is `Drop`, its `CleanupPlan` entry is omitted completely (silent leak / `Mutex` deadlock).
   - When the local is `Linear`, exit-time linearity verification sees state `Moved` and silently accepts the unconsumed linear value!
   - When the local is subsequently used (`if o != null { let t = o; }` or `s1 == s2; s1.len()`), `affine_cleanup` falsely rejects it with `E7402`/`E7401`.
2. **`compiler/fcu_iir/src/lower.rs:8708-8723` (`lower_cmp`)**:
   When an equality/null comparison operand is a non-local temporary with `needs_drop` (e.g., `make_track_opt() == null`, `v.ref.pop() == null`), `lower_cmp` lowers `l` and `r` and emits `IirOp::ScalarCmp` directly without binding the temporary to a synthetic local and dropping it at the end of the comparison/full-expression (violating `docs/resource-management/temporaries.md:24-28`). Note that `ExprView::BitIndex` (`affine_cleanup.rs:3146-3155`) already distinguishes borrowing a local (`check_local_readable`) from evaluating a non-local expression, whereas equality comparisons do not.

## Recommended Fix
1. In `compiler/fcu_verify/src/affine_cleanup.rs`, for equality/null comparisons (`IntBinary { op: Equal | NotEqual, .. }`, `ScalarEq`, `TemplateEq`), inspect/borrow local operands via `resolve_root_local` + `check_local_readable` (requiring full initialization, NOT moving ownership!) instead of calling `use_local_value`. (And check other non-consuming inspection ops in lines 3157-3204 such as `ScalarLt/Le/Gt/Ge`, `BitEq`, `BitWindow`, `TypeEqual`!)
2. For non-local temporary operands with `needs_drop` in `ScalarCmp` (`fcu_iir/src/lower.rs::lower_cmp` and `affine_cleanup.rs`), hoist the temporary into a scoped synthetic local so it is dropped immediately after the comparison (before entering an `if` branch body, and registered in `osdc_frame` if the other operand may suspend/abort), AND reject unconsumed temporary `Linear` values in `make_lin_opt() == null`!
3. Combined with Issue `0186` (dispatching `==`/`!=` on user/std `Eq` types via `*self, *Rhs`), non-primitive `a == b` will borrow operands via `.ref` naturally, while primitive / `?T == null` / structural comparisons will borrow without moving.
