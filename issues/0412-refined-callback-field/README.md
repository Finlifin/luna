# 构造带回调精化的字段时没有验证值的前提

在 Stage‑0 `3a9f2f6bf128353b24e38375e84baafa593524896f7a0be1de19cadcc9377787` 执行

```sh
./target/release/luna check issues/0412-refined-callback-field/repro.fl --sysroot library --no-cache -j 2
```

[精化类型](../../docs/type/refined-type.md)要求在进入目标类型时验证受检对象。
按[回调契约](../../docs/functions/higher-order-functions.md)，`repeatable`
要求每次返回后仍能交付再次调用所需的捕获。这里公开的 `wrap` 未要求
`repeatable(f)`，传入的闭包调用一次就移出 `Ticket`，无法满足字段精化。

预期拒绝向字段写入缺少该证明的值。实际退出 0。即便消费者只调用一次，
也必须兑现字段本身的承诺。作为对照，在 `wrap` 的 `where` 中显式加上
`requires repeatable(f)` 后，同一调用点正确报 E7401。若同时把实参改为
无捕获的 `|| 42i32`，应当通过。
