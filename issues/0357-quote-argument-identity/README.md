# 0357 Stage-0 在泛型构造中混淆两个运行时依赖实参

在 dev `696f62e0e` 的工作区用 Stage-0 luna 0.1.0 执行

```sh
./target/release/luna test issues/0357-quote-argument-identity/repro.fl --sysroot library --cache-dir /tmp/luna-neo-wave1
```

退出 1。第 41 行的 `Tree<src, .A = A, .allocator = alloc>.new()` 报
E2202，期望 `Tree<src, A, alloc>`，得到 `Tree<alloc, A, alloc>`。

按[运行时依赖类型](../../docs/type/runtime-dependent-type.md)，此处
`src: *u8` 与 `alloc: lift *A` 是独立依赖。构造方法返回 `Self`，
应保留两个实参各自的绑定，测试应通过。该问题影响在解析器泛型
构造器内创建同时绑定源快照和分配器的树。复现只依赖标准库。
