# 0431 ALG-015 · 编译期可求值的数组长度在传入类型实参时失去值

由静态 DFA 编译和逐模式插入缩减。两个用例都将编译期已知长度转换成
`usize` 后传给 `Array<T, N>`。预期直接写出长度表达式和先绑定到
`const` 再传入的行为相同，不影响数组构造或取切片。

在仓库根目录、基线 `f4fcd08f`，使用 Stage-0
`6f8d6b22b42634175c9ddfaed9b01e5b0cee7e723ebd5a25cdbd45f22ea70df9` 逐个运行

```sh
for file in issues/0431-array-type-argument-loses-comptime-length/*.fl; do
    python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin /home/fin/luna/tmp/luna-arm64-s0 -- \
        test "$file" --sysroot library --cache-dir tmp/ac-cache
done
```

| 用例 | 实测结果 |
| --- | --- |
| [length.fl](length.fl) | 退出 1，`from_comptime_list` 编译期构造报 E2503，expected integer value, got (vm-term <term>) |
| [named_length.fl](named_length.fl) | 退出 0，1 个测试通过 |
| [inline.fl](inline.fl) | 退出 1，`inline for` 中的字节数组在实例化 `builtin.cast_ptr` 时报告 expected `*Dst`, found `*_` |
| [named_inline.fl](named_inline.fl) | 退出 0，1 个测试通过 |

两组分别覆盖编译期值构造和运行期特化，尚未确认是否同一根因。ALG-015
保留编译期长度推导，并通过具名长度将结果用于静态存储和每个模式的数组类型。
