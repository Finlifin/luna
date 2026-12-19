# Issue 0186: `==` and `!=` Completely Bypass `Eq` / `ComptimeEq` Trait Dispatch and Perform Raw Structural Comparison

- **Severity**: Sev-1 (Semantic Soundness / Correctness: silently breaks `std.string.String == String`, `std.collections.Vec == Vec`, `TotalFloat` IEEE-754 `totalOrder`, `ComptimeEq`, all user `impl Eq` types, and accepts `==` on non-`Eq` types inside `?T` and tuples)
- **Status**: Resolved (`builtin.Eq` and `meta.ComptimeEq` registered in `Protocols`; `elaborate_binary_expr` dispatches non-scalar `==`/`!=` through `Eq`/`ComptimeEq`, supports heterogeneous `Eq<.Rhs = R>`, recursively dispatches tuples, preserves primitive/`null`/unit-enum fast paths, and rejects non-`Eq` types with `E2269`)
- **Affected Subsystems**:
  - `compiler/fcu/src/tables.rs:1420-1435` (`ProtocolRegistry` missing `eq_trait` / `comptime_eq_trait`)
  - `compiler/fcu_elab/src/ingest.rs:1613-1625` (registers `Ord`/`ComptimeOrd` but never `Eq`/`ComptimeEq`)
  - `compiler/fcu_elab/src/exprs.rs:23070-23098` (`check_binary_op_types`) & `23498-23505` (`elaborate_binary_expr::use_fast_path`)
  - `compiler/fcu_iir/src/llvm_emit.rs:7750-7770, 9724-9850` (`emit_term_eq`)

## Authoritative Specification Citations
- `docs/traits/protocols.md:47-50`:
  > 算术、比较、连接、移位、布尔组合 -> 对应操作能力的实现与替换...
- `library/builtin/numeric/comparison.fl:6-13`:
  > `pub trait Eq where .Rhs: Type = Self { fn eq(*self, other: *Rhs) -> bool; fn ne(*self, other: *Rhs) -> bool = not self.as(Eq<.Rhs = Rhs>).eq(other); }`
- `library/std/string/string.fl:587-596`: defines `impl Eq for String` (byte content equality) and `impl Eq<.Rhs = str> for String`.
- `library/std/collections/vec.fl:936`: defines `impl Eq for Vec<T>` (element-wise equality).
- `library/builtin/numeric/comparison.fl:233`: defines `impl Eq for TotalFloat<F>` (IEEE-754 `totalOrder` equality: `-0.0 != +0.0`, `NaN == NaN`).
- `library/meta/data/README.md:333-335` & `docs/compilation/fcu-architecture/03-body-ir-and-comptime.md:1233`:
  > `?T` 在 `T :- ComptimeEq` 时实现 `ComptimeEq`... 不以存储结构相等替代用户协议。嵌套可选类型逐层比较。
  > 不能盲目用 Rust 相等替代用户自定义的 `pure comptime trait ComptimeEq`/`ComptimeHash`。

## Minimal Self-Contained Repros

### Repro 1: `String == String`, `Vec == Vec`, custom `impl Eq` (`==`, `!=`, `?T == ?T`), and non-`Eq` bypass (`w53_2a_eq_mega_probe.fl` & `w53_2d_eq_dispatch_and_opt_matrix.fl`)
```flurry
use std.prelude.*;
use std.string.String;
use std.collections.Vec;

struct Mod10 { v: i32 }
impl Eq for Mod10 {
    fn eq(*self, other: *Self) -> bool {
        (self.v.* % 10) == (other.v.* % 10)
    }
}

struct NonEq { x: i32 }

fn main() -> i32 {
    var fails = 0;
    -- 1. String == String compares raw heap pointers -> FALSE!
    let s1 = String.from_str("hello");
    let s2 = String.from_str("hello");
    if not (s1 == s2) { fails = fails + 1; }

    -- 2. Vec == Vec compares raw heap pointers -> FALSE!
    var v1 = Vec<i32>.new();
    var v2 = Vec<i32>.new();
    v1.ref.push(1);
    v2.ref.push(1);
    if not (v1 == v2) { fails = fails + 2; }

    -- 3. Custom Eq `==` and `!=` bypassed!
    let a = Mod10 { v: 13 };
    let b = Mod10 { v: 23 };
    if not (a == b) { fails = fails + 4; }
    let c = Mod10 { v: 13 };
    let d = Mod10 { v: 23 };
    if c != d { fails = fails + 8; }

    -- 4. `?Mod10 == ?Mod10` bypasses `Mod10`'s `Eq`!
    let oa: ?Mod10 = Mod10 { v: 13 };
    let ob: ?Mod10 = Mod10 { v: 23 };
    if not (oa == ob) { fails = fails + 16; }

    -- 5. `?NonEq == ?NonEq` and `(NonEq, i32) == (NonEq, i32)` silently pass `luna check`!
    let ne1: ?NonEq = NonEq { x: 1 };
    let ne2: ?NonEq = NonEq { x: 1 };
    if ne1 == ne2 { fails = fails + 32; }
    let t1 = (NonEq { x: 1 }, 2);
    let t2 = (NonEq { x: 1 }, 2);
    if t1 == t2 { fails = fails + 64; }

    if fails == 0 { return 42; }
    fails
}
```

### Repro 2: `ComptimeEq` bypass and `TotalFloat` IEEE-754 `totalOrder` violation (`w53_2f_comptime_eq_and_totalfloat.fl`)
```flurry
use std.prelude.*;

struct CMod10 { v: i32 }
comptime impl ComptimeEq for CMod10 {
    pure comptime fn eq(self, other: Self) -> bool {
        (self.v % 10) == (other.v % 10)
    }
}

const CT_EQ: bool = comptime {
    let a = CMod10 { v: 13 };
    let b = CMod10 { v: 23 };
    a == b
};

fn main() -> i32 {
    var fails = 0;
    if not CT_EQ { fails = fails + 1; }
    let t_neg = TotalFloat<f64>.new(-0.0);
    let t_pos = TotalFloat<f64>.new(0.0);
    -- IEEE totalOrder: -0.0 != +0.0!
    if t_neg == t_pos { fails = fails + 2; }
    let nan = 0.0 / 0.0;
    let tn1 = TotalFloat<f64>.new(nan);
    let tn2 = TotalFloat<f64>.new(nan);
    -- IEEE totalOrder: NaN == NaN (same bit pattern)!
    if not (tn1 == tn2) { fails = fails + 4; }
    if fails == 0 { return 42; }
    fails
}
```

## Expected vs Actual Output
- **Expected**:
  - `String.from_str("hello") == String.from_str("hello")` is `true` (calls `String.eq`).
  - `Vec([1, 2]) == Vec([1, 2])` is `true` (calls `Vec.eq`).
  - `Mod10 { v: 13 } == Mod10 { v: 23 }` is `true`, `!=` is `false`, `?Mod10(13) == ?Mod10(23)` is `true`.
  - `?NonEq == ?NonEq` and `(NonEq, 2) == (NonEq, 2)` MUST be rejected by `luna check` (`NonEq` does not implement `Eq`).
  - `CT_EQ` is `true` (calls `ComptimeEq.eq`); `TotalFloat(-0.0) == TotalFloat(+0.0)` is `false`; `TotalFloat(NaN) == TotalFloat(NaN)` is `true`.
- **Actual (`luna-s1-wave17`)**:
  - `w53_2d_eq_dispatch_and_opt_matrix.fl`: `CHECK=0`, `-O0` & `-O2` exit `31` (`1+2+4+8+16` — every single check failed!).
  - `w53_2f_comptime_eq_and_totalfloat.fl`: `CHECK=0`, `-O0` & `-O2` exit `7` (`1+2+4` — `CT_EQ == false`, `TotalFloat(-0.0) == TotalFloat(+0.0)` is `true`, `TotalFloat(NaN) == TotalFloat(NaN)` is `false`!).

## Formal Verification (Z3)
`tmp/formals/deep-audit/round-84a05d05/w53/verify_w53_soundness.py`:
- `[0186] Z3 SAT (String Eq bypass): [ptr1 = 1, ptr2 = 0, content_eq = True, len2 = 5, len1 = 5]`
- `[0186] Z3 SAT (TotalFloat -0.0 == +0.0 fcmp oeq != totalOrder): SAT`

## Root Cause Analysis
1. `compiler/fcu/src/tables.rs` & `compiler/fcu_elab/src/ingest.rs` register `ord_trait` (`builtin.Ord`) and `comptime_ord_trait` (`meta.ComptimeOrd`), but NEVER register `eq_trait` (`builtin.Eq`) or `comptime_eq_trait` (`meta.ComptimeEq`).
2. In `compiler/fcu_elab/src/exprs.rs:23498-23504`:
   ```rust
   let use_fast_path = is_logical
       || (is_cmp && (!is_ord_cmp || lhs_is_scalar_cmp))
       ...
   ```
   Because `is_cmp && !is_ord_cmp` is ALWAYS `true` for `OwnedBinOp::Eq | OwnedBinOp::Ne`, `==` and `!=` NEVER enter protocol trait resolution — not for runtime `Eq`, not for heterogeneous `Eq<.Rhs = R>` (like `String == str`), and not for `ComptimeEq`!
3. Instead, `check_binary_op_types` (`exprs.rs:23070-23098`) only checks `nominal_has_op_impl(..., "eq")` for top-level `DeclKind::Struct` (completely missing `?NonEq`, `(NonEq, T)`, `Enum` with non-`Eq` payload), and then `emit_binary_op` blindly emits `IntegerOp::Equal`/`NotEqual`, which `llvm_emit.rs:9724-9850` (`emit_term_eq`) lowers to raw field-by-field structural comparison (comparing `String`'s raw heap pointer `ptr1 == ptr2` and `TotalFloat`'s raw `fcmp oeq`!).

## Recommended Fix
1. Register `eq_trait` (`builtin.Eq`) and `comptime_eq_trait` (`meta.ComptimeEq`) in `ProtocolRegistry` (`fcu/src/tables.rs` + `fcu_elab/src/ingest.rs`).
2. In `elaborate_binary_expr` (`fcu_elab/src/exprs.rs`), keep the scalar/primitive/null-check fast path ONLY for built-in primitives (`i*/u*/f*/bool/char/str/BitVec/ptr/Type`) and `?T == null` / `null == ?T` tag checks; for all nominal types (and containers/optionals/tuples whose elements implement `Eq`/`ComptimeEq`!), resolve `Eq<.Rhs = r_ty>` (runtime, passing `*self` and `*Rhs` via `.ref`) or `ComptimeEq<.Rhs = r_ty>` (comptime, by value-ref) and dispatch to `eq`/`ne` (mirroring how `Ord` is already dispatched at `exprs.rs:23505-23626`!).
3. Reject `==`/`!=` on `?T` (when neither side is `null`), `Tuple<...>`, `Array<T, N>`, and `enum`s whenever any constituent type lacks `Eq` (runtime) / `ComptimeEq` (comptime).
