# API 设计与模块组织原则

**语言：** [English](../../../../docs/style/api-and-modules.md) · 简体中文

良好的 Flurry API 与模块划分不仅决定库使用者的心智负担与调用人体工学，也直接影响编译器的类型推导稳定性、实现一致性（coherence）边界以及增量编译早停（early cutoff）效果。本文档系统总结参数设计、抽象分离、实现挂载与生态分层的工程原则。

---

## 1. 参数设计：必传类型做位置参数，可推导/可选参数放子句

设计泛型函数、反射查询或元编程 API 时，应当严格按照**调用方是否必须显式书写该参数**来决定它放在普通参数列表还是 `where` / `<...>` 子句中：

- **普通位置 `comptime T: Type` 参数**：如果某个类型参数无法（也无意）从其他运行期实参中推导出来，调用方每次调用都必须显式传入，应将其声明为普通位置参数，而非强行塞进 `<T>` 子句中。位置参数让实参按自然阅读顺序排列，免去尖括号与圆括号交替切换的视觉负担。
- **子句参数（`where` / `<...>`）**：专门留给能够从实参或预期返回类型自动推导的泛型参数、带默认值的可选参数（如 `.A: Type = DefaultAllocator`，注意可选参数 `.id: T = default` 必须始终带默认值；必需隐式参数则声明为 `implicit level: u8`，不可写成 `implicit .level: u8`），以及按名称可选覆盖的策略或配置参数。

```flurry
-- 推荐：`meta.Object.get(self, key: Symbol, comptime T: Type) -> ?T`
let skip = obj.get(.serialization_skip, bool).unwrap_or(false);

-- 避免：每次调用都必须显式传入的类型不应强占子句尖括号
let skip = obj.get<bool>(.serialization_skip).unwrap_or(false);
```

### 具名子句实参优先于“展开再收集”

当调用方已经持有完整的参数列表（例如 `meta.List<Type>` 类型的 `Es`）或仅需覆盖某项可选配置时，优先使用**具名子句实参**直接赋值，不要先用 `...Es` 逐项展开再由目标签名重新收集：

```flurry
-- 推荐：直接按名称传递完整列表与可选开关
typealias Pair = Tuple<.Es = Es>;
let pretty = doc.ref.to_json_string(.pretty = true)!;

-- 避免：已有完整列表 Es 时做无意义的展开再收集
typealias Pair = Tuple<...Es>;
```

### 参数位置决策表

| 参数类别 | 声明位置 | 调用点写法示例 | 设计意图 |
|---|---|---|---|
| 无法从实参推导、每次必传的类型 | 普通位置 `comptime T: Type` | `obj.get(.key, bool)`、`alloc.create(Header)` | 保持线性阅读流，避免冗余尖括号 |
| 可从普通实参推导的泛型类型 | `where T, requires T :- Trait` | `sort(items)` | 调用点完全透明推导 |
| 有合理默认值、偶发覆盖的配置/策略 | `where .opt: T = default` | `to_json_string(.pretty = true)` | 默认零噪声，覆盖自解释 |
| 必须由环境或调用方显式提供的隐式参数 | `where implicit level: u8` | `with_level(.level = 2u8)` | 明确必需性，不伪装成可选参数 |
| 已有完整参数列表直接透传 | 调用点具名参数 `.Es = Es` | `Tuple<.Es = Es>` | 避免无意义的展开与重新收集开销 |

---

## 2. 正交概念分离：不要强行用一个接口硬套正交概念

当两种抽象在**索引方式、类型变换机制、内存所有权或生命周期形态**上本质正交时，应当分别为它们提供专注、自然的一等接口，而不是为了追求表面上“只有一个统一名字”强行揉合成笨重的大一统接口。过度合并必然造成约束膨胀、类型推导脆弱与诊断信息晦涩。

### 典型案例：Struct SoA vs Tuple SoA

在面向数据设计（DOD）的 Struct-of-Arrays（SoA）容器中，面向具名结构体的 SoA 与面向位置元组的 SoA 在三个核心维度上完全正交：

| 维度 | Struct SoA（具名记录） | Tuple SoA（位置元组） |
|---|---|---|
| **列寻址方式** | 按字段名 `Symbol` 投影（如 `.position`、`.velocity`） | 按编译期整型下标寻址（如 `0`、`1`、`2`） |
| **元编程结构** | 依赖具名结构体字段反射（`struct_field_names` / `struct_field_types`） | 依赖 `Tuple<...Es>` 类型列表变换 |
| **调用形态与人体工学** | 语义自解释、可附带字段级属性（对齐、跳过、压缩） | 匿名紧凑、适合通用泛型算法与多值 zip 组合 |

若强行把 Struct SoA 与 Tuple SoA 合并进同一个“既接受 `Symbol` 又接受下标、既支持具名记录又支持异构元组”的超级接口，不仅会让签名布满条件分派约束，还会让两类使用者都无法获得直观的自动补全与清晰报错。

正确的设计模式是：**各自提供清晰独立的类型与高层接口（例如按记录定义 `StructSoa<S>`，按类型列表定义 `TupleSoa<...Es>`），仅在真正共享的底层原语（如行容量管理、列对齐内存块分配、统一切片迭代器协议）上复用公共组件。**

```flurry
-- Struct SoA：按具名字段 Symbol 投影，语义自解释
struct Particle {
    position: f32,
    velocity: f32,
}

fn step_particles(particles: *StructSoa<Particle>, dt: f32) {
    let pos_col = particles.column(.position);
    let vel_col = particles.column(.velocity);
    update_linear(pos_col, vel_col, dt);
}

-- Tuple SoA：按编译期位置下标投影，适合匿名多列泛型组合
fn swap_columns(cols: *TupleSoa<u64, u64>) {
    let left = cols.column_at(0);
    let right = cols.column_at(1);
    swap_slices(left, right);
}
```

### 同理适用于 Comptime / Runtime 双相协议选择

不要为所有 trait 机械套用同一种 comptime/runtime 两相形态，而应严格依据**用户是否会直接调用其方法**做二分选择：

| 协议形态 | 适用判断标准 | 实现机制 | 典型例子 |
|---|---|---|---|
| **双轨 Trait**（runtime `Trait` + `pure comptime trait ComptimeTrait`） | 同一类型同时存在于 runtime 与 comptime，且**用户代码会直接调用同名方法** | 分别提供 runtime trait 与 `pure comptime trait`，方法名保持完全一致（**绝不加 `comptime_` 前缀**），comptime 上下文自动优先解析后者 | `Eq`、`Hash`、`Ord`、`OptionalOps`、`Display` |
| **单 Trait 两相**（`^attrs.comptime_phase`） | **编译器内部协议**，方法由编译器语法糖或协议展开隐式驱动，用户不直接手写调用 | 在同一个 trait 上通过 `^attrs.comptime_phase` 声明 comptime phase 成员，分别用 `impl` 兑现 runtime phase、用 `comptime impl` 兑现 comptime phase，由编译器按求值阶段自动选择 | 模式视图 `ListView` / `RangeView`、变参收集器 `VariadicCollector` |

```flurry
-- 双轨示例：用户会直接调用 eq，方法名保持完全一致（不加 comptime_ 前缀）
pub trait Eq {
    fn eq(*self, other: *Self) -> bool;
}

pub pure comptime trait ComptimeEq {
    pure comptime fn eq(self, other: Self) -> bool;
}

-- 单 trait 两相示例：编译器内部协议使用 ^attrs.comptime_phase 统一承载两相
-- （同一 trait 内 runtime phase 与 comptime phase 成员使用不同名称）
pub trait RangeView {
    assoc Bound: Type;

    fn start(*self) -> Self.as(RangeView).Bound;

    ^attrs.comptime_phase
    pure comptime fn start_comptime(self) -> Self.as(RangeView).Bound;
}
```

---

## 3. 固有方法、Trait 与 `newtype` 视角

### 3.1 默认放在类型的固有 `impl` 中

属于某个类型自身的核心操作一律定义在该类型的固有 `impl` 中，通过类型名（如 `Vec.with_capacity(...)`）或值/指针接收者（如 `vec.push(x)`）直接调用：

- **拒绝带类型名前缀的自由函数堆积**：不要编写 `vec_push(v, x)`、`string_len(s)` 等过程式前缀函数。
- **拒绝无意义的承载 trait**：不要仅为组织单阶段固有方法而发明只有一个实现者的单用途 trait；trait 只用于多态抽象、泛型约束或跨类型协议。

```flurry
-- 推荐：归属 Counter 的固有方法定义在 impl Counter 中
pub struct Counter {
    value: u64,
}

impl Counter {
    pub fn new(initial: u64) -> Counter {
        Counter { value: initial }
    }

    pub fn increment(*self) -> u64 {
        self.value.* = self.value.* + 1u64;
        self.value.*
    }
}

-- 避免：不要堆积带类型前缀的自由函数
-- pub fn counter_increment(c: *Counter) -> u64 { ... }
```

### 3.2 外部类型适配使用 `newtype` + `.as(View)`

当需要为外部包定义的类型实现外部包定义的 trait 时，孤儿规则禁止直接编写跨包孤儿实现。Flurry 的标准解法是定义零运行时开销的本地 `newtype` 包装类型，为其实现目标 trait，调用方在需要该视角时通过 `.as(View)` 显式切入：

```flurry
-- 零开销本地 newtype，开放底层 u64 透明转换并派生 Copy，不改变底层内存表示
pub newtype HexU64 = pub u64;
derive Copy for HexU64;

impl Display for HexU64 {
    fn fmt(*self, out: *W) -> !W.as(ByteWriter).Err void
    where
        W :- ByteWriter,
    {
        write_hex_u64(self.*.as(u64), out)
    }
}

-- 调用方按需显式切入 HexU64 视角（不使用 HexU64(v) 构造）
fn format_addr(addr: u64, out: *W) -> !W.as(ByteWriter).Err void
where
    W :- ByteWriter,
{
    addr.as(HexU64).fmt(out)
}
```

### 3.3 开放 `Symbol` 协议不注册全局默认派生

对于按格式、编解码器或算法通过 `Symbol` 参数化的开放协议（例如 `Serialize<format>`、`Deserialize<format>`、`Compress<codec>`），协议包本身**不**注册 `^attrs.derivation.default`。具体实现包以普通具名导出提供各自的派生策略，由用户在 `derive` 处显式选择具体实现：

```flurry
derive Serialize<.json>.use(json_kit.without_allocation) for User;
```

这种显式选择既消除了多实现包竞争“全局唯一默认派生”的生态冲突，也让生成代码的分配与性能策略在源码处一目了然。

---

## 4. 模块拆分与文件组织

拒绝动辄数千行、将错误枚举、核心数据结构、词法扫描、编解码逻辑与单元测试全部塞在单一文件中的单体 `.fl` 布局。推荐按职责单一原则建立清晰的分层目录结构：

```text
my_pkg/
├── package.fl        -- 声明式包清单（省略隐式内置包，只声明 std 与外部/同级依赖）
├── README.md         -- 职责边界、公开 API 契约与端到端使用示例
└── src/
    ├── lib.fl        -- 包入口 + 干净的 `pub use` 再导出（与子模块名不冲突）
    ├── errors.fl     -- 领域 `*Err` 枚举、`Debug` 与可复用 `.use(...)` 错误适配器
    ├── types.fl      -- 纯值描述符、核心数据结构与内存布局定义
    ├── scanner.fl    -- 词法 / 底层字节扫描内核
    ├── reader.fl     -- 流式读取 / 解码路径
    ├── writer.fl     -- 流式写入 / 编码路径
    └── tests.fl      -- 独立测试模块（或与小型包集成于专用测试文件）
```

### 拆分与可见性准则

1. **`lib.fl` 保持轻薄**：`lib.fl` 仅承担包级文档与公开接口聚合再导出（`pub use`），不承载庞杂的内核算法实现，也不与内部子模块重名导致路径歧义。
2. **职责单一，拒绝“大杂烩”模块**：按数据流与概念边界划分子模块，避免模块间环形依赖，杜绝承载无关杂项的 `utils.fl` / `helpers.fl`。
3. **可见性遵循最小暴露原则**：声明默认包内可见；仅将承诺长期稳定的对外契约标为 `pub`，内部辅助函数、静态查找表（LUT）以及受控的底层 `unsafe` 原语一律保持包私有或文件私有。
4. **声明式包清单精简**：`package.fl` 省略默认自动导入的内置包（`builtin`、`meta`、`build`、`attrs`、`verification`），只显式声明 `std` 及所需的外部或同级依赖。

---

## 5. 用 `impl use` 解耦大型实现并加速增量编译

当一个核心 `struct` 或 `enum` 的固有方法或 trait 实现体量较大（例如序列化、反序列化、格式化、索引查询各有数百行）时，不必把全部实现体堆砌在类型定义文件中。可以将包私有具名实现（`impl:name`、`comptime impl:name`、`derive:name`，不带 `pub`）拆放到独立子模块，再于类型定义体内或所属模块作用域通过 `impl use` 显式挂载为规范实现（完整一致性规则见 [包归属与实现一致性](../traits/coherence.md#具名实现的显式挂载impl-use)）：

```flurry
-- src/codec_impl.fl
impl:json_encode JsonEncode for MyRecord {
    fn encode_json(*self, out: *W) -> ![SerializeErr, W.as(ByteWriter).Err] void
    where
        W :- ByteWriter,
    {
        write_record_fields(self, out)
    }
}

-- src/types.fl
pub struct MyRecord {
    id: u64,
    name: String,

    impl use codec_impl.json_encode;
}
```

### 使用 `impl use` 的三重工程收益

1. **定义文件极简可读**：打开 `types.fl` 一眼即可看清核心数据布局以及该类型对外承诺的规范实现清单，无需在数千行方法体中翻找字段定义。
2. **自动随类型规范导出**：通过 `impl use` 挂载的规范实现随类型本身对下游自动可见，调用方无需知道内部子模块路径或额外导入 `codec_impl`。
3. **增量编译早停友好**：仅修改 `codec_impl.fl` 内被挂载实现的方法体逻辑（而不改变方法签名与类型头）时，不会扰动 `types.fl` 的 Stage 5 头部哈希，下游依赖模块可直接命中缓存、避免级联重编。

```text
修改 src/codec_impl.fl 方法体
        │
        ▼
codec_impl.json_encode 签名哈希未变 ──▶ src/types.fl Stage 5 头部哈希稳定
        │                                          │
        ▼                                          ▼
仅重编 codec_impl 单元                      下游依赖模块增量早停（零重编）
```

---

## 6. 分层生态边界（Tier 1 / Tier 2 / Tier 3）

Flurry 将整个标准与生态包体系清晰划分为三个职责正交的层次，防止编译器特权外溢或协议层被具体实现绑死：

| 生态层级 | 物理位置 | 职责范围 | 严格禁止事项 |
|---|---|---|---|
| **Tier 1（六个内置包）** | `library/{builtin,meta,build,attrs,std,verification}` | 仅承载与编译器直接耦合的语言原语、集中绑定层、元编程设施、官方 `^attrs.*`（`__flurry_*`）、构建脚本接口与核心标准库（`math` 归入 `builtin`） | 不引入重型高层应用框架；不在集中绑定层外散落 `.symbol'builtin` |
| **Tier 2（官方薄协议包）** | `ecosystem/*` | 只定义参数化 trait、双相/双轨 comptime 契约、薄 `effect` 声明、领域 `*Err` 枚举、纯值描述符与域前缀属性（例如 `{ serialization_rename: ... }`） | **严禁占用 `__flurry_*` 命名空间**；**不夹带具体引擎、状态机、查表驱动或隐式全局堆分配** |
| **Tier 3（具体实现包）** | `packages/*` 及社区第三方包 | 提供极致优化的编解码引擎、具名派生策略、SIMD 向量内核、异步运行器与具体效应 handler | **零编译器特权**，与用户业务代码地位完全平等，仅通过公开 API 与 Tier 1/2 交互 |

坚持 Tier 1 / 2 / 3 的清晰分层，确保生态中可以同时存在多套面向不同权衡（零分配流式、SIMD 极限吞吐、最小代码体积）的 Tier 3 实现，而所有库仍可通过 Tier 2 薄协议无缝互操作。

---

## 相关规范

- [包归属与实现一致性](../traits/coherence.md) — 孤儿规则、有序本地身份与 `impl use` 挂载语义
- [代码组织](../code-organization/index.md) — 包清单、模块映射、导入导出与可见性规则
- [Trait 两相](../comptime/the-comptime-phases-of-traits.md) — `^attrs.comptime_phase` 与 `pure comptime trait`
- [派生系统](../traits/derivation.md) — `^attrs.derivation.default` 与具名派生策略 `.use(...)`
- [惯用代码风格](idiomatic-code.md) — 参数调用、错误处理与命名规范
