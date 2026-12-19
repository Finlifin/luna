# Issue 0292: `emit_const_term_val` Silently Zeroes `const` Payload Enums, `const` `Array`s, and `const` `ErrorResult`s — 100%-Safe `SIGSEGV` (`O0=139`, `O2=232`) and Universal Constant Corruption

- **Severity**: **Sev-0** (100%-safe `const` enum type confusion & NULL-pointer dereference `SIGSEGV` at `-O0` / UB trap `232` at `-O2`, plus silent all-zero corruption of every `const` payload enum, `const` `Array`, and `const` `ErrorResult`)
- **Status**: `Resolved` (fixed on `swarm/fix-backend`: `emit_const_term_val` encodes payload `ValNominal` enums across `SingleVariantPayload`/`TaggedUnion`/`UnitTag`/`ZeroSized`, `ValError` across `LocalCompact`/`OpenTypeId128Align8`, `ValRecord`, and `ValTuple`/`ValListConcat` arrays; regression-tested in `fcu_backend_codegen_soundness_e2e`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/llvm_emit.rs:10186-10270` (`emit_const_term_val`)
  - `compiler/fcu_iir/src/lower.rs:9624-9745` (`lower_const_term_value`)

---

## Authoritative Specification

- **`docs/comptime/evaluation.md` & `docs/comptime/staging-and-splice.md`**:
  - A compile-time `const` value evaluated in the comptime VM and spliced into runtime code MUST preserve its exact runtime representation (enum discriminant and payload fields, fixed-size `Array<T, N>` elements, `ErrorResult` tag and ok/error payload, and anonymous record fields).
- **`docs/program-verification/safety.md`**:
  - Reading a well-typed `const` value of an enum type in safe code MUST NEVER fabricate an uninhabited or wrong variant tag (such as turning `SafeVal.num(42)` into `SafeVal.ptr(NULL)`).

---

## Minimal Self-Contained Repros

### Repro A — 14-Line 100%-Safe `SIGSEGV` from `const` Payload Enum (`w88_3c_const_enum_sigsegv.fl`)

```flurry
enum SafeVal {
    ptr(*i32),
    num(i32),
}

const C_SAFE: SafeVal = SafeVal.num(42);

fn main() -> i32 {
    -- C_SAFE is SafeVal.num(42), NEVER SafeVal.ptr!
    -- Yet emit_const_term_val zeroes C_SAFE to tag=0 (SafeVal.ptr) with payload=NULL!
    C_SAFE match {
        SafeVal.ptr(p) => p.*,
        SafeVal.num(v) => v,
    }
}
```

### Repro B — Silent All-Zero Corruption of `const` Payload Enums & `const` `Array<i32, 3>` (`w88_3_const_payload_enum_arr.fl`)

```flurry
enum Msg {
    empty,
    num(i32),
    pair(i32, i32),
}

const C_ENUM: Msg = Msg.num(42);
const C_PAIR: Msg = Msg.pair(10, 20);
const C_ARR: Array<i32, 3> = [11, 22, 33];

fn main() -> i32 {
    let a = C_ENUM match {
        Msg.empty => 1,
        Msg.num(v) => v,
        Msg.pair(x, y) => x + y,
    };
    let b = C_PAIR match {
        Msg.empty => 2,
        Msg.num(v) => v,
        Msg.pair(x, y) => x + y,
    };
    let c = C_ARR[0].* + C_ARR[1].* + C_ARR[2].*;
    -- Expected: a=42, b=30, c=66 -> total = 138
    a + b + c
}
```

### Repro C — `const` `ErrorResult` Silently Turned into `Ok(0)` (`w88_3b_const_err_opt.fl`)

```flurry
enum BoomErr {
    Fail(i32),
}

const C_ERR: !BoomErr i32 = error BoomErr.Fail(7);

fn main() -> i32 {
    C_ERR match {
        v! => 100 + v,
        error BoomErr.Fail(k) => k,
    }
}
```

---

## Exact Expected vs Actual Output

Commands executed against `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2`:

1. **`w88_3c_const_enum_sigsegv.fl`**:
   - `luna check`: exit `0`
   - `luna build --opt-level 0` & `--opt-level 2`: exit `0`
   - **Expected**: exit `42`
   - **Actual**: **`RUN_O0=139` (`Segmentation fault`)**, **`RUN_O2=232` (LLVM UB trap `ud2` after folding `load i32, ptr null`)**
2. **`w88_3_const_payload_enum_arr.fl`**:
   - `luna check` & `luna build`: exit `0`
   - **Expected**: exit `138` (`42 + 30 + 66`)
   - **Actual**: **`RUN_O0=3 | RUN_O2=3`** (`C_ENUM` became `Msg.empty` -> `1`, `C_PAIR` became `Msg.empty` -> `2`, `C_ARR` became `[0, 0, 0]` -> `0`)
3. **`w88_3b_const_err_opt.fl`**:
   - **Expected**: `C_ERR` matches `error BoomErr.Fail(7)` (`e = 7`; total `8` with `o = 1`)
   - **Actual**: **`RUN_O0=101 | RUN_O2=101`** (`C_ERR` became `Ok(0)` -> `100 + 0 = 100`!)

---

## Root Cause Analysis

1. In `compiler/fcu_iir/src/lower.rs:9716-9728` (`lower_const_term_value`):
   - Only `TermData::ValNominal { variant: Some(vidx), fields } if fields.is_empty()` is lowered directly to `IirOp::VariantUnit`.
   - Payload enums (`!fields.is_empty()`), `TermData::ValError`, `TermData::ValRecord`, and `TermData::ValListConcat` / constant `Array`s fall through to `IirOp::LitConstTerm`.
2. In `compiler/fcu_iir/src/llvm_emit.rs:10206-10270` (`emit_const_term_val`):
   ```rust
   TermData::ValNominal {
       ty: nom_ty,
       variant: Some(vidx),
       fields,
   } if fields.is_empty() => { ... }
   TermData::ValTuple(elems) => { ... }
   TermData::ValOptional { ty: opt_ty, value } => { ... }
   _ => Ok(self.sink.const_null(expected_ty)),
   ```
   - The guard `if fields.is_empty()` causes EVERY payload enum constant (`Msg.num(42)`, `SafeVal.num(42)`) to fall into the catch-all `_ => Ok(self.sink.const_null(expected_ty))`, silently emitting all-zero bytes (tag `0`, payload `0`)!
   - `TermData::ValError`, `TermData::ValRecord`, and constant `Array` (`ValListConcat` / `ValTuple` of `Array`) are likewise absent from `emit_const_term_val` and silently lowered to `const_null(expected_ty)`!
   - Note also: `TermData::ValNominal { variant: None, fields }` (line 10186) blindly calls `build_insert_value` without handling `^attrs.packed.bit` integer-packed structs, and `ValOptional { value: None }` (line 10247) emits `const_null` without consulting `OptionCase.option_case_null()` when a non-zero niche sentinel is defined.

### Suggested Fix
- Lower `ValNominal` (both struct/bit-packed and payload enum variants across all `EnumPhysicalRepr` cases: `SingleVariantPayload`, `TaggedUnion`, `PatternEnum`), `ValError` (both `LocalCompact` and `OpenTypeId128Align8`), `ValRecord`, and constant `Array`s recursively in `lower_const_term_value` (or completely in `emit_const_term_val`), rather than silently falling back to `const_null`.
- Formal Z3 proof (`tmp/formals/deep-audit/round-84a05d05/w88_wave28/verify_w88_soundness.py`): `[0292] Bug SAT` + `[0292] Fix UNSAT`.
