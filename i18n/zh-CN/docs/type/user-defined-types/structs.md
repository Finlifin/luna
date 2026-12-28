# struct

**语言：** [English](../../../../../docs/type/user-defined-types/structs.md) · 简体中文

## Intro

`struct`（结构体）将若干个带有明确名称的字段组合成一个复合值。在 Flurry 的结构体语义中，**字段名称**、**声明顺序**与**物理内存布局**三者职责分明：

- **字段名称**决定构造字面量中的每个输入对应到哪一个字段；
- **声明顺序**决定构造过程中各字段表达式求值与初始化的先后次序；
- **物理布局**由类型、目标配置与显式布局属性独立决定，默认不与声明顺序或初始化顺序绑定。

将初始化顺序固定为字段声明顺序，保证了带副作用的初始化表达式与默认表达式拥有完全确定、可预测的执行时机，不受调用点书写字段顺序的影响；同时允许编译器在不带显式紧凑属性时自由重排物理字段以减少填充字节、优化对齐与缓存局部性。

`struct` 采用**名义类型身份（nominal identity）**：即使两个独立的 `struct` 声明拥有完全相同的字段名称与字段类型，它们依然是两个互不相等的独立类型。

## 语法

以下是 `struct` 声明、字段定义与结构体构造表达式的核心产生式：

~~~text
struct_def -> struct id clauses? { (configuration | struct_field | definition | statement)* }
struct_field -> id: expr (= expr)?
struct_construction -> expr { property* }
property -> id: expr
~~~

书写规则说明：
- 声明体内的字段以及构造字面量中的属性项均以逗号分隔；
- 以右大括号 `}` 结束的定义或块语句末尾不再补写分号；
- 泛型参数通过 `where` 子句声明（例如 `struct Pair where T, U { first: T, second: U }`），前缀属性沿用全局 `^expr` 语法。

## 正式定义

### 1. 构造完整性与初始化次序

结构体构造严格执行以下四项确定性规则：

1. **完全指名，拒绝简写与位置项**：所有构造输入必须显式写出 `field_name: expr`，不允许使用位置实参，也不允许省略 `: expr` 的字段名简写。传入结构体中不存在的未知字段，或在同一次构造中重复指定同一个字段，均为静态编译错误。
2. **唯一初始化来源，绝不隐式补零**：声明中的每一个字段都必须具备唯一明确的初始化来源：
   - 若构造处提供了显式输入，优先使用该显式输入；
   - 否则，若字段声明提供了默认表达式（`= expr`），使用该默认表达式；
   - 若两者皆无，直接静态拒绝——编译器**绝不**自动填零，也不会隐式调用某个 `Default` trait。
3. **严格按字段声明顺序求值**：无论构造字面量中各字段的书写次序如何，初始化一律严格按照结构体定义中的**字段声明顺序**推进。对每一个字段：先确定其唯一初始化来源，再求值该表达式并按字段类型完成检查与适配。当显式输入覆盖了字段默认值时，被覆盖的默认表达式**完全不执行**。
4. **默认表达式按次求值**：默认表达式在每一次实际需要用到它的构造调用中都会重新求值一次，绝不因为源码定义处只有一份文本就在多个实例之间缓存或共享求值结果（纯编译期常量折叠或 `pure comptime` 缓存仍遵守各自的纯度执行规则）。

### 2. 表示独立性与资源边界

- **普通 `struct` 不承诺物理字段顺序**：普通结构体不会因为初始化按声明顺序执行，就承诺字段在内存中也按声明顺序排布。实际布局由字段类型、目标平台配置及显式属性共同决定；源码可通过反射分别查询逻辑字段结构信息与实际物理布局信息。
- **部分初始化与资源安全**：构造中途若某个字段求值因错误传播或控制流提前退出，已经初始化完毕的先前字段仍遵循语言的初始化与资源清理契约（逆序清理已初始化的 `Drop` 字段）。字段默认表达式语法本身不授予提前访问尚未构造完成的 `self` 的权利。

### 3. 紧凑布局：`attrs.packed.byte` 与 `attrs.packed.bit`

当系统编程、硬件协议或二进制格式需要关闭编译器自动字段重排与对齐填充时，必须通过官方属性接口（见[官方属性键集中规范](../../comptime/official-attribute-keys.md)）显式选择**字节级**或**位级**紧凑布局，禁止书写裸属性键或在定义体内使用旧式 `.packed` 配置：

- `^attrs.packed.byte` 展开为 `{ __flurry_packed_mode: .byte }`；
- `^attrs.packed.bit` 展开为 `{ __flurry_packed_mode: .bit }`。

两者共用单一内部键 `__flurry_packed_mode`（值域为 `Symbol`：`.byte` 或 `.bit`），因此外层前缀属性会自动覆盖内层同键设置，两者天然互斥。`__flurry_packed_mode` 仅适用于 `struct` 定义（标注在 `enum`、`union` 或 `fn` 上会触发静态属性适用性错误）。

~~~flurry
-- 覆盖规则示意：外层 ^attrs.packed.byte 覆盖内层 ^attrs.packed.bit，最终生效模式为 .byte
^attrs.packed.byte
^attrs.packed.bit
struct OverrideExample {
    flag: bool,
    count: u32,
}
~~~

#### 3.1 `attrs.packed.byte`（字节级紧凑布局）

| 维度 | 规范要求 |
|---|---|
| 物理布局 | 按字段声明顺序紧密连续排布，彻底消除字段间填充与尾部填充：`offset(f_0) = 0`，`offset(f_i) = sum_{j < i} size_of(f_j)`，总大小 `size = sum_i size_of(f_i)`，对齐 `align = 1` |
| 允许的字段类型 | 支持**任意合法 runtime 字段类型**：标量、指针、函数指针、闭包、`str`、`Symbol`、普通 `struct`、嵌套 `packed.byte`/`packed.bit` `struct`、`enum`、`Once`/`Drop` 资源类型以及运行时依赖类型 |
| 字段指针与读写规则 | **禁止**取得任意字段的对齐指针（`*FieldType`，例如禁止 `s.field.ref` 或 `p.field` 直接取址），防止产生未对齐引用；**允许**持有整体结构体指针 `*S`。字段读写（`s.f`、`p.f`、`s.f = v`、`p.f.* = v`）统一按未对齐（`align 1`）访问降码，对应 LLVM 紧致聚合类型 `<{ ... }>` + `align 1` |
| 宽度警告 | 不受下文 `packed.bit` 的 256 位宽度警告限制 |

#### 3.2 `attrs.packed.bit`（位级紧凑布局，直接翻译为 `BitVec<W>`）

`attrs.packed.bit` 按精确比特宽度紧密打包结构体字段，并在语义层与中端 IR 中直接翻译为 `BitVec<W>`（详见[BitVec 代数与程序合成](../../program-synthesis/bitvec-algebra.md)），从而完整复用 `BitVec` 切片／拼接代数与 `bitvec_opt` 优化及等价证明管线：

- **位序与偏移（LSB-first）**：按字段声明顺序采用**最低有效位优先（LSB-first）**连续排布，与 `BitVec` 索引习惯（位索引 `0` 为最低有效位）保持一致：
  - `bit_offset(f_0) = 0`
  - `bit_offset(f_i) = sum_{j < i} bit_width(f_j)`
  - 逻辑总位宽 `W = sum_i bit_width(f_i)`
  - 字段 `f_i` 精确占据半开位段 `[bit_offset(f_i) .. bit_offset(f_i) + bit_width(f_i))`。在最高位在左的 `BitVec` 拼接与位模式语法（`hi ++ lo`、`0b...`）中，先声明的字段位于低位，恒有 `s'bitvec == f_{k-1}'bitvec ++ ... ++ f_0'bitvec`。
- **允许的字段类型（仅限纯位可表示 POD 类型）**：
  - `bool`：**1 位**（`false = 0b0`，`true = 0b1`）；
  - 定宽整数：`u8`..`u128`、`i8`..`i128`（二补码）、`usize`/`isize`（等于目标指针位宽）以及任意定宽 `uN`/`iN`（精确 `N` 位）；
  - `BitVec<N>`：`N` 位（含零宽 `N = 0`）；
  - IEEE-754 浮点：`f16`/`bf16`（16 位）、`f32`（32 位）、`f64`（64 位）；
  - `char`：32 位 Unicode 标量值编码（构造与写回必须维持 Unicode 标量值合法性不变量）；
  - 定宽位编码 `enum`（固定比特宽度的离散／位模式枚举，不含非位紧凑载荷或 `Drop`）：精确占据其声明位宽 `width`；
  - `newtype`：仅当其直接底层表示属于上述允许的位可表示类型且不含 `Drop` 时允许（保持原位宽并维持其值域不变量）；
  - 嵌套的 `attrs.packed.bit` `struct`：直接按其精确逻辑位宽 `W_inner` 无缝嵌入，不在嵌套字段边界额外补齐字节；
  - `Void` 或空 `attrs.packed.bit` `struct`：`0` 位（`W = 0`，等价于 `BitVec<0>`，`size = 0`、`align = 1`）。
- **拒绝的字段类型（静态编译错误）**：所有指针（`*T`、函数指针、闭包）、`str`、`Symbol`、纯编译时类型、普通 `struct`、`attrs.packed.byte` `struct`、一般 `Tuple`、一般 `union`、非位编码的 Tagged-Union `enum`、`?T`、`!E T`、`#E T`、运行时依赖类型、携带 `Drop` 或非位 POD 资源契约的类型，以及直接或间接的按值递归布局环。
- **独立存储布局与嵌套宽度**：
  - 当 `S` 作为独立值、局部变量或普通／`attrs.packed.byte` 结构体字段存放时，其物理存储布局直接等同于 `BitVec<W>` 的目标布局（`size_of(S) == size_of(BitVec<W>)`、`align_of(S) == align_of(BitVec<W>)`）；
  - 仅当 `S` 嵌套进另一个 `attrs.packed.bit` 结构体时，才按精确逻辑位宽 `W` 无填充拼接。
- **严格的字段指针禁令**：严禁对 `attrs.packed.bit` 结构体的**任何字段**取指针——即使某个字段恰好偶然落在字节边界上也不允许；允许持有整体结构体指针 `*S`。
- **构造、读写与 `bitvec_opt` 共享管线**：
  - **构造**：严格按字段声明顺序依次求值各显式输入或默认表达式，随后按声明位序通过 `BitConcat` 组装为 `BitVec<W>`；
  - **读取**：对底层 `BitVec<W>` 执行定长位段提取 `bits[lo..hi]` 并解码回目标字段类型；
  - **写入与复合赋值**：对底层 `BitVec<W>` 执行非原子、非 volatile 的读-改-写 `bits[lo..hi] = encode(rhs)`（严格遵守[BitVec 局部写回语义](../../program-synthesis/bitvec-algebra.md#局部写回)）；
  - **整体位视图与转换**：`s'bitvec` 直接产出无未定义填充位的完整 `BitVec<W>`；反向转换 `bits.as(S)` 遵循 `BitVec` 转换契约——当任一字段仅承认受限编码（例如 `char` 或稀疏定宽 `enum`）时，必须位于 `unsafe` 上下文并由调用方承担对应合法性前提。由于全部操作均直接表示为 `BitVec<W>` 代数节点（`Concat`、`Extract`、`Update`、`And`/`Or`/`Not`），`attrs.packed.bit` 自动共享 `bitvec_opt` 的代数重写、SAT 等价证明、CEGIS 目标指令合成与 `O(ceil(W/W_target))` 基准降码，编译器无需维护第二套位域优化管线。
- **超过 256 位触发非致命编译警告（`W > 256`）**：
  - 当任意具体 `attrs.packed.bit` 结构体的逻辑总位宽 `W > 256`（即 `W >= 257`）时，编译器发出非致命警告（`Level::Warning`），在诊断中指明结构体名称、实际总位宽 `W` 与 256 位阈值，并建议若非严格按位打包可改用 `attrs.packed.byte` 或拆分为更小的位结构；
  - `W <= 256` 不发出警告；`W > 256` 仅警告而不阻断编译，后端仍按 `BitVec<W>` 基准多字操作正常降码；
  - 对于泛型 `attrs.packed.bit` 结构体，该警告按具体单态化实例检查，同一具体实例自动去重。

#### 3.3 三种结构体布局模式综合对照

下表从十个工程维度系统对比普通 `struct`、`^attrs.packed.byte` 与 `^attrs.packed.bit`，便于在系统编程中做出准确选型：

| 对比维度 | 普通 `struct` | `^attrs.packed.byte` | `^attrs.packed.bit` |
|---|---|---|---|
| 物理字段顺序 | 编译器可自由重排以最小化填充 | 严格按声明顺序连续排布 | 严格按声明顺序 LSB-first 连续排布 |
| 对齐要求（`align`） | 取各字段最大对齐（或目标规则） | 恒为 `1`（无字段间与尾部填充） | 独立存放等同 `BitVec<W>`；嵌套进另一 `packed.bit` 无填充按精确 `W` 拼接 |
| 允许字段类型 | 任意合法 runtime 字段类型 | 任意合法 runtime 字段类型（含指针、`Drop`、运行时依赖类型） | 仅限纯位可表示 POD 类型（`bool`、定宽整／浮、`BitVec<N>`、`char`、位编码 `enum`、合规 `newtype`、嵌套 `packed.bit`、`Void`） |
| 禁止字段类型 | 按值递归环、纯编译时类型 | 按值递归环、纯编译时类型 | 指针、闭包、`str`、`Symbol`、普通/`packed.byte` struct、一般 `Tuple`/`union`、Tagged-Union `enum`、`?T`/`!E T`/`#E T`、运行时依赖类型、`Drop`、按值环 |
| 字段取址（`s.f.ref`） | 允许，产出对齐指针 `*FieldType` | **禁止**取得对齐字段指针 | **严禁**对任意字段取任何指针（即使恰巧落在字节边界上） |
| 整体取址（`s.ref`） | 允许，产出 `*S` | 允许，产出 `*S` | 允许，产出 `*S` |
| 字段读写方式 | 正常对齐访存 | 未对齐访存（`align 1`） | 对底层 `BitVec<W>` 执行定长位段 `Extract` 与非原子非 volatile 掩码 RMW 写回 |
| 中端／后端表示 | 目标常规聚合布局 | LLVM `<{ ... }>` + `align 1` | 直接翻译为 `BitVec<W>`，完整共享 `bitvec_opt` 代数／SAT／CEGIS 管线 |
| `s'bitvec` 与 `bits.as(S)` | 不自动具备无填充位打包语义 | 不具备位级紧致语义 | `s'bitvec -> BitVec<W>` 无未定义填充；`bits.as(S)` 依字段受限编码域决定安全或 `unsafe` |
| 宽结构警告（`W > 256`） | 无 | 无 | `W >= 257` 发出非致命警告 `[W_PACKED_BIT_WIDTH]`（泛型按单态实例去重） |

#### 3.4 当前实现现状

- `library/attrs` 已提供 `^attrs.packed.byte` 与 `^attrs.packed.bit`（分别展开为 `{ __flurry_packed_mode: .byte }` 与 `{ __flurry_packed_mode: .bit }`）；`library/meta` 已提供反射查询 `Type.packed_mode() -> ?Symbol` 与 `Type.is_packed() -> bool`。
- **字节级紧凑链路（`^attrs.packed.byte`）**：`fcu_elab` / `comptime_vm` / `fcu_iir`（LLVM 后端）已全面消费 `PackedMode::Byte`，支持字节级紧凑布局计算、禁止字段取对齐指针、LLVM `<{ ... }>`（`align 1`）代码生成与未对齐读写回写。
- **位级紧凑链路（`^attrs.packed.bit`）**：`fcu_elab` / `fcu_verify` / `comptime_vm` 与 `fcu_iir`（LLVM 后端）已全面消费 `PackedMode::Bit`，完成字段位可表示性与 POD/`Drop`/环/指针校验、超过 256 位非致命编译警告（`[W_PACKED_BIT_WIDTH]`，按单态实例去重）、`s'bitvec` 与 safe/`unsafe` `bits.as(S)`、`BitVec<W>`/`iW` 降码、`bitvec_opt` 共享代数／CEGIS 合成管线（例如 4 字节位打包字节序反转自动合成 `bswap`）、非原子静态掩码 RMW 字段写回以及常量全局求值。

## 常见示例

### 示例 1：验证声明顺序求值与按次执行的默认表达式

通过会打印日志的普通函数，直接观察 `Window` 结构体构造时的求值次序以及被覆盖默认值的跳过行为：

~~~flurry
fn supplied_width() -> u32 {
    println("width");
    640
}

fn default_height() -> u32 {
    println("default height");
    480
}

fn supplied_height() -> u32 {
    println("explicit height");
    720
}

struct Window {
    width: u32,
    height: u32 = default_height(),

    fn area(self) -> u32 {
        self.width * self.height
    }
}

test {
    let first = Window { width: supplied_width() }
    let second = Window {
        height: supplied_height(),
        width: supplied_width(),
    }
    let third = Window { width: 320 }

    println("areas: {}, {}, {}", first.area(), second.area(), third.area());
}
~~~

运行测试的输出依次为：

~~~text
width
default height
width
explicit height
default height
areas: 307200, 460800, 153600
~~~

逐条对照构造行为：
1. `first` 显式提供 `width`、省略 `height`，因此先调用 `supplied_width()`，再调用 `default_height()`；
2. `second` 虽然在源码中把 `height` 写在前面，但初始化严格遵循声明顺序（先 `width` 后 `height`），所以依然先打印 `width` 再打印 `explicit height`，且 `default_height()` 完全不执行；
3. `third` 再次省略 `height`，于是重新执行一次 `default_height()`，证明默认值不是在结构体定义时求值一次后全局复用。

### 示例 2：构造完整性拒绝案例

以下三行构造各自独立构成静态编译错误（与上面可运行程序分开阅读）：

~~~flurry
-- 拒绝：缺少无默认值的必填字段 width
let missing = Window {}

-- 拒绝：重复指定同一字段 width
let duplicate = Window { width: 1, width: 2 }

-- 拒绝：指定结构体中未声明的未知字段 depth
let unknown = Window { width: 1, depth: 2 }
~~~

### 示例 3：字节级紧凑布局与位级紧凑布局的完整用法与边界

> 以下示例展示了 `^attrs.packed.byte` 与 `^attrs.packed.bit` 的典型用法；上述两者均已通过 `PackedMode::{Byte, Bit}` 与 `BitVec<W>` / `bitvec_opt` 管线端到端接通。

~~~flurry
^attrs.packed.byte
struct WireHeader {
    tag: u8,
    payload_len: u64,
}

^attrs.packed.bit
struct FlagsByte {
    ready: bool,         -- bit 0
    priority: u3,        -- bits 1..4
    channel: BitVec<4>,  -- bits 4..8
}
-- FlagsByte 总位宽 W = 8，等价于 BitVec<8>（priority 占 bits 1..4，channel 占 bits 4..8）；
-- 若将逻辑位宽 > 256 位的 POD 结构体标注为 ^attrs.packed.bit，编译器将发出非致命警告。

^attrs.packed.bit
struct PacketEnvelope {
    flags: FlagsByte,    -- bits 0..8（嵌套 packed.bit 按精确位宽 8 无填充拼接）
    version: u4,         -- bits 8..12
    seq: u4,             -- bits 12..16
}

test {
    assumes Type.size_of(WireHeader) == 9usize;
    assumes Type.align_of(WireHeader) == 1usize;
    assumes Type.size_of(FlagsByte) == 1usize;
    assumes Type.size_of(PacketEnvelope) == 2usize;

    var header = WireHeader { tag: 1u8, payload_len: 1024u64 };
    -- 允许持有整体结构指针并按未对齐规则读写字段
    let hp: *WireHeader = header.ref;
    header.payload_len = 2048u64;
    println("header len: {}", hp.payload_len);

    var flags = FlagsByte {
        ready: true,
        priority: 5u3,
        channel: (0xAu4)'bitvec,
    };
    -- LSB-first 布局：channel (0b1010) ++ priority (0b101) ++ ready (0b1) == 0b1010_1011 == 0xAB
    assumes (flags'bitvec).as(u8) == 0xABu8;

    -- 局部字段写回自动降为底层 BitVec<8> 的非原子 RMW 更新
    flags.ready = false;
    assumes (flags'bitvec).as(u8) == 0xAAu8;
}
~~~

在 `WireHeader` 中，`tag` 偏移为 `0`，`payload_len` 紧随其后偏移为 `1`，总大小为 `9` 字节且对齐为 `1`。在 `FlagsByte` 中，三个字段按 LSB-first 紧密打包进单个 8 位 `BitVec<8>`，总大小 `1` 字节且不存在任何未定义填充位；当它进一步嵌套进 `PacketEnvelope` 时，直接按精确逻辑位宽 `8` 位无缝拼接，与 `version`（4 位）和 `seq`（4 位）共同组成 `BitVec<16>`。

再看紧凑布局严格拦截的典型静态错误（拒绝例）：

~~~flurry
-- 拒绝 1：禁止对 attrs.packed.byte 的字段取对齐指针
fn bad_byte_field_ptr(h: *WireHeader) -> *u64 {
    h.payload_len.ref
}

-- 拒绝 2：禁止对 attrs.packed.bit 的任意字段取指针（即使该字段恰巧位于字节边界）
fn bad_bit_field_ptr(env: *PacketEnvelope) -> *FlagsByte {
    env.flags.ref
}

-- 拒绝 3：attrs.packed.bit 禁止包含指针、str、可选类型或非 POD 资源字段
^attrs.packed.bit
struct BadBitStruct {
    flag: bool,
    label: str,
}
~~~

### 示例 4：构造中途提前退出时的资源清理顺序

当结构体包含需要清理的资源字段，且后续字段的初始化表达式在构造中途因错误传播（`!`）而提前退出时，声明顺序初始化保证已构造完成的先前字段按确定性逆序清理，尚未求值的后续字段绝不会执行：

~~~flurry
enum InitErr {
    Failed,
}

fn step_one() -> ![InitErr] u32 {
    println("init first");
    10
}

fn step_two_fail() -> ![InitErr] u32 {
    println("init second fails");
    error InitErr.Failed
}

struct Pair {
    first: u32,
    second: u32,
}

fn build_pair() -> ![InitErr] Pair {
    -- 即使书写顺序把 second 放在前面，仍按声明顺序先求值 first，再求值 second
    Pair {
        second: step_two_fail()!,
        first: step_one()!,
    }
}
~~~

调用 `build_pair()` 时，输出必然先打印 `init first`，随后打印 `init second fails` 并返回 `InitErr.Failed`；若 `first` 是带 `Drop` 的资源类型，退出前会自动清理已经初始化完毕的 `first`，而不会对未初始化的 `second` 调用析构。

### 示例 5：相同字段的独立 `struct` 具有不同名义身份（拒绝例）

~~~flurry
struct Meters { value: u32 }
struct Seconds { value: u32 }

-- 拒绝：Meters 与 Seconds 是两个独立的名义结构体，即使字段名称和类型完全相同也不可互换
fn expect_meters(m: Meters) -> u32 {
    m.value
}

test {
    let s = Seconds { value: 5 };
    let bad = expect_meters(s);
}
~~~

### 示例 6：`attrs.packed.bit` 与 `bits.as(S)` 的安全与 `unsafe` 边界

对于全部字段均覆盖满位域（如 `bool`、`u3`、`BitVec<4>`）的 `FlagsByte`，任意 8 位位串都对应合法的字段组合，因此从 `BitVec<8>` 反向转换 `bits.as(FlagsByte)` 可安全执行；但如果某个 `attrs.packed.bit` 结构体包含编码域受限的字段（例如 `char` 排除代理区与 `> 0x10FFFF` 的码点，或稀疏定宽 `enum` 排除了未声明位模式），则 `bits.as(S)` 必须在 `unsafe` 块内执行，由调用方承担所有字段位模式均合法的前提不变量。

### 示例 7：泛型 `struct` 声明与默认值交互边界

泛型结构体使用 `where` 子句声明类型与值参数，字段默认值可以引用外层泛型参数或在具体实例上求值：

~~~flurry
struct BoundedBuffer where T, capacity: usize {
    len: usize = 0usize,
    limit: usize = capacity,
}

test {
    let buf = BoundedBuffer<u8, 64> {};
    assumes buf.len == 0usize;
    assumes buf.limit == 64usize;
}
~~~

注意：尽管所有字段都带有默认值，构造时仍必须显式书写 `{}`；而且默认表达式中不得提前引用正在构造的 `self` 实例。

## 与 Rust / Zig / C / C++ 的关键差异

| 语言 | 结构体构造与默认字段规则 | 与 Flurry `struct` 的边界 |
|---|---|---|
| Rust | 支持字段名简写（`Point { x, y }`），无语言级声明默认字段语法；初始化按源码书写顺序求值 | Flurry 要求显式 `id: expr` 完整指名、支持声明默认表达式，且统一按字段声明顺序求值（参考 [Rust struct expressions](https://doc.rust-lang.org/reference/expressions/struct-expr.html)） |
| C++ | 聚合初始化支持位置顺序及 C++20 严格声明顺序的 designated initializers，省略字段执行值初始化／默认成员初始化 | Flurry 允许构造处任意书写字段顺序但按声明顺序求值，不承袭 C++ 聚合初始化的限制与隐式零初始化（参考 [C++ aggregate initialization](https://eel.is/c++draft/dcl.init.aggr)） |
| C | 省略的初始化器自动补零 | C 的省略补零规则绝不能作为 Flurry 缺省字段自动填零的依据 |
| Zig | 支持字段声明默认值，构造需完整指名，提供 `packed struct` | 与 Flurry 最为接近；Flurry 将紧凑模式显式区分为 `attrs.packed.byte` 与直接归约至 `BitVec<W>` 代数优化管线的 `attrs.packed.bit` |

## 运行时实现设计引导

1. **独立的初始化执行计划**：后端为每次结构体构造生成显式初始化计划，按字段**声明索引**而非输入文本顺序安排求值。计划中的每一步都记录目标字段、选定的源表达式、类型适配操作以及已初始化状态位，供中途异常／错误返回时的逆序资源清理（`Drop`）使用。
2. **物理布局与求值次序解耦**：普通结构体的物理内存排布可由布局器按对齐与紧凑目标自由优化，但优化器**严禁**改变字段表达式之间可观察副作用的执行顺序，也绝不能推测执行已被显式输入覆盖的默认表达式。

## 编译器实现引导

结构体构造规划器的核心算法如下：

~~~text
plan_constructor(type, supplied):
    index := declared_fields_by_name(type)
    reject_unknown_and_duplicate_names(supplied, index)
    plan := []
    for field in declaration_order(type):
        source := explicit_input(field) or declared_default(field)
        if source absent: reject_missing_field(field)
        plan.append(check_and_adapt(source, field.type))
    return plan
~~~

> **伪代码注意**：上述 `or` 表示“按优先级选择唯一初始化来源表达式”，绝不是把显式输入和默认表达式都求值一遍。

**复杂度与阶段边界要点**：
- 为结构体字段建立按名称索引的哈希表开销为 `O(n)`，将 `m` 个构造输入映射到字段槽的均摊开销为 `O(n + m)`，各字段求值与类型检查另计；
- 构造完整性检查（未知字段、重复字段、缺失字段）不应因为某个字段表达式在 `comptime` 下尚未完成求值就被跳过；
- 在允许阶段延迟的上下文中，未决字段义务必须完整保留至具体实例化，绝不能交付缺少必填字段的结构体实例。

### 最低验收检查矩阵

任何结构体实现与布局后端均应通过以下八项回归测试：

| 验收维度 | 必须验证的行为 |
|---|---|
| 1. 构造指名完整性 | 缺字段、重复字段、未知字段及位置项均被静态拒绝 |
| 2. 声明顺序求值 | 构造字面量乱序书写时，副作用仍严格按声明顺序发生 |
| 3. 默认表达式按次求值 | 显式覆盖时不执行默认值；多次省略时每次构造各自求值一次 |
| 4. 中途失败逆序清理 | 后续字段提前返回时，仅对已初始化的先前 `Drop` 字段逆序清理 |
| 5. 名义类型隔离 | 两个拥有相同字段集合的独立 `struct` 不可隐式互换 |
| 6. `attrs.packed.byte` 布局 | `align == 1`、零填充、LLVM `<{ ... }>`、字段取址拒绝、`*S` 与未对齐读写合法 |
| 7. `attrs.packed.bit` 布局与管线 | LSB-first 偏移、精确嵌套位宽、非 POD 字段与任意字段取址拒绝、`s'bitvec`/`bits.as(S)`、`bitvec_opt` 共享优化 |
| 8. `W > 256` 警告 | `W <= 256` 静默；`W >= 257` 发出 `[W_PACKED_BIT_WIDTH]` 非致命警告且泛型单态实例去重 |
