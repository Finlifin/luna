# 0456 固定整数数组被判定为逸出的字符串切片

ALG-051 的双堆计数器和变量表都按值归求解器所有。缩减后，返回类型
Counts 只含固定长度的 usize 数组和拥有缓冲区的 Vec。函数仅在初始化前打印常量，
没有返回文本引用，也没有把常量写进结构体。

- [直接构造数组](repro.fl) 的 run 退出 1，第 15 行返回 counters 时触发 E7505。
- [删除日志](control.fl) 的 run 退出 0，得到正确的计数。
- [使用 from_repeat 构造数组](repeat.fl) 保留相同日志，run 退出 0，得到正确的计数。

在工作树根目录，以 x86-64 Stage-0（SHA-256 前缀 a584a542b015）执行

```sh
for i in control repeat repro; do
    python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 \
        --luna-bin target/grand-challenge/stage0 -- run "issues/0456-owned-integer-array-mistaken-for-escaping-text/$i.fl" \
        --sysroot library --cache-dir target/grand-challenge/root4-cache
done
```

应区分数组初始化期间的临时存储和返回值实际持有的文本视图，保留对真正跨作用域文本借用的诊断。
