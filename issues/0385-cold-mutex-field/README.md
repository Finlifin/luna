# 0385 · 持锁期间扩容相邻字段的 E7302 随缓存改变

在 Linux x86-64 上使用 Stage-0 `eeadafcbc`，二进制 SHA-256 为
`de8c89170b4d98b62b40a2ff3e13e694d60e65b4330397b2a235e141f8745162`。
从仓库根目录执行以下命令，两次之间保留同一缓存和源码。

```sh
cache=$(mktemp -d)
for run in 1 2; do
    timeout 120 ./target/release/luna check issues/0385-cold-mutex-field/repro.fl \
        --sysroot library --cache-dir "$cache" -j 1
    echo "$run $?"
done
```

首次退出 1，E7302 指向第 13–16 行。诊断将第 15 行的 `self.items.push(value)`
标为可能使持锁凭证所借用的存储失效。再次执行退出 0，没有诊断。

`gate` 和 `items` 是不同字段。向量扩容会使原有缓冲区失效，签名已声明该效应。
凭证借用的是互斥锁，代码没有持有向量元素的引用。预期两次检查均通过。

在本次 ID 迁移前后的 `compiler-neo/base` 快照上均观察到首次失败、第二次通过。
此例只依赖标准库。另见 [0356](../0356-source-map-cold-cache-view-diagnostics.md)
的缓存相关诊断，目前尚未确认二者具有相同根因。
