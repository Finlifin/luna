# 0381 插入枚举成员后模式视图的跨模块增量编译结果与冷构建不同

在仓库根目录使用 Stage-0 release 复现。仅在临时副本的 `TokenTag` 中插入
一个未使用的成员，保持调用者、标签观察器和载荷读取器不变。

```sh
d=$(mktemp -d)
cp -R issues/0381-variant-view-cache "$d/pkg"
check_program() {
    timeout 60 ./target/release/luna build "$d/pkg" --sysroot library \
        --cache-dir "$d/$1" -j 4 -o "$d/app" || return
    status=0
    "$d/app" || status=$?
    printf '%s %s\n' "$1" "$status"
}
check_program shared
sed -i '/    empty,/a\    marker,' "$d/pkg/src/tokens.fl"
check_program shared
check_program fresh
```

在 x86_64 Linux 上三次编译均成功。首次程序返回 42，增量编译后返回 7，
使用同一份修改后的源码重新冷构建又返回 42。

`Token.value` 始终是正数，观察器均返回 `.value`，对应载荷仍是 42。
因此三次程序都应执行 `.value(v)` 分支。插入成员后枚举判别值变化，
依赖该值的匹配代码也需要失效。

在 [模块级 CGU 缓存](../../docs/compilation/fcu-architecture/04-downstream-no-package.md)
中，观察到 `main` 所在模块在两个缓存目录下使用了相同的 `.flobj` 文件名，
但对象内容不同。用下面的命令可比较两个缓存中共享文件名的产物。

```sh
for f in "$d"/fresh/cgu/cgu/*/*.flobj; do
    other="$d/shared/${f#"$d"/fresh/}"
    if test -f "$other" && ! cmp -s "$f" "$other"; then
        sha256sum "$f" "$other"
        nm --defined-only "$f"
    fi
done
```
