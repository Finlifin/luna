# 运算符与后缀协议

## Intro

系统级代码与数值计算往往同时需要多种算术与位级变体：普通算术、回绕算术、饱和算术、广播算术、拼接以及移位与旋转。为每种变体不断引入孤立的词法 token 与互不相通的协议 trait，会让语法膨胀、扩展困难。

Flurry 利用已有的**空白分隔中缀算符（separated op）**词法机制，为 `<`、`>`、`+`、`-`、`*`、`/`、`%` 这 7 个基础二元算符引入**算符后缀（operator postfix）**设计：后缀作为编译期字符串参数 `.postfix: str` 传入统一的运算符协议 trait。这样既能将拼接（`++`）、回绕算术（`+%` 等）、饱和算术（`+|` 等）、广播算术（`+.` 等）与位移/循环移位（`<<`、`<<<`、`>>`、`>>>`）收敛到同一套机制中，也为库与用户保留了受控、无词法歧义的后缀扩展能力。

## 语法

```text
separated_op_head -> < | > | + | - | * | / | %
separated_op_postfix_char -> < | > | - | + | / | * | % | ^ | & | ! | # | . | |
separated_op -> <ws> separated_op_head separated_op_postfix_char{0,4} <ws>
```

其中 `<ws>` 表示前后必须存在空白字符（空格、制表、换行等；词法上不消费空白，仅检查邻接边界）。后缀长度为 `0` 到 `4` 个字符，因此完整 separated op 的字符总长度为 `1` 到 `5`。

中缀与复合赋值产生式见[全局语法](../grammar/syntax)：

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

## 正式定义

### 词法规则与例外

1. **空白边界**：仅当首字符之前与末后缀字符之后均紧邻空白字符时，词法器才将该字符序列识别为带后缀载荷的 separated op（对应 7 类 token，各自携带 `0..=4` 字符的后缀字符串）。只要至少一侧紧贴非空白字符，就不作为 separated op，按原有紧贴 token 规则切分。
   - 例如 `Vec<Vec<i32>>` 中 `>>` 左侧紧贴 `i32`，不会误识别为右移算符；
   - `-23` 中 `-` 右侧紧贴 `23`，仍为一元负号；
   - `a + -b` 中 `+` 两侧为空白、`-` 右侧紧贴 `b`，切分为 `SeparatedPlus("")` 与一元 `Minus`；
   - `a +- b` 中 `+-` 两侧均为空白，切分为 `SeparatedPlus("-")`；
   - `*%{ ... }` 中 `%` 后紧贴 `{` 而非空白，不构成 separated op。
2. **后缀字符集与长度上限**：后缀字符只能选自以下 13 个字符：`<>-+/*%^&!#.|`。后缀最多 4 个字符（完整算符最多 5 个字符）。超过 4 个后缀字符或包含集合外字符的连续符号序列不会作为合法 separated op 接纳。注意 `=` 不在后缀字符集中，因此 `<=`、`>=`、`+=`、`-=`、`*=`、`/=`、`%=` 与 separated op 完全正交。
3. **保留词法优先项**：以下两类符号始终优先于 separated op，不解释为 `-` 的后缀算符：
   - `--`（及以 `--` 开头的序列）：始终作为行注释起始；
   - `->`：始终作为箭头 token（`Arrow`，用于函数返回类型、lambda 返回类型与函数类型表达式）。
4. **CMTT 上下文模式类型的 `-|`**：由于 `|` 位于后缀字符集中，`< S -| x: T >` 中的 `-|`（以及紧接空白的 `< S -|> `）在词法层可能落入 `SeparatedMinus("|")` 或 `SeparatedMinus("|>")`。解析器在上下文模式类型 `< ... >` 语法边界内按 CMTT 分隔符解释 `-|`；在普通表达式中 `a -| b` 为饱和减法，二者由外层语法位置确定区分。
5. **模式中的 `++`**：拼接模式 `p ++ q` 中的 `++` 同步采用 separated op（`SeparatedPlus("+")`），书写时两侧必须留有空白。
6. **移除回绕复合赋值**：语言不再提供 `+%=`、`-%=`、`*%=`、`/%=` 系列算符；需要回绕/饱和更新时显式写成 `x = x +% y` 或 `x = x +| y`。普通复合赋值 `+=`、`-=`、`*=`、`/=`、`%=` 保持不变，不引入后缀机制。

### 运算符优先级与结合性

带后缀的 separated op 按首字符确定默认优先级；为避免移位与比较结合错乱，**非空后缀的 `<...` 与 `>...`** 拥有独立的优先级层级 `55`（高于比较 `40`、低于加减 `60`）。所有中缀算术、移位与后缀算符均为**左结合**。

| 优先级 | 类别 | 运算符 | 结合性 |
|---|---|---|---|
| 10 | 逻辑蕴含 | `==>` | 左 |
| 20 | 逻辑/逐位或 | `or` | 左 |
| 30 | 逻辑/逐位与 | `and` | 左 |
| 35 | 管道 | `\|>` | 左 |
| 40 | 比较与类型关系 | `==`、`!=`、`<`（空后缀）、`>`（空后缀）、`<=`、`>=`、`:`、`:-`、`matches` | 左 |
| 50 | 函数箭头 | `->` | 右/按箭头规则 |
| 55 | 非空后缀尖括号算符 | `<<`、`<<<`、`>>`、`>>>` 及其他 `<...`、`>...`（非空后缀） | 左 |
| 60 | 加减族（含后缀） | `+`、`-`、`++`、`+%`、`-%`、`+\|`、`-\|`、`+.`、`-.` 及其他 `+...`、`-...` | 左 |
| 70 | 乘除模族（含后缀） | `*`、`/`、`%`、`*%`、`/%`、`*\|`、`/\|`、`*.`、`/.`、`%.` 及其他 `*...`、`/...`、`%...` | 左 |
| 80 | 并集类型 | `\|` | 左 |
| 90 | 前缀 | `-expr`、`not expr` 等 | 前缀 |
| 100 | 调用与后缀控制 | `()`、`[]`、`{}`、`<>`、`#`、`!`、`?`、`match`、`do` | 后缀 |
| 110 | 投影与视图 | `.`、`'` | 后缀 |

说明：
- 由于非空后缀 `<...` / `>...` 位于 `55`，`a == b << 1` 解析为 `a == (b << 1)`，`a + 1 << 2` 解析为 `(a + 1) << 2`。
- `++` 作为首字符为 `+` 的后缀算符，统一归入加减族优先级 `60`（不再单独占据 `70`）。

### 协议 Trait 映射

7 个 separated op 按首字符与后缀是否为空映射到 `builtin.protocols.ops`（runtime）与 `meta.ops`（comptime）中的协议 trait：

| 首字符 | 后缀 | Runtime 协议 | Comptime 协议 | 方法名 |
|---|---|---|---|---|
| `+` | 任意（默认 `""`） | `builtin.Add<.Rhs = R, .postfix = P>` | `meta.ComptimeAdd<.Rhs = R, .postfix = P>` | `add` |
| `-` | 任意（默认 `""`） | `builtin.Sub<.Rhs = R, .postfix = P>` | `meta.ComptimeSub<.Rhs = R, .postfix = P>` | `sub` |
| `*` | 任意（默认 `""`） | `builtin.Mul<.Rhs = R, .postfix = P>` | `meta.ComptimeMul<.Rhs = R, .postfix = P>` | `mul` |
| `/` | 任意（默认 `""`） | `builtin.Div<.Rhs = R, .postfix = P>` | `meta.ComptimeDiv<.Rhs = R, .postfix = P>` | `div` |
| `%` | 任意（默认 `""`） | `builtin.Rem<.Rhs = R, .postfix = P>` | `meta.ComptimeRem<.Rhs = R, .postfix = P>` | `rem` |
| `<` | 空（`""`） | `builtin.Ord` | `meta.ComptimeOrd` | `lt` |
| `>` | 空（`""`） | `builtin.Ord` | `meta.ComptimeOrd` | `gt` |
| `<` | 非空 `P` | `builtin.Lt<.Rhs = R, .postfix = P>` | `meta.ComptimeLt<.Rhs = R, .postfix = P>` | `lt` |
| `>` | 非空 `P` | `builtin.Gt<.Rhs = R, .postfix = P>` | `meta.ComptimeGt<.Rhs = R, .postfix = P>` | `gt` |

核心声明形态：

```flurry
-- builtin.protocols.ops
pub trait Add where .Rhs: Type = Self, .postfix: str = "" {
    assoc Output: Type;

    fn add(self, rhs: Rhs) -> Output;
}
-- Sub、Mul、Div、Rem 同形

pub trait Lt where .Rhs: Type = Self, .postfix: str {
    assoc Output: Type;

    fn lt(self, rhs: Rhs) -> Output;
}

pub trait Gt where .Rhs: Type = Self, .postfix: str {
    assoc Output: Type;

    fn gt(self, rhs: Rhs) -> Output;
}
```

对应的 `meta.ops` 编译期协议使用 `pure comptime trait`（详见[Trait 的 comptime/runtime 两相](../comptime/the-comptime-phases-of-traits.md)）：

```flurry
-- meta.ops
pub pure comptime trait ComptimeAdd where .Rhs: Type = Self, .postfix: str = "" {
    assoc Output: Type;

    pure comptime fn add(self, rhs: Rhs) -> Output;
}
-- ComptimeSub、ComptimeMul、ComptimeDiv、ComptimeRem 同形

pub pure comptime trait ComptimeLt where .Rhs: Type = Self, .postfix: str {
    assoc Output: Type;

    pure comptime fn lt(self, rhs: Rhs) -> Output;
}

pub pure comptime trait ComptimeGt where .Rhs: Type = Self, .postfix: str {
    assoc Output: Type;

    pure comptime fn gt(self, rhs: Rhs) -> Output;
}
```

协议演进与边界：
1. **统一 `Concat`**：原有的独立 `builtin.Concat` 与 `meta.ComptimeConcat` trait 予以移除，全部迁移为 `Add<..., .postfix = "+">` 与 `ComptimeAdd<..., .postfix = "+">`。模式匹配协议 `ConcatPatternView` / `StableConcatPatternView` 职责不同，继续保留。
2. **`Ord` 与 `Lt` / `Gt` 分工**：空后缀 `<`、`>`（以及 `<=`、`>=`）继续由 `Ord` / `ComptimeOrd` 提供，保持 `*self` 借用比较与 `bool` 返回契约；`Lt` / `Gt`（及 `ComptimeLt` / `ComptimeGt`）专用于非空后缀，`.postfix: str` 不设空串默认值，且不接管空后缀 `<`、`>`。
3. **两相与泛型约束**：`.postfix` 是普通的编译期 `str` 参数，参与完整的 trait 实例身份与 coherence 检查。不同 `.postfix` 值构成不同 trait 实例，因此同一类型可同时实现 `Add`（默认 `""`）、`Add<.postfix = "%">`、`Add<.postfix = "|">`、`Add<.postfix = "+">` 等而不冲突。
4. **求值顺序与契约**：左右操作数按源码从左到右各求值一次，随后进入选定实现的对应方法；方法的纯度、错误行、效应行、阶段与资源移动契约均照常生效。

### 标准算符后缀约定与内置实现

内置包与标准库为以下常用后缀建立统一语义约定：

| 后缀 | 含义 | 代表算符 | 对应协议实例 |
|---|---|---|---|
| `""` | 标准算术 / 顺序比较 | `+` `-` `*` `/` `%` `<` `>` | `Add`/`Sub`/`Mul`/`Div`/`Rem`（默认 `.postfix = ""`）；`Ord` |
| `%` | 回绕算术（wrapping arith） | `+%` `-%` `*%` `/%` | `Add`/`Sub`/`Mul`/`Div` 配合 `.postfix = "%"` |
| `\|` | 饱和算术（saturating arith） | `+\|` `-\|` `*\|` `/\|` | `Add`/`Sub`/`Mul`/`Div` 配合 `.postfix = "\|"` |
| `.` | 广播算术（broadcast arith） | `+.` `-.` `*.` `/.` `%.`（及 `<.` `>.`） | 对应基础协议配合 `.postfix = "."` |
| `+` | 拼接（concat） | `++` | `Add<.postfix = "+">` / `ComptimeAdd<.postfix = "+">` |
| `<` | 标准左移 | `<<` | `Lt<.Rhs = u32, .postfix = "<">` |
| `>` | 标准右移 | `>>` | `Gt<.Rhs = u32, .postfix = ">">` |
| `<<` | 循环左移（rotate left） | `<<<` | `Lt<.Rhs = u32, .postfix = "<<">` |
| `>>` | 循环右移（rotate right） | `>>>` | `Gt<.Rhs = u32, .postfix = ">>">` |

各内置类别的语义契约：

1. **回绕算术（`%`）**：
   - 为全部内置定宽整数（`i8`..`i128`、`u8`..`u128`、`isize`、`usize`）实现 `Add`/`Sub`/`Mul`/`Div` 的 `.postfix = "%"`。
   - `+%`、`-%`、`*%` 执行二进制补码/无符号模 2^W 回绕，不因溢出中止。
   - `/%` 对除数为 0 仍按零除错误处理；有符号整数的 `MIN /% -1` 回绕为 `MIN` 而非溢出中止。
2. **饱和算术（`|`）**：
   - 为全部内置定宽整数实现 `Add`/`Sub`/`Mul`/`Div` 的 `.postfix = "|"`。
   - `+|`、`-|`、`*|` 溢出时夹紧至目标类型的 `MAX` 或 `MIN`。
   - `/|` 对除数为 0 仍按零除错误处理；有符号整数的 `MIN /| -1` 饱和为 `MAX`。
3. **广播算术（`.`）**：
   - `.` 作为多维张量、数组、SIMD 等容器与标量或兼容形状间广播运算的统一后缀约定（例如 `matrix +. vec`、`xs *. 2.0`）。
   - 由具体数据结构按自身形状与维度相容性契约实现对应 `.postfix = "."` 的 trait（不要求标量自身实现无意义的广播变体）。
4. **拼接（`++`）**：
   - 统一经由 `Add<.postfix = "+">` 与 `ComptimeAdd<.postfix = "+">` 表达：
     - `BitVec<W1> ++ BitVec<W2> -> BitVec<W1 + W2>`（高位在左、低位在右）；
     - `String ++ str` 等标准库文本/容器拼接；
     - 编译期 `str ++ str -> str` 与 `List<T> ++ List<T> -> List<T>`（经 `ComptimeAdd<.postfix = "+">`）。
5. **移位与循环移位（`<<`、`>>`、`<<<`、`>>>`）**：
   - 为全部内置定宽整数及 `BitVec<W>` 实现对应的 `Lt` / `Gt`（`Rhs = u32`，`Output = Self`）：
     - `x << n`（`Lt<.Rhs = u32, .postfix = "<">`）：标准左移，低位补 0；当 `n >= bit_width(Self)` 时触发运行时检查失败（panic；comptime 报编译错）。
     - `x >> n`（`Gt<.Rhs = u32, .postfix = ">">`）：标准右移，有符号整数执行算术右移（符号位扩展），无符号整数与 `BitVec<W>` 执行逻辑右移（高位补 0）；当 `n >= bit_width(Self)` 时触发检查失败。
     - `x <<< n`（`Lt<.Rhs = u32, .postfix = "<<">`）：循环左移（等价于 `rotate_left(n)`），移位量按位宽取模，不因 `n >= bit_width(Self)` 失败。
     - `x >>> n`（`Gt<.Rhs = u32, .postfix = ">>">`）：循环右移（等价于 `rotate_right(n)`），移位量按位宽取模，不因 `n >= bit_width(Self)` 失败。
   - 如需移位量按位宽取模的非循环移位（wrapping shift），继续使用显式方法 `wrapping_shl` / `wrapping_shr` 或 `math` 函数。
6. **用户自定义后缀**：
   - 用户与第三方库可为自定义类型实现任意合法后缀（如 `+.`、`*^`、`+#`、`<>` 等），只要后缀由 `<>-+/*%^&!#.|` 组成、长度在 `1..=4` 内、且整个算符不是 `--` 或 `->`。
   - 孤儿规则与 coherence 与普通 trait 实现完全一致。

## 常见示例

### 回绕、饱和与移位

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

内置定宽整数提供对应的 trait `impl`，因此 `generic_sat_add(200u8, 100u8)` 可直接通过泛型约束检查并返回 `255u8`。

### 拼接与自定义后缀（如广播算术）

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

### 优先级清晰区分移位与比较

```flurry
fn bit_mask_matches(flags: u32, bit: u32) -> bool {
    -- 非空后缀 < / > 优先级为 55，高于 == (40)、低于 + (60)
    -- 等价于 flags == (1u32 << (bit + 1u32))
    flags == 1u32 << bit + 1u32
}
```

## 与 Rust / Zig / C / C++ 的关键差异

| 对照语言 | 对应机制与差异 |
|---|---|
| Rust | 算术变体通过 `wrapping_add`、`saturating_add`、`rotate_left` 等方法或 `Wrapping<T>`/`Saturating<T>` 包装类型表达，没有通用算符后缀协议；移位 `<<`/`>>` 为独立 trait `Shl`/`Shr`。[Rust operators](https://doc.rust-lang.org/reference/expressions/operator-expr.html) |
| Zig | 内建 `+%`、`-%`、`*%`（回绕）与 `+|`、`-|`、`*|`（饱和）等固定词法算符，不可由用户类型重载，也没有参数化的后缀 trait 体系。[Zig operators](https://ziglang.org/documentation/master/#Operators) |
| C / C++ | C++ 允许重载固定集合的内置算符，但不能扩展新后缀组合，且没有内置饱和算术或循环移位算符；C 不支持运算符重载。[C++ operator overloading](https://eel.is/c++draft/over.oper) |

## 运行时实现设计引导

1. 内置定宽整数与 `BitVec` 的回绕、饱和、移位、旋转和位拼接在提供完整 trait `impl` 的同时，编译器可保留直接降码到目标 LLVM 指令或 intrinsic（如 `add`/`uadd.sat`/`sadd.sat`/`shl`/`lshr`/`ashr`/`fshl`/`fshr`）的快路；快路必须与对应 `builtin` 实现具有完全一致的溢出、零除与移位越界语义。
2. `.postfix` 属于纯编译期参数，在运行时代码生成中完全擦除，不产生任何运行时字符串比较或分发开销。
3. 标准 `<<` / `>>` 在移位量 `n >= bit_width` 时必须执行确定的越界检查并触发 panic，不能直接落到 LLVM 未定义行为（poison）；当静态证明 `n < bit_width` 时可消除检查。

## 编译器实现引导

1. **词法层（`lex`）**：
   - 7 个 separated op token 改为携带后缀数据（`0..=4` 字节的 ASCII 后缀切片或等价紧凑表示），统一替换原先独立的 `PlusPercent`、`MinusPercent`、`StarPercent`、`SlashPercent`、`PlusPlus` token，并移除 `PlusPercentEq`、`MinusPercentEq`、`StarPercentEq`、`SlashPercentEq`。
   - 扫描以 `< > + - * / %` 开头且前导为空白的符号串时：先检查 `--`（行注释）与精确 `->`（`Arrow`）；再连续读取至多 4 个属于 `<>-+/*%^&!#.|` 的后缀字符；若紧随其后为空白（或按词法空白定义满足分离边界），产出对应带后缀数据的 separated op；否则回退按非分离 token 规则处理。
2. **语法层（`parse`）**：
   - Pratt 优先级表按首字符与后缀是否为空查表：空后缀 `<`/`>` 为 `40`，非空后缀 `<`/`>` 为 `55`，`+`/`-`（无论后缀）为 `60`，`*`/`/`/`%`（无论后缀）为 `70`。
   - 模式解析中 `ConcatPattern` 匹配后缀为 `"+"` 的 `SeparatedPlus`。
   - CMTT 上下文模式类型 `< S -| ... >` 识别时，将边界内的 `SeparatedMinus("|")` 与 `SeparatedMinus("|>")` 视为 `-|` 分隔符（后者的 `>` 闭合 `< ... >`）。
3. **Elaboration 与类型检查**：
   - 将带后缀的二元算符统一降为通用协议查询：从 `language-items.conf` 取得 `Add`/`Sub`/`Mul`/`Div`/`Rem`/`Lt`/`Gt`（及 comptime 对应协议）的声明身份，代入 `.postfix = <literal str>` 与操作数类型进行普通 trait 解析与替换；空后缀 `<`/`>` 继续走 `Ord`/`ComptimeOrd`。
   - 不得为 `++`、`+%`、`+|`、`<<` 等在类型检查中硬编码绕过 trait 身份的特判路径；内置数值类型的降码快路仅在确认匹配标准内置实现后生效，并保持与泛型约束下一致的语义。
