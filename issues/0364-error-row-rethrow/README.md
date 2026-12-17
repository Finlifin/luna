# 0364 原生降码无法重新交付同一错误行中的捕获值

在 `dev` 的 `875af995c` 上使用 Stage-0 luna 0.1.0，从仓库根目录运行

```sh
./target/release/luna check issues/0364-error-row-rethrow/repro.fl --sysroot library --cache-dir /tmp/luna-neo-wave2 --format concise
./target/release/luna test issues/0364-error-row-rethrow/repro.fl --sysroot library --cache-dir /tmp/luna-neo-wave2 --format concise
```

静态检查退出 0。原生测试退出 1，尚未开始执行断言。

```text
luna: error: CGU `pkg6_mod0_s0` direct LLVM-C emission failed: (emit-error malformed-unit "error instance is absent from the target row")
```

按[错误消去与交付](../../docs/algebraic-effect-and-delimited-continuation/error-handling.md)
和[错误限定类型](../../docs/type/qualified-types/error-type.md)，普通分支捕获的错误值仍属于原错误行。
`choose` 与 `forward` 具有相同的两成员错误行，预期重新交付时保留成员身份和载荷。
示例分别检查无载荷分支与携带整数的分支。这里不涉及推断器、容器或自定义分配器。

该问题在推断事务需要先回滚再交付分配或冻结错误时出现。事务可通过作用域退出清理统一回滚，
用普通后缀传播保留原错误结果。Stage-0 仍需独立修复显式捕获再交付的降码路径。
