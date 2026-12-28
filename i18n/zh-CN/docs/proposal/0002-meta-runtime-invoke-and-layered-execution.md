# Proposal 0002: `meta.runtime.invoke` 分层信任模型与 WASM 沙箱执行

**语言：** [English](../../../../docs/proposal/0002-meta-runtime-invoke-and-layered-execution.md) · 简体中文

- **状态**：Draft / 架构提案
- **日期**：2026-12-11
- **关联文档**：
  - [管线投影：后端与产物](../pipeline-projection/backends-and-artifacts.md)
  - [管线投影总览](../pipeline-projection/index.md)
  - [管线投影：声明与接口](../pipeline-projection/declarations-and-interfaces.md)
- **关联提案**：
  - [Proposal 0001: 基于同余饱和与规则包的后验超优化](0001-posterior-superoptimization-and-rule-packages.md)
  - [Proposal 0003: `pipeline-projection` 分层 IR 与规则/后端插件架构](0003-pipeline-projection-ir-and-plugin-architecture.md)
  - [Proposal 0013: 管线投影与原生编译栈](0013-pipeline-projection-and-native-compilation-stack.md)

---

## 1. 背景与核心问题

`pipeline-projection` 与后验超优化规则包需要在编译期执行重计算任务——包括 E-Graph 同余饱和搜索、匹配自动机压缩、自定义分支/I/O 调度器以及异构目标后端代码生成。单纯依靠通用 comptime VM 解释器执行此类算法，往往在吞吐与内存占用上难以满足工程编译延迟要求，因此必须通过 `meta.runtime.invoke` 将编译期扩展桥接到编译后的高性能执行环境。

然而，跨越编译器宿主与用户扩展代码边界的调用，在系统边界上本质是一次 **FFI**。若直接将插件以原生动态库形式加载进编译器进程，会立刻引入三大工程隐患：

1. **ABI 与内存布局脆弱**：直接暴露编译器内部 Rust 数据结构、句柄表或允许跨边界交叉释放分配器内存，会导致插件与编译器小版本强绑定、内存破坏与难以定位的进程崩溃。
2. **供应链安全风险**：若第三方依赖中的编译期插件在常规 `check` / `build` 阶段即可直接以宿主操作系统权限运行任意原生代码，构建过程便暴露在任意文件读写、网络外泄与持久化篡改风险之下。
3. **非确定性破坏增量缓存**：扩展若隐式读取本地文件系统、环境变量、网络状态、系统时钟或原始指针地址，会直接破坏增量构建的可复现性，导致不同构建机器或连续两次构建产出不一致结果。

---

## 2. 三层风险隔离与执行模型

不同编译期扩展的计算复杂度、外部工具依赖与信任级别存在本质差异。Flurry 采取**按风险严格分层、默认最小权限（least privilege）**的策略，将所有编译期扩展纳入三层执行模型：

| 层级 | 承载形式 | 执行引擎 | 权限与隔离边界 | 典型应用场景 |
|---|---|---|---|---|
| **Tier 0** | 纯声明式 `comptime` 规则数据 | 编译器内置 E-Graph / SMT 引擎 | **零外部代码执行**，完全确定、天然跨平台、无宿主权限 | `BitVec` 恒等重写、`pattern enum` 分类规则、简单代数/分支等价规则 |
| **Tier 1（默认插件层）** | `meta.runtime.invoke` → **WASM 沙箱** | 内置 WASM JIT（如 Cranelift / Wasmtime） | 线性内存完全隔离、**默认零 WASI I/O**、显式燃料（fuel）限额与内存上限 | 复杂同余饱和策略、自动机压缩、自定义 IR Pass、纯计算型后端降码 |
| **Tier 2（显式授权层）** | 外部受信任宿主进程（Trusted Host） | 独立子进程 + 管道 / 共享内存 | 需工程显式授权白名单，崩溃与资源耗尽不波及编译器主进程 | 调用本机重型外部工具链（`nvcc`、`spirv-opt`、独立 SMT 求解器如 `z3` / `bitwuzla`） |

### 2.1 分层选择与失败隔离规则

- **优先降级到更低信任层**：凡是可表达为纯重写对（`lhs <=> rhs`）与代价权重的规则包，必须优先落于 Tier 0，无需编译或加载任何插件代码。
- **Tier 1 确定性与资源上限**：Tier 1 WASM 实例在每次 `meta.runtime.invoke` 调用中运行于受控内存上限和燃料预算内。耗尽燃料、越界访问或发生 WASM trap 时，沙箱安全终止并将结构化诊断返回给主编译器，不污染宿主状态。
- **Tier 2 白名单审计**：Tier 2 绝不随传递依赖静默激活。唯有根工程在构建配置中显式授权的工具白名单才允许以独立子进程启动；子进程异常退出或超时时，由主编译器清理句柄并报告可复现的构建错误。

---

## 3. 跨边界数据交换协议（4 条铁律）

无论插件运行在 Tier 1（WASM 沙箱）还是 Tier 2（受信任外部子进程），宿主编译器与插件之间统一遵守同一套跨边界数据交换契约：

### 3.1 平坦版本化二进制快照（Flat Buffer）

- 跨边界仅传递可冻结（freezable）的纯值快照——包括 `Splice` / `comptime` 值与带协议版本号的 IR 快照，绝不暴露编译器内部 Rust 对象指针、arena 索引或非稳定内存布局。
- 快照的编解码器直接由 Flurry 自身的类型反射与 `Serialize` 机制自动派生，确保宿主侧与插件侧共用单一结构定义，免除手写双份胶水代码的维护负担与版本错位风险。
- 当快照协议主版本号不兼容时，编译器在反序列化前即快速拒绝并给出清晰的版本不匹配诊断。

### 3.2 所有权严格单侧归属

- 输入 buffer 由编译器只读写入沙箱线性内存或进程间传输区，插件只能读取或拷贝，不得尝试释放输入缓冲区。
- 输出结果通过编译器侧回调或返回 buffer 拷回编译器进程内存；插件在本次调用期间分配的一切临时内存均归插件侧管理，并随本次调用结束（或沙箱实例复位）自动整体回收，**绝不发生跨边界交叉释放**。

### 3.3 自动生成薄 Trampoline，用户零 FFI 样板

插件作者只需编写普通、类型安全的 Flurry 函数，不接触任何底层内存指针、ABI 布局或序列化胶水：

```flurry
enum PassErr {
    UnsupportedTarget,
    RuleVerificationFailed,
    BudgetExceeded,
}

-- 插件作者仅实现类型安全的纯变换入口，不编写任何 FFI / WASM 导出样板
pub fn transform(ir: IrSnapshot) -> !PassErr IrSnapshot {
    if not ir.supports_bitvec_layer() {
        return error PassErr.UnsupportedTarget;
    }
    -- 在沙箱内执行确定性饱和与代价提取，错误通过原生错误行返回
    run_bounded_egraph(ir)!
}
```

编译器按目标执行层级（Tier 1 WASM 导出函数或 Tier 2 子进程 IPC 入口）自动生成薄 trampoline，统一负责：
1. 从传输区反序列化 `IrSnapshot`；
2. 调用用户定义的 `transform` 函数；
3. 将正常返回值或 `!PassErr` 错误行序列化回输出 buffer；
4. 捕获插件内的 trap / panic 并映射为宿主侧可诊断的结构化错误。

### 3.4 内容寻址增量缓存（Early Cutoff）

在编译器增量依赖图 `DepGraph` 中，每一次 `meta.runtime.invoke` 调用以三元组哈希作为严格的内容寻址缓存键：

```text
CacheKey = Hash(target_fn_code_hash, input_snapshot_hash, target_spec_hash)
```

- **Tier 1 缓存确定性**：因 Tier 1 WASM 默认零 WASI I/O，其输出在数学上由 `(插件代码哈希, 输入快照哈希, 目标规格哈希)` 唯一决定。首次 Release / Bench 构建生成的超优化产物写入缓存后，后续增量构建直接命中缓存，实现零重算开销与 early cutoff（若输出 IR 快照哈希未变化，下游降码直接跳过）。
- **Tier 2 缓存与失效边界**：Tier 2 子进程在显式声明外部工具版本指纹后，可参与同类内容寻址缓存；未声明确定性指纹或带有外部环境依赖的调用必须显式标记不可缓存，防止脏缓存污染产物。

### 3.5 跨边界调用时序总览

```text
[Luna 宿主编译器]                              [Tier 1 WASM 沙箱 / Tier 2 子进程]
       │                                                       │
       ├── 1. 计算 CacheKey，未命中则冻结输入 IrSnapshot        │
       ├── 2. 序列化平坦二进制输入 buffer ─────────────────────►│
       │                                                       ├── 3. 自动生成 Trampoline 反序列化
       │                                                       ├── 4. 在 fuel/mem 限额内执行 transform()
       │◄───────────────── 5. 拷回输出 buffer / PassErr ───────┤
       ├── 6. 回收沙箱临时内存；校验输出 IR 契约与 SMT 证明     │
       └── 7. 写入 DepGraph 缓存并交付后续编译阶段              │
```

---

## 4. 演进路径

`meta.runtime.invoke` 的基础设施按三个渐进阶段落地，每个阶段均可独立验收：

1. **Phase 1（协议与缓存底座）**：定义 `meta.runtime.invoke` 的平坦版本化二进制值编解码契约、自动派生 trampoline 规则以及 `DepGraph` 三元组内容寻址缓存键。
2. **Phase 2（Tier 1 WASM 沙箱执行器）**：接入 Tier 1 WASM 编译目标（复用已有 `std.sys.wasm` 基础设施）与内置 WASM JIT 沙箱执行器，补齐默认零 WASI I/O 策略、燃料限额（fuel）与线性内存上限控制。
3. **Phase 3（Tier 2 受信任子进程通道）**：按需开放工程显式白名单授权的 Tier 2 子进程 IPC 通道（管道/共享内存），支撑 `nvcc`、`spirv-opt`、`z3`、`bitwuzla` 等外部 GPU 与 SMT 工具链的隔离调用。
