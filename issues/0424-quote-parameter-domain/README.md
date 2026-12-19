# 0424 未标注 lift 时没有检查名义类型的 quote 实参域

`Slot` 的运行时依赖 `owner` 声明为 `*u32`，方法将它传给同域的
`inspect`。按[运行时依赖类型](../../docs/type/runtime-dependent-type.md)，
`value.ref` 是合法的稳定路径，但它的类型仍须满足形参域。
在 `repro.fl` 中，这条路径得到 `*u16`，应在形成 `Slot<value.ref>` 时拒绝。

在仓库根目录用 Stage‑0（SHA256 前缀 `592c07fe84a0`）执行

```sh
for file in issues/0424-quote-parameter-domain/*.fl; do
    ./target/release/luna check "$file" --no-sysroot --no-cache -j 1
    echo "$file $?"
done
```

| 文件 | 形参 | 实参 | 预期 | 实际 |
| --- | --- | --- | --- | --- |
| `repro.fl` | `quote owner: *u32` | `*u16` | E2202 | 通过 |
| `lift.fl` | `quote owner: lift *u32` | `*u16` | E2202 | E2202 |
| `ordinary.fl` | `p: *u32` | `*u16` | E2202 | E2202 |
| `valid.fl` | `quote owner: *u32` | `*u32` | 通过 | 通过 |
| `lift_valid.fl` | `quote owner: lift *u32` | `*u32` | 通过 | 通过 |

复现只用静态检查。两种 `quote` 写法都应保留实参的类型和身份。
