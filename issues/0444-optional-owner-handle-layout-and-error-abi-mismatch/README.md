# 0444 DS-48 · 带实例归属的可选句柄大小和错误行返回值不一致

独立样例用 u32 保存编号。实现 OptionCase 的类型把 u32.MAX 留作空值，
离散枚举使用标签区间外的编码。所有非空样例使用有效编号。
测试保留相同大小和原值往返的断言。未定位到具体编译阶段。

| 测试 | 区别 | x86-64 Stage-0 结果 |
| --- | --- | --- |
| [control](control.fl) | 普通结构体 | 退出 0，大小相等 |
| [phantom](phantom.fl) | 普通类型实参 usize | 退出 0，大小相等 |
| [repro](repro.fl) | quote 归属参数 | 退出 1，本体 4 字节、可选值 8 字节 |
| [id](id.fl) | Id 实例身份类型 | 退出 1，本体 4 字节、可选值 8 字节 |
| [discrete](discrete.fl) | 泛型离散枚举与 Id | 退出 1，本体 4 字节、可选值 8 字节 |
| [abi](abi.fl) | 泛型分配器下从错误行取出可选值再 unwrap | 退出 1，LLVM 优化前调用参数验证失败 |
| [value](value.fl) | 改用可选模式解构 | 编译成功，运行输出 got 1，预期 7，测试退出 1 |

最后两例中，`get` 对 7 返回 `Item { raw: 7 }`。在 unwrap 版本中调用方提供
`{ i32 }`，被调用方期望 `{ i1, { i32 } }`。模式解构版本不调用 unwrap，
同一数值没有原样返回。实际决策图单独检查内部 Wire 的可选布局及外部 Edge 的本体大小，
越界经 DiagramErr 交付，未将本问题计为通过。

在工作树根目录设置 S0 指向 x86-64 Stage-0
`a584a542b0157bb78f8f4dd9107b58fbf7622795afe25d43522c84ae81602bf2`，逐个运行

```sh
for source in control phantom repro id discrete abi value; do
    python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin "$S0" -- \
        test "issues/0444-optional-owner-handle-layout-and-error-abi-mismatch/$source.fl" --sysroot library --cache-dir tmp/bdd/cache
done
```
