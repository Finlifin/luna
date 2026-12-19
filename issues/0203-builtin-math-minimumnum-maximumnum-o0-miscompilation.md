# Issue 0203: `builtin.math.minimumnum` / `maximumnum` Miscompile at `-O0` (Returning Wrong Operand Across `f64`/`f32`/`f16`/`bf16`)

- **Severity**: Sev-0 (Silent `-O0` vs `-O2` miscompilation in core `builtin.math` intrinsics)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `1039d44e`. Originally: Open on `dev@ba924ba9` (`luna-s1-wave18`)
- **Affected Subsystem**:
  - `compiler/luna/src/host/llvm_capi_builder.rs:6505-6512` (direct emission of `@llvm.minimumnum.*` / `@llvm.maximumnum.*`)
  - `library/builtin/numeric/math_intrinsics.fl:442-468` (`minimumnum`, `maximumnum`)

## Authoritative Contract

`library/builtin/numeric/math_intrinsics.fl:442-445`:
```flurry
{-
  LLVM minimumNumber/maximumNumber: any single NaN yields to a number.
  Signed zeros are ordered -0.0 < +0.0. No fast-math flags are requested.
-}
```

For finite ordered inputs `a = 5.0`, `b = 1.0`:
- `minimumnum(5.0, 1.0)` MUST return `1.0` at all optimization levels (`-O0` and `-O2`).
- `maximumnum(5.0, 1.0)` MUST return `5.0` at all optimization levels (`-O0` and `-O2`).
- `minimumnum(+0.0, -0.0)` MUST return `-0.0` (`signbit == true`).

## Minimal Self-Contained Repro

File: `tmp/formals/deep-audit/round-84a05d05/w63_wave3/w63_3h_minmaxnum_orders.fl`

```flurry
use std.sync.atomics.{AtomicOrdering, AtomicU64, static_atomic_u64};
static A: AtomicU64 = static_atomic_u64(0x4014000000000000u64); -- 5.0
static B: AtomicU64 = static_atomic_u64(0x3FF0000000000000u64); -- 1.0

^attrs.compilation.inline_never
fn probe(a: f64, b: f64) -> i32 {
    var mask = 0;
    if builtin.math.minimumnum(a, b) != 1.0f64 { mask = mask + 1; }
    if builtin.math.minimumnum(b, a) != 1.0f64 { mask = mask + 2; }
    if builtin.math.maximumnum(a, b) != 5.0f64 { mask = mask + 4; }
    if builtin.math.maximumnum(b, a) != 5.0f64 { mask = mask + 8; }
    let a32 = a.as(f32);
    let b32 = b.as(f32);
    if builtin.math.minimumnum(a32, b32) != 1.0f32 { mask = mask + 16; }
    if builtin.math.minimumnum(b32, a32) != 1.0f32 { mask = mask + 32; }
    if builtin.math.maximumnum(a32, b32) != 5.0f32 { mask = mask + 64; }
    if builtin.math.maximumnum(b32, a32) != 5.0f32 { mask = mask + 128; }
    mask
}

pub fn main() -> i32 {
    let a = builtin.math.f64_from_bits(A.load(AtomicOrdering.relaxed));
    let b = builtin.math.f64_from_bits(B.load(AtomicOrdering.relaxed));
    probe(a, b)
}
```

(Also verified for signed zero `minimumnum(+0.0f64, -0.0f64)` in `w63_3f_minnum_o0_o2.fl`.)

## Exact Expected vs Actual Output

Commands:
```bash
LUNA=tmp/formals/deep-audit/luna-s1-wave18
SYS=tmp/formals/deep-audit/library-s1-wave18
$LUNA build tmp/formals/deep-audit/round-84a05d05/w63_wave3/w63_3h_minmaxnum_orders.fl --sysroot $SYS --opt-level 0 -o /tmp/w63_3h_o0 && /tmp/w63_3h_o0; echo "O0=$?"
$LUNA build tmp/formals/deep-audit/round-84a05d05/w63_wave3/w63_3h_minmaxnum_orders.fl --sysroot $SYS --opt-level 2 -o /tmp/w63_3h_o2 && /tmp/w63_3h_o2; echo "O2=$?"
```

- **Expected**: `O0=0`, `O2=0`
- **Actual**:
  - **`O0=85`** (`1 + 4 + 16 + 64`):
    - `minimumnum(5.0f64, 1.0f64)` returned **`5.0f64`** (should be `1.0f64`)!
    - `maximumnum(5.0f64, 1.0f64)` returned **`1.0f64`** (should be `5.0f64`)!
    - `minimumnum(5.0f32, 1.0f32)` returned **`5.0f32`** (should be `1.0f32`)!
    - `maximumnum(5.0f32, 1.0f32)` returned **`1.0f32`** (should be `5.0f32`)!
    - (And `f16`/`bf16` inherit the same `f32` bug because `math_intrinsics.fl:452,464` widen them to `f32`.)
  - **`O2=0`** (correct!)
- In `w63_3f_minnum_o0_o2.fl`: **`O0=3`**, **`O2=0`** (both `minimumnum(5.0, 1.0)` AND `minimumnum(+0.0, -0.0)` miscompiled at `-O0`!).

## Root Cause Analysis

`compiler/luna/src/host/llvm_capi_builder.rs:6505-6512` emits raw `@llvm.minimumnum.{f32,f64}` and `@llvm.maximumnum.{f32,f64}` calls. On x86-64 hosts with AVX-512 enabled, LLVM's `-O0` backend (`CodeGenOptLevel::None`) miscompiles `@llvm.minimumnum` / `@llvm.maximumnum` when lowering the masked `VMOVSD` / `VMOVSS` NaN-select sequence.

Actual `objdump -d` of `minimumnum<f64>` from `w63_3e_comptime_math_diverge_o0`:
```asm
175c: vmovsd -0x10(%rsp),%xmm1        # xmm1 = a
1762: vmovsd -0x8(%rsp),%xmm3         # xmm3 = b
...
1789: vminsd %xmm0,%xmm1,%xmm0        # xmm0 = min(a, b) = 1.0
178d: vmovaps %xmm1,%xmm2             # xmm2 = a (= 5.0!)
1791: vcmpordsd %xmm1,%xmm1,%k1       # k1 = !isnan(a) (= 1!)
1798: vmovsd %xmm2,%xmm1,%xmm0{%k1}   # BUG: if !isnan(a), overwrites xmm0 with xmm2 (a = 5.0)!
179e: ret
```

Because `vmovsd` clobbers the `vminsd` result in `%xmm0` with `%xmm2` (`a`) whenever `a` is not NaN, `minimumnum(a, b)` returns `a` whenever `a > b` (and `maximumnum(a, b)` returns `b` whenever `a > b`) at `-O0`.

## Recommended Fix

In `compiler/luna/src/host/llvm_capi_builder.rs:6505-6512` (for `"minimumnum"` / `"maximumnum"`), lower IEEE-754 `minimumNumber` / `maximumNumber` explicitly in LLVM IR using standard `fcmp` + `select` (handling `isnan(a)`, `isnan(b)`, signed zeros `-0.0 < +0.0` via bitcast signbit comparison when `a == b`, and `a < b` / `a > b`), rather than relying on LLVM's broken x86-64 AVX-512 `-O0` lowering of `@llvm.minimumnum` / `@llvm.maximumnum`. LLVM's `-O2` optimizer cleanly folds the explicit IR to optimal `vminsd`/`vmaxsd` instructions while keeping `-O0` 100% sound and deterministic across all x86-64 microarchitectures.
