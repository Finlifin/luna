# 05. Arrays, Slices, Vectors, and Text

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/05-slices-arrays-vectors-and-strings.md)

Flurry separates stack/inline storage, borrowed contiguous views, and heap-allocated growable buffers into distinct types with clear ownership and allocation boundaries:

- **`Array<T, N>`** and **`Slice<T>`** and **`str`** live in `builtin` (no heap allocation required).
- **`Vec<T>`**, **`String`**, formatting helpers (`println`, `eprintln`, `format`), and **`HashMap<K, V>`** live in `std` (heap-allocated via Flurry's allocator system).

In this chapter you will learn how to use these everyday collections and text types with the real `builtin` and `std` APIs.

## Fixed-Size Arrays (`Array<T, N>`)

`Array<T, N>` stores exactly `N` contiguous elements of type `T` inline with no heap allocation. Flurry uses parameterized type syntax `Array<T, N>` rather than built-in bracket type syntax.

Construct an array with a list literal `[a, b, c]`, with `Array<T, N>.from_repeat(val)` (for `T :- Clone`), or with `Array<T, N>.from_fn(|i| ...)`:

```flurry
fn array_basics() -> u32 {
    let primes: Array<u32, 4> = [2u32, 3u32, 5u32, 7u32];
    var zeros: Array<u32, 4> = Array<u32, 4>.from_repeat(0u32);
    let squares: Array<u32, 4> = Array<u32, 4>.from_fn(|i| (i * i).as(u32));

    zeros[0usize].* = primes[2usize].*; -- indexing returns *u32; write via .*
    let last = squares.get(3usize).unwrap_or(0u32); -- bounds-checked ?u32
    zeros[0usize].* + last + primes.len().as(u32)
}

-- Compile-time error: Flurry does not use `[val; N]` array repeat syntax
-- let bad: Array<u32, 4> = [0u32; 4]; -- use `Array<u32, 4>.from_repeat(0u32)`
```

Useful everyday methods on `Array<T, N>` include `.len()`, `.is_empty()`, `.as_slice()`, `.get(i) -> ?T` (when `T :- Copy`), `.get_ref(i) -> ?*T` (works for any `T`), `.first() -> ?*T`, `.last() -> ?*T`, `.swap(i, j)`, `.reverse()`, and `.fill(val)`.

## Contiguous Views (`Slice<T>`)

`Slice<T>` is a lightweight, non-owning view (`ptr + len`) into contiguous elements owned by an `Array<T, N>`, a `Vec<T>`, or another `Slice<T>`. Accepting `Slice<T>` in function parameters lets callers pass data from either stack arrays or heap vectors without copying:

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

When `T :- Copy`, `Slice<T>` also supports `.get(i) -> ?T`, `.first() -> ?T`, `.last() -> ?T`, and list pattern matching:

```flurry
fn first_two_sum(nums: Slice<i32>) -> i32 {
    nums match {
        [a, b, ..._] => a + b,
        [only] => only,
        [] => 0,
    }
}
```

For non-`Copy` elements, use `.get_ref(i) -> ?*T`, `.first_ptr() -> ?*T`, and `.last_ptr() -> ?*T` to inspect elements by pointer without moving them.

## Growable Vectors (`Vec<T>`)

`Vec<T>` is an owned, heap-allocated, growable contiguous array exported by `std.prelude`. Creating an empty `Vec<T>.new()` does not allocate until elements are pushed; `Vec<T>.with_capacity(n)` pre-allocates storage up front.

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

With the default allocator (`Vec<T>`), methods such as `.push`, `.with_capacity`, and `.reserve` eliminate `AllocErr` from their return types automatically (aborting on out-of-memory), so everyday code stays ergonomic. Fallible variants (`try_push`, `try_with_capacity`) and custom runtime-dependent allocators are covered in Chapters 19 and 20.

## Text: `str` vs. `String`

Flurry keeps borrowed UTF-8 slices (`str` in `builtin`) distinct from owned growable UTF-8 buffers (`String` in `std`):

| Property | `str` (`builtin`) | `String` (`std.prelude`) |
|---|---|---|
| Ownership | Borrowed UTF-8 view (`Copy`) | Owned heap-allocated buffer (`Once` + `Drop`) |
| Mutability | Read-only slice | Growable (`push_str`, `push_char`, `pop_char`, `clear`) |
| Primary use | Literals, function parameters, zero-copy parsing | Building, concatenating, storing dynamic text |

### Working with `str`

String literals have type `str`. Everyday inspection, trimming, splitting, and parsing methods are available directly on `str`:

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

Other common `str` methods include `.len()` (UTF-8 byte length), `.is_empty()`, `.ends_with(s)`, `.strip_prefix(p) -> ?str`, `.strip_suffix(s) -> ?str`, `.contains(needle)`, `.find(needle) -> ?u64`, `.split(sep)`, `.lines()`, `.chars()`, and `.bytes()`.

### Building Text with `String`

Create an owned `String` with `String.new()`, `String.with_capacity(n)`, `String.from_str(text)`, or `String.from_utf8(bytes) -> !Utf8Err String`. Borrow it back as a `str` with `.as_str()` or as raw bytes with `.as_bytes()`:

```flurry
use std.prelude.*;

fn build_greeting(name: str) -> String {
    var msg = String.from_str("Hello, ");
    msg.push_str(name);
    msg.push_char('!');
    msg
}

fn concat_example(base: str) -> String {
    -- `++` concatenates an owned `String` with a `str` slice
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

## Formatted Output and `format`

`std.prelude` provides `println`, `print`, `eprintln`, `eprint`, and `format` (which returns an owned `String`). Format strings are parsed at compile time and use `{}` for `Display` and structured `{key: value}` properties for formatting options:

- `{}` formats any type implementing `Display`.
- `{format: .debug}` formats any type implementing `Debug`.
- Numeric and alignment options use Flurry property syntax, such as `{format: .hex, align_to: .right, len: 8, placeholder: '0'}` or `{precision: 2}`.

```flurry
use std.prelude.*;

fn log_packet(id: u32, payload: str, bytes: Slice<u8>) {
    let tag = format("pkt-{format: .hex, align_to: .right, len: 4, placeholder: '0'}", id);
    println("{}: {} ({} bytes)", tag.as_str(), payload, bytes.len());
    eprintln("debug view: {format: .debug}", tag);
}

-- Compile-time error: colon/numbered placeholders like `{:?}`, `{:x}`, `{0}` are rejected
-- println("{:?}", tag); -- use `{format: .debug}` instead
```

## Quick Preview: `HashMap<K, V>`

For key-value lookups, import `HashMap` from `std.collections`. Like `Vec<T>` and `String`, `HashMap<K, V>` uses the default allocator automatically unless you opt into a custom one:

```flurry
use std.prelude.*;
use std.collections.HashMap;

test word_counts {
    var counts = HashMap<str, u32>.new();
    let _ = counts.insert("alpha", 1u32);
    let _ = counts.insert("beta", 2u32);

    -- Entry API updates or inserts in a single lookup
    let slot = counts.entry("alpha").or_insert(0u32);
    slot.* += 1u32;

    assert(counts.contains_key("beta"));
    assert_eq(counts.get("alpha").unwrap_or(0u32), 2u32);
    assert_eq(counts.remove("beta").unwrap_or(0u32), 2u32);
    assert_eq(counts.len(), 1usize);
}
```

For non-`Copy` values, use `.get_ptr(key.ref) -> ?*V` (or `.get_cloned_ref(key.ref) -> ?V` when `V :- Clone`). We will build a fuller file-processing and `HashMap` indexing program in Chapter 14.

## Key Takeaways

- `Array<T, N>` provides fixed-size inline storage (`[a, b]`, `Array<T, N>.from_repeat(val)`, `Array<T, N>.from_fn(...)`); `Slice<T>` provides zero-copy contiguous views with `.slice`, `.split_at`, and `[head, ...rest]` pattern matching.
- `Vec<T>` (`std.prelude`) provides growable heap arrays with `.push`, `.pop`, `.get`, `.get_ref`, `.as_slice`, and zero `AllocErr` under the default allocator.
- `str` (`builtin`) is a borrowed UTF-8 slice; `String` (`std`) is an owned growable UTF-8 buffer with `.push_str`, `.push_char`, `.pop_char`, `.as_str`, and `++`.
- `println`, `eprintln`, and `format` use `{}` for `Display` and structured `{format: .debug}` / `{format: .hex, ...}` property fields (never `{:?}` or `{:x}`).
- `std.collections.HashMap<K, V>` provides `.insert`, `.get`, `.get_ptr`, `.contains_key`, `.remove`, and `.entry(k).or_insert(v)`.

---

**Previous:** [04. Native Optionals and Error Handling](04-optionals-and-error-handling.md) · **Index:** [Tutorial Home](README.md) · **Next:** [06. Functions, Methods, and Parameter Protocols](06-functions-methods-and-parameters.md)

**Authoritative References:** [Primitive Types](../docs/basics/primitives.md) · [Built-in Packages](../docs/code-organization/builtin-packages.md) · [Stdlib `Vec`](../library/std/collections/vec.fl) · [Stdlib `String`](../library/std/string/string.fl) · [Stdlib `fmt`](../library/std/fmt/README.md)
