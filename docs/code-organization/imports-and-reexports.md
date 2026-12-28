# Imports and Re-exports

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/code-organization/imports-and-reexports.md)

## Overview

A `use` statement binds an existing declaration to a convenient local name inside the current scope. Adding `pub` (`pub use`) additionally exposes that name as an explicit public entry point of the enclosing module, while `private use` limits the binding to the current module and its descendant submodules.

Although paths and aliases can vary freely across modules and packages, **declaration identity never changes**. Whenever multiple paths converge on the same name, Flurry decides equivalence and conflict strictly by the canonical original declarations they refer to—not by syntax, structural similarity, or import order.

## Syntax

```text
use_statement -> visibility? use path
visibility -> pub | private
projection_path -> path . id
projection_multi_path -> path . { path* }
projection_all_path -> path . *
path_as_bind -> path as id
```

Base identifiers and leading-dot parent anchors (`super_path`) are specified in [Scope, Paths, and Shadowing](scope-and-paths.md). Inside a grouped import `prefix.{a, b.c as d}`, every sub-path is interpreted relative to `prefix`, and `as id` binds the selected item to the local alias `id`.

## Formal Specification

### Comparison of All `use` Statement Forms

| Syntax form | Visibility of introduced binding | Target requirement | Permitted for public API re-export? |
|---|---|---|---|
| `use a.b.Item;` | Package-visible (`Package(p)`) | Unique, accessible target | Internal to package |
| `private use a.b.Item;` | Module + descendants (`Descendants(m)`) | Unique, accessible target | Internal to module subtree |
| `pub use a.b.Item;` | Global (`All`) | Unique, accessible target whose **origin** is `pub` | **Yes** — explicit single re-export |
| `pub use a.b.{X, Y as Z};` | Global (`All`) for each listed item | Each listed item unique, accessible, and originally `pub` | **Yes** — explicit grouped re-export (recommended for facades and `prelude`s) |
| `use a.b.*;` / `private use a.b.*;` | Package-visible / module-private | Container `a.b` accessible; collects accessible members of `a.b` | Internal only (ambiguity deferred to use site) |
| `pub use a.b.*;` | **Forbidden (`E4015`)** | Rejected unconditionally | **No** — public export sets must close explicitly in a single pass |

### Name Binding Semantics

1. **Three binding visibilities**:
   - Unmarked `use path;`: introduces a **package-visible** binding in the current container.
   - `private use path;`: introduces a binding visible to the **current module and its descendants**.
   - `pub use path;`: introduces a **public** re-export binding (valid only when the target's original declaration is `pub`).
   All three forms make the bound name usable inside the current scope.
2. **Pure semantic aliasing**: Importing a declaration never executes a function, never creates a new nominal type, never transfers trait-implementation ownership, and never allocates duplicate runtime storage. Renaming a declaration with `as` preserves all of its `comptime`/`runtime`, safety, effect, and error contracts unchanged.
3. **Strict validation on explicit imports**: Every explicit (non-glob) `use` must resolve to a **unique, accessible** target. A nonexistent path, an inaccessible intermediate or target segment, an ambiguous target, or a collision with another explicit binding in the same scope referring to a *different* original declaration is an immediate static error—explicit imports never defer diagnostics until first use.

### Glob Imports, Priority, and the Explicit Public Re-export Rule (`E4015`)

Flurry draws a sharp architectural boundary between **internal glob imports** and **public re-exports**:

| Form | Allowed? | Behavior and rationale |
|---|---|---|
| Local glob (`use A.*;`, `private use A.*;`) | **Allowed** | Imports all members of `A` accessible at the import site (including legal package-internal members of `A` in the same package) for internal use |
| Public glob re-export (`pub use A.*;`) | **Forbidden (`E4015`)** | Public re-exports—including `prelude` modules—must list exported symbols explicitly (such as `pub use A.{Foo, Bar};`) so every module's public export set closes cleanly in a single pass for incremental compilation (see [Incremental Architecture](../compilation/incremental-architecture.md)) |

Additional glob and membership rules:

- **Container members vs. lexically visible names**: A container's members consist solely of its own direct declarations and its own legal `use` bindings—never names visible inside it merely via lexical parent lookup. Thus, calling `println` inside `mod report` (because the package root imported `std.prelude.*`) does **not** make `println` a member of `report`, and `use report.*;` does not bring `println` into another scope.
- **Same-frame priority**: Within any single scope frame, direct declarations and explicit imports take strict precedence over glob imports in that frame.
- **Deferred ambiguity for internal globs**: Two internal globs (`use first.*; use second.*;`) that happen to expose different declarations with the same name `value` may coexist cleanly as long as `value` is not referenced via that glob layer—ambiguity is reported only if `value` is actually used (or shadowed away by an explicit `use first.value;` or direct declaration).

### Identity Deduplication and Ambiguity Resolution

When one or more lookup paths produce candidate bindings for a name at the winning priority level:

| Candidate origin set | Resolution outcome |
|---|---|
| Multiple paths converge on the **same canonical original declaration** | **Unique** — merge into one origin identity while retaining valid access support |
| Multiple paths reach **two or more distinct original declarations** at the same priority level | **Ambiguity error** — never disambiguated by source order of `use` statements |
| Zero reachable original declarations | **Missing name error** |
| Origin exists, but caller lacks permission on binding or original declaration | **Visibility / access error** |

Two critical invariants accompany this table:

1. **Nominal identity, not structural or value equality**: Two distinct `struct` declarations with identical fields, or two distinct `const` declarations both equal to `42u32`, still have **different** original declaration identities and therefore conflict rather than merge.
2. **Diagnostic timing**:
   - **Internal glob ambiguity** is deferred to the actual use site of the ambiguous name.
   - **Explicit imports** are checked immediately at the `use` declaration regardless of whether the bound name is ever referenced later.
   - **Public export conflicts** (for example, two conflicting `pub use` exports or a `pub` declaration conflicting with a `pub use` in the same container) are checked and rejected inside the **providing package**—never postponed until a downstream consumer first imports the package.

### Cyclic Imports and Re-exports

Modules are allowed to form static import cycles, subject to strict **grounded-origin** rules:

- **Real origins must seed cycles**: Every resolved name must trace back to at least one real direct declaration. A cycle of `use` statements can propagate existing declarations around the cycle, but a cycle can **never conjure a declaration out of thin air**.
- **Idempotent return around a cycle**: When an origin declaration propagates around a cycle and arrives back at an earlier module, identity deduplication recognizes it as the *same* original declaration—it never mints a second identity or triggers a false conflict.
- **Empty cycles stabilize cleanly**: Two empty modules mutually glob-importing each other (`use .right.*;` / `use .left.*;`) reach an empty fixed point without error. Only if an explicit import or expression actually demands a nonexistent name from that cycle does resolution report a missing-name error (citing the cycle).
- **Name cycles vs. execution cycles**: Allowing static name-resolution cycles never authorizes cyclic build-preparation tasks (macros/code generation) or cyclic `comptime` value evaluation; those subsystems enforce their own acyclicity checks.

## Common Examples

### Nested Grouped Imports and Combined Aliases

Grouped import syntax (`path.{ ... }`) supports arbitrary nesting and per-leaf `as` aliases while evaluating the shared prefix once:

```flurry
mod net {
    pub mod tcp {
        pub struct Stream {}
        pub struct Listener {}
    }

    pub mod udp {
        pub struct Socket {}
    }
}

use net.{
    tcp.{Stream as TcpStream, Listener},
    udp.Socket as UdpSocket,
};

fn build_placeholders() -> (TcpStream, Listener, UdpSocket) {
    (TcpStream {}, Listener {}, UdpSocket {})
}
```

Expanding the grouped import desugars into three explicit selection tasks (`net.tcp.Stream as TcpStream`, `net.tcp.Listener`, and `net.udp.Socket as UdpSocket`) sharing the resolved prefix `net`, while preserving each leaf's source span for diagnostics.

### Explicit Imports Fail Immediately Even When Unused

Unlike internal glob ambiguity (which defers diagnostics until an ambiguous name is actually referenced), an explicit `use` states an unconditional demand on its target path and is checked immediately even if the imported name is never used in the module body:

```flurry
mod provider {
    pub fn existing() -> u32 { 1u32 }
    fn package_only() -> u32 { 2u32 }
}

-- Rejected immediately even if `Missing` is never referenced anywhere:
-- use provider.Missing;

-- Rejected immediately even if `package_only` is never referenced externally:
-- pub use provider.package_only;
```

Likewise, if an explicit `use` targets a name that is *ambiguous* inside the source module (for example, `use mixed.Item;` where `mixed` has two conflicting local globs for `Item` and no explicit disambiguator), the explicit import fails immediately.

### Interaction Between Explicit Imports, Local Globs, and Outer Scopes

To avoid surprises in nested modules, combine the rules from [Scope, Paths, and Shadowing](scope-and-paths.md) with import priority in one unified reference table:

| Scope layout | Query for `x` inside `inner` | Winner |
|---|---|---|
| `outer`: `fn x()`, `inner`: `use a.*;` (where `a` has `fn x()`) | `x()` | `a.x` (inner glob beats outer explicit because lookup stops at the innermost matching frame) |
| `inner`: `use a.*; use b.*;` (both have distinct `fn x()`), `inner`: `use a.x;` | `x()` | `a.x` (same-frame explicit beats same-frame globs) |
| `inner`: `use a.*; use b.*;` (both point to same origin `root.x`) | `x()` | `root.x` (origin-identity deduplication merges diamond paths cleanly) |
| `inner`: `use a.*; use b.*;` (distinct `a.x` and `b.x`), no explicit `x` in `inner`, `outer`: `fn x()` | `x()` | **Ambiguity error** (inner frame has conflicting globs; lookup never falls back to `outer.x`) |
| `inner`: `use a.*; use b.*;` (distinct `a.x` and `b.x`), `x` never referenced in `inner` | *(no query for `x`)* | **No error** (internal glob ambiguity is deferred until use) |
| `pkg_root`: `pub use a.x; pub use b.x;` (distinct origins), no external callers | *(checked in `pkg_root`)* | **Static error in defining package** (public export conflict is never deferred) |

### Local Globs Include Legal Package-Internal Members

When a module inside a package writes `use sibling.*;`, the glob brings in every member of `sibling` that the importing module has permission to access—including `sibling`'s unmarked package-internal declarations and legal `use` bindings, while excluding `sibling`'s `private` declarations:

```flurry
mod sibling {
    pub fn public_fn() -> u32 { 1u32 }
    fn package_fn() -> u32 { 2u32 }
    private fn secret_fn() -> u32 { 3u32 }
}

mod consumer {
    use .sibling.*;

    fn sum_accessible() -> u32 {
        -- Both `public_fn` and `package_fn` are brought into scope;
        -- `secret_fn` is excluded because `consumer` is outside `Descendants(sibling)`.
        public_fn() + package_fn()
    }
}
```

This keeps intra-package globs ergonomic without ever breaching `private` boundaries.

### Explicit `prelude` Modules Must List Exports Explicitly

Because `E4015` forbids `pub use A.*;` everywhere—including inside `prelude` modules—a library's `prelude` module declares its public surface using explicit grouped re-exports:

```flurry
-- In library package `my_lib`:
mod types {
    pub struct Buffer {}
    pub struct Span {}
    struct InternalPool {}
}

mod ops {
    pub fn version() -> u32 { 1u32 }
}

pub mod prelude {
    pub use .types.{Buffer, Span};
    pub use .ops.version;
}
```

Downstream users can then import the prelude conveniently with a **local** glob (`use my_lib.prelude.*;`), while the compiler can still compute `my_lib.prelude`'s complete public export set in a single pass without chasing transitive public wildcards.

### Two-Hop Aliasing Preserving Canonical Identity

Aliases chained across multiple modules always preserve the original declaration identity:

```flurry
mod core {
    pub struct Handle {}
}

mod layer_one {
    pub use .core.Handle as FirstHandle;
}

mod layer_two {
    pub use .layer_one.FirstHandle as SecondHandle;
}

comptime {
    assumes core.Handle == layer_one.FirstHandle;
    assumes layer_one.FirstHandle == layer_two.SecondHandle;
}
```

Both `comptime` assumptions hold because `FirstHandle` and `SecondHandle` carry the exact canonical origin `core.Handle`.

### Grouped Imports and Aliases

```flurry
use std.prelude.*;

mod codec {
    struct Packet {}

    fn version() -> u32 {
        2u32
    }
}

use codec.{Packet, version};
use codec.Packet as WirePacket;

test grouped_and_aliased {
    let packet: WirePacket = Packet {};
    let _ = packet;
    println("{}", version());
}
```

This prints `2`. `WirePacket` and `Packet` denote the exact same nominal type `codec.Packet`.

### Disambiguating Competing Local Globs with an Explicit Import

```flurry
use std.prelude.*;

mod first {
    fn value() -> u32 { 1u32 }
}

mod second {
    fn value() -> u32 { 2u32 }
}

use first.*;
use second.*;
use first.value;

test explicit_overrides_glob {
    println("{}", value());
}
```

This prints `1`. Because explicit `use first.value;` has higher priority than globs in the same frame, it unambiguously selects `first.value`. Removing `use first.value;` leaves the two `use ...*;` statements valid by themselves, but calling `value()` becomes a static ambiguity error. Swapping the order of `use first.*;` and `use second.*;` never changes the outcome.

### Explicit Public Re-export Filtering Internal Helpers

```flurry
mod implementation {
    pub fn version() -> u32 { 4u32 }
    fn scratch_size() -> u32 { 8u32 }
}

pub use implementation.version;
```

The enclosing module publicly exports `version` while keeping `scratch_size` internal. Writing `pub use implementation.*;` is rejected with **`E4015`** (public glob re-exports are prohibited), and writing `pub use implementation.scratch_size;` is rejected because `scratch_size` is only package-visible.

### Direct Local Declaration Shadows a Local Glob

```flurry
mod source {
    pub struct Packet {}
}

mod facade {
    use .source.*;
    struct Packet {}
}
```

Inside `facade`, the direct declaration `struct Packet {}` takes priority over `use .source.*;`, so `Packet` inside `facade` resolves to `facade.Packet` (package-visible) rather than `source.Packet`.

### Diamond Import Paths Converging on One Origin

```flurry
mod source {
    pub struct Packet {}
}

mod first {
    pub use .source.Packet;
}

mod second {
    pub use .source.Packet;
}

use first.*;
use second.*;

fn packet() -> Packet {
    Packet {}
}
```

Both `first.*` and `second.*` deliver the exact same canonical declaration `source.Packet`. Origin deduplication merges them cleanly, so `Packet` is unambiguous.

### Grounded Local Glob Cycle

```flurry
mod source {
    pub struct Packet {}
}

mod left {
    use .source.Packet;
    use .right.*;

    pub fn make() -> Packet {
        Packet {}
    }
}

mod right {
    use .left.*;

    pub fn make() -> Packet {
        Packet {}
    }
}

comptime {
    assumes left.make'type == right.make'type;
}
```

`left` seeds `Packet` from `.source.Packet`, `right` acquires `Packet` through `use .left.*;`, and when `Packet` propagates back to `left` via `use .right.*;`, it merges with the same origin (and is also overshadowed by `left`'s explicit import). Both `left.make` and `right.make` have the identical type `fn() -> source.Packet`. Removing `source` and `use .source.Packet;` makes the cycle stabilize to empty, reporting missing `Packet` only where `Packet` is demanded. Using `pub use .right.*;` is rejected with `E4015` because public exports must be listed explicitly.

### Order Independence of Glob and Explicit Imports

Swapping the declaration order of `use` statements in the same container must never alter resolution outcomes:

```flurry
mod alpha {
    fn tag() -> u32 { 1u32 }
}

mod beta {
    fn tag() -> u32 { 2u32 }
}

-- Order A:
mod order_a {
    use .alpha.*;
    use .beta.*;
    use .beta.tag;
    fn read() -> u32 { tag() }
}

-- Order B (explicit import placed before globs, globs reversed):
mod order_b {
    use .beta.tag;
    use .beta.*;
    use .alpha.*;
    fn read() -> u32 { tag() }
}
```

Both `order_a.read()` and `order_b.read()` deterministically resolve `tag` to `beta.tag` and return `2u32`. Without `use .beta.tag;`, both modules report the exact same ambiguity at the call `tag()`, regardless of whether `alpha.*` or `beta.*` appears first.

### Empty Mutual Glob Cycle vs. Unseeded Explicit Demand

```flurry
-- Valid: two empty modules mutually glob-importing each other reach an empty fixed point.
mod empty_a {
    use .empty_b.*;
}

mod empty_b {
    use .empty_a.*;
}

-- Rejected: demanding a nonexistent symbol from an unseeded import cycle.
mod cycle_err_a {
    use .cycle_err_b.Phantom;
}

mod cycle_err_b {
    use .cycle_err_a.Phantom;
}
```

`empty_a` and `empty_b` compile cleanly with empty member sets. By contrast, `cycle_err_a` and `cycle_err_b` have an explicit demand for `Phantom` with zero real declaration origins seeding the SCC, so resolution terminates and reports `Phantom` as missing along with the mutual cycle.

### Structural Equality Does Not Merge Distinct Origins

```flurry
mod left_mod {
    pub struct Unit {}
}

mod right_mod {
    pub struct Unit {}
}

use left_mod.*;
use right_mod.*;

-- Rejected at use site: `left_mod.Unit` and `right_mod.Unit` have identical empty layouts
-- and identical names, yet distinct canonical declaration identities -> ambiguous!
-- fn make_unit() -> Unit { Unit {} }
```

Origin deduplication compares canonical declaration identities, never struct fields or constant values.

### Rejected Cases: Public Export Conflict and Forbidden Public Glob (`E4015`)

```flurry
mod first {
    pub struct Packet {}
}

mod second {
    pub struct Packet {}
}

-- Rejected: two distinct origins exported publicly under the same name `Packet`.
pub use first.Packet;
pub use second.Packet;

-- Rejected (E4015): public glob re-export is forbidden.
pub use first.*;
```

Even if no downstream package imports the package root, the defining package itself rejects the conflicting public `Packet` exports immediately, and immediately rejects `pub use first.*;` with `E4015`.

## Key Differences from Rust, Zig, C, and C++

- **Rust**: Rust similarly allows direct items and explicit `use` imports to shadow globs and merges identical items arriving via multiple globs. Two key differences are: (1) Rust resolves names across multiple separate namespaces (types, values, macros), whereas Flurry uses one unified namespace; and (2) Flurry explicitly forbids `pub use A.*;` (`E4015`) so public module export lists are always statically closed in a single pass. See [Rust `use` Declarations](https://doc.rust-lang.org/reference/items/use-declarations.html) and [Rust Name Resolution](https://doc.rust-lang.org/reference/names/name-resolution.html).
- **Zig and C++**: Zig re-exports imported container fields via `pub const Name = imported.Name;`, and C++ `using`-declarations introduce members into a namespace. Flurry's `pub use` enforces original-declaration visibility upper bounds and forbids public globs. See [Zig `@import`](https://ziglang.org/documentation/master/#import) and [C++ `using` declarations](https://eel.is/c++draft/namespace.udecl).
- **C**: C lacks a semantic re-export statement; sharing interfaces relies on textual `#include` headers, wrapper functions, or preprocessor macros, whereas Flurry's `use` preserves canonical declaration identities without textual inclusion. See [C Header Files](https://gcc.gnu.org/onlinedocs/cpp/Header-Files.html).

## Runtime Implementation Design Guide

- **Zero dynamic dispatch or lookup overhead**: After name resolution finishes, calling a function through an import alias or re-export lowers directly to the same target symbol as calling the original declaration. Debug information may still record the user-written alias path for source-level inspection.
- **Re-exports never synthesize wrappers**: Changing a declaration's visible name via `use` or `pub use` never generates dynamic trait-object thunks, ABI adapters, or resource conversions. Such operations occur only when the language code explicitly performs a dynamic cast, ABI boundary wrapper, or conversion.

## Compiler Implementation Guide

### Core Data Model

An implementation may pack these records physically as compact SoA/arena tables, while preserving four logical concepts:

- **Original declaration**: canonical identity, defining package, declaration permission domain, and owning static container.
- **Name binding entry**: enclosing scope, binding visibility domain, explicit vs. glob source kind, and resolved canonical origin identity.
- **Import edge**: path anchor, per-segment resolution dependencies, verified access-support proof, and consumer edges.
- **Query state**: `Pending`, `Missing`, `Unique(origin)`, `Ambiguous(origins)`, or `AccessDenied(detail)`.

Local lookups must consider both direct declarations and `use` bindings; container-member queries must inspect the target container's effective members (direct declarations plus legal `use` entries), not solely direct declarations.

### Two-Phase Resolution: Register First, Then Propagate

1. **Pre-register declarations and explicit import slots**: Register every static direct declaration in every container, and reserve explicit name slots for all explicit `use` items (including aliases). Conflicts between distinct explicit items are diagnosed once origins resolve, while unresolved explicit slots already block globs in their frame.
2. **Desugar grouped paths**: Expand `prefix.{a, b as c}` into individual selection tasks sharing the resolved `prefix` while retaining each leaf's exact source span; anchor resolution and per-segment access checking use the exact same rules as ungrouped paths.
3. **Build the query dependency graph**: Distinguish container-member queries, lexical lookups, and public-export closure queries.
4. **Compute strongly connected components (SCCs)**: Partition cyclic import dependencies into SCCs. Only real direct declarations act as seed facts; pure import edges never fabricate facts.
5. **Propagate glob candidates over unblocked slots**: Push origin facts along glob import edges only where no explicit binding occupies the target name, deduplicating by canonical origin identity while preserving the supporting import edge for access proofs.
6. **Finalize and publish**: Once an SCC reaches a fixed point, verify uniqueness, access permissions, explicit-import completeness, and public export sets (including rejecting `pub use ...*` with `E4015`), then publish finalized bindings.

For an SCC whose path prefixes are already resolved and whose explicit shadowing slots are registered, propagation runs as a finite monotonic worklist:

```text
facts = direct_declaration_facts()
queue = newly_added_facts(facts)
while queue is not empty:
    fact = queue.pop()
    for edge in consumers(fact):
        if blocked_by_explicit_name(edge, fact.name):
            continue
        if eligible_for_this_import(edge, fact):
            add_origin_and_support(edge.destination, fact, queue)
validate_required_names_and_public_exports()
```

Algorithmic invariants:

- **Finite fact space**: Deduplicate facts by `(scope, name, origin_decl, entry_permission)` and store support provenance as import edges—never as unbounded cyclic path histories.
- **Unresolved prefixes stay gated**: An import edge whose path prefix is still unresolved must not be injected as a settled edge; its query retains all live possibilities and publishes to consumers only after uniqueness and visibility checks succeed.
- **No naive reachability union**: Explicit shadowing slots, visibility filtering, and unique path prefixes are mandatory preconditions—never replace the worklist with an unconditional graph union of reachable declarations. If a required import path ends up ambiguous or missing, neither its binding nor any dependent binding may be published, and speculative unverified candidates must never turn into independent seed facts.

### Worklist Propagation Architecture Diagram

```mermaid
flowchart TD
    Seed["Phase 1: Register direct declarations (seed facts) & explicit `use` slots"] --> Group["Phase 2: Expand grouped paths `p.{a, b as c}` preserving spans"]
    Group --> Graph["Phase 3: Build query dependency graph & partition SCCs"]
    Graph --> Loop["Phase 4: Pop fact (scope, name, origin, perm) from finite worklist"]
    Loop --> CheckBlock{"Blocked by explicit name in target frame?"}
    CheckBlock -->|"Yes"| Skip["Skip edge (explicit slot shadows glob)"]
    CheckBlock -->|"No"| CheckElig{"Eligible visibility & settled prefix?"}
    CheckElig -->|"No"| Skip
    CheckElig -->|"Yes"| Merge["Merge by canonical origin identity + record support edge"]
    Merge -->|"New fact added"| Enq["Enqueue fact for downstream consumers"]
    Enq --> Loop
    Skip --> Loop
    Loop -->|"Queue empty (fixed point)"| Validate["Phase 5: Validate explicit targets, public exports, & reject pub globs (E4015)"]
```

### Step-by-Step Trace of a Grounded Cycle in the Worklist Algorithm

Consider the grounded cycle example (`source.Packet`, `left` importing `.source.Packet` and `.right.*`, `right` importing `.left.*`):

1. **Seed phase (`direct_declaration_facts`)**:
   - Registers direct fact `(source, "Packet", origin=source.Packet, perm=All)`.
   - Reserves explicit slot `(left, "Packet")` for `use .source.Packet;`.
2. **Explicit edge settlement**:
   - Resolves `left`'s explicit edge `.source.Packet` -> emits fact `(left, "Packet", origin=source.Packet, perm=Package(pkg))`.
   - Enqueues that fact into `queue`.
3. **Glob propagation step 1 (`left -> right`)**:
   - Pops `(left, "Packet", origin=source.Packet, perm=Package(pkg))`.
   - Consumer edge `right: use .left.*;` is not blocked by any explicit `Packet` in `right` and is eligible for `Package(pkg)`.
   - Inserts `(right, "Packet", origin=source.Packet, perm=Package(pkg))` with support edge `right <- left` and enqueues it.
4. **Glob propagation step 2 (`right -> left`)**:
   - Pops `(right, "Packet", origin=source.Packet, perm=Package(pkg))`.
   - Consumer edge `left: use .right.*;` sees `blocked_by_explicit_name(left, "Packet") == true` (and even without explicit blocking, the fact `(left, "Packet", origin=source.Packet, ...)` is already present under identical canonical origin).
   - Skips edge; `queue` becomes empty.
5. **Validation phase**:
   - All explicit demands (`use .source.Packet;`) resolved uniquely with valid access proofs.
   - No `pub use ...*` (`E4015`) violations exist.
   - Publishes finalized bindings: both `left.Packet` and `right.Packet` map to canonical origin `source.Packet`.

### Concrete Incremental Invalidation Matrix

| Source edit | Invalidated resolution facts | Expected post-update behavior |
|---|---|---|
| Add `pub struct Foo {}` in `mod b` while `use a.*; use b.*;` already uses `a.Foo` | Glob candidate set for `Foo` in consumer | Previously unique `Foo` becomes ambiguous at use site |
| Remove `use .source.Packet;` seeding a mutual `left`/`right` glob cycle | Propagated facts supported solely by that seed edge | Retract `Packet` from both `left` and `right`; report missing where used |
| Change `pub fn f()` to unmarked `fn f()` when re-exported by `pub use sub.f;` | Re-export visibility check for `sub.f` | Immediately reject `pub use sub.f;` in providing package |
| Shuffle declaration order of `use` statements inside a file | None semantically | Identical resolved origins, permissions, and diagnostics |

### Termination, Complexity, and Incremental Verification

- **Termination and errors**: Empty glob-only SCCs terminate cleanly as empty. Any SCC containing an explicit demand with zero real origins reports a missing-name error along with the mutual dependency chain. Conflicting distinct origins must never be broken arbitrarily by pick-first heuristics—report ambiguity per internal-use or public-export rules.
- **Complexity**: With $F$ distinct effective candidate facts and $E$ fixed import edges, worklist propagation is bounded crudely by $O(F \cdot E)$, with per-name indexing pruning unrelated edge visits. Prefix resolution, attribute evaluation, and visibility proofs are accounted separately; arbitrary transitive imports cannot be solved in a single linear pass over `use` statements.
- **Incremental invalidation and test matrix**: Cache keys must depend on source container member sets, existence/absence of queried names, public export sets, permission domains, and explicit shadowing slots. Adding a conflicting declaration must invalidate a previously unique glob result, and deleting a seed origin must retract all propagated facts lacking alternate support. Test suites should cover at minimum: two-hop aliases, diamond origins, seeded cycles, empty cycles, public export conflicts, forbidden `pub use ...*` (`E4015`), package-internal globs, non-public declarations shadowing public glob items, and full order-independence when shuffling declaration scan order—verifying identical origins, permissions, and diagnostics between full and incremental runs.
