# union

**语言：** [English](../../../../../docs/type/user-defined-types/unions.md) · 简体中文

## Intro

`union`（联合体）为多个不同类型的成员提供**同一块共享存储区域**。它在 Flurry 中的核心工程用途是对接外部 C 数据布局（FFI 互操作）以及在受控的底层系统代码中实现内存重解释。

与带载荷的 `enum` 不同，`union` **不会**自动存储判别标签（tag），也不由类型系统替程序在每次读取时自动判断当前活跃的是哪一个成员。这一有意克制的设计将活跃成员追踪与位模式合法性责任显式交由程序员在 `unsafe` 边界内管理，从而彻底避免在底层互操作和紧凑内存结构中引入额外的运行时 tag 空间与分支开销。

在语义上，**选择某个具体成员构造一个 `union`**，与**随后读取、覆盖或重新解释这块共享存储**，是两类性质截然不同的操作。

## 语法

以下是 `union` 声明、成员定义与构造成员表达式的核心产生式：

~~~text
union_def -> union id clauses? { (configuration | union_variant | definition | statement)* }
union_variant -> id: expr
union_construction -> expr.id(expr)
~~~

语法细节说明：
- `union` 声明体中的各成员以逗号分隔，写作 `member_name: MemberType`；
- 构造一个 `union` 实例时使用 `UnionType.member_name(value)`，显式指定本次写入的成员及其初始值；
- 泛型参数通过 `where` 子句声明，其余定义、属性与配置沿用全局语法。

## 正式定义

### 1. 名义身份、固定大小前提与 C ABI 布局

- **独立名义身份**：每一个 `union` 声明建立自己独立的名义类型身份，即使两个 `union` 声明了完全相同的成员列表也不相等。
- **成员固定大小前提**：`union` 的每一个成员类型都必须拥有合法的**固定大小运行时表示**，且不允许存在直接或间接的按值递归布局环。
- **区分“大小未知”与“动态大小”**：在泛型 `union` 中，如果成员类型参数尚未实例化导致大小暂时未知，与成员类型本身属于值相关动态大小（`NotSized`），两者必须按照[反射与布局](../reflection-and-layout.md)的规则严格区分——前者保留布局义务延迟至实例化检查，后者直接拒绝。
- **遵循目标 C ABI 布局**：`union` 的物理总大小与对齐严格遵循当前编译目标平台的 **C ABI** 规范，确保与 C 语言 `union` 结构体在跨语言边界上的二进制兼容性。

### 2. 构造安全与构造外操作强制 `unsafe`

| 操作类别 | 安全级别要求 | 说明 |
|---|---|---|
| 指定成员构造（`Union.member(val)`） | 安全（safe） | 明确选定一个成员并写入合法的成员值，不产生未校验的重解释 |
| 构造之外的一切 `union` 实例操作（成员读取、共享存储覆盖解释、字段投影等） | 必须 `unsafe` | 编译器无法静态证实共享存储当前是否确实保存着目标成员的合法位表示 |

需要明确边界：**这条 `unsafe` 规则是针对 `union` 实例操作本身的契约**，既不能由它反推出所有普通指针操作的许可规则，也不能在进入 `unsafe` 块之后凭空假定任意位串都自动构成目标成员类型的合法值（例如，把非法 Unicode 码点或非法 `bool` 位模式按 `char` 或 `bool` 读出依然违反值域不变量）。

### 3. 赋值不执行旧成员 `drop`

对一个已存在的 `union` 槽执行重新赋值（覆盖写入新成员）时，编译器**不会**对共享存储中原本保存的旧成员执行 `Drop.drop`：

- 因为 `union` 不维护活跃成员 tag，编译器不存在一条自动判断“旧存储当前应当按哪一个成员的析构函数释放”的通用规则；
- 若 `union` 成员持有需要清理的资源，程序必须在覆盖或销毁前通过外部判别状态在 `unsafe` 中显式完成对应成员的清理。

### 4. 编译期求值与元数据查询的边界

- **禁止作为一般 `comptime` 值执行**：`union` 实例本身不支持作为普通的编译期值进行运行求值与读写操作。
- **元数据与布局观察独立按定义域检查**：上述限制针对的是 `union` **运行时实例的求值**，绝不能被错误扩大为“关于该 `union` 类型的所有编译期信息都不存在”。诸如 `Type.size_of(Number)`、`Type.align_of(Number)` 或类型描述／成员元数据查询能否合法执行，仍须逐个对照对应查询自身的定义域与前提规则判定。

## 常见示例

### 示例 1：安全构造、在 `unsafe` 中替换共享存储并查询 C ABI 大小

下面的 `Number` 联合体允许在同一块共享存储中存放一个 `i32` 或一个 `f32`。构造时明确选定 `integer` 成员；通过指针替换共享存储的操作则明确限定在 `unsafe` 边界内：

~~~flurry
union Number {
    integer: i32,
    real: f32,
}

unsafe fn replace_with_real(slot: *Number, value: f32) {
    slot.* = Number.real(value);
}

test {
    var slot = Number.integer(12);

    unsafe {
        replace_with_real(slot.ref, 1.5);
    }

    println("storage size: {}", Type.size_of(Number));
}
~~~

运行测试输出 `storage size: 4`（在标准 32 位 `i32`/`f32` 目标 C ABI 下）。剖析这段代码遵守的边界：
- 初始构造 `Number.integer(12)` 属于安全操作，将整数 `12` 写入共享存储；
- `var slot` 允许整体重新赋值，`replace_with_real` 在 `unsafe` 块内以 `Number.real(1.5)` 的位表示覆盖该存储槽；
- 代码没有试图在缺乏外部标记的情况下盲目读取另一成员，也没有依赖赋值去自动析构旧成员；
- `Type.size_of(Number)` 在安全代码中合法查询该类型在目标 C ABI 下的物理大小。

### 示例 2：需要运行时判别时，改用带载荷 `enum`

如果业务逻辑需要在后续步骤根据当前实际存放的数据类型分派处理，应当直接使用安全、自带变体身份的带载荷 `enum`，而不是手工维护裸 `union`：

~~~flurry
enum TaggedNumber {
    integer(i32),
    real(f32),
}

fn show_number(number: TaggedNumber) {
    number match {
        .integer(value) => println("integer: {}", value),
        .real(value) => println("real: {}", value),
    }
}

test {
    show_number(TaggedNumber.integer(12));
    show_number(TaggedNumber.real(1.5));
}
~~~

运行测试输出：

~~~text
integer: 12
real: 1.5
~~~

第二段中 `match` 之所以能安全区分整数和浮点数，完全归功于 `TaggedNumber` 作为 `enum` 所携带的变体身份；绝不能把这段模式匹配所依赖的自动判别能力，误认为是第一段 `union Number` 自动附带的能力。

### 示例 3：安全边界、非法递归布局与 `comptime` 限制对照

以下片段分别展示了在安全区直接读取成员、非法按值递归布局以及对 `union` 成员操作与元数据查询的边界区分：

~~~flurry
-- 拒绝 1：读取 union 成员属于构造之外的实例操作，必须在 unsafe 块或 unsafe 函数中执行
fn read_integer_bad(slot: Number) -> i32 {
    slot.integer
}

-- 拒绝 2：直接按值包含自身构成非法递归布局环（IllFormed）
union RecursiveBad {
    self_val: RecursiveBad,
    raw: u64,
}
~~~

为了避免混淆 `union` 在不同编译／运行阶段允许的操作范围，下表汇总了全部常见操作的合法性与边界条件：

| 操作 | 安全 / `unsafe` | 编译期 / 运行期支持 | 关键语义边界 |
|---|---|---|---|
| `Number.integer(12)` 成员构造 | 安全（safe） | 运行期构造 | 仅写入所选成员区域，不触发旧成员 `drop` |
| `slot.integer` 读取成员 | `unsafe` | 仅运行期（非一般 `comptime` 值） | 调用方必须确保共享存储当前保存目标成员的合法位模式 |
| `slot.* = Number.real(1.5)` 覆盖赋值 | `unsafe` | 仅运行期 | 不执行旧成员的 `Drop.drop`；若有资源须先外部显式清理 |
| `Type.size_of(Number)` / `Type.align_of(Number)` | 安全（safe） | 编译期与运行期均可 | 按目标 C ABI 查询类型元数据，受各自观察定义域约束 |
| 泛型 `union` 含未知类型参数 `T` | 声明合法 | 布局义务延迟至实例化 | 未知 `T` 保留布局义务；确认 `T` 为 `NotSized` 时拒绝 |

### 示例 4：外置判别字段管理 `union` 的典型 FFI 模式

在对接 C 协议（如带 `kind` 字段的 C 结构体）时，惯用做法是用外层 `struct` 携带显式外部判别标签，并在单一 `unsafe` 边界内确保读取的成员与 `kind` 严格一致：

~~~flurry
struct CTaggedValue {
    kind: u8,
    payload: Number,
}

fn read_as_f32(val: CTaggedValue) -> ?f32 {
    if val.kind == 1 {
        unsafe { val.payload.real }
    } else {
        null
    }
}
~~~

这里的安全性完全由程序员维护 `kind == 1` 与 `payload` 实际写入 `Number.real(...)` 之间的一致性不变量来保证，而不是由 `union` 类型本身自动保证。

## 与 Rust / Zig / C / C++ 的关键差异

| 语言 | `union` 语义与限制 | 与 Flurry `union` 的关键差异 |
|---|---|---|
| C | 共享存储 `union`，主要用于底层内存布局与类型双关 | C `union` 是 Flurry `union` 在 FFI 与 ABI 布局层面的直接对接物 |
| C++ | 引入活跃成员（active member）生命周期规则及受限的非平凡析构／构造规定 | Flurry 不引入 C++ 的活跃成员生命周期模型，也明确规定赋值不执行旧成员 `drop`（参考 [C++ union](https://eel.is/c++draft/class.union)） |
| Rust | `union` 写入某些非 `Copy` 字段须用 `ManuallyDrop`，读取字段要求 `unsafe` | Rust 有自己独立的字段类型约束与访问规则（参考 [Rust unions](https://doc.rust-lang.org/reference/items/unions.html)）；不能照搬 Rust 细节替 Flurry 补出额外清理语义 |
| Zig | 明确区分普通 `union`、tagged `union(enum)` 与 `extern union` | Flurry 将带判别和类型统一归入 `enum`，`union` 专注共享存储与 C ABI 对接 |

## 运行时实现设计引导

1. **严格按目标 C ABI 计算共享存储**：后端必须请求目标平台的 C ABI 布局规则来确定 `union` 的总大小与对齐（例如考虑特殊目标上的结构体／联合体最小对齐或尾填充规则），绝不能不经目标核对就无条件套用简单的 `max(size)` 与 `max(align)` 公式。
2. **构造写入与赋值降码隔离**：构造 `Union.member(val)` 仅向选定成员对应的起始偏移（通常为 0）写入成员值。对 `union` 槽执行赋值降码时，**严禁**隐式插入任何旧成员的析构函数调用；任何读取、成员转换或显式清理都必须来源于程序显式书写的操作与资源契约，共享存储本身不携带任何隐式活跃成员状态位。

## 编译器实现引导

检查并降码 `union` 的六步标准流程：

1. **建立名义身份与成员表**：注册唯一类型身份及所有成员名称与类型列表，拦截重名成员；
2. **校验固定大小表示前提**：确认所有成员均满足固定大小表示契约，拒绝动态大小（`NotSized`）与直接／间接按值递归布局环；若涉及未知泛型参数，保留延迟布局义务；
3. **请求目标 C ABI 布局**：向目标布局后端查询符合当前 target C ABI 的大小、对齐与表示计划；
4. **解析构造调用**：将 `Union.member(val)` 精确解析至对应成员并按成员类型检查输入表达式；
5. **强制实施 `unsafe` 边界**：对除安全构造之外的一切 `union` 实例操作（读取、投影、重解释、覆盖等）强制检查当前上下文具备 `unsafe` 许可；
6. **隔离赋值与析构生成**：在 drop elaboration 阶段将 `union` 赋值与资源清理明确分离，确保绝不会在覆盖写入时错误插入旧成员的 `Drop.drop` 调用。

**最低验收覆盖**：至少应包含构造成员选择与类型校验、目标 C ABI 对齐与大小验证、缺失固定大小前提／按值递归环拒绝、构造外操作缺少 `unsafe` 拒绝，以及确认赋值降码 IR 中绝不出现隐式旧成员析构调用。
