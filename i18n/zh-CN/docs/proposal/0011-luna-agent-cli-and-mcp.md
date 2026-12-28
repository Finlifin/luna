# Proposal 0011 — Luna Agent 友好 CLI、语义查询、测试输出与原生 MCP 服务端

**语言：** [English](../../../../docs/proposal/0011-luna-agent-cli-and-mcp.md) · 简体中文

2026-12-13 · 分阶段实现 · 面向纯 FCU 架构的 `luna` 单二进制工具链，配套 [FL3 链接名](0009-symbol-mangling.md) 与 [原生调试符号](0010-debug-information.md)。

**当前范围**　本提案定义 `luna` 作为人类开发者与 AI Coding Agent 共用工具链的统一输出契约、结构化诊断格式、新版 `luna test` 渲染规范、虚拟文件覆盖、语义查询与检视子命令（`outline`、`query`、`inspect`、`expand`、`dump` 切片、`explain`、`eval`、`refactor`），以及原生 stdio MCP 服务端（`luna mcp`）。全部能力建立在现有纯 FCU 编译管线（`Fcu`、`SemanticPool`、`DenseDeclTable`、`FnVerificationSummary`、零拷贝 `.flimg` 镜像、`fcu_iir`；参见 [FCU 架构总览](../compilation/fcu-architecture/00-overview-and-roadmap.md)）与 `anar::WorkspaceAnalyzer` 之上，不引入平行前端，也不恢复已退役的旧 NIR 管线。

---

## 1. 动机与设计原则

### 1.1 为什么 Flurry 特别需要语义级 Agent 工具链

与 C、Rust 或 Python 不同，Flurry 是一门设计高度统一的新系统级语言，**不在主流大语言模型的预训练语料中**。传统编译器 CLI 面向人工在终端阅读文本片段与错误堆栈而设计；当 AI Coding Agent 在缺乏先验语料的前提下编写、修改、重构和调试 Flurry 代码时，如果工具链只提供面向人类终端的非结构化文本输出，Agent 会反复撞上五类结构性盲区：

1. **语言惯例与语法边界**
   Flurry 没有 `Option` / `Result` 枚举，而是提供语言原生的可选类型 `?T`（字面量 `null`、传播与解构后缀 `?`）与错误结果 `!E T` / `![E1, E2] T`（错误枚举使用 `enum ...Err` 声明，错误变体采用 `PascalCase`，普通枚举变体采用 `snake_case`，通过 `error` 构造与 `expr! { ... }` 消除；参见 [错误处理](../algebraic-effect-and-delimited-continuation/error-handling.md) 与 [可选类型](../type/qualified-types/optional-type.md)）；路径统一使用点分隔（`std.mem.Allocator`）而非 `::`；泛型与约束写在 `where` 子句而非尖括号中；行注释为 `--` 而非 `//`。靠其他语言经验盲猜极易在词法、解析与名称解析阶段触发大量无谓试错：

   ```flurry
   -- 符合 Flurry 规范的写法：点分路径、enum *Err、where 子句、原生 !E T 与 expr! { ... }
   use std.mem.AllocErr;

   pub enum ParseErr {
       UnexpectedEof,
       InvalidDigit,
   }

   pub fn parse_u8(src: str) -> ![ParseErr] u8 {
       if src.len() == 0 {
           return error ParseErr.UnexpectedEof;
       }
       0u8
   }

   pub fn parse_or_zero(src: str) -> u8 {
       parse_u8(src)! {
           ParseErr.UnexpectedEof => 0u8,
           ParseErr.InvalidDigit => 0u8,
       }
   }
   ```

2. **两相编译（Comptime / Runtime）语义**
   同一类型可同时存在 runtime trait 与 `pure comptime trait`（如 `Eq`、`Hash`、`OptionalOps`），comptime 上下文优先选择后者而不引入 `comptime_` 前缀；协议 trait（如模式视图、变参收集器）采用单 trait `^attrs.comptime_phase` 两相策略，分别由 `impl` 与 `comptime impl` 兑现 runtime phase 与 comptime phase（参见 [Trait 的编译期阶段](../comptime/the-comptime-phases-of-traits.md)）；comptime 中不存在指针，comptime 方法的 `self` 使用值引用语义。纯文本 grep 或正则检索无法分辨某个方法在当前调用点处于哪个编译阶段、绑定到哪一份 `impl`：

   ```flurry
   -- 协议 trait 单 trait 两相声明与分立实现（comptime 中无指针，self 为值引用）
   pub trait Collector where Item {
       fn push(*self, item: Item) -> void;

       ^attrs.comptime_phase
       comptime fn push(self, item: Item) -> void;
   }
   ```

3. **运行时依赖类型与 Allocator 范式**
   Flurry 的分配型容器与操作通过可选默认类型参数与 `quote` 运行时依赖参数携带 allocator（如 `where .A: Type = std.mem.DefaultAllocator, requires A :- std.mem.Allocator, quote .allocator: lift *A = std.mem.DefaultAllocator.default`；参见 [运行时依赖类型](../type/runtime-dependent-type.md)）。当 `Id<allocator> == Id<std.mem.DefaultAllocator.default>` 时，`std.mem.DecideAllocErr(allocator)` 归约为空错误行 `[]`（默认全局分配器零 `AllocErr`），而自定义分配器保留 `![AllocErr]` 并生成独立环境交付计划。同一 API 的实际返回错误行与隐式环境参数会随调用点实参身份变化，必须由编译器直接回答推导结果，而不是靠人工静态对照源码猜测：

   ```flurry
   -- 同一分配函数在不同 allocator 身份下归约出不同的返回错误行
   pub fn reserve_bytes(
       len: usize,
       quote .allocator: lift *A = std.mem.DefaultAllocator.default,
   ) -> !std.mem.DecideAllocErr(allocator) void
   where
       .A: Type = std.mem.DefaultAllocator,
       requires A :- std.mem.Allocator,
   {
       let _ = len;
   }

   -- 调用点 A：默认分配器，返回类型为 ![] void（即 void），无需处理 AllocErr
   -- 调用点 B：自定义分配器 .allocator = arena.ref，返回类型为 ![AllocErr] void
   ```

4. **错误行与代数效应行**
   错误行按标签身份去重合并（集合语义），效应行保留 scoped labels 的重复次序与 handler 路由（有序行语义；参见 [行类型](../type/rows.md) 与 [直接传递效应](../algebraic-effect-and-delimited-continuation/direct-passing.md)）。调用点实际未处理的错误标签、剩余效应标签序列，以及 direct-passing 效应的隐式供应来源，往往跨越多个模块与嵌套 `expr# { ... }` 处理器，无法从单文件字面推导：

   ```flurry
   pub effect emit(byte: u8) -> void;

   pub fn write_pair(a: u8, b: u8) -> #emit void {
       emit(a)#;
       emit(b)#;
   }

   pub fn count_emitted() -> u32 {
       var total: u32 = 0u32;
       write_pair(1u8, 2u8)# {
           emit(_) => {
               total = total + 1u32;
               resume;
           }
       };
       total
   }
   ```

5. **仿射资源 `Once` 与静态验证**
   Flurry 默认按值移动（`Once`），不隐式调用 `Clone`。字段级部分移出、条件分支中的重新初始化、失败路径清理顺序、Drop 责任转移、指针内存视图与可达性均由 FCU 资源验证器判定（参见 [资源管理](../resource-management/index.md)）。当触发 `E7xxx` 验证诊断时，Agent 需要直接观测函数级验证摘要（`FnVerificationSummary`）与每个变量/路径的初始化、移动及 Drop 计划，而不是在冗长文本中猜测究竟哪个字段已被消耗或哪条路径发生局部指针逃逸。

下表总结五类盲区与本提案所提供工具的直接对应关系：

| 结构性盲区 | 文本检索失效原因 | 对应的语义 CLI 子命令 | 对应的 MCP 工具 |
|---|---|---|---|
| 语言惯例与语法边界 | 报错编号缺乏 Flurry 规则对照与正反例 | `luna explain`、`luna check --format json` | `flurry_explain`、`flurry_check` |
| 两相编译（Comptime / Runtime） | 无法区分 `impl`、`comptime impl` 与阶段分派 | `luna query impls`、`luna query type`、`luna outline` | `flurry_query_impls`、`flurry_query_type`、`flurry_outline` |
| 运行时依赖类型与 Allocator | `DecideAllocErr` 与隐式 `allocator` 随调用点实参变化 | `luna query type`、`luna eval`、`luna inspect item` | `flurry_query_type`、`flurry_eval`、`flurry_inspect_item` |
| 错误行与代数效应行 | 跨模块行合并、处理器消除与隐式供应不可见 | `luna query type`、`luna inspect item`、`luna check` | `flurry_query_type`、`flurry_inspect_item`、`flurry_check` |
| 仿射资源 `Once` 与静态验证 | 部分移出、Drop 责任与视图可达性无法肉眼追踪 | `luna inspect verify`、`luna dump --item` | `flurry_inspect_verify`、`flurry_dump` |

同时，`luna test` 历史上沿用了内部调试用的 S-expression 输出（`(test-results ...)` / `(test-inventory ...)`），既不利于人类开发者在终端快速定位失败用例、查看 `stdout`/`stderr` 与耗时，又迫使 CI 脚本和 Agent 工具额外编写非标准 S-expr 解析器。统一升级测试输出、诊断信封与语义查询协议，能够让人类终端体验与自动化工具契约同步收敛到一套架构上。

### 1.2 核心设计原则

本提案全部命令与服务端协议严格遵守五条不可妥协的架构原则：

1. **有界输出（Bounded Output）**
   面向 Agent 的诊断、大纲、符号搜索、引用查询、宏展开与 IR dump 均支持显式预算上限（`--max-diagnostics`、`--max-items`、`--max-results`、`--max-lines`）。触发截断时必须满足三条不变量：
   - 显式返回截断标记（`truncated: true`）或明确截断行提示，绝不静默丢弃信息；
   - 保留真实的总量统计（如 `error_count`、`warning_count`、`truncated_count`、`total`、`total_items`），避免上层把被裁剪列表误判为全部结果；
   - 在截断之前先完成确定性排序，确保前 `N` 项始终指向最稳定、最具诊断价值的条目，避免数万行原始 IR 或级联诊断淹没上下文窗口。

2. **严格的流分离（stdout / stderr Separation）**
   `stdout` 只承载命令主结果或协议消息（结构化 JSON/JSONL、Flurry 大纲、测试报告、MCP NDJSON 帧）；运行期日志、缓存命中追踪、构建进度与非结构化内部提示统一输出至 `stderr`。任何情况下（包括编译失败、缓存损坏降级或依赖构建期间）不得向 `stdout` 写入杂乱日志破坏机器解析。

3. **单引擎服务三端（LSP + CLI + MCP）**
   `luna lsp`、`luna query/outline/inspect/refactor` 与 `luna mcp` 共享同一套语义后端——即 `anar::WorkspaceAnalyzer` 实时索引与纯 FCU 编译器（`fcu_driver` / `fcu` / `fcu_elab` / `fcu_verify` / `.flimg`）。语义查询先读内存热状态与 FCU 产物，必要时优雅降级并明确标注结果来源（`fcu_elab` vs `hir_fallback`），杜绝“三套前端各自为政”导致的诊断与查询语义漂移。

4. **零污染试探（Zero-Pollution Speculation）**
   通过虚拟文件覆盖（`--overlay` / `--overlay-json`）与隔离临时求值（`luna eval`），允许 Agent 在不改动磁盘真实工作区、不产生脏 Git 状态、不触发用户编辑器文件监听器的前提下，验证候选补丁、查询修改后的推导类型或运行单步表达式求值与目标布局探针。

5. **确定性与可复现性（Determinism & Reproducibility）**
   - 所有结构化列表按稳定键排序（规范化相对路径、1-based 源码起始位置、规范点分符号名），同一工作区快照重复执行必须产生字节级一致的排序；
   - 所有面向 CLI 与 MCP 的行列坐标统一为 **1-based**（与编译器诊断一致），与 `anar` 内部 0-based `LspPosition` 的换算仅发生在边界适配器层；
   - 所有 JSON/JSONL 顶层载荷显式携带整数 `schema_version`（当前为 `1`），支持字段级向后兼容演进。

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

#### 各子命令输出选项支持矩阵

| 子命令 | 支持的 `--format` 取值 | 默认格式 | 支持 `--max-diagnostics` | 支持 `--overlay` / `--overlay-json` |
|---|---|---|---|---|
| `luna check` | `text` \| `json` \| `jsonl` \| `concise` | `text` | 是 | 是 |
| `luna build` | `text` \| `json` \| `jsonl` \| `concise` | `text` | 是 | 否（直接产出磁盘产物） |
| `luna test` | `text` \| `json` \| `jsonl` \| `concise` | `text` | 是（编译阶段） | 否（当前阶段） |
| `luna outline` | `flurry` \| `json` | `flurry` | 否（使用 `--max-items`） | 是 |
| `luna query *` | `text` \| `json` | `text` | 否（`symbol`/`refs` 使用 `--max-results`） | 是 |
| `luna inspect *` | `text` \| `json` | `text` | 是（verify 诊断） | 是 |
| `luna expand` | `flurry` \| `json` | `flurry` | 是（展开 `E3xxx`） | 是 |
| `luna dump` | 原始阶段文本（`--emit ast\|hir\|iir\|llvm\|asm`） | `iir` | 否（使用 `--max-lines`） | 是 |
| `luna explain` | `text` \| `json` | `text` | 否 | 否 |
| `luna eval` | `text` \| `json` | `text` | 是 | 是 |
| `luna refactor rename` | `text` \| `json` | `text` | 否 | 否（操作真实工作区或 `--dry-run`） |
| `luna metadata` | `json` | `json` | 否 | 否 |

#### 着色与静默优先级规则

1. **ANSI 关闭条件**：满足以下任一条件即关闭全部 ANSI 转义码：
   - 指定 `--no-ansi`；
   - 指定 `--format json` 或 `--format jsonl`；
   - 环境变量 `NO_COLOR` 存在（按 [no-color.org](https://no-color.org/) 惯例，只要变量已定义且非空即生效）；
   - 输出目标流不是终端（`!stdout.is_terminal()` 或 `!stderr.is_terminal()`）。
2. **`--quiet` 与结构化格式交互**：
   - 在 `--format text` 下，`--quiet` 抑制编译进度、缓存状态与非关键提示，仅保留错误诊断或最终必要结果；
   - 在 `--format json` / `--format jsonl` 下，`--quiet` 仅影响 `stderr` 上的辅助进度日志，**绝不删减** `stdout` JSON Schema 中定义的必需字段。
3. **非法格式取值**：向某子命令传入该命令不支持的 `--format` 取值（例如对 `luna outline` 传入 `--format concise`，或对 `luna check` 传入 `--format flurry`）时，参数解析层立即返回退出码 `2` 并在 `stderr` 给出合法取值集合。

### 2.2 错误码分区与阶段映射

沿用 `compiler/diagnostic/src/lib.rs` 中已确立的错误码基址，诊断格式化前缀由严重级别决定（`Error`、`Note`、`Help` 使用 `E`，`Warning` 使用 `W`，后接 4 位零填充十进制编号，如 `E6012`、`W4001`）：

| 编号区间 | 常量基址 | `stage` 字段值 | 涵盖阶段 | 典型错误示例 |
|---|---|---|---|---|
| `1000..=1999` | `LEX_BASE` | `"lex"` | 词法分析、字面量与运算符空白规则 | 未闭合字符串、非法字符字面量、不对称运算符空白 |
| `2000..=2999` | `PARSE_BASE` | `"parse"` | 语法解析与结构恢复 | 非法 `::` 路径、泛型误用尖括号、缺少 `where` 或分号 |
| `3000..=3999` | `MACRO_BASE` | `"macro"` | 模板宏、构造宏与派生展开 | 宏模式匹配失败、派生目标类型不兼容、展开深度超限 |
| `4000..=4999` | `RESOLVE_BASE` | `"resolve"` | 包图、模块路径、导入/再导出、可见性与名称解析 | 未解析路径、私有项越权访问、包依赖环、重复定义 |
| `5000..=5999` | `LOWERING_BASE` | `"lowering"` | AST 到 HIR 降级与语法去糖 | 非法控制流位置、不支持的去糖结构、无效属性目标 |
| `6000..=6999` | `ELAB_BASE` | `"elab"` | FCU elaboration、类型/范式/PTC 求解、trait 两相与 comptime 求值 | 类型不匹配、未处理错误行/效应行、trait 约束不满足、comptime 求值失败 |
| `7000..=7999` | `VERIF_BASE` | `"verify"` | 初始化、移动、`Once`、部分移出、Drop、可达性与内存效果验证 | 使用已移出值、未初始化读取、局部指针逃逸、未证明 `separated`（`E7307`） |
| `8000..=8999` | `BACKEND_BASE` | `"backend"` | IIR 降码、单态化、FL3 符号、调试信息与 LLVM 代码生成 | 单态化递归深度超限、目标 ABI/布局非法、LLVM IR 校验失败 |
| 其他 / 无编号 | — | `"general"` | 通用驱动、CLI 或未归类阶段 | 配置文件格式错误、缓存目录不可写、工具链配置缺失 |

#### 阶段排序与去重契约

- 在输出诊断列表之前，诊断收集器按 `(stage 流水线顺序, file 字典序, byte_start 升序, severity 优先级, code_num, message)` 执行稳定排序，并对完全等价的重复诊断去重；
- 当应用 `--max-diagnostics <N>` 截断时，优先保留 `error` 级别诊断，随后保留 `warning` 与其他级别，确保前置错误不会被大量低级别告警挤出预算；
- 顶层 `error_count` 与 `warning_count` 始终反映**截断前**的真实总数，`truncated_count` 等于 `total_diagnostics - emitted_diagnostics`。

### 2.3 结构化诊断 JSON Schema

`compiler/diagnostic` 提供纯数据结构 `StructuredDiagnostic`（不引入重型序列化依赖，保持基础 crate 编译轻量），由 `luna::agent::format` 经 `anar::json::JsonValue` 渲染为统一 JSON / JSONL / Concise / Text 四种格式。

**坐标系约定**：所有面向 CLI 与 MCP 的结构化位置均采用 **1-based `line` 与 `col`**，`byte_start` / `byte_end` 为文件内 UTF-8 字节半开区间偏移 `[byte_start, byte_end)`。与 `anar` 内部 0-based `LspPosition` 的转换在边界层集中完成：

```text
CLI / MCP (1-based)  <===>  anar / LSP (0-based)
  line = lsp.line + 1         lsp.line = line - 1
  col  = lsp.character + 1    lsp.character = col - 1
```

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

#### 字段级规范约束

| 字段 | JSON 类型 | 可空性 | 规范约束 |
|---|---|---|---|
| `code` | `string \| null` | 可为 `null` | 格式化代码串（如 `"E6012"`、`"W4001"`），无编号诊断为 `null` |
| `code_num` | `integer \| null` | 可为 `null` | 对应无符号整数（如 `6012`），与 `code` 同步为非空或 `null` |
| `stage` | `string` | 非空 | 第 2.2 节枚举值之一（`"lex"` \| `"parse"` \| `"macro"` \| `"resolve"` \| `"lowering"` \| `"elab"` \| `"verify"` \| `"backend"` \| `"general"`） |
| `severity` | `string` | 非空 | `"error"` \| `"warning"` \| `"note"` \| `"help"` |
| `message` | `string` | 非空 | 主诊断摘要，不含 ANSI 转义码，不含前导 `error[E...]: ` 重复前缀 |
| `file` | `string \| null` | 可为 `null` | 主诊断所在规范路径；当诊断无源码位置（如包级配置错误或 `DUMMY_SP`）时为 `null` |
| `span` | `StructuredSpan \| null` | 可为 `null` | 主诊断位置对象，包含 `file`、`line`、`col`、`end_line`、`end_col`、`byte_start`、`byte_end`；无源码位置时为 `null` |
| `labels` | `array<StructuredLabel>` | 非空数组 | 源码标注列表；无标注时为 `[]`，每项含 `span`、`message`、`level`、`is_primary` |
| `notes` | `array<string>` | 非空数组 | 补充说明列表；无说明时为 `[]` |
| `helps` | `array<string>` | 非空数组 | 人类与 Agent 可读的修复提示列表；无提示时为 `[]` |
| `suggestions` | `array<StructuredSuggestion>` | 非空数组 | 机器可定位的补丁建议列表；无建议时为 `[]` |
| `rendered` | `string \| null` | 可选 | 无 ANSI 的纯文本回退渲染串 |

#### `suggestions[].applicability` 语义分级

| 取值 | 含义 | Agent 自动应用策略 |
|---|---|---|
| `"machine-applicable"` | 替换精确且不引入语法占位符，不会改变程序预期语义（如修正 `::` 为 `.`、补齐缺失分号） | 可直接通过 `--overlay` 试探并验证，确认后直接落盘 |
| `"maybe-incorrect"` | 修复方向高度可能正确，但涉及接口契约选择（如向上传播 `![AllocErr]` 还是局部 `expr! { ... }` 处理） | 需结合调用方契约判断，不可盲目批量替换 |
| `"has-placeholders"` | 替换文本包含需补全的占位符（如缺失分支体或类型参数） | 必须由 Agent 填充具体实现后再通过 `--overlay` 校验 |
| `"unspecified"` | 未分类建议 | 仅作参考，按人工审查策略处理 |

#### 遗留纯文本 FCU 诊断回退解析

对于尚未迁移到直接构造 `StructuredDiagnostic` 的遗留纯文本 FCU 诊断，边界适配器经由 `parse_rendered_fcu_diagnostic` 执行尽力结构化抽取：

- 从首行提取 `severity`、`code`、`code_num`、对应 `stage` 及核心 `message`；
- 从位置行抽取 `file:line:col` 并回填 `file` 与 `span`；
- 无论解析命中多少字段，始终保留完整无 ANSI 的 `rendered` 原始字符串，保证**零信息丢失**。随着各编译 pass 逐步原生构造 `StructuredDiagnostic`，该回退层对消费端保持完全透明。

#### 四种顶层输出形态

1. **`--format json`**（以 `luna check --format json` 为例）：

   失败（存在错误）时：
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

   通过（零错误，可能含告警）时：
   ```json
   {
     "schema_version": 1,
     "kind": "diagnostics",
     "command": "check",
     "ok": true,
     "error_count": 0,
     "warning_count": 0,
     "truncated_count": 0,
     "elapsed_ms": 12.1,
     "diagnostics": []
   }
   ```

2. **`--format jsonl`**（流式行分隔 JSON，每行一个独立 JSON 对象）：
   - 逐条输出单条诊断记录：`{"kind":"diagnostic","code":"E6012","code_num":6012,"stage":"elab","severity":"error",...}`；
   - 末尾输出汇总帧：`{"kind":"summary","schema_version":1,"command":"check","ok":false,"error_count":2,"warning_count":1,"truncated_count":0,"elapsed_ms":18.4}`。
   - 零诊断时仅输出末尾一条 `summary` 帧，避免空 stdout 造成流解析器误判。

3. **`--format concise`**（超紧凑单行文本，专为高吞吐 Agent 迭代节省 token）：
   - 每条诊断压缩为单行：`file:line:col: severity[code]: message`；若存在首条 `help`，可在同一行尾部附加简短 ` (help: ...)`；
   - 末尾附一行统计：`check: 2 errors, 1 warning (0 truncated)`；
   - 无错误且无告警时仅输出单行：`ok (18.4ms)`。

   示例：
   ```text
   src/buf.fl:42:13: error[E6012]: mismatched error row: unhandled `AllocErr` (help: propagate `![AllocErr]` or use `std.mem.DecideAllocErr(allocator)` in the return type)
   src/buf.fl:55:5: warning[W4003]: unused local binding `tmp`
   check: 1 error, 1 warning (0 truncated)
   ```

4. **`--format text`**（默认人类可读终端输出）：
   - 保留现有 Ariadne 源码片段高亮渲染（受 `--no-ansi` / `NO_COLOR` / TTY 控制）；
   - 触发 `--max-diagnostics <N>` 截断时，在末尾输出明确的截断汇总行（例如 `... 12 more diagnostics omitted (pass --max-diagnostics to show more)`）。

### 2.4 退出码契约

与 `compiler/luna/src/main.rs` 现行实现保持一致，明确三档退出码语义：

| 退出码 | 含义 | 适用场景 |
|---|---|---|
| `0` | 成功 | `check`/`build` 无错误、`test` 全部通过或 `--list` 成功、查询/大纲/展开/解释/重构成功、`lock --check` 无漂移、`mcp` 收到 `shutdown` 后正常退出 |
| `1` | 编译、验证、测试或执行失败 | 任意阶段编译错误、`luna test` 存在失败用例（`failed_tests > 0`）、`eval` 失败、目标符号不存在或 I/O 失败 |
| `2` | CLI 参数解析或用法错误 | 未知子命令或标志、缺少必需参数、互斥选项组合、重复 `-` stdin 来源（对应 `main.rs` 中 `cli::parse` 返回 `Err` 时的 `ExitCode::from(2)`） |

#### 特例与机器判定矩阵

- **`luna run` 退出码透传**：编译或链接阶段失败时返回 `1`；编译成功并启动目标可执行文件后，直接透传被执行程序的真实退出码（包含 `0`、非零业务退出码或信号编码）。
- **`luna test` 不复用 `2` 表示测试失败**：断言失败与编译失败均返回 `1`，避免与 CLI 参数错误（`2`）混淆。自动化脚本与 Agent 消费端依据 `--format json` 响应中的 `kind` 与计数字段精确区分故障阶段：

| 退出码 | `stdout` JSON `kind` | `ok` | 关键区分字段 | 精确语义 |
|---|---|---|---|---|
| `0` | `"test_results"` | `true` | `failed == 0` | 测试编译并全部通过 |
| `0` | `"test_inventory"` | `true` | `total >= 0` | `--list` 成功列举测试清单 |
| `1` | `"test_results"` | `false` | `failed > 0` | 测试已编译并运行，但存在断言/运行失败用例 |
| `1` | `"diagnostics"` | `false` | `error_count > 0` | 测试包在编译或验证阶段失败，未进入测试执行 |
| `2` | 无（错误在 `stderr`） | — | — | CLI 选项或参数用法错误 |

### 2.5 虚拟文件覆盖（Virtual File Overlays）

为支持 Agent 在不修改磁盘源码的前提下进行推测性类型检查、API 大纲预览、宏展开与语义查询，相关前端与查询命令统一支持虚拟文件覆盖选项：

```sh
luna check . --format json --overlay src/math.fl=/tmp/candidate_math.fl
luna query type src/math.fl:14:9 --overlay src/math.fl=- < candidate.fl
luna check . --format json --overlay-json overlays.json
luna check . --format json --overlay-json - < batch_overlays.json
```

#### 参数语法与合并优先级

- **`--overlay <target>=<source>`**：可重复指定多次。将工程内的 `<target>` 路径在本次调用中替换为 `<source>` 文件的文本内容；当 `<source>` 为 `-` 时从 `stdin` 读取。单次 CLI 调用至多允许一个 `-` 输入源（涵盖 `--overlay ...=-` 与 `--overlay-json -`），若出现多个 `-` 来源则立即以退出码 `2` 拒绝。
- **`--overlay-json <path|->`**：读取 JSON 覆盖清单（`-` 表示从 `stdin` 读取），同时接受两种等价载荷格式：
  - 对象映射形态：
    ```json
    {
      "src/a.fl": "pub fn f() -> u32 { 1 }",
      "src/b.fl": "pub fn g() -> u32 { 2 }"
    }
    ```
  - 条目数组形态：
    ```json
    [
      { "path": "src/a.fl", "content": "pub fn f() -> u32 { 1 }" },
      { "path": "src/b.fl", "content": "pub fn g() -> u32 { 2 }" }
    ]
    ```
- **合并与覆盖优先级**：按 CLI 参数出现次序从左到右依次应用；同一 `<target>` 路径多次指定时（无论来自多个 `--overlay`、条目数组中的重复项，还是 `--overlay` 与 `--overlay-json` 混用），**后出现的条目覆盖先出现的条目**。

#### 路径安全边界与拒绝情形

- 相对 `<target>` 路径按工作区根目录解析并执行词法归一化；
- **严格拒绝路径逃逸**：若归一化后的目标路径越出工作区根目录（如 `../outside.fl`、指向工作区外的绝对路径），或目标路径为空/指向目录自身，命令立即报错并终止，绝不读取或构造越界文件；
- **合法新增虚拟文件**：若 `<target>` 位于工作区根目录之内且对应磁盘路径尚不存在（例如 Agent 试探性新增一个模块文件 `src/new_mod.fl`），覆盖层允许在虚拟视图中创建该文件及其父目录以参与包扫描，同时保证真实磁盘零新增文件；
- **异常输入拒绝**：`<source>` 文件不可读、非合法 UTF-8 或 `--overlay-json` 结构非法（既非对象也非 `{path, content}` 数组）时返回明确诊断并退出。

#### 覆盖输入拒绝用例汇总

| 非法输入场景 | 期望退出码 | 诊断与保护行为 |
|---|---|---|
| `--overlay ../outside.fl=a.fl`（路径逃逸） | `1` 或 `2` | 路径归一化校验立即拒绝，绝不访问工作区外路径 |
| `--overlay a.fl=- --overlay b.fl=-`（重复 `stdin`） | `2` | CLI 参数解析直接拒绝，明确指出单次调用最多一个 `-` 来源 |
| `--overlay-json - --overlay a.fl=-`（混用双 `stdin`） | `2` | 同上，按统一 `stdin` 消费计数拒绝 |
| `--overlay src/a.fl=/no/such/file.fl`（源不存在） | `1` | 返回明确 I/O 错误，不创建临时覆盖工作区 |
| `--overlay-json` 载荷为 `123` 或 `[{}]`（格式错误） | `1` 或 `2` | 拒绝解析并说明支持对象映射或 `{path, content}` 数组 |

#### 双路径实现机制与零污染保证

1. **内存分析路径（`anar::WorkspaceAnalyzer`）**
   服务于 `luna query`（HIR 索引路径）、`luna outline` 与常驻 `luna mcp` 会话：直接经 `open_document` 将覆盖文本注入内存文档缓冲，并借助 RAII 守卫 `OverlayAnalyzerGuard` 记录每个受影响路径在请求前的原始内容（或“原先未打开”状态）。无论请求正常返回、报错还是早退，`OverlayAnalyzerGuard::drop` 均自动恢复基线状态，全程不触碰磁盘。
2. **纯 FCU 编译路径（`check`、`query type` 的 `fcu_elab` 路径、`inspect`、`eval`、`dump` 等）**
   构建进程专属的隔离临时覆盖工作区：
   - 未覆盖的源码与包清单通过硬链接或只读副本复用——**刻意不使用符号链接**，以确保包源码目录遍历、模块路径发现与 `canonicalize` 路径归一行为与真实工作区完全一致；
   - 被覆盖的目标路径以真实文件写入临时副本，彻底与原工作区解耦；
   - 诊断渲染与查询输出中的文件路径反向映射回真实工作区相对路径，不向消费端泄露临时目录前缀；
   - 命令返回前自动清理临时覆盖目录，且上游未改动包与 sysroot 仍正常命中共享 `cache_dir` 中的 `.flimg` 镜像。任何覆盖操作绝不修改真实工作区中的任何文件或时间戳。

---

## 3. 新版 `luna test` 输出规范

### 3.1 淘汰旧版 S-expression 输出

旧实现（`fcu_driver::format_test_report`）输出形如 `(test-results (count 4) (failures 1) ...)` 和 `(test-inventory ...)` 的 S-expression。这种内部调试格式存在两方面缺陷：对人类开发者而言难以在终端快速扫视失败用例、耗时与断言错误输出；对自动化脚本与 Agent 而言需要引入非标准解析器。

从本提案起全面替换为清晰、现代、人类与机器兼顾的四模式输出（`text`、`concise`、`json`、`jsonl`），由 `luna::agent::test_render` 统一渲染 `FcuTestReport`。

#### 旧字段到新 JSON 字段的迁移对照

| 旧 S-expression 字段 | 新 `--format json` 对应字段 | 变更说明 |
|---|---|---|
| `(test-results ...)` | `"kind": "test_results"` | 补充 `schema_version: 1`、`package`、`ok`、`duration_ms` |
| `(test-inventory ...)` | `"kind": "test_inventory"` | 统一携带 `total`、`filtered_out` 与有序用例名列表 |
| `(count N)` | `"total": N` | 明确区分总执行数与 `filtered_out` |
| `(failures K)` | `"failed": K`（配合 `"passed"`） | 同时给出通过与失败计数，避免消费端手工减法 |
| 嵌套用例节点 | `"cases": [{ name, status, passed, exit_code, duration_ms, stdout, stderr }]` | 标准化字段类型与毫秒级浮点耗时 |

### 3.2 默认 `text` 模式

#### 运行测试（单包 / 单文件）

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

#### 规范化渲染规则

- **首行标题**：显示 `running <total> test`（当 `total == 1`）或 `running <total> tests`（其余情况）；仅当 `filtered_out > 0` 时追加 ` (<filtered_out> filtered out)`。
- **用例明细行**：每个用例独占一行，按稳定名称顺序输出 `test <case.name> ... ok (<d>ms)` 或 `test <case.name> ... FAILED (<d>ms)`，耗时保留 1 位小数毫秒（如 `(0.4ms)`）。
- **集中失败区块**：仅当 `failed > 0` 时，在主列表之后空一行输出 `failures:` 块，并按 `---- <case.name> ----` 逐个展示失败详情：
  - 仅当 `exit_code` 非 `Some(0)` 时打印 `exit code: <code>`；若测试进程被操作系统信号终止且无退出码（`exit_code == None`），显示 `exit code: <signal/none>`；
  - 仅当 `stdout` 非空时打印缩进 2 空格后的 `stdout:` 段；
  - 仅当 `stderr` 非空时打印缩进 2 空格后的 `stderr:` 段。
- **末行汇总**：无论成败统一输出：
  `test result: ok|FAILED. <passed> passed; <failed> failed; <filtered_out> filtered out; finished in <total_ms>ms`。
- **终端着色**：仅在 `!no_ansi && NO_COLOR 未设置 && stdout.is_terminal()` 时启用：绿色 `ok`、红色 `FAILED`、暗色（dim）耗时；关闭着色时输出纯 ASCII/UTF-8 文本，不含任何 ESC 控制符。

#### `--list` 测试发现清单（`text` 模式）

```text
Discovered 3 tests (1 filtered out):
  math.add
  math.sub
  math.mul
```

边界情形：
- 发现 0 个用例且 `filtered_out > 0`：输出 `No tests found (N filtered out).`；
- 发现 0 个用例且 `filtered_out == 0`：输出 `No tests found.`。

#### `--workspace` 多包聚合（`text` 模式）

按依赖拓扑序逐包运行并展示包级状态行（含包名、版本、通过/失败/过滤计数与包内耗时），失败包内嵌其失败详情；全部成员结束后输出统一工作区汇总：

```text
pkg core 0.1.0 ... ok (12 passed; 0 failed; 41.2ms)
pkg json 0.1.0 ... FAILED (8 passed; 1 failed; 28.7ms)
  ... (failed package details)

workspace test result: FAILED. 2 packages (1 passed, 1 failed); 20 passed; 1 failed; 0 filtered out; finished in 74.5ms
```

### 3.3 `concise` 模式

专为 Agent 节省上下文 token 设计：跳过全部通过用例的逐行列表，仅输出失败用例详情（裁剪首尾空白后的 `stdout`/`stderr` 与退出码）和最终 `test result:` 汇总行。

全部通过时，整个输出仅 1 行：

```text
test result: ok. 4 passed; 0 failed; 1 filtered out; finished in 14.2ms
```

存在失败用例时，仅打印失败节与汇总行：

```text
FAILED math.div_zero (exit code: 1, 1.2ms)
  stdout: probing divisor=0
  stderr: assertion failed: expected error `DivByZero`
test result: FAILED. 3 passed; 1 failed; 1 filtered out; finished in 14.2ms
```

在 `--workspace --format concise` 下，全部通过的成员包合并为静默计数，仅展开失败成员包及其失败用例，末尾输出单行 `workspace test result: ...`。

### 3.4 `json` 与 `jsonl` 模式

#### `--format json`（单包运行模式：`kind = "test_results"`）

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

#### `--format json`（`--list` 发现模式：`kind = "test_inventory"`）

```json
{
  "schema_version": 1,
  "kind": "test_inventory",
  "package": "demo",
  "ok": true,
  "total": 3,
  "filtered_out": 1,
  "tests": [
    "math.add",
    "math.sub",
    "math.mul"
  ]
}
```

#### `--format json`（`--workspace` 聚合模式）

当处于 `--workspace` 模式时，顶层 `kind` 为 `"workspace_test_results"`（运行模式）或 `"workspace_test_inventory"`（`--list` 模式），包含工作区级聚合统计与 `packages: [ ... ]` 数组，每个元素结构与单包报告一致：

```json
{
  "schema_version": 1,
  "kind": "workspace_test_results",
  "ok": false,
  "packages_total": 2,
  "packages_passed": 1,
  "packages_failed": 1,
  "total": 21,
  "passed": 20,
  "failed": 1,
  "filtered_out": 0,
  "duration_ms": 74.5,
  "packages": [ ... ]
}
```

#### `--format jsonl`（流式事件，每行一个独立 JSON 对象）

```json
{"kind":"suite_start","schema_version":1,"package":"demo","total":4,"filtered_out":1}
{"kind":"case","name":"math.add","status":"ok","passed":true,"exit_code":0,"duration_ms":0.4,"stdout":"","stderr":""}
{"kind":"case","name":"math.div_zero","status":"failed","passed":false,"exit_code":1,"duration_ms":1.2,"stdout":"probing divisor=0\n","stderr":"assertion failed: expected error `DivByZero`\n"}
{"kind":"suite_end","package":"demo","ok":false,"total":4,"passed":3,"failed":1,"filtered_out":1,"duration_ms":14.2}
```

流式事件契约：

| 事件 `kind` | 出现时机与次数 | 核心字段 |
|---|---|---|
| `"suite_start"` | 每个测试套件开始前恰好 1 次 | `schema_version`、`package`、`total`、`filtered_out` |
| `"case"` | 每个用例完成后 1 次（总计 `total` 次） | `name`、`status`、`passed`、`exit_code`、`duration_ms`、`stdout`、`stderr` |
| `"suite_end"` | 每个测试套件结束后恰好 1 次 | `package`、`ok`、`total`、`passed`、`failed`、`filtered_out`、`duration_ms` |

---

## 4. 语义查询、API 大纲、深度检视与宏展开 CLI

本节所有子命令共享 `--overlay` / `--overlay-json`、`--sysroot`、`--cache-dir` 等前端选项，并以相同的底层函数同时服务于 CLI 与第 6 节的 MCP 工具。

### 4.1 `luna outline` — 去实现体的 API 大纲

```sh
luna outline <path|pkg|module> [--format flurry|json] [--private] [--max-items <N>] [--no-expand]
```

- **用途**：让 Agent 在极小 token 开销下通览单文件、模块或整个包（包括 sysroot 内置包 `builtin`、`meta`、`build`、`attrs`、`verification`、`std`）的完整公开接口，而无需读取数千行函数体实现。
- **目标解析规则**：`<path|pkg|module>` 依次按现有文件/目录路径、当前工作区成员包名或 sysroot 内置包/模块路径解析（例如 `luna outline std.mem` 可直接读取标准库内存模块大纲）。
- **提取范围**：
  - 默认先运行 `macro_expander::expand_source_file`（可通过 `--no-expand` 关闭），确保派生与构造宏生成的声明及 `impl` 在大纲中可见；
  - 提取 `mod`（模块）、`struct`（含字段可见性与类型）、`enum`（含普通枚举与 `*Err` 错误枚举的变体与载荷）、`union`、`newtype`、`typealias`、`trait`（含方法、关联类型 `assoc` / 关联常量、`^attrs.comptime_phase` 两相标记与 `where` / `requires` 约束）、`impl` 与 `comptime impl`（目标类型、trait 与方法签名）、`fn` / `comptime fn` / `pure comptime fn`（完整参数、默认值、子句约束、返回类型、错误行与效应行）、`const`、`static`、`effect`、文档注释与 `^attrs.*` 属性；
  - **严格剥离函数体与表达式体**：在 `flurry` 渲染中用 `{ ... }` 或 `;` 占位，不泄露实现细节。
- **可见性与裁剪**：
  - 默认仅包含公开（`pub`）项及包根导出项；传入 `--private` 时包含包内与私有项；
  - 按规范文件路径与源码起始位置稳定排序；
  - 超过 `--max-items <N>` 时截断：JSON 模式下返回 `truncated: true` 与 `total_items`，`flurry` 文本末尾输出 Flurry 注释 `-- ... truncated: showing M of N items`。

#### `luna outline --format flurry` 输出示例

```flurry
-- file: src/buf.fl
pub enum BufErr {
    Overflow,
}

pub struct RingBuf where T {
    pub len: usize,
    -- private fields omitted
}

impl RingBuf<T> where T {
    pub fn push(*self, item: T) -> ![BufErr] void { ... }
    pub fn len(*self) -> usize { ... }
}
-- ... truncated: showing 3 of 14 items
```

#### `luna outline --format json` 核心结构

```json
{
  "schema_version": 1,
  "kind": "outline",
  "target": "src/buf.fl",
  "include_private": false,
  "expanded": true,
  "shown_items": 3,
  "total_items": 14,
  "truncated": true,
  "items": [
    {
      "kind": "fn",
      "name": "push",
      "qualified_name": "demo.buf.RingBuf.push",
      "visibility": "pub",
      "phase": "runtime",
      "file": "src/buf.fl",
      "range": { "line": 12, "col": 5, "end_line": 12, "end_col": 55 },
      "attributes": [],
      "signature": "pub fn push(*self, item: T) -> ![BufErr] void",
      "doc": "Appends one element or returns `BufErr.Overflow` when full."
    }
  ]
}
```

### 4.2 `luna query` — 五类语义查询

统一语法：

```sh
luna query <subcommand> [args...] [--format text|json] [--overlay ...]
```

#### (1) `luna query symbol <pattern> [<path>] [--max-results <N>]`

跨工作区与 sysroot 搜索声明符号（支持子串与前缀匹配，复用 `WorkspaceAnalyzer` 与包符号索引）。排序优先精确名称匹配，其次前缀匹配，最后子串匹配，同级按 `qualified_name` 与文件路径稳定排序。

- JSON 返回：
  ```json
  {
    "schema_version": 1,
    "kind": "query_symbol",
    "pattern": "DecideAllocErr",
    "total": 1,
    "truncated": false,
    "results": [
      {
        "name": "DecideAllocErr",
        "qualified_name": "std.mem.DecideAllocErr",
        "kind": "comptime_fn",
        "file": "library/std/mem/allocator.fl",
        "range": { "line": 48, "col": 1, "end_line": 53, "end_col": 2 },
        "signature": "pub pure comptime fn DecideAllocErr(quote allocator: lift Type.vars.Any) -> meta.List<Type>",
        "visibility": "pub",
        "package": "std"
      }
    ]
  }
  ```

#### (2) `luna query def <file>:<line>:<col>`

查询指定 1-based 光标位置标识符或点分路径引用的定义点（含跨包、`use` 重导出透传与 sysroot 跳转）。若光标指向泛型方法调用或重载的两相 trait 成员，返回实际解析到的目标声明列表。

- JSON 返回：
  ```json
  {
    "schema_version": 1,
    "kind": "query_def",
    "query": { "file": "src/main.fl", "line": 18, "col": 13 },
    "found": true,
    "definitions": [
      {
        "symbol": "push",
        "qualified_name": "std.collections.Vec.push",
        "kind": "method",
        "file": "library/std/collections/vec.fl",
        "range": { "line": 94, "col": 5, "end_line": 108, "end_col": 6 },
        "signature": "pub fn push(*self, value: T) -> !DecideAllocErr(allocator) void",
        "doc": "Appends `value` to the end of the vector."
      }
    ]
  }
  ```

#### (3) `luna query refs <target> [--max-results <N>]`

查找目标符号在工作区内的全部语义引用点。`<target>` 同时接受 `<file>:<line>:<col>` 1-based 源码位置或点分限定符号名（如 `std.mem.Allocator`）。引用查找基于真实声明身份，自动排除不同作用域同名局部变量、注释与字符串字面量。

- JSON 返回：
  ```json
  {
    "schema_version": 1,
    "kind": "query_refs",
    "target": "std.mem.Allocator",
    "total": 4,
    "truncated": false,
    "references": [
      {
        "file": "src/arena.fl",
        "range": { "line": 12, "col": 6, "end_line": 12, "end_col": 23 },
        "line_text": "impl std.mem.Allocator for Arena {",
        "is_definition": false
      }
    ]
  }
  ```

#### (4) `luna query impls <target> [<path>] [--why-not <Trait>]`

查询某个类型或 trait 的实现关系，专门应对 Flurry 的两相 trait（runtime `impl` / `comptime impl` / `pure comptime trait`）与 `where` / `requires` 约束系统：

- 当 `<target>` 为类型时，分别列出三类实现：
  - `inherent_impls`：固有 `impl` 及方法签名；
  - `runtime_trait_impls`：运行时 `impl Trait for Type`（含约束子句与关联类型绑定）；
  - `comptime_trait_impls`：编译期 `comptime impl Trait for Type` 与 `pure comptime trait` 实现。

  ```json
  {
    "schema_version": 1,
    "kind": "query_impls",
    "target": "demo.Point",
    "target_kind": "type",
    "inherent_impls": [
      {
        "file": "src/point.fl",
        "range": { "line": 8, "col": 1, "end_line": 14, "end_col": 2 },
        "methods": ["pub fn norm2(*self) -> i64"]
      }
    ],
    "runtime_trait_impls": [
      {
        "trait": "builtin.ops.Eq",
        "file": "src/point.fl",
        "range": { "line": 16, "col": 1, "end_line": 20, "end_col": 2 },
        "constraints": [],
        "methods": ["pub fn eq(*self, other: *Point) -> bool"]
      }
    ],
    "comptime_trait_impls": [
      {
        "trait": "builtin.ops.ComptimeEq",
        "file": "src/point.fl",
        "range": { "line": 22, "col": 1, "end_line": 26, "end_col": 2 },
        "constraints": [],
        "methods": ["pub pure comptime fn eq(self, other: Point) -> bool"]
      }
    ]
  }
  ```

- 当 `<target>` 为 trait 时，反查工作区与 sysroot 中所有实现该 trait 的类型及其 `phase`（`runtime` / `comptime`）。
- **`--why-not <Trait>` 诊断模式**：当目标类型未满足指定 `<Trait>` 时，对比 trait 定义中的必需方法、关联项（`assoc`）、`^attrs.comptime_phase` 成员与 `where` / `requires` 约束（包括 `Once` / `Copy`、错误行或 allocator 约束），返回结构化失败原因，消除盲猜：

  ```json
  {
    "schema_version": 1,
    "kind": "query_impls_why_not",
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

  其中 `phase_mismatch` 在“类型仅实现了 runtime phase 但在 comptime 上下文请求（或反之）”时报告具体阶段差（例如 `"expected comptime impl, found only runtime impl"`），明确区分“完全未实现”与“阶段不匹配”。

#### (5) `luna query type <file>:<line>:<col>`

查询任意表达式、绑定、参数、字段投影或调用点的完整静态类型与 Flurry 语义上下文：

- **双层可信执行策略**：优先对所属包执行 FCU elaboration，从 `Fcu` 读取精确语义（含范式归约、隐式参数、错误行/效应行与分派目标）；若当前文件存在尚未修复的语法或上游错误导致 FCU elaboration 无法完成，则自动降级至 `anar` 的 HIR / 局部类型推断，并通过 `source` 字段明确标识可信度，绝不将近似结果伪装为完整 elaboration 结论。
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

- 字段语义说明：
  - `source`：`"fcu_elab"`（完整 FCU 语义权威结果）或 `"hir_fallback"`（文件有编译错误时的局部降级推断）；
  - `phase`：`"runtime"`、`"comptime"`、`"pure_comptime"` 或 `"unknown"`；
  - `error_row` / `effect_row`：解析并归约后的错误标签集合与效应标签序列。例如在默认全局分配器下，`DecideAllocErr(std.mem.DefaultAllocator.default)` 归约后 `error_row` 为 `[]`；当传入自定义 `Arena` 分配器时，`error_row` 精确呈现为 `["std.mem.AllocErr"]`；
  - `implicit_args`：隐式传入参数、direct-passing 效应值或运行时依赖（如 `quote .allocator`）的解析结果；
  - `dispatch_target`：方法调用解析到的具体固有方法、trait impl 入口或动态接口槽位。

#### `fcu_elab` 与 `hir_fallback` 能力边界对比

| 语义字段 | `source: "fcu_elab"` | `source: "hir_fallback"` |
|---|---|---|
| 归一化完整静态类型 `type` | 精确（含范式与 comptime 归约） | 局部近似推断（未归约类型显示源码形态） |
| `error_row` / `effect_row` | 精确（含 `DecideAllocErr` 与 handler 消除） | 仅反射显式标注，未做跨函数行归约 |
| `implicit_args` | 精确列出隐式参数与 `quote .allocator` 绑定 | 可能为空数组 `[]` |
| `dispatch_target` | 精确解析至具体固有方法或两相 trait impl | 基于名称与接收者类型的尽力匹配 |
| 前提条件 | 所属包可通过 FCU elaboration | 即使存在未修复语法/下游错误仍可响应 |

### 4.3 `luna inspect` — FCU 声明与验证摘要检视

`luna inspect` 直接打开纯 FCU 编译器内部只读快照（`FcuInspectSnapshot`），使 Agent 能够观测经过 elaboration 与 verification 之后的权威编译器事实。

#### `luna inspect item <qualified_path> [<path>] [--format text|json]`

直接查询纯 FCU elaboration 产出的声明元数据（`DenseDeclTable` / `SemanticPool` / `ColdMetaStore`）：

- 返回该 `DeclId` 的规范点分路径、声明种类（`DeclKind`）、标志位与阶段（`DeclFlags` / `ImplPhase`）、属性位与原始 `^attrs.*` 属性列表、完整归一化签名、解析后的错误行与效应行、所属包与定义位置、以及直接引用的依赖声明列表。

```json
{
  "schema_version": 1,
  "kind": "inspect_item",
  "item": "demo.buf.RingBuf.push",
  "decl_id": 142,
  "decl_kind": "method",
  "package": "demo",
  "phase": "runtime",
  "flags": ["pub"],
  "attributes": [],
  "signature": "pub fn push(*self, item: T) -> ![demo.buf.BufErr] void",
  "error_row": ["demo.buf.BufErr"],
  "effect_row": [],
  "span": { "file": "src/buf.fl", "line": 12, "col": 5, "end_line": 24, "end_col": 6 },
  "dependencies": ["demo.buf.RingBuf", "demo.buf.BufErr"]
}
```

#### `luna inspect verify <qualified_path> [<path>] [--format text|json]`

直接暴露纯 FCU 资源验证层（`fcu_verify` 与 96B Pod `FnVerificationSummary`）对目标函数的判定结果，使 Agent 能够精确理解为何触发 `E7xxx` 错误或确认函数是否满足目标安全/纯度契约：

| JSON 字段 | 类型 | 语义 |
|---|---|---|
| `item` | `string` | 目标函数规范限定路径 |
| `status` | `"verified"` \| `"failed"` \| `"skipped"` | 验证执行状态（`skipped` 见于纯声明、extern 或上游阶段已失败） |
| `safety_level` | `"safe"` \| `"unsafe"` \| `"verified"` | 函数所属安全层级（参见 [安全层级](../program-verification/safety.md)） |
| `purity_tier` | `string` | 推导/校验后的纯度层级（`PurityTier`） |
| `memory_effects` | `array<string>` | 推导或声明的内存效果集合（`MemoryEffect`，如 `read`/`write`/`kill`/`move`/`connect`/`system`） |
| `verify_flags` | `array<string>` | 初始化、移动、`Once`、部分移出、Drop 与可达性相关标记 |
| `continuation_layout` | `object \| null` | 代数效应 continuation 栈布局摘要（无效应时为 `null`） |
| `stack_bound` | `integer \| null` | 可静态判定的帧/continuation 栈上界（字节） |
| `findings` | `array<object>` | 按变量/路径列出的初始化、部分移出、移动、Drop 清理计划与可达性检查条目 |
| `diagnostics` | `array<StructuredDiagnostic>` | 仅归属于该函数的结构化 `E7xxx` 诊断列表 |

示例响应：

```json
{
  "schema_version": 1,
  "kind": "inspect_verify",
  "item": "demo.net.close_handle",
  "status": "failed",
  "safety_level": "safe",
  "purity_tier": "impure",
  "memory_effects": ["write(conn)", "kill(conn)"],
  "verify_flags": ["has_partial_move", "drop_plan_generated"],
  "continuation_layout": null,
  "stack_bound": 64,
  "findings": [
    {
      "kind": "move_after_partial_move",
      "binding": "conn.fd",
      "state": "moved_out",
      "location": { "file": "src/net.fl", "line": 31, "col": 14 }
    }
  ],
  "diagnostics": [ ... ]
}
```

### 4.4 `luna expand` — 宏与属性展开检视

```sh
luna expand <path> [--item <qualified_path>] [--line <n>] [--format flurry|json]
```

- 调用 `macro_expander::expand_source_file` 展开模板宏（参见 [模板宏](../macro/template-macro.md)）、构造宏（参见 [构造宏](../macro/construction-macro.md)）与派生属性；
- 支持两种精准过滤方式（可单独使用）：
  - `--item <qualified_path>`：按展开后生成的顶层声明或 `impl` 名称过滤；
  - `--line <n>`：按源文件中触发宏调用或派生属性的 1-based 行号过滤；
- `--format flurry` 输出可读的展开后 Flurry 源码，并在每段展开块上方附带 `-- expanded from <macro> at <file>:<line>` 来源注释；
- `--format json` 返回结构化展开清单，包含展开前位置、宏名称、展开角色（`provenance`，如 `"derive"` / `"template_macro"` / `"construction_macro"`）、展开后代码文本及展开期间产生的 `E3xxx` 结构化诊断：

```json
{
  "schema_version": 1,
  "kind": "expand",
  "file": "src/point.fl",
  "filter_item": null,
  "filter_line": 3,
  "expansions": [
    {
      "macro_name": "attrs.derive.Eq",
      "provenance": "derive",
      "source_span": { "file": "src/point.fl", "line": 3, "col": 1, "end_line": 7, "end_col": 2 },
      "generated_items": ["impl Eq for Point"],
      "expanded_source": "impl Eq for Point {\n    pub fn eq(self, other: Point) -> bool {\n        self.x == other.x and self.y == other.y\n    }\n}"
    }
  ],
  "diagnostics": []
}
```

### 4.5 `luna dump` — 纯 FCU 精准切片导出

```sh
luna dump [<input.fl|dir>] [--emit ast|hir|iir|llvm|asm] [--item <qualified_path>] [--with-deps] [--max-lines <N>]
```

- **合法 `--emit` 目标**：在纯 FCU 架构下，`--emit` 仅接受 `ast`、`hir`、`iir`、`llvm`、`asm` 五种目标。旧 `--emit nir` 已彻底退役，传入时立即以退出码 `2` 拒绝并提示改用 `--emit iir`。
- **`--item <qualified_path>` 按层精准切片**：

  | `--emit` 层级 | `--item` 切片机制 | 典型用途 |
  |---|---|---|
  | `ast` | 按顶层声明/模块节点路径精确匹配 | 排查解析与宏展开前的语法树结构 |
  | `hir` | 按去糖后 HIR 项头路径精确匹配 | 排查语法去糖与模式匹配降级 |
  | `iir` | 按 `fcu_iir` 函数/常量块规范路径匹配 | 检查单态化、Drop 插入、效应/错误降码 |
  | `llvm` | 调用 Proposal 0009 的 `fcu_iir::fl3::decode` 反解 `_FL3...` 链接名，无需用户手工拼写带哈希的 mangled 符号，提取对应函数定义与关联声明 | 排查 ABI、内联、向量化与优化结果 |
  | `asm` | 同样结合 `fcu_iir::fl3::decode` 反解符号标签，仅输出目标函数对应的机器汇编块 | 排查指令选择、寄存器分配与热点代码密度 |

- **`--with-deps`**：连同该项直接依赖的合成辅助入口——包括 Drop glue、提升的闭包入口、代数效应处理器辅助函数及直接调用的同包函数——一并导出，避免只看单函数体时遗漏关键胶水代码。
- **`--max-lines <N>`**：限制输出最大行数；超出时在末尾附加清晰的截断提示（含总行数与被省略行数，例如 `-- ... truncated: showing 200 of 1842 lines (pass --max-lines to adjust)`）。
- 当 `--item <qualified_path>` 在目标单元中不存在时，返回退出码 `1`，并在 `stderr` 列出同包中最接近的候选限定名供快速修正。

### 4.6 `luna explain` — 内置错误码百科

```sh
luna explain <code_or_num> [--format text|json]
luna explain --list [--stage <lex|parse|macro|resolve|lowering|elab|verify|backend>] [--format text|json]
```

- **宽松查找格式**：接受不区分大小写的错误码格式，如 `E6001`、`6001`、`W4001`、`e7002`；传入未知编号时返回退出码 `1` 并提示相近可用词条。
- **内容覆盖**：词条直接对应编译器真实错误码（`E1xxx`–`E8xxx`）与高频 Flurry 语言特有规则——包括点分路径、无 `Option`/`Result`、错误行与 `DecideAllocErr`、comptime 值引用无指针、`Once` 仿射移动与部分移出、运行时依赖 allocator 参数、范式头不展开（Normal form head preservation）。
- **`--format json` 词条结构**：

  ```json
  {
    "schema_version": 1,
    "kind": "explain",
    "code": "E6012",
    "stage": "elab",
    "title": "Unhandled Error Label in Error Row",
    "summary": "A call expression can return an error label that is neither handled locally nor declared in the enclosing function's return error row.",
    "flurry_rule": "Flurry error rows are unordered sets of error labels; every error returned by a callee must be eliminated with `expr! { ... }` or propagated in the caller's `!E T` return type (or conditionally via `std.mem.DecideAllocErr(allocator)`).",
    "bad_example": "pub fn alloc_one(quote allocator: lift *A) -> void where A, requires A :- std.mem.Allocator {\n    let p = allocator.alloc(8)!;\n}",
    "good_example": "pub fn alloc_one(quote allocator: lift *A) -> !DecideAllocErr(allocator) void where A, requires A :- std.mem.Allocator {\n    let p = std.mem.deliver_alloc<allocator>(allocator.alloc(8))!;\n}",
    "related_codes": ["E6013", "E6014"]
  }
  ```

- **`--format text` 模式**：渲染为紧凑清晰的终端说明文档，按标题、阶段、规则摘要、错误示例、修正示例与相关错误码顺序排布。

---

## 5. 临时求值与确定性重构

### 5.1 `luna eval` — 无痕临时表达式求值与布局探针

```sh
luna eval <expr> [--pkg <path>] [--comptime|--runtime] [--layout] [--format text|json] [--overlay ...]
```

- **问题背景**：Agent 在编写泛型、comptime 计算、错误行归约（如 `DecideAllocErr`）、条件类型表达式或底层内存布局代码时，经常需要验证某个类型或表达式在真实编译器语义下的求值结果。如果没有临时求值入口，只能手工修改工程源码、插入临时测试、跑完后再回滚，既耗时又容易留下脏文件。
- **三种执行模式**（`--comptime`、`--runtime`、`--layout` 三者互斥；同时传入多个互斥模式时返回退出码 `2`）：
  1. **`--comptime`（默认）**：在隔离的临时覆盖模块中合成 `comptime fn __luna_eval()`（自动引入 `--pkg` 指定包及默认内置 prelude 上下文：`builtin`、`meta`、`build`、`attrs`、`verification`），调用纯 FCU `invoke_comptime_entry_fcu` 求值，不触碰工作区真实文件。
  2. **`--layout`**：在 comptime 与目标数据布局上下文中对 `<expr>` 指定的类型表达式求值，回报该类型在目标平台下的 `size`（字节）、`align`（字节）及目标 triple，支持通过 `--build-target` / `--target-cpu` 覆写目标平台以验证跨架构对齐与大小不变量。
  3. **`--runtime`**：合成最小原生入口函数，经纯 FCU 后端编译为临时可执行产物并在隔离临时目录运行，捕获求值结果、`exit_code` 与 `stdout`/`stderr`，结束后清理全部临时文件。
- **与 `--overlay` 组合**：`luna eval` 可直接叠加 `--overlay` / `--overlay-json`，在尚未落盘的新结构体或新 `comptime fn` 之上立即探查布局与求值结果。

#### JSON 响应示例

1. **`--comptime` 模式**：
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

2. **`--layout` 模式**：
   ```json
   {
     "schema_version": 1,
     "kind": "eval",
     "ok": true,
     "mode": "layout",
     "expr": "?*u64",
     "target": "x86_64-unknown-linux-gnu",
     "size": 8,
     "align": 8,
     "diagnostics": [],
     "duration_ms": 9.2
   }
   ```

3. **`--runtime` 模式**：
   ```json
   {
     "schema_version": 1,
     "kind": "eval",
     "ok": true,
     "mode": "runtime",
     "expr": "1u32 + 2u32 * 3u32",
     "value": "7",
     "type": "u32",
     "exit_code": 0,
     "stdout": "",
     "stderr": "",
     "diagnostics": [],
     "duration_ms": 68.3
   }
   ```

4. **求值失败时**（退出码 `1`，`ok: false`）：返回结构化 `diagnostics` 列表而非未格式化 panic，Agent 可直接根据 `E6xxx`/`E7xxx` 诊断修正表达式。

### 5.2 `luna refactor rename` — 确定性跨文件语义重命名

```sh
luna refactor rename <file>:<line>:<col> <new_name> [--dry-run] [--format text|json]
```

- **语义精确性**：复用 `anar::WorkspaceAnalyzer` 的完整语义符号表与引用解析，只修改绑定到同一声明身份的标识符，**绝不误伤**不同作用域的同名绑定、字段名冲突、字符串字面量或注释文本。
- **坐标转换**：输入 `<file>:<line>:<col>` 为 1-based，边界层内部转换为 0-based `LspPosition` 执行重命名计算，输出编辑列表中的 `range` 再次统一为 1-based。
- **前置校验与拒绝规则**：
  1. 校验 `<new_name>` 符合 Flurry 合法标识符词法规则，且不与语言保留关键字冲突（否则以非零退出码拒绝）；
  2. 校验光标处存在可解析且属于当前可写工作区的声明/引用；若目标声明位于只读 sysroot 内置包（如 `builtin`、`std`）或外部锁定依赖中，必须明确拒绝而非静默跳过或破坏 sysroot；
  3. 校验重命名后在同一词法作用域内不会与已有同名声明产生显式冲突。
- **落盘策略**：
  - `--dry-run`：仅计算并返回完整编辑集合，不写入磁盘（推荐 Agent 优先执行预览）；
  - 非 `--dry-run`：按文件内偏移倒序应用编辑以防偏移漂移，并采用写临时文件后原子替换的方式逐文件落盘。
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

- **传输层**：基于 `stdin` / `stdout` 的 **换行分隔 JSON-RPC 2.0（NDJSON）**——每条 JSON-RPC 消息独占一行，以 `\n` 结尾。服务端严格遵循 MCP stdio 传输规范：
  - **写出侧**：一律严格输出紧凑单行 JSON 加 `\n`，随后立即 `flush`，绝不发送 LSP 的 `Content-Length:` 头部；
  - **读取侧**：自动跳过纯空白行；可选兼容意外附带 `Content-Length:` 头的客户端，但不会在响应中回显头部；
  - **EOF 处理**：当 `stdin` 到达 EOF 时优雅结束主循环，释放会话资源并以退出码 `0` 退出。
- **静默 `stdout` 约束**：服务端生命周期内，任何编译器诊断、缓存加载信息、LLVM 提示或内部错误绝不写入 `stdout`，一律重定向或输出至 `stderr`。
- **协议版本协商**：支持 `"2024-11-05"` 与 `"2025-03-26"`。收到 `initialize` 请求时，若客户端提供的 `protocolVersion` 位于支持集合内则原样回显，否则回落到 `"2024-11-05"`。

#### 握手帧交互示例

```json
--> {"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"agent","version":"1.0"}}}
<-- {"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26","capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"luna","version":"0.1.0"}}}
--> {"jsonrpc":"2.0","method":"notifications/initialized"}
```

### 6.2 JSON-RPC 2.0 生命周期方法

| 方法 | 类型 | 响应与行为 |
|---|---|---|
| `initialize` | Request | 返回 `{ protocolVersion, capabilities: { tools: { listChanged: false } }, serverInfo: { name: "luna", version: <CARGO_PKG_VERSION> } }` |
| `notifications/initialized` | Notification | 标记客户端就绪，**不返回任何响应** |
| `ping` | Request | 返回 `{}` |
| `tools/list` | Request | 返回全部 16 个工具的 `name`、`description` 与标准 JSON Schema `inputSchema` |
| `tools/call` | Request | 在 `McpSession` 中执行工具，返回 `{ content: [{ type: "text", text: <json_string> }], structuredContent: <json_value>, isError: <bool> }` |
| `shutdown` | Request | 返回 `{}` 并退出主循环（进程退出码 `0`） |
| 未知通知 | Notification | 静默忽略（不输出任何帧） |
| 未知方法 | Request | 返回 JSON-RPC 错误 `-32601`（`Method not found`） |
| 非法 JSON / 参数 | Request | 分别返回 `-32700`（`Parse error`）或 `-32602`（`Invalid params`） |

#### `tools/call` 双载荷与错误边界契约

- **双载荷同步填充**：`tools/call` 的结果同时填充 `content[0].text`（序列化后的 JSON 字符串）与 `structuredContent`（同等结构的 JSON 对象），确保同时兼容仅解析文本块的传统 MCP 客户端与原生读取 `structuredContent` 的新版客户端。
- **语义失败 vs 协议错误严格分离**：
  - 协议层错误（非法 JSON 帧、未知工具名、缺失必填参数或参数类型错误）返回 JSON-RPC `error` 对象（`-32700` / `-32602` / `-32601`）；
  - 工具执行产生的业务/语义失败（如代码存在 `E6012` 编译错误、`flurry_test` 存在失败用例、`flurry_eval` 求值失败）通过正常 JSON-RPC `result` 返回，配合 `isError: true` 与载荷内部的 `ok: false` 及完整 `diagnostics` / `cases`，绝不滥用 JSON-RPC 传输层异常吞掉诊断细节。

```json
<-- {
  "jsonrpc": "2.0",
  "id": 7,
  "result": {
    "content": [
      {
        "type": "text",
        "text": "{\"schema_version\":1,\"kind\":\"diagnostics\",\"command\":\"check\",\"ok\":false,\"error_count\":1,\"warning_count\":0,\"truncated_count\":0,\"elapsed_ms\":14.8,\"diagnostics\":[...]}"
      }
    ],
    "structuredContent": {
      "schema_version": 1,
      "kind": "diagnostics",
      "command": "check",
      "ok": false,
      "error_count": 1,
      "warning_count": 0,
      "truncated_count": 0,
      "elapsed_ms": 14.8,
      "diagnostics": [ ... ]
    },
    "isError": true
  }
}
```

与之对照，参数缺失或类型非法时返回标准 JSON-RPC 错误帧（而非 `isError: true`）：

```json
<-- {
  "jsonrpc": "2.0",
  "id": 8,
  "error": {
    "code": -32602,
    "message": "Invalid params: missing required integer field `line` for `flurry_query_type`"
  }
}
```

#### `tools/list` 工具描述与 `inputSchema` 示例

```json
{
  "name": "flurry_check",
  "description": "Type-check and verify a Flurry file, package, or workspace with bounded structured diagnostics and optional virtual file overlays.",
  "inputSchema": {
    "type": "object",
    "properties": {
      "path": { "type": "string", "description": "File or package directory relative to workspace root." },
      "overlays": {
        "description": "Virtual file overlays as {path: content} object or [{path, content}] array.",
        "oneOf": [
          { "type": "object", "additionalProperties": { "type": "string" } },
          {
            "type": "array",
            "items": {
              "type": "object",
              "properties": { "path": { "type": "string" }, "content": { "type": "string" } },
              "required": ["path", "content"]
            }
          }
        ]
      },
      "max_diagnostics": { "type": "integer", "minimum": 1 }
    },
    "additionalProperties": false
  }
}
```

### 6.3 工具目录与输入 Schema

全部 16 个内置工具与 CLI 子命令一一对应，共享 `crate::agent::*` 实现，保证同一输入在 CLI 与 MCP 侧产生一致的语义结论与数据结构：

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

#### 典型 Agent 闭环协作模式

借助上述 16 个工具，AI Coding Agent 在修改 Flurry 工程时无需凭经验盲写再反复编译试错，而是形成低 token、零污染的确定性闭环：

1. **包图与接口探索**：调用 `flurry_metadata` 与 `flurry_outline` 快速获取工作区结构与公开 API 签名，必要时用 `flurry_query_symbol` 检索 sysroot 内置包能力；
2. **契约与阶段确认**：对关键调用点运行 `flurry_query_type` 与 `flurry_query_impls`（含 `why_not`），确认 `error_row`、`effect_row`、`implicit_args` 与 comptime/runtime 阶段；
3. **无痕试探验证**：把候选补丁作为 `overlays` 传入 `flurry_check`、`flurry_inspect_verify` 或 `flurry_eval`，在触碰磁盘之前验证类型、错误行、`Once` 资源流与类型布局；
4. **精准重构与回归**：需要跨文件更名时先以 `flurry_refactor_rename(dry_run: true)` 审阅编辑集再应用，最后运行 `flurry_test` 确认全部测试通过；若遇到陌生错误码则用 `flurry_explain` 查询精确规则与正反例。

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

- **热会话状态（`McpSession`）**：常驻持有 `anar::WorkspaceAnalyzer`、`workspace_root`、`sysroot` 与 `cache_dir`。会话首次请求完成 sysroot（`builtin`、`meta`、`build`、`attrs`、`verification`、`std`；参见 [内置包组织](../code-organization/builtin-packages.md)）与工作区包图的加载后，后续重复调用 `flurry_outline`、`flurry_query_*`、`flurry_refactor_rename` 直接命中内存符号索引与增量文档缓冲，免去进程冷启动开销。
- **磁盘镜像协同**：需要完整 FCU elaboration / verification / codegen 的工具（`flurry_check`、`flurry_inspect_*`、`flurry_test`、`flurry_eval`、`flurry_dump`）直接复用 `cache_dir` 中的零拷贝 `mmap` `.flimg`（FLIM v1）包镜像与增量 CGU/共享库缓存，未改动的上游包与 sysroot 零重编译。
- **磁盘变更同步与失效**：当 Agent 或外部编辑器直接修改磁盘上的 `.fl` 文件或包清单后，热会话在下次工具请求前按文件修改时间/内容哈希增量刷新 `WorkspaceAnalyzer` 中对应的文档快照，保证长生命周期会话不返回过期索引。
- **请求级覆盖隔离**：MCP 工具收到 `overlays` 参数时，在 `WorkspaceAnalyzer` 中采用事务式临时覆盖——调用前保存受影响文档原状态，调用结束（含错误提前返回）后立即恢复或关闭临时缓冲，确保一次试探性 `flurry_check(overlays)` 绝不污染后续无覆盖请求。
- **可测试接口**：`McpServer` 同时提供面向生产进程的 `run_stdio()` 与泛型 `run<R: BufRead, W: Write>(&mut self, reader: &mut R, writer: &mut W)`，便于在单元测试与集成测试中直接以内存缓冲区驱动完整 JSON-RPC 生命周期、错误码路径、overlay 隔离与全部 16 个工具调用。

---

## 7. 分阶段实施路线与兼容性说明

### 7.1 分阶段实施路线

本提案按四个纵向可验收阶段推进，每个阶段均对应真实 CLI 入口与端到端回归用例：

1. **阶段 1 — 结构化诊断、新版测试输出与错误百科**
   - 在 `compiler/diagnostic/src/structured.rs` 新增 `StructuredDiagnostic` / `StructuredSpan` / `StructuredLabel` / `StructuredSuggestion` 与 `DiagnosticContext::structured_diagnostics()`，保持全部既有诊断 API 向后兼容；
   - 在 `compiler/luna/src/agent/{format.rs, test_render.rs, explain.rs}` 实现统一 `OutputFormat`（`text|json|jsonl|concise`）、新版 `luna test` 四模式渲染与 `luna explain` 错误码百科；
   - 将全局 `--format`、`--max-diagnostics`、`--no-ansi`、`--quiet` 接入 `cli` 与 `main.rs`，并全面切换 `luna test` 输出。
   - **验收标准**：所有 `check` / `build` / `test` / `explain` 命令满足流分离与 1-based 坐标契约；旧 S-expression 输出彻底移除。

2. **阶段 2 — 虚拟文件覆盖、API 大纲与语义查询**
   - 实现 `compiler/luna/src/agent/{overlay.rs, outline.rs, query.rs}`，提供 `--overlay` / `--overlay-json`、`luna outline` 与 `luna query symbol|def|refs|impls|type`；
   - 接入 `anar::WorkspaceAnalyzer` 并在 `fcu_driver` 暴露只读 FCU elaboration 快照接口（`prepare_fcu_inspect_snapshot` / `FcuInspectSnapshot`），支撑精确的两相 trait 查询、`--why-not` 诊断与 `source: "fcu_elab" | "hir_fallback"` 降级机制。
   - **验收标准**：overlay 路径逃逸与双 `-` stdin 来源被拒绝，且真实磁盘在覆盖执行后字节级未改动；`query type` 能够区分默认分配器零 `AllocErr` 与自定义分配器 `![AllocErr]`。

3. **阶段 3 — 深度检视、宏展开、精准 Dump、临时求值与语义重构**
   - 实现 `compiler/luna/src/agent/inspect.rs`，接入 `luna inspect item|verify`、`luna expand`、`luna dump --item|--with-deps|--max-lines`、`luna eval` 与 `luna refactor rename`；
   - 结合 Proposal 0009 的 `fcu_iir::fl3::decode` 反解能力完成 LLVM IR / 汇编的函数级精准切片。
   - **验收标准**：`inspect verify` 直接反映 `FnVerificationSummary` 与 `E7xxx` 诊断；`eval` 三模式（`--comptime` / `--layout` / `--runtime`）零工作区污染；`refactor rename` 拒绝非法标识符、关键字与只读 sysroot 符号。

4. **阶段 4 — 原生 `luna mcp` 服务端与常驻缓存**
   - 实现 `compiler/luna/src/mcp/{mod.rs, protocol.rs, tools.rs}`，完成 stdio NDJSON JSON-RPC 2.0 帧处理、协议版本协商、全部 16 个工具注册与 `McpSession` 热缓存；
   - 补充端到端 CLI 与 MCP 协议集成测试（覆盖真实 sysroot、多包工作区、overlay 事务隔离、磁盘更新同步与协议错误路径）。
   - **验收标准**：通过 `McpServer::run` 与子进程 stdio 双向测试验证所有生命周期方法及全部 16 个工具，确保 `stdout` 始终仅输出合法 NDJSON 帧。

### 7.2 兼容性与退役说明

- **BREAKING CHANGE（`luna test` 输出格式）**：正式移除旧版 S-expression 输出 `(test-results ...)` 与 `(test-inventory ...)`。依赖旧文本格式的外部脚本与测试夹具应迁移至 `luna test --format json`（或 `jsonl`），读取稳定的结构化字段，不再对终端人类文本做脆弱正则解析。
- **纯 FCU 边界**：本提案不恢复也不兼容已随旧 NIR 管线退役的命令行入口，历史能力按以下映射统一承接：

  | 已退役旧入口 | 纯 FCU 现行替代 |
  |---|---|
  | `--emit nir` | `luna dump --emit iir`（以及 `llvm` / `asm`） |
  | `--packages-stream-v1` | 纯 FCU 包图驱动与 `luna metadata` |
  | 旧 `interpret` 子命令 | `luna eval --comptime` / `luna eval --runtime` |
  | 旧 `analyze` 子命令 | `luna inspect verify`、`luna query *` 与 `luna mcp` |

- **既有命令兼容**：`luna check`、`build`、`run`、`fmt`、`lsp`、`demangle`、`symbolize`、`init`、`new`、`add`、`tree`、`lock`、`metadata`、`clean` 在未传入新增选项时保持原有默认行为与退出码约定。
- **JSON Schema 演进规则**：所有新增结构化 JSON 输出均携带 `schema_version: 1`。在同一主版本号内允许向对象追加新的可选字段（向后兼容扩展），但不得重命名、删除或改变既有字段的类型与坐标基数（1-based）；若未来引入不兼容字段变更，必须递增 `schema_version`。
