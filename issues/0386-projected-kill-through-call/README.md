# 0386 · 通过方法调用传递的字段失效误伤互斥锁

在 Linux x86-64 上使用 Stage-0 `6ff0ed559`，发布二进制 SHA-256 为
`72a30d5dd6d49c9f950e3a9a64d133f3a092dbbe3f02acbc00b3640c5ebe46b6`。

```sh
cache=$(mktemp -d)
for run in 1 2; do
    timeout 60 ./target/release/luna check issues/0386-projected-kill-through-call/repro.fl \
        --sysroot library --cache-dir "$cache" -j 1
    echo "$run $?"
done
```

冷、热缓存都退出 1。E7302 将第 22 行的 `self.append(value)` 标记为可能
使第 21 行借用的互斥锁失效，并在析构时拒绝该凭证。

预期两次检查都通过。`append` 的签名明确限定了 `kill(self.items.buffer(), .heap)`。
`gate` 是内联的兄弟字段。`modify(self)` 本身也没有声明终结整个接收者。
[0385](../0385-cold-mutex-field/repro.fl) 中相同的直接调用已经通过。
若将锁存放在被扩容的向量中，仍应拒绝跨扩容的凭证析构。
