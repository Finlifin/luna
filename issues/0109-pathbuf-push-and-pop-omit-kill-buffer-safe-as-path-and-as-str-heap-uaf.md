# Issue 0109: Second-Order Bypass of Issues 0073/0082 — `std.path.PathBuf.{push, pop}` Omit `outcomes kill(self.buffer())`, Enabling 100%-Safe Heap UAF on `PathBuf.as_path()` and `PathBuf.as_str()`

- **Severity**: Sev-0 (100%-safe heap use-after-free in `std.path.PathBuf` at both `-O0` and `-O2`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open on `luna-s1-w34` (`sound/fixes@24530a89`)
- **Affected Subsystem**:
  - `library/std/path/path.fl:412-414` (`PathBuf.push(*self, part: str)` omits `where outcomes modify(self) and kill(self.buffer())`)
  - `library/std/path/path.fl:440-450` (`PathBuf.pop(*self)` mutates/truncates `self.inner` without `outcomes kill(self.buffer())`)

## Authoritative Specification

- `docs/resource-management/memory-effects.md:151-176`:
  - Any mutating container method that may reallocate, shrink, or invalidate the backing heap buffer returned by a `&self.buffer()` view method (`PathBuf.as_str`, `PathBuf.as_path`, `PathBuf.parent`, `PathBuf.file_name`, `PathBuf.file_stem`, `PathBuf.extension`) MUST declare `where outcomes modify(self) and kill(self.buffer())` so outstanding views are rejected with `E7302` after mutation.

## Minimal Self-Contained Repros

### Repro A — `PathBuf.as_path()` + `PathBuf.push()` Safe Heap UAF (`pathbuf_as_path_push_uaf.fl`)

```flurry
use std.path.PathBuf;
use std.string.String;

pub fn main() -> i32 {
    var pb = PathBuf.from_str("AAAAAAAAAAAAAAAA");
    let p = pb.as_path();
    var i: i32 = 0;
    while i < 64 {
        pb.push("BBBBBBBBBBBBBBBB");
        i = i + 1;
    }
    var churn = String.from_str("ZZZZZZZZZZZZZZZZ");
    let _ = churn.len();
    p.as_str().byte(0u64) match {
        b? => b.as(i32),
        null => 1,
    }
}
```

### Repro B — `PathBuf.as_str()` + `PathBuf.push()` Safe Heap UAF (`pathbuf_as_str_push_uaf.fl`)

```flurry
use std.path.PathBuf;
use std.string.String;

pub fn main() -> i32 {
    var pb = PathBuf.from_str("AAAAAAAAAAAAAAAA");
    let s = pb.as_str();
    var i: i32 = 0;
    while i < 64 {
        pb.push("BBBBBBBBBBBBBBBB");
        i = i + 1;
    }
    var churn = String.from_str("ZZZZZZZZZZZZZZZZ");
    let _ = churn.len();
    s.byte(0u64) match {
        b? => b.as(i32),
        null => 1,
    }
}
```

## Expected vs Actual Output

- **Expected**: `luna check` MUST reject both programs with `[E7302] Error: use of invalidated memory view: backing storage of local `pb` may have been reallocated or killed`.
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` = `luna-s1-w34`, `--sysroot tmp/formals/deep-audit/library-s1-w34`):
  - `pathbuf_as_path_push_uaf.fl`: `luna check` **exit 0**; O0 exit **`90` (`'Z'`)** | O2 exit **`90` (`'Z'`)** (reads freed & reallocated heap buffer from `churn`!)
  - `pathbuf_as_str_push_uaf.fl`: `luna check` **exit 0**; O0 exit **`90` (`'Z'`)** | O2 exit **`90` (`'Z'`)**!
  - Formal Z3 proof in `tmp/formals/deep-audit/round-84a05d05/verify_w16_soundness.py` (T6 PASS).

## Root Cause Analysis

`PathBuf` exposes six view methods annotated with `&self.buffer()` (`as_str`, `as_path`, `parent`, `file_name`, `file_stem`, `extension` at `library/std/path/path.fl:384-438`), where `buffer(*self)` delegates to `self.inner.buffer()`. However, `PathBuf.push` (`path.fl:412`) and `PathBuf.pop` (`path.fl:440`) are `pub fn` methods lacking `where outcomes modify(self) and kill(self.buffer())`. Because `fcu_verify` checks cross-module `pub fn` calls strictly against their declared `ContractData` (`driver.rs:612`), callers see no `kill(self.buffer())` effect on `pb.push(...)` or `pb.pop()`, allowing dangling `Path` and `str` views to read freed heap memory.

## Recommended Fix

Add `where outcomes modify(self) and kill(self.buffer())` to `PathBuf.push` (`library/std/path/path.fl:412`) and `PathBuf.pop` (`library/std/path/path.fl:440`), and audit any other `pub fn` container wrappers across `std` that forward mutating calls to an inner `String`/`Vec`/`HashMap` without re-declaring `outcomes kill(self.buffer())`.
