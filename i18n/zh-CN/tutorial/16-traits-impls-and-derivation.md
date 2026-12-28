# 16. Trait、实现与 derive

**语言：** [English](../../../tutorial/16-traits-impls-and-derivation.md) · 简体中文

在日常 Flurry 开发中，与 trait 打交道通常按可定制程度分为三个阶段：首先为数据类型**派生（`derive`）**标准协议，其次在需要自定义行为时手动编写 **`impl Trait for T`**，最后在多个类型需要共享抽象契约时**设计自己的 `trait`**。

本章按这一工作流逐步展开，说明如何用 `.as(Trait)` 消除同名歧义与投影关联项，并梳理 `builtin` 与 `std` 中最常用的核心内置协议。

## 第一阶段：从 `derive` 开始

绝大多数结构体和枚举都需要结构化相等、按位复制、深拷贝或调试输出。与其手写样板 `impl` 块，不如直接在类型声明后附上一条独立的 `derive` 声明：

```flurry
enum HttpStatus {
    ok,
    not_found,
    internal_error,
}

derive Copy, Clone, Eq, Debug for HttpStatus;
```

单条匿名 `derive` 支持用逗号列出多个共享同一目标类型和 `where` 子句的 trait，并将每一项展开为普通 `impl`，走完完整的类型检查与一致性校验流程。对泛型类型，只需在 `where` 中写明元素约束：

```flurry
struct RangePair
where
    T,
{
    low: T,
    high: T,
}

derive Clone, Copy, Eq for RangePair<T>
where
    T :- Copy + Eq;
```

另有两类 `derive` 形式用于专门场景：

- **显式选择策略（`.use(strategy)`）**：trait 可以注册默认策略（`^attrs.derivation.default`），你也可以通过 `derive FormatLabel<.json>.use(json_label) for Record;` 显式指定策略。若显式策略不满足前置条件，编译器会立即拒绝，绝不静默回退到默认策略。
- **`unsafe derive`**：派生 `unsafe trait`（例如自定义安全不变量标记）时必须写成 `unsafe derive TrustedMarker for Handle;`，以显式承担该 trait 的不变量。使用结构反射编写自定义 `derive fn` 生成器将在[23. 属性系统、结构反射与自定义 derive fn](23-attributes-reflection-and-custom-derivers.md)中介绍。

## 第二阶段：用 `impl Trait for T` 实现已有 Trait

当逐字段的结构行为不符合需求时——例如在判等时忽略缓存字段、定义自定义排序规则、输出面向人类的文本格式或添加自定义字面量后缀——可以直接用 `impl Trait for T` 手动实现。

下面按 `library/builtin/` 中的精确签名，为一个语义化版本类型实现 `Eq`、`Ord`、`Hash` 与 `Display`：

```flurry
use builtin.fmt.{ByteWriter, Display}

struct SemVer {
    major: u32,
    minor: u32,
    patch: u32,
}

derive Clone, Copy for SemVer;

impl Eq for SemVer {
    fn eq(*self, other: *Self) -> bool {
        self.major.* == other.major.*
            and self.minor.* == other.minor.*
            and self.patch.* == other.patch.*
    }
}

impl Ord for SemVer {
    fn cmp(*self, other: *Self) -> Order {
        if self.major.* != other.major.* {
            return self.major.cmp(other.major);
        }
        if self.minor.* != other.minor.* {
            return self.minor.cmp(other.minor);
        }
        self.patch.cmp(other.patch)
    }
}

impl Hash for SemVer {
    fn hash(*self, state: *H) -> void
    where
        H: Type,
        requires H :- Hasher,
    {
        state.as(Hasher).write_u32(self.major.*);
        state.as(Hasher).write_u32(self.minor.*);
        state.as(Hasher).write_u32(self.patch.*);
    }
}

impl Display for SemVer {
    fn fmt(*self, output: *W, comptime .format: str = "") -> !W.Err void
    where
        W :- ByteWriter,
    {
        self.major.fmt(output)!;
        output.write_str(".")!;
        self.minor.fmt(output)!;
        output.write_str(".")!;
        self.patch.fmt(output)
    }
}
```

`Ord` 自带默认方法（`lt`、`le`、`gt`、`ge`、`min`、`max`、`clamp`），`Eq` 自带默认 `ne`，因此只需实现 `eq` 和 `cmp`，`SemVer` 即可自动支持全部比较运算符（`==`、`!=`、`<`、`<=`、`>`、`>=`）。

### 自定义字面量后缀（`LiteralInto`）

诸如 `50ms` 的带后缀字面量会脱糖为 `LiteralInto<suffix, R> for S`，其中 `suffix` 为 `Symbol`（`.ms`），`R` 为目标类型：

```flurry
struct Millis {
    value: u64,
}

derive Clone, Copy, Eq for Millis;

impl LiteralInto<.ms, Millis> for Integer {
    pure fn literal_into(comptime value: Integer) -> Millis {
        Millis { value: value.as(u64) }
    }
}

test literal_suffix_example {
    let timeout: Millis = 250ms;
    println("{}", timeout.value);
}
```

因为 `R` 属于完整 trait 实例 `LiteralInto<.ms, R>` 的一部分，只要外围类型上下文能够区分 `R`，同一个后缀 `.ms` 可以合法地转换到多个不同类型。

### 实现 `Iterator`

Flurry 的核心 `Iterator` 协议由关联类型 `Item` 与内联推送方法 `iterate(self)` 组成，通过 `builtin.iterator.emit_item` 产出元素：

```flurry
use builtin.iterator.emit_item;

struct Countdown {
    current: u32,
}

impl Iterator for Countdown {
    assoc Item: Type = u32;

    inline fn iterate(self) -> #emit_item<u32> void {
        var n = self.current;
        while n > 0 {
            emit_item(n)#;
            n -= 1;
        }
    }
}
```

实现 `Iterator` 后，`Countdown` 会立即获得全部默认适配器与消费方法（`foreach`、`map`、`filter`、`fold` 等）。诸如 `emit_item` 这样的内联效应将在[28. 零开销效应：Direct Passing 与 inline effect](28-zero-overhead-effects-direct-passing-and-inline.md)中深入讲解。

## 第三阶段：设计自己的 `trait`

一条 trait 声明由四个核心要素构成精确的行为契约：

- **父接口（`:-`）**：写在 `where` **之前**（例如 `trait Report :- Reading + Named`）。凡实现 `Report` 的类型都必须同时实现 `Reading` 与 `Named`。
- **关联项（`assoc`）**：可以是类型（`assoc Element: Type;`）或编译期值（`assoc capacity: usize = 1;`）。关联项统一使用 `assoc`（绝不使用 `type`）。如果关联类型本身需要参数，用 `for<S: Type> Type` 将其声明为编译期函数类型（不存在 `assoc Output<S>: Type` 的头形式）。
- **必需方法与默认方法**：必需方法以 `;` 结尾；默认方法带有 `{ ... }` 函数体，并严格依据 trait 自身成员及父接口进行检查。
- **`unsafe trait`**：标记带有“仅靠方法签名无法自动证明的语义不变量”的接口（例如 `std.mem.Allocator`）。实现者必须使用 `unsafe impl`，而单个方法本身是否 `unsafe` 仍完全取决于该方法是否声明为 `unsafe fn`。

```flurry
trait Reading {
    fn read(*self) -> u32;
}

trait Named {
    fn name(*self) -> str;
}

trait SampleSource :- Reading + Named
where
    .unit: str = "raw",
{
    assoc Element: Type;
    assoc capacity: usize = 1;

    fn sample(*self) -> Element;

    fn report(*self) {
        println("{} ({}): {}", self.as(Named).name(), unit, self.as(Reading).read());
    }
}
```

每个 `impl` 中的方法契约都遵循行为子类型（behavioral subtyping）：实现可以接受相同或更弱的 `requires` 前置条件、承诺相同或更强的 `ensures` 后置条件、返回 trait 错误行（`!E`）或效应行（`#Eff`）的子集，同时必须严格保持 `unsafe fn` 边界以及 trait 声明的 `pure fn` 承诺。

## 用 `.as(Trait)` 消除歧义与投影关联项

当作用域中两个 trait 声明了同名方法，或者你需要从特定 trait 投影关联项时，使用后缀 `.as(Trait)`：

```flurry
trait Serialize
where
    format: Symbol,
{
    fn serialize(*self) -> str;
}

struct Metric {
    name: str,
}

impl Serialize<.json> for Metric {
    fn serialize(*self) -> str { "{\"name\":\"metric\"}" }
}

impl Serialize<.text> for Metric {
    fn serialize(*self) -> str { "metric" }
}

test trait_disambiguation {
    let m = Metric { name: "cpu" }

    -- 成员简写将 `.json` 应用于 `Serialize` 的开放参数：
    let a = m.serialize<.json>();

    -- 当多个 trait 共享同名方法时，用显式 `.as(Trait)` 消除歧义：
    let b = m.as(Serialize<.text>).serialize();

    println("{} {}", a, b);
}
```

类型级的关联项投影遵循完全一致的 `.as(Trait)` 写法：`Counter.as(SampleSource).Element` 表示 `impl SampleSource for Counter` 中定义的 `Element` 类型。

## 核心语言协议

| 协议 | 所属模块 | 关键关联项 / 方法成员 | 对应语法或职责 |
|---|---|---|---|
| `Eq` | `builtin` | `where .Rhs: Type = Self`, `fn eq(*self, other: *Rhs) -> bool` | `==`、`!=` |
| `Ord` | `builtin` | `Ord :- Eq`, `fn cmp(*self, other: *Self) -> Order` | `<`、`<=`、`>`、`>=`、`min`、`max`、`clamp` |
| `Hash` / `Hasher` | `builtin` | `fn hash(*self, state: *H) where H: Type, requires H :- Hasher` | 供 `HashMap` / `HashSet` 使用的流式哈希 |
| `Display` | `builtin.fmt` | `fn fmt(*self, output: *W, comptime .format: str = "") -> !W.Err void where W :- ByteWriter` | 经由 `ByteWriter` 的可读格式化 |
| `Debug` | `builtin.fmt` | `fn write_debug(*self, output: *W) -> !W.Err void where W :- ByteWriter` | 经由 `ByteWriter` 的调试格式化 |
| `LiteralInto` | `builtin` | `where suffix: Symbol, R: Type`, `pure fn literal_into(comptime value: Self) -> R` | 自定义字面量后缀（`50ms`、`32px`） |
| `Iterator` | `builtin` | `assoc Item: Type`, `inline fn iterate(self) -> #emit_item<Item> void` | 推送式迭代、适配器与消费方法 |
| `From` / `Into` / `TryFrom` / `TryInto` | `builtin` | `fn from(source: Source) -> &source Self`, `assoc Err: Type` | 显式无错与可失败类型转换 |
| `Add`、`Sub`、`Mul`、`Div`、`Rem` | `builtin` | `where .Rhs: Type = Self, .postfix: str = ""`, `assoc Output: Type` | 算术与后缀运算符（`+`、`++`、`+%`、`+\|`、`+.`） |

---

- **上一章：** [15. 泛型与 where 子句](15-generics-and-where-clauses.md)
- **目录：** [教程目录](README.md)
- **下一章：** [17. 偏特化、结构精度与一致性](17-specialization-and-coherence.md)
- **权威文档：** [接口声明与契约](../docs/traits/declarations.md) · [派生与策略](../docs/traits/derivation.md) · [语法协议与能力入口](../docs/traits/protocols.md) · [基础内置 Trait](../../../library/builtin/protocols/traits.fl)
