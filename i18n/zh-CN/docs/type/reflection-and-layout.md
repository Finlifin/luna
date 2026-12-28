# 类型反射与布局

**语言：** [English](../../../../docs/type/reflection-and-layout.md) · 简体中文

## Intro

类型反射允许编译期程序直接观察类型的结构、分类、成员签名以及目标平台上的内存布局，从而在语言内部编写零开销的序列化器、ORM 映射、数据导向（SoA）容器生成器与静态布局校验器。

设计反射系统时，最关键的边界是分清**不同层次的信息依赖**：知道一个结构体声明了哪些字段名称和字段类型（结构观察），与知道每个字段在特定 CPU 架构下的精确字节偏移和填充大小（布局表示观察），属于两个截然不同的层次。因为这两层解耦，Flurry 不要求把所有类型查询打包在一起一次性算完——一个针对结构体字段列表的结构观察完全可以在布局尚未确定之前就合法完成，而字节大小、对齐与字段偏移查询则可以继续等待泛型参数或编译目标配置就绪。

## 语法

反射查询、类型视图与布局配置沿用 Flurry 既有表达式语法，不引入独立的反射专有关键字：

~~~text
application -> expr(argument*)
take_view -> expr'id
configuration -> .id expr
~~~

常见表面入口如下：

| 表面写法 | 语义作用 | 说明 |
|---|---|---|
| `Type.size_of(T)`、`Type.repr_of(T)` | 类型布局与表示查询 | 使用普通编译期函数调用语法 |
| `meta.struct_field_types(T)`、`meta.struct_field_names(T)` | 结构体字段类型与名称列表反射 | 返回 `meta.List<Type>` 或 `meta.List<Symbol>` |
| `value'type` | 读取表达式或值的静态类型视图 | 沿用视图提取语法 `expr'id` |
| `^attrs.layout...` / `.id expr` | 附着布局策略与配置属性 | 属性语法与合并规则见[属性系统](../comptime/attribute.md) |

后文“编译器实现引导”中提到的内部数据结构与图算法名称均属于编译器内部概念，不是面向用户的反射库 API。

## 正式定义

### 反射观察的五个层次

每一种类型反射查询都有严格的前提输入与严格的推论上限。编译器绝不允许把高一层次或正交层次的事实顺带偷渡给低层次查询：

| 观察层次 | 合法所需的最小信息 | **不能**顺带推出的信息 |
|---|---|---|
| **类型分类**（如是否元组、是否结构体） | 对应的分类描述（可来自具体类型、精化或模式） | 具体元素个数、具体字段名或字段类型 |
| **结构成员**（字段、变体、方法签名） | 合法且足够的结构信息（如已应用的结构体定义） | 字段的模块可见性、实际读写权限或 `Copy` 能力 |
| **表示与布局**（大小、对齐、偏移） | 合法的运行时宇宙归属、具体布局参数与目标平台配置 | 行为 trait 实现，或“任意位串都代表合法值” |
| **参数化定义的信息** | 定义对象本身允许的静态元信息观察 | 不能直接把所有面向“已应用类型”的查询（如 `size_of`）套用到未应用定义上 |
| **已应用类型的信息** | 该具体实例允许的结构观察与目标表示 | 不能据此逆推出普通纯类型工厂的全部原始输入实参 |

需要特别强调的是：**尚未应用的参数化定义（例如泛型 `struct Pair where T` 本身）不会自动成为一个已应用的 `Type` 值**。程序可以观察参数化定义自身的元数据（如形参列表或定义级属性），但这绝不意味着可以在未提供实参的情况下直接查询该定义的运行时字节大小或字段偏移。

### 交付稳定性与事务性类型构造

在支持编译期构造新类型的系统中，如果允许代码一边修改某个结构体的字段，一边让其他编译期查询依赖该结构体，就会产生严重的求值次序脆弱性与缓存污染。Flurry 因此确立以下两条铁律：

1. **交付后不可变（Immutability After Delivery）**：一个类型一旦完成构造并交付给类型系统，其字段集合、枚举变体以及所有影响表示的属性即永久稳定不可变。任何结构上的增删修改都必须产出另一个拥有新身份的结果类型，**严禁**原地修改已经被其他程序片段依赖的既有类型。
2. **类型构造的事务性发布（Transactional Build）**：通过类型构造器（builder）动态构建新类型时，`build` 阶段具有原子发布语义——构造成功时一次性交付完整且经过验证的不可变类型；构造失败时绝不向外暴露可被后续查询依赖的“半成品类型”。同时注意，这里的事务性边界严格限定于类型构造产物的发布，**不承诺**回滚构造期间执行的任意编译期副作用，也不将任意全局 `impl` 注册强行包装成一个全局数据库事务。

### 指针大小、非法递归环与 `is_not_sized` 的区分

计算运行时布局时，必须清晰区分以下四种情形，切勿混为一谈：

| 情形 | 语义含义 | 编译器处理方式 |
|---|---|---|
| **指针本体布局**（如 `*Link`、`?*Link`） | 指针位宽固定与目标平台的 `usize` 相同 | 计算指针本体大小与对齐时**不沿指针展开** pointee 的完整布局，支持合法的自引用链表与树结构 |
| **按值无限递归环**（如 `struct Bad { next: Bad }`） | 直接或间接按值包含自身，无法形成任何有限字节表示 | 属于**非法布局错误**，静态拒绝 |
| **大小固定但参数未知**（如开放泛型中的 `T`） | 类型在具体化后可能是固定大小，只是当前实参尚未代入 | 保留为符号化/待决布局依赖，等待实例化后确定 |
| **值相关大小（`is_not_sized`）** | 类型的运行时大小本质上依赖运行时值（动态大小类型） | 由 `is_not_sized` 准确刻画；`is_not_sized` 描述的是值相关大小属性，**绝不**用来表示“编译器此刻还没算出大小”或“该类型是 comptime-only” |

此外，对 comptime-only 类型（如 `Type`、`meta.List<Type>`）执行面向运行时的布局查询属于宇宙前提不成立，应直接报错，而不应误报为 `is_not_sized`。

## 常见示例

### 编译期布局查询与常量物化

类型大小查询可以直接作为编译期常量参与静默验证（`assumes`），最终在运行时仅消费已确定的常量数值：

~~~flurry
struct SamplePair {
    first: u32,
    second: u32,
}

const PAIR_SIZE = Type.size_of(SamplePair);
const POINTER_SIZE = Type.size_of(*SamplePair);
const WORD_SIZE = Type.size_of(usize);

comptime {
    assumes POINTER_SIZE == WORD_SIZE;
}

test {
    let pair = SamplePair { first: 12, second: 18 }
    println("values: {}, {}", pair.first, pair.second);
    println("pair size: {}", PAIR_SIZE);
    println("pointer size: {}", POINTER_SIZE);
}
~~~

运行输出数值 `12`、`18`，以及当前编译目标平台下的 `PAIR_SIZE` 与 `POINTER_SIZE`。验证 `POINTER_SIZE == WORD_SIZE` 无需构造任何运行时指针实例，也不依赖假设结构体字段按源码声明顺序紧邻排列。

### 借助 `quote` 参数封装仅观察类型的反射辅助函数

程序员可以编写接收 `quote` 参数的编译期函数，只观察传入表达式的静态类型，而不读取其运行时内容：

~~~flurry
pure comptime fn storage_bytes(quote value: Any) -> usize {
    Type.size_of(value'type)
}

fn describe_storage(value: u32) {
    const VALUE_SIZE = storage_bytes(value);
    println("value: {}, size: {}", value, VALUE_SIZE);
}

test {
    describe_storage(27);
}
~~~

`VALUE_SIZE` 仅依赖形参 `value` 的静态类型 `u32` 与目标平台配置，在编译期即固化为常量；运行时数值 `27` 仅用于最终的打印输出。

### 合法指针递归 vs 非法按值递归环

指针边切断了按值布局依赖，因此递归结构体中的 `?*Link` 拥有完全确定的布局：

~~~flurry
struct Link {
    value: u32,
    next: ?*Link,
}

const LINK_POINTER_SIZE = Type.size_of(*Link);

comptime {
    assumes LINK_POINTER_SIZE == Type.size_of(usize);
}
~~~

相反，下面的结构体按值直接包含自身，构成无限大小环，属于有意展示的非法布局拒绝例：

~~~flurry
-- 拒绝例：直接按值递归导致无限布局环。
struct InvalidLink {
    next: InvalidLink,
}

const INVALID_SIZE = Type.size_of(InvalidLink); -- 编译错误：非法按值递归布局环
~~~

这既不是“编译器尚未算出大小”，也不是合法的值相关动态大小（`is_not_sized`），而是必须在布局环检查阶段明确拒绝的错误。

## 当前源码结构体反射入口

Flurry 标准 `meta` 包提供两个直接可用的源码级结构体反射函数：

- `meta.struct_field_types(T)` -> 返回 `meta.List<Type>`
- `meta.struct_field_names(T)` -> 返回 `meta.List<Symbol>`

二者均为普通 `comptime` 函数，遵循以下精确契约：

| 契约维度 | 明确规则 |
|---|---|
| **输入要求** | 必须是已应用、且具备合法结构信息的结构体类型；实参表达式按普通调用规则求值恰好一次 |
| **返回顺序与空结构体** | 返回列表严格按字段在结构体声明中的先后顺序排列；合法的空结构体返回空列表 `[]` |
| **泛型替换与范式保留** | 泛型结构体字段使用该次类型应用的实参完成替换；字段类型保留其 normal-form 头，**不展开**普通类型工厂 |
| **失败语义** | 非法类型、未知结构、未满足的形成条件或求值预算耗尽均构成明确的 **invocation 失败**，**严禁**用返回空列表来掩盖错误 |
| **权限与层次边界** | 查询**不计算**内存布局（因此不会因布局未就绪而失败），也**不授予**字段读写访问权、`Copy` 能力或绕过模块可见性的权限 |
| **阶段边界** | 两个反射函数均属于 comptime-only，**不能**在 runtime 执行；在 comptime 构造 quoted code 也不会使生成代码中的反射调用自动在 runtime 合法 |

### 结构体反射完整示例

```flurry
struct Pair where T {
    first: T,
    ready: bool,
}

comptime fn FirstFieldType() -> Type {
    meta.struct_field_types(Pair<u32>)[0]
}

typealias First = FirstFieldType();

fn example() -> First {
    42
}

comptime fn check_names() -> bool {
    let names = meta.struct_field_names(Pair<u32>);
    names.len() == 2 and names[0] == .first and names[1] == .ready
}
```

上例中，`meta.struct_field_types(Pair<u32>)` 在实参替换后返回 `[u32, bool]`，索引 `0` 取出 `u32` 并通过 `typealias First` 供运行时函数 `example` 返回；`meta.struct_field_names(Pair<u32>)` 返回 `[.first, .ready]`。

### 当前架构边界说明

上述两个入口提供源码可用的只读结构观察能力。以下更高级的元编程与类型构造设施属于独立推进的实现工作，不应将只读的字段列表本身误视为已经生成的新类型：

- 定义 builder 的完整事务性发布协议；
- 活跃 comptime invocation 在新发布声明世界中无缝继续执行的语义衔接；
- 覆盖枚举变体、属性与方法签名的完整定义描述接口。

### 反射与布局的更多典型场景与拒绝边界

#### 1. 合法空结构体 vs 非法反射输入

合法的空结构体调用 `meta.struct_field_types` 与 `meta.struct_field_names` 均返回空列表，而对非结构体类型（如 `u32` 或尚未应用的泛型定义名）发起查询则是明确的 invocation 失败：

```flurry
struct EmptyMarker {}

comptime fn empty_struct_checks() -> bool {
    let types = meta.struct_field_types(EmptyMarker);
    let names = meta.struct_field_names(EmptyMarker);
    types.len() == 0 and names.len() == 0
}
```

```flurry
-- 拒绝例 A：u32 不是结构体，meta.struct_field_types(u32) 必须作为 invocation 失败拒绝，
-- 绝不能用返回空列表掩盖错误。
comptime fn bad_primitive_fields() -> usize {
    meta.struct_field_types(u32).len()
}

-- 拒绝例 B：反射函数属于 comptime-only，不能在 runtime 函数中直接调用。
fn bad_runtime_reflection() -> usize {
    meta.struct_field_types(EmptyMarker).len()
}
```

#### 2. 结构观察不触发目标布局计算，且保留字段的 normal-form 头

当结构体字段本身是保留范式头类型（如 `Identity<u32>` 或 `Array<u32, 4>`）时，`meta.struct_field_types` 返回列表中的对应元素严格保留其 normal-form 头，不展开头函数体；同时即使包含指向不完整或递归类型的指针字段，结构查询也完全无需触发目标布局计算：

```flurry
pure comptime fn Identity<T: Type> -> Type {
    T
}

struct NodeWithHead {
    key: Identity<u32>,
    next: ?*NodeWithHead,
}

comptime fn check_head_preserved() -> bool {
    let field_types = meta.struct_field_types(NodeWithHead);
    field_types[0] == Identity<u32> and field_types[0] != u32
}
```

#### 3. 间接按值递归环同样被布局环检测拒绝

按值递归不仅包括直接自包含（`InvalidLink`），同样包括跨多个结构体的相互按值包含：

```flurry
-- 拒绝例：Alpha -> Beta -> Alpha 构成间接按值递归布局环。
struct Alpha {
    beta: Beta,
}

struct Beta {
    alpha: Alpha,
}

const BAD_CYCLE_SIZE = Type.size_of(Alpha); -- 编译错误：按值布局依赖形成不可终止环
```

如果把其中任意一条边改为指针（例如 `alpha: ?*Alpha`），按值依赖环即被切断，两个结构体都能获得有限且确定的目标布局。

#### 4. 四类大小/布局状态诊断对照

实现反射与布局查询时，必须严格区分以下四类不同状态，避免将不同原因的失败混为一谈：

| 查询情形 | 示例 | 正确分类 | 严禁的错误归类 |
|---|---|---|---|
| **固定已知大小** | `Type.size_of(SamplePair)` | 编译期常量 `usize` | 无需延后至运行时 |
| **固定但参数未决** | 泛型体内 `Type.size_of(T)`（`where T`） | 待实例化符号布局依赖 | **不是** `is_not_sized`，也不是非法布局 |
| **值相关动态大小** | 动态长度切片本体等 DST | `is_not_sized`（需合法运行时长度/元数据） | 不能归为“编译器尚未算出” |
| **comptime-only 或按值环** | `Type.size_of(Type)` / `Type.size_of(InvalidLink)` | 宇宙前提不成立 / 非法按值递归布局错误 | **绝不能**报告为 `is_not_sized` |

#### 5. 结构查询图与表示查询图的解耦示意

```text
                  +------------------------------+
                  |      Semantic Type Pool      |
                  |  (统一名义身份与不可变发布)    |
                  +--------------+---------------+
                                 |
              +------------------+------------------+
              |                                     |
              v                                     v
  +-----------------------+             +-----------------------+
  |   Structure Query     |             |    Layout / Repr      |
  |        Graph          |             |     Query Graph       |
  +-----------------------+             +-----------------------+
  | - 分类谓词             |             | - 目标配置 (Target)    |
  | - 字段名 / 字段类型列表 |             | - 按值边 (Struct/Enum) |
  | - 变体与方法签名       |             | - 指针边不展开 pointee |
  | - 不依赖目标字节对齐    |             | - O(V+E) 按值环检测    |
  +-----------------------+             +-----------------------+
```

借助这张双图解耦架构，编译器能够在不提前锁定目标平台 ABI 的情况下安全执行纯结构元编程（如生成字段列表或派生协议骨架），同时将目标敏感的偏移、对齐与填充计算精确限制在需要 `LayoutPlan` 的查询中。

## 与 Rust / Zig / C / C++ 的关键差异

| 语言机制 | 对应能力 | 与 Flurry 类型反射与布局的关键差异 |
|---|---|---|
| Rust 布局规则（默认 repr 与 `#[repr(C)]`） | 明确区分未承诺字段顺序的默认布局与显式 ABI 布局 | 与 Flurry 理念一致：普通 `struct` 不承诺按声明顺序连续排布，需要跨语言 ABI 或精确位布局时须使用显式布局属性；Flurry 进一步提供一等编译期结构反射。[Rust 布局](https://doc.rust-lang.org/reference/type-layout.html) |
| C++ `sizeof` 与 `<type_traits>` | 编译期查询类型性质与字节大小 | C++ 传统类型性质库缺乏原生结构体字段列表枚举反射；Flurry 将结构观察与布局查询作为统一的一等 comptime 函数按层次解耦。[C++ 类型性质](https://eel.is/c++draft/meta.unary.prop) |
| Zig `@typeInfo` 与 `@sizeOf` | 编译期反射结构字段并查询布局 | Zig 的反射入口最为接近；Flurry 显式将**结构查询图**与**布局表示查询图**分离，并对类型构造器引入事务性发布边界 |
| C `sizeof` / `offsetof` | 依赖固定声明顺序的静态布局查询 | 切忌从 C 背景错误推定 Flurry 普通 `struct` 默认按声明顺序无重排布局 |

## 运行时实现设计引导

布局计算服务交付给代码生成器的结果（`LayoutPlan`）至少应包含四项内容：

1. **尺寸与对齐取得方式**：对固定大小类型，直接物化为目标平台编译期常量；对值相关动态大小类型，生成依赖合法运行时输入的计算路径（绝不偷读编译期不可见的内存）。
2. **物理字段位置与填充策略**：每个字段的精确字节偏移（或 `packed.bit` 下的位偏移与位宽）以及变体判别标签位置。
3. **合法编码与 Niche 约束**：记录哪些位模式代表合法值（例如枚举有效判别值、非空指针 niche），供可选类型优化与安全校验消费。
4. **必要环境关联**：明确本体布局与外部依赖环境（见[运行时依赖类型](runtime-dependent-type.md)）的分界，不把外层共享环境错误塞入本体字节数中。

此外，类型构造失败绝不允许让后续代码看到任何部分字段布局；后端完成字段重排或 niche 优化后，必须重新核验对象对齐、指针投影偏移与跨函数调用约定所依赖的全部不变量。

## 编译器实现引导

建议在编译器查询引擎内部维护两张可共享类型身份、但彼此独立记录依赖边的图：**结构查询图（Structure Query Graph）**与**表示查询图（Layout / Representation Query Graph）**。

处理反射与布局查询的六步流水线如下：

1. **按需路由查询层次**：类型分类与结构体字段列表查询仅访问结构查询图，不触发目标布局计算，避免虚假的布局循环或不必要的目标依赖。
2. **部分观察前提先行校验**：在执行任何面向特定分类的反射函数（如 `meta.struct_field_types`）之前，先验证输入是已应用且合法的目标分类；前提不成立立即以 invocation 失败中止。
3. **仅沿按值边构造布局依赖**：在表示查询图中，结构体字段与枚举载荷建立按值依赖边；指针类型 `*T`、`?*T` 与函数指针仅依赖目标指针宽度，**绝不**向 pointee 展开按值布局边。
4. **环检测与符号大小保留**：在按值布局图上运行图环检测算法（时间复杂度 `O(V + E)`，具体类型工厂执行与编译期算术开销另计）：发现按值环立即诊断非法布局；遇到开放泛型参数时保留合法的符号布局表达式，待实例化后求值。
5. **私有构造态验证**：类型 builder 在私有、对外部查询不可见的构造上下文中收集字段、变体与布局属性，并执行完整性与冲突检查。
6. **原子发布不可变结果**：全部校验通过后，将不可变类型项原子发布到全局语义池中，此后才允许其他查询与缓存依赖该类型。

在实现事务边界时，必须严格区分**尚未发布的构造句柄（Builder Handle）**与**已发布的只读类型结果（Published Type）**，绝不能通过缓存键命中绕过事务隔离而读取到构造中途的脏状态。

### 反射与布局查询的增量缓存键规范

在增量编译引擎（FCU / Query Engine）中，两张查询图应采用不同粒度的缓存键，避免因无关改动触发全量布局重算：

| 查询类型 | 最小缓存键分量 | 绝不能混入缓存键的噪声 |
|---|---|---|
| `meta.struct_field_names(T)` | 规范结构体声明身份（及可见结构版本） | 目标平台三元组、字段偏移、对齐属性、函数体代码 |
| `meta.struct_field_types(T)` | 规范结构体声明身份 + 规范类型/值实参替换表 | 目标平台字节序、指针宽度、优化等级 |
| `Type.size_of(T)` / `Type.repr_of(T)` | 规范具体类型实例 + 布局影响属性 + 目标平台 ABI 配置 | 单次进程内存地址、AST 节点序号、未影响布局的文档属性 |

### 典型验收测试清单

反射与布局子系统的回归与集成测试应独立覆盖以下七类边界：

1. 普通结构体与泛型实例化结构体按声明顺序返回字段名与字段类型；
2. 合法空结构体返回空列表，而非结构体/未应用泛型定义触发明确的 invocation 失败；
3. 结构体字段中的 normal-form 头（如 `Identity<u32>`、`Tuple<u32, bool>`）在反射列表中保持不透明；
4. 指针自引用与互递归结构体合法求出 `*T` 大小等于 `usize`，不沿指针展开 pointee；
5. 直接与间接按值递归结构体精确诊断为非法布局环，而非 `is_not_sized`；
6. 对 `Type` 等 comptime-only 类型查询运行时大小诊断为宇宙前提不成立；
7. 在 runtime 函数或 quoted runtime 代码中调用 `meta.struct_field_types` 被阶段检查拒绝。

进一步阅读见 [类型身份](./type-identity.md)、[自引用与递归类型](./self-reference.md) 与 [编译期计算总览](../comptime/index.md)。
