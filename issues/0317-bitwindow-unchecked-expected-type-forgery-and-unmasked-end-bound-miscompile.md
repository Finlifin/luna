# Issue 0317: `BitWindow` (`bv[s..e]`) Blindly Adopts Any `expected` Type (Safe `Linear`/Invalid-Enum/Invalid-`char` Forgery) and Drops `(e - s)` Masking Bits

- **Severity**: **Sev-0** (100%-safe universal unchecked transmute bypassing `Linear`, `enum` discriminant validity, and Unicode `char` scalar validity; silent runtime data corruption on legitimate dynamic `BitVec` slices at both `-O0` and `-O2`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `3c1d49b9`. Originally: `Open` (live-verified on `luna-s1-upstream1` built from `dev@6db02240`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:10509-10516` (dynamic `BitVec` slice sets `res_ty = expected.unwrap_or_else(|| BitVec<w>)` without verifying `expected` is a `BitVec`)
  - `compiler/fcu_iir/src/llvm_emit.rs:8228-8230` (`IirInstView::BitWindow` calls `build_bit_extract_dyn(v, s, inst_ty)` without masking off bits at indices `>= (e - s)`)

## Authoritative `docs/` Citations

- `docs/type/primitive-types.md` / `docs/type/index.md`:
  - `BitVec<W>` indexing/slicing yields a `BitVec` containing strictly the bits in `[start, end)` (`(bv >> start) & ((1 << (end - start)) - 1)`).
  - Safe expressions must never silently transmute a `BitVec<W>` into an unrelated type (`Linear` newtype, `enum`, `char`, `*T`, `struct`), nor violate `char` Unicode scalar invariants or `enum` discriminant validity.

## Minimal Self-Contained Repros

### Repro A — 100%-Safe `Linear` Newtype Forgery from Thin Air (`w94_4e_bitwindow_forge_linear_newtype.fl`)

```flurry
newtype LinearToken = u64;
impl Linear for LinearToken {}

impl LinearToken {
    fn consume(self) -> u64 {
        return self.as(u64);
    }
}

fn forge_linear_token(v: u64, s: u32, e: u32) -> LinearToken {
    let bv: BitVec<64> = v'bitvec;
    return bv[s..e];
}

fn main() -> i32 {
    let tok: LinearToken = forge_linear_token(42u64, 0u32, 64u32);
    return tok.consume().as(i32);
}
```

### Repro B — 100%-Safe Invalid `enum` Discriminant (`99`) & Invalid Unicode `char` (`0x110000`) Forgery (`w94_4d_bitwindow_forge_enum_sigill.fl` & `w94_4f_bitwindow_forge_invalid_char.fl`)

```flurry
-- w94_4d: invalid enum tag 99 -> exhaustive match UB divergence (O0=3 vs O2=0)
enum Color { Red, Green, Blue }

fn forge_invalid_enum(v: u8, s: u32, e: u32) -> Color {
    let bv: BitVec<8> = v'bitvec;
    return bv[s..e];
}

fn main() -> i32 {
    let bad_c: Color = forge_invalid_enum(99u8, 0u32, 8u32);
    return bad_c match { Color.Red => 1, Color.Green => 2, Color.Blue => 3 };
}
```

```flurry
-- w94_4f: invalid Unicode scalar 0x110000 -> exhaustive match UB divergence (O0=124 vs O2=2)
fn forge_char(v: u32, s: u32, e: u32) -> char {
    let bv: BitVec<32> = v'bitvec;
    return bv[s..e];
}

fn main() -> i32 {
    let bad: char = forge_char(0x0011_0000u32, 0u32, 32u32);
    return bad match {
        '\x{0}'..='\x{D7FF}' => 1,
        '\x{E000}'..='\x{10FFFF}' => 2,
    };
}
```

### Repro C — Legitimate Dynamic `bv[s..e]` Leaks Unmasked High Bits (`w94_4a_bitwindow_wrong_bits.fl`)

```flurry
fn slice_dyn(bv: BitVec<8>, s: u32, e: u32) -> u8 {
    let w = bv[s..e];
    return w.as(u8);
}

fn main() -> i32 {
    let bv: BitVec<8> = 0xFFu8'bitvec;
    let st: u8 = bv[1..3].as(u8);              -- 0b11 == 3
    let dy: u8 = slice_dyn(bv, 1u32, 3u32);    -- MUST be 3, actually returns 0x7F == 127!
    if st == 3u8 and dy == 3u8 { return 0; }
    return dy.as(i32);
}
```

## Exact Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-s1-upstream1 --sysroot tmp/formals/deep-audit/library-s1-upstream1`:

| Repro | `luna check` | Expected | Actual `-O0` | Actual `-O2` |
|---|---|---|---|---|
| Repro A (`w94_4e_bitwindow_forge_linear_newtype.fl`) | **`EXIT 0`** (must reject!) | Type error (`E2202`) | **`42`** (forged `Linear`!) | **`42`** |
| Repro B1 (`w94_4d_bitwindow_forge_enum_sigill.fl`) | **`EXIT 0`** (must reject!) | Type error (`E2202`) | **`3`** | **`0`** (UB divergence!) |
| Repro B2 (`w94_4f_bitwindow_forge_invalid_char.fl`) | **`EXIT 0`** (must reject!) | Type error (`E2202`) | **`124`** | **`2`** (UB divergence!) |
| `*i32` / struct target (`w94_4b_bitwindow_forge_ptr_safe.fl`) | **`EXIT 0`** (must reject!) | Type error (`E2202`) | LLVM verifier ICE (`Trunc only produces integer`) | LLVM verifier ICE |
| Repro C (`w94_4a_bitwindow_wrong_bits.fl`) | `EXIT 0` | `0` (`dy == 3`) | **`127`** (`0x7F` unmasked!) | **`127`** (`0x7F` unmasked!) |

## Root Cause Analysis

1. **Defect 1 (Unchecked `expected` adoption — `compiler/fcu_elab/src/exprs.rs:10509-10516`)**:
   ```rust
   let res_ty = expected.unwrap_or_else(|| {
       TypeRef::from_closed(
           elab.pool().intern_term(elab.tid(), &TermKey::Primitive(Primitive::BitVec(w))),
       )
   });
   let e = elab.body.emit_bit_window(bv_e, s_ir, e_ir, res_ty, range);
   ```
   `expected` is adopted blindly without verifying that `expected` is a `BitVec<K>` (with valid width `K`). Any type whose LLVM representation is an integer (`newtype` over integer including `Linear` newtypes, unit `enum`, `char`, `bool`, bit-packed structs) passes both `luna check` and LLVM verification, silently forging arbitrary values. Non-integer types (`*i32`, ordinary structs) pass `luna check` and ICE the LLVM verifier (`Trunc only produces integer`).
2. **Defect 2 (Missing `(e - s)` bit mask — `compiler/fcu_iir/src/llvm_emit.rs:8228-8230`)**:
   `IirInstView::BitWindow` checks `s <= e <= w` and `s == e`, then computes `self.sink.build_bit_extract_dyn(v, s, inst_ty, "bitwin")`, which only performs `(v >> s)` truncated/extended to `inst_ty` (`BitVec<w>`). It never computes `len = e - s` and never masks with `(1 << len) - 1` (handling `len == w` without shift-overflow UB). Thus `0xFFu8'bitvec[1..3]` shifts right by 1 (`0x7F = 127`) and leaves all upper bits intact instead of masking to 2 bits (`0x03 = 3`).

## Formal Z3 Proof

Verified via `tmp/formals/deep-audit/round-84a05d05/w94_wave34/verify_w94_soundness.py` (`prove_0317`):
- **SAT (Defect A)**: `bv = 0x110000` violates Unicode scalar invariant `(c <= 0xD7FF) || (0xE000 <= c <= 0x10FFFF)` when adopted as `char`.
- **SAT (Defect B)**: `0xFF[1..3]` yields `impl = 127 (0x7F) != spec = 3 (0x03)`.
- **UNSAT (Fix)**: Applying `& mask(e - s)` makes `impl == spec` for all `0 <= s < e <= w`.
