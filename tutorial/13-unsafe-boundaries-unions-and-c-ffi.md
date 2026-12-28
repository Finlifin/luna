# 13. Unsafe Boundaries, Unions, and C FFI

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/13-unsafe-boundaries-unions-and-c-ffi.md)

Systems programming inevitably meets boundaries that the compiler cannot verify automatically: raw memory addresses, untagged C `union` layouts, hardware registers, and foreign C libraries. Flurry isolates those boundaries with explicit `unsafe` gates, C-ABI `union` types, `^attrs.abi(.c)` calling conventions, and typed FFI helpers in `std.ffi`.

## The `safe` vs. `unsafe` Boundary

Flurry divides code into three safety tiers: `safe` (the default), `unsafe` (explicit programmer-audited opt-out), and `verified` (machine-checked formal proofs, covered in [Chapter 30](30-progressive-contracts-and-verified-code.md)).

**`unsafe` does not disable Flurry's type system or mean "no rules."** Entering `unsafe` shifts responsibility for specific unchecked preconditions—such as raw-pointer validity, alignment, active `union` members, or foreign ABI contracts—from the compiler to the author.

### `unsafe fn` and `unsafe { ... }` Blocks

Mark a function `unsafe fn` when callers must uphold preconditions that the compiler cannot verify on its own. Calling an `unsafe fn` from `safe` code requires an explicit `unsafe { ... }` block:

```flurry
use std.prelude.*;

-- Caller must guarantee that `dst` and `src` are valid, aligned,
-- initialized for `len` bytes, and non-overlapping.
unsafe fn copy_raw_bytes(dst_addr: usize, src_addr: usize, len: usize) {
    builtin.mem.copy_bytes_nonoverlapping(dst_addr, src_addr, len);
}

-- Safe wrapper checks bounds and requires disjoint regions before crossing into `unsafe`.
pub fn copy_into_slice(dst: Slice<u8>, src: Slice<u8>) -> bool
where
    requires separated(dst, src),
    outcomes read(src) and write(dst),
{
    return false while src.len() > dst.len();
    return true while src.is_empty();
    unsafe {
        copy_raw_bytes(dst.as_addr(), src.as_addr(), src.len());
    }
    true
}
```

Keep `unsafe { ... }` blocks narrow and encapsulate them inside `safe` functions that validate bounds, nullability, and alignment before crossing the boundary.

### `unsafe trait` and `unsafe impl`

When a trait imposes an invariant that implementers must uphold—such as `OptionCase` (niche layout) or `AlignedBlock`—declare it as `unsafe trait`. Implementers accept that responsibility with `unsafe impl`:

```flurry
pub unsafe trait AlignedBlock {
    fn base_addr(*self) -> usize;
    fn alignment(*self) -> usize;
}

pub struct PageBuffer {
    addr: usize,
}

unsafe impl AlignedBlock for PageBuffer {
    fn base_addr(*self) -> usize {
        self.addr.*
    }

    fn alignment(*self) -> usize {
        4096usize
    }
}
```

Writing `unsafe impl` does **not** turn its method bodies into implicit `unsafe` blocks; any unsafe operation inside a method body still requires an explicit `unsafe { ... }` block or `unsafe fn`.

### Additional `unsafe` Gates

Besides raw pointer reads/writes, `union` instance access, and FFI calls, Flurry guards two additional low-level boundaries with `unsafe`:

- **`static var` access**: Reading, writing, or taking `.ref` of mutable global storage (`static var`) requires `unsafe` (prefer immutable `static` holding a `Sync` primitive like `AtomicU64` for safe global state).
- **Target ISA features (`^attrs.compilation.target_feature`)**: Calling a function that requires extra CPU features beyond the baseline target requires `unsafe { ... }` after performing runtime CPU feature detection.

## `union`: Untagged Shared Storage

A `union` stores two or more fixed-size member types in the **same overlapping memory**, following the target platform's C ABI union size and alignment rules. Unlike `enum`, a `union` carries no discriminant tag and never tracks which member is currently active:

```flurry
use std.prelude.*;

union Number {
    integer: i32,
    real: f32,
}

unsafe fn replace_with_real(slot: *Number, value: f32) {
    slot.* = Number.real(value);
}

test union_construction_and_unsafe_access {
    -- Construction via an explicit member is safe: it initializes fresh storage.
    var slot = Number.integer(12i32);

    -- All post-construction reads, writes, and overwrites require `unsafe`.
    unsafe {
        let initial = slot.integer;
        assert_eq(initial, 12i32);
        replace_with_real(slot.ref, 1.5f32);
    }

    -- Layout queries remain valid at compile time without executing union instances.
    assert(Type.size_of(Number) >= Type.size_of(i32));
}
```

Five strict rules govern every `union`:

| Operation on `union` | Requires `unsafe`? | Key Semantic Rule |
|---|---|---|
| `Number.integer(12i32)` (construction) | No (if payload construction is safe) | Initializes fresh storage with the chosen member |
| Reading `slot.integer` / `slot.real` | **Yes** | Programmer guarantees the member is active and valid |
| Overwriting `slot.* = Number.real(x)` | **Yes** | **Never** runs `Drop.drop` on the previous member |
| Taking member pointer/view | **Yes** | Union members overlap and are **never** `separated` |
| Evaluating a `union` value in `comptime` | Rejected | `union` instances do not run in the comptime VM (`Type.size_of` / `Type.align_of` still work) |

Entering `unsafe` never makes invalid bit patterns legal: reinterpreting an out-of-range integer bit pattern as `bool`, `char`, or a sparse discrete-tag `enum` remains undefined behavior. Whenever application code needs safe runtime discrimination, use a payload-carrying `enum` instead.

## C Calling Conventions (`^attrs.abi(.c)`)

Flurry declares foreign calling conventions through the attribute `^attrs.abi(.c)` (never `extern "C"`). Attach `^attrs.abi(.c)` to exported functions or C-compatible callback functions so the compiler emits the target C ABI:

```flurry
use std.ffi.c;

^attrs.abi(.c)
pub fn add_numbers(a: c.c_int, b: c.c_int) -> c.c_int {
    a + b
}
```

Use C-ABI primitive aliases from `std.ffi.c` (`c.c_char`, `c.c_int`, `c.c_uint`, `c.c_long`, `c.c_ulong`, `c.c_size_t`, `c.c_ssize_t`, `c.void`) so integer widths match the active target platform (for example, `c_long` is 32 bits on Windows and 32-bit targets, and 64 bits on 64-bit Unix targets).

## Working Safely with `std.ffi`

The `std.ffi` module separates untrusted C pointers and NUL-terminated strings from Flurry's safe `*T` and `str` types.

### C Pointers: `c.Ptr<T>` and `c.ConstPtr<T>`

`std.ffi.c.Ptr<T>` (mutable `T*`) and `std.ffi.c.ConstPtr<T>` (`const T*`) represent **non-null** C pointers. Nullable C pointers are represented natively as `?c.Ptr<T>` and `?c.ConstPtr<T>` with zero extra size overhead via `OptionCase`:

```flurry
use std.ffi.c;
use std.prelude.*;

fn read_optional_c_int(raw: ?c.ConstPtr<c.c_int>) -> ?c.c_int {
    let ptr? = raw else { return null; }
    -- Dereferencing a C pointer requires `unsafe`: caller must guarantee
    -- that `ptr` points to live, aligned, initialized `c_int` storage.
    unsafe { ptr.read() }
}
```

Convert between raw addresses, Flurry pointers, and C pointers explicitly:

- `c.Ptr<T>.from_raw(addr) -> ?c.Ptr<T>` checks for `0usize` and returns `null`.
- `c.Ptr<T>.from_flurry_ptr(p)` extracts the address of a Flurry `*T`.
- `unsafe { ptr.read() }`, `unsafe { ptr.write(val) }`, and `unsafe { ptr.as_flurry_ptr() }` cross back into memory access under an explicit `unsafe` audit gate.

### NUL-Terminated C Strings (`with_cstr`, `with_c_ptr`, `CString`)

Flurry `str` slices are length-delimited UTF-8 and are **not** guaranteed to end with a NUL byte (`0u8`). Passing text to a C API requires checking for interior NUL bytes and appending a trailing `0u8`. `std.ffi.with_c_ptr` handles short strings (under 4096 bytes) on the stack with zero heap allocation and falls back to `CString` for longer strings:

```flurry
use std.ffi.{NulErr, c, with_c_ptr}
use std.prelude.*;

fn inspect_c_path(path: str) -> !NulErr usize {
    with_c_ptr(path, |cptr| do {
        -- `cptr` has type `c.ConstPtr<c.c_char>` and is NUL-terminated for this call.
        -- `with_c_ptr` enforces `nonescaping_args`, so `cptr` cannot outlive the callback.
        cptr.addr()
    })
}
```

If `path` contains an interior `0u8`, `with_c_ptr` returns `error NulErr.InteriorNul { pos: pos }`. For long-lived owned C strings, construct `std.ffi.CString.new(text)` / `try_new(text)` or wrap a borrowed NUL-terminated buffer with `std.ffi.CStr`.

### Linking External C Libraries (`c.StaticLink`, `c.DynamicLink`, and `c.DynamicLib`)

`std.ffi.c` provides compile-time library type builders and a low-level runtime loader:

- **`c.StaticLink("m") { ... }`**: Uses extended-application brace syntax (`name: descriptor`) to emit linker directives (`-l<lib>`) at compile time and produce a zero-sized static namespace type (`-> !LinkErr Type`). Top-level `const` bindings eliminate `LinkErr` explicitly with `match` or `.expect(...)`.
- **`c.DynamicLink { ... }`**: Builds a typed runtime dynamic library handle (`-> !LinkErr Type`) whose `.instantiate("libm.so.6")` method loads the shared library at runtime and resolves required and weak symbols into typed methods and `?FnTy` fields.
- **`c.func(ret, ...args, ...)`**: Constructs a function descriptor inside `StaticLink` / `DynamicLink` braces with optional `.callconv`, `.weak`, `.variadic`, `.link_name`, and `.non_null_return` settings. C functions returning `c.Ptr<T>` or `c.ConstPtr<T>` are wrapped in `?c.Ptr<T>` / `?c.ConstPtr<T>` with automatic null checks by default unless `.non_null_return = true` is explicitly passed to `c.func(...)`.
- **`c.DynamicLib.open("libm.so.6")`**: Lower-level runtime handle (`!LinkErr DynamicLib`), released deterministically by `Drop`, with `unsafe` symbol lookup via `require_symbol` and `weak_symbol`.

```flurry
use std.ffi.c;

const LibM: Type = c.StaticLink("m") {
    sin: fn(f64) -> f64,
    c_cos: c.func(f64, f64, .link_name = "cos"),
    missing_weak: c.func(i32, .weak = true),
} match {
    t! => t,
    error _ => c.void,
};

const DynLibC: Type = c.DynamicLink {
    -- Returns `?c.Ptr<c.void>` by default; pass `.non_null_return = true` to `c.func(...)` to opt out.
    malloc: fn(usize) -> c.Ptr<c.void>,
    free: fn(c.Ptr<c.void>) -> void,
    getenv: c.func(c.ConstPtr<u8>, c.ConstPtr<u8>),
} match {
    t! => t,
    error _ => c.void,
};
```

## Raw Pointer Contracts Checklist

Whenever you write an `unsafe { ... }` block touching raw addresses (`builtin.mem.raw_read`, `raw_write`, `c.Ptr<T>.read`, or `c.Ptr<T>.as_flurry_ptr`), verify five invariants before crossing the boundary:

1. **Liveness**: The backing stack slot, heap block, or C allocation is still alive for the entire duration of the access (and for any returned `*T` view).
2. **Initialization**: Every byte read is initialized and forms a valid inhabitant of `T`.
3. **Alignment**: The numeric address satisfies `Type.align_of(T)` for aligned reads and writes.
4. **Bounds and non-overflow**: Address arithmetic (`addr +% offset` or `ptr.add(count)`) stays inside a single valid allocation without wrapping.
5. **Cleanup discipline**: Raw writes and `union` overwrites do not implicitly run `Drop` on overwritten resources, and raw reads of non-`Copy` types must never duplicate an exclusive `Drop` obligation.

## Summary

- `unsafe fn`, `unsafe { ... }`, and `unsafe trait` / `unsafe impl` localize operations whose invariants cannot be proved automatically; wrap them in narrow, checked `safe` abstractions.
- `union` provides C-ABI overlapping storage with safe construction (`Union.member(val)`), `unsafe` post-construction access, and no implicit old-member `Drop`.
- Declare C calling conventions with `^attrs.abi(.c)` (never `extern "C"`) and use platform-accurate aliases from `std.ffi.c`.
- Use `c.Ptr<T>` / `?c.Ptr<T>` to keep C raw pointers distinct from Flurry's `*T`, and use `std.ffi.with_c_ptr` / `with_cstr` / `CString` for NUL-terminated C strings.

---

**Previous:** [12. BitVec and Bit-Level Pattern Matching](12-bitvec-and-bit-level-patterns.md) · **Index:** [Tutorial Home](README.md) · **Next:** [14. Practice: Host I/O, Formatting, and HashMap Indexing](14-working-with-host-io-and-files.md)

**Authoritative References:**
- [Safety Tiers](../docs/program-verification/safety.md)
- [`union`](../docs/type/user-defined-types/unions.md)
- [Official Attribute Keys Specification](../docs/comptime/official-attribute-keys.md)
- [`library/std/ffi/c.fl`](../library/std/ffi/c.fl)
- [`library/std/ffi/c_str.fl`](../library/std/ffi/c_str.fl)
