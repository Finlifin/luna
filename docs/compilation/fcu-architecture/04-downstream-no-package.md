# 04 — Downstream Pipeline, Complete `nir::Package` Elimination, Streaming Codegen & `.flimg` Persistence

**Languages:** English · [简体中文](../../../i18n/zh-CN/docs/compilation/fcu-architecture/04-downstream-no-package.md)

> [!IMPORTANT]
> **Architecture Goal:** Completely delete `nir::program::Package` (zero residual wrappers or compatibility shims), cut `luna check` on `complex/flurry` from **22.51 s / 8.06 GiB** to **<= 1.10 s / <= 500 MiB (cold)** and **<= 150 ms (dirty-leaf)**, cut warm `luna test` on `json_kit` from **56 s** to **<= 1.8 s**, and eliminate the **16.4 s** single-module LLVM optimization bottleneck in `luna build`.
>
> **Companion Specifications:**
> - [`00-overview-and-roadmap.md`](00-overview-and-roadmap.md) — End-state FCU architecture overview, unified core handle contracts, and cross-document milestones.
> - [`01-semantic-pool.md`](01-semantic-pool.md) — `SemanticPool`, `TermId(u32)`, `SymId(u32)`, `ExtraSlice`, `RuntimeEnvId(u32)`, `DeclId(u32)`, `TypeRef { core, env }`, `1+31` position-independent handles, PTC/Layout/TypeId on `TermId`.
> - [`02-fcu-and-concurrency.md`](02-fcu-and-concurrency.md) — `Fcu`, `PerThread<'fcu>`, `UnitElab<'pt>`, `AnalUnit`, single-flight parallel query engine with cross-thread cycle detection, `DenseDeclTable`, `FrozenImplIndex`, `DepGraph`.
> - [`03-body-ir-and-comptime.md`](03-body-ir-and-comptime.md) — Flat SoA `BodyIr` (~16–24 B/node), `BodyIrRef<'a>`, direct `ComptimeVm` on `PerThread<'fcu>` + `BodyIr`, elimination of `prepare_required_root`.
>
> **Authoritative Semantic Contracts:** [`AGENTS.md`](../../../AGENTS.md) §5, [`docs/compilation/iir-and-codegen.md`](../iir-and-codegen.md), [`docs/compilation/dod-and-parallelism.md`](../dod-and-parallelism.md), [`docs/compilation/incremental-architecture.md`](../incremental-architecture.md), [`docs/compilation/runtime-dependent-types.md`](../runtime-dependent-types.md), [`docs/resource-management/memory-effects.md`](../../resource-management/memory-effects.md), [`docs/resource-management/reachability.md`](../../resource-management/reachability.md), [`docs/resource-management/drop-elaboration.md`](../../resource-management/drop-elaboration.md), [`docs/algebraic-effect-and-delimited-continuation/error-handling.md`](../../algebraic-effect-and-delimited-continuation/error-handling.md), [`docs/algebraic-effect-and-delimited-continuation/effect-abi.md`](../../algebraic-effect-and-delimited-continuation/effect-abi.md).

---

## 0. Executive Root-Cause Autopsy: Why `nir::Package` Breaks Performance & Memory

The upstream specifications (`01-semantic-pool.md`, `02-fcu-and-concurrency.md`, `03-body-ir-and-comptime.md`) replace heap-allocated `Term` trees, monolithic `Checker` snapshots, and AST-walking comptime interpretation with a lock-free `SemanticPool`, a parallel `Fcu` query engine, and flat Structure-of-Arrays (SoA) `BodyIr`. However, rebuilding only the frontend leaves more than two-thirds of end-to-end compile latency and memory consumption untouched if downstream passes still materialize, clone, verify, lower, or serialize a whole-world `nir::program::Package`.

Auditing the downstream pipeline across `compiler/luna`, `compiler/program_verification`, `compiler/materialization`, `compiler/iir`, and `compiler/middle` exposes **three structural bottlenecks** all rooted in `nir::program::Package` (`compiler/nir/src/program.rs:2642-2727`):

### 0.1 Bottleneck 1: The 14.2 s / +3.58 GiB `luna check` Catastrophe (`frontend.rs:328-477` + `cleanup.rs:2411-2750`)

In the legacy architecture, `nir::program::Package` bundles every declaration, body, attribute, synthetic enum, runtime instance, and lookup table of the primary package *plus* all upstream packages (including the 6-package sysroot: `builtin`, `meta`, `build`, `attrs`, `std`, `verification`) into one mutable whole-world value. Downstream verification cannot inspect one function in isolation without dragging the entire world along:

1. **Per-Worker Private World Clones:**
   - `check_nir_package_arc` collects all non-generic primary runtime functions (e.g., 19+ roots in `complex/flurry`) and spawns a worker pool where every worker gets a private `cleanup_scratch_package: Option<nir::program::Package>`, a private `checked_unconditional: BTreeSet<DeclarationId>`, and a cloned `InstantiationSession`.
   - Because `Package` is a single aggregate whose `enums`, `runtime_instances`, and `functions` vectors cannot be mutated concurrently without exclusive ownership, any worker that discovers a synthetic enum or instantiated helper must own a private copy of the whole package.
2. **Whole-Graph Re-Materialization per Primary Root:**
   - For **every** primary function, `check_classified_primary_function` calls `cleanup::prepare_checked_source_with_scratch` (or `check_borrowed_or_higher_order_function`, which runs up to 64 rounds to converge cleanup and higher-order call obligations).
   - Inside `prepare_source_impl` (`cleanup.rs:2507-2593`), each worker materializes the **entire transitive call graph** reachable from that root into a monolithic `iir::Package`, clones every `Function` AST into `local_runtime_instances`, and whenever a generated enum appears (`cleanup.rs:2572`, `frontend.rs:662`), executes `base_package.clone()` — deep-cloning the **entire world including the 6-package sysroot** per worker.
3. **Multiplicative Redundant Work Across Workers:**
   - Because `checked_unconditional` and `SessionCaches` are worker-private, 19 workers redundantly materialize, clone, text-region-analyze, and cleanup-verify the exact same shared `std`/`json_kit` helpers **19 times over**.
   - Asymptotically, if a primary package contains `R` roots and the shared transitive call graph has size `|G|`, verification work scales as `O(R × |G|)` and live memory scales as `O(W × |World|)` for `W` worker threads, rather than `O(|Primary| + |DirectDeps|)` time and `O(W × |SingleBody|)` memory.

### 0.2 Bottleneck 2: The 16.4 s Single-Module LLVM Opt & 56 s Warm `luna test` Catastrophe (`host/llvm.rs`, `host/tools.rs:1473-1549`, `testing.rs:1250-1399`)

Even after verification completes, code generation inherits the same whole-world aggregation model through `iir::Package`:

1. **Textual `.ll` Round-Trip and Single-Core Starvation:**
   - `host/llvm.rs` formats the entire reachable program (`builtin` + `std` + `json_kit` + `main`) into **one multi-megabyte textual LLVM IR `String`**, parses it back via `LLVMParseIRInContext` into **one `LLVMModuleRef`**, and runs `LLVMRunPasses` single-threaded on 1 core while 31 cores sit idle (`tools.rs:1535`).
   - Formatting millions of lines of ASCII IR and immediately re-lexing/re-parsing them into LLVM's C++ in-memory objects wastes both CPU cycles and hundreds of megabytes of transient string buffers before LLVM even begins optimization.
2. **Zero Cross-Run Native Artifact Reuse in `luna test`:**
   - `split_batched_cgu_modules` only exists as a textual post-split hack for batched tests and performs **zero cross-run `.o` / `.bc` caching**.
   - Every warm `luna test` run re-materializes, re-verifies, re-emits textual `.ll`, and re-optimizes the entire `std` + `json_kit` library from scratch, even when only one assertion in one test function changed.
   - Furthermore, error-returning test functions (`!E void`) mutate a cloned `Package` via `synthesize_error_test_adapter(&mut Package, ...)` and `synthesize_batch_test_root(&mut Package, ...)`, coupling test harness synthesis to whole-package mutation.

### 0.3 Bottleneck 3: Whole-World Serialization & Eager Upstream Deserialization (`package_cache.rs` + `nir::codec`)

1. **Eager Heap-Tree Decoding on Every Cold Start:**
   - Upstream packages are serialized via hand-written `BinaryWriter`/`BinaryReader` (`FLPK` / `FLUB` v1–v4), requiring eager decoding of thousands of unused upstream `Function`, `Term`, and `Expr` heap trees on every cold process start.
   - Even when a leaf file `main.fl` calls five functions from `std`, the process allocates and traverses entire deserialized AST/Term graphs for thousands of unrelated upstream declarations before type-checking the first statement of `main.fl`.
2. **No Hot/Cold Separation or OS Demand Paging:**
   - Function bodies, spans, doc comments, and reflection metadata are interleaved with hot lookup structures (exports, impl indices, signatures), preventing the operating system's virtual memory subsystem from paging in only the hot metadata actually touched during `luna check`.

### 0.4 Pipeline Transformation Overview

```mermaid
flowchart LR
    subgraph Old["Legacy Monolithic Pipeline (22.51s / 8.06 GiB)"]
        O1["Elaboration<br/>Whole-World nir::Package"] --> O2["frontend.rs:328-477<br/>19x full materialize +<br/>cleanup_scratch_package.clone()"]
        O2 --> O3["Monolithic iir::Package<br/>(deep-cloned Function trees)"]
        O3 --> O4["Single Textual .ll String<br/>1-core LLVM opt (16.4s)"]
        O4 --> O5["Single module.o -> ld"]
    end

    subgraph New["FCU Streaming Pipeline (<=1.1s / <=500 MiB cold, <=150ms dirty)"]
        N0[".flimg Zero-Copy mmap<br/>(Upstream Packages)"] --> N1["Fcu + PerThread<br/>Per-AnalUnit Parallel Elab"]
        N1 --> N2["Flat SoA BodyIr<br/>(~20 B/node)"]
        N2 --> N3["Per-Unit FnVerify<br/>(Demand Summary + Local SCC)<br/>Drop BodyIr in luna check!"]
        N3 --> N4["Per-Instance IirUnit<br/>(ABI-Shared MonoKey)"]
        N4 --> N5["Parallel Direct LLVM-C CGUs<br/>(.flobj / ThinLTO .flbc Cache)"]
        N5 --> N6["lld / mold Link (~40ms)"]
    end
```

### 0.5 Five Structural Invariants of the FCU Downstream Architecture

Every design decision in Sections 1–6 enforces five non-negotiable architectural invariants:

1. **Single Concurrent Source of Truth (`Fcu`):** No downstream pass ever clones a package, builds a snapshot catalog (`DeclarationSnapshot`, `BorrowedCatalog`, `ClosedDeclarations`), or constructs a miniature `Package`. All queries read immutable or single-flight-published tables in `Fcu` and `SemanticPool`.
2. **Modular Verification Boundaries Match Language Semantics:** Public interfaces (`pub fn`, `open fn`, `trait` methods, `case def`) are self-contained contracts (`AnalUnit::DeclSig`). Verification never walks across public boundaries into callee bodies; only same-module private helpers query callee `FnVerificationSummary` and form module-local Tarjan SCCs when mutually recursive.
3. **Streaming Body Lifetime:** Opaque runtime function bodies are elaborated in a thread-local bump arena, immediately verified on the same core while L1/L2 cache-hot, summarized into a 96-byte immutable `FnVerificationSummary`, and dropped immediately in `luna check` (or dropped per-CGU after `.flobj`/`.flbc` emission in `luna build`/`luna test`).
4. **Content-Addressed Incremental Artifacts at Both Levels:** Semantic metadata and verification summaries persist in 4 KiB page-aligned zero-copy `.flimg` archives; compiled machine code and ThinLTO bitcode persist in content-addressed `.flobj` / `.flbc` CGU artifacts keyed by canonical `IirUnit` + external ABI/behavior hashes.
5. **Zero Compatibility Shims:** `nir::program::Package` and `iir::Package` are deleted outright once vertical slices land. Maintaining an adapter that reconstructs a legacy `Package` would reintroduce the exact O(|World|) allocation and copying costs this architecture eliminates.

---

## 1. Complete Inventory & Replacement Map of `nir::Package` Consumers

### 1.1 Disposition of All 43 Fields of `nir::program::Package`

Every single field of `struct Package` (`compiler/nir/src/program.rs:2642-2727`) has an exact, superior home in `Fcu` / `SemanticPool` / `BodyIr` / `FnVerificationSummary`, or is deleted outright. **Zero fields require a compatibility wrapper.**

| # | Legacy `nir::program::Package` Field | New Owner & Representation | Notes / Why Better |
|---|---|---|---|
| 1 | `refinements: Refinements` | `Fcu::decl_table[DeclId].refinements` + `SemanticPool` | Per-decl interned `ExtraSlice` of predicate `TermId`s |
| 2 | `builtin_implementation_packages: BTreeSet<u64>` | `Fcu::pkg_table[PkgId].flags.is_builtin_impl_exempt()` | 1 bit in compact `PackageMeta` (covers the 6 builtin packages) |
| 3 | `package_metadata: BTreeMap<u64, PackageMetadata>` | `Fcu::pkg_table: Box<[PackageMeta]>` | Indexed by dense `PkgId(u16)` |
| 4 | `declaration_paths: Arc<BTreeMap<DeclarationId, CanonicalDeclarationPath>>` | `.flimg` `ColdMetaSection` / `Fcu::cold_meta` | Cold side-table indexed by `DeclId(u32)`; never touched on hot path |
| 5 | `target: Option<TargetData>` | `Fcu::target: Option<TargetData>` | Immutable per-FCU compilation target header |
| 6 | `tests: Vec<DeclarationId>` | `Fcu::pkg_table[PkgId].tests: Box<[DeclId]>` | Package-scoped test list (only primary package tested) |
| 7 | `function_parameters: SharedVec<FunctionParameters>` | `Fcu::decl_table[DeclId].sig` (`AnalUnit::DeclSig`) | Dense per-`DeclId` slot; lazily computed on demand |
| 8 | `runtime_instances: Vec<RuntimeInstance>` | `Fcu::open_instances` (`OpenInstanceTable`) + `Fcu::iir_units` | **Eliminates `local_runtime_instances` full-AST cloning** |
| 9 | `quote_templates: SharedVec<Function>` | `Fcu::body_store[DeclId]` (`BodyKind::QuoteTemplate`) | Flat SoA `BodyIr` stored by `DeclId` |
| 10 | `quote_identity_cursor: u32` | **DELETED** | Replaced by unit-local `(DeclId, local_idx)` (zero global counter coupling!) |
| 11 | `definition_identity_cursor: u32` | **DELETED** | `DeclId` pre-assigned deterministically by `(PkgId, FileId, ItemIdx)` |
| 12 | `internal_return_packets: BTreeSet<DeclarationId>` | `Fcu::decl_table[DeclId].flags.is_internal_return_packet()` | 1 bit on `DeclFlags` |
| 13 | `internal_return_empty_replacements: BTreeMap<(u32,u32), DeclarationId>` | `BodyIr::extra` (`OpFlag::EMPTY_RETURN_REPLACEMENT`) | Local to owning function's `BodyIr` |
| 14 | `expansion_sources: SharedVec<ExpansionSource>` | `Fcu::cold_meta.expansion_sources` (per-unit arena -> cold table) | Unit-local provenance, merged into cold table only on diagnostic/emit |
| 15 | `effects: SharedVec<effects::Declaration>` | `Fcu::decl_table[DeclId]` (`DeclKind::Effect`) | Dense per-`DeclId` effect declaration |
| 16 | `runtime_function_identities: Vec<RuntimeFunctionIdentity>` | **DELETED** | Existed solely for miniature `prepare_required_root` packages (`03`) |
| 17 | `open_function_identities: Vec<MethodLink>` | `Fcu::decl_table[DeclId]` (`DeclKind::OpenFn`) | Open fn candidates indexed directly by `DeclId` |
| 18 | `method_links: Vec<MethodLink>` | **DELETED** | Existed solely for miniature `prepare_required_root` snapshots |
| 19 | `normal_forms: SharedVec<normal_forms::Head>` | `Fcu::decl_table[DeclId]` (`DeclKind::NormalFormHead`) | Generic unexpanded NF head (no `Tuple`/`List` special-casing!) |
| 20 | `normal_form_results: BTreeMap<DeclarationId, Term>` | `Fcu::decl_table[DeclId].nf_result_ty: TermId` | 4-byte `TermId` |
| 21 | `dispatch_instances: SharedVec<DispatchInstance>` | `Fcu::dispatch_table` (demand-indexed by `(TraitId, Args, Subject)`) | Computed on demand per `(Trait, Subject)` instead of whole-world eager vec |
| 22 | `observed_associated_types: Arc<ObservedAssociatedTypes>` | `Fcu::assoc_table` (`AnalUnit::TraitAssoc`) | Single-flight per-`(ImplId, AssocDeclId)` query |
| 23 | `traits: SharedVec<Trait>` | `Fcu::decl_table[DeclId]` (`DeclKind::Trait`) | Dense `DeclId` lookup, O(1) vs O(N) linear scan! |
| 24 | `implementations: SharedVec<Implementation>` | `Fcu::impl_index: FrozenImplIndex` (SwissTable) + `DeclTable` | O(1) SIMD lookup by `(TraitId, TypeHeadId)` |
| 25 | `functions: SharedVec<Function>` | Split: `Fcu::decl_table[DeclId].sig` + `Fcu::body_store[DeclId]` | **Header/Body split**: signatures resident, bodies streamed & dropped! |
| 26 | `formed_nullary_nominals: FormedNullaryNominals` | `Fcu::decl_table[DeclId].flags.is_formed_nullary()` | 1 bit set by `AnalUnit::NominalLayout` |
| 27 | `structs: SharedVec<Struct>` | `Fcu::decl_table[DeclId]` (`DeclKind::Struct`) | Split into `NominalHeader` + `NominalLayout` |
| 28 | `newtypes: SharedVec<Newtype>` | `Fcu::decl_table[DeclId]` (`DeclKind::Newtype`) | Dense `DeclId` lookup |
| 29 | `alias_contracts: SharedVec<type_aliases::Contract>` | `Fcu::decl_table[DeclId]` (`DeclKind::TypeAlias`) | Dense `DeclId` lookup |
| 30 | `enums: SharedVec<Enum>` | `Fcu::decl_table[DeclId]` (`DeclKind::Enum`) | Generated enums interned directly in `Fcu::synthetic_decls` (NO `Package::clone()`!) |
| 31 | `statics: SharedVec<Static>` | `Fcu::decl_table[DeclId]` (`DeclKind::Static`) | Dense `DeclId` lookup |
| 32 | `definition_attributes: DefinitionAttributes` | `Fcu::decl_table[DeclId].attrs` | Inherited automatically by `OpenInstance` via `origin_decl: DeclId` (deletes `resolve_generated_definition_attributes` span hack!) |
| 33 | `member_attributes: MemberAttributes` | `Fcu::decl_table[DeclId].member_attrs` | Dense per-member attribute bitset |
| 34 | `volatile_storage: VolatileStorage` | `DeclFlags::VOLATILE` + `FieldFlags::VOLATILE` | 1 bit per decl/field (replaces `BTreeSet` lookup!) |
| 35 | `layout_alignments: LayoutAlignments` | `NominalLayout::align_override` + `FieldLayout::align_override` | Stored directly in `NominalLayout` |
| 36 | `match_plans: MatchPlans` | `BodyIr::match_plans` | Local to each function's `BodyIr` (freed when `BodyIr` drops!) |
| 37 | `safety_contracts: SafetyContracts` | `Fcu::decl_table[DeclId].safety_level` + `FnVerificationSummary` | Per-decl `SafetyLevel` enum (`Safe \| Verified \| Unsafe`) + `IS_SPEC` bit |
| 38 | `runtime_domains: BTreeMap<RuntimeId, Term>` | `SemanticPool::runtime_env_domains[RuntimeEnvId]` | Interned in `SemanticPool` |
| 39 | `global_runtime_deliveries: BTreeMap<RuntimeId, Expr>` | `Fcu::const_deliveries: ConcurrentMap<RuntimeEnvId, ConstDelivery>` | Per-const delivery (`ConstVal` / `StaticAddr` / `DefaultAllocator`) |
| 40 | `reflection_spans: ReflectionSpans` | `.flimg` `ColdMetaSection` / `Fcu::cold_meta.reflection_spans` | Demand-paged only when `meta.*` reflection inspects spans |
| 41 | `named_implementations: BTreeMap<DeclarationId, String>` | `Fcu::export_index` (`ExportSlot(Mod, Name)`) + `DeclFlags::NAMED_IMPL` | First-class export slot per `incremental-architecture.md` §3.3 |
| 42 | `impl_slot_keys: BTreeMap<DeclarationId, ImplSlotKey>` | `Fcu::impl_index: FrozenImplIndex` | Directly encoded in SwissTable key |
| 43 | `contract_boundaries: BTreeMap<DeclarationId, ContractBoundary>` | `Fcu::decl_table[DeclId].boundary: ContractBoundary` | 2 bits in `DeclFlags` (`Private \| Public \| CaseDef \| TraitMethod`) |

#### Architectural Taxonomy of the 43 Field Dispositions

Grouping the 43 fields by their new ownership class clarifies why the replacement removes both memory bloat and synchronization hazards simultaneously:

| Ownership Class | Legacy Field Numbers | Why the Legacy Form Failed | New Access Complexity & Concurrency Model |
|---|---|---|---|
| **Dense `DeclTable` & `PkgTable` Metadata** | #1, #2, #3, #5, #6, #7, #12, #15, #17, #19, #20, #23, #25 (sig), #26, #27, #28, #29, #30, #31, #32, #33, #34, #35, #37, #43 | Separate `BTreeMap` / `BTreeSet` / `SharedVec` lookups required O(log N) or O(N) scans and forced whole-package cloning on synthetic enum insertion. | **O(1)** direct array indexing by dense `DeclId(u32)` or `PkgId(u16)`; synthetic declarations append to lock-free `Fcu::synthetic_decls`. |
| **Concurrent Demand Indexes & SwissTables** | #8, #21, #22, #24, #39, #41, #42 | Eagerly populated whole-world vectors (`dispatch_instances`, `implementations`, `runtime_instances`) computed unused entries and blocked parallel workers. | **O(1)** SIMD SwissTable probes (`FrozenImplIndex`, `ExportSwissTable`) and single-flight demand queries (`OpenInstanceTable`, `assoc_table`, `dispatch_table`, `const_deliveries`). |
| **`SemanticPool` Interning** | #1 (predicates), #38 (`runtime_domains`) | Heap-allocated `Term` trees duplicated identical runtime domains and refinement predicates across functions and workers. | 4-byte `TermId` / `RuntimeEnvId` handles deduplicated lock-free across the entire compilation. |
| **Function-Local `BodyIr` Ownership** | #9, #13, #25 (body), #36 (`match_plans`) | Function-local lowering artifacts (`match_plans`, `internal_return_empty_replacements`) lived in global package maps and survived long after the owning function finished checking. | Co-located inside the owning function's flat SoA `BodyIr`; **freed in O(1)** when `BodyIr` drops after `FnVerify`. |
| **Cold Demand-Paged Metadata (`.flimg`)** | #4 (`declaration_paths`), #14 (`expansion_sources`), #40 (`reflection_spans`) | Eagerly deserialized into RAM on every compile even when zero diagnostics are emitted and no reflection span is queried. | Stored in `.flimg` Section 11 (`ColdMetaSection`); OS pages remain unmapped unless diagnostic rendering, debuginfo, or `meta.*` reflection touches them. |
| **Deleted Outright (4 Fields)** | #10 (`quote_identity_cursor`), #11 (`definition_identity_cursor`), #16 (`runtime_function_identities`), #18 (`method_links`) | Global mutable counters (#10, #11) broke multi-threaded determinism and made IDs order-dependent; #16 and #18 existed purely to stitch miniature `prepare_required_root` packages (`03-body-ir-and-comptime.md`). | Zero residual storage: `DeclId` is assigned deterministically from `(PkgId, FileId, ItemIdx)`, quote identities are unit-local `(DeclId, local_idx)`, and `ComptimeVm` executes directly on `Fcu`. |

> [!NOTE]
> **Eliminating the `resolve_generated_definition_attributes` Span Hack (Field #32):**
> Previously, generated runtime instances lost their link to source-level definition attributes (such as `^attrs.inline`, `^attrs.calling_convention`, or `^attrs.layout.align`) and had to recover them by matching `SourceSpan`s back against `nir::Package::definition_attributes`. Because every `OpenInstance` in `Fcu::open_instances` carries an immutable `origin_decl: DeclId`, downstream lowering reads `fcu.decl_table[inst.origin_decl].attrs` directly in O(1)—even for macro-generated or `quote`-expanded declarations whose spans overlap.

#### How Language-Level Attributes Map Directly to `DeclTable` Bits

Consider a typical low-level Flurry declaration combining visibility, alignment, volatile storage, and safety contracts:

```flurry
-- In module `hal.mmio`:
-- Every attribute and contract below maps to dense Pod metadata in the FCU
-- declaration table with zero package-global BTreeSet/BTreeMap lookups during
-- verification or codegen.

^attrs.layout.align(16)
pub struct RegisterBank {
    ^attrs.mem.volatile
    pub status: u32,
    pub control: u32,
}

-- `pub fn` sets the public contract boundary (2 bits in `DeclFlags`).
-- `unsafe` sets the unsafe safety tier (1 byte in `DeclTable`).
pub unsafe fn read_status(bank: *RegisterBank) -> u32 {
    -- Volatile field read reads the field's volatile bit directly from `NominalLayout`,
    -- clearing `NO_SYNC` in `FnVerificationSummary` without consulting a side-table.
    bank.status.*
}
```

In the legacy `nir::Package`, inspecting `read_status` required separate lookups into `safety_contracts`, `contract_boundaries`, `volatile_storage`, `layout_alignments`, `definition_attributes`, `member_attributes`, and `structs`. In `Fcu`, all seven properties reside inside two cache-line-friendly Pod entries: `fcu.decl_table[decl_id]` and `fcu.nominal_layout(register_bank_id)`.

---

### 1.2 Exhaustive Crate-by-Crate & Entry-Point Replacement Map

Every downstream crate and entry point currently taking `&nir::Package` (or `Arc<Package>`, `Cow<Package>`, `&mut Package`) is mapped below. Each replacement enforces strict single-flight concurrency and zero package cloning.

#### A. `compiler/luna` (Driver, Frontend, Cleanup, Host LLVM, Testing, Cache)

| File | Current `Package`-Consuming Entry Points | Replacement Signature & Architecture |
|---|---|---|
| `luna/src/frontend.rs` | `Artifact::Nir(Package)`, `check_nir_package_owned[_with_catalog]`, `check_nir_package_arc`, `check_classified_primary_function`, `check_borrowed_or_higher_order_function`, `check_nir_function_directly`, `collect_parameter_borrows` | `Artifact::Fcu(Arc<Fcu>)` (with S-expr display adapter `Fcu::display_nir()` for `--emit nir`); `check_fcu(fcu: &Fcu, primary_pkg: PkgId, jobs: usize)` dispatches all primary `AnalUnit::FnVerify(VerifyKey::Decl(d))` into the single-flight work-stealing pool. **Deletes** `cleanup_scratch_package`, `checked_unconditional`, `check_borrowed_or_higher_order_function`, and `check_nir_function_directly` (all unified into `FnVerify`). |
| `luna/src/cleanup.rs` | `prepare(&Package, ...)`, `prepare_checked_source`, `prepare_checked_source_with_scratch`, `prepare_source_impl`, `CopyCache::get_or_classify(&Package, ...)`, `trait_has_self_return(&Package, ...)`, `lower_method_call_cleanup` | **Split & Shrink by ~85%:** (1) Cleanup *verification* & `CleanupPlan` construction move into `program_verification::fn_verify` (`AnalUnit::FnVerify`), storing compact `CleanupPlanRef` in `FnVerificationSummary` with zero `Package` cloning. (2) `iir::cleanup::lower_cleanup_plan(pt: &mut PerThread<'_>, summary: &FnVerificationSummary)` lowers the already-verified plan directly into `IirUnit` instructions during IIR emission. `prepare_source_impl`'s 64-round whole-graph loop is **100% deleted**. |
| `luna/src/resources.rs` | `analyze(&Package, ...)`, `analyze_with_protocols`, `analyze_selected`, `ProtocolContext` (wrapping `ClosedDeclarations` + `Arc<Package>`) | `ProtocolContext` replaced by `Fcu::lang_items: LangItemsTable` (resolved once during `Fcu` initialization by `DeclId` with `Copy`/`Drop`/`Once` verified via `AnalUnit::DeclSig`). `analyze_in_fcu(pt: &mut PerThread<'_>, entry: DeclId)` calls `pt.ensure_fn_verify(VerifyKey::Decl(entry))` and returns the formatted `FnVerificationSummary` report. |
| `luna/src/protocols.rs` + `protocols/{source,splice,type_constructors}.rs` | `copy_delivery(&Package, ...)`, `analyze_moves(&Package, ...)`, `select_drop(&Package, ...)`, `check_drop_access(&Package, ...)`, `acquire_cleanup(&Package, ...)`, `analyze_cleanup(&Package, ...)`, `splice::protocol(&Package, ...)`, `type_constructors` | All take `pt: &mut PerThread<'_>` (or `fcu: &Fcu`) + `TermId` / `DeclId`. `copy_delivery` becomes a cached `Fcu` query `pt.ensure_copy_delivery(ty: TermId) -> CopyDelivery` backed by `FrozenImplIndex`. |
| `luna/src/execution.rs` | `interpret(&Package, ...)`, `interpret_effects_with_protocols`, `ReferenceSession`, `CheckedSession` | `interpret_in_fcu(pt: &mut PerThread<'_>, entry: DeclId, mode: ExecMode, fuel: u64) -> Result<ComptimeVal, String>`. For checked mode, runs `pt.ensure_fn_verify` + `pt.ensure_iir_unit` on demand and executes `ComptimeVm::exec_iir(pt, entry_unit)` directly against `Fcu` (`03`). |
| `luna/src/testing.rs` | `run[_filtered][_with_jobs](&Package, ...)`, `run_report*`, `synthesize_batch_test_root(&mut Package, ...)`, `run_native_tests` | `run_tests(fcu: &Fcu, pkg: PkgId, filter, mode, toolchain, jobs)` enumerates `fcu.pkg_tests(pkg)`. Error-returning tests (`!E void`) use an on-the-fly `IirUnit` test-harness shim (NO `Package::clone()` or `synthesize_error_test_adapter(&mut Package)`!). Native tests emit shared library CGUs + cached `.o`s + tiny test-shard CGU (see §3.2). |
| `luna/src/host/{mod,discard,intrinsic,test_entry,llvm,tools}.rs` | `llvm_ir*(&Package, ...)`, `Prepared`, `prepare_with_protocols`, `resolve_generated_definition_attributes(&Package, &iir::Package)`, `synthesize_error_test_adapter(&mut Package, ...)`, `host::intrinsic::*(Package)`, `llvm::emit(&iir::Package, ...)`, `Toolchain::compile_executable_in(ir: &str)` | Replaced by `host::build_native(fcu: &Fcu, entry: EntrySpec, opts: &HostBuildOptions) -> Result<NativeArtifact, String>`: (1) Ensures `FnVerify` + `IirUnit` closure for reachable `MonoKey`s, (2) partitions into deterministic CGUs (§3.2), (3) emits & caches `.o`/`.bc` in parallel via direct LLVM-C API, (4) links with `lld`/`mold`. `resolve_generated_definition_attributes` is deleted because `OpenInstance` inherits `origin_decl.attrs` in O(1). |
| `luna/src/package_cache.rs` + `incremental_funnel.rs` + `packages.rs` + `package_cli.rs` + `compilation_cache.rs` | Hand-written `FLPK`/`FLUB` v1–v4 `BinaryWriter`/`BinaryReader` codecs, `CachedParsedPackage`, `ElaboratedBase` codec, `Artifact::Nir(Package)` checks | Replaced by zero-copy `mmap` **`.flimg` Image Loader & Writer** (§4) + `CguArtifactCache` (§3.2) + `FcuSession` (resident in-memory `Fcu` for LSP/daemon & single-shot CLI). `incremental_funnel.rs` feeds Stage 1–5 hashes straight into `Fcu::dep_graph`! |
| `luna/src/invocation.rs` + `instantiation.rs` + `macro_host.rs` + `comptime_keys.rs` + `memoization.rs` + `text_regions.rs` | `PreparedInvocation(Arc<Package>)`, `MacroPackageSession(Arc<Package>)`, `instantiation::instantiate(&Package, ...)`, `MacroAstTypes::discover(&Package, ...)`, `comptime_keys::Protocol::prepare(&Package, ...)`, `memoization::Invocation::prepare(&Package, ...)`, `text_regions::analyze_in_package(&Package, ...)` | All operate directly on `Arc<Fcu>` + `PerThread<'_>`: macro providers load as immutable `.flimg`-backed `Fcu` packages; `MacroAstTypes` looks up `meta.ast` struct `DeclId`s in `ExportSwissTable` in O(1); `comptime_keys` & `memoization` unify into `Fcu::comptime_memo` (`03`); `text_regions` queries `pt.ensure_fn_verify(entry).text_region_summary`. |

#### B. `compiler/program_verification` & `compiler/verification_core`

| Crate / File | Current `Package`-Consuming Entry Points | Replacement Signature & Architecture |
|---|---|---|
| `program_verification/src/lib.rs` | `PackageSession<'a>(&'a Package)`, `SessionCaches` (with `freeze_for_workers` / `clone_for_worker` / `merge_worker_caches` delta plumbing) | **DELETED.** Replaced by stack-local `UnitVerify<'pt>` backed by `PerThread<'fcu>`'s bump arena. Cross-function summaries live in `Fcu::fn_summaries` (single-flight concurrent table); type layouts & copy classifications live in `Fcu` queries — zero worker cache cloning/merging! |
| `program_verification/src/flow.rs` | `validate_machine_operations(&Package, ...)`, `validate_machine_operations_with_jobs`, `validate_residual_contracts(&Package, ...)` | `flow::verify_unit(ctx: &mut UnitVerify<'_>, body: BodyIrRef<'_>) -> Result<FlowOutput, FlowError>` running strictly on one `BodyIr` + callee `DeclSig` contracts. Produces `flow_elisions: BitSet` (indices of proven `CheckPredicate`/overflow ops) without cloning any AST. |
| `program_verification/src/memory_effects/{mod,contracts,two_graph}.rs` | `verify_package(&Package)`, `verify_package_incremental`, `PackageOracle<'a>(&'a Package)` | `memory_effects::verify_unit(ctx: &mut UnitVerify<'_>, body: BodyIrRef<'_>) -> Result<MemoryEffectOutput, MemoryEffectError>`. `ContractOracle` is implemented directly by `FcuContractOracle<'pt>(&mut PerThread<'fcu>)`: reads `DeclSig` for `Public`/`TraitMethod`/`CaseDef` callees and `pt.ensure_fn_verify(callee)` (or local SCC lattice state) for `Private` callees! |
| `program_verification/src/moves.rs` + `moves/{operations,origins,effects,cleanup_memory,borrowed_code}.rs` | `analyze_in_package(&Package, ...)`, 10+ `analyze_in_package_with_*` overloads, `infer_callable_memory_with_*`, `callable_parameter_paths(&Package, ...)` | Single unified entry `moves::verify_unit(ctx: &mut UnitVerify<'_>, body: BodyIrRef<'_>, text_prov: TextProvenance) -> Result<MoveCleanupOutput, MoveError>` reading `BodyIrRef<'_>` + `Fcu` type/layout/copy queries + callee `FnVerificationSummary`. |
| `program_verification/src/copy.rs` & `drop.rs` + `drop/{plan,access,evidence}.rs` | `copy::acquire(&Package, &World, ...)`, `drop::select(&Package, ...)`, `drop::acquire_cleanup(&Package, ...)`, `drop::plan_cleanup_with_variants(&Package, ...)`, `drop::check_access(&Package, ...)` | `copy::query_delivery(pt: &mut PerThread<'_>, ty: TermId) -> Result<CopyDelivery, DiagId>` and `drop::plan_for_type(pt: &mut PerThread<'_>, ty: TermId, state: &OwnershipState) -> Result<CleanupPlan, DiagId>`. All trait/impl lookups hit `Fcu::impl_index` directly (no `&World` cloned from `Package`). |
| `program_verification/src/memory.rs` + `memory/{effects,borrowed_layout,borrowed_code,method_contracts,text_regions}.rs` | 54+ helper functions taking `Option<&Package>` (`input_pointer_fields`, `owned_path_type`, `infer_memory`, `infer_text_regions`, `reachable_contains_str`) | Take `fcu: &Fcu` (or `pt: &mut PerThread<'_>`) + `TermId`. `reachable_contains_str` becomes an O(1) bit check `body.flags.contains(BodyFlags::MENTIONS_STR)` + callee `summary.flags.contains(VerifyFlags::HAS_TEXT_PROVENANCE)`! |
| `program_verification/src/purity.rs` + `purity/observations.rs` | `verify_package(&Package, ...)`, `with_definition_bodies(&Package, ...)`, `validate_defaults(&Package, ...)` | `purity::verify_unit(ctx: &mut UnitVerify<'_>, body: BodyIrRef<'_>) -> Result<PurityTier, PurityError>` + `purity::verify_default_expr(pt: &mut PerThread<'_>, decl: DeclId, default_body: BodyIrRef<'_>)`. |
| `program_verification/src/behavior.rs` | `certify_iir_package(&mut iir::Package, ...)` (builds `GraphIndex` over whole `iir::Package`) | Computed **directly inside `FnVerify`** (for monomorphic functions) and refined per-`IirUnit` for specialized `MonoKey`s using callees' `FnVerificationSummary::behavior` — **zero post-pass whole-graph rescan**! |
| `program_verification/src/contracts.rs`, `declarations.rs`, `effect_usage.rs`, `observation_region.rs`, `optimization.rs`, `rejection.rs` | `PackageLookupIndexes`, `RuntimeInstanceIndex`, `declarations::Metadata(&Package)`, `elide_proven_checks(&mut Package)`, `effect_usage::check(&iir::Package, ...)`, `rejection::Memo` | `PackageLookupIndexes`/`Metadata`/`RuntimeInstanceIndex` **DELETED** (replaced by O(1) `Fcu::decl_table[DeclId]`). `optimization::elide_proven_checks` **DELETED** as a separate tree-cloning pass (check elisions are recorded as a `BitSet` during `flow::verify_unit` and applied zero-copy during `BodyIr -> IirUnit` lowering). `effect_usage` runs per-`BodyIr` / per-`IirUnit`. |
| `verification_core/src/lib.rs` | Already `Package`-free! Uses `PlaceId { owner: u64, local: u32 }` with `CONST_GLOBAL_OWNER_TAG` bit-hacks in `program_verification/src/lib.rs:23-76` | Upgrade `PlaceId` to `enum PlaceRoot { Local(u32), ConstGlobal(DeclId), StaticGlobal(DeclId), ExternalRaw(u32) }` (8 bytes, `Copy`, zero hash-folding collisions!). |

**Why Upgrading `PlaceId` to `PlaceRoot` Matters for Soundness:**
Previously, `program_verification/src/lib.rs:23-76` folded 64-bit declaration hashes into `PlaceId::owner` using a high-bit `CONST_GLOBAL_OWNER_TAG` mask to distinguish local bindings from constant globals. Replacing that bit-packing scheme with an explicit tagged `PlaceRoot` (`Local(u32)`, `ConstGlobal(DeclId)`, `StaticGlobal(DeclId)`, `ExternalRaw(u32)`) keeps the exact 8-byte `Copy` footprint while eliminating hash-collision aliasing between distinct declarations and making static-global mutation vs immutable-constant reads structurally distinct to the two-graph memory-effect verifier.

#### C. `compiler/materialization`, `compiler/iir`, `compiler/middle`, `compiler/interface`, `compiler/bitvec_opt`

| Crate / File | Current `Package`-Consuming Entry Points | Replacement Signature & Architecture |
|---|---|---|
| `materialization/src/{lib,staged,expansion,source_queries,captured_templates,query_budget,publication,dispatch_function}.rs` | `instantiate(&Package, &roots) -> iir::Package`, `instantiate_in_source(DeclarationSource, ...)`, `extend_with_types_in_session(InstantiationSession, ...)`, `PackageSurfaceNames(&Package)`, `resolve_method_for_invocation`, `DefinitionPublisher` | Replaced by **per-instance demand lowerer** `materialization::lower_mono_unit(pt: &mut PerThread<'_>, key: MonoKey) -> Result<IirUnit, DiagId>` (§3.1). `DeclarationSnapshot`, `BorrowedCatalog`, `PreparedCatalog`, `ClosedDeclarations`, and `InstantiationSession` are **100% deleted** — `Fcu` *is* the single concurrent source of truth! |
| `iir/src/{lib,effects,effect_values,storage,template_storage,type_links,staging,runtime_erasure}.rs` | `struct iir::Package` (20 monolithic `Vec`/`BTreeMap` fields), `IirSurfaceNames(&iir::Package)`, `IirLayoutWorld(&iir::Package)`, `Package::validate` | Replaced by **`IirUnit`** (per-`MonoKey` flat SoA unit, §3.1) + **`IirModuleView`** (lightweight handle slice referencing `Fcu` for nominals/vtables/statics). `verify_iir_unit(fcu: &Fcu, unit: &IirUnit)` validates each unit independently in parallel. `iir::Package` is **deleted**. |
| `middle/src/{lib,hir_package,hir_query,package_interface,queries}.rs` & `interface/src/lib.rs` | `Db<'sess>`, `ElaboratedPackage`, `HirPackageBox` (whole-world merged HIR), `CompilerInstance::hir_arena` | `middle::Db` and `ElaboratedPackage` are superseded by `Fcu` + `HirStore` (package/file-scoped HIR arenas owned per-file in `Fcu`, zero whole-world HIR merging!). `CompilerInstance` becomes a thin facade holding `Session` + `Arc<Fcu>` + `Vfs`. |
| `bitvec_opt/src/*.rs` & `luna/src/host/llvm/bitvec_opt_bridge.rs` | `bitvec_opt` is already `Package`-free; `bitvec_opt_bridge.rs` reads `&iir::Package` & `&nir::program::Expr` | `bitvec_opt_bridge.rs` lowers structured `IirOp::BitVec*` regions directly from `&IirUnit` into `bitvec_opt::Region`, preserving `BehaviorBoundary`, with synthesis results cached in `Fcu::bitvec_synth_cache` (content-addressed by canonical `Region` hash + `TargetProfile`). |
| Supporting upstream crates (`nir`, `type_resolution`, `ptc`, `intrinsic`, `comptime_interpretor`, `elaboration`) | `nir::{layout,type_id,phases,normal_forms,copy_budget,reachable,completed_values}`, `type_resolution::{dispatch,implementation,capabilities,associated}`, `ptc::declaration_theory`, `intrinsic::LangItems::bind_source_traits(&Package, ...)`, `comptime_interpretor::Interpreter::new(&Package)` | Aligned with `01`/`02`/`03`: `LayoutWorld` & `TypeIdWorld` implemented directly for `&Fcu`; `type_resolution` & `ptc` query `&Fcu` / `SemanticPool` directly; `LangItems` binds `DeclId`s from `Fcu::export_index`; `comptime_interpretor` runs directly on `PerThread<'fcu>` + `BodyIr`; `nir::program::Package`, `nir::phases::*`, `nir::copy_budget::clone_reachable_declaration_source`, and `nir::codec` are **100% deleted**. |

#### D. Clean Acyclic Downstream Crate Layering & Anti-Regression Boundaries

Deleting `nir::program::Package` and `iir::Package` restores a strict acyclic dependency DAG across compiler crates, eliminating the legacy circular coupling where `program_verification` operated on both `nir::Package` and `iir::Package` while `luna::cleanup` bounced back and forth between them:

```mermaid
flowchart TD
    SP["semantic_pool<br/>(TermId, SymId, TypeRef, ExtraSlice)"] --> BI["body_ir<br/>(Flat SoA BodyIr, BodyIrRef)"]
    SP --> FCU["fcu<br/>(Fcu, PerThread, DenseDeclTable, FrozenImplIndex, DepGraph)"]
    BI --> FCU
    FCU --> PV["program_verification + verification_core<br/>(UnitVerify, FnVerificationSummary, Local Tarjan SCC)"]
    FCU --> MAT["materialization<br/>(lower_mono_unit, MonoKey, PhysicalCodegenKey)"]
    PV --> MAT
    MAT --> IIR["iir<br/>(IirUnit, IirModuleView, verify_iir_unit)"]
    IIR --> BV["bitvec_opt<br/>(Region Synthesis + Cache)"]
    IIR --> HOST["luna::host + testing<br/>(CGU Partitioner, Direct LlvmCapi, .flobj/.flbc Cache)"]
    FCU --> FLIMG["luna::flimg<br/>(FlimgWriter, MappedFlimg Zero-Copy mmap)"]
    PV --> FLIMG
```

Four hard architectural boundaries are enforced via Cargo workspace dependencies:
1. **`program_verification` never depends on `iir`:** All resource, move, cleanup, flow, text-region, purity, and LLVM behavior certification runs directly on `BodyIrRef` + `Fcu` and publishes `FnVerificationSummary`. Post-IIR whole-program re-verification (`certify_iir_package`) is structurally impossible to reintroduce.
2. **`iir` never depends on `nir::Package`:** `IirUnit` references types and nominal layouts exclusively through `TermId`, `TypeRef`, `DeclId`, and `&Fcu`.
3. **`luna::flimg` depends on `fcu` + `program_verification` summaries only:** `.flimg` persistence serializes flat Pod structures directly from `Fcu`, `SemanticPool`, `BodyIr`, and `FnSummaryTable` — never invoking `materialization` or `iir` during `luna check`.
4. **`luna::host` consumes verified `IirUnit`s only:** LLVM-C IR emission never inspects source HIR, ASTs, or legacy `nir::program::Expr` trees; all attributes come straight from `IirUnit::behavior` and `IirUnit::separated_params`.

### 1.3 S-Expression `Display` Compliance & Diagnostic Inspectability

> [!NOTE]
> **S-Expression `Display` Compliance (`AGENTS.md` §5):** Every new IR and certificate type (`FnVerificationSummary`, `CleanupPlan`, `IirUnit`, `CguPlan`, `FlimgHeader`) implements a deterministic Lisp-style S-expression formatter via `struct DisplayWithFcu<'a, T>(&'a Fcu, &'a T)` (and standalone `Display` where context-free), with properly escaped strings/symbols and canonical ordering, preserving full `--emit nir` / `--emit iir` / debug-dump inspectability after `nir::Package` is deleted.

To guarantee snapshot-test stability and zero ambiguity across runs:

1. **Canonical Traversal Order:** `Fcu::display_nir()` iterates declarations in deterministic `(PkgId, FileId, ItemIdx)` order (matching `DeclId` order) rather than hash-map iteration order. `IirUnit` dumps sort outgoing `callees`, `vtables`, `nominals`, and `statics` by canonical mangled symbol or `StableDefHash128`.
2. **Context-Free vs Pool-Backed Formatting:**
   - Self-contained structures (`FlimgHeader`, `SectionEntry`, `VerifyFlags`, `SafetyLevel`, `PurityTier`, `MemoryEffect`, `ContractBoundary`) implement standard `fmt::Display` directly.
   - Pool-referencing structures (`FnVerificationSummary`, `CleanupPlan`, `IirUnit`, `CguPlan`) implement `DisplayWithFcu<'a, T>`, resolving `TermId`, `DeclId`, and `SymId` through `Fcu` and `SemanticPool` without allocating intermediate AST trees.
3. **Strict Escaping:** Every string literal and non-identifier symbol is quoted and escaped (`\"`, `\\`, `\n`, `\t`, `\xNN`) so S-expression dumps remain machine-parseable by tooling and regression harnesses.

---

## 2. Per-`AnalUnit` Streaming Resource, Cleanup & Memory-Effect Verification (`FnVerify`)

### 2.1 Why Whole-Program Verification Collapses to Per-`AnalUnit` Streaming

Flurry's language design already guarantees modular verification boundaries ([`docs/compilation/incremental-architecture.md`](../incremental-architecture.md) §3.1, [`docs/resource-management/memory-effects.md`](../../resource-management/memory-effects.md), [`docs/resource-management/reachability.md`](../../resource-management/reachability.md)):

- **Public interfaces are self-contained:** `pub fn`, `open fn`, `trait` methods, and `case def` **never** infer `outcomes`, `&r T` reachability, error rows, or algebraic effect rows from their bodies across module/package boundaries. Callers verify strictly against the callee's declared signature (`AnalUnit::DeclSig`).
- **Private helpers are module-local:** Same-module private helpers and closures may infer footprints and reachability, so callers depend on the callee's **`FnVerificationSummary`** (`AnalUnit::FnVerify`).
- **Generic & `open fn` specializations:** Generic templates are checked structurally at definition time (for well-typedness, syntactic safety, and signature contracts), and their concrete monomorphized instances (`OpenInstanceId`) or non-generic primary functions run full `FnVerify` once per canonical `VerifyKey` — shared across the entire `Fcu` via single-flight deduplication.

```rust
/// Canonical verification work unit identity inside `Fcu`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VerifyKey {
    /// Non-generic runtime function, method, static initializer, or test body.
    Decl(DeclId),
    /// Concrete monomorphized / open-fn / quote-expanded runtime instance.
    Instance(OpenInstanceId),
    /// Per-type Drop obligation & cleanup plan verification (`Drop` for `TermId`).
    DropGlue(TermId),
}
```

#### Modular Boundary Semantics in Flurry

The following Flurry module illustrates all three verification regimes (`Public` boundary isolation, `Private` inferred summary, and mutually recursive `Private` Tarjan SCC) together with an explicit rejection boundary:

```flurry
-- Module `codec.json_scanner`

enum ParseErr {
    UnexpectedEof,
    InvalidToken,
    DepthLimitExceeded,
}

struct Cursor {
    pub bytes: *u8,
    pub len: usize,
    pub pos: usize,
}

-- 1. PUBLIC BOUNDARY (public contract boundary):
--    Callers outside or inside this module check ONLY against `DeclSig`.
--    Editing the body below (while keeping the signature identical) NEVER
--    invalidates any caller's `FnVerify` unit.
pub fn scan_document(cursor: *Cursor) -> !ParseErr u64
where outcomes read(cursor.*) and write(cursor.pos)
{
    parse_value(cursor, 0)
}

-- 2. MUTUALLY RECURSIVE PRIVATE HELPERS (private contract boundary):
--    Neither function carries an explicit `outcomes` clause; their memory
--    footprints and reachability are inferred via a module-local 2-node
--    Tarjan SCC fixed-point. Because they form a cycle, both automatically
--    receive `TERMINATES = false` (no LLVM `willreturn`) and `purity_tier <= P4`.
fn parse_value(cursor: *Cursor, depth: u32) -> !ParseErr u64 {
    if depth > 128 {
        return error ParseErr.DepthLimitExceeded;
    }
    if cursor.pos.* >= cursor.len.* {
        return error ParseErr.UnexpectedEof;
    }
    let ptr: *u8 = cursor.bytes.*; -- reads cursor pointer slot
    let _ = ptr;
    let next = cursor.pos.* + 1;
    cursor.pos.* = next;
    parse_array(cursor, depth + 1)
}

fn parse_array(cursor: *Cursor, depth: u32) -> !ParseErr u64 {
    if cursor.pos.* >= cursor.len.* {
        return 1;
    }
    let elem = parse_value(cursor, depth + 1)!;
    elem + 1
}
```

Now contrast this with an **invalid public boundary** that violates its declared contract:

```flurry
-- REJECTED AT CALLEE'S OWN `FnVerify` UNIT (never leaks unsoundness to callers):
pub fn peek_pos(cursor: *Cursor) -> usize
where outcomes read(cursor.pos)
{
    -- ERROR [E7301]: undeclared write to `cursor.pos` violates declared `outcomes`.
    -- Callers of `peek_pos` remain verified solely against `reads(cursor.pos)` and
    -- do NOT need to inspect this body; `FnVerify(Decl(peek_pos))` rejects the
    -- callee independently in parallel!
    cursor.pos.* = cursor.pos.* + 1;
    cursor.pos.*
}
```

This boundary guarantee is what collapses verification from `O(R × |G|)` to `O(|Unit|)`: every `pub fn`, `trait` method, and `case def` acts as a hard firewall cutting the verification dependency graph into tiny, independently parallelizable islands.

---

### 2.2 `FnVerificationSummary`: Compact Immutable Per-Function Certificate

Stored densely in `Fcu::fn_summaries` (and verbatim in `.flimg`'s `FnSummarySection`), each verified function publishes a tiny, immutable, `#[repr(C)]`-compatible certificate whose fixed header is **exactly 96 bytes** (1.5 cache lines, zero implicit padding, zero heap pointers):

```rust
/// Bitflags packed into a single `u32` (4 bytes) inside `FnVerificationSummary`.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct VerifyFlags(pub u32);

impl VerifyFlags {
    pub const IS_PURE: u32               = 1 << 0;
    pub const IS_UNSAFE: u32             = 1 << 1;
    pub const IS_SPEC: u32               = 1 << 2;
    pub const HAS_TEXT_PROVENANCE: u32   = 1 << 3; // true iff body or callee touches `str`
    pub const TERMINATES: u32            = 1 << 4; // LLVM `willreturn` (never set on P4 loops/SCCs)
    pub const NO_TRAP_OR_UNWIND: u32     = 1 << 5; // LLVM `nounwind` (cleared on any unelided check/trap)
    pub const NO_FREE: u32               = 1 << 6; // LLVM `nofree`
    pub const NO_SYNC: u32               = 1 << 7; // LLVM `nosync` (cleared on volatile/atomic)
    pub const MAY_ABORT_OOM: u32         = 1 << 8; // DefaultAllocator OOM -> runtime_abort()
    pub const HAS_NON_DIRECT_EFFECT: u32 = 1 << 9; // requires delimited continuation / control ABI
    pub const HAS_DYNAMIC_CALL: u32      = 1 << 10;
    pub const CONSERVATIVE_FALLBACK: u32 = 1 << 11; // budget exhausted -> conservative P0 behavior
    pub const AFFINE_ONCE_VERIFIED: u32  = 1 << 12; // all Once/affine obligations discharged
    pub const NEEDS_DROP_GLUE: u32       = 1 << 13; // body has >= 1 non-trivial cleanup site
}

/// 1-byte Pod enum encodings (stored as `RawTag(u8)` on disk in `.flimg`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SafetyLevel { Safe = 0, Verified = 1, Unsafe = 2 }

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PurityTier { P0 = 0, P1 = 1, P2 = 2, P3 = 3, P4 = 4, P5 = 5 }

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MemoryEffect { None = 0, ArgMemRead = 1, ArgMemReadWrite = 2, ReadOnly = 3, Unknown = 4 }

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ContractBoundary { Private = 0, Public = 1, CaseDef = 2, TraitMethod = 3 }

/// Compact immutable verification certificate stored in `Fcu` and `.flimg`.
/// Fixed header size: 96 bytes (1.5 cache lines), explicit padding, zero heap pointers!
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FnVerificationSummary {
    /// 128-bit content hash of this summary for `DepGraph` `Dependee::FnSummary` Early Cutoff.
    pub summary_hash: [u8; 16],
    pub flags: VerifyFlags,
    pub safety_level: u8,         // SafetyLevel
    pub purity_tier: u8,          // PurityTier
    pub memory_effect: u8,        // MemoryEffect
    pub boundary: u8,             // ContractBoundary
    /// Certified bounded stack frame estimate in bytes (for `Op::ReflectUnary(BoundedStackBytes)` in `03`).
    pub stack_bytes: u32,
    /// `0 = Unbounded/Recursive`, `1 = ExactBounded`, `2 = UpperBounded`.
    pub stack_bound_kind: u8,
    pub _pad0: [u8; 3],

    /// Canonical interned error row & algebraic effect row (strictly separate ABIs!).
    /// `TermId::EMPTY_ROW` when absent.
    pub error_row: TermId,
    pub effect_row: TermId,

    /// Compact payload slices in `Fcu::summary_extra: [u32]` (all zero-length if empty):
    /// 1. Two-graph effect footprint (reads / writes / kills / allocs over param & view slots).
    pub footprint: ExtraSlice,
    /// 2. Return reachability edges (`&r T`: param_slot + field_path -> return dependency).
    pub reachability: ExtraSlice,
    /// 3. Per-param `PointerParamAttrs` + `AffineParamDisposition` (`Copy | Move | BorrowRead | BorrowMut`)
    ///    + proven `separated(param_i, param_j)` pairs for LLVM `noalias`.
    pub param_contracts: ExtraSlice,
    /// 4. Verified cleanup plan: list of `(body_node_idx: u32, CleanupAction)` + required `DropGlue(TermId)` roots.
    pub cleanup_sites: ExtraSlice,
    /// 5. Proven check-elision bitset (indexed by `BodyIr` instruction index: proven `CheckPredicate` / overflow).
    pub flow_elisions: ExtraSlice,
    /// 6. Text region summary (empty unless `VerifyFlags::HAS_TEXT_PROVENANCE` is set).
    pub text_regions: ExtraSlice,
    /// 7. Callsite-specific behavior overrides (for indirect calls & direct effect handlers).
    pub callsite_behaviors: ExtraSlice,
}
```

#### Exact Byte Layout Verification (`size_of::<FnVerificationSummary>() == 96`, `align_of == 4`)

Because `FnVerificationSummary` is memory-mapped directly from `.flimg` Section 8 without deserialization, every byte offset and padding byte is fixed and verified by a compile-time static assertion (`const _: () = assert!(size_of::<FnVerificationSummary>() == 96);`):

| Byte Offset | Field | Type | Size (B) | Notes / Invariants |
|---|---|---|---:|---|
| `0..16` | `summary_hash` | `[u8; 16]` | 16 | `xxh3_128` over scalar contract fields (`flags`, `safety_level`, `purity_tier`, `memory_effect`, `boundary`, `stack_bytes`, `stack_bound_kind`, canonicalized `error_row`/`effect_row`) + the 5 externally observable `summary_extra` slices (`footprint`, `reachability`, `param_contracts`, `text_regions`, `callsite_behaviors`), explicitly **excluding** internal `BodyIr` index slices (`cleanup_sites`, `flow_elisions`). |
| `16..20` | `flags` | `VerifyFlags(u32)` | 4 | Bitmask of 14 defined bits; bits `14..31` MUST be `0` (validated on `.flimg` read). |
| `20` | `safety_level` | `u8` (`RawTag`) | 1 | Valid range `0..=2` (`Safe`, `Verified`, `Unsafe`). |
| `21` | `purity_tier` | `u8` (`RawTag`) | 1 | Valid range `0..=5` (`P0..=P5`). |
| `22` | `memory_effect` | `u8` (`RawTag`) | 1 | Valid range `0..=4` (`None`, `ArgMemRead`, `ArgMemReadWrite`, `ReadOnly`, `Unknown`). |
| `23` | `boundary` | `u8` (`RawTag`) | 1 | Valid range `0..=3` (`Private`, `Public`, `CaseDef`, `TraitMethod`). |
| `24..28` | `stack_bytes` | `u32` | 4 | Certified stack frame byte estimate; answers `Op::ReflectUnary(BoundedStackBytes)` (`03-body-ir-and-comptime.md`). `0` when `stack_bound_kind == 0`. |
| `28` | `stack_bound_kind` | `u8` (`RawTag`) | 1 | `0 = Unbounded/Recursive`, `1 = ExactBounded`, `2 = UpperBounded`. |
| `29..32` | `_pad0` | `[u8; 3]` | 3 | Explicit zero-initialized padding (`[0, 0, 0]`) so `summary_hash` is byte-deterministic across compilers/platforms. |
| `32..36` | `error_row` | `TermId(u32)` | 4 | Canonical error row (`!E T` transport); `TermId::EMPTY_ROW` when infallible. |
| `36..40` | `effect_row` | `TermId(u32)` | 4 | Canonical algebraic effect row (`#[Eff]`); strictly disjoint ABI from `error_row`. |
| `40..48` | `footprint` | `ExtraSlice` | 8 | `{ start: u32, len: u32 }` into `summary_extra: [u32]`. |
| `48..56` | `reachability` | `ExtraSlice` | 8 | `{ start: u32, len: u32 }` into `summary_extra: [u32]`. |
| `56..64` | `param_contracts` | `ExtraSlice` | 8 | `{ start: u32, len: u32 }` into `summary_extra: [u32]`. |
| `64..72` | `cleanup_sites` | `ExtraSlice` | 8 | `{ start: u32, len: u32 }` into `summary_extra: [u32]`. |
| `72..80` | `flow_elisions` | `ExtraSlice` | 8 | `{ start: u32, len: u32 }` into `summary_extra: [u32]`. |
| `80..88` | `text_regions` | `ExtraSlice` | 8 | `{ start: u32, len: u32 }` into `summary_extra: [u32]`. |
| `88..96` | `callsite_behaviors` | `ExtraSlice` | 8 | `{ start: u32, len: u32 }` into `summary_extra: [u32]`. |
| **Total** | | | **96** | **Zero heap pointers, zero implicit padding, 100% Pod.** |

#### Encoding of the Seven `summary_extra` Payload Slices

Every non-empty `ExtraSlice` points to a contiguous, deterministically sorted `[u32]` slice inside `Fcu::summary_extra` (or `.flimg` Section 8's `summary_extra`). Empty slices always carry `{ start: 0, len: 0 }`:

1. **`footprint`:** Packed effect atoms `(kind_tag: u8, param_or_view_slot: u16, path_depth: u8)` followed by `path_depth` field-index words (`u32`), sorted lexicographically by `(kind_tag, slot, field_path)`. Covers `reads`, `writes`, `kills`, and `allocs` over parameter slots and memory-view predicates.
2. **`reachability`:** Pairs of `(return_projection_path, source_param_slot, source_field_path)` encoding `&r T` provenance edges from input pointer/slice/view paths to the return value (including nested fields inside returned structs/enums).
3. **`param_contracts`:** Header word `[param_count: u16 | separated_pair_count: u16]`, followed by `param_count` packed parameter descriptors (`PointerParamAttrs` bits: `readonly`, `nonnull`, `nocapture`/`captures(none)`, `dereferenceable_bytes` + `AffineParamDisposition`: `Copy | Move | BorrowRead | BorrowMut`), followed by `separated_pair_count` canonical sorted pairs `(param_i: u16, param_j: u16)` with `param_i < param_j` that directly feed LLVM `noalias` emission.
4. **`cleanup_sites`:** Sorted list of `(body_node_idx: u32, action_header: u32, payload_words...)` recording every verified scope-exit, overwrite, early-return, error-propagation, and unwind cleanup action (`Invoke(drop_mono_or_decl)`, `Release`, `DropTraitObject`, `SwitchVariant`, `IfConstructed`), followed by the deduplicated list of required `DropGlue(TermId)` roots.
5. **`flow_elisions`:** Compact little-endian `u32` word bitset indexed by `BodyIr` instruction index (`word = idx / 32`, `bit = idx % 32`). Bit `i == 1` certifies that `BodyIr` instruction `i` (a `CheckPredicate`, division-by-zero guard, shift-width guard, or integer overflow guard) was formally proven redundant by scalar flow analysis and may lower to condition-preserving `IirOp::Discard` without re-running analysis.
6. **`text_regions`:** Always empty (`len == 0`) unless `VerifyFlags::HAS_TEXT_PROVENANCE` is set. When populated, stores verified `str` buffer-ownership dependencies mapping output/stored text slices to input buffer lifetimes so callers can verify text safety without walking callee bodies.
7. **`callsite_behaviors`:** Sorted list of `(body_node_idx: u32, behavior_bits: u32)` providing per-callsite overrides for indirect calls (closures, function pointers, trait object calls) and direct-passing algebraic effect handlers where the callsite enjoys stronger guarantees than the general callee signature.

#### Canonical `summary_hash` & Early Cutoff Invariant

`summary_hash` is computed over the externally observable contract of the certificate — **excluding** absolute `ExtraSlice::start` offsets (which depend on concurrent arena append order across worker threads!) and **excluding** internal `BodyIr`-indexed slices (`cleanup_sites` and `flow_elisions`) so that internal body refactors do not disturb callers. Specifically, the hash feeds:
1. All scalar contract fields (`flags`, `safety_level`, `purity_tier`, `memory_effect`, `boundary`, `stack_bytes`, `stack_bound_kind`, canonicalized `StableTermHash` of `error_row` and `effect_row`);
2. For each of the 5 externally observable payload slices (`footprint`, `reachability`, `param_contracts`, `text_regions`, `callsite_behaviors`) in fixed order: its `len: u32` followed by its canonicalized payload words.

Consequently, `summary_hash` is **100% deterministic across thread counts (`-j 1` vs `-j 16`)** and supports **Stage 5 Strong Early Cutoff**: if a private helper's body changes (e.g., an internal variable rename or local refactor) without altering its `FnVerificationSummary`, `summary_hash` remains bit-identical and zero same-module callers re-run `FnVerify`.

#### Why This Eliminates All Legacy Verification Overhead

- **Zero `Expr` pointers:** `cleanup_sites` and `flow_elisions` index directly into flat `BodyIr` instruction indices (`u32`), surviving serialization and requiring zero tree cloning.
- **Zero `BehaviorAttributes` post-pass:** `flags` (`TERMINATES`, `NO_TRAP_OR_UNWIND`, `NO_FREE`, `NO_SYNC`), `memory_effect`, `param_contracts` (including `separated(i, j)`), and `callsite_behaviors` already contain the exact certified LLVM attributes previously computed by a second whole-program pass in `program_verification::behavior::certify_iir_package`.
- **Zero `Package::clone()` for generated enums:** Anonymous enums/return packets created during elaboration or cleanup lowering are interned directly into `Fcu::synthetic_decls` (`DeclId`) with lock-free concurrent insertion — never by cloning a `nir::Package`.

---

### 2.3 Demand-Driven Verification & Tarjan SCC Local Fixed-Point

When a worker executes `pt.ensure_fn_verify(key)`:

```text
pt.ensure_fn_verify(key: VerifyKey) -> Result<FnSummaryId, DiagId>:
  1. Fast path (lock-free atomic load):
     if fcu.unit_state(AnalUnit::FnVerify(key)) == Done(summary_id):
         record_dep(current_unit, Dependee::FnSummary(key))
         return Ok(summary_id)

  2. Public / TraitMethod / CaseDef short-circuit (for callers, NOT self-verification):
     When verifying caller A that invokes callee B:
       - If B.boundary != ContractBoundary::Private:
           Read B's declared contract from `pt.ensure_decl_sig(B)` ONLY!
           (Do NOT even wait on B's FnVerify — B's body is checked independently
            against its own declared signature!)
       - If B.boundary == ContractBoundary::Private (same-module helper):
           Call `pt.ensure_fn_verify(B)`.

  3. Single-flight claim & cycle detection (via Fcu wait-edge graph, see `02`):
     match fcu.try_claim_unit(AnalUnit::FnVerify(key), pt.tid):
       Claimed => run_fn_verify_unit(pt, key)
       InProgress { owner_tid } =>
         if fcu.wait_graph.would_form_cycle(pt.tid, owner_tid, key):
             // ONLY triggered for mutually recursive PRIVATE functions!
             promote_to_local_scc_fixpoint(pt, key)
         else:
             // Steal other ready AnalUnits while owner finishes (never stall a core!)
             pt.park_or_steal_until_done(AnalUnit::FnVerify(key))
```

#### Step-by-Step Analysis of the Single-Flight Dispatch Protocol

1. **Zero-Lock Hot Hit:** Once `AnalUnit::FnVerify(key)` transitions to `Done(summary_id)` with `Ordering::Release`, every subsequent reader observes it with a single `Ordering::Acquire` load, records `Dependee::FnSummary(key)` in the thread-local dependency buffer of the currently executing `AnalUnit`, and immediately reads `&Fcu::fn_summaries[summary_id]` without locks or allocations.
2. **Hard Firewall at Non-Private Call Boundaries:** When verifying caller `A` at a call site targeting `B`, `FcuContractOracle` first inspects `fcu.decl_table[B].boundary`. For `Public`, `TraitMethod`, and `CaseDef`, it records `Dependee::DeclSig(B)` and reads `B`'s declared signature only — it does **not** record `Dependee::FnSummary(B)` and does **not** block on `B`'s body verification. This prevents unnecessary serialization across threads and enforces Flurry's modularity rule that a public function's body cannot silently grant callers undocumented purity, reachability, or effect guarantees.
3. **Self-Verification vs Caller Query:** Step 2 applies strictly to *callers* querying a callee. When the driver itself dispatches `AnalUnit::FnVerify(Decl(B))` to verify `B`'s body against `B`'s declared signature, it proceeds straight to Step 3.
4. **Non-Blocking Work-Stealing Wait:** If another thread `owner_tid` already claimed `B` (for a `Private` helper) and no cycle exists in `Fcu::wait_graph`, the calling worker does not sleep idly; it pushes a lightweight continuation edge and steals independent ready `AnalUnit`s until `B` publishes its summary.

#### Local Tarjan SCC Fixed-Point (Strictly for Mutually Recursive Private Functions)

The 16-round fallback below describes the Rust Stage-0 verifier. The [Neo verifier](../../../compiler-neo/docs/design/06-performance-repair-plan.md) tracks the snapshot reads of each member and bounds the size of its monotone draft. It rejects summary overflow before the group can publish.

For the ~98% of functions that are either acyclic or have public boundaries, `FnVerify` runs **once in a single pass** with zero iteration. For mutually recursive private functions (e.g., a recursive descent parser pair `parse_value` <-> `parse_array` in the same module):

1. **SCC Discovery:** Starting from the cycle-forming edge, run Tarjan's SCC over the module-local private call graph (reading only lightweight `BodyIr::direct_callees` slices — `O(|SCC|)`, typically 2–6 functions). Any edge crossing to a `Public`, `TraitMethod`, or `CaseDef` declaration is NOT traversed because non-private boundaries terminate inference.
2. **Deterministic SCC Claim & Tie-Breaking:** The discovering thread claims all unclaimed units in the SCC under a single `SccGuard`. If two worker threads simultaneously discover the same cycle from different entry points (e.g., Thread 1 owns `parse_value` waiting on `parse_array`, while Thread 2 owns `parse_array` waiting on `parse_value`), the thread owning the **deterministically lowest `DeclId`** in the SCC wins SCC coordination; the losing thread yields ownership of its in-progress member to the coordinator and parks/steals until the SCC publishes. This guarantees deadlock-freedom and identical iteration order regardless of thread scheduling.
3. **Monotone Kleene Iteration (in `PerThread`'s bump arena):**
   - Initialize every member `u ∈ SCC` to lattice bottom `⊥`:
     - `memory_effect = MemoryEffect::None`, `footprint = ∅`, `reachability = ∅`, `text_regions = ∅`, `has_text_provenance = false`,
     - **Soundness invariant (`behavior.rs:5`):** `terminates = false` for every member of a cyclic SCC (recursive SCCs never receive LLVM `willreturn`), `purity_tier` capped at `P4` unless a verified structural termination measure is proven, and `stack_bound_kind = 0` (`Unbounded/Recursive`, `stack_bytes = 0`) because cyclic call frames cannot be statically bounded without a verified recursion bound.
   - Repeat until fixed point (bounded by `MAX_SCC_ROUNDS = 16`, falling back to conservative top `Unknown` with `CONSERVATIVE_FALLBACK` on exhaustion):
     - For each `u ∈ SCC` in canonical ascending `DeclId` order, run `verify_body_once(pt, u, &scc_table)`.
     - Monotonically join (`⊔`) `new_summary` with `scc_table[u]` across every lattice component:
       - `memory_effect`: `None ⊑ ArgMemRead ⊑ ArgMemReadWrite ⊑ Unknown`, `None ⊑ ReadOnly ⊑ Unknown`, `ArgMemRead ⊔ ReadOnly = ReadOnly`, `ArgMemReadWrite ⊔ ReadOnly = Unknown`.
       - `footprint`, `reachability`, `text_regions`: set union (canonical sorted deduplication).
       - `flags`: bitwise OR for monotone hazard bits (`IS_UNSAFE`, `HAS_TEXT_PROVENANCE`, `MAY_ABORT_OOM`, `HAS_NON_DIRECT_EFFECT`, `HAS_DYNAMIC_CALL`, `CONSERVATIVE_FALLBACK`, `NEEDS_DROP_GLUE`) and bitwise AND for monotone guarantee bits (`IS_PURE`, `TERMINATES`, `NO_TRAP_OR_UNWIND`, `NO_FREE`, `NO_SYNC`).
       - `purity_tier`: `min(old_tier, new_tier)` (capped at `P4` for cyclic SCCs).
     - If no member changed (`old == joined` for all `u ∈ SCC`), break.
4. **Atomic Publication & Cleanup Validation:**
   - Run one final diagnostic-enabled pass for each `u ∈ SCC` in ascending `DeclId` order using the stabilized `scc_table` summaries. This ensures diagnostics are emitted against the true converged state (zero spurious intermediate-round errors!) and finalizes exact `cleanup_sites` and `flow_elisions`.
   - Record dependencies on all external callees referenced by any member of the SCC for every member in the SCC (so editing any external callee properly invalidates the SCC).
   - Publish all `FnVerificationSummary` entries for the SCC atomically into `Fcu::fn_summaries` and wake all parked waiters.

#### Worked 2-Function SCC Convergence Trace (`parse_value` <-> `parse_array`)

| Round | `parse_value` (`DeclId = 41`) State | `parse_array` (`DeclId = 42`) State | Changed? |
|---|---|---|---|
| **Init (`⊥`)** | `mem = None`, `fp = ∅`, `TERMINATES = 0`, `stack = Unbounded` | `mem = None`, `fp = ∅`, `TERMINATES = 0`, `stack = Unbounded` | — |
| **Round 1** | Scans body: reads `cursor.bytes`, `cursor.len`, writes `cursor.pos`, calls `parse_array` (currently `⊥`) -> `mem = ArgMemReadWrite`, `fp = {R(c.bytes), R(c.len), RW(c.pos)}` | Scans body: reads `cursor.len`, `cursor.pos`, calls `parse_value` (now `ArgMemReadWrite`, `fp = {R(c.bytes), R(c.len), RW(c.pos)}`) -> joins to `mem = ArgMemReadWrite`, `fp = {R(c.bytes), R(c.len), RW(c.pos)}` | Yes |
| **Round 2** | Re-scans with `parse_array`'s Round 1 state: joined `mem` and `fp` are identical to Round 1 | Re-scans with `parse_value`'s Round 2 state: joined `mem` and `fp` are identical to Round 1 | **No (Converged!)** |
| **Final Pass** | Emits diagnostics (0 errors), computes `flow_elisions` & `cleanup_sites`, computes `summary_hash` | Emits diagnostics (0 errors), computes `flow_elisions` & `cleanup_sites`, computes `summary_hash` | Published atomically |

#### Failure and Diagnostic Isolation Inside an SCC

If one member `u ∈ SCC` fails verification (for example, `parse_array` dereferences a moved affine handle or triggers a flow check error):
- Diagnostics are still collected deterministically for every member in ascending `DeclId` order during the final pass so the user sees all real errors in one compilation rather than resolving errors one by one.
- Any failing member publishes a sentinel error status on `AnalUnit::FnVerify(u)` (preventing downstream codegen for invalid units), while its converged lattice approximation prevents cascading false-positive diagnostics in sibling members that merely called `u`.

#### Unified Single-Pass Sub-Verifiers Inside `UnitVerify<'pt>`

Each `run_fn_verify_unit` executes inside `pt.scratch` (a thread-local bump arena reset to 0 on exit):

| Step | Sub-Verifier | Inputs | Outputs Written to `FnVerificationSummary` |
|---|---|---|---|
| 1 | **Scalar Flow & Machine Arithmetic** (`program_verification::flow`) | `BodyIrRef`, `DeclSig` pre/postconditions | Diagnostics for unproven overflow/div-zero/bit-index; `flow_elisions` bitset for proven `CheckPredicate`s |
| 2 | **Two-Graph Memory Effects & Reachability** (`memory_effects`) | `BodyIrRef`, `FcuContractOracle` | Checks `E7301`–`E7309` (`outcomes`, use-after-kill, layout-invalidation, `&r T`, local escape, `separated`); emits `footprint`, `reachability`, `separated` pairs |
| 3 | **Text Region Provenance** (`memory::text_regions`) | Gated on `BodyFlags::MENTIONS_STR \| callee.HAS_TEXT_PROVENANCE` | O(1) skipped for non-`str` functions! When active, verifies text slices never outlive owning buffer and emits `text_regions` |
| 4 | **Ownership, Affine `Once`, `Copy` & `Drop` Cleanup** (`moves`, `copy`, `drop`) | `BodyIrRef`, `pt.ensure_copy_delivery(ty)`, `pt.ensure_fn_verify(DropGlue(ty))` | Verifies affine `Once` move/use rules; records `param_contracts` & `cleanup_sites` (indexed by `BodyIr` node id). Generic `Drop` impls trigger `pt.ensure_open_instance(drop_key)` on demand — **zero 64-round rebuild loop!** |
| 5 | **Purity Tier & LLVM Behavior Certification** (`purity`, `behavior`) | `BodyIrRef`, results of steps 1–4, callee summaries | Verifies `pure` (`P4`/`P5`) promises & default termination; populates `flags` (`TERMINATES`, `NO_TRAP_OR_UNWIND`, `NO_FREE`, `NO_SYNC`), `memory_effect`, `PointerParamAttrs`, `callsite_behaviors` |

##### Sub-Verifier Interaction Details & Boundary Guarantees

1. **Step 1 (`flow`) — Zero-Copy Elision Recording:** Instead of mutating or cloning the function AST to delete proven checks (legacy `optimization::elide_proven_checks(&mut Package)`), `flow::verify_unit` marks proven check node indices in a scratch `BitSet` whose words are copied straight into `summary.flow_elisions`. Any unelided trap or runtime check clears `VerifyFlags::NO_TRAP_OR_UNWIND` for Step 5.
2. **Step 2 (`memory_effects`) — Exact `E7301`–`E7309` Enforcement:** The two-graph verifier checks every pointer read, write, kill, layout-changing enum/union overwrite, `&r T` reachability return, local address escape, and `separated` aliasing precondition against `FcuContractOracle`. Because `FcuContractOracle` reads `DeclSig` for non-private callees and `FnVerificationSummary` for private callees, it never builds a whole-program call graph.
3. **Step 3 (`text_regions`) — O(1) Short-Circuit for Non-`str` Functions:** Over 80% of numeric, container, and control-flow functions never touch `str`. Checking `body.flags.contains(BodyFlags::MENTIONS_STR) || any_callee_has_text_provenance` skips text-region graph construction completely in O(1), replacing the legacy `reachable_contains_str(&Package, ...)` whole-graph walk.
4. **Step 4 (`moves`, `copy`, `drop`) — Eliminating the 64-Round Loop:** Legacy `check_borrowed_or_higher_order_function` looped up to 64 times because discovering a generic `Drop` obligation required mutating `cleanup_scratch_package` and re-materializing the reachable graph. In `Fcu`, discovering that a local of concrete type `T` needs a destructor simply queries `pt.ensure_fn_verify(VerifyKey::DropGlue(ty))`, which lazily resolves `Drop` in `Fcu::impl_index`, instantiates any generic `Drop` method via `pt.ensure_open_instance(drop_key)`, and returns its verified summary in one demand-driven step.
5. **Step 5 (`purity`, `behavior`) — Single-Pass LLVM Attribute Certification & Stack Bound:** Combining Steps 1–4 with callee summaries immediately determines:
   - `TERMINATES` (`willreturn`): set only when the function is acyclic (not in an SCC), all loops carry proven termination bounds, and all callees have `TERMINATES` set.
   - `NO_TRAP_OR_UNWIND` (`nounwind`): set only when zero unelided checks, traps, panics, or `DefaultAllocator` OOM aborts (`MAY_ABORT_OOM`) exist and all callees satisfy `NO_TRAP_OR_UNWIND`.
   - `NO_FREE` (`nofree`): set only when neither the body nor any callee invokes deallocation or frees heap storage.
   - `NO_SYNC` (`nosync`): set only when neither the body nor any callee performs volatile accesses (`DeclFlags::VOLATILE` / `FieldFlags::VOLATILE`), atomics, or synchronization intrinsics.
   - `stack_bytes` and `stack_bound_kind`: computed from local frame `NominalLayout` sizes plus the maximum over callee `stack_bytes` along acyclic paths (`stack_bound_kind = 0` if any callee is recursive/dynamic/unbounded).

#### `VerifyKey::DropGlue(TermId)` Demand Verification & Structural Drop Resolution

Because cleanup verification runs per-`AnalUnit` without a whole-world cleanup pass, per-type drop obligations are themselves first-class single-flight verification units (`AnalUnit::FnVerify(VerifyKey::DropGlue(ty))`):

1. **Trivial-Drop Fast Path (O(1)):** Primitive scalars (`u8`..`u128`, `i8`..`i128`, `f32`, `f64`, `bool`, `char`, raw pointers `*T`, `void`, `never`) and types already marked `LayoutFlags::NO_DROP` in `NominalLayout` immediately return a pre-interned static trivial `FnVerificationSummary` (`NEEDS_DROP_GLUE = 0`, `NO_FREE = 1`, `TERMINATES = 1`, `NO_TRAP_OR_UNWIND = 1`, `stack_bytes = 0`).
2. **User-Defined `Drop` Impl Resolution:** Query `Fcu::impl_index` for `(LangItems::DROP_TRAIT, type_head(ty))`. If an explicit `impl Drop for T` matches (including generic or runtime-dependent allocator impls such as `impl Drop for Vec<T, .A = A, .allocator = alloc>`):
   - Demand-instantiate the concrete `Drop.drop` method via `pt.ensure_open_instance(drop_instance_key)` and verify it via `pt.ensure_fn_verify(VerifyKey::Instance(inst_id))`.
   - Record its `footprint`, `VerifyFlags` (clearing `NO_FREE` when deallocation occurs), `stack_bytes`, and required environment carrier shape (`lift *A` vs `lift K` vs zero-slot `DefaultAllocator`).
3. **Structural Field & Variant Recursion:** After (or in the absence of) a custom `Drop.drop` method, recursively query `pt.ensure_fn_verify(VerifyKey::DropGlue(field_ty))` for every field of a `struct` / tuple (in reverse field declaration order, matching [`docs/resource-management/drop-elaboration.md`](../../resource-management/drop-elaboration.md)) or every payload of an `enum` variant (`SwitchVariant`).
4. **Guaranteed Acyclicity:** Any finite-size nominal type has a strictly acyclic structural containment graph (enforced earlier by `AnalUnit::NominalLayout`), so structural `DropGlue` recursion cannot cycle. If a user-written `Drop.drop` body invokes a private recursive helper, that helper's cycle is handled locally by the standard private-function Tarjan SCC protocol without affecting `DropGlue` structural ordering.
5. **Single-Flight Reuse:** Once `DropGlue(Vec<u8>)` or `DropGlue(String)` is verified once by any worker thread, every subsequent function in the `Fcu` owning a `Vec<u8>` or `String` reads its 96-byte certificate via a single atomic load.

---

### 2.4 Streaming `BodyIr` Drop Lifecycle (`luna check` Flat RSS Guarantee)

In **`luna check`** (type-checking + verification without codegen), function bodies have **zero reason** to stay resident in RAM after `FnVerify` succeeds:

```text
Worker Thread T (1..=N):
  1. Claim AnalUnit::FnBody(d)
  2. Elaborate in pt.scratch (bump arena) -> emit compact BodyIr (~20 B/node)
  3. Immediately run AnalUnit::FnVerify(Decl(d)) on the SAME thread (L1/L2 hot!)
  4. Commit immutable FnVerificationSummary (~80–128 B) into Fcu::fn_summaries
  5. Decide BodyIr retention:
       - Transparent body (comptime fn, inline fn, generic template, quote fn, open fn):
           Keep in Fcu::body_store (needed by downstream callers / ComptimeVm)
           and write to module `.flimg` BodyIrSection.
       - Opaque runtime body (90%+ of application & test code):
           In `luna check`: **DROP BodyIr IMMEDIATELY** (or flush to `.flimg` & drop)!
           In `luna build`/`test`: hand off to Codegen queue; drop once CGU `.o`/`.bc` finishes!
  6. Reset `pt.scratch` bump arena cursor to 0 (zero heap fragmentation, zero recursive drop glue!).
```

#### Body Retention Policy Matrix

| Body Classification | Examples | Retained in `luna check`? | Retained in `luna build` / `luna test`? | Persisted to `.flimg` Section 10? |
|---|---|---|---|---|
| **Transparent Comptime / Generic / Inline** | `comptime fn`, `pure comptime fn`, `^attrs.inline` runtime fn, generic `fn`/`impl` templates, `quote` templates, `open fn` | **Yes** (needed by `ComptimeVm` and caller specialization) | **Yes** (until final CGU lowering completes) | **Yes** (demand-paged by downstream packages) |
| **Private Recursive SCC Member** | Mutually recursive private helpers in the same module | **Temporarily** until SCC publishes, then dropped if opaque | Until owning CGU finishes emitting `.flobj`/`.flbc` | Only if primary shard caches bodies for incremental build |
| **Opaque Monomorphic Runtime Body** | Non-generic `fn`, `pub fn`, `test`, static initializers (~90%+ of app & test code) | **NO — dropped immediately after `FnVerify`** | Handed to CGU lowering queue; **dropped immediately once CGU emits `.flobj`/`.flbc`** | Optional (written sequentially to cold Section 10 if `--emit-flimg` / build mode; never faulted back into RAM on `check`) |

#### Memory Impact on `complex/flurry`

- **Legacy:** 19 workers × full `nir::Package` clone + `iir::Package` + `local_runtime_instances` = **+3.58 GiB spike** (8.06 GiB peak).
- **FCU Streaming:** At most `N_threads` (e.g., 16) opaque `BodyIr`s live simultaneously (`16 × ~64 KiB = ~1 MiB`) + ~250 KiB for all `FnVerificationSummary` certificates across the entire program. **Peak verification RSS overhead drops by >1,000x.**
- **Cache Locality Bonus:** Because `AnalUnit::FnVerify(Decl(d))` executes immediately after `AnalUnit::FnBody(d)` on the exact same worker thread, the newly constructed `BodyIr` slices (`ops`, `data`, `tys`, `extra`, `match_plans`) stay resident in that core's private L1/L2 cache instead of bouncing across NUMA/L3 caches between separate compiler passes.

---

### 2.5 Complete Verification Walkthrough: Error Propagation, Algebraic Effects & Affine Cleanup

To make the single-pass `UnitVerify<'pt>` dataflow concrete, trace a realistic Flurry function combining:
- A `^attrs.effects.direct_passing` algebraic effect (`max_chunk`),
- An error row (`!IoErr`),
- An affine move-only (`Once`) handle implementing `Drop` (`TempBuffer`),
- A provably safe arithmetic division (`flow_elisions`), and
- An early error-propagation exit (`!`) where the live handle must still run its destructor.

```flurry
-- Module `io.chunked`
use builtin.resources.Drop;

enum IoErr {
    EmptyChunk,
    LimitExceeded,
}

^attrs.effects.direct_passing
effect max_chunk() -> usize;

struct TempBuffer {
    pub ptr: *u8,
    pub len: usize,
}

^attrs.abi(.c)
unsafe fn release_raw(ptr: *u8, len: usize) -> void;

impl Drop for TempBuffer {
    fn drop(*self) -> void {
        -- Releases backing buffer through external runtime deallocation hook (clears NO_FREE)
        unsafe { release_raw(self.ptr.*, self.len.*); }
    }
}

pub fn process_chunk(buf: TempBuffer, stride: usize) -> #max_chunk !IoErr usize
where outcomes read(buf.ptr) and read(buf.len) and write(.external)
{
    if stride == 0 {
        -- Early error exit: `buf` is still live and owned here, so
        -- `UnitVerify` records an explicit cleanup site invoking `Drop.drop(buf.ref)`
        -- along the error return edge before wrapping `IoErr.EmptyChunk`.
        return error IoErr.EmptyChunk;
    }

    -- `max_chunk()#` is a `direct_passing` effect:
    --   - `effect_row` contains `max_chunk`,
    --   - `HAS_NON_DIRECT_EFFECT` stays 0 (no continuation capture!),
    --   - reading the slot cannot suspend or unwind while `buf` is live.
    let limit = max_chunk()#;
    if buf.len > limit {
        return error IoErr.LimitExceeded;
    }

    -- Because `stride != 0` dominates this point, the scalar flow verifier proves
    -- division-by-zero is impossible and sets the instruction's bit in `flow_elisions`.
    let blocks = buf.len / stride;

    -- Normal exit: `buf` was never moved; `UnitVerify` records `Drop.drop(buf.ref)`
    -- at scope exit and sets `AFFINE_ONCE_VERIFIED` + `NEEDS_DROP_GLUE`.
    blocks
}
```

#### Single-Pass `UnitVerify<'pt>` Certificate Generation Trace

| Verification Step | Observed `BodyIr` Facts | Data Recorded in `FnVerificationSummary` |
|---|---|---|
| **1. Scalar Flow (`flow`)** | Dominance proves `stride != 0` before `buf.len / stride`; no unproven overflow/div-zero checks remain. | Sets `flow_elisions` bit for the division check node; keeps `NO_TRAP_OR_UNWIND` intact pending callee checks. |
| **2. Two-Graph Memory Effects (`memory_effects`)** | Reads `buf.ptr` and `buf.len`; invokes external deallocation hook `release_raw` via `DropGlue(TempBuffer)` (`write(.external)`). | Emits `footprint = {R(buf.ptr), R(buf.len), W(.external)}` (matching declared `outcomes`), clears `VerifyFlags::NO_FREE`, keeps `NO_SYNC = 1` (no volatile/atomic). |
| **3. Text Provenance (`text_regions`)** | `BodyFlags::MENTIONS_STR == 0` and no callee sets `HAS_TEXT_PROVENANCE`. | **Skipped in O(1)** (`text_regions = { start: 0, len: 0 }`). |
| **4. Ownership, `Once` & `Drop` (`moves`, `drop`)** | `buf` is `Once` (non-`Copy`), live on both early `error` exits and normal return. Queries `pt.ensure_fn_verify(VerifyKey::DropGlue(TempBuffer))` once. | Sets `AFFINE_ONCE_VERIFIED = 1`, `NEEDS_DROP_GLUE = 1`; emits 3 `cleanup_sites` (`Invoke(DropGlue(TempBuffer))` at the two early `error` nodes and the normal scope-exit node); records `param_contracts[0] = Move`. |
| **5. Purity & Behavior (`purity`, `behavior`)** | Acyclic control flow; `max_chunk` is `direct_passing` (cannot suspend); `error_row = [IoErr]`, `effect_row = [max_chunk]`. | `error_row = TermId([IoErr])`, `effect_row = TermId([max_chunk])`, `HAS_NON_DIRECT_EFFECT = 0`, `TERMINATES = 1` (if `release_raw` terminates), `stack_bound_kind = 1` (`ExactBounded`), `stack_bytes = frame(process_chunk) + stack_bytes(DropGlue(TempBuffer))`. |

#### Rejected Counter-Example: Use-After-Move Across an Early Branch

```flurry
-- REJECTED AT `UnitVerify` STEP 4 (move and affine ownership verification):
fn invalid_double_consume(buf: TempBuffer) -> usize {
    let moved = buf;        -- `buf` is moved into `moved` (affine `Once` consumed)
    let len_a = moved.len;
    let len_b = buf.len;    -- ERROR: use of moved `Once` value `buf`!
    len_a + len_b
}
```

Step 4 detects the use-after-move directly on `BodyIrRef` in one forward dataflow pass, emits the diagnostic immediately with `BodyIr`'s cold span, and never schedules any `IirUnit` lowering or cleanup materialization for `invalid_double_consume`.

---

## 3. Direct `BodyIr` → `Iir` → LLVM Streaming Codegen & Incremental CGUs

### 3.1 Per-Instance `IirUnit` Lowering (Replacing Monolithic `iir::Package`)

Code generation no longer constructs a monolithic `iir::Package`. Instead, `materialization` and `iir` lower individual reachable concrete specializations on demand into self-contained, flat SoA **`IirUnit`**s. Each `IirUnit` is lowered, verified, hashed, and handed to its owning Codegen Unit (CGU) independently in parallel without acquiring any whole-program lock.

#### Monomorphization Keys & ABI-Equivalent Sharing

```rust
/// Logical monomorphized instance key (preserves full Flurry type identity).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MonoKey {
    pub decl: DeclId,
    /// Concrete, Hole-free, Meta-free `TermId` arguments (interned slice in SemanticPool).
    pub type_args: ExtraSlice,
    /// Shape of delivered runtime-dependent environments (e.g. default vs custom allocator).
    pub env_shape: RuntimeEnvShapeId,
}

/// Physical codegen key enabling ABI-equivalent sharing (`incremental-architecture.md` §四.5):
/// - Identical pointer representations (`Vec<*Foo>` vs `Vec<*Bar>`) when no type-specific
///   dispatch/drop/TypeId differs share one compiled machine function.
/// - Runtime-dependent types with identical layout core and uniform env-pointer calling
///   convention (`Vec<u8, alloc_a>` vs `Vec<u8, alloc_b>`) share ONE physical body while
///   retaining distinct logical `MonoKey` identities during type checking & IIR validation!
/// - DefaultAllocator (`Id<alloc> == Id<DefaultAllocator.default>`) remains a distinct
///   `RuntimeEnvShapeId` (zero-size env + `DecideAllocErr` = `[]` -> zero `AllocErr` ABI!).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PhysicalCodegenKey {
    pub decl: DeclId,
    pub erased_abi_args: ExtraSlice,
    pub env_abi_kind: EnvAbiKind,
    pub drop_and_dispatch_hash: u64, // distinguishes instances with different trait impls / Drop
}
```

Separating `MonoKey` (logical identity) from `PhysicalCodegenKey` (emitted machine code identity) eliminates monomorphization bloat without weakening Flurry's type system:

| Instance Pair | Logical `MonoKey` | Physical `PhysicalCodegenKey` | Rationale |
|---|---|---|---|
| `Vec<*Foo>` vs `Vec<*Bar>` (no type-specific `Drop` / `TypeId` / trait dispatch) | **Distinct** | **Shared (1 machine function)** | Identical pointer-sized element layout, identical alignment, identical drop/dispatch hash (`drop_and_dispatch_hash`). |
| `Vec<u8, .A = Arena, .allocator = a1.ref>` vs `Vec<u8, .A = Arena, .allocator = a2.ref>` | **Distinct** (`env_shape` tracks `R_a1 != R_a2`) | **Shared (1 machine function)** | Both pass a `*Arena` env carrier pointer and share `![AllocErr]` error ABI; the single compiled body reads whichever `*Arena` pointer the caller delivers. |
| `Vec<u8>` (default allocator) vs `Vec<u8, .A = Arena, .allocator = a1.ref>` | **Distinct** | **Distinct (2 machine functions)** | `DefaultAllocator.default` has a zero-size environment (zero env parameters) and `DecideAllocErr(allocator) == []` (zero `AllocErr` tag; OOM calls `builtin.control.runtime_abort()`). |
| `Vec<FileHandle>` vs `Vec<*u8>` (both 8-byte payload) | **Distinct** | **Distinct (2 machine functions)** | `FileHandle` implements `Drop`, so `drop_and_dispatch_hash` differs; sharing would erase or misroute destructor calls. |
| `inspect_type<Foo>()` vs `inspect_type<Bar>()` (body observes `TypeId<T>`) | **Distinct** | **Distinct (2 machine functions)** | Any `Op::ReflectUnary(TypeId)` or trait-method resolution records the concrete target in `drop_and_dispatch_hash`. |

#### Idiomatic Flurry Example: Runtime-Dependent Allocators & Physical Sharing

```flurry
use std.prelude.*;
use std.collections.vec.Vec;
use std.mem.allocator.{AllocErr, Allocator, DecideAllocErr, DefaultAllocator, deliver_alloc};

pub struct ScratchBuffer
where
    T,
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    items: Vec<T, .A = A, .allocator = allocator>,
}

impl ScratchBuffer<T, .A = A, .allocator = alloc>
where
    T,
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
{
    -- When `alloc` is `DefaultAllocator.default`:
    --   - `DecideAllocErr(alloc)` evaluates to `[]` -> return ABI is plain `Self` (zero tag).
    --   - `env_params` is empty (0 bytes of environment overhead).
    -- When `alloc` is a custom arena pointer `*Arena`:
    --   - `DecideAllocErr(alloc)` evaluates to `[AllocErr]` -> return ABI is `!AllocErr Self`.
    --   - `env_params` carries 1 pointer parameter (`*Arena`) shared physically across all `*Arena` instances!
    pub fn with_capacity(cap: usize) -> !DecideAllocErr(alloc) Self {
        let v = Vec<T, .A = A, .allocator = alloc>.try_with_capacity(cap);
        let ready = deliver_alloc<alloc>(v)!;
        ScratchBuffer<T, .A = A, .allocator = alloc> { items: ready }
    }
}
```

When user code constructs `ScratchBuffer<u8, .A = Arena, .allocator = arena_a.ref>` and `ScratchBuffer<u8, .A = Arena, .allocator = arena_b.ref>`, type checking and IIR validation strictly enforce that values from `arena_a` and `arena_b` are distinct types (`MonoKey` differs in `env_shape`), preventing accidental cross-arena frees or moves, while LLVM compiles **one** physical `ScratchBuffer.with_capacity` body taking an explicit `*Arena` environment parameter.

#### Runtime Environment Delivery

An environment atom identifies the source of a dependency. Its declared `lift` domain determines how to pass it:

- For `lift *A`, a local `A` supplies its address and a local `*A` supplies the pointer it holds.
- For `lift K` where `K` is a record (a by-value aggregate rather than a pointer domain), the caller loads and passes the record by value.
- Only pointer carriers receive LLVM pointer attributes (`nonnull`, `readonly`, `noalias`, `captures(none)`). By-value record carriers never receive pointer attributes.

##### Canonical Environment Parameter Slot Ordering

Specialization reserves the holes carried by generic inputs, including `Self` and ordinary comptime type arguments, in hole order before the function's own physical `quote` parameters in declaration order:

1. **Carried holes first (in hole order):** Walk the specialized `Self` receiver type (if any) and every comptime/generic type argument in canonical parameter order, collecting each distinct runtime environment atom in hole order.
2. **Direct physical `quote` parameters second (in declaration order):** Append each explicit `quote` parameter declared on the function itself that is not already covered by a carried hole.
3. **Canonical slot reuse & local hole collision disambiguation:** A direct `quote` that names a carried dependency reuses its canonical slot. Two independent inputs may both use hole zero (`H0`) locally inside their respective `TypeCore` templates, so their **runtime atoms** (not their template-local hole indices) determine whether they share a slot.
4. **Zero-slot default allocator elision:** A default allocator (`Id<allocator> == Id<DefaultAllocator.default>`) consumes **no slot** in `env_params`.
5. **Container + element co-delivery without element bloat:** A container can therefore carry an element's dependencies alongside its own allocator without enlarging each element. For example, a `Vec<Sensor<cal.ref>, .A = Arena, .allocator = arena.ref>` stores raw 4-byte `Sensor` payloads contiguously in the backing buffer while delivering `[env_slot_0: *Calibration, env_slot_1: *Arena]` at the calling boundary.
6. **Associated constructors and receiver recovery:** Associated constructors take their local bindings from the type receiver (e.g., `Sensor<cal.ref>.new(...)` binds `cal.ref` from the receiver `TypeRef`). Subsequent operations recover them from the instantiated type environment without re-specifying them at call sites.

##### Worked Environment Slot Assignment Example

Suppose `fn pair_push(dst: *Vec<Sensor<c1.ref>, .A = Arena, .allocator = a.ref>, src: *Sensor<c2.ref>)` is specialized with runtime atoms `R_c1`, `R_a`, and `R_c2`:

| Case | Runtime Atom Identity | Canonical `env_params` Layout | Why |
|---|---|---|---|
| **Distinct atoms (`R_c1 != R_c2`)** | `dst` carries `(R_c1, R_a)`; `src` carries `(R_c2)` (even though `src`'s template also uses local `H0`!) | `[slot 0: *Calibration (R_c1), slot 1: *Arena (R_a), slot 2: *Calibration (R_c2)]` | Local hole index `0` in `dst`'s element and `src` refers to two distinct runtime atoms, so two separate slots are reserved. |
| **Shared calibration (`R_c1 == R_c2`)** | `dst` carries `(R_c1, R_a)`; `src` carries `(R_c1)` | `[slot 0: *Calibration (R_c1), slot 1: *Arena (R_a)]` | Same runtime atom reuses canonical slot 0. |
| **Default allocator + shared calibration** | `dst` carries `(R_c1, DefaultAllocator.default)`; `src` carries `(R_c1)` | `[slot 0: *Calibration (R_c1)]` | Default allocator consumes zero slots; `src` reuses slot 0. |

##### Cleanup Frame & Unwind Carrier Delivery

Normal cleanup and unwind cleanup use the **exact same carrier types** as the specialized destructor:

- A cleanup frame stores **addresses of live locals** (both the local object to be destroyed and the local bindings supplying its runtime environment dependencies).
- When executing a normal scope exit or unwinding along an error/effect exit path, the cleanup thunk passes pointer carriers (`lift *A`) straight from those addresses and **loads by-value carriers** (`lift K`) from those addresses when invoking the specialized destructor.
- The caller's CGU cache hash (`CguCacheKeyInput::external_decls`, §3.2) includes the `RuntimeEnvShapeId` / `EnvAbiKind` of every callee and every drop root so any change in a carrier type (for instance switching a `quote` parameter from `lift K` by-value to `lift *K`, or changing a default allocator to a custom allocator) deterministically invalidates cached caller object files.

#### Flat SoA `IirUnit` Layout

```rust
/// Concrete, verified high-level IR for ONE monomorphized function (no SSA required,
/// retaining loops, closures, MatchPlans, error vs algebraic effect ops, and BitVec regions).
pub struct IirUnit {
    pub key: MonoKey,
    pub physical_key: PhysicalCodegenKey,
    /// 256-bit deterministic hash over canonical IirUnit contents + referenced nominal layouts
    /// + called symbol ABIs — directly drives incremental CGU `.o`/`.bc` cache!
    pub content_hash: [u8; 32],

    /// Concrete, completed ABI signature (all holes substituted, comptime params erased).
    pub params: Box<[IirParam]>,
    pub env_params: Box<[IirEnvParam]>,
    pub return_ty: TypeRef,
    pub error_row: TermId,
    pub effect_row: TermId,

    /// Certified behavior carried directly from `FnVerificationSummary` (zero re-scan!).
    pub behavior: BehaviorAttributes,
    pub separated_params: Box<[(u16, u16)]>,
    pub callsite_behaviors: Box<[IirCallsiteBehavior]>,
    pub link_attrs: FunctionLinkAttrs, // ABI attribute (`C`, `fastcc`, inline hint, export symbol)

    /// Flat SoA instruction stream (identical cache-friendly discipline as `BodyIr`):
    pub ops: Box<[RawIirOp]>,         // 1 byte/op
    pub data: Box<[u64]>,             // 8 bytes/op (inline operands or ExtraSlice)
    pub tys: Box<[TypeRef]>,          // 8 bytes/op (core: TermId + env: RuntimeEnvId)
    pub extra: Box<[u32]>,            // variable-length args, capture lists, match arms, cleanup steps
    pub locals: Box<[IirLocalMeta]>,
    pub match_plans: Box<[CompiledMatchPlan]>,

    /// Cold spans (only populated for debuginfo / runtime trap messages / diagnostics).
    pub spans: Box<[SourceRange]>,

    /// Outgoing codegen dependencies (discovered during lowering; drives reachability BFS):
    pub callees: Box<[MonoKey]>,
    pub vtables: Box<[DynVtableKey]>,
    pub nominals: Box<[TermId]>,
    pub statics: Box<[DeclId]>,
}
```

**Memory Footprint & Deterministic `content_hash`:**
- At **17 bytes/instruction** on the hot stream (`ops: 1 B` + `data: 8 B` + `tys: 8 B`) plus compact `extra` words, a typical 200-op function occupies ~4.5 KiB total in contiguous heap slices with zero nested `Box`/`Vec` nodes.
- `content_hash` (`Blake3_256`) hashes the canonical signature (`params`, `env_params`, `return_ty`, `error_row`, `effect_row`), certified `behavior` + `separated_params` + `callsite_behaviors` + `link_attrs`, the flat instruction stream (`ops`, `data`, canonicalized `tys`, `extra`, `locals`, `match_plans`), and the canonical layout hashes of every referenced nominal type in `nominals` — **excluding** `spans` unless debuginfo (`-g`) is enabled so line-number shifts from adding comments in unrelated functions do **not** trigger recompilation!

#### Per-Unit Lowering & `iir-and-codegen.md` Invariant Verification

`materialization::lower_mono_unit(pt: &mut PerThread<'_>, key: MonoKey) -> Result<IirUnit, DiagId>` lowers a single concrete function in three deterministic steps:

1. **Fetch Inputs from `Fcu` (zero `nir::Package`):**
   - Obtain `BodyIrRef` via `pt.ensure_fn_body(key.decl)` (or `pt.ensure_open_instance` for `open fn` / `inline when` / `quote` specializations; for upstream packages, demand-pages *only* that function's slice from `.flimg` Section 10!).
   - Obtain `FnVerificationSummary` via `pt.ensure_fn_verify(verify_key)`.
   - If the target `PhysicalCodegenKey` already has a completed `IirUnit` in `Fcu::iir_units`, return the shared handle immediately (deduplicating ABI-equivalent specializations in O(1)).
2. **Single-Pass Monomorphizing & Cleanup-Materializing Lowering:**
   - **Type & Hole Substitution:** Substitute type parameters & de Bruijn `Hole(u16)`s into concrete `TypeRef`s using `SemanticPool`, preserving legal normal-form heads (never unfolding `Identity<T>`).
   - **Comptime Erasure:** Erase `Sort::Comptime` parameters and pure comptime expressions (folded to `TermId` constants), eliminating all zero-sized comptime-only locals.
   - **Dispatch Resolution:** Resolve `TraitMethod` calls to concrete `MonoKey`s via `Fcu::impl_index` (recording them in `unit.callees`) or to `DynVtableKey`s for trait objects (recording them in `unit.vtables`).
   - **Zero-Copy Application of `summary.flow_elisions`:** Any `CheckPredicate`, division-by-zero check, shift-width check, or integer-overflow check whose bit is set in `flow_elisions` lowers straight to condition-preserving `IirOp::Discard` (per `solvers-resources-and-lowering.md` §4.1) — retaining subexpression evaluation order and side effects while dropping the trap branch.
   - **Inline Materialization of `summary.cleanup_sites`:** Lower each verified cleanup point (`Invoke(drop_mono_key)`, `Release`, `DropTraitObject`, `SwitchVariant`, `IfConstructed`) directly into structured `IirOp::CleanupScope` / `IirOp::DropCall` instructions, populating the cleanup frame with local addresses and matching the specialized destructor's environment carrier types.
   - **Strict Error vs Algebraic Effect ABI Separation ([`docs/compilation/iir-and-codegen.md`](../iir-and-codegen.md), [`docs/algebraic-effect-and-delimited-continuation/effect-abi.md`](../../algebraic-effect-and-delimited-continuation/effect-abi.md)):**
     - Error results (`!E T`, `error e`, `expr! { ... }`) lower to `IirOp::ErrorWrap` / `IirOp::ErrorElim` (tagged value transport — never continuation capture, never prompting a handler stack).
     - Algebraic effects (`#[Eff]`, `op(...)#`, `expr# { ... }`) lower to `IirOp::EffectRequest` / `IirOp::EffectHandle` with an explicit control ABI tag (`DirectPassing` vs `DelimitedContinuation`).
   - **Structured `BitVec` Region Synthesis (`bitvec_opt`):** Structured `IirOp::BitVecRegion` nodes invoke `bitvec_opt::synthesize_with_budget`, cached by `(canonical_region_hash, TargetProfile)` in `Fcu::bitvec_synth_cache`. Synthesis strictly preserves `BehaviorBoundary` (exact bit-width semantics, overflow/trap contracts) and deterministically falls back to the verified `BaselineProgram` whenever the solver returns `Unknown(Budget)`.
3. **Run `verify_iir_unit(fcu, &unit)` (enforcing all 7 contracts of [`docs/compilation/iir-and-codegen.md`](../iir-and-codegen.md)):**
   Every `IirUnit` MUST pass all seven structural and semantic validation contracts before entering LLVM emission:

| Contract | Invariant Enforced by `verify_iir_unit` | Rejection Boundary (Internal Compiler Error / Diagnostic) |
|---|---|---|
| **(a) Well-Formed `TypeRef`s** | Every `TypeRef` in `params`, `return_ty`, `locals`, and `tys` is well-formed under its binding environment and has a valid layout in `Fcu`. | Rejects malformed nominal applications, mismatched hole counts, or invalid `RuntimeEnvId` indices. |
| **(b) Zero Pending Comptime Computations** | Zero unevaluated required comptime type computations or unresolved `ComptimeCall` heads remain in any type or value position. | Rejects leaked `PendingComptime` or unreduced `inline when` branches before codegen. |
| **(c) Zero Unresolved Metavariables / Failed Evidence** | Zero unresolved `MetaId` unification variables, placeholder error types, or undischarged capability/trait evidence slots remain. | Rejects any leaked inference variable or unresolved `TraitMethod` dispatch site. |
| **(d) Valid Control Flow & Operation Signatures** | Every local branch/loop label target resolves to an enclosing block/loop, every value role (`RValue` / `Place`) matches, and operand arities/types match the `RawIirOp` signature. | Rejects dangling break/continue targets, type-mismatched assignments, or invalid `MatchPlan` arm indices. |
| **(e) In-Scope `RuntimeEnvId` Delivery** | Every `RuntimeEnvId` dependency referenced by a `TypeRef`, callsite, or `CleanupScope` matches an in-scope `env_param`, local binding, or `Fcu::const_deliveries` entry. | Rejects dangling runtime environments, uncaptured outer `quote` bindings, or mismatched destructor carrier types. |
| **(f) Strict Error vs Algebraic Effect ABI Separation** | `IirOp::ErrorWrap` / `IirOp::ErrorElim` operate strictly on `error_row` tagged value transport; `IirOp::EffectRequest` / `IirOp::EffectHandle` operate strictly on `effect_row` with valid `DirectPassing` / `DelimitedContinuation` control tags. | Rejects any cross-contamination between error rows and algebraic effect rows, or missing control-ABI annotations. |
| **(g) Valid Diagnostic Spans** | Diagnostic-relevant ops (unelided traps, runtime assertions, `runtime_abort`, effect/error sites) retain valid `SourceRange` entries in `unit.spans`. | Rejects synthetic/corrupted span indices that would break debuginfo or panic backtraces. |

#### Trait Object Vtables (`DynVtableKey`) & Capturing Closure Lowering

Two language constructs that previously forced whole-world aggregation inside `iir::Package` lower cleanly per-`IirUnit` under `Fcu`:

1. **Demand-Constructed Trait Object Vtables (`DynVtableKey`):**
   - Whenever an `IirUnit` coerces a concrete type `T` to a trait object `dyn Trait<Args>`, lowering records `DynVtableKey { concrete_ty: TermId, env_shape: RuntimeEnvShapeId, trait_decl: DeclId, trait_args: ExtraSlice }` in `unit.vtables` and appends every vtable method's concrete `MonoKey` plus `DropGlue(T)` into `unit.callees`.
   - The CGU partitioner assigns each unique `DynVtableKey` deterministically to the owning CGU of the concrete `impl Trait for T` (or the coercing module for blanket impls), emitting a read-only constant vtable global (`size`, `align`, `drop_fn_ptr`, `method_fn_ptrs...`) whose layout hash feeds `CguCacheKeyInput::globals_hash`.
   - `IirOp::DropCall(DropTraitObject)` invokes the vtable's `drop_fn_ptr` directly without needing a package-wide vtable registry.
2. **Capturing Closures (`%{...} fn(...) -> ...`) with Runtime Environments:**
   - Each closure literal inside a function body owns a deterministic unit-local `DeclId` (synthesized from `(enclosing_decl, local_closure_idx)` — zero global counter!).
   - Its capture environment struct is interned in `Fcu::synthetic_decls`, while any runtime-dependent `quote` bindings referenced by captured values are delivered through the closure's `env_params` (or stored as carrier pointers inside the capture struct when the closure escapes its defining scope, subject to reachability checks in `FnVerify`).
   - Non-escaping closures passed to `inline` / generic higher-order functions (such as iterator adapters) monomorphize to direct `MonoKey` calls with zero indirect call overhead, while escaping closures lower to a concrete `IirUnit` trampoline sharing the exact same `verify_iir_unit` and CGU caching pipeline.

---

### 3.2 Parallel Codegen Units (CGUs), Direct LLVM-C Emission & Content-Addressed `.o`/`.bc` Caching

#### Replacing the Textual `.ll` Single-Module Bottleneck

```mermaid
flowchart TB
    R["Reachable MonoKey Closure<br/>(Parallel Work-Stealing Lowering)"] --> P["Deterministic CGU Partitioner"]
    P --> C1["CGU 0: builtin + std.mem<br/>Hash H0 -> Cache HIT (.flobj/.flbc)"]
    P --> C2["CGU 1: std.collections + fmt<br/>Hash H1 -> Cache HIT (.flobj/.flbc)"]
    P --> C3["CGU 2: json_kit.parser<br/>Hash H2 -> Cache HIT (.flobj/.flbc)"]
    P --> C4["CGU 3: main (DIRTY)<br/>Hash H3 -> Cache MISS"]
    C4 --> L["Direct LLVM-C API Builder<br/>(Worker-local LLVMContext + TargetMachine)"]
    L --> O["Parallel opt + Codegen<br/>(-O0 fast-path OR -O3 ThinLTO)"]
    O --> Cache["Write <H3>.flobj / <H3>.flbc<br/>(Atomic Rename)"]
    C1 & C2 & C3 & Cache --> Link["lld / mold Link (~40ms)<br/>(with --thinlto-jobs=N for -O3)"]
```

#### 1. Deterministic CGU Partitioning Strategy

Once the reachable `MonoKey` closure is discovered via parallel work-stealing BFS over `IirUnit::callees`, `vtables`, and `statics`, every unique `PhysicalCodegenKey` is assigned deterministically to a **Codegen Unit (`CguId`)**:

- **Canonical Home Module Ownership:** Each monomorphic function, static, and vtable belongs to its defining `(PkgId, ModuleId)`. Generic specializations are assigned deterministically either to their **canonical defining module** (for common upstream instantiations such as `std.collections.vec.Vec<u8>`, `std.string.String`, and `builtin` formatting primitives) or to the **instantiating module** (for user-type specializations like `Vec<UserRecord>`). Keeping common upstream instantiations anchored in their defining module ensures upstream `.flobj`/`.flbc` files remain **100% cache-stable across user edits**.
- **Deterministic Module Splitting:** If a single module exceeds **~250 functions** or **~8,000 IIR ops**, the partitioner splits it deterministically by sorted canonical symbol name into balanced shards (`mod#0`, `mod#1`, ...) so no single huge module creates a tail-latency straggler across 16 cores.
- **Zero Duplicate Codegen Across CGUs:** Because every `PhysicalCodegenKey` has exactly one owning `CguId`, cross-CGU references emit lightweight `external` declarations (carrying the exact certified LLVM attributes from `IirUnit::behavior`) rather than duplicating `linkonce_odr` bodies across modules.

| Build Mode | CGU Granularity | Optimization & LTO Strategy | Cache Artifact |
|---|---|---|---|
| **`luna test` (Default / Fast Dev)** | **Shared Lib CGUs** (1 per upstream module, e.g. `std.*`, `json_kit.*`) + **Test Harness Shard CGUs** (1 per test file or 16-test bucket) | `-O0` (or `-O1` if requested) direct LLVM-C -> `.o` (`FastISel=0` preserved for non-termination soundness per `tools.rs:1411`). **No ThinLTO** needed. | `.flobj` (ELF/Mach-O/COFF `.o`) |
| **`luna build` (Debug `-O0`/`-O1`)** | 1 CGU per `(PkgId, ModuleId)` (large modules split deterministically at ~250 fns / 8K IIR ops into `mod#0`, `mod#1`) | Parallel per-CGU `LLVMRunPasses` + `LLVMTargetMachineEmitToMemoryBuffer` across `min(cores, mem_cap)` workers. | `.flobj` (`.o`) |
| **`luna build -O2 / -O3` (Release)** | Same deterministic module-scoped CGUs (8–32 CGUs total) | **Parallel ThinLTO:** Each CGU emits **ThinLTO bitcode (`.flbc`)** with module summary index in parallel (`default<O3>` pre-link module simplification per CGU), cached by content hash; then `lld --thinlto-jobs=N --thinlto-cache-dir=...` executes cross-module inlining (preserving 100% of Flurry's hot-loop `Vec`/`String`/`json_kit` inlining!) and parallel machine-code generation across all cores! | `.flbc` (ThinLTO bitcode) + `lld` ThinLTO cache |

> [!TIP]
> **Why ThinLTO Solves Both Compile Speed AND Runtime SOTA Benchmarks:**
> Splitting into independent `.o` files without ThinLTO would prevent LLVM from inlining cross-module `std` / `json_kit` hot helpers at `-O3`, hurting benchmark throughput. With **per-CGU ThinLTO bitcode (`.flbc`) + `lld --thinlto-cache-dir`**, every unchanged upstream CGU skips IR emission and pre-link optimization completely, cross-module inlining across `std`/`json_kit`/`main` remains **100% intact**, and LLVM backend codegen scales linearly across 8–16 cores (turning the 16.4 s single-core `-O3` wall into **~1.6–2.1 s cold / ~0.55 s dirty-leaf**!).

> [!IMPORTANT]
> **Preserving `FastISel=0` Soundness at `-O0` (`tools.rs:1411`):**
> On LLVM targets where `FastISel` can mislower edge cases around non-terminating loops or structured unwind/trap blocks, `-O0` direct emission explicitly configures the worker's `LLVMTargetMachineRef` with `FastISel=0` (SelectionDAG ISel), preserving identical semantic soundness between legacy and FCU backends.

#### 2. Direct In-Process LLVM-C API Construction (Zero Textual `.ll` Parse Overhead)

Extend the existing `dlopen`-loaded `LlvmCapi` (`compiler/luna/src/host/llvm_capi.rs`) with direct IR builder C-API symbols (maintaining **zero Cargo dependencies** on LLVM crates):

- **Module & Builder Lifecycle:** `LLVMContextCreate`, `LLVMContextDispose`, `LLVMModuleCreateWithNameInContext`, `LLVMDisposeModule`, `LLVMCreateBuilderInContext`, `LLVMDisposeBuilder` (strictly worker-local — one `LLVMContext` and one `LLVMTargetMachineRef` per worker thread, zero shared LLVM locks!).
- **Type & Symbol Construction:** `LLVMIntTypeInContext`, `LLVMStructTypeInContext`, `LLVMPointerTypeInContext`, `LLVMFunctionType`, `LLVMAddFunction`, `LLVMAddGlobal`, `LLVMSetLinkage`, `LLVMSetInitializer`, `LLVMSetGlobalConstant`, `LLVMSetAlignment`.
- **Instruction Construction:** `LLVMAppendBasicBlockInContext`, `LLVMPositionBuilderAtEnd`, `LLVMBuildAlloca/Load/Store/GEP2/Call2/Br/CondBr/Switch/Phi/Ret/...` (plus atomic/volatile flags set directly via `LLVMSetVolatile` from `FieldFlags::VOLATILE` / `DeclFlags::VOLATILE`).
- **Direct Certified Attribute Attachment:** `LLVMAddAttributeAtIndex` attaches certified `memory(...)`, `willreturn`, `nounwind`, `nofree`, `nosync`, `noalias`, `readonly`, `nonnull`, and `captures(none)` straight from `IirUnit::behavior` and `IirUnit::separated_params` without formatting or reparsing attribute strings:

| Flurry `FnVerificationSummary` / `IirUnit` Fact | LLVM-C Attribute Attached via `LLVMAddAttributeAtIndex` | Soundness Precondition |
|---|---|---|
| `VerifyFlags::TERMINATES` | `willreturn` | Acyclic function (never cyclic SCC) + bounded loops + all callees `TERMINATES`. |
| `VerifyFlags::NO_TRAP_OR_UNWIND` | `nounwind` | Zero unelided checks/traps/panics/OOM aborts + all callees `NO_TRAP_OR_UNWIND`. |
| `VerifyFlags::NO_FREE` | `nofree` | No deallocation in body or callees. |
| `VerifyFlags::NO_SYNC` | `nosync` | Zero volatile accesses, atomics, or sync intrinsics in body or callees. |
| `MemoryEffect` (`None` / `ArgMemRead` / `ArgMemReadWrite` / `ReadOnly`) | `memory(none)` / `memory(argmem: read)` / `memory(argmem: readwrite)` / `memory(read)` | Proven by two-graph memory-effect verifier (or conservative `Unknown` -> omitted). |
| `param_contracts` (`PointerParamAttrs`) on pointer carriers | `readonly`, `nonnull`, `captures(none)`, `dereferenceable(N)` | Attached ONLY to pointer params and `lift *A` pointer env carriers (never `lift K` records). |
| `separated_params` (`separated(i, j)` for all pairwise disjoint pointers) | `noalias` | Proven disjoint by two-graph reachability/separation checks. |

- **Artifact Emission & Memory Bound:**
  - `LLVMWriteBitcodeToMemoryBuffer` (with ThinLTO module summary index enabled for `-O2`/`-O3` `.flbc`) and `LLVMTargetMachineEmitToMemoryBuffer` (for `-O0`/`-O1`/`luna test` `.flobj`).
  - Textual LLVM IR (`--emit llvm-ir`) is generated on demand via `LLVMPrintModuleToString` **only** when explicitly requested by the user or a snapshot test.
  - Concurrency is bounded by `min(available_cores, mem_cap)` (defaulting `mem_cap` so concurrent LLVM modules stay comfortably within host RAM), and each worker disposes its `LLVMModuleRef` and drops its source `IirUnit`s immediately after writing the `.flobj`/`.flbc` buffer.

#### 3. Content-Addressed CGU Cache Key

```rust
/// Exact deterministic cache key for a single CGU `.flobj` or `.flbc`.
pub struct CguCacheKeyInput<'a> {
    pub compiler_codegen_abi: u32,       // bumped on LLVM lowering ABI change
    pub llvm_major_version: u16,
    pub target_triple: &'a str,
    pub target_cpu: &'a str,
    pub target_attrs: &'a str,
    pub opt_level: OptimizationLevel,
    pub lto_mode: LtoMode,               // None | ThinLto
    /// Sorted list of `(mangled_symbol, IirUnit::content_hash)` defined in this CGU.
    pub defined_units: &'a [([u8; 32], [u8; 32])],
    /// Sorted list of `(mangled_symbol, external_abi_and_behavior_hash)` referenced from other CGUs.
    /// Guarantees external signature / LLVM-attribute changes invalidate callers cleanly!
    pub external_decls: &'a [([u8; 32], [u8; 16])],
    /// Sorted static initializers & vtable layout hashes owned by this CGU.
    pub globals_hash: [u8; 32],
}
// Key = Blake3_256(CguCacheKeyInput) -> cache/cgu/<hex[0..2]>/<hex>.{flobj,flbc}
```

**Cache Correctness & Concurrency Invariants:**
1. **External ABI, Behavior & Environment Shape Invalidation:** Each entry in `external_decls` hashes the callee's or drop root's calling convention, parameter/return LLVM types, `RuntimeEnvShapeId` / `EnvAbiKind` carrier layout, `error_row`/`effect_row` ABI tag, and certified `BehaviorAttributes`. If an upstream callee loses `willreturn` or changes a `quote` carrier from `lift K` to `lift *K`, every caller CGU's `CguCacheKey` changes automatically and misses cleanly — never linking stale callsite assumptions.
2. **Atomic Lock-Free Publishing:** Cache misses write the complete `.flobj`/`.flbc` buffer to `cache/cgu/<hex[0..2]>/.tmp.<pid>.<tid>` and publish via atomic `rename()` onto `<hex>.{flobj,flbc}`. Concurrent `luna build` / `luna test` invocations never observe partially written object files.
3. **Zero Re-Emit on Cache Hit:** When `<hex>.{flobj,flbc}` already exists on disk (and passes header magic validation), the CGU skips LLVM module creation, IR building, optimization, and codegen entirely — passing the cached file path straight to `lld`/`mold`.

#### 4. Fixing `luna test` (56 s Warm → <= 1.8 s Full / <= 0.35 s Single Dirty Test)

Under the new architecture, `luna test` in `json_kit` eliminates both whole-package cloning (`synthesize_error_test_adapter(&mut Package)` / `synthesize_batch_test_root(&mut Package)`) and redundant library recompilation:

1. **Load upstream `.flimg`s (`builtin`, `meta`, `build`, `attrs`, `std`)** via `mmap` (**< 1 ms**).
2. **Incremental `Fcu` check of `json_kit`** (loads unchanged `json_kit` module `.flimg`s; only re-elaborates + `FnVerify`s the edited file/test — **~30–80 ms**).
3. **CGU compilation:**
   - All `std` & unchanged `json_kit` library CGUs hit the `.flobj` cache (**0 ms** LLVM work!).
   - Only the modified library module CGU (if any) + the tiny **test-entry dispatch CGU** are emitted via direct LLVM-C at `-O0` (**~40–120 ms**).
   - **On-the-Fly `!E void` Test Harness Shim:** When a `test foo` block returns an error-qualified type `!E void`, the test runner synthesizes a tiny 12-op `IirUnit` wrapper directly in the test-dispatch CGU that calls `foo()`, matches `IirOp::ErrorElim` on the error tag, formats/reports the error payload on failure, and returns exit status `0` or `1` — requiring **zero `Package::clone()`** and **zero AST mutation**.
4. **Fast Link (`lld` / `mold`):** Links cached library `.flobj`s + test-dispatch `.flobj` into a single test binary (**~40–60 ms**).
5. **Parallel Native Execution:** Runs all selected tests in parallel across worker processes using `--test-slot <idx>` (preserving full crash/abort process isolation semantics, **~100–300 ms**).

##### Concrete On-the-Fly `!E void` Test-Harness Shim (Zero Package Mutation)

Consider a fallible Flurry test in `json_kit`:

```flurry
enum DecodeErr {
    Truncated,
    InvalidEscape,
}

fn parse_magic(len: usize) -> !DecodeErr u32 {
    if len < 4 {
        return error DecodeErr.Truncated;
    }
    42u32
}

test decode_header_rejects_short {
    let val = parse_magic(8)!;
    if val != 42u32 {
        return error DecodeErr.InvalidEscape;
    }
}
```

In the legacy driver, running `decode_header_rejects_short` required cloning `nir::Package` and mutating it via `synthesize_error_test_adapter(&mut Package)` and `synthesize_batch_test_root(&mut Package)`. Under FCU, `fcu.pkg_tests(pkg)` already lists `DeclId(decode_header_rejects_short)` and its `DeclSig` reports `error_row = [DecodeErr]`. The test-dispatch CGU emits a tiny `IirUnit` shim directly into the test-shard CGU without touching `Fcu`'s declaration tables:

```text
(iir-unit
  (symbol "luna$test_shim$0")
  (params ())
  (env-params ())
  (return i32)
  (error-row ())
  (effect-row ())
  (ops
    (0 call "json_kit$decode_header_rejects_short" (args) -> v0)
    (1 error-elim v0
       (ok _ => (2 const-i32 0 -> v1))
       (err e =>
          (3 call "builtin$test_runtime$report_error_tag" (args e))
          (4 const-i32 1 -> v1)))
    (5 ret v1)))
```

The test-dispatch entry `main(argc, argv)` switches on `--test-slot <idx>` across an array of `fn() -> i32` function pointers (`[luna$test_shim$0, ...]`). Adding or editing a single test changes **only** that test's `IirUnit` and the tiny test-dispatch CGU; all `std.*` and `json_kit.*` library `.flobj` files hit disk cache in 0 ms.

---

### 3.3 Worked End-to-End Lowering & Direct LLVM-C Emission Walkthrough

To show how `BodyIr`, `FnVerificationSummary`, `IirUnit`, `CguCacheKeyInput`, and direct `LlvmCapi` calls fit together without any `nir::Package` or textual `.ll` intermediate, compare the two concrete specializations of `ScratchBuffer.with_capacity` from §3.1:

- **Instance A (Default Allocator):** `MonoKey { decl: with_capacity, type_args: [u8, DefaultAllocator], env_shape: DefaultZeroSize }`
- **Instance B (Custom Arena):** `MonoKey { decl: with_capacity, type_args: [u8, Arena], env_shape: PtrCarrier(Arena) }`

#### Step 1: Canonical S-Expression `IirUnit` Dumps (`DisplayWithFcu`)

```text
;; Instance A: DefaultAllocator -> zero env_params, empty error_row (OOM aborts)
(iir-unit
  (symbol "std$scratch$ScratchBuffer_with_capacity$u8$default")
  (params ((p0 usize)))
  (env-params ())
  (return (struct ScratchBuffer (u8 DefaultAllocator)))
  (error-row ())
  (effect-row ())
  (behavior (willreturn) (may-abort-oom) (memory argmem-readwrite))
  (ops
    (0 call "std$vec$Vec_try_with_capacity$u8$default" (args p0) -> v0)
    (1 error-elim v0
       (ok v1 => (2 struct-init ScratchBuffer (v1)))
       (err _ => (3 call "builtin$control$runtime_abort" (args))))
    (4 ret v2)))

;; Instance B: Custom Arena -> 1 pointer env_param (*Arena), error_row = [AllocErr]
;; Shared physically across ALL distinct Arena instances (arena_a, arena_b, ...)!
(iir-unit
  (symbol "std$scratch$ScratchBuffer_with_capacity$u8$ptr_Arena")
  (params ((p0 usize)))
  (env-params ((e0 (lift-ptr *Arena) (attrs nonnull))))
  (return (struct ScratchBuffer (u8 Arena)))
  (error-row (AllocErr))
  (effect-row ())
  (behavior (willreturn) (nounwind) (memory argmem-readwrite))
  (ops
    (0 call "std$vec$Vec_try_with_capacity$u8$ptr_Arena" (env e0) (args p0) -> v0)
    (1 error-elim v0
       (ok v1 => (2 struct-init ScratchBuffer (v1)) (3 error-wrap-ok v2 -> v3))
       (err e => (4 error-wrap-err AllocErr e -> v3)))
    (5 ret v3)))
```

Observe three key architectural consequences directly visible in the S-expression dumps:
1. **Zero `AllocErr` Overhead on the Default Path:** Instance A has `(error-row ())` and `(env-params ())` — callers receive the raw struct directly in registers with zero tag byte and zero allocator pointer argument. Because OOM calls `builtin.control.runtime_abort()`, `NO_TRAP_OR_UNWIND` is cleared (`may-abort-oom`) so LLVM does not attach `nounwind` incorrectly if unwinding is enabled.
2. **Typed Environment Carrier + Error Transport on Custom Allocators:** Instance B passes `e0: *Arena` as an explicit pointer parameter tagged `nonnull` (never attached to by-value `lift K` records!) and returns a tagged `(i8 tag, payload)` value for `(error-row (AllocErr))`. Because OOM returns `error AllocErr.OutOfMemory` instead of trapping, Instance B retains `(nounwind)`.
3. **Zero Continuation Overhead:** Neither instance touches `IirOp::EffectRequest` or `IirOp::EffectHandle`; `verify_iir_unit` contract (f) checks statically that `error-elim` and `error-wrap-*` never reference `effect-row`.

#### Step 2: Direct LLVM-C API Builder Sequence (Inside Worker Thread `T`)

When Instance B misses the `.flobj`/`.flbc` cache, worker `T` constructs its LLVM function directly in `T`'s private `LLVMContextRef` without emitting a single byte of textual `.ll`:

```text
1. fn_ty = LLVMFunctionType(llvm_tagged_err_ty(AllocErr, ScratchBuffer), [ptr_ty, i64_ty], 2, false)
2. llvm_fn = LLVMAddFunction(module, "std$scratch$ScratchBuffer_with_capacity$u8$ptr_Arena", fn_ty)
3. Attach function-level certified attributes via LLVMAddAttributeAtIndex(llvm_fn, LLVMAttributeFunctionIndex, ...):
     - willreturn, nounwind, memory(argmem: readwrite)
4. Attach env pointer carrier attributes via LLVMAddAttributeAtIndex(llvm_fn, 1 /* param 0 = e0 */, ...):
     - nonnull  (only because e0 is a `lift *Arena` pointer carrier!)
5. entry_bb = LLVMAppendBasicBlockInContext(ctx, llvm_fn, "entry")
   LLVMPositionBuilderAtEnd(builder, entry_bb)
6. v0 = LLVMBuildCall2(builder, callee_fn_ty, callee_fn, [e0, p0], 2, "v0")
7. Emit tag extract + LLVMBuildCondBr on error tag -> ok_bb / err_bb -> LLVMBuildRet
8. Run LLVMRunPasses(module, "default<O3>", target_machine, pass_opts)
9. buf = LLVMWriteBitcodeToMemoryBuffer(module)   // for -O3 ThinLTO .flbc
   write_atomic("cache/cgu/<h[0..2]>/<h>.flbc", buf)
10. LLVMDisposeMemoryBuffer(buf); LLVMDisposeModule(module); drop(cgu_iir_units);
```

Because `CguCacheKeyInput::external_decls` includes `(symbol("std$vec$Vec_try_with_capacity$u8$ptr_Arena"), hash(callee_sig, env_shape=PtrCarrier(Arena), behavior))`, editing an unrelated function in `main.fl` produces the exact same `Blake3_256` hash for this CGU and hits `cache/cgu/<h[0..2]>/<h>.flbc` in ~0.05 ms.

---

## 4. On-Disk Package Image & Incremental Persistence (`.flimg`)

Following [`docs/compilation/dod-and-parallelism.md`](../dod-and-parallelism.md) §2 and [`docs/compilation/incremental-architecture.md`](../incremental-architecture.md) §2–3, `.flimg` replaces all hand-written `package_cache.rs` (`FLPK` / `FLUB` v1–v4) and `nir::codec` serializers with an **in-memory-isomorphic, 4 KiB page-aligned, zero-copy `mmap` immutable binary archive**.

### 4.1 Binary Layout & Exact `#[repr(C)]` Section Directory (`FLIM` v1)

```text
+-------------------------------------------------------------------------+ 0x0000 (4 KiB aligned)
| Section 0: FlimgHeader (Fixed 4096 B page)                              |
|   magic: [u8; 4] = *b"FLIM", format_ver: u32 = 1, compiler_abi: u64     |
|   pkg_identity: u64, target_bits: u32, flags: u32                       |
|   pkg_merkle_key: [u8; 32], header_checksum: [u8; 16] (xxh3_128)        |
|   section_dir: [SectionEntry; 12]  (offset_4k, byte_len, elem_count)    |
|   file_byte_len: u64, chunk_count: u32 (64 KiB page-block xxh3_64 table)|
+-------------------------------------------------------------------------+ 4 KiB aligned
| Section 1: ChunkChecksumTable ([u64; num_64k_chunks])  [Demand-Verified]|
+-------------------------------------------------------------------------+ 4 KiB aligned
| Section 2: ImportTableSection  (O(|external_refs|) — tiny!)             |
|   - ImportedPkgEntry { pkg_merkle: [u8; 16], pkg_identity: u64, ... }   |
|   - ImportedDeclEntry { pkg_idx: u16, stable_def_hash: [u8; 16], ... }  |
|   (Binds every high-bit `1 + 31` handle in O(1) without renumbering!)   |
+-------------------------------------------------------------------------+ 4 KiB aligned
| Section 3: StringPoolSection  (UTF-8 bytes + [u32] offsets -> SymId)    |
+-------------------------------------------------------------------------+ 4 KiB aligned
| Section 4: TermSection        (Position-independent SemanticPool slice) |
|   - tags: [RawTag(u8)]                                                  |
|   - data: [u32]                                                         |
|   - extra: [u32]                                                        |
|   - runtime_env_shapes: [RuntimeEnvShapePod]                            |
+-------------------------------------------------------------------------+ 4 KiB aligned
| Section 5: DeclTableSection   (Dense [DeclEntryPod] indexed by local id)|
|   - DeclKind(u8), DeclFlags(u32), SafetyLevel(u8), ContractBoundary(u8) |
|   - sig_term: TermId, layout_offset: u32, const_val: TermId             |
|   - header_hir_hash: [u8; 16], body_hir_hash: [u8; 16]                  |
|   - decl_extra: [u32] (struct fields, enum variants, trait methods)     |
+-------------------------------------------------------------------------+ 4 KiB aligned
| Section 6: ExportSwissTableSection  (Static SIMD open-addressed table)  |
|   - ctrl: [u8; cap + 16]  (16-byte SIMD group mirror at tail!)          |
|   - slots: [ExportSlotPod; cap]                                         |
|   - Key = fixed-seed rapidhash/xxh3_64(module_local_id, name_utf8)      |
+-------------------------------------------------------------------------+ 4 KiB aligned
| Section 7: ImplSwissTableSection    (Static SIMD open-addressed table)  |
|   - ctrl: [u8; cap + 16]                                                |
|   - slots: [ImplSlotPod; cap]                                           |
|   - Key = (StableDefHash128(Trait), StableDefHash128(TypeHead))         |
|   - BlanketList CSR + NamedImpl references                              |
+-------------------------------------------------------------------------+ 4 KiB aligned
| Section 8: FnSummarySection   (Dense [FnVerificationSummary] + extra)   |
|   - Fixed 96 B Pod structs + summary_extra: [u32]                       |
|   - Downstream NEVER re-verifies upstream packages!                     |
+-------------------------------------------------------------------------+ 4 KiB aligned
| Section 9: DepGraphCsrSection (CSR reverse deps + 2-bit status bitmap)  |
|   - offsets: [u32] (high bit = inline single-edge target!)              |
|   - edges: [u32]                                                        |
+=========================================================================+ <-- COLD BOUNDARY
| Section 10: BodyIndex + BodyIrSection  [COLD — OS Demand-Paged!]        |
|   - body_index: [BodySlicePod { offset, byte_len, node_count, flags }]  |
|   - body_blobs: flat SoA BodyIr payloads (ops, data, tys, extra, plans) |
|   - Opaque runtime bodies in std are NEVER faulted into RAM on `check`! |
+-------------------------------------------------------------------------+ 4 KiB aligned
| Section 11: ColdMetaSection            [COLD — OS Demand-Paged!]        |
|   - SpanMap (item-relative offsets), ReflectionSpans,                   |
|     CanonicalDeclarationPath, ExpansionSources, doc comments            |
|   - Touched ONLY on diagnostic rendering, reflection, or debuginfo!     |
+-------------------------------------------------------------------------+
```

#### Section-by-Section Layout & Performance Rationale

1. **Page-Aligned Hot/Cold Partitioning:** Every section starts at a strict 4,096-byte (`0x1000`) boundary. Sections 0–9 contain all hot metadata needed for name resolution, trait solving, signature lookup, verification summaries, and incremental dependency diffing. Sections 10–11 begin past the **Cold Boundary** so that OS virtual-memory page faults on Sections 0–9 never accidentally pull `BodyIr` or `SpanMap` pages into physical RAM.
2. **Section 2 (`ImportTableSection`) — Zero-Renumbering Handle Binding:** Every `DeclId` and `TermId` inside Sections 4–10 uses position-independent encoding (`1 + 31` / `[lane: 8 | local_idx: 24]` per `01-semantic-pool.md`): local handles point into this `.flimg` directly, while external handles index into `ImportTableSection`. On load, `MappedFlimg::open_and_bind` resolves each `ImportedDeclEntry` (`pkg_idx`, `stable_def_hash`) against already-loaded upstream `Fcu` packages into a flat `bound_imports: Box<[DeclId]>` array in `O(|imports|)` (~0.1 ms), requiring **zero rewriting** of `TermSection` or `BodyIrSection`!
3. **Sections 6 & 7 (`ExportSwissTableSection`, `ImplSwissTableSection`) — Direct SIMD Probes on `mmap`:** Both tables store a 16-byte mirrored control tail (`ctrl: [u8; cap + 16]`) identical to in-memory SwissTables. A lookup hashes `(module_local_id, name_utf8)` or `(StableDefHash128(Trait), StableDefHash128(TypeHead))` with fixed-seed `xxh3_64` / `rapidhash`, loads a 16-byte SIMD vector straight from the `mmap` page, and matches candidates in ~15 ns with zero hash-table reconstruction at startup.
4. **Section 8 (`FnSummarySection`) — Zero Upstream Re-Verification:** Stores a dense array of fixed 96-byte `FnVerificationSummary` Pod structs followed by the concatenated `summary_extra: [u32]` array. Downstream packages read upstream summaries directly off `mmap` pages without ever touching upstream `BodyIr`s.
5. **Section 9 (`DepGraphCsrSection`) — Inline Single-Edge Compression:** Uses Compressed Sparse Row (CSR) encoding where `offsets[i]` sets bit 31 when node `i` has exactly one outgoing reverse-dependency edge (storing the target directly in bits `0..31` without touching `edges`), cutting edge storage by ~40% on typical leaf-heavy dependency graphs.
6. **Sections 10 & 11 (`BodyIrSection`, `ColdMetaSection`) — Strict OS Demand Paging:** `BodyIndex` maps `local_decl -> BodySlicePod { offset, byte_len, node_count, flags }`. During `luna check`, only transparent upstream bodies (e.g., an inline helper or comptime function actually invoked by `main.fl`) have their individual 4 KiB pages faulted in; opaque `std` bodies and `ColdMetaSection` remain completely unmapped unless codegen, diagnostic rendering, or `meta.*` reflection requests them.

---

### 4.2 Exact Rust Interface for `.flimg` Zero-Copy Access & Safety

```rust
/// Fixed-size 4 KiB header at offset 0 of every `.flimg` file.
#[repr(C, align(4096))]
pub struct FlimgHeader {
    pub magic: [u8; 4],                    // *b"FLIM"
    pub format_version: u32,               // 1
    pub compiler_abi_hash: u64,
    pub package_identity: u64,
    pub target_pointer_bits: u32,          // 0 = target-independent, 32, or 64
    pub flags: u32,                        // bit 0: is_module_shard, bit 1: has_bodies
    pub pkg_merkle_key: [u8; 32],
    pub header_checksum: [u8; 16],         // xxh3_128 over header bytes [0..offsetof(header_checksum)]
    pub file_byte_len: u64,
    pub chunk_count: u32,                  // ceil(file_byte_len / 65536)
    pub _pad: u32,
    pub sections: [SectionEntry; 12],
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SectionEntry {
    pub byte_offset: u64,                  // strictly 4096-byte aligned
    pub byte_len: u64,
    pub elem_count: u32,
    pub flags: u32,
}

/// Safe zero-copy handle over an immutable content-addressed `.flimg` mmap.
pub struct MappedFlimg {
    mmap: MmapRegion,                      // PROT_READ | MAP_PRIVATE over immutable inode
    /// 1 bit per 64 KiB chunk: 0 = unverified, 1 = verified against Section 1 checksum.
    /// Guarantees demand-paged integrity checks without forcing OS to read cold pages!
    verified_chunks: Box<[AtomicU64]>,
    /// Resolved ImportTable mapping (local import index -> live Fcu DeclId / PkgId).
    /// Populated once at load in O(|imports|) (~0.1 ms).
    bound_imports: Box<[DeclId]>,
}

impl MappedFlimg {
    /// Open immutable content-addressed `<hash>.flimg`, verify ONLY the 4 KiB header
    /// and section bounds (O(1), < 0.05 ms!), and bind `ImportTable` against upstream Fcu packages.
    pub fn open_and_bind(path: &Path, fcu: &Fcu) -> Result<Self, FlimgError>;

    /// Ensure all 64 KiB chunks overlapping `[byte_offset..byte_offset+byte_len]` have
    /// passed xxh3_64 integrity verification (atomic fast-path check on subsequent reads).
    #[inline]
    fn ensure_range_verified(&self, byte_offset: u64, byte_len: u64) -> Result<(), FlimgError>;

    /// Zero-copy SIMD SwissTable lookup straight off mmap pages!
    pub fn lookup_export(&self, mod_local: u32, name: &str) -> Result<Option<DeclId>, FlimgError>;

    /// Zero-copy SIMD SwissTable impl lookup by `(StableDefHash128(Trait), StableDefHash128(Head))`.
    pub fn lookup_impl_slot(&self, trait_hash: [u8; 16], head_hash: [u8; 16]) -> Result<&[DeclId], FlimgError>;

    /// O(1) slice access to a function's immutable `FnVerificationSummary` (zero deserialization!).
    pub fn fn_summary(&self, local_decl: u32) -> Result<&FnVerificationSummary, FlimgError>;

    /// Demand-paged zero-copy borrow of ONE function's `BodyIr` (faults in ONLY its pages!).
    pub fn body_ir(&self, local_decl: u32) -> Result<Option<BodyIrRef<'_>>, FlimgError>;
}
```

#### Step-by-Step Load & Demand Verification Walkthrough

1. **`MappedFlimg::open_and_bind(path, fcu)` (O(1) header check + O(|imports|) bind):**
   - `open(O_RDONLY)` + `fstat` to verify `actual_file_len >= 4096`.
   - `mmap(PROT_READ | MAP_PRIVATE)` over `actual_file_len` bytes.
   - Read the first 4,096 bytes as `FlimgHeader` (safe Pod copy/cast after length and alignment check) and validate in order:
     1. `magic == *b"FLIM"` and `format_version == 1`;
     2. `compiler_abi_hash == CURRENT_COMPILER_ABI_HASH`;
     3. `target_pointer_bits == 0 || target_pointer_bits == fcu.target_pointer_bits()`;
     4. `file_byte_len == actual_file_len` and `chunk_count == ceil(file_byte_len / 65536)`;
     5. `header_checksum == xxh3_128(&header_bytes[0..offsetof(header_checksum)])` AND full-page checksum over `sections[0..12]` (covered by Section 1 chunk 0);
     6. Every `SectionEntry` has `byte_offset % 4096 == 0`, checked addition `byte_offset.checked_add(byte_len) <= Some(file_byte_len)`, non-overlapping section ranges, and exact `elem_count * size_of::<Pod>()` fit;
     7. `Section 1` (`ChunkChecksumTable`) has `elem_count == chunk_count` and `byte_len >= chunk_count * 8`.
   - Verify the chunks covering `Section 1` and `Section 2` (`ImportTableSection`), check every `ImportedPkgEntry`'s `pkg_merkle` against the corresponding live upstream package in `fcu`, and resolve every `ImportedDeclEntry` into `bound_imports`.
2. **`ensure_range_verified(byte_offset, byte_len)` (Lock-Free Verify-Once Fast Path):**
   - Computes `first_chunk = (byte_offset / 65536) as usize` and `last_chunk = ((byte_offset + byte_len - 1) / 65536) as usize`.
   - For each chunk `c ∈ first_chunk..=last_chunk`:
     - Fast path: `verified_chunks[c / 64].load(Ordering::Acquire) & (1u64 << (c % 64)) != 0` -> already verified in 1 CPU cycle!
     - Cold path (first touch of this 64 KiB page block): computes `xxh3_64` over `mmap[c*65536 .. min((c+1)*65536, file_byte_len)]` and compares against `chunk_checksums[c]`. On match, executes `verified_chunks[c / 64].fetch_or(1u64 << (c % 64), Ordering::Release)`. On mismatch, returns `Err(FlimgError::ChunkChecksumMismatch { chunk: c })` without setting the bit.

#### Rust Memory-Safety Iron Laws (Zero UB, per [`dod-and-parallelism.md`](../dod-and-parallelism.md) §2.1)

1. **Zero `SIGBUS` UB:** Every `.flimg` file is named by its content hash (`cache/flimg/<hex[0..2]>/<hex>.flimg`), written completely to a unique temp file `.tmp.<pid>.<tid>` in the same directory, `fsync`/closed, and published via atomic `rename()`. An already-published `.flimg` inode is **never truncated or modified in place**.
2. **Zero Invalid Discriminant UB:** No `mmap` byte range is ever transmuted to `&[RustEnum]` or `&[bool]`. Every on-disk slice is a `#[repr(C)]` Pod struct composed solely of integer primitives and `#[repr(transparent)] struct RawTag(u8)` (all 256 bit patterns valid in Rust), validated by bounds + alignment checks before slicing via `bytemuck`-style safe Pod casting.
3. **Deterministic Cross-Process Hashing:** Both SwissTables (`ExportSwissTable`, `ImplSwissTable`) use a fixed-seed deterministic hash (`xxh3_64` / `rapidhash`, never `RandomState`) over process-independent physical keys (`UTF-8` bytes for exports; `StableDefHash128` pairs for impl slots).
4. **Demand-Paged Chunk Integrity:** Opening a 3.5 MiB sysroot `.flimg` verifies **only the 4 KiB header** (~2 µs). Each 64 KiB chunk is checksum-verified lazily on first access via `verified_chunks` atomic bitmap, keeping cold pages unmapped in OS physical RAM.

#### Corruption, Compatibility & Rejection Matrix

Every malformed, stale, or corrupted `.flimg` is rejected deterministically as `Err(FlimgError::...)` and triggers a clean fallback to cold rebuild — **zero panics, zero UB, zero silent miscompilations**:

| Fault / Edge Case | Detection Point | Returned `FlimgError` | Recovery Behavior |
|---|---|---|---|
| Truncated file (`< 4096 B` or `< header.file_byte_len`) | `open_and_bind` (`fstat` vs header) | `FlimgError::TruncatedFile` | Discard cache entry, rebuild package cold |
| Wrong magic or `format_version != 1` | `open_and_bind` header check | `FlimgError::UnsupportedFormat` | Rebuild package cold |
| Different compiler build (`compiler_abi_hash` mismatch) | `open_and_bind` header check | `FlimgError::AbiMismatch` | Rebuild package cold under new ABI |
| Misaligned section (`byte_offset % 4096 != 0`) or overlapping/OOB section | `open_and_bind` section directory check | `FlimgError::InvalidSectionBounds` | Reject & rebuild cold |
| Upstream package changed (`ImportedPkgEntry::pkg_merkle` mismatch) | `open_and_bind` import binding | `FlimgError::StaleUpstreamDependency` | Re-elaborate dependent package cleanly |
| Single-bit flip in hot metadata or cold 64 KiB `BodyIrSection` chunk | `ensure_range_verified` on first chunk touch | `FlimgError::ChunkChecksumMismatch` | Abort image use, unlink corrupted cache file, rebuild cold |
| Out-of-range `RawTag(u8)` or invalid `VerifyFlags` reserved bit | Checked decode at accessor boundary (`fn_summary`, `body_ir`, `term_at`) | `FlimgError::InvalidTagOrFlags` | Reject without UB; fall back to cold rebuild |
| Out-of-bounds `ExtraSlice` (`start + len > extra.len()`) | Bounds-checked slice helper before returning `&[u32]` | `FlimgError::SliceOutOfBounds` | Reject without panic; fall back to cold rebuild |

---

### 4.3 Two-Tier Persistence & Dirty-Leaf `main.fl` Trace (`<= 150 ms`)

To combine near-instant cold reuse of upstream libraries with sub-millisecond writes during active editing, `.flimg` operates in two tiers:

- **Closed-Upstream Packages (`builtin`, `meta`, `build`, `attrs`, `std`, `json_kit`, etc.):** Persisted as immutable package-level `.flimg` archives. Total on-disk size for the entire 6-package sysroot: **~3.2 MiB** (hot sections 0–9: **~1.1 MiB**; cold `BodyIr` + `SpanMap` sections 10–11: **~2.1 MiB**).
- **Primary (Actively Edited) Package:** Persisted as **per-module `.flimg` shards** (~15–60 KiB each, atomic write + rename in **< 0.1 ms**). Editing one module rewrites only that module's shard without re-emitting untouched sibling modules.

#### Exact Trace: 1-Line Edit Inside a Function Body in `main.fl` (`luna check`)

1. **Stage 1–2 (`~2 ms`):** `stat` primary package files (`main.fl` mtime/hash changed; all upstream packages match closed Merkle keys).
2. **Load Upstream `.flimg`s (`~0.8 ms`):** `mmap` 6 sysroot `.flimg`s + `json_kit.flimg` + unchanged primary module `.flimg`s; verify headers + bind `ImportTable`s. **0 upstream signatures, 0 upstream bodies, and 0 upstream `FnVerify`s are re-run!**
3. **Stage 3–5 Incremental Funnel (`~5 ms`):** Localized `reparse_incremental` of the edited top-level function in `main.fl`; `HeaderAstHash` unchanged -> `ExportSlot`/`ImplSlot` untouched; `BodyHirHash` changed for 1 `DeclId` (opaque `fn`) -> **Stage 5 Strong Early Cutoff** marks ONLY `FnBody(d)` and `FnVerify(Decl(d))` as `MaybeDirty`!
4. **Re-Elab + `FnVerify` of 1 Function (`~12–35 ms`):** `UnitElab` elaborates that single function in `pt.scratch` (looking up upstream signatures/impls straight off `mmap` SwissTables in O(1)); `FnVerify` checks that single function against callees' cached `FnVerificationSummary`s, drops `BodyIr`, and writes the updated `main.flimg` shard (`< 0.1 ms`).
5. **Process startup + CLI overhead (`~15–25 ms`):** Total wall-clock: **~35–70 ms** (well under the **<= 150 ms** budget, with **> 2x safety margin**!).

#### Trace Comparison: Body-Only Edit vs Public Signature Edit

- **Body-only edit in an opaque `pub fn` (or private helper whose `summary_hash` did not change):** Early cutoff terminates at `FnVerify(Decl(d))`; **0 callers** re-elaborate or re-verify (**~35–70 ms** total).
- **1-line header/signature edit in `main.fl` propagating to 10 callers in `main.fl`:** `HeaderAstHash` changes -> `DepGraphCsrSection` reverse edges mark `DeclSig(d)` and the 10 direct caller units in `main.fl` as `MaybeDirty` -> all 11 units re-elaborate and re-verify in parallel across worker threads while upstream `.flimg`s remain untouched -> finishes in **~85–125 ms** (still comfortably inside the **<= 150 ms** SLA).

#### End-to-End Stage 1–5 Early Cutoff Matrix (`incremental_funnel.rs` × `.flimg` × CGU Cache)

Every layer of the incremental pipeline publishes a content-addressed fingerprint so downstream work stops at the earliest stage where semantic meaning did not change:

| Funnel Stage | Input Fingerprint Compared | Stored In | Early-Cutoff Boundary When Equal |
|---|---|---|---|
| **Stage 1: Package Merkle** | `pkg_merkle_key: [u8; 32]` (file hashes + manifest + upstream Merkle keys) | `.flimg` Section 0 (`FlimgHeader`) | Entire upstream package mounts via `mmap` in `< 0.2 ms`; **0 parsing, 0 elab, 0 `FnVerify`**. |
| **Stage 2: File & Item AST** | `mtime`/`Blake3` file hash + per-item `HeaderAstHash` / `BodyAstHash` | Primary `.flimg` shard Section 5 | Untouched files and untouched items in an edited file skip HIR lowering and keep existing `DeclTable` slots. |
| **Stage 3: Declaration Signature** | `header_hir_hash: [u8; 16]` + `DeclSig` canonical `TermId` hash | `.flimg` Section 5 + `DepGraphCsrSection` | `ExportSlot` and `ImplSlot` stay clean; **0 callers** of a `pub fn` re-run `FnBody` or `FnVerify`. |
| **Stage 4: Body HIR** | `body_hir_hash: [u8; 16]` (comments & whitespace stripped) | `.flimg` Section 5 | Comment/formatting edits inside a function body skip `FnBody` elaboration and `FnVerify` completely. |
| **Stage 5: Verification Summary** | `FnVerificationSummary::summary_hash: [u8; 16]` | `.flimg` Section 8 (`FnSummarySection`) | Local refactors inside a `Private` helper that preserve `footprint`/`reachability`/`VerifyFlags` cut off all same-module private callers. |
| **Stage 6: Lowered `IirUnit`** | `IirUnit::content_hash: [u8; 32]` (span-free unless `-g`) | In-memory `Fcu::iir_units` | Semantically equivalent body edits (e.g., variable renames or dead-code edits) preserve `CguCacheKeyInput`. |
| **Stage 7: CGU Artifact** | `Blake3_256(CguCacheKeyInput)` (`defined_units` + `external_decls` + `globals_hash`) | `cache/cgu/<hex[0..2]>/<hex>.{flobj,flbc}` | Unchanged CGUs skip LLVM IR construction, `LLVMRunPasses`, and codegen completely (`0 ms` LLVM work). |

---

### 4.4 `FlimgWriter` Single-Pass Deterministic Serialization Protocol & On-Disk Pod Schemas

To guarantee **Gate 2 (Thread-Count Determinism: `-j 1` vs `-j 16`)**, two compilations of identical inputs must produce bit-identical `.flimg` images regardless of worker thread scheduling order. `FlimgWriter` achieves this in a single sequential pass over canonicalized Pod tables without allocating intermediate serializer trees:

#### Exact On-Disk Pod Schemas for Key Sections

Every struct below is `#[repr(C)]`, contains zero implicit padding, and uses only primitive integers or `RawTag(u8)` so it can be sliced directly from `mmap` pages without deserialization:

```rust
/// Section 2: Imported upstream package entry (32 bytes, align 8).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImportedPkgEntry {
    pub pkg_merkle: [u8; 16],      // truncated 128-bit prefix of upstream pkg_merkle_key
    pub pkg_identity: u64,
    pub decl_start: u32,           // start index in ImportedDeclEntry table
    pub decl_count: u32,
}

/// Section 2: Imported external declaration reference (24 bytes, align 4).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImportedDeclEntry {
    pub stable_def_hash: [u8; 16], // 128-bit stable identity in upstream package
    pub pkg_idx: u16,              // index into ImportedPkgEntry[]
    pub expected_kind: u8,         // RawTag(DeclKind) for load-time sanity check
    pub _pad: u8,
    pub local_import_slot: u32,    // position-independent import handle index
}

/// Section 6: Static SIMD ExportSwissTable slot (16 bytes, align 8).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExportSlotPod {
    pub key_hash: u64,             // fixed-seed xxh3_64(module_local_id, name_utf8)
    pub name_sym: u32,             // SymId into Section 3 StringPoolSection
    pub target_decl: u32,          // local DeclId or high-bit import slot
}

/// Section 7: Static SIMD ImplSwissTable slot (40 bytes, align 8).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImplSlotPod {
    pub trait_hash: [u8; 16],      // StableDefHash128(Trait)
    pub head_hash: [u8; 16],       // StableDefHash128(TypeHead)
    pub impl_list_start: u32,      // start offset in Section 7 impl_decl_ids: [u32]
    pub impl_list_len: u32,
}

/// Section 10: Cold BodyIr directory entry (16 bytes, align 4).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BodySlicePod {
    pub rel_byte_offset: u32,      // offset from Section 10 body_blobs start (8-byte aligned)
    pub byte_len: u32,
    pub node_count: u32,
    pub body_flags: u32,           // transparent / mentions_str / has_loops / etc.
}
```

#### Deterministic Canonicalization & Atomic Publish Protocol

`FlimgWriter::write_package_or_shard(fcu: &Fcu, scope: PersistScope, out_dir: &Path) -> Result<PathBuf, FlimgError>` executes six deterministic steps:

1. **Canonicalize Local Tables (Eliminating Worker Append Order):**
   - Local declarations are already indexed by deterministic `(FileId, ItemIdx)`.
   - Local `SemanticPool` terms reachable from this package/shard are re-indexed in deterministic pre-order traversal of local declarations (emitting contiguous `tags`, `data`, `extra`, `runtime_env_shapes` arrays for Section 4), eliminating lane/chunk interleaving caused by parallel workers.
   - `FnSummarySection` (Section 8) lays out `FnVerificationSummary` entries in ascending `local_decl` order and packs each unit's 7 `summary_extra` slices consecutively in ascending `(local_decl, slice_idx)` order, ensuring `ExtraSlice::start` is bit-identical across `-j 1` and `-j 16`.
   - `ExportSwissTable` (Section 6) and `ImplSwissTable` (Section 7) insert entries in ascending `(module_local_id, name_utf8)` and `(trait_hash, head_hash)` order into a power-of-two capacity table sized at `<= 87.5%` load factor, then copy the first 16 control bytes to `ctrl[cap..cap+16]` for SIMD wraparound probes.
2. **4 KiB Page Padding & Section Directory Assembly:**
   - Reserve page 0 (`0x0000..0x1000`) for `FlimgHeader` and reserve aligned pages for Section 1 (`ChunkChecksumTable`, sized to `ceil(total_bytes / 65536) * 8`).
   - Write Sections 2 through 11 sequentially, zero-padding each section tail to the next 4,096-byte boundary so zero uninitialized bytes ever reach disk.
3. **Compute 64 KiB Chunk Checksums & Header Checksum:**
   - Hash every 64 KiB block of the assembled buffer with `xxh3_64` to populate Section 1 (`ChunkChecksumTable`).
   - Populate `FlimgHeader` fields (`file_byte_len`, `chunk_count`, `sections[0..12]`), compute `header_checksum = xxh3_128(&header[0..offsetof(header_checksum)])`, and update Chunk 0's checksum in Section 1.
4. **Atomic Content-Addressed Publish (Enforcing Safety Iron Law 1):**
   - Derive final path `out_dir/flimg/<hex[0..2]>/<hex>.flimg` from `pkg_merkle_key`.
   - Write the complete byte buffer to `out_dir/flimg/<hex[0..2]>/.tmp.<pid>.<tid>`, flush + close, and execute atomic `rename()` onto the final path.
   - If another process raced and published the exact same content-addressed file first, the atomic `rename()` is a safe no-op over an immutable inode (on POSIX, any process already holding an `mmap` of an earlier identical inode continues reading undisturbed).

---

## 5. End-to-End 20x Performance & Memory Budget Verification

Target hardware reference: 16–32 core Linux x86_64 host (matching [`AGENTS.md`](../../../AGENTS.md) §6 baseline environment, e.g., AMD Ryzen 9 9950X3D 16C/32T), measuring the `complex/flurry` multi-package workload (6 sysroot packages + `json_kit` + `soa_kit` + primary app) and the `json_kit` test suite.

### 5.1 Workload 1 — `complex/flurry` Cold `luna check` (Zero Disk Cache)

**Target:** `22.51 s / 8.06 GiB` → **`<= 1.10 s / <= 500 MiB`** (**>= 20.4x speedup, >= 16.1x RAM reduction**).

| Stage | Legacy Time | Legacy Peak ΔRSS | FCU Time (16c) | FCU Peak RSS Contribution | Mechanism Achieving the Win |
|---|---:|---:|---:|---:|---|
| 1. VFS Scan, Macro Expand, Parse, Resolve, File HIR | ~1.30 s | ~0.65 GiB | **~160 ms** | ~75 MiB | Parallel per-file parse & file-scoped HIR arenas (no whole-world HIR merge); fixed `Token::keyword` & trait-scope merge |
| 2. Header & Signature Elab (`DeclSig`, `NominalLayout`, `ImplIndex`) | ~1.40 s | ~0.85 GiB | **~110 ms** | ~65 MiB | Demand-driven lazy upstream loading (`O(\|used\|)`, not 6,194 eager sysroot sigs); compact `TermId(u32)` (~12 B/term vs ~240 B) |
| 3. Comptime Evaluation & Generic / `open fn` Elab | ~4.20 s | ~2.10 GiB | **~320 ms** | ~140 MiB | Direct `ComptimeVm` on `PerThread` + `BodyIr` (**50,293 `prepare_required_root` / 24,228 mini-`Package` builds → 0!**); `Hole`-canonicalized `OpenInstance` cache (**2% → >90% hit rate**); `SemanticPool` pure-call memoization |
| 4. Function Body Elab (`FnBody`) | ~1.41 s | ~0.88 GiB | **~190 ms** | ~45 MiB (live) | Lock-free work-stealing across 16 cores; flat SoA `BodyIr` (~20 B/node); thread-local bump arena reset after every unit |
| 5. Resource, Cleanup, Flow & Memory-Effect Verification (`FnVerify`) | **14.20 s** | **+3.58 GiB** | **~160 ms** | **~35 MiB** | **19x full-program materialization & `cleanup_scratch_package.clone()` → 1x per-`AnalUnit` streaming `FnVerify`!** Immediate `BodyIr` drop after `FnVerificationSummary` (~96 B/fn) commit |
| 6. Write `.flimg` Package/Module Images (Async/Parallel) | — | — | **~45 ms** | ~15 MiB | Zero-codec flat Pod section dump + atomic `rename()` (~4–6 MiB total written) |
| **Total (`complex/flurry` Cold `luna check`)** | **22.51 s** | **8.06 GiB** | **~0.985 s** (**22.8x**) | **~375 MiB** (**21.5x**) | **Beats `<= 1.10 s / <= 500 MiB` with 115 ms & 125 MiB headroom!** |

#### Peak Cold Memory Breakdown Verification (375 MiB Peak vs 500 MiB Budget)

| Memory Subsystem | Sizing Calculation | Peak Contribution | Lifetime / Release Rule |
|---|---|---:|---|
| `SemanticPool` | ~250K interned `TermId`s × ~16 B avg + 64-shard SwissTable overhead | **~14 MiB** | Resident for FCU lifetime; append-only lock-free chunks |
| `HirStore` | File-scoped arenas across active packages | **~75 MiB** | Dropped per closed upstream package immediately after `.flimg` emission |
| `Fcu` tables | `DenseDeclTable`, `FrozenImplIndex`, `OpenInstanceTable`, `ComptimeMemoTable`, `DepGraph` | **~65 MiB** | Compact Pod arrays & SwissTables |
| `BodyStore` | Retained transparent bodies (~8,000 generics/comptime/inline fns × ~3 KiB avg) + at most 16 live opaque bodies (~1 MiB) | **~30 MiB** | Opaque bodies dropped immediately after `FnVerify`; backpressure via `BodyIrBudget` |
| `FnSummaryTable` | ~10,000 verified units × ~128 B avg (96 B Pod + avg 32 B `summary_extra`) | **~1.3 MiB** | Immutable certificates persisted directly into Section 8 |
| 16 worker `PerThread` bump arenas | `16 × ~4 MiB` working high-water mark | **~64 MiB** | Cursor reset to 0 after every `AnalUnit`; zero recursive drop glue |
| Allocator overhead, thread stacks, VFS & string pools | OS thread stacks + `StringPool` + file buffers | **~125 MiB** | Bounded by worker count and active package file set |
| **Total Peak Cold RSS** | | **~374 MiB** | **<= 500 MiB budget (126 MiB headroom)** |

Notice that Stages 4 and 5 overlap cleanly in time because each worker runs `FnBody(d)` followed immediately by `FnVerify(Decl(d))` on the same core, keeping total live opaque `BodyIr` working memory flat (`O(W)` rather than `O(|Program|)`).

---

### 5.2 Workload 2 — `complex/flurry` Dirty-Leaf `luna check` (1-Line Edit in `main.fl`)

**Target:** **`<= 150 ms`** (warm `.flimg` cache on disk, fresh CLI process).

| Stage | Body-Only Edit (`main.fl`) | Header/Sig Edit (`main.fl`, 10 callers) | Peak RSS |
|---|---:|---:|---:|
| Process startup, CLI parse, FS `stat` & Merkle check | 18 ms | 18 ms | ~12 MiB |
| `mmap` upstream `.flimg`s (`sysroot` + `json_kit` + `soa_kit` + unchanged modules) + `ImportTable` bind | 2 ms | 2 ms | ~18 MiB (resident hot pages) |
| Stage 3–5 localized re-parse, AST/HIR hash & Push-Pull diff | 6 ms | 12 ms | ~22 MiB |
| Re-elaborate + `FnVerify` dirty `AnalUnit`s (1 fn vs 11 fns) | 28 ms | 68 ms | ~45 MiB |
| Atomic `.flimg` shard write (`main.flimg`, ~40 KiB) + exit | 2 ms | 2 ms | ~45 MiB |
| **Total Dirty-Leaf `luna check`** | **~56 ms** | **~102 ms** | **~65–95 MiB** |

Both body-only and signature-propagating edits comfortably beat the **<= 150 ms** SLA — and in Streaming Service daemon mode (where `FcuSession` stays resident in memory across requests), eliminating the 18 ms OS process startup and `mmap` open overhead pushes body-only edits down to **~38 ms**.

---

### 5.3 Workload 3 — `complex/flurry` Release `luna build -O3`

**Target:** Eliminate the **16.4 s** single-module LLVM optimization wall and the **14.2 s** cleanup wall.

| Stage | Legacy Cold `-O3` | FCU Cold `-O3` (16c) | FCU Dirty-Leaf `-O3` (1-line `main.fl`) |
|---|---:|---:|---:|
| Frontend + Elab + `FnVerify` | ~22.5 s | **~0.99 s** | **~0.06 s** (`.flimg` hit) |
| Monomorphization & `BodyIr` → `IirUnit` lowering (+ `bitvec_opt`) | ~4.8 s (monolithic `iir::Package`) | **~0.28 s** (parallel per-`MonoKey`) | **~0.03 s** (only dirty CGU) |
| Direct LLVM-C IR build + parallel CGU pre-link `-O3` → `.flbc` | 16.4 s (1-core textual `.ll` opt) | **~1.15 s** (16 parallel CGUs) | **~0.14 s** (1 dirty CGU; 15 CGUs `.flbc` hit!) |
| Parallel ThinLTO backend + `lld` link (`--thinlto-jobs=16 --thinlto-cache-dir`) | ~0.9 s | **~0.65 s** | **~0.25 s** (ThinLTO cache hits unchanged modules!) |
| **Total Release `luna build -O3`** | **~44.6 s** | **~3.07 s** (**14.5x**) | **~0.48 s** (**92.9x**) |

Because each CGU's `IirUnit` carries certified `BehaviorAttributes` directly from `FnVerificationSummary` and emits ThinLTO bitcode with a full module summary index, `lld`'s ThinLTO importer inlines hot `std.collections.vec.Vec`, `std.string.String`, and `json_kit` primitives across CGU boundaries identically to a monolithic `-O3` module while scaling codegen across all 16 cores.

---

### 5.4 Workload 4 — `json_kit` Warm `luna test`

**Target:** Fix the **56 s** warm `luna test` bottleneck.

| Stage | Legacy Warm `luna test` | FCU Warm `luna test` (Full Suite) | FCU Dirty Single Test |
|---|---:|---:|---:|
| Frontend + Elab + `FnVerify` (sysroot `.flimg` + `json_kit` shards) | ~12–18 s | **~0.12 s** | **~0.06 s** |
| Lowering + Shared Lib CGUs (`std.*`, `json_kit.*`) | ~22 s (re-materialized + re-emitted!) | **~0.05 s** (`.flobj` cache hits!) | **~0.02 s** (`.flobj` hit!) |
| Test Harness Shard CGUs (direct LLVM-C `-O0`, parallel) | ~16 s (single/batched textual `.ll`) | **~0.35 s** (only test shims) | **~0.06 s** (1 test shard) |
| `lld` Link + Parallel Native Test Execution | ~2–4 s | **~0.45 s** | **~0.12 s** |
| **Total Warm `luna test` (`json_kit`)** | **~56.0 s** | **~0.97 s** (**57.7x**) | **~0.26 s** (**215x**) |

---

### 5.5 Telemetry, Instrumentation & Continuous Regression Budgeting

To prevent quiet architectural regressions from creeping back into downstream passes, the FCU driver exposes structured, zero-overhead telemetry (enabled via `--timings=json` or `LUNA_TRACE_STATS=1`) asserting hard structural counters on every benchmark run:

| Telemetry Counter | Expected Healthy Target (`complex/flurry`) | Regression Alarm Threshold |
|---|---|---|
| `fn_verify.units_total` / `fn_verify.scc_count` | ~1× primary + private transitive units; `< 2%` in cyclic SCCs | Any duplicate verification of the same `VerifyKey` within one `Fcu` |
| `body_ir.peak_live_opaque_count` (`luna check`) | `<= worker_count` (e.g., `<= 16`) | `> 2 * worker_count` (indicates leaked body retention) |
| `open_instance.cache_hit_rate` | `>= 90%` | `< 75%` (indicates broken `Hole` canonicalization) |
| `flimg.cold_pages_resident_pct` (dirty-leaf `luna check`) | `< 5%` of `std` Section 10 pages via `mincore` | `> 15%` (indicates accidental eager cold-section traversal) |
| `cgu_cache.hit_rate` (warm `luna test` / dirty-leaf `-O3`) | `>= 90%` of upstream & unchanged CGUs | `< 80%` (indicates unstable `CguCacheKeyInput` or leaked spans) |
| `peak_rss_mib` (cold `luna check`) | `~375 MiB` | `> 500 MiB` |

---

### 5.6 Multi-Core Scaling & Memory-Cap Trade-Off Analysis

Because real development environments range from 4-core laptops and 8 GiB CI containers to 32-core workstations, FCU concurrency scales smoothly across worker counts while clamping memory usage deterministically:

| Host Configuration | Cold `luna check` (`complex/flurry`) | Cold `luna check` Peak RSS | Cold `luna build -O3` | `mem_cap` LLVM Worker Clamp |
|---|---:|---:|---:|---|
| **1 core (`-j 1`)** | ~7.4 s | ~240 MiB | ~19.8 s | 1 LLVM worker (deterministic baseline) |
| **4 cores / 8 GiB CI (`-j 4`)** | ~2.35 s | ~275 MiB | ~7.1 s | 4 LLVM workers (each CGU ~80–120 MiB transient LLVM peak) |
| **8 cores (`-j 8`)** | ~1.38 s | ~315 MiB | ~4.4 s | 8 LLVM workers |
| **16 cores (`-j 16`, reference)** | **~0.985 s** | **~375 MiB** | **~3.07 s** | 16 LLVM workers (`--thinlto-jobs=16`) |
| **32 cores (`-j 32`)** | ~0.82 s | ~465 MiB | ~2.55 s | Clamped at `min(32, host_ram_gib / 0.5)` for LLVM contexts |

**Why Scaling Remains Near-Linear Up to 16 Cores:**
- Frontend parsing, `FnBody` elaboration, `FnVerify`, `IirUnit` lowering, and CGU LLVM emission all operate on independent per-`AnalUnit` or per-`CguId` tasks with zero global mutable `Package` locks.
- The only shared writes are lock-free `SemanticPool` sharded insertions (64 shards), single-flight `UnitSlot` atomic state transitions, and atomic `rename()` disk publishes — keeping lock contention below 2% even at 16–32 hardware threads.
- On memory-constrained 4–8 GiB containers, `BodyIrBudget` backpressure (see [`03-body-ir-and-comptime.md`](03-body-ir-and-comptime.md)) and LLVM's `mem_cap` worker clamp prevent OOM kills without altering compilation outputs or cache keys.

---

## 6. Phased Cutover Plan & Soundness Verification Gates

To execute the deletion of `nir::Package` cleanly without deadlocking multi-crate development or introducing permanent compatibility shims, delivery proceeds in four strict vertical slices. Each slice deletes its replaced legacy subsystem immediately upon passing its verification gates.

### 6.1 Phase Ordering (Strict Vertical Slices)

#### Phase D1 — `FnVerificationSummary` & Per-`AnalUnit` `FnVerify`

- **Deliverables:**
  - Land `FnVerificationSummary` (96-byte Pod including `stack_bytes`), `VerifyFlags`, `VerifyKey`, `UnitVerify<'pt>`, `FcuContractOracle`, `PlaceRoot`, and the local Tarjan SCC fixed-point in `compiler/program_verification` and `compiler/verification_core`.
  - Switch `luna::frontend::check` directly to `pt.ensure_fn_verify` + immediate `BodyIr` drop for opaque runtime bodies.
  - Replace `luna::resources::ProtocolContext` with `Fcu::lang_items` and route `luna::protocols::copy_delivery` through `Fcu::impl_index`.
- **Deleted in D1:** `cleanup_scratch_package`, `checked_unconditional`, `check_borrowed_or_higher_order_function`, `check_nir_function_directly`, `PackageSession`, `SessionCaches` worker delta plumbing, `PackageLookupIndexes`, `RuntimeInstanceIndex`, and `optimization::elide_proven_checks`.
- **Immediate Payoff:** Reclaims **14.2 s / 3.58 GiB** on `complex/flurry` `luna check` immediately.

#### Phase D2 — `IirUnit`, Direct LLVM-C Builder & Parallel CGU Cache (`.flobj` / `.flbc`)

- **Deliverables:**
  - Land `MonoKey`, `PhysicalCodegenKey`, `IirUnit`, `IirModuleView`, per-instance `materialization::lower_mono_unit`, `verify_iir_unit` (enforcing all 7 contracts of `iir-and-codegen.md`), and `iir::cleanup::lower_cleanup_plan`.
  - Extend `compiler/luna/src/host/llvm_capi.rs` with direct LLVM-C builder and attribute-attachment symbols; land deterministic module-scoped CGU partitioning, ThinLTO `.flbc` emission for `-O2`/`-O3`, `.flobj` emission for `-O0`/`-O1`/`luna test` (preserving `FastISel=0`), and `CguCacheKeyInput` atomic disk caching.
  - Switch `luna/src/testing.rs` to shared library CGUs + on-the-fly `!E void` `IirUnit` test-harness shims + parallel `--test-slot` execution.
  - Wire `bitvec_opt_bridge.rs` directly to `&IirUnit` + `Fcu::bitvec_synth_cache`.
- **Deleted in D2:** `struct iir::Package`, `IirSurfaceNames`, `IirLayoutWorld`, textual `.ll` round-trip in `host/llvm.rs`, `split_batched_cgu_modules`, `resolve_generated_definition_attributes`, `synthesize_error_test_adapter(&mut Package)`, `synthesize_batch_test_root(&mut Package)`, `behavior::certify_iir_package`, and `cleanup::prepare_source_impl`'s 64-round loop.
- **Immediate Payoff:** Eliminates the **16.4 s** single-core LLVM optimization wall and cuts warm `luna test` on `json_kit` from **56 s** to **<= 1.8 s**.

#### Phase D3 — Zero-Copy `.flimg` Persistence

- **Deliverables:**
  - Land `FlimgWriter` and `MappedFlimg` (4 KiB page alignment, `FlimgHeader`, `ChunkChecksumTable` 64 KiB demand verification, `ImportTableSection` zero-renumbering binding, static SIMD `ExportSwissTableSection` & `ImplSwissTableSection`, `FnSummarySection`, `DepGraphCsrSection`, demand-paged `BodyIrSection` & `ColdMetaSection`).
  - Wire `incremental_funnel.rs` Stage 1–5 hashes straight into `Fcu::dep_graph` and per-module `.flimg` shards for the primary package.
  - Implement `Fcu::display_nir()` and `DisplayWithFcu` S-expression formatters for all new IR and certificate types.
- **Deleted in D3:** ~3,000+ lines of hand-written `FLPK`/`FLUB` v1–v4 codecs in `luna/src/package_cache.rs`, `CachedParsedPackage`, `ElaboratedBase` codec, and `compiler/nir/src/codec.rs`.
- **Immediate Payoff:** Unlocks **<= 150 ms** dirty-leaf `luna check` and sub-millisecond upstream sysroot loading.

#### Phase D4 — Hard Deletion of `nir::program::Package`

- **Deliverables:**
  - Delete `struct nir::program::Package`, `DeclarationSnapshot`, `BorrowedCatalog`, `PreparedCatalog`, `ClosedDeclarations`, `InstantiationSession`, `nir::phases::*`, `nir::copy_budget::clone_reachable_declaration_source`, `middle::Db` whole-world `ElaboratedPackage`, and `HirPackageBox`.
  - Verify zero residual references or compatibility adapters anywhere in `compiler/`.
- **Completion Invariant:** `rg "nir::(program::)?Package" compiler/` returns **0 matches**.

---

### 6.2 Mandatory Verification & Soundness Gates

Every phase MUST pass these five non-negotiable acceptance gates (never traded away for short-term pass rates per [`AGENTS.md`](../../../AGENTS.md) §1):

#### Gate 1 — Cold vs Warm Bit-Exact Parity

- Compiling `complex/flurry`, `json_kit`, `soa_kit`, and the 6-package sysroot **cold** (empty cache directory) versus **warm** (loaded from `.flimg` + `.flobj`/`.flbc` caches) MUST produce:
  - Identical diagnostics (exact message text, codes, spans, and ordering);
  - Bit-identical `FnVerificationSummary::summary_hash` values for every verified `VerifyKey`;
  - Bit-identical `IirUnit::content_hash` values for every lowered `MonoKey`;
  - Identical native test execution outputs and exit codes.

#### Gate 2 — Thread-Count Determinism (`-j 1` vs `-j 16`)

- Executing `luna check`, `luna build`, and `luna test` with `-j 1`, `-j 4`, and `-j 16` MUST produce:
  - Identical diagnostics in identical canonical source order;
  - Identical `FnVerificationSummary::summary_hash` values (verifying that `ExtraSlice::start` arena append order never leaks into `summary_hash` and that Tarjan SCC tie-breaking by lowest `DeclId` is scheduling-independent);
  - Identical `IirUnit::content_hash`, `CguCacheKey`, and `.flimg` section payload hashes (verifying deterministic `.flimg` sorting and symbol canonicalization).

#### Gate 3 — Verification Soundness Matrix

The test suite MUST verify both valid positive cases and explicit rejection cases across every downstream soundness boundary:

| Soundness Area | Mandatory Positive Coverage | Mandatory Rejection / Negative Coverage |
|---|---|---|
| **Local Tarjan SCC Fixed-Point** | 2-cycle and 3-cycle mutually recursive private functions converge cleanly and publish accurate `footprint` / `reachability`. | Mutually recursive private functions violating `outcomes` or `&r T` (`E7301`–`E7308`) are deterministically rejected; **zero** cyclic SCC members ever receive `VerifyFlags::TERMINATES` / LLVM `willreturn` or `stack_bound_kind != 0`. |
| **Public Boundary Isolation** | Editing a `pub fn`'s body without changing its signature produces zero caller `FnVerify` invalidations. | A `pub fn` whose body violates its declared `outcomes` / `pure` / `&r T` contract fails at its own `FnVerify` unit and never weakens caller checks. |
| **Affine `Once` / `Copy` / `Drop` Cleanup** | Correct drop ordering and carrier delivery across normal scope exits, early returns, `!E` error propagation, `#` algebraic effect handlers (`#{}`), and `DefaultAllocator` vs custom runtime-dependent allocator containers (`Vec`, `String`, `JsonDoc`). | Use-after-move of `Once` value, missing drop carrier, dangling runtime environment (`verify_iir_unit` contract (e)), and mismatched cleanup carrier types are rejected deterministically. |
| **Error vs Algebraic Effect ABI Separation** | Functions combining `!E T` error rows and `#[Eff]` algebraic effects (`DirectPassing` and `DelimitedContinuation`) execute cleanly natively and under `ComptimeVm`. | Any lowering attempt that routes error transport through continuation capture or effect requests through error tags fails `verify_iir_unit` contract (f). |
| **`BitVec` & Flow Elision Soundness** | Proven checks elide to side-effect-preserving `IirOp::Discard`; `bitvec_opt` synthesis preserves `BehaviorBoundary` and falls back to `BaselineProgram` on `Unknown(Budget)`. | Unproven overflow / division-by-zero / bit-index checks remain unelided and clear `VerifyFlags::NO_TRAP_OR_UNWIND`; side effects inside elided check operands are never dropped. |

#### Gate 4 — `.flimg` Safety & Corruption Resilience

- **Structured Corruption Unit & Fuzz Tests:** Deliberately feeding (a) truncated `< 4096 B` files, (b) corrupted `header_checksum`, (c) misaligned section offsets (`byte_offset % 4096 != 0`), (d) overlapping or overflowing `SectionEntry` bounds, (e) out-of-range `RawTag(u8)` / reserved `VerifyFlags` bits, (f) out-of-bounds `ExtraSlice` descriptors, and (g) single-bit flips inside a cold 64 KiB `BodyIrSection` chunk MUST return deterministic `Err(FlimgError::...)` and fall back cleanly to a cold rebuild with **zero panics and zero undefined behavior** (verified under Miri / ASan where applicable).
- **OS Demand-Paging Verification Test:** Running `luna check` on a leaf file (`main.fl`) against a warm sysroot `.flimg` MUST verify via `mincore(2)` (and RSS measurement) that cold `BodyIrSection` pages belonging to unreferenced opaque `std` functions remain **unresident in physical RAM**.

#### Gate 5 — Performance, Memory & ThinLTO Throughput Gate

Automated benchmark runs on the reference Linux x86_64 host MUST confirm all five quantitative targets simultaneously:

1. `complex/flurry` cold `luna check`: **`<= 1.10 s`** wall-clock AND **`<= 500 MiB`** peak RSS;
2. `complex/flurry` dirty-leaf `luna check` (1-line body edit in `main.fl`): **`<= 150 ms`** wall-clock;
3. `complex/flurry` release `luna build -O3`: **`<= 3.5 s`** cold AND **`<= 0.6 s`** dirty-leaf;
4. `json_kit` warm `luna test`: **`<= 1.8 s`** full suite AND **`<= 0.4 s`** single dirty test;
5. **Zero Runtime Throughput Regression:** `json_kit` and `soa_kit` `-O3` runtime benchmarks match or exceed legacy monolithic-module `-O3` throughput, proving ThinLTO cross-module inlining and certified LLVM attributes (`memory(...)`, `willreturn`, `nounwind`, `noalias`, `captures(none)`) remain 100% intact.
