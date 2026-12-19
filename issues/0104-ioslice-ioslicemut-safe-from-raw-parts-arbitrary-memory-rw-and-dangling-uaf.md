# Issue 0104: `IoSlice`/`IoSliceMut` Expose Safe `from_raw_parts` and Untracked `from_slice`/`from_str`, Enabling 100%-Safe Arbitrary Process Memory Read/Write and Dangling Heap UAF via `read_vectored`/`write_vectored`

- **Severity**: Sev-0 (100%-safe arbitrary process memory write and arbitrary process memory read + safe dangling heap UAF)
- **Status**: Resolved on branch `swarm/fix-stdlib` (commit `68ba0b9f`, merged to `dev@59fa191b`) — backed `IoSlice`/`IoSliceMut` with `Slice<u8>` (preserving `iovec` ABI and view reachability), kept `from_raw_parts` `unsafe fn`, and removed raw `str` fat-pointer reinterpretation in `IoSlice.from_str`.
- **Affected Subsystem**:
  - `library/std/io/vectored.fl:11-83` (`IoSlice` & `IoSliceMut` definitions and constructors)
  - `library/std/fs/file.fl:152-162` (`File.{write_vectored, write_all_vectored, read_vectored}`)
  - `library/std/net/socket.fl:381-391, 804-815` (`TcpStream` & `UnixStream` vectored I/O methods)

## Authoritative Specification

- `docs/program-verification/safety.md` & `docs/resource-management/reachability.md`:
  - Safe Flurry functions MUST uphold memory safety for all possible inputs without relying on caller-maintained raw pointer invariants.
  - Any function that constructs a raw-address buffer descriptor trusted by downstream `unsafe` syscalls (`readv`/`writev`) MUST either be `unsafe fn` or enforce lifetime reachability (`&slice` / `&text`) and valid writable/readable access invariants.
  - Safe views referencing backing memory (`Slice<u8>`, `str`) MUST carry `&src` reachability and implement `AsCell` so they cannot outlive or observe freed backing buffers.

## Minimal Self-Contained Repros

### Repro A — 100%-Safe Arbitrary Process Memory Overwrite (`p1a_ioslice_arb_write.fl`)

Uses safe `Box.address()` + safe `IoSliceMut.from_raw_parts(addr, len)` + safe `UnixStream.read_vectored` to overwrite a live `Box<u64>` (or any stack/heap/global address in the process) from `11` to `99` with zero `unsafe`:

```flurry
use std.io.{IoSlice, IoSliceMut};
use std.net.UnixStream;
use std.collections.Vec;
use std.mem.Box;

pub fn main() -> i32 {
    var target = Box<u64>.new(11u64);
    let target_addr = target.address();

    let (a, b) = UnixStream.pair() match {
        p! => p,
        error _ => return 1,
    };
    var send_buf = Vec<u8>.new();
    send_buf.push(99u8);
    send_buf.push(0u8);
    send_buf.push(0u8);
    send_buf.push(0u8);
    send_buf.push(0u8);
    send_buf.push(0u8);
    send_buf.push(0u8);
    send_buf.push(0u8);
    let _ = a.write(send_buf.as_slice()) match {
        n! => n,
        error _ => return 2,
    };

    var iovs = Vec<IoSliceMut>.new();
    iovs.push(IoSliceMut.from_raw_parts(target_addr, 8usize));
    let _ = b.read_vectored(iovs.as_slice()) match {
        n! => n,
        error _ => return 3,
    };

    target.get().as(i32)
}
```

### Repro B — 100%-Safe Dangling Heap Read via `IoSlice.from_str` (`p1b_ioslice_dangling_uaf.fl`)

```flurry
use std.io.IoSlice;
use std.net.UnixStream;
use std.collections.Vec;
use std.string.String;

fn make_dangling_iov() -> IoSlice {
    var s = String.from_str("AAAAAAAAAAAAAAAA");
    IoSlice.from_str(s.as_str())
}

pub fn main() -> i32 {
    let iov = make_dangling_iov();
    var iovs = Vec<IoSlice>.new();
    iovs.push(iov);
    var churn = String.from_str("ZZZZZZZZZZZZZZZZ");
    let (a, b) = UnixStream.pair() match {
        p! => p,
        error _ => return 1,
    };
    let _ = a.write_vectored(iovs.as_slice()) match {
        n! => n,
        error _ => return 2,
    };
    var out = Vec<u8>.new();
    var i: usize = 0;
    while i < 16 {
        out.push(0u8);
        i = i + 1;
    }
    let _ = b.read(out.as_slice()) match {
        n! => n,
        error _ => return 3,
    };
    let _ = churn.len();
    out.get(0usize) match {
        v? => v.as(i32),
        null => 4,
    }
}
```

## Expected vs Actual Output

- **Expected**:
  - Repro A: `luna check` MUST reject calling `IoSliceMut.from_raw_parts` outside `unsafe` (and `IoSlice.from_raw_parts` outside `unsafe`).
  - Repro B: `luna check` MUST reject returning `IoSlice` referencing local `s` with `E7306`.
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` = `luna-s1-w12`, `--sysroot tmp/formals/deep-audit/library-s1-w12`):
  - `p1a_ioslice_arb_write.fl`: `luna check` **exit 0**; O0 exit **`99`** | O2 exit **`99`** (arbitrary heap memory silently overwritten via kernel `readv` with zero `unsafe`!).
  - `p1b_ioslice_dangling_uaf.fl`: `luna check` **exit 0**; O0 exit **`90`** (`'Z'`) | O2 exit **`90`** (`'Z'`) (kernel `writev` read freed & reallocated `String` heap buffer!).
  - Formal Z3 proof in `tmp/formals/deep-audit/round-84a05d05/verify_w15_soundness.py` (T4, T5 PASS).

## Root Cause Analysis

1. `IoSlice.from_raw_parts(addr: usize, len: usize) -> Self` (`vectored.fl:19`) and `IoSliceMut.from_raw_parts(addr: usize, len: usize) -> Self` (`vectored.fl:64`) are declared as **safe** `pub pure fn`, yet `File.{write_vectored, write_all_vectored, read_vectored}` (`file.fl:152-162`) and `TcpStream`/`UnixStream` vectored methods (`socket.fl:381-391`) are **safe** `pub fn`s that pass the `IoSlice`/`IoSliceMut` array directly into `unsafe { write_vectored_fd / read_vectored_fd }` (`unix.writev` / `unix.readv`), trusting every `(iov_base, iov_len)` pair to be valid, live, and (for `IoSliceMut`) writable memory.
2. `IoSlice.from_slice(slice: Slice<u8>) -> Self` (`vectored.fl:23`), `IoSlice.from_str(text: str) -> Self` (`vectored.fl:27`), and `IoSliceMut.from_slice(slice: Slice<u8>) -> Self` (`vectored.fl:68`) store raw `usize` addresses with **no `&slice`/`&text` reachability annotation** and **no `AsCell` implementation** on `IoSlice`/`IoSliceMut`, so the memory-effect verifier treats them as plain integer structs and allows them to escape dropped or reallocated backing buffers.

## Recommended Fix

1. Mark `IoSlice.from_raw_parts` and `IoSliceMut.from_raw_parts` as `pub unsafe pure fn`.
2. Implement `AsCell` for both `IoSlice` and `IoSliceMut` (exposing `slice_view(ptr_from_addr<u8>(self.iov_base), self.iov_len)` or equivalent `MemoryView`) and annotate:
   - `pub fn from_slice(slice: Slice<u8>) -> &slice Self`
   - `pub fn from_str(text: str) -> &text Self`
   - `pub fn IoSliceMut.from_slice(slice: Slice<u8>) -> &slice Self`
   (and ensure `IoSliceMut` cannot be constructed from read-only views once read-only vs writable views are distinguished per `DR-0009` / Issue `0098`).
3. Ensure `File`/`TcpStream`/`UnixStream` vectored I/O methods validate the `MemoryView` carried by every `IoSlice`/`IoSliceMut` element in `bufs` (including when stored in a `Vec<IoSlice>` via container provenance, cf. Issue `0102`).
