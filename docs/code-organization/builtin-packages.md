# Builtin Packages and Name Entry Points

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/code-organization/builtin-packages.md)

## Overview

Flurry organizes standard language foundations, compile-time reflection, build metadata, attributes, cross-platform system libraries, and formal verification vocabularies into **six builtin packages**. Accessing members from any of these packages obeys Flurry's ordinary name-resolution, module, and visibility rules—there is no hidden shadow lookup table that bypasses lexical scoping.

Preludes simply expose curated, convenient names into a package root through ordinary glob-import mechanics. Knowing which preludes are imported automatically, which one (`std.prelude`) is opt-in, and how preludes interact with local declarations lets programmers predict exactly when a short name is in scope and how shadowing or conflicts behave.

## Syntax

```text
use_statement -> visibility? use path
projection_all_path -> path . *
path_as_bind -> path as id
attribute -> ^expr
```

Reading build properties such as `build.mode` uses ordinary member projection (`.`), and inspecting enum values such as `build.mode matches .debug` uses standard pattern-matching expressions—Flurry introduces no special preprocessor syntax or configuration-only operators.

## Formal Specification

### The Six Builtin Packages

| Package | Architectural responsibility |
|---|---|
| `builtin` | Core language primitives, fundamental traits, control/resource foundations, `str`, and `math` |
| `meta` | Comptime infrastructure, AST/type reflection, macro definitions, and compiler-exposed comptime interfaces |
| `std` | Cross-platform systems programming standard library (`String`, `mem`, collections, I/O, etc.) |
| `build` | Current project, build instance metadata, package metadata queries, and engineering configuration interfaces |
| `attrs` | Typed attribute constructors (`^attrs.abi(...)`, `^attrs.effects.direct_passing`, `^attrs.derivation.default`, etc.) |
| `verification` | Program-verification vocabulary and specification objects/operations (such as mathematical `Set`, `Map`) |

Key placement and semantic boundaries across the six packages:

- **String and memory placement**: String slice `str` lives in `builtin`; heap-allocated `String` lives in `std`; memory-related modules use the `mem` naming convention.
- **No `Option` or `Result` library enums**: Flurry does **not** define `Option` or `Result` enums in any builtin package or prelude; optional types (`?T`) and error-qualified types (`!E T`) are native language types with dedicated semantics and ABI.
- **Package membership never bypasses phase or layer contracts**: Calling an interface from `meta` still enforces its `comptime` stage requirements, and program-state specifications from `verification` remain in the program-verification layer rather than silently becoming PTC type-level propositions.

### Detailed Responsibility Breakdown of the Six Builtin Packages

1. **`builtin`**:
   - Holds the fundamental language types and core definitions wired into the compiler's lowest layer (`u8`..`u128`, `i8`..`i128`, `f32`, `f64`, `bool`, `char`, `str`, `usize`, `isize`, `void`, `Continuation`).
   - Houses core resource and protocol traits (`Once`, `Drop`, `Copy`, `Clone`) and the `math` module (`builtin.math`, re-exported as `math` via `builtin.prelude`, providing `Eq`, `Ord`, `Order`, and generic LLVM numeric intrinsic wrappers).
   - Serves as the centralized binding layer for raw compiler built-in symbols (user code accesses these exclusively through named exports, never via raw compiler-internal symbol syntax).
2. **`meta`**:
   - Provides the compile-time reflection, type-list (`meta.List<Type>`), AST (`meta.ast.*`), token buffer (`TokenBuffer`), and construction-macro definition interfaces (`meta.macros.*`).
   - Operations in `meta` remain subject to strict `comptime` stage rules; being a builtin package never grants runtime access to `comptime`-only APIs.
3. **`std`**:
   - Provides portable, allocator-parametric systems programming libraries—including `String`, `mem` (allocators, layouts, `DefaultAllocator`), collections (`Vec`, `Box`, maps), I/O, formatting, and OS services.
   - Deliberately opt-in via `use std.prelude.*;` so minimal, freestanding, or `no_std`-style packages do not silently pull in standard-library names at the package root.
4. **`build`**:
   - Provides immutable read-only views of the defining package's active build instance (`build.mode`, `build.target`, `build.package_metadata(...)`) as well as typed engineering configuration interfaces consumed by `package.fl` and `luna`.
5. **`attrs`**:
   - Provides typed attribute constructors used with `^expr` (such as `^attrs.abi(.c)`, `^attrs.effects.direct_passing`, `^attrs.layout.base_type(u8)`, `^attrs.derivation.default`, and `^attrs.comptime_phase`).
   - Attributes are ordinary typed `comptime` expressions validated against the attribute system's `Object` contract rather than untyped textual pragmas.
6. **`verification`**:
   - Provides specification-level mathematical types and helpers (such as `Set`, `Map`) for Flurry's program-verification layer.
   - Keeps program-state specifications cleanly separated from PTC (propositional type constraints), which handles type-level propositions exclusively.

### Default Prelude Matrix Across All Six Builtin Packages

| Builtin package | Auto-imported prelude in normal user packages? | Self-import excluded when compiling that package? | Key exported responsibilities |
|---|---|---|---|
| `builtin` | **Yes** (`builtin.prelude.*`) | Yes (`builtin` excludes its own prelude) | Primitives, `str`, `math` module entry, core traits (`Once`, `Drop`, `Copy`, `Clone`, `Eq`, `Ord`, etc.) |
| `meta` | **Yes** (`meta.prelude.*`) | Yes (`meta` excludes its own prelude) | Comptime reflection, `List<Type>`, AST/token types, macro interfaces |
| `build` | **Yes** (`build.prelude.*`) | Yes (`build` excludes its own prelude) | Build instance queries (`build.mode`, `build.target`, `build.package_metadata`) |
| `attrs` | **Yes** (`attrs.prelude.*`) | Yes (`attrs` excludes its own prelude) | Standard attribute constructors (`^attrs.abi(...)`, `^attrs.effects.direct_passing`, `^attrs.layout.*`, etc.) |
| `verification` | **Yes** (`verification.prelude.*`) | Yes (`verification` excludes its own prelude) | Program-verification specification vocabulary (`Set`, `Map`, spec predicates) |
| `std` | **No** (explicit `use std.prelude.*;` required) | N/A (not auto-injected) | `String`, `mem` allocators, containers (`Vec`, `Box`), I/O, formatting, OS abstractions |

### Prelude Injection and Resolution Rules

1. **Five default preludes**: The preludes of **`builtin`**, **`meta`**, **`build`**, **`attrs`**, and **`verification`** are automatically imported into every package root as ordinary glob sources—with one self-exclusion rule: **a builtin provider package never implicitly imports its own prelude** (for example, `builtin` itself does not auto-import `builtin.prelude.*`).
2. **Ordinary glob priority, no special privileges**: Default preludes behave strictly like normal package-root glob imports:
   - Any direct declaration or explicit `use` at the package root (or in any inner module) shadows a prelude name cleanly.
   - Default preludes do **not** automatically re-export their names as part of the current package's public interface.
   - When the same canonical original declaration appears in more than one prelude, origin-identity deduplication merges them without ambiguity.
   - When two distinct original declarations share a name across prelude/glob sources, standard glob-ambiguity rules apply.
3. **`std.prelude` is opt-in**: `std.prelude` is **not** implicitly imported. Packages that want standard-library conveniences write `use std.prelude.*;` at the package root; submodules then access those bindings via standard lexical parent lookup.
4. **Membership is explicit, not heuristic**: Whether a short name is available via a prelude depends strictly on that prelude's actual exported member list—familiarity with a common identifier never bypasses import rules.

### `math` Lives in `builtin` (Not a Seventh Builtin Package)

- **`builtin.math` entry point**: `math` is a module inside `builtin`, re-exported as the `math` entry point via `builtin.prelude`. Code may write either `math.sqrt(...)` or the fully qualified `builtin.math.sqrt(...)`. It is **not** a seventh builtin package.
- **Comparison protocols**: `math` also defines core comparison protocols (`Eq`, `Ord`, `Order`). Whenever these protocols are re-exported through other entry points, they retain their canonical original declaration identity in `builtin.math`.
- **Generic LLVM intrinsic wrappers**: Numeric intrinsic functions in `math` are generic wrappers over LLVM intrinsics. They remain strictly checked against their concrete numeric types and target contracts—being reachable through `builtin.prelude` never loosens type checking or alters IEEE/integer numeric semantics.

### Attribute Name Resolution (`^expr`)

The expression `expr` inside an attribute `^expr` uses the **exact same unified name resolution** as ordinary expressions:

- Attribute position grants **no special priority** to searching `attrs`. Code may reference an attribute via its full path (`^attrs.derivation.default`) or bring it into scope with a normal `use` alias (`use attrs.derivation.default as default_strategy;`).
- Only *after* ordinary name resolution selects a binding does the [Attribute System](../comptime/attribute.md) verify comptime evaluation, `Object` result requirements, and attachment-target contracts.
- Consequently, a local value or declaration with the same name as an attribute is **never skipped** simply because it appears after `^`—uniform lexical scoping always applies.

### The `build` Context: Defining Instance and Pipeline Separation

The `build` package exposes configuration and environment information for the **specific build instance of the defining package**:

1. **Lexical defining-package scope (no ambient consumer override)**: When a dependency library defines a `const` or `comptime` check reading `build.mode`, it observes *its own* build instance inputs—never mutating silently to read the caller's or consumer's global context when called, inlined, or instantiated as a template. To let a caller supply a choice, accept an explicit `comptime` parameter.
2. **Host pipeline default**: Properties directly on `build` (such as `build.target`) default to the **host pipeline**. Placing a declaration inside a device projection (such as a GPU kernel) does **not** implicitly rewrite `build.target` to the device target. To query non-host pipeline configuration, read the target library's typed package metadata via `build.package_metadata(...)` (see [Pipeline Projection: Declarations and Interfaces](../pipeline-projection/declarations-and-interfaces.md)).
3. **Tracked semantic dependencies without spurious new types**: Every `build` value read during compilation is recorded as a semantic cache dependency so changing build configuration triggers re-checking of affected definitions—without artificially creating a distinct nominal type identity for every struct on each build.
4. **Host execution machine vs. target artifact environment**: The machine executing `luna` (the compiler/build host) and the target environment of the compiled host-pipeline artifact are recorded separately. Cross-compilation means even the *host pipeline's* target may differ from the compiler's own execution machine; default pipeline configuration and compiler host machine must never be conflated.

## Common Examples

### Deduplication Across Multiple Preludes vs. Genuine Ambiguity

Because the five default preludes (plus an optional `use std.prelude.*;`) all participate as ordinary package-root glob sources:

| Situation | Outcome |
|---|---|
| Two preludes re-export the exact same canonical declaration (for example, `Eq` originally defined in `builtin.math` and re-exported by another prelude) | **Deduplicated cleanly** — single canonical origin, zero ambiguity |
| User package defines a local `struct Set {}` at package root while `verification.prelude` also exports `Set` | **Local `Set` wins** — direct declarations have strict priority over root globs |
| User package explicitly writes `use verification.Set;` alongside another glob exposing a different `Set` | **Explicit `use` wins** — same-frame explicit import overrides globs |
| Two different preludes (or a prelude and a user `use foo.*;`) expose *distinct* original declarations with the same short name | **Ambiguity at use site** — resolve with an explicit `use` or qualified path |

### Builtin Type `impl` Rules Across the Six Builtin Packages

Inside the six builtin packages themselves (`builtin`, `meta`, `build`, `attrs`, `std`, `verification`), inherent and trait `impl` blocks for compiler built-in types are permitted across those six packages without triggering the standard cross-package orphan restriction, while still enforcing duplicate/conflicting implementation checks and coherence. This exemption applies strictly to the six builtin packages and never extends to user packages or non-builtin types.

### Local Declarations Shadow Default Prelude Names Cleanly

Because default preludes enter a package root as ordinary glob sources with no elevated priority, any local declaration or explicit `use` shadows a prelude name deterministically without special-case warnings or hidden fallback:

```flurry
-- Local module or declaration shadows a prelude-imported name in this scope.
mod math {
    pub fn answer() -> u32 {
        42u32
    }
}

fn local_and_qualified() -> (u32, f64) {
    -- `math` resolves to the local module above.
    let local_val = math.answer();
    -- `builtin.math` remains explicitly reachable via its defining package path.
    let root_val = builtin.math.sqrt(9.0f64);
    (local_val, root_val)
}
```

Here `math.answer()` uses the local `mod math`, while `builtin.math.sqrt(9.0f64)` explicitly addresses `builtin`'s `math` module. If the local `mod math` were absent, `math.sqrt(9.0f64)` would resolve directly via `builtin.prelude`.

### Using `math` Comparison Protocols and Generic Intrinsics

```flurry
-- `math` is exported via `builtin.prelude` (and lives at `builtin.math`, NOT a 7th builtin package).
fn hypotenuse_sq(a: f64, b: f64) -> f64 {
    a * a + b * b
}

fn hypotenuse(a: f64, b: f64) -> f64 {
    math.sqrt(hypotenuse_sq(a, b))
}
```

`math.sqrt` is a generic wrapper over the corresponding LLVM intrinsic and checks that its argument type satisfies the numeric intrinsic contract for the active compilation target.

### Host Pipeline Default vs. Device Projection Metadata

| Query | Pipeline / machine represented | Changes automatically inside a GPU/device projection? |
|---|---|---|
| `build.mode`, `build.target` | Current defining package's **host pipeline** target | **No** — stays bound to the host pipeline |
| `build.package_metadata("cuda").features` | Explicit typed metadata configured for package `"cuda"` | Queried explicitly via typed `features.get(.key, Type)` |
| Compiler host execution machine | Machine running the `luna` binary and build scripts | Separate from `build.target` (critical for cross-compilation) |

### Explicitly Importing `std.prelude` at the Package Root

```flurry
use std.prelude.*;

mod greeting {
    fn show() {
        println("hello");
    }
}

fn main() {
    greeting.show();
}
```

This prints `hello`. `greeting.show` resolves `println` via lexical parent lookup to the package root's `use std.prelude.*;`.

### Attribute Aliasing vs. Qualified Attribute Paths

Because `^expr` runs through standard expression name resolution before the attribute system evaluates `expr` at `comptime`, both full qualified paths and local `use` aliases work identically across all attribute positions (functions, structs, effects, derivers, and statements):

```flurry
use attrs.abi as abi_attr;
use attrs.effects.direct_passing as install_val;

^install_val
effect page_size() -> u32;

^abi_attr(.c)
pub fn default_page_size() -> u32 {
    page_size()# {
        page_size() => 4096u32,
    }
}
```

Here `install_val` resolves to `attrs.effects.direct_passing` and `abi_attr` resolves to `attrs.abi`. Neither receives privileged lookup in `attrs`; if a local variable named `abi_attr` shadowed the alias in an inner scope, `^abi_attr(.c)` inside that scope would resolve to the local variable and fail attribute validation rather than skipping past it.

### Accessing `builtin` vs. `std` Types Explicitly

Even when `std.prelude.*` is imported at a package root, the ownership split between `builtin` and `std` remains explicit and visible in qualified paths:

```flurry
use std.prelude.*;

fn slice_and_owned() -> builtin.str {
    -- `str` is owned by `builtin` (string slice); `String` and `mem` live in `std`.
    let greeting: builtin.str = "flurry";
    greeting
}
```

### Aliasing an Attribute Constructor via Ordinary `use`

```flurry
use attrs.derivation.default as default_strategy;

trait Code {
    fn code(*self) -> u32;
}

struct Marker {}

^default_strategy
derive fn constant_code for Code {
    fn code(*self) -> u32 {
        7u32
    }
}

derive Code for Marker;
```

Here `default_strategy` is an ordinary `use` alias pointing to `attrs.derivation.default`. Selection of the deriver remains governed by [Derivation](../traits/derivation.md); `use` simply shortens the attribute path.

### Capturing Defining-Package Build Configuration vs. Explicit Caller Parameter

```flurry
-- Bound to the defining package's build instance:
const TRACE_ENABLED: bool = build.mode matches .debug;

fn trace_enabled() -> bool {
    TRACE_ENABLED
}

-- Explicitly parameterized by the caller's comptime choice:
fn tracing_allowed(comptime requested: bool) -> bool {
    requested
}

fn local_choice() -> bool {
    tracing_allowed(build.mode matches .debug)
}
```

`TRACE_ENABLED` is fixed when the defining package compiles and does not change depending on who calls `trace_enabled()`. Conversely, `tracing_allowed` makes the dependency on the caller's choice explicit in its signature without introducing implicit global build state.

### Using `build` Inside a Dependency Package vs. Consumer Package

Consider a library package `telemetry` compiled in `.release` mode while an application package `demo` is compiled in `.debug` mode:

```flurry
-- Inside dependency package `telemetry`:
pub const LIBRARY_DEBUG_MODE: bool = build.mode matches .debug;

pub fn is_library_debug() -> bool {
    LIBRARY_DEBUG_MODE
}

pub fn check_caller_debug(comptime caller_is_debug: bool) -> bool {
    caller_is_debug
}
```

When `demo` calls:
- `telemetry.is_library_debug()`: returns `false` (reflects `telemetry`'s own build instance, even if `is_library_debug` is inlined into `demo`).
- `telemetry.check_caller_debug(build.mode matches .debug)`: returns `true` (explicitly passes `demo`'s `build.mode` as a `comptime` argument).

Keeping defining-package build context lexical prevents fragile action-at-a-distance when dependencies are shared, cached, or inlined across different build profiles.

### Querying Target-Pipeline Metadata from a Target Library

```flurry
use cuda;

comptime {
    const features = build.package_metadata("cuda").features;
    const arch: ?cuda.config.TargetArch = features.get(.target_arch, cuda.config.TargetArch);
    let _ = arch;
}
```

This queries the `cuda` package's configured `target_arch` feature while preserving optionality (`?cuda.config.TargetArch`). If `target_arch` is absent, the `cuda` library defines how missing values are handled—never silently falling back to the host pipeline's CPU architecture.

### Rejected Cases

```flurry
-- Rejected 1: local binding shadows attribute name in unified namespace.
fn shadowed_attr_rejected() {
    let attrs: u32 = 1u32;
    let _ = attrs;
    -- Any `^attrs.something` in this scope resolves `attrs` to the local `u32` and fails.
}

-- Rejected 2: assuming `std.prelude` items are available without importing `std.prelude.*`
-- or an explicit `use std....` in a package that has not imported them.

-- Rejected 3: treating `math` as a standalone top-level 7th builtin package when it is
-- a module inside `builtin` (accessible as `math` via `builtin.prelude` or `builtin.math`).

-- Rejected 4: importing non-existent `Option` or `Result` enums from `builtin` or `std`.
-- Flurry uses native `?T` (optional) and `!E T` (error-qualified) types instead.
```

### Builtin Prelude & Build-Instance Resolution Flow

```mermaid
flowchart TD
    Pkg["Package Root Initialization"] --> CheckSelf{"Is package one of builtin / meta / build / attrs / verification?"}
    CheckSelf -->|"Yes"| Four["Attach the OTHER 4 default preludes as root globs (exclude self)"]
    CheckSelf -->|"No"| Five["Attach all 5 default preludes as root globs (exclude std)"]
    Four --> User["Process user declarations & explicit `use` (including optional `use std.prelude.*;`)"]
    Five --> User
    User --> Resolve["Unified name resolution (explicit > local glob > default prelude glob)"]
    User --> Attr["Attribute `^expr` uses identical resolver -> then checks comptime Object contract"]
    User --> BuildCtx["`build.*` queries read defining package's immutable build instance"]
```

## Key Differences from Rust, Zig, C, and C++

- **Rust**: Rust injects an edition-dependent standard library prelude automatically. Flurry separates five default builtin preludes (governed by standard glob-resolution and origin-deduplication rules) from the opt-in `std.prelude`. See [Rust Preludes](https://doc.rust-lang.org/reference/names/preludes.html).
- **Zig**: Zig exposes `@import("std")` and `@import("builtin")` for library and build information; Flurry distributes core primitives, compile-time reflection, build configuration, attributes, standard library, and verification across six dedicated packages (`builtin`, `meta`, `build`, `attrs`, `std`, `verification`). See [Zig `@import`](https://ziglang.org/documentation/master/#import).
- **C and C++**: C/C++ rely on standard headers, C++ library modules, and `#ifdef` preprocessor macros for build selection. Flurry replaces textual preprocessing with typed `comptime` expressions reading the structured `build` package. See [C Header Files](https://gcc.gnu.org/onlinedocs/cpp/Header-Files.html) and [C++ Conditional Inclusion](https://eel.is/c++draft/cpp.cond).

## Runtime Implementation Design Guide

- **Cross-stage materialization of build constants**: Evaluated `build` constants enter runtime code through ordinary cross-stage comptime-to-runtime value lowering (constants, dead-branch elimination, or materialized static data). Compiled programs never emit dynamic runtime queries back to the build tool.
- **Per-configuration isolation**: When two build instances choose different configurations (for example, debug vs. release), each generated artifact matches its exact build inputs; optimization caches must never reuse a constant folded under one configuration inside a differently configured build instance. Public functions returning build-derived constants obey standard function ABI rules.

## Compiler Implementation Guide

1. **Register default preludes uniformly**: When initializing a package root, attach the five registered default prelude sources (`builtin`, `meta`, `build`, `attrs`, `verification`), excluding the package itself when compiling one of those five providers, and excluding `std`. Resolve them through the exact same glob-priority and origin-deduplication machinery as user globs—never build a special hardwired fast-table that bypasses lexical shadowing.
2. **Share name resolution for attributes**: Resolve `^expr` via the standard expression name resolver first; run attribute-specific phase, `Object`-type, and attachment checks afterward so attribute position and expression position never disagree on which declaration a name denotes.
3. **Parameterize `build` queries by defining build instance**: Pass the defining package's build instance as an explicit environment parameter to `build` queries. Record exact accessed keys, derived values, and host-vs-target distinctions in incremental cache dependencies, preserving that defining-instance provenance across inlining and template instantiation. Avoid bloating cache keys with unread build fields.
4. **Diagnose build-input cycles cleanly**: If evaluating a `build` input transitively depends on the build task currently waiting for it, emit a build-dependency cycle diagnostic—never fabricate a fallback value from the host machine's defaults, another umbrella member's configuration, or a stale value from a previous build.
