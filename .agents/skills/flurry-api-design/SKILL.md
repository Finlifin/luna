---
name: flurry-api-design
description: >-
  Design idiomatic Flurry library APIs, public interfaces, type hierarchies,
  allocator-parametric containers, trait and two-phase comptime/runtime
  protocols, algebraic effects, derivation strategies, memory-view reachability
  contracts, module layouts, and Tier 1/2/3 ecosystem boundaries. Use whenever
  architecting or reviewing Flurry packages, public APIs, traits, effects,
  or library interfaces (接口设计 / API design).
---

# Flurry 接口与库架构设计指南（`flurry-api-design`）

本 skill 用于设计**健壮、完备、鲁棒、零开销、可拓展、可维护、可组合、高可读且简洁**的 Flurry 公开接口与包架构，避免把 C/C++/Rust/Zig 的接口惯性硬搬进 Flurry。

编写或重构具体函数体、热路径、位操作与测试时，配合使用 [`flurry-programming`](../flurry-programming/SKILL.md)。权威语义以 `docs/`、`AGENTS.md` §5 与 `ecosystem/README.md` 为准。

---

## 1. 五条核心接口设计原则

1. **用类型系统编码契约，让非法状态不可构造**：用 `enum` / `discrete_tag` 模式枚举 / `OptionCase` / `Linear` / `newtype` / `requires` 子句把所有权、空值、状态机前置条件与编码约束前置到编译期，而不是写进文档注释。
2. **正交概念必须分离，拒绝笨重的「大一统接口」**：当两个抽象在索引方式、类型变换、内存所有权或阶段形态上正交（如按字段 `Symbol` 投影的 `StructSoa<S>` 与按位置索引的 `TupleSoa<...Es>`），分别给出专注的一等类型/接口，仅在底层原语上共享实现。
3. **默认零开销与零样板，高级能力按需显式付费**：分配型类型默认零本体字段 + 零 `AllocErr`（`DefaultAllocator` + `DecideAllocErr`），自定义分配器自动获得类型级身份区分与可恢复 `AllocErr`；借用与视图默认零拷贝（`&r T`、`Slice<T>`、`CowStr`），同时提供 `*_into` 复用入口。
4. **开放组合而非封闭孤岛**：先查 Tier 1 标准协议与 `ecosystem/` 27 个 Tier 2 薄协议包；高阶回调统一接受 `%c fn(...)`；错误用开放行 + `HandleError` 适配器组合；上下文与横切扩展用 `effect` / `^attrs.effects.direct_passing` / 具名 `derive fn` 表达。
5. **公开边界必须显式、稳定且对增量编译友好**：`pub fn` 显式写全 `&r T` 可达性与精确错误/效应行；`lib.fl` 只做显式 `pub use`（禁止 `pub use A.*;`）；大型实现拆为包私有 `impl:name` 并用 `impl use` 挂载以保护 Stage 5 头部哈希。

---

## 2. 六大接口设计决策树

### 2.1 类型、布局与所有权建模

| 设计需求 | 首选 Flurry 机制 | 避坑要点 |
|---|---|---|
| 逻辑互斥状态 / 带载荷变体 | `enum`（层次分组用 `group.{ a, b }`） | 拒绝「字段+注释说明另一含义」的伪 union；普通变体 `snake_case` |
| 紧凑空值句柄（fd、索引、C 指针） | `struct Id { raw: u32 }` + `impl OptionCase` | `?Id` 零 tag 开销；严禁导出 `NO_ID = u32.MAX` 哨兵常量 |
| DOD / 池化句柄的类型化模式解构 | `VariantPatternView` / `StructPatternView` / `ListPatternView`（+ `Stable*`） | 保持扁平 SoA 布局同时支持上层直接 `match` 解构，避免暴露裸 tag/偏移解码 |
| 字节/指令/词法协议编码 | `^attrs.layout.{base_type, width, discrete_tag}` `pattern enum` | 全覆盖支持安全 `.as(E)`，部分覆盖用 `E.try_from(raw) -> ?E` |
| 紧凑标志位 / 位域协议头 | `^attrs.packed.bit struct`（≤ 256 位） | LSB-first 直降 `BitVec<W>`；禁止对内部字段取指针 |
| 紧致 C 线协议覆盖 | `^attrs.packed.byte struct`（`align = 1`） | 禁止取对齐字段指针；不用于含自然对齐填充的普通 C 结构体 |
| 外部类型的本地 trait 适配 / 强类型 ID | `newtype View = T;` + `.as(View)` | 独立名义身份、不继承底层方法；`typealias` 透明且不授予孤儿归属权 |
| 必须消费且不可丢弃/复用的凭证 | `impl Linear for Token {}` | 如加密 nonce、chunked 终止器、span token；与 `Once`/`Drop`/`Copy`/`async effect` 返回互斥 |
| 普通拥有型资源（内存/OS/FFI 句柄） | 默认仿射（`Once`）+ `impl Drop` | 聚合字段按**逆序**析构；`Copy` 与自定义 `Drop` 互斥 |
| 仅内部字段带默认值 | `struct Config { limit: usize = 64usize }` | 构造必须全名 `id: expr`（无字段简写），按声明顺序初始化 |

### 2.2 参数位置、默认值、收集与可调用对象

1. **位置 `comptime T: Type` vs `where` 子句**：
   - 调用方**每次必须显式写、无法从其他实参推导**的类型参数 → 普通位置 `comptime T: Type`（如 `from_json_str(User, text)`、`obj.get(.key, bool)`、`ptr.cast(u8)`）。
   - 可从实参/返回上下文推导的类型、带默认值的策略/分配器参数、可选覆写参数 → `where` / `<...>` 子句（如 `.A: Type = DefaultAllocator`）。
   - 已有完整列表或包时优先具名整包传递（`Tuple<.Es = Es>`、`f(.items = pack)`），避免先展开再收集。
2. **可选命名默认参数（`.name: T = expr`）**：
   - 用于替代布尔参数汤（如 `.pretty: bool = false, .max_depth: usize = 64usize`）或前后依赖默认值（`.count: usize = total - start`）。
   - **硬约束**：runtime 默认表达式必须满足 **P3 稳定观测 + 有限完成**（不得有 I/O、外部写入或未证终止循环）。
3. **变参与声明式配置 DSL**：
   - 同构/异构位置包：`...items: T`（默认收集 `Tuple`，可由 `VariadicCollector` 定制）。
   - 具名属性包：`...props: T`（调用处 `widget { gap: 12.0f32, ... }`，收集匿名记录；配合真 `meta.reflection` + `inline for` 在编译期校验每个字段名与类型）。
4. **高阶回调参数**：
   - 永远优先写 `f: %c fn(A) -> B where c: Type.vars.Closure`，同时零成本兼容普通函数与捕获闭包；**不要用裸 `fn(A) -> B`** 挡掉有状态闭包（除非明确对接 C ABI 或存储无捕获函数指针）。
   - 希望调用方支持 `f(a) do |x| ...` 尾随语法和 `_0` 简洁占位符时，在形参前加 **`lambda`** 修饰（如 `lambda pred: %c fn(*T) -> bool`）。
5. **调用点元数据（`implicit`）**：断言/日志/诊断位置优先用 `implicit __file__: str, implicit __line__: u32`（`ImplicitPassing`），不让调用方手传文件名行号。
6. **函数族选型**：普通计算用 `fn` / `pure fn`；依赖前序 `comptime` 参数的返回类型用 `defer TypeExpr`；需保留不透明类型身份用范式头 `pure comptime fn Foo<...> -> Type`（尖括号不展开），需计算归约用圆括号 `pure comptime fn Calc(...) -> Type`；共享签名/夹具用 `template fn` / `template test`；包内封闭多分支分派可用 `open fn`（`case pat`）。

### 2.3 错误、效应、处理器与异步边界

| 语义场景 | 正确接口形态 | 为什么不用替代品 |
|---|---|---|
| 值可能合法缺失（查找、弹栈、尾元素） | `?T`（非失败语义） | 避免给正常「未找到」造无意义错误枚举 |
| 预期可恢复失败（解析、IO、越界、协议错误） | `!DomainErr T` / `![E1, E2] T`（`PascalCaseErr` + `PascalCase` 变体） | 错误行自动去重、独立高效 ABI，不走 continuation；禁止返回 `i32`/`bool` 错误码 |
| 跨层批量错误映射 | 零大小 `impl HandleError<SrcErr, !DstErr T> for Adaptor where T` + `pub const adaptor` | 调用方一行 `.use(adaptor)!`，消灭重复 `match` 映射 |
| 零分配流式输出 / 钩子 / 策略注入 | `effect on_item(item: Item);` / `inline effect`（热循环） | 无需为回调分配堆或写状态机，支持局部转发与嵌套层 |
| 隐式只读环境 / 主题 / 配置（0 参） | `^attrs.effects.direct_passing effect cfg() -> Cfg;` | 安装时求值一次、零 TLS、支持局部覆盖且函数只声明所需单项 `#Settings.width` |
| 多步挂起/恢复（UI 手势、生成器、协程） | `effect pull(catch k: Continuation)` + `TypedContinuation` + `BoundedStackPool`（`.use(pool.ref)`） | 直行代码自动维护局部状态与 `Drop`，可用 `require_bounded_stack_bytes` 编译期校验栈界 |
| 并发 I/O 与结构化子任务 | `async effect` + `.await` + `(comp).use(rt.ref)` | 结构化作用域取消；注意 **`Linear` 不可作 `async effect` 返回值** |

### 2.4 分配器、可达性与内存契约（详模板见 [references/type-allocator-memory-contracts.md](references/type-allocator-memory-contracts.md)）

- **分配型容器与操作铁律**：
  - 统一携带运行时依赖 allocator 子句：
    ```flurry
    where
        .A: Type = std.mem.DefaultAllocator,
        requires A :- std.mem.Allocator,
        quote .allocator: lift *A = std.mem.DefaultAllocator.default,
    ```
  - 公开分配 API 同时提供可恢复 `try_*`（返 `!AllocErr T`）与默认零噪声主入口（返 `!DecideAllocErr(alloc) T` 或 `!DecideAllocErr(alloc) !DomainErr T`，内部调用 `deliver_alloc<alloc>(...)`）。严禁硬编码 `SystemAllocator` 或向默认分配器调用方泄漏 `!AllocErr`。
  - 跨容器/跨缓冲区操作为目标缓冲区引入独立第二组 allocator 参数（`OA, quote oa: lift *OA`）。
- **可达性 `&r T` 与视图设计**：
  - **指针/借用视图类型**（`Slice<T>`、`NonNull<T>`、`JsonScanner`）实现 `builtin.AsCell`，让 `&self` 直接指代底层目标区域。
  - **拥有型堆容器**（`Vec`、`String`、`HashMap`、`JsonDoc`）**不要实现 `AsCell`**；改为暴露命名 `spec fn` 视图（`buffer(*self)`、`at_view(*self, i)`、`sub_view(*self, lo, hi)`），公开借出方法显式标注 `-> &self.buffer() Slice<T>` / `-> &self.buffer() ?*T`，防止移动容器描述符误杀堆视图。
  - `pub fn`、`case` 与 `trait` 方法**绝不自动从函数体推导 `&r T`**；返回借用切片/`str`/指针时必须显式标注 `&input` / `&(a, b)`（泛型非指针返回值如 `Vec<T>.get -> ?T` 由参数多态元素溯源自动传递）。
- **纯度与内存效果**：
  - 无外部状态依赖的纯值计算标 `pure fn`（P4 契约；内部允许私有 `var` 与局部指针）。
  - 底层容器/分配器关键原语可声明精确 `outcomes`（含 `case:within_cap ... => ..., case:need_realloc else => ...`），帮助调用方与优化器证明视图保留或重排合法性。

### 2.5 Trait、两相协议、一致性与元编程（详模板见 [references/traits-effects-metaprogramming.md](references/traits-effects-metaprogramming.md)）

- **固有方法优先**：类型自身操作放固有 `impl T`，不造带前缀自由函数，也不为单阶段固有操作发明单用途 trait。
- **动态接口 `dyn Trait`**：仅在需要异构集合、插件边界或运行时多态时使用；裸 `dyn Trait` 为 2 `usize`，若实现依赖运行时环境会自动推导为 `%c dyn Trait`（转交函数需参数化 `%c dyn Trait where c: Type.vars.Closure`）。
- **两相 trait 选型铁律**（禁止混用）：
  - **用户会直接调用同名方法**（`Eq`、`Ord`、`Hash`、`Display`、`OptionalOps`）：双轨分离 — runtime `trait Foo` + `pure comptime trait ComptimeFoo`（方法名完全相同、不加 `comptime_` 前缀；comptime 方法 `self` 用值引用语义，无 `*self`）。
  - **编译器协议，用户不直接调用**（`ListPatternView`、`VariadicCollector`、`LiteralInto`）：**单 trait 两相** — 在同一 trait 上用 `^attrs.comptime_phase` 标注 comptime 成员，以 `impl` + `comptime impl` 分别兑现。
- **一致性与特化边界**：
  - 外部 trait 遵守**有序本地身份孤儿规则**（从外到内、从左到右必须在遇到任何自由类型变量前碰到本包名义头：`Pair<Local, T>` 合法，`Pair<T, Local>` 拒绝）。
  - 利用结构精度做 **Precision 0 泛化桥接 + Precision 1+ 具体特化**（注意：重复变量 `Pair<T, T>` 与 `requires` 约束**不提高精度**，会导致同精度冲突！用 `requires not Type.predicates.is_pointer(T)` / `is_error(T)` 切分互斥域）。
- **派生策略与领域属性**：
  - 为用户结构体/枚举提供 `pub derive fn strategy(.opt: ... = ...) for MyTrait<.tag>`，支持 `derive MyTrait<.tag>.use(pkg.strategy(.opt = ...)) for User;`。
  - **开放 `Symbol` 参数化协议绝不注册全局 `^attrs.derivation.default`**，把策略选择权交由具体实现包与调用方。
  - 领域属性统一归入 `<pkg>.attrs` 并使用域前缀 plain key（如 `{ my_pkg_rename: name }`），严禁占用 `__flurry_*`。

### 2.6 模块组织、`impl use` 与三层生态边界

- **标准包结构**：
  ```text
  my_pkg/
  ├── package.fl       -- 声明式包清单（省略 5 个隐式内置包，只声明 std 与外部/同级依赖）
  ├── README.md        -- 职责边界、公开 API、示例与非目标
  └── src/
      ├── lib.fl       -- 包入口 + 显式 `pub use` 再导出（禁止 `pub use m.*;`，不写庞杂内核）
      ├── errors.fl    -- `*Err` 枚举、Debug 与可复用 `HandleError` 适配器
      ├── types.fl     -- 核心数据结构、布局定义与 `impl use` 挂载清单
      ├── <core>.fl    -- 按职责单一拆分的子模块（拒绝 `utils.fl` 大杂烩）
      └── tests.fl     -- 独立行为/契约/边界测试（含自定义分配器与拒绝/错误路径）
  ```
- **用 `impl use` 解耦大实现并保护增量早停**：将大型 trait/固有实现写成子模块内**不带 `pub`** 的 `impl:name` / `derive:name`，在 `types.fl` 的 `struct`/`enum` 体内或定义模块挂载 `impl use codec_impl.json_encode;`（若模块名被字段遮蔽则写 `.codec_impl.json_encode;`）。
- **最小可见性**：默认无修饰为**包内可见**（非私有），仅对外稳定契约标 `pub`，模块内部辅助标 `private`。
- **三层生态纪律（`Tier 3 -> Tier 2 -> Tier 1` 单向无环）**：
  - **Tier 1（`library/` 6 个内置包）**：仅放与编译器耦合的原语、`builtin.math`、`meta`、`attrs`、`build`、`std` 核心基础设施与 `verification`。
  - **Tier 2（`ecosystem/` 27 个官方薄协议包）**：只定义参数化 trait、双相/双轨 comptime 契约、薄 `effect`、`*Err`、纯值描述符与域前缀属性；**零具体引擎/查表/OS 驱动/隐式全局分配**。
  - **Tier 3（`packages/` 与社区包）**：具体实现引擎、具名 `derive fn`、SIMD 内核、效应 handler；零编译器特权，优先对接已有 Tier 2 协议。

---

## 3. 接口设计九维评审清单

定稿任何 Flurry 公开 API 或包架构前，逐项审查：

- [ ] **健壮性**：非法状态是否已由类型/`enum`/`OptionCase`/`Linear`/`requires` 静态排除？`pub fn` 返回视图是否全部显式标注 `&...`？`unsafe fn` 前置条件是否清晰不可误用？
- [ ] **完备性**：正常/空/边界/错误/自定义分配器 OOM/部分初始化早退路径是否全部建模且无魔法哨兵？自定义属性/反射是否静态拒绝未知字段？
- [ ] **鲁棒性**：分配型公开接口是否遵循 `DecideAllocErr`（默认零 `AllocErr`，自定义可恢复）？是否无裸 `i32`/`bool` 错误码与静默丢错？外部输入是否有深度/长度上限参数？
- [ ] **性能**：核心数据路径是否默认零拷贝（`Slice`/`str`/`CowStr`/`&input`）？是否同时提供便捷返回与 `*_into` 缓冲复用？布局是否利用 `OptionCase`/`packed.bit`/默认零大小 allocator？泛型接口是否允许内部编译期特化？
- [ ] **可拓展性**：是否支持自定义运行时依赖 allocator？开放扩展点是否采用参数化 trait + 具名 `derive fn` / `effect` / `direct_passing` 而非硬编码单实现？开放 `Symbol` 协议是否未滥用全局默认派生？
- [ ] **可维护性**：正交概念是否已拆分？`lib.fl` 是否仅做显式聚合导出？大型 `impl` 是否考虑 `impl use` 解耦？模块边界与最小可见性（`pub`/默认/`private`）是否清晰？
- [ ] **可组合性**：是否实现了适用的 Tier 1 标准协议（`Clone`/`Copy`/`Eq`/`Ord`/`Hash`/`Debug`/`Display`/`Default`/`Drop`/`Iterator`/`Index`/`From`/`TryFrom`/`OptionCase`/`AsCell`/运算符）并检查对接 `ecosystem/` Tier 2 协议？高阶参数是否用 `%c fn`？跨层错误是否提供可复用 `HandleError` 适配器？
- [ ] **可读性**：必传类型是否在位置参数 `comptime T: Type`、可选策略是否在命名默认参数 `.opt = ...`？命名是否严格符合 `PascalCaseErr` / `PascalCase` 错误变体 / `snake_case` 普通变体 / `PascalCase` `Type` 工厂？
- [ ] **简洁度**：调用方日常路径是否无需冗余 `.as(Trait)`、无需手动传默认分配器、无需手写 `match` 转换错误、且支持 `derive A, B, C for T;` 组合？

---

## 4. 延伸参考（按需读取）

- [references/type-allocator-memory-contracts.md](references/type-allocator-memory-contracts.md) — 分配器子句与 `DecideAllocErr` 完整模板、`AsCell` vs `spec fn` 视图与 `&r T` 规则、`outcomes` 契约、`Linear` 与 `OptionCase` 实战范式。
- [references/traits-effects-metaprogramming.md](references/traits-effects-metaprogramming.md) — Tier 1/2 协议对照清单、两相 trait 选型、孤儿规则与 `impl use`、结构精度特化、参数化 `derive fn` + `meta.reflection`、代数效应/`direct_passing`/`HandleError`/`StackPool` 与 `template fn` 模板。
- 编写具体实现代码、性能优化与语法核查时，阅读 [`flurry-programming`](../flurry-programming/SKILL.md)。
- 设计高吞吐 SoA、零开销句柄、无锁分页池、零拷贝镜像与事务回滚等 DOD 架构时，阅读 [`flurry-dod-programming`](../flurry-dod-programming/SKILL.md)。
