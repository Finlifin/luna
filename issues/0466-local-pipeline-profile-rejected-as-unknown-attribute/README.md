# 0466 局部优化 profile 被拒绝为未知保留键

Wavelet Matrix 在位平面构造时批量执行掩码和动态重排，希望给这条热路径标注
`^attrs.pipeline.profile(.max_opt)`。缩减到只含标量加法的函数仍然失败。

## 复现

仓库根目录，基线 `e6917382`，Stage-0 SHA-256 为
`6f8d6b22b42634175c9ddfaed9b01e5b0cee7e723ebd5a25cdbd45f22ea70df9`。

```sh
python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 \
    --luna-bin /home/fin/luna/tmp/luna-arm64-s0 -- \
    check issues/0466-local-pipeline-profile-rejected-as-unknown-attribute/repro.fl --sysroot library --cache-dir tmp/wavelet-cache
```

退出码 1，在第 1 行报告 E2001，无法识别保留属性键
`__flurry_pipeline_profile`。

## 预期与影响

[官方属性表](../../docs/comptime/official-attribute-keys.md) 允许对 item 覆写优化档位，
[公开构造器](../../library/attrs/pipeline/mod.fl) 接受 Symbol 并构造同名键。
此示例应通过检查，优化阶段应只在标注函数应用指定档位。
[属性解析](../../compiler/fcu_elab/src/sigs.rs) 目前只识别 pipeline 的 projection 键。
需覆盖保留键注册、参数校验、档位传播和实际降码。仅让前端接受键不足以证明优化已生效。

DS-23 可独立检验 SIMD 逻辑，当前无法同时验收 F13 的优化属性要求。
