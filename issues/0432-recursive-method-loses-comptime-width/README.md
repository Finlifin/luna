# 0432 DS-11 · 递归方法的位置 comptime 实参丢失

[最小用例](src/main.fl) 的运行时方法将编译期参数 width 逐层减半。
按[实例化规则](../../docs/comptime/normalization-and-instantiation.md)，
各层应依次观察到 64、32、16、8、4、2、1。运行时计数器独立限制递归深度。

在基线 `55219a7c` 根目录运行，Stage-0 SHA-256 为
`6f8d6b22b42634175c9ddfaed9b01e5b0cee7e723ebd5a25cdbd45f22ea70df9`。

```sh
python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin /home/fin/luna/tmp/luna-arm64-s0 -- \
    test issues/0432-recursive-method-loses-comptime-width --sysroot library --cache-dir tmp/veb-cache
```

实际退出 1。首层输出 64，之后六次输出 0，断言失败。
DS-11 的递归宽度改用 `where width: usize` 和显式 `<width / 2usize>` 子句。
