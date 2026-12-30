# 0450 内联效应函数提前返回导致 IIR 指令引用失效

ALG-067 在零次迭代时提前返回，Stage-0 生成测试函数失败。
[复现](return.fl) 只保留一个内联效应、一个带条件提前返回的内联函数和一个处理器。
调用实参是 4，预期发射 4 且断言通过。[对照](guard.fl) 把提前返回改写为相同条件的正向分支。

在仓库根目录执行，`S0` 指向 x86_64 Stage-0，复现时 SHA256 为
`a584a542b0157bb78f8f4dd9107b58fbf7622795afe25d43522c84ae81602bf2`。

```sh
for file in return guard; do
    python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin "$S0" -- \
        test "issues/0450-inlined-effect-early-return-invalidates-iir-references/$file.fl" --sysroot library --cache-dir tmp/sms/cache
done
```

`return.fl` 退出 1，测试尚未运行。直接 LLVM-C 发射报告

```text
(emit-error verification-failed (iir-error invalid-inst-ref "inst[20]" (target 4294967295) (count 53)))
```

`guard.fl` 退出 0，`test inline_return ... ok`。该对照只定位到提前返回参与的路径，
尚未确定是内联展开、引用重映射还是其他阶段引入了失效引用。
