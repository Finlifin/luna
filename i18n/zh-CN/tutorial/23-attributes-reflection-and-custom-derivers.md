# 23. 属性系统、结构反射与自定义 `derive fn`

**语言：** [English](../../../tutorial/23-attributes-reflection-and-custom-derivers.md) · 简体中文

在不少系统代码库中，元数据注解、编译期类型内省与 trait 派生往往是三套互不兼容的子系统，各自维护独立的迷你语法。Flurry 将这三者统一建立在 `meta.Object` 与普通 `comptime` 函数之上：属性在编译期求值为 `meta.Object`，反射按清晰分层读取结构、布局与属性，而 `derive fn` 把可复用的生成策略转化为经过完整检查的标准 trait 实现。

## 属性系统：`^attrs.*` 与 `.key value`

每个前缀属性 `^expr` 都在编译期将 `expr` 求值为一个 `meta.Object`，并附着到紧随其后的声明、字段、枚举变体、参数、语句或匹配分支上。

官方编译器属性统一放在内置包 `attrs` 中，遵循常规词法作用域（可用 `use` 导入或起别名）。用户自定义元数据既可以用前缀对象字面量（`^{ key: val }`）附着，也可以在定义体或模块体内用内部配置项 `.key value` 书写：

```flurry
use attrs.abi as calling_conv;

^calling_conv(.c)
fn add_c(a: u32, b: u32) -> u32 {
    a + b
}

^attrs.layout.align(16usize)
struct WireFrame {
    -- 内部配置项附着于 `WireFrame` 本身，而不是 `header`，
    -- 且不会产生任何运行时字段。
    .schema_version 2,

    -- 字段级属性仅附着于对应字段，不会泄漏到 `WireFrame`。
    ^{ wire_role: .header }
    header: u32,

    ^{ wire_role: .payload, redacted: true }
    payload: u64,
}
```

两条严格规则可以避免属性误配：

1. **官方属性一律通过 `^attrs.*` 构造。** 禁止用裸键或内部配置项书写官方属性（例如 `.packed true` 会被拒绝）；必须使用 `^attrs.packed.byte`、`^attrs.packed.bit`、`^attrs.layout.align(16usize)`、`^attrs.abi(.c)`、`^attrs.derivation.default` 或 `^attrs.stable_since("1.0.0")`。
2. **确定性合并优先级。** 当一个声明同时带有内部 `.key value` 配置与多层堆叠的前缀 `^expr` 属性时，按从内到外的确定顺序合并：

| 层级 | 应用顺序 | 优先级 |
|---|---|---|
| 内部 `.key value` 配置项 | 最先应用（按源码顺序） | 基础用户元数据 |
| 内层前缀 `^expr`（最靠近目标项） | 随后应用（由内向外） | 覆盖前序层级中的同名键 |
| 最外层前缀 `^expr`（最上方） | 最后应用 | 优先级最高；键冲突时以其为准 |

```flurry
^{ tier: 1, tag: .outer }
^{ tier: 2, owner: .middle }
struct Layered {
    .tier 3,
    .base true,
    value: u32,
}
-- 合并后的 `Layered'attribute` 包含：tier = 1, tag = .outer, owner = .middle, base = true。
```

## 读取属性以及结构反射与布局反射的分离

在编译期读取某个声明合并后的元数据使用后缀视图 `Target'attribute`，它返回一个 `meta.Object`：

```flurry
comptime fn wire_schema_version(T: Type) -> ?Integer {
    T'attribute.get(.schema_version, Integer)
}

const FRAME_VERSION: ?Integer = wire_schema_version(WireFrame); -- 2
```

对于范式实例（如 `Vec<u32>` 或指向它的 `typealias`），`Target'attribute` 会读取其头声明上合并后的属性，同时完整保留该实例的类型身份。

### 将结构反射与布局查询解耦

Flurry 刻意把**结构反射**（字段、名称、变体、属性）与**布局及 ABI 反射**（大小、对齐、表示形式、ABI 摘要）分离开来。查询结构体字段名或字段类型不会迫使编译器计算目标字节布局，也不依赖目标 ABI 配置就绪：

| 分层 | 代表性 API | 所需前提 |
|---|---|---|
| **属性层** | `T'attribute`、`meta.struct_field_attributes(T)` | 声明元数据 |
| **结构层** | `meta.struct_field_names(T)`、`meta.struct_field_types(T)`、`T.fields(.include_private = true)`、`T.variants()` | 已应用的类型定义（不要求目标布局） |
| **布局与表示层** | `Type.size_of(T)`、`Type.align_of(T)`、`Type.repr_of(T)` | 具体的运行时可表示类型 + 目标 ABI |
| **ABI 摘要层** | `meta.type_id(T) -> u128` | 具体的可交付类型 + 目标布局（跨会话 Merkle 摘要，与编译期 `==` 不同） |

```flurry
^attrs.packed.byte
struct PacketHeader {
    magic: u32,
    version: u16,
    flags: u8,
}

comptime fn inspect_header() -> bool {
    let names = meta.struct_field_names(PacketHeader);
    let types = meta.struct_field_types(PacketHeader);
    let is_packed = Type.repr_of(PacketHeader) match {
        meta.TypeRepr.byte_packed => true,
        _ => false,
    }
    let size_ok = Type.size_of(PacketHeader) == 7usize;
    let has_digest = meta.type_id(PacketHeader) != 0u128;
    names.len() == 3 and types[0] == u32 and is_packed and size_ok and has_digest
}
```

使用反射时需要注意以下几条重要边界：

- **指针布局独立性：** `Type.size_of(*T)` 始终等于 `Type.size_of(usize)` 且不展开 `T`，因此通过指针递归的结构体（`next: ?*Node`）具有有限布局，而按值循环嵌套（`next: Node`）会被直接拒绝为非法布局。
- **不静默回退为空列表：** 对非结构体或未应用泛型调用 `meta.struct_field_types(u32)`、`meta.struct_field_types(UnappliedStruct)` 会产生编译期错误，不会悄悄返回 `[]`；只有真正的空结构体才返回 `[]`。
- **仅限编译期的类型没有运行时布局：** `Type.size_of(Type)` 会因违反前置条件而被拒绝（而不会被归类为动态大小类型）。
- **`meta.type_id(T)` 是 ABI 身份，而非语义相等：** `meta.type_id(T)` 将规范路径、有效版本（可通过 `^attrs.stable_since("...")` 锚定）、目标布局与传递依赖哈希为 128 位摘要，用于跨边界 ABI 校验；编译期类型检查仍以第 22 章的名义 `==` 为准。

## 编写可插拔的 `derive fn` 策略

`derive fn` 是用于为目标主体类型（`Self`）生成受检 trait `impl` 的编译期生成器。需要明确的是，`derive fn` 是一套通用的 trait 派生机制：它既适用于**标准核心 trait**（如 `Eq`、`Hash`、`Clone`、`Debug` 或自定义领域 trait），也同样适用于**开放的二层协议 trait**（如带参数的序列化或编解码 trait `Serialize<.json>`）。

### 默认策略、显式 `.use(...)` 与多 trait `derive`

```flurry
trait FieldSummary {
    fn field_count(*self) -> usize;
    fn schema_tag(*self) -> str;
}

-- 为 `FieldSummary` 注册默认派生策略：
^attrs.derivation.default
derive fn summary_default for FieldSummary
where requires Type.predicates.is_struct(Self)
{
    fn field_count(*self) -> usize {
        const COUNT: usize = meta.struct_field_names(Self).len().as(usize);
        COUNT
    }

    fn schema_tag(*self) -> str {
        "standard"
    }
}

-- 接收编译期配置参数的具名可插拔策略：
derive fn summary_with_tag(tag: str, .include_redacted: bool = true) for FieldSummary
where requires Type.predicates.is_struct(Self)
{
    fn field_count(*self) -> usize {
        const COUNT: usize = comptime {
            let field_attrs = meta.struct_field_attributes(Self);
            var visible: Integer = 0;
            for i in 0..field_attrs.len() {
                let is_redacted = field_attrs[i].get(.redacted, bool) match {
                    flag? => flag,
                    null => false,
                }
                if include_redacted or not is_redacted {
                    visible = visible + 1;
                }
            }
            visible.as(usize)
        }
        COUNT
    }

    fn schema_tag(*self) -> str {
        tag
    }
}

struct Metric {
    ts: u64,
    value: f64,
}

-- 使用 `^attrs.derivation.default` 注册的默认策略：
derive FieldSummary for Metric;

-- 通过 `.use(...)` 显式选用带参数的具名策略：
derive FieldSummary.use(summary_with_tag("wire-public", .include_redacted = false))
    for WireFrame;

test custom_derives {
    let m = Metric { ts: 1u64, value: 3.5f64 }
    let f = WireFrame { header: 1u32, payload: 99u64 }
    -- `m.field_count()` 为 2（"standard"）；
    -- `f.field_count()` 为 1（"wire-public"），因为 `payload` 标记了 `redacted: true`。
    let _ = (m.field_count(), m.schema_tag(), f.field_count(), f.schema_tag());
}
```

### 标准 trait 派生器中的反射驱动字段遍历

内置与自定义派生器还可以借助带证明的字段句柄（`Self.fields(.include_private = true)`）直接遍历结构体字段，这与 `library/meta/deriving/runtime/` 中实现 `Hash`、`Eq` 等标准 trait 的方式完全一致：

```flurry
trait Checksum {
    fn checksum(*self) -> u64;
}

impl Checksum for u32 {
    fn checksum(*self) -> u64 {
        self.*.as(u64)
    }
}

impl Checksum for u64 {
    fn checksum(*self) -> u64 {
        self.*
    }
}

^attrs.derivation.default
derive fn checksum_by_fields for Checksum
where requires Type.predicates.is_struct(Self)
{
    fn checksum(*self) -> u64 {
        var acc: u64 = 0u64;
        const fields = Self.fields(.include_private = true);
        inline for i in 0..fields.len() {
            const f = fields[i];
            acc = acc +% f.ptr(self).as(Checksum).checksum();
        }
        acc
    }
}

struct Record {
    id: u32,
    seq: u64,
}

derive Checksum for Record;
```

### 派生规则与一致性边界

由 `derive` 生成的每个 `impl` 都必须经过与手写 `impl` 完全相同的检查流水线：

- **多 trait 匿名 `derive`：** `derive Copy, Eq, Clone, Debug for MyErr;` 会按顺序展开为共享同一目标类型与 `where` 子句的多个独立实现。
- **具名派生（`derive:name`）：** 仅接受单个 trait 表达式，生成的具名实现在未显式选用或经由 `impl use` 挂载前保持包内私有。
- **显式 `.use(...)` 不静默回退：** 若指定的具名策略未通过 `requires` 子句或适用性检查，编译立即报错，而不会转去尝试默认策略。
- **策略身份在生成后被擦除：** 对同一 `(Trait, Subject, Phase)` 以相同结构精度应用两个不同策略，同样会触发一致性冲突错误。
- **安全与阶段标记必须显式写明：** 派生 `unsafe trait` 必须写 `unsafe derive`；生成编译期相实现必须写 `comptime derive`（详见第 24 章）。

## 核心要点

- 属性（`^expr` 与内部 `.key value`）在编译期求值为 `meta.Object`，按“内部配置 → 内层前缀 → 外层前缀”的确定顺序合并；官方编译器键一律通过 `^attrs.*` 构造。
- 结构反射（`meta.struct_field_names`、`meta.struct_field_types`、`Self.fields(...)`）与目标布局（`Type.size_of`、`Type.align_of`、`Type.repr_of`）及 ABI 摘要（`meta.type_id`）分层解耦。
- `derive fn` 定义可插拔、可参数化的编译期派生策略，同时服务于标准 trait 与开放二层协议 trait，既可由 `^attrs.derivation.default` 自动选中，也可通过 `Trait.use(strategy)` 显式指定。
- 所有派生出的实现都必须经过完整的一致性、孤儿规则、安全性与契约检查——派生不绕过任何类型系统约束。

---

**导航：** [← 22. 类型身份、范式头与分支精化](22-type-identity-normal-forms-and-refinement.md) · [教程目录](README.md) · [24. 两相 Trait、编译期协议与自定义视图 →](24-two-phase-traits-and-comptime-protocols.md)

**权威参考：** [属性系统](../docs/comptime/attribute.md) · [类型反射与布局](../docs/type/reflection-and-layout.md) · [Type ID（不稳定）](../docs/type/type_id.md) · [派生与策略](../docs/traits/derivation.md) · [`library/meta/deriving/runtime/hash.fl`](../../../library/meta/deriving/runtime/hash.fl) · [`library/meta/reflection/structure.fl`](../../../library/meta/reflection/structure.fl)
