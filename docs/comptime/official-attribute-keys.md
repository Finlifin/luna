# Flurry 官方属性键集中规范

## 规则

1. **统一前缀**：所有 Flurry 官方保留属性键（由编译器各阶段、标准库或官方宏系统识别与消费的键）**必须以 `__flurry_` 开头**，禁止引入无 `__flurry_` 前缀的官方属性键（如 `packed`、`abi`、`flurry_macro_kind` 等）。
2. **禁止裸附 key（含定义作用域内的 `.id expr` configuration），必须包装在 `attrs` 中**：
   - 定义作用域内的 `configuration`（`.id expr`，如结构体内的 `.packed true`）使用的是裸键语法；因此官方属性**不再使用定义作用域 `.id expr`（configuration）或 `^{ key: value }` 裸对象形式直接定义或附着**。
   - 所有官方属性必须通过 `attrs` 包的公开常量或 `pure comptime fn` 构造器（如 `^attrs.abi(.c)`、`^attrs.packed.byte`、`^attrs.packed.bit`、`^attrs.comptime_phase`、`^attrs.effects.direct_passing`、`^attrs.metadata(...)`、`^attrs.stable_since(...)`）对外暴露，避免在社区中形成直接依赖裸键名或用 `.id expr` 拼写官方属性的习惯。
   - 只有 `library/attrs/` 的内部实现模块与编译器对应的属性消费者允许引用 `__flurry_*` 内部键名。
3. **与普通用户数据区分**：除 `__flurry_*` 官方保留前缀外，属性系统对用户自定义元数据与领域属性完全开放，可直接附着非 `__flurry_*` 顶层键对象并按顶层键合并保留；`^attrs.metadata({ ... })` 仅作为可选辅助包装，不强制所有自定义属性经其封装。

---

## 官方属性键集中登记表

> 新增任何官方属性键前，必须先在本表登记，并在 `library/attrs/` 提供公开包装入口。

| 规范内部键名 | `attrs` 公开包装入口 | 值域 | 消费方与现状 |
| --- | --- | --- | --- |
| `__flurry_stable` | `attrs.version.stable()` / `attrs.stable()`（`attrs.prelude`） | `bool` | 声明稳定标记 |
| `__flurry_stable_since` | `attrs.version.stable(.since = v)`、`attrs.version.stable_since(v)`（`attrs.prelude`） | `str` | ABI `type_id` 规范版本锚点（[type_id.md](../type/type_id.md)） |
| `__flurry_experimental` | `attrs.version.experimental` / `attrs.experimental`（`attrs.prelude`） | `bool` | 标记实验性 API / 协议表面 |
| `__flurry_deprecated` / `__flurry_deprecated_reason` / `__flurry_deprecated_since` | `attrs.version.deprecated(.reason = ..., .since = ...)`（`attrs.prelude`） | `bool` / `?str` | 标记弃用 API 及其替代说明与起始版本 |
| `__flurry_enum_base_type` | `attrs.layout.base_type(T)` | `Type` | pattern / discrete-tag enum 的底层表示基类型（`configuration` 仅保留给用户键） |
| `__flurry_enum_width` | `attrs.layout.width(bits: usize)` | `usize` | 定宽 pattern enum 的显式总位宽 |
| `__flurry_enum_discrete_tag` | `attrs.layout.discrete_tag` | `bool` | 声明 enum 判别由位模式/常量模式承担，不额外附加 tag |
| `__flurry_enum_dst` | `attrs.layout.dst` | `bool` | 声明跨元素动态大小 pattern enum（DST） |
| `__flurry_comptime_phase` | `attrs.comptime_phase`（`attrs.prelude`） | `bool` | trait 成员阶段检查（单 trait 两相策略中标注 comptime phase 成员） |
| `__flurry_packed_mode` | `attrs.packed.byte`、`attrs.packed.bit`（亦在 `attrs.layout.{byte, bit}` 导出） | `Symbol`（`.byte` \| `.bit`） | 结构体紧凑布局：`byte` 为 `align = 1` 任意 runtime 字段（禁对齐字段指针）；`bit` 为 POD 位打包直降 `BitVec<W>`（`W > 256` 警告） |
| `__flurry_align` | `attrs.layout.align(bytes: usize)` | `usize`（2 的幂，且 `<= 2^29`） | 为结构体、枚举、`newtype` 或结构体字段指定最小对齐字节数（不得与紧凑布局混用，不得使用配置点语法） |
| `__flurry_direct_passing` | `attrs.effects.direct_passing` | `bool` | 零参非 `async` 直接传递效应检查 |
| `__flurry_effect_strategy` | `attrs.effects.stack_strategy(mode: Symbol)` | `Symbol`（`.bounded_pool` \| `.guarded_pool` \| `.inline_frame`） | 效应或函数的栈分配与内联策略声明 |
| `__flurry_abi` | `attrs.abi(name: Symbol)`（`attrs.prelude`） | `Symbol` | 函数调用约定（如 `^attrs.abi(.c)`，含 C wrapper/trampoline 降码） |
| `__flurry_purity` | `attrs.purity.{p0, p1, p2, p3, p4, p5}` | `Symbol`（`.p0` \| `.p1` \| `.p2` \| `.p3` \| `.p4` \| `.p5`） | 运行时函数纯度层级约束（P0–P5 编译期纯度与终止／无 trap 检查） |
| `__flurry_metadata` | `attrs.metadata(data: Object)`（`attrs.prelude`） | `Object` | 用户自定义元数据可选辅助包装 |
| `__flurry_derivation_default` | `attrs.derivation.default` | `bool` | 默认派生策略标记 |
| `__flurry_volatile` | `attrs.mem.volatile`、`attrs.volatile` | `bool` | 易失内存／MMIO 访问控制（`struct`/`newtype`/字段级 `load volatile`/`store volatile` 与纯度 P0 降级；禁止安全区投影逃逸普通 `*T`，见下文 DR-0015） |
| `__flurry_inline_always` / `__flurry_inline_never` / `__flurry_cold` | `attrs.compilation.{inline_always, inline_never, cold}` | `bool` | 热点强制内联、禁止内联与冷慢路径隔离提示 |
| `__flurry_target_feature` | `attrs.compilation.target_feature(features: str)` | `str` | 为运行时函数启用/禁用目标 ISA 特性（调用点超集检查、`inline_always` 排斥与每架构编译期白名单校验，见下文 DR-0017） |
| `__flurry_pipeline` / `__flurry_intrinsic_enum` | `attrs.compilation.{pipeline, intrinsic_enum}` | `bool` | 流水线投影回调声明与目标 intrinsic 枚举标记 |
| `__flurry_pipeline_projection` | `attrs.compilation.project(protocol)` | 任意已注册 `^attrs.compilation.pipeline` 协议/回调 | 将 `fn`/`static`/`mod` 路由至指定编译域与主 Pass DAG（同声明互斥报 `E8301`；`package -> mod -> item` 单值覆写） |
| `__flurry_pipeline_with_rules` | `attrs.pipeline.with_rules(pkg)` | 规则包标识符/描述符 `Object` | 向 `FlowIR`/E-Graph 阶段挂载后验超优化规则包（`package -> mod -> item` 有序追加并纳入 `augment_hash`） |
| `__flurry_pipeline_with_pass` | `attrs.pipeline.with_pass(anchor, pass)` | `Object { anchor: Symbol, pass: T }` | 在标准 Typed Pass DAG 锚点（`.after_iir`/`.before_inline`/`.after_inline`/`.before_egraph`/`.after_egraph`/`.before_isel`/`.post_ra`/`.before_emit`）注入自定义 Pass（有序追加） |
| `__flurry_pipeline_schedule` | `attrs.pipeline.schedule(cursor_fn)` | `Exo 2` Cursor 调度函数 | 为 `fn`/`mod` 挂载用户态 RVSDG Cursor 调度策略（有序追加） |
| `__flurry_pipeline_profile` | `attrs.pipeline.profile(mode: Symbol)` | `Symbol`（`.debug` \| `.o1` \| `.release_safe` \| `.max_opt` \| `.release_small`） | 局部覆写优化档位（`package -> mod -> item` 单值覆写） |
| `__flurry_pipeline_joint_ra_sched` | `attrs.pipeline.joint_ra_sched(mode: Symbol)` | `Symbol`（`.auto` \| `.auto_select` \| `.spl_dp` \| `.bounded_unison` \| `.ssa_chordal`） | 选择后端寄存器分配与指令调度联合求解档位（单值覆写） |
| `__flurry_pipeline_multiversion` | `attrs.pipeline.multiversion(targets: List<Symbol>)` | `List<Symbol>` | 将函数按目标 ISA 特性列表（如 `[.avx512, .avx2, .scalar]`）在 DAG 中 `1 -> N` 分叉并生成 CPUID 分发壳 |
| `__flurry_pipeline_hydrate_group` | `attrs.pipeline.hydrate_group(group: Symbol)` | `Symbol` | 指定 `fn`/`static`/`mod` 原子归属的 `HydrationGraph` `Merge` 分组（单值覆写） |
| `__flurry_pipeline_section` | `attrs.pipeline.section(name: str)` | `str` | 指定 `fn`/`static`/`mod` 落盘段名（如 `".rodata.hot"`，单值覆写） |
| `__flurry_pipeline_align_section` | `attrs.pipeline.align_section(bytes: usize)` | `usize`（2 的幂，且 `<= 2^29`） | 指定 `fn`/`static`/`mod` 节区最小对齐字节数（单值覆写） |
| `__flurry_codegen_max_frame` | `attrs.codegen.max_frame(bytes: usize)` | `usize`（非零字节上界） | Push 模式栈帧硬上限约束，由后端 RA 与单调 `CertifiedBound` 核验（`mod -> item` 严格取更紧交集，放宽报 `E8306`） |
| `__flurry_naked` | `attrs.codegen.naked` | `bool` | 声明无编译器生成序言/尾声的裸函数（如 `flurry_rt._start`，要求 `unsafe fn`） |
| `__flurry_quote_fn_template_for_match_arms` | `attrs.quote_fn_template.for_match_arms` | `bool` | 标记无体 `template quote fn` 为 quoted match arm 模板（`use expr` in `match`） |
| `__flurry_quote_fn_template_allow_non_exhaustive_instance` | `attrs.quote_fn_template.allow_non_exhaustive_instance` | `bool` | 允许单条 `quote fn ... (case ...) use template` 实例非穷尽（最终 `match` 仍须穷尽） |
| `__flurry_pattern_stable` | `attrs.pattern.stable` | `bool` | 标记用户 `case` 视图可稳定重复求值／去重并纳入 `pattern_automata` 决策 DAG |
| `__flurry_macro_kind` / `__flurry_macro_variadic` / `__flurry_macro_grammar` | `attrs.macros.{ast, peg, macro3, macro4}` | `Symbol` / `bool` / `str` | 构造宏种类与语法元数据（禁止使用未加 `__` 前缀或裸附的旧键） |

---

## 专项安全与优化契约

### `^attrs.mem.volatile` 字段投影与 P0 纯度契约（DR-0015）

`*T` 指针类型本身不携带 `volatile` 限定符。为防止普通 `*T` 静默剥离易失读写语义与 P0 纯度：
- **禁止安全投影逃逸普通 `*T`**：在安全代码中，禁止从 `^attrs.mem.volatile` 字段（或 `^attrs.mem.volatile struct` 的非 volatile 字段）取出可绑定、可传参或可返回的普通 `*T` 指针（与 `^attrs.packed.byte` 禁止取对齐字段指针 `E2211` 对称）；仅允许在直接字段路径上读写（如 `r.ctrl.*`、`r.ctrl.* = v`），或在 `unsafe` 块内显式降级为普通指针。
- **跨函数传递方式**：需要跨函数传递 MMIO 寄存器指针时，传递外层 `*MmioStruct` 或将寄存器声明为 `^attrs.mem.volatile newtype Reg32 = u32` 并传递 `*Reg32`（因目标类型携带 `VOLATILE` 标记，独立编译的被调函数天然发射 `load volatile`/`store volatile` 且保持 P0，不发射 `nosync`/`readonly`/`memory(argmem: read)`）。

### `^attrs.compilation.target_feature(...)` 安全调用与内联契约（DR-0017 A + A2）

- **调用点安全超集检查（A2）**：标注 `^attrs.compilation.target_feature(...)` 启用目标基线之外 ISA 特性的运行时函数本身可保持安全 `fn`（其函数体默认安全），但在任意调用点必须检查 `callee.features ⊆ caller.features ∪ target.baseline_features`；若不满足，调用必须置于 `unsafe { ... }` 块内（由调用方负责运行时 CPU 特性探测）。
- **禁止安全函数指针擦除**：普通安全函数指针类型 `fn(...) -> ...` 不携带特性集合，禁止将要求额外 `target_feature` 的函数在安全代码中转换为安全函数指针（须使用 `unsafe fn(...)` 并在调用处承担硬件前置条件）。
- **内联约束**：禁止在同一函数上同时声明 `^attrs.compilation.inline_always` 与启用额外目标特性的 `^attrs.compilation.target_feature(...)`；后端亦须在调用方未静态具备被调方全部特性时抑制跨特性边界内联。
- **编译期每架构特性白名单**：编译器须按当前构建目标架构对照合法 ISA 特性白名单校验每个特性名，未知特性名或跨架构特性名直接在编译期报错，不得静默透传至 LLVM。
