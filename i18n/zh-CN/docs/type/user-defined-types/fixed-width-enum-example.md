# 固定位宽 enum：从指令编码到判别条件

**语言：** [English](../../../../../docs/type/user-defined-types/fixed-width-enum-example.md) · 简体中文

## Intro

在系统编程中，一个固定宽度的机器字往往同时承载着**变体身份**与**数据载荷**。以处理器指令字为例：指令中的若干固定操作码（opcode）和功能位（funct3 / funct7）决定了这是一条什么指令，而穿插在其中的寄存器编号段则是该指令的操作数载荷——两者紧密打包在同一个 32 位字中，既不可能也不应该在外部再附加一个额外的 tag 字段。

这种能力在硬件寄存器接口、ISA 指令解码、网络报文协议以及紧凑二进制格式解析中至关重要，因为这些场景中的判别信息原本就内嵌在外部约定的固定位域中，任何额外 tag 都会破坏二进制布局兼容性。

本篇以 **RISC-V 基础整数指令集的 `ADD` 与 `SUB` 指令**作为端到端教学实例，逐步展示 Flurry 如何将一份外部硬件编码规格表转化为类型声明，并分别静态检查**整体位宽、变体互斥性、编码域覆盖与载荷提取**，把原本容易出错的手工掩码移位逻辑变成编译器可验证的静态条件。

## 语法

本例仅涉及与固定位宽编码直接相关的局部声明语法：

~~~text
enum_variant -> id: pattern
    | id { struct_field* }
attribute -> ^expr
~~~

完整的 `enum` 语法、属性键和各类变体形式见[enum 规范](enums.md)。位模式片段的书写规则沿用[位向量模式](../../control-flow/pattern-matching/bitvec.md)（高位在左、低位在右）。本例聚焦于**单个 32 位定宽指令字内部的位域匹配**，不涉及变长或跨元素字节流解析。

## 正式定义

### 1. 外部硬件编码规格（RISC-V R-Type）

按 RISC-V 惯例，将 32 位指令字的最低有效位（LSB）编号为 bit 0，最高有效位（MSB）编号为 bit 31。`ADD` 与 `SUB` 两条 R-Type 指令的编码位段定义如下：

| 位位置（MSB..LSB） | 位宽 | `ADD` 编码 | `SUB` 编码 | 语义字段 |
|---|---:|---|---|---|
| `31..25` | 7 | `0000000` | `0100000` | `funct7`（固定功能位，bit 30 区分加减） |
| `24..20` | 5 | `rs2` | `rs2` | 第二源寄存器编号（0..31） |
| `19..15` | 5 | `rs1` | `rs1` | 第一源寄存器编号（0..31） |
| `14..12` | 3 | `000` | `000` | `funct3`（固定功能位） |
| `11..7` | 5 | `rd` | `rd` | 目标寄存器编号（0..31） |
| `6..0` | 7 | `0110011` | `0110011` | `opcode`（OP 整数寄存器算术操作码） |

上述编码事实源自官方 [RISC-V 指令集规格表](https://docs.riscv.org/reference/isa/unpriv/rv-32-64g.html)。六个位段宽度之和为 `7 + 5 + 5 + 3 + 5 + 7 = 32` 位。需要划清规范边界：本例只将指令字的位域编码规则表达为 Flurry 类型约束，**不**把内存字节序（endianness）、指令执行微架构语义或访存装载协议混入 Flurry 的类型规则本身。

### 2. 在 Flurry 类型系统中的解释

将上述编码表映射为 Flurry `enum` 时，类型系统严格执行以下四项语义解释：

1. **整体位宽与 `base_type` 绑定**：声明 `^attrs.layout.base_type(u32)` 与 `^attrs.layout.discrete_tag` 后，整个枚举的物理表示精确固定为 32 位。固定位段承担判别职责，三个 5 位寄存器编号段作为载荷字段。若额外同时标注 `^attrs.layout.width(...)`，其值必须与 `base_type` 一致，绝不能要求在 32 位之外再追加独立判别宽度。
2. **遵循统一三路模式变体规则**：定宽位模式变体完整遵循[enum 模式表示](enums.md#2-模式表示与三路变体规则)的三路判定：
   - 全部位均为固定值的单值位模式（如 `zero: 0b0000_0000`）-> **单元变体**；
   - 含自由通配位（如 `even: 0bxxxxxxx0`、`at: 0b0 (_: BitVec<7>)`）且不产生命名绑定的多值位模式 -> **单位置载荷元组变体**（载荷类型为 `base_type`，未指定 `base_type` 时为对应位宽的 `BitVec<W>`）；
   - 含命名位段（如本例的 `rs2`、`rs1`、`rd`）或外层 `as` 绑定的位模式 -> **命名字段结构体变体**。
   因此，本例中的 `add` 与 `sub` 自动成为各自拥有 `rs2: u5`、`rs1: u5`、`rd: u5` 三个命名字段的结构体变体。
3. **互斥性与覆盖性的明确分离**：`ADD` 与 `SUB` 的共同固定位在 bit 30 上分别要求 `0` 与 `1`，因此两者在静态上**严格互斥**。然而，互斥仅证明没有任何一个 32 位字会同时匹配 `ADD` 和 `SUB`，它**既不证明**这两条变体覆盖了全部 `2^32` 个 `u32` 值，**也不证明**覆盖了完整的 RISC-V 指令集。
4. **声明豁免与普通值匹配的严格区分**：普通 `u32` 表达式执行位模式匹配时，必须显式通过 `'bitvec` 取得位视图（`word'bitvec match { ... }`）；而 `enum` 表示声明中的模式享受 `base_type` 主语豁免，可直接书写位模式。两者虽在编译器内部复用同一套位掩码判别算法，但在语言语义上属于两个不同的输入域，不得混淆。

## 常见示例

### 示例 1：将指令编码表声明为 32 位定宽 `enum`

按从高位（bit 31）到低位（bit 0）的顺序，把六段编码直接写成 `ArithmeticInstruction` 的两个变体：

~~~flurry
^attrs.layout.base_type(u32)
^attrs.layout.discrete_tag
enum ArithmeticInstruction {
    add: 0b0000000 (rs2: u5) (rs1: u5) 000 (rd: u5) 0110011,
    sub: 0b0100000 (rs2: u5) (rs1: u5) 000 (rd: u5) 0110011,
}

comptime {
    assumes Type.size_of(ArithmeticInstruction) == Type.size_of(u32);
}
~~~

剖析这段声明的静态校验：
- 三个命名位段 `rs2`、`rs1`、`rd` 均采用 5 位定宽无符号整数 `u5`，加上 `7 + 3 + 7 = 17` 位固定位，总宽精确等于 32 位；
- `comptime` 块中的 `assumes` 将“零额外 tag、完整表示放进单个 `u32`”写成了可由编译器静态验证的布局断言；
- `add` 与 `sub` 的判别差异直接体现在最高 7 位固定段中，三个寄存器载荷槽的任何合法取值（`0..=31`）都不影响变体判别。

### 示例 2：解码原始 32 位指令字并重排输出操作数

下面编写一个诊断函数，接收任意原始 `u32` 指令字，通过 `'bitvec` 视图匹配相同位模式，并将寄存器编号按汇编习惯顺序（`rd, rs1, rs2`）打印出来：

~~~flurry
fn describe_instruction(word: u32) {
    word'bitvec match {
        0b0000000 (rs2: u5) (rs1: u5) 000 (rd: u5) 0110011 => {
            println("ADD x{}, x{}, x{}",
                rd.as(u32), rs1.as(u32), rs2.as(u32));
        },
        0b0100000 (rs2: u5) (rs1: u5) 000 (rd: u5) 0110011 => {
            println("SUB x{}, x{}, x{}",
                rd.as(u32), rs1.as(u32), rs2.as(u32));
        },
        _ => println("not an ADD/SUB encoding"),
    }
}

test {
    describe_instruction(0x003100b3);
    describe_instruction(0x403100b3);
    describe_instruction(0x00000000);
}
~~~

运行测试输出：

~~~text
ADD x1, x2, x3
SUB x1, x2, x3
not an ADD/SUB encoding
~~~

将三个测试输入按位展开对照 6 个硬件字段，可以精确核验解码过程：

| 输入指令字 | `31..25` (`funct7`) | `24..20` (`rs2`) | `19..15` (`rs1`) | `14..12` (`funct3`) | `11..7` (`rd`) | `6..0` (`opcode`) | 匹配结论 |
|---|---|---|---|---|---|---|---|
| `0x003100b3` | `0000000` | `00011` (`3`) | `00010` (`2`) | `000` | `00001` (`1`) | `0110011` | `ADD x1, x2, x3` |
| `0x403100b3` | `0100000` | `00011` (`3`) | `00010` (`2`) | `000` | `00001` (`1`) | `0110011` | `SUB x1, x2, x3` |
| `0x00000000` | `0000000` | `00000` (`0`) | `00000` (`0`) | `000` | `00000` (`0`) | `0000000` | 未覆盖（落入 `_`） |

在位流中字段的物理排列顺序是 `rs2`、`rs1`、`rd`，而 RISC-V 汇编输出顺序是 `rd`、`rs1`、`rs2`。通过命名位段绑定，重排过程一目了然，完全消除了手工计算位偏移和掩码常量的心智负担。同时注意：`describe_instruction` 接收的是任意 `u32` 而非已验证的 `ArithmeticInstruction`，因此必须显式取 `'bitvec` 并保留 `_` 兜底臂，绝不会把任意未知指令字直接转换成 `ArithmeticInstruction`。

### 示例 3：构造与匹配结构体变体及 `try_from` 受检解码

因为 `add` 与 `sub` 均包含命名位段（`rs2`、`rs1`、`rd`），按三路规则它们均为命名字段结构体变体，可以直接使用字段名构造、通过 `'bitvec` 取回精确的 32 位编码，或在已合法的 `ArithmeticInstruction` 值上穷尽匹配（不再需要 `_` 兜底分支）：

~~~flurry
fn encode_instruction(inst: ArithmeticInstruction) -> u32 {
    (inst'bitvec).as(u32)
}

fn destination_register(inst: ArithmeticInstruction) -> u5 {
    inst match {
        .add { rd: rd, rs1: _, rs2: _ } => rd,
        .sub { rd: rd, rs1: _, rs2: _ } => rd,
    }
}

test {
    let add_for_encode = ArithmeticInstruction.add {
        rd: 1u5,
        rs1: 2u5,
        rs2: 3u5,
    }
    let sub_for_encode = ArithmeticInstruction.sub {
        rd: 1u5,
        rs1: 2u5,
        rs2: 3u5,
    }
    let add_for_rd = ArithmeticInstruction.add {
        rd: 1u5,
        rs1: 2u5,
        rs2: 3u5,
    }

    assumes encode_instruction(add_for_encode) == 0x003100b3u32;
    assumes encode_instruction(sub_for_encode) == 0x403100b3u32;
    assumes destination_register(add_for_rd) == 1u5;
}
~~~

若程序持有来自外部二进制流的未知 `u32`，则可通过受检转换入口 `ArithmeticInstruction.try_from(raw) -> ?ArithmeticInstruction` 先验证其固定位是否落入合法变体域，成功后再进入穷尽匹配：

~~~flurry
fn decode_checked(raw: u32) -> ?u5 {
    ArithmeticInstruction.try_from(raw) match {
        inst? => destination_register(inst),
        null => null,
    }
}
~~~

对于 `0x003100b3u32`，`decode_checked` 返回 `1u5`（注入为 `?u5`）；对于未覆盖的 `0x00000000u32`，`try_from` 安全返回 `null`。

### 示例 4：三路规则在定宽编码中的对照形态

为了完整印证定宽位模式的三路规则，下表将本例结构体变体与另外两种常见定宽编码变体并列对比：

| 变体声明片段 | 模式集合与绑定 | 生成的变体形态 | 构造与匹配方式 |
|---|---|---|---|
| `nop: 0x0000_0013` | 单值集合、无绑定 | 单元变体 | `Inst.nop` / `.nop` |
| `raw_even: 0bxxxxxxx0` | 多值集合、无绑定 | 单位置元组变体（载荷类型 `u8`） | `Inst.raw_even(v)` / `.raw_even(v)` |
| `raw_low: 0b0001xxxx as byte` | 产生外层 `as` 命名绑定 | 结构体变体 `{ byte: u8 }` | `Inst.raw_low { byte: v }` / `.raw_low { byte }` |
| `add: 0b0000000 (rs2: u5) ...` | 产生命名位段绑定 | 结构体变体 `{ rs2: u5, rs1: u5, rd: u5 }` | `Inst.add { rd: ..., rs1: ..., rs2: ... }` |

### 示例 5：构造与修改触发的静态检查边界（拒绝例）

以下两处改动都会立即被编译器静态拦截，展示固定位宽 `enum` 的精确检查边界：

~~~flurry
-- 拒绝 1（互斥性冲突）：把 sub 的首段固定位改成 0000000 后，add 与 sub 接纳完全相同的编码
^attrs.layout.base_type(u32)
^attrs.layout.discrete_tag
enum OverlappingInstruction {
    add: 0b0000000 (rs2: u5) (rs1: u5) 000 (rd: u5) 0110011,
    sub: 0b0000000 (rs2: u5) (rs1: u5) 000 (rd: u5) 0110011,
}

-- 拒绝 2（总位宽溢出）：把 rs2 改为 u6 后，总位宽变为 33 位，与 base_type(u32) 冲突
^attrs.layout.base_type(u32)
^attrs.layout.discrete_tag
enum OverwideInstruction {
    add: 0b0000000 (rs2: u6) (rs1: u5) 000 (rd: u5) 0110011,
}
~~~

如果在此基础上为模式附加额外 `guard` 条件：
- 纯掩码已经互斥（如 bit 30 冲突）-> 完整带 guard 模式依然必然互斥；
- 纯掩码兼容（存在共同满足掩码的位串）-> 不足以直接证明带 guard 后的交集非空，须按 PTC 规则进一步检查或保留残余。

## 与 Rust / Zig / C / C++ 的关键差异

| 语言 | 实现指令编码解码的典型做法 | 与 Flurry 定宽模式 `enum` 的边界 |
|---|---|---|
| C / C++ | 手写位掩码常量、右移逻辑或 C `bit-field` 结构体 | 位域布局受 ABI 位序与打包细节影响，且不自动提供静态变体互斥性验证与载荷解构绑定 |
| Rust | 原始整型手动移位掩码 + 辅助解码函数返回普通 `enum` | 需维护“原始编码解析”与“内部枚举类型”两套定义，无法把 32 位指令字本身直接定义为带载荷判别枚举 |
| Zig | `packed struct(u32)` 与按位重解释 | 提供精确的位段打包布局，但不提供多变体离散位模式判别与静态互斥性证明 |

更详细的位模式语法与跨语言对照见[位向量模式](../../control-flow/pattern-matching/bitvec.md#与-rust--zig--c--c-的设计对照)。

## 运行时实现设计引导

1. **端到端实现与可执行验证**：固定掩码变体的布局属性求值、构造、命名载荷匹配与只读 `'bitvec` 视图均由 FCU/IIR 完整保留 `base_type` 与位布局信息，任意 1–128 位定宽整数（如本例的 `u5`）均可直接作为寄存器槽载荷使用。仓库中的可执行[开发示例](../../../../../development/examples/fixed-enum-encoding.fl)验证了与本篇相同的指令编码布局。
2. **分层判别与按需提取载荷**：
   - 降码时，后端可以先测试所有变体共享的公共 opcode 与 `funct3` 固定位，随后仅通过测试单个 bit 30 区分 `add` 与 `sub`，再根据分支体内实际使用情况提取所需的寄存器槽；
   - 无论采取何种决策树或掩码合并优化，优化前后在 `base_type` 全部编码上的接纳集合必须严格一致；
   - 进入某个变体分支后，只对分支实际读取的载荷槽生成移位与掩码提取指令，绝不为识别变体而强行解码全部逻辑字段。
3. **构造与判别对称校验**：
   - 构造 `ArithmeticInstruction.add { rs2: ..., rs1: ..., rd: ... }` 必须复用与判别完全相同的固定位模板与位段偏移，保证任何构造结果都能被对应判别条件精确接纳；
   - 对于整体值承载的变体（无绑定多值位模式元组变体，或外层 `as` 绑定的结构体变体），构造时同样按统一编码描述校验：comptime 阶段静态拒绝非法值，runtime 阶段通过固定位掩码或合法区间检查并在越界时触发 trap。

## 编译器实现引导

本例中两条指令的固定判别位在求解器内部规范表示为一对 32 位 `(mask, value)` 向量：

~~~text
M     = 0xfe00707f
V_ADD = 0x00000033
V_SUB = 0x40000033

matches_add(word) iff (word AND M) = V_ADD
matches_sub(word) iff (word AND M) = V_SUB
~~~

以上均为内部数学记号。注意三个 5 位寄存器载荷槽（bits `24..20`、`19..15`、`11..7`）在掩码 `M` 中对应位均为 `0`，不参与固定位判别。

编译器处理该类定宽位模式 `enum` 的七步检查流水线如下：

1. **确认整体位宽与 `base_type`**：解析布局属性并确立 32 位 `u32` 表示基线；
2. **编译模式为固定位与槽位表**：将每个定宽位模式分解为 `(mask, value)` 固定位约束及各命名载荷的 `[lo..hi)` 位段偏移表；
3. **校验片段宽度与位置合法性**：确认每条变体各片段宽度之和精确匹配目标位宽，无越界、无重叠、无空隙；
4. **执行 `BV` 快路径互斥证明**：计算共同固定位差异：

~~~text
(V_ADD XOR V_SUB) AND (M AND M) = 0x40000000
~~~

结果 `0x40000000 != 0` 直接在 `O(w)` 时间内确立 bit 30 存在固定位冲突，从而完成 `ADD` 与 `SUB` 的互斥证明——完全不需要枚举全部 `2^32` 个 32 位编码；

5. **独立执行覆盖性查询**：在 `u32` 合法域内求解是否存在不满足任何变体的编码（本例中 `0x00000000` 即为有效见证）；
6. **绑定统一编码描述**：令构造降码、判别降码与 `try_from` 共用同一份 `(mask, value)` 与位段表；
7. **校验优化等价性**：在合并公共固定位测试或生成位向量优化代码后，确认合法域接纳条件与载荷提取语义完全不变。

下表对比了朴素逐变体判别与分层共享固定位判别的降码方案，两者对全部 `2^32` 个 `u32` 输入保持完全等价的接纳集合：

| 降码策略 | 判别逻辑（内部位运算记号） | 适用场景 |
|---|---|---|
| 朴素逐变体判别 | 依次检验 `(word AND 0xfe00707f) == 0x00000033` 与 `(word AND 0xfe00707f) == 0x40000033` | 变体较少或作为等价性验证基准 |
| 公共固定位 + 判别位分派 | 先验证公共固定位 `(word AND 0xbe00707f) == 0x00000033`，再单测 `(word AND 0x40000000) == 0` 区分 `ADD`/`SUB` | 在 `describe_instruction` 或 `try_from` 中减少重复掩码比较 |
| 已验证 `ArithmeticInstruction` 匹配 | 已知输入必属 `{ADD, SUB}` 合法编码域，可直接测试单一位 `(word AND 0x40000000) == 0` 区分变体 | 对已经由构造或 `try_from` 确立合法性的枚举值消除冗余固定位检查 |

载荷提取公式同样从同一份位段表自动生成（按需仅提取分支体实际使用的寄存器槽）：

~~~text
rs2 := (word >> 20) AND 0x1f   -- bits 24..20 -> u5
rs1 := (word >> 15) AND 0x1f   -- bits 19..15 -> u5
rd  := (word >> 7)  AND 0x1f   -- bits 11..7  -> u5
~~~

此例可作为 `BV` 掩码快路径、`enum` 整体宽度校验、构造／判别一致性和反例诊断的共同验收基准。一般 guard 或未知宽度仍遵循 PTC 的残余规则。

### 端到端验收检查表

实现或回归测试定宽位模式 `enum` 时，建议直接以本例核对以下六项验收条件：

| 验收维度 | 具体输入 / 操作 | 期望结果 |
|---|---|---|
| 1. 布局零额外 tag | `Type.size_of(ArithmeticInstruction)` | 精确等于 `Type.size_of(u32)`（4 字节） |
| 2. `BV` 快路径互斥证明 | `ADD` vs `SUB` 共同固定位计算 | `(V_ADD XOR V_SUB) AND M == 0x40000000 != 0`，无需枚举 `2^32` 项即证明互斥 |
| 3. 互斥与宽度错误拦截 | 重叠首段 `0000000` 或将 `u5` 改为 `u6` | 分别在编译期报互斥冲突错误与 33 位越宽错误 |
| 4. 覆盖反例见证与 `try_from` | 原始字 `0x00000000` | 在 `describe_instruction` 中落入 `_`，在 `try_from` 中返回 `null` |
| 5. 构造与解码往返一致 | 构造 `.add { rd: 1u5, rs1: 2u5, rs2: 3u5 }` | `(inst'bitvec).as(u32) == 0x003100b3`，匹配解构得 `rd=1, rs1=2, rs2=3` |
| 6. Guard 非对称边界 | 掩码互斥 + guard vs 掩码兼容 + guard | 前者仍可靠证明互斥；后者不宣称完整模式必然相交，交由 PTC 进一步处理或保留残余 |

### 相关规范索引

- 完整枚举语法、三路模式变体规则与分组匹配规范见[enum 规范](enums.md)；
- 定宽位向量模式语法与普通整数 `'bitvec` 视图要求见[位向量模式](../../control-flow/pattern-matching/bitvec.md)；
- `BV` 掩码互斥公式与电路 bit-blasting 求解契约见[PTC 理论求解器](../propositional-constraints/theory-solvers.md)；
- 与本例对应且可在当前编译器中直接运行的完整源码参见[开发示例](../../../../../development/examples/fixed-enum-encoding.fl)。

上述四份资料分别覆盖了语法契约、位模式求值、底层求解证明与可执行实现，共同构成了定宽位编码枚举的完整工程参考。
