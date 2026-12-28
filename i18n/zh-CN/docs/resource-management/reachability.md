# 可达依赖与有效性

**语言：** [English](../../../../docs/resource-management/reachability.md) · 简体中文

## Intro

一个指针或视图能否被安全解引用，完全取决于它实际指向的底层存储资源是否依然有效。把视图复制给另一个局部变量、放进结构体或容器，抑或作为参数传给另一个函数，都不会改变这个底层资源来源，也不会自动延长来源的生命期。

从视图中读出的独立标量或拥有值则完全不同：数值已经通过读取完成交付，后续使用该数值不再要求原来的存储槽继续存在。Flurry 的可达依赖系统正是为了清晰区分“仍依附于外部存储的视图”与“已独立交付的值”，并在不引入抽象生命周期泛型噪音的前提下，静态拦截悬垂访问、扩容失效与局部地址逃逸。

## 语法

可达性限定与引用投影使用以下局部语法产生式：

~~~text
reachability_type -> '&' reach_target expr
reach_target -> '(' expr (',' expr)* ','? ')' | expr
reference -> expr.ref
projection -> expr.id
~~~

各种可达性书写形式及其语义对应关系如下表所示：

| 书写形式 | 语义说明 | 说明与注意事项 |
|---|---|---|
| `&r T` | 为类型 `T` 附加外部有效性要求：值依赖 `r` 所代表的 `MemoryView` | 不是另一种取址运算；`r` 处于目标类型为 `verification.MemoryView` 的规格上下文 |
| `&a &b T` | 串联多个可达性限定，语义为 `a` 与 `b` 依赖区域的并集 | 与分组简写 `&(a, b) T` 完全等价 |
| `&(a, b) T` | 分组简写多个可达性限定，语义为 `a ∪ b` 的区域依赖并集 | 允许尾随逗号，适合返回依赖多路输入的公开函数 |
| `&self.buffer() str` | 显式指向容器具名 `spec fn` 视图（而非容器描述符槽位） | 移动容器描述符不使指向堆缓冲区的视图失效 |
| `&f(a1, ...)'call_view U` | 通过 `'call_view` 转发高阶回调返回值的外部可达性依赖 | 内部调用仅做规格投影，不执行且不消耗仿射实参 |

`&r T` 中的目标表达式 `r` 处于目标类型为 `verification.MemoryView` 的规格上下文，按[接收者适配与隐式转换](../type/receiver-adaptation.md#ascell-目标引导适配规格层专属规则)执行单步最浅层 `AsCell` 适配。高阶回调的可达性投影还可与条件分支或模式匹配组合，例如在可选值映射接口上写作 `&(self match { value? => f(value)'call_view, null => empty_view() }) ?U`。

## 正式定义

### 可达集合与统一视图包含谓词

记 `value'reach` 为值 `value` 所携带的外部有效性依赖视图（静态类型为 `verification.MemoryView`）。需要牢记两条边界：

1. 存放 `value` 自身的局部变量或参数槽位，**不属于** `value'reach`；
2. 随 `value` 一同移交的所有权（记录在资源图的 `owns` 边中），**不自动成为**外部有效性依赖。

HO-DOSL 验证框架以两大核心关系原语——视图包含 `sub_view(a, b)`（$a \subseteq b$）与视图分离 `separated(a, b)`（$a \perp b$）——统一求解可达性与内存分离性。常用的可达包含谓词 `reach_subset` 与静态存活谓词 `reach_static` 并非独立硬编码原语，而是在 `library/verification/memory.fl` 中直接定义为纯库 `spec fn` 语法糖：

~~~flurry
pub spec fn reach_subset(value: T, bound: U) -> bool where T, U {
    sub_view(value'reach, bound'reach)
}

pub spec fn reach_static(value: T) -> bool where T {
    sub_view(value'reach, .immortal)
}
~~~

上述原语与语法糖满足以下精确的代数与推导规则：

- **`sub_view(a, b)`（$a \subseteq b$）**：满足自反律、传递律、并集分解与合成律，以及来源根格关系 `.constant ⊆ .immortal` 与 `.global ⊆ .immortal`。它同时向下单调驱动分离性推理（$a \subseteq a' \land b \subseteq b' \land a' \perp b' \Rightarrow a \perp b$）与访问能力格 `CapFact` 的向下继承（参见[内存效果](memory-effects.md)）。
- **`reach_subset(x, y)`**：展开为 `sub_view(x'reach, y'reach)`，表达值 `x` 的外部依赖集合被值 `y` 的外部依赖集合覆盖（$R(x) \subseteq R(y)$）。两个值共享相同根上界，并不代表它们投影到的具体区域相同，也不因此授予读、写、别名或释放权限。
- **`reach_static(x)`**：展开为 `sub_view(x'reach, .immortal)`，要求 `x'reach` 中的每一个外部来源根都独立于当前调用栈帧存活：
  - 满足的根：`.constant`、`.global`、`.immortal`；
  - **不满足**的根：`.local`、`.heap`、`.tls`、`.external`。
  - 传递性示例：若 `reach_subset(x, y)` 与 `reach_static(y)` 同时成立，验证器自动由 `sub_view` 的传递性推出 `reach_static(x)`。

~~~flurry
fn read_first(p: *i32, owner: *i32) -> i32
where requires:roots reach_subset(p, owner) and reach_static(owner)
{
    p.*
}
~~~

七类粗粒度来源根在 `reach_static` 与跨作用域交付中的判定结果汇总如下：

| 来源根 | 是否满足 `reach_static`（`⊆ .immortal`） | 能否作为独立来源跨越当前栈帧返回 | 关键限制 |
|---|---|---|---|
| `.constant` | **是** | 可以 | 只读常量存储，不具备写入权限 |
| `.global` | **是** | 可以 | 全局静态存储；`static var` 读写仍受 `unsafe` 约束 |
| `.immortal` | **是** | 可以 | `.constant` 与 `.global` 的公共上界（禁止使用 `.static`） |
| `.heap` | **否** | 仅当所有权或有效分配器依赖随之合法交付 | 不证明某块具体堆分配永远不被释放 |
| `.local` | **否** | **禁止**逃逸出所属栈帧作用域 | 不同函数调用的局部栈帧绝不合并为同一 `.local` 实例 |
| `.tls` | **否** | 仅限所属线程生命期内使用 | 禁止无约束跨线程逃逸 |
| `.external` | **否** | 依具体外部契约判定 | 不自动保证永久存活或可写 |

在控制流与泛型抽象边界上，可达集合分析遵循三条严格健全性原则：

1. **分支合并不可伪造必有根**：经条件分支合并产生的多个可能来源（并集），可以作为安全性的保守上界约束左侧（例如 `sub_view(a'reach ∪ b'reach, .immortal)` 等价于两分支各自满足 `reach_static`），但绝不能反过来当作右侧“必定包含某具体根”的证明依据：

~~~flurry
-- 接受：两个分支均来自常量区（.constant ⊆ .immortal），合并后仍满足 reach_static。
pub fn pick_static(flag: bool) -> str {
    if flag { "yes" } else { "no" }
}

-- 拒绝：else 分支依赖局部变量 text.buffer()，合并并集包含局部堆资源，不满足无输入借用契约。
pub fn bad_pick_mixed(flag: bool) -> str {
    let text = "local".to_string();
    if flag { "yes" } else { text.as_str() }
}
~~~

2. **未知不透明值保持抽象**：来源未知的不透明泛型值、裸指针或回调保持为抽象视图项 `Reach(x)`，**绝不**静默按 `empty_view()` 处理。
3. **纯规格层零开销**：可达集合投影与视图包含谓词属于程序验证层，**不会生成任何运行时遍历或标签存储**，也不进入 PTC（命题类型约束）作为类型命题参与类型等价判定。

### 要求与拥有

`&r T` 声明：使用该 `T` 值所依赖的外部操作，要求 `r` 指向的 `MemoryView`（以及它所属的资源图节点和必要结构前提）保持有效。串联或分组多个限定（`&a &b T` / `&(a, b) T`）仅合并这些有效性要求；限定本身既不会延长底层对象的生命期，也不授予写入或释放许可。

从工程角色上看，`&r T` 对应于传统生命周期参数所解决的“返回值借用哪份输入”的问题，但 Flurry 直接在规格层引用具体的 `MemoryView`（经 `AsCell` 规约），因此无需额外发明无意义的生命周期泛型参数名，跨函数调用的真实区域依赖关系在签名中直接可见。

Flurry 将**资源图（$G_R$）的所有权 `owns` 边**与**依赖图（$G_D$）的外部有效性要求**严格分离，这直接澄清了两类容易混淆的场景：

- **移动拥有型容器不使指向其堆缓冲区的视图失效**：当拥有堆字符分配的 `String` 按值移动（`let s2 = s1`）时，仅在资源图 $G_R$ 上将 `owns` 责任从旧槽位迁移到新槽位，**不会**对堆缓冲区执行 `kill`。因此，指向 `s1.buffer()` 的 `str` 视图在移动之后依然有效（前提是旧槽位的描述符地址 `s1.ref` 未被借出）。
- **拥有外层容器不消除内层元素的外部依赖**：当 `Vec<*i32>` 拥有自己的堆元素缓冲区时，其 `owns` 边只覆盖堆缓冲区本身；缓冲区内每个 `*i32` 元素所指向的外部目标仍记录在依赖图 $G_D$ 中。因此，即使容器本体位于 `.heap`，也绝不会放行包含栈上局部变量地址的 `Vec<*i32>` 逃逸出作用域。

### 接口边界与推导边界

可达性限定的自动推导与显式签名义务，严格遵循与[内存效果](memory-effects.md#46-接口边界默认规则与写法优化)一致的可见性边界：

1. **包内私有函数与局部闭包**：编译器直接依据函数体与被调用契约自动推导返回值的精确可达性依赖——包括按入口条件区分的条件依赖摘要——开发者无需手写 `&...` 标注。
2. **公开与分派接口（`pub fn`、`case def`、`trait` 接口）**：**绝不做基于函数体的自动推导**，接口契约必须完全由函数签名自包含决定，确保库演化与 SemVer 稳定性：
   - **省略 `&...` 的明确含义**：若公开接口的返回类型未写任何 `&...` 限定，意味着该接口承诺返回值**不借用任何输入参数自身的存储**（例如返回独立拥有的新值，或指向 `.constant` / `.immortal` 的静态视图）。
   - **违规逃逸直接拒绝（`E7304`）**：若函数体实际返回了依赖输入参数存储的具体视图（例如 `pub fn longer(a: str, b: str) -> str` 或 `pub fn longest(...strs: Slice<str>) -> str`），编译器直接报 `E7304` 拒绝，并基于函数体分析结果给出精确的修复建议（提示补写为 `-> &a &b str` 或 `-> &strs str`）。
   - **刻意不引入“单输入参数自动省略为 `&self` / `&arg`”的隐式规则**：对于 `String.as_str(*self)`、`Vec.get_ref(*self, i)` 等从容器自身内部存储新借出视图或指针的方法，若语言隐式补成 `&self`，会把依赖错误地绑到容器描述符槽位（`self'refcell`）而非堆缓冲区（`self.buffer()`），导致日后移动 `String` 时误杀合法的 `str` 视图。显式写作 `-> &self.buffer() str` 简短清晰且绝无歧义。
3. **泛型参数多态元素溯源（Parametric Element Provenance）**：当公开或分派接口的返回类型在**非指针值位置**包含不透明类型参数 `T`（例如 `Vec<T>.get(*self, i: usize) -> ?T`、`Slice<T>.get(*self, i: usize) -> ?T`、`OptionalOps<T>.unwrap_or(self, fallback: T) -> T`），且签名未显式写出参数可达性限定时，编译器依据参数多态性自动将所有携带该 `T` 的输入参数槽位中的**元素/值内部 provenance** 传递到返回值。

下表总结了公开接口上各类返回签名的默认可达性规则：

| 接口签名情形 | 编译器解析出的返回可达性契约 | 典型示例与行为效果 |
|---|---|---|
| 具体视图/指针返回且无 `&...` | 无输入存储借用（仅允许独立拥有值或 `.immortal` 静态视图） | `pub fn longer(a: str, b: str) -> str` 若返回 `a` 或 `b`，直接报 `E7304` |
| 显式写出 `&r T` | 精确绑定到指定 `MemoryView` `r`（经 `AsCell` 规约） | `String.as_str(*self) -> &self.buffer() str`；`pub fn first_only(a: T, b: T) -> &a T where T`（覆盖自动合并） |
| 非指针值位置含不透明 `T`，输入为 `*Container<T>` / `*T` | 自动传递容器元素自身携带的外部视图来源（等价于 `&self.*`），**不**绑定容器堆缓冲区 | `Vec<str>.get(*self, i) -> ?str`：`v.push(...)` 扩容不会误杀已取出的 `str`，而原 `s.push_str(...)` 会精准报 `E7302` |
| 非指针值位置含不透明 `T`，输入为值 `?T` / `T` | 直接传播该输入值携带的外部视图依赖 | `OptionalOps<T>.unwrap_or(self, fallback: T) -> T` 传播 `self` 与 `fallback` 各自的元素依赖 |
| 上述多态接口在调用处实例化为标量（如 `i32`、`u64`） | 零开销跳过，不产生任何依赖边 | `Vec<i32>.get` 与 `?u64.unwrap_or` 不引入任何额外视图约束 |
| `trait` 的 `impl` 方法未自行覆盖返回限定 | 默认继承 `trait` 声明的返回可达性契约 | `VariadicCollector.variadic_collect` 上的 `&args` 自动传播变参实参的元素视图来源 |

在函数边界上，允许声明比实际实现更保守的**要求上界**：实际依赖集合 $R_{\text{actual}}$ 可以扩大到包含它的声明上界 $R_{\text{decl}}$（$R_{\text{actual}} \subseteq R_{\text{decl}}$），但绝不能在缺乏证明依据时删掉函数体实际仍然需要的来源。

### 两类依赖强度与三类有效性

依赖图 $G_D$ 中的每条依赖边不仅记录目标 `MemoryView`，还记录其所需的前提强度，以精确对接资源图与六种内存效果操作：

| 依赖强度 / 层级 | 对应的有效性条件 | 破坏它的操作 | 失效后果 |
|---|---|---|---|
| **`Alive`** | 存储分配与当前生命周期世代 $g$ 依然存在，且该槽位处于合法有效状态 | `kill`（释放、扩容重分配、离开作用域）、移出（`move`）或未初始化 | 不能继续解引用或执行清理读取；普通标量 `write` **不破坏** `Alive` |
| **`LayoutStable`** | 在满足 `Alive` 的基础上，外层结构体/枚举标签与变体布局未被整体覆写 | 对外层 `enum` 槽位执行整体 `write(v'cell)`，或破坏受约束视图的结构不变量（如 `str` 的 UTF-8 边界） | 先前通过模式解构取得的变体载荷指针或受约束视图立即失效 |
| **内容事实（事实库 $\mathcal{F}$）** | 关于当前存储值的等式、范围、有序性或索引不变量成立 | 与目标视图不能证明分离（$\neg\text{separated}$）的 `write` | 旧的等式、长度、形状或查找结论失效，须重新建立或校验 |

由此产生一个极其关键的世代区分原则：

- **普通标量写入**：保留存储的 $(\rho, g)$ 世代，仅递增内容版本号并使相关内容事实失效，所有仅要求 `Alive` 的指针继续有效。
- **缓冲区重分配（如 `Vec.push` / `String.push_str` 扩容）**：在资源图 $G_R$ 上对旧缓冲区执行 `kill(old_buffer)` 并建立带有新世代 $g_1$ 的新节点。扩容前获取的旧视图绑定于 $g_0$，因而立即失效；扩容后新获取的视图绑定于 $g_1$，因而合法有效。**即使源码表达式同为 `vec.at(0)` 且操作系统分配器恰好复用了相同的物理地址，新旧视图也绝不会混淆，旧视图也绝不会因此复活。**

### 依赖传播与移除

各种值操作对依赖图 $G_D$ 的传播与更新遵循严格规则：

| 操作 | 对依赖图 $G_D$ 与资源图 $G_R$ 的影响 |
|---|---|
| 取址 `place.ref` | 在 $G_D$ 中建立指向 `place` 当前 `MemoryView` 与世代 $g$ 的依赖边（普通槽为 `Alive`，枚举载荷投影为 `LayoutStable`） |
| 复制视图（`let q = p;`） | 将 `p` 指向的目标依赖边传播给 `q`，**不**制造对中间变量槽位 `p'cell` 的依赖，也**不**复制资源图 `owns` 责任 |
| 读取独立标量（`let n: i32 = p.*;`） | 核验 `p` 的 `Alive` 与可读前提后交付独立值 `n`，**不**把来源槽位永久附着到标量 `n` 上 |
| 移动值（`let b = a;`） | 在 $G_R$ 迁移 `owns` 边，在 $G_D$ 迁移外部依赖边，将源槽 `a` 标记为 `MovedOut`，不 `kill` 底层堆分配 |
| 完整覆盖 `Singleton` 精确位置 | 在合法清理旧值后执行**强更新（strong update）**：用新值携带的依赖替换该位置的旧依赖 |
| 写入 `Summary`、未知别名或部分覆盖位置 | 只能执行**弱更新（weak update）**：保留旧依赖与新依赖的并集，不能据此证明旧依赖已经消失 |

### 跨作用域交付

任何跨越作用域边界存续的渠道——包括函数返回值、写入调用方或外部对象的赋值，以及逃逸闭包的捕获环境——都必须在**当前作用域退出清理（含所有局部资源的逆序 `Drop`）全部执行完毕之后**，仍满足其依赖图中的所有目标有效。

需要特别注意两条底线：把局部变量的地址装进堆分配容器（如 `Vec<*i32>` 或 `Box<*i32>`）**不会**延长局部变量的生命期；通过 trait object 或泛型擦除具体类型，也**不会**删除其携带的外部依赖要求。

此外，以下两类系统级容器场景直接纳入 HO-DOSL 跨作用域交付边界治理：

- **运行时依赖分配器的可达性返回（DR-0012 C1）**：携带运行时依赖分配器参数 `quote .allocator: lift *A` 的分配型容器，在向外部移交由该分配器管理的裸指针时（例如 `Box.leak(self) -> &alloc *T`、`Box.into_raw(self) -> &alloc *T`），其返回类型必须显式声明 `&alloc` 可达性依赖：
  - 当 `alloc` 为全局静态默认分配器 `std.mem.DefaultAllocator.default` 时，返回指针归属 `.global` / `.immortal` 且具备可写权限，允许自由跨函数返回；
  - 当 `alloc` 指向局部栈帧内的 `ArenaAllocator`、`ScratchAllocator` 等局部分配器时，若试图将返回指针逃逸出 `alloc` 的作用域，编译器在编译期直接以 **`E7306`** 拒绝。
- **分离句柄与共享堆存储容器（DR-0011）**：对于按值分裂、通过共享堆控制块进行跨句柄通信的容器与并发原语（例如 `MpscSender` / `MpscReceiver`、`Oneshot*`、`Rc<Mutex<T>>`、`Arc<Mutex<T>>`），其载荷中局部视图逃逸与共享存储存活边界纳入 HO-DOSL 统一治理（详见 [HO-DOSL NIR 验证方案](../proposal/0012-ho-dosl-nir-verification.md)）。借助 `reach_static`（即 `sub_view(x'reach, .immortal)`）以及共享写入口上的外部逃逸契约，系统静态阻止任何按值传入的分离句柄将短生命周期的局部视图偷渡给另一端的兄弟句柄。

最后，关于来源根上界的边界语义：`.constant`、`.global`、`.immortal`、`.heap`、`.local`、`.tls`、`.external`（其中 `.constant ⊆ .immortal` 且 `.global ⊆ .immortal`）仅表达粗粒度的来源类别上界，**并不证明**某一个具体的堆对象或局部对象永远有效；同时，不同函数调用或循环迭代产生的局部存储，绝不能被合并成一个全程序共享的单一 `.local` 对象。

## 常见示例

### 独立数值可以离开来源，指针不能

~~~flurry
fn make_number() -> i32 {
    let local = 23i32;
    local
}

-- 拒绝：返回指针依赖即将随着函数返回而终结的局部槽位 local'cell。
fn escape_address() -> *i32 {
    let local = 23i32;
    local.ref
}
~~~

`make_number` 交付的是独立的标量值 `i32`，退出后不再依赖 `local` 的栈槽；`escape_address` 返回的 `*i32` 带有对 `local'cell` 的 `Alive` 依赖，函数出口清理终结 `local` 后该依赖无法满足，因此被静态拒绝。

### 复制视图不依赖中间变量

~~~flurry
test {
    let text = "hello".to_string();
    let view = do {
        let first = text.as_str();
        let second = first;
        second
    };
    println("{}", view);
}
~~~

`first` 依赖的是 `text.buffer()`，而非 `text` 的栈槽或自身槽位。复制给 `second` 并返回给 `view` 时，依赖边始终直接指向 `text.buffer()`，不会产生对内层局部变量 `first` 或 `second` 槽位的依赖，因此离开 `do` 块不会使 `view` 失效。

### 容器的管理存储与元素目标不同

~~~flurry
fn make_values() -> Vec<i32> {
    let values = Vec.new();
    let local = 23i32;
    values.push(local);
    values
}

-- 拒绝：容器自身堆缓冲区可以随值移交，但其中的元素仍保存了局部地址 local.ref。
fn make_addresses() -> Vec<*i32> {
    let values = Vec.new();
    let local = 23i32;
    values.push(local.ref);
    values
}
~~~

两个函数都将容器拥有的堆缓冲区责任随返回值合法转交出去；区别在于 `make_values` 存入的是独立标量（`local'reach = empty_view()`），而 `make_addresses` 在缓冲区元素中写入了指向栈槽 `local` 的指针，导致返回值的外部依赖图包含即将终结的 `local'cell`，因此被拒绝。

### 旧视图不能用新容量补证（世代隔离）

~~~flurry
-- 拒绝（E7302）：push_str 可能扩容并 kill 旧缓冲区，old_view 绑定的旧世代未获保持保证。
fn read_after_growth() {
    let text = "hello".to_string();
    let old_view = text.as_str();
    text.push_str(" more");
    println("{}", old_view);
}

-- 接受：在更新完成后重新取得绑定于当前世代的新视图。
fn read_current() {
    let text = "hello".to_string();
    text.push_str(" more");
    let current = text.as_str();
    println("{}", current);
}
~~~

判断是否发生扩容必须依据 `push_str` 的声明契约以及调用入口快照 $\sigma_0$ 的容量状态，绝不能从调用完成后的长度或容量反推“旧分配一定没有被替换”。`read_current` 在修改之后重新获取视图，自然绑定到最新世代。

### 移动容器描述符 vs 指向描述符槽位的指针

~~~flurry
test {
    let text = "hello".to_string();
    let content_view = text.as_str(); -- 依赖 text.buffer()（堆缓冲区）
    let moved = text;                 -- 仅在资源图迁移 owns，不 kill 堆缓冲区
    println("{}", content_view);      -- 合法：堆缓冲区仍在且由 moved 拥有
    println("{}", moved.as_str());
}

-- 拒绝：slot_ptr 指向的是旧描述符槽位 text'cell，而非堆缓冲区；移出后槽位失效。
fn read_moved_descriptor() -> usize {
    let text = "hello".to_string();
    let slot_ptr = text.ref;
    let moved = text;
    let _ = moved;
    slot_ptr.len()
}
~~~

这组对比直观体现了 `text.buffer()` 与 `text'cell` 的分离价值：`String.as_str` 显式返回 `&self.buffer() str`，因而移动 `String` 不会误杀字符串视图；而直接对描述符槽位取址 `text.ref` 依赖旧栈槽本身，移出后继续通过旧槽位访问则会被精准拦截。

### 返回依赖的公开接口与参数多态元素溯源

~~~flurry
-- 拒绝（E7304）：pub fn 不做函数体自动推导，未写 &... 承诺不借用输入视图。
-- 编译器诊断提示补全为 `-> &a &b str`。
pub fn longer_missing(a: str, b: str) -> str {
    if a.len() > b.len() { a } else { b }
}

-- 接受：a、b 经 str 的 AsCell 规约到各自字符缓冲区，无需声明额外生命周期泛型。
pub fn longer(a: str, b: str) -> &a &b str {
    if a.len() > b.len() {
        a
    } else {
        b
    }
}

-- 接受：显式声明 &a 覆盖泛型参数多态元素溯源的默认合并，仅绑定到 a。
pub fn first_only(a: T, b: T) -> &a T
where T
{
    let _ = b;
    a
}
~~~

在 `longer` 中，`a.len()` 与 `b.len()` 仅读取被调方局部描述符槽，不访问外部字符缓冲区，因此 `longer` 本身不需要声明 `read(a)` / `read(b)` 内存足迹。签名使用 `&a &b str`（等价于 `&(a, b) str`）保守表达返回值依赖两个输入字符区域的并集，既保证了公开契约的 SemVer 稳定，也避免了引入抽象生命周期参数样板。对于包内私有辅助函数，省略 `&a &b` 时编译器会自动从函数体推导依赖，甚至可保留按长度条件区分的精确条件摘要。

在泛型容器场景下，对于 `Vec<str>.get(*self, i) -> ?str`，返回类型在非指针值位置包含类型参数 `T = str`，编译器自动按参数多态元素溯源将其绑定到容器元素所携带的外部来源（等价于 `&self.*`），而**不**绑定容器自身的堆缓冲区：

~~~flurry
test {
    let s = "alpha".to_string();
    let items: Vec<str> = Vec.new();
    items.push(s.as_str());
    if items.get(0) is first? do {
        items.push("beta");      -- 合法：扩容仅 kill items.buffer()，不影响 s.buffer()
        println("{}", first);    -- 合法：first 依赖 s.buffer()，而非 items.buffer()
    }
}
~~~

若随后对 `s` 执行 `s.push_str("!")`，由于 `first` 的真实依赖精准指向 `s.buffer()`，再读取 `first` 时编译器会准确报 `E7302`。

### 覆写 `enum` 使旧变体载荷指针失效

~~~flurry
enum Value {
    num(i32),
    text(String),
}

test {
    var v = Value.num(42);
    let p: *i32 = v match {
        .num(n) => n.ref,
        .text(_) => return,
    };
    v = Value.text("hello".to_string()); -- write(v'cell) 使依赖 LayoutStable 的 p 失效
    -- println("{}", p.*); -- 拒绝：旧 .num 变体载荷已因整体覆写 v 而失效
}
~~~

无论覆写的新值属于哪一个变体，对整个枚举位置 `v` 赋值都会产生 `write(v'cell)`，直接破坏所有依赖 `LayoutStable` 的旧载荷指针 `p`。相对地，对普通标量 `var x = 42i32` 执行 `x = 99i32` 只撤销内容事实并递增内容版本，不破坏指向 `x` 的指针 `x.ref` 所要求的 `Alive` 资格。

### 局部分配器与全局分配器的可达性逃逸边界（DR-0012 C1）

~~~flurry
-- 接受：使用默认全局分配器（归属 .global ⊆ .immortal），into_raw 返回的指针可跨函数返回。
pub fn leak_global(val: i32) -> *i32 {
    let boxed = Box.new(val);
    boxed.into_raw()
}

-- 拒绝（E7306）：arena 是局部分配器，Box.into_raw 返回 &arena *i32，禁止逃逸出 arena 作用域。
pub fn leak_local_arena(val: i32) -> *i32 {
    let arena = ArenaAllocator.new(1024);
    let boxed = Box.new(val, .allocator = arena.ref);
    boxed.into_raw()
}
~~~

### 作用域退出逆序 `Drop` 与逃逸闭包的依赖核验

作用域退出时，编译器严格先按声明逆序执行所有局部拥有资源的 `Drop`，然后再核验仍然存活的值、返回值以及逃逸捕获环境在依赖图 $G_D$ 中的全部目标是否依旧 `Alive`：

~~~flurry
struct Viewer {
    slice: str,
}

impl Drop for Viewer {
    fn drop(*self) {
        println("dropping viewer: {}", self.slice.*);
    }
}

-- 接受：先声明 owner，后声明 viewer；退出时先 Drop viewer（读取 slice），再 Drop owner。
test valid_drop_order {
    let owner = "hello".to_string();
    let viewer = Viewer { slice: owner.as_str() };
}

-- 拒绝：若先声明占位槽再绑定稍后创建的 owner，退出时先 Drop owner 会 kill 缓冲区，
-- 导致随后执行的 viewer.drop 读取悬垂视图。
fn bad_drop_order() {
    var viewer = Viewer { slice: "" };
    let owner = "hello".to_string();
    viewer = Viewer { slice: owner.as_str() };
}
~~~

同样，闭包捕获外部指针或视图时，其捕获环境在依赖图 $G_D$ 中记录对应目标视图：

~~~flurry
-- 接受：闭包仅在 local 存活的作用域内使用，不逃逸。
fn local_closure_ok() -> i32 {
    let local = 10i32;
    let ptr = local.ref;
    let read_it = || -> i32 { ptr.* };
    read_it()
}

-- 拒绝：闭包捕获了指向 local 的指针并尝试返回出栈帧，退出清理后依赖失效。
fn escape_closure_bad() -> %{ptr: *i32} fn() -> i32 {
    let local = 10i32;
    let ptr = local.ref;
    || -> i32 { ptr.* }
}
~~~

### 分离句柄与共享堆存储的局部视图逃逸拦截（DR-0011）

对于通过共享堆控制块通信的分离句柄（如通道发送端/接收端或共享互斥锁容器），写入入口通过 `reach_static`（`sub_view(value'reach, .immortal)`）阻止将短生命周期的局部视图偷渡给兄弟句柄：

~~~flurry
struct ChannelSlot where T {
    -- 概念示意：共享通道发送入口要求载荷仅依赖 .immortal 存活根。
    pub fn send(*self, item: T)
    where requires:no_local_escape reach_static(item)
    {
        -- 实际写入共享堆控制块
    }
}

-- 接受：字符串字面量归属 .constant ⊆ .immortal，满足 reach_static。
fn send_static_str(ch: *ChannelSlot<str>) {
    ch.send("ready");
}

-- 拒绝：local_text.as_str() 依赖局部堆缓冲 local_text.buffer()，不满足 reach_static。
fn bad_send_local_str(ch: *ChannelSlot<str>) {
    let local_text = "ephemeral".to_string();
    ch.send(local_text.as_str());
}
~~~

### `trait` 方法签名与私有函数自动推导对比

~~~flurry
trait BorrowLabel {
    fn label(*self) -> &self str;
}

struct Tag {
    name: str,
}

-- impl 未重复书写返回限定，自动继承 trait 声明的 `&self str` 契约。
impl BorrowLabel for Tag {
    fn label(*self) -> str {
        self.name.*
    }
}

-- 包内私有辅助函数无需手写 `&a &b`：编译器直接从函数体推导出条件依赖摘要。
fn pick_shorter_private(a: str, b: str) -> str {
    if a.len() <= b.len() { a } else { b }
}
~~~

## 与相邻规范的交互

| 相关章节 | 与可达依赖的衔接点 |
|---|---|
| [内存视图](memory-views.md) | 定义 `&r T` 中 `r` 的 `AsCell` 规约、具体基底 $(\rho, g, \pi)$ 与抽象符号视图 `ViewTerm` |
| [内存效果](memory-effects.md) | 规定 `read` / `write` / `kill` / `move` / `connect` 如何在资源图 $G_R$ 与依赖图 $G_D$ 上更新存活与布局状态 |
| [自动清理](drop-elaboration.md) | 确定作用域退出时的逆序 `Drop` 时序，以及隐式析构读取对可达依赖的保活要求 |
| [移动与初始化](moves-and-initialization.md) | 规定移出槽位变 `MovedOut`、部分移动及重新初始化对依赖边的影响 |
| [指针与访问](pointers.md) | 规定取址、字段指针投影、解引用与顺序可变别名模型 |
| [HO-DOSL NIR 验证方案](../proposal/0012-ho-dosl-nir-verification.md) | 详述 `sub_view` / `separated`、分离句柄逃逸（DR-0011）与分配器视图契约（DR-0012）的完整验证内核 |

## 与 Rust / Zig / C / C++ 的关键差异

- **与 Rust 的对比**：Rust 使用生命周期参数（`'a`）与引用借用规则表达值对外部存储的存活约束，参见 [Rust 引用与指针](https://doc.rust-lang.org/reference/types/pointer.html)。Flurry 用显式的规格层 `MemoryView`（经 `AsCell` 规约）取代抽象生命周期参数，并通过资源图与依赖图两张图上的具体内存效果分别描述内容修改、结构覆写、目标终结和跨移动保持关系，避免因容器整体借用而将描述符与堆缓冲区混为一谈。
- **与 C / C++ 的对比**：C 与 C++ 可以通过约定 owner、句柄和智能指针设计表达所有权与借用关系，但普通裸指针类型不会在跨函数边界时自动传递或核验这些可达性证明义务。
- **与 Zig 的对比**：Zig 通过显式传递 allocator 与清晰的资源约定管理存储来源；Flurry 在此基础上用 `&r T` 与 `quote .allocator` 依赖视图将这些来源约束提升为编译器静态核验的跨边界契约。

## 运行时实现设计引导

静态可达依赖分析是零运行时成本的抽象，**不要求**在运行时为每份指针携带依赖表或引用计数。只有当静态信息不足以证明安全性时，才按具体数据结构或协议保留必要的运行时检查，例如：

- 句柄表中的槽位世代号（generation counter）；
- 动态访问租约或运行时借用计数；
- 容器内部版本号或结构状态标记。

设计此类动态检查时必须坚持一条底线：**动态检查成功只能发布它实际验证过的事实**。仅仅在运行时观测到“指针的数值地址仍然相等”，不足以证明该地址上的对象世代未曾改变，更不足以阻止稍后的并发终结或重分配。

## 编译器实现引导

编译器分别维护**资源图 $G_R$**、**依赖图 $G_D$** 与**内容事实库 $\mathcal{F}$**。视图身份由具体基底 `(InstanceId / AllocId, GenId, Path / Interval)` 或抽象符号项 `ViewTerm` 标识，附带 `Singleton | Summary` 基数与仅用于诊断的 `provenance`；内容事实带版本号独立存放在 $\mathcal{F}$ 中，绝不揉入视图身份。

六类核心操作在两张图上的状态转移规则如下：

1. **取址（`.ref`）**：在 $G_D$ 中建立指向目标当前 `MemoryView` 及其世代 $g$ 的依赖边——普通存储槽标注为 `Alive`，枚举变体载荷或受结构约束的内部投影标注为 `LayoutStable`。
2. **`Copy`**：将源值在 $G_D$ 中的全部目标依赖边复制到目标绑定，不建立对中间源槽位的依赖，且不在 $G_R$ 中复制任何 `owns` 边。
3. **`move`**：在 $G_R$ 中将 `owns` 边从源槽位迁移到目标槽位，在 $G_D$ 中迁移全部外部依赖边，将源槽状态更新为 `MovedOut`，不 `kill` 底层堆分配节点。
4. **`write`**：对精确的 `Singleton` 目标执行强更新，对 `Summary` 或可能别名目标执行弱更新；通过反向依赖索引定位重叠区域，失效受影响的内容事实 $\mathcal{F}$ 以及依赖外层结构稳定的 `LayoutStable` 边。
5. **`kill`**：在 $G_R$ 中终结目标资源节点及其整个 `contains` 子树的当前世代，同时通过反向索引使 $G_D$ 中所有指向这些节点的依赖边失效；**绝不**沿着依赖图 $G_D$ 递归析构持有其地址的对象。
6. **作用域与函数出口**：严格先按声明逆序执行所有剩余局部拥有资源的 `Drop`（更新 $G_R$ 与 $G_D$），再核验函数返回值、对外部对象的写入以及逃逸闭包捕获环境在 $G_D$ 中的全部目标依然为 `Alive`。

性能与循环精度控制：

- **按顶层资源节点建立反向依赖索引**：避免每次写入或终结都线性扫描当前作用域的全部绑定。
- **循环分配的 1-step Recency Abstraction**：循环体内的分配区分“本次迭代新分配（`Singleton`）”与“历史迭代汇总分配（`Summary`）”，既能对当前迭代的对象保持精确强更新，又能保证不动点快速收敛。当汇总精度不足以证明安全时，保留保守上界与具体的残余验证义务，**绝不**借对象归并制造虚假的有效性。
