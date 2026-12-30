# Neo LSP 大表延迟、压力边界与编辑功能

2026-12-29，Linux x86-64，Ryzen 9 9950X3D，32 逻辑核，约 30.5 GiB RAM。范围仅为测量。编译器和扩展使用 `eefba0206` 的内容，回退实验改动后的 `7008cb26a` 与它的 Git 树相同。下文只报告原版行为。测试走独立 Neo 子进程的 stdio，未启动 VS Code 窗口。

## 先判断卡在哪一层

1. **进程能否启动**。仓库 [VS Code 扩展](../../eco/vscode-flurry/src/extension.js#L1054) 固定拼接 `lsp --stdio`，实测该 Neo 返回 unknown subcommand，退出 2。可用入口为 `serve lsp --stdio`。本机工作区还设置了 `flurry.anar.enable=false`。用户实际使用的扩展版本、可执行文件与启动参数未知，不能据此认定用户遇到的卡顿发生在启动阶段。
2. **请求有回复，但先排队数秒**。首检期间只有部分纯文本请求可旁路。2.96 MB 的 x86 文件超过单文件 256 KiB 的快照上限，连折叠也要等待检查。语义请求、同步操作还会形成队首屏障。
3. **检查完成后仍有慢请求**。悬停返回整个枚举。文档符号、引用和导航会为每个位置重新读取文本并从头计算 UTF-16。大枚举和大量独立声明分别放大两条路径。
4. **编译器有真实诊断**。x86 首诊 6 条，首条为 [第 21927 行](../../packages/hardware_kit/generated/x86.fl#L21927) derive 的 `E2501 comptime arena budget exhausted`。插入一行注释后首条随版本移动一行。服务能继续应答，但不能把恢复索引上的结果当成完整类型检查成功。

## hardware_kit 实测

每轮新进程、空临时缓存、当前仓库和 library。操作系统文件缓存未清空。记录 didOpen 开始到对应版本诊断的墙钟时间。发完 didOpen 250 ms 后请求折叠，收到后再请求全量着色。热请求在诊断后逐个发出，每项先取参考响应，随后 30 次检查内容一致。单请求从写入前到 Python 收完响应体，排除该包 JSON 解码、排版与界面绘制。调用顺序影响结果，第二个请求的耗时无法代表它在首检中排第一时的延迟。

| x86.fl，44,055 行，2,956,762 B | 第 1 轮 | 第 2 轮 | 第 3 轮 | 中位数 |
|---|---:|---:|---:|---:|
| 首诊 ms | 5833.60 | 5596.92 | 5565.79 | 5596.92 |
| 折叠 ms | 5609.58 | 5372.37 | 5339.83 | 5372.37 |
| 全量着色 ms | 81.09 | 81.88 | 87.00 | 81.88 |
| 热悬停 P50 / P95 ms | 2.40 / 3.50 | 2.58 / 3.66 | 2.41 / 5.32 | 2.41 / 3.66 |
| 热定义 P50 / P95 ms | 2.98 / 4.19 | 3.18 / 4.27 | 3.05 / 4.12 | 3.05 / 4.19 |
| 文档符号 ms | 49.57 | 46.29 | 48.50 | 48.50 |
| 文件头增量插入一行注释到新诊断 ms | 5278.16 | 5246.00 | 5469.34 | 5278.16 |
| 服务进程峰值常驻内存 MiB | 830.3 | 778.7 | 826.3 | 826.3 |

`Instruction` 悬停响应体 **475,693 B**，定义 **184 B**，大纲仅 13 条 **2,723 B**，全量着色 **2,814,248 B**。定义虽小，[查询渲染](../../compiler-neo/driver/src/query.fl#L628) 仍会构造声明全文作为中间 detail。[客户端读包](../../eco/vscode-flurry/src/lsp_client.js#L298) 每次拼接已读前缀。Node v26.13.1 对合成的 2,814,244 B 着色响应分别按 64、8、4 KiB 分片，组包加 JSON 解码 7 次中位数为 13.60、47.51、87.43 ms。该实验只改变分片大小，不代表 VS Code 实际分片或总绘制时间。

另外两个真实文件各用新进程测一次。aarch64.fl（914,449 B）首诊 5518 ms，6 条诊断，首条也为 E2501，折叠 5276 ms，着色 23.68 ms，Instruction 悬停 139,219 B。scheduling/x86/resources.fl（976,535 B）本文件零诊断，首诊 5722 ms，折叠 5484 ms，着色 30.33 ms，ResourceKind 悬停 7,086 B。同包较小文件也出现五秒级等待。

### 一字节触发的延迟突变

用同一个 10,000 项枚举，仅在文件末尾填充空格。独立进程各测两次，均零诊断。这个对照隔离了语义工作量和返回大小。

| 源码字节 | 首诊 ms | 折叠等待 ms | 折叠处理 ms | 折叠往返 ms | 折叠和着色先于诊断 |
|---:|---:|---:|---:|---:|---|
| 262,144 | 1664.75 | 0.007 | 1.413 | 1.47 | 是 |
| 262,145 | 1663.47 | 1413.210 | 1.129 | 1414.39 | 否 |
| 262,144 复测 | 1682.58 | 0.006 | 1.555 | 1.60 | 是 |
| 262,145 复测 | 1695.54 | 1445.282 | 1.119 | 1446.46 | 否 |

[服务的 capture](../../compiler-neo/driver/src/lsp_transport.fl#L386) 在空闲检查期间最多复制 64 个打开文档，单文件 ≤ 256 KiB，合计 ≤ 2 MiB（含路径）。[旁路方法](../../compiler-neo/driver/src/lsp_transport.fl#L158) 包括格式化、全量着色、折叠、选择范围。只有连续且修订号一致的队首文本请求能走这条路。即使小文件也不能越过先到的语义请求。硬件包三张表都超过单文件门槛。这个阈值管调度，和拒收报文的硬限制不同。

### 同时发出五个请求，再连续输入

向新构建的 x86 会话一次写入以下五个请求，时间均从同一批开始计算。服务端计时区分入队等待和处理，客户端列还包括回包及读取前面响应的开销。

| 请求顺序 | 服务端排队 ms | 服务端处理 ms | 客户端收齐 ms |
|---|---:|---:|---:|
| semanticTokens/full | 5226.10 | 81.12 | 5307.95 |
| documentSymbol | 5307.87 | 48.71 | 5356.67 |
| foldingRange | 5356.58 | 24.19 | 5380.89 |
| hover | 5380.77 | 2.66 | 5383.64 |
| definition | 5383.56 | 3.03 | 5386.70 |

首诊 5477.46 ms。内部报告 329 个源文件，392 个派生输入，12 条诊断，其中包和 sysroot 各 6 条。初始值阶段 2939 ms，public 阶段 1466 ms。首诊后同一位置单次补全 1.05 ms（10 项），引用 22.18 ms（7 项），文档高亮 22.02 ms（5 项）。数字表示返回项数，未逐项核对语义覆盖。

每隔 100 ms 插入一行注释，连续 10 次。前 9 次检查均记录 `superseded=true publications=0`，第 11 版在最后一次发送后 **5529.55 ms** 给出 6 条诊断，位置正确移动 10 行。最终初始值阶段仍要 2981 ms，public 阶段 1494 ms。此次过期结果抑制生效，安静下来之后仍付出了接近首次检查的代价。

### 采样和阶段定位

打开详细计时的独立 x86 轮次，折叠等待 5795.76 ms，实际处理 25.10 ms。初始值阶段 3486 ms，其中 `hardware_llvm_tables.x86.TABLE` 占 2379 ms，aarch64.TABLE 占 618 ms。仅改注释后两项仍为 2318 和 305 ms。两项嵌套在阶段耗时内，不可重复加总。

独立首诊的 Linux perf 用户态 149 Hz 采样，过滤 Python 后 2077 个自身样本。[walk_variants](../../compiler-neo/elab/src/infra_headers.fl#L151) 为 216 个（10.40%），[Expressions.variant](../../compiler-neo/elab/src/patterns.fl#L255) 为 128 个（6.16%），SemanticPool.insert_ordered 为 82 个（3.95%）。variant 每次先收集叶变体，再按名称、可选目标和歧义条件遍历。建议验证按声明与修订复用叶序和候选集合的收益，保留分组路径、重复名、编码顺序及载荷检查。自身样本占比不能直接换算成墙钟加速比。

### 两条独立压力轴

下表每档独立运行一次。仅测枚举声明时没有真实 TABLE 的初始化、派生和使用点，不能用行数直接外推真实工程。

| 合成枚举变体数 | 源码 B | 首诊 ms | 折叠 ms | 全量着色 ms | 悬停响应 B |
|---:|---:|---:|---:|---:|---:|
| 10,000 | 128,935 | 1585 | 2.17 | 4.83 | 139,008 |
| 100,000 | 1,388,935 | 1766 | 1530 | 23.67 | 1,489,008 |
| 500,000 | 7,388,935 | 2399 | 2273 | 159.73 | 7,889,008 |
| 950,000 | 14,138,935 | 3178 | 3153 | 372.64 | 15,089,008 |
| 1,050,000 | 15,688,935 | 2702 | 2659 | 356.16 | 16,739,008 |

全部完成且零诊断。最大输入的进程峰值 779.4 MiB。其 didOpen 正文 16,739,113 B，连帧头共 16,739,141 B，仍在 [MAX_BODY](../../compiler-neo/driver/src/rpc_wire.fl#L8) 之内。**16,777,216 B 限制作用于入站 JSON 正文**，包含 URI、字段与转义后的文本。换行、引号和客户端 Unicode 编码都会改变上限，不能简化为 16 MiB 源文件。[队列](../../compiler-neo/driver/src/lsp_transport.fl#L119) 另有 256 个按报文与 JSON token 数估算的计费单位，大报文可能独占窗口。

把枚举增加到 **1,060,000** 项。源码仅 15,848,935 B，didOpen 正文已达 16,909,113 B。握手正常，随后客户端写管道时收到 `BrokenPipeError`（探针退出 1），未收到诊断。该轮未触发内存保护。这是当前序列化方式下的越界例子，不能作为统一的行数上限。

| 独立函数数 | 源码 B | 文档符号响应 B | 首诊后 documentSymbol ms |
|---:|---:|---:|---:|
| 1,000 | 36,780 | 197,485 | 123.78 |
| 4,000 | 153,780 | 806,485 | 2053.56 |
| 12,000 | 469,780 | 2,440,485 | 18852.19 |

额外对 4,000 条场景采样，包含首诊和请求的 1379 个非 Python 样本中，item_range 自身 193 个，UTF-8 解码 84 个，居前两位。每轮校验返回条数等于声明数。4 倍、3 倍条目分别花约 16.6 倍、9.2 倍时间。[item_range](../../compiler-neo/driver/src/lsp.fl#L375) 每次读取目标文本，对起止位置各调用一次[从首字符遍历的 UTF-16 转换](../../compiler-neo/driver/src/rpc_text.fl#L116)。大纲还分别生成 selectionRange 和 range。均匀分布的声明会重复遍历越来越长的前缀，符合二次增长。x86 只有 13 条大纲，不能拿 12,000 函数的 18.85 秒解释它的首诊。

### 处理顺序建议

1. 首先把启动参数、实际进程版本和请求时间线记录在一起。分别看首次可见文本响应、首次可靠导航、最终诊断。把上面相差一字节的对照和五请求并发作为验收。
2. 让大文件的文本服务与检查进度解耦，控制快照总量并保证修订一致性。检查路径优先调查 TABLE 初始化的重复工作与预算诊断，保留检查和失败信息。别把单纯提高预算当作性能改善。
3. 让位置列表复用同一快照的行索引，避免把完整声明传给只消费位置的请求。大声明的悬停优先给出签名、摘要、所属文档和定义入口。单独验证多字节字符、CRLF、跨文件改名和极长单行。
4. 接通已有服务能力到客户端，再扩充下面的 Flurry 语义信息。验收要同时看协议返回内容和实际 UI。

## 不含宏的功能对照

在相同客户端能力声明下，实测 Neo 和本机 rust-analyzer 1.99.0-nightly (73dc916 2026-08-01) 的 initialize。Neo 有 21 个顶层键，RA 多出 `callHierarchyProvider`、`codeLensProvider`、`documentOnTypeFormattingProvider`、`documentRangeFormattingProvider`、`workspace`、`experimental`。键含编码、同步与扩展容器，无法按数量计算完成率。以下区分协议实测、源码走查和功能目标。Rust 侧除本机悬停和握手外，参照 [rust-analyzer 功能说明](https://rust-analyzer.github.io/book/features.html) 与 [配置项](https://rust-analyzer.github.io/book/configuration.html)，未做异构工程速度排名。

| 场景 | Neo 服务与仓库扩展 | Rust 对照和差距 |
|---|---|---|
| 文档和悬停 | 跨文件别名 `pick` 返回原函数签名，局部变量返回 `u32`。函数上方的 `---`、`--` 和结构体上方的嵌套块注释均未显示。直接指向这三段注释均为 null。改注释后签名不变。扩展已有 Markdown 渲染 | 实测 Rust 调用点返回原定义文档，Pair 返回文档、size = 8、align = 0x4、no Drop 和命中范围。Neo 的 [hover](../../compiler-neo/driver/src/editor_signatures.fl#L290) 只拼源码或推导类型，响应无 range |
| 补全、参数帮助 | 实测别名补全含原签名，signatureHelp 有参数标签和活动下标，两者都无文档。服务声明 `(`、`<`、`,`，扩展只注册 `(`、`,` 触发签名 | RA 有自动导入、后缀补全和上下文补全等。Neo 在本例未展示导入编辑或文档解析 |
| 跳转、引用、改名 | 别名跳转、两处调用及声明的引用、带 emoji 的 UTF-16 命中正确。临时跨包工程返回 4 条引用，改名覆盖 3 个文件，关闭定义文件后的测试拒绝改名。typeDefinition 在函数名上指回函数。服务提供 implementation 和 typeDefinition，扩展缺少对应 provider。工作区符号从打开文件的工程根枚举 | RA 另有调用层级和 Code Lens。需要分别验收 trait、实现、泛型实例和未打开工程的导航 |
| 提示与修复 | 实测局部 `let v` 有 `: u32`。服务有 [带版本的单文档 quickfix](../../compiler-neo/driver/src/lsp_actions.fl) 和 selectionRange。扩展未注册 inlayHint、codeAction、selectionRange | RA 提供更细的参数、类型、生命周期提示和重构操作。握手支持 codeAction 不说明已有提取函数、自动导入或跨文件重构 |
| 着色、折叠、大纲 | [着色](../../compiler-neo/driver/src/lsp.fl#L1061) 依词法、首字母和相邻 token 猜测类型与函数，未遍历注释 trivia，仅 full。折叠匹配跨行花括号。大纲是平铺名称范围，枚举变体不单列 | 尚缺基于解析身份的着色、范围或增量响应、注释折叠、结构化子项和完整声明范围 |
| 诊断、格式化 | 有版本化推送、单文档拉取和整文档格式化。扩展使用推送。大表编辑后的检查耗时接近首次打开 | RA 另声明范围和键入格式化。检查恢复、取消、旧版本结果与慢请求相互影响应单独测量 |

### Flurry 需要独立验收的内容

- **文档归属**。区分声明文档、普通紧邻说明、尾注、空行分隔和格式指令。通过声明身份检查别名、重导出、方法、字段、变体，以及编辑后的新版本。补全、悬停、签名帮助应对同一声明给出一致的文档来源。普通注释是否自动并入文档需明确展示策略。
- **函数语义**。源码里的 `pure` 只能说明写过该限定符。应区分声明契约与编译器已证的 [P0–P5](../../docs/resource-management/runtime-purity.md#the-six-tier-purity-hierarchy-p0p5)、适用前提、终止性、资源读写和失效范围。在调用点另查具体实例的错误行、效应、默认子句与 trait 阶段选择。缺少摘要时不能猜等级。
- **布局与资源**。区分声明和实例、目标 ABI、大小、对齐、填充、字段偏移、枚举标签、BitVec 位宽及 Drop 责任。泛型参数未定、目标未知、检查失败时应说明不可得，避免用宿主机大小代替目标布局。
- **使用点语义**。逐项检查 occurrence typing 和模式分支收窄、运行时依赖来源与 allocator 身份、comptime 值与 NF 头、隐式转换、移动和清理点。仅有声明签名不足以证明这些信息已送达编辑器。

## 复现与证据范围

从 `/home/fin/luna` 运行。stage-0 仅构建 Neo，构建入口退出 0，耗时 90.82 s，缓存有复用。测试对象为 release Neo，SHA-256 为 `a81e16b7c4f3805244272f9e606f83d39c4ff6a77afc0c9c6964c2c262cef25c`。构建器取自本机 `target/cargo/release/luna`，SHA-256 为 `23241b367f2ab354e54ba832c59e798f5c3b1e054c92127f9e990e3022e114c8`。复现时可直接指定同版本 Neo。

```sh
scratch=$(mktemp -d)
b="$scratch/neo"
t=issues/0472-neo-lsp-repeated-query-latency-and-missing-import-completions
python3 -B development/luna_safe.py --max-jobs 12 --max-rss-mib 14500 \
  --luna-bin target/cargo/release/luna --timeout 1200 -- build compiler-neo/luna \
  --release -o "$b" --sysroot library --cache-dir "$scratch/build" -j 12
profile_neo() {
  timeout 100 python3 -B "$t/table_profile.py" "$b" --timeout 55 "$@"
}
for pass in 1 2 3
do
  profile_neo --during --hot 30 --edit
done
LUNA_TIMINGS=1 LUNA_ANALYSIS_TIMINGS=1 profile_neo --during --hot 1 --edit
profile_neo --during --hot 10 --source packages/hardware_kit/generated/aarch64.fl
profile_neo --during --hot 10 --source packages/hardware_kit/generated/scheduling/x86/resources.fl --name ResourceKind
LUNA_TIMINGS=1 profile_neo --pipeline --burst 10 --methods completion references documentHighlight
for bytes in 262144 262145
do
  LUNA_TIMINGS=1 profile_neo --during --rows 10000 --pad-to "$bytes" --hot 2
done
timeout 45 python3 -B "$t/workspace_probe.py" "$b" . --cross-package
timeout 45 python3 -B "$t/hover_probe.py" "$b"
timeout 40 python3 -B "$t/compare_servers.py" "$b"
timeout 10 node "$t/client_profile.js"
# 此例预期超过协议上限，独立运行
profile_neo --rows 1060000 --hot 0

for rows in 10000 100000 500000 950000 1050000
do
  profile_neo --during --rows "$rows" --hot 2
done
for count in 1000 4000 12000
do
  profile_neo --declarations "$count" --methods documentSymbol --hot 0
done
# 大纲的 perf 回放把 --hot 0 --methods 换为 --declarations 4000 --methods documentSymbol --hot 0
timeout 60 perf record -e cpu-clock:u -F 149 -o "$scratch/neo.perf" -- \
  python3 -B "$t/table_profile.py" "$b" --hot 0 --methods
perf script -i "$scratch/neo.perf" -F comm,ip,sym | PYTHONPATH="$t" python3 -B -c '
from collections import Counter
from samples import label
import sys
rows = (line.split() for line in sys.stdin)
counts = Counter(label(row[2]) for row in rows if len(row) >= 3 and "python" not in row[0])
print(sum(counts.values()), counts.most_common(12))'
```

- 完整回放退出 0。例外为超长报文、前述错误的启动参数和内存保护中止的重试。
- [table_profile.py](table_profile.py) 的 `diagnostics`、`p50/p95/max`、`outline entries` 和 `[lsp] queue_us/serve_us` 分别定位版本、稳定性、返回数量和排队。按最近秩取分位数。压力用例每档独立进程，合成文件写临时目录。真实文件只做内存编辑。
- [hover_probe.py](hover_probe.py) 输出原始 Markdown、补全、导航、提示与文档更新，包含 CRLF、UTF-16 和跨文件别名。[compare_servers.py](compare_servers.py) 通过本地 Rust 单文件工程直接请求 RA，不依赖 Cargo 构建。RA 输出两次文件监听路径警告，握手和两次悬停均有正常结果。[client_profile.js](client_profile.js) 只调用当前扩展的读包逻辑。
- 同一台机器有其他负载。监控进程每 100 ms 检查服务 RSS 和主机可用内存，超过 10 GiB 或可用内存低于 4 GiB 与物理内存 10% 中的较大值时停止。额外计时轮次曾触发保护，未混入统计。只在同条件下比较数量级，不将单次压力结果当作普遍时限。
