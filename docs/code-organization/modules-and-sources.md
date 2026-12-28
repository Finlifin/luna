# Modules and Sources

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/code-organization/modules-and-sources.md)

## Overview

In Flurry, the module tree of a package mirrors its filesystem layout directly: an ordinary `.fl` source file defines a file module, and a directory defines a directory module. Adding a `.fl` file under a configured source root automatically brings it into the package's source set without maintaining a manual list of `mod foo;` declarations in parent files.

Module bodies organize declarations, imports, and module-level `.config` attributes, while child module discovery is driven deterministically by directory snapshots from the build layer.

## Syntax

```text
module_def -> mod id { (configuration | definition | statement)* }
filescope -> (configuration | definition | statement)*
configuration -> .id expr
```

Attributes (`^expr`) and prefix visibility modifiers (`pub`, `private`) follow [Attributes](../comptime/attribute.md) and [Visibility](visibility.md). Every ordinary `.fl` source file is parsed as a `filescope`, which forms the body of its corresponding file or directory module.

## Formal Specification

### Source Set and File Roles

1. **Recursive scanning of `src/`**: By default, `luna` recursively scans the package's `src/` directory. Every `.fl` file included in the active source set is parsed and checked as Flurry source code—a syntax error in an unreferenced `.fl` file inside `src/` is **not** silently ignored.
2. **Separation of engineering roles**: `package.fl` manifests, files under `scripts/`, and explicitly registered generated sources are handled according to their dedicated build roles rather than being implicitly mixed into `src/`'s runtime module tree. Additional source roots must be explicitly configured in the build inputs.
3. **Bounded directory snapshots**: A single directory discovery pass operates on a finite snapshot of the source roots; it must never loop unboundedly chasing files continually written by concurrent generation tasks.
4. **Discovery is not execution**: Discovering a `.fl` file registers its module and syntax tree in the compilation, but does **not** automatically evaluate unrelated `comptime` blocks, instantiate every parameterized definition, or execute every `test` block—each construct follows its own semantic checking and execution rules.

### File-to-Module Mapping Rules

| Source item under a source root | Module or body created | Notes |
|---|---|---|
| Selected `src/main.fl` or `src/lib.fl` | **Package root body** | Declarations live directly at the package root, not inside `main` or `lib` |
| Ordinary `name.fl` | File module `name` inside the current directory's module | File body becomes `name`'s body |
| Ordinary `name/` directory | Directory module `name` inside the current directory's module | Valid even without a `mod.fl` file inside `name/` |
| `name/mod.fl` | Body of the enclosing `name` directory module | Does **not** create a `name.mod` submodule |
| Inline `mod name { ... }` | Submodule `name` inside the enclosing module container | Uses the same slot namespace as discovered files and directories |

### File Role Classification Matrix

During discovery, every entry under a package directory falls into exactly one engineering role:

| Path pattern | Assigned role | Automatically enters `src/` module tree? | Checked for Flurry syntax? |
|---|---|---|---|
| `package.fl` | Package manifest (`comptime` configuration) | No | Yes (as manifest) |
| `scripts/*.fl` | Build / task / macro scripts | No (compiled/run only when scheduled by build tasks) | When compiled/scheduled |
| Selected `src/main.fl` or `src/lib.fl` | Package root body | Yes (as package root, not nested `main`/`lib`) | Yes (always) |
| `src/.../name.fl` | File module `name` | Yes | Yes (always, even if unreferenced) |
| `src/.../name/` | Directory module `name` | Yes (even without `mod.fl`) | Recursively scans `.fl` children |
| `src/.../name/mod.fl` | Body of directory module `name` | Yes (attaches to `name`, never creates `name.mod`) | Yes (always) |
| Registered generated `.fl` file | Generated module at assigned target path | Yes (only when explicitly registered by build graph) | Yes (full frontend checks) |

### Conflict and Non-Merging Rules

- **Directory without `mod.fl`**: A subdirectory containing `.fl` files forms a valid directory module even with no `mod.fl` entry file.
- **Same filename in different parents**: Two files with identical stems in different parent directories (for example, `net/util.fl` and `fs/util.fl`) define distinct modules (`net.util` and `fs.util`) and never conflict; conflict checking always keys on `(parent_container, module_name)`.
- **No implicit merging of `name.fl` and `name/`**: Placing both `codec.fl` and `codec/` in the same directory is a static duplicate-module conflict. Flurry never implicitly merges a file module with a same-named sibling directory module.
- **No merging with inline `mod`**: Writing an inline `mod constants { ... }` inside a container that also has a sibling `constants.fl` or `constants/` directory is a static duplicate-module conflict—never resolved by filesystem enumeration order.
- **`mod.fl` attaches to its directory**: `codec/mod.fl` supplies the body for `codec/`; it is *not* a second module competing for the name `codec` or `mod`.

### Module Visibility and `.config` Attributes

- **Default visibility**: Every automatically discovered file module and directory module defaults to **package-internal visibility** (identical to an unadorned `mod name { ... }`).
- **Attaching module configuration**: A top-level `configuration` item (`.id expr`) written inside `foo.fl` attaches to the file module `foo`; one written inside `bar/mod.fl` attaches to the directory module `bar`. To configure visibility or attributes on a directory module that otherwise has no entry file, add a `mod.fl` inside that directory.
- **Member vs. module visibility**: Each configuration key and value is validated against its attribute contract. Marking individual members inside a module `pub` or `private` controls only those members—it does not change the visibility of the enclosing module itself.

### Modules as Type Containers

A `mod` is a non-instantiable container type whose sole purpose is organizing declarations (it has no constructors or runtime values). Unparameterized `mod`, `struct`, `enum`, and `union` containers (those without `where` clauses) form the static container hierarchy that anchors static name resolution. File discovery constructs the static module skeleton only; normalization and instantiation of parameterized definitions remain governed by elaboration and comptime evaluation.

## Common Examples

### A Directory Module Needs No Empty `mod.fl`

Layout:

```text
src/
├── main.fl
└── utility/
    └── checksum.fl
```

`src/utility/checksum.fl`:

```flurry
fn pair_sum(first: u32, second: u32) -> u32 {
    first + second
}
```

`src/main.fl`:

```flurry
use std.prelude.*;
use utility.checksum.pair_sum;

fn main() {
    println("{}", pair_sum(10u32, 20u32));
}
```

This prints `30`. Both `utility` (directory module without `mod.fl`) and `utility.checksum` (file module) exist automatically with default package-internal visibility.

### Using `mod.fl` to Provide a Directory Entry Point

Layout:

```text
src/
├── lib.fl
└── codec/
    ├── mod.fl
    └── text.fl
```

`src/codec/text.fl`:

```flurry
pub fn format_version() -> u32 {
    3u32
}
```

`src/codec/mod.fl`:

```flurry
pub use text.format_version;
```

`src/lib.fl`:

```flurry
pub use codec.format_version;
```

External consumers can import `format_version` directly from the library package root without requiring `codec` or `codec.text` to be publicly exposed. Every re-export layer points to the exact same canonical function `codec.text.format_version`.

### Nested Directory Hierarchies and Same-Named Leaves in Different Parents

Identical filenames under different directories never conflict because every module slot is keyed by `(parent_container, module_name)`:

```text
src/
├── main.fl
├── net/
│   └── codec.fl
└── storage/
    └── codec.fl
```

`src/net/codec.fl`:

```flurry
fn magic() -> u32 {
    101u32
}
```

`src/storage/codec.fl`:

```flurry
fn magic() -> u32 {
    202u32
}
```

`src/main.fl`:

```flurry
use std.prelude.*;
use net.codec.magic as net_magic;
use storage.codec.magic as storage_magic;

fn main() {
    println("{} {}", net_magic(), storage_magic());
}
```

This prints `101 202`. `net.codec` and `storage.codec` are completely independent file modules with no collision.

### Configuring a Directory Module with `mod.fl`

Because a bare directory (`src/internal/`) has no source file of its own to carry top-level `.id expr` configuration items, add `src/internal/mod.fl` whenever you want to attach module-level configuration attributes or group explicit re-exports for that directory:

```text
src/
├── lib.fl
└── internal/
    ├── mod.fl
    └── detail.fl
```

`src/internal/detail.fl`:

```flurry
pub fn version() -> u32 {
    1u32
}
```

`src/internal/mod.fl`:

```flurry
-- Module-level configurations (`.id expr`) written here attach to `internal`.
-- Explicit re-exports organize the directory's public surface:
pub use detail.version;
```

Without `mod.fl`, `internal` still exists as a valid package-internal directory module containing `internal.detail`.

### Interaction Between Inline `mod` Blocks and Discovered Files

An inline `mod` inside a file module or directory `mod.fl` can hold tightly coupled submodules (such as small constant groups or private helper namespaces) without creating additional files, while still sharing the exact same namespace rules as discovered files:

```flurry
-- In `src/codec/mod.fl`:
mod limits {
    const MAX_HEADER: u32 = 64u32;
    const MAX_BODY: u32 = 4096u32;
}

pub fn max_frame_bytes() -> u32 {
    limits.MAX_HEADER + limits.MAX_BODY
}
```

Key boundaries for inline modules inside a directory module:

- Because `limits` is declared inline inside `src/codec/mod.fl`, adding `src/codec/limits.fl` or `src/codec/limits/` in the same directory causes an immediate duplicate-slot conflict.
- Inside `mod limits`, sibling modules in `src/codec/` (for example, `src/codec/text.fl`) are reachable via `use .text.*;` or `use .text.format_version;` because `codec` is the parent static container of `codec.limits`.
- Inline modules may be nested inside other inline modules (`mod outer { mod inner { ... } }`) and may carry `pub` or `private` visibility modifiers directly (`private mod detail { ... }`).

### Modules as Non-Instantiable Static Containers

Although `mod` is a container type in Flurry's type hierarchy, it carries zero runtime instances:

```flurry
mod math_constants {
    const SCALE: u32 = 100u32;
}

-- Legal: projecting a member from a module container.
fn scaled(x: u32) -> u32 {
    x * math_constants.SCALE
}

-- Rejected: modules cannot be instantiated as runtime values.
-- fn bad_mod_value() {
--     let m = math_constants {};
-- }
```

Unparameterized `mod`, `struct`, `enum`, and `union` definitions form the static container skeleton established during discovery and early registration, whereas parameterized type definitions (those with `where` clauses) resolve their instantiated members through elaboration and comptime normalization.

### Inline Modules Inside a File

```flurry
mod constants {
    const HEADER_SIZE: u32 = 8u32;
}

fn header_size() -> u32 {
    constants.HEADER_SIZE
}
```

`constants` is declared inline in the enclosing file module. Adding a sibling `constants.fl` file or `constants/` directory in the same directory immediately triggers a static duplicate-name error; discovery order never picks a winner.

### Rejected Layouts and Conflicts

```text
-- Rejected 1: same-level file module and directory module share a name.
src/
├── lib.fl
├── parser.fl
└── parser/
    └── lexer.fl

-- Rejected 2: inline `mod parser { ... }` in `src/lib.fl` alongside `src/parser.fl`.
-- Both reserve the slot `parser` inside the package root container.
-- Rejected 3: `main.fl` placed inside a nested subdirectory is NOT a second package root;
-- it is simply an ordinary file module `sub.main`.
--
-- src/
-- ├── lib.fl
-- └── sub/
--     └── main.fl   <-- module path is `sub.main`, NOT a package root!
--
-- Rejected 4: unreferenced file with a syntax error inside `src/`.
-- Every `.fl` file in the active source set is parsed; syntax errors in `src/unused.fl`
-- fail compilation rather than being silently ignored.
```

To give a directory module `parser/` its own body while keeping submodules such as `parser/lexer.fl`, place the directory body in `src/parser/mod.fl` instead of a sibling `src/parser.fl`.

### Discovery and Slot-Reservation Flow

```mermaid
flowchart TD
    Root["Build Inputs (selected root + source roots + generated srcs)"] --> Snap["Take finite directory snapshot"]
    Snap --> DirRes["Reserve directory_module slots"]
    DirRes --> FileRole{"Classify each .fl file"}
    FileRole -->|"Selected package root"| AttachRoot["Attach body to package root"]
    FileRole -->|"mod.fl"| AttachDir["Attach body to enclosing directory module"]
    FileRole -->|"Other name.fl"| FileRes["Reserve file_module slot `name`"]
    AttachRoot --> Conflict{"Check duplicate slot reservations (files, dirs, inline mod)"}
    AttachDir --> Conflict
    FileRes --> Conflict
    Conflict -->|"Collision"| Err["Report static duplicate-module conflict"]
    Conflict -->|"Clean"| Parse["Parse all bodies & recurse into subdirectories"]
```

### Incremental Invalidation Scenarios

| Filesystem / build change | Affected cached queries | Required compiler action |
|---|---|---|
| Edit body of `src/a.fl` (no inline `mod` changes) | `a`'s AST/body items | Re-parse `a.fl`; module tree skeleton remains unchanged |
| Create `src/a/` alongside existing `src/a.fl` | Parent directory entry snapshot | Re-run slot reservation; immediately diagnose duplicate `a` conflict |
| Delete `src/a.fl` while `src/a/` exists | Parent directory entry snapshot | Re-run slot reservation; conflict resolves cleanly into directory module `a` |
| Add `src/b/mod.fl` to bare directory `src/b/` | `b`'s directory entry snapshot & body attachment | Attach `mod.fl` as `b`'s body without creating a `b.mod` submodule |
| Generated source task fails after succeeding previously | Generated source set | Invalidate previous generated module; fail compilation rather than reading stale disk file |

## Key Differences from Rust, Zig, C, and C++

- **Rust**: External file modules in Rust are opted in via explicit `mod name;` declarations in parent modules, which locate either `name.rs` or `name/mod.rs`. Flurry automatically discovers files and directories within configured source roots and rejects sibling `name.fl` / `name/` collisions statically. See [Rust Modules](https://doc.rust-lang.org/reference/items/modules.html).
- **Zig**: Zig's `@import("path.zig")` loads a source file on demand as a struct container value. Flurry builds the module tree from source discovery first, then resolves `use` paths against that tree. See [Zig `@import`](https://ziglang.org/documentation/master/#import).
- **C and C++**: C's `#include` pastes header text into each translation unit, and C++ namespaces can be reopened and merged across arbitrary files. Flurry file modules never perform textual inclusion and never implicitly merge two bodies simply because they share a path name. See [C Header Files](https://gcc.gnu.org/onlinedocs/cpp/Header-Files.html) and [C++ Namespaces](https://eel.is/c++draft/namespace.def).

## Runtime Implementation Design Guide

- **Zero runtime module objects**: File and directory modules allocate no runtime containers or lookup tables. Calls and static data accesses targeting declarations inside modules lower directly to the target entity's runtime representation.
- **Single semantic instantiation per file**: Reaching the same file module through multiple `use` paths or re-exports still refers to one single set of declarations. A compiler or runtime must never implement `use` by re-evaluating a source file, which would erroneously duplicate static storage or re-run `comptime` side effects.

## Compiler Implementation Guide

### Deterministic Tree Construction

Module-tree construction receives the selected package root, the configured source roots, and any validated generated-source inputs. It classifies file roles first, reserves slots, and checks conflicts before parsing bodies:

```text
discover(directory, owner):
    entries = snapshot_entries(directory)
    for directory_entry in entries:
        reserve(owner, directory_entry.name, directory_module)
    for source_file in entries:
        if source_file is selected_package_root:
            attach_body(owner, source_file)
        else if source_file is mod.fl:
            attach_body(owner, source_file)
        else:
            reserve(owner, source_file.stem, file_module)
    reject_conflicting_reservations()
    attach_and_parse_bodies()
    recurse_into_registered_directories()
```

Key frontend invariants:

- **Root selection comes from build inputs**: Never treat an arbitrary `main.fl` or `lib.fl` inside a nested subdirectory as a new package root—only the exact file designated by the build instance attaches to the package root.
- **Unified slot reservation**: Inline `mod id { ... }` declarations reserve into the exact same `(owner, name)` slot table as discovered files and directories so collisions are caught deterministically.
- **Preserved syntax diagnostics**: Any parse failure in any discovered file retains its exact source span and fails the build instance's check rather than silently dropping the file.
- **Complexity and order independence**: Using a name-indexed slot table, reserving $F$ files and $D$ directories runs in expected $O(F + D)$ time (file I/O and parsing accounted separately). Module identities are derived from `(package_id, module_path)`, never from filesystem enumeration order indices.

### Incremental Discovery and Invalidation

- **Track structural dependencies, not just file bytes**: Incremental caches must record each scanned directory's entry listing and the role bindings for the package root and `mod.fl`. Creating, deleting, or renaming a file can add or remove module slots or trigger a `name.fl` vs. `name/` conflict even when existing file contents did not change.
- **No stale fallback for failed generation**: If a code-generation task fails, the source set must never fall back to a leftover generated file on disk from a previous run; every generated module in the tree must correspond to a validated output of the current build.
