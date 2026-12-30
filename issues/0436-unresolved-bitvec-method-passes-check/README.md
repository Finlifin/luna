# 0436 BitVec 未提供的静态方法在 check 中通过，在 LLVM 调用处失败

[现有实现](../../library/builtin/numeric/bitvec.fl) 的固有方法覆盖到 128 位。
DS-13 参考集合曾尝试使用 256 位。此问题关心未解析调用的诊断及降码边界，
不要求为该位宽硬编码静态方法。

使用 x86-64 Stage-0 在工作树根目录按以下次序复现。

```sh
S0=target/grand-challenge/stage0
for task in check run; do
  python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin "$S0" -- "$task" issues/0436-unresolved-bitvec-method-passes-check/call.fl --sysroot library --cache-dir target/grand-challenge/ml-cache
done
for unit in repro control; do
  python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin "$S0" -- run "issues/0436-unresolved-bitvec-method-passes-check/$unit.fl" --sysroot library --cache-dir target/grand-challenge/ml-cache
done
```

[固定返回类型](call.fl) 的 check 退出 0，run 退出 1，错误为
`malformed-unit ... non-callable callee ... DomainMarker(Any)`。
[推断后索引](repro.fl) 的 run 退出 1，报告 IIR 无法降码尚未归约的 TypeListIndex。
[128 位对照](control.fl) 的 run 退出 0。
若没有可用候选，前端应报告找不到方法，不能将未解析调用交给运行时降码。
