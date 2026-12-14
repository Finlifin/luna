# Issue 0042: `^attrs.abi(.c)` Accepts Non-C-ABI Types, Closures & `quote env` Parameters, and Miscompiles Aggregates Under System V AMD64 ABI

- **Status**: Resolved (`dev@9036a763`, 2026-12-14) — C ABI boundary validation rejects Flurry-internal types, closures, `quote env`, ZSTs, `^attrs.packed.bit`, and unannotated multi-field structs across `fcu_elab` and `fcu_iir`; `^attrs.abi(.c)` structs now lower via System V AMD64 eightbyte coercion (`<= 16B`) and hidden `sret(T)`/`byval(T)` (`> 16B`), verified with bidirectional C↔Flurry native object interop at `O0`/`O2` (`fcu_abi_round4_volatile_and_cabi_e2e` + `fcu_case_enum_cabi_e2e`).
- **Severity**: High (Silent FFI ABI Corruption / Invalid Unmangled C Symbols)
- **Category**: FFI / C ABI Boundary Validation & LLVM Calling Convention Lowering
- **Baseline Binary**: `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`
- **Sysroot**: `/home/fin/luna/tmp/formals/row-layout-consistency/library`
- **Repro Suite**: `/home/fin/luna/tmp/formals/deep-audit/batch_f1/` (`f1_3a`..`f1_3e`) & `batch_f2/` (`f2_3a`, `f2_3b`)

---

## 1. Summary

When a function is annotated with `^attrs.abi(.c)`, `compiler/fcu_elab/src/sigs.rs:7143-7163` (`check_foreign_result`) checks **only** that the top-level algebraic effect row is empty. It performs **zero** validation of parameter types, return types, closures, or implicit `quote` runtime-dependent environments, and LLVM lowering emits raw Flurry aggregate IR types directly onto `ccc` C symbols:

1. **Flurry-private representation types exported as unmangled C ABI symbols**:
   - `!MyErr i32` -> `define { i8, [1 x i32] } @c_err(i32 %0)`
   - `?i32` -> `define { i1, i32 } @c_opt({ i1, i32 } %0)`
   - `str` (`&s str`) -> accepted on `^attrs.abi(.c)`
   - `^attrs.packed.bit struct Bits { a: bool, b: u3 }` -> `define i4 @c_bits(i4 %0)` (non-C 4-bit integer ABI!)
   - `%c fn() -> i32` (Flurry closure with capture env) -> accepted on `^attrs.abi(.c)`
2. **Hidden `quote` runtime-dependent environment parameters accepted on `^attrs.abi(.c)`**:
   - `^attrs.abi(.c) pub fn with_env(x: i32) -> i32 where quote env: lift *Env` passes `check` and emits a 2-argument LLVM function `(i32 %0, ptr nonnull %1)` with a mangled name (`@_FL3F...`), directly contradicting `docs/algebraic-effect-and-delimited-continuation/effect-abi.md#L202` ("空效应行、无隐式环境的具体 C 函数").
3. **24-byte C structs and ZST structs violate System V AMD64 C ABI**:
   - `struct Big { a: i64, b: i64, c: i64 }` on `^attrs.abi(.c) pub fn take_big(b: Big) -> Big` passes `check` and emits `define { i64, i64, i64 } @take_big({ i64, i64, i64 } %0)`!
   - Under System V AMD64 ABI, a 24-byte `MEMORY`-class struct MUST be passed via `byval(%Big)` on the stack and returned via a hidden `sret(%Big)` pointer in `rdi`. Passing `{ i64, i64, i64 }` directly in registers/LLVM SSA aggregate violates the C ABI: calling `@take_big` from C (or declaring an `extern` C function with `Big`) silently corrupts registers/stack!
   - Likewise `struct Empty {}` (ZST) is accepted on `^attrs.abi(.c)` without C ABI rejection or classification.

---

## 2. Authoritative `docs/` Citations

- `docs/algebraic-effect-and-delimited-continuation/effect-abi.md` (§跨语言边界, L64, L202):
  - L64: "C ABI 入口的效应行为空。需要处理效应时，由 Flurry 包装层在边界内安装处理器，再向 C 交付符合其 ABI 的结果。**目标 pipeline 还检查其他目标相关限制；空行不是全部合规条件。**"
  - L202: "目前 host 支持空效应行、**无隐式环境**的具体 C 函数，以及已接通的整数、布尔、浮点、数据指针和 void 表示；**聚合的目标 C ABI 分类仍待接入**。"
- `docs/type/qualified-types/optional-type.md` (L27, L87):
  - "类型语义不承诺统一的 tag 大小……不能假设这些表示与任意 `?T` 等价。"
- `docs/type/type_id.md` (L84–L89):
  - `!E T` uses Flurry's own error-result ABI (`0` Ok + error tag + payload), not a C ABI type.

---

## 3. Minimal Reproducers & Experimental Matrix

### Repro 1: Flurry-Private Types on `^attrs.abi(.c)` (`f2_3a`, `f2_3b`)

```flurry
enum MyErr { Fail }

^attrs.abi(.c)
pub fn c_err(x: i32) -> !MyErr i32 {
    if x == 0 { error MyErr.Fail } else { x }
}

^attrs.abi(.c)
pub fn c_opt(x: ?i32) -> ?i32 { x }

^attrs.abi(.c)
pub fn c_str(s: str) -> &s str { s }

^attrs.packed.bit
struct Bits { a: bool, b: u3 }

^attrs.abi(.c)
pub fn c_bits(x: Bits) -> Bits { x }

^attrs.abi(.c)
pub fn c_closure(f: %c fn() -> i32) -> i32 where c { f() }
```

### Repro 2: Hidden `quote env` & 24-Byte Aggregate (`f1_3d`, `f1_3e`)

```flurry
struct Env { v: i32 }
struct Empty {}
struct Big { a: i64, b: i64, c: i64 }

^attrs.abi(.c)
pub fn with_env(x: i32) -> i32 where quote env: lift *Env {
    x + env.v.*
}

^attrs.abi(.c)
pub fn take_empty(e: Empty) -> Empty { e }

^attrs.abi(.c)
pub fn take_big(b: Big) -> Big { b }
```

### Experimental Matrix

| Case | `^attrs.abi(.c)` Signature | Expected | Actual `check` | Emitted LLVM Signature |
|---|---|---|---|---|
| `f1_3a` | `-> #[ask] i32` (non-empty effect row) | Reject `E2001` | **REJECT `E2001`** (correct) | N/A |
| `f2_3a` | `(x: i32) -> !MyErr i32` | Reject (non-C ABI type) | **PASS (bug)** | `define { i8, [1 x i32] } @c_err(i32 %0)` |
| `f2_3a` | `(x: ?i32) -> ?i32` | Reject (non-C ABI type) | **PASS (bug)** | `define { i1, i32 } @c_opt({ i1, i32 } %0)` |
| `f2_3a` | `(s: str) -> &s str` | Reject (Flurry `str` is not C ABI) | **PASS (bug)** | accepted |
| `f2_3b` | `(x: Bits) -> Bits` (`packed.bit`, `i4`) | Reject (non-C ABI bitwidth) | **PASS (bug)** | `define i4 @c_bits(i4 %0)` |
| `f2_3b` | `(f: %c fn() -> i32) -> i32` (closure) | Reject (closures have no C ABI) | **PASS (bug)** | accepted |
| `f1_3e` | `where quote env: lift *Env` | Reject (C ABI forbids implicit `quote` env) | **PASS (bug)** | `define i32 @_FL3F...with_env...(i32 %0, ptr nonnull %1)` |
| `f1_3d` | `(e: Empty) -> Empty` (ZST) | Reject or C ABI classify | **PASS (bug)** | accepted |
| `f1_3d` | `(b: Big) -> Big` (24-byte struct) | Either reject until SysV aggregate ABI is implemented, OR emit `sret`/`byval` | **PASS (bug)** | `define { i64, i64, i64 } @take_big({ i64, i64, i64 } %0)` (**ABI violation!**) |

---

## 4. Exact Compiler Root Causes

- `compiler/fcu_elab/src/sigs.rs:7140-7163` (`check_foreign_result`): only strips `TermData::Computation` and rejects `!effects.is_empty()`. There is **no** C ABI signature legality pass checking:
  1. absence of `quote` runtime-dependent environment parameters and generic/polymorphic type parameters on concrete C ABI entry points;
  2. parameter and return type C-ABI compatibility (rejecting `!E T`, `?T`, `str`, `%c fn`, non-C `BitVec<W>` / `packed.bit`, non-FFI `enum` / `Tuple`, ZSTs, and ordinary Flurry-layout `struct`s lacking C representation/classification);
  3. target C ABI aggregate classification (`byval`/`sret`/coerced register pairs for System V AMD64, Win64, AArch64) in `compiler/fcu_iir/src/llvm_emit.rs` — until aggregate classification is implemented, passing/returning aggregates across `^attrs.abi(.c)` must be explicitly diagnosed rather than silently emitting broken raw `{ i64, i64, i64 }` `ccc` signatures.

---

## 5. Acceptance Criteria

1. `^attrs.abi(.c)` statically rejects signatures containing:
   - Flurry-internal types (`!E T`, `?T` except any explicitly specified nullable C pointer rule if adopted, `str`, `%c fn` closures, non-C `BitVec<W>`/`^attrs.packed.bit`, Flurry-tagged enums, closures, `Any`);
   - `quote` runtime-dependent environment clauses (`where quote env: ...`) or non-empty implicit environments;
   - ZSTs and unclassified aggregates (until full target C ABI `byval`/`sret`/register-pair lowering is implemented and verified against a C compiler via FFI round-trip tests).
2. Valid C ABI signatures using C-compatible primitives (`i8`..`i64`, `u8`..`u64`, `isize`/`usize`, `f32`/`f64`, `bool`, raw pointers `*T`, `^attrs.abi(.c) fn(...)` function pointers, `void`) with empty effect rows and no implicit environment continue to compile and link cleanly with unmangled C symbol names.
