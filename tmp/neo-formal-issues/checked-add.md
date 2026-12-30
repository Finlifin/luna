# 检查加法在原始指令机器中的陷阱观察

## 反例与复核

取 [overflow.fl](overflow.fl) 中的 add_words(18446744073709551615u64, 1u64)，与 [sum.fl](../../formal/capture/sum.fl) 的 add_words(20u64, 22u64) 对照。两者保留相同的非内联加法函数。使用普通自举 Neo 和带采集点的 Neo 分别编译。两种编译器的 x86-64 ELF 一致，Darwin 上加法指令序列一致，输出同名的正常样例与 Lean 中记录的完整 Mach-O 逐字节一致。

在仓库根目录复现时使用普通 Neo。将输入路径换为 formal/capture/sum.fl 可得正常样例。目标替换为 aarch64-macos 后须在 Darwin ARM64 真机执行。

```sh
python3 -B development/luna_safe.py --luna-bin tmp/release-010/luna-neo --timeout 180 --max-rss-mib 3072 --min-avail-mib 12288 --kill-avail-mib 6144 -- build tmp/neo-formal-issues/overflow.fl -Z backend=max-opt -O 1 -j 1 --target x86_64-linux --sysroot library --cache-dir formal/.lake/next/host/record-cache-x86_64 -o formal/.lake/next/host/normal-overflow-x86_64
```

| 真机 | 正常样例 | 溢出反例 | 实际函数字节中的检查 |
| --- | --- | --- | --- |
| Linux x86-64 | 42 | SIGILL，shell 状态 132 | ADD 后 JB 到 UD2 |
| Darwin ARM64 | 42 | SIGTRAP，shell 状态 133 | ADDS 后 B.LO 跳过 BRK #1 |

2026-12-30 在 ARM64 真机独立复测普通 Neo，两个程序验签成功。正常样例 SHA-256 为 `cdfa6f9cb86a29f6af00e174377feedbbbe97c26a26d73b57c5b88fddf754000`，溢出样例为 `b70f9cde7f8dbd3fd77220b620a72e3ca0c9d88c9534af14951a6329d4c0d734`。签名区受输出文件名影响。

## 结论

两端都执行了进位检查。Lean 的 IIR、Flow 和 Mach 在溢出时交付 overflow，原始指令机器分别给出 unreachable 与 abort。操作系统信号是另一个观察层。没有证据表明程序错误地返回了回绕值，也没有证明运行时提供了从这些机器陷阱到语言错误原因的映射。

[raw_iff 与 counterexample](../../formal/Flurry/Neo/Recorded/Sum/Proof.lean) 证明，在要求终止原因精确相同的模型中，限定参数相加不溢出是这些实测叶函数精化的充要条件。这个结论不确定语言是否要求系统对外报告每种原因。应保留原始陷阱，另行核对运行时契约和具体故障站点。

## 模型差异

原 x86-64 直线发码器拒绝带跳转的 add_checked。新增 CheckedLeaf 读回了含共享陷阱块的实际字节。原 Lower.lower 对本例计算出合成位置、根区域 purity 为 5，实测是 (70, 5) 和 4。相应中间图保留实测值并直接证明行为。目前没有建立此例的完整 Snapshot.check，也没有放松对冷列或区域的比较。

## 降码复核

[Located.lower](../../formal/Flurry/Neo/Lower/Located.lean) 现将原始构图与 IIR 位置和叶函数控制事实组合。两种架构的加法样例已按全图相等复核，包含冷列 (70, 5) 与 P4。原构图器仍用于不带证书的抽象证明。该修正不改变原始指令陷阱及其反例。

## 故障观察复核

[all_words](../../formal/Flurry/Neo/Recorded/Sum/Attribution.lean) 在外部表标明故障指令后覆盖所有 u64 参数。映射只在 x86 的 UD2 和 ARM 的 BRK #1 各自站点生效。截断一字节或偏移错误时保留原始原因。原始机器的 raw_iff 和 counterexample 仍然成立。

在 dev 的 2d6ba776d 编译器源码上重新构建带采集点的 Neo，同一对输入由 Linux x86-64 真机执行得到 42 和 132，Darwin ARM64 真机验签后执行得到 42 和 133。两份 Darwin 文件名均为 macos-max-opt-1，其 SHA-256 分别为 2dcdddf4d4c75bea7d22239c3f805a2d16350a74b42eff4491fc4075ecdf9715 和 d22a4790c57bca74bef23eb5783775681bcd603e566f86cd9a21889018c1e77a。
