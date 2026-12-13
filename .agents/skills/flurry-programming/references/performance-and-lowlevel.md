# Flurry 高性能、位级合成与系统底层工程手册

本手册综合 `docs/style/performance-patterns.md`、`docs/program-synthesis/{bitvec-algebra,matching-automata}.md`、`library/std/{simd,text,ffi,mem}`、`packages/json_kit*` 与 `tmp/silver_term` 的 SOTA 实战经验。

核心原则：**先用清晰、语义可见的声明式表达让编译器看得见优化机会，再在实测热点上分层引入零拷贝、编译期烘焙、游标提升与 SIMD/SWAR，同时把 `unsafe` 与冷路径严格关在最小边界内。**

---

## 1. 让编译器优化器看得见语义（BitVec 与 Pattern Enum）

Flurry 的 `bitvec_opt` 与匹配自动机能从声明式位关系直接合成范围比较、位掩码、字节交换（`bswap`）与块扫描计划。切忌一开始就手写晦涩位掩码和 256 字节硬编码表：

1. **定宽字节/指令/码点分类 ⇒ `discrete_tag` 模式枚举**：
   ```flurry
   ^attrs.layout.base_type(u8)
   ^attrs.layout.width(8)
   ^attrs.layout.discrete_tag
   pub enum Utf8Byte {
       ascii: 0b0 (bits: BitVec<7>),
       cont: 0b10 (bits: BitVec<6>),
       lead2: 0b110 (bits: BitVec<5>),
       lead3: 0b1110 (bits: BitVec<4>),
       lead4: 0b11110 (bits: BitVec<3>),
       invalid: 0b11111 (bits: BitVec<3>),
   }
   ```
   - 全覆盖（如 `Utf8Byte`）直接安全转换 `b.as(Utf8Byte)`。
   - 部分覆盖（如 `AsciiHexByte`）用安全 `AsciiHexByte.try_from(b)` 返回 `?AsciiHexByte`，不用 `unsafe transmute`。
   - 连续编码的分组变体（`group.{ ... }`）在 LLVM 后端自动降为无符号范围检查。
2. **紧凑位域 ⇒ `^attrs.packed.bit`**（LSB-first，直接翻译为 `BitVec<W>`）：
   - 适合 1–8 字节标志位、协议头、紧凑格子属性（总位宽超过 256 位会触发 `[W_PACKED_BIT_WIDTH]` 警告）。
   - 支持直接 `s'bitvec` 与字段读写，禁止对内部字段取指针。
3. **位拼拆 ⇒ `'bitvec` + `++`（左高右低）+ `[lo..hi]`（索引 0 为 LSB）**：
   - 零拷贝像素/码点组装：`(0xFFu8'bitvec ++ b'bitvec ++ g'bitvec ++ r'bitvec).as(u32)`、`(ws ++ xs ++ ys ++ zs).as(u32)`。
   - 切勿用 `bits.as(u8)` 直接窄化（静态错误），先显式切片 `bits[0..8].as(u8)`。

---

## 2. 零拷贝数据面与缓冲区复用

1. **优先返回借用视图或 `std.string.CowStr`**
   - 常见无转义输入零分配借用（`CowStr` 在 `raw_cap == 0` 时零分配、无操作 `Drop`），仅在含转义/变换的慢路径才分配。
   - 入口做**一次**整段 UTF-8 校验（如 `validate_utf8_slice`），杜绝递归层层重复校验。
2. **总是为序列化/格式化/编码提供 `*_into` 复用入口**
   - 便捷 API：`to_json_string(*val) -> !DecideAllocErr(alloc) !SerializeErr String<...>`
   - 热循环零分配 API：`to_json_into(*val, out: *Vec<u8, ...>) -> !DecideAllocErr(alloc) !SerializeErr void`
3. **一次性前置预留与单次长度回写**
   - 固定宽度结构体/协议帧在 `pure comptime fn` 算出精确最坏字节预算，入口调一次 `reserve` / `ensure_spare`，热路径只推进本地指针寄存器 `cur`，结束时一次性同步 `Vec` 长度（避免每字节写回 `Vec.len` 引发别名屏障）。
4. **受控 `String.from_utf8_unchecked`**
   - 仅当写入路径由自身代码静态保证仅产出合法 UTF-8（纯 ASCII 结构符 + 已校验 `str` + 数值内核输出）时在 `unsafe` 内使用，并写明不变量注释。

---

## 3. 编译期烘焙（Comptime LUT 与 SWAR 64 位帧）

- **用 `pure comptime fn` 生成 `.rodata` 查找表**，杜绝手写 256 字节魔数表与运行时谓词双重维护（参考 `packages/fast_num/src/lib.fl`、`packages/json_kit/src/luts.fl`）：
  - 在 `pure comptime fn` 中复用同一套分类规则构建表，再打包为 `static Array<...>`。
- **编译期烘焙 SWAR `u64` 协议帧**（参考 `packages/json_kit/src/writer.fl`、`library/std/simd/swar.fl`）：
  - 对编译期已知键帧（如 `,"fieldName":`、HTTP 头名），在 `pure comptime fn` 烘焙小端 `u64` 常量字与有效字节掩码。
  - 写入侧确认剩余空间 `>= 8` 后单条未对齐 `u64` 写入 + `cur += exact_len`；读取侧先做单条掩码比对乐观快路径，未命中无缝回退通用乱序解析器（保持 100% 协议完备性）。

---

## 4. 寄存器提升游标、泛型特化与冷慢路径隔离

1. **泛型接口零开销特化**：对外签名保持泛型 `W :- ByteWriter`，内部通过 `inline if W == FastRawSink` 静态分派到寄存器游标快路径；非匹配分支在实例化期被完全剪除。
2. **短输入 SWAR + 长输入 `std.simd` 分级阈值**：
   - 短输入（如 `< 64B`）：8 字节 SWAR 位技巧（`std.simd.swar`），零调用开销，命中后 `m.trailing_zeros().as(usize).wrapping_shr(3u32)` 直接定位首字节。
   - 长输入：按 `build.target.is_arch(.x86_64)` + `build.target.has_feature(.avx512bw / .avx2 / .sse2)` 做 `inline when` 编译期分派，同时保留可移植 SWAR / 标量尾循环。
   - **重要**：在确认长度充足后处理完整块，尾部用标量循环；绝不先越界读取再清掩码位。
3. **冷慢路径隔离（`^attrs.compilation.cold` / `^attrs.compilation.inline_never`）**：
   - 将扩容（`grow_slow`）、转义字符解码（`read_escaped_slow`）、OOM 构造与罕见错误处理抽离为独立冷函数，保持热循环指令紧凑、寄存器压力最低；极小无分支热函数酌情标 `^attrs.compilation.inline_always`。
4. **无分支小技巧**：
   - ASCII 数字范围折叠：`b.wrapping_sub(48u8) <= 9u8`（1 次减法 + 1 次比较）。
   - 纯标量三元：`cond.select(a, b)`。
   - 零 `libc` 纪律：数值格式化/解析优先复用 `fast_num` 等纯 Flurry 内核，不调受 locale 影响的 `snprintf`/`strtod`；Linux x86-64 底层系统调用复用 `std.os.linux` / `std.asm.X86.syscall*` 并保留 `inline if` 可移植回退。
5. **DOD 布局与批量合批**：
   - 高频遍历多字段集合优先用 `soa_kit.SoaVec` 或平铺索引数组（如 `JsonDoc` 的 flat `nodes`/`entries` 池），避免指针追踪与碎片小分配。
   - 渲染/IO 热点做连续同态合批（如 `tmp/silver_term/src/gpu_renderer.fl` 的背景 span 合并与双阶段渲染减少管线切换）。

---

## 5. 安全、零样板的 FFI 与 `unsafe` 隔离规范

### 5.1 优先使用 `std.ffi.c` 声明式链接与强类型指针

1. **动态加载共享库 ⇒ `std.ffi.c.DynamicLink`**（参见 `tmp/silver_term/src/ft_font.fl`）：
   - 声明一次符号表，自动生成带 `Drop` 的句柄类型与 `instantiate(path: str) -> !LinkErr Self`。
   - 返回 `c.Ptr<T>` / `c.ConstPtr<T>` 的函数**自动包装为 `?c.Ptr<T>` / `?c.ConstPtr<T>`**（除非显式 `.non_null_return = true`），强制在 FFI 边界判空；弱符号 `.weak = true` 自动暴露为 `?FnTy`。
2. **静态链接 C 库 ⇒ `std.ffi.c.StaticLink`** 或私有 `mod c_abi { ^attrs.abi(.c) pub unsafe fn ...; }`：
   - 无 `extern` 关键字；C-ABI 函数必须具有空效应行。
3. **C 结构体映射 ⇒ `^attrs.packed.byte` 或匹配 C ABI 的结构定义**：
   - 用 `^attrs.packed.byte` 映射紧致 C 结构体覆盖，直接 `raw_read(FtFaceHead, addr)` 取强类型字段，消灭魔数偏移量；**注意**确认目标 C 结构体确实是 packed 还是按平台自然对齐（自然对齐 C 结构体请按对应字段与显式填充字段或 C ABI 布局声明，切勿把含自然对齐填充的 C 结构体盲目标为 `packed.byte`）。
4. **C 字符串 ⇒ `std.ffi.with_cstr(s, |cstr| ...)`**，不手写 `Vec<u8>` 逐字节拷贝再补 `0u8`。
5. **C 句柄封装**：
   - 非空不透明句柄用 `OptionCase`（如 `?PtyFd`、`?c.Ptr<T>`、`?VkHandle<Tag>`）消除 `-1`/`0` 哨兵。
   - 所有拥有型 FFI/OS 句柄立刻包进带 `impl Drop` 的结构（确保幂等清空，防止双重释放）。

### 5.2 `unsafe` 边界铁律

- **最小颗粒度**：不要把整段 60 行函数标成 `unsafe fn` 或用一个 `unsafe { ... }` 包住整个函数体；把不安全操作收束到单行原语或小型私有 `unsafe fn` 内。
- **不变量注释**：每个 `unsafe` 块前必须用一句 `-- SAFETY: ...` 说明为何满足对齐、边界、初始化、UTF-8 或生命周期前提。
- **禁止内部布局猜测**：绝不跨封装读取 `Vec`/`String`/`str`/`Slice` 的私有内存排布来替代其公开安全方法（除非是经性能画像证实且带 `is_supported()` 安全回退的极端微内核）。
- **状态码/哨兵封控**：C 风格的整型状态码（`-1`/`0`/`1`）只允许停留在经基准测试证实受寄存器压力制约的私有微内核内部，严禁越过模块边界进入公开 API。
