# 可复现实验与限制

在仓库根目录 `/home/fin/luna` 使用已有 `target/release/luna`，通过 `development/reproduce.py` 执行。检查使用真实 `library`，关闭编译缓存，每项限时 60 秒。没有重建编译器。下列为格式化后的实测。

| 命令 | 退出码 | 观察 |
|---|---|---|
| `python3 -B development/reproduce.py --timeout 15 --binary target/release/luna -- fmt --check tmp/mml-design/demo.fl` | 0 | 格式检查通过 |
| `python3 -B tmp/mml-design/verify.py` | 0 | 串行执行 15 次检查，并独立枚举两状态模型 |

[运行脚本](verify.py) 逐项调用 [check.sh](check.sh)。成功例检查退出码和错误列表，拒绝例同时要求退出码 1、唯一的 E2501 及预期消息。每次调用输出对应的 `logs/luna-tools-*/result.json` 目录名。

| 输入变化 | 结果 |
|---|---|
| 原始例子 | 两个证明在同一次编译期执行中获接受 |
| 只换目标集合、只换上界、篡改前提内容、选错结论行 | 四项均报 `proof: wrong goal` |
| 少一个前提、引用尚未建立的行 | 两项均报 `proof: bad reference` |
| 将两条包含式的上界改成不同模式 | `proof: incompatible bound` |
| 上界有自由变量、前提有自由变量、操作数不足、模式留下两棵树 | 四项均报 `proof: bad pattern` |
| 未执行 park、park 后还有指令 | 分别报 `proof: unfinished` 和 `proof: trailing step` |
| 同时换目标集合和对应前提，沿用旧指令 | 获接受，证明另一个条件定理 |

## 前提与模型

固定两个状态，枚举 16 种转移关系、4 种目标集合和 4 种上界，一共 256 种组合。其中 112 种满足归纳前提，这些组合从空集迭代到的可达集合均包含于给定上界。32 种还满足入口 0 在上界之外，均不能从 0 到达目标。脚本输出锚点为 `models=256 applicable=112 entry_separated=32`。

特别取唯一边 0 → 1，目标和上界均为 {1}。前驱是 {0}，闭包前提为假。条件证明可以正确通过，程序却依然能到达故障。这一例决定了 V3 必须独立取得前提。枚举仅检查这个定理在有限模型中的含义，不构成实现的健全性证明。

## 尚未交付

当前执行路径是 Stage-0 对 `main` 内 `comptime` 块求值，失败走 `meta.compilation.err`。没有运行原生程序。样例中的规则、策略与最终检查处于同一个 Flurry 编译环境，用户删除调用就能跳过它。独立内核、通用绑定和量词、序列化 ABI、真实 IIR 义务、OSL 翻译、交付检查、缓存重放与元理论机器证明均未实现。
