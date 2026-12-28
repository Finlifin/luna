# 高性能与 SOTA 系统级优化模式

**语言：** [English](../../../../docs/style/performance-patterns.md) · 简体中文

本文档提炼自 `packages/json_kit`、`packages/simd` 与 `library/std` 的工程实践，系统总结在 Flurry 中实现贴近硬件极限吞吐与延迟的系统级优化模式。核心设计思想由四条支柱组成：**利用编译期求值彻底消除抽象与布局开销、用寄存器友好的原始游标承接热路径、以 SWAR/SIMD 吞吐驱动数据平面，同时用严格的 `unsafe` 边界与冷慢路径隔离守住安全底线与指令缓存体积。**

---

## 1. 寄存器提升的原始游标（Register-Promoted Raw Cursors）

通用抽象（如逐字节调用的 `ByteWriter`、按步产出 `?Token` 的迭代器，或高层容器每次追加都要更新长度并触发容量分支的反复 `push`）在热点循环中会引入重复边界检查、长度内存回写、别名屏障与间接分派开销。系统级解法是在内部热路径构造轻量、具体、非泛型的原始游标结构体，将最热的状态字段（`cur`、`end`）驻留于 CPU 寄存器中。

### 1.1 输出端：`JsonRawSink` 与编译期特化（`packages/json_kit/src/writer.fl`）

对任意满足 `W :- ByteWriter` 的泛型写入器，在函数内部使用 `inline if Type.predicates.eq(W, JsonRawSink)` 执行编译期零开销特化：普通自定义 `ByteWriter` 无需任何修改即可保持完全兼容，而内部面向 `Vec<u8>` 的序列化直接降入寄存器游标快路径：

```flurry
pub struct JsonRawSink {
    cur: usize,        -- 热字段：当前写指针（热循环中常驻寄存器）
    end: usize,        -- 热字段：容量末尾地址（单次减法完成剩余空间判定）
    base: usize,       -- 缓冲区基址（仅在同步长度或慢路径扩容时读取）
    owner_ptr: usize,  -- 底层 Vec 头指针（仅慢路径扩容使用）
    alloc_ptr: usize,
    alloc_kind: u8,
    last_err: u8,
}

-- 泛型接口在编译期静态分流至 JsonRawSink 寄存器快路径
pub fn write_ascii_token(out: *W, token: Slice<u8>) -> !W.as(ByteWriter).Err void
where
    W :- ByteWriter,
{
    inline if Type.predicates.eq(W, JsonRawSink) {
        write_token_raw_sink(out, token)!;
    } else {
        out.write_all(token)!;
    }
}
```

关键工程要点：

- **批量写完后再同步长度**：热路径只递增局部寄存器化的 `cur` 指针，整段序列化完成后统一调用 `sink.sync_len(vec)` 一次性写回 `Vec` 长度。这既省去每写一字节都回写 `Vec.len` 的存储指令，也消除写入指针与 `Vec` 头部之间潜在的别名屏障。
- **泛型接口零开销静态分派**：上层公开函数签名始终保持泛型 `W :- ByteWriter`，内部以 `inline if Type.predicates.eq(W, JsonRawSink)` 分流；未命中的分支在实例化阶段被编译器完全剪除，零运行时条件跳转，且不要求调用方感知内部 `JsonRawSink` 类型。

### 1.2 输入端：`JsonRawReader` 单遍流式游标（`packages/json_kit/src/reader.fl`）

将输入字节流抽象为仅占三个机器字长的紧凑值类型 `JsonRawReader`，带来三项决定性收益：

```flurry
pub struct JsonRawReader {
    base: usize, -- 输入切片基址（用于错误偏移汇报与零拷贝切片构造）
    pos: usize,  -- 热字段：当前扫描位置（常驻寄存器）
    end: usize,  -- 热字段：输入缓冲区末尾地址
}
```

1. **入口单次 UTF-8 校验**：在进入解码前对整段输入仅执行**一次**向量化 UTF-8 合法性校验，彻底杜绝递归解析嵌套对象与字符串时产生的 $O(\text{depth})$ 重复扫描开销。
2. **零中间 DOM、零逐字节包装**：跳过中间抽象语法树（DOM）构建以及每个 token 的 `Slice` / `?u8` 封装，在单遍线性扫描中直接将字节流解码并写入目标数据结构。
3. **跨固定签名边界的零拷贝游标透传**：当需要穿过外部固定签名的抽象边界（例如 Tier 2 的 `Deserialize.deserialize(Slice<u8>)`）维持单遍流式读取时，可借助零拷贝游标分配器载体（如 `JsonCursorAlloc`），通过 `inline if Type.predicates.eq(A, CursorAlloc)` 零成本透传游标位置，同时对未特化的普通手写实现保持透明回退。

---

## 2. 编译期 SWAR `u64` 帧打包与查找表（Comptime SWAR Framing & LUTs）

Flurry 的 `pure comptime fn` 能够在编译期完成协议常量、字段键名、结构分隔符与位掩码的完整布局烘焙，使运行期从逐字节循环退化为极少数未对齐 64 位读写指令。

### 2.1 编译期烘焙 64 位结构帧（Glaze / Sonic-rs 风格）

对于编译期静态已知的文本结构帧（例如 JSON 字段键 `,"fieldName":`、HTTP 常见协议头名、CSV/TOML 固定分隔符）：

1. **编译期字打包**：在 `pure comptime fn` 中把 `prefix + "\"" + wire_key + "\":"` 预先打包为 1–3 个小端 `u64` 常量字（`pack_baked_key_word`）以及对应的有效字节位掩码（`pack_baked_key_mask`）。
2. **序列化热路径**：在确认目标缓冲区剩余安全冗余空间 `>= 8`（或 `16`）字节后，仅用一条 `builtin.mem.raw_write_unaligned<u64>(dst, WORD)` 直接写出整个字段键帧，随后按真实帧长推进 `cur = cur + exact_len`，彻底消除逐字符拷贝循环。
3. **反序列化乐观预测路径**：优先假设输入报文按结构体字段声明顺序排列，用一条 `raw_read_unaligned<u64>(p)` 与编译期掩码执行位与比对 `bit_and(actual, MASK) == WORD`；命中时直接跳过词法切分与字符串比较进入字段值解码，未命中时无缝回退至通用乱序字段解析器，100% 保持协议完备性而不牺牲任何边界兼容性。

```flurry
-- 序列化热路径：单条未对齐 64 位写指令输出编译期烘焙的短键帧（如 "\"id\":"）
fn write_baked_key_8(
    dst: usize,
    comptime WORD: u64,
    comptime EXACT_LEN: usize,
) -> usize {
    unsafe {
        builtin.mem.raw_write_unaligned<u64>(dst, WORD);
    }
    dst + EXACT_LEN
}

-- 反序列化乐观预测：单次 64 位读 + 掩码比对命中顺序键，未命中回退通用路径
fn try_match_baked_key_8(
    pos: usize,
    end: usize,
    comptime WORD: u64,
    comptime MASK: u64,
    comptime EXACT_LEN: usize,
) -> ?usize {
    return null while end.wrapping_sub(pos) < 8usize;
    let actual = unsafe {
        builtin.mem.raw_read_unaligned<u64>(pos)
    };
    return null while bit_and(actual, MASK) != WORD;
    pos + EXACT_LEN
}
```

### 2.2 静态查找表（LUT）消除字符分类分支

使用编译期静态常量表 `static Array<u8, N>` 替代长串 `if b == ... or b == ...` 分支链，消除分支预测失败惩罚：

| 静态查找表 | 典型尺寸 | 优化机制与收益 |
|---|---|---|
| **词法分类表**（`SCAN_CLASS_LUT: Array<u8, 256>`） | 256 字节（4 条缓存行） | 一次字节索引查表直接区分结构符、数字起始、关键字首字母、空白字符与非法字节 |
| **转义字符表**（`ESC_CHAR_LUT: Array<u8, 128>`） | 128 字节（2 条缓存行） | 一次查表取得双字节转义码，并用单次 `raw_write_unaligned<u16>` 原子写入 `\n`、`\"`、`\\` 等转义对 |
| **两位数字表**（`DIGITS_200` / Jeaiii 风格） | 200 字节 | 整数十进制格式化每次查表直接拷贝 2 个 ASCII 数字字节，将昂贵的整数除法/取余次数直接减半 |

---

## 3. 一次性前置预留与缓冲区复用（Single Upfront Reserve & Buffer Reuse）

在输出长度可静态确定或可紧致估算上界的编码场景中，将“每个字段一次容量检查”收敛为“入口一次统一预留”：

1. **编译期最坏字节预算**：对于由固定宽度标量字段（`bool`、定宽整数、浮点）与编译期已知无转义键名组成的结构体，编写 `pure comptime fn struct_fixed_total_budget(...) -> usize`，在编译期精确算出整个对象序列化所需的上界字节数。
2. **单次 `ensure_spare`，全程裸指针线性推进**：进入结构体编码前仅调用一次 `sink_ensure_spare(out, TOTAL_BUDGET)` 取得本地寄存器写指针 `var p: usize = dst;`；后续所有字段键帧与标量值直接写入 `p` 并递增 `p`，全程零容量分支，函数结尾统一写回 `sink.cur`。
3. **始终提供 `*_into` 缓冲区复用接口**：除返回新分配容器的便捷 API（如 `to_json_vec`、`to_json_string`）外，始终配套提供复用调用方既有缓冲区的 `to_json_into(value, out: *Vec<u8, ...>)`，使高并发服务端热循环在稳态下达到零堆分配。
4. **受控 `String.from_utf8_unchecked`**：仅当整条写入路径由本模块代码静态保证只输出合法 ASCII/UTF-8 字节序列（例如纯 ASCII 数字、已校验 `str` 切片与 ASCII 结构分隔符）时，方可在 `unsafe { ... }` 块内调用 `String.from_utf8_unchecked` 省去二次整串 UTF-8 扫描，并且必须在 `unsafe` 块旁用注释清晰写明每一条来源字节的合法性不变量依据。

```flurry
-- 固定标量结构体热路径：入口一次预留，全程本地寄存器指针推进
fn encode_fixed_record(rec: *MetricsRecord, sink: *JsonRawSink) -> !AllocErr void {
    const TOTAL_BUDGET = comptime { struct_fixed_total_budget(MetricsRecord) };
    var p = sink_ensure_spare(sink, TOTAL_BUDGET)!;
    p = write_baked_key_8(p, KEY_TS_WORD, KEY_TS_LEN);
    p = write_u64_unchecked(p, rec.ts.*);
    p = write_baked_key_8(p, KEY_OK_WORD, KEY_OK_LEN);
    p = write_bool_unchecked(p, rec.ok.*);
    sink.cur.* = p;
}
```

---

## 4. 推测式 SIMD / SWAR 快路径与冷慢路径隔离

不同长度的数据输入具有截然不同的最优吞吐阈值。对 10 字节短串无条件拉起 64 字节 AVX-512 向量循环会因启动与尾部掩码开销反而变慢；同样，把罕见的扩容、转义或错误处理逻辑内联进热循环会撑大指令足迹并破坏寄存器分配。

### 4.1 混合阈值策略：短串内联 SWAR + 长串 SIMD

以字符串转义扫描与 `memchr`（`packages/json_kit/src/writer.fl` 与 `packages/simd/src/bytes_impl.fl`）为例，采用三级分层的混合策略：

1. **短输入（`< 64B` 或前 `256B`）**：使用纯 8 字节 SWAR 位技巧（Mycroft / Lemire 掩码公式）直接内联处理，零函数调用与向量寄存器准备开销；一旦检测掩码非零，通过 `m.trailing_zeros().as(usize).wrapping_shr(3u32)` 一步定位首个特殊字节的精确偏移。
2. **推测式先写后检（Speculative Store-Then-Check）**：在入口确认目标缓冲区具备安全冗余空间（如 `len * 6 + 16`）的前提下，先以 `raw_read_unaligned<u64>` + `raw_write_unaligned<u64>` 拷贝 8 字节，再判定 `swar_escape_mask(w) == 0u64`；绝大多数不含转义字符的短串直接推进 8 字节，偶发命中转义字符时再退回精确字节偏移覆写转义序列。
3. **长输入（`>= 64B` / `>= 256B`）**：通过编译期特性查询 `inline if x86.has_avx512bw()` / `x86.has_avx2()` / `x86.has_sse2()` 静态分派到对应宽度的 SIMD 向量内核，同时保留可移植标量尾循环处理不足一个向量宽度的剩余字节。
4. **直接调用向量绑定保持寄存器驻留**：在 SIMD 热循环中直接调用经 `std` 集中绑定层暴露的向量原语（在 `std` 内部经由 `std.asm.X86.*'intrinsic` 绑定，调用侧通过公开名称调用并以 `.as(Array<u8, 16/32/64>)` 视图承接），避免经过按值传递 `Array<u8, 64>` 的多层中间包装函数而触发不必要的栈溢出拷贝。

```flurry
-- 混合阈值分派骨架：短串走内联 SWAR，长串按编译期 ISA 静态分派至对应宽度向量内核
fn find_first_escape(bytes: Slice<u8>) -> ?usize {
    let len = bytes.len();
    if len < 64usize {
        return find_escape_swar_inline(bytes);
    }
    inline when {
        x86.has_avx512bw() => find_escape_avx512bw(bytes),
        x86.has_avx2() => find_escape_avx2(bytes),
        x86.has_sse2() => find_escape_sse2(bytes),
        else => find_escape_swar_inline(bytes),
    }
}

-- 推测式先写后检：对绝大多数无转义短串每轮直接推进 8 字节，命中转义再退回精确字节偏移
fn copy_or_escape_8(dst: usize, src: usize) -> ?usize {
    let w = unsafe {
        let word = builtin.mem.raw_read_unaligned<u64>(src);
        builtin.mem.raw_write_unaligned<u64>(dst, word);
        word
    };
    let mask = swar_escape_mask(w);
    return null while mask == 0u64;
    mask.trailing_zeros().as(usize).wrapping_shr(3u32)
}
```

### 4.2 冷慢路径隔离（Cold Slow-Path Isolation）

将低概率分支——包括缓冲区扩容（`grow_slow`）、含 `\uXXXX` 与代理对的转义字符串解码（`read_string_escaped_slow`）、OOM 错误封装（`sink_report_oom`）以及乱序字段通用回退——全部抽离为独立冷函数，确保热路径代码体积紧凑、指令缓存命中率高且寄存器压力最小：

```flurry
-- 热路径：一条无符号减法与比较即可决定是否走内联快路径
pub fn try_ensure(*self, additional: usize) -> usize {
    let cur = self.cur.*;
    if self.end.*.wrapping_sub(cur) >= additional {
        return cur;
    }
    self.grow_and_get(additional)
}
```

在该模式中，常见情形（空间充足）不保存额外被调者寄存器、不触发栈帧扩张，直接返回当前 `cur` 地址；仅在真正需要向分配器申请扩容时才跳入 `grow_and_get`。

---

## 5. 无分支分派与零 `libc` 算法/系统调用纪律

### 5.1 无符号范围折叠

判定字节是否落在连续 ASCII 区间（如十进制数字 `'0'..'9'` 或小写十六进制 `'a'..'f'`）时，优先使用单次无符号回绕减法配合单次无符号比较，消除双分支条件跳转：

```flurry
-- 推荐：单次无符号减法 + 单次比较（零双分支开销）
fn is_ascii_digit(b: u8) -> bool {
    b.wrapping_sub(48u8) <= 9u8
}

-- 避免：两条比较指令与潜在的两次条件分支
fn is_ascii_digit_branchy(b: u8) -> bool {
    b >= 48u8 and b <= 57u8
}
```

### 5.2 纯 Flurry 高性能数值内核

数值格式化与解析不依赖 C 库的 `snprintf` / `strtod`（既受全局 locale 状态影响，又引入跨 ABI 间接调用开销），而是采用纯 Flurry 实现的现代算法内核：

- **整数格式化**：Jeaiii 风格两位数字查找表（`DIGITS_200`）减少除法次数；
- **`f64` 格式化**：Schubfach / Dragonbox 最短精确往返算法；
- **`f64` 解析**：Eisel-Lemire 128 位定点数快速路径算法。

### 5.3 零 `libc` 系统调用纪律

- 在 Linux x86-64 目标下，底层操作系统交互（如 `mmap`、`mremap`、`clock_gettime`、`futex`、`read`、`write`）通过 `std.asm.X86.syscall0..syscall6` 直通内核接口，非 x86-64 目标使用 `inline if` 保留可移植回退路径；
- 默认堆内存分配由纯 Flurry 隔离 Slab 分配器（`MimAllocator` + `PageAllocator`）直接驱动，不引入 `libc` 运行时依赖。

---

## 6. 运行时依赖 Allocator 与默认分配器零 `AllocErr` 范式

任何需要堆分配的容器、编解码器、序列化工具或协议接口，都必须采用 Flurry 的运行时依赖 allocator 参数子句，并统一复用 `std.mem.{DecideAllocErr, is_default_allocator, deliver_alloc}`；禁止在容器或算法内部硬编码全局 `SystemAllocator`：

```flurry
use std.mem.{AllocErr, Allocator, DecideAllocErr, DefaultAllocator, Id, deliver_alloc};

pub fn encode_bytes(
    input: Slice<u8>,
) -> !DecideAllocErr(allocator) !CodecErr Vec<u8, .A = A, .allocator = allocator>
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    inline if Id<allocator> == Id<DefaultAllocator.default> {
        var out = deliver_alloc<allocator>(
            Vec<u8, .A = A, .allocator = allocator>.with_capacity(input.len()),
        );
        encode_into_vec(input, out.ref)!;
        out
    } else {
        var out = Vec<u8, .A = A, .allocator = allocator>.with_capacity(input.len())!;
        encode_into_vec(input, out.ref)!;
        out
    }
}
```

### 该范式的五项系统级收益与安全契约

1. **默认分配器零本体存储开销**：当使用默认全局分配器 `DefaultAllocator.default` 时，容器本体不存储 allocator 指针字段，内存布局与紧凑三字段动态数组（指针、长度、容量）完全一致。
2. **默认分配器零 `AllocErr` 噪声**：当 `Id<allocator> == Id<DefaultAllocator.default>` 时，`DecideAllocErr(allocator)` 在编译期归约为空错误行 `[]`（纯分配接口直接返回 `T`，含领域错误 `E` 的接口直接返回 `!E T`），OOM 时由 `deliver_alloc` 调用 `builtin.control.runtime_abort()` 中止；切换到自定义或竞技场（arena）分配器时，返回类型自动保留 `![AllocErr]`（或 `![AllocErr, E]`）供调用方显式恢复。
3. **运行时身份级类型安全**：同一类型的不同分配器实例（例如两个独立的局部 `ArenaAllocator`）通过 `quote .allocator` 的运行时身份在类型层严格区分，在编译期杜绝跨分配器混放、误交换与跨池错误释放。
4. **结构精度特化（Precision 0 + Precision 1+）**：在编解码与通用容器库中，以 Precision 0 泛化 blanket `impl` 桥接任意用户自定义类型，同时为标量原语、`str`、`String`、`Vec`、`Slice` 与 `?T` 提供 Precision 1+ 特化直通快路径，兼顾生态通用性与极限吞吐。
5. **分配器安全边界与复位／泄漏契约（DR-0012）**：
   - `std.mem.Allocator` 声明为 `pub unsafe trait`，`RawBlock.from_raw_parts` 声明为 `unsafe fn`；自定义高性能分配器必须通过 `unsafe impl Allocator` 显式承担内存块独占性、对齐要求与生命周期不变量契约。
   - `Box.leak(self)` 与 `Box.into_raw(self)` 返回带分配器可达性约束的 `&alloc *T`：在 `DefaultAllocator.default` 下，所得指针生命周期为全局持久，可自由跨函数返回并写入；在局部 `ArenaAllocator` 等受限分配器下，所得指针严格受 `alloc` 生命周期约束，任何越界逃逸都会触发编译期诊断 `E7306`。
   - `ArenaAllocator`、`PoolAllocator`、`ScratchAllocator`、`FixedBufferAllocator` 与 `CursorAllocator` 的批量 `reset`、`reset_retain` 与 `rewind` 操作，在长期完整设计中通过 HO-DOSL `outcomes kill(self.alloc_state_view())` 与 `quote .allocator` 容器的隐式视图依赖实现零开销静态安全复位；在 HO-DOSL 分配器视图接线完全落地前，调用方必须在确认依托该分配器的全部活跃容器均已析构后，于显式 `unsafe { ... }` 块内调用此类复位接口。

```flurry
-- DR-0012：Box.leak 返回 &alloc *T，局部 arena 分配器的指针不可逃逸出 arena 作用域
fn arena_scoped_leak() -> !AllocErr void {
    let arena = ArenaAllocator.with_chunk_size(4096usize);
    let boxed = Box<u64, .A = ArenaAllocator, .allocator = arena.ref>.new(99u64)!;
    -- ptr 类型为 &arena *u64，仅在 arena 存活期间合法
    let ptr = boxed.leak();
    ptr.* = 100u64;
    -- 若尝试将 ptr 返回到函数外部，将因越界逃逸触发编译期诊断 [E7306]
}
```

---

## 优化决策速查表

| 性能瓶颈 | 首选 Flurry 模式 | 安全与兼容守卫 |
|---|---|---|
| 泛型写入器逐字节虚调 / 长度回写 | `JsonRawSink` + `inline if Type.predicates.eq(W, ...)` | 出口统一 `sync_len`，保留普通 `ByteWriter` 兼容分支 |
| 重复 UTF-8 扫描与中间 DOM 分配 | `JsonRawReader` 入口单次校验 + 单遍流式解码 | 固定签名边界可用 `CursorAlloc` 静态特化透传 |
| 短固定键名拷贝与字符比较分支 | `pure comptime fn` SWAR `u64` 烘焙 + 掩码比对 | 乱序输入无缝回退通用解析器，100% 保持协议语义 |
| 每字段扩容检查与反复堆分配 | `struct_fixed_total_budget` 单次预留 + `*_into` 复用接口 | 写入不变量经审查后方可使用受控 `from_utf8_unchecked` |
| 短/长字符串扫描吞吐不均 | 短串 SWAR 先写后检 + 长串编译期 SIMD 分派 + 冷函数隔离 | 硬件特性受 `target_feature` 规则约束，保留标量尾循环 |
| 默认分配器错误行噪声与容器膨胀 | `quote .allocator` + `DecideAllocErr` + `deliver_alloc` | `unsafe impl Allocator` 与 DR-0012 泄漏/复位边界 |

## 相关规范

- [代码风格与高性能工程指南](index.md) — 风格与工程总览
- [惯用代码风格](idiomatic-code.md) — 错误消除、扁平控制流与语法卫生
- [API 设计与模块组织原则](api-and-modules.md) — `impl use`、正交分离与 Tier 1/2/3 边界
- [安全等级](../program-verification/safety.md) — `unsafe` 边界、`target_feature`（DR-0017）与 `StackPool`（DR-0018）
- [运行时依赖类型](../type/runtime-dependent-type.md) — `quote` 运行时依赖参数与身份级类型安全
- [内存视图](../resource-management/memory-views.md) — 可达性注解与 HO-DOSL 视图契约
