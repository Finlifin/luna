# 惯用代码风格（Idiomatic Flurry）

**语言：** [English](../../../../docs/style/idiomatic-code.md) · 简体中文

本文档汇总编写清晰、紧凑、符合 Flurry 原生语言特性的代码惯用法。基础词法单元、后缀表达式结合律、空白规则与完整命名规范详见 [语法风格](../grammar/index.md)。

---

## 1. 错误处理：优先 `! { ... }` 与可复用 `.use(handler)`

Flurry 的错误行 `!E T` 与 `![E1, E2] T` 是一等类型构造，不需要用冗余的通用 `match` 样板去手工拆解正常值与错误分支。

### 1.1 单点错误转换：优先错误消除后缀 `! { ... }`

当调用点仅需在错误分支执行错误转换、日志记录或提前返回，而正常路径直接提取成功值时，优先使用错误消除后缀 `! { ... }`，不要手写重复的 `match { v! => v, error e => ... }`：

```flurry
-- 推荐：成功路径零样板，错误分支集中收口
var scanner = JsonScanner.from_bytes(bytes.ref)! {
    _ as e => return error e.to_deserialize_err(),
};

-- 避免：把简单错误映射写成长段 match
var scanner = JsonScanner.from_bytes(bytes.ref) match {
    sc! => sc,
    error e => return error e.to_deserialize_err(),
};
```

当只需要处理特定错误变体时，直接在消除块中按变体路径匹配（`error ConfigErr.NotFound => ...`），不要编写无效的类型标注模式（例如不要写 `error r: ConfigErr`）：

```flurry
enum ConfigErr {
    NotFound,
    InvalidSyntax,
}

fn load_or_default(path: str) -> !ConfigErr Config {
    let cfg = load_config(path)! {
        error ConfigErr.NotFound => Config.default(),
        _ as other => return error other,
    };
    cfg
}
```

在多错误行（`![IoErr, ParseErr] T`）场景下，同样可以只消去其中一种错误，将剩余错误继续向上传播：

```flurry
fn read_port_or_fallback(path: str) -> !IoErr u16 {
    let port = read_and_parse_port(path)! {
        error ParseErr.InvalidDigit => 8080u16,
        _ as io_err => return error io_err,
    };
    port
}
```

### 1.2 复用错误策略：零大小 `HandleError` 适配器 + `.use(handler)!`

当同一套错误映射、降级或包装逻辑在多个调用点反复出现时，在每个调用处复制粘贴 `! { _ as e => return error e.to_...(), }` 会造成明显噪声。惯用做法是将其抽象为实现 `HandleError` 的零大小结构体适配器，导出 `snake_case` 常量实例，再于调用链上通过 `.use(handler)!` 复用（范式源自 `packages/json_kit/src/errors.fl`）：

```flurry
pub struct JsonErrToDeserializeErrAdaptor {}

impl HandleError<JsonErr, !DeserializeErr T> for JsonErrToDeserializeErrAdaptor
where
    T,
{
    fn handle_error(*self, value: JsonErr) -> !DeserializeErr T {
        error value.to_deserialize_err()
    }
}

pub const json_err_to_deserialize_err: JsonErrToDeserializeErrAdaptor =
    JsonErrToDeserializeErrAdaptor {};

-- 使用处：一行链式适配并向上传播
fn parse_entry(bytes: Slice<u8>) -> !DeserializeErr Entry {
    var scanner = JsonScanner.from_bytes(bytes.ref).use(json_err_to_deserialize_err)!;
    scanner.read_entry().use(json_err_to_deserialize_err)!
}
```

### 1.3 错误处理形态选择矩阵

| 场景 | 推荐写法 | 原因 |
|---|---|---|
| 错误类型已在当前返回错误行中 | `expr!` | 直接零样板传播 |
| 单处局部错误映射或提供回退值 | `expr! { error E.Var => ..., _ as e => ... }` | 只编写错误分支，正常值自然透出 |
| 多处共享同一错误转换逻辑 | `expr.use(my_err_adaptor)!` | 零运行时开销（ZST 适配器），消除重复闭包/分支 |
| 同时需要对成功值解构并分多路处理 | `expr match { ok_pat! => ..., error E.Var => ... }` | 一次性完成成功模式解构与错误分派 |

---

## 2. 守卫返回与消除深层嵌套

深层嵌套的 `if` / `else` / `match` 金字塔会迅速推高缩进层级、割裂前置检查与主逻辑的对应关系。遵循以下四条原则压平控制流，使函数主路径保持清晰线性。

### 2.1 前置检查优先使用守卫返回 `return expr while cond;`

Flurry 原生提供后缀守卫返回语句 `return expr while cond;`。不要用仅含一条 `return` 的 `if` 块包裹简单条件守卫，也不要为了写 `if` 专门引入只使用一次的临时布尔变量：

```flurry
-- 推荐：单行守卫，语义直接
return error DeserializeErr.DepthLimitExceeded while 0usize >= max_depth;
return true while prev!;
return false while not key_matches(scanner, raw_k, field_key)!;

-- 避免：冗余的 if 包裹与一次性临时变量
if 0usize >= max_depth {
    return error DeserializeErr.DepthLimitExceeded;
}
let already = prev!;
if already {
    return true;
}
```

守卫返回在解析器、校验器和协议解码器中尤为有效：将所有边界条件排在函数顶部，阅读者扫视前几行即可确认进入主逻辑时全部前置不变量已经成立。

### 2.2 早退（Early Return）替代嵌套 `else`

在函数体与循环体中，优先检测异常、越界或终止条件并立即 `return` 或 `continue`，让主路径始终贴近左侧（通常不超过 2–3 层缩进）：

```flurry
-- 推荐：线性早退，主路径零额外缩进
fn decode_header(bytes: Slice<u8>) -> !WireErr Header {
    return error WireErr.UnexpectedEof while bytes.len() < 8usize;
    let magic = read_u32_le(bytes, 0usize)!;
    return error WireErr.InvalidMagic while magic != EXPECTED_MAGIC;
    let flags = read_u16_le(bytes, 4usize)!;
    let version = read_u16_le(bytes, 6usize)!;
    Header.new(version, flags)
}

-- 避免：层层嵌套的成功分支金字塔
fn decode_header_nested(bytes: Slice<u8>) -> !WireErr Header {
    if bytes.len() >= 8usize {
        let magic = read_u32_le(bytes, 0usize)!;
        if magic == EXPECTED_MAGIC {
            let flags = read_u16_le(bytes, 4usize)!;
            let version = read_u16_le(bytes, 6usize)!;
            Header.new(version, flags)
        } else {
            return error WireErr.InvalidMagic;
        }
    } else {
        return error WireErr.UnexpectedEof;
    }
}
```

在扫描循环中同理：先用 `continue` 跳过空白或注释行，再用早退处理终止标记，避免核心解析代码缩进至 4 层以上：

```flurry
fn count_non_blank(bytes: Slice<u8>) -> usize {
    var count: usize = 0usize;
    var i: usize = 0usize;
    while i < bytes.len() {
        let b = bytes.get_unchecked(i);
        i = i + 1usize;
        if b == 32u8 or b == 9u8 or b == 10u8 or b == 13u8 {
            continue;
        }
        count = count + 1usize;
    }
    count
}
```

### 2.3 多路分派使用 `when` / `inline when` 与辅助函数

- **编译期多路分派**：超过 2 个互斥分支的编译期条件分派优先使用 `inline when { cond1 => ..., cond2 => ..., else => ... }`，避免层层叠写的 `inline if ... else inline if ... else ...`。
- **运行期多路条件分派**：需要基于多个布尔谓词而非单一被匹配值做分支时，优先使用 `when { ... }`。
- **拆分复杂子阶段**：在状态机或词法/语法解析循环中，将独立子阶段（例如“解析转义序列”“验证十六进制数字”“处理整数溢出慢路径”）抽离为职责单一的辅助函数，而不要把 80 行多层嵌套逻辑全部塞进同一个 `while` 循环体中。

```flurry
-- 推荐：使用 inline when 扁平处理编译期类型分派（保持定义处良型）
fn encode_scalar(val: T, out: *W) -> !W.as(ByteWriter).Err void
where
    T :- JsonEncode,
    W :- ByteWriter,
{
    inline when {
        Type.predicates.eq(T, bool) => write_bool(val, out)!,
        Type.predicates.eq(T, i64) => write_i64(val, out)!,
        Type.predicates.eq(T, u64) => write_u64(val, out)!,
        else => val.ref.encode_json(out)!,
    }
}

-- 运行期多谓词分派：优先使用 when 替代冗长 else if 链
fn classify_status(code: u16) -> StatusClass {
    when {
        code < 200u16 => StatusClass.informational,
        code < 300u16 => StatusClass.success,
        code < 400u16 => StatusClass.redirect,
        code < 500u16 => StatusClass.client_error,
        else => StatusClass.server_error,
    }
}
```

### 2.4 `if` 条件末尾传播错误的语法边界

在 `if` 条件表达式末尾直接使用错误传播后缀 `!` 时，紧随其后的 `{` 会与 `!` 结合成错误消除块 `! { ... }`。因此必须使用圆括号明确划定条件边界，将 `!` 封闭在条件表达式内部：

```flurry
-- 推荐：圆括号明确界定错误传播边界
if (check()!) {
    handle_ok();
}

-- 拒绝 / 语义错位：check()! { ... } 会被解析为错误消除块而非 if 分支体
-- if check()! { handle_ok(); }
```

同理，在 `while (next_ready()!) { ... }` 等紧跟代码块的条件下，末尾带 `!` 时也必须加括号隔离。

### 2.5 模式绑定控制流：`if ... is ... do`、`while ... is ... do` 与 `or` 析取

当只需要对单一感兴趣模式（例如提取 `?T` 的存在值 `v?` 或匹配枚举的某几个变体）执行分支时，优先使用 `if expr is pat do { ... }` 与 `while expr is pat do { ... }`，并用 `or` 合并同处理逻辑的模式备选分支，避免为单个分支书写带空通配臂 `_ => {}` 的完整 `match`：

```flurry
-- 推荐：单分支模式解构使用 if ... is ... do，流式拉取使用 while ... is ... do
fn consume_tokens(lexer: *Lexer) -> usize {
    var count: usize = 0usize;
    while lexer.next_token() is tok? do {
        if tok is Token.ident or Token.number do {
            count = count + 1usize;
        }
    }
    count
}

-- 避免：为了匹配两个变体写整段 match + 空通配分支，或使用非 Flurry 的 | 析取符号
```

---

## 3. 善用 `?T` 与 `!E T` 工具方法

对可选类型 `?T` 与错误限定类型 `!E T` 执行默认值回退、包含判定或测试断言时，优先使用内置与标准库提供的工具方法（`.unwrap_or(...)`、`.contains(...)`、`.contains_err(...)` 等），不要在每处使用点重复展开冗长的 `match` 或 `matches error ...`：

```flurry
-- 推荐：语义聚焦于意图而非样板解构
let skip = obj.get(.serialization_skip, bool).unwrap_or(false);
let wire_name = obj.get(.serialization_rename, str).unwrap_or(fallback'tag_name);
expect(parse_json("01").contains_err(JsonErr.InvalidNumber));

-- 避免：在简单回退和断言处反复展开 match / matches
let skip = obj.get(.serialization_skip, bool) match {
    b? => b,
    null => false,
};
expect(parse_json("01") matches error JsonErr.InvalidNumber);
```

### 牢记原生语义边界

**Flurry 没有 `Option` 或 `Result` 枚举。** 所有可空结果一律使用原生可选类型 `?T`（构造值 `x` 或缺失 `null`，模式解构 `v?` / `null`），所有可失败结果一律使用原生错误限定类型 `!E T` 或多错误行 `![E1, E2] T`（构造错误 `error E.Variant`，传播 `expr!`，消除 `expr! { ... }`）。不要在用户代码或库中定义 `enum Option` / `enum Result` 作为替代品。

### `let` 与 `var` 的最小可变性原则

- **绑定不变优先 `let`**：当局部变量名本身不需要被整值重新赋值（`x = new_val`）时，优先使用 `let`。
- **注意 `let` 与 `.ref` 写回的语义**：在 Flurry 中，`let` 禁止的是**重新绑定标识符本身**，并不禁止通过 `.ref` 指针修改目标内部字段或原地写入。只有需要整值重新赋值（`x = new_val`）时才使用 `var`。

```flurry
fn demo_let_vs_var() {
    -- 合法：let 禁止重新绑定 target，但不禁止通过 target.ref 原地写入
    let target: u32 = 0u32;
    let src: u32 = 42u32;
    copy_u32(src.ref, target.ref);

    -- 合法：整值重新赋值（counter = ...）必须声明为 var
    var counter: u32 = 0u32;
    counter = counter + 1u32;
}
```

---

## 4. `{}` 是空 `meta.Object`，显式块统一用 `do { ... }` / `comptime { ... }`

Flurry 语法中不存在裸 `{ ... }` 语句块；在表达式位置独立出现的 `{}` 始终解析为空 `meta.Object` 字面量。无需为了避开块解析歧义而额外定义多余的空对象常量：

```flurry
-- 推荐：直接书写空 meta.Object 字面量 {}
let attr_obj = attrs.get(idx).unwrap_or({});

-- 避免：定义无意义的空对象常量包装
const EMPTY_ATTR_OBJECT: meta.Object = {};
let attr_obj = attrs.get(idx).unwrap_or(EMPTY_ATTR_OBJECT);
```

### 三种花括号块的分工

| 语法形式 | 语义含义 | 典型用途 |
|---|---|---|
| `{}` / `{ key: val, ... }` | `meta.Object` 对象字面量 | 编译期属性元数据、反射配置默认值 |
| `do { ... }` | 显式作用域 / 块表达式（在运行时函数体内仍按运行时语义求值） | 限制局部仿射资源生命周期、提前触发 `Drop`、在表达式中执行多步初始化 |
| `comptime { ... }` | 显式编译期求值块 | 强制在编译期折叠常量表、执行编译期校验或元计算 |

```flurry
-- 使用 do { ... } 精确控制局部资源作用域
fn write_and_flush(path: str, data: Slice<u8>) -> !IoErr void {
    do {
        let file = open_file(path)!;
        file.write_all(data)!;
        -- 离开 do 块时立即清理关闭 file
    }
    notify_ready(path)!;
}
```

---

## 5. 直接调用方法，消除冗余 `.as(Trait)`

在类型接收者或值接收者上调用已知 trait 方法时，直接编写点调用语法，让编译器借助类型系统与 PTC 约束自动解析唯一匹配的实现；不要把编译器内部 normalization 后的 `.as(Trait)` 形态手写到业务源码中：

```flurry
-- 推荐：简洁自然的直接点调用
let val = FieldType.decode_json(scanner, depth, max_depth)!;
slot.value.replace(value);
out.write_str("ok")!;

-- 避免：把内部归一化后的 .as(Trait) 噪声写进业务代码
let val = FieldType.as(JsonDecode).decode_json(scanner, depth, max_depth)!;
slot.value.as(OptionalOps<T>).replace(value);
out.as(ByteWriter).write_str("ok")!;
```

### 显式 `.as(...)` 的三种合法场景

仅在以下 **三种明确场景** 中需要显式书写 `.as(...)`：

1. **同名多 trait 消歧**：当前类型同时实现多个包含同名方法的 trait，编译器无法仅靠方法名确定目标实现时。
2. **参数化 trait 指定实参**：需要显式选定带编译期/符号实参的 trait 实现时，例如 `doc.ref.as(Serialize<.json>).serialize()`、`JsonDoc.as(Deserialize<.json>).deserialize(bytes)`。
3. **关联类型、规格视图投影与 `newtype` 视角转换**：
   - 关联类型投影：`W.as(ByteWriter).Err`、`C.as(IntoIterator).Iter`（注意在 `where` 子句中对此类非标识符投影施加约束时，必须以 `requires` 开头，例如 `requires C.as(IntoIterator).Iter :- Iterator`）；
   - 规格视图投影：`Self.as(Allocator).alloc_state_view(self)`；
   - `newtype` 视角构造与切换：`true.as(Flag)`、`word.as(LocalWord)`、`value.as(u64).as(Milliseconds)`（绝不使用函数调用式构造如 `Flag(true)` 或 `Flag.from(true)`）。

```flurry
-- 三种合法 .as(...) 场景汇总
fn render_all(item: T, out: *W) -> !W.as(ByteWriter).Err void
where
    T :- Display + Debug,
    requires T :- Serialize<.json>,
    W :- ByteWriter,
    requires W.as(ByteWriter).Err :- Debug,
{
    -- 1. 同名多 trait 消歧
    item.ref.as(Display).fmt(out)!;
    -- 2. 参数化 trait 指定实参
    let json_text = item.ref.as(Serialize<.json>).serialize();
    -- 3. newtype 视角构造
    let flag = true.as(Flag);
    let _ = (json_text, flag);
}
```

---

## 6. 语法与命名卫生底线

以下清单总结日常编码与代码评审中必须零容忍的语法与命名底线：

| 检查项 | 正确写法 | 禁止写法 | 说明 |
|---|---|---|---|
| **模块与类型路径** | `std.mem.DefaultAllocator` | `std::mem::DefaultAllocator` | 全语言统一使用点分路径 |
| **布尔运算** | `and`、`or`、`not` | `&&`、`\|\|`、前缀 `!` | `!` 专用于错误类型与错误传播 |
| **模式析取** | `a or b` | `a \| b` | 模式备选分支统一使用 `or` |
| **注释** | `-- 单行`、`{- 块注释 -}` | `//`、`/* ... */` | 遵循 Flurry 词法注释格式 |
| **独立块结尾分号** | `match { ... }`、`impl ... { ... }`、`fn f() { ... }` 后不加 `;` | `match { ... };`、`impl ... { ... };` | 语句级绑定（如 `let x = expr! { ... };`）以 `;` 结束整个 `let` 语句，独立块声明/控制流自身不加尾随分号 |
| **泛型声明** | `struct Foo where T, U { ... }`、`fn f(x: T) -> T where T :- Eq` | `struct Foo<T, U>`、`fn f<T: Eq>(...)` | 普通声明用 `where`；定义处 `<...>` 仅用于 normal-form 头（`pure comptime fn Name<...> -> Type`） |
| **父接口与关联类型** | `trait Sub :- Super where ... { assoc Item: Type; }` | `trait Sub where ... : Super { type Item; }` | `:-` 位于 `where` 之前；关联类型用 `assoc` |
| **函数类型** | `fn(fn() -> bool) -> u32` | `(fn() -> bool) -> u32` | 函数类型始终以 `fn` 开头 |
| **错误类型声明与命名** | `enum JsonErr { InvalidNumber, }`（`PascalCase` + `Err` 后缀） | `error JsonErr { ... }`、`JsonError`、`json_err` | 错误类型用 `enum` 声明，强制 `Err` 后缀 |
| **错误枚举变体** | `PascalCase`（`UnexpectedEof`、`OutOfMemory`） | `unexpected_eof` | 与普通枚举变体区分语义层次 |
| **普通枚举变体** | `snake_case`（`lbrace`、`row_major`） | `LBrace`、`RowMajor` | 保持数据变体与类型名视觉分离 |
| **返回 `Type` 的编译期函数** | `PascalCase`（`DecideAllocErr`、`FieldType`） | `decide_alloc_err` | 表达类型构造器/类型级计算身份 |
| **单元测试声明** | `test parse_valid_number { ... }` | `test "parse_valid_number" { ... }` | `test` 后接可选标识符与块 |
| **编译器内部绑定** | 仅在六个内置包集中绑定层出现 `.symbol'builtin` | 在业务代码、生态包或第三方包中直接写 `'builtin` | 保持用户代码零编译器特权 |
| **可达性视图** | 返回借用切片/指针时显式标注 `&self.field.buffer()` | 省略可达性注解导致 `[E7304]` 或隐式悬垂 | 让借用依赖在签名处完全透明 |

---

## 相关规范

- [语法风格](../grammar/index.md) — 词法、空白与后缀语法完整规则
- [错误与 catch](../algebraic-effect-and-delimited-continuation/error-handling.md) — 错误行、消除块与 `HandleError`
- [控制流基础](../control-flow/basic.md) — `if`、`while`、`when` 与守卫返回语义
- [API 设计与模块组织原则](api-and-modules.md) — 参数位置、模块拆分与 `impl use`
- [高性能与 SOTA 系统级优化模式](performance-patterns.md) — 游标、SWAR/SIMD 与零 `AllocErr` Allocator 范式
