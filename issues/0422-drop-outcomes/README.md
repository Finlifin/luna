# 泛型值的析构效果投影未接通

在 `b9fde64d5` 使用 Stage‑0（SHA256 前缀 `592c07fe84a0`）执行

```sh
./target/release/luna check issues/0422-drop-outcomes/repro.fl --no-sysroot --no-cache -j 2
```

实际在第 4 行报 E5001，无法识别 `'drop_outcomes`。
按作者确认的析构效果投影，`discard` 的显式上界覆盖参数在退出时的清理，
此例应通过。该投影描述清理的效果，本身不执行清理，也不授权调用回调。

在可选值映射中，空分支没有调用回调，仍须清理其捕获。把这个分支
写成无效果会漏掉析构的副作用。详见[内存效果](../../docs/resource-management/memory-effects.md)。
