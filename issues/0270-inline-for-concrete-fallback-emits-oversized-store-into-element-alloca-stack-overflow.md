# Issue 0270: `elaborate_inline_for_expr` Fallback in Concrete Runtime Functions Emits Oversized Store into Element Alloca (Stack Buffer Overflow `SIGSEGV`, Type Confusion, and `Drop` Leaks)

- **Severity**: Sev-0 (6-line 100%-safe stack buffer overflow `SIGSEGV` at `-O0`, silent wrong value / `Vec` raw heap pointer reinterpretation at `-O2`, and `Drop` leaks)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `52709122`. Originally: Open on `luna-s1-astra2` (`dev@f5b1ca64`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:26262-26310` (`elaborate_inline_for_expr` "open/parametric fallback" executes on concrete runtime iterables and emits `emit_let_pattern(el_pat /* elem_ty */, iter_e /* iter_ty */)`!)

## Authoritative Specification
- `docs/comptime/index.md` / `inline for` semantics:
  - `inline for` must either statically unroll a compile-time-known sequence (`0..N`, comptime `meta.List`, tuple) with properly projected elements, or reject non-comptime / un-unrollable iterables at compile time.
  - Emitting a `LetPattern` whose pattern binding type (`elem_ty`) does not match its initializer expression type (`iter_ty`) violates basic type soundness and LLVM stack allocation bounds.

## Minimal Self-Contained Repros

### Repro A — Plain `u64` Tuple `inline for` Stack Buffer Overflow (`w83_1b_inline_for_tuple_stack_overflow.fl`)
```flurry
fn test_plain_inline_for_tuple() -> u64 {
    let tup = (10u64, 20u64, 30u64, 40u64);
    var sum: u64 = 0u64;
    inline for item in tup {
        sum = sum + item;
    }
    return sum;
}

fn main() -> i32 {
    return test_plain_inline_for_tuple().as(i32);
}
```

### Repro B — `inline for` Over `Vec<u64>` Stack Buffer Overflow & Heap Pointer Reinterpretation (`w83_1c_inline_for_vec_type_confusion_stack_overflow.fl`)
```flurry
use std.collections.Vec;

fn test_inline_for_vec() -> u64 {
    var v = Vec<u64>.new();
    v.push(42u64);
    var out: u64 = 0u64;
    inline for item in v {
        out = item;
    }
    return out;
}

fn main() -> i32 {
    let x = test_inline_for_vec();
    if x == 42u64 { return 0; }
    return 7;
}
```

### Repro C — `inline for` Over Tuple of `Drop` Structs (`w83_1_inline_for_tuple_early_return_drop.fl`)
```flurry
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static DROPS: AtomicU64 = static_atomic_u64(0u64);

struct Track { id: u64 }
impl Drop for Track {
    fn drop(*self) -> void {
        let _ = DROPS.fetch_add(self.id.*, AtomicOrdering.seq_cst);
    }
}

fn test_inline_for_tuple_early_return() -> u64 {
    let tup = (Track { id: 10u64 }, Track { id: 20u64 }, Track { id: 30u64 });
    inline for item in tup {
        let _ = item;
        return 1u64;
    }
    return 2u64;
}

fn main() -> i32 {
    let _ = test_inline_for_tuple_early_return();
    return DROPS.load(AtomicOrdering.seq_cst).as(i32);
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`):
- **Repro A (`w83_1b`)**:
  - Expected: either unroll all 4 elements (`sum == 100`) or reject `inline for` over a non-comptime tuple with a compile error.
  - Actual: `check_rc=0`, **`O0=139 (SIGSEGV)` | `O2=10`** (32-byte tuple stored directly into 8-byte `item: u64` stack alloca, smashing the stack frame at `-O0` and returning only element 0 `10` at `-O2`!).
- **Repro B (`w83_1c`)**:
  - Expected: compile error (`inline for` requires compile-time-known iterable, not runtime `Vec<u64>`).
  - Actual: `check_rc=0`, **`O0=139 (SIGSEGV)` | `O2=7`** (24-byte `Vec<u64>` stored into 8-byte `item: u64` stack alloca, reinterpreting `Vec.raw_addr` heap pointer as `u64`!).
- **Repro C (`w83_1`)**:
  - Expected: compile error or all 3 `Track`s dropped (`DROPS == 60`).
  - Actual: `check_rc=0`, **`O0=139 (SIGSEGV)` | `O2=10`** (emitted LLVM IR literally contains `%local_1 = alloca { i64 }, align 8` followed by `store { { i64 }, { i64 }, { i64 } } %load_0, ptr %local_1, align 8`, smashing 16 bytes past `%local_1` and leaking `Track(20)` + `Track(30)`!).
- Additionally, `w83_3b` confirms `elab.in_symbolic_inline_fallback = true` (`line 26264`) suppresses `E2266`/`E2268`/`E2503` checks inside `inline for` body during `luna check`.

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w83_wave23/verify_w83_soundness.py::verify_0270_inline_for_fallback_stack_overflow`:
- Counterexample: `[in_concrete_fn = True, uses_fallback = True, sizeof_iter = 32, sizeof_elem = 8]` -> stack buffer overflow (`sizeof_iter > sizeof_elem`).

## Root Cause Analysis
In `compiler/fcu_elab/src/exprs.rs:26262-26310`:
1. Case 1 of `elaborate_inline_for_expr` only unrolls `TakeTupleIndexed` / `TakeTupleEnumerate`, not plain runtime tuples `tup` or fixed-size `Array<T, N>`.
2. When `iter_id` does not match Case 1 / Case 2 / Case 2.5 / Case 3, the function falls into `// Fallback (open/parametric inline for in unspecialized check mode)` **without checking whether `iter_ty` is actually open/parametric or whether the enclosing function is generic!**
3. That fallback extracts `elem_ty` (e.g., `u64` from `Tuple<u64, u64, u64, u64>` or `Vec<u64>`), elaborates `pat_id` with `elem_ty`, and emits `elab.body.emit_let_pattern(el_pat.pat_id, iter_e, ...)` — binding a `sizeof(elem_ty)` pattern local directly to a `sizeof(iter_ty)` initializer! LLVM emission then stores the full `iter_ty` aggregate directly into the smaller `elem_ty` stack alloca, overflowing the stack frame.

## Recommended Fix
1. Only allow the symbolic fallback when `iter_ty` is genuinely open/parametric (contains a rigid/bound type or comptime parameter) AND the function is being checked in unspecialized generic mode (never emitted to concrete IIR).
2. In concrete functions, either unroll known-length `Tuple` / `Array<T, N>` iterables by projecting each element (`emit_field` / constant index) or emit a compile-time error (`E2223`/`E2503`) rejecting non-comptime iterables like `Vec<T>` in `inline for`.
3. Never emit `emit_let_pattern(el_pat, iter_e)` when `el_pat`'s type (`elem_ty`) differs from `iter_e`'s type (`iter_ty`).
