# 闭包参数逃逸检查没有区分 connect 的来源形参

在 dev 的 `8de36d5a5` 上运行

```sh
./target/release/luna check issues/0415-callback-connect-source/repro.fl --sysroot library --no-cache -j 3
```

Stage‑0（SHA256 前缀 `1e8cf1e43067`）对 `apply` 报 E7306。
`visit` 只读取第一个参数，唯一可能向外传递的来源是第二个参数
`q'cell`。调用点给它传的是整数字面量，闭包参数 `p` 没有传给该槽。
因此闭包满足 `nonescaping_args`，预期检查通过，程序返回 42。

去掉 `and connect(q'cell, .external)` 后检查通过。反向对照是将
`q'cell` 换成 `p'cell`，此时确实可能保留闭包参数，必须拒绝。

`compiler/fcu_verify/src/memory_effects.rs` 的 `has_param_connect`
把存在任意形参连接和任意实参引用闭包参数分别求值。应先按连接来源
映射到对应实参，再检查该实参携带的依赖。
