# 返回分支中的一次性回调被当作循环调用

在 Stage‑0 `3a9f2f6bf128353b24e38375e84baafa593524896f7a0be1de19cadcc9377787` 执行

```sh
./target/release/luna check issues/0411-returning-loop-callback/repro.fl --sysroot library --no-cache -j 2
```

预期退出 0。按[高阶函数的调用契约](../../docs/functions/higher-order-functions.md)，
只有可能再次调用时才要求保留捕获。这里初始次数为零时不调用，其余路径
只在退出循环的返回表达式调用一次。调用后的控制流无法回到循环头。

实际退出 1，在公开的转发者 `run` 处报 E7401。将 `f()` 移到循环之后，
删除循环内的 `continue` 和 `return`，保留递减与转发者，检查通过。
