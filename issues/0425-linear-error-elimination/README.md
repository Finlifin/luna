# 0425 全覆盖的错误消去仍被当作提前传播，误报 E7409

在 `gc_harness` 的分配失败回滚测试中，错误分支已经回滚线性事务，
成功路径也会提交。只要外层函数能返回同一种错误，Stage-0 就在整个
`result! { ... }` 表达式上报两次 E7409。复现已经去掉了分配器、容器和方法调用。

按[普通错误消去](../../docs/algebraic-effect-and-delimited-continuation/error-handling.md#普通消去)，
只需为未覆盖的输入错误保留传播路径。[线性资源规则](../../docs/resource-management/once-clone-copy.md#linear-与-once-的包含关系)
允许在同一模块内完整解构 `Ticket`，要求每条返回路径都恰好消费一次。

- [repro.fl](repro.fl) 的错误分支完整解构 `ticket` 后显式返回原错误，成功时在消去后解构。
- [recover.fl](recover.fl) 进一步去掉了显式返回。所有错误都恢复成 `0u32`，
  成功和错误路径汇合后共同消费一次 `ticket`。仅将外层返回类型改为
  `u32` 就得到通过检查的 [plain.fl](plain.fl)。

## 复现与对照

从仓库根目录依次执行。实测使用 `codex/grand-challenge` 的 `5320176f`，
Stage-0 二进制 SHA-256 前缀为 `6f8d6b22b426`。

```sh
for file in issues/0425-linear-error-elimination/*.fl; do
    python3 -B development/luna_safe.py --max-jobs 1 --timeout 90 \
        --luna-bin /home/fin/luna/tmp/luna-arm64-s0 -- \
        check "$file" --sysroot library --cache-dir tmp/issue-cache
    echo "$file $?"
done
```

| 文件 | 路径 | 预期 | 实测退出码和诊断 |
| --- | --- | --- | --- |
| `repro.fl` | 错误时先消费再显式返回 | 通过 | 1，E7409 |
| `matched.fl` | 同样的消费顺序，显式 `match` | 通过 | 0 |
| `recover.fl` | 全部恢复，外层返回 `!TrialErr u32` | 通过 | 1，E7409 |
| `plain.fl` | 全部恢复，外层返回 `u32` | 通过 | 0 |
| `partial.fl` | 只恢复 `Failed`，`Busy` 提前传播时未消费 | 拒绝 | 1，E7409 |
| `propagate.fl` | 直接传播时未消费 | 拒绝 | 1，E7409 |

两份误报在第 6 行第 13 列分别给出 `before early error/optional propagation`
和 `before returning`。仅验证了静态检查。

## 定位与验收边界

[错误消去的 elaboration](../../compiler/fcu_elab/src/exprs.rs#L9758)
在检查用户分支后调用 [push_propagate_arms](../../compiler/fcu_elab/src/exprs.rs#L9421)。
它根据输入错误与外层返回行的交集补入失败转换和返回，未扣除普通分支已覆盖的错误。
[资源检查](../../compiler/fcu_verify/src/affine_cleanup.rs#L2037)
按单个模式的不可反驳性跟踪剩余路径。成功和错误各自都可反驳，两者合起来已穷尽输入，
仍会检查补入的分支。[失败转换](../../compiler/fcu_verify/src/affine_cleanup.rs#L3446)
及返回因此都检查了仍存活的 `ticket`。

修复需区分完整覆盖与剩余传播，保留部分覆盖和直接传播的拒绝例。
[0047](../0047-match-on-linear-optional-error-and-enum-falsely-rejected-e7409.md)
涉及 `match` 主语内部的线性载荷。本例的主语只含普通整数和错误，线性责任来自独立参数。
