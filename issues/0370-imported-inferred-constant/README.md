# 热缓存下跨包实例化丢失常量的推导类型

`producer.matches_code` 在泛型函数中将一个 u8 和内部模块的 `const CODE = 7u8` 比较。
在仓库根目录用同一个空缓存顺序执行两次测试。

```sh
cache=$(mktemp -d)
for pass in 1 2
do
    timeout 180 ./target/release/luna test issues/0370-imported-inferred-constant/consumer --sysroot library --cache-dir "$cache" -j 1
done
```

预期两次均成功。实测首次运行通过，第二次返回 1，并在 CODE 处报告下列错误。

```text
failed to specialize `producer.matches_code` with 1 type arg(s)
type mismatch: expected `u8`, found `_`
```

对照实验中仅将常量声明改成 `const CODE: u8 = 7u8`，两次运行均成功。
