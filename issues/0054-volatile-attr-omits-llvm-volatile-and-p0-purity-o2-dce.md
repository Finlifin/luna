# Issue 0054: `^attrs.mem.volatile` / `^attrs.volatile` 未发射 LLVM `volatile` 访存且未降级纯度，导致 O2 删除/合并 MMIO 读写

- **严重度**: High（MMIO / 硬件寄存器易失访存静默错码：O2 删除连续写、合并连续读、错误附着 `nosync`/`memory(none)`/`memory(read)`；且未拦截与 `packed` 混用）
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `885c261d`, `b82b1467`. Originally: Open（在 Wave 2 基线 `dev@3f3dca1e` 上稳定复现）
- **影响子系统**:
  - `compiler/fcu_elab/src/ingest.rs`（第 271–305 行：忽略字段级 `volatile` 属性）
  - `compiler/fcu_verify/src/memory_effects.rs`（第 2797–2808 行：仅检查 `StaticAddress` 且未降级 `PurityTier::P0` / `MemoryEffect::Unknown`）
  - `compiler/luna/src/host/llvm_capi_builder.rs`（第 4975、4988 行：仅 `volatile_read`/`volatile_write` intrinsic 调用 `LLVMSetVolatile`，普通 `load`/`store` 完全未接通 `volatile` 标记）

## 1. 问题概述

根据规范与 `attrs` 官方文档，标注了 `^attrs.mem.volatile`（或 `^attrs.volatile`）的 `struct`、`newtype`、结构体字段与 `static`，其读写在 LLVM 后端必须发射 `load volatile` / `store volatile`，且纯度分析必须降级为 `P0`（禁止 `memory(none)`、`memory(read)`、`nosync`、`speculatable`），同时禁止与 `^attrs.packed.*` 混用。

然而在 Wave 2 二进制（`dev@3f3dca1e`）上实测 LLVM IR（`--opt-level 0` 与 `--opt-level 2`）发现，**整条 `^attrs.mem.volatile` 代码生成与纯度链路几乎完全断线**：

1. **`^attrs.mem.volatile struct` 与字段级 `^attrs.mem.volatile`**：
   - O0 生成的完全是普通 `store i32` / `load i32`（**零 `volatile` 指令**），函数属性仍为 `nosync willreturn memory(argmem: readwrite)`；
   - **O2 直接删除了第一次 MMIO 写入 `r.val.* = 1`，删除了 MMIO 读取 `r.val.*`**，并将 `main` 折叠成 `memory(none) { ret i32 2 }`！
2. **`^attrs.mem.volatile static`**：
   - O0 生成的是普通 `load i32`（**非 `load volatile`**）；
   - **O2 将两次连续 MMIO 读取 `let a = MMIO; let b = MMIO; a + b` 合并为单次普通 `load i32` + `shl i32 %ptr_load, 1`**，且函数仍被标记为 **`nosync willreturn memory(read, ...)`**！
3. **非法组合未拒绝**：`^attrs.mem.volatile ^attrs.packed.byte struct BadReg` 静默通过 `luna check` 与 `build`。

## 2. 权威规范依据

- [`docs/comptime/official-attribute-keys.md`](../docs/comptime/official-attribute-keys.md#L37):
  > `__flurry_volatile` (`attrs.mem.volatile` / `attrs.volatile`): 易失内存／MMIO 访问控制（要求 `struct`/`newtype`/字段级 `load volatile`/`store volatile` 与纯度 P0 降级）。
- [`docs/resource-management/runtime-purity.md`](../docs/resource-management/runtime-purity.md#L368-L377):
  > “无写入 ≠ 无事件。原子读取、volatile 读取、设备观察和某些同步操作有次数或次序语义。它们归入 P0，并保留更精确摘要供相应同步协议和优化规则使用。”
- [`library/attrs/README.md`](../library/attrs/README.md#L15):
  > “`attrs.mem.volatile`（及 `attrs.volatile`）：产生 `{ __flurry_volatile: true }`，标示易失内存／MMIO 结构体、newtype 或结构体字段；LLVM 后端对对应访问发射 `load volatile` / `store volatile`，程序纯度分析归入 P0（禁止 `memory(none)`/`speculatable`/`nosync`/`readonly`）。不允许以裸 key 或 definition configuration 形式附着，且不能与 `packed` 混用。”

## 3. 最小复现用例与 LLVM O2 证据

基线二进制：`/home/fin/luna/tmp/formals/deep-audit/luna-wave2`（`dev@3f3dca1e`），sysroot：`/home/fin/luna/tmp/formals/deep-audit/library-wave1`。

### 3.1 复现 A：`^attrs.mem.volatile` 结构体与字段在 O2 被删除写/读

```flurry
-- v1_volatile_struct_o2_dce.fl (与字段级 v2_volatile_field_o2_dce.fl 症状完全一致)
^attrs.mem.volatile
struct Reg { val: i32 }

fn mmio_write(r: *Reg) -> i32 {
    r.val.* = 1;
    r.val.* = 2;
    r.val.*
}

fn main() -> i32 {
    var r = Reg { val: 0 };
    mmio_write(r.ref)
}
```

**实际 O2 LLVM IR（`luna dump --emit llvm --opt-level 2`）**：

```llvm
; Function Attrs: mustprogress nofree norecurse nosync nounwind willreturn memory(argmem: write)
define fastcc noundef i32 @...mmio_write...(ptr noalias writeonly captures(none) initializes((0, 4)) %0) local_unnamed_addr #0 {
  store i32 2, ptr %0, align 4
  ret i32 2
}

; Function Attrs: mustprogress nofree norecurse nosync nounwind willreturn memory(none)
define fastcc noundef i32 @...main...() local_unnamed_addr #1 {
  ret i32 2
}
```

- `r.val.* = 1` **被死存储消除（DSE）删除**；
- `r.val.*` **被存储转发删除**；
- `mmio_write` 错误标为 `nosync`、`writeonly`、`memory(argmem: write)`；`main` 错误标为 `memory(none)` 且全部删空！

### 3.2 复现 B：`^attrs.mem.volatile static` 连续两次读在 O2 被合并为一次读 + 左移

```flurry
-- v3_volatile_static_o2_dce.fl
^attrs.mem.volatile
static MMIO: i32 = 7;

fn mmio_read() -> i32 {
    let a = MMIO;
    let b = MMIO;
    a + b
}

fn main() -> i32 { mmio_read() }
```

**实际 O2 LLVM IR**：

```llvm
; Function Attrs: mustprogress nofree norecurse nosync nounwind willreturn memory(read, argmem: none, inaccessiblemem: none)
define fastcc range(i32 0, -1) i32 @...mmio_read...() local_unnamed_addr #0 {
  %ptr_load = load i32, ptr @...MMIO..., align 4
  %ibin = shl i32 %ptr_load, 1
  ret i32 %ibin
}
```

- 两次 MMIO 读被 GVN/InstCombine 合并为 **1 次非 volatile `load i32` + `shl 1`**，且错误附着 `nosync` 与 `memory(read, ...)`！

### 3.3 复现 C：`^attrs.mem.volatile` 与 `^attrs.packed.byte` 混用未拒绝

```flurry
-- v4_volatile_packed_conflict.fl
^attrs.mem.volatile
^attrs.packed.byte
struct BadReg { a: u8, b: i32 }
fn main() -> i32 { let r = BadReg { a: 1u8, b: 2 }; r.b }
```

- **预期**: 静态拒绝（禁止 `volatile` 与 `packed` 混用）。
- **实际**: `CHECK OK`，且 O2 折叠为 `ret i32 2`。

## 4. 精准根因定位

1. **字段级 `volatile` 属性未被收集**：[`compiler/fcu_elab/src/ingest.rs`](../compiler/fcu_elab/src/ingest.rs#L271-L305) 只扫描 `hir::AttributeTarget::Definition(def_ow)`，未收集结构体字段级 `^attrs.mem.volatile` 到 `NominalHeaderData`（如 `volatile_mask` / `FieldFlags::VOLATILE`）；且未对 `DeclFlags::VOLATILE` + `packed_mode != 0` 做冲突校验。
2. **纯度分析未降级 P0**：[`compiler/fcu_verify/src/memory_effects.rs`](../compiler/fcu_verify/src/memory_effects.rs#L2797-L2807) 仅在 `ExprView::StaticAddress` 设置了 `clears_no_sync = true`，既未将 `purity_tier` 降为 `PurityTier::P0` / `memory_effect = MemoryEffect::Unknown`，也完全未在 `ReadPtr` / `WritePtr` / `PtrField` / `Field` 中检查目标类型或字段是否含 `volatile` 标记。
3. **IIR 与 LLVM 发射完全缺失 `volatile` 标志**：全局检索 `LLVMSetVolatile` 仅出现在 [`compiler/luna/src/host/llvm_capi_builder.rs`](../compiler/luna/src/host/llvm_capi_builder.rs#L4975) 与 [`L4988`](../compiler/luna/src/host/llvm_capi_builder.rs#L4988)（`volatile_read`/`volatile_write` intrinsic）；普通 `Load` / `Store` 指令从未携带或应用 `volatile` 标志。

## 5. 修复方向与关闭/验收条件

1. 在 nominal header 与字段元数据完整记录 `^attrs.mem.volatile` / `^attrs.volatile`（通过正式属性求值结果 `__flurry_volatile == true`，而非仅靠字符串子串匹配），并拒绝 `volatile` 与 `packed` 混用。
2. 在 `fcu_verify` 中，凡访问 `volatile` `static`、`struct`、`newtype` 或字段（含取址读写与投影读写），一律设置 `purity_tier = PurityTier::P0`、`memory_effect = MemoryEffect::Unknown`、`clears_no_sync = true`，确保 LLVM 不发射 `nosync`、`memory(none)`、`memory(read)`、`memory(argmem: ...)`、`speculatable`。
3. 在 `fcu_iir` 与 `llvm_capi_builder.rs` 为 `Load`/`Store` 指令增加 `is_volatile: bool`（或相应标志），当读写源/目标为 `volatile` 静态、类型或字段时调用 `LLVMSetVolatile(inst, 1)`。
4. **验收**：
   - `v1`、`v2` 在 `--opt-level 0` 与 `--opt-level 2` 的 LLVM IR 中均保留 `store volatile i32 1`、`store volatile i32 2` 与 `load volatile i32`，且函数不带 `nosync` / `memory(none)` / `memory(argmem: write)`；
   - `v3` 在 `--opt-level 2` 的 LLVM IR 中保留 **2 次独立的 `load volatile i32`**（不再合并为 `shl 1`），且不带 `nosync` / `memory(read)`；
   - `v4` 在 `luna check` 被静态拒绝。
