# Flurry (`luna`) 编译器与 `docs/` 权威设计对齐度与偏离实况评估报告（2026-10-30 基线）

- **评估时间基线**：`2026-10-30 13:10+08:00`（分支 `dev`，评估覆盖至提交 `4119faeb` 及当前工作区只读状态）
- **评估范围与定性声明**：本报告严格遵照评估边界，**仅对当前编译器（`compiler/`）与内置包（`library/`）的真实实现状态同 `docs/` 正式文档及 `AGENTS.md` 已确认语言语义契约之间的符合度、近期演进实效与现存设计偏离进行客观取证评估，不包含任何修改建议、重构方案或演进路线规划**。
- **语义权威基准**：`AGENTS.md`（§1、§3、§5）及 `docs/` 现行正式规范（`docs/comptime/*`、`docs/type/*`、`docs/functions/*`、`docs/cmtt/*`、`docs/compilation/*`、`docs/code-organization/builtin-packages.md`、`docs/macro/*`）；明确排除 `flurry_tutorial/` 与 `docs/OLD-2024/`。

---

## 第 1 章：总体评估摘要与全仓实现-设计对齐度总览（2026-10-30 基线）

### 1.1 评估基线与过去 15 小时（85+ 提交）代码变更实况

自前次评估基线（`2026-10-29 22:00`）至本次评估时点（`2026-10-30 13:10`），`dev` 分支在约 15 小时内合入了 **87 个提交**，涉及 **203 个文件变更（新增 `29,785` 行、删除 `4,424` 行，净增超过 `2.53` 万行代码）**。全仓 Rust 代码总规模由 **672,784 行** 增长至 **695,544 行**（其中 `src/` 实现代码 `345,181` 行，`tests/` 测试代码 `350,363` 行），外加 `library/` 下六个内置包共 36 个 `.fl` 源文件、**3,676 行 Flurry 源码**。

从实际落地的代码证据来看，这批密集提交在四个局部方向上显著改变了昨日的实现面貌：
1. **`comptime_compiler` 从空壳变为线性指令降级器**：`compiler/comptime_compiler` 由昨日的 **14 行 `cargo new` 模板** 扩展为 **3,403 行实现代码（含 729 行测试，共 4,132 行）**，定义了包含 71 个变体的虚拟寄存器指令集 `Op`，并在 `comptime_interpretor` 内接入了显式堆激活栈 `Vec<StackEntry>`（同时 `comptime_interpretor/src/` 自身也由 `31,896` 行膨胀至 **`42,167` 行**，单日净增 `10,271` 行）。
2. **`Tuple` 与 `meta.List` 的公开绑定及范式可调用类型对齐**：`library/builtin/types/tuple.fl` 与 `library/meta/lib.fl` 中原先用无限自递归伪造的假函数体已被移除，改为绑定至 `.Tuple'builtin` 与 `.List'builtin`；`nir` 新增一等范式可调用类型描述符 `Term::NormalFormFunction(Box<Term>, Option<usize>)`，移除了专门的范式参数分类 `normal_forms::Kind::TypeList`（统一归入 `Kind::Value`），并支持了局部动态范式可调用值在调用期的不透明应用（`normal-form-apply`）。
3. **普通范式头的候选实参推断放开**：`compiler/type_resolution/src/matching.rs:525-553` 中的 `decompose` 移除了 `is_tuple_head || is_list_inference_head` 的门禁与单参数限制，对所有 `Sort::Type` 的同名同元数 `Term::NormalForm` 统一开放按位语法候选提议（同时保留原始等式证明义务，不赋予单射性或函数体展开）。
4. **编译期依赖参数域（Completed Parameter Domains）跨层贯通**：通过 `nir::DeclarationSubstitution::bounded`（`compiler/nir/src/nominal_parameters.rs:76-256`）及约 20 个配套提交，解决了声明形如 `<T: Type, index: T>` 在代入 `T = Type` 后 `index` 的语义域从 `Sort::ComptimeValue` 翻转为 `Sort::Type` 时的固定 `Sort` 报错问题，贯通了名义布局、范式输入、Trait `impl` 匹配重放、关联项、CMTT `quote` 模板、枚举负载推断与普通泛型调用推断。

然而，当透过表层提交深入审查各 crate 的底层数据结构、控制流路径与边界行为时，可以清晰地观察到一个核心事实：**当前实现仍然处于“在保留原有特判 IR 与树遍历解释器骨架的前提下，向外叠加平行的线性指令层与分轮补丁层”的混合过渡状态；距离 `docs/` 所设计的“正交通用编译期虚拟机 + 统一两层驻留类型表示 + 局部依赖挂起与增量查询交织体系”依然存在根本性的结构偏离**。具体体现为以下六项核心实证结论：

1. **字节码层并非基于 `IIR` 的统一 VM，而是 `nir::Expr` 子集编译 + 43 种节点整函数回退 + 特判指令集的混合体**：
   `comptime_compiler` 完全不消费 `docs/compilation/iir-and-codegen.md` 规定的 `IIR`，而是直接编译 `nir::program::Expr` 与 `NormalFormArgument`；一旦求值涉及 `IIR` 执行图（`self.graph.is_some()`）、效应环境或清理调度，字节码路径即被整体禁用（`bytecode.rs:392-397`）。在 `nir::program::ExprKind` 的 **103 个变体**中，`comptime_compiler` 仅支持 **60 个**（且多处带附加条件或直接把未编译的 `Arc<Expr>` / `Arc<Pattern>` 塞进指令载荷），其余 **43 个变体**（包括**所有 `TraitMethod` 调用、所有 `Closure` 闭包字面量、动态范式可调用应用、全部 10 种 `BitVec` 运算、全部 9 类反射与 `BuildStruct`/`BuildEnum`、全部 6 种指针操作及全部 5 种代数效应操作**）均返回 `Err(Error::Unsupported)`，导致整个外围函数体静默回退至宿主 Rust 调用栈递归的 `self.eval` 树遍历器。更关键的是，`Op` 的 71 条指令把 `List`（12 条专用指令）、`Object`（6 条专用指令）、`NormalType`（11 条专用指令）、`Tuple`（专用指令）重新硬编码进了字节码 ISA 本身。
2. **激活栈“挂起（Suspend）”纯属单次 VM 运行内部的同步栈帧切换，零跨阶段 Elaboration 挂起能力，且调用深度硬锁死在 64 层**：
   新增的 `Progress::{Suspended, Call, Default, TypeInputPlan}` 全部在 `comptime_interpretor/src/invocation.rs:191-356` 的同一个同步 `while !stack.is_empty()` 循环内就地消费，**没有任何向 `elaboration` 让出控制权以等待未完成声明、未决推断元变量或 Trait 候选的机制**——遇到 `AbstractValue` 或 `ContractOutcome::Unknown` 时直接报错终止并将栈帧标为 `terminal = true` 丢弃。同时，`Interpreter::with_assumptions`（`lib.rs:1706`）强制执行 `budget.depth = budget.depth.min(64)`，连纯堆激活栈上的字节码递归在深度达到 **64 层**时也会触发 `DepthExhausted` 硬失败；且每次顶层编译期查询都会从头全包验证并重建整套 `Interpreter` 世界哈希表（`luna/src/invocation.rs:180-200`），使挂在单次 `Interpreter` 实例上的 `CodeCache` 随查询返回即被销毁。
3. **`Tuple` 与 `meta.List<Type>` 虽然统一了表层常量绑定与 `Kind::Value` 标签，但底层 `Term`/`Value` 双轨割裂、封闭白名单 `Role` 与第二套语法树 `NormalFormArgument` 原封未动**：
   在 `nir::Term`（44 个变体）与解释器 `Value` 中，`meta.List<Type>` 依然独占 `Term::TypeListValue` / `Term::TypeListConcat` 与 `Value::TypeList`，而 `meta.List<T>`（`T != Type`）被明文禁止进入同一表示、继续借壳伪装在 `Term::NominalValue` 中；`nir::normal_forms::Role::{Opaque, Tuple, TypeList}` 依然存在，`supported_input_type_with_collections_in`（`normal_forms.rs:179-304`）仍以 `_ => return false` 拒绝任何用户自定义 `NormalForm`（`Role::Opaque`）作为另一个 `NormalForm` 的值参数类型；第二套迷你语法树 `NormalFormArgument` 不仅未被消除，反而进一步扩散进 `comptime_compiler`，且 `staged_bytecode.rs:155` 与 `normal_inputs.rs:84-115` 仍在将宿主内存引用强转为裸指针整数 `input as *const A as usize` 充当查找键；`list.append` 虽加入了字节码原地扩容融合，但因单次调用仍执行 **8 趟 `O(N)` 全列表校验扫描**并按当前长度扣减 VM 步数预算，循环追加 `K` 个元素的实测时间与步数预算复杂度依然是 **`O(K^2)`**。
4. **两层类型驻留核心（`TypeInterner` / `TypeCore` / `TypeRef`）在生产代码中依旧“零引用”，运行时依赖类型与符号位宽 `BitVec<N>` 未落地**：
   `compiler/nir/src/types.rs:1518-1713` 定义的 `TypeCore`、`TypeRef` 与 `TypeInterner` 在整个工作区生产代码中依然 **0 次被调用**，`EnvironmentPlan` 全仓 **0 次出现**；`Term::Runtime(RuntimeId)` 从未对任何用户运行时依赖类型构造（所有引用运行时参数的类型标注或子句均被前端直接报错拒绝）；`Primitive::BitVec(usize)` 仍以宿主常数 `usize` 存储位宽，任何未实例化函数签名、结构体字段或 Trait `impl` 中的符号位宽 `BitVec<N>` 均在类型形成边界报错。
5. **PTC 求解器仅实现规范 19 类原子中的 4 类（部分子集），Elaboration 多套求值器并存且增量 Query 在 HIR 后彻底断联**：
   对照 `docs/type/propositional-constraints/atoms.md` 的 19 类规范原子（`A01`–`A19`）与 11 个理论求解器，`compiler/ptc` 仅实现 4 个原子变体（受限 `Sort::Type` 的 `TypeEqual`、9 种分类的 `Kind`、仅做同余桩且模型验证恒返 `Unknown` 的 `Trait`、以及双变量差分逻辑 `IntLe`），其余 **15 类规范原子完全缺席**。同时，`middle::Db`（Salsa 查询库）全库**有且仅有唯一一条无参查询 `hir_package`**，`query/src/lib.rs:19-22` 明确记载无依赖图与无增量失效。
6. **编译期指针与运行时 `Copy`/`Drop` 耦合仍在解释器存活，内置包存在多处重复 `.symbol'builtin` 绑定及跨层回退断层**：
   `comptime_interpretor` 仍保留并执行 `Value::Pointer` 与全部 6 种编译期指针指令，且 `luna/src/invocation.rs:145-193` 每次编译期调用仍注入运行时 `Copy`/`Drop` 证明回调；`library/` 中 `builtin/protocols/traits.fl`、`builtin/text_impl/bytes.fl`、`attrs` 与 `build` 存在多处越出集中绑定层重复绑定 `.symbol'builtin` 的情况；`meta` 中的 `ComptimeOptionalOps` / `ComptimeErrorResultOps` 因基于 Trait 方法分派与闭包回调，在当前不支持 `TraitMethod` 与 `Closure` 的 `comptime_compiler` 中 **100% 触发整函数回退至树遍历解释器**；构造宏与模板宏尚未实现，`library/std` 仍为 10 行重导出空壳。

---

### 1.2 全仓代码规模实测与工程拓扑（2026-10-30 实测）

以下为当前工作区 `compiler/` 下全部 30 个 Rust crate 与 `library/` 下全部 6 个内置包的精确行数统计（按实现代码 `src/` 规模降序排列）：

| 子系统 / Crate 或内置包 | `src/` 实现行数 | `tests/` 测试行数 | 总行数 | 对比昨日（10-29）增量 | 当前实际承担职责与设计定位核查 |
|---|---:|---:|---:|---:|---|
| `compiler/elaboration` | 98,700 | 10,909 | 109,609 | +3,100+ | 单体巨型前端语义中心：内含类型检查、名称/模块/协议接入、5 套平行求值/折叠逻辑、CMTT、模板克隆与派生展开 |
| `compiler/program_verification` | 68,090 | 415 | 68,505 | +350+ | 移动语义、初始化、内存视图、可达性与资源清理验证（同时被反向接入编译期指针复制许可检查） |
| `compiler/comptime_interpretor` | 42,167 | 10,367 | 52,534 | **+10,638** | 宿主栈递归 `nir::Expr`/`iir` 树遍历解释器 + 新嵌的同步线性字节码执行器与范式/名义输入状态机 |
| `compiler/luna` | 28,269 | 273,160 | 301,429 | +5,900+ | 单二进制驱动 CLI、包加载、协议选择器、编译期调用桥接、记忆化包装、LLVM 宿主降码桥接与主集成测试集 |
| `compiler/nir` | 24,333 | 20,216 | 44,549 | +1,600+ | Normalized IR：44 变体 `Term`、103 变体 `ExprKind`、范式元数据、`DeclarationSubstitution` 及**零生产引用的 `TypeInterner`** |
| `compiler/type_resolution` | 13,013 | 12,806 | 25,819 | +1,900+ | 类型匹配 `matching`、调用 `Scheme` 分轮推断、Trait `impl` 适用性求解、关联类型与 Capability 路由 |
| `compiler/iir` | 10,337 | 2,516 | 12,853 | +320+ | 具体实例高级中间表示、阶段化折叠与 IIR 执行图（未作为 `comptime_compiler` 的输入源） |
| `compiler/materialization` | 7,627 | 207 | 7,834 | +280+ | 单态化、编译期实参特化与运行时实例物化 |
| `compiler/ast_lowering` | 7,552 | 0 | 7,552 | ~0 | AST 至 HIR 降级（也是唯一接入 `middle::Db` 查询表的阶段） |
| `compiler/verification_core` | 7,260 | 4,599 | 11,859 | ~0 | 程序验证核心规格与辅助证明结构 |
| `compiler/parse` | 7,024 | 2,443 | 9,467 | +60+ | 语法解析器（已支持范式可调用类型语法，未实现构造宏与模板宏语法） |
| `compiler/hir` | 5,841 | 4,534 | 10,375 | +50+ | 高级语法语义树与 Arena 存储 |
| `compiler/resolve` | 4,138 | 935 | 5,073 | ~0 | 早期作用域、模块路径与默认 Prelude 通配导入解析 |
| `compiler/comptime_compiler` | 3,403 | 729 | 4,132 | **+4,118** | **昨夜新建**：从 `nir::Expr` / `NormalFormArgument` 到 71 种线性虚拟寄存器指令 `Op` 的有界降级器（覆盖 60/103 种 `ExprKind`） |
| `compiler/ptc` | 3,301 | 2,528 | 5,829 | ~0 | 命题类型约束求解器（仅 4 类原子变体与递归 DPLL + 双变量差分图） |
| `compiler/ast` | 2,902 | 188 | 3,090 | +40+ | 抽象语法树节点定义 |
| `compiler/comptime_runtime` | 2,144 | 2,313 | 4,457 | ~0 | 编译期任意精度整数 `Integer`、十进制 `DecimalValue`、`BitVec` 与 `Object` 基础值容器 |
| `compiler/lex` | 1,779 | 483 | 2,262 | ~0 | 词法分析器（残留旧版 `' { ... }` 的 `TokenKind::MacroContent`，未接入现行宏规范） |
| `compiler/codegen` | 1,287 | 0 | 1,287 | ~0 | 底层代码生成辅助层 |
| `compiler/middle` | 1,225 | 0 | 1,225 | ~0 | Salsa 数据库封装 `Db`，仅注册单条 `hir_package` 查询，自带另一套未与 NIR 统一的旧 `ty::TyKind` 原型 |
| `compiler/intrinsic` | 682 | 430 | 1,112 | ~0 | 宿主数学/位运算 LLVM Intrinsic 元数据契约 |
| `compiler/diagnostic` | 699 | 0 | 699 | ~0 | 诊断渲染基础设施 |
| `compiler/mir_build` / `typeck` / `mir` / `interface` | 2,052 | 0 | 2,052 | ~0 | 早期遗留骨架 crate（`mir_build` 652、`typeck` 622、`mir` 469、`interface` 309），不在主线 NIR→IIR 编译路径上 |
| `compiler/query` | 572 | 156 | 728 | ~0 | 通用查询缓存栈封装（无依赖图、无增量失效，`DepNode` 为空占位） |
| `compiler/comptime_executor` | 258 | 429 | 687 | ~0 | 仅为一个容量 4,096 的 `Sort::Type` 记忆化哈希表包装器，`set_scope` 变更即清空全表，无执行引擎 |
| `compiler/symbol` / `vfs` | 526 | 0 | 526 | ~0 | 符号驻留与虚拟文件系统基础层 |
| **Rust 编译器合计（30 Crates）** | **345,181** | **350,363** | **695,544** | **+22,760** | — |
| `library/builtin`（16 个 `.fl`） | 2,026 | — | 2,026 | ~+40 | 原始类型别名、`Tuple` 绑定、算术/比较/哈希/资源/迭代器协议、`OptionalOps`/`ErrorResultOps`、`math` LLVM 包装 |
| `library/meta`（11 个 `.fl`） | 1,544 | — | 1,544 | ~+50 | `List` 绑定、`Object`/`List`/`Integer` 操作、`ComptimeOptionalOps`/`ComptimeErrorResultOps`、7 项结构反射、`StructBuilder`/`EnumBuilder`、编译期标量数学 |
| `library/build`（4 个 `.fl`） | 70 | — | 70 | ~0 | `mode`、`target`、`package_metadata` 构建信息只读绑定 |
| `library/attrs`（3 个 `.fl`） | 24 | — | 24 | ~0 | `abi` 与 `comptime_phase` 两个属性 Object 构造器 |
| `library/std`（1 个 `.fl`） | 10 | — | 10 | 0 | 仅重导出 `builtin.*`；`String`、`mem`、集合与 I/O 全空 |
| `library/verification`（1 个 `.fl`） | 2 | — | 2 | 0 | 预留空包（按既有决定暂缓高级验证库内容） |
| **Flurry 内置包合计（6 Packages）** | **3,676** | — | **3,676** | — | — |

从上述拓扑可以直接观察到两个显著的结构失衡现象：
- **其一，执行栈重心未发生实质转移，反而形成双轨叠加膨胀**：`comptime_compiler` 新增了 3,403 行线性指令降级代码，但本应向轻量字节码虚拟机收敛的 `comptime_interpretor` 非但没有缩减一行旧树遍历器代码，反而单日暴涨 **10,271 行**（达到 42,167 行），内部同时维护着递归 `nir::Expr` 树求值器、`iir` 图解释器、线性字节码解释器、以及用于范式/名义类型输入分阶段求值的多套状态机（`normal_inputs`、`normal_plan`、`nominal_inputs`、`nominal_plan`、`staged_bytecode`）；而名义上的执行器 crate `comptime_executor` 依然停留在 258 行的简单哈希表包装层。
- **其二，遗留平行骨架与未接线基础设施长期并存**：工作区中既有早期遗留的 `middle::ty`、`typeck`、`mir`、`mir_build` 骨架，又有在 `nir/src/types.rs` 中完整编写并配有单元测试、但在生产管线中**零次引用**的 `TypeInterner` / `TypeCore` / `TypeRef`，以及在 `query` / `middle` 中搭好架子却只挂了唯一一个 `hir_package` 入口的 Salsa 数据库。

---

### 1.3 十二大核心子系统设计对齐与偏离全景矩阵（2026-10-30）

下表将 `docs/` 与 `AGENTS.md` 中的十二项核心架构契约与今日（`2026-10-30`）源码的实际落地状态逐一对照：

| 编号 | 权威设计维度（规范来源） | 权威设计契约核心要求 | 2026-10-30 当前真实实现状态 | 相比 10-29 的实际变化 | 当前偏离等级 |
|---|---|---|---|---|---|
| **D01** | **Comptime 引擎字节码载体**<br>(`docs/comptime/purity-and-normal-form.md`, `staging-and-freezing.md`) | 独立 `comptime fn` 降为引擎字节码执行，与就地 `interpretation` 保持严格一致的完整语言语义；输入/返回/诊断接入 query 图。 | `comptime_compiler`（3,403 行）直接从 `nir::Expr` 编译 60/103 种节点至 71 种特化 `Op`（多条指令内嵌未编译 `Arc<Expr>`）；其余 43 种节点（含 Trait 方法、闭包、`BitVec`、反射、构建器等）及所有 `IIR` 场景整函数静默回退至树遍历 `self.eval`。 | 从 14 行空壳推进至覆盖基础控制流、标量、记录/枚举与部分 `List`/`Object` 的第一阶段线性指令层。 | **高偏离**<br>（子集覆盖 + 特化指令 + 树回退双轨） |
| **D02** | **显式帧、跨阶段暂停与世界复用**<br>(`docs/compilation/local-dependencies.md`, `staging-and-freezing.md`) | 显式执行帧在宿主 query / 局部依赖受阻时保存进度，恢复时不重放已完成副作用；调用栈不依赖宿主线程栈，包级编译码稳定复用。 | `run_executions` 拥有堆上 `Vec<StackEntry>`，但所有“挂起”均为单次 VM 内部同步推栈，**无法向 Elaboration 挂起**（遇未决抽象值/契约直接报错丢弃）；调用深度硬截断在 **64 层**；每次顶层调用新建 `Interpreter` 全量扫包重建 15+ 张世界表并销毁 `CodeCache`。 | 新增单次调用内部的堆激活栈与默认参数/NF 输入计划帧切换，但未打通跨调用世界复用与跨阶段挂起。 | **高偏离**<br>（仅限 VM 内部同步切换 + 每次全包重建） |
| **D03** | **Tuple 与 `meta.List` 绑定及范式函数身份**<br>(`AGENTS.md` §5, `purity-and-normal-form.md`) | `Tuple` 与 `meta.List` 通过 `.Tuple'builtin` / `.List'builtin` 集中绑定，不伪造递归源码体，不展开范式头，具备普通可调用身份与别名/传参能力。 | `tuple.fl` 与 `meta/lib.fl` 已改为 `.Tuple'builtin` / `.List'builtin` 常量绑定；新增 `Term::NormalFormFunction` 与 `BuiltinCallable`，支持常量别名与调用期动态 NF 应用（但动态变参收集硬编码生成 `H::List` 且不支持具名实参，且字节码编译器不支持动态 NF 调用）。 | **显著进展**：消除了伪递归源码体，落地了 `NormalFormFunction` 类型描述与基础动态应用。 | **中低偏离**<br>（表层绑定已对齐，动态路由与字节码尚缺） |
| **D04** | **NF 参数值通用性与底层表示统一**<br>(`AGENTS.md` §5, `purity-and-normal-form.md`) | NF 参数按声明签名接收任意普通 comptime 值；`meta.List<Type>` 与 `meta.List<bool>` 及用户类型遵循同一值表示、绑定与准入规则，无特权分类。 | 虽删去了 `Kind::TypeList`，但 `Term::TypeListValue`/`TypeListConcat` 与 `Value::TypeList` 仍专供 `List<Type>`，而 `List<T != Type>` 被禁止进入该表示并借壳 `Term::NominalValue`；`Role::{Opaque, Tuple, TypeList}` 仍在，`supported_input_type` 拒绝一切用户自定义 `NormalForm` 作为 NF 值参数域；`NormalFormArgument` 第二套语法树与裸指针 `as usize` 键仍在；`H::List` 13 处硬编码锁定 `meta.List`。 | 移除了 `Kind::TypeList` 参数标签，打通了 `<T: Type, xs: List<T>>` 双态实例化，但底层表示与准入白名单未解除。 | **严重偏离**<br>（底层双轨值表示 + 封闭白名单 + 第二套语法树） |
| **D05** | **类型推断与实现选择中的范式对称性**<br>(`docs/type/substitution-inference.md`, `AGENTS.md` §5) | 类型匹配、候选提议与同余求解按通用范式头身份与参数规则运作，不为内置 `Tuple`/`List` 设专属推断特权或歧视用户范式头。 | `matching::decompose` 已对所有 `Sort::Type` `NormalForm` 统一开放按位候选提议；但 `decompose` 无法分解 `NominalValue`/`TupleValue`/`TypeListConcat`（导致收集 `List<T != Type>` 的变参 NF 头仍逊于 `List<Type>`），且 `calls.rs`、`applicability.rs`（`eligible_shape`）与 `ptc` 仍保留多处 `is_tuple_head`/`is_list_type` 专属分支。 | **显著改善**：修复了 `matching::decompose` 中阻塞用户多参 NF 头推断的最核心特判。 | **中度偏离**<br>（核心匹配已放开，值分解与外围特权仍存） |
| **D06** | **两层类型表示（`TypeCore` + `TypeRef`）**<br>(`docs/compilation/runtime-dependent-types.md`, `AGENTS.md` §5) | 底层为可 intern 的不可变带洞结构 `TypeCore`，引用端用 `TypeRef(core, substitution)` 与 `EnvironmentPlan` 解释依赖；共享 core 不等于完整类型相等。 | `nir/src/types.rs` 中的 `TypeCore`、`TypeRef` 与 `TypeInterner` 在全仓生产代码中 **0 引用**；`EnvironmentPlan` **0 实现**；全编译器直接深拷贝传递 44 变体 `Term` 树；`Value -> Term` 冻结与 `list.append` 存在多重 `O(N)` 重复全树扫描（循环 `append` 实测 `O(K^2)`）。 | 无变化（生产代码仍完全未接线）。 | **严重偏离**<br>（原型孤立未接线，全链路裸传深拷贝 `Term`） |
| **D07** | **编译期依赖域与运行时依赖类型**<br>(`docs/type/2-level-type.md`, `runtime-dependent-type.md`) | 同时支持编译期依赖望远镜与携带 `RuntimeId` 身份及环境交付计划的运行时依赖类型（`quote ... : lift T`）。 | 今日通过 `DeclarationSubstitution::bounded` 与分轮 `domain_staging` 贯通了编译期依赖域 `<T: Type, x: T>`（受限于纯语法 `Term` 判断与固定 `Sort` 元变量分轮屏障）；但**运行时依赖类型几乎完全未实现**（无 `lift` 语法，`Term::Runtime` 对用户代码 0 构造，类型中引用运行时参数一律报错）。 | **编译期依赖域大幅推进**；运行时依赖类型无变化。 | **高偏离**<br>（编译期依赖域基本成型，运行时依赖类型空白） |
| **D08** | **符号化 `BitVec<N>` 与渐进依赖类型**<br>(`docs/program-synthesis/bitvec-algebra.md`, `comptime-gradual-dependent-type.md`) | `BitVec` 支持符号位宽代数与切片/拼接约束验证；渐进依赖类型（`Any`/`any`/`defer`）遵循统一两阶段冻结与实例化语义。 | `Primitive::BitVec(usize)` 锁死常数位宽，未实例化签名/结构体中写 `BitVec<N>` 直接报错；`open_functions.rs` 仍靠 40 行封闭语法白名单 `describable_open_type` 过滤开放类型表达式。 | 无实质变化。 | **高偏离**<br>（常数位宽硬编码 + 开放类型语法白名单） |
| **D09** | **PTC 命题类型约束求解器**<br>(`docs/type/propositional-constraints/{atoms,theory-solvers}.md`) | 19 类规范原子（`A01`–`A19`）与 11 个理论求解器协同（EUF、TYPE、MATCH、TRAIT、LAYOUT、INT、SEQ、ROW、BV、PRED、量化层），严格区分 Unknown 原因。 | `compiler/ptc` 仅 4 个 `Atom` 变体（仅限 `Sort::Type` 的 `TypeEqual`、9/21 种 `Kind`、同余桩 `Trait`、双变量差分 `IntLe`），**15 类规范原子完全缺失**；无 CDCL 回退栈（每次理论检查从头重建 Union-Find）。 | 无变化。 | **严重偏离**<br>（仅实现约 20% 规范原子与基础理论子集） |
| **D10** | **Elaboration 局部调度与增量 Query**<br>(`docs/compilation/{elaboration,local-dependencies,incremental-queries}.md`) | 局部 `Goal`/`WaitTicket`/`Blocked` 暂停子工作推进兄弟生产者；持久 Query 记录细粒度依赖，仅改函数体不重检下游调用者。 | Elaboration 内部仍并存主 `Checker`、`open_functions`、`cmtt/generators`、`PartialStagedValue`、`known_patterns` 五套求值/检查逻辑；`middle::Db` 仅 1 条无参 `hir_package` 查询，HIR 之后无任何增量依赖图；模板与派生整包 `clone()` `hir::Package`。 | 无结构性变化。 | **严重偏离**<br>（五套局部求值器并存，HIR 后零增量查询） |
| **D11** | **Comptime 值引用模型、CMTT 与宏系统**<br>(`AGENTS.md` §5, `docs/cmtt/*`, `docs/macro/*`) | Comptime 无指针、`self` 采用纯净值引用且不依赖运行时 `Copy`/`Clone`；完备 CMTT `quote`/反射/构建器；提供四级构造宏与词法模板宏。 | 已为参数 0（`self`）实现 `Value::ComptimeReference`，但 `Value::Pointer` 及 6 种指针操作仍在编译期存活，且每次调用仍注入运行时 `Copy`/`Drop` 检查；`StructBuilder`/`EnumBuilder` 已改为直接值引用构建器（仅限无参具体类型且回退树解释）；CMTT 局部非闭合动态 `Type` 仍受限；反射仅 7 项结构查询；**构造宏与模板宏零实现**。 | 新增字节码 `self` 值引用传递、CMTT 上下文数据方法与 `quote` 声明域特化；旧指针与宏空白未变。 | **中高偏离**<br>（新旧引用模型并存，反射受限，宏系统空白） |
| **D12** | **六大内置包（`library/`）契约与主线能力**<br>(`docs/code-organization/builtin-packages.md`, `AGENTS.md` §3 & §5) | 六包集中建立 `.symbol'builtin` 绑定不重复散落；五个默认 prelude + 显式 `std.prelude`；`?T`/`!E T` 双阶段同名 Trait；`std` 提供 `String`/`mem`/集合/IO。 | 五个默认 prelude、`Tuple`/`List` 绑定、`math` 归入 `builtin` 及 `?T`/`!E T` 双阶段同名 Trait 已落地；但 `traits.fl`/`bytes.fl`/`attrs`/`build` 多处越界重复绑定 `.symbol'builtin`；32 项操作绑定强制无类型 `TyPlaceholder`；`ComptimeOptionalOps` 100% 无法进字节码；`math` 代码在 `builtin` 与 `meta` 双份复制 386 行；`std` 仅 10 行空壳。 | 完成了 `?T`/`!E T` 两阶段 Trait 分离与 `Tuple`/`List` 绑定对齐。 | **中度偏离**<br>（基础协议框架成型，绑定纪律瑕疵与 `std` 空壳并存） |


---

## 第 2 章：Comptime 双执行载体与字节码 VM 实现评估

### 2.1 `docs/` 权威规范中的双执行载体与引擎字节码契约

在 `docs/compilation/staging-and-freezing.md`（§两种执行载体）、`docs/comptime/normalization-and-instantiation.md`（§两种执行载体）、`docs/comptime/purity-and-normal-form.md`（§函数执行、§结果复用与 Eq/Hash、§预算与失败路径）以及 `docs/compilation/iir-and-codegen.md` 中，Flurry 对编译期执行体系规定了清晰的双载体分工与一致性边界：

1. **双执行载体职责与严格语义等价**：
   - `comptime interpretation`：在混合阶段（mixed-stage）场景中就地解释相关 IR（例如普通函数中依赖 `comptime` 参数的局部编译时分支或混合求值）；
   - `comptime invocation`：将独立的 `comptime fn` 降级为 **engine 字节码（engine bytecode）**，在调用时绑定编译期输入并执行字节码，同时将其输入、返回值与诊断信息接入持久 query 依赖图；
   - **语义同一性铁律**：两种载体必须遵守完全相同的阶段、求值顺序、值引用、类型身份与副作用语义；工具链可以对二者配置不同的资源预算，但**“预算差异不定义另一种语言子集”**（`staging-and-freezing.md:49`）。
2. **执行帧与受阻暂停（Suspension）契约**：
   - 依据 `docs/compilation/local-dependencies.md:22` 与 `candidate-solving.md:41, 155`，当编译时工作或关联检查遇到真实待产生的依赖输入时，执行状态需以显式进度保存；任务恢复时从已记录的执行进度继续，**绝不能通过丢弃执行并从头重放来模拟恢复**，更不能重复源程序要求只执行一次的 comptime 副作用或程序化诊断（如 `meta.compilation.err`）。
3. **纯调用复用与缓存边界**：
   - `pure comptime fn` 的 `pure` 是开发者的可信依赖承诺；按作者确认的实现边界，调用结果的记忆化复用当前限定于纯 `Type` 结果（且须保证查询身份、输入依赖及 `Eq`/`Hash` 预算计费的完整性，不缓存不纯执行，不跨未经验证的构建配置/作用域复用，也不因无关局部作用域计数变化而粗暴丢失全部合法条目）。
4. **编译期内存与操作通用性**：
   - `docs/functions/comptime_fn.md` 与 `AGENTS.md` §5 规定编译期不存在源级指针类型或指针解引用/取址运算，方法接收者 `self` 通过值引用语义传递更新，且不要求目标类型实现运行时的 `Copy` 或 `Clone`。

---

### 2.2 `comptime_compiler`（3,403 行）的真实架构评估：IR 层级错位、特化指令集与内嵌 AST 载荷

昨夜的一系列提交将 `compiler/comptime_compiler` 从 14 行空模板扩充为 3,403 行源码（主文件 `compiler/comptime_compiler/src/lib.rs` 共 2,170 行，配合 `lists.rs`、`normal_types.rs`、`objects.rs`、`patterns.rs`、`scalar.rs`、`staged_inputs.rs`、`type_constructors.rs`、`leaf_inputs.rs` 八个子模块），实现了工作表驱动（`Vec<Work<'a>>`，不使用宿主递归）的线性虚拟寄存器指令编译器 `compile` / `compile_staged_input` / `compile_contextual_input`，并按 `AGENTS.md` §5 实现了 Lisp 风格 S-expression `Display`（`(engine-code ...)`）。

对照 `docs/` 的设计契约，当前 `comptime_compiler` 在架构层级与指令集形态上呈现出三项显著偏离：

#### 2.2.1 输入 IR 与 `IIR` 完全脱节，且在 `IIR` 混合派发路径下被整体禁用

- **依赖层级**：`compiler/comptime_compiler/Cargo.toml:7` 仅依赖 `nir`，与 `compiler/iir` 没有任何连接。其三个编译入口（`lib.rs:856-877`）直接接收 `&nir::program::Expr` 与 `&nir::program::NormalFormArgument`。
- **与 `IIR` 执行互斥**：在 `compiler/comptime_interpretor/src/bytecode.rs:392-397` 中，字节码执行准入开关写为：
  ```rust
  pub(crate) fn bytecode_invocation_available(&self) -> bool {
      self.comptime_only
          && self.cleanup_schedule.is_none()
          && self.graph.is_none()
          && self.effect_state.environment.is_empty()
  }
  ```
  而在驱动层 `compiler/luna/src/invocation.rs:87-98, 187-191` 中，只要当前包同时触发 `needs_input_staging(package)` 与 `needs_materialized_dispatch(package)`，驱动便通过 `Interpreter::from_iir_for_comptime` 构造虚拟机，此时 `self.graph`（`Option<iir::ExecutionGraph>`）为 `Some(_)`，直接导致 `bytecode_invocation_available()` 返回 `false`——**整套字节码编译器与字节码执行器在该模式下被 100% 旁路**，所有调用退回 `iir_execution.rs` 与递归树求值 `self.eval`。此外，只要存在清理调度（`cleanup_schedule.is_some()`）或效应处理环境（`!effect_state.environment.is_empty()`），字节码同样被整体禁用。

#### 2.2.2 指令集（71 个 `Op` 变体）将领域特判直接固化为专用字节码

通用的虚拟机字节码通常仅围绕“寄存器读写、控制流跳转、帧调用、通用聚合槽位构造/投影与统一宿主 Intrinsic 调用”设计，使 `Tuple`、`meta.List`、`Object` 与 `Type` 作为普通数据通过通用调用运转。但审视 `compiler/comptime_compiler/src/lib.rs:37-332` 定义的 **71 个 `Op` 变体**，可以发现超过一半的指令是为特定内置容器与范式输入专门定制的胖指令：

| 指令类别 | `Op` 变体数量 | 具体指令明细（`comptime_compiler/src/lib.rs:37-332`） | 结构特征评估 |
|---|---:|---|---|
| **`meta.List` 专用指令** | **12** | `CheckListAppend`, `ListAppend`, `PrepareListIndex`, `CheckIndexedList`, `ListIndex`, `LocalListIndex`, `PrepareList`, `List`, `PrepareListOperation`, `CheckListOperand`, `ListLength`, `ListConcat` | 将单一标准库容器 `meta.List` 的构造、长度、拼接、局部/非局部索引、甚至 `xs = xs ++ suffix` 语法融合硬编码进 VM 一级操作码 |
| **`meta.Object` 专用指令** | **6** | `LocalObjectQuery`, `PrepareObjectAccess`, `ObjectAccess`, `PrepareObject`, `CheckObjectEntry`, `Object` | 将 `Object` 的 5 类查询与 4 类编辑固化为专用操作码，并专门针对 `(receiver, selector)` 二元组输入做局部模式特化 |
| **范式与上下文输入专用指令** | **11** | `TypeInputPlan`, `Stage(staged_inputs::Instruction)`（内含 8 个子指令）, `BeginContextualInput`, `BeginNormalType`, `PrepareNormalInput`, `AppendNormalContainer`, `FinishNormalContainer`, `NormalResult`, `NormalLiteral`, `BindNormalInput`, `FinishNormalType` | 在字节码层完整复制了专门服务于 `NormalFormArgument` 迷你语法树的上下文容器拼接状态机 |
| **结构化 `Type` 构造与判等指令** | **6** | `PrepareTypeConstructor`, `CheckTypeConstructorInput`, `TypeConstructor`, `PrepareTypeEqual`, `TypeDescription`, `TypeEqual` | 为函数类型、可选类型、指针类型、闭包类型与类型判等单独设立操作码 |
| **聚合、可选、错误与位置访问** | **14** | `Tuple`, `MatchPattern`, `NonExhaustiveMatch`, `InvalidControlFlow`, `CommitScope`, `PrepareOptional`, `Optional`, `PrepareError`, `ErrorConvert`, `Variant`, `Record`, `CheckBinding`, `WritePlace`, `Field` | `Tuple` 仍与 `Record`/`Variant` 分列；虚拟寄存器单调递增分配（`registers += 1`，`lib.rs:1008-1010`），无活跃区间分析或寄存器槽复用 |
| **调用、标量与常量** | **12** | `BeginCall`, `CheckCallArgument`, `Reference`, `DefaultArgument`, `StoreCallArgument`, `Invoke`, `PrepareIntrinsic`, `Intrinsic`, `Constant`, `PrepareScalar`, `CheckScalarOperand`, `Scalar` | `Intrinsic` 仅服务于 44 个底层标量数学/位运算，与 `meta`/反射/`List`/`Object` 完全隔离 |
| **作用域与基础控制流** | **10** | `Unit`, `EnterScope`, `LeaveScope`, `Unwind`, `Read`, `Store`, `Not`, `Jump`, `Branch`, `Finish` | 唯一真正与领域无关的寄存器控制核心 |

#### 2.2.3 多条字节码指令仍在内部直接包裹未编译的 `Arc<nir::program::Expr>` / `Arc<Pattern>` 语法树

尽管 `comptime_compiler/src/lib.rs:2` 的模块注释写有 *"opcodes never evaluate trees"*，但在实际指令定义与执行路径中，有 **5 类关键指令直接持有原始 `nir::program::Expr` 或 `nir::program::Pattern` 树节点**：
1. `Op::TypeInputPlan { destination, expression: Arc<Expr> }`（`lib.rs:38-41, 1262-1289`）：凡遇到带执行计划的 `NormalFormType { plan: Some(_) }`、所有 `NominalType` 以及所有 `CheckTypeAlias`，编译器不将其完全降为线性指令，而是把整棵 `nir::Expr` 克隆进 `Arc<Expr>` 塞入指令，在运行期交回 `normal_plan::Frame` / `nominal_plan::Frame` 状态机按树结构逐步拆解（其中若子项无法编译为字节码，在 `normal_plan.rs:252, 263, 271` 与 `nominal_plan.rs:378` 直接调用树遍历 `self.eval`）；
2. `Op::DefaultArgument { call, destination, value: Arc<Expr>, dynamic }`（`lib.rs:263-268, 1088-1096`）：调用点的默认参数表达式以未编译 `Arc<Expr>` 原样挂在指令上，执行到该指令时再临时尝试编译或回退 `self.eval`；
3. `Op::Constant { destination, value: Arc<Expr> }`（`lib.rs:289-292, 1859-1874`）：字面量、`TypeValue`、`ComptimeValue`、`TypeListValue`、`Function` 与 `FunctionInstance` 均整棵克隆 `Expr` 存入指令，执行期由 `bytecode.rs` 委托回树求值函数提取 `Value`；
4. `Op::MatchPattern { destination, value, pattern: Arc<nir::program::Pattern>, bindings }`（`lib.rs:184-189`）：模式本身并未编译为判别跳转决策树，执行期在 `bytecode.rs:1184` 直接回调树解释器的递归函数 `self.match_pattern_with_bindings`（`comptime_interpretor/src/lib.rs:6704-6869`）；
5. `leaf_inputs::Selector::Literal(Arc<Expr>)`（`lib.rs:1442, 1649`）：局部列表索引与对象查询中的字面量选择器同样包裹 `Arc<Expr>`。

---

### 2.3 指令覆盖率与静默回退实测：103 种 `nir::ExprKind` 中 43 种不支持，整函数回退宿主栈 `self.eval`

对 `compiler/nir/src/program.rs:990-1355` 中定义的全部 **103 个 `ExprKind` 变体**与 `comptime_compiler/src/lib.rs:1013-2137` 的模式匹配分支进行逐一核对，实测覆盖率如下：

- **支持编译为字节码的变体：60 / 103 种（58.3%）**，且其中多项带有严格的附加语法条件：
  - **`Call` 调用的严苛准入限制（`lib.rs:1048-1056`）**：
    ```rust
    K::Call { callee, arguments, parameter_bindings }
        if !callee.ty.is_normal_form_callable()
            && matches!(
                callee.kind,
                K::Function(_) | K::FunctionInstance { .. } | K::Local(_)
            ) =>
    ```
    一旦被调表达式（`callee`）是 **Trait 方法（`K::TraitMethod`）**、**闭包字面量（`K::Closure`）**、**阶段化编译期函数实例（`K::ComptimeFunctionInstance`）**、**结构体字段或匿名记录字段投影（`r.callback(...)`）**、**计算表达式返回值（`get_fn()(...)`）**，或是**一等范式可调用类型（`callee.ty.is_normal_form_callable()`，即 `normal-form-apply`）**，`comptime_compiler` 立即落入第 2136 行的 `_ => return Err(Error::Unsupported(source))`！
  - **`And` / `Or` 的类型限制（`lib.rs:2075-2076`）**：仅当 `left.ty == Term::Primitive(Primitive::Bool)` 时编译为短路分支；位向量 `BitVec` 上的按位 `and` / `or` 直接返回 `Error::Unsupported`。
  - **模式匹配的形态限制（`patterns.rs:19-41`）**：拒绝 `Pattern::Then`、拒绝任何嵌套的 `Pattern::Guard`（仅允许 `MatchArm` 或 `LetPattern` 最外层守卫）、拒绝 `Pattern::CodeEvidence`，且模式树 `copy_budget` 超过 `128` 即拒绝。

- **完全不支持、直接触发 `Err(Error::Unsupported)` 的变体：43 / 103 种（41.7%）**：
  1. **多态与高阶调用（5 种）**：`TraitMethod`、`Closure`、`ComptimeFunctionInstance`、`AssociatedValue`、`TemplateEqual`；
  2. **全部编译期反射、元数据、文本/符号查询与定义构建器（9 种，展开子枚举共 15 项操作）**：`BuildMetadata`、`StructFieldTypes`、`StructFieldNames`、`BuildStruct`、`BuildEnum`、`EnumStructure`（5 种枚举反射查询）、`SymbolName`、`TextQuery`（`str`/`Symbol` 字节长度与字节读取 4 种查询）、`EnumName`；
  3. **整数与 Newtype 转换（3 种）**：`ComptimeIntegerConvert`（`meta.bindings.to_usize` 与 `from_usize` 的底层节点！）、`IntegerRepresentation`、`NewtypeConvert`；
  4. **缺失的类型构造节点（2 种）**：`BitVecType`、`TupleType`；
  5. **全部 `BitVec` 与位表示操作（10 种）**：`BitUpdate`、`BitAssign`、`BitIndex`、`BitWindow`、`BitSlice`、`BitConvert`、`BitEqual`、`BitConcat`、`TakeBits`、`Snapshot`；
  6. **全部指针操作（6 种）**：`AddressOf`、`ReadPointer`、`PointerAnonymousField`、`PointerField`、`WritePointer`、`BitWritePointer`；
  7. **全部代数效应操作（5 种）**：`EffectResume`、`EffectHandle`、`EffectRun`、`EffectComputation`、`EffectRequest`；
  8. **程序验证谓词节点（3 种）**：`RequirePredicate`、`EnsurePredicate`、`CheckPredicate`。

**静默整函数回退的连锁效应**：
当函数体内**任意一个子表达式**触碰上述 43 种节点或受限条件（例如：调用了一次 `meta` 标准库里的 `opt.is_some()` / `opt.map(|x| ...)`——同时触发 `TraitMethod` 与 `Closure`；或者调用了 `meta.bindings.to_usize(n)`——触发 `ComptimeIntegerConvert`；或者读取了一次 `str` 字节、`Type.struct_field_names()` 反射或 `StructBuilder.Build()`），`Interpreter::compiled_invocation_code`（`comptime_interpretor/src/bytecode.rs:382`）便捕获 `Error::Unsupported` 并返回 `Ok(None)`，将该函数的缓存记为 `None`，随后在 `comptime_interpretor/src/invocation.rs:120-127` 中**将整个函数体回退到宿主 Rust 线程栈递归的 `self.eval` 树遍历器执行**。这意味着字节码执行器目前仅能覆盖不含任何 Trait 分派、闭包、反射、类型构建、`to_usize` 转换或位运算的纯内联过程式代码片段；`docs/` 中“引擎字节码作为独立 `comptime fn` 统一执行载体”的架构目标远未达成。

---

### 2.4 显式激活栈与“挂起（Suspend）”机制真相评估：仅限单次 VM 内部同步推栈，零跨阶段挂起，且调用深度锁死 64 层

今日多条提交标题使用了“suspend”（如 `suspend default arguments in bytecode calls`、`suspend bytecode for nested normal input plans`、`suspend nominal and alias plans on the VM stack`）。经逐行审查 `compiler/comptime_interpretor/src/invocation.rs:191-356`（`run_executions`）与 `bytecode.rs:6-56, 660-715, 1414-1470, 1625-1635`，其真实控制流边界如下：

1. **所谓“挂起”完全局限于单次 `run_executions` 函数内部的同步子帧压栈，与 Elaboration 零交织**：
   `run_executions` 维护一个局部变量 `let mut stack: Vec<StackEntry<'a>>`，在一个同步阻塞的 `while !stack.is_empty()` 循环内消费四种内部状态切换（`Progress`）：
   - `Progress::Suspended`（`bytecode.rs:54, 1630`）：`resume_frame(code, 1024)` 每执行满 `1024` 条字节码指令就返回一次 `Progress::Suspended`，外层 `while` 循环在下一轮迭代中**立刻对同一个栈顶帧再次调用 `resume_frame(code, 1024)`**（纯粹的内部步数分片循环，并未向任何外部调度器让出控制权）；
   - `Progress::Call` / `Progress::Default` / `Progress::TypeInputPlan`：当父字节码帧执行到 `Op::Invoke`、`Op::DefaultArgument` 或 `Op::TypeInputPlan` 时，将父帧的 `frame.waiting` 设为对应槽位标记并留在 `stack` 下层，接着把被调函数帧、默认实参帧或 `normal_plan::Frame` / `nominal_plan::Frame` 压入同一个 `stack` 顶部继续同步循环（若子项不支持字节码，则在 `invocation.rs:217-220` 或 `normal_plan.rs:252-271` 就地调用宿主栈递归 `self.eval`）。
   - **面对未决 Elaboration 依赖时的真实行为**：当 VM 执行过程中遇到尚未确定的抽象值（`Value::AbstractValue` 进入分支/匹配）或尚未证成的类型契约（`ContractOutcome::Unknown`）时，**VM 根本无法将 `stack` 保存为 continuation 挂起交还给 `elaboration`**；相反，它直接返回 `Err(ErrorKind::AbstractValueUnresolved)` 或 `Err(ErrorKind::TypeContractUnresolved)`，并在 `bytecode.rs:662-664` 将 `frame.terminal = true` 封死，整次 VM 运行及其已执行的前缀计算被全部丢弃。这与 `docs/compilation/local-dependencies.md:22` 及 `candidate-solving.md:41, 155` 中“从已记录的执行进度恢复，不重放已完成工作”的设计直接相悖。

2. **多处宿主 Rust 调用栈递归依然存在，且连堆上字节码调用也被硬限制在 64 层深度**：
   - 在 `compiler/comptime_interpretor/src/lib.rs:1706`（`Interpreter::with_assumptions`）中，存在硬编码钳制：
     ```rust
     budget.depth = budget.depth.min(64);
     ```
     尽管驱动层 `compiler/luna/src/invocation.rs:184` 传入了 `depth: 128`，`Interpreter` 初始化时仍将其强制截断为 **64**；而每次字节码函数调用经过 `enter_invocation`（`invocation.rs:507` -> `lib.rs:2188`）都会递增同一个 `self.depth` 计数器。因此，**即便一个递归 `comptime fn` 100% 编译成了堆激活栈上的字节码、完全不消耗宿主 Rust 栈空间，只要递归调用满 64 层，依然会立即触发 `ErrorKind::DepthExhausted` 报错**！
   - 同时，即便主函数体走字节码路径，函数的 **`requires` 前置条件（`invocation.rs:681-698`）、`ensures` 后置条件（`invocation.rs:766-783`）、`Op::MatchPattern` 模式匹配与内层守卫（`bytecode.rs:1184` -> `lib.rs:6704`）以及所有 43 种回退节点** 全部仍在宿主 Rust 线程栈上递归调用 `self.eval`。此外，`development/normal-form-value-inputs.md:40-42` 亦记录了未修改的 `IIR` 阶段测试 `staging::tests::nested_scalar_comparisons_and_blocks_reach_logical_depth_limits` 因宿主栈溢出（stack overflow）而异常中止的事实。

---

### 2.5 世界表全量重建、瞬态字节码缓存与受限记忆化评估

对照 `docs/comptime/purity-and-normal-form.md:167-184` 与 `docs/compilation/incremental-queries.md:109-127` 中“将字节码与调用接入持久 query 图、按精细依赖失效复用”的设计：

1. **每次顶层编译期调用从头验证并全量重建 `Interpreter` 世界哈希表，导致 `CodeCache` 沦为单次调用内的瞬态缓存**：
   - 提交 `2194dbd6` 新增的字节码缓存 `bytecode_cache: bytecode::CodeCache`（`bytecode.rs:331-389`）与 `input_body_cache`（`input_bodies.rs:10-27`）并不是包级或编译会话级持久结构，而是 **`Interpreter<'a>` 实例的私有字段**（`comptime_interpretor/src/lib.rs:777-778`），且 `CodeCache` 直接以借用表达式的宿主内存裸指针地址 `body as *const Expr as usize` 作为哈希键（仅限无泛型实参特化的函数体，容量上限 `BYTECODE_CACHE_WORK_LIMIT = 100_000`）。
   - 而在驱动层 `compiler/luna/src/invocation.rs:180-200` 与 `compiler/luna/src/memoization.rs:567-609` 中，**每发起一次独立的顶层编译期查询（例如每一个常量求值、每一次类型位置 `F(x)` 调用、每一个属性求值），都会重新调用 `Interpreter::for_comptime_in_budget(package, ...)` 创建一个全新的 `Interpreter` 实例**！
   - 每次创建 `Interpreter` 时，`for_comptime_with_assumptions` 与 `Interpreter::with_assumptions`（`lib.rs:868-1736`）都会对**整个 `nir::program::Package` 执行全包遍历验证与索引重建**：依次运行 `nir::phases::validate(package)`、`nir::normal_forms::validate(package)`、`charge_world_tables`，从头构建 `functions`、`runtime_function_identities`、`effects`、`enums`（含编码校验）、`structs`、`traits`、`declaration_parameter_domains`、`implementations`、`dispatch_instances`（含关联值与方法特化校验）、`method_parameters`、`method_contracts`、`normal_forms`、`alias_contracts` 与 `newtypes` 等十余张 `BTreeMap`/`HashMap`；待该次顶层函数返回后，整个 `Interpreter` 连同刚刚编译出的 `bytecode_cache` 立即被一并 `drop` 销毁。这意味着在同一个包中连续 50 次调用同一个纯编译期辅助函数（若参数不同未命中结果缓存），世界表要被全包重建 50 次，同一个函数的字节码也要被重复编译 50 次。

2. **`comptime_executor::Cache` 仅支持全 `Sort::Type` 实参，且 `set_scope` 粗暴清空全表**：
   - `compiler/comptime_executor/src/lib.rs` 至今仅 258 行，不包含任何执行逻辑，仅定义一个上限 `MAX_ENTRIES = 4096` 的结果缓存 `Cache<V, R>`；
   - 在 `compiler/luna/src/memoization.rs:527-625` 的接线中，尽管作者确认的边界允许缓存“纯 `Type` 结果的调用”（无论其输入是 `Integer`、`bool`、`Symbol`、`meta.List` 还是 `Type`，只要输入具备合法的编译期相等/哈希键语义，例如 `pure comptime fn SelectType(wide: bool) -> Type` 或 `MakeMatrix(rows: usize, cols: usize) -> Type`），当前实现却将缓存键锁死在**所有实参也必须全部是 `Sort::Type`** 的场景（`Key { function: DeclarationId, arguments: Vec<Term> }` 仅在全部实参均为类型实参时接入）；任何接收 `bool`、`Integer`、`Symbol`、`Object` 或结构体并返回 `Type` 的 `pure comptime fn` 均无法命中 `comptime_executor::Cache`；
   - 更严重的是，`comptime_executor/src/lib.rs:147-153` 中的 `Cache::set_scope` 依然保持全表清空逻辑：
     ```rust
     pub fn set_scope(&mut self, scope: Scope) {
         if self.scope != scope {
             self.entries.clear();
             self.count = 0;
             self.scope = scope;
         }
     }
     ```
     只要外层作用域指纹发生任何变动，此前已缓存的所有与该局部变动毫无依赖关系的纯 `Type` 计算结果均被整表抹除。

---

### 2.6 值与项的双重校验、`list.append` 实测 `O(K^2)` 复杂度、残存指针体系与 32 类专用 `ExprKind`

#### 2.6.1 `Value -> Term` 冻结边界的四重 `O(N)` 全树重复扫描

由于编译器没有统一驻留的编译期值/类型池，解释器运行期使用 `comptime_interpretor::Value`（`lib.rs:112-199`），而跨边界交付给 `elaboration` / `nir` 时必须转换为深拷贝递归枚举 `nir::Term`。在 `compiler/luna/src/invocation.rs:265-282, 319-330` 的每次调用出口处，对大小为 `N` 的返回值会连续执行 **5 趟完整的 `O(N)` 树遍历**：
1. `vm.validate_immutable_input(&result, &expected_result)`（`admission.rs:61-80`）内部连续跑 **3 趟 `O(N)` 递归遍历**：`scoped_copy_work_with_evidence`、`has_type` 与 `admit_value_types`；
2. 紧接着 `result.into_normal_term(&mut freeze_budget)`（`normal_terms.rs:16-77, 83-773`）执行第 **4 趟 `O(N)` 递归克隆转换** `to_scoped_term`（且在每个嵌套 `Type`、`List`、`Object`、`Record` 节点内部还会递归调用 `scoped_type_value_work*` / `check_scope`），以及第 **5 趟 `O(N)` 迭代清理计费遍历**。
同样地，`comptime_runtime::object::Object` 的具名属性读取 `lookup_object_property`（`comptime_interpretor/src/objects.rs:18-60`）每次查询单个属性键时，都会从下标 `0` 到 `len - 1` 线性扫描整个 `Object` 的全部条目，并对**每一个不匹配的无关条目**都重复执行 `admit_type`、`admit_embedded_type_descriptions` 与 `has_type` 全套类型校验。

#### 2.6.2 `meta.List.append` 在字节码融合后依然是 `O(K^2)` 时间与 `Theta(K^2)` 步数消耗

昨夜提交 `dc0e7c3c`（`perf(comptime): fuse transactional list append in bytecode`）在 `comptime_compiler/src/lib.rs:1969-1996` 中新增了针对 `local = ListConcat(local, inert_suffix)`（要求左值无字段投影 `place.fields.is_empty()` 且右侧满足 `lists::inert_append_suffix`）的字节码融合指令 `Op::CheckListAppend` + `Op::ListAppend`；同时，`comptime_interpretor/src/list_operations.rs:8-262` 中的 **3 个旧版 AST 形状 Peephole 函数**（`eval_list_append`、`eval_reference_list_append`、`eval_owned_list_append`）也仍全部保留在树解释器中。

然而，追踪 `library/meta/data/list.fl:25-27` 中标准库公开方法 `list.append(value)`（内部执行 `self = bindings.compiler_list_concat(self, [value])`）在字节码 VM 中的真实单次执行路径，当列表当前长度为 `N` 时，**仅仅追加 1 个元素就会触发整整 8 趟 `O(N)` 全列表元素扫描**：
1. **进入 `append(self, value)` 绑定栈帧（`bind_parameter_frame`，`lib.rs:2228-2260`）**：对 `Value::ComptimeReference` 形态的 `self` 连续执行 **3 趟 `O(N)` 全列表遍历**——`check_borrowed_representation`（`cleanup.rs:587-599`，扣减 `N` 步预算）、`has_type`（`lib.rs:2613-2633`）与 `admit_embedded_type_descriptions`（`admission.rs:480-516`）；
2. **执行 `Op::CheckListAppend`（`list_append.rs:5-33`）**：又连续执行 **4 趟 `O(N)` 全列表遍历**——`check_borrowed_representation`（第 4 趟）以及 `list_operand_length -> validate_immutable_input`（内部再跑 `scoped_copy_work_with_evidence`、`has_type`、`admit_value_types`，第 5、6、7 趟）；
3. **执行 `Op::ListAppend`（`list_append.rs:35-98`）**：虽然底层 `Vec` 完成了原地 `extend`，但紧接着第 75 行调用 `charge_appended_list(combined, source)`（`list_append.rs:78-97`），对追加后的全部 `N + 1` 个元素执行第 **8 趟 `O(N)` 遍历** `scoped_copy_work_with_evidence`，并**直接从 VM 步数预算 `self.budget.steps` 中一次性扣除 `N + 1 + work` 步**！

其直接后果是：在循环中调用 `K` 次 `list.append(x)` 构造一个长度为 `K` 的编译期列表，即使 100% 命中了字节码融合，不仅 CPU 耗时依然是 **`O(K^2)`**，而且累计扣除的 VM 步数也是 **`Theta(K^2)`**——在默认 `100,000` 步调用预算下，仅构造数百个元素的列表就会因二次方步数计费耗尽预算而编译失败！此外，若用户写 `self.items = bindings.list_concat(self.items, [x])`（带结构体字段投影，`!place.fields.is_empty()`）或 `xs = bindings.list_concat(xs, [compute(i)])`（右侧非惰性后缀），融合根本不触发，直接退回全量 `Vec` 克隆。

#### 2.6.3 `Value::ComptimeReference` 与残存的编译期指针体系及运行时 `Copy`/`Drop` 反向耦合

- **`self` 值引用的实现现状**：提交 `94b4844b` 接入了 `Value::ComptimeReference(ValueReference)`（`value_reference.rs:8-14`，底层持有 `Storage(Arc<Mutex<Value>>, Arc<Mutex<Responsibility>>)` 与字段路径 `Vec<(FieldOwner, usize)>`）。调用时通过 `Op::Reference` 将调用方槽位原地提升为 `Value::Storage` 而避免入参整值复制，且严格限定仅第 0 号参数（`self`）允许使用非按值传递（`bytecode.rs:1367-1371`）。（注：细查 `value_reference.rs:216` 可见一处边界细节——对于不可重绑定的 `ComptimeReferenceNoRebind`，`ValueReference::project` 设置了 `rebind: self.rebind || !fields.is_empty()`，使得投影到子字段后重新允许了 `self.field = ...` 赋值。）
- **违反规范的编译期指针与运行时 `Copy`/`Drop` 耦合依然存活**：
  - 尽管 `AGENTS.md` §5 明令禁止编译期指针（*“comptime 没有指针……不能把内部表示暴露为 comptime 指针类型或操作，也不能要求 runtime Copy／Clone 来支持 comptime 值引用”*），`comptime_interpretor` 中依然完整保留着 `Value::Pointer(PointerValue)`（`lib.rs:127`、`memory.rs:286-295`），且 `eval_pointer`（`lib.rs:2891-3043`）与 `eval_bit_write_pointer`（`lib.rs:5304-5357`）在 `self.comptime_only == true` 模式下依然正常执行 `AddressOf`、`ReadPointer`、`WritePointer`、`PointerField`、`PointerAnonymousField` 与 `BitWritePointer`（甚至在 `lib.rs:2981-3032` 和 `list_operations.rs:8-83` 专门保留了 `comptime_only` 指针解引用与指针追加列表分支）；
  - 在 `compiler/luna/src/invocation.rs:145-178, 193` 与 `memoization.rs:579-605` 中，**每一次编译期虚拟机启动仍然构造并挂载 `with_budgeted_pointer_copy_permission(&pointer_copy)` 回调**，该回调深入调用 `program_verification::copy::acquire` 去搜索运行时的 `LangItem::Copy` 与 `LangItem::Drop` 协议实现来授权编译期存储读取。

#### 2.6.4 32 个专用 `nir::ExprKind`（45 项编译期操作）与 `ExprKind::Intrinsic` 的双轨分裂

在 `compiler/nir/src/program.rs:990-1355` 中，`ExprKind::Intrinsic` 仅被用于 44 个底层标量数学与位运算（`fma`、`sqrt`、`sin`、`ctpop` 等），而所有编译期类型构造、集合、对象、反射与定义构建操作均未走统一的 VM Intrinsic 协议，而是在核心 IR `ExprKind` 枚举上硬编码了 **32 个专用语法节点（展开子查询枚举后对应 45 项独立操作）**：
- 编译期值与类型列表节点（3 个）：`TypeValue`、`ComptimeValue`、`TypeListValue`；
- 编译期类型构造与判等节点（12 个）：`OptionalType`、`ComptimeFunctionInstance`、`BitVecType`、`TypeEqual`、`TupleType`、`NominalType`、`CheckTypeAlias`、`PointerType`、`ClosureType`、`FunctionType`、`FunctionResultType`、`NormalFormType`；
- `meta.List` 专用节点（4 个）：`TypeList`、`TypeListIndex`、`ListLength`、`ListConcat`；
- `meta.Object` 专用节点（3 个变体 = 10 项操作）：`Object`、`ObjectEdit`（4 种）、`ObjectQuery`（5 种）；
- 反射、构建信息、文本字节、整数转换与定义构建节点（10 个变体 = 16 项操作）：`BuildMetadata`、`StructFieldTypes`、`StructFieldNames`、`BuildStruct`、`BuildEnum`、`EnumStructure`（5 种）、`SymbolName`、`ComptimeIntegerConvert`、`TextQuery`（4 种）、`EnumName`。
正是这种“每加一个 `meta` 库函数就在 `nir::ExprKind` 加一个枚举变体”的模式，直接造成了 2.3 节中 `comptime_compiler` 漏掉其中一半变体而频繁回退树解释器的局面。

---

## 第三章：第一类 `Type`、Normal Form 通用性与 `Tuple` / `meta.List<Type>` 特判现状评估

本章围绕权威设计中“第一类 `Type` 值”“Normal Form（`F<x>`）不展开头与通用编译期值参数规则”，以及 `AGENTS.md` §5 针对 `Tuple` 与 `meta.List<Type>` 的禁令——*“不得为 `Tuple`、`meta.List<Type>` 或其他具体库定义设计特异的语言规则……禁止将类型列表硬编码为 NF 参数类别、专用参数槽或唯一允许的变参收集类型”*——对当前 `nir`、`elaboration`、`type_resolution`、`comptime_interpretor`、`comptime_compiler` 与 `library` 的真实实现进行逐层核对。

### 3.1 过去 15 小时已对齐的语义边界：集中绑定、动态 NF 调用与 `Kind::TypeList` 清除

相较于上一轮基线（`2026-10-29`），过去 15 小时的提交序列在表层声明绑定与动态调用层面清除了三处明显的历史偏差：

1. **废除伪造递归函数体，恢复 `.Tuple'builtin` 与 `.List'builtin` 集中常量绑定**：
   - 此前 `library/builtin/types/tuple.fl` 与 `library/meta/lib.fl` 曾以源码级自递归 `pure comptime fn` 伪造 `Tuple` 与 `List` 的定义；
   - 现行 `library/builtin/types/tuple.fl:6` 已改为权威规范要求的集中绑定：
     ```flurry
     pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;
     ```
   - 现行 `library/meta/lib.fl:4` 同样改为集中常量绑定：
     ```flurry
     pub const List: pure comptime fn<T: Type> -> Type = .List'builtin;
     ```
   - 编译器侧新增了 `BuiltinCallable::{List, Tuple}`（`compiler/nir/src/normal_forms.rs:13-47`）、`Term::NormalFormFunction(Box<Term>, Option<usize>)`（`compiler/nir/src/types.rs:273, 1916-1926`）以及 `Checker::builtin_normal_form_constant`（`compiler/elaboration/src/program/builtin_bindings.rs:42-153`），在检查绑定时校验证明签名与编译器内置可调用身份一致，并将该 `const` 声明自身注册为不展开的 Normal Form 头（`DeclarationId`）。

2. **一等 Normal Form 可调用值与动态尖括号应用（`F<x>`）**：
   - 提交 `680aa968`..`407c70bb` 引入了 `Term::NormalFormFunction` 与 `Value::NormalFormCallable(NormalFormCallable)`（`compiler/comptime_interpretor/src/lib.rs:146, 200-209`）以及 `Checker::dynamic_normal_form_application`（`compiler/elaboration/src/program/normal.rs:847-899`），使 `pure comptime fn<...> -> Type` 绑定不仅支持静态路径 `Tuple<i32, bool>`，也可以存入局部变量或作为高阶参数传递后通过 `F<...>` 形成 `Term::NormalForm`。
   - 同时保留了作者确认的核心区分：**纯函数圆括号调用 `F(x)` 执行函数体求值，而尖括号应用 `F<x>` 构造保留 `head: DeclarationId` 不展开的 `Term::NormalForm` 项**；`Identity<T>` 不会因为 `Identity` 的函数体返回 `T` 而被约简为 `T`。

3. **移除 `normal_forms::Kind::TypeList` 枚举变体并统一同头逐点分解**：
   - `compiler/nir/src/normal_forms.rs:50-53` 中的 `pub enum Kind` 已从 `{ Type, Value, TypeList }` 收缩为 `{ Type, Value }`；
   - `compiler/type_resolution/src/matching.rs:525-553`（提交 `43690fea`）删除了此前按 `tuple_heads` 分流的 Normal Form 匹配分支，所有具有相同 `head` 且参数数量相同的 `Term::NormalForm { sort: Sort::Type, .. }` 统一按位置逐项分解匹配。

然而，当深入检查 `nir::Term` 的底层表示、NF 参数准入白名单、变参收集路径、求值专用 AST 以及解释器内部值模型时，可以清楚看到：**表层声明语法虽然改为了普通 `const` 绑定，但编译器内部针对 `Tuple` 与 `meta.List<Type>` 的双轨表示和白名单特判并未消除，而是继续贯穿整个类型与求值管线。**

---

### 3.2 `nir::Term` 的 44 变体膨胀与 `List<Type>` / `List<T != Type>` 值表示撕裂

在通用第一类 `Type` 与通用 Normal Form 设计下，`Tuple<.Es = [i32, bool]>`、`meta.List<Type>`、`meta.List<i32>` 与用户定义的 `Matrix<f32, 4, 4>` 在类型层均只是 `Term::NormalForm { head, sort, arguments }`，其编译期值在类型参数槽中也应共享统一的编译期值表示。

而在现行 `compiler/nir/src/types.rs:178-333` 中，`nir::Term` 枚举拥有 **44 个变体**，同时并存着通用 Normal Form 变体与多套专门服务于元组、类型列表和内置对象的特设变体：

| `nir::Term` 变体类别 | 具体变体与源码位置（`compiler/nir/src/types.rs`） | 实际承载职责与双轨重叠现状 |
|---|---|---|
| 通用 Normal Form 表示 | `Term::NormalForm { head: DeclarationId, sort: Sort, arguments: Vec<Term> }`（`255-261`） | 承载 `Tuple`、`meta.List` 以及用户 `pure comptime fn` 尖括号形成的不展开头项 |
| 内置元组双轨类型与值 | `Term::Tuple(Vec<Term>)`（`230`）、`Term::TupleValue(Vec<Term>)`（`235`） | 与 `Term::NormalForm { head: tuple_head, arguments: [Term::TypeListValue(..)] }` 并存；`types.rs`、`normal_forms.rs:281-299`、`matching.rs`、`ptc` 被迫在两套元组表示之间反复桥接或双写分支 |
| `meta.List<Type>` 专用列表值 | `Term::TypeListValue(Vec<Term>)`（`238`）、`Term::TypeListConcat(Vec<Term>)`（`240`） | **仅允许承载元素为 `Type` 的列表**；承载开区间拼接的 `TypeListConcat` 只支持类型列表而不支持任何其他元素类型的列表拼接 |
| 名义值与异构伪装容器 | `Term::NominalValue { ty: Box<Term>, variant: Option<String>, fields: Vec<Term> }`（`248-253`） | 除承载真正的 `struct` / `enum` 编译期值外，还被借用来伪装编码 `meta.List<T>`（当 `T != Type` 时）以及 `meta.Object` |

这种底层 `Term` 分裂在 `comptime_interpretor` 与 `nir` 之间造成了严重的 **`meta.List<T>` 内部撕裂**：

1. **当 `T == Type` 时**：
   - 解释器运行期使用专用变体 `Value::TypeList(Vec<Term>)`（`compiler/comptime_interpretor/src/lib.rs:117`）；
   - 冻结进 `nir::Term` 时转为 `Term::TypeListValue(Vec<Term>)`（`compiler/comptime_interpretor/src/normal_terms.rs:192`），支持符号级拼接项 `Term::TypeListConcat`。
2. **当 `T != Type`（例如 `meta.List<Integer>`、`meta.List<Symbol>`、`meta.List<MyPair>`）时**：
   - 解释器在运行期使用另一个变体 `Value::List { element: Term, items: Vec<Value> }`（`lib.rs:118`）；
   - 源码在多处硬编码断言**禁止非 `Type` 元素进入 `TypeList` 通道**：`comptime_interpretor/src/lib.rs:2620-2632`、`list_construction.rs:50-62`（注释明写 `"TypeList only represents meta.List<Type>"`）、`normal_terms.rs:263-267` 以及 `nir/src/normal_forms.rs:876-878`；
   - 当 `Value::List` 需要进入 NF 参数槽转为 `nir::Term` 时，由于 `Term` 没有通用的列表值表示，`normal_terms.rs:260-284` 将其**伪装塞入名义结构体/枚举专用的 `Term::NominalValue`** 中（设置 `ty: Box::new(NormalForm(List, [element]))`, `variant: None`, `fields: items`）！
3. **`meta.Object` 的同类伪装**：
   - `Primitive::Object` 明明是原始类型而非名义 `struct`，但 `compiler/nir/src/objects.rs:6-39` 与 `comptime_interpretor/src/normal_terms.rs:195-241` 同样将 `Object` 伪装编码为 `Term::NominalValue { ty: Box::new(Term::Primitive(Primitive::Object)), variant: None, fields }`，其中每个字段又被编码为一个三元 `Term::TupleValue(vec![SymbolValue(key), domain_ty, value])`。

由于 `meta.List<Type>` 走 `Term::TypeListValue` 而 `meta.List<T>`（`T != Type`）走伪装的 `Term::NominalValue`，下游所有消费 `Term` 的子系统立刻产生语义断层：在 `compiler/type_resolution/src/matching.rs:554-572` 中，`decompose` 专门为 `(Term::TypeListValue(expected), Term::TypeListValue(actual))` 实现了逐元素递归合一（unification），但整个 `decompose` 函数（`matching.rs:186-680`）**没有任何处理 `Term::NominalValue`、`Term::TupleValue`、`Term::RecordValue`、`Term::OptionalValue`、`Term::ErrorValue` 或 `Term::TypeListConcat` 的分解分支**（全部落入末尾 `669` 行的 `_ => Ok(())`，仅当两项字面完全相等时才在 `193` 行短路通过）。这意味着：
- 若泛型 NF 头具有变参签名 `F<...Es: meta.List<Type>>`，实参列表生成 `Term::TypeListValue([?T, i32])`，类型合一器能够分解列表并解出 `?T = u8`；
- 若用户定义具有变参签名 `G<... xs: meta.List<Wrapper<T>>>` 或传入结构体/元组编译期值 `H<(Wrapper<?T>, i32)>`，其实参生成 `Term::NominalValue` 或 `Term::TupleValue`，`matching.rs` 无法进入其内部元素做类型变量合一！

---

### 3.3 `Role::{Opaque, Tuple, TypeList}` 与 `supported_input_type_with_collections_in` 的硬编码准入白名单

`AGENTS.md` §5 明确规定：*“NF 参数按签名接收普通 comptime 值，`meta.List<Type>` 及其值不例外……不得为 `Tuple`、`meta.List<Type>` 或其他具体库定义设计特异的语言规则。”*

核查 `compiler/nir/src/normal_forms.rs` 可见，编译器不仅保留了区分内置身份的 `pub enum Role { Opaque, Tuple, TypeList }`（`normal_forms.rs:62-68`），而且在 `supported_input_type_with_collections_in`（`normal_forms.rs:179-304`，由 `compiler/elaboration/src/program.rs:1922, 1978` 强制执行）中维护了一套**封闭的 NF 参数域准入白名单**：

1. **一切用户自定义 Normal Form 类型被无条件拒之门外**：
   - 查看 `normal_forms.rs:268-300` 对 `Term::NormalForm` 参数域的匹配逻辑：
     - 第 `268-280` 行：`Term::NormalForm { head, sort: Sort::Type, arguments } if is_list(*head)` —— **仅当 `head` 是内置 `meta.List` 时放行**；
     - 第 `281-293` 行：`Term::NormalForm { head, sort: Sort::Type, arguments } if is_tuple(*head)` —— **仅当 `head` 是内置 `Tuple` 时放行**；
     - 第 `300` 行：`_ => return false`！
   - 这一硬编码直接导致：任何返回 `Type` 的用户自定义 `pure comptime fn MyContainer<T: Type> -> Type`（其 `Role` 为 `Role::Opaque`），即便其底层是一个完全合法的编译期类型，也**不能作为另一个 Normal Form `Foo<x: MyContainer<i32>>` 的编译期值参数域**（同时在 `normal_forms.rs:1006` 的值校验中同样命中 `_ => false` 被拒绝）。只有内置的 `meta.List` 和 `Tuple` 享有成为 NF 值参数类型的特权。
2. **连依赖形式的内置 `Tuple<.Es = Es>` 参数域也被误杀**：
   - 即便对于获得特权放行的 `is_tuple(*head)` 分支，第 `286-288` 行写死了模式匹配：
     ```rust
     let [Term::TypeListValue(fields)] = arguments.as_slice() else {
         return false;
     };
     ```
   - 这意味着只有字面已知元素列表的固定元组（如 `(i32, bool)`）能作为 NF 值参数域；一旦写出完全合法的依赖参数签名——例如 `pure comptime fn Dependent<Es: meta.List<Type>, value: Tuple<.Es = Es>> -> Type`——此处 `Tuple` 的 `arguments` 是 `[Term::Rigid { .. }]`（或拼接情形下的 `Term::TypeListConcat`），无法匹配 `Term::TypeListValue(fields)`，直接返回 `false` 被编译器拒绝！
3. **可调用类型与其他合法编译期值域被拒绝**：
   - `Term::Function`、`Term::ComptimeFunction`、`Term::NormalFormFunction`、`Term::Closure`、`Term::Primitive(Primitive::Unit)` 均不在 `supported_input_type_with_collections_in` 的放行分支内，全部落入 `_ => return false`，无法作为一等编译期值参数传入 Normal Form 构造器。

---

### 3.4 平行于普通调用的第二套微型 AST（`NormalFormArgument`）与裸指针地址哈希键

在通用设计中，`F<a, b>` 的实参准备应当与普通 `comptime fn` 调用完全复用同一套参数绑定、命名赋值、变参收集与编译期求值管线，求值完成后将结果值冻结进 `Term::NormalForm` 的参数槽即可。

而在当前实现中，编译器为尖括号 NF 实参专门维护了一套平行于普通调用求值的**第二微型 AST 与裸内存地址索引机制**：

1. **第二微型 AST `nir::program::NormalFormArgument`**：
   - 定义于 `compiler/nir/src/program.rs:296-330`，包含专用节点 `Unit`、`TypeList { items: Vec<NormalFormArgument> }`、`Tuple { type_head, items: Vec<NormalFormArgument> }`、`Match { value, arms: Vec<NormalMatchArm> }` 与 `Value(Box<Expr>)`；
   - 在 `compiler/elaboration/src/program/normal.rs:2074-2146`（`Checker::dependent_normal_argument`）中，elaboration 不走常规 `self.expr` 统一构造 `nir::Expr`，而是专门拦截 `H::Unit`、`H::List`、`H::Tuple`、`H::Match` 构造这棵 `NormalFormArgument` 树；
   - 随后在 `comptime_compiler/src/normal_types.rs`、`comptime_compiler/src/staged_inputs.rs` 与 `comptime_interpretor/src/normal_inputs.rs` 中，又不得不为这套微型 AST 单独编写一套字节码降级器和一套树求值器。
2. **将 AST 节点的宿主内存裸指针强转为 `usize` 充当求值映射键**：
   - 在 `compiler/comptime_interpretor/src/normal_inputs.rs:84, 95, 115` 以及 `compiler/comptime_interpretor/src/lib.rs:3711-3891` 中，解释器为了在分阶段求值时把预先算好的 `NormalInputValue` 与 `nir::Expr` / `NormalFormArgument` 关联起来，直接取 Rust 引用在宿主进程堆上的**裸内存地址**作为 `BTreeMap<usize, NormalInputValue>` 的键：
     ```rust
     pub(super) fn expr_key<A>(input: &A) -> usize {
         input as *const A as usize
     }
     ```
   - 甚至在字节码通道 `compiler/comptime_interpretor/src/staged_bytecode.rs:155` 中，虚拟机把槽位算完后，还要反过来执行 `keys.insert(shape.slot, input as *const A as usize)` 把裸指针地址塞回映射表去喂给下游构造器。一旦任何中间环节克隆了 `nir::Expr` 或 `NormalFormArgument`，宿主内存地址立即改变，键查找即告失效。

---

### 3.5 变参收集硬编码 `H::List` / `meta.List` 与动态 NF 调用的能力缺口

核查变参（`...rest`）与展开（`...xs`）在 elaboration 与字节码编译器中的实现，存在三处与通用机制偏离的硬编码与功能缺口：

1. **13 处 `H::List` 语法字面量直绑内置 `meta.List`**：
   - 扫描 `compiler/elaboration/src/` 可见 `[a, b, c]` 列表表达式及变参收集在 **13 处**（`expression_values/special.rs:777, 799`、`open_functions.rs:158, 1338, 3084`、`normal.rs:893, 2087`、`required.rs:2841, 3150`、`effects.rs:31`、`spreads/layout.rs:592`、`cmtt/generators/inference.rs:1456`、`program.rs:3733`）硬编码绑定到内置 `meta.List` 头或 `ExprKind::TypeList` / `ExprKind::TypeListValue`。
   - 尽管 `elaboration/src/program/signatures.rs:373-427` 表面上抽出辅助函数 `variadic_collector_element_type` 检查收集器类型，但其内部通过 `self.list_element_type(ty)`（`program.rs:3733`）只识别 `self.meta_list_declaration()`。任何与 `meta.List` 结构同构的用户自定义容器类型均无法作为 `...rest` 的收集目标类型。
2. **动态 NF 调用（`dynamic_normal_form_application`）不支持具名实参、混合展开且无法进入字节码 VM**：
   - 在静态 NF 头调用路径（`normal.rs:901+`）中，编译器支持 `Tuple<.Es = Es>` 这样的具名参数赋值（符合 `AGENTS.md` §5 *“已有完整参数列表时优先具名赋值，例如 `Tuple<.Es = Es>`”* 的规范）；
   - 但在过去 15 小时新增的一等动态 NF 调用 `Checker::dynamic_normal_form_application`（`compiler/elaboration/src/program/normal.rs:847-899`）中：
     - 第 `880-891` 行写死了 `match input { Arg::Positional(value) => ..., _ => return Err(error(..., "dynamic normal-form collection currently requires positional elements")) }`：一旦把 `Tuple` 赋给局部变量 `let T = Tuple;` 再按规范调用 `T<.Es = Es>`，或者混合位置元素与展开 `T<i32, ...Es>`，立即报错拒绝！
     - 第 `892-895` 行在收集位置变参时直接在内存中伪造了一个 HIR 列表节点 `Expr { kind: H::List(&elements), .. }` 塞回 `finish_prepared_call`；
     - 更关键的是，`compiler/comptime_compiler/src/lib.rs:1052` 显式写死了 `!callee.ty.is_normal_form_callable()` 守卫，导致**任何包含一等动态 NF 调用的编译期函数 100% 字节码编译失败，整函数退回树遍历解释器 `self.eval`**。

---

### 3.6 `type_resolution` 与 `ptc` 中残留的 `Tuple` / `List` 专用特判清单

尽管 `matching.rs:525-553` 合并了同头 Normal Form 的位置分解，但在 `type_resolution` 与 `ptc` 的其余核心模块中，针对 `Tuple` 与 `meta.List` 的专用谓词与特殊分支依然广泛存在：

- **`type_resolution/src/calls.rs:702-718, 1157-1173`**：专门定义了 `InputContext::NormalTuple`，对 `tuple_heads` 中的 Normal Form 头特设元组上下文推断分支，普通用户 Normal Form 头无法获得同等上下文穿透能力；
- **`type_resolution/src/implementation/applicability.rs:17-33`（`eligible_shape`）与 `635-690, 1713-1745`**：在孤儿规则与 `impl` 适用性判定中，专门接收 `tuple_heads: &[DeclarationId]` 与 `list_inference_heads: &[DeclarationId]`，为 `Tuple` 与 `meta.List` 开辟特殊结构匹配与变参推断路径；
- **`type_resolution/src/associated.rs:1620`**：关联类型投影与归一化中特判 `tuple_heads`；
- **`ptc/src/lib.rs:196-212, 1485-1505`**：专门通过 `Context::with_tuple_heads` 注册元组头，并在求解器内部将 `NormalForm { head: tuple_head, arguments: [TypeListValue(items)] }` 与 `Term::Tuple(items)` 做双向等价折叠——这恰恰是因为 `nir::Term` 同时保留了 `Term::Tuple` 和 `Term::NormalForm(Tuple, ..)` 两套表示而不得不打上的求解器补丁。

---

## 第四章：两层类型表示、依赖类型体系、`BitVec` 与 PTC 约束求解器实现评估

本章对照 `docs/compilation/runtime-dependent-types.md`、`docs/type/dependent-types.md`、`docs/type/type-patterns.md`、`docs/type/propositional-constraints/{atoms,theory-solvers}.md` 以及 `AGENTS.md` §5，逐项核查编译器在两层类型 interning、编译期依赖域实例化、运行时依赖类型、任意位宽 `BitVec` 以及命题类型约束求解器（PTC）上的真实实现现状。

### 4.1 `TypeCore` / `TypeRef` / `TypeInterner` 的零生产接入与 `EnvironmentPlan` 的缺失

`docs/compilation/runtime-dependent-types.md`（以及 `AGENTS.md` §5）确立了两层类型表示的核心架构契约：
- **带洞共享核（`TypeCore` / `TypeInterner`）**：将类型结构中已完成的编译期部分与按序抽象出的运行时依赖洞（`Term::Hole { index, sort: Sort::Runtime }`）构成不可变 telescope 进行 intern；
- **引用端替换与环境计划（`TypeRef` + `EnvironmentPlan`）**：`TypeRef` 携带指向 `Arc<TypeCore>` 的引用与实际运行时绑定列表（`Vec<RuntimeId>`），并明确规定**共享 `TypeCore` intern ID 只是比较的起点，绝不等于完整类型相等**，真实相等与特化布局必须同时对齐引用端 substitution，且跨函数边界的隐藏捕获与见证布局由 `EnvironmentPlan` 统一管理。

对整个工作区 30 个 crate 执行符号引用核查，现状如下：

1. **`TypeCore`、`TypeRef` 与 `TypeInterner` 在生产管线中引用数为零**：
   - 在 `compiler/nir/src/types.rs:1518-1713` 中，确实完整定义了 `pub struct TypeCore`（`1518-1521`）、`pub struct TypeInterner`（`1533-1535`）以及 `pub struct TypeRef`（包含 `abstract_runtime`、`core()`、`runtime_arguments()` 与 `instantiate()` 等方法）；
   - 然而，在 `compiler/nir/src/types.rs` 及其单元测试之外，**全仓库没有任何一个生产模块（包括 `elaboration`、`type_resolution`、`ptc`、`comptime_interpretor`、`iir`、`materialization`、`luna`）导入、实例化或持有过 `TypeInterner`、`TypeCore` 或 `TypeRef`**；
   - 整个编译器从前端检查、编译期解释到后端降级，100% 直接以深层克隆的裸树 `nir::Term`（`Clone` 时递归复制整棵 `Vec<Term>` / `Box<Term>` 树）作为唯一类型载体。
2. **`EnvironmentPlan` 完全不存在**：
   - `docs/compilation/runtime-dependent-types.md:153` 定义的隐藏运行时捕获、大小/对齐见证与布局传递载体 `EnvironmentPlan`，在 `compiler/` 全部 69.5 万行源码中**出现次数为 0**。

---

### 4.2 过去 15 小时“已完成编译期参数域（Completed Parameter Domains）”进展与四项架构边界

在多态与依赖声明 `<T: Type, x: T>` 中，参数 `x` 的分类（`Sort`）取决于前置参数 `T` 的实例化结果：当 `T` 仍抽象或被实例化为 `i32` 时，`x` 是 `Sort::ComptimeValue`；而当调用端令 `T = Type` 并传入 `x = bool` 时，`x` 的实际域变为 `Type`，实参 `bool` 自身的分类是 `Sort::Type`。

过去 15 小时的一组核心提交（`5120d7de`、`7f09a473`、`a2e363aa`、`f0ebae06`、`4119faeb`）围绕这一场景打通了 **Completed Parameter Domains** 机制：
- 在 `compiler/nir/src/nominal_parameters.rs:183-559` 中实现了 `DeclarationSubstitution`（`183`）、`DeclarationSubstitution::bounded`（`257`）以及拓扑分轮准入算法：按依赖顺序逐批替换前置已准入参数（`517-525`），一旦替换后的 `domain == Term::Primitive(Primitive::Type)`（`527-531`），即将当前位置期望的 `Sort` 从 `Sort::ComptimeValue` 动态切换为 `Sort::Type`；
- 在 `compiler/nir/src/program.rs:1771-1863`（`Function::instantiate_declaration_parameters`）、`compiler/type_resolution/src/implementation/applicability/domain_staging.rs:6-192`（`ImplementationHead::resume_completed_domains`）以及 `compiler/type_resolution/src/calls/domain_staging.rs:11-170`（`Scheme::infer_declared_sparse_types_mode`）中接入了分阶段重分类，使得名义类型、`impl` 适用性匹配与普通函数调用支持 `<T: Type, index: T>` 在 `T = Type` 时接收类型实参。

对照通用依赖类型设计，当前这套分阶段域重分类机制存在**四项明确的实现边界**：

1. **纯语法替换判等，不支持经由纯编译期函数计算得到 `Type` 的依赖域**：
   - `nominal_parameters.rs:524-531` 仅对声明域做纯语法树替换 `instantiate_admitted_parameters`，随后直接执行字面相等判断 `if domain == Term::Primitive(Primitive::Type)`；
   - 若声明写为 `<K: KindTag, x: DomainOf(K)>`（其中 `DomainOf` 是返回 `Type` 的 `pure comptime fn`，当 `K = .type_tag` 时 `DomainOf(.type_tag)` 求值结果为 `Type`），由于 `nominal_parameters` 位于 `nir` 层、不具备触发编译期求值器规约 `DomainOf(.type_tag)` 的能力，替换后的域不会字面等于 `Primitive::Type`（或在声明绑定期即被拒绝），无法完成 `Sort::Type` 升级。
2. **推断元变量（`MetaId`）的 `Sort` 静态锁死，依赖严格的前后轮顺序解出**：
   - 在 `type_resolution` 中，每个推断元变量 `Term::Meta { id, sort }` 在创建时其 `sort` 即已固定；
   - `calls/domain_staging.rs` 与 `implementation/applicability/domain_staging.rs` 只能在**前一轮合一已经通过 `inspect_type_metered` 把前置类型参数 `T` 具体解为 `Primitive::Type`** 之后，才在下一轮把后续未绑定参数的槽位替换为 `Sort::Type` 元变量；若约束来自联合子句或反向顺序（先约束 `x = bool` 再由此反推 `T = Type`），首轮固定为 `Sort::ComptimeValue` 的元变量即产生 `Sort` 冲突。
3. **仅覆盖部分调用入口**：
   - 普通值/函数稀疏推断入口已接入 `domain_staging`，但代数效应输入匹配、特定参数展开（spread）专用推断入口以及 CMTT 生成器专用 `Scheme` 入口尚未全部迁移至同一多轮域升级流程。
4. **严格局限于编译期参数（`Sort::Type` / `Sort::ComptimeValue`）**：
   - 该机制完全不涉及 `Sort::Runtime`，未向运行时依赖类型延伸。

---

### 4.3 运行时依赖类型（`Term::Runtime`、`lift` 与运行时精细化）的零实现现状

对照 `docs/type/dependent-types.md`、`docs/compilation/runtime-dependent-types.md` 与 `docs/compilation/iir-and-codegen.md`（*“IIR 保留高级特征，不预设为 SSA；其中类型的 comptime 部分必须完成，合法 runtime 依赖仍可存在”*），当前编译器对**运行时依赖类型**的实现度为 **0%**：

1. **前端语法与 HIR 中不存在 `lift` 构造**：
   - 核查 `compiler/lex`、`compiler/parse`、`compiler/ast` 与 `compiler/hir`，不存在将运行时只读位置/值提升入类型索引层的 `lift` 关键字或表达式节点。
2. **`elaboration` 在所有类型与子句边界显式拦截并报错拒绝一切运行时绑定**：
   - `compiler/elaboration/src/program.rs:3705-3730`：类型表达式一旦引用运行时局部变量或参数，立即报错拒绝；
   - `compiler/elaboration/src/program/open_functions.rs:2380-2401, 3272-3287`、`expression_values/bindings.rs:79-84`、`constants.rs:2893-2898`：在函数签名、局部 `let` 类型注解、关联常量与开放函数中全面拦截运行时依赖；
   - 甚至在 `compiler/elaboration/src/program/lexical_inputs.rs:27, 68-71, 134-137` 中，连外层 `comptime fn` 的普通（未标 `comptime` 修饰符的）形参在嵌套局部类型/函数声明中被引用时，也会被当作非编译期绑定直接拒绝。
3. **`Term::Runtime(RuntimeId)` 从未用于任何用户类型**：
   - 尽管 `compiler/nir/src/types.rs:297` 定义了枚举变体 `Term::Runtime(RuntimeId)`，但全仓库唯一构造该变体的生产代码仅位于 `compiler/elaboration/src/program/effects.rs:316-319` 的一处内部效应占位符；而紧邻的 `effects.rs:290-295` 与 `effects/handlers.rs:123-126` 则对用户代码中的运行时依赖效应直接返回 `"runtime-dependent effect arguments are not yet implemented"`。
   - 下游 `compiler/iir` 与 `compiler/materialization` 在入口处即假定所有类型索引均已是闭合的具体编译期常量，不存在任何运行时长度/对齐见证传递或动态栈帧布局降级代码。
4. **`Type` 模式匹配仅限已知编译期值，无运行时 GADT 分支类型精细化**：
   - 编译期 `match T { ... }` 仅在被匹配目标 `T` 是当前已知具体 `Type`（或候选分支局部具体化）时可求值；正如 `docs/type/type-patterns.md:162` 自身所注记，在未知 `Type` 上动态形成依赖负载域（如 `Box<T, contents>`）尚不支持，且运行时 `match` 分支不具备根据构造器反推并精细化局部类型等式（GADT refinement）的能力。

---

### 4.4 `BitVec<n>` 符号位宽割裂与开放泛型白名单（`describable_open_type`）限制

`library/builtin/primitives.fl:8` 将任意位宽位向量绑定为 `pub typealias BitVec<n: Integer> = .BitVec'builtin<n>;`。核查其在编译器各层的表示与处理，存在两处显著的结构性割裂：

1. **`Primitive::BitVec(usize)` 将位宽硬编码为宿主 `usize` 字面量，类型位置全面拒绝符号位宽**：
   - 在 `compiler/nir/src/types.rs:42` 中，`BitVec` 没有被表示为携带 `Term` 参数的通用参数化类型（从而无法容纳 `Term::Rigid` 或 `Term::Meta` 符号位宽 `n`），而是被硬编码为 `Primitive::BitVec(usize)`！
   - 这一底层表示直接迫使 `compiler/elaboration/src/program.rs:3801-3859` 在处理类型位置的 `.BitVec'builtin<width>` 时，要求 `width` **在当前定义检查瞬间就必须求值为具体非负整数并塞进 `usize`**；一旦在泛型函数签名、结构体字段或 `impl` 头中写出 `fn zero<comptime n: Integer>() -> BitVec<n>`，第 `3832-3839` 行立即触发硬错误：
     ```text
     BitVec width is still an abstract comptime value; symbolic widths are not supported at this type formation boundary
     ```
   - 只有在函数体内部的**可执行值表达式位置**（`compiler/elaboration/src/program/expression_values/special.rs:287-310`），编译器才绕开 `Primitive::BitVec(usize)`，转而降级为专用节点 `nir::ExprKind::BitVecType(Box<Expr>)` 推迟到函数调用期求值。换言之：`BitVec<n>` 在表达式里能算，但在普通类型签名里不能写符号 `n`。
2. **`open_functions.rs` 的 40 行封闭语法白名单 `describable_open_type`**：
   - 为了支持少数携带未决编译期参数的开放泛型函数，编译器没有复用统一的 `Checker`，而是在 `compiler/elaboration/src/program/open_functions.rs`（高达 **8,991 行**）中另起炉灶维护了一套开放函数检查器；
   - 该检查器的准入门槛 `describable_open_type`（`open_functions.rs:147-189`）是一份仅 40 行的封闭 HIR 语法白名单：只认字面名称为 `"BitVec"` 的 builtin 应用、原始类型、元组、可选/错误包装、列表、指针及少量路径应用，任何超出该语法形状的通用类型计算均无法进入开放泛型通道。

---

### 4.5 PTC（命题类型约束求解器）与 `docs/type/propositional-constraints/` 规范的完整度对比

对照权威规范 `docs/type/propositional-constraints/atoms.md`（定义 `A01`–`A19` 共 19 类规范原子谓词）与 `docs/type/propositional-constraints/theory-solvers.md`（定义 `SAT/BOOL` 增量 CDCL 核心及 11 个可插拔理论求解器模块），核查 `compiler/ptc/src/`（总计仅 3,301 行源码）的真实实现：

#### 4.5.1 SAT / DPLL 核心架构现状

- **无 CDCL、无冲突子句学习、无增量回溯栈**：`compiler/ptc/src/lib.rs:1407-1463` 中的 `Search::solve` 是一个纯递归回溯 DPLL 搜索器，没有 Watched Literals、没有 UIP 冲突分析与 Learned Clauses，也没有理论传播的增量撤销栈；
- **每次理论检查从零重建全量等价类**：每当布尔赋值到达检查点调用 `Search::check_theory`（`lib.rs:1468`）时，求解器都从零分配并重建整个 `Classes` 并查集，重新遍历全部原子合并等价类；
- **存在无法验证模型的 `UnknownReason::UnvalidatedModel` 退化出口**：对于 `Atom::Trait`，`model_atom`（`lib.rs:1761`）恒定返回 `None`，导致一旦命题可满足性依赖于未决 `Trait` 原子的真值指派，模型校验器无法确认模型，只能退化返回 `Unknown(UnknownReason::UnvalidatedModel)`。

#### 4.5.2 规范 19 类原子谓词（`A01`–`A19`）逐项实现核对表

`compiler/ptc/src/lib.rs:24-29` 的 `pub enum Atom` 总共只定义了 **4 个枚举变体**：`TypeEqual(Equality)`、`IntLe(IntLe)`、`Kind(KindQuery)`、`Trait(TraitQuery)`。与规范 `A01`–`A19` 的完整映射如下：

| 规范编号与原子类别（`atoms.md`） | 所属理论 | `compiler/ptc` 实际实现状态 | 源码证据与具体能力边界 |
|---|---|---|---|
| `A01` 类型与编译期项相等（`T == U` / `v1 == v2`） | `TYPE / TERM` | **部分实现** | `Atom::TypeEqual`（`lib.rs:25`）；但 `lib.rs:928-930` 强制要求根项 `Sort::Type`，**拒绝两个 `Sort::ComptimeValue` 项作为顶层等式原子**（除非作为整数转入 `IntLe` 或嵌套在类型构造器内部） |
| `A02` 类型分类谓词（21 种规范分类） | `KIND` | **部分实现（9 / 21）** | `Atom::Kind`（`classification.rs:7-17`）仅实现 `Integer`、`SignedInteger`、`UnsignedInteger`、`Float`、`Number`、`BitVec`、`Pointer`、`Tuple`、`Function` 共 9 类；其余 12 类（如 `Struct`、`Enum`、`Union`、`Optional`、`ErrorResult`、`ComptimeOnly` 等）未实现 |
| `A03` 子类型 / 可强制转换关系 | `SUBTYPE` | **未实现（0%）** | `Atom` 与 `Formula` 中无对应表示 |
| `A04` 模式匹配可满足与分支覆盖谓词 | `MATCH / REL` | **未实现（0%）** | 无对应模块 |
| `A05`–`A08` 布局谓词（`SizeOf`、`AlignOf`、`OffsetOf`、`LayoutCompatible`） | `LAYOUT` | **未实现（0%）** | `ptc` 无任何 `TargetData` 或内存布局理论求解器 |
| `A09` 关联类型投影相等（`T.Assoc == U`） | `TRAIT / TYPE` | **仅外层预归一化** | `ptc` 内部不求解关联类型归约规则，完全依赖调用 `ptc` 前 `type_resolution` 先把已知投影替换掉；残留 `Term::AssociatedType` 仅作普通未解释刚性项处理 |
| `A10` Trait 实现满足（`T: Trait<...>`） | `TRAIT` | **仅 EUF 同余桩** | `Atom::Trait`（`lib.rs:1585-1601`）仅检查“等价输入下同一 Trait 原子不能既真又假”的未解释函数同余性，**不接入 `impl` 候选库搜索、孤儿负推理或超特征蕴含**，且 `model_atom`（`1761`）恒返回 `None` |
| `A11` 能力与资源分类谓词（`Copy`/`Once` 等推理） | `TRAIT / KIND` | **未实现（0%）** | 未作为内置理论公理接入 `ptc`（仅能当作不透明 `Atom::Trait` 同余项） |
| `A12` 线性整数算术（LIA：`a1*x1 + ... <= c`） | `INT` | **仅双变量差分逻辑子集** | `Atom::IntLe`（`integer.rs:8-37`）仅支持 `x + c1 <= y + c2`（至多一正一负系数为 1 的变量，基于加权有向图最短路/负环检测），**不支持 `2 * n`、`m + n <= k` 等一般线性组合，更不支持乘法/整除/取模** |
| `A13` 位向量理论（Bit-blasting / 模块算术） | `BV` | **未实现（0%）** | 无位向量值级或位宽关系理论 |
| `A14`–`A15` 序列与类型列表理论（长度、索引、拼接等价） | `SEQ` | **未实现（0%）** | 无序列长度/拼接理论求解器；`Term::TypeListConcat` 在 `ptc` 中无法按结合律或长度消解变量 |
| `A16`–`A17` 行多态 / 错误集与效应集代数（并集、包含、差集） | `ROW` | **仅闭合规范化子集** | `error_results.rs` 与 `effects.rs` 仅对已知错误集合做排序去重与闭合结构分解，不支持开集行变量包含/差集理论求解 |
| `A18` 纯编译期布尔谓词原子（`p(x) == true`） | `PRED` | **仅闭合常量折叠** | `Formula::Bool(bool)` 仅接收求值器已折叠出的 `true`/`false`，无未解释谓词或纯函数公理同步 |
| `A19` 有界量化命题（`forall` / `exists`） | `QUANT` | **未实现（0%）** | `Formula`（`lib.rs:31-41`）仅含无量词布尔连接词 `Not`/`And`/`Or` |

---

## 第五章：Elaboration 局部调度、候选求解、冻结边界、增量 Query 与 CMTT / 宏系统评估

本章对照 `docs/compilation/{elaboration,local-dependencies,candidate-solving,staging-and-freezing,incremental-queries}.md`、`docs/comptime/{cmtt,reflection,attribute}.md`、`docs/functions/calls-and-returns.md` 以及 `docs/macro/{construction-macro,template-macro}.md`，核查 Elaboration 核心架构、增量查询层、CMTT 生成器、反射与属性以及宏系统的实际实现状态。

### 5.1 `elaboration` 内部五套并存检查/求值机制与局部调度现状

权威编译设计 `docs/compilation/elaboration.md` 与 `local-dependencies.md` 规定：Elaboration 与编译期执行围绕统一的语义表示交织推进，局部子任务在依赖未就绪时挂起等待（waiters），依赖就绪后在同一上下文中唤醒继续，候选事务（`candidate-solving.md`）隔离推测性约束并在提交后冻结稳定残余（`staging-and-freezing.md`）。

核查 `compiler/elaboration/src/program/`（单 crate 生产代码达 **98,700 行**）的真实内部结构，当前并非由单一通用调度器驱动唯一虚拟机，而是同时并存着 **5 套彼此独立或局部重叠的检查与求值机制**：

| 序号 | 检查 / 求值机制 | 核心源码位置（`compiler/elaboration/src/program/`） | 实际职责与结构性边界 |
|---|---|---|---|
| 1 | 主闭合检查器 `Checker` + VM 调用桥 | `program.rs`、`required.rs`、`normal.rs`、`expression_values/` | 驱动常规条目检查，遇到编译期求值时启动外部 `comptime_interpretor` / `comptime_compiler` |
| 2 | 开放泛型函数专用检查器 | `open_functions.rs`（**8,991 行**） | 专门处理含抽象编译期参数的开放函数体，准入受 40 行语法白名单 `describable_open_type`（`147-189`）限制，与主 `Checker` 重复实现大量表达式检查逻辑 |
| 3 | 常量分阶段部分求值器 `PartialStagedValue` | `constants.rs`（`31-1435` 行，全文件逾 3,000 行） | 在 `comptime_interpretor` 之外单独定义了一套常量部分求值状态机与代数折叠器 |
| 4 | CMTT 上下文生成器专用数据求值层 | `cmtt/generators/`（`inference.rs`、`type_inputs.rs` 等） | 专门维护生成器草稿帧（`generator_data_frame_with`）与端口/引用检查逻辑 |
| 5 | 编译期标量与模式静态窥孔折叠器 | `normal/known_patterns.rs`、`known_scalars.rs` | 在不启动 VM 的前提下，专门对若干已知形状的标量与 `match` 分支做局部静态捷径求值 |

在局部依赖调度、候选事务与冻结边界方面：
- **单调用/单 `impl` 内部的局部轮次推进已具备**：`type_resolution` 的 `calls/domain_staging.rs` 与 `implementation/applicability/` 实现了单个调用或候选选择内部的事务快照回滚与多轮参数分阶段推进，且冻结出口确实遵循了不将活动 `Term::Meta` 推断元变量直接泄漏进完成态 `nir::Package` 的基本契约；
- **跨条目 / 跨 VM 执行栈的挂起恢复缺失**：如第二章 2.4.1 节所证，一旦求值进入 `comptime_interpretor` 后遇到未决外部依赖或未闭合类型需求，VM 无法挂起当前字节码栈帧向 Elaboration 注册 waiter 并在稍后原地恢复，只能报错中止或退回整函数重算。

---

### 5.2 增量 Query 系统（`query` / `middle`）的单查询空壳现状与整包克隆

对照 `docs/compilation/incremental-queries.md`（细粒度按声明签名、类型身份、候选求解、编译期纯调用建立依赖图与失效传播的增量 Query 架构），核查 `compiler/query/`、`compiler/middle/` 与 `compiler/interface/` 的真实接线：

1. **全编译器仅注册了唯一 1 个粗粒度 Query（`hir_package`）**：
   - 查看 `compiler/middle/src/queries.rs:101-137`，`pub struct Providers` 与 `pub struct QueryCaches` 中**全编译器上下只有唯一一个字段**：
     ```rust
     pub hir_package: Arc<QueryCache<(), Arc<HirPackageBox>>>,
     ```
   - 名称解析（`name_resolution`）、模块树构建、声明签名 elaboration、Normal Form 身份构造、Trait `impl` 索引、PTC 求解、编译期函数执行、IIR 降级与物化（`materialization`）**没有任何一项接入 `middle::Db` 查询表**，全部在 `interface` / `luna` 驱动中作为整包批处理过程顺序跑完。
2. **无依赖图、无增量失效传播**：
   - `compiler/query/src/lib.rs:19-22` 的模块文档如实写明：
     > *"This layer does **not** implement a dependency graph or incremental invalidation. Cache entries live for the lifetime of a `Db`; the driver rebuilds the database for a fresh compilation. `DepNode` is a placeholder for a future dep-graph hook."*
   - 尽管 `compiler/query/Cargo.toml` 引入了 `salsa` 依赖并在 `lib.rs:5` 重导出，但生产管线完全未使用 `salsa` 的增量追踪能力，每次编译均新建 `Db` 从头跑完整包流水线。
3. **模板与派生展开直接整包深拷贝 `hir::Package`，且多项核心分支未实现**：
   - 在 `compiler/elaboration/src/program/function_templates.rs:19-20` 中，`expand` 函数一入口即执行 `let mut package = source.clone();` 克隆整个 HIR 包；
   - 紧接着在第 `24-28` 行、第 `60-64` 行与第 `66-70` 行，以下三类函数模板核心能力直接返回 `"not implemented"` 错误：
     - 带共享 CMTT 函数体的函数模板展开（`"function template expansion with a shared CMTT body is not implemented"`）；
     - 带 `where` / `requires` 子句参数或 NF 应用的函数模板子句替换（`"function template clause substitution is not implemented"`）；
     - 显式模板参数兼容性检查（`"explicit function template parameter compatibility is not implemented"`）。
   - 同样，在 `compiler/elaboration/src/program/derivation.rs:39-44` 中，任何携带子句参数的 `derive fn` 策略直接报错 `"derivation expansion requires strategy input and contract instantiation, which is not implemented"`。

---

### 5.3 CMTT、反射（Reflection）、类型构建器（Builders）与属性 / ABI 现状

逐项核对 `docs/comptime/{cmtt,reflection,attribute}.md` 与 `docs/functions/calls-and-returns.md`：

1. **CMTT（上下文模态类型论，`quote` / `splice` / `derive fn` / `quote fn`）**：
   - 过去 15 小时提交（`50c35db3`..`f7a0761a`、`475b5612`）接通了上下文数据区方法的值引用接收者更新与 `quote` 声明域特化，且严格保持了 `quote fn` 不等同于 `comptime fn`（普通实参求值一次）的语义边界；
   - 但除 5.2 节指出的共享 CMTT 函数模板体与带子句 `derive fn` 未实现外，`compiler/elaboration/src/program/cmtt/generators/type_inputs.rs:15-39`（`Checker::generator_required_type`）揭示了一项核心静态限制：当上下文代码生成器内部需要计算一个 `Type` 时，若该类型表达式含有非闭合自由绑定（`!free.is_empty()`，即依赖于生成期上下文局部输入而非在定义检查当刻就能静态闭合并算出结果身份），第 `37-38` 行直接报错拒绝：
     ```text
     contextual Type computation requires a result identity known during definition checking
     ```
2. **类型构建器（`StructBuilder` / `EnumBuilder`）**：
   - `library/meta/definitions/structs.fl:11-88` 与 `library/meta/definitions/enums.fl`（202 行）现已改为值引用 `self` 方法（如 `pub comptime fn add_field(self, name: Symbol, field_type: Type)` 与大写返回类型的 `pub comptime fn Build(self) -> Type`）；
   - 当前实现仅支持构建**无泛型参数、无 `where`/`requires` 子句的具体单态结构体与枚举**，不支持构建参数化泛型名义类型，也不能通过统一 builder 接口挂载方法 `impl`；同时其底层降级为 `nir::ExprKind::{BuildStruct, BuildEnum}`，如第二章表 2-2 所示，`comptime_compiler` 不支持这两个节点，调用 `Build` 的编译期函数必然回退树遍历解释器。
3. **反射（`library/meta/reflection/structure.fl`）**：
   - 整个 `meta` 包的反射实现目前仅有 `library/meta/reflection/structure.fl:1-46` 一个 46 行文件，仅提供 **7 个纯结构查询函数**：针对结构体的 `field_types`、`field_names`，以及针对枚举的 `group_paths`、`variant_paths`、`variant_shapes`、`variant_field_names`、`variant_field_types`；
   - `docs/comptime/reflection.md` 所规划的函数签名反射（参数名、参数类型、返回类型、效应/错误集）、Trait 成员与实现查询、字段可见性/属性读取，以及编译期目标内存布局查询（`size_of` / `align_of` / `offset_of`）在 `meta` 公开接口中均为 **0 实现**。
4. **属性与调用约定 ABI（`^attrs.abi(...)`）**：
   - `library/attrs/` 已提供基于 `Object` 的 `attrs.abi(.c)` 等属性构造器，且驱动支持 `--emit attributes` 与 `--emit merged-attributes` 对声明上挂载的属性表达式进行编译期求值与合并导出；
   - 然而，**属性到编译器类型检查与后端代码生成的消费链路尚未接通**：没有 `extern` 关键字符合规范，但带有 `^attrs.abi(.c)` 等非默认 ABI 属性的函数目前在进入完整 NIR / IIR / LLVM 调用约定降级前仍被拒绝或忽略，尚未形成真实的 C ABI 外部符号导入导出闭环。

---

### 5.4 构造宏（Construction Macros）与模板宏（Template Macros）的零实现现状

对照权威宏系统设计文档 `docs/macro/construction-macro.md` 与 `docs/macro/template-macro.md`，核查前端全链路（`lex`、`parse`、`ast`、`ast_lowering`、`hir`、`name_resolution`、`elaboration`）：

1. **构造宏（Construction Macros，`docs/macro/construction-macro.md`）—— 实现度 0%**：
   - 规范定义的 4 类构造宏定义与调用机制——`@use` 宏导入、`@path(...)` / `@path { ... }` 表达式与条目宏展开、`{{ ... }}` 词法块引用、`TokenBuffer` 词法流类型，以及 `@define_macro1`、`@define_macro2`、`^macro3`、`^macro4`——在编译器与 `library/meta` 中**完全不存在**；
   - 核查 `compiler/parse/src/statements.rs:442, 474` 对 `TokenKind::At`（`@`）的唯一解析逻辑：`@` 仅被用于解析跨包前缀路径（如 `@std.prelude`），不存在任何宏调用或宏定义语法节点。
2. **词法模板宏（Template Macros，`docs/macro/template-macro.md`）—— 实现度 0%**：
   - 规范定义的 `define id N { ... }` 词法级模板宏声明与 `$id` 替换语法在词法分析器和语法分析器中**完全不存在**；
   - `compiler/lex/src/token.rs:169` 中唯一带 `Macro` 字样的 `TokenKind::MacroContent`（识别旧式 `'{ ... }` 块）是 `OLD-2024` 时代的死代码残留，在 `parse` 与 `elaboration` 中没有任何宏展开消费逻辑。

---

## 第六章：六大内置包（`library/`）、IIR / 物化边界与全栈设计符合度综合评估

本章依据 `docs/code-organization/builtin-packages.md`、`docs/compilation/iir-and-codegen.md` 与 `AGENTS.md` §3、§5，对六个内置包的真实代码交付、`.symbol'builtin` 集中绑定纪律、可选与错误限定类型双阶段协议、`math` 双份包装、`IIR` / `materialization` 降级边界进行逐文件核查，并在章末汇总全编译器与权威设计的客观对照结论。

### 6.1 六大内置包（`library/`）真实代码体量、模块清单与基础语义边界核对

截至基线 `4119faeb`，`library/` 下六个内置包共包含 **36 个 `.fl` 源文件，合计 3,676 行代码**，各包实际交付范围如下表所示：

| 内置包 | 文件数 | 总行数 | 默认导入 Prelude 规则实际符合度 | 现存核心文件与真实能力交付状态 |
|---|---:|---:|---|---|
| `builtin` | 16 | 2,026 | 默认导入 `builtin.prelude`（符合规范；提供者自身不自注入） | `primitives.fl`（30 行，原始类型绑定）、`types/{tuple,option,result}.fl`（151 行）、`protocols/{resources,native_resources,ops,traits,iterator,conversion,patterns,meta_list_patterns}.fl`（1,160 行）、`numeric/{comparison,math_intrinsics}.fl`（623 行）、`text_impl/bytes.fl`（23 行）；已包含无分配的 `str` 字节查询与 `Once` 默认仿射协议 |
| `meta` | 11 | 1,544 | 默认导入 `meta.prelude`（符合规范） | `lib.fl`（29 行，`List` 集中绑定）、`bindings.fl`（148 行，编译器操作绑定与包装函数）、`data/{list,object,optional,errors,integer}.fl`（645 行）、`definitions/{structs,enums}.fl`（290 行，单态类型构建器）、`reflection/structure.fl`（46 行，7 项结构查询）、`numeric/scalar_math.fl`（386 行） |
| `build` | 4 | 70 | 默认导入 `build.prelude`（符合规范） | `info/{mode,target,package}.fl`（64 行）与 `lib.fl`（6 行），基于编译期 `Object` 暴露构建模式、目标三元组/字长/字节序与包元数据只读查询 |
| `attrs` | 3 | 24 | 默认导入 `attrs.prelude`（符合规范） | `calling_convention/constructors.fl`（12 行，`abi` 属性构造）、`staging/phase.fl`（4 行，`comptime_phase` 标记）与 `lib.fl`（8 行） |
| `std` | 1 | 10 | 需显式导入 `std.prelude`（符合规范） | **空壳重导出状态**：唯一文件 `library/std/lib.fl`（10 行）仅包含注释与 `pub use builtin.*; pub mod prelude { pub use builtin.prelude.*; }`；`String`、`mem` 分配器、动态集合与 I/O 均为 **0 实现**（注释注明历史草稿存放于非可执行目录 `development/library-prototypes`） |
| `verification` | 1 | 2 | 默认导入空的 `verification.prelude`（符合暂缓决定） | 唯一文件 `library/verification/lib.fl`（2 行：`pub mod prelude {}`），按作者既定安排保留包身份边界，暂缓高级程序验证接口 |

在基础语言不变量核对中，以下四项边界**在当前 `library/` 中已与规范一致**：
1. **无标准库 `Option` / `Result` 枚举**：整个 `library/` 中不存在 `enum Option` 或 `enum Result` 定义，所有可选与错误结果操作直接作用于语言原生 `?T` 与 `!E T` 类型（仅文件名 `library/builtin/types/option.fl` 与 `result.fl` 保留了历史命名）；
2. **点号路径分隔**：全部 36 个 `.fl` 文件与 `library/language-items.conf` 统一使用点分隔路径（如 `builtin.protocols.resources.Copy`），不存在 `::` 双冒号路径；
3. **`Once` 默认仿射能力定义**：`library/builtin/protocols/resources.fl:7-16` 定义了 `pub trait Once {}` 并通过单条泛型实现 `impl Once for T where T {}`（第 `10` 行）赋予所有类型默认仿射转移能力，`pub trait Clone :- Once` 与 `pub trait Copy :- Clone` 严格分层，未对标量、指针、元组、`?T` 或 `!E T` 重复枚举 `Once` 实现；
4. **`str` 与 `String` 归属边界**：不可变切片 `str` 绑定于 `library/builtin/primitives.fl:10`，`builtin` 未混入堆分配 `String`。

---

### 6.2 `.symbol'builtin` 集中绑定纪律的散落重复违规与 `TyPlaceholder` 无类型绑定限制

`AGENTS.md` §5 对 `.symbol'builtin` 的访问位置作出了严格限定：
> *“禁止在使用处直接写 `.symbol'builtin`；这里的 `symbol` 泛指任意编译器内置符号，并非仅指 Symbol 类型。必须先在六个内置包内部的集中绑定层建立具名绑定（类型使用 `typealias`，值或函数使用相应具名绑定），其余代码通过绑定名称、导入或公开接口使用。此规则同样约束内置包自身的签名、子句、impl 和函数体；已有绑定应复用，不得在各使用处重复绑定。”*

对 `library/` 全目录执行 `grep -rn "'builtin" library/` 逐行核查，当前实现存在两方面偏离：

#### 6.2.1 跨文件与跨包重复建立 `.symbol'builtin` 绑定

除集中绑定文件 `library/builtin/primitives.fl`、`library/builtin/types/tuple.fl`、`library/meta/lib.fl` 与 `library/meta/bindings.fl` 外，多个业务模块在文件顶部各自重复书写私有的 `.symbol'builtin` 绑定，未复用已有的集中绑定：

1. **`builtin` 包内部重复绑定同一编译器操作**：
   - `library/builtin/protocols/traits.fl:1-5` 直接在协议实现文件顶部绑定了 `.str_byte_length'builtin`、`.str_byte'builtin`、`.symbol_byte_length'builtin`、`.symbol_byte'builtin` 与 `.integer_representation'builtin`；
   - `library/builtin/text_impl/bytes.fl:1-2` 又在同一包内**第二次重复绑定** `.str_byte_length'builtin` 与 `.str_byte'builtin`。
2. **`attrs` 与 `build` 包重复绑定基础原始类型与 `object_get` 操作**：
   - 尽管 `builtin.prelude` 与 `meta` 已公开导出 `Symbol`、`Integer`、`Type`、`str`、`Object` 与 `compiler_object_get`，但：
     - `library/attrs/calling_convention/constructors.fl:1-2` 重新使用 `'builtin` 绑定 `typealias Symbol = .Symbol'builtin;` 与 `typealias Object = .Object'builtin;`；
     - `library/build/info/mode.fl:1`、`library/build/info/target.fl:1-3` 与 `library/build/info/package.fl:1-4` 在三个子模块中**三次重复通过 `'builtin` 绑定 `Symbol`、`Object`、`Integer`、`Type`、`str`**；
     - `library/build/info/target.fl:5`（`const target_object_get = .object_get'builtin;`）与 `library/build/info/package.fl:6`（`const metadata_object_get = .object_get'builtin;`）在 `meta/bindings.fl:15`（`pub const compiler_object_get = .object_get'builtin;`）之外**又各自重复绑定了两次 `.object_get'builtin`**。

#### 6.2.2 编译器 `compiler_operation_binding` 强制要求无类型占位符（`TyPlaceholder`）

深入核查 `compiler/elaboration/src/program/builtin_bindings.rs:4-39, 155-192` 可见，上述 32 个编译器内置操作（如 `list_length`、`list_concat`、`object_get`、`struct_field_types`、`build_struct` 等）之所以没有像 `Tuple` 和 `List` 一样成为真正的一等函数值常量，根源在于 `Checker::compiler_operation_binding`（第 `165-170` 行）的实现方式：

```rust
let ItemKind::Const(annotation, initializer) = item.kind else {
    return Ok(None);
};
if !matches!(annotation.kind, H::TyPlaceholder) {
    return Ok(None);
}
```

这段代码的实际语义是：
- 32 个编译器内置操作在编译器内部**根本没有对应的函数类型签名**，它们仅仅是一套“无类型符号别名链”；
- **一旦库作者在 `const` 绑定上写出显式类型注解**（即 `annotation.kind` 不是 `H::TyPlaceholder`），`compiler_operation_binding` 立即返回 `Ok(None)`，导致绑定失效报错；
- 这些 `const` 绑定**不能作为一等函数值读取或传参**，只能在直接圆括号调用点被 elaboration 按名字模式匹配拦截，硬编码改写为第二章 2.6.4 节列出的 32 种专用 `nir::ExprKind` 语法节点；
- 因此，`library/meta/bindings.fl:37-148` 不得不手写超过 110 行的样板包装函数（如 `pub pure comptime fn list_length(values: List<T>) -> Integer where T { compiler_list_length(values) }`），靠外层源码函数补齐类型签名与子句检查。

---

### 6.3 `?T` 与 `!E T` 双阶段协议、规范文本张力及 100% 字节码回退效应

核查原生可选类型 `?T` 与错误限定类型 `!E T` 在 `builtin` 与 `meta` 中的方法实现，可见三项关键事实：

1. **双阶段独立 Trait 实现与作者确认规范（`AGENTS.md:80`）一致，但 `AGENTS.md:80-81` 自身存在未清理的历史条文冲突**：
   - `library/builtin/types/option.fl:9-79`（`OptionalOps`）与 `result.fl:1-66`（`ErrorResultOps`）面向 runtime 阶段提供 `is_some`、`is_none`、`unwrap_or`、`unwrap_or_else`、`map`、`and_then`、`filter`、`inspect`、`or_else`、`zip_with` 等方法（观察型回调使用运行时只读指针 `*T`）；
   - `library/meta/data/optional.fl:6-84`（`ComptimeOptionalOps`）与 `errors.fl:1-71`（`ComptimeErrorResultOps`）面向 comptime 阶段提供**完全同名、无 `comptime_` 前缀**的方法，`self` 采用编译期值引用，观察型回调按值接收 `T` 而不使用任何编译期指针；这两份库代码与提交 `d3f067e5` / `41cda7ff` 确认的 `AGENTS.md` 第 80 行规则完全吻合。
   - 不过需要客观记录两处现存不一致：
     - **协议文档内部残留矛盾**：`AGENTS.md` 第 80 行写明*“可选类型与错误限定类型的方法是作者确认的例外：通过分别面向 runtime 与 comptime 的 trait 提供，两阶段保留相同方法名，不添加 `comptime_` 前缀”*，而紧接着第 81 行仍残留着早期提交 `142a9b49` 留下的未删段落*“可选类型与错误限定类型也直接使用固有实现，例如 `impl ?T where T { ... }`……不需要新增 `OptionalOps`、`ErrorResultOps` 等承载方法的 trait”*；
     - **同包其他协议仍残留 `comptime_` 前缀与字节码不兼容操作**：`library/builtin/protocols/traits.fl:21-25` 中的 `pub trait Hash` 依然将运行期与编译期方法命名为 `fn hash(self) -> u64` 与 `comptime fn comptime_hash(self) -> u64`（保留了 `comptime_` 前缀），且各标量的 `comptime_hash` 实现内部大量调用 `BitVec` 位运算操作，而 `comptime_compiler` 并不支持这些位向量表达式节点。
2. **所有调用 `?T` / `!E T` 编译期方法的函数 100% 无法在字节码 VM 中执行**：
   - 将 `library/meta/data/optional.fl` 与 `errors.fl` 的实现同第二章表 2-2 对照即可发现致命的交集：
     - 首先，`?T` 与 `!E T` 的全部编译期方法都是通过 `ComptimeOptionalOps` / `ComptimeErrorResultOps` 发起的 **`ExprKind::TraitMethod` 分派**；
     - 其次，`unwrap_or_else`、`map`、`and_then`、`filter`、`inspect`、`or_else`、`zip_with` 全部接收 **`%c comptime fn(...)` 闭包参数（`ExprKind::Closure` / `ClosureContext`）**；
   - 由于 `comptime_compiler` **同时不支持 `ExprKind::TraitMethod` 和 `ExprKind::Closure`**（`compiler/comptime_compiler/src/lib.rs:583-586` 直接返回 `None`），导致只要任何 `comptime fn` 对 `?T` 或 `!E T` 调用了哪怕一次 `.is_some()`、`.map(...)` 或 `.unwrap_or(...)`，整个函数在字节码编译阶段立即失败，100% 退回树遍历解释器 `self.eval`！

---

### 6.4 `math` 模块在 `builtin` 与 `meta` 间的 386 行镜像重复

`AGENTS.md` §3 规定：*“`math` 归入 `builtin`，通过 `builtin.prelude` 导出，其函数按 LLVM intrinsic 的泛型包装实现；不能遗漏，也不另立第七个内置包。”*

核查 `library/builtin/numeric/math_intrinsics.fl`、`library/meta/numeric/scalar_math.fl` 与 `library/language-items.conf:21-112`：
- `builtin` 确实已收纳并导出了 `math` 模块（`library/builtin/numeric/math_intrinsics.fl`，共 **386 行**，封装了 `fma`、`sqrt`、`sin`、`cos`、`exp`、`log`、`pow`、`ctpop`、`ctlz`、`cttz`、`bswap` 等 44 项标量数学与位运算泛型函数，并在 `language-items.conf:21-64` 绑定到 `host-intrinsic.*`）；
- 然而，由于编译器未能让同一份 `pure fn` 声明同时服务于运行时 LLVM intrinsic 降级与编译期 VM 求值，`library/meta/numeric/scalar_math.fl` 又**逐字镜像复制了一份同样长达 386 行的编译期数学函数声明**，并在 `language-items.conf:69-112` 中另行绑定了一套 `comptime-intrinsic.*` 语言项。同一组 44 个数学函数在内置库中被拆成两套不同声明身份维护了双份 386 行源码。

---

### 6.5 `IIR`、`materialization`、`program_verification` 与代码生成边界评估

对照 `docs/compilation/iir-and-codegen.md` 与 `AGENTS.md` §5（*“IIR 保留高级特征，不预设为 SSA；其中类型的 comptime 部分必须完成，合法 runtime 依赖仍可存在”*、*“设计每层 IR 时同步设计并实现 `Display`，dump 统一采用 Lisp 风格 S-expression”*），核查中后端管线的真实架构：

1. **S-expression `Display` 契约与非 SSA 高级结构保持度良好**：
   - 核查 `compiler/nir/src/{display,types,program}.rs`、`compiler/iir/src/{lib,cleanup,effects}.rs`、`compiler/comptime_compiler/src/lib.rs:370` 与 `compiler/ptc/src/lib.rs:1907-2050`，这四层核心数据结构均同步实现了规范的 Lisp 风格 S-expression `fmt::Display`（带括号层级与字符串转义）；
   - `compiler/iir` 保留了结构化控制流、块作用域清理计划（`cleanup::Schedule`）与代数效应传递计划（`effect_values::Plan`），未提前扁平化为 SSA 基本块，在这一点上与 `iir-and-codegen.md` 的设计一致。
2. **`IIR` 并未定义独立的去编译期化节点集，而是直接原样包裹 `nir::program::Function`**：
   - 在 `docs/compilation/iir-and-codegen.md` 的设计中，`IIR` 是完成编译期特化与类型编译期部分消解后的**统一中间层**，既向下喂给后端机器码生成（LLVM），也作为编译期虚拟机字节码降低的共同结构输入；
   - 而在现行 `compiler/iir/src/lib.rs:33-38` 中，`pub struct FunctionInstance` 直接写为 `pub function: nir::program::Function`：它没有剥离属于编译期元编程专用的 32 种 `nir::ExprKind` 变体（如 `BuildStruct`、`TypeListValue`、`ObjectEdit`、`CheckTypeAlias`），整个 `iir` crate 实际上只是给 `nir::program::Function` 套了一层携带 `InstanceKey` 的单态实例外壳并附加了 `staging` / `cleanup` / `effects` 分析表；
   - 与此同时，`compiler/comptime_compiler/Cargo.toml` 根本不依赖 `iir`，字节码编译器如第二章 2.2 节所述直接绕过 `IIR` 消费 `nir::Expr`。
3. **单态物化（`materialization`）强制要求全闭合常量且再次引入 `TupleValue` 特例**：
   - `compiler/materialization/src/`（7,627 行）对从入口可达的函数与接口分派做全程序单态闭包展开，假定所有实例键 `InstanceKey { declaration, arguments: Vec<Term> }` 均为完全闭合的静态编译期常量，无任何运行时依赖类型（`TypeRef` / `EnvironmentPlan`）擦除或见证参数传递通路；
   - 在 `compiler/iir/src/staging.rs:8-9` 中，分阶段常量折叠在生成 `InstanceKey` 时显式保留了针对元组的特例规则——将冻结后的元组值转换为 `Term::TupleValue` 塞入实例键，与其保留的 `Term::NormalForm(Tuple, ..)` 类型身份再次形成双轨映射。
4. **程序验证层（`program_verification`）与 PTC 的职责边界划分**：
   - `compiler/program_verification`（11,531 行）独立承担仿射移动检查（`Once`）、`Copy`/`Drop` 协议获取与清理点校验，而 `compiler/ptc`（3,301 行）未混入内存状态或所有权谓词，这一职责隔离符合 `AGENTS.md` §5 *“PTC 只处理类型命题；程序状态、内存与资源规格由程序验证层负责”* 的设计边界；唯一越界耦合在于第二章 2.6.3 节指出的 `luna/src/invocation.rs:145-178` 将运行时 `program_verification::copy::acquire` 反向注入到了纯编译期 VM 的存储读取权限回调中。

---

## 第七章：全栈设计契约与现行实现逐项对账矩阵及总体评估结论

为便于全局审视当前编译器（695,544 行 Rust 代码）与内置库（3,676 行 Flurry 代码）相对于权威设计文档（`docs/` 与 `AGENTS.md`）的精确位置，本章按规范文档与核心语义条款给出全量对账矩阵，并对过去 15 小时的演进性质与整体现状作出纯客观总结。

### 7.1 权威设计文档（`docs/`）与 `AGENTS.md` 硬性语义边界逐项对账总表

| 权威规范来源 | 规范定义的核心契约 | 现行代码真实状态 | 已对齐部分 | 现存偏离 / 未实现事实及源码锚点 |
|---|---|---|---|---|
| `docs/compilation/elaboration.md` & `local-dependencies.md` | 单一语义表示上 Elaboration 与 Comptime VM 交织执行；局部未决依赖挂起注册 waiter，就绪后原地唤醒 | **多套求值器并存，无跨 VM 挂起** | 单次调用与单次 `impl` 匹配内部支持多轮参数分阶段推进 | `elaboration/src/program/` 并存主 `Checker`、`open_functions.rs`（8,991 行）、`constants.rs`（`PartialStagedValue`）、`cmtt/generators` 与 `known_patterns` 五套求值逻辑；VM 遇未决依赖只能中止报错或整函数重跑 |
| `docs/compilation/candidate-solving.md` & `staging-and-freezing.md` | 候选求解隔离推测事务；冻结仅固化稳定残余与契约，严禁冻结活动推断变量、waiter 或候选事务 | **冻结边界基本成立，扫描开销为 `O(N)`** | 完成态 `nir::Package` 拒绝残留 `Term::Meta`；候选匹配支持局部回滚 | `luna/src/invocation.rs` 与 `comptime_interpretor` 在冻结出口对整棵值树重复执行 5 遍独立全树校验（2.5.2 节） |
| `docs/compilation/incremental-queries.md` | 基于细粒度声明、签名、类型身份、候选求解与纯调用的查询依赖图与增量失效 | **单查询无依赖图批处理** | 搭建了 `query` 与 `middle::Db` 容器外壳 | `middle/src/queries.rs:101-137` 全编译器仅 `hir_package` 1 个查询；`query/src/lib.rs:19-22` 明写无依赖图与增量失效；`function_templates.rs:20` 直接 `source.clone()` 克隆整包 HIR |
| `docs/compilation/iir-and-codegen.md` | `IIR` 保留高级非 SSA 特征、完成类型编译期部分、保留合法 runtime 依赖，并共同支撑 Comptime VM 与后端代码生成 | **非 SSA 成立，但未独立成层且 VM 未接入** | `iir` 保留高级控制流、清理调度与 S-expression `Display` | `iir::FunctionInstance`（`iir/src/lib.rs:33-38`）直接原样包裹含 103 变体的 `nir::program::Function`；`comptime_compiler` 完全绕过 `IIR` 直接编译 `nir::Expr`；不支持任何 runtime 类型依赖 |
| `docs/compilation/runtime-dependent-types.md` & `docs/type/dependent-types.md` | 两层类型表示（可 intern 带洞 `TypeCore` + 引用端 `TypeRef` + `EnvironmentPlan`）；共享 core 不等于完整类型相等；支持 `lift` 运行时依赖类型 | **仅实现编译期语法域升级；两层表示与运行时依赖 0% 接入** | `nominal_parameters.rs:183-559` 与 `domain_staging.rs` 支持 `<T: Type, x: T>` 在 `T = Type` 时升级 `Sort::Type` | `nir/src/types.rs:1518-1713` 定义的 `TypeCore`/`TypeRef`/`TypeInterner` 在生产代码中 **0 引用**；`EnvironmentPlan` **0 存在**；无 `lift` 语法；`program.rs:3705-3730` 拒绝一切运行时变量进入类型 |
| `docs/comptime/purity-and-normal-form.md` & `AGENTS.md` §5（NF / `Tuple` / `List`） | `F(x)` 纯求值与 `F<x>` 不展开头严格区分；NF 参数按普通 comptime 值处理，禁止为 `Tuple` / `meta.List<Type>` 设专用参数槽、角色或唯一变参特权 | **表层绑定已对齐，底层 `Term` 与白名单仍高度特化** | `.Tuple'builtin` / `.List'builtin` 改为集中 `const` 绑定；移除 `Kind::TypeList`；支持一等 `NormalFormFunction` 与同头逐点分解 | `nir::Term` 仍保留 `Tuple`/`TupleValue`/`TypeListValue`/`TypeListConcat`；`List<T != Type>` 与 `Object` 被伪装塞入 `NominalValue`；`Role::{Opaque,Tuple,TypeList}` 与 `supported_input_type_with_collections_in`（`normal_forms.rs:268-300`）拒绝一切用户 NF 类型与依赖 `Tuple<.Es = Es>`；保留 `NormalFormArgument` 第二微型 AST 与裸指针 `usize` 键 |
| `development/comptime-vm.md` & `AGENTS.md` §5（Comptime VM 与无指针规则） | 统一真实的编译期虚拟机；纯 `Type` 结果调用缓存；comptime 无指针，`self` 采用原生值引用且不耦合 runtime `Copy`/`Clone` | **双解释器并存、覆盖率不足且残留指针与 `Copy` 耦合** | 落地 71 指令槽位字节码 VM 与 `Value::ComptimeReference`；纯 `Type` 调用设有缓存结构 | `self.graph.is_some()` 时字节码 VM **100% 禁用**；43/103 种 `nir::ExprKind` 未编译（含 `Closure`、`TraitMethod`、动态 NF 调用）导致整函数回退树求值；每次调用重建 `Interpreter` 销毁 `CodeCache`；`Cache` 仅接受 `Sort::Type` 实参且 `set_scope` 全量清空；`list.append` 单次 8 遍 `O(N)` 扫描致 `O(K^2)` 复杂度与步数膨胀；仍保留 `Value::Pointer` 与 `program_verification::copy::acquire` 回调 |
| `docs/type/type-patterns.md` & `BitVec` 语义 | 一等 `Type` 模式匹配与参数化 `BitVec<n: Integer>` | **仅具体值可匹配/构造，符号位宽在类型层受阻** | 已知具体 `Type` 分支匹配可用；表达式内 `ExprKind::BitVecType` 可动态算位宽 | `Primitive::BitVec(usize)`（`nir/src/types.rs:42`）硬编码宿主 `usize`，类型签名位置（`program.rs:3835-3839`）拒绝抽象符号位宽 `BitVec<n>`；未知 `Type` 无法形成依赖负载域，无运行时 GADT 精细化 |
| `docs/type/propositional-constraints/{atoms,theory-solvers}.md` | 增量 CDCL SAT 核心 + `A01`–`A19` 共 19 类规范原子 + 11 个可插拔理论求解器 | **朴素递归 DPLL + 仅 4 类残缺原子** | 严格隔离程序内存状态；支持 `Sort::Type` 等式闭包、9/21 类 `Kind` 与双变量整数差分逻辑 | 无 CDCL 与增量回溯栈，每次 `check_theory` 从零重建并查集；**15 类规范原子（`A03`–`A09`, `A11`, `A13`–`A19`）缺失**；`Atom::Trait` 仅做同余且 `model_atom` 恒返回 `None`；无 `LAYOUT`/`SEQ`/`BV`/`MATCH`/`QUANT` 理论 |
| `docs/comptime/{cmtt,reflection,attribute}.md` & `calls-and-returns.md` | CMTT 上下文模态生成、完整声明/类型/布局反射、基于 `Object` 的属性与函数调用约定 ABI 指定（无 `extern`） | **基础数据流打通，模板/反射/ABI 消费端大面积未完** | 上下文数据方法与 `quote` 域特化可用；无 `extern` 关键字；`--emit attributes` 可求值属性 | 共享 CMTT 函数模板体与带子句 `derive fn` 报 `"not implemented"`；`generator_required_type` 拒绝非闭合 `Type` 计算；反射仅 46 行 7 个结构体/枚举查询（无函数/Trait/布局反射）；`^attrs.abi(.c)` 未接通后端 ABI 降级 |
| `docs/macro/{construction-macro,template-macro}.md` | 构造宏（`@use`, `@path`, `{{...}}`, `TokenBuffer`, 4 种宏定义）与词法模板宏（`define id N`, `$id`） | **完全未实现（0%）** | — | `lex`、`parse`、`hir`、`elaboration` 与 `library/meta` 中无任何构造宏或词法模板宏实现（`@` 仅解析跨包路径） |
| `docs/code-organization/builtin-packages.md` & `AGENTS.md` §3、§5（内置包） | 六大内置包协同交付；集中 `.symbol'builtin` 绑定不重复；`?T`/`!E T` 双阶段同名 Trait 方法；`math` 归入 `builtin`；`std` 提供 `String`/`mem`/集合/I/O | **基础协议成型，存在重复绑定、双份 `math` 与空壳 `std`** | 无 `Option`/`Result` 枚举；点分隔路径；`Once` 单条默认实现；`?T`/`!E T` 双阶段同名无前缀方法符合 `AGENTS.md:80` | `builtin`/`attrs`/`build` 多文件散落重复 `.symbol'builtin` 绑定；32 个内置操作强制要求 `TyPlaceholder` 无类型绑定；`?T`/`!E T` 编译期方法因 `TraitMethod`+`Closure` 100% 触发字节码回退；`math` 在 `builtin` 与 `meta` 各复制一份 386 行源码；`std` 仅 10 行重导出空壳 |

---

### 7.2 过去 15 小时（87 次提交，`+29,785 / -4,424` 行）演进性质的客观定性

将今日基线（`4119faeb`）与昨日报告基线进行严格差分比对，可以清晰界定这 87 次密集提交在架构光谱上的真实落点：

1. **已完成对齐的表层契约与局部能力（真实正向进展）**：
   - 清除了 `Tuple` 与 `meta.List` 在源码层的伪造递归函数体，落实了 `.Tuple'builtin` 与 `.List'builtin` 的集中 `const` 绑定及一等 `Term::NormalFormFunction` 可调用身份；
   - 删除了 `normal_forms::Kind::TypeList` 分类枚举与 `matching.rs` 中同头 Normal Form 的 `tuple_heads` 分流匹配；
   - 在字节码虚拟机与树解释器中打通了 `self` 编译期值引用（`Value::ComptimeReference`），并将 `meta` 中的 `List`、`StructBuilder`、`EnumBuilder`、`ComptimeOptionalOps`、`ComptimeErrorResultOps` 全面迁移至无指针的值引用接口；
   - 搭建起 `comptime_compiler`（3,403 行）71 指令槽位字节码编译器框架，覆盖了 60/103 种 `nir::ExprKind`；
   - 在 `nominal_parameters.rs` 与 `type_resolution` 中打通了基于拓扑替换的 `Completed Parameter Domains`，使 `<T: Type, index: T>` 支持 `T = Type` 时的多态类型实参传入。

2. **尚未触及的底层架构根基（核心偏离保持不变）**：
   - **虚拟机并未成为唯一、真实、可挂起的统一执行核心**：树遍历解释器（4.2 万行）依然是兜底主力，`self.graph.is_some()` 直接关闭字节码通道，43 种 `nir::ExprKind`（尤其是高频的 `Closure`、`TraitMethod`、动态 NF 调用、`BuildStruct`/`BuildEnum`）一旦出现即导致整函数退回树求值；每次调用从零克隆构建完整 `Interpreter` 世界并丢弃 `CodeCache`；字节码指令内嵌未降级的 `Arc<nir::Expr>`；无跨 Elaboration 依赖挂起恢复，且 `list.append` 等基础操作因反复整树扫描产生 `O(K^2)` 时间与步数膨胀；
   - **`Tuple` 与 `meta.List<Type>` 的底层结构特权仍深植于 IR 与白名单**：`nir::Term` 仍以 44 变体维持 `Tuple`/`TupleValue`/`TypeListValue`/`TypeListConcat` 与 `NominalValue` 伪装列表的双轨分裂；`Role::{Opaque, Tuple, TypeList}` 与 `supported_input_type_with_collections_in` 依然把所有用户自定义 Normal Form 类型甚至依赖形式的 `Tuple<.Es = Es>` 拒于 NF 值参数门外；`NormalFormArgument` 第二微型 AST 与裸内存地址哈希键原封未动；
   - **文档规划的核心编译基础设施仍有整块空白**：两层类型 interning（`TypeCore`/`TypeRef`/`TypeInterner` 零生产接入、`EnvironmentPlan` 不存在）、运行时依赖类型（0%）、增量依赖图 Query 系统（全编译器仅 1 个无依赖图的 `hir_package` 查询）、PTC 的绝大部分理论模块（19 类原子缺 15 类、无 CDCL）、构造宏与词法模板宏（0%）以及 `std` 标准库实体内容（仅 10 行重导出）均处于未实现或未接入状态。

---

### 7.3 总体评估结论

综合全仓 30 个编译器 crate 与 6 个内置包的源码实证核查：

当前 `luna` 编译器在**表层语言语法契约、内置库声明形态以及单点编译期特性**（集中绑定、值引用 `self`、双阶段无前缀可选/错误方法、静态与一等 NF 头不展开语义、编译期参数域语法升级、基础槽位字节码框架）上，相较昨日基线取得了明确的局部收敛；但在**深层数据表示与执行架构**上，编译器依然运行在“**44 变体特化裸树 `nir::Term` + 封闭准入白名单 + 五套局部求值器 + 每次调用重建世界的双轨（半覆盖字节码 / 全量树遍历）解释器 + 单查询批处理驱动**”的架构之上，距离 `docs/` 所定义的“**基于两层 intern 类型表示、细粒度增量 Query 依赖图、跨 Elaboration 局部协程挂起、由单一通用字节码 VM 无差别承载一切第一类 `Type` 与通用编译期值**”的通用设计仍存在系统性、结构性的代差。
