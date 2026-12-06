# Flurry 演进手记 (187)：大型工程的接口解耦与编译期依赖边界——函数签名隔离、构建配置感知与求值环路防范

在[上一篇（第 186 篇）](./186-representing-runtime-dependent-types-in-the-compiler.md)中，我们学习了运行时依赖类型的工程模式与逃逸防线。

当一个 Flurry 工程从几百行演进到包含数十个包、数百个模块的大型系统时，良好的接口与依赖设计非但决定了代码的可维护性，也直接决定了增量构建的速度与编译期求值的稳健性。

今天，我们聚焦于大型工程中的三个关键问题：
1. **函数签名契约与函数体实现的解耦**：为什么明确声明函数签名可以让普通修改的影响范围严格局限在单个函数内部？
2. **构建配置（`build.mode`）与编译期常量的显式依赖**：如何根据构建配置定制编译期常量，同时保证切换 `debug` / `release` 时行为确定一致？
3. **合法的函数相互递归 vs 并非法的编译期常量求值死循环**：为什么两个普通函数可以自由互递归，而两个 `const` 常量互相引用却会被编译期环路检查拦截？

---

## 一、 签名契约隔离：让实现修改不穿透模块边界

看下面这两个跨模块调用的函数：

```flurry
pub fn adjust(value: i32) -> i32 {
    value + 1
}

pub fn show_adjusted(value: i32) -> i32 {
    adjust(value)
}

test {
    let out = show_adjusted(41);
    assumes out == 42;
}
```

在 Flurry 中，函数的**外部接口契约（参数类型、返回类型、`where` 约束、错误与效应限定）**全部显式体现在函数签名上。
- 当你在维护代码时，把 `adjust` 函数体里的 `value + 1` 改为 `value + 2`，它的签名 `fn(i32) -> i32` 没有任何变化；
- 所有调用 `adjust` 的上层模块（如 `show_adjusted`）所依赖的类型与效应契约依然完全成立，不会因函数体内部实现的调整而破坏上层调用点的类型正确性。

```text
  [ 函数签名作为稳定的契约防火墙 ]
    adjust 函数体内部实现:  `value + 1`  ──(修改为)──▶  `value + 2`
                                  │
                                  ▼
    adjust 对外签名契约:    `pub fn adjust(value: i32) -> i32` (维持恒定。)
                                  │
                                  ▼
    上层调用者 show_adjusted: 类型契约 100% 保持有效，无需修改任何上层代码。
```

---

## 二、 编译期构建配置查询：`build.mode` 与条件常量

在系统工程中，我们经常需要根据当前构建模式（如 `.debug` 或 `.release`）切换缓冲区容量上限或调试检查级别。
在 Flurry 中，我们无需使用脆弱的 C 预处理器文本宏 `#ifdef DEBUG`，而是直接在编译期读取内置 `build` 包提供的强类型配置对象：

```flurry
pure comptime fn active_limit(is_debug: bool) -> usize {
    if is_debug {
        64
    } else {
        1024
    }
}

-- 在带 --build-mode 的包构建中可传入 `build.mode matches .debug`；
-- 增量缓存按实际读取的构建实例配置精确追踪依赖并决定是否失效。
const ACTIVE_LIMIT: usize = active_limit(true);

pub fn check_capacity(requested: usize) -> bool {
    requested <= ACTIVE_LIMIT
}

test {
    let ok = check_capacity(32);
    let over = check_capacity(128);
    assumes ok;
    assumes not over;
}
```

使用 `build.mode` 的三大优势：
1. **两个分支都受完整的语法与名称检查**：规避出现“在 `release` 模式下改坏了 `debug` 分支代码却浑然不知”的隐患；
2. **类型明确**：`ACTIVE_LIMIT` 具有明确的静态类型 `usize`；
3. **构建缓存自动追踪配置依赖**：当构建命令在 `debug` 与 `release` 之间切换时，依赖 `build.mode` 的常量与函数会自动按当前配置重新计算，不会误用旧配置下的产物。

---

## 三、 合法的函数相互递归 vs 并非法的编译期求值死循环

在编写递归算法或状态机时，区分“依赖函数签名”与“依赖编译期求值结果”尤为重要。

### 1. 合法的普通函数相互递归

```flurry
fn is_even(n: u32) -> bool {
    if n == 0 { true } else { is_odd(n - 1) }
}

fn is_odd(n: u32) -> bool {
    if n == 0 { false } else { is_even(n - 1) }
}

test {
    let e = is_even(8);
    let o = is_odd(7);
    assumes e;
    assumes o;
}
```

为什么 `is_even` 和 `is_odd` 互相调用完全合法？
因为检查 `is_even` 的函数体时，只需要知道 `is_odd` 的声明签名 `fn(u32) -> bool`，而无需在编译期把 `is_odd` 的运行期函数体算出一个常数结果。

如果是需要在编译期求值的递归函数（`pure comptime fn`），只要存在明确的递归终止基底（如 `n == 0`），并且传入具体的编译期有限输入（如 `is_even(10)`），同样可以在有限步内正常收敛。

### 2. 负例：编译期常量之间的直接循环依赖

相反，如果两个编译期常量 `FIRST` 和 `SECOND` 在定义值上互相等待对方先算出来，就构成了无解的编译期求值死循环：

```flurry
-- ❌ 编译期报错：常量求值存在循环依赖 (FIRST -> SECOND -> FIRST)
const FIRST: u32 = SECOND + 1;
const SECOND: u32 = FIRST + 1;
```

遇到此类循环定义时，编译期检查器会确定性地报告完整的依赖环路径（`FIRST -> SECOND -> FIRST`），并阻止生成任何目标代码，不会偷偷用一个假默认值（如 `0`）去掩盖逻辑死循环。

---

## 四、 本篇小结

| 工程场景 | 语言机制与规则 | 工程收益 |
| :--- | :--- | :--- |
| **模块与函数边界** | 显式声明参数、返回类型、`where` 契约与错误/效应限定 | 隔离内部实现变更，提升代码可读性与增量构建效率 |
| **构建模式定制** | 在 `comptime` 或 `inline if` 中查询 `build.mode` | 告别无类型 `#ifdef` 宏，确保配置切换时缓存与类型安全 |
| **互递归与求值环** | 函数类型检查仅依赖对方签名；`const` 求值严禁循环依赖 | 支持自然的状态机互递归，同时在编译期精准拦截常量死循环 |

---

## 五、 下一篇预告

在实际的业务函数中，往往会同时出现多种控制流与抽象特性：
- 结构化 `while` 循环；
- 捕获了外部变量的闭包 `|x| x + base`；
- 可恢复错误返回 `!InputErr` 与代数效应 `#read_number` 的协同使用。

当这些特性组合在同一个函数里进入 **IIR（高级具体实例表示）** 时，为什么 IIR 刻意保留这些高级结构而不预设为 SSA？它们的语义与执行边界是如何配合的？

下一篇 **[Flurry 演进手记 (188)：高阶控制流、闭包与双轨效应的协同法则——结构化循环、按需捕获与 `!Err` / `#Effect` 组合](./188-why-iir-preserves-high-level-structure-before-codegen.md)**，我们将通过具体代码示例一探究竟。
