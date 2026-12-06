# 现阶段产物性能层级评估报告（2026-11-21）

> 调研者：hydrogen（仅分析与测量；所有数据均基于当前仓库 `debug/luna` 构建的真实 LLVM 原生二进制及 CLI 解释器实测，C 对照组使用系统 `cc -O3`）

## 1. 性能层级总览（从快到慢）

现阶段 Flurry 程序共有 **4 个可观测执行层级**，跨度约 **4 个数量级（~10,000x）**：

| 层级 | 执行载体 | 典型单次迭代耗时（LCG 标量循环） | 相对 C `-O3` 倍率 | 核心特征与决定因素 |
| --- | --- | --- | --- | --- |
| **L1: LLVM `-O3`（可常量折叠／纯标量）** | 原生机器码（`opt -O3` + `llc`） | **0.00 ns**（编译期折叠） / **0.75 ns**（非折叠 LCG） | **1.00x** | `define internal` 单模块发射使 LLVM 可全量内联、SROA 消除 `{ i1, T }` / `{ i32, ... }` 包装及 Direct 效应间接调用 |
| **L2: LLVM `-O3`（含闭包状态机／未内联边界）** | 原生机器码（`opt -O3`） | **1.07 ns**（`%c fn` 闭包 100M 次） | **~1.43x** | 闭包环境 `{ ptr, env, [N x i1] }` 的状态位图维护与间接调用边界引入约 +0.32 ns/iter 开销 |
| **L3: LLVM `-O0`（未优化原生产物）** | 原生机器码（`opt -O0`） | **1.45–2.05 ns** | **~1.9x–2.7x** | 保留全部 `alloca`、TLS `@flurry_failed` 检查、逐分支结构体 `insertvalue`/`extractvalue` 与未内联调用 |
| **L4: 解释器（Reference `interpret` / Comptime VM）** | 字节码／树解释器（注：以下含 `debug/luna` 进程启动） | **~6.2–7.2 µs**（100K 次含启动；隔离 Release VM 裸调用 **552–8,800 ns**） | **~8,000x+** | 每步调度、参数准入校验、环境分配与表示拷贝开销 |

---

## 2. 实测基准数据（100,000,000 次迭代原生对比）

测试工作负载：LCG 伪随机步进 `x = (x * 1664525 + 1013904223) % 4294967296`（结果 `3261359637`，无法被常量折叠消除循环），运行于 Linux `x86_64`。

| 用例 | 语义机制 | `-O0` 墙钟耗时 | `-O0` 单次迭代 | `-O3` 墙钟耗时 | `-O3` 单次迭代 | 相对 C `-O3` |
| --- | --- | --- | --- | --- | --- | --- |
| **C Baseline (`cc -O3`)** | 原生 `uint64_t` 循环（`noinline`） | — | — | **0.075s** | **0.75 ns** | **1.00x** |
| **Sum Loop（可折叠对照）** | 累加 `i + 1`（`100M` 次） | 0.122s | 1.22 ns | **0.000s** | **0.00 ns**（LLVM 折叠为常量 `5000000050000000`） | — |
| **LCG Scalar Loop** | 纯标量 `u64` 循环 | 0.145s | 1.45 ns | **0.075s** | **0.75 ns** | **1.00x** |
| **Error Result Call (`!u64 u64`)** | 跨函数返回 `{ i32, i64, i64 }` + `match` 解包 | 0.205s | 2.05 ns | **0.073s** | **0.73 ns** | **0.97x** |
| **Direct Effect (`step(x)#`)** | 跨函数代数效应 `handler` 调用 | 0.168s | 1.68 ns | **0.073s** | **0.73 ns** | **0.97x** |
| **Closure Call (`%c fn(u64) -> u64`)** | 捕获外部 `let` 变量的高阶闭包调用 | 0.187s | 1.87 ns | **0.107s** | **1.07 ns** | **1.43x** |

### 解释器层级对照（100,000 次 LCG 循环，缩小 1000 倍，使用 `debug/luna`）
- `luna packages interpret`（Reference 解释器）：**0.620s**（输出 `(unsigned-integer 2334883509)`）
- `luna packages comptime`（Comptime VM）：**0.721s**（输出 `(unsigned-integer 2334883509)`）
- 原生 `-O3` 同规模仅需 **< 0.0001s**（100M 次才需 0.075s）。

---

## 3. 各层级性能特征与潜在悬崖（Performance Cliffs）

### 3.1 为什么 `-O3` 能做到与 C `-O3` 完全持平（甚至消除 `!E T` 与 Direct Effect 开销）？
1. **单模块 `internal` 发射**：`host/llvm.rs` 将可达 IIR 实例全部发射为 `define internal`，使得 LLVM `-O3` 的 `AlwaysInliner` / `Inliner` + `SROA` + `InstCombine` 可以跨函数边界内联，并将 `{ i32, i64, i64 }`（`!E T`）、`{ i1, T }`（`?T`）与 `(fn_ptr, env_ptr)`（Direct 效应）全部标量替换到寄存器中，做到 **零抽象开销**。
2. **运行时依赖 `env_parameters` 零存储开销**：`Vec`/`String`/`Box` 的 `quote .allocator` 通过尾随参数或编译期已知全局引用传递，不膨胀容器内存布局。

### 3.2 当前产物的结构性性能风险与“悬崖”
一旦程序规模增大或超出上述“单模块全内联 + 纯寄存器标量”范围，产物性能会明显跌落至下一层级：

1. **大型聚合错误行与普通 Enum 的按值平铺膨胀**
   - `!E0|E1|...|Ek T` 在 LLVM IR 中表示成 `{ i32, T, E0, E1, ..., Ek }`（非 `union` 重叠布局），普通带载荷 `enum` 表示为 `{ i32, {V0...}, {V1...}, ... }`。
   - **后果**：当错误变体或 enum variant 较多、载荷较大时，结构体尺寸呈**求和增长**而非取最大值；若未被 LLVM 内联消除，按值返回与 `Conversion::Embed` 逐分支拷贝会触发大量栈内存拷贝（`memcpy`）与寄存器溢出。
2. **闭包状态位图（`{ ptr, env, [N x i1] }`）**
   - 每个闭包携带 `[state_count x i1]` 前序初始化/移动状态数组。即便捕获很少，若高阶函数未能彻底将闭包环境与状态位图 SROA 消去（如上表 `closure O3` 仍比标量慢 **43%**），就会保留额外的指针解引用与状态维护指令。
3. **全局 TLS 状态检查（`@flurry_failed` / `@flurry_effect_control`）**
   - 所有跨函数未内联边界（尤其涉及前置条件或效应返回）需读写 `thread_local` 全局变量，在多核或无法内联的大型模块中会阻碍部分死代码／不变式外提优化，并引入 TLS 访问开销。
4. **单字节 `ByteWriter` 与无缓冲 I/O**
   - 当前 `std.fmt` / `builtin.fmt.Display` 协议仅承诺单字节 `write_byte`（`library/builtin/protocols/formatting/README.md`），每次整数或字符串格式化逐字节调用 `write_byte`（无缓冲时甚至对应单字节 `write(2)` 系统调用，详见 `platform.ll:flurry_linux_write_byte`），I/O 密集型产物存在显著系统调用放大。
5. **非内联／外部边界与交叉编译缺失**
   - 一旦未来接入多编译单元或 `^attrs.abi(.c)` 外部边界（无法跨单元 `internal` 内联），上述大型值返回结构（`!E T`、`enum`）与闭包三元组会直接暴露于机器 Calling Convention，必须配合真正的 `LayoutPlan`（union 复用、sret/寄存器分类）才能维持零开销。
