# Issue 0142: Unannotated `pub fn` Calling `Vec.push` / `String.push_str` / Container Mutators Hides `kill(param.buffer())` from Callers — 5-Line Universal Safe Heap UAF

- **Severity**: **Sev-0 (Catastrophic Universal Memory-Safety Soundness Bug — 5-Line Safe Heap UAF via Adding `pub` to Any Helper!)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` on `sound/fixes@f43fa7a2` (`luna-s1-w6`, `--sysroot library-s1-w6`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs:9573–9655` (unannotated `pub fn` boundary verification checks only `FootprintKind::Connect` and direct `write_ptr_param_kills`, omitting ALL `FootprintKind::Kill` on `FootprintRootKind::Param` from method calls like `v.push(...)` / `s.push_str(...)` / `m.insert(...)`!)
  - `compiler/fcu_verify/src/provider.rs` / `memory_effects.rs` (caller-side mechanical default upper bound for unannotated `pub fn` omits `kill(p.buffer())` for `*T` parameters owning reallocatable resources!)

## Authoritative `docs/` Citations
- `docs/resource-management/memory-effects.md:73–76`:
  > *"接口边界（`pub fn`、`case def`、`trait` 接口）：绝不应用基于函数体的自动推导，契约必须完全由签名自身确定：*
  > - *完全未写 `outcomes` 且非 `pure`：按纯签名机械赋予固定的保守上界（允许 `system()`、读取只读视图参数、**修改 `*T` 指向的可变对象及其可能重分配的拥有资源**；非 `Copy` 按值参数按 `move` 处理）。一旦显式开始标注 `outcomes`，该保守默认立即失效。"*

## Summary
Simply adding the `pub` keyword to **ANY** helper function that calls a reallocating container method on a pointer parameter (`pub fn grow_vec(v: *Vec<i32>) { v.push(...); }`, `pub fn grow_str(s: *String) { s.push_str(...); }`, `pub fn insert_map(m: *HashMap<...>) { m.insert(...); }`, etc.) completely bypasses Flurry's `E7302` memory-view soundness checker — both within the **same file** and **across modules**:

- If the helper is private (`fn grow_vec(v: *Vec<i32>)`), `fcu_verify` infers `kill(v.buffer())` from its body and rejects holding `sl = v.as_slice()` across `grow_vec(v.ref)` with `E7302`.
- If the helper is **`pub fn grow_vec(v: *Vec<i32>)`** (with no `outcomes` clause):
  1. At the **callee** (`memory_effects.rs:9573–9655`): `fcu_verify` checks ONLY `FootprintKind::Connect` (L9585) and direct `p.* = ...` overwrites (`write_ptr_param_kills`, L9625, added in Wave 6 for `0126`). It **NEVER checks `self.output.footprint` for `FootprintKind::Kill` on `FootprintRootKind::Param`** produced by calling `v.push(...)` / `s.push_str(...)` / `m.insert(...)` — so `pub fn grow_vec` passes `luna check` with **0 errors**!
  2. At the **caller** (`main`): because `grow_vec` is `ContractBoundary::Public`, the caller uses `grow_vec`'s signature-only mechanical default upper bound — which **OMITS `kill(p.buffer())`** — so `main` NEVER bumps `v`'s `interior_generation`!
  3. Consequently, `let sl = v.as_slice(); grow_vec(v.ref); sl[0usize].*` and `let view = s.as_str(); grow_str(s.ref); String.from_str(view)` BOTH pass `luna check` (exit 0) and **read freed heap memory at both `-O0` and `-O2`!**

## Minimal Self-Contained Repros

### Repro 1: 5-Line Safe `Vec<i32>` Heap UAF via `pub fn` (`pub_fn_vec_uaf_spray.fl`)
```flurry
use std.prelude.*;

pub fn grow_vec(v: *Vec<i32>) {
    var i: i32 = 0;
    while i < 64 { v.push(i); i = i + 1; }
}

fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(10);
    v.push(20);
    let sl = v.as_slice();
    grow_vec(v.ref);
    var sp = Vec<i32>.new();
    var j: i32 = 0;
    while j < 16 { sp.push(77); j = j + 1; }
    let got = sl[0usize].*;
    let _ = sp.len();
    got
}
```

### Repro 2: 5-Line Safe `String` / `str` Heap UAF via `pub fn` (`pub_fn_str_uaf.fl`)
```flurry
use std.prelude.*;

pub fn grow_str(s: *String) {
    s.push_str("0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ");
}

fn main() -> i32 {
    var s = String.from_str("ABCD");
    let view = s.as_str();
    grow_str(s.ref);
    let copy = String.from_str(view);
    if copy.as_bytes()[0usize].* == 65u8 { 65 } else { 99 }
}
```

*(Identical UAF reproduces cross-module when `pub fn touch(v: *Vec<i32>)` lives in `a.fl` and is imported by `main.fl`: `tmp/formals/deep-audit/round-84a05d05/w31_inc/pkg2/`.)*

## Exact Expected vs Actual Output
Commands run against `tmp/formals/deep-audit/luna-current` (`luna-s1-w6`, `sound/fixes@f43fa7a2`) with `--sysroot tmp/formals/deep-audit/library-s1-w6`:

| Repro | Expected | Actual `check` | Actual `-O0` run | Actual `-O2` run |
|---|---|---|---|---|
| `pub_fn_vec_uaf_spray.fl` | `E7302` at `sl[0usize].*` OR `E7301` on `grow_vec` | **exit 0** | **exit 0** (freed heap; expected `10`!) | **exit 0** |
| `pub_fn_str_uaf.fl` | `E7302` at `String.from_str(view)` OR `E7301` on `grow_str` | **exit 0** | **exit 99** (freed heap; expected `65`!) | **exit 99** |
| Cross-module `pkg2/main.fl` (`use a.touch`) | `E7302` or `E7301` | **exit 0** | — | — |

## Formal Verification (Z3)
Modeled in `tmp/formals/deep-audit/round-84a05d05/w31/verify_w31_soundness.py`:
- `0142 Unannotated pub fn hides Vec/String realloc kill -> universal safe UAF`: **SAT**.
- `0142 Fixed contract (caller default kill OR callee E7301 on all param kills)`: **UNSAT**.

## Root Cause & Recommended Fix
Two sound architectural choices — pick one consistently so callee checking and caller assumptions ALWAYS match:
- **Option A (Strict `E7301` on ALL Undeclared Parameter Kills — Zero Stdlib Regressions on Unannotated Read-Only Methods)**:
  In `compiler/fcu_verify/src/memory_effects.rs:9625`, extend the `write_ptr_param_kills` check for unannotated `ContractBoundary::Public / CaseDef / TraitMethod` functions to reject **EVERY** `FootprintKind::Kill` targeting a `FootprintRootKind::Param` (whether caused by `pb.* = ...` OR by calling `v.push(...)` / `s.push_str(...)` / `m.insert(...)`!), emitting `E7301` ("undeclared resource invalidation `kill(v.buffer())` across public/interface boundary"). Because `std` mutators (`Vec.push`, `String.push_str`, `HashMap.insert`, etc.) already declare `outcomes ... and kill(self.buffer())`, this preserves ergonomic read-only `pub fn len(*self)` methods while making it impossible for ANY `pub fn` to hide a `kill(...)` from its callers!
- **Option B (Spec-Literal `docs/resource-management/memory-effects.md:76` Conservative Caller Default)**:
  Include `kill(p.buffer())` (interior-generation bump) for every `*T` parameter (where `T` may own a `Drop` resource) in the mechanical default upper bound of every unannotated non-`pure` `pub fn` at call sites, AND annotate read-only stdlib methods (`Vec.len`, `String.len`, `String.as_str`, `Vec.as_slice`, etc.) with `pure` or `outcomes read(self)`. Note that under Option B, the `E7301` check on `write_ptr_param_kills` (`L9625`) is no longer needed because callers already assume `kill` on unannotated `pub fn`.
