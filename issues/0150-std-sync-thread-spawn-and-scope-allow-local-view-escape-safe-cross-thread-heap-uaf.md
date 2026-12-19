# Issue 0150: `std.sync.thread` (`spawn`, `spawn_with`, `ThreadBuilder`, `ThreadScope`, `thread.scope`) Allows Local Memory Views to Escape Across OS Threads — 100% Safe Cross-Thread Heap Use-After-Free (`O0=88 | O2=88`)

- **Severity**: **Sev-0** (100% safe cross-thread heap use-after-free across **every** safe thread-spawning API in `std.sync.thread`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` (reproduced on `sound/fixes@90d3e8f2` / `luna-s1-w7`, `--sysroot library-s1-w7`)
- **Affected Subsystem**:
  - `library/std/sync/thread.fl:731-755` (`ThreadBuilder.spawn`, `ThreadBuilder.spawn_with`)
  - `library/std/sync/thread.fl:982-1006` (`ThreadScope.new`, `ThreadScope.spawn`, `ThreadScope.spawn_with`)
  - `library/std/sync/thread.fl:1253-1304` (`spawn`, `spawn_with`, `scope`)
  - `library/std/sync/marker.fl:93-94` (`impl Send for str {}`) and `library/std/mem/arc.fl:97-98` (`impl Send for ArcRef<T>`)

---

## Authoritative Semantics

- **`docs/resource-management/memory-effects.md:35, 42, 57`**:
  - `connect(src, .external)` is Flurry's authoritative memory-effect contract for functions that store a value (or closure capturing views) into external/global/cross-thread storage that may outlive the caller's stack frame.
  - When a callee declares `outcomes ... and connect(arg, .external)` (or `connect(body, .external)`), `fcu_verify` (`compiler/fcu_verify/src/memory_effects.rs:7458-7529`) rejects passing any pointer, view (`str`, `ArcRef<T>`), or closure capturing a local view with `E7306: local address escapes scope`.
- **`docs/resource-management/index.md`**:
  - Safe Flurry code must never allow a background OS thread to dereference a memory view (`ArcRef<T>`, `str`, etc.) after the owning local (`Arc<T>`, `String`, etc.) has been dropped and deallocated.
  - A scoped-thread guard whose safety relies on joining child threads in `Drop` must neither be publicly constructible and `forget`-able (`builtin.mem.forget(sc)`) nor permit spawning views of locals that drop *before* the scope's join barrier executes.

---

## Minimal Self-Contained Repros

### Repro A: `thread.spawn_with` Cross-Thread `ArcRef<i32>` Heap UAF (`O0=88 | O2=88`, expected `10` or `E7306`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w34a/t6_spawn_with_arcref_uaf.fl`:

```flurry
use std.mem.{Arc, ArcRef};
use std.sync.thread;
use std.sync.thread.ThreadJoinHandle;
use std.time.Duration;

fn spawn_dangling_arc() -> ?ThreadJoinHandle<i32> {
    let a = Arc<i32>.new(10);
    let view: ArcRef<i32> = a.as_ref();
    let h = thread.spawn_with(view, |v: ArcRef<i32>| -> i32 {
        thread.sleep(Duration.from_millis(40u64));
        v.get()
    }) match {
        h! => h,
        error _ => return null,
    };
    -- `a` is DROPPED & FREED here while the spawned OS thread still holds `view`!
    h
}

fn main() -> i32 {
    let h? = spawn_dangling_arc() else { return 1; };
    let sp1 = Arc<i32>.new(88);
    let sp2 = Arc<i32>.new(88);
    let sp3 = Arc<i32>.new(88);
    let sp4 = Arc<i32>.new(88);
    let res = h.join() match {
        v! => v,
        error _ => 2,
    };
    let _ = sp1.get() + sp2.get() + sp3.get() + sp4.get();
    res
}
```

### Repro B: `thread.spawn` Closure Capturing Local `ArcRef<i32>` (`O0=88 | O2=88`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w34a/t7c_spawn_closure_arcref_uaf.fl`:

```flurry
use std.mem.{Arc, ArcRef};
use std.sync.thread;
use std.sync.thread.ThreadJoinHandle;
use std.time.Duration;

fn spawn_dangling_closure() -> ?ThreadJoinHandle<i32> {
    let a = Arc<i32>.new(10);
    let view: ArcRef<i32> = a.as_ref();
    let h = thread.spawn(|| -> i32 {
        thread.sleep(Duration.from_millis(40u64));
        view.get()
    }) match {
        h! => h,
        error _ => return null,
    };
    h
}

fn main() -> i32 {
    let h? = spawn_dangling_closure() else { return 1; };
    let sp1 = Arc<i32>.new(88);
    let sp2 = Arc<i32>.new(88);
    let sp3 = Arc<i32>.new(88);
    let sp4 = Arc<i32>.new(88);
    let res = h.join() match {
        v! => v,
        error _ => 2,
    };
    let _ = sp1.get() + sp2.get() + sp3.get() + sp4.get();
    res
}
```

### Repro C: Canonical `std.sync.thread.scope(|sc| ...)` Cross-Thread Heap UAF Without `forget` (`O0=88 | O2=88`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w34a/t23b_canonical_thread_scope_spray_uaf.fl`:

```flurry
use std.mem.{Arc, ArcRef};
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};
use std.sync.thread;
use std.sync.thread.ThreadScope;
use std.time.Duration;

static OBSERVED: AtomicU64 = static_atomic_u64(0u64);

fn main() -> i32 {
    thread.scope(|sc: *ThreadScope| {
        let a = Arc<i32>.new(10);
        let view = a.as_ref();
        let _ = sc.spawn_with(view, |v: ArcRef<i32>| -> i32 {
            thread.sleep(Duration.from_millis(40u64));
            let val = v.get();
            OBSERVED.store(val.as(u64), AtomicOrdering.seq_cst);
            val
        });
        builtin.mem.drop(a);
        let sp1 = Arc<i32>.new(88);
        let sp2 = Arc<i32>.new(88);
        let sp3 = Arc<i32>.new(88);
        let sp4 = Arc<i32>.new(88);
        thread.sleep(Duration.from_millis(80u64));
        let _ = sp1.get() + sp2.get() + sp3.get() + sp4.get();
    });
    OBSERVED.load(AtomicOrdering.seq_cst).as(i32)
}
```

### Additional Verified Variants (All `check=0`, Zero `unsafe`)
- **`t21_thread_builder_spawn_arcref_uaf.fl`**: `ThreadBuilder.new().spawn_with(a.as_ref(), ...)` -> **`O0=88 | O2=88`**.
- **`t22_thread_scope_forget_uaf.fl`**: `var sc = ThreadScope.new(); ... builtin.mem.forget(sc);` (classic `std::thread::scoped` leakpocalypse!) -> **`O0=88 | O2=88`**.
- **`t5_spawn_with_local_str_uaf.fl`** & **`t7_spawn_closure_captures_str_uaf.fl`**: passing/capturing `s.as_str()` (`str` from a dropped local `String`) across `thread.spawn_with` / `thread.spawn` -> **`check=0`**, compiles and executes reading freed `String` buffer!

---

## Expected vs Actual Output

### Expected
- Every repro above MUST be rejected at compile time with **`E7306`** (local address/view escapes scope via external/thread storage) or **`E7302`** (view invalidated before thread scope join).

### Actual (on `luna-s1-w7` / `sound/fixes@90d3e8f2`)
```text
t6_spawn_with_arcref_uaf.fl:               check=0 | O0=88 | O2=88  (expected 10 / E7306!)
t7c_spawn_closure_arcref_uaf.fl:           check=0 | O0=88 | O2=88  (expected 10 / E7306!)
t21_thread_builder_spawn_arcref_uaf.fl:    check=0 | O0=88 | O2=88  (expected 10 / E7306!)
t22_thread_scope_forget_uaf.fl:            check=0 | O0=88 | O2=88  (expected 10 / E7306!)
t23b_canonical_thread_scope_spray_uaf.fl:  check=0 | O0=88 | O2=88  (expected 10 / E7306!)
t5_spawn_with_local_str_uaf.fl:            check=0 | executes reading freed String buffer!
t7_spawn_closure_captures_str_uaf.fl:      check=0 | executes reading freed String buffer!
```

---

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w34a/verify_w34a_soundness.py`:
- **SAT (unsound)**: `view_ref_local = True`, `has_connect_external = False`, `t_drop_owner = 10 < t_thread_read = 50 < t_scope_join = 60` => accepted without `E7306` while child thread reads freed storage.
- **UNSAT (soundness restored)**: enforcing `connect(arg/body, .external)` (and `connect(arg/body, self)` + forbidding `forget` on `ThreadScope`) makes `t_thread_read > t_drop_owner && !rejected_e7306` unsatisfiable.

---

## Root Cause Analysis

1. **Missing `outcomes connect(..., .external)` on all unscoped thread-spawning functions (`library/std/sync/thread.fl:731, 745, 1253, 1266`)**:
   - `ThreadBuilder.spawn`, `ThreadBuilder.spawn_with`, `thread.spawn`, and `thread.spawn_with` accept `body: %c fn() -> T` or `arg: Arg` **by value** and write them into a heap-allocated `ThreadStartBox` handed to `pthread_create` via `unsafe { builtin.mem.raw_write(...) }`.
   - None of them declare `outcomes ... and connect(body, .external)` / `connect(arg, .external)`.
   - Because `str` (`marker.fl:93`) and `ArcRef<T>` (`arc.fl:97`) implement `Send` even though they are borrowed memory views (`&s.buffer() str`, `&a.pointee() ArcRef<T>`), and `fcu_verify`'s implicit container-store fallback (`memory_effects.rs:7801-7885`) only fires when a `*self` pointer target exists, `fcu_verify` sees **zero** escape edge and permits arbitrary local views (and closures capturing them) to outlive their owners on another OS thread.
2. **Double soundness hole in `ThreadScope` (`library/std/sync/thread.fl:982-1006, 1294-1304`)**:
   - **Hole 2a**: `ThreadScope.spawn` / `ThreadScope.spawn_with` omit `outcomes ... and connect(body, self)` / `connect(arg, self)` (and in `thread.scope(|sc| { ... })`, `sc` is passed as a parameter `*ThreadScope` whose `Drop` join happens *outside* `f`, AFTER `f`'s locals like `a` have already dropped!). Even with `connect(arg, self)`, any local declared inside `f` would then properly trigger `E7306` (escaping into parameter `sc`), while outer locals declared *before* `thread.scope` would be safely kept alive until `thread.scope` finishes joining — **provided** `ThreadScope` cannot be leaked!
   - **Hole 2b**: `ThreadScope.new()` (`L982`) is `pub fn` and `ThreadScope` is only affine (`Once`), NOT `Linear` (and not restricted to private construction inside `thread.scope`). Thus `builtin.mem.forget(sc)` skips `ThreadScope.drop()` completely and leaks running child threads holding references to dropped stack/heap owners!

---

## Recommended Fix

1. **Declare `connect(..., .external)` on all unscoped thread-spawn APIs in `library/std/sync/thread.fl`**:
   - On `ThreadBuilder.spawn` and `thread.spawn`: add `outcomes ... and connect(body, .external) and system()`.
   - On `ThreadBuilder.spawn_with` and `thread.spawn_with`: add `outcomes ... and connect(arg, .external) and system()`.
   - Verify that `fcu_verify`'s `FootprintKind::Connect` -> `.external` check (`memory_effects.rs:7458-7529`) catches **both** direct views (`ArcRef<T>`, `str`) passed as `arg` AND closures capturing local views (`|| { view.get() }`, `|| { ... s.as_str() ... }`) passed as `body`!
2. **Fix `ThreadScope` soundness in `library/std/sync/thread.fl`**:
   - Make `ThreadScope.new()` **private** (non-`pub`), so user code can only obtain `*ThreadScope` inside `thread.scope(|sc| ...)` and can never own or `builtin.mem.forget(sc)` a `ThreadScope` value!
   - Declare `outcomes ... and connect(body, self) and system()` on `ThreadScope.spawn` and `outcomes ... and connect(arg, self) and system()` on `ThreadScope.spawn_with` (plus `kill`/mutation as needed for `self.children`), so:
     - Locals declared *inside* `thread.scope`'s callback `f` cannot escape into `sc` (`E7306`, because `sc` is a parameter outliving `f`'s locals).
     - Locals declared *outside* `thread.scope` ARE safely borrowable across scoped threads and remain alive until `thread.scope` finishes joining `s` on exit!
   - (Alternatively, if `ThreadScope` is intended to forbid non-`'static` borrows altogether, declare `connect(..., .external)` on `ThreadScope.spawn*` as well.)
3. **Verify `fcu_verify` closure-capture `connect(body, .external)` enforcement**:
   - Ensure that when `body` is a closure capturing a local view (like `t7c_spawn_closure_arcref_uaf.fl`), `arg_deps` of `body` contains the captured local's `ResourceOrigin::Local(l)` dependency so `connect(body, .external)` reliably emits `E7306`.
4. **Regression tests**:
   - Add negative `E7306` tests for all 7 repros (`t5`, `t6`, `t7`, `t7c`, `t21`, `t22`, `t23b`) and positive tests ensuring owned `Send` values (`i32`, `Arc<i32>`, `String`, `Box<i32>`) still spawn and join cleanly.
