# Issue 0046: `^attrs.layout.discrete_tag` Skips Overlap/Duplicate Checks on Comptime Encodings and Rejects `width`-Only Fixed-Bit Enums in `^attrs.packed.bit`

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)
- **Severity**: High (Silent Variant Encoding Collisions on Comptime Enum Values + False Rejection of Valid Fixed-Bit Enums in `packed.bit`)
- **Category**: Enum Representation Validation (`nominals.rs`) / Comptime Evaluation / Bit-Packed Layout
- **Baseline Binary**: `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`
- **Sysroot**: `/home/fin/luna/tmp/formals/row-layout-consistency/library`
- **Repro Suite**: `/home/fin/luna/tmp/formals/deep-audit/batch_f6/` (`p7_1`..`p7_5`)

---

## 1. Summary

In `compiler/fcu_elab/src/nominals.rs`, enum representation checking for `^attrs.layout.discrete_tag` / `base_type` / `width` has two clear defects:

1. **Defect A — Comptime-evaluated variant encodings bypass `E2105` overlap and duplicate checks**:
   - `p7_2`: `comptime fn bad_code() -> u8 { 0xA5u8 }` with `empty = bad_code()` and `data: 0xA (payload: BitVec<4>)` under `^attrs.layout.base_type(u8) ^attrs.layout.discrete_tag` **passes `check` (`rc=0`)**, whereas the literal control `empty = 0xA5` (`p7_1`) properly fails with `E2105: enum variant data bit pattern overlaps with variant empty`.
   - `p7_3`: `comptime fn ready_code() -> Symbol { .wire_ready }` with `ready = ready_code()` and `dup = .wire_ready` under `^attrs.layout.base_type(Symbol) ^attrs.layout.discrete_tag` **passes `check` (`rc=0`)**, whereas the literal control `ready = .wire_ready; dup = .wire_ready` (`p7_4`) properly fails with `E2105: duplicate Symbol encoding .wire_ready`.
   - Furthermore, skipping comptime `OwnedVariantKind::Const` causes `pattern_variant_specs.len() != variants.len()` (`nominals.rs:646`), silently omitting the enum from `fcu.pattern_enums`!
2. **Defect B — `^attrs.layout.width(W)` without `base_type` fails to register as a fixed-bit enum and is falsely rejected in `^attrs.packed.bit`**:
   - `p7_5`: `^attrs.layout.width(2) ^attrs.layout.discrete_tag enum Tag { a = 0, b = 2 }` used inside `^attrs.packed.bit struct HasTag { t: Tag, pad: BitVec<6> }` is falsely rejected with `E2101: invalid bit-packed struct layout: UnsupportedField`, directly contradicting `docs/type/user-defined-types/enums.md#L146` ("以及只给整体 width 时的 BitVec 表达式编码") and `docs/type/user-defined-types/structs.md#L69`.

---

## 2. Authoritative `docs/` Citations

- `docs/type/user-defined-types/enums.md` (L144, L146, L151–L171):
  - L144–L146: "`empty = 0xa5` 则与 `data` 的模式重叠，两者均拒绝……当前固定掩码实现支持这种混合，以及**只给整体 width 时的 BitVec 表达式编码；配置和表达式均通过 comptime invocation 取得**。"
  - L151–L171: "`comptime fn ready_code() -> Symbol { .wire_ready }` … `ready = ready_code()` … **编码之间必须互斥，重复时诊断给出冲突变体与 Symbol**……支持分组及已可求值的 comptime 表达式。"
- `docs/type/user-defined-types/structs.md` (L69):
  - "定宽位编码 `enum`（固定比特宽度的离散/位模式枚举，不含非位紧凑载荷或 `Drop`）：其精确位宽 `width`。"

---

## 3. Minimal Reproducers & Experimental Matrix

### Repro A1: Comptime Integer Encoding Overlap Bypass (`p7_2_enum_comptime_int_overlap.fl`)

```flurry
comptime fn bad_code() -> u8 { 0xA5u8 }

^attrs.layout.base_type(u8)
^attrs.layout.discrete_tag
enum Packet {
    empty = bad_code(),
    data: 0xA (payload: BitVec<4>),
}

fn main() -> i32 { 0 }
```

### Repro A2: Comptime Symbol Encoding Duplicate Bypass (`p7_3_enum_comptime_symbol_dup.fl`)

```flurry
comptime fn ready_code() -> Symbol { .wire_ready }

^attrs.layout.base_type(Symbol)
^attrs.layout.discrete_tag
enum Msg {
    ready = ready_code(),
    dup = .wire_ready,
}

fn main() -> i32 { 0 }
```

### Repro B: Valid `width(2)` Discrete-Tag Enum Falsely Rejected in `^attrs.packed.bit` (`p7_5`)

```flurry
^attrs.layout.width(2)
^attrs.layout.discrete_tag
enum Tag {
    a = 0,
    b = 2,
}

^attrs.packed.bit
struct HasTag {
    t: Tag,
    pad: BitVec<6>,
}

fn main() -> i32 { 0 }
```

### Experimental Matrix

| Case | Description | Expected | Actual `check` |
|---|---|---|---|
| `p7_1` (Control) | Literal `empty = 0xA5` vs `data: 0xA (payload: BitVec<4>)` | Reject `E2105` | **REJECT `E2105`** (correct) |
| `p7_2` | Comptime `empty = bad_code()` (`0xA5`) vs `data: 0xA (...)` | Reject `E2105` | **PASS (bug)** |
| `p7_4` (Control) | Literal `ready = .wire_ready; dup = .wire_ready` | Reject `E2105` | **REJECT `E2105`** (correct) |
| `p7_3` | Comptime `ready = ready_code()` (`.wire_ready`) vs `dup = .wire_ready` | Reject `E2105` | **PASS (bug)** |
| `p7_5` | `^attrs.layout.width(2) ^attrs.layout.discrete_tag enum Tag` in `^attrs.packed.bit` | Valid `BitVec<8>` layout (with `unsafe` required for sparse `raw.as(HasTag)`) | **FAIL `E2101` (false reject)** |

---

## 4. Exact Compiler Root Causes

- **Defect A**: `compiler/fcu_elab/src/nominals.rs:301-396` matches `OwnedVariantKind::Const(cexpr)` ONLY against syntactic AST literals (`OwnedLit::Symbol`, `OwnedLit::Integer`, and `Unary(Neg, Integer)`), returning `None` for any `comptime fn` call or const expression! Instead, `cexpr` must be evaluated via the comptime evaluator (`eval_comptime_expr` / `comptime_vm`) to obtain `TermData::ValSymbol` or `TermData::ValInt` / `ValBitVec` before running range checking, `seen_symbols` duplicate detection, and `pattern_checks` pairwise overlap verification.
- **Defect B**: `compiler/fcu_elab/src/nominals.rs:238-276` computes `base_int_info` strictly from `base_ty_opt.and_then(...)`. When only `^attrs.layout.width(W)` is supplied (`base_ty_opt == None`, `explicit_width == Some(W)`), `base_int_info` is `None`, so line 360 (`if let Some((bw, lo, hi)) = base_int_info`) skips recording `pattern_variant_specs` for all `a = 0, b = 2` variants, leaving `fcu.pattern_enums` empty for `Tag`.

---

## 5. Acceptance Criteria

1. `OwnedVariantKind::Const(cexpr)` evaluates general comptime expressions (including `comptime fn` calls and `const` bindings) for both `Symbol` and integer/`BitVec` encodings, rejecting `p7_2` and `p7_3` with `E2105` and populating `pattern_variant_specs` accurately.
2. `^attrs.layout.width(W)` + `^attrs.layout.discrete_tag` enums derive `(W, 0, (1<<W)-1)` encoding bounds when `base_ty_opt` is absent, register properly in `fcu.pattern_enums`, and are accepted as fields inside `^attrs.packed.bit` structs (with `restricted = !exhaustive` enforcing `unsafe` on `raw.as(HasTag)` for sparse encodings).
3. *(Documentation cleanup note)*: `docs/type/user-defined-types/enums.md` lines 128–129 & 154–155 still show legacy `.base_type` / `.discrete_tag` inside enum bodies instead of `^attrs.layout.base_type(...)` / `^attrs.layout.discrete_tag`; keep the docs synchronized with `docs/comptime/official-attribute-keys.md`.
