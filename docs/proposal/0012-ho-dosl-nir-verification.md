# Proposal 0012 — HO-DOSL：NIR 上的高阶可判定 OSL 投影与 `verification` 内置包重构

2026-12-19 · 原型实现与设计评审 · 面向纯 FCU 编译管线（`fcu_elab` / `fcu_verify` / `.flimg`）与 `library/verification`，承接 [资源管理](../resource-management/index.md) 与 [程序验证构想](../program-verification/design-vision.md)。

**当前范围**　本提案提出 **HO-DOSL（Higher-Order Decidable Outcome Separation Logic Projection on NIR）**，用一套统一、正交且多项式时间可判定的代数核心重构 Flurry `safe` 层的内存视图、能力约束、高阶回调规格与 `verification` 内置包边界，同时保持与未来 IIR `verified` 层完整 OSL + 分数权限（$p \mapsto\{\pi\} v$）的精确 1-to-1 嵌入。

---

## 1. 动机与待解决的结构性问题

现有 NIR `safe` 验证器已建立资源图 $G_R$ 与依赖图 $G_D$ 两张图模型，并陆续接入了 `carried_view`、`reach_subset`、`reach_static`、`separated`、`repeatable`、`nonescaping_args`、`ghost.mutability`、`ghost.alignment` 等规格能力。但随着标准库与生态高阶接口（`OptionalOps`、`ErrorResultOps`、`Iterator`、`std.sync`、`std.mem`）逐步按最终 Flurry 范式展开，暴露出四类结构性痛点：

1. **高阶函数效果与可达性的保守污染**：在缺乏回调效果/视图投影语法时，`OptionalOps.map`、`ErrorResultOps.map` 等高阶接口只能手写极端保守的签名上界：
   ```flurry
   outcomes modify(carried_view(self), carried_view(f), .heap, .external)
       and connect(carried_view(self), .external)
       and system()
   ```
   导致即便传入完全纯的闭包 `|x| x + 1`，调用点也会被污染为 `.heap`/`.external`/`system()`，破坏 P4 纯度、消除优化与局部借用精度。
2. **零散特判谓词与缺失的格代数**：`reach_subset`、`reach_static`、`separated` 与 `ghost.*` 各自维护独立的数据结构和检查分支，彼此无法互通推理——例如已知 `sub_view(a, b)` 与 `separated(b, c)` 不能推导出 `separated(a, c)`；已知 `sub_view(a, b)` 与 `b.ghost.mutability == .writable` 也无法向下继承能力。
3. **函数调用形态的伪语法洞**：`carried_view(x)` 等自由函数形态在高阶场景下若继续扩展为 `call_outcomes(f, a1, ...)`，会迫使规格层引入不具备普通类型检查保障的变参特判；而原生后缀 take-view（`expr'view`）可以直接附着在正常类型检查的表达式与调用之上。
4. **内置包职责倒置**：`MemoryView`、`MemoryEffect`、`AsCell`、`read`/`write`/`kill`/`move`/`connect`/`system`、`separated`、`repeatable`、`nonescaping_args` 等规格与验证原语原本散落在 `library/builtin/protocols/{memory,resources}.fl`，而 `library/verification` 仅为空壳占位，未能建立清晰的包层级归属。

---

## 2. 作者确认的核心设计决策

### 2.1 统一后缀 Take-View 语法（`expr'view`）——零变参特判、零类型系统漏洞

沿用 Flurry 原生 take-view 体系（`'cell`、`'refcell`、`'old`、`'unfold`、`'fold`），新增三个规格层视图投影，取代 `carried_view(x)` 并彻底杜绝 `call_outcomes(f, ...)` / `call_view(f, ...)` 等变参函数 hack：

| 语法 | 规格类型 | 语义 |
|---|---|---|
| `x'reach` | `MemoryView` | 投影值 `x` 当前携带的外部依赖视图并集（不含 `x` 自身的存储槽位）。已证明不含视图的标量/纯值化简为 `empty_view()`；未知来源的不透明泛型、指针或回调保持抽象 `Reach(x)`，绝不静默当空集。 |
| `f(a1, ...)'call_outcomes` | `MemoryEffect` | 投影调用表达式 `f(a1, ...)` 的内存效果规格。内部 `f(a1, ...)` 走**完全正常的调用 elaboration 与类型检查**（参数个数、类型、泛型实例化、返回类型零漏洞）；在规格上下文中**不执行** `f`，也**不消耗**任何仿射实参。 |
| `f(a1, ...)'call_view` | `MemoryView` | 投影调用表达式 `f(a1, ...)` 返回值所携带的外部可达性视图。同样走完全正常的调用类型检查，零运行时执行、零仿射消耗。 |

**容器高阶方法的类型安全写法**：对于 `OptionalOps<T>.map(self, f: %c fn(T) -> U)`，`self` 的类型为 `?T` 而 `f` 期望 `T`，因此在 `outcomes` 与返回可达性 `&(...)` 中直接通过 `match` 绑定载荷，类型 100% 严格匹配且在 `null` 分支上获得更精确的空效果/空视图：

```flurry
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

### 2.2 非关键字来源根 `.immortal` 与完整来源根格

由于 `static` 是语言保留关键字（`kw_static`），禁止使用 `.static`。新增非关键字来源根 **`.immortal`** 表示独立于当前调用栈、贯穿程序生命期的存储上界。完整来源根集合与格序如下：

```text
                .immortal
                 /      \
          .constant    .global

独立分类根：.local   .heap   .tls   .external
```

- `.constant ⊆ .immortal` 且 `.global ⊆ .immortal`；
- `.local`、`.heap`、`.tls`、`.external` 均**不**包含于 `.immortal`；
- 在规格上下文中，`.immortal` 与其余六个来源根一样直接具有 `MemoryView` 类型（对应 `body_ir::MemoryRootKind::Immortal`）。

### 2.3 验证原语迁移至 `library/verification` 与严格无环 Sysroot DAG

按 `library/attrs`（`attrs/bindings.fl`）确立的无环分层模式，将 sysroot 依赖拓扑更新为：

```text
attrs <- verification <- builtin <- meta <- build <- std
```

- `verification.prelude` 已属于五个默认自动导入的内置 prelude 之一（绝不向 `verification` 自身注入），因此 `builtin`、`meta`、`build`、`std` 与所有用户包无需手写导入即可直接使用全部内存视图、效果与契约原语；
- `library/verification/bindings.fl` 作为集中绑定层，唯一合法地承载原始编译器符号 `.MemoryView'builtin`、`.MemoryEffect'builtin`、`.bool'builtin`、`.str'builtin`、`.usize'builtin` 及 `.mem_*'builtin`（严格遵守 `AGENTS.md` §5）；
- `library/verification/memory.fl` 承载 `AsCell`（含 `MemoryView`、`*T`、`str`、`?T` 的 `impl`）、六种原子效果 `read`/`write`/`kill`/`move`/`connect`/`system`、组合子 `modify`/`empty_effect`/`empty_view`/`union_view`、两大核心关系原语 `sub_view`/`separated`、低层指针规格辅助 `ptr_from_addr`/`spec_ptr_cast`，以及作为纯库 `spec fn` 语法糖的 `reach_subset` 与 `reach_static`；
- `library/verification/contracts.fl` 承载回调契约谓词 `repeatable` 与 `nonescaping_args`；
- `Once`、`Linear`、`Clone`、`Copy`、`Drop` 仍保留在 `builtin.protocols.resources`（属于核心值语义与清理协议，而非程序验证规格）。

---

## 3. HO-DOSL 四大核心正交子系统

### 核心 1：统一 `MemoryView` 格代数与多项式时间关系闭包求解器

统一所有视图项为单一规范代数类型 `ViewTerm`：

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

验证器仅保留**两个**关系核心原语，并由同一个多项式时间闭包求解器（`ViewRelationSolver`）统一判定：

1. **包含关系 `sub_view(a, b)`**（$a \subseteq b$）：
   - 自反律：$a \subseteq a$；
   - 传递律：$a \subseteq b \land b \subseteq c \Rightarrow a \subseteq c$；
   - 空视图底元：$\emptyset \subseteq v$；
   - 并集律：$a_1 \cup a_2 \subseteq b \iff a_1 \subseteq b \land a_2 \subseteq b$；$a \subseteq b_1 \lor a \subseteq b_2 \Rightarrow a \subseteq b_1 \cup b_2$；
   - 来源根格：$.constant \subseteq .immortal$，$.global \subseteq .immortal$；
   - 具体基底：同根下的字段路径或子区间包含于父区域（$R(\rho, g, \pi \cdot f) \subseteq R(\rho, g, \pi)$）。
2. **分离关系 `separated(a, b)`**（$a \perp b$）：
   - 对称律：$a \perp b \iff b \perp a$；
   - 空视图律：$\emptyset \perp v$；
   - **向下单调律（Downward Monotonicity）**：
     $$a \subseteq a' \land b \subseteq b' \land a' \perp b' \implies a \perp b$$
   - 具体基底分离：互异局部槽、互异静态量、直接局部槽与形参/全局根、同一结构体的互异非重叠字段、已知不相交区间，以及签名假设 `requires separated(p, q)`。
   - 严格 default-deny：未知来源或无证据视图永不静默判为分离（保留 `E7307` 健全性契约）。

**消灭编译器硬编码特判**：`reach_subset` 与 `reach_static` 在 `library/verification/memory.fl` 中直接定义为纯库 `spec fn` 语法糖：

```flurry
pub spec fn reach_subset(value: T, bound: U) -> bool where T, U {
    sub_view(value'reach, bound'reach)
}

pub spec fn reach_static(value: T) -> bool where T {
    sub_view(value'reach, .immortal)
}
```

签名收集与调用点证明统一归约到 `sub_view`（包括 `SubView` 关系求解），不再将 `reach_subset`/`reach_static` 当作孤立硬编码特殊机制。

---

### 核心 2：离散能力格 `CapFact`（无分数算术，保顺序可变别名）

将原有的 `ghost.mutability` 与 `ghost.alignment` 统一纳入单一能力事实表示 `CapFact(ViewTerm, CapKind)`：

```text
CapKind ::= ReadOnly
          | Writable        -- 格序：Writable ⊑ ReadOnly（可写蕴含可读）
          | Align(N)        -- N 为正 2 的幂；格序：Align(M) ⊑ Align(N) 当且仅当 M >= N
```

- **访问权限沿包含关系向下继承**。当 `cap` 为 `ReadOnly` 或 `Writable` 时，若已知 `CapFact(v_sup, cap)` 且 `ViewRelationSolver` 证出 `sub_view(v, v_sup)`，则自动推导出 `CapFact(v, cap)`（例如已知 `sub_view(p, buf)` 且 `buf.ghost.mutability == .writable`，即可通过 `p` 安全写入，或将 `p` 传入要求 `p.ghost.mutability == .writable` 的函数）。
- `Align(N)` 约束指针的起始地址。子区域的起点可能偏移一个字节，因此仅凭包含关系不能继承对齐。
- **刻意不引入有理分数权限 $\pi \in (0, 1]$**：Flurry 的 `*T` 允许顺序可变别名（`let a = x.ref; let b = x.ref; a.* = 1; b.* = 2`），分数权限属于未来 IIR `verified` 层 OSL 的并行/帧隔离推理，不破坏 NIR `safe` 的顺序别名模型。

---

### 核心 3：高阶 `CallSpec` 与 `'call_outcomes` / `'call_view` 多态

为每个可调用实体（具体闭包、具名函数、不透明回调形参、带 `refines { ... }` 约束的回调类型/字段）构造统一的纯验证期摘要 `CallSpec`（**零运行时 ABI 影响、零 PTC 侵入**）：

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

1. **HOF 定义体检查**：验证 `OptionalOps.map` 或用户高阶函数时，函数体对回调形参 `f` 的实际调用 `f(arg)` 直接由签名中声明的 `f(arg)'call_outcomes` 覆盖；返回值中来自 `f(arg)` 的依赖由 `f(arg)'call_view` 覆盖。
   投影仅覆盖对应回调和实际参数的调用。包装函数自行执行的写入、终结、连接与系统调用仍须独立声明。
2. **HOF 调用点多态实例化**：当调用方调用 `opt.map(cb)` 或 `apply(cb, x)` 时，将 `f(arg)'call_outcomes` 与 `f(arg)'call_view` 按实参 `cb` 的实际 `CallSpec` 实例化并替换参数视图：
   - **纯闭包** `|x: i32| x + 1` → `outcomes = empty_effect()`, `ret_view = empty_view()`（保持 P4 纯度，零 `.external`/`system()` 污染）；
   - **读取/借用闭包** `|p: *i32| p.*` 或 `|p: *i32| p` → 精确传播 `read(p)` 或返回依赖 `&p`；
   - **捕获外部指针/修改/终结/逃逸的闭包** → 精确传播捕获视图上的读写/`kill`/`connect`，对违背调用者 `outcomes` 上界或使局部指针逃逸的情形健全拒绝；
   - **不透明未知回调** → 无更强 `CallSpec` 时保守回退到安全上界，绝不放行未证明副作用或逃逸。
3. **统一子契约检验 `actual_spec ⊑ required_spec`**：
   - `repeatable(f)` 即要求 `actual_spec.mode == Repeatable`；
   - `nonescaping_args(f)` 即要求 `actual_spec.nonescaping_args`（即 `actual_spec` 的 `outcomes` 不将形参 `'reach` `connect` 到外部/捕获环境，且 `ret_view` 不包含被约束形参的 `'reach`）；
   - `returns_only(f)` 允许经声明的正常结果和错误结果传递依赖，禁止保存在环境或其他存储中。`nonescaping_args(f)` 蕴含该保证。
   - 带 `refines { repeatable(itself) and nonescaping_args(itself) } (%c fn(...))` 的精化回调参数与结构体字段统一通过 `actual_spec ⊑ required_spec` 核验。

---

### 核心 4：保留两张图 $G_R / G_D$ 与 NIR → IIR OSL 精确嵌入

HO-DOSL 不替换现有资源图 $G_R$（`owns`、`GenId`、`contains`、初始化与部分移出）与依赖图 $G_D$（`Alive`、`LayoutStable`、按根节点的反向索引），而是在其上建立代数化视图/能力/高阶接口层，并保证到未来 IIR `verified` 层 OSL 的无损 1-to-1 嵌入：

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

---

## 4. 统一 IR 与 `.flimg` 序列化架构

| 编译层 | 新增 / 统一表示 |
|---|---|
| `parse` / `ast` / `fmt` | 复用通用 `NodeKind::TakeView`（`expr'id`）与 `Symbol` 字面量 `.immortal`；补充解析与格式化往返测试，零新关键字 |
| `hir` & `OwnedFileHir` | 新增 `TakeReach(expr)`、`TakeCallOutcomes(call)`、`TakeCallView(call)`，同步序列化编解码并递增 `FLIMG_COMPILER_ABI_HASH` |
| `body_ir` | 新增 `MemoryRootKind::Immortal = 6`；扩展 `MemSpecUnaryOp::{ReachView, CallOutcomes, CallView}`；新增 `RawOp::MEM_SUB_VIEW`（`ExprView::MemSubView(a, b)`） |
| `fcu::SignatureGuarantee` | 新增高阶与格关系编码：`SubView`、`SubViewRoot`、`NonescapingArgs`、`CallOutcomesParam`、`CallViewParam` 等，零额外堆指针，直接编码入 `DeclSigData::result_guarantees` 与 `.flimg` |
| `fcu_verify::ho_dosl` | 独立模块承载 `ViewTerm`、`ViewRelationSolver`、`CapFact`/`CapStore`、`CallSpec` 与子契约检验 `sub_contract` |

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

- `let y = opt.map(|x: i32| x + 1);` → 实例化为 `empty_effect()` 与 `empty_view()`，可直接用于 `pure fn`；
- `let y = opt.map(|p: *i32| p.*);` → 实例化为 `read(opt'reach)` 与 `empty_view()`；
- `let y = opt.map(|p: *i32| p);` → 实例化为 `empty_effect()` 与 `&opt'reach`，若 `opt` 指向局部变量，返回 `y` 仍被健全拒绝；
- `let y = opt.map(|p: *i32| { global_slot.* = p; 0i32 });` → 实例化为 `write(global_slot)` + `connect(p, global_slot)`，局部变量逃逸被健全拒绝。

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

---

## 6. 边界与演进说明

- **类型系统与 ABI 零变更**：HO-DOSL 全部运行在程序验证层，不改变 PTC 类型判定、布局、FL3 符号修饰或 LLVM ABI；
- **非 direct-passing 代数效应与复杂算术量词**：仍归属未来 IIR `verified` OSL + SMT 及 `assumes` 渐进验证边界；
- **自举编译器 `compiler-neo` 对齐**：同步更新 sysroot DAG 与验证模块，持续向 Stage-0 `fcu_verify::ho_dosl` 语义对齐。
