# 15. 泛型与 where 子句

**语言：** [English](../../../tutorial/15-generics-and-where-clauses.md) · 简体中文

Flurry 在 `struct`、`enum`、`trait` 和普通 `fn` 声明中使用 `where` 子句声明泛型参数，而不把尖括号参数列表写在声明头上。将声明期参数统一收拢到 `where` 中，使声明处的 `<...>` 专属于范式头类型构造子（`pure comptime fn Name<...> -> Type`），而在调用点和类型应用处依然使用 `<...>` 传入实参。

学完本章后，你将掌握如何声明类型参数、编译期值参数和带默认值的可选子句参数，如何用 `requires` 与 `:-` 施加约束，如何隐式或显式实例化泛型，以及编译器在定义端与调用点各自检查哪些内容。

## `where` 子句中的泛型参数

`where` 子句可以声明四类泛型输入：

- **类型参数**：`where T`（`where T: Type` 的简写）或 `where T, U`。
- **编译期值参数**：`where N: usize`、`where enabled: bool` 或其他任意编译期值域。
- **带默认值的可选子句参数**：`where .T: Type = u32` 或 `where .capacity: usize = 64`（声明处必须同时具备前导点 `.` 与 `= default`）。
- **命题约束（`requires`）**：trait 约束（`requires T :- Eq`）与编译期值谓词（`requires N > 0`）。

下面是一个固定容量滑动窗口，同时用到了类型参数、编译期值参数、可选默认值与 `requires` 约束：

```flurry
struct FixedWindow
where
    T,
    .N: usize = 8,
    requires N > 0,
{
    items: Array<T, N>,
    len: usize,
}
```

为参数化类型编写 `impl` 块时，在 `impl` 自身的 `where` 子句中绑定参数，并在目标类型头中填入对应实参。`impl` 头部不重复书写 `= default`：

```flurry
impl FixedWindow<T, .N = N>
where
    T,
    N: usize,
    requires N > 0,
{
    pub fn new(initial: T) -> Self
    where
        requires T :- Copy,
    {
        FixedWindow<T, .N = N> {
            items: Array<T, N>.from_repeat(initial),
            len: 0,
        }
    }

    pub fn capacity(*self) -> usize {
        N
    }

    pub fn push(*self, value: T) -> bool {
        return false while self.len.* >= N;
        self.items[self.len.*].* = value;
        self.len.* += 1;
        true
    }
}
```

注意 `FixedWindow` 中的两处语法细节：

1. `FixedWindow` 声明为 `struct FixedWindow where T, ...`——不写成 `struct FixedWindow<T>`。
2. 在 `impl` 中，`N: usize` 是不带前导 `.` 也不带 `= 8` 的普通子句参数，而 `.N = N` 负责填充 `FixedWindow` 的可选参数槽位。

## 声明参数与施加约束

在 `where` 子句中引入带 trait 约束的类型参数有两种合法写法：

```flurry
-- 显式分离：先声明 `T`，再在 `requires` 中施加约束。
fn are_equal(left: *T, right: *T) -> bool
where
    T,
    requires T :- Eq,
{
    left.eq(right)
}

-- 合并简写：在同一条子句中同时声明并约束 `T`。
fn clone_pair(left: *T, right: *T) -> Tuple<T, T>
where
    T :- Clone + Eq,
{
    (left.*.clone(), right.*.clone())
}
```

`+` 用于组合多条正向 trait 要求（`T :- Clone + Eq`）。`requires` 从不引入新的参数名，也不是夹在参数与 trait 之间的中缀运算符：

```flurry
-- 编译期错误：`requires` 不能写在 `T` 与 `Eq` 之间。
-- fn invalid_bound(left: *T, right: *T) -> bool
-- where T requires Eq
-- {
--     left.eq(right)
-- }
```

请统一使用 `where T :- Eq` 或 `where T, requires T :- Eq`。

## 隐式实例化与显式实例化

在调用点，只要实参类型和预期返回类型能唯一确定被省略的泛型参数，Flurry 就会自动推断。当类型推断无法唯一确定参数——或者你需要覆盖可选默认值——时，用 `<...>` 显式传入实参：

```flurry
fn pick_first(a: T, b: T) -> T
where
    T,
{
    a
}

fn scaled_limit(base: usize) -> usize
where
    .factor: usize = 2,
    requires factor > 0,
{
    base * factor
}

test instantiation_forms {
    -- 隐式实例化：`T` 被推断为 `u32`。
    let x = pick_first(10u32, 20u32);

    -- 显式位置实例化：为无类型字面量固定 `T = i64`。
    let y = pick_first<i64>(10, 20);

    -- 可选子句默认值（`factor = 2`）、显式覆写与空 `<>`。
    let doubled = scaled_limit(16);
    let quadrupled = scaled_limit<.factor = 4>(16);
    let default_explicit = scaled_limit<>(16);

    -- 参数化结构体使用默认 `.N = 8` 与显式 `.N = 4`。
    var small = FixedWindow<u32, .N = 4>.new(0);
    var standard = FixedWindow<u32>.new(0);
    let _ = small.push(x);
    let _ = standard.push(y.as(u32));
    println("{} {} {}", doubled, quadrupled, default_explicit);
}
```

可选子句参数遵循严格的具名传递规则：

- 省略 `.factor` 时，在声明所在的定义作用域中求值默认值（`2`）。
- 覆盖 `.factor` 必须使用具名形式 `<.factor = 4>`——按位置传入 `<4>` 会被拒绝。
- 同一个 `where` 子句中，靠后的默认值若要依赖靠前尚未求值的子句参数，必须显式使用 `defer`（例如 `.double_n: usize = defer (N * 2)`）。

## 定义端检查与调用点特化

Flurry 中的泛型函数与泛型类型经历两个清晰的编译阶段：

1. **定义端检查（`normalization`）**：每个普通 `fn`、`struct`、`enum` 和 `trait` 在定义端按 **`ordinary`** 规则执行一次完整类型检查。函数体内的每一次方法调用、运算符或字段访问，都必须由该定义自身声明的参数类型与 `where` / `requires` 约束提供依据。
2. **调用点特化（`instantiation`）**：当调用方传入具体类型与值实参（如 `T = u32`、`N = 4`）时，编译器替换这些具体输入，验证所有 `requires` 约束与延后检查（如 `assumes`），求值剩余的编译期表达式，并为该具体实例生成特化后的机器码。

这种两阶段分离带来两项直接的工程收益：

- **有缺陷的泛型尽早暴露**：即使某个泛型函数尚未被任何测试调用，缺失 trait 约束或类型不匹配也会在定义端立即报错。
- **零开销特化**：一旦实例化确定了具体的 `T` 和 `N`，编译器就掌握了精确布局与具体被调函数，泛型抽象直接编译为无装箱、无运行时字典的直接操作。

```flurry
-- 定义端即报编译期错误（即使没有任何调用者）：
-- `T` 没有声明支持 `+` 的约束。
-- fn bad_sum(a: T, b: T) -> T
-- where T
-- {
--     a + b
-- }

-- 合法：`Add<.Rhs = T>` 证明支持 `+`，`Output == T` 证明返回类型。
fn sum_same(a: T, b: T) -> T
where
    T :- Add<.Rhs = T>,
    requires T.as(Add<.Rhs = T>).Output == T,
{
    a + b
}
```

`requires` 约束同样会在每次实例化时即时检查：

```flurry
-- 实例化时报错：`0 > 0` 为假。
-- let invalid = FixedWindow<u32, .N = 0>.new(0);
```

当你在 `comptime fn` 或 `comptime { ... }` 中编写编译期元编程代码时，Flurry 采用更宽松的 **`loose`** 检查模式，允许部分约束等待具体编译期输入到达后再检查（详见[21. 编译期计算与阶段分层](21-compile-time-computation-and-staging.md)）。普通运行时函数——哪怕嵌套写在 `comptime fn` 内部——始终执行严格的定义端 `ordinary` 检查。

## 小结

| 语法结构 | 写法 | 核心规则 |
|---|---|---|
| 类型参数 | `where T` 或 `where T: Type` | 在 `where` 中声明，不写 `struct Foo<T>` 或 `fn f<T>` |
| 值参数 | `where N: usize` | 编译期值，可直接用于类型与表达式 |
| 可选子句参数 | `where .N: usize = 8` | 声明须带 `= default`；`impl` 省略 `= default`；覆盖须用 `.N = val` |
| Trait 约束 | `where T :- Eq + Clone` 或 `where T, requires T :- Eq` | 不写 `where T requires Eq` |
| 值约束 | `where N: usize, requires N > 0` | 在每次实例化处即时校验 |
| 定义端与调用点 | 先归一化（`ordinary`）再实例化 | 缺少约束在定义端即报错，无需调用者触发 |

---

- **上一章：** [14. 实战：文件 I/O、格式化与键值索引](14-working-with-host-io-and-files.md)
- **目录：** [教程目录](README.md)
- **下一章：** [16. Trait、实现与 derive](16-traits-impls-and-derivation.md)
- **权威文档：** [Normalization 与 instantiation](../docs/comptime/normalization-and-instantiation.md) · [参数与默认值](../docs/functions/parameters.md) · [接口声明与契约](../docs/traits/declarations.md)
