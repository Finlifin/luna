# Issue 0040: Multiple Safe `Linear` Resource Bypasses, Nested Field Assignment Silently Dropped as No-Op, and False `E7409` Across `direct_passing`

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)
- **Severity**: Critical (Safe Destruction of `Linear` Resources Without `E7409` & Silent Data Loss on All Nested Struct Field Assignments `o.inner.x = v`)
- **Category**: Resource Verification (`affine_cleanup`) / Elaboration (`Assign` & `Linear` Generic Boundary) / Bit-Packed Layout
- **Baseline Binary**: `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`
- **Sysroot**: `/home/fin/luna/tmp/formals/row-layout-consistency/library`
- **Repro Suite**: `/home/fin/luna/tmp/formals/deep-audit/batch_f2/` & `batch_f3/` (`f2_1h`, `f2_1j`, `f3_2a`, `f3_2d`, `f3_2e`, `f3_2f`, `f3_2g`, `p2`, `p3`, `p8`)

---

## 1. Summary

Five closely connected defects break Flurry's `Linear` exact-once consumption guarantee and struct field mutation semantics in 100% safe code:

1. **Defect A — Pointer dereference write `dst.* = src` silently destroys live `Linear` values**:
   `fn overwrite_tok(dst: *Tok, src: Tok) { dst.* = src; }` (both concrete and generic `where T :- Linear`) passes `check` and overwrites a live `Linear` value in-place without consuming it (`O0/O2: rc=2`, original `Tok { id: 1 }` destroyed without `E7409`).
2. **Defect B — Generic `fn() -> T` parameters and gradual `Any` parameters bypass the `Linear` boundary**:
   - `fn call_and_drop(f: fn() -> T) -> i32 where T { let _ = f(); 42 }` called with `make_tok: fn() -> Tok` passes `check` and destroys the returned `Linear` value (`O0/O2: rc=42`).
   - `fn sink_any(x: Any) -> i32 { 42 }` and closure `|x: Any| -> i32 { 42 }` accept `Tok` and silently destroy it (`O0/O2: rc=42`).
3. **Defect C — `^attrs.packed.bit` accepts `Linear` newtype fields, violating POD rules**:
   `newtype LinU8 = u8; impl Linear for LinU8 {}` is accepted inside `^attrs.packed.bit struct BadLin { x: LinU8 }`, allowing `b'bitvec` to erase the `Linear` obligation (`O0/O2: rc=7`).
4. **Defect D — All nested struct field assignments (`o.inner.x = v`) are silently dropped as a no-op**:
   `elaborate_assign_target` (`compiler/fcu_elab/src/exprs.rs:17825-17848`) only lowers 1-level projections (`x.f = v`). Any multi-level field assignment (`o.inner.x = 42`, `o.inner.tok = Tok { id: 2 }`, `o.inner.t = Trace { id: 3 }`) falls through to `emit_unit(void_ty)` — emitting **zero LLVM instructions**, returning the old value (`10` instead of `42`), silently losing the RHS `Linear` / `Drop` value, and bypassing `affine_cleanup`'s `place.field_count() == 1` check! (Same silent-fallback bug class as Issue `0038` for `a[i] = v`.)
5. **Defect E — False `E7409` rejection of `Linear` locals held across `^attrs.effects.direct_passing` requests**:
   Holding a `Linear` local `t` across `cfg()#` where `cfg` is `^attrs.effects.direct_passing` (a pure read of a pre-installed value that cannot suspend or abort) is falsely rejected with `E7409: before early error/optional propagation`.

---

## 2. Authoritative `docs/` Citations

- `docs/resource-management/once-clone-copy.md` (§Linear, L95–L111):
  - `Linear` values MUST be consumed **exactly once**; overwriting a live linear variable/storage, discarding with `_`, or passing into an affine generic `where T` without a `Linear` bound must be rejected with `E7409` / `E2237`.
- `docs/type/user-defined-types/structs.md` (L70, L73):
  - "`newtype`：仅当其直接表示属于允许的位可表示类型且无 `Drop` 时可用……拒绝的字段类型（静态错误）：……携带 `Drop` 或**非位 POD 资源契约**的类型。"
- `docs/algebraic-effect-and-delimited-continuation/direct-passing.md` & `effect-abi.md` (L28):
  - Direct passing installs a value once and delivers that value on each request without re-executing a handler branch or capturing/aborting control.

---

## 3. Minimal Reproducers & Experimental Matrix

### Repro A: Pointer Overwrite Destroys Live `Linear` (`f3_2a_linear_direct_ptr_overwrite.fl`)

```flurry
struct Tok { id: i32 }
impl Linear for Tok {}

fn overwrite_tok(dst: *Tok, src: Tok) {
    dst.* = src;
}

fn main() -> i32 {
    var a = Tok { id: 1 };
    let b = Tok { id: 2 };
    overwrite_tok(a.ref, b);
    let Tok { id } = a;
    id
}
```

### Repro B: Generic `fn() -> T` & `Any` Silently Destroy `Linear` (`f3_2d`, `f3_2e`)

```flurry
struct Tok { id: i32 }
impl Linear for Tok {}

fn make_tok() -> Tok { Tok { id: 9 } }
fn call_and_drop(f: fn() -> T) -> i32 where T { let _ = f(); 42 }
fn sink_any(x: Any) -> i32 { 42 }

fn main() -> i32 {
    let a = call_and_drop(make_tok);
    let b = sink_any(Tok { id: 7 });
    a + b
}
```

### Repro D: Nested Struct Field Assignment Silently Dropped (`p8_nested_scalar_field_assign.fl`)

```flurry
struct Inner { x: i32 }
struct Outer { inner: Inner }

fn main() -> i32 {
    var o = Outer { inner: Inner { x: 10 } };
    o.inner.x = 42;
    o.inner.x
}
```

### Experimental Matrix

| Case | Description | Expected | Actual `check` | O0 Exit | O2 Exit |
|---|---|---|---|---|---|
| `f3_2a` | `dst.* = src` on `*Tok` (`Linear`) | Compile error (`E7409`) | **PASS (bug)** | `2` (`Tok(1)` destroyed!) | `2` |
| `f2_1h` | `fn overwrite(dst: *T, src: T) where T :- Linear { dst.* = src; }` | Compile error (`E7409`) | **PASS (bug)** | `2` (`Tok(1)` destroyed!) | `2` |
| `f3_2d` | `fn call_and_drop(f: fn() -> T) where T { let _ = f(); 42 }` with `make_tok` | Compile error (`E2237`) | **PASS (bug)** | `42` (`Tok(9)` destroyed!) | `42` |
| `f3_2e` | `fn sink_any(x: Any) -> i32 { 42 }` with `Tok` | Compile error (`E2237`/`E7409`) | **PASS (bug)** | `42` (`Tok(7)` destroyed!) | `42` |
| `f3_2g` | `let f = \|x: Any\| -> i32 { 42 }; f(Tok { id: 7 })` | Compile error | **PASS (bug)** | `42` (`Tok(7)` destroyed!) | `42` |
| `f3_2f` | `^attrs.packed.bit struct BadLin { x: LinU8 }` + `b'bitvec` | Compile error (`E2101`) | **PASS (bug)** | `7` (`Linear` erased!) | `7` |
| `p8` | `var o = Outer { inner: Inner { x: 10 } }; o.inner.x = 42; o.inner.x` | `42` | PASS | **`10` (NO-OP!)** | **`10` (NO-OP!)** |
| `p2` | `o.inner.tok = Tok { id: 2 }` (`Linear`) | Compile error (`E7409`) | **PASS (bug)** | `1` (NO-OP; `Tok(2)` lost!) | `1` |
| `p3` | `o.inner.t = Trace { id: 3 }` (`Drop`) | `13` (drop old `10` + drop new `3`) | PASS | **`10` (`Trace(3)` leaked & unwritten!)** | **`10`** |
| `f2_1j` | Live `Tok` held across `^attrs.effects.direct_passing` `cfg()#` | PASS -> `42` | **FAIL `E7409` (false reject)** | N/A | N/A |
| Control `f3_2c` | `fn sink_arr(a: Array<T, 2>) where T` with `Tok` | Reject `E2237` | **REJECT `E2237`** (correct) | N/A | N/A |
| Control `p1` | `dst.* = v` on `*Trace` (`Drop`) | `13` (drops old `10` + new `3`) | PASS | `13` (correct) | `13` |

---

## 4. LLVM IR Evidence (`p8_nested_scalar_field_assign.fl`, `--opt-level 0`)

```llvm
define fastcc i32 @_FL3FP29_p8_nested_scalar_field_assignN4_mainG0_...() #0 {
entry:
  %local_0 = alloca { { i32 } }, align 8
  store { { i32 } } { { i32 } { i32 10 } }, ptr %local_0, align 4
  ; <-- `o.inner.x = 42;` produced ZERO instructions!
  %load_0 = load { { i32 } }, ptr %local_0, align 4
  %fld = extractvalue { { i32 } } %load_0, 0
  %fld1 = extractvalue { i32 } %fld, 0
  ret i32 %fld1
}
```

---

## 5. Exact Compiler Root Causes

1. **Defect A (`WritePtr` skips `Linear` check)**:
   - `compiler/fcu_verify/src/affine_cleanup.rs:1378-1389` (`ExprView::WritePtr { pointer, value }`): checks `pointer` and `value` expressions and records `BorrowMut`, but never checks whether the pointee / `value` type is `Linear`. Overwriting a live `*Linear` target in safe code destroys the previous linear value without consuming it (the only sound replacement for a `Linear` pointee is an explicit linear swap returning the old value, or `unsafe` uninitialized storage init).
2. **Defect B (`term_uses_bound_by_value` omits `Function`/`Closure` & `Any` calls skip `Linear` checks)**:
   - `compiler/fcu_elab/src/exprs.rs:14423-14454` (`term_uses_bound_by_value`): matches `Bound`, `Pointer`, `Optional`, `Tuple`, `Record`, `ErrorResult`, `Nominal`, `NormalForm`, and defaults to `_ => false` — omitting `TermData::Function` (and `Computation` / `Closure`)! Thus any generic function receiving a callback returning `T` (or accepting `T`) bypasses `E2237` and can drop `Linear` values returned by `f()`.
   - For `Any` parameters (`fn sink_any(x: Any)` and `|x: Any|`), passing a `Linear` argument must either be rejected unless the specialized body consumes it linearly, or verified after monomorphization on the concrete `Linear` parameter type (never treating `Any` as silently affine-droppable).
3. **Defect C (`bit_packed_struct_layout_at` does not reject `Linear` newtypes)**:
   - `compiler/semantic_pool/src/layout.rs:1380-1387` (`NominalLayoutIds::Newtype(inner)`): recurses straight into `inner` without checking whether the newtype itself implements `Linear` (or `Drop`). `compiler/fcu_elab/src/nominals.rs:951-978` should reject any field whose type is `Linear` or `needs_drop` in `PackedMode::Bit`.
4. **Defect D (`elaborate_assign_target` drops multi-level projections & `affine_cleanup` only checks `field_count() == 1`)**:
   - `compiler/fcu_elab/src/exprs.rs:17825-17848`: `OwnedExprKind::Projection(base_id, field_name)` only matches `lookup_local_from_expr(elab, file, *base_id)` (depth 1). Multi-level projections (`o.inner.x = 42`, `o.a.b.c = 1`) fall through to line 17848 `Ok((elab.body.emit_unit(void_ty, range), void_ty))` — silently turning the assignment into a no-op! (Note: `compiler/fcu_iir/src/llvm_emit.rs:3839-3880` already loops over multi-step `fields_vec`, so IIR/LLVM already supports multi-field `AssignPlace`!)
   - `compiler/fcu_verify/src/affine_cleanup.rs:988`: `if field_was_live && place.field_count() == 1` must be generalized to arbitrary field-chain depth so overwriting nested `Linear` fields emits `E7409` and overwriting nested `Drop` fields emits the required field drop before overwrite.
   - `elaborate_assign_target` must NEVER silently return `emit_unit` on an unhandled LHS expression — any unsupported assignment target must emit a hard elaboration error.
5. **Defect E (False `E7409` across `direct_passing`)**:
   - `compiler/fcu_verify/src/affine_cleanup.rs` treats every `EffectRequest` identically as a potential early-abort point instead of exempting `EffectAbi::DirectPassing` (which cannot suspend or abort). *(See also `DR-0002` for the broader normative design question regarding `direct` vs `capturing` vs `async` effects with `Linear` values.)*

---

## 6. Acceptance Criteria

1. `dst.* = src` where pointee/value is `Linear` (concrete or `T :- Linear`) is rejected in safe code with `E7409`.
2. `fn call_and_drop(f: fn() -> T) where T { let _ = f(); 42 }` called with `fn() -> Tok`, `fn sink_any(x: Any)` called with `Tok`, and `|x: Any|` called with `Tok` are all statically rejected (or verified as linear after monomorphization and rejected if unconsumed).
3. `^attrs.packed.bit` rejects any `Linear` or `Drop` field (including `newtype` wrappers over primitive integers).
4. Nested struct field assignments of arbitrary depth (`o.inner.x = 42`, `o.a.b.c = 7`) lower to multi-field `AssignPlace`, execute correctly at O0 and O2, reject overwriting live nested `Linear` fields with `E7409`, and drop overwritten nested `Drop` fields properly; unhandled LHS targets emit a hard compile error instead of `emit_unit`.
5. Holding a live `Linear` value across a `^attrs.effects.direct_passing` request compiles and executes cleanly (`f2_1j` returns `42` at O0 and O2).
