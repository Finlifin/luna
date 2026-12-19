# Issue 0141: `IoSliceMut.from_slice(Slice<u8>)` + `File.read_vectored` Mutates Immutable `Slice<u8>` (Safe `String` UTF-8 & `CString` Corruption) and `VecDeque.swap` Missing `kill(self.buffer())`

- **Severity**: **Sev-0 (Critical Memory-Safety & Invariant Soundness Bug — Safe `String` UTF-8 Corruption)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` on `sound/fixes@f43fa7a2` (`luna-s1-w6`, `--sysroot library-s1-w6`)
- **Affected Subsystem**:
  - `library/std/io/vectored.fl:118–120` (`IoSliceMut.from_slice(slice: Slice<u8>) -> &slice Self`)
  - `library/std/fs/file.fl:160–162` (`File.read_vectored(*self, bufs: Slice<IoSliceMut>)`)
  - `library/std/collections/vec_deque.fl:321–338` (`VecDeque.swap(*self, a: usize, b: usize)`)

## Authoritative `docs/` Citations
- `library/builtin/types/slice.fl` & `issues/0129`: `Slice<u8>` is a read-only/immutable byte view (returned by `String.as_bytes()`, `str.as_bytes()`, `CString.as_bytes()`, etc.). Safe APIs MUST NOT construct a writable I/O buffer (`IoSliceMut`) from an immutable `Slice<u8>` or mutate bytes behind it (doing so corrupts `String`'s UTF-8 invariant, `CString`'s interior-NUL invariant, or triggers `EFAULT`/crash on `.rodata` string literals).
- `docs/resource-management/memory-views.md` & `docs/resource-management/memory-effects.md`: Mutating container methods (`VecDeque.swap`) that overwrite element slots in-place MUST declare `outcomes ... and kill(self.buffer())` so previously obtained read-only views (`dq.as_slices()`) cannot observe silent mutation.

## Summary
1. **Defect A — `IoSliceMut.from_slice(Slice<u8>)` (`library/std/io/vectored.fl:118–120`)** (companion to `0129`):
   ```flurry
   pub fn from_slice(slice: Slice<u8>) -> &slice Self {
       IoSliceMut { iov_base: slice.as_addr(), iov_len: slice.len() }
   }
   ```
   `IoSliceMut.from_slice` is a safe `pub fn` that extracts the raw address of an **immutable `Slice<u8>`** (such as `String.as_bytes()`) and wraps it in a writable `IoSliceMut` for `File.read_vectored` (`readv(2)`). Passing a 4-byte file containing `\xFF\xFE\x00\xFF` overwrites a live `String`'s backing buffer with invalid UTF-8 and interior NUL bytes in **100% safe Flurry (zero `unsafe`)**!
2. **Defect B — `VecDeque.swap` (`library/std/collections/vec_deque.fl:321–338`)**:
   Unlike `VecDeque.{replace, set, pop_front, pop_back, clear, push_front, push_back}` (all of which declare `outcomes ... and kill(self.buffer())`), `VecDeque.swap` omits `outcomes` completely. Holding `let sl = dq.as_slices();` across `dq.swap(0usize, 1usize);` passes `luna check` (exit 0) and reads the mutated element (`20` instead of `10`) through the supposedly immutable `VecDequeSlice`.

## Minimal Self-Contained Repros

### Repro A: 100%-Safe `String` UTF-8 & NUL Corruption via `IoSliceMut.from_slice` (`x8_ioslicemut_corrupt_string.fl`)
*(Assuming `/tmp/bad_utf8.bin` contains the 4 bytes `0xFF 0xFE 0x00 0xFF`.)*
```flurry
use std.prelude.*;
use std.fs.File;
use std.io.IoSliceMut;

fn main() -> i32 {
    var s = String.from_str("ABCD");
    let f! = File.open_str("tmp/formals/deep-audit/round-84a05d05/w30_extra/bad_utf8.bin") else { return 1; };
    -- Safe construction of writable IoSliceMut from immutable String.as_bytes()!
    let iov = IoSliceMut.from_slice(s.as_bytes());
    var arr = [iov];
    let n! = f.read_vectored(arr.as_slice()) else { return 2; };
    let b0 = s.as_bytes()[0usize].*;
    let b2 = s.as_bytes()[2usize].*;
    if n == 4usize and b0 == 255u8 and b2 == 0u8 { 99 } else { 10 }
}
```

### Repro B: `VecDeque.swap` Silently Mutates Live `VecDequeSlice` (`x5_vecdeque_swap_while_sliced.fl`)
```flurry
use std.prelude.*;
use std.collections.VecDeque;

fn main() -> i32 {
    var dq = VecDeque<i32>.new();
    dq.push_back(10);
    dq.push_back(20);
    let sl = dq.as_slices();
    let _ = dq.swap(0usize, 1usize);
    sl.get(0usize) match {
        v? => v,
        null => 0,
    }
}
```

## Exact Expected vs Actual Output
Commands run against `tmp/formals/deep-audit/luna-current` (`luna-s1-w6`, `sound/fixes@f43fa7a2`) with `--sysroot tmp/formals/deep-audit/library-s1-w6 --cache-dir tmp/formals/deep-audit/cache-s1-w6`:

| Repro | Expected | Actual `check` | Actual `-O0` run | Actual `-O2` run |
|---|---|---|---|---|
| `x8_ioslicemut_corrupt_string.fl` | Compile error (`IoSliceMut` must not wrap immutable `Slice<u8>`) | **exit 0** | **exit 99** (`String` overwritten with `0xFF,0xFE,0x00,0xFF`!) | **exit 99** |
| `x5_vecdeque_swap_while_sliced.fl` | `E7302` invalidating `sl` on `dq.swap` | **exit 0** | **exit 20** (mutated through `VecDequeSlice`!) | **exit 20** |

## Formal Verification (Z3)
Modeled in `tmp/formals/deep-audit/round-84a05d05/w30/verify_w30_soundness.py`:
- `0141 IoSliceMut.from_slice(String.as_bytes()) corrupts UTF-8 safely`: **SAT**.

## Root Cause & Recommended Fix
1. **`library/std/io/vectored.fl:118–120`** (align with `0129` / `DR-0012`):
   - `IoSliceMut.from_slice(Slice<u8>)` MUST NOT be a safe constructor from immutable `Slice<u8>`. Either require a mutable byte buffer (`*Array<u8, N>`, `*Vec<u8>`, or a dedicated `SliceMut<u8>`), or mark `IoSliceMut.from_slice` `pub unsafe fn` until `SliceMut<u8>` exists!
2. **`library/std/collections/vec_deque.fl:321–338`**:
   - Add `outcomes modify(self) and read(.heap) and write(.heap) and kill(self.buffer()) and kill(.heap) and system()` to `VecDeque.swap`, matching `VecDeque.replace` / `VecDeque.set` (L342, L359).
