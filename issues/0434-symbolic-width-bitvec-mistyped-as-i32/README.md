# 0434 ALG-016 · 有宽度参数的局部 BitVec 被诊断为 i32

[复现](repro.fl) 在泛型函数体内声明 `let zero: BitVec<W> = 0;`，
要求非零 `W: usize` 并以 31 实例化。在[位向量代数](../../docs/program-synthesis/bitvec-algebra.md)
中，明确的位向量目标允许合范围的整数字面量，且 `not` 执行逐位取反。
该例没有使用符号宽度的字段和 impl 头。若定义阶段尚不能处理符号宽度，
需要直接指出未支持的宽度位置，不能把已标注类型的值推断为 i32。

仓库基线 `05d9d21f`，Stage-0 SHA-256
`6f8d6b22b42634175c9ddfaed9b01e5b0cee7e723ebd5a25cdbd45f22ea70df9`。
在仓库根目录逐条执行

```sh
python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin /home/fin/luna/tmp/luna-arm64-s0 -- check issues/0434-symbolic-width-bitvec-mistyped-as-i32/repro.fl --sysroot library --cache-dir tmp/alloc-cache
python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin /home/fin/luna/tmp/luna-arm64-s0 -- check issues/0434-symbolic-width-bitvec-mistyped-as-i32/concrete.fl --sysroot library --cache-dir tmp/alloc-cache
```

预期两个检查均通过。实际复现退出 1，在第 5 行 `not zero` 报 E2202，
expected bool, found i32。[直接写宽度 31 的对照](concrete.fl) 退出 0。
