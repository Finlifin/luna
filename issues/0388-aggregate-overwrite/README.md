# 0388 · 整体替换聚合值时丢失已声明的字段失效路径

Linux x86-64，Stage-0 `12c82165c`，release 二进制 SHA-256 为
`afc2efd067b64da3d83709e5e8fa607ae5c2911578ef20eed8569d8c5f1b70ca`。

```sh
cache=$(mktemp -d)
file=issues/0388-aggregate-overwrite/repro.fl
for run in 1 2; do
    timeout 60 ./target/release/luna check "$file" --sysroot library --cache-dir "$cache" -j 1
done
timeout 60 ./target/release/luna check "$file" --sysroot library --no-cache -j 1
```

三次检查均退出 1。对 `self.*` 赋值报 E7301，要求额外声明
`kill(self.buffer())`。Pair 没有 buffer 方法或自定义 Drop，旧值只拥有
left 和 right 两个 Vec。契约已声明描述符修改、两个旧缓冲区的失效及堆效应。

将赋值改成下面两行后检查通过。再从契约中删除 `self.right.buffer()`
时，检查如期拒绝，指出缺失 `kill(self.right.buffer())`。

```flurry
self.left.* = Vec<u32>.new();
self.right.* = Vec<u32>.new();
```

整体替换也应校验各字段的失效范围。缺任一字段时仍须报错，替换前取得的
旧缓冲区视图仍须失效。真实触发点为 `packages/rope/src/tree.fl` 的 compact。
