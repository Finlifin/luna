# Flurry & Luna

**Flurry** 是一门面向系统级编程的语言，从语言理论的第一原理出发，在**程序正确性、性能、抽象能力、开发体验与语义健全性**之间寻求统一。**Luna（`luna`）** 是 Flurry 的官方单二进制编译器与开发工具链（使用 Rust 实现），集成了类型检查、编译期求值、资源与纯度验证、原生代码生成、测试运行器、源码格式化器（`luna fmt`）与语言服务器（`luna lsp`）。

---

## 核心特性

- **两级类型论（2LTT）与编译期计算**：通过 `U₁`（编译期宇宙）与 `U₀`（运行时宇宙）统一泛型、类型工厂、属性元数据与元编程。定义端 **Normalization** 与调用端 **Instantiation** 交织推进，尽早暴露约束与契约错误；保留 normal-form 头身份，不随意展开不透明类型应用。
- **阶段化元编程（CMTT）与多层次宏**：在显式类型上下文中组合表达式、模式与分支代码（`<ctx |- T>`），配合模板宏与 AST/PEG 构造宏，以及 `StructBuilder` / `EnumBuilder` 与类型反射，支持编译期结构生成与格式串静态检查。
- **仿射资源安全与内存视图**：默认所有类型满足仿射 `Once` 契约，不隐式授予 `Copy`/`Clone`；支持确定性逆序 `Drop`、部分移出与重新初始化、字段指针、`MemoryView` 与六层运行时纯度（`P0`–`P5`）。容器通过运行时依赖类型参数（`quote .allocator: lift *A`）承载分配器，默认全局分配器零存储开销。
- **分级安全模型（`safe` · `unsafe` · `verified`）**：在同一代码库中并存三个安全等级，通过 `requires`、`ensures`、`assumes`、`decreases` 与自动边界证明实现渐进式形式化保证。
- **原生可选/错误结果与代数效应**：没有标准库 `Option`/`Result` 枚举——原生 `?T` 与错误行 `!E T` / `![E1, E2] T` 拥有独立的高效 ABI 和 `catch`/传播语法；代数效应（`#Eff T`）与直接传递（direct passing）统一处理上下文注入、迭代器、日志与控制流抽象。
- **一等模式匹配与位向量代数**：支持 `match`、`if ... is ... do`、`while ... is ... do`、`let ... else`、分组与定宽枚举、自定义 `case` 视图、决策 DAG 降码以及无移位掩码的 `BitVec<N>` 拼接/切片/回写与超优化。
- **单二进制工具链与增量编译**：`luna` 统一承载前端检查、缓存增量编译（支持持久化上游声明/体缓存与并行检查）、进程内动态加载 `libLLVM` 的原生编译管线、原生/解释测试运行、格式化（`luna fmt`）与 HIR 级 LSP 服务（`luna lsp`）。

---

## 代码一瞥

```flurry
use std.prelude.*;

pure comptime fn status_format(verbose: bool) -> str {
    if verbose {
        "answer = {}, ready = {}"
    } else {
        "answer = {}"
    }
}

fn demo() -> !std.io.IoErr void {
    println("你好，Flurry！")!;
    let answer: u32 = 42;
    println(status_format(false), answer)!;
    println(status_format(true), answer, true)!;
    println("done")
}

fn main() {
    demo()! {
        _ => std.process.abort(),
    };
}
```

上例展示了编译期函数计算格式字符串、`std.fmt.Parse` 在编译期对变参类型与数量进行静态检查、原生错误结果 `!std.io.IoErr void` 的 `!` 传播与 `! { ... }` 错误消去，以及通过 `std.prelude` 调用 Linux 原生格式化输出。

---

## 快速开始

### 环境要求

- **Rust（nightly）**：仓库使用 Rust 2024 edition 及部分 nightly 特性（开发基线见 `Cargo.toml`）。
- **LLVM 工具链（用于原生代码生成）**：运行原生构建与 `luna test` 时，`luna` 会在进程内动态加载系统 `libLLVM`（无额外 Cargo 绑定依赖），并支持回退至 `llvm-as` / `opt` / `llc` 及系统链接器（`clang` / `cc`）。仅运行前端检查（`luna check`）、解释器（`luna interpret`）、`luna fmt` 或 `luna lsp` 不依赖 LLVM。
- **Python 3**（可选）：用于运行 `development/` 下的辅助验证与示例脚本。

### 构建 `luna`

```sh
cargo build --release -p luna
```

或使用仓库封装脚本（默认隔离 Cargo 缓存并遵守自动格式化约定）：

```sh
python3 -B development/cargo.py build --release -p luna
```

### 常用命令

```sh
# 1. 类型检查源码（加载仓库内六个内置包作为 sysroot）
./target/release/luna check development/examples/host-println.fl --sysroot library

# 2. 编译并运行原生可执行程序
./target/release/luna build development/examples/host-println.fl --sysroot library --output /tmp/flurry-demo
/tmp/flurry-demo

# 3. 运行源码内的 test 测试块（默认原生执行，可切 --engine reference）
./target/release/luna test development/examples/sysroot-edited-struct.fl --sysroot library

# 4. 查看各阶段 Lisp S-expression IR 转储
./target/release/luna dump development/examples/host-println.fl --sysroot library --emit ast
./target/release/luna dump development/examples/host-println.fl --sysroot library --emit nir

# 5. 格式化源码与启动 LSP 语言服务器
./target/release/luna fmt --emit stdout development/examples/host-println.fl
./target/release/luna lsp --stdio --sysroot library
```

查看全部子命令与选项：

```sh
./target/release/luna --help
```

| 子命令 | 用途 |
|---|---|
| `check` | 执行完整前端检查（解析、名称解析、HIR、elaboration、comptime、资源与纯度验证） |
| `build` | 构建原生可执行文件，或通过 `--emit object\|bitcode` 输出目标产物 |
| `test` | 运行源码中的 `test` 与 `template test`（支持 `--engine native\|reference`） |
| `interpret` | 使用参考解释器执行运行时入口 |
| `comptime` | 直接调用指定的 `comptime fn` |
| `dump` | 输出 AST、HIR、NIR、IIR、LLVM IR、汇编或合并后的属性元数据 |
| `analyze` | 检查资源状态或文本区域信息 |
| `fmt` | 格式化 Flurry 源码（支持 `flurryfmt.fl` 与 `--%` 局部指令） |
| `lsp` | 启动基于 `stdio` 的 LSP 3.17 语言服务器（由内部 `anar` crate 驱动） |
| `packages` / `serve` | 面向显式多包图与版本化流式协议的批量/驻留编译入口 |
| `clean` | 清理持久化包缓存产物 |

---

## 仓库结构

| 目录 | 说明 |
|---|---|
| [`compiler/`](compiler/) | **31 个 Rust crate** 构成的 `luna` 编译器工作区：词法/解析/宏展开（`lex`、`parse`、`macro_expander`）、HIR 与解析（`vfs`、`resolve`、`hir`、`ast_lowering`）、查询与类型系统（`query`、`middle`、`interface`、`ptc`、`type_resolution`、`elaboration`）、编译期执行与物化（`comptime_*`、`materialization`）、验证与优化（`verification_core`、`program_verification`、`bitvec_opt`、`pattern_automata`）、中间表示与驱动（`nir`、`iir`、`luna`）、格式化器（`fmt`）与内置 LSP 库（`anar`） |
| [`library/`](library/README.md) | **6 个内置 sysroot 包**：`builtin`、`meta`、`build`、`attrs`、`std`、`verification`，以及编译器语言项绑定表 [`language-items.conf`](library/language-items.conf) |
| [`ecosystem/`](ecosystem/README.md) | **27 个官方 Tier-2 薄协议包**（`serialization`、`regex_protocol`、`http`、`async_runtime`、`database`、`crypto`、`tensor_protocol`、`ffi_bridge`、`plugin_abi` 等），定义跨生态共享接口与领域属性契约 |
| [`eco/`](eco/README.md) | 编辑器与语法生态工具：Tree-sitter 语法（[`tree-sitter-flurry`](eco/tree-sitter-flurry/README.md)）与零依赖 VS Code 插件（[`vscode-flurry`](eco/vscode-flurry/README.md)） |
| [`docs/`](docs/README.md) | Flurry 正式语言规范、编译架构、增量查询、DOD 并行化与验证设计文档 |
| [`flurry_tutorial/`](flurry_tutorial/README.md) | **《Flurry 演进手记》**：200 篇循序渐进的系统编程实战教程与可运行示例 |
| [`tests/`](tests/language/README.md) | 独立语言回归测试套件（26 项常规与模板测试） |
| [`development/`](development/README.md) | 编译器开发架构文档、示例程序、回归复现与自动化检查脚本（`check.py`、`library_check.py`、`host_examples.py`、`demo_println.py`） |

---

## 当前实现状态

Flurry 与 `luna` 处于活跃开发阶段，当前主线已打通完整的端到端编译与执行闭环，同时保留清晰的边界与后续路线：

### 已可用能力
- **前端与类型系统**：完整词法/解析/AST lowering/HIR/名称解析、模块与多包依赖、两级孤儿规则与 `impl use` 具名实现挂载、PTC 命题类型约束求解、Trait 两相（`^attrs.comptime_phase` + `comptime impl`）与 `pure comptime trait`、派生策略（`derive fn` / `.use(...)` / 默认派生）、动态接口 `dyn Trait`、运行时依赖类型环境传递。
- **编译期计算与元编程**：`comptime` 字节码/树执行器、值引用 `self` 语义、`meta.List`/`meta.Object`/`StructBuilder`/`EnumBuilder` 与结构体/枚举反射、CMTT 单洞代码构造与生成器、模板宏与 AST/PEG 构造宏、属性求值与合并（`attrs.abi`、`attrs.packed.{byte,bit}`、`attrs.layout.align`、`attrs.mem.volatile`、`attrs.purity.p0..p5`、`attrs.effects.*` 等）。
- **模式匹配与位向量**：定宽枚举、分组枚举、自定义 `case` 视图、`StableListPatternView`、基于 `pattern_automata` 的决策 DAG 降码、`BitVec<N>` 拼接/切片/回写与 `bitvec_opt` 优化。
- **资源、纯度与原生后端**：仿射 `Once`/`Drop` 清理检查、部分移出/重初始化、六层纯度检查（`P0`–`P5`）、基础 `requires`/`ensures`/`assumes`/`decreases` 验证、代数效应（含 direct passing 与内联效应迭代）、持久化增量缓存与进程内 `libLLVM` 原生代码生成（含 O0/O3 优化与 C ABI 导出）。
- **内置包与工具链**：六包 sysroot 均可加载编译；`std` 在 x86_64 Linux 上提供运行时依赖分配器体系（`DefaultAllocator`、`FixedBufferAllocator`、`ArenaAllocator`）、`Box`/`Vec`/`VecDeque`/`HashMap`/`HashSet`/`String`、编译期校验格式化 `std.fmt`、`std.io`/`std.fs`/`std.time`/`std.process`/`std.sync`/`std.net`/`std.runtime`；配套 `luna fmt`、`luna lsp`、Tree-sitter 语法与 VS Code 插件。

### 尚未实现 / 演进中
- 语法与验证：`where outcomes`、分离逻辑 `predicate` / `comptime predicate`、`&r T` 可达性限定类型、顶层 `union`、`.dst true` 变长位枚举、`String.as_str()` 可达性视图、`verification` 高级证明库。
- 效应与并发：`async` 效应处理臂与 `await` 降码、`atomic` STM 块、`let h handles Cap` 句柄绑定、通用栈池 `.use(pool)` 与 OS 线程/socket/futex 系统调用后端。
- 类型与元编程：任意位宽整数（如 `u5`/`u6`）、符号位宽 `BitVec<N>`、字符串插值、开放实现视图绑定 `.as(Trait)<...>`、CMTT 成对定向检查、`meta.runtime` 宿主调用以及跨平台（macOS/Windows）宿主运行时。

---

## 文档与学习路径

- **语言规范入口**：[docs/README.md](docs/README.md)（从 [语言愿景与定位](docs/introduction.md) 开始）
- **200 篇实战教程**：[flurry_tutorial/README.md](flurry_tutorial/README.md)（教学材料，语义权威以 `docs/` 为准）
- **内置包与标准库说明**：[library/README.md](library/README.md) · [六包源码组织](library/STRUCTURE.md)
- **官方生态协议与编辑器工具**：[ecosystem/README.md](ecosystem/README.md) · [eco/README.md](eco/README.md)
- **编译器实现设计与协作协议**：[development/README.md](development/README.md) · [AGENTS.md](AGENTS.md)

---

## 许可证与致谢

本项目采用 **Mozilla Public License Version 2.0 (MPL-2.0)** 许可，详见 [LICENSE](LICENSE)。

关于编译器、标准库与基础设施包中涉及的第三方依赖、外部规范/ABI 绑定、衍生数据表以及公开算法与论文来源，详见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。
