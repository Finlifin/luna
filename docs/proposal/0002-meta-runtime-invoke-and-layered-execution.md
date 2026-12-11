# Proposal 0002: `meta.runtime.invoke` 分层信任模型与 WASM 沙箱执行

- **状态**：Draft / 架构提案
- **日期**：2026-12-11
- **关联文档**：`docs/pipeline-projection/backends-and-artifacts.md`
- **关联提案**：
  - [Proposal 0001: 基于同余饱和与规则包的后验超优化](0001-posterior-superoptimization-and-rule-packages.md)
  - [Proposal 0003: `pipeline-projection` 分层 IR 与规则/后端插件架构](0003-pipeline-projection-ir-and-plugin-architecture.md)

---

## 1. 背景与核心问题

`pipeline-projection` 与后验超优化规则包需要在编译期执行重计算任务（如 E-Graph 同余饱和搜索、自动机压缩、自定义调度器、目标后端代码生成），单纯依靠 comptime VM 解释器无法满足性能需求，必须通过 `meta.runtime.invoke` 桥接到编译后的高性能执行环境。

但跨编译期宿主与用户代码边界本质上是一次 **FFI**，设计不当会立刻引入三大隐患：
1. **ABI / 内存布局脆弱**：暴露编译器内部 Rust 结构或交叉释放分配器会导致崩溃与版本锁死；
2. **供应链安全风险**：类似 Rust proc-macro 在 `check`/`build` 阶段直接以宿主权限裸跑任意原生代码；
3. **非确定性破坏增量缓存**：隐式读文件、网络、系统时间或指针地址导致构建不可复现。

---

## 2. 三层风险隔离与执行模型

不同编译期扩展的计算复杂度与信任级别截然不同，应按风险严格分层，默认选择最小权限层：

| 层级 | 承载形式 | 执行引擎 | 权限与隔离 | 典型场景 |
|---|---|---|---|---|
| **Tier 0** | 纯声明式 `comptime` 规则数据 | 编译器内置 E-Graph / SMT 引擎 | **零外部代码执行**，完全确定、跨平台 | `BitVec` 恒等重写、`pattern enum` 分类规则、简单代数/分支等价规则 |
| **Tier 1（默认插件层）** | `meta.runtime.invoke` → **WASM 沙箱** | 内置 WASM JIT（如 Cranelift/Wasmtime） | 线性内存隔离、**默认零 WASI I/O**、燃料（fuel）限额与内存上限 | 复杂同余饱和策略、自动机压缩、自定义 IR Pass、纯计算型后端降码 |
| **Tier 2（显式授权层）** | 外部受信任宿主进程（Trusted Host） | 独立子进程 + 管道/共享内存 | 需工程显式授权白名单，崩溃不波及编译器主进程 | 调用本机重型工具链（`nvcc`、`spirv-opt`、独立 SMT 求解器如 `z3`/`bitwuzla`） |

---

## 3. 跨边界数据交换协议（4 条铁律）

无论 Tier 1（WASM）还是 Tier 2（子进程），共用同一套跨边界数据契约：

1. **平坦版本化二进制快照（Flat Buffer）**：
   - 只传递可冻结的纯值快照（`Splice` / `comptime` 值与版本化 IR 快照），绝不暴露编译器内部对象指针或内存布局。
   - 编解码器直接由 Flurry 自身的类型反射 / `Serialize` 自动派生，免除手写双份胶水。
2. **所有权严格单侧归属**：
   - 输入 buffer 由编译器只读写入沙箱/传输区；输出通过编译器侧回调或返回 buffer 拷回编译器，插件侧临时内存随调用结束自动回收，绝不跨边界交叉释放。
3. **自动生成薄 Trampoline，用户零 FFI 样板**：
   - 用户只需编写普通类型安全的 Flurry 函数 `fn transform(ir: IrSnapshot) -> !PassErr IrSnapshot`；
   - 编译器按目标层级（WASM 导出函数或子进程入口）自动生成薄 trampoline，统一处理反序列化、调用、错误行序列化与 trap/panic 捕获。
4. **内容寻址增量缓存（Early Cutoff）**：
   - 在 `DepGraph` 中以 `(target_fn_code_hash, input_snapshot_hash, target_spec_hash)` 作为缓存键。
   - Tier 1 WASM 因默认无 I/O 天然纯确定，首次 Release/Bench 编译后的优化产物直接命中缓存，后续增量构建零开销。

---

## 4. 演进路径

1. **Phase 1**：定义 `meta.runtime.invoke` 的平坦二进制值编解码契约与 `DepGraph` 缓存键；
2. **Phase 2**：接入 Tier 1 WASM 编译目标（复用已有 `std.sys.wasm` 基础设施）与带 fuel/memory 限额的沙箱执行器；
3. **Phase 3**：按需开放 Tier 2 显式授权子进程通道，支撑外部 GPU/SMT 工具链。
