# 数据结构

**语言：** [English](../../../../docs/data-structures/index.md) · 简体中文

Flurry 将数据声明、内存布局、类型身份与运行时依赖视为正交且可组合的机制，而不是彼此孤立的特殊语法。从最基础的具名积类型 `struct`、封闭和类型 `enum`、面向 C ABI 共享存储的 `union`，到零开销语义隔离的 `newtype`、静态形状依赖类型以及携带运行时环境身份的容器，每一层都有清晰且统一的语义边界。

数据声明、构造、可见性与底层表示的完整规范分布在类型系统与编译期计算的各专题文档中。

## 章节导航

| 内容 | 规范主题 | 入口 |
|------|----------|------|
| 积类型（Product Type） | 命名字段、默认值、可见性边界和声明顺序初始化 | [struct](../type/user-defined-types/structs.md) |
| 和类型（Sum Type） | 封闭变体、位置/命名载荷、分组变体与模式编码表示 | [enum](../type/user-defined-types/enums.md) |
| 无标签联合（Untagged Union） | 共享存储、非活跃字段访问边界与 C ABI 互操作 | [union](../type/user-defined-types/unions.md) |
| 封装与别名 | 独立类型身份、显式透明表示与透明名称别名 | [newtype / typealias](../type/user-defined-types/newtype-and-typealias.md) |
| 布局与反射 | 编译期结构查询、字段偏移、大小对齐与布局属性 | [反射与布局](../type/reflection-and-layout.md) |
| 静态维度计算 | 编译期形状广播与静态校验的数据结构案例 | [静态形状张量](../comptime/static-shaped-tensors.md) |
| 运行时依赖结构 | `NodeIndex`、共享存储环境与依赖类型身份交付 | [运行时依赖](../type/runtime-dependent-type.md) |

## 基本声明与构造约定

Flurry 中的结构体构造显式给出每个字段的完整 `id: expr` 项，并在类型系统检查下保证所有无默认值的字段按声明次序完成初始化：

```flurry
struct Point {
    x: f64,
    y: f64,
}

enum Geometry {
    origin,
    point(Point),
    segment { start: Point, end: Point },
}

fn make_unit_segment() -> Geometry {
    let origin = Point { x: 0.0, y: 0.0 }
    let tip = Point { x: 1.0, y: 0.0 }
    Geometry.segment { start: origin, end: tip }
}
```

### 关键设计边界

1. **完整字段构造语法**：字段构造项统一写作完整的 `id: expr`（字段名后接冒号与值表达式），清晰区分构造字面量与结构体模式中的字段缩写（如 `let { x, y } = point;`）。
2. **容器不硬编码语言语法**：Flurry 不为数组、切片或动态缓冲区引入专用的内建类型语法（如 `[T; N]` 或 `&[T]`）。类型本身是一等编译期值，可以自由参与编译期计算与依赖类型参数化；因此，定长数组、切片、向量、哈希表与张量等容器均作为普通库类型按各自的类型契约与协议 trait（如 `ListPatternView`、`Iterator`、`Allocator`）定义，不由此处统一规定所有数组或切片 API。
3. **显式表示与封装边界**：
   - `struct` 的底层布局默认由编译器优化重排，需要固定 ABI 或位级紧凑布局时通过 `^attrs.layout.*` 等官方属性显式声明（见[官方属性键集中规范](../comptime/official-attribute-keys.md)）。
   - `newtype Name = Underlying` 的底层表示默认模块内私有，仅在显式写作 `newtype Name = pub Underlying` 时公开透明转换。
   - 分配型容器（如 `Box`、`Vec`、`String`）在标准库中通过运行时依赖类型参数携带分配器身份，默认全局分配器不增加容器本体存储开销，自定义分配器则在类型层面严格隔离。
4. **资源语义正交**：所有用户定义数据结构默认遵循仿射移动语义（`Once`），不会隐式获得按位复制（`Copy`）或深拷贝（`Clone`）能力；结构体的析构按照字段声明逆序自动编排，见 [资源管理总览](../resource-management/index.md)。

## 延伸阅读

- **结构体与匿名记录的模式解构**：见 [模式匹配](../control-flow/pattern-matching/index.md) 与 [观察模式与整体绑定的所有权](../control-flow/pattern-matching/index.md#观察模式与整体绑定的所有权)。
- **定宽编码枚举示例**：见 [定宽枚举表示示例](../type/user-defined-types/fixed-width-enum-example.md)。
- **面向数据布局与 API 组织**：见 [API 设计与模块组织](../style/api-and-modules.md)。
