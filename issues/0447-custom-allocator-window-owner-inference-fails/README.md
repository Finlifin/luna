# 0447 ALG-019 · 同一实例的窗口在自定义分配器下推断失败

`Window` 同时引用分配器与所属 `Table`。两份用例都将当前表创建的窗口交给
该表的 `read`，并要求 `Id<owner> == Id<self>`。按[运行时依赖类型](../../docs/type/runtime-dependent-type.md)，
窗口携带的两个身份都应保留，传入同一张表时要求成立。

在 `dev` 基线 `05d9d21f` 根目录运行，Stage-0 SHA-256 为
`6f8d6b22b42634175c9ddfaed9b01e5b0cee7e723ebd5a25cdbd45f22ea70df9`。

```sh
for f in inferred explicit; do
    python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin /home/fin/luna/tmp/luna-arm64-s0 -- \
        test "issues/0447-custom-allocator-window-owner-inference-fails/$f.fl" --sysroot library --cache-dir tmp/query-cache
done
```

[推断](inferred.fl) 在 `t.read(window)` 退出 1，报告 E2202，预期
`Window<ArenaAllocator, _>`，实际 `Window<ArenaAllocator, _, _>`。
[显式参数](explicit.fl) 仅把调用改成 `t.read<t.ref>(window)`，退出 0，得到 2。
ALG-019 在分配器泛型中保留显式 owner，另外用[跨实例拒绝例](../../tests/grand_challenge/gc_alg_strings/reject/alg_019/src/main.fl)
检查真正的身份不等必须触发 E2237。
