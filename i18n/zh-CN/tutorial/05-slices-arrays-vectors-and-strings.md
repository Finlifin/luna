# 05. 数组、切片、动态数组与文本

**语言：** [English](../../../tutorial/05-slices-arrays-vectors-and-strings.md) · 简体中文

Flurry 将栈上内联存储、借用的连续视图以及堆分配的可增长缓冲区清晰划分为不同类型，明确标示所有权与内存分配边界：

- **`Array<T, N>`**、**`Slice<T>`** 与 **`str`** 位于 `builtin`（不依赖堆分配）。
- **`Vec<T>`**、**`String`**、格式化工具（`println`、`eprintln`、`format`）与 **`HashMap<K, V>`** 位于 `std`（通过 Flurry 分配器体系在堆上分配）。

本章介绍如何使用 `builtin` 与 `std` 提供的真实接口操作这些日常集合与文本类型。

## 定长数组（`Array<T, N>`）

`Array<T, N>` 在原地连续存放恰好 `N` 个 `T` 元素，不涉及任何堆分配。Flurry 使用参数化类型语法 `Array<T, N>`，而不引入内置方括号数组类型语法。

可以通过列表字面量 `[a, b, c]`、`Array<T, N>.from_repeat(val)`（要求 `T :- Clone`）或 `Array<T, N>.from_fn(|i| ...)` 构造数组：

```flurry
fn array_basics() -> u32 {
    let primes: Array<u32, 4> = [2u32, 3u32, 5u32, 7u32];
    var zeros: Array<u32, 4> = Array<u32, 4>.from_repeat(0u32);
    let squares: Array<u32, 4> = Array<u32, 4>.from_fn(|i| (i * i).as(u32));

    zeros[0usize].* = primes[2usize].*;             -- 索引返回 *u32，经由 .* 写入
    let last = squares.get(3usize).unwrap_or(0u32); -- 带边界检查，返回 ?u32
    zeros[0usize].* + last + primes.len().as(u32)
}

-- 编译期错误：Flurry 不支持 `[val; N]` 重复数组语法
-- let bad: Array<u32, 4> = [0u32; 4]; -- 请改用 `Array<u32, 4>.from_repeat(0u32)`
```

`Array<T, N>` 常用的日常方法包括 `.len()`、`.is_empty()`、`.as_slice()`、`.get(i) -> ?T`（当 `T :- Copy`）、`.get_ref(i) -> ?*T`（适用于任意 `T`）、`.first() -> ?*T`、`.last() -> ?*T`、`.swap(i, j)`、`.reverse()` 与 `.fill(val)`。

## 连续视图（`Slice<T>`）

`Slice<T>` 是指向一段连续元素的轻量级非拥有视图（`ptr + len`），底层可来自 `Array<T, N>`、`Vec<T>` 或另一个 `Slice<T>`。将函数参数声明为 `Slice<T>`，调用方就可以零拷贝地传入栈数组或堆动态数组中的数据：

```flurry
fn sum_window(data: Slice<i32>, start: usize, end: usize) -> ?i32 {
    let sub = data.slice(start, end)?;
    var total: i32 = 0;
    for i in 0usize..sub.len() {
        total += sub.get(i)?;
    }
    total
}

fn slice_examples() -> ?i32 {
    let samples: Array<i32, 5> = [10, 20, 30, 40, 50];
    let view: Slice<i32> = samples.as_slice();
    let (head, tail)? = view.split_at(2usize) else {
        return null;
    }
    let _ = head;
    sum_window(tail, 0usize, tail.len())
}
```

当 `T :- Copy` 时，`Slice<T>` 还提供 `.get(i) -> ?T`、`.first() -> ?T`、`.last() -> ?T`，并支持列表模式匹配：

```flurry
fn first_two_sum(nums: Slice<i32>) -> i32 {
    nums match {
        [a, b, ..._] => a + b,
        [only] => only,
        [] => 0,
    }
}
```

对于非 `Copy` 元素，请使用 `.get_ref(i) -> ?*T`、`.first_ptr() -> ?*T` 与 `.last_ptr() -> ?*T` 通过指针访问元素，避免触发移动。

## 动态数组（`Vec<T>`）

`Vec<T>` 是由 `std.prelude` 导出的拥有型、堆分配、可动态扩容的连续数组。`Vec<T>.new()` 创建空容器时不会立即分配内存，直到首次推入元素；`Vec<T>.with_capacity(n)` 则提前预留容量。

```flurry
use std.prelude.*;

fn collect_evens(limit: u32) -> Vec<u32> {
    var out = Vec<u32>.with_capacity((limit / 2u32).as(usize));
    var i: u32 = 0u32;
    while i < limit {
        if i % 2u32 == 0u32 {
            out.push(i);
        }
        i += 1u32;
    }
    out
}

test vec_operations {
    var nums = collect_evens(8u32);
    assert_eq(nums.len(), 4usize);
    assert_eq(nums.first().unwrap_or(99u32), 0u32);
    assert_eq(nums.pop().unwrap_or(99u32), 6u32);
    assert(nums.set(0usize, 100u32));
    assert_eq(nums.get(0usize).unwrap_or(0u32), 100u32);
    nums.clear();
    assert(nums.is_empty());
}
```

使用默认分配器（`Vec<T>`）时，`.push`、`.with_capacity`、`.reserve` 等方法会自动从返回类型中消去 `AllocErr`（内存耗尽时中止程序），让日常代码保持简洁。可返回错误的变体（`try_push`、`try_with_capacity`）与自定义运行时依赖分配器将在第 19 章和第 20 章展开。

## 文本：`str` 与 `String`

Flurry 将借用的 UTF-8 切片（位于 `builtin` 的 `str`）与拥有型可增长 UTF-8 缓冲区（位于 `std` 的 `String`）严格分开：

| 特性 | `str`（`builtin`） | `String`（`std.prelude`） |
|---|---|---|
| 所有权 | 借用型 UTF-8 视图（`Copy`） | 拥有型堆分配缓冲区（`Once` + `Drop`） |
| 可变性 | 只读切片 | 可增长（`push_str`、`push_char`、`pop_char`、`clear`） |
| 主要场景 | 字面量、函数参数、零拷贝解析 | 拼接、构建与持久化动态文本 |

### 操作 `str`

字符串字面量的类型是 `str`。日常检查、裁剪、切分与解析方法都直接定义在 `str` 上：

```flurry
fn parse_key_value(line: str) -> ?Tuple<str, u32> {
    let cleaned = line.trim();
    return null while cleaned.is_empty() or cleaned.starts_with("#");
    let (key, raw_val)? = cleaned.split_once("=") else {
        return null;
    }
    let val = raw_val.trim().parse<u32>()! {
        _ => return null,
    }
    (key.trim(), val)
}
```

其他常用 `str` 方法还包括 `.len()`（UTF-8 字节长度）、`.is_empty()`、`.ends_with(s)`、`.strip_prefix(p) -> ?str`、`.strip_suffix(s) -> ?str`、`.contains(needle)`、`.find(needle) -> ?u64`、`.split(sep)`、`.lines()`、`.chars()` 与 `.bytes()`。

### 使用 `String` 构建文本

可以通过 `String.new()`、`String.with_capacity(n)`、`String.from_str(text)` 或 `String.from_utf8(bytes) -> !Utf8Err String` 创建拥有型 `String`。通过 `.as_str()` 借用回 `str`，或通过 `.as_bytes()` 获取原始字节切片：

```flurry
use std.prelude.*;

fn build_greeting(name: str) -> String {
    var msg = String.from_str("Hello, ");
    msg.push_str(name);
    msg.push_char('!');
    msg
}

fn concat_example(base: str) -> String {
    -- `++` 将拥有型 `String` 与 `str` 切片拼接
    let owned = String.from_str(base);
    owned ++ " [ok]"
}

test string_basics {
    var s = build_greeting("Flurry");
    assert_eq(s.as_str(), "Hello, Flurry!");
    assert_eq(s.pop_char().unwrap_or(' '), '!');
    assert(s.starts_with("Hello"));
    assert(s.contains("Flurry"));
}
```

## 格式化输出与 `format`

`std.prelude` 导出 `println`、`print`、`eprintln`、`eprint` 以及返回拥有型 `String` 的 `format`。格式串在编译期解析，使用 `{}` 调用 `Display`，并使用结构化的 `{key: value}` 属性字段指定格式选项：

- `{}` 格式化任意实现了 `Display` 的类型。
- `{format: .debug}` 格式化任意实现了 `Debug` 的类型。
- 进制、精度与对齐选项统一采用 Flurry 属性语法，例如 `{format: .hex, align_to: .right, len: 8, placeholder: '0'}` 或 `{precision: 2}`。

```flurry
use std.prelude.*;

fn log_packet(id: u32, payload: str, bytes: Slice<u8>) {
    let tag = format("pkt-{format: .hex, align_to: .right, len: 4, placeholder: '0'}", id);
    println("{}: {} ({} bytes)", tag.as_str(), payload, bytes.len());
    eprintln("debug view: {format: .debug}", tag);
}

-- 编译期错误：拒绝冒号或编号占位符（如 `{:?}`、`{:x}`、`{0}`）
-- println("{:?}", tag); -- 请改用 `{format: .debug}`
```

## 快速预览：`HashMap<K, V>`

键值查找表可从 `std.collections` 导入 `HashMap`。与 `Vec<T>` 和 `String` 一样，`HashMap<K, V>` 默认使用全局默认分配器，也支持按需切换为自定义分配器：

```flurry
use std.prelude.*;
use std.collections.HashMap;

test word_counts {
    var counts = HashMap<str, u32>.new();
    let _ = counts.insert("alpha", 1u32);
    let _ = counts.insert("beta", 2u32);

    -- Entry API 在单次查找中完成更新或插入
    let slot = counts.entry("alpha").or_insert(0u32);
    slot.* += 1u32;

    assert(counts.contains_key("beta"));
    assert_eq(counts.get("alpha").unwrap_or(0u32), 2u32);
    assert_eq(counts.remove("beta").unwrap_or(0u32), 2u32);
    assert_eq(counts.len(), 1usize);
}
```

对于非 `Copy` 值类型，可使用 `.get_ptr(key.ref) -> ?*V`（或当 `V :- Clone` 时使用 `.get_cloned_ref(key.ref) -> ?V`）。第 14 章会结合宿主文件 I/O 编写更完整的 `HashMap` 索引实战程序。

## 本章要点

- `Array<T, N>` 提供定长内联存储（`[a, b]`、`Array<T, N>.from_repeat(val)`、`Array<T, N>.from_fn(...)`）；`Slice<T>` 提供零拷贝连续视图，支持 `.slice`、`.split_at` 与 `[head, ...rest]` 模式匹配。
- `Vec<T>`（`std.prelude`）提供堆分配动态数组，支持 `.push`、`.pop`、`.get`、`.get_ref`、`.as_slice`，且在默认分配器下零 `AllocErr`。
- `str`（`builtin`）是借用型 UTF-8 切片；`String`（`std`）是拥有型可增长 UTF-8 缓冲区，支持 `.push_str`、`.push_char`、`.pop_char`、`.as_str` 与 `++`。
- `println`、`eprintln` 与 `format` 使用 `{}` 表示 `Display`，使用 `{format: .debug}` / `{format: .hex, ...}` 结构化属性字段（不使用 `{:?}` 或 `{:x}`）。
- `std.collections.HashMap<K, V>` 提供 `.insert`、`.get`、`.get_ptr`、`.contains_key`、`.remove` 与 `.entry(k).or_insert(v)`。

---

**上一章：** [04. 原生可选类型与错误结果](04-optionals-and-error-handling.md) · **目录：** [教程首页](README.md) · **下一章：** [06. 函数、方法与参数协议](06-functions-methods-and-parameters.md)

**权威参考：** [原始类型](../docs/basics/primitives.md) · [内置包](../docs/code-organization/builtin-packages.md) · [标准库 `Vec`](../../../library/std/collections/vec.fl) · [标准库 `String`](../../../library/std/string/string.fl) · [标准库 `fmt`](../../../library/std/fmt/README.md)
