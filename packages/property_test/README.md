# property_test

用 `check(Sample, |x| x.value.* < 32usize, .config = config(.seed = 7u64))` 检查性质。返回 null 表示所有生成值通过。失败时返回种子、从零开始的样本序号、原始值、缩减值和缩减尝试次数。生成器或配置错误通过 testing.TestErr 传播。

runner 接受实现 testing.Arbitrary、testing.Shrink 和 CloneValue 的类型。失败结果同时持有原始值和最小反例，因此初始副本必须在原始值移动后仍有效。Copy 类型自动满足 CloneValue，其他类型需实现 clone_value 返回可独立持有的值。

默认策略为 .uniform，Sample 在 0 到 max_size_hint 之间均匀采样。Seeded 使用 prng.SplitMix64 并实现 random.RngCore。省略种子时固定为零。缩减器应通过 emit_item 发送有限序列，运行器重复选择首个仍使性质失败的候选，最多调用 max_shrink_steps 次候选检查，结果只保证局部缩减。

状态机实现 Machine<Command> 的 initial、step 和 valid，命令实现 Arbitrary。`check_machine(Model, Command, .steps = 32usize)` 每轮重新初始化，检查起始状态及每一步，遇到失败即尝试删除多余命令。Trace.replay 使用新模型重放，返回最终是否通过。Trace 支持自定义分配器。

请优先用 config(...) 构造 testing.PropertyConfig，或写全字段。当前编译器对跨包结构体的部分省略字段初始化有偏差。

从仓库根目录运行 `luna test packages/property_test --sysroot library`。

## 来源与致谢

- 确定性属性测试与反例收缩模型源自 **Koen Claessen & John Hughes**（*QuickCheck*, ICFP 2000）与 **David R. MacIver**（Hypothesis，上游协议 `MPL-2.0`）。
- 完整致谢与协议说明见仓库根目录 [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md)。
