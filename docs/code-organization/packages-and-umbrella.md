# Packages and Umbrella

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/code-organization/packages-and-umbrella.md)

## Overview

A **package** is Flurry's unit of delivery, ownership, and dependency management. External callers interact with a package exclusively through its public interface, while modules inside the package collaborate freely through default package-internal visibility.

An **umbrella** groups multiple packages under one engineering workspace so they can share build configuration, dependency pinning, and coordinated tasks. Crucially, an umbrella is a build-and-project coordination layer—it never merges member packages into a single private namespace, nor does it alter which package owns a nominal declaration.

## Syntax

```text
use_statement -> visibility? use path
module_def -> mod id { (configuration | definition | statement)* }
```

Package layouts use a `package.fl` manifest file and a default `src/` source root. Configuration logic inside `package.fl` is written in ordinary `comptime` Flurry using the `build` package interface; see [Configuration, Scripts, and Builds](configuration-and-scripts.md).

## Formal Specification

### Core Project Entities and Default Root Files

| Entity | Role in Flurry and `luna` |
|---|---|
| **Package** | Boundary for nominal definition ownership, default package-internal visibility, trait coherence, and public dependency interfaces |
| **Build target** | A concrete requested deliverable (executable, library, test artifact, or task output) together with its selected compilation inputs |
| **Build instance** | A specific context in which a package's source set is compiled under concrete target, configuration, and dependency inputs |
| **Umbrella** | Multi-package project coordinator providing member discovery, shared configuration, and coordinated task scheduling |

Default root-file conventions:

- **Executable packages** default to `src/main.fl` as their package root.
- **Library packages** default to `src/lib.fl` as their package root.
- Declarations written in the selected root file belong **directly to the package root**, not to an extra nested `main` or `lib` submodule.
- The build layer determines the selected root file and source set *before* directory discovery runs. Having another candidate file (such as both `src/main.fl` and `src/lib.fl`) present on disk does not implicitly mint a second package identity; the build target chooses which root applies to a given build instance.

### Boundary Matrix: Package vs. Umbrella vs. Build Instance

| Question | Determined by | Key invariant |
|---|---|---|
| Who may access an unmarked (default-visibility) declaration? | **Package** | Only modules inside the same defining package; umbrella siblings are excluded |
| Which package owns a nominal type for trait coherence / orphan rules? | **Package** (original defining package) | Re-exporting via `pub use` or aliasing via `typealias` never transfers ownership |
| Where does an `open fn` template close its dispersed definitions? | **Package** | Umbrella membership never extends an `open fn` across packages |
| Which `impl` blocks enter type checking for a target? | **Build instance** (selected target + dependency closure) | Unrelated sibling packages in the same umbrella are excluded; included dependencies cannot be hidden by omitting `use` |
| Which `build.mode` / target features does a package's code observe? | **Build instance** | Each package observes its own bound build instance inputs, not an ambient consumer global |
| Who coordinates shared dependencies, build profiles, and multi-package tasks? | **Umbrella** (via `luna`) | Pure engineering coordination; never adds a leading language path segment |

### Dependencies, Umbrella Members, and the Implementation World

1. **Explicit dependencies between umbrella siblings**: When package `A` and package `B` live in the same umbrella, `A` can import from `B` **only** if `A` explicitly declares a dependency on `B`. Sitting side by side inside an umbrella directory grants neither name access, nor package-internal visibility, nor trait-implementation ownership.
2. **No merged module trees or umbrella path segment**: Sharing configuration in an umbrella does not require every member package to build in isolation outside the umbrella, nor does it merge member module trees. The umbrella name itself does **not** become an extra leading segment in Flurry `use` paths.
3. **Closed implementation world per build**: The set of trait implementations participating in type checking and coherence is determined strictly by the current build's legal dependency graph and static scopes:
   - Building a single member package does not drag in unrelated `impl` blocks from sibling umbrella members that are not in its dependency closure.
   - Conversely, once a dependency enters the build's implementation world, conflicting implementations inside that world cannot be hidden simply by deleting `use` statements.

### Nominal Declaration Identity and Package Boundaries

- **Re-exports never transfer ownership**: Re-exporting a struct, enum, trait, or function via `pub use` preserves its original defining package. A downstream package cannot gain local nominal ownership—or bypass orphan/coherence rules—by importing or aliasing an external type locally. When a genuinely distinct local nominal type is required, use `newtype` rather than a `use` alias or `typealias` (see [Newtype and Typealias](../type/user-defined-types/newtype-and-typealias.md)).
- **Package-closed `open fn`**: Dispersed definitions of `open fn` templates close at the **package** boundary (see [Templates and Open Functions](../functions/templates.md)). Placing two packages in the same umbrella does **not** widen an `open fn`'s definition boundary across packages.

### Explicit Dependency Graph vs. Umbrella Layout

```mermaid
flowchart TD
    subgraph Umbrella["Umbrella Workspace (Build Coordination Only)"]
        App["package: app"]
        Core["package: core"]
        Tools["package: tools"]
    end
    App -->|"Explicit dep in package.fl"| Core
    Tools -.->|"No dep edge from app -> NOT visible to app"| App
```

When `luna` builds `app`:
1. `core` enters `app`'s dependency closure and implementation world; `app` may import `core`'s `pub` exports.
2. `tools` does **not** enter `app`'s dependency closure; `app` cannot import `tools`, and `tools`'s `impl` blocks do not affect `app`'s build.
3. Neither `core` nor `app` exposes unmarked package-internal declarations to the other.

### Single-Binary CLI (`luna`) Responsibilities

`luna` is the unified single-binary CLI for Flurry, combining language compilation/checking with package, umbrella, dependency, target, caching, and artifact management:

- `luna`'s build layer resolves package identities, dependency graphs, targets, configuration inputs, and preparation tasks, then hands validated build instances into the compiler pipeline.
- Flurry does **not** maintain a separate standalone package-manager binary (no separate `anar` tool).
- **Host vs. target separation**: Running configuration evaluation or build scripts on the host machine never implies that the compiled program targets the host machine. Host execution environment metadata and target artifact metadata are tracked independently.

## Common Examples

### Application and Library Inside One Umbrella

In this workspace layout, `editor` explicitly depends on `model` in its `package.fl` (directory names merely reflect project layout):

```text
workspace/
├── editor/
│   ├── package.fl
│   └── src/
│       └── main.fl
└── model/
    ├── package.fl
    └── src/
        └── lib.fl
```

`model/src/lib.fl`:

```flurry
pub fn default_limit() -> u32 {
    64u32
}

fn internal_limit() -> u32 {
    8u32
}
```

`editor/src/main.fl`:

```flurry
use std.prelude.*;
use model.default_limit;

fn main() {
    println("{}", default_limit());
}
```

This prints `64`. `editor` accesses `model.default_limit` through its explicit dependency on `model`. Attempting to write `use model.internal_limit;` in `editor/src/main.fl` is statically rejected—sharing an umbrella never opens `model`'s default package-internal declarations to `editor`.

### Re-exported Types Retain Their Original Package Identity

Library package `protocol`:

```flurry
pub struct Packet {}
```

Facade package `facade` (which depends on `protocol`):

```flurry
pub use protocol.Packet;
```

Consumer package (which depends on both `protocol` and `facade`):

```flurry
use protocol.Packet as OriginalPacket;
use facade.Packet as PublicPacket;

comptime {
    assumes OriginalPacket == PublicPacket;
}
```

`OriginalPacket` and `PublicPacket` denote the exact same nominal type owned by `protocol`. Re-exporting `Packet` from `facade` creates a convenient public access path, not a second type or a transfer of defining-package ownership to `facade`.

### Executable + Library Coexistence Within One Package

A package directory may contain both `src/lib.fl` and `src/main.fl` when its `package.fl` defines both a library target and an executable target:

```text
my_tool/
├── package.fl
└── src/
    ├── lib.fl
    ├── main.fl
    └── core/
        └── engine.fl
```

How `luna` interprets each target:

1. **Building the library target**: Selects `src/lib.fl` as the package root. Declarations in `src/lib.fl` live directly at the package root, and `src/core/engine.fl` becomes module `core.engine`.
2. **Building the executable target**: Selects `src/main.fl` as the package root for the executable build instance. `src/main.fl`'s declarations live at that target's root rather than under a `main` submodule.
3. **No accidental second package**: Merely placing an extra file named `lib.fl` or `main.fl` on disk never silently creates a second package identity; `package.fl` and the chosen build target determine the active root and source set before discovery runs.

### Implementation World Closure Example

Suppose an umbrella contains three packages: `app`, `net`, and `experimental_ext`, where `app` depends on `net` but does **not** depend on `experimental_ext`:

```text
umbrella/
├── app/             (depends on: net)
├── net/             (defines: pub trait Wire, pub struct Frame)
└── experimental_ext/ (depends on: net; defines extra impls or tools)
```

- When compiling `app`, the implementation world contains only `app`, `net`, and their transitive dependencies (plus builtin packages). Any declarations or implementations inside `experimental_ext` are completely outside `app`'s world.
- Conversely, if `app` *does* depend on `net` and `net` defines an `impl Wire for Frame`, that `impl` is part of `app`'s implementation world even if `app/src/main.fl` never writes `use net.Wire;`—removing a `use` statement never hides a real coherence conflict inside the dependency closure.

### `open fn` Closure at the Package Boundary

Because `open fn` dispersed template definitions close at the **package** boundary rather than across an entire umbrella:

- All branches/specializations of an `open fn` defined inside package `model` must live inside `model`'s own modules.
- Placing a sibling package `editor` in the same umbrella does **not** allow `editor` to add new dispersed branches to an `open fn` owned by `model`.
- Similarly, each package's `open fn` set is fixed before downstream consumers invoke it, preserving modular compilation and incremental caching across package boundaries (see [Templates and Open Functions](../functions/templates.md)).

### Creating a Distinct Local Nominal Type (`newtype`) vs. Re-exporting (`pub use`)

When a downstream package wants local nominal ownership (for example, to define its own trait implementations without violating coherence), it defines a `newtype` wrapping the external type instead of merely re-exporting it:

```flurry
-- In package `facade` (which depends on `protocol`):
use protocol.Packet;

-- Re-export: keeps `protocol` as defining package; `facade` does NOT own `Packet`.
pub use protocol.Packet as SharedPacket;

-- Distinct nominal wrapper: `LocalPacket` IS owned by `facade`.
pub newtype LocalPacket = Packet;

fn wrap(p: Packet) -> LocalPacket {
    p.as(LocalPacket)
}
```

Here `SharedPacket == protocol.Packet` (same nominal identity), whereas `LocalPacket` is a brand-new nominal type owned by `facade` and constructed explicitly with `.as(LocalPacket)`.

### Rejected Cross-Package Boundaries

```flurry
-- Inside package `editor`, which depends on `model`:

-- Rejected 1: `internal_limit` has default package-internal visibility in `model`.
-- use model.internal_limit;

-- Rejected 2: `editor` cannot refer to an umbrella name as a path prefix.
-- use workspace.model.default_limit;

-- Rejected 3: `editor` cannot access a sibling package `tools` without an explicit dependency,
-- even though `tools/` lives in the same umbrella directory.
-- use tools.helper;
```

Each rejection enforces a distinct boundary: package encapsulation, absence of umbrella path prefixes, and explicit dependency declarations.

### Host vs. Target Separation Across Build Instances

When cross-compiling `editor` on an x86_64 Linux workstation for an AArch64 target:

- `editor/package.fl` and any build scripts execute on the **host** environment (x86_64 Linux).
- The compiled `editor` build instance records AArch64 as its **target** environment (`build.target`), while keeping host execution properties strictly separate.
- If `editor` depends on `model`, `model` compiles under its own bound build instance for that target, and any `build.*` constants inside `model` reflect `model`'s bound build inputs.

### Package Identity and Build Instance Summary

```mermaid
flowchart LR
    Manifest["package.fl (comptime config)"] --> BuildInst["Build Instance (pkg_id + target + features + deps)"]
    BuildInst --> RootSel["Select Root (src/main.fl or src/lib.fl)"]
    RootSel --> ModTree["Module Tree & Package-Default Visibility"]
    BuildInst --> ImplWorld["Closed Implementation World (for coherence & trait resolution)"]
    ModTree --> Artifacts["Linked Target Artifact (canonical decl symbols)"]
    ImplWorld --> Artifacts
```

### Diagnostic Classification Checklist

When resolving package graphs and cross-package accesses, `luna` separates four distinct error classes so developers immediately see the true root cause:

1. **Missing package dependency**: Source code references a package name not declared in the current package's dependency table (even if a directory with that name exists in the same umbrella).
2. **Visibility violation**: The dependency exists and the target declaration exists, but its visibility is package-internal or `private` in the dependency package.
3. **Coherence / orphan violation**: A package attempts to implement a foreign trait for a foreign type (including one imported via a local `use` alias or `pub use` re-export).
4. **Root / target ambiguity**: A build invocation does not specify which root target applies when multiple build targets exist in a package manifest.

## Key Differences from Rust, Zig, C, and C++

- **Cargo workspaces (Rust)**: Cargo workspaces coordinate multiple packages with shared lockfiles and settings; Flurry's umbrella plays a similar coordination role while keeping nominal ownership, default package visibility, and `open fn` closure strictly bounded per package. See [Cargo Workspaces](https://doc.rust-lang.org/cargo/reference/workspaces.html).
- **Zig build graphs**: Zig's build system connects modules and compilation artifacts programmatically; Flurry additionally uses the package boundary to define nominal ownership and default package-internal access scope. See [Zig Build System](https://ziglang.org/learn/build-system/).
- **C and C++**: C translation units and headers, C++ namespaces and modules, and multi-target CMake builds do not directly equate to Flurry packages and umbrellas—linking multiple CMake targets in one build tree does not establish Flurry-style package-internal visibility or coherence ownership. See [C Header Files](https://gcc.gnu.org/onlinedocs/cpp/Header-Files.html), [C++ Module Imports](https://eel.is/c++draft/module.import), and [CMake Custom Commands](https://cmake.org/cmake/help/latest/command/add_custom_command.html).

## Runtime Implementation Design Guide

- **No runtime umbrella object**: Umbrella membership is purely a build-time organizational relationship and creates no runtime metadata or initialization code. Package dependencies appear at runtime solely as the actual compiled code, static data, and link dependencies referenced by the final target.
- **Identity-preserving linking and caching**: Linker symbols and instance caches must track both canonical declaration identity and build-instance inputs:
  - Two packages re-exporting the same original declaration share one canonical runtime definition and storage—never duplicated per re-export path.
  - Conversely, two distinct nominal types from different packages (or different definitions) must never be conflated into one language type merely because they share the same source name and memory layout.

## Compiler Implementation Guide

`luna`'s build layer delivers to the compiler frontend a structured build-instance descriptor containing: package identity, selected root file, complete source set, resolved legal dependency interfaces, and build configuration environment. Implementation proceeds across five invariants:

1. **Target-scoped package collection**: Gather only the packages and preparation tasks reachable from the selected build target(s); never merge all umbrella members into a single flat scope.
2. **Canonical origin tracking**: Tag every original declaration with its defining package and module identity, recording re-exports strictly as import edges referencing that origin.
3. **Separate visibility from ownership**: Check access permissions and trait-implementation coherence independently—being able to *name* a type via a public path never authorizes defining orphan implementations for it.
4. **Uniform checks on generated definitions**: Subject code produced by build scripts or macros to the exact same package visibility, linear phase rules, and global coherence verification as handwritten sources.
5. **Minimal dependency-driven cache keys**: Record only the configuration values and dependency outputs actually consumed by each build instance.

For a validated dependency graph with $P$ packages and $E$ dependency edges, collecting the reachable package subgraph runs in $O(P + E)$ time (with configuration evaluation, version/graph resolution, and semantic checking accounted separately). Missing dependencies, illegal visibility accesses, and declaration conflicts must each produce distinct, actionable diagnostics rather than collapsing into a generic "package not found" error.
