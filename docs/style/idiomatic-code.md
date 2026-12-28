# Idiomatic Flurry

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/style/idiomatic-code.md)

This document collects the core coding idioms for writing clear, compact, and maintainable Flurry programs that align naturally with the language's type system, control-flow constructs, and resource rules. For lexical tokens, postfix expression precedence, and identifier conventions, see [Grammar Style](../grammar/index.md).

---

## 1. Error Handling: Prefer `! { ... }` and Reusable `.use(handler)`

Flurry separates normal value delivery from typed error exits natively (`!E T` and `![E1, E2] T`). Choosing the right elimination form keeps error paths explicit without cluttering the normal data flow.

### 1.1 Use `! { ... }` for Local Error Conversion or Early Exit

When the happy path simply unwraps the delivered value and only the error branch needs transformation, logging, or early return, prefer the postfix error-elimination block `! { ... }` over a full `match` expression:

```flurry
-- Recommended: normal path unwraps directly; error branch is localized
var scanner = JsonScanner.from_bytes(bytes.ref)! {
    _ as e => return error e.to_deserialize_err(),
};

-- Avoid: verbose full match solely to pass `sc` straight through
var scanner = JsonScanner.from_bytes(bytes.ref) match {
    sc! => sc,
    error e => return error e.to_deserialize_err(),
};
```

Reserve explicit `match` expressions for sites where both the success arm and multiple distinct error variants perform nontrivial branching or produce transformed values of a different type:

```flurry
-- Appropriate use of `match`: distinct handling on both success and specific error variants
let status = parse_token(input) match {
    tok! => TokenStatus.ready(tok),
    error ScanErr.UnexpectedEof => TokenStatus.need_more_bytes,
    error ScanErr.InvalidByte => return error DecodeErr.MalformedInput,
};
```

When working with multi-error rows (`![IoErr, ParseErr] Record`), `! { ... }` also lets you discharge one error locally while propagating the remaining errors upward via `!`:

```flurry
fn load_or_default(path: str) -> !ParseErr Record {
    -- Handle IoErr locally while allowing ParseErr to propagate
    read_and_parse(path)! {
        error IoErr.NotFound => Record.default(),
        error IoErr.PermissionDenied => Record.default(),
        _ as parse_err => return error parse_err,
    }
}
```

### 1.2 Abstract Repeated Error Mapping with `HandleError` and `.use(handler)!`

Whenever the same error conversion or recovery policy recurs across multiple call sites, extract it into a zero-sized adapter struct implementing `HandleError`, export a `snake_case` constant instance, and chain `.use(handler)!` at call sites (pattern drawn from `packages/json_kit/src/errors.fl`):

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

-- At call sites: concise, zero-allocation, and uniform across the module
var scanner = JsonScanner.from_bytes(bytes.ref).use(json_err_to_deserialize_err)!;
```

Because `JsonErrToDeserializeErrAdaptor` is a zero-sized type and `HandleError` resolves statically, `.use(json_err_to_deserialize_err)!` carries zero runtime allocation or dispatch overhead while eliminating copy-pasted `! { _ as e => ... }` blocks across large parsers and codecs.

| Error-Handling Situation | Preferred Idiom | Rationale |
| --- | --- | --- |
| Propagate same error row unchanged | `expr!` | Minimal syntax; preserves full error row |
| One-off local conversion or fallback | `expr! { _ as e => ... }` | Unwraps happy path directly without `v! => v` boilerplate |
| Repeated error mapping across a module | `.use(adaptor_const)!` via `HandleError` | Zero-sized, reusable, single source of truth for mapping rules |
| Branching on both ok value and specific errors | `expr match { v! => ..., error E.Var => ... }` | Explicit symmetry when both paths transform values |

---

## 2. Guard Returns and Flattening Control Flow

Deeply nested pyramids of `if`, `else`, and `match` obscure invariants and make early-exit resource reasoning harder to follow. Apply four concrete habits to keep control flow flat.

### 2.1 Prefer Guard Returns (`return expr while cond;`) for Preconditions

Avoid wrapping a single `return` statement inside an `if` block, and avoid introducing single-use temporary variables solely to feed an `if` condition:

```flurry
-- Recommended: single-line guard returns keep preconditions scannable
return error DeserializeErr.DepthLimitExceeded while 0usize >= max_depth;
return true while prev!;
return false while not key_matches(scanner, raw_k, field_key)!;

-- Avoid: noisy single-return `if` blocks and redundant single-use bindings
if 0usize >= max_depth {
    return error DeserializeErr.DepthLimitExceeded;
}
let already = prev!;
if already {
    return true;
}
```

Guard returns compose naturally with error propagation (`prev!`) and boolean negation (`not ...`), reading top-to-bottom as a checklist of boundary conditions before the main logic begins.

### 2.2 Use Early Returns Instead of Nested `else` Chains

Handle boundary conditions, invalid inputs, and failure exits first with immediate `return` or `continue` statements so the primary success path stays at minimal indentation (typically at most 2–3 levels):

```flurry
-- Recommended: linear happy path at one level of indentation
fn decode_header(bytes: Slice<u8>) -> !WireErr Header {
    return error WireErr.UnexpectedEof while bytes.len() < 8usize;
    let magic = read_u32_le(bytes, 0usize)!;
    return error WireErr.InvalidMagic while magic != EXPECTED_MAGIC;
    let flags = read_u16_le(bytes, 4usize)!;
    let version = read_u16_le(bytes, 6usize)!;
    Header.new(version, flags)
}

-- Avoid: right-drifting pyramid of nested success branches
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

Inside loops, combine early `continue` with pattern-binding guards (`if ... is ... do` / `while ... is ... do`) so loop bodies stay shallow:

```flurry
-- Recommended: pattern-bound loop with early `continue`
while iter.next() is entry? do {
    if entry.is_comment() {
        continue;
    }
    process_entry(entry)!;
}
```

### 2.3 Use `when` / `inline when` and Focused Helpers for Multi-Way Dispatch

- **Compile-time multi-branch dispatch**: Whenever more than two mutually exclusive compile-time conditions exist, prefer `inline when { cond1 => ..., cond2 => ..., else => ... }` over chained `inline if ... else inline if ...`:

```flurry
-- Recommended: flat compile-time dispatch
inline fn encode_scalar(value: T, out: *W) -> !EncodeErr void
where
    T :- JsonEncode,
    W :- ByteWriter,
{
    inline when {
        Type.predicates.eq(T, bool) => write_bool(value, out)!,
        Type.predicates.eq(T, u64) => write_u64(value, out)!,
        Type.predicates.eq(T, str) => write_escaped_str(value, out)!,
        else => value.encode_json(out)!,
    }
}
```

- **Runtime multi-condition dispatch**: Similarly, prefer `when { cond1 => ..., cond2 => ..., else => ... }` over cascading `if ... else if ... else if ...` chains when testing independent boolean predicates:

```flurry
fn classify_ascii(b: u8) -> CharClass {
    when {
        b.wrapping_sub(48u8) <= 9u8 => CharClass.digit,
        b == 32u8 or b == 9u8 or b == 10u8 or b == 13u8 => CharClass.whitespace,
        b == 34u8 => CharClass.quote,
        else => CharClass.other,
    }
}
```

- **Decompose complex state machines**: Inside parsers, decoders, and protocol loops, factor distinct sub-phases—such as escape decoding, hexadecimal validation, or integer overflow slow paths—into small, single-responsibility helper functions rather than embedding an 80-line nested decision tree inside a single `while` loop body:

```flurry
-- Recommended: loop stays concise by delegating specialized sub-phases
fn scan_string(reader: *JsonRawReader) -> !JsonErr Slice<u8> {
    while reader.has_more() {
        let b = reader.peek_byte();
        return reader.finish_slice() while b == 34u8;
        if b == 92u8 {
            skip_escape_sequence(reader)!;
            continue;
        }
        return error JsonErr.ControlChar while b < 32u8;
        reader.advance(1usize);
    }
    error JsonErr.UnexpectedEof
}
```

### 2.4 Parenthesize Trailing `!` Inside `if` Conditions

Because `! { ... }` is Flurry's error-elimination block syntax, placing a bare postfix `!` immediately before an `if` body's opening `{` is ambiguous with `! { ... }`. Always parenthesize an `if` condition that ends with `!`:

```flurry
-- Recommended: parentheses mark the end of the condition cleanly
if (check()!) {
    handle_ok();
}

-- Rejected / misparsed: `! {` is parsed as an error-elimination block on `check()`
-- if check()! {
--     handle_ok();
-- }
```

---

## 3. Use `?T` and `!E T` Utility Methods

For default fallbacks and presence/error assertions on optional (`?T`) and error-qualified (`!E T`) values, use the standard utility methods (`.unwrap_or(...)`, `.contains(...)`, `.contains_err(...)`, and sibling helpers) rather than hand-expanding `match` or `matches error ...` at every call site:

```flurry
-- Recommended: expressive and concise
let skip = obj.get(.serialization_skip, bool).unwrap_or(false);
let wire_name = obj.get(.serialization_rename, str).unwrap_or(fallback'tag_name);
expect(parse_json("01").contains_err(JsonErr.InvalidNumber));

-- Avoid: repetitive manual unwrapping and error pattern checks
let skip = obj.get(.serialization_skip, bool) match {
    b? => b,
    null => false,
};
expect(parse_json("01") matches error JsonErr.InvalidNumber);
```

| Pattern Goal | Idiomatic Form | Avoid |
| --- | --- | --- |
| Default value for `?T` | `opt.unwrap_or(default_val)` | `opt match { v? => v, null => default_val }` |
| Check specific value inside `?T` or `!E T` | `res.contains(expected)` | `res match { v? => v == expected, null => false }` |
| Assert specific error variant in tests | `expect(res.contains_err(MyErr.BadInput))` | `expect(res matches error MyErr.BadInput)` |

> [!IMPORTANT]
> **Flurry has no `Option` or `Result` enums.** Always use native optional types (`?T` with `null` / `x?`) and native error-qualified types (`!E T` or `![E1, E2] T` with `error E.Variant` / `x!` / `! { ... }`).

---

## 4. `{}` Is an Empty `meta.Object`; Use `do { ... }` and `comptime { ... }` for Blocks

Flurry does **not** have bare `{ ... }` statement blocks. A standalone `{}` is unconditionally parsed as an empty `meta.Object` literal, so there is never a reason to declare redundant empty-object constants to work around block parsing:

```flurry
-- Recommended: `{}` is directly an empty `meta.Object`
let attr_obj = attrs.get(idx).unwrap_or({});

-- Avoid: unnecessary wrapper constant for an empty object literal
const EMPTY_ATTR_OBJECT: meta.Object = {};
let attr_obj = attrs.get(idx).unwrap_or(EMPTY_ATTR_OBJECT);
```

When an explicit block expression or lexical scope is needed:

- **Runtime lexical scope / block expression**: Always write `do { ... }`. Inside a runtime function body, `do { ... }` executes with ordinary runtime semantics while limiting temporary bindings and drop scopes to the block.
- **Compile-time evaluation block**: Always write `comptime { ... }` when forcing an expression or helper sequence to evaluate at compile time.

```flurry
fn compute_bounded(limit: usize) -> usize {
    let base = comptime { 1usize << 10u32 };
    let scoped = do {
        let clamped = if limit > base { base } else { limit };
        clamped * 2usize
    };
    scoped
}
```

---

## 5. Call Trait Methods Directly; Eliminate Redundant `.as(Trait)`

When invoking a known trait method on a type or value receiver, write direct dot-call syntax and allow the type checker and PTC solver to resolve the implementation automatically. Do not manually write compiler-normalized `.as(Trait)` projections in everyday source code:

```flurry
-- Recommended: clean direct calls resolved through the trait and PTC system
let val = FieldType.decode_json(scanner, depth, max_depth)!;
slot.value.replace(value);
out.write_str("ok")!;

-- Avoid: noise from hand-written normalized `.as(Trait)` projections
let val = FieldType.as(JsonDecode).decode_json(scanner, depth, max_depth)!;
slot.value.as(OptionalOps<T>).replace(value);
out.as(ByteWriter).write_str("ok")!;
```

### The Three Legitimate Uses of `.as(...)`

Explicit `.as(...)` projections should appear **only** in the following three situations:

1. **Disambiguating identically named methods across multiple traits**: When a single type implements two or more traits in scope that declare methods with the same name:

   ```flurry
   let text_len = value.as(TextMetrics).len();
   let byte_len = value.as(ByteMetrics).len();
   ```

2. **Supplying arguments to a parameterized trait**: When the trait itself takes type, value, or `Symbol` parameters that select the implementation:

   ```flurry
   let encoded = doc.ref.as(Serialize<.json>).serialize()!;
   let decoded = JsonDoc.as(Deserialize<.json>).deserialize(bytes)!;
   ```

3. **Projecting associated types, specification views, or `newtype` adapters**:
   - Associated type projections (prefixed with `requires` when appearing as non-identifier predicates in `where` clauses): `W.as(ByteWriter).Err`.
   - Specification view projections in contracts: `Self.as(Allocator).alloc_state_view(self)`.
   - Zero-cost `newtype` view construction and adaptation: `word.as(LocalWord)` or `true.as(Flag)`.

---

## 6. Syntax and Naming Hygiene

Every Flurry source file—across builtin packages, ecosystem libraries, and applications—must uphold the following syntax and naming baseline:

| Rule | Correct Form | Prohibited Form |
| --- | --- | --- |
| Module and type paths | `std.mem.DefaultAllocator` | `std::mem::DefaultAllocator` |
| Boolean operators | `and`, `or`, `not` | `&&`, `\|\|`, prefix `!` |
| Comments | `-- single-line`, `{- block comment -}` | `//`, `/* ... */` |
| Trailing semicolons after blocks | No `;` after standalone block `}` (`match { ... }`, `impl { ... }`, `fn f() { ... }`); binding statements such as `var x = f()! { ... };` end with `;` as statements | Trailing `};` on standalone `match`, `impl`, `struct`, `enum`, or `fn` blocks |
| Error type names | `PascalCase` ending in `Err` (`JsonErr`, `AllocErr`) | `JsonError`, `json_err` |
| Error enum variants | `PascalCase` (`UnexpectedEof`, `OutOfMemory`) | `unexpected_eof` |
| Ordinary enum variants | `snake_case` (`lbrace`, `row_major`) | `LBrace`, `RowMajor` |
| Comptime functions returning `Type` | `PascalCase` (`DecideAllocErr`, `FieldType`) | `decide_alloc_err` |
| Compiler internal bindings | `.symbol'builtin` / `.op'intrinsic` only inside the centralized binding layer of the six builtin packages | Direct `'builtin` or `'intrinsic` in application, ecosystem, or third-party code |
| Reachability annotations on borrowed returns | Explicit `&self.field.buffer()` when returning borrowed slices or pointers | Omitting reachability annotations (causing `[E7304]` or implicit dangling references) |

### Valid vs. Rejected Hygiene Examples

```flurry
-- Valid: error type in `PascalCase` ending with `Err`, variants in `PascalCase`
pub enum FrameErr {
    Truncated,
    BadChecksum,
}

-- Valid: ordinary enum with `snake_case` variants
pub enum FrameKind {
    control,
    payload,
}

-- Valid: comptime function returning `Type` uses `PascalCase`
pub pure comptime fn FramePayload(comptime wide: bool) -> Type {
    if wide { u64 } else { u32 }
}

-- Valid: borrowed slice return explicitly annotates its reachability view
pub struct FrameBuffer {
    bytes: Vec<u8>,
}

impl FrameBuffer {
    pub fn as_slice(*self) -> &self.bytes.buffer() Slice<u8> {
        self.bytes.as_slice()
    }
}

-- Rejected: missing reachability annotation on a borrowed return causes `[E7304]`
-- impl FrameBuffer {
--     pub fn bad_slice(*self) -> Slice<u8> {
--         self.bytes.as_slice()
--     }
-- }
```

Remember also that `let` prevents rebinding the identifier name, whereas `var` allows whole-value reassignment (`x = new_val`). Mutating a field or writing through `.ref` on a `let` binding (such as `let target: u32 = 0u32; write_u32(target.ref, 42u32);`) is valid whenever the memory-effect contract allows writing to that place; only reassigning the variable itself (`target = 42u32;`) requires `var`.
