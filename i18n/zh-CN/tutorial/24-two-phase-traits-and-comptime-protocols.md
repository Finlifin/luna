# 24. 两相 Trait、编译期协议与自定义视图

**语言：** [English](../../../tutorial/24-two-phase-traits-and-comptime-protocols.md) · 简体中文

许多类型——例如 `str`、`?T`、`!E T`、整数以及自定义领域结构体——会同时出现在 `runtime` 与 `comptime` 代码中。然而两个阶段的操作规则截然不同：运行时方法接收 `*self` 指针并可以使用运行时内存或效应，而编译期方法没有指针、接收值引用 `self`。

Flurry 通过两种互补模式处理跨阶段 trait——**单 trait 两相协议**（`^attrs.comptime_phase` + `comptime impl`）与**双轨 `pure comptime trait`**（`Eq` / `ComptimeEq`）——并在此基础上提供自定义 `case` 模式视图与两相变参/属性收集协议。

## Trait 相归属与函数执行阶段

Flurry 将两项属性严格解耦：

1. **Trait 相归属（`runtime phase` 与 `comptime phase`）：** 决定成员应由 `impl` / `derive` 还是由 `comptime impl` / `comptime derive` 兑现。
2. **函数执行阶段（`fn` 与 `comptime fn`）：** 决定单个方法体在运行时执行还是在编译期执行。

| Trait 声明形式 | 成员注解 | Trait 相 | 兑现方式 |
|---|---|---|---|
| `trait Tr` | *（无）* | 运行时相 | `impl Tr for T` / `derive Tr for T` |
| `trait Tr` | `^attrs.comptime_phase` | 编译期相 | `comptime impl Tr for T` / `comptime derive Tr for T` |
| `pure comptime trait CTr` | *（所有成员隐式归属编译期相）* | 仅编译期相 | `comptime impl CTr for T` / `comptime derive CTr for T` |

在 `comptime impl` 内部（无论是兑现 `^attrs.comptime_phase` 成员还是实现 `pure comptime trait`），每个编译期方法都**必须显式声明 `comptime fn`** 并使用无指针的 `self`（不能写 `*self`）。`comptime impl` 绝不会悄悄把普通 `fn` 改写成 `comptime fn`。

## 单 Trait 两相协议（`^attrs.comptime_phase`）

当一项协议在逻辑上属于同一个 trait——尤其是编译器按上下文阶段自动分派的协议——可以用 `^attrs.comptime_phase`（由 `attrs.prelude` 导出）标注其编译期成员：

```flurry
use attrs.comptime_phase;

trait CodecInfo {
    -- 跨两相共享的只读签名级关联项。
    assoc WireWidth: usize;

    fn encode_len(*self) -> usize;

    ^comptime_phase
    comptime fn static_width(self) -> usize;
}

struct FrameHeader {
    tag: u16,
}

impl CodecInfo for FrameHeader {
    assoc WireWidth: usize = 2usize;

    fn encode_len(*self) -> usize {
        FrameHeader.as(CodecInfo).WireWidth
    }
}

comptime impl CodecInfo for FrameHeader {
    assoc WireWidth: usize = 2usize;

    ^comptime_phase
    comptime fn static_width(self) -> usize {
        FrameHeader.as(CodecInfo).WireWidth
    }
}

test two_phase_codec {
    let runtime_hdr = FrameHeader { tag: 7u16 }
    const STATIC_W: usize = comptime {
        let hdr = FrameHeader { tag: 7u16 }
        hdr.static_width()
    }
    let _ = (runtime_hdr.encode_len(), STATIC_W);
}
```

### 共享一致性与禁止跨精度回退

对于普通 trait，`impl` 与 `comptime impl` 共处**同一个实现世界**：

- 同一实现头的互补 `impl` 与 `comptime impl` 在所有共享的签名级 `assoc` 项上必须求值一致（如果在上面的 `comptime impl` 中写成 `assoc WireWidth: usize = 4usize;`，会直接报编译期错误）。
- 实现解析先按统一结构精度选出**最特化的实现关系**，再检查该获胜关系是否提供了所请求的相。若存在更特化的运行时 `impl Inspect for Special` 却缺少对应的 `comptime impl Inspect for Special`，在 `Special` 上调用编译期相方法会立即报缺相错误，**绝不会**回退到更宽泛的 `comptime impl Inspect for T`。

## 双轨 `pure comptime trait`（`Eq` / `ComptimeEq`）

当某个类型同时存在于两个阶段，且**用户会在两阶段直接调用同名方法**（例如 `eq`、`ne`、`hash`、`is_some`）时，把两个同名方法塞进同一个 trait 会发生名称冲突。Flurry 通过**双轨 trait**解决这一问题：将一个普通运行时 trait 与一个 `pure comptime trait` 配对：

- `builtin.Eq` / `meta.ComptimeEq`
- `builtin.Hash` / `meta.ComptimeHash`
- `OptionalOps` / `meta.ComptimeOptionalOps`

在 `pure comptime trait` 中，`pure` 的含义是**仅限编译期相**（而非函数纯度——其中的方法仍需显式写出 `comptime fn` 或 `pure comptime fn`）。Flurry 不存在单独的 `comptime trait` 语法。

```flurry
struct TagId {
    raw: u32,
}

impl Eq for TagId {
    fn eq(*self, other: *Self) -> bool {
        self.raw.* == other.raw.*
    }
}

comptime impl ComptimeEq for TagId {
    comptime fn eq(self, other: Self) -> bool {
        self.raw == other.raw
    }
}

fn runtime_same(a: TagId, b: TagId) -> bool {
    a.eq(b.ref)
}

comptime fn comptime_same(a: TagId, b: TagId) -> bool {
    -- 在编译期上下文中，无限定方法查找优先考虑 `pure comptime trait`
    -- （第一优先级），直接选中 `ComptimeEq.eq`，无需任何 `comptime_` 前缀。
    a.eq(b)
}
```

在编译期表达式中进行无限定方法查找时，编译器会先检查可见的 `pure comptime trait` 候选（第一优先级），再考虑普通 trait（第二优先级）：

- 若恰好只有一个 `pure comptime trait` 适用，则立即锁定该来源；若后续签名或契约检查失败，编译器直接报告该错误，绝不回退到普通运行时 trait。
- 若存在多个 `pure comptime trait` 竞争，查找会报歧义（可用 `value.as(ComptimeEq).eq(other)` 显式消歧）。
- 运行时表达式绝不会查询 `pure comptime trait` 的实现。

### 双轨设计与单 Trait 两相的选型

| 考量维度 | 双轨（`Trait` + `pure comptime trait`） | 单 Trait 两相（`^attrs.comptime_phase`） |
|---|---|---|
| 主要调用方 | 用户在两个阶段直接调用 `x.method(...)` | 编译器按当前阶段自动分派的协议 |
| 方法命名 | 面向用户的同名方法（`eq`、`hash`、`is_some`），无 `comptime_` 前缀 | 同一 trait 内各自声明运行时与编译期协议入口 |
| 编译期查找层级 | 第一优先级（`pure comptime trait`） | 普通 trait 层级（第二优先级） |
| 一致性关系 | 两个独立的实现世界 | 共享同一个实现世界（构成互补两半） |
| 内置包示例 | `Eq`/`ComptimeEq`、`Hash`/`ComptimeHash`、`OptionalOps`/`ComptimeOptionalOps` | `ConcatPatternView`、`VariantPatternView`、`VariadicCollector`、`ExtendedVariadicCollector` |

## 自定义模式视图（`case`）与两相模式协议

Flurry 提供两种互补的方式来定制模式匹配：面向自定义类型的轻量级 **`case` 视图**，以及驱动 `++`、`[a, ...rest]`、区间与虚拟标签句柄等语法的**编译器两相模式视图协议**。

### 自定义 `case` 视图

`case` 视图声明在 `struct` 或 `impl` 块内部，返回一个可选载荷（通常为 `?Tuple<...>`）：返回 `null` 表示不匹配，返回非空元组则向 `.name(p0, p1)` 模式提供提取出的值。为只读的 `*self` 视图标注 `^attrs.purity.p3`，可允许模式编译器跨多个分支缓存单次调用结果，并跳过对通配符（`_`）字段的物化：

```flurry
struct HttpRequest {
    method: str,
    path: str,
    content_length: usize,

    ^attrs.purity.p3
    pub case post_json(*self) -> ?Tuple<str, usize> {
        if self.method.* == "POST" and self.content_length.* > 0usize {
            (self.path.*, self.content_length.*)
        } else {
            null
        }
    }
}

fn route(req: HttpRequest) -> str {
    req match {
        .post_json("/api/items", len) if len <= 4096usize => "create_item",
        .post_json("/api/items", _) => "payload_too_large",
        .post_json(path, _) => path,
        _ => "fallback",
    }
}
```

### 两相编译器模式协议

内置模式语法对接到 `builtin` 中的单 trait 两相协议（参见 [`library/builtin/protocols/patterns.fl`](../../../library/builtin/protocols/patterns.fl)）：

- **`ConcatPatternView`**（`"prefix" ++ rest` / `head ++ ".fl"`）：`impl ConcatPatternView for str` 用 `*self` 驱动运行时拆分，`comptime impl ConcatPatternView for str` 用值引用 `self` 驱动编译期拆分。
- **`ListPatternView`**（`[first, second, ...rest]`）：同时提供运行时 `*self` 入口与 `^attrs.comptime_phase` 的 `self` 入口。
- **`RangePatternView`**（`lo..hi`、`lo..=hi`）：运行时检查 `RangeEnd<Bound>`，编译期检查 `RangeEnd<BoundComptime>`。
- **`VariantPatternView`**（以及标记 trait `unsafe trait StableVariantPatternView`）：让紧凑的数据导向句柄（如 arena 中的 `NodeIndex`）无需采用 AoS `enum` 布局即可直接匹配 `.tag(p0, p1)` 或 `.tag { field: pat }`，由 `assoc View: pure comptime fn(Symbol) -> Type` 按标签计算载荷视图类型。

每个协议都有对应的 `unsafe trait Stable*` 子 trait，用以证明观测具备引用稳定性，从而授权编译器将重复观测合并为单一决策 DAG，并对封闭标签集完成穷尽性证明。

## 变参与属性收集协议

变参调用（`f(a, b, c)`）与扩展属性调用（`f { host: "localhost", port: 8080 }`）同样建立在 `builtin` 的单 trait 两相协议之上：

```flurry
-- 节选自 `library/builtin/protocols/ops.fl`：
-- pub trait VariadicCollector {
--     assoc Tmp: pure comptime fn(Type) -> Type = |_s: Type| -> Type { void }
--     fn variadic_init() -> Tmp(S) where S;
--     fn variadic_collect(tmp: *Tmp(S), args: S) -> ... Self where S;
--
--     ^attrs.comptime_phase
--     comptime fn comptime_variadic_collect(args: S) -> Self where S;
-- }
--
-- pub trait ExtendedVariadicCollector {
--     assoc Tmp: for<Ps: Type> Type = |_ps: Type| -> Type { void }
--     fn extended_variadic_init() -> Tmp<Ps> where Ps;
--     fn extended_variadic_collect(tmp: *Tmp<Ps>, properties: Ps) -> &properties Self where Ps;
--
--     ^attrs.comptime_phase
--     comptime fn comptime_extended_variadic_collect(properties: Ps) -> Self where Ps;
-- }
```

在运行时变参调用中，编译器先通过 `variadic_init()` 在调用方初始化临时存储，再把求值后的实参元组 `args: S` 交给 `variadic_collect`。而在编译期调用中——例如 `comptime fn` 接收 `...items: meta.List<Type>` 或构造 `meta.Object` 属性收集器——编译器会自动路由到 `^attrs.comptime_phase` 入口（`comptime_variadic_collect` / `comptime_extended_variadic_collect`），不产生任何运行时过渡开销。

## 核心要点

- Trait 相归属（`impl` 与 `comptime impl`）和函数执行阶段（`fn` 与 `comptime fn`）彼此正交；`comptime impl` 内的方法必须显式写出 `comptime fn` 并使用无指针 `self`。
- 当用户在两个阶段直接调用同名方法（`Eq`/`ComptimeEq`、`Hash`/`ComptimeHash`）时，采用**双轨**设计（`Trait` + `pure comptime trait`）；编译期无限定查找优先匹配 `pure comptime trait`，无需 `comptime_` 前缀。
- 当协议由编译器按阶段自动分派（`ConcatPatternView`、`VariantPatternView`、`VariadicCollector`、`ExtendedVariadicCollector`）时，采用**单 trait 两相**设计（`^attrs.comptime_phase` + `comptime impl`），两相共享同一一致性世界。
- 对可复用的解构逻辑声明自定义 `case` 视图（只读稳定时标注 `^attrs.purity.p3`），即可获得跨分支观测缓存与通配符字段免物化优化。

---

**导航：** [← 23. 属性系统、结构反射与自定义 derive fn](23-attributes-reflection-and-custom-derivers.md) · [教程目录](README.md) · [25. 带上下文类型的阶段化代码构造（CMTT） →](25-typed-code-construction-with-cmtt.md)

**权威参考：** [Trait 的 comptime/runtime 两相](../docs/comptime/the-comptime-phases-of-traits.md) · [语法协议与能力入口](../docs/traits/protocols.md) · [模式匹配](../docs/control-flow/pattern-matching/index.md) · [`library/builtin/protocols/patterns.fl`](../../../library/builtin/protocols/patterns.fl) · [`library/builtin/protocols/ops.fl`](../../../library/builtin/protocols/ops.fl)
