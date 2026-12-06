# Flurry 演进手记 (181)：为什么所有 Flurry IR 都以 Lisp S-expression 转储——透明内省、结构反射与布局自检

在[上一篇（第 180 篇）](./180-parsing-outer-boundaries-and-hir-lowering.md)中，我们学习了多属性前缀、控制流花括号边界以及链式后缀视图如何直接降级为专用 HIR 节点（如 `TypeOf`、`BitVecView`、`IntrinsicView`）。

在开发编译器、底层协议库或高性能序列化框架时，无论是编译器开发者还是系统程序员，都需要一种**零歧义、结构稳定、工具友好**的方式来审视程序的内部表示与编译期收敛结果：
- 为什么 `luna dump file.fl --emit ast | hir | nir | iir` 的每一层 IR 都统一实现 `Display` 并输出 **Lisp 风格 S-expression**？
- 在源码内部，又如何利用 **`'type` 视图、`Type.size_of` / `Type.align_of` / `Type.repr_of` 与编译期常量断言**，在编译期自检类型结构与物理布局？

今天，我们就从**编译器 IR 的 S-expression 转储设计**与**源码级编译期结构内省**两个维度，揭开 Flurry 透明架构的面纱。

---

## 一、 为什么 Flurry 的每一层 IR 都以 Lisp S-expression 转储？

在许多编译器工程里，AST、HIR、类型系统和后端 IR 各自发明了一套“人类肉眼凑合能看”的自定义调试打印格式——有的用缩进树、有的用 Rust `{:#?}` Debug、有的混杂花括号和箭头。一旦嵌套变深，既难以对齐阅读，也无法直接丢进编辑器自动格式化或做回归 diff。

Flurry 的 `luna` 编译器对 **每一层 IR（AST / HIR / NIR / IIR）** 确立了一条硬性架构规范：
1. **统一采用 Lisp 风格 S-expression 输出**：括号严格表达语法与语义树层级，节点种类（node kind）、字段与子节点关系一目了然，可直接复用任意编辑器的 Lisp/S-expression formatter 缩进折叠；
2. **字符串与符号严格转义、输出顺序确定稳定**：保证跨平台、跨运行次数的 snapshot diff 完全确定；
3. **需要上下文展开的节点采用携带上下文的 `Display` 适配器**：避免裸输出晦涩的内部整数索引，直接把声明身份与类型语义以可读 S-expression 呈现出来。

例如，对一个最简单的 `pure fn add_one(x: i32) -> i32 { x + 1 }` 执行 `luna dump --emit ast`，直接得到干净规范的 Lisp S-expression：

```text
(FileScope
  (AttributeSetTrue (Id pure)
    (Function (Id add_one)
      [(TypeBoundParam (Id x) (Id i32))]
      (Id i32)
      []
      (Block (Add (Id x) (Int 1))))))
```

---

## 二、 在源码层用 `'type` 与编译期常量验证表达式的静态类型

除了在外部用 `luna dump` 观察编译器 IR，在源码内部，任意表达式 `expr` 都可以通过后缀 `'type` 在编译期观察其静态类型，而且在类型位置或编译期常量上下文中使用 `'type` 不会触发运行时的额外求值开销。

让我们看一个结合 `'bitvec` 切片、拼接（注意 `a ++ b` 将 `a` 放在高位、`b` 放在低位，索引 `0` 为最低有效位 LSB）与 `'type` 编译期自检的可运行例子：

```flurry
fn extract_low_byte(word: u32) -> BitVec<8> {
    let view = word'bitvec;
    view[0..8]
}

fn merge_header(version: BitVec<4>, channel: BitVec<12>, length: u16) -> BitVec<32> {
    version ++ channel ++ length'bitvec
}

pure comptime fn check_bitvec_types() -> bool {
    let sample_word: u32 = 0x1234_5678;
    sample_word'bitvec'type == BitVec<32>
}

const BITVEC_TYPES_OK: bool = check_bitvec_types();

test verify_bitvec_view_types {
    assumes BITVEC_TYPES_OK;

    let sample_word: u32 = 0x1234_5678;
    let low_byte = extract_low_byte(sample_word);
    assumes low_byte == 0x78;

    -- version 位于最高 4 位 [28..32]，length 位于最低 16 位 [0..16]
    let hdr = merge_header(0b0001, 0b0000_0000_0101, 64u16);
    assumes hdr[28..32] == 0b0001;
    assumes hdr[0..16] == 64;
}
```

通过编译期常量检查与 `assumes`，一旦未来有人修改了 `extract_low_byte` 的切片范围（比如误写成了 `view[0..7]`），非但返回类型检查会报警，测试也会第一时间拦截位宽与比特位置的偏差。

---

## 三、 结构布局内省：`Type.size_of`、`Type.align_of` 与字段审查

对于需要与 DMA 缓冲区、文件头或硬件外设直接交互的结构体，我们可以在编译期编写纯函数，利用 `Type.size_of(T)`、`Type.align_of(T)` 和 `Type.repr_of(T)` 对其物理骨骼进行全面体检：

```text
  [ 编译期结构与布局自检流程 ]
             目标类型 T
                 │
                 ├──▶ Type.size_of(T)   ──▶ 验证总字节数是否符合帧长要求
                 ├──▶ Type.align_of(T)  ──▶ 验证对齐边界是否满足 DMA 要求
                 └──▶ Type.repr_of(T)   ──▶ 遍历每个字段的名称、类型与偏移
```

来看一段对硬件遥测包头 `PacketHeader` 进行编译期布局审计的可运行代码：

```flurry
struct PacketHeader {
    magic: u16,
    flags: u16,
    sequence: u32,
    timestamp_ns: u64,
}

-- 编译期纯函数：检查给定类型是否满足 8 字节对齐且总大小恰好为 16 字节
pure comptime fn is_dma_aligned_header(T: Type) -> bool {
    Type.size_of(T) == 16 and Type.align_of(T) == 8
}

-- 在模块顶层通过编译期常量执行静态布局门禁
const HEADER_DMA_OK: bool = is_dma_aligned_header(PacketHeader);

test packet_header_layout_check {
    assumes HEADER_DMA_OK;
    let hdr = PacketHeader {
        magic: 0xAA55,
        flags: 0x0001,
        sequence: 42,
        timestamp_ns: 1000_000,
    }
    assumes hdr.sequence == 42;
}
```

---

## 四、 用 S-expression 风格输出结构化摘要与编译期布局拦截

同样地，当我们为自定义数据结构编写调试格式化输出时，也可以采用与编译器 IR 一致的 Lisp S-expression 风格，结构紧凑且便于机器解析：

```flurry
use std.prelude.*;

struct SensorPoint {
    channel: u32,
    raw_value: i32,
}

fn print_struct_summary(point: SensorPoint) {
    -- 按声明顺序确定性地以 S-expression 风格格式化输出字段信息
    println(
        "(sensor-point :channel {} :raw-value {})",
        point.channel,
        point.raw_value,
    );
}

test summary_output {
    let pt = SensorPoint { channel: 3, raw_value: -15 }
    print_struct_summary(pt);
}
```

### 负例：编译期字节宽度守卫在传入不匹配类型时直接报错

如果编写了要求输入类型恰好为 4 字节的编译期布局校验函数，在传入 8 字节的 `u64` 时，编译期求值会立即抛出明确诊断错误：

```flurry
comptime fn assert_four_bytes(T: Type) -> u32 {
    if Type.size_of(T) != 4 {
        meta.compilation.err("item must be exactly 4 bytes");
    }
    4
}

fn bad_caller() -> u32 {
    -- ❌ 编译期报错：u64 的大小为 8 字节，触发 meta.compilation.err 诊断
    assert_four_bytes(u64)
}
```

---

## 五、 本篇小结

| 内省工具 | 语法 / 命令形式 | 典型工程用途 |
| :--- | :--- | :--- |
| **IR S-expression 转储** | `luna dump file.fl --emit ast\|hir\|nir\|iir` | 统一括号层级、确定输出顺序与转义规则，便于编辑器格式化与快照回归对比 |
| **类型观察视图** | `expr'type` | 在不触发额外运行时求值的前提下提取表达式的静态 `Type` |
| **尺寸与对齐查询** | `Type.size_of(T)` / `Type.align_of(T)` | 在编译期常量或 `comptime fn` 中核验硬件寄存器与协议帧布局 |
| **编译期失败门禁** | `meta.compilation.err("...")` | 在编译期拦截位宽失配、对齐填充偏差与类型退化 |

---

## 六、 下一篇预告

在日常调用高阶函数时，我们经常写出 `apply_first(|item| item + 1, 41i32)` 这样的代码：第一个参数是没有写类型注解的匿名函数 `|item| item + 1`，第二个参数才给出了具体的 `41i32`。
- 为什么第一个参数里的 `item` 能够借用第二个参数 `41i32` 的类型信息完成推导？
- 既然编译期类型推导参考了第二个参数的信息，运行时的实参求值顺序是否会被改变？

下一篇 **[Flurry 演进手记 (182)：函数调用中的双向类型推导——兄弟参数约束、外层期望类型与求值顺序保证](./182-elaboration-sibling-parameters-and-call-plans.md)**，我们将深入剖析函数调用的类型推导法则。
