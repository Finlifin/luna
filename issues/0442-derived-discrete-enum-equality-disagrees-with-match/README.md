# 0442 显式离散枚举的派生相等性与模式匹配不一致

ALG-027 在进入 EPA 前要确认单纯形已有四个顶点。四个变体的离散编码分别为
1、2、3、4。原始实现用派生 Eq 比较末变体，四面体被误判为其他形态，
使本应结束的 GJK 在两个搜索方向之间反复切换。

[最小复现](repro.fl) 直接把 `Rank.tetrahedron` 传给函数，并与同一个常量比较。
两个操作数的原始编码均为 4，根据 Eq 自反性，比较结果应为 true。
以下是固定 x86-64 Stage-0 的实测结果，尚未定位派生或降码阶段。

| 程序 | 运行输出 | 退出码 |
| --- | --- | --- |
| [显式编码 1 至 4](repro.fl) | raw 4 expected 4 equal false，断言失败 | 132 |
| [显式编码 0 至 3](control.fl) | raw 3 expected 3 equal true | 0 |
| [原编码下的模式匹配](pattern.fl) | raw 4 expected 4 matches true | 0 |

从工作区根目录执行。Stage-0 SHA-256 为
`a584a542b0157bb78f8f4dd9107b58fbf7622795afe25d43522c84ae81602bf2`。

```sh
for name in repro control pattern; do
    python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 \
        --luna-bin target/grand-challenge/stage0 -- run \
        "issues/0442-derived-discrete-enum-equality-disagrees-with-match/$name.fl" --sysroot library --cache-dir target/grand-challenge/geo-cache
done
```
