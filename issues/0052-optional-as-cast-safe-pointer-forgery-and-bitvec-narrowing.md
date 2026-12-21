# Issue 0052: 可选包装 `.as(?*T)` 绕过 `E2263` 在安全区内伪造任意指针与指针类型双关，且 `BitVec` 窄化 `.as(...)` 静默截断

- **严重度**: Critical（安全区内任意整数伪造指针、任意指针类型双关导致 SIGSEGV / 内存破坏；违反 `BitVec` 禁止隐式窄化规范）
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open（在 Wave 2 基线 `dev@3f3dca1e` 上稳定复现；该基线已合入 Issue `0036` 修复）
- **影响子系统**: `compiler/fcu_elab/src/exprs.rs`（`check_as_cast` 第 19326–19344 行、`is_valid_as_cast` 第 19444–19496 行）
- **关联议题**: [0036-as-cast-safe-transmute-newtype-enum-and-char.md](0036-as-cast-safe-transmute-newtype-enum-and-char.md)

## 1. 问题概述

Wave 2 修复了 Issue `0036`（阻止了非法的 newtype transmute、整数转 enum/char、顶层安全指针强转 `usize.as(*i32)` 报 `E2263`），但在对 `.as(...)` 规则进行对抗审查时发现两个严重缺口：

1. **缺陷 A（Critical）：用 `?`（或 `??`）包装源/目标类型即可在安全区内完全绕过 `E2263` 指针强转门禁**
   - 直接写 `0x1234usize.as(*i32)` 正确触发 `E2263`（`pointer cast requires an unsafe function or block`）；
   - 但只要写成 `let n: ?usize = 0x1234usize; let p: ?*i32 = n.as(?*i32); let q = p.unwrap(); q.*`（甚至 `??usize` → `??*i32`），**无需 `unsafe`** 即可通过 `luna check` 并在 `O0`/`O2` 下解引用伪造地址 `0x1234` 触发 `SIGSEGV (-11)`！
   - 同样，`(?*A).as(?*B)` 与 `(?*f32).as(?*u32)` 在安全区内实现**任意指针类型双关（type punning）**，可直接把含 `usize` 的结构体伪造为含 `*i32` 的结构体并解引用崩溃（`O0/O2: -11`），或直接按位重解释 `1.0f32` 为 `u32` 读出 `0x3f`（`63`）。
2. **缺陷 B（Medium/High）：`BitVec` 窄化 `.as(...)` 静默截断，直接违反规范**
   - `(0xAB: BitVec<8>).as(BitVec<4>)` 返回 `11`（`0xB`）、`(0x1234: BitVec<16>).as(u8)` 返回 `52`（`0x34`）、`u32.as(BitVec<8>).as(i8)` 返回 `120`，全部静默截断且未要求显式切片或报错。

## 2. 权威规范依据

- [`docs/resource-management/pointers.md`](../resource-management/pointers.md) / [`docs/program-verification/safety.md`](../program-verification/safety.md):
  > 整数转指针与不兼容指针类型重解释属于破坏内存安全边界的非安全操作，必须在 `unsafe` 上下文中执行；包一层可选类型 `?T` 不能免除内部指针强转的 `unsafe` 门禁。
- [`docs/program-synthesis/bitvec-algebra.md`](../program-synthesis/bitvec-algebra.md#L164-L179):
  > “向更窄 BitVec 或无符号整数直接 `.as(T)` 为静态错误，即使当前值恰好放得下。丢弃哪些位必须通过显式切片表达，再转换为所需目标。”
  > “一般 T 的 unsafe 位转换仍须维护其合法编码、不变量、环境和资源条件；同宽只是其中一个要求。”

## 3. 最小复现用例与正反对照组

基线二进制：`/home/fin/luna/tmp/formals/deep-audit/luna-wave2`（`dev@3f3dca1e`），sysroot：`/home/fin/luna/tmp/formals/deep-audit/library-wave1`。

### 3.1 复现 A1：安全区任意整数伪造指针（`?usize` → `?*i32`）

```flurry
-- r9b_01_opt_usize_as_opt_ptr_sigsegv.fl
fn main() -> i32 {
    let n: ?usize = 0x1234usize;
    let p: ?*i32 = n.as(?*i32);
    let q: *i32 = p.unwrap();
    q.*
}
```

### 3.2 复现 A2：安全区任意指针类型双关（`?*A` → `?*B` & `?*f32` → `?*u32`）

```flurry
-- r9b_02_opt_ptr_type_pun_i64_to_ptr.fl
struct A { x: usize }
struct B { p: *i32 }
fn main() -> i32 {
    var a = A { x: 0x1234usize };
    let pa: ?*A = a.ref;
    let pb: ?*B = pa.as(?*B);
    let qb: *B = pb.unwrap();
    let forged: *i32 = qb.p.*;
    forged.*
}
```

### 3.3 复现 B：`BitVec` 窄化 `.as(...)` 静默截断

```flurry
-- r9_14_bitvec_narrowing_as_cast.fl
fn main() -> i32 {
    let b: BitVec<8> = 0xAB;
    let lo: BitVec<4> = b.as(BitVec<4>);
    let u: u8 = lo.as(u8);
    u.as(i32)
}
```

### 3.4 正反对照组汇总

| 用例 | 转换 | 预期 | 实际 (`luna-wave2`) | O0 / O2 |
|---|---|---|---|---|
| `r9_13_opt_int_as_opt_ptr_control_direct` | `usize.as(*i32)` | 拒绝 `E2263` | **正确拒绝 `E2263`** | — |
| `r9b_04_opt_int_as_opt_char_surrogate` | `(?u32).as(?char)` | 拒绝 `E2269` | **正确拒绝 `E2269`**（因为 `is_valid_as_cast` 传递了 `in_unsafe`） | — |
| `r9b_05_opt_int_as_opt_unit_enum` | `(?u32).as(?Color)` | 拒绝 `E2269` | **正确拒绝 `E2269`** | — |
| `r9b_01_opt_usize_as_opt_ptr_sigsegv` | `(?usize).as(?*i32)` | 拒绝 `E2263` | **误放行 (`CHECK OK`)** | **`-11` / `-11` (SIGSEGV)** |
| `r9c_19_opt_opt_usize_as_opt_opt_ptr` | `(??usize).as(??*i32)` | 拒绝 `E2263` | **误放行 (`CHECK OK`)** | **`-11` / `-11` (SIGSEGV)** |
| `r9b_02_opt_ptr_type_pun_i64_to_ptr` | `(?*A).as(?*B)` | 拒绝 `E2263` | **误放行 (`CHECK OK`)** | **`-11` / `-11` (SIGSEGV)** |
| `r9b_03_opt_ptr_mut_alias_cast` | `(?*f32).as(?*u32)` | 拒绝 `E2263` | **误放行 (`CHECK OK`)** | **`63` / `63`** |
| `r9_14_bitvec_narrowing_as_cast` | `BitVec<8>.as(BitVec<4>)` | 静态错误 | **误放行 (`CHECK OK`)** | **`11` / `11` (截断)** |
| `r9_15_bitvec_narrowing_to_u8` | `BitVec<16>.as(u8)` | 静态错误 | **误放行 (`CHECK OK`)** | **`52` / `52` (截断)** |
| `r9c_20_bitvec_signed_narrow_casts` | `u32.as(BitVec<8>).as(i8)` | 静态错误 | **误放行 (`CHECK OK`)** | **`120` / `120` (截断)** |
| `r9b_09_undef_bitvec_narrowing_control` | `BitVec<4>.as(BitVec<8>).as(u8)` | 通过（扩宽） | **正确通过 (`CHECK OK`)** | **`10` / `10`** |

## 4. 精准根因定位

1. **可选包装绕过 `E2263`（[`compiler/fcu_elab/src/exprs.rs`](../compiler/fcu_elab/src/exprs.rs#L19326-L19344) + [`L19447-L19496`](../compiler/fcu_elab/src/exprs.rs#L19447-L19496)）**：
   - 第 19331–19332 行的 `!in_unsafe` 指针转换检查**只匹配顶层** `TermData::Pointer(_)`：
     ```rust
     && (matches!(elab.pool().view(src_ty.core), TermData::Pointer(_))
         || matches!(elab.pool().view(dst_ty.core), TermData::Pointer(_)))
     ```
     当类型为 `Optional(Usize)` → `Optional(Pointer(I32))`（或任意层嵌套 `Optional`）时，外层检查被直接跳过！
   - 随后进入 `is_valid_as_cast`（第 19494 行）：
     ```rust
     if let (TermData::Optional(s), TermData::Optional(d)) = (pool.view(src), pool.view(dst)) {
         return is_valid_as_cast(fcu, tid, s, d, in_unsafe);
     }
     ```
     剥壳递归到内层 `(Usize, Pointer(I32))` 后命中第 19447 行：
     ```rust
     if (is_ptr(src) && (is_ptr(dst) || is_int(dst))) || (is_int(src) && is_ptr(dst)) {
         return true;
     }
     ```
     **该分支未检查 `in_unsafe`**（而同函数中 `char` 与 `unit_enum` 检查了 `in_unsafe`，所以 `r9b_04`/`r9b_05` 被挡住了，唯有指针转换完全放行）！
2. **`BitVec` 窄化未检查位宽与符号（[`compiler/fcu_elab/src/exprs.rs`](../compiler/fcu_elab/src/exprs.rs#L19444-L19446)）**：
   ```rust
   if (is_bv(src) && (is_num(dst) || is_bv(dst))) || ((is_num(src) || is_bv(src)) && is_bv(dst)) {
       return true;
   }
   ```
   无条件放行了任意宽度的 `BitVec<n> -> BitVec<m>`、`BitVec<n> -> uM/iM/fM` 与 `int/float -> BitVec<m>`，完全没有落实 `bitvec-algebra.md#L164-L179` 的“禁止窄化，仅允许扩宽到更宽 `BitVec<m>`/`uM`（`m >= n`）或同宽重解释（一般类型需 `unsafe`）”契约。

## 5. 修复方向与关闭/验收条件

1. 在 `check_as_cast` 剥离成对的 `TermData::Optional`（支持任意嵌套层数）后再执行 `E2263` 指针强转 `unsafe` 门禁，同时在 `is_valid_as_cast` 第 19447 行加上 `in_unsafe` 守卫作为纵深防御（注意保留合法直接 newtype 转换豁免）。
2. 在 `is_valid_as_cast` 按 `docs/program-synthesis/bitvec-algebra.md#L164-L179` 精确检查 `BitVec` 转换：
   - `BitVec<n> -> BitVec<m>`：仅当 `m >= n` 合法（窄化静态拒绝）；
   - `BitVec<n> -> uM`：仅当目标为无符号整数且 `M >= n` 合法；
   - `uM -> BitVec<n>`：仅当 `n >= M`（或精确同宽按规范定义）合法，禁止静默截断；
   - `BitVec<n> -> iM / fM` 等重解释需精确同宽（并遵守相应的安全/非安全边界）。
3. **验收**：`r9b_01`、`r9b_02`、`r9b_03`、`r9c_19` 均在安全区报 `E2263`；`r9_14`、`r9_15`、`r9c_20` 均静态拒绝；`r9b_09` 及合法 `unsafe` 块内指针强转继续通过。
