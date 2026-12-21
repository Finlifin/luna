# Issue 0293: `PatView::Or` Never Resets `active_wild_drops` Flags on Failed Alternative — 100%-Safe Live `Vec<u64>` Use-After-Free (`O0/O2=99`) and Double-Drop / Double-Free (`O0/O2=21`)

- **Severity**: **Sev-0** (100%-safe deterministic heap Use-After-Free & double-free on `std.collections.Vec<u64>` and arbitrary `Drop` values at BOTH `-O0` and `-O2`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `52709122`. Originally: `Open` (reproduced on `luna-s1-astra2` / `dev@f5b1ca64`, `--sysroot library-s1-astra2`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/llvm_emit.rs:6180-6280` (`IirInstView::Match` allocates one shared `arm_wild_list` across all alternatives of a `PatView::Or` arm)
  - `compiler/fcu_iir/src/llvm_emit.rs:10507-10511` (`collect_wild_drop_targets` collects wildcards from every `Or` alternative into the same arm list)
  - `compiler/fcu_iir/src/llvm_emit.rs:10756-10766` (`PatView::Wild` sets `wild_drop_flg = 1` eagerly during matching of nested patterns like `_?`, `E.a(_)`, `_!`)
  - `compiler/fcu_iir/src/llvm_emit.rs:11662-11701` (`PatView::Or` branches to `or_next` on alternative failure WITHOUT resetting any `wild_drop_flg` slots written by the failed alternative!)

---

## Authoritative Specification

- **`docs/resource-management/drop-elaboration.md` & `docs/control-flow/pattern-matching/index.md`**:
  - In an `or`-pattern `p1 or p2 => body`, if alternative `p1` fails to match and matching backtracks to `p2`, NO sub-value matched by `p1` may be considered consumed or scheduled for wildcard drop.
  - Every owned `Drop` sub-value of the scrutinee MUST be dropped **at most once** and **never** while still owned by a live binding in the winning alternative `p2`.

---

## Minimal Self-Contained Repros

### Repro A — 100%-Safe Live `Vec<u64>` Heap Use-After-Free + Double-Free (`w88_4h_or_wild_vec_uaf_spray.fl`)

```flurry
use std.prelude.*;
use std.collections.Vec;

fn make_pair() -> Tuple<?Vec<u64>, ?Vec<u64>, i32> {
    var a = Vec<u64>.new();
    var i: u64 = 0u64;
    while i < 16u64 {
        a.push(11u64);
        i = i + 1u64;
    }
    var b = Vec<u64>.new();
    b.push(42u64);
    (a, b, 2)
}

fn main() -> i32 {
    let out = make_pair() match {
        (_?, y, 1) or (y, _?, 2) => {
            -- Alt 1 matches `_?` on tup.0 (`a`), setting `wild_drop_flg_1 = 1`, then fails `1 != 2`!
            -- Alt 2 binds `y = tup.0` (`a`) and matches `_?` on tup.1 (`b`), setting `wild_drop_flg_2 = 1`.
            -- `emit_wild_drop_cleanups` frees BOTH `b` AND `a` (`y`!) BEFORE this arm body executes!
            var spray = Vec<u64>.new();
            var j: u64 = 0u64;
            while j < 16u64 {
                spray.push(99u64);
                j = j + 1u64;
            }
            let first = y match {
                v? => v.get(0usize) match {
                    p? => p.as(i32),
                    null => 0,
                },
                null => 0,
            };
            first
        },
        _ => 0,
    };
    out
}
```

### Repro B — 100%-Safe Double-Drop on Custom `Drop` (`w88_4c_or_nested_wild_double_drop.fl`)

```flurry
struct Track {
    id: i32,
    log: *i32,
}

impl Drop for Track {
    fn drop(*self) {
        self.log.*.* = self.log.*.* + self.id.*;
    }
}

fn make_tup(log: *i32) -> Tuple<?Track, i32, Track> {
    (Track { id: 10, log }, 2, Track { id: 1, log })
}

fn main() -> i32 {
    var drops: i32 = 0;
    let out = make_tup(drops.ref) match {
        (_?, 1, x) or (_?, 2, x) => {
            let v = x.id;
            v
        },
        _ => 0,
    };
    -- Expected: Track(10) dropped ONCE (+10), Track(1) dropped ONCE (+1) -> drops == 11
    drops
}
```

---

## Exact Expected vs Actual Output

Commands executed against `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2`:

1. **`w88_4h_or_wild_vec_uaf_spray.fl`**:
   - `luna check` & `luna build` (`-O0` and `-O2`): exit `0`
   - **Expected**: exit **`11`** (`a` only ever contained `11u64`, and `spray` is a completely independent `Vec<u64>`)
   - **Actual**: **`RUN_O0=99 | RUN_O2=99`** (`a`'s heap buffer was freed before the arm body ran, reclaimed by `spray`, overwritten with `99u64`, read through dangling live binding `y`, and then double-freed!)
2. **`w88_4c_or_nested_wild_double_drop.fl`**:
   - `luna check` & `luna build` (`-O0` and `-O2`): exit `0`
   - **Expected**: exit **`11`** (`10 + 1`)
   - **Actual**: **`RUN_O0=21 | RUN_O2=21`** (`Track { id: 10 }` was dropped **twice**: `10 + 10 + 1 = 21`!)

---

## Root Cause Analysis

1. `llvm_emit.rs:6200-6219` collects every wildcard drop target inside `arm.pattern` — including targets from ALL alternatives of `PatView::Or(alts)` (`collect_wild_drop_targets`, lines 10507-10511) — into a single flat `arm_wild_list` and initializes every `flag_slot` to `0` once at arm entry (`arm_test`).
2. Inside `PatView::Tuple` / `Record` / `Variant`, direct `PatView::Wild` children are deferred until after non-wild siblings, **but** nested patterns containing wildcards (`_?`, `E.a(_)`, `_!`, `(_, _)`) are matched in pass 1 BEFORE later sibling tests (`1`). When `_?` matches in alternative 1, `PatView::Wild` (`llvm_emit.rs:10756-10765`) immediately stores the payload into `wild_drop_val_1` and sets `wild_drop_flg_1 = 1`.
3. When the sibling test (`1 != 2`) fails, `PatView::Or` (`llvm_emit.rs:11662-11701`) jumps directly to `or_next` to evaluate alternative 2 **without clearing `wild_drop_flg_1` back to `0`**.
4. When alternative 2 succeeds and jumps to `or_ok`, `emit_wild_drop_cleanups` (`llvm_emit.rs:6274-6276`) drops EVERY entry in `arm_wild_list` whose flag is non-zero — including stale flags left set by failed earlier `or` alternatives:
   - If alternative 2 also wildcard-dropped the same slot (`(_?, 1, x) or (_?, 2, x)`), the slot is **double-dropped / double-freed**.
   - If alternative 2 bound that slot to a live variable (`(_?, y, 1) or (y, _?, 2)`), the slot is **freed BEFORE the arm body executes**, causing immediate live **Use-After-Free** and subsequent **double-free**!
5. Note: `IirInstView::LetPattern` (`llvm_emit.rs:5488-5509`) shares the exact same `collect_wild_drop_targets` + `PatView::Or` mechanism and is identically vulnerable for `let (_?, y, 1) or (y, _?, 2) = make_pair() else { ... };`.

### Suggested Fix
- In `PatView::Or` (`llvm_emit.rs:11662-11701`), when `ai + 1 < alt_vec.len()` and `ctx.active_wild_drops` is non-empty, reset to `0` at the start of `next_bb` every `flag_slot` whose `PatId` belongs to `alt_vec[ai]` (or collect per-alternative `wild_drop` lists and only mark an alternative's flags when that alternative reaches `ok_bb`).
- Formal Z3 proof (`tmp/formals/deep-audit/round-84a05d05/w88_wave28/verify_w88_soundness.py`): `[0293] Bug SAT` + `[0293] Fix UNSAT`.
