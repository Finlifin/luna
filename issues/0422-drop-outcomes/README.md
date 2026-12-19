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

[库迁移补丁](library.patch) 给可选值和错误结果的协议与实现同步补上
未使用的回调、默认值及载荷的析构效果。需在支持投影的编译器上验证。
在隔离副本根目录执行 `git apply issues/0422-drop-outcomes/library.patch`。
对同一组输入分别检查回调被调用和未被调用的分支，遗漏清理责任的
分支仍应被拒绝。不要给整组方法增加无条件的 `system()` 上界。
