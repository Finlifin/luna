# 21. 编译期计算与阶段分层

**语言：** [English](../../../tutorial/21-compile-time-computation-and-staging.md) · 简体中文

系统程序常常需要在二进制启动前就把一批工作做完：预计算查找表、按目标平台裁剪代码路径、校验配置不变量，或变换结构元数据。在 Flurry 中，编译期计算（`comptime`）是一等执行阶段，与运行时代码共享同一套语法、词法作用域与类型系统，同时在“编译器内执行”与“目标程序运行时执行”之间保持清晰边界。

本章建立第四部分的阶段分层模型：说明 `comptime fn`、`const` 与 `inline` 控制流如何划分编译期结构与运行时执行，解释为什么 `comptime` 不含指针并采用值引用 `self` 语义，并介绍 `build` 构建输入、`meta.List<T>` 与 `meta.Object` 的常用写法。

## 执行阶段：`comptime` 与 `runtime`

Flurry 中的每个表达式都明确归属于以下两个执行阶段之一：

- **`comptime`（编译期）：** 在编译期间于编译器内部求值，结果可以驱动类型构造、内存布局、属性附着、静态分支特化与代码生成。
- **`runtime`（运行时）：** 在编译出的目标二进制中执行，处理程序运行时传入的数据。

两条边界规则保证了阶段划分的可预测性：

1. **常量实参不会改变运行时函数的阶段。** 用字面量调用普通运行时 `fn`，绝不会把它提升为 `comptime fn`，也不能据此在 `comptime` 上下文中调用它。
2. **`comptime` 参数不会把运行时函数变成 `comptime fn`。** 在运行时函数上将某个参数标记为 `comptime`，会在编译期按调用点特化该函数，并将该参数从运行时调用约定中擦除；函数体的其余部分仍留在运行时执行。

```flurry
pure comptime fn power_of_two(exp: u32) -> usize {
    var result: usize = 1;
    var i: u32 = 0;
    while i < exp {
        result = result * 2;
        i += 1;
    }
    result
}

const PAGE_SIZE: usize = power_of_two(12);

fn align_up(value: usize, comptime alignment: usize) -> usize {
    const mask: usize = alignment - 1;
    ((value + mask) / alignment) * alignment
}

test page_alignment {
    let aligned = align_up(5000, PAGE_SIZE);
    -- `PAGE_SIZE` 为 4096；`align_up` 以 `mask = 4095` 在编译期特化，
    -- 运行时仅接收 `value` 一个参数。
    let _ = aligned;
}
```

### `pure comptime fn` 与 `const` 绑定

在编译期函数前加上 `pure`（`pure comptime fn`），表示作者承诺该函数的输出仅取决于声明的输入，从而允许编译器在相等调用间缓存求值结果。与运行时纯度阶梯（`P0`–`P5`）不同，`comptime fn` 上的 `pure` 既不是停机证明，也不是每个编译期函数的强制要求：在编译器执行预算内，常规递归与循环均可自由使用。

编译期绑定统一使用 `const`，不使用 `comptime let`：

- **模块级 `const`** 在当前作用域中定义编译期常量。
- **运行时 `fn` 内的局部 `const`** 在编译期完整求值并物化结果，不产生运行时初始化代码；其初始化表达式不得读取运行时参数或局部变量，也不得调用运行时函数。
- **局部 `comptime { ... }` 块** 在外层作用域内执行编译期逻辑，同样严格禁止读取运行时变量。

```flurry
fn runtime_double(x: u32) -> u32 {
    x * 2
}

fn staging_rules(runtime_x: u32) -> u32 {
    const SCALE: u32 = comptime {
        let base: u32 = 3;
        base + 1
    }

    -- 编译期错误：不能在 `const` 中读取运行时参数 `runtime_x`。
    -- const BAD_LOCAL: u32 = runtime_x + 1;

    -- 编译期错误：用常量字面量调用运行时 `fn` 并不会使其成为 `comptime`。
    -- const BAD_CALL: u32 = runtime_double(4);

    runtime_double(runtime_x) * SCALE
}
```

## 编译期控制流与 `build` 构建输入

普通的 `if`、`when` 与 `for` 即使条件恰好是常量，也依然属于运行时控制流。若希望编译器在编译期静态求值分支或展开循环，只为选中路径生成运行时代码，应使用 `inline if`、`inline when` 与 `inline for`。

### 结合 `build.mode` 与 `build.target` 使用 `inline if` / `inline when`

内置包 `build` 提供当前编译配置的编译期只读快照：

- `build.mode: Symbol` 报告当前构建配置（例如 `.debug` 或 `.release`）。
- `build.target: build.Target` 描述**编译目标平台**（而非运行编译器的宿主机），提供一系列 `pure comptime` 查询方法，如 `is_64_bit()`、`is_32_bit()`、`pointer_bytes()`、`is_linux()`、`is_macos()`、`is_windows()`、`is_wasm()`、`is_little_endian()`、`is_big_endian()`、`has_feature(.simd)` 以及 `triple()`。

```flurry
use build.{mode, target}

fn choose_hash_seed() -> u64 {
    inline when {
        mode == .debug => 0x0000_0000_DEAD_BEEFu64,
        target.is_64_bit() and target.is_little_endian() => 0x9E37_79B9_7F4A_7C15u64,
        else => 0x517C_C1B7_2722_0A95u64,
    }
}

fn dispatch_scale(comptime level: Integer, value: i32) -> i32 {
    inline if level == 0 {
        value
    } else {
        inline if level == 1 {
            value * 2
        } else {
            value * 4
        }
    }
}
```

`inline when` 严格按源码顺序依次求值各分支条件，在首个命中分支处停止，不会求值后续条件。值得注意的是，Flurry 在定义点仍然会对**未被选中**的分支执行类型检查与阶段检查：未命中的 `inline if` 分支不能隐藏类型错误，也不能在运行时位置调用仅限编译期的 API。

### 面向区间与异构元组的 `inline for`

`inline for` 支持对有界编译期 `Integer` 区间（`..` 与 `..=`）以及异构元组（`'tuple_enumerate` 与 `'tuple_indexed`）执行静态展开：

```flurry
fn mix_bytes(seed: u32) -> u32 {
    var acc = seed;
    inline for step in 0..4 {
        -- `step` 在每次展开迭代中都是编译期 `Integer` 常量。
        inline if step % 2 == 0 {
            acc = acc +% 0x9E37u32;
        } else {
            acc = acc *% 3u32;
        }
    }
    acc
}

fn pick_second_flag(values: Tuple<u32, bool, i64>) -> bool {
    var found = false;
    inline for (idx, elem) in values'tuple_indexed {
        inline if idx == 1 {
            -- 第 1 次迭代时，`elem` 保持其精确静态类型 `bool`。
            found = elem;
        }
    }
    found
}
```

在 `pick_second_flag` 中，`elem` 在第 `0`、`1`、`2` 次迭代中分别具有精确类型 `u32`、`bool` 与 `i64`。元素不会被强制转换为统一公共类型；每次展开迭代也都保有独立的确定性资源清理作用域，正常结束、`continue`、`break` 或 `return` 均按对应作用域正确析构。

## 无指针 `comptime` 与值引用 `self`

**`comptime` 阶段不存在指针。** 指针类型（`*T`、`*self`）与指针运算（`.ref`、`.*`）在 `comptime` 阶段一律禁止。编译期代码运行在编译器虚拟机中而非目标机器的地址空间内，排除裸指针可以避免宿主机地址泄露进目标产物，并保证交叉编译的确定性。

作为 `*self` 的替代，`comptime` 方法直接接收 `self`，并赋予其**值引用语义**：

- 在 `comptime` 方法调用期间，`self` 直接指向调用方槽位；执行 `self.field = next;` 会原地更新调用方对应字段。
- 读取值到新绑定（`let saved = x;`）会得到一份独立的值快照，无需运行时 `Copy` 或 `Clone` 能力。
- `let` 绑定禁止整体重绑（`self = other;`），但允许更新字段；`var` 绑定两者皆允许。
- 活跃的值引用仅在当次调用的动态生命周期内有效，绝不能逃逸到闭包、返回值或冻结常量中。

```flurry
struct Counter {
    steps: Integer,
    ready: bool,
}

impl Counter {
    comptime fn advance(self, delta: Integer) {
        self.steps = self.steps + delta;
        self.ready = true;
    }

    comptime fn reset(self) {
        self = Counter { steps: 0, ready: false }
    }
}

comptime fn run_counter() -> bool {
    var c = Counter { steps: 10, ready: false }
    let before = c;          -- 独立快照（不需要运行时 Copy）。
    c.advance(5);            -- 通过值引用 `self` 原地修改 `c`。
    let after_step = c.steps;
    c.reset();               -- 合法，因为 `c` 是 `var` 绑定。
    before.steps == 10 and after_step == 15 and c.steps == 0
}
```

| 调用方绑定 | `comptime fn` 中对 `self` 的操作 | 是否允许？ | 行为 |
|---|---|---|---|
| `let c = ...;` | 读取 `self.field` | 允许 | 直接读取调用方槽位 |
| `let c = ...;` | 更新 `self.field = v;` | 允许 | 先求值右端，再写回调用方槽位 |
| `let c = ...;` | 整体重绑 `self = other;` | 拒绝 | `let` 禁止对接收者槽位执行整体重绑 |
| `var c = ...;` | 整体重绑 `self = other;` | 允许 | 右端求值成功后替换整个调用方槽位 |
| `let` 或 `var` | `*self`、`*T`、`.ref`、`.*` | 拒绝 | `comptime` 不存在指针类型或指针运算符 |

```flurry
-- 编译期错误：`*self`、`.ref` 与 `.*` 在 `comptime fn` 中均被禁止。
-- impl Counter {
--     comptime fn bad_advance(*self) {
--         self.steps.* = self.steps.* + 1;
--     }
-- }

-- 编译期错误：`c` 为 `let` 绑定，`reset` 不能对其执行 `self = ...` 整体重绑。
-- comptime fn bad_reset() -> Integer {
--     let c = Counter { steps: 1, ready: false }
--     c.reset();
--     c.steps
-- }
```

## 编译期容器：`meta.List<T>` 与 `meta.Object`

`meta` 包中的两个内置编译期容器（均由默认导入的 `meta.prelude` 导出）支撑了绝大多数编译期算法、反射流程与属性定义。

### `meta.List<T>`

`meta.List<T>` 是同构编译期列表，可存放普通值、符号或类型（`meta.List<Type>`）。它同时提供纯快照方法（`empty`、`len`、`get`、`first`、`last`、`concat`、`appended`、`prepended`、`sliced`、`reversed`）以及要求 `var` 接收者的值引用原地修改方法（`push`、`extend_with`、`prepend`、`set`、`insert`、`remove`）：

```flurry
comptime fn build_field_list() -> meta.List<Symbol> {
    var names: meta.List<Symbol> = [.id, .kind];
    let snapshot = names;
    names.push(.payload);
    -- `snapshot` 仍为 `[.id, .kind]`；`names` 变为 `[.id, .kind, .payload]`。
    if snapshot.len() == 2 and names.len() == 3 {
        names
    } else {
        []
    }
}
```

### `meta.Object`

`meta.Object` 是通过 `{ key: value, ... }` 字面量构造的异构有序编译期键值容器。与运行时哈希表不同，`Object` 字面量会原样保留条目顺序、无名位置条目、嵌套对象以及重复键（键合并仅在显式调用 `.merged(...)` 或第 23 章的属性附着合并时发生）。由于各条目类型异构，带类型查找需显式传入期望的 `Type` 并返回 `?T`：

```flurry
comptime fn build_config() -> meta.Object {
    let base: meta.Object = {
        version: 1,
        strict: true,
        label: "wire",
    }
    let override_cfg: meta.Object = {
        strict: false,
    }
    base.merged(override_cfg)
}

comptime fn read_strict() -> bool {
    let cfg = build_config();
    cfg.get(.strict, bool) match {
        flag? => flag,
        null => true,
    }
}
```

`meta.List<T>` 与 `meta.Object` 均严格局限于 `comptime` 阶段：两者都不能出现在运行时函数参数、运行时结构体字段或运行时返回类型中。由它们计算出的标量值或合法运行时聚合值，通过 `const` 绑定与 `Splice` 协议跨阶段传入运行时。

## 核心要点

- `comptime` 与 `runtime` 是同一套类型系统下的两个独立执行阶段；传入常量字面量绝不会把运行时 `fn` 变为 `comptime fn`。
- 使用 `const` 声明编译期绑定，使用 `comptime` 参数以零 ABI 开销特化运行时函数，使用 `inline if` / `inline when` / `inline for` 实现静态分支选择与循环/元组展开。
- `build.mode` 与 `build.target` 在编译期提供构建配置与编译目标平台的只读快照。
- `comptime` 中不存在指针（`*T`、`*self`、`.ref`、`.*`）；`comptime` 方法通过值引用 `self` 原地修改调用方槽位，而普通值读取保持快照独立性。
- `meta.List<T>` 与 `meta.Object` 提供同构与异构编译期数据结构，并严格留在 `comptime` 阶段内使用。

---

**导航：** [← 20. 实战：编写支持自定义分配器的容器](20-building-an-allocator-aware-container.md) · [教程目录](README.md) · [22. 类型身份、范式头与分支精化 →](22-type-identity-normal-forms-and-refinement.md)

**权威参考：** [编译时计算](../docs/comptime/index.md) · [Comptime 块与 inline 控制流](../docs/comptime/inlining-comptime-code.md) · [Comptime 函数、纯性与范式](../docs/comptime/purity-and-normal-form.md) · [`library/meta/data/list.fl`](../../../library/meta/data/list.fl) · [`library/meta/data/object.fl`](../../../library/meta/data/object.fl) · [`library/build/info/target.fl`](../../../library/build/info/target.fl)
