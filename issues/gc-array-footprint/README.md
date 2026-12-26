# 8 KiB 字节数组使 Stage-0 产生约 3.8 MB 机器码

在 Grand Challenge 的三分配器测试中，ALG-011 和 ALG-014 各自用
`Array<u8, 8192>.from_repeat(0u8)` 提供固定缓冲区。两个算法的逻辑摘要在
x86_64 和 QEMU aarch64 一致，代码体积主要来自数组的构造和按值交付。

[独立样例](repro.fl) 只构造数组并读取末元素。基线为 `05d9d21f` 的 sysroot，
Stage-0 的 SHA-256 前缀为 `6f8d6b22b426`。在仓库根目录执行

```sh
sed 's/8192/1024/;s/8191/1023/' issues/gc-array-footprint/repro.fl >tmp/small.fl
for file in tmp/small.fl issues/gc-array-footprint/repro.fl; do
    python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin "$S0" -- \
        build "$file" --opt-level 0 --sysroot library --cache-dir tmp/issue-cache -o tmp/array-sample
    readelf -WS tmp/array-sample | grep ' .text '
    nm -S -t d --size-sort tmp/array-sample | tail -6
done
```

| x86_64，-O0 | .text 字节 | VariadicArrayBuffer.into_array 字节 | 峰值 RSS MiB |
| --- | ---: | ---: | ---: |
| 1024 字节 | 471224 | 141183 | 143 |
| 8192 字节 | 3827672 | 1135743 | 244 |

两次构建都退出 0。大样例中 `into_array` 序言先保存六个寄存器，
再执行 `subq $0x27fc8, %rsp`，随后连续按单字节从参数栈加载并回存。
同一 8192 字节样例用 `--opt-level 2` 构建时，16.8 秒后进程树
RSS 达到 6270 MiB，超过 6144 MiB，harness 以 137 中止。尚无该级的产物。

在包含完整挑战逻辑的二进制中，单个 `into_array` 实例占 x86_64
的 1135743 / 4929905 字节，aarch64 的 2500584 / 9511612 字节。
建议检查大聚合参数和返回值在 LLVM 降低前后的表示是否按元素展开。
验收应同时看函数体大小、编译峰值和栈帧，保证按值移动、部分初始化清理和析构顺序不变。
