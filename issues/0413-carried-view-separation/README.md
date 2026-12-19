# 空的值依赖被当成未知来源

使用包含 `builtin.carried_view` 声明的 sysroot，在 Stage‑0
`3a9f2f6bf128353b24e38375e84baafa593524896f7a0be1de19cadcc9377787` 上执行

```sh
./target/release/luna check issues/0413-carried-view-separation/repro.fl --sysroot library --no-cache -j 2
```

按[内存效应](../../docs/resource-management/memory-effects.md)，
`carried_view(x)` 只包含传入值已经携带的外部依赖。整数实参没有外部依赖，
所以与 `y.ref` 所指区域分离。预期退出 0，实际在 `pair(1u32, y.ref)`
报 E7307，提示来源未知。

把 `x` 改为 `*u32` 并传入 `pair(y.ref, y.ref)` 应继续报 E7307。
对于尚未获得来源证明的回调和抽象值，不能仅凭没有发现依赖边就判断为空。
