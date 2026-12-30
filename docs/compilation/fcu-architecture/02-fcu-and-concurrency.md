# 02 — FCU, PerThread, UnitElab & Concurrent Query Engine

**Languages:** English · [简体中文](../../../i18n/zh-CN/docs/compilation/fcu-architecture/02-fcu-and-concurrency.md)

> [!IMPORTANT]
> This specification is part of the Flurry Compilation Unit (`Fcu`) ground-up redesign eliminating `nir::Package` completely and targeting a **20x speedup** on `luna check` (`22.51s / 8.06 GB` → `<= 1.1s / <= 500 MB` cold, `<= 150 ms` dirty-leaf).
>
> **Cross-Document Architecture Set**:
> - [00-overview-and-roadmap.md](00-overview-and-roadmap.md): End-to-end FCU migration roadmap, performance targets, and architectural milestones
> - [01-semantic-pool.md](01-semantic-pool.md): `SemanticPool`, `TermId(u32)`, `SymId(u32)`, `DeclId(u32)`, `RuntimeEnvId(u32)`, `TypeRef { core, env }`, `InferenceTerm`
> - **02-fcu-and-concurrency.md** *(this document)*: `Fcu`, `PerThread<'fcu>`, `UnitElab<'pt>`, `LocalUndoLog`, `AnalUnit` single-flight engine, cross-thread cycle detection, work-stealing scheduler, pooled `DepGraph`, and complete 264-field `Checker` disposition
> - [03-body-ir-and-comptime.md](03-body-ir-and-comptime.md): Flat SoA `BodyIr`, `ComptimeSlots`, direct `ComptimeVm` on `Fcu` + `PerThread`
> - [04-downstream-no-package.md](04-downstream-no-package.md): `FnVerificationSummary`, per-unit `FnVerify`, direct `BodyIr -> Iir -> LLVM` CGUs, `.flimg` zero-copy `mmap` persistence, 100% deletion of `nir::Package`
>
> **Authoritative Sibling Specifications**:
> - [elaboration.md](../elaboration.md), [candidate-solving.md](../candidate-solving.md), [staging-and-freezing.md](../staging-and-freezing.md), [runtime-dependent-types.md](../runtime-dependent-types.md)
> - [incremental-architecture.md](../incremental-architecture.md), [dod-and-parallelism.md](../dod-and-parallelism.md), [phases.md](../phases.md)
> - [AGENTS.md](../../../AGENTS.md) (normative language-semantic boundaries)

---

## 1. Executive Summary & Architectural Diagnosis

### 1.1 Why `Checker` + `parallel.rs` Cannot Reach the 20x Target

Profiling `luna check` on `complex/flurry` (`22.51s`, `8.06 GB` RSS) and auditing `compiler/elaboration/src/program.rs` (`struct Checker`, lines 5495–5794) alongside `parallel.rs` (3,638 LOC), `world_cache.rs` (2,755 LOC), `incremental.rs` (3,504 LOC), and `checking_attempts.rs` (1,542 LOC) reveals four structural root causes. None of these bottlenecks can be solved by micro-optimizing existing maps or adding more mutexes; they are direct consequences of combining global compilation state, thread execution state, and per-function elaboration state into a single mutable struct.

1. **Monolithic 264-field mutable `Checker`**: Global declaration catalogs (40+ `BTreeMap<OwnerId, _>`), lazy caches, cycle-detection sets, thread-shared memos, per-function lexical bindings, active candidate-probing undo logs, and transient modal booleans are all packed into one `&mut Checker<'a, 'h>`.
   - **Cache-line pollution**: Checking a single expression touches `locals`, `modal` booleans, `signatures`, `structs`, `implementation_index`, and `input_facts` scattered across kilobytes of struct fields and dozens of disjoint B-tree heap allocations. Every `BTreeMap` lookup chases 3–5 cache-line misses across unrelated declarations.
   - **Borrow-checker serialization**: Because every helper takes `&mut Checker`, Rust's aliasing rules forbid sharing read-only declaration catalogs across worker threads without wrapping every individual map in `CowArc` or `Arc<OnceLock<...>>`, inflating both memory footprint and reference-counting traffic.
2. **Fork / Delta / Remap / Merge Parallelism (`parallel.rs`)**: Because `Checker` cannot be shared directly across threads, parallel body checking must:
   - pre-warm lazy `OnceLock` caches and materialize `hir::Package::lazy_bodies` (`unsafe impl Sync for SyncHirPackage`), forcing eager work on declarations that no active body ever references;
   - fork a per-worker `Checker` copy via `CowArc` / `TrackedMap::fork_shared`, duplicating control structures across all N worker threads;
   - allocate conflicting worker-local IDs (`generated_functions.next`, `next_runtime_id`, `next_temporary_binding`, `definition_identities`, `expansion_sources`), because each worker increments its own unsynchronized counter;
   - capture a 30-field `WorkerDelta`, roll back all worker tables, and run a 1,100-line `IdRemapper` tree-rewriter to merge deltas sequentially on `main`—turning parallel speedup into Amdahl's-law sequential merge latency;
   - fall back to single-threaded re-elaboration whenever a body triggers `mutated_global_world` (`BuildStruct`, `PublishLocalDef`, late impls, etc.), discarding parallel work already performed.
3. **Whole-World HIR & NIR Merging**: Merging upstream sysroot and workspace packages into a single `hir::Package<'h>` (and later into a single `nir::Package`) forces `O(|world|)` allocation, cloning, and pointer-chasing even when editing one leaf function. On `complex/flurry`, 163 sysroot files plus upstream library packages are copied into in-memory trees before the first workspace function is even touched, and downstream passes repeatedly clone `nir::Package` (`cleanup_scratch_package`, `prepare_required_root`).
4. **Global Rollback Plumbing**: Speculative overload/coercion/candidate probes (`checking_attempts.rs`) mutate package-wide maps (`match_plans`, `*_pattern_infos`, `warned_*`, `generated_functions`, `safety_contracts`), requiring `UndoMatchPlans`, `UndoBTreeMap`, `UndoBTreeSet`, and `UndoHashSet` wrappers around global state. Every candidate trial takes a 7-layer global checkpoint, and rolling back a failed trial must undo mutations across maps whose entries belong to completely unrelated functions—while still failing to protect global monotonic caches without ad-hoc stashes (`open_instance_stash`, `open_instance_stash_epoch`).

The compounding cost of these four flaws is multiplicative rather than additive: uninterned `Term` trees inflate `CowArc` maps, forked workers duplicate those maps N times, speculative probes clone or log changes into them, and `IdRemapper` walks every emitted `nir::Expr` tree a second time on the main thread to rewrite colliding sequential IDs. Reaching `<= 1.1s / <= 500 MB` cold and `<= 150 ms` dirty-leaf requires replacing all four mechanisms with a single coherent concurrency architecture.

---

### 1.2 The Three-Layer `Fcu` Design (Zig `Zcu` / `PerThread` / `Sema` Adapted to Flurry)

We replace `Checker` with three strictly separated ownership layers modeled after Zig's `Zcu.zig` / `Zcu/PerThread.zig` / stack-local `Sema.zig`, extended for Flurry's bidirectional elaboration, speculative candidate probing ([candidate-solving.md](../candidate-solving.md)), runtime-dependent types ([runtime-dependent-types.md](../runtime-dependent-types.md)), open functions, and algebraic effects:

```text
┌──────────────────────────────────────────────────────────────────────────────┐
│ LAYER 1: Fcu (Flurry Compilation Unit)  — 1 per compilation/session, Sync    │
│  • SemanticPool      (sharded lock-free-read Type/Val/Sym interner)          │
│  • HirStore          (package/file-scoped immutable FileHir / mmap .flimg)   │
│  • DenseDeclTable    (dense DeclId(u32) SoA slabs, zero BTreeMap<OwnerId,_>) │
│  • FrozenImplIndex   (SwissTable (TraitId, Head) + BlanketList + Inherent)   │
│  • OpenInstanceTable (content-addressed Hole-canonical OpenInstanceId(u32))  │
│  • ComptimeMemoTable (sharded pure comptime & alias memoization)             │
│  • UnitTable         (atomic single-flight AnalUnit slots + WaitGraph)       │
│  • DepGraph          (pooled 16B DepEntry + 2-bit bitmap + PO refcounts)     │
│  • DiagnosticStore   (per-AnalUnit errors/warnings, sorted at report time)   │
└───────────────────────────────┬──────────────────────────────────────────────┘
                                │ &'fcu Fcu (ZERO cloning!)
┌───────────────────────────────▼──────────────────────────────────────────────┐
│ LAYER 2: PerThread<'fcu>  — 1 per worker thread (~64B, stack/register-sized) │
│  • fcu: &'fcu Fcu                                                            │
│  • tid: ThreadId (dense u16, 0..N-1)                                         │
│  • active_unit: AnalUnit (current DepGraph depender & WaitGraph owner)       │
│  • scratch: &'fcu ThreadScratch (reusable bump slabs + chase-lev deque)      │
│  • ensure_*(target) -> automatic single-flight + DepGraph edge recording     │
└───────────────────────────────┬──────────────────────────────────────────────┘
                                │ &'pt mut PerThread<'fcu>
┌───────────────────────────────▼──────────────────────────────────────────────┐
│ LAYER 3: UnitElab<'pt>  — stack-allocated per AnalUnit, dropped immediately  │
│  • bump: BumpSlabLease     (reset cursor to 0 on drop — zero drop_glue!)     │
│  • inf: InferenceArena     (MetaId unification vars — NEVER enter Fcu!)      │
│  • locals: Vec<LocalSlot>  (dense per-body local table, zero BTreeMap)       │
│  • ptc: LocalPtcStack      (lexical premises layered on Fcu::declared_theory)│
│  • slots: ComptimeSlots    (indexed mutable cells — NO comptime pointers!)   │
│  • undo: LocalUndoLog      (O(1) speculative probe rollback — 100% local!)   │
│  • body_builder: BodyIrBuilder (emits flat SoA BodyIr on unit commit)        │
│  • observed_deps: FxHashSet<Dependee> (flushed to DepGraph once on finish)   │
└──────────────────────────────────────────────────────────────────────────────┘
```

#### Layer Ownership & Lifetime Contract

Each layer obeys an enforceable lifetime and mutation boundary:

| Property | Layer 1: `Fcu` | Layer 2: `PerThread<'fcu>` | Layer 3: `UnitElab<'pt, 'fcu>` |
|---|---|---|---|
| **Cardinality** | 1 per compilation or resident daemon session | 1 per worker thread (`0..N-1`) | 1 stack frame per active `AnalUnit` invocation |
| **Thread Safety** | `Send + Sync` (zero `unsafe impl Sync`) | `!Sync`, strictly thread-affine | `!Sync`, borrows `&'pt mut PerThread<'fcu>` |
| **Mutation Model** | Monotonic write-once (`OnceSlot`), content-addressed interning, or atomic state transitions | Unsynchronized thread-local scratch & telemetry | Unsynchronized unit-local bump allocation & `LocalUndoLog` |
| **Speculative Rollback** | **Never rolled back** (only finalized immutable facts published) | **Never rolled back** (stats/fuel never refunded) | **100% rolled back** in O(Δ) via `LocalUndoLog` |
| **Memory Reclamation** | Long-lived (except `BodyIrStore` streaming drops & incremental epoch resets) | Reused across units via `ThreadScratch::bump_pool` | `BumpArena::reset()` on drop (cursor → 0, zero per-node `Drop`) |
| **Contains `MetaId` / Unification Vars** | **Forbidden** (must freeze to `TermId` first) | **Forbidden** | **Allowed** (isolated inside `UnitElab::inf`) |

**Core Invariants**:
1. **Zero `nir::Package`**: `Fcu` + `DenseDeclTable` + per-unit `BodyIr` + `FnVerificationSummary` directly feed `ComptimeVm`, `FnVerify`, `materialization`, `iir`, and LLVM CGUs. No whole-package AST/HIR/NIR snapshot is ever constructed or cloned.
2. **Zero Global Speculative Mutation**: Every speculative trial (`Probe`, `RetainCode`, branch probe, candidate trial) mutates ONLY `UnitElab<'pt>` state and rolls back via `LocalUndoLog`. Global `Fcu` tables only accept monotonic, finalized, content-addressed or single-flight publications.
3. **Zero Divergence (`threads=1` == `threads=N`)**: Single-threaded and multi-threaded runs execute the **exact same code path** — zero `if parallel`, zero `fork_for_worker`, zero `IdRemapper`, zero `merge_delta_into_main`.
4. **Strict `AGENTS.md` Semantic Compliance**:
   - No `Option` / `Result` stdlib types; no comptime pointers (comptime `self` uses `ComptimeSlots` value-reference semantics).
   - No special-casing for `Tuple` or `meta.List<Type>` (`NormalForm` stays generic and unexpanded; `Identity<T>` never collapses to `T` merely because its body returns `T`).
   - Shared `TermId` core never implies full type equality when `RuntimeEnvId` differs (`TypeRef { core, env }`).
   - Six builtin packages (`builtin`, `meta`, `build`, `attrs`, `std`, `verification`) retain their builtin-type impl exemption via `Protocols::builtin_implementation_packages`.
   - Non-root module-subtree locality for anonymous `impl`/`derive`/`open fn`, named `impl:name`/`derive:name` in `ExportSlot`, no `pub use .*`, and unidirectional upstream package isolation ([incremental-architecture.md](../incremental-architecture.md)).

---

### 1.3 Flurry Language Semantics That Directly Shape FCU Concurrency

Flurry's concurrency engine is not a generic query framework bolted onto an unrelated frontend; four distinctive Flurry language mechanisms directly dictate the data structures specified in Sections 2 through 5. Understanding these four language-to-architecture correspondences prevents accidental regressions when extending the compiler.

#### 1. Runtime-Dependent Allocator Parameters → `TypeRef { core, env }` & Hole-Canonical `OpenInstanceTable`

In Flurry, allocating containers carry their allocator identity as a runtime-dependent `quote` parameter with a default value of `std.mem.DefaultAllocator.default`, and conditionally eliminate `AllocErr` from their error row via `std.mem.DecideAllocErr(allocator)`. Consider two independent call sites using distinct local arena allocators:

```flurry
-- Idiomatic Flurry: runtime-dependent allocator with zero-AllocErr default rule
use std.prelude.*;
use std.mem;

enum ParseErr {
    Truncated,
    InvalidByte,
}

fn push_byte(
    buf: *std.collections.Vec<u8, .A = A, .allocator = allocator>,
    byte: u8,
) -> !mem.DecideAllocErr(allocator) void
where
    .A: Type = mem.DefaultAllocator,
    requires A :- mem.Allocator,
    quote .allocator: lift *A = mem.DefaultAllocator.default,
{
    buf.push(byte)
}

fn demo_two_arenas(
    arena_a: *mem.ArenaAllocator,
    arena_b: *mem.ArenaAllocator,
) -> ![mem.AllocErr, ParseErr] usize {
    var va = std.collections.Vec<u8, .A = mem.ArenaAllocator, .allocator = arena_a>.new();
    var vb = std.collections.Vec<u8, .A = mem.ArenaAllocator, .allocator = arena_b>.new();
    push_byte(va.ref, 0x41)!;
    push_byte(vb.ref, 0x42)!;
    va.len() + vb.len()
}
```

At elaboration time:
- `va` and `vb` have **distinct full types** because `arena_a` and `arena_b` have distinct `RuntimeId`s (`TypeRef { core: C, env: env_a } != TypeRef { core: C, env: env_b }`). Passing `va.ref` where a `Vec` bound to `arena_b` is expected MUST be rejected.
- Yet the underlying open specialization of `Vec.push` for `arena_a` and `arena_b` has **identical elaboration structure** once call-site `RuntimeId`s are canonicalized to de Bruijn `Hole(0)`.
- Therefore, `OpenInstanceTable` (§2.2.4) keys specializations by Hole-canonical `TermId` cores (achieving >90% cache hit rate across threads with zero `RuntimeId` leakage), while `UnitElab::locals` stores full `TypeRef { core, env }` so runtime-dependent type soundness is preserved unconditionally.

#### 2. Non-Root Module-Subtree Orphan Locality & Named Perspectives → Sharded `FrozenImplIndex` + `ExportSlot`

Flurry enforces strict orphan locality ([incremental-architecture.md](../incremental-architecture.md)) so that trait resolution never requires scanning the whole world:
- Anonymous `impl Trait for Type` is legal only inside `Trait`'s or `Type`'s defining module or its non-root submodules.
- Named `impl:name` does not enter global coherence or `FrozenImplIndex`; it lives in `ModuleTree::export_slot(module, name)` and is mounted lexically into `UnitElab::local_defs.mounted_named_impls`.

```flurry
-- Valid: named perspective lives in ExportSlot, never mutates FrozenImplIndex
trait Summarize {
    fn tag(*self) -> str;
}

struct Metric {
    value: u64,
}

impl:compact Summarize for Metric {
    fn tag(*self) -> str {
        "m"
    }
}

fn format_compact(m: *Metric) -> str {
    m.as(compact).tag()
}
```

Because anonymous impls are restricted to known module subtrees, `HirStore` can pre-index every syntactic `(TraitDefId, HeadKey)` bucket during Stage 5 HIR lowering. Any worker resolving `Summarize` for `Metric` only triggers single-flight `AnalUnit::ImplBucket` for that exact pair—never elaborating unrelated traits or impls in the package.

#### 3. Interleaved Elaboration & Value-Reference Comptime → `ComptimeSlots` + Single-Flight `ComptimeMemoTable`

Flurry's `comptime` methods mutate `self` through value-reference semantics without comptime pointers ([AGENTS.md](../../../AGENTS.md)), and elaboration freely invokes pure `comptime fn`s to compute types, layouts, and error rows (such as `mem.DecideAllocErr(allocator)`). Because `ComptimeVm` executes directly against `pt: &mut PerThread<'fcu>` and `UnitElab::comptime_slots` ([03-body-ir-and-comptime.md](03-body-ir-and-comptime.md)), comptime calls inside `DeclSig` or `FnBody` naturally drive `pt.ensure_fn_body(callee)` via `UnitTable` and record `Dependee` edges in `pt.dep_sink`—eliminating `prepare_required_root`'s miniature `nir::Package` reconstruction.

#### 4. Speculative Bidirectional Candidate Probing → `LocalUndoLog` & Non-Replayable Effect Guard

Flurry's bidirectional elaboration ([elaboration.md](../elaboration.md)) and candidate solving ([candidate-solving.md](../candidate-solving.md)) probe candidate overloads, implicit coercions, optional branches, and algebraic effect handlers (`expr# { ... }`). Because speculative trials touch only `UnitElab<'pt>` and are blocked from committing non-replayable comptime effects while `undo.in_speculative_probe()` is true, multiple worker threads can run arbitrarily deep candidate probes simultaneously with **zero global locks and zero global rollbacks**.

---

## 2. Three-Layer Runtime Architecture

### 2.1 Core Handle Types & Cross-Document Alignment

All handles across `01`–`04` are 32-bit or 64-bit `Copy` integers with zero heap indirection, zero `Drop` glue, and deterministic cross-thread representation:

```rust
/// Dense package index in topological build order (0..num_packages).
/// Upstream immutable `.flimg` packages occupy a fixed prefix `0..upstream_pkg_count`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(transparent)]
pub struct PackageId(pub u16);

/// Dense file index within the compilation unit (0..num_files).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(transparent)]
pub struct FileId(pub u32);

/// Dense module index in the compilation unit's module tree.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(transparent)]
pub struct ModuleId(pub u32);

/// Dense declaration handle across the entire Fcu.
/// Bit layout in memory: dense u32 index into `DenseDeclTable` (`0..decl_count`).
/// Bit layout in `.flimg` on disk: `1-bit Local/Import + 31-bit index` per `dod-and-parallelism.md`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(transparent)]
pub struct DeclId(pub u32);

/// Content-addressed canonical open-function instantiation handle.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(transparent)]
pub struct OpenInstanceId(pub u32);

/// Dense worker thread index (`0..num_threads`, `0` = main thread).
/// Fits in 7 bits (max 128 worker threads) for atomic packing into `UnitState`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(transparent)]
pub struct ThreadId(pub u16);

/// Dense diagnostic entry handle in `DiagnosticStore`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(transparent)]
pub struct DiagId(pub u32);

/// Dense local variable slot inside a single `UnitElab` / `BodyIr` (0..num_locals).
/// Replaces package-wide `n::LocalId { owner, index }` and global `next_temporary_binding`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(transparent)]
pub struct LocalIdx(pub u32);

// Imported from 01-semantic-pool.md:
//   pub struct TermId(pub u32);
//   pub struct SymId(pub u32);
//   pub struct RuntimeEnvId(pub u32);
//   pub struct ExtraSlice { pub start: u32, pub len: u32 } // (also referred to as SliceId in 03)
//   pub struct TypeRef { pub core: TermId, pub env: RuntimeEnvId }
//
// Imported from 03-body-ir-and-comptime.md:
//   pub struct BodyIr { ... }
//   pub struct BodyIrRef(pub u32); // pooled handle managed by BodyIrStore / BodyIrBudget
//   pub struct ComptimeSlots { ... }
//   pub struct ComptimeBytecode { ... }
//
// Imported from 04-downstream-no-package.md:
//   pub enum VerifyKey { Decl(DeclId), Instance(OpenInstanceId), DropGlue(TermId) }
//   pub struct FnVerificationSummary { ... } // 80B Pod header + ExtraSlices in Fcu::summary_extra
```

#### Handle Size, Capacity, and Determinism Contract

| Handle | Size | Backing Capacity | Assignment Discipline | Safe to Serialize Directly in `.flimg`? |
|---|---:|---|---|---|
| `PackageId` | 2 B | 65,535 packages | Topological build order (`0..upstream_pkg_count` immutable prefix) | Yes (remapped via import table on load) |
| `FileId` | 4 B | 2^32 - 1 files | Sorted `(PackageId, relative_path)` before parallel phase | Yes (package-relative on disk) |
| `ModuleId` | 4 B | 2^32 - 1 modules | Pre-order DFS of deterministic module tree | Yes (package-relative on disk) |
| `DeclId` | 4 B | 2^31 per image | Static decls pre-assigned; synth decls keyed by `(AnalUnit, site_seq)` | Yes (`1-bit Local/Import + 31-bit idx`) |
| `OpenInstanceId` | 4 B | 2^32 - 1 instances | Content-addressed via `OpenInstanceKey` (Hole-canonical) | **No** — serialize canonical `OpenInstanceKey` |
| `ThreadId` | 2 B | `0..127` (7 bits in `UnitSlot`) | Assigned sequentially to worker pool threads (`0` = main) | **No** — strictly runtime ephemeral |
| `DiagId` | 4 B | 2^32 - 1 diagnostics | Allocated per-`AnalUnit`; sorted by source span at report time | **No** — emit canonical sorted diagnostics |
| `LocalIdx` | 4 B | 2^32 - 1 locals/body | Unit-local `0..num_locals` (starts at 0 per `AnalUnit`) | Yes (scoped inside `BodyIr`) |
| `TermId` | 4 B | 2^32 - 1 interned terms | Thread-sharded `(tid << shift) \| local_idx` in `SemanticPool` | **No** — re-indexed/structural hash in `.flimg` |
| `AnalUnit` | 8 B | 65,535 kinds × 2^16 sub × 2^32 id | Deterministic structural identity (`kind`, `sub`, `id`) | Yes (canonical `(kind, sub, stable_id)`) |

> [!NOTE]
> **Bit-Budget Discipline**: `ThreadId` is stored as `u16` in Rust structs for alignment, while `UnitSlot::state` packs `owner_tid` into 7 bits (`0..=127`, enforcing `MAX_THREADS = 128`). If a host machine exposes more than 128 hardware threads, `WorkStealingPool` caps worker threads at `128` unless `UnitSlot::state` bit widths are revised uniformly alongside `WaitGraph`.

---

### 2.2 Layer 1: `Fcu` (Flurry Compilation Unit)

`Fcu` is the sole long-lived compilation database. It is strictly `Send + Sync` with **zero `unsafe impl Sync` hacks**. Every concurrent interior-mutability point inside `Fcu` uses a well-defined, audited synchronization primitive with minimal contention on the hot path.

```rust
pub struct Fcu {
    // ── Immutable configuration & metadata ───────────────────────────────────
    pub target: Option<TargetData>,
    pub protocols: Protocols,                 // Language-item DeclIds, host intrinsics, build modes
    pub packages: Vec<PackageEntry>,          // Indexed by PackageId; metadata, upstream flags, .flimg mmap
    pub modules: ModuleTree,                  // Dense ModuleId -> parent, is_pkg_root, pkg, export SwissTables
    pub build_config: BuildConfigTracker,     // Concurrent set of read `build.*` keys per PackageId

    // ── Per-file / per-package HIR store (NO whole-world hir::Package merge!) ─
    pub hir: HirStore,

    // ── Sharded lock-free-read semantic intern pool (01-semantic-pool.md) ────
    pub pool: SemanticPool,

    // ── Dense declaration catalog (replaces 40+ BTreeMap<OwnerId, _>) ────────
    pub decls: DenseDeclTable,

    // ── Frozen & demand-populated trait / inherent resolution indices ────────
    pub impl_index: FrozenImplIndex,          // Head-indexed SwissTable + BlanketList per Trait
    pub inherent_index: FrozenInherentIndex,  // Head-indexed SwissTable per (TypeHead, SymId)

    // ── Content-addressed specializations & comptime memoization ─────────────
    pub open_instances: OpenInstanceTable,    // Canonical Hole-normalized OpenInstanceId(u32)
    pub comptime_memo: ComptimeMemoTable,     // Pure comptime fn & alias application memo cache
    pub runtime_origins: GlobalRuntimeOrigins,// Content-addressed global RuntimeId (&STATIC, &CONST, DefaultAllocator.default)
    pub refinements: RefinementPool,          // Sharded refinement predicate interner
    pub declared_theory: DeclaredPtcRoot,     // Frozen base PTC constructor/NF theory (immutable root)

    // ── Parallel single-flight execution & incremental dependency engine ─────
    pub units: UnitTable,                     // Atomic single-flight slots per AnalUnit
    pub wait_graph: Mutex<WaitGraph>,         // Touched ONLY on cross-thread contention (slow path)
    pub deps: DepGraph,                       // Zig-style pooled DepEntry + 2-bit bitmap + PO refcounts
    pub diags: DiagnosticStore,               // Per-AnalUnit errors & warnings

    // ── Streaming BodyIr memory controller & thread pool state ───────────────
    pub body_ir_store: BodyIrStore,           // Bounded in-flight byte budget; drops BodyIr post-FnVerify in `check`
    pub scheduler: WorkStealingPool,          // Global LPT injector + per-thread Chase-Lev deques
    pub thread_scratches: Box<[ThreadScratch]>, // Indexed by ThreadId(0..N), cache-line aligned
}
```

#### Synchronization Discipline Across `Fcu` Subsystems

| `Fcu` Subsystem | Concurrency Primitive | Hot-Path Read Cost | Write Path & Frequency |
|---|---|---|---|
| `target`, `protocols`, `packages`, `declared_theory` | Pure immutable `&Fcu` | 0 atomics (plain load) | Frozen before parallel elaboration starts |
| `modules`, `hir` | Immutable `Vec<Arc<FileHir>>` + append-only `ChunkedSlab` | 0 atomics (static files) / 1 `Acquire` (generated chunks) | Stage 3–5 parallel file lowering; rare comptime builder appends |
| `pool`, `refinements` | 64-way sharded hash table + per-thread append chunks | 0 locks (direct index read by `TermId`) | Thread-local chunk append + shard lock on miss (`01-semantic-pool.md`) |
| `decls` (`DenseDeclTable`) | `ChunkedOnceSlab<T>` (`AtomicPtr` chunks + `OnceSlot<T>`) | 0 locks after `pt.ensure_*` (`Acquire` on `UnitSlot`) | Single-flight write-once by owning `AnalUnit` thread |
| `impl_index`, `inherent_index` | Static `.flimg` SwissTables + single-flight bucket publish | 0 locks (SIMD probe) once bucket `Done` | Single-flight `AnalUnit::ImplBucket` on first demand |
| `open_instances`, `comptime_memo`, `runtime_origins` | 64-way sharded open-addressed concurrent tables | 1 shard read-lock or lock-free slab read by ID | Sharded interning on cache miss |
| `units` (`UnitTable`) | 16B `UnitSlot { AtomicU64, AtomicPtr<WaitNode> }` | 1 `Acquire` load (95%+ hit `Done`) | Single CAS `AcqRel` claim + `Release` store on completion |
| `wait_graph` | Single `Mutex<WaitGraph>` | **Never touched on fast path** | Touched only when hitting another thread's `InProgress` unit (~20 ns) |
| `deps` (`DepGraph`) | `RwLock<DepGraphInner>` + `AtomicBitMap2` | **Never touched during unit body elab** | Batched flush once per completed `AnalUnit` (or bypassed under `--no-cache`) |
| `diags` (`DiagnosticStore`) | Per-unit lock-free/sharded append buckets | Read once at final reporting | Written only when an error, warning, or cycle occurs |
| `body_ir_store` | Sharded slot pool + atomic byte counter (`BodyIrBudget`) | Direct index lookup by `BodyIrRef` | Inserted by `FnBody`/`OpenInstance`; evicted post-`FnVerify` in `check` |
| `thread_scratches` | Indexed by `PerThread::tid`, `#[repr(align(64))]` | 0 synchronization (exclusive thread ownership) | Exclusive to thread `tid` (zero false sharing) |

---

#### 2.2.1 `HirStore`: Eliminating Whole-World `hir::Package` Merge

Currently, `compiler/hir/src/lib.rs::Package<'hir>` merges the entire sysroot + all upstream dependencies + current workspace into one `hir::Package<'h>` containing `lazy_bodies: Option<Rc<LazyHirBodies<'h>>>` (forcing `unsafe impl Sync for SyncHirPackage` and eager materialization of all bodies before parallel execution).

In the `Fcu` architecture:
- Each source file is lowered independently (in parallel across Stage 3–5) into a self-contained, immutable, `Send + Sync` **`FileHir`** (backed by a per-file `Bump` arena or zero-copy `.flimg` `mmap` slice for closed upstream packages).
- `HirStore` holds `files: Vec<Arc<FileHir>>` indexed by `FileId(u32)`.
- Every `DeclId(u32)` stores its `(FileId, FileLocalItemIdx)` in `DenseDeclTable::meta[decl_id]` (8 bytes inside the 24-byte `DeclMeta`).
- Reading a declaration's HIR header or body is an O(1), lock-free indexed lookup: `fcu.hir.item(decl_id)` / `fcu.hir.body(decl_id)`.
- **Closed upstream packages** (`builtin`, `meta`, `build`, `attrs`, `std`, unchanged dependencies) never allocate `FileHir` arenas at all during downstream `luna check`: their declarations are backed directly by `.flimg` `mmap` slices ([04-downstream-no-package.md](04-downstream-no-package.md)), and their HIR bodies are only demand-paged if a transparent `comptime fn`, `inline fn`, `open fn`, or generic monomorphization actually references them.
- **Generated HIR items** (`derive`, `BuildStruct`/`BuildEnum`/`BuildNewtype`, `PublishLocalDef`) are appended as immutable chunks to `HirStore::generated_chunks: ChunkedSlab<GeneratedHirChunk>` (append-only fixed-size chunks with atomic length — lock-free reads, zero `fork_package`, zero `Package::clone`!).

```text
  Stage 3–5 (Parallel Per-File)                  Elaboration (Zero-Copy Access)
  ─────────────────────────────                  ──────────────────────────────
  src/a.fl ──► FileHir[FileId(0)] ─┐
  src/b.fl ──► FileHir[FileId(1)] ─┼──► HirStore::files[file_id] ◄── O(1) lock-free read
  std.flimg ──► mmap slice        ─┘                                 via DeclMeta.{file, hir_item}
  comptime derive/BuildStruct ────────► HirStore::generated_chunks ◄── append-only pointer-stable
```

**Why eliminating whole-world HIR merge breaks incremental bottlenecks**:
- Editing `src/a.fl` replaces ONLY `Arc<FileHir>` at `FileId(0)` while reusing every other `Arc<FileHir>` and every upstream `.flimg` `mmap` untouched.
- No global `OwnerId` renumbering occurs when a file gains or loses private helper items: file-local `hir_item` indices stay local to `FileHir`, and only items whose `HeaderHirHash` or `BodyHirHash` actually changed trigger `DepGraph` invalidation (§5.3).

---

#### 2.2.2 `DenseDeclTable`: Replacing 40+ `BTreeMap<OwnerId, _>`

In the old `Checker`, looking up metadata for a declaration required traversing 40+ separate `BTreeMap<OwnerId, T>` / `BTreeMap<DeclarationId, T>` / `CowArc<BTreeMap<...>>` / `TrackedMap<...>` trees (each pointer-chasing through B-tree nodes and causing massive L1/L2 cache misses and `CowArc` clone traffic).

`DenseDeclTable` uses **chunked SoA (Structure of Arrays) slabs** indexed directly by `DeclId(u32)`:

```rust
/// Fixed-size chunked slab guaranteeing pointer stability for lock-free concurrent readers.
/// Chunk size = 4096 entries (shift = 12, mask = 0xFFF).
/// Upper 20 bits = chunk_idx, lower 12 bits = offset within chunk.
pub struct ChunkedOnceSlab<T> {
    chunks: [AtomicPtr<OnceSlot<T>>; MAX_CHUNKS], // e.g., 256 chunks = 1,048,576 decls (2 KiB header)
}

/// Write-once slot published by the single-flight owner of the corresponding AnalUnit.
/// Readers who have completed `pt.ensure_*(decl)` read with `Acquire` -> zero locks!
#[repr(C)]
pub struct OnceSlot<T> {
    state: AtomicU8, // 0 = Empty, 1 = Published
    value: UnsafeCell<MaybeUninit<T>>,
}
```

##### Lock-Free Soundness Proof for `ChunkedOnceSlab<T>`

`ChunkedOnceSlab<T>` guarantees pointer stability and zero data races without ever holding a read lock:

1. **Chunk allocation (`ensure_chunk`)**: On first write to `chunk_idx = decl.0 >> 12`, the writer checks `chunks[chunk_idx].load(Ordering::Acquire)`. If null, it allocates a boxed `[OnceSlot<T>; 4096]` initialized to `state = 0` and performs `compare_exchange(null, ptr, Ordering::AcqRel, Ordering::Acquire)`. If another thread wins the race, the loser frees its unused box and uses the winning pointer. Chunks are never moved or reallocated for the lifetime of `Fcu`, so `&'fcu T` references handed out by `pt.ensure_*()` remain valid indefinitely.
2. **Single-flight publication (`publish`)**: Because `UnitTable` guarantees that at most one thread owns `AnalUnit::DeclSig(decl)` (or the corresponding producer unit) at a time, only one writer ever writes `slot.value.get().write(val)`. Immediately afterward it executes `slot.state.store(1, Ordering::Release)` before marking `UnitSlot` as `Done` with `Ordering::Release`.
3. **Lock-free read (`get_published`)**: Any caller that arrives via `pt.ensure_*(decl)` has already observed `UnitSlot::Tag::Done` via `Ordering::Acquire` (establishing a happens-before edge from the writer's `Release` store). Reading `chunks[chunk_idx]` with `Acquire` and dereferencing `&*slot.value.get().assume_init_ref()` is strictly race-free under the C++20/Rust memory model. In debug builds, `debug_assert_eq!(slot.state.load(Ordering::Acquire), 1)` catches any accidental bypass of `pt.ensure_*()`.

##### Hot/Cold Slab Partitioning

`DenseDeclTable` splits hot and cold metadata into separate parallel slabs so hot elaboration paths never pull cold reflection/diagnostic data into 64B cache lines:

| Slab / Column | Key | Element Type | Populated By | Cold/Hot |
|---|---|---|---|---|
| `meta` | `DeclId` | `DeclMeta { pkg: PackageId, file: FileId, module: ModuleId, kind: DeclKind, flags: DeclFlags, hir_item: u32, name: SymId, parent: Option<DeclId> }` (24B, frozen before elab) | Frontend / `.flimg` | **Hot** |
| `sigs` | `DeclId` | `DeclSigData { sig: TermId, type_params: SliceId, normal_params: SliceId, param_domains: SliceId, capabilities: SliceId, requirements: SliceId, result_guarantees: SliceId, defaults: SliceId, lexical_plan: Option<LexicalPlanId>, attrs: DeclAttrBits }` | `AnalUnit::DeclSig` | **Hot** |
| `nominals` | `DeclId` | `NominalHeaderData` (`StructHeader` / `EnumHeader` / `NewtypeHeader`, field/variant `TermId` slices, `PackedMode`, alignment, volatile flags) | `AnalUnit::NominalHeader` | **Hot** |
| `layouts` | `DeclId` | `NominalLayoutData` (concrete/parametric layout metadata, bit-packed validation state) | `AnalUnit::NominalLayout` | **Hot** |
| `traits` | `DeclId` | `TraitHeaderData` (self param, type params, member `DeclId`s, trait kind and method stages, super-capabilities) | `AnalUnit::TraitHeader` | **Hot** |
| `impls` | `DeclId` | `ImplHeaderData` (trait `DeclId`, subject `TermId`, type params, clauses, `ImplPhase`, optional `impl:name` `SymId`, associated recipes, method `DeclId`s) | `AnalUnit::ImplHeader` | **Hot** |
| `assoc_recipes` | `DeclId` | `AssociatedRecipeData` (associated type equation / const initializer `TermId` / `BodyIrRef`) | `AnalUnit::TraitAssoc` | **Warm** |
| `consts` | `DeclId` | `ConstValData { ty: TermId, val: TermId }` | `AnalUnit::ConstVal` | **Hot** |
| `statics` | `DeclId` | `StaticData { ty: TermId, init: TermId, is_mut: bool, volatile: bool }` | `AnalUnit::StaticDecl` | **Warm** |
| `aliases` | `DeclId` | `AliasDefData { contract: AliasContract, scope: Option<DeclId>, type_views: SliceId, is_abstract: bool }` | `AnalUnit::AliasDef` | **Warm** |
| `open_defs` | `DeclId` | `OpenDefData` (parameter annotations, result annotation, default types/deps, `CheckedRegions`, `requires_open_instance`) | `AnalUnit::OpenDef` | **Warm** |
| `generators` | `DeclId` | `GeneratorData` (`CodeGenerator` / `PatternGenerator` / `DataConsumer` / `QuoteFnArm` templates) | `AnalUnit::{Code,Pattern}Generator` | **Warm** |
| `bodies` | `DeclId` | `AtomicBodyRef` (points to `BodyIr` in `BodyIrStore`; atomically cleared after `FnVerify` in `luna check`; capped at `<= 64 MiB` via `BodyIrBudget` in `luna build`/`test`) | `AnalUnit::FnBody` | **Warm/Ephemeral** |
| `comptime_bytecode` | `DeclId` | `OnceLock<Arc<ComptimeBytecode>>` (Tier 1 lazy bytecode compiled directly from `BodyIr` on hot `comptime fn`s, [03-body-ir-and-comptime.md](03-body-ir-and-comptime.md)) | `ComptimeVm` Tier 1 | **Warm** |
| `verify_summaries` | `DeclId` | `FnVerificationSummary` (80B Pod certificate + `ExtraSlice`s in `Fcu::summary_extra`, [04-downstream-no-package.md](04-downstream-no-package.md)) | `AnalUnit::FnVerify` | **Hot** |
| `contracts` | `DeclId` | `ContractData` (preconditions, postconditions, decreases, outcomes, safety level, `ContractBoundary`) | `AnalUnit::DeclSig` / `FnBody` | **Cold** |
| `cold_diag` | `DeclId` | `ColdDeclDiag { canonical_path: SymId, span: SourceRange, reflection_span: SourceRange }` | Lazy / `.flimg` cold section | **Cold** |

Notice that `DeclMeta` is only **24 bytes** (2.6 entries per 64B cache line) and `FnVerificationSummary` is an **80-byte Pod certificate**. A hot call-site type check in `UnitElab` touches only `meta`, `sigs`, and `nominals`—never faulting in `contracts` or `cold_diag` unless a verification check or diagnostic message explicitly requests them.

##### Dynamic / Generated `DeclId` Allocation (Zero Races, 100% Deterministic)

- **Static declarations**: Static source declarations across all packages receive contiguous `DeclId(0..static_decl_count)` in canonical topological order `(PackageId, FileId, item_index)` BEFORE any parallel elaboration starts.
- **Synthesized declarations**: Synthesized declarations produced at comptime (`BuildStruct`, `BuildEnum`, `BuildNewtype`, `PublishLocalDef`, `computed_scalar_packets`) are NOT allocated from a global sequential counter! Instead, they are interned by a **canonical structural/provenance key** `(parent_anal_unit: AnalUnit, site_seq: u32)` (or content hash of the descriptor for pure builders) into `DenseDeclTable::synth_map`, returning a deterministic `DeclId` mapped into the chunked slab. Because `parent_anal_unit` is executed by a single thread under single-flight semantics and `site_seq` is local to that unit, the identity is 100% invariant to thread count and scheduling order!
- **Speculative probe isolation**: Synthesized declarations are never registered in `DenseDeclTable::synth_map` while `UnitElab::undo.in_speculative_probe()` is true; if a comptime builder is reached during speculative candidate probing, the guard in §2.4 returns `SpeculativeNonReplayable` until the winning candidate commits.

---

#### 2.2.3 `FrozenImplIndex` & `FrozenInherentIndex`

Following [incremental-architecture.md](../incremental-architecture.md) and [dod-and-parallelism.md](../dod-and-parallelism.md), trait and inherent lookup are designed around structural locality so that no query ever scans all `impl` blocks in the program.

##### Two-Tier Orphan Locality

- **Anonymous `impl Trait for Type` and anonymous `derive`**:
  - Restricted to `Trait`'s or `Type`'s defining module and its **non-root submodules** (`!modules.is_pkg_root(target_mod)`).
  - Indexed into sharded head buckets:
    - `ImplBucketKey { trait_id: DeclId, head: TypeHeadKey }` → SwissTable lookup (`mmap`-compatible static table for closed upstream packages + compact frozen table for current package).
    - `BlanketList(trait_id: DeclId)` → compact slice of blanket `DeclId`s (such as `impl Once for T where T {}` in `builtin.resources`).
    - Builtin-type impl exemption for the 6 builtin packages (`builtin`, `meta`, `build`, `attrs`, `std`, `verification`) is indexed cleanly in Wave 0's immutable sysroot `.flimg` SwissTable. User packages do not receive this exemption.
- **Named `impl:name` / `derive:name`**:
  - never enter `FrozenImplIndex`.
  - Live in `ModuleTree::export_slot(module, name)` and are activated only via explicit perspective (`.as(name)` / `impl use`) tracked in `UnitElab::local_defs.mounted_named_impls`.

```flurry
-- Valid: anonymous impl inside Type's non-root submodule
mod geometry {
    pub struct Point {
        pub x: f64,
        pub y: f64,
    }

    mod formatting {
        use .Point;
        use std.fmt;

        -- Legal: `formatting` is a non-root submodule of `geometry` (owner of `Point`)
        impl fmt.Display for Point {
            fn fmt(*self, w: *fmt.Formatter) -> !fmt.FormatErr void {
                w.write_str("Point")
            }
        }
    }
}
```

```flurry
-- REJECTED (orphan locality violation):
-- An unrelated sibling module cannot declare an anonymous impl for foreign Trait + foreign Type.
-- Must use a named perspective (`impl:my_display ...`) or move into a non-root submodule
-- of either `fmt.Display` or `geometry.Point`.
mod unrelated {
    use .geometry.Point;
    use std.fmt;

    -- Compile error: orphan anonymous `impl` outside defining module subtrees
    impl fmt.Display for Point {
        fn fmt(*self, w: *fmt.Formatter) -> !fmt.FormatErr void {
            w.write_str("invalid")
        }
    }
}
```

##### On-Demand Bucket Construction (Single-Flight)

Rather than eagerly elaborating all `impl` blocks across the entire sysroot + workspace before checking a single function body:
1. `HirStore` records a lightweight **syntactic head pre-index** `(TraitDefId, HeadKind/SymId) -> SmallVec<DeclId>` during Stage 5 HIR lowering (O(1) per `impl`, no type-checking!).
2. When `UnitElab` queries `pt.resolve_trait_impl(trait_id, head_key)`:
   - Records `Dependee::ImplSet { trait_id, head: head_key }` (and `Dependee::BlanketImplSet(trait_id)`).
   - Calls `pt.ensure_impl_bucket(trait_id, head_key)` — which runs single-flight `AnalUnit::ImplHeader(impl_decl)` for ONLY the candidate `impl`s in that specific `(trait_id, head_key)` bucket (plus `BlanketList(trait_id)`), runs bucket coherence verification (`AnalUnit::ImplCoherence`, realized as the coherence pass of `AnalUnit::ImplBucket` to verify no overlapping anonymous impls in the bucket), and publishes the immutable slice into `FrozenImplIndex`!
   - Closed upstream `.flimg` buckets are already pre-built and coherence-verified; querying them performs a direct zero-copy SIMD SwissTable probe with zero elaboration!
3. `FrozenInherentIndex` follows the identical pattern keyed by `(TypeHeadKey, method_name: SymId)`, recording `Dependee::InherentSet { head, name }`. Adding an unrelated method `baz` to `struct Point` dirties only `InherentSet { Point, "baz" }` and never invalidates callers of `Point.distance`.

##### Block-Local & Dynamically Generated `impl`s

- Local `impl`s published inside a function body or `loose` comptime block stay in `UnitElab::local_defs.local_impl_overlay` (scoped strictly to that unit's visibility frontier, per `development/elaboration-state-and-publication.md` §2) and never mutate `FrozenImplIndex`.
- This completely eliminates the legacy `mutated_global_world` single-threaded fallback in `parallel.rs`: a function that defines local types or local `impl`s elaborates in parallel alongside every other function with zero cross-thread interference.

---

#### 2.2.4 `OpenInstanceTable`: Content-Addressed, Hole-Normalized Open Specialization

Currently, `generated_functions.rs` assigns sequential `DeclarationId { package: u64::MAX - 1, local: next }` integers, forcing `parallel.rs` to maintain `SharedOpenCache`, `open_instance_stash`, `open_instance_stash_epoch`, `bundle_is_self_contained`, `replay_shared_open_bundle`, and `IdRemapper` — and achieves only a **~2% cache hit rate** on `quote .allocator` containers (`Vec`, `String`, `JsonDoc`) because call-site `RuntimeId`s leak into `InstanceKey`.

Under `Fcu`:
1. **Canonical Hole-Normalized Key** (aligned with [01-semantic-pool.md](01-semantic-pool.md)):
   ```rust
   #[derive(Clone, Copy, PartialEq, Eq, Hash)]
   #[repr(C)]
   pub struct OpenInstanceKey {
       pub owner: DeclId,              // The open fn / open method DeclId
       pub decl_inputs: SliceId,       // Interned Slice<TermId> with call-site RuntimeIds
                                       // canonicalized to de Bruijn Hole(0), Hole(1), ...!
       pub ordinary_inputs: SliceId,   // Interned Slice<Option<TermId>> (Hole-canonicalized)
       pub signature_core: TermId,     // Hole-canonicalized signature TermId
       pub capability_env: SliceId,    // Interned Slice<TermId> of required trait evidence
   }
   ```
   Two call sites `vec1.push(x)` (with `allocator = &arena_a`) and `vec2.push(y)` (with `allocator = &arena_b`) share the **exact same `OpenInstanceKey`** (both canonicalize their distinct `RuntimeId`s to `Hole(0)`), raising cache hit rate from **~2% to >90%** while call-site `TypeRef { core, env }` preserves full runtime-dependent type distinction ([AGENTS.md](../../../AGENTS.md): shared `core` never implies full type equality when `env` differs)!

##### Hole-Canonicalization Walkthrough

Suppose two different functions on two different worker threads invoke `Vec.push`:
- **Thread 2** (`fn build_request`) has local `arena_req: *ArenaAllocator` (`RuntimeId = local_17`), calling `req_buf.push(b)`:
  - Raw inputs: `[Type(u8), Type(ArenaAllocator), Runtime(local_17)]`.
  - Canonicalizer scans left-to-right, assigning the first encountered call-site `RuntimeId` (`local_17`) to `Hole(0)`.
  - Produces `decl_inputs = [Type(u8), Type(ArenaAllocator), Hole(0)]`, call-site `env = RuntimeEnv([local_17])`.
- **Thread 5** (`fn parse_header`) has local `arena_hdr: *ArenaAllocator` (`RuntimeId = local_4`), calling `hdr_buf.push(c)`:
  - Raw inputs: `[Type(u8), Type(ArenaAllocator), Runtime(local_4)]`.
  - Canonicalizer assigns `local_4` to `Hole(0)`.
  - Produces the **exact same `decl_inputs = [Type(u8), Type(ArenaAllocator), Hole(0)]`** and **exact same `OpenInstanceKey`**, with distinct call-site `env = RuntimeEnv([local_4])`.
- **Exception for global identity-sensitive constants (`DefaultAllocator.default`)**:
  - When the allocator argument is the global constant `std.mem.DefaultAllocator.default`, `Id<allocator> == Id<DefaultAllocator.default>` evaluates to `true` at comptime (eliminating `AllocErr` from `DecideAllocErr(allocator)`!).
  - Global constant runtime origins (`Fcu::runtime_origins`) are preserved as their canonical global `TermId` rather than erased to `Hole(0)` whenever the open signature inspects `Id<allocator>` or branches on `is_default_allocator(allocator)`. Thus `Vec<u8, DefaultAllocator, DefaultAllocator.default>.push` (returning `()`) and `Vec<u8, ArenaAllocator, Hole(0)>.push` (returning `!AllocErr ()`) canonicalize to two distinct, semantically exact `OpenInstanceKey`s—and all default-allocator call sites across the entire program share one single instance!

2. **Sharded Concurrent Interning**:
   - `OpenInstanceTable::get_or_intern(key) -> OpenInstanceId` uses a 64-way sharded open-addressed table (identical concurrency pattern to `SemanticPool`).
   - `OpenInstanceId` is **content-addressed** — calling it from Thread 0 or Thread 7 returns the exact same `OpenInstanceId` slot, and elaborating its body runs under the standard single-flight `AnalUnit::OpenInstance(id)`!
   - **Zero `next` counter, zero `decl_remap`, zero `SharedOpenBundle` replay, zero `open_instance_stash`!**

#### 2.2.5 `DiagnosticStore`: Per-`AnalUnit` Deterministic Multi-Thread Reporting

In legacy `Checker` + `parallel.rs`, warnings accumulated into a global `Vec<Warning>` and worker-local deltas were merged sequentially at the end of a parallel batch—causing diagnostic order to fluctuate if any task order shifted, and making incremental warning preservation fragile when only one function re-ran.

`Fcu::diags` (modeled on Zig `Compilation.zig:4017–4056`) stores every error and warning **strictly keyed by its owning `AnalUnit`**:

```rust
pub struct DiagnosticStore {
    /// Sharded per-unit diagnostic vectors. Each AnalUnit's single-flight owner replaces
    /// its own bucket atomically when that unit completes or fails; untouched units retain
    /// their previous warnings/errors seamlessly across incremental epochs!
    by_unit: ShardedMap<AnalUnit, SmallVec<[Diagnostic; 2]>>,
    /// Deduplication table for cross-thread cycle diagnostics keyed by canonical `u_min`.
    /// Guarantees that even when two threads detect the same cycle simultaneously,
    /// exactly one diagnostic is emitted for the entire cycle!
    recorded_cycles: Mutex<FxHashSet<(AnalUnit, u128)>>,
    /// Monotonic diagnostic handle allocator (used solely as opaque `DiagId` in `UnitSlot::Failed`).
    next_diag_id: AtomicU32,
}
```

**Three Critical Properties of `DiagnosticStore`**:
1. **Incremental Warning Retention**: When `FnBody(A)` emitted a warning in Epoch 1 and Epoch 2 edits only `FnBody(B)`, `FnBody(A)` is never re-analyzed—yet `DiagnosticStore::by_unit[FnBody(A)]` still holds `A`'s warning! When `FnBody(B)` re-runs, it replaces ONLY `by_unit[FnBody(B)]` (clearing any fixed errors/warnings from `B` while preserving every other unit's diagnostics).
2. **Transitive Failure Suppression**: When `AnalUnit` U fails with a root error, it records its diagnostic(s) into `by_unit[U]` and publishes `Tag::Failed(first_diag_id)` to `UnitSlot`. Downstream callers observing `Failed` transition to `Tag::TransitiveFail` and write **zero** diagnostics to `by_unit[caller]`, eliminating cascading noise regardless of thread arrival order.
3. **Schedule-Independent Canonical Sort Order**: At report time, the driver collects all entries from `by_unit` and sorts them deterministically by:
   ```text
   (FileId, byte_start, byte_end, severity_rank, AnalUnit, canonical_message_text)
   ```
   Because `FileId`, byte offsets, `AnalUnit` (`(kind, sub, id)`), and rendered messages are 100% independent of `ThreadId` and `TermId` raw bits, output order is bit-identical across `-j 1`, `-j 4`, and `-j 16`.

#### 2.2.6 `ComptimeMemoTable`, `GlobalRuntimeOrigins` & `BuildConfigTracker`

Three auxiliary shared concurrent tables inside `Fcu` replace six legacy `Checker` maps (`pre_world_pure_memo`, `completed_aliases`, `template_code_values`, `observed_associated_types`, `validated_bit_packed_instances`, `global_runtime_origin_ids`, `global_runtime_deliveries`, and `tracked_build_keys`):

```rust
/// Unified 64-way sharded memoization tables for pure comptime & type-level computations.
/// Eliminates the legacy L1/L2 `PreWorldPureMemo` split and `RequiredWorldEpoch` thrashing!
pub struct ComptimeMemoTable {
    /// Pure comptime fn calls: `(callee: DeclId, args: SliceId) -> MemoOutcome { value: TermId, deps: SliceId }`.
    /// Storing the transitive `deps` slice allows cache-hit callers to inherit every `Dependee`
    /// observed by the memoized call, keeping incremental invalidation 100% sound!
    pub pure_calls: ShardedMap<(DeclId, SliceId), PureMemoEntry>,
    /// Completed type alias applications: `(alias: DeclId, args: SliceId) -> TermId`.
    pub alias_apps: ShardedMap<(DeclId, SliceId), TermId>,
    /// CMTT template expression code values: `(owner: DeclId, item_local: u32) -> Arc<ExpressionCode>`.
    pub template_codes: ShardedMap<(DeclId, u32), Arc<ExpressionCode>>,
    /// Observed associated type projections with conflict validation:
    /// `(subject: TermId, assoc_decl: DeclId, args: SliceId) -> TermId`.
    pub observed_assoc_types: ShardedMap<(TermId, DeclId, SliceId), TermId>,
    /// Validated bit-packed nominal instantiations: `(nominal: DeclId, args: SliceId)`.
    pub validated_bit_packed: ShardedSet<(DeclId, SliceId)>,
}

/// Content-addressed interner for global runtime identity origins (`&STATIC`, `&CONST`,
/// and `std.mem.DefaultAllocator.default`). Replaces legacy `Checker::next_runtime_id`.
pub struct GlobalRuntimeOrigins {
    pub by_origin: ShardedMap<GlobalRuntimeOrigin, GlobalRuntimeId>,
    pub deliveries: ChunkedOnceSlab<GlobalRuntimeDelivery>,
}

/// Concurrent tracker for `build.*` configuration keys read during compilation.
/// Every read records `Dependee::BuildConfigKey { pkg, key }` into `pt.dep_sink`.
pub struct BuildConfigTracker {
    pub values: FxHashMap<(PackageId, SymId), BuildConfigVal>, // immutable snapshot for current epoch
    pub observed: ShardedSet<(PackageId, SymId)>,              // concurrent telemetry for build cache invalidation
}
```

**Why `PureMemoEntry` Records Transitive `deps: SliceId`**:
- Suppose `AnalUnit::FnBody(A)` calls pure comptime function `f(4)` on Thread 0. `f(4)` misses `pure_calls`, evaluates `f`, observes `Dependee::SrcBodyHash(f)` and `Dependee::ConstVal(TABLE)`, and stores `PureMemoEntry { value, deps: [SrcBodyHash(f), ConstVal(TABLE)] }`.
- Later, `AnalUnit::FnBody(B)` calls `f(4)` on Thread 3 and hits `pure_calls` immediately without re-executing `ComptimeVm`.
- Upon hitting the cache, `PerThread` copies `entry.deps` into `B`'s `dep_sink` in `O(|deps|)`! If a subsequent incremental edit modifies `const TABLE`, BOTH `FnBody(A)` and `FnBody(B)` are invalidated accurately even though `B` never ran `f(4)` directly.

---

### 2.3 Layer 2: `PerThread<'fcu>` (~64 Bytes, Zero Global Cloning)

Modeled directly on Zig's `Zcu/PerThread.zig`, `PerThread<'fcu>` is a tiny, non-`Sync`, thread-affine handle passed down the call stack (`pt: &mut PerThread<'fcu>`). It fits in a single 64-byte cache line:

```rust
#[repr(C)]
pub struct PerThread<'fcu> {
    /// Immutable shared reference to the Flurry Compilation Unit (8 bytes).
    pub fcu: &'fcu Fcu,
    /// Dense worker thread index `0..N-1` (2 bytes). Used for lock-free
    /// `SemanticPool::Local[tid]` appends and `WaitGraph` ownership tracking.
    pub tid: ThreadId,
    /// Current cooperative work-stealing nesting depth (2 bytes, capped at MAX_STEAL_NESTING = 8).
    pub steal_depth: u16,
    /// Reserved alignment padding / debug flags (4 bytes).
    pub flags: u32,
    /// Currently executing AnalUnit on this thread (8 bytes).
    /// Any `pt.ensure_*()` call automatically records a Dependee edge on `active_unit`
    /// and a wait-edge in `WaitGraph` if contention occurs.
    pub active_unit: AnalUnit,
    /// Active dependency collector pointer for `active_unit` (8 bytes, null outside unit elab).
    pub dep_sink: *mut LocalDepSink,
    /// Pointer to this thread's cache-line-aligned reusable scratch slabs & deque (8 bytes).
    pub scratch: &'fcu ThreadScratch,
    /// Per-thread cumulative work-budget / telemetry counters (24 bytes).
    pub stats: ThreadStats,
}
// Total size: 8 + 2 + 2 + 4 + 8 + 8 + 8 + 24 = 64 bytes (exact 1 cache line!)
```

#### Cache-Line Byte Map of `PerThread<'fcu>`

| Byte Offset | Field | Size | Access Pattern |
|---:|---|---:|---|
| `0..8` | `fcu: &'fcu Fcu` | 8 B | Read on every `ensure_*` and pool intern |
| `8..10` | `tid: ThreadId` | 2 B | Read on every `SemanticPool::intern` and `UnitSlot` CAS |
| `10..12` | `steal_depth: u16` | 2 B | Checked/incremented on contention slow path |
| `12..16` | `flags: u32` | 4 B | Debug/telemetry toggles (e.g. `TRACK_DEPS` cached copy) |
| `16..24` | `active_unit: AnalUnit` | 8 B | Saved/restored on every nested `drive_unit` entry/exit |
| `24..32` | `dep_sink: *mut LocalDepSink` | 8 B | Written on every `ensure_*` to record `Dependee` edge |
| `32..40` | `scratch: &'fcu ThreadScratch` | 8 B | Borrowed on unit entry for bump arena lease & `active_stack` |
| `40..64` | `stats: ThreadStats` | 24 B | `comptime_steps: u64`, `units_executed: u64`, `steals: u32`, `waits: u32` |

`ThreadScratch` (one per worker thread, `#[repr(align(64))]` to eliminate false sharing) owns:
- `bump_pool: UnsafeCell<Vec<BumpArena>>`: a stack of reusable bump arenas (typically depth 1–3 when nested `ensure_*` or cooperative stealing happens). When a `UnitElab<'pt>` finishes, its bump arena calls `arena.reset()` (resets cursor to 0, retains backing chunk memory up to a 4 MB high-water mark; chunks above 4 MB are released back to the OS allocator so one pathological giant function cannot pin memory permanently) and returns it to `bump_pool` — **zero `malloc`/`free` churn between functions!**
- `steal_worker: UnsafeCell<Worker<AnalUnit>>`: Chase-Lev work-stealing deque handle for this thread.
- `active_stack: UnsafeCell<SmallVec<[AnalUnit; 16]>>`: this thread's exact active `AnalUnit` call stack for O(1) intra-thread cycle detection before ever touching `Fcu::wait_graph`.
- `active_comptime_frames: UnsafeCell<SmallVec<[(DeclId, ComptimeRootKind); 8]>>`: per-thread comptime re-entrancy guard (replacing `Checker::active_required`, field #98).
- `implicit_call_site: Cell<Option<ImplicitCallSite>>`: transient source-location cursor for `ImplicitPassing` during an active call (replacing `Checker::active_implicit_call_site`, field #102).

#### Uniform `pt.ensure_*()` Contract

Every cross-unit semantic query goes through a uniform `PerThread` method:

```rust
impl<'fcu> PerThread<'fcu> {
    pub fn ensure_decl_sig(&mut self, decl: DeclId) -> ElabResult<&'fcu DeclSigData>;
    pub fn ensure_decl_attrs(&mut self, decl: DeclId) -> ElabResult<DeclAttrBits>;
    pub fn ensure_nominal_header(&mut self, decl: DeclId) -> ElabResult<&'fcu NominalHeaderData>;
    pub fn ensure_nominal_layout(&mut self, decl: DeclId) -> ElabResult<&'fcu NominalLayoutData>;
    pub fn ensure_const_val(&mut self, decl: DeclId) -> ElabResult<ConstValData>;
    pub fn ensure_static_decl(&mut self, decl: DeclId) -> ElabResult<&'fcu StaticData>;
    pub fn ensure_trait_header(&mut self, decl: DeclId) -> ElabResult<&'fcu TraitHeaderData>;
    pub fn ensure_trait_assoc(&mut self, decl: DeclId) -> ElabResult<&'fcu AssociatedRecipeData>;
    pub fn ensure_impl_header(&mut self, decl: DeclId) -> ElabResult<&'fcu ImplHeaderData>;
    pub fn ensure_impl_bucket(&mut self, trait_id: DeclId, head: TypeHeadKey) -> ElabResult<&'fcu [DeclId]>;
    pub fn resolve_trait_impl(&mut self, trait_id: DeclId, subject: TypeRef) -> ElabResult<ImplMatch>;
    pub fn ensure_alias_def(&mut self, decl: DeclId) -> ElabResult<&'fcu AliasDefData>;
    pub fn ensure_open_def(&mut self, decl: DeclId) -> ElabResult<&'fcu OpenDefData>;
    pub fn ensure_fn_body(&mut self, decl: DeclId) -> ElabResult<BodyIrRef>;
    pub fn ensure_comptime_body(&mut self, decl: DeclId) -> ElabResult<BodyIrRef>;
    pub fn ensure_open_instance(&mut self, id: OpenInstanceId) -> ElabResult<BodyIrRef>;
    pub fn ensure_fn_verify(&mut self, key: VerifyKey) -> ElabResult<&'fcu FnVerificationSummary>;
    pub fn ensure_code_generator(&mut self, decl: DeclId) -> ElabResult<&'fcu GeneratorData>;
    pub fn ensure_pattern_generator(&mut self, decl: DeclId) -> ElabResult<&'fcu GeneratorData>;
    pub fn ensure_data_consumer(&mut self, decl: DeclId) -> ElabResult<&'fcu GeneratorData>;
    pub fn ensure_module_export(&mut self, module: ModuleId, name: SymId) -> ElabResult<Option<DeclId>>;
}
```

Every `ensure_*` method follows the **exact same 3-step protocol**:
1. **Record Dependee**: Insert the corresponding `Dependee` into `self.dep_sink` (deduplicated locally in O(1) via `FxHashSet<Dependee>`). Note that the edge is recorded *before* checking whether the target is already `Done` or needs execution, so both cache hits and cache misses produce identical dependency graphs!
2. **Drive Single-Flight `UnitTable`**: Run `self.drive_unit(unit)` (§4.2) — lock-free fast path if already `Done` (1 atomic `Acquire` load!), or execute/steal/wait if `Unstarted`/`InProgress`.
3. **Return Immutable Reference**: Borrow directly from `DenseDeclTable`'s `OnceSlot` or `BodyIrStore` — zero clones!

##### Nested `active_unit` & `dep_sink` Save/Restore Invariant

When `UnitElab` for `FnBody(A)` calls `pt.ensure_decl_sig(B)` and `DeclSig(B)` happens to be `Unstarted`, the same thread claims and executes `DeclSig(B)` inline before returning to `FnBody(A)`:
- `drive_unit(DeclSig(B))` saves `(prev_unit = FnBody(A), prev_sink = &mut A.dep_sink)` on the Rust call stack, sets `pt.active_unit = DeclSig(B)` and `pt.dep_sink = &mut B.dep_sink`, and pushes `DeclSig(B)` onto `scratch.active_stack`.
- All queries made while elaborating `DeclSig(B)` (for instance, `ensure_nominal_header(Point)`) record edges on **`B.dep_sink`**, never polluting `A.dep_sink`!
- An RAII guard unconditionally restores `(pt.active_unit, pt.dep_sink)` and pops `scratch.active_stack` on both `Ok` and `Err`/unwind.
- Thus `FnBody(A)` depends ONLY on `DeclSig(B)` (its direct semantic dependency), while `DeclSig(B)` depends on `NominalHeader(Point)`—preserving exact fine-grained Early-Cutoff boundaries (§5.3).

#### 2.3.1 Interleaved Elaboration & Comptime Stack Trace

Flurry interleaves elaboration and comptime execution ([AGENTS.md](../../../AGENTS.md), [staging-and-freezing.md](../staging-and-freezing.md)). Trace how a single worker thread (`tid = 2`) handles a nested chain where `FnBody(encode)` calls a generic function whose signature depends on `const HEADER_BYTES`, which in turn invokes a `pure comptime fn`:

```flurry
-- Idiomatic Flurry: interleaved elaboration + pure comptime evaluation
pure comptime fn header_size(version: usize) -> usize {
    version * 4 + 8
}

const HEADER_BYTES: usize = header_size(2);

fn build_header() -> Array<u8, HEADER_BYTES> {
    Array<u8, HEADER_BYTES>.from_repeat(0)
}

fn encode() -> usize {
    let hdr = build_header();
    hdr.len()
}
```

Exact evolution of `PerThread(tid = 2)` during cold elaboration of `encode`:

| Depth | `pt.active_unit` | `scratch.active_stack` | `pt.dep_sink` Target | `bump_pool` Leases Held | Triggering Action |
|---:|---|---|---|---:|---|
| 0 | `FnBody(encode)` | `[FnBody(encode)]` | `encode.dep_sink` | 1 (`arena_0`) | Calls `pt.ensure_decl_sig(build_header)` → records `DeclSig(build_header)` in `encode.dep_sink` |
| 1 | `DeclSig(build_header)` | `[FnBody(encode), DeclSig(build_header)]` | `build_header_sig.dep_sink` | 2 (`arena_0`, `arena_1`) | Evaluates `[u8; HEADER_BYTES]` → calls `pt.ensure_const_val(HEADER_BYTES)` → records `ConstVal(HEADER_BYTES)` in `build_header_sig.dep_sink` |
| 2 | `ConstVal(HEADER_BYTES)` | `[..., ConstVal(HEADER_BYTES)]` | `header_bytes.dep_sink` | 3 (`arena_0..2`) | Invokes `header_size(2)` in `ComptimeVm` → checks `Fcu::comptime_memo.pure_calls` (miss) → calls `pt.ensure_comptime_body(header_size)` |
| 3 | `FnBody(header_size)` | `[..., FnBody(header_size)]` | `header_size.dep_sink` | 4 (`arena_0..3`) | Elaborates `header_size` body → emits `BodyIr` → flushes `SrcBodyHash(header_size)` → publishes `Done` → returns `arena_3` to `bump_pool` |
| 2 | `ConstVal(HEADER_BYTES)` | `[..., ConstVal(HEADER_BYTES)]` | `header_bytes.dep_sink` | 3 (`arena_0..2`) | `ComptimeVm` executes `BodyIr(header_size)` directly on `pt` (zero miniature `nir::Package`!) → evaluates `16: usize` → stores `PureMemoEntry` + publishes `ConstValData { usize, 16 }` → returns `arena_2` |
| 1 | `DeclSig(build_header)` | `[FnBody(encode), DeclSig(build_header)]` | `build_header_sig.dep_sink` | 2 (`arena_0`, `arena_1`) | Interns `[u8; 16]` in `SemanticPool(tid=2)` → publishes `DeclSigData` → returns `arena_1` |
| 0 | `FnBody(encode)` | `[FnBody(encode)]` | `encode.dep_sink` | 1 (`arena_0`) | Type-checks `hdr.len()` as `usize` → emits `BodyIr(encode)` → publishes `Done` → resets & returns `arena_0` |

Notice three critical consequences of this stack trace:
1. **Exact Dependency Partitioning**: `FnBody(encode)` subscribes ONLY to `DeclSig(build_header)`; `DeclSig(build_header)` subscribes ONLY to `ConstVal(HEADER_BYTES)`; `ConstVal(HEADER_BYTES)` subscribes to `SrcBodyHash(header_size)`. Every intermediate boundary is an independent Early-Cutoff checkpoint!
2. **Zero Heap Churn Across Nesting**: All four bump arenas (`arena_0..3`) remain in `ThreadScratch::bump_pool` (reset to cursor 0 on return) and are reused immediately by the next `FnBody` on Thread 2.
3. **Zero Staging Freezes of Active Inference Variables**: Each depth creates its own `UnitElab<'pt>` with an isolated `InferenceArena`; `DeclSig(build_header)` freezes its own `InferenceTerm`s to `TermId` before returning to `FnBody(encode)`, so active `MetaId`s in `encode` are never mixed with or prematurely frozen by nested comptime queries!

---

### 2.4 Layer 3: `UnitElab<'pt>` & `LocalUndoLog`

`UnitElab<'pt>` is stack-allocated when a thread claims ownership of an `AnalUnit` and is **dropped immediately** upon unit completion, resetting its `BumpArena` cursor to 0.

```rust
pub struct UnitElab<'pt, 'fcu> {
    pub pt: &'pt mut PerThread<'fcu>,
    pub unit: AnalUnit,
    pub owner_decl: DeclId,

    // ── Ephemeral bump arena (reset to 0 on drop!) ───────────────────────────
    pub bump: BumpSlabLease<'fcu>,

    // ── Ephemeral inference & bidirectional call-checking state ──────────────
    pub inf: InferenceArena,                   // MetaId(u32) union-find, InferenceTerm in `bump`
    pub ptc: LocalPtcStack,                    // Lexical premises + local constructors over Fcu::declared_theory
    pub input_facts: LocalInputFacts,          // Parameter/refinement/specialization facts for this unit
    pub undo: LocalUndoLog,                    // O(1) speculative trial checkpoint/commit/rollback

    // ── Dense per-unit local variable table (replaces 9 BTreeMap<LocalId,_>) ─
    pub locals: Vec<LocalSlot>,                // Indexed by LocalIdx(u32)
    pub hir_to_local: FxHashMap<u32, LocalIdx>,// ItemLocalId -> LocalIdx (only within current HIR owner)
    pub next_temp_local: u32,                  // Unit-local temporary counter (NEVER global!)

    // ── Comptime value-reference storage (03-body-ir-and-comptime.md) ────────
    pub comptime_slots: ComptimeSlots,         // Indexed mutable value cells — NO comptime pointers!

    // ── Scoped control, effects, captures, inline & CMTT frames ──────────────
    pub control: ControlFrameStack,            // Return targets, loops, breaks, continues
    pub effects: EffectFrameStack,             // Active effect handler ops, resume result, preserve flag
    pub captures: Vec<CaptureFrame>,           // Closure capture stack
    pub inline_state: InlineBranchState,       // inline if/when/match selection, prior negations
    pub cmtt_state: CmttLocalState,            // Code/pattern values, quote holes, generator cells, local expansion sources
    pub open_state: OpenLocalState,            // Open behavior flags, loop transfers, open instance capabilities
    pub local_defs: LocalDefState,             // Block-local type/template/impl overlay (NEVER mutates Fcu::impl_index!)
    pub runtime_origins: LocalRuntimeOrigins,  // Unit-local RuntimeIds + deliveries + active env params
    pub modal: UnitModalFlags,                 // Compact bitflags/counters (unsafe_depth, numeric_defaults, etc.)

    // ── Per-unit output builders (committed once to Fcu on Ok, dropped on Err)
    pub body: BodyIrBuilder,                   // Flat SoA BodyIr + local match plans + local pattern infos
    pub safety: LocalSafetyArtifacts,          // Unit-local predicate roles, labels, decreases, contract boundary
    pub stability: Vec<StableObservation>,     // Unit-local purity/default stability obligations
    pub pending_uses: LocalPendingUses,        // Deferred type/refinement/projection checks flushed at unit end
    pub warnings: Vec<Diagnostic>,             // Unit-local warnings (flushed to DiagnosticStore[unit])
    pub dep_sink: LocalDepSink,                // Deduplicated Dependee set (flushed to DepGraph on finish)
    pub budgets: UnitBudgets,                  // Per-unit fuel (required_steps, alias_budget, probe_budget)
}
```

#### Dense `LocalSlot` (Replacing 9 Separate `BTreeMap<LocalId, _>` / `BTreeSet<LocalId>`)

In `Checker`, every local variable was scattered across 9+ separate maps/sets (`locals`, `immutable`, `local_write_versions`, `local_type_views`, `code_values`, `pattern_codes`, `any_result_code_locals`, `open_staged_locals`, `open_member_locals`, `quote_holes`, `callable_type_inputs`, `open_pending_callables`, `pending_spread_inputs`).

In `UnitElab<'pt>`, all per-local metadata lives in a single dense `Vec<LocalSlot>` indexed by `LocalIdx(u32)` (~24–32 bytes/slot, 2 slots per cache line):

```rust
#[repr(C)]
pub struct LocalSlot {
    pub ty: TypeRef,             // 8B: { core: TermId, env: RuntimeEnvId } (or InferenceTerm handle during elab)
    pub write_version: u32,      // 4B: incremented on assignment/addr-of/capture to invalidate input_facts
    pub flags: LocalFlags,       // 4B bitflags: IMMUTABLE, OPEN_STAGED, OPEN_MEMBER, ANY_RESULT_CODE, QUOTE_HOLE, CAPTURED
    pub cold_extra: u32,         // 4B index into sparse UnitElab::local_extras (u32::MAX = none)
                                 //     holding rare code_value / pattern_code / type_views / spread_packet
    pub hir_local: u32,          // 4B original ItemLocalId (u32::MAX for synthetic temporaries)
}
```

##### Why `write_version` and `cold_extra` Matter

- **Fast occurrence-typing invalidation**: Whenever a mutable `var x` is reassigned (`x = expr`) or has its address taken (`x.ref`), `UnitElab` increments `locals[idx].write_version` in place (1 instruction, L1 hit) and logs a single `UndoOp::SetLocalSlot`. Any narrowed type view or `input_facts` entry tagged with an older `write_version` becomes stale automatically without scanning maps.
- **Zero overhead for ordinary runtime locals**: Over 95% of local variables in ordinary Flurry functions never carry CMTT `code_values`, `pattern_codes`, `pending_spread_inputs`, or narrowed `local_type_views`. Keeping those fields in a sparse `UnitElab::local_extras` vector indexed by `cold_extra` keeps the hot `locals` array dense and cache-resident.

#### `LocalUndoLog`: Zero-Global-Mutation Speculative Probing

Flurry's bidirectional elaboration and candidate solving ([elaboration.md](../elaboration.md), [candidate-solving.md](../candidate-solving.md)) frequently run speculative trials (`Probe`, `RetainCode`, `Commit`) for overload selection, numeric defaulting, optional-branch probing, and trait candidate disambiguation.

Under `Fcu`, **`LocalUndoLog` is 100% private to `UnitElab<'pt>`**:

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttemptMode {
    /// Normal checked evaluation; rolls back only on `Err`.
    Commit,
    /// Pure speculative probe; ALWAYS rolls back all local mutations on exit (even on `Ok`).
    Probe,
    /// Retains emitted local BodyIr/match-plan artifacts on `Ok`, rolls back lexical/modal state.
    RetainCode,
}

#[derive(Clone, Copy, Debug)]
pub struct UndoCheckpoint {
    pub log_pos: u32,
    pub inf_mark: u32,          // InferenceArena unification trail mark
    pub ptc_mark: u32,          // LocalPtcStack premise depth
    pub body_ops_len: u32,      // BodyIrBuilder truncation cursor
    pub body_extra_len: u32,
    pub match_plans_len: u32,   // Unit-local match_plans Vec length (NO global UndoMatchPlans!)
    pub pattern_infos_len: u32, // Unit-local pattern_infos Vec length (NO global UndoBTreeMap!)
    pub warnings_len: u32,      // Unit-local warnings Vec length (NO global UndoBTreeSet!)
    pub slots_mark: u32,        // ComptimeSlots undo log mark
    pub modal_snapshot: UnitModalFlags,
    pub non_replayable_count: u32, // Guard against rolling back non-replayable comptime effects!
}

pub enum UndoOp {
    SetLocalSlot { idx: LocalIdx, prev: LocalSlot },
    TruncateLocals { prev_len: u32 },
    SetHirLocal { hir_local: u32, prev: Option<LocalIdx> },
    RestoreInputFact { key: u32, prev: Option<InputFactEntry> },
    RestoreControl { prev: ControlCheckpoint },
    RestoreEffect { prev: EffectCheckpoint },
    RestoreLocalImplOverlay { prev_len: u32 },
    RestoreRuntimeOrigin { prev_len: u32 },
    RestoreGeneratorCell { cell: u32, prev: GeneratorCellSnapshot },
}
```

**Critical Guarantees of `LocalUndoLog`**:
1. **O(1) `begin_attempt()`**: Pushing a checkpoint copies one 48-byte `UndoCheckpoint` struct — ZERO cloning of maps, sets, or `Arc::make_mut`!
2. **O(delta) `rollback()`**: Replays `UndoOp` entries in reverse down to `log_pos` and truncates the `Vec`-backed local builders (`body_ops`, `match_plans`, `pattern_infos`, `warnings`, `inf`, `ptc`, `comptime_slots`).
3. **Never touches `Fcu`**: Monotonic global publications triggered during a probe (e.g., querying `pt.ensure_decl_sig(callee)` or interning a pure `TermId` in `SemanticPool`) are pure, immutable facts that remain valid regardless of whether the probe commits or rolls back — so **global rollback is mathematically unnecessary**.
4. **Non-Replayable Comptime Guard ([candidate-solving.md](../candidate-solving.md))**: Any comptime execution with non-replayable effects (e.g., `meta.compilation.err`, host I/O, or committed builder publication) is **forbidden** while `self.undo.in_speculative_probe()` is true (returns `SpeculativeNonReplayable` blocker to candidate solver, deferring execution until the winning candidate commits).
5. **Fuel is Never Refunded**: `UnitBudgets` counters are excluded from `UndoCheckpoint`, preserving the invariant that failed probes still charge their work against the unit's budget (preventing exponential-time probe amplification).

#### Step-by-Step Speculative Rollback Trace

Consider an expression that probes two candidate branches during elaboration (for example, an optional-propagation target or trait-method candidate with a numeric literal `42` and a speculative comptime guard):

```flurry
-- Idiomatic Flurry: candidate probing with numeric defaulting and local bindings
trait Scale {
    fn scale(*self, factor: u32) -> u32;
}

struct Meter {
    n: u32,
}

impl Scale for Meter {
    fn scale(*self, factor: u32) -> u32 {
        self.n.* * factor
    }
}

fn compute(m: ?Meter) -> ?u32 {
    if m is val? do {
        -- Elaborator probes candidate resolution for `val.scale(42)`:
        -- 1. Unifies literal `42` against candidate parameter types
        -- 2. Emits tentative BodyIr ops & inference bindings
        -- 3. Rolls back failed candidates via LocalUndoLog without touching Fcu
        val.scale(42)
    } else {
        null
    }
}
```

Trace of `UnitElab` during candidate probing inside `FnBody(compute)`:

| Step | Action on `UnitElab` | Effect on `Fcu` | Rollback Cost if Candidate Fails |
|---:|---|---|---|
| 1 | `begin_attempt(AttemptMode::Probe)`: pushes 48B `UndoCheckpoint` (`inf_mark = 12`, `body_ops_len = 9`, `warnings_len = 0`, `log_pos = 4`, `modal_snapshot = ...`) | None | — |
| 2 | Calls `pt.ensure_impl_bucket(Scale, Head(Meter))` | Single-flight publishes immutable `ImplBucket` (monotonic fact!) | **Zero rollback needed** — bucket remains valid in `Fcu` |
| 3 | Unifies literal `42`'s `MetaId` in `UnitElab::inf`; writes tentative `BodyIr` call op (`body_ops_len = 13`); pushes tentative warning (`warnings_len = 1`) | None | — |
| 4 | Suppose candidate #1 fails a trait requirement: `rollback(cp)` executes | None | `inf.truncate(12)`, `body.ops.truncate(9)`, `warnings.truncate(0)`, replay `UndoOp` back to `log_pos = 4`, restore `modal_snapshot`. **`UnitBudgets` NOT restored!** |
| 5 | Suppose candidate #2 encounters `meta.compilation.err(...)` while `in_speculative_probe()` is true | Blocked before emission! | Returns `SpeculativeNonReplayable`; solver resolves winner first, then commits |
| 6 | Winning candidate runs under `AttemptMode::Commit`: commits `inf`, `body_ops`, `match_plans`, and drops checkpoint | On `FnBody(compute)` exit, finalized `BodyIr` is published once to `Fcu::body_ir_store` | — |

Notice what happens to `DepGraph` edges recorded during a failed probe: querying `pt.ensure_impl_bucket(Scale, Head(Meter))` in Step 2 records `Dependee::ImplSet { Scale, Meter }` in `UnitElab::dep_sink`, and **that edge MUST be kept even when Candidate #1 fails**! Why? Because if a future edit *adds* an impl to that bucket that makes Candidate #1 succeed (changing overload resolution or creating an ambiguity error), `FnBody(compute)` MUST be re-analyzed. Keeping monotonic `DepGraph` edges across rolled-back probes is therefore essential for incremental soundness.

#### 2.4.1 `UnitElab` Lifecycle & End-of-Unit Publication Protocol

Every `AnalUnit` execution follows a deterministic 8-step lifecycle on the owning worker thread's stack, ensuring zero partial publications and zero leaked heap allocations:

| Phase | Operations Performed | Failure / Unwind Behavior |
|---:|---|---|
| **1. Lease** | Pop reusable `BumpArena` from `pt.scratch.bump_pool` (or allocate fresh 64 KiB initial chunk); save `(prev_unit, prev_sink)` on stack and bind `pt.active_unit = unit`, `pt.dep_sink = &mut self.dep_sink` | RAII `BumpSlabLease` resets arena cursor to 0 and returns it to `bump_pool` |
| **2. Seed** | Populate `UnitElab::locals` from signature parameters (for `FnBody` / `OpenInstance`), mount lexical `impl use` entries, layer `LocalPtcStack` over immutable `Fcu::declared_theory` | Zero global state touched |
| **3. Elaborate** | Run bidirectional checking, speculative `LocalUndoLog` candidate probes, `ComptimeVm` calls, and `BodyIrBuilder` emission; cross-unit reads go exclusively through `pt.ensure_*()` | Any `Err` aborts unit; `LocalUndoLog` rolls back speculative probes cleanly |
| **4. Discharge** | Discharge all unit-local deferred obligations BEFORE publication: `pending_uses.delivered_types`, `pending_uses.pending_refinements`, `pending_uses.type_uses`, `pending_uses.contract_projections`, `pending_uses.const_addresses`, and `stability` observations | Obligation failure emits root diagnostic in `UnitElab::warnings` / `DiagnosticStore[unit]` and prevents publishing invalid `Done` data |
| **5. Freeze** | Freeze every `InferenceTerm` in `UnitElab::inf` to immutable `TermId` via `SemanticPool::intern(pt.tid, ...)`; reject any unresolved `MetaId` with a type-inference diagnostic | Unfrozen `MetaId` can never cross into `Fcu` |
| **6. Publish** | Write immutable output once (`OnceSlot::publish` in `DenseDeclTable` or `BodyIrStore::insert`), store unit warnings in `DiagnosticStore[unit]`, and batch-flush `dep_sink` into `Fcu::deps` | If unit failed, write `DiagnosticStore[unit]` + flush `dep_sink` (so fixing the upstream error invalidates this failed unit!) |
| **7. Release** | Swap `UnitSlot::state` to `Done(epoch, handle)` (or `Failed` / `TransitiveFail`) with `Ordering::AcqRel` and wake any parked `WaitNode`s; disarm `InFlightGuard` | Panic unwind transitions `UnitSlot` to `Poisoned` and wakes all parked waiters |
| **8. Recycle** | Drop `UnitElab<'pt>`: `BumpArena::reset()` resets cursor to 0 (trimming backing chunks above the 4 MiB high-water mark), restores `(pt.active_unit, pt.dep_sink)`, pops `scratch.active_stack` | Guaranteed even on early return or panic |

Notice Step 6's incremental detail on failure: **even a `Failed` or `TransitiveFail` unit MUST flush its `dep_sink` to `DepGraph`!** If `FnBody(foo)` failed because `DeclSig(bar)` had an unresolved type or missing field, flushing `FnBody(foo)`'s observed `Dependee`s ensures that when the user fixes `bar`, Push-Pull invalidation automatically re-runs `FnBody(foo)` and clears the error.

---

## 3. Complete 264-Field Disposition Table of `struct Checker`

Every single one of the **264 fields** of `struct Checker<'a, 'h>` (`compiler/elaboration/src/program.rs:5495–5794`) is audited and assigned to exactly one of the four buckets:

| Bucket | Count | Role |
|---|---:|---|
| **`Fcu`** | **97** | Shared concurrent or frozen-after-header tables in `Fcu` (zero per-thread cloning) |
| **`PerThread`** | **5** | Tiny thread-local execution handle (`PerThread<'fcu>` / `ThreadScratch`) |
| **`UnitElab`** | **126** | Stack-allocated per-`AnalUnit` elaborator (bump-backed, reset on unit exit) |
| **`DELETED`** | **36** | Obsolete fork/remap/merge/epoch/worker-delta/single-thread-active-set/Phase-A-hydration plumbing |
| **TOTAL** | **264** | **100% of `struct Checker` accounted for (0 omitted)** |

### Classification Rules Applied During Audit

Every field in legacy `struct Checker` was classified against four strict architectural criteria:

1. **Cross-unit semantic visibility → `Fcu` (Bucket A)**: If a fact produced while elaborating declaration D₁ must be read by a different `AnalUnit` D₂ (potentially on another worker thread), it belongs in `Fcu`—packed into a dense `DeclId`-indexed `ChunkedOnceSlab`, an immutable `FileHir` / `PackageEntry` field, or a sharded content-addressed concurrent table. Never in a `BTreeMap<OwnerId, _>` or `CowArc`.
2. **Cross-unit thread-execution context → `PerThread<'fcu>` (Bucket B)**: If a field tracks the execution state of the *worker thread itself* across nested `pt.ensure_*()` calls (active unit identity, comptime re-entrancy frames, cumulative work telemetry, active implicit call-site cursor), it belongs in `PerThread<'fcu>` / `ThreadScratch`.
3. **Intra-unit lexical, modal, inference, or speculative state → `UnitElab<'pt>` (Bucket C)**: If a field exists only while elaborating a single `AnalUnit`—or if speculative probing (`AttemptMode::Probe` / `RetainCode`) must roll it back—it MUST live inside `UnitElab<'pt>`. Zero fields in Bucket C are visible to other threads until the unit publishes its finalized immutable output (`BodyIr`, `DeclSigData`, etc.).
4. **Legacy concurrency/serialization workarounds → `DELETED` (Bucket D)**: Single-thread recursion guard sets (`active_*`), whole-world phase barrier booleans (`*_ready`), miniature `nir::Package` staging caches (`prepare_required_root`), global sequential ID counters (`next_runtime_id`, `definition_identities`), and worker-bundle replay stashes (`shared_open_cache`, `open_instance_stash`) have no counterpart in `Fcu` because the underlying mechanism replaces them structurally.

> [!NOTE]
> Every field name below matches `compiler/elaboration/src/program.rs:5495–5794` verbatim.

### 3.1 Bucket A: Moved to `Fcu` (97 Fields)

| # | Line | Original Field | Original Type | New `Fcu` Location & Representation | Notes |
|---:|---:|---|---|---|---|
| 1 | L5497 | `declared_theory` | `crate::ptc::Context` | `Fcu::declared_theory: DeclaredPtcRoot` | Frozen base constructor/NF theory; read-only shared root for `UnitElab::ptc` |
| 2 | L5501 | `target` | `Option<nir::target::TargetData>` | `Fcu::target: Option<TargetData>` | Immutable compilation target |
| 3 | L5502 | `protocols` | `Protocols` | `Fcu::protocols: Protocols` | Immutable language-item `DeclId`s, host/comptime intrinsics, builtin-impl pkg set |
| 4 | L5509 | `package_identities` | `BTreeMap<u32, u64>` | `Fcu::packages[PackageId].semantic_id: u64` | Dense `Vec<PackageEntry>` indexed by `PackageId(u16)` |
| 5 | L5510 | `package` | `&'a hir::Package<'h>` | `Fcu::hir: HirStore` | Package/file-scoped `Arc<FileHir>` / `.flimg` mmap — **NO whole-world HIR merge** |
| 6 | L5511 | `effect_parents` | `CowArc<BTreeMap<OwnerId, OwnerId>>` | `Fcu::decls.meta[decl].parent` | Dense `DeclMeta` field (24B SoA), zero `BTreeMap` |
| 7 | L5512 | `signatures` | `CowArc<BTreeMap<OwnerId, Term>>` | `Fcu::decls.sigs[decl].sig: TermId` | Populated by `AnalUnit::DeclSig(decl)` into `ChunkedOnceSlab` |
| 8 | L5513 | `open_functions` | `CowArc<BTreeMap<OwnerId, open_functions::Definition>>` | `Fcu::decls.open_defs[decl]` | Populated by `AnalUnit::OpenDef(decl)` |
| 9 | L5514 | `open_trait_forwarders` | `BTreeSet<OwnerId>` | `Fcu::decls.meta[decl].flags` (`IS_OPEN_TRAIT_FORWARDER`) | 1-bit flag in dense `DeclMeta` |
| 10 | L5517 | `closed_const_regions` | `BTreeMap<OwnerId, open_functions::CheckedRegions>` | `Fcu::decls.open_defs[decl].regions` | Stored inside `OpenDefData` (single slab lookup) |
| 11 | L5521 | `generated_functions` | `generated_functions::GeneratedFunctions` | `Fcu::open_instances: OpenInstanceTable` | Content-addressed Hole-normalized `OpenInstanceId(u32)`; eliminates `next` counter & remapping |
| 12 | L5522 | `comptime_fn_local_owners` | `CowArc<BTreeSet<OwnerId>>` | `Fcu::decls.meta[decl].flags` (`COMPTIME_FN_LOCAL`) | 1-bit flag in dense `DeclMeta` |
| 13 | L5531 | `ordinary_behavior_functions` | `Vec<n::Function>` | `Fcu::decls.open_defs[decl].ordinary_behavior_body: Option<BodyIrRef>` | Attached directly to owning open `DeclId` (no global `Vec`) |
| 14 | L5535 | `default_behavior_functions` | `BTreeSet<OwnerId>` | `Fcu::decls.open_defs[decl].has_default_behavior: bool` | Flag on `OpenDefData` |
| 15 | L5543 | `refinements` | `nir::refinements::Refinements` | `Fcu::refinements: RefinementPool` | 64-way sharded lock-free-read interner of refinement predicates |
| 16 | L5548 | `interface_signatures` | `CowArc<BTreeMap<OwnerId, Term>>` | `Fcu::decls.sigs[decl].interface_sig: TermId` | Populated by `AnalUnit::DeclSig` / `TraitHeader` |
| 17 | L5549 | `self_types` | `CowArc<BTreeMap<OwnerId, Term>>` | `Fcu::decls.sigs[decl].self_ty: TermId` | Dense `DeclSigData` field |
| 18 | L5550 | `self_containers` | `CowArc<BTreeMap<OwnerId, OwnerId>>` | `Fcu::decls.meta[decl].parent` | Dense `DeclMeta::parent` |
| 19 | L5551 | `trait_memberships` | `CowArc<HashMap<OwnerId, Vec<OwnerId>>>` | `Fcu::decls.traits[trait_decl].members: SliceId` | Dense slice on `TraitHeaderData` |
| 20 | L5553 | `member_phases` | `CowArc<BTreeMap<OwnerId, n::TraitPhase>>` | `Fcu::decls.meta[decl].flags` (2-bit `TraitPhase`) | 2-bit field in dense `DeclMeta` |
| 21 | L5554 | `packed_structs` | `BTreeMap<OwnerId, n::PackedMode>` | `Fcu::decls.nominals[decl].packed_mode` | Inline field on `NominalHeaderData` |
| 22 | L5555 | `packed_struct_sources` | `BTreeMap<OwnerId, n::SourceRange>` | `Fcu::decls.cold_diag[decl].packed_attr_span` | Cold diagnostic side table |
| 23 | L5557 | `validated_bit_packed_instances` | `HashSet<(DeclarationId, Vec<Term>)>` | `Fcu::comptime_memo.validated_bit_packed` | Sharded concurrent set keyed by `(DeclId, SliceId)` (`TermId` slice) |
| 24 | L5561 | `warnings` | `Vec<Warning>` | `Fcu::diags: DiagnosticStore` | Per-`AnalUnit` warning vectors, deterministically sorted at report time |
| 25 | L5562 | `volatile_storage` | `n::VolatileStorage` | `Fcu::decls.nominals[decl].volatile_mask` / `statics[decl].volatile` | Dense per-declaration flag/bitmask |
| 26 | L5563 | `layout_alignments` | `n::LayoutAlignments` | `Fcu::decls.nominals[decl].explicit_align` | Inline field on `NominalHeaderData` |
| 27 | L5573 | `pattern_stable_cases` | `BTreeSet<OwnerId>` | `Fcu::decls.meta[decl].flags` (`PATTERN_STABLE_CASE`) | 1-bit flag in `DeclMeta` |
| 28 | L5574 | `intrinsic_enums` | `BTreeSet<OwnerId>` | `Fcu::decls.meta[decl].flags` (`INTRINSIC_ENUM`) | 1-bit flag in `DeclMeta` |
| 29 | L5575 | `direct_passing_effects` | `BTreeMap<OwnerId, bool>` | `Fcu::decls.meta[decl].flags` (`DIRECT_PASSING_EFFECT`) | 1-bit flag in `DeclMeta` |
| 30 | L5576 | `inherited_pure_methods` | `BTreeSet<OwnerId>` | `Fcu::decls.sigs[decl].attrs` (`INHERITED_PURE`) | 1-bit flag in `DeclSigData` |
| 31 | L5577 | `quote_fn_template_flags` | `BTreeMap<OwnerId, QuoteFnTemplateFlags>` | `Fcu::decls.generators[decl].quote_flags` | Stored in `GeneratorData` |
| 32 | L5578 | `checked_quote_fn_arms` | `BTreeMap<OwnerId, CheckedQuoteFnArm>` | `Fcu::decls.generators[arm_decl].quote_arm` | Populated by `AnalUnit::CodeGenerator(arm_decl)` |
| 33 | L5579 | `quote_fn_arms_by_template` | `BTreeMap<OwnerId, Vec<OwnerId>>` | `Fcu::decls.generators[tmpl_decl].arms: SliceId` | Pre-indexed from `HirStore` per template `DeclId` |
| 34 | L5580 | `checked_pattern_functions` | `BTreeMap<OwnerId, n::Function>` | `Fcu::decls.bodies[decl]` (via `BodyIrRef`) | Populated by `AnalUnit::FnBody(decl)` |
| 35 | L5582 | `pattern_fn_arm_targets` | `BTreeMap<OwnerId, OwnerId>` | `Fcu::decls.meta[arm_decl].parent` | Dense `DeclMeta::parent` |
| 36 | L5583 | `internal_return_empty_replacements` | `BTreeMap<(u32, u32), DeclarationId>` | `Fcu::decls.bodies[decl]` / `BodyIr::return_empty_replacements` | Scoped per-`BodyIr` (no package-wide map!) |
| 37 | L5584 | `definition_attributes` | `n::DefinitionAttributes` | `Fcu::decls.sigs[decl].attrs` | Dense bitflags + optional cold attr slice on `DeclSigData` |
| 38 | L5585 | `member_attributes` | `CowArc<n::MemberAttributes>` | `Fcu::decls.sigs[member_decl].attrs` | Unified with `DeclSigData::attrs` |
| 39 | L5586 | `attribute_demands` | `attributes::Demands` | `Fcu::decls.sigs[decl].attr_demands` | Populated by `AnalUnit::DeclSig` / `PackageAttributes` |
| 40 | L5592 | `checked_traits` | `Arc<interfaces::CheckedTraits>` | `Fcu::decls.traits: ChunkedOnceSlab<TraitHeaderData>` | Dense per-trait slab populated by `AnalUnit::TraitHeader` |
| 41 | L5593 | `checked_implementations` | `TrackedImplementations` | `Fcu::decls.impls: ChunkedOnceSlab<ImplHeaderData>` | Dense per-impl slab populated by `AnalUnit::ImplHeader`; eliminates `TrackedImplementations` & `SharedVec` snapshots |
| 42 | L5601 | `observed_associated_types` | `n::ObservedAssociatedTypes` | `Fcu::comptime_memo.observed_assoc_types` | Sharded concurrent map `(TermId, DeclId, SliceId) -> TermId` with conflict check |
| 43 | L5603 | `associated_initializers` | `CowArc<BTreeMap<(DeclarationId, DeclarationId), AssociatedRecipe>>` | `Fcu::decls.assoc_recipes[assoc_decl]` | Indexed directly by assoc member `DeclId` (eliminates pair `BTreeMap`) |
| 44 | L5604 | `implementation_relationships` | `CowArc<BTreeMap<DeclarationId, DeclarationId>>` | `Fcu::decls.impls[impl_decl].trait_id` | Direct field on `ImplHeaderData` |
| 45 | L5605 | `complementary_associated` | `Vec<((DeclarationId, DeclarationId), AssociatedRecipe)>` | `Fcu::decls.impls[impl_decl].complementary_assocs` | Attached to owning `ImplHeaderData` (not a global `Vec`) |
| 46 | L5610 | `associated_definition_equations` | `CowArc<BTreeMap<DeclarationId, Vec<(Term, Term)>>>` | `Fcu::decls.impls[impl_decl].assoc_equations: SliceId` | Interned `(TermId, TermId)` slice on `ImplHeaderData` |
| 47 | L5611 | `associated_signature_values` | `CowArc<BTreeMap<OwnerId, n::Expr>>` | `Fcu::decls.assoc_recipes[decl].sig_val: TermId` | Interned constant `TermId` on `AssociatedRecipeData` |
| 48 | L5612 | `implementation_index` | `crate::implementation::Index` | `Fcu::impl_index: FrozenImplIndex` | Head-indexed SwissTable `(TraitId, Head) -> [DeclId]` + `BlanketList` |
| 49 | L5613 | `named_implementations` | `CowArc<BTreeMap<DeclarationId, NamedImplInfo>>` | `Fcu::decls.impls[impl_decl].named_info` + `ModuleTree::export_slot` | Explicit `ExportSlot(Mod, Name)`, excluded from `FrozenImplIndex` |
| 50 | L5615 | `tracked_build_keys` | `BTreeSet<String>` | `Fcu::build_config: BuildConfigTracker` | Concurrent per-package key set + `Dependee::BuildConfigKey` edges |
| 51 | L5616 | `trait_parameter_types` | `CowArc<BTreeMap<OwnerId, Vec<Term>>>` | `Fcu::decls.traits[decl].param_types: SliceId` | Interned `Slice<TermId>` on `TraitHeaderData` |
| 52 | L5617 | `parameter_domain_owners` | `CowArc<HashMap<DeclarationId, OwnerId>>` | `Fcu::decls.meta[param_decl].parent` | Dense `DeclMeta::parent` |
| 53 | L5619 | `inherent_index` | `crate::implementation::InherentIndex` | `Fcu::inherent_index: FrozenInherentIndex` | Head-indexed SwissTable `(TypeHead, SymId) -> [DeclId]` |
| 54 | L5620 | `type_parameters` | `TypeParametersMap` | `Fcu::decls.sigs[decl].type_params: SliceId` | Interned `Slice<DeclId>` on `DeclSigData` |
| 55 | L5621 | `normal_parameters` | `CowArc<BTreeMap<OwnerId, Vec<(DeclarationId, LocalId, Term)>>>` | `Fcu::decls.sigs[decl].normal_params: SliceId` | Interned slice on `DeclSigData` |
| 56 | L5625 | `lexical_input_domains` | `CowArc<BTreeMap<DeclarationId, Term>>` | `Fcu::decls.sigs[param_decl].sig: TermId` | Direct `DeclSigData` entry for parameter `DeclId` |
| 57 | L5626 | `lexical_input_plans` | `CowArc<BTreeMap<OwnerId, LexicalInputPlan>>` | `Fcu::decls.sigs[decl].lexical_plan` | Populated by `AnalUnit::DeclSig` |
| 58 | L5627 | `lexical_source_protocols` | `lexical_inputs::SourceProtocolIndex<'a, 'h>` | `Fcu::hir.protocol_index` | Immutable per-file HIR protocol index inside `HirStore` |
| 59 | L5638 | `signature_domains` | `CowArc<BTreeMap<OwnerId, Vec<(Sort, Option<Term>)>>>` | `Fcu::decls.sigs[decl].param_domains: SliceId` | Populated by `AnalUnit::DeclSig` |
| 60 | L5641 | `requirements` | `CowArc<BTreeMap<OwnerId, Vec<n::TypePredicate>>>` | `Fcu::decls.sigs[decl].requirements: SliceId` | Interned predicates on `DeclSigData` |
| 61 | L5642 | `result_guarantees` | `CowArc<BTreeMap<OwnerId, (DeclarationId, Vec<n::TypePredicate>)>>` | `Fcu::decls.sigs[decl].result_guarantees` | Inline on `DeclSigData` |
| 62 | L5643 | `program_requirements` | `CowArc<BTreeMap<OwnerId, Vec<&'h Expr<'h>>>>` | `Fcu::hir.item_contracts(decl).requires` | Read directly from immutable `FileHir` (zero copying into `Fcu` map!) |
| 63 | L5644 | `program_postconditions` | `CowArc<BTreeMap<OwnerId, Vec<&'h Expr<'h>>>>` | `Fcu::hir.item_contracts(decl).ensures` | Read directly from immutable `FileHir` |
| 64 | L5645 | `program_decreases` | `CowArc<BTreeMap<OwnerId, Vec<&'h Expr<'h>>>>` | `Fcu::hir.item_contracts(decl).decreases` | Read directly from immutable `FileHir` |
| 65 | L5646 | `program_outcomes` | `CowArc<BTreeMap<OwnerId, (hir::OutcomeExpr<'h>, Span)>>` | `Fcu::hir.item_contracts(decl).outcomes` | Read directly from immutable `FileHir` |
| 66 | L5647 | `contract_boundaries` | `BTreeMap<DeclarationId, n::ContractBoundary>` | `Fcu::decls.contracts[decl].boundary` | Cold slab populated by `AnalUnit::DeclSig` / `FnBody` |
| 67 | L5648 | `safety_contracts` | `n::SafetyContracts` | `Fcu::decls.contracts[decl].safety` + `BodyIr::safety_sites` | Levels/decreases on `ContractData`; per-site predicate roles/labels inside `BodyIr` |
| 68 | L5651 | `spec_functions` | `BTreeMap<OwnerId, n::Function>` | `Fcu::decls.bodies[decl]` (`BodyIrRef`) | Spec functions are normal `AnalUnit::FnBody(decl)` with `IS_SPEC` flag |
| 69 | L5653 | `checked_runtime_functions` | `CowArc<BTreeMap<OwnerId, Arc<n::Function>>>` | `Fcu::decls.bodies[decl]` (`AtomicBodyRef`) | Populated by `AnalUnit::FnBody(decl)`; dropped post-`FnVerify` in `luna check` |
| 70 | L5657 | `capabilities` | `CowArc<BTreeMap<OwnerId, Vec<n::TraitRequirement>>>` | `Fcu::decls.sigs[decl].capabilities: SliceId` | Interned slice on `DeclSigData` |
| 71 | L5667 | `defaults` | `CowArc<BTreeMap<OwnerId, Vec<Option<n::Expr>>>>` | `Fcu::decls.sigs[decl].defaults` | Default param `BodyIrRef` / const `TermId` slice on `DeclSigData` |
| 72 | L5671 | `template_code_values` | `CowArc<BTreeMap<(u32, u32), Arc<cmtt::ExpressionCode>>>` | `Fcu::comptime_memo.template_codes` | Sharded concurrent table keyed by `(DeclId, ItemLocalId)` |
| 73 | L5674 | `pattern_generators` | `CowArc<BTreeMap<OwnerId, PatternGenerator>>` | `Fcu::decls.generators[decl]` | Populated by `AnalUnit::PatternGenerator(decl)` |
| 74 | L5675 | `code_generators` | `CowArc<BTreeMap<OwnerId, cmtt::Generator>>` | `Fcu::decls.generators[decl]` | Populated by `AnalUnit::CodeGenerator(decl)` |
| 75 | L5677 | `data_consumers` | `CowArc<BTreeMap<OwnerId, cmtt::Generator<Term>>>` | `Fcu::decls.generators[decl]` | Populated by `AnalUnit::DataConsumer(decl)` |
| 76 | L5683 | `code_packet_nominals` | `BTreeSet<DeclarationId>` | `Fcu::decls.meta[decl].flags` (`CODE_PACKET_NOMINAL`) | 1-bit flag in `DeclMeta` |
| 77 | L5684 | `computed_scalar_packets` | `BTreeSet<DeclarationId>` | `Fcu::decls.meta[decl].flags` (`COMPUTED_SCALAR_PACKET`) | 1-bit flag in `DeclMeta` |
| 78 | L5709 | `completed_aliases` | `HashMap<aliases::Application, Arc<CompletedType>>` | `Fcu::comptime_memo.alias_apps` | 64-way sharded concurrent map `(DeclId, SliceId) -> TermId` |
| 79 | L5712 | `abstract_alias_types` | `BTreeSet<DeclarationId>` | `Fcu::decls.aliases[decl].is_abstract` | Inline bool on `AliasDefData` |
| 80 | L5713 | `alias_scopes` | `CowArc<BTreeMap<OwnerId, Option<OwnerId>>>` | `Fcu::decls.aliases[decl].scope` | Inline `Option<DeclId>` on `AliasDefData` |
| 81 | L5725 | `constants` | `CowArc<BTreeMap<OwnerId, n::Expr>>` | `Fcu::decls.consts[decl]: ConstValData` | Interned `{ ty: TermId, val: TermId }` populated by `AnalUnit::ConstVal` |
| 82 | L5752 | `structs` | `TrackedMap<DeclarationId, n::Struct>` | `Fcu::decls.nominals[decl]` (`NominalHeaderData::Struct`) | Dense slab populated by `AnalUnit::NominalHeader`; eliminates `TrackedMap` |
| 83 | L5753 | `statics` | `TrackedMap<OwnerId, n::Static>` | `Fcu::decls.statics[decl]` | Dense slab populated by `AnalUnit::StaticDecl` |
| 84 | L5755 | `newtypes` | `TrackedMap<DeclarationId, Newtype>` | `Fcu::decls.nominals[decl]` (`NominalHeaderData::Newtype`) | Dense slab populated by `AnalUnit::NominalHeader` |
| 85 | L5756 | `alias_contracts` | `TrackedMap<DeclarationId, type_aliases::Contract>` | `Fcu::decls.aliases[decl].contract` | Dense slab populated by `AnalUnit::AliasDef` |
| 86 | L5757 | `enums` | `TrackedMap<DeclarationId, n::Enum>` | `Fcu::decls.nominals[decl]` (`NominalHeaderData::Enum`) | Dense slab populated by `AnalUnit::NominalHeader` |
| 87 | L5763 | `runtime_domains` | `BTreeMap<nir::RuntimeId, Term>` | `Fcu::runtime_origins` (global) + `UnitElab::runtime_origins` (local) | Split: global origins interned in `Fcu`; local origins stay strictly inside `UnitElab` |
| 88 | L5764 | `global_runtime_origin_ids` | `HashMap<GlobalRuntimeOrigin, RuntimeId>` | `Fcu::runtime_origins.by_origin` | Sharded content-addressed interner (deterministic `RuntimeId`, zero race) |
| 89 | L5765 | `global_runtime_deliveries` | `BTreeMap<nir::RuntimeId, n::Expr>` | `Fcu::runtime_origins.deliveries` | Dense slab indexed by global `RuntimeId` |
| 90 | L5773 | `package_metadata` | `CowArc<BTreeMap<u64, n::PackageMetadata>>` | `Fcu::packages[PackageId].metadata` | Dense `Vec<PackageEntry>` |
| 91 | L5774 | `declaration_paths` | `Arc<OnceLock<Arc<BTreeMap<DeclarationId, CanonicalDeclarationPath>>>>` | `Fcu::decls.cold_diag[decl].canonical_path` | Computed lazily per-decl from `ModuleTree` + `DeclMeta::name` (no whole-world `BTreeMap`!) |
| 92 | L5777 | `short_name_counts` | `Arc<OnceLock<BTreeMap<String, usize>>>` | `Fcu::decls.cold_short_names` | Lazy cold diagnostic disambiguator (built only if diagnostic prints) |
| 93 | L5778 | `clause_param_names` | `Arc<OnceLock<BTreeMap<DeclarationId, (String, Span)>>>` | `Fcu::decls.meta[param_decl].name` + `cold_diag[param_decl].span` | Already stored densely per `DeclId` |
| 94 | L5780 | `alias_type_views` | `CowArc<BTreeMap<OwnerId, Vec<Term>>>` | `Fcu::decls.aliases[decl].type_views: SliceId` | Interned slice on `AliasDefData` |
| 95 | L5781 | `reflection_spans` | `n::ReflectionSpans` | `Fcu::decls.cold_diag[decl].reflection_span` | Cold diagnostic/reflection side table |
| 96 | L5782 | `verified_upstream_packages` | `CowArc<BTreeSet<u64>>` | `Fcu::packages[PackageId].is_verified_upstream: bool` | Immutable flag on `PackageEntry` (`.flimg` loaded packages = `true`) |
| 97 | L5788 | `pre_world_pure_memo` | `required::PreWorldPureMemo` | `Fcu::comptime_memo.pure_calls` | Unified sharded `ComptimeMemoTable` keyed by `(DeclId, SliceId) -> TermId` (replaces L1+L2 split!) |

*(Exact count in Bucket A `Fcu` = **97 fields**.)*

#### Architectural Consolidation Inside Bucket A

Notice how Bucket A does not merely wrap 97 old maps in `RwLock`s—it collapses 97 disparate collections into five dense, cache-friendly paradigms:
- **12+ separate `BTreeSet<OwnerId>` / `BTreeMap<OwnerId, OwnerId>`** (`#6`, `#9`, `#12`, `#18`, `#20`, `#27`–`#29`, `#35`, `#52`, `#76`, `#77`) collapse into a single 24-byte `DeclMeta` record (`parent` + `flags` bitfield), eliminating twelve separate B-tree traversals per declaration.
- **15 separate `CowArc<BTreeMap<OwnerId, _>>` signature maps** (`#7`, `#16`, `#17`, `#30`, `#37`–`#39`, `#54`–`#57`, `#59`–`#61`, `#70`, `#71`) collapse into `DenseDeclTable::sigs[decl]`, populated atomically once by `AnalUnit::DeclSig(decl)`.
- **4 HIR contract maps** (`#62`–`#65`: `program_requirements`, `program_postconditions`, `program_decreases`, `program_outcomes`) stop duplicating HIR pointers into `Fcu` altogether—they read directly from immutable `FileHir` via `fcu.hir.item_contracts(decl)`.
- **5 `TrackedMap` / `TrackedImplementations` delta-tracked maps** (`#41`, `#82`–`#86`) become lock-free `ChunkedOnceSlab`s populated by single-flight header units (`ImplHeader`, `NominalHeader`, `StaticDecl`, `AliasDef`), removing every `fork_shared` and `merge_delta` cost.
- **Cold diagnostic maps** (`#22`, `#91`–`#93`, `#95`) move into `Fcu::decls.cold_diag`, so normal error-free compilation never computes canonical string paths or allocates `short_name_counts`.

---

### 3.2 Bucket B: Moved to `PerThread<'fcu>` (5 Fields)

| # | Line | Original Field | Original Type | New `PerThread<'fcu>` Location | Notes |
|---:|---:|---|---|---|---|
| 98 | L5728 | `active_required` | `BTreeSet<(n::LocalId, required::RootKind)>` | `PerThread::scratch.active_comptime_frames` | Per-thread comptime re-entrancy stack (`SmallVec`) |
| 99 | L5736 | `required_steps` | `u64` | `PerThread::stats.comptime_steps` (+ per-unit budget) | Cumulative per-thread work accounting, never refunded on probe rollback |
| 100 | L5784 | `incremental_jobs` | `Option<usize>` | `Fcu::scheduler.num_threads()` / `PerThread::tid` | Threadpool configuration; single code path for `1..=N` |
| 101 | L5565 | `active_body_declaration` | `Option<DeclarationId>` | `PerThread::active_unit` | Packed 64-bit `AnalUnit` identifying the active unit on this thread |
| 102 | L5566 | `active_implicit_call_site` | `Option<ImplicitCallSite>` | `PerThread::scratch.implicit_call_site` | Transient source-location cursor for `ImplicitPassing` during active call |

*(Exact count in Bucket B `PerThread<'fcu>` = **5 fields**.)*

Keeping Bucket B to exactly 5 fields is intentional: `PerThread<'fcu>` must stay within a single 64-byte cache line (§2.3), and any state specific to a single declaration's elaboration belongs in `UnitElab<'pt>` (Bucket C) so nested `pt.ensure_*()` calls and cooperative work-stealing (§4.4) automatically isolate each unit's state on the Rust call stack without manual save/restore boilerplate.

---

### 3.3 Bucket C: Moved to `UnitElab<'pt>` (126 Fields)

Every field below is stack-allocated inside `UnitElab<'pt>`, backed by the unit's `BumpArena`, rolled back strictly via `LocalUndoLog`, and freed immediately when the `AnalUnit` completes:

| # | Line | Original Field | Original Type | New `UnitElab<'pt>` Location | Notes |
|---:|---:|---|---|---|---|
| 103 | L5500 | `delivered_types` | `BTreeMap<LocalId, (Arc<Term>, Span)>` | `UnitElab::pending_uses.delivered_types` | Admitted at end of unit (no post-package global admission pass!) |
| 104 | L5505 | `comptime_callee_result` | `Option<hir::HirId>` | `UnitElab::modal.comptime_callee_result` | Transient call-expression cursor |
| 105 | L5506 | `operand_scope` | `Option<scoped_operands::Scope>` | `UnitElab::control.operand_scope` | Scoped operand lifetime frame |
| 106 | L5508 | `structural_result_context` | `Option<(HirId, InputContext)>` | `UnitElab::modal.structural_result_context` | Partial result context for exact call expr |
| 107 | L5516 | `observing_call_results` | `BTreeSet<OwnerId>` | `UnitElab::open_state.observing_call_results` | Intra-unit call-result observation re-entrancy set (`SmallVec`) |
| 108 | L5518 | `open_instantiation_depth` | `usize` | `UnitElab::open_state.instantiation_depth: u16` | Recursion depth guard for nested open instantiations |
| 109 | L5519 | `open_instance` | `Option<Arc<InstanceKey>>` | `UnitElab::open_state.current_instance: Option<OpenInstanceId>` | 4B handle when elaborating `AnalUnit::OpenInstance` |
| 110 | L5520 | `open_instance_capabilities` | `Option<Vec<TraitRequirement>>` | `UnitElab::open_state.capabilities` | Bump-allocated slice of active instance capabilities |
| 111 | L5523 | `local_type_bindings` | `BTreeMap<OwnerId, LocalId>` | `UnitElab::local_defs.type_bindings` | Block-local type decl -> `LocalIdx` |
| 112 | L5524 | `local_def_template_bindings` | `BTreeMap<LocalId, OwnerId>` | `UnitElab::local_defs.template_bindings` | Block-local template `LocalIdx` -> `DeclId` |
| 113 | L5525 | `local_def_clause_captures` | `BTreeMap<LocalId, DeclarationId>` | `UnitElab::local_defs.clause_captures` | Block-local clause capture `LocalIdx` -> `DeclId` |
| 114 | L5526 | `local_def_clause_capture_locals` | `BTreeMap<DeclarationId, LocalId>` | `UnitElab::local_defs.clause_capture_locals` | Reverse map within current unit |
| 115 | L5527 | `local_def_capture_types` | `BTreeMap<LocalId, Term>` | `UnitElab::local_defs.capture_types` | Capture `LocalIdx` -> `TermId` |
| 116 | L5528 | `local_def_instantiations` | `Vec<LocalDefInstantiation>` | `UnitElab::local_defs.instantiations` | Committed to `BodyIr` / `Fcu::decls` on unit finish |
| 117 | L5529 | `published_local_implementations` | `Vec<n::Implementation>` | `UnitElab::local_defs.local_impl_overlay` | Scoped local impls; never mutates `Fcu::impl_index` |
| 118 | L5530 | `published_local_method_templates` | `BTreeMap<DeclarationId, OwnerId>` | `UnitElab::local_defs.method_templates` | Scoped to unit's local impl methods |
| 119 | L5532 | `checking_open_behavior` | `bool` | `UnitElab::modal.flags` (`CHECKING_OPEN_BEHAVIOR`) | 1-bit flag in `UnitModalFlags` |
| 120 | L5533 | `in_unreachable_open_code` | `bool` | `UnitElab::modal.flags` (`IN_UNREACHABLE_OPEN`) | 1-bit flag in `UnitModalFlags` |
| 121 | L5534 | `checking_default_behavior` | `bool` | `UnitElab::modal.flags` (`CHECKING_DEFAULT_BEHAVIOR`) | 1-bit flag in `UnitModalFlags` |
| 122 | L5536 | `describing_open_spread` | `bool` | `UnitElab::modal.flags` (`DESCRIBING_OPEN_SPREAD`) | 1-bit flag in `UnitModalFlags` |
| 123 | L5537 | `describing_open_call` | `bool` | `UnitElab::modal.flags` (`DESCRIBING_OPEN_CALL`) | 1-bit flag in `UnitModalFlags` |
| 124 | L5538 | `ordinary_behavior_inputs` | `LocalBindings<Term>` | `UnitElab::open_state.behavior_inputs` | Dense `Vec<Option<TermId>>` indexed by `LocalIdx` |
| 125 | L5539 | `open_loop_transfers` | `BTreeMap<LocalId, LoopTransfers>` | `UnitElab::open_state.loop_transfers` | Indexed by unit-local loop `LocalIdx` |
| 126 | L5540 | `pending_default_stability` | `Vec<StableObservation>` | `UnitElab::stability` | Verified at end of unit (no global drain/remap) |
| 127 | L5541 | `pending_predicate_stability` | `Vec<StableObservation>` | `UnitElab::stability` | Verified at end of unit |
| 128 | L5544 | `definition_refinements` | `refinements::DefinitionRefinements` | `UnitElab::pending_uses.def_refinements` | Unit-local refinement bindings & behavior values |
| 129 | L5545 | `refinement_subjects` | `Vec<Term>` | `UnitElab::pending_uses.refinement_subjects` | Stack of active refinement subject `TermId`s |
| 130 | L5546 | `pending_refinements` | `Vec<refinements::Pending>` | `UnitElab::pending_uses.pending_refinements` | Discharged before unit completes |
| 131 | L5547 | `executable_refinement_owner` | `Option<OwnerId>` | `UnitElab::modal.exec_refinement_owner` | Current refinement owner `Option<DeclId>` |
| 132 | L5558 | `warned_bit_packed_instances` | `UndoHashSet<(DeclarationId, Vec<Term>)>` | `UnitElab::warnings` (deduped locally, truncated via `UndoCheckpoint`) | Eliminates `UndoHashSet` |
| 133 | L5559 | `warned_unreachable_match_arms` | `UndoBTreeSet<(Option<DeclarationId>, SourceRange)>` | `UnitElab::warnings` (deduped locally, truncated via `UndoCheckpoint`) | Eliminates `UndoBTreeSet` |
| 134 | L5564 | `match_plans` | `UndoMatchPlans` | `UnitElab::body.match_plans: Vec<MatchPlan>` | Stored directly inside per-function `BodyIr`; O(1) rollback via `Vec::truncate`! Eliminates `UndoMatchPlans` |
| 135 | L5567 | `list_pattern_infos` | `UndoBTreeMap<LocalId, ListPatternInfo>` | `UnitElab::body.pattern_infos` | Dense per-body side vec; O(1) rollback via `Vec::truncate`! Eliminates `UndoBTreeMap` |
| 136 | L5568 | `range_pattern_infos` | `UndoBTreeMap<LocalId, RangePatternInfo>` | `UnitElab::body.pattern_infos` | Same — eliminates `UndoBTreeMap` |
| 137 | L5570 | `bitvec_pattern_infos` | `UndoBTreeMap<LocalId, BitVecPatternInfo>` | `UnitElab::body.pattern_infos` | Same — eliminates `UndoBTreeMap` |
| 138 | L5572 | `case_pattern_infos` | `UndoBTreeMap<LocalId, CasePatternInfo>` | `UnitElab::body.pattern_infos` | Same — eliminates `UndoBTreeMap` |
| 139 | L5587 | `allow_packed_pointer_projection` | `bool` | `UnitElab::modal.flags` (`ALLOW_PACKED_PTR_PROJ`) | 1-bit flag in `UnitModalFlags` |
| 140 | L5588 | `unsafe_depth` | `usize` | `UnitElab::modal.unsafe_depth: u16` | Nested `unsafe { ... }` block depth |
| 141 | L5590 | `checking_method_contract` | `bool` | `UnitElab::modal.flags` (`CHECKING_METHOD_CONTRACT`) | 1-bit flag in `UnitModalFlags` |
| 142 | L5591 | `pending_contract_projections` | `Vec<interfaces::PendingProjection>` | `UnitElab::pending_uses.contract_projections` | Discharged at end of `DeclSig` / `ImplHeader` unit |
| 143 | L5607 | `selected_associated_initializer` | `Option<(DeclarationId, DeclarationId)>` | `UnitElab::modal.selected_assoc_init` | Active associated initializer cursor |
| 144 | L5609 | `declaration_projection_depth` | `usize` | `UnitElab::modal.projection_depth: u16` | Associated projection recursion guard |
| 145 | L5614 | `mounted_named_impls` | `BTreeMap<DeclarationId, String>` | `UnitElab::local_defs.mounted_named_impls` | Lexical `impl use` mounts visible in this unit |
| 146 | L5618 | `nominal_input_prefixes` | `BTreeMap<DeclarationId, Term>` | `UnitElab::pending_uses.nominal_input_prefixes` | Active telescope prefix while elaborating `AnalUnit::NominalHeader` (never published incomplete!) |
| 147 | L5624 | `normal_input_prefixes` | `BTreeMap<OwnerId, Vec<(DeclId, LocalId, Term)>>` | `UnitElab::pending_uses.normal_input_prefixes` | Active signature prefix while elaborating `AnalUnit::DeclSig` (never leaks into `Fcu`!) |
| 148 | L5628 | `lexical_dependency_steps` | `usize` | `UnitElab::budgets.lexical_dep_steps: u32` | Per-unit fuel counter (never refunded) |
| 149 | L5629 | `callable_type_inputs` | `BTreeMap<LocalId, Option<StagedParameter>>` | `UnitElab::local_extras` (indexed via `LocalSlot::cold_extra`) | Per-local staged callable metadata |
| 150 | L5631 | `open_staged_locals` | `BTreeSet<LocalId>` | `UnitElab::locals[idx].flags` (`OPEN_STAGED`) | 1-bit flag in dense `LocalSlot` |
| 151 | L5633 | `open_member_locals` | `BTreeSet<LocalId>` | `UnitElab::locals[idx].flags` (`OPEN_MEMBER`) | 1-bit flag in dense `LocalSlot` |
| 152 | L5635 | `open_pending_callables` | `BTreeMap<LocalId, (usize, Option<Term>)>` | `UnitElab::local_extras` (indexed via `LocalSlot::cold_extra`) | Rare open callable arity/return hint |
| 153 | L5637 | `pending_initializer` | `Option<(OwnerId, bool)>` | `UnitElab::modal.pending_initializer` | Active initializer observation cursor |
| 154 | L5639 | `default_input_scope` | `Option<RetainedDomains>` | `UnitElab::control.default_input_scope` | Retained parameter domains during default arg check |
| 155 | L5640 | `default_input_owner` | `Option<OwnerId>` | `UnitElab::control.default_input_owner` | Owning `DeclId` during default arg check |
| 156 | L5649 | `in_program_predicate` | `usize` | `UnitElab::modal.program_predicate_depth: u16` | Nesting counter for `requires`/`ensures`/`asserts` |
| 157 | L5650 | `in_spec_context` | `usize` | `UnitElab::modal.spec_context_depth: u16` | Nesting counter for ghost/spec expressions |
| 158 | L5655 | `old_scope` | `Option<OldScope>` | `UnitElab::control.old_scope` | Postcondition `old(...)` snapshot frame |
| 159 | L5656 | `tactic_frame` | `Option<(SourceRange, Vec<HirId>, bool)>` | `UnitElab::control.tactic_frame` | Active tactic proof frame |
| 160 | L5658 | `pending_type_uses` | `Option<Vec<...>>` | `UnitElab::pending_uses.type_uses` | Discharged locally when unit completes |
| 161 | L5659 | `signature_type_uses` | `Vec<...>` | `UnitElab::pending_uses.signature_type_uses` | Discharged at end of `AnalUnit::DeclSig` |
| 162 | L5660 | `checking_contract` | `bool` | `UnitElab::modal.flags` (`CHECKING_CONTRACT`) | 1-bit flag in `UnitModalFlags` |
| 163 | L5663 | `numeric_defaults` | `bool` | `UnitElab::modal.flags` (`NUMERIC_DEFAULTS`) | Always restored by `UndoCheckpoint::modal_snapshot` |
| 164 | L5664 | `signature_owner` | `Option<OwnerId>` | `UnitElab::owner_decl` (when `unit == DeclSig`) | Implicit from `UnitElab::unit` / nested sig frame |
| 165 | L5665 | `open_definition_needs_instance` | `bool` | `UnitElab::open_state.needs_instance: bool` | Written into `OpenDefData` when `AnalUnit::OpenDef` finishes |
| 166 | L5666 | `context` | `crate::ptc::Context` | `UnitElab::ptc: LocalPtcStack` | Lexical premise stack layered over immutable `Fcu::declared_theory` |
| 167 | L5668 | `locals` | `LocalBindings<Term>` | `UnitElab::locals: Vec<LocalSlot>` | Dense `LocalIdx`-indexed table (zero `BTreeMap`!) |
| 168 | L5669 | `code_values` | `LocalBindings<cmtt::ExpressionCode>` | `UnitElab::local_extras` (via `LocalSlot::cold_extra`) | Scoped CMTT expression code values |
| 169 | L5670 | `any_result_code_locals` | `BTreeSet<LocalId>` | `UnitElab::locals[idx].flags` (`ANY_RESULT_CODE`) | 1-bit flag in dense `LocalSlot` |
| 170 | L5672 | `pattern_codes` | `LocalBindings<PatternCode>` | `UnitElab::local_extras` (via `LocalSlot::cold_extra`) | Scoped CMTT pattern code values |
| 171 | L5673 | `pattern_quote_pending` | `Option<bool>` | `UnitElab::cmtt_state.pattern_quote_pending` | Transient pattern-quote state |
| 172 | L5676 | `checking_constructor_operands` | `Option<(OwnerId, SourceBindings<()>)>` | `UnitElab::cmtt_state.constructor_operands` | Active generator constructor operand tracking |
| 173 | L5678 | `data_consumer_depth` | `usize` | `UnitElab::cmtt_state.data_consumer_depth: u16` | Nesting counter |
| 174 | L5681 | `code_method_captures` | `BTreeMap<OwnerId, Vec<(DeclId, Term)>>` | `UnitElab::cmtt_state.method_captures` | Invocation-local capture environment |
| 175 | L5682 | `code_method_targets` | `BTreeMap<OwnerId, OwnerId>` | `UnitElab::cmtt_state.method_targets` | Invocation-local method targets |
| 176 | L5685 | `generator_data` | `BTreeMap<LocalId, Option<n::Expr>>` | `UnitElab::cmtt_state.generator_data` | Generator symbolic data frame |
| 177 | L5686 | `generator_cells` | `BTreeMap<LocalId, (n::Expr, GeneratorCell)>` | `UnitElab::cmtt_state.generator_cells` | Generator mutable cell storage (rolled back by `LocalUndoLog`) |
| 178 | L5687 | `checking_code_generator` | `bool` | `UnitElab::modal.flags` (`CHECKING_CODE_GENERATOR`) | 1-bit flag in `UnitModalFlags` |
| 179 | L5690 | `observing_factory_bodies` | `BTreeSet<OwnerId>` | `UnitElab::cmtt_state.observing_factories` | Intra-unit factory body observation re-entrancy guard |
| 180 | L5691 | `generator_schema_step` | `Option<constants::SchemaStep>` | `UnitElab::cmtt_state.schema_step` | Generator schema step cursor |
| 181 | L5692 | `generator_layouts` | `Option<BTreeMap<DeclarationId, n::Struct>>` | `UnitElab::cmtt_state.generator_layouts` | Unit-local generator struct layout scratch |
| 182 | L5695 | `generator_schema_invalidated` | `bool` | `UnitElab::cmtt_state.schema_invalidated` | Propagates symbolic write invalidation across frames |
| 183 | L5696 | `abstract_code_dependencies` | `BTreeMap<LocalId, BTreeSet<LocalId>>` | `UnitElab::cmtt_state.abstract_code_deps` | Intra-unit abstract code dependency edges |
| 184 | L5697 | `in_code_body` | `bool` | `UnitElab::modal.flags` (`IN_CODE_BODY`) | 1-bit flag in `UnitModalFlags` |
| 185 | L5698 | `inline_selection` | `Option<(HirId, usize)>` | `UnitElab::inline_state.selection` | Selected `inline if`/`when`/`match` arm |
| 186 | L5699 | `inline_match_input` | `Option<(HirId, n::Expr, Term)>` | `UnitElab::inline_state.match_input` | Active `inline match` scrutinee |
| 187 | L5700 | `in_unselected_inline` | `bool` | `UnitElab::modal.flags` (`IN_UNSELECTED_INLINE`) | 1-bit flag in `UnitModalFlags` |
| 188 | L5701 | `unselected_prior_negations` | `Vec<ptc::Formula>` | `UnitElab::inline_state.prior_negations` | Negated conditions of prior `inline when` arms |
| 189 | L5702 | `in_unresolved_inline_branch` | `bool` | `UnitElab::modal.flags` (`IN_UNRESOLVED_INLINE`) | 1-bit flag in `UnitModalFlags` |
| 190 | L5703 | `dependent_result_instantiation` | `bool` | `UnitElab::modal.flags` (`DEP_RESULT_INST`) | 1-bit flag in `UnitModalFlags` |
| 191 | L5704 | `dependent_signature_instantiation` | `bool` | `UnitElab::modal.flags` (`DEP_SIG_INST`) | 1-bit flag in `UnitModalFlags` |
| 192 | L5705 | `quote_holes` | `BTreeSet<LocalId>` | `UnitElab::locals[idx].flags` (`QUOTE_HOLE`) | 1-bit flag in dense `LocalSlot` |
| 193 | L5706 | `code_construction_depth` | `usize` | `UnitElab::cmtt_state.construction_depth: u16` | Nested `quote` depth |
| 194 | L5707 | `expansion_sources` | `Vec<n::ExpansionSource>` | `UnitElab::body.expansion_sources` | Unit-local provenance side table stored in `BodyIr` (NO global `Vec`, NO `exp_shift`!) |
| 195 | L5708 | `aliases` | `BTreeSet<OwnerId>` | `UnitElab::local_defs.local_aliases` | Block-local alias declarations in current scope |
| 196 | L5714 | `alias_substitution` | `DeclarationBindings<Term>` | `UnitElab::local_defs.alias_sub` | Active alias parameter substitution (`SmallVec`) |
| 197 | L5715 | `alias_value_bindings` | `DeclarationBindings<LocalId>` | `UnitElab::local_defs.alias_val_bindings` | Active alias value parameter bindings |
| 198 | L5718 | `default_template_inputs` | `DeclarationBindings<LocalId>` | `UnitElab::control.default_template_inputs` | Default template parameter -> `LocalIdx` |
| 199 | L5719 | `normal_default_bindings` | `DeclarationBindings<(LocalId, Term)>` | `UnitElab::control.normal_default_bindings` | Normal default param bindings |
| 200 | L5720 | `definition_inputs` | `BTreeMap<DeclarationId, n::Expr>` | `UnitElab::local_defs.definition_inputs` | Active call-site definition inputs |
| 201 | L5722 | `forbidden_default_inputs` | `BTreeSet<DeclarationId>` | `UnitElab::control.forbidden_default_inputs` | Forward-reference cycle guard inside default arg check |
| 202 | L5723 | `next_temporary_binding` | `u32` | `UnitElab::next_temp_local: u32` | **Strictly unit-local!** Starts at `0` for every `AnalUnit`; eliminates global counter & `temp_shift` |
| 203 | L5724 | `alias_expression_budget` | `usize` | `UnitElab::budgets.alias_expr_budget: u32` | Per-unit fuel counter (never refunded) |
| 204 | L5729 | `required_entry_call` | `Option<(HirId, Span)>` | `UnitElab::modal.required_entry_call` | Diagnostic anchor for active comptime entry call |
| 205 | L5738 | `input_facts` | `input_facts::State` | `UnitElab::input_facts: LocalInputFacts` | Parameter/refinement/specialization facts (rolled back by `LocalUndoLog`) |
| 206 | L5739 | `in_required_comptime` | `bool` | `UnitElab::modal.flags` (`IN_REQUIRED_COMPTIME`) | 1-bit flag in `UnitModalFlags` |
| 207 | L5740 | `in_staged_input` | `bool` | `UnitElab::modal.flags` (`IN_STAGED_INPUT`) | 1-bit flag in `UnitModalFlags` |
| 208 | L5741 | `preparing_inputs` | `Option<InputPreparation>` | `UnitElab::control.preparing_inputs` | Active call-argument routing frame |
| 209 | L5742 | `pending_spread_inputs` | `BTreeMap<LocalId, PendingPacket>` | `UnitElab::local_extras` (via `LocalSlot::cold_extra`) | Pending variadic spread packet |
| 210 | L5743 | `observing_type` | `bool` | `UnitElab::modal.flags` (`OBSERVING_TYPE`) | 1-bit flag in `UnitModalFlags` |
| 211 | L5744 | `control` | `control::Context` | `UnitElab::control: ControlFrameStack` | Return targets, loops, break/continue targets |
| 212 | L5745 | `optional_branch_probe_budget` | `usize` | `UnitElab::budgets.optional_probe_budget: u32` | Per-unit fuel counter (never refunded) |
| 213 | L5746 | `probing_optional_branch` | `bool` | `UnitElab::modal.flags` (`PROBING_OPT_BRANCH`) | 1-bit flag in `UnitModalFlags` |
| 214 | L5747 | `optional_target_probe` | `Option<HirId>` | `UnitElab::modal.optional_target_probe` | Active optional probe HIR anchor |
| 215 | L5748 | `effect_environment` | `Option<Vec<effects::Operation>>` | `UnitElab::effects.env` | Active algebraic effect handler operations |
| 216 | L5749 | `effect_resume_result` | `Option<Term>` | `UnitElab::effects.resume_result: Option<TermId>` | Expected type of `resume(...)` inside handler |
| 217 | L5750 | `preserve_effect_value` | `bool` | `UnitElab::modal.flags` (`PRESERVE_EFFECT_VALUE`) | 1-bit flag in `UnitModalFlags` |
| 218 | L5751 | `captures` | `Vec<CaptureFrame>` | `UnitElab::captures` | Closure capture stack |
| 219 | L5759 | `field_defaults` | `SourceBindings<n::Expr>` | `UnitElab::local_defs.field_defaults` | Active struct literal default field bindings |
| 220 | L5761 | `immutable` | `BTreeSet<LocalId>` | `UnitElab::locals[idx].flags` (`IMMUTABLE`) | 1-bit flag in dense `LocalSlot` |
| 221 | L5766 | `pending_const_addresses` | `Vec<PendingConstAddress>` | `UnitElab::pending_uses.const_addresses` | Validated at end of current `AnalUnit` (no whole-package deferral!) |
| 222 | L5767 | `pending_const_address_ids` | `HashMap<(DeclarationId, Term), RuntimeId>` | `UnitElab::pending_uses.const_address_ids` | Intra-unit dedup map (resolves into `Fcu::runtime_origins`) |
| 223 | L5768 | `pending_const_address_expectations` | `Vec<(RuntimeId, Term, Span)>` | `UnitElab::pending_uses.const_address_exps` | Discharged at end of current `AnalUnit` |
| 224 | L5769 | `local_runtime_origins` | `runtime_origins::LocalOrigins` | `UnitElab::runtime_origins.local` | Strictly unit-local runtime identity tracking |
| 225 | L5770 | `local_runtime_deliveries` | `BTreeMap<RuntimeId, LocalRuntimeDelivery>` | `UnitElab::runtime_origins.local_deliveries` | Emitted directly into `BodyIr::env_params` |
| 226 | L5771 | `local_write_versions` | `BTreeMap<LocalId, u64>` | `UnitElab::locals[idx].write_version: u32` | Inline 4B field in dense `LocalSlot` |
| 227 | L5772 | `active_env_parameters` | `BTreeMap<DeclarationId, (LocalId, Term)>` | `UnitElab::runtime_origins.active_env_params` | Active `quote` runtime-dependent env params for this unit |
| 228 | L5779 | `local_type_views` | `LocalBindings<Vec<Term>>` | `UnitElab::local_extras` (via `LocalSlot::cold_extra`) | Occurrence-typing / narrowed type views per `LocalIdx` |

*(Exact count in Bucket C `UnitElab<'pt>` = **126 fields**.)*

#### Architectural Consolidation Inside Bucket C

Moving these 126 fields onto a stack-allocated `UnitElab<'pt>` achieves three major structural wins simultaneously:
- **20 modal booleans** (`#119`–`#123`, `#139`, `#141`, `#162`, `#163`, `#178`, `#184`, `#187`, `#189`–`#191`, `#206`, `#207`, `#210`, `#213`, `#217`) pack into a single 32-bit `UnitModalFlags` bitfield that `UndoCheckpoint` snapshots and restores with one integer copy—eliminating fragile manual boolean reset guards across speculative probe paths.
- **7 global undo-wrapped collections** (`#132`–`#138`: `warned_bit_packed_instances`, `warned_unreachable_match_arms`, `match_plans`, `list_pattern_infos`, `range_pattern_infos`, `bitvec_pattern_infos`, `case_pattern_infos`) become append-only unit-local `Vec`s inside `UnitElab::body` / `UnitElab::warnings`. Speculative rollback reduces from replaying B-tree diffs to `Vec::truncate(saved_len)` in O(1) time.
- **Per-unit obligation discharge** (`#103`, `#126`–`#130`, `#142`, `#160`, `#161`, `#221`–`#223`) guarantees that every stability, refinement, type-use, projection, and const-address obligation created inside an `AnalUnit` is verified before that `AnalUnit` transitions to `Done`. No worker ever accumulates cross-unit deferred obligation queues that require a global post-pass!

---

### 3.4 Bucket D: DELETED (36 Fields — Obsolete Plumbing Eliminated by `Fcu`)

| # | Line | Original Field | Original Type | Reason Deleted |
|---:|---:|---|---|---|
| 229 | L5498 | `source_declarations` | `SourceDeclarations<'a, 'h>` | Replaced by dense `Fcu::decls.meta` + `Fcu::hir` (no `BTreeMap<DeclarationId, OwnerId>` needed when `DeclId` IS the dense index) |
| 230 | L5499 | `definition_identities` | `DefinitionIdentities` | Global sequential ID generator replaced by deterministic pre-assigned `DeclId` + content-addressed `synth_map` (`(AnalUnit, local_seq)`) |
| 231 | L5515 | `active_open_definitions` | `BTreeSet<OwnerId>` | Subsumed by single-flight `UnitTable` (`AnalUnit::OpenDef`) + `WaitGraph` |
| 232 | L5542 | `active_signatures` | `BTreeSet<OwnerId>` | Subsumed by single-flight `UnitTable` (`AnalUnit::DeclSig`) + `WaitGraph` |
| 233 | L5552 | `interfaces_ready` | `bool` | Obsolete whole-world phase barrier; replaced by demand-driven `pt.ensure_trait_header` / `ensure_impl_bucket` |
| 234 | L5556 | `bit_packed_validation_ready` | `bool` | Obsolete whole-world phase barrier; replaced by `AnalUnit::NominalLayout` |
| 235 | L5581 | `active_pattern_functions` | `BTreeSet<OwnerId>` | Subsumed by single-flight `UnitTable` (`AnalUnit::FnBody`) + `WaitGraph` |
| 236 | L5589 | `active_early_inherent` | `BTreeSet<String>` | Subsumed by single-flight `UnitTable` + `FrozenInherentIndex` |
| 237 | L5594 | `base_required_traits` | `RwLock<Option<(Weak<CheckedTraits>, SharedVec<n::Trait>)>>` | Obsolete miniature `nir::Package` staging cache for `prepare_required_root` (deleted completely in [03-body-ir-and-comptime.md](03-body-ir-and-comptime.md)) |
| 238 | L5600 | `cached_normal_forms` | `RwLock<Option<SharedVec<Head>>>` | Obsolete `nir::Package` snapshot cache; `ComptimeVm` reads `Fcu::decls` directly |
| 239 | L5602 | `implementation_positions` | `CowArc<BTreeMap<DeclarationId, usize>>` | Eliminated: `DeclId` directly indexes `Fcu::decls.impls[decl]` in O(1) |
| 240 | L5606 | `active_associated_values` | `BTreeSet<(DeclarationId, DeclarationId)>` | Subsumed by single-flight `UnitTable` (`AnalUnit::TraitAssoc`) + `WaitGraph` |
| 241 | L5608 | `active_associated_signatures` | `BTreeSet<OwnerId>` | Subsumed by single-flight `UnitTable` (`AnalUnit::TraitAssoc`) + `WaitGraph` |
| 242 | L5652 | `active_spec_functions` | `BTreeSet<OwnerId>` | Subsumed by single-flight `UnitTable` (`AnalUnit::FnBody`) + `WaitGraph` |
| 243 | L5654 | `active_source_bodies` | `BTreeSet<OwnerId>` | Subsumed by single-flight `UnitTable` (`AnalUnit::FnBody`) + `WaitGraph` |
| 244 | L5711 | `checked_alias_definitions` | `BTreeSet<OwnerId>` | Subsumed by `UnitTable` (`AnalUnit::AliasDef` state == `Done`) |
| 245 | L5721 | `prepared_template_applications` | `BTreeSet<OwnerId>` | Subsumed by `UnitTable` (`AnalUnit::DeclSig` / `CodeGenerator` completion state) |
| 246 | L5726 | `active_constants` | `BTreeSet<OwnerId>` | Subsumed by single-flight `UnitTable` (`AnalUnit::ConstVal`) + `WaitGraph` |
| 247 | L5727 | `active_nominals` | `BTreeSet<OwnerId>` | Subsumed by single-flight `UnitTable` (`AnalUnit::NominalHeader`) + `WaitGraph` |
| 248 | L5730 | `active_contracts` | `BTreeSet<OwnerId>` | Subsumed by single-flight `UnitTable` (`AnalUnit::DeclSig`) + `WaitGraph` |
| 249 | L5731 | `active_function_defaults` | `BTreeSet<(OwnerId, usize)>` | Subsumed by single-flight `UnitTable` (`AnalUnit::FnDefault`) + `WaitGraph` |
| 250 | L5732 | `active_type_defaults` | `BTreeSet<(OwnerId, usize)>` | Subsumed by single-flight `UnitTable` (`AnalUnit::TypeDefault`) + `WaitGraph` |
| 251 | L5733 | `default_uses` | `BTreeMap<(OwnerId, usize), Vec<...>>` | Eliminated: default parameter formation checks run inside `AnalUnit::FnDefault` / `TypeDefault` directly instead of whole-package deferral |
| 252 | L5735 | `contract_uses` | `BTreeMap<OwnerId, Vec<...>>` | Eliminated: contract formation checks run inside `AnalUnit::DeclSig` directly |
| 253 | L5737 | `member_sources` | `CowArc<required::MemberSources>` | Obsolete `prepare_required_root` miniature-package collector; `ComptimeVm` queries `Fcu::decls` directly |
| 254 | L5754 | `active_statics` | `BTreeSet<OwnerId>` | Subsumed by single-flight `UnitTable` (`AnalUnit::StaticDecl`) + `WaitGraph` |
| 255 | L5758 | `enum_sources` | `CowArc<BTreeMap<DeclarationId, Vec<&'h Variant<'h>>>>` | Redundant copy of `FileHir`; read directly via `Fcu::hir.enum_variants(decl)` |
| 256 | L5760 | `active_defaults` | `BTreeSet<(OwnerId, Option<usize>, usize)>` | Subsumed by single-flight `UnitTable` (`AnalUnit::FieldDefault`) + `WaitGraph` |
| 257 | L5762 | `next_runtime_id` | `u32` | Global sequential runtime ID counter eliminated (replaced by content-addressed `Fcu::runtime_origins` + unit-local `UnitElab::runtime_origins`) |
| 258 | L5783 | `cached_upstream_bodies` | `Option<Arc<CachedUpstreamBodies>>` | Entire `FLUB` v5 / `UpstreamDeclarationWorld` / Phase A hydration plumbing replaced by zero-copy `.flimg` `mmap` packages ([04-downstream-no-package.md](04-downstream-no-package.md)) |
| 259 | L5785 | `flow_verified_required_functions` | `BTreeSet<DeclarationId>` | Replaced by uniform `pt.ensure_fn_verify(decl)` (`AnalUnit::FnVerify`) |
| 260 | L5786 | `checked_required_functions` | `CowArc<HashMap<(OwnerId, bool, bool), CachedRequiredFunction>>` | Obsolete `prepare_required_root` cache; `ComptimeVm` executes `pt.ensure_fn_body(decl)` directly |
| 261 | L5789 | `open_instance_stash` | `HashMap<Arc<InstanceKey>, StashedOpenBundle>` | Obsolete rollback-recovery stash for `GeneratedFunctions`; eliminated by content-addressed `OpenInstanceTable` |
| 262 | L5791 | `open_instance_stash_epoch` | `required::RequiredWorldEpoch` | Obsolete epoch invalidation stamp for `open_instance_stash` |
| 263 | L5792 | `shared_open_cache` | `Option<Arc<RwLock<parallel::SharedOpenCache>>>` | Obsolete worker-to-worker bundle replay cache; eliminated by unified `OpenInstanceTable` |
| 264 | L5793 | `early_inherent_index` | `Arc<OnceLock<EarlyInherentIndex>>` | Replaced by `Fcu::hir`'s syntactic head pre-index + on-demand `FrozenInherentIndex` |

#### Why All 36 Deleted Fields Vanish Together

The 36 deleted fields fall into five tightly coupled legacy patterns that all collapse once `UnitTable`, `DenseDeclTable`, `OpenInstanceTable`, and `.flimg` replace monolithic `Checker`:
1. **15 ad-hoc recursion/completion `BTreeSet`s** (`#231`, `#232`, `#235`, `#236`, `#240`–`#250`, `#254`, `#256`, `#259`): Single-flight `UnitSlot` + `ThreadScratch::active_stack` + `WaitGraph` replaces every per-kind `active_*` / `checked_*` set with one uniform 16-byte atomic state machine (§4.2–§4.3).
2. **2 whole-world phase barriers** (`#233` `interfaces_ready`, `#234` `bit_packed_validation_ready`): Eliminated by demand-driven `TraitHeader`, `ImplBucket`, and `NominalLayout` units.
3. **5 `prepare_required_root` miniature-package caches** (`#237`, `#238`, `#253`, `#260`, plus `#258` `FLUB` hydration): Eliminated because `ComptimeVm` executes directly on `Fcu` + `PerThread` ([03-body-ir-and-comptime.md](03-body-ir-and-comptime.md)).
4. **6 sequential-ID / bundle-replay workarounds** (`#230`, `#257`, `#261`–`#263`): Eliminated by deterministic pre-assigned `DeclId`, provenance-keyed `synth_map`, content-addressed `GlobalRuntimeOrigins`, and Hole-canonical `OpenInstanceTable`.
5. **8 redundant index/deferral maps** (`#229`, `#239`, `#251`, `#252`, `#255`, `#264`): Eliminated because `DeclId` directly indexes `DenseDeclTable` and `HirStore`, and defaults/contracts validate inside their owning `AnalUnit`.

**Exact Verified Accounting**:
- Bucket A (`Fcu`): **97 fields** (`#1..#97`)
- Bucket B (`PerThread<'fcu>`): **5 fields** (`#98..#102`)
- Bucket C (`UnitElab<'pt>`): **126 fields** (`#103..#228`)
- Bucket D (`DELETED`): **36 fields** (`#229..#264`)
- **Total**: `97 + 5 + 126 + 36 = 264 / 264` (**100% coverage; zero fields unaccounted for.**)

---
## 4. `AnalUnit` Taxonomy & Single-Flight Parallel Query Engine

### 4.1 Exact `AnalUnit` Taxonomy

Modeled on Zig's packed 64-bit `InternPool.AnalUnit`, every demand-driven compilation activity in Flurry has a unique, compact 8-byte `AnalUnit` identity:

```rust
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(u16)]
pub enum AnalUnitKind {
    // ── Header / Interface / Type-World Units (never depend on opaque FnBody) ─
    PackageAttributes = 0, // Package-level attribute/deriver validation (payload = PackageId)
    ModuleExports     = 1, // Single module's ExportSlot SwissTable construction (payload = ModuleId)
    DeclSig           = 2, // Function / method / effect op signature, clauses, capabilities, contracts (payload = DeclId)
    NominalHeader     = 3, // Struct / Enum / Newtype telescope, fields, variants, repr attrs (payload = DeclId)
    NominalLayout     = 4, // Concrete/parametric layout, alignment, bit-packed validation (payload = DeclId)
    AliasDef          = 5, // Type alias contract, scope, abstractness, type views (payload = DeclId)
    TraitHeader       = 6, // Trait self param, type params, member list & phases (payload = DeclId)
    TraitAssoc        = 7, // Associated type equation or const initializer recipe (payload = DeclId)
    ImplHeader        = 8, // Impl head, trait target, clauses, eligibility (payload = DeclId)
    ImplBucket        = 9, // Demand-built (TraitId, TypeHeadKey) bucket + coherence check (payload = BucketId)
    ConstVal          = 10,// Top-level / assoc const evaluation -> TermId (payload = DeclId)
    StaticDecl        = 11,// Static item type & initializer -> StaticData (payload = DeclId)
    FnDefault         = 12,// Function parameter default expr (payload = DefaultSlotId)
    TypeDefault       = 13,// Type parameter default expr (payload = DefaultSlotId)
    FieldDefault      = 14,// Struct/variant field default expr (payload = DefaultSlotId)
    OpenDef           = 15,// Open function source header & closed-const-region analysis (payload = DeclId)

    // ── Staged / CMTT / Comptime Execution Units ──────────────────────────────
    CodeGenerator     = 16,// CMTT `quote fn` / code generator template checking (payload = DeclId)
    PatternGenerator  = 17,// CMTT pattern generator / `case def` checking (payload = DeclId)
    DataConsumer      = 18,// CMTT data consumer checking (payload = DeclId)
    ComptimeBlock     = 19,// Top-level `comptime { ... }` block execution (payload = DeclId)

    // ── Body Elaboration Units (produce flat SoA BodyIr) ──────────────────────
    FnBody            = 20,// Source function / method / test / spec body -> BodyIr (payload = DeclId)
    OpenInstance      = 21,// Canonical Hole-normalized open fn specialization -> BodyIr (payload = OpenInstanceId)

    // ── Downstream Streaming Verification & Codegen Units (04-downstream) ─────
    FnVerify          = 22,// Streaming flow/move/copy/purity/cleanup -> FnVerificationSummary (payload = VerifyKey)
    CodegenUnit       = 23,// Per-module/CGU IIR -> LLVM `.o`/`.flbc` emission (payload = CguId)
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(C)]
pub struct AnalUnit {
    pub kind: AnalUnitKind, // 2 bytes
    pub sub: u16,           // 2 bytes (e.g., parameter/field index for *Default, or 0)
    pub id: u32,            // 4 bytes (DeclId / OpenInstanceId / ModuleId / BucketId / etc.)
}
// Exact size: 8 bytes (packs cleanly into u64 for atomic ops & fast FxHash).
```

#### Stratification of the 24 `AnalUnitKind`s

The 24 kinds form four natural dependency strata. Understanding which strata may depend on which is critical both for incremental Early Cutoff (§5.3) and for cooperative work-stealing soundness (§4.4):

| Stratum | `AnalUnitKind` Variants | Allowed Upstream Dependencies | May Depend on Opaque `FnBody`? | Stealable While Waiting? |
|---|---|---|---|---|
| **Stratum 0: Header & Type World** | `PackageAttributes`, `ModuleExports`, `DeclSig`, `NominalHeader`, `NominalLayout`, `AliasDef`, `TraitHeader`, `TraitAssoc`, `ImplHeader`, `ImplBucket`, `ConstVal`, `StaticDecl`, `FnDefault`, `TypeDefault`, `FieldDefault`, `OpenDef` | Other Stratum 0 units; transparent `comptime fn` bodies (via `ensure_comptime_body`) | **Never** (only transparent `comptime` callees) | Never pushed as stealable roots |
| **Stratum 1: Staged / CMTT** | `CodeGenerator`, `PatternGenerator`, `DataConsumer`, `ComptimeBlock` | Stratum 0 + Stratum 1 + transparent `comptime` bodies | **Never** | `ComptimeBlock` runs at root level; never stolen during header waits |
| **Stratum 2: Body Elaboration** | `FnBody`, `OpenInstance` | Stratum 0 + Stratum 1 + `OpenInstance` (on open calls) + transparent `comptime` bodies | Only transparent `comptime`/`inline` callees (never ordinary runtime callee `FnBody`) | **Yes** (`FnBody` roots are stealable!) |
| **Stratum 3: Streaming Verify & Codegen** | `FnVerify`, `CodegenUnit` | `FnBody` / `OpenInstance` of self + `FnVerify` (callee `FnVerificationSummary`) + Stratum 0 layouts/sigs | Only its own `FnBody` / `OpenInstance` | **Yes** (root `FnVerify` / `CodegenUnit` are stealable!) |

**Why this granularity is optimal**:
- Separating `DeclSig`, `NominalHeader`, `NominalLayout`, `ConstVal`, `ImplHeader`, `FnBody`, and `FnVerify` eliminates artificial whole-world phase barriers (`interfaces_ready`, `bit_packed_validation_ready`, `Phase A -> Phase B`): a function body calling `foo()` only triggers `AnalUnit::DeclSig(foo)` during elaboration and `AnalUnit::FnVerify(foo)` during verification — never waiting on unrelated items in the same package!
- Separating `NominalHeader` from `NominalLayout` breaks false cycles between mutually recursive pointer-linked structs (`struct A { b: *B }` and `struct B { a: *A }`) and keeps field-offset layout recomputation isolated from pure type-checking queries that only need field names and types.
- Separating `FnBody` from `FnVerify` allows `luna check` to run `FnBody(f)` → `FnVerify(f)` → **immediately drop `BodyIr(f)`** on the same worker thread while `BodyIr` is still hot in L2/L3 cache!

---

### 4.2 Atomic Single-Flight Slot State Machine

Every `AnalUnit` maps to a 16-byte `UnitSlot` inside `Fcu::units` (a chunked concurrent table indexed directly by dense `UnitSlotIdx(u32)` for dense kinds like `DeclSig`/`FnBody`/`FnVerify`, or via a sharded map for sparse kinds like `ImplBucket`/`OpenInstance`):

```rust
/// Bit encoding of `UnitSlot::state: AtomicU64`:
///
///   Bits [63:61] (3 bits): Tag
///     0b000 = Unstarted
///     0b001 = InProgress
///     0b010 = Done
///     0b011 = Failed       (root diagnostic recorded in DiagnosticStore[unit])
///     0b100 = TransitiveFail (upstream dependency failed; no duplicate diagnostic)
///     0b101 = Poisoned     (owning thread panicked; wakes all waiters safely)
///
///   When Tag == InProgress:
///     Bits [60:54] (7 bits): owner_tid (0..127)
///     Bit  [53]    (1 bit):  has_waiters (1 if >=1 thread parked on WaitQueue)
///     Bits [52:0]  (53 bits): monotonic generation counter (ABA-proof)
///
///   When Tag == Done:
///     Bits [60:32] (29 bits): incremental epoch / verification generation
///     Bits [31:0]  (32 bits): result payload handle (e.g., BodyIrRef / slot index / 0 if in DenseDeclTable)
///
///   When Tag == Failed:
///     Bits [31:0]  (32 bits): first DiagId in DiagnosticStore
#[repr(C, align(16))]
pub struct UnitSlot {
    pub state: AtomicU64,
    pub wait_head: AtomicPtr<WaitNode>, // Intrusive Futex/Condvar waiter list (null in uncontended case!)
}
```

#### Bit-Level Encoding Layout

```text
63    61 60       54 53 52                                                        0
┌───────┬───────────┬──┬───────────────────────────────────────────────────────────┐
│  Tag  │ owner_tid │W │              monotonic generation (53 bits)               │  InProgress (0b001)
└───────┴───────────┴──┴───────────────────────────────────────────────────────────┘

63    61 60                                 32 31                                 0
┌───────┬─────────────────────────────────────┬────────────────────────────────────┐
│  Tag  │    incremental epoch (29 bits)      │      result payload handle (32b)   │  Done (0b010)
└───────┴─────────────────────────────────────┴────────────────────────────────────┘

63    61 60                                 32 31                                 0
┌───────┬─────────────────────────────────────┬────────────────────────────────────┐
│  Tag  │            reserved (29b)           │         first DiagId (32b)         │  Failed (0b011)
└───────┴─────────────────────────────────────┴────────────────────────────────────┘
```

Because `UnitSlot` is 16 bytes with `align(16)`, four slots pack cleanly into a single 64-byte cache line with zero split-line atomic accesses. On `Unstarted -> Done` with no contention, `wait_head` is never written or read at all.

#### Exact State Transitions & Memory Orderings

```text
                    CAS(Unstarted -> InProgress{tid, gen}) [AcqRel / Acquire]
        ┌─────────────────────────────────────────────────────────────────────────┐
        │                                                                         ▼
  ┌───────────┐                                                           ┌──────────────┐
  │ Unstarted │                                                           │  InProgress  │
  └───────────┘                                                           │ (owner_tid)  │
        ▲                                                                 └──────┬───────┘
        │ incremental reset                                                      │
        │ (only between epochs,                                   ┌──────────────┼──────────────┐
        │  single-threaded or                                     │ Ok           │ Err (root)   │ Err (dep) / Panic
        │  quiescent barrier)                                     ▼              ▼              ▼
        │                                                    ┌────────┐    ┌──────────┐   ┌────────────────┐
        └────────────────────────────────────────────────────┤  Done  │    │  Failed  │   │ TransitiveFail │
                                                             │(handle)│    │ (DiagId) │   │   / Poisoned   │
                                                             └────────┘    └──────────┘   └────────────────┘
                                                             swap(Release) + wake_all_waiters()
```

##### Step 1: Lock-Free Fast Path (95%+ of calls)

```rust
let s = slot.state.load(Ordering::Acquire);
match decode_tag(s) {
    Tag::Done           => return Ok(decode_handle(s)),
    Tag::Failed |
    Tag::TransitiveFail => return Err(ElabError::TransitiveFail),
    Tag::Poisoned       => return Err(ElabError::Poisoned),
    Tag::Unstarted      => { /* CAS claim below */ }
    Tag::InProgress     => { /* cycle check + steal/wait below */ }
}
```

Zero locks, zero hash allocations, 1 cache-line read! Notice the deliberate distinction between `Tag::Failed` and `Tag::TransitiveFail`:
- When unit U itself fails with a semantic error (type mismatch, unresolved name, cycle), U records its root diagnostic in `DiagnosticStore[U]` and publishes `Tag::Failed(first_diag_id)`.
- Any downstream unit V that queries U receives `Err(ElabError::TransitiveFail)` and transitions its own slot to `Tag::TransitiveFail` **without emitting a cascading duplicate diagnostic**. This keeps error output crisp and identical across thread schedules.

##### Step 2: Claiming `Unstarted` & Happens-Before Proof

1. Thread `T` executes:
   ```rust
   slot.state.compare_exchange(
       UNSTARTED,
       encode_in_progress(T.tid, false, gen),
       Ordering::AcqRel,
       Ordering::Acquire,
   )
   ```
   - Why `AcqRel` on success? `Release` ensures any prior incremental-reset writes are visible; `Acquire` pairs with any previous epoch's completion state.
   - Why `Acquire` on failure? If another thread won the race and already finished (`Tag::Done`), `T` immediately observes the published `DenseDeclTable` / `BodyIrStore` payload without an extra load!
2. On success, `T` pushes an RAII `InFlightGuard` on the stack:
   - If the unit provider returns normally, `T` disarms the guard after publishing `Done` / `Failed` / `TransitiveFail`.
   - If a Rust panic unwinds across the unit provider, `InFlightGuard::drop` executes `let prev = slot.state.swap(encode_poisoned(), Ordering::Release)` and, if `has_waiters(prev)` is set, drains `wait_head` and wakes every parked thread! Thus a panic in one worker thread **never** leaves peer worker threads permanently deadlocked on a futex.
3. On normal completion:
   - `T` writes the finalized immutable result into `DenseDeclTable::OnceSlot` (via `OnceSlot::publish` with `Ordering::Release`) or `BodyIrStore`.
   - `T` flushes `UnitElab::dep_sink` to `DepGraph` (if `track_edges` is active) and `UnitElab::warnings` to `DiagnosticStore[unit]`.
   - `T` atomically publishes the terminal state via `let prev = slot.state.swap(encode_done(epoch, handle), Ordering::Release)` (or `Failed` / `TransitiveFail`).
   - If `has_waiters(prev)` is `true`, `T` calls `wake_all_waiters(slot)`.
4. **Formal Happens-Before Chain**:
   - Writer writes payload into `OnceSlot::value` → `slot.state.swap(Done, Ordering::Release)` → Reader executes `slot.state.load(Ordering::Acquire)` observing `Done` → Reader reads `OnceSlot::value`.
   - By the C++20/Rust acquire-release synchronizes-with theorem, all payload writes strictly happen-before any reader dereference of `OnceSlot::value` or `BodyIrStore[handle]`—guaranteeing zero data races with **zero mutexes on the read path**.

##### Step 3: Intrusive `WaitNode` Parking Protocol (Zero Lost Wakeups, Zero Heap Allocation)

When a waiting thread `W` cannot steal ready work (or hits `MAX_STEAL_NESTING = 8`) and must park until `owner_tid` transitions `slot.state` out of `InProgress`, it allocates a `WaitNode` **on its own stack** (zero `malloc`):

```rust
#[repr(C)]
pub struct WaitNode {
    pub next: *mut WaitNode,
    pub woken: AtomicU32, // 0 = parked, 1 = woken (futex word!)
}
```

To guarantee zero lost wakeups between `W` enqueueing its `WaitNode` and `owner_tid` publishing `Done`:
1. `W` initializes `node = WaitNode { next: null_mut(), woken: AtomicU32::new(0) }` on its stack.
2. `W` reads `cur_state = slot.state.load(Ordering::Acquire)`. If `decode_tag(cur_state) != Tag::InProgress`, `W` returns immediately without pushing `node`.
3. `W` pushes `&mut node` onto `slot.wait_head` via a lock-free Treiber stack CAS (`AcqRel` / `Acquire`).
4. `W` sets the `has_waiters` bit (`Bit [53]`) on `slot.state` using a CAS loop that **succeeds ONLY while `decode_tag(s) == Tag::InProgress` AND `gen(s) == gen(cur_state)`**:
   - **If `set_has_waiters` succeeds**: `owner_tid` is guaranteed to see `has_waiters == 1` when it later executes `slot.state.swap(terminal, Ordering::AcqRel)` (note: using `AcqRel` on the writer's terminal swap guarantees the writer's subsequent `wait_head.swap(null, Ordering::Acquire)` sees `W`'s pushed `WaitNode`!). `W` then calls `futex_wait(&node.woken, 0)` in a loop until `node.woken.load(Ordering::Acquire) == 1`.
   - **If `set_has_waiters` fails because `slot.state` already left `InProgress`**: `owner_tid` may have already run or skipped `wake_all_waiters`! `W` MUST NOT destroy its stack `WaitNode` until it is unlinked and no longer reachable by any concurrent traverser: `W` calls `wake_all_waiters(slot)` itself (atomically swapping `wait_head` to `null` and waking every node on the list—which is safe and idempotent once `slot.state` is terminal!), and **MUST still spin/wait until `node.woken.load(Ordering::Acquire) == 1`** before returning and popping its stack-allocated `WaitNode` (guaranteeing that if `owner_tid` already claimed the list via `swap(null)` and is mid-traversal over `node`, `W` waits for `owner_tid` to finish storing `node.woken = 1` before unwinding its stack frame—eliminating stack UAF!).
5. **ABA Proof**: The 53-bit monotonic generation counter increments on every incremental-epoch reset of a slot (`Unstarted -> InProgress` uses a strictly increasing generation). Even at 1 billion incremental re-analyses per second, 53 bits will not wrap for 285 years, making generation-level ABA impossible.
6. **Quiescence Contract for Incremental Reset**: Transitions from `Done`/`Failed`/`TransitiveFail` back to `Unstarted` happen **exclusively** between compilation epochs on the quiescent coordinator barrier (when zero worker threads are running `drive_unit` and `wait_head` is guaranteed null). No live worker ever observes a `Done -> Unstarted` transition mid-epoch.

#### 4.2.1 Complete Single-Flight `drive_unit` Reference Protocol & Interleaving Matrix

The complete single-flight driver executed by every `pt.ensure_*()` call (identical for `threads = 1` and `threads = N`):

```rust
impl<'fcu> PerThread<'fcu> {
    pub fn drive_unit(&mut self, unit: AnalUnit) -> ElabResult<u32> {
        let slot = self.fcu.units.slot_for(unit);
        loop {
            let s = slot.state.load(Ordering::Acquire);
            match decode_tag(s) {
                Tag::Done => return Ok(decode_handle(s)),
                Tag::Failed | Tag::TransitiveFail => return Err(ElabError::TransitiveFail),
                Tag::Poisoned => return Err(ElabError::Poisoned),
                Tag::Unstarted => {
                    let next_gen = self.fcu.units.next_generation();
                    let in_prog = encode_in_progress(self.tid, false, next_gen);
                    if slot.state.compare_exchange(
                        s,
                        in_prog,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    ).is_ok() {
                        return self.execute_claimed_unit(unit, slot);
                    }
                    // Lost CAS race: loop immediately to inspect winning thread's state.
                }
                Tag::InProgress => {
                    let owner_tid = decode_owner_tid(s);
                    // 1. O(1) lock-free intra-thread cycle check:
                    if owner_tid == self.tid {
                        return Err(self.report_intra_thread_cycle(unit));
                    }
                    // 2. Slow-path WaitGraph validation + cooperative steal/park:
                    self.wait_or_steal_on_in_progress(unit, slot, s, owner_tid)?;
                }
            }
        }
    }

    fn execute_claimed_unit(&mut self, unit: AnalUnit, slot: &'fcu UnitSlot) -> ElabResult<u32> {
        // RAII guard transitions slot to Tag::Poisoned and wakes all waiters on panic unwind.
        let mut guard = InFlightGuard::new(slot);
        let prev_unit = self.active_unit;
        let prev_sink = self.dep_sink;
        self.active_unit = unit;
        self.scratch.push_active(unit);

        let outcome = self.run_unit_provider(unit); // creates UnitElab<'pt>, runs, flushes dep_sink

        self.scratch.pop_active();
        self.active_unit = prev_unit;
        self.dep_sink = prev_sink;

        let terminal = match &outcome {
            Ok(handle) => encode_done(self.fcu.units.current_epoch(), *handle),
            Err(ElabError::RootFailed(diag_id)) => encode_failed(*diag_id),
            // Canonical cycle anchor `u_min` publishes Tag::Failed (root diagnostic anchored);
            // non-anchor cycle participants publish Tag::TransitiveFail so downstream callers
            // observe failure without duplicate cycle diagnostics.
            Err(ElabError::Cycle { is_anchor: true }) => encode_failed(DiagId::CYCLE_SENTINEL),
            Err(ElabError::Cycle { is_anchor: false }) | Err(ElabError::TransitiveFail) => encode_transitive_fail(),
            Err(ElabError::Poisoned) => encode_poisoned(),
        };
        // AcqRel pairs with waiters' Treiber-stack WaitNode push and readers' Acquire load!
        let prev = slot.state.swap(terminal, Ordering::AcqRel);
        guard.disarm();
        if decode_has_waiters(prev) {
            slot.wake_all_waiters();
        }
        outcome
    }
}
```

##### Exhaustive Race-Interleaving Audit for `UnitSlot`

| # | Interleaving Scenario | Exact Outcome | Why No Lost Wakeup / UB / Deadlock Occurs |
|---:|---|---|---|
| 1 | Two threads CAS `Unstarted -> InProgress` simultaneously | Exactly one succeeds; loser retries loop and enters `InProgress` (or `Done` if winner already finished) | Single atomic CAS totally orders ownership |
| 2 | Writer swaps `Done` right before waiter pushes `WaitNode` | Waiter's `set_has_waiters` CAS fails (tag != `InProgress`) → waiter runs idempotent `wake_all_waiters()` to detach its stack node and loops to `Done` | Stack `WaitNode` is guaranteed unlinked before function return |
| 3 | Writer swaps `Done` right *after* waiter pushes `WaitNode` and sets `has_waiters = 1` | Writer's `AcqRel` swap observes `has_waiters == 1` → writer calls `wake_all_waiters()`, setting `node.woken = 1` (`Release`) + `futex_wake` | Even if waiter hasn't entered `futex_wait` yet, `futex_wait(&node.woken, 0)` sees `1 != 0` and returns `EAGAIN` immediately |
| 4 | Writer panics mid-elaboration while 3 threads are parked on `wait_head` | `InFlightGuard::drop` swaps `Tag::Poisoned` (`AcqRel`) and calls `wake_all_waiters()` | All 3 waiters wake, observe `Tag::Poisoned`, and unwind cleanly without hanging |
| 5 | Thread A starts `DeclSig(X)` which re-entrantly requests `DeclSig(X)` | `decode_owner_tid(s) == self.tid` triggers immediately without locking `wait_graph` | Zero-lock O(1) intra-thread cycle detection |
| 6 | Incremental update resets dirty units while idle | Coordinator holds `&mut Fcu` (exclusive quiescent barrier) and increments monotonic 53-bit generation | Zero concurrent readers or parked `WaitNode`s exist during reset |

---

### 4.3 Cross-Thread Cycle Detection (Wait-Edge Graph)

In a single-threaded compiler, a cycle is just a repeat on the thread's call stack (`active_signatures.contains(&owner)`). In a parallel demand-driven compiler, **cross-thread cycles can deadlock**:
- Thread 0 claims `ConstVal(A)` and requests `ConstVal(B)`.
- Thread 1 claims `ConstVal(B)` and requests `ConstVal(A)`.
- Both threads observe `InProgress { owner_tid != self.tid }`!

#### Exact `WaitGraph` Protocol

```rust
pub const MAX_THREADS: usize = 128;

/// Protected by `Fcu::wait_graph: Mutex<WaitGraph>`.
/// Touched ONLY on the slow path when a thread sees `InProgress { owner_tid != self.tid }`
/// and is about to wait on (or steal for) `target_unit`.
pub struct WaitGraph {
    /// For each thread `t`: if `Some((owner_tid, unit))`, thread `t` is blocked waiting
    /// for `unit` currently owned by `owner_tid`.
    /// Also records the unit currently owned by `t` on top of its active stack.
    pub waiting_on: [Option<WaitEdge>; MAX_THREADS],
    pub active_top: [Option<AnalUnit>; MAX_THREADS],
}

#[derive(Clone, Copy)]
pub struct WaitEdge {
    pub target_owner: ThreadId,
    pub target_unit: AnalUnit,
    pub requester_unit: AnalUnit,
}
```

**Algorithm when Thread `T` (working on `U_req`) requests `U_target` and sees `InProgress { owner_tid }`**:
1. **Intra-thread O(1) check (zero locks)**:
   - If `owner_tid == T.tid`: `U_target` is already on `T`'s own `active_stack`! Immediate cycle detected (no mutex touched).
2. **Cross-thread cycle check (under `Fcu::wait_graph.lock()`, ~20 ns)**:
   - **Critical race re-check**: Re-verify `slot.state.load(Ordering::Acquire)` is still `InProgress { owner_tid }` with the same generation! This guards against the race where `owner_tid` finished `U_target` (or transitioned to another unit) between `T`'s initial unlocked load and acquiring `wait_graph`. If `slot.state` is no longer `InProgress { owner_tid }`, unlock `wait_graph` and retry the fast path!
   - Walk the `waiting_on` chain starting from `cur = owner_tid` (at most `N <= 128` steps, touching 1–2 cache lines!):
     ```rust
     let mut cur = owner_tid;
     let mut chain: SmallVec<[AnalUnit; 8]> = SmallVec::new();
     chain.push(u_target);
     while let Some(edge) = wg.waiting_on[cur.0 as usize] {
         chain.push(edge.target_unit);
         if edge.target_owner == self.tid {
             // CYCLE FOUND: T -> U_target (owned by owner_tid) -> ... -> U_cycle (owned by T)
             return CycleDetected(chain);
         }
         cur = edge.target_owner;
     }
     ```
   - If **no cycle**: record `wg.waiting_on[T.tid] = Some(WaitEdge { target_owner: owner_tid, target_unit: u_target, requester_unit: u_req })`, release `wait_graph` mutex, and enter the cooperative steal/park loop (§4.4). Clear `wg.waiting_on[T.tid] = None` (under `wait_graph.lock()`) as soon as `u_target` finishes!
   - If **cycle found**:
     - Do **NOT** park (deadlock is provably impossible!).
     - **Deterministic Cycle Canonicalization**:
       - Extract the closed cycle set `C = [u_0, u_1, ..., u_{k-1}]` from `chain` + `T`'s local stack.
       - Rotate `C` so that `u_min = min(C)` (under `AnalUnit`'s deterministic `Ord` ordering) is first, yielding a **100% schedule-independent canonical cycle sequence**.
       - Emit the cycle diagnostic attached to `u_min` (deduplicated via `DiagnosticStore::record_cycle_once(u_min, canonical_cycle)` so even if both threads detect the cycle simultaneously, the exact same single diagnostic is emitted!).
       - Return `Err(ElabError::Cycle { is_anchor: u_req == u_min })` to unwind cleanly (so canonical anchor `u_min` publishes `Tag::Failed(DiagId::CYCLE_SENTINEL)` while non-anchor cycle participants publish `Tag::TransitiveFail`).

#### Interleaved Multi-Thread Cycle Detection Walkthrough

Trace a 3-thread cycle (`ConstVal(A) -> ConstVal(B) -> ConstVal(C) -> ConstVal(A)`):

| Time | Thread 0 (`ConstVal(A)`) | Thread 1 (`ConstVal(B)`) | Thread 2 (`ConstVal(C)`) | `WaitGraph::waiting_on` |
|---:|---|---|---|---|
| t₁ | Claims `ConstVal(A)` | Claims `ConstVal(B)` | Claims `ConstVal(C)` | `[None, None, None]` |
| t₂ | Requests `ConstVal(B)` → sees `InProgress(tid=1)`. Locks `wait_graph`, walks `1 -> None` (no cycle), sets `waiting_on[0] = (1, B)`, unlocks, parks. | — | — | `[(1, B), None, None]` |
| t₃ | Parked | Requests `ConstVal(C)` → sees `InProgress(tid=2)`. Locks `wait_graph`, walks `2 -> None` (no cycle), sets `waiting_on[1] = (2, C)`, unlocks, parks. | — | `[(1, B), (2, C), None]` |
| t₄ | Parked | Parked | Requests `ConstVal(A)` → sees `InProgress(tid=0)`. Locks `wait_graph`, walks `0 -> 1 -> 2 == self.tid`! **Cycle `[A, B, C]` detected!** Does NOT park. | `[(1, B), (2, C), None]` |
| t₅ | Parked | Parked | Rotates `[A, B, C]` to start at `min(A, B, C) = A`, calls `record_cycle_once(A, [A, B, C])`, publishes `ConstVal(C) = TransitiveFail` (non-anchor), wakes Thread 1! | `[(1, B), (2, C), None]` |
| t₆ | Parked | Wakes up, observes `ConstVal(C) = TransitiveFail`, clears `waiting_on[1]`, publishes `ConstVal(B) = TransitiveFail` (non-anchor), wakes Thread 0! | Free to steal next unit | `[(1, B), None, None]` |
| t₇ | Wakes up, observes `ConstVal(B) = TransitiveFail` and cycle anchor `A == u_min`, clears `waiting_on[0]`, publishes `ConstVal(A) = Failed(CYCLE_SENTINEL)`. | Free | Free | `[None, None, None]` |

**Why deadlock is mathematically impossible**: The single `wait_graph` mutex totally orders every insertion of an edge into `waiting_on`. For a cycle of k threads to form, there is always a unique *last* thread `T_last` that attempts to insert the closing edge. When `T_last` holds `wait_graph.lock()`, all `k - 1` preceding edges are already present in `waiting_on`, so `T_last` is **guaranteed** to observe the cycle, refuse to park, fail its own unit, and cascade wakeups around the ring!

#### Benign Recursion vs True Semantic Cycles

| Dependency Pattern | Cycle? | Handling |
|---|---|---|
| Recursive `fn f()` calling `f()` | **No** | `FnBody(f)` depends on `DeclSig(f)`, NOT `FnBody(f)` |
| Mutually recursive structs `struct A { b: *B }`, `struct B { a: *A }` | **No** | Pointer field layout does not require `NominalLayout(B)`, only `NominalHeader(B)` |
| Mutually recursive `const A = B + 1; const B = A + 1;` | **Yes** | `ConstVal(A) <-> ConstVal(B)` detected deterministically by `WaitGraph` |
| Infinite by-value struct `struct A { b: B }; struct B { a: A }` | **Yes** | `NominalLayout(A) <-> NominalLayout(B)` detected deterministically by `WaitGraph` |
| Mutually recursive `fn f()` ↔ `fn g()` during `FnVerify` (cleanup/memory-effect fixed-point) | **Benign SCC** | `AnalUnit::FnVerify` explicitly handles intra-SCC mutual recursion via local Tarjan SCC fixed-point ([04-downstream-no-package.md](04-downstream-no-package.md)), never treating mutual call-graph cycles as fatal errors |

#### Idiomatic Flurry Examples: Benign Recursion vs Rejected Cycles

```flurry
-- VALID (No Cycle): Recursive function & mutually recursive pointer structs
--   FnBody(factorial) -> DeclSig(factorial)   [acyclic!]
--   NominalLayout(NodeA) -> NominalHeader(NodeB) (pointer size is target-known) [acyclic!]

fn factorial(n: u64) -> u64 {
    if n <= 1 {
        1
    } else {
        n * factorial(n - 1)
    }
}

struct NodeA {
    value: u32,
    next: ?*NodeB,
}

struct NodeB {
    tag: u8,
    back: ?*NodeA,
}
```

```flurry
-- VALID (Benign SCC in FnVerify, No Elaboration Cycle):
--   FnBody(is_even) -> DeclSig(is_odd)
--   FnBody(is_odd)  -> DeclSig(is_even)
--   FnVerify({is_even, is_odd}) solved jointly via local Tarjan SCC fixed-point.

fn is_even(n: u32) -> bool {
    if n == 0 { true } else { is_odd(n - 1) }
}

fn is_odd(n: u32) -> bool {
    if n == 0 { false } else { is_even(n - 1) }
}
```

```flurry
-- REJECTED (True Semantic Cycles — detected deterministically by WaitGraph):

-- 1. Cyclic compile-time constants: ConstVal(A) <-> ConstVal(B)
--    Canonical diagnostic anchored on min(ConstVal(A), ConstVal(B)).
const A: u32 = B + 1;
const B: u32 = A + 1;

-- 2. Infinite-size by-value structs: NominalLayout(BadA) <-> NominalLayout(BadB)
--    Canonical diagnostic anchored on min(NominalLayout(BadA), NominalLayout(BadB)).
struct BadA {
    b: BadB,
}

struct BadB {
    a: BadA,
}
```

---

### 4.4 Work-Stealing & LPT Threadpool Integration (Zero Core Stalls)

Blocking an OS worker thread on a `Condvar` whenever it hits another thread's `InProgress` unit creates **thread starvation** (e.g., 8 workers all waiting on 1 slow `ConstVal` or `ImplBucket` while 400 independent `FnBody` units sit idle in the queue).

#### Cooperative Work-Stealing Wait Loop

`Fcu::scheduler` uses a **global LPT injector queue** plus **per-thread Chase-Lev work-stealing deques** (e.g., `crossbeam-deque`):

1. **Root Enqueue in LPT Order**:
   - At the start of body checking (`luna check` / `luna build` / `luna test`), all root units (`FnBody`, `ComptimeBlock`, `FnVerify`) are scored with the bounded HIR expression weight estimator (`hir_body_weight`, capped at 2,048 visited nodes, proven in `parallel.rs:1210`) and pushed into the global injector sorted **descending by weight (Longest Processing Time first)**.
   - Heavy functions (e.g., `json_kit/src/dom.fl` parser, `std` formatting/sorting generics) launch immediately at `t = 0` on distinct cores, eliminating tail-latency stragglers!
   - Why cap `hir_body_weight` at 2,048 nodes? Estimating weights must take microseconds total across the entire package; any function exceeding 2,048 HIR nodes is already guaranteed to be a top-tier heavy task that belongs at the front of the LPT queue.
2. **Cooperative Stealing While Waiting**:
   When Thread `T` waits on `u_target` (`InProgress { owner_tid }`):
   ```rust
   while decode_tag(slot.state.load(Ordering::Acquire)) == Tag::InProgress {
       if self.steal_depth < MAX_STEAL_NESTING { // MAX_STEAL_NESTING = 8
           if let Some(stolen_unit) = self.try_steal_ready_unit() {
               // Temporarily clear waiting_on edge while running independent stolen work
               // (prevents false cycle reports between unrelated units!).
               let saved_edge = self.clear_wait_edge();
               self.steal_depth += 1;
               let _ = self.drive_unit(stolen_unit);
               self.steal_depth -= 1;
               // Re-check target and re-validate WaitGraph before looping!
               if decode_tag(slot.state.load(Ordering::Acquire)) != Tag::InProgress {
                   break;
               }
               self.reinstall_wait_edge_or_cycle(saved_edge)?;
               continue;
           }
       }
       // No stealable work (or steal_depth cap reached): park on slot's WaitNode
       // using futex/parking_lot until owner_tid transitions slot out of InProgress!
       slot.park_until_done(expected_state);
   }
   ```

#### Soundness Proof of Root-Only Cooperative Stealing

Why is clearing `waiting_on` around `stolen_unit` 100% sound (neither missing real deadlocks nor fabricating false cycles)?

1. **No False Cycles**: While `T` runs `stolen_unit`, `T` is actively making forward progress rather than blocked on `u_target`. Clearing `waiting_on[T.tid]` prevents another thread waiting on a unit owned by `T` from falsely blaming `u_target` as part of a cycle.
2. **No Missed Deadlocks**:
   - `try_steal_ready_unit()` ONLY steals root `FnBody` / `FnVerify` / `CodegenUnit` work items (Stratum 2 / Stratum 3 in §4.1) that **no Stratum 0 header/const/impl unit can ever depend on**!
   - Furthermore, `T`'s `active_stack` (and `WaitGraph::active_units`) retains `T`'s paused outer unit(s). If `stolen_unit` itself queries a unit currently paused on `T`'s own `active_stack`, `T` detects `owner_tid == T.tid` immediately on the intra-thread check; if `stolen_unit` queries `u_target` again, `reinstall_wait_edge_or_cycle` runs full `WaitGraph` validation before parking!
   - Because `steal_depth` is strictly bounded by `MAX_STEAL_NESTING = 8`, stack consumption is strictly bounded even under extreme contention, and once `stolen_unit` finishes, `T` either finds `u_target` already `Done` (zero futex syscall!) or cleanly reinstalls its wait edge.
3. **Zero `DepGraph` Cross-Contamination**: When `self.drive_unit(stolen_unit)` executes, it saves and replaces `(self.active_unit, self.dep_sink)` on the stack (§2.3). Edges observed while executing `stolen_unit` flush solely to `DepGraph[stolen_unit]`, never leaking into `T`'s paused outer unit.

#### Timeline Comparison: Blocking vs. Cooperative Stealing

```text
Naive Blocking (Core Starvation):
  Core 0: [ImplBucket(Fmt, Str) ██████████████] [FnBody(f1) ██] [FnBody(f2) ██]
  Core 1: [FnBody(a) █] ──(blocked on ImplBucket)── [idle ░░░░░░░░░░] [FnBody(a) ██]
  Core 2: [FnBody(b) █] ──(blocked on ImplBucket)── [idle ░░░░░░░░░░] [FnBody(b) ██]
  Core 3: [FnBody(c) █] ──(blocked on ImplBucket)── [idle ░░░░░░░░░░] [FnBody(c) ██]

FCU Cooperative Work-Stealing:
  Core 0: [ImplBucket(Fmt, Str) ██████████████] [FnBody(f9) ██]
  Core 1: [FnBody(a) █] [steal FnBody(f1) ████] [steal FnBody(f2) ████] [resume a ██]
  Core 2: [FnBody(b) █] [steal FnBody(f3) ████] [steal FnBody(f4) ████] [resume b ██]
  Core 3: [FnBody(c) █] [steal FnBody(f5) ████] [steal FnBody(f6) ████] [resume c ██]
```

On cold builds where many functions first hit a shared sysroot `ImplBucket` or `ConstVal`, cooperative stealing keeps all 8–16 cores at near-100% utilization with zero wasted futex round-trips.

#### 4.4.1 `hir_body_weight` Scoring & Chase-Lev Queue Dynamics

The LPT (Longest Processing Time first) root scheduler combines three lightweight policies to prevent tail latency without adding scheduling overhead:

1. **Bounded `hir_body_weight` Estimation (Cap = 2,048 HIR Nodes)**:
   - Before dispatching root `FnBody` units, a linear pre-order walk over each function's immutable `FileHir` body counts expression/statement/pattern nodes, adding small weight multipliers for `match` expressions (which invoke exhaustiveness/decision-tree planning), generic/open calls (which trigger trait/open resolution), and embedded `comptime` blocks.
   - As soon as the counter reaches `2,048`, the walk short-circuits and returns `2,048`. Total scoring time across all functions in `complex/flurry` is `< 0.5 ms`.
2. **Global LPT Injector + Per-Thread LIFO/FIFO Chase-Lev Deques**:
   - Root units are sorted descending by weight and pushed into the global FIFO injector so the heaviest functions are claimed first by idle worker threads at `t = 0`.
   - When a worker finishes `FnBody(f)`, it pushes `FnVerify(f)` onto the **bottom** of its own local Chase-Lev deque and immediately pops LIFO—running `FnVerify(f)` on the exact same core while `BodyIr(f)` sits warm in L2 cache!
   - Meanwhile, idle or waiting workers steal from the **top** (FIFO end) of busy peers' deques or the global injector, grabbing older independent work items without disrupting the victim's hot L2 cache working set.
3. **Backpressure Coupling with `BodyIrBudget`**:
   - In `luna build` / `luna test`, if `BodyIrStore::live_bytes` exceeds 75% of the `64 MiB` ceiling, `try_steal_ready_unit()` prefers stealing ready `FnVerify` and `CodegenUnit` tasks (which *consume and release* `BodyIr` memory) ahead of new `FnBody` tasks (which *allocate* `BodyIr` memory).

---

### 4.5 Determinism Guarantees & Zero-Divergence `threads=1` vs `threads=N` Invariant

A parallel compiler that produces different diagnostics, different symbol orders, or different IR across runs is a continuous source of flaky tests and unreproducible builds. Every potential source of schedule-dependent non-determinism is eliminated by construction:

| Potential Non-Determinism Source | Old `Checker` + `parallel.rs` Workaround | New `Fcu` Structural Guarantee |
|---|---|---|
| Source declaration IDs | `OwnerId` from merged `hir::Package` | Deterministic pre-assigned `DeclId(u32)` ordered by `(topo PackageId, sorted FilePath, item source order)` before parallel phase |
| Generated / open-fn instance IDs | Worker-local `next` counter + `IdRemapper` + sequential merge | Content-addressed `OpenInstanceTable::get_or_intern(Hole-canonical OpenInstanceKey)` — **same key always yields same logical instance** |
| Synthesized `BuildStruct` / `BuildEnum` / `BuildNewtype` IDs | Global `DefinitionIdentities` counter (`mutated_global_world` fallback!) | Deterministic key `(parent_anal_unit, unit_local_seq)` — single-flight owner guarantees identical `local_seq` across any thread count |
| Temporary local IDs | Global `next_temporary_binding: u32` + `temp_shift` | Strictly unit-local `UnitElab::next_temp_local: u32` starting at `0` for every `AnalUnit` |
| Expansion provenance ranges | Global `Vec<ExpansionSource>` + `exp_shift` | Strictly unit-local `BodyIr::expansion_sources` |
| Global runtime origins (`&STATIC`, `&CONST`) | Global `next_runtime_id: u32` + `rt_remap` | Content-addressed `Fcu::runtime_origins` keyed by `GlobalRuntimeOrigin` |
| Diagnostic & warning order | Sequential merge order of `WorkerDelta::warnings` | Per-`AnalUnit` `DiagnosticStore` (modeled on Zig `Compilation.zig:4017-4056`); collected & sorted deterministically at report time by `(FileId, byte_start, byte_end, severity, AnalUnit, msg)` |
| Interned `TermId` numeric values | Thread-dependent `(tid << shift) \| local_idx` | `TermId` raw integer values are never serialized directly, never hashed into semantic fingerprints (`HirItemHash` / `.flimg` hashes use structural content hashes / `StableDefHash128`), and never used as map sort keys for codegen/diagnostics! |
| `threads=1` vs `threads=N` branch divergence | `if worker_count > 1 { parallel_check... } else { sequential... }` | **ZERO `if parallel` branches!** `threads=1` runs the exact same `Fcu` + `PerThread(tid=0)` + `UnitElab` + `UnitTable` code path as `threads=N` |

#### Strict `TermId` Non-Leakage Rules

Because `SemanticPool` assigns thread-sharded numeric IDs `(tid << shift) | local_idx` for lock-free concurrent interning ([01-semantic-pool.md](01-semantic-pool.md)), the raw integer bits of `TermId` depend on which worker thread interned a type first. To guarantee 100% schedule invariance, the following four rules are enforced throughout `luna`:

1. **Allowed uses of raw `TermId` bits**: O(1) equality comparison (`a == b`), in-memory `FxHashMap<TermId, _>` lookups whose iteration order is never observed by output, and direct indexing into `SemanticPool` slabs.
2. **Forbidden uses of raw `TermId` bits**:
   - **Never** feed `term_id.0` into `dependee_fingerprints` (Early-Cutoff hashes must hash the canonical structural content / `StableDefHash128` of the `Term`, not its numeric pool index!).
   - **Never** sort diagnostics, LLVM symbols, CGU item lists, or `.flimg` tables by `TermId::cmp` (always sort by deterministic `DeclId`, `SymId` lexicographical string, or structural key).
   - **Never** write raw `TermId` integers to `.flimg` without re-indexing into the package's deterministic local/import pool table ([04-downstream-no-package.md](04-downstream-no-package.md)).
   - **Never** expose `TermId` numeric bits to Flurry comptime reflection (`meta.type_id` uses canonical structural hashes, never pool slot numbers).

#### Formal Equivalence Invariant

> For any input source tree S and any thread counts `N₁ = 1, N₂ ≥ 2`:
> 1. The set of diagnostics and warnings emitted (including exact order, spans, and notes) is **bit-identical**.
> 2. The set of elaborated `DeclId`s, `OpenInstanceKey`s, `FnVerificationSummary`s, and emitted LLVM IR / `.flimg` payloads is **semantically and structurally identical**.

**Verification Requirement**: Continuous integration tests every major suite (including `complex/flurry` and negative diagnostic suites) with `luna check -j 1` vs `luna check -j 8` (and randomized LPT jitter in stress tests) asserting byte-for-byte identical diagnostic output and identical `.flimg` content hashes.

---

### 4.6 Complete 24-Variant `AnalUnit` Wiring & Invalidation Matrix

Every one of the 24 `AnalUnitKind` variants has a single authoritative producer, a single `Fcu` destination slab, and an explicit mapping to `DepGraph` dependees:

| # | `AnalUnitKind` | Payload Handle | Primary `Fcu` Destination | Produced `Dependee`(s) | Active In | Cycle Policy |
|---:|---|---|---|---|---|---|
| 0 | `PackageAttributes` | `PackageId` | `Fcu::packages[pkg]` / `decls.sigs` | `DeclSig` / package attrs | `check`, `build`, `test` | Fatal cycle (`WaitGraph`) |
| 1 | `ModuleExports` | `ModuleId` | `Fcu::modules.exports[mod]` | `ModuleExport`, `ModuleExportedTraits` | `check`, `build`, `test` | Fatal cycle (`WaitGraph`) |
| 2 | `DeclSig` | `DeclId` | `Fcu::decls.sigs[decl]` | `DeclSig(decl)` | `check`, `build`, `test` | Fatal cycle (`WaitGraph`) |
| 3 | `NominalHeader` | `DeclId` | `Fcu::decls.nominals[decl]` | `NominalHeader(decl)` | `check`, `build`, `test` | Fatal cycle (`WaitGraph`) |
| 4 | `NominalLayout` | `DeclId` | `Fcu::decls.layouts[decl]` | `NominalLayout(decl)` | `check`, `build`, `test` | Fatal cycle (infinite by-value type) |
| 5 | `AliasDef` | `DeclId` | `Fcu::decls.aliases[decl]` | `AliasDef(decl)` | `check`, `build`, `test` | Fatal cycle (`WaitGraph`) |
| 6 | `TraitHeader` | `DeclId` | `Fcu::decls.traits[decl]` | `TraitHeader(decl)` | `check`, `build`, `test` | Fatal cycle (cyclic supertrait) |
| 7 | `TraitAssoc` | `DeclId` | `Fcu::decls.assoc_recipes[decl]` | `TraitAssoc(decl)` | `check`, `build`, `test` | Fatal cycle (`WaitGraph`) |
| 8 | `ImplHeader` | `DeclId` | `Fcu::decls.impls[decl]` | Via owning `ImplBucket` | `check`, `build`, `test` | Fatal cycle (`WaitGraph`) |
| 9 | `ImplBucket` | `BucketId` | `Fcu::impl_index` | `ImplSet`, `BlanketImplSet` | `check`, `build`, `test` | Fatal cycle (`WaitGraph`) |
| 10 | `ConstVal` | `DeclId` | `Fcu::decls.consts[decl]` | `ConstVal(decl)` | `check`, `build`, `test` | Fatal cycle (cyclic `const`) |
| 11 | `StaticDecl` | `DeclId` | `Fcu::decls.statics[decl]` | `StaticDecl(decl)` | `check`, `build`, `test` | Fatal cycle (`WaitGraph`) |
| 12 | `FnDefault` | `DefaultSlotId` | `Fcu::decls.sigs[decl].defaults` | `DeclSig(decl)` | `check`, `build`, `test` | Fatal cycle (forward/cyclic default) |
| 13 | `TypeDefault` | `DefaultSlotId` | `Fcu::decls.sigs[decl].defaults` | `DeclSig(decl)` / `NominalHeader` | `check`, `build`, `test` | Fatal cycle (`WaitGraph`) |
| 14 | `FieldDefault` | `DefaultSlotId` | `Fcu::decls.nominals[decl]` | `NominalHeader(decl)` | `check`, `build`, `test` | Fatal cycle (`WaitGraph`) |
| 15 | `OpenDef` | `DeclId` | `Fcu::decls.open_defs[decl]` | `OpenCandidates(decl)` | `check`, `build`, `test` | Fatal cycle (`WaitGraph`) |
| 16 | `CodeGenerator` | `DeclId` | `Fcu::decls.generators[decl]` | `DeclSig` / generator template | `check`, `build`, `test` | Fatal cycle (`WaitGraph`) |
| 17 | `PatternGenerator` | `DeclId` | `Fcu::decls.generators[decl]` | `DeclSig` / pattern template | `check`, `build`, `test` | Fatal cycle (`WaitGraph`) |
| 18 | `DataConsumer` | `DeclId` | `Fcu::decls.generators[decl]` | `DeclSig` / consumer template | `check`, `build`, `test` | Fatal cycle (`WaitGraph`) |
| 19 | `ComptimeBlock` | `DeclId` | `Fcu::diags` / side publications | Block-owned synth items | `check`, `build`, `test` | Fatal cycle (`WaitGraph`) |
| 20 | `FnBody` | `DeclId` | `Fcu::body_ir_store` + `decls.bodies` | None for opaque; `SrcBodyHash` for transparent | `check`, `build`, `test` | Acyclic (calls depend on `DeclSig`) |
| 21 | `OpenInstance` | `OpenInstanceId` | `Fcu::body_ir_store` + `open_instances` | Instance `BodyIr` / `FnSummary` | `check`, `build`, `test` | Depth-bounded (`open_instantiation_depth`) |
| 22 | `FnVerify` | `VerifyKey` | `Fcu::decls.verify_summaries` | `FnSummary(decl)` | `check`, `build`, `test` | Benign mutual-recursion Tarjan SCC |
| 23 | `CodegenUnit` | `CguId` | `.o` / `.flbc` / `.flimg` output | Artifact output (leaf) | `build`, `test` | Acyclic (leaf sink) |

---

## 5. Zig-Style Pooled `DepGraph` & Incremental Early-Cutoff

### 5.1 Complete `Dependee` Taxonomy

Combining Zig's `InternPool.Dependee` with Flurry's five-stage incremental funnel ([incremental-architecture.md](../incremental-architecture.md)) and `compiler/query/src/push_pull.rs::SlotKey`:

```rust
/// Every fine-grained observable semantic fact an `AnalUnit` can depend on.
/// All variants are Copy, 12–16 bytes, zero heap Strings (all names are SymId(u32)).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Dependee {
    /// Stage 4/5 AST/HIR hash of an item's header (signature, visibility, clauses, fields).
    /// Unchanged when only whitespace, comments, byte offsets, or function bodies change!
    SrcHeaderHash(DeclId),
    /// Stage 4/5 AST/HIR hash of an item's body.
    /// Subscribed ONLY by `FnBody(decl)` itself, transparent bodies (`comptime fn`,
    /// `inline fn`, `quote fn`, generic bodies), or private inferred functions.
    SrcBodyHash(DeclId),

    /// Elaborated signature, clauses, capabilities, defaults, and contracts of a decl.
    DeclSig(DeclId),
    /// Elaborated struct/enum/newtype field & variant types and attributes.
    NominalHeader(DeclId),
    /// Computed size, alignment, field offsets, and bit-packed validity of a nominal type.
    NominalLayout(DeclId),
    /// Evaluated compile-time constant value (`TermId`).
    ConstVal(DeclId),
    /// Evaluated static declaration type & attributes.
    StaticDecl(DeclId),
    /// Elaborated type alias contract and scope.
    AliasDef(DeclId),
    /// Elaborated trait header, member list, and declaration kind.
    TraitHeader(DeclId),
    /// Elaborated associated type equation / const initializer.
    TraitAssoc(DeclId),

    /// Sharded anonymous impl bucket `(TraitDeclId, TypeHeadKey)`.
    /// Editing an impl method body does NOT invalidate this dependee!
    ImplSet { trait_id: DeclId, head: TypeHeadKey },
    /// Blanket impl list for a trait (`BlanketList(TraitID)`).
    BlanketImplSet(DeclId),
    /// Sharded inherent method/const bucket `(TypeHeadKey, method_name: SymId)`.
    InherentSet { head: TypeHeadKey, name: SymId },

    /// Immutable `FnVerificationSummary` certificate of a callee (memory effects,
    /// reachability, outcomes, drop requirements, safety level).
    /// Enables FnVerify Early-Cutoff when a callee body edit preserves its summary!
    FnSummary(DeclId),

    /// Point-to-point export slot `ExportSlot(Module, Name)` — ALSO covers negative
    /// dependencies (`None` for `use M.*`)! Adding an unrelated symbol `bar` to `M`
    /// only dirties `ModuleExport(M, "bar")`, never `ModuleExport(M, "foo")`.
    ModuleExport { module: ModuleId, name: SymId },
    /// Isolated set of exported traits in a module (for dot-method lookup).
    ModuleExportedTraits(ModuleId),

    /// Single tracked `build.*` config key read by a package.
    BuildConfigKey { pkg: PackageId, key: SymId },
    /// Open function candidate set within its non-root module subtree.
    OpenCandidates(DeclId),
    /// Constructive macro implementation + transitive closure hash.
    MacroClosure(DeclId),
}
```

#### Producer, Consumer & Early-Cutoff Fingerprint Matrix (All 19 `Dependee` Variants)

| # | `Dependee` Variant | Producer Stage / `AnalUnit` | Typical Subscribing `AnalUnit`s | Canonical Fingerprint Hashed (Zero Raw `TermId`s!) | Edits That Leave This `Dependee` Unchanged |
|---:|---|---|---|---|---|
| 1 | `SrcHeaderHash(d)` | Stage 4/5 `FileHir` lowering | `DeclSig(d)`, `NominalHeader(d)`, `TraitHeader(d)`, `ImplHeader(d)`, `AliasDef(d)`, `OpenDef(d)` | Span-free AST/HIR hash of item header | Whitespace, comments, line shifts, function body edits |
| 2 | `SrcBodyHash(d)` | Stage 4/5 `FileHir` lowering | `FnBody(d)` itself; callers ONLY if `d` is transparent (`comptime`/`inline`/`quote`/generic/inferred) | Span-free AST/HIR hash of item body | Edits to other items in the same file; whitespace/comments |
| 3 | `DeclSig(d)` | `AnalUnit::DeclSig(d)` | Every caller's `FnBody`, `DeclSig`, `ImplHeader`, `FnVerify` | Structural hash of `DeclSigData` (sig, clauses, capabilities, contracts, defaults) | Body edits of `d`; reformatting signature with identical resolved types |
| 4 | `NominalHeader(d)` | `AnalUnit::NominalHeader(d)` | `DeclSig`, `NominalLayout(d)`, `FnBody` accessing fields/variants | Structural hash of telescope, field/variant names, types, repr attrs | Unrelated `impl` methods on `d`; edits inside functions using `d` |
| 5 | `NominalLayout(d)` | `AnalUnit::NominalLayout(d)` | `ConstVal` (`size_of`/`align_of`), `CodegenUnit`, packed-field `FnBody` | Concrete/parametric size, align, field offsets, bit-packed status | Renaming private fields without changing types/order; changing comments |
| 6 | `ConstVal(d)` | `AnalUnit::ConstVal(d)` | Dependent types, array sizes, `const` consumers, `FnBody` | Canonical structural hash of `{ ty, val }` | Refactoring `const` initializer expression to compute the same value! |
| 7 | `StaticDecl(d)` | `AnalUnit::StaticDecl(d)` | `FnBody` taking `&STATIC`, `CodegenUnit` | Canonical structural hash of `{ ty, is_mut, volatile }` | Changing static initializer value when type/mutability/volatility unchanged (for type-checkers) |
| 8 | `AliasDef(d)` | `AnalUnit::AliasDef(d)` | Any unit referencing alias `d` | Structural hash of `AliasContract`, `scope`, `type_views`, `is_abstract` | Rewriting RHS to a different syntax that elaborates to the same contract |
| 9 | `TraitHeader(d)` | `AnalUnit::TraitHeader(d)` | `ImplHeader`, `DeclSig` with `:- d`, `ImplBucket` | Structural hash of self param, type params, member list, phases, supertraits | Editing default method *body* inside `trait d` |
| 10 | `TraitAssoc(d)` | `AnalUnit::TraitAssoc(d)` | Associated projection `T.as(Trait).Assoc` consumers | Structural hash of associated type equation / const recipe | Editing sibling methods in the same `impl` |
| 11 | `ImplSet { trait_id, head }` | `AnalUnit::ImplBucket` | Trait-resolution sites for `(trait_id, head)` | Sorted structural list of matching anonymous impl headers in bucket | Editing any impl method body; adding impls for a different `TypeHeadKey` |
| 12 | `BlanketImplSet(trait_id)` | `AnalUnit::ImplBucket` | Trait-resolution sites for `trait_id` | Sorted structural list of blanket impl headers for `trait_id` | Adding non-blanket concrete impls; editing blanket method bodies |
| 13 | `InherentSet { head, name }` | `FrozenInherentIndex` | Dot-method call `x.name(...)` on `head` | Structural list of inherent `DeclId` headers for `(head, name)` | Adding/editing a differently named method `x.other(...)` on the same `head`! |
| 14 | `FnSummary(d)` | `AnalUnit::FnVerify(d)` | Caller's `AnalUnit::FnVerify(caller)` | BLAKE3/XXH3 hash of 80B `FnVerificationSummary` + `ExtraSlice`s | Any body edit to `d` preserving memory effects, outcomes, reachability, drops, and safety! |
| 15 | `ModuleExport { module, name }` | `AnalUnit::ModuleExports(module)` | Name resolution sites importing or referencing `module.name` (including negative `None`!) | `Option<StableDeclId>` bound to `(module, name)` | Adding/removing/editing ANY other export `module.other_name`! |
| 16 | `ModuleExportedTraits(module)` | `AnalUnit::ModuleExports(module)` | Dot-method lookup when `use module.*` is in scope | Sorted list of exported trait `DeclId`s in `module` | Adding/removing non-trait functions, structs, or constants in `module`! |
| 17 | `BuildConfigKey { pkg, key }` | `Fcu::build_config` | `comptime` / `inline when` branches inspecting `build.<key>` | Serialized value of `build.<key>` for `pkg` | Changing any unread `build.<other_key>` |
| 18 | `OpenCandidates(d)` | `AnalUnit::OpenDef(d)` | Open call dispatch sites targeting open family `d` | Sorted list of candidate open arms in `d`'s non-root subtree | Editing bodies of non-transparent arms; edits outside `d`'s subtree |
| 19 | `MacroClosure(d)` | Stage 3–4 macro engine | Files invoking constructive macro `d` | Combined hash of macro `d` + transitive helper closure | Editing unrelated workspace modules not reachable from macro `d` |

#### Idiomatic Flurry Examples of Fine-Grained `Dependee` Precision

##### Example 1: Negative Dependency Isolation Under `use M.*`

```flurry
-- File: src/math_util.fl (Module `math_util`)
pub fn clamp(x: i32, lo: i32, hi: i32) -> i32 {
    if x < lo { lo } else if x > hi { hi } else { x }
}

-- File: src/caller.fl
use .math_util.*;

fn helper(v: i32) -> i32 {
    v + 1
}

fn run(x: i32) -> i32 {
    -- Name resolution for `helper` checks local scope AND `math_util` wildcard:
    -- Records:
    --   1. ModuleExport { module: math_util, name: "clamp" }  -> Some(DeclId(clamp))
    --   2. ModuleExport { module: math_util, name: "helper" } -> None  (NEGATIVE dependency!)
    clamp(helper(x), 0, 100)
}
```

- **Edit 1 (No Invalidation)**: Developer adds `pub fn lerp(a: f64, b: f64, t: f64) -> f64` to `src/math_util.fl`.
  - Stage 4/5 updates ONLY `ModuleExport { math_util, "lerp" }` (`None -> Some`).
  - Neither `ModuleExport { math_util, "clamp" }` nor `ModuleExport { math_util, "helper" }` changed!
  - `FnBody(run)` remains **`Clean (0b00)`** — zero re-elaboration!
- **Edit 2 (Exact Invalidation)**: Developer adds `pub fn helper(v: i32) -> i32` to `src/math_util.fl`.
  - `ModuleExport { math_util, "helper" }` flips from `None` to `Some(DeclId(math_util.helper))`.
  - Because `FnBody(run)` recorded the negative dependency, `DepGraph` immediately invalidates `FnBody(run)` so shadowing/ambiguity diagnostics are recomputed soundly.

##### Example 2: `ConstVal` Early Cutoff vs Transparent `comptime fn`

```flurry
-- File: src/limits.fl
pure comptime fn compute_buckets(seed: usize) -> usize {
    -- Transparent comptime body: callers subscribe to SrcBodyHash(compute_buckets)
    (seed + 1) * 16
}

pub const BUCKET_COUNT: usize = compute_buckets(3); -- evaluates to 64

-- File: src/table.fl
use .limits.BUCKET_COUNT;

pub struct BucketTable {
    -- Subscribes to ConstVal(BUCKET_COUNT) dependee, NOT SrcBodyHash(compute_buckets)!
    slots: Array<u64, BUCKET_COUNT>,
}
```

If a developer refactors `compute_buckets(3)` into `1 << 6`:
- `AnalUnit::ConstVal(BUCKET_COUNT)` re-evaluates and produces the **same** canonical constant `64: usize`.
- `dependee_fingerprints[ConstVal(BUCKET_COUNT)]` is unchanged → **Early Cutoff fires!**
- `NominalHeader(BucketTable)` and `NominalLayout(BucketTable)` flip directly back to `Clean (0b00)` without re-checking a single field or downstream consumer of `BucketTable`.

---

### 5.2 Pooled Bidirectional `DepEntry` + `free_dep_entries`

Replacing `push_pull.rs`'s heap-heavy `BTreeMap<SlotKey, NodeEntry { deps: Vec<_>, users: BTreeSet<_> }>` (which allocates `String`s, `Vec`s, and `BTreeSet`s per node), `DepGraph` uses Zig's pooled doubly/singly-linked `DepEntry` slab (`InternPool.zig:1008-1041`):

```rust
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(transparent)]
pub struct DepEntryIdx(pub u32);

impl DepEntryIdx {
    pub const NONE: Self = Self(u32::MAX);
}

/// 16-byte pooled dependency edge linking one `depender: AnalUnit` to one `Dependee`.
/// Zero per-edge heap allocations; O(1) insertion and O(1) bulk removal on re-analysis!
#[derive(Clone, Copy)]
#[repr(C)]
pub struct DepEntry {
    /// Index of the depending AnalUnit (`u32::MAX` = sentinel head node for a Dependee list).
    pub depender: UnitSlotIdx,
    /// Doubly-linked list of ALL dependers watching the same `Dependee`
    /// (traversed during Push invalidation / Early-Cutoff propagation).
    pub next_depender: DepEntryIdx,
    pub prev_depender: DepEntryIdx,
    /// Singly-linked list of ALL `Dependee`s watched by the same `depender`
    /// (traversed to unlink all stale edges in O(deg) before re-analyzing `depender`).
    pub next_dependee: DepEntryIdx,
}
// Exact size: 16 bytes (4 entries per 64B cache line!).

pub struct DepGraph {
    /// Pooled edges + O(1) freelist (modeled directly on Zig `dep_entries` / `free_dep_entries`).
    inner: RwLock<DepGraphInner>,
    /// 2-bit compact status bitmap indexed by `UnitSlotIdx`:
    ///   0b00 = Clean
    ///   0b01 = MaybeDirty (PO: `po_deps > 0`)
    ///   0b10 = Computing  (in-flight this update)
    ///   0b11 = Verified   (verified or recomputed clean in current epoch)
    /// 256 AnalUnits per 64B cache line -> Push sweeps hit L1 cache!
    status_bits: AtomicBitMap2,
}

struct DepGraphInner {
    entries: Vec<DepEntry>,
    free_entries: Vec<DepEntryIdx>,

    /// Map from Dependee -> sentinel head DepEntryIdx in `entries` (sharded by Dependee tag
    /// just like Zig `src_hash_deps`, `nav_val_deps`, `namespace_name_deps`, etc.).
    dependee_heads: DependeeHeadTables,

    /// Dense array indexed by `UnitSlotIdx` -> first `DepEntryIdx` in `depender`'s `next_dependee` chain.
    first_dependency: Vec<DepEntryIdx>,

    /// Zig-style PO refcount tables for Push-Pull Early Cutoff:
    ///   `potentially_outdated[u] = count of upstream PO dependees of u`
    ///   `outdated[u]             = count of upstream PO dependees of definitely-outdated u`
    ///   `outdated_ready`         = queue of outdated units whose `po_deps == 0`
    potentially_outdated: FxHashMap<UnitSlotIdx, u32>,
    outdated: FxHashMap<UnitSlotIdx, u32>,
    outdated_ready: VecDeque<UnitSlotIdx>,

    /// Previous output fingerprints per Dependee (64-bit XXH3 / 128-bit BLAKE3) for Early Cutoff.
    dependee_fingerprints: FxHashMap<Dependee, u128>,
}
```

#### Orthogonal Linked-List Topology in `DepGraphInner::entries`

Every `DepEntry` participates simultaneously in **two orthogonal linked lists** inside a single contiguous `Vec<DepEntry>` slab:
- **Horizontal axis (doubly-linked, sentinel-headed)**: connects every `depender` watching the *same* `Dependee`. Used during Push invalidation and Early-Cutoff propagation to iterate all consumers of a changed fact.
- **Vertical axis (singly-linked, head in `first_dependency[unit]`)**: connects every `Dependee` watched by the *same* `depender`. Used when `depender` is re-analyzed to unlink and recycle all of its previous edges in `O(out-degree)` with zero heap frees.

```text
dependee_heads[DeclSig(foo)] ──► [Sentinel H1] ◄──► [E10: FnBody(a)] ◄──► [E14: FnBody(b)] ──► NONE
                                                           │
                                                           │ next_dependee (vertical)
                                                           ▼
dependee_heads[ConstVal(K)]  ──► [Sentinel H2] ◄──► [E11: FnBody(a)] ──► NONE
                                                           │
                                                           ▼
                                                          NONE

first_dependency[FnBody(a)] ──► E10 ──► E11 ──► NONE
```

#### Exact O(deg) Unlink & Recycle Protocol (`flush_unit_deps`)

When `AnalUnit` U finishes re-analysis with newly observed dependees `new_deps: &FxHashSet<Dependee>`:

1. **Unlink old edges in `O(old_deg)` (branch-free doubly-linked unlink thanks to sentinel head!)**:
   ```rust
   let mut cur = inner.first_dependency[u.0 as usize];
   inner.first_dependency[u.0 as usize] = DepEntryIdx::NONE;
   while cur != DepEntryIdx::NONE {
       let entry = inner.entries[cur.0 as usize];
       // Because every Dependee list begins with a permanent sentinel head node
       // (`depender == u32::MAX`), `entry.prev_depender` is ALWAYS valid (never NONE)!
       inner.entries[entry.prev_depender.0 as usize].next_depender = entry.next_depender;
       if entry.next_depender != DepEntryIdx::NONE {
           inner.entries[entry.next_depender.0 as usize].prev_depender = entry.prev_depender;
       }
       inner.free_entries.push(cur);
       cur = entry.next_dependee;
   }
   ```
2. **Splice new edges in `O(new_deg)`**:
   ```rust
   let mut vertical_head = DepEntryIdx::NONE;
   for &dependee in new_deps.iter() {
       let sentinel_idx = inner.get_or_create_sentinel(dependee);
       let idx = inner.alloc_entry(); // pop from `free_entries` or push to `entries`
       let old_first = inner.entries[sentinel_idx.0 as usize].next_depender;
       inner.entries[idx.0 as usize] = DepEntry {
           depender: u,
           next_depender: old_first,
           prev_depender: sentinel_idx,
           next_dependee: vertical_head,
       };
       inner.entries[sentinel_idx.0 as usize].next_depender = idx;
       if old_first != DepEntryIdx::NONE {
           inner.entries[old_first.0 as usize].prev_depender = idx;
       }
       vertical_head = idx;
   }
   inner.first_dependency[u.0 as usize] = vertical_head;
   ```

**Why this matters at scale**:
- **Zero per-edge `malloc`/`free`**: Re-analyzing a function that touches 40 dependees recycles 40 slots straight through `free_entries` with zero OS allocator calls.
- **Batch Flushing During Parallel Elaboration**: While a thread elaborates an `AnalUnit`, it never locks `DepGraph::inner` on every single `ensure_*` call! Instead, `UnitElab::dep_sink` collects unique `Dependee`s into a thread-local `FxHashSet<Dependee>` (just like Zig's `Sema.dependencies`). Only ONCE, when the `AnalUnit` finishes, does the thread acquire a short write lock on `DepGraph::inner` (~200–400 ns) to flush the batch.
- **Zero-Overhead Cold CLI Bypass**: In cold non-incremental CLI runs (`luna check --no-cache`), `DepGraph` edge recording can be bypassed with a single branch (`if fcu.deps.track_edges`), reducing cold-build overhead to zero!
- **L1-Resident Status Sweeps**: `AtomicBitMap2` packs 4 units per byte (**256 `AnalUnit`s per 64-byte cache line**). A workspace with 32,768 `AnalUnit`s fits its entire status bitmap in **8 KiB** — fitting wholly inside a single core's 32 KiB L1d cache!

---

### 5.3 Push-Pull + `potentially_outdated` Refcount Early-Cutoff Algorithm

Adapted directly from Zig's `Zcu.zig:3050–3277` (`markDependeeOutdated`, `markPoDependeeUpToDate`, `markTransitiveDependersPotentiallyOutdated`, `findOutdatedToAnalyze`) combined with [dod-and-parallelism.md](../dod-and-parallelism.md)'s 2-bit status bitmap, this algorithm guarantees **minimum necessary recomputation** while allowing **maximum parallel dispatch** of every unit whose upstream dependencies have already settled.

#### Invariants of the PO Refcount State Machine

At every point during an incremental update:
- Every `UnitSlotIdx` u is in **at most one** of four disjoint states:
  1. **Clean** (`status_bits[u] == 0b00`, absent from `potentially_outdated`, `outdated`, and `outdated_ready`): guaranteed up-to-date in the current epoch.
  2. **Potentially Outdated (`PO`)** (`status_bits[u] == 0b01`, present in `potentially_outdated` with `po_deps > 0`): at least one upstream dependee is currently dirty or PO, so u *might* need re-analysis, depending on whether those upstream dependees change fingerprints.
  3. **Definitely Outdated (`O`)**:
     - Waiting on upstream PO dependees (`present in outdated` with `po_deps > 0`): at least one upstream dependee has *already changed*, so u will definitely re-run, but we wait until its remaining upstream PO dependees finish so u never reads stale data or runs twice!
     - Ready (`present in outdated_ready`, `po_deps == 0`): all upstream dependencies are settled; u can be dispatched to worker threads immediately in parallel!
  4. **Verified** (`status_bits[u] == 0b11`): already re-analyzed (or verified clean) in the current epoch.

#### The Three Phases of an Incremental Update

1. **Stage 1–5 Input Diff → Push Phase (No Computation)**:
   - When a file is edited (e.g., 1 line inside `fn main()` in `complex/flurry`):
     - Stage 3–5 re-parses and re-lowers ONLY the changed item(s) in that file, producing `HeaderHirHash` and `BodyHirHash`.
     - If `HeaderHirHash` is unchanged and `fn main()` is opaque: ONLY `Dependee::SrcBodyHash(main)` is invalidated!
     - `mark_dependee_outdated(NotMarkedPo, SrcBodyHash(main))`:
       - Direct depender `FnBody(main)` moves to `outdated[FnBody(main)] = 0` and enters `outdated_ready` (status bit = `MaybeDirty`).
       - Transitive dependers (`FnVerify(main)`) enter `potentially_outdated` with `po_deps = 1` (status bit = `MaybeDirty`) via `mark_transitive_dependers_po`.
       - All 163 sysroot files and all other workspace modules remain **`Clean` (`0b00`)** — zero units touched!

   ```rust
   pub enum PoMarkState {
       /// The changed dependee was NOT previously marked PO (e.g., a root Stage 4/5 Src*Hash edit).
       NotMarkedPo,
       /// The changed dependee WAS previously marked PO (a downstream unit re-ran and changed fingerprint).
       MarkedPo,
   }

   fn mark_dependee_outdated(&mut self, state: PoMarkState, dependee: Dependee) {
       for depender in self.dependers_of(dependee) {
           if let Some(old_po) = self.potentially_outdated.remove(&depender) {
               // Promote PO -> Outdated. If `dependee` itself was counted in `old_po`, decrement by 1.
               let remaining = match state {
                   PoMarkState::NotMarkedPo => old_po,
                   PoMarkState::MarkedPo => old_po - 1,
               };
               if remaining == 0 {
                   self.outdated_ready.push_back(depender);
               } else {
                   self.outdated.insert(depender, remaining);
               }
           } else if let Some(cur_po) = self.outdated.get_mut(&depender) {
               if matches!(state, PoMarkState::MarkedPo) {
                   *cur_po -= 1;
                   if *cur_po == 0 {
                       self.outdated.remove(&depender);
                       self.outdated_ready.push_back(depender);
                   }
               }
           } else if self.status_bits.get(depender) == Status::Clean {
               // First time touching this unit: mark definitely outdated & propagate PO transitively.
               self.status_bits.set(depender, Status::MaybeDirty);
               self.outdated_ready.push_back(depender);
               self.mark_transitive_dependers_po(depender);
           }
       }
   }
   ```

2. **Pull + Early-Cutoff Phase (Parallel)**:
   - Worker threads pop units from `outdated_ready` (all guaranteed to have `po_deps == 0`, meaning all their upstream dependencies are already settled!).
   - Before dispatching a wave of `outdated_ready` units, the coordinator resets ONLY those units' `UnitSlot`s to `Unstarted` (incrementing the 53-bit generation counter) during the quiescent wave boundary.
   - After re-analyzing `unit` and computing its new output fingerprint `new_fp`:
     - **Case A — Fingerprint Unchanged (Early Cutoff!)**:
       - Call `mark_po_dependee_up_to_date(dependee)`:
         - For every depender `d` in `dependee`'s doubly-linked list:
           - If `d` is in `outdated`: decrement `outdated[d]`; if `0`, push `d` to `outdated_ready`.
           - If `d` is in `potentially_outdated`: decrement `po_deps`; if `po_deps` reaches `0`, remove `d` from `potentially_outdated`, set `status_bits[d] = Clean (0b00)`, and **recursively call `mark_po_dependee_up_to_date(d)`**!
       - Example: editing `fn helper()`'s body triggers `FnBody(helper)` → `FnVerify(helper)`. If `FnVerificationSummary(helper)` did not change, `mark_po_dependee_up_to_date(FnSummary(helper))` flips EVERY caller's `FnVerify(caller)` back to `Clean` in microseconds — **zero downstream re-verification!**
     - **Case B — Fingerprint Changed**:
       - Update `dependee_fingerprints[dependee] = new_fp`.
       - Call `mark_dependee_outdated(MarkedPo, dependee)`:
         - Every depender `d` in `potentially_outdated` is promoted to `outdated[d] = old_po_deps - 1` (and pushed to `outdated_ready` if `0`).
3. **Mutually Recursive Cycle Breaker (`find_outdated_to_analyze`)**:
   - If `outdated.is_empty()` and `outdated_ready.is_empty()`: any remaining entries in `potentially_outdated` form closed cycles with zero changed roots — clear `potentially_outdated`, reset their status bits to `Clean`, and finish!
   - If `outdated_ready` is non-empty: dispatch all ready units in parallel (LPT-ordered)!
   - If `outdated` is non-empty but `outdated_ready` is empty (mutually recursive declarations): select the unit in `outdated ∪ potentially_outdated` with the highest depender fanout (skipping `FnBody` and `ComptimeBlock`), promote it to ready, and analyze it to break the cycle.

#### 5.3.1 Reference Implementation of Early-Cutoff & Cycle-Breaker Passes

```rust
impl DepGraphInner {
    /// Called when `dependee`'s newly computed output fingerprint equals its previous
    /// fingerprint (Case A: Early Cutoff). Propagates cleanliness transitively without
    /// re-analyzing any downstream unit whose `po_deps` reaches 0!
    fn mark_po_dependee_up_to_date(
        &mut self,
        status_bits: &AtomicBitMap2,
        dependee: Dependee,
    ) {
        let mut worklist: SmallVec<[Dependee; 16]> = SmallVec::new();
        worklist.push(dependee);
        while let Some(dep) = worklist.pop() {
            for depender in self.dependers_of(dep) {
                if let Some(rem) = self.outdated.get_mut(&depender) {
                    debug_assert!(*rem > 0);
                    *rem -= 1;
                    if *rem == 0 {
                        self.outdated.remove(&depender);
                        self.outdated_ready.push_back(depender);
                    }
                } else if let Some(po) = self.potentially_outdated.get_mut(&depender) {
                    debug_assert!(*po > 0);
                    *po -= 1;
                    if *po == 0 {
                        self.potentially_outdated.remove(&depender);
                        status_bits.set(depender, Status::Clean);
                        // Early Cutoff cascades to all dependees produced by `depender`!
                        for produced in self.dependees_produced_by(depender) {
                            worklist.push(produced);
                        }
                    }
                }
            }
        }
    }

    /// Returns the next parallel wave of units ready to analyze, or `None` when
    /// the incremental update has converged.
    fn next_ready_wave(
        &mut self,
        status_bits: &AtomicBitMap2,
        unit_meta: &[AnalUnit],
    ) -> Option<Vec<UnitSlotIdx>> {
        if !self.outdated_ready.is_empty() {
            return Some(self.outdated_ready.drain(..).collect());
        }
        if self.outdated.is_empty() {
            // Any units still in `potentially_outdated` form closed cycles with zero
            // changed roots: sweep all of them cleanly back to `Clean (0b00)`.
            for (u, _) in self.potentially_outdated.drain() {
                status_bits.set(u, Status::Clean);
            }
            return None;
        }
        // Mutually recursive declarations: `outdated` is non-empty, `outdated_ready` is empty.
        // Pick the non-body unit in `outdated ∪ potentially_outdated` with highest depender fanout
        // so breaking the cycle unblocks the largest number of downstream units at once.
        let mut best: Option<(UnitSlotIdx, u32)> = None;
        for &u in self.outdated.keys().chain(self.potentially_outdated.keys()) {
            let kind = unit_meta[u.0 as usize].kind;
            if matches!(kind, AnalUnitKind::FnBody | AnalUnitKind::ComptimeBlock) {
                continue;
            }
            let fanout = self.total_depender_fanout(u);
            if best.map_or(true, |(_, best_f)| fanout > best_f) {
                best = Some((u, fanout));
            }
        }
        let chosen = best
            .map(|(u, _)| u)
            .unwrap_or_else(|| *self.outdated.keys().next().unwrap());
        self.outdated.remove(&chosen);
        self.potentially_outdated.remove(&chosen);
        Some(vec![chosen])
    }
}
```

#### Five Worked End-to-End Incremental Scenarios

##### Scenario 1: Leaf Opaque Function Body Edit (`<= 150 ms` Target)

Developer edits one line inside `fn main()` in `complex/flurry`:
1. Stage 3–5 re-lowers only `main`'s file into a new `Arc<FileHir>`. `SrcHeaderHash(main)` is unchanged; `SrcBodyHash(main)` changed.
2. Push marks `outdated_ready = [FnBody(main)]`, `potentially_outdated = { FnVerify(main): 1 }`. All other 2,000+ units stay `Clean (0b00)`.
3. Wave 1 runs `FnBody(main)` on 1 thread (reading upstream `DeclSig`s and `.flimg` buckets lock-free with zero recomputation).
4. Wave 2 runs `FnVerify(main)` immediately while `BodyIr(main)` is hot in L2 cache, then drops `BodyIr(main)`.
5. Total work: **2 `AnalUnit`s** out of the entire workspace + sysroot!

##### Scenario 2: Helper Body Edit with Early Cutoff at `FnSummary`

Suppose `fn helper(x: i32) -> i32` is called by 150 functions `caller_1 .. caller_150`. Developer optimizes `helper`'s internal arithmetic without changing its signature, errors, memory effects, or drop behavior:
1. Push invalidates `SrcBodyHash(helper)`:
   - `outdated_ready = [FnBody(helper)]`
   - `potentially_outdated = { FnVerify(helper): 1, FnVerify(caller_1): 1, ..., FnVerify(caller_150): 1 }`
   - Notice that `FnBody(caller_1 .. caller_150)` are **never even marked PO** because `helper` is opaque and callers' `FnBody` units subscribe only to `DeclSig(helper)`!
2. Wave 1 runs `FnBody(helper)` → produces new `BodyIr(helper)` → promotes `FnVerify(helper)` to `outdated_ready`.
3. Wave 2 runs `FnVerify(helper)` → computes new `FnVerificationSummary(helper)` → hashes to the **exact same 128-bit fingerprint** as before!
4. Case A fires `mark_po_dependee_up_to_date(FnSummary(helper))`: all 150 `FnVerify(caller_i)` decrement `po_deps: 1 -> 0` and flip directly back to `Clean (0b00)` in ~5 µs!
5. Total units re-analyzed: **2** (`FnBody(helper)` + `FnVerify(helper)`), instead of 152!

##### Scenario 3: Helper Body Edit That *Changes* `FnVerificationSummary`

Same 150 callers, but now developer modifies `helper` so it performs a newly tracked heap/reachability mutation that changes `FnVerificationSummary(helper)`:
1. Waves 1–2 run `FnBody(helper)` and `FnVerify(helper)`.
2. `new_fp != old_fp` → Case B fires `mark_dependee_outdated(MarkedPo, FnSummary(helper))`.
3. All 150 `FnVerify(caller_i)` transition from `potentially_outdated(1)` to `outdated_ready` (still `FnBody(caller_i)` stays `Clean`—only `FnVerify` runs!).
4. Wave 3 dispatches all 150 `FnVerify(caller_i)` in parallel across all cores!

##### Scenario 4: Struct Private Field Reorder vs Field Type Change

```flurry
struct PacketHeader {
    version: u8,
    flags: u8,
    length: u16,
}
```

- **Edit A (reorder `flags` and `version`, same types)**:
  - `NominalHeader(PacketHeader)` changes field order → `NominalLayout(PacketHeader)` recomputes field offsets (`version` offset `0 -> 1`, `flags` offset `1 -> 0`), while `size_of == 4` and `align_of == 2` stay unchanged.
  - Functions calling `h.version` re-lower offsets in `CodegenUnit`; `ConstVal`s reading only `size_of(PacketHeader)` cut off cleanly if size/align dependee is unchanged.
- **Edit B (add comment or edit an `impl PacketHeader` method body)**:
  - Neither `SrcHeaderHash(PacketHeader)`, `NominalHeader(PacketHeader)`, nor `NominalLayout(PacketHeader)` changes! Zero struct consumers are touched.

##### Scenario 5: Mutually Recursive Declarations & Cycle Breaker

Suppose `struct A { b: *B }` and `struct B { a: *A }` both live in `src/graph.fl`, and developer edits a field type on `A`:
1. `NominalHeader(A)` is marked `outdated_ready` (from `SrcHeaderHash(A)`).
2. `NominalHeader(B)` depends on `NominalHeader(A)` AND `NominalHeader(A)` depends on `NominalHeader(B)`, so both have mutual PO edges (`po_deps > 0`).
3. If `outdated_ready` drains while `outdated` still contains `{NominalHeader(A)}`, `find_outdated_to_analyze` selects the highest-fanout non-body unit in `outdated ∪ potentially_outdated` (`NominalHeader(A)`), promotes it to `outdated_ready`, re-analyzes it, and lets the PO refcounts drain cleanly to completion.
4. Conversely, if an edit touched an upstream dependency that cut off early before reaching the `{A, B}` cycle, `outdated` is empty while `potentially_outdated` still holds `{NominalHeader(A): 1, NominalHeader(B): 1}`; step 3 detects `outdated.is_empty()` and sweeps both back to `Clean (0b00)` with zero re-analysis!

---

### 5.4 CSR + High-Bit Single-Edge Inline Disk Snapshot

When persisting incremental state to disk (`.flimg` / workspace incremental cache, per [dod-and-parallelism.md](../dod-and-parallelism.md) §1.3), the live pooled `DepEntry` linked lists are compacted into a zero-copy **Compressed Sparse Row (CSR)** reverse-dependency section:

```rust
#[repr(C)]
pub struct CsrDepSnapshotHeader {
    pub dependee_count: u32,
    pub edge_count: u32,
    pub offsets_byte_offset: u32, // 4KB-aligned slice of [u32; dependee_count + 1]
    pub edges_byte_offset: u32,   // 4KB-aligned slice of [u32; edge_count]
    pub status_bits_offset: u32,  // 2-bit status bitmap slice
}
// High-bit single-edge inline optimization on `offsets[i]`:
//   If (offsets[i] & 0x8000_0000) != 0:
//     Dependee `i` has EXACTLY ONE depender, stored inline in `offsets[i] & 0x7FFF_FFFF`!
//     (Avoids secondary cache miss into `edges[]` for >70% of dependees!)
//   Else:
//     Dependers live in `edges[offsets[i] .. next_non_inline_offset]`.
```

#### Worked Binary Layout & Zero-Copy Decode Routine

Consider 4 dependees in a small module:
- Dependee `0` (`SrcBodyHash(main)`) has **1 depender**: `UnitSlotIdx(42)` → **inlined** as `0x8000_0000 | 42`!
- Dependee `1` (`DeclSig(helper)`) has **3 dependers**: `[UnitSlotIdx(10), UnitSlotIdx(11), UnitSlotIdx(42)]` → stored in `edges[0..3]`, `offsets[1] = 0`.
- Dependee `2` (`SrcBodyHash(helper)`) has **1 depender**: `UnitSlotIdx(7)` → **inlined** as `0x8000_0000 | 7`!
- Dependee `3` (`ConstVal(LIMIT)`) has **2 dependers**: `[UnitSlotIdx(5), UnitSlotIdx(10)]` → stored in `edges[3..5]`, `offsets[3] = 3`.
- Sentinel `offsets[4] = 5` (`edge_count`).

```text
offsets[0..5]:  [ 0x8000_002A,  0,  0x8000_0007,  3,  5 ]
                     ▲          │       ▲         │   │
                  inline(42)    │   inline(7)     │   └── end sentinel
                                ▼                 ▼
edges[0..5]:                 [ 10, 11, 42,       5, 10 ]
```

Exact decode routine on an `mmap`'d `.flimg` / workspace cache (zero heap allocations):

```rust
#[inline]
pub fn csr_dependers<'a>(
    offsets: &'a [u32],
    edges: &'a [u32],
    dependee_idx: usize,
    inline_buf: &'a mut [u32; 1],
) -> &'a [u32] {
    let raw = offsets[dependee_idx];
    if (raw & 0x8000_0000) != 0 {
        inline_buf[0] = raw & 0x7FFF_FFFF;
        return inline_buf;
    }
    let start = raw as usize;
    // Scan forward to the next non-inlined entry (or the final sentinel `offsets[dependee_count]`).
    // Because inlined entries do not consume slots in `edges[]`, the next non-inlined entry
    // holds the exact exclusive end offset!
    let mut k = dependee_idx + 1;
    while (offsets[k] & 0x8000_0000) != 0 {
        k += 1;
    }
    let end = offsets[k] as usize;
    &edges[start..end]
}
```

**Why the single-edge inline optimization pays off**: In real Flurry workspaces, over 70% of dependees (`SrcBodyHash(f)` for every opaque function, `NominalLayout` of private structs, `ModuleExport` of leaf helpers) have **exactly one** depender. Inlining that single `UnitSlotIdx` into `offsets[i]` eliminates >70% of secondary pointer chases into `edges[]` and cuts disk snapshot size by ~35%.

#### 5.4.1 Cold-Start CLI Hydration vs. Resident `luna` Daemon Mode

Because `luna` runs both as a one-shot CLI (`luna check` / `luna build`) and as a resident multi-package daemon, `Fcu` and `DepGraph` support both execution lifecycles over the exact same data model:

| Lifecycle Aspect | One-Shot CLI Incremental (`luna check`) | Resident `luna` Daemon (In-Memory `Fcu`) |
|---|---|---|
| **Upstream Sysroot & Deps** | Zero-copy `mmap` of immutable `.flimg` files (`0..upstream_pkg_count`) | Already mapped in `Fcu::packages` (zero re-`mmap` across edits) |
| **Previous Workspace State** | `mmap` previous workspace `.flimg` + CSR `DepGraph` snapshot; hydrate only dirty subgraphs into mutable `DepEntry` pool | Live `DepGraphInner` already resident in memory (zero disk read!) |
| **Epoch Transition** | Re-parse/re-lower modified `FileId`s into new `Arc<FileHir>`, run Push phase over CSR/live `DepGraph` | Acquire exclusive `&mut Fcu` at quiescent barrier, swap changed `Arc<FileHir>`, run Push phase |
| **`UnitSlot` Reset** | Only dirty `outdated_ready` units start as `Unstarted`; clean units stay `Done` backed by `.flimg` | `Fcu::units.reset_slots(&mut fcu, &dirty_wave)` transitions ONLY dirty units back to `Unstarted` with incremented 53-bit generation |
| **Persistence on Exit** | Compact updated `DepGraph` to CSR snapshot + emit updated workspace `.flimg` | Asynchronous background flush to disk on idle; immediate diagnostic return to IDE/LSP |

### 5.5 Incremental Soundness Edge Cases & Invalidation Pitfalls

Five subtle incremental-compilation failure modes are explicitly prevented by the `Fcu` + `DepGraph` contract:

1. **Deleted or Renamed Declarations**:
   - When a file edit removes `pub fn foo()` from module `M`, Stage 4/5 notices `foo`'s `DeclId` is absent in the updated `FileHir`.
   - Before running the Pull phase, the coordinator marks `ModuleExport { module: M, name: "foo" }` outdated (`Some(DeclId) -> None`), unlinks all stale `DepEntry` chains owned by `foo`'s retired `AnalUnit`s into `free_entries`, removes `foo`'s buckets from `DiagnosticStore`, and lets Push-Pull propagate the removal to every unit that previously imported or called `M.foo`.
2. **Negative Dependencies Inside Rolled-Back Speculative Probes**:
   - Suppose `UnitElab` probes candidate #1 under `AttemptMode::Probe`, queries `pt.ensure_impl_bucket(Trait, Head)` (which returns an empty slice), and rolls back candidate #1 before succeeding with candidate #2.
   - Because `UnitElab::dep_sink` is **NOT** truncated by `LocalUndoLog::rollback()`, `Dependee::ImplSet { Trait, Head }` remains recorded on the unit. If a later edit adds an `impl Trait for Head`, this unit is guaranteed to be re-analyzed so ambiguity or candidate-selection changes are never missed!
3. **Failed Units Recovering After Upstream Fixes**:
   - If `FnBody(A)` fails (`Tag::Failed` or `Tag::TransitiveFail`) after observing `DeclSig(B)` and `NominalHeader(S)`, `UnitElab` still flushes `dep_sink` into `DepGraph` before exiting (§2.4.1 Step 6).
   - When the developer subsequently fixes `B` or `S`, Push invalidation immediately finds `FnBody(A)` in `DeclSig(B)`'s doubly-linked depender list, schedules `FnBody(A)` into `outdated_ready`, and clears the stale diagnostic once `A` compiles cleanly.
4. **Pure Comptime Memo Hits Preserving Transitive Dependencies**:
   - A cache hit in `Fcu::comptime_memo.pure_calls` (§2.2.6) copies the stored `PureMemoEntry::deps` slice into the caller's `dep_sink`. Therefore, editing any constant or helper `comptime fn` inside a memoized pure computation invalidates BOTH the unit that populated the memo AND every unit that hit the memo cache.
   - During a quiescent epoch transition, any `pure_calls` entry whose `deps` contains a changed `Dependee` is evicted before the new Pull wave starts.
5. **Unidirectional Upstream `.flimg` Isolation**:
   - Upstream packages (`0..upstream_pkg_count`) can never depend on downstream workspace packages ([incremental-architecture.md](../incremental-architecture.md)).
   - If an upstream workspace library crate is rebuilt and produces a new `.flimg`, the downstream workspace compares exported `Dependee` fingerprints (`DeclSig`, `NominalHeader`, `NominalLayout`, `ImplSet`, `FnSummary`, `ModuleExport`) between the old and new upstream `.flimg` headers and feeds ONLY the changed exported dependees into Push invalidation—so an upstream body refactor that preserves exported headers and `FnVerificationSummary`s triggers **zero** downstream re-elaboration!

---

## 6. Eliminated Legacy Plumbing & Resource Budget

### 6.1 Files & Subsystems 100% Deleted by This Architecture

| Legacy File / Type | Approximate LOC | Why 100% Eliminated |
|---|---:|---|
| `compiler/elaboration/src/program/parallel.rs` (`fork_for_worker`, `WorkerDelta`, `IdRemapper`, `SharedOpenCache`, `SyncHirPackage`, `SyncBaseChecker`, `merge_delta_into_main`) | **3,638 LOC** | Replaced by ~450 LOC of `UnitTable` + `WaitGraph` + `WorkStealingPool` — single unified code path for `1..=N` threads! |
| `compiler/elaboration/src/program/world_cache.rs` (`UpstreamDeclarationWorld`, `PrebakedWorldIndices`, `OwnerRange`, Phase A/B hydration codec) | **2,755 LOC** | Replaced by zero-copy `mmap` `.flimg` upstream packages ([04-downstream-no-package.md](04-downstream-no-package.md)) + demand-driven `Fcu` |
| `compiler/elaboration/src/program/incremental.rs` (`CachedUpstreamBodies`, `FLUB` v5 cold body index, cursor-matching side-effect replay) | **3,504 LOC** | Replaced by `.flimg` + `DepGraph` PO early-cutoff (no global cursor coupling!) |
| `compiler/elaboration/src/program/checking_attempts.rs` (`UndoMatchPlans`, `UndoBTreeMap`, `UndoBTreeSet`, `UndoHashSet`, 7-layer global checkpointing) | **~1,100 LOC** | Replaced by ~250 LOC `UnitElab::LocalUndoLog` |
| `compiler/elaboration/src/program/generated_functions.rs` (`GeneratedFunctions::next`, `fork_shared`, `replay_bundle`) | **374 LOC** | Replaced by `OpenInstanceTable` (content-addressed Hole-normalized) |
| `TrackedMap`, `TrackedImplementations`, `CowArc`, `FilteredRequiredEntry`, `EarlyInherentIndex` in `program.rs` | **~450 LOC** | Replaced by `DenseDeclTable` (`ChunkedOnceSlab`) + `FrozenImplIndex` |
| `compiler/hir/src/lib.rs::Package::lazy_bodies` & whole-world HIR merge (`hir::definitions::fork_package`) | **~600 LOC** | Replaced by per-file immutable `HirStore` (`Arc<FileHir>` / `.flimg`) |
| **Total Legacy Concurrency/Caching Plumbing Removed** | **~12,400 LOC** | Replaced by ~1,800 LOC of clean, composable, zero-divergence FCU infrastructure |

#### Replacement Module Map (~1,800 LOC Total)

| New FCU Module | Approx. LOC | Single Responsibility |
|---|---:|---|
| `fcu/src/unit_table.rs` | ~320 LOC | 16B `UnitSlot`, `UnitTable`, `InFlightGuard`, intrusive `WaitNode` futex park/wake |
| `fcu/src/wait_graph.rs` | ~180 LOC | `WaitGraph` (128-thread matrix), cross-thread cycle walk, `u_min` canonicalization |
| `fcu/src/scheduler.rs` | ~220 LOC | LPT `hir_body_weight` enqueue, Chase-Lev deques, cooperative root-only stealing |
| `fcu/src/decl_table.rs` | ~280 LOC | `ChunkedOnceSlab<T>`, `OnceSlot<T>`, `DenseDeclTable`, provenance `synth_map` |
| `fcu/src/open_instances.rs` | ~160 LOC | Hole-canonical `OpenInstanceKey`, 64-way sharded `OpenInstanceTable` |
| `fcu/src/dep_graph.rs` | ~390 LOC | 16B pooled `DepEntry`, `AtomicBitMap2`, PO refcount Early Cutoff, CSR disk codec |
| `fcu/src/local_undo.rs` | ~250 LOC | `UnitElab::LocalUndoLog`, `UndoCheckpoint`, `UndoOp`, non-replayable comptime guard |
| **Total New Concurrency & Query Core** | **~1,800 LOC** | **~6.9x net code reduction** with strictly stronger determinism and soundness |

---

### 6.2 Memory & Concurrency Budget (`complex/flurry`, 8–16 Cores)

| Component | Old `Checker` + `parallel.rs` (`complex/flurry`) | New `Fcu` Architecture (`complex/flurry`) | Reduction |
|---|---:|---:|---:|
| Semantic Types / Values | ~2.8 GB (`Arc<Term>` / `Box<Term>` heap trees + copies) | ~65 MB (`SemanticPool`, [01-semantic-pool.md](01-semantic-pool.md)) | **43x** |
| HIR Storage | ~620 MB (merged `hir::Package` + materialized upstream bodies) | ~18 MB (workspace `FileHir`s + `mmap` sysroot `.flimg` demand-paged) | **34x** |
| Declaration Catalogs | ~480 MB (40+ `BTreeMap<OwnerId,_>` + `CowArc` forks across workers) | ~14 MB (`DenseDeclTable` SoA slabs, 1 shared copy!) | **34x** |
| Per-Thread Handle & Scratch (16 threads) | ~1.4 GB (16 forked `Checker`s + `WorkerDelta`s + `GeneratedFunctions` clones) | `16 × (64B PerThread + ~2 MB reusable BumpArena)` = **~32 MB** | **44x** |
| Open-Function Specializations | ~680 MB (2% cache hit rate due to call-site `RuntimeId`s + duplicate worker bundles) | ~12 MB (Hole-canonicalized >90% hit rate, single-flight dedup) | **56x** |
| `BodyIr` Peak In-Flight (`luna check`) | ~1.9 GB (entire `nir::Package` + 19x `cleanup_scratch_package` clones!) | **<= 24 MB** (bounded in-flight; each `BodyIr` dropped immediately after `FnVerify`!) | **79x** |
| `DepGraph` + `UnitTable` + Indices | ~180 MB (`BTreeMap` indices + `PushPullEngine` strings) | ~16 MB (16B pooled `DepEntry` + 2-bit bitmap + SwissTable indices) | **11x** |
| **Total Peak RSS (`luna check` cold)** | **8.06 GB** | **~181 MB** (well inside `<= 500 MB` budget!) | **44x** |

#### Streaming `BodyIrBudget` Enforcement & Thread Scaling

1. **In `luna check` mode (`<= 24 MB` peak in-flight)**:
   - Every worker thread executes `AnalUnit::FnBody(f)` → `AnalUnit::FnVerify(f)` back-to-back on the same core while `BodyIr(f)` sits hot in L2/L3 cache.
   - As soon as `FnVerify(f)` publishes its 80-byte `FnVerificationSummary` to `Fcu::decls.verify_summaries[f]` (and provided `f` is not pinned as a hot transparent `comptime fn` / `inline fn` needed by other units), `BodyIrStore::release(body_ref)` immediately reclaims `BodyIr(f)`'s slab pages.
   - At 16 concurrent worker threads, at most ~16–32 bodies are simultaneously resident in memory (average ~40–120 KB per `BodyIr`), keeping peak in-flight `BodyIr` storage strictly `<= 24 MB`.
2. **In `luna build` / `luna test` mode (`<= 64 MiB` cap)**:
   - `BodyIr` is retained only until its owning `CodegenUnit` lowers it to `Iir` -> LLVM IR.
   - `BodyIrBudget` tracks live bytes with a single relaxed `AtomicUsize`; if live `BodyIr` approaches `64 MiB`, the scheduler prioritizes ready `CodegenUnit` tasks ahead of spawning new `FnBody` tasks, acting as automatic backpressure so even multi-million-line packages never spike RSS!
3. **Why Latency Drops >20x (`22.51s` → `<= 1.1s` cold, `<= 150 ms` dirty-leaf)**:
   - **Single-thread CPU efficiency (~6–7x)**: Eliminating `Arc<Term>` heap trees, 40+ `BTreeMap` pointer chases, 24,228 `prepare_required_root` miniature-package rebuilds, 19x `nir::Package::clone()`, and 2%-hit-rate open re-elaboration removes >80% of raw CPU instructions and LLC cache misses.
   - **Multi-core parallel efficiency (~3–4x additional scaling over legacy `parallel.rs`)**: Eliminating eager pre-warming, worker `Checker` forks, `mutated_global_world` single-thread fallbacks, and sequential `IdRemapper` merging lifts parallel scalability from ~0.62 to >0.96 across 8–16 cores, while cooperative work-stealing (§4.4) prevents core stalls during contention.
   - **Dirty-leaf incrementality (`<= 150 ms`)**: Zero-copy `.flimg` sysroot loading + per-file `FileHir` + `DepGraph` PO Early Cutoff means editing one leaf function touches only 2 `AnalUnit`s (`FnBody` + `FnVerify`) instead of re-hydrating and merging the whole world.

---

### 6.3 Cross-Document Constraints & Handoff Contracts

```text
  Stage 3–5 (Per-File)       Layer 1–3 Elaboration              Downstream Streaming (04)
  ────────────────────       ─────────────────────              ─────────────────────────
  FileHir / .flimg mmap ───► Fcu::hir + DenseDeclTable ───┐
                                  │                       │
                             PerThread<'fcu>              ├───► AnalUnit::FnVerify
                                  │                       │      ├─ reads BodyIr (hot in L2!)
                             UnitElab<'pt>                │      ├─ emits FnVerificationSummary
                              ├─ InferenceArena (bump)    │      └─ drops BodyIr (luna check)
                              ├─ LocalUndoLog             │
                              ├─ ComptimeSlots (03) ◄─────┤───► ComptimeVm v2 (03)
                              └─ BodyIrBuilder (03) ──────┘      └─ direct Fcu + PerThread!
                                                                      │
                                                                 AnalUnit::CodegenUnit
                                                                  └─ BodyIr -> Iir -> LLVM / .flimg
```

1. **Contract with [01-semantic-pool.md](01-semantic-pool.md)**:
   - `SemanticPool::intern` takes `tid: ThreadId` from `PerThread<'fcu>` for lock-free thread-local chunk appends.
   - `InferenceTerm` with `MetaId` unification variables lives strictly in `UnitElab::inf` (`BumpArena`) and MUST freeze to `TermId` before writing to any `Fcu` slab (`DenseDeclTable`, `OpenInstanceTable`, `ComptimeMemoTable`).
   - `OpenInstanceKey` canonicalizes all call-site `RuntimeId`s to de Bruijn `Hole(u16)` so `OpenInstanceTable` deduplicates allocator-parameterized instantiations across call sites without conflating `TypeRef { core, env }`.
2. **Contract with [03-body-ir-and-comptime.md](03-body-ir-and-comptime.md)**:
   - `ComptimeVm` operates directly on `pt: &mut PerThread<'fcu>` and `UnitElab::comptime_slots` — zero `nir::Package` staging, zero comptime pointers.
   - Pure comptime calls record `Dependee`s into `pt.dep_sink` and memoize into `Fcu::comptime_memo`.
   - `BodyIr` owns unit-local `match_plans`, `pattern_infos`, `expansion_sources`, and `env_params`, eliminating all global `Checker` side tables.
3. **Contract with [04-downstream-no-package.md](04-downstream-no-package.md)**:
   - `AnalUnit::FnVerify(target)` runs immediately after `AnalUnit::FnBody(target)` (or `OpenInstance`) on the same worker thread, producing `FnVerificationSummary` stored in `Fcu::decls.verify_summaries[decl]` and immediately releasing `BodyIr` in `luna check` mode.
   - Upstream `.flimg` archives map directly into `Fcu::hir`, `Fcu::pool`, `Fcu::decls`, `Fcu::impl_index`, and `Fcu::deps` (CSR snapshot) with zero deserialization and zero eagerly elaborated upstream declarations.

---

### 6.4 Architectural Boundary & Rejection Cases

To prevent regressions into legacy patterns or violations of Flurry's normative language semantics ([AGENTS.md](../../../AGENTS.md)), the following twelve boundary conditions are strict invariants of the FCU concurrency engine:

| # | Forbidden Pattern / Violation | Why It Breaks Soundness or Determinism | Enforcement Mechanism |
|---:|---|---|---|
| 1 | Writing an unfrozen `InferenceTerm` / `MetaId` into `Fcu::decls`, `OpenInstanceTable`, or `ComptimeMemoTable` | `MetaId` indices belong exclusively to a stack-local `UnitElab::inf` bump arena; leaking one causes cross-thread aliasing and dangling unification state | Type-level separation: `Fcu` APIs accept ONLY `TermId` (never `InferenceTerm`) |
| 2 | Inserting a block-local `impl` or `loose` comptime `impl` into `Fcu::impl_index` | Breaks lexical visibility frontiers and creates schedule-dependent trait resolution across parallel workers | `FrozenImplIndex` accepts writes ONLY from `AnalUnit::ImplBucket`; local impls live strictly in `UnitElab::local_defs.local_impl_overlay` |
| 3 | Executing `meta.compilation.err`, host I/O, or committed builder publication while `UnitElab::undo.in_speculative_probe()` is true | Failed candidate probes would emit spurious errors or pollute `DenseDeclTable::synth_map` before the winning candidate is selected | `LocalUndoLog::assert_replayable()` returns `SpeculativeNonReplayable` blocker to candidate solver |
| 4 | Restoring `UnitBudgets` (`alias_expr_budget`, `optional_probe_budget`, `lexical_dep_steps`) during `LocalUndoLog::rollback()` | Allows exponentially nested failing probes to execute unbounded work without exhausting fuel | `UnitBudgets` is explicitly excluded from `UndoCheckpoint` |
| 5 | Conflating two `TypeRef { core, env }` values with identical `core: TermId` but distinct `env: RuntimeEnvId` | Violates Flurry's runtime-dependent type soundness (e.g., swapping `Vec`s owned by two different arena allocators) | `OpenInstanceTable` deduplicates body elaboration by `core`, while `UnitElab` type equality checks **both** `core` AND `env` |
| 6 | Branching on `if num_threads > 1` anywhere in elaboration, comptime, verification, or codegen | Causes single-threaded and multi-threaded paths to drift silently over time | Zero `if parallel` branches; `-j 1` runs `Fcu` + `PerThread(tid=0)` + `UnitTable` verbatim |
| 7 | Stealing Stratum 0/1 units (`DeclSig`, `ConstVal`, `ImplBucket`, `ComptimeBlock`) inside `try_steal_ready_unit()` | Could allow a stolen unit to close a hidden dependency cycle with a paused outer unit while `waiting_on` is temporarily cleared | Work-stealing queues accept ONLY Stratum 2/3 roots (`FnBody`, `FnVerify`, `CodegenUnit`) |
| 8 | Hashing or sorting by raw `TermId.0` in `dependee_fingerprints`, diagnostics, LLVM symbols, or `.flimg` | Raw `TermId` encodes `(tid << shift) \| local_idx`, which varies with thread scheduling | Structural hashing (`StableDefHash128`) for fingerprints; deterministic `DeclId`/span sorting for outputs |
| 9 | Reading `Fcu::decls.*` slabs directly without calling `pt.ensure_*()` | Skips both the `UnitSlot` `Acquire` happens-before barrier (UB/data race!) and `DepGraph` edge recording (broken incrementality!) | Private `ChunkedOnceSlab` getters; public access exclusively through `PerThread::ensure_*()` + debug `state == 1` assert |
| 10 | Resetting a `UnitSlot` from `Done` back to `Unstarted` while worker threads are active | Violates the single-flight monotonicity invariant and risks ABA on in-flight waiters | `UnitTable::reset_for_next_epoch(&mut self)` requires exclusive `&mut Fcu` at quiescent barrier |
| 11 | Simulating `comptime` mutable `self` with raw comptime pointers (`*self`, `.ref`, `.*`) | Violates Flurry's no-comptime-pointers rule; comptime storage must remain isolated and rollback-safe | `UnitElab::comptime_slots` implements indexed value-reference cells (`ComptimeSlots`) with `LocalUndoLog` marks |
| 12 | Adding special-case `DeclId` / name checks for `Tuple` or `meta.List<Type>` in `AnalUnit::DeclSig` or `OpenInstanceKey` | Violates Flurry's generic `NormalForm` semantics and hides compiler bugs that affect user-defined variadic normal forms | `Tuple` uses the standard `pure comptime fn<...Es: meta.List<Type>> -> Type` binding with zero special-cased query paths |

#### Idiomatic Flurry Boundary Examples Exercising These Contracts

##### Boundary Example A: Shared `TermId` Core with Distinct `RuntimeEnvId` (MUST Be Rejected)

```flurry
use std.prelude.*;
use std.mem;

-- Two Vec values backed by distinct arena allocators share the exact same
-- Hole-canonical TermId core in SemanticPool and share one OpenInstanceId for `.push`,
-- yet their full TypeRef { core, env } types are strictly incompatible!
fn reject_mismatched_allocators(
    arena_a: *mem.ArenaAllocator,
    arena_b: *mem.ArenaAllocator,
) -> !mem.AllocErr void {
    var va = std.collections.Vec<u32, .A = mem.ArenaAllocator, .allocator = arena_a>.new();
    var vb = std.collections.Vec<u32, .A = mem.ArenaAllocator, .allocator = arena_b>.new();
    va.push(1)!;
    vb.push(2)!;

    -- REJECTED: TypeRef { core: Vec<u32, ArenaAllocator, Hole(0)>, env: [arena_a] }
    --        != TypeRef { core: Vec<u32, ArenaAllocator, Hole(0)>, env: [arena_b] }
    va = vb;
}
```

##### Boundary Example B: Algebraic Effect Handler Isolation in `UnitElab::effects`

```flurry
-- Algebraic effect declarations and scoped handlers stay 100% inside the unit-local
-- effect frame stack and roll back cleanly via RestoreEffect during speculative probing.
effect emit(value: u32) -> void;

fn produce_two() -> #emit void {
    emit(10)#;
    emit(20)#;
}

fn collect_sum() -> u32 {
    var total: u32 = 0;
    produce_two()# {
        emit(v) => {
            total = total + v;
            resume ();
        },
    };
    total
}
```

##### Boundary Example C: Comptime Value-Reference `self` via `ComptimeSlots` (Zero Comptime Pointers)

```flurry
-- Valid: comptime method mutates `self` by value-reference semantics backed by
-- ComptimeSlots (no comptime pointers, rollback-safe under LocalUndoLog).
struct Counter {
    count: usize,
}

comptime impl Counter {
    comptime fn bump(self, delta: usize) -> usize {
        self.count = self.count + delta;
        self.count
    }
}

const FINAL_COUNT: usize = comptime {
    var c = Counter { count: 0 };
    let _ = c.bump(3);
    c.bump(4)
};
```

##### Boundary Example D: Generic Normal-Form Uniformity (No Special-Casing `Tuple` or `meta.List<Type>`)

```flurry
-- User-defined normal-form type constructor using the exact same variadic
-- `...Es: meta.List<Type>` mechanism as builtin `Tuple`.
-- Under Fcu, both pass through identical DeclSig, SemanticPool,
-- and ComptimeMemoTable paths with zero name-based special cases.
pure comptime fn PairBox<...Es: meta.List<Type>> -> Type {
    Tuple<.Es = Es>
}
```

---

### 6.5 Implementation & Concurrency Verification Checklist

Every stage of the FCU concurrency engine implementation must pass five concrete verification gates before cutover:

1. **Memory-Ordering & Concurrency Model Checking**:
   - Run `loom` (exhaustive thread-interleaving model checking) on `UnitSlot` (`Unstarted -> InProgress -> Done/Failed/Poisoned` + intrusive `WaitNode` push/wake + `InFlightGuard` panic unwinding) and `ChunkedOnceSlab::ensure_chunk` / `publish` / `get_published`.
   - Run `miri` on `UnitElab::bump` (`BumpSlabLease` reset and reuse), `OnceSlot<T>` (`UnsafeCell<MaybeUninit<T>>`), and `DepGraphInner` doubly-linked unlink/recycle operations to prove zero undefined behavior and zero aliasing violations.
2. **Cross-Thread Deadlock & Cycle Stress Tests**:
   - Stress-test 2-node, 3-node, and 8-node cycles across `ConstVal`, `NominalLayout`, `AliasDef`, and `DeclSig` under 1, 2, 4, 8, and 16 worker threads with randomized start barriers, asserting zero hangs and byte-identical canonical diagnostics anchored on `u_min`.
   - Stress-test cooperative stealing (`MAX_STEAL_NESTING = 8`) with synthetic slow `ImplBucket` / `ConstVal` units and 500 concurrent `FnBody` tasks, verifying no false cycle reports and no `DepGraph` edge leakage across stolen units.
3. **Zero-Divergence Differential Oracle (`-j 1` vs `-j N`)**:
   - Compile `builtin`, `meta`, `build`, `attrs`, `std`, `verification`, and `complex/flurry` with `luna check -j 1`, `luna check -j 4`, and `luna check -j 16`, verifying bit-identical diagnostics, warnings, `FnVerificationSummary` hashes, and `.flimg` payloads.
4. **Incremental Early-Cutoff Soundness Oracle**:
   - Apply a fuzzing/mutation harness of single-file edits (whitespace, opaque body edits, helper summary-preserving vs summary-changing edits, wildcard `use M.*` non-colliding vs colliding additions, struct field reorders, `build.*` key toggles) and verify on every edit that incremental `luna check` produces **100% identical** diagnostics and outputs to a fresh cold `luna check --no-cache`, while asserting that Early Cutoff bounds the number of re-analyzed `AnalUnit`s to the theoretical minimum.
5. **Performance & Memory Budget Gates (`complex/flurry`, 8–16 Cores)**:
   - Cold `luna check`: wall time `<= 1.1s`, peak RSS `<= 500 MB` (target ~181 MB), `BodyIr` peak in-flight `<= 24 MB`.
   - Dirty-leaf `luna check`: wall time `<= 150 ms`, `<= 2` `AnalUnit`s re-analyzed on opaque leaf body edits.
   - `OpenInstanceTable` cache hit rate on `quote .allocator` containers (`Vec`, `String`, `JsonDoc`): `>= 90%`.
