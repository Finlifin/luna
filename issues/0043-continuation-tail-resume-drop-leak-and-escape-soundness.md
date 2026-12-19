# Issue 0043: Capturing Effect `resume` Leaks Handler-Arm `Drop` Locals; Escaped `builtin.Continuation` Leaks Suspended Resources and Escapes Dead Stack Locals

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)
- **Severity**: Critical (Silent Resource/Memory Leaks on Tail `resume` & Escaped Continuations + Safe Stack/Scope Escape Bypass of `E7306`)
- **Category**: Delimited Continuations (`builtin.Continuation`) / OSDCU Cleanup / Reachability (`memory_effects`)
- **Baseline Binary**: `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`
- **Sysroot**: `/home/fin/luna/tmp/formals/row-layout-consistency/library`
- **Repro Suite**: `/home/fin/luna/tmp/formals/deep-audit/batch_f5/` (`f5_2a`, `f5_2b`, `p5_2`, `p5_3`)

---

## 1. Summary

Three coupled resource-safety and reachability defects affect capturing algebraic effects (`catch k: builtin.Continuation`):

1. **Defect A — Tail `resume` in capturing effect handler silently leaks ALL handler-arm `Drop` locals**:
   When a capturing handler arm declares a `Drop` local (`let arm_local = Trace { id: 1, log: log.ref };`) and exits via `resume 10;`, `arm_local.drop` is **NEVER called** (`O0/O2: log == 2` instead of `12`). Neither `affine_cleanup.rs` nor `llvm_emit.rs` runs arm-scope cleanup before tail-resuming.
2. **Defect B — Moving `k: builtin.Continuation` out of a handler arm leaks the entire suspended stack and skips all suspended-frame `Drop`s**:
   When a handler arm moves `k` into an outer `var saved: ?builtin.Continuation = null; saved = k;`, `unconsumed_k_slot` is cleared so `cap_imp_abort` does not run at arm exit — and because `builtin.Continuation` has **no `Drop` glue** calling `flurry_cont_abort`, dropping `saved` without resuming leaks the continuation stack AND **never runs `Drop` for any live local inside the suspended computation** (`p5_2`: `Reader.drop` never runs -> `O0/O2: rc=0`).
3. **Defect C — `builtin.Continuation` carries zero reachability dependencies from the suspended computation, allowing dead stack locals to escape (`E7306` bypass)**:
   A continuation captured from `body(local.ref)` inside a `do` block (`f5_2b`, `p5_2`) or inside a function `fn leak_cont() -> ?builtin.Continuation` (`p5_3`) escapes past the lifetime of `local` / `Boxed` with **zero `E7306` / reachability diagnostics** (`CHECK OK`, `O0/O2: rc=1`). Once Defect B's drop-abandon or explicit resume is invoked, the escaped continuation dereferences freed/dropped stack frames (UAD / Stack UAF).

---

## 2. Authoritative `docs/` Citations

- `docs/algebraic-effect-and-delimited-continuation/effect-abi.md` (L58, L167, L172):
  - L167: "**尾恢复完成分支清理后直接切入**。"
  - L58: "栈池的有效期必须覆盖所有尚未归还的栈及其关联依赖。continuation 逃逸时，这份存储依赖也随之保留。"
- `docs/algebraic-effect-and-delimited-continuation/multi-prompt-delimited-continuation.md` (L53, L57–L59, L166, L177):
  - L53: "可达依赖决定它能否逃逸：跨过源码中的安装位置并非一律禁止，但**它需要的栈、handler 环境和外部对象必须继续有效**。"
  - L57–L59: "**尚未恢复或转交的恢复权在离开清理范围时执行放弃协议。** 已经移入队列的恢复权由队列持有，原分支不得再恢复或放弃它。放弃以隐藏中止通道重新进入被挂起计算，执行尚存资源的退出清理，到限定边界停止……不得只归还栈内存而跳过资源责任。"
  - L166: "**尾恢复先结束当前分支的局部责任，再切入保存的计算。**"

---

## 3. Minimal Reproducers & Experimental Matrix

### Repro A: Tail `resume` Leaks Handler-Arm `Drop` Local (`f5_2a_cont_tail_resume_arm_drop_order.fl`)

```flurry
effect ask(catch k: builtin.Continuation) -> i32;

struct Trace { id: i32, log: *i32 }
impl Drop for Trace {
    fn drop(*self) {
        let cur = self.log.*.*;
        self.log.*.* = cur * 10 + self.id.*;
    }
}

fn body(log: *i32) -> #[ask] i32 {
    let x = ask()#;
    let after = Trace { id: 2, log: log };
    x + after.id
}

fn main() -> i32 {
    var log = 0i32;
    let _ = body(log.ref)# {
        ask(k) => {
            let arm_local = Trace { id: 1, log: log.ref };
            let _ = arm_local.id;
            resume 10;
        },
    };
    log
}
```
- **Expected**: `arm_local` (`1`) drops BEFORE `resume 10;`, then `after` (`2`) drops -> `log == 12`.
- **Actual**: `O0: rc=2`, `O2: rc=2` (`arm_local` NEVER dropped!).

### Repro B & C: Escaped `builtin.Continuation` Bypasses `E7306` & Leaks Suspended `Drop` (`p5_2`, `p5_3`)

```flurry
effect pause(catch k: builtin.Continuation) -> i32;

fn body(p: *i32) -> #[pause] i32 {
    let a = pause()#;
    a + p.*
}

fn leak_cont() -> ?builtin.Continuation {
    let local = 42i32;
    var saved: ?builtin.Continuation = null;
    let _ = body(local.ref)# {
        pause(k) => {
            saved = k;
            0
        },
    };
    saved
}

fn main() -> i32 {
    let c = leak_cont();
    c match { k? => 1, null => 0 }
}
```

### Experimental Matrix

| Case | Description | Expected | Actual `check` | O0 Exit | O2 Exit |
|---|---|---|---|---|---|
| `f5_2a` | `Trace(1)` in capturing arm before `resume 10;` | `12` (`arm_local` dropped before `after`) | PASS | **`2` (`arm_local` LEAKED!)** | **`2` (`arm_local` LEAKED!)** |
| `p5_2` | Escaped `k` in `saved: ?Continuation` dropped after `Boxed` | Reject `E7306` (escapes `b.ref`); if valid, run `Reader.drop` via `flurry_cont_abort` | **PASS (bug)** | **`0` (stack & `Reader.drop` LEAKED!)** | **`0`** |
| `p5_3` | `fn leak_cont() -> ?Continuation` escaping `local.ref` | Reject `E7306` (local address escapes fn) | **PASS (bug)** | `1` (dangling cont returned!) | `1` |
| `f5_2b` | `saved = k` escaping `do { var local = 42; ... }` | Reject `E7306` / reachability | **PASS (bug)** | `1` | `1` |
| Control `f4_4a` | Unmoved `k` abandoned in arm | `120` (`99 + 21` LIFO OSDCU drop) | PASS | `120` (correct) | `120` |
| Control `p5_1` | Unconsumed `Linear` `Tok` in arm before `resume` | Reject `E7409` | **REJECT `E7409`** (correct) | N/A | N/A |
| Control `f4_4b` | Double `resume` in `while` loop | Reject `E7406` | **REJECT `E7406`** (correct) | N/A | N/A |

---

## 4. Exact Compiler Root Causes

1. **Defect A (Tail `resume` skips handler-arm cleanup)**:
   - `compiler/fcu_verify/src/affine_cleanup.rs:1704-1725` (`ExprView::EffectResume`): checks `inner` and marks `k_local` moved, but does **not** record scope-exit cleanup sites for locals declared inside the capturing handler arm (unlike `ExprView::Return` / `ExprView::Break`).
   - `compiler/fcu_iir/src/llvm_emit.rs:6539-6558` (`IirInstView::EffectResume` for `ctx.capturing_resume`): stores `yv`, marks `resumed_out_ptr = 1`, zeroes `unconsumed_k_slot`, restores `ev_entry`, and immediately branches `build_br(cr.resume_exit_bb)` without running arm cleanup (note line 6565 calls `self.emit_fn_epilogue_cleanup(ctx)` for `direct_resume`, whereas `capturing_resume` omits cleanup completely!).
2. **Defect B (No `Drop` glue for `builtin.Continuation`)**:
   - `compiler/fcu_iir/src/llvm_emit.rs:2799-2822` only calls `flurry_cont_abort` when `k` remains in the arm's `unconsumed_k_slot`. When `k` is moved into an outer variable, `?builtin.Continuation`, struct, or queue, `needs_drop` for `Primitive::Continuation` is `false` and `synthesize_drop_glue_unit` (`compiler/luna/src/fcu_driver.rs:2823`) generates no `flurry_cont_abort` drop glue for `Primitive::Continuation`, silently leaking the continuation stack and skipping every suspended-frame `Drop`.
3. **Defect C (No reachability dependencies propagated onto `catch k: builtin.Continuation`)**:
   - `compiler/fcu_verify/src/memory_effects.rs` records `Primitive::Continuation` in `type_may_carry_view_inner` (`L5905`), but `EffectHandle` never propagates the union of reachability dependencies captured by `computation` (plus handler environments and active `.use(pool)` storage) onto the bound `k` parameter in the capturing arm. Consequently, `k` appears dependency-free and freely escapes blocks and functions (`p5_2`, `p5_3`, `f5_2b`).

---

## 5. Acceptance Criteria

1. In `f5_2a`, `arm_local` (`Trace(1)`) is dropped **strictly before** tail-resuming `body`, producing `log == 12` at both O0 and O2.
2. `builtin.Continuation` owns its suspended stack via compiler-managed drop glue calling `flurry_cont_abort` whenever an unresumed `Continuation` (including inside `?Continuation`, structs, enums, or containers) is dropped, running all suspended-frame `Drop`s in LIFO order and returning stacks to their pool.
3. `memory_effects.rs` propagates the reachability dependencies of the suspended `computation` (including `local.ref`, `b.ref`, handler captures, and pool provenance) onto `catch k: builtin.Continuation`, statically rejecting `p5_2`, `p5_3`, and `f5_2b` with `E7306` / reachability escape diagnostics while permitting valid continuations whose dependencies outlive the escape target.
