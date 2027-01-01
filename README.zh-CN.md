# Flurry & Luna

**语言：** [English](README.md) · 简体中文

**Flurry** 是一门原生系统级编程语言，面向零开销性能、静态内存安全、直接硬件控制、强抽象能力与全栈可编程性而设计。它直接编译为本地机器码，不依赖垃圾回收或隐式运行时。**Luna（`luna`）** 是 Flurry 的官方单二进制编译器与开发工具链，将编译、包管理、测试、格式化、语义查询、LSP 与 MCP 统一在同一可执行文件中。

---

## 代码一瞥：RFC 3629 UTF-8 解码

在 Flurry 标准库（[`library/std/text/utf8.fl`](library/std/text/utf8.fl)）中，UTF-8 解码直接通过位向量（`BitVec<N>`）和 `enum` 模式变体写出，与 RFC 3629 的位级规范逐位对应，无需手工维护移位与掩码查表：

```flurry
-- 与 RFC 3629 逐位对应的 1..=4 字节变长 DST 模式枚举
^attrs.layout.base_type(u8)
^attrs.layout.width(8)
^attrs.layout.discrete_tag
^attrs.layout.dst
pub enum Utf8CodePoint {
    one:   0b0     (ascii: BitVec<7>),
    two:   0b110   (ys: BitVec<5>) 10 (zs: BitVec<6>),
    three: 0b1110  (xs: BitVec<4>) 10 (ys: BitVec<6>) 10 (zs: BitVec<6>),
    four:  0b11110 (ws: BitVec<3>) 10 (xs: BitVec<6>) 10 (ys: BitVec<6>) 10 (zs: BitVec<6>),
}

impl Utf8CodePoint {
    pub fn decode(*self) -> ?Tuple<u32, usize>
    where
        outcomes read(self),
    {
        self'dst_deref match {
            .one   { ascii }          => (ascii.as(u32), 1usize),
            .two   { ys, zs }         => {
                let cp = (ys ++ zs).as(u32);
                return null while cp < 0x80u32;
                (cp, 2usize)
            },
            .three { xs, ys, zs }     => {
                let cp = (xs ++ ys ++ zs).as(u32);
                return null while cp < 0x800u32;
                utf16_unit(cp'bitvec[0..16].as(u16)) match {
                    .high_surrogate { payload: _ } or .low_surrogate { payload: _ } => null,
                    _ => (cp, 3usize),
                }
            },
            .four  { ws, xs, ys, zs } => {
                let cp = (ws ++ xs ++ ys ++ zs).as(u32);
                return null while cp < 0x10000u32 or cp > 0x10FFFFu32;
                (cp, 4usize)
            },
            _ => null,
        }
    }
}
```

这里的每一处声明最终都直接降级为紧凑的字节加载、移位与位掩码指令。布局属性（`^attrs.layout.*`）把 `Utf8CodePoint` 声明为覆盖 1 到 4 个连续 `u8` 元素的动态大小视图；各个模式变体直接指定精确的比特前缀与 `BitVec<N>` 载荷片段；`self'dst_deref match` 严格按首字节前缀决定安全读取的字节数；`ys ++ zs` 拼接定宽位向量而无需手算移位量；`outcomes read(self)` 静态声明 `decode` 仅读取 `self`；`?Tuple<u32, usize>` 则是无包装枚举开销的原生可选值。

---

## 零开销底座：依赖参数、动态依赖类型与静态安全

Flurry 上层库所依赖的是类型系统中的三项基础机制：依托阶段化约束分析的编译期依赖参数、用于零开销资源句柄的动态依赖类型，以及无垃圾回收的静态内存安全。

### `println`：依赖类型参数与内部 PTC 阶段化分析

在 Flurry 中，`println` 是 [`library/std/fmt/arguments.fl`](library/std/fmt/arguments.fl) 里的普通库函数，而非宏或编译器内建魔法。它的签名展示了**参数的依赖类型特征**——变参元组 `...varargs` 的类型在编译期直接依赖于第一个参数 `format` 的值：

```flurry
-- library/std/fmt/parse.fl
pub pure comptime fn argument_domains(self) -> meta.List<Type> {
    let display_field = refines { Itself :- Display } Any;
    let debug_field   = refines { Itself :- Debug } Any;
    -- 对 `{}` 填入 `display_field`，对 `{format: .debug}` 填入 `debug_field`...
}

pub pure comptime fn Parse(format: str) -> R: Type
where
    ensures Type.predicates.is_tuple(R),
{
    Tuple<.Es = parse_valid_plan(format).argument_domains()>
}

-- 摘自 library/std/fmt/arguments.fl（精简签名）
pub fn println(comptime format: str, ...varargs: defer Parse(format)) -> !DecideConsoleErr(console, E) void
```

留意 `argument_domains` 构造每个占位符槽位的方式：`refines { Itself :- Display } Any`（或 `Debug`）表示“接受任意具体类型，但要求它满足对应 trait 约束”。因此单次 `println("id={}, data={format: .debug}", id, data)` 可以在各个位置接收完全不同的具体类型，同时在编译期拦截任何未实现 `Display` 或 `Debug` 的实参。

在函数体 [`write_fmt_tuple_impl`](library/std/fmt/arguments.fl) 内部，编译器在**定义端**就会借助阶段化 PTC（命题类型约束）分析检查泛型代码——此时还没有任何具体格式串。凭借 `Parse` 签名上的 `ensures Type.predicates.is_tuple(R)`，编译器在定义端就能证明 `values'tuple_indexed` 合法；进入循环后，每个 `inline if T :- Debug` 或 `inline if T :- Display` 判断都会在对应分支里收窄编译器对 `T` 所掌握的类型事实，使 `write_debug_with_format(value.ref, ...)` 与 `value.fmt(...)` 无需强转或动态分派即可直接通过类型检查：

```flurry
fn write_fmt_tuple_impl(output: *W, comptime format: str, values: defer Parse(format)) -> !W.Err void
where
    W :- ByteWriter,
    requires separated(values'reach, output),
{
    const packed: meta.List<str> = FormatPlan.compile_packed(format);
    inline for (i, value) in values'tuple_indexed {
        const base: Integer = i * 3;
        output.write_str(str_at(packed, base))!;
        const field_fmt: str = str_at(packed, base + 1);
        const is_debug: bool = str_at(packed, base + 2) == "1";
        const T = value'type;
        inline if is_debug {
            inline if T :- Debug { write_debug_with_format(value.ref, output, field_fmt)!; }
        } else {
            inline if T :- Display { value.fmt(output, .format = field_fmt)!; }
        }
    }
    output.write_str(str_at(packed, packed.len() - 1))
}
```

到了调用端，一旦传入具体格式串（哪怕该格式串本身由另一 `pure comptime fn` 计算而来），实例化阶段就把 `Parse(format)` 求值为精确的逐槽约束，静态核对占位符与实参类型，并将循环完全展开为对栈上行缓冲的单态化写入，最后在单次系统调用中刷新——运行期零格式串解析、零堆分配。

### `Allocator`：动态依赖类型（[`std.mem`](library/std/mem/allocator.fl)）

系统代码经常要在默认全局分配器之外使用作用域 Arena、定长缓冲区或专用内存池，但在每个容器里塞入一根分配器指针会让全程序的 `Vec`、`String`、`Box` 全部膨胀。Flurry 用**动态依赖类型（运行时依赖类型）**解决这一问题：把运行期存活的分配器指针（如 `arena.ref`）通过 `quote` 参数纳入容器的静态类型本身，而不是放进结构体字段：

```flurry
use std.mem.{AllocErr, ArenaAllocator};
use std.prelude.*;

-- 默认全局分配器：占 24 字节（ptr + len + cap），push 不产生 AllocErr
var nums = Vec<u32>.new();
nums.push(1u32);
nums.push(2u32);

-- 作用域 Arena：内存布局仍是 24 字节，push 返回 !AllocErr，退出时 O(1) 整体回收
fn fill_in_arena(arena: *ArenaAllocator) -> !AllocErr usize {
    var scoped = Vec<u32, .A = ArenaAllocator, .allocator = arena>.new();
    assumes Type.size_of(scoped'type) == 24usize;
    scoped.push(10u32)!;
    scoped.push(20u32)!;
    scoped.len()
}
```

在 64 位平台上，`nums` 和 `scoped` 同样都只占 24 字节。运行期分配器句柄随类型环境与 `Drop` 交付计划传递，不会增加容器本体的存储开销。同时，由于分配器绑定的身份进入类型系统，来自两个不同 Arena 的容器在静态类型上彼此隔离、无法误混；`std.mem` 也能直接按分配器身份决定错误行：

```flurry
pub pure comptime fn DecideAllocErr(quote allocator: lift Type.vars.Any) -> meta.List<Type> {
    if Id<allocator> == Id<DefaultAllocator.default> { [] } else { [AllocErr] }
}
```

使用 `DefaultAllocator.default` 时，`DecideAllocErr` 求值为空错误行 `[]`，日常代码保持简洁并在 OOM 时中止；切换到 `ArenaAllocator` 或 `FixedBufferAllocator` 时，同一套容器接口自动返回 `!AllocErr`，要求调用方显式处理容量耗尽。在 x86-64 Linux 上，`SystemAllocator` 本身由零 `libc` 依赖的分级 slab 分配器（`MimAllocator`）直接构建在 `mmap`/`mremap` 之上。

### 硬件控制与编译期内存安全

底层布局与硬件原语直接内置在同一套类型系统中：字节/位级打包结构（`^attrs.packed.{byte,bit}`）、定宽与离散标签模式枚举、空位 niche 压缩可选值（如 4 字节的 `?WidgetId`）、`BitVec<N>` 位向量代数、`std.simd`、`^attrs.mem.volatile` 易失访存与 `^attrs.abi(.c)` C ABI 互操作。

内存安全则以零运行期开销在编译期完成验证。值默认按移动传递（`Once`，仿射资源模型），配合确定性逆序 `Drop`、部分移出、内存视图与可达性类型（`&src T`）。当容器借出绑定到其底层存储的指针——例如 `Graph.node_weight` 返回 `&graph.node_storage() ?*u32`——后续任何可能触发扩容重分配的操作都会在编译期使旧视图失效（[`packages/graph_kit/tests/stale/src/lib.fl`](packages/graph_kit/tests/stale/src/lib.fl)）：

```flurry
var graph = Graph<u32, u32>.new();
let a = graph.add_node(1u32);
let prior = node(graph.ref, a).unwrap(); -- &graph.node_storage() ?*u32
let _ = graph.add_node(2u32);            -- 可能导致节点存储扩容重分配
prior.*                                  -- 编译期报错 [E7302]
```

```text
[E7302] Error: use of invalidated memory view: backing storage of local `graph` may have been reallocated or killed
 15 │     let prior = node(graph.ref, a).unwrap();
    │                      ────┬──── memory view into local `graph` created here
 16 │     let _ = graph.add_node(2u32);
    │             ──────────┬───────── backing storage of local `graph` may be reallocated or cleared here
 17 │     prior.*
    │     ───┬─── backing storage of local `graph` may have been reallocated or killed
```

需要裸地址、系统调用或 FFI 时，Flurry 通过显式安全边界分层管理：`normal`（默认受检）、`unsafe`（显式隔离的底层块与函数）与 `verified`（机器可检的 `requires`/`ensures`/`decreases` 契约、自动边界证明及 [`formal/`](formal/README.md) 中的 Lean 4 形式化语义工件）可以在同一代码库中共存。

---

## 库设计示例

Flurry 的表达力在编写库时体现得最为直接。下面五个库全部来自 [`packages/`](packages/README.md)，依次展示偏特化、CMTT 分阶段代码构造、编译期反射、扩展调用、代数效应以及贯穿各层的类型化属性系统如何协作。

### 1. 偏特化能力与上层接口一致性（[`json_kit`](packages/json_kit/README.md)）

序列化库常见的难题是：既要维持统一简洁的上层协议，又要为基本类型、动态数组、内联短串和自定义解码器打通极致快路径。在 Flurry 中，任意 trait——无论是 `Clone`、`Copy`、`Eq`、`Hash`、`Debug` 这类基础值 trait，还是 `Serialize<format>`、`Deserialize<format>` 这类领域 trait——都可以定义一个或多个具名、可传参的 `derive fn` 派生策略（以及可选的默认派生器）。依托这一通用机制，[`ecosystem/serialization`](ecosystem/serialization/README.md) 定义按格式符号参数化的 trait 与带类型的字段属性（`^serialization.attrs.{rename,skip,skip_if_null}`），`json_kit` 则提供多种可自由选择的派生策略：

```flurry
use json_kit.{JsonString, deserialize_json, from_json, json_schema, serialize_json, without_allocation};
use serialization.{Deserialize, Schema, Serialize};
use std.prelude.*;

struct User {
    ^serialization.attrs.rename("user_id")
    pub id: u64,
    ^serialization.attrs.skip
    internal_token: u32,
    ^serialization.attrs.skip_if_null
    pub nickname: ?JsonString,
    pub name: JsonString,
}

derive Serialize<.json>.use(without_allocation) for User;
derive Deserialize<.json>.use(from_json) for User;
derive Schema<.json>.use(json_schema) for User;

struct StrictConfig { host: String, port: u16, addr: Address }
derive Serialize<.json>.use(serialize_json(.wrap_key = "config")) for StrictConfig;
derive Deserialize<.json>.use(deserialize_json(.deny_unknown_fields = true, .max_depth = 16usize)) for StrictConfig;
```

支撑这套统一上层接口的核心机制，是 Flurry 按结构精度分层的**偏特化能力**。在 [`packages/json_kit/src/codec.fl`](packages/json_kit/src/codec.fl) 中，一条通用的 **Precision 0** 兜底实现把*任意*实现了 Tier-2 `Deserialize<.json>`（或 `Serialize<.json>`）的用户类型桥接到 `json_kit` 内部的 `JsonDecode` / `JsonEncode` 管线；桥接内部还会进一步用编译期约束探测（`inline if T :- CursorDeserialize<...>`、`inline if T :- InPlaceDeserialize<...>`）为支持单遍游标、零 `sret` 原位写入 `MaybeUninit<Self>` 或批量解码的类型自动升级快路径：

```flurry
-- Precision 0 通用桥接：任意实现 Tier-2 `Deserialize<.json>` 的非指针类型
-- 都能自动接入 `JsonDecode`，无需改动任何上层调用接口。
impl JsonDecode for T
where
    T: Type,
    requires not Type.predicates.is_pointer(T),
    requires T :- Deserialize<.json>,
{
    fn decode_json_raw(reader: *JsonRawReader, depth: usize, max_depth: usize) -> &reader.* !DeserializeErr Self {
        inline if T :- CursorDeserialize<.json, JsonRawReader> {
            T.as(CursorDeserialize<.json, JsonRawReader>).deserialize_cursor(reader, DecodeBudget.at(depth, max_depth))
        } else {
            let budget = DecodeBudget.at(depth, max_depth);
            if T.as(Deserialize<.json>).try_deserialize_cursor(reader, budget)! is value? do {
                return value;
            }
            let saved_pos = unsafe { skip_ws_ptr(reader.position(), reader.end_ptr()) }
            decode_custom_deserialize_fallback(T, reader, saved_pos, depth, max_depth)
        }
    }

    fn decode_json_into(reader: *JsonRawReader, out: *Self, depth: usize, max_depth: usize) -> &reader.* !DeserializeErr void {
        inline if T :- InPlaceDeserialize<.json, JsonRawReader> {
            T.as(InPlaceDeserialize<.json, JsonRawReader>)
                .deserialize_into(reader, DecodeBudget.at(depth, max_depth), unsafe { out.cast_ptr(MaybeUninit<Self>) })
        } else {
            let val = Self.decode_json_raw(reader, depth, max_depth)!;
            unsafe { out.write_ptr(val); }
        }
    }
}

-- Precision 1 偏特化：`Vec<T>` 覆盖通用桥接，并在内部继续针对
-- `i64`、`f32`/`f64` 标量数组无感切入快路径。
impl JsonDecode for Vec<T, .A = A, .allocator = alloc>
where
    T: Type, requires T :- JsonDecode,
    A: Type, requires A :- Allocator, quote alloc: lift *A,
{
    fn decode_json_raw(reader: *JsonRawReader, depth: usize, max_depth: usize) -> &reader.* !DeserializeErr Self {
        ...
        inline if T == i64 { return decode_vec_i64_fast<A, alloc>(reader); }
        inline if T == f32 or T == f64 { return decode_vec_float<T, A, alloc>(reader, depth); }
        ...
    }
}
```

因为 Precision 1 实现（`bool`、`String`、`JsonString`、`JsonStr`、`?T`、`Vec<T>`、`Box<T>`）可以无冲突地覆盖 Precision 0 通用桥接，所有底层优化对上层接口都保持彻底透明。调用方永远只需要面对同一套 `from_json_str(T, text)` 与 `Serialize<.json>` / `Deserialize<.json>`，任意组合 `Vec<User>`、`?StrictConfig` 或自定义解码器；而在底层，`json_kit` 自动分派到 SIMD 数值扫描器、编译期 PEXT 完美哈希键表、`MaybeUninit<Self>` 批量原位解码或精确切片回退路径。

同时，调用方保留按类型和按字段定制取舍的自由：选 `without_allocation` 直接流式写出，选 `from_json` 单遍高速解码，或选 `deserialize_json(.deny_unknown_fields = true, .max_depth = 16usize)` 严格校验；按字段混用可变 `String`、23 字节无堆内联 `JsonString` 与零拷贝 `JsonStr`；并在不破坏上层协议的前提下接入 `ArenaAllocator` 或 `FixedBufferAllocator`。

---

### 2. CMTT 分阶段代码构造系统（[`regex_engine`](packages/regex_engine/)）

正则表达式常常迫使工程团队在慢速的运行期字节码虚拟机和外部源码生成脚本之间二选一。[`regex_engine`](packages/regex_engine/) 结合 Flurry 的 **CMTT（Contextual Modal Type Theory）分阶段代码构造系统**与 `TuplePatternView`，让静态正则直接在普通 `match` 分支里编译为带类型的单态化本地决策树，并在编译期推断出精确的捕获类型（必选分组为 `str`，可选分组为 `?str`；示例取自端到端测试 [`compiler/luna/tests/fcu_tuple_pattern_view_e2e.rs`](compiler/luna/tests/fcu_tuple_pattern_view_e2e.rs)）：

```flurry
use regex_engine.staged.RegexMatcher;

fn route_uri(uri: str) -> i32 {
    let matcher = RegexMatcher.new(uri);
    matcher match {
        (
            "(ssh)://([^@/?#]+)@([^:/?#]+):([0-9]+)(/[^?#]*)(?:[?]([^#]*))?",
            protocol, user, host, port, path, params,
        ) => {
            -- `protocol..path: str`；`params: ?str` 严格区分缺失（`null`）与空串（`""`）
            params match {
                q? => if q.is_empty() { 12i32 } else { 11i32 },
                null => 10i32,
            }
        },
        (
            "(https?)://([^:/?#]+)(?::([0-9]+))?(/[^?#]*)(?:[?]([^#]*))?",
            protocol, host, port, path, params,
        ) => {
            -- `port: ?str`、`params: ?str`
            if protocol == "https" and port.is_none() { 20i32 } else { 21i32 }
        },
        ("(\\d{4})-(\\d{2})-(\\d{2})", year, month, day) => 30i32,
        _ => 0i32,
    }
}

-- 嵌套子模式直接作用在编译期推导出的 `str` / `?str` 捕获类型上：
fn filter_pair(text: str) -> i32 {
    RegexMatcher.new(text) match {
        ("(a)(b)?", "a", "b"?) => 1i32,
        ("(a)(b)?", "a", null) => 2i32,
        _ => 0i32,
    }
}
```

非法正则语法、第 0 槽位传入非编译期常量字符串，或捕获组数量与元组模式元数不匹配，都会直接在编译期报错拦截。

在底层，[`packages/regex_engine/src/staged.fl`](packages/regex_engine/src/staged.fl) 为 `RegexMatcher` 实现 `TuplePatternView`，为每条 `match` 分支引述类型为 `< matcher: RegexMatcher |- ?RegexCaptureType(pattern) >` 的代码片段；而 [`packages/regex_engine/src/ct_codegen.fl`](packages/regex_engine/src/ct_codegen.fl) 则把自动机本身构造为带类型的 CMTT 片段——例如 `< frame: *TdfaFrame<K> |- ?u32 >`，含义是“在运行期作用域存在 `frame: *TdfaFrame<K>` 时求值为 `?u32` 的表达式”。`compile_tdfa_step` 不拼接无类型源码字符串，而是在编译期把正则确定化为带标签 DFA（TDFA），把基础转换如 `'(null)` 或 `'(frame.byte.* < pivot)` 引述为类型化片段，再把所有状态与字节转移边折叠为平衡的 `O(log S) × O(log E)` 决策树：

```flurry
-- packages/regex_engine/src/ct_codegen.fl
comptime fn compile_tdfa_step(pattern: str) -> < frame: *TdfaFrame<K> |- ?u32 > where K: usize {
    let plan = ct_compile_plan(pattern, .track_captures = true);
    if not plan.ok { compilation.err(plan.err_msg); }

    let none_u32: < frame: *TdfaFrame<K> |- ?u32 > = '(null);
    var state_codes: List<(< frame: *TdfaFrame<K> |- ?u32 >)> = [];
    var state_pivots: List<u32> = [];
    var s: u32 = 0u32;
    while s < plan.dfa_state_count {
        var edge_codes: List<(< frame: *TdfaFrame<K> |- ?u32 >)> = [];
        var edge_pivots: List<u8> = [];
        -- 将每条字节范围条件与捕获寄存器更新引述为带类型的代码片段...
        state_codes.push(fold_tdfa_byte_tree<K>(edge_codes, edge_pivots, none_u32));
        state_pivots.push(s);
        s += 1u32;
    }
    fold_tdfa_state_tree<K>(state_codes, state_pivots, none_u32)
}
```

随后在 [`packages/regex_engine/src/staged.fl`](packages/regex_engine/src/staged.fl) 的 `run_tdfa_whole` 中，运行期循环通过 `~[frame = frame]<step>` 与 `~[frame = frame]<finish>` 将本地 `frame` 绑定进代码片段并直接拼接展开。由于每一段代码在生成时就已按 `< frame: *TdfaFrame<K> |- ... >` 接受类型检查，拼接不会引入未绑定变量或类型错配，最终整棵分支树直接由后端优化为本地机器码：

```flurry
-- packages/regex_engine/src/staged.fl
fn run_tdfa_whole(input: str, comptime pattern: str) -> &input ?RegexCaptureType(pattern) {
    const K: usize = ct_plan_cap_slots(pattern);
    const step = compile_tdfa_step<K>(pattern);
    const finish = compile_tdfa_finish<K>(pattern);

    var storage = TdfaFrame<K>.new();
    let frame = storage.ref;
    while frame.position.* < input.len() {
        let b? = input.byte(frame.position.*.as(u64)) else { return null; }
        frame.byte.* = b;
        let next? = ~[frame = frame]<step> else { return null; }
        frame.state.* = next;
        frame.position.* += 1usize;
    }
    return null while not ~[frame = frame]<finish>;
    materialize_capture_tuple<K>(pattern, input, frame.cap_start, frame.cap_end, frame.cap_set)
}
```

同一个包内也给出了清晰的工程取舍：静态模式只需在编译期付出一次构造代价，运行期即可获得零堆分配本地匹配器、`&input` 零拷贝捕获切片以及精确的 `RegexCaptureType(pattern)` 元组（遇到如 `(a*)a` 这类需要回溯歧义语义的模式时，自动从 Tier-1 TDFA 切到单态化、最坏线性时间、免疫 ReDoS 的 Pike-NFA）；而来自运行期用户输入的动态模式则继续由 `Regex.compile(pat)` 处理。

---

### 3. 声明式命令行解析与类型化字段属性（[`cli_kit`](packages/cli_kit/README.md)）

在 `cli_kit` 中，定义命令行模式可以从带 [`ecosystem/cli`](ecosystem/cli/README.md) 属性标注的普通结构体开始：公开字段名默认作为长选项，`bool` 作为开关，`?T` 表示可选，`Vec<T>` 收集重复参数，字段默认值充当回退值，嵌套可选结构体则声明子命令：

```flurry
use cli_kit.Command;
use std.prelude.*;

struct Build {
    ^cli.attrs.short('j')
    pub jobs: u16 = 4u16,
    pub verbose: bool,
    pub output: ?String,
    ^cli.attrs.positional(0usize)
    pub files: Vec<String>,
}

struct Run {
    ^cli.attrs.positional(0usize)
    pub input: String,
    ^cli.attrs.forward
    pub args: Vec<String>,
}

struct Tool {
    ^cli.attrs.shared
    pub verbose: bool,
    ^cli.attrs.subcommand
    pub run: ?Run,
}

let build = Command<Build>.parse_line("-j8 --verbose a.fl b.fl")!;
let tool  = Command<Tool>.parse_line("run file.fl --verbose -- -x")!;
```

Flurry 的属性系统（`^expr`）会把每条标注求值为附着在声明或字段上的带类型编译期 `meta.Object`，无需无类型的文本或 token 宏解析。在 [`cli_kit/src/command.fl`](packages/cli_kit/src/command.fl) 中，`validate` 作为普通 `pure comptime fn` 遍历 `T.fields()`，直接读取 `f.attrs().get(.cli_short, char)` 或 `f.attrs().has_key(.cli_subcommand)`，在编译期通过 `meta.compilation.err(...)` 拦截非法短选项、重复选项名或非连续位置索引：

```flurry
pure comptime fn validate(T: Type) -> usize {
    let fields = T.fields();
    var count = 0usize;
    for i in 0..fields.len() {
        let f = fields[i];
        let attr = f.attrs();
        if attr.get(.cli_short, char) is short? do {
            if short.as(u32) > 127u32 or short == '-' or short == '=' {
                meta.compilation.err("expected an ASCII short option")
            }
        }
        if attr.has_key(.cli_subcommand) and not Type.predicates.is_optional(f.Type()) {
            meta.compilation.err("subcommands require optional records")
        }
    }
    count
}
```

运行期解码则用 `meta.StructInit<T>` 与 `inline for` 静态遍历 `T.fields()` 逐字段构造结构体——子命令走 `Child` 递归，`?T`/`Vec<T>` 走 `inline if F :- Argument`，标量走 `ArgValue<.gnu>` 或 `FromStr`，缺失项回退到 `f.default_entry()`。由于属性模式定义在 Tier-2 `ecosystem/cli`，数据结构只需标注一次元数据，不必绑定到某一家解析引擎；若程序需要运行期组装子命令树或多级路由（如 `luna` 自身），`cli_kit` 也提供 `CommandTree<Action>` 与 `CommandSpec`，并支持用 `tree.options(node, T)` 把强类型选项结构体挂载到动态节点上混合使用。

---

### 4. 编译期检查 SQL 与类型生成查询（[`sql_kit`](packages/sql_kit/README.md)）

数据库库常在原始 SQL 字符串（参数拼写错到运行期才暴露）与重型 ORM（隐藏运行期分配与僵化返回类型）之间摇摆。[`sql_kit`](packages/sql_kit/README.md) 结合扩展调用、编译期字符串扫描、`^database.attrs.column("alias")` 字段属性与 `meta.StructBuilder` 类型合成，在一个包内平滑提供四层入口：

```flurry
use sql_kit as sql;
use std.prelude.*;

struct Person {
    pub id: i64,
    ^database.attrs.column("full_name")
    pub name: String,
    pub email: ?String,
}
struct Sale { pub person: i64, pub amount: i64 }

-- 1. 静态 SQL：编译期核对 `:name` 槽位与 `{ ... }` 记录
let person = db.one { Person, "SELECT * FROM people WHERE id = :id", id: 42i64 }!;

-- 2. 基于声明式 Schema 的强类型表构建器
const App = sql.Schema { people: Person }
let page = conn.tables(App).people.all {
    id: sql.ge(1),
    name: sql.like("A%"),
    email: sql.is_null(),
    sql.order_by { sql.desc(.name), sql.asc(.id) },
    sql.limit(20),
}!;

-- 3. 编译期 SQL 投影：校验连接与分组规则，并直接合成结果行结构体类型
const p = sql.relation(Person, "people", .alias = "p");
const s = sql.relation(Sale, "sales", .alias = "s");

const Ranking = sql.Select {
    sql.from(p),
    sql.left_join(s, s.col(.person).eq_col(p.col(.id))),
    sql.select {
        customer: p.col(.name),
        total: sql.sum(s.col(.amount)),
        sales: sql.count(),
    },
    sql.filter { s.col(.amount).ge(.minimum) },
    sql.group_by { p.col(.id), p.col(.name) },
    sql.take_rows(.max_rows),
}

let rows = Ranking.all { conn.ref, minimum: 5, max_rows: 10 }!;
```

在 [`sql_kit/src/plan.fl`](packages/sql_kit/src/plan.fl) 中，`comptime fn parameters(sql: str)` 在特化期扫描静态 SQL 字符串（自动跳过 `--` / `/* ... */` 注释与引号内容），把提取出的 `:name` 槽位与 `{ ... }` 匿名记录逐一比对，漏传或多传都在编译期报错，运行期执行零分配的参数绑定计划。

而 `sql.Select` 在 [`sql_kit/src/projection.fl`](packages/sql_kit/src/projection.fl) 中是一个返回 `Type` 的 `pure comptime fn`：它读取各结构体的 `^database.attrs.column` 映射，校验表别名、连接列类型与 `GROUP BY` / `HAVING` 规则，自动把 `left_join` 右侧列提升为 `?T`，用 `meta.StructBuilder` 构造出新的结果行结构体并返回 `Query<b.Build(), sql>`：

```flurry
comptime fn Projected(e: Expr, nullable: meta.List<str>) -> Type {
    if known(nullable, e.source) and not Type.predicates.is_optional(e.ty) { ?e.ty } else { e.ty }
}

pub pure comptime fn Select(...parts: meta.List<Clause>) -> Type {
    -- 编译期折叠并校验 FROM / JOIN / WHERE / GROUP BY / HAVING / ORDER BY / LIMIT...
    var projection = "";
    var b = meta.StructBuilder.new(.name = meta.str_to_symbol(row_name));
    for alias in fields.keys() {
        let e? = fields.get(alias, Expr) else { meta.compilation.err("expected a SQL expression") }
        if (aggregated or grouped.len() > 0) and not e.aggregate and not known(grouped, e.sql) {
            meta.compilation.err("projection requires a grouping key")
        }
        b.add_field(alias, Projected(e, nullable));
        let sep = if projection.is_empty() { "SELECT " } else { ", " }
        projection = concat(projection, sep, e.sql, " AS ", quoted(meta.symbol_to_str(alias)));
    }
    let sql = concat(projection, source, condition, grouping, post, ordering, take, skip);
    Query<b.Build(), sql>
}
```

四层入口把成本摊在明面上：静态 SQL 无临时缓冲分配；扩展表调用以极小临时缓冲换取流式 CRUD、编译期字段检查与 `if_present` 裁剪；`sql.Select` 在编译期同时生成 SQL 文本与精确的结果结构体（还可通过 `Ranking.subquery("ranked")` 继续作为子查询组合）；运行期拼接的 SQL 则保留 `dynamic`。结果消费同样提供明确分工：`rows` 解码出可脱离游标存活的所有权对象，而 `views` 直接按步借用 SQLite 内部文本与字节缓冲，不产生逐行字符串分配，依靠 Flurry 的 `nonescaping_args` 契约静态阻止借用视图逃逸出回调：

```flurry
struct PersonView { pub id: i64, pub name: str, pub email: ?str }

let people = db.views { PersonView, "SELECT id, name, email FROM people ORDER BY id" }!;
people.each(inspect)!; -- 回调受 `nonescaping_args` 静态校验
```

---

### 5. 声明式 UI、效应属性与协程组件（[`silver_gui`](packages/silver_gui/) 与 [`silver_widgets`](packages/silver_widgets/README.md)）

在 [`silver_gui`](packages/silver_gui/) 中，声明式组件树直接就是普通的 Flurry 表达式，配合自定义单位字面量与环境主题注入：

```flurry
fn build_dashboard_view(title: str, progress_val: f32, show_badge: bool, spring_slot: u32) -> #[theme_ctx] UiNode {
    vbox {
        padding: 12.0f32,
        gap: 10.0f32,
        width: 320px,
        height: 200px,
        panel {
            padding: 12.0f32,
            gap: 8.0f32,
            label { title, font_px: 16u16, tag: 10u32 }#,
            show_if(show_badge, label { "Vulkan-First", font_px: 12u16, tag: 11u32 }#),
            progress { progress_val, width: 260px, height: 10px, tag: 12u32 }#,
        }#,
        hbox {
            gap: 10.0f32,
            align_items: AlignItems.center,
            button { "Deploy", tag: 101u32, spring_slot: spring_slot }#,
            button { "Cancel", tag: 102u32 }#,
            spacer(),
        },
    }
}

-- 在根节点一次性注入主题上下文，无需逐层透传参数：
let view = build_dashboard_view("Silver GUI", 0.72f32, true, spring)# {
    theme_ctx() => dark,
}
```

这里的 `vbox`、`hbox`、`panel`、`label`、`button` 全部是普通函数而非宏。在 [`silver_gui/src/dsl.fl`](packages/silver_gui/src/dsl.fl) 中，每个组件接收子项变参收集器（`VariadicCollector`）与扩展属性收集器（`ExtendedVariadicCollector`）。当调用方写出 `vbox { padding: 12.0f32, width: 320px, ... }` 时，编译器把具名属性收集为匿名记录类型 `Ps`，`WidgetProps<kind>` 在编译期反射 `Ps`——把与组件不匹配的属性（如在 `vbox` 上写 `grid_cols` 或在非文本组件上写 `font_px`）直接拦截为精准的编译期错误，并把合法属性写入扁平的 `UiProps` / `LayoutStyle` 字段，运行期没有属性哈希表也没有字符串键查找：

```flurry
pub fn vbox(...children: UiChildren, ...props: WidgetProps<.vbox>) -> &children UiNode {
    var p = props.props;
    p.style.mode = LayoutMode.flex;
    p.style.direction = FlexDirection.column;
    UiNode { projection: null, decoration: null, kind: UiNodeKind.container, props: p, text: String.new(), children: children.items }
}

impl ExtendedVariadicCollector for WidgetProps<kind> where kind: Symbol {
    fn extended_variadic_collect(_tmp: *Tmp<Ps>, properties: Ps) -> Self where Ps {
        var p = UiProps.default();
        const names = meta.reflection.record_field_names(Ps);
        inline for i in 0..names.len() {
            const key: Symbol = names[i];
            inline if key == .grid_cols and kind != .grid {
                meta.compilation.err("grid_cols requires a grid")
            }
            inline if (key == .font_px or key == .color) and kind != .label and kind != .button {
                meta.compilation.err("text properties require a label or button")
            }
            -- 在编译期直接分派并写入扁平的 `UiProps` / `LayoutStyle` 字段。
        }
        WidgetProps<kind> { props: p }
    }
}
```

Silver 的其余部分也展示了 Flurry 的属性系统如何从领域元数据（`^cli.attrs.*`、`^serialization.attrs.*`、`^database.attrs.*`）自然延伸到编译器执行语义（`^attrs.layout.*`、`^attrs.effects.*`）：环境主题标注为 `^attrs.effects.direct_passing pub effect theme_ctx() -> Theme;`，指示编译器直接沿调用栈传递主题、不产生任何 continuation 捕获开销；`320px` 与 `10px` 是普通的 `LiteralInto` 单位转换；栈上响应式状态（`State<T>.new(initial, slot, mask) -> &initial &mask Self`）通过可达性类型绑定到 64 位 `DirtyMask`，同一帧内的多次写入自动合并为单次布局与重绘。

只有当组件确实需要多阶段挂起与恢复——例如拖拽控制器、多阶段手势或有状态组件生命周期——Silver 才启用单次可恢复代数效应（`#widget_wait`），把事件驱动状态机还原为直观的顺序循环，同时在组件卸载时由确定性 RAII `Drop` 自动清理资源（[`silver_gui/src/tests.fl`](packages/silver_gui/src/tests.fl)）：

```flurry
fn widget_with_raii_guard(dropped_flag: *bool, clicks: *u32) -> #widget_wait CoroutineStep {
    let _guard = UnmountProbe { dropped_flag: dropped_flag }
    while true {
        pull_event()# match {
            .click => clicks.* = clicks.* + 1u32,
            .unmount => return CoroutineStep.done,
            _ => {},
        }
    }
    CoroutineStep.done
}
```

---

## 全栈可编程性

上面五个库集中运用了调用协议、偏特化、反射、编译期类型与 CMTT，而它们共同处在 Flurry 刻意设计的全栈可编程架构之中——从前端表面语法一直贯通到底层目标管线，不同需求各得其所：

| 层次 | Flurry 机制 | 适用场景 |
|---|---|---|
| **前端语法层** | **模板宏**与**构造宏**（AST、PEG 文法、token 流、原始源码） | 扩展表面语法，嵌入超出函数调用/记录形状的领域文法 |
| **调用、属性与字面量协议层** | `VariadicCollector`、`ExtendedVariadicCollector`、`LiteralInto`、`case` 模式视图、具名默认值、类型化 `^attrs.*` 与领域属性 | 声明式组件树、查询与 CLI 模式、自定义字面量单位、编译器语义标注、保留完整类型推导的流畅 API |
| **语义与类型元编程层** | `comptime fn`、依赖参数、PTC 阶段化分析、结构偏特化、反射、`StructBuilder` / `StructInit`、可插拔 `derive fn`（基于两级类型论） | 编译期校验、动态类型合成、格式串校验、无感快路径特化，以及在共享 Tier-2 协议上竞争的 Tier-3 派生策略 |
| **分阶段代码生成层** | **CMTT**（`<ctx \|- T>`）带类型的表达式、模式与分支代码片段 | 将自动机、正则引擎与解析器特化为带类型保证的本地代码 |
| **优化与后端管线层** | `pattern enum`、`BitVec<N>`、代数程序合成、**流水线映射（pipeline projection）** | 向优化器暴露领域结构，或面向专用硬件与自定义编译管线生成代码 |

---

## 快速开始

### 环境要求

- **Rust（nightly）**：Stage-0 工具链使用 Rust 2024 edition（见 [`Cargo.toml`](Cargo.toml)）。
- **LLVM**：原生构建与原生 `luna test` 会在进程内动态加载 `libLLVM`（或回退到 `llvm-as` / `opt` / `llc` 与系统链接器）。前端检查（`luna check`）、格式化（`luna fmt`）与 `luna lsp` 不依赖 LLVM。
- **Python 3** *(可选)*：用于运行 `development/` 与 `demos/` 下的辅助及基准脚本。

### 构建 `luna`

```sh
cargo build --release -p luna
```

或使用仓库封装脚本（独立 Cargo 缓存，产物位于 `target/cargo/release/luna`）：

```sh
python3 -B development/cargo.py build --release -p luna
```

### 上手体验

```sh
# 1. 结合六个内置 sysroot 包类型检查并运行示例
./target/release/luna check development/examples/host-println.fl --sysroot library
./target/release/luna run development/examples/host-println.fl --sysroot library

# 2. 运行编译期 StructBuilder 反射原生测试
./target/release/luna test development/examples/sysroot-edited-struct.fl --sysroot library

# 3. 运行 flurry-infra 工作区中的包测试套件
./target/release/luna test packages -p cli_kit
./target/release/luna test packages -p regex_engine

# 4. 格式化源码、查看 IR，或启动语言/代理服务
./target/release/luna fmt --emit stdout development/examples/host-println.fl
./target/release/luna dump development/examples/host-println.fl --sysroot library --emit iir
./target/release/luna lsp --stdio --sysroot library
./target/release/luna mcp --stdio --sysroot library
```

*（若通过 `development/cargo.py` 构建，将命令中的 `./target/release/luna` 替换为 `./target/cargo/release/luna` 即可。）*

### 编辑器配置（VS Code 与 Tree-sitter）

官方 VS Code 插件（[`eco/vscode-flurry`](eco/vscode-flurry/README.md)）由 `luna lsp` 驱动，提供完整的 TextMate 语法高亮、语义着色、实时诊断、跳转定义、查找引用、重命名（`F2`）、悬停文档、代码补全、代码片段与保存时格式化。插件内置零外部依赖的 Node.js JSON-RPC 客户端，**无需执行 `npm install`**。

1. **构建 `luna`**（在仓库根目录执行）：
   ```sh
   cargo build --release -p luna
   # 或使用仓库封装脚本（产物位于 target/cargo/release/luna）：
   python3 -B development/cargo.py build --release -p luna
   ```

2. **本地安装到 VS Code**（软链至 `~/.vscode/extensions/` 后重载窗口）：
   ```sh
   ln -sfn "$(pwd)/eco/vscode-flurry" ~/.vscode/extensions/flurry-lang.vscode-flurry-0.2.1
   ```
   也可以不建立软链，直接以扩展开发宿主启动：
   ```sh
   code --extensionDevelopmentPath="$(pwd)/eco/vscode-flurry" "$(pwd)"
   ```

3. **配置 `settings.json`** *（可选——留空时插件会自动探测 `target/cargo/{release,debug}`、`target/{release,debug}`、`PATH` 中的 `luna` 以及仓库 `library/` 目录）*：
   ```json
   {
     "flurry.anar.enable": true,
     "flurry.anar.path": "/absolute/path/to/luna/target/release/luna",
     "flurry.anar.sysroot": "/absolute/path/to/luna/library",
     "flurry.format.enable": true
   }
   ```
   若要切换为纯 Flurry 自举编译器 Neo 驱动 LSP，可先构建 `compiler-neo/luna` 再将 `flurry.anar.path` 指向该可执行文件（详见 [`eco/vscode-flurry/README.md`](eco/vscode-flurry/README.md)）。随时可用以下命令验证插件与 `luna lsp` 的实时握手：
   ```sh
   LUNA_BIN=./target/release/luna node eco/vscode-flurry/test/smoke_test.js
   ```

若使用 Neovim、Helix、Zed 或 Emacs，[`eco/tree-sitter-flurry`](eco/tree-sitter-flurry/README.md) 提供了完整的 Tree-sitter 语法定义及高亮/缩进/折叠/标签查询文件。

### 命令概览

运行 `luna --help` 或 `luna <command> --help` 查看完整选项与示例。

| 分组 | 子命令 | 用途 |
|---|---|---|
| **构建与运行** | `check`、`build`、`run`、`test`、`comptime` | 类型检查、构建可执行文件/目标文件/bitcode、直接运行、执行原生或参考测试、调用 `comptime fn` |
| **包与工作区** | `new`、`init`、`add`、`tree`、`lock`、`metadata`、`clean` | 创建与管理包/工作区（`package.fl`）、锁文件（`luna.lock`）、依赖树与缓存 |
| **检视与重构** | `outline`、`query`、`inspect`、`expand`、`explain`、`eval`、`refactor`、`dump`、`demangle`、`symbolize` | 查询符号/类型/实现、检视验证摘要、宏展开、解释诊断码、跨文件重构，以及转储 AST/HIR/IIR/LLVM/汇编 |
| **格式化与服务** | `fmt`、`lsp`、`mcp` | 源码格式化（支持 `flurryfmt.fl` 与 `--%` 指令）、LSP 3.17 编辑器支持与 Model Context Protocol 服务 |

---

## 仓库结构

本仓库包含超过一百万行 Flurry 源码，覆盖标准库、协议层、基础设施库、独立应用与自举编译器。

| 目录 | 说明 |
|---|---|
| [`compiler/`](compiler/) | Rust 实现的 Stage-0 `luna` 编译器与工具链（27 个 crate：前端、FCU 推导/编译期/验证、IIR、代码生成、格式化、LSP 与 CLI） |
| [`compiler-neo/`](compiler-neo/README.md) | 纯 Flurry 实现的自举编译器 `luna`（26 包无环 DAG，包含原生优化/链接管线与 LLVM 后端适配层） |
| [`library/`](library/README.md) | 6 个内置 sysroot 包（`builtin`、`meta`、`attrs`、`build`、`std`、`verification`）及语言项绑定表 [`language-items.conf`](library/language-items.conf) |
| [`ecosystem/`](ecosystem/README.md) | 27 个官方 Tier-2 薄协议包（`lang.flurry.*`：序列化、HTTP、异步运行时、数据库、密码学、张量、FFI/插件 ABI 等） |
| [`packages/`](packages/README.md) | `flurry-infra` 工作区下的 99 个 Tier-3 基础设施与通用库包（`json_kit`、`regex_engine`、`cli_kit`、`sql_kit`、`silver_*`、Arena、驻留池、诊断渲染、解析器、图与数据流、LLVM/目标文件/DWARF 工具集等） |
| [`demos/`](demos/README.md) | 5 个独立命令行语料应用（`freight`、`rollup`、`relief`、`folio`、`catalog`）与 [`demos/silver/`](demos/README.md#silver-gui-桌面示例) 下的 9 个 Silver GUI 桌面示例 |
| [`eco/`](eco/README.md) | 编辑器生态工具：Tree-sitter 语法（[`tree-sitter-flurry`](eco/tree-sitter-flurry/README.md)）与 VS Code 插件（[`vscode-flurry`](eco/vscode-flurry/README.md)） |
| [`formal/`](formal/README.md) | Lean 4 形式化语义、验证条件模型与证明重放工件 |
| [`docs/`](docs/README.md) 与 [`i18n/zh-CN/docs/`](i18n/zh-CN/docs/README.md) | 中英双语 Flurry 语言规范、编译器架构、程序合成与工程风格指南 |
| [`tutorial/`](tutorial/README.md) 与 [`i18n/zh-CN/tutorial/`](i18n/zh-CN/tutorial/README.md) | 按五层心智模型（L0–L4）组织的 32 章中英双语 Flurry 语言教程 |
| [`tests/`](tests/language/README.md) 与 [`development/`](development/README.md) | 语言、自举与分配器回归测试套件、可运行示例与开发自动化脚本 |

---

## 文档与学习路径

- **语言教程（32 章双语）**：[`i18n/zh-CN/tutorial/README.md`](i18n/zh-CN/tutorial/README.md)（[English](tutorial/README.md)）
- **语言规范**：[`i18n/zh-CN/docs/README.md`](i18n/zh-CN/docs/README.md)（[English](docs/README.md)）· [`i18n/zh-CN/docs/introduction.md`](i18n/zh-CN/docs/introduction.md)
- **内置包与三层生态**：[`library/README.md`](library/README.md) · [`library/STRUCTURE.md`](library/STRUCTURE.md) · [`ecosystem/README.md`](ecosystem/README.md) · [`packages/README.md`](packages/README.md)
- **自举编译器与应用语料**：[`compiler-neo/README.md`](compiler-neo/README.md) · [`demos/README.md`](demos/README.md)
- **形式化语义与编辑器工具**：[`formal/README.md`](formal/README.md) · [`eco/README.md`](eco/README.md)
- **编译器实现与开发说明**：[`development/README.md`](development/README.md)

---

## 许可证与致谢

本项目采用 **Mozilla Public License Version 2.0 (MPL-2.0)** 许可，详见 [`LICENSE`](LICENSE)。

第三方依赖、外部规范与 ABI 引用、衍生数据表以及公开算法与论文来源，详见 [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md)。

---

## 项目状态说明

- **平台支持**：目前仅在 **x86_64 Linux**（`x86_64-linux-gnu`）上经过测试，其余架构与操作系统尚未测试或支持。
- **研究性质**：Flurry 与 `luna` 仍处于活跃的**研究与实验阶段**，语言语义、标准库接口、编译器实现及产物格式均可能发生变更，**请勿用于生产环境**。
- **欢迎反馈**：非常欢迎外部反馈、问题报告、最小复现用例与设计讨论。
