# Issue 0102: Container-Write Provenance Propagation Ignores `Param`/`GlobalStatic` Targets and Non-Zero `dst_slot` → 3-Line 100%-Safe `Vec`/`HashMap`/`VecDeque` Stack & Heap UAF

- **Severity**: Sev-0 (Trivial 3-Line 100%-Safe Stack UAF & Heap UAF Across All Standard Library Containers)
- **Status**: Open — deferred to HO-DOSL container-write provenance (DR-0011); not fixed on `dev@f165f6d4`. Originally: Open (reproduced on `sound/fixes@5992ce01`, `luna-s1-w12`, `--sysroot tmp/formals/deep-audit/library-s1-w12`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs:6041-6082` (container-write provenance propagation loop)
- **Formal Z3 Proof**: `tmp/formals/deep-audit/round-84a05d05/verify_w14_soundness.py` (`0102A-buggy` SAT, `0102B-buggy` SAT, `0102-fixed` UNSAT)
- **Design Review Cross-Reference**: See `tmp/flurry-design-review/DR-0011-split-handle-shared-storage-local-view-escape.md` for the orthogonal spec-level problem of by-value split-handle shared-storage types (`MpscSender<str>`, `OneshotSender<str>`, `Rc<Mutex<str>>`).

## Authoritative `docs/` Citations

- `docs/resource-management/reachability.md` & `docs/resource-management/memory-effects.md`: Storing a pointer or borrowed view referencing a function-local variable (`local.ref`, `owned.as_slice()`, `s.as_str()`) into an external parameter container (`*Vec<...>`, `*HashMap<...>`, `*VecDeque<...>`) or global storage MUST be rejected with `E7306` (`local address escapes scope`); storing it into a local container passed at ANY parameter slot (`dst_slot >= 0`) MUST propagate provenance so dropping the local triggers `E7302`.

## Root Cause Analysis

In `compiler/fcu_verify/src/memory_effects.rs:6045-6080`, container-write provenance propagation (used whenever a container mutator like `Vec.push`, `HashMap.insert`, or `VecDeque.push_back` stores elements via `unsafe { raw_write(...) }` rather than direct `*ptr = val`) has two severe restrictions:

```rust
for &dst_slot in &written_param_slots {
    if dst_slot != 0 {
        continue; // BUG 1: ignores containers at parameter slot 1, 2, ...!
    }
    let mut local_targets: SmallVec<[LocalIdx; 4]> = SmallVec::new();
    if let Some(dst_deps) = arg_deps.get(dst_slot as usize) {
        for adep in dst_deps {
            if let Some(node) = state.nodes.get(adep.node.0 as usize) {
                if let ResourceOrigin::Local(loc) = node.origin { // BUG 2: ignores Param, GlobalStatic, RootRegion!
                    ...
```

1. **Defect A (`ResourceOrigin::Param` / `GlobalStatic` / `RootRegion` completely ignored)**:
   - Line 6053 checks ONLY `ResourceOrigin::Local(loc)`.
   - When the container is a **parameter** (`out: *Vec<Slice<i32>>`, `m: *HashMap<i32, Slice<i32>>`, `d: *VecDeque<Slice<i32>>`, `out: *Vec<str>`, `out: *Vec<*i32>`), `node.origin` is `ResourceOrigin::Param(0)`, so **zero** escape check (`E7306`) is performed and **zero** `FootprintKind::Connect` edge is recorded!
   - Thus ANY 3-line helper `fn leak(out: *Vec<Slice<i32>>) { var owned = Vec<i32>.new(); owned.push(42); out.push(owned.as_slice()); }` passes `luna check` (`rc=0`) and leaks a dangling `Slice<i32>` / `str` / `*i32` into the caller!
2. **Defect B (`if dst_slot != 0 { continue; }`)**:
   - Line 6046 skips every written container parameter at slot `>= 1`!
   - Calling `fn push_second(s: Slice<i32>, out: *Vec<Slice<i32>>) { out.push(s); }` with a **local** `var holder = Vec<Slice<i32>>.new()` completely drops `owned`'s dependency, bypassing `E7302` even within `main()`!
3. **Defect C (`written_param_slots.contains(&(other_idx as u32))`)**:
   - Line 6070 skips propagating `other_deps` if the stored pointer argument was also written to in the same call (e.g. `fn init_and_push(dst: *Vec<*i32>, p: *i32) { p.* = 1; dst.push(p); }`).

## Minimal Self-Contained Repros

### Repro A: 3-Line Safe `Vec.push` Interprocedural Heap UAF (`p1j2_vec_push_slice_interproc_heap_uaf.fl`)

```flurry
use std.prelude.*;

fn leak_heap_slice(out: *Vec<Slice<i32>>) {
    var owned = Vec<i32>.new();
    owned.push(42);
    out.push(owned.as_slice()); -- `owned` freed on return; MUST FAIL E7306!
}

pub fn main() -> i32 {
    var out = Vec<Slice<i32>>.new();
    leak_heap_slice(out.ref);
    var p1 = Vec<i32>.with_capacity(4usize);
    p1.push(99); p1.push(99); p1.push(99); p1.push(99);
    var p2 = Vec<i32>.with_capacity(4usize);
    p2.push(99); p2.push(99); p2.push(99); p2.push(99);
    let got = out.get(0usize) match {
        sl? => sl.get(0usize) match { x? => x, null => 0 },
        null => 0,
    };
    let _ = p1.len() + p2.len();
    got
}
```

### Repro B: 3-Line Safe `Vec.push(s.as_str())` UAF (`p1r_vec_push_str_from_string_uaf.fl`)

```flurry
use std.prelude.*;

fn leak_str(out: *Vec<str>) {
    var s = String.new();
    s.push_str("AAAA");
    out.push(s.as_str());
}

pub fn main() -> i32 {
    var out = Vec<str>.new();
    leak_str(out.ref);
    var p1 = String.new(); p1.push_str("ZZZZ");
    var p2 = String.new(); p2.push_str("ZZZZ");
    let got = out.get(0usize) match {
        st? => st.byte(0u64) match { b? => b.as(i32), null => 0 },
        null => 0,
    };
    let _ = p1.len() + p2.len();
    got
}
```

### Repro C: Local `Vec` at `dst_slot == 1` Bypass (`p1t_dst_slot_1_local_vec_heap_uaf.fl`)

```flurry
use std.prelude.*;

fn push_second(s: Slice<i32>, out: *Vec<Slice<i32>>) {
    out.push(s);
}

pub fn main() -> i32 {
    var holder = Vec<Slice<i32>>.new();
    do {
        var owned = Vec<i32>.new();
        owned.push(42);
        push_second(owned.as_slice(), holder.ref);
    };
    var p1 = Vec<i32>.with_capacity(4usize);
    p1.push(99); p1.push(99); p1.push(99); p1.push(99);
    var p2 = Vec<i32>.with_capacity(4usize);
    p2.push(99); p2.push(99); p2.push(99); p2.push(99);
    let got = holder.get(0usize) match {
        sl? => sl.get(0usize) match { x? => x, null => 0 },
        null => 0,
    };
    let _ = p1.len() + p2.len();
    got
}
```

*(Identical 100%-safe heap UAF also reproduced on `HashMap<i32, Slice<i32>>.insert` in `p1k2`, `VecDeque<Slice<i32>>.push_back` in `p1l2`, `MpscSender<str>.send` via `*MpscSender<str>` in `p2i`, and `Vec<*i32>.push(local.ref)` in `p1j`.)*

## Exact Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current --sysroot tmp/formals/deep-audit/library-s1-w12 --cache-dir tmp/formals/deep-audit/cache-s1-w12`:

- **Repro A (`p1j2_vec_push_slice_interproc_heap_uaf.fl`)**, **`p1k2` (`HashMap.insert`)**, **`p1l2` (`VecDeque.push_back`)**:
  - **Expected**: `luna check` exits `1` with `[E7306]` (`cannot store pointer or view referencing local owned into external storage (parameter out/m/d)`).
  - **Actual**: All 3 pass `luna check` (`rc=0`) and read poisoned freed heap memory: **O0 exits `99`**, **O2 exits `99`**!
- **Repro B (`p1r_vec_push_str_from_string_uaf.fl`)** & **`p2i` (`MpscSender<str>`)**:
  - **Expected**: `luna check` exits `1` with `[E7306]`.
  - **Actual**: Both pass `luna check` (`rc=0`); **O0 exits `90` (`'Z'`)**, **O2 exits `90` (`'Z'`)** instead of `65` (`'A'`)!
- **Repro C (`p1t_dst_slot_1_local_vec_heap_uaf.fl`)**:
  - **Expected**: `luna check` exits `1` with `[E7302]`.
  - **Actual**: `luna check` exits **`0`**; **O0 exits `99`**, **O2 exits `99`**!

## Recommended Fix

In `compiler/fcu_verify/src/memory_effects.rs:6041-6082`:
1. Remove the `if dst_slot != 0 { continue; }` guard — check EVERY `dst_slot` in `written_param_slots` whose pointee type satisfies `type_can_hold_pointer_or_view`.
2. Expand transitive targets of `arg_deps[dst_slot]` using `expand_transitive_connect_targets` and handle ALL target origins identically to `FootprintKind::Connect` (`memory_effects.rs:5615-5805`):
   - `ResourceOrigin::Local(loc)`: union `other_deps` into `state.local_deps[loc]`.
   - `ResourceOrigin::Param(caller_dst)`: reject `Local` / `Temporary` `other_deps` immediately with **`E7306`** (`cannot store pointer or view referencing local into external storage`), AND record transitive `FootprintKind::Connect(caller_src -> caller_dst)` when `other_deps` references another parameter `caller_src != caller_dst`!
   - `ResourceOrigin::GlobalStatic(_)` / `ResourceOrigin::RootRegion(_)`: reject `Local` / `Temporary` `other_deps` immediately with `E7306` and record external `Connect`.
3. Do not skip `other_idx` merely because `written_param_slots.contains(&other_idx)` when `other_idx != dst_slot` (a function can mutate `*p` and also push `p` into `dst`).
