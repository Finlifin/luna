# Issue 0232 · `scc.rs` & `llvm_emit.rs` miss `Drop` and generic trait-dispatch cycles -> infinite recursion certified `P5`/`verified`/`willreturn` (`-O0` `SIGSEGV` vs `-O2` deletion) & `E9001` cycle crash on private `Drop`

- **Severity**: Sev-0 (Soundness Breach — O0-vs-O2 Miscompilation deleting infinite stack-overflow recursion via LLVM `willreturn memory(none)` in 100%-safe `verified` + `^attrs.purity.p5` code; plus verifier `E9001` crash on private `Drop` cycles)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `496d28fe`, `c2dd0dd5`. Originally: Open (reproduced on `luna-s1-wave18` / `dev@ba924ba9`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/scc.rs:83-107, 202-275` (`discover_private_scc`, `direct_callees_for_cycle_check`, `discover_same_pkg_mutual_cycle`)
  - `compiler/fcu_iir/src/llvm_emit.rs:3850-3896` (`scan_emit_safety`)
- **Authoritative Spec**:
  - `docs/resource-management/runtime-purity.md` §正式定义 & §8 (L25, L67, L297): `P5` requires guaranteed finite completion across all calls and implicit `Drop` cleanup ("局部对象不逃逸，但不能掩盖它的 Drop").
  - `docs/program-verification/safety.md` §`verified` (L61): implementation proofs for generic `verified fn` are discharged on concrete instances in host pipeline IIR.

---

## Root Cause Analysis

Termination and `P5` certification rely on two checks — BOTH of which are blind to mutual recursion cycles formed through implicit `Drop` destructors or generic trait method dispatch:

1. **`scc.rs:202-275` (`discover_same_pkg_mutual_cycle` & `discover_private_scc`) omits `Drop` edges**:
   - `direct_callees_for_cycle_check` calls `collect_direct_callees(body)`, which scans only explicit `Call`/`CallSimple` nodes and **never collects implicit `Drop.drop` methods** invoked for local variables dropped at scope exit / return / overwrite.
   - For a `pub` function `loop_via_drop()` constructing `let b = Bomb {};` whose `impl Drop for Bomb` calls `loop_via_drop()`, `direct_callees_for_cycle_check(loop_via_drop)` is **empty `[]`**. Thus `discover_same_pkg_mutual_cycle` returns **`false`** for BOTH `loop_via_drop` and `Bomb.drop`, certifying both as `^attrs.purity.p5` + `VerifyFlags::TERMINATES` + `NO_TRAP_OR_UNWIND` + `MemoryEffect::None`!
   - Conversely, when `priv_loop_via_drop` is **private** (`w73_8_priv_drop_cycle.fl`), `discover_private_scc` ALSO omits the `DropGlue` edge from Tarjan SCC discovery, causing single-flight verification to fail with an internal cyclic dependency error **`error[E9001]: cyclic dependency detected: (fn-verify ...) -> (fn-verify ...) -> (fn-verify ... :sub 2) -> (fn-verify ...)`**!

2. **`scc.rs:202-275` omits trait-method -> same-package impl edges (`pong<T: Ping>` <-> `S.ping`)**:
   - In `pub verified fn pong(x: T) -> i64 where T, requires T :- Ping { x.ping() }`, `collect_direct_callees(pong)` records only the abstract trait method `DeclId(Ping::ping)`, which has no body and no callees.
   - `impl Ping for S { ^attrs.purity.p5 fn ping(self) -> i64 { pong(S {}) } }` calls `pong`, whose direct callees stop at `Ping::ping` — never discovering the cycle `pong -> Ping::ping ~> S::ping -> pong`!

3. **`llvm_emit.rs:3850-3896` (`scan_emit_safety`) ignores post-monomorphization cycles in IIR**:
   - At LLVM emission time, BOTH cycles ARE already concrete direct `CallDirect` cycles in `all_units`:
     - `loop_via_drop -> DropGlue(Bomb) -> Bomb::drop -> loop_via_drop`
     - `pong<S> -> S::ping -> pong<S>`
   - Yet `scan_emit_safety` traverses `worklist` using `visited_units.insert(ui)` with **no cycle detection** (no DFS active-stack / SCC check over monomorphized `CallDirect` edges!), so it blindly trusts the stale `TERMINATES` flags and attaches **`mustprogress nofree norecurse nosync nounwind willreturn memory(none)`** to an infinite mutual recursion cycle!
   - LLVM `-O2` then optimizes the dead-result call in `call_bomb()` / `call_pong()` away completely!

---

## Z3 Formal Proof

Script: `tmp/formals/deep-audit/round-84a05d05/w73_wave13/verify_w73_soundness.py` (`proof_0232_missing_drop_and_trait_cycle_edges`)
```text
=== [Proof 0232] Missing Drop & Generic Trait Edges in Call-Graph Acyclicity ===
  [scc.rs partial graph] SAT topological rank: [0, 1, 0, -1, 1] => falsely certifies ACYCLIC/TERMINATES.
  [runtime graph: Drop cycle (0<->1)] UNSAT for any well-founded rank => infinite recursion!
  [runtime graph: Generic trait cycle (2->3->4->2)] UNSAT for any well-founded rank => infinite recursion!
```

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: `pub fn` <-> `Drop.drop` Infinite Recursion -> `-O0` `SIGSEGV` (`139`), `-O2` Returns `7` (`w73_9_pub_drop_cycle.fl`)
```flurry
pub struct Bomb {}

impl Drop for Bomb {
    ^attrs.purity.p5
    fn drop(*self) -> void {
        let _ = loop_via_drop();
    }
}

^attrs.purity.p5
pub verified fn loop_via_drop() -> i64 {
    let b = Bomb {};
    1i64
}

pub fn call_bomb() -> i32 {
    let _ = loop_via_drop();
    7i32
}

pub fn main() -> i32 {
    call_bomb()
}
```
- **Expected**: `luna check` rejects `^attrs.purity.p5` on the cyclic `loop_via_drop <-> Bomb.drop` pair with `E7501`; LLVM must NOT emit `willreturn`; both `-O0` and `-O2` diverge (stack overflow).
- **Actual (`luna-s1-wave18`)**:
  - `luna check`: **`CHECK_RC=0`** (0 diagnostics!)
  - `luna dump --emit llvm --opt-level 2`:
    ```llvm
    ; Function Attrs: mustprogress nofree norecurse nosync nounwind willreturn memory(none)
    define fastcc noundef i64 @_FL3FP20_w73_9_pub_drop_cycleN13_loop_via_drop...() local_unnamed_addr #0
    define noundef i32 @main() local_unnamed_addr #0 {
      ret i32 7
    }
    ```
  - `-O0` execution: **`O0_RC=139` (`Segmentation fault` — stack overflow!)**
  - `-O2` execution: **`O2_RC=7` (LLVM deletes the infinite recursion!)**

### Repro 2: Generic Trait Dispatch `pong<S>` <-> `S.ping` Infinite Recursion -> `-O0` `SIGSEGV` (`139`), `-O2` Returns `7` (`w73_12_generic_trait_cycle.fl`)
```flurry
pub trait Ping {
    ^attrs.purity.p5
    fn ping(self) -> i64;
}

pub struct S {}

impl Ping for S {
    ^attrs.purity.p5
    fn ping(self) -> i64 {
        pong(S {})
    }
}

^attrs.purity.p5
pub verified fn pong(x: T) -> i64
    where T, requires T :- Ping
{
    x.ping()
}

pub fn call_pong() -> i32 {
    let _ = pong(S {});
    7i32
}

pub fn main() -> i32 {
    call_pong()
}
```
- **Expected**: `luna check` rejects `^attrs.purity.p5` on the cyclic `pong <-> S.ping` pair (or rejects unproven termination on monomorphized `pong<S>`); LLVM must NOT emit `willreturn`; both `-O0` and `-O2` diverge.
- **Actual (`luna-s1-wave18`)**:
  - `luna check`: **`CHECK_RC=0`** (0 diagnostics!)
  - `luna dump --emit llvm --opt-level 2`:
    ```llvm
    ; Function Attrs: mustprogress nofree norecurse nosync nounwind willreturn memory(none)
    define fastcc i64 @_FL3FP26_w73_12_generic_trait_cycleN4_pongG1_td...({} %0) local_unnamed_addr #0
    ; Function Attrs: mustprogress nofree norecurse nosync nounwind willreturn memory(none)
    define fastcc i64 @_FL3MP26_w73_12_generic_trait_cycleI1_SN4_ping...({} %0) local_unnamed_addr #0
    define noundef i32 @main() local_unnamed_addr #0 {
      ret i32 7
    }
    ```
  - `-O0` execution: **`O0_RC=139` (`Segmentation fault` — stack overflow!)**
  - `-O2` execution: **`O2_RC=7` (LLVM deletes the infinite recursion!)**

### Repro 3: Private Function <-> `Drop.drop` Crashes Verifier with `E9001` (`w73_8_priv_drop_cycle.fl`)
```flurry
struct PrivBomb { n: i64 }
impl Drop for PrivBomb {
    fn drop(*self) -> void {
        if self.*.n > 0i64 { let _ = priv_loop_via_drop(self.*.n); }
    }
}
^attrs.purity.p5
fn priv_loop_via_drop(n: i64) -> i64 {
    let b = PrivBomb { n: n };
    n
}
```
- **Actual (`luna-s1-wave18`)**:
  `error[E9001]: cyclic dependency detected: (fn-verify 18058) -> (fn-verify 18059) -> (fn-verify 15116 :sub 2) -> (fn-verify 18058)`

---

## Recommended Fix

1. **`compiler/fcu_verify/src/scc.rs`**:
   - Extend `direct_callees_for_cycle_check` (and `discover_private_scc`) to include:
     - Implicit `Drop` impl methods (`Drop.drop`) reachable from locals/temporaries dropped by the body (using the same drop-glue resolution as `affine_cleanup`).
     - Same-package `impl` methods implementing any trait method `DeclId` invoked by the body (so `pong -> Ping::ping -> S::ping -> pong` is detected as a same-package mutual cycle).
   - Include `Drop` impl decls in `PrivateScc` Tarjan discovery (or conservatively break `DropGlue` verification cycles with `conservative_top` instead of emitting `E9001` ICE).
2. **`compiler/fcu_iir/src/llvm_emit.rs` (`scan_emit_safety`)**:
   - Compute Tarjan SCCs (or detect back-edges on the active DFS path) over the monomorphized `CallDirect` graph in `all_units` (`unit_by_key`): if a unit participates in ANY multi-unit cycle (`|SCC| > 1`) in monomorphized IIR (covering cross-package generic trait callbacks AND `Drop` cycles!), conservatively set `may_trap = true` / clear `WillReturn` (and reject/diagnose `^attrs.purity.p5` on concrete cyclic instances per `docs/program-verification/safety.md:61`).
