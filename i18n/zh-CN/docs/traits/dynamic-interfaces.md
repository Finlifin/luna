# 动态接口与环境

**语言：** [English](../../../../docs/traits/dynamic-interfaces.md) · 简体中文

## Intro

在大多数场景下，Flurry 通过静态分派在编译期确定具体类型与实现入口，消除间接调用开销。但在另一类核心工程场景中——例如保存多种异构设备的集合、可热插拔的插件系统，或依据运行时配置动态切换具体实现——调用方必须在不知道具体底层类型的情况下调用接口方法。**动态接口（`dyn Trait`）**正是为此设计：它隐藏底层具体主体类型，只向调用方暴露经过验证的可用接口。

擦除具体类型绝不意味着跳过资源与内存契约。即便具体类型不可见，调用方与运行时仍必须清楚四件事：参数如何按统一约定传入、结果（尤其是返回 `Self` 的结果）如何在合法存储中接收、谁负责保存并在作用域退出时清理被隐藏的对象，以及所选实现依赖的外部环境（例如特定 allocator 或共享上下文）如何随分派入口一同交付并在调用时保持有效。

## 语法

~~~text
trait_object_type -> dyn expr
dyn_cast -> expr.dyn(expr)
closure_type -> %closure_context expr
closure_context -> expr | { environment_binding* }
environment_binding -> id : expr (= expr)?
~~~

其中 `dyn expr` 与 `.dyn(expr)` 中的 `expr` 必须交付一个合法的**完整 trait 实例**（包括全部已确定的接口实参，例如 `dyn Encode<.json>`）。动态封装完全沿用底层对象、指针与闭包环境原有的资源及可达性规则：`.dyn(...)` 本身既不意味着值被偷偷移动或堆分配，也不意味着被指向的对象自动延长了生命周期。

## 正式定义

### 可封装条件

构造动态接口时，语言在封装边界将四项信息绑定为一个受检单元：**隐藏主体**、**已选定的实现证据**、**可调用分派入口**以及**实现所需的全部环境**。要使一个完整 trait 实例可安全用于动态接口，其动态可用的每个成员都必须满足以下可表示性边界：

| 成员类别 | 动态封装可用性 | 规范原因与边界 |
|---|---|---|
| 普通运行时方法（无未固定子句参数） | 可直接进入分派表 | 参数、接收者、返回类型与效果均具备统一可执行表示 |
| `comptime`-only 操作与编译期关联求值 | **不可**作为运行时分派入口 | 可在封装前于编译期确定关联值、代码或布局；调用方不能通过运行时 vtable 执行任意 comptime 查询 |
| 关联项（`assoc`） | 必须已固定、由依赖关系交付，或随隐藏主体保持封闭 | 未知关联项绝不能被偷偷替换成 `Any` 来掩盖运行时表示缺失 |
| 含未定子句/泛型参数的成员 | 仅在允许的使用边界兑现所需实例与调用约定后可用 | 不能仅凭登记一个普通函数地址就承诺支持未来任意类型实参；缺少可交付入口的操作在该动态接口上不可调用 |

关于关联项与方法签名的完整契约见[接口声明与契约](declarations.md)，接收者指针的自动转换路径见[接收者适配](../type/receiver-adaptation.md)。

### 表示与资源

Flurry 明确区分**借用动态视图**、**带环境限定的动态视图**与**拥有型动态容器**三种承载形式，三者的内存表示与清理责任泾渭分明：

1. **借用动态视图（`*dyn Trait`）**：
   - 对已有对象的指针调用 `.dyn(Trait)`（例如 `gauge.ref.dyn(Reading)`）得到借用视图 `*dyn Reading`。
   - **布局保证**：`*dyn Reading` 严格占两个 `usize`，分别携带底层对象数据指针与分派入口信息。
   - **所有权与资源属性**：`*dyn Reading` 可以 `Copy`；它不延长原对象的生命周期，也不会在视图自身离开作用域时执行底层目标的 `Drop`；持有借用视图不能按值消费（move out）被隐藏的具体主体。
   - **二级指针**：指向动态视图本身的指针 `**dyn Reading` 只是一个普通单宽指针，占一个 `usize`。
2. **携带额外环境的动态视图（`%c *dyn Trait`）**：
   - 当被封装的具体实现依赖额外运行时环境（例如外部上下文对象或具名 allocator）时，动态封装推导出带闭包环境限定的类型 `%c *dyn Trait`（参见[闭包环境、调用与清理](../functions/closure-environments.md)与[替换与依赖交付](../type/substitution-inference.md)）。
   - 只有当环境 `c` 为空时，才能消去 `%c` 限定而退化为双 `usize` 的 `*dyn Trait`。
   - 非空环境必须随值实际交付，不能为了凑足两个 `usize` 而丢弃环境或将其伪造为全局状态；完整限定值的最终大小取决于该环境的实际承载方式。
3. **拥有型动态对象（例如 `Box<dyn Reading, .allocator = a>`）**：
   - 若希望转移并拥有一个被隐藏具体类型的对象，必须借助具备独立存储与清理责任的拥有型容器。例如 `Box<dyn Reading, .allocator = a>` 负责持有底层对象存储，在容器离开作用域时通过分派表调用隐藏具体类型的 `Drop`，最后将内存归还给原分配器 `a`。
   - 任何满足相同存储、环境保持、移动语义与分派清理契约的用户或标准库容器均可承载 `dyn Trait`——编译器严格依据容器的契约检查，绝不靠硬编码识别 `Box` 这个名称来授予特权。
4. **跨边界环境有效性**：
   - 当动态视图或拥有型动态对象跨越函数返回、闭包捕获或数据结构存储等边界时，所有可调用方法依赖的环境必须持续保持有效（接受[可达性](../resource-management/reachability.md)与[清理展开](../resource-management/drop-elaboration.md)检查）。
   - 已经失效的原始环境绝不能在调用点靠“临时改选另一个碰巧同类型的依赖对象”来补齐。

下表汇总了动态接口四类常见承载形式在布局、所有权与清理责任上的精确契约对比：

| 承载形式 | 典型构造 | 布局大小保证 | 可否 `Copy` | 延长原对象生命 | 负责调用隐藏主体 `Drop` | 额外环境承载 |
|---|---|---|---|---|---|---|
| 借用视图 `*dyn Trait` | `x.ref.dyn(Trait)` | 严格 2 个 `usize` | 是 | 否 | 否 | 仅空环境 |
| 二级指针 `**dyn Trait` | `view.ref` | 1 个 `usize` | 是 | 否 | 否 | 随外层借用视图 |
| 带环境借用视图 `%c *dyn Trait` | 实现需环境时的 `.dyn(Trait)` | 取决于环境 `c` 的承载表示 | 取决于 `c` | 否 | 否 | 显式随值交付非空环境 `c` |
| 拥有型动态容器（如 `Box<dyn Trait, .allocator = a>`） | 分配器容器装箱 | 由容器自身布局与分派元数据决定 | 否（仿射 `Once`） | 是（转移所有权） | 是（退出时按分派表清理并归还给 `a`） | 随容器类型与环境关系保留 |

### Self 结果与参数

当接口方法的签名在返回值或形参位置出现 `Self` 时，动态接口必须严格守住类型隐藏与类型身份同一性两条红线：

#### 返回 `Self` 的方法（结果再封闭）

返回 `Self` 的方法在具体实现内部构造出与隐藏主体相同具体类型的值。通过动态接口调用此类方法时，运行时必须把该结果连同它所需的实现证据与环境**重新封闭**到相应的动态接口中，绝不能把隐藏的具体类型当作裸类型直接交给不知道其大小与身份的调用者。

围绕 `Self` 结果的依赖与存储，规范明确规定：
1. **依赖按契约更新，不盲目复制原环境**：结果的依赖关系必须遵循方法自身的契约。例如，如果 `clone` 在内部生成了新的依赖对象，结果必须交付新对象对应的依赖关系；如果复用原有 allocator，则保留原 allocator 的运行时身份。
2. **调用方显式承担结果存储**：因为隐藏类型的大小在编译期未知，调用方必须为结果提供合法存储，且仅允许两种显式路径：
   - **显式分配器所有权路径**：将结果交付给带有显式分配器参数的所有者容器（如 `Box<dyn Trait, .allocator = a>`）；
   - **调用方局部就地存储路径**：在调用方的局部作用域内，依据分派表提供的运行时大小与对齐信息分配就地存储槽来承载结果。这种就地槽只允许以借用形式访问结果；离开该局部作用域时，由承担存储责任的一方通过分派表调用隐藏类型的 `Drop` 完成清理。任何试图让指向局部结果槽的引用逃逸出作用域的行为，都必须被可达性检查拒绝。
3. **禁止隐式全局分配**：编译器与运行时绝不能为了方便处理 `Self` 返回值，在未经授权的情况下暗中调用全局分配器在堆上分配空间。

一次在调用方局部作用域就地接收 `Self` 返回值的完整生命周期按以下五步推进：

1. **查询布局**：调用点从接收者分派表读取隐藏具体类型的运行时 `size` 与 `align`。
2. **开辟局部就地槽**：在调用方当前作用域建立满足该尺寸与对齐要求的未初始化局部存储槽，并将槽位地址作为结果承载地址传入动态方法入口。
3. **构造与再封闭**：被调方法在槽位内构造新的具体主体值，随后将其与对应实现证据及方法契约规定的新依赖环境重新封闭为动态接口借用视图。
4. **可达性守卫**：该再封闭结果仅允许在承载槽位存活期间以借用形式使用；任何将其返回出当前作用域或写入更长生命周期存储的操作都会被可达性检查拒绝。
5. **退出路径分派清理**：无论当前作用域通过正常结束、提前 `return`、错误传播还是效应退出，存储责任方都必须调用分派表中的 `Drop` 入口析构该就地槽中的隐藏对象，再回收栈帧空间。

#### 接收 `Self` 参数的方法（同一身份要求）

当接口方法声明了额外类型为 `Self`（或 `*Self`）的形参时，动态调用必须静态或经由合法证据证明：传入实参与接收者确实属于**同一个隐藏具体类型**，并且满足两者共同所需的依赖关系。两个变量的类型表面上都写成 `*dyn Trait`，只能说明它们各自实现了同一个接口，绝不能证明它们背后的具体 `Self` 类型相同。在缺少同一性证据的情况下，此类调用必须被编译期直接拒绝，绝不能仅凭接口名称相同就执行未经检查的强制转换。

### 实现稳定性

动态接口在**封装构造时刻**即永久锁定所选定的 implementation 证据与入口表。之后动态值被传递到其他模块或作用域时，以下外部环境变化均**不会**触发运行时重新选择实现来源：
- 下游模块新增了普通 `use` 导入或同名方法声明；
- 下游作用域中出现了更具体的局部适配路径或 `newtype` 视角；
- 动态值经过多次跨函数、跨包转交（例如通过 `relay_reading`）进入不同模块作用域。

在优化层面，如果编译器通过数据流或过程间分析能够静态证明某次动态调用的具体入口唯一，则允许执行去虚化（devirtualization）消除间接调用：
- 去虚化后的行为必须与经由封装时刻分派表调用的结果完全等价；
- 语言规范保障动态接口的语义稳定性，不承诺每次 `dyn` 调用在机器码层面都必然带有间接跳转开销。

## 常见示例

### 借用动态视图处理异构对象

两个不同的本地设备类型实现同一 `Reading` 接口，通过 `*dyn Reading` 借用视图统一传给同一个函数，且视图仅在原对象存活期间使用：

~~~flurry
trait Reading {
    fn read(*self) -> u32;
}

struct Gauge {
    value: u32,
}

struct FixedReading {}

impl Reading for Gauge {
    fn read(*self) -> u32 {
        self.value.*
    }
}

impl Reading for FixedReading {
    fn read(*self) -> u32 {
        100
    }
}

fn show_dynamic(reading: *dyn Reading) {
    println("{}", reading.read());
}

test {
    let gauge = Gauge { value: 27 }
    let fixed = FixedReading {}
    show_dynamic(gauge.ref.dyn(Reading));
    show_dynamic(fixed.ref.dyn(Reading));
}
~~~

输出 `27` 与 `100`。`gauge.ref.dyn(Reading)` 沿接收者适配规则解析到主体 `Gauge` 的 `Reading` 实现，不需要开发者另行为指针类型手写 `impl Reading for *Gauge`。`show_dynamic` 返回后，外层的 `gauge` 与 `fixed` 依然由原作用域管理所有权并在作用域结束时清理。

### 拒绝：动态视图不能掩盖悬空逃逸

`.dyn(...)` 不会延长底层局部对象的生命周期，返回指向局部对象的 `*dyn Reading` 必须被可达性检查拒绝：

~~~flurry
-- 接续 Gauge、Reading 的声明；拒绝例。
fn dangling_reading() -> *dyn Reading {
    let local = Gauge { value: 5 }
    local.ref.dyn(Reading)
}
~~~

返回值携带的指针仍依赖函数栈帧中的 `local`，函数退出后 `local` 已被销毁。若需要让动态对象安全跨出函数边界，必须按照拥有型容器或合法外层环境的资源规则真实转移对象所有权。

### 返回 `Self` 的动态再封闭

下面通过一个不依赖外部资源的复制接口演示 `Self` 返回值在局部作用域中的就地存储与再封闭：

~~~flurry
trait Duplicate {
    fn duplicate(*self) -> Self;
    fn code(*self) -> u32;
}

struct CodeValue {
    value: u32,
}

impl Duplicate for CodeValue {
    fn duplicate(*self) -> Self {
        Self { value: self.value.* }
    }

    fn code(*self) -> u32 {
        self.value.*
    }
}

test {
    let original = CodeValue { value: 9 }
    let source = original.ref.dyn(Duplicate);
    let copied = source.duplicate();
    println("{} {}", source.code(), copied.code());
}
~~~

输出 `9 9`。`source` 是指向 `original` 的借用视图；`source.duplicate()` 依据分派表在当前局部作用域建立大小与对齐匹配的就地结果槽，构造出新的 `CodeValue` 并将其再封闭为受作用域约束的动态视图 `copied`。离开 `test` 块时，该结果槽自动通过分派表执行清理。这里定义的 `Duplicate` 仅用于演示 `Self` 返回语义，不替代标准库 `Clone` 的完整资源契约。

### 环境参数化的动态接口转交

当函数需要透明接收并原样转交可能携带任意环境的动态视图时，通过闭包环境参数 `c` 保留完整的环境限定：

~~~flurry
fn relay_reading(reading: %c *dyn Reading) -> %c *dyn Reading
where c: Type.vars.Closure
{
    reading
}
~~~

当调用方传入无环境的 `*dyn Reading` 时，`c` 为空，返回类型自然化简为 `*dyn Reading`；当传入依赖外部环境的 `%c *dyn Reading` 时，函数必须把该环境随结果完整交付出去，绝不能擅自将返回类型擦除为无环境限定的 `*dyn Reading`。

### 拒绝：混用两个不同动态对象的 `Self` 参数

两个 `*dyn SameKindCompare` 背后可能隐藏着完全不同的具体类型，直接把其中一个传给另一个的 `Self` 参数必须被拒绝：

~~~flurry
trait SameKindCompare {
    fn same_value(*self, other: *Self) -> bool;
}

-- 拒绝：a 与 b 虽然都实现了 SameKindCompare，但缺少证明两者底层具体 Self 类型相同的证据。
fn bad_compare(a: *dyn SameKindCompare, b: *dyn SameKindCompare) -> bool {
    a.same_value(b)
}
~~~

### 拒绝：`comptime`-only 成员不可经运行时动态接口调用

如果接口中同时声明了普通运行时方法与编译期专用成员，只有具备运行时可执行表示的成员进入动态分派表；试图在 `*dyn Trait` 上直接调用 `comptime fn` 成员或把未知关联项擦除成无类型值，均会被静态拒绝：

~~~flurry
trait Inspectable {
    fn runtime_tag(*self) -> u32;
    ^attrs.comptime_phase
    comptime fn static_name(self) -> str;
}

-- 合法：调用 runtime 分派入口。
fn read_runtime_tag(obj: *dyn Inspectable) -> u32 {
    obj.runtime_tag()
}

-- 拒绝：static_name 是 comptime-only 成员，不能通过运行时动态分派表调用。
fn bad_comptime_dispatch(obj: *dyn Inspectable) -> str {
    obj.static_name()
}
~~~

### 拒绝：返回 `Self` 的局部就地结果不可逃逸

当 `duplicate()` 返回的再封闭结果寄存在调用方局部就地存储槽中时，不能将其直接作为函数返回值带出当前作用域：

~~~flurry
-- 接续前文 Duplicate 声明；拒绝例。
fn escape_duplicate(source: *dyn Duplicate) -> *dyn Duplicate {
    -- 拒绝：copied 借用的是当前函数局部作用域的就地结果槽，函数退出时该槽必须按分派表清理。
    source.duplicate()
}
~~~

若调用方确实需要把新构造的动态对象带出函数边界，必须将其构造进拥有显式分配器与独立清理责任的所有者容器（例如 `Box<dyn Duplicate, .allocator = alloc>`），由容器将对象所有权连同分派表和分配器身份一并移交出去。

### 拥有型动态对象的容器契约

Flurry 不通过特判某个标准库容器名来支持拥有型动态对象；任何满足以下四项契约的泛型容器均可安全承载 `dyn Trait`：
1. **显式分配或存储归属**：通过运行时依赖参数（如 `quote .allocator: lift *A`）或固定容量就地缓冲明确标明底层存储来源；
2. **动态尺寸与对齐读取**：按动态接口分派表记录的 `size` 与 `align` 申请及回收底层存储；
3. **仿射移动与不复制裸体**：容器自身遵循 `Once` 移动语义，确保同一底层隐藏对象不会被重复析构；
4. **退出路径分派清理**：容器的 `Drop` 实现先经分派表调用隐藏具体主体的析构入口，再把内存归还给原存储所有者。

### 父接口分派证据随动态接口传递

当接口声明了父接口合取（例如 `trait Report :- Reading + Named`）时，封装得到的 `*dyn Report` 在分派描述中同时携带 `Report`、`Reading` 与 `Named` 的合法分派入口。调用方既可以直接调用 `Report` 的方法，也可以经由已携带的父接口证据调用父接口成员：

~~~flurry
trait Named {
    fn name(*self) -> str;
}

trait Report :- Reading + Named {
    fn summary(*self) -> u32 {
        self.as(Reading).read()
    }
}

struct ThermalGauge {
    temp: u32,
}

impl Reading for ThermalGauge {
    fn read(*self) -> u32 { self.temp.* }
}

impl Named for ThermalGauge {
    fn name(*self) -> str { "thermal" }
}

impl Report for ThermalGauge {}

fn inspect_report(item: *dyn Report) {
    println("{}: {}", item.as(Named).name(), item.summary());
}

test {
    let sensor = ThermalGauge { temp: 65 }
    inspect_report(sensor.ref.dyn(Report));
}
~~~

输出 `thermal: 65`。`inspect_report` 调用 `item.as(Named).name()` 时，直接使用封装时刻已经验证并固定在分派表中的 `Named` 入口，不需要在运行时重新搜索实现世界，也不会因调用点作用域中出现其他同名 trait 而改变目标入口。

### 关联项在动态接口中的可表示性边界

若接口包含关联类型（如 `assoc Element: Type;`），动态封装时调用点必须能够确定所有公开方法签名所涉及的关联项表示：
- **已固定关联项**：当关联项在接口约束或封装上下文中已经固定为具体类型（或经由已知依赖关系确定）时，返回或接收该关联类型的运行时方法可正常进入分派表。
- **未固定关联项不退化为 `Any`**：若某方法的参数或返回值依赖一个完全未知且未封闭的关联类型，编译器必须拒绝在动态接口上暴露该不可表示的调用入口，绝不将其偷偷擦除为动态 `Any` 来掩盖表示缺失。

## 与 Rust / Zig / C / C++ 的关键差异

Rust 对 dyn-compatible（object-safe）trait 施加了严格成员限制，返回裸 `Self` 的方法无法直接参与 trait object 动态分派；Flurry 允许在表示、分派入口、显式存储责任与环境均可合法交付的前提下，通过“结果再封闭”机制对返回 `Self` 的方法执行动态分派。[Rust dyn compatibility](https://doc.rust-lang.org/reference/items/traits.html#dyn-compatibility)

C 通常通过“数据指针 + 静态函数表结构体”手动拼装运行时多态；Zig 借助显式接口结构体封装上下文指针与函数指针；C++ 通过类继承与虚函数表（vtable）提供动态分派，但其对象内嵌虚表指针的模型与返回值约定不等同于 Flurry 将隐藏主体、独立分派表与显式闭包环境分离的契约。[C11 §6.7.6.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)、[Zig](https://ziglang.org/documentation/master/)、[C++ virtual](https://eel.is/c++draft/class.virtual)

## 运行时实现设计引导

1. **分派描述的最小能力集**：每个动态接口的分派描述（vtable / 封装元数据）至少必须支持四项操作：取得隐藏主体地址、调用所有动态公开的方法入口（含父接口入口）、取得实现所需环境，以及查询对象尺寸/对齐并执行对应类型的 `Drop` 清理。
2. **双 `usize` 借用视图与环境分离**：无环境的借用动态视图 `*dyn Trait` 必须严格遵守两个 `usize` 的布局大小保证；具体数据指针与分派表指针的内部排列顺序及分派表压缩方式由后端实现决定。需要额外环境时，由 `%c *dyn Trait` 的闭包限定承载结构交付，绝不能把未声明的可变长环境硬塞进 `*dyn Trait` 中破坏其双 `usize` 保证。
3. **`Self` 结果的调用约定**：支持返回 `Self` 的动态方法入口必须支持结果存储传入与结果再封闭。底层 ABI 可采用调用方传入未初始化结果承载空间指针（out-pointer / sret），或在显式授权的分配器上构造承载物；绝不允许在未获分配许可时暗中调用全局分配器。
4. **严格的析构职责边界**：借用动态视图 `*dyn Trait` 只持有指针，离开作用域时**严禁**析构被指向的外部对象；拥有型动态容器（如 `Box<dyn Trait, ...>`）与局部 `Self` 就地结果槽则必须在正常返回、错误传播或提前跳出等全部退出路径上兑现分派清理责任。

## 编译器实现引导

编译期处理动态接口封装与调用按以下六步推进：

1. **确定完整接口与实现证据**：解析目标完整 trait 实例，通过[实现选择](implementation-resolution.md)查明主体实现，生成完整的参数替换与依赖关系。
2. **成员动态可表示性检查**：遍历接口及其父接口的每个成员，检验参数、返回值、关联项、错误行、效应行以及环境的动态可表示性；明确标记 `comptime`-only 或未实例化泛型成员不可用于动态分派。
3. **`Self` 位置重写与身份验证**：将方法输出位置的 `Self` 转换为携带对应实现证据、依赖摘要与显式存储义务的再封闭动态结果；对输入位置的 `Self` 强制检查隐藏具体类型同一性证据。
4. **检查交付方式与环境推导**：核验主体指针/所有权与资源责任；若实现需要额外运行时环境，推导完整类型 `%c *dyn Trait` 并生成环境打包计划，拒绝悬空引用或试图擦除必需环境的类型转换。
5. **生成分派描述与效果摘要**：构建包含公开方法入口、父接口分派偏移、尺寸/对齐及 `Drop` 入口的分派描述表，并保留每个动态方法声明的效应行、错误行与内存效果摘要供调用点与验证层使用。
6. **调用点检查与可选去虚化**：调用点依据同一份分派描述检查实参、结果存储、可达性与清理路径；若优化阶段能静态证明接收者对应的具体实现入口唯一，允许执行去虚化直接调用目标函数。

任何动态接口实现的验收测试集至少必须覆盖以下六类核心场景，并验证其对应的编译期与运行时边界：

| 验收场景 | 预期结果 | 验证的核心不变量 |
|---|---|---|
| 无额外环境的方法与父接口调用 | 编译通过并正确分派至封装时刻锁定的实现 | 双 `usize` 视图布局、父接口分派证据与实现稳定性 |
| 依赖共享外层环境的 `%c *dyn Trait` 封装与转交 | 保留完整 `%c` 限定并在有效期内正常调用 | 非空环境不可擦除，生命周期由外层环境守卫 |
| 按指针封装的局部对象悬空逃逸 | 编译期可达性检查拒绝 | `.dyn(...)` 不延长对象生命，也不掩盖悬空引用 |
| 返回 `Self` 的局部就地存储、再封闭与退出清理 | 局部借用合法、离开作用域调用 `Drop`、逃逸被拒绝 | 显式存储责任、禁止隐式全局分配、结果再封闭 |
| 将两个独立 `*dyn Trait` 混用于 `Self` 参数方法 | 编译期拒绝 | 接口同名不证明底层隐藏 `Self` 类型同一 |
| 通过 `*dyn Trait` 调用 `comptime`-only 或未定泛型成员 | 编译期拒绝 | 运行时 vtable 不承载任意编译期查询或未实例化泛型入口 |

仅仅能从分派表查到函数指针并成功跳转，绝不能替代上述六项语义与资源边界检查。
