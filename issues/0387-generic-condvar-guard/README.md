# 0387 · 泛型锁经条件变量等待后，新凭证被误判失效

在 Linux x86-64 上使用 Stage-0 `12c82165c`，发布二进制 SHA-256 为
`afc2efd067b64da3d83709e5e8fa607ae5c2911578ef20eed8569d8c5f1b70ca`。

```sh
cache=$(mktemp -d)
file=issues/0387-generic-condvar-guard/repro.fl
for run in 1 2; do
    timeout 60 ./target/release/luna check "$file" --sysroot library --cache-dir "$cache" -j 1
done
timeout 60 ./target/release/luna check "$file" --sysroot library --no-cache -j 1
```

三次检查均退出 1。第 11 行对返回凭证调用 `as_ptr()` 时报 E7302。
把 `Gate` 改为非泛型，去除两处约束并将字段改为 `Mutex<bool>`，检查通过。

`Condvar.wait_while` 消耗旧凭证，返回当前持锁凭证。示例没有保留等待前的
访问指针，条件恒为假，调用者应能通过返回值重新取得受保护数据。
仍应拒绝释放锁后继续使用等待前取得的旧视图。
