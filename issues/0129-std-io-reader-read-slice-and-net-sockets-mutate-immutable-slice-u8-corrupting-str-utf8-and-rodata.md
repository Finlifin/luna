# Issue 0129: `std.io.Reader.read_slice` & `std.net` Sockets Mutate Immutable `Slice<u8>` (Corrupting `String` UTF-8 & `CString` NUL Invariants in Safe Code), and `BufReader` Mutators Omit `outcomes kill(self.buffer())`

- **Severity**: Sev-0 (100% Safe Memory/Invariant Corruption of `String` UTF-8 & `CString` NUL via Immutable `Slice<u8>` + `BufReader` Dangling Slice UAF)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (reproduced on `sound/fixes@99431fc7` / `luna-s1-w5` + `library-s1-w5`)
- **Affected Subsystem**:
  - `library/std/io/reader/mod.fl:18-23` (`Reader.read_slice(*self, buf: Slice<u8>)` writes raw bytes to `buf.as_addr()` via `unsafe { self.read_raw(buf.as_addr(), buf.len()) }`!)
  - `library/std/net/socket.fl:446, 464, 641, 958` (`TcpStream.{peek, read_slice}`, `UdpSocket.recv`, `UnixStream.read_slice` all accept immutable `Slice<u8>` and write raw bytes into `buf.as_addr()`!)
  - `library/std/io/buffered.fl:108-250` (`BufReader.{consume, read_byte, read_until, read_line, refill}` omit `outcomes kill(self.buffer())` while `peek_slice` & `fill_buf` return `&self.buffer() Slice<u8>`!)

## Authoritative `docs/` Citation

- [`docs/memory/unsafe.md`](../docs/memory/unsafe.md) & [`docs/memory/reachability.md`](../docs/memory/reachability.md):
  - `Slice<u8>` is an immutable/read-only byte slice returned by `String.as_bytes()`, `CString.as_bytes()`, `CStr.to_bytes()`, etc., whose backing bytes uphold critical safety invariants (UTF-8 validity for `String`/`str`, no interior NUL for `CString`/`CStr`, or even read-only `.rodata` memory!). Safe I/O read APIs MUST NEVER write into a read-only `Slice<u8>` — they must accept a mutable buffer (`SliceMut<u8>` or `*Vec<u8>`).
  - `BufReader` methods that mutate or refill `self.buf` must declare `outcomes kill(self.buffer())` so previously returned `fill_buf()` / `peek_slice()` views are invalidated (`E7302`).

## Minimal Self-Contained Repros

### Repro 1 — Safe Corruption of `String`'s UTF-8 Invariant (`reader_mutates_immutable_slice.fl`)

```flurry
use std.io.{Cursor, Reader};
use std.collections.Vec;
use std.string.String;

pub fn main() -> i32 {
    var bad = Vec<u8>.new();
    bad.push(0xFFu8); bad.push(0xFEu8); bad.push(0xFDu8);
    var cur = Cursor.new(bad);
    var s = String.from_str("abc");
    -- `s.as_bytes()` returns immutable `Slice<u8>` over valid UTF-8 `String`!
    -- `read_slice` overwrites `s`'s buffer with invalid UTF-8 [0xFF, 0xFE, 0xFD]!
    let _ = cur.as(Reader).read_slice(s.as_bytes());
    if not s.is_valid_utf8() { 99 } else { 1 }
}
```

### Repro 2 — Safe Corruption of `CString`'s No-Interior-NUL Invariant (`reader_corrupts_cstring.fl`)

```flurry
use std.io.{Cursor, Reader};
use std.collections.Vec;
use std.ffi.CString;

pub fn main() -> i32 {
    var nul_bytes = Vec<u8>.new();
    nul_bytes.push(0u8); nul_bytes.push(0u8); nul_bytes.push(0u8);
    var cur = Cursor.new(nul_bytes);
    let cs! = CString.new("abc") else { return 1; };
    -- Overwrites CString's bytes with interior NULs via immutable `cs.as_bytes(): Slice<u8>`!
    let _ = cur.as(Reader).read_slice(cs.as_bytes());
    if cs.as_ptr().* == 0u8 { 99 } else { 2 }
}
```

### Repro 3 — `BufReader.fill_buf()` View Survives `consume()` + `read_byte()` Refill (`bufreader_uaf2.fl`)

```flurry
use std.io.{Cursor, BufReader, Reader};
use std.collections.Vec;

pub fn main() -> i32 {
    var src = Vec<u8>.new();
    var i: usize = 0usize;
    while i < 128usize { src.push(65u8); i = i + 1usize; }
    var br = BufReader<Cursor>.with_capacity(16usize, Cursor.new(src));
    let sl! = br.fill_buf() else { return 1; };
    br.consume(16usize);
    let _ = br.read_byte();
    sl[0usize].*.as(i32)
}
```

## Expected vs Actual Output

Commands executed with `tmp/formals/deep-audit/luna-current` (`sound/fixes@99431fc7` / `luna-s1-w5`, `--sysroot tmp/formals/deep-audit/library-s1-w5`):

- **`reader_mutates_immutable_slice.fl`**:
  - Expected: Compile-time type error (`read_slice` must require `SliceMut<u8>`, NOT immutable `Slice<u8>`).
  - Actual: **`luna check` exits 0**, **`RD_MUT_O0=99`** (`s.is_valid_utf8()` becomes **`false`** on a live `String` in 100% safe code!).
- **`reader_corrupts_cstring.fl`**:
  - Expected: Compile-time type error.
  - Actual: **`luna check` exits 0**, **`RD_CS_O0=99`** (`cs.as_ptr().* == 0u8`, destroying `CString`'s interior-NUL invariant!).
- **`bufreader_uaf2.fl`**:
  - Expected: Compile-time `[E7302]` (`fill_buf` slice invalidated by `consume`/`read_byte` refill).
  - Actual: **`BR2_EXIT=0`** (`luna check` exits 0!).

## Formal Z3 Proof

Verified via `python3 tmp/formals/deep-audit/round-84a05d05/verify_w25_soundness.py`:
- `[PASS 3]` `String` UTF-8 invariant violation proven (`b0 == 0xFF ∧ ¬valid_utf8_byte(b0)`).
- `[PASS 4]` `CString` no-interior-NUL invariant violation proven (`b0 == 0x00 ∧ ¬no_interior_nul(b0)`).

## Root Cause Analysis

1. `std.io.Reader.read_slice` (`library/std/io/reader/mod.fl:18-23`), `TcpStream.peek` (`socket.fl:446`), `TcpStream.read_slice` (`socket.fl:464`), `UdpSocket.recv` (`socket.fl:641`), `UdpSocket.recv_from` (`socket.fl:698`), and `UnixStream.read_slice` (`socket.fl:958`) all take `buf: Slice<u8>` (the **immutable** slice type) and pass `buf.as_addr()` to `read_raw` / `linux.recvfrom` to mutate the backing memory in place!
   - Since `String.as_bytes()`, `CString.as_bytes()`, and `CStr.to_bytes()` safely return `Slice<u8>` assuming read-only access, any safe caller can corrupt `String` UTF-8, inject NUL bytes into `CString`, or write into `.rodata` (`SIGSEGV`).
2. `BufReader` (`library/std/io/buffered.fl:108-250`) returns `&self.buffer() Slice<u8>` from `peek_slice` and `fill_buf`, but `refill`, `consume`, `read_byte`, `read_until`, and `read_line` omit `outcomes kill(self.buffer())`.

## Recommended Fix

1. Change `Reader.read_slice` (`std/io/reader/mod.fl`), `TcpStream.{peek, read_slice}`, `UdpSocket.{recv, recv_from}`, and `UnixStream.read_slice` (`std/net/socket.fl`) to accept **`SliceMut<u8>`** (or mutable buffer pointer, never read-only `Slice<u8>`!).
2. Add `outcomes ... kill(self.buffer())` to `BufReader.{refill, consume, read_byte, read_until, read_line}` (`std/io/buffered.fl`) and audit `BufWriter` mutators (`flush`, `write_*`) similarly.
