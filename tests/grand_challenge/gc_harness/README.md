# gc_harness

在仓库根目录指定已构建的 Stage-0 路径 `S0` 后运行

```sh
python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin "$S0" -- \
    test tests/grand_challenge/gc_harness --sysroot library --cache-dir tmp/gc-cache
```

## 分配与回滚

每个 `AllocationCase.run` 从空状态开始，检查每次变异及失败后的结构不变量，释放资源并返回可比较的逻辑值。
`check_allocators(Case, scratch.as_slice())` 比较默认分配器、同一 arena 在
`reset_retain` 前后的两次执行及成功的固定缓冲区执行。可用 `scratch_bytes(n)` 提前分配足够容纳一次运行的空间。
随后依次在第 1 到 K 个非空请求上注入一次 OOM，包括清零和增长请求。
门禁检查失败交付与活块计数，返回 K。预计会分配的用例须断言 K 大于零。
[示例](src/allocator_tests.fl) 还检验了跨列回滚和析构顺序。

## 逐步对拍

`Draw` 经 `prng.Random` 从带种子的 Xoshiro256++ 生成命令。
被测实现和独立模型各实现 `NaiveOracle<C, R>`。
`check_oracle(Subject, Model, C, R, .seed = 42u64)` 通过 `property_test.Machine`
检查初始状态、每步返回值和两边的不变量。默认 500 步。正常结束返回 null，
生成错误与分配错误各走自己的错误行。命令需可在删去前序操作后单独重放。

首次失败后先删连续块，再按长度枚举原失败前缀的有序子序列，默认最多重放 4096 次。
`Counterexample.command(i)` 可读取缩减结果。只有 `is_shortest()` 为真才已证明
没有更短的失败子序列。
传入 `.label = "DS-11"` 后，若出现反例，底座在交还失败结果之前向标准错误输出
种子、原失败前缀长度、最短性证明状态、保留命令的零基序号。矩阵会在长日志截断时保留
`gc-witness` 行。例如 `seed=42 prefix=4 shortest=true keep=[0, 3]` 可按原始测试的类型重放。

```flurry
let indices = Array<usize, 2>.from_comptime_list([0, 3]);
let ok = replay_selection(Divergent, OddCount, Word, bool, 42u64, 4usize, indices.as_slice()).unwrap();
assert(not ok);
```

重放仍会生成被跳过的命令，只对保留的命令执行状态转移，避免改变后续随机流。
升序、范围或唯一性不合法时报 `TestErr.InvalidConfig`。见[反例测试](src/oracle_tests.fl)。

## 摘要

`TraceDigest.record` 按小端序追加 u64 逻辑结果，运行期由 `crypto_hash.Blake3`
流式计算，不写入地址、填充或机器字长字段。`expected_digest` 是独立的编译期 BLAKE3 实现。
每 8 个 u64 构成一个块，每 16 个块构成一个分块。树的左子树取严格小于分块数的
最大二次幂，右子树可含不完整的末块。测试覆盖空输入、块和分块边界及三叶树，
同时比对运行期流式结果与独立的 libblake3 金值。
单个 u64 结果由 `report_word` 在共用函数中创建流式状态并记录，避免每个调用点都构造一次大型局部值。
多项轨迹仍逐次调用 `record`。两条路径的 `report` 检查完整的 32 字节并输出一行编号和小写十六进制摘要。

## 参考来源

- **BLAKE3**：Jack O'Connor, Jean-Philippe Aumasson, Samuel Neves & Zooko Wilcox-O'Hearn, *BLAKE3: One Function, Fast Everywhere* (2020)。离线金值另以 `libblake3` 独立交叉核对。
- **Xoshiro256++**：David Blackman & Sebastiano Vigna, *Scrambled Linear Pseudorandom Number Generators* (*ACM TOMS* 2021 / 2018)。
- **状态机对拍与反例缩减**：Koen Claessen & John Hughes, *QuickCheck: A Lightweight Tool for Random Testing of Haskell Programs* (ICFP 2000)；Andreas Zeller & Ralf Hildebrandt, *Simplifying and Isolating Failure-Inducing Input* (*IEEE TSE* 2002)。
- 完整外部署名总表见 [THIRD_PARTY_NOTICES.md](../../../THIRD_PARTY_NOTICES.md#6-grand-challenge-benchmark-suite-testsgrand_challenge)。
