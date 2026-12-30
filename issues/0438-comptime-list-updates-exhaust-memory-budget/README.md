# 0438 编译期整数列表逐项替换耗尽 64 MiB 预算

ALG-075 为 256 个域元素生成对数表时，编译期解释器报告 E2503。
[复现](repro.fl) 仅生成 256 项零值，再按索引从头到尾各写一次。
程序未保留旧列表的快照，最大长度始终为 256。性能问题尚未定位到具体阶段，
这里的预算是解释器计量值，不能直接视为宿主机进程实际使用量。

| 输入 | Stage-0 x86-64 实测 |
| --- | --- |
| [128 项逐项替换](small.fl) | 退出 0，末项 127 |
| [直接追加 256 项](push.fl) | 退出 0，末项 255 |
| [256 项逐项替换](repro.fl) | 退出 1，申请 1616，已计 67107580，上限 67108864 字节 |

复现使用与 Grand Challenge 矩阵相同的 Stage-0，SHA-256 前缀为 a584a542b015。
在工作区根目录执行

```sh
for input in small push repro; do
    python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 \
        --luna-bin target/grand-challenge/stage0 -- run "issues/0438-comptime-list-updates-exhaust-memory-budget/$input.fl" \
        --sysroot library --cache-dir target/grand-challenge/root4-cache
done
```

建议分别检查列表更新、旧版本释放和预算回收，保留值语义。
ALG-075 的编译期小样例按需计算用到的六个倒数，运行时使用独立的多项式除法作对照。
