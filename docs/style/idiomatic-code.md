# 惯用代码风格（Idiomatic Flurry）

本文档汇总编写清晰、紧凑、符合语言特性的 Flurry 代码的核心惯用法。基础词法、后缀表达式与命名规则见 [语法风格](../grammar/index.md)。

---

## 1. 错误处理：优先 `! { ... }` 与可复用 `.use(handler)`

仅需在错误分支做转换或提前返回、正常路径直接取值时，优先使用错误消除后缀 `! { ... }`，不要手写冗长的 `match { v! => v, error e => ... }`：

```flurry
-- 推荐
var scanner = JsonScanner.from_bytes(bytes.ref)! {
    _ as e => return error e.to_deserialize_err(),
};

-- 避免
var scanner = JsonScanner.from_bytes(bytes.ref) match {
    sc! => sc,
    error e => return error e.to_deserialize_err(),
};
```

当同一套错误映射或处理策略在多处调用复用时，应抽象为实现 `HandleError` 的零大小适配器，并暴露 `snake_case` 常量实例，通过 `.use(handler)!` 链式适配（源自 `packages/json_kit/src/errors.fl`）：

```flurry
pub struct JsonErrToDeserializeErrAdaptor {}

impl HandleError<JsonErr, !DeserializeErr T> for JsonErrToDeserializeErrAdaptor where T {
    fn handle_error(*self, value: JsonErr) -> !DeserializeErr T {
        error value.to_deserialize_err()
    }
}

pub const json_err_to_deserialize_err: JsonErrToDeserializeErrAdaptor =
    JsonErrToDeserializeErrAdaptor {};

-- 使用处
var scanner = JsonScanner.from_bytes(bytes.ref).use(json_err_to_deserialize_err)!;
```

---

## 2. 守卫返回与消除深层嵌套

深层嵌套的 `if`/`else`/`match` 金字塔是可读性与维护性的头号敌人。遵循以下四条原则压平控制流：

### 2.1 前置检查优先使用守卫返回 `return expr while cond;`

不要用仅含一条 `return` 的 `if` 块包裹简单守卫，也不要为了 `if` 专门引入只使用一次的临时变量：

```flurry
-- 推荐
return error DeserializeErr.DepthLimitExceeded while 0usize >= max_depth;
return true while prev!;
return false while not key_matches(scanner, raw_k, field_key)!;

-- 避免
if 0usize >= max_depth {
    return error DeserializeErr.DepthLimitExceeded;
}
let already = prev!;
if already {
    return true;
}
```

### 2.2 早退（Early Return）替代嵌套 `else`

在循环与分支中优先处理边界/失败条件并立即 `return` 或 `continue`，让主路径始终保持最小缩进（通常不超过 2–3 层）：

```flurry
-- 推荐
fn decode_header(bytes: Slice<u8>) -> !WireErr Header {
    return error WireErr.UnexpectedEof while bytes.len() < 8usize;
    let magic = read_u32_le(bytes, 0usize)!;
    return error WireErr.InvalidMagic while magic != EXPECTED_MAGIC;
    let flags = read_u16_le(bytes, 4usize)!;
    let version = read_u16_le(bytes, 6usize)!;
    Header.new(version, flags)
}

-- 避免：层层嵌套的成功分支
fn decode_header_nested(bytes: Slice<u8>) -> !WireErr Header {
    if bytes.len() >= 8usize {
        let magic = read_u32_le(bytes, 0usize)!;
        if magic == EXPECTED_MAGIC {
            ...
        } else {
            return error WireErr.InvalidMagic;
        }
    } else {
        return error WireErr.UnexpectedEof;
    }
}
```

### 2.3 多路分派使用 `when` / `inline when` 与辅助函数

- 超过 2 个互斥分支的编译期分派优先用 `inline when { cond1 => ..., cond2 => ..., else => ... }`，避免层层 `inline if ... else inline if ...`。
- 复杂状态机或解析循环中，将独立子阶段（如“解析转义”“验证十六进制”“处理溢出慢路径”）拆为职责单一的辅助函数，而非把 80 行嵌套逻辑塞进单个 `while` 体内。

### 2.4 `if` 条件末尾传播错误的语法边界

在 `if` 条件末尾直接使用错误传播 `!` 时，必须用括号划定条件边界，避免 `! {` 被解析为错误消除块：

```flurry
if (check()!) {
    handle_ok();
}
```

---

## 3. 善用 `?T` 与 `!E T` 工具方法

对可选类型与错误限定类型做默认值回退或结果判定时，优先使用标准库工具方法（`.unwrap_or(...)`、`.contains(...)`、`.contains_err(...)` 等），不要在每处使用点重复展开 `match` 或 `matches error ...`：

```flurry
-- 推荐
let skip = obj.get(.serialization_skip, bool).unwrap_or(false);
let wire_name = obj.get(.serialization_rename, str).unwrap_or(fallback'tag_name);
expect(parse_json("01").contains_err(JsonErr.InvalidNumber));

-- 避免
let skip = obj.get(.serialization_skip, bool) match {
    b? => b,
    null => false,
};
expect(parse_json("01") matches error JsonErr.InvalidNumber);
```

注意：**Flurry 没有 `Option` 或 `Result` 枚举**。永远使用原生 `?T` 与 `!E T`（或多错误行 `![E1, E2] T`）。

---

## 4. `{}` 是空 `meta.Object`，显式块统一用 `do { ... }` / `comptime { ... }`

Flurry 不存在裸 `{ ... }` 语句块；独立出现的 `{}` 始终是空 `meta.Object` 字面量。无需为避开块解析而定义多余的空对象常量：

```flurry
-- 推荐
let attr_obj = attrs.get(idx).unwrap_or({});

-- 避免
const EMPTY_ATTR_OBJECT: meta.Object = {};
let attr_obj = attrs.get(idx).unwrap_or(EMPTY_ATTR_OBJECT);
```

- 需要显式局部作用域或块表达式时，统一使用 `do { ... }`（在运行时函数体内仍按运行时语义执行）。
- 需要显式编译期求值块时，使用 `comptime { ... }`。

---

## 5. 直接调用方法，消除冗余 `.as(Trait)`

在类型或值接收者上调用已知 trait 方法时，直接写点调用，让编译器通过类型系统与 PTC 自动解析实现，不要把 normalization 后的 `.as(Trait)` 形态手写到业务源码中：

```flurry
-- 推荐
let val = FieldType.decode_json(scanner, depth, max_depth)!;
slot.value.replace(value);
out.write_str("ok")!;

-- 避免
let val = FieldType.as(JsonDecode).decode_json(scanner, depth, max_depth)!;
slot.value.as(OptionalOps<T>).replace(value);
out.as(ByteWriter).write_str("ok")!;
```

仅在以下 **三种合法场景** 显式使用 `.as(...)`：

1. **同名多 trait 消歧**：当前类型同时实现多个包含同名方法的 trait 时。
2. **参数化 trait 指定实参**：例如 `doc.ref.as(Serialize<.json>).serialize()`、`JsonDoc.as(Deserialize<.json>).deserialize(bytes)`。
3. **关联类型或规格视图投影**：例如 `W.as(ByteWriter).Err`、`Self.as(Allocator).alloc_state_view(self)`，以及 `newtype` 视角适配 `word.as(LocalWord)`。

---

## 6. 语法与命名卫生底线

| 检查项 | 正确写法 | 禁止写法 |
|--------|----------|----------|
| 模块与类型路径 | `std.mem.DefaultAllocator` | `std::mem::DefaultAllocator` |
| 布尔运算 | `and`、`or`、`not` | `&&`、`\|\|`、前缀 `!` |
| 注释 | `-- 单行`、`{- 块注释 -}` | `//`、`/* ... */` |
| 块结尾分号 | `}` 后不写分号（如 `match { ... }`、`impl { ... }`） | `};` |
| 错误类型名 | `PascalCase` 且以 `Err` 结尾（`JsonErr`、`AllocErr`） | `JsonError`、`json_err` |
| 错误枚举变体 | `PascalCase`（`UnexpectedEof`、`OutOfMemory`） | `unexpected_eof` |
| 普通枚举变体 | `snake_case`（`lbrace`、`row_major`） | `LBrace`、`RowMajor` |
| 返回 `Type` 的编译期函数 | `PascalCase`（`DecideAllocErr`、`TupleAppend`） | `decide_alloc_err` |
| 编译器内部绑定 | 仅在六个内置包集中绑定层出现 `.symbol'builtin` | 在业务代码、生态包或第三方包中直接写 `'builtin` |
| 可达性视图 | 返回借用切片/指针时显式标注 `&self.field.buffer()` | 省略可达性注解导致 `[E7304]` 或隐式悬垂 |
