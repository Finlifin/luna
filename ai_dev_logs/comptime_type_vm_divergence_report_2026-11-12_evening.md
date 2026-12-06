# Flurry（`luna`）编译器与内置库实现—设计偏离度深度取证报告（2026-11-12 晚报）

- **评估时间**：`2026-11-12 19:23 CST`（晚间全仓取证审计）
- **评估仓库与提交基线**：`/home/fin/luna`，分支 `dev`，当前已提交 `HEAD = 3fba208b`（`2026-11-12 19:09:35 +0800`，`refactor(nir): share checked scalar expression construction`）。
- **对比历史基线**：
  1. 昨日晚报基线 `bfe8221c`（`2026-11-11 22:01:40 +0800`，`refactor(traits): share trait and inherent candidate resolution`；主体静态截面 `a00e221f`）—— `bfe8221c..3fba208b` 过去约 21 小时内共合入 **113 笔提交**（`388 files changed, +48,874 insertions, -9,337 deletions`）；
  2. 前序节点基线：`2026-11-02` 晚报（`cd892033`）、`2026-10-31` 晚报（`414e2017`）及 `2026-10-29` 首报。
- **语义权威依据**：依次为用户已确认决定、现行正式规范 `docs/`（含 `docs/comptime/*`、`docs/type/*`、`docs/compilation/*`、`docs/functions/*`、`docs/grammar/syntax`）及 `AGENTS.md`。`development/` 下的状态核对文档（含 `audit-reply.md`、`callable-input-interfaces.md`、`runtime-value-delivery.md`、`std-host-foundation.md` 等）仅作源码现状交叉印证线索，不替代 `docs/` 语义契约。
- **报告纪律声明**：严格遵守只评估实现与设计现状、不附带任何修改意见的准则；全文零改动推演、零目标架构铺陈，仅依据 `3fba208b` 真实代码与正式规范给出客观事实对照，并全程保持工作区只读以保护并行在研文件与历史报告。

---

## 1. 晚间基线全景、113 笔提交分布与十二维演进记分卡

### 1.1 `bfe8221c..3fba208b`（`11-11` 晚至 `11-12` 晚）区间体量与新增子系统

在过去约 21 小时内，`dev` 分支连续合入 **113 笔提交**，净增代码与文档 `+39,537` 行。按子系统归类，本轮推进集中在七条主线：
1. **新增第 27 个 workspace 成员 `compiler/fmt` 与 `luna fmt` / `flurryfmt` 格式化工具链**（`fcb80a2f`..`0ce64981`、`25020b4d`）：实现宽度感知的 Flurry 源码格式化器及输出等价性校验器（`src/` `12,563` 行 + `tests/` `1,432` 行 = `13,995` 行）；
2. **`std` Linux 宿主基础与 `builtin` 格式化 / `Splice` 协议破冰**（`72932b66`、`5aa91247`、`689d45c5`、`b6270f91`）：`library/std/` 从昨日 1 个空壳文件（`10` 行）扩充至已提交 **8 个 `.fl` 文件（`261` 行）**，落地基于 Linux 目标 intrinsic 的同步描述符读写、`File` 资源封装、`Layout` 算术校验与 `println` / `println_value`；`library/builtin/` 新增 `protocols/staging.fl`（`Splice` 标量实现，`106` 行）与 `protocols/formatting/{display.fl, writer.fl}`（`174` 行）；
3. **编译期字节码编译失败语义修正、宿主请求扩展与阶段指针权限剥离**（`155c133e`、`27fdc94f`、`59405db5`、`22442a92`、`fe02e531`、`c964734b`、`2c6c3beb`、`4d85821b`、`7a63879e`、`8f68c799`）：移除字节码编译 `Error::Unsupported` 向树解释器的静默 `Ok(None)` 回退；将声明前后置条件并入可挂起激活帧；把 `InvocationSession` 外部请求从关联项扩展至定义准备、Trait 方法选择与带单输出赋值许可（`AssignmentPermit`）的 `Type` 生产者队列；并从全部 5 条编译期 VM 准备路径移除了仅服务于运行时解释的 `with_budgeted_pointer_copy_permission`；
4. **PTC 整数差分理论增量可逆化**（`51f101e0`、`855ba17a`）：将 `IntLe` 差分约束图与可行 Bellman–Ford 势函数（`potential: Vec<i128>`）接入查询期 `Trail` 回滚检查点，消除了同一查询回跳时对已准入整数边的全量重算；
5. **`elaboration` 显式控制帧、探测回滚、统一输入游标与 CMTT 源字段延迟拼接**（`03908c64`..`6a564ae5`、`fc166abb`..`abb4588d`、`dec912f4`..`c15a0039`）：引入 `control::Context`、`input_facts::State`、`checking_attempts::Attempt`、`delivery.rs`、`input_routing::Cursor`、`nir::callable_types::DeclarationTelescope`、`nir::scalar_construction::expression` 以及先观察源字段再执行 `Splice` 的 `splicing::Operand`；
6. **聚合索引 NF 值实例化与 `program_verification` 声明域/栈帧加固**（`8cb77372`、`71efd6f8`、`8a60b5fa`..`f2302cee`、`511a33ae`）：补齐 `materialization` 对聚合索引 NF 值参数的 `query_value_fields` 查询，统一 `flow` / `purity` / `moves` / `contracts::inherit` / `SelectedDrop` 的完整声明域有界替换，并分离多处大型递归栈帧与兄弟标量字段写入事实保留（`flow/stores.rs`）；
7. **内置包原始绑定去重**（`c69402e4`、`7cf7f04d`）：删除 `build` 与 `attrs` 中重复的 `.Object'builtin` 和 `.object_get'builtin` 绑定，统一复用 `meta.Object`。

### 1.2 全仓 27 个活动 Rust Crate 与 6 大内置包精确代码量盘点（`3fba208b` 已提交树）

| 模块 / Crate | `src/` 行数 | `tests/` 行数 | 合计行数 | 相对昨日晚报 (`bfe8221c`) 净变化与结构事实 |
|---|---:|---:|---:|---|
| `elaboration` | `114,582` | `12,069` | `126,651` | `src/` 净增 `+6,271` 行；新增 `control.rs`、`checking_attempts.rs`、`delivery.rs`、`input_routing.rs`、`splicing.rs` 等 |
| `program_verification` | `72,067` | `731` | `72,798` | `src/` 净增 `+1,777` 行；新增 `flow/stores.rs`、整批契约继承回滚与 `SelectionEvidence`（工作区另有 `+20` 行格式化差异） |
| `comptime_interpretor` | `73,612` | `14,263` | `87,875` | **`src/` 非测试生产代码实际微降至 `31,693` 行（较昨日 `-217` 行），`src/` 内联测试增至 `41,919` 行（占 `56.95%`）** |
| `nir` | `32,267` | `27,274` | `59,541` | `src/` 净增 `+1,779` 行；新增 `callable_types.rs`、`scalar_construction.rs`、`visit/children.rs` 及 `query_value_fields` |
| `luna` | `29,533` | `302,427` | `331,960` | 新增 `fmt` 子命令、Linux `System` 宿主 intrinsic 接线、`library_std` 等端到端原生测试（另有 `benches/` `1,887` 行） |
| `type_resolution` | `16,838` | `18,828` | `35,666` | 新增 `assignment.rs` 单输出发布许可 `AssignmentPermit` 与有界 `Context`/`Index` 计量构造 |
| `fmt` *(新增)* | `12,563` | `1,432` | `13,995` | **今日新增第 27 个 crate**：Flurry AST 宽度感知格式化器、`verify` 等价校验与 `flurryfmt` CLI |
| `ptc` | `13,103` | `6,211` | `19,314` | `src/` 净增 `+662` 行；新增 `integer/{state,propagation,proof}.rs` 可逆差分图与势函数 |
| `iir` | `11,578` | `3,737` | `15,315` | 接入 `nir::scalar_construction`；函数体仍直接包裹 `nir::program::Function` |
| `materialization` | `9,314` | `1,182` | `10,496` | 接入聚合索引 NF 值字段查询 `query_value_fields` |
| `ast_lowering` | `7,791` | `0` | `7,791` | `NodeKind::LiftType` 在 `src/expr.rs:1151-1154` 落入 `emit_unsupported_node` 拒绝（`hir` 0 表示） |
| `verification_core` | `7,260` | `4,599` | `11,859` | 无结构变动 |
| `parse` | `7,056` | `2,498` | `9,554` | 无改动；宏语法未解析 |
| `hir` | `6,097` | `4,736` | `10,833` | 无改动 |
| `comptime_compiler` | `5,358` | `1,195` | `6,553` | 穷尽 `ExprKind` 匹配；新增字面量选择器常量池化，`Arc<Expr>` 载体从 4 处减至 **3 处** |
| `resolve` | `4,356` | `1,213` | `5,569` | 微调 `+1` 行 |
| `ast` / `comptime_runtime` / `lex` / `query` / `diagnostic` / `intrinsic` / `middle` / `symbol` / `comptime_executor` / `interface` / `vfs` | `9,424` | `4,543` | `13,967` | 其余 11 个基础/支撑 crate 合计保持稳定（`middle/src` 仍为 `357` 行单查询） |
| **Rust 27 Crate 合计** | **`433,799`** | **`405,238`** | **`839,037`** | 计入 `luna/benches` (`1,887` 行) 为 **`840,924` 行**；较昨日净增 `+35,291` 行 |
| **内置包 `library/` (6 包)** | **64 文件** | — | **`5,510`** | `meta` 25 文件 `2,874` 行、`builtin` 21 文件 `2,273` 行、**`std` 8 文件 `261` 行**、`build` 5 文件 `74` 行、`attrs` 4 文件 `26` 行、`verification` 1 文件 `2` 行（工作区另有在研第 65 个文件 `std/fmt_impl/parse.fl` `77` 行） |

### 1.3 十二维核心契约跨日校准记分卡（`11-11` 晚 `bfe8221c` → `11-12` 晚 `3fba208b`）

> **方法论与口径校准说明**：结合今日源码逐行复核，以下记分卡在记录今日 113 笔提交真实进展的同时，对昨日报告中需要区分语义层次的四处事实一并做精确校准：① `comptime_interpretor` 同时承担编译期 VM 与 `luna interpret` 运行时参考解释器双重角色，编译期阶段本身已在 `nir/src/phases.rs` 与 `memory.rs::observe_pointer_scalar` 拒绝指针操作，因此不能仅凭运行时共用的 `Value::Pointer` 枚举推断源码允许编译期指针；② 接口 `Progress::Contract` 在门控允许时原本即可进入 `Execution::Contract` 字节码，昨日真正同步走树求值的是普通声明级前后置条件（今日 `59405db5` 已一并迁入激活帧）；③ `docs/type/propositional-constraints/atoms.md` 允许部分模式（如 `A13`/`A18` 或谓词展开）规约为既有公式，故 `ptc::Atom` 的 4 个变体属于物理表示事实，需结合具体未实现的语义模式而非简单用 `4/19` 折算完成率；④ `builtin.math`（runtime）与 `meta.math`（comptime）同名分包对应两套不同阶段能力与 intrinsic 绑定，属于按阶段职责设立的双接口，而非无意义的同阶段代码拷贝。

| 维度 | `11-11` 晚 (`bfe8221c`) 基线状态 | `11-12` 晚 (`3fba208b`) 实测状态与日内演进 |
|---|---|---|
| **`D01` 单一字节码 VM** | `cleanup`/`effect`/嵌套输入门控；`Unsupported` 静默回退 `Ok(None)`；声明契约同步树求值；4 处 `Arc<Expr>` | **移除 `Error::Unsupported` 静默回退（`155c133e`），编译拒绝不再写负缓存或暗退树解释器；声明前后置契约迁入可挂起激活帧（`59405db5`）；池化字面量选择器后 `Arc<Expr>` 降至 3 处（`27fdc94f`）；非测试生产代码缩至 `31,693` 行。但 `cleanup`/`effect`/`depth != 0` 门控与 `nir::Expr` 直接编译未改** |
| **`D02` 跨调用缓存与世界** | `2d15c6ce` 为 `PreparedRequired` 与 `type_computations` 接入世界级 `CodeSession`；每次调用新建 `Interpreter` | **按需惰性建立 `RequiredWorld` 查询目录（消除了无查询调用的 41 trait / 232 impl 冷目录开销）；但每次调用仍新建空白 `Interpreter`，跨 `RequiredWorld` 不共享 VM 元数据，且 `luna::memoization::Invocation` 在生产前端仍为 0 调用者** |
| **`D03` 交织挂起与容器代价** | `InvocationSession` 仅支持 `AssociatedHostRequest`；前端对未决输入 0% 挂起 | **`InvocationSession` 扩展至关联项、`DefinitionHostRequest`、`MethodHostRequest` 及持 `AssignmentPermit` 的 `Type` 生产者会话（`22442a92`..`2c6c3beb`）；但普通前端源码 HIR 检查仍无法跨待执行 `Type` 生产者挂起恢复（两项正例仍 `#[ignore]`）；非标量 `List` 准入与平铺 `Object` 仍为 `O(N)`** |
| **`D04` `Tuple` / `List` 零特判** | `BuiltinCallable`、`Role`、`NormalFormArgument`、动态 NF 具名调用报错 | **合并 `input_routing::Cursor` 游标与 `nir::callable_types::DeclarationTelescope`（`fc166abb`..`abb4588d`）；但函数值仍擦除公开入口名，动态 NF `F<.Es = Es>` / `factory<.Items = items>` 仍报错（`46b601f8`）；`BuiltinCallable`、`Role`（3 变体）与 `NormalFormArgument`（10 变体）仍在** |
| **`D05` NF 头与自定义值域** | 聚合索引 NF 值在 `IIR` 缺字段查询；用户不透明 NF 0 具体值 | **修复聚合索引 NF 值参数在 `materialization` 的 `query_value_fields` 接线（`8cb77372`、`71efd6f8`）与同域抽象 `!E T` 子句恒等转发（`912d0835`）；但用户自定义 `Role::Opaque` NF 类型仍 0% 支持构造或冻结具体值，闭包与 `Code` 仍被 NF 准入拒绝** |
| **`D06` `TypeCore` / `EnvironmentPlan`** | 仅 `IIR` 两处零洞闭合 `TypeRef`，`EnvironmentPlan` 0 定义 | **今日 0 结构推进：`elaboration` / `type_resolution` / `ptc` 对 `TypeRef` 使用数仍为 `0`（`IIR` 仅零洞闭合引用），全仓 `EnvironmentPlan` 仍为 `0` 处定义** |
| **`D07` `lift` 运行时依赖类型** | `ast_lowering` 未实现 `LiftType` 降级 | **今日 0 语义变动：`NodeKind::LiftType`（仅词法/AST/`fmt` 识别）在 `ast_lowering/src/expr.rs:1151-1154` 触发 `emit_unsupported_node` 诊断并降为 `ExprKind::Invalid`，`hir` 及后续全链路 0% 实现** |
| **`D08` 符号位宽 `BitVec<n>`** | `Primitive::BitVec(usize)`；开放泛型签名直接拒绝 | **今日 0 变动：开放泛型签名位置 `BitVec<n>` 仍被前端拒绝，仅开放函数体局部注解可延迟特化** |
| **`D09` PTC 命题约束求解** | 4 种 `Atom`；除 EUF 外全量重算；含 `Trait` 时模型见证返回 `None` | **`IntLe` 差分约束图与 Bellman–Ford 势函数实现增量可逆传播与 `Trail` 回滚（`51f101e0`、`855ba17a`）；但错误行/效应行/Trait/Kind 理论仍全量重算，Tseitin 辅变量未入 `Trail`，无跨查询子句复用，含 `Atom::Trait` 时 `model_search.rs:20` 仍返回 `None`** |
| **`D10` 按需增量 Query** | `middle::Db` 仅 `hir_package` 单查询 | **今日 0 变动：`middle` 仍仅 `hir_package` 唯一查询，无跨会话磁盘指纹缓存，无声明级按需 Elaboration 查询** |
| **`D11` CMTT、模板、Builder、ABI 与工具** | 无 `Splice`；模板/派生多处未实现；`abi` 0% 降码；宏 0% | **新增 `builtin.Splice` 标量协议、CMTT quote 阶段边界修正与源字段延迟拼接 `splicing::Operand`（`c15a0039`），并交付完整 `compiler/fmt` 格式化器；但普通 `comptime` 参数跨异构 `RuntimeTarget` 隐式拼接、未调用生成器抽象输入、泛型/函数/Trait Builder、布局反射、`^attrs.abi(.c)` 降码与宏仍未实现** |
| **`D12` 内置包与阶段边界** | 53 文件；`std` 10 行空壳；5 处 comptime 入口挂指针权限；旧名回退仍在 | **扩至 64 文件 `5,510` 行：`std` 落地 8 文件 `261` 行 Linux I/O 与 `println`；`build`/`attrs` 移除重复 `Object` 原始绑定；移除全部 5 处编译期 VM 指针复制权限（`4d85821b`、`7a63879e`）及 `"comptime_eq"`/`"comptime_hash"` 旧名回退（`8f68c799`）。运行时 `str` 内存来源仍报未实现（迫使 `std` 文本 API 全用 `comptime`/`where text: str`），完整 sysroot 因 `panic`/`String`/allocator 仍未闭环** |

---

## 2. 编译期虚拟机（Comptime VM）、字节码边界、宿主挂起协议与阶段隔离取证

### 2.1 字节码编译失败语义收紧、`Arc<Expr>` 缩减与未解除的引擎分流门控

对比昨日基线，编译期执行子系统在 `bfe8221c..3fba208b` 完成了三项实质性收口，同时保留了明确的双引擎边界：

1. **生产代码净缩减与编译拒绝去回退化（`155c133e`）**：
   - 剥离 `#[cfg(test)]` 与 `*tests.rs` 后，`compiler/comptime_interpretor/src` 的非测试生产代码从昨日的 `31,910` 行降至 **`31,693` 行**（内联测试增至 `41,919` 行，占 `src/` 总行数 `73,612` 行的 `56.95%`）；
   - 在 `compiler/comptime_interpretor/src/bytecode.rs:721` 的 `compile_bytecode` 与 `compiler/comptime_compiler/src/lib.rs` 中，原先捕获 `Err(Error::Unsupported)` 后返回 `Ok(None)`、写入空代码缓存并静默切换至 AST 树求值器的路径已被删除。现在字节码编译器对 `nir::program::ExprKind` 采用穷尽匹配，遇到未实现节点、超预算或超深度时直接返回带源码位置的编译错误，且代码缓存仅存储真实可执行字节码程序，不再把编译失败伪装成执行模式选择。
   - 需要客观区分的是，字节码编译器当前明确拒绝的 13 种 `ExprKind` 节点并非同质缺口：其中 6 种指针操作原本就在编译期阶段被 `nir/src/phases.rs` 禁止；`StagedValue` 与 `TemplateEqual` 服务于尚未闭合的分期值或运行时可调用身份比较；而 5 种代数效应节点与携带残余参数绑定的动态 NF 调用则是当前编译期执行（字节码与树求值两侧共同）尚未支持的真实能力边界。

2. **声明级前后置契约并入可挂起激活帧（`59405db5`）与剩余 3 处 `Arc<Expr>` 载体（`27fdc94f`）**：
   - 接口调用侧的 `Progress::Contract` 在字节码可用时原本即可进入 `Execution::Contract`；今日 `59405db5` 进一步把普通函数声明的前置条件与后置条件从 `prepare_invocation` / `finish_invocation` 的同步树求值中迁出，交由同一激活帧按 `Entry(index) -> Body -> Exit(index, result, returned)` 顺序推进，使契约内部的关联项宿主请求也能挂起并原位恢复而不重跑前序条件或函数体；
   - `27fdc94f` 新增 `comptime_compiler/src/constants.rs`，将借用的字面量选择器池化为带类型常量 `Arc<Constant>`，消除了 `leaf_inputs::Selector::Literal(Arc<Expr>)`；目前 `comptime_compiler/src` 仍直接编译 `nir::Expr`（对 `iir` 零依赖），残留 **3 处** `Arc<Expr>` 语法树载体：`src/lib.rs:171`（`Op::TypeInputPlan.expression`）、`src/lib.rs:441`（`Op::DefaultArgument.value`）与 `src/closures.rs:10`（`Constructor.body`）。

3. **字节码可用性门控与树解释器并存现状**：
   - `bytecode.rs:760-765` 的总门控保持不变：`self.comptime_only && self.bytecode_enabled && self.cleanup_schedule.is_none() && self.effect_state.environment.is_empty()`，且嵌套分期输入在 `bytecode.rs:833` 仍受 `depth == 0` 门控限制；
   - 携带资源清理调度的执行、显式参考执行（`luna interpret`）以及嵌套 `depth > 0` 的分期输入求值仍运行在 `comptime_interpretor/src/lib.rs` 的 AST 树解释器之上。

### 2.2 宿主请求挂起协议扩展（`InvocationSession`）与前端源码未决域的真实断点

1. **`InvocationSession` 三类宿主请求与 `AssignmentPermit` 单输出发布许可**：
   - 在 `compiler/comptime_interpretor/src/invocation/host.rs:16-20` 与 `session.rs` 中，可挂起会话已从昨日单一的关联项选择扩展为三类显式宿主请求：`HostRequest::Associated`、`HostRequest::Definition`（`c964734b`，拆分 `struct`/`enum`/`newtype` 定义构造的请求发出、外部 `Prepared` 收据准备与回传核验安装）以及 `HostRequest::Method`（`2c6c3beb`，在 Trait 方法选择等待期间保留已检查接口契约与调用准备进度，避免重跑普通实参）；
   - 在 `compiler/type_resolution/src/assignment.rs:9-60` 与 `compiler/elaboration/src/type_computations.rs`（`22442a92`、`fe02e531`）中，新增了不可复制的 `AssignmentPermit`，在 `Type` 生产者启动时保留目标推断变量发布权而不再独占借用整个 `InferenceContext`，允许暂停期间推进无关推断或交错运行多个独立 `Type` 会话，且 `PreparedRequired` 的查询目录改为首次发生类型/成员查询时才按需建立。

2. **尚未打通的核心交织边界**：
   - 尽管 VM 侧已具备上述请求挂起能力，`elaboration` 的源码函数检查器本身仍是同步栈式递归：当普通可调用体签名或子句收集器的元素类型依赖某个尚待求值的 `Type` 生产者（如 `count<.values = [1, 255], Byte()>()` 或 `identity<Byte(), true>(9)`）时，前端既不能挂起当前 HIR 表达式检查帧等待生产者完成，也不能把未完成源码片段交由原激活帧恢复。`compiler/luna/tests/ordinary_callable_types.rs` 与 `ordinary_clause_collectors.rs` 中的两项对应正例在 `3fba208b` 下运行依然失败并保持 `#[ignore]`；
   - 跨查询世界层面，每次编译期调用依然创建新的 `Interpreter` 实例；不同 `RequiredWorld` 之间不共享 VM 声明元数据，且结果级记忆化缓存 `luna::memoization::Invocation`（`comptime_executor::Cache`）在 `compiler/elaboration/src` 中的调用次数仍为 **`0`**（`CodeSession` 则已在 `PreparedRequired` 与 `type_computations` 中按单一不可变世界复用字节码）。

### 2.3 “编译期无指针”阶段隔离复核、5 处冗余权限清理与容器 `O(N)` 边界

1. **运行时参考解释器共用枚举与编译期阶段拒绝的严格区分（`4d85821b`、`7a63879e`）**：
   - `comptime_interpretor` 在架构上同时承担 `luna interpret` 运行时参考执行，因此 `Value::Pointer` 与 `eval_pointer` 留在解释器枚举中服务于运行时指针语义；在编译期阶段，`nir/src/phases.rs` 与 `phases/comptime_storage.rs` 拒绝编译期函数体中的指针运算与指针存储域，`memory.rs::observe_pointer_scalar` 对 `comptime_only` 实例亦直接拦截（同时允许 `Type` 值合法描述 `*T` 或在 `quote` 内生成运行时指针代码）；
   - 昨日报告指出的“5 条纯编译期 VM 构造路径仍挂载 `with_budgeted_pointer_copy_permission` 并重复克隆 Copy/Drop 权限目录”已在今日 `4d85821b` 与 `7a63879e` 中彻底清除：全仓检索确认，目前 `with_budgeted_pointer_copy_permission` 在生产代码中**仅剩 `compiler/luna/src/execution.rs:424`（运行时参考执行入口）唯一一处调用**，编译期值引用与更新完全通过自身存储槽/lens 与值准入协议工作，不再借道运行时指针权限回调；
   - 同时，`8f68c799` 删除了 `elaboration/src/key_protocols.rs` 中残留的 `"comptime_eq"` / `"comptime_hash"` 字符串回退分支（全仓 `elaboration/src` 中匹配数为 `0`），编译期键相等与哈希完全按规范 Trait 身份选择。

2. **容器表示与检查开销现状**：
   - `ListValues` 的持久平衡树对闭合统一标量列表具备 `O(1)` 摘要快路径，但对含抽象参数作用域的列表、非标量列表（如 `meta.List<Type>`）的接收世界逐项类型准入（`value_types.rs`）以及触发 `Deref<Target = [Value]>` 切片物化的路径仍为 `O(N)`；`comptime_runtime/src/object.rs` 的 `Object<V>` 仍为平铺 `Vec<Entry<V>>`，单次字段增删改与跨边界检查均为 `O(N)`。

---

## 3. `NormalForm`、可调用输入接口与内置角色特权深度取证

### 3.1 统一输入游标、共享 `DeclarationTelescope` 与聚合值索引落地（`fc166abb`..`abb4588d`、`8cb77372`、`71efd6f8`）

围绕“NF 参数按签名接收普通 `comptime` 值，消除各自独立的绑定与收集循环”的设计边界，今日在前端、`nir` 与 `materialization` 合入了三组关键实现：

1. **统一参数路由游标 `input_routing::Cursor` 与 `type_input_slot` 退役（`fc166abb`、`691f9a02`、`d6950e39`）**：
   - 新增 `compiler/elaboration/src/program/input_routing.rs`（`371` 行）与 `input_routing/cursor.rs`（`388` 行），将普通函数调用、流式元组实参包与声明/NF 子句输入规划收敛到同一套 `Entry<Name>` / `Cursor<Name>` 选择器上；
   - `declaration_inputs/progress.rs` 将源码求值顺序（`schedule`：显式实参按源码序、省略默认值按声明序）与域就绪检查顺序（`checked_order`）显式分离，彻底删除了原先平行的 `type_input_slot` 与 `prepared_type_inputs` 专用循环。

2. **共享有界参数望远镜 `nir::callable_types::DeclarationTelescope`（`abb4588d`）**：
   - 新增 `compiler/nir/src/callable_types/telescope.rs`（`69` 行），由普通源码函数类型、编译期函数类型与 `normal_forms::Head` 元数据共同使用；
   - 每个参数在入表前通过单遍重写 `abstract_parameter_indices` 完成外层 `Bound` 位移与前置 `Rigid` 抽象，纳入调用方燃料预算，消除了以往先复制 `Head` 域列表再分两次重写的开销与阶段检查中 `.ok()` 吞掉预算错误的隐患。

3. **聚合索引 NF 值参数的 `IIR` 字段查询闭环（`8cb77372`、`71efd6f8`）**：
   - `compiler/nir/src/normal_forms.rs:707-760` 新增有界 `query_value_fields`，并接入 `materialization/src/lib.rs`（`L2325, 2548, 2623, 2702`）、`nir/src/function_parameters.rs:33` 与 `nir/src/trait_parameters.rs:636, 677` 共 7 处值准入边界；
   - 昨日在具体 `IIR` 物化阶段受阻的聚合索引 NF 值用例（`development/repros/aggregate-index-layout.fl`）由此通过，同时 `912d0835` 修复了同域抽象 `!E T` 错误结果子句参数在恒等转换下的保留转发。

### 3.2 仍然存续的内置角色特权、用户不透明 NF 空值域与动态具名调用失败

在肯定上述通用化进展的同时，逐行核查 `nir` 与 `elaboration` 可见，以下四道结构边界在 `3fba208b` 依然存在：

1. **`BuiltinCallable`、`Role::{Opaque, Tuple, TypeList}` 与 `NormalFormArgument` 尚未退场**：
   - `compiler/nir/src/normal_forms.rs:16-19` 仍保留双变体 `BuiltinCallable::{List, Tuple}`，`L65-71` 仍保留三变体 `Role::{Opaque, Tuple, TypeList}`；
   - `compiler/nir/src/program.rs:342-383` 的 10 变体微缩语法树 `NormalFormArgument` 仍在承载待定接收域参数（尽管其中的代码块与条件分支已在 `4830092f` + `03908c64`..`6a564ae5` 共享 `block_regions` 检查）；
   - 需要客观区分的是：前端将 `[...]` 列表语法降级为 `H::List`（`elaboration/src` 共 15 处引用）以及在 `nir::Term` 中区分类型头 `Term::NormalForm` 与积布局/元组值视图本身属于正常的语法降级和结构投影，**真正的通用性偏离在于下游值域准入与集合组装对 `Role::Tuple` / `Role::TypeList` 的排他性依赖**。

2. **用户自定义 `Role::Opaque` NF 类型仍无法构造或准入任何具体值**：
   - 在 `compiler/nir/src/value_admission.rs` 与 `elaboration/src/program/normal_terms.rs` 中，只有 `Role::Tuple` 与 `Role::TypeList` 拥有具体编译期值准入与结构验证路径；
   - 用户在源码中定义的 `pure comptime fn Identity<T> -> Type { T }` 虽能保留不展开的不透明头身份并声明符号参数 `<T, x: Identity<T>>`，但整个编译器与内置库至今不存在任何构造、冻结或传递 `Identity<bool>` 具体居民值的机制；捕获环境的闭包与 CMTT `Code` 值亦继续被 NF 值准入拒绝。

3. **动态 NF 函数值擦除公开入口名，具名供应 `F<.Es = Es>` 依然失败（`46b601f8`）**：
   - 如 `development/callable-input-interfaces.md` 所核实，`Term::NormalFormFunction(inputs, collector)`、声明 `Head` 及跨包元数据 wire tag `35` 目前仅保存位置参数类型列表与可选 `collector` 槽位下标，未保存公开参数入口名、默认提供者或槽位适配协议；
   - 因此在 `compiler/elaboration/src/program/normal.rs:532-584`（`dynamic_normal_form_application`）中，通过函数值、类型别名或高阶转发调用动态 NF 头时，任何具名实参供应（如 `F<.Es = Es>` 或 `factory<.Items = items>`，见 `development/repros/{dynamic-nf-named-input,dynamic-nf-builtin-input,dynamic-nf-interface-forwarding}.fl`）仍在 `normal.rs:570-573` 直接报错 `"dynamic normal-form collection currently requires positional elements"`。这一缺口直接与 `AGENTS.md` 第 5 节“已有完整参数列表时优先具名赋值 `Tuple<.Es = Es>`”在动态高阶场景下形成碰撞。

---

## 4. 运行时依赖类型、`IIR`、`program_verification` 与 `PTC` 求解器深度取证

### 4.1 `TypeCore` / `TypeRef`、`lift`、符号位宽 `BitVec<n>` 与 `IIR` 结构现状

1. **`TypeCore` / `TypeRef` 与 `EnvironmentPlan`（今日零变动）**：
   - `compiler/nir/src/types.rs:1604-1805` 定义了 `TypeCore`、`TypeInterner` 与 `TypeRef`；但在生产管线中，`elaboration`、`type_resolution` 与 `ptc` 对 `TypeRef` 的引用数均为 **`0`**，仅 `compiler/iir/src/lib.rs:42`（`CallableIdentity.signature`）与 `compiler/iir/src/template_storage.rs:10`（`TemplateStorage.logical_type`）两处以零洞空参数表 `vec![]` 绑定闭合类型；
   - 规范 `docs/compilation/runtime-dependent-types.md:153` 定义的有序运行时环境取得计划 `EnvironmentPlan` 在整个 `compiler/` Rust 代码库中仍为 **`0` 处定义**。

2. **`lift` 表达式与泛型签名符号位宽 `BitVec<n>`（今日零语义变动）**：
   - `NodeKind::LiftType` 仅存在于 `ast`、`parse`（`expressions.rs:325`）及今日新增的格式化器 `fmt/src/exprs.rs:494` 中；进入 `compiler/ast_lowering/src/expr.rs:1151-1154` 时直接落入通配分支 `self.emit_unsupported_node(&format!("{:?}", other), span)` 并产生 `ExprKind::Invalid`，`compiler/hir` 与 `compiler/elaboration` 中均无 `LiftType` 节点或语义处理；
   - `compiler/nir/src/types.rs:42` 的 `Primitive::BitVec(usize)` 仍只携带具体宿主 `usize` 位宽；开放泛型签名位置的 `BitVec<width>` 在 `compiler/elaboration/src/program.rs:3782-3785` 因宽度仍为抽象编译期值而直接报 `"BitVec width is still an abstract comptime value; symbolic widths are not supported at this type formation boundary"`。

3. **`iir::FunctionInstance` 与受检标量表达式构造（`3fba208b`）**：
   - `compiler/iir/src/lib.rs:82-87` 的 `FunctionInstance` 仍直接内嵌 `nir::program::Function`（含 104 变体 `nir::program::Expr` 函数体、前后置契约与默认值），未定义独立的 `IIR` 指令集；
   - 今日最新提交 `3fba208b` 新增 `compiler/nir/src/scalar_construction.rs:42-123`（`scalar_construction::expression`），统一了 `iir/src/staging/frozen.rs`、CMTT 代码方法契约替换与 `program_verification/src/flow.rs`（含 `char` Unicode scalar 区间 `[0, 0x10ffff]` 观察）对已完成标量值的受检字面量构造、位宽校验与显式 `TargetData` 检查。

### 4.2 程序验证层（`program_verification`）10 笔加固、地址键核实与 `str` 来源缺口

1. **声明域替换统一、契约原子继承、栈帧隔离与兄弟字段写入保留（`8a60b5fa`..`f2302cee`）**：
   - 新增 `compiler/program_verification/src/declarations.rs`（`210` 行），在 `purity.rs`、`moves.rs`、`rejection.rs` 与 `flow.rs` 之间按不可变 `Package` 共享有界声明参数域目录，将超预算统一归类为 `Unknown(BudgetExhausted)` 而非误报 `InvalidSignature`，并使 `D = Type, item = u8` 这类依赖值完成为 `Type` 的契约、纯度、移动与 `Drop` 选择（`drop/evidence.rs` 的 `SelectionEvidence`）保持一致；
   - `contracts.rs`（`9e3509d7`）改为只读准备全部继承方法草稿并在全部弱化证明通过后原子提交，消除了方法声明顺序影响跨方法前提观察的漏洞；
   - `flow/operations.rs`（`817` 行，`912d0835`）与 `nir/src/visit/children.rs`（`369` 行，`74dd9fec`）拆分了大型递归匹配栈帧与回调重入栈帧（`general_expression` 入口栈帧从约 `153 KiB` 降至 `56 B` 分派帧）；
   - `flow/stores.rs`（`191` 行，`f2302cee`）基于地址根版本与结构记录不相交字段投影，在指针写入兄弟字段（如 `writer` 先写 `bytes` 再递增 `count`）时保留不重叠机器整数/布尔读取事实。

2. **裸指针地址键的真实性质核实与生命周期边界**：
   - 核实 `compiler/program_verification/src/memory.rs` 可知：昨日清点出的裸指针转型（`expr as *const Expr as usize`）在 `memory.rs` 中实际用作 `HashMap` 查找键，而闭包候选序列顺序则由确定性的递增序号 `self.local_code.len()`（`memory.rs:3007, 3172, 3260, 3872`）决定，并非直接按堆地址做 `BTreeMap` 字典序输出；
   - 但与此同时，如 `optimization.rs` 与 `solvers-resources-and-lowering.md` 所记录，临时 AST 节点地址依然承担着当前私有树内的 proof site 身份（要求改写前先分离共享闭包且不能移动未消费节点），尚不具备跨树克隆或可序列化的稳定 `NodeId` 身份。

3. **运行时 `str` 内存来源（provenance）依然硬报错拦截**：
   - `compiler/program_verification/src/memory.rs:621-623`（`callable_fields`）与 `L717-719`（`pointer_input_layout`）对 `Primitive::Str` / `BorrowedInputLeaf::Text` 依然硬编码返回 `"string-view memory provenance is not implemented; str requires its backing character storage to remain valid"`；
   - 独立分析命令 `luna analyze text-regions` 虽能计算局部 `TextRegionSummary`，但尚未接入调用边界、捕获、清理计划与资源检查主干。

### 4.3 `PTC` 命题约束求解器：`IntLe` 增量可逆化落地 vs. 其余理论与 `Trait` 见证边界

1. **今日核心突破：`IntLe` 差分约束图与可行势函数的增量可逆维护（`51f101e0`、`855ba17a`）**：
   - 新增 `compiler/ptc/src/integer/state.rs`（`478` 行）、`integer/propagation.rs`（`103` 行）与 `integer/proof.rs`（`269` 行），并接入 `compiler/ptc/src/theory_state.rs:79-328`；
   - `integer::State` 在查询生命周期内持久维护差分边表、邻接表 `outgoing`、可行 Bellman–Ford 势函数 `potential: Vec<i128>` 以及回滚日志 `undo: Vec<(usize, i128)>`，每个决策层 `Layer` 同步保存 EUF 检查点与 `integer::Checkpoint { edges, updates }`；
   - 新准入 `Atom::IntLe` 文字时，`State::stabilize`（`integer/state.rs:97-148`）仅从新增边的源顶点出发做增量松弛检测负环，回跳或超预算冲突时通过预计费的 `rollback` 精确恢复旧势函数与邻接表；理论传播 `explain`（`integer/propagation.rs:48-102`）直接复用同一差分图导出经 `check_bound` 校验的 `IntegerBoundProof`，无需在每次传播时重建整张差分图（仅独立冲突最小化与重放入口 `Search::theory` 仍调用全量 `integer::solve`）。

2. **尚未增量化的其余理论、物理原子表示与 `Atom::Trait` 模型见证盲区**：
   - **其余三组理论仍每次全量重算**：在 `compiler/ptc/src/lib.rs:1589-1777`（`type_theory_with_classes`）中，① 一旦项图中出现 `Term::Computation` 或 `Term::ErrorResult`（`has_rows == true`，`L1596-1603`），增量同余议程 `congruence::Agenda` 即被禁用，退回 `O(N^2)` 全量项对扫描并重算错误行/效应行视图；② `trait_truths`（`L1731-1747`）与 ③ `kinds`（`L1748-1776`）每次检查及传播仍新建集合重扫全部原子；Tseitin 根辅助变量亦尚未并入主 `Trail`，且无跨查询学习子句缓存；
   - **规范 `A01`–`A19` 模式与 `ptc::Atom` 4 变体的对应现状**：`compiler/ptc/src/lib.rs:42-47` 的物理 `Atom` 枚举包含 `TypeEqual`、`IntLe`、`Kind`、`Trait` 4 个变体。按 `docs/type/propositional-constraints/atoms.md` 契约，部分模式允许由既有公式组合或展开承担，但当前围绕定宽位向量比较（`A14`/`A15`）、独立开放错误行子集/不相交（`A17`/`A18`）、结构槽/头形状匹配观察（`A05`–`A07`）、`Any` 相容/子类型（`A08`/`A09`）与 `NotSized`（`A11`）的一般命题求解与正负证据仍未完整覆盖；
   - **含 `Atom::Trait` 时的联合模型见证断层未变**：`compiler/ptc/src/model_search.rs:14-23` 的 `Search::witness` 一旦扫到任何 `Atom::Trait(_)` 原子（`L20-22`），立即返回 `None`，将该查询降级为 `Outcome::Unknown { reason: UnknownReason::UnvalidatedModel, .. }`（这也正是完整迭代器测试组中 `ordinary_for_prefers_direct_iteration_and_converts_generic_inputs` 当前触发 `UnvalidatedModel` 的直接原因）。

---

## 5. `elaboration` 控制帧演进、单查询 `Db`、CMTT 跨阶段交付、元编程与新增 `fmt` 工具链取证

### 5.1 `elaboration` 显式区域帧栈落地 vs. 源码级激活挂起的未通边界

在 `03908c64`..`6a564ae5` 系列提交中，`compiler/elaboration/src/program/`（共 126 个 `.rs` 文件、`114,582` 行已提交代码）对内部控制状态与试探回滚做了系统性收束：

1. **已落地的显式帧、检查点与路由模块**：
   - **`control.rs`（`156` 行）与 `input_facts.rs`（`138` 行）+ `required/inputs.rs`（`301` 行）**：将原先散落在 `Checker` 顶层字段中的函数返回观察、循环目标与局部依赖输入事实（含外层已供应只读输入快照 `required::inputs::Scope`）抽离为支持 `std::mem::take` 隔离和 S-expression `Display` 的独立结构，修复了嵌套 required 默认值（如 `cmtt::generator_clause_domains_depend_on_prior_value_indices`）丢失外层已供应子句值的问题；
   - **`checking_attempts.rs`（`379` 行）与 `branch_probes.rs`（`217` 行）**：以带 `#[must_use]` 单出口断言的 `Attempt`（`Disposition::{Commit, Probe, RetainCode}`）与 `LexicalCheckpoint` / `StorageCheckpoint` 取代手工布尔开关，且 CMTT 回滚仅保留值图快照（`OwnedGraphCheckpoint::capture_retained`，`00bebad4`），不再为回滚点重复构造表示包与临时 VM；
   - **`block_regions/driver.rs`（`519` 行）、`conditionals.rs`（`605` 行）与 `delivery.rs`（`291` 行）**：将普通块、待定上下文块、普通 `if`、部分上下文 `if` 与待定上下文 `if` 五条路径并入显式 `Vec<RegionFrame>` 迭代栈 `drive_check_region`，并将可选/错误结果包装收束至 `delivery::check_delivery` 后继循环；
   - **`function_bodies.rs`（`123` 行）**：统一包级函数体检查与 required 依赖函数准备入口（`Defaults::CallPlan` 不强求检查未引用的破损默认参数）；同时 `d43fef03` 修复并解除了 `compiler/luna/tests/source_reflection.rs:851`（`computed_normal_form_receiver_keeps_live_clause_inputs`）的 `#[ignore]`。

2. **全仓剩余 `#[ignore]` 用例盘点与源码挂起仍未打通的四处硬边界**：
   - 全仓静态扫描确认：`elaboration` 与 `fmt` 内部为 `0` 处 `#[ignore]`，`compiler/luna/tests/` 共存 **5 处 `#[ignore]`**：
     1. `ordinary_callable_types.rs:214`：`computed_type_inputs_can_complete_a_dependent_callable_signature`（`identity<Byte(), true>(9)`）；
     2. `ordinary_clause_collectors.rs:455`：`pending_clause_domains_can_wait_for_a_type_producer`（`count<.values = [1, 255], Byte()>()`）；
     3. `function_template_local_definitions.rs:420`：泛型默认值 P3 纯度/复制证据未决；
     4. `predicate_calls.rs:93`：编译期调用稳定性需阶段感知的值引用证据；
     5. `nesting.rs:9`：宿主栈边界回归的子进程辅助入口。
   - 前两项普通调用正例之所以依旧失败，是因为：
     - `drive_check_region` 仍是借用 `&mut Checker<'p, 'h>` 与 `&'b hir::Expr<'h>` 的同步 Rust 循环，无法将半途检查现场封装为跨调用存活的可恢复任务；
     - 块与 `if` 之外的子表达式（`match`/`when` 分支、函数调用、字段投影等）仍走同步递归栈 `destination.check_expression(self, expr)`（`driver.rs:410`）；
     - `PreparedRequired` 在启动 VM 前仍要求先产出完整受检的根 `nir::Expr` 函数体；
     - `dynamic_instances.rs:157-165` 一旦发现可调用签名仍引用待求值的子句输入即刻报错退出，而 `declaration_inputs.rs` 的 `InputChecking::Typed` 仍无法让列表字面量 `[1, 255]` 挂起等待后置位置实参 `Byte()` 完成元素域。

### 5.2 按需增量 Query 架构现状：`middle::Db` 仍仅唯一查询

`compiler/middle/src/queries.rs`（`221` 行）在今日零改动：全仓唯一注册并缓存的查询仍是整包级 `HIR_PACKAGE`（`hir_package(&self, key: ()) -> Arc<HirPackageBox>`）。声明签名、类型解析、编译期求值、IIR 实例化、资源验证与代码生成均未接入按需增量 Query 图，亦无跨会话磁盘缓存。

### 5.3 CMTT 跨阶段值交付（`Splice`）、函数模板、自动派生、`^attrs.abi(.c)` 与宏现状

1. **`builtin.Splice` 落地与跨阶段值交付现状分裂（`72932b66`、`17933e65`、`c15a0039`）**：
   - `library/builtin/protocols/staging.fl` 定义了含关联目标类型的公开协议 `pub trait Splice { assoc RuntimeTarget: Type; fn splice(comptime data: Self) -> RuntimeTarget; }`（绑定于 `library/language-items.conf:53`），为 20 种标量/单位类型提供身份实现；
   - `compiler/elaboration/src/program/splicing.rs`（`193` 行）修复了 `pure comptime` 生成器 `quote` 体内的运行时值上下文判定（`runtime_value_context`，`17933e65`），并引入 `splicing::Operand::{Source, Value}`（`c15a0039`），使命名常量、已供应生成器快照与编译期调用在嵌套字段投影期间先停留在源域观察，仅在最终进入运行时值流时触发一次 `Splice`（避免了外层无 `Splice` 容器被提前转换失败）；
   - **尚未打通的跨阶段交付缺口**（均有 `development/repros/` 复现实例对应）：① 普通运行时函数的 `comptime` 参数仍直接按源域核对运行时预期域并由 `iir::staging::wrap` 恢复为局部 `let`，当 `RuntimeTarget != Self` 时（`staged-parameter-splice.fl`）直接报类型不匹配，当源为 `str` 且被多次读取时（`staged-text-observations.fl`）报 `use of unavailable value`；② `quote` 主体直接读取未投影的 `generator_data` 局部变量仍跳过同域 `Splice` 副作用（`quoted-data-splice.fl`）；③ 生成器定义期检查遇到尚未供应的 `Argument::Data(None)` 输入时（`quoted-source-staged-argument.fl`、`quoted-source-callback.fl`、`staged-code-input.fl`），即使生成器未被调用也会提前报 `required comptime input ... is not available`。

2. **函数模板、自动派生、定义属性（`^attrs.abi(.c)`）与宏系统**：
   - **`function_templates.rs`（`992` 行 + 7 子模块）**：支持单主体输入的 `fn!` 模板展开，但多主体或零主体输入在 `L76` 拒绝，延迟模板参数相容性与显式参数协议相容性在 `L36` 与 `L248` 仍报 `"not implemented"`；
   - **`derivation.rs`（`program/derivation.rs` `553` 行）**：仅支持顶层显式指定策略 `derive Trait for Target with Strategy;`；尽管 `src/derivation.rs` 已单测 `Registry` 默认策略注册表，但 `program/derivation.rs:123` 对省略 `with Strategy` 的默认策略选择仍硬报 `"elaboration is not implemented for default strategy selection"`，块内局部 `derive`（`L119`）、计算型策略表达式（`L130`）、带子句参数的 `Deriver`（`L40`）及泛型策略输入环境（`L148`）均被拒绝；
   - **`^attrs.abi(.c)` 定义属性（`attributes.rs:80-86`）**：仅 `--emit attributes` 与 `--emit merged-attributes` 检查模式可求值并展示 `{abi: .c}`；进入正常编译（`!inspect_only`）时，除 `"comptime_phase"` 外的任何属性键均在 `attributes.rs:84` 报错 `"elaboration is not implemented for definition attribute or modifier \`abi\`"`，类型系统调用检查与 LLVM C ABI 降码均为 **`0%`**；
   - **构造宏与模板宏**：除词法器 `lex` 切分 `TokenKind::MacroContent` 以及新增 `fmt/src/bridge.rs` 做纯词法排版桥接外，`parse`、`ast`、`ast_lowering`、`hir` 与 `elaboration` 对 `define` 模板宏、`@path(...)` / `@path{...}` 构造宏、`$id` 调用与 `{{ ... }}` 词法缓冲的语法解析与展开实现均为 **`0%`**。

### 5.4 新增第 27 个 Crate：`compiler/fmt`（`13,995` 行）与 `luna fmt` 核查

今日合入的 `compiler/fmt`（`src/` 14 个文件 `12,563` 行 + `tests/` 3 个文件 `1,432` 行）补齐了单二进制 `luna fmt`（及独立 `flurryfmt`）源码格式化工具链：
- 采用 Wadler–Lindig `Doc` 布局中间表示（`doc.rs`、`formatter.rs`），覆盖声明、子句、契约、效应、表达式与模式（`items.rs`、`exprs.rs`、`patterns.rs`），支持向上查找 `flurryfmt.fl` 配置与 `--%` 行内局部指令（`.skip`、`.off`/`.on`、`.preserve` 及宽度覆写）；
- 通过 `bridge.rs`（`1,836` 行）对尚未接入 `compiler/parse` 的宏、规约谓词等表面语法建立词法桥接占位节点，并在落盘前通过 `verify.rs`（`275` 行）强制执行“重解析零错误 + 注释总数恒等 + 规范化 AST 结构指纹一致”三重自校验，校验失败绝不覆盖原文件。

---

## 6. 六大内置包（`library/`，64 文件 `5,510` 行）全量盘点与宿主接线取证

### 6.1 `library/std`（8 个已提交文件，`261` 行）：Linux 宿主 I/O、`println` 的真实实现机制与边界

今日 `library/std/` 从 10 行重导出桩文件实质迈入可原生编译运行的宿主基础阶段（见 `development/examples/host-println.fl`），其真实技术路径与现存限制极具代表性：

1. **绕开未实现的 `^attrs.abi(.c)`，采用平台 `^intrinsic_enum` + 内嵌 `platform.ll` 桥接 libc**：
   - `library/std/platform/linux.fl`（`40` 行）并未声明 C ABI 外部函数，而是定义 `^intrinsic_enum pub enum System { write, write_byte, read_byte, open, close, unlink, getpid }`，通过 `library/language-items.conf:113-119` 绑定至编译器 `nir::intrinsics::Operation` 的 7 个平台操作；
   - 这些平台操作在 `elaboration/src/program/intrinsics.rs:136-138` 中被禁止在 `comptime` 求值或通过纯度检查；在后端 `compiler/luna/src/host/llvm/platform.rs`（仅限 `x86_64-linux` 64 位目标）中嵌入 `platform.ll`（`147` 行手写 LLVM IR 桩），调用宿主 libc `@write`、`@read`、`@open`、`@close`、`@unlink`、`@getpid` 与 `@__errno_location`（将负错误码编码为 `-errno`，`read_byte` 以 `256` 编码 EOF，路径在栈上复制到 4096 字节缓冲区并检查内嵌 NUL）；
   - 在此之上，`platform/unix.fl`（`42` 行）处理 `EINTR` 重试与 `!Error` 转换，`io_impl/writer/mod.fl`（`29` 行）实现短写循环与零写入报错，`fs_impl/file.fl`（`43` 行）以仿射结构体 `File { descriptor: i32 }` + `Drop`（及先置 `-1` 再系统调用的显式 `close`）保证文件描述符恰好关闭一次，`mem_impl/layout.fl`（`40` 行）提供纯算术对齐溢出检查（不分配内存）。

2. **所有文本 API 被迫采用 `comptime` / `where text: str` 的根源**：
   - 检视 `std` 源码可见：`print(comptime text: str)`、`println(comptime text: str)`、`write_all(fd: i32) -> !Error void where text: str`、`File.open() -> !Error Self where path: str`、`File.create() where path: str` 与 `remove_file(comptime path: str)` **无一例外全部将字符串限制为编译期参数**；
   - 原因正在于前文第 `4.2` 节核实的 `program_verification/src/memory.rs:621, 717` 运行时 `str` 内存来源未实现：运行时动态 `str` 值目前无法通过普通函数参数边界的资源验证。因此当前 `println("你好，Flurry！")` 只能打印编译期已知文本（花括号原样输出，不支持 `{}` 占位符），而运行时动态数值则必须改调另一个函数 `println_value(value)`（`T :- Display`）。
   - **工作区并发在研进展**：工作区未跟踪文件 `library/std/fmt_impl/parse.fl`（`77` 行）已写出编译期格式串扫描器 `FormatPlan.parse`，但完整变参 `println(comptime format: str, ...varargs: defer std.fmt.Parse(format))` 仍受阻于编译期返回 `refines { Itself :- Display } Any` 类型描述的传输边界（见未跟踪复现 `development/repros/refined-any-type-producer.fl`）。

3. **`std` 仍缺失的基础设施**：
   - 拥有型 `String`、动态数组 `Vec`/集合、堆内存分配器接口与实现、缓冲读取器/`Stdin`/`Reader` 协议、运行时 `str`/字节切片读写、错误种类细分以及非 `x86_64-linux` 平台支持均尚未实现。

### 6.2 `library/builtin`（21 文件，`2,273` 行）与全量 sysroot 烟雾阻塞

1. **新增协议**：
   - `protocols/staging.fl`（`106` 行）：为 20 种基础标量/单位类型实现 `Splice`（需要注意其方法体直接写 `{ data }`，当前依赖 `iir::staging::wrap` 对参数读取的直接重建；且不含 `str`、`BitVec`、指针、元组或聚合）；
   - `protocols/formatting/writer.fl`（`10` 行）与 `display.fl`（`164` 行）：定义借用接收者的 `ByteWriter` 并为 `bool` 及 12 种有符号/无符号整数（含 `usize`/`isize`）实现纯 Flurry 十进制 `Display`（尚不含 `f16`/`bf16`/`f32`/`f64`、`char`、`str`、`Symbol`）。
2. **完整六包 sysroot 现状**：虽然真实六包 `sysroot` 已可支撑 `demo_println.py`（显式传入 `10,000,000` fuel 以容纳当前全库保留与物化步数）、迭代器、资源协议与数学内建函数测试，但 `library/README.md:393-397` 记录的 `panic`（缺终止与清理契约）、`String`、完整格式化 `Any`、通用集合/分配器及映射存储钩子仍未完成。

### 6.3 `meta`、`build`、`attrs`、`verification` 与全库 80 处 `'builtin` 绑定终局清点

1. **跨包重复原始绑定清理落地（`c69402e4`、`7cf7f04d`）**：
   - `meta/types/bindings.fl` 集中建立 `pub typealias Object = .Object'builtin;` 并由 `meta` 导出后，`build/bindings.fl` 与 `attrs/bindings.fl` 已删除各自重复的 `.Object'builtin`、`.Symbol'builtin` 与 `.object_get'builtin` 绑定，改为直接 `pub use meta.Object;` 与 `pub use builtin.Symbol;`；目前 `attrs`、`std`、`verification` 三个包中原始 `'builtin` 出现次数均为 **`0`**。

2. **全库 80 处原始 `'builtin` 的精确分布与性质核实**：
   - 在全部 64 个已提交 `.fl` 文件中，55 个业务与协议实现文件保持 **`0` 处裸 `'builtin`**；全部 **80 处**原始 `'builtin` 严格收敛在 `builtin`（33 处，分属 3 个文件）、`meta`（44 处，分属 5 个文件）与 `build`（3 处，1 个文件）共 9 个集中绑定文件中；
   - 出现超过 1 次的原始内置符号现仅剩 6 个（`str_byte_length`、`str_byte`、`symbol_byte_length`、`symbol_byte` 各在 `builtin` runtime 与 `meta` comptime 绑定 1 次；`integer_representation` 在 runtime/comptime 为 `usize`/`isize` 各绑定 2 次；`comptime_integer_convert` 在 `meta` 为 `Integer <-> usize` 与 `Integer -> u8` 绑定 3 次），**全部属于跨阶段签名隔离或单态化具体函数签名绑定，已无同阶段同签名的跨包冗余绑定**；
   - 全库省略显式 `: Type` 的原始绑定现仅剩 `library/builtin/bindings.fl:6-7` 的 `str_byte_length` 与 `str_byte` **2 处**（在运行时 `str` 参数内存来源接通前仍依赖 `builtin_bindings.rs:168-228` 的 `TyPlaceholder` 直降通道）；
   - 关于 `builtin/numeric/math_intrinsics.fl`（runtime LLVM 标量 intrinsic 泛型包装）与 `meta/numeric/scalar_math.fl`（comptime 数学运算）：二者分别服务于运行时目标降码与编译期纯值求值两个阶段，属于符合两阶段设计的独立公开接口。

---

## 7. 日内 113 笔提交分类台账、未提交现场核查、`S01`–`S13` 合规矩阵与晚间定性结论

### 7.1 `bfe8221c..3fba208b` 区间 113 笔提交核心技术脉络台账

| 主题域 | 代表性提交（按逻辑演进） | 实际交付的编译/库行为变化 | 明确未解除的边界 |
|---|---|---|---|
| **工具链新增：`compiler/fmt` 与 `luna fmt`** | `fcb80a2f`、`ee16f382`、`31ff5540`、`25020b4d`、`0ce64981` | 新增 `13,995` 行 Flurry 格式化器 crate，支持 `flurryfmt.fl`、`--%` 局部指令、未解析语法词法桥接与重解析/注释数/AST 指纹三重自校验，接入 `luna fmt` | `bridge.rs` 仅服务排版保真，不构成 `parse`/`elaboration` 对宏语法的语义支持 |
| **宿主标准库：`std` Linux I/O、`Display` 与 `Splice`** | `72932b66`、`5aa91247`、`689d45c5`、`b6270f91` | 新增 `builtin.Splice`（20 标量）、`ByteWriter`/`Display`（13 标量）、`std` 8 文件 Linux 同步 I/O（`platform.ll` 桥接 7 个 libc 调用）、仿射 `File` + `Drop`、`Layout` 与 `println`/`println_value` | 文本 API 全部受限于 `comptime`/`where text: str`；无动态 `str`/`String`、无分配器、无 `{}` 变参格式化、仅支持 `x86_64-linux` |
| **VM 字节码、宿主请求与阶段隔离** | `155c133e`、`27fdc94f`、`59405db5`、`22442a92`、`fe02e531`、`c964734b`、`2c6c3beb`、`4d85821b`、`7a63879e`、`8f68c799` | 移除 `Unsupported` 静默回退树求值；池化字面量选择器（`Arc<Expr>` 降至 3 处）；声明契约并入可挂起激活帧；扩展定义/方法宿主请求与 `AssignmentPermit`；移除 5 处编译期指针复制权限与旧键协议名回退 | `cleanup`/`effect`/`depth != 0` 字节码门控未改；每次调用仍新建 `Interpreter`；前端 `memoization::Invocation` 仍 0 调用者 |
| **`elaboration` 帧栈、输入游标与 CMTT 拼接** | `03908c64`..`6a564ae5`、`fc166abb`..`abb4588d`、`dec912f4`..`c15a0039`、`3fba208b` | 抽离 `control::Context`、`input_facts::State`、`Attempt` 试探回滚、块/`if` 迭代帧栈 `drive_check_region`、`delivery`、`input_routing::Cursor`、`DeclarationTelescope`、`splicing::Operand` 源字段观察与 `scalar_construction` | 普通源码检查仍不能跨待执行 `Type` 生产者挂起恢复（2 项正例仍 `#[ignore]`）；普通 `comptime` 参数异构 `Splice` 与动态 NF 具名供应 `F<.Es = Es>` 仍未通 |
| **NF 聚合值索引与 `program_verification` 加固** | `8cb77372`、`71efd6f8`、`912d0835`、`8a60b5fa`..`f2302cee`、`74dd9fec` | 接通 `materialization` 聚合 NF 值字段查询 `query_value_fields`；统一 `program_verification` 有界声明域替换、整批契约原子继承、`SelectionEvidence`、递归栈帧拆分与兄弟标量写入事实保留 | 用户自定义 `Role::Opaque` NF 仍 0 具体值；运行时 `str` 内存来源仍在 `memory.rs:621, 717` 硬报错 |
| **PTC 整数差分理论增量可逆化** | `51f101e0`、`855ba17a` | `integer::State` 在查询 `Trail` 上增量维护差分图与 Bellman–Ford 势函数及回滚检查点，传播共享同一图导出有界证明 | 行/Trait/Kind 理论仍全量重算；Tseitin 辅变量未入 `Trail`；无跨查询子句复用；含 `Atom::Trait` 时模型见证仍返回 `None` |
| **内置包集中绑定去重** | `c69402e4`、`7cf7f04d` | 删除 `build` 与 `attrs` 重复的 `.Object'builtin` / `.Symbol'builtin` / `.object_get'builtin`，统一复用 `meta.Object` 与 `builtin.Symbol` | `builtin/bindings.fl:6-7` 的 `str_byte_length`/`str_byte` 仍保留无显式类型签名直降 |

### 7.2 当前工作区未提交现场核查（严格只读保护）

截至评估时刻，工作区在 `3fba208b` 之上存在以下未提交改动（未计入第 1–6 章已提交基线统计，现场完好保留）：
1. **并发在研的 `std.fmt` 格式串解析切片**：已修改 `library/std/lib.fl`（`+2` 行）与 `library/std/fmt_impl/README.md`（`+23/-1` 行），新增未跟踪文件 `library/std/fmt_impl/parse.fl`（`77` 行，实现编译期 `FormatPlan.parse` 扫描 `{}` 与 `{{`/`}}`）、集成测试 `compiler/luna/tests/library_std_format.rs`（`133` 行）及复现夹具 `development/repros/refined-any-type-producer.fl`（`16` 行）；
2. **延续自昨日的文档更新、格式化微调与迭代器复现夹具**：`docs/comptime/attribute.md`（`+4` 行）、`docs/functions/calls-and-returns.md`（`+1/-1` 行）、`library/README.md`（`+495/-194` 行）、`compiler/program_verification/src/moves/effects.rs` 与 `compiler/luna/tests/open_functions.rs` 的纯 `rustfmt` 折行差异，以及 `development/repros/iterator-{nested-take-while-chain,temporary-receiver}.fl` 和 `ai_dev_logs/` 下的 9 份历史评估报告。

### 7.3 正式规范（`docs/`）与 `AGENTS.md` 核心语义契约逐条合规矩阵（`S01`–`S13`）

| 条款编号 | 权威设计契约（`docs/` 与 `AGENTS.md`） | `11-12` 晚合规水位 | 源码级精确核实证据与未完成边界 |
|---|---|---|---|
| **`S01`** | 无 `Option`/`Result` 枚举；原生 `?T` 与 `!E T`；双阶段同名方法通过 `runtime trait` 与 `pure comptime trait` 提供，不加 `comptime_` 前缀 | **已合规（局部覆盖待扩）** | `8f68c799` 清除了 `key_protocols.rs` 中最后的 `"comptime_eq"`/`"comptime_hash"` 旧名回退（全仓源码 `0` 残留）；`Type` 已有 `ComptimeEq` 但尚无 `ComptimeHash`，三个编译期基础比较/哈希协议仍定义于 `meta` 包 |
| **`S02`** | 源码、公开接口、驱动选择器与示例统一用点分隔路径（`.`）；除 `std` 外五包 `prelude` 默认导入且自身隔离 | **完全合规** | 全部 64 个已提交 `.fl` 文件、`language-items.conf`、CLI 选择器及 `std.prelude` 显式导入规则均完全符合契约 |
| **`S03`** | `str` 位于 `builtin`，`String` 位于 `std`；内存模块用 `mem` 命名；`math` 归入 `builtin` 并通过 `builtin.prelude` 导出 | **主体就位，`String` 与运行时 `str` 来源未完成** | `std` 已建立 `std.mem.Layout`、`std.io`、`std.fs.File` 与 `std.fmt`；`builtin.math` 与 `meta.math` 分别承担运行时 intrinsic 与编译期纯计算职责。但 `std` 尚无 `String` 与分配器，且运行时 `str` 在 `program_verification/src/memory.rs:621, 717` 仍报未实现 |
| **`S04`** | 禁止在使用处直接写 `.symbol'builtin`；必须在六包集中绑定层建立具名绑定后复用，不跨处重复绑定 | **高度合规（仅剩 2 处无类型文本绑定）** | 55 个业务 `.fl` 文件为 `0` 处裸 `'builtin`；`c69402e4` + `7cf7f04d` 清除了跨包重复 `Object`/`Symbol` 绑定（`attrs`/`std`/`verification` 均为 `0` 处 `'builtin`）；剩余跨文件同名内置符号均为跨阶段或不同单态签名绑定，仅 `builtin/bindings.fl:6-7` 两处文本操作仍省略显式类型 |
| **`S05`** | Normal Form 的头不展开；`Identity<T>` 不因函数体返回 `T` 就与 `T` 相等 | **类型头合规，自定义不透明值域仍为 `0%`** | 不透明 NF 头身份保持严格不展开，聚合索引 NF 值已在 `71efd6f8` 接通 `query_value_fields`；但用户自定义 `Role::Opaque` NF 头仍无法构造、冻结或准入任何具体值 |
| **`S06`** | 不得为 `Tuple`、`meta.List<Type>` 设计特异语言规则；NF 参数按签名接收普通 `comptime` 值 | **路由与望远镜已合流，值域特权与动态接口缺口仍在** | `input_routing::Cursor` 与 `DeclarationTelescope` 已统一路由与依赖绑定构造；但 `BuiltinCallable`、`Role::{Opaque, Tuple, TypeList}` 与 `NormalFormArgument`（10 变体）仍在，且函数值擦除公开入口名导致动态 NF 具名供应 `F<.Es = Es>` 在 `normal.rs:570-573` 直接报错 |
| **`S07`** | `Tuple` 通过集中绑定 `pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;` 提供 | **声明绑定合规，动态转发缺公开入口接口** | 集中绑定符合契约；高阶转发 `Tuple` 或同类变参工厂后无法按 `.Es = items` 具名供应，需待公开可调用输入接口传输落地 |
| **`S08`** | `comptime` 没有指针，`self` 使用值引用语义；真正统一的编译期虚拟机 | **阶段指针隔离已净清，双引擎门控仍在** | 编译期阶段静态拒绝指针操作与指针存储，且 `4d85821b` + `7a63879e` 清除了全部 5 条编译期 VM 路径上的运行时指针复制权限；字节码移除了 `Unsupported` 静默回退并将 `Arc<Expr>` 降至 3 处，但 `cleanup`/`effect`/`depth != 0` 门控与直接编译 `nir::Expr` 未变 |
| **`S09`** | Elaboration 与 `comptime` 交织；按需 Query 驱动；只冻结稳定残余 | **VM 宿主请求扩展，前端源码仍同步且 `Db` 单查询** | `InvocationSession` 已支持关联项、定义准备、方法选择与 `AssignmentPermit` 单输出保留；但前端源码检查仍无法跨待执行 `Type` 生产者挂起恢复（2 项正例仍 `#[ignore]`），`middle::Db` 仍只有唯一一个 `hir_package` 查询，前端 `memoization::Invocation` 调用数为 `0` |
| **`S10`** | 运行时依赖类型使用可 intern 带洞结构（`TypeCore` + `TypeRef`）与引用端代入（`EnvironmentPlan`）；支持符号位宽 `BitVec<n>` | **停滞在零洞闭合状态（运行时依赖 `0%`）** | `TypeRef` 仅在 `IIR` 两处做零洞空参数绑定，`EnvironmentPlan` 为 `0` 处定义；`lift` 在 `ast_lowering/src/expr.rs:1151-1154` 报不支持节点并生成 `Invalid`；开放泛型签名仍拒绝抽象位宽 `BitVec<n>` |
| **`S11`** | PTC 只处理类型命题（增量 CDCL(T)、完整语义模式与存在见证提取）；程序状态与资源由程序验证层负责 | **`IntLe` 增量可逆化落地，其余理论与 `Trait` 见证未通** | 分工边界严格合规，`51f101e0` + `855ba17a` 实现了 `IntLe` 差分图与势函数的增量可逆回滚与共享传播；但行/Trait/Kind 理论仍每次全量重算，多项高阶类型原子模式尚未覆盖，且含 `Atom::Trait` 时 `model_search.rs:20` 仍返回 `None` |
| **`S12`** | `IIR` 保留高级特征，不预设 SSA；类型的 `comptime` 部分完成，合法 `runtime` 依赖保留；各层 IR 提供 Lisp S-expression `Display` | **S-expression 合规，独立 `IIR` 主体节点为 `0`** | 新增控制帧、检查尝试、整数理论状态等均同步实现了稳定 S-expression `Display`；`iir::FunctionInstance` 仍直接包裹 `nir::program::Function` |
| **`S13`** | CMTT 分期代码、函数模板、自动派生、通用定义构造器、编译期反射、`^attrs.abi(.c)` 与构造/模板宏 | **`Splice` 标量与源字段观察破冰，高阶能力多处未实现** | 新增 `builtin.Splice` 与 `splicing::Operand` 源字段延迟拼接；但普通 `comptime` 参数异构拼接、未调用生成器抽象输入、泛型/函数/Trait Builder、布局反射、默认策略 `derive`、`^attrs.abi(.c)` 编译降码（`0%`）与宏解析展开（`0%`）仍未实现 |

### 7.4 横跨两周四个关键里程碑（`10-31` → `11-02` → `11-11` → `11-12`）规模与结构对账

| 评估时间节点 | 提交基线 | 活动 Crate 数 | Rust `src/` 行数 | Rust `tests/` 行数 | Rust 合计 (`src+tests`) | `library/` 已提交 `.fl` 文件 / 行数 |
|---|---|---:|---:|---:|---:|---:|
| `2026-10-31` 晚报 | `414e2017` | 30 *(含4废弃)* | `365,047` | `367,376` | `732,423` | 40 文件 / `4,271` 行 |
| `2026-11-02` 晚报 | `cd892033` | 30 *(含4废弃)* | `383,946` | `379,329` | `763,275` | 52 文件 / `4,918` 行 |
| `2026-11-11` 晚报 | `bfe8221c` | 26 | `407,656` | `396,567` | `804,223` | 53 文件 / `4,969` 行 |
| **`2026-11-12` 晚报** | **`3fba208b`** | **27 *(新增 `fmt`)* ** | **`433,799`** | **`405,238`** | **`839,037`** | **64 文件 / `5,510` 行** |

### 7.5 晚间终局客观定性结论

站在 `2026-11-12` 晚间 `3fba208b` 的实测坐标上，过去 21 小时合入的 113 笔提交展现出非常清晰的工程特征：**仓库没有靠放宽检查或添加针对具体库名的捷径去拼凑表面功能，而是在补齐可独立验证的纵向切片的同时，持续清理历史双轨残留**。具体而言：
1. **今日确已闭环的六项实质进展**：① 交付了具备三重结构等价自校验的 `compiler/fmt`（`luna fmt`）格式化器；② 在不伪造 C ABI 的前提下，通过受检平台 intrinsic 打通了 `std` 在 `x86_64-linux` 上的首个真实文件/终端 I/O 切片（`File`、`ByteWriter`、`Display`、`println`）与 `builtin.Splice` 标量协议；③ 清除了字节码 `Error::Unsupported` 向树解释器的静默回退、全部 5 条编译期 VM 路径上的冗余指针复制权限、`"comptime_eq"`/`"comptime_hash"` 旧名回退以及 `build`/`attrs` 的跨包重复 `Object` 绑定；④ 将声明前后置条件、定义准备、方法选择与持 `AssignmentPermit` 的 `Type` 生产者接入了 `InvocationSession`；⑤ 在 `PTC` 中完成了 `IntLe` 差分约束图与势函数的查询内增量可逆回滚；⑥ 在 `elaboration` 与 `program_verification` 中落地了显式块/条件控制帧、统一输入路由游标、共享 `DeclarationTelescope`、聚合 NF 值字段查询 `query_value_fields` 及完整声明域有界替换。
2. **对照 `docs/` 终局设计依然横亘在前的六道核心差距**：① **前端源码与编译期 VM 尚未实现真正的双向交织挂起**（普通可调用签名与子句收集器依赖待求值 `Type` 生产者的正例仍无法通过，`middle::Db` 仍只有单一 `hir_package` 查询，前端未接入 `memoization::Invocation`）；② **可调用类型的公开输入接口尚未随类型与值传送**（动态 NF 具名调用 `F<.Es = Es>` 仍报错，用户自定义 `Role::Opaque` NF 头仍无任何具体值构造与准入能力）；③ **跨阶段值交付与运行时文本内存来源仍处半途**（普通 `comptime` 参数异构 `Splice` 未接通，`memory.rs` 对运行时 `str` 仍硬报错，致使 `std` 所有文本与路径接口只能接收 `comptime str`）；④ **运行时依赖类型维度仍为 `0%`**（`TypeCore`/`TypeRef` 仅两处零洞闭合绑定，`EnvironmentPlan` 零定义，`lift` 在 `ast_lowering` 即被作为未支持节点拦截，泛型签名拒绝抽象位宽 `BitVec<n>`）；⑤ **`PTC` 除 EUF 与 `IntLe` 外的理论仍全量重算，且遇到任何 `Atom::Trait` 时模型见证搜索仍直接返回 `None`**；⑥ **外部函数 ABI（`^attrs.abi(.c)`）、默认策略 `derive`、多体/延迟兼容函数模板、泛型/函数/Trait 定义构造器、内存布局反射、`std` 动态内存分配与拥有型容器（`String`/`Vec`）以及宏系统仍处于未实现状态**。
