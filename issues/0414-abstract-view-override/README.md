# 穿过泛型 trait 边界后误接受不同的返回视图

使用 Stage‑0 `3a9f2f6bf128353b24e38375e84baafa593524896f7a0be1de19cadcc9377787` 执行

```sh
./target/release/luna check issues/0414-abstract-view-override/repro.fl --sysroot library --no-cache -j 2
```

按[抽象符号视图与封装边界](../../docs/resource-management/memory-views.md)，
穿过泛型约束时应保留具体规格成员和接收者。`T` 的实现可以覆盖默认的
`view`。例如，`view` 和 `other` 可以分别描述两个独立字段。

`Wrapper.get` 的签名只允许返回来自 `T.as(Access).view(self.left)`
的依赖，函数体却交付了 `T.as(Access).other(self.left)`。没有公开的
包含关系可以证明它符合要求。预期拒绝，实际退出 0，没有诊断。

作为正例，只将最后一个方法体中的 `alt(self.left)` 改成 `get(self.left)`，
使转发使用同一个成员和接收者，应当通过。
