# Proposal 0011 — Luna Agent 友好 CLI、语义查询、测试输出与原生 MCP 服务端

2026-12-13 · 分阶段实现 · 面向纯 FCU 架构的 `luna` 单二进制工具链，配套 [FL3 链接名](0009-symbol-mangling.md) 与 [原生调试符号](0010-debug-information.md)。

**当前范围**　本提案定义 `luna` 作为人类开发者与 AI Coding Agent 共用工具链的统一输出契约、结构化诊断格式、新版 `luna test` 渲染规范、虚拟文件覆盖、语义查询与检视子命令（`outline`、`query`、`inspect`、`expand`、`dump` 切片、`explain`、`eval`、`refactor`），以及原生 stdio MCP 服务端（`luna mcp`）。全部能力建立在现有纯 FCU 编译管线（`Fcu`、`SemanticPool`、`DenseDeclTable`、`FnVerificationSummary`、零拷贝 `.flimg` 镜像、`fcu_iir`）与 `anar::WorkspaceAnalyzer` 之上，不引入平行前端，也不恢复已退役的旧 NIR 管线。

---

## 1. 动机与设计原则

### 1.1 为什么 Flurry 特别需要语义级 Agent 工具链

与 C、Rust 或 Python 不同，Flurry 是一门设计高度统一的新系统级语言，**不在主流大语言模型的预训练语料中**。如果只提供传统面向人类终端的编译输出，Agent 在编写、修改和调试 Flurry 代码时会反复撞上五类结构性盲区：

1. **语言惯例与语法边界**：Flurry 没有 `Option` / `Result` 枚举（而是语言原生的可选类型 `?T` 与错误结果 `!E T`）；路径统一使用点分隔（`std.mem.Allocator`）而非 `::`；错误类型以 `Err` 结尾且变体为 `PascalCase`。靠经验盲猜极易触发大量无谓试错。
2. **两相编译（Comptime / Runtime）语义**：同一类型可同时存在 runtime trait 与 `pure comptime trait`，协议 trait 采用单 trait `^attrs.comptime_phase` 两相策略（`impl` 与 `comptime impl` 分立）；comptime 方法使用值引用语义而不存在 comptime 指针。纯文本 grep 无法区分某方法在当前上下文属于哪一阶段。
3. **运行时依赖类型与 Allocator 范式**：分配型容器通过可选默认类型参数与 `quote .allocator: lift *A = std.mem.DefaultAllocator.default` 携带 allocator，默认分配器借助 `DecideAllocErr(allocator)` 消去 `AllocErr`，自定义分配器保留 `![AllocErr]` 并生成独立环境交付计划。签名和错误行会随实参身份变化，必须由编译器直接回答推导结果。
4. **错误行与代数效应行**：错误行按标签身份去重合并，效应行保留 scoped labels 的重复次序与 handler 路由。调用点实际未处理的错误和效应，以及隐式 direct-passing 供应来源，无法从单文件字面推导。
5. **仿射资源 `Once` 与静态验证**：部分移出、重新初始化、失败路径清理、Drop 责任转移与内存视图可达性由 FCU 验证器判定。Agent 需要直接观测函数级验证摘要，而不是在冗长报错中猜测哪个字段已被消耗。

同时，`luna test` 历史上沿用了内部调试用的 S-expression 输出（`(test-results ...)` / `(test-inventory ...)`），既不利于人类在终端快速定位失败用例，又迫使自动化工具额外编写非标准 S-expr 解析器。统一升级测试输出与诊断协议势在必行。

### 1.2 核心设计原则

- **有界输出（Bounded Output）**：面向 Agent 的诊断、大纲、符号搜索、引用查询、宏展开与 IR dump 均支持显式预算上限（`--max-diagnostics`、`--max-items`、`--max-results`、`--max-lines`）。触发截断时必须显式返回截断标记（`truncated: true`）与计数（`truncated_count` 或 `total_*`），绝不静默丢弃信息，也避免数万行原始 IR 淹没上下文窗口。
- **严格的流分离（stdout / stderr Separation）**：`stdout` 只承载命令主结果或协议消息（结构化 JSON/JSONL、Flurry 大纲、测试报告、MCP NDJSON 帧）；运行期日志、内部跟踪、进度与非结构化错误提示统一输出至 `stderr`。任何情况下不得向 `stdout` 写入杂乱日志破坏机器解析。
- **单引擎服务三端（LSP + CLI + MCP）**：`luna lsp`、`luna query/outline/inspect/refactor` 与 `luna mcp` 共享同一套语义后端——即 `anar::WorkspaceAnalyzer` 实时索引与纯 FCU 编译器（`fcu_driver` / `fcu` / `fcu_elab` / `fcu_verify` / `.flimg`）。语义查询先读内存热状态与 FCU 产物，必要时优雅降级并明确标注结果来源（`fcu_elab` vs `hir_fallback`），杜绝“三套前端各自为政”。
- **零污染试探（Zero-Pollution Speculation）**：通过虚拟文件覆盖（`--overlay` / `--overlay-json`）与隔离临时求值（`luna eval`），允许 Agent 在不改动磁盘真实工作区的前提下验证候选补丁、查询修改后的类型或运行单步表达式求值。
- **确定性与可复现性**：所有结构化输出按稳定键排序（文件路径、源码位置、规范符号名），行列坐标统一为 **1-based**（与编译器诊断一致），并显式携带 `schema_version` 以便演进。

---

## 2. 统一输出与执行契约

### 2.1 全局输出控制选项

以下选项作为统一契约接入 `check`、`build`、`test`、`explain` 及各语义查询子命令（各命令按自身性质支持其中适用的子集）：

| 选项 | 取值与默认 | 行为契约 |
|---|---|---|
| `--format <fmt>` | `text` \| `json` \| `jsonl` \| `concise`（默认 `text`；`metadata` 保持默认 `json`；`outline`/`expand` 支持 `flurry` \| `json`） | 控制 `stdout` 主输出格式。选择 `json` 或 `jsonl` 时自动隐式禁用 ANSI 转义序列 |
| `--max-diagnostics <N>` | 正整数（不设则按命令默认上限或全量） | 限制输出的诊断条数；超出条目被裁剪并记录到 `truncated_count`（仍计入真实的 `error_count` / `warning_count`） |
| `--no-ansi` | 布尔开关 | 禁用所有 ANSI 颜色与终端样式。当环境变量 `NO_COLOR` 存在或目标流不是 TTY 时同样自动关闭着色 |
| `--quiet` | 布尔开关 | 抑制非错误提示与冗余进度，仅保留必要结果或错误摘要 |

### 2.2 错误码分区与阶段映射

沿用 `compiler/diagnostic/src/lib.rs` 中已确立的错误码基址，诊断格式化前缀由级别决定（`Error`/`Note`/`Help` 使用 `E`，`Warning` 使用 `W`，后接 4 位十进制编号，如 `E6012`、`W4001`）：

| 编号区间 | 常量基址 | `stage` 字段值 | 涵盖阶段 |
|---|---|---|---|
| `1000..=1999` | `LEX_BASE` | `"lex"` | 词法分析、字面量与运算符空白规则 |
| `2000..=2999` | `PARSE_BASE` | `"parse"` | 语法解析与结构恢复 |
| `3000..=3999` | `MACRO_BASE` | `"macro"` | 模板宏、构造宏与派生展开 |
| `4000..=4999` | `RESOLVE_BASE` | `"resolve"` | 包图、模块路径、导入/再导出、可见性与名称解析 |
| `5000..=5999` | `LOWERING_BASE` | `"lowering"` | AST 到 HIR 降级与语法去糖 |
| `6000..=6999` | `ELAB_BASE` | `"elab"` | FCU elaboration、类型/范式/PTC 求解、trait 两相与 comptime 求值 |
| `7000..=7999` | `VERIF_BASE` | `"verify"` | 初始化、移动、`Once`、部分移出、Drop、可达性与内存效果验证 |
| `8000..=8999` | `BACKEND_BASE` | `"backend"` | IIR 降码、单态化、FL3 符号、调试信息与 LLVM 代码生成 |
| 其他 / 无编号 | — | `"general"` | 通用驱动、CLI 或未归类阶段 |

### 2.3 结构化诊断 JSON Schema

`compiler/diagnostic` 提供纯数据结构 `StructuredDiagnostic`（不引入重型序列化依赖），由 `luna::agent::format` 经 `anar::json::JsonValue` 渲染为统一 JSON/JSONL/Concise/Text 格式。

**坐标系约定**：所有面向 CLI 与 MCP 的结构化位置均采用 **1-based `line` 与 `col`**，`byte_start` / `byte_end` 为文件内 UTF-8 字节半开区间偏移。与 `anar` 内部 0-based `LspPosition` 的转换在边界层集中完成。

单条诊断对象的规范形态如下：

```json
{
  "code": "E6012",
  "code_num": 6012,
  "stage": "elab",
  "severity": "error",
  "message": "mismatched error row: unhandled `AllocErr`",
  "file": "src/buf.fl",
  "span": {
    "file": "src/buf.fl",
    "line": 42,
    "col": 13,
    "end_line": 42,
    "end_col": 28,
    "byte_start": 1024,
    "byte_end": 1039
  },
  "labels": [
    {
      "span": {
        "file": "src/buf.fl",
        "line": 42,
        "col": 13,
        "end_line": 42,
        "end_col": 28,
        "byte_start": 1024,
        "byte_end": 1039
      },
      "message": "call may fail with `AllocErr` under custom allocator",
      "level": "error",
      "is_primary": true
    }
  ],
  "notes": [
    "allocator is not provably `std.mem.DefaultAllocator.default`"
  ],
  "helps": [
    "propagate `![AllocErr]` or use `std.mem.DecideAllocErr(allocator)` in the return type"
  ],
  "suggestions": [
    {
      "file": "src/buf.fl",
      "span": {
        "file": "src/buf.fl",
        "line": 40,
        "col": 30,
        "end_line": 40,
        "end_col": 34,
        "byte_start": 960,
        "byte_end": 964
      },
      "replacement": "!DecideAllocErr(allocator) void",
      "message": "add conditional allocator error row",
      "applicability": "maybe-incorrect"
    }
  ],
  "rendered": "error[E6012]: mismatched error row: unhandled `AllocErr`\n..."
}
```

字段约束：

- `code`：格式化代码串（如 `"E6012"`）或 `null`；`code_num`：对应无符号整数或 `null`。
- `stage`：第 2.2 节枚举值之一。
- `severity`：`"error"` \| `"warning"` \| `"note"` \| `"help"`。
- `file` 与 `span`：对应主诊断位置；当诊断无源码位置（如包级配置错误或 `DUMMY_SP`）时均为 `null`。
- `labels`、`notes`、`helps`、`suggestions`：始终为数组（无内容时为 `[]`），避免消费端反复判空。
- `suggestions[].applicability`：`"machine-applicable"` \| `"maybe-incorrect"` \| `"has-placeholders"` \| `"unspecified"`。
- `rendered`：可选的无 ANSI 纯文本回退串；对于尚未迁移到直接构造 `StructuredDiagnostic` 的遗留纯文本 FCU 诊断，由 `parse_rendered_fcu_diagnostic` 尽力解析 `severity`、`code`、`stage`、`message` 和 `file:line:col`，并保留完整 `rendered` 字段确保零信息丢失。

**顶层输出形态**：

- `--format json`（如 `luna check --format json`）：
  ```json
  {
    "schema_version": 1,
    "kind": "diagnostics",
    "command": "check",
    "ok": false,
    "error_count": 2,
    "warning_count": 1,
    "truncated_count": 0,
    "elapsed_ms": 18.4,
    "diagnostics": [ ... ]
  }
  ```
- `--format jsonl`：逐条输出 `{"kind":"diagnostic", ...}`，末尾输出一条 `{"kind":"summary","schema_version":1,"command":"check","ok":false,"error_count":2,"warning_count":1,"truncated_count":0,"elapsed_ms":18.4}`。
- `--format concise`：每条诊断压缩为单行 `file:line:col: severity[code]: message`（若有首条 `help` 可附带简短 ` (help: ...)`），末尾附一行统计 `check: 2 errors, 1 warning (0 truncated)`；无错误时仅输出 `ok (18.4ms)`。
- `--format text`：保留现有 Ariadne 源码片段高亮渲染（受 `--no-ansi` / `NO_COLOR` / TTY 控制），并遵循 `--max-diagnostics` 截断提示。

### 2.4 退出码契约

与 `compiler/luna/src/main.rs` 现行实现保持一致，明确三档退出码语义：

| 退出码 | 含义 | 适用场景 |
|---|---|---|
| `0` | 成功 | `check`/`build` 无错误、`test` 全部通过或 `--list` 成功、查询/大纲/展开/解释/重构成功、`lock --check` 无漂移、`mcp` 收到 `shutdown` 后正常退出 |
| `1` | 编译、验证、测试或执行失败 | 任意阶段编译错误、`luna test` 存在失败用例（`failed_tests > 0`）、`eval` 失败、目标符号不存在或 I/O 失败 |
| `2` | CLI 参数解析或用法错误 | 未知子命令或标志、缺少必需参数、互斥选项组合（对应 `main.rs` 中 `cli::parse` 返回 `Err` 时的 `ExitCode::from(2)`） |

特例说明：
- `luna run` 在编译失败时返回 `1`；编译成功并执行目标程序后，直接透传被执行程序的真实退出码。
- `luna test` 断言失败与编译失败均返回 `1`，**不复用 `2` 表示测试失败**，以免与 CLI 参数错误混淆。机器与 Agent 消费端通过 `--format json` 响应中的 `kind`（`"test_results"` 对应测试已运行但 `failed > 0`，`"diagnostics"` 对应编译阶段失败）、`ok`、`failed` 与 `error_count` 进行精确区分。

### 2.5 虚拟文件覆盖（Virtual File Overlays）

为支持 Agent 在不修改磁盘源码的前提下进行推测性类型检查、大纲预览、宏展开与语义查询，相关命令支持以下两个选项：

```sh
luna check . --format json --overlay src/math.fl=/tmp/candidate_math.fl
luna query type src/math.fl:14:9 --overlay src/math.fl=- < candidate.fl
luna check . --format json --overlay-json overlays.json
luna check . --format json --overlay-json - < batch_overlays.json
```

- `--overlay <target>=<source>`：可重复指定。将工程内的 `<target>` 路径在本次调用中替换为 `<source>` 文件的内容；当 `<source>` 为 `-` 时从 `stdin` 读取（单次 CLI 调用至多允许一个 `-` 输入源，否则返回退出码 `2`）。
- `--overlay-json <path|->`：读取 JSON 覆盖清单（`-` 表示从 `stdin` 读取），同时接受两种格式：
  - 对象映射：`{ "src/a.fl": "pub fn f() -> u32 { 1 }", "src/b.fl": "..." }`
  - 条目数组：`[ { "path": "src/a.fl", "content": "..." } ]`
- 合并与优先级：同一目标路径重复指定时，后出现的参数覆盖先出现的参数。
- 路径安全边界：相对目标路径按工作区根解析；若归一化路径越出工作区根目录（如包含 `..` 逃逸）或指向非法目标，立即报错拒绝。
- 实现机制与零污染保证：
  - **内存分析路径**（`anar::WorkspaceAnalyzer`）：直接经 `open_document` 将覆盖内容注入内存文档缓冲，并通过 `OverlayAnalyzerGuard` 在请求结束后恢复基线，不触碰磁盘。
  - **纯 FCU 编译路径**（`check`、`inspect`、`eval`、`dump` 等）：构建隔离的临时覆盖工作区，未覆盖文件通过硬链接或只读副本复用（不使用符号链接以确保包源码扫描与路径归一行为一致），覆盖目标以真实文件写入临时副本，编译与缓存索引仅读取该隔离视图，命令返回前自动清理临时目录。任何覆盖操作绝不修改真实工作区文件。

---

## 3. 新版 `luna test` 输出规范

### 3.1 淘汰旧版 S-expression 输出

旧实现（`fcu_driver::format_test_report`）输出形如 `(test-results (count 4) (failures 1) ...)` 和 `(test-inventory ...)` 的 S-expression。从本提案起全面替换为清晰、现代、人类与机器兼顾的四模式输出，由 `luna::agent::test_render` 统一渲染 `FcuTestReport`。

### 3.2 默认 `text` 模式

**运行测试（单包 / 单文件）**：

```text
running 4 tests (1 filtered out)
test math.add ... ok (0.4ms)
test math.sub ... ok (0.3ms)
test math.mul ... ok (0.5ms)
test math.div_zero ... FAILED (1.2ms)

failures:

---- math.div_zero ----
exit code: 1
stdout:
  probing divisor=0
stderr:
  assertion failed: expected error `DivByZero`

test result: FAILED. 3 passed; 1 failed; 1 filtered out; finished in 14.2ms
```

渲染规则：
- 首行显示 `running <total> test(s)`，仅当 `filtered_out > 0` 时追加 ` (<filtered_out> filtered out)`。
- 每个用例独占一行，展示状态（`ok` 或 `FAILED`）及耗时（保留 1 位小数毫秒，如 `(0.4ms)`）。
- 存在失败用例时，在主列表之后集中输出 `failures:` 块，按 `---- <case.name> ----` 分节：
  - 仅当 `exit_code` 非 `Some(0)` 时打印 `exit code: <code>`（被信号终止且无退出码时显示 `exit code: <signal/none>`）；
  - 仅当 `stdout` 非空时打印缩进后的 `stdout:` 段；
  - 仅当 `stderr` 非空时打印缩进后的 `stderr:` 段。
- 末行统一输出：`test result: ok|FAILED. <passed> passed; <failed> failed; <filtered_out> filtered out; finished in <total_ms>ms`。
- ANSI 着色仅在 `!no_ansi && NO_COLOR 未设置 && stdout.is_terminal()` 时启用：绿色 `ok`、红色 `FAILED`、暗色耗时。

**`--list` 测试发现清单（`text` 模式）**：

```text
Discovered 3 tests (1 filtered out):
  math.add
  math.sub
  math.mul
```

若发现 0 个用例：有过滤时输出 `No tests found (N filtered out).`，否则输出 `No tests found.`。

**`--workspace` 多包聚合（`text` 模式）**：

按依赖拓扑序逐包运行并展示包级状态行（含包名、版本、通过/失败/过滤计数与包内耗时），全部成员结束后输出统一工作区汇总：

```text
pkg core 0.1.0 ... ok (12 passed; 0 failed; 41.2ms)
pkg json 0.1.0 ... FAILED (8 passed; 1 failed; 28.7ms)
  ... (failed package details)

workspace test result: FAILED. 2 packages (1 passed, 1 failed); 20 passed; 1 failed; 0 filtered out; finished in 74.5ms
```

### 3.3 `concise` 模式

专为 Agent 节省 token 设计：跳过全部通过用例的逐行列表，仅输出失败用例详情（裁剪首尾空白后的 `stdout`/`stderr` 与退出码）和最终 `test result:` 汇总行。全部通过时整个输出仅 1 行：

```text
test result: ok. 4 passed; 0 failed; 1 filtered out; finished in 14.2ms
```

### 3.4 `json` 与 `jsonl` 模式

**`--format json`**（运行模式 `kind = "test_results"`；`--list` 模式 `kind = "test_inventory"`）：

```json
{
  "schema_version": 1,
  "kind": "test_results",
  "package": "demo",
  "ok": false,
  "total": 4,
  "passed": 3,
  "failed": 1,
  "filtered_out": 1,
  "duration_ms": 14.2,
  "cases": [
    {
      "name": "math.add",
      "status": "ok",
      "passed": true,
      "exit_code": 0,
      "duration_ms": 0.4,
      "stdout": "",
      "stderr": ""
    },
    {
      "name": "math.div_zero",
      "status": "failed",
      "passed": false,
      "exit_code": 1,
      "duration_ms": 1.2,
      "stdout": "probing divisor=0\n",
      "stderr": "assertion failed: expected error `DivByZero`\n"
    }
  ]
}
```

当处于 `--workspace` 模式时，顶层 `kind` 为 `"workspace_test_results"`（或 `"workspace_test_inventory"`），包含聚合统计与 `packages: [ ... ]` 数组，每个元素结构与单包报告一致。

**`--format jsonl`**（流式事件，每行一个独立 JSON 对象）：

```json
{"kind":"suite_start","schema_version":1,"package":"demo","total":4,"filtered_out":1}
{"kind":"case","name":"math.add","status":"ok","passed":true,"exit_code":0,"duration_ms":0.4,"stdout":"","stderr":""}
{"kind":"case","name":"math.div_zero","status":"failed","passed":false,"exit_code":1,"duration_ms":1.2,"stdout":"probing divisor=0\n","stderr":"assertion failed: expected error `DivByZero`\n"}
{"kind":"suite_end","package":"demo","ok":false,"total":4,"passed":3,"failed":1,"filtered_out":1,"duration_ms":14.2}
```

---

## 4. 语义查询、API 大纲、深度检视与宏展开 CLI

本节所有子命令共享 `--overlay` / `--overlay-json`、`--sysroot`、`--cache-dir` 等前端选项，并以相同的底层函数同时服务于 CLI 与第 6 节的 MCP 工具。

### 4.1 `luna outline` — 去实现体的 API 大纲

```sh
luna outline <path|pkg|module> [--format flurry|json] [--private] [--max-items <N>] [--no-expand]
```

- **用途**：让 Agent 在极小 token 开销下通览单文件、模块或整个包（包括 sysroot 内置包）的完整公开接口，而无需读取数千行函数体实现。
- **提取范围**：
  - 默认先运行 `macro_expander::expand_source_file`（可通过 `--no-expand` 关闭），确保派生与宏生成的声明可见；
  - 提取 `module`、`struct`（含字段可见性与类型）、`enum`（含变体与载荷）、`union`、`newtype`、`typealias`、`trait`（含方法、关联类型/常量、`^attrs.comptime_phase` 两相标记与 `where`/`requires` 约束）、`impl` 与 `comptime impl`（目标类型、trait 与方法签名）、`fn` / `comptime fn` / `pure comptime fn`（完整参数、默认值、子句约束、返回类型、错误行与效应行）、`const`、`static`、`effect`、`error`、文档注释与 `^attrs.*` 属性；
  - **严格剥离函数体与表达式体**（在 `flurry` 渲染中用 `{ ... }` 或 `;` 占位）。
- **可见性与裁剪**：默认仅包含公开（`pub`）项及包根导出项，传 `--private` 包含包内与 `private` 项。按文件与源码位置稳定排序；超过 `--max-items` 时截断并在 JSON 中返回 `truncated: true` 与 `total_items`（`flurry` 文本末尾输出注释 `// ... truncated: showing M of N items`）。

### 4.2 `luna query` — 五类语义查询

统一语法：`luna query <subcommand> [args...] [--format text|json] [--overlay ...]`。

#### (1) `luna query symbol <pattern> [<path>] [--max-results <N>]`
跨工作区与 sysroot 搜索声明符号（支持子串与前缀匹配，复用 `WorkspaceAnalyzer` 与包符号索引）。
- JSON 返回：`{ schema_version, kind: "query_symbol", pattern, total, truncated, results: [{ name, qualified_name, kind, file, range, signature, visibility, package }] }`。

#### (2) `luna query def <file>:<line>:<col>`
查询指定 1-based 光标位置标识符或路径引用的定义点（含跨包与 sysroot 跳转）。
- JSON 返回：`{ schema_version, kind: "query_def", query: { file, line, col }, found, definitions: [{ symbol, qualified_name, kind, file, range, signature, doc }] }`。

#### (3) `luna query refs <target> [--max-results <N>]`
查找目标符号在工作区内的全部引用点。`<target>` 同时接受 `<file>:<line>:<col>` 位置或点分限定符号名（如 `std.mem.Allocator`）。
- JSON 返回：`{ schema_version, kind: "query_refs", target, total, truncated, references: [{ file, range, line_text, is_definition }] }`。

#### (4) `luna query impls <target> [<path>] [--why-not <Trait>]`
查询某个类型或 trait 的实现关系，专门应对 Flurry 的两相 trait 与约束系统：
- 当 `<target>` 为类型时，分别列出：
  - `inherent_impls`：固有 `impl` 及方法签名；
  - `runtime_trait_impls`：运行时 `impl Trait for Type`；
  - `comptime_trait_impls`：编译期 `comptime impl Trait for Type` 与 `pure comptime trait` 实现。
- 当 `<target>` 为 trait 时，反查所有实现该 trait 的类型及 phase。
- **`--why-not <Trait>` 诊断模式**：当目标类型未实现指定 `<Trait>` 时，对比 trait 定义中的必需方法、关联项、comptime phase 成员与 `where`/`requires` 约束（包括 `Once`/`Copy`、错误行或 allocator 约束），返回结构化原因：
  ```json
  {
    "satisfied": false,
    "trait": "std.fmt.Display",
    "target": "demo.Point",
    "missing_methods": ["fmt"],
    "missing_associated_items": [],
    "unmet_constraints": ["requires T :- Copy"],
    "phase_mismatch": null,
    "candidate_impls_checked": 2
  }
  ```

#### (5) `luna query type <file>:<line>:<col>`
查询任意表达式、绑定、参数或调用点的完整静态类型与 Flurry 语义上下文：
- 优先对所属包执行 FCU elaboration，从 `Fcu` 读取精确语义；若当前文件存在语法或未完成错误导致 FCU elaboration 无法完成，则自动降级至 `anar` 的 HIR / 局部类型推断，并通过 `source` 字段明确标识可信度。
- JSON 返回核心字段：
  ```json
  {
    "schema_version": 1,
    "kind": "query_type",
    "source": "fcu_elab",
    "location": { "file": "src/main.fl", "line": 18, "col": 9 },
    "symbol": "buf.push",
    "type": "fn(u8) -> ![] void",
    "phase": "runtime",
    "error_row": [],
    "effect_row": [],
    "implicit_args": [
      { "name": "allocator", "type": "lift *SystemAllocator", "value": "std.mem.DefaultAllocator.default" }
    ],
    "dispatch_target": "std.collections.Vec.push",
    "doc": "..."
  }
  ```
  - `source`：`"fcu_elab"` \| `"hir_fallback"`。
  - `phase`：`"runtime"` \| `"comptime"` \| `"pure_comptime"` \| `"unknown"`。
  - `error_row` / `effect_row`：解析后的错误标签集合与效应标签序列（如默认 allocator 下 `DecideAllocErr` 归约后为空列表 `[]`，自定义 allocator 下为 `["std.mem.AllocErr"]`）。
  - `implicit_args`：隐式传入参数、direct-passing 效应值或运行时依赖（如 allocator）的解析结果。
  - `dispatch_target`：方法调用解析到的具体固有方法、trait impl 或动态接口槽位。

### 4.3 `luna inspect` — FCU 声明与验证摘要检视

#### `luna inspect item <qualified_path> [<path>] [--format text|json]`
直接查询纯 FCU elaboration 产出的声明元数据（`DenseDeclTable` / `SemanticPool` / `ColdMetaStore`）：
- 返回该 `DeclId` 的规范路径、声明种类（`DeclKind`）、标志位与阶段（`DeclFlags` / `ImplPhase`）、属性位与原始属性列表、完整归一化签名、解析后的错误/效应行、所属包与定义位置、以及直接引用的依赖声明列表。

#### `luna inspect verify <qualified_path> [<path>] [--format text|json]`
直接暴露纯 FCU 资源验证层（`fcu_verify` 与 96B Pod `FnVerificationSummary`）对目标函数的判定结果，使 Agent 能够理解为何触发 `E7xxx` 错误或确认资源契约：
- JSON 核心字段：
  - `item`：目标函数限定路径；
  - `status`：`"verified"` \| `"failed"` \| `"skipped"`；
  - `safety_level`：`safe` \| `unsafe` \| `verified`；
  - `purity_tier`：纯度层级（`PurityTier`）；
  - `memory_effects`：推导/声明的内存效果集合（`MemoryEffect`）；
  - `verify_flags`：初始化/移动/`Once`/Drop/可达性相关标记；
  - `continuation_layout` / `stack_bound`：效应 continuation 栈布局与上界信息；
  - `findings`：按变量/路径列出的初始化、部分移出、移动、Drop 清理计划与可达性检查条目；
  - `diagnostics`：仅属于该函数的结构化 `E7xxx` 诊断列表。

### 4.4 `luna expand` — 宏与属性展开检视

```sh
luna expand <path> [--item <qualified_path>] [--line <n>] [--format flurry|json]
```

- 调用 `macro_expander::expand_source_file` 展开模板宏、构造宏与派生属性；
- 支持 `--item <path>` 按生成项名称过滤，或 `--line <n>` 按源文件中触发宏调用的 1-based 行号过滤；
- `--format flurry` 输出可读的展开后 Flurry 源码并附带来源注释；`--format json` 返回展开前位置、宏名/展开角色（provenance）、展开后代码与展开期间的 `E3xxx` 诊断。

### 4.5 `luna dump` — 纯 FCU 精准切片导出

```sh
luna dump [<input.fl|dir>] [--emit ast|hir|iir|llvm|asm] [--item <qualified_path>] [--with-deps] [--max-lines <N>]
```

- 在纯 FCU 架构下，`--emit` 仅接受 `ast`、`hir`、`iir`、`llvm`、`asm`（旧 `--emit nir` 已彻底退役）。
- **`--item <qualified_path>`**：按限定声明路径精准切片。对 `ast`/`hir`/`iir` 按顶层项/函数块头过滤；对 `llvm`/`asm` 结合 Proposal 0009 的 `fcu_iir::fl3::decode` 反解符号路径，精准提取对应函数及其声明（无需用户手工拼写带哈希的 `_FL3...` 链接名）。
- **`--with-deps`**：连同该项直接依赖的合成辅助入口（Drop glue、提升的闭包、效应处理器辅助项及直接调用的同包函数）一并导出。
- **`--max-lines <N>`**：限制输出最大行数；超出时在末尾附加清晰的截断提示（含总行数与被省略行数）。

### 4.6 `luna explain` — 内置错误码百科

```sh
luna explain <code_or_num> [--format text|json]
luna explain --list [--stage <lex|parse|macro|resolve|lowering|elab|verify|backend>] [--format text|json]
```

- 接受不区分大小写的错误码格式：`E6001`、`6001`、`W4001`、`e7002` 等。
- 词条直接对应编译器真实错误码（`E1xxx`–`E8xxx`）与高频 Flurry 语言特有规则（点分路径、无 `Option`/`Result`、错误行与 `DecideAllocErr`、comptime 值引用无指针、`Once` 仿射移动与部分移出、运行时依赖 allocator 参数、范式头不展开）。
- 每条百科在 `json` 模式下包含：`code`、`stage`、`title`、`summary`、`flurry_rule`、`bad_example`、`good_example`、`related_codes`；`text` 模式渲染为紧凑清晰的终端说明文档。

---

## 5. 临时求值与确定性重构

### 5.1 `luna eval` — 无痕临时表达式求值与布局探针

```sh
luna eval <expr> [--pkg <path>] [--comptime|--runtime] [--layout] [--format text|json] [--overlay ...]
```

- **问题背景**：Agent 在编写泛型、comptime 计算、错误行归约（如 `DecideAllocErr`）或底层内存布局代码时，常需要验证某个类型或表达式的真实求值结果，此前只能手动改代码再跑测试。
- **执行模式**：
  - `--comptime`（默认）：在隔离的临时覆盖模块中合成 `comptime fn __luna_eval()`（引入 `--pkg` 指定包及默认 prelude 上下文），调用纯 FCU `invoke_comptime_entry_fcu` 求值，不触碰工作区真实文件。
  - `--layout`：在 comptime / 目标布局上下文中对 `<expr>` 指定的类型表达式求值并回报目标布局（`size`、`align`、与目标 triple），支持 `--build-target` / `--target-cpu` 覆写。
  - `--runtime`：合成最小原生入口函数，经纯 FCU 后端编译并在临时目录执行，捕获结果与 `stdout`/`stderr`。
- **JSON 响应**：
  ```json
  {
    "schema_version": 1,
    "kind": "eval",
    "ok": true,
    "mode": "comptime",
    "expr": "std.mem.is_default_allocator(std.mem.DefaultAllocator.default)",
    "value": "true",
    "type": "bool",
    "diagnostics": [],
    "duration_ms": 11.6
  }
  ```

### 5.2 `luna refactor rename` — 确定性跨文件语义重命名

```sh
luna refactor rename <file>:<line>:<col> <new_name> [--dry-run] [--format text|json]
```

- 复用 `anar::WorkspaceAnalyzer` 的完整语义符号表与引用解析，只修改绑定到同一声明身份的标识符，不误伤不同作用域同名符号、字符串字面量或注释。
- 输入 `<file>:<line>:<col>` 为 1-based，内部转换为 0-based `LspPosition` 执行重命名计算。
- 执行前校验 `<new_name>` 是合法 Flurry 标识符且不与关键字冲突。
- `--dry-run` 仅计算并输出编辑集合，不写磁盘；未传 `--dry-run` 时按文件逐一应用并原子落盘。
- **JSON 响应**：
  ```json
  {
    "schema_version": 1,
    "kind": "refactor_rename",
    "ok": true,
    "old_name": "compute_hash",
    "new_name": "hash_bytes",
    "dry_run": true,
    "files_changed": 2,
    "total_edits": 5,
    "edits": [
      {
        "file": "src/hash.fl",
        "range": { "line": 12, "col": 8, "end_line": 12, "end_col": 20 },
        "old_text": "compute_hash",
        "new_text": "hash_bytes"
      }
    ]
  }
  ```

---

## 6. 原生 MCP 服务端（`luna mcp`）

### 6.1 启动方式与传输帧协议

```sh
luna mcp [--workspace <dir>] [--sysroot <dir>] [--cache-dir <dir>]
```

- **传输层**：基于 `stdin` / `stdout` 的 **换行分隔 JSON-RPC 2.0（NDJSON）**——每条 JSON-RPC 消息独占一行，以 `\n` 结尾（严格遵循 MCP stdio 传输规范，不发送 LSP 的 `Content-Length:` 头部；服务端读取侧可跳过空行，并可选兼容意外带 `Content-Length` 头的客户端，但写出侧一律严格输出单行 NDJSON）。
- **静默 `stdout` 约束**：服务端生命周期内，任何编译器诊断、缓存日志或内部错误绝不写入 `stdout`，一律输出至 `stderr`。
- **协议版本协商**：支持 `"2024-11-05"` 与 `"2025-03-26"`。收到 `initialize` 时，若客户端请求的 `protocolVersion` 在支持集合内则原样回显，否则回落到 `"2024-11-05"`。

### 6.2 JSON-RPC 2.0 生命周期方法

| 方法 | 类型 | 响应与行为 |
|---|---|---|
| `initialize` | Request | 返回 `{ protocolVersion, capabilities: { tools: { listChanged: false } }, serverInfo: { name: "luna", version: <CARGO_PKG_VERSION> } }` |
| `notifications/initialized` | Notification | 标记客户端就绪，**不返回任何响应** |
| `ping` | Request | 返回 `{}` |
| `tools/list` | Request | 返回全部 16 个工具的 `name`、`description` 与标准 JSON Schema `inputSchema` |
| `tools/call` | Request | 在 `McpSession` 中执行工具，返回 `{ content: [{ type: "text", text: <json_string> }], structuredContent: <json_value>, isError: <bool> }` |
| `shutdown` | Request | 返回 `{}` 并退出主循环（进程退出码 `0`） |
| 未知通知 | Notification | 静默忽略 |
| 未知方法 | Request | 返回 JSON-RPC 错误 `-32601`（`Method not found`） |
| 非法 JSON / 参数 | Request | 分别返回 `-32700`（`Parse error`）或 `-32602`（`Invalid params`） |

`tools/call` 同时填充 `content[0].text`（序列化后的 JSON 字符串）与 `structuredContent`（同等 JSON 对象），确保同时兼容仅读取文本块的 MCP 客户端与支持结构化结果的新版客户端。工具自身的语义/检查失败（如编译错误或测试失败）通过正常 JSON-RPC 结果配合 `isError: true`（或响应内 `ok: false`）返回，不滥用 JSON-RPC 传输层异常。

### 6.3 工具目录与输入 Schema

全部 16 个内置工具与 CLI 子命令一一对应，共享 `crate::agent::*` 实现：

| # | 工具名 | 对应 CLI | 参数 Schema（`*` 为必填） | 返回摘要 |
|---|---|---|---|---|
| 1 | `flurry_check` | `luna check` | `path?: string`, `overlays?: object\|array`, `max_diagnostics?: int` | 结构化诊断信封（`ok`, `error_count`, `diagnostics`） |
| 2 | `flurry_test` | `luna test` | `path?: string`, `filter?: string`, `list_only?: bool`, `workspace?: bool`, `member?: string` | 新版测试结果/清单 JSON（含各用例状态与失败输出） |
| 3 | `flurry_outline` | `luna outline` | `path*: string`, `format?: "flurry"\|"json"`, `include_private?: bool`, `max_items?: int`, `overlays?: object\|array` | 剥离函数体的 API 大纲及截断计数 |
| 4 | `flurry_query_symbol` | `luna query symbol` | `pattern*: string`, `path?: string`, `max_results?: int` | 匹配的工作区与 sysroot 符号列表 |
| 5 | `flurry_query_def` | `luna query def` | `file*: string`, `line*: int`, `col*: int`, `overlays?: object\|array` | 1-based 位置对应的定义位置、签名与文档 |
| 6 | `flurry_query_refs` | `luna query refs` | `target?: string`, `file?: string`, `line?: int`, `col?: int`, `max_results?: int`, `overlays?: object\|array` | 全工作区引用列表（支持符号名或 `file`+`line`+`col`） |
| 7 | `flurry_query_impls` | `luna query impls` | `target*: string`, `path?: string`, `why_not?: string`, `overlays?: object\|array` | 固有 impl、runtime/comptime trait impl 及 `--why-not` 原因 |
| 8 | `flurry_query_type` | `luna query type` | `file*: string`, `line*: int`, `col*: int`, `overlays?: object\|array` | 类型、阶段、错误/效应行、隐式参数、分派目标与 `source` |
| 9 | `flurry_inspect_item` | `luna inspect item` | `item*: string`, `path?: string`, `overlays?: object\|array` | FCU 声明元数据、归一化签名、属性与依赖项 |
| 10 | `flurry_inspect_verify` | `luna inspect verify` | `item*: string`, `path?: string`, `overlays?: object\|array` | `FnVerificationSummary`、初始化/移动/`Once`/Drop 摘要 |
| 11 | `flurry_expand` | `luna expand` | `path*: string`, `item?: string`, `line?: int`, `format?: "flurry"\|"json"`, `overlays?: object\|array` | 宏/派生展开结果与 provenance |
| 12 | `flurry_dump` | `luna dump` | `path?: string`, `emit?: "ast"\|"hir"\|"iir"\|"llvm"\|"asm"`, `item?: string`, `max_lines?: int` | 按项切片且有界截断的 IR / LLVM / 汇编文本 |
| 13 | `flurry_eval` | `luna eval` | `expr*: string`, `pkg?: string`, `mode?: "comptime"\|"runtime"`, `layout?: bool`, `overlays?: object\|array` | 无痕临时求值结果或类型目标布局 |
| 14 | `flurry_explain` | `luna explain` | `code?: string`, `list?: bool`, `stage?: string` | 错误码百科词条或阶段目录 |
| 15 | `flurry_refactor_rename` | `luna refactor rename` | `file*: string`, `line*: int`, `col*: int`, `new_name*: string`, `dry_run?: bool` | 语义重命名编辑清单（默认建议先 `dry_run: true`） |
| 16 | `flurry_metadata` | `luna metadata` | `path?: string` | 解析后的包图、目标与 umbrella 工作区元数据 |

### 6.4 共享内存缓存与 `.flimg` 协同架构

```text
                    ┌──────────────────┐     ┌──────────────────┐
                    │  CLI Subcommands │     │  luna lsp (LSP)  │
                    │  (one-shot)      │     │  (long-lived)    │
                    └────────┬─────────┘     └────────┬─────────┘
                             │                        │
                             ▼                        ▼
┌──────────────────┐   ┌──────────────────────────────────────────┐
│  luna mcp        │──▶│     luna::agent::*  (Unified Service)    │
│  (McpSession)    │   └──────────────┬───────────────┬───────────┘
└────────┬─────────┘                  │               │
         │ 持久持有热会话               ▼               ▼
         │              ┌─────────────────────┐ ┌─────────────────────────┐
         └─────────────▶│ anar::Workspace-    │ │ Pure FCU Driver         │
                        │ Analyzer (in-mem)   │ │ (Fcu / Elab / Verify)   │
                        └──────────┬──────────┘ └───────────┬─────────────┘
                                   │                        │
                                   └───────────┬────────────┘
                                               ▼
                                ┌──────────────────────────────┐
                                │ Disk Cache: .flimg (FLIM v1) │
                                │ & Incremental CGU Artifacts  │
                                └──────────────────────────────┘
```

- **热会话状态（`McpSession`）**：常驻持有 `anar::WorkspaceAnalyzer`、`workspace_root`、`sysroot` 与 `cache_dir`。会话首次请求完成 sysroot（`builtin`、`meta`、`build`、`attrs`、`verification`、`std`）与工作区包图的加载后，后续重复调用 `flurry_outline`、`flurry_query_*`、`flurry_refactor_rename` 直接命中内存符号索引与增量文档缓冲。
- **磁盘镜像协同**：需要完整 FCU elaboration / verification / codegen 的工具（`flurry_check`、`flurry_inspect_*`、`flurry_test`、`flurry_eval`、`flurry_dump`）直接复用 `cache_dir` 中的零拷贝 `mmap` `.flimg` 包镜像与增量 CGU/共享库缓存，未改动的上游包与 sysroot 零重编译。
- **请求级覆盖隔离**：MCP 工具收到 `overlays` 参数时，在 `WorkspaceAnalyzer` 中采用事务式临时覆盖——调用前保存受影响文档原状态，调用结束后立即恢复或关闭临时缓冲，确保一次试探性 `flurry_check(overlays)` 不会污染后续无覆盖请求。
- **可测试接口**：`McpServer` 同时提供 `run_stdio()` 与泛型 `run<R: BufRead, W: Write>(&mut self, reader: &mut R, writer: &mut W)`，便于在单元测试与集成测试中直接驱动完整 JSON-RPC 生命周期与工具调用。

---

## 7. 分阶段实施路线与兼容性说明

### 7.1 分阶段实施路线

1. **阶段 1 — 结构化诊断、新版测试输出与错误百科**
   - 在 `compiler/diagnostic/src/structured.rs` 新增 `StructuredDiagnostic` / `StructuredSpan` / `StructuredLabel` / `StructuredSuggestion` 与 `DiagnosticContext::structured_diagnostics()`，保持全部既有诊断 API 向后兼容。
   - 在 `compiler/luna/src/agent/{format.rs, test_render.rs, explain.rs}` 实现统一 `OutputFormat`（`text|json|jsonl|concise`）、新版 `luna test` 渲染与 `luna explain` 百科。
   - 将全局 `--format`、`--max-diagnostics`、`--no-ansi`、`--quiet` 接入 `cli` 与 `main.rs`，并全面切换 `luna test` 输出。
2. **阶段 2 — 虚拟文件覆盖、API 大纲与语义查询**
   - 实现 `compiler/luna/src/agent/{overlay.rs, outline.rs, query.rs}`，提供 `--overlay` / `--overlay-json`、`luna outline` 与 `luna query symbol|def|refs|impls|type`。
   - 接入 `anar::WorkspaceAnalyzer` 并在 `fcu_driver` 暴露只读 FCU elaboration 快照接口（`prepare_fcu_inspect_snapshot` / `FcuInspectSnapshot`），支撑精确的两相 trait 查询、`--why-not` 诊断与 `source: "fcu_elab" | "hir_fallback"` 降级机制。
3. **阶段 3 — 深度检视、宏展开、精准 Dump、临时求值与语义重构**
   - 实现 `compiler/luna/src/agent/inspect.rs`，接入 `luna inspect item|verify`、`luna expand`、`luna dump --item|--with-deps|--max-lines`、`luna eval` 与 `luna refactor rename`。
   - 结合 Proposal 0009 的 FL3 反解能力完成 LLVM IR / 汇编的函数级精准切片。
4. **阶段 4 — 原生 `luna mcp` 服务端与常驻缓存**
   - 实现 `compiler/luna/src/mcp/{mod.rs, protocol.rs, tools.rs}`，完成 stdio NDJSON JSON-RPC 2.0 帧处理、协议版本协商、全部 16 个工具注册与 `McpSession` 热缓存。
   - 补充端到端 CLI 与 MCP 协议集成测试（覆盖真实 sysroot、多包工作区、overlay 隔离与错误路径）。

### 7.2 兼容性与退役说明

- **BREAKING CHANGE（`luna test` 输出格式）**：正式移除旧版 S-expression 输出 `(test-results ...)` 与 `(test-inventory ...)`。依赖旧文本格式的外部脚本与测试夹具应迁移至 `luna test --format json`（或 `jsonl`），读取稳定的结构化字段，不再对终端人类文本做脆弱正则解析。
- **纯 FCU 边界**：本提案不恢复也不兼容已随旧 NIR 管线退役的 `--emit nir`、`--packages-stream-v1`、旧 `interpret` 与旧 `analyze` 子命令；对应使用场景分别由 `luna dump --emit iir|llvm|asm`、`luna eval --runtime`、`luna inspect verify` 与 `luna mcp` 承担。
- **既有命令兼容**：`luna check`、`build`、`run`、`fmt`、`lsp`、`demangle`、`symbolize`、`init`、`new`、`add`、`tree`、`lock`、`metadata`、`clean` 在未传入新增选项时保持原有默认行为与退出码约定；所有新增 JSON 输出均带 `schema_version: 1`，后续新增字段遵循向后兼容扩展原则。
