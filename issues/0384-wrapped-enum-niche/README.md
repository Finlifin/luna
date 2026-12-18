# 0384 · 单字段包装没有传递枚举的未使用编码

在 Linux x86-64 上从仓库根目录执行

```sh
./target/release/luna test issues/0384-wrapped-enum-niche/repro.fl --sysroot library
```

Stage-0 `af71bc474` 的 SHA-256 为
`d541de59f5128384a8c77b3f5a7e7a4b6b71355155b2956d763e48e54e931214`。
直接枚举已经通过 0382。此例退出 1，输出 `ticket 4 wrapper 8 key 8`。

`Wrapper<Domain>` 只有一个 `Ticket` 字段，`Key` 是相同表示的 newtype。
这两种包装的值域都没有占用 `Ticket` 的保留编码。期望在布局和可选值
构造、匹配、提取中都能沿用该编码。优化必须区分外层缺席和内部已有
缺席值的情形，也不能假设所有结构体或自定义 `OptionCase` 都能这样处理。

此例记录一处布局优化缺口。保留单字段私有包装能让语义域检查只在
受检构造器中进行，避免暴露可从任意整数构造的域专用 ID。
