# 0362 遍历含字符串字面量的数组触发 E7305

在仓库根目录使用 Stage-0 luna 0.1.0 执行

```sh
./target/release/luna check issues/0362-string-array-iteration/repro.fl --sysroot library --cache-dir /tmp/luna-neo-wave1
./target/release/luna test issues/0362-string-array-iteration/repro.fl --sysroot library --cache-dir /tmp/luna-neo-wave1
```

两条命令均退出 1，在第 2 行的整个循环上报告 E7305
`cannot mutate read-only constant storage`。预期依照
[for 循环语义](../../docs/control-flow/basic.md) 与
[Array 的 IntoIterator 实现](../../library/builtin/mem/array.fl)
按值迭代一次。循环体只读取元素，迭代位置属于迭代器，字符串内容不需要写入。

把迭代对象改为 `["a"].into_iter()` 仍出现同一诊断。把数组和断言中的
`"a"` 都换成 `1u8` 后原生测试通过。此问题在模块可见性测试中遍历名称列表时出现。
