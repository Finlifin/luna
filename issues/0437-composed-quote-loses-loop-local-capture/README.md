# 0437 ALG-069 · 组合分支丢失编译期循环局部值，误报 E7404

[复现](loop.fl) 在编译期循环中初始化常量 tag，构造判定代码，
以 meta.compose_branch 聚合后绑定一个运行时 frame。Stage-0 却在
运行时函数 run 中对四个 tag 分别报 E7404。相同 quote 在
[对照](condition.fl) 中从显式生成器参数取得已求值的 tag，断言通过。
两个程序都应选出 i = 1 的分支，结果为 10。

```sh
for name in loop condition; do
    python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 \
        --luna-bin target/grand-challenge/stage0 -- test "issues/0437-composed-quote-loses-loop-local-capture/$name.fl" \
        --sysroot library --cache-dir target/grand-challenge/inline-cache
done
```

x86_64 Stage-0 a584a542b0157bb78f8f4dd9107b58fbf7622795afe25d43522c84ae81602bf2，
退出码依次为 1 和 0。原始 LR 生成器也在 reduce 的参数上出现同类诊断。
只有归约动作改用显式参数时可编译，但首个移进步骤运行时异常终止。
条件、移进与归约均以显式生成器参数传值后，完整样例通过。
