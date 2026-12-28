# 视图提取（View Taking）

**语言：** [English](../../../../docs/others/view-taking.md) · 简体中文

Flurry 使用后缀语法 `expr'view_kind`（可选地附带索引区间或参数列表，如 `expr'view_kind(arg)` 或 `expr'view_kind[lo..hi]`）从表达式、类型或内存位置提取特定语义视图，而不改变语言的核心运算符优先级。所有源码级 view kind 在 AST lowering 阶段进入专门的 HIR 节点，并在后续类型检查、elaboration、comptime 求值、资源可达性检查与降码阶段分别按各自的静态契约处理。

## 设计动机与语法位置

在系统级与元编程语言中，编译器经常需要围绕同一个操作数表达多类元语义：观测其静态类型而不求值、按异构字段静态展开元组、在后置条件中回溯入口快照、查询附着属性、或穿透多层指针链定位底层存储。若为每种元操作引入独立前缀关键字或专用运算符，既会挤占命名空间，也会使表达式结合律复杂化。

Flurry 将这类操作统一为后缀 view taking 形式：

- **后缀左结合**：`expr'view_kind` 与字段投影 `.field`、方法调用 `.method(...)`、单层解引用 `.*` 和错误传播 `!` 处于同一后缀表达式层级，可自然链式组合（例如 `pp'multi_deref.field`、`pp'multi_deref'bitvec[0..8]`）。
- **语法与阶段解耦**：语法层统一识别 `'view_kind` 形状，由语义阶段根据 `view_kind` 决定操作数是在**未求值观测作用域**、**comptime 阶段**、**契约作用域**还是**运行时位置（place）作用域**中检查。
- **零隐式副作用承诺**：不涉及运行时求值的视图（如 `'type`、`'attribute`）绝不捕获运行时变量、绝不触发运行时副作用，也不会消费仿射（`Once`）资源。

## 源码级 View Kind 总览

| View Kind | 适用上下文 | 操作数是否运行时求值 | 结果类别 / 语义角色 | 主要约束 |
|---|---|---|---|---|
| `'type` | 任意允许类型表达式的位置 / `const` / `inline if` | 否（未求值观测作用域） | 静态类型身份 `Type` | 保持严谨（rigid）类型身份，不消费资源 |
| `'tuple_enumerate` | `inline for` 迭代器位置 | 按字段展开消费或借用 | 逐元素绑定 `element` | 需具体元组结构或 PTC 证明 `Type.predicates.is_tuple(T)` |
| `'tuple_indexed` | `inline for` 迭代器位置 | 按字段展开消费或借用 | 逐元素绑定 `(index, element)` | 同上；`index` 为编译期 `Integer` 常量 |
| `'tag_name` | 运行期、编译期与模式变体上下文 | 读取激活标签（或编译期常量） | 变体完整点分路径 `str` | 仅限枚举值或 `Symbol` |
| `'old` | `ensures` 后置条件 | 否（入口快照边界采集） | 函数入口处参数状态快照 | 不可用于普通函数体表达式 |
| `'bitvec` | 读写位置表达式与位切片投影 | 视读写位置而定 | `BitVec<N>` 位视图与位切片定位 | 服务于读/写位置语义及边界验证 |
| `'attribute` | 仅 `comptime` 上下文 | 否（类型/声明目标检查） | 合并后的 `meta.Object` | 禁止在 runtime 值上下文或 quoted runtime body 中使用 |
| `'multi_deref` | 运行时值、左值与投影基址 | 逐层读取指针链 | 最终非指针目标 `T` 或最内层 `*T` 位置 | 至少一层指针；值读取需目标满足 `Copy` 或可读取原语约束 |
| `'builtin` / `'intrinsic` | 仅六个内置包集中绑定层 | 视内置实体而定 | 编译器内置符号或原语绑定 | 用户代码与高层库实现禁止直接书写 |

---

## 已接通的源码级 view kind

### `'type`

提取操作数的静态类型身份 `Type`，但不求值该操作数。

```flurry
fn print_all(args: Args)
where
    Args,
    requires Type.predicates.is_tuple(Args),
{
    inline for arg in args'tuple_enumerate {
        const T = arg'type;
        inline if T :- Display {
            write_display(arg);
        }
    }
}
```

#### 语义规则与边界

- **未求值观测作用域**：操作数仅在未求值类型观测作用域中进行名称解析与类型检查，不会捕获运行时变量，也不会触发运行时副作用或消费仿射资源。即使对一个非 `Copy` 的局部变量 `res` 连续多次写 `res'type`，`res` 的所有权状态保持完全未消费。
- **严谨类型身份（Rigid Type Identity）**：在开放函数、泛型上下文或受 `Type.predicates.*` / trait bound 精化的分支中，`'type` 保持严谨（rigid）类型身份，直接参与 PTC 谓词推理与 occurrence typing，不会过早退化或丢失约束证据。
- **拒绝情形**：操作数本身必须具备合法静态类型；若操作数存在未解析符号或类型错误，即使处于未求值作用域仍会正常报错。

```flurry
-- 合法：观测非 Copy 资源的类型不会消费其所有权
fn inspect_without_moving(buf: Vec<u8>) -> Vec<u8> {
    const ElemTy = buf'type;
    inline if ElemTy :- Drop {
        -- buf 仍处于完整可用状态，可继续返回
    }
    buf
}
```

---

### `'tuple_enumerate`

用于 `inline for element in tuple'tuple_enumerate` 的逐元素静态展开视图。

#### 核心语义

- **直接绑定元素本体**：每次迭代直接绑定当前元组元素本身（`element`），**不**生成 `(index, element)` 二元组。若需要编译期下标，应使用下文的 `'tuple_indexed`。
- **保持异构字段类型与所有权**：异构元组不会被收窄为单一运行期元素类型；每次展开保留各自字段的静态类型与资源所有权。当循环因 `break`、`return` 或错误传播（`!`）提前退出时，尚未访问的剩余字段按作用域次序自动执行清理（`Drop`），确保仿射资源不泄漏、不重复释放。
- **空元组处理**：支持空元组 `()`。空元组循环在运行时执行零次，但其循环模式、守卫与循环体仍会按抽象元素类型完成一次静态类型与阶段检查，避免空元组分支掩盖语法或类型错误。
- **静态元组证据要求**：合法操作数要求具备以下任一静态证据：
  1. 结构上已确立为具体元组（例如 `Tuple<A, B>`、`()` 或通过类型等式 `==` 已知）；或
  2. PTC 已证明 `Type.predicates.is_tuple(T)`（例如参数来自带 `where ensures Type.predicates.is_tuple(R)` 的 deferred producer、函数签名声明 `requires Type.predicates.is_tuple(T)`、`refines` 精化，或作用域内的 `assumes Type.predicates.is_tuple(...)`）。
- **契约边界纪律**：编译器不会通过窥探类型生产函数体来绕过上述契约要求。未在签名或上下文中确立元组证据的泛型参数会直接被拒绝。

```flurry
-- 合法：通过 PTC 谓词证明 T 是元组
fn drop_or_count(items: T) -> usize
where
    T,
    requires Type.predicates.is_tuple(T),
{
    var count: usize = 0usize;
    inline for item in items'tuple_enumerate {
        let _ = item;
        count = count + 1usize;
    }
    count
}

-- 拒绝：缺少 is_tuple 静态证据，编译器不会窥探调用点或函数体推断
fn bad_enumerate(items: T)
where
    T,
{
    inline for item in items'tuple_enumerate {
        let _ = item;
    }
}
```

---

### `'tuple_indexed`

用于 `inline for (index, element) in tuple'tuple_indexed` 的带编译期下标静态展开视图。

#### 核心语义

- **共享元组与所有权契约**：与 `'tuple_enumerate` 遵循完全相同的合法元组操作数要求（具体元组或 PTC 证明 `Type.predicates.is_tuple(T)`）、异构字段静态类型保留以及提前退出时未访问字段的按序清理规则。
- **编译期 `Integer` 索引绑定**：在每次展开时额外绑定从 `0` 开始递增的编译期 `Integer` 常量索引 `index`。循环模式支持二元结构 `(index_pat, element_pat)` 或通配符 `_`；两个子模式不能绑定同一标识符。
- **阶段与位置约束**：`index_pat` 作为编译期常量阶段绑定，可直接参与循环展开、守卫及循环体中的 `const`、`inline if` 或 `comptime` 参数计算；`'tuple_indexed` 仅允许出现在 `inline for` 的迭代器位置，不可作为普通运行期表达式求值。

```flurry
fn describe_tuple(pair: Tuple<u32, str>) {
    inline for (idx, val) in pair'tuple_indexed {
        inline if idx == 0 {
            let first: u32 = val;
            let _ = first;
        } else {
            let second: str = val;
            let _ = second;
        }
    }
}
```

---

### `'tag_name`

从枚举值或 `Symbol` 获取当前激活变体的标签名称（类型为 `str`），用于调试输出、格式化与反射相关设施。

#### 路径展开规则

- **简单枚举**：返回变体标识符本身（例如 `Color.red` 返回 `"red"`，`DecodeErr.UnexpectedEof` 返回 `"UnexpectedEof"`）。
- **多级分组枚举**：对于多级分组枚举（例如 `enum E { a.{ b.{ c(u32), d } } }`），无论处于运行期、编译期还是模式变体上下文，`'tag_name` 均返回以点号连接的完整路径（例如 `"a.b.c"`、`"a.b.d"`），与枚举变体路径规则严格一致。
- **`Symbol` 值**：对 `Symbol` 字面量或变量（如 `.serialization_rename`）应用 `'tag_name` 返回其不带前导点号的名称字符串（`"serialization_rename"`）。

```flurry
enum Packet {
    control.{
        handshake.{
            syn(u32),
            ack,
        },
    },
    data(u64),
}

fn packet_label(pkt: Packet) -> str {
    -- 对于 Packet.control.handshake.syn(1u32) 返回 "control.handshake.syn"
    -- 对于 Packet.control.handshake.ack 返回 "control.handshake.ack"
    pkt'tag_name
}
```

---

### `'old`

用于在 `ensures` 后置条件中引用函数入口处参数状态的快照（如 `param'old`）。

- **入口快照边界**：`'old` 按函数契约的入口快照边界采集参数在进入函数体之前的逻辑值或状态，使后置条件能够表达状态转移关系（例如计数器递增、容器长度变化或缓冲区内容保留）。
- **严格作用域限制**：`'old` 仅允许出现在 `ensures`（及后置契约结果条件）中，不可用于普通函数体表达式、`requires` 前置条件或常规运行期求值。

```flurry
verified fn bump_counter(counter: *u32)
where
    requires counter.* < 4294967295u32,
    ensures counter.* == counter'old.* + 1u32,
{
    counter.* = counter.* + 1u32;
}
```

---

### `'bitvec`

用于 `BitVec<N>` 的位向量视图投影与位切片定位，服务于读/写位置语义及边界验证（参见 [BitVec 模式匹配](../control-flow/pattern-matching/bitvec.md) 与位域相关文档）。

- 支持按位区间进行位段读取与就地写入（例如 `reg'bitvec[0..4]`、`pp'multi_deref'bitvec[lo..hi] = rhs`）。
- 与编译期宽度校验及越界边界检查协同工作，确保位切片区间不越过底层 `BitVec<N>` 的总位宽。

---

### `'attribute`

仅可在 `comptime` 上下文调用，读取附着在类型、实例或目标声明上的合并后 `meta.Object` 元数据（包含官方 `__flurry_*` 条目与用户/生态包自定义属性）；当目标没有任何属性时返回空对象 `{}`。

#### 阶段与求值规则

- **纯编译期读取**：操作数在类型/声明目标位置检查，不会消费运行时资源，也不触发任何运行时求值。
- **阶段边界拒绝**：`'attribute` 仅允许在 `comptime` 阶段读取；在 runtime 值上下文或 quoted runtime body 中直接求值 `'attribute` 会被编译器拒绝。
- **与命令行诊断视图一致**：`'attribute` 返回的合并元数据与命令行 `--emit merged-attributes` 输出使用同一套合并属性视图，确保编译期反射结果与外部检查工具观测结果完全一致。

```flurry
comptime fn has_skip_flag(comptime T: Type) -> bool {
    let attrs = T'attribute;
    attrs.get(.serialization_skip, bool).unwrap_or(false)
}
```

---

### `'multi_deref`

用于沿嵌套指针链执行多级解引用（`***...*T -> T`）；单层解引用统一使用 `ptr.*`。

#### 类型、所有权与位置语义

1. **至少一层指针要求**：操作数必须至少具备一层指针类型（`*T`、`*(*T)` 等），编译器沿结构化指针类型逐层穿透，直至最内层非指针目标类型 `T`。对非指针值使用 `'multi_deref` 会被静态拒绝。
2. **中间层读取与最终值复制约束**：中间指针层自动按固有指针读取逐级解引用；当 `'multi_deref` 用于**值读取**位置时，最终目标类型 `T` 必须满足 `Copy` 或内建可读取原语约束，避免通过多级解引用绕过 `Once` 所有权移动检查而造成重复消费。
3. **左值写回与成员投影**：当 `'multi_deref` 作为左值、字段投影基址、取址基址或位切片基址使用时，编译器自动穿透外层指针并定位到最内层 `*T` 内存位置，执行安全的就地写入或受控借用，而不要求最终结构体 `T` 本身满足 `Copy`：
   - 位置写回：`pp'multi_deref = v`
   - 成员投影：`pp'multi_deref.field`
   - 重新取址：`pp'multi_deref.ref`
   - 链式位视图写回：`pp'multi_deref'bitvec[lo..hi] = rhs`

```flurry
struct Header {
    flags: u32,
    version: u16,
}

fn update_flags(pp: *(*Header), new_flags: u32) {
    -- 作为成员投影基址穿透至最内层 *Header，无需 Header 实现 Copy
    pp'multi_deref.flags = new_flags;
}

fn read_copy_leaf(ppp: *(*(*u64))) -> u64 {
    -- 最终目标 u64 满足 Copy，可直接按值读取
    ppp'multi_deref
}
```

---

## 编译器内部专用 view kind

- `'builtin` 与 `'intrinsic`（例如 `.Tuple'builtin`、`.u8'builtin`）是编译器内部专用 view kind，**仅限六个内置包**（`builtin`、`meta`、`build`、`attrs`、`std`、`verification`）内部的集中绑定定义层使用。
- 普通用户代码、第三方包以及内置包自身的高层实现逻辑一律禁止直接书写 `'builtin` 或 `'intrinsic`，必须先在集中绑定层建立具名绑定（如 `pub typealias u8 = .u8'builtin;`），其余代码统一通过公开导出名称或集中绑定访问。

## 相关规范

- [语法风格](../grammar/index.md) — 后缀表达式优先级与词法约定
- [BitVec 模式匹配](../control-flow/pattern-matching/bitvec.md) — `BitVec<N>` 与位视图操作
- [属性系统](../comptime/attribute.md) — 属性合并规则与 `meta.Object` 元数据
- [契约、推导与验证](../resource-management/contracts-and-verification.md) — `ensures`、`requires` 与入口快照边界
- [惯用代码风格](../style/idiomatic-code.md) — `'tag_name`、`'builtin` 使用边界与工程规范
