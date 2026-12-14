# Issue 0014 · meta 方法发布尚不能表达的三类声明

> **状态：已实现（`dev@0f088ce8`，2026-12-14）** — `META-01`（`FunctionBuilder.{add_return_reach, return_reach_params}` 与 `SignatureGuarantee::Reach` E7304 接线）、`META-02`（`.comptime_fn`/`.pure_comptime_fn` 与命名可选默认参数 `.flimg` 持久化及求值）及 `META-03`（`ImplBuilder.{new_trait, set_assoc_type}` 经 `.build_trait_impl'builtin` 发布）均已落地并通过 `fcu_builder_publication_e2e`（8/8）与 `fcu_comptime_method_stage_e2e`（2/2）端到端验证。

2026-12-13 核对 `dev@bb7e71a1`。三项均为已知功能缺口，状态为待实现。
当前支持范围见 [meta 受检定义构造](../library/meta/definitions/README.md#具体结构体和固有方法的发布)。
下文区分已覆盖的拒绝行为和将来需要补齐的正例。仅核对现有接口、用例和既有验收记录，本轮未重跑编译器。

## META-01 · 公开方法不能在草稿中声明返回值依赖哪个参数

按[可达性接口边界](../docs/resource-management/reachability.md#接口边界与推导边界)，
公开接口必须在签名里声明对输入的借用。包内方法可以从正文推导。
例如手写的公开固有方法可以给出完整签名。

```flurry
pub fn answer(input: *i32) -> &input *i32 = input;
```

[FunctionBuilder](../library/meta/definitions/functions.fl#L19) 能分别接收形参、返回类型和方法体，
但没有把返回来源绑定到形参 `input` 的入口。给 `set_effect_row` 传代数效应行也不能表达这个关系。
因此作者可以根据 E7304 修正手写签名，在生成方法上却无法做同样的修改。

| 签名路径 | 已有证据 | 预期 |
|---|---|---|
| 手写公开方法带 `&input` | 既有 `static_reach_ok` 在 O0、O2 均返回 19 | 保持 |
| 公开方法省略来源 | 手写 `static_reach` 和生成 `builder_reach` 均报 E7304 | 保持，未调用的方法也要检查 |
| 包内生成方法省略来源 | 既有 `builder_private` 在 O0、O2 均返回 19 | 保持包内推导 |
| 公开生成方法带 `&input` | 草稿缺少表达入口 | 补齐与手写声明对应的正例 |

表中的归档数据来自上一轮本机 `tmp/formals/abi-acceptance/coherence.json`，不随仓库分发。
仓库内的[生成方法测试](../compiler/luna/tests/fcu_builder_publication_e2e.rs#L55)覆盖未调用的公开方法和包内推导。

**验收**　同一公开方法分别用源码和构造器声明。调用方通过公开接口取得相同结果，
无需把方法改成包内可见。对两个同型参数分别指定来源时，签名应保留作者选择的参数。
缺少来源和引用不存在的形参应有可定位的诊断。

## META-02 · 草稿可以指定 comptime 阶段，发布目前只接受 runtime

[阶段设置](../library/meta/definitions/functions.fl#L76)保留调用者选择的阶段。
[草稿校验](../library/meta/definitions/functions.fl#L137)只接受 `.runtime_fn`。
现有[发布测试](../compiler/luna/tests/fcu_builder_publication_e2e.rs#L178)使用本包的
`Record` 和常量正文 `17i32`，设置 `.comptime_fn` 后要求得到 `BuildErr.InvalidStage`。
该断言记录了当前支持范围。生成器作者仍无法发布与手写编译期方法等价的成员。

**验收**　对照[手写方法的阶段测试](../compiler/luna/tests/fcu_comptime_method_stage_e2e.rs#L54)，
使生成的编译期方法能在运行期函数中对常量实参完成折叠。仅在运行期才有值的实参应在检查阶段报告 E2268。
分别覆盖位置实参、具名实参和接收者。保留现有测试中与阶段无关的目标归属检查。

## META-03 · trait 实现草稿无法发布，调用者也无法区分未支持与实际冲突

[ImplBuilder.new_trait](../library/meta/definitions/impls.fl#L39) 能记录目标与 trait，
`set_assoc_type` 能设置关联类型。[publish](../library/meta/definitions/impls.fl#L96)
在草稿校验通过后，遇到 trait 目标或非空关联绑定就直接返回 `BuildErr.ConflictingImpl`。
普通固有方法批次在发布服务判定冲突时也使用该错误。因此即使调用者只提交第一份 trait 实现，
也不能据此判断是否已有冲突声明。此项依据公开库接口和控制流程，未做原生执行。

**验收**　使用本包定义的 trait 和目标类型，发布带关联类型的一个实现，通过普通 trait 约束调用其方法，
核对关联类型和手写版本一致。再提交实际冲突的批次，检查旧实现保持可用且失败批次不发布成员。
未接通的声明类别应当能与实际冲突区分，具体诊断形式留给接口设计决定。
