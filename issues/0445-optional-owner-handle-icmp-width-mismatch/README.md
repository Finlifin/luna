# 0445 泛型接收者内部解构可选归属句柄生成不等宽 ICmp

最小例保留带默认分配器的泛型接收者、四字节离散编号、带归属参数的
双字段句柄，以及从同一接收者调用查找并解构 `?Handle<Self, owner>` 的方法。
不使用后缀自动机和 Link-Cut Tree。

## 复现

工作树根目录，基线 `34b378ca`，固定 Stage-0 SHA-256 为
`a584a542b0157bb78f8f4dd9107b58fbf7622795afe25d43522c84ae81602bf2`。

```sh
python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 \
    --luna-bin target/grand-challenge/stage0 -- \
    test issues/0445-optional-owner-handle-icmp-width-mismatch/repro.fl --sysroot library --cache-dir tmp/gsam/cache
```

实际退出码为 1，LLVM 在优化前拒绝不等宽的整数比较。

```text
Both operands to ICmp instruction are not of the same type!
%pe_opt_is_some = icmp ne i1 %niche_f, i32 -1
```

## 预期与对照

查到的句柄应返回宽度 5，越界查找应返回 0。离散枚举保留的空值编码宽度为
32 位，可选判别、物理字段提取和返回值布局都应使用一致的编码。
移除接收者的分配器参数、保留普通接收者和归属检查的对照用例已通过。

DS-27 的即席计数和长期句柄共用状态查找。前者直接读取状态的计数，
后者额外记录模式长度以追踪后续的状态拆分。两种路径都保留实测，
这里的内层可选句柄解构仍需编译器修复。
