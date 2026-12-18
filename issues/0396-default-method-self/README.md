# 0396 · 默认方法实例化时构造器的 Self 被替换为 trait

Linux x86-64，Stage-0 `4915530de`。在仓库根目录运行。

```sh
out=$(mktemp -d)
for name in repro explicit; do
    ./target/release/luna build "issues/0396-default-method-self/$name.fl" \
        --sysroot library --no-cache -o "$out/$name" && "$out/$name"
    echo "$name exit $?"
done
```

两例都应将接收者放入 `Wrapper<Item>`，运行后返回 42。
使用默认实现时，Stage-0 在 `wrap` 特化时报
`type mismatch: expected Wrap, found Item`，构建退出 1。
将同一方法体移到显式 impl 后，构建成功且程序返回 42。
换用 `--cache-dir` 结果相同。

真实触发点是 `Iterator.intersperse` 的适配器构造。原先的
`Clone` 约束和更精确的分隔符借用契约下均能复现。
