# 02 — FCU, PerThread, UnitElab & Concurrent Query Engine

> [!IMPORTANT]
> This specification is part of the Flurry Compilation Unit (`Fcu`) ground-up redesign eliminating `nir::Package` completely and targeting a **20x speedup** on `luna check` (`22.51s / 8.06 GB` → `<= 1.1s / <= 500 MB` cold, `<= 150 ms` dirty-leaf).
>
> **Cross-Document Architecture Set**:
> - [01-semantic-pool.md](01-semantic-pool.md): `SemanticPool`, `TermId(u32)`, `SymId(u32)`, `DeclId(u32)`, `RuntimeEnvId(u32)`, `TypeRef { core, env }`, `InferenceTerm`
> - **02-fcu-and-concurrency.md** *(this document)*: `Fcu`, `PerThread<'fcu>`, `UnitElab<'pt>`, `LocalUndoLog`, `AnalUnit` single-flight engine, cross-thread cycle detection, work-stealing scheduler, pooled `DepGraph`, and complete 264-field `Checker` disposition
> - [03-body-ir-and-comptime.md](03-body-ir-and-comptime.md): flat SoA `BodyIr`, `ComptimeSlots`, direct `ComptimeVm` on `Fcu` + `PerThread`
> - [04-downstream-no-package.md](04-downstream-no-package.md): `FnVerificationSummary`, per-unit `FnVerify`, direct `BodyIr -> Iir -> LLVM` CGUs, `.flimg` zero-copy `mmap` persistence, 100% deletion of `nir::Package`

---

## 1. Executive Summary & Architectural Diagnosis

### 1.1 Why `Checker` + `parallel.rs` Cannot Reach the 20x Target

Profiling `luna check` on `complex/flurry` (`22.51s`, `8.06 GB` RSS) and auditing `compiler/elaboration/src/program.rs` (`struct Checker`, lines 5495–5794) alongside `parallel.rs` (3,638 LOC), `world_cache.rs` (2,755 LOC), `incremental.rs` (3,504 LOC), and `checking_attempts.rs` (1,542 LOC) reveals four structural root causes:

1. **Monolithic 264-field mutable `Checker`**: Global declaration catalogs (40+ `BTreeMap<OwnerId, _>`), lazy caches, cycle-detection sets, thread-shared memos, per-function lexical bindings, active candidate-probing undo logs, and transient modal booleans are all packed into one `&mut Checker<'a, 'h>`.
2. **Fork / Delta / Remap / Merge Parallelism (`parallel.rs`)**: Because `Checker` cannot be shared directly across threads, parallel body checking must:
   - pre-warm lazy `OnceLock` caches and materialize `hir::Package::lazy_bodies` (`unsafe impl Sync for SyncHirPackage`),
   - fork a per-worker `Checker` copy via `CowArc` / `TrackedMap::fork_shared`,
   - allocate conflicting worker-local IDs (`generated_functions.next`, `next_runtime_id`, `next_temporary_binding`, `definition_identities`, `expansion_sources`),
   - capture a 30-field `WorkerDelta`, roll back all worker tables, and run a 1,100-line `IdRemapper` tree-rewriter to merge deltas sequentially on `main`,
   - fall back to single-threaded re-elaboration whenever a body triggers `mutated_global_world` (`BuildStruct`, `PublishLocalDef`, late impls, etc.).
3. **Whole-World HIR & NIR Merging**: Merging upstream sysroot and workspace packages into a single `hir::Package<'h>` (and later into a single `nir::Package`) forces $O(|\text{world}|)$ allocation, cloning, and pointer-chasing even when editing one leaf function.
4. **Global Rollback Plumbing**: Speculative overload/coercion/candidate probes (`checking_attempts.rs`) mutate package-wide maps (`match_plans`, `*_pattern_infos`, `warned_*`, `generated_functions`, `safety_contracts`), requiring `UndoMatchPlans`, `UndoBTreeMap`, `UndoBTreeSet`, and `UndoHashSet` wrappers around global state.

### 1.2 The Three-Layer `Fcu` Design (Zig `Zcu` / `PerThread` / `Sema` Adapted to Flurry)

We replace `Checker` with three strictly separated ownership layers modeled after Zig's `Zcu.zig` / `Zcu/PerThread.zig` / stack-local `Sema.zig`, extended for Flurry's bidirectional elaboration, speculative candidate probing (`candidate-solving.md`), runtime-dependent types, open functions, and algebraic effects:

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

**Core Invariants**:
1. **Zero `nir::Package`**: `Fcu` + `DenseDeclTable` + per-unit `BodyIr` + `FnVerificationSummary` directly feed `ComptimeVm`, `FnVerify`, `materialization`, `iir`, and LLVM CGUs.
2. **Zero Global Speculative Mutation**: Every speculative trial (`Probe`, `RetainCode`, branch probe, candidate trial) mutates ONLY `UnitElab<'pt>` state and rolls back via `LocalUndoLog`. Global `Fcu` tables only accept monotonic, finalized, content-addressed or single-flight publications.
3. **Zero Divergence (`threads=1` == `threads=N`)**: Single-threaded and multi-threaded runs execute the **exact same code path** — zero `if parallel`, zero `fork_for_worker`, zero `IdRemapper`, zero `merge_delta_into_main`.
4. **Strict `AGENTS.md` Semantic Compliance**:
   - No `Option` / `Result` stdlib types; no comptime pointers (comptime `self` uses `ComptimeSlots` value-reference semantics).
   - No special-casing for `Tuple` or `meta.List<Type>` (`NormalForm` stays generic and unexpanded).
   - Shared `TermId` core never implies full type equality when `RuntimeEnvId` differs (`TypeRef { core, env }`).
   - Six builtin packages (`builtin`, `meta`, `build`, `attrs`, `std`, `verification`) retain their builtin-type impl exemption via `Protocols::builtin_implementation_packages`.
   - Non-root module-subtree locality for anonymous `impl`/`derive`/`open fn`, named `impl:name`/`derive:name` in `ExportSlot`, no `pub use .*`, and unidirectional upstream package isolation (`incremental-architecture.md`).

---

## 2. Three-Layer Runtime Architecture

### 2.1 Core Handle Types & Cross-Document Alignment

All handles across `01`–`04` are 32-bit or 64-bit `Copy` integers with zero heap indirection:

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

### 2.2 Layer 1: `Fcu` (Flurry Compilation Unit)

`Fcu` is the sole long-lived compilation database. It is strictly `Send + Sync` with **zero `unsafe impl Sync` hacks**.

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

#### 2.2.1 `HirStore`: Eliminating Whole-World `hir::Package` Merge

Currently, `compiler/hir/src/lib.rs::Package<'hir>` merges the entire sysroot + all upstream dependencies + current workspace into one `hir::Package<'h>` containing `lazy_bodies: Option<Rc<LazyHirBodies<'h>>>` (forcing `unsafe impl Sync for SyncHirPackage` and eager materialization of all bodies before parallel execution).

In the `Fcu` architecture:
- Each source file is lowered independently (in parallel across Stage 3–5) into a self-contained, immutable, `Send + Sync` **`FileHir`** (backed by a per-file `Bump` arena or zero-copy `.flimg` `mmap` slice for closed upstream packages).
- `HirStore` holds `files: Vec<Arc<FileHir>>` indexed by `FileId(u32)`.
- Every `DeclId(u32)` stores its `(FileId, FileLocalItemIdx)` in `DenseDeclTable::meta[decl_id]` (8 bytes).
- Reading a declaration's HIR header or body is an O(1), lock-free indexed lookup: `fcu.hir.item(decl_id)` / `fcu.hir.body(decl_id)`.
- **Closed upstream packages** (`builtin`, `meta`, `build`, `attrs`, `std`, unchanged dependencies) NEVER allocate `FileHir` arenas at all during downstream `luna check`: their declarations are backed directly by `.flimg` `mmap` slices (`04-downstream-no-package.md`), and their HIR bodies are only demand-paged if a transparent `comptime fn`, `inline fn`, `open fn`, or generic monomorphization actually references them.
- **Generated HIR items** (`derive`, `BuildStruct`/`BuildEnum`/`BuildNewtype`, `PublishLocalDef`) are appended as immutable chunks to `HirStore::generated_chunks: ChunkedSlab<GeneratedHirChunk>` (append-only fixed-size chunks with atomic length — lock-free reads, zero `fork_package`, zero `Package::clone`!).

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

`DenseDeclTable` splits hot and cold metadata into separate parallel slabs so hot elaboration paths never pull cold reflection/diagnostic data into 64B cache lines:

| Slab / Column | Key | Element Type | Populated By | Cold/Hot |
|---|---|---|---|---|
| `meta` | `DeclId` | `DeclMeta { pkg: PackageId, file: FileId, module: ModuleId, kind: DeclKind, flags: DeclFlags, hir_item: u32, name: SymId, parent: Option<DeclId> }` (24B, frozen before elab) | Frontend / `.flimg` | **Hot** |
| `sigs` | `DeclId` | `DeclSigData { sig: TermId, type_params: SliceId, normal_params: SliceId, param_domains: SliceId, capabilities: SliceId, requirements: SliceId, result_guarantees: SliceId, defaults: SliceId, lexical_plan: Option<LexicalPlanId>, attrs: DeclAttrBits }` | `AnalUnit::DeclSig` | **Hot** |
| `nominals` | `DeclId` | `NominalHeaderData` (`StructHeader` / `EnumHeader` / `NewtypeHeader`, field/variant `TermId` slices, `PackedMode`, alignment, volatile flags) | `AnalUnit::NominalHeader` | **Hot** |
| `layouts` | `DeclId` | `NominalLayoutData` (concrete/parametric layout metadata, bit-packed validation state) | `AnalUnit::NominalLayout` | **Hot** |
| `traits` | `DeclId` | `TraitHeaderData` (self param, type params, member `DeclId`s, member phases `Runtime/Comptime/Both`, super-capabilities) | `AnalUnit::TraitHeader` | **Hot** |
| `impls` | `DeclId` | `ImplHeaderData` (trait `DeclId`, subject `TermId`, type params, clauses, `ImplPhase`, optional `impl:name` `SymId`, associated recipes, method `DeclId`s) | `AnalUnit::ImplHeader` | **Hot** |
| `assoc_recipes` | `DeclId` | `AssociatedRecipeData` (associated type equation / const initializer `TermId` / `BodyIrRef`) | `AnalUnit::TraitAssoc` | **Warm** |
| `consts` | `DeclId` | `ConstValData { ty: TermId, val: TermId }` | `AnalUnit::ConstVal` | **Hot** |
| `statics` | `DeclId` | `StaticData { ty: TermId, init: TermId, is_mut: bool, volatile: bool }` | `AnalUnit::StaticDecl` | **Warm** |
| `aliases` | `DeclId` | `AliasDefData { contract: AliasContract, scope: Option<DeclId>, type_views: SliceId, is_abstract: bool }` | `AnalUnit::AliasDef` | **Warm** |
| `open_defs` | `DeclId` | `OpenDefData` (parameter annotations, result annotation, default types/deps, `CheckedRegions`, `requires_open_instance`) | `AnalUnit::OpenDef` | **Warm** |
| `generators` | `DeclId` | `GeneratorData` (`CodeGenerator` / `PatternGenerator` / `DataConsumer` / `QuoteFnArm` templates) | `AnalUnit::{Code,Pattern}Generator` | **Warm** |
| `bodies` | `DeclId` | `AtomicBodyRef` (points to `BodyIr` in `BodyIrStore`; atomically cleared after `FnVerify` in `luna check`; capped at `<= 64 MiB` via `BodyIrBudget` in `luna build`/`test`) | `AnalUnit::FnBody` | **Warm/Ephemeral** |
| `comptime_bytecode` | `DeclId` | `OnceLock<Arc<ComptimeBytecode>>` (Tier 1 lazy bytecode compiled directly from `BodyIr` on hot `comptime fn`s, `03-body-ir-and-comptime.md`) | `ComptimeVm` Tier 1 | **Warm** |
| `verify_summaries` | `DeclId` | `FnVerificationSummary` (80B Pod certificate + `ExtraSlice`s in `Fcu::summary_extra`, `04-downstream-no-package.md`) | `AnalUnit::FnVerify` | **Hot** |
| `contracts` | `DeclId` | `ContractData` (preconditions, postconditions, decreases, outcomes, safety level, `ContractBoundary`) | `AnalUnit::DeclSig` / `FnBody` | **Cold** |
| `cold_diag` | `DeclId` | `ColdDeclDiag { canonical_path: SymId, span: SourceRange, reflection_span: SourceRange }` | Lazy / `.flimg` cold section | **Cold** |

**Dynamic / Generated `DeclId` Allocation (Zero Races, 100% Deterministic)**:
- Static source declarations across all packages receive contiguous `DeclId(0..static_decl_count)` in canonical topological order `(PackageId, FileId, item_index)` BEFORE any parallel elaboration starts.
- Synthesized declarations produced at comptime (`BuildStruct`, `BuildEnum`, `BuildNewtype`, `PublishLocalDef`, `computed_scalar_packets`) are NOT allocated from a global sequential counter! Instead, they are interned by a **canonical structural/provenance key** `(parent_anal_unit: AnalUnit, site_seq: u32)` (or content hash of the descriptor for pure builders) into `DenseDeclTable::synth_map`, returning a deterministic `DeclId` mapped into the chunked slab. Because `parent_anal_unit` is executed by a single thread under single-flight semantics and `site_seq` is local to that unit, the identity is 100% invariant to thread count and scheduling order!

#### 2.2.3 `FrozenImplIndex` & `FrozenInherentIndex`

Following `incremental-architecture.md` and `dod-and-parallelism.md`:
- **Two-tier orphan locality**:
  - Anonymous `impl Trait for Type` and anonymous `derive` are restricted to `Trait`'s or `Type`'s module and its **non-root submodules** (`!modules.is_pkg_root(target_mod)`). They are indexed into sharded head buckets:
    - `ImplBucketKey { trait_id: DeclId, head: TypeHeadKey }` → SwissTable lookup (`mmap`-compatible static table for closed upstream packages + compact frozen table for current package).
    - `BlanketList(trait_id: DeclId)` → compact slice of blanket `DeclId`s.
    - Builtin-type impl exemption for the 6 builtin packages (`builtin`, `meta`, `build`, `attrs`, `std`, `verification`) is indexed cleanly in Wave 0's immutable sysroot `.flimg` SwissTable.
  - Named `impl:name` / `derive:name` NEVER enter `FrozenImplIndex`; they live in `ModuleTree::export_slot(module, name)` and are activated only via explicit perspective (`.as(name)` / `impl use`) tracked in `UnitElab::mounted_named_impls`.
- **On-Demand Bucket Construction (Single-Flight)**:
  - Rather than eagerly elaborating all `impl` blocks across the entire sysroot + workspace before checking a single function body, `HirStore` records a lightweight **syntactic head pre-index** `(TraitDefId, HeadKind/SymId) -> SmallVec<DeclId>` during Stage 5 HIR lowering (O(1) per `impl`, no type-checking!).
  - When `UnitElab` queries `pt.resolve_trait_impl(trait_id, head_key)`:
    1. Records `Dependee::ImplSet { trait_id, head: head_key }` (and `Dependee::BlanketImplSet(trait_id)`).
    2. Calls `pt.ensure_impl_bucket(trait_id, head_key)` — which runs single-flight `AnalUnit::ImplHeader(impl_decl)` for ONLY the candidate `impl`s in that specific `(trait_id, head_key)` bucket (plus `BlanketList(trait_id)`), checks bucket coherence (`AnalUnit::ImplCoherence`), and publishes the immutable slice into `FrozenImplIndex`!
    3. Closed upstream `.flimg` buckets are already pre-built and coherence-verified; querying them performs a direct zero-copy SIMD SwissTable probe with zero elaboration!
- **Block-Local & Dynamically Generated `impl`s**:
  - Local `impl`s published inside a function body or `loose` comptime block stay in `UnitElab::local_impl_overlay` (scoped strictly to that unit's visibility frontier, per `development/elaboration-state-and-publication.md` §2) and NEVER mutate `FrozenImplIndex`, eliminating the `mutated_global_world` fallback!

#### 2.2.4 `OpenInstanceTable`: Content-Addressed, Hole-Normalized Open Specialization

Currently, `generated_functions.rs` assigns sequential `DeclarationId { package: u64::MAX - 1, local: next }` integers, forcing `parallel.rs` to maintain `SharedOpenCache`, `open_instance_stash`, `open_instance_stash_epoch`, `bundle_is_self_contained`, `replay_shared_open_bundle`, and `IdRemapper` — and achieves only a **~2% cache hit rate** on `quote .allocator` containers (`Vec`, `String`, `JsonDoc`) because call-site `RuntimeId`s leak into `InstanceKey`.

Under `Fcu`:
1. **Canonical Hole-Normalized Key** (aligned with `01-semantic-pool.md`):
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
   Two call sites `vec1.push(x)` (with `allocator = &arena_a`) and `vec2.push(y)` (with `allocator = &arena_b`) share the **exact same `OpenInstanceKey`** (both canonicalize their distinct `RuntimeId`s to `Hole(0)`), raising cache hit rate from **~2% to >90%** while call-site `TypeRef { core, env }` preserves full runtime-dependent type distinction (`AGENTS.md`: "共享 core 不等于完整类型相等")!
2. **Sharded Concurrent Interning**:
   - `OpenInstanceTable::get_or_intern(key) -> OpenInstanceId` uses a 64-way sharded open-addressed table (identical concurrency pattern to `SemanticPool`).
   - `OpenInstanceId` is **content-addressed** — calling it from Thread 0 or Thread 7 returns the exact same `OpenInstanceId` slot, and elaborating its body runs under the standard single-flight `AnalUnit::OpenInstance(id)`!
   - **Zero `next` counter, zero `decl_remap`, zero `SharedOpenBundle` replay, zero `open_instance_stash`!**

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

`ThreadScratch` (one per worker thread, `#[repr(align(64))]` to eliminate false sharing) owns:
- `bump_pool: UnsafeCell<Vec<BumpArena>>`: a stack of reusable bump arenas (typically depth 1–3 when nested `ensure_*` or cooperative stealing happens). When a `UnitElab<'pt>` finishes, its bump arena calls `arena.reset()` (resets cursor to 0, retains backing chunk memory up to a 4 MB high-water mark) and returns it to `bump_pool` — **zero `malloc`/`free` churn between functions!**
- `steal_worker: UnsafeCell<Worker<AnalUnit>>`: Chase-Lev work-stealing deque handle for this thread.
- `active_stack: UnsafeCell<SmallVec<[AnalUnit; 16]>>`: this thread's exact active `AnalUnit` call stack for O(1) intra-thread cycle detection before ever touching `Fcu::wait_graph`.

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
1. **Record Dependee**: Insert the corresponding `Dependee` into `self.dep_sink` (deduplicated locally in O(1) via `FxHashSet<Dependee>`).
2. **Drive Single-Flight `UnitTable`**: Run `self.drive_unit(unit)` (§4.2) — lock-free fast path if already `Done` (1 atomic `Acquire` load!), or execute/steal/wait if `Unstarted`/`InProgress`.
3. **Return Immutable Reference**: Borrow directly from `DenseDeclTable`'s `OnceSlot` or `BodyIrStore` — zero clones!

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

In `Checker`, every local variable was scattered across 9 separate maps/sets (`locals`, `immutable`, `local_write_versions`, `local_type_views`, `code_values`, `pattern_codes`, `any_result_code_locals`, `open_staged_locals`, `open_member_locals`, `quote_holes`, `callable_type_inputs`, `open_pending_callables`, `pending_spread_inputs`).

In `UnitElab<'pt>`, all per-local metadata lives in a single dense `Vec<LocalSlot>` indexed by `LocalIdx(u32)` (~32 bytes/slot, 2 slots per cache line):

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

#### `LocalUndoLog`: Zero-Global-Mutation Speculative Probing

Flurry's bidirectional elaboration and candidate solving (`elaboration.md`, `candidate-solving.md`) frequently run speculative trials (`Probe`, `RetainCode`, `Commit`) for overload selection, numeric defaulting, optional-branch probing, and trait candidate disambiguation.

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
2. **O(delta) `rollback()`**: Replays `UndoOp` entries in reverse down to `log_pos` and truncates the `Vec`-backed local builders (`body_ops`, `match_plans`, `warnings`, `inf`, `ptc`).
3. **Never touches `Fcu`**: Monotonic global publications triggered during a probe (e.g., querying `pt.ensure_decl_sig(callee)` or interning a pure `TermId` in `SemanticPool`) are pure, immutable facts that remain valid regardless of whether the probe commits or rolls back — so **global rollback is mathematically unnecessary**.
4. **Non-Replayable Comptime Guard (`candidate-solving.md`)**: Any comptime execution with non-replayable effects (e.g., `meta.compilation.err`, host I/O, or committed builder publication) is **forbidden** while `self.undo.in_speculative_probe()` is true (returns `SpeculativeNonReplayable` blocker to candidate solver, deferring execution until the winning candidate commits).
5. **Fuel is Never Refunded**: `UnitBudgets` counters are excluded from `UndoCheckpoint`, preserving the invariant that failed probes still charge their work against the unit's budget.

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

### 3.2 Bucket B: Moved to `PerThread<'fcu>` (5 Fields)

| # | Line | Original Field | Original Type | New `PerThread<'fcu>` Location | Notes |
|---:|---:|---|---|---|---|
| 98 | L5728 | `active_required` | `BTreeSet<(n::LocalId, required::RootKind)>` | `PerThread::scratch.active_comptime_frames` | Per-thread comptime re-entrancy stack (`SmallVec`) |
| 99 | L5736 | `required_steps` | `u64` | `PerThread::stats.comptime_steps` (+ per-unit budget) | Cumulative per-thread work accounting, never refunded on probe rollback |
| 100 | L5784 | `incremental_jobs` | `Option<usize>` | `Fcu::scheduler.num_threads()` / `PerThread::tid` | Threadpool configuration; single code path for `1..=N` |
| 101 | L5565 | `active_body_declaration` | `Option<DeclarationId>` | `PerThread::active_unit` | Packed 64-bit `AnalUnit` identifying the active unit on this thread |
| 102 | L5566 | `active_implicit_call_site` | `Option<ImplicitCallSite>` | `PerThread::scratch.implicit_call_site` | Transient source-location cursor for `ImplicitPassing` during active call |

*(Exact count in Bucket B `PerThread<'fcu>` = **5 fields**.)*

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
| 117 | L5529 | `published_local_implementations` | `Vec<n::Implementation>` | `UnitElab::local_defs.local_impl_overlay` | Scoped local impls; NEVER mutates `Fcu::impl_index` |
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
| 237 | L5594 | `base_required_traits` | `RwLock<Option<(Weak<CheckedTraits>, SharedVec<n::Trait>)>>` | Obsolete miniature `nir::Package` staging cache for `prepare_required_root` (deleted completely in `03-body-ir-and-comptime.md`) |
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
| 258 | L5783 | `cached_upstream_bodies` | `Option<Arc<CachedUpstreamBodies>>` | Entire `FLUB` v5 / `UpstreamDeclarationWorld` / Phase A hydration plumbing replaced by zero-copy `.flimg` `mmap` packages (`04-downstream-no-package.md`) |
| 259 | L5785 | `flow_verified_required_functions` | `BTreeSet<DeclarationId>` | Replaced by uniform `pt.ensure_fn_verify(decl)` (`AnalUnit::FnVerify`) |
| 260 | L5786 | `checked_required_functions` | `CowArc<HashMap<(OwnerId, bool, bool), CachedRequiredFunction>>` | Obsolete `prepare_required_root` cache; `ComptimeVm` executes `pt.ensure_fn_body(decl)` directly |
| 261 | L5789 | `open_instance_stash` | `HashMap<Arc<InstanceKey>, StashedOpenBundle>` | Obsolete rollback-recovery stash for `GeneratedFunctions`; eliminated by content-addressed `OpenInstanceTable` |
| 262 | L5791 | `open_instance_stash_epoch` | `required::RequiredWorldEpoch` | Obsolete epoch invalidation stamp for `open_instance_stash` |
| 263 | L5792 | `shared_open_cache` | `Option<Arc<RwLock<parallel::SharedOpenCache>>>` | Obsolete worker-to-worker bundle replay cache; eliminated by unified `OpenInstanceTable` |
| 264 | L5793 | `early_inherent_index` | `Arc<OnceLock<EarlyInherentIndex>>` | Replaced by `Fcu::hir`'s syntactic head pre-index + on-demand `FrozenInherentIndex` |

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

**Why this granularity is optimal**:
- Separating `DeclSig`, `NominalHeader`, `NominalLayout`, `ConstVal`, `ImplHeader`, `FnBody`, and `FnVerify` eliminates artificial whole-world phase barriers (`interfaces_ready`, `bit_packed_validation_ready`, `Phase A -> Phase B`): a function body calling `foo()` only triggers `AnalUnit::DeclSig(foo)` during elaboration and `AnalUnit::FnVerify(foo)` during verification — NEVER waiting on unrelated items in the same package!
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
                                                              store(Release) + wake_all_waiters()
```

1. **Lock-Free Fast Path (95%+ of calls)**:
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
   Zero locks, zero hash allocations, 1 cache-line read!
2. **Claiming `Unstarted`**:
   - Thread `T` executes `slot.state.compare_exchange(UNSTARTED, encode_in_progress(T.tid, false, gen), Ordering::AcqRel, Ordering::Acquire)`.
   - On success, `T` pushes an RAII `InFlightGuard` (guaranteeing that even on Rust panic/unwind, `slot.state` transitions to `Poisoned` and all parked waiters are woken via `wake_all_waiters()`!).
   - `T` runs the unit provider on a stack-local `UnitElab<'pt>`, writes the finalized immutable result into `DenseDeclTable` / `BodyIrStore`, flushes `dep_sink` to `DepGraph`, executes `slot.state.store(encode_done(epoch, handle), Ordering::Release)`, and if `has_waiters` was set (checked via `swap(Release)`), drains `wait_head` and wakes every parked thread!
   - The `Release` store on `slot.state` pairs with readers' `Acquire` load, establishing a formal Rust happens-before edge so readers access `DenseDeclTable::OnceSlot` **completely lock-free**!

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
   - Re-verify `slot.state.load(Ordering::Acquire)` is still `InProgress { owner_tid }` (guards against races where `owner_tid` already finished).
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
   - If **no cycle**: record `wg.waiting_on[T.tid] = Some(WaitEdge { target_owner: owner_tid, target_unit: u_target, requester_unit: u_req })`, release `wait_graph` mutex, and enter the cooperative steal/park loop (§4.4). Clear `wg.waiting_on[T.tid] = None` when `u_target` finishes!
   - If **cycle found**:
     - Do **NOT** park (deadlock is provably impossible!).
     - **Deterministic Cycle Canonicalization**:
       - Extract the closed cycle set `C = [u_0, u_1, ..., u_{k-1}]` from `chain` + `T`'s local stack.
       - Rotate `C` so that `u_min = min(C)` (under `AnalUnit`'s deterministic `Ord` ordering) is first, yielding a **100% schedule-independent canonical cycle sequence**.
       - Emit the cycle diagnostic attached to `u_min` (deduplicated via `DiagnosticStore::record_cycle_once(u_min, canonical_cycle)` so even if both threads detect the cycle simultaneously, the exact same single diagnostic is emitted!).
       - Return `Err(ElabError::Cycle)` to unwind cleanly.

#### Benign Recursion vs True Semantic Cycles

| Dependency Pattern | Cycle? | Handling |
|---|---|---|
| Recursive `fn f()` calling `f()` | **No** | `FnBody(f)` depends on `DeclSig(f)`, NOT `FnBody(f)` |
| Mutually recursive structs `struct A { b: *B }`, `struct B { a: *A }` | **No** | Pointer field layout does not require `NominalLayout(B)`, only `NominalHeader(B)` |
| Mutually recursive `const A = B + 1; const B = A + 1;` | **Yes** | `ConstVal(A) <-> ConstVal(B)` detected deterministically by `WaitGraph` |
| Infinite by-value struct `struct A { b: B }; struct B { a: A }` | **Yes** | `NominalLayout(A) <-> NominalLayout(B)` detected deterministically by `WaitGraph` |
| Mutually recursive `fn f()` ↔ `fn g()` during `FnVerify` (cleanup/memory-effect fixed-point) | **Benign SCC** | `AnalUnit::FnVerify` explicitly handles intra-SCC mutual recursion via local Tarjan SCC fixed-point (`04-downstream-no-package.md`), never treating mutual call-graph cycles as fatal errors |

---

### 4.4 Work-Stealing & LPT Threadpool Integration (Zero Core Stalls)

Blocking an OS worker thread on a `Condvar` whenever it hits another thread's `InProgress` unit creates **thread starvation** (e.g., 8 workers all waiting on 1 slow `ConstVal` or `ImplBucket` while 400 independent `FnBody` units sit idle in the queue).

#### Cooperative Work-Stealing Wait Loop

`Fcu::scheduler` uses a **global LPT injector queue** plus **per-thread Chase-Lev work-stealing deques** (e.g., `crossbeam-deque`):

1. **Root Enqueue in LPT Order**:
   - At the start of body checking (`luna check` / `luna build` / `luna test`), all root units (`FnBody`, `ComptimeBlock`, `FnVerify`) are scored with the bounded HIR expression weight estimator (`hir_body_weight`, capped at 2,048 visited nodes, proven in `parallel.rs:1210`) and pushed into the global injector sorted **descending by weight (Longest Processing Time first)**.
   - Heavy functions (e.g., `json_kit/src/dom.fl` parser, `std` formatting/sorting generics) launch immediately at $t = 0$ on distinct cores, eliminating tail-latency stragglers!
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
   **Why clearing `waiting_on` around stolen work is sound**: While `T` runs `stolen_unit`, `T` is NOT blocked on `u_target`; if `stolen_unit` itself depends on `u_target` (or on `T`'s paused outer unit), `T`'s `active_stack` still contains `T`'s outer unit AND `WaitGraph` checks re-establish exact dependency causality without false positives or missed deadlocks!
   *(Specifically, `WaitGraph` stores `active_units: SmallVec<[AnalUnit; 8]>` per thread or checks `owner_tid` of any unit in `T`'s paused stack; to keep it dead-simple and 100% sound, `try_steal_ready_unit()` ONLY steals root `FnBody` / `FnVerify` / `CodegenUnit` work items that no header unit can ever depend on, guaranteeing that stolen work can NEVER form a cycle with a paused header/const unit!)*

---

### 4.5 Determinism Guarantees & Zero-Divergence `threads=1` vs `threads=N` Invariant

| Potential Non-Determinism Source | Old `Checker` + `parallel.rs` Workaround | New `Fcu` Structural Guarantee |
|---|---|---|
| Source declaration IDs | `OwnerId` from merged `hir::Package` | Deterministic pre-assigned `DeclId(u32)` ordered by `(topo PackageId, sorted FilePath, item source order)` before parallel phase |
| Generated / open-fn instance IDs | Worker-local `next` counter + `IdRemapper` + sequential merge | Content-addressed `OpenInstanceTable::get_or_intern(Hole-canonical OpenInstanceKey)` — **same key always yields same logical instance** |
| Synthesized `BuildStruct` / `BuildEnum` / `BuildNewtype` IDs | Global `DefinitionIdentities` counter (`mutated_global_world` fallback!) | Deterministic key `(parent_anal_unit, unit_local_seq)` — single-flight owner guarantees identical `local_seq` across any thread count |
| Temporary local IDs | Global `next_temporary_binding: u32` + `temp_shift` | Strictly unit-local `UnitElab::next_temp_local: u32` starting at `0` for every `AnalUnit` |
| Expansion provenance ranges | Global `Vec<ExpansionSource>` + `exp_shift` | Strictly unit-local `BodyIr::expansion_sources` |
| Global runtime origins (`&STATIC`, `&CONST`) | Global `next_runtime_id: u32` + `rt_remap` | Content-addressed `Fcu::runtime_origins` keyed by `GlobalRuntimeOrigin` |
| Diagnostic & warning order | Sequential merge order of `WorkerDelta::warnings` | Per-`AnalUnit` `DiagnosticStore` (modeled on Zig `Compilation.zig:4017-4056`); collected & sorted deterministically at report time by `(FileId, byte_start, byte_end, severity, AnalUnit, msg)` |
| Interned `TermId` numeric values | Thread-dependent `(tid << shift) | local_idx` | `TermId` raw integer values are NEVER serialized directly, NEVER hashed into semantic fingerprints (`HirItemHash` / `.flimg` hashes use structural content hashes / `StableDefHash128`), and NEVER used as map sort keys for codegen/diagnostics! |
| `threads=1` vs `threads=N` branch divergence | `if worker_count > 1 { parallel_check... } else { sequential... }` | **ZERO `if parallel` branches!** `threads=1` runs the exact same `Fcu` + `PerThread(tid=0)` + `UnitElab` + `UnitTable` code path as `threads=N` |

**Formal Equivalence Invariant**:
> For any input source tree $S$ and any thread counts $N_1 = 1, N_2 \ge 2$:
> 1. The set of diagnostics and warnings emitted (including exact order, spans, and notes) is **bit-identical**.
> 2. The set of elaborated `DeclId`s, `OpenInstanceKey`s, `FnVerificationSummary`s, and emitted LLVM IR / `.flimg` payloads is **semantically and structurally identical**.

---

## 5. Zig-Style Pooled `DepGraph` & Incremental Early-Cutoff

### 5.1 Complete `Dependee` Taxonomy

Combining Zig's `InternPool.Dependee` with Flurry's five-stage incremental funnel (`incremental-architecture.md`) and `compiler/query/src/push_pull.rs::SlotKey`:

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
    /// Elaborated trait header, member list, and phases.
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

**Batch Flushing During Parallel Elaboration**:
- While a thread elaborates an `AnalUnit`, it NEVER locks `DepGraph::inner` on every single `ensure_*` call!
- Instead, `UnitElab::dep_sink` collects unique `Dependee`s into a thread-local `FxHashSet<Dependee>` (just like Zig's `Sema.dependencies`).
- Only ONCE, when the `AnalUnit` finishes, does the thread acquire a short lock on `DepGraph::inner` to:
  1. Unlink any prior `DepEntry` chain for `unit` into `free_entries` (O(old_deps) pointer unlinks, zero frees),
  2. Allocate `new_deps.len()` entries from `free_entries` (or bump `entries.len()`) and splice them into each `Dependee`'s doubly-linked list.
- In cold non-incremental CLI runs (`luna check --no-cache`), `DepGraph` edge recording can be bypassed with a single branch (`if fcu.deps.track_edges`), reducing cold-build overhead to zero!

### 5.3 Push-Pull + `potentially_outdated` Refcount Early-Cutoff Algorithm

Adapted directly from Zig's `Zcu.zig:3050–3277` (`markDependeeOutdated`, `markPoDependeeUpToDate`, `markTransitiveDependersPotentiallyOutdated`, `findOutdatedToAnalyze`) combined with `dod-and-parallelism.md`'s 2-bit status bitmap:

1. **Stage 1–5 Input Diff → Push Phase (No Computation)**:
   - When a file is edited (e.g., 1 line inside `fn main()` in `complex/flurry`):
     - Stage 3–5 re-parses and re-lowers ONLY the changed item(s) in that file, producing `HeaderHirHash` and `BodyHirHash`.
     - If `HeaderHirHash` is unchanged and `fn main()` is opaque: ONLY `Dependee::SrcBodyHash(main)` is invalidated!
     - `mark_dependee_outdated(NotMarkedPo, SrcBodyHash(main))`:
       - Direct depender `FnBody(main)` moves to `outdated[FnBody(main)] = 0` and enters `outdated_ready` (status bit = `MaybeDirty`).
       - Transitive dependers (`FnVerify(main)`) enter `potentially_outdated` with `po_deps = 1` (status bit = `MaybeDirty`).
       - All 163 sysroot files and all other workspace modules remain **`Clean` (`0b00`)** — zero units touched!
2. **Pull + Early-Cutoff Phase (Parallel)**:
   - Worker threads pop units from `outdated_ready` (all guaranteed to have `po_deps == 0`, meaning all their upstream dependencies are already settled!).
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
   - If `outdated.is_empty()`: any remaining entries in `potentially_outdated` form closed cycles with zero changed roots — clear `potentially_outdated`, reset their status bits to `Clean`, and finish!
   - If `outdated_ready` is non-empty: dispatch all ready units in parallel (LPT-ordered)!
   - If `outdated` is non-empty but `outdated_ready` is empty (mutually recursive declarations): select the unit in `outdated ∪ potentially_outdated` with the highest depender fanout (skipping `FnBody` and `ComptimeBlock`), promote it to ready, and analyze it to break the cycle.

### 5.4 CSR + High-Bit Single-Edge Inline Disk Snapshot

When persisting incremental state to disk (`.flimg` / workspace incremental cache, per `dod-and-parallelism.md` §1.3), the live pooled `DepEntry` linked lists are compacted into a zero-copy **Compressed Sparse Row (CSR)** reverse-dependency section:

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

---

## 6. Eliminated Legacy Plumbing & Resource Budget

### 6.1 Files & Subsystems 100% Deleted by This Architecture

| Legacy File / Type | Approximate LOC | Why 100% Eliminated |
|---|---:|---|
| `compiler/elaboration/src/program/parallel.rs` (`fork_for_worker`, `WorkerDelta`, `IdRemapper`, `SharedOpenCache`, `SyncHirPackage`, `SyncBaseChecker`, `merge_delta_into_main`) | **3,638 LOC** | Replaced by ~450 LOC of `UnitTable` + `WaitGraph` + `WorkStealingPool` — single unified code path for `1..=N` threads! |
| `compiler/elaboration/src/program/world_cache.rs` (`UpstreamDeclarationWorld`, `PrebakedWorldIndices`, `OwnerRange`, Phase A/B hydration codec) | **2,755 LOC** | Replaced by zero-copy `mmap` `.flimg` upstream packages (`04-downstream-no-package.md`) + demand-driven `Fcu` |
| `compiler/elaboration/src/program/incremental.rs` (`CachedUpstreamBodies`, `FLUB` v5 cold body index, cursor-matching side-effect replay) | **3,504 LOC** | Replaced by `.flimg` + `DepGraph` PO early-cutoff (no global cursor coupling!) |
| `compiler/elaboration/src/program/checking_attempts.rs` (`UndoMatchPlans`, `UndoBTreeMap`, `UndoBTreeSet`, `UndoHashSet`, 7-layer global checkpointing) | **~1,100 LOC** | Replaced by ~250 LOC `UnitElab::LocalUndoLog` |
| `compiler/elaboration/src/program/generated_functions.rs` (`GeneratedFunctions::next`, `fork_shared`, `replay_bundle`) | **374 LOC** | Replaced by `OpenInstanceTable` (content-addressed Hole-normalized) |
| `TrackedMap`, `TrackedImplementations`, `CowArc`, `FilteredRequiredEntry`, `EarlyInherentIndex` in `program.rs` | **~450 LOC** | Replaced by `DenseDeclTable` (`ChunkedOnceSlab`) + `FrozenImplIndex` |
| `compiler/hir/src/lib.rs::Package::lazy_bodies` & whole-world HIR merge (`hir::definitions::fork_package`) | **~600 LOC** | Replaced by per-file immutable `HirStore` (`Arc<FileHir>` / `.flimg`) |
| **Total Legacy Concurrency/Caching Plumbing Removed** | **~12,400 LOC** | Replaced by ~1,800 LOC of clean, composable, zero-divergence FCU infrastructure |

### 6.2 Memory & Concurrency Budget (`complex/flurry`, 8–16 Cores)

| Component | Old `Checker` + `parallel.rs` (`complex/flurry`) | New `Fcu` Architecture (`complex/flurry`) | Reduction |
|---|---:|---:|---:|
| Semantic Types / Values | ~2.8 GB (`Arc<Term>` / `Box<Term>` heap trees + copies) | ~65 MB (`SemanticPool`, `01-semantic-pool.md`) | **43x** |
| HIR Storage | ~620 MB (merged `hir::Package` + materialized upstream bodies) | ~18 MB (workspace `FileHir`s + `mmap` sysroot `.flimg` demand-paged) | **34x** |
| Declaration Catalogs | ~480 MB (40+ `BTreeMap<OwnerId,_>` + `CowArc` forks across workers) | ~14 MB (`DenseDeclTable` SoA slabs, 1 shared copy!) | **34x** |
| Per-Thread Handle & Scratch (16 threads) | ~1.4 GB (16 forked `Checker`s + `WorkerDelta`s + `GeneratedFunctions` clones) | `16 × (64B PerThread + ~2 MB reusable BumpArena)` = **~32 MB** | **44x** |
| Open-Function Specializations | ~680 MB (2% cache hit rate due to call-site `RuntimeId`s + duplicate worker bundles) | ~12 MB (Hole-canonicalized >90% hit rate, single-flight dedup) | **56x** |
| `BodyIr` Peak In-Flight (`luna check`) | ~1.9 GB (entire `nir::Package` + 19x `cleanup_scratch_package` clones!) | **<= 24 MB** (bounded in-flight; each `BodyIr` dropped immediately after `FnVerify`!) | **79x** |
| `DepGraph` + `UnitTable` + Indices | ~180 MB (`BTreeMap` indices + `PushPullEngine` strings) | ~16 MB (16B pooled `DepEntry` + 2-bit bitmap + SwissTable indices) | **11x** |
| **Total Peak RSS (`luna check` cold)** | **8.06 GB** | **~181 MB** (well inside `<= 500 MB` budget!) | **44x** |

### 6.3 Cross-Document Constraints & Handoff Contracts

1. **Contract with `01-semantic-pool.md`**:
   - `SemanticPool::intern` takes `tid: ThreadId` from `PerThread<'fcu>` for lock-free thread-local chunk appends.
   - `InferenceTerm` with `MetaId` unification variables lives strictly in `UnitElab::inf` (`BumpArena`) and MUST freeze to `TermId` before writing to any `Fcu` slab (`DenseDeclTable`, `OpenInstanceTable`, `ComptimeMemoTable`).
   - `OpenInstanceKey` canonicalizes all call-site `RuntimeId`s to de Bruijn `Hole(u16)` so `OpenInstanceTable` deduplicates allocator-parameterized instantiations across call sites without conflating `TypeRef { core, env }`.
2. **Contract with `03-body-ir-and-comptime.md`**:
   - `ComptimeVm` operates directly on `pt: &mut PerThread<'fcu>` and `UnitElab::comptime_slots` — zero `nir::Package` staging, zero comptime pointers.
   - Pure comptime calls record `Dependee`s into `pt.dep_sink` and memoize into `Fcu::comptime_memo`.
   - `BodyIr` owns unit-local `match_plans`, `pattern_infos`, `expansion_sources`, and `env_params`, eliminating all global `Checker` side tables.
3. **Contract with `04-downstream-no-package.md`**:
   - `AnalUnit::FnVerify(target)` runs immediately after `AnalUnit::FnBody(target)` (or `OpenInstance`) on the same worker thread, producing `FnVerificationSummary` stored in `Fcu::decls.verify_summaries[decl]` and immediately releasing `BodyIr` in `luna check` mode.
   - Upstream `.flimg` archives map directly into `Fcu::hir`, `Fcu::pool`, `Fcu::decls`, `Fcu::impl_index`, and `Fcu::deps` (CSR snapshot) with zero deserialization and zero eagerly elaborated upstream declarations.
