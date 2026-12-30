# 0459 通过绑定局部 owner 的模式视图取出 u32 后写入外部标量被 E7306 拒绝

ALG-083 在池化上下文中解构四字节状态编号时发现。最小例只有一个局部 owner、
一种变体和一个 u32 载荷，未使用编解码器、切片或分配器。

在仓库根目录执行，S0 为 x86-64 Stage-0，SHA-256 为
`a584a542b0157bb78f8f4dd9107b58fbf7622795afe25d43522c84ae81602bf2`。

```sh
python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin "$S0" -- \
    check issues/0459-pattern-view-scalar-write-rejected-e7306 --sysroot library --cache-dir tmp/ppm/cache
```

预期检查通过。载荷函数的结果类型恒为 u32，返回 `owner.number.*`。
写入者和接收者都不存储 owner 地址或依赖其存储的视图。
参见[可达性规则](../../docs/resource-management/reachability.md)关于无指针、无视图标量的说明。

实际退出 1，在 `src/main.fl:33` 报告 E7306，称 `out.* = id;` 令局部地址逃逸。
只将该行改为 `out.* = local.number;`，保留视图及解构，使用同一编译器与参数改为
`run`，程序退出 0。建议检查变体载荷已确定为标量后保留的可达性来源。
