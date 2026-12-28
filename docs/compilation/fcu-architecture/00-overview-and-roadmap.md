# 00 — Flurry FCU Target Architecture Overview, Unified Contracts & Implementation Roadmap

**Languages:** English · [简体中文](../../../i18n/zh-CN/docs/compilation/fcu-architecture/00-overview-and-roadmap.md)

> [!IMPORTANT]
> This specification series defines the **target end-state architecture** of the Flurry compiler middle-end and downstream pipeline (`SemanticPool` / `Fcu` / `BodyIr` / `ComptimeVm v2` / `FnVerify` / `IirUnit` / `.flimg`). It is engineered directly for final delivery, **permanently eliminating whole-world `nir::program::Package` and `iir::Package` containers**, with hard acceptance gates of a **20x speedup on `luna check`** and a **16x reduction in peak RSS memory**.

---

## 1. Performance and Memory Acceptance Targets (Hard Red Lines)

All architectural decisions in this series are measured against a unified benchmark baseline: `tmp/json_bench/complex/flurry/` (a 1,300-line primary source file importing `json_kit` and the 6 built-in packages, measured on an AMD Ryzen 9 9950X3D 16C/32T workstation) together with the `packages/json_kit` test suite.

| Scenario | Legacy Baseline (`dev @ f0b2fe8a`) | End-State Target (20x Speedup) | Primary Eliminations |
|---|---|---|---|
| **Cold-start `luna check complex/flurry`** | `22.51 s` / **`8,062 MiB`** RSS | **`<= 1.10 s`** / **`<= 500 MiB`** RSS (projected ~0.99 s / ~375 MiB) | Eliminate `fork_worker_checker` (+3.24 GiB), eliminate 19× `cleanup_scratch_package` (+3.58 GiB / 14.2 s), eliminate 24,228× `prepare_required_root` (8.8 CPU-s), raise `OpenInstance` hit rate from 2% to >90% |
| **Warm upstream + 1-line leaf edit `luna check`** | `20.74 s` / **`8,014 MiB`** RSS | **`<= 150 ms`** / **`<= 250 MiB`** RSS (projected 56–102 ms) | Zero-copy `.flimg` `mmap` mounting of upstream packages + pooled `DepGraph` exact early cutoff |
| **Cold-start `luna build complex/flurry --release`** | `37.58 s` | **`<= 3.5 s`** (warm incremental **`<= 0.6 s`**) | Direct LLVM-C parallel CGU emission + ThinLTO cache (eliminating the 16.4 s single-module textual `.ll` optimization bottleneck) |
| **Warm `luna test packages/json_kit`** | `56.19 s` / `5,788 MiB` RSS | **`<= 1.8 s`** (single dirty test **`<= 0.4 s`**) | Shared library CGU `.flobj` cache + isolated per-shard test CGUs |

### 1.1 Root-Cause Coupling Behind the Legacy Bottlenecks

The legacy compiler's time and memory curves did not arise from isolated micro-inefficiencies; they compounded from a single architectural constraint—representing semantic state as mutable, whole-world heap trees owned by `nir::program::Package` and `iir::Package`:

1. **Whole-world duplication across concurrency boundaries**: Because the legacy `Checker` could not be shared immutably across worker threads, parallel body elaboration forked worker-local checker snapshots (`+3.24 GiB`), allocated conflicting local IDs, captured 30-field worker deltas, and merged them sequentially on the main thread via tree rewriting. Downstream cleanup and verification then repeated the same duplication by materializing private `cleanup_scratch_package` copies across 19 primary entry roots (`+3.58 GiB` and `14.2 s`), cloning the entire 6-package sysroot whenever a generated enum appeared.
2. **Repeated miniature package assembly during comptime evaluation**: Calling `prepare_required_root` rebuilt miniature `nir::Package` snapshots, re-ran contract inheritance and phase inspection, and spun up fresh heap-allocated bytecode sessions 24,228 times in a single check run (`8.8 CPU-s`), turning localized compile-time queries into repeated transitive graph clones.
3. **Call-site identity leakage in instantiation keys**: Embedding raw call-site `RuntimeId` handles inside open-function keys fragmented caches whenever containers carried runtime-dependent allocators (`quote .allocator`), depressing `OpenInstance` cache hit rates to ~2% and forcing identical container methods to be re-elaborated dozens to hundreds of times.
4. **Monolithic serialization and codegen**: Eagerly decoding whole-world binary caches on every process invocation and serializing the entire reachable program into a single textual `.ll` module serialized LLVM optimization onto one CPU core (`16.4 s`) and prevented cross-run object reuse during `luna test`.

### 1.2 End-to-End Latency and Memory Budget Sources

To keep all four hard red lines independently observable and regression-localized, each acceptance target maps directly to concrete subsystem budgets defined in the companion specifications:

| Acceptance Dimension | Architectural Budget Source | Responsible Subsystems & Specs |
|---|---|---|
| **Cold `luna check` peak RSS `<= 500 MiB`** | `SemanticPool` + concurrent `InferenceArena` peak `~42 MiB` (`01` §8); bounded `Fcu` metadata/index/graph tables; `BodyIr` released immediately after `FnVerify` under `BodyIrBudget` backpressure (`<= 24 MB` check / `<= 64 MiB` build per `02` §6.2), never retaining whole-package bodies in RAM | [`01-semantic-pool.md`](01-semantic-pool.md) §8, [`02-fcu-and-concurrency.md`](02-fcu-and-concurrency.md) §6.2, [`03-body-ir-and-comptime.md`](03-body-ir-and-comptime.md) |
| **Cold `luna check` wall time `<= 1.10 s`** | 32/64-bit `Copy` `TermId`/`TypeRef` handles eliminate recursive deep copies and `Term::eq`; hole-canonical `OpenInstanceKey` cuts open-function re-elaboration by 10x–20x; single-flight work-stealing scheduler saturates multi-core CPUs; `ComptimeVm v2` eliminates interpreter allocations and hot-loop overhead | [`01-semantic-pool.md`](01-semantic-pool.md), [`02-fcu-and-concurrency.md`](02-fcu-and-concurrency.md), [`03-body-ir-and-comptime.md`](03-body-ir-and-comptime.md) |
| **Warm dirty-leaf 1-line edit `<= 150 ms`** | Upstream 6 built-in packages and `json_kit` mount via 4 KB page-aligned zero-copy `.flimg` `mmap` (zero decoding, demand-paged); `DepGraph` compares per-`AnalUnit` fingerprints and `FnVerificationSummary.summary_hash` to trigger immediate early cutoff when signatures and summaries are unchanged | [`01-semantic-pool.md`](01-semantic-pool.md) §2.4, [`02-fcu-and-concurrency.md`](02-fcu-and-concurrency.md), [`04-downstream-no-package.md`](04-downstream-no-package.md) |
| **Release build `<= 3.5 s` / warm `luna test <= 1.8 s`** | On-demand `MonoKey -> IirUnit` lowers directly through LLVM-C into parallel CGUs with ThinLTO incremental cache and shared-library `.flobj` cache; test entries split into isolated test-shard CGUs so editing one test recompiles only a tiny shard | [`04-downstream-no-package.md`](04-downstream-no-package.md) |

---

## 2. Specification Map

The four foundational specifications in this directory align down to individual struct layouts, handle bit widths, concurrency protocols, and binary serialization contracts:

| Document | Core Topic | Key Delivery Contracts |
|---|---|---|
| [`01-semantic-pool.md`](01-semantic-pool.md) | **`SemanticPool` & Two-Layer Type Representation** | Unified 32-bit `[lane: 8 \| local_idx: 24]` handles (upgraded and finalized in `01` §2.2 to a `1+31` paged virtual address space with zero-overhead `?TermId` niche), chunked append-only `PoolLocal` + 64-way lock-free-read `Shard`, unspecialized `RawTag(u8)` SoA encoding for all 62 `nir::Term` variants, `TypeRef { core, env }`, `OpenInstanceKey` hole canonicalization, `InferenceArena`, `PtcWorld`/`LayoutWorld`/`TypeIdWorld` |
| [`02-fcu-and-concurrency.md`](02-fcu-and-concurrency.md) | **`Fcu`, `PerThread`, `UnitElab` & Concurrent Query Engine** | Complete disposition of all 264 legacy `Checker` fields, three-tier `Fcu` / `PerThread<'fcu>` / `UnitElab<'pt>` ownership, `LocalUndoLog`, 24 `AnalUnit` kinds, 16 B atomic single-flight `UnitSlot`, cross-thread `WaitGraph` deadlock/cycle detection, work-stealing scheduler, pooled `DepGraph` early cutoff |
| [`03-body-ir-and-comptime.md`](03-body-ir-and-comptime.md) | **Flat SoA `BodyIr` & `ComptimeVm v2`** | Lossless flat SoA encoding of all 166 `ExprKind` and 20 `Pattern` variants (18–22 B/node hot region), streaming release and `BodyIrBudget` backpressure; **`ComptimeVm v2`**: 64-bit `ComptimeVal` (57-bit immediates + `RotatedF64` + local `ArenaHandle`), evaluation-local reclaimable `ComptimeArena` (zero `SemanticPool` pollution in loops + `max_arena_bytes`/`max_steps` guardrails), `NSBC`-style fixed-width 32-bit register bytecode `ComptimeBc` (zero `EVAL_EXPR_NODE` fallback + `SuspendedVmFrame`), three-tier execution ladder (Tier 0 direct interpreter + Tier 1 `ComptimeBc` + Tier 2 zero-LLVM W^X `x86_64` Baseline/Loop-OSR JIT), pointer-free `ComptimeSlots` value references, `MemoizedCall`, CMTT, and transactional type synthesis |
| [`04-downstream-no-package.md`](04-downstream-no-package.md) | **Eliminating `nir::Package`, `FnVerify`, Direct `IirUnit`/LLVM & `.flimg`** | Complete migration/deletion inventory of all 43 legacy `nir::Package` fields, 96 B Pod `FnVerificationSummary` (including `stack_bytes`), on-demand `FnVerify` + private recursive local Tarjan SCC, `MonoKey -> IirUnit`, direct LLVM-C parallel CGU/ThinLTO, 4 KB page-aligned zero-copy `.flimg` images |

### 2.1 End-to-End Compilation Lifecycle Across the Four Specifications

A single compilation session progresses without ever constructing a whole-world mutable package:

1. **Mount & Index (`01`, `04`)**: Upstream packages (`builtin`, `meta`, `build`, `attrs`, `std`, and cached workspace libraries) are mapped read-only via 4 KB page-aligned `.flimg` images. Primary package files are parsed and lowered into immutable file-scoped HIR slabs, with deterministic `DeclId` assignment across `(PackageId, sorted FilePath, item order)`.
2. **Demand-Driven Parallel Elaboration (`02`)**: Worker threads hold lightweight `PerThread<'fcu>` handles referencing a single shared `&'fcu Fcu`. Any declaration signature, nominal layout, trait impl lookup, or body check is requested through `ensure_*`, which claims a 16 B atomic single-flight `UnitSlot`, registers exact `DepGraph` edges, and guards against cross-thread cycles via `WaitGraph`. Speculative probing stays strictly stack-local inside `UnitElab<'pt>` (`InferenceArena` + `LocalUndoLog`), never mutating shared `Fcu` state until frozen.
3. **Compact Bodies & Comptime Execution (`03`)**: Elaborating a function or constant body emits a self-contained flat SoA `BodyIr` (~18–22 B/node hot region). Whenever elaboration requires compile-time evaluation, `ComptimeVm v2` executes directly over `Fcu` + `PerThread<'fcu>` + `&BodyIr`. Intermediate values live in a reclaimable `ComptimeArena`, mutable `self` bindings use pointer-free `ComptimeSlots`, and pure calls memoize directly in `SemanticPool`.
4. **Streaming Verification, Monomorphization & Emission (`04`)**: `FnVerify` inspects each `BodyIr` once, resolves private recursive cliques via local Tarjan SCC, and seals a 96 B Pod `FnVerificationSummary`. Under `luna check`, `BodyIr` is dropped immediately after summary sealing to keep RSS bounded under `BodyIrBudget`. Under `luna build` / `luna test`, reachable `MonoKey` instances lower directly to per-instance `IirUnit`s, emit directly through LLVM-C into parallel CGUs with `.flobj`/ThinLTO `.flbc` caching, and link via `lld`/`mold`.

For surrounding language-level compilation contracts, see [`../phases.md`](../phases.md), [`../dod-and-parallelism.md`](../dod-and-parallelism.md), [`../incremental-architecture.md`](../incremental-architecture.md), [`../runtime-dependent-types.md`](../runtime-dependent-types.md), and [`../iir-and-codegen.md`](../iir-and-codegen.md).

---

## 3. Cross-Document Authoritative Core Handles and Interfaces

All four specifications share the following **single canonical naming and memory-layout contract**. Every implementation crate must import these exact definitions from `semantic_pool`, `body_ir`, `comptime_vm`, or `fcu`; duplicate wrappers, local re-definitions, or layout-divergent aliases are forbidden.

| Type Name | Size / Align | Owning Crate | Definition and Semantic Contract |
|---|---|---|---|
| `TermId(u32)` / `OptTermId(u32)` | `4 B` / `4` | `semantic_pool` | Immutable canonical type/value/normal-form core interned in `SemanticPool` (strictly forbids call-site-local `RuntimeId` or `MetaId`); `0..64` reserved for pre-interned primitives and hot constants; initially planned as `[lane: 8 \| local_idx: 24]` and unified in `01-semantic-pool.md` §2.2 into a `1+31` paged virtual address space (`u32::MAX` as zero-overhead niche) |
| `SymId(u32)` / `OptSymId(u32)` | `4 B` / `4` | `semantic_pool` | Immutable symbol/string-literal handle interned in the contiguous UTF-8 string pool (`EMPTY = 0`) |
| `RuntimeEnvId(u32)` | `4 B` / `4` | `semantic_pool` | Handle interned in the runtime substitution environment pool (`EMPTY = 0`, covering 95%+ types with zero local runtime holes) |
| `ExtraSlice { start: u32, len: u32 }` | `8 B` / `4` | `semantic_pool` | Unified handle pointing to a contiguous variable-length payload inside `extra: [u32]` (referred to synonymously as `SliceId` in `03-body-ir-and-comptime.md`) |
| `TypeRef { core: TermId, env: RuntimeEnvId }` | `8 B` / `4` | `semantic_pool` | Complete runtime-dependent type reference; `Eq` and `Hash` MUST compare both `core` and `env` (`AGENTS.md` §5) |
| `PackageId(u16)` | `2 B` / `2` | `semantic_pool` | Topologically ordered dense package index (abbreviated `PkgId` in `04-downstream-no-package.md`) |
| `FileId(u32)` / `ModuleId(u32)` | `4 B` / `4` | `semantic_pool` | Dense file and module identifiers |
| `DeclId(u32)` / `OptDeclId(u32)` | `4 B` / `4` | `semantic_pool` | Deterministically pre-assigned declaration identifier ordered by `(PackageId, sorted FilePath, item order)`; uses position-independent `1+31` encoding on disk |
| `OpenInstanceId(u32)` | `4 B` / `4` | `semantic_pool` | Content-addressed handle for a hole-canonicalized `OpenInstanceKey` |
| `GlobalRuntimeId(u32)` | `4 B` / `4` | `semantic_pool` | Canonical global runtime singleton identity (such as `std.mem.DefaultAllocator.default`), safe to embed directly inside `TermId` so the default-allocator zero-`AllocErr` idiom is preserved |
| `RawTag(u8)` / `RawOp(u8)` / `RawPatOp(u8)` | `1 B` / `1` | `semantic_pool` / `body_ir` | Zero-copy `mmap`-valid tag column elements (all 256 bit patterns are valid in Rust, preventing invalid-discriminant UB) |
| `ExprId(u32)` / `PatId(u32)` / `LocalIdx(u32)` | `4 B` / `4` | `body_ir` | Dense per-`BodyIr` indices, completely decoupling expression/binding identity from global monotonic counters |
| `ComptimeVal(u64)` | `8 B` / `8` | `comptime_vm` | 64-bit `#[repr(transparent)]` tagged comptime value (`0b000` evaluation-local `ArenaHandle`, `0b001` 57-bit Immediate with 4-bit sub-tag, `0b010..=0b111` `RotatedF64`); bit-aligned with the Tier-2 `x86_64` JIT ABI; `ArenaHandle` and `SlotRef` MUST NEVER escape into `SemanticPool` |
| `AnalUnit` (`8 B`) / `VerifyKey` | `8 B` | `fcu` | Minimal scheduling and memoization unit for single-flight parallel queries and `DepGraph` dependency tracking |
| `FnVerificationSummary` | `96 B` Pod | `fcu` | Immutable per-function verification certificate containing `summary_hash`, `flags`, `memory_effect`, `stack_bytes`, error/effect rows, and `ExtraSlice`s |

### 3.1 Architectural Rationale Behind Key Handle Contracts

1. **Zero-copy `mmap` safety (`RawTag`, `RawOp`, `RawPatOp`)**: Mapping `.flimg` sections directly as typed slices forbids casting raw disk bytes into Rust `enum` discriminants where unused byte values would cause immediate undefined behavior. Every tagged column stores a `#[repr(transparent)]` `u8` newtype whose variants are decoded cleanly at dispatch boundaries, keeping image loading strictly O(1) pointer arithmetic with zero allocation.
2. **Two-layer runtime-dependent type identity (`TypeRef` & `GlobalRuntimeId`)**: Separating canonical `core: TermId` (which normalizes local runtime dependencies into positional `Hole(0..k, Runtime)` indices) from call-site `env: RuntimeEnvId` allows the compiler to deduplicate generic cores and open-function bodies across callers while preserving exact runtime-dependent type equality. Global runtime singletons such as `std.mem.DefaultAllocator.default` receive a deterministic `GlobalRuntimeId` that remains directly inside `core`, allowing compile-time error-row elimination without sacrificing sharing:

```flurry
struct Arena {
    base: u64,
}

-- A runtime-dependent handle whose value body is only 4 bytes (u32),
-- while its type tracks the identity of its owning Arena.
struct SlotHandle
where quote arena: lift *Arena
{
    index: u32,
}

-- Two handles bound to distinct local Arena identities share the exact same
-- interned `core: TermId` (with Hole(0, Runtime)), yet carry distinct
-- `env: RuntimeEnvId` substitutions inside `TypeRef { core, env }`.
fn compare_handles(
    quote a: lift *Arena,
    quote b: lift *Arena,
    ha: SlotHandle<a>,
    hb: SlotHandle<b>,
) -> bool {
    -- `ha` has TypeRef { core: SlotHandle<Hole(0)>, env: [a] }.
    -- `hb` has TypeRef { core: SlotHandle<Hole(0)>, env: [b] }.
    -- Assigning `hb` into a binding of type `SlotHandle<a>` is rejected
    -- because `TypeRef` equality compares BOTH `core` and `env`.
    ha.index == hb.index
}
```

3. **Unit-local dense indices (`ExprId`, `PatId`, `LocalIdx`)**: Replacing package-wide monotonic counters (`quote_identity_cursor`, `definition_identity_cursor`) with indices scoped strictly to one `BodyIr` eliminates all worker-to-worker ID conflicts and makes parallel elaboration order-independent by construction.
4. **Strict confinement of transient handles**: Three transient handle spaces (`MetaId` inside `InferenceArena`, `ArenaHandle` inside `ComptimeArena`, and `SlotRef` inside `ComptimeSlots`) are statically separated from `TermId`. None of these transient handles may ever be interned into `SemanticPool`, published to `Fcu`, or written to `.flimg`.

---

## 4. Target Workspace Crate Topology

The FCU architecture decomposes the middle-end and backend driver into strictly layered crates with acyclic dependencies:

```mermaid
flowchart TD
    S["symbol / lex / parse / ast / macro_expander / resolve / hir / ast_lowering"] --> FCU
    SP["semantic_pool (NEW)<br/>TermId, SymId, TypeRef, PoolLocal, Shards,<br/>LayoutWorld, TypeIdWorld, PtcTermView"] --> BI["body_ir (NEW)<br/>Flat SoA BodyIr, PatternStore,<br/>CompactMatchPlan, BodyIrDisplay"]
    SP --> PTC["fcu_ptc (on TermId)"]
    SP --> TR["fcu_tyres (on InferenceArena + FrozenImplIndex)"]
    SP --> FCU["fcu<br/>Fcu, PerThread, AnalUnit, UnitSlot, WaitGraph,<br/>DepGraph, DenseDeclTable, FrozenImplIndex,<br/>FnVerificationSummary, MappedFlimg (.flimg)"]
    BI --> FCU
    CR["comptime_runtime (kept leaf)"] --> CVM["comptime_vm (ComptimeVm v2)<br/>64-bit ComptimeVal + Reclaimable ComptimeArena + ComptimeSlots<br/>Tier-0 BodyIr + Tier-1 32-bit ComptimeBc + Tier-2 Zero-LLVM W^X x86_64 OSR JIT<br/>(replaces comptime_interpretor/compiler/executor)"]
    FCU --> CVM
    PTC --> ELAB["fcu_elab (UnitElab + LocalUndoLog)<br/>Replaces legacy Checker, parallel.rs, world_cache.rs, incremental.rs, required.rs"]
    TR --> ELAB
    CVM --> ELAB
    FCU --> ELAB
    FCU --> PV["fcu_verify<br/>(per-unit FnVerify + local Tarjan SCC)"]
    ELAB --> PV
    FCU --> MAT["fcu_iir<br/>(per-MonoKey IirUnit; replaces iir::Package)"]
    PV --> MAT
    MAT --> LUNA["luna<br/>check_fcu, streaming BodyIr drop,<br/>direct LLVM-C parallel CGUs + ThinLTO + .flimg"]
    ELAB --> LUNA
```

### 4.1 Crate Layering Discipline

- **Leaf semantic substrate (`semantic_pool`, `body_ir`, `comptime_runtime`)**: Zero dependency on elaboration, HIR, or LLVM. Defines all Pod handles, SoA layouts, canonical hashing, and read-only view traits (`PtcTermView`, `LayoutWorld`, `TypeIdWorld`).
- **Query and concurrency kernel (`fcu`)**: Owns the single shared `Fcu`, `PerThread<'fcu>`, single-flight `UnitSlot` scheduling, `WaitGraph`, `DepGraph`, `DenseDeclTable`, `FrozenImplIndex`, `FnVerificationSummary`, and zero-copy `.flimg` mapping.
- **Domain solvers & execution (`fcu_ptc`, `fcu_tyres`, `comptime_vm`, `fcu_elab`)**: Consume `&'fcu Fcu` and `&mut PerThread<'fcu>` directly. All transient inference variables, speculative undo logs, and comptime loop allocations stay private to thread-local or unit-local arenas.
- **Downstream verification & codegen (`fcu_verify`, `fcu_iir`, `luna`)**: Operate per `AnalUnit` / `MonoKey`, releasing `BodyIr` as soon as `FnVerificationSummary` (in `check`) or `IirUnit` (in `build`/`test`) is produced.

### 4.2 Retired and Permanently Deleted Legacy Components

Upon completion of the end-state switchover, the following legacy modules and crates are **100% deleted with zero compatibility shims left behind**:

- `compiler/nir`: `nir::program::Package`, recursive heap-tree `nir::Term` / `nir::Expr` / `nir::Pattern`, and the hand-written `nir::codec` (the entire `nir` crate is retired).
- `compiler/elaboration`: monolithic `struct Checker`, `parallel.rs`, `world_cache.rs`, `incremental.rs`, `required.rs` (miniature-package reconstruction pipeline), and global rollback wrappers such as `UndoMatchPlans`.
- `compiler/comptime_executor`, `compiler/comptime_compiler`, `compiler/comptime_interpretor` (consolidated and rewritten into `compiler/comptime_vm`).
- `compiler/iir`: `iir::Package`, and `compiler/materialization`: `DeclarationSnapshot` and `InstantiationSession`.
- `compiler/luna/src/frontend.rs` and `cleanup.rs`: the 19× whole-package `cleanup_scratch_package` materialization loop.

---

## 5. Invariants and `AGENTS.md` Semantic Red-Line Checklist

Every implementation wave MUST verify all seven semantic red lines before merging (referencing [`../../../AGENTS.md`](../../../AGENTS.md) §5):

1. **No `Option` / `Result`**: Optional types (`?T`) and error-qualified types (`!E T` / `![E1, E2] T`) preserve completely separate language semantics, `RawTag` variants, and ABI lowering rules. They are never unified or lowered through standard-library enums.
2. **Strict separation of error rows and effect rows**: Both `TermId` function/qualified-type representations and `FnVerificationSummary` store `error_row` and `effect_row` in distinct fields. Handling an error (`expr! { ... }`) never touches an effect row, and handling an effect (`expr# { ... }`) never touches an error row:

```flurry
enum ParseErr {
    UnexpectedEof,
}

effect trace(byte: u8) -> void;

-- Error row (!ParseErr) and effect row (#trace) occupy distinct slots in both
-- TermId and FnVerificationSummary.
fn parse_and_trace(byte: u8) -> #trace !ParseErr u8 {
    trace(byte)#;
    if byte == 0 {
        error ParseErr.UnexpectedEof
    } else {
        byte
    }
}
```

3. **Zero special-casing of `Tuple` or `meta.List<Type>`**: `NormalForm` heads never eagerly expand during structural comparison (`Identity<T> != T` even when the body of `Identity` returns `T`). `Tuple` and `meta.List<Type>` bind, evaluate, substitute, and compare via the exact same generic normal-form and comptime-value rules available to user-defined functions:

```flurry
pure comptime fn Identity<T: Type> -> Type { T }

-- Even though evaluating the body of Identity<u32> produces u32,
-- the unexpanded normal-form head keeps Identity<u32> distinct from u32.
```

4. **Two-layer invariant for runtime-dependent types**:
   - Every `TypeRef` equality and hash check MUST include both `core` and `env`; sharing a `core: TermId` never implies full type equality.
   - `OpenInstanceKey` preserves `GlobalRuntimeId` directly inside `core` (maintaining the default-allocator zero-`AllocErr` idiom) while normalizing every non-global runtime dependency in order of first appearance into positional `Hole(0..k, Runtime)`.
5. **No comptime pointers, zero `SemanticPool` pollution, and three-tier equivalence**:
   - `ComptimeVm v2` permits only `ComptimeVal` and local `ComptimeSlots` value references (`IMM_SLOT_REF`). It MUST NEVER expose comptime pointer types or pointer operations, and MUST NEVER require runtime `Copy`/`Clone` implementations to mutate a comptime `self` receiver.
   - All loop-local and intermediate comptime values allocate exclusively inside the reclaimable `ComptimeArena` (zero writes to `SemanticPool` during iteration; only final results cross `freeze_to_term`, followed by O(1) `ComptimeArena::reset()`).
   - Tier 0 (direct `BodyIr` interpreter), Tier 1 (32-bit `ComptimeBc` VM), and Tier 2 (zero-LLVM W^X `x86_64` Baseline + Loop-OSR JIT) MUST satisfy 100% bit-deterministic equivalence: `Tier0 == Tier1 == Tier2`.

```flurry
-- Valid comptime mutating method: value-reference `self` (no `*self`, no comptime pointers).
struct Counter {
    value: u64,
}

comptime impl Counter {
    comptime fn bump(self) {
        self.value = self.value + 1;
    }
}
```

6. **Six built-in package exemption and dot-only paths**: The six built-in packages (`builtin`, `meta`, `build`, `attrs`, `std`, `verification`) retain their orphan-rule exemption for implementing inherent methods and traits on compiler built-in types (while keeping overlap and coherence checks intact). All Flurry source, diagnostics, and S-expression displays use dot-separated canonical paths (`std.mem.AllocErr`), never `::`.
7. **Zero-divergence determinism between `threads = 1` and `threads = N`**: Single-threaded and multi-threaded execution traverse the exact same single-flight `AnalUnit` query path. Emitted IR, mangled symbols, nominal layouts, `.flimg` images, and sorted diagnostics MUST be 100% bit-for-bit identical regardless of worker thread count or scheduling order.

---

## 6. Harness and Multi-Agent Concurrent Implementation Discipline

To prevent host OOM events and target-directory cache invalidation during development, all contributors MUST follow the repository's build and test protocol:

1. **Never invoke bare `cargo`**: Every Rust build, check, or test invocation MUST run through `python3 -B development/cargo.py` or `python3 -B development/check.py --timeout 900 -- ...`, which enforces the exclusive `/tmp/luna-dev-002/cargo-maintenance.lock` lock and the 90% host memory circuit breaker.
2. **Never run concurrent or rapidly alternating multi-worktree builds**: At most **one** agent or workspace may run `development/cargo.py` at any instant (serialized by `@coordinator`), avoiding repeated `source root changed` invalidations that rebuild `/tmp/luna-dev-002/target` from scratch. During new-crate waves, parallel agents may edit strictly disjoint crate directories inside the shared workspace while the coordinator executes unified serialized build and test gates.
3. **No `--release` builds during daily iteration**: Regular development and targeted regression checks MUST use the default dev/test profile with exact `-p <crate>` or `--test <name>` filters. Run `--release` once after full end-to-end pipeline integration to validate the 20x wall-time and peak RSS acceptance red lines.

### Why These Build Constraints Are Mandatory

- **Target-directory thrashing**: Alternating `cargo` builds across different worktree paths modifies embedded source-path fingerprints in Cargo artifacts, invalidating incremental compilation for LLVM bindings and large workspace crates.
- **Peak linker and codegen RAM**: Running parallel `rustc` / `lld` invocations outside the maintenance lock can exceed host RAM ceilings when compiling LLVM-linked crates; the 90% memory circuit breaker ensures runaway builds abort cleanly before destabilizing the host.

---

## 7. Direct-to-Target Parallel Implementation Waves (No Compromise Intermediate States)

Delivery proceeds directly to the target architecture across six vertical waves. Each wave is structured for disjoint file ownership and has concrete, non-negotiable acceptance gates:

| Wave | Parallel Workstreams (Strictly Disjoint Files) | Acceptance Criteria |
|---|---|---|
| **Wave 2: Core Substrate Trio** | ① `impl-pool`: `compiler/semantic_pool` (`TermId` / `PoolLocal` / `Shard` / all 62 variants / `TypeRef` / `OpenInstanceKey` / `Layout` / `TypeId`)<br>② `impl-body-ir`: `compiler/body_ir` (flat SoA `BodyIr` / 166 Ops / 20 Pats / `CompactMatchPlan` / `BodyIrDisplay`)<br>③ `impl-fcu`: `compiler/fcu` (`Fcu` / `PerThread` / `AnalUnit` / `UnitSlot` / `WaitGraph` / `DepGraph` / `DenseDeclTable` / `FrozenImplIndex` / `FnVerificationSummary` / zero-copy `.flimg` read & write) | Full unit-test suites across all three crates pass, including concurrent stress tests, cross-thread cycle-detection tests, `.flimg` `mmap` round-trip tests, and `TypeRef` hole-substitution tests |
| **Wave 3: Solvers & Direct Comptime VM** | ① `impl-ptc-tyres`: Refactor `compiler/ptc` and `compiler/type_resolution` to operate directly on `semantic_pool` + `fcu` (`InferenceArena<'bump>` + `FrozenImplIndex`)<br>② `impl-comptime-vm`: Implement `compiler/comptime_vm` (Tier-0 `BodyIr` + Tier-1 bytecode + pointer-free `ComptimeSlots` value references + `MemoizedCall` + reflection/type synthesis/CMTT) | All `ptc`, `type_resolution`, and `comptime_vm` unit tests and semantic counter-example tests pass |
| **Wave 4: `UnitElab` & `FnVerify` Refactor** | ① `impl-elab`: Refactor `compiler/elaboration` per `02-fcu-and-concurrency.md` into `UnitElab<'pt>` + `LocalUndoLog` + `PerThread::ensure_*`, permanently deleting `Checker`, `parallel.rs`, `world_cache.rs`, `incremental.rs`, and `required.rs`<br>② `impl-verify`: Refactor `compiler/program_verification` + `verification_core` per `04-downstream-no-package.md` into on-demand `FnVerify` + private local Tarjan SCC emitting `FnVerificationSummary` | `elaboration` and `program_verification` pass against the full 6 built-in package sysroot; single-threaded and multi-threaded diagnostics and summaries are bit-for-bit identical |
| **Wave 5A–5C: `IirUnit`, Direct LLVM-C CGUs & `.flimg` Wiring** | ① `impl-iir-mat`: Refactor `compiler/materialization` + `compiler/iir` into `MonoKey -> IirUnit` (permanently deleting `iir::Package`)<br>② `impl-llvm-cgu`: Direct LLVM-C parallel CGU/ThinLTO emission and `.flobj` caching<br>③ `impl-flimg`: 4 KB page-aligned zero-copy `.flimg` persistence and streaming `BodyIr` release wiring in `luna check` | End-to-end FCU `check` / `build` / `test` pipeline and `.flimg` round-trip integration tests pass |
| **Wave 5D: `ComptimeVm v2` (64-bit `ComptimeVal` + Reclaimable `ComptimeArena` + 32-bit `ComptimeBc` + Zero-LLVM W^X OSR JIT)** | ① `value` & `arena`: 64-bit `ComptimeVal` (`0b000` `ArenaHandle` / `0b001` 15 sub-tagged Immediates / `0b010..=0b111` `RotatedF64` + JIT ABI `const` layout assertions) and evaluation-local reclaimable `ComptimeArena` (`BigInt` limb reuse pool, `max_arena_bytes`/`max_steps`/`max_call_depth` guardrails, boundary `freeze_to_term` + O(1) `reset()`)<br>② `bytecode` & `cont`: `NSBC`-style fixed-width 32-bit `ComptimeBc` (R/A/J/C/E formats, 32 virtual GP registers, 100% `BodyIr` coverage including `CompactMatchPlan`, loops, closures, `SlotRef`, `HostObserve`, and `Safepoint`, zero `EVAL_EXPR_NODE` fallback) and complete `SuspendedVmFrame` suspend/resume<br>③ `jit`: Zero-LLVM lightweight POSIX/Windows W^X `x86_64` Baseline + Loop-OSR JIT (bounded 16 MiB `CodeCache` per `Fcu`, thresholds `64` Baseline+OSR / `512` unboxed GP+XMM, hardware `JO` overflow checks, inline `Safepoint`, and exact `JitExit` deoptimization back to Tier 1; non-`x86_64` hosts cleanly run Tier 0 + Tier 1) | Zero `SemanticPool` loop-pollution unit tests, `max_arena_bytes`/`max_steps` circuit-breaker tests, Normalization Continuation suspend/resume tests, and full-corpus **`Tier0 == Tier1 == Tier2(Baseline) == Tier2(OSR)`** bit-equivalence matrix all pass |
| **Wave 6: CLI End-State Switchover, `nir::Package` Deletion & `--release` 20x Acceptance** | ① Switch `luna` CLI completely onto the FCU primary pipeline; permanently delete `compiler/nir` and legacy `comptime_{executor,compiler,interpretor}` across the entire repository (zero compatibility shims)<br>② Measure `complex/flurry` cold/warm `luna check`, `--release` build, `json_kit` / `soa_kit` full regressions, and `perf` hotspot elimination against all 20x and RSS red lines | Full compiler regression suite + 6 built-in packages + `json_kit` + `soa_kit` all pass; cold `luna check <= 1.1 s / <= 500 MiB`, dirty-leaf `<= 150 ms`, zero divergence between `threads = 1` and `threads = 16` |

### 7.1 Cross-Wave Verification Gates

No wave may advance to the next dependency tier by relaxing a red-line invariant or carrying forward legacy fallback paths:

- **Determinism gate (Waves 2–6)**: Every concurrent integration test runs at both `threads = 1` and `threads = N` (`N >= 4` in CI, `N = 16` in Wave 6 acceptance) and asserts byte-identical hashes for `SemanticPool` outputs, `FnVerificationSummary` records, `.flimg` files, and sorted diagnostic streams.
- **Zero-fallback gate (Wave 5D & Wave 6)**: `ComptimeBc` forbids any `EVAL_EXPR_NODE` escape hatch back into Tier 0, and Wave 6 forbids keeping `nir::Package` behind feature flags or compatibility adapters. Any gap discovered during switchover is resolved by completing the corresponding generic FCU capability.
- **Memory-envelope gate (Waves 5A–6)**: Streaming `BodyIr` release under `BodyIrBudget` and reclaimable `ComptimeArena::reset()` are verified with RSS / allocation-counter assertions so peak memory scales with active worker concurrency rather than total program AST volume.
