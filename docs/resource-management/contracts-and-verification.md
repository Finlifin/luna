# 契约、推导与验证

## Intro

一个安全调用需要知道入口条件、调用会做什么，以及各条返回路径留下什么。调用方使用这份契约，不必每次展开实现。

常见下标、字段分离和资源交付可以自动检查。复杂关系由显式规格和证明补足；能够合法运行检查的条件，也可以在使用之前受检兑现。

## 语法

~~~text
verification_clause -> requires (':' id)? expr
    | ensures (':' id)? expr
    | invariant (':' id)? expr
    | decreases (':' id)? expr
outcome_clause -> outcomes outcome_expr
outcome_case -> case (':' id)? (expr | else) '=>' expr
assumes_statement -> assumes (':' id)? expr
asserts_statement -> asserts (':' id)? expr
spec_function -> spec fn id(parameter*) (-> expr)? clauses? (block | '=' expr)
program_predicate -> predicate id(parameter*) (-> expr)? clauses? block
verified_function -> verified fn id(parameter*) (-> result)? clauses? block
~~~

`parameter`、`result`、`clauses` 同全局语法；`spec fn` 与程序 `predicate` 均处于规格层，不标 `comptime`。为提升诊断精度，`requires`、`ensures`、`case`、`asserts`、`assumes`、`invariant`、`decreases` 均支持附加 `:label`（如 `requires:non_empty`、`case:need_realloc`、`invariant:sorted_prefix`）。在 `verified` 主体中，抽象分离谓词的展开与折叠复用全局 take view 语法（`expr'unfold` / `expr'fold`）。

## 正式定义

### 契约的四个部分

| 部分 | 调用方需要取得的内容 |
|---|---|
| 入口要求 | 本次访问、运算、环境及责任转移的前提 |
| 行为上界 | 读取、修改、终结和外部可观察的范围 |
| 出口关系 | 正常及其他出口中仍成立的状态、资源与保持关系 |
| 结果交付 | 返回值及外部保留值携带的依赖、初始化和责任 |

效果上界不能代替其余三项。两个未知回调的函数类型相同，也不意味着它们对旧缓冲区具有同样的保持保证。

### 默认推导与三次多项式约束

包内私有函数与局部闭包按实际状态变化自动推导摘要；`pub fn`、`case def`、`trait` 接口不做基于函数体的自动推导，须在签名中给出自包含契约（见[内存效果](memory-effects.md#接口边界默认规则与写法优化)与[可达依赖与有效性](reachability.md#接口边界与推导边界)）。

`safe` 自动算术限定在**总次数不超过三次的多元多项式确定性代数片段**，并受展开项数和推理步骤硬预算约束：

- **定位为确定性受限片段，而非完备判定器**：在整数 $\mathbb{Z}$ 上，允许多个二次方程联立即可编码任意高次丢番图方程，因而是不可判定的；实数柱形代数分解（CAD）最坏复杂度为双指数级且丢失整除性质，不适合进入 `safe` 前端。因此 `safe` 不接入黑盒 SMT 求解器，而是采用确定性、多项式时间的分层代数流水线：
  1. **规范化与硬门禁**：将多项式展开为规范单项式和（编译期已知常量如 `sizeof(T)` 仅作系数，不增加次数；运行期维度算 1 次）。任一项总次数超过 3 或展开项数超上限时立即截断为不透明符号项并返回 `Unknown`，防止通过中间等式链把高次非线性问题偷渡给分析器。
  2. **机器溢出前置门禁**：普通机器运算须在执行前于数学整数 $\mathbb{Z}$ 上证出溢出、除零与范围前提，不得先执行可能溢出的乘法再事后比较结果。
  3. **线性层（1 次）**：差分约束 / Octagon / 轻量线性求解，快速覆盖日常下标、切片分割与容量关系。
  4. **受限 2–3 次代数规则**：结合**商余还原**（由 `h <= n / w` 且 `w > 0` 推出 `h * w <= n`）与**非负单调乘积 / 因式配凑**（直接处理二维矩阵与三维张量寻址）。
- 该限制针对 `safe` 的自动证明，不限制程序本身能计算什么。超次或超预算统一返回 `Unknown`，并在诊断中给出化简后的残余不等式，引导用户补充前置条件、`assumes` 检查或转交 `verified`。

### asserts 与程序点事实

`asserts P` 要求每条到达此程序点的可达路径都已满足 `P`。证明依据来自到达该点时的状态和已建立的事实。谓词只能观察该状态，不能通过写入外部状态使自身成立，也不能用后续语句的结果证明先前的要求。证明成功后，后续步骤可以在相关状态未改变的范围内使用该事实。

```flurry
var x = 0i32;
asserts x == 0i32;
x = x + 1i32;
asserts x == 1i32;
```

### assumes 与运行检查

assumes 提供当前位置需要的条件。无论在 debug 还是 release 构建中，编译器都会对 assumes 执行完整的静态检查——要求其为合法的无副作用程序谓词，并在静态控制流与资源分析中建立相应的事实。

`assumes` 的运行时检查**仅存在于 debug 构建中**，在 release / 优化构建中会被省略（不生成运行时求值、分支或 trap）：

- 若为包显式指定了构建模式（`--build-mode` / `--package-build-mode`），仅当模式为 `"debug"` 时保留 `assumes` 运行时检查；`"release"` 或其他非 `"debug"` 模式均省略。
- 若未显式指定构建模式，未优化的 `-O0` 构建视为 debug 构建，保留 `assumes` 运行时检查；`-O1`、`-O2`、`-O3` 构建视为 release 构建，省略 `assumes` 运行时检查。
- 在 debug 构建中，若条件已经静态证明，编译器仍可消除冗余检查；若静态未知且有合法判定器，编译器在依赖该条件的动作之前保留运行检查。
- `asserts`、`requires`、`ensures` 与不变量等契约检查不属于 debug-only `assumes`，不因 release 构建模式而被省略。

检查只能发布实际建立的事实。它不能创造所有权、恢复已移出的值，或使旧世代指针复活。失败路径不得继续使用成功事实；检查失败也不等于数学谓词为 false 的普通返回值。

状态事实绑定其来源和版本。检查后若目标被修改、终结或环境改变，事实须按实际依赖失效。并发或可重入环境中，一次瞬时观察还需持续保持协议。

### verified 与调用边界

`safe` 按被调用函数的声明契约检查自己的操作，不因调用 `verified` 而改换模式。`verified` 以 **Outcome Logic + Separation Logic（OSL）** 为形式化基底，在 **host pipeline IIR（具体实例）** 上完成实现证明；泛型 `verified fn` 按具体实例检查，库作者自行添加 test case 触发实例化验证；依赖 `verified` 的程序只有在依赖闭包内相关实例证明全部成立后才能交付。

`verified` 仅支持 **direct passing** 风格的代数效应，不支持非 direct passing（一般可恢复）的代数效应；两者边界通过 `assumes`（配合渐进验证与运行时验证）沟通。完整构想见[程序验证与结构化程序观测构想](../program-verification/design-vision.md)。

复杂高阶关系优先通过用户给出的 `assumes` 和显式契约表达。`safe` 不负责把任意回调的全局行为自动提升成一套最强接口。

### 动态证据的边界

运行时验证可以判定范围、世代，或通过租约和监控保持某种关系。然而，前后内容相同不能证明期间从未写入；超时不能证明任意回调总会终止。

没有实际判定或保持设施的性质，需要静态契约、verified 证明或明确的可信实现边界。裸声明不成为优化器无条件相信的事实。

## 常见示例

### 普通下标检查

~~~flurry
predicate valid_index(index: usize, length: usize) {
    index < length
}

fn read_at(values: Array<i32, n>, index: usize) -> i32
where n: usize
{
    assumes valid_index(index, n);
    values[index]
}
~~~

调用中 n 已知不意味着 index 已知。需要运行检查时，检查发生在元素访问之前。

### 三维寻址先证明机器运算合法

~~~flurry
fn read_3d(
    values: Array<i32, n>,
    width: usize,
    height: usize,
    depth: usize,
    x: usize,
    y: usize,
    z: usize,
) -> i32
where n: usize
{
    assumes width > 0usize and height > 0usize and depth > 0usize;
    assumes x < width and y < height and z < depth;
    assumes height <= n / width;
    let plane = width * height;
    assumes depth <= n / plane;
    let row = z * height + y;
    let offset = row * width + x;
    values[offset]
}
~~~

在数学整数中，目标关系是 `((z * height + y) * width + x) < depth * height * width <= n`，总次数最高三次。程序先检查正维度和容量，再执行各步运算，从而使中间值也处于可表示范围。

如果预算内未能完成某个组合证明，编译器应报告尚缺的具体前提，不能因为整体式子为三次就声称必然可解。

### 高次判定可以有安全的执行算法

~~~flurry
predicate four_dimensions_fit(a: usize, b: usize, c: usize, d: usize, limit: usize) {
    if a == 0usize or b == 0usize or c == 0usize or d == 0usize {
        true
    } else {
        if b > limit / a {
            false
        } else {
            let ab = a * b;
            if c > limit / ab {
                false
            } else {
                let abc = ab * c;
                d <= limit / abc
            }
        }
    }
}

fn check_dimensions(a: usize, b: usize, c: usize, d: usize, limit: usize) {
    assumes four_dimensions_fit(a, b, c, d, limit);
}
~~~

这个算法判定数学乘积是否不大于 limit，但不先计算可能溢出的四连乘。判定算法与整体数学规格的对应关系须由合法证明支撑；调用 safe 不需要重新展开全部高次推理。

零维路径判定为 true，也不意味着任意重排的机器连乘都安全；某些顺序会在乘到零之前溢出。

### safe 使用 verified 的结果契约

~~~flurry
verified fn checked_increment(value: u32) -> result: u32
where requires value < 4294967295u32,
    ensures result == value + 1
{
    value + 1
}

fn increment_checked(value: u32) -> u32 {
    assumes value < 4294967295u32;
    checked_increment(value)
}
~~~

调用方兑现入口界限；被调方证明结果关系。runtime 参数并不因为 verified 实例化就成为已知常量。

## 与 Rust / Zig / C / C++ 的关键差异

C/C++ 的运行时断言和库契约、Rust 的受检 API 与 unsafe 封装、Zig 的运行时安全检查，都是处理部分前提的实际手段；它们不与这里按状态版本交付事实、在 safe 与 verified 间传递证明依赖的完整协议一一对应。

Flurry 的 assumes 在 debug 构建且静态未知时依赖合法运行检查（在 release 构建中省略该运行检查），不能照搬后端的无条件假设指令来实现它。[LLVM assume intrinsic](https://llvm.org/docs/LangRef.html#llvm-assume-intrinsic)

## 运行时实现设计引导

一次受检条件按以下次序执行：先建立合法观察资格，再运行判定器，随后仅在成功路径发布事实并执行受保护动作。失败路径按真实控制流处理已有临时与清理责任。

带状态的动态协议应同时说明取得、保持和释放：租约何时阻止冲突动作，取消或错误出口怎样撤销登记，外部终结是否能与使用并发。单个 bool 结果不代替这些协议。

## 编译器实现引导

### 两种检查载体

safe 的全部检查位于 normalized IR；verified 检查位于 instantiated IR。前者必须保留责任、语义清理、调用契约和环境，不能把未解决的 safe 义务推迟到以后某个实例恰好可证。

PTC 提供类型、布局和已选实现依据。程序验证层独立维护内存状态、路径条件、算术、证明预算和运行检查，不把这些嵌入层规格改造成类型原子。

### 有预算的传播

~~~text
对每个控制流块：
  合并前驱中的可能效果与共同保证
  顺序应用操作及清理契约
  维护区域身份、内容版本、责任与依赖
  尝试预算内的区间、分离及三次以内算术推导
  对未知前提选择显式受检依据、已证明契约或报告缺口
  把各出口状态交给后继
~~~

循环和递归采用有上限的不动点与保守汇总。Proved、Refuted、Unknown 必须区分；预算耗尽不是真，也不是具体反例。

### 证明依赖与失效

使用 verified 契约时，编译器记录实例证明依赖；只有入口已兑现且依赖证明成立，才能交付程序。事实还记录生成它的检查、状态版本和有效范围。

优化不得先借一次检查建立依据，再删除仍是该依据唯一来源的检查路径。调用或写入可能破坏的事实须在后续使用前失效或重新建立。

高阶接口缺少必要关系时，编译器诊断指出具体的逃逸、旧区域保持或重复责任义务。对复杂回调优先要求显式契约，不无限制地生成并求解高阶条件网络。
