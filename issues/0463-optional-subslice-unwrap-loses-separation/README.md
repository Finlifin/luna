# 0463 可选子切片经 unwrap 提取后丢失已声明的分离证据

在 ALG-011 的 SA-IS 诱导排序中，原文与桶游标已由外层函数声明分离。
把游标缩到当前字母表的前缀后，内层函数要求同样的分离关系。
Stage-0 对 `slice(...).unwrap()` 报 E7307，提示添加外层已有的
`requires separated(source, dest)`。

[内存视图](../../docs/resource-management/memory-views.md#分离性与封装边界)
允许通过半开子区间与外层分离关系证明子视图分离。
[Slice.slice](../../library/builtin/mem/slice.fl#L420) 返回依赖原切片的可选视图，
[OptionalUnwrap.unwrap](../../library/builtin/types/optional_ops.fl#L535)
在成功分支直接返回原载荷。对一个本已分离的参数取前缀不应产生与另一参数的新别名。
此例无需证明同一源内的两个动态区间互斥。

## 静态复现

工作目录为仓库根目录，基线 `1997694a`，Stage-0 二进制 SHA-256 前缀
`6f8d6b22b426`。按顺序执行下面的命令。

```sh
for file in issues/0463-optional-subslice-unwrap-loses-separation/*.fl; do
    python3 -B development/luna_safe.py --max-jobs 1 --timeout 90 \
        --luna-bin /home/fin/luna/tmp/luna-arm64-s0 -- \
        check "$file" --sysroot library --cache-dir tmp/oracle-cache
    echo "$file $?"
done
```

| 输入 | 行为 | 预期 | 实测 |
| --- | --- | --- | --- |
| [direct.fl](direct.fl) | 原样传递两个切片 | 接受 | 0 |
| [guard.fl](guard.fl) | 通过可反驳绑定提取前缀 | 接受 | 0 |
| [repro.fl](repro.fl) | 通过 unwrap 提取前缀 | 接受 | 1，第 17 行 E7307 |
| [alias.fl](alias.fl) | 同一切片与自己的前缀 | 拒绝 | 1，第 17 行 E7307 |

[分离验证](../../compiler/fcu_verify/src/memory_effects.rs#L15485)
对参数来源还需确认直接性。定位时可比较两种提取方式产生的载荷来源和间接标记。
修复应保留真实别名拒绝，避免把任意间接读取都当作直接子区间。
挑战实现保留独立所有者的 `buffer()` 分离契约，并在各阶段内部短暂借用子切片。
