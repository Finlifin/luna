# Flurry 语法、视图、官方属性与高频陷阱速查

权威来源：`docs/grammar/{index.md,syntax}`、`library/attrs/`、`docs/comptime/official-attribute-keys.md`、`AGENTS.md` §5–6。

---

## 1. 表达式（偏后缀）与类型（偏前缀）速查

### 后缀表达式
| 语法 | 含义 | 说明 |
|---|---|---|
| `x.ref` / `x.*` | 取址 / 解引用 | 无 `&x`、无前缀 `*x` |
| `x.as(T)` | 类型转换 / trait 视角 / `newtype` 视角 | 非歧义方法直接点调用，不写冗余 `.as(Trait)` |
| `x.dyn(Trait)` | 构造动态接口 | 需环境时自动推导为 `%c dyn Trait` |
| `x.use(handler)` | 接入 `HandleError` / `StackPool` / `AsyncRuntime` / `derive` 策略 | 严格走协议，不鸭子类型 |
| `x.await` | 等待异步句柄 | 严格走 `builtin.Await` |
| `x match { arm, ... }` | 后缀模式匹配 | 末尾 `}` 后不写 `;` |
| `x matches pat` | 模式布尔谓词 | 用于 `if` 含结构体变体时加括号 |
| `x?` / `x!` / `x#` | 传播可选 / 错误 / 执行效应 | `if (x()!) { ... }` 须加括号 |
| `x! { arm, ... }` / `x# { arm, ... }` | 消除错误 / 安装效应处理器 | 优先于手写 `match` 壳 |
| `f(args) do ...` | 尾随闭包（post-`do`） | 优先接 `lambda` 形参，否则最后锚定形参 |
| `x'view` | Take view 视角读取 | 见 §3 |

### 前缀类型
| 语法 | 含义 | 注意点 |
|---|---|---|
| `?T` | 原生可选类型 | 嵌套 `??T` 不坍缩；无 `Option` |
| `!E T` / `![E1, E2] T` | 错误限定类型 | 错误行自动去重（`!E !E T == !E T`）；`![] T == T` |
| `#E T` / `#[E1, E2] T` | 效应限定类型 | 效应行**不去重**（保留嵌套层次） |
| `*T` | 指针类型 | 单一 `Copy` 指针，默认允许顺序别名 |
| `&r T` / `&(a, b) T` | 可达性限定 | `pub fn` 不自动推导；返回视图必须显式标注 |
| `%c fn(A) -> B` | 闭包限定类型 | 裸 `fn(A) -> B` 只接无捕获函数；多态回调写 `where c: Type.vars.Closure` |
| `dyn Trait` | 动态接口 | 裸 `dyn` 恒为 2 `usize`；带环境时为 `%c dyn Trait` |
| `refines { pred } T` | 精化类型 | `Itself` 指当前被精化类型 |
| `for<T: Type> R` | 高阶类型族 | 用于泛型关联类型（无 `assoc Item<T>` 语法） |
| `< x: T |- R >` / `< T -| x: U >` | CMTT 表达式/模式代码类型 | 仅 runtime 绑定；单洞限制 |

---

## 2. 运算符与词法细节

- **空白敏感中缀**：`+`、`-`、`*`、`/`、`%`、`+%`、`-%`、`*%`、`/%`、`<`、`>`、`<=`、`>=` 作二元运算符时两侧必须有空白（`a + b`、`a < b`）；紧贴时作泛型或一元负号（`Vec<u32>`、`-42`）。
- **复合赋值**：`+=`、`-=`、`*=`、`/=`、`%=`、`+%=`、`-%=`、`*%=`、`/%=`。
- **布尔与位逻辑**：关键字 `and`、`or`、`not`（`bool` 短路；`BitVec` 上逐位且**两侧都求值一次**，不短路）。无 `&`/`|`/`^`/`<<`/`>>`。
- **浮点字面量**：小数点两侧必须有数字（`1.0`、`0.5`、`1.0e6`；`1.`、`.5`、`1e6` 非法）。
- **无 `loop` / `extern`**：无限循环用 `while true { ... }`；C ABI 用 `^attrs.abi(.c)`。
- **保留字**：`Fn`、`axiom`、`default`、`extend`、`ghost`、`lemma`、`move`、`opaque`、`opens`、`static` 不可作普通标识符（但可作限定成员路径如 `DefaultAllocator.default`，导入改名用 `use attrs.derivation.default as automatic;`）。
- **统一命名空间**：局部变量会遮蔽外层循环标签（`:outer`）与类型名，切勿让局部变量与外层循环标签重名。

---

## 3. 全部源码级 Take View（`expr'kind`）

| 视图 | 含义 |
|---|---|
| `expr'type` | 不求值取得表达式静态 `Type` |
| `expr'bitvec` | 读取定宽 `BitVec<W>` 值快照；对可写位置 `x'bitvec[lo..hi] = rhs` 可做局部 RMW 写回 |
| `expr'tag_name` | 取得 `Symbol` 或 `enum` 当前叶变体路径 `str`（如 `"network.ready"`），不移动载荷 |
| `expr'tuple_enumerate` | 在 `inline for elem in tup'tuple_enumerate` 中逐项展开异构元组 |
| `expr'tuple_indexed` | 在 `inline for (i, elem) in tup'tuple_indexed` 中取得 `(comptime_idx, elem)` |
| `expr'attribute` | 编译期读取声明上的 `meta.Object` 属性对象 |
| `expr'multi_deref` | 剥离多层指针 `***T -> T`（值读取需 `Copy`） |
| `expr'cell` / `expr'refcell` | 规格层内存视图（存储槽 / 指针目标区间） |
| `expr'old` | 仅用于 `ensures` 后置条件中引用入口状态 |

> 严禁在六个内置包（`builtin`/`meta`/`build`/`attrs`/`std`/`verification`）的集中绑定层之外直接写 `.sym'builtin` 或 `'intrinsic`。

---

## 4. 官方属性清单（统一走 `^attrs.*`）

禁止直接手写裸 `__flurry_*` 键或旧 `.packed true` 配置；用户自定义领域元数据使用非 `__flurry_*` 前缀键（如 `^{ serialization_rename: "id" }`）：

| 属性 | 用途 |
|---|---|
| `^attrs.compilation.inline_always` / `inline_never` / `cold` | 热点内联与冷慢路径隔离 |
| `^attrs.packed.byte` / `^attrs.packed.bit` | 字节紧凑布局（`align = 1`）/ 位紧凑布局（LSB-first，直降 `BitVec<W>`） |
| `^attrs.layout.align(bytes)` | 显式最小对齐（2 的幂 `<= 2^29`，不与 packed 混用） |
| `^attrs.layout.{base_type(T), width(N), discrete_tag, dst}` | 离散标签 / 位模式枚举布局 |
| `^attrs.abi(.c)` | C 调用约定（要求效应行为空） |
| `^attrs.effects.direct_passing` | 0 参非 async 效应：安装时求值一次并直传 |
| `^attrs.effects.stack_strategy(.bounded_pool \| .guarded_pool \| .inline_frame)` | 限定 continuation 栈策略 |
| `^attrs.comptime_phase` | 标记单 trait 中的 comptime phase 成员 |
| `^attrs.derivation.default` | 标记本地 trait/类型的默认派生策略 |
| `^attrs.pattern.stable` | 标记自定义 `case` 视图纯且稳定，允许 Decision DAG 去重 |
| `^attrs.mem.volatile` | MMIO 易失内存（强制 P0，禁止与 packed 混用） |
| `^attrs.purity.p0` .. `p5` | 显式声明运行时纯度等级 |
| `^attrs.version.{experimental, stable, stable_since, deprecated}` | API 稳定性与 ABI 演进注解 |
| `^attrs.quote_fn_template.{for_match_arms, allow_non_exhaustive_instance}` | `template quote fn` 匹配臂聚合注解 |

---

## 5. 容易混淆的语义细则

1. **`let` 不冻结内部状态**：`let` 仅禁止对绑定名本身重赋值（`x = ...`）；`let` 绑定的结构体字段修改（`x.f = 1`）或经指针修改（`p.* = 1`）合法；`var` 允许整体重赋值。
2. **聚合逆序 `Drop`**：结构体字段、元组元素、数组元素均按**逆声明顺序**析构（与 Rust 正序相反），且用户自定义 `Drop.drop(*self)` 先于字段析构运行。
3. **`error! { catch e => ... }` 的坑**：`catch pat` 绑定的是**完整错误限定值 `!E T`** 而非解包后的错误载荷；单个 `catch` 是 post-catch，会吃掉前面普通错误臂的结果。一般错误恢复优先用普通臂 `expr! { .Variant => fallback, }` 或 `.use(adaptor)`。
4. **`Tuple<A, B>` vs `(A, B)`**：类型永远写 `Tuple<A, B>`；`(A, B)` 是包含两个 `Type` 值的编译期元组值，不是类型！
5. **Normal-form 头不展开**：`pure comptime fn Id<T> -> Type { T }` 保持 `Id<u32> != u32`；需要求值展开为目标类型时用圆括号 `pure comptime fn Id(T: Type) -> Type { T }`。
6. **Trait 约束语法**：写 `where T :- A + B` 或 `where T, requires T :- A + B`；否定约束只放 `requires not (T :- C)`。严禁 `where T requires A`。
7. **指针字段投影与目标引导读取**：`p.field` 原始类型为 `*Field`；存在明确值目标类型且 `Field :- Copy` 时自动读取，无目标上下文时保持 `*Field`（显式读值写 `p.field.*`）。
8. **Comptime 无指针**：`comptime fn` / `pure comptime trait` 的 `self` 使用值引用语义，禁止 `*self`、`.ref`、`.*`。

---

## 6. 当前编译器阶段性边界（写代码时留心）

以下以当前 `dev` 基线实测为准（不得因此阉割内置包设计，但在编写应用/测试代码时应知悉）：
- `BitVec<N>` 固有 `impl` 当前按常见 2 的幂位宽（`1..128`）显式展开，符号宽度 `impl BitVec<N> where N: Integer` 待完善。
- 跨元素 `.dst true` 多字节模式枚举尚在推进中；UTF-8 等变长编码暂用单字节 `Utf8Byte` + 定宽 `Utf8Seq{2,3,4}` 组合（参见 `library/std/text/utf8.fl`）。
- 抽象 trait `case some(...)` 成员尚未接通；`OptionCase` 当前通过 `option_case_is_some` + `unsafe fn option_case_null` 兑现。
- `Send`/`Sync` 自动派生尚待接通，并发类型当前需显式 `impl Send`/`impl Sync`。
- 禁止为裸 `*T` 写宽泛 trait `impl`（最浅层解引用优先规则会遮蔽所指类型的方法）。
- 变参 `Tuple<.Es = Es>` 的统一 `Eq` 尚待推进；自定义多字段数据结构优先用具名 `struct` + `derive Eq, Debug`。
