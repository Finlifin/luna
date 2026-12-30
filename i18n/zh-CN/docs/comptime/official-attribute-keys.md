# Flurry 官方属性键集中规范

**语言：** [English](../../../../docs/comptime/official-attribute-keys.md) · 简体中文

## Intro

属性系统是 Flurry 将编译期元数据附着到声明、参数、语句与分支上的统一基础设施。由于属性表达式在编译期求值为通用的 `meta.Object`，如果不对编译器、标准库及官方宏体系所消费的保留键施加集中治理，就很容易出现三类工程问题：第一，官方键与用户领域元数据键发生静默命名冲突；第二，使用者直接手写裸键字符串或旧式定义作用域配置（`.id expr`）绕过参数校验，导致升级键名或收紧值域时破坏大面积调用点；第三，分散在前端、elaboration、流水线投影与后端代码生成中的多个消费者对同一保留键的值域和继承规则理解不一致。

本规范为所有 Flurry 官方属性键确立统一的命名边界、包装入口约束、集中登记清单以及专项安全与优化契约。通用属性语法、求值次序与合并规则见[属性系统](./attribute.md)。

## 规范核心原则

1. **统一保留前缀（`__flurry_*`）**：
   - 所有 Flurry 官方保留属性键——即由编译器各阶段（解析、elaboration、类型与布局分析、纯度与效应检查、流水线投影、优化与代码生成）、内置包或官方宏系统识别与消费的键——**必须以 `__flurry_` 开头**。
   - 禁止引入任何不带 `__flurry_` 前缀的官方属性键（例如历史或非规范的 `packed`、`abi`、`flurry_macro_kind` 等名称均不得作为官方键进入规范或实现）。
   - 保留前缀在命名空间层面隔离了语言基础设施与用户生态，保证任意用户自定义的常规键名不会在未来的语言版本中被意外征用为编译器指令。

2. **禁止裸附官方 key（含定义作用域 `.id expr` configuration），必须经 `attrs` 包装**：
   - 定义作用域内的 `configuration`（`.id expr`，例如早期结构体内部的 `.packed true` 写法）本质上是裸键附着语法；因此，**所有官方属性一律不再使用定义作用域 `.id expr`（configuration）或 `^{ __flurry_...: ... }` 裸对象形式直接定义或附着**。
   - 所有官方属性必须通过内置包 `attrs` 暴露的公开常量或 `pure comptime fn` 构造器附着，例如 `^attrs.abi(.c)`、`^attrs.packed.byte`、`^attrs.packed.bit`、`^attrs.effects.direct_passing`、`^attrs.metadata(...)`、`^attrs.stable_since(...)`。
   - 通过 `attrs` 包封装带来两项直接收益：构造器在编译期即可完成参数类型检查与合法值构造；同时，社区代码依赖的是稳定公开 API，而非编译器内部的私有键拼写。
   - **唯一例外**：仅 `library/attrs/` 的内部实现模块与编译器对应的属性消费者允许直接引用 `__flurry_*` 内部键名。

3. **与普通用户自定义元数据清晰区分**：
   - 除 `__flurry_*` 官方保留前缀外，属性系统对用户自定义元数据与领域属性完全开放。
   - 用户可以直接附着非 `__flurry_*` 顶层键对象（例如 `^{ route: "/health", retries: 3 }`）或在定义体内使用用户自定义 `configuration`（例如 `.codec_version 2`），这些键按普通顶层键合并与保留规则处理。
   - `^attrs.metadata({ ... })` 仅作为可选辅助包装，供希望把一组自定义数据集中封装到统一命名空间下的团队或框架使用，并不强制所有用户自定义属性都必须经过它。

下表总结了不同来源属性键的合法书写方式与消费边界：

| 键类别 | 键名形态 | 合法附着入口 | 禁止写法 | 消费方 |
| --- | --- | --- | --- | --- |
| 官方编译器／语言属性 | `__flurry_*` | `^attrs.*` 公开常量或构造器（可经 `use` 引入别名） | 裸对象 `^{ __flurry_...: ... }`、旧裸键 `^{ packed: true }`、配置语法 `.packed true` | 编译器各阶段、内置包、官方宏体系 |
| 用户自定义顶层属性 | 非 `__flurry_*` 任意键 | `^{ key: value }`、定义体内 `.key value`、用户自建 `pure comptime fn` 包装器 | 冒用 `__flurry_*` 前缀 | 反射（`target'attribute`）、用户派生器、宏与外部工具 |
| 封装式用户元数据 | `__flurry_metadata` | `^attrs.metadata({ ... })` | 裸写 `^{ __flurry_metadata: ... }` | 统一读取用户元数据包的反射工具 |

---

## 官方属性键集中登记表

> 新增任何官方属性键前，必须先在本表登记，并在 `library/attrs/` 提供公开包装入口。未登记的 `__flurry_*` 键不得在编译器实现中私自消费。

### 版本、稳定性与通用元数据

| 规范内部键名 | `attrs` 公开包装入口 | 值域 | 消费方与现状 |
| --- | --- | --- | --- |
| `__flurry_stable` | `attrs.version.stable()` / `attrs.stable()`（`attrs.prelude`） | `bool` | 声明稳定标记 |
| `__flurry_stable_since` | `attrs.version.stable(.since = v)`、`attrs.version.stable_since(v)`（`attrs.prelude`） | `str` | ABI `type_id` 规范版本锚点（[type_id.md](../type/type_id.md)） |
| `__flurry_experimental` | `attrs.version.experimental` / `attrs.experimental`（`attrs.prelude`） | `bool` | 标记实验性 API / 协议表面 |
| `__flurry_deprecated` / `__flurry_deprecated_reason` / `__flurry_deprecated_since` | `attrs.version.deprecated(.reason = ..., .since = ...)`（`attrs.prelude`） | `bool` / `?str` | 标记弃用 API 及其替代说明与起始版本 |
| `__flurry_metadata` | `attrs.metadata(data: Object)`（`attrs.prelude`） | `Object` | 用户自定义元数据可选辅助包装 |
| `__flurry_derivation_default` | `attrs.derivation.default` | `bool` | 默认派生策略标记 |

### 类型表示、布局与内存访问

| 规范内部键名 | `attrs` 公开包装入口 | 值域 | 消费方与现状 |
| --- | --- | --- | --- |
| `__flurry_enum_base_type` | `attrs.layout.base_type(T)` | `Type` | pattern / discrete-tag enum 的底层表示基类型（`configuration` 仅保留给用户键） |
| `__flurry_enum_width` | `attrs.layout.width(bits: usize)` | `usize` | 定宽 pattern enum 的显式总位宽 |
| `__flurry_enum_discrete_tag` | `attrs.layout.discrete_tag` | `bool` | 声明 enum 判别由位模式/常量模式承担，不额外附加 tag |
| `__flurry_enum_dst` | `attrs.layout.dst` | `bool` | 声明跨元素动态大小 pattern enum（DST） |
| `__flurry_packed_mode` | `attrs.packed.byte`、`attrs.packed.bit`（亦在 `attrs.layout.{byte, bit}` 导出） | `Symbol`（`.byte` \| `.bit`） | 结构体紧凑布局：`byte` 为 `align = 1` 任意 runtime 字段（禁对齐字段指针）；`bit` 为 POD 位打包直降 `BitVec<W>`（`W > 256` 警告） |
| `__flurry_align` | `attrs.layout.align(bytes: usize)` | `usize`（2 的幂，且 `<= 2^29`） | 为结构体、枚举、`newtype` 或结构体字段指定最小对齐字节数（不得与紧凑布局混用，不得使用配置点语法） |
| `__flurry_volatile` | `attrs.mem.volatile`、`attrs.volatile` | `bool` | 易失内存／MMIO 访问控制（`struct`/`newtype`/字段级 `load volatile`/`store volatile` 与纯度 P0 降级；禁止安全区投影逃逸普通 `*T`，见下文 DR-0015） |

### 构造与组合

版本化注册表为每个公开保留键指定唯一的 builtin ID 和载荷契约。只有受控绑定可以创建官方条目。拒绝经字面量、配置、动态键、具名实参收集、记录转换、生成代码以及 `set`、`replaced` 等对象编辑写入保留键。读取键名不授予写权限。复制、切片、拼接、移除和转发完整条目保留幸存值。替换条目须通过构造器，在新目标上重新检查。位置不参与值身份。独占的声明绑定不进入反射对象。

先检查每次出现，再组合结果。每个目标上，官方单值与标记只允许出现一次，经别名重复也要标明两处报错。元数据遵循普通本地覆盖。目标特性累积并检查蕴含与冲突。规则、pass 和调度器按定义作用域与源码顺序追加，保留重复。例如依次书写前缀 A、B，执行顺序为 A、B，反射则对同键只保留 A。

仅指定的策略沿包、外层模块、内层模块、定义继承。模块默认值仅对适用的子项生效。导入、调用、挂载和泛型使用点不转移策略。不支持的目标能力明确报错。验收产物时核实实际栈帧大小，以及裸函数无自动序言与尾声的要求。

### 接收者、效应、ABI 与纯度

| 规范内部键名 | `attrs` 公开包装入口 | 值域 | 消费方与现状 |
| --- | --- | --- | --- |
| `__flurry_value_receiver` | `attrs.purity.value_receiver` | `bool` | 将运行时 trait 中 `pure fn` 的 `*self` 直接内容视作只读值输入。实现继承此义务，调用者计入该读取，跟随所存指针另需证据。 |
| `__flurry_direct_passing` | `attrs.effects.direct_passing` | `bool` | 零参非 `async` 直接传递效应检查 |
| `__flurry_effect_strategy` | `attrs.effects.stack_strategy(mode: Symbol)` | `Symbol`（`.bounded_pool` \| `.guarded_pool` \| `.inline_frame`） | 效应或函数的栈分配与内联策略声明 |
| `__flurry_abi` | `attrs.abi(name: Symbol)` | `Symbol` | 目标平台支持的运行时函数与函数类型约定，或结构体与联合体的 `.c` 表示。 |
| `__flurry_purity` | `attrs.purity.{p0, p1, p2, p3, p4, p5}` | `Symbol`（`.p0` \| `.p1` \| `.p2` \| `.p3` \| `.p4` \| `.p5`） | 运行时函数纯度层级约束（P0–P5 编译期纯度与终止／无 trap 检查） |

### 编译提示、流水线投影与代码生成

| 规范内部键名 | `attrs` 公开包装入口 | 值域 | 消费方与现状 |
| --- | --- | --- | --- |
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

### 模板、模式与宏系统

| 规范内部键名 | `attrs` 公开包装入口 | 值域 | 消费方与现状 |
| --- | --- | --- | --- |
| `__flurry_quote_fn_template_for_match_arms` | `attrs.quote_fn_template.for_match_arms` | `bool` | 标记无体 `template quote fn` 为 quoted match arm 模板（`use expr` in `match`） |
| `__flurry_quote_fn_template_allow_non_exhaustive_instance` | `attrs.quote_fn_template.allow_non_exhaustive_instance` | `bool` | 允许单条 `quote fn ... (case ...) use template` 实例非穷尽（最终 `match` 仍须穷尽） |
| `__flurry_pattern_stable` | `attrs.pattern.stable` | `bool` | 标记用户 `case` 视图可稳定重复求值／去重并纳入 `pattern_automata` 决策 DAG |
| `__flurry_macro_kind` / `__flurry_macro_variadic` / `__flurry_macro_grammar` | `attrs.macros.{ast, peg, macro3, macro4}` | `Symbol` / `bool` / `str` | 构造宏种类与语法元数据（禁止使用未加 `__` 前缀或裸附的旧键） |

### 作用域继承与组合语义速览

对于可同时标注在 `package`、`mod` 与具体 `item`（`fn` / `static`）上的流水线与代码生成属性，消费者按以下三类策略组合外层与内层值：

| 组合策略 | 典型属性 | 语义规则 |
| --- | --- | --- |
| 单值覆写（`package -> mod -> item`） | `project`、`profile`、`joint_ra_sched`、`multiversion`、`hydrate_group`、`section`、`align_section` | 更内层的声明替换外层设置；同一声明上重复互斥投影（如同时标注两个 `project`）报 `E8301` |
| 有序追加（`package -> mod -> item`） | `with_rules`、`with_pass`、`schedule` | 外层项在前、内层项在后，同层按源码顺序保留重复项形成有序管线清单，并纳入缓存与增量构建哈希（如 `augment_hash`） |
| 单调收紧（`mod -> item` 交集） | `codegen.max_frame` | 内层只能维持或收紧外层给出的上界；试图在内层放宽栈帧上限报 `E8306` |

---

## 专项安全与优化契约

某些官方属性直接影响内存访问语义、纯度分析、硬件前置条件或内联边界，不能仅视作后端“提示”。以下契约构成编译期强制检查的一部分。

### `^attrs.mem.volatile` 字段投影与 P0 纯度契约（DR-0015）

`*T` 指针类型本身不携带 `volatile` 限定符。如果允许安全代码从易失字段上直接取出普通 `*u32` 并传递给一个独立编译的辅助函数，那么该辅助函数看到的只是一个普通指针，优化器就会合法地对其合并读写、外提循环或标注 `readonly`/`nosync`，从而静默剥离易失读写语义与 P0 纯度约束。为彻底杜绝这一健全性漏洞，Flurry 强制执行以下规则：

- **禁止安全投影逃逸普通 `*T`**：在 `safe` 代码中，禁止从 `^attrs.mem.volatile` 字段（或 `^attrs.mem.volatile struct` 的非 volatile 字段）取出可绑定、可传参或可返回的普通 `*T` 指针（该规则与 `^attrs.packed.byte` 禁止取对齐字段指针 `E2211` 对称）。
- **安全区允许的直接访问**：在 `safe` 代码中，仅允许在直接字段路径上执行读取与写入（例如 `r.ctrl.*`、`r.ctrl.* = v`），此时编译器在访问点直接看到目标的 `VOLATILE` 标记，从而发射 `load volatile` / `store volatile` 并将所在操作降级为 P0 纯度。若确实需要降级为普通指针，必须在 `unsafe` 块内显式执行并由开发者承担易失语义责任。
- **跨函数传递的标准方式**：需要跨函数传递 MMIO 寄存器指针时，应当传递外层 `*MmioStruct`，或将单个寄存器声明为 `^attrs.mem.volatile newtype Reg32 = u32` 并传递 `*Reg32`。由于目标类型自身携带 `VOLATILE` 标记，任何独立编译的被调函数天然对 `*Reg32` 发射 `load volatile` / `store volatile` 且保持 P0，不会发射 `nosync`、`readonly` 或 `memory(argmem: read)` 等破坏 MMIO 可观察顺序的后端属性。

#### 正例与拒绝例

```flurry
^attrs.mem.volatile
newtype Reg32 = u32;

struct UartRegs {
    ^attrs.mem.volatile
    ctrl: u32,
    status: Reg32,
}

-- 合法：通过携带 VOLATILE 标记的 newtype 指针跨函数传递
fn poll_status(reg: *Reg32) -> u32 {
    reg.*.as(u32)
}

-- 合法：直接通过外层结构指针与直接字段路径读写 volatile 字段
-- 注意：uart 类型为 *UartRegs，字段投影 uart.status 的类型已是 *Reg32
fn reset_uart(uart: *UartRegs) -> u32 {
    uart.ctrl.* = 1;
    poll_status(uart.status)
}
```

```flurry
-- 拒绝：在 safe 代码中将 ^attrs.mem.volatile 字段投影（uart.ctrl 类型为 *u32）逃逸为普通 *u32
fn leak_volatile_ptr(uart: *UartRegs) -> *u32 {
    uart.ctrl
}
```

### `^attrs.compilation.target_feature(...)` 安全调用与内联契约（DR-0017 A + A2）

在目标基线之外启用特定 ISA 扩展（例如在通用 x86-64 基线上启用 AVX2）会在硬件层引入未定义指令陷阱（`SIGILL`）风险。Flurry 将“函数体内部内存安全”与“硬件 ISA 前置条件”解耦处理，通过以下四条硬约束确保健全性：

- **调用点安全超集检查（A2）**：标注 `^attrs.compilation.target_feature(...)` 启用目标基线之外 ISA 特性的运行时函数本身可保持安全 `fn`（其函数体默认按 `safe` 检查）。但在任意调用点，编译器必须检查：
  $$\text{callee.features} \subseteq \text{caller.features} \cup \text{target.baseline\_features}$$
  若该包含关系不成立，调用点必须置于 `unsafe { ... }` 块内，由调用方负责先执行运行时 CPU 特性探测再调用。
- **禁止安全函数指针擦除**：普通安全函数指针类型 `fn(...) -> ...` 不携带目标特性集合。若允许把要求额外 `target_feature` 的函数隐式或显式转换为安全函数指针，就会绕过调用点超集检查。因此，在 `safe` 代码中禁止此类转换；必须使用 `unsafe fn(...)` 函数指针类型，并在调用处承担硬件前置条件。
- **内联互斥与边界抑制**：禁止在同一函数上同时声明 `^attrs.compilation.inline_always` 与启用额外目标特性的 `^attrs.compilation.target_feature(...)`。同时，即使未显式标注 `inline_always`，后端优化器也必须在调用方未静态具备被调方全部特性时抑制跨特性边界内联，防止扩展指令被提升到运行时特性探测分支之前执行。
- **编译期每架构特性白名单**：编译器必须按当前构建目标架构对照合法 ISA 特性白名单逐一校验特性名。任何未知特性名（如拼写错误）或跨架构特性名（如在 `aarch64` 目标上填写 `avx2`）直接在编译期报错，不得静默透传至 LLVM 或其他后端。

#### 正例与拒绝例

```flurry
^attrs.compilation.target_feature("+avx2")
fn fast_mix(a: u32, b: u32) -> u32 {
    a + b
}

-- 合法：调用方同样具备 +avx2，满足 callee.features ⊆ caller.features ∪ baseline
^attrs.compilation.target_feature("+avx2")
fn caller_with_avx2(x: u32, y: u32) -> u32 {
    fast_mix(x, y)
}

-- 合法：调用方不具备静态特性保证时，由调用方在探测后通过 unsafe 块承担硬件前提
fn dispatch_mix(has_avx2: bool, x: u32, y: u32) -> u32 {
    if has_avx2 {
        unsafe { fast_mix(x, y) }
    } else {
        x + y
    }
}
```

```flurry
-- 拒绝 1：调用方不具备 +avx2，且未置于 unsafe 块内
fn bad_safe_call(x: u32, y: u32) -> u32 {
    fast_mix(x, y)
}

-- 拒绝 2：将要求额外 target_feature 的函数擦除为普通安全函数指针
fn bad_fn_ptr() -> fn(u32, u32) -> u32 {
    fast_mix
}

-- 拒绝 3：inline_always 与启用额外特性的 target_feature 互斥
^attrs.compilation.inline_always
^attrs.compilation.target_feature("+avx2")
fn bad_inline_combo(a: u32, b: u32) -> u32 {
    a + b
}
```

### 官方属性消费实现不变量

实现新的官方属性消费者（包括前端检查、布局计算、流水线投影与后端代码生成）时，须遵守以下不变量：

1. 消费者仅通过集中登记的 `__flurry_*` 内部键名读取合并后的属性对象，不以未加前缀的裸键作为兼容回退。
2. 当键存在但值类型、枚举符号或数值范围不符合上表值域约束（例如 `align` 非 2 的幂或超过 `2^29`、`max_frame` 为 0 或比外层更宽松、目标特性不在当前架构白名单中）时，必须直接报告编译错误，并同时指向属性附着来源与目标声明。
3. 互斥组合（如 `^attrs.packed.byte` / `^attrs.packed.bit` 与 `^attrs.layout.align(...)` 同用，或同一声明上重复 `^attrs.compilation.project(...)`）必须在编译期显式拒绝，不得依赖属性书写顺序静默忽略其中一项。
