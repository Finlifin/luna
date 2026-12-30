# 2026-12-23 性能修复与复测

首轮复测对象为本地 `dev` 的 `ee21757e`，对照[同步后的 95dfcf4d 审计](07-performance-audit-95dfcf4d.md)。在同一台 Linux x86‑64 主机、同一仓库根目录运行，保留系统页缓存，各次 luna 运行使用独立进程和共享排他锁。Stage‑0 为 Rust release，SHA‑256 前缀 `257bfd4c344d`。Stage‑1 为其使用 12 个 worker 生成的 O1 编译器，前缀 `4d6175d54200`。两版使用各自的 library。测试及实现的规模有变化，结果仅作整套改动的端到端对照。未做逐提交消融。

32 线程检查额外发现符号编号截断。下文标明修正版本 `5d8d3a8e` 的独立复测结果。

## 复测结果

### Stage‑0 嵌套循环

每个深度在同一上游缓存中连续测三次，先用 4 层预热。表中为 `fcu.elab_and_verify` 毫秒数。18 层仍为原审计的 366 字节程序，三次均成功。

| 深度 | 原中位数 | 本轮样本 | 本轮中位数 |
|---:|---:|---|---:|
| 8 | 5.0 | 1.4 / 1.4 / 1.5 | 1.4 |
| 12 | 72.9 | 1.9 / 2.1 / 2.0 | 2.0 |
| 14 | 314.1 | 2.6 / 2.6 / 2.6 | 2.6 |
| 16 | 1389.7 | 3.4 / 3.4 / 3.5 | 3.4 |
| 18 | 6055.6 | 4.2 / 5.0 / 4.9 | 4.9 |

### 自举和编译器检查

Stage‑0 以 12 个 worker 构建 O1 Stage‑1，编译器总耗时从 138.99 秒降至 130.42 秒，进程树采样峰值从 5,640 降至 4,558 MiB。本轮复用构建目录，基线为冷构建，两者缓存状态有差异。29,905 次 `mono.verify_spec` 的累计计时为 97.55 秒，高于原来的 64.58 秒。并发和嵌套计时有重叠，单凭总耗时不能推断所有阶段均提速。

两代编译器分别以 `check compiler-neo/verify --sysroot library --no-cache` 运行。下表单位为秒，取编译器总计时。1、4、16 线程开启 perf，32 线程的 perf 启动器返回 255，改为直接运行并从 `/proc` 采样线程数。未取得 32 线程的周期占比。原审计没有 32 线程的基线。

| 工作线程 | Stage‑0 原版 | Stage‑0 本轮 | Stage‑1 原版，有错误 | Stage‑1 本轮，通过 |
|---:|---:|---:|---:|---:|
| 1 | 29.270 | 30.707 | 261.802 | 168.239 |
| 4 | 13.343 | 13.362 | 123.133 | 64.315 |
| 16 | 9.809 | 8.376 | 98.389 | 46.589 |
| 32 | — | 5.853（修正后） | — | 45.220 |

由 12 个工作线程构建的 Stage‑1 在四档并发度下均报 0 错误、22 警告，诊断正文逐字节一致，SHA‑256 前缀 `397b94590079`。32 线程时进程峰值为 33 个线程，进程树峰值 356 MiB，最长推断任务 5.56 秒。加到 32 线程只比 16 线程少用约 3% 的时间，两档采样条件也有差别。

16 worker、Stage‑0 的全部用户态采样中，`find_matching_trait_impl` 自耗从 30.18% 降至 0.28%，共享锁慢路径从 17.14% 降至 4.70%。Stage‑0 的单线程样本略慢，4 worker 基本持平。Stage‑1 旧样本的 9 个错误导致部分声明没有完成认证，无法据此计算等量成功工作的加速比。本次 16 worker 下准备和认证各 3,610 项，推断 4,177 项。最长任务是 wave37a 的回归用例，耗时 5.66 秒。步长函数自耗约 0.013%，未观察到独立的 `bit_reverse` 自耗样本。仍有 `atomic_cmpxchg` 6.74%、`Headers.get` 5.83%，采样不能区分所有锁的等待时间。

### Stage‑1 构建 freight

TPDE、O0、8 worker，输入和输出参数同原审计，冷缓存使用新目录。热构建取三个未开采样的独立进程，2.347 / 2.385 / 2.364 秒。禁用缓存取三次，4.621 / 4.669 / 4.623 秒。

| 模式 | 基线秒 | 本轮秒 |
|---|---:|---:|
| 冷缓存 | 73.052 | 9.630 |
| 无编辑热构建中位数 | 47.372 | 2.364 |
| 禁用缓存中位数 | 8.882 | 4.623 |

冷构建的上游发布耗时 7.256 秒，占 75.3%。首个热构建的 elab+verify 为 1.015 秒，IIR 从 26.381 秒降至 0.863 秒，其中实例处理 0.858 秒。热路径依然会降码、发射与链接。该路径的 perf 样本中，仅看 Stage‑1 可执行文件，`MappedBytes.checked`、`flimg_reader.uint`、`Mapping.get` 的自耗合计从约 34.4% 降至约 10.3%。本轮热采样仅 916 个样本，只供定位。

本轮得到 465 个单元、521 个产品，原先为 478 个、534 个，库实现改变影响了实例集合。启用缓存的 ELF 前缀 `e8252a37f1b2`，禁用缓存的 ELF 前缀 `7572139ef01f`。以 `district.map 300 32` 运行两组产物，输出与原先的 11,678 字节 CSV 逐字节相同，SHA‑256 前缀 `ce210041eddf`。这个输入不能证明两份机器码对所有输入等价。

同一缓存下，32 线程的三次热构建为 2.408 / 2.368 / 2.370 秒，中位数 2.370 秒。1 MiB 预算的流式水合为 2.383 秒，禁用缓存为 3.881 秒。1、8、16、32 线程下的缓存构建以及两次流式水合均得到逐字节相同的 ELF，32 线程禁用缓存时与 8 线程禁用缓存的产物一致。各次运行的 CSV 均与基线一致。这个热构建在 8 线程后没有明显提速。

### 32 线程下的符号编号修复

额外复测发现，Stage‑0 在 `-j 32` 下检查验证器、构建 Stage‑1 和编译 parallel_kit 测试均失败，错误包括把普通名字当作 builtin。类型谓词原先在符号编号上叠加操作码标记，解释器只保留低 28 位，破坏了高字节中的工作线程编号。原来的 1、4、16 线程样本无法覆盖该问题。

`5d8d3a8e` 用已有的 intrinsic family 区分谓词，前端、两层解释器和 IIR 传递完整符号，结构哈希按名称计算。回归直接从编号 16、31、32 和 127 的 lane 取得符号，检查两个解释层对可选和非可选类型分别返回真与假。没有限制工作线程数或跳过失败的检查。

修正后的 Stage‑0 前缀 `6960bd80e755`，32 线程下重新构建 O1 Stage‑1 用时 120.990 秒，峰值 5,979 MiB。构建目录复用了前次失败留下的上游文件。累计 `mono.verify_spec` 计时 271.78 秒，不能把它当作墙钟。新的 Stage‑1 前缀为 `52f8c1204072`，与 12 线程构建的旧二进制有差异。两份编译器的 38,324 个已定义代码符号按名称和大小排序后相同，构建版本和线程数都发生了变化，无法据此判断编译器自身能否逐字节复现。

两代编译器分别以 32 个工作线程重新检查 `compiler-neo/verify`，两次进程线程数峰值均为 33。编译器计时分别为 5.853 和 46.445 秒。后者为 0 错误、22 警告，诊断正文与上面四档一致，峰值 352 MiB，最长推断任务 6.24 秒。

新 Stage‑1 以 32 线程构建 freight，冷构建耗时 9.299 秒。复用该目录的三次热构建用时 2.348 / 2.367 / 2.375 秒，中位数 **2.367 秒**。1 MiB 预算的流式构建用时 2.371 秒，禁用缓存用时 3.845 秒。六次 ELF 均与首轮对应缓存模式的 ELF 逐字节一致，六次运行的 CSV 也与原审计一致。

## 实现与验证要点

- Stage‑0 的循环探测只在诊断模式相同且没有回边，或完整状态相等时复用传递结果。保留最终诊断、拓宽与清理。`53c5a98d` 覆盖深层 break 和拒绝例。
- `326c11f0` 为封闭的 trait 查询增加有界线程局部缓存，键含数据库与发布代次。带假设查询保留原路径，精确使用检查可以直接判空。
- `f3f53bed`、`0d84845d` 在目标布局已知时折叠步长，按目标位宽判断进位和乘法溢出。`d6ced69f` 给 O1 的小型强制内联函数提供跨单元可见性，限制操作数、函数数与目标特性，并让导入参与缓存键。原生边界测试覆盖 O0、O1 和 O2。
- `0f64a5d9`、`a4196dcb`、`19a55038`、`a9fb2ecc`、`ded04b6b` 修正失效后复用视图、延迟回调存储和接口效应声明。早期错误消除后，后续批次暴露的问题也一并修正。保留原拒绝用例。
- `5200323c` 在验证计时中输出最慢声明名与表达式数。`ee21757e` 增加上游镜像发布及 IIR 子阶段计时。子阶段已包含在 IIR 墙钟内。
- `2891f8bc` 生成 40 个可达函数，验证 1 和 4 worker 下 ELF 完全一致且运行结果为 42。驱动全套 404 项通过，涵盖分层缓存编辑、驻留、热补丁、TPDE、max-opt 与流式水合。

Rust release 的 fcu 26 项、fcu_verify 106 项、循环和步长两组各 2 项端到端用例均通过。修复符号编号后，comptime_vm 的 tier_parity 15 项和 fcu_iir 的 cgu_and_llvm_emit 22 项均通过。PTC 桥接和 NF 类型谓词过滤组另有 3 项和 1 项通过。驱动全套的结果来自本轮较早的 12 线程运行，未在最后一次 Stage‑0 变更后重跑整套驱动。

在 `5d8d3a8e` 以 `-j 32` 和 O1 运行的 13 个包共通过 1,235 项，无失败、无过滤。各包通过数为 `mmap_kit` 3、`parallel_kit` 13、`source_map` 14、`soa_kit` 10、`body_ir` 43、`pool` 61、`fcu` 46、`resolution` 68、`verify` 217、`iir` 60、`hydrate` 14、`elab` 672、`luna` 14。

## 23 项源码开销的处理范围

下表按[原审计](07-performance-audit-95dfcf4d.md)的顺序编号。每行列出可以单独复查的提交。端到端对照包含多项改动，不能把整条路径的收益归给单项。

| 编号 | 路径 | 实际变化与保留的工作 | 提交 |
|---:|---|---|---|
| 1 | 映射类型池 | 已发布 lane 经原子位图查找，已验证行直接读取所需列。窗口仍校验边界和校验块，摘要输入分块复制。 | `e37768b4` `fe1837c5` `f9e6602d` |
| 2 | 载荷重定位 | 连续访问用角色游标，随机访问跳过整组，保持原有句柄重定位。 | `e37768b4` |
| 3 | 关联成员和字段 | 每 128 行按需分配表头页，复用尾表边界、关联成员名和所属声明。池身份不符时仍解码。 | `ea123182` `4d8533f6` `893e1429` |
| 4 | 映射 impl | 按 trait、主体、实现声明索引，按层取候选，保留同层歧义和顺序。跨镜像父声明保留检查扫描。 | `d9daf5b8` `893e1429` |
| 5 | 源码补载 | 会话内复用 impl 反向索引与访问状态，正文阶段按需重置，保留通用候选。 | `014ea290` |
| 6 | 单文件还原 | 路径索引及稀疏起始文件号保留原始诊断 ID，免填空文件。 | `014ea290` |
| 7 | 派生还原 | 限定到目标文件，按文件和序号定位。反转后弹出维持源序。 | `014ea290` |
| 8 | 正文快照 | 按列复制已验证 BodyIr，不再往返编码，仍保留独立所有权。 | `1d177d00` |
| 9 | 后端输入 | 关闭摘要计算时追踪可达声明及隐式引用，完整摘要仍用全表。 | `c9d81e15` |
| 10 | 重任务调度 | 按权重顺序领取与窃取，避免先私占下一批重任务。 | `6220e4f9` |
| 11 | 验证波次 | 单任务直接执行，减少重复排序与唤醒，循环组按实际摘要读取重算。保留波次屏障和所有成员的最终认证。 | `6220e4f9` `4828f652` |
| 12 | 私有调用图 | 一遍分别收集可达调用和摘要读取，按分量对去重，函数值引用仍约束顺序。 | `01c66e95` |
| 13 | Tarjan 出栈 | 收集完整分量后按声明号排序，保留诊断顺序。 | `01c66e95` |
| 14 | 所有权 | 代次复用状态，合并有序事件，空队列直接推进直线边。汇合和反向清理仍逐槽保存所需状态。 | `d99365d2` `cc8e7604` |
| 15 | 闭包 | 表达式与绑定按区域分组，外层借用和捕获在遍历子区域时记录。 | `edd7df09` |
| 16 | 依赖图 | 大集合哈希去重，按槽维护有序索引，末个后继接收原状态。在固定分析区域内缓存别名判断，完整键复核命中。 | `6820a399` `ddbb3526` `e709bad3` |
| 17 | impl 一致性 | 建表时索引精确表头，按 trait 预筛，剩余候选仍做交叠检查。 | `e0c729a1` `5bb1fbb2` |
| 18 | 宽类型 | 首个名称与显式编码建表，批量补齐按值字段缺失的定义，保留递归布局检查。 | `f216d9e3` `5bb1fbb2` |
| 19 | 显式缓存 | 整项目未命中时查上游。分层命中核对键、ABI 和镜像根，覆盖层与活动版本沿原路径处理。 | `9f5f324b` |
| 20 | 驻留模式 | 复用未变文件的依赖关系，按变更范围选取签名、布局与初始化入口。 | `b6864013` |
| 21 | 普通原生构建 | O0 实例指纹、独立 FlowIR 降码、x86 发射、无重叠 ELF 区间并行。队列扩展与懒加载、需要新符号的重试和诊断合并仍有序。 | `f74716a7` `1be9ea51` `131edf8e` `454438e3` |
| 22 | 默认水合 | 只有热补丁路径计算外层顺序，普通链接器排序一次。 | `b1cb0c6e` |
| 23 | 流式水合 | 原生产品按引用送入文件链接器，去掉同时驻留的整套编码副本。预算只限制载荷窗口，原产品、元数据和临时区仍占内存。 | `b1cb0c6e` |

## 复现与限制

在仓库根目录按[原审计的复测入口](07-performance-audit-95dfcf4d.md#复测入口)生成相同嵌套输入和设置隔离目录。以下摘录列出本轮使用的关键命令，`RUN` 为独立临时目录。首轮命令适用于 `ee21757e`，修复后的命令适用于 `5d8d3a8e`。对照历史结果时需分别构建各自版本的 Stage‑0 和 Stage‑1。

```bash
set -e
export LUNA_SKIP_AUTO_FMT=1 LUNA_TIMINGS=1
export RUN="$(mktemp -d)"
export TMPDIR="$RUN/tmp" XDG_CACHE_HOME="$RUN/xdg"
mkdir -p "$TMPDIR" "$XDG_CACHE_HOME" "$RUN/bin"
python3 -B development/check.py --timeout 600 -- build -Z unstable-options \
  --release -p luna --artifact-dir "$RUN/bin"
S0="$RUN/bin/luna"
S1="$RUN/s1"
safe=(python3 -B development/luna_safe.py --max-rss-mib 12900 --timeout 750 --max-jobs 16)
"${safe[@]}" --luna-bin "$S0" -- build compiler-neo/luna --sysroot library \
  --cache-dir "$RUN/build" -j 12 --opt-level 1 -o "$S1"
"${safe[@]}" --luna-bin "$S0" -- test compiler-neo/driver --sysroot library \
  --cache-dir "$RUN/cache" -j 12 --opt-level 1
for bin in "$S0" "$S1"; do
  for j in 16 4 1; do
    LUNA_VERIFY_TIMINGS=1 perf record -q -F 199 -e cycles:u -o "$RUN/$(basename "$bin")-$j.data" -- \
      "${safe[@]}" --luna-bin "$bin" -- check compiler-neo/verify --sysroot library --no-cache -j "$j"
  done
  LUNA_VERIFY_TIMINGS=1 python3 -B development/luna_safe.py --max-rss-mib 12900 \
    --timeout 600 --max-jobs 32 --luna-bin "$bin" -- check compiler-neo/verify \
    --sysroot library --no-cache -j 32
done
freight=("${safe[@]}" --luna-bin "$S1" -- build demos/freight --backend=tpde \
  --opt-level 0 --sysroot library -o "$RUN/freight")
for j in 8 8 8 8 1 16; do
  "${freight[@]}" --cache-dir "$RUN/final-cache" -j "$j"
  "$RUN/freight" demos/freight/district.map 300 32 "$RUN/result-$j.csv"
  sha256sum "$RUN/freight" "$RUN/result-$j.csv"
done
"${freight[@]}" --cache-dir "$RUN/final-cache" -j 8 --hydrate-streaming --hydrate-mem-budget=1MiB
"${freight[@]}" --no-cache -j 8
full=(python3 -B development/luna_safe.py --max-rss-mib 12900 --timeout 600 --max-jobs 32)
fr32=("${full[@]}" --luna-bin "$S1" -- build demos/freight --backend=tpde --opt-level 0
  --sysroot library -o "$RUN/fr32" -j 32)
for mode in warm warm2 warm3 streaming no; do
  opts=(--cache-dir "$RUN/final-cache")
  if [[ "$mode" == streaming ]]; then opts+=(--hydrate-streaming --hydrate-mem-budget=1MiB); fi
  if [[ "$mode" == no ]]; then opts=(--no-cache); fi
  "${fr32[@]}" "${opts[@]}"
  "$RUN/fr32" demos/freight/district.map 300 32 "$RUN/$mode.csv"
  cmp "$RUN/$mode.csv" "$RUN/result-8.csv"
  if [[ "$mode" == warm ]]; then cp "$RUN/fr32" "$RUN/ref32"; fi
  if [[ "$mode" != no ]]; then cmp "$RUN/fr32" "$RUN/ref32"; fi
done
"${full[@]}" --luna-bin "$S0" -- build compiler-neo/luna --sysroot library \
  --cache-dir "$RUN/build32" -j 32 --opt-level 1 -o "$RUN/s1-32"
"${full[@]}" --luna-bin "$RUN/s1-32" -- build demos/freight --backend=tpde --opt-level 0 \
  --sysroot library --cache-dir "$RUN/cold32" -o "$RUN/freight32-cold" -j 32
"$RUN/freight32-cold" demos/freight/district.map 300 32 "$RUN/cold32.csv"
cmp "$RUN/cold32.csv" "$RUN/result-8.csv"
cmp "$RUN/freight32-cold" "$RUN/ref32"
for mode in warm warm2 warm3 streaming no; do
  opts=(--cache-dir "$RUN/cold32")
  if [[ "$mode" == streaming ]]; then opts+=(--hydrate-streaming --hydrate-mem-budget=1MiB); fi
  if [[ "$mode" == no ]]; then opts=(--no-cache); fi
  "${full[@]}" --luna-bin "$RUN/s1-32" -- build demos/freight --backend=tpde --opt-level 0 \
    --sysroot library -j 32 -o "$RUN/freight32-cold" "${opts[@]}"
  "$RUN/freight32-cold" demos/freight/district.map 300 32 "$RUN/confirm-$mode.csv"
  cmp "$RUN/confirm-$mode.csv" "$RUN/result-8.csv"
  ref="$RUN/ref32"
  if [[ "$mode" == no ]]; then ref="$RUN/fr32"; fi
  cmp "$RUN/freight32-cold" "$ref"
done
LUNA_VERIFY_TIMINGS=1 "${full[@]}" --luna-bin "$RUN/s1-32" -- check compiler-neo/verify \
  --sysroot library --no-cache -j 32
python3 -B development/check.py --timeout 180 -- test --release \
  -p comptime_vm --test tier_parity -p fcu_iir --test cgu_and_llvm_emit
for target in packages/{mmap_kit,parallel_kit,source_map,soa_kit} \
  compiler-neo/{body_ir,pool,fcu,resolution,verify,iir,hydrate,elab,luna}; do
  "${full[@]}" --luna-bin "$S0" -- test "$target" --sysroot library \
    --cache-dir "$RUN/cache" -j 32 --opt-level 1
done
python3 -B development/check.py --timeout 70 -- test --release \
  -p fcu_elab --test ptc_bridge_soundness -p luna --test fcu_nf_identity_and_layout_domain_e2e predicate
```

- 计时以编译器输出为准。性能采样使用 `cycles:u` 按 period 加权，单独统计可执行文件时明确标出。没有调用栈，不能把原子操作全部记作等待。脚本的 RSS 为进程树采样峰值。
- Stage‑1 检查验证器成功不代表完整 Stage‑2 自举通过。没有执行全 Rust workspace、全目标架构、ThinLTO 或所有缓存编辑组合。未逐项隔离测量所有 23 条路径，也未做超大输入下的进程内存上界证明。

## 2026-12-30 两代编译器的阶段并发

在同一台 Linux x86‑64 主机（Ryzen 9 9950X3D，16 个物理核，32 个逻辑核）上按顺序运行，每次启动一个新进程，传入 `-j 32`，保留系统页缓存。下表是单次墙钟样本，取自 `LUNA_TIMINGS=1`。各阶段计时有嵌套，不能累加。峰值 RSS 由 `development/luna_safe.py` 对进程树采样。小幅波动需要重复采样才能判断趋势。

### 固定同一份 Flurry 输入

固定 `853a5be71` 的 `library`、`compiler-neo`、`packages` 和 `demos`。Stage‑0 release 的 SHA‑256 前缀为 `dde71e8f2fda` 和 `42a5328663c1`。Neo 对照为 `3da905007328` 和 `47888efdac17`，后者对应 `20c775d46`。表中单位为毫秒。

| 命令和缓存 | 基线 | 新版 |
|---|---:|---:|
| Stage‑0 检查验证器，禁用缓存 | 31957.4 | 12711.1 |
| Stage‑0 构建 freight，冷 | 1555.2 | 1243.1 |
| Stage‑0 构建 freight，热 | 256.2 | 245.2 |
| Neo 构建 freight，冷 | 13622.69 | 12308.62 |
| Neo 构建 freight，热 | 21.11 | 21.40 |

Stage‑0 检查的发现耗时从 17816.6 降至 1655.6 毫秒。51 次配置准备共编译 5 次基础输入，复用仅限一次请求。HIR 降码从 498.7 降至 150.3 毫秒，分析和验证从 12819.2 降至 10133.9 毫秒。进程树峰值从 2323 降至 1978 MiB。单独提高线程数的收益有限，16 线程时新版总耗时为 13670.1 毫秒。

新版 Neo 冷构建 freight 时，上游发布占 10498.72 毫秒，约为总耗时的 85%。IIR 降码占 557.90 毫秒。八次冷、热构建的产物都实际执行了。每一代编译器的四份 ELF 分别逐字节一致，全部 CSV 的 SHA‑256 为 `ce210041eddf71c66e23bdcd100b9944a9b8d6d1b7758eb4394550e4a33cff62`。

### 检查模式的隐式实例化

另外固定 `35143ab82` 的解析器和依赖。分别给每个 Neo 可执行文件一个全新的缓存目录，运行 `check compiler-neo/resolve`。按约 100 毫秒间隔读取编译器进程的累计用户态和内核态 CPU 时间，用差值除以实际采样间隔，再按单调时钟与分析日志对齐。用核数表示采样区间内平均占用的逻辑核数，无法直接表示瞬时活跃线程数。

| Neo 二进制前缀 | 总秒数 | 最后一次分析线程汇合至结束 | 峰值 RSS |
|---|---:|---:|---:|
| `d16ca2056ad2`，串行清理回放 | 86.38 | 46.6 秒 | 533 MiB |
| `47888efdac17`，分批并行回放 | 60.92 | 21.0 秒 | 557 MiB |
| `b27c4b4515a9`，并行恢复清理根并扩大批次 | 55.07 | 15.0 秒 | 527 MiB |

`check` 在分析阶段对延后确定的析构效应进行检查。即使构建阶段的 `iir-lower` 为零，`CleanupReplay` 仍会沿具体调用图实例化、复验和降码。上表第二次运行的 6107 个实例分布在 51 批，其中 2846 个需要重新特化。清理根准备占 5.61 秒，实例队列占 15.09 秒，延后析构校验占 1.75 毫秒。实例队列平均使用 3.3 核，100 毫秒采样峰值约 17.3 核。上游的公开函数分析平均使用 26.0 核。impl 索引、初始化与宏语法检查，以及上游发布后的挂载工作也有接近单核的区间。

最后一轮对应 `3bfba764f`，额外设置 `LUNA_ANALYSIS_TIMINGS=1`，原始采样间隔约 10 毫秒，合并相邻十个间隔再比较。选取和恢复根节点共约 0.61 秒。保持同样的 6107 个逻辑实例和 2846 次特化，批次数从 51 降至 29。工作线程上限为 32。按固定窗口计算，实例阶段峰值 23.9 核，平均 3.7 核。移动同样长度的窗口后峰值可达 29.4 核。短任务的峰值受窗口位置影响较大。

在 14.00 秒实例处理中，有 28 批需要特化，其中 4 批不足 32 项。分派到汇合的累计时间为 2.12 秒，同批最长任务的时长之和为 2.06 秒。各任务累计 43.26 秒，包含并行重叠与等待。剩余约 11.88 秒包括实例规划、准备源数据、顺序降码与登记调用边等，尚未逐项分解。不能将这一差额全部归为调度等待。

### 验证器无缓存自检

以 `b27c4b4515a9` 检查 `6f4456330` 的验证器及依赖，开启上述两项计时。编译器在 310.42 秒内完成，0 错误、0 警告，进程树峰值 722 MiB。先前失败的运行没有走完整条清理路径，不能用来计算这次成功检查的加速比。

| 阶段 | 墙钟秒 | 平均用核 | 约 100 毫秒采样峰值 | 低于 2 核的累计秒数 |
|---|---:|---:|---:|---:|
| 规格视图 | 12.0 | 9.3 | 27.1 | 7.0 |
| 契约注册 | 10.0 | 6.7 | 29.9 | 7.3 |
| 私有函数 | 204.0 | 6.3 | 31.4 | 129.1 |
| 公开函数 | 16.7 | 23.5 | 30.4 | 2.1 |
| 清理实例化 | 51.6 | 2.0 | 19.0 | 44.5 |

私有函数阶段从第 36.0 秒持续到第 239.9 秒。4289 个函数体的初次并行处理用时 3.03 秒，剩余时间包括分组验证、循环依赖收敛和结果发布。这些子步骤仍需分别测量。契约注册的 19759 项中，`luna_verify.passes` 的一项 `eq` 用时 8.15 秒。清理实例化在第 258.5 秒启动，12426 个实例中有 5581 个并行复验，54 批中的 53 批包含特化任务。分派和汇合共 10.97 秒，同批最长任务时长之和为 10.89 秒。一个包含 81 项的复验批次几乎全程在等待其中耗时 3.69 秒的任务。

### 最终集成检查

用 Stage‑0 在独立空缓存中以 `-j 32 --opt-level 1` 构建 `6f4456330` 的 `compiler-neo/luna`。总计 190.90 秒，进程树峰值 8760 MiB。分析与验证占 151.05 秒，实例化与降码占 8.33 秒，代码生成与链接占 24.89 秒。

生成的 Neo（`dd11d88aff36`）在上述固定的 `853a5be71` 输入上冷、热构建 freight 各用 4895.58 和 11.75 毫秒。冷构建中上游发布占 85.7%。两个 ELF 均与前面的 Neo 产物逐字节一致，执行结果的 CSV 也一致。此处单独记录集成检查，未控制构建 Neo 本身的优化级别与前面各轮一致，不能把时间差全归于并发改动。

用该 Neo 以 `-j 32 --no-cache -Z backend=max-opt -O 1 --target aarch64-macos` 分别构建 `formal/capture/leaf.fl` 和 `formal/capture/sum.fl`。在 M1 真机上检查了两份 Mach-O，均通过签名验证，有且仅有一个导出的 `_main`，运行退出码均为 42。本轮未执行完整 Stage‑2 自举或全部 driver 测试。

### 复测入口

在对应源码根目录运行。为每个版本提供独立的空目录 `RUN`，设置 `S0` 和 `S1` 为对应的绝对可执行路径。重复构建时沿用本版本的缓存与输出路径。

```bash
export LUNA_TIMINGS=1
safe=(python3 -B development/luna_safe.py --max-jobs 32 --timeout 720 \
      --max-rss-mib 6400 --min-avail-mib 7300 --kill-avail-mib 3800)
"${safe[@]}" --luna-bin "$S0" -- check compiler-neo/verify --no-cache --sysroot library -j 32
for stage in s0 s1; do
  exe="$S0"
  extra=()
  if [[ "$stage" == s1 ]]; then
    exe="$S1"
    extra=(-O 0 -Z backend=tpde)
  fi
  for mode in cold warm; do
    "${safe[@]}" --luna-bin "$exe" -- build demos/freight --cache-dir "$RUN/$stage.img" \
      -o "$RUN/$stage.elf" "${extra[@]}" --sysroot library -j 32
    timeout 15 "$RUN/$stage.elf" demos/freight/district.map 300 32 "$RUN/$stage.$mode.csv"
    sha256sum "$RUN/$stage.elf" "$RUN/$stage.$mode.csv"
  done
done
# 切换至解析器样本对应的源码根目录后执行
"${safe[@]}" --luna-bin "$S1" -- check compiler-neo/resolve --cache-dir "$RUN/resolve.img" \
  --sysroot library -j 32
# 在 6f4456330 上使用对应自检二进制
LUNA_ANALYSIS_TIMINGS=1 "${safe[@]}" --luna-bin "$S1" -- check compiler-neo/verify \
  --no-cache --sysroot library -j 32
```
