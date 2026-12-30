# 0426 Neo 将 builtin 的包权限和封闭操作表用于开放的 intrinsic

**待修复** · 基线 `dev@e57836435` · 以下定位来自源码核对，示例为待执行的验收用例。

普通包应当能声明自己的操作标签，并在 `unsafe` 中交给目标 pipeline。
Neo 在通用前端要求调用方和枚举定义方都属于受信包，随后按枚举名和变体名查询全局操作表。
即使只放开包权限，同名的独立声明仍可能套用内置操作的签名和语义。

## 语言边界

| 机制 | 谁可以定义 | 身份与验证 |
| --- | --- | --- |
| `'builtin` | 编译器定义封闭的符号集，仅六个内置包可以建立具名绑定。用户可调用公开绑定。 | 编译器识别符号，负责签名、阶段约束和执行语义。 |
| `'intrinsic` | 任意包可用 `^attrs.compilation.intrinsic_enum` 声明操作标签，调用需要 `unsafe`。 | 枚举变体的完整声明身份标识操作。目标 pipeline 决定支持范围、操作数约束、输出表示、硬件要求和执行语义。 |

开放的是操作标签集合。每个标签仍需解析到实际声明的变体。
不同 pipeline 可独立支持不同的操作集，也可在内部使用各自的封闭操作枚举。

依据见[操作标签与开放输入](../../docs/pipeline-projection/intrinsics.md#operation-tags-and-open-input-interfaces)、
[输出类型](../../docs/grammar/index.md#target-intrinsics-intrinsic)与
[目标验证](../../docs/pipeline-projection/target-validation-and-assembly.md)。

## 最小区分用例

在普通用户包中声明与已有操作同名的枚举，刻意传入两个操作数。

```flurry
^attrs.compilation.intrinsic_enum
pub enum Scalar {
    ctpop,
}

pub fn combine(a: u32, b: u32) -> u32 {
    unsafe { Scalar.ctpop'intrinsic(a, b).as(u32) }
}
```

通用前端应保留该包的 `Scalar.ctpop` 声明身份、两个有序输入和 `u32` 输出要求并交付 IIR。
只认识内置包中同名操作的 pipeline 应报告不支持该用户标签。
若另一条 pipeline 明确支持该声明的二元操作，则应按它自己的契约验证并降码。
这两条路径都不能从名称推断出统计单个整数中置位数的操作。

## 代码定位

1. [builtin 绑定识别](../../compiler-neo/elab/src/ingest.fl#L46)使用受信包检查。
   [intrinsic_application](../../compiler-neo/elab/src/expr_intrinsics.fl#L66)
   对调用来源和枚举定义包复用了同一检查。普通包在操作分派之前就会被拒绝。
2. [全局 BINDINGS](../../compiler-neo/body_ir/src/intrinsics.fl#L419) 将
   `Scalar.ctpop`、`builtin.str_byte_length` 等放在同一张表中。
   [from_names](../../compiler-neo/body_ir/src/intrinsics.fl#L815) 只比较两个字符串。
   [通用 elaboration](../../compiler-neo/elab/src/expr_intrinsics.fl#L117) 据此检查参数数量、
   SIMD 和续延签名，甚至为省略输出的 `Memory.representation_byte` 指定 `u8`。
3. [builtin 调用](../../compiler-neo/elab/src/expr_intrinsics.fl#L1347) 和
   [intrinsic 调用](../../compiler-neo/elab/src/expr_intrinsics.fl#L171) 都经
   [intrinsic_packet](../../compiler-neo/elab/src/expr_intrinsics.fl#L46) 生成 `RawOp.intrinsic_op`。
   [IIR](../../compiler-neo/iir/src/lower_call.fl#L470) 仍保留 `family` 和 `variant`，
   [分组标签测试](../../compiler-neo/elab/src/expr_intrinsics.fl#L1432) 也允许缺少 `checked_op`。
   但 [comptime 降码](../../compiler-neo/comptime/src/lower.fl#L272) 只取操作编号，
   [原生降码](../../compiler-neo/flow_ir/src/native_lower_intrinsics.fl#L3842) 还保留按名称和旧序号分派的路径。

## 修正范围与验收

- [ ] 审计现有操作表，区分编译器 builtin、内部 IR 操作和各 pipeline 的目标操作。
  在通用 IR 中明确区分 builtin 与 intrinsic。新增目标操作无需修改通用前端或通用 IR 枚举。
- [ ] 使用真实 sysroot 验证普通包可声明、跨包导入和调用标签。普通包直接建立 builtin 绑定仍须拒绝。
  未标记枚举、不存在的变体、缺少 `unsafe` 和非法实参表达式仍由前端拒绝。
- [ ] 覆盖上述同名用例及不同模块、分组变体、别名、重导出和跨包镜像往返。
  独立声明保持不同身份，同一声明经不同路径引用仍为同一标签。
- [ ] 紧接调用的 `.as(T)` 指定输出，省略时为 `void`，外围期望类型不能补全。
  由目标 pipeline 验证具体参数数量、类型、立即数、输出表示及硬件要求。
  不支持的标签须定位到调用并指明目标，不能误用同名实现。
- [ ] 保留实参的源码求值顺序、次数、移动与清理。在没有目标行为保证前，
  即使结果未用或为 `void`，通用优化也不能删除、复制或重排操作。
- [ ] 通过真实库接口回归数学、SIMD、原子、内存和架构操作。分别核对 comptime 与运行时消费者，
  不要求解释器执行任意目标指令，也不能用缺少全局操作编号判定标签在语言层非法。
