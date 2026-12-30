# 0443 ALG-052 · 同余闭包测试包把两个下标越界的函数应用误当成常量

**已修复** · 引入于 `759bab1a`，修复于 `d7fd7a54`。问题位于
[同余闭包测试包](../../tests/grand_challenge/gc_alg_reasoning/src/alg_052/mod.fl)，
涉及 `Ground` 的数据表示与输入校验。没有证据表明编译器会把普通函数调用折叠成常量。

## 触发条件与影响

[最小复现](src/main.fl) 使用仅含一个项的表和等式 0 = 0。
`Ground.constant(2u32)` 必须通过。换成 `Ground.app(2u32, usize.MAX, usize.MAX)`
后，两个实参都没有指向更早的项，`Theory.new` 必须返回 `TheoryErr.InvalidTerm`。
旧版仍成功建表，后续同余判断会按零元常量处理该项。

旧版用两个 `usize.MAX` 表示常量没有实参，构造二元应用时恰好能写出相同的表示。
`try_new` 因而在检查下标前就走了常量分支。新版用 `children: ?Tuple<usize, usize>`
保留构造时的区别。只有常量没有实参，二元应用的两个下标始终需要逐一检查。
[回归测试](../../tests/grand_challenge/gc_alg_reasoning/src/alg_052/suite.fl#L169)
还在已有合法常量的表中验证该错误。

## x86-64 Linux 复验

在 luna 任务工作树根目录使用同一份复现和同一个 Stage-0。
两次构建均退出 0。复现程序中 42 表示未得到预期错误，0 表示常量被接受且非法应用被拒绝。

| 提交 | 实际结果 | 退出码 |
| --- | --- | ---: |
| `9fe497c8` | 错误地接受应用 | 42 |
| `d7fd7a54` | 返回 `TheoryErr.InvalidTerm` | 0 |

Stage-0 SHA-256 为 `a584a542b0157bb78f8f4dd9107b58fbf7622795afe25d43522c84ae81602bf2`。
复测请使用新的输出目录。

```sh
set -eu
S0="$PWD/target/grand-challenge/stage0"
for rev in 9fe497c8 d7fd7a54; do
    dir="target/grand-challenge/euf-$rev"
    mkdir -p "$dir/issues"
    git archive "$rev" tests/grand_challenge development library packages ecosystem eco flurryfmt.fl | tar -x -C "$dir"
    cp -r issues/0443-invalid-application-indices-accepted-as-constant "$dir/issues/"
    (
        cd "$dir"
        python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin "$S0" -- build issues/0443-invalid-application-indices-accepted-as-constant --sysroot library --cache-dir cache -o "$PWD/repro"
        status=0
        python3 -B development/luna_safe.py --max-jobs 1 --timeout 30 --luna-bin /usr/bin/env -- "$PWD/repro" || status=$?
        echo "$rev exit=$status"
    )
done
```
