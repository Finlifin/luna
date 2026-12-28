# 函数值与高阶接口

**语言：** [English](../../../../docs/functions/higher-order-functions.md) · 简体中文

## 概述

高阶函数把一部分计算委托给作为参数传入或作为结果返回的可调用值。在系统编程与形式化验证结合的语境下，一个高阶接口如果只声明参数类型和返回类型，远不足以保证内存与资源安全。接口还必须明确交代以下四个维度：

1. **环境承载**：回调是否可以携带捕获环境？高阶函数是否原样保留该环境，而不进行隐式堆装箱或类型擦除？
2. **调用次数与资源消耗**：高阶函数只调用回调一次，还是在循环中多次调用？每次正常返回或错误返回后，回调的捕获环境是否仍然完好？
3. **实参逃逸与可达性**：高阶函数传入的局部指针或借用视图，是被回调仅在调用期间观察、沿返回值路径传出，还是可能被保存到回调环境或外部存储？
4. **效果与视图多态**：当回调本身可能是纯计算、只读观察或带副作用修改时，高阶包装函数如何精确地将回调的真实内存效果与返回依赖转发给外层调用者？

一个回调可能没有任何外部捕获，也可能保存着自己的状态、拥有型资源或外部指针依赖。为了在零额外运行时代价的前提下同时接受两类回调，Flurry 通过**环境参数化（`%c fn(...) -> R`）**保留完整捕获环境，通过**依赖函数类型与范式 callable** 支撑编译时类型构造与高阶抽象，并通过 **`CallSpec` 与回调契约谓词**（`repeatable`、`nonescaping_args`、`returns_only` 以及 `'call_outcomes` / `'call_view`）表达高阶资源与效果约束。

关于 lambda 创建时的捕获计划，见[Lambda 与捕获](lambdas.md)；关于闭包环境的调用后状态、逆序清理与逃逸边界，见[闭包环境、调用与清理](closure-environments.md)；关于环境限定类型 `%c F` 的类型形成规则，见[闭包限定](../type/qualified-types/closure-type.md)。

## 语法

~~~text
fn_type -> pure? comptime? inline? (unsafe | spec | verified)? fn(parameter_type*) (-> expr)?
    | pure comptime fn<parameter_type*> (-> expr)?
closure_type -> %closure_context expr
closure_context -> expr | { environment_binding* }
environment_binding -> id : expr (= expr)?
type_bound_decl_clause -> id : expr
lambda_param -> lambda parameter
~~~

### 语法要点与分组规则

1. **环境类型参数**
   高阶函数在 `where` 子句中使用 `c: Type.vars.Closure` 声明环境参数 `c`，并在参数或返回类型中写作 `%c fn(...) -> R`。

2. **返回箭头 `->` 的右结合性**
   函数返回类型中的 `->` 向右结合：
   - `fn() -> fn() -> bool` 表示返回一个 `fn() -> bool` 函数值的无参函数，等价于 `fn() -> (fn() -> bool)`；
   - 若要表示接收函数值作为参数的函数，应将参数类型写在参数列表中，例如 `fn(fn() -> bool) -> bool`；
   - `comptime fn` 类型使用完全相同的右结合分组规则；在需要明确边界时，可以用圆括号显式划定类型表达式范围。

3. **范式 Callable 类型（`pure comptime fn<...> -> Type`）**
   `pure comptime fn<parameter_type*> (-> expr)?` 描述**范式（normal-form）callable** 类型。其尖括号 `<...>` 输入属于该函数值类型的固有语法与语义组成，**不能改写成圆括号形式的普通 `comptime fn(...)` 类型**。

   内置包集中绑定层中的 `Tuple` 声明即使用这一标准形式：

   ```flurry
   pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;
   ```

   #### 范式 Callable 的静态与动态规则

   - **顺序作用域与嵌套**：命名输入按声明顺序依次进入局部作用域，后续输入类型以及结果类型均可引用前面的绑定；嵌套的函数类型各自建立独立的参数作用域。
   - **完整编译器管线支持**：语法、HIR 以及 `SemanticPool`/FCU 类型表示均完整支持依赖参数替换、类型身份比较，以及将范式 callable 类型本身作为 `comptime Type` 值返回和传输。
   - **阶段限制**：范式 callable 类型纯粹属于编译时类型构造层，**不能**作为 runtime 参数类型，也**不能**作为 CMTT `quote` 上下文中的 runtime 绑定类型。
   - **源码范式头的别名与调用限制**：当前实现支持取得源码范式头的 callable 值，经 `comptime fn` 返回并保存到常量，再通过常量别名应用。别名完整保留原始头身份、形成约束以及变参收集位置；**普通圆括号调用 `Head(...)` 不能执行范式头的函数体**。
   - **动态 Callee 的求值协议**：局部值、函数参数以及任意编译时表达式都可以作为范式应用 `callee<args...>` 的 callee。求值严格按以下四步执行：
     1. 先对 `callee` 求值一次，取得确定的范式 callable 头；
     2. 随后按源码顺序依次求值所有尖括号实参；
     3. 依据所选范式头的签名核验实参域与形成约束；
     4. 构造并返回一个保留该范式头身份的 normal-form 类型（绝不展开该范式头的函数体）。

   ```flurry
   pure comptime fn Identity<T> -> Type { T }
   pure comptime fn Alternate<T> -> Type { T }

   comptime fn select(flag: bool) -> pure comptime fn<Type> -> Type {
       if flag { Identity } else { Alternate }
   }

   comptime fn Make(flag: bool, input: Type) -> Type {
       const factory = select(flag);
       factory<input>
   }
   ```

   上例的语义要点：
   - 局部 `const factory` 在所属 comptime invocation 执行期间初始化，不会为了提前识别头而在 elaboration 阶段强行执行；
   - 虽然 `Identity` 与 `Alternate` 的函数体文本均为 `{ T }`，`Make(true, u32)` 产生保留 `Identity` 头的 `Identity<u32>`，而 `Make(false, u32)` 产生保留 `Alternate` 头的 `Alternate<u32>`，两者在类型身份上严格不等。

   **非法用法示例（拒绝例）**：

   ```flurry
   -- 拒绝：不能用普通圆括号调用范式头的函数体。
   comptime fn invalid_paren_call() -> Type {
       Identity(u32)
   }

   -- 拒绝：范式 callable 类型不能作为 runtime 函数的普通参数类型。
   fn invalid_runtime_nf(f: pure comptime fn<Type> -> Type) {}
   ```

   **当前实现边界**：动态范式 callee 路径目前支持位置实参、依赖输入、尾部逐项收集以及单次完整集合展开；动态 callee 的具名实参入口与混合展开仍待接通。内置包的 `Tuple` 与 `meta.List` 已直接使用 builtin 常量绑定，其别名和动态调用均保留各自的声明身份，无需伪造源码函数体。

## 正式定义

### 普通函数值

1. **无环境接口与显式边界**
   普通函数类型 `fn(P1, ..., Pn) -> R` 仅接收与该接口相容且**无需非空环境**的函数值：
   - 顶层普通具名函数可直接传入；
   - 无捕获的 lambda 通过空环境消去（`%{} fn(...) -> R` ≡ `fn(...) -> R`）直接接入；
   - **带非空捕获的 lambda 不能无条件隐式封装到普通 `fn` 目标**，编译器绝不会暗中在堆上分配闭包盒子或生成 trampoline 来隐藏捕获环境。

2. **机器表示与 ABI 独立性**
   普通函数值的底层机器表示由其合法 ABI、调用约定与具体实现决定。不能从“某个函数值没有捕获环境”直接推出所有函数种类（例如带特定效应或不同调用约定的函数）都具有同一种机器地址表示或可随意按裸函数指针互转。

3. **取得、选择与调用分离**
   取得函数值与调用该函数值是彼此独立的动作：
   - 可以在 runtime 条件表达式（如 `if reduce { halve } else { identity }`）中选择一个与目标类型相容的普通函数值，随后再通过该变量发起调用；
   - 选择条件是 runtime 布尔值，不会把普通函数变成 `comptime fn`；
   - **函数名称**、**函数值**与**调用结果**是三种截然不同的语言对象，绝不能因为共享同一段源码定义就混同看待。

### 依赖函数类型

在 Flurry 中，函数类型签名内部允许声明显式的编译时输入，供同一签名中的后续参数类型与返回类型引用。

1. **显式 `comptime Type` 输入**
   显式的 `comptime T: Type` 输入可以被后续参数类型和返回类型直接引用：

   ```flurry
   typealias IdentityCallback = fn(comptime T: Type, value: T) -> T;

   fn keep(comptime T: Type, value: T) -> T { value }

   fn example() -> bool {
       let callback: IdentityCallback = keep;
       callback(bool, true)
   }
   ```

   **作用域、遮蔽与 α-等价规则**：
   - 这些命名输入属于该函数签名的局部作用域，按参数声明顺序依次绑定；
   - 嵌套函数类型可以引用外层函数类型已绑定的输入，也可以通过声明同名参数遮蔽外层输入；
   - 函数签名之外不能引用这些参数名；
   - 形成完整类型后，参数名被抽象为对应层级的参数位置（de Bruijn 索引语义），因此**一致重命名不改变类型身份**——例如 `fn(comptime A: Type, x: A) -> A` 与 `fn(comptime B: Type, y: B) -> B` 是完全相同的函数类型；
   - `comptime fn` 类型遵循相同的绑定规则，并保留自身的编译时阶段属性。

2. **显式 `comptime` 值输入与 Normal-Form 参数**
   显式的编译时值输入同样可以直接作为 normal-form 构造器的参数，例如：

   ```flurry
   pure comptime fn Tagged<flag: bool> -> Type {
       if flag { u32 } else { u8 }
   }

   typealias TaggedTransformer = fn(comptime flag: bool, value: Tagged<flag>) -> Tagged<flag>;
   ```

   - `TaggedTransformer` 完整保留 `Tagged` 的 normal-form 头以及对 `flag` 的依赖，**不展开** `Tagged` 的函数体；
   - 编译时值参数的域本身可以依赖更早声明的 `comptime Type` 输入（例如 `fn(comptime T: Type, comptime expected: T, actual: T) -> bool`）；
   - 当嵌套函数类型引用外层声明的值参数时，该值参数及其域均按外层原绑定层级解释。

3. **当前编译器接入范围与拒绝边界**
   当前编译器已接入上述 `comptime Type` 依赖、显式 `comptime` 值向 normal-form 参数的传递、命名位置参数以及对应的普通函数值与 `comptime fn` 函数值调用。
   - **普通 runtime 输入绝不能充当静态 `Type` 或 `comptime` 值依据**；
   - 任意依赖值计算，以及函数类型上的可选参数、隐式参数等参数协议，均需独立接入，不由这里的命名语法隐式启用。

   ```flurry
   -- 拒绝：普通 runtime 参数 flag 不能传给要求 comptime bool 的依赖函数参数位置。
   fn invalid_runtime_to_comptime(
       cb: fn(comptime flag: bool, value: Tagged<flag>) -> Tagged<flag>,
       runtime_flag: bool,
       v: Tagged<true>,
   ) -> Tagged<true> {
       cb(runtime_flag, v)
   }
   ```

### 环境参数化

环境参数化的目标是让高阶函数签名能够同时接受无捕获和带捕获的回调，同时保持零类型擦除开销和零隐式堆分配。

1. **保留环境的泛型签名**
   `%c fn(P1, ..., Pn) -> R where c: Type.vars.Closure` 完整保留回调环境 `c`：
   - `c` 既可以实例化为空环境 `{}`（对应顶层普通函数或无捕获 lambda），也可以实例化为包含任意捕获与可达依赖的非空环境；
   - 无论在传参、原样返回还是装入复合结构体/闭包时，都必须完整交付对应的真实环境及其资源责任。

2. **结构化环境等价与非名义身份**
   函数体源码文本不参与名义类型身份，环境中保存的普通运行时数值也不单独制造新的名义闭包类型。但类型等价仍须严格满足：
   - 主体签名与修饰相容；
   - 环境上下文结构、依赖有效次序与绑定关系等价；
   - 真正参与类型形成的依赖（例如运行时依赖类型句柄）保持对应。

3. **嵌入层类型的主体资格限制**
   闭包类型（`%c F`）、CMTT 代码类型（`< ctx |- E >`）与 reachability 相关类型属于语言的嵌入层类型，**不能通过用户 `impl` 创建任意语言操作**；通配泛型实现也不能绕过这一主体资格限制。语言内建规则直接提供闭包调用、移动与逆序清理能力，无需也不允许为每个 lambda 编写 `impl`。

   ```flurry
   trait CustomAction {
       fn run(*self);
   }

   -- 拒绝：闭包类型属于嵌入层类型，不能作为用户 impl 的主体。
   impl CustomAction for %{offset: u32} fn(u32) -> u32 {
       fn run(*self) {}
   }
   ```

### 契约保持与高阶验证（HO-DOSL）

在高阶接口中，回调替换必须满足严格的**子契约关系**：
- 不得加强调用者无法满足的入口前提；
- 不得弱化接口承诺的结果保证；
- 不得扩大接口允许的内存效果、代数效应或环境/参数逃逸需求。

一个回调只读取 `Copy` 捕获，另一个回调在调用时会按值消耗非 `Copy` 捕获，绝不能仅因为两者参数与返回类型相同，就当作可重复调用的同一种行为互相替换。

高阶函数是否保存回调、调用几次、在哪条控制流路径上调用以及怎样交付结果依赖，都直接影响资源检查。主体可见时按现有推导检查；跨公开接口边界时严格依据已交付契约检查，绝不能凭空假设回调不逃逸或可无限次调用。

#### 1. `requires repeatable(f)`：可重复调用契约

公开接口用 `requires repeatable(f)` 要求调用方证明：传入的回调值 `f` 在**每一次正常返回和每一次错误返回**后，都完整保留了下一次调用所需的全部捕获责任。

```flurry
pub fn twice(f: %c fn() -> u32) -> u32
where c: Type.vars.Closure, requires repeatable(f)
{
    f() + f()
}
```

**详细规范**：
- **逐值与全出口约束**：`repeatable(f)` 约束的是具体的回调值 `f`。传入闭包时，**所有出口路径**（包括正常返回与错误返回）都必须保留捕获责任——即便仅有一条错误返回路径在退出前移出了捕获，也违反 `repeatable(f)`。
- **不透明转发与义务保真**：当函数接收不透明回调 `f` 并转发给需要 `repeatable` 的接口时，该函数自身也必须具备并交付 `repeatable(f)` 证明。将带有前提约束的函数转换为无法表达该前提的函数值会丢失调用义务，因此被禁止。
- **与 `Copy`/`Clone`/纯度的正交性**：`repeatable(f)` **不授予** `Copy` 或 `Clone`（移动 `f` 仍会转移所有权责任），**不保证**回调或其实参不逃逸，也**不保证**纯度。调用者不能从 `Once` 或仅从相同函数签名推导 `repeatable(f)`。

#### 2. `requires nonescaping_args(f)`：实参不逃逸契约

`requires nonescaping_args(f)` 独立约束每次调用的实参依赖：**正常返回值、错误返回值、回调捕获环境以及任何外部存储，都不得保留本次实参携带的可达依赖**。回调在调用期间可以读取实参，具体读写仍受内存契约约束。

```flurry
pub fn inspect(f: %c fn(*u32) -> u32) -> u32
where c: Type.vars.Closure, requires nonescaping_args(f)
{
    var x = 42u32;
    f(x.ref)
}
```

**详细规范**：
- 上例中 `inspect` 允许回调临时观察局部变量 `x` 的指针，而调用者绝不能传入把指针存入外部槽位或从返回值泄露指针的闭包；
- `nonescaping_args(f)` **不限制**回调值 `f` 自身能否被保存，也**不授予**额外调用次数；
- 若高阶函数要在循环中反复将局部地址交给同一个回调，必须**分别声明并同时验证两项前提**：`requires repeatable(f)` 与 `requires nonescaping_args(f)`。

```flurry
pub fn inspect_three_times(f: %c fn(*u32) -> u32) -> u32
where
    c: Type.vars.Closure,
    requires repeatable(f),
    requires nonescaping_args(f),
{
    var total: u32 = 0;
    var step: u32 = 0;
    while step < 3 {
        var local = step + 1;
        total += f(local.ref);
        step += 1;
    }
    total
}
```

#### 3. `requires returns_only(f)`：仅沿结果路径传出契约

`requires returns_only(f)` 允许本次实参携带的依赖**沿声明的结果路径传出**（正常出口与错误出口各自遵守对应的可达性上界），但仍然严格禁止回调将这些依赖保存到捕获环境或外部存储中。

```flurry
pub fn relay(p: *i32, f: %c fn(*i32) -> *i32) -> &p &f *i32
where
    c: Type.vars.Closure,
    requires returns_only(f),
{
    f(p)
}
```

**详细规范与蕴含矩阵**：
- 调用者仍须按返回类型中的可达视图标注（如 `&p &f *i32`）检查接收结果时的借用来源与存活期；包装函数也必须准确声明其结果依赖；
- **蕴含关系**：`nonescaping_args(f)` 蕴含 `returns_only(f)`，但**反向不成立**；两者都**不承诺** `repeatable(f)`；
- 例如，直接返回传入指针的闭包（`|ptr: *i32| ptr`）满足 `returns_only(f)` 可用于 `relay`，但不满足 `nonescaping_args(f)`；把指针写进捕获槽位的闭包则两者均不满足；
- 具名函数作为回调传入时，按其接口契约检查，包括它声明的所有 `connect` 来源关系。

| 回调契约谓词 | 允许读取实参 | 允许经结果/错误路径传出实参依赖 | 允许存入捕获环境或外部存储 | 允许反复调用 |
|---|---|---|---|---|
| 无约束 | 受内存契约约束 | 受签名约束 | 可能发生（保守假设） | 仅保底一次 |
| `repeatable(f)` | 受内存契约约束 | 受签名约束 | 可能发生（未约束） | 是（所有正常/错误出口保责任） |
| `returns_only(f)` | 受内存契约约束 | 是（遵守正常/错误可达上界） | **禁止** | 否（需另声明 `repeatable`） |
| `nonescaping_args(f)` | 受内存契约约束 | **禁止** | **禁止** | 否（需另声明 `repeatable`） |
| `repeatable(f)` + `nonescaping_args(f)` | 受内存契约约束 | **禁止** | **禁止** | 是 |

#### 4. HO-DOSL 统一模型：`CallSpec` 与多态转发

在 HO-DOSL 验证模型中，`repeatable`、`returns_only`、`nonescaping_args`（位于 `verification` 内置包，默认 prelude 自动导出）以及带 `refines { ... }` 的精化回调字段均统一归约到可调用实体的验证摘要：

`CallSpec { mode, nonescaping_args, returns_only, req, outcomes, ret_view }`

回调替换检验统一归约为**子契约判定** `actual_spec ⊑ required_spec`，对运行时 ABI 与 PTC 零影响。各字段的子契约方向如下：

| `CallSpec` 字段 | 含义 | 子契约方向（`actual ⊑ required`） |
|---|---|---|
| `mode` | 可重复性（如一次性 vs 可重复） | 实际能力须不弱于要求（`repeatable` 满足一次性，反之不成立） |
| `nonescaping_args` | 实参完全不逃逸标志 | 若接口要求为真，实际必须为真 |
| `returns_only` | 实参仅沿结果路径传出标志 | 若接口要求为真，实际必须满足 `returns_only` 或更强的 `nonescaping_args` |
| `req` | 入口前置条件 | **逆变**：接口可提供的入口事实须蕴含实际回调的前置条件 |
| `outcomes` | 内存效果、代数效应与后置保证 | **协变**：实际回调的效果不得超出接口允许集合，后置保证须蕴含接口承诺 |
| `ret_view` | 返回结果的可达依赖视图上界 | **协变**：实际返回依赖集合须是接口声明视图的子集 |

高阶函数可在签名中通过后缀 take-view **`f(a1, ...)'call_outcomes`** 与 **`f(a1, ...)'call_view`** 多态转发回调的实际效果与返回可达性：

```flurry
pub fn apply(f: %c fn(T) -> U, value: T) -> &f(value)'call_view U
where T, U, c: Type.vars.Closure,
    outcomes f(value)'call_outcomes
{
    f(value)
}
```

**规格上下文与调用点实例化规则**：
- 内部调用 `f(value)` 接受完全正常的调用类型检查，但在规格上下文中**不执行运行时调用**、**不消耗仿射实参**；
- 在每个具体调用点，验证器按实参闭包的真实 `CallSpec` 进行实例化：
  1. **纯闭包**：`apply(|x: u32| x + 1, 7)` 实例化后保持纯度与空返回视图；
  2. **借用/读写闭包**：`apply(|p: *u32| p, x.ref)` 精确传递返回视图 `&x` 以及对应读写内存效果；
  3. **不透明回调参数**：当实参本身也是外层传入的不透明回调时，保守回退到该不透明回调的声明上界，以保证验证健全性。

#### 5. 接口设计矩阵与验证分层边界

设计高阶接口时，必须按回调在函数体内的实际使用方式分别交代所需保持的关系：

| 高阶函数对回调的行为 | 需要保留的关系 |
|---|---|
| 立即调用一次 | 该次调用的入口前提、结果类型和出口状态 |
| 在循环中调用 | 每轮循环入口重新成立的依据（通常含 `repeatable(f)`） |
| 原样返回回调 | 完整环境及尚未消耗的资源责任随返回值转移 |
| 组合后返回新回调 | 新环境持有各个子回调及各自的可达依赖与状态变换 |
| 保存到外层容器 | 环境和全部可达依赖满足目标容器的生存期与契约 |

相同的参数和结果类型不回答“会调用几次”。绝不能把具有一次性责任交付的回调塞进依赖重复交付的接口，再期待优化内联消除冲突。

**验证与类型系统分层**：内存效果、访问条件与程序状态统一交给程序验证层负责；PTC（见[命题类型约束](../type/propositional-constraints/index.md)）只检查类型命题，绝不能承担整个高阶程序的行为证明。

## 常见示例

### 无环境目标

~~~flurry
fn apply_plain(action: fn(u32) -> u32, value: u32) -> u32 {
    action(value)
}

fn increment(value: u32) -> u32 {
    value + 1
}

test {
    println("{}", apply_plain(increment, 7));
    println("{}", apply_plain(|value: u32| value + 2, 7));
}
~~~

输出 `8`、`9`。两个可调用值都不需要外部局部环境；无捕获 lambda 经空环境消去接入 `fn(u32) -> u32`。

### 在运行时选择一个函数值

~~~flurry
fn identity(value: u32) -> u32 {
    value
}

fn halve(value: u32) -> u32 {
    value / 2
}

fn transform(value: u32, reduce: bool) -> u32 {
    let action: fn(u32) -> u32 = if reduce {
        halve
    } else {
        identity
    }
    action(value)
}

test {
    println("{} {}", transform(20, false), transform(20, true));
}
~~~

输出 `20 10`。`reduce` 是普通参数，选择发生在 runtime。两个目标具有相容的无环境接口；实现可以通过间接调用，或在有静态证明时化为直接控制流。

以下为对应的拒绝例：

~~~flurry
-- 拒绝：apply_plain 的目标不足以交付捕获 offset。
fn invalid_plain_target(offset: u32) -> u32 {
    let action = |value: u32| value + offset;
    apply_plain(action, 7)
}
~~~

### 接收带环境回调

~~~flurry
fn apply(action: %c fn(u32) -> u32, value: u32) -> u32
where c: Type.vars.Closure
{
    action(value)
}

test {
    let offset: u32 = 10;
    let first = apply(|value: u32| value + offset, 5);
    let second = apply(|value: u32| value, 5);
    println("{} {}", first, second);
}
~~~

输出 `15 5`。无需将捕获统一转换为 `Any` 或某种公共堆环境结构，即可在同一个泛型高阶函数下同时接受有捕获和无捕获回调。

### 传递时保留完整类型

~~~flurry
fn relay(action: %c fn(u32) -> u32) -> %c fn(u32) -> u32
where c: Type.vars.Closure
{
    action
}

test {
    let offset: u32 = 3;
    let action = relay(|value: u32| value + offset);
    println("{}", action(4));
}
~~~

输出 `7`。`relay` 交出完整值及其捕获责任，没有把捕获环境擦除为普通 `fn`。

### 返回自行拥有的环境

~~~flurry
fn make_offset(offset: u32) -> %{offset: u32 = offset} fn(u32) -> u32 {
    |value: u32| value + offset
}

test {
    let action = make_offset(10);
    println("{}", action(5));
}
~~~

输出 `15`。结果环境保存合法的 `u32` 数值副本，不依赖 `make_offset` 的局部槽位继续存活。类型里的环境绑定描述与 lambda 的捕获一一对应，不要求额外执行一次捕获。

### 组合两个回调，返回完整环境

~~~flurry
fn compose(
    first: %a fn(u32) -> u32,
    second: %b fn(u32) -> u32,
) -> %{
    first: %a fn(u32) -> u32 = first,
    second: %b fn(u32) -> u32 = second,
} fn(u32) -> u32
where a: Type.vars.Closure,
    b: Type.vars.Closure
{
    |value: u32| {
        let middle = first(value);
        second(middle)
    }
}

test {
    let limit: u32 = 10;
    let clamp = |value: u32| {
        if value > limit {
            limit
        } else {
            value
        }
    }
    let halve = |value: u32| value / 2;
    let action = compose(clamp, halve);
    println("{} {}", action(8), action(28));
}
~~~

输出 `4 5`。新环境按主体首次引用次序取得 `first`、`second`，每个字段都是完整的可调用值；`first` 内部又保留 `limit`。两个原参数的局部槽位在 `compose` 返回后结束，但责任已经交入新环境。

本例两个回调都可在当前状态下再次调用，因而 `action` 可以调用两次。`compose` 的语法本身不使任意输入都获得此性质；若某个输入调用后消耗了捕获，新回调必须如实保留这一状态变化。

### 同一环境类型可以装有不同值

接续 `make_offset`：

~~~flurry
test {
    let first = make_offset(10);
    let second = make_offset(20);
    println("{} {}", first(1), second(1));
}
~~~

输出 `11 21`。两个环境中的普通数值不同，不单独制造两个名义闭包类型；调用时仍须使用各自的实际环境，不能因为类型比较成功就共用 `first` 的捕获值。

### 转交闭包不提前执行它

接续 `relay`：

~~~flurry
test {
    let label: u32 = 7;
    let action = relay(|value: u32| {
        println("callback {}", label);
        value
    });
    println("relayed");
    println("result {}", action(3));
}
~~~

输出 `relayed`、`callback 7`、`result 3`。`relay` 传递环境及责任，没有为了确定返回类型提前执行回调主体。

### 回调契约违例拒绝例

1. **错误返回路径破坏 `repeatable(f)`（拒绝例）**：

~~~flurry
struct Token {
    id: u32,
}

enum StepErr {
    Failed,
}

fn consume_token(token: Token) -> u32 {
    token.id
}

pub fn call_twice_err(f: %c fn() -> !StepErr u32) -> !StepErr u32
where c: Type.vars.Closure, requires repeatable(f)
{
    let a = f()!;
    let b = f()!;
    a + b
}

-- 拒绝：虽然正常路径不消费 token，但错误返回路径消费了 token，仍不满足 repeatable(f)。
fn invalid_error_path_repeatable(fail: bool) -> !StepErr u32 {
    let token = Token { id: 1 }
    call_twice_err(|| -> !StepErr u32 {
        if fail {
            let _ = consume_token(token);
            error StepErr.Failed
        }
        0
    })
}
~~~

2. **`nonescaping_args(f)` 与 `returns_only(f)` 边界对比**：

~~~flurry
-- 拒绝：将实参指针写入外层捕获槽位，同时违反 nonescaping_args 与 returns_only。
fn invalid_store_arg() -> u32 {
    var fallback: u32 = 0;
    var slot: *u32 = fallback.ref;
    let slot_ptr = slot.ref;
    inspect(|arg: *u32| {
        slot_ptr.* = arg;
        arg.*
    })
}

-- 合法：直接返回传入指针满足 returns_only(f)，可用于 relay。
fn valid_returns_only(x: *i32) -> &x *i32 {
    relay(x, |ptr: *i32| ptr)
}
~~~

### 多态转发 `'call_outcomes` 与 `'call_view` 的三类调用点实例化

复用前文声明的 `apply` 高阶接口：

~~~flurry
pub fn apply(f: %c fn(T) -> U, value: T) -> &f(value)'call_view U
where T, U, c: Type.vars.Closure,
    outcomes f(value)'call_outcomes
{
    f(value)
}
~~~

下面分别考察三种不同实参闭包传入 `apply` 时，`f(value)'call_outcomes` 与 `f(value)'call_view` 在调用点的实例化结果：

1. **传入纯数值闭包**：

~~~flurry
pure fn pure_caller(n: u32) -> u32 {
    apply(|x: u32| x + 1, n)
}
~~~

   - 实参闭包 `|x: u32| x + 1` 的 `CallSpec` 为纯计算、无外部内存读写、返回视图为空；
   - `apply` 在此调用点实例化为纯调用且返回空视图，因此可以合法出现在 `pure fn` 内部。

2. **传入读写与借用转发闭包**：

~~~flurry
fn borrow_and_bump(target: *u32) -> &target *u32 {
    apply(|p: *u32| {
        p.* += 1;
        p
    }, target)
}
~~~

   - 实参闭包的 `CallSpec` 包含对参数 `p` 所指对象的写入效果，以及返回依赖视图 `&p`；
   - 在调用点将 `p` 替换为 `target` 后，`apply` 精确传递“写入 `target`”的内存效果与 `&target` 的返回可达视图，外层 `borrow_and_bump` 的返回依赖标注 `&target *u32` 顺利通过验证。

3. **传入不透明高阶回调参数**：

~~~flurry
pub fn forward_opaque(
    cb: %c fn(*u32) -> *u32,
    p: *u32,
) -> &cb(p)'call_view *u32
where
    c: Type.vars.Closure,
    outcomes cb(p)'call_outcomes,
{
    apply(cb, p)
}
~~~

   - 当实参 `cb` 本身是外部传入的不透明回调时，`apply(cb, p)` 将 `f` 实例化为 `cb`，精确保持 `cb(p)'call_outcomes` 与 `cb(p)'call_view`；
   - 若不透明回调未声明更细粒度的规格，验证器在具体调用点保守回退到该回调签名允许的上界，确保绝不漏检任何副作用或指针逃逸。

### 动态范式 Callable 与 `Tuple` / `meta.List` 别名应用

范式 callable 既可以指向用户定义的 `pure comptime fn<...> -> Type`，也可以通过常量别名引用内置集中绑定层中的 `Tuple` 或 `meta.List`：

~~~flurry
comptime fn make_pair_type(comptime A: Type, comptime B: Type) -> Type {
    const tup: pure comptime fn<...Es: meta.List<Type>> -> Type = Tuple;
    tup<A, B>
}

comptime fn make_spread_tuple(comptime items: meta.List<Type>) -> Type {
    const tup: pure comptime fn<...Es: meta.List<Type>> -> Type = Tuple;
    tup<...items>
}
~~~

**行为说明**：
- `tup` 作为常量别名完整保留 `Tuple` 的原始声明身份与变参收集位置，不需伪造任何源码函数体；
- `tup<A, B>` 走尾部逐项收集路径，构造与 `Tuple<A, B>` 完全等价的类型身份；
- `tup<...items>` 走单次完整集合展开路径，保留 `items` 中所有元素的声明顺序；
- 注意动态范式 callee 当前尚未接通具名实参入口与“位置元素 + 展开”混合展开，需要这些形式时应直接对静态范式头应用。

### 嵌套依赖函数类型中的外层绑定与遮蔽

~~~flurry
typealias OuterInner = fn(
    comptime T: Type,
    outer_val: T,
    step: fn(x: T) -> T,
) -> T;

typealias ShadowedInner = fn(
    comptime T: Type,
    outer_val: T,
    inner: fn(comptime T: Type, y: T) -> T,
) -> T;
~~~

- 在 `OuterInner` 中，内层函数类型 `fn(x: T) -> T` 没有重新声明 `T`，因此其中的 `T` 引用外层的 `comptime T: Type`；
- 在 `ShadowedInner` 中，内层函数类型声明了自己的 `comptime T: Type`，遮蔽了外层同名参数，因此 `y: T` 与内层返回 `T` 均绑定到内层参数，而外层返回类型 `-> T` 仍绑定到外层参数；
- 形成类型后，两处 `T` 按各自层级抽象为不同的位置索引，对外层或内层参数各自做一致改名均不改变类型身份。

### 遗漏前置条件转换的拒绝例

将带有 `requires repeatable(f)` 的高阶函数直接赋给一个无法表达该前置条件的普通函数类型，会导致调用义务丢失，因此被编译器拒绝：

~~~flurry
-- 拒绝：普通函数类型 fn(fn() -> u32) -> u32 无法携带 requires repeatable(f) 的契约义务。
fn invalid_drop_contract() {
    let erased: fn(fn() -> u32) -> u32 = twice;
    let _ = erased;
}
~~~

### 带错误传播的高阶组合与未调用分支清理

当高阶组合 `compose_err` 将两个可能返回错误的可调用值串联时，组合后的状态变换与清理顺序必须同时刻画正常出口和错误出口：

~~~flurry
enum PipelineErr {
    StageOneFailed,
    StageTwoFailed,
}

fn compose_err(
    first: %a fn(u32) -> !PipelineErr u32,
    second: %b fn(u32) -> !PipelineErr u32,
) -> %{
    first: %a fn(u32) -> !PipelineErr u32 = first,
    second: %b fn(u32) -> !PipelineErr u32 = second,
} fn(u32) -> !PipelineErr u32
where a: Type.vars.Closure,
    b: Type.vars.Closure
{
    |value: u32| -> !PipelineErr u32 {
        let middle = first(value)!;
        second(middle)
    }
}
~~~

**控制流与资源状态分析**：
1. 构造组合闭包时，新环境按首次引用词法次序依次取得 `first` 与 `second`；
2. 调用该组合闭包时：
   - 若 `first(value)` 返回 `error PipelineErr.StageOneFailed`，`!` 立即向上传播错误，`second` 完全不会被执行，其环境字段保持原样持有状态，等待组合闭包退出时按逆序清理；
   - 若 `first(value)` 成功返回 `middle`，随后调用 `second(middle)`；若 `first` 与 `second` 之一在调用后移出了自身非 `Copy` 捕获，则组合闭包在该出口之后即不可再次调用，剩余未移出的另一子环境字段仍在组合闭包退出时负责清理。

## 与 Rust / Zig / C / C++ 的关键差异

| 维度 | Flurry | Rust | C++ | Zig / C |
|---|---|---|---|---|
| 闭包类型身份 | 结构化环境限定 `%c F`，不按 lambda 创建点生成独立名义类型 | 每个闭包表达式生成唯一匿名名义类型，配合 `Fn`/`FnMut`/`FnOnce` trait 使用 | 每个 lambda 表达式生成唯一匿名类类型；跨类型统一常借助模板或 `std::function` 类型擦除 | C 使用函数指针加 `void*` 上下文指针；Zig 使用显式结构体加 comptime 泛型 |
| 重复调用与逃逸约束 | 由 `CallSpec` 与 `repeatable` / `nonescaping_args` / `returns_only` 正交表达，对 ABI 零影响 | 重复调用由 `Fn`/`FnMut` vs `FnOnce` 表示；实参不逃逸通过 HRTB（`for<'a>`）表达 | 需依赖模板概念与人工约定，无内建实参不逃逸证明 | 无法在接口签名中自动证明上下文指针或回调实参的有效期 |
| 效果与视图转发 | 通过 `'call_outcomes` 与 `'call_view` 在签名中精确多态转发 | 借用生命周期显式标注，不具备一般内存效果多态转发 | 仅限类型与 `noexcept` 传播 | 不提供静态效果或可达性转发 |

具体参考：
- Rust 以闭包类型及调用 trait 表达高阶约束；C++ 可用模板接收闭包类型，也可使用库中的类型擦除包装。Flurry 用环境限定和相应契约保留回调需求，不按 lambda 创建点产生独立名义类型。[Rust closures](https://doc.rust-lang.org/reference/types/closure.html)、[C++ lambda](https://eel.is/c++draft/expr.prim.lambda)
- C 的函数指针与上下文指针是实际替代；Zig 可以通过显式结构和 comptime 泛型组织回调。保存上下文表示仍不自动证明其指向对象有效。[C11 §6.7.6.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)、[Zig functions](https://ziglang.org/documentation/master/#Functions)

## 运行时实现设计引导

1. **调用表示与特化策略**
   一种标准实现是“代码入口 + 合法环境存储位置”，也可以在按具体环境 `c` 特化后直接将环境字段作为参数传递。对于被调用目标在编译期已知的实例，允许直接去虚化并消去间接调用；对于运行时动态来源（例如条件分支选择的普通函数值），按实际接口分派。

2. **跨函数交付与返回承载位置**
   跨函数交付不强制深拷贝整个环境。按值移动、只读共享与间接取得都必须严格对应真实资源契约，绝不能把一个指向短命栈环境的地址伪装成“已经拥有全部环境”。
   返回闭包时，承载返回值的存储位置必须在函数局部清理之后仍保持可用；而环境中的外部指针依赖独立核验，不能仅凭结果承载空间存在就判定所有内部指针有效。

3. **组合回调的顺序与未调用清理**
   回调组合可将两个环境作为字段保存，也可选择等价的直接传递表示。无论采用哪一种，都必须保存调用顺序及所有权：
   - `first` 的输出成功交付后才调用 `second`；
   - `first` 失败或提前返回时不开始 `second`；
   - 未被调用的环境字段在退出时仍承担各自的逆序清理责任。

## 编译器实现引导

1. **类型与修饰比较**：分别比较主体签名、修饰（`pure`/`comptime`/`inline`/`unsafe`/`spec`/`verified`）和环境上下文 `%c`，应用空环境消去及依赖有效的局部绑定改名（α-等价），同时保护外部对象 identity。
2. **契约与子契约检验**：保留回调的入口要求、效果、结果依赖和调用后状态，计算实际 `CallSpec` 并检查替换是否满足目标契约 `actual_spec ⊑ required_spec`。
3. **调用点环境实例化**：对每个实际调用独立实例化环境对应与 `'call_outcomes` / `'call_view`，绝不用“同类型”代替“同对象”。
4. **高阶主体控制流组合**：检查高阶主体中的保存、单次/循环调用以及结果传播，沿实际控制路径组合资源状态与清理计划。
5. **承载方案与降码**：根据逃逸分析结果和 ABI 要求选择环境承载方案，生成代码与环境交付指令。

### 关键约束与诊断矩阵

- **未知环境参数 `c` 的保守性**：泛型 `c: Type.vars.Closure` 未知时必须完整保留环境义务；仅凭 `c` 存在不能推导其满足 `Copy`、无外部依赖或可任意重排。
- **主体资格限制**：主体实际允许用户 `impl` 的资格在[实现解析](../traits/implementation-resolution.md)中严格检查，不能用通配泛型实现替代语言提供的调用语义。
- **组合接口的完整状态变换**：对组合接口，不只组合函数类型，还要组合调用状态变换——每个出口记录哪些环境字段仍持有值、结果依赖哪一份原环境以及是否需要外部对象继续存活。若无法从接口得到必须的高阶保持关系，应要求足够的程序契约或受检 `assumes`，绝不能把这种不足交给 PTC 猜测。

| 诊断场景 | 必须指明的关键信息 |
|---|---|
| 带捕获闭包传入普通 `fn` 目标 | 目标缺少环境参数 `%c` 以及闭包实际捕获的字段列表 |
| `repeatable(f)` 违例 | 导致捕获移出的具体路径（含错误返回路径）与被消耗字段 |
| `nonescaping_args(f)` / `returns_only(f)` 违例 | 实参依赖泄露的路径（返回值、捕获环境或外部槽位） |
| 嵌入层类型非法 `impl` | 目标主体属于闭包/CMTT/reachability 嵌入层类型，禁止用户实现 |
| 范式 callable 非法使用 | 圆括号调用范式头或将其用于 runtime 位置的具体违规点 |
