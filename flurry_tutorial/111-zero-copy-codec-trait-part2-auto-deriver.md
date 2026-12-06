# Flurry 演进手记 (111)：设计零拷贝序列化 Trait（二）：利用结构反射与 derive fn 自动生成编解码实现

在上一篇（三部曲之一）中，我们设计好了支持多协议（`format: Symbol`）、零拷贝流式读写（`builtin.fmt.ByteWriter` / `std.io.Reader`）以及定宽元数据的 `Encode` 与 `Decode` 接口。

但是，当我们面对网关工程里成百上千个传感器数据包结构体时，一个新的核心问题浮出水面：
如果每个结构体都要程序员手写一遍 `impl Encode<.binary> for SensorFrame`，非但枯燥乏味，而且一旦后续有人给 `SensorFrame` 新增了一个字段 `crc: u32`，却忘了去更新手写的 `encode_to` 方法，线上就会出现静默丢字段的严重协议 Bug。

在 Rust 中，你会写 `#[derive(Serialize, Deserialize)]`——但要编写那个派生宏，你得新建一个独立的 `proc-macro` crate，引入 `syn` 和 `quote` 把源码当成原始 Token 字符串流来拼接；更糟糕的是，一个接口只能绑死唯一一个名叫 `Serialize` 的派生宏，如果你想对同一个接口提供“按字段顺序紧凑编码（`compact_binary`）”和“带魔数前缀编码（`magic_prefixed`）”两种各异的生成策略，标准 `#[derive]` 就只能干瞪眼，逼你发明一堆稀奇古怪的属性标签。

而在 Flurry 中，派生器（Deriver）不是脱离类型系统的黑盒文本宏，而是语言一等公民的 **`derive fn`（派生策略函数）**。
- 它直接写在普通模块里，用 **`^attrs.derivation.default`** 标记默认策略；
- 它支持用 **`derive Encode<.binary>.use(strategy) for Type;`** 显式切换不同生成策略，甚至向策略直接传递编译期参数；
- 最重要的是：**它生成出来的产物会维持原貌地进入编译器普通的 `impl` 全套契约与一致性（Coherence）检查流水线。**

今天作为三部曲的第二篇，我们就来结合 Flurry 的类型反射（`Type.size_of`、`meta.reflection.struct_field_names`、`meta.reflection.struct_field_types` 与 `meta.structs.field_ptr`）与 `derive fn`，为我们的零拷贝编解码器装上自动派生的翅膀。

---

## 手写 100 个 `impl Encode` 的脆弱与文本宏的黑盒陷阱

先看看如果我们手写一个包含两个字段的 `SamplePair` 编码实现：

```flurry
use builtin.fmt.ByteWriter;

trait Encode
where format: Symbol
{
    assoc is_fixed_size: bool = false;
    assoc wire_size: usize = 0usize;

    fn encode_to(*self, sink: *W) -> !W.as(ByteWriter).Err void
    where W :- ByteWriter;
}

impl Encode<.binary> for u32 {
    assoc is_fixed_size: bool = true;
    assoc wire_size: usize = 4usize;

    fn encode_to(*self, sink: *W) -> !W.as(ByteWriter).Err void
    where W :- ByteWriter
    {
        let bv = self.*'bitvec;
        sink.write_byte(bv[0..8].as(u8))!;
        sink.write_byte(bv[8..16].as(u8))!;
        sink.write_byte(bv[16..24].as(u8))!;
        sink.write_byte(bv[24..32].as(u8))!;
    }
}

struct SamplePair {
    first: u32,
    second: u32,
}

-- 💭 传统手写之痛：
-- 每定义一个新结构体，就要把这段模板代码抄一遍；
-- 字段一旦增删，手写的 wire_size 和 encode_to 容易与真实结构体脱节。
impl Encode<.binary> for SamplePair {
    assoc is_fixed_size: bool = true;
    assoc wire_size: usize = 8usize;

    fn encode_to(*self, sink: *W) -> !W.as(ByteWriter).Err void
    where W :- ByteWriter
    {
        self.first.as(Encode<.binary>).encode_to(sink)!;
        self.second.as(Encode<.binary>).encode_to(sink)!;
    }
}
```

我们真正想要的是：**定义一种可复用的构造策略（Strategy），让编译器观察目标类型 `Self` 的结构与布局，自动为我们合成这份 `impl`。**

---

## 认识 `derive fn` 与 `.use(strategy)`——一等公民的派生策略

在深入字段反射之前，我们先通过 `docs/traits/derivation.md` 掌握 Flurry 派生系统的核心骨架。
在 Flurry 中，定义派生策略和调用派生策略有着清晰明确的语法分工：

```
+-------------------------------------------------------------------------+
|  Flurry 的 derive fn 策略与产物检查流水线                      |
|                                                                         |
|  【定义端：编写派生策略 derive fn】                                     |
|    • 默认策略：`^attrs.derivation.default derive fn default_strat ...`  |
|    • 具名策略：`derive fn custom_strat(param: u8) for TraitExpr { ... }`|
|                                                                         |
|  【使用端：应用策略生成 impl】                                          |
|    • 使用默认策略：`derive TraitExpr for MyStruct;`                     |
|    • 显式指定策略：`derive TraitExpr.use(custom_strat(0xAA)) for MyStruct;`|
|                                                                         |
|  【编译器验证流水线（不会给生成代码开后门）】                           |
|    在编译期执行 derive fn ──► 产出候选 impl ──► 执行全套普通 impl 检查：|
|    (1) 包归属 (Coherence)   (2) 重叠冲突检查   (3) 关联项与方法契约检查 |
+-------------------------------------------------------------------------+
```

来看一段完整、可运行的实战代码：我们借助标准元编程库 `meta.reflection.struct_field_types` / `meta.reflection.struct_field_names` 与 `meta.structs.field_ptr`，为 `Encode<.binary>` 同时编写默认的紧凑编码策略 `compact_binary` 与带编译期魔数前缀的具名策略 `magic_prefixed(magic: u8)`，并在真实测试中校验紧凑帧长与写入字节数：

```flurry
use std.prelude.*;
use builtin.fmt.ByteWriter;

trait Encode
where format: Symbol
{
    assoc is_fixed_size: bool = false;
    assoc wire_size: usize = 0usize;

    fn encoded_len(*self) -> usize {
        Self.as(Encode<format>).wire_size
    }

    fn encode_to(*self, sink: *W) -> !W.as(ByteWriter).Err void
    where W :- ByteWriter;
}

impl Encode<.binary> for u8 {
    assoc is_fixed_size: bool = true;
    assoc wire_size: usize = 1usize;

    fn encode_to(*self, sink: *W) -> !W.as(ByteWriter).Err void
    where W :- ByteWriter
    {
        sink.write_byte(self.*)!;
    }
}

impl Encode<.binary> for u32 {
    assoc is_fixed_size: bool = true;
    assoc wire_size: usize = 4usize;

    fn encode_to(*self, sink: *W) -> !W.as(ByteWriter).Err void
    where W :- ByteWriter
    {
        let bv = self.*'bitvec;
        sink.write_byte(bv[0..8].as(u8))!;
        sink.write_byte(bv[8..16].as(u8))!;
        sink.write_byte(bv[16..24].as(u8))!;
        sink.write_byte(bv[24..32].as(u8))!;
    }
}

pure comptime fn field_is_fixed() -> bool
where F :- Encode<.binary>
{
    F.as(Encode<.binary>).is_fixed_size
}

pure comptime fn field_wire_size() -> usize
where F :- Encode<.binary>
{
    F.as(Encode<.binary>).wire_size
}

-- 辅助编译期纯函数：通过结构反射检查所有字段是否均为定宽编码
pure comptime fn struct_is_fixed_binary() -> bool
where T, requires Type.predicates.is_struct(T)
{
    const TYPES = meta.reflection.struct_field_types(T);
    var fixed = true;
    inline for i in 0..TYPES.length() {
        const FT: Type = TYPES[i];
        fixed = fixed and field_is_fixed<FT>();
    }
    fixed
}

-- 辅助编译期纯函数：累加每个字段的紧凑编码长度 wire_size。
-- 注意：这里不能写 Type.size_of(T)，因为 struct 的内存大小包含对齐 Padding，
-- 有别于各个字段紧凑编码长度（wire_size）的和。
pure comptime fn struct_wire_size_binary() -> usize
where T, requires Type.predicates.is_struct(T)
{
    const TYPES = meta.reflection.struct_field_types(T);
    var total: usize = 0usize;
    inline for i in 0..TYPES.length() {
        const FT: Type = TYPES[i];
        total = total + field_wire_size<FT>();
    }
    total
}

-- 策略 1：标记为 Encode<.binary> 的默认派生策略
^attrs.derivation.default
derive fn compact_binary for Encode<.binary>
where requires Type.predicates.is_struct(Self)
{
    assoc is_fixed_size: bool = struct_is_fixed_binary<Self>();
    assoc wire_size: usize = struct_wire_size_binary<Self>();

    fn encode_to(*self, sink: *W) -> !W.as(ByteWriter).Err void
    where W :- ByteWriter
    {
        -- 利用 meta.reflection.struct_field_names 与 inline for 编译期展开，
        -- 通过 meta.structs.field_ptr(self, sym) 零拷贝获取字段指针并调用 encode_to。
        const NAMES = meta.reflection.struct_field_names(Self);
        inline for i in 0..NAMES.length() {
            const sym: Symbol = NAMES[i];
            inline if Type.predicates.has_field(Self, sym) {
                meta.structs.field_ptr(self, sym).as(Encode<.binary>).encode_to(sink)!;
            }
        }
    }
}

-- 策略 2：带编译期参数 magic: u8 的具名派生策略。
-- 注意：magic 是生成器的编译期输入，不会变成生成的 encode_to 方法的运行时参数。
derive fn magic_prefixed(magic: u8) for Encode<.binary>
where requires Type.predicates.is_struct(Self)
{
    assoc is_fixed_size: bool = struct_is_fixed_binary<Self>();
    assoc wire_size: usize = 1usize + struct_wire_size_binary<Self>();

    fn encode_to(*self, sink: *W) -> !W.as(ByteWriter).Err void
    where W :- ByteWriter
    {
        -- 先写入编译期固化的魔数头标 magic，再按结构反射编码各个字段
        sink.write_byte(magic)!;
        const NAMES = meta.reflection.struct_field_names(Self);
        inline for i in 0..NAMES.length() {
            const sym: Symbol = NAMES[i];
            inline if Type.predicates.has_field(Self, sym) {
                meta.structs.field_ptr(self, sym).as(Encode<.binary>).encode_to(sink)!;
            }
        }
    }
}

struct RawTelemetry {
    tag: u8,
    pressure: u32,
}

struct FramedCommand {
    opcode: u32,
}

-- 1. 省略 .use(...)，自动匹配 ^attrs.derivation.default 的 compact_binary 策略。
derive Encode<.binary> for RawTelemetry;

-- 2. 用 .use(magic_prefixed(0xFEu8)) 显式选择带魔数前缀的策略。
derive Encode<.binary>.use(magic_prefixed(0xFEu8)) for FramedCommand;

enum SinkFullErr {
    BufferFull(usize),
}

struct FixedSink {
    written: usize,
    capacity: usize,
}

impl ByteWriter for FixedSink {
    assoc Err: Type = SinkFullErr;

    fn write_byte(*self, _byte: u8) -> !SinkFullErr void {
        if self.written.* < self.capacity.* {
            self.written.* = self.written.* + 1usize;
        } else {
            error SinkFullErr.BufferFull(self.capacity.*)
        }
    }
}

test {
    -- RawTelemetry 在内存中因 u32 对齐占 8 字节，但逐字段编码的 wire_size 为 1 + 4 = 5 字节
    assumes Type.size_of(RawTelemetry) == 8usize;
    assumes RawTelemetry.as(Encode<.binary>).wire_size == 5usize;
    assumes FramedCommand.as(Encode<.binary>).wire_size == 5usize;

    var sink = FixedSink { written: 0usize, capacity: 16usize }
    let telemetry = RawTelemetry { tag: 1u8, pressure: 42u32 }
    let command = FramedCommand { opcode: 99u32 }

    let ok1 = telemetry.encode_to<.binary>(sink.ref) match {
        _! => true,
        error _ => false,
    }
    let ok2 = command.encode_to<.binary>(sink.ref) match {
        _! => true,
        error _ => false,
    }
    if not ok1 or not ok2 or sink.written != 10usize {
        std.process.panic("derived binary encode failed");
    }
    println("written {} bytes", sink.written);
}
```

> **💡 核心心智模型：生成逻辑在编译期跑 $\neq$ 生成的方法是编译期方法。**
> 请注意 `docs/traits/derivation.md` 强调的关键边界：
> - `derive fn` 本身的生成逻辑是在编译期运行的（比如计算 `1usize + struct_wire_size_binary<Self>()`，把 `magic: u8` 固化进方法体）；
> - 但只要你写的是普通的 `derive Encode<.binary> for FramedCommand;`，它生成出来的 `encode_to` **依然是正宗的运行时（Runtime Phase）方法**。调用 `command.encode_to<.binary>(sink.ref)` 时也无需再传一遍 `magic` 参数。（注：如果你需要生成编译期相的 Trait 实现，则使用 `comptime derive`，我们将在下一篇揭晓。）

---

## 深入类型反射与布局（`Type.size_of` / `meta.reflection`）的分层智慧

仔细观察上面的 `compact_binary`：为什么我们在计算 `assoc wire_size: usize` 时专门写了 `struct_wire_size_binary<Self>()` 逐字段累加 `field_wire_size<FT>()`，而**不能**直接写成 `Type.size_of(Self)`？

因为**一个 `struct` 的内存表示大小（`Type.size_of(Self)`）有别于每个字段表示大小（或编码长度）的和**：
- 在 `RawTelemetry { tag: u8, pressure: u32 }` 中，字段 `tag` 的大小是 `1` 字节，字段 `pressure` 的大小是 `4` 字节，`encode_to` 逐字段写入流时只会写出 `1 + 4 = 5` 字节；
- 但在目标平台内存中，为了满足 `u32` 的 4 字节对齐要求，`RawTelemetry` 的内存布局包含 3 字节的对齐填充（Padding），因此 `Type.size_of(RawTelemetry)` 是 `8` 字节（且默认布局也不承诺字段按声明顺序无间隙排列）。如果误把 `Type.size_of(Self)` 当成 `wire_size`，就会出现声明帧长为 8 字节、实际 `encode_to` 却只写出 5 字节的逻辑错误。

这也正是 `docs/type/reflection-and-layout.md` 揭示的核心设计原则：
**“观察一个结构体有哪些字段（结构反射）” 与 “查询它的内存大小和偏移（布局反射）”，在编译器内部是两个严格分离的层次。**

为什么这两层必须分开？
1. **结构观察有别于布局已决**：当我们在一个泛型上下文或 `derive fn` 中观察一个类型的字段名和字段类型列表时，哪怕某些泛型参数尚未实例化导致最终物理偏移或字节大小还没算出来，结构观察本身也已经合法可用。
2. **指针截断递归，按值环直接报错**：
   - 当一个结构体包含指向自身的指针（比如链表节点 `struct Link { value: u32, next: ?*Link }`）时，指针本身的位宽固定等于 `Type.size_of(usize)`，查询 `*Link` 的大小无需沿着 `next` 无限递归展开；
   - 但如果一个结构体**按值直接或间接包含自身**（比如 `struct InvalidLink { next: InvalidLink }`），它根本无法形成有限的内存表示，查询 `Type.size_of(InvalidLink)` 会在编译期直接报错。

```flurry
struct Link {
    value: u32,
    next: ?*Link,
}

-- ✅ 合法。指针大小固定等于 usize，不会沿 next 陷入死循环
const LINK_PTR_BYTES: usize = Type.size_of(*Link);

test {
    assumes LINK_PTR_BYTES == Type.size_of(usize);
}
```

而按值直接包含自身的递归布局会在查询布局时被编译器直接拒绝：

```flurry
struct InvalidLink {
    -- ❌ 编译期直接报错：
    -- 按值包含自身构成无限大小环，无法形成合法的有限内存布局。
    next: InvalidLink,
}

const INVALID_SIZE: usize = Type.size_of(InvalidLink);
```

---

## 编译期安全红线：派生策略无法产生重复实现或跳过字段检查

在 Flurry 中，通过 `derive` 生成的实现不会享有任何“法外特权”。让我们看两个被编译器静态拦截的典型负例：

### 红线 1：用不同策略对同一类型派生同一完整接口实例，照样触发冲突
有些同学可能会想：“我刚才给 `Record` 派生了默认的 `compact_binary`，我现在能否再用 `.use(magic_prefixed(0x01u8))` 给它派生第二份 `Encode<.binary>`？”

**完全行不通。** `docs/traits/derivation.md` 明确指出：**策略身份未进入生成物的接口身份。同一主体、同一完整 trait 实例、同一 phase 的两种策略产生的是同精度重叠实现，直接冲突。**

```flurry
use builtin.fmt.ByteWriter;

trait Encode
where format: Symbol
{
    fn encode_to(*self, sink: *W) -> !W.as(ByteWriter).Err void
    where W :- ByteWriter;
}

impl Encode<.binary> for u32 {
    fn encode_to(*self, sink: *W) -> !W.as(ByteWriter).Err void
    where W :- ByteWriter
    {
        let bv = self.*'bitvec;
        sink.write_byte(bv[0..8].as(u8))!;
        sink.write_byte(bv[8..16].as(u8))!;
        sink.write_byte(bv[16..24].as(u8))!;
        sink.write_byte(bv[24..32].as(u8))!;
    }
}

^attrs.derivation.default
derive fn compact_binary for Encode<.binary>
where requires Type.predicates.is_struct(Self)
{
    fn encode_to(*self, sink: *W) -> !W.as(ByteWriter).Err void
    where W :- ByteWriter
    {
        const NAMES = meta.reflection.struct_field_names(Self);
        inline for i in 0..NAMES.length() {
            const sym: Symbol = NAMES[i];
            inline if Type.predicates.has_field(Self, sym) {
                meta.structs.field_ptr(self, sym).as(Encode<.binary>).encode_to(sink)!;
            }
        }
    }
}

derive fn magic_prefixed(magic: u8) for Encode<.binary>
where requires Type.predicates.is_struct(Self)
{
    fn encode_to(*self, sink: *W) -> !W.as(ByteWriter).Err void
    where W :- ByteWriter
    {
        sink.write_byte(magic)!;
        const NAMES = meta.reflection.struct_field_names(Self);
        inline for i in 0..NAMES.length() {
            const sym: Symbol = NAMES[i];
            inline if Type.predicates.has_field(Self, sym) {
                meta.structs.field_ptr(self, sym).as(Encode<.binary>).encode_to(sink)!;
            }
        }
    }
}

struct Record {
    id: u32,
}

derive Encode<.binary> for Record;

-- ❌ 编译期直接报错：
-- 选择另一个策略 magic_prefixed 不会制造第二层接口身份。
-- `Record` 已经拥有 `Encode<.binary>` 的同精度实现，重复 derive 直接冲突报错。
derive Encode<.binary>.use(magic_prefixed(0x01u8)) for Record;
```
（相反，如果你派生的是 `Encode<.json>`，因为 `Encode<.binary>` 和 `Encode<.json>` 是不同的**完整接口实例**，它们就可以合法共存。）

### 红线 2：如果某个字段没实现 `Encode<.binary>`，派生出的实现直接报错
因为派生产物必须通过全套普通的 `impl` 检查，如果结构体里混入了一个没有实现 `Encode<.binary>` 的字段类型 `UncodableHandle`，编译器会在 `derive` 使用点同时指出派生位置、策略定义与失败的具体成员：

```flurry
use builtin.fmt.ByteWriter;

trait Encode
where format: Symbol
{
    fn encode_to(*self, sink: *W) -> !W.as(ByteWriter).Err void
    where W :- ByteWriter;
}

impl Encode<.binary> for u32 {
    fn encode_to(*self, sink: *W) -> !W.as(ByteWriter).Err void
    where W :- ByteWriter
    {
        let bv = self.*'bitvec;
        sink.write_byte(bv[0..8].as(u8))!;
        sink.write_byte(bv[8..16].as(u8))!;
        sink.write_byte(bv[16..24].as(u8))!;
        sink.write_byte(bv[24..32].as(u8))!;
    }
}

^attrs.derivation.default
derive fn compact_binary for Encode<.binary>
where requires Type.predicates.is_struct(Self)
{
    fn encode_to(*self, sink: *W) -> !W.as(ByteWriter).Err void
    where W :- ByteWriter
    {
        const NAMES = meta.reflection.struct_field_names(Self);
        inline for i in 0..NAMES.length() {
            const sym: Symbol = NAMES[i];
            inline if Type.predicates.has_field(Self, sym) {
                meta.structs.field_ptr(self, sym).as(Encode<.binary>).encode_to(sink)!;
            }
        }
    }
}

struct UncodableHandle {
    raw_fd: i32,
}

struct BadPacket {
    header: u32,
    handle: UncodableHandle,
}

-- ❌ 编译期直接报错：
-- 派生产物在接受普通 implementation 检查时失败：
-- 字段 `handle` 的类型 `UncodableHandle` 未实现 `Encode<.binary>`。
derive Encode<.binary> for BadPacket;
```

---

## 本篇小结

| 特性 / 语法 | 核心规则 | 工程与安全价值 |
| :--- | :--- | :--- |
| **`derive fn` 与默认策略** | `^attrs.derivation.default`<br>`derive fn name(params...) for TraitExpr` | 将代码生成逻辑变成类型安全的编译期策略函数，支持传入编译期配置参数 |
| **策略选择 `.use(...)`** | `derive TraitExpr for Type;`<br>`derive TraitExpr.use(strat) for Type;` | 无需发明额外属性语法，直接通过 `.use(...)` 显式切换不同生成策略 |
| **策略身份擦除与全套检查** | 策略名未进入最终 `impl` 身份；产物执行完整的 Coherence 与契约检查 | 防止同一类型挂载两套冲突的 `Encode<.binary>`，并在定义处拦截未实现 `Encode` 的非法字段 |
| **反射分层（结构 vs 布局）** | `Type.size_of(T)`、`meta.reflection.struct_field_names/types`、`meta.structs.field_ptr` | 区分字段结构观察与字节布局计算，支持合法指针递归并拦截按值无限递归环 |

---

### 下一篇预告

现在，我们的 `derive Encode<.binary> for RawTelemetry;` 已经能通过结构反射精确累加各字段的 `wire_size`，并自动生成运行时的 `encode_to` 方法了。
更进一步，如果某个类型只需要在编译期做协议仿真或静态 Schema 校验，或者我们希望将编译期专用的协议计算（如 `^attrs.comptime_phase` 标记的 `wire_bytes()` 与 `schema_hash()`）作为 Trait 的**编译期相（Comptime Phase）**按需通过 `comptime impl` 与 `comptime derive` 独立兑现，同时在编译期预先计算 CRC-8 校验逻辑并通过 `Splice` 零成本嵌入运行时解码器，该怎么组织？

下一篇（三部曲终篇）**`112-zero-copy-codec-trait-part3-comptime-precomputation.md`**，我们将用 **Trait 的 `comptime` / `runtime` 两相机制**与 **`Splice`** 完成最后一块拼图。
