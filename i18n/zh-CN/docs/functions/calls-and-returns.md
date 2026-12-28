# 定义、调用与返回

**语言：** [English](../../../../docs/functions/calls-and-returns.md) · 简体中文

## Intro

一次函数调用并不只是“把若干值交给目标代码”，它本身具有严格定义的执行次序与状态演化。在源码中把一个实参写在另一个实参前面，就确定了它们产生可观察效果（输出、内存写入、资源获取、错误或控制转移）的先后顺序；而被调函数的形参排列则决定这些求值结果最终交付到哪一个绑定位置。将“求值次序”与“参数绑定位置”解耦，是理解具名实参、可选默认值与参数展开的关键。

函数返回同样同时决定**控制流去向**与**资源责任交付**。函数可以通过返回值把一个对象的所有权合法地移交给调用者，却绝不允许返回任何继续依赖已销毁局部栈帧或已失效资源的指针、视图或闭包。正常返回、显式 `return`、条件 `return ... while ...` 以及实参准备中途的错误传播，都在同一套初始化状态追踪与清理边界下运作。

## 语法

~~~text
function -> pure? comptime? inline? (unsafe | spec | verified | atomic)? fn id(parameter*) (-> result)? clauses? (block | (= expr))
application -> expr(argument*)
result -> (id :)? expr
return_statement -> return expr? (while expr)?
self_param -> self
self_ref_param -> *self
attr_def -> ^expr definition
~~~

各核心语法结构的边界说明如下：

| 语法产生式 | 形式与作用 | 关键约束 |
|---|---|---|
| `function` | 声明函数名称、修饰符、形参、返回类型、子句与主体 | 主体可为块 `{ ... }` 或单表达式 `= expr;`；签名声明无主体时须满足所在上下文的定义来源约束 |
| `application` | 对任意可调用表达式发起调用 | 被调用者 `expr` 本身先于实参求值；除圆括号外，花括号调用／构造同样受被调用者类型分派约束 |
| `result` | 返回类型，可选带具名结果标识 `id : expr` | 省略 `-> result` 时默认返回 `void`；具名结果标识供契约引用，不是普通局部可变槽 |
| `return_statement` | 无条件或条件提前返回当前函数 | `return expr` 直接返回；`return expr while cond` 仅在 `cond` 为真时返回，否则继续执行后续语句 |
| `self_param` / `self_ref_param` | 方法接收者形参 | `self` 按值接收（`Copy` 复制、非 `Copy` 移动）；`*self` 按普通指针接收并需兑现内存访问契约 |
| `attr_def` | 附着在定义前的类型化属性 | 例如 `^attrs.abi(.c)`，沿用属性系统的名称解析与编译期求值规则 |

## 正式定义

### 定义与结果

`fn` 声明函数的参数列表、返回结果与主体。函数体既可以通过块中最后一个表达式交付正常结果，也可以通过 `return` 语句提前结束当前函数执行。若签名省略了返回类型（`-> result`），函数按无结果函数的规则采用 `void` 作为返回类型。

返回类型前的具名结果（`id : expr`）专门用于在 `ensures` 等结果契约中指代函数最终交付的返回值。编译器**不会**因为写了具名结果就自动在函数体内创建一个未初始化的同名局部变量，也不允许在函数体中把该名字当作普通可变槽位反复赋值。

条件返回语句 `return value while condition` 按运行时条件决定是否退出当前函数：

1. 首先评估 `condition`（以及按条件路径所需的表达式契约）。
2. 当 `condition` 不成立时，不执行返回，控制流继续执行函数体后续语句。
3. 当 `condition` 成立时，将 `value` 交付为当前函数的返回结果，跳过后续语句，并沿退出路径清理函数体内其余未移走的局部资源。

块主体（`{ ... }`）与表达式主体（`= expr;`）交付完全相同的声明接口：

- 块主体适合需要声明局部变量、执行多条语句、处理分支或提前返回的计算，最后由尾表达式（或早先的 `return`）交付结果。
- `= expr` 主体适合直接表达纯计算或单表达式组合，其参数交付、结果类型校验、契约证明与资源清理边界与块主体完全一致。
- 无主体签名仅描述函数接口，其真实定义来源仍必须满足所在语法构造的规范（例如 trait 声明中的方法签名、或由外部契约／声明提供的实体），不能把任意无主体签名一概解释为外部链接声明。

下表汇总五种结果与返回形式的语义边界：

| 形式 | 结果来自哪里 | 需要保留的边界 |
|---|---|---|
| 块末尾表达式 | 表达式正常交付的值 | 离开主体时清理剩余局部责任 |
| `= expr` | 该表达式的结果 | 参数交付、结果类型与契约和块主体相同 |
| `return value` | 提前交付的 `value` | 跳过后续语句，但执行相应退出清理 |
| 条件 `return` | 条件成立的退出路径 | 未退出路径继续检查和执行 |
| 具名结果 | 上述路径交付的同一结果 | 名字供结果规格引用，不是可任意赋值的局部槽 |

需要强调的是：若一个函数同时存在多个退出路径（例如多处 `return`、条件 `return` 以及块尾表达式），**每一条正常返回路径**都必须满足同一返回类型与同一结果契约（如 `ensures`）。具名结果不是一个可跳过的局部绑定，而是所有正常出口共同交付的值。

关于无主体签名声明的合法语境与边界，需特别区分以下情形：

| 声明上下文 | 是否允许无主体签名 | 定义来源与检查要求 |
|---|---|---|
| `trait` 声明中的抽象方法 | 允许 | 由具体类型的 `impl` 提供实现，签名定义接口契约与默认参数角色 |
| 外部或平台边界声明（配合相应外部／ABI 声明构造） | 按对应边界规则允许 | 必须显式标明合法外部来源与 ABI 属性，仍受 Flurry 参数与内存契约约束 |
| 普通模块顶层仅写 `fn foo(x: u32) -> u32;` 而无定义来源 | 不允许 | 不能把任意无主体签名默认解释成外部链接符号 |

当函数省略 `-> result`（返回 `void`）时，`return;` 可以无表达式提前退出函数体，条件形式写为 `return while condition;`；如果块末尾是一条语句（以分号结束）或无值控制流表达式，则自然交付 `void`。相反，在声明了非 `void` 返回类型的函数中写裸 `return;` 会因缺少返回结果值而被静态拒绝。

对于多出口函数与 `return value while condition` 的精确控制流，还须注意以下细节：

1. **条件表达式先行**：执行 `return value while condition;` 时，条件不成立直接进入后续语句，不会触发返回退出边，也不会清理外层仍存活的局部变量。
2. **条件成立时的退出清理**：条件成立时先确立 `value` 的求值与返回移动，随后只清理其余未被移走的局部资源与参数，最后离开函数。
3. **块尾表达式与显式 `return` 同等受检**：无论通过哪一条正常路径离开函数，结果类型、后置条件 `ensures`、资源有效性证明与错误／效应行契约均同等生效。

### 函数 ABI

在 Flurry 中，函数 ABI（Application Binary Interface）统一通过附着在定义上的类型化属性指定，例如 `^attrs.abi(.c)` 表示采用 C 调用约定。属性表达式的名称解析、编译时求值以及附着合法性完全沿用[属性系统](../comptime/attribute.md)的通用规则，不另设特例语法。

ABI 决定的是二进制调用边界上的参数传递、栈帧与寄存器约定；它**绝不削弱或替代** Flurry 的语言级语义检查。下表区分了 ABI 负责的范围与语言语义继续强制检查的范围：

| 维度 | 由 `^attrs.abi(...)` 决定 | 仍由 Flurry 语义系统强制检查 |
|---|---|---|
| 调用约定与符号接口 | 寄存器／栈传参布局、返回值寄存器、C 入口包装与控制字约定 | 否 |
| 执行阶段 | 否（使用 C ABI 不会使函数变成 `comptime` 函数） | `comptime` / `runtime` 参数阶段合法性 |
| 指针与内存访问 | 否（裸指针参数同样受访问契约约束） | 访问前提、对象有效性、内存版本与别名规则 |
| 返回依赖与资源责任 | 否 | 移动、`Drop` 清理以及返回值不可依赖已销毁局部存储 |

因此，为一个函数标注 `^attrs.abi(.c)`，既不会将其转为编译期函数，也不会因为签名里出现裸指针就豁免调用者或被调函数的内存有效性前提。

在跨语言二进制边界上，`^attrs.abi(.c)` 的两面性体现在：

1. **对外（C 调用方视角）**：后端按 C ABI 生成可被外部 C 代码直接调用的入口符号；进入入口时在栈上建立 Flurry 运行时所需的任务上下文，正常返回时把声明结果按 C 约定交回；若内部发生未捕获的代数效应控制转移，则按协议触发 trap，绝不让未处理的 Flurry 控制字泄露给不懂 Flurry 效应协议的 C 栈帧。
2. **对内（Flurry 调用方视角）**：同一个函数在 Flurry 源码中依然保有常规 Flurry 函数值入口，可以直接作为普通函数被调用或传递，其参数检查、移动语义与返回依赖证明与不带 ABI 属性的函数保持完全一致。
3. **不豁免静态安全边界**：在 `^attrs.abi(.c)` 函数体内读写裸指针参数，依然需要满足对应的安全级别（如显式访问前提或 `unsafe` 块）与内存版本契约，不能以“函数使用 C ABI”为理由跳过检查。

### 显式实参

一次普通 runtime 函数调用必须严格遵循以下四步执行次序：

1. **求被调用表达式**：首先计算 `callee` 表达式；如果是方法调用（`receiver.method(...)`），则先取得接收者。
2. **按源码次序求显式 runtime 实参**：按实参在调用点源码中从左到右出现的顺序，对每一个显式 runtime 实参表达式各求值一次。
3. **按依赖次序求缺省输入**：对调用点未显式给出的 `implicit` 与 `optional` runtime 形参，按照形参声明中的依赖次序求值其供应协议或默认表达式。
4. **兑现前提并进入主体**：在实际需要的位置兑现内存访问、契约与调用前提，把已准备好的实参交付给对应形参，然后进入被调函数主体。

围绕这四步次序，存在五条不可违反的语义边界：

1. **阶段检查不得提前触发 runtime 副作用**：编译器可以在这些 runtime 计算发生之前完成 `comptime` 阶段检查与实例化决策，但绝不能据此提前执行任何 runtime 表达式。
2. **具名实参只改绑定位置，不改求值次序**：书写 `show(.right = expr1, .left = expr2)` 时，`expr1` 依然严格先于 `expr2` 求值，只是求得的值分别交付给 `right` 和 `left`。
3. **变参收集保留输入次序**：展开包或变参收集器中的所有显式输入同样按照其在源码中的先后次序逐项求值。
4. **未使用普通参数仍必须求值**：即使被调函数体从未读取某个普通 runtime 参数，调用点也必须对该实参完整求值一次。内联（`inline`）、模板实例化或代码展开绝不能以“主体没有读到该参数”为由擅自删除实参产生的输出、内存写入或资源清理。只有当优化器具备严格的行为等价证明（例如纯计算且无外部可观察效果与资源义务）时，才允许消除多余计算。
5. **独立于结构体字段初始化规则**：函数调用的求值与交付次序不替代结构体构造器的字段初始化规则；两者各自遵守各自的正式规范。

为了更直观地展示“源码求值顺序”与“参数绑定／缺省依赖顺序”的分离，考虑一次混合了位置实参、逆序具名实参与缺失默认参数的调用 `submit(e_pos, .third = e_c, .first = e_a)`（其中形参 `.second = default_using(first)` 省略）：

| 步骤 | 执行动作 | 依据的顺序规则 | 若本步提前退出时的已初始化槽位 |
|---|---|---|---|
| 1 | 求被调用者 `submit`（或方法接收者） | 固定先于所有实参 | 仅外层既有临时量 |
| 2 | 求 `e_pos` | 源码第 1 个显式实参 | `e_pos` |
| 3 | 求 `e_c`（绑定至 `third`） | 源码第 2 个显式实参 | `e_pos`, `third` |
| 4 | 求 `e_a`（绑定至 `first`） | 源码第 3 个显式实参 | `e_pos`, `third`, `first` |
| 5 | 求 `default_using(first)`（绑定至 `second`） | 缺失缺省输入按形参声明依赖顺序 | `e_pos`, `third`, `first`, `second` |
| 6 | 校验访问／调用前提并交付进入主体 | 全部实参就绪后统一移交责任 | 责任整体转入被调函数 |

可以看到：无论实参在调用点如何通过 `.name = expr` 调整书写位置，显式实参始终严格从左到右求值；而所有缺失的 `optional` / `implicit` 缺省值都在全部显式实参完成之后，才按声明依赖顺序依次计算，因此默认值能够安全读取前面已取得的形参（包括由显式具名实参填入的形参）。

### 方法与接收者

方法调用在语义上共享函数调用的完整准备框架，但在接收者（`self` / `*self`）的取得与适配上需要特别关注以下规则：

| 接收者形式 | 传递方式 | 对接收者对象的语义影响 | 后续实参能否修改同一对象 |
|---|---|---|---|
| `self` | 按值接收 | `Copy` 类型产生副本，原绑定继续有效；非 `Copy` 类型发生所有权移动，责任转入方法 | 若按值复制，后续修改原对象不影响已复制的值；若发生移动，原对象责任已交出 |
| `*self` | 普通指针接收 | 不移动所有权，方法可通过 `self.field.*` 读写目标对象，但须兑现访问与内存效果契约 | 可以——接收者适配取得的指针**不冻结**对象；后续实参若改写同一对象，调用前提须对变化后的状态成立 |

具体而言：

1. **接收者查找与自动适配**：方法所属类型、所选中的 trait／固有 `impl` 与接收者自动适配共同确定最终调用入口，详细算法见[接收者适配](../type/receiver-adaptation.md)。编译器不能只凭方法名相同就误选一个不相关的同名自由函数。
2. **接收者早于显式实参取得**：在 `receiver.method(arg1, arg2)` 中，先计算并取得接收者，再按源码顺序计算 `arg1`、`arg2`。
3. **不冻结对象原则**：在自动适配中为 `*self` 取得指向接收者的指针时，并不会在实参求值期间施加独占冻结。如果 `arg1` 或 `arg2` 通过合法指针或路径修改了该对象的状态，随后进入 `method` 时的调用前提必须针对**变化后的最新对象状态**成立。
4. **统一的责任模型**：接收者与其余形参完全遵循同一套 `Copy`、移动与依赖规则——按值 `self` 可以把对象内部持有的非 `Copy` 资源移出并交还给调用者或消费掉；指针 `*self` 可以在遵守内存契约的前提下就地更新字段。

方法调用 `receiver.method(arg1, arg2)` 的静态解析与运行时执行边界可拆解为以下四步：

1. **确定接收者类型与目标方法**：根据 `receiver` 的语义类型查找其固有 `impl` 与当前作用域可见的 trait `impl`，结合[接收者适配](../type/receiver-adaptation.md)唯一确定目标方法入口；若仅存在同名自由函数 `fn method(...)` 而类型上并无对应方法，则直接报错，绝不把点号方法调用静默降级为自由函数调用。
2. **先求接收者并完成适配**：先对 `receiver` 求值并取得 `self` 值或 `*self` 指针；若 `receiver` 表达式本身提前退出（如 `get_counter()?.set(...)`），后续实参 `arg1`、`arg2` 与方法体均不执行。
3. **按源码顺序求后续实参**：依次求值 `arg1`、`arg2`；若适配器为 `*self` 取得了指向接收者的指针，后续实参依然可以合法访问或修改该对象。
4. **以最新状态兑现调用前提**：进入方法主体前，按最新内存状态检验 `*self` 的访问契约与前置条件 `requires`，再交付所有参数并执行主体。

以下独立反例说明方法解析不会跨类型借用同名自由函数：

~~~flurry
struct Meter {
    ticks: u32,
}

fn reset(m: *Meter) {
    m.ticks.* = 0;
}

-- 拒绝：Meter 上并未定义 reset 方法；点号调用不会自动匹配自由函数 reset。
fn invalid_free_fn_as_method() {
    let meter = Meter { ticks: 5 }
    meter.reset();
}
~~~

### 失败与清理

一次调用可能在其生命周期的任意阶段中断（例如 `?` 空值传播、`!` 错误传播、效应转移或提前 `return`）。Flurry 通过统一的协议与初始化状态追踪确保绝不泄漏资源、绝不重复销毁：

1. **错误与效应处理能力协议**：错误与代数效应的处理能力由 trait 协议描述，并通过 elaboration 接入具体处理行为，详见[处理能力](../traits/protocols.md#处理能力)。经处理后得到的结果、剩余未处理错误行与效应行仍严格遵守对应的类型与控制流契约。
2. **调用准备中断的精确清理边界**：当调用准备期间的某个实参（或 `callee`、或某个缺省供应表达式）未能正常交付值而提前退出时：
   - **停止后续求值**：排在其后的显式实参、尚未计算的缺省／`implicit` 输入以及被调函数主体**全部不会执行**。
   - **仅清理已取得责任**：在此之前已经成功求值并暂存在调用准备区的非 `Copy` 值，其清理责任仍归调用者持有，必须沿实际退出路径执行销毁。
   - **未求值位置零责任**：尚未开始求值或求值中途失败而未交付值的位置不产生任何清理责任。
3. **进入主体后的清理与返回有效性**：一旦准备完成并交付给被调函数，参数、局部变量与返回值的移动与销毁严格遵循[自动清理](../resource-management/drop-elaboration.md)。无论是错误返回、效应控制转移还是显式 `return`，都不能跳过应执行的清理动作；而返回结果中携带的任何指针、视图或捕获指针的闭包都必须保留指向有效存储的来源证明。

下表汇总了导致调用准备或主体执行中断的四种主要非正常控制流及其清理契约：

| 中断原因 | 触发语法示例 | 对后续实参／语句的影响 | 清理边界 |
|---|---|---|---|
| 可选值传播 | `arg()?` 遇到 `null` | 立即终止当前调用准备或函数体，不再求值后续实参 | 清理此前已取得但未移交的临时量与当前作用域局部资源 |
| 错误行传播 | `arg()!` 遇到 `error e` | 立即沿错误返回路径退出，跳过后续实参与主体 | 清理此前已初始化资源，并将错误值按错误行契约交付给外层 |
| 显式或条件返回 | `return v` / `return v while c` | 条件成立时跳过后续语句，先移出返回值 `v` | 仅清理除 `v` 之外剩余的未移走局部与参数责任 |
| 代数效应控制转移 | 未在当前位置恢复的效应操作 | 暂停或中止当前栈帧后续执行 | 按效应与资源协议维护存活资源的清理义务，绝不跳过析构 |

## 常见示例

### 用表达式主体解码两个字节

下面的示例展示单表达式主体 `= expr;` 的简洁写法：

~~~flurry
fn decode_word(high: u8, low: u8) -> u32 =
    high.as(u32) * 256u32 + low.as(u32);

test {
    println("{}", decode_word(1, 2));
}
~~~

输出 `258`。两个 `u8` 输入先显式扩展为 `u32`，再执行乘加计算；由于 `high <= 255` 且 `low <= 255`，输入范围保证结果至多为 `65535`，不会在 `u32` 中溢出。等号后是普通表达式，末尾分号结束整个函数定义，其调用接口与 `{ high.as(u32) * 256u32 + low.as(u32) }` 完全等价。

### 用属性指定 C ABI

下面的示例通过标准属性为函数指定 C 调用约定：

~~~flurry
^attrs.abi(.c)
fn identity(value: u32) -> u32 {
    value
}
~~~

ABI 属性 `^attrs.abi(.c)` 直接附着在 `identity` 的函数定义上：

- 可通过 `--emit attributes` 检查该属性的名称解析结果以及编译期 `Object` 求值结果。
- LLVM host 后端会为已经通过资源检查并进入具体实例图的 `^attrs.abi(.c)` 函数生成对应的 C 入口。该 C 入口在栈上建立任务上下文，正常返回时按 C ABI 交付声明结果，若发生未处理的控制转移（如未捕获效应跳转）则执行 trap。
- Flurry 代码内部依然保留该函数自身的 Flurry 函数值入口。可交付的 C 表示、任务上下文布局及控制字约定详见[效应 ABI](../algebraic-effect-and-delimited-continuation/effect-abi.md)。

### 名字绑定与源码次序

下面的示例验证具名实参不会打乱源码中的从左到右求值顺序：

~~~flurry
fn mark(value: u32) -> u32 {
    println("arg {}", value);
    value
}

fn show(.left: u32 = 0, .right: u32 = 0) {
    println("body {} {}", left, right);
}

test {
    show(.right = mark(2), .left = mark(1));
}
~~~

输出依次为：

~~~text
arg 2
arg 1
body 1 2
~~~

尽管形参声明顺序是 `left` 在前、`right` 在后，但调用点先写了 `.right = mark(2)`、后写了 `.left = mark(1)`。因此 `mark(2)` 先执行并打印 `arg 2`，`mark(1)` 后执行并打印 `arg 1`；最终值按名字分别交付给 `right`（`2`）与 `left`（`1`），函数体打印 `body 1 2`。

同样地，即使函数体没有使用某个普通参数，调用点的求值效果依然保留：

~~~flurry
fn ignore_second(first: u32, unused: u32) -> u32 {
    first
}

test {
    let out = ignore_second(mark(10), mark(20));
    println("out {}", out);
}
~~~

输出依次为 `arg 10`、`arg 20`、`out 10`。`unused` 未在函数体内被读取，但 `mark(20)` 的副作用绝不会被静默丢弃。

### 被调用表达式也先求值

被调用者本身也可以是带副作用的任意表达式，它必须先于所有实参完成求值：

~~~flurry
fn combine(first: u32, second: u32) -> u32 {
    first * 10 + second
}

fn select() -> fn(u32, u32) -> u32 {
    println("callee");
    combine
}

fn produce(value: u32) -> u32 {
    println("value {}", value);
    value
}

test {
    let result = select()(produce(3), produce(4));
    println("result {}", result);
}
~~~

输出顺序严格为 `callee`、`value 3`、`value 4`、`result 34`。

#### 花括号调用、展开输入与函数值边界

花括号调用语法中的普通输入与展开输入（`...`）完全遵循相同的求值次序，且 `callee` 不限于具名函数标识符：

~~~flurry
test {
    let result = select() { ...do { (produce(3), produce(4)) } };
    println("result {}", result);
}
~~~

此处仍先执行 `select()`，再依次执行 `produce(3)` 与 `produce(4)`，最后调用取得的函数值并输出 `result 34`。围绕动态交付的 `callee`，规范明确以下规则：

1. **复合表达式与捕获闭包**：代码块（`do { ... }`）和条件表达式（`if`、`when`、`match`）均可以作为 `callee` 交付函数值或捕获闭包；捕获闭包保留其真实运行时环境。
2. **早退短路顺序**：当 `callee` 表达式自身提前退出（错误传播、控制转移等）时，后续所有输入实参均不执行；当某个输入实参提前退出时，其后的输入实参与函数主体均不执行。
3. **函数值不恢复声明期协议**：一旦函数降级为普通函数值（如通过 `fn(u32, u32) -> u32` 类型传递），它**不会**因为编译器在实现层面恰好能追踪到其定义来源，就重新获得原函数声明的参数名、可选默认值或属性收集协议；这些参数协议的函数值载体尚未接通。

#### 运行时选择带 `comptime` 参数的候选函数

带有 `comptime` 参数的 runtime 函数同样可以由 runtime 条件（`if`、`when`、`match` 与代码块）动态选择，再在调用点统一传入 staged 实参与普通实参：

~~~flurry
fn same(comptime enabled: bool, value: bool) -> bool {
    enabled and value
}

fn opposite(comptime enabled: bool, value: bool) -> bool {
    not (enabled and value)
}

fn choose(flag: bool, value: bool) -> bool {
    let action = flag match {
        true => same,
        false => opposite,
    };
    action(true, value)
}
~~~

在此例中，`flag` 在 runtime 决定调用 `same` 还是 `opposite`，而 `true` 在物化（materialization）阶段分别绑定到两个候选实例的 `comptime enabled` 参数上。这一机制的完整规则与边界如下：

| 方面 | 规范规则 |
|---|---|
| 支持的选择构造 | 当前物化器支持 `if`、`when`、`match` 和代码块交付的具体函数目标；`match` 的 guard 保留候选顺序，arm 中还可继续嵌套 `if` 或 `match` 进一步选择目标，或先执行普通语句再交付目标 |
| Staged 实参的物化与去重 | 物化时先按源码顺序完成需要计算的 staged 实参，每个生产者仅调用一次，再以冻结的数据构造各候选实例；支持现有调用准备能够冻结的标量、`Type`、元组、结构体和枚举等输入。staged 输入也可以写成 `prepare(config)` 这类 `comptime` 计算（其中 `config` 来自外层已完成的 `comptime` 参数），同一输入不会因选择树有多个候选而重复计算 |
| 阶段隔离与失败原子性 | 物化期绝不执行 runtime 选择条件或普通实参；所需 staged 输入计算失败时，不发布任何部分参数替换；普通 runtime 值不能越阶段进入 staged 计算 |
| Runtime 执行顺序与资源边界 | runtime 仍先执行选择逻辑确定 `callee`，再只执行所选路径上的普通实参；实参块中的局部资源、拥有型闭包捕获及指向外层循环的退出均按普通调用规则处理 |
| 候选复制与清理隔离 | 复制出的各个候选路径拥有独立的局部绑定与清理边界，同时保持对外层已有变量的引用连接不变；未选中的路径绝不会构造或析构资源；候选复制失败时不发布部分代码、源码标记或身份分配 |
| 选择分支内局部资源的生命周期 | `if` / `when` 分支和 `do` 代码块均可取得局部资源、执行普通语句再返回具体函数；`match` 主语及 arm 内的局部资源在开始求值调用实参**之前**完成清理，不会被延长到被调函数执行期间。选择阶段发生 `return`、`break` 等退出时，不执行调用实参 |
| 局部 `callee` 别名与闭包捕获 | 闭包实参捕获其他调用者局部变量时，不阻止紧邻的局部 `callee` 别名（如上例的 `action`）解析；但如果闭包实参捕获、读取或改写了该 `callee` 别名本身，则仍保留其可观察绑定 |

下面补充两组对照示例，明确上述规则在边界上的合法与拒绝行为。首先，外层 `comptime` 配置驱动的 staged 实参只求值一次，且 `match` arm 内部的局部资源会在开始求值调用实参之前完成清理：

~~~flurry
comptime fn prepare(comptime invert: bool) -> bool {
    not invert
}

fn run_with_config(comptime invert: bool, flag: bool, value: bool) -> bool {
    let action = flag match {
        true => {
            -- 此处 arm 内部的局部资源在返回 same 离开该 arm 时即清理，
            -- 不会延长到下方 action(...) 的实参求值与执行期间。
            same
        },
        false => opposite,
    };
    -- prepare(invert) 在物化期仅求值一次，冻结结果复用于 same 与 opposite 两个候选实例。
    action(prepare(invert), value)
}
~~~

其次，若试图将普通 runtime 值传入上述运行时选择目标的 `comptime` 参数位置，编译器会明确拒绝该越阶段调用：

~~~flurry
-- 拒绝：runtime_enabled 是 runtime 值，不能越阶段进入 action 的 comptime enabled 参数。
fn invalid_runtime_staged(flag: bool, runtime_enabled: bool, value: bool) -> bool {
    let action = flag match {
        true => same,
        false => opposite,
    };
    action(runtime_enabled, value)
}
~~~

#### 花括号构造 vs 花括号调用、立即调用 `comptime` 函数值与 `inline` 选择

由于花括号语法 `expr { ... }` 在 Flurry 中同时用于对象构造与花括号调用，编译器必须严格依据 `callee` 的实际类型区分其语义角色，且遵循严格的跨阶段边界：

| 语法形态 | `callee` 实际类型 | 编译期与运行时语义 | 关键阶段禁令 |
|---|---|---|---|
| `Target { ... }` | `comptime` 计算交付的 `Type` | 直接作为对象构造类型消费，不先转换成 runtime 数据 | 不取消普通常量跨阶段进入 runtime 时所需的 `Splice` 检查 |
| `callee { ... }` | 普通函数值或捕获闭包 | 进入常规花括号调用准备（含位置／具名／展开／属性协议） | 函数值不恢复原声明的参数名、默认值或属性收集协议 |
| `(if c { f1 } else { f2 })(args)` | 分支交付的立即调用 `comptime` 函数值 | 分支尾值保留 `comptime` 调用阶段，仅最终结果经 `Splice` 进入 runtime | 该上下文不扩散到选择条件、模式 guard 或分支中普通语句；依赖 runtime 值的选择直接拒绝 |
| `inline if/when/match`（开放函数内） | 各分支交付的可调用值或闭包 | 定义检查验证所有分支的可调用域与选择条件阶段；实例化取得 `comptime` 输入后才选分支并交付真实闭包环境 | 未选中分支中的类型或阶段错误不得隐藏；圆括号与花括号调用使用同一规则 |

下面通过两个反例明确开放函数 `inline if` 与立即调用 `comptime` 函数值的检查边界：

~~~flurry
fn helper_bool(x: bool) -> bool { x }
fn helper_u32(x: u32) -> u32 { x }

-- 拒绝：即使调用方总是传入 flag = true，
-- 定义检查仍验证 inline if 两个分支的可调用域，
-- 分支 false 交付 fn(u32) -> u32 与实参 true (bool) 冲突，不能因未选中而隐藏错误。
fn invalid_inline_callee(comptime flag: bool) -> bool {
    let target = inline if flag { helper_bool } else { helper_u32 };
    target(true)
}
~~~

~~~flurry
comptime fn pick_const(x: u32) -> u32 { x + 1 }
comptime fn drop_const(x: u32) -> u32 { x }

-- 拒绝：runtime_cond 在编译期不可用，不能用于立即调用的 comptime 函数选择，
-- 也不能借外层圆括号或花括号提前求值该条件。
fn invalid_runtime_comptime_branch(runtime_cond: bool) -> u32 {
    (if runtime_cond { pick_const } else { drop_const })(5)
}
~~~

### 方法通过指针修改已有对象

下面的示例演示 `*self` 接收者如何就地读写对象字段：

~~~flurry
struct Counter {
    value: u32,

    fn set(*self, next: u32) {
        self.value.* = next;
    }

    fn read(*self) -> u32 {
        self.value.*
    }
}

test {
    let counter = Counter { value: 4 }
    counter.set(9);
    println("{}", counter.read());
}
~~~

输出 `9`。在 `*self` 方法中，字段投影 `self.value` 保留指针语义（类型为 `*u32`），对字段内容的实际读取或写入通过显式解引用 `.*` 完成。

### 接收者先取得，内容可以被后续实参改变

接续上面的 `Counter` 定义，观察接收者取得与后续实参修改同一对象的交互：

~~~flurry
fn change_then_supply(target: *Counter) -> u32 {
    target.value.* = 12;
    18
}

test {
    let counter = Counter { value: 4 }
    counter.set(change_then_supply(counter.ref));
    println("{}", counter.read());
}
~~~

输出 `18`。其精确执行步骤如下：

1. 首先为 `counter.set(...)` 取得接收者指针（指向 `counter`）。
2. 随后按源码顺序求值显式实参 `change_then_supply(counter.ref)`，把 `counter.value` 写入 `12` 并返回 `18`。
3. 随后进入 `set`，将 `counter.value` 写入 `18`。

这个例子表明：接收者自动适配并没有创建一个在实参求值期间冻结整个 `counter` 对象的独占借用；然而，每一步指针读写以及最终进入 `set` 时的前提，依然必须各自满足真实的内存访问契约。

### 提前返回及结果契约

下面的示例展示具名结果、`ensures` 后置条件与条件返回 `return ... while ...` 的协同工作：

~~~flurry
fn smaller(first: u32, second: u32) -> result: u32
where ensures result <= first and result <= second
{
    return first while first < second;
    second
}

test {
    println("{} {}", smaller(3, 8), smaller(9, 2));
}
~~~

输出 `3 2`。当 `first < second` 成立时（如 `smaller(3, 8)`），条件返回直接交付 `first`；当条件不成立时（如 `smaller(9, 2)`），执行流继续落到块末尾表达式 `second`。两条退出路径都必须满足 `ensures result <= first and result <= second` 这一结果契约。

相反，把具名结果 `result` 当作可赋值的局部变量来写会被拒绝：

~~~flurry
-- 拒绝：具名结果 result 仅用于结果契约引用，不自动创建局部变量槽。
fn invalid_named_result(x: u32) -> result: u32 {
    result = x + 1;
    result
}
~~~

同样，当函数存在多条退出路径时，哪怕只有其中一条提前 `return` 违反了 `ensures` 契约，整份函数定义也会被拒绝：

~~~flurry
-- 拒绝：当 first < second 时返回 second 违反了 ensures result <= first。
fn invalid_smaller(first: u32, second: u32) -> result: u32
where ensures result <= first and result <= second
{
    return second while first < second;
    first
}
~~~

对于返回 `void` 的函数，条件返回省略结果表达式写作 `return while condition;`：

~~~flurry
fn log_nonzero(value: u32) {
    return while value == 0;
    println("nonzero {}", value);
}

test {
    log_nonzero(0);
    log_nonzero(4);
}
~~~

上述测试只输出 `nonzero 4`；当 `value == 0` 时直接退出函数并执行常规退出清理，不执行后续打印语句。

### 实参准备中断

当调用准备期间的某个实参通过 `?` 发生空值传播（或通过 `!` 发生错误传播）时，后续实参与被调函数主体均不会执行：

~~~flurry
fn unavailable() -> ?u32 {
    println("stop");
    null
}

fn later() -> u32 {
    println("later");
    9
}

fn add(first: u32, second: u32) -> u32 {
    first + second
}

fn attempt() -> ?u32 {
    add(unavailable()?, later())
}

test {
    let result = attempt();
    result match {
        null => println("absent"),
        value? => println("{}", value),
    }
}
~~~

输出依次为 `stop`、`absent`。在准备 `add` 的第一个实参时，`unavailable()?` 遇到 `null` 并立即从 `attempt` 提前返回；因此 `later()` 从未求值，`add` 的主体也从未进入。

### 准备失败会清理已经取得的资源

这是一个独立的完整示例。通过 `Trace` 的 `Drop` 实现，可以清楚观察在实参准备中途失败时，先前已经构造好的非 `Copy` 资源责任在哪里结束：

~~~flurry
struct Trace {
    id: u32,
}

impl Drop for Trace {
    fn drop(*self) {
        println("drop {}", self.id.*);
    }
}

fn acquire() -> Trace {
    println("acquire");
    Trace { id: 1 }
}

fn unavailable() -> ?u32 {
    println("unavailable");
    null
}

fn submit(resource: Trace, value: u32) {
    println("submitted {}", value);
}

fn attempt() -> ?u32 {
    submit(acquire(), unavailable()?);
    1
}

test {
    attempt() match {
        null => println("cancelled"),
        value? => println("{}", value),
    }
}
~~~

输出依次为：

~~~text
acquire
unavailable
drop 1
cancelled
~~~

关键语义观察：

1. 第一个实参 `acquire()` 正常返回 `Trace { id: 1 }`，该资源暂存于调用准备区并登记清理责任。
2. 第二个实参 `unavailable()?` 触发 `null` 提前退出，导致 `submit` 根本没有被调用。
3. 退出 `attempt` 之前，调用准备区必须释放已取得的 `Trace { id: 1 }`，打印 `drop 1`。

这说明清理逻辑绝不能只放在被调函数 `submit` 的退出路径中——在参数尚未交付给 `submit` 之前，资源责任一直由调用点持有。

#### 错误行传播 `!` 共享同一准备清理模型

Flurry 的原生错误限定类型 `!E T` 与 `?T` 在调用准备中断时遵循完全一致的求值停止与资源清理规则。继续沿用上面的 `Trace` 与 `acquire`、`submit`：

~~~flurry
enum DecodeErr {
    Truncated,
    InvalidChecksum,
}

fn read_header() -> !DecodeErr u32 {
    println("header failed");
    error DecodeErr.Truncated
}

fn attempt_decode() -> !DecodeErr u32 {
    submit(acquire(), read_header()!);
    1
}

test {
    let outcome = attempt_decode();
    -- 输出依次为：acquire -> header failed -> drop 1
    -- read_header()! 传播 DecodeErr.Truncated 时，
    -- 调用准备区立即释放已取得的 Trace { id: 1 }，submit 主体不会执行。
}
~~~

无论是 `?` 空值传播还是 `!` 错误行传播，只要中断发生在调用准备期，尚未求值的实参与被调函数主体都不会运行，而先前已成功初始化的资源都会在退出当前函数前精确清理一次。

### 按值接收者 `self` 移走对象责任

与前面的 `*self` 指针方法不同，按值接收者 `self` 对非 `Copy` 类型执行所有权移动。接续上面的 `Trace` 定义：

~~~flurry
impl Trace {
    fn consume(self) -> u32 {
        println("consuming {}", self.id);
        self.id
    }
}

test {
    let t = Trace { id: 7 }
    let saved_id = t.consume();
    println("saved {}", saved_id);
}
~~~

输出依次为 `consuming 7`、`drop 7`、`saved 7`。`t` 的责任在调用 `consume` 时随 `self` 移入方法体，因此 `Trace { id: 7 }` 在 `consume` 返回时销毁，外层作用域结束时不再重复销毁 `t`。如果试图在 `t.consume()` 之后再次访问 `t`，则会被仿射移动规则静态拒绝：

~~~flurry
-- 拒绝：t 的所有权已在 t.consume() 中按值移走，不能再次使用。
fn invalid_use_after_self_move() -> u32 {
    let t = Trace { id: 7 }
    let first = t.consume();
    first + t.id
}
~~~

### 返回值移走责任，局部清理处理剩余值

接续上面 `Trace` 及其 `Drop` 实现，观察正常返回时局部资源的责任转移与剩余清理顺序：

~~~flurry
fn select_resource() -> Trace {
    let unused = Trace { id: 2 }
    let selected = Trace { id: 3 }
    return selected;
}

test {
    let result = select_resource();
    println("received {}", result.id);
}
~~~

输出依次为：

~~~text
drop 2
received 3
drop 3
~~~

在 `return selected;` 处，`selected` 的所有权先移交给返回值槽位，因此退出 `select_resource` 时只销毁未被移走的局部变量 `unused`（打印 `drop 2`）。`result` 在调用方作用域结束时再正常销毁（打印 `drop 3`）。实现绝不能在局部退出时先销毁 `selected`，再把原字节当作有效返回值交出。

同样地，函数不能返回指向即将销毁局部变量的指针：

~~~flurry
-- 拒绝：local 在函数返回时销毁，不能交出指向它的指针。
fn dangling_pointer() -> *u32 {
    let local: u32 = 42;
    local.ref
}
~~~

因为返回时刻无法交付 `local` 在函数返回后依然有效的依据，编译器与程序验证层直接拒绝该定义。

## 与 Rust / Zig / C / C++ 的关键差异

不同语言在函数实参求值次序与默认实参依赖规则上采取了不同的规范取舍：

| 机制维度 | Flurry | Rust | C / C++ |
|---|---|---|---|
| 实参求值次序 | 明确规定先求 `callee`／接收者，再按源码从左到右求显式实参各一次 | 调用操作数同样按源码从左到右求值 | C11 不规定各实参之间的求值先后；程序若需要确定顺序通常先用独立语句保存中间值 |
| 默认实参对前序参数的依赖 | 缺失的 `optional` / `implicit` 缺省计算按形参声明依赖顺序求值，允许引用前面已经取得的参数 | 不提供函数级默认实参语法 | C++ 默认实参不能以被求值的方式读取同一函数的其他参数 |
| 接收者适配与后续实参 | 接收者先取得且适配指针不冻结对象，后续实参可改写同一对象，进入主体前验证最新状态 | 方法接收者借用与实参遵循借用检查器的两阶段／独占借用规则 | 成员函数调用对象表达式在 C++17 后先于实参求值，但无语言级内存版本契约校验 |

参考规范：[Rust operand order](https://doc.rust-lang.org/reference/expressions.html#evaluation-order-of-operands)、[C11 §6.5.2.2](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)、[C++ default arguments](https://eel.is/c++draft/dcl.fct.default)。

## 运行时实现设计引导

运行时与代码生成后端应当为每一次函数调用维护一个按**实际取得次序**排列的临时值序列（调用准备帧）。每一步操作只有在其表达式正常交付值之后，才将该槽位登记为“已初始化并持有清理责任”；一旦中途发生提前退出，仅按资源清理规则反向或按约定销毁当前仍归调用者持有的已初始化槽位。

抽象执行骨架如下：

~~~text
prepare callee
for explicit input in source order:
    evaluate once
    register value and obligations
for missing input in parameter dependency order:
    evaluate supplier or default
    register value and obligations
validate and transfer prepared inputs
execute body
receive result and remaining state
~~~

从调用准备区临时量到被调函数形参的“交付”步骤是一次**原子性的责任归属变更**：

- 交付前，清理责任在调用者准备区；
- 交付后，清理责任归被调函数，调用点不得在返回后再对同一参数执行第二次销毁；
- 返回值一旦从被调函数的局部槽位移出到结果位置，该局部槽位标记为已移空，函数退出清理不得再次销毁同一资源。

不同退出时刻的责任归属与实现动作如下表所示：

| 退出位置 | 谁还持有已取得的输入 | 实现动作 |
|---|---|---|
| `callee` 求值失败 | 已经建立的外层临时量 | 不开始任何实参求值，沿当前退出边清理外层临时量 |
| 某个显式输入失败 | 调用准备持有此前成功求值的输入 | 停止后续显式实参及缺省输入，仅清理此前已取得责任 |
| 缺省供应失败 | 调用准备持有所有显式输入及此前已求得的缺省值 | 不进入函数主体，按真实初始化状态逐一清理 |
| 主体正常或提前返回 | 被调函数持有已交付参数和局部责任 | 先确立结果交付（移出返回对象），再清理剩余局部与参数责任 |

就地构造优化说明：后端可以将实参或返回值直接构造到最终参数槽位或调用方接收槽位（避免多余的字节搬移），前提是每个槽位在任意潜在退出点上的初始化状态与责任归属必须与上述抽象过程完全一致。遵循语义求值次序并不意味着必须为所有输入引入额外的值拷贝。

具体而言，就地构造（例如把某个实参表达式直接构造进调用帧的 ABI 参数槽，或把返回值直接写入调用方提供的返回槽）必须满足三条等价不变量：

1. **初始化位图精确同步**：只有当目标槽位的构造函数完整返回而未提前退出时，才把该槽位标记为“已初始化”；若构造中途发生 `?` / `!` 传播或效应跳转，该未成型槽位不得参与外层清理。
2. **提前退出不越权清理调用方目标**：若后续某个实参求值失败，前面已经就地构造在调用帧中的非 `Copy` 参数必须由调用点负责销毁，不能把未进入被调函数的脏内存留给外层。
3. **返回槽移出不可逆**：在函数体内通过 `return expr` 把结果直接就地构造进调用方返回槽时，若 `expr` 移走了局部资源，则该局部槽位立即置空；即使后续执行局部清理（例如其他局部变量的 `Drop`），也不得触碰已经移交给返回槽的对象。

| 降低策略 | 槽位位置 | 中途失败时的清理责任方 | 是否允许 |
|---|---|---|---|
| 独立准备临时量再搬移 | 调用点局部栈临时区 | 调用点按已初始化位图清理 | 允许（基准语义模型） |
| 直接就地构造到参数传递槽 | 被调函数入参帧／隐藏指针槽 | 交付进入主体前仍由调用点清理；进入后由被调函数清理 | 允许（需保持位图与责任等价） |
| 为匹配寄存器顺序重排带副作用的实参求值 | 目标平台寄存器 | — | **禁止**（破坏源码求值次序） |
| 跳过未读取普通参数的求值与清理 | 无 | — | **禁止**（除非已证明无副作用且无资源义务） |

## 编译器实现引导

1. **属性化 ABI 接入**：按[属性系统](../comptime/attribute.md)的通用规则读取 `^attrs.abi(...)` 等 ABI 属性，并将其保存为函数签名与调用降码所需的元数据，避免为特定 ABI 写死独立语法解析分支。
2. **先映射，再按源码生成执行计划**：编译一次调用时，先完成实参到形参的路由映射（位置、具名、变参、缺省槽位），再严格按照源码顺序生成调用准备执行计划。绝不能为了提前凑齐目标平台的寄存器／栈 ABI 传参顺序，而重排含有可观察副作用的源表达式；机器层面的参数排列发生在所有实参值已经求值完毕之后。
3. **准备步骤元数据**：执行计划中的每一个准备步骤至少记录六项信息：来源表达式、目标形参身份、所属阶段（`comptime` / `runtime`）、所需的接收者或类型适配、初始化与所有权状态，以及失败后的退出／清理后继边。对于 `optional` 默认表达式，还必须额外记录其定义作用域以及对前序形参的依赖列表。
4. **分层验证职责**：
   - `normalization` 阶段检查可静态确定的函数签名、阶段边界与基本调用要求；
   - `instantiation` 阶段完成具体 `comptime` 参数代入、分支选择与环境交付；
   - 资源与内存验证覆盖调用准备区、函数主体及全部退出路径；缺少显式访问契约或有效性证明时，绝不能仅凭“类型相同”替代访问证明。
5. **复杂度与验收覆盖**：在不含自定义参数协议执行的情况下，`n` 个实参的路由映射与准备计划构造均可在 `O(n)` 时间内通过已建立的参数名索引表完成（类型求解、协议执行与契约验证的复杂度另行计入）。端到端验收测试必须系统覆盖以下关键场景：

| 验收场景 | 核心测试构造 | 必须验证的语义不变量 |
|---|---|---|
| 具名实参换序 | `show(.right = mark(2), .left = mark(1))` | 副作用按源码顺序执行，值按形参名交付 |
| 实参传播与中途清理 | `submit(acquire(), unavailable()?)` 与 `!` 传播 | 中断后停止求值后续实参及主体，精确销毁此前已取得资源且不重复销毁 |
| 未使用普通参数 | `ignore_second(mark(10), mark(20))`（含 `inline` 场景） | 未被函数体读取的实参依然恰好求值一次，副作用与清理不丢失 |
| 接收者被后续实参修改 | `counter.set(change_then_supply(counter.ref))` | 接收者先取得且不冻结对象，进入主体前对变化后的最新状态检验契约 |
| 动态选择与 staged 冻结 | `match` / `if` / `inline if` 交付 `callee` 及其 `comptime` 输入 | staged 实参仅求值一次并冻结，未选分支不构造／析构资源且仍受静态检查 |
| 返回值移出与逃逸拒绝 | 返回局部非 `Copy` 资源 vs 返回局部指针或捕获局部地址的闭包 | 返回对象只清理剩余局部资源；悬空指针与悬空闭包在静态期被稳定拒绝 |

每个阶段完成后，前端生成的调用计划都应可直接对接后端代码生成与程序验证，无须后端再反向猜测源码书写顺序或默认实参依赖。
