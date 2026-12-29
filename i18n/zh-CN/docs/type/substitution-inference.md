# 替换与运行时依赖交付

**语言：** [English](../../../../docs/type/substitution-inference.md) · 简体中文

## Intro

在 Flurry 中，一个 `impl` 既可以依赖类型参数与编译期常量参数，也可以通过 `quote` 参数依赖具体的运行时对象（例如分配器句柄、校准上下文或外层存储）。为了把这样的能力安全且零冗余地交付给调用点，类型系统必须精确回答两个彼此关联的问题：

- **替换（Substitution）**：这个 `impl` 所需的每一个类型参数、编译期值参数与运行时依赖槽位，究竟对应哪一个具体实体？
- **环境交付（Environment Delivery）**：当选定方法在运行时真正执行时，程序从哪里、以何种路径合法取得这些运行时对象？

当某个依赖能够从调用的输入类型、接口实例或已有证据中唯一恢复时，调用者无需反复重复填写；而当依赖在输入类型中根本没有来源时，调用者必须显式绑定，编译器不根据当前词法作用域里“碰巧有一个同名或同类型的局部变量”来隐式猜测。本篇规范替换来源的一致性检查、开放实现视角（`value.as(Trait)<.dep = obj>`）的绑定语义、跨边界环境交付契约以及编译器内部证据表示。

## 语法

与依赖替换、开放实现视角及环境封闭载体直接相关的局部产生式如下：

~~~text
quote_decl_clause -> quote decl_clause
normal_form_head_application -> expr<argument*>
optional_arg -> .id = expr
type_cast -> expr.as(expr)
closure_type -> %expr expr
~~~

其中，**开放实现视角**直接复用已有的表达式组合，不引入新语法关键字：

~~~text
value.as(Trait)<.dependency = object>
~~~

需要注意其中三段语法各自的归属边界：

| 语法片段 | 语义归属 | 不混淆的对象 |
|---|---|---|
| `value.as(Trait)` | 先唯一选定目标接口来源与对应的 `impl` | 不改变 `value` 自身原有的 `Drop` 清理责任 |
| `<.dependency = object>` | 紧跟实现视角，封闭该选定 `impl` 自身声明的开放参数 | **不为 `Trait` 增加类型参数**，也不为随后调用的方法增加普通实参 |
| `.method(args...)` | 在已封闭的实现视角上执行常规方法调用 | 仅接收方法签名自身声明的参数 |

## 正式定义

### 替换的三大来源与联合一致性原则

确定一份 `impl` 所需参数（含类型参数、编译期值参数与 `quote` 运行时依赖参数）的替换表 `σ` 时，合法约束来自以下三个渠道：

1. **显式实参绑定**：用户在开放实现视角或调用处通过 `<.param = value>` 显式给出的实参；
2. **主体与完整接口实例的匹配**：由接收者/主体类型与目标 `Trait<...>` 实例结构统一推导出的参数对应关系（例如从 `Sensor<calibration.ref>` 匹配 `impl Measure for Sensor<calibration>` 自动恢复 `calibration`）；
3. **已经交付的实现证据**：在泛型函数体内部，由上层 `where` 约束或参数证据已经携带进来的绑定关系。

这三类来源遵循**联合一致性约束（Joint Consistency）**，而不是“谁优先覆盖谁”：

- **冲突不可覆盖**：如果主体目标类型已经固定依赖 `allocator1`，调用者又在显式绑定中给出 `allocator2`，编译器必须证明 `allocator1` 与 `allocator2` 指向同一个依赖身份；不允许用显式绑定去强行改绑目标类型已固定的依赖。两个对象即便类型完全相同或内存内容完全一致，也不足以证明它们的 runtime identity 相等。
- **无来源即保持开放，禁止按名/按类型猜测**：若某个 `impl` 参数从以上三个渠道均未获得来源，则保持为开放参数（open parameter）。在能力交付执行之前必须由用户显式补齐；当前词法作用域中恰好存在一个同名（如也叫 `calibration`）或同类型（如 `*Calibration`）的局部变量，并非合法的自动补齐依据。

#### 从后续显式实参推导先行的依赖类型参数

当类型应用或函数调用的子句列表中存在依赖载体域（例如 `.A: Type = DefaultAllocator, requires A :- Allocator, quote .allocator: lift *A = DefaultAllocator.default`，无论手写还是通过 `template where` 引入）：

- 若显式提供的后续实参具有独立已知的载体类型 `*B`，而其形参域为 `lift *A`（或 `*A`），编译器会在**补齐默认值之前**利用该结构证据求解被省略的 `A`（因此 `Vec<u8, .allocator = arena.ref>` 自动推导出 `.A = ArenaAllocator`）。
- 若 `A` 已被显式指定或被外围类型固定，且与 `*B` 冲突（例如 `Vec<u8, .A = SystemAllocator, .allocator = arena.ref>`），编译器直接拒绝冲突，绝不静默覆盖任一方。
- 若没有任何后续显式实参约束 `A`，则正常套用原有默认值（例如 `Vec<u8>` 选择 `DefaultAllocator` 与 `DefaultAllocator.default`）。
- 仅指定或推导出分配器类型**绝不会**凭空合成具体分配器实例（例如仅写 `Vec<u8, .A = ArenaAllocator>` 而省略 `.allocator` 会因默认句柄 `DefaultAllocator.default` 与 `*ArenaAllocator` 不匹配而被拒绝）。

### 开放实现视角（Open Implementation View）

当一份 `impl` 带有无法从主体类型自动恢复的开放参数时，可通过开放实现视角按步封闭：

1. **公开绑定入口**：`value.as(Trait)` 先锁定接口来源；随后通过范式应用 `<.dep = obj>` 封闭该 `impl` 暴露的开放参数。由于调用者可以直接按名称绑定这些参数，开放 `impl` 的参数名属于其**公开接口契约的一部分**，不能将其视为不可观察的内部私有名称随意重命名。
2. **保留阶段与身份契约**：对 `quote` 依赖参数执行 `<.dep = obj>` 绑定时，保存的是稳定路径提供的 runtime identity 与环境取得关系；该尖括号应用**既不**提前读取 `obj` 的未来内容，也**不**因此隐式复制 `obj`。阶段合法性检查严格沿用该依赖参数原本声明的契约。
3. **封闭视角不创造新全局实现**：对同一份开放 `impl` 绑定不同环境（例如分别绑定 `first.ref` 与 `second.ref`），仅仅是封闭了同一份实现声明的两个不同使用视角，**不会**注册第二份全局 `impl`，也**不会**因为绑定了具体环境就在实现选择中获得覆盖其他 `impl` 的特化优先级。

### 依赖身份 vs 取得方式：跨边界交付规则

在 Flurry 中，“类型系统知道依赖是谁（Identity）”与“当前执行点能够合法拿到它（Acquisition）”是两项必须分别验证的条件：

| 环境承载形态 | 典型场景 | 对值本体布局的影响 |
|---|---|---|
| **外层共同聚合** | 外层结构体同时持有存储与依赖该存储的索引集合 | 零逐元素额外字段开销 |
| **调用隐藏参数** | 泛型或依赖方法调用，在当前作用域内可直接传入 | 零本体存储开销，由调用约定传递 |
| **合法全局只读对象** | 默认全局分配器 `DefaultAllocator.default` | 零本体开销、零隐藏参数开销 |
| **显式封闭携带者** | 值必须逃逸出原作用域（返回、捕获或动态接口封装） | 按需将环境封闭进携带者（如闭包 `%env`） |

围绕跨边界传递，必须严格守住三条底线：

1. **边界即时拒绝无法交付的依赖**：当值或实现视角跨越函数返回、闭包捕获或动态接口封装边界时，必须保留其操作实际需要的全部环境。如果某个依赖在跨过该边界后不再具备合法取得路径，编译器必须在**边界处立即静态拒绝**，不能留到后续使用点再去临时拼凑一个替代对象。
2. **放宽类型描述不创造环境**：将类型文本或依赖参数放宽为 `Any` 或 `any` 仅仅擦除了静态描述精度，不会凭空制造出运行时环境。
3. **泛型接口契约封闭性**：当泛型签名已经通过 `where` 约束要求某项能力时，调用方传入的合法实现证据可以随证据携带该实现所需的环境；反之，如果一个函数体内部需要一个原接口签名完全没有来源的新依赖，则必须通过可检查的参数或子句显式表达，不允许由函数体内部实现细节静默篡改全部调用者的前提要求。

### 生命周期、清理责任与分支汇合

- **普通视角不改变原对象的 `Drop` 责任**：一个对象在创建并建立清理责任时，其 `Drop` 所需的实现证据与依赖环境即已永久固定，并随值的仿射移动（`Once`）一并传递。后续通过 `.as(Trait)<.dep = ...>` 构造的临时调用视角，不会重新分配或篡改原对象的清理责任与析构环境。
- **绑定不延长生命期**：在实现视角中绑定一个外部运行时对象（如 `.calibration = first.ref`），不会自动延长 `first` 的生命周期；在该视角被保存并多次调用的整个期间，必须由资源契约确保 `first` 保持有效。
- **分支汇合保留差异化依赖**：如果 `if` / `match` 的两条分支分别绑定了不同的运行时依赖（例如分支 A 绑定 `first.ref`，分支 B 绑定 `second.ref`），汇合点必须完整保留这两个依赖的差异：
  - 若目标接口允许显式封闭表示（如携带环境指针的动态接口或统一闭包载体），可以各自封装对应分支的环境后汇合；
  - 否则需要显式调整接口；不能仅仅因为两条分支的值本体类型都是 `Reading` 或 `u32`，就抹去它们背后不同的运行时依赖。

## 常见示例

### 从目标类型自动恢复运行时依赖

下面的读数类型 `Sensor` 将校准对象 `calibration` 记录在类型参数中。调用 `show_sensor` 时，调用方无需重复显式填写 `.calibration`：

~~~flurry
struct Calibration {
    offset: i32,
}

trait Measure {
    fn measure(*self) -> i32;
}

struct Sensor
where quote calibration: lift *Calibration
{
    value: i32,
}

impl Measure for Sensor<calibration>
where quote calibration: lift *Calibration
{
    fn measure(*self) -> i32 {
        self.value.* + calibration.offset.*
    }
}

fn show_sensor(sensor: *Sensor<calibration>)
where quote calibration: lift *Calibration
{
    println("{}", sensor.measure());
}

test {
    let calibration = Calibration { offset: 3 }
    let sensor = Sensor<calibration.ref> { value: 10 }
    show_sensor(sensor.ref);
}
~~~

运行输出 `13`。调用 `show_sensor(sensor.ref)` 时，编译器从实参类型 `*Sensor<calibration.ref>` 自动恢复 `calibration = calibration.ref` 的替换绑定，并据此唯一确定 `impl Measure for Sensor<calibration>` 的环境取得计划；在类型匹配与替换推理阶段，编译器不会提前读取 `calibration.offset` 的内容。

标准库与科学计算容器（例如携带 `quote .allocator` 的 `Vec`、`Box` 与 `Tensor`）完全遵循这套通用机制：当目标类型参数已经记录了分配器身份时，`Drop`、`Clone` 及分配操作直接从类型匹配恢复同一个 allocator identity，再按环境取得计划兑现底层访问，无需另外发明一套按名字搜索分配器的特设规则。

### 显式绑定缺失的开放实现依赖

当校准对象并未出现在 `Reading` 的类型参数中时，该依赖在 `impl Measure for Reading` 上保持开放，必须由调用者通过开放实现视角显式绑定（本例独立于上一例）：

~~~flurry
struct Calibration {
    offset: i32,
}

struct Reading {
    value: i32,
}

trait Measure {
    fn measure(*self) -> i32;
}

impl Measure for Reading
where quote calibration: lift *Calibration
{
    fn measure(*self) -> i32 {
        self.value.* + calibration.offset.*
    }
}

test {
    let first = Calibration { offset: 3 }
    let second = Calibration { offset: 8 }
    let reading = Reading { value: 10 }

    println("{}", reading.as(Measure)<.calibration = first.ref>.measure());
    println("{}", reading.as(Measure)<.calibration = second.ref>.measure());
}
~~~

运行输出 `13` 与 `18`。两次调用复用同一份 `impl Measure for Reading` 声明，仅通过开放实现视角绑定了不同的运行时环境，并未为 `Reading` 注册两份冲突的全局实现。

### 拒绝示例：作用域同名同型变量不能自动补齐开放依赖

接续上文 `Reading` 的声明，即便当前函数形参恰好也叫 `calibration` 且类型正好是 `*Calibration`，省略显式绑定仍会被静态拒绝：

~~~flurry
-- 拒绝例：缺少开放 impl 参数 .calibration 的显式绑定；同名局部变量不是合法来源。
fn missing_binding(reading: *Reading, calibration: *Calibration) -> i32 {
    reading.as(Measure).measure() -- 编译错误：Measure for Reading 的开放参数 calibration 未绑定
}
~~~

正确修正方式是显式绑定：`reading.as(Measure)<.calibration = calibration>.measure()`。把局部变量改成同名或调整其声明顺序都无法（也不应）让上述拒绝例通过检查。

### 保存已封闭的视角并在有效期内复用

接续上文 `Reading` 的声明，一个已经封闭了全部开放参数的实现视角可以绑定到局部变量并在其依赖有效期内多次使用：

~~~flurry
fn show_calibrated(reading: *Reading, calibration: *Calibration) {
    let measured = reading.as(Measure)<.calibration = calibration>;
    println("{}", measured.measure());
    println("{}", measured.measure());
}
~~~

第二次调用 `measured.measure()` 直接复用已经固定在 `measured` 上的实现证据与依赖绑定，不会重新搜索校准对象。需要谨记的是，**能否反复调用仍受实际方法签名与环境对象的资源契约约束**：如果第一次调用消耗了某个仿射（`Once`）环境或按值移动了接收者，不能仅仅因为“证据对象相同”就放行第二次调用。

### 拒绝示例 2：显式绑定与主体已固定依赖冲突时不可改绑

接续前文的 `Sensor<calibration>` 与 `impl Measure for Sensor<calibration>` 定义，当主体类型已经固定了 `first.ref` 作为依赖时，显式绑定另一个不同的校准对象 `second.ref` 必须被静态拒绝，即使两者的 `offset` 字段值完全相同：

~~~flurry
-- 拒绝例：Sensor<first.ref> 已固定依赖 first.ref，不能用 .calibration = second.ref 覆盖改绑。
test {
    let first = Calibration { offset: 3 }
    let second = Calibration { offset: 3 }
    let sensor = Sensor<first.ref> { value: 10 }

    -- 编译错误：来源冲突（主体类型固定 first.ref，显式实参指定 second.ref，二者 runtime identity 不等）
    let _ = sensor.as(Measure)<.calibration = second.ref>.measure();
}
~~~

这体现了替换来源的**联合一致性约束**：显式绑定与类型匹配结果必须证明指向同一个 runtime identity，并非“显式绑定优先覆盖类型参数”。

### 拒绝示例 3：开放视角跨作用域返回时缺少合法环境交付

接续前文的 `Reading` 与 `impl Measure for Reading where quote calibration: lift *Calibration`，如果一个函数在内部构造了绑定局部 `local_cal.ref` 的实现视角并试图将其返回给外层，编译器必须在函数返回边界立即拒绝：

~~~flurry
-- 拒绝例：绑定局部对象 local_cal.ref 的实现视角不能逃逸出 local_cal 的有效作用域。
fn bad_return_view(reading: *Reading) -> Any {
    let local_cal = Calibration { offset: 5 }
    -- 编译错误：依赖 local_cal.ref 在返回边界失效，放宽返回描述为 Any 不会创造环境
    reading.as(Measure)<.calibration = local_cal.ref>
}
~~~

### 拒绝示例 4：分支汇合不可因本体类型相同而抹去不同依赖

接续前文 `Sensor` 定义：

~~~flurry
-- 拒绝例：两条分支的 Sensor 分别依赖 first 与 second，
-- 无统一封闭环境接口时不能直接汇合为同一个依赖类型。
fn bad_branch_join(flag: bool) -> Sensor<first>
where
    quote first: lift *Calibration,
    quote second: lift *Calibration,
{
    if flag {
        Sensor<first> { value: 1 }
    } else {
        Sensor<second> { value: 2 } -- 编译错误：Sensor<second> 与期望的 Sensor<first> 依赖身份不等
    }
}
~~~

如果业务上确实需要从分支中动态选择不同校准源，应当在接口层显式采用携带环境指针的结构体或统一封闭载体（如闭包 `%env` 或动态接口），将“不同环境如何承载”显式表达出来。

### 替换来源与冲突/缺失诊断矩阵

下表汇总在构造 `Evidence = (impl_id, trait_instance, σ, obligations, environment_plan)` 过程中可能遇到的全部情况与标准编译器响应：

| 参数槽位状态 | 来源组合示例 | 编译器判定 | 诊断要点与修复方向 |
|---|---|---|---|
| **单一明确来源** | 仅主体类型匹配提供 `calibration = cal.ref` | 成功填充 `σ` | 进入环境取得计划构建 |
| **多来源可证一致** | 主体类型提供 `cal.ref` 且显式绑定同一 `cal.ref` | 成功填充 `σ` | 保留唯一规范 identity，不重复存储 |
| **多来源冲突** | 主体提供 `first.ref`，显式绑定 `second.ref` | **来源冲突错误** | 明确列出两处冲突来源及其绑定的不同 identity |
| **无任何来源（含同名局部变量）** | 开放 `impl` 参数未绑定，作用域仅碰巧有同名 `calibration` | **来源缺失错误** | 指出缺失参数名，提示用 `.as(Trait)<.calibration = ...>` 显式绑定，不自动按名拾取 |
| **来源为不稳定路径** | 显式绑定可改绑的 `var p` | **稳定路径错误** | 提示先通过 `let snap = p;` 冻结稳定快照再绑定 |
| **身份已知但跨边界不可取得** | `local.ref` 随返回值或闭包逃逸 | **环境交付边界错误** | 指出依赖原始声明位置与跨越的非法作用域边界 |

### 普通调用视角与 `Drop` 责任隔离规则

对象清理责任与临时调用视角之间的边界可以概括为以下时间线：

```text
1. 创建对象 obj（例如在 allocator A 上分配的 Vec<u32, .A = Arena, .allocator = arena_a.ref>）
   └── 此时 obj 的 Drop 证据永久固定为 (Drop for Vec, σ = { allocator -> arena_a.ref }, env_plan)
2. 移动 obj 到另一函数或另一局部变量 obj2
   └── 原 Drop 证据随仿射所有权一并转移，依然指向 arena_a.ref
3. 在 obj2 上构造临时视角 obj2.as(DebugPrint)<.formatter = fmt.ref>.print()
   └── 仅封闭 DebugPrint 的本次调用环境，不修改 obj2 原有的 Drop 证据或清理责任
4. obj2 离开作用域执行自动清理
   └── 严格按步骤 1 固定、步骤 2 转移下来的 Drop 证据向 arena_a.ref 归还内存
```

### 泛型函数接口的依赖封闭性对照

在设计泛型函数时，需要分清哪些依赖可以由已有约束证据自然携带，哪些必须显式升级到函数签名中：

| 函数体需求 | 签名是否已有来源 | 是否合法 | 说明 |
|---|---|---|---|
| 调用 `x.measure()`，签名已有 `where T :- Measure` | **有**（调用方交付的 `Measure` 证据可携带其环境） | **合法** | 泛型体无需知晓调用方 `Measure` 具体依赖了哪个对象 |
| 对 `Reading` 调用开放 `Measure`，签名未传 `Calibration` | **无**（函数体凭空引入新依赖） | **拒绝** | 必须将 `quote calibration: lift *Calibration` 或相应证据显式加入签名，不能由函数体静默改变所有调用者的前提 |

## 与 Rust / Zig / C / C++ 的关键差异

| 语言机制 | 对应实践 | 与 Flurry 替换与依赖交付的关键差异 |
|---|---|---|
| C 显式上下文参数 | 将上下文结构体指针作为额外参数逐层透传 | C 完全依赖人工参数传递，无 trait 实现证据绑定或类型级依赖身份防混用检查。[C11 §6.7.6.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf) |
| C++ 虚接口与状态包装对象 | 通过携带成员指针的适配器类或虚表传递环境 | 往往迫使对象内嵌环境指针或引入虚函数间接调用；Flurry 将依赖纳入可检查的实现交付关系，但不要求环境必须以内嵌字段表示。[C++ virtual](https://eel.is/c++draft/class.virtual) |
| Zig 显式上下文与 `comptime` 参数 | 通过显式参数（如 `allocator: Allocator`）手动传入每次调用 | 依赖关系不固化于容器类型与 `impl` 证据中，需要调用方在每次操作时自行保证传入同一对象。[Zig comptime](https://ziglang.org/documentation/master/#comptime) |
| Rust trait 类型参数与关联类型 | 在类型层绑定编译期类型与常量，但不含运行时对象身份 | Rust trait 的参数替换仅覆盖编译期类型/常量/生命周期，不是 Flurry 运行时对象 identity 替换与环境交付计划的完整对应物。[Rust traits](https://doc.rust-lang.org/reference/items/traits.html) |

## 运行时实现设计引导

将替换与实现证据降码到运行时执行路径时，遵循以下五步契约：

1. **识别真实消费的依赖集**：列出最终选定的操作（方法或析构函数）在执行体中实际读取的 runtime identity。
2. **沿固定关系取回对象**：直接按照环境取得计划（外层聚合偏移、隐藏参数或全局地址）读取依赖对象，**禁止**在运行时按局部名称搜索或动态扫描栈帧。
3. **跨边界按需封装**：当值或封闭视角必须跨越原作用域边界时，将调用方无法从外部供应的那部分缺失环境封闭进携带者。
4. **保留完整运行时与资源检查**：调用执行时仍完整保留对象有效性、内存访问效果与仿射资源状态检查，不因实现证据复用而跳过单次消费校验。
5. **按固定证据执行自动清理**：`Drop` 自动清理严格使用对象创建时即随责任固定下来的证据与环境，不受中途临时视角影响。

在优化阶段，同一外层环境可以安全地被多个同依赖值共享以消除重复存储；但**两个不同的 runtime identity 即使底层类型与内存布局完全相同，也不能被合并**。临时实现视角的物理栈分配在满足语义等价时可以被优化消除，但其绑定的依赖关系与视角转换产生的合法效果必须完整保留。

## 编译器实现引导

编译器内部建议将每一份实现解析证据表示为以下规范五元组：

~~~text
Evidence = (impl_id, trait_instance, σ, obligations, environment_plan)
σ[comptime_parameter] = value or symbolic term
σ[runtime_dependency] = binding identity
environment_plan[identity] = legal access path
~~~

构建与核验这份证据的六步核心流程如下：

1. **在独立候选状态中联合收集替换约束**：将显式 `<.dep = obj>` 绑定、主体与接口实例结构匹配以及上下文已有证据约束合并进候选专属的替换表 `σ`，互不污染其他候选。
2. **为 `quote` 槽位建立纯身份关系**：填充 `σ[runtime_dependency]` 时仅记录稳定路径的 `binding identity`，不触发对象内容的编译期求值。
3. **分离诊断来源冲突与来源缺失**：多来源指向同一槽位时，验证它们在各自语义域内相等；**来源冲突**（如绑定了两个不同 identity）与**来源缺失**（开放参数未提供绑定）必须产生截然不同的清晰诊断。
4. **按依赖图合成 `environment_plan`**：实现选择唯一确定后，遍历所选操作实际需要的全部 runtime identity，按词法与聚合拓扑合成每项依赖的合法访问路径。
5. **边界与逃逸核验**：在调用点、返回点、闭包捕获点与动态接口封装点核验 `environment_plan` 的每一条访问路径均可执行且依赖对象在目标生命期内持续有效。
6. **证据交付与静态消去**：将纯编译期替换项静态消去，仅向后端保留必要的运行环境路径；任何后续布局优化都不得改变替换表 `σ` 的语义指称。

### 无捕获替换、两层表示与三层缓存隔离

- **严格区分定义端参数与推断元变量**：替换算法必须保证无捕获（capture-avoiding），严格区分定义端刚性参数与当前查询的可赋值元变量。源码中相同的标识符名称不构成同一 identity；局部绑定的一致 α-改名与两个外部依赖相等是完全不同的关系。
- **复用“带洞核心 + 引用端替换”两层表示**：类型引用以“可 intern 的不可变带洞结构 + 引用端 substitution”保存依赖关系；组合两次替换时构造新的引用关系，不原地修改共享的核心结构。需要特别注意：`environment_plan` 记录的是**具体使用点如何合法取得依赖**，不能仅仅因为模板 ID 存在或 `substitution` 非空就推定该使用点的访问合法（详见[运行时依赖类型的表示](../compilation/runtime-dependent-types.md)）。
- **三层缓存分离**：将缓存严格划分为（1）候选集合缓存、（2）符号替换缓存、（3）使用点交付与有效性检查。前两层只依赖声明结构与符号类型，不能替代第三层随程序控制流与资源状态动态演进的有效性检查；后端可以为同构布局的依赖实例共享机器码模板，但不能仅凭依赖对象的静态类型相同就把两份不同 identity 的语义证据合并。

### 端到端替换与环境计划合成追踪示例

以 `Sensor<calibration.ref>` 与开放 `Reading` 为例，完整对比“自动恢复依赖”与“显式绑定开放依赖”两类路径在编译器内部如何构造 `Evidence` 五元组：

```text
=== 路径 A：从目标类型自动恢复（show_sensor(sensor.ref)）===
1. 解析调用实参：sensor.ref 的类型为 *Sensor<BindingId(calibration.ref)>
2. 匹配 impl Measure for Sensor<c> where quote c: lift *Calibration：
   - 主体结构统一产生 σ[c] = BindingId(calibration.ref)
   - 无显式 <.c = ...> 覆盖，无冲突，无缺失槽位
3. 核验稳定路径：calibration 是不可变 let 绑定，calibration.ref 为合法稳定路径
4. 合成 environment_plan：
   - Measure.measure 读取 c.offset.* -> 实际需要 BindingId(calibration.ref)
   - 在 show_sensor 内由调用方隐藏环境参数供应 -> env_plan[c] = HiddenParam(0)
5. 交付证据：Evidence(impl_Measure_Sensor, Measure, {c -> calibration.ref}, [], env_plan)

=== 路径 B：开放 impl 显式绑定（reading.as(Measure)<.calibration = first.ref>.measure()）===
1. 显式视角 reading.as(Measure) 选定 impl Measure for Reading where quote calibration: lift *Calibration
2. 此时 σ[calibration] 尚未填充（保持开放槽位）
3. 范式应用 <.calibration = first.ref> 封闭开放槽位：
   - 验证 first.ref 属于稳定路径且满足 lift *Calibration 阶段与类型契约
   - 写入 σ[calibration] = BindingId(first.ref)，不读取 first.offset，不拷贝 first
4. 合成 environment_plan：
   - 在当前 test 帧内直接可取得局部变量 first 的地址 -> env_plan[calibration] = LocalAddr(first)
5. 若保存为 let measured = ... 并二次调用：
   - 复用同一份 Evidence，但在每次调用点独立核验资源仿射状态与 first 有效性
```

### 替换与依赖交付核心验收清单

实现与测试应逐项覆盖以下八类关键场景，确保不出现静默按名拾取、非法改绑或环境泄漏：

1. **自动恢复**：从 `Sensor<cal.ref>` 及容器 allocator 类型参数自动恢复 `impl` 替换；
2. **显式绑定与复用**：同一份开放 `impl` 先后绑定 `first.ref` 与 `second.ref`，不产生全局实现冲突；
3. **禁止按名/按类型猜测**：作用域存在同名 `*Calibration` 变量 `calibration` 时，未显式绑定仍稳定报错；
4. **冲突不可覆盖**：主体已固定 `first.ref` 时，显式绑定内容相同的 `second.ref` 必须报来源冲突；
5. **稳定路径门禁**：`var p` 与 `p.ref.*` 不可直接填入 `quote` 开放槽位，须先 `let snap = p;`；
6. **边界逃逸拒绝**：绑定局部对象的实现视角试图跨函数返回或经 `Any` 擦除返回时在边界立即报错；
7. **`Drop` 证据独立性**：构造临时 `.as(Trait)<.dep = ...>` 调用视角不改变对象原本固定的 `Drop` 证据；
8. **分支依赖保持**：两条分支分别绑定不同依赖时，不因本体类型相同而静默擦除依赖差异。

### 替换算法中的无捕获改名与作用域逃逸检查

在泛型实现、嵌套闭包与依赖类型交互时，替换器必须警惕两类经典 unsoundness 陷阱：

1. **变量捕获（Variable Capture）**：若外层存在名为 `x` 的局部绑定，而某泛型 `impl` 内部声明了同名的局部参数 `x`，直接按源码名字做文本替换会把外层 `x` 错绑到内层。因此，替换表 `σ` 的键与值一律使用带唯一声明身份的 `BinderId` / `BindingId`，不使用源码字符串名；局部绑定的一致 α-改名只表示词法等价，并不意味着两个不同外部依赖拥有相同 runtime identity。
2. **作用域逃逸（Scope Escape）**：向查询元变量赋值或将依赖替换填入跨函数返回类型时，必须检查目标槽位所处的词法层级与阶段是否覆盖了所引用依赖的声明点。

```text
EscapesScope(dep_binding, target_scope):
    if dep_binding is GlobalReadOnly (e.g. DefaultAllocator.default):
        return false   -- 全局只读来源在任意作用域合法可取得
    if dep_binding.decl_scope strictly encloses target_scope:
        return false   -- 依赖在外层存活，覆盖整个目标作用域
    return true        -- 逃逸！必须在边界以环境不可交付错误拒绝
```

当 `EscapesScope` 返回 `true` 时，编译器要么要求通过显式封闭载体（如携带所有权或受可达性检查守卫的闭包 `%env`）在合法生命期内封装环境，要么直接在边界报错拒绝，不允许生成指向已销毁栈帧的悬垂环境计划。

### 多级嵌套参数与开放实现绑定的完整语法速查

下表列出同时涉及泛型类型参数、参数化 trait、开放 `impl` 依赖以及普通方法实参时的标准写法，确保三层参数边界清晰无歧义：

| 目标场景 | 标准 Flurry 写法 | 各部分对应绑定对象 |
|---|---|---|
| 仅依赖主体类型自动恢复 | `sensor.measure()` | 主体 `Sensor<cal.ref>` 自动填充 `impl` 替换表 |
| 开放 `impl` 显式绑定单一依赖 | `reading.as(Measure)<.calibration = first.ref>.measure()` | `as(Measure)` 选接口；`<.calibration = ...>` 封闭 `impl` |
| 保存已封闭视角重复调用 | `let m = reading.as(Measure)<.calibration = cal>; m.measure()` | 一次绑定多次复用证据（仍逐次校验资源与有效性） |
| 参数化 trait + 开放 `impl` + 方法实参 | `doc.as(Encode<.json>)<.arena = a.ref>.encode(out)` | `<.json>` 属 trait；`<.arena = a.ref>` 属 `impl`；`(out)` 属方法 |
| 类型层关联类型投影 | `MyPtr.as(Deref).Target` | 明确绑定到 `Deref` 接口证据，不与同名其他关联项合并 |

上述三层分离使调用点在同时面对类型多态、参数化接口与运行时环境依赖时，始终保持语法正交、来源可追溯与零隐式按名猜测。
