# 0394 · 调用者未验证 quote 指针的分离前提

Linux x86-64，Stage-0 `4915530de`。两个用例均无需 sysroot。
按[内存效果的别名规则](../../docs/resource-management/memory-effects.md)，
调用者必须证明被调函数声明的分离前提。运行时依赖参数同样传递指针身份。

```sh
cache=$(mktemp -d)
for file in issues/0394-quote-separation/*.fl; do
    ./target/release/luna check "$file" --no-sysroot --cache-dir "$cache"
    ./target/release/luna check "$file" --no-sysroot --cache-dir "$cache"
    ./target/release/luna check "$file" --no-sysroot --no-cache
done
```

- `repro.fl` 将同一指针传给普通参数和 quote 参数。实例化后前提为
  `separated(x, x)`，应报 E7307。Stage-0 三次均以 0 退出。
- `disjoint.fl` 使用新建局部变量的地址，应通过，Stage-0 三次均通过。
- Stage-1 在三种缓存模式下均拒绝前者并接受后者。
