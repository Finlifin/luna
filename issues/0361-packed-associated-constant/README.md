# 0361 对打包结构的关联常量调用值方法得到先前局部值

在 dev `696f62e0e` 的工作区使用 luna 0.1.0 执行

```sh
./target/release/luna check issues/0361-packed-associated-constant/repro.fl --sysroot library --cache-dir /tmp/luna-neo-wave1
./target/release/luna test issues/0361-packed-associated-constant/repro.fl --sysroot library --cache-dir /tmp/luna-neo-wave1
```

静态检查退出 0，原生测试退出 1，打印 `1 1`。预期输出 `1 0`。
局部变量 `f` 从打包结构常量 `Flags.NONE` 初始化，再按值修改
`active`。第二次调用以原始常量为接收者，应仍读到全零位。
该偏差影响语法树修饰符与初始值的比较及显示。
