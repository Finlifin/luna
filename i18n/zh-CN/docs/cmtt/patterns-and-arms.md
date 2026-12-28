# 模式代码与 quoted arm

**语言：** [English](../../../../docs/cmtt/patterns-and-arms.md) · 简体中文

## Intro

在 CMTT（上下文模态类型论，见 [CMTT 总览](./index.md)）的统一视角下，表达式代码与模式代码构成一对严格对偶的接口方向：

- **表达式代码** `< Γ |- T >` 是绑定消费者：它在接入时需要调用现场供给一组输入绑定 `Γ`，然后求值产生类型为 `T` 的结果；
- **模式代码** `< T -| Ψ >` 是绑定生产者：它在接入时消费一个类型为 `T` 的待匹配主语（scrutinee），并在匹配**成功**时向后续作用域交付一组全新的输出绑定 `Ψ`。

仅凭独立存在的模式代码和表达式代码，还不足以安全地把一次匹配与它的成功分支拼接起来。若只知道某段模式声称产生 `Ψ`、某段正文声称需要 `Ψ`，却缺乏“正文消耗的正是**这一次**匹配成功所交付的那份绑定”的类型级或结构级证据，就可能把上一次匹配的残留值、同名外层局部变量或另一条分支的绑定错误地拼入当前正文。

**quoted arm** 正是为了保存这份不可拆分的关联：它把一条分支规则的匹配模式、守卫条件（guard）、成功主体以及控制流边界封装为一个整体单元，从而在不破坏卫生性（hygiene）、资源线性和依赖类型一致性的前提下反复复用和组合。

### 核心生命周期与基础不变量

模式代码与 quoted arm 从构造、传递到最终接入（splice），全流程遵循以下基础不变量：

1. **构造期静态类型检查**：模式在构造 quote（`'<...>` / `'[...]<...>`）时即接受完整的类型检查，而不是推迟到最终代码展开后再报语法或类型错误。
2. **接入期新鲜化与标准管线合流**：在 runtime 位置执行 pattern splice 时，编译器为本次匹配输出的所有绑定分配全新的内部身份（freshening），随后将其直接送入标准的 FCU / `BodyIr` 模式编译管线。
3. **守卫延迟至实际匹配期**：模式附带的 guard 仅在 runtime 实际执行匹配时求值；在 comptime 或 runtime 构造 pattern quote 的动作**绝不**提前执行 guard，也不触发其中的任何副作用。
4. **标准匹配语义继承**：接入后的覆盖性（exhaustiveness）检查、失败分支跳转以及 move / `Once` / `Drop` 资源检查完全沿用普通 `match` / `let` 的既定规则，不因模式来自 quote 而获得豁免或特例。
5. **作用域双向隔离**：模式声明的输出绑定不会提前进入 subject 表达式的类型检查或求值作用域；quote 内部引入的临时或辅助名字也不会泄漏到构造现场的外层作用域。
6. **统一单洞约束**：模式 splice 与表达式 splice 共用 CMTT 单洞（single-hole）规则，确保每个代码片段的接入位置与依赖传递路径明确唯一。

### 当前实现边界

> 本节如实记录当前 `luna` 编译器在模式代码与 quoted arm 子系统中已接通的能力与尚未实现的部分。**下文所有的完整契约、正式定义与示例均按 Flurry 最终语言规范给出，不因当前阶段的实现边界而缩减或妥协。**

- **已接通的 splice 操作数形态**：目前 pattern splice 支持三类操作数——局部模式代码值、直接 pattern quote，以及下文详述的基本模式生成函数（`comptime fn`）调用。
- **默认连接与显式部分重命名**：省略输出替换表（`~<pattern>`）时，按该模式代码值声明的接口名字在当前作用域建立全新绑定；提供显式替换表（`~[port = target]<pattern>`）时，可只重命名其中一部分端口，未列出的端口仍按接口原名建立新绑定；模式代码别名保留相同的输出接口名字。
- **禁止输出合并**：替换表中出现重复的目标绑定名会被直接拒绝，编译器不会将两个输出端口合并为同一个运行时绑定。
- **尚未接通的高级能力**：与表达式代码的配对定向检查（paired directional checking）、接入时的 runtime 依赖类型重绑定（dependent-type rebinding），以及完整的 quoted arm 组合机制仍待实现。

| 能力维度 | 当前实现状态 | 规范最终要求 |
| --- | --- | --- |
| 局部模式代码 `const` / `~<p>` / `~[...]<p>` | 已接通并可执行 | 完整支持新鲜化、部分重命名与重复目标拒绝 |
| 直接 pattern quote 接入（`~<'<...>>`） | 已接通并可执行 | 从接入位置 subject 推导输入类型并执行同等检查 |
| 基础 `comptime fn` 模式生成器 | 已接通（详见下节） | 覆盖值/类型子句、契约、变参、属性与高阶模式参数 |
| 配对定向检查（`< T -\| Ψ >` 配 `< Ψ \|- U >`） | 待实现 | 先定型 `Ψ`，再在虚拟上下文 `Ψ` 下检查正文 |
| Runtime 依赖类型重绑定 | 待实现 | 每次 splice 新鲜化输出绑定时同步重写所有依赖类型 |
| 完整 quoted arm 与 open-code 规则集合 | 待实现 | 以 `Arm(Γ; T; Ψ; U)` 封装模式、守卫、主体与控制流 |

### 显式连接的可执行形态

下面的例子展示了当前已可直接执行的显式输出连接形态：同一份 `pattern` 值被先后接入两次，每次通过显式替换表将接口端口 `left` 和 `right` 分别绑定为不同的局部变量：

```flurry
fn pair_check() -> bool {
    const pattern: < (bool, bool) -| left: bool, right: bool > = '<(left, right)>;
    let ~[left = first, right = second]<pattern> = (true, false);
    let ~[left = third, right = fourth]<pattern> = (false, true);
    first and not second and not third and fourth
}
```

逐行推演：
1. `const pattern` 声明了一份匹配 `(bool, bool)` 并导出 `left: bool, right: bool` 的模式代码；构造时静态确认 `(left, right)` 的两个绑定确由成功匹配产生且类型匹配。
2. 第一次 `let ~[left = first, right = second]<pattern> = (true, false);` 为 `left`、`right` 分配全新身份并命名为 `first`（`true`）与 `second`（`false`）。
3. 第二次 `let ~[left = third, right = fourth]<pattern> = (false, true);` 再次新鲜化并命名为 `third`（`false`）与 `fourth`（`true`），与前一次的 `first`/`second` 互不干扰。
4. 最终表达式求值为 `true and true and true and true`，返回 `true`。

**拒绝示例（重复目标绑定名）**：试图在一次接入中把两个输出端口映射到同一个局部名字会被静态拒绝，因为输出端口代表两个独立初始化的运行时槽位，不能暗中覆盖或合并：

```flurry
fn duplicate_target_rejected() -> bool {
    const pattern: < (bool, bool) -| left: bool, right: bool > = '<(left, right)>;
    -- 静态拒绝：输出端口 `left` 与 `right` 不能同时映射到同一目标名 `same`
    let ~[left = same, right = same]<pattern> = (true, false);
    same
}
```

### 构造期接口检查与捕获隔离

在构造一份 pattern quote 时，编译器强制执行以下静态验证规则：

- **成功必交付与类型一致**：接口中声明的每一个公开输出端口，都必须由该模式在匹配成功路径上**必然**产生，且其推导类型与接口签名一致。对于析取模式（`or`），所有备选分支必须交付完全一致的输出集合与类型；对于嵌套 pattern splice 和模式别名（`as`），所有内部产出的绑定同样纳入统一校验。
- **构造期显式导出重命名**：通过 `'[public_name = internal_name]<...>` 可以在构造阶段把模式内部使用的绑定名映射为对外公开的接口端口名，从而解耦内部实现命名与外部稳定接口。
- **一对多导出限制**：当前实现尚不支持将同一个内部绑定同时以多个公开接口名字导出（例如 `'[a = x, b = x]<x>` 会被拒绝），以避免在 move-by-default（`Once`）语义下制造隐蔽的所有权别名歧义。
- **禁止隐式捕获外部 runtime 局部变量**：独立模式代码不能暗中捕获构造现场的外层 runtime 局部值（例如试图在独立 pattern quote 的 guard 中直接比较外层函数形参），因为独立模式代码的公开类型 `< T -| Ψ >` 不携带外部 runtime 输入上下文 `Γ`。与之相对，**模式自身解构出的数据**完全可以合法地供该模式的 guard 使用。

| 构造形态 | 构造期校验重点 | 输出接口 `Ψ` 的确定规则 | 常见拒绝情形 |
| --- | --- | --- | --- |
| 普通绑定 / 解构 `'< (a, b) >` | 校验所有子模式与输入 `T` 兼容 | 收集成功路径上全部绑定名与类型 | 缺少期望主语且无类型标注 |
| 显式导出重命名 `'[pub = inner]<inner>` | 校验 `inner` 存在且与 `pub` 类型一致 | 仅导出替换表声明的公开端口 | 一对多导出 `'[a = x, b = x]<x>` |
| 析取模式 `'< p1 or p2 >` | 逐分支校验主语类型与绑定一致性 | 各分支必须交付完全相同的名字与类型集合 | 任一分支遗漏端口或端口类型不一致 |
| 模式别名 `'< pat as whole >` | 校验内层模式与外层别名的所有权/视图合法性 | 合并外层别名与内层绑定（无重名冲突） | 别名与内部绑定重名冲突 |
| 嵌套模式接入 `'< (~<p>, rest) >` | 遵循单洞规则，保留 `p` 的 pattern-code evidence | 合并 `p` 交付的端口与外层其余绑定 | 端口重名或跨阶段接入 |
| 带守卫模式 `'< x if cond >` | 守卫只可读模式自身解构绑定与冻结编译期常量 | 守卫不新增导出端口，也不提前执行 | 守卫引用外层 runtime 局部或越界控制流 |

```flurry
-- 合法：模式自身解构出的 `x` 与 `y` 可直接进入 guard
fn valid_internal_guard() -> bool {
    const eq_pair: < (u32, u32) -| x: u32, y: u32 > = '<(x, y) if x == y>;
    (7u32, 7u32) match {
        ~<eq_pair> => x == y,
        _ => false,
    }
}

-- 拒绝：独立模式代码暗中捕获外层 runtime 形参 `limit`
fn rejected_hidden_runtime_capture(limit: u32) -> bool {
    -- 静态拒绝：`< u32 -| x: u32 >` 的接口未声明对 `limit` 的输入依赖
    const bad: < u32 -| x: u32 > = '<x if x > limit>;
    10u32 match {
        ~<bad> => x > 0u32,
        _ => false,
    }
}

-- 合法：析取模式的所有分支均导出同名同类型的 `v: u32`
fn valid_or_pattern() -> u32 {
    const either: < (bool, u32) -| v: u32 > = '<(true, v) or (false, v)>;
    let ~<either> = (false, 9u32);
    v
}
```

### 默认连接、部分重命名、遮蔽隔离与失败路径可见性

pattern splice 提供的所有输出连接形式都严格遵循“创建全新绑定”的卫生原则：

| 接入写法 | 产生的绑定 | 与外层同名绑定的关系 | 合法性 |
| --- | --- | --- | --- |
| `let ~<pattern> = (true, false);` | `left`, `right` | 遮蔽外层同名绑定，不覆写原存储 | 合法 |
| `let ~[left = first]<pattern> = (true, false);` | `first`, `right` | `left` 改名为 `first`，`right` 保留接口名 | 合法 |
| `let ~[left = first, right = second]<pattern> = (true, false);` | `first`, `second` | 全部显式重命名，均建立全新身份 | 合法 |
| `let ~[left = right]<pattern> = (true, false);` | — | 与未重命名的默认端口 `right` 冲突 | 静态拒绝 |
| `let ~[left = x, right = x]<pattern> = (true, false);` | — | 显式目标名重复 | 静态拒绝 |

遮蔽与身份隔离的关键边界体现在三个方面：

1. **遮蔽不覆写**：如果外层作用域已经存在名为 `left` 的 `let` 或 `var` 绑定，执行 `let ~<pattern> = (true, false);` 会在当前作用域引入一个新的局部绑定 `left` 来遮蔽外层名字，而**绝不会**把外层 `left` 当作本次匹配的赋值写入目标；一旦离开当前内部块，后续代码读到的仍是原来的外层绑定。
2. **既有表达式 quote 的身份不受干扰**：如果在本次 pattern splice 之前已经构造了捕获外层 `left` 的表达式 quote（例如 `const saved = '(left);`），后续在子作用域通过 `~<pattern>` 引入的同名新 `left` 不会劫持 `saved` 内部已经绑定的原始身份。
3. **失败路径不可见**：在 `match` 的后续候选臂中，以及 `let ~<pattern> = expr else { ... };` 的失败分支中，本次匹配尚未成功交付的输出名字处于完全不可见状态；若外层存在同名绑定，失败分支看到的仍是外层绑定。

```flurry
fn shadowing_and_hygiene_isolation() -> bool {
    let left = true;
    const saved = '(left);
    const pattern: < (bool, bool) -| left: bool, right: bool > = '<(left, right)>;
    let inner_result = do {
        -- 默认连接新建遮蔽绑定 `left` = false 与 `right` = true
        let ~<pattern> = (false, true);
        -- `~<saved>` 仍读取外层原始 `left`（true），而局部 `left` 为 false
        ~<saved> and not left and right
    };
    -- 离开块后，外层 `left` 依然保持 true
    inner_result and left
}
```

### 直接 pattern quote 与主语类型推导

当 pattern quote 直接出现在 splice 位置时，无需先声明独立的 `const` 绑定，编译器会从接入位置的主语（scrutinee）自动取得模式的输入类型 `T`：

- **无 quote 替换表**：`let ~<'<(left, right)>> = (true, false);` 中，主语 `(true, false)` 提供输入类型 `(bool, bool)`，模式体中的成功绑定 `left: bool, right: bool` 直接形成推导出的输出接口。
- **带 quote 替换表**：`let ~<'[flag = value]<value>> = true;` 中，主语 `true` 提供输入类型 `bool`，而 quote 替换表 `[flag = value]` 明确指定公开输出端口为 `flag`（内部绑定 `value` 被重命名后对外交付 `flag: bool`）。
- **检查等价性**：直接 pattern quote 接入与“先声明显式类型的模式 `const` 再 splice”经过完全相同的类型检查、捕获检查和绑定新鲜化流程，没有任何检查捷径。
- **独立 `const` 仍需显式接口**：如果一份模式代码被绑定到没有预期主语上下文的独立 `const` 声明上（例如 `const p = '<(left, right)>;`），编译器无从推导其输入类型 `T`，此时必须显式标注上下文模式类型 `< T -| Ψ >`。

### 阶段纪律与控制流边界

模式代码同时遵守严格的**执行阶段纪律**（stage discipline）与**控制流边界隔离**（control boundary isolation）：

1. **阶段一致性**：表达式 splice 与模式 splice 共用同一套阶段检查规则——quoted runtime 代码**只能在 runtime 位置接入**。`comptime` 函数主体、`comptime` 回调以及任何必需的 comptime 求值上下文都不能直接执行面向 runtime 的模式 splice（去匹配一个 comptime 值）。相对地，在另一份 quote 主体内部通过 splice 组合“将来在 runtime 执行的更大模式或表达式”，则属于代码构造期的组合，遵守正常的单洞规则。
2. **控制流边界隔离**：无论是 pattern quote 还是 expression quote，在构造时都会建立完全独立的控制边界：
   - guard 中出现的 `return`、`break` 或 `continue` **不能**跨越 quote 边界去引用构造现场的外层函数或外层循环，包括尚处于返回类型推导过程中的外层 lambda；
   - quote 内部自己声明的嵌套函数、闭包或循环块各自拥有合法的内部控制目标，`break`/`continue`/`return` 可以正常作用于这些内部目标；
   - 构造期检查一旦结束，编译器必须完整恢复外层的返回类型推导状态、活动循环标签栈与闭包捕获环境；检查一份代码值（即便其中包含复杂的控制结构或推导失败）绝不能污染或改变外层后续语句的语义。

```flurry
-- 拒绝：guard 中的 `break` 试图跳出构造现场的外层循环
fn rejected_cross_boundary_break() -> bool {
    var ok = false;
    while not ok {
        -- 静态拒绝：pattern quote 建立了独立控制边界，guard 内不可 `break` 外层循环
        const bad: < bool -| v: bool > = '<v if do { break; true }>;
        ok = true;
    }
    ok
}

-- 合法：guard 内部的自包含循环可以正常使用 `break`
fn valid_internal_loop_in_guard() -> bool {
    const p: < u8 -| v: u8 > = '<v if do {
        var i = 0u8;
        while i < v {
            if i == 3u8 { break; }
            i += 1u8;
        }
        i == 3u8
    }>;
    5u8 match {
        ~<p> => v == 5u8,
        _ => false,
    }
}
```

---

### 模式生成函数的初步实现

在静态固定模式之外，Flurry 允许通过显式 `comptime fn` 编写**模式生成函数**（pattern generator）：在编译期根据配置数据、类型参数、值子句或其它模式代码，程序化地构造并组合出符合固定上下文接口的模式代码。

#### 基础生成器、定义期分支检查与调用帧隔离

显式 `comptime fn` 可以声明固定的模式代码返回接口，接收位置数据参数，在函数体内使用局部数据绑定、`if` 与 `match` 选择不同的模式，也可以将任务转调给另一个模式生成器：

```flurry
comptime fn choose(enabled: bool) -> < bool -| flag: bool > {
    if enabled { '<true as flag> } else { '<false as flag> }
}

comptime fn forward(enabled: bool) -> < bool -| flag: bool > {
    choose(enabled)
}

fn selected_pattern() -> bool {
    const pattern = forward(true);
    true match {
        ~<pattern> => flag,
        _ => false,
    }
}
```

模式生成函数的静态检查与编译期求值遵循以下契约：

- **全分支定义期检查**：生成器中的每一个分支都在定义阶段针对相同的输入类型 `T` 与成功输出接口 `Ψ` 接受完整检查，即便该函数在当前包中从未被调用。不能把错误藏在“恰好未被选中的分支”里。
- **惰性分支执行与阶段屏蔽**：实际编译期调用只求值被选中的那条控制流分支；普通数据表达式沿用现有 comptime 求值器，且严禁读取调用者所在函数的 runtime 实参。
- **隔离调用帧与预算控制**：模式生成调用复用隔离的生成器调用帧（generator frame）；递归构造与模板复制均受构造预算（budget）约束以防编译期无限展开；模式生成函数纯粹服务于编译期代码生成，**不产生**任何 runtime 可调用入口。
- **当前支持与拒绝边界**：当前基础路径已支持位置及具名可选的数据与模式代码输入、局部数据绑定、块尾结果、显式 `return`、完整 `if`/`else`、带守卫和解构的 `match` 以及生成器转调。对于基础生成器调用路径中尚未接通的形式（如早期未接通的方法形态、具名代码结果、模式代码的变参集合），编译器会给出明确拒绝诊断（注：下文各小节亦分别详述值引用 `self` 状态方法与 trait 代码方法的接口契约；模式代码变参集合与展开输入仍待接通）。
- **声明期输出名字预收集**：编译器的声明扫描阶段会预先收集返回模式接口的函数的输出端口名字，因此模块级前向调用、跨文件导入以及再导出完全不依赖 HIR 降低顺序；泛型调用与局部代码别名均完整保留这些输出名字。需要注意的是，预收集仅提前建立名字集合，实际的模式结构、主语类型与各个输出端口类型依然必须完整通过后续的 elaboration 检查。

#### 不可变值子句与默认实参推导

模式生成器支持 `where` 中的不可变值子句，并可自由与 `Type` 子句和普通数据参数混用。值子句在 comptime 调用期接收已完成（completed）的编译期值，供生成器主体分支选择、构造判别条件或参与契约检查。值参数的领域类型可以依赖声明在其前面的 `Type` 参数，也可以是编译器已支持的不可变 nominal 聚合类型（如只含不可变标量字段的 `struct` 或 `enum`）；而指向活动可变存储的指针等非冻结载体绝不能成为值子句的实参。

```flurry
comptime fn invert(flag: bool) -> bool { not flag }

comptime fn configured_pattern()
    -> < bool -| value: bool >
    where .enabled: bool = true,
          .wanted: bool = invert(enabled),
          ensures wanted != enabled
{
    '<value if value == wanted>
}

fn selected_value_pattern() -> bool {
    const p = configured_pattern<.enabled = false>();
    true match { ~<p> => value, _ => false }
}
```

值子句默认表达式与推导遵循以下规则：

1. **前向引用与计算**：默认值可以调用其它 `comptime` 函数并引用声明在它之前的子句（例如 `.wanted` 调用 `invert(enabled)`）。
2. **依赖等待与补全**：如果某个值默认值依赖于尚未完成推导的类型证据，求值会等待对应类型推导完成，再计算出值结果并继续供给后续的值默认或类型默认子句。
3. **覆盖跳过与定义必检**：调用点显式提供 `.enabled = false` 会跳过该参数的默认表达式求值（不产生多余计算或契约动作），但定义期静态检查依然会验证所有默认表达式的类型与阶段合法性。
4. **名义索引反推与不透明头边界**：普通调用参数与结果 subject 可以为已注册的 nominal 索引提供反向推导证据；但是，对于不透明的 normal-form 函数头（见 [纯性与范式](../comptime/purity-and-normal-form.md)），类型系统不存在可逆性展开规则，因此在使用这类头作为索引时，调用者仍可能需要显式提供值实参，而不能指望编译器展开函数体来反推出它们。
5. **契约与冻结边界**：值子句会进入生成调用的程序契约环境，相关前置/后置谓词继续走程序验证路径。然而，在所构造的模式中捕获数据仍然必须满足冻结条件——实参来自值子句这一事实**不会**让数据绕过 comptime-to-runtime 的阶段边界。

#### 生成器数据契约（`requires` / `ensures` / `'old`）

模式生成器的数据参数可以附加 `requires`（前置条件）与 `ensures`（后置条件）程序契约，用于在代码生成阶段捕获配置错误、保证构造出的模式满足不变量：

```flurry
comptime fn checked_binding(allowed: bool, .copy: bool = allowed)
    -> < T -| value: T >
    where T, requires allowed, ensures copy and allowed == allowed'old
{
    return '<value>;
}

fn checked_pattern() -> bool {
    let ~<checked_binding(true)> = true;
    value
}
```

契约检查的时序与语义边界如下：

| 检查阶段 | 检查内容 | 特殊边界规则 |
| --- | --- | --- |
| **定义期** | 检查所有 `requires` / `ensures` 谓词的类型正确性与阶段合法性 | 不在未知抽象数据上提前执行谓词 |
| **调用入口** | 在所有显式实参与默认实参求值完成后，记录 `'old` 入口数据快照并求值 `requires` | 失败即在编译期中止生成调用并报错 |
| **调用退出** | 在生成器主体返回模式代码之后求值 `ensures`（可引用 `'old`） | 显式提前 `return` **不会**绕过 `ensures`；发散主体无退出点，不执行 `ensures` |
| **逻辑分工** | 程序值谓词复用程序验证（Program Verification）与 comptime 求值路径 | 类型级命题仍由类型约束系统（PTC）独立处理 |

**关键范围边界**：在上面的 `checked_binding` 中，`value` 是所生成的模式在将来 runtime 匹配成功时才诞生的输出绑定，因此 `value` **不能**作为生成器入口 `requires` 或退出 `ensures` 的谓词输入。生成器上的程序契约约束的是**本次生成调用接收到的编译期数据**，而不是将来等待匹配的 runtime 值。若需约束 runtime 匹配值，应将其写入模式的 guard 或目标 runtime 函数的契约中。

#### `Type` 子句、默认类型、Trait 约束与双向类型推导

模式生成器完整支持 `where` 中的 `Type` 子句、`Type` 子句默认值以及声明上的 trait bound（`T :- Trait`）。

**Type 默认值规则**：
- 沿用普通函数的类型实参补全规则：允许引用声明在前的类型参数，静态拒绝引用自身或声明在后的参数；
- 默认值在类型推导完成后才执行补全，调用处的显式具名类型实参可以覆盖默认值；
- 默认类型表达式严格保持 normal-form 头不展开；
- 即使函数从未被调用，定义期检查依然验证所有默认类型表达式的合法性。

```flurry
comptime fn default_binding(input: T)
    -> < U -| value: U > where T, .U: Type = T
{
    '<value>
}

fn default_pattern() -> bool {
    const p = default_binding(true);
    let ~<p> = true;
    value
}
```

**显式类型应用与从已完成实参推导**：调用者既可以显式提供类型实参（如 `binding_pattern<bool>()`），也可以让编译器从已完成的数据实参或模式代码实参自动推导出 subject 与输出类型：

```flurry
comptime fn binding_pattern() -> < T -| value: T > where T {
    '<value>
}

comptime fn pair_pattern(p: < T -| value: T >)
    -> < (T, bool) -| value: T, flag: bool > where T {
    '<(~<p>, flag)>
}

fn use_generic_pattern() -> bool {
    const base = binding_pattern<bool>();
    const pair = pair_pattern(base);
    let ~<pair> = (true, false);
    value and not flag
}
```

**范式头保真与上下文证据来源**：
1. 生成器内部的类型替换与调用处的类型应用检查完全复用标准泛型规则：所有 trait bound 必须满足，normal-form 的函数头保持不展开（绝不能因为某个 `pure comptime fn Identity<T> -> Type` 的函数体返回 `T`，就把 `Identity<bool>` 与 `bool` 视为同一类型，见 [类型身份](../type/type-identity.md)）。
2. 除了调用实参外，类型推导还会收集三类**结果上下文证据**：
   - 直接 splice 位置的主语类型（例如 `let ~<binding_pattern()> = true;` 无需显式写 `<bool>`，即可由主语 `true` 推出 `T = bool`；元组、结构体等复合主语同样逐层参与推导）；
   - 显式标注的局部模式绑定接口（例如 `const p: < u8 -| value: u8 > = binding_pattern();`）；
   - 外层模式生成器的期望返回接口。
3. **一致性与提前上下文传递**：显式提供的类型实参必须与已知主语相容，且在所有推导完成后仍须验证全部 trait bound。更为关键的是，这些 subject 上下文会在**检查数据实参之前**参与推导——因此，当模式主语已知为 `u8`，且生成器的数据参数与主语共用同一个类型变量 `T` 时，调用处传入的无后缀整数字面量可以自动获得 `u8` 目标类型。同一规则覆盖变参元素、展开包以及属性字段；它绝不扩大整数类型的合法取值范围，也不绕过显式类型实参或 trait bound 的一致性检查。提前完成的类型默认值也会在后续实参检查中直接复用。

**实参间类型证据探测与源码求值顺序分离**：

在一个包含多个实参的生成器调用中，实参之间同样可以相互贡献类型证据。编译器采用**两阶段策略**：先静态探测所有已知的数据类型及已有模式代码的接口以收敛类型变量，再严格按照源码从左到右的顺序执行各个实参。这意味着排在后面的已知类型可以约束排在前面的未定型字面量：

```flurry
comptime fn known_number() -> u8 { 42 }

comptime fn choose_numeric(first: T, second: T)
    -> < bool -| value: bool > where T
{
    '<value>
}

fn inferred_numeric_pattern() -> bool {
    const p = choose_numeric(17, known_number());
    let ~<p> = true;
    value
}
```

在 `choose_numeric(17, known_number())` 中：
1. **探测阶段**：编译器先查看 `known_number` 的返回签名 `u8`，确定类型参数 `T = u8`，随后用目标类型 `u8` 检查第一个实参 `17`（若把 `17` 改为超出 `u8` 范围的 `256`，必在此阶段静态拒绝）。
2. **求值阶段**：真正执行 comptime 求值时，依然先求值第一个实参 `17`，再调用 `known_number()`。探测阶段**绝不**提前调用包生产者（packet producer）或回调函数，也不提前触发任何实参副作用。
3. 变参中的已知类型元素同样可以提供部分 tuple 上下文，最终所有实参和完整接口都必须接受完整校验。
4. 如果一次调用既没有任何实参证据，又没有任何结果上下文证据，且声明未提供可用默认值，编译器会拒绝该调用并要求显式提供类型实参。

#### 双向推导与范式头保真顺序表

在解析一次泛型模式生成器调用时，编译器按固定顺序收集证据并执行一致性校验：

| 阶段顺序 | 证据来源 / 动作 | 是否执行实参求值或回调 | 核心约束 |
| --- | --- | --- | --- |
| 1 | 显式类型与值子句实参（`<bool, .enabled = false>`） | 仅求值显式子句常量 | 必须与后续主语和实参类型相容 |
| 2 | 结果上下文（直接 splice 主语、局部标注接口、外层返回接口） | 否 | 在检查数据实参之前参与，可向字面量提供目标数值类型 |
| 3 | 实参间静态探测（已知数据返回签名、已有模式代码接口、变参已知元素） | 否（不调用包生产者或回调） | 仅用于收敛类型变量，不提前触发副作用 |
| 4 | 补全依赖的 `Type` 与值默认子句 | 仅求值未被覆盖的默认子句 | 严禁展开 normal-form 函数头；提前完成的默认值在后续检查中复用 |
| 5 | 按源码顺序检查并求值全部实参、校验 trait bound 与 `requires` | 是（严格按源码从左到右） | 数值目标类型不扩大取值范围，越界字面量静态拒绝 |

下面的反例展示了两类常见拒绝情形——数值目标类型越界与不透明 normal-form 头的非展开边界：

```flurry
pure comptime fn Identity<T: Type> -> Type { T }

-- 拒绝 1：反向推导出的目标类型 `u8` 不会扩大范围，256 越界拒绝
fn rejected_numeric_overflow() -> bool {
    -- 静态拒绝：由 `known_number()` 推出 T = u8，字面量 256 超出 u8 范围
    const p = choose_numeric(256, known_number());
    let ~<p> = true;
    value
}

-- 拒绝 2：normal-form 头不展开，Identity<bool> 不能等同于 bool
fn rejected_nf_head_unfold() -> bool {
    const p = binding_pattern<Identity<bool>>();
    -- 静态拒绝：主语类型为 bool，与模式输入类型 Identity<bool> 不相等
    let ~<p> = true;
    value
}
```

#### 具名可选参数、Tuple 展开包、数据变参与属性记录变参

模式生成器完整接入了 Flurry 的参数路由体系（见 [函数参数](../functions/parameters.md)），支持以下四类高级参数机制：

##### 1. 具名可选参数与跨参数默认值

模式生成器的具名可选参数既可以是数据参数，也可以是模式代码参数，且后面的默认值可以引用前面已绑定的数据或模式参数：

```flurry
comptime fn choose_pattern(
    first: bool,
    .second: bool = first,
    .pattern: < bool -| value: bool > = '<value if value == second>,
) -> < bool -| value: bool > {
    pattern
}
```

##### 2. Tuple 数据包展开（`...packet`）

调用侧支持使用 `...packet` 将一个 tuple 数据包按位置分发到被调生成器的固定参数入口，并可与普通位置实参、具名实参混用：

```flurry
comptime fn settings() -> Tuple<bool, bool> { (true, false) }

comptime fn selected(first: bool, second: bool, .enabled: bool = true)
    -> < bool -| value: bool >
{
    '<value if value == (enabled and first and not second)>
}

fn expanded_pattern() -> bool {
    const p = selected(...settings());
    true match { ~<p> => value, _ => false }
}
```

展开包的精确语义边界：
- **单次有序求值**：包生产者表达式按其在源码中出现的位置**只执行一次**；即便展开的是一个空 tuple `()`，该生产者表达式的这一次执行依然保留（不会因零元素而被静默消去）。
- **字面量检查与泛型推导**：已知的目标参数类型可用于校验包内字面量；包内元素的类型参与泛型推导；展开完成后未覆盖的可选缺省入口随后按声明顺序补全。
- **数据证据与模式代码证据不可混淆**：直接写在调用处的 tuple 字面量语法，其各个字段作为独立实参处理，因此允许包含模式代码实参；但经由普通数据求值器返回的数据包**不能**伪装成模式代码证据传给模式参数槽位。
- **静态拒绝项**：展开非 tuple 类型、展开后参数宽度不匹配、与显式位置/具名实参重复供应同一参数，以及传入 runtime 阶段的包生产者，均会被静态拒绝。声明侧的数据变参收集入口已支持 tuple 集合，模式代码集合仍待接通。

##### 3. 数据变参收集（`...items`）

声明侧使用 `...items` 将调用处剩余的位置实参收集为一个 tuple 输入。变参可以声明为固定 tuple 类型（如 `Tuple<bool, bool>`），也可以用 `Type` 参数接收推导出的完整 tuple 类型；空实参序列也会合法地收集为一个空 tuple 输入。

```flurry
comptime fn collected(...items: Tuple<bool, bool>, .copy: Tuple<bool, bool> = items)
    -> < bool -| value: bool >
{
    let (first, second) = copy;
    let wanted = first and not second;
    '<value if value == wanted>
}

fn collected_pattern() -> bool {
    const p = collected(true, false);
    true match { ~<p> => value, _ => false }
}
```

数据变参收集的关键细则：
- 固定 tuple 入口为每个位置实参提供逐项类型检查上下文；
- 后续的默认参数（如 `.copy = items`）可以直接引用已经完成的收集结果；
- 调用侧也可以通过具名形式 `.items = packet` 一次性供应整个集合，此时禁止在同一调用中再以位置实参重复供应其中元素；
- 当环境中已注册集中绑定的 `Tuple` 构造器时，收集结果严格保留该 normal-form 头；
- 收集动作本身**不改变**实参求值顺序：散布在具名实参之间的各个位置元素依然在各自的源码位置依次求值，全部完成后才组装为一个 tuple 输入；含活动对象引用的集合在收集与组装过程中继续保留其既有对象身份。

##### 4. 属性调用与 Record 变参收集（`{ name: value, ... }`）

属性调用语法把 `{ name: value, ... }` 中的具名字段收集到被调生成器中唯一可用的 record 变参入口：

```flurry
pure comptime fn schema(...fields: T) -> T where T { fields }

const OPTIONS = schema { enabled: true };
typealias Options = OPTIONS'type;

comptime fn configured(...options: Options) -> < bool -| value: bool > {
    let enabled = options.enabled;
    '<value if value == enabled>
}

fn configured_pattern() -> bool {
    const p = configured { enabled: true };
    true match { ~<p> => value, _ => false }
}
```

属性调用的关键约束：
- **显式类型优先定槽**：若调用带显式类型实参，编译器先确定各个入口的类型，从而允许**同一次调用**同时把位置参数收集到 tuple 变参、把属性字段收集到 record 变参；
- **独立有序求值**：属性字段各自按源码位置独立求值，绝不会因为最终要组装进同一个 record 而跨越夹在中间的普通数据实参或代码实参；
- **严格字段核对**：固定 record 类型提供逐字段检查上下文；重复字段、未知字段、缺失必需字段以及多个候选 record 入口造成的歧义都会被静态拒绝；
- **推导与阶段保持**：属性集合同样参与泛型类型推导并可供后续默认参数引用；但整个调用的结果依然是 comptime 模式代码——使用属性调用语法不会把普通 comptime record 自动提升为 runtime 值。

| 参数机制 | 实参求值顺序 | 是否参与泛型推导 | 是否支持模式代码元素 | 典型拒绝条件 |
| --- | --- | --- | --- | --- |
| 具名可选 `.p: T = d` | 显式实参按源码顺序；缺省项按声明顺序 | 是 | 是（模式默认与模式覆盖） | 重复供应、未知具名、默认值后向引用 |
| 展开包 `...packet` | 包生产者按源码位置仅求值一次 | 是 | 仅直接 tuple 语法可含模式实参 | 非 tuple、宽度不匹配、runtime 包生产者 |
| 数据变参 `...items` | 散布元素在各自源码位置求值后组装 | 是 | 否（模式变参集合待接通） | 与 `.items = packet` 混用重复供应 |
| 属性收集 `{ k: v }` | 字段按源码位置独立求值后组装 | 是 | 否（仅 record 数据字段） | 重复/未知/缺失字段、歧义 record 入口 |

#### Comptime 可变状态、值引用 `self`、回调与分段快照

模式生成器的数据参数与值引用接收者（`self`）允许在**单次 comptime 调用生命周期内**更新编译期数据状态，并可接收来自同包的合法 comptime 回调。

遵循 Flurry 的 comptime 无指针语义，comptime 阶段**不使用指针、`.ref` 或 `.*`**；直接传参、值引用 `self`、默认参数、生成器转调以及展开包全部遵循统一的值与值引用语义。入口与退出契约同样可以读取这些数据。然而，最终构造出的模式代码只能捕获**可冻结的纯数据**，严禁将 runtime 指针或不合法的回调捕获偷偷带入 runtime 代码中。

```flurry
struct State { flag: bool }

impl State {
    comptime fn remember(self) -> < bool -| value: bool > {
        let wanted = self.flag;
        self.flag = not wanted;
        '<value if value == wanted>
    }
}
```

在 `remember` 的执行与检查过程中，体现出两条核心规则：

1. **读取冻结与后续修改隔离**：`remember` 先把当前 `self.flag` 读取到不可变局部绑定 `wanted` 中，随后通过值引用 `self` 翻转调用者的 `self.flag`。返回的模式 `'<value if value == wanted>` 捕获并冻结的是读取时刻得到的 `bool` 值，后续对 `self.flag` 的修改不会反过来改变已生成模式的判别条件。相反，如果试图在 pattern quote 的 guard 中直接引用尚未冻结的可变接收者 `self` 或非法 comptime 状态，编译器会直接拒绝。
2. **分段快照与事实失效**：当生成器按段执行编译期数据计算时，在每一段入口处会在预算约束内检查当前可读取的标量与结构体快照，使后续运算能够看到本次 invocation 的最新数值。每一次写入操作和子调用都会按照程序验证层的规则使旧事实失效，绝不把前一段成立的条件无条件沿用到下一段。同时，读取快照本身**不授予** `Copy` 能力或所有权。
3. **实参与 `implicit` 路由边界**：在所有调用形态下，显式实参按源码顺序求值，随后按声明顺序填入缺省值；只有声明在前的参数对后续默认表达式可见；显式覆盖跳过对应默认值的执行，但定义检查仍验证所有默认表达式。`implicit` 参数当前支持显式具名供应，尚不自动寻找作用域供应者。缺少必需输入、重复供应或未知具名入口一律拒绝。

#### 局部模式绑定、控制流语句、`var` 重赋值与条件构造

模式生成器内部不仅能操作编译期数据，还能把模式代码本身保存在局部变量中、跨控制流选择与组合。

##### 1. 局部 `const` 模式绑定与别名

生成器内部可用局部 `const` 保存模式代码、建立别名并作为结果返回。规则非常清晰：**绑定直接 pattern quote 的局部声明需要显式标注模式接口，而接收生成器调用结果或已有代码别名的局部声明可以直接继承接口**：

```flurry
comptime fn cached_matching(expected: bool) -> < bool -| value: bool > {
    const pattern: < bool -| value: bool > = '<value if value == expected>;
    const alias = pattern;
    alias
}
```

这些局部模式代码值纯粹存在于编译期，**绝不进入运行时存储**；分支内部声明的代码绑定遵循常规词法作用域；返回的代码完整保留自身接口与已完成（或抽象证据）的内容。同样地，返回表达式代码的生成器也可以在内部绑定局部模式代码并将其 splice 到所构造的 runtime 表达式 quote 中——当局部模式仍依赖未决抽象数据时，它以接口证据参与定义期检查。

##### 2. 完整语句控制流与预算边界

模式生成器复用与表达式生成器完全相同的语句级控制流，支持数据赋值、结构体字段写入、`while` 循环、已支持的 `inline` 范围循环、`break` / `continue`、带标签的循环转移，以及分支内的提前 `return`。生成器可以先通过循环迭代普通编译期数据，再依据最终状态构造模式代码：

```flurry
comptime fn parity_pattern(count: u8) -> < bool -| value: bool > {
    var remaining = count;
    var expected = true;
    while remaining > 0u8 {
        remaining -= 1u8;
        expected = not expected;
    }
    '<value if value == expected>
}
```

控制流静态检查的关键边界：
- **静态全覆盖但不模拟执行**：定义期检查会遍历循环体及不可达语句，核对每一处 `return` 的模式接口是否匹配签名，但不在定义期真正执行循环。
- **有限出口完备性与无限循环**：所有可达的有限退出路径都必须返回符合接口的模式代码；语法上不退出的无限循环可以通过定义期检查，但在实际编译期调用时仍受构造预算限制。
- **共同接口保守合并**：当函数存在多条可能返回不同模式代码的路径时，定义检查只合并出它们的共同接口证据，**绝不**拿第一条路径的模式去推断整体覆盖性或不可反驳性。
- **`let ... else` 提前返回**：在数据解构的 `let ... else` 中，失败分支可以提前 `return` 一份模式代码，而成功解构出的绑定仅对后续成功路径可见。

##### 3. 生成器内部的 `var` 模式代码变量

在生成器内部，不仅可以用 `const`，还可以用 `var` 保存并按条件替换模式代码。每次整值重赋值必须保持相同的 subject 类型与成功输出接口，右侧来源可以是直接 quote、其它代码绑定或另一生成器调用的结果；而此前基于该 `var` 建立的 `const` 别名冻结了创建那一刻的代码值，**不会**跟随 `var` 后续的写入而变化：

```flurry
comptime fn selected_pattern(flag: bool) -> < bool -| value: bool > {
    var pattern: < bool -| value: bool > = '<false as value>;
    if flag { pattern = '<true as value>; }
    pattern
}
```

`var` 模式变量的语义边界：
- **调用期**：实际执行仅保留沿本次执行路径真正发生的写入结果。
- **定义期保守性**：一旦定义检查遇到对模式 `var` 的候选写入，便保守地仅保留其接口证据，绝不以某一条候选写入（例如初始值是不可反驳模式）来证明该变量最终一定不可反驳；它可以继续参与后续 pattern quote 和表达式 quote 的接口检查，但不能被当作已完成的静态匹配行为。
- **Runtime 位置限制**：在普通 runtime 函数作用域内声明模式代码仍必须使用 `const`，不允许声明 runtime `var` 来承载编译期模式代码。

下例直观展示 `const` 别名冻结快照与 `var` 后续重赋值的隔离效果，并汇总三类局部模式绑定的差异：

```flurry
comptime fn alias_snapshot_isolation(flag: bool) -> < bool -| value: bool > {
    var current: < bool -| value: bool > = '<false as value>;
    const frozen_initial = current;
    if flag {
        current = '<true as value>;
    }
    -- 当 flag 为 false 时返回冻结的初始模式；`frozen_initial` 不受 `current` 重赋值影响
    if flag { current } else { frozen_initial }
}
```

| 绑定形式 | 允许出现的作用域 | 直接 quote 是否需要接口标注 | 可否整值重赋值 | 定义期证据策略 |
| --- | --- | --- | --- | --- |
| `const p: < T -\| Ψ > = '<...>;` | runtime 函数 / `comptime fn` | 是（独立声明无主语时必需） | 否 | 保留已检查模式或接口证据 |
| `const a = existing_or_call;` | runtime 函数 / `comptime fn` | 否（继承右侧接口） | 否 | 冻结创建时刻的代码值与接口 |
| `var p: < T -\| Ψ > = ...;` | 仅 `comptime fn` 生成器内 | 条件/直接 quote 初始化需要 | 是（须保持相同接口） | 遇到写入后保守退回接口证据 |

##### 4. 条件表达式构造（`if` / `match` / `when` / 块表达式）

在三类拥有已知期望模式接口的位置——带显式接口的局部模式绑定、已有 `var` 模式变量的赋值右侧、以及模式代码参数的实参位置——均可直接使用 `if`、`match`、`when` 或块表达式构造模式代码。期望接口分别来自声明标注、变量既有接口与被调参数接口：

```flurry
comptime fn conditional_pattern(flag: bool) -> < bool -| value: bool > {
    var pattern: < bool -| value: bool > =
        if flag { '<true as value> } else { '<false as value> };
    pattern = when {
        flag => '<true as value>,
        else => '<false as value>,
    };
    pattern
}
```

条件代码构造规则：
- 返回模式代码的 `when` 表达式**必须**包含 `else` 分支；
- 定义期检查全部候选分支的接口合法性；调用期按顺序求值条件，一旦命中某分支即构造该分支并返回，不再求值后续条件或构造未选中分支的代码；
- `inline if` / `inline when` / `inline match` 遵守完全相同的构造与检查规则；
- 局部条件初始化目前需要显式标注模式接口；未标注的简单代码别名与生成器调用仍可直接推导接口。

##### 5. 带守卫的 `let ... else` 绑定模式代码

生成器内部允许使用带守卫的 `let ... else` 整体绑定一个模式代码值：

```flurry
comptime fn guarded_pattern(flag: bool) -> < bool -| value: bool > {
    const input: < bool -| value: bool > = '<true as value>;
    let chosen if flag = input else { return '<false as value>; };
    chosen
}
```

语义要点：
1. 初始化表达式（`input`）严格先于守卫（`flag`）求值，且两者各自只执行一次；
2. 当守卫为假进入 `else` 分支时，`chosen` 不可见，失败路径仍可正常访问外层同名绑定；
3. `else` 分支必须发散（例如 `return` 另一份模式代码，或 `break`/`continue` 跳出所在循环）；
4. 定义期完整检查初始化表达式、守卫表达式与失败分支——成功路径的代码接口**不会**替代对失败出口返回接口的独立检查。

#### 高阶模式参数、嵌套组合、Trait 代码方法与数据提升

##### 1. 模式代码作为固定接口参数

模式代码可以直接作为生成器的位置参数或可选参数，调用处可传入局部模式代码值、直接 pattern quote 或另一模式生成器的返回值。在编译器内部，模式代码参数与普通数据参数分开保存，**绝不**被编码为解释器的普通运行时/编译期数据值：

```flurry
comptime fn select_pattern(
    flag: bool,
    yes: < bool -| value: bool >,
    no: < bool -| value: bool >,
) -> < bool -| value: bool > {
    if flag { yes } else { no }
}

fn selected_argument() -> bool {
    const pattern = select_pattern(true, '<true as value>, '<false as value>);
    true match { ~<pattern> => value, _ => false }
}
```

调用点严格核对实参的 subject 类型、所有输出端口名字以及各端口类型；传入直接 pattern quote 时，该 quote 从形参接口自动取得 subject 类型。模式参数可以在生成器内部直接返回、建立局部别名，或继续转发给其它模式生成器。在定义阶段，模式参数只携带**接口证据**，不能凭空获得具体匹配行为或覆盖性；但它完全可以被 splice 到另一份 pattern quote 中继续检查组合后的接口。只有经实际调用返回并完成具体化的模式代码，才能最终接入 runtime 位置。

##### 2. 嵌套模式组合与 pattern-code evidence

pattern quote 内部可以直接嵌入仅有接口证据的模式参数，用以拼装元组、结构体、枚举载荷等更复杂的复合模式：

```flurry
comptime fn pair_pattern(p: < bool -| value: bool >)
    -> < (bool, bool) -| left: bool, right: bool > {
    '<(~[value = left]<p>, right)>
}
```

这一组合机制背后的核心类型检查原理是独立的 **pattern-code evidence**：
- **定义期占位与守卫可见性**：编译器为未知的嵌套模式参数保留专门的 pattern-code evidence，并在定义检查期间交付其接口声明的成功输出绑定；这些输出绑定可以直接供组合后外层模式的 guard 使用。
- **严禁把证据当通配符**：pattern-code evidence **绝不是** wildcard（`_`），它不贡献任何匹配覆盖性，也绝不允许原样进入解释执行器或最终物化后的程序。
- **调用期重新物化与新鲜化**：包含证据的组合结果在定义期仅保存检查完成的接口；当实际调用拿到具体的模式代码实参后，编译器将其重新构造为普通模式并新鲜化全部内部绑定，同时继续保持单洞约束。
- **连接规则一致**：模式参数同样支持默认连接（`~<p>` 按参数接口交付输出名字，别名继承同一接口）与部分显式改名（`~[value = left]<p>`，未改名端口继续默认连接；若显式改名与默认端口产生同名冲突则静态拒绝）。参数接口本身绝不会把成功输出提前泄漏到函数体作用域中。

##### 3. 表达式生成器接收模式参数与 Trait 代码方法

返回表达式代码的生成器同样可以接收模式代码参数，从而实现“由调用者注入匹配规则、由生成器组装控制结构”的高阶代码模式：

```flurry
comptime fn accepts_pattern(p: < T -| value: T >)
    -> < input: T |- bool > where T {
    '(input match { ~<p> => true, _ => false })
}
```

- 已有模式代码实参的 subject 类型与输出类型均可直接参与泛型类型参数推导；
- 模式代码参数完整沿用表达式生成器的参数路由：支持具名可选输入、默认模式表达式、引用前参作为后参默认值，以及显式覆盖跳过默认构造；
- **Trait 代码方法**：trait 上声明的代码方法严格保留模式输入的参数类别及完整接口，绝不能用普通数据参数加以替代；方法转发与实现校验同样逐项检查 subject 类型、输出端口名与端口类型；
- 模式代码变参集合与展开输入目前尚未实现。

##### 4. 生成器内部的 `match` 分派与保守合并

生成器体内的 `match` 复用标准模式检查与覆盖性规则：定义期检查全部臂；实际调用期仅对 scrutinee 求值一次，按顺序测试模式与守卫，并只构造被选中那一臂的模式代码。解构出的编译期数据可直接进入所生成模式的 guard：

```flurry
enum Mode { equal(bool), different(bool), all }

comptime fn choose_mode(mode: Mode) -> < bool -| value: bool > {
    mode match {
        .equal(expected) => '<value if value == expected>,
        .different(expected) => '<value if value != expected>,
        .all => '<value>,
    }
}

fn selected_mode() -> bool {
    const pattern = choose_mode(Mode.equal(true));
    true match { ~<pattern> => value, _ => false }
}
```

当 `if` 或 `match` 的判别条件是尚未具体化的抽象输入时，定义检查**仅保留所有分支的共同接口**，绝不能将第一个候选分支的匹配行为当作整个表达式的静态行为。例如，若一个分支返回不可反驳绑定模式 `'<value>`，另一个分支返回可反驳字面量模式 `'<true as value>`，定义检查严禁依据前者批准后续缺少失败出口的 `let ~<p> = x;`。

##### 5. 生成器数据提升到模式判别值与 Guard

编译期生成器的普通数据可以通过两种方式进入所构造的 runtime 模式——在 guard 表达式中作为冻结常量读取，或在模式位置通过 `< expr >` 提升为判别字面量/值匹配：

```flurry
comptime fn matching(expected: bool) -> < bool -| value: bool > {
    '<value if value == expected>
}

comptime fn literal(expected: char) -> < char -| > {
    '< < expected > >
}

fn matches_a() -> bool {
    const pattern = literal('a');
    'a' match { ~<pattern> => true, _ => false }
}
```

提升与跨阶段引用的安全契约：
- **定义期不固化活动局部**：定义检查验证模式与输出类型，但在未取得实际参数值之前只保留接口证据，绝不保存携带着活动生成器局部变量的可执行模式。
- **调用期独立冻结**：实际调用利用本次完成的编译期数据构造独立模式；多次调用产生的判别值与 guard 数据彼此完全隔离，绝不串用。
- **结构体与回调边界**：编译期结构体数据可通过字段读取参与 guard；普通 runtime 函数的声明身份可以作为 guard 回调传递进模式，其真正调用延迟到 runtime 实际匹配阶段；但 `comptime` 回调绝不能因此被混入 runtime guard 中调用。

##### 6. 表达式 Quote 消费模式接口证据

表达式 quote 的定义期检查同样接收来自模式生成器的接口证据，使生成器可以先调用辅助函数构造依赖参数的模式，再将其接入带 fallback 的 `match` 表达式 quote 中：

```flurry
comptime fn matcher(expected: bool) -> < input: bool |- bool > {
    const pattern = matching(expected);
    '(input match {
        ~<pattern> => value,
        _ => false,
    })
}
```

此时必须坚守四条刚性规则：
1. **未知模式零覆盖性**：含接口证据的抽象模式不贡献任何覆盖性，因此 `'(input match { ~<pattern> => value, _ => false })` 必须依靠 `_ => false` 来满足覆盖性。
2. **`let` 与 `let ... else` 的分化**：带有有效发散失败出口的 `let ~<pattern> = input else { return false; };` 可以继续通过定义检查；而没有 `else` 的普通 `let ~<pattern> = input;` 不能仅凭未知接口证明不可反驳，必须静态拒绝。
3. **两阶段物化**：定义阶段只保存表达式代码的接口，绝不保存夹带模式证据的可执行主体；实际调用生成时重新接入已完成的具体模式，随后完整执行常规的覆盖性、资源（`Once`/`Drop`）与阶段检查。
4. **Quote 内 Lambda 的阶段归属**：在表达式 quote 内部新建的 lambda 归属于该 quote 所对应的 **runtime 边界**，绝不会仅仅因为外层生成器是 `comptime fn` 而被错误标记为 `comptime` callable。

---

## 语法

```text
contextual_pattern_type -> < expr -| runtime_binding* >
quote_pattern -> '<pattern> | '[ substitution* ] <pattern>
splice_pattern -> ~<expr> | ~[ substitution* ] <expr>
case_param -> case pattern
quote_function -> quote fn id(parameter*) (-> result)? clauses? (block | (= expr))?
```

### 语法产生式与结构速查

| 语法形态 | 产生式 | 出现位置 | 核心作用 |
| --- | --- | --- | --- |
| 上下文模式类型 | `< expr -\| runtime_binding* >` | 类型位置 | 声明匹配 `expr` 类型并在成功时导出 `runtime_binding*` 的模式代码类型 |
| 匿名导出模式引用 | `'<pattern>` | 表达式位置 | 构造模式代码，以模式成功绑定直接作为输出端口 |
| 显式导出模式引用 | `'[ substitution* ] <pattern>` | 表达式位置 | 构造模式代码，并用替换表指定对外公开端口名与内部绑定的映射 |
| 默认连接模式接入 | `~<expr>` | 模式位置 | 接入模式代码，按接口原名在当前作用域建立新鲜绑定 |
| 显式重命名模式接入 | `~[ substitution* ] <expr>` | 模式位置 | 接入模式代码，重命名指定输出端口，其余未列出端口保留原名 |
| 函数级模式形参 | `case pattern` | `quote fn` 参数列表 | 在函数级分支定义中声明该规则所匹配的模式与导出绑定 |
| Quote 函数声明/分支 | `quote fn id(...) ...` | 项声明位置 | 声明 quoted arm 家族的公共接口或单条带模式的规则实现 |

### 优先级、Quoted Arm 语法载体与 `-|` 词法边界消歧

1. **模式优先级与括号**：`'<pattern>` 与 `case pattern` 内部遵循与普通匹配完全一致的模式优先级、结合性与括号分组规则，详见 [模式匹配：模式优先级与括号](../control-flow/pattern-matching/index.md#模式优先级与括号)。
2. **以 `quote fn` 承载 quoted arm**：Flurry 通过 `quote fn` 搭配函数级 `case pattern` 参数表达 quoted arm，不额外引入独立的 arm 引用关键字，从而与函数签名、子句（`where`）及模式函数保持统一的语法家族（参见 [模式函数](../functions/pattern-functions.md) 与 [Inline 与 Quote 函数](../functions/inline-and-quote.md)）。
3. **`-|` 的上下文语法消歧**：在 `< expr -| runtime_binding* >` 上下文模式类型的语法边界内，`-|` 记号按 CMTT 输入/输出分隔符解析，不会与表达式层的饱和减法 separated op `-|` 发生混淆（见 [运算符与后缀协议](../basics/operators.md)）。若模式输入类型 `expr` 本身包含带饱和减法 `-|` 的编译期类型级表达式，应使用圆括号加以分组，以明确分隔内部表达式与 CMTT 类型分隔符：

```flurry
-- `-|` 位于上下文模式类型顶层：解析为 CMTT 模式输入/输出分隔符
typealias PairPat = < (u32, u32) -| left: u32, right: u32 >;

-- 表达式层中的 `-|` 仍解析为饱和减法算符
fn sat_diff(a: u32, b: u32) -> u32 {
    a -| b
}
```

---

## 正式定义

### 输入与成功输出

类型 `< T -| Ψ >` 描述一份匹配类型为 `T` 的主语（scrutinee）的模式代码。它在形式语义上具备四条基本定律：

1. **输出接口而非既有对象**：`Ψ` 是一组**条件性输出接口声明**，描述“若匹配成功将新诞生哪些具名绑定及其类型”。在构造 `'<...>` 的那一刻，并没有创建任何属于 `Ψ` 的 runtime 变量或栈槽；只有在实际匹配成功时，才会实例化出一份全新的 `Ψ`；任何失败路径上都不存在这些绑定。
2. **封闭输入与无隐式捕获**：独立 quoted pattern 的类型 `< T -| Ψ >` 不包含左侧外部环境 `Γ`，因此其公开接口不能暗藏额外的 runtime 局部输入。如果一条匹配规则确实需要依赖外部运行时阈值、分配器身份或共享句柄（例如动态上界 `limit: u32`），则必须将其提升为整个规则接口的显式外部上下文 `Γ`，并由规则统一交付给模式守卫与成功主体共同使用。
3. **每次接入独立新鲜化（Freshening）**：每执行一次 pattern splice，都会为 `Ψ` 中的每个输出分配一组全局唯一的绑定身份（`Ψ' = fresh(Ψ)`）。多次复用同一份模式代码值仅共享不可变的代码结构，绝不会让两场匹配共享同一份运行时变量存储。
4. **依赖类型同步更新**：如果模式导出的绑定之间存在运行时依赖类型关系（例如 `Ψ = (alloc: *A, buf: Vec<u8, .allocator = alloc>)` 或长度索引依赖 `n` 的视图，见 [运行时依赖类型](../type/runtime-dependent-type.md)），当本次 splice 将 `Ψ` 新鲜化为 `Ψ'` 时，导出类型中所有对旧绑定身份的依赖引用必须**同步替换为对应的新鲜身份**，确保每个接入点得到自洽且相互隔离的依赖上下文。

```text
设代码值 p : < T -| x₁: S₁, x₂: S₂(x₁) >
在第 k 次接入点以替换 [x₁ = y₁, x₂ = y₂] 接入：
  1. 校验主语 e : T；
  2. 生成新鲜内部身份 y₁⁽ᵏ⁾, y₂⁽ᵏ⁾；
  3. 同步改写依赖类型：y₁⁽ᵏ⁾ : S₁，y₂⁽ᵏ⁾ : S₂(y₁⁽ᵏ⁾)；
  4. 成功路径上下文扩展为 Δ, y₁⁽ᵏ⁾ : S₁, y₂⁽ᵏ⁾ : S₂(y₁⁽ᵏ⁾)；
  5. 失败路径上下文保持为 Δ（不包含 y₁⁽ᵏ⁾, y₂⁽ᵏ⁾）。
```

### 配对的定向检查

当一个函数、模板或生成器的接口明确要求成对的一份模式代码 `< T -| Ψ >` 与一份表达式代码 `< Ψ |- U >` 时，类型检查器执行**配对的定向检查**（paired directional checking）：

1. **第一步（模式先定型）**：首先对模式代码实参进行类型检查与接口收敛，确定本次配对中具体的输出接口 `Ψ`（包括所有输出端口的名字、类型及内部依赖顺序）。
2. **第二步（虚拟上下文建构）**：在检查器内部构造一份以 `Ψ` 为内容的**虚拟上下文**（virtual context），该上下文中的每个名字均代表“将由这份模式成功交付的那个新鲜绑定”。
3. **第三步（正文定向检查）**：在包含该虚拟上下文 `Ψ` 的环境中检查表达式代码实参 `< Ψ |- U >`。因此，正文 quote 内部引用的名字明确指向接口授予的配对绑定，而不是调用现场偶然同名的外部局部变量。

**严格边界**：
- **普通元组不建立配对关系**：把一份模式 quote 和一份表达式 quote 并排写在一个普通元组中（如 `('<(a, b)>, '(a + b))`）**不会**自动建立定向配对关系；两个元素在普通元组里彼此独立检查，第二个元素中的 `a`、`b` 不会自动看到第一个元素导出的绑定。配对关系必须来自明确的目标签名接口、合法的显式上下文替换，或一条完整的 quoted arm。
- **多余导出绑定的资源清理责任**：模式代码可以导出比正文实际使用更多的绑定（例如模式导出 `(head, tail)`，而正文只返回 `head`）。对于未被正文消费的其余导出绑定，若其类型属于非 `Copy` 资源（遵循默认仿射 `Once` 与 `Drop` 协议，见 [移动与初始化](../resource-management/moves-and-initialization.md) 及 [析构展开](../resource-management/drop-elaboration.md)），编译器在成功分支离开前仍必须为其安排完整的清理（`Drop`）责任，绝不因正文未使用而泄漏资源。

```flurry
-- 拒绝：普通元组不会自动在相邻的两份 quote 之间建立定向配对关系
fn rejected_unpaired_tuple() {
    -- 静态拒绝：右侧 `'(x + 1u32)` 无法自动从左侧 `'<x>` 获得绑定 `x`
    const bad = ('<x>, '(x + 1u32));
}
```

当配对的模式导出多于正文所需的绑定且包含需要清理的资源类型时，成功分支仍须履约释放未使用资源：

```flurry
struct Handle { id: u32 }

fn take_first_id(
    pair: Tuple<Handle, Handle>,
    comptime pattern: < Tuple<Handle, Handle> -| keep: Handle, unused: Handle >,
    comptime body: < keep: Handle |- u32 >,
) -> u32 {
    pair match {
        -- 匹配成功后 `keep` 交付给 `~<body>`，`unused` 在本臂结束前按标准 `Drop` 协议清理
        ~<pattern> => ~<body>,
        _ => 0u32,
    }
}
```

### Arm 的完整接口

在形式分析与编译器内部设计中，可以把一条完整的 quoted arm 记为四元分析记号：

```text
Arm(Γ; T; Ψ; U)
```

需要明确的是：**`Arm` 是规范与编译器内部的分析记号，不是暴露给用户代码的公开类型工厂。** 它的四个组成部分共同界定了一条匹配规则的完整契约：

| 记号成分 | 角色 | 语义职责与边界 |
| --- | --- | --- |
| `Γ` | 外部共享输入上下文 | 规则在接入时从外层环境取得的已知 runtime 绑定，对模式守卫与成功主体同时可见 |
| `T` | 待匹配主语类型 | 规则所接受的 scrutinee 类型；同一分派集合内各 arm 的 `T` 须兼容目标主语 |
| `Ψ` | 分支私有成功输出 | 仅在当前 arm 的模式（及守卫）匹配成功时新鲜生成的局部绑定集合，不同 arm 可拥有不同的 `Ψ` |
| `U` | 成功主体交付结果 | 在合并上下文 `Γ, Ψ` 下求值产生的结果类型（含其效应行与错误行），参与整个分派的结果接合 |

`Arm(Γ; T; Ψ; U)` 强制维护两项不可破坏的封装原则：

1. **模式、主体与控制关系的整体保存**：模式、guard、成功主体以及分支内外的控制流关系作为一个整体代码单元保存。绝不能把成功主体单独剥离出来当作一份闭合表达式，再事后依赖当前作用域里的同名局部变量去“补齐”缺失的输入绑定——那样会彻底破坏卫生性与依赖一致性。
2. **各臂 `Ψ` 局部异构、外部接口统一**：组成同一个 `match` 或 `quote fn` 分派的多条 arm，各自可以拥有完全不同的内部成功绑定集合 `Ψ₁, Ψ₂, ..., Ψₙ`（例如 `.reset` 臂的 `Ψ₁ = ∅`，而 `.add(number)` 臂的 `Ψ₂ = (number: u32)`）。它们只需要满足目标分派要求的外部上下文 `Γ`、输入主语 `T` 以及最终结果类型/效应/错误的统一接合（join，见 [行类型](../type/rows.md) 与 [契约与效应](../functions/contracts-and-effects.md)）。

以一个两臂分派为例，各臂在 `Arm(Γ; T; Ψ; U)` 下的接口分解与接合关系如下：

| 规则臂 | 外部上下文 `Γ` | 主语类型 `T` | 私有成功输出 `Ψᵢ` | 成功主体结果 `Uᵢ` | 最终分派接合结果 |
| --- | --- | --- | --- | --- | --- |
| `case .reset` | `Γ` | `Command` | `∅`（空输出） | `u32` | 共同主语 `Command`，结果类型与效应/错误行取全臂接合 |
| `case .add(number)` | `Γ` | `Command` | `number: u32` | `u32` | 各臂 `Ψᵢ` 彼此完全隔离，仅在各自成功主体内可见 |

### 规则集合

当模板或 `quote fn` 聚合多条 quoted arm 形成一个分派点时，接入遵循**规则集合协议**（rule-set protocol）：

- **有限集合与分派契约**：模板的 arm 接入协议提供的是一份**有限的规则集合**及其明确的分派契约（包括匹配顺序或重叠仲裁策略、结果类型接合、效应与错误行合并）。
- **单条非穷尽 vs 组合必穷尽**：单条规则本身允许是非穷尽的（例如只处理某个枚举变体或特定区间），它独自不承担对 `T` 的全输入覆盖责任；但把集合中所有规则组合并接入目标 `match` 或 `quote fn` 之后，**组合后的整体**依然必须满足对应 `match` 的完整覆盖性（exhaustiveness）要求。
- **Open Code 与封闭有限图的适用边界**：

| 组织形态 | 适用场景 | 规则来源与顺序保证 |
| --- | --- | --- |
| **Open Code 规则集合** | 分散在多处维护、持续扩展的大量入口（如编译器重写规则、命令/协议路由表、插件分派） | 必须显式声明集合来源与聚合/重叠策略 |
| **生成器持有的封闭有限图** | 单个生成器或模块内部已完整掌握全部分支的状态机、编码表或静态分派图 | 直接在生成器内组装，无需先拆散为分散注册集合 |

- **禁止文件枚举顺序充当优先级**：规则集合的来源必须显式且可追踪。当集合中存在可能重叠的模式时，必须通过显式的优先级声明、特化顺序或互斥检查来解决；**严禁**把文件系统扫描顺序或编译单元的隐式枚举顺序当作重叠模式的匹配优先级，以保证跨平台构建确定性与增量缓存可复现性。

```flurry
-- 封闭有限图：当生成器已经掌握全部状态变体时，直接按显式顺序组装即可，无需拆散为 open code；
-- 每份 quote 仍严格遵守单洞规则（此处仅接入 1 个模式代码 `~<p_ident>`，其余已知变体直接列举）
enum TokenKind { eof, ident(u32), number(u32), }

comptime fn token_score_matcher() -> < tok: TokenKind |- u32 > {
    const p_ident: < TokenKind -| id: u32 > = '<.ident(id)>;
    '(tok match {
        .eof => 0u32,
        ~<p_ident> => id,
        .number(n) => n + 1u32,
    })
}
```

---

## 常见示例

### 模式产生绑定，正文使用它

下面的示例演示配对的模式代码与表达式代码：函数签名明确声明 `pattern: < u32 -| number: u32 >` 与 `body: < number: u32 |- u32 >`，并在 `match` 的成功臂中把两者接入到同一条分支里：

```flurry
fn matching_value(
    value: u32,
    comptime pattern: < u32 -| number: u32 >,
    comptime body: < number: u32 |- u32 >,
) -> u32 {
    value match {
        ~<pattern> => ~<body>,
        _ => 0u32,
    }
}

test {
    let first = matching_value(42u32, '<(20u32..100u32) as number>, '(number + 1u32));
    let second = matching_value(12u32, '<(20u32..100u32) as number>, '(number + 1u32));
    println("{} {}", first, second);
}
```

运行输出为 `43 0`。关键点分析：
1. 第一次传入 `42u32`，命中范围 `20u32..100u32`，模式成功产生绑定 `number = 42u32`，随后 `~<body>` 在该成功环境中求值 `number + 1u32` 得到 `43`。
2. 第二次传入 `12u32`，模式匹配失败，**没有**产生 `number`，控制流转入 fallback 分支 `_ => 0u32`。在 fallback 分支中若试图写入 `~<body>`，会因缺少 `number` 而被静态拒绝。
3. `matching_value` 本身是普通函数而非 quote，因此在函数体内部出现 `~<pattern>` 与 `~<body>` 两处独立 splice 不违反单洞规则。

### 两次接入分别产生绑定

复用同一份模式代码和表达式代码，通过显式替换表将其分别接入两组不同的局部变量：

```flurry
fn extract_twice(left: u32, right: u32) -> u32 {
    const pattern: < u32 -| number: u32 > = '<number>;
    const read: < number: u32 |- u32 > = '(number);
    let ~[number = first]<pattern> = left;
    let ~[number = second]<pattern> = right;
    ~[number = first]<read> + ~[number = second]<read>
}

test { println("{}", extract_twice(20u32, 22u32)); }
```

运行输出为 `42`。`first` 和 `second` 是两次独立接入各自新鲜化出的不同绑定；同一个 `pattern` 值共享的仅仅是编译期代码结构，两者在运行时拥有彼此独立的存储身份。

### 元组模式导出两个绑定

一份模式代码可以同时导出多个绑定，并与期待这组完整绑定的表达式代码协同工作：

```flurry
fn add_pair(pair: Tuple<u32, u32>) -> u32 {
    const pattern: < Tuple<u32, u32> -| left: u32, right: u32 > = '<(left, right)>;
    const body: < left: u32, right: u32 |- u32 > = '(left + right);
    let ~<pattern> = pair;
    ~<body>
}

test { println("{}", add_pair((19u32, 23u32))); }
```

运行输出为 `42`。`let ~<pattern> = pair;` 成功建立的同一组对应绑定 `(left, right)` 被完整供给 `~<body>`。如果存在跨绑定依赖关系（例如第二个输出的类型依赖第一个输出的身份），绝不能从第一场匹配里借一个 `left`、再从第二场匹配里借一个 `right` 去拼凑出一份未经依赖校验的上下文。

### Quote 函数的分支保存成功关联

通过 `quote fn` 与 `case pattern` 定义多条 quoted arm，每条臂自动把模式、导出绑定与成功主体捆绑为一体：

```flurry
enum Command { reset, add(u32), }
quote fn command_value(command: Command) -> u32;

quote fn command_value(case .reset) -> u32 { 0u32 }
quote fn command_value(case .add(number)) -> u32 { number + 1u32 }

fn request() -> Command {
    println("request");
    Command.add(41u32)
}

test { println("{}", command_value(request())); }
```

运行输出为 `request`、`42`。关键语义：
1. 调用实参 `request()` 作为分派主语严格**只执行一次**（因此 `"request"` 只打印一次），绝不会为尝试 `.reset` 和 `.add` 两条臂而重复求值。
2. `.add(number)` 臂的导出绑定 `number` 与其主体 `{ number + 1u32 }` 绑定为同一份 `Arm` 整体接入。
3. `.reset` 臂的私有输出集合为空，无法访问 `.add` 臂的 `number`。

### 常见拒绝示例汇总

下表与代码片段集中展示了模式代码与 quoted arm 中最典型的静态拒绝边界，便于在编写生成器与审查诊断时对照：

```flurry
-- 1. 拒绝：在 comptime 函数中直接执行面向 runtime 模式代码的 splice
comptime fn rejected_comptime_splice() -> bool {
    const p: < bool -| v: bool > = '<v>;
    -- 静态拒绝：quoted runtime 模式代码只能在 runtime 位置接入
    let ~<p> = true;
    v
}

-- 2. 拒绝：在没有 else 的 let 中接入仅有接口证据的抽象模式
comptime fn rejected_irrefutable_from_evidence(
    p: < bool -| v: bool >,
) -> < input: bool |- bool > {
    -- 静态拒绝：抽象参数 `p` 仅提供接口证据，不能证明其不可反驳
    '(do {
        let ~<p> = input;
        v
    })
}

-- 3. 拒绝：生成器契约引用模式成功后才产生的 runtime 输出 `value`
comptime fn rejected_runtime_output_in_contract(flag: bool)
    -> < bool -| value: bool >
    where requires flag, ensures value == flag
{
    -- 静态拒绝：`value` 不是生成调用期的数据，不能出现在生成器 `ensures` 中
    '<value if value == flag>
}

-- 4. 拒绝：析取模式的两个分支未能交付相同的输出绑定集合
fn rejected_inconsistent_or_pattern() -> bool {
    -- 静态拒绝：右侧分支未产生接口声明的 `v: u32`
    const bad: < (bool, u32) -| v: u32 > = '<(true, v) or (false, _)>;
    (true, 1u32) match {
        ~<bad> => v == 1u32,
        _ => false,
    }
}
```

| 错误类别 | 触发写法 | 拒绝阶段 | 违反的不变量 |
| --- | --- | --- | --- |
| 阶段越界 | 在 `comptime fn` 中直接 `let ~<p> = ...` | Elaboration / 阶段检查 | Quoted runtime 代码只能在 runtime 位置接入 |
| 覆盖性误用 | 对抽象模式参数执行无 `else` 的 `let ~<p> = x;` | 定义期接口检查 | Pattern-code evidence 不贡献覆盖性或不可反驳性 |
| 契约阶段越界 | 生成器 `requires`/`ensures` 引用 `Ψ` 中的输出名 | 定义期契约检查 | 生成器契约仅约束编译期调用数据，不含未来 runtime 输出 |
| 重复导出目标 | `~[left = x, right = x]<p>` 或 `~[left = right]<p>` | Splice 替换检查 | 两个独立输出端口不可合并到同一绑定名 |
| 隐式捕获 | 独立 `'<x if x > outer_local>` | 构造期捕获检查 | `< T -\| Ψ >` 不携带隐式外层 runtime 上下文 `Γ` |
| 控制流越界 | guard 中 `break`/`return` 外层循环或函数 | 构造期控制边界检查 | Quote 建立独立控制边界，不可跨越至构造现场 |

---

## 与 Rust / Zig / C / C++ 的关键差异

不同系统编程语言均提供在编译期生成匹配逻辑的手段，但在“模式输出绑定”与“分支正文输入依赖”之间的静态类型表达方式上采取了不同设计权衡：

| 语言 / 机制 | 模式与分支片段的传递方式 | 模式输出与正文输入的契约表达 | 绑定卫生性与身份管理 |
| --- | --- | --- | --- |
| **Flurry**（CMTT 模式代码与 quoted arm） | 一等编译期代码类型 `< T -\| Ψ >`、`< Ψ \|- U >` 与 `quote fn` / `Arm(Γ; T; Ψ; U)` | 类型系统显式跟踪输出上下文 `Ψ` 与输入上下文 `Ψ` 的配对及依赖重绑定 | 每次 splice 自动新鲜化，构造期静态校验捕获与控制流边界 |
| **Rust**（声明宏 / 过程宏） | 接收 `pat` 与 `expr` 语法片段（见 [Rust 宏片段](https://doc.rust-lang.org/reference/macros-by-example.html#metavariables)） | 在宏展开后的结果代码上统一做类型与名称解析，宏签名不直接表达 `pat` 输出上下文与 `expr` 输入上下文的代码类型关系 | 声明宏具备混合站点卫生性；跨片段传递绑定通常由宏作者按约定传入标识符 |
| **Zig**（`comptime` / `inline` 分派） | 通过 `comptime` 参数、类型反射与 `inline switch`/`inline for` 生成分支 | 以编译期求值后的特化分支做常规类型检查，不以独立上下文模态代码类型区分模式与正文接口 | 遵循普通词法作用域与编译期特化规则 |
| **C++**（模板 / `if constexpr`） | 通过模板特化、重载集合与 `if constexpr` 静态选择分支 | 实例化后检查分支体，无一等模式代码类型或显式输出上下文签名 | 遵循两阶段名称查找与模板作用域规则 |
| **C**（预处理器宏） | 基于词法记号替换展开 `switch`/条件分支 | 无类型级模式或上下文接口概念 | 需由作者显式管理生成绑定的命名冲突与作用域隔离 |

---

## 运行时实现设计引导

从运行时代码生成（lowering）与执行模型的角度看，模式代码与 quoted arm 在物化后**不引入任何额外的运行时反射开销**，而是直接降级为与手写代码等价的原生判别、初始化与清理序列：

1. **普通判别与条件初始化**：接入后的模式执行标准的数据判别（标签比较、常量比较、范围测试与守卫求值）与局部绑定初始化。只有当模式和守卫全部匹配**成功**时，才初始化导出槽位 `Ψ`；一旦任一判别或守卫失败，立即跳转到下一臂或既定的失败出口，绝不在失败路径上留下半初始化的导出变量。
2. **保护后续失败路径仍需使用的值**：尝试一条模式（尤其是包含 move-by-default `Once` 资源字段的结构体/枚举解构，或附带可能失败的 guard 的模式）时，**绝不能**在确认整条臂成功之前提前消费（move）后续失败路径或下一臂仍然需要读取的 scrutinee 成分。实现上应当先通过只读观察或借用视图完成全部判别与 guard 求值，仅在选中该臂并进入成功绑定提交点时执行所有权转移（详见 [内存视图](../resource-management/memory-views.md) 与 [移动与初始化](../resource-management/moves-and-initialization.md)）。
3. **主语单次求值与观察共享**：对于完整 `Arm` 组合而成的分派（如 `match` 或 `quote fn` 调用），scrutinee 严格按目标构造的语义**只求值一次**，其结果存入稳定的临时位置（见 [临时量与生命周期](../resource-management/temporaries.md)）。多条臂对同一主语的标签检查或纯只读字段读取可以按照契约共享（例如编入同一棵决策树 / decision tree）；但每条臂的成功主体在对应模式与守卫尚未最终选中之前，绝不可被提前执行或推测性地触发副作用。
4. **未消费导出的确定性析构**：若某条成功臂的模式从主语中移出了某个需要 `Drop` 的绑定 `x ∈ Ψ`，而该臂的成功主体并未使用 `x`，降码阶段必须按照标准析构顺序在该臂作用域结束前为其插入对应的 `Drop` 调用。
5. **零运行时代码对象**：所有的 `< T -| Ψ >`、pattern-code evidence 与 `quote fn` 规则集合均在编译期物化完毕，不生成任何运行时闭包对象、动态分派表或元数据残留。

---

## 编译器实现引导

在 `luna` 编译器中实现完整的模式代码与 quoted arm 支持，应按以下七步流水线严格组织职责与不变量：

1. **解析种类与输入接口**：首先识别接入目标的实际类别——独立模式代码 `< T -| Ψ >`、直接 pattern quote、模式生成器调用结果、含 pattern-code evidence 的抽象参数，还是完整的 `Arm(Γ; T; Ψ; U)`——并取得其声明或推导出的输入接口（`Γ` 与 `T`）。
2. **构造外部环境替换并校验主语**：为外部共享上下文 `Γ` 建立同时替换（simultaneous substitution），验证所有外部输入绑定的身份、阶段与类型；同时针对接入点的主语表达式校验并统一模式输入类型 `T`（保持 normal-form 头不展开，拒绝隐式体展开）。
3. **每次接入分配新鲜 `Ψ` 并同步更新依赖**：为当前这一次 splice 分配一组全新的成功绑定内部身份 `Ψ'`，应用显式重命名表（同时检查未知端口与重复目标冲突），并把 `Ψ` 内部以及结果类型中所有对这些输出身份的运行时依赖引用同步重写为 `Ψ'`。
4. **分离检查成功环境与失败环境**：
   - 在扩展后的成功环境 `Δ, Ψ'` 中检查该臂的 guard（遵循独立控制边界）与成功主体 `U`；
   - 在**不包含 `Ψ'`** 的原环境 `Δ` 中检查后续候选臂以及 `let ... else` 的失败分支，确保失败路径绝不会错误解析到尚未交付的输出名字。
5. **对 `Arm` 执行统一替换**：处理完整 quoted arm 时，必须在同一份替换上下文中同步替换模式、guard、成功主体以及分支相关的控制出口，禁止把主体拆离后独立替换或借词法同名重新绑定。
6. **组合有限规则集合并执行全局检查**：将多条 arm 按集合契约组合到目标分派（`match` 或 `quote fn` 展开点）后，统一执行：
   - 所有臂的结果类型接合；
   - 组合整体的模式覆盖性（exhaustiveness）检查（记住：未具体化的 pattern-code evidence 贡献为零）；
   - 重叠模式策略与可达性检查；
   - 效应行（effect row）与错误行（error row）合并检查；
   - 跨臂的 move / `Once` / `Drop` 资源责任验证与控制流完整性验证。
7. **记录规则 provenance 与缓存依赖**：将规则集合的显式来源、集合契约、参与推导的类型/值子句及依赖的生成器签名作为接入点与增量编译缓存的显式依赖键保存。

### 核心架构不变量与缓存边界

| 阶段 / 子系统 | 必须坚守的不变量 | 常见错误陷阱（严禁出现） |
| --- | --- | --- |
| **类型与身份校验** | 类型相容**绝不能**替代“这份成功绑定确由本次匹配交付”的结构证据 | 仅因局部恰好存在同类型的 `x: u32`，就允许把未配对的 `'(x)` 拼入分支 |
| **增量编译缓存** | 缓存可以跨接入点共享不可变的规则结构（AST/IIR 模板与已检查接口） | 直接复用前一次接入分配的内部绑定 ID，导致两场匹配共享同一局部变量槽 |
| **定义期证据管理** | 含 pattern-code evidence 的模式仅用于接口验证，不进入执行器或最终物化 IR | 把抽象模式参数当作 wildcard `_` 处理，导致遗漏覆盖性报错 |
| **规则集合确定性** | 重叠优先级完全由显式规则集合契约决定，与文件扫描顺序无关 | 按目录枚举顺序排列 `quote fn` 规则，导致增量重编或跨机器构建结果漂移 |

> **底线准则**：类型相容不能替代“这份成功绑定属于这次匹配”的证据。编译器缓存可以共享不可变的规则结构，但每一个接入点都必须独立重新实例化属于该次匹配的绑定身份。

## 相关规范

- [CMTT：带上下文的代码生成](./index.md)：上下文模态类型 `< Γ |- T >`、卫生替换、单洞规则与表达式生成器基础。
- [编译期引用与接入](../comptime/quoting-and-splicing.md)：编译期阶段划分、冻结规则与代码求值边界。
- [模式匹配与模式优先级](../control-flow/pattern-matching/index.md#模式优先级与括号)：模式语法、析取模式 `or`、守卫、覆盖性检查与分组优先级。
- [模式函数](../functions/pattern-functions.md)与 [Inline 与 Quote 函数](../functions/inline-and-quote.md)：`case pattern` 与 `quote fn` 声明形态及分派协议。
- [编译期函数 `comptime fn`](../functions/comptime_fn.md)与 [模板](../functions/templates.md)：生成器调用帧、预算控制与模板规则集合协议。
- [运行时依赖类型](../type/runtime-dependent-type.md)与 [类型身份](../type/type-identity.md)：依赖类型重绑定与 normal-form 头不展开原则。
- [安全层级](../program-verification/safety.md)与 [契约与效应](../functions/contracts-and-effects.md)：`safe` / `unsafe` / `verified` 边界与 `requires` / `ensures` 验证契约。
