# 0435 ALG-063 · 模式视图中两个 `BitVec<64>` 被判为不同类型

[复现](repro.fl) 用 `VariantPatternView` 投影只有一位为真的位集。
返回类型经 `View(.changed)` 得到 `BitVec<64>`，分支直接读取同类型的字段。
预期运行时解构成功，转换得到 32。实际在第 28 行收到 E2202，诊断同时打印
`BitVec<64> (def #5264)` 和 `BitVec<64> (type #39)`。
[对照](control.fl) 将转换放在投影内，改为投影 u64，得到 32。

在 worktree 根目录设置 `S0` 为固定 x86-64 Stage-0
`a584a542b0157bb78f8f4dd9107b58fbf7622795afe25d43522c84ae81602bf2` 后执行

```sh
for case in control repro; do
    python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin "$S0" -- \
        test "issues/0435-pattern-view-rejects-equal-bitvec-widths/$case.fl" --sysroot library --cache-dir tmp/andersen/cache
done
```

对照退出 0，复现退出 1。差异仅定位到视图载荷边界，未确定类型身份丢失的阶段。
