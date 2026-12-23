# 基础协议

现有资源（Once/Clone/Copy/Drop）、转换、语法制导 pattern view、运算、迭代和 Hash/Default 协议归这里。两阶段分治遵循统一策略：用户会在 comptime 与 runtime 直接调用的同名协议（如 Eq/Ord/Hash/Add..Not/Implies/Default 等）由 runtime trait 与 meta 中的 `pure comptime trait Comptime*` 分别承担；仅由编译器分派的协议（如 pattern view、VariadicCollector 等）在单 trait 内以 `^attrs.comptime_phase` 提供 comptime phase 实现。容器实现与分配策略属于 std。

## 迭代回调的调用次数

`foreach`、`find_map`、`reduce`、`try_reduce` 和 `try_foreach` 都可能多次调用同一个回调。
这些方法要求 `requires repeatable(f)`。闭包可以通过指针更新外部状态，但不能在一次调用中
移走下次调用仍需使用的捕获。转发不透明回调的公开函数也要交付这项证明。
详见[高阶函数契约](../../../docs/functions/higher-order-functions.md)。

## 可失败的迭代消费

`Iterator.try_fold(initial, f)` 按生产顺序将累积值和当前元素交给
`f: fn(A, Item) -> !E A`。成功值成为下一轮累积值；首个错误立即结束
这次消费，按普通错误结果 ABI 返回 `!E A`。空输入直接成功返回 initial。
`Iterator.try_foreach(f)` 接收 `fn(Item) -> !E void`，同样在首个错误处
停止，空输入成功。两个接口均支持带环境的回调。

```flurry
fn require_true(previous: bool, item: bool) -> !bool bool {
    if not item {return error false;}
    previous and item
}

fn check_items() -> !bool bool {
    let first: ?bool = true;
    let second: ?bool = false;
    first.as(Iterator).chain(second).as(Iterator).try_fold(true, require_true)
}
```

这两个方法使用 inline fn 与 emit_item handler 联合展开。错误是普通返回值，
不会作为代数效应重新派发。失败后不再调用下游回调，也不继续生产后续元素；
未生产的源资源及回调捕获仍须清理。累积值、元素和错误载荷都可为仿射值，
接口不要求它们实现 Copy 或 Clone。回调已经接收的资源遵守其普通调用责任，
返回给调用者的错误载荷不在消费方法内部提前析构。

真实 sysroot 验收入口：
`python3 -B development/library_check.py --stage sysroot-fallible-iteration --timeout 300`。
