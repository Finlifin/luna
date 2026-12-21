# Issue 0036 · `.as(...)` 在安全代码允许任意 `newtype` 跨类型强转、带载荷枚举伪造指针与非法 `char` 构造（安全区 `transmute` 与 SIGSEGV）

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)

**已修复（原报告标注：待修复）· 严重度：Critical（Safe Soundness / Universal Safe `transmute<A, B>`, Arbitrary Pointer Forgery & Invalid `enum`/`char` Values）。** `compiler/fcu_elab/src/exprs.rs` 中的 `is_valid_as_cast` 在纯安全代码（零 `unsafe`）中放行了三类破坏基本类型表示不变量的 `.as(...)` 转换：
1. **任意类型经 `newtype` 互转（安全区通用 `transmute`，SIGSEGV）**：`is_valid_as_cast` 只要 `src` 或 `dst` 为 `newtype` 就直接返回 `true`，不校验另一侧是否为该 `newtype` 声明的底层类型。仅需一行 `newtype WrapB = B;`，即可在纯安全代码中将 `struct A { x: i32 }` 强转为 `struct B { p: *i32 }` 并解引用伪造指针触发 **SIGSEGV**。
2. **整数强转任意普通/带载荷 `enum`（安全区伪造指针 SIGSEGV & 非法判别值 `ret undef`）**：`(1u8).as(Val)` 可在安全代码构造带未初始化指针载荷的 `Val.ptr(garbage)` 并触发 **SIGSEGV**；`(99u8).as(Color)` 构造越界枚举判别值，O0 触发 **SIGILL**、O2 退化为 LLVM `ret undef`（`232`）。
3. **任意整数安全强转 `char`（违背 Unicode 标量值不变量）**：`(0xD800u32).as(char)`（UTF-16 代理项）与 `(0x110000u32).as(char)`（超出 `0x10FFFF`）均在安全代码零报错通过。

## 最小原生复现

### A36-A · 经 `newtype` 在纯安全代码实现任意 `transmute<A, B>`（SIGSEGV）

```flurry
struct A { x: i32 }
struct B { p: *i32 }
newtype WrapB = B;

fn main() -> i32 {
    let a = A { x: 42i32 };
    let wb: WrapB = a.as(WrapB);
    let b: B = wb.as(B);
    b.p.*
}
```

按[newtype 与 typealias](../docs/type/user-defined-types/newtype-and-typealias.md#正式定义)（第 23–25 行）：“newtype 与底层类型及其他 newtype 声明具有不同身份；保持底层本体的大小、对齐和合法值编码。这个保证不推广为任意同大小类型可以互转。构造先得到底层值再 cast；使用底层接口先 cast 回底层。”`A` 不是 `WrapB` 的底层类型 `B`，`a.as(WrapB)` 必须报 `E2269`。实际 `check` 通过，O0 运行直接 **Segmentation fault（139）**。

### A36-B · 整数安全强转带载荷 `enum` 伪造指针（SIGSEGV）与非法判别值（O0 SIGILL / O2 `ret undef`）

```flurry
-- 1. 强转带指针载荷枚举：check 通过，O0 运行 SIGSEGV（139）
enum Val { num(i32), ptr(*i32) }
fn main() -> i32 {
    let v: Val = (1u8).as(Val);
    v match { .num(n) => n, .ptr(p) => p.* }
}
```

```flurry
-- 2. 强转普通无载荷枚举越界判别值：check 通过，O0=-4 (SIGILL), O2=232 (ret undef)
enum Color { red, green }
fn main() -> i32 {
    let c: Color = (99u8).as(Color);
    c match { .red => 1i32, .green => 2i32 }
}
```

### A36-C · 安全代码伪造非法 Unicode 标量值 `char`

```flurry
fn main() -> i32 {
    let c1: char = (0xD800u32).as(char);
    let c2: char = (0x110000u32).as(char);
    if c2.as(u32) == 0x110000u32 { 1i32 } else { 0i32 }
}
```

按[基本数据类型](../docs/basics/primitives.md#字符类型)（第 31 行）与[struct](../docs/type/user-defined-types/structs.md#L68,L80)，`char` 必须维持 Unicode 标量值不变量（`0..=0xD7FF` 或 `0xE000..=0x10FFFF`），任意整数向 `char` 的无检查转换不得在 safe 代码放行。实际 `check` 通过，O0/O2 均返回 **1**。

## 正反对照组

| 用例 | 转换 | 规范预期 | 实际 `check` | O0 / O2 |
|---|---|---|---|---|
| `(2u8).as(bool)`（对照） | `u8` → `bool` | 拒绝（`E2269`） | 拒绝（`E2269`） | — |
| `(0x1000usize).as(*i32)`（对照） | `usize` → `*i32` | 拒绝（`E2263` 需 `unsafe`） | 拒绝（`E2263`） | — |
| **A36-A：`a.as(WrapB)`（`WrapB = B`）** | `struct A` → `newtype WrapB = B` | 拒绝（`E2269`） | **误收** | **`SIGSEGV (139)`** |
| **A36-B1：`(1u8).as(Val)`（带载荷枚举）** | `u8` → `enum Val { num(i32), ptr(*i32) }` | 拒绝（`E2269`） | **误收** | **`SIGSEGV (139)`** |
| **A36-B2：`(99u8).as(Color)`（非穷尽整数）** | `u8` → `enum Color { red, green }` | 拒绝（须 `try_from` 或 `unsafe`） | **误收** | **`SIGILL (-4)` / `232`** |
| **A36-C1：`(0xD800u32).as(char)`** | 代理项整数 → `char` | 拒绝（须 `try_from` / `unsafe`） | **误收** | `0` / `0` |
| **A36-C2：`(0x110000u32).as(char)`** | 超界整数 → `char` | 拒绝（须 `try_from` / `unsafe`） | **误收** | `1` / `1` |
| 附注：`newtype AnyPtr = *i32; fake.as(*i32)` | `newtype` 拆包回自身底层 `*i32` | 合法安全拆包（保持原底层表示） | 误拒（`E2263` 要求 `unsafe`） | — |

## 实现线索

根因集中在 [`compiler/fcu_elab/src/exprs.rs:17994-18107`](../compiler/fcu_elab/src/exprs.rs#L17994-L18107) 的 `is_valid_as_cast`：

1. **[`L18100-18102`](../compiler/fcu_elab/src/exprs.rs#L18100-L18102)**：`if is_newtype(src) || is_newtype(dst) { return true; }` 完全没有把 `src` 与 `dst` 的底层声明表示类型（经单步直接表示边 `newtype T = Underlying` 实例化后的类型）做严格等价核验！正确规则只允许 `Underlying -> Newtype` 与 `Newtype -> Underlying` 两条直接表示边（且合法拆包 `Newtype -> *i32` 时，[`L2814-2834`](../compiler/fcu_elab/src/exprs.rs#L2814-L2834) 的指针强转 `E2263` 不应误伤自身底层就是 `*i32` 的 `newtype`）。
2. **[`L18095-18099`](../compiler/fcu_elab/src/exprs.rs#L18095-L18099)**：`((is_int(src) || is_bv(src)) && is_enum(dst))` 无条件返回 `true`，既不检查 `dst` 是否为无载荷枚举，也不检查源整数域是否被 `dst` 的全部判别值穷尽覆盖（对照 L18070-18076 对 `pattern_enums` 已经正确要求 `pe.is_exhaustive() && width == pe.bit_width`！）。对非穷尽普通枚举或带载荷枚举，safe `.as(...)` 必须一律拒绝。
3. **[`L18054-18056`](../compiler/fcu_elab/src/exprs.rs#L18054-L18056)**：`(is_int(src) && dst == TermId::CHAR)` 无条件返回 `true`（仅 `u8 -> char` 全部 256 个值均为合法 Unicode 标量值，其余如 `u16`/`u32`/`i32` 在 safe 代码中不得直接 `.as(char)`，须走受检构造或在 `unsafe` 下转换）。

**验收条件**：
- `is_valid_as_cast` 对 `newtype` 严格验证单步直接表示边（`src == underlying(dst)` 或 `dst == underlying(src)`），彻底阻断跨类型 `transmute`（A36-A 报 `E2269`）。
- 禁止 safe `.as(...)` 将整数/BitVec 转换为带载荷枚举或非穷尽枚举（A36-B1/B2 报 `E2269`）。
- 禁止 safe `.as(char)` 接受可能产生代理项或超出 `0x10FFFF` 的整数源类型（如 `u16`/`u32`/`i32`；允许全部值合法的 `u8.as(char)` 及 `char.as(u32)`）。

## 复现环境

2026-12-13，Linux x86_64。基准二进制 `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`（SHA-256 `2a9adce107de7e976e10bbcc5d48ec8192225d62101f3fdf0c747ec80e19e307`），配套干净 sysroot `/home/fin/luna/tmp/formals/row-layout-consistency/library`。以 `check` 及 `build --opt-level 0/2` 实测确认。
