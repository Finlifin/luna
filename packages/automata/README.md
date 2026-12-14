# automata

用 `Nfa<>.new()` 创建自动机，`add_state(.accepting = true)` 创建接受状态。用 `epsilon`、`on_char` 和 `on_set` 添加转移。CharSet.add_range 使用闭区间，自动合并重叠或相邻范围。字符按 Unicode 标量序号处理，排除代理码点。

`nfa.accepts(start, input)` 直接模拟 ε 闭包，`nfa.determinize(start)` 按字符区间端点分割字母表并对可达子集构表。默认限制 4096 个 DFA 状态和 1048576 个表项，可用 max_states 与 max_cells 调整。超限与内存分配失败分别报告。

`dfa.minimize()` 通过 Moore 等价类细化折叠不可区分状态，并保留初始行编号 0。DFA 为完全转移表，可用 start、step、accepting、column_count、transition 查询。accepts 匹配整个字符串。当前实现按顺序比较状态集与等价类，适合中小型词法规则。

从仓库根目录运行 `luna test packages/automata --sysroot library`。

## 来源与致谢

- ε-NFA 子集构造法源自 **Michael O. Rabin & Dana Scott**（*Finite Automata and Their Decision Problems*, 1959）；DFA 最小化采用 **Edward F. Moore** 等价类细化算法（*Gedanken-experiments on Sequential Machines*, 1956）。
- 完整致谢与协议说明见仓库根目录 [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md)。
