# Issue 0209: `std.sync` `MpscSender.try_send` & `MpmcSender.try_send` Drop ZST `T` on Send, Causing 100%-Safe Double-Drop on Recv/Drop

- **Severity**: Sev-0 (100%-safe double-drop of every zero-sized `Drop` value sent through `Mpsc` or `Mpmc` channels)
- **Status**: Resolved — `std.sync.channel` ZST `try_send`/`try_recv`/drop fix (`library/std/sync/channel.fl`) and `bitvec_opt::combinator_fusion` `ModEq` `|modulus| == 1` guard (`cac142b4`) both landed on `dev`.
- **Affected Subsystem**:
  - `library/std/sync/channel.fl:463-469` (`MpscSender.try_send`), `546` (`MpscReceiver.try_recv`), `247-251` (`mpsc_drop_shared`)
  - `library/std/sync/channel.fl:839-845` (`MpmcSender.try_send`), `917` (`MpmcReceiver.try_recv`), `720-725` (`mpmc_drop_shared`)
  - Bonus minor compiler-library panic: `compiler/bitvec_opt/src/combinator_fusion.rs:408` (`x.rem_euclid(*modulus)` panics on `i64::MIN.rem_euclid(-1)`)

## Authoritative Contract

- `docs/resource-management/once-clone-copy.md` & `docs/resource-management/drop-elaboration.md`: Every affine (`Once`) value with a `Drop` implementation must be dropped **at most once** (and exactly once on normal move/receive/channel-drop paths). Sending a value into a channel transfers ownership without dropping it.
- `library/std/sync/channel.fl:21-22`:
  > `drops remaining unconsumed affine T payloads cleanly when the final endpoint drops.`

## Root Cause Analysis

Look at `library/std/sync/channel.fl:463-474` (`MpscSender.try_send`):
```flurry
        let tail = chan_ring_index(st.head.*, st.len.*, st.cap.*);
        if Type.size_of(T) != 0 {
            unsafe {
                builtin.mem.raw_write(slot_addr_at<T>(st.buf_addr.*, tail), value);
            }
        } else {
            retire_value(value);   -- BUG: DROPS `value` ON SEND!
        }
        let cur_len = st.len.*;
        st.len.* = builtin.mem.checked_add_usize(cur_len, 1) match { ... };
```
And the exact same bug in `MpmcSender.try_send` (`library/std/sync/channel.fl:839-850`):
```flurry
        if Type.size_of(T) != 0 {
            unsafe {
                builtin.mem.raw_write(slot_addr_at<T>(st.buf_addr.*, tail), value);
            }
        } else {
            retire_value(value);   -- BUG: DROPS `value` ON SEND!
        }
```

Here `retire_value` is `use builtin.mem.drop as retire_value;` (`channel.fl:2`) — it **executes `T.drop` immediately inside `try_send`**!
Yet `st.len` is STILL incremented by 1! Subsequently:
1. When the receiver calls `try_recv()` (`channel.fl:546` / `917`), it executes `let item = unsafe { builtin.mem.raw_read(T, slot_addr_at<T>(st.buf_addr.*, head)) }` and returns a fabricated `T` to the caller, which runs `T.drop` a **second time**!
2. Or if the channel is dropped while the ZST item is still queued, `mpsc_drop_shared` (`channel.fl:249-250`) / `mpmc_drop_shared` (`channel.fl:722-723`) calls `raw_read(T, ...)` and `retire_value(elem)` — again running `T.drop` a **second time**!

Thus, sending `N` zero-sized `Drop` tokens through either `mpsc_channel` or `mpmc_channel` executes `Drop` **`2 * N` times** in 100%-safe code!

## Minimal Self-Contained Repro

File: `tmp/formals/deep-audit/round-84a05d05/w64_wave4/w64_1a_channel_zst_double_drop.fl`

```flurry
use std.sync.atomics.{AtomicOrdering, AtomicU64, static_atomic_u64};
use std.sync.{mpsc_channel, mpmc_channel, Send};

static MPSC_DROPS: AtomicU64 = static_atomic_u64(0u64);
static MPMC_DROPS: AtomicU64 = static_atomic_u64(0u64);

struct ZstDropMpsc {}
impl Send for ZstDropMpsc {}
impl Drop for ZstDropMpsc {
    fn drop(*self) { let _ = MPSC_DROPS.fetch_add(1u64, AtomicOrdering.acq_rel); }
}

struct ZstDropMpmc {}
impl Send for ZstDropMpmc {}
impl Drop for ZstDropMpmc {
    fn drop(*self) { let _ = MPMC_DROPS.fetch_add(1u64, AtomicOrdering.acq_rel); }
}

pub fn main() -> i32 {
    do {
        let (tx, rx) = mpsc_channel<ZstDropMpsc>();
        tx.try_send(ZstDropMpsc {})! { _ => return 90, };
        let v = rx.try_recv()! { _ => return 91, };
        let _ = v;
    };
    do {
        let (tx2, rx2) = mpmc_channel<ZstDropMpmc>(4usize);
        tx2.try_send(ZstDropMpmc {})! { _ => return 92, };
        let v2 = rx2.try_recv()! { _ => return 93, };
        let _ = v2;
    };
    let d1 = MPSC_DROPS.load(AtomicOrdering.acquire);
    let d2 = MPMC_DROPS.load(AtomicOrdering.acquire);
    (d1 * 10u64 + d2).as(i32)
}
```

- **Expected**: `CHECK=0`, `BUILD=0`, exits `11` (`MPSC_DROPS == 1`, `MPMC_DROPS == 1`).
- **Actual on `dev@ba924ba9`**: `CHECK=0`; `luna build` hits Issue `0208` (`TrySendErr<ZstDrop*>` `i8` GEP crash), and once `0208` is fixed, `channel.fl:468` & `844` execute `2` drops each (exiting `22`).

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w64_wave4/verify_w64_soundness.py`:
- `retire_value(value)` on send + `raw_read` on recv/drop yields `total_drops = 2 != created = 1` (`SAT`).
- Replacing `retire_value(value)` with `builtin.mem.forget(value)` restores exact 1:1 Drop conservation (`UNSAT`).

## Recommended Fix

1. In `library/std/sync/channel.fl:468` (`MpscSender.try_send`) and `library/std/sync/channel.fl:844` (`MpmcSender.try_send`), replace `retire_value(value);` with **`builtin.mem.forget(value);`** so ownership of the zero-sized value is transferred into the channel's logical count without prematurely running `T.drop`.
2. (Secondary hardening in `compiler/bitvec_opt/src/combinator_fusion.rs:408`): Guard `i64::MIN.rem_euclid(-1)` (`if *modulus == 0 { Ok(false) } else if *modulus == -1 { Ok(0 == *rem) } else { ... }`) so `StreamPred::ModEq` cannot panic on `(i64::MIN, -1)`.
