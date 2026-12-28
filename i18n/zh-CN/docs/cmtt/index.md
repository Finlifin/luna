# CMTT：带上下文的代码生成

**语言：** [English](../../../../docs/cmtt/index.md) · 简体中文

## 当前实现边界

> 本节如实记录当前 `luna` 编译器在 CMTT（Contextual Modal Type Theory，上下文模态类型论）代码生成子系统中已接通的能力、已纳入源码回归的行为边界以及尚未实现的部分。本节用于界定工程交付进度，**不缩减**下文“正式定义”章节所确立的完整语言契约。

### 局部表达式代码、绑定身份与整体别名

当前 `luna` 已完整接通局部 `const` 表达式代码的解析、类型检查、卫生接入（hygienic splicing）、IIR 实例化与参考解释执行。这一基础路径覆盖了 CMTT 表达式代码的核心生命周期：

1. **绑定身份保留**：在表达式 quote（`'(...)`）中引用外层已解析的 runtime 绑定时，代码值保存的是该绑定的稳定声明身份，而非源码标识符的词法文本；后续作用域内的同名遮蔽不会篡改已构造代码的引用目标。
2. **上下文推导与显式接口**：既允许编译器从 quote 主体引用的外部绑定自动推导上下文，也允许通过显式上下文模态类型 `< Ψ |- T >` 声明虚拟的 runtime 输入端口。
3. **默认对应与显式同时替换**：支持默认绑定对应、构造时通过 `'[port = local](...)` 暴露可重绑定端口、接入时通过 `~[port = target]<code>` 执行同时替换（simultaneous substitution），以及代码别名、编译时条件选择和单洞（single-hole）组合。这些规则均已进入实际源码测试。

#### 丢弃绑定与整体别名（`_` 与 `as`）

代码值绑定支持 `_` 丢弃模式和 `as` 整体别名，无需为代码值构造任何 runtime 表示：

```flurry
fn same(flag: bool) -> bool {
    const _ = '(not flag);
    const (_ as first) as second: <x: bool |- bool> = '(x);
    ~[x = flag]<first> == ~[x = flag]<second>
}
```

关于代码值整体绑定的语义边界如下：

- **丢弃不跳过检查与生成**：`const _ = ...` 仅省略在当前作用域中保留该代码值的具名绑定，仍然完整执行右侧生成器调用、检查其前置/后置契约以及所声明的代码接口；但被引用（quoted）的 runtime 主体本身不会因丢弃而被提前执行。
- **多重别名共享代码见证**：`const (_ as first) as second` 使 `first` 与 `second` 保留同一份代码结构及相同的上下文证据，两者可独立用于后续的 splice 或传参。
- **可变别名与不可变别名的区分**：在生成器内部，`var first as second = '(false)` 会创建两个彼此独立的可重新赋值绑定，随后对 `first` 执行整值赋值不会改写 `second` 所保存的代码值；而 `let` 与局部 `const` 创建的别名依然不可重新赋值。
- **不开放代码解构或语法反射**：代码值绑定仅支持整体绑定、丢弃与整体别名，不提供把 `< Ψ |- T >` 解构为内部 AST 节点或对代码结构做模式匹配的反射能力。

| 绑定形式 | 是否执行右侧生成器 | 是否执行 quoted 主体 | 后续是否可重新赋值 | 别名间写操作是否相互影响 |
| --- | --- | --- | --- | --- |
| `const _ = expr;` | 是（含契约与接口检查） | 否 | 不适用（无绑定名） | 不适用 |
| `const a as b = expr;` | 是 | 否 | 否 | 不可写 |
| `let a as b = expr;`（生成器内） | 是 | 否 | 否 | 不可写 |
| `var a as b = expr;`（生成器内） | 是 | 否 | 是 | 否（各自独立保存代码值） |

#### 卫生绑定与遮蔽隔离示例

```flurry
fn selected(value: bool) -> bool {
    const original: < input: bool |- bool > = '(input);
    const combined = '(not ~[input = value]<original>);
    let value = false;
    not ~<combined>
}
```

调用 `selected(true)` 返回 `true`，逐步推演如下：

1. `original` 声明了一个显式虚拟端口 `input: bool`，其主体仅为 `input`。
2. 构造 `combined` 时，`~[input = value]<original>` 将虚拟端口 `input` 绑定到当前作用域中的函数形参 `value`（此时它被固定为 `combined` 对外层形参的依赖）。代码构造本身既不读取也不消费该形参。
3. `let value = false;` 引入了一个同名的新局部绑定，但它不会改变 `combined` 已经记录的原形参身份。
4. 在 `not ~<combined>` 接入时，`combined` 展开为对原形参 `value` 的取反，再经外层 `not` 还原为 `true`。

每次 splice 接入都会为代码主体内部新建的局部变量分配彼此独立的内部身份和展开源码位置，生成后的程序随后完整进入常规的移动、清理（`Drop`）、效应（effect）及执行阶段检查。

**常见拒绝场景（不可借遮蔽劫持固定依赖）**：若开发者在 `let value = false;` 之后期望 `~<combined>` 读取新局部 `false`，则违背卫生规则；若试图以 `~[value = other]<combined>` 强行把已固定捕获的外层形参 `value` 当作自由端口重绑定，编译器也会直接拒绝——只有构造时显式开放的接口端口才允许在接入时重定向。

---

### `comptime fn` 生成器基础与纯性边界

显式 `comptime fn`（可选带 `pure` 修饰）已经能够接收完成的 comptime 数据以及具有具体接口的表达式代码参数，经过组合后返回新的表达式代码：

- **支持的完成数据域**：标量（`bool`、`char`、整数等）、`Type`、`Tuple`、匿名记录以及 `struct`/`enum` 名义值。所有聚合均保留完整的名义类型身份，且 `Tuple` 始终保留其集中绑定的 normal-form 头，不退化为无名结构元组。
- **生成器基础控制与求值**：支持不可变局部绑定、直接返回和条件表达式；数据参数经既有 comptime invocation 路径求值并冻结为不可变快照，代码参数则携带并传递上下文见证。

```flurry
pure comptime fn invert(code: < x: bool |- bool >) -> < x: bool |- bool > {
    '(not ~<code>)
}

fn twice(value: bool) -> bool {
    const original: < x: bool |- bool > = '(x);
    const generated = invert(invert(original));
    ~[x = value]<generated>
}
```

`twice(true)` 返回 `true`。生成器 `invert` 的两次调用均在编译时完成，每次调用各自满足单洞约束，最终生成的 runtime 表达式等价于 `not (not value)`，并继续接受移动、清理及效应检查。

定义检查与接口适配遵循以下硬性边界：

1. **未调用即检查**：即使某个生成器在当前包中从未被调用，编译器依然在定义阶段完整检查其签名、默认值与函数体——包括条件分支中所有未选中的分支。
2. **递归预算约束**：递归构造代码消耗统一的编译时构造预算，超出预算时立即中止生成并报错，不产出半成品代码。
3. **兼容接口重标注**：已有代码值可以被重新标注为与之兼容的上下文接口，其中端口的一致改名保留原有绑定对应；但**固定外部依赖不能借重新标注被伪装成可任意替换的自由端口**。

#### 非 `pure` 生成器与纯性语义

代码生成器**不要求**必须标记为 `pure`。普通的 `comptime fn` 同样可以作为代码生成器，调用同阶段的数据辅助函数、通过局部 `var` 或 `self` 值引用更新自身编译时数据状态、计算默认参数并验证程序契约：

```flurry
comptime fn opposite(value: bool) -> bool { not value }

comptime fn build_opposite(value: bool) -> < |- bool > {
    let result = opposite(value);
    '(result)
}

fn generated() -> bool {
    const code = build_opposite(false);
    ~<code>
}
```

关于 `pure` 与普通 `comptime fn` 的精确语义分界：

- `pure` 继续严格按照[编译期纯性与范式规则](../comptime/purity-and-normal-form.md)作为可信的纯性承诺处理（例如用于类型位置或范式头构造）；编译器不能把“未标注 `pure`”当作拒绝代码生成的理由。
- 定义检查阶段不会实际执行生成器主体；每次实际代码构造调用都必须完成输入数据求值与代码结果交付，并严格遵守阶段边界、程序契约与构造预算。
- **去掉 `pure` 不会放宽阶段隔离**：非 `pure` 生成器同样不得读取 quoted runtime 上下文中的值、不得开放 runtime 函数调用，也不会把 `quote fn` 变成 `comptime fn`。
- 生成器方法统一遵循 comptime `self` 值引用语义（无源语言指针类型）。

---

### 生成器回调、函数声明身份与闭包快照边界

生成器不仅能操作普通标量与聚合数据，还能将 `comptime` 函数、`runtime` 函数声明身份以及显式声明捕获环境的 `comptime` 闭包作为数据在编译时传递与组合。

#### Comptime 函数回调与 Runtime 函数声明身份

生成器可以接收 `comptime` 函数作为数据回调，涵盖已命名函数、显式泛型实例以及无捕获 lambda：

```flurry
comptime fn invert(value: bool) -> bool { not value }

comptime fn build_with(
    action: comptime fn(bool) -> bool,
    value: bool,
) -> < |- bool > {
    let result = action(value);
    '(result)
}

fn generated_callback() -> bool {
    const code = build_with(invert, false);
    ~<code>
}
```

不同函数值在生成器数据边界上的表示与许可矩阵如下：

| 传入的函数/闭包类别 | 保存的内部证据 | 生成器内直接调用 | 放入返回 quote 供 runtime 调用 | 关键边界约束 |
| --- | --- | --- | --- | --- |
| 已命名 `comptime fn` / 显式泛型实例 | 声明身份 + 实例实参 | 允许 | 禁止（阶段错误） | 不序列化活动捕获图；执行时保留契约与阶段检查 |
| 无捕获 `comptime` lambda | 已检查的函数体 | 允许 | 禁止（阶段错误） | 不携带外部活动槽位 |
| 显式环境 `comptime` 闭包 | 已检查主体 + 快照验证的拥有型捕获环境 | 允许 | 禁止（阶段错误） | 可修改自身拥有型捕获；禁止活动值引用或循环捕获图 |
| 已命名 `runtime fn` / 静态 trait 方法（含泛型实例） | 声明身份 + 经域检查的实例参数 | 禁止（阶段错误） | 允许 | 保留原函数前置契约与调用阶段检查，不降格为标量 normal term |

细节规则：

- **comptime 无指针原则**：comptime 阶段不存在源语言指针类型；需要就地更新调用方数据时使用 comptime 方法的 `self` 值引用语义，活动值引用不能冻结为代码常量或运行时结果。
- **普通数据路由转发**：普通数据运算、默认参数表达式与 `implicit` 具名供应均可透明转发回调；执行回调时完整保留其程序契约与 comptime 阶段检查。
- **聚合递归保存回调**：结构元组、匿名记录、结构体、枚举和 newtype 均可以递归保存无捕获 comptime 回调，各字段独立经过生成器数据重建边界。结构体和枚举按已实例化的字段布局重建，newtype 按其底层表示类型重建，并保留各自的名义类型身份。这一能力**不改变** quoted-code 接口的 rank-1 限制。

下面示例展示在编译期选择 runtime 函数身份，而将实际调用留在返回的 runtime 代码内部：

```flurry
fn invert(value: bool) -> bool { not value }

comptime fn emit(action: fn(bool) -> bool) -> < |- bool > {
    '(action(false))
}

fn run() -> bool {
    const code = emit(invert);
    ~<code>
}
```

函数声明身份的重建规则非常严格：

1. 重建过程保留完整的声明来源与全部实例实参，绝不把函数身份压缩成普通标量 normal term。
2. 函数的调用阶段与 `requires`/`ensures` 契约仍由目标位置的正常检查保证；不能通过把函数身份绕道传给生成器来抹去前置条件。
3. **隐藏值子句域检查**：接收函数身份时，即使某个值子句未直接出现在普通运行期函数签名中，也必须检查其声明域是否合法；若值域依赖前序 `Type` 输入，则必须先完成类型替换再检查该域。把函数身份放进元组、记录等聚合中同样不能免除这一步。静态 trait 方法身份遵循完全相同的规则。

#### 值子句组装结构数据作为函数实例参数

生成器的值子句可以先构造结构化数据，再将该数据作为泛型 runtime 函数的实例参数传递给其他生成器：

```flurry
struct Config { enabled: bool }

comptime fn config(enabled: bool) -> Config { Config { enabled: enabled } }

fn apply(value: bool) -> bool where config: Config {
    if config.enabled { not value } else { value }
}

comptime fn configured() -> < |- bool > where enabled: bool {
    emit(apply<config(enabled)>)
}

fn configured_result() -> bool {
    const yes = configured<true>();
    const no = configured<false>();
    ~<yes> and not ~<no>
}
```

规则要点：

- 定义检查阶段保留当前值子句 `enabled` 的抽象符号身份，不会为了组装 `Config` 结构体而强行读取尚未具现化的参数值。
- 实际调用 `configured<true>()` 与 `configured<false>()` 时，分别使用本次实例化的具体值执行 `config(enabled)` 并生成对应的 `apply` 实例身份。
- 该规则同样适用于嵌套结构体、枚举载荷以及经只读 comptime 闭包转交的函数身份。用于构造实例参数的构造函数必须属于 comptime 阶段并满足自身契约；保留符号输入不授权生成器在定义期对未知值执行条件分支判断。

#### 只读 Comptime 闭包捕获函数身份与名义索引值

只读 comptime 闭包可以捕获 runtime 函数声明身份并将其转交给生成器。捕获检查器递归遍历嵌套闭包，完整保留函数实例及静态 trait 方法身份，并验证所有实例输入均已完成或合法地落在获准的 `Type` 参数作用域内：

```flurry
typealias Selector = %{action: fn(bool) -> bool}
    comptime fn() -> fn(bool) -> bool;

comptime fn make_selector(action: fn(bool) -> bool) -> Selector {
    || action
}

comptime fn emit_selected(select: Selector) -> < |- bool > {
    let action = select();
    '(action(false))
}

fn selected_result() -> bool {
    const code = emit_selected(make_selector(invert));
    ~<code>
}
```

这里仅在 comptime 阶段调用 `select()` 来取出 runtime 函数身份，真正的 `action(false)` 调用仍留在生成的 runtime 代码中。若 `select` 的闭包体试图在 comptime 直接调用 `action`，阶段检查会立即拒绝。此外，这一机制不会把 comptime 中构造的普通 lambda 伪装成 runtime 闭包；捕获图中的活动指针、未获许可的可变捕获状态以及未完成的实例参数仍严格受快照边界约束。

只读捕获的名义值同样完整保留其 `Type` 参数与值索引参数。例如 `Flag<true>` 中的 `true` 是布尔值索引，编译器必须按值参数语义保存它，不能误将其按 `Type` 参数冻结：

```flurry
struct Flag where enabled: bool { value: bool }

typealias Reader = %{data: Flag<true>} comptime fn() -> bool;

comptime fn make_reader() -> Reader {
    let data = Flag<true> { value: true };
    || data.value
}

comptime fn emit_reader(read: Reader) -> < |- bool > {
    let value = read();
    '(value)
}

fn reader_result() -> bool { ~<emit_reader(make_reader())> }
```

该规则统一覆盖 `enum`、混合 `Type`/值参数以及结构化值索引。函数身份本身也可携带 `Config { ... }` 一类结构化实例参数；实例形成严格按声明域与名义布局检查字段类型、字段数量和定宽数值范围。快照检查仅负责确认已通过域检查的输入具备稳定表示，不重新执行参数计算，也不改变其名义类型身份。

#### 名义配置对象中的回调与显式捕获环境

回调可以直接嵌入到名义配置对象（`struct`/`enum`）中，作为结构化生成方案的一部分：

```flurry
struct Action { callback: comptime fn(bool) -> bool }
enum Choice { none, some(Action) }

comptime fn invert(value: bool) -> bool { not value }

comptime fn configured(choice: Choice) -> < |- bool > {
    let result = choice match {
        .some(action) => action.callback(false),
        .none => false,
    };
    '(result)
}

fn configured_result() -> bool {
    const code = configured(Choice.some(Action { callback: invert }));
    ~<code>
}
```

边界限制：

- 包含 `comptime` 回调的名义类型属于纯编译期配置载体，**不得**作为 quoted runtime 代码的上下文接口或结果类型进入目标程序。
- 将回调包装进结构体或枚举并不能隐藏非法指针或不受支持的可变捕获状态；快照验证器会递归穿透名义包装检查每一层字段。
- 在配置对象中保存 runtime 函数身份仅保存其声明标识，不会改变该函数的执行阶段。

凡是带有捕获环境的闭包，必须在闭包类型中通过 `%{ ... }` 显式声明捕获环境；不允许把带有非空环境的闭包直接当作无捕获函数类型 `comptime fn(...) -> ...` 传入：

```flurry
typealias Reader = %{flag: bool} comptime fn() -> bool;

comptime fn make_reader(flag: bool) -> Reader { || flag }

comptime fn read_twice(action: Reader) -> < |- bool > {
    let first = action();
    let second = action();
    '(first and second)
}

fn captured_result() -> bool {
    const yes = read_twice(make_reader(true));
    const no = read_twice(make_reader(false));
    ~<yes> and not ~<no>
}
```

#### 拥有型可变捕获的快照共享与隔离规则

生成器在重建闭包回调前会递归验证全部捕获数据与闭包主体：

1. **支持递归快照的类型**：标量、元组、匿名记录、结构体、枚举、newtype 以及嵌套回调；名义类型实参按当前 `Type` 作用域验证，字段递归检查，泛型布局与枚举变体身份均由重建路径完整保留。回调既可放入名义包装，也可捕获名义对象。
2. **转发不回溯原变量**：捕获的只读回调在跨函数转发时直接沿用已冻结的快照数据，不会重新回到创建处的外部变量取值。
3. **拥有型可变捕获与图内共享**：拥有型捕获允许被闭包自身修改。在**同一快照（或同一次生成 invocation）**内被重复引用的同一个闭包节点保持共享身份，连续调用观察的是同一份私有环境的演进；而跨独立常量物化建立的新快照各自从保存时的当前值起步，彼此状态完全隔离。
4. **与 `self` 值引用的交互**：闭包主体内通过 comptime `self` 值引用修改被捕获对象遵循上述同一状态规则，但活动值引用不得随捕获逃逸。**循环捕获图目前仍未支持**。

```flurry
typealias Toggle = %{flag: bool} comptime fn() -> bool;

comptime fn make_toggle() -> Toggle {
    var flag = false;
    || { flag = not flag; flag }
}

comptime fn build(action: Toggle) -> < |- bool > {
    let first = action();
    let second = action();
    '(first and not second)
}

fn run() -> bool {
    ~<build(make_toggle())>
}
```

上例中，两次 `action()` 调用依次翻转同一闭包的私有拥有型状态 `flag`（先后产出 `true` 与 `false`），它并不借用创建函数 `make_toggle` 栈帧上的存储。若同一次生成过程把该闭包继续转发给另一个生成器，编译器必须保留该闭包的节点身份与当前环境状态，不得在传参时重新构造快照而丢失已发生的更新；聚合体内部重复引用同一闭包时亦遵循相同原则。只有跨越独立常量物化边界时，才会建立新的快照边界。同一聚合体还可以同时携带 runtime 函数实例或静态 trait 方法的声明身份，其实际调用仍受执行阶段检查约束。

带有泛型名义对象的闭包工厂同样保留完整的泛型字段类型：

```flurry
struct Box where T { value: T }

comptime fn make_box_reader(value: T)
    -> %{data: Box<T>} comptime fn() -> T
where T
{
    let data = Box<T> { value: value };
    || data.value
}

comptime fn read_box(action: %{data: Box<T>} comptime fn() -> T)
    -> < |- T >
where T
{
    let value = action();
    '(value)
}

fn boxed_result() -> bool {
    const code = read_box(make_box_reader(true));
    ~<code>
}
```

**嵌套名义对象不得隐藏非法捕获**：即使外层只读闭包仅读取某个名义字段，快照验证器仍会深入检查该字段内部保存的所有嵌套回调。一旦嵌套回调包含非法指针或违反当前只读快照边界的状态修改，整个捕获图都会被拒绝。

---

### `lambda` 回调参数、部分函数上下文与参数类型预检

#### `lambda` 标记、tactic lambda 与尾随 `do`

标记为 `lambda` 的 `comptime` 回调参数直接复用常规函数的 tactic lambda 与尾随 `do`（post `do`）调用路由，允许使用 `_0`、`_1` 等隐式参数占位符：

```flurry
comptime fn build_with(
    value: bool,
    lambda action: comptime fn(bool) -> bool,
) -> < |- bool > {
    let result = action(value);
    '(result)
}

fn generated_tactic() -> bool {
    const code = build_with(false) do { not _0 };
    ~<code>
}
```

该位置同时接受以下调用形式：

- 内联 tactic 表达式：`build_with(false, not _0)`；
- 显式 lambda：`build_with(false, |v| not v)`；
- 已命名函数值：`build_with(false, invert)`；
- 尾随 `do` 块：`build_with(false) do { not _0 }`。

路由与检查约束：

1. **与变参包和 `implicit` 组合**：计算型参数包可以与尾随 `do` 和显式 `implicit` 供应组合使用，且回调槽不必固定在参数列表末尾；解析器先锁定尾随 `do` 绑定的唯一 `lambda` 槽，再据此推导剩余参数包的宽度。
2. **明确的拒绝条件**：若存在多个候选 `lambda` 槽导致尾随 `do` 目标不唯一、占位符索引越界（如单参回调中引用 `_1`）或在 comptime 回调正文内调用 runtime 函数，均立即拒绝。
3. **未调用正文亦须检查**：即使生成器路径未实际调用该回调，其正文仍须通过类型与阶段检查；但检查器绝不为了验证类型而执行可能不终止的回调正文。
4. **当前边界**：尚不能证明快照保持行为的捕获环境，以及带 `lambda` 标记的 quoted-code 参数（即模板的 `quote lambda`），目前仍未在该路径接通。

#### 部分函数上下文与返回类型后推

当回调的参数类型已经从其他实参或显式子句确定时，回调的返回类型可以直接从回调主体继续推断，无需提前为整个函数类型写完整注解：

```flurry
comptime fn transform(
    lambda action: comptime fn(T) -> U,
    value: T,
) -> < |- U >
where T, U
{
    let result = action(value);
    '(result)
}

fn selected() -> char {
    const code = transform(if _0 { 'a' } else { 'b' }, true);
    ~<code>
}
```

此处第二个实参 `true` 先提供 `T = bool`，从而为 `action` 建立参数类型已知的“部分函数上下文”`comptime fn(bool) -> ?U`；随后检查回调主体 `if _0 { 'a' } else { 'b' }` 推出 `U = char`。该机制同样适用于：

- 普通无捕获 lambda；
- 变参收集包内部的函数字段（例如 `Tuple<comptime fn(bool) -> U, bool>`）；
- 嵌套元组字面量及具名整包供应。

准备回调的表达式仍严格按照源码顺序求值；类型推断过程绝不执行回调主体，且未被调用的正文仍接受执行阶段检查。

#### 变参逐元素更新候选与整包字面量检查

直接收集位置变参时，每完成一个元素的类型检查就会立即更新当前调用候选的已知类型映射，使后续元素立刻获得更精确的类型上下文。例如下面先由 lambda 确定 `U = u8`，随后紧邻的整数字面量 `200` 即可按 `u8` 接受范围检查：

```flurry
comptime fn narrow(value: bool) -> u8 {
    if value { 200 } else { 0 }
}

comptime fn collect(...items: Tuple<comptime fn(bool) -> U, U>)
    -> < |- U >
where U
{
    let (action, value) = items;
    let result = action(true);
    '(value)
}

fn collected() -> u8 {
    const code = collect(|value| narrow(value), 200);
    ~<code>
}
```

新获得的 `Type` 证据还可以立刻推进依赖该类型的子句默认计算，并传递给后续交错供应的代码参数。这一过程仅传递已完成元素的类型信息，绝不重复调用生产函数，也绝不提前执行尚未到达的后续实参。

具名整包供应与元组字面量同样遵守精确的求值边界：

- **直接元组字面量整包**：`collect(.items = (|value| narrow(value), 200))` 沿用与直接位置收集完全相同的逐字段检查上下文，不会额外多包裹一层元组；字面量内各字段仍按源码顺序求值一次。
- **表达式整包保持整体边界**：`collect(.items = packet())` 或包含语句的 `do` 块保留整体表达式计算边界，编译器不会为了获取单个字段类型而强行拆开或重复调用 `packet()`。

#### 无副作用的类型信息预检（Static Type Pre-Inspection）

当泛型回调或带数字字面量的 quote 写在提供类型证据的数据实参**之前**时，编译器在不重排运行时/编译时求值顺序的前提下，通过**无副作用的类型信息预检**提前读取后续实参中已静态确定的类型证据。

```flurry
comptime fn transform(
    lambda action: comptime fn(T) -> T,
    value: T,
) -> < |- T >
where T
{
    let result = action(value);
    '(result)
}

fn transformed() -> bool {
    const code = transform(not _0, false);
    ~<code>
}
```

以下汇总当前预检机制支持的所有静态类型证据来源及其严格的不执行边界：

| 预检证据来源 | 可提取的静态信息 | 严格禁止的行为 |
| --- | --- | --- |
| 固有类型字面量（`bool`、`char` 等） | 确定标量类型 | 不对无后缀数字字面量提前选用默认 `Integer` 类型 |
| 已命名函数值 / 显式泛型函数值 | 完整函数类型与 `fn` / `comptime fn` 阶段；可代入静态 `Type` 默认项 | 不调用该函数值（即使函数体发散也不触发）；不执行默认计算 |
| 已知布局的内建拥有型字段（结构体/匿名记录） | 经泛型实例化后的字段类型；若字段为元组包则含宽度与元素类型 | 不调用 getter、不解析方法、不解引用指针；生产函数仍在原位求值一次 |
| 已知函数类型的调用结果（含字段回调/工厂返回闭包） | 函数类型的返回类型（不含依赖普通实参值的依赖返回） | 不调用工厂或回调，不跳过实际调用的参数、阶段与契约检查 |
| 具名局部包、字面 tuple、返回固定签名的包生产函数 | 元素类型与元组宽度 | 不调用包生产函数 |
| `if` / `when` / `match` 分支（各分支类型一致时） | 合并后的共同结果类型（含产生展开包的分支） | 不求值条件、主语、守卫或分支；不因恒真条件跳过另一分支 |
| 显式子句实参与无泛型约束的 `typealias` | 替换后的生产函数返回类型与递归展开的别名目标 | 不执行别名右侧的 `Type` 生产函数 |
| 函数类型与闭包限定 `%{...} comptime fn(...) -> ...` | 参数、返回、阶段与环境字段类型及顺序 | 不提前接受带环境来源表达式或未支持协议 |
| 生产函数值子句与静态 normal-form 应用（含 `Tuple`） | 字面值、调用者值子句、静态默认值、保留 normal-form 头 | 不执行任意默认计算或 `Type` 生产函数；不展开 normal-form 头 |
| 局部块尾表达式与内建绑定/元组/结构体/记录/枚举/`as`/`or` 模式 | 块内注解与内建拥有型解构布局交付的已知类型 | 不执行块内语句、模式协议或 guard；不绕过越界/覆盖检查 |

以下用具体示例逐一说明这些关键预检场景。

**1. 命名函数值预检**

```flurry
comptime fn narrow(value: u8) -> u8 { value }

comptime fn keep(
    code: < |- T >,
    action: comptime fn(T) -> T,
) -> < |- T >
where T
{
    code
}

fn narrow_code() -> u8 {
    const code = keep('(200), narrow);
    ~<code>
}
```

后面的 `narrow` 先从签名确定 `T = u8`，使前面的 `'(200)` 得以在 `u8` 目标域下检查。读取函数签名不会调用 `narrow`：即使被传递的函数体是无限循环，单纯传递而不调用它也不会导致发散；函数值的类型约束与阶段检查仍在实际准备该实参时完整执行。

**2. 已知布局内建字段预检**

沿用上述 `narrow` 与 `keep`：

```flurry
struct Config { action: comptime fn(u8) -> u8 }

comptime fn config() -> Config { Config { action: narrow } }

fn configured_code() -> u8 {
    const code = keep('(200), config().action);
    ~<code>
}
```

预检直接从 `config` 的返回类型 `Config` 读取内建拥有型字段 `action` 的类型；`config()` 本身仍在其原始源码位置执行一次。泛型结构体按已知类型实参实例化字段类型，匿名记录按字段名读取类型，若字段本身为元组包则同时为 `...` 展开提供宽度与元素类型。该路径不触发 getter、方法分派或指针解引用，且不绕过生产函数的阶段、约束和契约检查。

**3. 已知函数类型的高阶调用结果预检**

```flurry
comptime fn packet() -> Tuple<bool> { (false,) }
comptime fn factory() -> comptime fn() -> Tuple<bool> { packet }

comptime fn transform_packet(
    lambda action: comptime fn(T) -> T,
    value: T,
) -> < |- T >
where T
{
    let result = action(value);
    '(result)
}

fn packet_result() -> bool {
    const code = transform_packet(not _0, ...factory()());
    ~<code>
}
```

`factory()()` 的外层调用从 `factory` 的返回签名获知其产生 `Tuple<bool>`，从而为前面的 tactic lambda 确定 `T = bool`。同样规则适用于结构体字段中的回调、工厂返回的闭包以及各分支共享同一函数类型的条件表达式。若某函数的返回类型仍依赖本次调用的普通实参值，则无法仅凭函数类型提前确定。

**4. 包生产函数、函数值参数与条件分支合并预检**

```flurry
comptime fn packet() -> Tuple<bool> { (false,) }

fn from_packet() -> bool {
    const code = transform(not _0, ...packet());
    ~<code>
}
```

```flurry
comptime fn from_producer(producer: comptime fn() -> bool) -> < |- bool > {
    transform(not _0, producer())
}

fn generated() -> bool {
    const code = from_producer(|| false);
    ~<code>
}
```

```flurry
comptime fn choose(flag: bool) -> < |- bool > {
    transform(not _0, ...if flag { packet() } else { packet() })
}
```

在 `if`/`when`/`match` 分支合并预检中：只有当所有分支均具备相同的静态结果类型时才合并为有效证据；若任一分支信息缺失或类型不同，则不从此路径提取证据，且绝不因条件看似恒真就跳过另一分支。实际检查仍验证全部自分支、阶段限制与模式覆盖。

**5. 显式子句实参、`typealias`、闭包环境限定与生产函数值子句**

```flurry
comptime fn identity(value: T) -> T where T { value }

comptime fn explicitly_typed() -> < |- bool > {
    let Flag = bool;
    transform(not _0, identity<Flag>(false))
}
```

预检支持读取 builtin 类型、指针/元组类型语法、普通 `Type` 参数以及已完成的不可变局部 `Type` 值，按普通子句规则匹配位置或具名实参；不带泛型子句或约束的 `typealias` 可递归转发（例如 `typealias Flag = bool; typealias Enabled = Flag;`），但预检绝不执行别名右侧的 `Type` 生产函数。

对于函数类型与闭包限定，预检递归读取位置参数与返回类型、保留 `fn`/`comptime fn` 阶段差异并替换签名中的 `Type` 与值索引（例如显式供应 `comptime fn(Flag<flag>) -> bool` 后，外层自动 lambda 即可据此检查 `_0(Flag<flag> {})`）。闭包限定 `%{flag: bool} comptime fn() -> bool` 保留环境字段的类型与顺序：环境绑定允许一致改名，空环境限定自动消去，但非空环境不得被省略或替换为不兼容类型；携带环境来源表达式或尚未支持的函数参数协议不会由此提前放行，仍须进入常规类型检查。

生产函数的值子句亦可提供静态签名证据——预检读取字面值、调用者值子句及引用前序参数的静态默认值，按声明顺序完成依赖域（具名实参的书写顺序不改变依赖关系）：

```flurry
struct Flag where enabled: bool {}

comptime fn identity(value: Flag<flag>) -> Flag<flag>
where .flag: bool = true
{
    value
}

comptime fn build(
    lambda action: comptime fn(T) -> bool,
    value: T,
) -> < |- bool >
where T
{
    let result = action(value);
    '(result)
}

fn run() -> bool {
    const code = build(do { _0; true }, identity<.flag = true>(Flag<true> {}));
    ~<code>
}
```

省略 `.flag` 时，其静态默认值 `true` 提供同等证据。若值参数的域依赖尚未默认补齐的前序 `Type` 参数，调用者值子句会先保留为符号输入，待域完成后再行检查，绝不提前执行尚未具现化的调用者参数。

**6. 静态 Normal-Form 应用与无显式类型实参的泛型生产函数推断**

静态 normal-form 应用同样提供类型证据：普通头支持混合 `Type`/值输入、具名可选输入以及依赖前序参数的静态默认值（定宽数值仍检查值域）。`Tuple` 额外支持类型列表展开与 `.Es = ...` 整包供应，例如 `Tuple<bool, char>` 始终保留 `Tuple` 的 normal-form 头及其 `TypeListValue` 输入，绝不会因任何函数体返回值而与底层类型混淆；类型列表可来自字面量或已完成的不可变局部列表，未知列表计算仍留到正常调用阶段。生成器转调时，normal-form 参数计划保留已有符号值而不提前读取尚未具现化的局部参数。省略的类型槽可使用引用前序参数的静态默认类型，但预检不执行任意 `Type` 生产函数，也不展开 normal-form 头。

无显式类型实参的泛型生产函数则复用普通调用的类型推断器，从已知参数类型、固有类型字面量及嵌套调用结果中提取证据：

```flurry
comptime fn inferred() -> < |- bool > {
    transform(not _0, identity(identity(false)))
}
```

关键约束：

- 尚未解出的推断变量绝不会逃逸进生成器接口；数值字面量不在预检中自动默认成 `Integer`，目标代码接口仍可指定 `u8` 等定宽类型。
- 可选 `Type`/值子句中的静态默认值在推断前固定，依赖前序参数的默认值随该参数一同完成（例如 `.mirror: T = tag` 保留前序 `tag: T` 的待推导身份，不另建可自由选择的独立变量；固定的布尔默认值也不会因实参冲突而改变）。需要执行生产函数的默认值仍走正常调用检查。
- 变参收集、字面 tuple 展开、具名整包供应及已知元素类型的计算型展开包均参与推断（空包与异构包均适用，已注册 `Tuple` 时保留 normal-form 头；多个包按源码顺序拼接收集类型，包本身仍在原位执行一次）。数据参数默认值、生产函数正文与契约绝不提前执行。

```flurry
comptime fn second(first: T, second: U) -> U
where T, .U: Type = T
{
    second
}

fn defaulted() -> bool {
    const inferred = transform(not _0, second(true, false));
    const explicit = transform(not _0, second<bool>(true, false));
    ~<inferred> and ~<explicit>
}
```

上例两次调用中 `U` 均沿用 `T`，不会因第二个实参而另行覆盖默认值；只有显式传入 `.U = ...` 时才跳过原默认表达式（即使原默认表达式不终止，被覆盖的调用也不会执行它）。

变参收集与属性记录收集同样为前序回调提供完整集合类型证据：

```flurry
comptime fn pack(...items: T) -> T where T { items }

comptime fn inspect(
    lambda action: comptime fn(T) -> bool,
    value: T,
) -> < |- bool >
where T
{
    let result = action(value);
    '(result)
}

fn packed() -> bool {
    const code = inspect(do {
        let (flag, letter) = _0;
        not flag and letter == 'x'
    }, pack(false, 'x'));
    ~<code>
}
```

同理，`transform(not _0, identity(...packet()))` 从 `packet` 的 `Tuple<bool>` 返回接口取得元素类型并推断 `identity` 返回 `bool`，且不提前调用 `packet`；类型尚未取得的计算型包不会被猜测元素类型。

属性收集提供保留字段名与字段顺序的匿名记录类型证据：

```flurry
comptime fn schema(...properties: T) -> T where T { properties }

fn configured() -> bool {
    const code = inspect(
        _0.enabled and _0.letter == 'x',
        schema { enabled: true, letter: 'x' },
    );
    ~<code>
}
```

此处仅读取属性表达式已有类型或不依赖目标类型的固有字面量类型，不提前计算属性；实际调用仍完整检查重复属性、字段访问、契约与执行阶段。此外，泛型生产函数若返回固定的 `bool` 或 `Tuple<bool>`，该结果可直接参与推断；若返回类型仍含该生产函数自身未实例化的类型参数，则不能被当作调用者的类型证据。

**7. 块尾表达式、解构绑定与 `match` 枚举/组合模式预检**

预检能够读取 `do` 块尾表达式的返回类型，并沿块内简单按值绑定、内建元组解构以及结构体/匿名记录字段解构传递已知类型：

- 静态类型注解可为块内数字字面量提供目标类型；缺少注解时仅读取初始化表达式已有类型证据，不提前选用默认数值类型。
- 嵌套块按各自绑定身份隔离，预检结束或遇错立即恢复外层类型环境，绝不执行块内语句。
- 需要实例化泛型或代入生产函数形参才能取得的包类型，仍可能要求显式类型实参或代码接口注解（当前并非任意表达式间的全图双向推断调度）。

```flurry
comptime fn map_value(
    lambda action: comptime fn(T) -> T,
    value: T,
) -> < |- T >
where T
{
    let result = action(value);
    '(result)
}

fn annotated_block() -> u8 {
    const code = map_value(_0, do {
        let value: u8 = 200;
        value
    });
    ~<code>
}
```

初始化表达式仍在正常路径检查与求值；若将 `200` 改为 `256`，已提取的 `u8` 类型证据绝不会使越界字面量合法。

字段解构保留泛型字段的实例化类型，支持重命名及与元组模式嵌套。例如沿用前述 `config` 与 `keep`，`keep('(200), do { let { action: selected } = config(); selected })` 同样能为前面的 quote 确定 `u8` 上下文。预检只读取内建布局，不运行模式协议、guard 或生产函数；未知字段、重复字段及其他无效模式仍由正常模式检查拒绝。

`match` 分支可依据已知 subject 类型，为内建元组、记录和枚举载荷模式中的绑定提供类型。预检严格隔离各分支的绑定，仅当所有分支结果类型一致时才向外交付共同证据：

```flurry
comptime fn narrow_pair() -> Tuple<comptime fn(u8) -> u8, bool> {
    (narrow, true)
}

fn matched_callback() -> u8 {
    const code = keep('(200), narrow_pair() match {
        (action, true) => action,
        (action, false) => action,
    });
    ~<code>
}
```

已知枚举类型同样提供载荷布局，涵盖泛型实例化、命名字段与上下文变体解析：

```flurry
enum Callback where T {
    direct(comptime fn(T) -> T),
    configured { action: comptime fn(T) -> T, enabled: bool },
}

comptime fn callback() -> Callback<u8> {
    Callback<u8>.configured { action: narrow, enabled: true }
}

fn enum_callback() -> u8 {
    const code = keep('(200), callback() match {
        .direct(action) => action,
        .configured { action } => action,
    });
    ~<code>
}
```

模式组合（`as` 整体绑定、`or` 析取模式与带 guard 模式）同样保留证据：`(action, _) as whole` 同时提供内层回调与整个元组的类型；`or` 模式仅导出各候选类型完全一致的绑定：

```flurry
fn combined_callback() -> u8 {
    const code = keep('(200), callback() match {
        .direct(action) or .configured { action } => action,
    });
    ~<code>
}
```

`or` 的各候选分支分别在临时绑定环境中检查，最终绑定身份与正常模式 elaboration 保持一致。若不同候选对同名绑定推导出不同类型，预检不提供该绑定的提前证据，且正常模式检查仍拒绝类型冲突与绑定集合不一致。`as` 不改变内部匹配条件；带 guard 的模式仅从内部结构提取证据，guard 留在实际匹配阶段检查和执行。

---

### 生成器参数协议、值子句与类型推导

#### `implicit` 参数的显式具名供应

生成器的 `implicit` 参数支持通过 `.name = value` 显式供应，同时覆盖数据参数与表达式代码参数：

```flurry
pure comptime fn enabled_code(
    implicit comptime enabled: bool,
    .code: < |- bool > = '(enabled),
) -> < |- bool > {
    code
}

fn selected() -> bool {
    const code = enabled_code(.enabled = true);
    ~<code>
}
```

规则与边界：

- 普通位置实参与 `...` 展开包不会占用 `implicit` 槽位；泛型展开包推导目标布局时也排除这些槽位。显式 `comptime` 参数标记可合法保留（生成器输入本就必须在构造阶段完成）。
- 具名供应仍在对应源码位置求值，随后按声明顺序补齐缺省项并验证调用契约。
- `implicit` 参数仅提供编译期显式具名供应入口，**不授予** quoted runtime 上下文的隐式捕获或替换权限。
- 缺少供应、重复供应以及将 runtime 值越阶段传入均拒绝；自动 `implicit` 供应协议目前尚未接通。

#### 具名可选参数、默认表达式与变参/属性收集

生成器的普通参数支持具名可选入口（`.name: T = default`）与默认表达式，数据与表达式代码均可作为默认值：

```flurry
pure comptime fn select(
    first: < x: T |- T >,
    .second: < x: T |- T > = first,
) -> < x: T |- T >
where T
{
    second
}

fn selected(value: bool) -> bool {
    const generated = select('[input = value](value));
    ~<generated>
}
```

关键求值与检查规则：

1. **顺序与可见性**：所有显式实参按源码顺序各求值一次；随后按参数声明顺序计算缺省项。默认表达式可以引用前序参数，禁止引用自身或后序参数。
2. **覆盖跳过执行与定义期全检**：显式覆盖某个可选参数时，完全跳过该默认表达式的求值（即使默认表达式会发散也不会触发）；省略具有发散默认计算的参数则会耗尽编译时预算。无论是否覆盖，定义检查阶段均核验所有默认值的类型与执行阶段。
3. **遵循 comptime invocation 政策**：此处执行的是编译期默认计算，遵循 comptime invocation 规则，不套用 runtime 默认参数的 P3 限制。
4. **默认代码保留原绑定**：默认代码沿用前序代码的绑定对应，不复制其 runtime 资源；默认 quote 可使用自身接口声明的虚拟名字，该名字的作用域仅限于该默认表达式内部。

数据变参（`...items: T`）与元组包展开（`...packet`）完整遵循普通收集协议：

```flurry
pure comptime fn pack(...items: T) -> < |- T > where T { '(items) }

fn packed() -> bool {
    const code = pack(true, 'a');
    let (enabled, letter) = ~<code>;
    enabled and letter == 'a'
}
```

```flurry
pure comptime fn packet() -> Tuple<bool, char> { (true, 'a') }

fn expanded() -> bool {
    const code = pack(...packet(), false);
    let (enabled, letter, extra) = ~<code>;
    enabled and letter == 'a' and not extra
}
```

要点总结：

- 支持空包、异构包与 `.items = (true, 'a')` 整包供应（不额外多包一层元组）；有集中绑定的 `Tuple` 构造器时保留其 normal-form 身份；收集包仍是一个受声明类型约束的整体数据参数（不能把收集类型只写成单个元素类型，也不能把收集后的元组误解为 `Type` 值）。
- 位置元素与具名代码实参交错书写时，各项严格按原源码顺序求值一次后再完成收集。
- **字面元组展开 vs 计算型元组展开**：`...(a, b)` 的各元素直接进入常规参数检查与收集路径，保留目标类型与交错顺序；`...packet()` 在原源码位置执行一次 comptime invocation 并冻结其元素后按序供应（即便为空包也保留这次执行与检查）。包中数据不能冒充 quoted code 证据，runtime 包生产者也不会因 `...` 而越阶段提前执行。
- **宽度推导约束**：包宽度由已有元组接口确定；仅当存在单个未知宽度且目标位置槽数量唯一时，方可由目标布局反推宽度。多个未知宽度不得自由切分，开放变参缺乏唯一宽度时必须提供明确的包接口。代码容器与自动供应协议仍未接通。

直接收集变参时，完整元素类型乃至**部分已知元素类型**均可在预检阶段为前面的回调提供上下文，不必绕道额外写一层 `pack` 调用：

```flurry
comptime fn inspect(
    lambda action: comptime fn(T) -> bool,
    ...items: T,
) -> < |- bool >
where T
{
    let result = action(items);
    '(result)
}

fn checked() -> bool {
    const code = inspect(
        do { let (flag, letter) = _0; flag and letter == 'a' },
        true,
        'a',
    );
    ~<code>
}
```

```flurry
comptime fn inspect_number(
    lambda action: comptime fn(T) -> bool,
    ...items: Tuple<T, u8>,
) -> < |- bool >
where T
{
    let (value, number) = items;
    let result = action(value) and number == 200;
    '(result)
}

fn checked_number() -> bool {
    const code = inspect_number(not _0, false, 200);
    ~<code>
}
```

上例中 `false` 足以先确定 `T = bool`，而 `200` 则等待 `u8` 目标上下文。此类部分类型证据可递归穿透嵌套元组，并推进依赖已知 `Type` 的默认计算；尚未解出的部分严格停留在调用候选内部，绝不会作为带活动推断变量的 `SemanticPool` 类型对外发布。无法由字段、声明或目标接口唯一确定的类型仍须显式标注，不承诺解开任意循环依赖。

扩展调用中的 `name: value` 属性可以收集到生成器的数据变参，组成匿名记录：

```flurry
pure comptime fn configure(...properties: T) -> < |- T > where T {
    '(properties)
}

fn configured() -> bool {
    const code = configure { enabled: true, letter: 'a' };
    let config = ~<code>;
    config.enabled and config.letter == 'a'
}
```

注意区分两种具名语法：

- `.name = value`：面向生成器的**形参名**（用于可选参数、具名整包或显式 `implicit` 供应）。
- `name: value`：面向匿名记录的**属性字段名**（通过扩展调用收集到唯一合格的记录变参入口）。

属性可与普通位置实参、元组展开及代码实参自由交错，各项仍按源码顺序各求值一次，收集不会把分散的属性提前到同一位置求值。记录字段接受声明 schema 提供的目标类型，显式 `Type` 实参与目标代码接口亦可协助确定收集入口；重复属性名或存在多个不可消歧的收集入口均报错。生成器属性调用严格限于编译期代码构造位置，不会借扩展调用语法在 runtime 执行。

#### 多分支统一接口检查与 `Type`/值子句

生成器的 `if`、`when`、`match` 和提前 `return` 路径必须统一检查代码结果类型与 runtime 上下文接口：局部代码绑定不能仅依据第一条分支推导接口，从而掩盖另一分支额外要求的上下文；即使生成器从未被调用，也会在定义阶段拒绝不兼容分支。兼容接口的上下文改名仍按既有绑定对应处理，绝不把固定外部依赖放宽为可替换端口。

生成器完整支持 `Type` 泛型子句、trait 与类型命题约束（`requires`）以及具名 `Type` 默认值：

- `where T` 与 `where T: Type` 共享同一类型参数身份，显式域亦允许写成指向 `Type` 的类型别名。
- 类型参数既可显式指定，也可从数据实参、输入代码的结果与上下文类型、以及目标代码接口推导；实例化时同时替换输入接口、输出接口与正文类型绑定，嵌套调用各自持有独立类型环境，且 normal-form 头永不展开。

显式 `comptime fn` 生成器还支持可冻结数据的**值子句**（涵盖标量、聚合值及 `where T, value: T` 这类依赖前序类型的依赖值域）。值子句在构造阶段取得，可用于驱动分支选择或提升为 quoted 主体中的常量，但**不会成为新的 runtime 上下文端口**：

```flurry
comptime fn configured() -> < input: bool |- bool >
where .inverted: bool = false
{
    if inverted {
        '(not input)
    } else {
        '(input)
    }
}

fn apply(value: bool) -> Tuple<bool, bool> {
    const direct = configured();
    const inverse = configured<.inverted = true>();
    (~[input = value]<direct>, ~[input = value]<inverse>)
}
```

值子句的推导、依赖与等待机制包括五个关键环节：

1. **供应与推导**：位置值子句可通过尖括号显式供应，也可从数据参数或代码接口中的 nominal 类型索引推导；具名可选值子句遵循默认值规则，允许引用前序子句，显式覆盖跳过执行，未调用定义仍全检默认值、全部分支与阶段边界，且 runtime 值绝不能借值子句越阶段传入。
2. **等待前序值子句确定**：值默认计算必须等待它所引用的前序值子句取得具体值——仅仅知道前序子句的类型是 `bool` 并不代表其布尔值已经可用。若同一值子句从两个来源推导出冲突的值，调用立即被拒绝。

```flurry
struct Flag where enabled: bool {}

comptime fn enabled(code: < |- Flag<flag> >) -> < |- bool >
where flag: bool, .fallback: bool = flag
{
    if fallback { '(true) } else { '(false) }
}

fn run() -> bool {
    const yes = enabled('(Flag<true> {}));
    const no = enabled('(Flag<false> {}));
    ~<yes> and not ~<no>
}
```

上例中 `flag` 直接从 quoted code 的结果类型 `Flag<true>` / `Flag<false>` 推导出来，完全不执行 quoted 主体，随后再求值 `.fallback = flag`。

3. **从普通数据参数与代码上下文端口推导值索引**：普通数据实参（含经泛型 comptime 生产函数和计算型参数包转交的值）以及代码接口中显式暴露的端口（如 `x: Flag<flag>`）均可提供值索引推导证据；接入时端口不能被替换为不同索引的 runtime 绑定，且固定外部捕获仍不能提升为可替换端口。

```flurry
comptime fn make(value: Flag<flag>) -> Flag<flag> where flag: bool { value }

comptime fn enabled_data(value: Flag<flag>) -> < |- bool > where flag: bool {
    if flag { '(true) } else { '(false) }
}

fn run_data() -> bool {
    const code = enabled_data(make(Flag<true> {}));
    ~<code>
}
```

在类型预检阶段，编译器严格区分 `Type` 参数与值参数两类种类，读取可静态取得的类型身份、字面值索引与已有子句绑定；泛型包装中尚未具体化的值保留原声明子句身份，实际调用时使用本次实例的替换环境，因此连续生成 `true` 与 `false` 两个实例绝不会串用旧绑定。定宽整数索引严格按声明域检查，不截断。

4. **后续值子句域依赖前序值索引**：

```flurry
comptime fn witnessed() -> < |- bool >
where flag: bool, .witness: Flag<flag> = (Flag<flag> {})
{
    if flag { '(true) } else { '(false) }
}
```

调用 `witnessed<true>()` 时默认见证类型为 `Flag<true>`，若显式传入 `Flag<false> {}` 则被域检查拒绝。前序参数按声明顺序可见，禁止用靠后声明的值参数构造靠前参数的域。

5. **`Type` 与值默认链联动**：值默认计算可以等待普通实参或目标代码接口先确定 `Type`，再按子句声明顺序执行；后续的 `Type` 默认项又可继续使用前面刚完成的值默认项：

```flurry
trait Initial {
    comptime fn initial() -> Self;
}

impl Initial for bool {
    comptime fn initial() -> bool { true }
}

comptime fn build() -> < |- T >
where T :- Initial, .value: T = T.as(Initial).initial()
{
    '(value)
}

fn enabled() -> bool {
    const code: < |- bool > = build();
    ~<code>
}
```

```flurry
comptime fn is_bool(kind: Type) -> bool { kind == bool }

comptime fn Width(flag: bool) -> Type {
    if flag { u8 } else { u16 }
}

comptime fn choose(code: < |- U >, first: T) -> < |- U >
where T, .flag: bool = is_bool(T), .U: Type = Width(flag)
{
    code
}

fn widths() -> Tuple<u8, u16> {
    const narrow = choose('(200), true);
    const wide = choose('(500), 'a');
    (~<narrow>, ~<wide>)
}
```

上例中，靠后的 `true` / `'a'` 先静态提供 `T`，默认链依次求出 `flag` 与 `U`（`u8` / `u16`），随后才检查前面的 `'(200)` / `'(500)`。若写成 `choose('(256), true)`，编译器必须拒绝，绝不能为了容纳字面量 `256` 而反向覆盖默认算出的 `u8`。未调用的生成器与被显式覆盖的默认项仍接受阶段检查，不能隐藏 runtime 调用。目前**不提供**一般的值子句反向推断：若未完成的默认项本身决定实参检查所需的类型或代码接口，仍可能需要显式子句实参；同时，这一支持**不开放** `quote fn` 的值泛型子句。

#### 泛型代码转发与结构化配置解构

```flurry
pure comptime fn forward(code: < x: T |- T >) -> < x: T |- T > where T {
    code
}

pure comptime fn compose(code: < x: T |- T >) -> < x: T |- T > where T {
    forward(code)
}

fn original(value: bool) -> bool {
    const generated = compose('[input = value](value));
    let value = false;
    ~<generated>
}
```

`original(true)` 返回 `true`。类型推导绝不凭空授予新的绑定对应：显式暴露的端口可适配目标接口名，固定依赖依然不能转换为任意可替换输入。`Type` 子句默认值沿用普通函数规则，不被调用推导覆盖；所有类型约束先完成核验，才运行生成器。已保存的代码值与数据绑定类型在实参求值前参与推导，前序实参完成后其类型继续传给后续代码参数与变参元素。目前上述支持尚不包括上下文多态或 `implicit quote` 的自动供应。

结构化配置对象支持通过不可反驳的 `let` 模式直接解构，也可通过普通 `match` 检验枚举载荷：

```flurry
struct Options { invert: bool }

pure comptime fn configured(options: Options) -> < x: bool |- bool > {
    let { invert } = options;
    if invert { '(not x) } else { '(x) }
}

fn negate(value: bool) -> bool {
    const code = configured(Options { invert: true });
    ~[x = value]<code>
}
```

`let` 解构完整复用常规模式规则（含嵌套结构、析取绑定重映射及顺序计算模式），未调用生成器同样检查字段、类型、覆盖与阶段；把 runtime 函数声明身份传给 comptime 辅助函数本身不构成调用；最终提升进 quote 主体的数据必须通过不可变值冻结。

---

### 生成器控制流、状态帧更新与局部 `Type` 传播

#### `match`、`var` 代码累积与 `while` 循环

在生成器内部，`match` 既可以作为表达式选择待交付的代码值，也可以驱动构造程序的语句级控制流。主语（scrutinee）仅求值一次，模式与守卫完整复用常规匹配器；仅成功分支产生的绑定进入该分支作用域，未选中分支在定义期同样接受全面检查。

```flurry
enum Step { skip, wrap(bool), stop }

pure comptime fn generated(first: Step) -> < x: bool |- bool > {
    var step = first;
    var code: < x: bool |- bool > = '(x);
    while true {
        step match {
            .skip => { step = .wrap(true); continue; },
            .wrap(invert) => {
                const previous = code;
                code = if invert { '(not ~<previous>) } else { previous };
                step = .stop;
            },
            .stop => { return code; },
        };
    }
}
```

`generated(.skip)` 生成对 `x` 的取反，`generated(.stop)` 保留原始 `x`。关键语义边界：

- **两阶段控制流隔离**：`match` 分支中的 `return`、`break`、`continue` 仅作用于外层编译时构造程序；quote 主体内部自建的循环与控制转移仅作用于最终生成的 runtime 程序，两者目标完全隔离。
- **尾部退出与分支一致性**：当尾部 `match` 的所有有限可达路径都返回代码时，可省略额外的尾表达式；任何漏返回、类型不兼容、模式覆盖不足或阶段非法的分支均会被定义检查拒绝。各分支可以解构不同类型的载荷，匹配器内部传递绑定使用的临时结构不发布到 runtime 产物。

生成器内部的数据与代码局部绑定均支持 `var` 声明与整值赋值，从而通过单洞链逐步包裹已有代码：

```flurry
pure comptime fn twice() -> < x: bool |- bool > {
    var code: < x: bool |- bool > = '(x);
    const original = code;
    code = '(not ~<original>);
    code = '(not ~<code>);
    code
}
```

代码赋值规则：

1. **别名快照不可变**：`const original = code;` 保存赋值时刻的代码值，随后重新赋值 `code` 绝不会改变 `original`。
2. **维持接口与固定依赖**：赋值必须维持 `var` 变量原有的结果类型与上下文接口；兼容接口的端口改名可以自动适配，默认对应随被赋入的代码值传递。但推导出的固定外部依赖只能接到原有对应，绝不能借赋值凭空新增或任意替换 runtime 输入；存在歧义时必须使用显式端口。
3. **块作用域与外层更新**：嵌套构造块内对外层 `var` 变量的写入在离开块后保留，块内新声明的局部变量不泄漏到外层。

`while` 循环可用于按迭代次数或数据状态累积多层代码，支持语句级 `if`、嵌套循环、带标签的 `break`/`continue`、循环内提前 `return` 以及数据局部的复合赋值（如 `remaining -= 1`）：

```flurry
pure comptime fn invert_times(count: u8) -> < x: bool |- bool > {
    var remaining = count;
    var code: < x: bool |- bool > = '(x);
    while remaining > 0 {
        const previous = code;
        code = '(not ~<previous>);
        remaining -= 1;
    }
    code
}
```

当 `count == 0` 时执行零次迭代并直接保留初始代码 `'(x)`。未调用的生成器只检查循环体而不实际运行循环；实际调用时，循环迭代次数、环境快照建立和代码节点复制共同消耗统一的构造预算，一旦超限立即中止且绝不发布部分结果。

#### 显式代码接口注解、发散路径与 `inline for` / `tuple_enumerate`

局部代码绑定的显式 `< Ψ |- T >` 类型注解用于向检查器标明该初始化块属于代码构造路径，因此构造块可以通过 `while` 或 `inline for` 内部的 `return` 交付代码，而不必在块尾重复书写一个不可达的占位 quote：

```flurry
pure comptime fn build() -> < |- bool > {
    let code: < |- bool > = do {
        inline for index in 0..1 { return '(true); }
    };
    code
}
```

控制流静态分析严格区分以下五种路径状态：正常继续（fallthrough）、函数返回（`return`）、指向特定循环标签的 `break`、指向特定循环标签的 `continue` 以及无有限出口（发散）。其精确规则为：

- **注解不替代可达性证明**：显式 `< |- bool >` 仅识别结果类别，并不证明循环一定会返回。空范围或可能执行零次的循环仍要求后续代码提供返回结果。
- **无有限出口与预算**：像 `let code: < |- bool > = do { while true {} };` 这类无有限出口的块可以通过定义期类型与控制流检查（不是漏返回），检查器绝不运行它；但一旦实际调用进入该死循环，构造预算耗尽即会报错拒绝。
- **有限静态布尔分析**：定义期检查仅对布尔字面量及 `not`/`and`/`or` 组合做有限的控制流判定，绝不运行生成器来证明终止；条件缺乏静态依据时保留全部两条路径，且绝不跳过不可达语句的类型与阶段检查。

协议驱动的普通 `for` 迭代生成目前尚未接通，但生成器已完整支持两类编译期确定展开循环：

**1. 有界 `Integer` 范围上的 `inline for`**

```flurry
pure comptime fn invert_times(count: Integer) -> < |- bool > {
    var code: < |- bool > = '(true);
    inline for index in 0..count {
        code = '(not ~<code>);
    }
    code
}

fn run() -> bool { ~<invert_times(3)> }
```

规则细节：

- 范围端点必须先求得完成的 comptime `Integer` 值，按升序遍历；支持半开区间 `..` 与闭区间 `..=`；空范围（如 `3..3`）及反向范围（如 `5..2`）执行零次。
- 循环索引及不可反驳模式产生的绑定在每次迭代中独立建立，不可重新赋值，离开迭代体后不泄漏。
- 支持守卫过滤（如 `inline for index if index != 1 in 0..count`）、嵌套循环、带标签的 `break`/`continue` 与提前 `return`。
- **空范围定义全检与运行跳过**：定义期即便面对空范围仍完整检查模式、守卫与循环体——包括模式内部 `and ... is ...` 计算的执行阶段（未调用生成器中的 runtime 调用仍会被拒绝）；但在实际构造遇到空范围时完全不执行模式计算、守卫与循环体，因此合法但不终止的 comptime 模式计算在空范围下不会被触发。
- **尾返回省略条件**：定义期仅从已检查的整数常量边界取得非空证据（不调用端点函数，也不为抽象索引虚构样本值）。仅当范围确定非空、守卫确定恒真且循环体所有路径必然返回代码时（如 `inline for index in 0..1 { return '(true); }`），才允许省略尾返回；任何空范围、未知边界、可能失败的守卫、或存在正常完成/`break`/`continue` 路径时，都必须提供后续返回代码。指向外层循环的标签转移按原目标传播。
- **展开预算**：展开次数、端点算术、模式选择与代码复制共享构造预算，当前单个范围最多展开 `100,000` 次。

**2. 元组遍历 `tuple_enumerate`**

```flurry
pure comptime fn toggle_selected(values: Tuple<bool, bool, bool>) -> < |- bool > {
    var code: < |- bool > = '(false);
    inline for element in values'tuple_enumerate {
        if element { code = '(not ~<code>); }
    }
    code
}
```

输入元组在实际构造时仅求值一次，循环体针对每个元素的**精确独立类型**分别检查——异构元组绝不被强行收窄为某个共同元素类型；元素绑定不可重新赋值。定义检查不为元素编造值，也不为了验证循环体而调用元组生产函数。过滤、转移与提前返回沿用范围循环规则：即使元素被过滤、位于空元组中或被先前的 `return` 遮蔽，其类型与执行阶段仍被检查；无过滤的非空元组若必然返回代码可省略尾返回，空元组则使用抽象元素类型检查一次模式、守卫与主体但不产生实际展开迭代。所有输入求值与展开工作均计入共享构造预算。

#### `when`、`inline` 分支与 `let-else` / `var-else`

生成器支持顺序判别的 `when` 表达式与语句，以及 `inline if`、`inline when`、`inline if value is ...` 分支选择：

```flurry
pure comptime fn choose(first: bool, second: bool) -> < |- bool > {
    let code = when {
        first => '(false),
        second => '(true),
        else => '(false),
    };
    code
}

pure comptime fn early(enabled: bool) -> < |- bool > {
    when {
        enabled => return '(true),
    }
    '(false)
}

fn run() -> bool { ~<choose(false, true)> }
```

规则汇总：

- **顺序短路与定义全检**：实际调用时自上而下顺序求值条件，一旦命中首条分支即停止，后续条件与分支体均不执行；定义检查阶段仍验证所有条件与全部分支体的类型、代码接口与执行阶段。`inline` 标记同样不跳过未选中分支的检查。
- **表达式 `when` 必带 `else`**：用于产出代码值的 `when` 表达式必须包含 `else` 分支；语句形态的 `when` 允许省略 `else`（未命中时继续执行后续语句）。当所有有限可达路径均已通过 `return` 交付代码时（如 `when { false => return '(false), true => return '(true) }`），允许省略尾表达式。
- **作用域与循环目标**：分支局部绑定不逃逸出分支，对外层可变绑定的写回予以保留；`while` 内的 `when` 执行 `break`/`continue` 仅作用于生成器循环。

生成器同样支持带模式与守卫的 `let-else` 与 `var-else`：

- 成功匹配的绑定进入后续构造作用域，`var` 产生的成功绑定允许重新赋值；
- 失败候选的绑定绝不进入 `else` 分支，`else` 必须发散（`return`、循环跳转或不终止），禁止从 `else` 正常落出到后续使用处。

对于代码值本身，也可以使用带守卫的整体绑定（支持具名绑定、`_` 丢弃与 `as` 整体别名）：

```flurry
comptime fn choose_guarded(enabled: bool) -> < |- bool > {
    let selected if enabled = '(true)
        else { return '(false); };
    selected
}

fn yes() -> bool { ~<choose_guarded(true)> }
fn no() -> bool { ~<choose_guarded(false)> }
```

其精确求值时序为：先在 comptime 构造一次右侧代码值（绝不执行其 runtime 主体），随后求值守卫 `enabled`。若守卫返回 `false`，初始化器或守卫中已经对外层 comptime 数据造成的修改不会回滚，但候选名 `selected` 不进入 `else`（若外层存在同名绑定，`else` 中仍访问原外层绑定）。定义期即使守卫是常量 `true`，也必须检查 `else` 分支的代码接口、执行阶段与发散性。

#### Comptime 数据帧（`ComptimeSlots`）、复合写回与原子提交边界

生成器局部的模式匹配、`let-else` 与可变状态更新运行在独立的 comptime 数据帧（`ComptimeSlots`）之上：

- `let-else` 初始化表达式仅求值一次；模式失配时跳过守卫；守卫求值为 `false` 后已经发生的外层数据修改仍对后续候选或 `else` 可见。
- **comptime 阶段无源语言指针**：在 comptime 生成器数据帧中禁止形成 `.ref` 或解引用 `.*`；更新局部或调用方数据统一通过 `var` 绑定、结构体/匿名记录字段路径或 comptime 方法的 `self` 值引用完成。

```flurry
struct FlagState { enabled: bool }

impl FlagState {
    comptime fn enable(self) {
        self.enabled = true;
    }
}

comptime fn build_with_state(enabled: bool) -> < |- bool > {
    var state = FlagState { enabled: false };
    let true = enabled else { return '(false); };
    state.enable();
    let result = state.enabled;
    '(result)
}
```

普通生成器 `match` 共享同一活动数据帧，候选绑定不泄漏至其他 arm 或失败路径；quote 所捕获的是该时刻**冻结后的数据值快照**，绝非活动存储槽位。下面的枚举解构示例进一步展示可反驳 `let-else`：

```flurry
enum Input { none, some(bool) }

pure comptime fn configured_input(input: Input) -> < x: bool |- bool > {
    let .some(enabled) = input else { return '(x); };
    '(x and enabled)
}
```

`.none` 生成原样 `x`，`.some(false)` 生成 `x and false`。即使从未被调用，定义中的 `else` 仍检查阶段与结果类型（不执行其中的死循环；实际调用进入不终止 `else` 则按构造预算失败）。此处仅解构完成数据，绝不把代码见证伪装为可解构数据对象。

关于完成数据的原地更新与 `BitVec` 复合写回：

1. **支持的写入目标**：`var` 整值赋值、`struct` 与匿名记录的嵌套字段赋值与复合赋值，以及 `BitVec` 字段视图、索引、切片与嵌套切片的普通赋值与复合写回。
2. **快照隔离与 `let` 字段规则**：每次更新复用常规位置检查并在独立 comptime 调用帧中执行，成功冻结后才写回生成器环境，**绝不修改先前已构造的 quote 所保存的数据快照**。对 `let` 绑定聚合体内部字段的写入遵循[绑定规则](../resource-management/bindings.md)（`let` 禁止对绑定名本身重新赋值，而非将整个对象标为只读）。试图写入 quoted runtime 上下文中的绑定仍被严格拒绝。
3. **`BitVec` 复合写回时序**：基础位置与选择器按源码顺序各准备一次，随后读取旧位段、执行右侧表达式及对应运算协议，再写回原位置；右侧表达式对同一对象其他位段的修改完整保留。运算协议本身必须支持在 comptime 执行（支持写回不等于自动授予 `BitVec` 任意精度 `Integer` 算术），动态索引继续执行越界检查，活动值引用不会作为 runtime 代码或常量逃逸。

```flurry
struct Flag { enabled: bool }

pure comptime fn choose_flag(select: bool) -> < |- bool > {
    var first = Flag { enabled: false };
    var second = Flag { enabled: false };
    if select {
        first.enabled = true;
    } else {
        second.enabled = true;
    }
    '(first.enabled == select and second.enabled != select)
}

fn run_flag() -> bool { ~<choose_flag(true)> and ~<choose_flag(false)> }
```

**原子写回与多根状态帧**：赋值更新帧同时追踪本次选择器与右侧表达式引用的所有局部数据根。整个表达式按正常顺序求值，仅当所有受影响结果均冻结成功后才统一提交回生成器环境；一旦中途失败（如越界、契约失败或预算耗尽），立即回滚并不发布半更新状态。

```flurry
struct State { flag: bool }

pure comptime fn update_pair() -> < |- bool > {
    let first = State { flag: false };
    let second = State { flag: false };
    const before = '(not second.flag);
    first.flag = do {
        second.flag = true;
        second.flag
    };
    if first.flag and second.flag { before } else { '(false) }
}
```

上例中 `first.flag` 与 `second.flag` 在赋值结束后均变为 `true`，但先前创建的 `before` 依然保留构造时刻冻结的 `not false`（即 `true`）。同一状态帧机制亦统一覆盖生成器的数据初始化、`if`/`when`/`while` 条件、调用实参与展开包、`match` 主语和 `inline` 范围端点；每个实际求值的表达式交付结果与新状态供后续读取，而 `and`/`or` 短路、未选分支及 `when` 后续条件仍保持不执行：

```flurry
struct Counter { count: u8 }

pure comptime fn count_conditions() -> < |- bool > {
    let state = Counter { count: 0 };
    let ready = do { state.count += 1; true };
    while do { state.count += 1; state.count < 3 } {}
    '(ready and state.count == 3)
}
```

实现层面，相邻数据求值复用与当前快照匹配的局部存储并在入口核对已知标量及记录字段快照事实，以维持程序契约验证有效；求值或冻结失败时恢复存储内容与所有权状态。对于内部数据传递中可能涉及的底层句柄/槽位与外部活跃存储：包生产表达式按源码位置求值一次，展开绝不复制目标对象，且任何活动存储句柄或运行时指针都**绝对禁止**嵌入生成的 runtime 代码。定义检查阶段仍只检查类型与阶段而不运行这些更新；普通局部 `const` 的闭包图快照沿用既有冻结机制。

#### 局部 `Type` 绑定、结构化 Schema 投影与 `meta.List<Type>`

不可变局部绑定可以保留已检查表达式中静态明确的 `Type` 值，供后续局部类型注解与泛型实参使用；嵌套元组/记录解构、整体别名以及记录字面量或已完成记录常量的直接字段投影均保留这些 `Type` 证据：

```flurry
pure comptime fn identity(value: T) -> T where T { value }

pure comptime fn typed_code() -> < |- bool > {
    let (Word, Flag) = (u8, bool);
    let value: Word = 17;
    let copied = identity<Word>(value);
    let enabled: Flag = true;
    '(enabled and copied == 17)
}
```

字段投影既支持解构 `let { word: Word } = Description { word: u8 };`，也支持点投影 `let Word = Description { word: u8 }.word;`（要求 `Description` 已声明对应 `Type` 字段）。字段映射严格保留名义声明身份与字段索引（匿名记录另核对字段名）。提取静态类型投影不会跳过构造执行：结构体字面量中其他字段的计算与契约仍在实际生成时完整执行并可能失败。

完整已知的局部 schema 对象可先存入绑定，再经别名与嵌套字段读取 `Type`：

```flurry
struct Description { word: Type, flag: Type }

comptime fn described_code() -> < |- bool > {
    let schema = Description { word: u8, flag: bool };
    let alias = schema;
    let Word = alias.word;
    let Flag = alias.flag;
    let value: Word = 17;
    let enabled: Flag = true;
    '(enabled and value == 17)
}
```

这里提取的是静态已知的结构证据，而非调用未知的 schema 工厂。由于 `let` 对象的字段仍可被修改，当前定义检查在遇到函数调用、字段写入或位置变更后会**保守丢弃**此类结构快照，绝不用可能过期的旧字段值证明后续类型；已经独立提取出来的不可变 `Type` 绑定则保留自身身份。同时，normal-form 头始终保持不展开（`Identity<Word>` 不因函数体返回 `Word` 而与 `Word` 等同），未知的 `Type` 生产函数或跨控制流的可变 `Type` 绑定也不得充当要求已完成 `Type` 的局部注解。

已知不可变的 `meta.List<Type>` 同样可沿局部绑定与别名传递，并通过具名整包 `Tuple<.Es = fields>` 或展开语法构造复合类型，始终保持 `Tuple` 的 normal-form 头身份：

```flurry
comptime fn typed_pair() -> < |- bool > {
    let fields: meta.List<Type> = [bool, u8];
    let Product = Tuple<.Es = fields>;
    let pair: Product = (true, 17);
    let (enabled, number) = pair;
    '(enabled and number == 17)
}
```

上述用法依赖已集中绑定的 `meta.List` 与 `Tuple` 构造器。已知空类型列表 `[]` 同样可参与 `Tuple<.Es = fields>` 构造（但这不代表自动接通空元组的循环体检查）。定义端复用结构化 normal-form 信息分析，绝不执行列表中的未知 `Type` 生产函数；实际生成时仍按原表达式执行并验证形成契约。

最终跨阶段冻结边界总结：`Type` 数据仅留在 comptime 参与类型比较与构造，**禁止**将 `Type` 或包含 `Type` 字段的对象交付到 runtime 接口；数据冻结拒绝任何指针、不可物化可调用身份或活动存储（即使嵌套在 nominal 结构体/枚举内部），且绝不为了接纳数据而私自展开用户定义的 normal-form 头。可反驳的 `let` 模式在生成器内必须配备发散的 `else` 分支。

---

### `quote fn` 模板表示、确定性展开与完整特性边界

#### 模板保存、逻辑返回边界与 DR-0019 封闭控制边界

`quote fn` 的已检查正文独立保存在 FCU 的 `quote_templates` 表中（IR dump 以 `(quote-template ...)` 形式呈现）。模板完整保留泛型参数、契约、默认值与声明来源；它**不是** runtime 函数入口，也不能被取作普通 runtime 函数指针逃逸。模板正文内部尚未展开的直接 `quote fn` 应用可暂时保留，而在普通可执行 runtime 函数体中的 `quote fn` 应用必须完成确定性展开。Elaboration 阶段同步检查所有模板正文，拒绝身份冲突与阶段越界。

具体普通参数 `quote fn` 的展开契约如下：

1. **普通实参严格求值一次**：所有普通实参按源码顺序各求值一次并绑定到新鲜形参身份；形参被多次使用不会重复求值实参，形参未被使用也不会删除实参副作用与资源清理义务。
2. **逻辑返回边界**：`quote fn` 内部的 `return` 仅完成本次应用并返回给直接调用表达式，绝不返回其外层调用者函数。编译器通过带有编译器私有来源标记的内部结果枚举与循环退出点实现该边界（不保留真实机器调用帧），且完整保留内部闭包自身的 `return` 目标。未返回资源在应用退出时按逆序清理，返回资源所有权移交给调用者。
3. **单洞与递归预算**：每份 quote 与 `quote fn` 主体独立执行单洞计数——同一个 quote 主体内不能同时出现一个显式 `~<...>` 与一个 `quote fn` 应用；普通 `fn` 函数体不是 quote，可以包含任意多次 `quote fn` 应用。生成器也可返回包含 `quote fn` 应用的代码值。递归展开消耗编译期预算，超限直接报错，绝不悄悄回退为 runtime 函数调用。

```flurry
quote fn choose(value: bool) -> bool {
    while true {
        if value { return true; }
        break;
    }
    false
}

fn inverted(value: bool) -> bool {
    not choose(value)
}
```

上例中 `choose(true)` 内部的 `return true;` 仅结束 `choose` 的逻辑应用，外层 `not` 照常执行，因此 `inverted(true)` 返回 `false`。与之呼应，普通表达式 quote `'(...)` 与模式 quote `'<...>` 也严格执行 **DR-0019 封闭控制边界**：禁止在 quote 中使用未在 quote 内部闭合的 `return`、`break`、`continue` 或 `resume` 去劫持外层调用者（详见[代码引用与阶段](quotation-and-stages.md)与[上下文与替换](contexts-and-substitution.md)）。

#### 默认参数、Type 泛型、固有方法、变参与高阶参数协议

**1. 默认参数**

`quote fn` 的默认参数完全复用普通调用路由：先按源码顺序求值全部显式实参，再在定义的形参环境中按声明顺序补齐缺省项。默认表达式读取已绑定的形参值（不重复求值实参，也不被调用者同名局部捕获）。读取前序资源对象的 `Copy` 字段不要求整个对象实现 `Copy`，但对象可用性仍由移动检查保障，且含构造或调用的取字段表达式不会仅因结果是 `Copy` 就自动获得稳定性证据。默认表达式的稳定观测与有限完成证据在模板退出可执行表前即已检查，展开不放宽默认值规则；内部返回包仅凭编译器来源标记证明结构化清理无额外用户行为，不授予载荷 `Copy` 能力。

```flurry
fn opposite(value: bool) -> bool { not value }

quote fn choose_default(
    first: bool,
    .second: bool = opposite(first),
    .third: bool = opposite(second),
) -> bool {
    second and not third
}

fn selected_default() -> bool {
    choose_default(true, .second = true)
}
```

此处 `.second = true` 显式覆盖了第二个参数，因此 `opposite` 仅执行一次（用于计算 `.third`）。

**2. Type 泛型、约束与具名 Type 默认值**

`quote fn` 支持 `where T`、`where T: Type`、`where T :- Trait`、以 `requires` 引导的类型命题约束以及具名 `Type` 默认值（缺省采用声明默认值而不被调用推导覆盖，支持引用前序类型参数并允许显式具名覆盖）。实例化先替换模板内的类型、默认表达式与普通调用信息，再执行卫生展开，始终保持 normal-form 头不展开。所有 trait 约束与类型等式必须在展开前获得证据，绝不能借消除调用帧来绕过约束检查。泛型调用者内部的返回存储保留同一组类型参数并随调用者实例化，且内部返回包的空包覆写与已移出载荷拥有独立清理证据，因此泛型转发无需凭空证明任意 `T` 可析构，也不授予 `T` 额外复制权限。

```flurry
quote fn identity(value: T) -> T where T { value }

pure fn forward(value: T) -> T where T { identity(value) }

fn checked_generic() -> bool {
    forward(true) and identity('a') == 'a'
}
```

```flurry
quote fn keep(value: T) -> T where .T: Type = bool { value }

fn defaults() -> bool {
    keep(true) and keep<.T = char>('a') == 'a'
}
```

**3. 固有 `quote` 方法**

固有 `quote` 方法可声明于 `struct`/`enum` 内部或固有 `impl` 块中。接收者先求值一次并按常规参数绑定；由于 `quote fn` 描述的是 **runtime 代码**，其方法合法支持 `*self` 运行时指针接收者，保留指向原存储位置的引用而不复制被引用对象。容器与方法自身的 `Type` 参数共同参与实例化，具名可选参数可观测已绑定的接收者。方法调用与自由 `quote fn` 一样计入单洞限制并服从 runtime 阶段要求；未使用的资源实参仍须求值与清理，按值返回的接收者把清理义务移交给调用者，最终产物中不存在这些 `quote` 方法的机器入口。

```flurry
struct Flag { value: bool }

impl Flag {
    quote fn flip(*self) { self.value.* = not self.value.*; }
    quote fn read(self, .answer: bool = self.value) -> bool { answer }
}

fn changed() -> bool {
    var flag = Flag { value: false };
    flag.flip();
    flag.read()
}
```

**4. 变参收集、属性收集、`lambda` 与 `implicit` 参数**

变参 `quote fn` 在展开主体之前先建立参数帧，按原源码顺序各求值一次位置实参、展开包（空包生产者亦执行）与属性记录；固有方法接收者先于包与属性求值，展开后维持独立 `return` 边界：

```flurry
quote fn pack(...items: T) -> T where T { return items; }

fn configured_pack() -> bool {
    let (enabled, letter) = pack(...(true, 'a'));
    let config = pack { enabled: enabled, letter: letter };
    config.enabled and config.letter == 'a'
}
```

普通 `lambda` 参数（支持 `_0` 占位符与尾随 `do`）与普通 `implicit` 参数（支持 `.name = value` 显式具名供应）同样复用普通调用路由：先在原实参位置构造一次闭包值（捕获该位置已发生的属性/实参副作用），再展开主体，闭包自身的 `return`、参数身份与仿射资源义务完全不变：

```flurry
quote fn apply(
    value: T,
    implicit enabled: bool,
    lambda action: fn(T) -> T,
) -> T
where T
{
    if enabled { return action(value); }
    value
}

fn transformed_apply() -> bool {
    apply(false, .enabled = true) do { not _0 }
}
```

注意这里的 `action` 是普通 runtime 闭包参数，`enabled` 是按值传入的普通 `implicit` 参数，两者均**不授予** contextual 绑定对应。缺少 `implicit` 供应时当前报告自动供应协议尚未实现；多个 `lambda` 槽导致尾随 `do` 不唯一时拒绝。trait 接口中的参数标记同样在选择实现前完成路由。

**5. `quote fn` 中的显式 `comptime` 参数（分阶段展开）**

`quote fn` 支持显式 `comptime` 参数与 `comptime` 默认参数，复用普通分阶段调用规则：编译期输入先完成并冻结，`Type` 输入可决定后续 runtime 参数与返回类型，展开后 `comptime` 形参从 runtime 参数槽中彻底擦除，普通实参仍按源码顺序各求值一次。

```flurry
quote fn identity_staged(comptime T: Type, value: T) -> T { value }

comptime fn opposite(value: bool) -> bool { not value }

quote fn choose_staged(
    comptime flag: bool,
    value: bool,
    comptime .enabled: bool = opposite(flag),
) -> bool {
    if enabled { return value; }
    false
}

fn checked_staged() -> bool {
    identity_staged(bool, true) and choose_staged(false, true)
}
```

调用者可通过自身的 `comptime` 参数继续转发尚未具现化的输入：FCU/`BodyIr` 保留已检查模板与阶段明确的调用，待调用者实例化后由共享 staged binder 完成输入绑定、默认值计算与依赖类型替换，重新校验替换后的类型命题后再卫生展开主体（trait 方法先选择实现并重绑定接口默认形参，再走同一路径），最终 IIR 不保留任何 `quote` runtime 入口。编译期输入禁止读取未来 runtime 参数或调用 runtime 函数，数据域与冻结限制同普通 staged 输入，递归展开受预算约束且不回退。

**当前 `quote fn` 接通与未接通边界**：已接通普通参数、默认参数、`lambda` 与显式具名 `implicit`、位置与属性变参、元组包展开、`Type` 泛型子句与默认值、类型命题约束、固有与 trait `quote` 方法（含默认正文与实现选择，普通 `fn` 实现不能满足 `quote` trait 方法的确定性展开要求）以及显式 `comptime` 参数；尚**未接通** contextual 参数（`implicit quote`）、`quote fn` 的值泛型子句、arm/template 汇合以及把 `quote` 实现适配给普通 trait 方法的 callable 桥接；其他无主体 `quote` 声明可进入 HIR 但不能生成可执行函数，`quote` 与 `comptime fn` 的组合声明直接拒绝。

#### `quote fn` 的程序契约（`requires` / `ensures` / `'old`）

`quote fn` 已完整支持现有可检查程序谓词形式的 `requires`、`ensures` 与参数入口快照 `'old`。它们隶属于**程序验证层**：调用处证明前置条件，每条正常返回路径（含尾表达式）证明后置条件。展开绝不会把证明义务降格为隐式 `assumes`，也不会把程序状态谓词送进 PTC 求解。

```flurry
quote fn flip(value: bool) -> result: bool
where requires value, ensures result == not value'old
{
    value = not value;
    return value;
}

fn checked_flip() -> bool { not flip(true) }
```

契约展开细节：

- **快照与观察**：入口快照在实参绑定后立即建立，要求对应类型具备 `Copy` 权限；后置条件插入在每条返回路径求值完成之后、离开逻辑作用域之前（嵌套闭包的 `return` 归闭包自身）。结果只求值与交付一次，谓词观察不消费仿射结果；显式 `assumes` 失败时，活跃资源仍按既定逆序清理规则释放。
- **trait 接口与实现契约并存**：trait `quote` 方法同时保留接口契约与所选实现契约，形参、返回值与 `'old` 快照按声明身份精确重绑定；实现改名参数或私自放宽前置条件均无法抹去接口要求。尚未调用的模板在定义期即须验证自身后置条件。
- **内部 IR 区分**：内部 IR 分别以 `(snapshot ...)`、`(require-predicate ...)` 与 `(ensure-predicate ...)` 表达快照、调用义务与返回义务，确保程序验证器绝不将后两者当成凭空成立的前提假设；实际内存规格的表达与证明范围受当前程序验证器边界约束。

#### `quote fn` 的代数效应、清理调度与 `inline effect` 消除

携带代数效应行的 `quote fn` 已支持完整展开（含带 `comptime` 参数及 trait 实现选择的路径）：实参准备保持在调用者的效应环境中，主体进入自身声明的 computation 环境，内部返回汇合点仅保存正常交付的完成值，效应行与请求位置不混入普通返回存储。

```flurry
effect read() -> bool;

quote fn subject(value: bool) -> #read bool {
    read()#;
    return value;
}

fn resumed() -> bool {
    subject(true)# { read() => resume false, }
}
```

上例中 `resume false` 仅把 `false` 交付给 `read()#`，`subject` 继续执行并返回 `true`。控制边界区分极其清晰：调用者安装的 handler 执行 `return` 时返回的是该调用者函数；而 `quote fn` 主体内部自行安装的 handler 执行 `return` 时，仅完成该次 `quote fn` 应用。

既有 direct 与 direct-passing 执行路径完整维持安装、求值与请求顺序（direct-passing provider 先于受处理表达式实参求值，重复请求不重复安装，仿射槽位请求次数检查保持有效）。效应限定结果上的命名返回绑定（例如 `-> result: #poll bool`）在 `ensures` 中指向正常交付的 `bool` 值而非效应环境——标量/聚合事实可传给调用者，但 handler 可能修改的外部存储事实必须失效；handler 提前返回必须证明其退出目标（调用者）的契约，不得借用尚未完成的 callee 后置保证。

带资源清理调度的 direct 效应执行已接通泛型与分阶段 `quote fn` 展开：

```flurry
trait Retire { fn drop(*self); }
struct Ticket { flag: bool }
struct Producer {}
struct Sink {}

impl Retire for Ticket { fn drop(*self) {} }
impl Retire for Producer { fn drop(*self) {} }
impl Retire for Sink { fn drop(*self) {} }

effect deliver(value: T) -> bool where T;

quote fn produce(comptime enabled: bool, item: T) -> #deliver<T> bool
where T
{
    let producer = Producer {};
    if enabled { return deliver<T>(item)#; }
    false
}

fn entry() -> bool {
    produce(true, Ticket { flag: true })# {
        deliver<Ticket>(ticket) => do {
            let sink = Sink {};
            resume ticket.flag;
        },
    }
}
```

在 `Retire` 绑定为 `Drop` 协议的环境中，上述程序在不同路径下的精确清理时序为：

| 执行路径 | 载荷 `Ticket` 归属 | 清理（`drop`）执行顺序 | 说明 |
| --- | --- | --- | --- |
| `enabled = true`，handler 执行 `resume ticket.flag` | 已按值转入 handler | `Sink` → `Ticket` → `Producer` | `produce` 无 runtime 函数入口；handler 先释放局部 `Sink` 与载荷 `Ticket`，恢复后退出展开主体释放 `Producer` |
| `enabled = true`，handler 执行 `return ticket.flag` | 已按值转入 handler | `Sink` → `Ticket` → `Producer` | 返回目标为安装 handler 的 `entry`，展开主体内的 `Producer` 仍先于 `entry` 退出完成清理 |
| `enabled = false` | 未转入 handler（仍归调用作用域） | `Producer` → `Ticket`（不创建 `Sink`） | 普通实参 `Ticket` 仍已求值一次；重复调用与嵌套转发各自独立追踪所有权，不串用转移状态 |
| 前置条件 `requires` 拒绝 | 尚未进入主体 | `Ticket`（不创建 `Producer` 与 `Sink`） | 检查位于普通实参求值之后、主体执行之前 |
| 后置条件 `ensures` 拒绝 | 按实际路径判定 | 按实际路径释放剩余活跃所有者 | 若 `Ticket` 已被 handler 消耗，绝不重复清理（参考解释器已对两类路径建立回归） |

**物化期 `inline effect` 封闭 handler 消除与 trait `quote` 方法**：

- 当 `deliver` 声明为 `inline effect` 时，物化阶段在 `comptime` 参数绑定、`quote` 展开与类型替换全部完成后，会再次尝试消除封闭的 direct handler。物化 IR 中不再残留 handler 安装或 effect request，且 `resume` 与提前 `return` 的资源清理顺序完全一致；早期 elaboration 尚未拿到 staged quote 主体时不再永久错失消除机会。若存在未展开效应调用或不支持的控制结构，则完整回退保留 handler 安装，绝不做半截删除。
- 该流水线同样覆盖 **trait `quote` 方法**：先依据实现选择证据选定正文并替换关联类型（具体调用在 elaboration 完成，泛型调用者待 IIR 实例化类型实参后展开），接口默认实参按参数位置重绑定到所选实现的新鲜形参（不因实现改名而变），再绑定 `comptime` 参数、卫生展开并消除封闭 `inline handler`。缺失代码模板或选择失败时直接拒绝，绝不回退 runtime 虚分派；延后生成的返回存储布局与析构依赖重新进入实例图并更新清理计划。

```flurry
trait Read { quote fn read(self) -> bool; }
struct Flag { value: bool }

impl Read for Flag {
    quote fn read(self) -> bool { return self.value; }
}

fn read(value: T) -> bool where T :- Read { value.as(Read).read() }
fn run_trait_quote() -> bool { read(Flag { value: true }) }
```

#### 代码生成器的程序契约（`requires` / `ensures` / `'old`）

代码生成函数自身支持用程序 `requires` 与 `ensures` 检验已绑定的 comptime 数据输入与不可变入口快照：

```flurry
pure comptime fn build(allowed: bool, .flag: bool = allowed) -> < |- bool >
where requires allowed and flag
{
    '(flag)
}

fn run_build() -> bool { ~<build(true)> }
```

```flurry
pure comptime fn checked(allowed: bool) -> < |- bool >
where ensures allowed and allowed == allowed'old
{
    return '(allowed);
}
```

规则与支持的契约表达式范围：

1. **执行时机与阶段边界**：定义端检查谓词为 `bool` 类型、无效应且纯属 comptime 阶段（严禁读取 quoted runtime 上下文绑定，即使未使用也须检查）；实际调用在显式实参和默认参数准备完成后、进入主体前检查 `requires`，在尾表达式或提前 `return` 构造完成代码后统一检查 `ensures`。失败立即中止生成且不交付代码，不终止的生成不触发后置条件；契约绝不交给 PTC。对 quoted code 结果对象本身的程序规格观察目前尚未接通。
2. **完成聚合体与 `'tag_name` 观察**：契约支持结构体、枚举（含 `'tag_name`）等完成输入，并在抽象类型上完成检查、代入完成数据求值，不因展开常量而改变合法性，也不重跑实参构造过程：

```flurry
struct Input { flag: bool }

pure comptime fn checked_input(input: Input, .copy: Input = input) -> < |- bool >
where requires input.flag,
      ensures copy.flag and copy'old.flag
{
    '(true)
}
```

3. **变参纯结构解构与 `and ... is ...`**：变参入口完成收集后，契约可通过纯结构解构（元组、结构体、匿名记录）与无效应的 `and ... is ...` 计算观察整包；位置实参、展开包与 `.items = ...` 走同一检查路径，契约绝不在收集未完成时提前求值。覆盖检查按计算结果类型验证后续模式（不为了证明覆盖而执行计算），带独立守卫或失败分支的 `let` 在契约内尚未接通。

```flurry
pure comptime fn all_ready(...items: Tuple<bool, bool>) -> < |- bool >
where requires do { let (first, second) = items; first and second }
{
    '(true)
}

fn run_all_ready() -> bool { ~<all_ready(...(true, true))> }
```

4. **契约中的穷尽 `match`、`or` 模式与计算模式**：

```flurry
enum State { ready(bool), closed }

pure comptime fn checked_state(input: State) -> < |- bool >
where requires (input match {
    .ready(flag) if flag => true,
    .ready(_) => false,
    .closed => false,
})
{
    '(true)
}
```

契约内的 `match` 支持字面量、枚举载荷、结构字段、绑定一致的 `or` 模式（如 `.left(flag) or .right(flag)`，在 trait 契约继承与 `quote` 方法展开时同时重映射候选绑定与出口绑定）以及无效应的 `and ... is ...` 计算模式（如 `flag and (not flag) is inverted`）；分类器检查模式内部的值依赖，避免把对函数参数的读取误分类为 PTC 命题。契约中的类型模式目前尚未接通。

#### 当前未接通能力汇总

以上所列仍**不是**完整的 CMTT 实现。代码值当前保存在 elaboration 的代码环境中；以下关键能力尚未接通，均不能据此宣称可用：

- 值子句的通用反向推断；
- 完整的方法生成器（如代码结果绑定契约等剩余边界）；
- 异构代码容器与 `Any`/`any` 代码见证恢复；
- 上下文多态（rank-1 上下文变量量化与实例化）；
- 依赖 runtime identity 的类型替换；
- 模式生成函数的完整参数协议、控制流协议与 `arm`/模板规则集合接入（局部模式代码的显式接口、别名、默认/显式成功输出连接及基础模式生成函数见[模式代码与 quoted arm](patterns-and-arms.md)）；
- 普通局部 `const` 已支持可冻结数据、`Type`、不可反驳聚合解构、数据 const 的编译期模式/守卫选择转 runtime 发散 `else`、函数声明身份及带图内共享身份的拥有型闭包环境快照；但 quoted code 仍要求无条件绑定，外部活跃指针及循环闭包图尚未接通。

下文各章节阐述的是 Flurry 的**完整语言规范契约**，绝不因适配当前实现子集而缩减任何语义要求。

---

## Intro

在系统编程与元编程实践中，仅把代码当作未经检查的字符串或弱类型 AST 片段来拼接，往往会把绑定歧义、作用域遮蔽、阶段越界和资源所有权冲突推迟到生成之后才暴露——甚至在生成规模扩大后演变为难以定位的宏展开错误。代码生成真正需要保存的不仅是语法树，还必须精确记录两类静态契约：

1. **它依赖哪些外部运行时绑定（上下文 Ψ）**；
2. **它在得到合法供应后交付何种结果类型、错误行、效应行与安全边界（结果接口 T）**。

Flurry 将 **CMTT（Contextual Modal Type Theory，上下文模态类型论）** 引入其核心语言层，把上述上下文接口直接编码进代码值的类型之中。这使得编译器在生成器尚未取得真实运行时输入之前，就能在定义期独立核验每一段开放代码（open code）的类型安全、绑定卫生与阶段隔离，让代码生成像编写普通泛型函数一样可组合、可推理。

在 CMTT 框架下，三类带上下文的代码各司其职、形成完整的对偶闭环：

- **表达式代码（`< Ψ |- T >`）**：*消费*上下文 Ψ 中的 runtime 绑定，在运行时交付类型为 T 的结果。
- **模式代码（`< T -| Ψ >`）**：*匹配*类型为 T 的 runtime 主语，并在匹配成功路径上*生产*一组新的绑定上下文 Ψ。
- **分支规则代码（quoted arm）**：将外部上下文 Γ、匹配模式、守卫与消费成功绑定 Ψ 的主体打包为不可拆分的原子单元，确保“匹配成功产出的绑定”与“主体消费的绑定”始终来自同一场匹配。

---

## 语法

CMTT 的核心表面语法由上下文模态类型、代码引用（quote）与代码接入（splice）三组产生式构成，完整全局文法参见[全局语法](../../../../docs/grammar/syntax)：

```text
contextual_expr_type    -> unsafe? < runtime_binding* |- expr >
contextual_pattern_type -> < expr -| runtime_binding* >
quote_expr              -> '(expr) | '[ substitution* ] (expr)
quote_pattern           -> '<pattern> | '[ substitution* ] <pattern>
splice_expr             -> ~<expr> | ~[ substitution* ] <expr>
splice_pattern          -> ~<expr> | ~[ substitution* ] <expr>
substitution            -> id = id
runtime_binding         -> id : expr
```

语法解析的关键规范细节：

1. **列表分隔符**：`runtime_binding*` 与 `substitution*` 中的多项均以逗号 `,` 分隔，允许尾随逗号。
2. **上下文分隔符与运算符消歧**：
   - 在表达式代码类型 `< Ψ |- T >` 中，`|-` 是 CMTT 的上下文推导分隔符（turnstile）；当 Ψ 为空时写作 `< |- T >`，表示不要求额外局部 runtime 输入的闭表达式代码。
   - 在模式代码类型 `< T -| Ψ >` 中，`-|` 是 CMTT 的模式导出分隔符，在上下文模式类型语法边界内按 CMTT 分隔符解析，不与表达式层的饱和减法运算符 `-|` 混淆（参见[运算符与后缀协议](../basics/operators.md)）。
   - 当 quote 主体包含需要 `unsafe` 上下文的操作时，安全限定前缀 `unsafe` 出现在左尖括号之前，记作 `unsafe < Ψ |- T >`（DR-0019）。
3. **Quote 语法形式**：
   - 表达式引用统一使用 `'(expr)` 或带显式端口暴露替换表的 `'[ substitution* ] (expr)`。
   - 模式引用统一使用 `'<pattern>` 或带显式输出端口映射的 `'[ substitution* ] <pattern>`。
   - 替换表 `id = id` 的**左侧**恒为代码接口对外暴露的端口名，**右侧**恒为当前作用域或内部主体中的绑定名，且右侧仅允许标识符（不接受带副作用的任意表达式）。
4. **Splice 操作数的阶段属性**：无论是表达式 splice（`~<expr>`）还是模式 splice（`~<expr>`），尖括号内的 `<expr>` 始终是一个**编译时（comptime）表达式**，它求值得到对应的表达式代码值或模式代码值。特别地，`splice_pattern` 的操作数并不是源码层面的模式字面量，而是产出 `< T -| Ψ >` 代码值的 comptime 表达式。

下表汇总全部 CMTT 核心语法形态及其所属阶段与用途：

| 语法形式 | 出现位置 | 所属阶段 | 语义作用 |
| --- | --- | --- | --- |
| `< x: T, y: U \|- R >` | 类型位置 | `comptime`（类型为 `Type`） | 表达式代码类型：要求按序供应 `x`、`y`，交付结果 `R` |
| `unsafe < x: T \|- R >` | 类型位置 | `comptime`（类型为 `Type`） | 携带 `unsafe` 能力传播的表达式代码类型，接入处须在 `unsafe` 上下文内 |
| `< T -\| a: A, b: B >` | 类型位置 | `comptime`（类型为 `Type`） | 模式代码类型：匹配 `T`，成功路径产生新绑定 `a`、`b` |
| `'(expr)` | `comptime` / 局部 `const` 表达式 | 求值为 `comptime` 代码值 | 引用 `expr` 并保留其声明来源与外层绑定身份 |
| `'[port = local](expr)` | `comptime` / 局部 `const` 表达式 | 求值为 `comptime` 代码值 | 引用 `expr` 并将内部 `local` 暴露为可重定向接口端口 `port` |
| `'<pattern>` | `comptime` / 局部 `const` 表达式 | 求值为 `comptime` 代码值 | 引用模式 `pattern`，检查其成功输出绑定 |
| `'[out = inner]<pattern>` | `comptime` / 局部 `const` 表达式 | 求值为 `comptime` 代码值 | 引用模式并将内部成功绑定 `inner` 暴露为接口端口 `out` |
| `~<code>` | `runtime` 表达式或模式位置 / quote 主体内 | 操作数在 `comptime`，主体接入 `runtime` | 按默认绑定对应接入代码主体 |
| `~[port = target]<code>` | `runtime` 表达式或模式位置 / quote 主体内 | 操作数在 `comptime`，主体接入 `runtime` | 按同时替换表将端口 `port` 重定向至 `target` 后接入 |

---

## 正式定义

### 两种阶段，三种代码

Flurry 的 CMTT 严格限定为**两阶段模型（two-stage model）**：编译时（`comptime`）与运行时（`runtime`）。

- **所有 quoted code 都是纯粹的 `comptime` 值**：生成器在编译时创建、存储、传递、条件选择与组合这些代码值；被引用代码的主体则只在接入后的目标程序中于 `runtime` 执行。
- **绑定身份与运行时值分离**：在 quote 中引用一个外层 runtime 绑定（例如函数形参 `value: i32`）保存的是该绑定的**编译期符号身份与类型契约**，绝不意味着生成器能够在编译期读取该对象未来的运行时内容。
- **不提供第三阶段或运行时代码对象**：不能在运行时动态构造通用 quote 值，也不能通过 `Any` 把仅有编译期表示的代码值塞进运行时结构体或变量中。

三种代码类别的接口方向与使用边界如下：

| 类别 | 接口记号 | 接口方向 | 接入位置 | 控制与绑定特性 |
| --- | --- | --- | --- | --- |
| **expr**（表达式代码） | `< Ψ \|- T >` / `unsafe < Ψ \|- T >` | 给定输入上下文 Ψ，交付结果 T | 表达式位置 | 封闭控制边界（DR-0019）；错误行 `!E` 与效应行 `#Eff` 体现在 T 中 |
| **pattern**（模式代码） | `< T -\| Ψ >` | 匹配主语 T，成功时产出新上下文 Ψ | 模式位置（`let`、`match` 等） | 每次接入新鲜化 Ψ；失败路径完全不可见 Ψ |
| **arm**（规则代码） | 内部记号 Arm(Γ; T; Ψ; U) | 在外部上下文 Γ 下匹配 T，成功产出 Ψ 并在 Γ, Ψ 下交付 U | 函数级模式分支或 `match` 中的 `use` 规则导入 | 将模式、守卫、成功绑定与主体绑定为整体，杜绝跨匹配混用 |

### 有序且仅限运行时的上下文 Ψ

上下文 Ψ = (x_1 : T_1, x_2 : T_2, …, x_n : T_n) 是一组**按依赖次序排列的 runtime 绑定列表**，具有四条核心不变量：

1. **仅限 runtime 绑定**：`Type`、代码值、属性元数据以及生成器自身的 comptime 状态均驻留在编译期环境 Δ 中，永远不得作为成员出现在 Ψ 里。
2. **有序依赖（Telescope）**：靠后绑定 `x_k` 的类型 `T_k` 可以合法地依赖靠前绑定 `x_1, …, x_(k-1)` 所携带的运行时依赖身份（runtime identity，例如依赖某个运行时分配器或长度见证），但这种类型层面的依赖关系依然不赋予生成器读取对象运行时内存的权限。
3. **非行类型（Not a Row）**：Ψ 是带依赖次序的绑定上下文，不是可无序合并的错误行 `!E` 或代数效应行 `#Eff`；重排两个存在依赖关系的绑定会破坏良构性。
4. **空上下文不等于纯计算**：`< |- T >` 仅表示该表达式不需要来自接入点的额外局部 runtime 绑定，绝不意味着该表达式没有 I/O、全局状态访问、内存副作用或代数效应；纯性、错误行与效应行由结果类型 T 与函数契约独立刻画。

### Rank-1 上下文多态

上下文多态在 Flurry 中采用 **Rank-1 量化**策略：

- **允许的形式**：上下文变量 Ψ 仅在生成器函数或模板声明的最外层进行全称量化（记作 ∀ Ψ, T. Expr(Ψ, T) → Expr(Ψ, T)）。同一生成器可以在不同调用点分别实例化为不同的具体上下文（例如一次用于 `< x: i32 |- i32 >`，另一次用于 `< a: bool, b: u8 |- bool >`）。
- **不提供的形式**：不支持将尚未实例化的高秩上下文多态方案（如 ∀ Ψ. Expr(Ψ, T)）当作一等参数传给普通单态代码参数，进而在函数体内部按任意多个不同上下文自由实例化。
- **与 `Any` / `any` 的边界**：`Any` 与 `any` 是编译期通配描述，绝不是隐式引入的新上下文量化变量；不能试图把一个高秩多态方案藏进 `Any` 来绕过 Rank-1 限制。

### 单洞（Single-Hole）约束

为了在保持强静态推理与线性诊断复杂度的同时避免隐式上下文爆炸，Flurry 对每段 quote 施加严格的**单洞约束**：

1. **基本计数规则**：每份 `'(...)`、`'[...](...)`、`'<...>` 或 `'[...]<...>` 的 runtime 主体中，**至多包含一个代码接入点**。
2. **全部控制路径合并计数**：同一个 quote 主体内的块、嵌套 lambda 以及 `if`/`match`/`when` 的互斥分支均归属于这份主体；在 `if cond { ~<a> } else { ~<b> }` 中，尽管运行时只会执行其中一支，但它依然包含**两个**接入点，必须被拒绝。重复 splice 同一个代码变量两次（如 `~<a> + ~<a>`）同样计为两个接入点。
3. **隐式接入与协议聚合**：
   - 在 quote 主体内部直接调用一个 `quote fn` 计作**一个隐式接入点**（该 `quote fn` 自身的函数体独立检查单洞）；
   - 在 `match` 中通过带 arm 接入协议的 `use rule_set` 导入有限规则集合时，整条 `use` 导入规则计作**一个接入点**，不按规则集合中展开的分支数量累计。
4. **不计入当前 quote 洞数的位置**：
   - `~<comptime_expr>` 尖括号内部的 comptime 计算（即使其中又构造了另一份独立 quote）属于编译期子树，不计入外层 runtime 主体的洞数；
   - 普通 `fn`（非 quote、非 `quote fn`）的函数体不是 quote，可以合法地包含任意多个独立的 `~<...>` 或 `quote fn` 调用。
5. **不限制最终程序规模**：单洞约束的是**单层 quote 模板的接入拓扑**，绝不限制生成器最终能组装出多少条语句、多少层嵌套分支或多少个自动机状态——通过在 `comptime` 循环中反复用新 quote 包裹上一层代码值（单洞链），即可生成任意大小的有限程序（详见[组装有限程序](program-construction.md)）。
6. **禁止以事后优化豁免**：即使后端常量折叠或死代码消除最终会删掉某个分支里的 splice，编译器仍在 elaboration 阶段直接拒绝双洞 quote。

### 与其他核心子系统的边界交互

CMTT 并非孤立的语法糖，它与 Flurry 的类型系统、资源管理、代数效应与程序验证层保持清晰的正交分工：

| 交互子系统 | 协作方式 | 明确禁止的越界行为 |
| --- | --- | --- |
| **跨阶段数据传递（`Splice`）** | `Splice` 负责普通数据值从 `comptime` 转换到 `runtime`；CMTT `~<...>` 负责代码主体与绑定上下文的接入（参见[跨阶段值传递](../comptime/quoting-and-splicing.md)） | 为类型实现 `Splice` 不会自动赋予其代码类别、上下文接口或控制流合法性 |
| **类型命题约束（PTC）** | PTC 仅处理代码接口与泛型实例化中的类型等式、trait 约束与范式头比较（不展开 normal-form 头） | 不将绑定身份映射、内存有效性、资源清理顺序或程序状态契约交由 PTC 求解 |
| **程序验证层（`requires`/`ensures`）** | 负责验证生成器的数据前置/后置契约以及 `quote fn` 展开后的运行时程序契约 | 生成器契约不得观测 quoted runtime 上下文；`Any` 相容性不替代内存或状态验证 |
| **资源管理（`Once`/`Drop`/可达性）** | 代码值的共享/别名只发生在编译期；接入展开后的真实控制流接受完整的移动、别名、可达性与逆序清理检查 | 重复接入引用同一 runtime owner 的代码值若导致二次移动，必须在接入后拒绝 |
| **错误处理与代数效应（`!E` / `#Eff`）** | quote 内未处理的错误与效应如实汇总到代码结果类型 T（如 `< Ψ \|- !IoErr #Log u32 >`），接入点须提供匹配环境 | 禁止在 `'(...)` 中借未闭合 `return`/`resume` 越界逃逸出封闭控制边界（DR-0019） |
| **安全分级（`safe`/`unsafe`/`verified`）** | quote 内出现 `unsafe` 操作时自动传播为 `unsafe < Ψ \|- T >`，要求接入点处于 `unsafe` 上下文（参见[安全模型](../program-verification/safety.md)） | 普通安全 `comptime fn` 不得借 quote 将 `unsafe` 代码静默注入 `safe` 函数 |

### 阅读路线

本主题的完整规范拆分为以下六篇专题文档，按从基础机制到实战构造的顺序组织：

| 文档 | 核心内容 |
| --- | --- |
| [代码引用与阶段](quotation-and-stages.md) | 封闭与开放代码、两阶段隔离、Rank-1 上下文多态、单洞计数与 `unsafe` 边界 |
| [上下文与替换](contexts-and-substitution.md) | 有序上下文 Ψ、默认对应、显式端口暴露与同时替换、新鲜绑定与 DR-0019 控制边界 |
| [模式与 quoted arm](patterns-and-arms.md) | 模式代码 `< T -\| Ψ >`、成功上下文新鲜化、配对定向检查、模式生成器与规则集合接入 |
| [Any 与代码见证](any-and-code-evidence.md) | `Any`/`any` 四种信息状态、静态描述与实际见证恢复、同值证据与安全接入 |
| [Quote 函数与模板](quote-functions-and-templates.md) | `quote fn` 参数化代码、普通实参一次求值、逻辑返回边界、`template` 两层复用与 `use` 规则接入 |
| [组装有限程序](program-construction.md) | 单洞链循环构造、有限状态分派与带回边正则自动机完整示例 |

---

## 常见示例

### 基础闭代码与开放代码接入

最简单的闭代码不依赖任何局部 runtime 绑定，其上下文为空（`< |- u32 >`）：

```flurry
pure comptime fn answer_code() -> < |- u32 > {
    '(42u32)
}

fn answer() -> u32 {
    ~<answer_code()>
}

test answer_basic {
    println("{}", answer());
}
```

`answer_code()` 在编译期返回一个闭表达式代码值；`answer()` 中的 `~<answer_code()>` 将字面量计算 `42u32` 直接接入目标程序并在运行时交付 `42`。目标可执行文件中不存在任何通用的运行时代码对象。

当代码片段需要读取来自调用处的运行时输入时，使用开放代码类型声明上下文端口，并在接入处通过显式替换表供应绑定：

```flurry
fn increment(value: i32) -> i32 {
    const code: < x: i32 |- i32 > = '(x + 1i32);
    ~[x = value]<code>
}

test increment_open {
    println("{}", increment(41i32));
}
```

这里 `x: i32` 是代码接口的虚拟端口，`value` 是 `increment` 的真实运行时形参；`~[x = value]<code>` 将接口中的 `x` 替换为 `value`，生成等价于 `value + 1i32` 的目标代码，测试输出 `42`。

#### 常见错误与拒绝示例

以下独立片段展示了四类在定义期或接入期必然被编译器拒绝的典型误用：

```flurry
-- 拒绝例 1：违反单洞约束（即使两个 splice 位于互斥分支）
pure comptime fn bad_branch(
    cond: < |- bool >,
    left: < |- i32 >,
    right: < |- i32 >,
) -> < |- i32 > {
    '(if ~<cond> { ~<left> } else { ~<right> })
}

-- 拒绝例 2：未闭合的 return 违反普通 quote 的封闭控制边界（DR-0019）
fn bad_early_return(flag: bool) -> i32 {
    const snippet: < flag: bool |- i32 > = '(do {
        if flag { return 0i32; }
        1i32
    });
    ~[flag = flag]<snippet>
}

-- 拒绝例 3：在 safe 函数中直接接入 unsafe 代码
fn bad_unsafe_splice(ptr: *u32) -> u32 {
    const load: unsafe < p: *u32 |- u32 > = '(unsafe { p.* });
    ~[p = ptr]<load>
}

-- 拒绝例 4：替换表右侧使用带计算的表达式而非标识符
fn bad_subst_rhs(a: i32) -> i32 {
    const code: < x: i32 |- i32 > = '(x * 2i32);
    ~[x = a + 1i32]<code>
}
```

正确的改写方式分别是：使用单洞链或带接口契约的组合模板代替多洞 quote；把控制退出保留在 `quote fn` 或显式结果类型（如 `?i32` / `!Err i32`）中；将 `unsafe` 接入点包裹在 `unsafe { ~[p = ptr]<load> }` 内；以及先用 `let next = a + 1i32;` 建立绑定再写 `~[x = next]<code>`。

---

### 生成器方法的当前实现范围

除了自由函数，CMTT 生成器也可以作为 **trait 方法** 与 **固有（inherent）静态/值接收者方法** 声明和分派。本小节逐项说明当前已接通的生成器方法能力、分派规则与契约边界。

#### 1. Trait 生成器方法与默认正文

trait 可以同时包含普通 runtime 方法与 `comptime fn` 代码生成器方法，并可为生成器方法提供默认正文；普通方法（如下例中的 `ready`）继续走常规 trait 调用路径：

```flurry
trait CodeBuilder {
    comptime fn build(code: < x: bool |- bool >) -> < x: bool |- bool > {
        code
    }
    fn ready(self) -> bool;
}

struct Builder {}

impl CodeBuilder for Builder {
    fn ready(self) -> bool { true }
}

fn builder_ready() -> bool {
    Builder {}.as(CodeBuilder).ready()
}

fn builder_flag(value: bool) -> bool {
    const original: < x: bool |- bool > = '(x);
    const code = Builder.as(CodeBuilder).build(original);
    ~[x = value]<code>
}
```

trait 生成器方法的核心规则如下：

- **无默认正文与实现兼容检查**：省略默认正文时，生成器方法以分号 `;` 结尾，`impl` 必须提供兼容实现。接口兼容性检查严格核对数据/代码参数类别、上下文接口、固定依赖与结果类型；默认参数与正文即便未被调用也必须通过定义检查。
- **公开接口优先原则**：静态 trait 调用始终采用 **trait 声明** 中的参数名、默认值与契约，再将准备好的实参映射到所选中的 `impl` 实现。实现内部允许为数据参数和代码端口改名，返回结果自动重映射回公开接口，同时保留合法的默认上下文连接；输入生产函数全程仅执行一次。
- **父 trait 查找边界**：访问父 trait 成员仍要求调用者请求的子 trait 视图成立——仅实现了父 trait 不能取得经由子 trait 视图调用的资格。泛型生成器与 trait 默认正文可依据已声明的 trait bound 检查成员调用，到实际 invocation 时再选择具体实现，绝不生成 runtime 的代码对象虚分派。
- **剩余边界**：生成器方法的代码结果绑定契约等高级能力仍有明确的实现限制，但这些限制不改变完整语言契约。

#### 2. 固有静态生成器方法与容器 `Type` 参数

固有静态生成器方法可声明于 `struct`/`enum` 内部或独立 `impl` 块中，容器与方法自身均可携带 `Type` 参数（显式给出或由实参推导）：

```flurry
struct CodeBuilder {}

impl CodeBuilder {
    comptime fn forward(code: < input: T |- T >) -> < result: T |- T >
    where T
    {
        code
    }
}

fn forward_flag(value: bool) -> bool {
    const original: < x: bool |- bool > = '(x);
    const code = CodeBuilder.forward(original);
    ~[result = value]<code>
}
```

调用过程先选择适用的固有 `impl` 并检查可见性权限，随后进入生成器共用的参数推导、默认参数、变参展开与属性收集流程。无类型标注的局部 `const` 同样能准确识别其返回的代码类型。数据实参必须在 comptime 求值（禁止传入 runtime 数据，亦禁止把生成器方法取作普通函数值）。

容器父级 `Type` 参数自动替换代码上下文、数据参数及正文中的类型，且方法自身的默认 `Type` 参数可以引用父级参数：

```flurry
struct TypedBuilder where T {}

impl TypedBuilder<T> where T {
    comptime fn build(code: < |- U >) -> < |- U >
    where .U: Type = T
    {
        code
    }
}

fn generated_flag() -> bool {
    const code = TypedBuilder<bool>.build('(true));
    ~<code>
}
```

此处 `T` 来自已选中的容器实例 `TypedBuilder<bool>`，方法自己的 `.U` 默认取 `T`。同一方法以不同容器实例调用时各自取得独立的 invocation 类型环境，递归调用绝不会覆盖外层的类型绑定。

#### 3. 值接收者与 `self` 值引用语义

生成器方法可以接收编译期对象作为 `self` 接收者（要求该对象属于受支持的数据域；runtime 对象绝不能借方法调用语法溜入代码生成阶段）：

```flurry
struct FlagBuilder { flag: bool }

impl FlagBuilder {
    comptime fn build(self) -> < |- bool > {
        let flag = self.flag;
        '(flag)
    }
}

fn generated_value() -> bool {
    const code = FlagBuilder { flag: true }.build();
    ~<code>
}
```

求值与语义规则：

- 接收者表达式按源码顺序先于其余显式实参**求值一次**；
- `trait` 方法同样支持声明 `self`，通过 `builder.as(Build).build()` 选择实现，trait 默认正文中的 `self` 转调复用同一接口检查；
- 变参展开、属性调用和代码参数的上下文连接沿用既有规则；
- **comptime 值引用 `self`（无 `*self`）**：所有 comptime 生成器方法一律使用 `self` 值引用语义——正文直接读写 `self` 及其字段，写回结果同步反映到调用方槽位中；在 comptime 方法签名中声明 `*self` 指针接收者会被直接拒绝。

#### 4. 方法值子句与 Trait 自身值参数

生成器方法可以声明自己的值子句；在通过 trait 调用时，依然以 **trait 公开声明** 的参数名与默认值为准：

```flurry
trait EnabledBuilder {
    comptime fn build() -> < |- bool > where .enabled: bool = true;
}

struct SwitchBuilder {}

impl EnabledBuilder for SwitchBuilder {
    comptime fn build() -> < |- bool > where .flag: bool = false {
        '(flag)
    }
}

fn default_enabled() -> bool {
    ~<SwitchBuilder.as(EnabledBuilder).build()>
}
```

上例返回 `true` 而非 `false`，因为调用通过 `EnabledBuilder` 公开接口发生，采用的是 trait 声明的 `.enabled = true`，再按位置对应传给 `SwitchBuilder` 实现中的 `flag`。

值子句的域可以依赖前序 `Type` 子句（如 `where T, value: T`）；即使实现正文未使用该值，实现签名仍必须匹配其声明域（绝不能把 `bool` 值参数悄悄换成 `Type` 参数）。引用值子句的布尔前置条件属于程序验证规格，绝不送入 PTC；而比较带值索引的 normal-form 类型属于类型命题，仍保持不展开范式头。

trait 自身声明的值参数同样可被方法正文与方法默认值引用：

```flurry
trait ConfiguredBuilder where enabled: bool {
    comptime fn build() -> < |- bool > where .flag: bool = enabled {
        '(flag)
    }
}

struct ConfiguredSwitch {}
impl ConfiguredBuilder<true> for ConfiguredSwitch {}
impl ConfiguredBuilder<false> for ConfiguredSwitch {}

fn configured_flag() -> bool {
    ~<ConfiguredSwitch.as(ConfiguredBuilder<true>).build()>
}
```

`ConfiguredBuilder<true>` 与 `ConfiguredBuilder<false>` 两个实例分别维护各自的值环境；在一次调用内部嵌套调用另一实例后，外层仍完整保留原绑定。父 trait 继承同样保留这些值参数。默认值在包含父级绑定的完整环境中接受定义检查，调用时显式传入实参无法掩盖错误的默认值定义。

#### 5. Trait 生成器实现的程序前置条件兼容性证明

生成器 `impl` 在重写 trait 方法时遵守契约逆变原则：**实现不得加强 trait 的程序前置条件**。这一检查在**定义阶段**执行，即便该方法尚未被调用：

```flurry
trait SizedBuilder {
    comptime fn build(count: u8) -> < |- bool >
    where requires count > 10;
}

struct SmallBuilder {}

impl SizedBuilder for SmallBuilder {
    comptime fn build(n: u8) -> < |- bool >
    where requires n > 0
    {
        '(true)
    }
}
```

- **合法放宽（上例）**：接口要求 `count > 10`，实现仅要求 `n > 0`；在将参数按绑定身份重映射并代入父 trait 值实参后，`count > 10 ==> count > 0` 可由程序验证器证成，因此接受。
- **非法加强（拒绝例）**：若将实现改为 `where requires n > 20`，因为 `count = 15` 满足接口却违背实现前置条件，定义期直接拒绝。
- **省略实现前置条件**：若实现未显式写 `requires`，则默认沿用接口契约，trait 调用仍按公开前置条件检查。

兼容性证明的技术边界与版本化推理规则：

1. **定义性同步验证**：证明不仅核验蕴含关系，还验证谓词自身的定义性（例如除法分母非零）。证明过程仅读取 comptime 数据，绝不把代码参数的 runtime 上下文当作可用程序事实，也不送入 PTC。
2. **有界程序验证器与 `Unknown` 拒绝**：当前检查复用有预算限制的程序验证器。任意精度 `Integer` 的单边比较可参与推导（如 `n > 10` 推出 `n > 0`），当同一程序值同时获得有限上下界时会建立区间供后续多项式推导使用。单边事实严格绑定于程序值的**版本号**：一旦变量被重新赋值，旧事实立即失效；分支合并后仅保留两侧共同成立的事实。遇到尚未支持的谓词、缺乏边界或预算耗尽时，验证器返回 `Unknown` 并**拒绝**兼容性证明（保留具体原因），绝不将 `Unknown` 乐观视为通过。
3. **公开后置条件与写入隔离**：选定实现返回后，公开 `ensures` 按该次调用的退出参数状态检查，`'old` 仍引用公开调用入口建立的独立快照。表达式生成器、pattern 生成器与 contextual data consumer 共享这一分派边界。普通按值数据参数在实现内的修改不写回调用者对象；comptime `self` 值引用则保留其写回语义。代码结果绑定契约目前仍未实现。

#### 6. 消费 Quoted Code 并返回 Comptime 数据的 `self` 值引用方法

除了“产出代码”的生成器，接收 quoted code 并返回普通 comptime 数据的上下文检查/分析方法同样支持 `self` 值引用接收者：

```flurry
struct Inspector { seen: bool }

impl Inspector {
    comptime fn inspect(self, code: < |- bool >) -> bool {
        self.seen = true;
        true
    }
}

comptime fn build_checked() -> < |- bool > {
    var reader = Inspector { seen: false };
    const accepted = reader.inspect('(true));
    let updated = reader.seen;
    '(accepted and updated)
}
```

固有方法、显式 trait view 与 trait 默认方法转发复用完全一致的接收者准备规则：接收者先求值一次，再按源码顺序准备位置、具名或展开实参；显式类型调用形式（如 `Inspector.inspect(reader, '(true))`）亦受支持。此类方法仍属于 contextual 方法，**不得**擦除其代码参数接口并当作普通函数值保存。

#### 7. 单边整数条件传递与低次多项式精确来源推理

在生成器与程序契约验证中，单边整数条件能够沿 comptime 局部副本、函数参数、返回值与元组解构精确传递：

- **值身份与版本隔离**：按值复制建立新的值身份，后续修改原变量不会破坏副本已经携带的事实；经 `self` 值引用方法就地改写的局部对象则立即失效旧事实。在缺少有限上下界时，精确复制等式仍作为程序规格证据保留，绝不凭空从等式虚构有限区间。`Integer` 始终留在 comptime，比较运算必须在编译期完成，再把 `bool` 等可交付标量提升进 runtime。
- **次数 ≤ 3 的多项式精确来源**：对于次数不超过三次的 comptime 整数多项式表达式（如 `n + 1`、`n * n`、`x * y * z + x`），验证器在局部绑定、返回值及元组字段上保留其精确代数来源——即使缺少有限上下界，只要各输入版本号仍有效，该精确关系就不会被抹去。
- **版本感知的公共项消去**：比较不等式两边时，验证器可先消去相同的多项式项（例如直接证成 `n + 1 > n` 或 `n * n + 1 > n * n`，无需给 `n` 提供有限区间）。消项前**必须**核对每个输入项的版本号：若原变量已被改写，即使表面变量名在代数上似乎能相消，也严禁使用过期证据（需引用入口值时必须显式写 `n'old`）。
- **不可满足路径与保守边界**：形如 `n < n` 的不可满足条件会将对应假设路径标记为不可达。该推理层不承诺求解任意无界高次多项式不等式，且精确表达式证据绝不替代溢出检查或除零检查。

#### 8. 契约中的关联标量观察

生成器方法的程序契约允许读取 trait 关联标量（`assoc` 常量），且 trait 实例参数构成观察身份的组成部分：

```flurry
trait Flags where enabled: bool {
    assoc flag: bool = enabled;
}

struct Holder where enabled: bool {}

trait Builder where enabled: bool {
    comptime fn build(code: < x: bool |- bool >) -> < x: bool |- bool >
    where requires Holder<enabled>.as(Flags<enabled>).flag,
          ensures Holder<enabled>.as(Flags<enabled>).flag
    {
        code
    }
}

impl Builder<enabled> for Holder<enabled> where enabled: bool {}
impl Flags<enabled> for Holder<enabled> where enabled: bool {}

fn invert(value: bool) -> bool {
    const original: < source: bool |- bool > = '(not source);
    const code = Holder<true>.as(Builder<true>).build(original);
    ~[x = value]<code>
}
```

上例先在生成阶段检验 `Holder<true>.as(Flags<true>).flag`（求值为 `true`），满足后才交付代码；返回代码仍依赖显式 runtime 端口 `x`，直到 `~[x = value]<code>` 接入后才在运行时读取 `value`。若将调用切换为 `Holder<false>.as(Builder<false>).build(original)`，则在前置条件检查阶段立即拒绝，绝不能借 `Flags<true>` 的事实来蒙混过关。显式实现可改名数据参数和代码端口，但不能增加公开契约推不出的条件；后置条件在交付代码时同样实际核验。需要注意的是，这些契约条件观察的是编译期关联标量，并不构成对返回代码对象自身的相等比较，也不为生成后的 runtime 程序凭空添加额外假设。

---

## 与 Rust / Zig / C / C++ 的关键设计对比

不同系统编程语言在编译期代码生成领域选择了不同的设计重心与抽象层次：

| 语言与机制 | 代码表示与组合方式 | 与 Flurry CMTT 的核心差异 |
| --- | --- | --- |
| **C 预处理宏** | 基于词法 token 流的文本替换 | 不携带类型与作用域边界，替换后才能发现类型与名称捕获问题；Flurry 在 quote 构造期即验证上下文类型与卫生身份 |
| **Rust 声明宏 / 过程宏** | 卫生的 token 树与语法片段（`expr`、`pat` 等） | 提供词法卫生与片段分类，但不将“所需 runtime 绑定上下文”和“模式导出的成功绑定上下文”编码为一等模态代码类型（见 [Rust 声明宏](https://doc.rust-lang.org/reference/macros-by-example.html)） |
| **C++ 模板** | 基于类型/常量参数的模板实例化与特化 | 可按编译期输入生成不同代码，但不提供独立的开放代码值、显式上下文替换表及单洞组合模型 |
| **Zig `comptime`** | 在编译期执行普通控制流与类型构造进行特化 | 可围绕编译期已知参数生成特化分支，但不提供将开放 runtime 片段作为一等模态值传递及模式上下文导出的接口（见 [Zig comptime](https://ziglang.org/documentation/master/#comptime)） |
| **Flurry CMTT** | 上下文模态代码值 `< Ψ \|- T >` / `< T -\| Ψ >` + `quote fn` + `template` | 将 runtime 上下文依赖、模式输出绑定、`unsafe` 安全级别、效应/错误行与单洞拓扑直接纳入静态类型系统 |

在形式化理论渊源方面，显式上下文与同时替换的核心思想可参照 [Contextual Modal Type Theory](https://www.cs.cmu.edu/~fp/papers/tocl07.pdf) 与[上下文多态扩展](https://arxiv.org/abs/1801.09225)。需要明确的是，Flurry 中的模式代码（`< T -| Ψ >`）、quoted arm、单洞约束、DR-0019 封闭控制边界以及与 `Any`/`any` 的接合机制均由本规范主题自身独立规定，**不从上述论文自动继承其元理论定理或扩展假设**。

---

## 运行时实现设计引导

在目标机器与运行时执行层，CMTT 的设计目标是**零运行时代码对象开销**与**完全保留常规资源/控制语义**：

1. **无运行时 quote 对象或源码解释器**：
   - 运行时只执行已经完成接入与物化的目标程序；
   - `quote` 构造本身不要求在运行时分配代码对象、维护代码元数据或在目标二进制中嵌入解释器。
2. **常规执行契约原样保持**：
   - 接入后展开得到的普通函数调用、条件分支、对象访问、错误传播、代数效应处理以及 `Drop` 逆序清理完全遵守常规 Flurry 运行时语义；
   - 编译器不得借“这段代码来自 `comptime` 生成器”为由省略接入后的可观察副作用、错误处理或清理动作。
3. **代码共享不等于运行时资源共享**：
   - 在编译期对同一份代码值创建多个别名，或在不同位置多次接入同一份代码，仅代表复用代码模板结构；
   - 如果两次接入都引用了同一个 runtime owner（或通过显式替换将同一仿射对象同时供给两个端口），生成后的真实控制流必须完整接受移动检查、独占访问检查与清理调度——任何非法二次消费都会在编译期被拒绝，绝不会在运行时退化为隐式复制或双重释放。
4. **控制边界与栈帧布局**：
   - `quote fn` 的逻辑返回边界通过私有结果汇合出口实现，无需保留真实机器调用帧，但实参求值次序、局部临时对象寿命与异常退出清理必须与一次逻辑调用的可见语义完全一致。

---

## 编译器实现引导

### 核心内部表示与检查职责划分

编译器在前端 elaboration 与 IR 层严格分离以下六类正交信息，确保任何优化或缓存步骤都不混淆阶段与语义：

1. **阶段环境（Stage Environment）**：区分当前处于 `comptime` 生成器环境还是 `runtime` 主体环境，防止 runtime 值逆流或 `Type`/代码值泄漏到目标程序。
2. **运行时绑定上下文（Ψ）**：记录每个端口的声明身份、类型、在依赖次序中的位置、是自由端口还是固定外部依赖，以及默认绑定连接表。
3. **代码类别（Code Kind）**：显式区分 `expr`、`pattern` 与 `arm`，杜绝跨类别误接。
4. **安全级别（Safety Propagation）**：追踪 `unsafe < Ψ |- R >` 标记并在 splice 接入点核对目标安全上下文。
5. **结果契约（Result Contract）**：完整保存结果类型、未处理错误行 `!E` 与代数效应行 `#Eff`。
6. **控制接口（Control Interface）**：在普通 `'(...)` / `'<...>` 边界强制执行 DR-0019 封闭控制边界（拒绝未闭合的 `return`/`break`/`continue`/`resume`），并为 `quote fn` 建立独立的逻辑完成汇合点。

下表列出当前 `luna` 编译器内部用于支撑 CMTT 的关键数据结构与不变量：

| 内部结构 / 模块 | 核心职责 | 必须维持的架构不变量 |
| --- | --- | --- |
| `ExpressionCodeInterface`（`SemanticPool` / FCU） | 保存表达式代码的上下文端口、固定依赖与结果类型 | 上下文身份与连接关系不交由 PTC 求解；类型比较严格保留 normal-form 头 |
| `CodeFunctionSignature` 与 `CodeInput` | 表达完整生成器签名，显式区分 comptime 数据参数与代码参数 | 统一入口替换全部参数与输出；绝不把代码参数的 runtime 结果类型误当作该参数自身类型；替换失败绝不发布半完成接口 |
| `MethodSignature` | 显式区分普通 callable 方法与生成器方法签名，保留该类别参与泛型替换 | 普通函数摘要、协议入口、解释执行与 IIR 调用必须取得普通 callable 签名；禁止借这些入口抹去代码上下文 |
| `quote_templates`（FCU） | 独立存储已检查的 `quote fn` 模板正文（dump 为 `(quote-template ...)`） | 模板绝不进入 runtime 可执行函数入口表；不可取作函数指针 |
| `ComptimeSlots` | 生成器局部数据帧与 comptime `self` 值引用存储 | 不引入源语言指针类型；接收者求值一次，写回直接同步至调用方槽位；失败回滚不发布部分状态 |
| 复制与展开预算追踪器 | 统一计量类型结构、端口名称、连接表、循环展开、快照建立与 trait 转发工作量 | 超限立即中止生成并报告展开链与来源，不发布部分结果，不回退为 runtime 调用 |

关于 trait 兼容性、方法分派与环境管理的详细实现约束：

1. **trait 代码签名兼容性分支**：比较两个生成器方法签名时，先核对数据/代码参数类别、上下文对应、固定依赖与默认连接，再核对其中涉及的类型等价；上下文绑定身份与连接关系绝不转交 PTC，类型等价始终保留 normal-form 头。
2. **声明检查与产物隔离**：源码中的静态与值接收者生成器方法声明、实现签名检查和默认正文检查均支持引用 `Self` 与父级类型参数；生成阶段成员仅驻留在 elaboration 的接口世界中，在交付普通执行产物时被完全移除（同一 trait 上的普通 runtime 方法与普通 comptime 数据方法仍正常保留）。
3. **固有与静态 trait 分派流水线**：
   - 固有静态生成器方法走实现选择、证据校验与统一生成器参数路由；父级 `Type` 参数放入 invocation 局部环境，绝不改写共享生成器声明；签名替换随正文/默认值环境传递，调用结束或失败后立即恢复外层环境。
   - 静态 trait 分派先按**公开接口**建立输入帧并检查公开 `requires` 契约，再按位置与身份映射到选中的实现帧；实现返回结果重映射回公开接口后再检查公开 `ensures` 契约。
   - 值接收者通过相同的编译期数据准备流程成为首个输入：类型预检仅取类型证据，接收者表达式本身先于其余显式实参求值一次。
4. **父级值参数与 `self` 值引用**：方法值子句的域保存于共享代码签名，实例化严格区分 `Type` 与 comptime 值两类参数；trait 父级值参数在定义期保留抽象数据绑定并在调用时按声明域物化，**只有 `Type` 捕获加入类型相等假设**。泛型 `impl` 中从 nominal subject 推导出的父级值参数可直接传入生成器环境；comptime 生成器方法的 `self` 统一采用 `ComptimeSlots` 值引用语义，禁用 `*self` / `self.*`。
5. **接入后二次全检**：splice 恢复接口、检查 `unsafe` 上下文、建立同时替换并新鲜化内部绑定后，生成的目标程序必须完整经过阶段、类型、错误/效应、可达性与资源所有权检查；普通 `Splice` trait 的跨阶段数据转换绝不能替代 CMTT 代码接入检查。

---

### 值索引 Nominal 类型、泛型 Impl 推导与开放记录一致性

CMTT 生成器与带值索引的 nominal 类型（`struct`/`enum`/`newtype`）深度协同，使编译期配置可以直接编码到名义类型身份中并驱动固有与 trait 生成器分派。

#### 1. 已完成值索引的具体 Impl 选择

`struct` 与 `enum` 支持已完成的值索引，不同标量索引构成完全独立的 nominal 类型身份，从而支持具体索引上的互斥固有生成器方法：

```flurry
struct Flag where tag: bool {}

impl Flag<true> {
    comptime fn build() -> < |- bool > { '(true) }
}

impl Flag<false> {
    comptime fn build() -> < |- bool > { '(false) }
}

fn run() -> bool {
    ~<Flag<true>.build()> and not ~<Flag<false>.build()>
}
```

规则与边界：

- 全面支持混合 `Type`/值子句、引用前序 `Type` 参数的依赖值域、具名默认子句以及字段默认值。
- 具体布局入口重新核验声明值域：定宽整数索引**绝不允许**通过静默截断进入声明域（例如 `256` 不能截断为 `u8` 索引 `0`）。
- 不同已完成标量索引的名义身份可直接用于具体 `impl` 的互斥性判断——这是基于已完成常量的结构身份区分，**不是**把一般值计算或程序规格送入 PTC。
- `newtype` 同样支持自身声明的值参数、依赖域、默认值以及嵌套声明对父级 `Type`/值参数的捕获；捕获项参与类型身份与底层布局特化，显式实参仍从调用者环境求值。nominal 声明上的一般程序前置规格目前仍有实现限制。

#### 2. 从 Nominal Subject 与 Trait 实参推导值参数

泛型 `impl` 可以从 nominal subject 的参数槽位推导出已完成值，并将其注入本次生成器 invocation 环境：

```flurry
struct Flag where tag: bool {}

impl Flag<tag> where tag: bool {
    comptime fn build() -> < |- bool > {
        if tag { '(true) } else { '(false) }
    }
}

fn run_deduced() -> bool {
    ~<Flag<true>.build()> and not ~<Flag<false>.build()>
}
```

值参数也可以仅出现在 **trait 实参** 中，不必重复出现在 nominal subject 中：

```flurry
trait Build where flag: bool {
    comptime fn build() -> < |- bool >;
}

struct Host {}

impl Build<flag> for Host where flag: bool {
    comptime fn build() -> < |- bool > { '(flag) }
}

fn run_trait_deduced() -> bool {
    ~<Host.as(Build<true>).build()>
        and not ~<Host.as(Build<false>).build()>
}
```

推导、重放与一致性核心规则：

1. **声明域重放校验**：值参数（如 `tag`）的声明域随 `impl` 保存；实现匹配与证据重放都必须验证推导结果合法落在声明域内。混合 `where T, tag: T` 的参数按声明顺序先替换前序 `Type` 再检查值域，绝不把所有参数笼统当作 `Type` 变量。固有生成器与 trait 生成器共用同一选择结果，捕获环境在 invocation 结束后恢复；普通实例方法的签名替换与物化亦保留值参数种类。
2. **多位置一致性与分离证据**：同一值参数绑定出现在多个索引位置时，所有位置推导出的具体值必须一致；匹配记录型索引时，值字段的身份核对与 `Type` 字段的类型证明严格分离，后者保存在选择证据中，重放阶段不得仅检查最终替换列表而跳过原始查询。
3. **不反解不透明范式头**：当前实现仅从 nominal 类型身份和 trait 实参中的结构位置推导值（支持直接值绑定与完整记录型索引捕获），绝不反解不透明的 normal-form 函数头，也不把算术或程序状态断言转成 PTC 命题。
4. **保守的一致性（Coherence）检查**：对尚未确定关系的抽象值参数，`impl` 一致性检查保守地假设其可能相交，再尝试借助 subject 类型差异或显式类型约束证明互斥（例如两个不同结构体各自实现 `Build<flag>` 无需值方程即可互斥，但同一 subject 上的潜在重叠绝不会被误放行）。

#### 3. 部分开放记录的固定字段互斥证明

实现选择层现已支持利用**部分开放记录（partially open records）**中的固定常量字段证明两个 `impl` 互斥：

- 若两个记录索引都包含尚待推导的抽象字段（例如 `enabled: flag`），但嵌套的判别字段 `tag` 分别固定为 `true` 与 `false`，编译器可以安全证明两者互斥并允许它们共存；
- 未知字段仍保守保留相交可能，不透明的值计算绝不能被乐观视作已知常量；选择证据与一致性证明均从原始声明重新构造并校验。

`impl` 头部还允许通过 comptime 辅助调用组装这类开放记录：调用仅搬运尚未具体化的输入参数，返回值保留原声明身份，实现选择随后直接从组装出的记录字段中反推这些输入：

```flurry
comptime fn settings(...properties: T) -> T where T { properties }

typealias Settings = (settings { tag: true, enabled: true })'type;

trait Build where mode: Settings {
    comptime fn build() -> < |- bool >;
}

struct Host {}

impl Build<(settings { tag: true, enabled: flag })> for Host where flag: bool {
    comptime fn build() -> < |- bool > { '(flag) }
}

impl Build<(settings { tag: false, enabled: flag })> for Host where flag: bool {
    comptime fn build() -> < |- bool > { '(not flag) }
}

fn run_open_record() -> bool {
    ~<Host.as(Build<(settings { tag: true, enabled: true })>).build()>
        and ~<Host.as(Build<(settings { tag: false, enabled: false })>).build()>
}
```

这里执行的是透明的记录构造搬运，而非反解不透明的 normal-form 头。嵌套组装与同一输入参数在多处字段中的重复出现均保留统一声明身份；若多处具体值互相冲突，该 `impl` 直接判定不适用。

---

### `comptime_vm` 布局物化、抽象值 Invocation 与 `self` 值引用执行模型

#### 1. 值索引 Nominal 类型在 `comptime_vm` 中的物化

带值索引的 nominal 类型可以通过真实 comptime 函数调用完成构造、返回、常量保存与字段投影：

```flurry
struct Flag where tag: bool { value: bool }

comptime fn make() -> Flag<true> { Flag<true> { value: true } }

const saved = make();
const result = saved.value;

comptime fn run_vm() -> bool { result }
```

常量物化、生成器字段推导与 `comptime_vm` 解释执行共享同一套保留 `Type`/值种类的布局替换机制：

- 具体值进入解释器前再次检查声明域——即便结构体是零字段空布局（如 `Flag<tag> {}`），非法的值索引也绝不能被空布局掩盖。
- 定义期字段推导允许合法的抽象参数，绝不将其误判为已完成的具体值。
- 该支持同步覆盖 `enum` 载荷与带值参数的 trait 分派，且不取消常量进入 runtime 时的 `Splice` 转换要求。

#### 2. 抽象值 Invocation 解释器基础与 `AbstractValueUnresolved`

为了在定义检查与 `impl` 头部构造中安全支持“携带尚未具现化值参数的透明搬运”，解释器引入了**抽象值 invocation** 机制：

- **显式授权的符号输入**：调用宿主可向解释器显式注册带声明身份与类型域的不透明数据输入。解释器允许将其按值传递、封装进结构体/匿名记录并再次投影；若传入错误类型域、未授权身份或试图把 `Type` 输入冒充普通数据输入，立即报错拒绝。
- **严禁观测具体值与泄漏**：任何需要观测实际数值的操作——条件分支、标量比较、逻辑取反、数值算术、判别模式与模式守卫——面对抽象输入时一律报告 `AbstractValueUnresolved`，绝不凭空猜测结果，也不跳过未知守卫选择后续 arm。已完成常量导出与普通 invocation 快照导出接口严格拒绝包含残余抽象输入的对象；其调试 dump 完整保留声明身份与类型域。
- **已知左侧的布尔短路**：遵守常规从左到右求值顺序时，`true and flag` 与 `false or flag` 可以原样透传抽象输入 `flag`，而 `false and ...` 与 `true or ...` 不求值右侧；一旦左侧为未知抽象值，则必须报告 `AbstractValueUnresolved`（绝不能借右侧常量倒推短路结果）。
- **源码 elaboration 集成**：源码 elaboration 接入当前声明的值参数作用域，调用成功或失败后均严格恢复外层局部环境；结果回传仅在明确声明域授权下产出带原参数身份的残余值。`Type` 结果调用已接入同一调度器：可接收并搬运抽象数据并返回经类型检查接受的结果，但仍不能依据未知数据选择分支类型或执行符号算术。

因此，不实际观测抽象数据的类型计算可以在泛型声明检查期顺利完成：

```flurry
comptime fn Payload(flag: bool) -> Type { bool }

struct Flag where tag: bool { value: Payload(tag) }
```

反之，如果把 `Payload` 的正文改为 `if flag { bool } else { bool }`，即使两条分支文本完全一致，解释器仍报告 `AbstractValueUnresolved`——绝不跳过对未知条件 `flag` 的求值。该入口同样不放宽 `Type` 描述中的开放值索引检查，也不展开 normal-form 头。

#### 3. 值引用接收者 `self`、快照隔离、`'old` 与 `tuple_enumerate` 预算

在 `comptime` 生成器方法执行模型中，值引用 `self` 提供了安全、无指针的就地状态演化机制：

```flurry
struct Builder { flag: bool }

impl Builder {
    comptime fn build(self) -> < |- bool > {
        self.flag = true;
        let flag = self.flag;
        '(flag)
    }
}

comptime fn build_code() -> < |- bool > {
    var builder = Builder { flag: false };
    let code = builder.build();
    if builder.flag { code } else { '(false) }
}

fn run_builder() -> bool { ~<build_code()> }
```

核心语义规范：

1. **直接更新与无指针边界**：值引用 `self` 直接更新 `var builder` 或其嵌套字段的生成期槽位，返回的 quote 保存的是读取到的冻结布尔值；comptime 阶段禁止使用 `*self`、`.ref` 或 `.*`。trait 分派按值引用转发同一个接收者槽位，公开前置/后置条件仍按公开接口的参数环境核验。runtime 指针绝不能作为生成器数据传入，也不能成为无上下文 quote 的运行时结果。
2. **局部值拷贝保留独立快照**：

```flurry
struct Flag { value: bool }

impl Flag {
    comptime fn enable(self) {
        self.value = true;
    }
}

comptime fn build_snapshot() -> < |- bool > {
    var flag = Flag { value: false };
    let saved = flag;
    flag.enable();
    let value = not saved.value and flag.value;
    '(value)
}
```

上例中 `let saved = flag;` 建立了独立的值快照，随后 `flag.enable()` 通过值引用修改 `flag` 的槽位，而 `saved.value` 依然保持 `false`。同理，将值存入元组或结构体只保存存入时刻的快照；若需跨函数修改某个对象，必须通过值引用 `self` 显式传入目标位置，或在 `var` 结构字段上调用方法。包含 runtime 指针字段的名义数据不被生成器数据域接纳，也不会被转为可冻结常量；聚合中若同时携带回调，仍递归检查回调的捕获图。

3. **后置条件入口快照 `self'old`**：

```flurry
struct Flag { value: bool }

impl Flag {
    comptime fn build(self) -> < |- bool >
    where ensures self.value and not self'old.value
    {
        self.value = true;
        '(self.value)
    }
}

fn run_old() -> bool {
    const code = do { var f = Flag { value: false }; f.build() };
    ~<code>
}
```

尽管正文通过值引用修改了 `self.value`，后置条件中的 `self'old.value` 仍精确等于进入调用时的 `false`，而 `self.value` 为 `true`。聚合参数与接收者的入口字段均保持原值；嵌套调用与 trait 分派各自保存独立入口快照，互不覆盖。入口快照复制、活动数据读取、接收者写回与 trait 方法转发共同消耗同一 invocation 预算并校验构造责任（转发保留共享值引用接收者与回调身份，不等同于语言级 `Copy`）；一旦预算耗尽或存储责任无效，立即中止本次生成且绝不发布部分刷新的快照。

4. **数据元组 `tuple_enumerate` 与 `self` 状态累积**：

```flurry
struct Pair { first: bool, second: bool }

impl Pair {
    comptime fn flip(self, pick_first: bool) {
        if pick_first { self.first = not self.first; }
        else { self.second = not self.second; }
    }
}

comptime fn toggle() -> < |- bool > {
    var pair = Pair { first: false, second: false };
    let steps = (true, false, true);
    inline for pick_first in steps'tuple_enumerate {
        pair.flip(pick_first);
    }
    let result = not pair.first and pair.second;
    '(result)
}
```

每次迭代按值提供元素绑定 `pick_first`（元素绑定自身不可重新赋值），循环体按确定顺序通过 `pair.flip(pick_first)` 累积更新状态，最终 `pair.first` 被翻转两次回到 `false`，`pair.second` 被翻转一次变为 `true`。整个循环既不为元素引入 comptime 指针，也不允许借 quote 将 runtime 指针导出到目标程序。

---

### 形式化类型判断、上下文替换与单洞计数规则

为确保前端类型检查器、elaboration 引擎、模板展开器与后端物化器对 CMTT 的理解完全一致，本节将前文规范归纳为严格的形式化判断记号。以下记号用于精确定义规范语义与实现不变量，并非用户源码语法。

#### 1. 环境与判断记号约定

| 符号 | 含义 | 阶段归属 | 关键不变量 |
| --- | --- | --- | --- |
| Δ | 编译期环境（`Type` 参数、值子句、comptime 局部绑定、代码值、回调） | `comptime` | 绝不泄漏至目标程序运行时槽位 |
| Γ | 外层当前作用域的运行时绑定环境 | `runtime` | 仅在 runtime 位置或通过 quote 保存其符号身份，不可在 comptime 读取内容 |
| Ψ | 代码接口声明的有序运行时绑定上下文 (x_1 : T_1, …, x_n : T_n) | 描述 `runtime` 端口 | 按依赖次序排列；仅含 runtime 类型；禁止包含 `Type` 或代码值 |
| Φ | 代码值记录的固定外部依赖集合（已捕获的外层 Γ 绑定身份） | 描述固定引用 | 不得通过重标注或显式替换被改写为自由端口 |
| s | 安全级别标志，s ∈ {safe, unsafe} | 跨阶段传播 | `unsafe` 单向传播至外层代码类型；接入 `unsafe` 代码须处于 `unsafe` 上下文 |
| σ | 同时替换表 [p_1 ↦ y_1, …, p_k ↦ y_k] | 编译期映射 | 左侧为接口端口名，右侧为绑定标识符；所有映射原子生效、互不串联覆盖 |
| h | 当前 quote 主体的代码接入点计数，h ∈ {0, 1} | 静态语法/语义计数 | 同一 quote 主体必须满足 h ≤ 1；普通 `fn` 主体不受此限 |

我们用以下四类核心判断描述 CMTT 的静态语义：

- **编译期求值/定型判断**：`Δ ⊢_ct e : τ`（表达式 `e` 在编译期环境 Δ 中具有类型 τ）。
- **运行时定型判断**：`Δ; Γ ⊢_rt(s, h) e : R`（表达式 `e` 在编译期环境 Δ、运行时环境 Γ、安全级别 `s` 下具有结果类型 `R`，且包含 `h` 个代码接入点）。
- **模式定型判断**：`Δ; Γ ⊢_pat(s, h) p : T ⊣ Ψ_out`（模式 `p` 匹配类型 `T` 的主语，成功路径产出新鲜输出上下文 `Ψ_out`，且消耗 `h` 个代码接入点）。
- **同时替换良构判断**：`Δ; Γ_target ⊢ σ : Ψ_iface ⇒ Γ_target`（替换 σ 将有序上下文 `Ψ_iface` 中的每一项合法映射到目标环境中的已有绑定，并维持所有依赖类型关系）。

#### 2. 表达式 Quote 与 Splice 的形式化规则

**规则 E-Quote（封闭与开放表达式引用）**：

```text
  Δ; (Γ_fixed, Ψ_virt) ⊢_rt^{s, h} e : R
  h ≤ 1
  closed_control_boundary(e)        -- DR-0019：禁止未闭合的 return/break/continue/resume
  no_comptime_only_types(Ψ_virt)    -- Ψ_virt 仅含合法 runtime 类型
  --------------------------------------------------------------------------------
  Δ; Γ ⊢_ct '(e) : s < Ψ_virt |- R >   [固定依赖 Φ = Γ_fixed]
```

对于带显式端口暴露替换表的 `'[p_1 = a_1, ..., p_k = a_k](e)`：

```text
  a_i ∈ dom(Γ) 互不相同，p_i 互不相同
  Δ; (Γ \ {a_1, ..., a_k}, p_1 : T_1, ..., p_k : T_k) ⊢_rt^{s, h} e[a_i ↦ p_i] : R'
  h ≤ 1    closed_control_boundary(e)
  --------------------------------------------------------------------------------
  Δ; Γ ⊢_ct '[p_1 = a_1, ..., p_k = a_k](e) : s < p_1 : T_1, ..., p_k : T_k |- R' >
```

规则要点拆解：

1. **安全级别向上传播**：只要主体 `e` 内部任意位置出现 `unsafe { ... }` 或调用 `unsafe fn`，判定即得出 s = unsafe，最终代码类型必须为 `unsafe < Ψ |- R >`；否则为普通的 `< Ψ |- R >`。
2. **错误行与效应行原样保留**：若 `e` 内部包含未处理的错误传播 `!E` 或代数效应请求 `#Eff`，它们不会因 `closed_control_boundary(e)` 而被拒绝，而是完整保留在结果类型 R 中（例如 `< Ψ |- !IoErr #Log u32 >`），待 splice 接入点核对目标函数或外层 handler 是否兼容。
3. **固定依赖保护**：未被显式列在 `'[ ... ]` 端口表中的外层 runtime 绑定进入固定依赖集 Φ；该代码值被传递到其他作用域后，接入点必须确保 Φ 中的原绑定身份依然在作用域中且保持合法可达，绝不能用后来声明的同名局部变量覆盖它。

**规则 E-Splice（表达式代码接入）**：

```text
  Δ ⊢_ct q : s_q < Ψ |- R >   [固定依赖 Φ]
  s_q ≤ s_site                      -- 若 s_q = unsafe，则接入点必须 s_site = unsafe
  valid_fixed_deps(Γ, Φ)            -- 所有固定依赖均指向原有效绑定身份
  σ_full = merge_explicit_and_default(σ, Ψ, Γ)
  Δ; Γ ⊢ σ_full : Ψ ⇒ Γ             -- 按依赖次序检查每一项映射及依赖类型替换
  fresh_internal_binders(q)         -- 为代码主体内部局部变量分配新鲜身份
  --------------------------------------------------------------------------------
  Δ; Γ ⊢_rt^{s_site, 1} ~[σ]<q> : σ_full(R)
```

注意结果类型中的 σ_full(R)：当代码结果类型 R 属于运行时依赖类型（参见[运行时依赖类型](../type/runtime-dependent-type.md)）且引用了端口上下文 Ψ 中的某个绑定（例如依赖某个分配器 `alloc`）时，替换 σ_full 会**同步更新**主体表达式与结果类型 R 中的该绑定身份，使接入后的返回类型准确指向调用处供应的实际对象。

#### 3. 同时替换（Simultaneous Substitution）的良构性与依赖次序

给定有序上下文 `Ψ = (x_1 : T_1, x_2 : T_2(x_1), …, x_n : T_n(x_1, …, x_(n-1)))`，替换 `σ = [x_1 ↦ y_1, …, x_n ↦ y_n]` 合法当且仅当对每个 `i ∈ {1, …, n}` 依次满足：

1. `y_i` 是目标环境 Γ 中的合法已解析标识符（不接受带计算的表达式）；
2. 在 Γ 中查得 `y_i : U_i`；
3. 将前 `i-1` 项映射代入 `T_i` 得到的期望类型 `T_i[x_1 ↦ y_1, …, x_(i-1) ↦ y_(i-1)]` 与 `U_i` 满足类型兼容与身份依赖关系；
4. 所有映射对**同时**施加到主体与结果类型，因此 `[left ↦ right, right ↦ left]` 精确完成交换，绝不退化为顺序两次单变量替换。

以下对比清晰区分同时替换与错误顺序替换的语义差异：

| 替换写法 | 主体 `(left - right)` 展开结果 | 说明 |
| --- | --- | --- |
| 同时替换 `~[left = right, right = left]<code>` | `right - left` | 规范行为：`left` 与 `right` 的映射并行生效 |
| 伪顺序替换（**错误实现**） | `left - left` 或 `right - right` | 禁止：第一步覆写后会错误吞没第二步的原目标 |
| 显式与默认混合 `~[port = replacement]<code>` | `replacement + b`（`b` 沿用原固定绑定） | 合法：显式表覆盖开放端口，未列出的端口走合法默认对应 |

#### 4. 模式 Quote、模式 Splice 与 `Arm` 的形式化规则

**规则 P-Quote（模式代码引用）**：

```text
  Δ; ∅ ⊢_pat^{s, h} p : T ⊣ Ψ_out    -- 独立模式不得暗中捕获外层 runtime 局部
  h ≤ 1
  closed_control_boundary(guards(p)) -- guard 内禁止未闭合 return/break/continue
  --------------------------------------------------------------------------------
  Δ ⊢_ct '<p> : < T -| Ψ_out >
```

**规则 P-Splice（模式代码接入）**：

```text
  Δ ⊢_ct q : < T -| Ψ_out >
  Ψ_fresh = alpha_fresh(Ψ_out, σ_out)  -- 每次接入生成全新绑定身份；拒绝合并重复目标名
  --------------------------------------------------------------------------------
  Δ; Γ ⊢_pat^{s, 1} ~[σ_out]<q> : T ⊣ Ψ_fresh
```

规则不变量：

- **失败路径零泄漏**：若匹配失败，进入 `match` 下一候选臂或 `let ... else` 的 `else` 分支时，环境仍为原始 Γ，完全不包含 Ψ_fresh 中的任何绑定。
- **多次接入身份隔离**：若同一份模式代码值 `q` 在同一函数中被接入两次，两次分别生成互不相交的新鲜绑定身份 `Ψ_fresh1` 与 `Ψ_fresh2`，既不共享存储槽位，也不混淆依赖类型归属。
- **`Arm` 规则整体性**：分析记号 Arm(Γ; T; Ψ; U) 要求“匹配 T 产出 Ψ”与“在 Γ, Ψ 下求值主体交付 U”共享同一次新鲜化实例化，杜绝将一场匹配的成功绑定拼到另一场匹配的主体上。

#### 5. 单洞计数函数 h(·) 的归纳定义

编译器在每份 quote 或 `quote fn` 的 runtime 主体上按以下结构归纳函数计算洞数 h（一旦局部累计值超过 1，立即在第二个接入点报错并指出所属 quote）：

| AST / HIR 节点形态 | 洞数计算公式 h(node) | 规范说明 |
| --- | --- | --- |
| 显式表达式/模式 splice：`~<q>` / `~[σ]<q>` | 1 | 无论 `q` 内部包含多少层编译期计算，此处对外层主体贡献精确的 1 个洞 |
| runtime 位置调用 `quote fn` 或 `quote` 方法 | 1 + Σᵢ h(arg_i) | `quote fn` 应用自身计 1 个隐式接入点，普通实参表达式仍属于外层主体 |
| `match` 中经 arm 协议的 `use rule_set` | 1 | 整组协议规则聚合计作 1 个接入点，不按实际规则条目数累加 |
| 顺序块 `{ s_1; s_2; ...; tail }` | Σᵢ h(s_i) + h(tail) | 块内所有语句累计计数 |
| 条件分支 `if c { t } else { f }` | h(c) + h(t) + h(f) | **相加而非取最大值**：互斥分支各含一个洞总计为 2，必须拒绝 |
| 多路分支 `match s { p_i if g_i => b_i }` / `when` | h(s) + Σᵢ (h(p_i) + h(g_i) + h(b_i)) | 所有模式、守卫与分支主体合计计数 |
| 嵌套 runtime lambda / 局部函数体 | h(body) | 位于当前 quote 主体内的 runtime lambda 计入该 quote 的总洞数 |
| `~<comptime_expr>` 尖括号内的编译期表达式 | 0（对外层 runtime 主体） | 属于编译期计算子树；其中若另行构造新 quote，该新 quote 独立从 0 计数 |
| 普通 `fn`（非 quote、非 `quote fn`）函数体 | 不受单洞限制 | 可包含任意多个独立 `~<...>` 与 `quote fn` 应用 |

---

### 分阶段 Elaboration、物化流水线与增量缓存键不变量

在 `luna` 编译器中，一份 CMTT 程序从源码到可执行机器码需要依次穿越七个严格隔离的阶段。每一阶段都有明确的输入契约、退出不变量与错误拦截职责：

```text
源码解析 (Syntax / HIR)
   │  区分 '(...) / '<...> / ~<...> / quote fn / template；解析 -| 与 |- 语法边界
   ▼
声明收集与签名规范化 (Signature & Interface Normalization)
   │  建立 ExpressionCodeInterface / CodeFunctionSignature / MethodSignature；
   │  预收集模式生成器返回输出名；绝不展开 normal-form 头
   ▼
Elaboration 与 Comptime Invocation 交织执行
   │  定义期全检（含未调用生成器、未选分支、单洞计数、DR-0019、unsafe 传播、
   │  trait 前置条件逆变兼容）；实际调用执行类型预检 -> 实参求值 -> ComptimeSlots ->
   │  数据冻结 -> 代码见证交付；扣减统一构造预算
   ▼
Staged Binding 与 Quote 模板卫生展开 (FCU / BodyIr)
   │  绑定 quote fn 的 comptime 参数与 trait 实现选择；建立逻辑返回汇合点；
   │  执行同时替换与内部绑定新鲜化；保留 (snapshot/require/ensure) 契约节点
   ▼
物化期封闭 Inline Effect 消除
   │  在 staged quote 展开与类型替换完成后，对封闭 inline effect handler 执行消除；
   │  不满足条件时整体回退，绝不半截删除
   ▼
目标程序二次全检与 IIR 物化
   │  检查接入后的阶段边界、移动/Once 所有权、可达性、Drop 清理计划、
   │  错误行/效应行与程序契约；移除全部 quote_templates 与生成期成员
   ▼
后端代码生成 (LLVM Codegen)
   │  零运行时 quote 对象；仅编译最终物化后的常规 runtime 控制流与数据结构
```

#### 1. 跨阶段数据冻结与物化边界总表

下表给出 Flurry 中各类值在生成器数据帧、quote 常量冻结、runtime 上下文端口 Ψ 及 `Splice` 交付四个边界上的精确许可矩阵：

| 值类别 | 生成器 `ComptimeSlots` 内可操作 | 允许冻结为 quote 内常量 | 允许出现在 `< Ψ \|- T >` 的 Ψ 中 | 允许经 `Splice` 交付 runtime | 拒绝边界与说明 |
| --- | --- | --- | --- | --- | --- |
| 标量（`bool`、`char`、定宽整数） | 是 | 是 | 是 | 是 | 定宽整数检查范围，不静默截断 |
| `Integer` / `Float`（纯 comptime 数值） | 是 | 需合法目标域转换 | 否（仅 comptime 类型） | 需 `Splice` 目标类型 | 不可直接作为无转换 runtime 绑定类型 |
| `Type` / `meta.List<Type>` | 是 | 否 | 否 | 否 | 严格驻留 comptime，不可进入 runtime 产物 |
| 常规拥有型 `struct` / `enum` / `newtype` / `Tuple` / 匿名记录 | 是 | 是（递归可冻结时） | 是（成员均为 runtime 类型时） | 按 `Splice` 规则 | 保留完整名义身份与 `Tuple` normal-form 头 |
| `BitVec` 及切片视图 | 是（支持复合写回） | 是（冻结完成值） | 是 | 按 `Splice` 规则 | 动态索引保留越界检查；运算协议须支持 comptime |
| 无捕获 `comptime fn` / 静态泛型实例 | 是（可调用） | 否（不可入 runtime） | 否 | 否 | 含 comptime 回调的名义包装亦不得进入 runtime |
| 显式环境 `comptime` 闭包（拥有型捕获） | 是（图内共享可变状态） | 否 | 否 | 否 | 禁止循环捕获图与逃逸活动值引用 |
| `runtime fn` / 静态 trait 方法声明身份 | 是（仅搬运，不可直接调用） | 是（作为 quote 内调用目标） | 仅按普通函数指针类型（若适用） | 保留调用阶段检查 | 必须核对隐藏值子句声明域；不抹去前置契约 |
| comptime `self` 值引用 | 是（就地更新调用方槽位） | 否（必须先读取冻结值） | 否 | 否 | comptime 无 `.ref`/`.*` 指针语法 |
| runtime 指针（`*T`） | 否（不进入生成器数据域） | 否 | 是（作为 runtime 端口类型） | 否（不可将宿主地址带入目标） | 仅能在 runtime 代码主体或 `quote fn` 中操作 |
| quoted code（`< Ψ \|- T >` / `< T -\| Ψ >`） | 是（作为代码参数与绑定） | 仅通过 `~<...>` 接入 | 否（不能进入 Ψ） | 否（走 CMTT splice） | 不可通过 `Any` 包装成 runtime 对象 |
| 抽象符号值输入（定义期值参数） | 仅透明搬运与记录组装 | 否（导出常量拒绝） | 不可用于未知条件分支 | 否 | 任何具体值观测一律报告 `AbstractValueUnresolved` |

#### 2. 增量编译缓存键（Incremental Cache Key）不变量

`luna` 的增量查询架构允许复用已检查的生成器签名、代码模板与展开结果，但前提是缓存键必须完整覆盖全部语义依赖——任何粗粒度的文本哈希或擦除后的 `Any` 签名都会直接导致 soundness 漏洞。以下列出 CMTT 缓存键必须纳入的九项强制维度：

| 缓存键维度 | 缺失时可能引发的 Soundness / 正确性缺陷 |
| --- | --- |
| **1. 代码主体 HIR 身份与声明来源** | 同名不同模块的自由函数或常量发生跨包串用，破坏卫生绑定 |
| **2. 完整上下文接口（端口名、顺序、类型与依赖关系）** | 仅按擦除后的 `Any` 缓存会导致 bool 代码被误接入期望 `i32` 的位置 |
| **3. 固定外部依赖表 Φ（精确到外层绑定身份）** | 两个不同作用域中同名的局部变量被误判为同一外部捕获 |
| **4. 显式与默认同时替换表 σ** | 交换端口或重定向后的代码复用了未替换的旧展开体 |
| **5. 安全级别标记（`safe` vs `unsafe < Ψ \|- R >`）** | `unsafe` 代码块绕过接入点安全上下文检查溜入 `safe` 函数 |
| **6. 值子句实参、Trait 实现选择证据与开放记录互斥证明** | `Flag<true>` 与 `Flag<false>` 复用同一生成体，或跳过重新校验值域 |
| **7. 规则集合成员列表与分派顺序契约（arm / `use`）** | 新增或移除一条 `quote fn` 规则后，下游 `match` 未重新检查穷尽性 |
| **8. 闭包/数据快照边界标识与调用实例预算状态** | 独立常量物化的两个有状态闭包意外共享同一份可变捕获环境 |
| **9. 关联标量与契约继承来源** | 实现修改 trait 契约或关联标量值后，调用处沿用过期的验证通过结果 |

---

### 综合拒绝例与诊断边界手册

本节集中列出 12 类高频且容易混淆的边界错误场景，明确每类错误被拒绝的精确依据、触发阶段与符合 Flurry 规范的修正写法。

#### 案例 1：试图用显式替换覆盖固定外部依赖

```flurry
-- 拒绝例：outer 是固定依赖而非开放端口，不能在接入时重定向
fn bad_hijack_fixed(outer: i32, other: i32) -> i32 {
    const code = '(outer + 1i32);
    ~[outer = other]<code>
}
```

- **拒绝原因**：`'(outer + 1i32)` 直接捕获了外层形参 `outer`，将其记入固定依赖集 Φ 而非自由端口 Ψ。固定外部依赖不允许被改名或重新定向。
- **修正方式**：构造时使用 `'[port = outer](outer + 1i32)` 或显式标注开放接口 `< port: i32 |- i32 >`，再通过 `~[port = other]<code>` 重定向。

#### 案例 2：`Type` 或代码值试图泄漏进入 runtime 上下文或结果

```flurry
-- 拒绝例：Type 不能作为 runtime 表达式代码的结果类型交付给目标程序
pure comptime fn bad_return_type() -> < |- Type > {
    '(bool)
}

-- 拒绝例：代码值不能作为另一个 quote 的 runtime 上下文端口
pure comptime fn bad_code_in_ctx() -> < inner: < |- bool > |- bool > {
    '(~<inner>)
}
```

- **拒绝原因**：`Type` 与 `< |- bool >` 均为纯 `comptime` 值，违背“Ψ 与目标结果仅允许合法 runtime 类型”的两阶段隔离规则。
- **修正方式**：将 `Type` 或代码值保留为生成器的普通 `comptime` 参数（例如 `pure comptime fn wrap(inner: < |- bool >) -> < |- bool > { '(not ~<inner>) }`）。

#### 案例 3：在生成器内调用 runtime 函数或用 runtime 条件选择代码

```flurry
fn runtime_probe(x: u32) -> bool { x > 10u32 }

-- 拒绝例 A：comptime 生成器主体直接调用 runtime 函数
comptime fn bad_call_rt(x: u32) -> < |- bool > {
    let flag = runtime_probe(x);
    '(flag)
}

-- 拒绝例 B：试图在 runtime 条件分支中构造 comptime 代码值
fn bad_rt_branch(flag: bool) -> u32 {
    const code = if flag { '(1u32) } else { '(2u32) };
    ~<code>
}
```

- **拒绝原因**：A 违反执行阶段边界（生成器可传递 `runtime_probe` 的声明身份并将其调用留在 quote 内，但绝不能在编译期调用它）；B 试图以运行期才知道的 `flag` 决定编译期代码值。
- **修正方式**：A 应改为 `'(runtime_probe(x))`（将调用延迟到运行时）；B 应改为 `const code = '(if flag { 1u32 } else { 2u32 });`。

#### 案例 4：违反单洞约束（即使重复引用同一变量或藏在互斥分支中）

```flurry
-- 拒绝例 A：同一 quote 中重复 splice 同一代码值两次
pure comptime fn bad_duplicate_hole(x: < |- i32 >) -> < |- i32 > {
    '(~<x> + ~<x>)
}

-- 拒绝例 B：显式 splice 与 quote fn 隐式接入同处一个 quote 主体
quote fn inc(n: i32) -> i32 { n + 1i32 }

pure comptime fn bad_mixed_holes(x: < |- i32 >) -> < |- i32 > {
    '(inc(~<x>))
}
```

- **拒绝原因**：A 中两个 `~<x>` 合计洞数为 2；B 中 `inc(...)` 计 1 个隐式接入点、实参 `~<x>` 计 1 个显式接入点，合计洞数为 2。
- **修正方式**：A 先在 quote 内绑定 `let v = ~<x>; v + v`（单洞求值一次并复用局部变量）；B 将组合拆为两层单洞 quote 或改为接收普通 runtime 参数的 `quote fn`。

#### 案例 5：违反 DR-0019 封闭控制边界（`break`/`continue`/`resume` 逃逸 quote）

```flurry
-- 拒绝例：quote 内部试图 break 到外层函数的循环
fn bad_break_escape() -> u32 {
    var total = 0u32;
    while total < 10u32 {
        const step: < |- void > = '(break);
        ~<step>;
        total += 1u32;
    }
    total
}
```

- **拒绝原因**：普通表达式 quote `'(...)` 建立封闭控制边界（DR-0019），禁止包含未在 quote 内部闭合的 `return`、`break`、`continue` 或 `resume`。
- **修正方式**：让 quote 返回普通判别值（如 `< |- bool >`）或将完整循环放入 quote 内部，由接入处依据返回值执行 `break`。

#### 案例 6：`quote fn` 逃逸为 runtime 函数指针或被普通 `fn` 实现覆盖 trait 契约

```flurry
quote fn fast_inc(x: u32) -> u32 { x + 1u32 }

-- 拒绝例 A：试图把 quote fn 当作 runtime 函数指针保存
fn bad_quote_fn_ptr() -> fn(u32) -> u32 {
    fast_inc
}

-- 拒绝例 B：用普通 fn 实现声明为 quote fn 的 trait 方法
trait FastOp {
    quote fn apply(self, x: u32) -> u32;
}

struct Adder {}

impl FastOp for Adder {
    fn apply(self, x: u32) -> u32 { x + 1u32 }
}
```

- **拒绝原因**：`quote fn` 没有 runtime 机器入口，必须确定性展开；A 试图让其作为一等运行时指针逃逸，B 用普通运行时方法违背了 trait 声明的确定性展开契约。
- **修正方式**：A 若需运行时函数值，显式包裹普通函数或闭包 `|x| fast_inc(x)`；B 必须使用 `quote fn apply(self, x: u32) -> u32` 实现。

#### 案例 7：Trait 生成器实现加强 `requires` 前置条件

```flurry
trait PositiveBuilder {
    comptime fn emit(limit: u8) -> < |- bool >
    where requires limit > 0;
}

struct StrictBuilder {}

-- 拒绝例：实现将前置条件从 limit > 0 加强为 n > 10，违反逆变契约
impl PositiveBuilder for StrictBuilder {
    comptime fn emit(n: u8) -> < |- bool >
    where requires n > 10
    {
        '(true)
    }
}
```

- **拒绝原因**：调用方仅依据公开接口 `PositiveBuilder` 证明 `limit > 0`，当传入 `limit = 5` 时无法满足实现私自附加的 `n > 10`。该冲突在定义期即由程序验证器拦截。
- **修正方式**：移除更强约束或将其放宽为可由 `limit > 0` 推出的条件（如省略 `requires` 以直接继承接口前置条件）。

#### 案例 8：回调捕获边界违约与 comptime 指针误用

```flurry
-- 拒绝例 A：带捕获环境的闭包试图传入无捕获函数类型槽位
comptime fn run_cb(cb: comptime fn() -> bool) -> < |- bool > {
    let v = cb();
    '(v)
}

comptime fn bad_capture_mismatch(flag: bool) -> < |- bool > {
    run_cb(|| flag)
}

-- 拒绝例 B：在 comptime 生成器方法中使用非法的 *self 指针接收者
struct Counter { n: u32 }

impl Counter {
    comptime fn bad_bump(*self) -> < |- u32 > {
        self.n.* += 1u32;
        '(self.n.*)
    }
}
```

- **拒绝原因**：A 中 `|| flag` 携带非空捕获环境 `%{flag: bool}`，与无捕获类型 `comptime fn() -> bool` 不兼容；B 违背 comptime 无源语言指针原则。
- **修正方式**：A 将参数类型显式声明为 `%{flag: bool} comptime fn() -> bool`；B 改为值引用 `comptime fn bump(self) -> < |- u32 > { self.n += 1u32; let v = self.n; '(v) }`。

#### 案例 9：`AbstractValueUnresolved`——定义期观测抽象值参数

```flurry
-- 拒绝例：尽管两个分支都返回 bool，但 if 试图在定义期观测未知抽象值 flag
comptime fn BadPayload(flag: bool) -> Type {
    if flag { bool } else { bool }
}

struct BadHolder where tag: bool {
    value: BadPayload(tag),
}
```

- **拒绝原因**：泛型声明检查时 `tag` 是未具现化的抽象符号值，抽象值 invocation 解释器拒绝任何需要观测具体值的条件分支、比较或守卫，报告 `AbstractValueUnresolved`。
- **修正方式**：若字段类型本身不依赖 `flag` 的取值，则直接返回 `bool` 而不对 `flag` 分支；若确实依赖 `flag` 选择不同类型，则保持为推迟到具体实例化时计算的 normal-form 类型头或值索引布局。

#### 案例 10：字面量越界不能反向覆盖默认值推导出的定宽类型

```flurry
comptime fn is_bool(kind: Type) -> bool { kind == bool }

comptime fn Width(flag: bool) -> Type {
    if flag { u8 } else { u16 }
}

comptime fn pick(code: < |- U >, tag: T) -> < |- U >
where T, .flag: bool = is_bool(T), .U: Type = Width(flag)
{
    code
}

-- 拒绝例：tag = true 推出 U = u8，字面量 256 超出 u8 上界 255
fn bad_overflow() -> u8 {
    const code = pick('(256), true);
    ~<code>
}
```

- **拒绝原因**：默认链已确定 `U = u8`，编译器绝不为容纳越界字面量 `256` 而放宽或推翻默认计算结果。
- **修正方式**：使用合法的 `u8` 值（`0..=255`），或显式覆盖类型子句 `pick<.U = u16>('(256), true)`。

#### 案例 11：代码别名共享不赋予运行时仿射资源 `Copy` 能力

```flurry
struct Token { id: u32 }

fn consume(token: Token) -> u32 { token.id }

-- 拒绝例：编译期复制代码别名合法，但两次接入同一仿射 owner 触发二次移动
fn bad_double_move(token: Token) -> u32 {
    const use_it: < t: Token |- u32 > = '(consume(t));
    const alias = use_it;
    ~[t = token]<use_it> + ~[t = token]<alias>
}
```

- **拒绝原因**：`Token` 默认服从仿射所有权 `Once`（参见[Once、Clone 与 Copy](../resource-management/once-clone-copy.md)）。`alias = use_it` 仅共享编译期代码结构，展开后的目标程序等价于 `consume(token) + consume(token)`，在接入后的移动检查阶段被拒绝。
- **修正方式**：传入两份独立的 `Token` 所有权，或显式调用实现了 `Clone` 的克隆接口后再分别供应。

#### 案例 12：Quote 携带未处理错误行与效应行在接入点的完整验证

```flurry
enum ParseErr { InvalidDigit, }

effect log_byte(b: u8) -> void;

pure comptime fn emit_parse() -> < byte: u8 |- !ParseErr #log_byte u8 > {
    '(do {
        log_byte(byte)#;
        if byte >= 48u8 and byte <= 57u8 {
            byte - 48u8
        } else {
            error ParseErr.InvalidDigit
        }
    })
}

-- 拒绝例：接入点既未声明 !ParseErr 也未处理 #log_byte，且未用 ! { ... } / # { ... } 消除
fn bad_unhandled_splice(raw: u8) -> u8 {
    const parser = emit_parse();
    ~[byte = raw]<parser>
}

-- 合法用法：在接入点显式消除错误行与效应行
fn handled_splice(raw: u8) -> u8 {
    const parser = emit_parse();
    let parsed = (~[byte = raw]<parser>)# {
        log_byte(_) => resume (),
    };
    parsed! {
        ParseErr.InvalidDigit => 0u8,
    }
}
```

- **对比要点**：`emit_parse()` 在 quote 内部使用 `log_byte(byte)#` 和 `error ParseErr.InvalidDigit` 均完全符合 DR-0019（它们不是劫持外层调用栈的未闭合 `return`/`break`），两者准确汇总进代码结果类型 `!ParseErr #log_byte u8`。在接入点，目标函数必须要么在自身签名中向上传播 `!ParseErr #log_byte`，要么像 `handled_splice` 一样通过 `expr# { ... }` 与 `expr! { ... }` 显式消除效应与错误行。

---

### 诊断质量与实现核对清单

实现或修改 CMTT 相关 pass 时，应逐项核对以下工程准则，避免把深层语义错误退化为含糊的类型不匹配：

1. **双洞诊断定位精准**：发现同一 quote 内第二个接入点（含 `quote fn` 隐式接入）时，诊断必须同时指向**第二个接入点**与**所属 quote 边界**，而非推迟到最终结果类型不匹配。
2. **阶段越界指向源头**：当 runtime 值流入 comptime 数据槽位、或 `Type`/代码值试图流入 runtime 槽位时，明确指出跨阶段边界位置与期望阶段，绝不默默插入隐式转换。
3. **契约与展开链溯源**：`quote fn` 递归预算耗尽、trait `quote` 模板缺失或生成器前后置条件失败时，诊断应展示完整的展开调用链与原始声明位置。
4. **验证边界严格正交**：始终坚持“PTC 仅证类型命题（且不展开 normal-form 头），程序验证层仅证程序状态与契约，资源检查层独立核验接入后的移动、可达性与 `Drop` 顺序”的三层分离原则。

---

### 端到端综合设计模式与实战推演

在实际库与编译器开发中，CMTT 的各项机制往往组合使用。本节通过三类典型工程模式展示如何将单洞链、值子句、值引用 `self`、运行时依赖上下文与 trait 代码生成协议有机结合，同时严格维持定义期可检查性与零运行时代码对象开销。

#### 模式 1：配置驱动的多级字节验证管线（单洞链 + `inline for` + `self` 状态追踪）

下面的生成器在编译期依据有限规则列表构造一条字节过滤管线，同时用 `self` 值引用在生成器内部统计生效规则数、并用程序契约约束管线深度：

```flurry
struct Rule {
    min_byte: u8,
    max_byte: u8,
    accept_on_hit: bool,
}

struct PipelineStats {
    emitted: u8,
}

impl PipelineStats {
    comptime fn record(self)
    where requires self.emitted < 255u8,
          ensures self.emitted == self'old.emitted + 1u8
    {
        self.emitted += 1u8;
    }
}

comptime fn emit_rule_chain(
    rules: Array<Rule, n>,
    .default_result: bool = false,
) -> < byte: u8 |- bool >
where n: usize, requires n <= 16usize
{
    var stats = PipelineStats { emitted: 0u8 };
    var code: < byte: u8 |- bool > = '(default_result);
    var idx = n;
    while idx > 0usize {
        idx -= 1usize;
        const rule = rules[idx];
        const previous = code;
        stats.record();
        code = '(if byte >= rule.min_byte and byte <= rule.max_byte {
            rule.accept_on_hit
        } else {
            ~<previous>
        });
    }
    code
}

fn is_ascii_token(byte: u8) -> bool {
    const rules: Array<Rule, 3> = [
        Rule { min_byte: 48u8, max_byte: 57u8, accept_on_hit: true },
        Rule { min_byte: 65u8, max_byte: 90u8, accept_on_hit: true },
        Rule { min_byte: 97u8, max_byte: 122u8, accept_on_hit: true },
    ];
    const check = emit_rule_chain(rules);
    ~[byte = byte]<check>
}

test ascii_token_pipeline {
    println("{} {}", is_ascii_token(65u8), is_ascii_token(33u8));
}
```

逐步推演该生成器的编译与执行边界：

1. **前置契约检验**：进入 `emit_rule_chain` 前验证 `n <= 16usize`（此处 `n = 3usize`，通过）。该谓词属于程序验证层，绝不进入 PTC。
2. **值引用 `self` 局部演化**：每次迭代调用 `stats.record()` 通过 `ComptimeSlots` 值引用就地递增 `stats.emitted`，并检验 `self.emitted == self'old.emitted + 1u8`；`stats` 纯属编译期状态，不会进入任何生成的 runtime 代码。
3. **逆序单洞链组装**：循环从末尾索引向前包裹，每层 `'(if ... { ... } else { ~<previous> })` 严格包含 1 个代码接入点，满足单洞约束；`rule.min_byte`、`rule.max_byte` 与 `rule.accept_on_hit` 在每次迭代被冻结为目标常量。
4. **单次外层映射**：调用点 `is_ascii_token` 只需写一次 `~[byte = byte]<check>`，同时替换表将统一的接口端口 `byte` 一致绑定到整个嵌套条件链中。
5. **零运行时生成开销**：展开后等价于三层平铺的 `if / else if / else`，目标二进制中不存在 `Rule` 数组、`PipelineStats` 或 `emit_rule_chain` 入口。

#### 模式 2：带运行时依赖身份的有序上下文组合

在 Flurry 中，分配器、区域句柄与带所有权见证的视图常常通过运行时依赖类型表达（参见[运行时依赖类型](../type/runtime-dependent-type.md)）。当开放代码的上下文 Ψ 中存在后项类型依赖前项身份的情形时，CMTT 的有序上下文与同时替换规则保证依赖链不被破坏：

```flurry
struct Tag where quote handle: lift *u32 {
    offset: u32,
}

pure comptime fn read_tagged()
    -> < handle: *u32, tag: Tag<handle> |- u32 >
{
    '(tag.offset)
}

fn use_tagged(
    primary: *u32,
    tag_primary: Tag<primary>,
) -> u32 {
    const reader = read_tagged();
    ~[handle = primary, tag = tag_primary]<reader>
}
```

上述上下文 Ψ = (handle: *u32, tag: Tag<handle>) 揭示了三条不可妥协的检查规则：

1. **次序不可倒置**：若将上下文误写为 `< tag: Tag<handle>, handle: *u32 |- u32 >`，检查器在解析 `Tag<handle>` 时找不到前序绑定 `handle`，在定义期直接拒绝。
2. **身份一致性不可借同型对象蒙混**：若 `use_tagged` 另有一个同类型但身份不同的 `secondary: *u32` 与 `tag_secondary: Tag<secondary>`，试图执行 `~[handle = primary, tag = tag_secondary]<reader>` 会立即报错——因为代入 `handle ↦ primary` 后期望的第二个参数类型是 `Tag<primary>`，而 `tag_secondary` 的类型是 `Tag<secondary>`，两者类型身份不相等。
3. **不读取指针内容**：整个编译期替换仅比较 `primary` 与 `secondary` 的绑定身份，绝不解引用 `*u32` 指针，也不把指针地址物化为常量。

#### 模式 3：Trait 驱动的可扩展代码生成协议与值索引特化

当库希望允许不同后端或策略类型各自提供编译期特化的代码生成逻辑，同时又对调用方保持统一的静态接口时，可以结合“值索引 nominal 类型 + trait 生成器方法 + 关联标量契约”：

```flurry
trait CodecPolicy where strict: bool {
    assoc allow_fallback: bool = not strict;

    comptime fn emit_check() -> < value: u8 |- bool >
    where requires Self.as(CodecPolicy<strict>).allow_fallback or strict;
}

struct AsciiCodec where strict: bool {}

impl CodecPolicy<true> for AsciiCodec<true> {
    comptime fn emit_check() -> < value: u8 |- bool > {
        '(value < 128u8)
    }
}

impl CodecPolicy<false> for AsciiCodec<false> {
    comptime fn emit_check() -> < value: u8 |- bool > {
        '(value <= 255u8)
    }
}

fn check_byte(value: u8, comptime strict: bool) -> bool {
    const checker = AsciiCodec<strict>.as(CodecPolicy<strict>).emit_check();
    ~[value = value]<checker>
}

test codec_policy_dispatch {
    println("{} {}", check_byte(200u8, true), check_byte(200u8, false));
}
```

该模式的工程优势在于：

- **编译期零开销静态分派**：`AsciiCodec<true>` 与 `AsciiCodec<false>` 拥有各自独立的名义身份与互斥 `impl`，不存在任何 runtime 虚表或分支判断。
- **公开接口与契约统一**：调用方只需依赖 `CodecPolicy<strict>` 的公开签名、默认值与关联标量契约，无需关心具体实现内部如何命名端口或组织单洞链。
- **泛型调用安全**：当 `strict` 尚未在泛型调用者内部具体化时，trait 分派与展开沿分阶段绑定路径保持完备的接口检查，待调用者实例化为 `true` 或 `false` 后立即完成代码物化。

---

### CMTT 与其他元编程及复用机制的定位区分

Flurry 将不同层次的代码复用与元编程职责清晰拆分到正交的机制中，避免用单一“万能宏”混淆词法拼接、类型检查与运行期控制流。下表给出六种相关机制的精确选型指南：

| 机制 | 所属层级 | 输入/输出形态 | 求值与展开保证 | 卫生与类型检查时机 | 典型适用场景 | 参考文档 |
| --- | --- | --- | --- | --- | --- | --- |
| **模板宏（Template Macro）** | 前端语法层 | 语法片段 → 语法结构 | 编译前端展开 | 按模板规则与卫生约定检查 | 声明性语法模板与重复语法样板 | [模板宏](../macro/template-macro.md) |
| **构造宏（Construction Macro）** | 前端语法构造层 | 受控前端构造输入 → 语法声明 | 编译前端展开 | 构造阶段验证结构合法性 | 批量生成声明结构与语法构造 | [构造宏](../macro/construction-macro.md) |
| **`inline fn`** | 普通函数优化/提示层 | 普通 runtime 值 → runtime 值 | 优化策略可内联，仍具备普通函数语义 | 普通函数类型检查 | 常规性能敏感小函数 | [内联与引用函数](../functions/inline-and-quote.md) |
| **`quote fn`** | CMTT 参数化代码层 | 普通实参（求值一次）+ 可选 `comptime` / `implicit quote` → 必展开主体 | **必须确定性展开**；无 runtime 函数入口；逻辑 `return` 边界 | 模板定义期全检；接入点二次全检 | 零开销抽象、必须消除调用帧的底层原语、多臂规则 | [Quote 函数与模板](quote-functions-and-templates.md) |
| **`template fn` / `template quote fn`** | CMTT 签名与正文复用层 | 复用签名，或经 `quote lambda` 授予受控上下文给实例正文 | 保留实例自身类别（`fn` / `quote fn`）或接入正文 | 接口与授予上下文在定义期验证 | 统一接口家族、带上下文框架、分散规则集 `use` | [模板](../functions/templates.md) |
| **CMTT 生成器（`comptime fn -> < Ψ \|- T >`）** | 一等模态代码值层 | `comptime` 数据/回调/代码值 → 开放表达式或模式代码值 | `comptime` 组装，接入点 `~<...>` 卫生替换与物化 | 定义期验证上下文 Ψ、单洞、DR-0019 与 `unsafe` | 自动机、决策树、协议解包器、多级代码组合 | 本章全部专题 |

**核心选型原则**：

1. 若只需要复用函数逻辑且不需要强制消除调用帧，优先使用普通 `fn` 或 `inline fn`。
2. 若要求**确定性展开**、保留普通实参一次求值与逻辑 `return` 边界，或向调用者接入上下文变量，使用 `quote fn` 或 `template fn`。
3. 若需要在编译期通过循环、状态机、数据结构或回调**程序化组装**结构可变的开放 runtime 代码或模式代码，使用 CMTT 生成器与 `< Ψ |- T >` / `< T -| Ψ >`。
4. 若只需要把一个编译期算出的普通数据值转换到 runtime 常量或运行时对象，直接使用 `comptime` 值与 `Splice` 协议，无需引入 CMTT 代码引用（参见[跨阶段值传递](../comptime/quoting-and-splicing.md)）。

---

### 错误行、可选类型与代数效应在 CMTT 中的组合律

CMTT 对控制流采取“**局部跳转封闭、行类型开放**”的严格策略（DR-0019）：

| 控制/计算特征 | 在 `'(...)` 表达式 quote 内 | 在 `'<...>` 模式 quote 的 guard 内 | 在 `quote fn` 主体内 | 接入点义务 |
| --- | --- | --- | --- | --- |
| 局部闭合的 `while` / `for` + `break` / `continue` | 允许（目标在 quote 内部） | 允许（目标在 guard 内部） | 允许 | 无额外外部控制要求 |
| 未闭合的 `return` | **拒绝**（DR-0019） | **拒绝** | **允许**（仅完成本次 `quote fn` 应用，不退出调用者） | `quote fn` 使用内部结果汇合出口 |
| 未闭合的 `break` / `continue` | **拒绝**（DR-0019） | **拒绝** | **拒绝**（不可跨出函数边界） | 必须先在内部循环闭合 |
| 未闭合的 `resume` | **拒绝**（DR-0019） | **拒绝** | 仅在主体内部自行安装的 handler 臂中合法 | handler 臂 `resume` 对应其所属安装 |
| 可选值 `?T` 与 `null` | 允许，体现在结果类型 `< Ψ \|- ?T >` | 允许 | 允许 | 接入点按普通 `?T` 处理（如 `let v? = ... else { ... }`） |
| 错误传播 `!E`（如 `error E.Var`） | 允许，体现在结果类型 `< Ψ \|- !E T >` | 需在 guard 内消除或匹配协议约束 | 允许，体现在签名 `-> !E T` | 接入点须向上传播 `!E` 或用 `expr! { ... }` 消除 |
| 代数效应请求 `#Eff`（如 `op()#`） | 允许，体现在结果类型 `< Ψ \|- #Eff T >` | 需受 guard 阶段与效应边界约束 | 允许，体现在签名 `-> #Eff T` | 接入点须向上传播 `#Eff` 或用 `expr# { ... }` 处理 |
| `inline effect` 封闭 handler | 展开后在物化期尝试消除 | 不适用 | 随 staged 绑定与展开后在物化期消除 | 保持清理顺序一致；不支持时整体回退 |
| `unsafe { ... }` / 调用 `unsafe fn` | 允许，代码类型升格为 `unsafe < Ψ \|- T >` | 允许时传播安全要求 | 要求 `unsafe quote fn` 或内部 `unsafe` 契约 | 接入点必须处于 `unsafe` 函数或 `unsafe` 块内 |

#### Handler 控制出口与 `quote fn` 逻辑边界的精确区分

当 `quote fn` 与代数效应 handler 嵌套使用时，以下三条边界规则必须同时成立：

1. **外层 handler 的 `return` 属于调用者**：在 `fn caller() -> T { my_quote_fn(arg)# { op() => return fallback, } }` 中，handler 安装在 `caller` 内，因此 `return fallback` 退出的是 `caller`（同时先按逆序清理展开后的 `my_quote_fn` 局部活跃资源与 handler 局部资源）。
2. **内层 handler 的 `return` 属于 `quote fn` 应用**：若 `my_quote_fn` 在自身函数体内部安装了 `work()# { op() => return early, }`，则该 `return early` 仅完成 `my_quote_fn` 的本次逻辑应用并将 `early` 交付给调用表达式，绝不退出外层 `caller`。
3. **handler 的 `resume` 回归暂停点**：无论 handler 位于内层还是外层，`resume val` 仅将 `val` 作为效应请求的结果交付并恢复展开主体继续执行，随后仍经过正常返回路径与后置条件 `ensures` 检验。

---

### 类型信息预检（Static Type Pre-Inspection）决策流水线

在不改变实参从左到右求值顺序的前提下，生成器调用的参数类型预检遵循一套确定、有限且无副作用的五步流水线：

```text
步骤 1：收集显式上下文与固定证据
   ├─ 读取显式尖括号子句实参（Type 与值子句）
   ├─ 读取来自外层赋值、局部 const 标注或直接 splice 的目标代码接口
   └─ 解析不带泛型约束的 typealias 链与静态 normal-form 头（含 Tuple）

步骤 2：扫描实参列表（绝不执行任何运行/编译期求值）
   ├─ 固有类型字面量（bool、char 等；跳过无后缀数字字面量）
   ├─ 已命名函数值、显式泛型函数值与静态闭包限定 %{...} comptime fn(...) -> ...
   ├─ 已知布局的内建拥有型字段（struct / 匿名记录 / 元组包字段）
   ├─ 已知函数类型的调用返回签名与类型一致的 if / when / match 分支合并
   └─ 块尾表达式与内建绑定 / 元组 / 结构 / 枚举 / as / or 模式的静态布局投影

步骤 3：推进依赖默认链（按声明顺序，不反推）
   ├─ 当某前序 Type 或值子句已经确定时，按声明顺序计算依赖它的静态/comptime 默认项
   └─ 将新得到的 Type / 值索引写回调用候选（不覆盖显式供应，不覆写冲突默认值）

步骤 4：按源码从左到右逐项检查与求值实参
   ├─ 利用当前候选为 tactic lambda / 无捕获 lambda 建立部分函数上下文
   ├─ 利用已完成的 Type 上下文检查无后缀数字字面量范围与 quoted code 主体
   ├─ 变参直接收集与具名元组字面量整包逐元素更新候选并向后续元素传递新证据
   └─ 生产函数、包表达式与 do 块均在其原源码位置严格求值一次

步骤 5：收敛校验与冻结发布
   ├─ 核对所有未解类型变量均已收敛（绝不发布带推断变量的 SemanticPool 类型）
   ├─ 核验全部 trait bound、类型等式、值域边界与程序前置契约 requires
   └─ 进入生成器 invocation 或拒绝未决/越界调用
```

该流水线清晰解释了预检的**能力上限**：

- 它不会为了提前推导类型而执行用户自定义的 `Type` 生产函数、包生产函数、getter 方法或条件分支；
- 它不会对无后缀数字字面量提前假设默认 `Integer` 类型，从而保留目标接口指定 `u8`/`i32` 等定宽类型的能力；
- 它不会解开任意循环依赖或反向求解一般值子句计算——遇到超出静态证据范围的调用时，明确要求显式尖括号子句实参或局部接口注解，而不是猜测不确定的类型。

---

### 编译期构造预算（Construction Budget）计量细则

为了保证任意递归代码生成、循环展开与模板组合在编译期具备可预测的资源边界，`luna` 对所有 CMTT 编译期操作实行**统一构造预算**计量。下表列出计入预算的八类操作及其超限语义：

| 预算消耗项 | 计量对象 | 当前明确上限 / 策略 | 超限后的规范行为 |
| --- | --- | --- | --- |
| 生成器递归与转调帧 | 每次 `comptime fn` / 模式生成器调用帧建立与切换 | 共享调用深度与总步数预算 | 立即中止生成并报告调用链，不发布部分代码 |
| `while` 循环迭代 | 每次条件求值与循环体执行 | 共享总构造预算 | 终止潜在死循环定义在实际调用时的无限展开 |
| `inline for` 整数范围展开 | 展开次数、端点算术、模式选择与守卫计算 | 单范围上限 `100,000` 次，且计入共享预算 | 超过上限即拒绝；空范围不消耗循环体展开预算 |
| `tuple_enumerate` 展开 | 逐元素类型检查、过滤与迭代体执行 | 计入共享构造预算 | 超限拒绝 |
| `ComptimeSlots` 与 `'old` 快照 | 赋值更新帧多根复制、活动数据读取、入口 `'old` 复制与接收者写回 | 计入同一 invocation 预算并校验构造责任 | 回滚存储内容与所有权状态，绝不发布半刷新快照 |
| 代码节点与接口复制 | 类型结构、端口名称、替换连接表与代码主体复制 | 计入复制预算（鼓励不可变共享节点避免 O(E²) 退化） | 防止组合爆炸撑爆编译器内存 |
| `quote fn` 递归展开与 trait 转发 | 每次模板展开、实参新鲜化、接口重映射与 trait 方法转发 | 共享展开深度与工作预算 | 明确报错并附带完整展开链，**绝不静默回退为 runtime 调用** |
| 程序验证器契约证明 | trait 前置条件逆变兼容与生成器谓词推理 | 有界验证器步数预算 | 超限返回 `Unknown` 并拒绝兼容性证明，绝不乐观放行 |

---

### 当前实现覆盖率与完整规范对照矩阵

以下对照表按功能模块汇总当前 `luna` 编译器在 CMTT 主题下的精确实现进度与完整规范要求，便于开发者快速区分“当前可验证使用的子集”与“后续主线待补齐的规范能力”：

| 编号 | CMTT 规范能力模块 | 完整语言规范契约 | 当前 `luna` 实现状态 | 验证与边界说明 | 对应专题 |
| --- | --- | --- | --- | --- | --- |
| 1 | 局部表达式 quote (`'(...)` / `'[...](...)`) 与 splice (`~<...>` / `~[...]<...>`) | 卫生身份、默认/显式同时替换、单洞、DR-0019、`unsafe` 传播 | **已接通** | 含解析、elaboration、IIR 实例化与参考解释执行回归 | [代码引用与阶段](quotation-and-stages.md)、[上下文与替换](contexts-and-substitution.md) |
| 2 | 代码值整体绑定（`_` 丢弃与 `as` 别名） | 丢弃仍执行生成器与契约；`var` 别名独立可变；不开放代码解构 | **已接通** | 已纳入源码回归 | 本章 |
| 3 | 显式 `comptime fn`（含 `pure` 与非 `pure`）表达式代码生成器 | 接收完成数据、回调与代码参数，组合并返回代码值；定义期全检 | **已接通** | 支持标量、`Type`、`Tuple`、匿名记录、`struct`/`enum`/`newtype` | 本章 |
| 4 | 回调、runtime 函数身份与显式环境 `comptime` 闭包快照 | 无捕获/拥有型捕获（图内共享可变状态）、runtime 声明身份透传 | **已接通（循环捕获图除外）** | 递归验证捕获图与隐藏值子句域；禁止活动值引用逃逸 | 本章 |
| 5 | `lambda` 回调、tactic `_0`、尾随 `do` 与无副作用类型预检 | 保持源码求值次序前提下预检函数/字段/块/模式/泛型/变参类型 | **已接通（`quote lambda` 除外）** | 不提前执行生产函数；不向 `SemanticPool` 发布未决推断变量 | 本章 |
| 6 | 生成器参数协议（可选默认、位置/属性变参、`...` 展开、`implicit` 具名） | 按源码顺序求值显式实参，按声明序补全缺省项 | **已接通（自动 `implicit` 供应除外）** | 暂不支持代码容器变参收集与自动 `implicit` 查找 | 本章 |
| 7 | 生成器控制流（`if`/`when`/`match`/`while`/`inline for`/`tuple_enumerate`/`let-else`） | 独立 comptime 控制目标、`ComptimeSlots` 原子更新帧、`BitVec` 复合写回 | **已接通（协议 `for` 除外）** | `inline for` 上限 100,000 次；定义期检查不可达分支 | 本章 |
| 8 | 局部 `Type` 绑定、schema 投影与 `meta.List<Type>` 构造 `Tuple` | 保留 normal-form 头；写入/调用后保守失效 schema 快照 | **已接通** | 未知 `Type` 生产函数不提前执行 | 本章 |
| 9 | 生成器 `Type` 子句与可冻结数据值子句 | 依赖值域、值默认链、`Type` 与值默认联动、从数据/代码推导索引 | **部分接通** | 不提供一般值子句反向推断；不开放 `quote fn` 值泛型子句 | 本章 |
| 10 | 固有与 trait 生成器方法（静态与 `self` 值引用） | 公开接口优先、父级 `Type`/值参数、无 `*self`、`requires` 逆变证明 | **部分接通** | 代码结果绑定契约待补齐 | 本章 |
| 11 | 值索引 nominal 类型、泛型 `impl` 推导与开放记录互斥 | 标量与开放记录固定字段互斥、抽象值 invocation (`AbstractValueUnresolved`) | **已接通（nominal 一般程序前置规格除外）** | 不反解不透明 normal-form 头；不向 PTC 塞入程序谓词 | 本章、[一致性](../traits/coherence.md) |
| 12 | `quote fn`（普通/默认/泛型/固有/trait/变参/`lambda`/`comptime` 参数） | `quote_templates` 存储、必展开、逻辑 `return`、契约、效应与清理调度 | **部分接通** | 尚缺 `implicit quote`、值泛型子句、callable 桥接与 arm 模板汇合 | [Quote 函数与模板](quote-functions-and-templates.md) |
| 13 | `inline effect` 物化期封闭 handler 消除（含 trait `quote` 方法） | 在 staged 展开与类型替换后消除封闭 handler，保持清理顺序 | **已接通** | 不满足条件时完整回退，绝不半截删除 | 本章 |
| 14 | 生成器程序契约（`requires`/`ensures`/`'old`/变参解构/穷尽 `match`/`or`/多项式推理） | 归程序验证层，版本感知低次多项式消项与关联标量观察 | **已接通（代码结果观察与类型模式除外）** | 预算耗尽返回 `Unknown` 并拒绝 | 本章 |
| 15 | 局部模式代码 `< T -\| Ψ >` 与基础模式生成函数 | 构造期类型检查、新鲜化绑定、默认/显式输出连接、单洞与控制边界 | **部分接通** | 配对定向检查、runtime 依赖重绑定、模式变参集合与完整 arm 待实现 | [模式与 quoted arm](patterns-and-arms.md) |
| 16 | 异构代码容器与 `Any` / `any` 代码见证恢复 | 保留真实类别/接口/上下文/rank，禁止从 `any` 凭空伪造程序 | **待实现** | 规范契约已定，当前未接入代码容器运行时/编译时恢复 | [Any 与代码见证](any-and-code-evidence.md) |
| 17 | Rank-1 上下文多态与 `implicit quote` 自动供应 | 最外层量化 Ψ，跨调用实例化；模板 `quote lambda` 上下文授予 | **待实现** | 规范契约已定，当前仅支持具体上下文接口与显式具名 `implicit` | [代码引用与阶段](quotation-and-stages.md)、[Quote 函数与模板](quote-functions-and-templates.md) |
| 18 | 运行时依赖类型身份替换与完整 quoted arm / `use` 规则集合 | 随 σ 同步更新依赖身份；模板 arm 聚合单洞导入 | **待实现** | 规范契约已定，详见对应专题 | [上下文与替换](contexts-and-substitution.md)、[模式与 quoted arm](patterns-and-arms.md) |

---

### 生成器回调、闭包图重建与分阶段求值时序深析

由于 CMTT 生成器既能接收纯函数回调、带拥有型捕获环境的闭包，又能透传 `runtime fn` 与静态 trait 方法的声明身份，准确把握各类可调用对象的生命周期边界与求值次序，对于编写无意外状态串用的大型生成器至关重要。

#### 1. 四类可调用值在编译期的数据重建与状态隔离模型

| 可调用值类型 | 内部存储载体 | 同一 Invocation 内重复引用 | 跨 `const` 物化边界 | 可否嵌套于 `struct`/`enum`/`Tuple` | 可否作为 quote 内运行目标 |
| --- | --- | --- | --- | --- | --- |
| 已命名 `comptime fn` / 显式泛型实例 | 声明身份 + 经域检查的实例实参 | 无状态，多次调用互不影响 | 保留声明身份与实参 | 允许（递归重建字段） | 禁止（阶段错误） |
| 无捕获 `comptime` lambda | 已检查的抽象体 | 无状态，多次调用互不影响 | 保留已检查函数体 | 允许（递归重建字段） | 禁止（阶段错误） |
| 显式环境 `%{...}` `comptime` 闭包 | 已检查主体 + 经快照验证的拥有型捕获环境 | **共享同一闭包节点与当前状态**（连续调用及跨生成器转发保留状态更新） | **建立新快照边界**（从保存时的当前值独立起步，互不串状态） | 允许（递归验证全部捕获图，禁止循环图） | 禁止（阶段错误） |
| 已命名 `runtime fn` / 静态 trait 方法 | 声明身份 + 经域检查的实例参数（含隐藏值子句） | 仅搬运身份，不可直接调用 | 保留声明身份与完整实参 | 允许（含只读 comptime 闭包捕获） | **允许**（调用留到 runtime，保留前置契约） |

#### 2. 同一 Invocation 共享闭包节点 vs 独立常量快照边界

下面的完整示例对比了“同一生成过程转发同一可变闭包”与“跨越独立 `const` 边界建立各自快照”的精确差异：

```flurry
typealias StepToggle = %{state: bool} comptime fn() -> bool;

comptime fn make_step_toggle() -> StepToggle {
    var state = false;
    || {
        state = not state;
        state
    }
}

comptime fn advance_once(cb: StepToggle) -> bool {
    cb()
}

comptime fn shared_in_one_invocation(cb: StepToggle) -> < |- Tuple<bool, bool> > {
    -- 同一次生成过程把 cb 转发给另一个生成器函数，保留同一闭包节点身份：
    let first = advance_once(cb);
    let second = cb();
    '((first, second))
}

fn verify_sharing() -> bool {
    -- 同一次 invocation 内 first == true, second == false：
    const pair_a = shared_in_one_invocation(make_step_toggle());
    -- 另一个独立的 const 物化从全新的 false 起步，与 pair_a 完全隔离：
    const pair_b = shared_in_one_invocation(make_step_toggle());
    let (a1, a2) = ~<pair_a>;
    let (b1, b2) = ~<pair_b>;
    a1 and not a2 and b1 and not b2
}
```

如果把 `shared_in_one_invocation` 中的闭包同时放入一个二元元组 `(cb, cb)` 再分别取出调用，两个字段指向的仍是**同一个闭包节点**，因此通过第一个字段发生的更新立刻对第二个字段可见。相反，若某个闭包被保存进某个已物化的常量，再在另一处读取该常量，则每次物化边界都会冻结出独立的初始快照，避免不同函数之间的代码生成彼此污染。

#### 3. 生成器调用的完整分阶段求值时间线

当一个包含接收者、显式位置实参、具名可选实参、变参展开包、属性记录、`implicit` 具名实参与程序契约的生成器方法被调用时，编译器严格遵守以下九步时序：

```text
阶段 1（静态类型预检 — 零副作用）
   └─ 读取显式尖括号子句、目标代码接口、固有字面量、函数/字段/块/模式静态类型证据；
      推进已就绪的依赖默认链；绝不调用生产函数或观测未知值。

阶段 2（值接收者求值）
   └─ 若为带 self 的固有或 trait 生成器方法，按源码顺序最先求值接收者表达式一次；
      comptime self 绑定到调用方的 ComptimeSlots 槽位（值引用）。

阶段 3（显式实参按源码从左到右各求值一次）
   ├─ 位置实参、具名可选实参、显式 implicit 实参与属性字段均在各自原始源码位置求值一次；
   ├─ 计算型元组展开 ...packet() 在原位执行一次 comptime invocation（空包亦保留执行与检查）；
   ├─ 变参逐元素与具名元组字面量整包在每个元素完成后立即更新候选类型上下文；
   └─ 绝不把分散的属性或包元素提前合并到同一求值时刻。

阶段 4（收集与缺省参数补全 — 按声明顺序）
   ├─ 将已求值的位置变参组装为 Tuple（保留 normal-form 头），将属性组装为匿名记录；
   ├─ 对未显式供应的可选参数按声明顺序计算默认表达式（前序参数可见，后序不可见）；
   └─ 显式覆盖的可选参数完全跳过其默认表达式执行（即使默认计算发散也不触发）。

阶段 5（入口快照与前置契约 requires 检验）
   ├─ 在公开接口的参数环境中建立入口快照（含 self'old 与不可变聚合参数的 'old）；
   ├─ 扣减快照复制预算并检验存储构造责任；
   └─ 求值公开 requires 谓词；若失败立即停止本次生成，不进入主体，不交付代码。

阶段 6（Trait 接口到实现帧的重映射）
   └─ 若经 trait 静态分派，将公开接口准备好的数据、值引用 self 与代码端口按身份映射至所选 impl 帧。

阶段 7（生成器主体执行）
   ├─ 在隔离调用帧与 ComptimeSlots 上执行控制流（if / when / match / while / inline for / tuple_enumerate）；
   ├─ 每次数据更新在独立更新帧内原子冻结提交，失败回滚；
   └─ 每次构造 quote 冻结当前数据快照，不保留活动槽位引用。

阶段 8（出口重映射与后置契约 ensures 检验）
   ├─ 将实现返回的代码接口重映射回公开 trait 接口（保留合法默认对应）；
   ├─ 在尾表达式与每条提前 return 路径上统一检验公开 ensures（引用阶段 5 的 'old 快照）；
   └─ 失败则丢弃结果且不交付代码（若主体发散耗尽预算，则直接报预算错而不检查 ensures）。

阶段 9（环境恢复与见证交付）
   └─ 恢复外层类型与局部数据环境，交付保留完整代码类别、端口、固定依赖与安全级别的最终代码见证。
```

---

### 开放记录、值索引 Nominal 与抽象值推理决策表

在编写带值索引参数的泛型 `struct`/`enum`/`trait` 与 CMTT 生成器时，编译器必须在“静态确定可互斥”与“抽象值尚不可观测”之间划出毫不含糊的界线。

#### 1. `impl` 互斥与覆盖判定矩阵

| 两个 `impl` 头部的差异特征 | 一致性（Coherence）判定 | 原因与证据来源 |
| --- | --- | --- |
| 不同的已完成标量索引（如 `Flag<true>` vs `Flag<false>`） | **互斥（允许共存）** | nominal 身份由已完成常量值唯一区分，无需引入 PTC 值方程 |
| 不同的 nominal subject（如 `HostA` vs `HostB` 同实现 `Build<flag>`） | **互斥（允许共存）** | subject 类型身份不相交，无需比较抽象值 `flag` |
| 相同 subject + 开放记录中存在固定常量判别字段不同（`{ tag: true, enabled: flag }` vs `{ tag: false, enabled: flag }`） | **互斥（允许共存）** | 部分开放记录的固定字段直接证明索引空间不相交 |
| 相同 subject + 同一位置均为抽象值参数（如 `Flag<a: bool>` vs `Flag<b: bool>`） | **潜在重叠（拒绝）** | 对未知抽象值保守假设可能相交，不反解值方程 |
| 相同 subject + 不透明函数调用索引（如 `Flag<f(x)>` vs `Flag<g(x)>`） | **潜在重叠（拒绝）** | 绝不把不透明计算当成已知常量，也绝不反解 normal-form 头 |
| 经透明记录组装函数 `settings { tag: true, enabled: flag }` 构造的开放记录 | **按固定字段判互斥** | 组装函数透明搬运抽象输入并保留原声明身份，不属于反解不透明范式头 |
| 同一抽象值参数出现在两处索引位置（如 `Pair<flag, flag>`） | **要求两处具体值相等** | 实现匹配与重放时核对多位置推导结果一致，冲突则该 `impl` 不适用 |

#### 2. 抽象符号值在 `comptime_vm` 中的布尔短路与求值规则表

当 `flag: bool` 是尚未具体化的抽象值参数（例如在泛型 `struct` 字段类型计算或 `impl` 头部透明搬运中）时，解释器严格按照下表处理表达式：

| 表达式 | 求值结果 | 规范依据 |
| --- | --- | --- |
| `flag` | 透传残余抽象值 `flag`（保留声明身份与 `bool` 域） | 授权范围内的透明搬运 |
| `Config { enabled: flag }` / `(flag, true)` | 构造含残余字段的聚合，支持再投影 `.enabled` | 允许封装与投影，但拒绝导出为已完成常量 |
| `true and flag` | 透传残余抽象值 `flag` | 左侧已知为 `true`，按短路语义结果恒等于右侧 |
| `false and flag` | 完成常量 `false` | 左侧已知为 `false`，右侧完全不求值 |
| `false or flag` | 透传残余抽象值 `flag` | 左侧已知为 `false`，按短路语义结果恒等于右侧 |
| `true or flag` | 完成常量 `true` | 左侧已知为 `true`，右侧完全不求值 |
| `flag and false` | **报错 `AbstractValueUnresolved`** | 严格从左到右求值，左侧未知即阻塞，绝不借右侧常量倒推 |
| `flag or true` | **报错 `AbstractValueUnresolved`** | 同上，绝不跳过左侧未知值的求值 |
| `not flag` | **报错 `AbstractValueUnresolved`** | 取反必须观测具体布尔值 |
| `if flag { bool } else { bool }` | **报错 `AbstractValueUnresolved`** | 即使两支文本完全相同，条件分支仍须观测 `flag`，绝不跳过条件求值 |
| `flag match { true => ..., false => ... }` | **报错 `AbstractValueUnresolved`** | 判别模式与守卫禁止基于未知值猜测分支或跳过未知守卫 |

---

### 生成器程序契约与版本化低次多项式推理细则

为了使生成器与 trait 接口的前置/后置契约既能支撑真实的工程验证（如缓冲区深度上限、偏移递增与逆变接口放宽），又避免把不可判定的任意算术塞进类型系统（PTC），Flurry 将程序契约推理严格限定在**程序验证层**，并采用**值版本化（Value Versioning）**与**有界验证器**策略。

#### 1. 契约表达式支持边界对照表

| 契约结构 / 表达式形式 | 支持状态 | 所属验证层 | 关键约束与注意事项 |
| --- | --- | --- | --- |
| 标量比较与逻辑组合（`and`/`or`/`not`/`==`/`!=`/`<`/`<=`/`>`/`>=`） | **已支持** | 程序验证层 | 仅允许无效应、纯 comptime（生成器）或纯观察（`quote fn`）谓词 |
| 入口快照 `'old`（不可变参数、聚合字段与 comptime `self'old`） | **已支持** | 程序验证层 | 建立快照消耗预算；`quote fn` 需对应类型具备 `Copy` 观察权限 |
| 结构体字段访问与枚举 `'tag_name` 观察 | **已支持** | 程序验证层 | 保留原名义身份，不因常量展开改变谓词合法性 |
| 变参/元组/结构体/匿名记录不可反驳 `let` 结构解构 | **已支持** | 程序验证层 | 在收集完成后求值；带独立 guard 或失败分支的 `let` 暂未接通 |
| 无效应顺序计算模式 `and ... is ...` | **已支持** | 程序验证层 | 后续模式须覆盖计算结果完整值域；计算本身不为了证明覆盖而执行 |
| 穷尽 `match` 与绑定一致的 `or` 模式 | **已支持** | 程序验证层 | 契约继承/展开时同步重映射候选绑定与出口绑定；不将参数读取误分类为 PTC |
| 关联标量观察（`Type.as(Trait<...>).assoc_val`） | **已支持** | 程序验证层 | trait 实例参数属于观察身份的一部分，绝不跨实例串用事实 |
| 次数 ≤ 3 的 comptime 整数多项式精确来源与消项 | **已支持** | 程序验证层 | 消项前必检输入版本号；不替代溢出与除零检查 |
| 单边整数不等式传递与双边有限区间合成 | **已支持** | 程序验证层 | 赋值立即失效旧版本事实；分支合并只保留两侧公共事实 |
| 契约中观测 quoted runtime 上下文绑定 | **严格禁止** | 阶段检查拦截 | 即使生成器未被调用，定义检查也立即拒绝 |
| 契约中观测返回代码对象自身（代码结果绑定契约） | **待实现** | 尚未接通 | 目前 `ensures` 仅观测数据输入与 `self` 状态 |
| 契约中的类型模式匹配 | **待实现** | 尚未接通 | 尚不能在程序契约 `match` 中使用类型模式 |

#### 2. 版本感知多项式消项与过期证据拒绝示例

下面的对照示例说明版本化验证器在什么时候能够自动证明不等式，以及在什么时候必须要求显式使用 `'old`：

```flurry
-- 合法例 1：无需给 n 提供有限区间，版本一致的公共项 n*n 直接相消证成 n*n + 1 > n*n
trait MonotonicBuilder {
    comptime fn emit(n: Integer) -> < |- bool >
    where requires n * n + 1 > n * n;
}

-- 合法例 2：单边不等式经局部不可变副本传递，且通过逆变放宽满足接口
trait MinSizeBuilder {
    comptime fn emit(size: Integer) -> < |- bool >
    where requires size > 10;
}

struct RelaxedBuilder {}

impl MinSizeBuilder for RelaxedBuilder {
    comptime fn emit(count: Integer) -> < |- bool >
    where requires count > 0
    {
        -- 局部副本建立新值身份，保留 count > 0 的单边事实
        let snapshot = count;
        let next = snapshot + 1;
        -- next > snapshot 与 snapshot > 0 均在当前有效版本上成立
        if next > snapshot { '(true) } else { '(false) }
    }
}

-- 合法例 3：修改 self.count 后，必须用 self'old.count 才能与入口版本比较
struct StepCounter { count: Integer }

impl StepCounter {
    comptime fn bump(self) -> < |- bool >
    where ensures self.count == self'old.count + 1
    {
        self.count = self.count + 1;
        '(true)
    }
}
```

**为什么消项前必须核验版本号**：假设在某段验证路径中，局部变量 `var x: Integer = n;` 之后执行了 `x = x + 1;`。此时旧表达式 `y = x + 1`（基于版本 `x_0` 计算）与新变量 `x`（版本 `x_1`）虽然共享源码标识符 `x`，但在语义上已是两个完全不同的值版本。如果验证器盲目做词法相消，就会把 `y > x` 误算为 `x_0 + 1 > x_0` 而错误通过。Flurry 的验证器严格检查每一项的版本号：一旦输入版本过期，绝不执行跨版本相消；当问题超出三次多项式、缺乏所需区间界或耗尽验证器步数预算时，统一返回 `Unknown` 并拒绝该兼容性证明，始终坚守保守可靠（sound-by-default）的验证底线。

---

### 典型高阶展开与物化等价对照

为了帮助编译器实现者与库作者精确对齐“源码构造”与“物化后目标程序”之间的语义等价关系，本节给出三类典型高阶 CMTT 构造的展开对照推演。

#### 对照 1：带默认参数、提前 `return` 与仿射资源的 `quote fn` 展开

考虑下面包含未使用仿射资源参数、依赖前序参数的默认表达式与提前 `return` 的 `quote fn`：

```flurry
struct Guard { id: u32 }

fn make_guard(id: u32) -> Guard {
    println("create {}", id);
    Guard { id: id }
}

fn next_limit(base: u32) -> u32 {
    println("limit");
    base + 5u32
}

quote fn bounded_pick(
    guard: Guard,
    base: u32,
    .limit: u32 = next_limit(base),
) -> u32 {
    if base > limit {
        return limit;
    }
    base + guard.id
}

fn run_bounded() -> u32 {
    let chosen = bounded_pick(make_guard(10u32), 20u32, .limit = 15u32);
    chosen + 1u32
}
```

展开后的等价 runtime 逻辑结构如下（不含任何对 `bounded_pick` 的机器调用帧）：

1. **按源码顺序对显式实参各求值一次并建立新鲜绑定**：
   - `let __g_1 = make_guard(10u32);`（打印 `create 10`）；
   - `let __base_1 = 20u32;`；
   - `let __limit_1 = 15u32;`（显式覆盖 `.limit`，因此**完全跳过**默认表达式 `next_limit(base)`，不打印 `limit`）。
2. **进入逻辑完成边界（私有结果汇合出口）**：
   - 判断 `__base_1 > __limit_1`（`20 > 15` 为真）；
   - 触发 `return __limit_1`：将 `15u32` 写入本次应用的私有结果槽并跳转到本次应用出口，**绝不退出外层 `run_bounded`**；
   - 即使分支中未使用 `__g_1.id`，在离开 `bounded_pick` 逻辑作用域时仍按逆序释放未消费的活跃资源 `__g_1`（若 `Guard` 实现 `Drop` 则在此处执行析构）。
3. **继续外层调用者执行**：
   - `let chosen = 15u32;`；
   - 返回 `chosen + 1u32`（即 `16u32`）。

若上例省略 `.limit = 15u32`，则在第 1 步完成 `__g_1` 与 `__base_1` 之后，编译器在 `bounded_pick` 的形参环境中补全 `let __limit_1 = next_limit(__base_1);`（读取已绑定的 `__base_1`，绝不重复求值第二实参，也不被调用者中任何同名局部 `base` 捕获）。

#### 对照 2：分阶段 Trait `quote` 方法与物化期 `inline effect` 消除

考虑将 trait `quote` 方法、接口默认参数、显式 `comptime` 参数与 `inline effect` 结合的典型场景：

```flurry
inline effect emit_flag(value: bool) -> bool;

trait Policy {
    quote fn apply(
        self,
        comptime invert: bool,
        input: bool,
        .fallback: bool = input,
    ) -> #emit_flag bool;
}

struct Strict {}

impl Policy for Strict {
    quote fn apply(
        self,
        comptime flip: bool,
        arg: bool,
        .alt: bool = false,
    ) -> #emit_flag bool {
        if flip {
            return emit_flag(not arg)#;
        }
        alt
    }
}

fn evaluate_policy(flag: bool) -> bool {
    Strict {}.as(Policy).apply(true, flag)# {
        emit_flag(v) => resume v,
    }
}
```

编译器沿着严格确定的四步流水线完成该调用的物化：

| 阶段 | 执行动作 | 保留的不变量 |
| --- | --- | --- |
| **1. 实现选择与接口默认重绑定** | 依据 `Strict :- Policy` 选中 `Strict` 的 `quote fn apply`；按**接口声明**补全缺省参数 `.fallback = input`，再按参数位置重绑定到实现的新鲜形参 `alt`（而非采用实现私写的 `false`） | 公开接口契约与默认值优先于实现内部改名与私有默认值 |
| **2. Staged `comptime` 绑定** | 冻结 `comptime flip = true` 并从运行时参数槽中擦除；同步重映射 trait 接口与实现的前后置契约 | 绝不在 IIR 中保留 `comptime` 参数槽或 `quote` 方法入口 |
| **3. 卫生展开与逻辑返回收敛** | 按源码顺序求值接收者 `Strict {}` 与 `flag`；为实现主体建立独立逻辑返回边界并展开 `if true { return emit_flag(not arg)#; }` | 展开主体保持接收者与实参的独立清理作用域边界 |
| **4. 物化期封闭 `inline effect` 消除** | 检测到 `emit_flag` 为 `inline effect` 且外层 handler 封闭覆盖全部展开后请求，直接消除 handler 安装与 `emit_flag(...)#` 请求，将 `resume v` 折叠为返回 `not flag` | 若存在未展开效应调用或不支持的控制结构，则**整体回退**保留完整 handler 安装 |

#### 对照 3：混合实参、变参展开、属性记录与 `lambda` 回调的求值与预检追踪

考虑如下同时包含 tactic `lambda`、计算型元组展开、交错具名参数与属性收集的生成器调用：

```flurry
comptime fn make_pair() -> Tuple<u8, bool> { (200u8, true) }

comptime fn assemble(
    lambda check: comptime fn(T, bool) -> bool,
    first: T,
    second: bool,
    ...attrs: U,
) -> < |- bool >
where T, U
{
    let ok = check(first, second);
    '(ok)
}

fn run_mixed() -> bool {
    const code = assemble {
        _0 == 200u8 and _1,
        ...make_pair(),
        tag: 'k',
        enabled: true,
    };
    ~<code>
}
```

编译器执行“预检（Pass 0）与实际求值（Pass 1）严格分离”的两趟流程：

1. **Pass 0（零副作用静态预检）**：
   - 扫描 `...make_pair()`，从 `make_pair` 的返回签名 `Tuple<u8, bool>` 静态获知展开宽度为 2、元素类型依次为 `u8` 与 `bool`，从而推出 `T = u8`（**绝不调用 `make_pair()`**）；
   - 扫描属性字段 `tag: 'k', enabled: true`，静态确定匿名记录类型 `U = { tag: char, enabled: bool }`；
   - 为第 1 槽 `check` 建立部分函数上下文 `comptime fn(u8, bool) -> bool`，使 `_0 == 200u8 and _1` 在检查时即获得准确参数类型。
2. **Pass 1（严格源码顺序求值与收集）**：
   - 第 1 位置：检查并准备无捕获 tactic 回调 `|_0, _1| _0 == 200u8 and _1`（不调用主体）；
   - 第 2 位置：在原位执行 `make_pair()` **恰好一次**，冻结元素 `(200u8, true)` 并按序供应 `first` 与 `second`；
   - 第 3–4 位置：按源码顺序依次求值 `'k'` 与 `true`，最终组装为匿名记录 `attrs`；
   - 全部实参就绪后核验契约并执行 `assemble` 主体，产出闭代码 `'(true)`。

---

### FCU / `BodyIr` / `IIR` 内部表示规范与产物存活矩阵

为了防止仅存在于编译期的元信息意外泄漏到可执行机器码，编译器对每一类 CMTT 内部 IR 节点规定了严格的**阶段存活上限（Phase Survival Ceiling）**。任何对象越过其存活上限出现在下游 IR 中，都属于必须触发内部一致断言（ICE）的严重编译器缺陷。

| 内部 IR 节点 / 表示 | 引入阶段 | 合法存活范围 | 严禁出现的下游阶段 | 核心不变式与 Dump 约定 |
| --- | --- | --- | --- | --- |
| `ExpressionCodeInterface` / `CodeFunctionSignature` / `CodeInput` | 声明收集 & Elaboration | Elaboration 接口世界 & FCU 签名表 | 普通可执行 `IIR` / LLVM | 显式区分 comptime 数据与代码输入；保留 normal-form 头与绑定身份 |
| `MethodSignature`（生成器分支） | 声明收集 & Elaboration | Elaboration 接口世界 | 普通可执行函数表 / IIR | 普通 callable 摘要与 IIR 调用必须拒绝生成器签名 |
| `quote_templates` / `(quote-template ...)` | Elaboration | FCU 模板表（含待实例化泛型调用者） | 最终可执行 `IIR` / LLVM | 不进入 runtime 函数入口表；所有直接应用在物化前必须完成展开 |
| `ComptimeSlots`（含 `self` 值引用槽） | Comptime Invocation | 单次生成器 invocation 帧 | 跨 invocation 常量导出 / `IIR` | 失败即回滚；不映射为任何源语言指针或目标机器地址 |
| `pattern-code evidence`（抽象模式证据） | 模式生成器定义检查 | 定义期类型与接口检查 | Comptime 执行器 / 物化后 `IIR` | 不是 wildcard，不贡献穷尽覆盖性，实际调用时被真实模式替换 |
| 抽象符号值（`AbstractValue`） | 泛型声明/impl 头部检查 | 授权的抽象 invocation 帧 | 已完成常量导出 / 快照接口 / `IIR` | dump 保留声明身份与类型域；遇具体值观测报 `AbstractValueUnresolved` |
| 私有返回汇合枚举（带编译器来源标记） | `quote fn` 展开 | `BodyIr` & `IIR`（常规值布局） | 不得暴露给用户源码或授予 `Copy` | 来源标记仅证明结构化清理无额外用户行为，空包与移出载荷各有独立清理证据 |
| `(snapshot ...)` / `(require-predicate ...)` / `(ensure-predicate ...)` | 契约展开（`quote fn` & 生成器） | `BodyIr` & `IIR` 验证/参考解释层 | 不得在验证器中被当作隐式 `assumes` | 显式区分入口快照、调用义务与返回义务，支持失败注入回归 |
| 未决推断变量（`SemanticPool` 临时变量） | 调用候选推导 | 单次调用候选内部 | 发布后的 `SemanticPool` 类型 / `IIR` | 任何未收敛变量不得逃逸进生成器接口或跨查询缓存 |

#### 参考解释器契约回归与清理验证方法论

对于 `quote fn` 展开后涉及代数效应、资源转移与前后置契约的复杂控制流，编译器实现应保留两类正交验证机制：

1. **静态证明要求不放松**：源程序中的 `requires` 与 `ensures` 仍由程序验证层按常规静态规则审查，绝不因运行时保留检查节点而免除静态义务。
2. **参考解释器异常路径注入回归**：在已通过类型与所有权检查的内部 IR 中，允许测试框架主动向 `(require-predicate ...)` 与 `(ensure-predicate ...)` 注入失败结果，以端到端验证以下四条资源清理不变量：
   - **前置条件拒绝**：发生在全部普通实参求值完成之后、展开主体执行之前；仅清理已准备的实参资源，绝不初始化或析构主体与 handler 局部对象；
   - **载荷未转移时的后置条件拒绝**：按常规逆序清理展开主体局部资源与仍归调用作用域持有的实参载荷；
   - **载荷已转入 handler 后的后置条件拒绝**：仅清理剩余活跃所有者，**严禁**对已由 handler 消费并释放的载荷执行二次析构；
   - **trait `quote` 方法接口后置条件拒绝**：单独注入接口继承的后置条件失败时，确认该接口契约未随方法入口展开而消失，且准确拒绝结果并触发剩余清理。

通过将上述形式化规则、阶段存活边界、缓存键不变量与参考解释器清理回归结合，CMTT 在 Flurry 中得以在保持**零运行时代码对象开销**的同时，向编译器前端、标准库与用户程序交付可组合、可验证、卫生且资源安全的代码生成基础设施。

---

### 表达式代码、模式代码、Quoted Arm 与 `Any` 见证的跨专题统一视图

为了便于在阅读本主文档后快速衔接其余六篇 CMTT 专题规范，本节把三种代码形态与 `Any`/`any` 代码见证的关键规范边界汇总为统一的工程参考视图。

#### 1. 三类模态代码的全维度对照矩阵

| 对比维度 | 表达式代码 `< Ψ \|- T >` | 模式代码 `< T -\| Ψ >` | 分支规则代码 Arm(Γ; T; Ψ; U) |
| --- | --- | --- | --- |
| **核心语法形态** | `'(expr)` / `'[σ](expr)`、`~<q>` / `~[σ]<q>` | `'<pat>` / `'[σ]<pat>`、`~<p>` / `~[σ]<p>` | `quote fn f(case pat) use tpl { body }`、`use tpl` |
| **上下文方向** | 消费输入上下文 Ψ，产出值 T | 匹配主语 T，成功路径产出新上下文 Ψ | 在外部 Γ 下匹配 T 产出 Ψ，并在 Γ, Ψ 下交付 U |
| **绑定新鲜化规则** | 为主体内部局部变量分配新鲜身份；外部固定依赖保持原身份 | 每次模式 splice 生成全新成功绑定身份 Ψ'；拒绝合并重复输出名 | 每次规则实例化同步新鲜化模式输出与主体绑定，杜绝跨匹配混用 |
| **失败路径可见性** | 不适用（错误/可选通过 `!E`/`?T` 表达） | 失败路径（`match` 下臂或 `let-else` 的 `else`）完全不可见 Ψ' | 仅当模式与守卫同时命中时，成功绑定进入该臂主体 |
| **控制流边界（DR-0019）** | 封闭边界：禁止未闭合 `return`/`break`/`continue`/`resume` | guard 封闭边界：禁止未闭合控制转移；不改变外层返回推导 | `quote fn` 规则维持逻辑返回边界；`return` 仅完成规则/应用 |
| **单洞约束计数** | 主体至多 1 个接入点（含 `quote fn` 隐式接入） | 嵌套模式 splice 与表达式 splice 共享同一单洞计数 | `match` 内整条 `use rule_set` 协议聚合计作 1 个接入点 |
| **`unsafe` 安全传播** | 内部含 `unsafe` 时升格为 `unsafe < Ψ \|- T >`，接入点须在 `unsafe` 内 | guard/模式若涉不安全边界须在接入点受同等安全检查 | 规则主体与接入匹配点一致受安全分级检查 |
| **穷尽性与抽象证据** | 不涉及模式穷尽性 | 定义期抽象模式仅保留 `pattern-code evidence`，**不贡献穷尽性** | 单条规则可按属性允许非穷尽；汇合后的最终 `match` 必须穷尽 |
| **专题文档** | [代码引用与阶段](quotation-and-stages.md)、[上下文与替换](contexts-and-substitution.md) | [模式与 quoted arm](patterns-and-arms.md) | [模式与 quoted arm](patterns-and-arms.md)、[Quote 函数与模板](quote-functions-and-templates.md) |

#### 2. 模式代码与表达式代码配对定向检查示例

当一个接口同时接收模式代码 `< T -| Ψ >` 与消费该模式成功输出的表达式代码 `< Ψ |- U >` 时，编译器遵循严格的两步定向检查：先确定模式导出的成功上下文 Ψ，再在该虚拟上下文中检查表达式代码的主体，确保正文中的名字严格绑定到本次匹配产出的端口，而非外层偶然同名的局部变量：

```flurry
fn dispatch_once(
    input: u32,
    comptime pat: < u32 -| matched: u32 >,
    comptime on_hit: < matched: u32 |- u32 >,
) -> u32 {
    let matched = 999u32;
    input match {
        ~<pat> => ~<on_hit>,
        _ => matched,
    }
}

test directional_pair {
    let hit = dispatch_once(30u32, '<(10u32..50u32) as matched>, '(matched + 12u32));
    let miss = dispatch_once(5u32, '<(10u32..50u32) as matched>, '(matched + 12u32));
    println("{} {}", hit, miss);
}
```

运行输出 `42 999`，精确体现三条核心规则：

1. **成功臂使用新鲜匹配绑定**：当 `input = 30u32` 时，`~<pat>` 在成功路径上新鲜化出 `matched = 30u32`，`~<on_hit>` 计算 `30u32 + 12u32 = 42u32`，不受外层 `let matched = 999u32` 干扰。
2. **失败臂隔离于模式输出**：当 `input = 5u32` 落入 `_ => matched` 时，模式匹配失败不产生任何模式输出绑定，因此 fallback 分支读取的是外层原有的 `matched = 999u32`。
3. **跨匹配拼接拒绝**：如果在同一函数中先后执行两次独立的 `let ~[matched = a]<pat> = x;` 与 `let ~[matched = b]<pat> = y;`，两者建立的是彼此独立的绑定身份；任何试图把第一场匹配的依赖见证混用到第二场匹配输出上的操作都会在替换依赖检查阶段被拒绝。

#### 3. `Any` / `any` 静态通配描述与代码见证恢复速查

在异构编译期容器中暂存多份接口不同的代码值时，`Any`（类型通配描述）与 `any`（任意 comptime 值通配描述）允许在存储阶段放宽静态标注，但在真正执行 splice 接入之前，必须从**同一份实际代码值**恢复真实的类别、上下文、rank 与安全级别（详见[Any 与代码见证](any-and-code-evidence.md)）：

| 静态信息状态 | 已知静态事实 | 接入前必须兑现的证据 | 典型拒绝边界 |
| --- | --- | --- | --- |
| `q: Any` | 未静态说明 `q` 的代码类别与接口 | 从同一份实际值恢复 `expr`/`pattern`/`arm` 类别、完整接口、安全级别与固定依赖 | 实际为 `< u32 -\| n: u32 >` 模式代码时，不得接入表达式位置 |
| `q: < Ψ \|- Any >` | 已知是表达式代码并明确输入上下文 Ψ | 从实际值取得本次结果交付所需的类型兼容关系 | 实际主体产出 `bool` 时，目标位置要求 `i32` 必须拒绝，绝不反向改写主体 |
| 接口局部含 `Any` / `any` | 允许局部结构匹配或延迟具体化 | 保持真实参数关联、依赖次序与上下文 rank-1 约束 | 未知 Ψ 不等于空 Ψ；不能借 `Any` 隐藏高秩方案或擦除 `unsafe` |
| 直接接入 `~<any>` | 仅含通配占位，无给定程序主体 | 不存在任何合法代码见证 | **一律拒绝**：目标类型 `u32` 绝不能替生成器凭空合成 `0u32` 或任意局部变量 |

此外，从可变编译期容器读取代码元素后所取得的接口见证仅绑定于**读取时刻的那一份代码值**；一旦容器内容被更新，旧的检查结论绝不自动授权随后从同一位置取出的新元素。

#### 4. 从规范到工程实践的完整闭环

汇总本章与全部六篇专题文档，Flurry 的 CMTT 架构由五条不可动摇的支柱共同支撑：

1. **两阶段严格分离**：`comptime` 负责构造、验证、选择与组合代码见证，`runtime` 仅执行物化后的常规目标程序，无运行时代码对象或解释器负担。
2. **上下文即类型**：输入上下文 `< Ψ |- T >` 与模式输出上下文 `< T -| Ψ >` 显式编码绑定依赖与卫生身份，拒绝词法劫持与跨阶段泄漏。
3. **结构受控、表达力开放**：单洞约束与 Rank-1 上下文多态把检查复杂度维持在线性可预测范围，而单洞链循环、`quote fn` 参数化与 `template` 规则聚合足以构造任意复杂的有限状态机与编译期特化管线。
4. **安全与控制边界透明传播**：DR-0019 封闭控制边界、错误行 `!E`、代数效应行 `#Eff` 与 `unsafe < Ψ |- T >` 传播确保代码生成绝不成为绕过安全分层或控制流不变量的后门。
5. **三层验证各司其职**：PTC 严守类型命题且不展开 normal-form 头；程序验证层负责版本化契约与逆变兼容性证明；资源与效应分析在接入展开后的真实控制流上完成 `Once`、`Drop` 与可达性核验。

---

### 核心设计抉择与工程问答（Design Rationale）

以下六组问答集中阐明 Flurry CMTT 规范中关键限制背后的工程动因与边界取舍，供编译器实现者与语言使用者查阅。

#### 1. 为什么采用单洞约束（Single-Hole），而不允许在单份 quote 内写任意多个 `~<...>`？

- **问题根源**：若允许单份 quote 内任意混入多个独立 `~<a_1>`、`~<a_2>`、…、`~<a_k>`，每一处接入都可能携带不同的上下文端口、固定外部依赖、依赖类型关系与控制流汇合，极易导致上下文合并歧义、类型检查复杂度超线性膨胀以及诊断位置失真。
- **Flurry 的方案**：将单份 quote 限制为至多一个代码接入点，使单层检查与洞数统计在源码 AST 上严格呈线性复杂度，并把“多步组合”拆解为清晰的**单洞链**（循环包裹）或**显式接口协议**（如模板的 `use` arm 聚合）。
- **表达力不缩水**：单洞只约束单层 quote 模板的洞数，绝不限制生成程序的最终规模——有限状态机、多层决策树、字节校验管线均可由单洞链线性组装而成（参见[组装有限程序](program-construction.md)）。

#### 2. 为什么上下文多态限制在 Rank-1，而不支持高秩多态代码参数？

- **问题根源**：高秩上下文多态允许一个函数参数携带未实例化的 ∀ Ψ. Expr(Ψ, T) 方案，并在函数体内部针对多个不同上下文反复实例化；这会显著增加上下文推断、子类型/替换约束求解与缓存键规范化的不确定性。
- **Flurry 的方案**：将上下文参数量化严格限定在生成器或模板的最外层（Rank-1），一次调用即确定该次实例化的上下文接口，同时禁止借 `Any` 或 `any` 偷渡高秩方案。这使得上下文替换与增量缓存键始终保持可判定与可重现。

#### 3. 为什么普通 `'(...)` 强制 DR-0019 封闭控制边界，而 `quote fn` 允许内部 `return`？

- **语义区分**：
  - `'(...)` 构造的是**一等表达式代码值**，可能在不同作用域、不同函数乃至不同循环之间传递和多次组合。如果允许其中残留未闭合的 `return`、`break`、`continue` 或 `resume`，一旦代码被接入到另一个恰好存在循环或返回边界的位置，就会发生非预期的控制流劫持。
  - `quote fn` 是**带完整函数签名与逻辑完成边界的参数化代码声明**，其 `return` 明确绑定到“本次 `quote fn` 应用的私有结果汇合出口”，绝不退出外层调用者。
- **错误与效应的统一出口**：当 `'(...)` 需要表达可失败或可中止计算时，只需使用普通错误传播 `!E`、可选值 `?T` 或代数效应 `#Eff`，它们会完整体现在代码结果类型 `< Ψ |- !E #Eff T >` 中，由接入点透明核验或消除。

#### 4. 为什么 comptime 生成器禁止 `*self` / `.ref` / `.*`，而 `quote fn` 方法允许 `*self`？

- **阶段归属不同**：
  - `comptime fn` 生成器运行在编译期虚拟机 `ComptimeVm` 中。comptime 阶段不存在源语言指针类型，需要就地修改调用方编译期状态时，统一通过 `ComptimeSlots` 驱动的 `self` **值引用语义**完成，既消除了宿主地址泄露风险，也保证了失败原子回滚。
  - `quote fn` **不是** `comptime fn`——它描述的是在 `runtime` 执行的确定性展开代码。因此 `quote fn` 的固有方法与 trait 方法合法操作运行时内存与 `*self` 运行时指针接收者，展开时保留对原运行时位置的引用而不引入额外复制。

#### 5. 为什么 `Any` 不能擦除上下文 Ψ 或 `unsafe` 标记，而 `Splice` 不能替代 CMTT `~<...>`？

- **`Any` 是静态放宽而非语义擦除**：把开放代码或 `unsafe` 代码存入类型为 `Any` 的异构编译期容器后，实际代码值依然完整保留其类别、上下文 Ψ、固定依赖 Φ、rank 与 `unsafe` 级别；在接入之前必须从同一份实际值恢复全部见证（详见[Any 与代码见证](any-and-code-evidence.md)）。
- **`Splice` 与 `~<...>` 职责正交**：`Splice` 是把纯数据从 comptime 转换到 runtime 目标类型 `RuntimeTarget` 的普通 runtime trait 方法（参见[跨阶段值传递](../comptime/quoting-and-splicing.md)）；CMTT `~<...>` 则是将带有上下文替换、卫生绑定与控制边界的程序片段接入目标 IR。为某个类型实现 `Splice` 绝不会赋予它代码类别或绕过单洞与阶段检查的资格。

#### 6. 为什么生成器程序契约与值索引一致性绝不送入 PTC？

- **职责分离是可靠性的基石**：PTC（Propositional Type Constraints，类型命题约束）专门负责类型等式、trait bound 与不展开 normal-form 头的类型证明；程序验证层则专门负责变量版本演化、内存可达性、前后置契约（`requires`/`ensures`/`'old`）与低次多项式推理。
- **防止类型检查不可判定**：将任意程序状态断言或一般值方程混入 PTC 会破坏类型检查的可预测性与增量缓存边界。因此，Flurry 在规范与实现两层都严格坚持“PTC 仅证类型命题、程序验证层证程序状态、资源检查层核验接入后的移动与 `Drop` 清理”的三层边界。

---

### CMTT 术语表与跨文档规范索引

下表汇总本章与六篇 CMTT 专题文档中使用的全部核心术语，给出精确定义与权威规范入口，避免与传统宏系统、运行时反射或通用类型擦除概念混淆。

| 术语 | 精确规范定义 | 关联专题与权威规范 |
| --- | --- | --- |
| **CMTT（上下文模态类型论）** | 将开放代码依赖的运行时绑定上下文 Ψ 或模式导出的绑定上下文直接编入代码类型的两阶段元编程类型理论 | 本章、[代码引用与阶段](quotation-and-stages.md) |
| **表达式代码（`< Ψ \|- T >`）** | 驻留于 `comptime` 的代码值；当接入点按序供应满足 Ψ 的 runtime 绑定后，在 runtime 交付类型为 T 的结果 | [代码引用与阶段](quotation-and-stages.md)、[上下文与替换](contexts-and-substitution.md) |
| **不安全表达式代码（`unsafe < Ψ \|- T >`）** | 主体内部包含 `unsafe` 操作并经 DR-0019 安全传播的代码类型；要求 splice 接入点位于 `unsafe` 函数或 `unsafe` 块中 | [上下文与替换](contexts-and-substitution.md)、[安全模型](../program-verification/safety.md) |
| **模式代码（`< T -\| Ψ >`）** | 驻留于 `comptime` 的模式代码值；匹配类型为 T 的主语，成功路径新鲜化并交付绑定上下文 Ψ，失败路径不可见 Ψ | [模式与 quoted arm](patterns-and-arms.md) |
| **Quoted Arm（Arm(Γ; T; Ψ; U)）** | 内部规范分析记号，表示在外部上下文 Γ 下将模式 T ⊣ Ψ、守卫与消费 Ψ 交付 U 的主体作为一个原子整体保存 | [模式与 quoted arm](patterns-and-arms.md) |
| **开放代码 vs 闭代码** | Ψ 非空时称为开放代码（需要接入点供应端口）；Ψ 为空（`< \|- T >`）称为闭代码，但空上下文不保证纯计算或无效应 | [代码引用与阶段](quotation-and-stages.md) |
| **有序上下文（Telescope Ψ）** | 按依赖次序排列的 runtime-only 绑定列表，后项类型可依赖前项运行时身份；不是无序错误行或效应行 | [上下文与替换](contexts-and-substitution.md)、[运行时依赖类型](../type/runtime-dependent-type.md) |
| **固定外部依赖（Φ）** | quote 主体直接引用外层已解析 runtime 绑定时所固定的声明身份；不可借重标注或显式替换被伪装成自由端口 | [上下文与替换](contexts-and-substitution.md) |
| **同时替换（Simultaneous Substitution σ）** | `~[p_1 = y_1, ..., p_k = y_k]<q>` 中原子生效的端口映射，互不按书写顺序覆盖，右侧仅允许已解析标识符 | [上下文与替换](contexts-and-substitution.md) |
| **单洞约束（Single-Hole Constraint）** | 每份 quote 或 `quote fn` 的 runtime 主体至多包含 1 个代码接入点（含 `quote fn` 隐式接入与 `use` 规则聚合；互斥分支求和计数） | [代码引用与阶段](quotation-and-stages.md)、[组装有限程序](program-construction.md) |
| **单洞链（Single-Hole Chain）** | 在 `comptime` 循环中逐层用新 quote 包裹前一层完整代码值以组装任意有限程序（如状态机、验证链）的构造模式 | [组装有限程序](program-construction.md) |
| **Rank-1 上下文多态** | 仅允许在生成器或模板最外层量化上下文变量 Ψ，按调用实例化；不提供高秩多态代码参数 | [代码引用与阶段](quotation-and-stages.md) |
| **DR-0019 封闭控制边界** | 普通 `'(...)` 与 `'<...>` 禁止未在内部闭合的 `return`/`break`/`continue`/`resume` 逃逸；未处理 `!E` 与 `#Eff` 体现在结果类型中 | [代码引用与阶段](quotation-and-stages.md)、[上下文与替换](contexts-and-substitution.md) |
| **参数化代码（`quote fn`）** | 必须确定性展开的 runtime 参数化代码模板；普通实参求值一次，`return` 仅完成本次逻辑应用，无 runtime 函数入口 | [Quote 函数与模板](quote-functions-and-templates.md)、[内联与引用函数](../functions/inline-and-quote.md) |
| **模板（`template fn` / `template quote fn`）** | 两层复用机制：简单模板复用签名并保留实例类别；高级模板经 `quote lambda` 在显式上下文接口下接入实例正文或聚合 `use` 规则集 | [Quote 函数与模板](quote-functions-and-templates.md)、[模板](../functions/templates.md) |
| **`Any` / `any` 代码见证** | `Any` 为静态类型通配描述、`any` 为任意 comptime 值通配描述；不擦除代码真实类别/上下文/`unsafe`/rank，直接接入 `~<any>` 一律拒绝 | [Any 与代码见证](any-and-code-evidence.md) |
| **模式代码证据（Pattern-Code Evidence）** | 模式生成器定义期为抽象模式参数保留的接口证据；交付输出绑定用于类型检查，但不是 wildcard，不贡献模式穷尽性 | [模式与 quoted arm](patterns-and-arms.md) |
| **`ComptimeSlots` 与 `self` 值引用** | comptime 生成器及方法使用的无指针局部/接收者槽位机制；直接更新原槽位并支持失败原子回滚，严禁 `*self`/`.ref`/`.*` | 本章、[编译时计算](../comptime/index.md) |
| **抽象值 Invocation（`AbstractValueUnresolved`）** | 定义期允许对未具现化值子句做透明搬运、记录组装与已知左侧布尔短路；遇具体值观测立即报 `AbstractValueUnresolved` | 本章、[范式与纯性](../comptime/purity-and-normal-form.md) |
| **静态类型信息预检** | 在不重排实参求值次序、不调用生产函数的前提下，提前读取后续实参中已静态确定的类型与布局证据以辅助前序回调与字面量检查 | 本章、[渐进依赖类型](../type/comptime-gradual-dependent-type.md) |
| **`Splice` 协议** | 普通数据值从 `comptime` 转换至 `runtime` 的默认 runtime phase trait 协议，与 CMTT 代码接入 `~<...>` 职责正交 | [跨阶段值传递](../comptime/quoting-and-splicing.md) |
| **构造预算（Construction Budget）** | 统一计量生成器递归、循环展开（`inline for` 单范围上限 `100,000`）、快照复制、`quote fn` 展开与契约证明的资源上限 | 本章 |

#### 跨主题关联规范导航

阅读完 CMTT 主题后，可按需继续查阅以下强关联规范文档，以把握其在 Flurry 完整语言架构中的协同定位：

- **编译期基础与范式头**：[编译时计算总览](../comptime/index.md)、[纯性与范式头](../comptime/purity-and-normal-form.md)、[跨阶段值传递（`Splice`）](../comptime/quoting-and-splicing.md)、[Trait 的编译期阶段](../comptime/the-comptime-phases-of-traits.md)
- **函数、参数与模板**：[参数与调用协议](../functions/parameters.md)、[内联与引用函数](../functions/inline-and-quote.md)、[模板](../functions/templates.md)、[闭包环境](../functions/closure-environments.md)
- **前端语法宏**：[模板宏](../macro/template-macro.md)、[构造宏](../macro/construction-macro.md)
- **类型、约束与一致性**：[类型身份](../type/type-identity.md)、[运行时依赖类型](../type/runtime-dependent-type.md)、[渐进依赖类型](../type/comptime-gradual-dependent-type.md)、[Trait 一致性](../traits/coherence.md)
- **资源管理与安全模型**：[绑定规则](../resource-management/bindings.md)、[Once、Clone 与 Copy](../resource-management/once-clone-copy.md)、[Drop 展开与清理计划](../resource-management/drop-elaboration.md)、[安全分级模型](../program-verification/safety.md)
- **模式与运算符**：[模式匹配](../control-flow/pattern-matching/index.md)、[运算符与后缀协议](../basics/operators.md)、[全局语法](../../../../docs/grammar/syntax)

---

### 库作者与编译器实现者自查清单

在编写依赖 CMTT 的内置包代码、用户生成器库或修改编译器相关 pass 时，可按以下清单逐项核对关键契约：

#### 库与生成器作者自查项

1. **阶段边界**：确认所有 `comptime` 数据、回调、`Type` 与代码值绝不作为 runtime 字段或 `< Ψ |- T >` 上下文成员泄漏至目标程序；普通数据跨阶段交付走 `Splice`，程序片段拼接走 `~<...>`。
2. **卫生与端口**：凡需在接入点重绑定的外部输入，必须在构造时用 `'[port = local](...)` 或显式 `< port: T |- R >` 暴露；不要试图用接入替换表覆写固定外部依赖。
3. **单洞与组合**：确保每份 quote 主体内显式 `~<...>`、`quote fn` 应用与 `use` 规则导入合计不超过 1 个；需要多层拼接时使用单洞链循环或带接口契约的组合协议。
4. **控制、错误、效应与安全**：
   - 在 `'(...)` 中禁止未闭合的 `return`/`break`/`continue`/`resume`（DR-0019），需要局部返回边界时改用 `quote fn`；
   - 未处理的 `!E` 错误行与 `#Eff` 效应行须在接入点继续传播或以 `expr! { ... }` / `expr# { ... }` 显式消除；
   - 含 `unsafe` 操作的代码自动携带 `unsafe < Ψ |- T >`，接入点必须位于 `unsafe` 上下文。
5. **comptime 无指针原则**：`comptime fn` 生成器与方法一律使用 `self` 值引用更新调用方状态，禁止使用 `*self`、`.ref` 或 `.*`；只有在 runtime 执行的 `quote fn` 方法才使用 `*self`。
6. **契约与逆变**：为 trait 生成器实现重写方法时，前置条件 `requires` 只能与公开接口等价或更弱，禁止私自加强；在 `ensures` 中比较修改前状态时显式使用 `'old`。
7. **资源所有权**：代码别名共享的是编译期结构而非运行时所有权；两次接入同一仿射 `Once` 对象须确保不触发非法二次移动。

#### 编译器实现者自查项

1. **定义期全检**：未调用生成器、未选中分支、被覆盖默认值及空 `inline for` 范围均须在定义期通过类型、阶段、单洞与控制边界检查，绝不靠“从未执行”跳过验证。
2. **预检零副作用**：类型信息预检绝不调用生产函数、不触发回调、不对无后缀数字字面量提前选择默认 `Integer`，且绝不向 `SemanticPool` 发布带未收敛推断变量的类型。
3. **不展开范式头与三层正交**：类型相等与 trait 兼容性比较始终保留 normal-form 头（含 `Tuple`）；绑定身份、程序契约与资源清理各自归位，绝不把程序谓词或值方程送入 PTC。
4. **预算与失败回滚**：统一扣减递归、展开、快照、复制与验证器预算；`ComptimeSlots` 更新失败回滚、`quote fn` 展开失败不回退 runtime 调用、`inline effect` 消除不满足条件时整体回退、程序验证器返回 `Unknown` 时保守拒绝。
5. **缓存键完备性与产物净空**：增量缓存键覆盖主体、完整接口、固定依赖、替换表、安全标记、实现选择证据、规则集顺序与快照边界；交付最终可执行 `IIR` 前确认不存在任何残留 `quote_templates`、`ComptimeSlots`、`pattern-code evidence` 或 `AbstractValue`。

#### 推荐的最小端到端回归覆盖集

在提交任何影响 CMTT 前端或物化链路的改动时，应确保同时覆盖以下九类端到端回归用例（不仅限于单元测试片段，还应涵盖真实多模块与 sysroot 公开接口路径）：

| 回归类别 | 正例验收点 | 拒绝例验收点 |
| --- | --- | --- |
| **卫生与替换** | 遮蔽隔离、`'[p = a]` 重定向、同时交换 `~[left = right, right = left]` | 覆写固定外部依赖、缺失上下文供应、替换右侧使用表达式 |
| **阶段与安全** | `unsafe < Ψ \|- T >` 在 `unsafe` 块内接入、普通错误/效应行透明传播 | `Type`/代码值流入 runtime、`unsafe` 代码注入 `safe` 函数、DR-0019 未闭合 `return`/`break` |
| **单洞与组装** | 单洞链循环、`while` / `inline for` / `tuple_enumerate` 累积代码 | 互斥分支各含一个 splice、同一变量重复 splice、`quote fn` 与 `~<...>` 同处一 quote |
| **回调与预检** | 拥有型可变闭包同 invocation 共享、跨 `const` 隔离、零副作用预检 | 有环境闭包传无捕获槽、循环捕获图、预检提前触发发散函数 |
| **值子句与开放记录** | `Flag<true>` / `Flag<false>` 互斥、开放记录固定字段互斥、抽象值透明搬运 | 观测抽象值触发 `AbstractValueUnresolved`、定宽数值索引越界截断 |
| **`quote fn` 与效应** | 实参一次求值、逻辑 `return` 边界、`inline effect` 封闭 handler 消除 | `quote fn` 逃逸为函数指针、普通 `fn` 实现 trait `quote` 方法、递归预算回退 |
| **程序契约与清理** | trait `requires` 逆变放宽、`'old` 快照、参考解释器失败注入清理顺序 | 实现私自加强 `requires`、契约观测 runtime 上下文、已转移载荷重复析构 |
| **模式代码与 Arm** | 多次 pattern splice 绑定新鲜化、默认与显式输出映射、模式生成器 | 重复输出目标名合并、抽象模式证据充当穷尽覆盖、失败分支读取成功绑定 |
| **`Any` 与代码见证** | 经 `Any` 暂存后恢复真实 `expr` 接口接入 | `~<any>` 直接接入、模式代码经 `Any` 接入表达式位置、目标类型反向改写主体 |
