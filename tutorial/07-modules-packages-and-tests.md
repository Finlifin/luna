# 07. Modules, Visibility, Built-in Packages, and Tests

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/07-modules-packages-and-tests.md)

Flurry maps a package's module tree directly from its `src/` directory layout, uses a package-internal default visibility tier to keep intra-package collaboration concise, organizes core functionality into six built-in packages, and provides first-class named `test` blocks directly in source files.

In this chapter you will learn how files become modules, how `use` and `pub use` resolve names, how the three visibility tiers work, which preludes are imported automatically, and how to write source-level tests.

## Filesystem Module Tree

You do not maintain manual `mod foo;` declarations to register files. Every `.fl` file and subdirectory under `src/` maps deterministically to a module:

| Path Under `src/` | Resulting Module | Notes |
|---|---|---|
| `src/main.fl` or `src/lib.fl` | **Package root** | Declarations live directly at the package root |
| `src/codec.fl` | File module `codec` | File contents form `codec`'s body |
| `src/net/` | Directory module `net` | Valid even without `mod.fl` inside `net/` |
| `src/net/mod.fl` | Body of directory module `net` | Attaches to `net`; does **not** create `net.mod` |
| Inline `mod limits { ... }` | Submodule `limits` | Shares the same slot namespace as files and directories |

Consider this package layout:

```text
src/
├── lib.fl
├── codec/
│   ├── mod.fl
│   └── frame.fl
└── util/
    └── checksum.fl
```

- `util` is a valid directory module even with no `util/mod.fl`; `util.checksum` is a file module.
- `codec/mod.fl` provides the body and re-exports for `codec`, alongside its child `codec.frame`.
- **No implicit merging:** Having both `src/codec.fl` and `src/codec/`—or declaring an inline `mod codec { ... }` beside `src/codec.fl`—is a static duplicate-module conflict.
- **Full source checking:** Every `.fl` file in `src/` is parsed and checked, even if nothing imports it yet.

## Paths, `use` Imports, and Re-exports

All module and member paths are **dot-separated** (`std.collections.HashMap`). Flurry does not use `::` or a `super` keyword.

### Importing Names

```flurry
use std.prelude.*;
use std.collections.HashMap;
use codec.{
    frame.Header as WireHeader,
    encode_frame,
}
```

Inside a `use` statement, a **leading dot `.`** navigates upward by one static container (`mod`, or unparameterized `struct`/`enum`/`union`), and repeated dots (`..`) step up multiple levels—never past the package root:

```flurry
struct RootConfig {}

mod codec {
    struct LocalBuffer {}

    mod decoder {
        use .LocalBuffer;    -- parent static container (`codec`)
        use ..RootConfig;    -- grandparent static container (package root)

        fn make_pair() -> Tuple<LocalBuffer, RootConfig> {
            (LocalBuffer {}, RootConfig {})
        }
    }
}
```

Remember the syntactic distinction: leading `.` means parent navigation **only inside `use` paths**. In expressions and patterns, `.name` is a `Symbol` literal or target-typed enum variant shorthand.

### Unified Namespace and Shadowing

Types, values, functions, modules, and loop labels share a **single unified namespace**. Name lookup walks outward from the innermost lexical scope and stops at the first matching frame without cross-category fallback:

- Within one frame, direct declarations and explicit `use` imports beat glob imports (`use a.*;`).
- Two glob imports delivering the **exact same canonical declaration** deduplicate cleanly; two globs delivering **distinct declarations** with the same name report ambiguity if that name is used (resolve with an explicit `use` or qualified path).
- A member imported at the package root (such as `println` from `use std.prelude.*;`) is lexically visible inside submodules, but does **not** become a member of those submodules (`codec.println` is rejected).

### Explicit Public Re-exports (`pub use`)

To build a clean public API facade, re-export items explicitly with `pub use`:

```flurry
-- In `src/codec/mod.fl`:
pub use frame.{Header, decode_header}

-- Compile-time error (E4015): public glob re-exports are forbidden
-- pub use frame.*;
```

Forbidding `pub use path.*;` (`E4015`) guarantees that every module's public export set is explicit and closes in a single pass. Local globs (`use path.*;` and `private use path.*;`) remain allowed for internal convenience.

## Three-Tier Visibility

Flurry provides three visibility levels that apply uniformly to modules, functions, structs, struct fields, methods, and `use` bindings:

| Modifier | Visible To | Typical Use |
|---|---|---|
| *(unmarked)* | **Entire defining package** (default) | Collaboration across modules inside one package |
| `private` | **Owning module and descendant submodules** | Internal invariants, hidden implementation modules |
| `pub` | **All packages** (via a legal reachable path) | Public external API |

```flurry
-- In a library package `transport`:
private mod backend {
    pub struct Packet {
        pub version: u8,
        private raw_flags: u8,
    }

    pub fn protocol_version() -> u8 {
        1u8
    }

    fn internal_scratch() -> usize {
        64usize
    }
}

-- Legal: package root can access `private mod backend`, and both origins are `pub`
pub use backend.{Packet, protocol_version}

-- Compile-time error: `pub use` cannot widen a package-internal or `private` item to `pub`
-- pub use backend.internal_scratch;
```

Two rules make facades predictable:

1. **Direct traversal checks every segment:** External packages cannot write `transport.backend.Packet` because `backend` is `private`.
2. **`pub use` creates a verified public entry point without widening origin visibility:** External packages can import `transport.Packet` and `transport.protocol_version`, because both were originally declared `pub`. Chaining aliases can never promote an unmarked or `private` declaration to `pub`.

## The Six Built-in Packages and Preludes

Standard language foundations are organized into exactly **six built-in packages**:

| Package | Responsibility | Auto-Imported Prelude? |
|---|---|---|
| `builtin` | Primitives (`u32`, `bool`, `char`, `str`, `Array`, `Slice`, `Tuple`), core traits (`Once`, `Copy`, `Clone`, `Drop`, `Eq`, `Ord`), and `math` | **Yes** (`builtin.prelude.*`) |
| `meta` | Comptime reflection, `meta.List<T>`, AST/token types, macro interfaces | **Yes** (`meta.prelude.*`) |
| `build` | Active build-instance metadata (`build.mode`, `build.target`) | **Yes** (`build.prelude.*`) |
| `attrs` | Typed attributes (`^attrs.abi(...)`, `^attrs.packed.*`, `^attrs.layout.*`) | **Yes** (`attrs.prelude.*`) |
| `verification` | Program-verification vocabulary (`Set`, `Map`, spec helpers) | **Yes** (`verification.prelude.*`) |
| `std` | Heap collections (`Vec`, `HashMap`), `String`, `mem` allocators, I/O, formatting, assertions, OS services | **No** — import explicitly via `use std.prelude.*;` |

Key points to keep in mind:

- **Five default preludes, one opt-in prelude:** Every user package automatically receives the preludes of `builtin`, `meta`, `build`, `attrs`, and `verification` as ordinary package-root globs (each provider package excludes its own prelude). `std.prelude` is always opt-in via `use std.prelude.*;` so freestanding or minimal packages stay dependency-free.
- **`math` is inside `builtin`:** `math` is exported via `builtin.prelude` (and lives at `builtin.math`); it is not a seventh package.
- **No privileged shadowing:** Default preludes obey ordinary glob priority, so any local declaration or explicit `use` shadows a prelude name cleanly.

## Writing Source-Level Tests

Tests are first-class named definitions written with `test name { ... }` directly alongside the code they verify (tests must always have an identifier name—never unnamed `test { ... }` or string-named `test "name"`).

Import runtime assertions from `std.prelude.*` (backed by `std.panic.assertions`):

- `assert(cond)` and `assert(cond, .message = "...")`
- `assert_eq(left, right)` and `assert_ne(left, right)` (by value)
- `assert_eq_ref(left.ref, right.ref)` and `assert_ne_ref(left.ref, right.ref)` (by pointer, avoiding moves on non-`Copy` values like `String` or `Vec`)

```flurry
use std.prelude.*;

fn clamp_u8(val: i32) -> u8 {
    return 0u8 while val < 0;
    return 255u8 while val > 255;
    val.as(u8)
}

test clamp_u8_boundaries {
    assert_eq(clamp_u8(-10), 0u8);
    assert_eq(clamp_u8(42), 42u8);
    assert_eq(clamp_u8(999), 255u8);
}

test string_assertion_without_moving {
    let greeting = String.from_str("flurry");
    let expected = String.from_str("flurry");
    -- Borrows by pointer so `greeting` remains usable afterward
    assert_eq_ref(greeting.ref, expected.ref);
    assert_eq(greeting.len(), 6usize);
}

-- Compile-time errors:
-- test { assert(true); }           -- missing test identifier name
-- test "named" { assert(true); }   -- test name must be an identifier, not a string
```

Each `test` block runs in its own scope with deterministic resource cleanup (`Drop`) on exit. Reusable fixture scaffolding (`template test`) builds on CMTT quotation and is covered in Part 4.

## Key Takeaways

- The module tree mirrors `src/` automatically (`name.fl`, `name/`, `name/mod.fl`, plus inline `mod`); never mix `name.fl` and `name/` at the same level.
- Use dot-separated paths everywhere, leading `.` for parent navigation inside `use` only, and explicit `pub use` (never `pub use path.*;`, rejected with `E4015`).
- Unmarked items default to **package-internal**; `private` restricts to module + descendants; `pub` exposes globally when reachable.
- Five preludes (`builtin`, `meta`, `build`, `attrs`, `verification`) are auto-imported; `std.prelude` requires explicit `use std.prelude.*;`.
- Write tests as named `test my_test { ... }` blocks using `assert`, `assert_eq`, and `assert_eq_ref`.

---

**Previous:** [06. Functions, Methods, and Parameter Protocols](06-functions-methods-and-parameters.md) · **Index:** [Tutorial Home](README.md) · **Next:** [08. Affine Values, Copy, Clone, and Deterministic Drop](08-affine-values-copy-clone-and-drop.md)

**Authoritative References:** [Modules and Sources](../docs/code-organization/modules-and-sources.md) · [Imports and Re-exports](../docs/code-organization/imports-and-reexports.md) · [Visibility](../docs/code-organization/visibility.md) · [Built-in Packages](../docs/code-organization/builtin-packages.md) · [Scope, Paths, and Shadowing](../docs/code-organization/scope-and-paths.md)
