# Code Organization

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/code-organization/index.md)

## Overview

Once a program grows beyond a single file, it needs a clear structure separating internal implementation files from its stable public entry points. Flurry builds a package's module tree directly from its configured source roots, and then uses declarations, visibility modifiers, and `use` statements to determine what every identifier refers to and which callers may access it.

At the project level, a **package** is the fundamental unit of definition ownership, default package-internal collaboration, and dependency boundaries. An **umbrella** coordinates multiple packages under shared engineering configuration and build tasks—without merging those packages into a single private namespace or expanding any package's internal visibility.

## Syntax

```text
module_def -> mod id { (configuration | definition | statement)* }
visibility -> pub | private
use_statement -> visibility? use path
configuration -> .id expr
```

Complete productions for `path`, top-level declarations, and file scopes (`filescope`) are specified in the [Global Grammar](../grammar/syntax). Directory layouts and package manifest files (`package.fl`) are source-organization conventions processed by `luna`'s build layer rather than extra language keywords.

## Formal Specification

### Reading Map

| Document | Core responsibilities |
|---|---|
| [Packages and Umbrella](packages-and-umbrella.md) | Package identity, dependencies, default root files (`src/main.fl`, `src/lib.fl`), umbrella members, and `luna` single-binary CLI responsibilities |
| [Modules and Sources](modules-and-sources.md) | File/directory-to-module mapping, `mod.fl`, source discovery, module `.config` attributes, and name conflicts |
| [Scope, Paths, and Shadowing](scope-and-paths.md) | Unified namespace (types, values, modules, labels), relative `.` parent paths in `use`, lookup order, and sequential shadowing |
| [Visibility](visibility.md) | Three-tier access model (default package-visible, `private`, `pub`), path traversal checks, and re-export permission bounds |
| [Imports and Re-exports](imports-and-reexports.md) | Single, grouped, aliased, and glob imports; explicit public re-exports (`E4015`); origin-identity deduplication; ambiguity and cycles |
| [Builtin Packages and Name Entry Points](builtin-packages.md) | The six builtin packages (`builtin`, `meta`, `std`, `build`, `attrs`, `verification`), preludes, `math`, attribute lookup, and `build` context |
| [Configuration, Scripts, and Builds](configuration-and-scripts.md) | Comptime `package.fl` configuration, macro preparation, generated sources, build dependency scheduling, and invalidation |

### Four Distinct Structural Relationships

Flurry keeps four foundational relationships strictly separated so that none can silently stand in for another:

| Relationship | What it determines | What it does **not** imply |
|---|---|---|
| **Source discovery** | Which `.fl` files and directories enter the current compilation's source set | Discovering a build script does not execute it; discovering a file does not evaluate unrelated `comptime` bodies or run tests |
| **Module containment** | Which container owns a declaration and how lexical/path lookup navigates containers | Being lexically visible via parent lookup does not make a name a member of an inner module |
| **Package dependency** | Which external packages' public interfaces and implementations enter the current build world | Belonging to the same umbrella does not create an implicit dependency or grant package-internal visibility |
| **Build dependency** | Which preparation tasks (macros, code generation, host tools) must deliver validated artifacts before a consumer step begins | Static name-resolution cycles between modules do not authorize execution cycles in build preparation |

```mermaid
flowchart TD
    U["Umbrella"] --> A["Application Package"]
    U --> L["Library Package"]
    A -->|"Explicit dependency"| L
    A --> AR["Package Root & Module Tree"]
    L --> LR["Package Root & Module Tree"]
    LR --> I["Public Declarations & Re-exports"]
    I -->|"Name binding (use)"| AR
```

### How the Seven Layers Interact During a Build

To understand how Flurry turns a directory of `.fl` files into a type-checked executable or library, trace a single build instance through its seven organizational layers:

1. **Umbrella & Package Selection (`packages-and-umbrella.md`)**: `luna` selects the target package(s), resolves their explicit dependency graph, and binds each package's build instance configuration—keeping umbrella siblings isolated unless explicitly depended upon.
2. **Build Preparation & Scripts (`configuration-and-scripts.md`)**: Any construction macros (`@define_macro1`/`@define_macro2`) or source-generation tasks required by the selected target run before consumer parsing begins.
3. **Source Discovery & Module Tree (`modules-and-sources.md`)**: `luna` snapshots each configured source root (`src/` plus registered generated roots), binds the root file (`src/main.fl` or `src/lib.fl`) directly to the package root, and reserves file and directory module slots with strict conflict checking.
4. **Builtin Preludes (`builtin-packages.md`)**: The five default preludes (`builtin`, `meta`, `build`, `attrs`, `verification`, excluding each provider itself) attach to the package root as ordinary glob sources; `std.prelude.*` remains opt-in.
5. **Unified Scope & Path Anchoring (`scope-and-paths.md`)**: Identifiers resolve inside a single unified namespace (types, values, modules, labels) from innermost lexical scope outward, while leading dots in `use` navigate parent static containers strictly.
6. **Three-Tier Visibility (`visibility.md`)**: Every traversed path segment and every `use`/`pub use` binding is checked against default package-internal visibility, `private` (module + descendants), and `pub` (global)—never widening an original declaration's own permission.
7. **Imports, Explicit Re-exports, and Coherence (`imports-and-reexports.md`)**: Local globs resolve via origin-identity deduplication, public re-exports are closed explicitly (forbidding `pub use ...*` with `E4015`), and canonical original package ownership feeds directly into trait coherence.

### Declaration Identity Preservation

Imports and re-exports never synthesize new nominal definitions:

- Importing a declaration with `use`, renaming it with `as`, or exposing it through `pub use` always preserves the **original declaration identity** and its **defining package**.
- Downstream packages that reach a type or trait through a facade package's re-export still see it as belonging to the package that originally defined it.
- [Implementation Ownership and Coherence](../traits/coherence.md) and orphan rules inspect this original defining package—re-exporting an external type never grants local ownership to write restricted trait implementations for it.

## Common Examples

### Exposing a Public Entry Point Within a Single File

```flurry
use std.prelude.*;

private mod implementation {
    pub fn answer() -> u32 {
        42u32
    }
}

pub use implementation.answer;

fn main() {
    println("{}", answer());
}
```

This prints `42`. The current package exports `answer` directly at the package root while keeping the `implementation` module private. External callers import `answer` without needing access to `implementation`. Meanwhile, `use std.prelude.*;` is a non-public local glob import—it brings conveniences such as `println` into internal scope without exposing them as public exports of the package.

### Splitting Implementation Across Multiple Source Files

Directory layout:

```text
src/
├── main.fl
└── arithmetic.fl
```

`src/arithmetic.fl`:

```flurry
fn twice(value: u32) -> u32 {
    value * 2u32
}
```

`src/main.fl`:

```flurry
use std.prelude.*;
use arithmetic.twice;

fn main() {
    println("{}", twice(21u32));
}
```

This prints `42`. Both the file module `arithmetic` and its function `twice` have default **package-internal visibility**, so `main.fl` can collaborate with `arithmetic.fl` without marking internal helpers `pub`. Directory scanning registers `arithmetic` in the package's module tree automatically; `use arithmetic.twice;` merely creates a local binding for the short name `twice`.

### Organizing a Multi-Module Library with a Clean Public Facade

A typical Flurry library package keeps its internal modules at default package-internal visibility (or `private`) and exposes a curated, stable public API at `src/lib.fl`:

```text
my_codec/
├── package.fl
└── src/
    ├── lib.fl
    └── wire/
        ├── mod.fl
        ├── frame.fl
        └── checksum.fl
```

`src/wire/checksum.fl` (internal helper, default package-visible):

```flurry
fn crc_byte(acc: u32, byte: u8) -> u32 {
    acc + byte.as(u32)
}
```

`src/wire/frame.fl` (public type collaborating with package-internal sibling):

```flurry
use .checksum.crc_byte;

pub struct Frame {
    pub tag: u8,
    pub payload: u8,
}

impl Frame {
    pub fn digest(*self) -> u32 {
        let step1 = crc_byte(0u32, self.tag.*);
        crc_byte(step1, self.payload.*)
    }
}
```

`src/wire/mod.fl` (explicit public re-export at directory module level):

```flurry
pub use frame.Frame;
```

`src/lib.fl` (explicit public package root):

```flurry
pub use wire.Frame;
```

Key properties demonstrated by this layout:

- `frame.fl` calls `checksum.crc_byte` via `use .checksum.crc_byte;` without making `crc_byte` public, because unmarked declarations default to package-internal visibility.
- `wire/mod.fl` and `lib.fl` each re-export `Frame` explicitly; downstream packages import `my_codec.Frame` without ever knowing or traversing the internal `wire.frame` or `wire.checksum` modules.
- Attempting `pub use wire.*;` in `src/lib.fl` is rejected with `E4015` because public export sets must close explicitly.
- Regardless of whether code writes `my_codec.Frame` or `my_codec.wire.Frame`, both denote the exact same nominal type owned by `my_codec`.

### Distinguishing Internal Globs from Public Facade Exports

```flurry
mod detail {
    pub fn public_api() -> u32 {
        10u32
    }

    fn internal_helper() -> u32 {
        5u32
    }
}

-- Allowed: explicit public re-export of a `pub` item.
pub use detail.public_api;

-- Rejected (E4015): public glob re-export is forbidden.
-- pub use detail.*;

-- Rejected: cannot widen package-internal `internal_helper` to `pub`.
-- pub use detail.internal_helper;
```

This illustrates the core organization rule: internal convenience uses default visibility and local globs, whereas public package surfaces are always explicit and bounded by each original declaration's own visibility.

## Key Differences from Rust, Zig, C, and C++

| Language | Comparable mechanisms and key distinctions |
|---|---|
| **Rust** | Modules, `use`, and `pub use` provide analogous organization, binding, and re-exporting. Flurry differs in defaulting unmarked declarations to package-visible (rather than module-private), discovering file/directory modules automatically from configured source roots, and unifying types, values, modules, and labels into a single namespace. See [Rust Visibility and Privacy](https://doc.rust-lang.org/reference/visibility-and-privacy.html) and [Rust Namespaces](https://doc.rust-lang.org/reference/names/namespaces.html). |
| **Zig** | `@import` imports a file as a container struct value and `build.zig` wires modules explicitly. Flurry constructs file and directory modules from the selected source roots first and resolves `use` declarations against that module tree. See [Zig `@import`](https://ziglang.org/documentation/master/#import). |
| **C** | C lacks a package-scoped module system; interfaces are shared via textual `#include` headers across translation units and combined by the linker. Flurry's `use` performs semantic name binding rather than source-text inclusion. See [C Header Files](https://gcc.gnu.org/onlinedocs/cpp/Header-Files.html). |
| **C++** | C++ provides namespaces, `using` declarations, and C++20 modules (`export`/`import`). Flurry's package-default visibility, unified namespace, and automatic directory-to-module mapping establish different scoping and encapsulation boundaries. See [C++ `using` declarations](https://eel.is/c++draft/namespace.udecl) and [C++ Module Imports](https://eel.is/c++draft/module.import). |

## Runtime Implementation Design Guide

- **Zero runtime import overhead**: Ordinary `use` and `pub use` declarations perform no runtime initialization work. Only actual runtime function calls, global/static initializations, and generated data exist at runtime.
- **Canonical codegen by original declaration**: Code generation references each item by its canonical original declaration and concrete instantiation identity. Importing a function or type under multiple aliases or re-export paths never duplicates function bodies, global storage, or nominal type descriptors. Any backend code-merging optimization (such as identical code folding) must still preserve nominal type identity and observable program semantics.

### Interaction with Sibling Language Features

Code organization is not an isolated syntactic layer; its invariants directly govern downstream semantic phases:

| Downstream feature | Organization invariant it depends on | Reference |
|---|---|---|
| Trait coherence & orphan rules | Canonical defining package of every nominal type and trait (preserved across `pub use` and `as`) | [Coherence](../traits/coherence.md) |
| `open fn` templates | Package boundary closes dispersed `open fn` definitions; umbrella does not widen it | [Templates](../functions/templates.md) |
| Attribute resolution (`^expr`) | Uses identical unified lexical lookup as expressions; no special priority for `attrs` | [Attributes](../comptime/attribute.md) |
| Construction macros (`@use`) | Macro scripts/packages must build and publish before dependent consumer files parse | [Construction Macros](../macro/construction-macro.md) |
| Incremental caching | Public export sets close in a single pass because `pub use ...*` is forbidden (`E4015`) | [Incremental Architecture](../compilation/incremental-architecture.md) |

### Frontend Pipeline Boundary Diagram

```mermaid
flowchart LR
    Build["luna Build Layer (targets, deps, macros, generated srcs)"] --> Disc["Source Discovery (roles + module slots)"]
    Disc --> Reg["Declaration & Import Registration"]
    Reg --> Res["Unified Name Resolution & Visibility Proof"]
    Res --> Check["Comptime / Type / Coherence Checking"]
    Check --> Lower["Codegen (canonical decl identity)"]
```

### Common Misconceptions Prevented by These Rules

- **"Putting two packages in the same umbrella lets them share internal helpers."** False: umbrella membership is strictly build coordination; cross-package access always requires an explicit dependency and `pub` visibility.
- **"A file in `src/` that nothing imports can contain unfinished invalid syntax."** False: every `.fl` file discovered in the active source set is parsed and checked.
- **"Importing a type via `pub use` lets my package implement foreign traits on it."** False: re-exports preserve original defining-package ownership; use `newtype` for a distinct local nominal type.

## Compiler Implementation Guide

The frontend receives a concrete build instance and its discovered source set from `luna`'s build layer, constructs the module tree, registers declarations and imports, and then executes name resolution, visibility verification, and type checking. Each stage delivers an explicit contract to the next:

1. **Source discovery** delivers each file's engineering role (package root, `mod.fl`, file module, generated source), owning module slot, and directory-structure dependencies.
2. **Name resolution** delivers each resolved name's original declaration identity, local binding entry, and verified access path.
3. **Visibility checking** delivers full source-permission proofs and closed public export sets—never collapsing visibility into a single boolean `is_public` flag.
4. **Comptime checking** preserves the defining package's build instance as the evaluation context; concrete instantiations record their actual configuration dependencies.
5. **Build scheduling** delivers compiled construction macros and registered generated sources as validated artifacts before dependent parsing stages begin.

Name-resolution cycles, comptime-evaluation cycles, and build-preparation cycles are diagnosed independently by their respective subsystems. For the finite worklist propagation algorithm over imports, see [Imports and Re-exports: Compiler Implementation Guide](imports-and-reexports.md#compiler-implementation-guide); for task scheduling and cache invalidation, see [Configuration, Scripts, and Builds: Compiler Implementation Guide](configuration-and-scripts.md#compiler-implementation-guide).
