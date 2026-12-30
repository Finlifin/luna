# Flurry Grand Challenge

[清单](challenges.toml) 包含 17 组、50 个数据结构编号和 100 个算法编号。
Wave 0 提供[共用底座](gc_harness/README.md)与矩阵驱动。后续按原计划的编号分组，
Wave 1 至 5 分别有 25、27、37、37、24 项。只有已接线的包才列入
[工作区](package.fl)。下表列出已接入原生测试和[摘要比对](golden_digests.toml)的编号。
各包说明包含输入范围、复杂度和独立参考模型。完整验收仍需满足下文的特性和后端要求。

| 挑战包 | 已接入编号 |
| --- | --- |
| [动态图与支配树](gc_ds_graphs/README.md) | DS-01、DS-02、DS-03、DS-04、DS-05、DS-06、DS-07、DS-08 |
| [有序集合](gc_ds_heaps_tries/README.md) | DS-09、DS-10、DS-11、DS-12、DS-13、DS-14、DS-15 |
| [持久化结构](gc_ds_persistent/README.md) | DS-16、DS-17、DS-18、DS-19、DS-20、DS-21、DS-22 |
| [简洁索引与字符串结构](gc_ds_succinct_text/README.md) | DS-23、DS-24、DS-25、DS-26、DS-27、DS-28、DS-29、DS-30 |
| [存储与逻辑](gc_ds_storage_logic/README.md) | DS-45、DS-46、DS-47、DS-48、DS-49、DS-50 |
| [图与网络流](gc_alg_graph_flow/README.md) | ALG-001、ALG-002、ALG-003、ALG-004、ALG-005、ALG-006、ALG-007、ALG-008、ALG-009、ALG-010 |
| [字符串算法](gc_alg_strings/README.md) | ALG-011、ALG-012、ALG-013、ALG-014、ALG-015、ALG-016、ALG-017、ALG-018、ALG-019、ALG-020 |
| [计算几何](gc_alg_geometry/README.md) | ALG-021、ALG-022、ALG-023、ALG-024、ALG-025、ALG-026、ALG-027、ALG-028、ALG-029、ALG-030 |
| [代数](gc_alg_algebra/README.md) | ALG-031、ALG-032、ALG-033、ALG-034、ALG-035、ALG-039、ALG-040 |
| [自动机与形式推理](gc_alg_reasoning/README.md) | ALG-051、ALG-052、ALG-053、ALG-054、ALG-055、ALG-056、ALG-057、ALG-058、ALG-059、ALG-060 |
| [编译器算法](gc_alg_compilers/README.md) | ALG-061、ALG-062、ALG-063、ALG-064、ALG-065、ALG-066、ALG-067、ALG-068、ALG-069、ALG-070 |
| [密码实现与信道编码](gc_alg_crypto_coding/README.md) | ALG-071、ALG-072、ALG-073、ALG-074、ALG-075、ALG-076、ALG-077、ALG-078、ALG-079、ALG-080 |
| [压缩与机器学习](gc_alg_compression_ml/README.md) | ALG-081、ALG-082、ALG-083、ALG-084、ALG-085、ALG-086、ALG-087、ALG-088、ALG-089、ALG-090 |
| [分布式系统与虚拟机](gc_alg_distributed_vm/README.md) | ALG-091、ALG-092、ALG-093、ALG-094、ALG-095、ALG-096、ALG-097、ALG-098、ALG-099、ALG-100 |
| [空间与区间结构](gc_ds_spatial/README.md) | DS-31、DS-32、DS-33、DS-34、DS-35、DS-36、DS-37 |
| [科学计算与连续优化](gc_alg_scientific/README.md) | ALG-041、ALG-042、ALG-043、ALG-044、ALG-045、ALG-046、ALG-047、ALG-048、ALG-049、ALG-050 |
| [并发结构](gc_ds_concurrent/README.md) | DS-38、DS-39、DS-40、DS-41、DS-42、DS-43、DS-44 |

清单中有 26 项要求 [F13 优化属性](../../issues/0466-local-pipeline-profile-rejected-as-unknown-attribute/README.md)。本次选中且实际挂起的编号见矩阵报告的 `deferred_features`。
[Stage-1 签名检查](../../issues/0467-stage1-rejects-sysroot-signatures-on-empty-main/README.md) 影响多后端验证。
默认矩阵会如实报告这些失败。仅在本机 `--scope stage0` 下可加 `--defer-f13`。
驱动会先检查独立复现是否仍只触发指定的 E2001，随后逐项检查真实 Simd 类型应用、
其他特性、拒绝样例和全部原生结果。缺失的 F13 只出现在 `deferred_features` 中，
不计为通过，报告标记 `partial`。探针诊断改变或缺少其他证据仍会失败。

## 运行

在仓库根目录设置 `S0` 为当前 Stage-0 的路径，`S1` 为从同一版本
`compiler-neo/luna` 构建的 Stage-1 路径。脚本需要 Python 3.11 以上和 Linux。
日常开发优先使用本机 `--scope stage0`。Linux 交叉运行需要目标链接工具、QEMU 用户模式和目标动态库，默认从
`/usr/<guest>-linux-gnu` 加载，允许通过 `--qemu-root` 覆盖。

当前已接入用例的本机部分验收使用以下命令。复测时请指定新的输出目录。

```sh
python3 -B -m unittest discover -s tests/grand_challenge
python3 -B -m unittest development.test_luna_slots
python3 -B tests/grand_challenge/run_matrix.py --stage0 "$S0" --available --scope stage0 --defer-f13 --out target/grand-challenge/host-check
```

以下命令保留严格的特性检查。遇到上述编译器问题时会报告失败。

```sh
python3 -B tests/grand_challenge/run_matrix.py --stage0 "$S0" --available --scope stage0
python3 -B tests/grand_challenge/run_matrix.py --stage0 "$S0" --available --scope stage0-cross
python3 -B tests/grand_challenge/run_matrix.py --stage0 "$S0" --stage1 "$S1" --available --scope host
python3 -B tests/grand_challenge/run_matrix.py --stage0 "$S0" --stage1 "$S1"
```

默认要求清单完整。缺实现、缺金值、空测试、编译失败、架构不符、非零退出、
摘要不符都会使验收失败。`--package gc_alg_strings` 可限定分组。
`--available` 显式选择已有实现，记录未实现的编号，空选择依然失败。
可以用 `--case DS-25 --case DS-27` 指定本次 AST 和编译期拒绝检查的编号。
所选编号必须已实现，不能与 `--package` 或 `--available` 混用。
驱动仍会运行所在包的全部原生测试并逐字节核对该包所有已实现编号的摘要。
报告将该模式标为 `partial`，`selected` 只列本次指定的编号。

| 范围 | 主机 Stage-0 原生测试与 AST | Stage-0 可执行产物 | 同一个 Stage-1 的三个后端 |
| --- | --- | --- | --- |
| stage0 | 必须 | 主机 | 未运行 |
| stage0-cross | 必须 | 双架构 | 未运行 |
| host | 必须 | 主机 | 主机 |
| full（默认） | 必须 | 双架构 | 双架构 |

矩阵在启动前将本轮使用的编译器分别复制到输出目录，所有轨道使用同一组只读副本。
`matrix.json` 的 `compilers` 记录源路径、副本文件名和 SHA-256，方便复测。
原路径后续发生的重建不会影响正在执行的测试。

每个任务经 `development/luna_safe.py` 取全机共享名额，最多四个任务并行，
每次编译一个 worker。使用同一测试缓存的原生测试和拒绝例依次执行，
独立输出目录的构建轨道按目标和包统一排队，本机单目标也能并行构建多个包。旧工作区持有的 `/tmp/luna-dev-002/luna-safe.lock` 占一个名额。
仅启动前的可用内存不足会在限时内重新排队，进程已运行后的熔断和测试失败直接记录。
`--out` 指向新目录，默认生成临时目录。二进制、每条轨道独立的缓存及
`matrix.json` 放在该目录下。重复测试可指定 `--test-cache` 复用原生测试缓存。

### 可选的 Apple Silicon 原生验收

仅在 x86-64 Linux 主机显式指定 `--macos-host "$HOST"` 时，`stage0-cross` 或
`full` 的 ARM64 轨道会改用 `aarch64-apple-darwin`、`apple-m1` 和 SSH 原生执行。
需要可交叉链接的工具链、已验证的 SSH 主机密钥与非交互登录。
本地先检查 Mach-O 目标、系统版本、入口、代码段和签名数据范围。
远端只接收这次生成的可执行文件，校验传输摘要，在独立临时目录执行并清理。
运行记录的 `execution` 区分 macOS 原生、Linux 原生与 Linux QEMU。
macOS 通过只能证明该目标的结果一致，Linux AArch64 ABI 仍需单独验收。

## 验收条件

1. 单个挑战的 `src/alg_NNN/` 或 `src/ds_NN/` 内放 `mod.fl`、实现及测试。
   对这些文件分别执行 Stage-0 AST dump。扫描器检查 F01、F12、清单中的附加特性和
   `check_allocators`、`check_oracle` 调用。公共代码、其他挑战、字符串和注释
   不计入该挑战。F02 还会实际检查同包的 `reject/alg_NNN` 或 `reject/ds_NN`，
   要求仅在该拒绝例中报告 owner 身份不等的 E2237，其他编译错误或异常退出均算失败。
   F07 还要求对应的 `reject/alg_NNN_linear` 或 `reject/ds_NN_linear` 故意遗漏
   消费线性凭证，唯一错误须为 E7409。报告中的 `linear_rejections` 单列这类结果。
   标记 `reject_escape = true` 的 F06 用例另配 `reject/ds_NN_escape`，检查闭包返回参数借用时的两条 E7306 和一条 E7304，在 `escape_rejections` 单列。
   语法证据无法证明绑定、可达性、复杂度或运行时覆盖，仍需检查源码和测试。
2. 每项使用三种分配器和逐点 OOM，运行独立参考模型，保留失败命令及可重放的缩减结果。
   运行规则及错误接口见[底座](gc_harness/README.md)。
3. 纯确定性样例以同一输入计算编译期结果和运行期轨迹。包入口调用
   `report_word` 或 `report` 比较 32 字节摘要，按编号升序输出 `ID 空格 64位小写十六进制 换行`。
   [金值](golden_digests.toml) 独立计算，驱动不会从被测程序自动更新金值。
4. 同一 Stage-1 分别以 TPDE 0、max-opt 3、LLVM 2 构建包。
   每条轨道都必须独立匹配完整的预期标准输出。任一失败不会抹掉其他轨道的结果。
5. Linux 双架构检查在执行前确认 ELF 目标、装载段、入口和代码段。
   [静态审计](artifact.py) 记录文件与代码段指纹、大小、对齐、TLS 和栈声明。
   栈声明无法测量运行时栈峰值。不同架构比较逻辑输出，不要求二进制相同。

### 产物中的函数体积

Linux 报告的 `elf.functions` 读取最终 ELF 的静态符号表。
`largest` 列出 `.text` 和 `.text.cold` 中体积最大的十个有长度的函数区间，
记录符号名、所属节、节内偏移与字节数。相同区间只保留字典序最小的名称。
`distinct_ranges` 是去重后的区间数，`covered_bytes` 对所有区间取并集后计数，
重叠部分只计一次。未被覆盖的字节可能包含对齐填充或缺少尺寸信息的代码。
没有静态符号表时报告 `null`。这些静态数字用于定位代码体积变化，不表示执行频率。

## 外部引用与参考来源

本套件中的全部数据结构与算法实现均为依据公开发表论文、标准规范（IETF RFC、NIST FIPS/SP、IEEE 754）与经典参考设计在 Flurry 中独立编写的洁净室实现。逐项外部引用与署名总表见仓库根目录的 [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md#6-grand-challenge-benchmark-suite-testsgrand_challenge)，各挑战包的 `README.md` 末尾亦列出该分组内每个编号对应的原始论文与标准来源。
