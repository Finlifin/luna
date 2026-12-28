# Visibility

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/code-organization/visibility.md)

## Overview

Visibility governs which scopes are allowed to access a declaration through a name. Flurry's three-tier model is designed around how real packages are structured: unmarked declarations default to **package-internal visibility** so modules inside the same package can collaborate smoothly without boilerplate annotations, while `pub` explicitly exposes external APIs and `private` confines implementation helpers to a single module subtree.

Separating a declaration's *own* visibility from the visibility of its *containing path* makes encapsulation clean: a library can place `pub` items inside a `private` internal module and selectively re-export them at the package root with `pub use`. Hiding internal module layout and hiding a declaration itself are independent choices.

## Syntax

```text
visibility -> pub | private
visibility_definition -> visibility definition
use_statement -> visibility? use path
configuration -> .id expr
```

A visibility modifier (`pub` or `private`) prefixes a declaration or a `use` statement, with at most one explicit visibility modifier per item. Module-level attributes (including visibility configuration) for file and directory modules are attached via top-level `configuration` items (`.id expr`) inside the file or `mod.fl`; see [Modules and Sources](modules-and-sources.md).

## Formal Specification

### Three Visibility Tiers

| Declaration form | Permitted audience | Typical engineering use |
|---|---|---|
| Unmarked (no modifier) | **Entire defining package** (`Package(p)`) | Default collaboration across modules inside the same package without leaking into external APIs |
| `private` | **Lexical owning module and all descendant submodules** (`Descendants(m)`) | Module-private invariants, internal helpers, and hidden implementation modules |
| `pub` | **Global** (`All`), provided the caller has a legal reachable path | Stable external interfaces exported to dependent packages |

Key semantic boundaries of the three tiers:

1. **Package-default rationale**: Defaulting unmarked items to package-visible removes repetitive internal visibility annotations while still preventing accidental leakage outside the package boundary.
2. **Lexical anchor for `private`**: The owning module `m` of a `private` declaration is the module in which it was lexically defined. Importing a `private` declaration into a descendant submodule never re-anchors or expands its `private` audience to unrelated modules.
3. **Access permission vs. short name**: Package-internal visibility grants *permission* to access a declaration from anywhere in the same package; it does not automatically inject that declaration as an unqualified short name into every module. Reachability via a path (or `use`) and visibility permission are checked separately.

### Access Evaluation Scenarios Matrix

To verify how container visibility, declaration visibility, and re-exports compose in practice, trace six representative caller-target pairs:

| Scenario | Importer / caller | Target path & original declaration | Result | Reason |
|---|---|---|---|---|
| Same-package sibling access | `pkg.worker` | `pkg.limits.default_limit` (unmarked mod, unmarked fn) | **Allowed** | Both `limits` and `default_limit` admit `Package(pkg)` |
| External access to unmarked item | `other_pkg` | `pkg.limits.default_limit` | **Rejected** | `Package(pkg)` excludes `other_pkg` |
| Direct traversal through `private mod` | `other_pkg` | `pkg.backend.Packet` (`private mod backend`, `pub struct Packet`) | **Rejected** | Segment `backend` has audience `Descendants(pkg_root)`, blocking `other_pkg` |
| Access via `pub use` bypassing `private mod` | `other_pkg` | `pkg.Packet` (`pub use backend.Packet;` at `pkg` root) | **Allowed** | `pkg` root accessed `backend.Packet` legally; `pub use` entry and `Packet` origin are both `All` |
| `pub use` of package-internal item | `pkg` root | `pub use backend.Scratch;` (`struct Scratch` unmarked) | **Rejected** | Cannot widen original permission `Package(pkg)` to `All` |
| Descendant importing `private` item then re-exporting via unmarked `use` | `pkg.service.worker` -> `pkg.client` | `service.secret` (`private fn`) imported into `worker`, accessed by `client` | **Rejected** | Original declaration's permission remains `Descendants(service)`; `client` is outside `Descendants(service)` |

### Path Traversal vs. Re-exported Entry Points

Flurry distinguishes **direct path traversal** from **access through a verified re-export**:

- **Every segment of a direct path must be accessible**: To evaluate or import a direct path `A.B.C`, the caller must have permission to access `A`, `B`, and `C`. Marking `C` as `pub` never grants permission to traverse through an inaccessible `private mod B` (or a package-internal `mod B` from outside the package).
- **Re-exports create fresh verified entry points**: When a module writes `pub use backend.Packet;`, the compiler checks that the *importing* scope has permission to walk `backend.Packet`. Once that re-export binding is established, downstream callers accessing `Packet` through the new public entry point do **not** need permission to traverse `backend`.

### Upper Bound on Re-export Visibility

A `use` or `pub use` statement can **narrow** or **preserve** visibility, or bypass an internal container path for a `pub` item, but it can **never widen** the original declaration's own visibility permission:

| Original declaration visibility | `private use` | Unmarked `use` | `pub use` |
|---|---|---|---|
| `pub` | Legal (entry visible in module + descendants) | Legal (entry visible in package) | Legal (entry globally visible; may bypass private/internal containers) |
| Unmarked (package-visible) | Legal (entry visible in module + descendants) | Legal (entry visible in package) | **Statically rejected** — cannot widen package-visible origin to `pub` |
| `private` (in module `m`) | Legal inside `Descendants(m)` | Legal inside `Descendants(m)` (still capped by original `private` permission) | **Statically rejected** — cannot widen `private` origin to `pub` |

Notice how multi-hop aliases interact with this rule:

- If an internal `use backend.Packet as LocalPacket;` (unmarked, package-visible entry) points to an *originally `pub`* declaration `Packet`, a subsequent `pub use LocalPacket;` in the same package is **legal** because the importer can access `LocalPacket` and the *original declaration* (`Packet`) is `pub`.
- Conversely, chaining arbitrary intermediate aliases (`use backend.Scratch as A; use A as B; pub use B;`) can **never** launder a package-internal or `private` original declaration into a `pub` export.

Every import and binding access therefore checks three distinct questions:

1. Can the **importer** traverse every segment of the written source path?
2. What is the **binding's audience** (determined by `pub`, unmarked, or `private` on the `use`)?
3. Does the **original declaration's own permission** permit delivery to that audience?

Finally, when a declaration is reachable through multiple entry points:

- One inaccessible entry point never revokes another valid public entry point to the same declaration.
- Origin-identity deduplication never turns an inaccessible path into a legal one—every accepted access must be supported by at least one path whose own binding audience and original declaration permission both admit the caller.

## Common Examples

### Default Package-Internal Collaboration

```flurry
use std.prelude.*;

mod limits {
    fn default_limit() -> u32 {
        64u32
    }
}

mod worker {
    fn run() {
        println("{}", limits.default_limit());
    }
}

fn main() {
    worker.run();
}
```

This prints `64`. Neither `limits`, `default_limit`, nor `worker` needs `pub` to collaborate inside the same package, yet none of them leaks into the package's public interface.

### `private` Items Are Visible to Descendant Submodules

```flurry
mod service {
    private fn secret_limit() -> u32 {
        8u32
    }

    mod worker {
        fn limit() -> u32 {
            secret_limit()
        }
    }

    fn limit() -> u32 {
        worker.limit()
    }
}
```

Inside `service.worker`, lexical parent lookup resolves `secret_limit`, and visibility checking succeeds because `service.worker` is a descendant of `service`. A sibling module, however, is statically rejected:

```flurry
-- Rejected: `client` is not `service` or a descendant of `service`.
mod client {
    use .service.secret_limit;
}
```

### Hiding Implementation Paths While Preserving Public Entry Points

Library package `transport` (`src/lib.fl`):

```flurry
private mod backend {
    pub struct Packet {}

    pub fn protocol_version() -> u32 {
        1u32
    }
}

pub use backend.{Packet, protocol_version};
```

Dependent consumer package:

```flurry
use std.prelude.*;
use transport.{Packet, protocol_version};

fn main() {
    let packet = Packet {};
    let _ = packet;
    println("{}", protocol_version());
}
```

This prints `1`. The package root of `transport` can access `private mod backend` and explicitly re-exports `Packet` and `protocol_version`, both of which are originally `pub`. External callers import `transport.Packet` and `transport.protocol_version` cleanly, while direct access to `transport.backend` (or `transport.backend.Packet`) is statically rejected.

### Narrowing Visibility with `private use`

Sometimes a module wants a short local alias for an internal or external declaration without exposing that alias even to sibling modules in the same package. `private use` confines the binding strictly to the enclosing module and its descendants:

```flurry
mod catalog {
    pub fn lookup_code() -> u32 {
        404u32
    }
}

mod handler {
    private use .catalog.lookup_code as internal_code;

    mod sub {
        fn read() -> u32 {
            internal_code()
        }
    }

    pub fn status() -> u32 {
        sub.read()
    }
}

-- Rejected: `internal_code` is a `private use` binding inside `handler`,
-- so sibling module `outsider` cannot import `handler.internal_code`.
mod outsider {
    use .handler.internal_code;
}
```

`handler.sub` can call `internal_code()` because `sub` is a descendant of `handler`, while `outsider` is rejected because `private use` restricts the binding's audience to `Descendants(handler)`.

### `private` Origin Cannot Escape Through a Descendant's Unmarked `use`

Even though a descendant submodule can legally access and import a `private` item from its ancestor module, creating an unmarked `use` inside that descendant never widens the original declaration's `private` audience to modules outside the ancestor's subtree:

```flurry
mod vault {
    private fn master_key() -> u32 {
        777u32
    }

    mod inner {
        -- Legal: `inner` is a descendant of `vault`.
        use .master_key as key_alias;

        fn use_key() -> u32 {
            key_alias()
        }
    }
}

-- Rejected: even though `vault.inner.key_alias` is an unmarked `use`,
-- the original declaration `vault.master_key` has permission `Descendants(vault)`,
-- which excludes sibling module `external_audit`.
mod external_audit {
    use .vault.inner.key_alias;
}
```

This demonstrates why `check_binding_access(user, binding)` always verifies **both** `user in binding.audience` and `user in binding.origin.declaration_audience`.

### Struct Fields and Associated Methods Obey the Same Three Tiers

The same three-tier visibility model applies to struct fields and `impl` items inside a package:

```flurry
pub struct Connection {
    pub host: str,
    port: u16,
    private raw_fd: i32,
}

impl Connection {
    pub fn endpoint_host(*self) -> str {
        self.host.*
    }

    fn internal_port(*self) -> u16 {
        self.port.*
    }

    private fn raw_descriptor(*self) -> i32 {
        self.raw_fd.*
    }
}
```

- External dependent packages can read `conn.host` and call `conn.endpoint_host()`.
- Other modules inside the same package can also access `conn.port` and `conn.internal_port()`.
- Only the module defining `Connection` and its descendant submodules can access `conn.raw_fd` and `conn.raw_descriptor()`.

### Multiple Entry Points: One Blocked Path Never Invalidates a Legal Public Path

```flurry
-- Library package `net`:
private mod raw {
    pub struct Socket {}
}

pub use raw.Socket;
```

In a dependent package `app`:

```flurry
-- Legal: uses the verified public entry point `net.Socket`.
use net.Socket;

-- Rejected: directly traverses `private mod raw` even though `Socket` is also reachable via `net.Socket`.
-- use net.raw.Socket;
```

Each path is judged independently: failing to traverse `net.raw.Socket` never revokes `net.Socket`, and having a legal `net.Socket` entry never makes `net.raw.Socket` legal.

### Multi-Hop Alias of a `pub` Item vs. Rejected Widening of a Non-`pub` Item

```flurry
private mod backend {
    pub struct PublicFrame {}
    struct Scratch {}
}

-- Legal: intermediate package-visible alias to an originally `pub` declaration,
-- then explicitly re-exported as `pub`.
use backend.PublicFrame as FrameAlias;
pub use FrameAlias as WireFrame;

-- Rejected: `Scratch` is only package-visible; aliasing it cannot widen its original permission.
use backend.Scratch as Workspace;
pub use Workspace as PublicWorkspace;
```

`pub use FrameAlias as WireFrame;` succeeds because `PublicFrame`'s original declaration is `pub` and the package root can access `FrameAlias`. `pub use Workspace as PublicWorkspace;` is statically rejected because `Scratch`'s original declaration permits only package-internal access, regardless of how many aliases sit in between.

## Key Differences from Rust, Zig, C, and C++

- **Rust**: Rust defaults declarations to module-private and provides `pub(crate)`, `pub(super)`, and `pub(in path)` to widen access. Flurry defaults to package-visible and uses `private` to narrow to a module and its descendants. Both languages support re-exporting `pub` items out of private implementation modules via `pub use`. See [Rust Visibility and Privacy](https://doc.rust-lang.org/reference/visibility-and-privacy.html).
- **Zig**: Zig uses `pub` for cross-file container member access without a separate built-in package-default tier distinct from file-private. See [Zig `@import`](https://ziglang.org/documentation/master/#import).
- **C and C++**: C file-scope `static` controls internal linkage at the translation-unit level, C++ `private`/`protected`/`public` controls class member access, and C++20 module `export` controls exported module interface declarations—none corresponds directly to Flurry's three-tier package/module visibility model. See [C11 §6.2.2](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf), [C++ Member Access](https://eel.is/c++draft/class.access), and [C++ Module Export](https://eel.is/c++draft/module.interface).

## Runtime Implementation Design Guide

- **Zero runtime access tokens**: Visibility is enforced entirely at compile time and requires no runtime permission checks or capability tokens on calls or field accesses.
- **Linker visibility is not language visibility**: Backend object-file symbol visibility (hidden, internal, default), LTO inlining, dead-code elimination, or retaining internal symbols for debuggers are purely codegen decisions and never define or override source-level visibility rules.
- **Single runtime entity across entry points**: Accessing a function, static, or type through a `pub use` facade points to the exact same runtime entity and nominal type descriptor as accessing it internally—never duplicating static state or minting a separate type to conceal the source module path.

### Visibility Decision Flowchart

```mermaid
flowchart TD
    Import["Import: vis use source_path (at importer)"] --> Walk["Resolve & verify EVERY segment of source_path for importer"]
    Walk -->|"Blocked segment"| ErrSeg["Error: inaccessible intermediate or target segment"]
    Walk -->|"All segments allowed"| Widen{"vis == pub AND origin.visibility != pub?"}
    Widen -->|"Yes"| ErrWiden["Error: pub use cannot widen non-pub original declaration"]
    Widen -->|"No"| Create["Create Binding(origin, audience = vis.domain(importer), source_proof)"]
    Create --> Access["Later access by caller `user` via new Binding"]
    Access --> CheckUser{"user in binding.audience AND user in origin.declaration_audience?"}
    CheckUser -->|"Yes"| Allow["Access Allowed (original hidden path NOT re-checked)"]
    CheckUser -->|"No"| ErrAcc["Error: caller outside binding or origin permission domain"]
```

### Permission Domain Representation

| Visibility modifier | Domain value | Membership test `user in domain` |
|---|---|---|
| `pub` | `All` | Always `true` |
| Unmarked (default) | `Package(p)` | `user.package_id == p` |
| `private` (in module `m`) | `Descendants(m)` | `user.package_id == m.package_id` and `m` is an ancestor of (or equal to) `user.module_id` (checked in $O(1)$ via Euler entry/exit intervals) |

### Diagnostic Taxonomy for Visibility Failures

When visibility verification rejects a path or import, the compiler distinguishes four specific root causes:

| Diagnostic case | Trigger | What the error reports |
|---|---|---|
| Blocked intermediate segment | Direct traversal `A.B.C` where `B` is inaccessible to the caller | The exact blocking container `B`, its visibility domain, and the caller's location |
| Blocked target declaration | Target `C` has `Package(p)` or `Descendants(m)` excluding the caller | Target declaration's span, its visibility domain, and suggesting a legal `pub use` if applicable |
| Illegal widening via `pub use` | `pub use path;` targeting an origin whose declaration visibility is not `pub` | Both the `pub use` site and the original declaration's non-`pub` definition |
| Illegal `private` leak across subtree | Accessing a `private` origin through an intermediate unmarked `use` from outside `Descendants(m)` | The original `private` declaration's owning module `m` and why the caller is outside `Descendants(m)` |

## Compiler Implementation Guide

Represent every accessor as `(package_id, lexical_module_id)`, and represent every permission domain using a three-variant algebraic domain:

- `All` (`pub`)
- `Package(p)` (default package-visible in package `p`)
- `Descendants(m)` (`private` in module `m`, including `m` itself; testable in $O(1)$ using Euler-tour entry/exit intervals on the module tree, or by walking parent pointers).

Every name-table binding entry records its owning scope, its binding audience, its canonical original declaration identity, and a proof that the written source path passed step-by-step access checking at the import site:

```text
check_import(importer, source_path, requested_visibility):
    source = resolve_and_check_every_step(importer, source_path)
    if requested_visibility is Public:
        require source.original_declaration.visibility is Public
    return Binding(
        origin = source.origin,
        audience = requested_visibility.domain(importer),
        source_proof = source.access_proof
    )

check_binding_access(user, binding):
    require user in binding.audience
    require user in binding.origin.declaration_audience
```

Critical frontend and caching invariants:

1. **No re-checking of hidden intermediate paths on re-export consumption**: When `user` accesses `binding`, verify `user in binding.audience` and `user in binding.origin.declaration_audience`—do **not** require `user` to re-verify `binding.source_proof` against hidden intermediate modules.
2. **No bypassing source-path checks when creating bindings**: Conversely, `check_import` must verify every intermediate segment of `source_path` for `importer`; knowing the final `origin` identity alone never authorizes skipping an inaccessible container along `source_path`.
3. **Caller-aware cache keys**: Incremental visibility caches must key on `(accessor_context, query)` or store a reusable permission domain proof. A cached `true` result from an internal package caller must never be returned to an external dependent package.
4. **Precise diagnostics**: Access failures must distinguish (a) which exact intermediate or terminal binding blocked traversal from (b) a `pub use` attempting to widen a non-`pub` original declaration, citing the original declaration's location and visibility.
