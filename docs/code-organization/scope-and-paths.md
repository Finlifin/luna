# Scope, Paths, and Shadowing

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/code-organization/scope-and-paths.md)

## Overview

Name resolution in Flurry follows a simple two-step principle: **first resolve a name to one specific binding, then check whether that binding is valid for the current syntactic position.** If a local variable shadows a type name or loop label, type positions and `break`/`continue` statements do not skip past the local variable to hunt for an outer type or label of the same name.

Paths give code explicit control over where resolution starts. Once an initial container is located—either through lexical lookup or through leading-dot parent navigation inside `use`—each subsequent `.id` projection steps strictly through the members of the already-selected container.

## Syntax

```text
path -> id
    | projection_path
    | projection_multi_path
    | projection_all_path
    | super_path
    | path_as_bind
projection_path -> path . id
projection_multi_path -> path . { path* }
projection_all_path -> path . *
super_path -> . path
path_as_bind -> path as id
label -> : id
```

The `path` productions above—specifically `super_path` (leading `.`), grouped `projection_multi_path`, glob `projection_all_path`, and `path_as_bind`—apply to `use` declarations. In ordinary expression position, member access uses `expr.id`, while a leading `.id` is a **symbol literal** (such as `.debug` or `.Missing`), not a parent-container path. The `@` sigil is reserved exclusively for macro syntax (`@use` macro imports are specified in [Construction Macros](../macro/construction-macro.md)).

## Formal Specification

### Unified Namespace

Flurry uses a **single unified namespace** for all ordinary program names—including types, values, functions, modules, and loop labels:

- **No cross-category fallback**: The syntactic context (expression position, type annotation position, `break label` target, or attribute expression `^expr`) validates the *kind* and *type* of whatever binding name resolution selected; it never switches to a separate parallel lookup table to bypass a closer shadowing binding.
- **No static overloading or duplicate declarations**: Within any single static declaration container (module, struct, enum, or union), declaring two items with the same name is a static error. Function overloading by parameter types and duplicate struct fields are not permitted.
- **Lexical shadowing preserves identity**: Nested scopes and sequential `let`/`var` bindings may shadow outer names. Shadowing affects only which binding the short identifier resolves to inside the inner/subsequent scope; it never mutates or invalidates the shadowed declaration's identity or existing references to it.

### Unified Namespace Coverage Table

Every ordinary identifier category resolves through the exact same scope frames:

| Entity category | Example declaration | Shares unified namespace? | Can shadow or be shadowed by another category? |
|---|---|---|---|
| Local variables (`let`/`var`) | `let count = 1u32;` | Yes | Yes — shadows outer functions, types, modules, and labels |
| Functions & `const`/`static` | `fn step() -> u32 { ... }` | Yes | Yes — shadows outer bindings in nested scopes |
| Nominal types (`struct`, `enum`, `union`, `newtype`, `typealias`, `trait`) | `struct Token {}` | Yes | Yes — a local `let Token = ...;` shadows `struct Token` in type positions too |
| Modules (`mod`) | `mod codec { ... }` | Yes | Yes — a local `let codec = ...;` shadows `mod codec` inside that block |
| Loop labels (`:id`) | `while :retry true { ... }` | Yes | Yes — a local `let retry = ...;` shadows `:retry` for `break retry;` |

Note that Flurry is **case-sensitive**, so idiomatic naming conventions (`PascalCase` for types and error variants, `snake_case` for values, functions, modules, and labels, `UPPER_SNAKE_CASE` for constants) naturally prevent accidental collisions without needing multi-namespace fallback rules.

### Lexical Lookup Order

Unqualified identifier lookup walks outward from the innermost enclosing lexical scope to the package root. Within each single scope frame, resolution follows four strict steps:

1. **Explicit items win over globs**: Direct declarations and explicit imports (`use foo.bar;`, `use foo.bar as baz;`) in the current frame take strict precedence over any glob imports (`use other.*;`) in that same frame.
2. **Duplicate explicit bindings conflict**: If two explicit bindings in the same frame refer to *different* original declarations under the same name, that frame has a static duplicate-name error.
3. **Glob aggregation and deduplication**: If no explicit binding exists in the current frame, collect all glob candidates in that frame:
   - Multiple glob paths resolving to the **same original declaration identity** merge cleanly into one unique candidate.
   - Glob paths resolving to **two or more distinct original declarations** produce an ambiguity in that frame.
4. **No outward fallback once a frame matches**: As soon as a frame produces either a unique binding or an ambiguity, lookup **stops**—it never continues outward to replace an inner glob, an inner ambiguity, an inaccessible binding, or a wrong-kind binding with an outer name.

Consequently:

- An **inner glob import** shadows an **outer explicit import** or outer declaration.
- An access-control violation or a kind mismatch (such as resolving a variable where a type or loop label is required) immediately reports that error rather than silently continuing outward in search of a "usable" homonym.
- Exact timing for reporting glob ambiguities (at use site for internal globs vs. at defining package for public exports) is specified in [Imports and Re-exports](imports-and-reexports.md).

### Sequential Bindings (`let` / `var` / `const`)

Inside a sequential block, `let` and `var` introduce bindings in statement order:

1. **Initializer sees the prior environment**: The right-hand initializer of `let x = expr;` is resolved in the environment *before* the new `x` enters scope. Therefore `let value = value + 1u32;` cleanly reads the previous `value` binding and introduces a fresh binding named `value` for subsequent statements.
2. **Shadowing is a new binding, not mutation**: Writing a second `let value = ...;` in the same block allocates a distinct new binding rather than reassigning the old one (whole-value reassignment requires `var` and `value = ...;`).
3. **Independent cleanup obligations**: Losing the short name `value` through shadowing does **not** destroy the earlier binding prematurely. The shadowed binding retains its own lifetime and drop obligation until its owning scope exits, as defined in [Bindings and Lifetimes](../resource-management/bindings.md).

### Path Anchors and Member Projection

| `use` path form | Starting anchor for lookup | Fallback behavior on miss |
|---|---|---|
| Plain leading identifier (`use foo.bar;`) | Innermost lexical scope, walking outward to package root and dependencies | Walks lexical ancestors until first matching frame |
| Leading dot (`use .foo;`) | Parent static container of the current static container | **No ancestor fallback**—searches only direct/exported members of that exact parent container |
| Repeated leading dots (`use ..foo;`, `use ...foo;`) | Steps one static container upward per leading `.` | **No ancestor fallback**—stepping past the package root is a static error |

Key rules for static container navigation:

- **Runtime blocks do not add static container levels**: Function bodies, `if`/`while`/`for` blocks, and closures do not count as static containers for leading-dot navigation.
- **Unparameterized type containers participate**: Non-parameterized `struct`, `enum`, and `union` definitions (those without `where` clauses) participate in the static container hierarchy alongside `mod`.
- **Package root is the ceiling**: Stepping upward past the package root with too many leading dots is a static error; an umbrella never supplies an outer language scope above package roots.
- **Strict member lookup on anchored paths and projections**: Once an anchor container is selected—either via leading dots or via the preceding segments of `a.b.c`—each `.id` step looks **strictly** at the container's own members (its direct declarations and its own `use` entries). A name that happens to be reachable *inside* module `M` via lexical parent lookup (such as `println` imported at the package root) is **not** a member of `M`, so `M.println` fails.
- **Preserved origin on projection**: Once a member is selected, subsequent instantiations preserve that exact declaration origin; full type and value projection rules are detailed in [Member Projection](../type/member-projection.md).

## Common Examples

### Package-Root Imports Are Lexically Visible Inside Submodules, Not Members of Them

```flurry
use std.prelude.*;

mod report {
    fn show() {
        println("ready");
    }
}

fn main() {
    report.show();
}
```

Inside `report.show`, unqualified `println` succeeds by walking outward from `report` to the package root, where `use std.prelude.*;` lives. However, `println` is **not** a member of `report`: writing `report.println("ready")` is rejected because `.println` inspects only `report`'s own members.

### Stepping Upward Through Parent Static Containers with Leading Dots

```flurry
struct RootToken {}

mod codec {
    struct LocalToken {}

    mod decoder {
        use .LocalToken;
        use ..RootToken;

        fn local_token() -> LocalToken {
            LocalToken {}
        }

        fn root_token() -> RootToken {
            RootToken {}
        }
    }
}
```

Inside `codec.decoder`:
- `use .LocalToken;` steps up one static container to `codec` and binds `codec.LocalToken`.
- `use ..RootToken;` steps up two static containers to the package root and binds `RootToken`.

### Type Containers Participate in Parent Navigation

```flurry
struct Outer {
    struct Token {}

    struct Inner {
        use .Token;

        fn token() -> Token {
            Token {}
        }
    }
}
```

Inside `Outer.Inner`, the immediate parent static container is `Outer` (not the enclosing file module). `use .Token;` therefore selects `Outer.Token`. Because Flurry identifiers are case-sensitive, the type `Token` and function `token` do not collide.

### Sequential Binding Reading a Shadowed Binding

```flurry
use std.prelude.*;

test sequential_shadow {
    let value: u32 = 20u32;
    let value = value + 1u32;
    println("{}", value);
}
```

This prints `21`. In `let value = value + 1u32;`, the right-hand `value` resolves to the first binding (`20u32`), and the newly introduced `value` (`21u32`) shadows it for `println`.

### Distinguishing Leading `.` in `use` Paths vs. Symbol Literals in Expressions

A common source of confusion when coming from other languages is the syntactic role of a leading dot `.`:

| Syntactic position | Example | Meaning in Flurry |
|---|---|---|
| Inside a `use` statement (`path`) | `use .LocalToken;`, `use ..RootToken;` | **Parent static container anchor** (`super_path`), stepping up 1 or 2 static containers |
| Inside an expression or pattern | `build.mode matches .debug`, `.Missing => 0u32` | **Symbol literal / enum variant shorthand**, never a parent-module path |

Because leading `.` in expression position is parsed as a symbol literal, navigating to a parent container's declaration always uses a `use .Name;` import (or a qualified path from an accessible ancestor) rather than writing `.Name` directly in an expression.

### Inner Glob Shadows an Outer Explicit Binding

Within each lexical frame, explicit bindings win over globs in *that same frame*. Across *nested* frames, however, lookup stops at the innermost frame that produces any match—meaning an inner glob shadows an outer explicit declaration:

```flurry
use std.prelude.*;

mod outer_source {
    fn tag() -> u32 { 10u32 }
}

mod inner_source {
    fn tag() -> u32 { 20u32 }
}

use outer_source.tag;

mod nested {
    use .inner_source.*;

    fn read_tag() -> u32 {
        tag()
    }
}

test inner_glob_wins_over_outer_explicit {
    println("{} {}", tag(), nested.read_tag());
}
```

This prints `10 20`. At the package root, `tag` resolves to `outer_source.tag`. Inside `nested`, the innermost frame containing a match is `nested` itself via `use .inner_source.*;`, so lookup stops at `nested` and selects `inner_source.tag` without falling through to the outer explicit `use outer_source.tag;`.

### Static Container Hierarchy vs. Runtime Blocks for Leading-Dot Navigation

Runtime blocks (`fn`, `if`, `while`, `for`, closures, `do { ... }`) create lexical scopes for local bindings, **not** static container levels for leading-dot `use` paths:

```flurry
struct TopConfig {}

mod service {
    struct ServiceConfig {}

    fn inspect() -> (TopConfig, ServiceConfig) {
        if true {
            -- Inside a runtime block inside `mod service`:
            -- Current static container is STILL `service`,
            -- so `.` steps up to the package root (parent of `service`).
            use .TopConfig;
            let top = TopConfig {};
            let svc = ServiceConfig {};
            return (top, svc);
        }
        (TopConfig {}, ServiceConfig {})
    }
}
```

Notice why this matters:
1. Inside `service.inspect`, even inside the nested `if true { ... }` block, the enclosing static container is `service`.
2. Therefore `use .TopConfig;` steps up *one* static container—from `service` to the package root—and finds `TopConfig` directly.
3. Unqualified `ServiceConfig` is found in `service` via normal lexical outward lookup.

### Multiple Sequential Re-bindings and `var` Reassignment Contrasted

```flurry
use std.prelude.*;

test let_shadow_vs_var_assign {
    -- Sequential `let` creates two distinct bindings (shadowing):
    let x: u32 = 10u32;
    let x: u32 = x + 5u32;

    -- `var` permits whole-value reassignment to the same binding:
    var y: u32 = 10u32;
    y = y + 5u32;

    println("{} {}", x, y);
}
```

Both `x` and `y` print `15`, yet their semantics differ: `let x = x + 5u32;` introduces a brand-new immutable binding (and could even change the type of `x`, for example from `u32` to `str`), whereas `y = y + 5u32;` mutates the existing `var y` slot in place and requires a matching type.

### Sequential Shadowing Preserves Drop Obligations of Earlier Bindings

```flurry
struct Trace {
    id: u32,
}

impl Drop for Trace {
    fn drop(*self) {
        println("drop {}", self.id.*);
    }
}

test shadow_preserves_drop {
    let item = Trace { id: 1u32 };
    let item = Trace { id: 2u32 };
    println("active {}", item.id);
}
```

This prints:

```text
active 2
drop 2
drop 1
```

Shadowing `item` with the second `let item` hides the short name of `Trace { id: 1u32 }` without destroying it early. Both bindings remain distinct semantic slots and drop in exact reverse initialization order when the block exits.

### Closures Capture Resolved Binding Identities Before Subsequent Shadowing

```flurry
test closure_captures_prior_identity {
    let count: u32 = 10u32;
    let read_old = || count;
    let count: u32 = 99u32;
    println("{} {}", read_old(), count);
}
```

This prints `10 99`. `read_old` resolved and captured the first `count` binding's identity (`10u32`); introducing a new `let count = 99u32;` afterward never alters what `read_old` captured.

### Rejected Cases

#### 1. Loop Labels Share the Unified Namespace

```flurry
-- Rejected: local variable `retry` shadows label `:retry`;
-- `break` does not skip `retry` to search for an outer label.
fn invalid_label() {
    while :retry true {
        let retry: u32 = 1u32;
        break retry;
    }
}
```

Name lookup resolves `retry` in `break retry;` to the innermost binding—the `u32` local variable—and rejects it because a `u32` value is not a valid loop label. Resolution never falls back past the variable to select the outer `:retry` label.

#### 2. Local Variable Shadowing a Type Name

```flurry
struct Meter {
    value: u32,
}

-- Rejected: local binding `Meter` shadows `struct Meter` in the unified namespace.
fn shadowed_type_rejected() {
    let Meter: u32 = 5u32;
    let dist: Meter = Meter { value: 1u32 };
    let _ = (Meter, dist);
}
```

Because types and values share one namespace, `let Meter: u32 = 5u32;` shadows the struct `Meter` in both type and expression positions within the remainder of the block.

#### 3. Stepping Past the Package Root

```flurry
-- Inside a top-level file at the package root:
-- Rejected: no static container exists above the package root.
-- use .Something;
```

#### 4. Accessing a Lexically Visible Outer Name as a Module Member

```flurry
use std.prelude.*;

mod helper {
    fn greet() {
        println("hi");
    }
}

-- Rejected: `println` is visible inside `helper` via lexical parent lookup,
-- NOT as a member of `helper`.
fn bad_member_projection() {
    helper.println("hi");
}
```

### Lookup Resolution Flowchart

```mermaid
flowchart TD
    Start["Resolve identifier `name` in lexical environment"] --> NextFrame["Inspect innermost remaining frame"]
    NextFrame --> HasExp{"Explicit decl or explicit `use` in frame?"}
    HasExp -->|"Yes"| ValExp["validate_selected(explicit) -> STOP (no outer fallback)"]
    HasExp -->|"No"| HasGlob{"Any glob candidates in frame?"}
    HasGlob -->|"Yes"| Dedup["Deduplicate by canonical origin identity"]
    Dedup --> ValGlob["validate_selected(candidates) -> STOP (no outer fallback)"]
    HasGlob -->|"No"| More{"Enclosing outer frame exists?"}
    More -->|"Yes"| NextFrame
    More -->|"No"| Missing["Report Missing Name"]
```

## Key Differences from Rust, Zig, C, and C++

- **Rust**: Rust partitions identifiers into separate namespaces (types, values, macros, lifetimes/labels), allowing a local variable and a type or label of the same name to coexist without shadowing each other. Flurry intentionally unifies all ordinary program names into one namespace to eliminate context-dependent fallback lookups. See [Rust Namespaces](https://doc.rust-lang.org/reference/names/namespaces.html).
- **Zig**: Zig prohibits shadowing identifiers from enclosing scopes. Flurry permits lexical shadowing in nested scopes and sequential blocks while preserving distinct binding identities and cleanup rules. See [Zig Shadowing](https://ziglang.org/documentation/master/#Shadowing).
- **C and C++**: C maintains distinct namespaces for labels, struct/enum/union tags, struct members, and ordinary identifiers; C++ name lookup likewise applies context-dependent rules (such as elaborated type specifiers and ADL). Flurry never skips a closer binding based on type or label syntactic position. See [C11 §6.2.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf) and [C++ Name Lookup](https://eel.is/c++draft/basic.lookup).

## Runtime Implementation Design Guide

- **Distinct storage semantics for shadowed bindings**: Two bindings with the same source name (`let x = ...; let x = ...;`) are distinct semantic locations. Register allocation and stack-slot coloring may reuse storage *only* after liveness and resource-drop analysis proves the earlier binding is no longer live—never merely because its source name was shadowed.
- **Verified control-flow labels**: Every resolved label lowers to a concrete control-flow target block. Before lowering `break` or `continue` to a branch instruction, semantic checking guarantees the resolved binding is an active enclosing loop label rather than an ordinary value.

## Compiler Implementation Guide

Name resolution records every resolved reference using a stable **binding identity**, keeping static container tables and sequential lexical environments unified rather than split into fallback-enabled type/value/label maps:

```text
lookup(name, environment):
    for frame in environment.innermost_first():
        explicit = frame.explicit_binding(name)
        if explicit exists:
            return validate_selected(explicit)
        candidates = frame.glob_candidates(name)
        if candidates is not empty:
            return validate_selected(deduplicate_origins(candidates))
    return Missing
```

Key implementation invariants:

1. **Unresolved explicit placeholders still shadow**: During iterative import resolution, an explicit `use` whose target is still pending still occupies its explicit slot in `frame`—never temporarily falling through to globs or outer frames while unresolved.
2. **No fallback on validation failure**: `validate_selected` distinguishes ambiguity, visibility violation, and syntactic kind mismatch, returning that exact error immediately without resuming the `for frame` loop.
3. **Sequential scope updates and closure captures**: For every `let`/`var` statement, resolve its initializer in the *pre-binding* environment, mint a fresh binding identity, and extend the *post-binding* environment for subsequent statements. Closures capture the exact resolved binding identity at the closure's definition site, unaffected by later shadowing of the same name.
4. **Distinct cache keys for lexical vs. member queries**: Static path resolution resolves the anchor first and then steps through container-member queries segment by segment. Incremental cache keys must separate lexical lookups from container-member lookups and include the accessing context (caller's package and module), ensuring an allowed internal lookup can never be served erroneously to a restricted external caller. Lookup complexity scales with lexical scope depth, path length, and the number of glob candidates (all matching candidates at the winning frame must participate in origin deduplication and ambiguity detection).
