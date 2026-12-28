# 运算符与后缀协议

**语言：** [English](../../../../docs/basics/operators.md) · 简体中文

## Intro

系统级编程、数值计算与底层协议处理经常在同一段代码中同时需要多种算术与位级变体：普通溢出检查算术、模 2^W 回绕算术、边界夹紧饱和算术、面向张量/向量的广播算术、序列与位向量拼接，以及标准移位与循环移位。若为每一种变体都增设孤立的词法 token 并定义互不相通的协议 trait，会导致语法膨胀、词法歧义加剧，且难以被库作者扩展。

Flurry 利用词法层的**空白分隔中缀算符（separated op）**机制，为 `<`、`>`、`+`、`-`、`*`、`/`、`%` 这 7 个基础二元算符引入了**算符后缀（operator postfix）**体系：紧跟在首字符之后的后缀作为纯编译期字符串参数 `.postfix: str` 传入统一的运算符协议 trait。这一设计将拼接（`++`）、回绕算术（`+%`、`-%`、`*%`、`/%`）、饱和算术（`+|`、`-|`、`*|`、`/|`）、广播算术（`+.`、`-.`、`*.`、`/.`、`%.`）以及移位与旋转（`<<`、`<<<`、`>>`、`>>>`）全部收敛到同一套正交机制中，同时为标准库与用户类型保留了受控且无词法歧义的后缀扩展能力。

---

## 语法

```text
separated_op_head -> < | > | + | - | * | / | %
separated_op_postfix_char -> < | > | - | + | / | * | % | ^ | & | ! | # | . | |
separated_op -> <ws> separated_op_head separated_op_postfix_char{0,4} <ws>
```

其中 `<ws>` 表示前后均必须存在空白字符（空格、制表符、换行等；词法分析器不将空白吞入算符 token 本体，仅检查前后邻接边界）。后缀长度为 `0` 到 `4` 个字符，因此完整 separated op 的字符总长度为 `1` 到 `5`。

中缀、复合赋值与拼接模式的相关产生式见 [全局语法](../../../../docs/grammar/syntax)：

```text
-- 算术与后缀中缀算符（均要求两侧空白）
infix -> ...
    | expr separated_plus_op expr
    | expr separated_minus_op expr
    | expr separated_star_op expr
    | expr separated_slash_op expr
    | expr separated_percent_op expr
    | expr separated_lt_op expr
    | expr separated_gt_op expr
    ...

-- 复合赋值（仅保留基础形式，无后缀变体）
add_assignment -> expr += expr
sub_assignment -> expr -= expr
mul_assignment -> expr *= expr
div_assignment -> expr /= expr
rem_assignment -> expr %= expr

-- 拼接模式（++ 同样作为 separated op，要求两侧空白）
concat_pattern -> pattern ++ pattern
```

---

## 正式定义

### 词法规则与例外

1. **双侧空白边界**：仅当首字符之前与末后缀字符之后**均紧邻空白字符**时，词法器才将该字符序列识别为携带后缀载荷的 separated op（对应 7 类 token，各自附带 `0..=4` 字符的后缀字符串）。只要至少一侧紧贴非空白字符，就不构成 separated op，而是回退按常规紧贴 token 规则切分：
   - `Vec<Vec<i32>>` 中 `>>` 左侧紧贴 `i32`，切分为两个独立的闭合尖括号 `>`，不会误判为右移算符；
   - `-23` 中 `-` 右侧紧贴 `23`，切分为一元负号与整数字面量；
   - `a + -b` 中 `+` 两侧为空白、`-` 右侧紧贴 `b`，切分为 `SeparatedPlus("")` 与一元 `Minus`；
   - `a +- b` 中 `+-` 整体两侧均为空白，切分为单个 `SeparatedPlus("-")`；
   - `*%{ ... }` 中 `%` 后紧贴 `{` 而非空白，不构成 separated op。
2. **后缀字符集与长度上限**：后缀字符只能选自以下 13 个字符：`<>-+/*%^&!#.|`。后缀最多 4 个字符（完整算符总长最多 5 个字符）。超过 4 个后缀字符或包含集合外字符的连续符号序列不会被接纳为合法 separated op。由于 `=` 不在这 13 个字符中，比较符 `<=`、`>=` 与基础复合赋值 `+=`、`-=`、`*=`、`/=`、`%=` 在词法上与 separated op 完全正交。
3. **保留词法优先项**：以下两类以 `-` 开头的符号序列始终优先于 separated op，绝不解释为 `-` 的后缀算符：
   - `--`（以及任何以 `--` 开头的序列）：始终作为行注释起始；
   - `->`：始终作为箭头 token（`Arrow`，用于函数返回类型、lambda 返回类型与函数类型表达式）。
4. **CMTT 上下文模式类型的 `-|`**：由于 `|` 位于后缀字符集中，上下文模式类型 `< S -| x: T >` 中的 `-|`（以及紧接闭合尖括号与空白的 `< S -|> `）在词法层可能落入 `SeparatedMinus("|")` 或 `SeparatedMinus("|>")`。语法分析器在 `< ... >` 上下文模式类型语法边界内按 CMTT 分隔符解释 `-|`（并在后者中将 `>` 作为闭合尖括号）；在普通表达式位置 `a -| b` 则按饱和减法解析，二者由外层语法上下文唯一确定，互不冲突。
5. **模式中的 `++`**：拼接模式 `p ++ q` 中的 `++` 同步采用 separated op（`SeparatedPlus("+")`），书写时两侧同样必须留有空白。
6. **移除回绕复合赋值**：语言不再提供 `+%=`、`-%=`、`*%=`、`/%=` 回绕复合赋值系列；需要回绕或饱和原地更新时，应显式写作 `x = x +% y` 或 `x = x +| y`。普通复合赋值 `+=`、`-=`、`*=`、`/=`、`%=` 保持原样，不引入后缀机制。

---

### 运算符优先级与结合性

带后缀的 separated op 原则上按首字符归入对应的优先级层级；同时，为了防止移位算符与相等/大小比较或加减运算结合错乱，**非空后缀的 `<...` 与 `>...`** 拥有独立的优先级层级 `55`（严格高于比较 `40`、严格低于加减 `60`）。所有中缀算术、移位与后缀算符均为**左结合**。

| 优先级 | 类别 | 运算符 | 结合性 |
|--------|------|--------|--------|
| 10 | 逻辑蕴含 | `==>` | 左 |
| 20 | 逻辑 / 逐位或 | `or` | 左 |
| 30 | 逻辑 / 逐位与 | `and` | 左 |
| 35 | 管道 | `\|>` | 左 |
| 40 | 比较与类型关系 | `==`、`!=`、`<`（空后缀）、`>`（空后缀）、`<=`、`>=`、`:`、`:-`、`matches` | 左 |
| 50 | 函数箭头 | `->` | 右 / 按箭头规则 |
| 55 | 非空后缀尖括号算符 | `<<`、`<<<`、`>>`、`>>>` 及其他非空后缀 `<...`、`>...` | 左 |
| 60 | 加减族（含全部后缀） | `+`、`-`、`++`、`+%`、`-%`、`+\|`、`-\|`、`+.`、`-.` 及其他 `+...`、`-...` | 左 |
| 70 | 乘除模族（含全部后缀） | `*`、`/`、`%`、`*%`、`/%`、`*\|`、`/\|`、`*.`、`/.`、`%.` 及其他 `*...`、`/...`、`%...` | 左 |
| 80 | 并集类型 | `\|` | 左 |
| 90 | 前缀 | `-expr`、`not expr` 等 | 前缀 |
| 100 | 调用与后缀控制 | `()`、`[]`、`{}`、`<>`、`#`、`!`、`?`、`match`、`do` | 后缀 |
| 110 | 投影与视图 | `.`、`'` | 后缀 |

关键优先级交互说明：

- **移位与比较/加减**：由于非空后缀 `<...` / `>...` 位于 `55`，`a == b << 1u32` 解析为 `a == (b << 1u32)`，而 `a + 1 << 2u32` 解析为 `(a + 1) << 2u32`。这避免了传统 C 族优先级中 `a + b << 1` 与 `flags & mask == 0` 类的常见直觉陷阱。
- **拼接 `++` 的层级**：`++` 作为首字符为 `+` 的后缀算符，统一归入加减族优先级 `60`（不再单独占据 `70`）。因此 `a ++ b ++ c` 左结合为 `(a ++ b) ++ c`。
- **同级左结合**：如 `a +% b -% c` 解析为 `(a +% b) -% c`。

---

### 协议 Trait 映射

7 类 separated op 根据首字符以及后缀是否为空，统一映射到 `builtin.protocols.ops`（运行时）与 `meta.ops`（编译期）中的协议 trait：

| 首字符 | 后缀 | Runtime 协议 | Comptime 协议 | 方法名 |
|--------|------|--------------|---------------|--------|
| `+` | 任意（默认 `""`） | `builtin.Add<.Rhs = R, .postfix = P>` | `meta.ComptimeAdd<.Rhs = R, .postfix = P>` | `add` |
| `-` | 任意（默认 `""`） | `builtin.Sub<.Rhs = R, .postfix = P>` | `meta.ComptimeSub<.Rhs = R, .postfix = P>` | `sub` |
| `*` | 任意（默认 `""`） | `builtin.Mul<.Rhs = R, .postfix = P>` | `meta.ComptimeMul<.Rhs = R, .postfix = P>` | `mul` |
| `/` | 任意（默认 `""`） | `builtin.Div<.Rhs = R, .postfix = P>` | `meta.ComptimeDiv<.Rhs = R, .postfix = P>` | `div` |
| `%` | 任意（默认 `""`） | `builtin.Rem<.Rhs = R, .postfix = P>` | `meta.ComptimeRem<.Rhs = R, .postfix = P>` | `rem` |
| `<` | 空（`""`） | `builtin.Ord` | `meta.ComptimeOrd` | `lt` |
| `>` | 空（`""`） | `builtin.Ord` | `meta.ComptimeOrd` | `gt` |
| `<` | 非空 `P` | `builtin.Lt<.Rhs = R, .postfix = P>` | `meta.ComptimeLt<.Rhs = R, .postfix = P>` | `lt` |
| `>` | 非空 `P` | `builtin.Gt<.Rhs = R, .postfix = P>` | `meta.ComptimeGt<.Rhs = R, .postfix = P>` | `gt` |

#### 核心声明形态

运行时协议定义在 `builtin.protocols.ops` 中：

```flurry
-- builtin.protocols.ops
pub trait Add where .Rhs: Type = Self, .postfix: str = "" {
    assoc Output: Type;

    fn add(self, rhs: Rhs) -> Output;
}
-- Sub、Mul、Div、Rem 同形

pub trait Lt where .Rhs: Type = Self, postfix: str {
    assoc Output: Type;

    fn lt(self, rhs: Rhs) -> Output;
}

pub trait Gt where .Rhs: Type = Self, postfix: str {
    assoc Output: Type;

    fn gt(self, rhs: Rhs) -> Output;
}
```

对应的编译期协议定义在 `meta.ops` 中，使用 `pure comptime trait`（两相协议的设计原则见 [Trait 的 comptime/runtime 两相](../comptime/the-comptime-phases-of-traits.md)）：

```flurry
-- meta.ops
pub pure comptime trait ComptimeAdd where .Rhs: Type = Self, .postfix: str = "" {
    assoc Output: Type;

    pure comptime fn add(self, rhs: Rhs) -> Output;
}
-- ComptimeSub、ComptimeMul、ComptimeDiv、ComptimeRem 同形

pub pure comptime trait ComptimeLt where .Rhs: Type = Self, postfix: str {
    assoc Output: Type;

    pure comptime fn lt(self, rhs: Rhs) -> Output;
}

pub pure comptime trait ComptimeGt where .Rhs: Type = Self, postfix: str {
    assoc Output: Type;

    pure comptime fn gt(self, rhs: Rhs) -> Output;
}
```

#### 协议演进与语义边界

1. **统一 `Concat` 至 `Add<.postfix = "+">`**: 原有的独立 `builtin.Concat` 与 `meta.ComptimeConcat` trait 予以移除，所有拼接操作统一经由 `Add<..., .postfix = "+">` 与 `ComptimeAdd<..., .postfix = "+">` 表达。模式匹配协议 `ConcatPatternView` 与 `StableConcatPatternView` 承担的是模式拆解与观察稳定性职责，与值拼接正交，因此继续独立保留。
2. **`Ord` 与 `Lt` / `Gt` 的严格分工**：空后缀的 `<`、`>`（以及 `<=`、`>=`）继续由 `Ord` / `ComptimeOrd` 负责，保留 `*self` 借用比较与固定返回 `bool` 的契约；`Lt` / `Gt`（及其编译期对应 `ComptimeLt` / `ComptimeGt`）专用于**非空后缀**，因此参数 `postfix: str` 不设空串默认值，且永远不接管空后缀 `<`、`>`。
3. **编译期参数参与实例身份与一致性（Coherence）**：`.postfix` 是普通的编译期 `str` 参数，完整参与 trait 实例身份判定与全局 coherence 校验。不同的 `.postfix` 值代表不同的 trait 实例，因此同一个类型可以同时实现 `Add`（默认 `.postfix = ""`）、`Add<.postfix = "%">`、`Add<.postfix = "|">`、`Add<.postfix = "+">` 等多个实例而不发生冲突。
4. **求值顺序与调用契约**：所有 separated op 严格按源码从左到右先求值左操作数一次、再求值右操作数一次，随后将二者传入所选实现的对应方法；方法的纯度、错误行、效应行、执行阶段以及仿射资源移动契约均与普通方法调用完全一致。

---

### 标准算符后缀约定与内置实现

内置包与标准库为以下高频算符后缀确立了统一语义约定：

| 后缀 | 语义类别 | 代表算符 | 对应协议实例 |
|------|----------|----------|--------------|
| `""` | 标准算术 / 顺序比较 | `+` `-` `*` `/` `%` `<` `>` | `Add` / `Sub` / `Mul` / `Div` / `Rem`（默认 `.postfix = ""`）；`Ord` |
| `%` | 回绕算术（wrapping arith） | `+%` `-%` `*%` `/%` | `Add` / `Sub` / `Mul` / `Div` 配合 `.postfix = "%"` |
| `\|` | 饱和算术（saturating arith） | `+\|` `-\|` `*\|` `/\|` | `Add` / `Sub` / `Mul` / `Div` 配合 `.postfix = "\|"` |
| `.` | 广播算术（broadcast arith） | `+.` `-.` `*.` `/.` `%.`（及 `<.` `>.`） | 对应基础协议配合 `.postfix = "."` |
| `+` | 拼接（concat） | `++` | `Add<.postfix = "+">` / `ComptimeAdd<.postfix = "+">` |
| `<` | 标准左移 | `<<` | `Lt<.Rhs = u32, .postfix = "<">` |
| `>` | 标准右移 | `>>` | `Gt<.Rhs = u32, .postfix = ">">` |
| `<<` | 循环左移（rotate left） | `<<<` | `Lt<.Rhs = u32, .postfix = "<<">` |
| `>>` | 循环右移（rotate right） | `>>>` | `Gt<.Rhs = u32, .postfix = ">>">` |

#### 各类内置实现的详细契约

1. **回绕算术（`%`）**：
   - 为全部内置定宽整数（`i8`..`i128`、`u8`..`u128`、`isize`、`usize`）实现 `Add`、`Sub`、`Mul`、`Div` 的 `.postfix = "%"` 实例。
   - `+%`、`-%`、`*%` 按二进制补码（有符号）或模 2^W（无符号）执行回绕算术，不因数值溢出中止。
   - `/%` 对除数为 `0` 仍按零除错误处理（不静默返回任意值）；有符号整数边界情形 `MIN /% -1` 按二进制补码回绕为 `MIN`，而不是溢出中止。
2. **饱和算术（`|`）**：
   - 为全部内置定宽整数实现 `Add`、`Sub`、`Mul`、`Div` 的 `.postfix = "|"` 实例。
   - `+|`、`-|`、`*|` 在结果越界时夹紧至目标类型的 `MAX` 或 `MIN`。
   - `/|` 对除数为 `0` 仍按零除错误处理；有符号整数边界情形 `MIN /| -1` 饱和夹紧为 `MAX`。
3. **广播算术（`.`）**：
   - `.` 作为多维张量、数组、SIMD 向量等容器与标量或兼容形状之间逐元素广播运算的统一后缀约定（例如 `matrix +. vec`、`xs *. 2.0`）。
   - 由各容器类型依据自身的维度广播与形状相容性契约实现对应的 `.postfix = "."` 实例；不要求标量类型自身实现无意义的广播变体。
4. **拼接（`++`）**：
   - 统一通过 `Add<.postfix = "+">` 与 `ComptimeAdd<.postfix = "+">` 表达：
     - 位向量拼接：`BitVec<W1> ++ BitVec<W2> -> BitVec<W1 + W2>`（高位在左、低位在右）；
     - 运行时文本与容器拼接：如 `String ++ str` 等标准库序列类型；
     - 编译期拼接：`str ++ str -> str` 与 `meta.List<T> ++ meta.List<T> -> meta.List<T>`（经由 `ComptimeAdd<.postfix = "+">`）。
5. **移位与循环移位（`<<`、`>>`、`<<<`、`>>>`）**：
   - 为全部内置定宽整数以及 `BitVec<W>` 实现对应的 `Lt` / `Gt` 实例（`Rhs = u32`，`Output = Self`）：
     - `x << n`（`Lt<.Rhs = u32, .postfix = "<">`）：标准左移，低位补 `0`；当 `n >= bit_width(Self)` 时触发确定的运行时检查失败（panic；在 comptime 中报编译错误）。
     - `x >> n`（`Gt<.Rhs = u32, .postfix = ">">`）：标准右移，有符号整数执行算术右移（符号位扩展），无符号整数与 `BitVec<W>` 执行逻辑右移（高位补 `0`）；当 `n >= bit_width(Self)` 时触发确定的检查失败。
     - `x <<< n`（`Lt<.Rhs = u32, .postfix = "<<">`）：循环左移（等价于 `rotate_left(n)`），移位量自动按位宽取模，不会因 `n >= bit_width(Self)` 失败。
     - `x >>> n`（`Gt<.Rhs = u32, .postfix = ">>">`）：循环右移（等价于 `rotate_right(n)`），移位量自动按位宽取模，不会因 `n >= bit_width(Self)` 失败。
   - 若确实需要“移位量按位宽取模的非循环移位（wrapping shift）”，应继续使用显式方法 `wrapping_shl` / `wrapping_shr` 或 `math` 模块函数，而不混淆标准移位的越界保护。
6. **用户自定义后缀**：
   - 用户代码与第三方库可为自定义类型实现任意合法后缀（如 `+.`、`*^`、`+#`、`<>` 等），只要后缀完全由 `<>-+/*%^&!#.|` 组成、后缀长度在 `1..=4` 之内，且完整算符拼写不是 `--` 或 `->`。
   - 所有自定义后缀实现完整遵守语言的孤儿规则与全局 coherence 约束。

---

## 常见示例

### 回绕、饱和、移位与泛型约束

```flurry
fn arith_demo(a: u8, b: u8, shift: u32) -> Tuple<u8, u8, u8, u8> {
    let wrapped = a +% b;
    let clamped = a +| b;
    let shifted = a << shift;
    let rotated = a <<< 3u32;
    (wrapped, clamped, shifted, rotated)
}

fn generic_sat_add(x: T, y: T) -> T
where
    T :- Add<.Rhs = T, .postfix = "|">,
    requires T.as(Add<.Rhs = T, .postfix = "|">).Output == T,
{
    x +| y
}
```

由于全部内置定宽整数都提供对应的标准 trait 实现，`generic_sat_add(200u8, 100u8)` 可直接满足泛型约束并在编译期通过检查，运行时返回饱和结果 `255u8`。

### 拼接与自定义广播后缀

```flurry
struct Vec2 {
    x: f64,
    y: f64,
}

-- 标量广播加法：v +. s
impl Add<.Rhs = f64, .postfix = "."> for Vec2 {
    assoc Output: Type = Vec2;

    fn add(self, rhs: f64) -> Vec2 {
        Vec2 { x: self.x + rhs, y: self.y + rhs }
    }
}

comptime fn greeting(name: str) -> str {
    "hello, " ++ name
}
```

### 优先级区分移位、加减与比较

```flurry
fn bit_mask_matches(flags: u32, bit: u32) -> bool {
    -- 非空后缀 < / > 优先级为 55，高于 == (40)、低于 + (60)
    -- 等价于 flags == (1u32 << (bit + 1u32))
    flags == 1u32 << bit + 1u32
}
```

### 常见拒绝示例

```flurry
-- 词法错误：缺失两侧空白，a+%b 中的 +% 不作为 separated op
-- let bad_spacing = a+%b;

-- 语法错误：已移除回绕复合赋值系列
-- var acc: u8 = 250u8;
-- acc +%= 10u8; -- 应改写为 acc = acc +% 10u8;

-- 词法错误：后缀长度超过上限 4（总长 6）
-- let too_long = a +%%%%% b;

-- 运行时 panic / 编译期错误：移位量达到或超过位宽
-- let bad_shift = 1u32 << 32u32;
```

---

## 内置定宽整数算术边界值速查表

下表列出回绕算术（`%`）、饱和算术（`|`）以及移位/循环移位（`<<`、`>>`、`<<<`、`>>>`）在典型极值与边界输入下的确定行为，所有后端快路（LLVM 指令/intrinsic）必须与下表保持逐项一致：

| 算符类别 | 示例表达式 | 确定结果 / 行为 | 关键语义说明 |
|----------|------------|-----------------|--------------|
| 无符号回绕加 | `255u8 +% 1u8` | `0u8` | 模 `2^8` 回绕，不中止 |
| 无符号回绕减 | `0u8 -% 1u8` | `255u8` | 模 `2^8` 回绕，不中止 |
| 有符号回绕乘 | `100i8 *% 2i8` | `-56i8` | 二进制补码低 8 位截断回绕 |
| 有符号回绕除极值 | `-128i8 /% -1i8` | `-128i8` | `MIN /% -1` 回绕为 `MIN`，不溢出中止 |
| 回绕除零 | `10u32 /% 0u32` | 零除错误（中止 / 编译期报错） | 回绕后缀不屏蔽除零错误 |
| 无符号饱和加 | `200u8 +\| 100u8` | `255u8` | 上溢夹紧至 `u8.MAX` |
| 无符号饱和减 | `10u8 -\| 30u8` | `0u8` | 下溢夹紧至 `0u8` |
| 有符号饱和减 | `-100i8 -\| 50i8` | `-128i8` | 下溢夹紧至 `i8.MIN` |
| 有符号饱和除极值 | `-128i8 /\| -1i8` | `127i8` | `MIN /\| -1` 饱和夹紧至 `MAX` |
| 饱和除零 | `10i32 /\| 0i32` | 零除错误（中止 / 编译期报错） | 饱和后缀不屏蔽除零错误 |
| 标准左移正常 | `0x01u8 << 3u32` | `0x08u8` | 低位补 `0` |
| 标准左移越界 | `1u8 << 8u32` | 运行时 panic / comptime 报错 | 移位量 `n >= bit_width` 触发确定检查失败 |
| 无符号标准右移 | `0x80u8 >> 1u32` | `0x40u8` | 逻辑右移，高位补 `0` |
| 有符号标准右移 | `-8i8 >> 1u32` | `-4i8` | 算术右移，高位扩展符号位 |
| `BitVec` 标准右移 | `0b1010 >> 1u32` | `0b0101` | 逻辑右移，高位补 `0` |
| 循环左移超位宽 | `0x81u8 <<< 9u32` | `0x03u8` | 移位量按 8 取模（等价于 `<<< 1u32`），不报错 |
| 循环右移超位宽 | `0x03u8 >>> 9u32` | `0x81u8` | 移位量按 8 取模（等价于 `>>> 1u32`），不报错 |

---

## 进阶示例：两相自定义后缀与 CMTT 边界消歧

### 同时为编译期与运行时实现自定义算符后缀

由于 `.postfix` 是普通编译期 `str` 参数，用户类型可分别通过 `impl Add<..., .postfix = P>` 与 `comptime impl ComptimeAdd<..., .postfix = P>` 在两个宇宙提供一致的后缀运算体验：

```flurry
struct FixedPoint {
    raw: i32, -- 16.16 定点数
}

-- 运行时回绕加法：a +% b
impl Add<.Rhs = FixedPoint, .postfix = "%"> for FixedPoint {
    assoc Output: Type = FixedPoint;

    fn add(self, rhs: FixedPoint) -> FixedPoint {
        FixedPoint { raw: self.raw +% rhs.raw }
    }
}

-- 编译期回绕加法：在 const 或 comptime fn 中使用同一 +% 语法
comptime impl ComptimeAdd<.Rhs = FixedPoint, .postfix = "%"> for FixedPoint {
    assoc Output: Type = FixedPoint;

    pure comptime fn add(self, rhs: FixedPoint) -> FixedPoint {
        FixedPoint { raw: self.raw +% rhs.raw }
    }
}

-- 运行时自定义点积乘法后缀：a *^ b（后缀 "^"）
impl Mul<.Rhs = FixedPoint, .postfix = "^"> for FixedPoint {
    assoc Output: Type = i64;

    fn mul(self, rhs: FixedPoint) -> i64 {
        self.raw.as(i64) * rhs.raw.as(i64)
    }
}
```

同一个 `FixedPoint` 类型同时拥有 `Add<.postfix = "%">` 与 `Mul<.postfix = "^">`，且还可以继续定义默认空后缀的 `Add`（检查溢出加法）与 `Add<.postfix = "|">`（饱和加法），彼此的 trait 实例身份完全独立，不会触发 coherence 冲突。

### CMTT `-|` 与表达式饱和减法 `-|` 的上下文分工

由于 `|` 属于 13 个合法后缀字符之一，词法器在扫描两侧带空白的 `-|` 时统一产出 `SeparatedMinus("|")`（当紧接闭合 `>` 与空白时为 `SeparatedMinus("|>")`）。语法分析器根据当前所处的语法产生式确定其角色：

1. **普通表达式上下文**：`let diff = a -| b;` 解析为中缀饱和减法，路由至 `Sub<.Rhs = ..., .postfix = "|">`。
2. **CMTT 上下文模式类型 `< ... >` 内部**：在解析 `< S -| x: T >` 或空上下文尾部 `< S -|> ` 时，语法分析器识别该 token 为 CMTT 模式上下文分隔符 `-|`（并在后者中将尾部的 `>` 用作闭合尖括号）。

这种“词法统一切分 + 语法边界定向识别”的策略既无需在词法层引入脆弱的模式状态机，也保证了表达式与 CMTT 类型语法之间零冲突。

---

## 词法扫描与优先级解析逐步推演

### 示例 1：混合空白与紧贴符号的词法切分

给定表达式：

```flurry
let mask = (a + 1u32 << 2u32) == (b - -c) and d ++ e == target;
```

1. **词法切分**：
   - `+`、`<<`、`==`、`-`（第一个）、`++`、`==` 两侧均有空白，分别切分为 `SeparatedPlus("")`、`SeparatedLt("<")`、`EqEq`、`SeparatedMinus("")`、`SeparatedPlus("+")`、`EqEq`；
   - 第二个 `-` 右侧紧贴 `c`，切分为一元前缀 `Minus`。
2. **Pratt 优先级归约**：
   - `a + 1u32`（优先级 `60`）优先于 `<<`（优先级 `55`），构成 `(a + 1u32) << 2u32`；
   - `-c`（前缀优先级 `90`）优先于 `b - ...`（优先级 `60`），构成 `b - (-c)`；
   - `d ++ e`（优先级 `60`）优先于 `==`（优先级 `40`），构成 `(d ++ e) == target`；
   - 两个 `==`（优先级 `40`）均优先于逻辑 `and`（优先级 `30`）。
3. **协议映射**：
   - `a + 1u32` → `Add<.Rhs = u32, .postfix = "">.add`；
   - `... << 2u32` → `Lt<.Rhs = u32, .postfix = "<">.lt`；
   - `d ++ e` → `Add<.Rhs = ..., .postfix = "+">.add`。

### 示例 2：空后缀 `<` 与非空后缀 `<<` 对比

| 表达式 | 解析树 | 路由协议 |
|--------|--------|----------|
| `a < b` | `a < b`（优先级 `40`） | `builtin.Ord.lt(a.ref, b.ref) -> bool` |
| `a << b` | `a << b`（优先级 `55`） | `builtin.Lt<.Rhs = ..., .postfix = "<">.lt(a, b) -> Output` |
| `a < b << 1u32` | `a < (b << 1u32)` | 内层走 `Lt<.postfix = "<">`，外层走 `Ord.lt` |
| `a + 1u32 < b` | `(a + 1u32) < b` | 内层走 `Add<.postfix = "">`，外层走 `Ord.lt` |
| `a + 1u32 << 2u32` | `(a + 1u32) << 2u32` | 内层走 `Add<.postfix = "">`，外层走 `Lt<.postfix = "<">` |

---

## 泛型算符约束、Coherence 与 `BitVec` 协作示例

### 1. 泛型函数按算符后缀精确约束能力

由于 `.postfix` 是普通编译期 `str` 参数，泛型代码可以在 `where` 子句中精确声明“需要回绕算术”“需要广播乘法”或“需要循环右移”，并且同一泛型签名可以同时组合多个不同后缀的同一基础协议：

```flurry
-- 同时要求普通加法（默认 .postfix = ""）与回绕加法（.postfix = "%"）
fn add_both(a: T, b: T) -> Tuple<T, T>
where
    T :- Copy,
    T :- Add<.Rhs = T>,
    T :- Add<.Rhs = T, .postfix = "%">,
    requires T.as(Add<.Rhs = T>).Output == T,
    requires T.as(Add<.Rhs = T, .postfix = "%">).Output == T,
{
    let checked = a + b;
    let wrapped = a +% b;
    (checked, wrapped)
}

-- 要求类型支持循环左移（<<<）与标准右移（>>）
fn mix_bits(value: T, rot: u32, shift: u32) -> T
where
    T :- Lt<.Rhs = u32, .postfix = "<<">,
    T :- Gt<.Rhs = u32, .postfix = ">">,
    requires T.as(Lt<.Rhs = u32, .postfix = "<<">).Output == T,
    requires T.as(Gt<.Rhs = u32, .postfix = ">">).Output == T,
{
    (value <<< rot) >> shift
}
```

### 2. `BitVec` 拼接（`++`）与移位协议联动

在位级协议组装中，`++`（`Add<.postfix = "+">`）与 `<<` / `>>` / `<<<` / `>>>`（`Lt` / `Gt`）以及 `and` / `or` / `not` 协同工作，且编译期计算与运行时执行使用同一套表面语法：

```flurry
fn pack_frame(tag: BitVec<4>, seq: BitVec<4>, payload: BitVec<8>) -> BitVec<16> {
    -- 高位在左、低位在右：BitVec<4> ++ BitVec<4> -> BitVec<8>
    let header: BitVec<8> = tag ++ seq;
    -- 旋转低 8 位并与头部拼接构成 16 位帧
    let mixed_payload: BitVec<8> = payload >>> 2u32;
    header ++ mixed_payload
}

comptime fn build_banner(prefix: str, items: meta.List<str>) -> meta.List<str> {
    -- 编译期走 meta.ComptimeAdd<.postfix = "+">
    let tagged = "[" ++ prefix ++ "]";
    [tagged] ++ items
}
```

### 3. 左右操作数求值顺序与副作用保真

无论底层算符是否由编译器快路降码至原生 LLVM 指令，Flurry 严格保证二元算符的求值顺序契约：

1. **左操作数先于右操作数**：在 `lhs <op> rhs` 中，`lhs` 总是先完整求值（含其内部所有函数调用、错误传播或效应触发），随后再求值 `rhs`。
2. **各求值恰好一次**：左右操作数均只求值一次，且结果按方法签名语义移动或复制到协议方法的 `self` 与 `rhs` 形参。
3. **无短路例外**：全部 7 类 separated op 均无短路语义（仅 `bool` 上的关键字 `and` / `or` 具备短路求值）。

```flurry
fn eval_order_demo(counter: *u32) -> u32 {
    -- 先执行 next_step(counter) 得到左操作数，再执行第二次 next_step(counter) 得到右操作数
    -- 随后调用 Add<.Rhs = u32, .postfix = "%">.add
    next_step(counter) +% next_step(counter)
}
```

### 4. Coherence 与非法后缀边界汇总

| 情形 | 合法性 | 说明 |
|------|--------|------|
| 同一类型为 `Add`（`""`）、`Add<.postfix = "%">`、`Add<.postfix = "\|">` 分别写 `impl` | 合法 | `.postfix` 值不同，构成互不重叠的 trait 实例 |
| 同一类型为同一个 `.postfix = "%"` 重复写两个 `Add` `impl` | 静态拒绝 | 违反全局 coherence 一致性 |
| 为外部类型（非内置包内对 builtin 类型）实现外部 trait `Add<.postfix = "#">` | 静态拒绝 | 遵守标准孤儿规则，自定义后缀不获得孤儿豁免 |
| 为 `Lt` / `Gt` 实现 `.postfix = ""` 试图接管普通 `<` / `>` | 无效 / 不接管 | 空后缀 `<` / `>` 固定路由至 `Ord` / `ComptimeOrd` |
| 实现后缀为 `"-"` 且首字符为 `-`（即 `--`）或 `">"` 且首字符为 `-`（即 `->`） | 不可经算符语法触发 | `--` 恒为行注释，`->` 恒为箭头 token，词法层永远优先拦截 |
| 后缀包含 `=`（如 `+=`、`+%=`）或字母（如 `+a`） | 词法拒绝 / 按其他产生式切分 | `=` 与字母均不在 13 字符后缀集中 |

---

## 复合赋值与后缀算符的明确边界

为了避免复合赋值与后缀算符叠加导致算符矩阵爆炸（例如 `+%=`、`+|=`, `+.=` 等数十种低频变体），Flurry 对复合赋值采取精简且正交的边界策略：

1. **保留 5 种基础复合赋值**：`+=`、`-=`、`*=`、`/=`、`%=` 作为独立赋值语句产生式存在，其语义对应标准算术运算的原地更新，要求左值位置为可变 `var` 绑定或有效可写指针目标。
2. **明确移除后缀复合赋值**：语言不再支持 `+%=`、`-%=`、`*%=`、`/%=` 等回绕复合赋值系列；当需要对变量执行回绕、饱和、广播或移位更新时，统一显式写成普通赋值语句：

```flurry
fn accumulate_wrapped(items: Slice<u32>) -> u32 {
    var hash: u32 = 0u32;
    for item in items {
        -- 显式使用回绕加法与循环左移，语义一目了然
        hash = (hash <<< 5u32) +% item;
    }
    hash
}
```

3. **后缀字符集（13 个字符）设计参考**：

| 后缀字符 | 官方 / 惯用约定 | 典型算符示例 |
|----------|-----------------|--------------|
| `%` | 模 `2^W` 回绕算术 | `+%`、`-%`、`*%`、`/%` |
| `\|` | 边界夹紧饱和算术 | `+\|`、`-\|`、`*\|`、`/\|` |
| `.` | 逐元素广播算术（张量 / 数组 / SIMD） | `+.`、`-.`、`*.`、`/.`、`%.` |
| `+` | 序列、字符串与位向量拼接 | `++` |
| `<` / `>` | 标准移位与循环移位（配 `<` / `>` 首字符） | `<<`、`>>`、`<<<`、`>>>` |
| `-`、`*`、`/`、`^`、`&`、`!`、`#` | 留给领域库与用户类型自定义后缀 | `*^`（外积/点积）、`+#`、`+!` 等 |

在自定义领域后缀时，建议遵循两点工程约定：后缀保持在 1 到 2 个字符以兼顾可读性，并在 trait 文档中清晰说明其与标准算术的代数性质差异（例如是否满足结合律或交换律）。

### 完整内置算符协议家族声明参考

除正文中展示的 `Add`、`Lt` 与 `Gt` 外，其余四个基础算术协议在 `builtin.protocols.ops`（以及对应的 `meta.ops`）中采用完全一致的参数化签名：

```flurry
-- builtin.protocols.ops（运行时完整算术协议族）
pub trait Sub where .Rhs: Type = Self, .postfix: str = "" {
    assoc Output: Type;
    fn sub(self, rhs: Rhs) -> Output;
}

pub trait Mul where .Rhs: Type = Self, .postfix: str = "" {
    assoc Output: Type;
    fn mul(self, rhs: Rhs) -> Output;
}

pub trait Div where .Rhs: Type = Self, .postfix: str = "" {
    assoc Output: Type;
    fn div(self, rhs: Rhs) -> Output;
}

pub trait Rem where .Rhs: Type = Self, .postfix: str = "" {
    assoc Output: Type;
    fn rem(self, rhs: Rhs) -> Output;
}
```

编译期对应协议 `ComptimeSub`、`ComptimeMul`、`ComptimeDiv`、`ComptimeRem` 均声明为 `pure comptime trait`，其方法均为 `pure comptime fn` 并使用值引用 `self`（绝不使用 `*self` 指针）。

---

## 与 Rust / Zig / C / C++ 的设计对照

| 对照语言 | 对应机制与技术差异 |
|----------|--------------------|
| Rust | 算术变体通常通过 `wrapping_add`、`saturating_add`、`rotate_left` 等方法或 `Wrapping<T>` / `Saturating<T>` 包装类型表达，不设参数化的算符后缀协议；移位 `<<` / `>>` 归属独立的 `Shl` / `Shr` trait。[Rust operators](https://doc.rust-lang.org/reference/expressions/operator-expr.html) |
| Zig | 内建 `+%`、`-%`、`*%`（回绕）与 `+\|`、`-\|`、`*\|`（饱和）等固定词法算符用于内置数值类型，不提供用户类型重载或参数化后缀 trait 体系。[Zig operators](https://ziglang.org/documentation/master/#Operators) |
| C / C++ | C++ 允许重载固定集合的内置算符，但不能定义新的算符后缀组合，也没有内置饱和算术或循环移位算符；C 不支持运算符重载。[C++ operator overloading](https://eel.is/c++draft/over.oper) |

---

## 运行时实现设计引导

1. **内置快路与契约一致性**：内置定宽整数与 `BitVec` 的回绕、饱和、移位、旋转和位拼接在提供完整 trait `impl` 的同时，后端可保留直接降码到目标 LLVM 指令或 intrinsic（如 `add`、`uadd.sat`、`sadd.sat`、`shl`、`lshr`、`ashr`、`fshl`、`fshr`）的快路；快路必须与对应的 `builtin` 实现保持完全一致的溢出、零除、边界夹紧与移位越界语义。
2. **零后缀运行期开销**：`.postfix` 属于纯编译期字符串参数，在单态化与运行时代码生成阶段完全擦除，不产生任何运行时字符串存储、比较或动态分发开销。
3. **移位越界安全**：标准 `<<` 与 `>>` 在移位量 `n >= bit_width` 时必须执行确定的越界检查并触发 panic，绝不能直接落入 LLVM 的未定义值（poison）；当静态分析或常量传播已证明 `n < bit_width` 时，允许消除运行时检查。

---

## 编译器实现引导

1. **词法层（`lex`）**：
   - 7 类 separated op token 统一携带后缀载荷（`0..=4` 字节的 ASCII 后缀切片或等价紧凑内联存储），取代原先孤立的 `PlusPercent`、`MinusPercent`、`StarPercent`、`SlashPercent`、`PlusPlus` token，并彻底移除 `PlusPercentEq`、`MinusPercentEq`、`StarPercentEq`、`SlashPercentEq`。
   - 当扫描到以 `< > + - * / %` 开头且前导紧邻空白的符号串时：首先优先判定 `--`（行注释）与精确的 `->`（`Arrow`）；随后贪婪读取至多 4 个属于 `<>-+/*%^&!#.|` 的后缀字符；若紧接其后为空白边界，则产出对应带后缀数据的 separated op；否则回退按常规非分离 token 切分。
2. **语法层（`parse`）**：
   - Pratt 优先级解析表按首字符与后缀是否为空查表：空后缀 `<` / `>` 为 `40`，非空后缀 `<` / `>` 为 `55`，`+` / `-`（不论后缀）为 `60`，`*` / `/` / `%`（不论后缀）为 `70`。
   - 模式解析中的 `ConcatPattern` 精确匹配后缀为 `"+"` 的 `SeparatedPlus`。
   - 解析 CMTT 上下文模式类型 `< S -| ... >` 时，将在 `< ... >` 语法边界内出现的 `SeparatedMinus("|")` 与 `SeparatedMinus("|>")` 识别为 `-|` 分隔符（后者的末尾 `>` 同时用于闭合 `< ... >`）。
3. **Elaboration 与类型检查**：
   - 所有带后缀二元算符统一降级为通用协议 trait 查询：从 `language-items.conf` 获取 `Add` / `Sub` / `Mul` / `Div` / `Rem` / `Lt` / `Gt`（以及编译期 `Comptime*` 对应协议）的声明身份，代入 `.postfix = <literal str>` 与操作数类型，走标准 trait 候选解析与替换流程；空后缀 `<` / `>` 继续路由至 `Ord` / `ComptimeOrd`。
   - 禁止在类型检查阶段为 `++`、`+%`、`+|`、`<<` 等内置后缀硬编码绕过 trait 身份的特判路径；内置数值类型的后端降码快路只能在确认命中标准内置 trait 实现后启用，从而保证直接调用与泛型约束调用下的语义完全一致。
