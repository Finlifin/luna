# 运行时依赖类型的表示

**语言：** [English](../../../../docs/compilation/runtime-dependent-types.md) · 简体中文

## Intro

在系统编程中，两个传感器对象完全可能使用一模一样的底层数据结构（例如都只包含一个 `value: i32` 字段），但在语义上却分别依赖两份不同的校准对象 `first` 与 `second`；同样，两个动态数组 `Vec` 的本体布局完全相同，却可能绑定在两个不同的自定义运行时分配器实例上。编译器面临一个核心工程张力：一方面应当最大限度共享它们重复的类型结构、字段布局与泛型代码模板，避免类型池和编译内存爆炸；另一方面又必须精确守住每个类型引用到底绑定了哪一个运行时依赖身份，防止跨对象混用导致安全边界失守。

为此，Flurry 将运行时依赖类型的内部表示拆分为清晰的两层：**底层是可全局 intern 的不可变带洞结构（`TypeCore`），引用端则通过轻量替换表（`substitution`）把每个洞绑定到具体的运行时依赖身份或编译期实参**。共享底层结构只消除重复表示，绝不抹去对象身份。

---

## 语法

```text
quote_decl_clause -> quote decl_clause
lift_type -> lift expr
normal_form_head_application -> expr<argument*>
```

上述三种表面语法用于向编译器表达运行时依赖与类型参数化关系：

- **`quote_decl_clause`**：在 `where` 子句中引入运行时依赖参数（例如 `where quote calibration: lift *Calibration`），使其参与类型身份与操作环境交付。
- **`lift_type`**：将运行时值位置的类型提升为依赖参数类型契约，标明该参数以运行时对象身份而非编译期常量值参与类型依赖。
- **`normal_form_head_application`**：在类型应用处传入具体的依赖路径或类型实参（例如 `Sensor<first.ref>`）。

编译器内部使用的**模板洞（hole）、共享不可变模板（`TypeCore`）与引用端替换（`substitution`）均不增加任何新的源语言语法**。运行时依赖类型的完整用户级语义规则与安全边界见[运行时依赖类型](../type/runtime-dependent-type.md)。

---

## 正式定义

### 类型依赖、身份相等与稳定路径检查

1. **依赖身份与对象内容严格分离**：一个类型既可以依赖编译期可计算的 `comptime` 输入，也可以依赖具有运行时身份（runtime identity）的普通对象。后者进入类型身份与操作环境契约，但**绝不因此变成编译期已知内容**——编译器在类型检查期间不得假设或读取该对象的运行时字段值。
2. **相同类型与相同内容不构成同一身份**：两个运行时对象即使拥有完全相同的静态类型、在当前时刻保存完全相同的字段数值、甚至拥有看起来相似的成员访问路径，都不足以证明它们是同一个依赖身份。一个类型引用一旦绑定到某个依赖对象，就不能为了迁就另一个函数签名或接口期望而被静默改绑。
3. **构造运行时依赖的稳定路径协议**：在类型应用点构造运行时依赖时，编译器必须按顺序执行三步校验：
   - 先依据被调或目标声明的签名识别出 `quote` 实参位置；
   - 检查传入的表达式路径是否**稳定（stable）**，再据此建立引用端环境替换；
   - **禁止以可变 `var` 局部槽位直接作为身份**：对于可以被重新赋值的可变局部绑定（`var`），不能直接拿局部槽位编号去代表它在所有赋值点上的值身份，编译器也不得背着用户隐式分配临时快照来掩盖可变性。诊断必须明确指出该绑定是可变的，并提示用户先用不可变的 `let` 绑定固定本次读取结果后再传入 `quote`。
   - **取址可达性与成对消去**：当 `quote` 实参包含取址操作（`.ref`）时，必须核验目标存储位置的可达性与存活边界；若路径中出现成对的取址与解引用（例如 `p.ref.*`），必须先执行成对消去，再对规约后的真实路径判定稳定性。

### 本体（Body）与操作环境（Environment）

Flurry 明确分离一个依赖类型值的**数据本体**与**操作环境**：

- **零冗余指针开销**：值本体仅保存属于该类型自身的物理数据字段；操作环境则负责在方法调用、索引访问或清理（`Drop`）时提供解释这些数据所需的依赖对象。当多个值位于同一个外层作用域或同一个父结构体中并共享同一依赖身份时，它们可以从共同外层直接取得该环境，**语言不要求在每个子值本体中逐个嵌入隐藏的依赖指针**。
- **“知道身份”与“能够取得”是两项独立要求**：在某个使用点静态知道一个类型依赖于身份 `R_first`，并不自动保证该使用点在运行时能够合法访问到 `R_first` 对应的对象。当依赖类型值跨越函数调用、返回值传递或闭包捕获边界时，编译器必须单独验证合法的环境交付路径（例如作为外层参数、调用环境或显式携带者交付）。此外，作为类型依赖参数被引用，**绝不会自动延长被依赖对象的内存生命周期**。

### 类型完成条件

一个具体实例准备进入 IIR 时，其所有类型引用必须满足三项完成条件：

1. **Comptime 部分全部求值完成**：类型中依赖编译期输入的部分必须已全部计算出最终结果，不存在未决的普通类型计算或未解决的必需推断变量。
2. **Runtime 依赖合法留存**：类型中的运行时依赖项仍然可以是当前实例的形参、局部不可变绑定或已交付操作环境中的符号项，完全无需强行转化为编译期常量。
3. **保留范式头且区分“全替换”与“去洞重写”**：合法保留的范式头（如 `Identity<T>`）同样属于已完成的类型结果，不能为了“消除内部表示中的洞”而擅自展开范式函数体，也不能试图读取运行时对象的当前内容。更关键的是，“类型引用中每个模板洞都拥有合法替换”与“把共享模板暴力改写成完全无洞的独立深拷贝对象”是两件截然不同的事——前者既保持了完整的实例化类型关系，又守住了模板共享的编译期性能红利。

---

## 常见示例

### 同一类型结构，不同校准依赖

```flurry
use std.prelude.*;

struct Calibration {
    offset: i32,
}

struct Sensor
where quote calibration: lift *Calibration
{
    value: i32,

    fn measure(*self) -> i32 {
        self.value.* + calibration.offset.*
    }
}

fn show_sensor(sensor: *Sensor<calibration>)
where quote calibration: lift *Calibration
{
    println("{}", sensor.measure());
}

test distinct_calibrations {
    let first = Calibration { offset: 3i32 };
    let second = Calibration { offset: 8i32 };
    let first_sensor = Sensor<first.ref> { value: 10i32 };
    let second_sensor = Sensor<second.ref> { value: 10i32 };

    show_sensor(first_sensor.ref);
    show_sensor(second_sensor.ref);
}
```

运行输出 `13` 与 `18`。调用 `show_sensor(first_sensor.ref)` 时，类型匹配自动从实参类型中恢复出 `calibration` 对应的依赖身份为 `first.ref`，并在运行期把该环境交付给 `measure` 读取 `calibration.offset.*`。

在编译器内部，上述两个传感器变量共享完全相同的不可变 `TypeCore`，仅在引用端持有互异的 `substitution`（其中 `H0` 表示模板洞，`R_first` 与 `R_second` 表示内部语义依赖身份，而非源代码字符串）：

```text
共享不可变 TypeCore：Apply(SensorDeclaration, [H0])
模板洞签名：         H0 : runtime dependency, lift *Calibration

first_sensor  的 TypeRef：(core_id, { H0 ↦ R_first })
second_sensor 的 TypeRef：(core_id, { H0 ↦ R_second })
```

虽然两个 `TypeRef` 指向同一个 `core_id`，类型相等检查仍必须继续核对它们在 `H0` 槽位上的替换项 `R_first` 与 `R_second`，绝不能仅凭 `core_id` 相同就错误地认定两个传感器类型相等。

### 跨函数保持已固定依赖

接续上例中的 `Calibration` 与 `Sensor` 声明：

```flurry
fn forward_sensor(sensor: Sensor<calibration>) -> Sensor<calibration>
where quote calibration: lift *Calibration
{
    sensor
}
```

形参类型与返回类型引用同一个 `calibration` 绑定。按值移动 `sensor` 的数据本体时，它的依赖身份原封不动地随返回值延续，绝不会在边界处被静默替换为另一份校准对象；同时调用边界必须继续维持后续操作所需的环境交付关系。

### 运行时依赖不强制增加逐值字段

```flurry
struct SensorPair
where quote calibration: lift *Calibration
{
    first: Sensor<calibration>,
    second: Sensor<calibration>,
}
```

在 `SensorPair` 中，`first` 与 `second` 共享外层声明的同一个 `calibration` 依赖身份。它们在物理内存布局上仅各自保存一个 `i32`（`value` 字段），操作时统一从外层 `SensorPair` 的交付环境取得校准对象，不强制每个子字段各塞一个指针。当然，这种布局共享并不授权任何不安全的优化：只要涉及环境取得或资源清理，对应的环境交付计划与生命周期有效性依然必须严格兑现。

### 拒绝例：可变 `var` 绑定与跨依赖身份混用

```flurry
-- 拒绝例 1：不能将相同结构但不同校准身份的传感器混用在同一期望类型中
fn reject_mismatched_identity() {
    let first = Calibration { offset: 3i32 };
    let second = Calibration { offset: 8i32 };
    var slot: Sensor<first.ref> = Sensor<first.ref> { value: 10i32 };
    slot = Sensor<second.ref> { value: 10i32 };
}

-- 拒绝例 2：不能直接向 quote 参数传入可改绑的 var 局部槽位
fn reject_mutable_quote_binding() {
    let first = Calibration { offset: 3i32 };
    let second = Calibration { offset: 8i32 };
    var current: *Calibration = first.ref;
    let sensor = Sensor<current> { value: 10i32 };
    current = second.ref;
    let _ = sensor.measure();
}
```

在拒绝例 1 中，尽管 `first` 与 `second` 类型相同，但 `Sensor<first.ref>` 与 `Sensor<second.ref>` 的引用端替换分别为 `R_first` 与 `R_second`，两者互不相等，赋值必须被拒绝。在拒绝例 2 中，`current` 是可改绑的 `var` 绑定，直接作为 `quote` 实参会在重新赋值 `current = second.ref` 后破坏依赖身份稳定性；编译器必须拒绝该写法并提示改用不可变 `let pinned = current;` 固定本次读取。

### 成对取址/解引用消去与字段投影稳定路径

在检查 `quote` 实参路径稳定性以及构建隐式析构的环境交付计划时，编译器必须先消去成对的 `.ref.*`，再精确保留不可变字段投影序号与取址语义：

```flurry
struct DualCalibration {
    left: *Calibration,
    right: *Calibration,
}

fn measure_right_only(pair: DualCalibration) -> i32 {
    -- pair.right 是不可变路径上的精确字段投影（字段序号 1）
    let sensor = Sensor<pair.right> { value: 20i32 };
    sensor.measure()
}

fn pin_before_quote(first: *Calibration, second: *Calibration, use_first: bool) -> i32 {
    var chosen: *Calibration = first;
    if not use_first {
        chosen = second;
    }
    -- 先以不可变 let 固定本次读取结果，再传入 quote 参数
    let pinned: *Calibration = chosen;
    let sensor = Sensor<pinned> { value: 5i32 };
    sensor.measure()
}
```

在 `measure_right_only` 中，`pair.left` 与 `pair.right` 拥有完全相同的静态类型 `*Calibration`，但环境交付计划必须把 `Sensor<pair.right>` 的取得路径精确编码为“从局部槽位 `pair` 投影字段 1（`right`）”，而不能只记成“局部槽位 `pair`”；当 `Sensor` 在作用域退出时若触发隐式 `Drop`，或被内联到调用者中导致 `pair` 重排槽位，该字段投影序号必须随交付计划同步保留。在 `pin_before_quote` 中，通过 `let pinned = chosen;` 将可变 `var` 的当前值冻结到不可变绑定后，即可合法满足 `quote` 实参的稳定路径要求。

### 分配器范式下的两层表示与默认全局零开销

Flurry 标准库中 `Box`、`Vec`、`String` 等分配型容器均建立在本章的两层类型表示之上：

```flurry
struct ManagedBuffer
where
    T,
    .A: Type = std.mem.DefaultAllocator,
    requires A :- std.mem.Allocator,
    quote .allocator: lift *A = std.mem.DefaultAllocator.default
{
    len: usize,
}
```

在上述设计中，所有使用不同自定义分配器 `arena_a.ref` 与 `arena_b.ref` 的 `ManagedBuffer<u32, .A = Arena, .allocator = ...>` 共享完全相同的不可变 `TypeCore` 布局与结构定义，仅在引用端 `substitution` 中分别绑定 `R_arena_a` 与 `R_arena_b`：

- 当使用默认参数 `.allocator = std.mem.DefaultAllocator.default` 时，环境交付计划直接指向静态只读全局句柄，容器本体不增加任何分配器指针字段，方法调用也无需额外传递隐藏环境参数；
- 当使用自定义局部分配器 `arena_a.ref` 时，类型系统在编译期阻止把 `arena_a` 管理的容器与 `arena_b` 管理的容器混用，同时在方法调用与隐式 `Drop` 路径上按环境交付计划精确传递 `arena_a.ref`。

### 环境交付计划的内联与降码同步更新示例

设想一个包含字段投影与隐式析构的调用链，说明为什么环境交付计划必须在所有中层变换中随局部槽位同步改写：

```flurry
struct ArenaTag {
    id: u32,
}

struct ScopedHandle
where quote tag: lift *ArenaTag
{
    slot: u32,
}

impl Drop for ScopedHandle<tag>
where quote tag: lift *ArenaTag
{
    fn drop(*self) {
        let _ = tag.id.*;
    }
}

struct TagPair {
    primary: *ArenaTag,
    backup: *ArenaTag,
}

fn use_backup_handle(pair: TagPair) {
    let handle = ScopedHandle<pair.backup> { slot: 1u32 };
    let _ = handle.slot;
    -- 作用域退出时隐式调用 ScopedHandle.drop，其环境交付计划必须读取 pair.backup（字段 1）
}
```

如果下游优化器把 `use_backup_handle` 内联到调用者函数中，并将原先位于局部变量槽 0 的 `pair` 重排为调用者栈帧中的局部槽 4（或将其拆包为标量 `pair_primary` 与 `pair_backup` 两个独立槽位）：

1. 当 `pair` 整体迁移到槽 4 时，交付计划必须同步从 `Slot(0).Field(1)` 更新为 `Slot(4).Field(1)`；
2. 当 `pair` 经标量替换（SROA）拆为两个标量局部槽时，交付计划必须同步折叠为指向 `pair_backup` 对应槽位的直接读取，绝不能误指到类型同样为 `*ArenaTag` 的 `pair_primary`；
3. 当路径带有 `.ref`（如 `first.ref`）时，取址语义随目标对象的新栈帧槽位同步更新，保证 `measure` 与 `drop` 在整个生命周期中始终访问同一地址。

### 作用域内合法消费与跨边界悬空依赖拒绝

对比依赖对象在作用域内合法结束生命周期与企图跨越边界携带悬空环境逃逸两种情形：

```flurry
-- 正例：局部校准对象在 Sensor 使用与清理期间始终存活，环境交付完全合法
fn valid_scoped_dependency() -> i32 {
    let local = Calibration { offset: 4i32 };
    let sensor = Sensor<local.ref> { value: 1i32 };
    sensor.measure()
}

-- 拒绝例：local 在函数返回时销毁，引用 local.ref 的 Sensor 若逃出作用域将导致环境悬空
fn invalid_escaping_dependency() -> Sensor<local.ref> {
    let local = Calibration { offset: 4i32 };
    Sensor<local.ref> { value: 1i32 }
}
```

在 `valid_scoped_dependency` 中，`sensor` 在 `local` 销毁之前完成测量并结束生命周期，因此环境交付计划指向当前栈帧上的 `local.ref` 完全合法。相反，在 `invalid_escaping_dependency` 中，函数返回类型试图引用仅存在于函数体内部的 `local.ref`——既违反词法作用域与接口边界，也破坏了**“知道依赖身份”与“在调用点能够合法取得且对象仍然存活”**的双重要求。编译器在签名与环境可取得性核验阶段必须直接拒绝此类悬空依赖逃逸。

### 成对 `.ref.*` 消去示例

当 `quote` 实参路径中出现冗余的取址与解引用配对时，编译器先执行成对消去，再对真实底层路径执行稳定性判定：

```flurry
fn canonical_ref_deref(cal: *Calibration) -> i32 {
    -- cal.ref.* 先消去成对的 .ref.*，归约为不可变参数路径 cal
    let sensor = Sensor<cal.ref.*> { value: 15i32 };
    sensor.measure()
}
```

经过成对消去后，`cal.ref.*` 归一为稳定不可变参数 `cal`，因此与 `Sensor<cal>` 拥有完全一致的依赖身份与环境交付计划，不会因为表面多了一对 `.ref.*` 而产生虚假的身份不等或冗余的栈槽取址操作。

---

## 与 Rust / Zig / C / C++ 的关键差异

- **C / C++ / Zig / Rust**：C 语言惯用“裸句柄 + 显式上下文指针”手动配对；C++ 往往把上下文指针直接存进每个有状态对象内部；Zig 常借助显式传递的上下文参数（如 `std.mem.Allocator`）在每次方法调用时手动喂入依赖；Rust 则结合生命周期参数、类型标记或容器内持有分配器字段来管理类似关系。Flurry 则直接在类型系统的依赖层保存运行时对象身份，使静态类型检查能够防止跨对象混用，同时允许多个值共享外层环境而免除逐值指针开销。因此，绝不能把 Flurry 的运行时依赖简化理解为上述语言中的普通静态类型参数。详细对照见[运行时依赖类型的对照](../type/runtime-dependent-type.md#与-rust--zig--c--c-的关键差异)。
- **表示层定位**：本章规范的两层类型结构属于**编译器内部表示与验证契约**，它本身不为 Flurry 源程序增加新的泛型类别、隐藏对象头字段或运行时反射接口。

---

## 运行时实现设计引导

1. **按需合成环境交付计划**：对操作实际消费到的运行时依赖，编译器生成具体的环境取得计划（`EnvironmentPlan`）——从函数隐藏环境形参、外层聚合作用域、合法全局只读位置（如默认全局分配器 `std.mem.DefaultAllocator.default`）或封闭携带者中取得对象。同一个依赖身份在不同调用路径中可以有不同的合法取得方式；**取得路径属于交付计划细节，绝不进入类型身份相等判定**。
2. **字段投影与取址语义在全路径上保持一致**：普通函数调用、trait 方法见证以及作用域退出时的隐式析构（`Drop`），必须准确取得同一个绑定路径上的运行时值。例如，如果结构体 `pair` 的两个字段 `left` 和 `right` 都具有类型 `*i32`，而传入 `quote` 的路径是 `pair.right`，那么后续隐式析构同样必须读取 `pair` 右侧字段保存的指针——交付计划必须精确记录字段序号（projection index），绝不能偷懒只记录 `pair` 的局部槽位编号。同理，传入 `item.ref` 时交付计划必须保留取址操作。当优化器执行函数内联或代码重放并重排局部槽位时，必须同步更新环境交付计划，完整保持原有的字段投影与取址语义。
3. **代码模板共享与环境独立传递**：多个调用点共享同一份编译期生成的机器码模板时，每次调用仍须独立传入各自的运行时操作环境；绝不能因为两次调用源自同一段源码模板，就复用上一次执行时捕获的具体对象指针。
4. **本体布局与操作依赖解耦**：结构体或容器的物理内存布局（`sizeof` / `alignof`）仅依赖真正影响物理表示的输入（如元素类型、静态长度）。若某个运行时依赖仅用于方法操作或内存释放而不参与本体字段存储，绝不应将其无条件加入布局依赖图。涉及值相关动态大小时，仍须生成合法的运行时表示与尺寸计算计划，不可与“编译器尚未完成 comptime 类型计算”混为一谈。

---

## 编译器实现引导

### 三种占位的严格分离

编译器内部必须将以下三种看似都像“变量/洞”的结构用完全独立的数据类型分开表示，严禁混用槽位编号空间：

| 内部对象 | 语义含义 | 推导器能否自由赋值 |
|---|---|---|
| **模板洞（Hole）** | 不可变 `TypeCore` 暴露的显式参数接口槽位 | **否**；仅通过引用端 `substitution` 解释，绝不原地修改共享节点 |
| **Runtime Binder 项** | 已确立的运行时对象稳定身份与作用域绑定 | **否**；不可重新选择或改绑至另一对象 |
| **推断元变量（Metavariable）** | 单次调用或候选试探内临时新建的可求解未知项 | **是**；在其约束允许的合法范围内由 solver 求解 |

同时，定义端声明的刚性泛型参数（rigid parameter）同样不能被当作本次调用的自由推断变量。一切临时推断状态必须封闭在局部 solver 中，绝不写入跨边界共享的 `TypeCore`。

### 两层表示与构造算法

以下伪代码示意核心数据结构与构造协议（不强制限定具体语言枚举或内存布局）：

```text
TypeCore = immutable_type_term + ordered_hole_signature
TypeRef  = (interned_core_id, substitution)
EnvironmentPlan[dependency_identity] = legal_access_path

make_type_reference(expression, context):
    elaborate the required type computation
    evaluate required comptime inputs; preserve valid normal-form heads
    collect runtime dependency terms without reading runtime contents
    abstract parameter/dependency positions into scoped holes with ordered signatures
    validate each substitution entry against its hole's kind, phase, and prior holes
    intern the immutable TypeCore
    return TypeRef(core_id, substitution)
```

构造过程中须严守两项细节：

1. **有序洞签名与语义域隔离**：统一类型项保存声明身份、类型构造器、静态输入与合法范式。有序洞签名（`ordered_hole_signature`）不仅说明每个洞属于类型参数、comptime 值还是 runtime 依赖，还表达洞之间的前置依赖关系——靠后的洞替换必须在靠前洞替换已建立的上下文中接受校验。不同语义域绝不能仅靠相同整数下标混在一起。
2. **重复依赖保真与禁止伪共享**：若同一个运行时依赖在类型中多次出现（例如 `SensorPair` 中的两个字段引用同一 `calibration`），必须映射到同一个洞以保持“两者身份相等”的约束。规范化洞编号时允许对局部 binder 做一致性 α-重命名以提高共享率，但**严禁为了提升 intern 命中率而把两个本来不同的外部对象合并成同一个槽位**。

### 两层表示的结构关系图

```mermaid
flowchart TD
    C["共享不可变 TypeCore（全局 Interner）<br/>Apply(Sensor, [H0: runtime lift *Calibration])"]
    R1["TypeRef 1（first_sensor）<br/>(core_id, { H0 -> R_first })"]
    R2["TypeRef 2（second_sensor）<br/>(core_id, { H0 -> R_second })"]
    E1["EnvironmentPlan 1<br/>R_first -> local_slot(first) + take_ref"]
    E2["EnvironmentPlan 2<br/>R_second -> local_slot(second) + take_ref"]
    R1 --> C
    R2 --> C
    R1 -.交付路径.-> E1
    R2 -.交付路径.-> E2
```

### 无捕获替换组合（Capture-Avoiding Composition）

当一个带洞类型引用需要跨越作用域或实例化边界进行二次替换时，替换组合定义为：

```text
compose(sigma, theta)[hole] = substitute_capture_avoiding(sigma[hole], theta)
```

其中 `theta` 将 `sigma` 值域中的局部引用映射到新上下文；穿越内部 binder 时必须同步调整 de Bruijn 索引或执行一致性改名，防止发生变量捕获。例如，当外层函数 `forward_sensor` 持有 `SensorPair<calibration>`（其中 `sigma = { H0 ↦ Binder(calibration) }`），而在调用点 `forward_sensor` 被以 `theta = { Binder(calibration) ↦ R_first }` 实例化时：

1. 组合计算 `compose(sigma, theta)[H0] = substitute_capture_avoiding(Binder(calibration), theta) = R_first`；
2. 底层 `SensorPair` 与内部两个 `Sensor` 字段的不可变 `TypeCore` 节点保持原样零拷贝复用；
3. 仅生成指向同一 `core_id`、替换表为 `{ H0 ↦ R_first }` 的新 `TypeRef`，避免重建整棵类型树。

实现上允许保存惰性组合链、在观察特定洞时按需解引用并在深度超过阈值时压缩，但无论采用何种存储策略，其外部语义必须与逐项无捕获替换完全一致。

构造指向新环境的引用只产生新的 `TypeRef` 或局部 `substitution`，绝不原地修改已经 intern 的共享 `TypeCore`。在候选试探失败回退时，直接丢弃局部 `substitution` 即可，对其他引用零影响。

### 相等判定、散列与持久化缓存边界

下表总结了两层表示在比较、缓存与跨会话持久化时的精确操作契约：

| 操作场景 | 仅凭 `core_id` 能否直接结案 | 必须补充核验的完整信息 |
|---|---|---|
| **快速负向筛查 / 哈希分桶** | 可作候选桶定位，**不可作不等证明** | 存在类型等式或规范化归约时须走类型系统判定 |
| **同 `core_id` 类型相等** | **否** | 逐洞比较类型等式、comptime 值相等及 runtime identity 相等 |
| **方法调用或使用点环境核验** | **否** | 核查 `EnvironmentPlan` 在当前作用域可取得且生命周期有效 |
| **跨会话 `.flimg` 持久化** | 仅可落盘抽象后的 `TypeCore` | 将外部依赖抽象为显式参数或 `ImportTable` 稳定条目，加载时重绑定 |

- **相等判定**：比较两个 `TypeRef` 时，共享相同 `core_id` 只是快速比较的起点——仍须逐一核验相关洞槽位上的替换项，分别按照类型等式、comptime 值相等以及 runtime identity 相等进行判定。反之，两个 `TypeRef` 的 `core_id` 不同，也不能仅凭 ID 不同就永久断言语义不等（例如涉及合法类型等式或归约规则时仍须走类型系统判定）。
- **散列与查询缓存**：散列值仅用于定位候选桶，绝不能充当逻辑相等证明。不可变 `TypeCore` 模板本身可以安全全局缓存；但依赖语义结论的查询缓存必须纳入相关替换、分支前提与操作环境。使用点上的对象可取得性与生命周期有效性检查，绝不能因为模板命中缓存而被跳过。
- **跨会话持久化**：当持久缓存（如 `.flimg` 镜像）需要落盘某个引用外部依赖的类型时，必须先将外部依赖抽象为显式缓存参数或 `ImportTable` 稳定引用，在命中加载时重新绑定到当前上下文。**严禁持久化任何进程内内存地址、活动 solver 节点编号或上次调用环境的裸槽位引用**。

### IIR 入口五项必检清单与验收

在进入 IIR 之前，验证器必须对照当前实例及其有效绑定环境 Γ，逐项核验：

1. 每个模板洞均具备种类、阶段与前置依赖合法的 `substitution`；
2. 替换表中出现的所有 runtime 依赖项均由 Γ 或明确交付的操作环境绑定，不存在任何悬空依赖；
3. 解释全部替换后，类型中不存在未解决的必需推断元变量；
4. 类型中的所有必需 comptime 计算均已完成，且所有合法范式头均保留其自身身份；
5. 实例体内所有操作消费到的运行时环境均具备经过校验的合法交付路径与投影/取址计划。

该入口验证不清除合法的 runtime binder，也不要求输入已经 SSA 化；后续任何执行局部重命名、闭包转换或降码的 pass，都必须同步更新相关 `TypeRef` 的替换表与 `EnvironmentPlan`。

验收测试应完整覆盖：**`core` 相同而 `substitution` 不同、同一依赖在多槽位重复出现、嵌套 binder 的无捕获替换组合、候选试探回退、跨函数调用环境重绑定、可变 `var` 路径拒绝、字段投影/取址在析构路径上的精确保持，以及本体布局与操作环境分离**。性能计量时，intern 成本按实际访问的共享结构计费，而替换组合深度与语义相等求解耗时应单独统计，绝不能把所有类型比较草率宣称为一次指针或整数比较。
