# Issue 0044: Method Auto-Ref & `Drop` Glue on `^attrs.packed.{byte,bit}` Forge Unaligned `*T` Pointers (LLVM UB) and Crash Codegen

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)
- **Severity**: High (Safe Unaligned `*T` Pointer Forgery -> LLVM `align 8` UB + `packed.bit` LLVM Crash)
- **Category**: Packed Layout Safety (`E2211`) / Receiver Auto-Ref / Drop Glue Lowering
- **Baseline Binary**: `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`
- **Sysroot**: `/home/fin/luna/tmp/formals/row-layout-consistency/library`
- **Repro Suite**: `/home/fin/luna/tmp/formals/deep-audit/batch_f4/` (`f4_3a`, `f4_3c`) & `batch_f5/` (`f5_1a`, `f5_1b`, `f5_1c`)

---

## 1. Summary

While direct `.ref` (`s.field.ref`) and pointer-field projection (`p.field` on `p: *Packed`) properly emit `E2211: cannot take an aligned pointer to a field of a packed struct`, **three other paths bypass `E2211`** and produce misaligned aligned-pointer UB or LLVM emission crashes:

1. **Defect A — Method auto-ref on `^attrs.packed.byte` struct fields forges unaligned `*T` pointers in 100% safe code**:
   Calling a `*self` method on a field of a value-bound packed struct (`p.inner.get_ptr()` or `p.inner.read()` where `p: Packed` has `pad: u8` at offset 0 and `inner: Inner { v: i64 }` at **offset 1**) bypasses `E2211`. It produces a safe `*i64` pointer whose runtime address satisfies **`addr % 8 == 1`** (`O0/O2: rc=142`, i.e., `misalign=1, val=42`), and LLVM emits `load i64, ptr %load_13, align 8` on that 1-byte-aligned address (**LLVM alignment UB** — SIGBUS on strict-alignment targets, SIMD vector crash on x86-64).
2. **Defect B — Method auto-ref on nested `^attrs.packed.bit` struct fields passes `check` and crashes LLVM emission**:
   Calling `o.inner.read_code()` where `o: Outer` (`^attrs.packed.bit`, `pad: u3`, `inner: Inner`) passes `luna check` (`rc=0`) and then crashes `luna build` with `direct LLVM-C emission failed: (emit-error sink)`.
3. **Defect C — Compiler-synthesized `Drop` glue for `^attrs.packed.byte` structs passes an unaligned field pointer directly to `<Field>.drop(*self)`**:
   `synthesize_drop_glue_unit` (`compiler/luna/src/fcu_driver.rs:3036-3070`) takes `IirOp::PtrField` at offset 1 inside `<{ i8, { i64, ptr } }>` and passes it straight to `Trace.drop(*self)`, which executes `load ptr, ..., align 8` and `load i64, ..., align 8` on a misaligned address (**LLVM alignment UB**).

---

## 2. Authoritative `docs/` Citations

- `docs/type/user-defined-types/structs.md` (§紧凑布局, L51, L75):
  - L51 (`attrs.packed.byte`): "**禁止取得字段的对齐指针（`*FieldType`，如 `s.field.ref` 或 `p.field` 直接取址）**，允许持有整体结构指针 `*S`；字段读写按未对齐（`align 1`）访问执行。"
  - L75 (`attrs.packed.bit`): "**严禁对 `attrs.packed.bit` struct 的任意字段取任何指针（即使该字段偶然落在字节边界上也不允许）**；允许持有整体结构指针 `*S`。"

---

## 3. Minimal Reproducers & Experimental Matrix

### Repro A: Safe Unaligned `*i64` Forgery (`f5_1a_packed_byte_forge_unaligned_ptr.fl`)

```flurry
struct Inner {
    v: i64,
    fn get_ptr(*self) -> &self *i64 { self.v }
}

^attrs.packed.byte
struct Packed {
    pad: u8,
    inner: Inner,
}

fn main() -> i32 {
    let p = Packed { pad: 1u8, inner: Inner { v: 42i64 } };
    let ptr: *i64 = p.inner.get_ptr();
    let addr: usize = unsafe { ptr.as(usize) };
    let misalign = (addr % 8usize).as(i32);
    misalign * 100 + ptr.*.as(i32)
}
```

### Repro B: `^attrs.packed.bit` Field Method Crash (`f5_1b_packed_bit_method_self_ptr.fl`)

```flurry
^attrs.packed.bit
struct Inner {
    flag: bool,
    code: u3,
    fn read_code(*self) -> i32 { self.code.*.as(i32) }
}

^attrs.packed.bit
struct Outer {
    pad: u3,
    inner: Inner,
}

fn main() -> i32 {
    let o = Outer { pad: 5u3, inner: Inner { flag: true, code: 6u3 } };
    o.inner.read_code()
}
```

### Repro C: `^attrs.packed.byte` Drop Glue Unaligned `*self` (`f4_3c_packed_byte_with_drop.fl`)

```flurry
struct Trace { id: i64, log: *i32 }
impl Drop for Trace {
    fn drop(*self) {
        let cur = self.log.*.*;
        self.log.*.* = cur + self.id.*.as(i32);
    }
}

^attrs.packed.byte
struct PackedDrop {
    pad: u8,
    t: Trace,
}

fn main() -> i32 {
    var log = 0i32;
    do {
        let p = PackedDrop { pad: 1u8, t: Trace { id: 7i64, log: log.ref } };
        let _ = p.pad;
    };
    log
}
```

### Experimental Matrix

| Case | Description | Expected | Actual `check` | Build / Run |
|---|---|---|---|---|
| `f5_1a` | `p.inner.get_ptr()` on `^attrs.packed.byte` | Reject `E2211` (cannot auto-ref packed field) | **PASS (bug)** | O0/O2 `rc=142` (`addr % 8 == 1`, LLVM `align 8` load UB!) |
| `f4_3a` | `p.inner.read()` (`*self`) on `^attrs.packed.byte` | Reject `E2211` | **PASS (bug)** | O0/O2 `rc=42` (passes offset-1 `*Inner`!) |
| `f6_4e` | `let ptr: *i64 = p.inner.v.ref;` (nested `.ref` through `^attrs.packed.byte`) | Reject `E2211` | **PASS (bug)** | O0/O2 `rc=42` (forges unaligned `*i64` at offset 1!) |
| `f5_1b` | `o.inner.read_code()` (`*self`) on `^attrs.packed.bit` | Reject `E2211` | **PASS (bug)** | **LLVM emit crash (`emit-error sink`)** |
| `f4_3c` | `PackedDrop` dropping unaligned `t: Trace` at offset 1 | Copy `t` via `align 1` load into aligned temp, then call `Trace.drop(&tmp)` | PASS | Emits `getelementptr <{ i8, { i64, ptr } }>, ptr, 0, 1` -> `Trace.drop(ptr)` -> `load ..., align 8` (**LLVM UB**) |
| Control `f4_3b` | `take(p: *Packed) -> *i64 { p.val }` | Reject `E2211` | **REJECT `E2211`** (correct) | N/A |
| Control `f5_1c` | `read_via_ptr(p: *Packed) { p.inner.read() }` | Reject `E2211` | **REJECT `E2211`** (correct) | N/A |

---

## 4. LLVM IR Evidence

### Defect A (`f5_1a_packed_byte_forge_unaligned_ptr.fl`, `--opt-level 0`)

```llvm
  %local_0 = alloca <{ i8, { i64 } }>, align 8
  store <{ i8, { i64 } }> <{ i8 1, { i64 } { i64 42 } }>, ptr %local_0, align 1
  %addr_fld = getelementptr inbounds nuw <{ i8, { i64 } }>, ptr %local_0, i32 0, i32 1  ; offset 1!
  %call = call fastcc ptr @Inner.get_ptr(ptr %addr_fld)
  ...
  %ptr_load = load i64, ptr %load_13, align 8  ; <-- UB: align 8 load from addr % 8 == 1!
```

### Defect C (`f4_3c_packed_byte_with_drop.fl`, `--opt-level 0`)

```llvm
define fastcc void @PackedDrop.drop_glue(ptr %0) {
  %ptr_fld = getelementptr inbounds nuw <{ i8, { i64, ptr } }>, ptr %load_0, i32 0, i32 1 ; offset 1!
  call fastcc void @Trace.drop_glue(ptr %ptr_fld)
}
define fastcc void @Trace.drop(ptr %0) {
  %ptr_load  = load ptr, ptr %ptr_fld, align 8   ; <-- UB: align 8 load from offset 9!
  %ptr_load7 = load i64, ptr %ptr_fld6, align 8  ; <-- UB: align 8 load from offset 1!
```

---

## 5. Exact Compiler Root Causes

1. **Defects A & B (`adapt_method_receiver` auto-ref bypasses `E2211`)**:
   - `compiler/fcu_elab/src/exprs.rs:24534-24545`: when `target_depth > actual_depth` (auto-referencing a value receiver for a `*self` method), it emits `elab.body.emit_address_of(recv_e, ptr_ty, range)` without checking whether `recv_e` is a field projection (direct or nested) through any `PackedMode::Byte` or `PackedMode::Bit` struct!
   - By contrast, explicit `.ref` (`exprs.rs:1819-1832`) and pointer projection (`exprs.rs:16564-16574`) check `hdr.packed_mode != PackedMode::None as u8` and emit `E2211` (note: explicit `.ref` at `L1819` should also walk nested projections such as `p.inner.v.ref` through an outer packed struct!).
2. **Defect C (`synthesize_drop_glue_unit` passes raw unaligned `PtrField` to field drop glue)**:
   - `compiler/luna/src/fcu_driver.rs:3036-3070`: does not check `hdr.packed_mode == PackedMode::Byte as u8`. For a `PackedMode::Byte` struct whose field `ft` needs drop and has `align_of(ft) > 1`, drop glue MUST perform an unaligned (`align 1`) copy of the field into a properly aligned temporary stack slot and invoke `DropCallPtr` on the aligned temporary instead of taking an unaligned `PtrField` directly.

---

## 6. Acceptance Criteria

1. Auto-ref `*self` method calls on fields of `^attrs.packed.byte` or `^attrs.packed.bit` structs (direct or nested, e.g., `p.inner.get_ptr()`, `p.inner.read()`, `o.inner.read_code()`) are statically rejected with `E2211`.
2. Nested `.ref` through an outer packed struct (e.g., `p.inner.v.ref`) is also rejected with `E2211`.
3. `synthesize_drop_glue_unit` for `^attrs.packed.byte` structs copies unaligned `Drop` fields (`align > 1`) into a properly aligned stack temporary via `align 1` load before calling `<Field>.drop(*self)`, eliminating all `align > 1` loads/stores on unaligned addresses in emitted LLVM IR.
