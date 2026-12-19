# Issue 0200: Native `union` Allows 100%-Safe Pointer Forgery (`u.ref.f.*`, `u.ptr.* = v`, `u.ptr.x = v`), Safe Pattern Compiler Crash (`SIGSEGV`), Safe `==`, and Unchecked Recursive-by-Value Unions

- **Severity**: Sev-0 (100%-safe arbitrary pointer forgery `usize <-> *T` and arbitrary memory read/write with zero `unsafe`, compiler `SIGSEGV` on union pattern destructuring, safe `==` on raw union storage, and infinite-size recursive union accepted)
- **Status**: Partial — field/deref/assign forgery (`1f9a4e81`), union struct-pattern `E2272` gate (`a1e9f7a6`) and union codegen/pattern crash (`cac142b4`) fixed on `dev@f165f6d4`; not re-verified and still open: Repro 3 (safe `==` on `union` without `Eq`/`unsafe`) and Repro 4 (unreferenced recursive-by-value `union` accepted). Originally: `Open` (reproduced on `luna-s1-wave18` / `dev@ba924ba9`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:2179-2190` (`OwnedExprKind::Deref` passes `allow_packed_ptr = true` to `elaborate_projection_inner`)
  - `compiler/fcu_elab/src/exprs.rs:18600-18620` (`is_union && !allow_packed_ptr` reuses packed-struct flag to bypass union `unsafe` gate!)
  - `compiler/fcu_elab/src/exprs.rs:20059-20071` (`resolve_assign_place` `OwnedExprKind::Deref` passes `allow_packed_ptr = true` on `u.ptr.* = val`)
  - `compiler/fcu_elab/src/exprs.rs:20130-20175` (`resolve_assign_place` auto-deref `LocalPlace` pointer field `u.pair.x = val` lacks `is_union` `unsafe` check)
  - `compiler/fcu_elab/src/patterns.rs` + `compiler/fcu_iir/src/llvm_emit.rs` (`let U { f: x } = u` and `u match { U { f: x } => ... }` bypass `unsafe` and segfault `luna build`)
  - `compiler/fcu_elab/src/exprs.rs` (`==` on `union` allowed without `Eq` or `unsafe`)
  - `compiler/fcu_elab/src/pipeline.rs:314` (`DeclKind::Union` omitted from `collect_analysis_roots` -> recursive-by-value `ManuallyDrop<RecUnion>` union never layout-checked)

## Authoritative `docs/` Citations

- `docs/type/user-defined-types/unions.md`:
  - Line 23: "通过指定成员构造值。构造以外的 union 实例操作要求 unsafe。"
  - Line 98: "非法按值递归布局拒绝。"

## Root Cause Analysis

1. **Overloaded `allow_packed_ptr` flag defeats the `union` `unsafe` gate (`exprs.rs:2179-2190, 18600-18620, 20059-20071`)**:
   - `elaborate_projection_inner` gates union field reads on `if is_union && !allow_packed_ptr && !IN_UNSAFE && !IN_SPEC`.
   - However, `allow_packed_ptr = true` is passed by BOTH `OwnedExprKind::Deref` (`u.ref.ptr.*` — a **field read**!) AND `resolve_assign_place`'s `OwnedExprKind::Deref` (`u.ptr.* = val` — which **reads** the inactive union pointer field `u.ptr` before dereferencing it!).
   - Consequently, `u.ref.ptr.*` forges an arbitrary `*T` from any `usize` (and `u.ref.bits.*` leaks any `*T` as `usize`), and `u.ptr.* = val` writes to any arbitrary address in **100%-safe code**.
2. **Auto-deref assignment through a union pointer field (`exprs.rs:20130-20175`)**:
   - In `resolve_assign_place`, `u.pair.x = val` resolves `u.pair` to `LocalPlace { fields: [union.pair], target_ty: *Pair }` and then reads `u.pair` via `emit_local_place_value` without checking whether any traversed `PlaceField` belongs to a `DeclKind::Union`, enabling safe arbitrary struct writes.
3. **Union destructuring patterns bypass `unsafe` and crash `luna build` (`patterns.rs` + `llvm_emit.rs`)**:
   - `let Forge { bits: addr } = u0;` and `u1 match { Forge { ptr: q } => q }` pass `luna check` (`CHECK=0`) in safe code with zero diagnostics, then **segfault `luna build` (`139`)** at both `-O0` and `-O2`.
4. **Safe `==` on `union` without `Eq` or `unsafe`**:
   - `Forge.bits(1usize) == Forge.bits(1usize)` compiles and executes in safe code (`CHECK=0`, `O0=42`), reading raw union storage bytes (including uninitialized padding) without `unsafe` or an `Eq` impl.
5. **Missing `DeclKind::Union` in `collect_analysis_roots` (`pipeline.rs:314`)**:
   - Line 314 handles only `DeclKind::Struct | DeclKind::Enum | DeclKind::Newtype`. An unreferenced `union RecUnion { me: ManuallyDrop<RecUnion>, x: i32 }` passes `E2104` (because of `ManuallyDrop`) and never runs `AnalUnit::nominal_layout`, silently accepting an illegal infinite-size recursive union (`CHECK=0`).

## Minimal Self-Contained Repros

### Repro 1: 3 distinct 100%-safe arbitrary pointer forgery & memory write bypasses (`CHECK=0`, `O0=7`, `O2=7`)

File: `tmp/formals/deep-audit/round-84a05d05/w62_union/w62_1a_union_safe_forge.fl`

```flurry
struct Pair {
    x: i32,
    y: i32,
}

union ForgePtr {
    bits: usize,
    ptr: *i32,
    pair: *Pair,
}

fn forge_ptr_safe(addr: usize) -> *i32 {
    var u = ForgePtr.bits(addr);
    u.ref.ptr.*
}

fn write_via_union_ptr_safe(addr: usize, val: i32) {
    var u = ForgePtr.bits(addr);
    u.ptr.* = val;
}

fn write_via_union_autoderef_safe(addr: usize, val: i32) {
    var u = ForgePtr.bits(addr);
    u.pair.x = val;
}

pub fn main() -> i32 {
    var target: i32 = 10;
    var target_pair = Pair { x: 1, y: 2 };
    var u_t = ForgePtr.ptr(target.ref);
    let t_addr: usize = u_t.ref.bits.*;
    var u_p = ForgePtr.pair(target_pair.ref);
    let p_addr: usize = u_p.ref.bits.*;

    let forged: *i32 = forge_ptr_safe(t_addr);
    let read_back = forged.*;
    write_via_union_ptr_safe(t_addr, 77);
    write_via_union_autoderef_safe(p_addr, 88);

    var bits = 0;
    if read_back == 10 { bits = bits + 1; }
    if target == 77 { bits = bits + 2; }
    if target_pair.x == 88 { bits = bits + 4; }
    bits
}
```

### Repro 2: Safe union destructuring passes `check` and segfaults `luna build` (`139`)

File: `tmp/formals/deep-audit/round-84a05d05/w62_union/w62_1f_union_pat_only.fl`

```flurry
union Forge {
    bits: usize,
    ptr: *i32,
}

pub fn main() -> i32 {
    var target: i32 = 10;
    let u0 = Forge.ptr(target.ref);
    let Forge { bits: addr } = u0;
    let u1 = Forge.bits(addr);
    let p = u1 match {
        Forge { ptr: q } => q,
    };
    p.* = 55;
    if target == 55 { 42 } else { 0 }
}
```

### Repro 3: Safe `==` on `union` without `Eq` or `unsafe`

File: `tmp/formals/deep-audit/round-84a05d05/w62_union/w62_1g_union_eq_only.fl`

```flurry
union Forge {
    bits: usize,
    ptr: *i32,
}

pub fn main() -> i32 {
    let a = Forge.bits(1usize);
    let b = Forge.bits(1usize);
    if a == b { 42 } else { 0 }
}
```

### Repro 4: Unreferenced infinite-size recursive union accepted (`CHECK=0`)

File: `tmp/formals/deep-audit/round-84a05d05/w62_union/w62_1c_union_recursive.fl`

```flurry
use builtin.mem.ManuallyDrop;

union RecUnion {
    me: ManuallyDrop<RecUnion>,
    x: i32,
}

pub fn main() -> i32 { 0 }
```

## Exact Expected vs Actual Output

On `luna-s1-wave18` (`dev@ba924ba9`):
- **Repro 1 (`w62_1a`)**: Expected `E2272` on all 3 vectors; Actual **`CHECK=0`**, **`O0=7`**, **`O2=7`**.
- **Repro 2 (`w62_1f`)**: Expected `E2272` on union field patterns; Actual **`CHECK=0`**, **`luna build` crashes with `Segmentation fault` (`139`)** at both `-O0` and `-O2`!
- **Repro 3 (`w62_1g`)**: Expected compile error (`union` does not implement `Eq` / requires `unsafe`); Actual **`CHECK=0`**, **`O0=42`**.
- **Repro 4 (`w62_1c`)**: Expected recursive-by-value layout error; Actual **`CHECK=0`**.

## Z3 Formal Proof Summary

Script: `tmp/formals/deep-audit/round-84a05d05/w62_union/verify_w62_soundness.py` (`check_0200_union_safe_forge`):
- Confirms `active_field = 0 (usize), read_field = 1 (*i32), in_unsafe = false` violates union safety.

## Recommended Fix

1. Separate `allow_packed_ptr` from union access checking in `elaborate_projection_inner`: reading a union field (including via `u.ref.f.*`, `u.ptr.* = v`, and `u.pair.x = v`) MUST ALWAYS require `IN_UNSAFE || IN_SPEC`. Only direct assignment to a union's own field (`u.f = v`, if intended safe per commit `cff97e43`; note `docs/type/user-defined-types/unions.md:23` states all non-construction union operations require `unsafe`) should bypass the read gate — never dereferencing or auto-derefing through a union field!
2. In `patterns.rs` (and `llvm_emit.rs`), gate union struct/record patterns on `IN_UNSAFE || IN_SPEC` and properly emit offset-0 union payload extraction in `llvm_emit.rs` (instead of struct `extractvalue` causing compiler `SIGSEGV`).
3. Reject `==`/`!=` on `DeclKind::Union` unless an explicit `Eq` impl exists (aligned with `0186`).
4. Add `DeclKind::Union` to `collect_analysis_roots` at `compiler/fcu_elab/src/pipeline.rs:314` so recursive-by-value unions (including `ManuallyDrop<Self>`) are always layout-checked and rejected.
