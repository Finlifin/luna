# 0376 格式化原始字符串常量时丢失必要分号

在仓库根目录操作副本，保留原始输入。

```sh
p=$(mktemp -d /tmp/luna-raw.XXXXXXXX)
cp issues/0376-raw-string-const/main.fl "$p/main.fl"
./target/release/luna check "$p/main.fl" --sysroot library --cache-dir "$p/cache"
./target/release/luna fmt "$p/main.fl"
./target/release/luna check "$p/main.fl" --sysroot library --cache-dir "$p/cache"
```

第一次检查与格式化均退出 0。格式化器删除了 `@builtin.str.raw { hello };` 末尾的分号，
宏展开后得到 `const TEXT: str = " hello "`，第二次检查报 E2004 并退出 1。
期望格式化保留分号，前后两次检查都通过。
