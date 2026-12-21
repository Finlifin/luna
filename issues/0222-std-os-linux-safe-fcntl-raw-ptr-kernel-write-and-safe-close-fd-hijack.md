# Issue 0222: `std.os.linux.fcntl` Allows 100%-Safe Kernel-Assisted Raw Memory Writes (`F_GETLK`) and Safe `close(fd)` Enables Owned `File` FD Hijacking / Double-Close

- **Severity**: Sev-0 (100%-safe arbitrary kernel-assisted memory overwrite / heap buffer overflow via `std.os.linux.fcntl`, plus 100%-safe I/O-safety / owned-fd hijacking via `std.os.linux.close` & `std.os.unix.close`)
- **Status**: Resolved on branch `swarm/fix-stdlib` (commit `7c229ef1`, merged to `dev@59fa191b`) — gated `std.os.linux.{fcntl, close}` and `std.os.unix.close` behind `pub unsafe fn` and migrated internal/package/test call sites.
- **Affected Subsystem**:
  - `library/std/platform/linux.fl`:
    - line 622 (`pub fn fcntl(fd: i32, cmd: i32, arg: u64) -> i64` — NOT `unsafe`!)
    - line 928 (`pub fn close(fd: i32) -> i64` — NOT `unsafe`!)
  - `library/std/platform/unix.fl`:
    - line 57 (`pub fn close(fd: i32) -> !IoErr void` — NOT `unsafe`!)
  - `library/std/lib.fl`:
    - lines 168–425 (re-exports `std.os.linux.{fcntl, close}` and `std.os.unix.close` as safe public APIs)

## Authoritative Semantics (`docs/`)
- Flurry's `unsafe` boundary requires that any operation accepting a raw memory address (`usize`/`u64`) for kernel/DMA reads or writes — or violating ownership of an affine OS handle (`File`, `TcpStream`, `UdpSocket`) via arbitrary raw descriptor closure — MUST be `unsafe` (just as `mmap`, `munmap`, `read_raw`, `write_raw`, `readv`, `writev`, `from_raw_fd` are already marked `unsafe`).

## Root Cause Analysis

1. **Unchecked raw-pointer kernel syscall `fcntl` exposed as safe (`library/std/platform/linux.fl:622`)**:
   ```flurry
   pub fn fcntl(fd: i32, cmd: i32, arg: u64) -> i64 {
       inline if build.target.is_linux() and build.target.is_arch(.x86_64) {
           unsafe { X86.syscall3'intrinsic(SYS_FCNTL, i32_arg(fd), i32_arg(cmd), arg).as(i64) }
       } ...
   }
   ```
   Several Linux `fcntl` commands (`F_GETLK = 5`, `F_SETLK = 6`, `F_SETLKW = 7`, `F_OFD_GETLK = 36`, `F_GETOWN_EX = 16`, `F_SETOWN_EX = 15`) treat `arg: u64` as a **raw userspace pointer** (`struct flock *`, 32 bytes on x86-64). Calling `linux.fcntl(fd, 5, addr)` from 100%-safe code causes the Linux kernel to read and **write 32 bytes directly to `addr`** (`copy_to_user`). Passing ANY `u64` address (e.g., `buf.as_addr().as(u64)` of a 1-byte `Vec<u8>`, or `s.as_bytes_addr().as(u64)` of a live `String`!) triggers a **32-byte kernel-assisted heap buffer overflow or live `String` corruption with ZERO `unsafe`**!

2. **Raw descriptor `close(fd)` exposed as safe (`linux.fl:928`, `unix.fl:57`)**:
   Safe user code can obtain `let fd1 = f1.as_raw_fd();` from an owned `std.fs.File`, call `std.os.linux.close(fd1)` (or `std.os.unix.close(fd1)`), open a new `File` `f2` which the OS assigns the **exact same fd number `fd1`**, and then dropping `f1` silently closes `f2`'s active file descriptor (`f2.sync_all()` fails with `EBADF`) — a classic I/O-safety / fd-reuse hijacking vulnerability in 100%-safe code!

## Formal Verification (Z3 SMT Proof)
Script: `tmp/formals/deep-audit/round-84a05d05/w69_wave9/verify_w69_soundness.py`
```text
[PASS] 0222 (safe linux.fcntl raw-ptr kernel OOB write): SAT witness confirmed (32B write into 8B buffer)
```

## Minimal Self-Contained Repro (100% Safe Flurry, ZERO `unsafe`)
File: `tmp/formals/deep-audit/round-84a05d05/w69_wave9/w69_4a_linux_safe_fcntl_and_close_pwn.fl`
```flurry
use std.os.linux;
use std.fs.File;
use std.collections.Vec;

pub fn main() -> i32 {
    let f1 = File.create_str("/tmp/fl_w69_fcntl.tmp") match {
        f! => f,
        error _ => return 1,
    };
    let fd1 = f1.as_raw_fd();

    var buf = Vec<u8>.new();
    var i: usize = 0usize;
    while i < 64usize { buf.push(0u8); i = i + 1usize; }
    let _ = buf.set(0usize, 1u8); -- l_type = F_WRLCK (1)

    -- 1. 100%-SAFE kernel-assisted raw memory write via `linux.fcntl(fd, F_GETLK=5, addr)`!
    let rc = linux.fcntl(fd1, 5, buf.as_addr().as(u64));
    let after0 = buf.get(0usize) match { v? => v, null => 99u8 };

    -- 2. 100%-SAFE premature close of owned `File` fd -> fd-reuse hijacking!
    let c_rc = linux.close(fd1);
    let f2 = File.create_str("/tmp/fl_w69_fcntl2.tmp") match {
        f! => f,
        error _ => return 2,
    };
    let fd2 = f2.as_raw_fd();
    builtin.mem.drop(f1); -- Closes `f2`'s active fd!
    let f2_broken = f2.sync_all() match { _! => false, error _ => true };
    let _ = f2;

    if rc == 0i64 and after0 == 2u8 and c_rc == 0i64 and fd2 == fd1 and f2_broken {
        42
    } else {
        after0.as(i32)
    }
}
```

## Exact Observed vs Expected Output
Command run against `tmp/formals/deep-audit/luna-s1-wave18 --sysroot tmp/formals/deep-audit/library-s1-wave18`:
- **Expected**: `std.os.linux.fcntl` (with untyped `arg: u64`) and `std.os.linux.close` / `std.os.unix.close` require `unsafe`.
- **Actual**: **`CHECK=0 | O0=42 | O2=42`** (`rc == 0`, kernel overwrote `buf[0]` from `1` to `2` (`F_UNLCK`), `fd2 == fd1`, and `drop(f1)` closed `f2`'s active fd causing `f2.sync_all()` to fail with `EBADF`!).

## Recommended Fix
1. Mark `std.os.linux.fcntl` as `pub unsafe fn fcntl(...)` (and expose typed safe helpers only for integer-only `cmd`s like `F_GETFD`/`F_SETFD`/`F_GETFL`/`F_SETFL`, or struct-typed `flock` wrappers).
2. Mark raw-fd-closing functions `std.os.linux.close` and `std.os.unix.close` as `pub unsafe fn close(fd: i32)` (matching `File.from_raw_fd` and Rust's I/O safety contract — closing an arbitrary integer fd violates ownership of live `File`/`TcpStream`/`UdpSocket` handles).
3. Audit the remaining raw-fd wrappers in `library/std/platform/{linux.fl, linux_net.fl, unix.fl}` (`ftruncate`, `lseek`, `shutdown`, `write_str`, `read_byte` on arbitrary integer `fd`) against Flurry's I/O safety boundary.
