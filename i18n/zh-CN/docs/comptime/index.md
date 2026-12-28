# 编译时计算

**语言：** [English](../../../../docs/comptime/index.md) · 简体中文

## Intro

在系统编程语言中，编译时计算常面临表达力与类型安全之间的权衡：词法预处理与文本宏虽灵活却游离于类型系统之外，受限常量求值又难以支撑复杂的类型构造、元编程与领域特化。Flurry 将编译时计算（`comptime`）设计为语言的一等公民：编译时代码与运行时代码共享同一套核心语法与类型体系，同时通过显式的执行阶段标记清晰划分编译期与运行期边界。

从程序执行的视角看，Flurry 程序中的计算自然分为两部分：

- **编译时完成的部分**：由编译器在翻译期求值，其结果可以决定类型、布局、分支选择、循环展开、元数据属性与代码生成；
- **运行时保留的部分**：依赖真实运行时输入或外部效应的计算留在生成的目标程序中执行。

更关键的是，即使某个编译时输入在定义端尚未知晓，编译器也并非束手无策。借助操作契约与命题类型约束（PTC），知道一个未定结果满足什么性质，往往已经足以在定义端完成下游全部类型与资源检查，而不必先把该结果的具体值完整算出。

## 无指针模型与值引用接收者（`ComptimeSlots`）

Flurry 的 comptime 阶段**全面禁用源语言指针类型及操作**（`*T`、`*self`、`.ref`、`.*`）。这一设计从根本上杜绝了宿主编译期内存地址泄漏到目标程序、跨阶段悬垂指针以及编译期与运行期内存模型混淆的风险。

在没有源语言指针的前提下，comptime 方法仍需支持就地读取和修改调用方对象（例如构建器模式、向 `meta.List<T>` 追加元素、累加计数器等）。Flurry 通过**值引用接收者语义**满足这一需求：

1. **内部槽位身份，不暴露指针**：解释器（`ComptimeVm`）内部以 `ComptimeSlots` 维护局部变量与接收者的存储身份，但该内部机制绝不向源语言暴露任何指针类型、内存地址或解引用操作，也不要求相关类型实现 runtime 的 `Copy` 或 `Clone` 协议。
2. **方法声明统一写 `self`**：comptime 方法接收者必须写为 `self`，声明中的 `*self` 一律直接拒绝（runtime 方法仍可正常使用 `*self`）。
3. **共享调用方存储身份与写回检查**：调用 comptime 方法时，`self` 在本次调用期间共享调用方对象的存储身份。对 `self` 字段的赋值在右值求值完毕后，经执行预算与路径合法性检查直接写回调用方槽位。
4. **`let` 与 `var` 接收者边界**：
   - `let` 接收者允许读取并就地更新对象字段（`self.ready = true`），但**不能**在方法内对 `self` 做整值重新绑定（`self = other`）；
   - `var` 接收者既允许字段更新，也允许在方法内对 `self` 做整值替换。
5. **严格禁止活动引用逃逸**：活动的值引用仅存活于当前 comptime 方法调用作用域内，**绝不能**冻结为常量、逃逸进闭包捕获快照，或进入任何 runtime 路径。

下面的例子展示了无指针值引用语义下的编译期构建器与 CMTT 代码生成：

```flurry
struct Builder { ready: bool }

impl Builder {
    comptime fn build(self) -> < |- bool> {
        self.ready = true;
        let ready = self.ready;
        '(ready)
    }
}

comptime fn generate() -> < |- bool> {
    let builder = Builder { ready: false }
    let code = builder.build();
    if builder.ready { code } else { '(false) }
}

fn generated() -> bool { ~<generate()> }
```

`builder.build()` 通过 `self` 直接将调用方 `builder.ready` 翻转为 `true`；方法返回后，调用方立即可观察到 `builder.ready == true`，并最终将生成的代码片段 `'(true)` 拼接进 runtime 函数 `generated`。

### 无指针 `self` 值引用的生命周期与读写规则

为避免把 comptime 的 `self` 误解为按值拷贝或隐式指针，以下五条规则给出完整操作边界：

1. **槽位绑定（Slot Aliasing）**：进入 `obj.method(...)` 时，解释器将方法参数 `self` 绑定到调用方对象在 `ComptimeSlots` 中的槽位标识；方法内所有 `self.field` 读取与写入都直接作用于该调用方槽位。
2. **先算右值再写回**：执行 `self.field = rhs` 时，先完整求值右侧表达式 `rhs`（包括其中可能发生的提前 `return` 或错误传播），再对目标路径做合法性与执行预算检查，最后提交写回。若右值求值提前返回或校验失败，调用方原槽位保持不变。
3. **`let` 与 `var` 接收者的精确差别**：
   - 当调用方对象由 `let obj = ...` 绑定时，可以通过 `self.field = ...` 更新其字段，但禁止在方法内对 `self` 做整值替换（`self = new_obj`）；
   - 当调用方对象由 `var obj = ...` 绑定时，既允许更新字段，也允许整值替换 `self = new_obj`。
4. **作用域严密绑定**：方法一旦返回，该 `self` 槽位引用即刻失效；绝不允许将其保存在外部闭包捕获、常量物化结果或返回给 runtime 代码。
5. **与 runtime 方法并存**：同一结构体完全可以同时实现 runtime 方法（使用 `*self` 或 `self`）与 comptime 方法（仅允许 `self`，拒绝 `*self`），两者由各自阶段的调用规则与检查路径独立处理。

下面的示例演示 `meta.List<T>`、`struct Schema { word: Type }` 以及 `BitVec` 切片写回在无指针 comptime 语义下的具体行为：

#### `meta.List<T>` 的独立快照与就地修改

```flurry
comptime fn list_snapshot_semantics() -> bool {
    var items: meta.List<bool> = [true];
    -- 按值读取取得独立快照，后续修改 items 不影响 snapshot
    let snapshot = items;
    items.append(false);
    snapshot.len() == 1 and items.len() == 2
}
```

上例中：
- `let snapshot = items;` 在 comptime 语义下产生独立列表快照，不需要为 `meta.List<T>` 声明 runtime `Copy`；
- `items.append(false)` 通过 `self` 值引用直接更新调用方的 `items` 槽位，但完全不改变已读出的 `snapshot`；
- 同样的规则完整适用于 `meta.List<Type>` 以及任意深度的嵌套列表（例如 `meta.List<meta.List<Type>>`）；所有读写与合法性校验均消耗 invocation 预算，校验失败时原槽位保持回滚前的完整状态。

#### 含 `Type` 字段结构体的值引用更新

```flurry
struct Schema {
    word: Type,
}

impl Schema {
    comptime fn set_word(self, next: Type) {
        self.word = next;
    }
}

comptime fn update_schema() -> bool {
    var schema = Schema { word: u32 };
    let first = schema.word;
    schema.set_word(u64);
    first == u32 and schema.word == u64
}
```

`first` 在修改之前读出 `u32`，后续 `schema.set_word(u64)` 通过 `self` 值引用更新 `schema.word` 而不影响 `first`。这一编译期值语义绝不授予 `Type` 自动 runtime `Copy`，也不允许 `Schema` 或其 `Type` 字段跨越进入 runtime 存储。

#### `BitVec` 切片在 comptime 中的顺序写回

```flurry
struct BitFrame {
    bits: BitVec<8>,
}

impl BitFrame {
    comptime fn patch_low_nibble(self, low: BitVec<4>) {
        self.bits[0..4] = low;
    }
}

comptime fn check_bitvec_writeback() -> bool {
    var frame = BitFrame { bits: 0b1010_0000'bitvec };
    frame.patch_low_nibble(0b0101'bitvec);
    frame.bits == 0b1010_0101'bitvec
}
```

`BitVec` 切片写回在 `var` 绑定、结构体字段及 `self` 值引用上遵循一致的求值顺序：
1. 先固定目标槽位身份；
2. 按源码顺序依次计算切片范围与右值（即使切片范围为空，右值仍照常求值）；
3. 核验目标位宽、索引边界与表示合法性；若此前已经提前 `return`，则不执行后续右值或写入；
4. 保留所有未选中位，仅将选中范围替换为右值位并提交写回。

#### comptime 指针的明确拒绝边界

以下写法在编译期类型检查与 `ComptimeVm` 中均被直接拒绝：

```flurry
struct BoxedFlag { flag: bool }

impl BoxedFlag {
    -- 拒绝 1：comptime 方法声明不允许 *self
    comptime fn bad_ptr_self(*self) -> bool {
        self.flag.*
    }
}

-- 拒绝 2：comptime 函数签名不允许指针形参，函数体也不允许 .ref / .*
comptime fn bad_ptr_param(p: *bool) -> bool {
    p.*
}

-- 拒绝 3：不允许通过泛型 comptime 函数在实例化后引入指针操作
comptime fn bad_generic_ref(x: T) -> *T where T {
    x.ref
}
```

### 常见类型在无指针 comptime 中的行为

以下五类核心数据结构与操作均统一服从上述无指针值与值引用语义：

| 类别 | Comptime 存储与更新语义 | 阶段与安全边界 |
| --- | --- | --- |
| **普通结构体与方法** | 经 `self` 值引用直接读取与修改字段，无需 runtime `Copy`/`Clone` | 禁止 `*self`、`.ref`、`.*`；活动值引用不得逃逸 |
| **任意精度 `Integer` 与精确 `Float`** | 可在 comptime 局部变量与结构体字段中自由读写与更新，无需因大数内部表示而声明 runtime `Copy` | 大数复制与算术消耗执行预算；禁止逃逸到 runtime 存储或物化常量 |
| **内置 `meta.List<T>`（含 `List<Type>` 与嵌套列表）** | 按值读取取得独立列表快照；后续替换原槽位或经 `self` 方法（如 `append`）更新调用方列表，**不改变**先前已读出的独立快照 | 读写与校验计入 invocation 预算；写入前校验失败时回滚保留原槽位；不授予任何 runtime `Copy` 能力 |
| **含 `Type` 字段的聚合结构**（如 `struct Schema { word: Type }`） | 可按值或经 `self` 值引用读写与更新，完整保留字段的 `Type` 身份；先前单独读出的 `Type` 值不随原结构字段后续修改而改变 | 不授予 `Type` 自动 runtime `Copy`；禁止把 `Type` 或含 `Type` 字段的结构带入 runtime 存储 |
| **`BitVec` 切片写回**（`var` 绑定、结构体字段及 `self` 值引用） | 先固定目标槽位，再按源码顺序计算选择范围与右值，最后保留未选中位并提交写回；空范围仍求值右值 | 宽度、边界与表示合法性照常检查；提前 `return` 不执行后续右值或写入 |

下面两个示例分别展示结构体状态更新与大整数 `Counter` 在无指针语义下的写法：

```flurry
struct Cell { value: bool }

impl Cell {
    comptime fn set(self, next: bool) {
        self.value = next;
    }
}

comptime fn compute() -> bool {
    var cell = Cell { value: false };
    cell.set(true);
    cell.value
}
```

```flurry
struct Counter { value: Integer }

impl Counter {
    comptime fn increment(self) {
        self.value = self.value + 1;
    }
}

comptime fn count() -> Integer {
    var counter = Counter { value: 1000000000000000000000000000000000000000000 };
    counter.increment();
    counter.value
}
```

对于泛型 `comptime fn` 与方法，编译器在实例化后的 invocation 中核验具体类型的结构、纯度与预算契约，**绝不允许借泛型参数把 `*T` 或 `p.*` 等指针操作偷渡进 comptime**。任何 `comptime fn` 只要在签名、方法接收者出现 `*self`、指针形参，或在函数体中执行 `.ref` / `.*`，均在编译期与 `ComptimeVm` 中直接拒绝。

## 局部 `const`、结构类型观察与闭包快照

### 局部 `const` 与跨阶段物化

runtime 函数正文中的局部 `const` 声明支持所有可编译时求值的标量、`Type`、元组与名义聚合数据，并支持不可反驳的解构绑定。求值在编译期完成后直接交付物化结果，**不在目标代码中留下 runtime initializer**；初始化表达式严禁读取 runtime 参数或局部状态，也严禁调用 runtime 函数：

~~~flurry
pure comptime fn invert(value: bool) -> bool {
    const result = not value;
    result
}

fn configured() -> bool {
    const Flag = bool;
    const (enabled, disabled): Tuple<Flag, Flag> = (invert(false), invert(true));
    const code = '(enabled and not disabled);
    ~<code>
}
~~~

在 `comptime fn` 中，局部数据 `const` 按每次 invocation 的实际输入动态建立绑定，不要求在检查函数定义时就提前获知实参。在 runtime 函数中，`Type` 类型的 `const` 允许保留外层当前泛型参数；normal-form 类型头始终保持不透明，局部类型别名绝不会令 `Identity<T>` 等价于 `T`。quoted code 走独立的代码值路径，可以与普通数据常量自由组合。

### `comptime fn` 中的不可变 `let` 与结构类型证据观察

在 `comptime fn` 中，普通不可变 `let` 绑定即使不是 `const`，也能够保留已经静态检查出的 `Type` 结构信息，供后续局部类型注解使用：

~~~flurry
comptime fn local_type() -> bool {
    let (T, enabled) = (bool, true);
    let Alias = T;
    let result: Alias = enabled;
    result
}
~~~

这种结构类型观察严格遵守以下边界：
- **穿透聚合结构**：观察可穿透已知元组与记录及其字段；即便同一聚合中的另一个字段尚待调用期间求值，也不会抹掉其他字段已经确立的类型证据。
- **保持普通绑定语义**：`let` 绑定仍保留正常的局部存储、initializer 执行与读取，不会因此变成特化输入，也绝不会提前调用 initializer 中的函数。只读别名链与块级作用域遮蔽遵循标准词法规则。
- **可变绑定与阶段边界**：可变 `var` 绑定不提供固定 `Type` 证据；runtime 函数中的普通 `let` 也不因此获得编译期阶段；normal-form 头始终保持不透明。该观察能力不等同于支持把任意调用期才动态算出的 `Type` 用作后续局部类型标注。

#### 未知条件分支（`if` / `match`）的共同证据合并

当 `if` 或 `match` 的条件在定义端未知时，编译器逐字段合并各分支**共同提供**的类型结构证据：

~~~flurry
comptime fn select_flag(flag: bool) -> bool {
    let (T, value) = if flag { (bool, true) } else { (bool, false) };
    let result: T = value;
    result
}
~~~

两个分支的元组首字段都是 `bool`，因此 `T` 保留了 `bool` 证据，而 `value` 仍由本次调用的 `flag` 决定。不同 `Type` 或不同聚合形状不会合并；观察绝不提前调用条件、guard 或分支中的函数，也不改变它们在 invocation 中的执行次序与次数。已知条件仍直接使用所选分支证据。此机制绝不允许 runtime 条件混入 comptime initializer，也不替代尚未接通的动态 `Type` 标注。

#### 局部代码块（`do { ... }`）的证据传递

局部代码块可通过不可变声明、解构和别名向上传递部分已知的类型结构信息：

~~~flurry
comptime fn observed_flag(flag: bool) -> bool { flag }

comptime fn block_local_type() -> bool {
    let (T, flag) = do {
        let descriptor = (bool, observed_flag(true));
        descriptor
    }
    let result: T = flag;
    result
}
~~~

块内临时变量离开作用域后，已确立的 `Type` 信息仍随结果交付且不携带 `ComptimeVm` 存储；嵌套块与分支中的同名绑定彼此独立。上例的 `observed_flag` 在每次 invocation 中忠实执行一次，结构观察绝不提前调用它，也不把赋值、控制转移或未知 `Type` 函数调用当作静态求值步骤。

#### 不可变 `meta.List<T>` 的元素索引与分支前缀证据

受支持的不可变 `meta.List<T>` 同样保留已知元素的结构。当索引本身编译期已知且落在合法范围内时，取出的 `Type` 可直接用于局部类型注解：

~~~flurry
comptime fn indexed_type() -> bool {
    let types: meta.List<Type> = [bool, u8];
    let T = types[0];
    let value: T = true;
    value
}
~~~

列表观察严格核对完整列表类型身份（绝不把元组当作列表），并递归穿透嵌套列表与记录字段；其他元素尚待调用期求值时，不影响所选元素的已知信息。列表构造与索引表达式仍按源码顺序正常求值（包括未选元素的初始化与潜在失败）。未知、可变、负数或越界索引不产生固定 `Type` 证据（绝不把非法索引改成默认元素，也不展开取出的 normal-form 类型头）。

当分支返回同类型列表时，共同已知的元素按索引逐项保留：例如两支分别返回 `[bool, u8]` 与 `[bool, u16]` 时，第 0 项仍保留 `bool` 证据，第 1 项则无固定证据（递归适用于嵌套列表与记录字段）。不同长度列表仅保留**所有分支均存在的公共前缀**证据——这绝不截断实际列表值，也不把前缀长度错当成真实列表长度。条件、match guard 与选中分支仍正常执行，观察绝不执行未选分支。

#### 不可变 `let` 结构观察与 `const` 的能力对照

为避免把 `comptime fn` 中普通不可变 `let` 的结构类型观察误当成 `const` 或动态依赖类型，下表对照两者的精确边界：

| 维度 | 局部 `const` | `comptime fn` 中的不可变 `let` | `var` 可变绑定 |
| --- | --- | --- | --- |
| 初始化时机 | 编译期完成求值并物化结果（runtime 中无运行时 initializer） | 保留正常局部存储、initializer 执行与局部读取 | 保留正常局部存储与可变更新 |
| 保留静态已知 `Type` 证据 | 是（含元组／记录字段、normal-form 解构、名义容器成员） | 是（可穿透已知元组／记录、分支共同字段、`do` 块、常量索引 `meta.List`） | **否**（可变 `Type` 绑定不提供固定类型证据） |
| 是否提前调用 initializer 函数 | 必须按编译期求值执行 | **否**（观察绝不提前调用函数，不改变 invocation 执行次数与顺序） | 否 |
| 是否展开 normal-form 头 | **否**（`Identity<T>` 永不自动等于 `T`） | **否** | 否 |
| runtime 函数中是否提供编译期阶段 | 是（仅限纯编译期初始化式） | **否**（runtime 普通 `let` 不获得编译期阶段） | 否 |

#### 分支列表公共前缀观察示例

```flurry
comptime fn branch_list_prefix(flag: bool) -> bool {
    -- 两个分支列表长度不同、第 1 项不同，但第 0 项同为 bool
    let items: meta.List<Type> = if flag { [bool, u8] } else { [bool, u16, u32] };
    let First = items[0];
    let ok: First = true;
    ok
}
```

上例中：
- 第 0 项在两个分支中均为 `bool`，因此 `First` 具备固定的 `bool` 证据，合法用于局部类型注解 `let ok: First = true`；
- 第 1 项分别为 `u8` 与 `u16`，没有共同固定 `Type` 证据；第 2 项仅在 `else` 分支存在，同样没有共同固定证据；
- 这一公共前缀观察**绝不会**截断 `else` 分支实际返回的 3 元素列表，也不会把公共前缀长度 `2` 误当作列表实际长度。

### 函数值、闭包快照与条件 `const` 模式选择

#### 局部 `const` 保存函数身份与闭包环境快照

局部 `const` 可以保存 runtime 函数声明身份、固定的泛型函数实例，以及包含函数值的元组或记录（保存身份本身不调用该函数）：

~~~flurry
fn invert_runtime(value: bool) -> bool { not value }

fn selected_callback() -> bool {
    const action = invert_runtime;
    action(false)
}

fn computed_with_closure() -> bool {
    const action = do { let enabled = true; |value: bool| enabled and value };
    const result = action(true);
    result
}
~~~

对于闭包，常量物化支持按当前捕获值重建闭包环境（包括已被调用更新过的捕获字段）：
- 同一对象图内指向同一个闭包的多个引用以及嵌套共享引用保持**图内共享身份**；
- 分别构造的按值捕获闭包各自拥有独立环境；
- 每次常量物化重新分配独立的内部局部身份并建立独立快照，因此同一快照内的状态更新互相可见，但绝不会串到另一份快照：

~~~flurry
fn toggled_twice() -> bool {
    const actions = do {
        var flag = false;
        let toggle = || { flag = not flag; flag };
        (toggle, toggle)
    };
    const result = do {
        let (first, second) = actions;
        first() and not second()
    };
    result
}
~~~

上例中 `first` 与 `second` 指向同一快照中的同一个 `toggle` 闭包环境，两次调用依次将 `flag` 翻转为 `true` 与 `false`，因此返回 `true`。若分别书写两个按值捕获 `flag` 的 lambda，它们各自独立持有副本，互不影响。注意：在 `const` initializer 中创建的闭包仍属于 comptime，可供后续 `const` 计算调用，但**不能直接在 runtime 调用**；同时，捕获外部活跃指针或构成循环对象图的闭包仍被直接拒绝。

#### 条件 `const` 与编译期模式／guard 选择（`const pat if guard = init else { ... }`）

runtime 正文中的数据 `const` 支持携带模式与 guard 的编译期条件选择；匹配失败时转入位于 runtime 的发散 `else` 分支（quoted code 绑定仍要求无条件绑定）：

~~~flurry
comptime fn enabled(flag: bool) -> bool { flag }

fn configured(comptime flag: bool) -> bool {
    const found if enabled(found) = flag else { return false; }
    found
}
~~~

该构造遵循以下精确语义：
- initializer、模式内计算与 guard 全部在编译期完成；模式匹配失败时不执行 guard；仅当模式与 guard 均成功时才导出绑定（guard 对其所持闭包环境的合法更新随成功绑定保留）；严禁读取 runtime 参数或调用 runtime 函数。
- `else` 分支保留在原 runtime 控制流位置，不能访问当前声明未成功的绑定，且**必须发散**（`return`、`break`、`continue` 保留原跳转目标与作用域清理）。即便当前实例匹配成功，`else` 分支依然接受完整的类型与作用域检查。
- 带普通 `comptime` 参数的 runtime 函数先检查定义，再对各具体实例执行选择；定义端保留 initializer 结构中已有的 `Type` 证据（含元组／记录字段），使成功绑定可用于后续类型注解，同时不展开 normal-form 头，也不把缺乏证据的类型相等判断当作 `false`。

#### 局部 `const` 闭包快照与独立环境的对照

下面对照“同一快照内共享引用”与“分别按值捕获构造两个闭包”的区别：

~~~flurry
fn separate_closures() -> bool {
    const pair = do {
        var flag = false;
        let first = || { flag = not flag; flag };
        let second = || { flag = not flag; flag };
        (first, second)
    };
    const result = do {
        let (a, b) = pair;
        -- 两个 lambda 各自按值捕获了 flag 的独立副本，两次调用均返回 true
        a() and b()
    };
    result
}
~~~

在 `separate_closures` 中，`first` 与 `second` 分别构造了各自独立的按值捕获环境，因此互不干扰；而在前文的 `toggled_twice` 中，`(toggle, toggle)` 在同一对象图内两次引用同一个 `toggle` 闭包，因此物化快照完整保持图内共享身份。

需要注意以下四条闭包 `const` 边界：
1. **每次常量物化独立重建**：若同一 `const actions` 在两处独立常量上下文中分别物化，每次物化都会分配新的局部身份与独立环境快照，两份快照之间的状态变更绝不串扰。
2. **阶段隔离**：在 `const` initializer 中创建的闭包仍属于 comptime 阶段，可供后续 `const` 计算调用，但不能直接作为 runtime 闭包被调用。
3. **拒绝外部活跃指针与循环图**：捕获了外部活跃指针的闭包，以及构成循环引用的闭包对象图，均在常量物化前直接拒绝。
4. **普通函数身份保存**：`const action = invert_runtime;` 仅保存 runtime 函数声明身份（或固定泛型实例身份），保存本身绝不调用该函数，且可在 runtime 中正常通过 `action(false)` 发起调用。

#### 条件 `const` 模式选择的完整边界核查

| 场景 | 行为与规则 |
| --- | --- |
| 模式匹配失败 | 不执行 `if guard`，直接生成进入 `else` 分支的 runtime 控制流 |
| 模式匹配成功但 `if guard` 返回 `false` | 丢弃本次失败绑定，生成进入 `else` 分支的 runtime 控制流 |
| 模式与 `if guard` 均成功 | 导出绑定供后续代码使用；guard 对其所持闭包环境的合法更新随成功绑定保留 |
| `else` 分支未发散（例如仅写 `else { 0 }`） | **编译错误**：`else` 分支必须发散（如 `return`、`break`、`continue` 或发散调用） |
| 本次实例匹配成功，但 `else` 内有类型错误 | **编译错误**：即便本次实例不会走到 `else`，仍须检查 `else` 的类型与作用域 |
| `else` 试图引用当前 `const` 声明的绑定名 | **编译错误**：`else` 处于匹配失败路径，不能访问未成功导出的绑定 |
| 对 quoted code 使用条件 `const ... else` | **编译错误**：quoted code 绑定要求无条件绑定 |

#### 解构已知范式头输入与名义容器成员访问

已知的 normal-form 类型可以直接在 `const` 模式中解构其显式参数——前序类型输入为后续值参数提供域，导出的类型绑定可直接用于后续普通类型注解：

~~~flurry
pure comptime fn Descriptor<T, value: T> -> Type { T }

fn configured_from_description(comptime flag: bool) -> bool {
    const Descriptor<T, value> = Descriptor<bool, true> else { return false; }
    let checked: T = value;
    checked and flag
}
~~~

匹配仅检验 `Descriptor` 的头部身份与显式实参，**绝不调用其函数体**。嵌套 normal-form 与其中的 `Tuple` 类型模式按同一已知结构传递候选证据；不同头或未知结构不提供这些证据（不补齐任意未知 `Type` 主语的依赖模式推导）。

普通 `Type` 常量也保留定义端证据，可直接作为名义容器（如泛型 `struct`）的关联类型别名或类型成员接收者：

~~~flurry
struct Settings where T {
    pub typealias Value = T;
}

fn configured_from_alias(comptime flag: bool) -> bool {
    const Container = Settings<bool>;
    const T = Container.Value;
    let value: T = flag;
    value
}
~~~

成员访问按使用位置的普通可见性规则检查；普通数据字段访问不会因字段与类型成员同名而改变含义。当容器的值参数尚待 invocation 时，定义检查可保留已验证的构造及其外层阶段输入供成员选择使用——这不代表已形成完整 `Type`，也绝不允许将 runtime 参数提升到编译期。

## 语法

本节列出编译时计算的顶层阅读入口；`expr`、`parameter`、`result`、`clauses`、`statement` 与 `block` 复用[全局语法](../../../../docs/grammar/syntax)：

```text
comptime_function -> pure? comptime fn id(parameter*) (-> result)? clauses? block
comptime_parameter -> comptime parameter
comptime_block -> comptime { (definition | statement)* }
inline_if -> inline if expr block (else block)?
defer_expr -> defer expr
```

`comptime` 修饰函数、参数与块时，分别约束整函数执行阶段、单个形参的可用阶段与局部块内计算阶段；`defer` 显式保留尚待求值的编译期表达式（具体合法位置与约束见[Normalization 与 instantiation](./normalization-and-instantiation.md)）。

## 正式定义

### 两个执行阶段与两个编译过程

理解 Flurry 编译时体系的核心，在于将“执行阶段”与“编译过程”彻底分开：

| 概念 | 分类 | 对程序的精确含义 |
| --- | --- | --- |
| `comptime` | 执行阶段 | 计算在编译期由编译器执行，结果可参与类型、布局、属性与代码的确定 |
| `runtime` | 执行阶段 | 计算留在生成的目标程序中，在运行期执行 |
| `normalization` | 编译过程 | 检查定义体，利用已知输入与操作契约完成当前可做的编译时计算与合法性校验 |
| `instantiation` | 编译过程 | 代入具体类型与编译期实参，继续未决的编译时计算与检查，交付具体实例或结果 |

**关键辨析**：
- `normalization` 与 `instantiation` 都是**编译期过程**，同时适用于 runtime 函数与 comptime 函数——绝不能把 `normalization` 等同于 `comptime`，把 `instantiation` 等同于 `runtime`。
- 一个表达式暂时算不出具体值，可能只是缺少尚未绑定的 `comptime` 输入，这**不会**使它变成 runtime 表达式。
- 反过来，即便给普通 runtime 函数传入的全部实参恰好都是编译期常量字面量，该函数也不会因此自动变成 `comptime fn`。

### 两个执行阶段 × 两个编译过程的典型误解澄清

在阅读后续各章前，可对照下表快速排查四个最常见的概念误区：

| 常见误解 | 实际情况（规范契约） |
| --- | --- |
| “`normalization` 就是 comptime，`instantiation` 就是 runtime” | 两者**都是编译期过程**，同时作用于 runtime 函数和 comptime 函数；runtime 执行只发生在最终目标程序运行期间 |
| “表达式在定义端算不出值，就说明它是 runtime 表达式” | 表达式暂时算不出可能只是缺少尚未绑定的 `comptime` 输入；它仍属于 `comptime` 阶段，待实例化输入具备后在编译期求值 |
| “给普通 `fn` 传入常量字面量，它就会在编译期求值” | 普通 runtime `fn` 不会因实参是常量就变成 `comptime fn`；常量折叠是保持语义的后端优化，而非语言阶段提升 |
| “`comptime` 函数结果总能零成本放进目标程序” | 跨阶段交付遵守 `Splice` 协议；若 `Splice.splice` 实例包含运行时构造逻辑或副作用，运行时代价由残余实例实际决定 |

### 操作检查强度：`ordinary` 与 `loose`

- **`ordinary` 上下文**：要求规定的操作合法性检查必须在定义端 normalization 完成，依据包括子句参数约束、当前路径上的 PTC 命题以及先前操作提供的 `ensures` 结果契约。
- **`loose` 上下文**：允许指定约束检查推迟到 instantiation，但绝不免除最终检查，也不放过定义端已可确定的语法或类型错误。
- `comptime fn` 与 `comptime { ... }` 块采用 `loose`；在它们内部定义的 runtime `fn` 仍严格采用 `ordinary`（完整规则见[Normalization 与 instantiation](./normalization-and-instantiation.md)）。

### 跨阶段传递边界

当 runtime 上下文中的某个子表达式既无 runtime 义务、所需输入又在编译期已知时，编译器优先在 comptime 求值；当求值结果实际流入 runtime 数据流时，严格遵守目标类型的跨阶段转换规则：
- `comptime` 形参在运行时调用约定中被彻底擦除；
- 普通数据值跨越 comptime → runtime 边界由 `Splice` 协议治理，必要时保留 runtime 构造实例（详见[跨阶段值传递](./quoting-and-splicing.md)）。

### 本专题阅读路线

| 顺序 | 章节 | 解决的核心问题 |
| --- | --- | --- |
| 1 | [Normalization 与 instantiation](./normalization-and-instantiation.md) | 输入未知时能在定义端检查什么？`defer`、`assumes` 与 PTC 如何协作？ |
| 2 | [Comptime 函数、纯性与范式](./purity-and-normal-form.md) | 如何编写 `comptime fn`？`pure` 承诺与不展开的范式头边界是什么？ |
| 3 | [Comptime 块与 inline 控制流](./inlining-comptime-code.md) | 如何在编译时选择分支、匹配类型模式并按结构展开循环？ |
| 4 | [跨阶段值传递](./quoting-and-splicing.md) | comptime 值如何通过 `Splice` 进入 runtime？它与 `quote` / `lift` 的边界何在？ |
| 5 | [Trait 的 comptime/runtime 两相](./the-comptime-phases-of-traits.md) | 成员归属哪一相？`pure comptime trait` 与两相 trait 如何解析与保持 coherence？ |
| 6 | [案例：静态形状的张量加法](./static-shaped-tensors.md) | 形状计算、PTC 契约、诊断放置与运行时元素计算如何协同工作？ |

此外，[属性系统](./attribute.md)阐述如何用编译时 `meta.Object` 表达式描述元数据，[官方属性键集中规范](./official-attribute-keys.md)集中登记所有 `__flurry_*` 官方属性键与安全契约，[编译流水线](../compilation/phases.md)给出各编译阶段的输入输出总览。

## 常见示例

### 编译期纯计算与运行期输出分离

```flurry
pure comptime fn square(value: Integer) -> Integer {
    value * value
}

fn print_values() {
    println("{}", 1 + 23);
    println("{}", square(12));
}
```

第一行中的 `1 + 23` 在编译时算出 `24`；第二行的 `square(12)` 在编译时算出 `144`；两次 `println` 均留在运行时执行。

### 编译期分支特化与运行期数据流保留

```flurry
fn select_value(comptime first: bool, left: i32, right: i32) -> i32 {
    inline if first {
        left
    } else {
        right
    }
}
```

`first` 在编译期选定分支并从运行时参数列表中擦除；`left` 与 `right` 保留为普通运行时参数，编译期分支选择无需读取这两个运行期数值。

### 泛型浮点字面量的形成阶段

泛型函数可以通过类型约束精确声明浮点字面量的目标数值域，使同一份十进制源码字面量既能形成编译期精确 `Float`，也能直接形成指定宽度的 IEEE 754 机器浮点值：

```flurry
comptime fn decimal() -> T
where T, requires T == Float or T == f32 or T == f64
{
    1.0000000596046447753906250000000001
}

fn run() -> bool {
    const exact = decimal<Float>();
    const rounded = decimal<f32>();
    const precise = exact == 1.0000000596046447753906250000000001;
    precise and rounded'bitvec == 1065353217
}
```

这一机制遵循四条精确规则：
1. **避免二次舍入**：编译器以精确十进制与符号形式保留字面量，直到具体实参 `T` 绑定后才一次性向目标域形成值。因此 `f32` 直接从精确十进制舍入，绝不经过 `f64` 中转而引入二次舍入偏差；负零 `-0.0` 的符号同样完整保留。
2. **必须有明确浮点域证明**：类型约束必须能够证明目标 `T` 属于允许的浮点域；无约束 `T`、混入 `bool` 的联合域，以及试图通过窥探函数体反推表示的 normal-form 头，均不足以接纳浮点字面量。
3. **精确 `Float` 阶段边界不变**：精确 `Float` 可在 comptime 中形成、比较与返回，但绝不能作为普通 runtime 函数的结果或存储类型逃逸到运行时。
4. **机器浮点范围检查按实例独立**：某个 `f32` 实例因字面量溢出 `f32` 最大表示范围而报错，绝不会使同一泛型函数合法的 `f64` 实例失效。

### 泛型浮点字面量的形成与拒绝边界对照

下表汇总了泛型浮点字面量目标域约束的接受与拒绝情形：

| 目标类型约束 | 是否接纳十进制浮点字面量 | 原因说明 |
| --- | --- | --- |
| `T == Float` | 接受 | 形成精确的编译期 `Float` 值（仅限 comptime） |
| `T == f32 or T == f64` | 接受 | 保留精确十进制与符号，实例化时一次性舍入至目标宽度，避免 `f64` 中转二次舍入 |
| `T == Float or T == f32 or T == f64` | 接受 | 三个成员均属于合法浮点目标域，按实例化类型独立检查范围与精度 |
| 无约束 `where T` | **拒绝** | 定义端无法证明 `T` 属于合法浮点域 |
| `requires T == f32 or T == bool` | **拒绝** | 联合域包含非浮点类型 `bool` |
| `Identity<f64>`（不透明范式头） | **拒绝** | 不得窥探 `Identity` 的函数体来反推底层表示 |

```flurry
-- 拒绝：精确 Float 不能作为普通 runtime 函数的返回类型
fn bad_runtime_float() -> Float {
    1.25
}
```

### 阶段边界速查：什么能进 runtime，什么只能留在 comptime

| 实体或操作 | 允许在 `comptime` | 允许在 `runtime` | 备注 |
| --- | --- | --- | --- |
| `bool`、`u8`..`u64`、`i8`..`i64`、`f32`、`f64`、`str`、`Symbol` | 是 | 是 | 两阶段各有对应表示，跨界遵守 `Splice` |
| `Integer`、`Float`、`Type`、`meta.Object` | 是 | **否** | 仅编译期类型；`Integer`/`Float` 需经目标类型转换或 `Splice` 才能进入 runtime |
| `*T`、`*self`、`.ref`、`.*` | **否** | 是 | comptime 全面禁用源语言指针，改用 `self` 值引用语义 |
| `meta.List<T>`（含 `List<Type>`） | 是 | 视元素与类型契约 | comptime 下遵循独立快照与无指针值引用语义 |
| `comptime fn` / `pure comptime fn` | 是 | **否**（不可在运行期动态调用） | 结果可在编译期算出后经 `Splice` 流入 runtime |
| `fn(..., comptime x: T)` | 参数 `x` 在编译期求值 | 实例在运行期执行 | `comptime` 形参在运行时调用约定中彻底擦除 |

## 与 Rust / Zig / C / C++ 的关键差异

| 对照语言 | 对应机制与差异 |
| --- | --- |
| Rust | `const fn` 既可在常量上下文求值，也可作为普通函数在运行时调用；Flurry 将 `comptime fn` 明确划分为独立的编译时执行阶段，并与无指针值引用语义结合。[Rust Reference](https://doc.rust-lang.org/reference/const_eval.html#const-functions) |
| Zig | `comptime` 参数同样要求调用点提供编译时值；Flurry 在此基础上引入 `ordinary` 定义端契约检查与 PTC，使开放定义在实例化之前就能完成操作校验。[Zig 语言参考](https://ziglang.org/documentation/master/#Compile-Time-Parameters) |
| C11 | 无对等的一等编译时函数与类型计算机制；实际工程通常组合常量表达式、预处理宏与外部代码生成器。[C11 草案 §6.6、§6.10](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf) |
| C++ | `constexpr` 函数可参与常量求值或运行时调用；Flurry 的 `comptime fn` 严格属于编译时阶段，与 runtime 函数保持显式边界。[C++ 工作草案](https://eel.is/c++draft/dcl.constexpr) |

## 运行时实现设计引导

生成的目标程序与运行时验证基础设施必须满足以下边界：

1. **接收残余签名参数**：目标函数仅接收实例的 runtime 参数，彻底擦除所有已用于特化的 `comptime` 参数。
2. **忠实执行残余操作**：按实例化后保留的控制流、函数调用与内存／资源操作执行。
3. **受控跨阶段转换**：当普通编译期值跨越到运行时时，执行对应 `Splice` 方法的 runtime 实例，或执行保持可观察语义的常量物化结果。

**核心不变量**：运行时绝不承担“重新猜测编译时类型”的职责；任何必需的编译时检查一旦失败，严禁交付依赖该失败结果的实例。实例的实际运行时代价完全由残余操作决定，不能仅凭源码中含有 `comptime` 就宣称零开销。

**实例键完整性与验证视图**：在验证 runtime 实例（包括资源清理 cleanup 验证、内存摘要分析与回调结果分析）时，函数体必须与完整实例键一同取得。尽管普通 `comptime` 输入已从残余运行时签名中擦除，它们依然属于该实例的身份组成部分——绝不能把这些已擦除的普通 `comptime` 输入错误地当作原始模板的子句参数重新代入，也不得因为参数已擦除就把不同 `comptime` 输入对应的实例身份合并，更不得在此过程中展开 normal-form 类型头。

### 运行时实例验证与实例键的完整不变量

在编译器后端与静态验证管线（包括资源清理 cleanup 验证视图、内存摘要分析以及回调结果分析）中，处理经 `comptime` 参数特化产生的 runtime 实例时，必须坚守以下四条不变量：

1. **函数体与完整实例键成对索引**：验证视图必须按“原始声明身份 + 完整实例参数列表（含已在残余签名中擦除的普通 `comptime` 输入）”共同索引残余函数体。
2. **禁止把擦除输入误作子句参数重代**：已经从残余签名消失的普通 `comptime` 实参仍属于实例身份的一部分，绝不能把它们重新塞回原始模板的 `where` 子句参数槽位中再次代入。
3. **禁止错误合并实例键**：即使两个不同的 `comptime` 输入恰好生成了看似相同的残余 runtime 参数签名（例如 `select_value(true, ...)` 与 `select_value(false, ...)` 的运行时签名都是 `(i32, i32) -> i32`），两者的实例身份也必须严格区分，绝不得合并为同一条摘要或清理视图条目。
4. **保持范式头不透明**：实例键规范化与摘要查询过程中，绝不得通过展开 `pure comptime fn Head<...>` 的函数体去合并或化简范式类型头。

### `comptime` 中的三层元编程协同定位

在 Flurry 的整体语言架构中，本章介绍的语义 `comptime` 与其他三项核心能力共同组成完整、分层的编译期设施：

| 层次 | 核心文档入口 | 解决的工程问题 |
| --- | --- | --- |
| **前端宏层**（模板宏与构造宏） | [构造宏](../macro/construction-macro.md)、[模板宏](../macro/template-macro.md) | 词法／语法解析期的表面语法扩展、DSL、原始文本嵌入与 token 生成 |
| **语义 `comptime` 与属性层** | 本章与[属性系统](./attribute.md) | 类型安全的编译期数值／类型计算、无指针值引用、`inline` 结构特化、元数据对象 |
| **受检多阶段代码生成层** | [CMTT](../cmtt/index.md)、[Inline 与 quote fn](../functions/inline-and-quote.md) | 带自由变量上下文契约 `<Γ \|- T>` 的代码引用 `'(...)` 与拼接 `~<...>` |
| **流水线投影与综合层** | [pipeline-projection](../pipeline-projection/index.md) | 后端 Pass DAG 路由、E-Graph 规则包、异构编译域投影与多版本分发 |

各层之间遵守严格的边界隔离：前端宏产出 `TokenBuffer` 后必须重新接受完整语法与语义检查；语义 `comptime` 产出普通数据值时遵守 `Splice` 协议、产出代码片段时遵守 CMTT 上下文模态规则；任何一层都不会借元编程绕过类型安全、资源清理或纯度契约。

### 常见编译期错误快速定位表

下表总结了编写 Flurry `comptime` 代码时最常遇到的六类拒绝情形及其根因：

| 报错现象 | 根本原因 | 正确改法 |
| --- | --- | --- |
| comptime 方法签名中拒绝 `*self` 或函数体内拒绝 `.ref` / `.*` | comptime 全面禁用源语言指针 | 将接收者写为 `self`，直接读写 `self.field`（依赖无指针值引用语义） |
| `let` 接收者的 comptime 方法内写 `self = other` 被拒绝 | `let` 接收者仅允许字段更新，禁止整值重绑定 | 将调用方绑定改为 `var` 或仅更新必要字段 |
| 返回 `Identity<i32>` 处传入 `i32` 被拒绝 | normal-form 头不展开，`Identity<i32>` 与 `i32` 类型不等 | 若确实需要透明求值返回类型，请改用圆括号声明的普通 `comptime fn` |
| runtime 函数中把 `Integer` / `Float` / `Type` / `meta.Object` 当返回值 | 这些类型仅存在于 comptime，无默认运行时数据表示 | 转换为目标机器类型（如 `i64`/`f64`）或经显式 `Splice` 实现跨界交付 |
| 局部 `const` 闭包直接传给 runtime 回调被拒绝 | `const` initializer 内构造的闭包属于 comptime 阶段 | 仅在后续 `const` 计算中调用该闭包，或在 runtime 中直接保存具名 runtime 函数身份 |
| 泛型浮点字面量在无约束 `where T` 下报错 | 无法在定义端证明 `T` 属于合法浮点目标域 | 补充 `requires T == Float or T == f32 or T == f64` 等显式浮点域约束 |

### 局部 `const`、结构观察与值引用总览示例

下面的综合示例把无指针值引用、局部 `const`、结构类型观察与 `inline if` 串接在同一个模块中，展示各机制如何自然协作：

```flurry
struct FeatureFlags {
    use_fast_path: bool,
    scale: Integer,
}

impl FeatureFlags {
    comptime fn enable_fast(self, next_scale: Integer) {
        self.use_fast_path = true;
        self.scale = next_scale;
    }
}

comptime fn build_flags() -> FeatureFlags {
    var flags = FeatureFlags { use_fast_path: false, scale: 1 };
    flags.enable_fast(4);
    flags
}

fn evaluate(input: i32) -> i32 {
    const FLAGS = build_flags();
    inline if FLAGS.use_fast_path {
        input * 4
    } else {
        input
    }
}
```

在 `evaluate` 中：
1. `build_flags()` 在 `ComptimeVm` 中执行，通过无指针 `self` 值引用就地更新 `flags` 并返回冻结结构体；
2. 局部 `const FLAGS` 在编译期物化，不在 runtime 留下任何初始化代码；
3. `inline if FLAGS.use_fast_path` 在编译期直接选定 `input * 4` 分支，目标机器码中不保留 `FeatureFlags` 或分支判断。

## 编译器实现引导

为了避免阶段、类型检查与值求值相互缠绕，编译器内部必须对每个表达式严格分开记录三个独立维度：

1. **执行阶段归属**：该表达式属于 `comptime` 还是 `runtime`；
2. **合法性检查状态**：定义端或实例化端的类型、契约与资源检查是否已完成；
3. **具体值就绪状态**：该表达式的具体编译期值是否已经算出并冻结。

基于这三项独立记录，前端与 elaboration 沿以下四步协同推进：

1. 依据语法构造与上下文静态确定执行阶段及 `ordinary` / `loose` 检查强度。
2. 利用当前路径事实与操作契约检查每项操作；输入已就绪且无未决控制依赖的 comptime 子表达式参与求值。
3. 对依赖未知输入的合法延迟计算保存残余节点，同时向后续节点暴露其已确立的结果契约。
4. 实例化时绑定具体输入，调度就绪计算与实例化检验，交付完整的 runtime 实例 IIR 或 comptime 调用结果。

检查通过并不意味着操作已经执行；具体值尚未算出也不意味着所有下游检查都必须停摆。详细的 query 图算法、冻结边界与失败恢复机制见[Normalization 与 instantiation：编译器实现引导](./normalization-and-instantiation.md#编译器实现引导)。代码值的上下文模态类型、quoted expr / pattern / arm 上下文与接入契约见 [CMTT](../cmtt/index.md)。

### 嵌套范式头与 `Tuple` 模式解构示例

当一个范式头嵌套持有另一个范式应用或 `Tuple` 类型实参时，局部 `const` 的类型模式解构能够沿已知结构逐层导出绑定，且全程不展开任何范式头函数体：

~~~flurry
pure comptime fn Envelope<Payload: Type, version: Integer> -> Type { Payload }

fn check_envelope() -> bool {
    const Envelope<Tuple<First, Second>, ver> = Envelope<Tuple<bool, u8>, 2> else {
        return false;
    }
    let flag: First = true;
    let byte: Second = 7;
    flag and byte == 7 and ver == 2
}
~~~

上例中：
- `Envelope` 与 `Tuple` 的头部身份直接参与模式匹配，绝不调用 `Envelope` 的函数体去把外层化简为 `Tuple<bool, u8>`；
- 导出的 `First`、`Second` 与 `ver` 在同一作用域中立即生效，使 `flag: First`、`byte: Second` 与 `ver == 2` 全部在编译期完成验证；
- 如果把主语换成另一种不同的范式头，或换成尚未确定结构的未知泛型 `Type` 参数，则不会伪造这些候选证据。

### 编译器实现核查要点

| 核查维度 | 必须维护的不变量 |
| --- | --- |
| 无指针边界 | 编译期检查与 `ComptimeVm` 双重拒绝 `*T`、`*self`、`.ref`、`.*`（含经泛型实例化传入的情形） |
| 活动引用防逃逸 | `self` 值引用严禁进入常量物化、闭包捕获快照、范式冻结输入或 runtime 路径 |
| 实例键完整性 | cleanup 验证、内存摘要与回调分析按“声明身份 + 完整实例实参（含已擦除 `comptime` 输入）”索引 |
| 泛型浮点无二次舍入 | 保留精确十进制与符号至目标类型确定后一次性形成，且各具体实例范围检查彼此独立 |
