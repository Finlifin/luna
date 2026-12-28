# 22. 类型身份、范式头与分支精化

**语言：** [English](../../../tutorial/22-type-identity-normal-forms-and-refinement.md) · 简体中文

当编译期函数可以自由计算并返回 `Type` 值之后，类型检查器必须明确回答两个问题：两个计算出的类型何时相等？以及函数如何在分支与契约之间精化自己对某个类型或值的已知事实？

Flurry 给出的答案清晰且可判定：将不透明的**范式头（normal-form head）**（`Head<...>`）与透明的**类型计算函数**（`compute(...)`）严格分开，借助 `inline` 分支与 `defer` 签名收敛类型，用 `refines { ... }` 表达零开销编译期契约，并通过**类型模式**解构保留下来的类型形状。

## 范式头与透明类型计算函数

在 Flurry 中，函数声明处的尖括号 `<...>` 专属于**范式头**（`pure comptime fn Name<...> -> Type`）；普通用于计算类型的编译期函数则使用圆括号（`pure comptime fn Name(...) -> Type`）。两种形式承担着截然相反的语义职责：

- **透明类型计算函数（`Name(...)`）：** 调用 `Name(args)` 会在编译期执行函数体（声明 `pure` 时可缓存结果）并返回所得 `Type`。类型相等性比较的是**求值后的结果**。
- **范式头（`Name<...>`）：** 应用 `Name<args>` 会保留头身份 `Name` 及其求值后的参数。编译器**绝不会展开** `Name` 的函数体去把 `Name<args>` 等同于函数体返回的类型——即便经过 `typealias` 也是如此。

```flurry
-- 1. 保留范式头：`Identity<u32>` 保持自身独立的类型身份。
pure comptime fn Identity<T: Type> -> Type {
    T
}

-- 2. 透明类型计算函数：求值结果为 `u64` 或 `u32`。
pure comptime fn WordType(wide: bool) -> Type {
    if wide { u64 } else { u32 }
}

typealias OpaqueWord = Identity<u32>;
typealias PlainWord = WordType(false);

fn accept_plain(x: u32) -> PlainWord {
    -- 合法：`WordType(false)` 已求值为 `u32`。
    x
}

-- 编译期错误：`Identity<u32>` 保留范式头，不会展开为 `u32`。
-- fn reject_opaque(x: u32) -> OpaqueWord {
--     x
-- }
```

| 特性 | 透明函数 `F(args)` | 范式头 `H<args>` |
|---|---|---|
| 声明语法 | `pure? comptime fn F(params) -> Type` | `pure comptime fn H<params> -> Type` |
| 使用点求值行为 | 执行函数体并返回结果 `Type` | 保留 `(H, evaluated_args)`，不展开函数体 |
| 类型相等判定 | 比较求值结果（`F(A) == F(B)` 不蕴含 `A == B`） | 比较头身份 `H` 及 `args` 的语义相等性 |
| 经由 `typealias A = ...` | 解析为求值后的结果类型 | 解析为 `H<args>`，头 `H` 完整保留 |
| 类型模式匹配 | 匹配求值结果的形状 | 直接匹配头 `H` 并提取 `args` |

由于普通类型函数按求值结果比较，像 `pure comptime fn StorageFor(T: Type) -> Type { u32 }` 这样的函数对 `StorageFor(i32)` 与 `StorageFor(f32)` 都会求值为 `u32`。编译器绝不会试图从 `F(A) == F(B)` 反推出 `A == B`。

### `Tuple` 是普通的范式头

内置的 `Tuple` 在词法语法、参数绑定或类型身份上没有任何特例规则。它在 `builtin` 中作为一个标准范式头绑定，接收变参 `meta.List<Type>`：

```flurry
-- `builtin` 中的声明：
-- pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;

typealias PacketFields = Tuple<u32, bool>;

-- 圆括号构造的是元组“值”，而不是元组“类型”。
const FIELD_TYPES: Tuple<Type, Type> = (u32, bool);

-- 手中已有完整的 `meta.List<Type>` 时，应通过具名赋值 `.Es = ...` 传入，
-- 而不是用 `...` 展开后再重新收集。
pure comptime fn RowFromList(cols: meta.List<Type>) -> Type {
    Tuple<.Es = cols>
}

-- 编译期错误：`(u32, bool)` 是类型为 `Tuple<Type, Type>` 的值，不是 `Type`。
-- fn bad_sig(x: (u32, bool)) {}
```

`meta.List<Type>` 本身也完全遵循与 `meta.List<bool>`、`meta.List<Symbol>` 相同的参数绑定与值语义，不存在专用于类型列表的特殊参数类别。

## 基于分支的类型收窄与渐进依赖类型

许多实际接口需要根据某个编译期输入直接决定另一个参数或返回值的类型——例如日志辅助函数按格式标签决定期望的实参类型。Flurry 将透明类型计算函数、`defer` 参数/返回域以及 `inline if` / `inline when` 分支收窄组合起来解决这类问题：

```flurry
pure comptime fn SpecArgType(spec: Symbol) -> Type {
    spec match {
        .int => i64,
        .flag => bool,
        _ => str,
    }
}

fn format_field(
    label: str,
    comptime spec: Symbol,
    value: defer SpecArgType(spec),
) -> str {
    inline when {
        spec == .int => do {
            -- 在该分支中已知 `spec == .int`，因此 `value` 按 `i64` 检查。
            let _scaled: i64 = value * 2;
            label
        },
        spec == .flag => do {
            -- 在该分支中已知 `spec == .flag`，因此 `value` 按 `bool` 检查。
            if value { label } else { "off" }
        },
        else => value,
    }
}

test typed_format_fields {
    let a = format_field("count", .int, 21i64);
    let b = format_field("enabled", .flag, true);
    let c = format_field("note", .text, "ready");
    let _ = (a, b, c);

    -- 编译期错误：`.int` 将 `value` 的类型定为 `i64`，拒绝传入 `"oops"`。
    -- let bad = format_field("count", .int, "oops");
}
```

这里的 `defer SpecArgType(spec)` 将 `value` 的类型构造推迟到调用点提供 `comptime spec` 之后。整个求值严格从左到右进行：

1. 在编译期绑定并求值 `spec`（`.int`、`.flag` 或 `.text`）。
2. 执行 `SpecArgType(spec)`，确定 `value` 的具体类型域（`i64`、`bool` 或 `str`）。
3. 在函数体内部，`inline when` 逐分支收窄 `spec`，解锁对应类型上的合法操作，并只为选中分支生成运行时代码。

### 使用 `Any` 与 `any` 进行渐进精确化

Flurry 还提供渐进类型描述——`Any` 表示任意类型，`any` 表示任意编译期值——且不会引入运行时装箱或虚表。将参数放宽为 `Any` 意味着函数会在每个调用点按调用方的具体类型实例化，而函数体内部只能执行拥有明确证据支撑的操作（例如 `refines` 谓词或 `inline if` 类型判断）：

```flurry
fn flip_bool_or_keep(value: T) -> T where T {
    inline if T == bool {
        not value
    } else {
        value
    }
}
```

当 `inline if` 的条件表达了一条良构的类型命题（如 `T == bool` 或 `Type.predicates.is_tuple(T)`）时，正面事实进入 `then` 分支，其否定事实进入 `else` 分支。若条件无法提取出类型命题，两个分支均按保守策略检查，不会凭空臆造额外假设。

## 精化类型（`refines { ... }`）与 `requires` / `ensures`

**精化类型** `refines { P } Base` 在基础类型描述 `Base` 上附着一条编译期谓词 `P`。它不增加任何运行时包装字节，也不创建新的名义类型，只是在边界处声明必须被证明的约束。

在 `refines { ... }` 内部，`Itself` 指代当前被精化的类型，`itself` 指代当前被精化的值，从而把 `Self` 留给外层 `impl` 类型：

```flurry
fn is_non_empty_tuple(
    value: refines { Type.predicates.is_tuple(Itself) } Any
) -> bool {
    inline for _ in value'tuple_enumerate {
        return true;
    }
    false
}

test tuple_refinement {
    let ok_pair = is_non_empty_tuple((1u32, true));
    let ok_empty = is_non_empty_tuple(());
    let _ = (ok_pair, ok_empty);

    -- 编译期错误：`u32` 不满足 `Type.predicates.is_tuple(Itself)`。
    -- let bad = is_non_empty_tuple(42u32);
}
```

注意 `is_tuple(Itself)` 授予的能力边界：它允许函数体使用 `value'tuple_enumerate`，但**不允许**直接索引 `value.0`，因为 `is_tuple` 并未证明元组的长度。

对于编译期整数关系，`requires`（由调用方证明的前置条件）与 `ensures`（由被调方建立的后置条件）可以在 `pure comptime fn` 调用链间自然传递：

```flurry
pure comptime fn next_slot(index: Integer) -> result: Integer
where ensures result == index + 1
{
    index + 1
}

pure comptime fn checked_slot(index: Integer, len: Integer) -> Integer
where requires 0 <= index and index < len
{
    index
}

pure comptime fn advance_checked(index: Integer, len: Integer) -> Integer
where requires 0 <= index and index + 1 < len
{
    let next = next_slot(index);
    checked_slot(next, len)
}

const VALID_SLOT: usize = advance_checked(2, 5).as(usize);

-- 编译期错误：`4 + 1 < 5` 为假，前置条件在编译期即失败。
-- const BAD_SLOT: usize = advance_checked(4, 5).as(usize);
```

精化检查绝不会静默降级为运行时断言：只要所需谓词为假或无法证明，编译便立即中止并报告诊断。

## 类型模式（`T match { ... }`）

任何 `Type` 值都可以在编译期通过 `T match { ... }` 或 `inline if T is do { ... }` 进行模式匹配。类型模式检查的是**可观测的范式头**，并从中提取类型或值参数。

在范式头模式中，需要特别留意单引号 `'` 的词法区别：

- 不带引号的标识符（`len`、`Elem`）引入一个**新的模式绑定**。
- 带前置单引号的标识符（`'u32`、`'Expected`）引用外层作用域中的**已有绑定**并与之比较。

```flurry
pure comptime fn array_len_of(T: Type, Expected: Type) -> ?usize {
    T match {
        Array<'Expected, len> => len,
        _ => null,
    }
}

pure comptime fn same_pair_args(T: Type) -> bool {
    T match {
        Tuple<A, (B if A == B)> => true,
        _ => false,
    }
}

const SAMPLES_LEN: ?usize = array_len_of(Array<f32, 8>, f32);  -- 8usize
const MISMATCH_LEN: ?usize = array_len_of(Array<u32, 8>, f32); -- null
const IS_HOMOGENEOUS: bool = same_pair_args(Tuple<u32, u32>);  -- true
```

### 依赖域传播与不透明边界

当范式头的后置参数类型依赖于前置参数时，同一候选分支内前置位置的常量模式或 `'T` 子模式会为后续模式绑定确立类型域：

```flurry
pure comptime fn Box<T: Type, value: T> -> Type {
    T
}

comptime fn extract_bool_box(T: Type) -> bool {
    T match {
        -- `'bool` 固定了 `T = bool`，因此 `contents` 按 `bool` 检查。
        Box<('bool as Kind), contents> => Kind == bool and contents,
        _ => false,
    }
}

comptime fn opaque_does_not_unfold() -> bool {
    -- `Identity<Box<bool, true>>` 的范式头仍是 `Identity`；
    -- 匹配 `Box<...>` 不会展开 `Identity`，因此返回 `false`。
    Identity<Box<bool, true>> match {
        Box<_, _> => true,
        _ => false,
    }
}
```

两条规则守住了类型模式的可靠性：

1. **绝不展开不透明范式头：** `Identity<Box<bool, true>>` 的头是 `Identity`，绝不是 `Box`。
2. **绝不反推透明类型工厂：** 匹配 `WordType(true)` 看到的是求值结果 `u64`，绝不可能反推出当时传入的 `true`。

## 核心要点

- 需要保留并按名义匹配类型构造器身份时，使用 `pure comptime fn Head<...> -> Type`；需要按求值结果透明计算类型时，使用 `pure comptime fn compute(...) -> Type`。
- `Tuple` 是接收 `meta.List<Type>` 的普通范式头，没有特判规则；已有列表时直接用 `Tuple<.Es = cols>` 传入。
- 将 `defer` 类型标注与 `inline if` / `inline when` 结合，可以在零运行时装箱开销下按编译期输入干净地收窄类型。
- `refines { P } Base`（配合 `Itself`/`itself`）与 `requires`/`ensures` 表达实例化前即可检查的零开销编译期契约。
- 类型模式（`T match { ... }`）针对保留的范式头匹配，用裸标识符引入新绑定，用 `'id` 与外层已有绑定比较。

---

**导航：** [← 21. 编译期计算与阶段分层](21-compile-time-computation-and-staging.md) · [教程目录](README.md) · [23. 属性系统、结构反射与自定义 derive fn →](23-attributes-reflection-and-custom-derivers.md)

**权威参考：** [类型身份与类型关系](../docs/type/type-identity.md) · [Comptime 函数、纯性与范式](../docs/comptime/purity-and-normal-form.md) · [参数化、Any 与上下文检查](../docs/type/comptime-gradual-dependent-type.md) · [精化要求](../docs/type/refined-type.md) · [类型模式](../docs/type/type-patterns.md)
