# Flurry 演进手记 (191)：综合实战第一层（协议层）：用定宽 enum 与跨元素 BitVec 模式实现零拷贝帧解码

欢迎来到《Flurry 演进手记》的终章大实战。

在过去的 190 篇手记里，我们从最基础的值语义出发，一路走过了所有权与可达性、类型级计算与两阶段类型论（2LTT）、模态宏与上下文模态类型论（CMTT）、代数效应与限定延续、软件事务内存（STM）、异构管线投射（Pipeline Projection），以及刚在第八卷前半段构建完毕的三级信任契约（`safe` / `unsafe` / `verified`）与定宽位向量（`BitVec<n>`）。

现在，是时候把所有这些武器组装成一台真正运转的工业级机器了。在接下来的九篇手记（第 191～199 篇）中，我们将自底向上构建一套完整的 **Orion 异构流式信号处理与遥测引擎（Orion Signal Engine）**——它从深空射电阵列与高速传感器网络接收紧凑二进制采样帧，经过零拷贝解包、无锁分片环形队列缓冲、编译期展开的 FIR 数字滤波与 GPU/SIMD 硬件加速、带容错重试的异步效应流水线、多通道实时 STM 指标汇总、热插拔输出插件，最后通过确定性混沌仿真完成全链路验收。

```
+=============================================================================+
|              Orion Signal Engine —— 九层全栈架构全景图 (191 ~ 199)            |
+=============================================================================+
| Layer 9 (199): 全链路确定性混沌测试 (template test + 虚拟效应故障注入)         |
| Layer 8 (198): 声明式配置与热插拔插件 (derive fn + dyn Trait + 扩展调用)      |
| Layer 7 (197): 多通道实时指标协同 (atomic STM 事务 + P3~P5 纯度守卫)          |
| Layer 6 (196): 容错异步流水线编排 (#Async + ^attrs.effects.direct_passing + 前后置 catch)   |
| Layer 5 (195): 硬件加速管线投射 (^attrs.compilation.intrinsic_enum + ^cuda.global) |
| Layer 4 (194): 编译期滤波器代码生成 (2LTT + CMTT 单孔链式展开 FIR 卷积)        |
| Layer 3 (193): 队列分离性与无溢出证明 (verified fn + outcomes 读写视图证明)    |
| Layer 2 (192): 可达性安全分片环形队列 (&reachability + 代际身份 + 内存视图)    |
| Layer 1 (191): 零拷贝传感器帧协议解码 (跨元素 BitVec enum + case 视图)  <-- 本篇|
+=============================================================================+
```

今天，我们从最底层的 **Layer 1（协议层）** 开始：当网卡 DMA 缓冲区送来一串紧凑排布、跨字节边界切分的二进制传感器帧时，如何**零产出堆分配、省略一行容易算错的移位掩码（`>>` / `&`）**，直接在类型系统的宽度守卫下完成零拷贝帧解码与原地帧头覆写？

---

## 一、 问题背景：跨字节紧凑电报里的“繁琐移位”与越界暗雷

Orion 引擎接收的底层无线电遥测流采用了紧凑的变长帧格式 `OrionWireFrame`（以 `u8` 字节流承载）：
1. **紧凑采样帧（`compact`）**：仅占 **1 个字节（8 bits）**。最高位 `bit 7` 固定为 `0` 作为判别标签；接下来的 3 位（`bits 6..4`）是通道号 `channel`（0～7）；最低 4 位（`bits 3..0`）是增量采样值 `delta_sample`。
2. **扩展高精帧（`extended`）**：占 **3 个字节（24 bits）**。
   - 第 0 字节：高 2 位固定为 `10` 作为判别标签，低 6 位是扩展通道号 `channel`（0～63）；
   - 第 1 字节：高 2 位固定为同步校验码 `10`，低 6 位是 14 位采样值的高 6 位 `sample_hi`；
   - 第 2 字节：完整的 8 位是 14 位采样值的低 8 位 `sample_lo`。
3. **控制信标帧（`beacon`）**：占 **2 个字节（16 bits）**。
   - 第 0 字节：高 3 位固定为 `110`，接下来的 1 位是紧急标志 `urgent`，低 4 位是子系统编号 `subsystem`；
   - 第 1 字节：8 位状态码 `status_code`。

在传统系统语言里，解析这种跨字节、变长、带同步校验位的紧凑帧，代码往往长成这样：

```
-- 传统手写位运算的三大难题：
-- 1. 掩码与移位容易算错（0x3F 还是 0x1F？右移 4 位还是 3 位？）
-- 2. 变长帧忘了检查第 1、第 2 字节是否存在就切片读取，触发越界 UB
-- 3. 互斥判别标签（0b0... vs 0b10... vs 0b110...）靠手写 if-else 维护，漏判或重叠浑然不知
if (buf[0] & 0x80) == 0 {
    let ch = (buf[0] >> 4) & 0x07;
    let sample = buf[0] & 0x0F;
} else if (buf[0] & 0xC0) == 0x80 {
    -- 糟糕。如果 buf 只有 1 个字节，buf[1] 和 buf[2] 直接内存越界。
    -- 而且第 1 字节高 2 位是否同步码 0b10 也经常忘了校验。
    let ch = buf[0] & 0x3F;
    let sample = (((buf[1] & 0x3F) as u16) << 8) | (buf[2] as u16);
}
```

能否让编译器直接读懂这张位级协议布局表，自动检查**字节宽度对齐**、**标签前缀完备互斥**，并为我们生成零开销的位解构与原地写回代码？

---

## 二、 第一步：用跨元素 BitVec 模式定义 `^attrs.layout.dst` 帧枚举

在第 184 篇与第 189 篇中我们学过，Flurry 的 `enum` 支持 `^attrs.layout.base_type(...)`、`^attrs.layout.discrete_tag` 与 `^attrs.layout.dst`（动态大小变体）配置，允许直接在变体定义中写出**跨底层数组元素的二进制位级模式（Cross-Element BitVec Pattern）**。

让我们直接把 Orion 协议的位布局翻译成 `OrionWireFrame` 类型定义：

```
+-----------------------------------------------------------------------------+
|                OrionWireFrame 跨字节位级模式布局 (base_type: u8)              |
+-----------------------------------------------------------------------------+
| compact  (1 Byte) :  [ 0 | channel: BitVec<3> | delta_sample: BitVec<4> ]   |
|                        ^--- 1-bit tag (0b0)                                 |
|                                                                             |
| extended (3 Bytes):  Byte 0: [ 1  0 | channel: BitVec<6>    ]               |
|                      Byte 1: [ 1  0 | sample_hi: BitVec<6>  ]               |
|                      Byte 2: [      sample_lo: BitVec<8>    ]               |
|                                ^--^--- 离散固定位 (discrete_tag = true)       |
|                                                                             |
| beacon   (2 Bytes):  Byte 0: [ 1  1  0 | urgent: BitVec<1> | subsys: BitVec<4> ]|
|                      Byte 1: [          status_code: BitVec<8>          ]   |
+-----------------------------------------------------------------------------+
```

来看合法的 Flurry 代码实现：

```flurry
-- 定义 Orion 协议层的零拷贝跨字节电报帧
^attrs.layout.base_type(u8)
^attrs.layout.discrete_tag
^attrs.layout.dst
enum OrionWireFrame {
    -- 1 字节紧凑帧：1 + 3 + 4 = 8 bits (恰好 1 个 u8)
    compact: 0b0(channel: BitVec<3>) (delta_sample: BitVec<4>),

    -- 3 字节扩展高精帧：
    -- Byte 0: 2 + 6 = 8 bits
    -- Byte 1: 2 + 6 = 8 bits (含跨字节同步位 10)
    -- Byte 2: 8 bits
    extended: 0b10(channel: BitVec<6>) 10(sample_hi: BitVec<6>) (sample_lo: BitVec<8>),

    -- 2 字节控制信标帧：
    -- Byte 0: 3 + 1 + 4 = 8 bits
    -- Byte 1: 8 bits
    beacon: 0b110(urgent: BitVec<1>) (subsystem: BitVec<4>) (status_code: BitVec<8>),
}
```

注意这段声明背后的三道编译期铁闸：
1. **元素边界宽度对齐**：因为 `^attrs.layout.base_type(...)` 是 `u8`（8 位），每个空格分隔的位段组（或连续位段）总宽度必须是 8 的整数倍。比如 `compact` 是 `1 + 3 + 4 = 8`，`extended` 的三个字节分别是 `2 + 6 = 8`、`2 + 6 = 8`、`8 = 8`。
2. **离散标签合法性（`^attrs.layout.discrete_tag`）**：`extended` 不仅在 Byte 0 的头部有固定位 `10`，还在 Byte 1 的头部嵌入了同步校验位 `10`。开启 `^attrs.layout.discrete_tag` 后，编译器会自动将分散在不同字节位置的固定位合并为联合判别掩码。
3. **动态大小变体（`^attrs.layout.dst`）**：三个变体分别占据 1、3、2 个 `u8` 元素。开启 `^attrs.layout.dst` 后，编译器知道该枚举的不同分支拥有不同的字节长度，只允许通过引用/切片视图或模式匹配安全地访问它。

### 编译器如何拦截位宽算错的协议定义？（负向示例）

如果协议工程师偶有疏忽把 `compact` 的 `delta_sample` 写成了 `BitVec<5>`（导致总位宽变成 `1 + 3 + 5 = 9` bits，无法对齐 `^attrs.layout.base_type(u8)`），会发生什么？

```flurry
-- ❌ 负例：位段总宽度无法对齐 ^attrs.layout.base_type(u8)
^attrs.layout.base_type(u8)
^attrs.layout.discrete_tag
enum BrokenWireFrame {
    -- 编译错误：enum pattern width differs from the whole representation (1 + 3 + 5 = 9 != 8)
    compact: 0b0(channel: BitVec<3>) (delta_sample: BitVec<5>),
}
```

全然无需等到运行时跑单元测试，编译器在类型检查阶段就会精确指出：`1 + 3 + 5 = 9 != 8`。

---

## 三、 第二步：值级 `BitVec` 解构、`.as(T)` 转换与 `case` 视图

解出原始帧的位段后，我们需要把 `extended` 帧里的 `sample_hi: BitVec<6>` 和 `sample_lo: BitVec<8>` 拼接成一个完整的 14 位无符号采样值，并进一步扩展为标准 `u16` 交给下游队列；同时，我们还要对 32 位传感器校准字（`u32`）做 IEEE-754 风格的位段检视。

在 Flurry 中：
- 对普通整数做位级 `match` 解构时，**必须先通过 `'bitvec` 视图将其转换为 `BitVec<n>`**（普通标量整数禁止直接当作 `0b(...)` 模式的主语）；
- 提取出的定宽 `BitVec<k>` 片段可以通过 `.as(TargetType)` 零开销地转换回等宽整数类型（或配合位拼接后转换）；
- 为了不让下游业务代码到处重复写位拼接细节，我们可以用第 189 篇学过的 **`case` 自定义模式视图（Custom Pattern View）** 把底层位段归一化为干净的领域事件 `DecodedSample`。

先看对 16 位原始校准寄存器的 `'bitvec` 视图解构与直接测试验证：

```flurry
-- 辅助纯函数：用 'bitvec 视图解构 16 位原始校准寄存器
pure fn extract_calibration_gain(raw_reg: u16) -> u8 {
    -- 必须显式使用 raw_reg'bitvec 进入 BitVec<16> 领域
    raw_reg'bitvec match {
        -- 1 + 7 + 8 = 16 bits，精确匹配 BitVec<16>
        0b1(gain_db: BitVec<7>) (_offset_trim: BitVec<8>) => gain_db.as(u8),
        0b0(_reserved: BitVec<15>) => 1,
    }
}

test calibration_gain_decode {
    -- 高位 enable=1, gain_db=5 (0b000_0101), offset_trim=0 -> 0x8500
    assumes extract_calibration_gain(0x8500u16) == 5;
    -- 高位 enable=0 -> 默认增益 1
    assumes extract_calibration_gain(0x00FFu16) == 1;
}
```

进一步地，我们可以用自定义 `case` 模式视图把底层 `OrionWireFrame` 归一化为领域事件 `DecodedSample`：

```flurry
^attrs.layout.base_type(u8)
^attrs.layout.discrete_tag
^attrs.layout.dst
enum OrionWireFrame {
    compact: 0b0(channel: BitVec<3>) (delta_sample: BitVec<4>),
    extended: 0b10(channel: BitVec<6>) 10(sample_hi: BitVec<6>) (sample_lo: BitVec<8>),
    beacon: 0b110(urgent: BitVec<1>) (subsystem: BitVec<4>) (status_code: BitVec<8>),
}

struct DecodedSample {
    channel: u8,
    value: u16,
    is_urgent_beacon: bool,
}

-- 定义自定义 case 视图：将底层 OrionWireFrame 映射为高阶归一化采样点
case NormalizedSample(frame: OrionWireFrame) -> DecodedSample {
    let zero_bit: BitVec<1> = 0;
    frame match {
        .compact { channel: ch, delta_sample: delta } => DecodedSample {
            channel: ch.as(u8),
            value: delta.as(u16),
            is_urgent_beacon: false,
        },
        .extended { channel: ch, sample_hi: hi, sample_lo: lo } => {
            -- 将高 6 位与低 8 位通过位拼接合并后提升为 u16
            let combined: BitVec<14> = hi ++ lo;
            DecodedSample {
                channel: ch.as(u8),
                value: combined.as(u16),
                is_urgent_beacon: false,
            }
        },
        .beacon { urgent: urgent, subsystem: subsys, status_code: status } => DecodedSample {
            channel: subsys.as(u8),
            value: status.as(u16),
            is_urgent_beacon: urgent != zero_bit,
        },
    }
}
```

### 负向示例：对并非 `BitVec` 标量直接使用 `0b(...)` 位模式

如果我们忘了写 `'bitvec` 视图，直接拿 `u16` 去匹配 `0b1(...)`，编译器会立即报错——因为在 Flurry 的语义契约中，算术整数 `u16` 与位向量 `BitVec<16>` 属于不同抽象层级的类型：

```flurry
-- ❌ 负例：BitVec 模式只能匹配 BitVec<n> 主语，禁止直接匹配算术整数 u16
pure fn bad_register_match(raw_reg: u16) -> u8 {
    raw_reg match {
        -- 编译错误：BitVec pattern `0b1(...)` requires subject of type `BitVec<16>`,
        -- found arithmetic integer `u16`. Did you mean `raw_reg'bitvec`?
        0b1(gain_db: BitVec<7>) ( trim: BitVec<8>) => gain_db.as(u8),
        _ => 0,
    }
}
```

---

## 四、 第三步：`BitVec` 位置切片原地写回（In-Place Writeback）

在 Orion 协议层转发帧之前，网关有时需要在不重新打包整帧的前提下，**原地修改（In-Place Mutate）** 某个字节切片里的通道路由位段（例如将紧凑帧的 3-bit `channel` 重映射为备用通道）。

在 Flurry 的 `BitVec` 语义契约中有一条重要规则：
> **`BitVec` 的值读取、位置切片写回（Place Slice Writeback）和 `unsafe` 构造分别检查。**

当我们对一个可寻址的位置表达式执行位切片赋值 `raw_byte.*'bitvec[4..7] = new_channel` 时：
1. 左值主语必须是一个**可写位置（Mutable Place，如 `var` 变量或指针解引用 `raw_byte.*`）**，而无法是临时右值表达式或 `let` 不可变绑定；
2. 切片区间 `4..7` 的长度（`7 - 4 = 3` bits）必须在编译期被证明严格等于右侧 `BitVec<3>` 的宽度 `3`，且上界 `7 <= 8`。

```
+-----------------------------------------------------------------------------+
|            BitVec<8> 位置切片原地写回 (raw_byte.*'bitvec[4..7] = new_ch)     |
+-----------------------------------------------------------------------------+
| 修改前 raw_byte.*  : [ bit7: 0 | bit6..4: 010 (ch=2) | bit3..0: 1101 (val) ]|
|                                     ||                                      |
|              原地写回切片 [4..7] <---++ (编译期检验宽度 7 - 4 == 3 <= 8)       |
|                                     \/                                      |
| 修改后 raw_byte.*  : [ bit7: 0 | bit6..4: 101 (ch=5) | bit3..0: 1101 (val) ]|
| (仅生成一条清零掩码 + 位或写回指令，Bit 7 与 Bit 3..0 严丝合缝保持原样  )        |
+-----------------------------------------------------------------------------+
```

来看合法的位置写回代码与测试：

```flurry
-- ✅ 正向示例：通过可写位置的 'bitvec 视图进行类型安全的 3-bit 通道号原地重映射
fn remap_compact_channel(
    raw_byte: *u8,
    new_channel: BitVec<3>,
) {
    -- 直接对指针解引用位置的 'bitvec 视图做切片写回：
    -- 区间 4..7 宽度恰好为 3，且 7 <= 8，自动合并更新原字节槽位。
    raw_byte.*'bitvec[4..7] = new_channel;
}

test inplace_channel_remap {
    var frame_byte: u8 = 0b00101101u8; -- tag=0, ch=2 (010), val=13 (1101)
    let next_ch: BitVec<3> = 0b101;    -- 目标通道 ch=5 (101)
    remap_compact_channel(frame_byte.ref, next_ch);
    assumes frame_byte == 0b01011101u8;
}
```

一旦切片宽度与右侧 `BitVec<n>` 宽度不一致，编译期会直接报错拒绝：

```flurry
-- ❌ 负向示例：切片宽度与右值 BitVec<n> 宽度失配
fn bad_remap_width(raw_byte: *u8, wide_ch: BitVec<4>) {
    -- 编译错误：[E6001] type mismatch: expected `BitVec<3>`, found `BitVec<4>`
    raw_byte.*'bitvec[4..7] = wide_ch;
}
```

---

## 五、 本层通关小结与下一层预告

在这一篇中，我们为 **Orion 信号处理引擎** 铸造了稳健可靠的第一层——**协议解码层（Layer 1）**：
- 用 `^attrs.layout.base_type(u8)`、`^attrs.layout.discrete_tag` 与 `^attrs.layout.dst` 的 `OrionWireFrame` 枚举，将跨字节紧凑位协议直接声明为受编译器宽度校验的一等类型；
- 用 `'bitvec` 视图、`.as(T)` 与 `case NormalizedSample` 模式视图，消除了全凭心算的移位掩码；
- 用可验证宽度的 `BitVec` 位置切片写回，实现了零拷贝的帧头通道重映射。

然而，解码出的高速传感器帧每秒高达数百万个。如果每解出一帧就分配内存或加全局互斥锁，CPU 瞬间就会被锁竞争拖垮。

在下一篇 **第 192 篇（Layer 2：内存层）** 中，我们将把这些解码帧送入一条**零锁竞争的分片环形队列（Sharded Ring Queue）**，并看 Flurry 的 **可达性类型（`&reachability`）、指针代际身份（Pointer Generation）与内存视图（Memory Views）** 如何在没有任何 GC 的情况下，消除悬垂切片与跨分片别名污染。
