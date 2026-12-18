# 0395 · Trait 方法返回元组时 Self 未随接收者替换

Linux x86-64，Stage-0 `4915530de`。在仓库根目录执行以下命令。

```sh
cache=$(mktemp -d)
for file in issues/0395-trait-tuple-self/*.fl; do
    ./target/release/luna check "$file" --sysroot library --cache-dir "$cache"
    ./target/release/luna check "$file" --sysroot library --no-cache
done
```

两个函数均在泛型接收者上调用 trait 方法。`Self` 应绑定到接收者类型
`T`，包含作为普通编译期值传给 `Tuple` 的类型参数。预期两者均通过。

- `direct.fl` 直接返回 `Self`，两种缓存设置下均通过。
- `repro.fl` 返回 `Tuple<Self, Self>`，两次都报 E2202，
  `expected (T, T), found (Split, Split)`，退出码 1。
