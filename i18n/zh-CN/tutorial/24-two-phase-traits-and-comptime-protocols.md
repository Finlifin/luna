# 24. 两相 Trait、编译期协议与自定义视图

**语言：** [English](../../../tutorial/24-two-phase-traits-and-comptime-protocols.md) · 简体中文

许多类型——例如 `str`、`?T`、`!E T`、整数以及自定义领域结构体——会同时出现在 `runtime` 与 `comptime` 代码中。然而两个阶段的操作规则截然不同：运行时方法接收 `*self` 指针并可以使用运行时内存或效应，而编译期方法没有指针、接收值引用 `self`。

Flurry 通过**普通 `trait`**（`impl` / `derive`）与**独立的 `comptime trait`**（`comptime impl` / `comptime derive`，例如 `Eq` / `ComptimeEq` 与 `ConcatPatternView` / `ComptimeConcatPatternView`）配对处理跨阶段 trait，并在此基础上提供自定义 `case` 模式视图与分阶段变参/属性收集协议。

## Trait 声明形式与函数执行阶段

Flurry 将两项属性严格解耦：

1. **Trait 声明形式（`trait` 与 `comptime trait`）：** 决定实现使用 `impl` / `derive` 还是 `comptime impl` / `comptime derive`，以及在运行时与编译期表达式中的查找优先级。
2. **函数执行阶段（`fn` 与 `comptime fn`）：** 决定单个方法体在运行时执行还是在编译期执行。

| Trait 声明形式 | 查找世界 | 兑现方式 |
|---|---|---|
| `trait Tr` | 运行时优先（编译期作回退） | `impl Tr for T` / `derive Tr for T` |
| `comptime trait CTr` | 仅编译期（编译期第一优先级） | `comptime impl CTr for T` / `comptime derive CTr for T` |

在 `comptime impl` 内部，每个编译期方法都**必须显式声明 `comptime fn` 或 `pure comptime fn`** 并使用无指针的 `self`（不能写 `*self`）。无论是 `comptime trait` 还是 `comptime impl`，都不会悄悄把普通 `fn` 改写成 `comptime fn`。

## 将运行时 `trait` 与独立的 `comptime trait` 配对

每个 trait 拥有唯一的定义身份与独立的实现世界。当某个类型同时参与运行时与编译期代码时，为运行时操作定义普通 `trait`（`*self`），为编译期操作定义独立的 `comptime trait`（无指针 `self`）：

```flurry
trait CodecInfo {
    fn wire_width(*self) -> usize;
}

comptime trait ComptimeCodecInfo {
    pure comptime fn wire_width(self) -> usize;
}

struct FrameHeader {
    tag: u16,
}

impl CodecInfo for FrameHeader {
    fn wire_width(*self) -> usize {
        2usize
    }
}

comptime impl ComptimeCodecInfo for FrameHeader {
    pure comptime fn wire_width(self) -> usize {
        2usize
    }
}

test stage_dispatch_codec {
    let runtime_hdr = FrameHeader { tag: 7u16 }
    const STATIC_W: usize = comptime {
        let hdr = FrameHeader { tag: 7u16 }
        hdr.wire_width()
    }
    let _ = (runtime_hdr.wire_width(), STATIC_W);
}
```

在运行时代码中，`runtime_hdr.wire_width()` 解析到 `CodecInfo.wire_width`；而在 `comptime { ... }` 中，`hdr.wire_width()` 优先检索可见的 `comptime trait` 候选并选中 `ComptimeCodecInfo.wire_width`——无需任何 `comptime_` 方法名前缀。

## 标准双轨 `comptime trait`（`Eq` / `ComptimeEq`）

内置包与 `meta` 包对常用操作均采用这一配对模式，让用户在两个阶段直接调用同名方法：

- `builtin.Eq` / `meta.ComptimeEq`
- `builtin.Hash` / `meta.ComptimeHash`
- `OptionalOps` / `meta.ComptimeOptionalOps`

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
    pure comptime fn eq(self, other: Self) -> bool {
        self.raw == other.raw
    }
}

fn runtime_same(a: TagId, b: TagId) -> bool {
    a.eq(b.ref)
}

comptime fn comptime_same(a: TagId, b: TagId) -> bool {
    -- 在编译期上下文中，无限定方法查找优先考虑 `comptime trait`
    -- （第一优先级），直接选中 `ComptimeEq.eq`，无需任何 `comptime_` 前缀。
    a.eq(b)
}
```

在编译期表达式中进行无限定方法查找时，编译器会先检查可见的 `comptime trait` 候选（第一优先级），再考虑普通 trait（第二优先级）：

- 若恰好只有一个 `comptime trait` 适用，则立即锁定该来源；若后续签名或契约检查失败，编译器直接报告该错误，不回退到普通运行时 trait。
- 若存在多个 `comptime trait` 竞争，查找会报歧义（可用 `value.as(ComptimeEq).eq(other)` 显式消歧）。
- 运行时表达式不会查询 `comptime trait` 的实现。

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

### 分阶段编译器模式协议

内置模式语法对接到 `builtin` 中成对的运行时 `trait` 与 `comptime trait` 协议（参见 [`library/builtin/protocols/patterns.fl`](../../../library/builtin/protocols/patterns.fl)）：

- **`ConcatPatternView` / `ComptimeConcatPatternView`**（`"prefix" ++ rest` / `head ++ ".fl"`）：`impl ConcatPatternView for str` 用 `*self` 驱动运行时拆分，`comptime impl ComptimeConcatPatternView for str` 用值引用 `self` 驱动编译期拆分。
- **`ListPatternView` / `ComptimeListPatternView`**（`[first, second, ...rest]`）：分别提供运行时 `*self` 入口与编译期 `self` 入口。
- **`RangePatternView` / `ComptimeRangePatternView`**（`lo..hi`、`lo..=hi`）：运行时检查 `RangeEnd<Bound>`，编译期检查 `RangeEnd<BoundComptime>`。
- **`VariantPatternView` / `ComptimeVariantPatternView`**（以及标记 trait `unsafe trait StableVariantPatternView`）：让紧凑的数据导向句柄（如 arena 中的 `NodeIndex`）无需采用 AoS `enum` 布局即可直接匹配 `.tag(p0, p1)` 或 `.tag { field: pat }`，由 `assoc View: pure comptime fn(Symbol) -> Type` 按标签计算载荷视图类型。

每个协议都有对应的 `unsafe trait Stable*` 子 trait，用以证明观测具备引用稳定性，从而授权编译器将重复观测合并为单一决策 DAG，并对封闭标签集完成穷尽性证明。

## 变参与属性收集协议

变参调用（`f(a, b, c)`）与扩展属性调用（`f { host: "localhost", port: 8080 }`）同样在 `builtin` 中通过运行时 `trait` 与独立的 `comptime trait` 配对实现：

```flurry
-- 节选自 `library/builtin/protocols/ops.fl`：
-- pub trait VariadicCollector {
--     assoc Tmp: pure comptime fn(Type) -> Type = |_s: Type| -> Type { void }
--     fn variadic_init() -> Tmp(S) where S;
--     fn variadic_collect(tmp: *Tmp(S), args: S) -> ... Self where S;
-- }
--
-- pub comptime trait ComptimeVariadicCollector {
--     comptime fn comptime_variadic_collect(args: S) -> Self where S;
-- }
--
-- pub trait ExtendedVariadicCollector {
--     assoc Tmp: for<Ps: Type> Type = |_ps: Type| -> Type { void }
--     fn extended_variadic_init() -> Tmp<Ps> where Ps;
--     fn extended_variadic_collect(tmp: *Tmp<Ps>, properties: Ps) -> &properties Self where Ps;
-- }
--
-- pub comptime trait ComptimeExtendedVariadicCollector {
--     comptime fn comptime_extended_variadic_collect(properties: Ps) -> Self where Ps;
-- }
```

在运行时变参调用中，编译器先通过 `variadic_init()` 在调用方初始化临时存储，再把求值后的实参元组 `args: S` 交给 `variadic_collect`。而在编译期调用中——例如 `comptime fn` 接收 `...items: meta.List<Type>` 或构造 `meta.Object` 属性收集器——编译器会自动路由到 `ComptimeVariadicCollector` / `ComptimeExtendedVariadicCollector`，不产生任何运行时过渡开销。

## 核心要点

- Trait 声明形式（`trait` + `impl` 与 `comptime trait` + `comptime impl`）和函数执行阶段（`fn` 与 `comptime fn`）彼此正交；`comptime impl` 内的方法必须显式写出 `comptime fn`（或 `pure comptime fn`）并使用无指针 `self`。
- 当类型同时参与运行时与编译期时，将普通运行时 `trait` 与独立的 `comptime trait` 配对（`Eq`/`ComptimeEq`、`Hash`/`ComptimeHash`、`ConcatPatternView`/`ComptimeConcatPatternView`、`VariadicCollector`/`ComptimeVariadicCollector`）；编译期无限定查找优先匹配 `comptime trait`，无需 `comptime_` 方法名前缀。
- 对可复用的解构逻辑声明自定义 `case` 视图（只读稳定时标注 `^attrs.purity.p3`），即可获得跨分支观测缓存与通配符字段免物化优化。

---

**导航：** [← 23. 属性系统、结构反射与自定义 derive fn](23-attributes-reflection-and-custom-derivers.md) · [教程目录](README.md) · [25. 带上下文类型的阶段化代码构造（CMTT） →](25-typed-code-construction-with-cmtt.md)

**权威参考：** [Trait 的 comptime/runtime 两相](../docs/comptime/the-comptime-phases-of-traits.md) · [语法协议与能力入口](../docs/traits/protocols.md) · [模式匹配](../docs/control-flow/pattern-matching/index.md) · [`library/builtin/protocols/patterns.fl`](../../../library/builtin/protocols/patterns.fl) · [`library/builtin/protocols/ops.fl`](../../../library/builtin/protocols/ops.fl)
