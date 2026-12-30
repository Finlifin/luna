# 0440 ALG-006 · 编译期位置类型参数上的两相 trait 调用丢失实现

从双阶段 `MatroidOracle` 的编译期小规模穷举缩减。按照
[Trait 的 comptime/runtime 两相](../../docs/comptime/the-comptime-phases-of-traits.md)，
`Choice<u8>` 的运行期和编译期成员分别由 `impl` 和 `comptime impl` 提供。
四例都把 `Positive` 用作实现类型，预期 `accepts(1u8)` 求值为 true。

基线 `40c9ffff`，固定 x86-64 Stage-0 SHA-256
`a584a542b0157bb78f8f4dd9107b58fbf7622795afe25d43522c84ae81602bf2`。
在仓库根目录依次运行

```sh
for file in issues/0440-comptime-type-parameter-loses-trait-implementation/*.fl; do
    python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 \
        --luna-bin target/grand-challenge/stage0 -- \
        test "$file" --sysroot library --cache-dir tmp/matroid-cache
done
```

| 用例 | 形式 | 实测 |
| --- | --- | --- |
| [qualified.fl](qualified.fl) | `T: Type` 位置实参，`requires T :- Choice<X>`，显式限定 trait | 退出 1，E2503，missing comptime body for accepts |
| [method.fl](method.fl) | 同样的形参和约束，直接写 `T.accepts(x)` | 退出 1，E2503，NamedField on Nominal |
| [clause.fl](clause.fl) | `where X, T :- Choice<X>`，同样显式限定 trait | 退出 0，断言通过 |
| [concrete.fl](concrete.fl) | 直接用具体类型选择成员 | 退出 0，断言通过 |

请检查编译期位置参数绑定时，类型值的协议见证是否能传递给静态成员调用。
ALG-006 在泛型穷举中采用第三种形式，运行期仍以位置实参传递实现类型。
