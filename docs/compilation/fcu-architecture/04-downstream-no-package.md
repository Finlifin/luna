# 04 — Downstream Pipeline, Complete `nir::Package` Elimination, Streaming Codegen & `.flimg` Persistence

> [!IMPORTANT]
> **Architecture Goal:** Completely delete `nir::program::Package` (zero residual wrappers or compatibility shims), cut `luna check` on `complex/flurry` from **22.51 s / 8.06 GiB** to **<= 1.10 s / <= 500 MiB (cold)** and **<= 150 ms (dirty-leaf)**, cut warm `luna test` on `json_kit` from **56 s** to **<= 1.8 s**, and eliminate the **16.4 s** single-module LLVM optimization bottleneck in `luna build`.
>
> **Companion Specifications:**
> - [`01-semantic-pool.md`](01-semantic-pool.md) — `SemanticPool`, `TermId(u32)`, `SymId(u32)`, `ExtraSlice`, `RuntimeEnvId(u32)`, `DeclId(u32)`, `TypeRef { core, env }`, `1+31` position-independent handles, PTC/Layout/TypeId on `TermId`.
> - [`02-fcu-and-concurrency.md`](02-fcu-and-concurrency.md) — `Fcu`, `PerThread<'fcu>`, `UnitElab<'pt>`, `AnalUnit`, single-flight parallel query engine with cross-thread cycle detection, `DenseDeclTable`, `FrozenImplIndex`, `DepGraph`.
> - [`03-body-ir-and-comptime.md`](03-body-ir-and-comptime.md) — flat SoA `BodyIr` (~16–24 B/node), `BodyIrRef<'a>`, direct `ComptimeVm` on `PerThread<'fcu>` + `BodyIr`, elimination of `prepare_required_root`.
>
> **Authoritative Semantic Contracts:** [`AGENTS.md`](../../../AGENTS.md) §5, [`docs/compilation/iir-and-codegen.md`](../iir-and-codegen.md), [`docs/compilation/dod-and-parallelism.md`](../dod-and-parallelism.md), [`docs/compilation/incremental-architecture.md`](../incremental-architecture.md).

---

## 0. Executive Root-Cause Autopsy: Why `nir::Package` Breaks Performance & Memory

Auditing the downstream pipeline across `compiler/luna`, `compiler/program_verification`, `compiler/materialization`, `compiler/iir`, and `compiler/middle` exposes **three structural bottlenecks** all rooted in `nir::program::Package` (`compiler/nir/src/program.rs:2642-2727`):

1. **The 14.2 s / +3.58 GiB `luna check` Catastrophe (`frontend.rs:328-477` + `cleanup.rs:2411-2750`):**
   - `check_nir_package_arc` collects all non-generic primary runtime functions (e.g. 19+ roots in `complex/flurry`) and spawns a worker pool where every worker gets a private `cleanup_scratch_package: Option<nir::program::Package>`, a private `checked_unconditional: BTreeSet<DeclarationId>`, and a cloned `InstantiationSession`.
   - For **every** primary function, `check_classified_primary_function` calls `cleanup::prepare_checked_source_with_scratch` (or `check_borrowed_or_higher_order_function`, which runs up to 64 rounds).
   - Inside `prepare_source_impl` (`cleanup.rs:2507-2593`), each worker materializes the **entire transitive call graph** into a monolithic `iir::Package`, clones every `Function` AST into `local_runtime_instances`, and whenever a generated enum appears (`cleanup.rs:2572`, `frontend.rs:662`), executes `base_package.clone()` — deep-cloning the **entire world including the 6-package sysroot** per worker!
   - Because `checked_unconditional` and `SessionCaches` are worker-private, 19 workers redundantly materialize, clone, text-region-analyze, and cleanup-verify the exact same shared `std`/`json_kit` helpers **19 times over**.
2. **The 16.4 s Single-Module LLVM Opt & 56 s Warm `luna test` Catastrophe (`host/llvm.rs`, `host/tools.rs:1473-1549`, `testing.rs:1250-1399`):**
   - `host/llvm.rs` formats the entire reachable program (`builtin` + `std` + `json_kit` + `main`) into **one multi-megabyte textual LLVM IR `String`**, parses it back via `LLVMParseIRInContext` into **one `LLVMModuleRef`**, and runs `LLVMRunPasses` single-threaded on 1 core while 31 cores sit idle (`tools.rs:1535`).
   - `split_batched_cgu_modules` only exists as a textual post-split hack for batched tests and performs **zero cross-run `.o` / `.bc` caching**. Every warm `luna test` run re-materializes, re-verifies, re-emits textual `.ll`, and re-optimizes the entire `std` + `json_kit` library from scratch.
3. **Whole-World Serialization & Eager Upstream Deserialization (`package_cache.rs` + `nir::codec`):**
   - Upstream packages are serialized via hand-written `BinaryWriter`/`BinaryReader` (`FLPK` / `FLUB` v1–v4), requiring eager decoding of thousands of unused upstream `Function`, `Term`, and `Expr` heap trees on every cold process start.

### Pipeline Transformation Overview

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
| 37 | `safety_contracts: SafetyContracts` | `Fcu::decl_table[DeclId].safety_level` + `FnVerificationSummary` | Per-decl `SafetyLevel` enum (`Safe | Verified | Unsafe`) + `IS_SPEC` bit |
| 38 | `runtime_domains: BTreeMap<RuntimeId, Term>` | `SemanticPool::runtime_env_domains[RuntimeEnvId]` | Interned in `SemanticPool` |
| 39 | `global_runtime_deliveries: BTreeMap<RuntimeId, Expr>` | `Fcu::const_deliveries: ConcurrentMap<RuntimeEnvId, ConstDelivery>` | Per-const delivery (`ConstVal` / `StaticAddr` / `DefaultAllocator`) |
| 40 | `reflection_spans: ReflectionSpans` | `.flimg` `ColdMetaSection` / `Fcu::cold_meta.reflection_spans` | Demand-paged only when `meta.*` reflection inspects spans |
| 41 | `named_implementations: BTreeMap<DeclarationId, String>` | `Fcu::export_index` (`ExportSlot(Mod, Name)`) + `DeclFlags::NAMED_IMPL` | First-class export slot per `incremental-architecture.md` §三.3 |
| 42 | `impl_slot_keys: BTreeMap<DeclarationId, ImplSlotKey>` | `Fcu::impl_index: FrozenImplIndex` | Directly encoded in SwissTable key |
| 43 | `contract_boundaries: BTreeMap<DeclarationId, ContractBoundary>` | `Fcu::decl_table[DeclId].boundary: ContractBoundary` | 2 bits in `DeclFlags` (`Private | Public | CaseDef | TraitMethod`) |

---

### 1.2 Exhaustive Crate-by-Crate & Entry-Point Replacement Map

Every downstream crate and entry point currently taking `&nir::Package` (or `Arc<Package>`, `Cow<Package>`, `&mut Package`) is mapped below.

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

#### C. `compiler/materialization`, `compiler/iir`, `compiler/middle`, `compiler/interface`, `compiler/bitvec_opt`

| Crate / File | Current `Package`-Consuming Entry Points | Replacement Signature & Architecture |
|---|---|---|
| `materialization/src/{lib,staged,expansion,source_queries,captured_templates,query_budget,publication,dispatch_function}.rs` | `instantiate(&Package, &roots) -> iir::Package`, `instantiate_in_source(DeclarationSource, ...)`, `extend_with_types_in_session(InstantiationSession, ...)`, `PackageSurfaceNames(&Package)`, `resolve_method_for_invocation`, `DefinitionPublisher` | Replaced by **per-instance demand lowerer** `materialization::lower_mono_unit(pt: &mut PerThread<'_>, key: MonoKey) -> Result<IirUnit, DiagId>` (§3.1). `DeclarationSnapshot`, `BorrowedCatalog`, `PreparedCatalog`, `ClosedDeclarations`, and `InstantiationSession` are **100% deleted** — `Fcu` *is* the single concurrent source of truth! |
| `iir/src/{lib,effects,effect_values,storage,template_storage,type_links,staging,runtime_erasure}.rs` | `struct iir::Package` (20 monolithic `Vec`/`BTreeMap` fields), `IirSurfaceNames(&iir::Package)`, `IirLayoutWorld(&iir::Package)`, `Package::validate` | Replaced by **`IirUnit`** (per-`MonoKey` flat SoA unit, §3.1) + **`IirModuleView`** (lightweight handle slice referencing `Fcu` for nominals/vtables/statics). `verify_iir_unit(fcu: &Fcu, unit: &IirUnit)` validates each unit independently in parallel. `iir::Package` is **deleted**. |
| `middle/src/{lib,hir_package,hir_query,package_interface,queries}.rs` & `interface/src/lib.rs` | `Db<'sess>`, `ElaboratedPackage`, `HirPackageBox` (whole-world merged HIR), `CompilerInstance::hir_arena` | `middle::Db` and `ElaboratedPackage` are superseded by `Fcu` + `HirStore` (package/file-scoped HIR arenas owned per-file in `Fcu`, zero whole-world HIR merging!). `CompilerInstance` becomes a thin facade holding `Session` + `Arc<Fcu>` + `Vfs`. |
| `bitvec_opt/src/*.rs` & `luna/src/host/llvm/bitvec_opt_bridge.rs` | `bitvec_opt` is already `Package`-free; `bitvec_opt_bridge.rs` reads `&iir::Package` & `&nir::program::Expr` | `bitvec_opt_bridge.rs` lowers structured `IirOp::BitVec*` regions directly from `&IirUnit` into `bitvec_opt::Region`, preserving `BehaviorBoundary`, with synthesis results cached in `Fcu::bitvec_synth_cache` (content-addressed by canonical `Region` hash + `TargetProfile`). |
| Supporting upstream crates (`nir`, `type_resolution`, `ptc`, `intrinsic`, `comptime_interpretor`, `elaboration`) | `nir::{layout,type_id,phases,normal_forms,copy_budget,reachable,completed_values}`, `type_resolution::{dispatch,implementation,capabilities,associated}`, `ptc::declaration_theory`, `intrinsic::LangItems::bind_source_traits(&Package, ...)`, `comptime_interpretor::Interpreter::new(&Package)` | Aligned with `01`/`02`/`03`: `LayoutWorld` & `TypeIdWorld` implemented directly for `&Fcu`; `type_resolution` & `ptc` query `&Fcu` / `SemanticPool` directly; `LangItems` binds `DeclId`s from `Fcu::export_index`; `comptime_interpretor` runs directly on `PerThread<'fcu>` + `BodyIr`; `nir::program::Package`, `nir::phases::*`, `nir::copy_budget::clone_reachable_declaration_source`, and `nir::codec` are **100% deleted**. |

> [!NOTE]
> **S-Expression `Display` Compliance (`AGENTS.md` §5):** Every new IR and certificate type (`FnVerificationSummary`, `CleanupPlan`, `IirUnit`, `CguPlan`, `FlimgHeader`) implements a deterministic Lisp-style S-expression formatter via `struct DisplayWithFcu<'a, T>(&'a Fcu, &'a T)` (and standalone `Display` where context-free), with properly escaped strings/symbols and canonical ordering, preserving full `--emit nir` / `--emit iir` / debug-dump inspectability after `nir::Package` is deleted.

---

## 2. Per-`AnalUnit` Streaming Resource, Cleanup & Memory-Effect Verification (`FnVerify`)

### 2.1 Why Whole-Program Verification Collapses to Per-`AnalUnit` Streaming

Flurry's language design already guarantees modular verification boundaries (`docs/compilation/incremental-architecture.md` §三.1, `docs/resource-management/memory-effects.md`, `docs/resource-management/reachability.md`):

- **Public interfaces are self-contained:** `pub fn`, `open fn`, `trait` methods, and `case def` **never** infer `outcomes`, `&r T` reachability, error rows, or algebraic effect rows from their bodies across module/package boundaries. Callers verify strictly against the callee's declared signature (`AnalUnit::DeclSig`).
- **Private helpers are module-local:** Same-module private helpers and closures may infer footprints and reachability, so callers depend on the callee's **`FnVerificationSummary`** (`AnalUnit::FnVerify`).
- **Generic & `open fn` specializations:** Generic templates are checked structurally at definition time (for well-typedness, syntactic safety, and signature contracts), and their concrete monomorphized instances (`OpenInstanceId`) or non-generic primary functions run full `FnVerify` once per canonical `VerifyKey` — shared across the entire `Fcu` via single-flight deduplication!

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

### 2.2 `FnVerificationSummary`: Compact Immutable Per-Function Certificate

Stored densely in `Fcu::fn_summaries` (and verbatim in `.flimg`'s `FnSummarySection`), each verified function publishes a tiny, immutable, `#[repr(C)]`-compatible certificate (~64–128 bytes average):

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

**Why this eliminates all legacy overhead:**
- **Zero `Expr` pointers:** `cleanup_sites` and `flow_elisions` index directly into flat `BodyIr` instruction indices (`u32`), surviving serialization and requiring zero tree cloning.
- **Zero `BehaviorAttributes` post-pass:** `flags` (`TERMINATES`, `NO_TRAP_OR_UNWIND`, `NO_FREE`, `NO_SYNC`), `memory_effect`, `param_contracts` (including `separated(i, j)`), and `callsite_behaviors` already contain the exact certified LLVM attributes previously computed by a second whole-program pass in `program_verification::behavior::certify_iir_package`.
- **Zero `Package::clone()` for generated enums:** Anonymous enums/return packets created during elaboration or cleanup lowering are interned directly into `Fcu::synthetic_decls` (`DeclId`) with lock-free concurrent insertion — never by cloning a `nir::Package`.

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

#### Local Tarjan SCC Fixed-Point (Strictly for Mutually Recursive Private Functions)

The 16-round fallback below describes the Rust Stage-0 verifier. The [Neo verifier](../../../compiler-neo/docs/design/06-performance-repair-plan.md) tracks the snapshot reads of each member and bounds the size of its monotone draft. It rejects summary overflow before the group can publish.

For the ~98% of functions that are either acyclic or have public boundaries, `FnVerify` runs **once in a single pass** with zero iteration. For mutually recursive private functions (e.g. a recursive descent parser pair `parse_value` <-> `parse_array` in the same module):

1. **SCC Discovery:** Starting from the cycle-forming edge, run Tarjan's SCC over the module-local private call graph (reading only lightweight `BodyIr::direct_callees` slices — O(|SCC|), typically 2–6 functions).
2. **SCC Claim:** The discovering thread claims all unclaimed units in the SCC under a single `SccGuard` (if another thread already owns a member, the thread with the deterministically lowest `DeclId` wins coordination; the other parks/steals).
3. **Monotone Kleene Iteration (in `PerThread`'s bump arena):**
   - Initialize every member `u ∈ SCC` to lattice bottom `⊥`:
     - `memory_effect = MemoryEffect::None`, `footprint = ∅`, `reachability = ∅`, `text_regions = ∅`, `has_text_provenance = false`,
     - **Soundness invariant (`behavior.rs:5`):** `terminates = false` for every member of a cyclic SCC (recursive SCCs never receive LLVM `willreturn`), `purity_tier` capped at `P4` unless a verified structural termination measure is proven.
   - Repeat until fixed point (bounded by `MAX_SCC_ROUNDS = 16`, falling back to conservative top `Unknown` with `CONSERVATIVE_FALLBACK` on exhaustion):
     - For each `u ∈ SCC` in canonical `DeclId` order, run `verify_body_once(pt, u, &scc_table)`.
     - Monotonically join `new_summary` with `scc_table[u]`.
     - If no member changed, break!
4. **Atomic Publication & Cleanup Validation:**
   - Run final pass for each `u ∈ SCC` with stabilized summaries to emit exact diagnostics (if any) and finalize `cleanup_sites` & `flow_elisions`.
   - Publish all `FnVerificationSummary` entries for the SCC atomically into `Fcu::fn_summaries` and wake all parked waiters.

#### Unified Single-Pass Sub-Verifiers Inside `UnitVerify<'pt>`

Each `run_fn_verify_unit` executes inside `pt.scratch` (a thread-local bump arena reset to 0 on exit):

| Step | Sub-Verifier | Inputs | Outputs Written to `FnVerificationSummary` |
|---|---|---|---|
| 1 | **Scalar Flow & Machine Arithmetic** (`program_verification::flow`) | `BodyIrRef`, `DeclSig` pre/postconditions | Diagnostics for unproven overflow/div-zero/bit-index; `flow_elisions` bitset for proven `CheckPredicate`s |
| 2 | **Two-Graph Memory Effects & Reachability** (`memory_effects`) | `BodyIrRef`, `FcuContractOracle` | Checks `E7301`–`E7309` (`outcomes`, use-after-kill, layout-invalidation, `&r T`, local escape, `separated`); emits `footprint`, `reachability`, `separated` pairs |
| 3 | **Text Region Provenance** (`memory::text_regions`) | Gated on `BodyFlags::MENTIONS_STR \| callee.HAS_TEXT_PROVENANCE` | O(1) skipped for non-`str` functions! When active, verifies text slices never outlive owning buffer and emits `text_regions` |
| 4 | **Ownership, Affine `Once`, `Copy` & `Drop` Cleanup** (`moves`, `copy`, `drop`) | `BodyIrRef`, `pt.ensure_copy_delivery(ty)`, `pt.ensure_fn_verify(DropGlue(ty))` | Verifies affine `Once` move/use rules; records `param_contracts` & `cleanup_sites` (indexed by `BodyIr` node id). Generic `Drop` impls trigger `pt.ensure_open_instance(drop_key)` on demand — **zero 64-round rebuild loop!** |
| 5 | **Purity Tier & LLVM Behavior Certification** (`purity`, `behavior`) | `BodyIrRef`, results of steps 1–4, callee summaries | Verifies `pure` (`P4`/`P5`) promises & default termination; populates `flags` (`TERMINATES`, `NO_TRAP_OR_UNWIND`, `NO_FREE`, `NO_SYNC`), `memory_effect`, `PointerParamAttrs`, `callsite_behaviors` |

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

**Memory impact on `complex/flurry`:**
- Legacy: 19 workers × full `nir::Package` clone + `iir::Package` + `local_runtime_instances` = **+3.58 GiB spike** (8.06 GiB peak).
- FCU Streaming: At most `N_threads` (e.g. 16) opaque `BodyIr`s live simultaneously (`16 × ~64 KiB = ~1 MiB`!) + ~250 KiB for all `FnVerificationSummary` certificates across the entire program. **Peak verification RSS overhead drops by >1,000x!**

---

## 3. Direct `BodyIr` → `Iir` → LLVM Streaming Codegen & Incremental CGUs

### 3.1 Per-Instance `IirUnit` Lowering (Replacing Monolithic `iir::Package`)

Code generation no longer constructs a monolithic `iir::Package`. Instead, `materialization` and `iir` lower individual reachable concrete specializations on demand into self-contained, flat SoA **`IirUnit`**s.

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

#### Runtime environment delivery

An environment atom identifies the source of a dependency. Its declared
`lift` domain determines how to pass it. For `lift *A` a local `A` supplies
its address and a local `*A` supplies the pointer it holds. For `lift K`
where `K` is a record, the caller loads and passes the record by value.
Only pointer carriers receive LLVM pointer attributes.

Specialization reserves the holes carried by generic inputs, including
`Self` and ordinary comptime type arguments, in hole order before the
function's own physical quote parameters in declaration order. A direct
quote that names a carried dependency reuses its canonical slot. Two
independent inputs may both use hole zero locally, so their runtime atoms
determine whether they share a slot. A default allocator consumes no slot.
A container can therefore carry an element's
dependencies alongside its own allocator without enlarging each element.
Associated constructors take their local bindings from the type receiver.
Subsequent operations recover them from the instantiated type environment.

Normal cleanup and unwind cleanup use the same carrier types as the
specialized destructor. A cleanup frame stores addresses of live locals.
The thunk loads by-value carriers from those addresses when invoking the
destructor. The caller's CGU hash includes the environment shape of each
callee and drop root so a carrier change invalidates old calls.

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

#### Per-Unit Lowering & `iir-and-codegen.md` Invariant Verification

`materialization::lower_mono_unit(pt: &mut PerThread<'_>, key: MonoKey) -> Result<IirUnit, DiagId>`:

1. **Fetch Inputs from `Fcu` (zero `nir::Package`):**
   - Obtain `BodyIrRef` via `pt.ensure_fn_body(key.decl)` (or `pt.ensure_open_instance` for `open fn` / `inline when` / `quote` specializations; for upstream packages, demand-pages *only* that function's slice from `.flimg`!).
   - Obtain `FnVerificationSummary` via `pt.ensure_fn_verify(verify_key)`.
2. **Single-Pass Monomorphizing & Cleanup-Materializing Lowering:**
   - Substitute type parameters & de Bruijn `Hole(u16)`s into concrete `TypeRef`s using `SemanticPool`.
   - Erase `Sort::Comptime` parameters and pure comptime expressions (folded to `TermId` constants).
   - Resolve `TraitMethod` calls to concrete `MonoKey`s via `Fcu::impl_index` (or `DynVtableKey` for trait objects).
   - **Apply `summary.flow_elisions` zero-copy:** any `CheckPredicate` / integer-overflow check whose bit is set in `flow_elisions` lowers straight to condition-preserving `IirOp::Discard` (preserving evaluation order and side effects per `solvers-resources-and-lowering.md` §4.1).
   - **Materialize `summary.cleanup_sites` inline:** lower each verified cleanup point (`Invoke(drop_mono_key)`, `Release`, `DropTraitObject`, `SwitchVariant`, `IfConstructed`) directly into structured `IirOp::CleanupScope` / `IirOp::DropCall` ops.
   - **Preserve Error vs Algebraic Effect ABI Separation (`iir-and-codegen.md`):**
     - Error results (`!E T`, `error e`, `expr! { ... }`) lower to `IirOp::ErrorWrap` / `IirOp::ErrorElim` (tagged value transport — never continuation capture).
     - Algebraic effects (`#[Eff]`, `op()#`, `expr# { ... }`) lower to `IirOp::EffectRequest` / `IirOp::EffectHandle` with explicit control ABI tag (`DirectPassing` vs `DelimitedContinuation`).
   - **Optimize `BitVec` Regions (`bitvec_opt`):** Structured `IirOp::BitVecRegion` nodes invoke `bitvec_opt::synthesize_with_budget` (cached by `(canonical_region_hash, TargetProfile)` in `Fcu::bitvec_synth_cache`), preserving `BehaviorBoundary` and falling back to verified `BaselineProgram` on `Unknown(Budget)`.
3. **Run `verify_iir_unit(fcu, &unit)` (enforcing all 7 contracts of `docs/compilation/iir-and-codegen.md`):**
   - (a) Every `TypeRef` in `params`, `return_ty`, `locals`, and `tys` is well-formed under its binding env;
   - (b) **Zero** pending required comptime type computations remain;
   - (c) **Zero** unresolved `MetaId` unification variables or failed capability evidence;
   - (d) Every local branch/loop label target, value role, and operation signature is valid;
   - (e) Every `RuntimeEnvId` dependency matches an in-scope `env_param`, local binding, or `Fcu::const_deliveries` entry (rejecting dangling runtime environments);
   - (f) Error transport ops and algebraic effect ops never cross-contaminate ABIs;
   - (g) Diagnostic-relevant ops retain valid source spans.

### 3.2 Parallel Codegen Units (CGUs), Direct LLVM-C Emission & Content-Addressed `.o`/`.bc` Caching

#### Replacing Textual `.ll` Single-Module Bottleneck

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

Every reachable `PhysicalCodegenKey` is assigned deterministically to a **Codegen Unit (`CguId`)** based on its owning `(PkgId, ModuleId)` (and for generic specializations, the instantiating module or canonical home module of the generic declaration — preferring the **defining module** for monomorphic/common `std` instantiations like `Vec<u8>`/`String` so upstream `.o`s stay 100% cache-stable across user edits!):

| Build Mode | CGU Granularity | Optimization & LTO Strategy | Cache Artifact |
|---|---|---|---|
| **`luna test` (Default / Fast Dev)** | **Shared Lib CGUs** (1 per upstream module, e.g. `std.*`, `json_kit.*`) + **Test Harness Shard CGUs** (1 per test file or 16-test bucket) | `-O0` (or `-O1` if requested) direct LLVM-C -> `.o` (`FastISel=0` preserved for non-termination soundness per `tools.rs:1411`). **No ThinLTO** needed. | `.flobj` (ELF/Mach-O/COFF `.o`) |
| **`luna build` (Debug `-O0`/`-O1`)** | 1 CGU per `(PkgId, ModuleId)` (large modules split deterministically at ~250 fns / 8K IIR ops into `mod#0`, `mod#1`) | Parallel per-CGU `LLVMRunPasses` + `LLVMTargetMachineEmitToMemoryBuffer` across `min(cores, mem_cap)` workers. | `.flobj` (`.o`) |
| **`luna build -O2 / -O3` (Release)** | Same deterministic module-scoped CGUs (8–32 CGUs total) | **Parallel ThinLTO:** Each CGU emits **ThinLTO bitcode (`.flbc`)** with module summary index in parallel (`default<O3>` pre-link module simplification per CGU), cached by content hash; then `lld --thinlto-jobs=N --thinlto-cache-dir=...` executes cross-module inlining (preserving 100% of Flurry's hot-loop `Vec`/`String`/`json_kit` inlining!) and parallel machine-code generation across all cores! | `.flbc` (ThinLTO bitcode) + `lld` ThinLTO cache |

> [!TIP]
> **Why ThinLTO Solves Both Compile Speed AND Runtime SOTA Benchmarks:**
> Splitting into independent `.o` files without ThinLTO would prevent LLVM from inlining cross-module `std` / `json_kit` hot helpers at `-O3`, hurting benchmark throughput. With **per-CGU ThinLTO bitcode (`.flbc`) + `lld --thinlto-cache-dir`**, every unchanged upstream CGU skips IR emission and pre-link optimization completely, cross-module inlining across `std`/`json_kit`/`main` remains **100% intact**, and LLVM backend codegen scales linearly across 8–16 cores (turning the 16.4 s single-core `-O3` wall into **~1.6–2.1 s cold / ~0.55 s dirty-leaf**!).

#### 2. Direct In-Process LLVM-C API Construction (Zero Textual `.ll` Parse Overhead)

Extend the existing `dlopen`-loaded `LlvmCapi` (`compiler/luna/src/host/llvm_capi.rs`) with direct IR builder C-API symbols (still **zero Cargo dependencies**!):
- `LLVMModuleCreateWithNameInContext`, `LLVMCreateBuilderInContext`, `LLVMDisposeBuilder`
- `LLVMIntTypeInContext`, `LLVMStructTypeInContext`, `LLVMPointerTypeInContext`, `LLVMFunctionType`, `LLVMAddFunction`, `LLVMAddGlobal`
- `LLVMAppendBasicBlockInContext`, `LLVMPositionBuilderAtEnd`, `LLVMBuildAlloca/Load/Store/GEP2/Call2/Br/CondBr/Switch/Phi/Ret/...`
- `LLVMAddAttributeAtIndex` (attaching certified `memory(...)`, `willreturn`, `nounwind`, `nofree`, `nosync`, `noalias`, `readonly`, `nonnull`, `captures(none)` directly from `IirUnit::behavior` without formatting/parsing attribute strings!)
- `LLVMWriteBitcodeToMemoryBuffer` (for ThinLTO `.flbc`) and `LLVMTargetMachineEmitToMemoryBuffer` (for `.flobj`).
- Textual LLVM IR (`--emit llvm-ir`) is generated on demand via `LLVMPrintModuleToString` only when explicitly requested by the user/test!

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

#### 4. Fixing `luna test` (56 s Warm → <= 1.8 s Full / <= 0.35 s Single Dirty Test)

Under the new architecture, `luna test` in `json_kit` executes:
1. **Load upstream `.flimg`s (`builtin`, `meta`, `build`, `attrs`, `std`)** via `mmap` (**< 1 ms**).
2. **Incremental `Fcu` check of `json_kit`** (loads unchanged `json_kit` module `.flimg`s; only re-elaborates + `FnVerify`s the edited file/test — **~30–80 ms**).
3. **CGU compilation:**
   - All `std` & unchanged `json_kit` library CGUs hit `.flobj` cache (**0 ms** LLVM work!).
   - Only the modified library module CGU (if any) + the tiny **test-entry dispatch CGU** (which synthesizes `!E void` error-tag adapters directly as `IirUnit`s without cloning any package!) are emitted via direct LLVM-C at `-O0` (**~40–120 ms**).
4. **Fast Link (`lld` / `mold`):** Links cached library `.flobj`s + test-dispatch `.flobj` into a single test binary (**~40–60 ms**).
5. **Parallel Native Execution:** Runs all selected tests in parallel across worker processes using `--test-slot <idx>` (unchanged isolation semantics, **~100–300 ms**).

---

## 4. On-Disk Package Image & Incremental Persistence (`.flimg`)

Following [`docs/compilation/dod-and-parallelism.md`](../dod-and-parallelism.md) §二 and [`docs/compilation/incremental-architecture.md`](../incremental-architecture.md) §二–三, `.flimg` replaces all hand-written `package_cache.rs` (`FLPK` / `FLUB` v1–v4) and `nir::codec` serializers with an **in-memory-isomorphic, 4 KiB page-aligned, zero-copy `mmap` immutable binary archive**.

### 4.1 Binary Layout & Exact `#[repr(C)]` Section Directory (`FLIM` v1)

```text
+-------------------------------------------------------------------------+ 0x0000 (4 KiB aligned)
| Section 0: FlimgHeader (Fixed 4096 B page)                              |
|   magic: [u8; 4] = *b"FLIM", format_ver: u32 = 1, compiler_abi: u32     |
|   pkg_identity: u64, target_bits: u32, flags: u32                       |
|   pkg_merkle_key: [u8; 32], header_checksum: [u8; 16] (xxh3_128)        |
|   section_dir: [SectionEntry; 12]  (offset_4k, byte_len, elem_count)    |
|   chunk_checksums_offset / count   (64 KiB page-block xxh3_64 table)    |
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
|   - Fixed 80 B Pod structs + summary_extra: [u32]                       |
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

#### Rust Memory-Safety Iron Laws (Zero UB, per `dod-and-parallelism.md` §二.1)

1. **Zero `SIGBUS` UB:** Every `.flimg` file is named by its content hash (`cache/flimg/<hex[0..2]>/<hex>.flimg`), written completely to a unique temp file `.tmp.<pid>.<tid>` in the same directory, `fsync`/closed, and published via atomic `rename()`. An already-published `.flimg` inode is **never truncated or modified in place**.
2. **Zero Invalid Discriminant UB:** No `mmap` byte range is ever transmuted to `&[RustEnum]` or `&[bool]`. Every on-disk slice is a `#[repr(C)]` Pod struct composed solely of integer primitives and `#[repr(transparent)] struct RawTag(u8)` (all 256 bit patterns valid in Rust), validated by bounds + alignment checks before slicing via `bytemuck`-style safe Pod casting.
3. **Deterministic Cross-Process Hashing:** Both SwissTables (`ExportSwissTable`, `ImplSwissTable`) use a fixed-seed deterministic hash (`xxh3_64` / `rapidhash`, NEVER `RandomState`) over process-independent physical keys (`UTF-8` bytes for exports; `StableDefHash128` pairs for impl slots).
4. **Demand-Paged Chunk Integrity:** Opening a 3.5 MiB sysroot `.flimg` verifies **only the 4 KiB header** (~2 µs). Each 64 KiB chunk is checksum-verified lazily on first access via `verified_chunks` atomic bitmap, keeping cold pages unmapped in OS physical RAM.

### 4.3 Two-Tier Persistence & Dirty-Leaf `main.fl` Trace (`<= 150 ms`)

- **Closed-Upstream Packages (`builtin`, `meta`, `build`, `attrs`, `std`, `json_kit`, etc.):** Persisted as immutable package-level `.flimg` archives. Total on-disk size for the entire 6-package sysroot: **~3.2 MiB** (hot sections 0–9: **~1.1 MiB**; cold `BodyIr` + `SpanMap` sections 10–11: **~2.1 MiB**).
- **Primary (Actively Edited) Package:** Persisted as **per-module `.flimg` shards** (~15–60 KiB each, atomic write + rename in **< 0.1 ms**).

**Exact Trace: 1-Line Edit Inside a Function Body in `main.fl` (`luna check`):**
1. **Stage 1–2 (`~2 ms`):** `stat` primary package files (`main.fl` mtime/hash changed; all upstream packages match closed Merkle keys).
2. **Load Upstream `.flimg`s (`~0.8 ms`):** `mmap` 6 sysroot `.flimg`s + `json_kit.flimg` + unchanged primary module `.flimg`s; verify headers + bind `ImportTable`s. **0 upstream signatures, 0 upstream bodies, and 0 upstream `FnVerify`s are re-run!**
3. **Stage 3–5 Incremental Funnel (`~5 ms`):** Localized `reparse_incremental` of the edited top-level function in `main.fl`; `HeaderAstHash` unchanged -> `ExportSlot`/`ImplSlot` untouched; `BodyHirHash` changed for 1 `DeclId` (opaque `fn`) -> **Stage 5 Strong Early Cutoff** marks ONLY `FnBody(d)` and `FnVerify(Decl(d))` as `MaybeDirty`!
4. **Re-Elab + `FnVerify` of 1 Function (`~12–35 ms`):** `UnitElab` elaborates that single function in `pt.scratch` (looking up upstream signatures/impls straight off `mmap` SwissTables in O(1)); `FnVerify` checks that single function against callees' cached `FnVerificationSummary`s, drops `BodyIr`, and writes updated `main.flimg` shard (`< 0.1 ms`).
5. **Process startup + CLI overhead (`~15–25 ms`):** Total wall-clock: **~35–70 ms** (well under the **<= 150 ms** budget, with **> 2x safety margin**!). Even a 1-line **header/signature** edit in `main.fl` propagating to 10 callers in `main.fl` finishes in **~85–125 ms**!

---

## 5. End-to-End 20x Performance & Memory Budget Verification

Target hardware reference: 16–32 core Linux x86_64 host (matching `AGENTS.md` §6 baseline environment), measuring the `complex/flurry` multi-package workload (6 sysroot packages + `json_kit` + `soa_kit` + primary app) and `json_kit` test suite.

### 5.1 Workload 1 — `complex/flurry` Cold `luna check` (Zero Disk Cache)

**Target:** `22.51 s / 8.06 GiB` → **`<= 1.10 s / <= 500 MiB`** (**>= 20.4x speedup, >= 16.1x RAM reduction**).

| Stage | Legacy Time | Legacy Peak ΔRSS | FCU Time (16c) | FCU Peak RSS Contribution | Mechanism Achieving the Win |
|---|---:|---:|---:|---:|---|
| 1. VFS Scan, Macro Expand, Parse, Resolve, File HIR | ~1.30 s | ~0.65 GiB | **~160 ms** | ~75 MiB | Parallel per-file parse & file-scoped HIR arenas (no whole-world HIR merge); fixed `Token::keyword` & trait-scope merge |
| 2. Header & Signature Elab (`DeclSig`, `NominalLayout`, `ImplIndex`) | ~1.40 s | ~0.85 GiB | **~110 ms** | ~65 MiB | Demand-driven lazy upstream loading (`O(|used|)`, not 6,194 eager sysroot sigs); compact `TermId(u32)` (~12 B/term vs ~240 B) |
| 3. Comptime Evaluation & Generic / `open fn` Elab | ~4.20 s | ~2.10 GiB | **~320 ms** | ~140 MiB | Direct `ComptimeVm` on `PerThread` + `BodyIr` (**50,293 `prepare_required_root` / 24,228 mini-`Package` builds → 0!**); `Hole`-canonicalized `OpenInstance` cache (**2% → >90% hit rate**); `SemanticPool` pure-call memoization |
| 4. Function Body Elab (`FnBody`) | ~1.41 s | ~0.88 GiB | **~190 ms** | ~45 MiB (live) | Lock-free work-stealing across 16 cores; flat SoA `BodyIr` (~20 B/node); thread-local bump arena reset after every unit |
| 5. Resource, Cleanup, Flow & Memory-Effect Verification (`FnVerify`) | **14.20 s** | **+3.58 GiB** | **~160 ms** | **~35 MiB** | **19x full-program materialization & `cleanup_scratch_package.clone()` → 1x per-`AnalUnit` streaming `FnVerify`!** Immediate `BodyIr` drop after `FnVerificationSummary` (~96 B/fn) commit |
| 6. Write `.flimg` Package/Module Images (Async/Parallel) | — | — | **~45 ms** | ~15 MiB | Zero-codec flat Pod section dump + atomic `rename()` (~4–6 MiB total written) |
| **Total (`complex/flurry` Cold `luna check`)** | **22.51 s** | **8.06 GiB** | **~0.985 s** (**22.8x**) | **~375 MiB** (**21.5x**) | **Beats `<= 1.10 s / <= 500 MiB` with 115 ms & 125 MiB headroom!** |

*Memory breakdown verification (375 MiB peak cold):*
- `SemanticPool` (~250K interned `TermId`s × ~16 B avg + 64-shard SwissTable overhead): **~14 MiB**
- `HirStore` (file-scoped arenas, dropped per closed upstream package after `.flimg` emission): **~75 MiB**
- `Fcu` tables (`DenseDeclTable`, `FrozenImplIndex`, `OpenInstanceTable`, `ComptimeMemoTable`, `DepGraph`): **~65 MiB**
- `BodyStore` (retained transparent bodies: generics/comptime/inline ~8,000 fns × ~3 KiB avg) + 16 live opaque bodies: **~30 MiB**
- `FnSummaryTable` (~10,000 verified units × ~128 B avg): **~1.3 MiB**
- 16 worker `PerThread` bump arenas (`16 × ~4 MiB` working high-water mark): **~64 MiB**
- Rust allocator overhead + thread stacks + VFS buffers + string pools: **~125 MiB**
- **Sum: ~374 MiB <= 500 MiB budget.**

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

*(Both body-only and signature-propagating edits comfortably beat the **<= 150 ms** SLA — and in Streaming Service daemon mode, eliminating the 18 ms process startup pushes body edits to **~38 ms**!)*

### 5.3 Workload 3 — `complex/flurry` Release `luna build -O3`

**Target:** Eliminate the **16.4 s** single-module LLVM optimization wall and the **14.2 s** cleanup wall.

| Stage | Legacy Cold `-O3` | FCU Cold `-O3` (16c) | FCU Dirty-Leaf `-O3` (1-line `main.fl`) |
|---|---:|---:|---:|
| Frontend + Elab + `FnVerify` | ~22.5 s | **~0.99 s** | **~0.06 s** (`.flimg` hit) |
| Monomorphization & `BodyIr` → `IirUnit` lowering (+ `bitvec_opt`) | ~4.8 s (monolithic `iir::Package`) | **~0.28 s** (parallel per-`MonoKey`) | **~0.03 s** (only dirty CGU) |
| Direct LLVM-C IR build + parallel CGU pre-link `-O3` → `.flbc` | 16.4 s (1-core textual `.ll` opt) | **~1.15 s** (16 parallel CGUs) | **~0.14 s** (1 dirty CGU; 15 CGUs `.flbc` hit!) |
| Parallel ThinLTO backend + `lld` link (`--thinlto-jobs=16 --thinlto-cache-dir`) | ~0.9 s | **~0.65 s** | **~0.25 s** (ThinLTO cache hits unchanged modules!) |
| **Total Release `luna build -O3`** | **~44.6 s** | **~3.07 s** (**14.5x**) | **~0.48 s** (**92.9x**) |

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

## 6. Phased Cutover Plan & Soundness Verification Gates

To execute the deletion of `nir::Package` cleanly without deadlocking multi-crate development or introducing permanent compatibility shims:

### Phase Ordering (Strict Vertical Slices)

1. **Phase D1 — `FnVerificationSummary` & Per-`AnalUnit` `FnVerify`:**
   - Land `FnVerificationSummary`, `VerifyKey`, `UnitVerify<'pt>`, `FcuContractOracle`, and local Tarjan SCC fixed-point in `program_verification`.
   - Switch `luna::frontend::check` directly to `pt.ensure_fn_verify` + immediate `BodyIr` drop.
   - **Immediate payoff:** Deletes `cleanup_scratch_package`, `check_borrowed_or_higher_order_function`, and `PackageSession` — immediately reclaiming **14.2 s / 3.58 GiB**!
2. **Phase D2 — `IirUnit`, Direct LLVM-C Builder & Parallel CGU Cache (`.flobj` / `.flbc`):**
   - Land per-`MonoKey` `materialization::lower_mono_unit` + `verify_iir_unit` + `IirUnit`.
   - Extend `host/llvm_capi.rs` with direct LLVM-C builder symbols; land deterministic module-scoped CGU partitioning, ThinLTO `.flbc` emission for `-O2`/`-O3`, `.flobj` emission for `-O0`/`luna test`, and `CguCacheKey` disk cache.
   - **Immediate payoff:** Eliminates `iir::Package`, textual `.ll` parse tax, the 16.4 s single-core LLVM opt wall, and the 56 s warm `luna test` bottleneck!
3. **Phase D3 — Zero-Copy `.flimg` Persistence:**
   - Land `FlimgWriter` and `MappedFlimg` (4 KiB page alignment, `ImportTable`, static `ExportSwissTable`/`ImplSwissTable`, `FnSummarySection`, demand-paged `BodyIrSection` & `ColdMetaSection`, 64 KiB chunk checksum verification).
   - Wire `incremental_funnel.rs` Stage 1–5 into `Fcu` + `.flimg` module shards.
   - **Immediate payoff:** Unlocks **<= 150 ms** dirty-leaf `luna check` and deletes ~3,000+ lines of hand-written `FLPK`/`FLUB` codecs in `package_cache.rs` & `nir::codec`!
4. **Phase D4 — Hard Deletion of `nir::program::Package`:**
   - Delete `struct nir::program::Package`, `DeclarationSnapshot`, `BorrowedCatalog`, `PreparedCatalog`, `ClosedDeclarations`, `InstantiationSession`, `nir::phases::*`, `nir::copy_budget::clone_reachable_declaration_source`, and `cleanup::prepare_source_impl`.
   - **Completion invariant:** `rg "nir::(program::)?Package" compiler/` returns **0 matches**.

### Mandatory Verification & Soundness Gates

Every phase must pass these non-negotiable acceptance checks (never traded away for short-term pass rates per `AGENTS.md` §1):

1. **Cold vs Warm Bit-Exact Parity:** Compiling `complex/flurry` and the sysroot cold vs from `.flimg` + `.flobj`/`.flbc` caches produces identical diagnostics, identical `FnVerificationSummary` hashes, and identical native test outputs.
2. **Thread-Count Determinism (`-j 1` vs `-j 16`):** Identical diagnostics in identical source order, identical `summary_hash`es, and identical `IirUnit::content_hash`es across single-threaded and multi-threaded runs.
3. **Verification Soundness Matrix:**
   - Mutually recursive private functions (2-cycle and 3-cycle) properly converge via local Tarjan SCC fixed-point, reject `outcomes` / `&r T` violations (`E7301`–`E7308`), and **never** receive LLVM `willreturn`.
   - Public boundary enforcement: modifying a `pub fn`'s body without changing its signature never weakens caller checks or triggers caller `FnVerify` invalidation.
   - Affine `Once` / `Copy` / `Drop` cleanup order across early returns, `error` propagation, algebraic effect handlers (`#{}`), and `DefaultAllocator` vs custom runtime-dependent allocator containers (`Vec`, `String`, `JsonDoc`).
   - Error transport (`!E T`) vs algebraic effect (`#[Eff]`) ABI separation verified in `verify_iir_unit` and native execution tests.
4. **`.flimg` Safety & Corruption Resilience:**
   - Unit tests verifying truncated/corrupted header, misaligned section offset, out-of-bounds `RawTag`, and single-bit flip in a cold 64 KiB `BodyIrSection` chunk are deterministically rejected as `FlimgError` (falling back cleanly to cold rebuild) without panic or UB.
   - Demand-paging verification test confirming `luna check` on a leaf file never faults in cold `BodyIrSection` pages of unreferenced `std` functions (`mincore` / RSS measurement).
5. **Performance & Memory Gate:** Automated benchmark run confirming `complex/flurry` cold `luna check <= 1.10 s / <= 500 MiB`, dirty-leaf `luna check <= 150 ms`, `json_kit` warm `luna test <= 1.8 s`, and zero regression on `json_kit` / `soa_kit` `-O3` runtime throughput (validating ThinLTO cross-module inlining).
