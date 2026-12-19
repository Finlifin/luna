# 公开接口转移闭包时额外要求可重复调用

在仓库根目录执行

```sh
./target/release/luna check issues/0408-public-closure-transfer/repro.fl --sysroot library --no-cache -j 2
```

Stage-0 在第 19 行报 E7401，退出 1。只去掉 `wrap` 的 `pub` 后退出 0。

`wrap` 把传入的闭包移动到返回值中。调用方取回闭包并调用一次，调用时消耗
捕获的 `Ticket`。按照 [高阶函数契约](../../docs/functions/higher-order-functions.md)，
接口没有要求 `repeatable(f)` 时，公开性本身不能要求调用方提供重复调用证明。
预期两种可见性都通过检查，实际重复使用已被消耗的闭包仍应拒绝。
