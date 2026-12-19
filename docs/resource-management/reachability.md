# 可达依赖与有效性

## Intro

一个视图能否使用，取决于它实际指向的资源。复制视图、把它放进容器或传给另一个函数，都不会改变这个来源。

读取视图取得的独立数值则不同：数值已经交付，不需要让原来的存储继续存在。

## 语法

~~~text
reachability_type -> '&' reach_target expr
reach_target -> '(' expr (',' expr)* ','? ')' | expr
reference -> expr.ref
projection -> expr.id
~~~

`&r T` 为 `T` 描述外部有效性要求；它不是另一种取址运算。其中 `r` 处于目标类型为 `verification.MemoryView` 的规格上下文，按[接收者适配](../type/receiver-adaptation.md#ascell-目标引导适配)执行最浅层 `AsCell` 适配。多个限定可串联写作 `&a &b T`，也可分组简写为 `&(a, b) T`，语义均为区域依赖的并集。高阶回调返回的可达性依赖使用 `f(a1, ...)'call_view` 投影（可在容器方法上与 `match` 组合，例如 `&(self match { value? => f(value)'call_view, null => empty_view() }) ?U`）。

## 正式定义

### 可达集合与统一视图包含谓词

记 `value'reach` 为值 `value` 的外部有效性依赖视图（类型为 `verification.MemoryView`）。值自身的槽位和随值移交的所有权不自动成为外部依赖。HO-DOSL 在验证器中以两大核心关系原语 `sub_view(a, b)`（$a \subseteq b$）与 `separated(a, b)`（$a \perp b$）统一求解可达性与分离性；`reach_subset` 与 `reach_static` 在 `library/verification/memory.fl` 中直接定义为纯库 `spec fn` 语法糖：

~~~flurry
pub spec fn reach_subset(value: T, bound: U) -> bool where T, U {
    sub_view(value'reach, bound'reach)
}

pub spec fn reach_static(value: T) -> bool where T {
    sub_view(value'reach, .immortal)
}
~~~

- `sub_view(a, b)`（$a \subseteq b$）自反、传递、支持并集分解与根格 `.constant ⊆ .immortal`、`.global ⊆ .immortal`，并向下单调驱动 `separated`（$a \subseteq a' \land b \subseteq b' \land a' \perp b' \Rightarrow a \perp b$）与 `CapFact` 能力继承。
- `reach_subset(x, y)` 展开为 `sub_view(x'reach, y'reach)`，表达 $R(x) \subseteq R(y)$。同根不代表投影区域相同，也不授予读写、别名或释放权限。
- `reach_static(x)` 展开为 `sub_view(x'reach, .immortal)`，要求 `x'reach` 中的每个根都独立于当前调用栈存活（`.constant` 与 `.global` 满足该要求；`.local`、`.heap`、`.tls`、`.external` 均不满足）。若 `reach_subset(x, y)` 与 `reach_static(y)` 成立，则由 `sub_view` 传递性自动推出 `reach_static(x)`。

~~~flurry
fn read_first(p: *i32, owner: *i32) -> i32
where requires:roots reach_subset(p, owner) and reach_static(owner)
{
    p.*
}
~~~

分支合并产生的多个可能来源不能直接作为右侧必有根的证明。来源未知的不透明值或视图保持抽象 `Reach(x)`，绝不按空集处理。可达集合与视图包含谓词不会生成运行时遍历，也不属于 PTC 类型命题。

### 要求与拥有

`&r T` 表示 `T` 的相应使用要求 `r` 所指向的 `MemoryView`（及其所属资源节点和必要结构前提）保持有效。多个限定合并要求；限定本身不延长生命，不授予写入或释放许可。这一机制的作用类似于 Rust 的生命周期参数，但 Flurry 直接在规格层引用具体的 `MemoryView`（经 `AsCell` 规约），因此无需额外引入无意义的生命周期泛型变量名，跨调用边界的依赖关系直接可见。

值自己拥有的内部资源（记录在**资源图**的 `owns` 边中）与外部有效性要求（记录在**依赖图**中）严格分离：
- 拥有字符分配的 `String` 移动时仅在资源图上转移 `owns` 责任，不 `kill` 堆缓冲区，因此指向 `s.buffer()` 的 `str` 视图在移动后依然有效；
- 拥有元素缓冲区的 `Vec<*i32>` 仍须暴露元素所指外部对象的依赖要求，不能因容器本身位于 `.heap` 就放行局部地址逃逸。

### 接口边界与推导边界

可达性限定的推导与显式声明遵循与[内存效果](memory-effects.md#接口边界默认规则与写法优化)一致的可见性边界：

- **包内私有函数与局部闭包**：编译器直接从函数体自动推导返回值的精确依赖关系（包含按入口条件区分的条件依赖摘要），无需手写 `&...`。
- **公开与分派接口（`pub fn`、`case def`、`trait` 接口）**：**不做基于函数体的自动推导**，接口契约必须完全由签名本身确定：
  - 返回类型未写 `&...` 限定，意味着该接口承诺返回值**不借用任何输入参数自身存储**（例如返回独立拥有的值或指向 `.constant` 的静态视图）；
  - 若函数体实际返回了依赖输入参数的具体视图（如 `pub fn longer(a: str, b: str) -> str` 或 `pub fn longest(...strs: Slice<str>) -> str`），编译器直接拒绝（`E7304`），并基于函数体分析结果给出精确的修复建议（例如提示补写为 `-> &a &b str` / `-> &strs str`）；
  - 语言**不引入**“单输入参数自动省略为 `&self` / `&arg`”的隐式规则：对于 `String.as_str(*self)`、`Vec.get_ref(*self, i)` 等从容器自身存储新借出视图／指针的方法，隐式补成 `&self` 会把依赖错误地绑到描述符槽位（`self'refcell`）而非堆缓冲区（`self.buffer()`），导致移动 `String` 时误杀视图；显式写 `-> &self.buffer() str` 简短且绝无歧义。
  - **泛型参数多态元素溯源（Parametric Element Provenance）**：当公开或分派接口的返回类型在**非指针值位置**包含不透明类型参数 `T`（例如 `Vec<T>.get(*self, i: usize) -> ?T`、`Slice<T>.get(*self, i: usize) -> ?T`、`OptionalOps<T>.unwrap_or(self, fallback: T) -> T`），且签名未显式声明参数可达性限定时，编译器按参数多态性自动将所有携带该 `T` 的输入参数槽位的**元素／值内部 provenance** 传递到返回值：
    - 若输入槽位为指针 `*Container<T>` / `*T`（如 `Vec<T>.get(*self, i)`），传递的是容器元素所携带的外部视图来源（等价于 `&self.*`），**不**绑定容器自身的堆缓冲区（因此 `v.push(...)` 扩容不会误杀已取出的 `str`，而 `s.push_str(...)` 会精准报 `E7302`）；
    - 若输入槽位为值 `?T` / `T`（如 `unwrap_or(self, fallback)`），直接传播该值的视图依赖；
    - 调用处若实例化为不含指针／视图的标量类型（如 `Vec<i32>`、`?u64`），该规则零开销跳过，不产生任何依赖边；
    - 若作者显式声明了更精确的可达性（如 `pub fn first_only<T>(a: T, b: T) -> &a T`），以显式声明为准，不再自动并入其他参数；
    - `trait` 的 `impl` 方法若未自行覆盖返回可达性限定，默认继承 `trait` 声明的返回可达性契约（例如 `VariadicCollector.variadic_collect` 的 `&args` 自动传播变参实参的元素视图来源）。

函数边界允许使用保守的要求上界：实际要求可以扩大到包含它的声明上界，但不能无依据删掉仍然需要的来源。

### 两类依赖强度与三类有效性

依赖图中的每条边记录其所需前提强度，以对接内存效果操作：

| 依赖强度 | 对应的有效性条件 | 破坏它的操作 | 后果 |
|---|---|---|---|
| `Alive` | 存储及当前生命周期世代仍存在，且位置含适当值 | `kill`（释放、重分配、离开作用域）、移出或未初始化 | 不能继续解引用或清理读取；普通标量 `write` 不破坏 `Alive` |
| `LayoutStable` | 在 `Alive` 之外，外层结构/标签布局未被整体覆写 | 对外层 `enum` 槽位执行整体 `write(v'cell)`，或破坏视图的结构不变量（如 UTF-8 边界） | 先前解构出的变体载荷指针或受约束视图失效 |
| 内容事实（事实库 $\mathcal{F}$） | 关于当前存储值的等式、范围或顺序事实成立 | 与目标不能证明分离的 `write` | 旧的等式、形状或搜索结论失效，须重新建立 |

普通标量写入保留存储世代，同时更新内容版本。而缓冲区重分配在资源图上执行 `kill(old_buffer)` 并建立新世代节点：旧视图绑定 `g0` 因而失效，重分配后新获取的视图绑定 `g1` 因而有效——即使源码表达式同为 `vec.at(0)`、物理地址恰好复用，也不会混淆或使旧视图复活。

### 依赖传播与移除

取址建立对实际目标 `MemoryView` 的要求。复制视图传播既有要求，不制造对中间视图槽位的依赖。读取后取得独立标量，不把来源槽位永久附着到标量上。

对 `Singleton`（确定单实例）精确位置的完整覆盖，在合法清理旧值后，编译器执行强更新并用新值要求替换旧要求。对 `Summary`（汇总多实例）、未知别名或部分覆盖位置，只能执行弱更新（保留并集），不足以证明旧依赖消失。

### 跨作用域交付

结果、写入外部对象的值和捕获环境，都必须在作用域退出清理（含逆序 `Drop`）之后仍满足依赖。把局部地址装进堆容器不会延长局部对象的生命；擦除类型也不会删除这项要求。

- **运行时依赖分配器的可达性返回（DR-0012 C1）**：携带 `quote .allocator: lift *A` 的容器若向外部移交由该分配器管理的裸指针（如 `Box.leak(self) -> &alloc *T`、`Box.into_raw(self) -> &alloc *T`），其返回类型必须声明 `&alloc` 可达性依赖。当 `alloc` 为全局静态 `DefaultAllocator.default` 时，返回指针归属 `.global` / `.immortal` 且可写，允许自由跨函数返回；当 `alloc` 指向局部 `ArenaAllocator`、`ScratchAllocator` 等局部分配器时，逃逸出 `alloc` 作用域在编译期以 `E7306` 拒绝。
- **分离句柄与共享堆存储容器（DR-0011）**：对于按值分裂、通过共享堆控制块通信的句柄与容器（如 `MpscSender`/`MpscReceiver`、`Oneshot*`、`Rc<Mutex<T>>`、`Arc<Mutex<T>>`），其载荷的局部视图逃逸与共享存储存活边界纳入 HO-DOSL 统一治理（见 [HO-DOSL NIR 验证方案](../proposal/0012-ho-dosl-nir-verification.md)），通过 `reach_static`（`sub_view(x'reach, .immortal)`）与共享写入口的外部逃逸契约阻止按值传入的分离句柄将短生命周期局部视图偷渡至兄弟句柄。

来源根 `.constant`、`.global`、`.immortal`、`.heap`、`.local`、`.tls`、`.external` 表示粗粒度来源类别上界（其中 `.constant ⊆ .immortal` 且 `.global ⊆ .immortal`），不证明具体堆/局部对象永远有效。不同调用的局部存储不能合并成一个全程序的 `.local` 对象。

## 常见示例

### 数值可以离开来源

~~~flurry
fn make_number() -> i32 {
    let local = 23i32;
    local
}

-- 拒绝：返回指针需要已结束的局部位置。
fn escape_address() -> *i32 {
    let local = 23i32;
    local.ref
}
~~~

### 复制视图不依赖中间变量

~~~flurry
test {
    let text = "hello".to_string();
    let view = do {
        let first = text.as_str();
        let second = first;
        second
    }
    println("{}", view);
}
~~~

两次复制都保留同一个字符目标，因此内层块结束不使它失效。

### 容器的管理存储与元素目标不同

~~~flurry
fn make_values() -> Vec<i32> {
    let values = Vec.new();
    let local = 23i32;
    values.push(local);
    values
}

-- 拒绝：堆中的元素仍保存局部地址。
fn make_addresses() -> Vec<*i32> {
    let values = Vec.new();
    let local = 23i32;
    values.push(local.ref);
    values
}
~~~

两者都可以把容器自己的缓冲区转交出去，但只有后者额外依赖即将结束的 local。

### 旧视图不能用新容量补证

~~~flurry
-- 拒绝：若 push_str 更换字符分配，old_view 的目标未获保持保证。
fn read_after_growth() {
    let text = "hello".to_string();
    let old_view = text.as_str();
    text.push_str(" more");
    println("{}", old_view);
}

fn read_current() {
    let text = "hello".to_string();
    text.push_str(" more");
    let current = text.as_str();
    println("{}", current);
}
~~~

read_current 在更新后取得实际当前视图。判断是否扩容必须依据实现契约及入口状态，不能从操作后的长度或容量反推旧分配未被替换。

### 返回依赖的公开接口与精确引导

~~~flurry
-- 拒绝：pub fn 不做函数体自动推导，未写 &... 表示无输入视图依赖。
-- 编译器诊断提示补全为 `-> &a &b str`。
pub fn longer_missing(a: str, b: str) -> str {
    if a.len() > b.len() { a } else { b }
}

-- 接受：a、b 经 str 的 AsCell 规约到各自字符缓冲区，无需声明额外泛型变量。
pub fn longer(a: str, b: str) -> &a &b str {
    if a.len() > b.len() {
        a
    } else {
        b
    }
}
~~~

`a.len()` 与 `b.len()` 仅读取 callee 局部描述符槽，不访问外部字符缓冲区，因此 `longer` 本身无需 `read(a)` / `read(b)` 足迹。接口用 `&a &b str`（或 `&(a, b) str`）保守表达返回值依赖两个输入字符区域的并集，既保持公开契约的 SemVer 稳定，也无需声明类似 `R1: Type.vars.ReachSet` 的泛型样板。对于包内私有辅助函数，省略 `&a &b` 时编译器可自动从函数体推导该依赖（甚至保留按长度条件区分的精确摘要）。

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
    -- println("{}", p.*); -- 拒绝：旧 .num 变体载荷已因整体覆写 v 失效
}
~~~

无论覆写的新值属于哪个变体，对整个枚举位置赋值都产生 `write(v'cell)`，直接使先前解构出的载荷指针失效；相对地，对普通标量 `var x = 42i32` 覆写 `x = 99i32` 只撤销内容事实，不破坏 `x.ref` 的 `Alive` 资格。

## 与 Rust / Zig / C / C++ 的关键差异

Rust lifetime 与引用规则是表达来源生命约束的对应物；Flurry 用显式 `MemoryView`（经 `AsCell` 规约）取代抽象生命周期参数 `'a`，并用两张图上的具体内存效果说明内容修改、结构覆写、目标终结和可保持关系。[Rust 引用](https://doc.rust-lang.org/reference/types/pointer.html)

C/C++ 可通过 owner、句柄和显式约定表达来源，但普通裸指针类型不会自动传递这些证明义务。Zig 同样可用 allocator 与对象约定管理来源；`&r T` 将要求显式交给跨边界检查。

## 运行时实现设计引导

静态依赖不要求每份指针都携带一张依赖表。无法静态消除的检查按具体协议保留，例如句柄世代、访问租约或容器状态。

动态检查成功只发布其实际验证的事实。仅观察一次"地址仍相同"，不足以证明对象世代未改变，更不足以阻止稍后的并发终结。

## 编译器实现引导

编译器分别维护资源图 $G_R$ 与依赖图 $G_D$，视图身份由 `(InstanceId/AllocId, GenId, Path/Interval)` 或抽象符号项 `ViewTerm` 标识，附带 `Singleton | Summary` 基数与诊断用 `provenance`；内容事实另存于事实库 $\mathcal{F}$ 并带内容版本，不揉入视图身份。

- 取址：在 $G_D$ 建立指向当前 `MemoryView` 及其世代的边（普通槽为 `Alive`，枚举载荷为 `LayoutStable`）。
- Copy：传播目标边，不依赖中间槽位，不复制 `owns`。
- move：在 $G_R$ 迁移 `owns`、在 $G_D$ 迁移依赖边，更新源槽为 `MovedOut`，不 `kill` 底层堆分配。
- write：对 `Singleton` 执行强更新（`Summary`/别名执行弱更新）；查反向索引失效重叠内容事实与受影响的 `LayoutStable` 边。
- kill：在 $G_R$ 终结资源节点及其 `contains` 子树，使 $G_D$ 中指向它们的边失效，不沿依赖图递归析构。
- 出口：先按逆序执行剩余局部资源的 `Drop`，再核验所有返回值、外部写入与逃逸捕获在 $G_D$ 中的全部目标仍为 `Alive`。

编译器按顶层资源节点建立反向依赖索引，避免每次写入扫描全部值。循环分配采用 1-step recency abstraction（本次迭代 `Singleton` + 历史迭代 `Summary`）；汇总精度不足时保留保守上界与具体残余义务，绝不借归并对象制造虚假有效性。
