# Issue 0225: Comptime Nominal Type Application Discards Named-Arg Labels (Silent Transposition), Omits Default Params (Type-Identity Split-Brain & Layout Crash), and Bypasses Arity/`requires` Validation

- **Severity**: **Sev-0 (100%-Safe Silent Type-Argument Transposition / Type-Identity Split-Brain / Arity & Bound Bypass)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `652734f3`. Originally: `Open` on `dev@ba924ba9` (`luna-s1-wave18`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:13438-13488` (comptime branch of nominal type / normal-form head application)
  - `compiler/comptime_vm/src/vm.rs:2931-2954` (`ExprView::NominalType` evaluation)
- **Authoritative Citations**:
  - `docs/comptime/normalization-and-instantiation.md` (canonical instantiation, named parameter resolution, and default clause arguments)
  - `docs/type/type-identity.md` (type equality must be invariant across comptime/runtime and default vs explicit arguments)
  - `docs/type/runtime-dependent-type.md` & `docs/compilation/runtime-dependent-types.md` (default `quote .allocator = DefaultAllocator.default` canonical identity)

---

## Summary

When a parameterized nominal type (e.g., `Pair<.B = u64, .A = u8>`, `Vec<u64>`, `Box<i32>`, `FixedBuf<u32>`, `NeedCopy<Vec<u64>>`, `Pair<i32>`) is written in **any comptime context** (`pure comptime fn`, `const`, `comptime` block), `compiler/fcu_elab/src/exprs.rs:13454-13488` completely bypasses `resolve_decl_as_type_with_raw_args` and instead pushes the raw argument expressions **positionally** into `emit_nominal_type`:

```rust
for a in args {
    match a {
        OwnedArg::Positional(ae)
        | OwnedArg::Named(_, ae)   // <-- DROPS THE PARAMETER NAME!
        | OwnedArg::Implicit(ae)
        | OwnedArg::PostLambda(ae) => {
            let (ir_a, _) = elaborate_expr(exec, elab, file, *ae, None)?;
            nf_inputs.push(body_ir::NormalFormArgumentInput::Value(ir_a));
        }
        ...
    }
}
let e = if is_nominal_type {
    elab.body.emit_nominal_type(decl, &[], None, None, &nf_inputs, ty_ty, range)
}
```

This causes **four severe, live-proven soundness and correctness failures**:

1. **Silent Named Type-Argument Transposition (Sev-0 Type Confusion)**:
   - `Pair<.B = u64, .A = u8>` inside a `comptime fn` drops `.B` and `.A` and constructs **`Pair<u64, u8>`** instead of `Pair<u8, u64>`!
   - `NamedPair() == Pair<u8, u64>` evaluates to **`false`**, `NamedPair() == Pair<u64, u8>` evaluates to **`true`**, and `let p: NamedPair() = Pair<u64, u8> { a: 0x1122334455667788u64, b: 9u8 };` passes `check` and runs with **`R0_RC=7 | R2_RC=7`**!
2. **Runtime-Dependent Allocator Type-Identity Split-Brain on ALL Stdlib Containers (`Vec`, `Box`, `HashMap`, `VecDeque`, etc.)**:
   - Because default parameters (`.A: Type = DefaultAllocator`, `quote .allocator: lift *A = DefaultAllocator.default`) are omitted, `Vec<u64>` in comptime evaluates to `Nominal(Vec, [u64])` (1 arg) instead of `Nominal(Vec, [u64, DefaultAllocator, RuntimeGlobal(DefaultAllocator)])` (3 args)!
   - Therefore **`Vec<u64> == Vec<u64, .A = DefaultAllocator, .allocator = DefaultAllocator.default>`** and **`Box<i32> == Box<i32, .A = DefaultAllocator, .allocator = DefaultAllocator.default>`** both evaluate to **`false`** (`R0_RC=7 | R2_RC=7`)!
   - Returning `Vec<u64>` or `Box<i32>` from ANY `comptime fn -> Type` (including `defer PickVec(b)`) breaks type-checking with the absurd self-contradictory diagnostic:
     `[E2202] Error: type mismatch: expected Vec<u64> (def #13444), found Vec<u64> (def #13444)`!
3. **Comptime Layout Crash on Generic Structs with Default Const Params**:
   - For `struct FixedBuf where T: Type, .N: usize = 4usize { data: [T, N] }`, `const SZ: usize = Type.size_of(FixedBuf<u32>);` fails with:
     `[E2503] Error: const evaluation failed: layout error: cannot compute layout of unresolved type TermId(L6:1)` because `.N` is left unbound (`Bound(1)`).
4. **Arity & `requires` Validation Completely Bypassed**:
   - `Pair<i32>` (too few args), `Pair<i32, i32, i32, i32>` (too many args), and `NeedCopy<Vec<u64>>` (violating `requires T :- Copy`) all pass `luna check` AND `luna build` with zero diagnostics, leaking malformed `Nominal` types with unbound `Bound` variables (`p.b` has type `_`) into signatures and `Type.size_of(...)`.

---

## Minimal Self-Contained Repros

### Repro 1: Silent Named Type-Argument Transposition (`w71_6c_comptime_nominal_all.fl`)
```flurry
struct Pair where A: Type, B: Type {
    a: A,
    b: B,
}

pure comptime fn NamedPair() -> Type {
    Pair<.B = u64, .A = u8>
}

const EQ_PAIR_RIGHT: bool = NamedPair() == Pair<u8, u64>;
const EQ_PAIR_SWAPPED: bool = NamedPair() == Pair<u64, u8>;

pub fn main() -> i32 {
    -- Expected: type error (`NamedPair()` is `Pair<u8, u64>`, NOT `Pair<u64, u8>`).
    let p: NamedPair() = Pair<u64, u8> { a: 0x1122334455667788u64, b: 9u8 };
    var mask = 0;
    if not EQ_PAIR_RIGHT { mask = mask + 1; }
    if EQ_PAIR_SWAPPED { mask = mask + 2; }
    if p.b == 9u8 { mask = mask + 4; }
    mask
}
```

### Repro 2: Stdlib Allocator Container Type-Identity Split-Brain (`w71_5h_split_brain.fl` & `w71_5a_defer_vec_ok.fl`)
```flurry
use std.collections.Vec;
use std.mem.{Box, DefaultAllocator};

pure comptime fn PickVec(b: bool) -> Type {
    if b { Vec<u64> } else { i32 }
}

const EQ_DEFAULT_VS_EXPLICIT: bool =
    Vec<u64> == Vec<u64, .A = DefaultAllocator, .allocator = DefaultAllocator.default>;
const EQ_PICK_VS_EXPLICIT: bool =
    PickVec(true) == Vec<u64, .A = DefaultAllocator, .allocator = DefaultAllocator.default>;
const EQ_BOX_VS_EXPLICIT: bool =
    Box<i32> == Box<i32, .A = DefaultAllocator, .allocator = DefaultAllocator.default>;

pub fn main() -> i32 {
    var mask = 0;
    if not EQ_DEFAULT_VS_EXPLICIT { mask = mask + 1; }
    if not EQ_PICK_VS_EXPLICIT { mask = mask + 2; }
    if not EQ_BOX_VS_EXPLICIT { mask = mask + 4; }
    mask
}
```

And returning `Vec<u64>` via `defer` or `PickVec(true)`:
```flurry
use std.collections.Vec;

pure comptime fn PickVec(b: bool) -> Type {
    if b { Vec<u64> } else { i32 }
}

fn take_picked(comptime b: bool, x: defer PickVec(b)) -> usize {
    inline if b { x.len() } else { x.as(usize) }
}

pub fn main() -> i32 {
    var v = Vec<u64>.new();
    v.push(10u64);
    take_picked(true, v).as(i32)
}
```

### Repro 3: Comptime `Type.size_of` Crash on Default Const Param (`w71_6a`) & Arity/`requires` Bypass (`w71_6e`)
```flurry
struct FixedBuf where T: Type, .N: usize = 4usize {
    data: [T, N],
}
const SZ_DIRECT_BUF: usize = Type.size_of(FixedBuf<u32>);
```

```flurry
use std.collections.Vec;

struct NeedCopy where T: Type, requires T :- Copy { val: T }
struct Pair where A: Type, B: Type { a: A, b: B }

pure comptime fn ForgeNeedCopy() -> Type { NeedCopy<Vec<u64>> }
pure comptime fn BadArity() -> Type { Pair<i32> }
pure comptime fn TooManyArgs() -> Type { Pair<i32, i32, i32, i32> }

fn use_bad_arity(p: BadArity()) -> i32 {
    let _ = p.b;
    p.a
}

pub fn main() -> i32 {
    let _ = Type.size_of(TooManyArgs());
    0
}
```

---

## Exact Expected vs Actual Output

- **Repro 1 (`w71_6c_comptime_nominal_all.fl`)**:
  - **Expected**: `luna check` MUST reject `let p: NamedPair() = Pair<u64, u8> { ... }` (because `NamedPair() == Pair<u8, u64>`).
  - **Actual**: `CHECK_RC=0`, `B0_RC=0`, **`R0_RC=7`**, `B2_RC=0`, **`R2_RC=7`** (`EQ_PAIR_RIGHT == false`, `EQ_PAIR_SWAPPED == true`, `p.b == 9u8`!).
- **Repro 2a (`w71_5h_split_brain.fl`)**:
  - **Expected**: `R0_RC=0`, `R2_RC=0` (all three equalities MUST be `true`).
  - **Actual**: `CHECK_RC=0`, `B0_RC=0`, **`R0_RC=7`**, `B2_RC=0`, **`R2_RC=7`** (all three equalities are `false`!).
- **Repro 2b (`w71_5a_defer_vec_ok.fl`)**:
  - **Expected**: `CHECK_RC=0`, compiles & runs returning `1`.
  - **Actual**: `CHECK_RC=1`:
    ```
    [E2202] Error: type mismatch: expected `Vec<u64> (def #13444)`, found `Vec<u64> (def #13444)`
    ```
- **Repro 3a (`FixedBuf<u32>`)**:
  - **Expected**: `SZ_DIRECT_BUF == 16`.
  - **Actual**: `CHECK_RC=1`:
    ```
    [E2503] Error: const evaluation failed for `SZ_DIRECT_BUF`: layout error: cannot compute layout of unresolved type TermId(L6:1)
    ```
- **Repro 3b (`w71_6e_comptime_nominal_exploit.fl`)**:
  - **Expected**: `luna check` rejects `Pair<i32>` (wrong arity), `Pair<i32, i32, i32, i32>` (wrong arity), and `NeedCopy<Vec<u64>>` (unsatisfied `requires T :- Copy`).
  - **Actual**: `CHECK_RC=0`, `B0_RC=0`, `R0_RC=0` (all accepted silently!).

---

## Formal Z3 SMT Verification

Verified in `tmp/formals/deep-audit/round-84a05d05/w71_wave11/verify_w71_soundness.py`:
- `[0225-A Named-arg transposition] SAT`: `Pair<.B=u64, .A=u8> -> spec=(u8, u64)` vs `impl=(u64, u8)`.
- `[0225-B Default-arg omission] SAT`: `runtime Nominal arity=3` vs `comptime Nominal arity=1`.

---

## Root Cause Analysis

In `compiler/fcu_elab/src/exprs.rs:13454-13488`, the `if in_comptime_ctx` branch handles `is_nominal_type` by blindly iterating `args`, ignoring `OwnedArg::Named(name, ae)` labels, omitting missing defaulted parameters (including `quote` runtime-dependent defaults like `DefaultAllocator.default` and defaulted const/type params), and skipping arity and `requires` validation. In contrast, the non-comptime branch immediately below (`exprs.rs:13489-13525`) resolves named arguments, binds defaults, checks arity, and validates capabilities via `crate::sigs::resolve_decl_as_type_with_raw_args`.

---

## Recommended Fix

1. In `compiler/fcu_elab/src/exprs.rs:13454-13488`, bind nominal type arguments against the nominal declaration's full `where` parameter signature (just as `elaborate_nf_head_app_in_comptime` does for `NormalFormHead` and `resolve_decl_as_type_with_raw_args` does for runtime type position):
   - Map `OwnedArg::Named(name, ae)` to its declared parameter slot (rejecting unknown or duplicate labels).
   - Reject missing required parameters and excess positional parameters (arity check).
   - Materialize omitted defaulted parameters (type defaults, const defaults, and `quote` runtime-dependent defaults such as `TermKey::RuntimeGlobal(DefaultAllocator)`!) in exact canonical parameter order so `Nominal { decl, args }` in comptime produces the **exact same canonical `TermId`** as runtime elaboration.
   - Check nominal `requires` constraints once concrete arguments are evaluated (both statically when closed and in `comptime_vm` when instantiated dynamically).
2. Add regression tests covering named-arg reordering in comptime, `Vec<T>`/`Box<T>`/`defer PickVec(b)` equality and interoperability, `Type.size_of` on structs with defaulted const params, and rejection of arity / `requires` violations in comptime nominal type applications.
