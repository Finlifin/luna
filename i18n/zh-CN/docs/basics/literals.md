# 字面量

**语言：** [English](../../../../docs/basics/literals.md) · 简体中文

## Intro

字面量（literal）是源代码中直接书写的固定常量值，也是构成各类表达式、编译期计算与模式匹配的基本构件。Flurry 的字面量涵盖六大类别：**整数、浮点数、字符、字符串、布尔值与符号（Symbol）**。

每种字面量在编译期都具有确定的原生类型（例如整数对应任意精度编译期类型 `Integer`，浮点对应精确编译期类型 `Float`，字符串对应 `str`，符号对应 `Symbol`）。这些类型如何归属于编译期宇宙（`U₁`）或运行时宇宙（`U₀`）、以及编译期值如何通过 **splice** 进入运行时，遵循语言的通用宇宙规则，详见 [基本数据类型](./primitives.md#宇宙代理与-splice)。当无后缀的整数或浮点字面量进入运行时且上下文无法推断具体定宽目标类型时，分别默认按 `i32` 与 `f64` 处理。

整数、浮点、字符与字符串字面量之后均允许紧跟一个标识符作为**字面量后缀**（如 `23u32`、`2.5f32`、`"msg"c`、`'\n'b`）。运行时按 `LiteralInto<suffix, Result>` 解析，编译期按 `ComptimeLiteralInto<suffix, Result>` 解析。结果类型由周围期望类型上下文与可用候选共同推断，详见 [语法协议：字面量转换](../traits/protocols.md#字面量转换)。

> 注：`null`、`()`、`_`、`undefined` 属于独立的构造表达式或通配标点，不归入字面量，详见 [单元、null 与其它构造表达式](./unit-null-undefined.md)。

---

## 语法

```text
literal -> integer | float | char | str | bool | symbol

integer -> decimal | binary | octal | hex
decimal -> digit (digit | _)*
binary  -> 0b (bindigit | _)*
octal   -> 0o (octdigit | _)*
hex     -> 0x (hexdigit | _)*

float -> digits . digits
       | digits . digits exp
exp   -> (e | E) (+ | -)? digits

char -> ' char_body '
str  -> " str_body "

bool -> true | false
symbol -> . id

literal_suffix -> (integer | float | char | str) id

raw_str -> @builtin.str.raw { raw_source }
    | @builtin.str.raw_aligned { raw_source }
```

字符与字符串的转义序列规则见下文「正式定义」。更细的全局词法与语法产生式见 [grammar/syntax](../../../../docs/grammar/syntax)。

---

## 正式定义

### 字面量类型总览

| 字面量形态 | 编译期原生类型 | 运行时常见落点（无后缀） |
|------------|----------------|--------------------------|
| 整数（十/二/八/十六进制） | `Integer`（仅编译期，任意精度） | 由上下文决定定宽整数；推导失败默认 `i32` |
| 浮点、科学计数法 | `Float`（仅编译期，精确浮点） | 由上下文决定 `f32` / `f64`；推导失败默认 `f64` |
| `"..."` | `str`（两宇宙同名 proxy） | 运行时 `str` |
| `'...'` | `char` | 运行时 `char`（Unicode 标量值） |
| `true` / `false` | `bool` | 运行时 `bool` |
| `.id` | `Symbol`（两宇宙同名 proxy；枚举上下文可解为变体） | 运行时 `Symbol` 或目标 `enum` 变体 |

各类型名称通过内置包与 prelude 提供；宇宙归属与 splice 通用规则见 [基本数据类型](./primitives.md)，自动导入与显式导入范围见 [内置包](../code-organization/builtin-packages.md)。

---

### 整数

整数字面量支持十进制、二进制、八进制与十六进制四种书写格式：

1. **十进制**：必须以数字 `0-9` 开头；数字之间可任意插入下划线 `_`（包括连续的 `__`）以提升大数可读性。需要注意 `_23` 在词法上切分为 `_`（或标识符 `_23`）而非以 `_` 开头的整数字面量（精确而言，词法上 `_23` 是标识符，而独立的 `_` 后接空白与数字是通配符与整数）。
2. **进制前缀**：二进制、八进制与十六进制前缀必须使用**小写** `0b`、`0o`、`0x`（不支持大写 `0B`、`0O`、`0X`）。
3. **十六进制字母大小写一致性**：十六进制字面量去掉下划线 `_` 后，其中的字母 `a-f` / `A-F` **必须全小写或全大写**，禁止在同一个十六进制字面量内混用大小写（例如 `0xFF_23` 与 `0xabcd` 合法，`0xAbCd` 被拒绝）。
4. **负号不属于字面量**：前缀 `-`（如 `-42`）是一元前缀运算符，而不是整数字面量本身的组成部分（注意其右侧紧贴数字，与两侧须留空白的二元减法 `a - b` 严格区分，见 [词法结构：运算符与空格敏感性](./lexical.md#运算符与空格敏感性)）。在模式位置，负号仅允许紧接数值字面量（见 [模式匹配](../control-flow/pattern-matching/index.md#基本模式)）。

```flurry
-- 合法整数写法
let dec = 1_000_000;
let bin = 0b1010_1010;
let oct = 0o755;
let hex_upper = 0xDEAD_BEEF;
let hex_lower = 0xdead_beef;
let neg = -42;

-- 非法整数写法（词法/语法拒绝）：
-- 0XFF        -- 前缀必须小写 0x
-- 0xDeadBeef  -- 十六进制字母不可混用大小写
```

---

### 浮点

浮点字面量要求小数点两侧同时具备数字，避免与成员投影（`1.foo`）或符号（`.5`）发生词法冲突：

1. **标准形式**：必须写作 `digits.digits`，其后可紧接科学计数法指数 `exp`（如 `3.14`、`1.0e-6`、`1_234.567_89`）。
2. **禁止省略小数点任一侧**：不允许写 `1.`、`.5` 或 `1e6`；科学计数法的指数前必须是完整的小数形式（例如须写为 `1.0e6`）。
3. **指数空白禁令**：指数标志 `e` 或 `E` 与其前后的数字（及可选 `+`/`-` 符号）之间**不能有任何空白字符**。

```flurry
-- 合法浮点写法
let pi = 3.14159;
let eps = 1.0e-6;
let large = 6.022E+23;
let single = 2.718f32;

-- 非法浮点写法（词法/语法拒绝）：
-- let bad1 = 1.;     -- 小数点后缺少数字
-- let bad2 = .5;     -- 小数点前缺少数字
-- let bad3 = 1e6;    -- 缺少小数部分，应写作 1.0e6
-- let bad4 = 1.0 e6; -- 指数前不可有空白
```

---

### 字面量后缀

字面量后缀为数值定宽、C 风格字符串、字节串、物理单位、正则或领域专用常量提供了统一且可扩展的语法入口：

1. **适用范围**：后缀可用于**整数、浮点、字符与字符串**四类字面量（不可用于 `true` / `false` 布尔字面量、`.id` 符号以及 `null` / `()` / `undefined`）。
2. **协议查询规则**：对于形如 `lit id` 的带后缀字面量，编译器以该字面量的原生类型 `S`（`Integer`、`Float`、`char` 或 `str`）为主体，将后缀标识符提升为符号 `.id`，运行时查询 `LiteralInto<.id, R> for S`，编译期查询独立绑定的 `ComptimeLiteralInto<.id, R> for S`。缺少对应协议实现时报错。成功时调用所选实现中的 `literal_into` 方法产出结果。
3. **目标类型推断与唯一性**：结果类型 `R` 由周围的目标期望上下文与所有可见候选实现共同推断：
   - 若上下文与候选联合确定唯一合法解，则选中该实现；
   - 若存在多个匹配候选且无法由上下文区分，编译器报告**歧义错误**；
   - 处于未决状态的候选**不能**被当作“不存在”而静默跳过。
4. **单层后缀限制**：一个字面量只能附加**一次**后缀。例如 `100u32px` 在词法上被切分为整数 `100` 与单个后缀标识符 `u32px`，不会被拆成 `u32` 和 `px` 两层嵌套后缀。
5. **自定义扩展与结果重载**：库与用户可为自定义后缀分别编写 `LiteralInto` 和 `ComptimeLiteralInto` 实现；同一个后缀名针对不同目标结果类型 `R` 构成不同的完整 trait 实例，彼此不冲突，按调用点上下文选择。

```flurry
-- 标准内置数值与字符串后缀
let count = 23u32;
let ratio = 2.718f32;
let c_path = "path"c;
let raw_bytes = "data"b;

-- 后缀与字面量之间不可有空白：23 u32 不是带后缀字面量
```

---

### 字符与字符串

- **字符字面量**：由单引号 `'...'` 包围，内容必须恰好表示**一个 Unicode 标量值**（空字符 `''` 或包含多个标量值的 `'ab'` 均为错误），类型为 `char`。
- **字符串字面量**：由双引号 `"..."` 包围，编码为合法 UTF-8，类型为 `str`。

#### 转义序列（字符与字符串通用）

| 转义序列 | 含义 | Unicode 标量值 |
|----------|------|----------------|
| `\\` | 反斜杠 `\` | `U+005C` |
| `\'` | 单引号 `'` | `U+0027` |
| `\"` | 双引号 `"` | `U+0022` |
| `\n` | 换行（LF） | `U+000A` |
| `\r` | 回车（CR） | `U+000D` |
| `\t` | 水平制表符（TAB） | `U+0009` |
| `\0` | 空字符（NUL） | `U+0000` |
| `\$` | 字面美元符 `$`（抑制插值） | `U+0024` |
| `\x{H...H}` | 任意 Unicode 标量值（1 到 6 位十六进制数，须落入合法标量范围） | `U+H...H` |

**严格转义校验**：除上表列出的 9 种形式外，任何其他以 `\` 开头的未知转义序列（如 `\a`、`\q` 或超出 Unicode 标量范围的 `\x{110000}` / 代理码点 `\x{D800}`）一律作为**词法错误**拒绝。

#### 相邻字符串合并

中间仅由空白字符（空格、制表符、换行）分隔的多个相邻字符串字面量，在编译前端自动合并为单个连续的 `str` 字面量：

```flurry
const GREETING: str = "say you, "
                      "say me";
```

#### 编译期字符串插值

字符串字面量支持**仅限编译期（comptime）**的插值语法：

- 支持两种形式：`$name`（单个标识符）与 `${expr}`（任意编译期表达式）。
- 仅允许嵌入编译期可求值的值；运行时格式化应使用标准库格式化接口（如 `println("{}", x)` 或 `std.fmt`）。
- **只有 `$` 会触发插值**：字符串中单独出现的 `{` 或 `}` 就是普通字面字符，无需转义；需要字面量 `$` 时使用 `\$`。
- 语义上，包含插值的字符串字面量等价于一次 `std.fmt.comptime_format` 调用。

```flurry
const VERSION: str = "0.1.0";
const BANNER: str = "Flurry $VERSION";
const HELLO: str = "hello";
const WORLD: str = "world";
const PAIR: str = "${HELLO}, ${WORLD}";
const LITERAL_BRACES: str = "cost \$5 {raw}";
```

#### 原始字符串（构造宏）

对于包含大量反斜杠、引号或多行缩进文本的场景，Flurry 通过内置构造宏提供两种原始字符串形态（构造宏机制见 [构造宏](../macro/construction-macro.md)）：

1. **`@builtin.str.raw { ... }`**：花括号内部的所有字符均按原样保留，不解析转义序列，也不触发 `$` 插值。
2. **`@builtin.str.raw_aligned { ... }`**：在保留原始内容的基础上执行确定的多行去缩进规整：
   - 跳过紧跟开括号 `{` 后的首行空白行；
   - 计算所有非空行共有的最小前导水平空白缩进，并将其从每个非空行首剔除（使文本块整体左对齐，同时完整保留各行之间的相对缩进差）；
   - 当闭合 `}` 所在行仅包含水平缩进空白时，去掉该行缩进并**保留上一行末尾的换行符**。

```flurry
const RINGS = @builtin.str.raw {
    Three rings for the Elven-kings under the sky
}

const ALIGNED_RINGS = @builtin.str.raw_aligned {
    Three rings for the Elven-kings under the sky
      Seven for the Dwarf-lords in their halls of stone
};
```

在 `ALIGNED_RINGS` 中，第一行左对齐无前导空格，第二行保留相对于第一行的 2 个前导空格，且尾行换行得以保留。

---

### 布尔

布尔字面量仅有两个词法关键字：`true` 与 `false`，原生类型为 `bool`。

---

### 符号

符号（Symbol）写作 `.id`，其中 `id` 为合法标识符，其独立类型为 `Symbol`。

#### 核心性质与常见用途

1. **编译单元内同名同值**：在同一个编译单元中，拼写相同的符号字面量（如两处出现的 `.ready`）始终代表完全相同的 `Symbol` 值。
2. **跨阶段一等值**：`Symbol` 同时存在于编译期宇宙与运行时宇宙，可用于运行时/编译期函数传参、常量定义、模式匹配、normal-form 编译期值参数、属性键、对象键以及无载荷枚举变体或轻量状态标签。
3. **非字符串且无大小序**：`Symbol` 与 `str` 是完全不同的类型，二者之间**不存在隐式转换**；语言也不会因为引入 `Symbol` 而为其定义 `<` / `>` 大小次序（仅支持相等/不等比较 `==`、`!=` 与模式匹配）。需要取得对应的名称文本时，使用 `'tag_name` 视图：`.ok'tag_name` 返回 `"ok"`。
4. **值语义与可复制性**：`Symbol` 可以按值复制（具备 `Once` / `Clone` / `Copy` 实现）并经指针安全读取。
5. **开放域与穷尽性**：符号域是开放的——模式匹配中列出任意有限个符号字面量（如 `.ready`、`.waiting`）都无法覆盖全部可能的 `Symbol` 值，因此匹配 `Symbol` 时通常需要 `_` 兜底分支。

```flurry
fn is_ready(tag: Symbol) -> bool {
    tag match {
        .ready => true,
        _ => false,
    }
}

comptime fn selected() -> Symbol { .ready }

test {
    let tag = .ready;
    assumes is_ready(tag);
    assumes tag != .waiting;
}
```

#### 与枚举变体目标的上下文消歧

Flurry 中的无载荷枚举变体（以及带载荷枚举变体头）同样采用点号简写 `.name`。编译器按严格的上下文优先规则消歧 `.name`：

1. 若函数调用形参、运算符协议、类型标注或其他周围上下文能够提供一个目标 `enum` 类型，编译器**先取得该目标上下文**，再将 `.name` 解释为该 `enum` 的变体。
2. 若目标上下文在当前检查点尚未确定，编译器**延迟字面量默认类型回退**，等待约束求解收敛。
3. 当最终不存在 `enum` 目标上下文时，`.name` 默认落定为 `Symbol` 类型的值。

这一延迟消歧策略既完整保留了 `dispatch(.quit)` 等简洁的枚举简写习惯，又不会把本意为独立符号的值强行固化到某个具体 `enum` 上。同时，在编译期 normal-form 中，`Symbol` 作为普通值参数直接保留，**不展开函数头**，也不会额外引入关于函数头单射性的特设规则。

#### `'tag_name` 名称视图

`'tag_name` 视图用于获取 `Symbol`（或 `enum` 值）对应的只读 `str` 名称，而不会把操作数本身隐式转换成字符串：

```flurry
fn describe(tag: Symbol) -> str { tag'tag_name }
const ready_name: str = .ready'tag_name;
```

`'tag_name` 的关键契约包括：

- **单次求值**：操作数表达式严格按普通表达式求值次序仅求值一次；操作数内部包含的函数调用或提前退出（如 `?` / `!` / `return`）均正常执行。
- **跨阶段与生命周期独立**：可用于编译期/运行时两阶段调用、常量初始化、normal-form 的字符串参数以及分阶段参数计算；返回的 `str` 指向只读文本存储，**不依赖承载 `Symbol` 的局部绑定继续存活**。
- **扩展至 `enum`**：对 `enum` 值应用 `'tag_name` 同样受支持，返回声明中的变体名称（分组变体会包含完整组路径），且结果完全独立于底层整数或位向量编码表示，详见 [enum 表示](../type/user-defined-types/enums.md)。
- **后端表示**：LLVM host 后端原生支持 `Symbol` 的字面量、值传递、相等比较、成员字面量模式、指针读写以及 `'tag_name` 视图；其私有存储共享全局只读文本表，保持纯粹的值语义。

---

## 常见示例

```flurry
-- 整数与进制
42;
0b1010_1010;
0o777;
0xFF_23;
0xabcd;
1_000_000;
23u32;
-42;

-- 浮点与科学计数法
3.14159;
1.0e-6;
2.718f32;
1_234.567_89;

-- 字符与转义
'a';
'\n';
'\x{3A3}';

-- 字符串、转义、相邻拼接与后缀
"Hello, Flurry!";
"line\nnext\tstop";
"cost \$5";
"say you, " "say me";
"path"c;
"data"b;

-- 编译期插值
const VERSION: str = "0.1.0";
const BANNER: str = "Flurry $VERSION";
const HELLO: str = "hello";
const WORLD: str = "world";
const PAIR: str = "${HELLO}, ${WORLD}";

-- 原始字符串与自动去缩进原始字符串
const RINGS = @builtin.str.raw {
    Three rings for the Elven-kings under the sky
}

const ALIGNED_RINGS = @builtin.str.raw_aligned {
    Three rings for the Elven-kings under the sky
      Seven for the Dwarf-lords in their halls of stone
};

-- 布尔与符号
true;
false;

.ok;
.error;
```

### 进阶示例：自定义 `LiteralInto` 字面量后缀

借助 `LiteralInto<.suffix, Result>`，领域库可以为物理量、时间间隔或强类型包装提供零样板的后缀构造语法，并由期望类型上下文自动消歧：

```flurry
newtype Millis = pub u64;
newtype Seconds = pub u64;

impl LiteralInto<.ms, Millis> for Integer {
    fn literal_into(comptime value: Integer) -> Millis {
        value.as(u64).as(Millis)
    }
}

impl LiteralInto<.s, Seconds> for Integer {
    fn literal_into(comptime value: Integer) -> Seconds {
        value.as(u64).as(Seconds)
    }
}

fn configure_timeout() -> Tuple<Millis, Seconds> {
    let connect_timeout = 250ms;   -- 唯一候选：Millis
    let idle_timeout = 30s;        -- 唯一候选：Seconds
    (connect_timeout, idle_timeout)
}
```

当同一个后缀（例如 `.len`）针对多种不同目标结果类型 `R1`、`R2` 均存在实现时：

- 若调用处存在明确的期望类型（如 `let a: R1 = 10len;` 或函数形参类型为 `R2`），编译器自动选定唯一匹配实例；
- 若周围上下文完全无法区分 `R1` 与 `R2`，编译器报告**歧义错误**，不随意挑选其一；
- 若某条候选实现的约束尚未求解完成（未决候选），编译器将其保留在候选集中等待收敛，不视作“不存在”而提前提交另一条候选。

### 进阶示例：`@builtin.str.raw_aligned` 缩进规整步骤

为了明确展示 `@builtin.str.raw_aligned { ... }` 的空白处理边界，以下列源码为例（`·` 仅用于示意空格）：

```text
const TEXT = @builtin.str.raw_aligned {
····line_one
······indented_two
····line_three
};
```

展开步骤：

1. **跳过首行空白**：紧跟开括号 `{` 后的换行符被忽略，不计入首行内容；
2. **计算公共前导水平缩进**：三个非空行的前导空格数分别为 `4`、`6`、`4`，最小公共缩进为 `4` 个空格；
3. **逐行剔除公共缩进**：分别得到 `line_one`、`  indented_two`（保留相对 2 空格）与 `line_three`；
4. **处理闭合行**：闭合 `}` 所在行仅含缩进空白（本例为 0 个空格），去掉该行缩进并**保留 `line_three` 末尾的换行符 `\n`**；
5. **最终字符串值**：`"line_one\n  indented_two\nline_three\n"`。

### 进阶示例：`.id` 符号与 `enum` 变体的上下文消歧

下面的代码演示了延迟默认回退如何同时支持无前缀枚举变体与独立 `Symbol` 值：

```flurry
enum Command {
    start,
    quit,
}

fn dispatch(cmd: Command) -> bool {
    cmd match {
        .start => true,
        .quit => false,
    }
}

fn log_event(tag: Symbol) -> str {
    tag'tag_name
}

test {
    -- 形参期望 Command：.quit 解析为 Command.quit
    assumes not dispatch(.quit);

    -- 形参期望 Symbol：.quit 解析为独立符号值，'tag_name 为 "quit"
    assumes log_event(.quit) == "quit";

    -- 无外部枚举目标上下文：最终落定为 Symbol
    let standalone = .ready;
    assumes standalone'tag_name == "ready";
}
```

### 进阶示例：`'tag_name` 视图在 `enum` 与编译期参数中的应用

`'tag_name` 不仅适用于 `Symbol`，同样适用于普通枚举以及带分组路径的枚举变体；其结果反映源码声明名称，与底层整数或位向量编码无关，且操作数严格求值一次：

```flurry
enum HttpStatus {
    ok,
    not_found,
    server_error,
}

fn status_label(status: HttpStatus) -> str {
    -- 仅对 status 求值一次，返回只读名称字符串（不依赖局部 status 存活期）
    status'tag_name
}

comptime fn TagNameOf(comptime tag: Symbol) -> str {
    -- normal-form 中保留 Symbol 作为普通编译期值参数
    tag'tag_name
}

const OK_NAME: str = TagNameOf(.ok);
```

### 进阶示例：Unicode 标量转义与字符边界

`\x{H...H}` 接受 1 到 6 位十六进制数字，但最终数值必须落在合法的 **Unicode 标量值**区间内（`0x0`..`0xD7FF` 或 `0xE000`..`0x10FFFF`）：

```flurry
let ascii_a: char = '\x{41}';        -- 'A'
let sigma: char = '\x{3A3}';         -- 'Σ'
let emoji: char = '\x{1F680}';       -- '🚀'
let nul_byte: char = '\0';           -- U+0000

-- 词法错误：UTF-16 代理码点区间 U+D800..U+DFFF 不是合法 Unicode 标量值
-- let surrogate: char = '\x{D800}';

-- 词法错误：超出 Unicode 最大码点 U+10FFFF
-- let out_of_range: char = '\x{110000}';
```

### 常见字面量拒绝情形速查

| 写法 | 拒绝阶段 | 原因说明 |
|------|----------|----------|
| `0X10` / `0B101` / `0O77` | 词法 | 进制前缀必须为小写 `0x` / `0b` / `0o` |
| `0xAbCd` | 词法 | 十六进制去掉 `_` 后字母不可混用大小写 |
| `1.` / `.5` / `1e6` / `1.0 e6` | 词法 / 语法 | 浮点要求 `digits.digits` 且 `e`/`E` 两侧不可有空白 |
| `''` / `'ab'` | 词法 | 字符字面量必须恰好包含一个 Unicode 标量值 |
| `"\q"` / `"\x{D800}"` | 词法 | 未定义转义序列或非合法 Unicode 标量值（代理码点） |
| `100u32px` 期望叠加两层后缀 | 协议解析 | 词法切分为单个后缀标识符 `u32px`，不存在双层后缀 |
| `let s: str = .ok;` | 类型检查 | `Symbol` 与 `str` 无隐式转换，应写 `.ok'tag_name` |
| `.a < .b` | 类型检查 | `Symbol` 不定义大小偏序关系，仅支持 `==` / `!=` 与模式匹配 |
| `"val=$runtime_var"` | 阶段检查 | 字符串插值仅支持编译期值；运行时格式化应使用 `std.fmt` |

---

## 跨阶段（Comptime / Runtime）字面量行为对照表

| 字面量类别 | 编译期（`U₁`）类型与能力 | 进入运行时（`U₀`）的 Splice 行为 |
|------------|--------------------------|----------------------------------|
| 无后缀整数（如 `42`） | `Integer`（任意精度，无溢出） | 按目标定宽整数检验范围并物化；推导失败默认 `i32` |
| 无后缀浮点（如 `3.14`） | `Float`（精确编译期表示） | 按目标 `f32` / `f64` 舍入物化；推导失败默认 `f64` |
| 带后缀字面量（如 `42u64`、`"p"c`） | 调用 `LiteralInto<.id, R>` | 纯常量结果直接物化；带运行时构造的转换保留对应调用 |
| 字符串（如 `"hi"`） | 编译期 `str`（支持 `$` 插值与 `++`） | 同名 proxy：只读静态 UTF-8 字符串切片 `str` |
| 字符（如 `'a'`） | 编译期 `char` | 32 位 Unicode 标量值 `char` |
| 布尔（`true` / `false`） | 编译期 `bool` | 运行时 `bool` |
| 符号（`.ready`） | 编译期 `Symbol`（可入 normal-form） | 同名 proxy：编译单元唯一标号 + 只读名称表 |

---

## 与 Rust / Zig / C / C++ 的设计对照

| 语言 | 对应机制与技术差异 |
|------|--------------------|
| Rust | 数值后缀用于指定内建数值类型；普通字符与字符串字面量不支持自定义转换后缀。Flurry 统一通过 `LiteralInto<.id, R>` 解析完整转换实例。[Rust literals](https://doc.rust-lang.org/reference/expressions/literal-expr.html) |
| Zig | 通过 `comptime_int` / `comptime_float` 与显式类型转换控制字面量目标类型，不设基于 trait 的字面量后缀协议。[Zig](https://ziglang.org/documentation/master/) |
| C | 内建整/浮点后缀（如 `u`、`ll`、`f`）选择固定数值类型；自定义构造依赖函数或预处理器宏，无 trait 后缀查询。[C11 §6.4.4](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf) |
| C++ | 用户定义字面量（UDL）通过 `operator""_suffix` 重载解析；Flurry 的转换则由源字面量类型、后缀符号与期望结果类型 `R` 三者通过 `LiteralInto` 共同决定。[C++ literal operators](https://eel.is/c++draft/over.literal) |

---

## 运行时实现设计引导

1. **阶段跨越与调用保持**：所有字面量先在编译期产生编译期值；进入运行时上下文时按其原生类型适用的 [Splice 规则](../comptime/quoting-and-splicing.md)物化。带后缀的字面量则遵循选定 `LiteralInto.literal_into` 方法的正常调用契约（编译期纯实现可常量折叠，运行时构造则保留真实调用）。
2. **常量与运行时构造区分**：可直接表示为静态常量的转换结果按目标类型布局物化进只读数据段或立即数；需要运行时分配或副作用构造的结果必须保留对应转换实例调用，不能一律错误视作静态只读常量。
3. **符号运行时表示**：保证同一编译单元内同名 `Symbol` 具有唯一稳定标号，相等比较可直接编译为标号相等；`'tag_name` 映射到共享只读字符串表。
4. **零后缀运行期开销**：字面量后缀完全在编译期解析并消除，运行时不存在任何后缀字符串解析开销。

---

## 编译器实现引导

1. **词法层**：按本章正式规则切分整数字面量（校验 `0b`/`0o`/`0x` 小写前缀、下划线分隔及十六进制大小写一致）、浮点字面量（校验 `digits.digits` 与无空白 `exp`）、字符与字符串（校验全部合法转义序列及 `$` 插值分段）、布尔关键字以及符号的 `.` + `id`。
2. **语法与协议层**：`literal_suffix` 节点同时保留原始字面量与后缀标识符身份，在 elaboration 中为 `LiteralInto<.id, ?R>` 创建结果类型推断变量；多个候选在隔离事务中试探，仅当唯一确定后生成对应的 `literal_into` 调用。相邻字符串字面量在前端合并；含插值字符串改写为 `std.fmt.comptime_format`；`@builtin.str.raw` 与 `@builtin.str.raw_aligned` 走构造宏扩展路径。
3. **类型检查与 splice**：为字面量赋予原生编译期类型；对 `.id` 实施上下文延迟消歧以优先兼容 `enum` 目标；进入运行时按通用 splice 规则落定目标类型（无后缀整数/浮点推导失败时分别回退至 `i32` / `f64`）。
4. **核心不变式**：字面量后缀不可叠加两次；同一编译单元内同名 `Symbol` 始终同一值；未知转义一律报错。

---

## 附录：产生式汇总

```text
literal -> integer | float | char | str | bool | symbol

integer -> decimal | binary | octal | hex
decimal -> digit (digit | _)*
binary  -> 0b (bindigit | _)*
octal   -> 0o (octdigit | _)*
hex     -> 0x (hexdigit | _)*

float -> digits . digits (exp)?
exp   -> (e | E) (+ | -)? digits

bool -> true | false
symbol -> . id

literal_suffix -> (integer | float | char | str) id

escape -> \\ | \' | \" | \n | \r | \t | \0 | \$ | \x{ hexdigit+ }

raw_str -> @builtin.str.raw { raw_source }
    | @builtin.str.raw_aligned { raw_source }
```
