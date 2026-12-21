# Issue 0132: `Rc.as_ptr`/`Rc.with_ref` Safe Shared-Mutable-Pointer Heap UAF and `Arc.get_mut` + `Arc.clone` Cross-Thread Data Race & UAF

- **Severity**: **Sev-0 (Critical Memory-Safety / Data-Race Soundness Bug)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` on `sound/fixes@99431fc7` (`luna-s1-w5`, `--sysroot library-s1-w5`)
- **Affected Subsystem**:
  - `library/std/mem/rc.fl` (`Rc.as_ptr` L122–125, `Rc.with_ref` L127–130, `Rc.clone` L65–79)
  - `library/std/mem/arc.fl` (`Arc.clone` L152–165, `Arc.get_mut` L240–250)

## Authoritative `docs/` Citations
- `docs/resource-management/memory-views.md` & `docs/resource-management/memory-effects.md`: Safe APIs MUST preserve memory-view soundness (`E7302`) so that no safe operation can invalidate or deallocate backing storage while another live view/pointer still dereferences it; any operation that transitions unique ownership into shared ownership or invalidates a view MUST declare `outcomes kill(...)` on the affected view.
- `docs/resource-management/pointers.md`: In Flurry, `*T` permits mutation (`p.* = ...`). Therefore safe APIs MUST NOT hand out writable `*T` to shared reference-counted storage unless exclusivity (`strong_count == 1`) is enforced for the entire duration the `*T` remains live.
- `library/std/mem/arc.fl:16–19` explicitly documents this exact invariant for `Arc`:
  > *"Because Flurry `*T` permits mutation, `ArcRef<T>` intentionally withholds direct `*T` access in safe code and exposes only read-only value operations... Escaping to a raw `*T` requires `unsafe { view.as_ptr() }`."*

## Summary
Two related shared-ownership soundness holes in `std.mem.{Rc, Arc}` allow 100% safe Flurry code (zero `unsafe`) to trigger deterministic single-threaded heap use-after-free and cross-thread data races / heap UAF:

### Defect A: `Rc.as_ptr` and `Rc.with_ref` expose writable `*T` to aliased `Rc<T>` storage (`library/std/mem/rc.fl:122–130`)
Unlike `Arc` (which uses a read-only `ArcRef<T>` view and marks `as_ptr`/`with_ref` `unsafe`), `Rc<T>` exposes safe:
```flurry
pub fn as_ptr(*self) -> &self.pointee() *T
pub fn with_ref(*self, f: %c fn(*T) -> R) -> &self.pointee() R
```
When `r2 = r1.clone()`, both `r1` and `r2` point to the same physical `RcBox<T>`, yet Flurry's local memory-view analysis tracks `r1.pointee()` and `r2.pointee()` as independent locals. Writing through `r2.as_ptr()` (`r2.as_ptr().* = Box<i32>.new(22)` or `r2.as_ptr().push(...)`) frees `T`'s interior heap allocation while incrementing only `r2`'s generation; pointers or slices derived from `r1.as_ptr()` or `r1.with_ref(...)` remain statically valid (`E7302` never fires) and dereference freed/reclaimed heap memory.

### Defect B: `Arc.clone` omits `outcomes kill(self.pointee())`, letting `Arc.get_mut()`'s mutable `*T` survive into shared multithreaded use (`library/std/mem/arc.fl:152–165, 240–250`)
`Arc.get_mut(*self) -> &self.pointee() ?*T` checks `strong.load(acquire) == 1` at the moment of the call and hands out a safe mutable `*T`. However, `Arc.clone(*self)` increments `strong` from `1` to `2` **without** declaring `outcomes kill(self.pointee())`. Consequently, safe code can obtain `p = a.get_mut()`, immediately call `let a2 = a.clone()`, send `a2` to another OS thread via `thread.spawn`, and concurrently overwrite `p.* = ...` (even freeing a `Vec<i32>`'s backing heap buffer) while Thread 2 reads `a2.get()` / `a2.as_ref().as(Eq).eq(...)`.

## Minimal Self-Contained Repros

### Repro A1: Safe heap UAF via `Rc<Box<i32>>.as_ptr()` (`t1_rc_uaf_box.fl`)
```flurry
use std.prelude.*;
use std.mem.Rc;

fn main() -> i32 {
    let r1 = Rc<Box<i32>>.new(Box<i32>.new(10));
    let r2 = r1.clone();
    let p_box = r1.as_ptr();
    let p_val = p_box.as_ptr();
    r2.as_ptr().* = Box<i32>.new(22);
    let a = Box<i32>.new(88);
    let b = Box<i32>.new(88);
    let c = Box<i32>.new(88);
    let d = Box<i32>.new(88);
    let got = p_val.*;
    let _ = a.as_ptr().* + b.as_ptr().* + c.as_ptr().* + d.as_ptr().*;
    got
}
```

### Repro A2: Safe heap UAF via `Rc<Vec<i32>>.as_ptr()` (`t2_rc_uaf_vec.fl`)
```flurry
use std.prelude.*;
use std.mem.Rc;

fn main() -> i32 {
    let r1 = Rc<Vec<i32>>.new(Vec<i32>.new());
    let r2 = r1.clone();
    r1.as_ptr().push(10);
    r1.as_ptr().push(20);
    let sl = r1.as_ptr().as_slice();
    var i: i32 = 0;
    while i < 64 {
        r2.as_ptr().push(i);
        i = i + 1;
    }
    var spray = Vec<i32>.new();
    var j: i32 = 0;
    while j < 16 {
        spray.push(77);
        j = j + 1;
    }
    let got = sl[0usize].*;
    let _ = spray.len();
    got
}
```

### Repro A3: Safe heap UAF via `Rc<Box<i32>>.with_ref(...)` (`t10_rc_with_ref_uaf.fl`)
```flurry
use std.prelude.*;
use std.mem.Rc;

fn main() -> i32 {
    let r1 = Rc<Box<i32>>.new(Box<i32>.new(10));
    let r2 = r1.clone();
    r1.with_ref(|p_box| {
        let p_val = p_box.as_ptr();
        r2.as_ptr().* = Box<i32>.new(22);
        let a = Box<i32>.new(88);
        let b = Box<i32>.new(88);
        let c = Box<i32>.new(88);
        let d = Box<i32>.new(88);
        let got = p_val.*;
        let _ = a.as_ptr().* + b.as_ptr().* + c.as_ptr().* + d.as_ptr().*;
        got
    })
}
```

### Repro B: Safe cross-thread heap UAF / data race via `Arc.get_mut()` + `Arc.clone()` (`t3d_arc_vec_race_once.fl`)
```flurry
use std.prelude.*;
use std.mem.Arc;
use std.sync.thread;

fn main() -> i32 {
    var v0 = Vec<i32>.new();
    v0.push(1);
    v0.push(2);
    var a = Arc<Vec<i32>>.new(v0);
    let p? = a.get_mut() else { return 1; };
    let a2 = a.clone();
    let h! = thread.spawn(|| -> i32 {
        var cmp_v = Vec<i32>.new();
        cmp_v.push(1);
        cmp_v.push(2);
        let cmp_a = Arc<Vec<i32>>.new(cmp_v);
        var hits: i32 = 0;
        var i: i32 = 0;
        while i < 50 {
            if a2.as_ref().as(Eq).eq(cmp_a.as_ref().ref) {
                hits = hits + 1;
            }
            i = i + 1;
        }
        hits
    }) else { return 2; };
    var nv = Vec<i32>.new();
    nv.push(99);
    p.* = nv;
    let _ = h.join();
    42
}
```

## Exact Expected vs Actual Output
Commands run against `tmp/formals/deep-audit/luna-current` (`luna-s1-w5`) with `--sysroot tmp/formals/deep-audit/library-s1-w5 --cache-dir tmp/formals/deep-audit/cache-s1-w5`:

| Repro | Expected | Actual `check` | Actual `-O0` run | Actual `-O2` run |
|---|---|---|---|---|
| `t1_rc_uaf_box.fl` | Compile error (no safe writable `*T` on aliased `Rc`) | **exit 0** | **exit 88** (reclaimed heap UAF; expected 10) | **exit 88** (reclaimed heap UAF) |
| `t2_rc_uaf_vec.fl` | Compile error (no safe writable `*T` on aliased `Rc`) | **exit 0** | **exit 0** (freed Vec buffer; expected 10) | **exit 0** (freed Vec buffer) |
| `t10_rc_with_ref_uaf.fl` | Compile error | **exit 0** | **exit 88** (reclaimed heap UAF) | **exit 88** (reclaimed heap UAF) |
| `t3b_arc_get_mut_race.fl` | `E7302` rejecting `p.*` after `a.clone()` | **exit 0** | **exit 42** (concurrent unsync write+read) | — |
| `t3d_arc_vec_race_once.fl` | `E7302` rejecting `p.* = nv` after `a.clone()` | **exit 0** | **exit 42** (concurrent cross-thread `Vec` free + read!) | **exit 42** |

## Formal Verification (Z3)
Modeled in `tmp/formals/deep-audit/round-84a05d05/w28/verify_w28_soundness.py`:
- `0132A Rc.as_ptr aliased clone safe UAF`: **SAT** (`box_addr_r1 == box_addr_r2`, `gen_r1_before == gen_r1_after`, `inner_freed = True`).
- `0132B Arc.get_mut + Arc.clone unsynchronized cross-thread race/UAF`: **SAT** (`sc_get_mut = 1`, `sc_after_clone = 2`, `p_valid = True`, `t1_writes_p = True`, `t2_reads_shared = True`).
- Fixed contract (unique-only `get_mut` + `clone` declares `kill(self.pointee())`): **UNSAT**.

## Root Cause & Recommended Fix
1. **`library/std/mem/rc.fl`**:
   - Mirror `Arc`'s safe design: introduce a read-only `RcRef<T>` (with `get`, `clone_value`, `Eq`, `Debug`, `Display`, `unsafe as_ptr`), expose `Rc.as_ref(*self) -> &self.pointee() RcRef<T>`, `Rc.with_view`, and unique-only `Rc.get_mut(*self) -> &self.pointee() ?*T` (checking `strong == 1`), and mark `Rc.as_ptr` and `Rc.with_ref` `pub unsafe fn`.
   - Declare `outcomes read(self) and read(.heap) and write(.heap) and kill(self.pointee())` on `Rc.clone(*self)` (so any live `Rc.get_mut()` pointer is immediately invalidated by `E7302` when a second clone is created).
2. **`library/std/mem/arc.fl`**:
   - Declare `outcomes read(self) and read(.heap) and write(.heap) and kill(self.pointee()) and system()` on `Arc.clone(*self)` (or split a dedicated `mut_pointee()` view for `Arc.get_mut()` that `Arc.clone(*self)` kills, so read-only `ArcRef` views can optionally remain valid across `clone` while any mutable `get_mut()` pointer is strictly invalidated via `E7302`).
