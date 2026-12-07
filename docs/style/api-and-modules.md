# API 设计与模块组织原则

良好的 Flurry API 与模块划分不仅决定使用者的心智负担，也直接影响编译器的类型推导、实现一致性（coherence）与增量编译早停效果。

---

## 1. 参数设计：必传类型做位置参数，可推导/可选参数放子句

设计泛型或元编程 API 时，按**调用方是否必须显式书写**区分参数位置：

- **普通位置 `comptime T: Type` 参数**：若类型参数无法（也无意）从其他实参推导，调用方每次都必须显式传入，应将其声明为普通位置参数，而非塞进 `<T>` 子句中。
- **子句参数（`where` / `<...>`）**：留给可从上下文或实参自动推导的类型、带默认值的参数（如 `.A: Type = DefaultAllocator`）以及按名称可选覆盖的策略/配置参数。

```flurry
-- 推荐：`meta.Object.get(self, key: Symbol, comptime T: Type) -> ?T`
let skip = obj.get(.serialization_skip, bool).unwrap_or(false);

-- 避免：每次必传的类型不应强占子句尖括号
let skip = obj.get<bool>(.serialization_skip).unwrap_or(false);
```

对于已有完整类型列表或可选配置的调用，优先使用**具名子句实参**（避免无意义的展开再收集）：

```flurry
-- 推荐
typealias Pair = Tuple<.Es = Es>;
let pretty = doc.ref.to_json_string(.pretty = true)!;

-- 避免：已有列表 Es 时不要先展开再收集
typealias Pair = Tuple<...Es>;
```

---

## 2. 正交概念分离：不要强行用一个接口硬套正交概念

当两种抽象在**索引方式、类型变换、内存所有权或生命周期形态**上本质正交时，应分别提供专注、自然的一等接口，而不是为了追求表面“只有一个名字”强行合并成笨重的大一统接口。

### 典型案例：Struct SoA vs Tuple SoA

在面向数据设计（DOD）的 Struct-of-Arrays（SoA）容器中：

| 维度 | Struct SoA（具名记录） | Tuple SoA（位置元组） |
|------|------------------------|-----------------------|
| 列寻址方式 | 按字段名 `Symbol` 投影（如 `.position`、`.velocity`） | 按编译期整型下标寻址（如 `0`、`1`、`2`） |
| 元编程结构 | 依赖具名结构体字段反射（`struct_field_names` / `struct_field_types`） | 依赖 `Tuple<...Es>` 类型列表变换 |
| 调用形态与人体工学 | 语义自解释、可附带字段级属性（对齐/跳过/压缩） | 匿名紧凑、适合通用泛型算法与多值 zip 组合 |

强行把 Struct SoA 与 Tuple SoA 揉进同一个“既接受 Symbol 又接受下标、既支持具名记录又支持元组”的接口，必然导致约束爆炸、诊断晦涩且两边都不顺手。正确的做法是：**各自提供清晰独立的类型/接口（如 `StructSoa<S>` 与 `TupleSoa<...Es>`），仅在真正共享的底层原语（如行容量管理、列对齐分配、迭代器协议）上复用公共组件。**

### 同理适用于 Comptime / Runtime 双相协议选择

不要为所有 trait 机械套用同一种两相形态，按调用方是否直接调用区分：
- **用户会直接调用同名方法**（如 `Eq`、`Hash`、`Ord`、`OptionalOps`、`Display`）：采用双轨 trait（runtime `Trait` + `pure comptime trait ComptimeTrait`），方法名保持完全一致（不加 `comptime_` 前缀），comptime 上下文自动优先选择后者。
- **编译器内部协议，用户不直接调用方法**（如模式视图 `ListView`/`RangeView`、变参收集器 `VariadicCollector`）：优先采用**单 trait 两相**——在同一 trait 上用 `^attrs.comptime_phase` 标注 comptime phase 成员，分别以 `impl` 与 `comptime impl` 兑现。

---

## 3. 固有方法、Trait 与 `newtype` 视角

- **默认放固有 `impl`**：属于某个类型自身的操作一律定义在该类型的固有 `impl` 中，通过类型或接收者调用；不要堆积带类型名前缀的自由函数（如 `vec_push(v, x)`），也不要为纯单阶段固有方法额外发明单用途承载 trait。
- **外部类型适配使用 `newtype` + `.as(View)`**：在不违反孤儿规则的前提下，通过零成本 `newtype` 包装类型提供本地 trait 实现，由调用方以 `.as(View)` 显式切入视角。
- **开放 `Symbol` 协议不注册全局默认派生**：对于按格式/算法参数化的开放协议（如 `Serialize<format>`、`Compress<codec>`），协议包不注册 `^attrs.derivation.default`，由具体实现包导出具名派生策略供用户显式选择：`derive Serialize<.json>.use(json_kit.without_allocation) for User;`。

---

## 4. 模块拆分与文件组织

拒绝动辄数千行、将错误类型/数据结构/解析器/序列化/测试混杂在一起的单体 `.fl` 文件。遵循清晰的分层目录布局：

```text
my_pkg/
├── package.fl        -- 声明式包清单（省略隐式内置包，只声明 std 与外部/同级依赖）
├── README.md         -- 职责边界、公开 API 与使用示例
└── src/
    ├── lib.fl        -- 包入口 + 干净 `pub use` 再导出（与子模块不重名）
    ├── errors.fl     -- 领域 `*Err` 枚举、`Debug` 与可复用 `.use(...)` 错误适配器
    ├── types.fl      -- 纯值描述符、核心数据结构与布局定义
    ├── scanner.fl    -- 词法/底层扫描内核
    ├── reader.fl     -- 流式读取 / 解码路径
    ├── writer.fl     -- 流式写入 / 编码路径
    └── tests.fl      -- 独立测试模块（或与小型包集成于专用测试文件）
```

拆分准则：
- **`lib.fl` 只做聚合导出与包级文档**，不承载庞杂的内核实现。
- **子模块按职责单一划分**，避免环形依赖与“大杂烩 `utils.fl`”。
- **可见性遵循最小暴露**：默认包内可见，仅将稳定对外契约标为 `pub`；内部辅助函数、查找表与低层 `unsafe` 原语保持包私有或文件私有。

---

## 5. 用 `impl use` 解耦大型实现并加速增量编译

当一个核心 `struct`/`enum` 的固有方法或 trait 实现体量较大时，不必把全部 `impl` 堆砌在定义文件里。可将包私有具名实现（`impl:name`、`comptime impl:name`、`derive:name`，不带 `pub`）拆到独立子模块中，再于类型定义体内或所属模块作用域通过 `impl use` 显式挂载为规范实现（详见 [包归属与实现一致性](../traits/coherence.md#具名实现的显式挂载impl-use)）：

```flurry
-- src/codec_impl.fl
impl:json_encode JsonEncode for MyRecord {
    fn encode_json(*self, out: *W) -> ![SerializeErr, W.as(ByteWriter).Err] void
    where
        W :- ByteWriter,
    {
        ...
    }
}

-- src/types.fl
pub struct MyRecord {
    id: u64,
    name: String,

    impl use @codec_impl.json_encode;
}
```

使用 `impl use` 的三重收益：
1. **定义文件极简可读**：打开 `types.fl` 一眼即可看清数据结构及其挂载的规范实现清单。
2. **自动随类型规范导出**：上游挂载的实现对下游完全透明，无需下游额外导入。
3. **增量早停友好**：仅修改 `codec_impl.fl` 内被挂载实现的方法体时，不会扰动 `types.fl` 的 Stage 5 头部哈希，大幅减少下游重编。

---

## 6. 分层生态边界（Tier 1 / Tier 2 / Tier 3）

- **Tier 1（六个内置包）**：仅承载与编译器耦合的语言基础原语、元编程、官方 `^attrs.*`（`__flurry_*`）、构建接口与核心标准库。
- **Tier 2（官方薄协议包，`ecosystem/*`）**：只定义参数化 trait、双相/双轨 comptime 契约、薄 `effect`、领域 `*Err`、纯值描述符与域前缀属性（如 `{ serialization_rename: ... }`，严禁占用 `__flurry_*`）；**不夹带具体引擎、状态机、查表驱动或隐式全局分配**。
- **Tier 3（具体实现包，`packages/*` 及社区包）**：提供极致优化的引擎、具名派生策略、SIMD 内核与效应 handler，零编译器特权，与用户代码地位完全平等。
