# Type ID（不稳定）

**语言：** [English](../../../../docs/type/type_id.md) · 简体中文

> **状态：不稳定（Unstable）**
> 本文档描述正在设计中的 ABI 级 `type_id` 机制，它是后续建立 Flurry ABI 稳定性的前提之一。文档中涉及的哈希算法原语、规范序列化字节格式、属性继承声明协议、`__flurry_stable_since` 校验细节、运行时反射入口及 `!E T` 哨兵编码等均**尚未冻结，也尚未在编译器中接通**；在正式宣布稳定之前，任何跨版本细节都可能随实现推进调整。

## Intro

`type_id` 是跨越**编译会话、包边界与包版本**的 **128 位 `Type` 哈希身份**，属于 **ABI 级概念**。在单一编译会话内部，编译器拥有所有声明的完整语义图，可以直接依靠名义声明身份与语义项完成全部类型检查；然而，当两个独立编译的二进制产物、动态加载单元或跨版本库接口需要在运行时或二进制边界上共同识别同一个具体类型时（例如错误限定类型 `!E T` 的错误分支判别标签、跨包动态错误传播，以及未来稳定的二进制接口），仅凭单次编译会话内的局部声明编号无法完成跨版本对齐。此时，需要由一个确定性的 128 位 Merkle 摘要来承载该类型的完整身份与内存布局承诺。

必须严格区分 `type_id` 与编译期语义类型身份（见[类型身份与类型关系](type-identity.md)）所服务的层次：

| 对比维度 | 编译期语义类型身份 | ABI 级 `type_id`（不稳定） |
|---|---|---|
| **作用阶段** | 编译期 elaboration、类型检查、PTC 求解与实例化 | 跨编译会话、跨包与跨版本的运行时/ABI 边界 |
| **承载对象** | 含抽象参数、未决元变量、符号依赖与完整结构的语义类型项 | 已完成具体化、具备确定目标布局的可交付具体类型 |
| **相等依据** | 名义声明身份、语义域参数等式、构造子规律与 PTC 证明 | 128 位确定性 Merkle 摘要字节比对 |
| **是否可互相替代** | **绝不**用 128 位哈希值替代编译期语义类型相等证明 | **绝不**用单次编译会话的内部 `DefId`/`HirId` 替代跨版本 `type_id` |

## 语法

`type_id` 本身不新增任何表面类型运算符。开发者控制类型的跨版本锚定时，通过标准库属性包装函数 `attrs.stable_since("...")`（由 `attrs` 与 `attrs.prelude` 导出，构造 `{ __flurry_stable_since: version }` 元数据对象，详见[属性系统](../comptime/attribute.md)）附着在类型声明或 normal-form 类型构造器定义前：

```text
attribute -> ^expr
configuration -> .id expr
```

推荐在声明前使用标准属性包装器，例如：

```flurry
^attrs.stable_since("1.0.0")
pub struct Example { ... }
```

后文出现的带版本路径记号，例如：

```text
std@"1.0.0".collections.Vec<u32, .A = DefaultAllocator, .allocator = DefaultAllocator.default>
```

仅用于描述编译器计算 `type_id` 时在内部构造的**规范化哈希输入表示**，而非要求或允许用户在 Flurry 源码中直接书写 `@"1.0.0"` 这类带版本路径语法。

## 正式定义

### 128 位 ABI 身份与前置条件

对目标平台下每一个可交付 ABI 表示的具体类型，`type_id` 确定性地将其映射为一个 **128 位非零整数哈希值**。该映射必须满足两项强制前置条件：

1. **跨会话与跨编译单元确定性**：摘要结果只能依赖规范类型身份、规范包路径与有效版本号、目标平台 ABI 布局以及传递符号依赖；**严禁**依赖单次编译进程内的 `HirId`、`OwnerId`、`DefId`、内存指针地址、哈希表遍历顺序、符号枚举次序或文件系统扫描顺序。在任意两台机器上以相同目标配置独立编译同一规范版本下的同一类型，必须产出逐位一致的 128 位 `type_id`。
2. **具体化前置条件**：只有完成了类型实例化、具备明确声明来源且在当前目标平台下拥有确定布局的具体类型（包括已填入有效全局命名环境身份的类型实例）才拥有定义良好的跨会话 `type_id`。尚未实例化的开放泛型形参、未决的推断元变量，或无运行时表示的 comptime-only 类型（如 `Type`、`meta.List<Type>`），均不拥有跨版本 ABI `type_id`。

### Merkle 树哈希输入（三类必需信息）

`type_id` 按照 **Merkle 树**结构自底向上递归计算。为了同时保证“不同语义类型不碰撞”与“不兼容的内存布局变更立即破坏兼容性”，以下三类信息**必须全部**进入类型自身的 Merkle 哈希输入：

| 输入分量 | 必须纳入的具体内容 | 核心安全作用 |
|---|---|---|
| **完整规范路径与有效版本**（Full Path） | 发布包名、有效语义版本（默认取当前包版本；若标有 `__flurry_stable_since` 则取其指定版本）、规范模块路径、声明名称，以及全部规范化实参（类型实参、comptime 值实参、可规范命名的全局提升运行时依赖来源路径） | 严格区分不同包、版本归属、名义声明与参数化实例 |
| **目标 ABI 布局**（Layout of Type） | 目标平台下的总字节尺寸、对齐要求、表示策略（默认、`packed.byte`、`packed.bit`（含逻辑位宽 `W` 与字段位偏移）、`C`、定宽枚举位宽、Tagged Union 标签/载荷格式、指针/BitVec 宽度）、全部物理字段偏移、变体判别值及载荷布局 | 确保底层内存布局发生任意细微变化时 `type_id` 自动改变，彻底杜绝布局错位 |
| **全部符号依赖**（Every Symbol Dependency） | 所有字段类型、枚举变体载荷类型、基元或包装底层类型、类型/值实参、normal-form 头以及关联约束符号的递归 `type_id` / 规范身份 | 构造完整 Merkle 树，使任意深层内部依赖的语义或布局改动沿树向上传递 |

围绕上述三类输入，还须严格遵守以下四条补充规则：

- **典型规范化路径构成**：以 `std@"1.0.0".collections.Vec<u32, .A = DefaultAllocator, .allocator = DefaultAllocator.default>` 为例，其哈希输入同时编码了发布包 `std` 的有效版本 `"1.0.0"`、规范模块路径 `collections.Vec`、类型实参 `u32`、命名类型实参 `.A = DefaultAllocator` 以及规范全局环境实参 `.allocator = DefaultAllocator.default`，并与当前编译目标下 `Vec` 的真实 `Layout` 及全部子依赖的 Merkle 子树共同参与 128 位摘要计算。
- **`typealias` 与 `newtype` 的分界**：`typealias` 在语义和 ABI 两个层面均完全透明，计算 `type_id` 时直接消解至目标类型（别名与目标共享同一个 `type_id`）；`newtype` 则保留自身的完整规范路径与声明身份作为独立 Merkle 节点，同时将底层类型的 `type_id` 与布局作为子依赖纳入，因而产生与底层类型截然不同的独立 `type_id`。
- **运行时依赖参数的全局与局部边界**：具备全局规范模块路径的提升（`lift`）来源（例如 `DefaultAllocator.default`）拥有跨会话稳定身份，可直接编码进跨包、跨会话稳定的 `type_id`；而局限于某次调用栈帧、局部堆对象或局部引用的运行时依赖对象仅在当前作用范围内按绑定身份区分（见[运行时依赖类型](runtime-dependent-type.md)），绝不自动获得跨编译会话的静态路径身份。
- **递归类型的确定性终止**：对于通过指针自引用或相互递归的名义类型（例如 `struct Node { value: u32, next: ?*Node }`），哈希遍历维护一个固定的先序访问栈：当沿指针边遇到已在访问栈中的祖先类型时，不无限展开 pointee 本体（遵循“指针布局不沿 pointee 无限展开本体”的原则），而是将该环回边确定性地编码为**规范环回深度 / 回指索引**。这既保证了任意合法递归类型都在有限步内终止，又完整保留了递归图的拓扑结构差异。

### `attrs.stable_since` 与 `__flurry_stable_since: str` 属性（不稳定）

`attrs.stable_since(version: str) -> Object` 将底层属性键 `__flurry_stable_since: str` 封装为标准属性入口（`__flurry_stable_since` 仍是属性 Object 的内部键名；具体参数格式与语义版本合法性校验仍在演进中）。其核心作用是让向后兼容的包升级能够在不破坏已有 ABI 身份的前提下演进版本号：

- 若 `Vec` 声明前标注了 `^attrs.stable_since("1.0.0")`，即便后续在 `std` 的 `"1.2.0"` 版本中编译，其进入 `type_id` 计算的规范路径前缀仍锚定为 `std@"1.0.0".collections.Vec`，而不再取包的当前版本 `"1.2.0"`。
- **四元联合稳定契约（安全兜底）**：标注 `^attrs.stable_since` **绝不意味着**强制冻结错误的旧摘要，更不是绕过布局检查的“信任覆盖开关”。新旧两个版本中的同一类型取得相同的 `type_id`，**当且仅当**以下四项条件同时满足：
  1. `__flurry_stable_since` 指定的有效版本字符串未改变；
  2. 规范包名、原声明的规范模块路径与类型声明名未改变（通过其他模块重导出别名不改变原声明的规范路径）；
  3. 该具体实例在目标平台下的 ABI 布局（尺寸、对齐、字段偏移、判别值与标签/载荷编码）完全未改变；
  4. 该类型的全部符号依赖（包括所有字段类型、变体载荷及类型实参的 `type_id`）完全未改变。
- 若 `"1.2.0"` 中即便保留了 `^attrs.stable_since("1.0.0")`，却意外增删了字段、调整了对齐策略或修改了某个深层依赖类型的表示，导致 `Layout` 或依赖子树发生变化，Merkle 树会**立即自动产出全新的 128 位 `type_id`**，从而在 ABI 边界可靠地拒绝将不兼容表示误当作同一类型解释。

### Normal-Form 定义到类型实例的属性自动传递（不稳定）

附着在 **normal-form 定义**（例如参数化 `struct`、`enum`、`newtype`，或带 `pure comptime fn<...> -> Type` 签名的 normal-form 类型构造器）上的 `attrs.stable_since`（即 `__flurry_stable_since`）属性，**会自动传递到由它构造出的具体类型实例上**。

例如，当 `^attrs.stable_since("1.0.0")` 标注在 `Vec` 定义上时，`Vec<u32, ...>`、`Vec<u64, ...>` 等所有由 `Vec` 构造的具体实例都会自动继承 `"1.0.0"` 这一稳定版本锚点，而无需开发者在每一处类型实例化或别名处重复标注。

需要特别强调其架构通用性：**并非只有 `__flurry_stable_since` 需要这种传递能力**——标准库与编译器中的大量属性（如布局策略提示、ABI 约定、诊断元数据与导出标记等）都需要“从 normal-form 定义自动传递到其构造实例”的行为。因此，编译器**绝不能**将 `__flurry_stable_since` 写成孤立特判，而应当在通用属性系统中建立统一的定义-到-实例传播机制，并与[属性系统](../comptime/attribute.md)既有的由内向外合并优先级保持一致（实例处的局部显式覆写优先于定义级继承属性）。

### 与错误限定类型 `!E T` ABI 的关系（不稳定）

在错误限定类型 `!E T`（参见[错误限定类型](qualified-types/error-type.md)与[错误处理](../algebraic-effect-and-delimited-continuation/error-handling.md)）的 ABI 规范设计中，判别标签严格区分成功分支与错误分支：

- **成功分支固定使用零标签（`0`）**：无论错误载荷类型是否恰好与成功载荷类型相同，成功分支的判别标签恒为 `0`。
- **错误分支始终使用非零标签**：具体标签身份取决于完整的错误类型及其环境，按来源作用域分为两类：

| 错误类型来源 | 判别标签机制 | 排序与重映射规则 | 能否跨包作为稳定 `type_id` 导出 |
|---|---|---|---|
| **闭合类型与全局可规范命名来源**（如 `IoErr`、`AllocErr` 或绑定到 `DefaultAllocator.default` 的错误） | 使用跨会话的 128 位非零 Merkle `type_id` | 计算整个 `!E T` 类型的标识时，按各错误类型的完整子摘要规范排序，不依赖会话内声明编号或错误行的源码书写顺序；成功载荷 `T` 另行参与摘要 | **可以** |
| **捕获局部对象的运行时依赖错误**（如 `ArenaErr<a.ref>`） | 仅在相关调用范围内有效的局部判别值（保留完整类型结构与规范化绑定身份；两条路径当前地址或内容相同不足以共享标签） | 内部封闭行也可以使用非零位置编号，但在行扩展、重排和向上转发时必须按完整身份确定性地重映射判别值 | **不可以** |

由此引出一条严格的跨包稳定性边界：局部判别值**绝不能**作为稳定 `type_id` 导出；任何声明了跨包稳定 ABI 或标注了 `^attrs.stable_since` 的公开类型，均不得隐式捕获调用者的局部运行时对象。如果接口确实需要表达对调用方局部环境的依赖，必须通过显式的 `quote` 形参抽象该环境，并在调用边界上明确交付绑定及其判别映射关系。

## 常见示例

> **当前实现边界提示**：当前编译器已接收 `attrs.stable_since("...")` 的版本字符串，且对具体实例或其透明别名求 `'attribute` 会读到其范式头声明上的合并属性。下文中涉及的跨包版本锚定与 128 位 Merkle 标识计算属于 ABI 级规划设计，仍待接通。

### 跨版本锚定与布局安全兜底

```flurry
-- 假定所在包 std 当前版本为 "1.2.0"
-- 因标注了 ^attrs.stable_since("1.0.0")，规范路径部分仍锚定为 std@"1.0.0".collections.Vec
^attrs.stable_since("1.0.0")
pub struct Vec
where
    T: Type,
    .A: Type = DefaultAllocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    ...
}
```

分析跨版本演进时的两种典型场景：

1. **兼容演进（`type_id` 保持一致）**：在 `std@"1.0.0"` 与 `std@"1.2.0"` 之间，若 `Vec<u32, .A = DefaultAllocator, .allocator = DefaultAllocator.default>` 的字段布局以及所有传递依赖（如 `u32`、`DefaultAllocator` 与 `DefaultAllocator.default` 的规范身份和布局）均未发生变化，则两版包为该实例产出的 128 位 Merkle `type_id` 完全一致。
2. **意外破坏布局（`type_id` 自动变更兜底）**：若后续在 `"1.2.0"` 中不慎为 `Vec` 新增了一个字段、重排了字段布局或改变了对齐属性，即便源码中仍然留着 `^attrs.stable_since("1.0.0")`，由于目标 ABI 布局分量和/或符号依赖子树发生变化，Merkle 树依然会产出全新的 128 位 `type_id`，防止旧二进制错误地按旧布局读取新结构体。

### Normal-Form 定义属性向实例自动传递

```flurry
^attrs.stable_since("1.0.0")
pub pure comptime fn TaggedBuffer<T: Type> -> Type {
    struct Impl {
        len: usize,
        ptr: *T,
    }
    Impl
}

-- 实例 TaggedBuffer<u32> 自动继承定义上的 __flurry_stable_since: "1.0.0"
typealias U32Buf = TaggedBuffer<u32>;
```

标注在 `TaggedBuffer` 定义上的 `__flurry_stable_since`（以及遵循同一通用传播协议的其他定义级属性）会在构造具体实例 `TaggedBuffer<u32>` 时自动传递到该实例的属性集合中；由于 `U32Buf` 是透明 `typealias`，读取 `U32Buf'attribute` 与计算 `U32Buf` 的 `type_id` 都会观察到相同的 `"1.0.0"` 版本锚点与同一 Merkle 摘要。

### 边界示例：透明别名共享 `type_id`，独立 `newtype` 隔离 `type_id`

```flurry
^attrs.stable_since("1.0.0")
pub struct WireFrame {
    header: u32,
    length: u32,
}

-- 透明别名：消解为 WireFrame，共享相同的 128 位 type_id
pub typealias FrameAlias = WireFrame;

-- 独立名义包装：保留自身规范路径作为 Merkle 根节点，并将 WireFrame 作为子依赖，拥有独立 type_id
^attrs.stable_since("1.0.0")
pub newtype VerifiedFrame = WireFrame;
```

即便 `WireFrame`、`FrameAlias` 与 `VerifiedFrame` 在目标平台下的字节大小和对齐完全一致，`FrameAlias` 与 `WireFrame` 共享同一个 `type_id`，而 `VerifiedFrame` 拥有独立的 `type_id`，防止跨包 ABI 边界把未经校验的原始帧误认为已校验帧。

### Merkle 树展开与四元稳定契约演进情景分析

为了直观展示 Merkle 树输入如何工作，考虑在 `std@"1.2.0"` 中计算：

```text
std@"1.0.0".collections.Vec<u32, .A = DefaultAllocator, .allocator = DefaultAllocator.default>
```

其逻辑哈希输入树按固定规范字段顺序展开如下（概念结构，非最终冻结字节格式）：

```text
MerkleNode(VecInstance)
├── DomainTag: "flurry.type_id.struct_instance"
├── FullPath:
│   ├── package_name: "std"
│   ├── effective_version: "1.0.0"          -- 来自继承的 ^attrs.stable_since("1.0.0")
│   ├── canonical_module: "collections"
│   ├── declaration_name: "Vec"
│   └── canonical_args:
│       ├── positional[0] -> type_id(u32)
│       ├── named["A"] -> type_id(std@"1.0.0".mem.DefaultAllocator)
│       └── named["allocator"] -> canonical_global_lift("std@\"1.0.0\".mem.DefaultAllocator.default")
├── TargetLayout(target_triple):
│   ├── repr_strategy: default
│   ├── size_bytes: 24, align_bytes: 8
│   └── physical_fields: [ (offset=0, type_id(*u32)), (offset=8, type_id(usize)), (offset=16, type_id(usize)) ]
└── SymbolDependencies:
    ├── field_type_ids: [ type_id(*u32), type_id(usize), type_id(usize) ]
    └── normal_form_head_id: canonical_decl("std@\"1.0.0\".collections.Vec")
```

下表列出八种常见代码改动对该 Merkle 摘要的影响，清晰区分“安全保号”与“自动失效保护”：

| 包或源码变更场景 | `type_id` 是否变化 | 原因与安全意义 |
|---|---|---|
| 仅将 `std` 包版本从 `"1.0.0"` 升级到 `"1.2.0"`，保留 `^attrs.stable_since("1.0.0")`，布局与依赖不变 | **不变** | 满足四元联合稳定契约，允许跨版本二进制兼容 |
| 在另一个模块 `std.prelude` 新增 `pub use std.collections.Vec;` 重导出别名 | **不变** | 重导出不改变原声明的规范路径 `std@"1.0.0".collections.Vec` |
| 新增透明 `typealias IntVec = Vec<u32>;` 并计算 `IntVec` 的 `type_id` | **不变** | `typealias` 完全透明，消解为目标类型 |
| 保留 `^attrs.stable_since("1.0.0")`，但为 `Vec` 悄悄增加一个 `u8` 字段或改为 `packed.byte` | **立即改变** | `TargetLayout` 分量发生变化，兜底阻止错误内存解释 |
| 保留 `^attrs.stable_since("1.0.0")`，但底层某字段依赖类型 `RawBuffer` 在新版中改变了对齐 | **立即改变** | 子依赖 `type_id(RawBuffer)` 沿 Merkle 树向上传递变化 |
| 将 `Vec` 移动到另一个规范模块 `std.core.Vec`（即使保留旧处重导出） | **立即改变** | 原声明的规范模块路径发生变化 |
| 同一段源码切换到不同 ABI 目标平台（如 64 位切换至 32 位导致指针与 `usize` 尺寸变更） | **立即改变** | `TargetLayout` 与目标平台强绑定，避免跨字长误匹配 |
| 为错误类型 `ArenaErr<a.ref>` 绑定调用者局部栈上的 `a` | **无稳定 `type_id`** | 局部对象无跨会话全局路径，仅分配作用域内局部判别值 |

### 递归类型的先序环回编码示例

对于指针自引用与相互递归的名义类型，先序访问栈保证确定性终止且区分拓扑结构：

```flurry
^attrs.stable_since("1.0.0")
pub struct SinglyNode {
    value: u32,
    next: ?*SinglyNode,
}

^attrs.stable_since("1.0.0")
pub struct EvenNode {
    value: u32,
    next: ?*OddNode,
}

^attrs.stable_since("1.0.0")
pub struct OddNode {
    flag: bool,
    next: ?*EvenNode,
}
```

计算 `SinglyNode` 时，先序访问栈依次压入 `[SinglyNode]` -> 展开字段 `next: ?*SinglyNode` -> 遇到指针 `*SinglyNode` 时检查到 `SinglyNode` 位于访问栈深度 `0`（回指距离 `1`），直接写入环回标记 `BackRef(depth=0)` 并终止展开，而不陷入无限递归。计算 `EvenNode` 时，访问栈经过 `[EvenNode, OddNode]` 后才回指 `EvenNode`（深度 `0`、回指距离 `2`），完整保留两节点互递归的拓扑特征。

### `!E T` 错误分支标签与局部依赖边界示例

下面的示例对比可跨包稳定导出的闭合错误类型与仅限调用作用域有效的局部依赖错误类型：

```flurry
-- 闭合错误类型：可产出跨包稳定的 128 位非零 type_id
^attrs.stable_since("1.0.0")
pub enum IoErr {
    EndOfFile,
    BrokenPipe,
}

-- 依赖局部运行时对象的错误类型：不能标注 ^attrs.stable_since 捕获调用方局部对象，
-- 跨接口边界必须通过显式 quote 形参抽象环境。
pub struct ArenaTag {
    id: u32,
}

pub enum ArenaErr
where quote arena: lift *ArenaTag
{
    Exhausted,
}

fn check_local_arena(quote arena: lift *ArenaTag, ok: bool) -> ![ArenaErr<arena>, IoErr] u32 {
    if ok {
        1
    } else {
        error ArenaErr<arena>.Exhausted
    }
}
```

在 `![ArenaErr<arena>, IoErr] u32` 的判别规则中：

1. 成功值 `1` 永远占用判别标签 `0`；
2. `IoErr` 是闭合类型，跨会话使用其确定的 128 位 Merkle `type_id`；
3. `ArenaErr<arena>` 的标签仅在 `arena` 的有效调用作用域内有效，保留完整类型结构与规范绑定身份 `arena`；若外层存在两个独立的 `ArenaTag` 实例 `a` 与 `b`，即使两者的 `id` 字段值都为 `0`，`ArenaErr<a.ref>` 与 `ArenaErr<b.ref>` 也绝不共享同一判别标签。
4. 若某函数返回 `![IoErr, FormatErr] u32` 与另一个函数返回 `![FormatErr, IoErr] u32`，两者计算组合错误结果类型的摘要时，按各成员错误类型的完整子摘要规范排序，因此源码中错误行的书写先后顺序不影响组合类型摘要。

### 边界示例：同型成功载荷与错误载荷仍以零标签清晰区分

即便错误分支的载荷类型与成功分支的载荷类型在底层完全同型（例如错误枚举 `enum RetryErr { Code(u32) }` 与成功返回 `u32`），`!RetryErr u32` 依然遵守：

- 成功分支使用固定判别标签 `0`；
- 错误分支使用 `RetryErr` 的非零 128 位 `type_id`（或内部闭行对应的非零位置索引，并在行嵌入时重映射）。

因此运行时永远不会混淆成功值 `0u32` 与失败载荷 `RetryErr.Code(0u32)`。

## 与 Rust / Zig / C / C++ 的关键差异

| 语言机制 | 对应能力 | 与 Flurry `type_id`（不稳定）的核心差异 |
|---|---|---|
| Rust `std::any::TypeId` | 提供单次编译内的类型唯一标识 | Rust 明确声明 `TypeId` **不跨编译器版本、不跨构建保证稳定**，也不包含包语义版本锚定或布局 Merkle 指纹契约。[Rust TypeId](https://doc.rust-lang.org/std/any/struct.TypeId.html) |
| C++ `std::type_info` | 依赖编译/链接产物生成 RTTI 类型信息对象 | 身份比较依赖平台实现与符号可见性规则，不构成带目标布局指纹与声明式版本锚定的 128 位 Merkle ABI 摘要。[C++ typeinfo](https://eel.is/c++draft/type.info) |
| Zig `comptime type` | `type` 是纯粹的编译期一等值 | 没有内建的跨版本 128 位布局 Merkle 摘要机制，也没有 normal-form 定义到实例的属性自动传递契约。[Zig comptime](https://ziglang.org/documentation/0.15.2/#comptime) |
| C | 无语言级运行时或 ABI 类型 ID | 跨动态库或跨版本结构体的二进制兼容性完全依赖手工头文件约定与人工维护的版本号字段，缺乏编译器自动计算的布局指纹兜底 |

## 运行时实现设计引导

在具体字节格式与哈希原语正式冻结前，运行时及后端实现必须遵守以下三条隔离原则：

1. **只消费确定摘要，严禁反向解析哈希**：运行时只能将 128 位 `type_id` 作为不透明标识进行相等性比较（例如 `!E T` 错误分支匹配或未来的动态边界分派），绝不得假设可以从这 128 位整数反向解码出结构体字段表、构造函数或执行编译期类型检查。
2. **保留 `0` 作为 `Ok` 成功判别标识，确保所有有效 `type_id` 非零**：数值 `0` 固定保留给 `!E T` 的成功（`Ok`）分支；任何具体类型的 `type_id` 均不得取值 `0`（当原始哈希偶然碰撞全零时，须按规范避让规则确定性地映射到预定义非零值）。这使运行时判别只需检查 `tag == 0` 即可区分成功与任意错误，无需额外的布尔状态位。
3. **当前明确未冻结的运行时/接口边界**：以下四项细节在正式稳定前仍可能演进，下游代码不得对其硬编码依赖：
   - 具体的 128 位密码学/非密码学哈希算法原语及域分隔常量（Domain Separation Tag）；
   - 偶然全零哈希向非零值的确定性映射避让规则；
   - 是否向用户源码暴露 `Type.id_of(T)` 等反射读取入口，及其允许的阶段（仅 `comptime` 常量还是允许物化为 `runtime` 常量）；
   - 跨包动态加载或版本化 ABI 描述表的具体二进制封装格式。

## 编译器实现引导

当前该特性处于不稳定规范与分层预备阶段，距离完整端到端接通尚缺以下四个明确模块：

1. **包版本元数据接入**：编译器驱动与包图加载层需要向 FCU 与 `SemanticPool` 暴露每个参与编译的包的规范包名、当前语义版本号及规范导出路径。
2. **通用 Normal-Form 属性传播机制（Elaboration / Attrs）**：在属性系统中为需要继承到实例化产物的属性设计并实现统一的传播协议，覆盖参数化 `struct`、`enum`、`newtype` 以及 `pure comptime fn<...> -> Type` 产出的所有实例，并确保实例处的局部覆写按既有由内向外规则覆盖定义级继承属性。
3. **规范化 Merkle 序列化与计算服务（`TypeIdWorld`）**：在 `SemanticPool` 语义表示与 `LayoutWorld` 布局服务（参见[类型反射与布局](reflection-and-layout.md)）之上建立单一、确定性的 `type_id` 计算服务，执行流程如下：
   - **步骤 1（规范路径序列化）**：解析并规范化 `FullPath`（包名 + 有效版本即 `__flurry_stable_since` 或包版本 + 规范模块路径 + 声明名 + 规范实参列表与全局 `lift` 来源路径）；
   - **步骤 2（目标布局提取）**：向 `LayoutWorld` 请求当前目标平台确定后的完整 `LayoutPlan`（总大小、对齐、表示策略、物理字段偏移、位宽与变体判别/载荷布局）；
   - **步骤 3（递归依赖与环回编码）**：沿字段、变体载荷、基元依赖与符号依赖递归求取子 `type_id`，并在固定先序访问栈中检测指针环回边，确定性编码环回深度索引；
   - **步骤 4（域分隔摘要与非零映射）**：将上述规范字节流带域分隔常量输入 128 位哈希原语，应用零值避让规则输出最终 `type_id`。严禁让相同语义路径因 AST/HIR 节点分配次序或非规范调试打印文本产生哈希抖动。
4. **ABI 下游消费者迁移（Host / LLVM）**：在以上三项基础就绪后，将错误限定类型 `!E T`（含错误传播、捕获、行嵌入与重映射逻辑）从当前会话局部位置索引切换为 `0`（`Ok`）+ 非零 128 位 `type_id`（`Error`）判别表示，同时对捕获局部运行时依赖的错误保留作用域内局部判别与禁止跨包稳定导出的静态校验。

### `TypeIdWorld` 增量失效边界与验收清单

在增量编译与多包缓存场景下，`TypeIdWorld` 必须与 `LayoutWorld` 共享明确的依赖追踪边界：

| 变更事件 | 受影响的 `type_id` 范围 | 必须重算的原因 |
|---|---|---|
| 仅修改函数体实现或注释，未改变类型声明、属性与布局 | **无**（零失效） | 类型路径、布局与符号依赖均未改变 |
| 修改某基础结构体的字段偏移或 `packed.bit` 位宽 | 该结构体及所有直接/传递依赖它的复合类型 | Merkle 子树自底向上失效重算 |
| 修改包版本但声明保留 `^attrs.stable_since("1.0.0")` 且布局不变 | 计算结果与旧值一致（可验证稳定性） | 有效版本锚点未变且四元契约保持 |
| 切换编译目标平台（如指针宽度或最大对齐变更） | 全部受目标布局影响的具体类型 | `TargetLayout` 属于强制哈希输入分量 |

后续端到端接通时，验收测试应至少独立覆盖以下六项边界：

1. 跨编译会话、跨文件扫描次序的 128 位 `type_id` 确定性一致；
2. 透明 `typealias` 共享 `type_id` 与独立 `newtype` 产出不同 `type_id`；
3. 指针自引用与互递归结构体的有限步终止与拓扑区分；
4. `^attrs.stable_since` 四元联合稳定契约在字段/对齐变更时自动产出新摘要的兜底行为；
5. normal-form 定义级属性向具体实例自动传递及实例局部覆写优先规则；
6. `!E T` 的零标签 `Ok` 与局部依赖错误（如 `ArenaErr<a.ref>`）拒绝跨包稳定导出。

---

**当前总体状态总结**：本规范处于**不稳定**状态；`library/attrs` 已提供 `attrs.stable_since("...")` 包装构造器（生成 `{ __flurry_stable_since: ... }`），但尚未确定哈希原语与序列化字节编码、尚未实现通用 normal-form 属性传递机制，也尚未将包版本元数据与 `!E T` 128 位 `type_id` 标签迁入 `TypeIdWorld` 与 LLVM 后端。
