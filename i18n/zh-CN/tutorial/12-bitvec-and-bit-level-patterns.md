# 12. 位向量 BitVec 与位级模式匹配

**语言：** [English](../../../tutorial/12-bitvec-and-bit-level-patterns.md) · 简体中文

UTF-8 字节流、网络协议头、浮点数编码和硬件指令字这类底层格式，都会把精确语义赋予特定比特位。手工编写移位和掩码表达式会把魔数偏移量散落在代码各处，也容易掩盖位宽不匹配的错误。

Flurry 将定宽位序列作为一等值类型（`BitVec<N>`），并配以从高位到低位（MSB 到 LSB）的位模式匹配、代数切片与拼接、固定位宽模式枚举，以及就地位切片写回。

## `BitVec<N>` 与 `'bitvec` 取视图

`BitVec<N>` 表示由 `N` 个已定义比特组成的精确位序列（`N >= 0`）。它实现了 `Copy`，自身不带符号性或数值算术运算，并且在小端与大端目标平台上遵循统一的、与硬件字节序无关的位序约定：

- **下标 `0` 是最低有效位（LSB）**，下标 `N - 1` 是最高有效位（MSB）。
- **零宽 `BitVec<0>`** 仅有一个值（`0`），是拼接运算的单位元（`empty ++ x == x`），且不存在合法的单位索引。
- **目标类型引导的整数字面量**会在编译期校验范围（`0 <= val < 2^N`）；写 `let b: BitVec<4> = 16;` 会触发编译期错误。

对数值或布局已定义的值施加后缀 `'bitvec` 视图，即可按位查看它：

```flurry
use std.prelude.*;

pure fn join_bytes(high: u8, low: u8) -> u16 {
    (high'bitvec ++ low'bitvec).as(u16)
}

pure fn swap_bytes(word: u16) -> u16 {
    let bits = word'bitvec;
    (bits[0usize..8usize] ++ bits[8usize..16usize]).as(u16)
}

test bitvec_snapshot_and_endian_independence {
    let joined = join_bytes(0xAFu8, 0x3Cu8);
    assert_eq(joined, 0xAF3Cu16);
    assert_eq(swap_bytes(0x1234u16), 0x3412u16);
}
```

在读取位置求值 `word'bitvec` 会生成一份**独立的值快照**——后续修改 `word` 不会影响 `bits`。由于 `BitVec<N>` 的每一位都必须已定义，在 `safe` 代码中对包含未初始化填充字节的结构体整体取 `'bitvec` 会被拒绝。读取 `char'bitvec` 会得到 32 位 Unicode 标量值，但禁止将位序列写回 `char`，以免伪造非法代理项。

## 拼接、切片、移位与拓宽

`BitVec` 提供了一套完整的位代数运算工具：

| 运算 | 操作数类型 | 结果与规则 |
|---|---|---|
| `a ++ b` | `BitVec<M>`、`BitVec<N>` | `BitVec<M + N>`；`a` 位于高位 `N..(M + N)`，`b` 位于低位 `0..N` |
| `bits[i]` | `BitVec<N>`，`0 <= i < N` | `BitVec<1>`（下标 `i` 处的单个比特） |
| `bits[lo..hi]` | `BitVec<N>`，`0 <= lo <= hi <= N` | `BitVec<hi - lo>`；只要 `hi - lo` 在编译期已知，`lo` 与 `hi` 可为运行时值 |
| `a and b` / `a or b` | 等宽 `BitVec<N>` | 逐位按位与 / 按位或；**两侧操作数始终求值**（永不短路） |
| `not a` | `BitVec<N>` | 仅翻转已定义的 `N` 个比特 |
| `a << k` / `a >> k` | `BitVec<N>`，`k: u32`（`k < N`） | 逻辑补零左移 / 右移 |
| `a <<< k` / `a >>> k` | `BitVec<N>`，`k: u32` | 循环左移 / 右移 |
| `bits.as(uM)` | `BitVec<N>`，`M >= N` | 在高位（MSB）补零拓宽至 `uM` |

通过 `.as(...)` 直接缩窄位宽**始终会在编译期被拒绝**，即使运行时数值恰好装得下也不例外。必须先切出目标位宽的位切片：

```flurry
use std.prelude.*;

pure fn low_byte(word: u16) -> u8 {
    -- 编译期错误：`word'bitvec.as(u8)` 试图直接将 16 位缩窄为 8 位。
    word'bitvec[0usize..8usize].as(u8)
}

pure fn nibble_at(word: u16, start: usize) -> BitVec<4>
where requires start <= 12usize
{
    word'bitvec[start..(start + 4usize)]
}
```

将 `BitVec<N>` 拓宽到 `uM`（`M >= N`）时，验证器会保留精确的源值域 `0..=(2^N - 1)`。例如，两个 `BitVec<4>.as(u8)` 半字节相加，静态可知结果最大为 `30`，绝不会触发 `u8` 溢出。

## 从高位到低位的位模式匹配

位向量模式以进制前缀（`0b`、`0o` 或 `0x`）开头，后接若干并列段，顺序严格为**从最高有效位（左）到最低有效位（右）**：

- **字面量段**（`101`、`FF`）：固定精确位值（二进制每位 1 bit，八进制每位 3 bit，十六进制每位 4 bit）。
- **带类型子模式段**（`(pat : Type)`）：按 `Type` 的静态位宽（如 `BitVec<4>`、`u8`、`u16`）切出对应位段并用 `pat` 匹配。
- **编译期常量段**（`<expr>`）：匹配一个位宽已知的编译期 `BitVec` 常量。

所有段的位宽之和必须与被匹配 `BitVec` 的总位宽严格相等。普通整数（如 `u8`）作为匹配目标时必须显式写 `'bitvec`：

```flurry
use std.prelude.*;

const MAGIC_PREFIX: BitVec<4> = 0b1010;

fn parse_frame_header(byte: u8) -> ?Tuple<BitVec<2>, BitVec<2>> {
    -- 总位宽：4 (MAGIC_PREFIX) + 2 (flags) + 2 (kind) = 8 位
    byte'bitvec match {
        0b <MAGIC_PREFIX> (flags: BitVec<2>) (kind: BitVec<2>) => (flags, kind),
        _ => null,
    }
}
```

每个段都会消耗各自独立的比特位。写 `0b1010 (hi: BitVec<4>)` 会消耗 `4 + 4 = 8` 位，而不会把 `hi` 绑定到前面的字面量 `1010`；如果需要同时绑定并约束同一段，应配合守卫写作 `0b(hi: BitVec<4>) if hi == 0b1010`。

### 用位模式解码 UTF-8

UTF-8 使用前导比特前缀（`0`、`110`、`1110`、`11110`）与续字节前缀（`10xxxxxx`）将 Unicode 标量值编码为 1 到 4 个字节。把 `'bitvec` 模式与 `++` 结合起来，可以直接把 RFC 3629 位表写成清晰且无手工移位的解码代码：

```flurry
use std.prelude.*;

fn decode_utf8_step(bytes: Slice<u8>) -> ?Tuple<u32, usize> {
    let b0? = bytes.get(0usize) else { return null; }

    b0'bitvec match {
        0b0 (ascii: BitVec<7>) => (ascii.as(u32), 1usize),
        0b110 (ys: BitVec<5>) => {
            let b1? = bytes.get(1usize) else { return null; }
            b1'bitvec match {
                0b10 (zs: BitVec<6>) => {
                    let cp = (ys ++ zs).as(u32);
                    return null while cp < 0x80u32; -- 拒绝超长 2 字节编码
                    (cp, 2usize)
                },
                _ => null,
            }
        },
        0b1110 (xs: BitVec<4>) => {
            let b1? = bytes.get(1usize) else { return null; }
            let b2? = bytes.get(2usize) else { return null; }
            (b1'bitvec ++ b2'bitvec) match {
                0b10 (ys: BitVec<6>) 10 (zs: BitVec<6>) => {
                    let cp = (xs ++ ys ++ zs).as(u32);
                    return null while cp < 0x800u32;
                    return null while cp >= 0xD800u32 and cp <= 0xDFFFu32; -- 拒绝代理项范围
                    (cp, 3usize)
                },
                _ => null,
            }
        },
        0b11110 (ws: BitVec<3>) => {
            let b1? = bytes.get(1usize) else { return null; }
            let b2? = bytes.get(2usize) else { return null; }
            let b3? = bytes.get(3usize) else { return null; }
            (b1'bitvec ++ b2'bitvec ++ b3'bitvec) match {
                0b10 (xs: BitVec<6>) 10 (ys: BitVec<6>) 10 (zs: BitVec<6>) => {
                    let cp = (ws ++ xs ++ ys ++ zs).as(u32);
                    return null while cp < 0x10000u32 or cp > 0x10FFFFu32;
                    (cp, 4usize)
                },
                _ => null,
            }
        },
        _ => null,
    }
}
```

可以看到，`(b1'bitvec ++ b2'bitvec)` 将两个续字节拼成单个 `BitVec<16>`，一条 `0b10 (ys: BitVec<6>) 10 (zs: BitVec<6>)` 分支就能完成匹配，而 `(xs ++ ys ++ zs).as(u32)` 无需任何手工移位或掩码就拼回了精确的 16 位码点。

## 固定位宽模式枚举

借助 `^attrs.layout.base_type(...)` 与 `^attrs.layout.discrete_tag`，`enum` 可以把变体判别位与载荷位段直接打包进一个固定位宽的机器字中，不产生任何额外的 tag 字节开销：

```flurry
use std.prelude.*;

^attrs.layout.base_type(u32)
^attrs.layout.discrete_tag
enum AluInstruction {
    add: 0b0000000 (rs2: BitVec<5>) (rs1: BitVec<5>) 000 (rd: BitVec<5>) 0110011,
    sub: 0b0100000 (rs2: BitVec<5>) (rs1: BitVec<5>) 000 (rd: BitVec<5>) 0110011,
}

comptime {
    assumes Type.size_of(AluInstruction) == Type.size_of(u32);
}

fn format_alu(inst: AluInstruction) {
    inst match {
        .add { rd, rs1, rs2 } => {
            println("ADD x{}, x{}, x{}", rd.as(u32), rs1.as(u32), rs2.as(u32));
        },
        .sub { rd, rs1, rs2 } => {
            println("SUB x{}, x{}, x{}", rd.as(u32), rs1.as(u32), rs2.as(u32));
        },
    }
}
```

编译器会在编译期静态证明每个变体的总位宽恰好为 `32` 位（`7 + 5 + 5 + 3 + 5 + 7 = 32`），且 `add` 与 `sub` **两两互斥**（第 `30` 位分别为 `0` 和 `1`）。由于 `add` 和 `sub` 引入了具名位段绑定，它们的构造与匹配均采用结构体变体形式（如 `AluInstruction.add { rd: 1, rs1: 2, rs2: 3 }`）。再叠加上 `^attrs.layout.dst` 还能把这套机制推广到变长多元素布局——[`library/std/text/utf8.fl`](../../../library/std/text/utf8.fl) 中的 `std.text.utf8.Utf8CodePoint` 正是采用这一技术实现的。

## 就地位切片写回

对可写存储位置直接施加 `'bitvec[lo..hi]`，即可原地更新选中的比特区间，同时保持其余比特不变：

```flurry
use std.prelude.*;

fn set_opcode(descriptor: *u32, opcode: u8)
where outcomes modify(descriptor)
{
    -- 原地更新第 20..28 位；第 0..20 位与第 28..32 位保持不变。
    descriptor.*'bitvec[20usize..28usize] = opcode'bitvec;
}

test bitvec_writeback_and_overlap {
    var word: u16 = 0x1234u16;
    let snapshot = word'bitvec;

    -- 重叠自更新会先完整快照右值（`0x34`），再写回第 4..12 位。
    word'bitvec[4usize..12usize] = word'bitvec[0usize..8usize];
    assert_eq(word, 0x1344u16);
    assert_eq(snapshot.as(u16), 0x1234u16);
}
```

使用位切片写回时需留意两条重要边界：

1. **快照隔离**：对已经提取出来的局部变量（`let b = word'bitvec;`）赋值只会修改 `b`，绝不会回写到 `word`。
2. **非原子 / 非易失**：局部 bit-slice 写回通常会降级为对更宽机器字（`u16`、`u32`、`u64`）的读-改-写操作。同一个机器字内逻辑上不重叠的两个位段（如 `0..4` 与 `4..8`）不能在无同步措施下并发写入；硬件 MMIO 寄存器（`^attrs.mem.volatile`）则必须使用专用的易失访问契约。

## 小结

- `BitVec<N>` 表示 `N` 个已定义比特，下标从 LSB（`0`）到 MSB（`N - 1`）且与宿主字节序无关；读取位置的 `'bitvec` 产出独立的值快照。
- 使用 `++` 拼接位段、用 `bits[lo..hi]` 提取定宽切片、用 `.as(uM)` 拓宽（缩窄前必须先切片），且 `BitVec` 的 `and`/`or` 始终对两侧操作数严格求值。
- 位向量模式（`0b`/`0o`/`0x`）按 MSB 到 LSB 顺序匹配各段，静态检查总位宽，并可与守卫、`or`、`not` 自然组合。
- 固定位宽离散标签枚举（`^attrs.layout.base_type(...)` + `^attrs.layout.discrete_tag`）将变体标识与位段载荷紧凑打包进单个机器字，并静态证明位宽精确且变体互斥。
- 对可写位置执行 `place'bitvec[lo..hi] = rhs` 可安全实现就地写回（包括重叠自赋值），但该操作本身既非原子也非易失。

---

**上一章：** [11. 运行时纯度阶梯与 pure fn](11-runtime-purity-and-pure-functions.md) · **目录：** [教程首页](README.md) · **下一章：** [13. unsafe 边界、union 与 C FFI](13-unsafe-boundaries-unions-and-c-ffi.md)

**权威参考：**
- [位向量模式](../docs/control-flow/pattern-matching/bitvec.md)
- [BitVec 代数与程序合成](../docs/program-synthesis/bitvec-algebra.md)
- [固定位宽 enum：从指令编码到判别条件](../docs/type/user-defined-types/fixed-width-enum-example.md)
- [`library/std/text/utf8.fl`](../../../library/std/text/utf8.fl)
