# Incremental Compilation Architecture and Language Locality Constraints

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/compilation/incremental-architecture.md)

> [!NOTE]
> This specification captures the architectural design of Flurry's incremental compilation strategy alongside the language-level locality constraints that make sub-second rebuilds structurally possible. For the low-level query validation protocol and current package/FCU cache mechanics, see [Incremental Queries and Diagnostics](incremental-queries.md). Related companion specifications cover DOD memory/disk layout ([DOD Data Layout, Isomorphic Persistence, and Parallelism](dod-and-parallelism.md)), unified compile-time/`build` managed side effects, and the resident Streaming Service.

---

## Overview

The upper bound on incremental compilation speed is set first by **language semantics**, and only second by **compiler caching algorithms**. If a language allows arbitrary remote files to inject implicit collection-wide dependencies—such as chained wildcard re-exports, unrestricted global orphan `impl`s, macros that escape function bodies to rewrite surrounding signatures, or open whole-package reflection—then any edit invalidates global state and degrades every cache architecture into broad recomputation.

Flurry solves this structurally by pairing a **five-stage Push-Pull incremental funnel with Early Cutoff** and a **minimal, unified set of six language locality constraints**. Together, these rules replace collection-wide implicit dependencies with either **point-to-point named slots** or **statically enumerable local subtrees**.

---

## 1. Core Architectural Principle

> **Every cross-boundary semantic connection is either an explicit, named point-to-point `ExportSlot` edge (ordinary declarations, `impl:name`, `derive:name`, and explicit `pub use` re-exports) or strictly confined within a statically enumerable local subtree (anonymous `impl`, anonymous `derive`, `open fn`, and default `deriver`). The compiler must always be able to establish stable dependency edges that unrelated edits on the opposite side of a workspace cannot implicitly invalidate.**

---

## 2. Hybrid Push-Pull Scheduling and the Five-Stage Incremental Funnel

### 1. Decoupling Change Propagation from Demand-Driven Recomputation

Pure push architectures lack clean demand-driven cutoffs and struggle with concurrent mutation of global dependency tables, whereas pure pull architectures pay high recursive verification overhead along deep call chains and accumulate bloated fine-grained persistent caches. Flurry's hybrid Push-Pull design decouples invalidation from execution:

- **Push phase (mark propagation only, zero recomputation)**: After locating modified declarations locally, the engine walks reverse dependency edges and propagates lightweight `Maybe-Dirty` marks downstream. No parsing, type checking, elaboration, or code generation executes during Push.
- **Pull phase (on-demand evaluation + Early Cutoff)**: When a CLI build or IDE query requests a specific target node, it pulls upstream prerequisites on demand. Encountering a `Maybe-Dirty` node first recomputes its public interface fingerprint; if the fingerprint is unchanged, **Early Cutoff** immediately restores the node to `Clean`, blocking all cascading recomputation downstream.
- **Coarse-to-medium persistence boundaries vs. ephemeral thread-local arenas**:
  - Persistent caches and dependency graph edges are maintained strictly at three stable, high-leverage boundaries:
    1. **File syntax tree** (AST + relative `SpanMap`),
    2. **Top-level declaration public signatures / headers**, and
    3. **Function-level IR and verification summaries**.
  - All fine-grained intra-body state—bidirectional elaboration, active inference variables, wait queues, candidate transactions, control-flow analysis, and register allocation—executes inside a dedicated **thread-local linear Bump Arena** and is freed in one `O(1)` cursor reset once the frozen boundary artifact is produced.

```mermaid
stateDiagram-v2
    [*] --> Clean : Initialized / Loaded from .flimg
    Clean --> MaybeDirty : Upstream Edit Pushes Dirty Mark
    MaybeDirty --> Computing : Pull Request Reaches Node
    Computing --> Verified : Fingerprint Recomputed (Changed)
    Computing --> Clean : Early Cutoff (Fingerprint Unchanged)
    Verified --> Clean : Consumers Notified & Committed
```

| Boundary Layer | Persisted Across Edits? | Typical Granularity | Early Cutoff Trigger |
|---|---|---|---|
| **File syntax tree & `TopLevelSpanTable`** | Yes | Per source file / top-level item | Source byte diff + `HeaderAstHash` / `BodyAstHash` |
| **Declaration headers & slot tables** | Yes | Per `ExportSlot` / `ImplSlot` / signature | `HeaderHirHash` unchanged |
| **Function-level `BodyIr` & `FnVerificationSummary`** | Yes | Per function / method body | Body hash or verification summary hash unchanged |
| **Intra-body solver / CFG / regalloc state** | **No** (thread-local arena) | Ephemeral per-body execution | Discarded immediately upon freezing |

### 2. The Five-Stage Incremental Filter Funnel

Every incremental compilation passes through five progressively finer filtering stages:

```text
Stage 1: Package-Level Check  ── Dependency topology, target platform, tracked build config keys,
                                 closed upstream package Merkle snapshots
   ↓ (only changed packages proceed)
Stage 2: Package FS Check     ── Distinguish directory/file additions & removals (module topology change)
                                 from in-place content edits of existing files
   ↓ (only changed files proceed)
Stage 3: Source-Level Diff    ── Locate modified byte ranges → determine which macros to re-run
                                 and which top-level items to re-parse
   ↓ (only affected items proceed)
Stage 4: AST-Level Hash       ── Strip whitespace/comments/absolute positions;
                                 split HeaderAstHash and BodyAstHash for early cutoff
   ↓ (only Header changes update ExportSlot / ImplSlot and trigger incremental Resolve)
Stage 5: HIR-Level Hash       ── Bind stable DefIds; split HeaderHirHash and BodyHirHash
                                 to cut off downstream elaboration, verification, and codegen
```

Three engineering invariants guard Early Cutoff across Stages 3–5:

1. **Stage 3 (Source-level diff -> local macro expansion and local re-parse)**:
   - Each file maintains a lightweight `TopLevelSpanTable` recording the byte span of every top-level item. When an edit's byte range falls entirely inside a single top-level item (such as a function body) without disturbing delimiter balance, the parser re-parses **only that item** and reuses all untouched top-level items directly (updating only their top-level base offsets).
   - Editing a template macro (`define`) invalidates only subsequent items within the **same file** that actually invoke `$name`. Top-level construction macros hit their expansion cache and skip re-execution whenever their input tokens, macro implementation closure, and managed external inputs remain unchanged.
2. **Stage 4 (AST-level hash -> relative offsets + header/body separation)**:
   - **AST semantic hashes strictly exclude comments, whitespace, and absolute file byte offsets (`BytePos`)**. Source locations live in a parallel cold `SpanMap` side table using offsets **relative to the start of each top-level item**, ensuring that inserting blank lines or comments at the top of a file never triggers a hash avalanche across every subsequent declaration.
   - At the AST boundary, every top-level item splits into `HeaderAstHash` (signature, visibility, clauses, `outcomes`, struct fields, `impl` head) and `BodyAstHash` (function/method body). When only `BodyAstHash` changes, module symbol tables and `ImplSlot` indices are never touched; compilation jumps directly to HIR lowering for that single function body.
3. **Stage 5 (HIR-level hash -> spelling/order normalization + opaque vs. transparent body routing)**:
   - After incremental name resolution via `ExportSlot` and `ImplSlot` normalizes all references into stable `DefId`s, edits that only rename `use ... as` local aliases, reorder independent declarations, or swap equivalent surface syntax are cut off completely at the HIR hash boundary.
   - HIR again separates `HeaderHirHash` from `BodyHirHash`, routing consumers according to body opacity:
     - **Opaque bodies** (ordinary non-generic `pub fn` and `pub impl` methods): An unchanged `HeaderHirHash` triggers a **strong Early Cutoff**—all downstream elaboration, type checking, and memory-effect verification remain `Clean`.
     - **Transparent bodies** (`comptime fn`, `quote fn`, `inline fn`, generic function bodies, and same-module private functions with inferred contracts): A `BodyHirHash` change pushes `Maybe-Dirty` to direct consumers; during Pull, if the actual evaluated or inferred output is unchanged (for example, a `pure comptime fn` still returns the identical `Type` for the same arguments), a **secondary Early Cutoff** stops propagation at the result boundary.

### Worked Edit-Propagation Trace Across the Funnel

| Developer Edit | Deepest Stage Reached | Work Skipped by Early Cutoff |
|---|---|---|
| Insert 20 blank lines / comments at top of file | **Stage 4** (`HeaderAstHash` & `BodyAstHash` identical) | Zero HIR lowering, zero elaboration, zero verification, zero codegen |
| Change a constant literal inside a non-generic `pub fn` body | **Stage 5** (`BodyHirHash` changes; `HeaderHirHash` identical) | All callers skip re-elaboration and re-verification; only edited function rebuilds |
| Rename `use math.Order as Ord;` alias inside a module | **Stage 5** (`HeaderHirHash` & `BodyHirHash` identical after `DefId` normalization) | Zero re-elaboration of the function body or downstream callers |
| Add new unrelated function `pub fn helper()` to upstream module `A` | **Stage 4–5** on `ExportSlot(A, "helper")` only | Downstream modules using `use A.*;` keep negative deps `ExportSlot(A, "foo") == None` `Clean` |
| Edit body of a `pure comptime fn` without changing its output for a call site | **Pull evaluation** (secondary Early Cutoff on `(BodyHash, NormArgsHash)` output) | Callers whose evaluated `Type` did not change skip downstream re-checking |

---

## 3. Six Language Locality Constraints for Incremental Acceleration

### 1. Self-Contained Public Interfaces (No Body-Driven Inference Across Public Boundaries)

- Public and dispatch interfaces—`pub fn`, `open fn`, and `trait` declarations—**never perform body-based automatic inference**. Their signatures must explicitly state parameter and return types, return reachability dependencies (omitting `&...` explicitly states zero input view dependency), and memory-effect contracts (see [Memory Effects](../resource-management/memory-effects.md#interface-boundaries-default-rules-and-ergonomic-signature-conventions) and [Reachability Dependencies and Validity](../resource-management/reachability.md#interface-boundaries-and-inference-boundaries)).
- Automatic signature or contract inference for private functions and local closures is strictly confined within the owning module and never penetrates a public interface boundary.
- All active inference variables, wait tickets, and speculative candidate transactions are sealed inside a single function body's thread-local arena and never leak across top-level declarations.

| Declaration Visibility / Kind | Body-Driven Contract Inference? | Downstream Dependency Surface |
|---|---|---|
| `pub fn` / `open fn` / `trait` method | **No** (fully explicit signature) | `HeaderHirHash` only (strong Early Cutoff) |
| Private `fn` / local closure | **Yes** (strictly module-local) | Same module only; never crosses package boundary |
| `comptime fn` / `inline fn` / generic `fn` | Body-transparent to consumers | Secondary Early Cutoff on evaluated output |

### 2. `glob import`: Ban Wildcard Re-Exports, Retain Local Wildcards with Negative Dependencies

- **No chained cross-module wildcard re-exports (`pub use A.*;` is forbidden)**: Every public re-export—including package `prelude` modules—must enumerate its exported symbols explicitly (for example, `pub use A.{Foo, Bar};`). This guarantees that any module's complete export set closes in a single local scan, eliminating cross-module fixed-point iterations during name resolution.
- **Retain module-internal `use A.*;`**: Because Flurry's lexing and parsing are lightweight, modules may still write internal `use A.*;` imports. Direct declarations and explicit imports within the module take precedence over wildcard imports, and internal wildcard ambiguities are diagnosed lazily only at actual use sites.
- **Sharded `ExportSlot` and negative dependencies**: A module's export table is never tracked as a single monolithic cache node; it is sharded per symbol name as `ExportSlot(Module, Name)`. When a downstream module writes `use A.*;` and resolves an outer symbol `foo`, it subscribes solely to the **negative dependency** `ExportSlot(A, "foo") == None`. Adding an unrelated symbol `bar` to upstream module `A` dirties only `ExportSlot(A, "bar")`, leaving the downstream module completely unaffected.
- **Trait dot-method extension isolation**: Ordinary wildcard imports do not implicitly activate trait dot-method extensions—or, at the cache boundary, `ExportedTraits(Module)` is tracked separately from value/type exports—so adding an ordinary function or struct upstream never invalidates downstream method resolution.

### 3. Two-Tier Orphan Rule Ladder and Named `impl:name` / `derive:name`

To reconcile **strict incremental locality**, **sound global coherence**, and **ergonomic multi-file organization / multi-strategy coexistence**, Flurry organizes `impl` and `derive` into a clean two-tier ladder:

| Category | Orphan Rule & Permitted Location | Index Slot & Visibility | Coherence & Usage Semantics |
|---|---|---|---|
| **Anonymous `impl` / anonymous `derive`** | **Module-subtree level**: Anonymous inherent `impl`, anonymous `impl Trait for Type`, and anonymous `derive` may be defined only in the module declaring `Type` or `Trait`, or in its **non-package-root submodules**. Blanket `impl`s and default derivation strategies (`^attrs.derivation.default`) are locked to `Trait`'s module and its non-package-root submodules. **The package root (`lib.fl` / `main.fl`) does not cascade downward**, preventing degeneration into whole-package scanning. | Indexed into sharded `ImplSlot(TraitID, TypeHeadID)` and `BlanketList(TraitID)`. Header and body are separated so editing a method body never dirties the slot. | Public `(Trait, Type)` pairs are globally unique (coherence); dot-method invocation requires explicit `use Trait`. |
| **Named `impl:name` / `derive:name`** | **Package level**: Relaxes the module-subtree restriction while preserving the **package-level orphan rule** (must reside in the package owning `Trait` or the package owning `Type`). | **Never enters global `ImplSlot`**. Mounted as an ordinary named declaration in `ExportSlot(Module, Name)`, supporting standard visibility modifiers and explicit `pub use` re-exports. | Excluded from implicit global candidate search and overlap competition. Used via explicit view (`.as(name)`) or explicit evidence supply; when injected into invariant-bearing containers, its declaration identity becomes part of the Normal-Form type identity. |

Example of named implementations and explicit point-to-point re-export:

```flurry
impl:sort_for_ord_vec Sort for Vec<T>
where T :- math.Order
{
    -- Named sorting strategy kept outside global ImplSlot
}

derive:some_derivation Debug for SomeData;

-- Explicitly re-exported anywhere in the package via a point-to-point ExportSlot edge
pub use internal.sorts.sort_for_ord_vec;
```

- **Splitting large types across files**: A non-package-root directory module (such as `vec/mod.fl`) may place anonymous `impl` blocks in sibling submodules (`vec/iter.fl`, `vec/display.fl`). Editing `vec/display.fl` never dirties `vec/mod.fl`. To organize multiple competing strategies or split across unrelated modules within the same package, define `impl:name` or `derive:name` and expose them explicitly via `pub use`.
- **Builtin package exemption**: The existing exemption allowing the six builtin packages (`builtin`, `meta`, `build`, `attrs`, `std`, `verification`) to implement traits and inherent methods for compiler builtin types belongs strictly to the closed upstream Wave 0 SCC and is handled via a dedicated compiler-internal whitelist.

#### Rejected Example: Illegal Chained Wildcard Re-Export and Package-Root Cascade

```flurry
-- Rejected: chained wildcard re-export (`pub use ...*`) breaks single-pass
-- export closure and forces whole-graph fixed-point invalidation.
pub use internal_helpers.*;
```

Public facades must list exported names explicitly (`pub use internal_helpers.{Parser, Token};`), ensuring every consumer binds to stable per-name `ExportSlot` edges. Similarly, placing a type in `lib.fl` does not permit scattering anonymous `impl` blocks across arbitrary unrelated submodules of the package; use a dedicated directory module (`foo/mod.fl` + submodules) or named `impl:name`.

#### Worked Example: Splitting a Large Type Across Submodules Without Dirtying Core Files

Consider a standard library container organized as a non-package-root directory module:

```text
std/collections/vec/
  mod.fl       -- defines `pub struct Vec where ...` and core inherent methods
  iter.fl      -- defines anonymous `impl Iterator for VecIter<T>` (valid submodule of `vec/`)
  display.fl   -- defines anonymous `impl Display for Vec<T>` (valid submodule of `vec/`)
```

When a developer edits formatting logic inside `vec/display.fl`:

1. **Stage 2–3**: Only `vec/display.fl` enters source diff and local re-parse; `vec/mod.fl` and `vec/iter.fl` are completely untouched.
2. **Stage 4**: Only `BodyAstHash` of the `fmt` method changes; `HeaderAstHash` of `impl Display for Vec<T>` is identical, so `ImplSlot(Display, Vec)` stays `Clean`.
3. **Stage 5**: All callers of `Vec` across the workspace—including callers of `Display`—stay `Clean` at elaboration and verification; only the edited `fmt` function body lowers and recompiles.

#### Worked Example: Negative Dependency Isolation Under Module-Internal `use A.*;`

Suppose module `client.fl` writes:

```flurry
use upstream_a.*;

fn local_name() -> i32 { 1i32 }

fn run() -> i32 {
    -- `local_name` resolves to this module's own declaration;
    -- `helper` resolves from an outer scope, subscribing ONLY to
    -- negative dependency `ExportSlot(upstream_a, "helper") == None`.
    local_name() + helper()
}
```

| Upstream Edit in `upstream_a` | Slots Dirtied | Does `client.fl` Re-Resolve? |
|---|---|---|
| Add `pub fn unrelated() -> i32` | `ExportSlot(upstream_a, "unrelated")` | **No** — neither `local_name` nor `"helper"` changed |
| Modify body of `upstream_a.other()` | `BodyHirHash(other)` only | **No** — zero `ExportSlot` changes |
| Add `pub fn helper() -> i32` | `ExportSlot(upstream_a, "helper")` | **Yes** — negative dependency `ExportSlot(upstream_a, "helper") == None` invalidated |
| Add `pub fn local_name() -> i32` | `ExportSlot(upstream_a, "local_name")` | **No** — direct module declaration strictly shadows wildcard imports |

### 4. Strict Separation of `case def` and `open fn`

- **`case def`**: Designates custom user-defined pattern views associated with a type; its visibility and incremental index follow the owning type and its `impl` locality boundaries.
- **`open fn`** (multi-candidate function dispatch): Shares the open-world locality profile of anonymous `impl` blocks. All candidates of an `open fn` must reside within the **module declaring its primary signature** (and that module's non-package-root submodules), preventing cross-workspace candidate harvesting. The primary signature must declare the complete public contract, and every candidate is verified against it.

| Construct | Semantic Purpose | Allowed Location of Extensions | Contract Ownership |
|---|---|---|---|
| **`case def`** | Custom pattern matching view on a type | Same locality boundary as the owning type and its `impl`s | Bound to the type's pattern-view signature |
| **`open fn`** | Multi-candidate function-level dispatch | Module declaring primary signature + its non-package-root submodules | Declared completely on primary signature; every candidate checked against it |

#### Locality Boundary Examples for `open fn`

```text
format/
  mod.fl        -- declares primary `pub open fn format_item(...) -> str`
  numbers.fl    -- valid: submodule of `format/` adding numeric candidates
  strings.fl    -- valid: submodule of `format/` adding string candidates

other_mod.fl    -- rejected: unrelated module outside `format/` cannot inject
                   new candidates into `format.format_item`
```

Because every candidate of `format.format_item` lives inside the statically enumerable subtree `format/`, the compiler closes the candidate set locally without scanning unrelated modules across the package or downstream workspaces.

### 5. Structural Boundaries for Macros and `comptime`

Flurry's template macros (single-file define-before-use) and construction macros (supplied by upstream dependency packages or pre-built `scripts/`, with non-re-exportable `@use`) already provide strong stage separation. Five structural boundaries preserve Stage 3–4 local re-parsing and lazy body skipping:

1. **Delimiter balance and container enclosure**: A top-level macro expands strictly to zero or more complete top-level items and may never consume tokens outside its invocation. Any macro invoked inside a function or method body (whether a `$` template macro or `@` construction macro) must produce balanced delimiters strictly enclosed inside that body, never escaping to modify enclosing signatures. Header-scanning passes can therefore skip 100% of intra-body macro expansion.
2. **Static delimitation of raw-text `^macro4` macros**: The lexer must be able to locate the boundaries of a `^macro4` invocation statically (via balanced `{ ... }` braces) without executing the macro, preserving fast body skipping and accurate Stage 3 source diffs.
3. **Module-internal `@use M.*;` retained**: Because `@use` cannot be publicly re-exported, modules may continue to write `@use M.*;`. Combining lexical `@name` collection with sharded macro export slots prevents unrelated upstream macro edits from invalidating untouched files.
4. **Zero exemptions for macro output**: Code emitted by macros remains fully subject to the two-tier orphan rules, `open fn` locality, and the `pub use .*` ban, and affects only the container where the macro was invoked. Top-level macro output likewise participates in `HeaderAstHash` / `BodyAstHash` early cutoff.
5. **Preserve full `comptime` and macro expressiveness**: Flurry does not artificially restrict the expressive subset of `comptime` or construction macros for caching convenience; acceleration is pursued on the execution-engine side via memoization, shared incremental worlds, VM optimization, and precompilation. Tracking external side effects of construction macros shares the same managed external-input model as `build` package members.

#### Summary of Macro Incremental Impact by Kind

| Macro Kind | Scope of Definition | Stage 3–4 Header-Scan Behavior | Invalidation Scope on Edit |
|---|---|---|---|
| **Template macro (`define` / `$name`)** | Single source file (define-before-use) | Body invocations skipped during header scan | Only later items in the same file invoking `$name` |
| **Top-level construction macro (`@name`)** | Upstream dependency package or `scripts/` | Cached by `(input tokens, macro closure, managed external inputs)` | Only invocations whose inputs or macro closure changed |
| **Intra-body construction macro (`@name`)** | Upstream dependency package or `scripts/` | 100% skipped during header scan (balanced & enclosed) | Only the enclosing function body (`BodyAstHash`) |
| **Raw-text macro (`^macro4 { ... }`)** | Upstream dependency package or `scripts/` | Statically delimited by balanced `{ ... }` without running macro | Local to the enclosing item/body |

### 6. Unidirectional Package Dependency Isolation (Semantic Foundation for Lazy Upstream Loading)

- **Downstream packages can never retroactively influence upstream type checking or coherence**: Once an upstream package (such as `builtin`, `std`, or a third-party dependency) completes type checking, coherence validation, and signature/implementation freezing within its own dependency closure, it forms a **sealed read-only world**. No declaration, named `impl:name`, `derive`, or build setting in a downstream package may retroactively alter an upstream package's exported semantics or coherence verdicts.
- Combined with the two-tier orphan rule ladder and the ban on `pub use .*`, unidirectional isolation allows downstream builds to completely abandon eager whole-sysroot scanning—never re-checking thousands of unreferenced upstream signatures, defaults, constants, or interfaces. Compilation work drops from $O(|\text{entire workspace} + \text{sysroot}|)$ to $O(|\text{closure actually touched by the current edit}|)$.

### Summary Matrix of the Six Language Locality Constraints

| # | Locality Constraint | Global Coupling Eliminated | Incremental Dependency Bound |
|---|---|---|---|
| **1** | Self-contained public interfaces (`pub fn` / `open fn` / `trait`) | Cross-module body-driven signature/effect inference | Downstream depends strictly on `HeaderHirHash` |
| **2** | Ban `pub use A.*;`; sharded `ExportSlot` + negative deps | Cross-module wildcard fixed-point resolution | Single-pass export closure + per-name slot invalidation |
| **3** | Two-tier orphan ladder + named `impl:name` / `derive:name` | Whole-package scanning for anonymous `impl` / `derive` | Module subtree for anonymous; point-to-point `ExportSlot` for named |
| **4** | `open fn` candidates confined to signature subtree | Cross-workspace dispatch candidate harvesting | Closed local subtree under declaring module |
| **5** | Balanced enclosed body macros + static `^macro4` bounds | Running body macros during signature header scan | 100% lazy body skipping in Stages 3–4 |
| **6** | Unidirectional package dependency isolation | Retroactive downstream coherence / check changes | `O(\|touched closure\|)` lazy `O(1)` upstream `.flimg` pull |

---

## 4. Five End-to-End Acceleration Pillars Toward Millisecond Feedback

Local caching, DOD layouts, and multi-core scheduling alone optimize traditional batch compilers; sustaining tens-of-milliseconds interactive feedback across large workspaces and rich standard libraries requires five cooperating pillars:

```mermaid
flowchart LR
    P1["1. Demand-Driven Upstream<br/>O(1) Lazy Pull"] --> Target["Millisecond Incremental Feedback"]
    P2["2. DOD Layout & Parallelism<br/>SoA + mmap + Bump Arena"] --> Target
    P3["3. Resident Streaming Service<br/>Shared CLI/LSP + FS Watcher"] --> Target
    P4["4. Per-Fn Verify & Fast VM<br/>fcu_verify + COW + AOT Macros"] --> Target
    P5["5. Fast Dev Backend & Linker<br/>Cranelift/Native + ABI Sharing + lld/mold"] --> Target
```

1. **Fully demand-driven upstream isolation**: Relying on unidirectional package isolation, downstream compilation never eagerly traverses all declarations of frozen upstream packages; it pulls only the exact referenced `DefId` or `(Trait, TypeHead)` slot in `O(1)` from read-only mapped images.
2. **DOD memory/disk isomorphic layout and module/function lock-free parallelism**: Represents `Term`, `Expr`, AST, HIR, and slot tables using 32-bit position-independent handles, SoA hot/cold splits, and zero-copy `mmap` immutable images, paired with thread-local bump arenas for lock-free function-level parallelism (see [DOD Data Layout, Isomorphic Persistence, and Parallelism](dod-and-parallelism.md)).
3. **Resident Streaming Service**: Shares a single warm daemon process between CLI commands (`luna check`, `luna build`, `luna test`) and LSP editors. The sysroot and unchanged upstream closures stay resident in memory while OS file-system watchers stream dirty marks through the five-stage funnel immediately upon save, eliminating cold process startup, full-tree `stat` scans, repeated binding, and cold page faults.
4. **Per-function verification sinking and `comptime` engine acceleration**:
   - Leveraging self-contained public memory-effect and reachability contracts, `flow`, `purity`, and `cleanup` checks sink out of legacy whole-package post-processing directly into each function's parallel work unit (`fcu_verify` / `FnVerificationSummary`), issuing per-function verification certificates in place without whole-package deep copies.
   - Without narrowing `comptime` or macro expressiveness, engine-side acceleration combines a resident shared incremental `RequiredWorld`, cross-session memoization of `pure comptime fn` keyed by `(BodyHash, NormArgsHash)`, a DOD VM (compact bytecode, tagged values, validation marks eliminating repeated `O(N)` re-scans, and unique-reference in-place COW), and host AOT precompilation or lightweight JIT for `scripts/` construction macros and heavy `derive` generators.
5. **Fast development-mode backend, ABI-identical monomorphization sharing, and fast/incremental linking**:
   - Development workflows (Debug builds and `luna test`) can target a fast direct-to-machine-code backend (such as Cranelift or a native backend lowering directly from IIR), reserving LLVM for `-O2` / `-O3` release builds.
   - At code generation, monomorphic instances sharing an identical physical ABI representation (such as `Vec<*T>` across distinct pointer pointee types, or runtime-dependent types sharing an identical layout `TypeCore`) share compiled code to curb monomorphization bloat.
   - Pairing fine-grained Code Generation Unit (CGU) caches with fast linkers (`lld` / `mold`) lays the groundwork for development-mode incremental in-place binary patching.

---

## 5. Companion Topic Index

| # | Companion Specification | Status | Scope |
|---|---|---|---|
| **1** | [DOD Data Layout, Isomorphic Persistence, and Parallelism](dod-and-parallelism.md) | **Published** | 64B cache-line SoA layout, `1+31` position-independent handles, two-tier `Term` interning, `mmap` safety and chunked checksums, per-function parallel scheduling, and deployed pure-FCU status |
| **2** | Unified Managed Side-Effect Model for `comptime` and `build` | **Planned** | Unifies external input tracking and cache invalidation contracts across construction macros, build scripts, and `build` package members |
| **3** | Streaming Service Protocol and Scheduling | **Planned** | Daemon lifecycle management, OS file-system event ingestion into Stage 2, cooperative cancellation, deterministic diagnostic aggregation, and shared memory-state protocol between IDE and CLI clients |

For the operational query-execution protocol, cycle diagnostics, and FCU `.flimg` caching details that realize this architecture, continue to [Incremental Queries and Diagnostics](incremental-queries.md).
