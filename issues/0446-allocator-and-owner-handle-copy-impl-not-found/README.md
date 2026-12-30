# 0446 DS-01 · 分配器与实例身份并存时未识别句柄的 Copy 实现

从同时持有多个动态树句柄的分配器测试缩减。两个程序都会在同一个表上显式
调用两次 `t.read<t.ref>(window)`，检查 `Id<owner> == Id<self>`。
`Window` 只有一个 usize 字段，显式实现了 Clone 与 Copy。依据
[运行时依赖类型](../../docs/type/runtime-dependent-type.md) 和复制协议，
预期两次调用都得到 2，和为 4。

在仓库根目录、基线 `34b378ca`、固定 Stage-0 SHA-256
`a584a542b0157bb78f8f4dd9107b58fbf7622795afe25d43522c84ae81602bf2` 依次运行

```sh
for file in issues/0446-allocator-and-owner-handle-copy-impl-not-found/*.fl; do
    python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 \
        --luna-bin target/grand-challenge/stage0 -- \
        test "$file" --sysroot library --cache-dir tmp/linkcut-cache
done
```

[显式分配器与 owner](repro.fl) 退出 1。在第 44 行第二次使用 window 时报 E7402，
第一次调用被分析为移动。[用 T 携带表类型](owner_type.fl) 退出 0，断言通过。
后者仍将表的分配器身份包含在 T 中，owner 也保持为同一表的指针。

[原有 owner 推断问题](../0447-custom-allocator-window-owner-inference-fails/README.md) 可以通过显式指定 owner
消除。本例两次调用都已经显式指定。请检查仿射分析查询 Copy 时，涉及
`lift` 与普通 quote 的 impl 环境和接收者实例是否完整对应。
