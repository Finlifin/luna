# Issue 0049: `async effect` Unawaited Task Accesses Dropped Local (`E7302` Bypass) and `async` Handler Arm Returns Freed Child-Task Stack Pointer (`E7306` Bypass)

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)
- **Severity**: Critical (Safe Async Use-After-Drop & Safe Async Child-Task Stack Use-After-Free)
- **Category**: Async Algebraic Effects (`EffectAbi::Async`) / Reachability Verification (`memory_effects`)
- **Tested Binary**: `/home/fin/luna/tmp/formals/deep-audit/luna-wave1` (Post-Wave-1 `dev`)
- **Sysroot**: `/home/fin/luna/tmp/formals/deep-audit/library-wave1`
- **Repro Suite**: `/home/fin/luna/tmp/formals/deep-audit/batch_r7_a/` (`r7_2a` control, `r7_2b`, `r7_2c`)

---

## 1. Summary

Two critical reachability soundness gaps exist for `async effect` in `compiler/fcu_verify/src/memory_effects.rs`:

1. **Defect A — Unawaited `async effect` task outlives dropped inner-block local (`E7302` bypass -> Safe Async UAD / Stack UAF)**:
   In Flurry's structured concurrency model (`async-algebraic-effect.md#L27,L39,L118`), dropping an `AsyncHandle` (`let _ = read_box(b.ref)#;`) does **NOT** cancel the child task — the task continues running until the **enclosing `async` `EffectHandle` structured scope drains at exit**.
   Yet `memory_effects.rs:3424-3428` attaches `arg_deps` **only** to the returned `AsyncHandle` expression! When the caller drops the handle inside an inner `do { let b = Boxed { v: 42 }; let _ = read_box(b.ref)#; };` block:
   - `r7_2a` (keeping `h` and calling `h.await` after `do`) is caught by `E7302`;
   - **`r7_2b` (discarding `h` with `let _ = read_box(b.ref)#;`) passes `check` with 0 errors**, dropping `b` immediately at the end of the inner `do` block while the spawned async task is still running and dereferencing `b.ref`!
2. **Defect B — `async` handler arm returns pointer to its own child-task stack local (`E7306` bypass -> Safe Async Stack UAF)**:
   An `async` handler arm runs on a **child task's own stack** (`async-algebraic-effect.md#L29`), which is recycled back to the stack pool as soon as the arm completes and writes `Y` into the completion slot.
   Yet `memory_effects.rs:3455` evaluates `arm.body` without verifying that an `async` arm's return value does not reference locals declared inside the `async` arm! Thus `async leak_ptr() => { let task_local = 42i32; task_local.ref }` (`r7_2c`) passes `check` cleanly and delivers a **dangling child-task stack pointer** to `let p = leak_ptr()#.await; p.*`!

---

## 2. Authoritative `docs/` Citations

- `docs/algebraic-effect-and-delimited-continuation/async-algebraic-effect.md` (L27, L29, L39, L118, L160):
  - L27: "请求时已经登记子工作。等待不是启动工作的唯一时刻；**丢弃尚未等待的 Future 也不会自动取消工作。所属结构化范围仍负责其完成或取消。**"
  - L29: "**`async` 分支在子 task 的执行栈上运行。**"
  - L39: "含 `async` 分支的安装范围拥有它派生的子工作。正常退出先等待未完成工作；提前退出先发起取消，并等待相关清理完成，**再释放子工作依赖的环境**。"
  - L118: "`pending` 的丢弃不取消 `report`。`scope end` 在子工作完成和范围清理之后输出。"
- `docs/resource-management/reachability.md`:
  - No pointer or view may outlive the storage/stack frame it references (`E7302` / `E7306`).

---

## 3. Minimal Reproducers & Experimental Matrix

### Repro A: Unawaited `async` Task Accesses Dropped Local (`r7_2b_async_unawaited_task_accesses_dropped_local.fl`)

```flurry
struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99; } }
async effect read_box(p: *Boxed) -> i32;

pub fn bad() -> #AsyncRuntimeOps i32 {
    do {
        do {
            let b = Boxed { v: 42 };
            let _ = read_box(b.ref)#;
            -- `b` drops here, while spawned task still runs until outer handler scope drains!
        };
        0
    }# {
        async read_box(p) => p.v.*,
    }
}
```

### Repro B: `async` Arm Returns Freed Child-Task Stack Pointer (`r7_2c_async_arm_returns_task_local_ptr.fl`)

```flurry
async effect leak_ptr() -> *i32;

pub fn bad() -> #AsyncRuntimeOps i32 {
    do {
        let p = leak_ptr()#.await;
        p.*
    }# {
        async leak_ptr() => {
            let task_local = 42i32;
            task_local.ref
        },
    }
}
```

### Experimental Matrix (`luna-wave1`)

| Case | Description | Expected | Actual `check` (`luna-wave1`) |
|---|---|---|---|
| Control `r7_2a` | `let h = do { let b = ...; read_box(b.ref)# }; h.await` | Reject `E7302` | **REJECT `E7302`** (correct) |
| **`r7_2b`** | `do { let b = ...; let _ = read_box(b.ref)#; };` (unawaited task in outer scope) | Reject `E7302` / `E7306` (`b` dropped before outer async scope drains!) | **PASS (bug — Async UAD/UAF!)** |
| **`r7_2c`** | `async leak_ptr() => { let task_local = 42; task_local.ref }` | Reject `E7306` (task-local stack address escapes child task!) | **PASS (bug — Async Stack UAF!)** |
| Control `r7_2e` | Live `Linear` `Tok` across `h.await` | Reject `E7409` | **REJECT `E7409`** (correct) |

---

## 4. Exact Compiler Root Causes

1. **Defect A (`memory_effects.rs:3424-3428` & `EffectHandle` structured-scope pinning)**:
   - At `ExprView::EffectRequest` with `abi == EffectAbi::Async`, `arg_deps` is ONLY returned on the `AsyncHandle` value, instead of ALSO pinning every resource node in `arg_deps` as **actively borrowed by the enclosing `EffectHandle` structured scope** until that `EffectHandle` exits and drains all child tasks!
   - Consequently, exiting an inner block (`do { let b = ...; let _ = read_box(b.ref)#; }`) kills `b` with zero diagnostic even though the outer `EffectHandle` scope still has an active child task borrowing `b.ref`.
   - Furthermore, any `async` request targeting an **unhandled** `async effect` (escaping to an unknown caller handler scope outside the current function) must reject passing pointers to function-local variables (`E7306`), because the caller's handler scope outlives the current function's stack frame!
2. **Defect B (`memory_effects.rs:3455` missing child-task stack escape check on `async` arm return)**:
   - In `ExprView::EffectHandle`, for every handler with `h.abi == EffectAbi::Async`, each `arm.body` executes on its own ephemeral child-task stack frame. After evaluating `let arm_ret_deps = self.eval_expr(&mut arm_state, arm.body);`, the verifier MUST check that `arm_ret_deps` does **NOT** reference any `ResourceOrigin::Local` declared inside `arm` (nor any local whose lifetime does not outlive the enclosing `EffectHandle` scope), emitting `E7306` on violation!

---

## 5. Acceptance Criteria

1. `r7_2b` (and any unawaited `async effect` request borrowing an inner-block local, or any unhandled `async effect` request borrowing a function-local) is statically rejected with `E7302` / `E7306`.
2. `r7_2c` (an `async` handler arm returning a pointer/view/closure/error-payload referencing a local declared inside the `async` arm) is statically rejected with `E7306`.
3. Valid structured async code where `let b = Boxed { v: 42 };` is declared **outside** the `async` `EffectHandle` scope (so `b` strictly outlives scope drain) continues to compile and run cleanly at O0 and O2.
