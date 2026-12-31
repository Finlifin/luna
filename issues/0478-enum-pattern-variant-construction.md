# 0478 — Enum pattern variant 正常构造缺口

**状态**：已定位，待修复（Neo Stage-1）。

## 问题描述

依据 [docs/type/user-defined-types/enums.md](../docs/type/user-defined-types/enums.md)（三路 pattern variant 规则与位模式定义），`enum` 中的 pattern variant（`id: pattern`）不仅应支持模式解构，还应能够按其静态分类与普通 variant 一样正常构造（单元 `E.a`/`.a`、单载荷元组 `E.b(v)`/`.b(v)`、结构体 `E.c { x: v }` / `E.c { x }`）。

当前 Neo 已支持基础的 `BitVec<W>` 位域与区间模式构造，但存在以下 5 处具体缺口导致多种合法 pattern variant 无法正常构造：

1. **无符号定宽整数位域类型被拒**（如 `packet: 0b10 (kind: u2) (payload: u4)`、`reg: 0b001 (rs: u5)`）：
   - `compiler-neo/elab/src/discrete.fl:158, 277` 硬编码要求 `tag_of(field) == .primitive_bitvec`，拒绝无符号定宽整数；
   - `compiler-neo/comptime/src/discrete_vm.fl:32-38, 164-169`、`compiler-neo/pool/src/discrete.fl:709`、`compiler-neo/backend_llvm/src/emit_encoding.fl:78, 208, 259` 同样硬编码 `primitive_bitvec`。
2. **Struct pattern variant 简写字段初始化 `E.tagged { tag }` 失败**：
   - `compiler-neo/elab/src/expr_errors.fl:1345-1349`（`fn constructor`）假设每个具名实参必为 `.property` 节点（带子节点 0），未像 `typed_record` 那样支持 `{ tag }` 简写，且未校验 `entry.named` 与 `.product`/`.call` 形态一致。
3. **位模式中的编译期 `<expr>` 段被拒**（如 `0b10 <CONST> (x: BitVec<4>)`）：
   - `compiler-neo/elab/src/discrete.fl:154, 273` 与 `compiler-neo/elab/src/infra_headers.fl:383` 仅接受 `.pattern(_)` 子节点，拒绝解析器已产出的 `.expr(_)` 段。
4. **`as_bind` 覆盖常量/标量字面量模式被拒**（如 `exact: 0xFF as raw`）：
   - `compiler-neo/elab/src/discrete.fl:206-226` 仅处理 `range_pat`/`wild` 及 `allow_scalar = false` 的 `bitvec_pat`，拒绝 `const_pat` 与标量字面量。
5. **编码 enum 的常量全局初始化折叠直接退出**：
   - `compiler-neo/backend_llvm/src/emit_globals.fl:405-415` 对 `desc.encoding.is_some()` 的 `.variant_unit`/`.variant_value` 直接返回 `false`。

## 验收

- 单元、单载荷元组、结构体（含 `{ field }` 简写）三种 pattern variant 均可正常构造与解构，覆盖 `BitVec<W>` 与无符号整数位域（`u2`/`u4`/`u5`/`u8`）、`<expr>` 编译期位段、`as_bind` 常量模式以及 `const`/`static` 编码 enum 初始化；
- 越界/非法域值在 comptime 报编译错、在 runtime 触发 trap，保持互斥与域校验不变式。
