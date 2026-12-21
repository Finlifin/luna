# 高性能与 SOTA 系统级优化模式

本文档提炼自 `packages/json_kit`、`packages/simd` 与 `library/std` 的实战优化经验，总结在 Flurry 中实现比肩或超越 C++/Rust 顶级库性能的系统级工程模式。核心思想是：**利用编译期求值消除抽象开销、用寄存器友好的原始游标承接热路径、以 SWAR/SIMD 吞吐驱动数据平面，同时用严格的 `unsafe` 边界与冷慢路径隔离守住安全与代码体积。**

---

## 1. 寄存器提升的原始游标（Register-Promoted Raw Cursors）

通用抽象（如逐字节 `ByteWriter`、按步产出 `?Token` 的迭代器或高层容器的反复 `push`）在热点循环中会引入重复边界检查、长度回写与间接调用。解决方式是构造轻量、具体、非泛型的原始游标结构，将热状态（`cur`/`end`/`base`）压入寄存器。

### 1.1 输出端：`JsonRawSink` 与编译期特化（`packages/json_kit/src/writer.fl`）

对任意 `W :- ByteWriter`，通过 `inline if Type.predicates.eq(W, JsonRawSink)` 在编译期特化快路径，普通 writer 零改动保持兼容，而内部面向 `Vec<u8>` 的序列化直接进入寄存器游标：

```flurry
pub struct JsonRawSink {
    cur: usize,        -- 热字段：当前写指针（常驻寄存器）
    end: usize,        -- 热字段：容量末尾地址
    base: usize,       -- 缓冲区基址（仅在同步长度/扩容时读取）
    owner_ptr: usize,  -- 底层 Vec 头指针（仅慢路径扩容使用）
    alloc_ptr: usize,
    alloc_kind: u8,
    last_err: u8,
}
```

关键要点：
- **批量写完后再同步长度**：热路径只递增 `cur`，结束时统一调用 `sink.sync_len(vec)` 写回 `Vec` 长度，避免每写一字节都读写 `Vec.len` 并触发别名屏障。
- **泛型接口零开销特化**：上层函数签名保持泛型 `W :- ByteWriter`，内部通过 `inline if Type.predicates.eq(W, JsonRawSink)` 静态分派；非匹配分支在实例化期被完全剪除，零运行时分支成本。

### 1.2 输入端：`JsonRawReader` 单遍流式游标（`packages/json_kit/src/reader.fl`）

将输入抽象为仅含三个字长的紧凑值类型 `JsonRawReader { base: usize, pos: usize, end: usize }`：
- 入口处只做**一次**整段 UTF-8 校验，杜绝递归嵌套时的 $O(\text{depth})$ 重复校验。
- 跳过中间 DOM 构建与每 token 的 `Slice`/`?u8` 包装，在单遍扫描中直接把字节流解码为目标值。
- 当需要穿过外部固定签名的抽象边界（如 Tier 2 `Deserialize.deserialize(Slice<u8>)`）实现单遍流式读取时，可借助零拷贝游标载体（如 `JsonCursorAlloc`）通过 `inline if Type.predicates.eq(A, CursorAlloc)` 零成本透传游标位置，同时对普通手写实现保持透明回退。

---

## 2. 编译期 SWAR `u64` 帧打包与查找表（Comptime SWAR Framing & LUTs）

Flurry 的 `pure comptime fn` 可以在编译期完成所有协议常量、字段名、分隔符与掩码的布局烘焙，让运行时退化为极少数未对齐 64 位读写指令。

### 2.1 编译期烘焙 64 位结构帧（Glaze / Sonic-rs 风格）

对于编译期已知的文本帧（如 JSON 字段键 `,"fieldName":`、HTTP 常见头名、CSV/TOML 固定分隔符）：
1. 在 `pure comptime fn` 中把 `prefix + "\"" + wire_key + "\":"` 打包为 1–3 个小端 `u64` 常量字（`pack_baked_key_word`）与对应有效字节掩码（`pack_baked_key_mask`）。
2. **序列化热路径**：在确认剩余空间 `>= 8`（或 `16`）后，一条 `builtin.mem.raw_write_unaligned<u64>(dst, WORD)` 写出整个键帧，并直接 `cur += exact_len`。
3. **反序列化乐观预测路径**：先假定输入按字段声明顺序排列，用一条 `raw_read_unaligned<u64>(p)` 与编译期掩码比对 `bit_and(actual, MASK) == WORD`；命中则跳过词法切分与字符串比较直接解码字段值，未命中则无缝回退至通用乱序解析器（100% 保持协议完备性）。

### 2.2 静态查找表（LUT）消除字符分类分支

用 256 字节或 128 字节 `static Array<u8, N>` 替代长串 `if b == ... or b == ...` 分支链：

- **词法分类表**（`SCAN_CLASS_LUT: Array<u8, 256>`）：一次查表直接区分结构符、数字起始、关键字、空白与非法字节。
- **转义字符表**（`ESC_CHAR_LUT: Array<u8, 128>`）：一次查表取得双字节转义码，并用单次 `raw_write_unaligned<u16>` 写入 `\n`/`\"` 等转义对。
- **200 字节两位数字表**（`DIGITS_200` / Jeaiii 风格）：整数格式化每次查表直接拷贝 2 个 ASCII 数字字节，将除法次数减半。

---

## 3. 一次性前置预留与缓冲区复用（Single Upfront Reserve & Buffer Reuse）

在已知或可上界估算输出长度的场景中，把“每字段一次容量检查”收敛为“入口一次预留”：

1. **编译期预算计算**：对固定宽度标量结构体（`bool`/整数/浮点 + 已知无转义键名），用 `pure comptime fn struct_fixed_total_budget(...)` 在编译期算出精确最坏字节数。
2. **一次 `ensure_spare`，全程裸指针推进**：进入编码前调用一次 `sink_ensure_spare(out, TOTAL_BUDGET)` 拿到本地寄存器指针 `var p: usize = dst;`；后续所有键与字段直接写入 `p` 并递增 `p`，结尾一次性写回 `sink.cur`。
3. **提供 `*_into` 复用接口**：除返回新分配容器的便捷 API（如 `to_json_vec` / `to_json_string`）外，总是提供复用调用方缓冲区的 `to_json_into(value, out: *Vec<u8, ...>)`，让服务端热循环实现稳态零分配。
4. **受控 `from_utf8_unchecked`**：仅当写入路径由自身代码静态保证只输出合法 ASCII/UTF-8 序列（例如纯数字、已校验 `str` 切片与 ASCII 结构符）时，在 `unsafe` 块内使用 `String.from_utf8_unchecked` 省去二次整串 UTF-8 扫描，并在注释中写明不变量依据。

---

## 4. 推测式 SIMD / SWAR 快路径与冷慢路径隔离

不同长度的输入具有截然不同的最优算法阈值。切忌对 10 字节短串无条件拉起 64 字节 AVX-512 循环，也切忌让罕见慢路径污染热循环指令缓存。

### 4.1 混合阈值策略：短串内联 SWAR + 长串 SIMD

以字符串转义检测 / `memchr`（`packages/json_kit/src/writer.fl` & `packages/simd/src/bytes_impl.fl`）为例：

- **短输入（`< 64B` 或前 `256B`）**：使用纯 8 字节 SWAR 位技巧（Mycroft / Lemire 掩码）直接内联处理，零函数调用开销，命中后通过 `m.trailing_zeros().as(usize).wrapping_shr(3u32)` 一步定位首个特殊字节。
- **推测式先写后检（Speculative Store-Then-Check）**：在确保目标有安全冗余空间（如 `len * 6 + 16`）的前提下，先 `raw_read_unaligned<u64>` + `raw_write_unaligned<u64>` 拷贝 8 字节，再检查 `swar_escape_mask(w) == 0u64`；绝大多数无转义短串直接推进 8 字节，偶发转义时退回精确偏移覆盖写入转义序列。
- **长输入（`>= 64B` / `>= 256B`）**：通过编译期特性检测 `inline if x86.has_avx512bw()` / `x86.has_avx2()` / `x86.has_sse2()` 分派对应宽度的向量内核，并保留可移植标量尾循环。
- **直接调用向量 intrinsic 保持寄存器驻留**：在 SIMD 热循环中直接调用 `std.asm.X86.*'intrinsic(...).as(Array<u8, 16/32/64>)`，避免通过按值传递 `Array<u8, 64>` 的中间包装函数导致栈溢出拷贝。

### 4.2 冷慢路径隔离（Cold Slow-Path Isolation）

将低概率分支（缓冲区扩容 `grow_slow`、含 `\uXXXX`/代理对的转义字符串解码 `read_string_escaped_slow`、OOM 错误封装 `sink_report_oom`、乱序字段回退）抽离为独立函数，保持热路径短小紧凑、寄存器压力最低：

```flurry
-- 热路径：一条无符号减法比较即可决定是否走内联快路径
pub fn try_ensure(*self, additional: usize) -> usize {
    let cur = self.cur.*;
    if self.end.*.wrapping_sub(cur) >= additional {
        return cur;
    }
    self.grow_and_get(additional)
}
```

---

## 5. 无分支分派与零 `libc` 算法/系统调用纪律

- **无符号范围折叠**：判定 ASCII 数字优先写 `b.wrapping_sub(48u8) <= 9u8`（单次减法 + 单次比较），替代 `b >= 48u8 and b <= 57u8` 的双分支。
- **纯 Flurry 高性能数值内核**：不要依赖 C `snprintf` / `strtod`（既受 locale 影响又引入跨 ABI 间接开销）；数值格式化与解析采用纯 Flurry 算法（Jeaiii 整数格式化、Schubfach/Dragonbox 最短往返 `f64` 格式化、Eisel-Lemire 128 位 `f64` 解析）。
- **零 `libc` 系统调用纪律**：Linux x86-64 下底层操作系统交互（如 `mmap`/`mremap`/`clock_gettime`/`futex`/`read`/`write`）通过 `std.asm.X86.syscall0..syscall6` 直通内核，非 x86-64 目标用 `inline if` 保留可移植回退；默认内存分配由纯 Flurry 隔离 Slab 分配器（`MimAllocator` + `PageAllocator`）直接驱动，不引入 `libc` 依赖。

---

## 6. 运行时依赖 Allocator 与默认分配器零 `AllocErr` 范式

任何需要堆分配的容器、编解码器与协议接口，必须使用 Flurry 的运行时依赖 allocator 参数子句与 `std.mem.{DecideAllocErr, is_default_allocator, deliver_alloc}`，严禁硬编码全局 `SystemAllocator`：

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
        ...
        out
    } else {
        var out = Vec<u8, .A = A, .allocator = allocator>.with_capacity(input.len())!;
        ...
        out
    }
}
```

这套范式同时带来四项零开销收益：
1. **默认分配器零本体开销**：使用 `DefaultAllocator.default` 时，容器本体不存储 allocator 指针字段，内存布局与 C++/Rust 原生 `Vec` 相同。
2. **默认分配器零 `AllocErr` 噪声**：`Id<allocator> == Id<DefaultAllocator.default>` 时，`DecideAllocErr(allocator)` 归约为空错误行 `[]`（纯分配接口直接返回 `T`，含领域错误返回 `!DomainErr T`），OOM 时由 `deliver_alloc` 调用 `builtin.control.runtime_abort()` 中止；自定义/竞技场分配器路径自动保留 `![AllocErr]`（或 `![AllocErr, DomainErr]`）供调用方恢复。
3. **身份级类型安全**：不同运行时实例（如两个独立 `ArenaAllocator`）通过 `quote .allocator` 的身份在类型层区分，杜绝跨分配器混放与错误释放。
4. **结构精度特化（Precision 0 + Precision 1+）**：在编解码库中，用 Precision 0 泛化 blanket `impl` 桥接任意用户类型，再为原语、`str`/`String`/`Vec`/`Slice`/`?T` 提供 Precision 1+ 特化直通快路径，兼顾生态通用性与极限吞吐。
5. **分配器安全边界与复位／泄漏契约（DR-0012）**：
   - `std.mem.Allocator` 为 `pub unsafe trait`，`RawBlock.from_raw_parts` 为 `unsafe fn`；自定义高性能分配器须通过 `unsafe impl Allocator` 承担独占与对齐契约。
   - `Box.leak(self)` 与 `Box.into_raw(self)` 返回 `&alloc *T`：`DefaultAllocator.default` 下指针可自由跨函数返回并写入，局部 `ArenaAllocator` 等分配器下则受 `alloc` 生命周期约束（越界逃逸报 `E7306`）。
   - `ArenaAllocator` / `PoolAllocator` / `ScratchAllocator` / `FixedBufferAllocator` / `CursorAllocator` 的批量 `reset` / `reset_retain` / `rewind` 在长期设计中通过 HO-DOSL `outcomes kill(self.alloc_state_view())` 与 `quote .allocator` 容器隐式视图依赖实现零开销安全复位；在 HO-DOSL 分配器视图接线完成前，调用方须在确认所有该分配器上的活跃容器已析构后于 `unsafe` 块内调用。
