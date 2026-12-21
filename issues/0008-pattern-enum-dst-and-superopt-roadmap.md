# Issue 0008: `std.text.utf8` 与 `json_kit_neo` 驱动暴露的 Pattern Enum 缺陷与超优化路线

- **日期**：2026-12-11
- **基线提交**：`391d119b`（`dev`）
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: §1 全部 6 项阻塞性编译器缺陷（#1 `.flimg` 持久化 `pattern_enums`、#2 `.dst true` 与 `'dst_deref`、#3 纯常量 `.discrete_tag true`、#4 分组位模式路径匹配、#5 完备 `pattern enum` 安全 `pure` `.as(...)` 与非完备 `try_from`、#6 `*Enum` 匹配降码）均已修复并由 `fcu_contract_parity_e2e` 与 `library/std/text/utf8.fl` 覆盖验证；§2 为后续位向量与模式匹配超优化性能路线图。
- **背景**：按最终语言设计（参考 `/home/fin/vilya/examples/2025-2-21-tagged-dynamic-sized-occurrence-type.fl` 与 `docs/control-flow/pattern-matching/bitvec.md`）基于 `pattern enum` + `BitVec` 代数重新实现了 `library/std/text/utf8.fl` 并新建了 `packages/json_kit_neo`，以此作为推动位向量超优化与模式匹配超优化的两个核心驱动案例。实际落地过程中暴露出 6 个编译器缺陷与明确的超优化目标。

---

## 一、阻塞性编译器缺陷（需上游修复）

### 1. [P0] `.flimg` 缓存未持久化 `Fcu.pattern_enums`，导致跨包 `pattern enum` 在热缓存下退化为 16 字节 tagged union

- **现象**：
  - `compiler/fcu/src/fcu.rs:272` 的 `Fcu.pattern_enums: RwLock<FxHashMap<DeclId, PatternEnumLayout>>` 未写入 `.flimg`（也未在加载 `.flimg` 时恢复）。
  - 冷编译 `library/std/text/utf8.fl` 时，`Utf8Byte` / `Utf16Unit` / `AsciiHexByte` 的 `pattern_enums` 元数据在内存中，`json_kit` 25/25 全部通过。
  - 下一次运行命中热 `std.flimg` 时，`fcu.pattern_enums.get(&decl)` 返回 `None`，`compiler/fcu_iir/src/llvm_emit.rs:861` 将 `Utf8Byte`（应为 `i8`）降级为普通 tagged union `{ i8, [1 x i64] }`，导致：
    1. 将 `(b0'bitvec).as(u8)` 传给泛型 `write_padding` 时触发 LLVM 验证失败：`Call parameter type does not match function signature! ... { i8, [1 x i64] } vs i8`；
    2. `transmute(b, Utf8Byte)` 跨 1 字节 / 16 字节读出栈垃圾，导致 `decode_utf8_step` 返回错误码点（如 `0x24` 读出 `224`），`json_kit` 6 项 UTF-8/surrogate 测试与 `json_kit_neo` 2 项 UTF-8 测试在热缓存下失败（而同包内的 `JsonByte`/`JsonKeyword4`/`JsonStringByte` 因不经 `.flimg` 全部正常通过）。
- **修复方向**：在 `.flimg` 序列化/反序列化中保存并恢复 `Fcu.pattern_enums`（含 `PatternEnumLayout`、`PatternEnumVariantSpec`、`PatternEnumFieldSpec`）。

---

### 2. [P0] `.dst true` 跨元素动态大小 `pattern enum` 与 `ptr'dst_deref` / 切片前缀匹配尚未实现

- **现象**：
  - `compiler/fcu_elab/src/nominals.rs:195` 未解析 `.dst` 配置，且第 464 行强制检查 `total_bits == exp_w`，拒绝 `Utf8CodePoint` 的 8/16/24/32 位变长变体：
    `pattern enum variant 'two' has width 16 bits, expected 8 bits`。
  - 无法像参考示例与 `docs/control-flow/pattern-matching/bitvec.md:104-113` 那样声明单一的：
    ```flurry
    enum Utf8CodePoint {
        .base_type u8,
        .discrete_tag true,
        .dst true,

        one: 0b0 (ascii: BitVec<7>),
        two: 0b110 (ys: BitVec<5>) 10 (zs: BitVec<6>),
        three: 0b1110 (xs: BitVec<4>) 10 (ys: BitVec<6>) 10 (zs: BitVec<6>),
        four: 0b11110 (ws: BitVec<3>) 10 (xs: BitVec<6>) 10 (ys: BitVec<6>) 10 (zs: BitVec<6>),
    }
    ```
- **现状**：`library/std/text/utf8.fl` 暂以固定宽度 `Utf8Byte` + `Utf8Seq2`/`Utf8Seq3`/`Utf8Seq4` 实现；待 `.dst true` 与跨元素匹配落地后将统一收拢到 `Utf8CodePoint`。

---

### 3. [P1] `.discrete_tag true` 仅含 `= expr` 常量变体（无 `0b...` 位模式变体）时忽略显式编码值

- **现象**：
  - `compiler/fcu_elab/src/nominals.rs:584` 仅在 `has_pattern_variants == true` 时写入 `fcu.pattern_enums`。
  - 若一个 `.base_type u8, .width 8, .discrete_tag true` 的 enum 全部由 `tab = 0x09`、`space = 0x20` 等常量变体组成（不含至少一个 `0b...` 变体），编译器静默退化为顺序 tag `0, 1, 2...`，导致 `transmute(0x20u8, JsonTokenByte)` 匹配 `.ws` 恒返回 `false`。
- **现状**：`json_kit_neo/src/grammar.fl` 中的 `JsonEscapeByte` / `JsonKeyword4` / `JsonDelimByte` 被迫附带一个 `0b1 (...)` 变体以激活 `has_pattern_variants = true`。

---

### 4. [P1] 分组变体内嵌位模式变体无法按路径匹配

- **现象**：
  - 在 `Utf16Unit` 中写：
    ```flurry
    surrogate.{
        high: 0b110110 (payload: BitVec<10>),
        low: 0b110111 (payload: BitVec<10>),
    },
    ```
    匹配 `.surrogate.high { payload: h }` 报错 `[E2201] enum Utf16Unit has no variant high`。
- **期望**：与普通分组变体一致，支持整组匹配 `.surrogate` 与叶路径解构 `.surrogate.high { payload: h }`。

---

### 5. [P1] 完备 `pattern enum` 缺少安全且 `pure` 的原始编码转换（`b.as(Utf8Byte)` / `try_from`）

- **现象**：
  - `Utf8Byte`（覆盖 `0x00..=0xFF`）与 `Utf16Unit`（覆盖 `0x0000..=0xFFFF`）对 `base_type` 完备，但当前只能写 `unsafe { builtin.mem.transmute(b, Utf8Byte) }`，且因 `transmute` 非 `pure` 导致 `utf8_byte`/`utf8_len`/`decode_hex_digit`/`parse_hex4_bytes` 等纯函数被迫去掉 `pure`（`[E7501]`）。
- **期望**：按 `docs/type/user-defined-types/enums.md` 补齐完备 `pattern enum` 的安全 `pure` 转换 `b.as(Utf8Byte)` 及非完备 `pattern enum` 的受检构造 `try_from(b) -> ?E`。

---

### 6. [P1] 对 `*Enum` 直接 `match`（`self match { ... }`）的 LLVM codegen 错误

- **现象**：
  - 对非 `Copy` 泛型枚举的方法 `fn f(*self)` 写 `self match { .null_val => ..., .bool_val(b) => ... }` 时，`fcu_elab` 正常通过并将载荷绑定为指针，但 `llvm_capi_builder.rs` 未先解引用 `self` 取 tag，直接生成非法 IR：
    `%pat_teq = icmp eq ptr %load_0, i64 3717925576020691248`。
- **另附**：直接把 `(pattern_enum'bitvec).as(u8)` 作为泛型函数实参（如 `dst.write_padding(0usize, (b0'bitvec).as(u8))`）未先落 `let r0: u8 = ...` 时，在热缓存场景下也放大了类型不匹配。

---

## 二、核心驱动目标：位向量超优化与模式匹配超优化清单

`library/std/text/utf8.fl` 与 `packages/json_kit_neo/src/{grammar,reader,writer}.fl` 刻意不写任何手写 256 字节 LUT 或手工位掩码，以便为编译器提供最干净的语义输入，目标是以高层声明式写法追平并超越手写 `packages/json_kit`：

1. **模式匹配超优化（Pattern-Matching Superoptimization）**：
   - `JsonByte.ws`（`0x09 | 0x0A | 0x0D | 0x20`）→ 合成单条 64 位位掩码测试 `(0x100002600u64 >> b) & 1`（零分支）。
   - `JsonByte.digit_nz`（`0x31..=0x39`）与 `zero or digit_nz`（`0x30..=0x39`）→ 合成单次无符号减法范围比较 `b.wrapping_sub(0x30) <= 9`。
   - `JsonStringByte` 热循环（`"` / `\` / `0x00..=0x1F` / `0x80..=0xFF`）→ 合成自动向量化 / SIMD `pshufb` + `pmovmskb` 32/64 字节批量扫描，直接取代 `json_kit` 中数百行手写 AVX2/SSE2 intrinsic。
   - `AsciiHexByte`（`0b01 (_: BitVec<1>) 00001..00110`）→ 合成无分支 `(b | 0x20) - 'a' + 10` 或 16 字节 SIMD LUT。
2. **位向量超优化（BitVec Superoptimization）**：
   - `std.text.utf8.encode_utf8_raw` 中 `Utf8Byte.lead2/3/4` + `Utf8Byte.cont` 的构造与 `'bitvec` 拼接 → 合成单条 `u16`/`u32` `pdep` / 最短移位-或写回。
   - `std.text.utf8.decode_utf8_step` 中 `(ys ++ zs).as(u32)`、`(xs ++ ys ++ zs).as(u32)`、`(ws ++ xs ++ ys ++ zs).as(u32)` → 合成 `pext` 或最短 SWAR 并行提取序列。
   - `parse_hex4_bytes` 中 `(d0'bitvec[0..4] ++ d1'bitvec[0..4] ++ d2'bitvec[0..4] ++ d3'bitvec[0..4]).as(u32)` → 合成 SWAR 4 字节乘法打包（零逐字节分支）。
