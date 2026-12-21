# Issue 0039: `Any` Gradual Parameter/Return Acts as Safe Universal `transmute<A, B>` and `'bitvec` Causes Safe Stack Buffer Overflow (SIGSEGV)

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)
- **Severity**: Critical (Safe Arbitrary Pointer Forgery, Universal Type Transmutation, `Drop` Skipping & Safe Stack Buffer Overflow)
- **Category**: Type Soundness / Gradual Typing (`Any`) / BitVec View Validation
- **Baseline Binary**: `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`
- **Sysroot**: `/home/fin/luna/tmp/formals/row-layout-consistency/library`
- **Repro Suite**: `/home/fin/luna/tmp/formals/deep-audit/batch_f3/` (`f3_1a`, `f3_1b`, `f3_1c`, `p4`, `p5`, `p9`, `p10`, `p11`)

---

## 1. Summary

Two independent elaboration bugs in `compiler/fcu_elab/src/exprs.rs` completely break Flurry's safe-code type and memory safety guarantees without requiring `unsafe`:

1. **Defect A — `Any` acts as a zero-cost safe `transmute<A, B>` & arbitrary pointer forger**:
   A trivial safe function `fn pass_any(x: Any) -> Any { x }` is monomorphized on its argument type `A` (returning `A` by value in LLVM IR with no boxing or dynamic tag), while `unify_expected` unconditionally accepts `found.core == TermId::ANY_TYPE || expected.core == TermId::ANY_TYPE`. The caller then silently binds the returned `A` into a stack slot of **any unrelated type `B`** (`store A %call, ptr %local_B; load B, ptr %local_B`). In 100% safe code this forges arbitrary pointers (`usize -> *i32` -> **SIGSEGV `-11`**), transmutes unrelated structs (`StructA -> StructB` -> **SIGSEGV `-11`**), truncates `i32` to `bool`, and suppresses `Drop` (`Trace -> i128`, `drops == 0`).
2. **Defect B — `'bitvec` accepts arbitrary non-bitvec types via `.unwrap_or(64u32)` causing safe stack buffer overflow**:
   `exprs.rs:2814` computes the bit width of `v'bitvec` as `bit_width_of_term(exec, elab, v_ty.core, 0).unwrap_or(64u32)` with **no legality check**. Any non-bit-representable type (ordinary `struct`, `Drop` struct, `Linear` struct, pointer `*T`) is silently given type `BitVec<64>` (`alloca i64`, 8 bytes). When `v` is larger than 8 bytes (e.g., 16-byte `Trace { id: i32, log: *i32 }`), LLVM emits `store { i32, ptr } %load_1, ptr %local_2, align 8` — a **16-byte stack write into an 8-byte `alloca i64`**, causing a **safe stack buffer overflow (`SIGSEGV -11` at O0)** while completely skipping `Drop` (`O2: rc=0`) and erasing `Linear` (`Tok'bitvec` -> `O0/O2: rc=7`).

---

## 2. Authoritative `docs/` Citations

- `docs/type/comptime-gradual-dependent-type.md` (§正式定义, L27, L338, L351):
  - L27: "`Any` 是任意类型的描述……相容关系允许检查接纳相应未知描述，但**不把各具体类型或值合并为同一个东西**。"
  - L338: "`Any` 可以出现在返回描述中。是否合法取决于具体实例能否交付所需类型、操作与表示，不能只因名字出现便拒绝，也不能因其允许出现便假设通用装箱。"
  - L351: "可接受性检查和实际值转换必须同时成立。单独证明某项性质，不会产生传递该值所需的表示方案。"
- `docs/type/propositional-constraints/solver-protocol.md` (L182):
  - "`A ≈ Any` 且 `Any ≈ B` -> **不合并 `A`/`B`**。"
- `docs/type/user-defined-types/structs.md` (L73, L80) & `docs/type/user-defined-types/enums.md` (L33):
  - `'bitvec` is defined only for bit-representable POD types (fixed-width integers, `bool`, `char`, floats, `BitVec<W>`, fixed-width bit-encoded enums, and `^attrs.packed.bit` structs); ordinary structs, pointers, `Drop`, and `Linear` types are statically forbidden from raw bit-view reinterpretation.

---

## 3. Minimal Reproducers & Experimental Matrix

### Repro A1: Safe Pointer Forgery via `Any` (`f3_1b_any_forge_ptr_segfault.fl`)

```flurry
fn pass_any(x: Any) -> Any { x }

fn main() -> i32 {
    let p: *i32 = pass_any(0x1000usize);
    p.*
}
```

### Repro A2: Safe Struct Transmutation & Drop Erasure (`f3_1c`, `p11`)

```flurry
struct A { x: i64 }
struct B { p: *i32 }
fn pass_any(x: Any) -> Any { x }

fn main() -> i32 {
    let b: B = pass_any(A { x: 0x1000i64 });
    b.p.*
}
```

### Repro B: Safe Stack Buffer Overflow & `Drop` Erasure via `'bitvec` (`p9_bitvec_on_drop_struct.fl`)

```flurry
struct Trace { id: i32, log: *i32 }
impl Drop for Trace {
    fn drop(*self) { self.log.*.* = self.log.*.* + self.id.*; }
}

fn main() -> i32 {
    var log = 0i32;
    do {
        let t = Trace { id: 7, log: log.ref };
        let bv = t'bitvec;
        let _ = bv;
    };
    log
}
```

### Experimental Matrix

| Case | Description | Expected | Actual `check` | O0 Exit | O2 Exit |
|---|---|---|---|---|---|
| `f3_1b` | `let p: *i32 = pass_any(0x1000usize); p.*` | Compile error (`usize` != `*i32`) | **PASS (bug)** | **-11 (SIGSEGV)** | **-11 (SIGSEGV)** |
| `f3_1c` | `let b: B = pass_any(A { x: 0x1000 }); b.p.*` | Compile error (`A` != `B`) | **PASS (bug)** | **-11 (SIGSEGV)** | **-11 (SIGSEGV)** |
| `f3_1a` | `let b: bool = pass_any(42i32); b.as(i32)` | Compile error (`i32` != `bool`) | **PASS (bug)** | `0` (trunc) | `0` (trunc) |
| `p10` | `let big: i64 = pass_any(1u8);` | Compile error (`u8` != `i64`) | **PASS (bug)** | `1` (reads 7B uninit stack) | `1` |
| `p11` | `let fake: i128 = pass_any(Trace { ... });` | Compile error (`Trace` != `i128`) | **PASS (bug)** | `0` (`Drop` skipped!) | `0` (`Drop` skipped!) |
| `p7` | `fn transmute_any<A, B>(x: A) -> B { pass_any(x) }` | Compile error | **PASS (bug)** | LLVM emit crash (`emit-error sink`) | LLVM emit crash |
| `p9` | `let bv = t'bitvec;` on 16B `Trace` (`Drop`) | Compile error (not bitvec-viewable) | **PASS (bug)** | **-11 (SIGSEGV stack overflow!)** | `0` (`Drop` skipped!) |
| `p4` | `let bv = tok'bitvec;` on `Linear` `Tok` | Compile error (not bitvec-viewable / `Linear`) | **PASS (bug)** | `7` (`Linear` erased!) | `7` (`Linear` erased!) |
| `p5` | `let bv = p'bitvec;` on `*i32` | Compile error (pointer not bitvec-viewable in safe code) | **PASS (bug)** | `1` (leaks raw ptr addr) | `1` |
| Control `f2_4c` | `comptime` `let a: Any = i32; let b: Any = bool; assumes a == b;` | Compile error | **REJECT `E2503`** (correct) | N/A | N/A |

---

## 4. LLVM IR Evidence

### Defect A (`f3_1b_any_forge_ptr_segfault.fl`, `--opt-level 0`)

```llvm
define fastcc i32 @_FL3F...main...() #0 {
entry:
  %local_0 = alloca ptr, align 8
  %call = call fastcc i64 @_FL3F...pass_any...(i64 4096)
  store i64 %call, ptr %local_0, align 8   ; <-- stores i64 4096 into ptr slot!
  %load_0 = load ptr, ptr %local_0, align 8
  %ptr_load = load i32, ptr %load_0, align 4
  ret i32 %ptr_load
}
```

### Defect B (`p9_bitvec_on_drop_struct.fl`, `--opt-level 0`)

```llvm
define fastcc i32 @_FL3F...main...() #0 {
entry:
  %local_2 = alloca i64, align 8           ; <-- 8-byte stack slot (from `.unwrap_or(64u32)`)
  %local_1 = alloca { i32, ptr }, align 8  ; <-- 16-byte Trace struct
  %local_0 = alloca i32, align 4
  store i32 0, ptr %local_0, align 4
  %agg_ins = insertvalue { i32, ptr } { i32 7, ptr undef }, ptr %local_0, 1
  store { i32, ptr } %agg_ins, ptr %local_1, align 8
  %load_1 = load { i32, ptr }, ptr %local_1, align 8
  store { i32, ptr } %load_1, ptr %local_2, align 8  ; <-- 16B write into 8B alloca -> STACK OVERFLOW!
  %load_2 = load i64, ptr %local_2, align 8
  ...
```

---

## 5. Exact Compiler Root Causes

1. **Defect A (`Any` return type bypasses call-site monomorphized return verification)**:
   - `compiler/fcu_elab/src/exprs.rs:22306-22307` (`unify_expected`): unconditionally succeeds whenever `found.core == TermId::ANY_TYPE || expected.core == TermId::ANY_TYPE`.
   - When calling a function returning `Any` (`fn pass_any(x: Any) -> Any { x }`), the call expression is typed as `TermId::ANY_TYPE` at elaboration time, so `let p: *i32 = pass_any(0x1000usize)` passes `unify_expected(ANY_TYPE, *i32)` without verifying the concrete instantiated return type (`usize`) against the caller's expected type (`*i32`) during monomorphization / instantiation (`compiler/fcu_iir/src/lower.rs:689` resolves `pass_any`'s return type to `i64` from its body, without re-checking compatibility with the call site's expected `*i32`).
   - Any call to a gradual `Any`-returning function must instantiate/specialize the body with the concrete argument types and **type-check the instantiated return type against the caller's expected type** before IIR emission (never allowing `A -> Any -> B` bit reinterpretation).

2. **Defect B (`'bitvec` silently falls back to `BitVec<64>` on unsupported types)**:
   - `compiler/fcu_elab/src/exprs.rs:2814`:
     ```rust
     let width = bit_width_of_term(exec, elab, v_ty.core, 0).unwrap_or(64u32);
     ```
   - Instead of emitting a static type error when `bit_width_of_term` returns `None`, it silently fabricates `BitVec<64>`.
   - Furthermore, `bit_width_of_term` (lines 2770–2812) must reject any type carrying `Drop` or `Linear` resource obligations (even if it is a `newtype` over `u8`), pointers, ordinary structs, tagged-union enums, and non-POD aggregates.

---

## 6. Acceptance Criteria

1. `let p: *i32 = pass_any(0x1000usize)`, `let b: B = pass_any(A { ... })`, `let b: bool = pass_any(42i32)`, `let big: i64 = pass_any(1u8)`, `let fake: i128 = pass_any(Trace { ... })`, and `fn transmute_any<A, B>(x: A) -> B { pass_any(x) }` are **all statically rejected** at `check` / instantiation time with a clear type mismatch diagnostic.
2. Positive gradual control `let x: u32 = pass_any(7u32); let f: bool = pass_any(true);` (`docs/type/comptime-gradual-dependent-type.md#L363-L375`) continues to compile and run identically at O0 and O2.
3. `v'bitvec` statically rejects ordinary structs, `Drop` structs, `Linear` structs/newtypes, pointers `*T`, and all other non-bit-representable types (removing the `.unwrap_or(64u32)` fallback completely).
4. Valid `'bitvec` on integers, `bool`, floats, `BitVec<W>`, fixed-width bit-encoded enums, and POD `^attrs.packed.bit` structs continues to work identically in `comptime`, O0, and O2.
