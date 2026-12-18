# 0399 · 关联 spec fn 的覆盖未用于检查方法的内存效果

Stage-0 的 release 二进制 SHA-256 为
`a4399b911fae4f28f90269ba1126ce097505108be7065099f02f7fdeacfaa457`。

```sh
for src in repro inline readonly; do
    path="issues/0399-associated-effect/$src.fl"
    ./target/release/luna check "$path" --sysroot library --no-cache -j 2
    ./target/release/luna test "$path" --sysroot library --no-cache -j 2
done
```

按[内存效果契约](../../docs/resource-management/memory-effects.md#接口边界默认规则与写法优化)，
trait 可通过带默认值的关联 `spec fn` 传递具体实现的效果。
`Sink.bound` 默认只读，`Holder` 将其覆盖为 `modify(self)`，
所以 `Self.as(Sink).bound(self)` 应允许写入 `self.value`。

`repro.fl` 的检查和测试都在第 24 行误报 E7301。仅在实现方法的
`outcomes` 中把投影换成等价的 `modify(self)`，`inline.fl` 的检查
和运行测试都通过。`readonly.fl` 保留投影并将覆盖改为 `read(self)`，
检查和测试都在第 24 行正确报告 E7301。
