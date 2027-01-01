# 32. 工程模式总览与内置包速查索引

**语言：** [English](../../../tutorial/32-architecture-patterns-and-stdlib-index.md) · 简体中文

从第一部分到第五部分，本教程逐层搭建了 Flurry 的完整心智模型——从日常值语义与原生 `?T` / `!E T`，一路延伸到编译期分阶段计算、代数效应、形式化验证与异构编译目标。最后一章把这五层汇聚为四类典型系统架构模式，给出一份紧凑的工具选型矩阵，并附上基于真实源码整理的六大内置 sysroot 包速查索引。

## 五层心智模型如何协同组合

真实 Flurry 工程并不会只停留在某一层；它们把日常热路径保持在 `L0`–`L2`，仅在分阶段生成、效应解耦、形式化契约或异构目标真正带来工程收益的地方引入 `L3`–`L4`：

| 层级 | 对应章节 | 核心能力 | 主要工程收益 |
|---|---|---|---|
| **L0 — 日常核心层** | [01](01-values-bindings-and-expressions.md)–[07](07-modules-packages-and-tests.md) | 值绑定、结构体/枚举/元组、后缀 `match`/`when`、原生 `?T` 与 `!E T`、`Array`/`Slice`/`Vec`/`str`/`String`、模块、具名 `test` | 简洁可预测的控制流，零包装枚举样板 |
| **L1 — 内存与位级控制** | [08](08-affine-values-copy-clone-and-drop.md)–[14](14-working-with-host-io-and-files.md) | `Once`/`Copy`/`Clone`/`Drop`、`.ref`/`.*` 顺序别名与可达性、`outcomes` 第一阶段（`MemoryView`）、纯度 `P0`–`P5`、`BitVec<N>`、`unsafe`/FFI | 确定性清理、受追踪指针存活期、精确位/ABI 布局 |
| **L2 — 泛型与分配器抽象** | [15](15-generics-and-where-clauses.md)–[20](20-building-an-allocator-aware-container.md) | `where` 泛型、`derive`/`trait`/`impl`、偏特化、`%c fn` 闭包与 `dyn Trait`、运行时依赖 `quote` 分配器（`DecideAllocErr`）、`outcomes` 第二阶段 | 零开销分配器多态与可复用数据结构 |
| **L3 — 全栈可编程** | [21](21-compile-time-computation-and-staging.md)–[26](26-frontend-macros-and-metaprogramming-map.md) | `comptime` 值引用分阶段计算、范式头、`^attrs.*`、`Type.repr_of` 反射、`derive fn`、两相 Trait、CMTT、前端宏 | 消除结构样板，在编译期完成模式与格式校验 |
| **L4 — 效应、验证与异构目标** | [27](27-algebraic-effects-and-handlers.md)–[31](31-heterogeneous-pipeline-projection-and-intrinsics.md) | `effect`/`# { ... }`/`.use`、`direct_passing` 与 `inline effect`、定界延续与结构化 `async effect`、`verified`（`outcomes` 第三阶段）、流水线投影与 intrinsic | 可组合副作用、可测并发、机器校验的证明以及多目标后端 |

## 四类参考架构模式

### 1. 面向数据的系统与编译器（`L0`–`L3`）

编译器、查询引擎与仿真内核偏好紧凑的连续平坦表与基于 arena 的区域生命周期，而非指针密布的对象图：

- 将记录存入密集的 `Vec<T, .A = A, .allocator = alloc>` 连续表中，用紧凑的强类型索引寻址。
- 通过 `where .A: Type = DefaultAllocator, requires A :- Allocator, quote .allocator: lift *A = DefaultAllocator.default` 接收可选分配器，并返回 `!std.mem.DecideAllocErr(allocator) T`，让默认分配器调用方免受 `AllocErr` 干扰，同时让 arena 或固定缓冲分配器调用方显式处理分配失败。
- 用 `comptime`、`Type.repr_of` 与 `derive` 生成查找表和 trait 实现，把核心热路径 Pass 保持为带显式 `outcomes` 摘要的 `pure fn`（`P4`）。

```flurry
use std.prelude.*;

struct NodeTable
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    tags: Vec<u8, .A = A, .allocator = allocator>,
    spans: Vec<u32, .A = A, .allocator = allocator>,
}

impl NodeTable<.A = A, .allocator = alloc>
where
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
{
    pub fn try_push(*self, tag: u8, span: u32) -> !AllocErr usize
    where
        outcomes self.tags.grow_effect(alloc) and self.spans.grow_effect(alloc),
    {
        self.tags.try_reserve(1usize)!;
        self.spans.try_reserve(1usize)!;
        let id = self.tags.len();
        self.tags.try_push(tag)!;
        self.spans.try_push(span)!;
        id
    }

    pub fn push(*self, tag: u8, span: u32) -> !DecideAllocErr(alloc) usize
    where
        outcomes self.tags.grow_effect(alloc) and self.spans.grow_effect(alloc),
    {
        deliver_alloc<alloc>(self.try_push(tag, span))
    }
}
```

### 2. 二进制编解码器、解析器与网络线协议（`L0`–`L2`、`L4`）

网络协议、文件格式与指令解码器要求零拷贝切片和精确到位的内存布局：

- 用 `^attrs.packed.bit` 描述线协议头，或通过 `value'bitvec` 与 `BitVec<N>` 位级模式匹配直接拆解位段。
- 在借用的 `Slice<u8>` 视图上解析并返回原生 `!ParseErr T`，只在协议边界使用 `! { ... }` 与尾部 `catch` 消去错误。
- 通过 `inline effect`（仿照 `builtin.Iterator` 的 `emit_item`）以推送流输出解码记录，让生产者与消费者融合成紧凑循环且零中间分配。
- 当解析器契约趋于稳定后，将边界敏感的核心解码器从 `safe`（运行期 `assumes`）渐进升级到 `verified`（`requires`、`ensures`、`decreases`）。

### 3. 结构化服务与可测异步工作流（`L2`、`L4`）

网络服务与分布式协调组件同时需要并发 I/O 与确定性仿真测试：

- 将时钟（`std.time.Clock`）、结构化日志与外部 RPC 建模为 `effect enum` 操作，把只读的逐请求上下文（链路 ID、截止时间、特性开关）交由 `^attrs.effects.direct_passing` 传递。
- 使用 `async effect` 配合 `.use(runtime)` 并发扇出，使每个处理器作用域在正常退出时自动等待未 `.await` 的子任务完成，并在 `!` 错误退出时干净取消同级子任务。
- 将生产处理器（`with_system_clock`、真实异步运行时）替换为单线程确定性测试处理器，零墙上时间等待即可复现超时、重试与故障注入。

```flurry
use std.time.{Clock, Duration}

^attrs.effects.direct_passing
effect request_budget() -> Duration;

enum ServiceErr {
    BackendDown,
}

async effect query_replica(shard: u32) -> !ServiceErr u64;

fn fetch_quorum() -> #[request_budget, Clock, query_replica] !ServiceErr u64 {
    let left = query_replica(0u32)#;
    let right = query_replica(1u32)#;
    let a = left.await!;
    let b = right.await!;
    let _ = request_budget()#;
    a + b
}
```

在这段服务逻辑中，`request_budget` 以零逐次分派开销传递只读配置，`query_replica` 派生的结构化子任务生命周期绑定在调用方处理器作用域内，而 `ServiceErr` 始终停留在零捕获的 `!E T` 返回通道上。

### 4. 可复用基础库与异构核函数（`L2`–`L4`）

基础库与加速器核函数通常需要同时服务编译期与运行期调用方，并跨越多个目标架构：

- 当类型同时参与编译期与运行期时，将运行期 Trait（`Eq`、`Display`、`ConcatPatternView`、`VariadicCollector`）与独立的 `comptime trait`（`meta.ComptimeEq`、`meta.ComptimeDisplay`、`ComptimeConcatPatternView`、`ComptimeVariadicCollector`）配对，并分别用 `impl` 与 `comptime impl` 实现。
- 用 `template fn` 与 `template test` 在多份实现与多组测试之间复用契约与测试夹具。
- 面向目标专属 `^attrs.compilation.intrinsic_enum` 封装，按场景分别使用 `inline if build.target.features.get(.feat) matches true?` 做编译期剪枝、`^attrs.compilation.target_feature(...)` 做运行期 CPU 动态分派，以及 `^attrs.compilation.project(...)` 路由至设备流水线。

## Flurry 机制选型矩阵

| 工程需求 | 首选机制 | 避免优先采用 |
|---|---|---|
| 可恢复失败并终止当前调用 | `!E T`、`expr!`、`expr! { ... }` | 代数效应或自定义包装枚举 |
| 沿调用图向下传递只读环境配置 | `^attrs.effects.direct_passing` | 全局可变静态量或臃肿的配置结构体透传 |
| 可替换的 I/O、日志或时钟 | 直接 `effect` / `effect enum` + `.use(handler)` | 全局单例 |
| 零开销推送流与迭代管线 | `inline effect`（`Iterator` / `emit_item`） | 堆分配回调队列 |
| 生成器或自定义协作式调度器 | 捕获型 `catch k: builtin.Continuation` + `.use(pool)` | 手写庞大的状态机枚举 |
| 带结构化取消的并发子任务 | `async effect` + `.await` + `.use(runtime)` | 脱离作用域管理的孤儿线程 |
| 编译期校验或代码生成 | `comptime`、`Type.repr_of`、`derive fn`、CMTT | 前端语法宏（留给真正需要新表面语法的场景） |
| 关键内核的强正确性证明 | `verified fn`（`requires` / `ensures` / `outcomes`） | 关闭检查或扩大 `unsafe` 范围 |

## 内置包架构（Sysroot 有向无环图）

Flurry 的标准环境由严格有序的**六个**内置 sysroot 包组成（详见 [`library/README.md`](../../../library/README.md) 与 [`library/STRUCTURE.md`](../../../library/STRUCTURE.md)）：

```text
attrs <- verification <- builtin <- meta <- build <- std
```

- **默认 prelude**：`attrs`、`verification`、`builtin`、`meta` 与 `build` 的 prelude 会自动导入用户包（通过普通通配查找与声明身份去重解析）。
- **显式导入 `std.prelude`**：`std.prelude` 不隐式导入——面向宿主平台的代码须显式书写 `use std.prelude.*;`。
- **没有 `Option` 或 `Result` 枚举**：可选值（`?T`、`null`、`x?`）与错误结果（`!E T`、`error e`、`x!`、`! { ... }`）都是由 `builtin` 提供辅助协议的语言原生类型，而非标准库包装枚举。

## 内置包与 `std` 速查索引

### 核心 Sysroot 包（`attrs`、`verification`、`builtin`、`meta`、`build`）

| 内置包 | 默认 Prelude | 核心公开模块与符号 | 源码入口 |
|---|---|---|---|
| **`attrs`** | 是 | `abi(.c \| .system \| ...)`、`comptime_phase`、`metadata`、`stable_since`；`attrs.packed.{byte, bit}`、`attrs.layout.align`、`attrs.mem.volatile`、`attrs.purity.{p0..p5, value_receiver}`、`attrs.effects.{direct_passing, stack_strategy}`、`attrs.compilation.{intrinsic_enum, pipeline, project, target_feature, inline_always, inline_never, cold}`、`attrs.pipeline.*`、`attrs.codegen.{max_frame, naked}`、`attrs.derivation.default`、`attrs.macros.*`、`attrs.quote_fn_template.*` | [`library/attrs/README.md`](../../../library/attrs/README.md) |
| **`verification`** | 是 | `MemoryView`、`MemoryEffect`、`AsCell`、`read`、`write`、`kill`、`move`、`connect`、`system`、`modify`、`empty_effect`、`empty_view`、`union_view`、`sub_view`、`separated`、`reach_subset`、`reach_static`、`repeatable`、`nonescaping_args`、`ptr_from_addr`、`spec_ptr_cast` | [`library/verification/README.md`](../../../library/verification/README.md) |
| **`builtin`** | 是 | 原语类型（`bool`、`char`、`u8`–`u128`/`i8`–`i128`/`usize`/`isize`、`f16`/`bf16`/`f32`/`f64`、`Integer`/`Float`、`str`、`BitVec<N>`、`Array<T, N>`、`Slice<T>`、`Tuple<...Es>`）、`OptionalOps`/`ErrorResultOps`、`Once`/`Linear`/`Clone`/`Copy`/`Drop`、`Eq`/`Ord`/`Hash`/`Default`、`Iterator`/`emit_item`/`StepIterator`、`HandleEffect`/`HandleCapturingEffect`/`HandleError`/`Await`/`AsyncRuntime`/`AsyncHandle`、`builtin.fmt`（`Display`/`Debug`/`ByteWriter`）、`builtin.text`、`builtin.math`、`builtin.atomics`、`builtin.control`、`builtin.mem` | [`library/builtin/README.md`](../../../library/builtin/README.md) |
| **`meta`** | 是 | `meta.List<T>`、`meta.Object`、`meta.Map`/`meta.Set`、`meta.math`、`meta.type_id`、`StructBuilder`/`EnumBuilder`、反射（`Type.repr_of`、字段与变体）、`ComptimeEq`/`ComptimeOrd`/`ComptimeHash`/`ComptimeDisplay`/`ComptimeDebug`、CMTT 代码类型（`ExprCode`、`PatternCode`、`ArmCode`、`CodeContext`）、AST 与 Token 缓冲区（`TokenBuffer`、`FlurryExpr`、`Parse`）、`meta.compilation` | [`library/meta/lib.fl`](../../../library/meta/lib.fl) |
| **`build`** | 是 | `build.mode`、`build.target`（`arch`、`os`、`pointer_bits`、`features.get(.feat)` 及 `is_64_bit`、`has_feature`）、`build.package_metadata(alias)`（`features.get(.key, T)`） | [`library/build/README.md`](../../../library/build/README.md) |

### 宿主标准库（`std` —— 显式导入 `use std.prelude.*;`）

导入 `use std.prelude.*;` 会引入核心分配器原语（`Allocator`、`DefaultAllocator`、`AllocErr`、`DecideAllocErr`、`deliver_alloc`、`is_default_allocator`）、`Box`、`Vec`、`Slice`、`String`、`CowStr`、`Arc`、`Path`/`PathBuf`、`Send`/`Sync`、`IoErr`/`Reader`/`BufRead`/`Write`、`Display`/`Debug`/`ByteWriter`/`FormatErr`、格式化函数（`format`、`format_into`、`print`、`println`、`eprint`、`eprintln`、`write_fmt`、`comptime_format`）以及断言/中止辅助（`panic`、`assert`、`assert_eq`、`abort`）。更专项的能力分布在 `std` 各子模块中：

| 子模块 | 核心公开类型、效应与函数 |
|---|---|
| **`std.mem`** | `AllocErr`、`RawBlock`、`Allocator`、`SystemAllocator`、`DefaultAllocator`（`.default`）、`Id`、`is_default_allocator`、`DecideAllocErr`、`deliver_alloc`、`FixedBufferAllocator`、`ArenaAllocator`、`Box<T, .A, .allocator>`、`Layout` |
| **`std.collections`** | `Vec<T, .A, .allocator>`、`VecDeque<T, .A, .allocator>`、`BinaryHeap<T, .A, .allocator>`、`HashMap<K, V, .A, .allocator>`、`HashSet<T, .A, .allocator>`、`Slice` 扩展工具 |
| **`std.string`** / **`std.text`** | `String<.A, .allocator>`、`CowStr`、`CompactStr`、UTF-8 辅助工具（`Utf8Err`、`validate_utf8`、`from_utf8`、`String.from_utf8_lossy`） |
| **`std.fmt`** | 编译期校验的 `format`、`format_debug`、`format_into`、`write_fmt`、`comptime_format`、`print`、`println`、`eprint`、`eprintln`、`FormatErr` |
| **`std.io`** | `Reader`、`BufRead`、`Write`、`Seek`、`SeekFrom`、`ByteWriter`、`Stdin`、`Writer`、`Cursor`、`BufReader`、`BufWriter`、`IoErr` |
| **`std.fs`** / **`std.path`** | 仿射 `File`（`open_str`、`create_str`、`read`、`write`、`Seek`、`Drop`）、`read_to_string`、`write_str`、`Path`、`PathBuf`、`AsPath` |
| **`std.env`** / **`std.process`** / **`std.panic`** | `env_var`、`vars`、`args`、`current_dir`、`temp_dir`、`EnvErr`；`Command`、`Child`、`Output`、`ExitCode`、`ExitStatus`、`exit`、`abort`；`panic`、`assert`、`assert_eq`、`set_panic_hook` |
| **`std.ffi`** | `CStr`、`CString<.A, .allocator>`、`with_cstr`、`NulErr`、`FromBytesWithNulErr` |
| **`std.time`** | `Duration`、`Instant`、`SystemTime`、`TimeErr`、`sleep`、代数 `Clock` 效应、`SystemClock`、`with_system_clock` |
| **`std.sync`** / **`std.thread`** | `Send`、`Sync`、`Arc`、`Mutex`、`RwLock`、`Condvar`、`OnceLock`、`LazyLock`、`Barrier`、`Semaphore`、通道（`mpsc`、`mpmc`、`oneshot`、`broadcast`）、`spawn`、`scope`、`Thread` |
| **`std.runtime`** | `TypedContinuation<Y, B>`、`StackPool`、`StackSlot`、`StackPoolErr`、`BoundedStackPool`、`GuardedStackPool`、`bounded_stack_bytes_for`、`verify_bounded_stack_bytes`、`require_bounded_stack_bytes`（异步 trait 与句柄 `Await`、`AsyncRuntime`、`AsyncHandle` 位于 `builtin`） |
| **`std.net`** | `IpAddr`、`Ipv4Addr`、`Ipv6Addr`、`SocketAddr`、`TcpListener`、`TcpStream`、`UdpSocket`、`UnixListener`、`UnixStream`、`NetErr`、`AddrParseErr` |
| **`std.asm`** / **`std.simd`** / **`std.os`** | `std.asm.X86`、`std.asm.AArch64` intrinsic 枚举；SIMD 辅助；`std.os.fd`、`std.os.linux`、`std.os.unix` 平台封装 |

### 日常高频 API 备忘

- **类型与反射查询**：`Type.size_of(T)`、`Type.align_of(T)`、`Type.repr_of(T)` 与 `meta.type_id(T)`。
- **定长数组与切片**：`Array<T, N>.from_repeat(val)` 用于按常量值填充定长数组；`Slice<T>` 表示借用的连续视图。
- **分配器参数化接口**：默认句柄 `std.mem.DefaultAllocator.default`、运行时身份 `std.mem.Id<alloc>`、条件错误行 `std.mem.DecideAllocErr(alloc)` 以及结果适配 `std.mem.deliver_alloc<alloc>(res)`。
- **命名约定**：所有路径统一用点分隔（不用 `::`）；错误类型采用以 `Err` 结尾的 `PascalCase`（`IoErr`、`AllocErr`、`Utf8Err`、`ParseErr`），错误枚举变体同样用 `PascalCase`；普通枚举变体使用 `snake_case`。

## 本章要点

- 务实组合 Flurry 的五个层次：将热路径保持在 `L0`–`L2`（值、指针、`outcomes`、`quote` 分配器），用 `L3`（`comptime`、反射、`derive fn`）消除结构样板，把 `L4`（效应、`verified`、流水线投影）用在显式能力边界、形式化保障与多目标后端上。
- 牢记严格的 sysroot 有向无环图（`attrs <- verification <- builtin <- meta <- build <- std`）：五个核心 prelude 自动导入，而 `std.prelude` 始终通过 `use std.prelude.*;` 显式引入。
- 优先使用原生 `?T` 与 `!E T` 处理缺失与错误，用 `^attrs.effects.direct_passing` 传递零参只读上下文，用 `inline effect` 融合推送流，用 `async effect` + `.use(runtime)` 组织结构化并发。

## 后续探索

- 如需查阅完整的形式化规则、边界条件与编译器契约，可浏览权威规范目录 [`docs/README.md`](../docs/README.md) 以及全局表面语法 [`docs/grammar/syntax`](../../../docs/grammar/syntax)。
- 如需参考内置协议、分配器容器与效应处理器的地道 Flurry 源码实现，可直接阅读 sysroot 源码总览 [`library/README.md`](../../../library/README.md)。

---

**导航：** [← 31. 异构流水线投影与硬件 Intrinsic](31-heterogeneous-pipeline-projection-and-intrinsics.md) · [教程目录](README.md)

**延伸阅读：** [内置包规范](../docs/code-organization/builtin-packages.md) · [Sysroot 总览](../../../library/README.md) · [六包源码结构](../../../library/STRUCTURE.md) · [`std` 标准库参考](../../../library/std/README.md)
