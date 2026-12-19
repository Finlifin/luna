# Issue 0256: `LetPattern` (`let pat [if guard] = expr else { ... }`) Accepts Non-Diverging `else` (Uninit `Box` Drop `SIGSEGV`), Clones `otherwise_state` Before `guard` (Outer-Local UAF/Double-Free), and Unconditionally Leaks Unmatched Local Scrutinees

- **Severity**: Sev-0 (100%-safe uninitialized stack drop `SIGSEGV` (`free(0x4141414141414141)`), 100%-safe outer-local `Vec` heap UAF + double-drop, and unconditional resource leak on every unmatched `let pat = local else { ... }`)
- **Status**: Resolved (`swarm/fix-elab` enforces diverging `else` branch in `OwnedExprKind::Let` with `E2202`; `fcu_verify` half landed in `dev@312013be` fixing `otherwise_state` scrutinee liveness, guard outer-move propagation, and pattern-binding move checks)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:1772-1807` (`OwnedExprKind::Let` omits divergence check on `decl.otherwise`)
  - `compiler/fcu_verify/src/affine_cleanup.rs:941-1015` (`ExprView::LetPattern`: consumes `value` before cloning `otherwise_state`, clones `otherwise_state` before checking `guard`, and omits `moved_pat_binding` check on `guard`)
  - `compiler/fcu_iir/src/llvm_emit.rs:5450-5591` (`IirInstView::LetPattern`: non-diverging `fail_bb` branches to `ok_bb`, which unconditionally sets the pattern binding's drop flag to `true`!)

## Authoritative Specification
- `docs/control-flow/pattern-matching/index.md:62-64, 281, 429, 796`:
  > - 写法：`let pattern = expr else block` / `var pattern = expr else block`
  > - 匹配失败：进入 `else` 块；该块必须**发散**（如 `return` / `break` / `continue` 等，使控制流不再回到「使用这些绑定」的后方代码）。
  > 字段守卫、`as whole` 内部的 Copy 观察和 `let-else` 复用此规则；守卫中的仿射消费仍不能绕过失败路径检查。
  > 5. `let` / `var`：复用同一模式检查器；可反驳模式的 `else` 须检查发散。

## Minimal Self-Contained Repros

### Repro A — Non-Diverging `else` Drops Uninitialized `Box<u64>` (`SIGSEGV`, `w79_16m_nondiv_let_else_uninit_box_sigsegv.fl`)
```flurry
use std.mem.Box;

enum Two {
    a(Box<u64>),
    b(u64),
}

^attrs.compilation.inline_never
fn poison_stack() -> u64 {
    var a = [
        0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64,
        0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64,
        0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64,
        0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64,
    ];
    a[0].* = 0x4141414141414141u64;
    return a[0].* +% a[15].*;
}

^attrs.compilation.inline_never
fn non_div_uninit_box_drop(e: Two) -> i32 {
    let Two.a(_b) = e else {
        let _ = 1;
    };
    return 42;
}

fn main() -> i32 {
    let _ = poison_stack();
    return non_div_uninit_box_drop(Two.b(99u64));
}
```

### Repro B — Guard Moves Outer Local Before Failing into `else` (Double-Drop + `Vec` Heap UAF, `w79_15a_let_pattern_guard_outer_uaf.fl`)
```flurry
use std.collections.Vec;
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static DROPS: AtomicU64 = static_atomic_u64(0u64);

struct Track { id: u64 }
impl Drop for Track {
    fn drop(*self) -> void {
        let _ = DROPS.fetch_add(self.id.*, AtomicOrdering.seq_cst);
    }
}

enum One { a(u64), b }

fn consume_track_false(t: Track) -> bool { let _ = t; return false; }
fn consume_vec_false(v: Vec<u64>) -> bool { let _ = v; return false; }

fn test_double_drop() -> u64 {
    let outer = Track { id: 10u64 };
    let e = One.a(1u64);
    let One.a(_n) if consume_track_false(outer) = e else {
        let _again = outer;
        return DROPS.load(AtomicOrdering.seq_cst);
    };
    return 0u64;
}

fn test_vec_uaf() -> u64 {
    var v = Vec<u64>.new();
    v.push(111u64);
    v.push(222u64);
    let e = One.a(1u64);
    let One.a(_n) if consume_vec_false(v) = e else {
        return v[0].*;
    };
    return 0u64;
}

fn main() -> i32 {
    let d = test_double_drop();
    let total = DROPS.load(AtomicOrdering.seq_cst);
    let _u = test_vec_uaf();
    if d == 10u64 and total == 20u64 { return 42; }
    return total.as(i32);
}
```

### Repro C — Unconditional Drop Leak of Every Unmatched Owning Local (`w79_15b_let_pattern_else_leak.fl`)
```flurry
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static DROPS: AtomicU64 = static_atomic_u64(0u64);

struct Track { id: u64 }
impl Drop for Track {
    fn drop(*self) -> void {
        let _ = DROPS.fetch_add(self.id.*, AtomicOrdering.seq_cst);
    }
}

enum Two { a(Track), b(Track) }

fn run_mismatch() -> u64 {
    let e = Two.b(Track { id: 7u64 });
    let Two.a(t) = e else { return 1u64; };
    let _ = t;
    return 2u64;
}

fn run_guard_fail() -> u64 {
    let e = Two.a(Track { id: 13u64 });
    let Two.a(t) if false = e else { return 1u64; };
    let _ = t;
    return 2u64;
}

fn main() -> i32 {
    let _ = run_mismatch();
    let d1 = DROPS.load(AtomicOrdering.seq_cst);
    let _ = run_guard_fail();
    let d2 = DROPS.load(AtomicOrdering.seq_cst);
    if d1 == 7u64 and d2 == 20u64 { return 0; }
    return (100u64 + d1 * 10u64 + d2).as(i32);
}
```

## Exact Expected vs Actual
- **Repro A (`w79_16m`)**:
  - Expected: Compile error because `else` block of `let ... else` does not diverge (never type `!`).
  - Actual: `check_rc=0`, **`O0=139 (SIGSEGV)`** | `O2=42`. Emitted LLVM IR (verified on `w79_16k` `test_non_div_uninit_drop`, `O0=116 | O2=100`): `letpat_fail_0 -> letpat_ok_4 -> letpat_ok_1`, where `letpat_ok_1` executes `store i1 true, ptr %local_2` (unconditionally setting `_b`'s drop flag to `true` even on the mismatch path!) and then calls `Drop.drop(ptr %local_1)` on **uninitialized stack memory** (`0x4141414141414141`).
- **Repro B (`w79_15a`)**:
  - Expected: Compile error `E7401`/`E7402` (use of moved local `outer` / `v` in `else`).
  - Actual: `check_rc=0`, **`O0=42 | O2=42`** (`Track(10)` dropped twice -> `total == 20`; `v` freed in guard then read & double-freed in `else`). Additionally, `w79_15c_let_pattern_guard_move_binding.fl` (`check_rc=0`, `O0=9 | O2=9`) confirms `LetPattern` also omits the `moved_pat_binding` check inside `guard`.
- **Repro C (`w79_15b`)**:
  - Expected: `O0=0 | O2=0` (`d1 == 7`, `d2 == 20` — unmatched `e` dropped before returning from `else`).
  - Actual: `check_rc=0`, **`O0=100 | O2=100`** (`d1 == 0`, `d2 == 0` — BOTH plain `let Two.a(t) = e else { return ... }` and guarded `let Two.a(t) if false = e else { return ... }` completely leak `e`!).

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w79_wave19/verify_w79_soundness.py::verify_0256_let_pattern_else_guard_and_diverge`:
- 0256-A counterexample: `[pat_matched = False, else_diverges = False, compiler_accepts_A = True]` -> `uninit_drop_ub`.
- 0256-B counterexample: `[guard_moves_outer = True, guard_passes = False, else_consumes_outer = True, outer_drops = 2]`.
- 0256-C counterexample: `[scrut_matched = False, scrut_marked_moved_before_else = True, scrut_drops = 0]`.

## Root Cause Analysis
1. **Missing `else` divergence check**: `compiler/fcu_elab/src/exprs.rs:1793-1796` elaborates `decl.otherwise` with `expected: None` instead of requiring `!` (`TermId::NEVER`), and `llvm_emit.rs:5577-5579` silently connects non-diverging `fail_bb` back to `ok_bb`, where post-`LetPattern` drop-flag initialization marks the uninitialized pattern bindings live!
2. **Wrong `otherwise_state` ordering in `affine_cleanup.rs:941-1015`**:
   - Line 943 consumes `value` (marking a local scrutinee `e` as `InitState::Moved`) *before* line 949 clones `otherwise_state = state.clone()`. Thus `otherwise_state` falsely believes `e` was already moved out and emits no `Drop` for `e` on `else` exit!
   - Line 949 clones `otherwise_state` *before* line 983 (`bind_pattern`, which runs embedded `PatView::Then`/`PatView::Guard` expressions) and line 995 (`check_expr(state, guard)`). Any outer-local move inside `guard` (or `PatView::Then`) is therefore completely invisible to `otherwise_state`!
   - `LetPattern` also lacks `Match`'s `moved_pat_binding` / mutation-in-guard check (cf. Issue `0255`).

## Recommended Fix
1. Enforce that `decl.otherwise` in `let pat = expr else { ... }` diverges (`!`, rejecting non-diverging `else` blocks at elaboration time).
2. Mirror `Match`'s two-phase flow in `affine_cleanup.rs` for `LetPattern`:
   - Inspect a direct affine local scrutinee `e` read-only (`check_local_readable`) before the branch; keep `e` `Live` in `otherwise_state` (and clear its drop flag ONLY on the pattern+guard-success path!).
   - When `guard` or embedded pattern expressions exist, join post-guard state (with `e` restored to `Live`) into `otherwise_state` so moves/borrows performed by a failing guard are visible to `else`, and reject moving or mutating non-`Copy` pattern bindings inside `guard`.
