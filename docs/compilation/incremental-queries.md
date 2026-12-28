# Incremental Queries and Diagnostics

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/compilation/incremental-queries.md)

## Overview

Editing the body of a function should not unconditionally re-typecheck every caller; conversely, editing a function's public interface must never allow callers to keep relying on stale semantic verdicts.

Incremental queries record exactly which semantic inputs and premises a result depended upon. Cache reuse is justified strictly because every recorded input and premise still holds—never merely because a filename or hash slot happened to stay the same.

For the overarching Push-Pull architecture, five-stage incremental filter funnel, and the six language locality constraints (`glob import`, two-tier orphan rules with named `impl:name` / `derive:name`, `open fn`, and macro boundaries), see [Incremental Compilation Architecture and Language Locality Constraints](incremental-architecture.md).

## Syntax

```text
function -> pure? comptime? inline? (unsafe | spec | verified | atomic)? fn id(parameter*) (-> result)? clauses? (block | (= expr))?
const_def -> const id (: expr)? = expr
```

Flurry source code contains no dedicated syntax for individual compiler queries. The compiler is free to partition internal query boundaries as needed, provided it preserves the exact semantics of functions, types, stages, and package build instances.

## Formal Specification

### Reusable Results and Invalidation Contracts

A cached query result may be reused only when restoration preserves complete semantic fidelity:

- **Full restoration**: Reusing a cached entry must restore not only the value/IR payload, but also its transitive dependencies, proved trait/contract evidence, and associated diagnostics.
- **Zero transient state in frozen results**: A frozen query result must never retain references to a prior session's live inference variables, active wait tickets, suspended continuations, or ephemeral local IR handles.
- **Comprehensive input invalidation**: Any change to a referenced type, attribute, implementation world, or actually read build input forces revalidation of dependent queries. `build` defaults to the host pipeline; target-library configurations participate in dependencies strictly along explicit read edges.
- **Impure execution cannot be elided by value equality**: If a query encapsulates an impure `comptime` execution explicitly required by the source program, the compiler may never skip re-executing that call merely because it returns a comparable value. Even memoization of `pure` computations must obey exact input-identity and dependency contracts.

### Four Distinct Identity Domains

Correct incremental invalidation requires keeping four identity concepts strictly separate:

| Identity Domain | Responsibility | Persistent Across Sessions? |
|---|---|---|
| **Declaration identity (`DefId` / `StableDefHash128`)** | Identifies which item in which package/module was defined | Yes (via content/path fingerprint) |
| **Language runtime identity** | Identifies a runtime value in a `quote` runtime-dependent type | Abstracted as explicit binder/parameter when frozen; never a concrete runtime pointer |
| **Internal node index** | Compact handle inside one AST/HIR/IR container | Valid only within its immutable image/container |
| **Cross-edit cache locator** | Locates prior cache entries after source edits | Re-verified on load; never proves semantic equivalence on its own |

Two hard safety boundaries follow directly from this table:

- A process-local memory address can never serve as a stable semantic identity in a subsequent compilation session.
- A cache locator helps find candidate cached work after edits, renames, or file moves, but **never** proves on its own that two distinct declarations represent the same type. Reusing work across renames or moves requires re-verifying full declaration identity and dependencies—never merging declarations based on textual similarity.

### Failure Propagation and Real Dependency Cycles

- **Failures never disguise themselves as valid artifacts**: A missing mandatory result can never be replaced by stale cache data, a synthetic default value, or a placeholder success marker. Cached failures may be reused to replay accurate diagnostics, but must never serve as valid credentials for code generation.
- **Signature recursion vs. real value cycles**: Ordinary mutually recursive functions check legally against each other's already-established signatures. By contrast, when a concrete computation (such as constant evaluation or `comptime` type calculation) genuinely requires its own not-yet-produced value, the query engine must report the exact concrete dependency cycle—never treating an "in-progress" state as a completed proof.

| Situation | Cycle Kind | Required Query Behavior |
|---|---|---|
| `is_even` calls `is_odd` and vice versa | Ordinary signature reference | Succeeds via signature contract queries (no cycle) |
| `FIRST` reads `SECOND` which reads `FIRST` | Concrete value evaluation cycle | Rejects immediately with exact cycle path (`FIRST -> SECOND -> FIRST`) |
| `TypeA` contains `?*TypeA` | Pointer indirection over recursive struct | Succeeds; pointer layout query does not wait on pointee by-value layout |
| `struct Bad { next: Bad }` | Infinite by-value layout cycle | Rejects with exact layout dependency cycle |

## Common Examples

### Separating Body Edits from Interface Edits

```flurry
use std.prelude.*;

fn adjust(value: i32) -> i32 {
    value + 1
}

fn show_adjusted(value: i32) {
    println("{}", adjust(value));
}
```

Suppose the literal `1` inside `adjust` is changed to `2`:

| Downstream Stage for `show_adjusted` | Affected by `adjust` Body Edit? | Reason |
|---|---|---|
| **Elaboration / type checking** | **No** (Early Cutoff) | `show_adjusted` depends only on `adjust`'s unchanged public signature `fn(i32) -> i32` |
| **Codegen (non-inlined call)** | **No** (re-link only) | Call ABI to `adjust` is unchanged; only `adjust`'s object code rebuilds |
| **Codegen (if backend inlined `adjust`)** | **Yes** | Inlining recorded a dependency on `adjust`'s body IR, forcing `show_adjusted`'s codegen to rerun |

Thus, "caller type checking stayed valid" does **not** automatically imply "final machine code stayed valid." Whenever parameters, return types, memory/reachability contracts, or any other actually observed interface detail changes, dependent consumers re-validate and re-check accordingly.

### Build Configuration Reads Are Tracked Inputs

```flurry
const TRACE_ENABLED: bool = build.mode matches .debug;

fn trace_enabled() -> bool {
    TRACE_ENABLED
}
```

Switching the owning build instance between `.debug` and `.release` directly changes `TRACE_ENABLED`. The query engine must record the read of `build.mode` scoped to this package's build instance; it may never restore a same-named constant cached under another package or a different build configuration.

### Negative-Dependency Invalidation When Adding a New Implementation

```flurry
trait Label {
    fn label(*self) -> str;
}

struct Item {
    id: u32,
}

impl Label for T
where T
{
    fn label(*self) -> str {
        "generic"
    }
}

fn show_item(item: *Item) -> str {
    item.label()
}
```

On the first build, checking `show_item` queries `ImplSlot(Label, Item)` and finds **no specialized implementation**, falling back to the blanket `impl Label for T`. Crucially, the query records a negative dependency on `ImplSlot(Label, Item)`'s version. If a later edit adds `impl Label for Item`, `ImplSlot(Label, Item)` changes, immediately invalidating `show_item` so it re-resolves to the more specific implementation instead of serving a stale cached call to the blanket `impl`.

### Rejected Example: Value Computation Cycles Cannot Be Broken With Placeholders

The following standalone declaration pair is rejected:

```flurry
const FIRST: u32 = SECOND + 1;
const SECOND: u32 = FIRST + 1;
```

Evaluating `FIRST` demands `SECOND`, which in turn demands `FIRST`. The query engine detects the active cycle and emits a diagnostic explaining the exact dependency path (`FIRST -> SECOND -> FIRST`) rather than returning a placeholder `0u32` on the second visit and falsely reporting both constants initialized.

### File Moves and Declaration Renames Must Re-Verify Semantic Identity

Suppose a workspace contains two distinct modules `net/token.fl` and `auth/token.fl`, each defining a `struct Token { raw: u64 }`:

1. Even though both structs share identical source text (`struct Token { raw: u64 }`), their `StableDefHash128` identities incorporate their owning package and module paths, so they remain strictly distinct types.
2. If a refactoring moves `net/token.fl` to `wire/token.fl`, a cache locator may locate prior parse/body artifacts for potential reuse only **after** re-verifying full declaration identity and all downstream import dependencies.
3. The cache never silently merges `net.token.Token` with `auth.token.Token` based on textual equality or matching layout size.

### Tracked Semantic Inputs vs. Excluded Environment Noise

A deterministic content fingerprint must include every semantic input that can affect compilation while excluding host-specific noise that would defeat cross-build caching:

| Input Source | Included in Package Fingerprint? | Reason |
|---|---|---|
| Compiler binary / ABI version | **Yes** | Guarantees `.flimg` layout and semantic compatibility |
| Upstream package dependency topology & direct dep digests | **Yes** | Captures exact closed upstream Merkle closure |
| Canonicalized module source text | **Yes** | Detects any source modification deterministically |
| External language-item bindings (`language-items.conf`) | **Yes** | Changes builtin/protocol resolution targets |
| Target platform (`TargetData`) | **Yes** | Governs pointer width, alignment, ABI, and intrinsics |
| Package-scoped `build.mode` / `build.target` / `build.package_metadata` | **Yes** | Filtered strictly to the package's semantic identity |
| File modification timestamps (`mtime`), unrelated shell env vars, absolute workspace path | **No** | Prevents spurious cache misses across clean checkouts or CI machines |

## Key Differences from Rust, Zig, C, and C++

- **Rust**: `rustc` organizes demand-driven compilation and incremental reuse around typed queries and dependency graphs ([Rust Queries](https://rustc-dev-guide.rust-lang.org/query.html)). Flurry's query contract additionally tracks frozen residual `comptime` computations and explicit runtime-dependent type substitutions across query boundaries.
- **C, C++, and Zig**: C and C++ builds typically schedule recompilation around translation units and build-system dependency files, while Zig instantiates code per compilation inputs. In Flurry, neither source-file boundaries nor individual functions dictate a single mandatory physical cache unit; the language specification never makes program legality depend on a particular compiler's physical caching granularity.

## Runtime Implementation Design Guidance

- **Artifact consistency across cached checks**: The final executable must link only artifacts matching the current build instance. Reusing a caller's type-check result must never cause the linker to bind against a stale object file or mismatched ABI from an earlier build; typed interfaces, compiled code units, and runtime library versions are bound together by build delivery fingerprints.
- **No captured runtime objects in cache entries**: Cached type descriptions, trait evidence, and verification summaries never embed concrete runtime objects from a previous execution. Shared templates rebind cleanly inside the current build's environment, and concrete runtime values are always acquired by the generated program via its parameter and capture plans.

## Compiler Implementation Guidance

### Three Distinct Dependency Structures

| Structure | Responsibility | Lifetime |
|---|---|---|
| **AST / HIR containment tree** | Describes syntactic nesting and semantic program structure | Per parsed file / lowered module |
| **Local goal dependencies** | Drives blocked work (unannotated lambdas, pending candidates) inside one elaboration region | Ephemeral per-body arena |
| **Persistent query dependencies** | Validates whether stable cross-declaration artifacts can be reused across edits and sessions | Persisted in incremental graph / `.flimg` |

Not every local field read should become a global query, and not every expression should be persisted individually. Implementations should anchor persistent query boundaries at natural stable-interface checkpoints—declaration headers, bodies, verification summaries, and concrete instances—and refine further only where profiling justifies the bookkeeping cost.

When a large composite result has an unchanged field, reusing consumers that depend only on that field requires a **tracked projection query** or an **independent result boundary**. Hashing the entire composite structure as one blob never yields field-level incremental cutoff automatically.

### Query Execution Flow

```mermaid
flowchart TD
    A["Request query(key)"] --> B{"Cached Entry Exists?"}
    B -->|"Yes"| C["Validate All Recorded Dependencies & Premises"]
    C -->|"Still Valid"| D["Restore Result, Evidence & Remapped Diagnostics"]
    C -->|"Stale"| E{"Active Cycle on key?"}
    B -->|"No"| E
    E -->|"Yes"| F["Report Concrete Dependency Cycle"]
    E -->|"No"| G["Compute in Fresh Local Region (Single-Flight)"]
    G --> H["Enforce Freeze Boundary Gate"]
    H --> I["Record Observed Deps (Positive + Negative) & Fingerprint"]
    I --> J["Publish Immutable Success or Failure Entry"]
```

### Query Execution Protocol

```text
query(key):
    if an entry is available:
        validate every relevant dependency and premise
        if still valid:
            restore result and required diagnostics/artifacts
            return result
    if this request forms a real unresolved result cycle:
        report the dependency path
    result = compute in a fresh local region
    require a valid frozen boundary before publication
    record observed dependencies and result fingerprint
    publish success or failure with its evidence
```

Three subtle invariants protect query soundness:

1. **Record negative lookups**: Dependencies must cover actually read signatures, implementation candidate worlds, stages (`phase`), type substitutions, attributes, build configurations, and target inputs. When an index lookup returns "no matching candidate," the query **must** record a dependency on the relevant implementation-set version (or `ExportSlot` / `ImplSlot` absence)—not merely on hits—so newly added implementations properly invalidate prior negative conclusions.
2. **Single-flight sharing with independent consumer cancellation**: Concurrent requests for the same `key` may share one active producer task, but consumer cancellation must be managed separately from producer ownership. One consumer cancelling (for instance, an IDE request superseded by a new keystroke) must never leave another active consumer holding a half-computed or silently truncated result.
3. **Mandatory freeze gate**: Every value published into the shared query cache passes through the freeze invariant check so zero transient local solver references can escape.

### Diagnostics and Error Recovery

Three invariants guarantee that incremental caching never degrades diagnostic accuracy or allows broken code to reach codegen:

1. **Deterministic provenance and deduplication**: Every diagnostic retains its original definition span, current call/instantiation chain, macro/generation provenance, and relevant dependency path. Deduplication keys on the logical error and its effective semantic context—never on non-deterministic arrival or printing order across worker threads.
2. **Poisoned error placeholders**: Synthesized error placeholders allow IDE features to continue analyzing unrelated declarations after an error, but every placeholder must propagate a failure taint flag so it can never pose as a valid type, trait evidence, or IIR input.
3. **Span remapping on cached diagnostics**: When replaying a cached diagnostic after unrelated edits shifted line numbers elsewhere in the file, remap relative spans against current source origins so diagnostics never point to stale text coordinates.

| Recovery Artifact | Permitted in IDE Analysis? | Permitted in Codegen / Artifact Delivery? |
|---|---|---|
| Poisoned error type / placeholder | Yes (isolates unrelated items) | **Forbidden** (taint blocks IIR and backend) |
| Cached failure diagnostic | Yes (replayed with remapped spans) | **Forbidden** (halts build wave) |
| Verified frozen `BodyIr` + `FnVerificationSummary` | Yes | **Yes** |

### Acceptance Coverage and Complexity Caveat

Incremental query test suites must cover all eight behavioral scenarios:

1. **Zero-edit full cache hit** (verifying all cached artifacts and diagnostics restore intact);
2. **Function-body-only edit** (verifying interface Early Cutoff + targeted body rebuild);
3. **Public interface edit** (verifying downstream consumer re-validation);
4. **Newly added `impl` or declaration** (verifying negative-dependency invalidation);
5. **Build configuration change** (`build.mode`, target metadata, or package metadata);
6. **Failure-to-fix recovery** (verifying cached error entries clear cleanly once fixed);
7. **Missing or deleted artifact recovery** (rebuilding missing outputs without crashing);
8. **Concurrent cancellation followed by immediate retry** (verifying single-flight safety).

Tests should log exactly which queries recomputed and *why*, confirming that cache hits restore full evidence and diagnostics.

For a **fixed** dependency graph, invalidation propagation is proportional to visited dirty nodes and edges; however, recomputation solving and `comptime` execution carry their own costs, and source edits can add/remove candidates and instances that change graph size. Therefore, fixed-graph traversal complexity must never be quoted as a blanket bound for total incremental build latency.

### Package-Level Incremental Builds, Pure FCU Queries, and Zero-Copy `.flimg` Persistence

The compiler operates on a pure FCU (Function/Unit-granular Compilation Unit) architecture (`semantic_pool`, `body_ir`, `fcu`, `fcu_elab`, `fcu_verify`, `fcu_iir`), replacing legacy `elaboration::Checker`, `nir::Package`, and hand-written `.flpkg` serialization caches:

1. **Closed upstream partitioning and Tarjan SCC wave scheduling**:
   - **Closed upstream partition (`partition_closed_upstream`)**: Starting from the entry package `primary`, walk reverse dependency edges to mark the mutable downstream set `D`; all remaining packages form an upwardly closed set `B` (such as the six sysroot builtin packages or untouched workspace/third-party dependencies) where no package in `B` depends on any package in `D`.
   - **SCC condensation and wave parallelism (`schedule_package_waves`)**: Tarjan's strongly connected components algorithm condenses mutually visible package cycles into an acyclic DAG scheduled in parallel topological waves. Any failure within a wave halts subsequent waves, and all diagnostics and emitted artifacts are re-sorted deterministically into canonical declaration order.
2. **Content-addressed fingerprints and zero-copy `.flimg` images**:
   - A deterministic content fingerprint aggregates:
     - Compiler version,
     - Upstream package topology,
     - Canonicalized source text,
     - External binding configuration (`language-items.conf`),
     - Target platform `TargetData`,
     - Package-scoped `build.mode` / `build.target` / `build.package_metadata`, and
     - Direct dependency digests.
   - Upstream semantic artifacts are stored as 4KB page-aligned, content-addressed, atomically `rename`d read-only `.flimg` images (`MappedFlimg`) mounted via zero-copy `mmap`. CLI and environment controls include `--cache-dir <path>`, `--no-cache` (`LUNA_NO_CACHE`), and `-j` / `--jobs <count>` (`LUNA_JOBS`).
3. **Function-level single-flight queries and `DepGraph` Early Cutoff**:
   - Every `AnalUnit` (declaration signature, struct layout, function body `UnitElab`, and per-function `FnVerify` producing `FnVerificationSummary`) executes under single-flight concurrency via `UnitSlot`. When editing a function body leaves its public signature and verification summary hash unchanged, `DepGraph` triggers immediate Early Cutoff and skips downstream recomputation. For full implementation-level contracts, see [FCU Architecture Overview and Roadmap](fcu-architecture/00-overview-and-roadmap.md).

#### Pure-FCU Query Unit Reference Table

| `AnalUnit` Kind | Primary Inputs | Output Artifact | Early Cutoff Boundary |
|---|---|---|---|
| **Declaration signature** | Parsed item header + resolved `ExportSlot` targets | Frozen typed signature & contracts (`HeaderHirHash`) | Unchanged `HeaderHirHash` shields all callers |
| **Struct / enum layout** | Field types + `^attrs.packed.*` / layout attributes + `TargetData` | Verified field offsets, size, alignment | Unchanged layout digest shields size/offset consumers |
| **Function body (`UnitElab`)** | Body HIR + callee signatures + `ImplSlot` / `BlanketList` versions | Immutable SoA `BodyIr` + local diagnostics | Unchanged `BodyIr` hash shields `FnVerify` and codegen |
| **Function verification (`FnVerify`)** | `BodyIr` + callee `FnVerificationSummary` / public memory contracts | `FnVerificationSummary` (flow / purity / cleanup certificate) | Unchanged summary hash shields upstream/downstream callers |
| **Concrete instance (`IirUnit`)** | Frozen definition + concrete `comptime` arguments + `TargetData` | Validated high-level IIR ready for host/projection backend | Unchanged IIR fingerprint skips backend lowering |

#### Worked Closed-Upstream Partitioning and Tarjan Wave Schedule

Consider a workspace where `app` (`primary`) depends on `net` and `json`, both depend on `std`, and the six sysroot packages form the closed base:

```mermaid
flowchart TD
    subgraph ClosedUpstream["Closed Upstream Set B (Zero-Copy mmap .flimg)"]
        W0["Wave 0 SCC: builtin, meta, build, attrs, std, verification"]
    end
    subgraph ActiveDownstream["Active Downstream Set D (Incremental FCU Units)"]
        W1A["Wave 1: net"]
        W1B["Wave 1: json"]
        W2["Wave 2: app (primary)"]
    end
    W0 --> W1A
    W0 --> W1B
    W1A --> W2
    W1B --> W2
```

1. `partition_closed_upstream` identifies `B` (all sysroot packages plus any unmodified third-party packages) and mounts their read-only `.flimg` images directly via `MappedFlimg` with zero re-elaboration.
2. `schedule_package_waves` runs `net` and `json` concurrently in Wave 1, halting before Wave 2 if either fails.
3. Within `app` in Wave 2, each `AnalUnit` executes single-flight via `UnitSlot`; unmodified functions hit `DepGraph` Early Cutoff immediately.

#### Worked Single-Flight & Cancellation Scenario

Suppose an IDE editor and a background `luna check` task concurrently query `UnitElab(fn_parse)` on two worker threads:

1. **Thread A** acquires `UnitSlot(fn_parse)` in state `Computing` and begins elaborating `fn_parse` inside its thread-local Bump Arena.
2. **Thread B** arrives for the same key, observes `Computing`, and registers as a co-waiter on `UnitSlot(fn_parse)` rather than duplicating elaboration work.
3. The user types a new character, cancelling **Thread A**'s outer IDE request token. Because **Thread B** still holds an active consumer reference, the producer completes cleanly instead of aborting mid-flight and handing Thread B a truncated result.
4. Once `UnitSlot(fn_parse)` publishes its frozen immutable `BodyIr`, Thread B receives the complete verified artifact while the superseded IDE session discards its old handle and starts a fresh revision on the new source snapshot.
