# Issue 0151: All Four `std.sync` Channel Types (`oneshot`, `mpsc`, `mpmc`, `broadcast`) Allow Local Memory Views to Outlive Their Owners — 100% Safe Single-Threaded Heap Use-After-Free (`O0=88 | O2=88`)

- **Severity**: **Sev-0** (100% safe single-threaded AND cross-thread heap use-after-free across ALL four `std.sync` channels: `oneshot`, `mpsc`, `mpmc`, `broadcast`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` (reproduced on `sound/fixes@90d3e8f2` / `luna-s1-w7`, `--sysroot library-s1-w7`)
- **Affected Subsystem**:
  - `library/std/sync/channel.fl:468` (`MpscSender.send`, plus `try_send`)
  - `library/std/sync/channel.fl:826` (`MpmcSender.send`, plus `try_send`)
  - `library/std/sync/channel.fl:1131` (`OneshotSender.send(self, value: T)` — by-value `self`!)
  - `library/std/sync/channel.fl:1435` (`BroadcastSender.send`)
  - `compiler/fcu_verify/src/memory_effects.rs:7801-7885` (implicit `classify_container_store` heuristic only fires on `*self` pointer targets and only connects `value` to `tx`, never to the paired `rx` or `.external`)

---

## Authoritative Semantics

- **`docs/resource-management/memory-effects.md:35, 42, 57`**:
  - A channel splits a single shared heap queue into two (or more) independent handles `(tx, rx)` that have independent lifetimes and may live in different scopes or OS threads.
  - Sending a value into a channel transfers it into shared external storage readable through `rx` even after `tx` is dropped or unused. Therefore, sending a local-borrowed memory view (`ArcRef<T>`, `str` from a local `String`, etc.) into a channel MUST be prevented (`outcomes ... and connect(value, .external)` -> `E7306`), because dropping the view's owner leaves a dangling pointer inside the channel for `rx.recv()`!

---

## Minimal Self-Contained Repros

### Repro A: `oneshot.Sender.send(self, value)` Cross-Function Heap UAF (`check=0`, `O0=88 | O2=88`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w34a/t9_oneshot_send_arcref_uaf.fl`:

```flurry
use std.mem.{Arc, ArcRef};
use std.sync.oneshot;

fn send_dangling_arc(tx: oneshot.Sender<ArcRef<i32>>) {
    let a = Arc<i32>.new(10);
    let view = a.as_ref();
    let _ = tx.send(view);
    -- `a` is DROPPED & FREED right here while `view` sits inside the oneshot channel!
}

fn main() -> i32 {
    let (tx, rx) = oneshot.channel<ArcRef<i32>>();
    send_dangling_arc(tx);
    let sp1 = Arc<i32>.new(88);
    let sp2 = Arc<i32>.new(88);
    let sp3 = Arc<i32>.new(88);
    let res = rx.recv() match {
        v! => v.get(),
        error _ => 2,
    };
    let _ = sp1.get() + sp2.get() + sp3.get();
    res
}
```

### Repro B: `mpsc.Sender.send(*self, value)` Same-Function Heap UAF (`check=0`, `O0=88 | O2=88`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w34a/t24_mpsc_declare_a_first_uaf.fl`:

```flurry
use std.mem.{Arc, ArcRef};
use std.sync.mpsc;

fn main() -> i32 {
    let a = Arc<i32>.new(10);
    let (tx, rx) = mpsc.channel<ArcRef<i32>>();
    let _ = tx.send(a.as_ref());
    -- Drop `a` immediately! `rx` has NO dependency on `a`, and `tx` is not used again!
    builtin.mem.drop(a);
    let sp1 = Arc<i32>.new(88);
    let sp2 = Arc<i32>.new(88);
    let sp3 = Arc<i32>.new(88);
    let res = rx.recv() match {
        v! => v.get(),
        error _ => 2,
    };
    let _ = sp1.get() + sp2.get() + sp3.get();
    res
}
```

### Repro C & D: Identical Safe Heap UAF on `mpmc` (`t25`) and `broadcast` (`t26`) (`check=0`, `O0=88 | O2=88`)
Saved at:
- `tmp/formals/deep-audit/round-84a05d05/w34a/t25_mpmc_declare_a_first_uaf.fl` (`mpmc.channel<ArcRef<i32>>(4usize)` -> **`check=0 | O0=88 | O2=88`**)
- `tmp/formals/deep-audit/round-84a05d05/w34a/t26_broadcast_declare_a_first_uaf.fl` (`broadcast.channel<ArcRef<i32>>(4usize)` -> **`check=0 | O0=88 | O2=88`**)
- `tmp/formals/deep-audit/round-84a05d05/w34a/t27b_mpsc_str_drop_s_uaf.fl` (`mpsc.channel<str>()` + `s.as_str()` + `drop(s)` -> **`check=0`**, reads freed `String` buffer!)

---

## Expected vs Actual Output

### Expected
- Every repro above MUST be rejected at compile time with **`E7306`** (local view/address cannot escape into channel external storage) or **`E7302`**.

### Actual (on `luna-s1-w7` / `sound/fixes@90d3e8f2`)
```text
t9_oneshot_send_arcref_uaf.fl:       check=0 | O0=88 | O2=88  (expected 10 / E7306!)
t24_mpsc_declare_a_first_uaf.fl:     check=0 | O0=88 | O2=88  (expected 10 / E7306!)
t25_mpmc_declare_a_first_uaf.fl:     check=0 | O0=88 | O2=88  (expected 10 / E7306!)
t26_broadcast_declare_a_first_uaf.fl:check=0 | O0=88 | O2=88  (expected 10 / E7306!)
t27b_mpsc_str_drop_s_uaf.fl:         check=0 | executes reading freed String buffer!
```

---

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w34a/verify_w34a_soundness.py`:
- **SAT (unsound)**: `t_send = 1 < t_drop_a = 2 < t_rx_recv = 3`, `tx_used_after_drop = False`, `connect_to_tx_only = True`, `connect_to_external = False` => accepted without `E7302`/`E7306` while `rx.recv()` dereferences freed memory.
- **UNSAT (soundness restored)**: declaring `connect(value, .external)` on all channel `send`/`try_send` methods makes `t_rx_recv > t_drop_a && !rejected` unsatisfiable.

---

## Root Cause Analysis

1. **None of the four channel implementations in `library/std/sync/channel.fl` declare `outcomes ... and connect(value, .external)`** on their `send` / `try_send` methods, even though every one of them writes `value` into a type-erased heap-allocated shared control block (`shared_addr: usize`) via `unsafe { builtin.mem.raw_write(...) }` that is independently readable through any `Receiver` handle!
2. **Why `oneshot.Sender.send` (`channel.fl:1131`) fails even across functions (`Repro A`)**:
   - `oneshot.Sender.send(self, value: T)` takes `self` **by value** (not `*self`).
   - `fcu_verify`'s implicit container-store fallback (`compiler/fcu_verify/src/memory_effects.rs:7801-7885`) only inspects `*T` pointer parameters as container targets, so it records **no** `Connect` edge at all for `oneshot.Sender.send`.
3. **Why `mpsc` / `mpmc` / `broadcast` fail in the same function (`Repros B–D`)**:
   - Because `mpsc`/`mpmc`/`broadcast` `send(*self, value: T)` takes `*self`, `fcu_verify`'s fallback only connects `value`'s view dependency onto the local `tx` — **never** onto the paired local `rx` or `.external`!
   - When `a` is declared before `(tx, rx)`, `tx` drops before `a` at scope exit; calling `builtin.mem.drop(a)` explicitly after `tx.send(a.as_ref())` invalidates `tx` (which is never used again!), leaving `rx` completely untracked so `rx.recv()` silently extracts and dereferences the dangling `ArcRef<i32>` / `str`!

---

## Recommended Fix

1. **Declare `outcomes ... and connect(value, .external)` on ALL channel send methods in `library/std/sync/channel.fl`**:
   - `MpscSender.try_send` and `MpscSender.send`
   - `MpmcSender.try_send` and `MpmcSender.send`
   - `OneshotSender.send`
   - `BroadcastSender.send`
   - (Include the full memory footprint — `read`/`write`/`.heap`/`system()` — consistent with `0142`!)
   - With `connect(value, .external)`, `fcu_verify` (`memory_effects.rs:7458-7529`) immediately rejects sending ANY local-borrowed view (`ArcRef<T>`, `str` from local `String`, etc.) into any channel with `E7306`, while still allowing owned `Send` values (`i32`, `Arc<T>`, `Box<T>`, `String`, static string literals `"hello"` whose root is `.constant`) cleanly!
2. **Audit other split-handle / type-erased `raw_write` sinks in `library/std/`**:
   - Check `std.runtime` / async task spawners (`TaskGroup.spawn`, executor queues) for the exact same missing `connect(..., .external)` gap!
3. **Regression tests**:
   - Add negative `E7306` tests for all 5 repros (`t9`, `t24`, `t25`, `t26`, `t27b`), plus positive tests confirming owned `Arc<i32>`, `String`, and string-literal `str` (`"ok"`) still send and receive cleanly through all four channels.
