# Flurry max-opt 与 LLVM 的优化覆盖面

| 层次 | Flurry max-opt 已接通 | 与 LLVM 对照后的主要边界 |
|---|---|---|
| 跨调用 | [最多八轮内联](../../driver/src/native_pipeline_lower.fl#L467)，按符号找函数，优先叶子，重查变动的调用者，另有绑定分支内联 | [图拼接](../../driver/src/native_inline.fl#L420)拒绝多个根出口，受返回槽、导入表、帧预算等约束。LLD 在内部化后还能跨单元做参数提升、删死参数、内联和可达性清理 |
| 聚合与局部变量 | [内联前清理](../../driver/src/native_inline.fl#L251)与[主中端](../../driver/src/native_inline.fl#L1985)都做 mem2reg，支持跨区域和循环携带值。另有 [MachIR 私有栈字段转发](../../target_x86_64/src/frame_values.fl) | [FlowIR 栈槽扫描](../../flow_ir/src/mem2reg_scan.fl#L444)要求零偏移、非 volatile、宽度一致等。字段转发时机偏晚，无法替代 LLVM 在内联前后反复拆分聚合的 SROA |
| 值和内存 | SCCP、纯分支 if-conversion、局部值编号、DCE、aegraph 与 Statewalk、尾调用、LOSPRE 驱动的外提及部分冗余消除 | 纯表达式消除和局部表无法覆盖跨块的内存值编号。LLVM 可在链接期执行 GVN、LICM 和参数提升。需要保留别名、逃逸、状态链和调用写集，给跨块加载复用、死写消除和复制消除共同使用 |
| 循环和 SIMD | AVX2 下有扫描循环、[通用循环](../../flow_ir/src/vectorize.fl)和[直线 SLP](../../flow_ir/src/slp.fl)。另有计数循环展开，默认 4 倍、循环体 48 节点、展开后 160 节点上限 | 循环写访问需证明分离或同位置先读后写。SLP 的主要入口是单区域连续整数存储。LLVM [向量器](https://llvm.org/docs/Vectorizers.html)还能利用运行时别名检查、多种归约与成本选宽。Flurry 需先用好已证明的分离事实，保留严格浮点、陷阱顺序和未证明情况下的标量路径 |
| 机器码 | [分配前 DDG 调度、弦图或三级分配、溢出物化、分配后调度、冗余移动消除和复验](../../driver/src/native_pipeline_codegen.fl#L275) | [联合求解](../../mach_ir/src/ra_unison.fl#L34)默认限制块内 64 条指令、全函数 96 个虚拟寄存器，不能假定大热点都使用它。LLVM 还把[目标成本](https://github.com/llvm/llvm-project/blob/llvmorg-21.1.8/llvm/lib/Target/X86/X86TargetTransformInfo.cpp)用于中端决策，不能把硬件信息只放在最终调度 |

## 优化依赖

1. 记录每个调用点在变换前后的去向，区分函数体不可见、ABI 或多出口、帧预算、收益不足和已成功内联。按执行样本加权，再决定扩大哪一类。把内部可见函数的参数、返回聚合与控制流出口放在一起优化，保留外部 ABI、资源清理、效应和错误路径。
2. 在 FlowIR 上按不重叠的字节范围拆私有聚合，沿状态链跟踪内存定义。支持的访问转为 SSA，逃逸、不明别名、重叠窄写和 volatile 保留原路径。变换成功后只重跑受影响区域的常量传播、冗余消除和死代码删除，记录编译成本。
