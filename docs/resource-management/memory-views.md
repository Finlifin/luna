# 内存视图

## Intro

容器描述符、它指向的缓冲区和其中一个元素，是三个不同的访问目标。给它们分别命名，才能说明"更新这个字段不会影响那个视图"。

内存视图描述区域，不执行一次内存读取，也不会单凭一个名字授予访问资格。

## 语法

区域描述处于规格层，由统一后缀 take-view 原语、`AsCell` 协议以及 `spec fn` 统一构成：

~~~text
cell_view -> expr'cell
refcell_view -> expr'refcell ( '(' expr ')' )?
reach_view -> expr'reach
call_view -> application'call_view
projection -> expr.id
index_application -> expr[expr]
dereference -> expr.*
read_footprint -> read(expr*)
write_footprint -> write(expr*)
~~~

- `place'cell`：取可寻址位置（变量、静态量、字段等）自身的单个存储槽位，类型为 `verification.MemoryView`。纯右值临时表达式不可取 `'cell`。
- `ptr'refcell` / `ptr'refcell(index)` / `ptr'refcell(begin..end)`：从原始指针出发，描述其所指分配中的单个或多个连续元素区域，类型为 `verification.MemoryView`。`'refcell` 与 `'cell` 的核心差异在于 `'refcell` 可以描述不止一个元素。
- `value'reach`：投影值 `value` 携带的外部可达性依赖视图并集（不含 `value` 自身的存储槽位），类型为 `verification.MemoryView`。已证不含外部依赖的标量/纯值化简为 `empty_view()`；未知来源的不透明泛型、指针或回调保持抽象 `Reach(value)`，绝不静默当空集。
- `f(a1, ...)'call_view`：在规格上下文中投影调用表达式 `f(a1, ...)` 返回值的外部可达性视图，类型为 `verification.MemoryView`。内部调用走正常调用类型检查，不执行运行时调用，也不消耗仿射实参。
- 自定义容器通过 `spec fn` 暴露具名视图（例如 `header`、`buffer`、`at_view`、`sub_view`），并可按需实现 `AsCell` 协议决定该类型在规格上下文中的默认视图。

## 正式定义

### `AsCell` 协议与默认目标

`verification`（由默认 `verification.prelude` 导出）定义 `AsCell` 协议，将“某类型作为内存效果操作数或可达性限定时默认指向哪一块区域”的选择权交给类型本身：

~~~flurry
pub trait AsCell {
    spec fn as_cell(self) -> verification.MemoryView;
}

impl AsCell for verification.MemoryView {
    spec fn as_cell(self) -> verification.MemoryView = self
}

impl AsCell for *T where T {
    spec fn as_cell(self) -> verification.MemoryView = self'refcell
}

impl AsCell for Slice<T> where T {
    spec fn as_cell(self) -> verification.MemoryView = self.data'refcell(0..self.len)
}
~~~

- `spec fn` 属于规格层，不产生 runtime 执行，也不受仿射资源消耗限制。
- 在明确目标类型为 `verification.MemoryView` 的规格上下文中（例如 `read(e)`、`write(e)`、`&e T`），编译器按[接收者适配与隐式转换](../type/receiver-adaptation.md#ascell-目标引导适配)执行单步最浅层 `AsCell` 适配。
- **未实现 `AsCell` 的类型不默认退化为 `'cell`**，必须显式写作 `e'cell` 或调用具名 `spec fn` 视图。
  - 例如 `static var counter: u32 = 0` 的类型 `u32` 未实现 `AsCell`，不能写 `write(counter)`，必须显式写 `write(counter'cell)`（且对 `static var` 的实际读写须在 `unsafe` 中完成）。
  - `static var global_ptr: *i32` 的类型 `*i32` 实现了 `AsCell`，因此 `write(global_ptr)` 指写入目标 `i32`（`global_ptr'refcell`）；若要修改该静态指针变量槽位本身，必须显式写 `write(global_ptr'cell)`。
  - `Vec<T>`、`String` 等同时包含描述符与独立堆分配的拥有型容器刻意不实现 `AsCell`，从而防止将描述符槽位与堆缓冲区混淆；而在 `*Vec<T>` 方法上，`self` 命中 `*T` 的 `AsCell` 自然指向描述符本身（`self'refcell`），堆缓冲区则通过 `self.buffer()` 等具名 `spec fn` 显式指代。

### 目标身份与两层表示

`MemoryView` 是连接资源图与依赖图的区域地址标签。**状态与内容事实（`alive`、`initialized`、`valid_type`、当前存储值等）附着在视图身份之上，而不揉入视图身份本身**——普通标量写入改变内容事实，但不改变同一存储槽位的 `MemoryView` 身份。

视图身份在分析中具有两层形态，共享同一套集合代数（相等 `=`、包含 `⊆`、分离 `⊥`、并集 `∪`、空集 `∅`）：

1. **具体基底（Grounded Region）**：三元组 $R = (\rho,\ g,\ \pi)$，其中：
   - $\rho$（`InstanceId` / `AllocId`）：具体存储或分配实例（静态槽、某次作用域进入的栈槽、某次堆分配实例或调用方传入的符号分配）；
   - $g$（`GenId`）：生命周期世代，用于区分 `kill` 后的同址复用（如 `realloc`、释放再分配、循环重入）；
   - $\pi$（`Path` / `Interval`）：该 $(\rho, g)$ 内的字段/变体布局路径或元素区间 `[a..b)`，其中的动态索引取建立时刻的符号快照值。
   - 在具体基底上，身份是**外延的**：只要覆盖同一块 $(\rho, g, \pi)$，不论通过哪个别名指针或辅助 `spec fn` 构造，均表示同一区域。
2. **抽象符号视图（Abstract View）**：跨过私有字段封装或泛型 trait 边界时，视图停止展开，保持为带快照的符号项 $\text{ViewTerm}(\text{spec\_fn},\ \text{recv}@\sigma_0,\ \text{args}@\sigma_0)$（如 `vec.buffer()`、`map.node_value(key)`），其 `⊆`、`⊥` 与包含层级由接口公开的 `lemma` 或编译该类型时验证导出的关系摘要提供。
   - 粗粒度来源根（`.constant`、`.global`、`.immortal`、`.heap`、`.local`、`.tls`、`.external`）是各自来源分类上的顶元上界，其中 `.constant ⊆ .immortal` 且 `.global ⊆ .immortal`（`.immortal` 表示独立于当前栈帧、程序生命期存活的根上界；禁止使用关键字 `.static`）。
   - 验证器以统一的多项式时间关系闭包求解 `sub_view(a, b)`（$a \subseteq b$，自反、传递、并集与根格闭包）与 `separated(a, b)`（$a \perp b$，对称、空视图律及向下单调律 $a \subseteq a' \land b \subseteq b' \land a' \perp b' \Rightarrow a \perp b$）。

每个视图身份还携带**基数标记**与**源码出处**：
- **Singleton vs Summary**：`Singleton` 表示确定对应运行时恰好一个具体实例，允许强更新与精确所有权转移；`Summary` 表示可能汇总多个动态实例（如循环历史分配或全元素集合），写入只能弱更新（合并依赖）。
- **Provenance（源码出处）**：记录该视图在源码中的构造表达式与位置，仅服务于错误诊断，不参与外延等价判定。

编译器严格区分存放指针的槽位、指针所指分配及分配中的子区间。读取描述符字段不等于读取全部元素；修改索引结构也不必然搬动独立节点。

### 分离性与封装边界

区域分离必须有对象身份、布局或区间证据。可使用的依据包括：

- 已证明互不重叠的结构字段；
- 同一有效数组中的不相交元素或区间；
- 已核验契约交付的独立分配或稳定节点。

不同字段名不保证 union 成员分离；不同 key 不自动证明两个查找结果位于不同存储。零大小布局、共享位域或重叠表示也不能只用数值地址不等来判断。

区间采用半开边界时，分割点可以位于任一端；空区间不包含可解引用元素。逻辑元素区间到字节区间的映射，还须保证尺寸、对齐和地址运算合法。

`spec fn` 的展开遵循**可见性/封装边界**：在结构体私有字段可见的模块内，`spec fn` 自动展开为具体 `'cell` / `'refcell` 基底以核验实现与导出关系；跨过封装边界或泛型 trait 边界时停止展开，避免内部布局调整破坏下游验证稳定性。

### 快照位置

`requires` 与 `outcomes` 效果足迹中的选择器按调用入口快照 $\sigma_0$ 解释。`ensures` 使用对应出口状态 $\sigma_1$，`'old` 显式指向入口值。结果区域在实际返回分支交付时绑定；没有结果的分支不凭空求值结果选择器。

因此，追加元素的写入位置可以是入口长度处（如 `self.at_view(self.length())`），而不是把调用后的长度重新代入同一个表达式。已返回视图也不因下一次调用改变容器而重新解释——例如在 `vec.push` 扩容前后两次调用 `vec.at(0)`，分别绑定旧世代 `g0` 与新世代 `g1`，互不混淆。

### 自定义视图的保证

视图接口可以隐藏物理偏移，公开用户需要的字段、元素或区间关系。实现必须证明这些关系成立；声明一个名为 `buffer` 的 `spec fn`，不足以证明地址稳定或不与其他视图重叠。

构造描述本身处于规格层，动态索引作为符号参与。为实际执行生成的寻址、读取或检查仍按运行时行为核验，不借视图构造隐藏任意副作用。

## 常见示例

### 精确字段足迹跨过调用边界

~~~flurry
struct Counters {
    left: i32,
    right: i32,

    pub fn clear_right(*self)
    where outcomes write(self.right)
    {
        self.right.* = 0;
    }
}

fn preserve_left(counters: *Counters) -> i32 {
    let left = counters.left;
    counters.clear_right();
    left.*
}
~~~

`self.right` 类型为 `*i32`，经 `*T` 的 `AsCell` 目标引导适配得到 `self.right'refcell`。调用方根据字段布局及 `clear_right` 的足迹保留 `left`，不需要展开方法实现。把声明扩大为整个对象的任意修改，会失去这份精度。

### 指针槽位与容器视图的精确区分

~~~flurry
static var total: i32 = 0;
static var target_ptr: *i32 = total.ref;

pub unsafe fn bump_total()
where outcomes read(total'cell) and write(total'cell)
{
    total += 1;
}

pub unsafe fn write_through_global()
where outcomes read(target_ptr'cell) and write(target_ptr)
{
    target_ptr.* = 9;
}
~~~

`i32` 未实现 `AsCell`，因此 `total` 必须显式写 `total'cell`；`target_ptr` 类型为 `*i32`，`write(target_ptr)` 走 `AsCell` 指代其目标 `i32`（`target_ptr'refcell`），而读取全局指针变量槽位本身须显式写 `read(target_ptr'cell)`。

### 动态下标需要明确的关系

~~~flurry
pub fn write_distinct(values: *Array<i32, n>, first: usize, second: usize) -> i32
where n: usize,
    requires first < n and second < n and first != second,
    outcomes write(values.*[first]'cell) and write(values.*[second]'cell)
        and read(values.*[first]'cell)
{
    values.*[first] = 11;
    values.*[second] = 22;
    values.*[first]
}
~~~

由 `i32` 布局、合法下标和不等条件，最终读取为 `11`。如果不要求下标不同，顺序执行仍可合法，但编译器不能保证结果总是 `11`。

### 已取得的指针不跟随索引变量

~~~flurry
test {
    var values: Array<i32, 2> = [3, 5];
    var index = 0usize;
    let selected = values[index].ref;
    index = 1usize;
    values[index] = 9;
    println("{}", selected.*);
}
~~~

输出 `3`。`selected` 已绑定第一个元素，而非一个以后反复读取 `index` 的延迟选择器。

## 与 Rust / Zig / C / C++ 的关键差异

Rust 有字段分离和切片分割 API，可用实际接口取得不重叠区域；Flurry 用区域足迹将相应保持关系带过一般调用边界。[Rust 字段与切片分离](https://doc.rust-lang.org/nomicon/borrow-splitting.html)

C 的 `restrict` 是另一种访问约束承诺，不能从两个普通指针或两个字段名自动得到。C++ 的 span 与 Zig 的 slice 描述连续范围，但一个范围描述本身不等于它与另一范围不重叠的证据。

## 运行时实现设计引导

编译期区域描述可以降为普通偏移和长度计算。需要运行检查时，实现先验证索引、容量、溢出和目标有效性，再形成可使用地址。

范围检查不能先执行可能溢出的地址加法，再把溢出后的数值拿来证明安全。空区间允许作为描述存在，但不得通过首元素解引用来构造它。

## 编译器实现引导

编译器将视图规范化为分析记录：

~~~text
ViewIdentity =
  Grounded(instance_id, gen_id, path_or_interval)
  | Reach(value)
  | Symbolic(spec_fn, receiver_at_snapshot, args_at_snapshot)
  | CallView(call_site)
  | Union(ViewIdentity*) | Empty | RootTop(root_kind)

ViewRecord = (ViewIdentity, cardinality: Singleton | Summary, provenance)
~~~

1. 在规格上下文目标类型为 `verification.MemoryView` 时，执行单步最浅层 `AsCell` 适配，拒绝缺少 `AsCell` 实现且未显式标注 `'cell` 的表达式。
2. 按可见性/封装边界决定将 `spec fn` 展开为具体基底，还是保留为抽象符号视图。
3. 在正确的入口或出口快照中固定相关实例身份、世代和符号索引值，避免后续重新绑定；不把内容事实揉入身份。
4. 用外延身份区分、布局路径、区间关系及已交付 `lemma` 证明包含或分离。
5. 对 `Summary` 与未知重叠保守合并影响；仅对 `Singleton` 精确位置执行强更新。
6. 报诊断时沿 `provenance` 回溯源码表达式与构造行号，不直接向用户暴露内部编号。
