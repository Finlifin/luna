# Issue 0085: `comptime_vm` Aliases Separate Lambdas' Capture Cells via `(frame_idx, local)` and Silently Snapshots Active `self` Value-Refs

- **Severity**: High (Comptime Semantics Violation & Silent Miscompilation of Comptime Constants)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `dev@84a05d05`)
- **Affected Subsystem**:
  - `compiler/comptime_vm/src/vm.rs` (`ExprView::Closure`, `L2105–2143`)
  - `compiler/comptime_vm/src/vm_tier1.rs` (`L1445–1475`)
- **Authoritative Spec Citations**:
  - `docs/comptime/index.md` (`L188`: "若分别写两个 lambda，各自按值捕获 `flag`，它们不会因此共享 `flag` 的存储。")
  - `docs/comptime/index.md` (`L5`, `L228`: "活动引用不能冻结为常量、逃逸进闭包快照或进入 runtime 路径。" / "结果物化和闭包快照继续拒绝活动值引用与 runtime 指针，因此无法把 comptime 临时存储身份带入 runtime 常量。")

---

## Summary

Two spec violations in `compiler/comptime_vm`'s closure capture implementation (`vm.rs:2105–2143` and `vm_tier1.rs:1445–1475`):

1. **Defect A — Two Separate Lambdas Illegally Share (and Clobber) One Capture Cell (`vm.rs:2123–2133`)**:
   ```rust
   let cell = if let Some(existing) =
       self.shared_capture_cells.get(&(frame_idx, cap.binding))
   {
       *existing.lock() = frozen;
       Arc::clone(existing)
   } else {
       let c = Arc::new(parking_lot::Mutex::new(frozen));
       self.shared_capture_cells
           .insert((frame_idx, cap.binding), Arc::clone(&c));
       c
   };
   ```
   - `shared_capture_cells` is keyed by `(frame_idx, cap.binding)` — the enclosing local variable — instead of being freshly allocated per closure literal evaluation!
   - When a comptime function writes **two separate lambdas** `let f1 = || { x = x + 1; x };` and `let f2 = || { x };` capturing the same local `x`:
     - Both `f1` and `f2` receive the **exact same `Arc<Mutex<TermId>>` cell**!
     - Calling `f1()` mutates `f2`'s captured `x` from `10` to `11`, returning `a * 10 + b = 121` instead of `120` — **directly contradicting `docs/comptime/index.md:188`**!
     - Even worse, creating `f2` *after* calling `f1()` executes `*existing.lock() = frozen;`, **silently clobbering `f1`'s already-mutated capture back to `x`'s outer value!**
2. **Defect B — Capturing Active `self` Value-Ref in Closure Snapshot Not Rejected (`vm.rs:2114–2122`)**:
   - Inside a `comptime fn` method (`pub pure comptime fn bump_via_closure(self)`), `self` is an active `ComptimeSlots` value-reference sharing the caller's storage identity.
   - `vm.rs:2114–2122` calls `self.read_local_val(cap.binding)` and `self.freeze_to_term(v, FreezeMode::MaterializeClosed)`, which **silently dereferences and copies `self` by value** into a closure snapshot instead of rejecting the active value-ref capture per `docs/comptime/index.md:5,228`! As a result, `self.val = self.val + 1i32` inside the closure compiles and runs silently without updating the caller's `c.val` (`c.val` remains `10` while `f()` returns `11`, `12`).

---

## Minimal Self-Contained Repros

### Repro 1: Two Separate Comptime Lambdas Illegally Sharing Capture Storage
File: `tmp/formals/deep-audit/round-84a05d05/w8_probes/comptime_two_lambdas_alias_capture_cell.fl`
```flurry
pure comptime fn test_two_lambdas() -> i32 {
    var x: i32 = 10i32;
    let f1 = || -> i32 {
        x = x + 1i32;
        x
    };
    let f2 = || -> i32 {
        x
    };
    let a = f1(); -- 11
    let b = f2(); -- MUST be 10 per docs/comptime/index.md:188!
    a * 10i32 + b
}

pub fn main() -> i32 {
    const r: i32 = test_two_lambdas();
    r
}
```

### Repro 2: Comptime Closure Silently Capturing Active `self` Value-Ref
File: `tmp/formals/deep-audit/round-84a05d05/w8_probes/comptime_closure_self_ref_divergence.fl`
```flurry
struct Counter {
    pub val: i32,
}

impl Counter {
    pub pure comptime fn bump_via_closure(self) -> i32 {
        let f = || -> i32 {
            self.val = self.val + 1i32;
            self.val
        };
        let a = f();
        let b = f();
        a + b
    }
}

pure comptime fn run_test() -> i32 {
    var c = Counter { val: 10i32 };
    let _ = c.bump_via_closure();
    c.val
}

pub fn main() -> i32 {
    const out: i32 = run_test();
    out
}
```

### Formal Z3 Counterexample
Script: `tmp/formals/deep-audit/round-84a05d05/verify_w8_soundness.py`
```text
[Issue 0085: Two separate comptime lambdas alias capture cell] sat [f1_x_after_call = 11,
 f2_x_actual = 11,
 f2_x_expected = 10,
 cells_aliased_by_frame_and_local = True]
```

---

## Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current` (`dev@84a05d05`) and clean sysroot `tmp/formals/deep-audit/round-84a05d05/library`:

- **Expected**:
  - Repro 1: `a == 11`, `b == 10`, exit code **`120`** (each lambda gets its own independent by-value capture cell; copying a single closure value `let g = f1;` shares `f1`'s `LiveClosure` handle and therefore its cells, whereas evaluating a second lambda literal `let f2 = || ...` allocates fresh capture cells!).
  - Repro 2: rejected at comptime evaluation (`E2503`) because an active `self` value-reference cannot escape into a closure snapshot (`docs/comptime/index.md:5,228`).
- **Actual**:
  - Repro 1: `luna check` exits `0`; `run O0` exits **`121`** (`b == 11`, illegally sharing `f1`'s cell!).
  - Repro 2: `luna check` exits `0`; `run O0/O2` exits **`10`** (silently snapshots `self` instead of rejecting active value-ref capture).

---

## Root Cause & Recommended Fix

In both `compiler/comptime_vm/src/vm.rs:2105–2143` (Tier 0) and `compiler/comptime_vm/src/vm_tier1.rs:1445–1475` (Tier 1):
1. Remove the `(frame_idx, cap.binding)` lookup in `shared_capture_cells` when constructing a new `LiveClosure`: each evaluation of `ExprView::Closure` MUST allocate a fresh `Arc::new(parking_lot::Mutex::new(frozen))` for each capture (aliases of the *same* closure value already share the same `LiveClosure` index `cl_idx` in `self.closures`, so calling `f1` twice or via `let g = f1; g();` naturally shares `f1`'s cells while two distinct lambdas `f1`, `f2` stay completely isolated per `docs/comptime/index.md:188`!).
2. Before freezing a captured local in `ExprView::Closure`, check whether the raw local binding in the current frame is an active `ComptimeSlots` receiver/value-reference (`LocalBinding::SlotRef(...)`); if so, reject with a comptime error ("cannot capture active comptime `self` value-reference in closure snapshot") per `docs/comptime/index.md:5,228`.
