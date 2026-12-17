# 0365 可选参数默认值中的 Self 关联常量

在 dev `3b938d80e` 的工作区执行

```sh
./target/release/luna check issues/0365-self-default-argument/repro.fl --sysroot library --cache-dir /tmp/luna-neo-wave2
./target/release/luna test issues/0365-self-default-argument/repro.fl --sysroot library --cache-dir /tmp/luna-neo-wave2
```

检查退出 0，原生测试退出 1，报 `assertion \`left == right\` failed`。
预期省略 size 时，Window.new().cap 等于 Window.DEFAULT_CAP 即 43。
只把默认值表达式中的 `Self.DEFAULT_CAP` 换成 `Window.DEFAULT_CAP`，原生测试通过。
此问题影响使用类型关联常量作为默认容量的构造函数。
