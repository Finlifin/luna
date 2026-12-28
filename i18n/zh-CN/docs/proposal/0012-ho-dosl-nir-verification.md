# Proposal 0012 — HO-DOSL：NIR 上的高阶可判定 OSL 投影与 `verification` 内置包重构

**语言：** [English](../../../../docs/proposal/0012-ho-dosl-nir-verification.md) · 简体中文

2026-12-19 · 原型实现与设计评审 · 面向纯 FCU 编译管线（`fcu_elab` / `fcu_verify` / `.flimg`）与 `library/verification`，承接 [资源管理](../resource-management/index.md) 与 [程序验证构想](../program-verification/design-vision.md)。

**当前范围**　本提案提出 **HO-DOSL（Higher-Order Decidable Outcome Separation Logic Projection on NIR）**，用一套统一、正交且多项式时间可判定的代数核心重构 Flurry `safe` 层（参见 [安全层级](../program-verification/safety.md)）的内存视图、能力约束、高阶回调规格与 `verification` 内置包边界，同时保持与未来 IIR `verified` 层完整 OSL（参见 [Lean OSL 形式化](../program-verification/lean-osl.md)）及分数权限（$p \mapsto\{\pi\} v$）的精确 1-to-1 嵌入。

---

## 1. 动机与待解决的结构性问题

现有 NIR `safe` 验证器已建立资源图 $G_R$（刻画所有权、`GenId`、包含关系、初始化与部分移出）与依赖图 $G_D$（刻画 `Alive`、`LayoutStable` 与按根节点的反向依赖索引）两张图模型，并陆续接入了 `carried_view`、`reach_subset`、`reach_static`、`separated`、`repeatable`、`nonescaping_args`、`ghost.mutability`、`ghost.alignment` 等规格能力（参见 [内存视图](../resource-management/memory-views.md)、[内存效果](../resource-management/memory-effects.md) 与 [可达性](../resource-management/reachability.md)）。但随着标准库与生态高阶接口（`OptionalOps`、`ErrorResultOps`、`Iterator`、`std.sync`、`std.mem`）逐步按最终 Flurry 范式展开，既有分散实现暴露出四类结构性痛点：

1. **高阶函数效果与可达性的保守污染**
   在缺乏针对回调调用的效果与视图投影语法之前，`OptionalOps.map`、`ErrorResultOps.map`、`Iterator.map` 等高阶接口无法在签名中按传入闭包 `f` 的真实契约参数化，只能手写极端保守的签名上界：

   ```flurry
   outcomes modify(carried_view(self), carried_view(f), .heap, .external)
       and connect(carried_view(self), .external)
       and system()
   ```

   这种保守上界会沿着高阶组合链一路传染：
   - 即便调用方传入完全纯的闭包 `|x: i32| x + 1`，调用点仍会被污染为具有 `.heap`、`.external` 读写与 `system()` 副作用，直接破坏 P4 运行时纯度判定（参见 [运行时纯度](../resource-management/runtime-purity.md)）；
   - 编译器无法为纯组合子启用公共子表达式消除、循环外提或无副作用死代码消除；
   - `connect(carried_view(self), .external)` 的过度近似使调用点无法区分“闭包仅读取指针”与“闭包把局部指针逃逸至外部存储”，严重削弱局部借用与可达性精度。

2. **零散特判谓词与缺失的格代数**
   原有的 `reach_subset`、`reach_static`、`separated` 与 `ghost.*` 各自维护独立的数据结构、签名收集路径与检查分支，彼此之间缺乏统一的格偏序与闭包推理规则：
   - 已知 `sub_view(a, b)` 与 `separated(b, c)`，验证器无法推导出 `separated(a, c)`；
   - 已知 `sub_view(a, b)` 与 `b.ghost.mutability == .writable`，验证器无法让 `a` 向下继承可写能力；
   - 已知 `sub_view(a, b)` 与 `sub_view(b, c)`，跨多层抽象边界的传递性依赖零散的启发式特判而非统一闭包求解；
   - 每新增一条组合需求就要在多个 pass 中补写一对一的特判分支，导致健全性审计困难且容易遗漏边界条件。

3. **函数调用形态的伪语法洞**
   早期 `carried_view(x)` 采用普通自由函数调用形态。若沿此路径继续向高阶场景扩展出 `call_outcomes(f, a1, ...)` 或 `call_view(f, a1, ...)`，会迫使规格层引入不具备常规类型检查保障的变参函数特判——例如无法由常规调用 elaboration 校验 `f` 的参数个数、参数类型、泛型约束、隐式参数或返回类型，也容易在宏展开与泛型实例化时绕过定义点类型检查。相比之下，Flurry 原生的后缀 take-view 语法（`expr'view`；参见 [视图提取](../others/view-taking.md)）可以直接附着在已经过完整常规类型检查的表达式与函数调用之上，彻底消除伪语法洞。

4. **内置包职责倒置**
   `MemoryView`、`MemoryEffect`、`AsCell`、`read`/`write`/`kill`/`move`/`connect`/`system`、`separated`、`repeatable`、`nonescaping_args` 等规格与验证原语原本散落在 `library/builtin/protocols/{memory,resources}.fl` 中，而六个内置包之一 `library/verification` 长期仅为空壳占位。这使得“核心运行时值语义协议”（`Once`/`Linear`/`Clone`/`Copy`/`Drop`）与“程序验证规格原语”混杂在同一包中，未能建立清晰的内置包职责分层与无环依赖拓扑（参见 [内置包组织](../code-organization/builtin-packages.md)）。

---

## 2. 作者确认的核心设计决策

### 2.1 统一后缀 Take-View 语法（`expr'view`）——零变参特判、零类型系统漏洞

沿用 Flurry 原生 take-view 体系（`'cell`、`'refcell`、`'old`、`'unfold`、`'fold`），新增三个规格层视图投影，取代 `carried_view(x)` 并彻底杜绝 `call_outcomes(f, ...)` / `call_view(f, ...)` 等变参函数 hack：

| 语法 | 规格类型 | 语义 |
|---|---|---|
| `x'reach` | `MemoryView` | 投影值 `x` 当前携带的外部依赖视图并集（不含 `x` 自身的存储槽位）。已证明不含外部视图的标量/纯值化简为 `empty_view()`；未知来源的不透明泛型、指针或回调保持抽象 `Reach(x)`，绝不静默当空集。 |
| `f(a1, ...)'call_outcomes` | `MemoryEffect` | 投影调用表达式 `f(a1, ...)` 的内存效果规格。内部 `f(a1, ...)` 走**完全正常的调用 elaboration 与类型检查**（参数个数、类型、泛型实例化、返回类型零漏洞）；在规格上下文中**不执行** `f`，也**不消耗**任何仿射实参。 |
| `f(a1, ...)'call_view` | `MemoryView` | 投影调用表达式 `f(a1, ...)` 返回值所携带的外部可达性视图。同样走完全正常的调用类型检查，零运行时执行、零仿射消耗。 |

#### 规范化类型与执行边界

1. **仅限规格上下文**：`'reach`、`'call_outcomes` 与 `'call_view` 仅允许出现在规格位置（`requires`、`outcomes`、返回可达性 `&(...)`、`refines { ... }`、`spec fn` 体等），不得出现在普通运行时求值表达式中。
2. **完整定义点类型检查**：对于 `f(a1, ...)'call_outcomes` 与 `f(a1, ...)'call_view`，前端对内部调用 `f(a1, ...)` 执行与运行时调用完全一致的类型检查与重载/约束求解。任何参数数目不匹配、参数类型不兼容、未满足 `where` 约束或不可调用的 `f`，都在 elaboration 阶段直接报错拒绝，不允许借规格上下文绕过类型检查。
3. **零运行时执行与零仿射消耗**：尽管内部调用走完整类型检查，但在规格上下文中它仅作为“对该调用摘要的符号投影”，绝不会在运行时求值 `f` 或实参，也不会消耗非 `Copy`（`Once`）实参的所有权。因此同一仿射变量可以在函数签名中同时出现在 `f(value)'call_outcomes`、`f(value)'call_view` 与函数体实际调用处而不会触发重复移动错误。
4. **`x'reach` 的保守不透明原则**：当 `x` 的静态类型被证明不包含任何指针、引用视图或捕获环境（例如 `i32`、`bool`、`u64` 或纯标量结构体）时，`x'reach` 可安全化简为 `empty_view()`；当 `x` 为无界类型参数 `T`、原始指针 `*T`、未知闭包 `%c fn(...)` 或含指针字段的复合类型时，必须保持抽象项 `Reach(x)`，严禁静默折叠为 `empty_view()`。

#### 容器高阶方法的类型安全写法

对于可选类型的 `map(self, f: %c fn(T) -> U)`，`self` 的静态类型为 `?T` 而回调 `f` 期望接收 `T`。如果在签名中直接书写 `f(self)'call_outcomes`，会在定义点立即因类型不匹配（期望 `T`，实际 `?T`）而被常规类型检查拒绝。因此，在 `outcomes` 与返回可达性 `&(...)` 中直接通过 `match` 绑定载荷，既保证类型 100% 严格匹配，又在 `null` 分支上获得更精确的空效果与空视图：

```flurry
-- 合法：通过 match 精确解构 ?T，f(value) 在定义点 100% 类型良好
fn map(self, f: %c fn(T) -> U)
    -> &(self match { value? => f(value)'call_view, null => empty_view() }) ?U
where
    U,
    c: Type.vars.Closure,
    outcomes self match {
        value? => f(value)'call_outcomes,
        null => empty_effect(),
    };
```

同理，错误结果类型 `!E T` 的高阶映射接口遵循完全一致的模式，在错误分支上精确归约为 `empty_effect()` 与保留错误载荷的 `e'reach`：

```flurry
-- 合法：对 !E T 的高阶 map 同样走完整类型检查并在错误分支零回调副作用
fn map_ok(self, f: %c fn(T) -> U)
    -> &(self match { value! => f(value)'call_view, error _ as e => e'reach }) !E U
where
    U,
    c: Type.vars.Closure,
    outcomes self match {
        value! => f(value)'call_outcomes,
        error _ => empty_effect(),
    };
```

下例展示了常规调用类型检查如何直接拦截规格中的伪调用错误：

```flurry
-- 拒绝：self 类型为 ?T，而 f 期望 T；内部调用 f(self) 在定义点即触发类型不匹配
fn bad_map(self, f: %c fn(T) -> U) -> ?U
where
    U,
    c: Type.vars.Closure,
    outcomes f(self)'call_outcomes;
```

### 2.2 非关键字来源根 `.immortal` 与完整来源根格

由于 `static` 是 Flurry 的语言保留关键字（`kw_static`），禁止使用 `.static` 作为来源根符号。本提案新增非关键字来源根 **`.immortal`**，表示独立于当前调用栈、贯穿程序整个生命期的存储上界。完整来源根集合（共 7 个来源根）与偏序格结构如下：

```text
                .immortal
                 /      \
          .constant    .global

独立分类根：.local   .heap   .tls   .external
```

格序与类型规则：

- `.constant ⊆ .immortal` 且 `.global ⊆ .immortal`；
- `.local`、`.heap`、`.tls`、`.external` 均**不**包含于 `.immortal`（例如 `.heap` 分配物随时可能被释放，`.tls` 随线程退出而失效，`.local` 随栈帧返回而失效，`.external` 生命期由外部宿主控制，均不能无条件视作贯穿程序生命期的永生存储）；
- 在规格上下文中，`.immortal` 与其余六个来源根一样直接具有 `MemoryView` 类型（对应 `body_ir::MemoryRootKind::Immortal`），可直接参与 `sub_view`、`separated`、`read`/`write` 与 `&(...)` 组合。

#### 完整七大来源根语义对照表

| 来源根 | `body_ir` 枚举值 | 包含于 `.immortal`？ | 典型存储来源与生命期边界 |
|---|---|---|---|
| `.constant` | `Constant` | 是（`.constant ⊆ .immortal`） | 只读常量段（字符串字面量、只读表），全局只读且永不失效 |
| `.global` | `Global` | 是（`.global ⊆ .immortal`） | 进程级 `static` 全局变量，贯穿程序生命期但可能存在可变访问 |
| `.immortal` | `Immortal` | 是（自身上界） | `.constant ∪ .global` 的统一永生存储上界，不随栈帧或线程结束而失效 |
| `.local` | `Local` | 否 | 当前函数或外层调用栈帧中的局部变量槽位，随栈帧退出终结 |
| `.heap` | `Heap` | 否 | 经由 allocator 分配的堆内存，受对应分配器与释放协议约束 |
| `.tls` | `Tls` | 否 | 线程局部存储，随所属线程退出终结，跨线程不可假定存活 |
| `.external` | `External` | 否 | FFI、设备 MMIO 或外部宿主管理的未知内存区域，保守对待 |

### 2.3 验证原语迁移至 `library/verification` 与严格无环 Sysroot DAG

按 `library/attrs`（`attrs/bindings.fl`）确立的无环分层模式，将六个内置包的 sysroot 依赖拓扑更新为严格无环链：

```text
attrs <- verification <- builtin <- meta <- build <- std
```

该分层遵循以下五项核心契约：

1. **自动 Prelude 导入与防自注入**：`verification.prelude` 已属于五个默认自动导入的内置 prelude 之一（`builtin`、`meta`、`build`、`attrs`、`verification` 的 prelude 默认导入，`std.prelude` 需显式导入；参见 [内置包组织](../code-organization/builtin-packages.md)），且编译器绝不向 `verification` 自身注入其 prelude。因此 `builtin`、`meta`、`build`、`std` 及所有用户包无需手写 `use verification.*` 即可直接使用全部内存视图、效果与契约原语。
2. **集中式原始符号绑定层**：`library/verification/bindings.fl` 作为集中绑定层，唯一合法地承载原始编译器符号 `.MemoryView'builtin`、`.MemoryEffect'builtin`、`.bool'builtin`、`.str'builtin`、`.usize'builtin` 及 `.mem_*'builtin`。其余模块及所有下游包只能通过具名绑定或公开导出使用，禁止在使用处直接写 `.symbol'builtin`。
3. **内存视图与效果核心（`library/verification/memory.fl`）**：
   - 承载 `AsCell` 目标引导适配协议及其对 `MemoryView`、`*T`、`str`、`?T`（当 `T :- AsCell`）的 `impl`；不实现 `AsCell` 的类型（如标量与拥有堆内存的 `Vec`/`String`）绝不静默退化到 `'cell`，调用方必须显式写出 `e'cell`、`e'reach` 或命名 `spec fn` 视图；
   - 承载六种原子内存效果：`read`、`write`、`kill`、`move`、`connect`、`system`；
   - 承载组合子：`modify`（定义为 `read(views) and write(views)`）、`empty_effect`、`empty_view`、`union_view` 以及常用效果快捷组合；
   - 承载两大核心关系原语：`sub_view`、`separated`；
   - 承载低层指针规格辅助：`ptr_from_addr`、`spec_ptr_cast`；
   - 承载作为纯库 `spec fn` 语法糖的 `reach_subset` 与 `reach_static`。
4. **高阶回调契约谓词（`library/verification/contracts.fl`）**：承载 `repeatable`、`nonescaping_args`、`returns_only` 及其组合谓词（如 `repeatable_scoped`）。
5. **核心值语义协议归属不变**：`Once`、`Linear`、`Clone`、`Copy`、`Drop` 仍保留在 `builtin.protocols.resources` 中，它们属于语言核心值语义、移动与析构协议，而非程序验证规格原语。

#### 内置包验证职责边界表

| 包 / 模块 | 归属职责 | 禁止混入的内容 |
|---|---|---|
| `verification.bindings` | 唯一集中绑定 `.MemoryView'builtin`、`.MemoryEffect'builtin`、`.mem_*'builtin` 等原始符号 | 业务组合子或高阶契约逻辑 |
| `verification.memory` | `AsCell`、六种原子效果、视图/效果组合子、`sub_view`/`separated`、`reach_subset`/`reach_static` | `Once`/`Clone`/`Copy`/`Drop` 等核心值语义协议 |
| `verification.contracts` | `repeatable`、`nonescaping_args`、`returns_only` 等高阶回调验证谓词 | 运行时闭包 ABI 或 PTC 类型规则 |
| `builtin.protocols.resources` | `Once`、`Linear`、`Clone`、`Copy`、`Drop` | `MemoryView` / `MemoryEffect` / `separated` 等验证规格原语 |

---

## 3. HO-DOSL 四大核心正交子系统

HO-DOSL 将 NIR `safe` 验证中原本分散的视图、能力、回调契约与两张图抽象为四个边界清晰、彼此正交的子系统：

### 核心 1：统一 `MemoryView` 格代数与多项式时间关系闭包求解器

统一所有视图表达式为单一规范代数类型 `ViewTerm`：

```text
ViewTerm ::= Empty
           | Union(ViewTerm*)
           | Cell(Place)
           | RefCell(Ptr, Range?)
           | Reach(Value)                  -- x'reach
           | Abstract(spec_fn, recv, args) -- 跨封装/trait 边界的符号视图
           | CallView(call_site)           -- f(a1, ...)'call_view
           | Root(.constant | .global | .immortal | .tls | .heap | .local | .external)
```

规范化预处理在进入求解器前完成：扁平化嵌套 `Union`、去除其中的 `Empty`、消除重复项，并将单元素 `Union(v)` 折叠为 `v`、空 `Union()` 折叠为 `Empty`。

#### `ViewTerm` 构造子与规范化行为表

| `ViewTerm` 构造子 | 来源语法 / 含义 | 规范化与求解器行为 |
|---|---|---|
| `Empty` | `empty_view()` 或纯标量 `x'reach` | 包含关系的底元（$\emptyset \subseteq v$），分离关系的吸收元（$\emptyset \perp v$） |
| `Union(ViewTerm*)` | `union_view(...)` 或多视图合并 | 扁平化、去 `Empty`、按规范序去重；包含与分离按并集律分解 |
| `Cell(Place)` | `x'cell` | 表示局部槽位或结构体字段自身存储单元，支持同根父子路径包含与互异字段分离 |
| `RefCell(Ptr, Range?)` | `p'refcell` 或 `p`（经 `AsCell`） | 表示指针指向目标（可选静态子区间），支持子区间包含与不相交区间分离 |
| `Reach(Value)` | `x'reach` | 纯标量折叠为 `Empty`；指针/泛型/回调保留符号节点并参与 `sub_view` 闭包 |
| `Abstract(spec_fn, recv, args)` | 命名 `spec fn` 抽象视图 | 跨封装或 trait 边界保持不透明，仅依据显式 `requires` 边参与推导 |
| `CallView(call_site)` | `f(a1, ...)'call_view` | HOF 定义体内保持符号投影，调用点按实参 `CallSpec.ret_view` 替换实例化 |
| `Root(...)` | `.constant` / `.global` / `.immortal` / `.tls` / `.heap` / `.local` / `.external` | 按来源根格自动注入 `.constant ⊆ .immortal` 与 `.global ⊆ .immortal` 静态边 |

在此之上，验证器仅保留**两个**关系核心原语，并由同一个多项式时间闭包求解器（`ViewRelationSolver`）统一判定：

1. **包含关系 `sub_view(a, b)`**（记作 $a \subseteq b$）：
   - **自反律**：$a \subseteq a$；
   - **传递律**：$a \subseteq b \land b \subseteq c \Rightarrow a \subseteq c$；
   - **空视图底元**：$\emptyset \subseteq v$（对任意视图 $v$ 成立）；
   - **并集律**：
     - 左侧分解：$a_1 \cup a_2 \subseteq b \iff a_1 \subseteq b \land a_2 \subseteq b$；
     - 右侧覆盖：$a \subseteq b_1 \lor a \subseteq b_2 \Rightarrow a \subseteq b_1 \cup b_2$；
   - **来源根格**：$.constant \subseteq .immortal$，$.global \subseteq .immortal$；
   - **具体基底包含**：同根下的字段路径或子区间包含于父区域，即 $R(\rho, g, \pi \cdot f) \subseteq R(\rho, g, \pi)$，以及对已知静态区间 $[b_1, e_1) \subseteq [b_2, e_2)$ 有 $\text{RefCell}(p, b_1..e_1) \subseteq \text{RefCell}(p, b_2..e_2)$；
   - **签名假设**：函数前置 `requires sub_view(u, v)` 直接作为有向边加入包含关系图。

2. **分离关系 `separated(a, b)`**（记作 $a \perp b$）：
   - **对称律**：$a \perp b \iff b \perp a$；
   - **空视图律**：$\emptyset \perp v$（空视图与任意视图均不相交）；
   - **并集分解**：$(a_1 \cup a_2) \perp b \iff a_1 \perp b \land a_2 \perp b$；
   - **向下单调律（Downward Monotonicity）**：
     $$a \subseteq a' \land b \subseteq b' \land a' \perp b' \implies a \perp b$$
   - **具体基底分离**：互异局部槽、互异静态量、直接局部槽与形参或全局根、同一结构体的互异非重叠字段（`s.left` 与 `s.right`）、同一基址下已知不相交子区间（如 `[0, mid)` 与 `[mid, len)`），以及签名假设 `requires separated(p, q)`；
   - **严格 default-deny**：对未知来源、不透明别名指针或缺乏显式证据的任意视图对，求解器**永不**静默判为分离，维持 `E7307` 的健全性契约。

#### 多项式时间可判定性保证与闭包推演步骤

单函数体与签名中出现的原子 `ViewTerm` 集合 $V$ 是有限的（大小记为 $|V|$）：
- 包含关系 $a \subseteq b$ 等价于在有限有向图 $(V, E_{\subseteq})$ 上计算传递闭包，最坏时间复杂度为 $O(|V|^3)$（实际稀疏图上接近线性）；
- 分离关系 $a \perp b$ 在求得 $E_{\subseteq}^*$ 后，按对称律与向下单调律传播不相交边，无需任何回溯、量词实例化或外部 SMT 调用，在多项式时间内必然终止且结果完全确定。

具体求解分为四个确定性步骤：

1. **项收集与规范化**：从函数前置 `requires`、被调函数签名保证与函数体访问点收集全部 `ViewTerm` 并完成 `Union` 扁平化与去重；
2. **基边注入**：注入来源根格边（`.constant ⊆ .immortal`、`.global ⊆ .immortal`）、具体基底父子路径/子区间边、具体基底不相交边以及签名中声明的 `sub_view` / `separated` 假设边；
3. **包含传递闭包**：在有向图 $(V, E_{\subseteq})$ 上闭合传递性，得到全部可证的 $u \subseteq v$；
4. **分离向下单调查询**：判定目标 $a \perp b$ 时，将并集分解为原子对，若存在任意祖先对 $(a', b')$ 满足 $a \subseteq a'$、$b \subseteq b'$ 且 $(a', b') \in E_{\perp}$ 则判定成立，否则严格按 default-deny 拒绝并报告 `E7307`。

#### 消灭编译器硬编码特判

借助统一的 `sub_view`、`x'reach` 与 `.immortal`，原先由编译器硬编码特判的 `reach_subset` 与 `reach_static` 在 `library/verification/memory.fl` 中直接退化为两行纯库 `spec fn` 语法糖：

```flurry
pub spec fn reach_subset(value: T, bound: U) -> bool where T, U {
    sub_view(value'reach, bound'reach)
}

pub spec fn reach_static(value: T) -> bool where T {
    sub_view(value'reach, .immortal)
}
```

签名收集与调用点证明统一归约到 `sub_view`（包括 `SignatureGuarantee::SubView` 与 `SubViewRoot` 关系求解），不再将 `reach_subset` / `reach_static` 视作孤立硬编码特殊机制。

#### Default-Deny 健全性反例

```flurry
-- 拒绝（E7307）：p 与 q 均为不透明指针形参，未声明 requires separated(p, q)，
-- ViewRelationSolver 遵循 default-deny，不能假定二者互不别名
pub fn require_disjoint(p: *i32, q: *i32) -> i32
where
    requires separated(p, q),
    outcomes read(p, q),
{
    p.* + q.*
}

pub fn call_without_proof(a: *i32, b: *i32) -> i32
where
    outcomes read(a, b),
{
    require_disjoint(a, b)
}
```

---

### 核心 2：离散能力格 `CapFact`（无分数算术，保顺序可变别名）

将原有的 `ghost.mutability` 与 `ghost.alignment` 统一纳入单一能力事实表示 `CapFact(ViewTerm, CapKind)`，由 `CapStore` 配合 `ViewRelationSolver` 统一查询与推导：

```text
CapKind ::= ReadOnly
          | Writable        -- 格序：Writable ⊑ ReadOnly（可写蕴含可读）
          | Align(N)        -- N 为正 2 的幂；格序：Align(M) ⊑ Align(N) 当且仅当 M >= N
```

#### 能力格序与继承规则表

| 能力种类 | 格内蕴涵（更强 $\sqsubseteq$ 更弱） | 沿 `sub_view(v, v_sup)` 向下继承？ | 理由与工程边界 |
|---|---|---|---|
| `ReadOnly` | `Writable ⊑ ReadOnly` | **是** | 若父区域可读，则其任意子区域必可读 |
| `Writable` | 最强访问权限 | **是** | 若父区域可写，则其任意子区域必可写（例：已知 `sub_view(p, buf)` 且 `buf.ghost.mutability == .writable`，即可通过 `p` 安全写入或满足要求 `p.ghost.mutability == .writable` 的子调用） |
| `Align(N)` | `Align(M) ⊑ Align(N)` 当且仅当 $M \ge N$（同为 2 的幂） | **否** | `Align(N)` 约束的是指针的**起始地址**（$\text{addr}(p) \bmod N = 0$）。子区域的起点可能相对父区域偏移 1 字节，因此仅凭包含关系 `sub_view(v, v_sup)` 不能继承对齐属性；子指针必须有独立的对齐证明（如字段偏移或显式 `requires`） |

#### 为何刻意不引入有理分数权限 π ∈ (0, 1]

Flurry 的普通指针 `*T` 在单线程顺序语义下合法支持**顺序可变别名**，例如：

```flurry
-- 合法：Flurry safe 层允许顺序可变别名，无需拆分与回收分数权限
pub fn sequential_alias_write() -> i32 {
    var x: i32 = 0i32;
    let a = x.ref;
    let b = x.ref;
    a.* = 1i32;
    b.* = 2i32;
    x
}
```

若在 NIR `safe` 层强行引入有理分数权限 $\pi \in (0, 1]$（要求独占 $\pi = 1$ 才可写），会直接破坏 Flurry 已确立的顺序可变别名模型，并把线性规划/算术求解带入常规编译关键路径。分数权限归属未来 IIR `verified` 层 OSL 的并行数据竞争与帧隔离推理，在 NIR `safe` 层仅保留离散 `ReadOnly` / `Writable` / `Align(N)` 即可兼顾健全性与可判定性。

---

### 核心 3：高阶 `CallSpec` 与 `'call_outcomes` / `'call_view` 多态

为每个可调用实体（具体闭包、具名函数、不透明回调形参、带 `refines { ... }` 约束的回调类型或结构体字段）构造统一的纯验证期摘要 `CallSpec`（**零运行时 ABI 影响、零 PTC 侵入**）：

```text
CallMode ::= Once | Repeatable

CallSpec ::= {
    mode:             CallMode,
    nonescaping_args: bool,
    returns_only:     bool,
    req:              CapFact* ∧ ViewRel*,
    outcomes:         EffectExpr,   -- 读写/终结/连接/系统，可引用参数槽与捕获视图
    ret_view:         ViewTerm,     -- 返回值携带的外部依赖（可引用参数槽与捕获视图）
}
```

`CallSpec` 支撑高阶函数验证的三个完整环节：

#### 1. HOF 定义体检查

验证 `OptionalOps.map` 或用户自定义高阶函数时：
- 函数体对回调形参 `f` 的实际调用 `f(arg)` 直接由签名中声明的 `f(arg)'call_outcomes` 覆盖；
- 返回值中来自 `f(arg)` 返回结果的外部依赖由签名中的 `f(arg)'call_view` 覆盖；
- **严格投影边界**：投影**仅**覆盖对应回调与匹配实参的那次调用。包装函数自身执行的任何额外内存读取、写入、终结（`kill`）、依赖连接（`connect`）或系统调用（`system()`），仍然必须在包装函数的 `outcomes` 中独立声明，绝不能借 `f(arg)'call_outcomes` 隐瞒包装函数自身的副作用。

#### 2. HOF 调用点多态实例化

当调用方调用 `opt.map(cb)` 或 `apply(cb, x)` 时，验证器提取实参 `cb` 的真实 `CallSpec`，将签名中的 `f(arg)'call_outcomes` 与 `f(arg)'call_view` 按实参视图替换并实例化：

| 传入实参 `cb` 的形态 | 实例化后的 `outcomes` | 实例化后的 `ret_view` | 验证效果 |
|---|---|---|---|
| 纯闭包 `\|x: i32\| x + 1` | `empty_effect()` | `empty_view()` | 保持 P4 纯度，零 `.external`/`system()` 污染，可直接用于 `pure fn` |
| 读取/透传闭包 `\|p: *i32\| p.*` 或 `\|p: *i32\| p` | `read(p)` 或 `empty_effect()` | `empty_view()` 或 `&p` | 精确传播读取效果与返回指针依赖，不夸大副作用 |
| 捕获外部指针/修改/终结/逃逸的闭包 | 捕获视图与实参视图上的真实 `read`/`write`/`kill`/`connect` | 精确依赖并集 | 违背调用者 `outcomes` 上界或导致局部指针逃逸时健全拒绝 |
| 不透明未知回调（无更强 `CallSpec`） | 保守回退到安全上界 | 保守回退到安全上界 | 绝不静默放行未经证明的副作用或逃逸 |

调用点多态替换按四步完成：
1. **提取回调摘要**：查找实参 `cb` 的 `CallSpec`（来自局部闭包的 body 摘要、具名函数的 `DeclSigData::result_guarantees`，或回调形参上的 `refines` 契约）；
2. **形参槽替换**：将 `cb` 的 `CallSpec.outcomes` 与 `CallSpec.ret_view` 中的第 $i$ 个参数占位符替换为对应调用投影 `f(a1, ...)` 中的实参视图（在 `match` 分支中即替换为解构载荷 `value` 的 `'reach` 视图）；
3. **捕获视图保留**：将 `cb` 闭包环境捕获到的外部视图（如被捕获指针 `sink`）原样并入替换后的效果与返回视图，确保环境修改与跨环境 `connect` 不丢失；
4. **分支合并与校验**：将各 `match` 分支的实例化结果按控制流路径并入调用方当前资源图 $G_R$、依赖图 $G_D$ 与 `outcomes` 上界校验。

#### 3. 统一子契约检验 `actual_spec ⊑ required_spec`

高阶回调能力谓词与精化类型约束全部统一归约到单一偏序检验 `actual_spec ⊑ required_spec`（即“实际传入的回调至少和需求一样强、副作用至少和需求一样小”）：

- **调用次数模式（`mode`）**：`Repeatable ⊑ Once`（可重复调用的回调可以安全传入仅需调用一次的位置，反之拒绝）；
  - `repeatable(f)` 即要求 `actual_spec.mode == Repeatable`（每次正常或错误返回后均保持可再次调用状态，不消耗其环境中的 `Once` 资源）。
- **参数非逃逸与仅返回契约（`nonescaping_args` / `returns_only`）**：
  - `nonescaping_args(f)` 要求 `actual_spec.nonescaping_args == true`：回调的 `outcomes` 不得将任何形参的 `'reach` `connect` 到外部存储或捕获环境，且 `ret_view` 不得包含被约束形参的 `'reach`（同时也不得经错误结果逃逸）；
  - `returns_only(f)` 要求 `actual_spec.returns_only == true`：回调允许将实参依赖通过**已声明的正常结果或错误结果**返回给调用方，但严禁保留在闭包捕获环境或任何外部存储中；
  - 蕴含关系：`nonescaping_args(f)` 严格强于并蕴含 `returns_only(f)`（即 `nonescaping_args == true` 自动满足 `returns_only == true`）。
- **前置前提与效果/视图单调性**：
  - 前置条件逆变：`required_spec.req ⊢ actual_spec.req`（实参不能比形参契约要求更多前置能力或分离前提）；
  - 内存效果协变：`actual_spec.outcomes ⊆ required_spec.outcomes`；
  - 返回视图协变：`sub_view(actual_spec.ret_view, required_spec.ret_view)`。
- **精化回调统一核验**：带有 `refines { repeatable(itself) and nonescaping_args(itself) } (%c fn(...))` 的回调参数与结构体字段，在赋值、构造与调用边界均通过同一条 `actual_spec ⊑ required_spec` 核验逻辑处理。

#### 回调逃逸谓词对比表

| 契约谓词 | 允许存入闭包环境 / 外部全局？ | 允许通过正常返回值传出？ | 允许通过错误返回值传出？ | 典型适用场景 |
|---|---|---|---|---|
| 无约束回调 | 按 `outcomes` 声明允许 | 按 `&(...)` 声明允许 | 按错误依赖允许 | 通用任务调度、事件注册 |
| `returns_only(f)` | **禁止** | **允许**（需在返回视图中声明） | **允许**（需在错误路径中声明） | `map`、转换器、查找返回子视图 |
| `nonescaping_args(f)` | **禁止** | **禁止** | **禁止** | 作用域回调、`for_each`、锁内访问闭包 |

---

### 核心 4：保留两张图 G_R / G_D 与 NIR → IIR OSL 精确嵌入

HO-DOSL 不替换现有资源图 $G_R$（负责 `owns`、`GenId`、`contains`、初始化状态与字段级部分移出）与依赖图 $G_D$（负责 `Alive`、`LayoutStable`、按根节点的反向依赖索引与析构前失效检查），而是在两张图之上建立代数化的视图、能力与高阶接口层：

- $G_R$ 与 $G_D$ 继续负责**路径敏感的资源生命周期演化**（何时移动、何时重新初始化、何时 `kill` 使依赖指针失效、在每条退出路径上以何种逆序插入 Drop）；
- HO-DOSL 负责**结构化视图包含/分离推理、离散能力继承以及高阶回调摘要的跨函数组合**。

同时，HO-DOSL 的每一条代数构造都设计为未来 IIR `verified` 层 OSL + 分数权限逻辑的无损 1-to-1 嵌入，保证在 NIR `safe` 层被验证器放行的程序可以直接平移为合法的 OSL 证明框架，无需重写规格语义：

| NIR `safe`（HO-DOSL） | IIR `verified`（OSL + 分数权限） |
|---|---|
| `Cell(place)` / `RefCell(p)` | 指向断言 $p \mapsto\{\pi\} v$ |
| `RefCell(p, b..e)` | 迭代分离合取 $\bigast_{i \in [b, e)} (p + i \mapsto\{\pi\} v_i)$ |
| `Reach(x)`（`x'reach`） | 值 $x$ 所依赖外部堆片段的抽象足迹谓词 $\text{Reach}(x)$ |
| `Abstract(spec_fn, recv, args)` | 封装抽象分离谓词（模块内用 `'unfold`/`'fold` 展开，跨边界靠 `lemma`） |
| `Root(.immortal)`（`.constant`/`.global`） | 持久只读/全局共享堆区 $\mathcal{H}_{\text{immortal}}$ |
| `sub_view(a, b)` | 足迹包含蕴涵 $\text{Foot}(a) \subseteq \text{Foot}(b)$ |
| `separated(a, b)` | 分离合取 $P(a) * Q(b)$，启用 OSL Frame Rule |
| `CapFact(v, ReadOnly)` | 分数只读权限 $\exists \pi \in (0, 1].\; v \mapsto\{\pi\} \_$ |
| `CapFact(v, Writable)` | 独占写权限 $v \mapsto\{1\} \_$ |
| `CapFact(v, Align(N))` | 纯算术前提 $\text{addr}(v) \bmod N = 0$ |
| `CallSpec` + `'call_outcomes` / `'call_view` | 高阶 OSL 规范三元组 $\langle P_{\text{req}} \rangle\; f(\bar{a})\; \langle \Phi_{\text{outcomes},\,\text{ret\_view}} \rangle$ |
| `outcomes case c => E1, else => E2` | OSL 多分支 outcome 断言 $\Phi_1 \oplus_o \Phi_2$ |

#### 嵌入健全性性质

该 1-to-1 映射保持两条关键性质：
1. **格序保真**：HO-DOSL 中的任意包含推导 $a \subseteq b$ 与分离推导 $a \perp b$，在映射后分别对应 OSL 堆足迹包含与分离合取 $*$，向下单调律直接对应分离逻辑中足迹缩小保持不相交的定理；
2. **渐进增强平滑性**：将函数从 `safe` 提升至 `verified` 时，既有 `'reach`、`'call_outcomes`、`'call_view`、`sub_view`、`separated` 与 `repeatable` / `nonescaping_args` 签名无需推翻重写，只需按需补充更强的数值不变式、`lemma` 或并发分数权限。

---

## 4. 统一 IR 与 `.flimg` 序列化架构

HO-DOSL 贯穿从词法/语法前端、HIR、Body IR、FCU 签名保证编码、`.flimg` 跨包镜像到 `fcu_verify` 验证求解器的全链路，不引入额外运行时元数据或堆分配指针：

| 编译层 | 新增 / 统一表示 |
|---|---|
| `parse` / `ast` / `fmt` | 复用通用 `NodeKind::TakeView`（`expr'id`）与 `Symbol` 字面量 `.immortal`；补充解析与格式化往返测试，零新关键字 |
| `hir` & `OwnedFileHir` | 新增 `TakeReach(expr)`、`TakeCallOutcomes(call)`、`TakeCallView(call)`，同步序列化编解码并递增 `FLIMG_COMPILER_ABI_HASH` |
| `body_ir` | 新增 `MemoryRootKind::Immortal = 6`；扩展 `MemSpecUnaryOp::{ReachView, CallOutcomes, CallView}`；新增 `RawOp::MEM_SUB_VIEW`（`ExprView::MemSubView(a, b)`） |
| `fcu::SignatureGuarantee` | 新增高阶与格关系编码：`SubView`、`SubViewRoot`、`NonescapingArgs`、`CallOutcomesParam`、`CallViewParam` 等，零额外堆指针，直接编码入 `DeclSigData::result_guarantees` 与 `.flimg` |
| `fcu_verify::ho_dosl` | 独立模块承载 `ViewTerm`、`ViewRelationSolver`、`CapFact`/`CapStore`、`CallSpec` 与子契约检验 `sub_contract` |

#### 全链路编译数据流示意

```text
Source (.fl)
  ├─ expr'reach / f(...)'call_outcomes / f(...)'call_view / .immortal
  ▼
parse / ast / fmt      (复用 NodeKind::TakeView，零新关键字)
  ▼
hir / OwnedFileHir     (TakeReach / TakeCallOutcomes / TakeCallView)
  ▼
body_ir                (MemoryRootKind::Immortal, MemSpecUnaryOp, RawOp::MEM_SUB_VIEW)
  ▼
fcu::SignatureGuarantee ──▶ .flimg (FLIM v1 零拷贝 mmap，递增 FLIMG_COMPILER_ABI_HASH)
  │                          (SubView / SubViewRoot / NonescapingArgs /
  │                           CallOutcomesParam / CallViewParam)
  ▼
fcu_verify::ho_dosl    (ViewRelationSolver + CapStore + CallSpec + sub_contract)
  └─ 协同 G_R / G_D 输出 96B Pod FnVerificationSummary 与 E7xxx 诊断
```

#### 跨包传播与零拷贝镜像不变量

1. **零堆指针 Pod 编码**：`fcu::SignatureGuarantee` 中的 `SubView`、`SubViewRoot`、`NonescapingArgs`、`CallOutcomesParam`、`CallViewParam` 均使用紧凑索引与固定布局字段编码入 `DeclSigData::result_guarantees`，随 `.flimg`（FLIM v1）按零拷贝 `mmap` 方式直接跨包复用。
2. **ABI 哈希联动失效**：每当 `OwnedFileHir`、`body_ir` 操作码或 `SignatureGuarantee` 变体布局更新时，必须同步递增 `FLIMG_COMPILER_ABI_HASH`，确保旧缓存镜像自动失效而非发生静默反序列化错位。
3. **跨包高阶实例化闭环**：当上游库包（例如 `builtin` 中的 `OptionalOps` 或 `std` 中的容器迭代器）编译生成 `.flimg` 后，下游用户包无需重新解析上游函数体，仅从 `DeclSigData::result_guarantees` 即可还原完整的 `CallOutcomesParam` / `CallViewParam` 投影关系，并在本地调用点对用户闭包执行精确多态实例化。

---

## 5. 重构前后对比示例

### 5.1 `OptionalOps.map`：从保守 `.external`/`system()` 污染到精确高阶多态

**重构前**：
```flurry
fn map(self, f: %c fn(T) -> U) -> &(carried_view(self), carried_view(f)) ?U
where
    U, c: Type.vars.Closure,
    outcomes
        modify(carried_view(self), carried_view(f), .heap, .external)
            and connect(carried_view(self), .external)
            and system();
```

**重构后（HO-DOSL）**：
```flurry
fn map(self, f: %c fn(T) -> U)
    -> &(self match { value? => f(value)'call_view, null => empty_view() }) ?U
where
    U, c: Type.vars.Closure,
    outcomes self match {
        value? => f(value)'call_outcomes,
        null => empty_effect(),
    };
```

四个代表性调用点在 HO-DOSL 下的精确实例化行为：

- `let y = opt.map(|x: i32| x + 1);`
  实例化为 `outcomes = empty_effect()` 与 `ret_view = empty_view()`，保持 P4 纯度，可直接用于 `pure fn`；
- `let y = opt.map(|p: *i32| p.*);`
  实例化为 `outcomes = read(opt'reach)` 与 `ret_view = empty_view()`，仅记录对被包装指针目标的读取，不产生多余依赖；
- `let y = opt.map(|p: *i32| p);`
  实例化为 `outcomes = empty_effect()` 与 `ret_view = &opt'reach`；若 `opt` 指向当前函数栈帧中的局部变量，试图把 `y` 返回到栈帧之外仍会被验证器健全拒绝；
- `let y = opt.map(|p: *i32| do { global_slot.* = p; 0i32 });`
  实例化为 `outcomes = write(global_slot) and connect(p, global_slot)`，局部变量指针经由全局槽逃逸被健全拒绝。

### 5.2 统一格关系单调性与能力继承

```flurry
pub fn write_sub_and_disjoint(a: *i32, b: *i32, c: *i32) -> i32
where
    requires sub_view(a, b)
        and separated(b, c)
        and b.ghost.mutability == .writable,
    outcomes write(a) and read(c),
{
    -- 1. 由 sub_view(a, b) + b.ghost.mutability == .writable 向下继承得到 a 可写
    -- 2. 由 sub_view(a, b) + separated(b, c) 向下单调得到 separated(a, c)
    a.* = 42i32;
    c.*
}
```

如果在此之后把 `a` 与 `c` 继续传入要求 `requires separated(a, c)` 与 `a.ghost.mutability == .writable` 的下游辅助函数，无需任何重复标注或手动证明，`ViewRelationSolver` 与 `CapStore` 自动完成闭包推导。

### 5.3 `reach_subset` / `reach_static` 作为纯库 `spec fn` 语法糖

```flurry
-- 位于 library/verification/memory.fl，无需编译器内置原语：
pub spec fn reach_subset(value: T, bound: U) -> bool where T, U {
    sub_view(value'reach, bound'reach)
}

pub spec fn reach_static(value: T) -> bool where T {
    sub_view(value'reach, .immortal)
}
```

在用户代码或标准库中（如向全局只读缓存注册只含永生依赖的句柄），`requires reach_static(handle)` 自动展开并归约至 `sub_view(handle'reach, .immortal)`，使得指向 `.constant` 与 `.global` 的值自然通过检查，而携带 `.local`、`.heap` 或 `.tls` 依赖的值被健全拒绝。

### 5.4 精化回调与 `nonescaping_args` / `returns_only` 边界示例

以下示例展示了 `CallSpec` 子契约核验 `actual_spec ⊑ required_spec` 如何区分作用域回调与允许返回视图的转换回调：

```flurry
-- 要求回调可重复调用且绝不让指针实参以任何方式逃逸
pub fn visit_twice(
    p: *i32,
    f: refines { repeatable(itself) and nonescaping_args(itself) } (%c fn(*i32) -> i32),
) -> i32
where
    c: Type.vars.Closure,
    outcomes f(p)'call_outcomes,
{
    let first = f(p);
    let second = f(p);
    first + second
}

-- 合法调用：纯读取闭包满足 repeatable 且 nonescaping_args
pub fn valid_visit() -> i32 {
    var x: i32 = 10i32;
    visit_twice(x.ref, |q: *i32| q.* + 1i32)
}

-- 拒绝：闭包通过捕获的可变指针槽将参数 q 存入外部，违反 nonescaping_args(itself)
pub fn invalid_escaping_visit(sink: **i32) -> i32
where
    requires sink.ghost.mutability == .writable,
    outcomes write(sink) and connect(.local, sink),
{
    var x: i32 = 10i32;
    visit_twice(x.ref, |q: *i32| do {
        sink.* = q;
        0i32
    })
}
```

### 5.5 包装函数自身副作用与 `Align(N)` 不继承反例

以下两个反例明确划定 HO-DOSL 的健全性边界，防止过度推导：

```flurry
-- 拒绝：f(x)'call_outcomes 仅覆盖对 f(x) 的调用，不能覆盖包装函数自身对 counter 的写入
pub fn wrapper_missing_own_write(counter: *u32, x: i32, f: %c fn(i32) -> i32) -> i32
where
    c: Type.vars.Closure,
    requires counter.ghost.mutability == .writable,
    outcomes f(x)'call_outcomes,
{
    counter.* = counter.* + 1u32; -- 错误：未声明 read(counter) / write(counter)
    f(x)
}

-- 拒绝：Align(8) 约束起始地址，不沿 sub_view(sub_ptr, base) 向下继承
pub fn require_align8(p: *u8) -> u8
where
    requires p.ghost.alignment == 8usize,
    outcomes read(p),
{
    p.*
}

pub fn invalid_sub_align(sub_ptr: *u8, base: *u8) -> u8
where
    requires sub_view(sub_ptr, base) and base.ghost.alignment == 8usize,
    outcomes read(sub_ptr),
{
    -- 错误：sub_ptr 可能相对 base 偏移 1 字节，不能由 base 的 Align(8) 推导出 sub_ptr 的 Align(8)
    require_align8(sub_ptr)
}
```

---

## 6. 边界与演进说明

### 6.1 三层职责清晰边界

| 层次 | 负责内容 | 明确不负责的内容 |
|---|---|---|
| **PTC 类型系统** | 类型检查、泛型/范式归一化、错误行与效应行、`where`/`requires` trait 约束、布局与 FL3 符号修饰 | `ViewTerm` 闭包求解、`CapFact` 推导、`CallSpec` 子契约检验 |
| **NIR `safe`（HO-DOSL + $G_R / G_D$）** | 确定性多项式时间可判定的所有权/初始化/部分移出/Drop、视图包含与分离闭包、离散能力格（`ReadOnly`/`Writable`/`Align(N)`）、高阶 `CallSpec` 实例化与子契约检验 | 有理分数权限算术、非 direct-passing 跨续体内存证明、任意一阶算术量词 SMT 求解 |
| **IIR `verified`（OSL + SMT + `assumes`）** | 完整分数权限 $p \mapsto\{\pi\} v$、并发共享与帧隔离、复杂数值/索引不变量、跨抽象边界 `lemma` 与渐进 `assumes` 验证 | 破坏 NIR `safe` 的顺序可变别名模型或强迫常规代码引入 SMT |

### 6.2 演进与对齐约束

- **类型系统与 ABI 零变更**：HO-DOSL 全部运行在程序验证层，不改变 PTC 类型判定、值表示与内存布局、FL3 符号修饰（参见 [Proposal 0009](0009-symbol-mangling.md)）或 LLVM 代码生成 ABI；
- **非 direct-passing 代数效应与复杂算术量词**：涉及多提示定界续体（multi-prompt delimited continuations）跨挂起/重入的复杂堆状态演化、任意非线性索引关系以及高阶一阶逻辑量词，仍归属未来 IIR `verified` OSL + SMT 求解器及 `assumes` 渐进验证边界（参见 [合约与验证](../resource-management/contracts-and-verification.md) 与 [程序验证构想](../program-verification/design-vision.md)）；
- **自举编译器 `compiler-neo` 对齐**：同步更新 sysroot DAG（`attrs <- verification <- builtin <- meta <- build <- std`）、后缀 take-view（`'reach` / `'call_outcomes` / `'call_view`）、来源根 `.immortal` 与验证模块数据结构，持续向 Stage-0 `fcu_verify::ho_dosl` 语义对齐。
