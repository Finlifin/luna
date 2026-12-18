# 0382 · 离散位模式枚举的可选布局未利用空前缀

在 Linux x86-64 上从仓库根执行

```sh
./target/release/luna test issues/0382-pattern-enum-niche/repro.fl --sysroot library
```

Stage-0 的 SHA-256 为 `a0fcd6771c60b9c86b499358e17fe2607f87422565e84240183556de8edfd307`。
测试退出 1，输出 `plain 4 optional 8`。前两条断言通过，最后一条尺寸断言失败。

唯一变体要求最高位为 0。`try_from` 正确拒绝最高位为 1 的输入。
预期可选布局可选用未覆盖的一个编码表示空值，使两种类型均占 4 字节。
复现不声明自定义 `OptionCase`，不依赖编译器内部 ID、容器或文件格式。
