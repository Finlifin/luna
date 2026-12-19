# 值精化表达式中的受检对象

在仓库根目录执行

```sh
./target/release/luna check issues/0410-refinement-subject/repro.fl --sysroot library -j 2 --no-cache
```

`docs/grammar/syntax` 的 `expr` 包含 `self_expr`，其备选项包括 `itself`。
`refinement_type` 的花括号内接收表达式。`docs/type/self-reference.md` 将
`itself` 定义为当前受检值。这里的受检值是传入的 `u32` 参数。

预期能解析精化谓词，并在此参数的值作用域内检查它。当前 Stage-0
在首行的 `itself` 处报 E2002，随后产生级联语法错误，退出 1。
