# 03 — Flat SoA `BodyIr` & `ComptimeVm v2` Architecture

**Languages:** English · [简体中文](../../../i18n/zh-CN/docs/compilation/fcu-architecture/03-body-ir-and-comptime.md)

> [!NOTE]
> This document is the third architecture specification in Flurry's **FCU (Flurry Compilation Unit) clean-slate compiler redesign**. It builds directly on:
> - [01-semantic-pool.md](01-semantic-pool.md) (`SemanticPool`, `TermId(u32)`, `SymId(u32)`, `DeclId(u32)`, `ExtraSlice`—abbreviated `SliceId` throughout this document—`RuntimeEnvId(u32)`, and `TypeRef`)
> - [02-fcu-and-concurrency.md](02-fcu-and-concurrency.md) (`Fcu`, `PerThread<'fcu>`, `UnitElab<'pt>`, `AnalUnit`, single-flight on-demand queries, and `DepGraph`)
>
> And it defines the exact `BodyIr` contract consumed downstream by:
> - [04-downstream-no-package.md](04-downstream-no-package.md) (per-`AnalUnit` `FnVerify`, `FnVerificationSummary`, streaming `Iir` lowering, CGU partitioning, and `.flimg` persistence)
>
> **Core architectural goal:** Eliminate **100%** of `nir::program::Package`, the recursive heap-allocated `nir::Expr` tree, and the `prepare_required_root` mini-package reconstruction pipeline. Compress the hot per-node footprint of `BodyIr` down to **`~18–22 B/node`**, and deliver **`ComptimeVm v2`**—a unified compile-time execution engine combining 64-bit `ComptimeVal`, an evaluation-local reclaimable `ComptimeArena` with zero `SemanticPool` pollution, `NSBC`-style fixed-width 32-bit register bytecode (`ComptimeBc`), and a zero-LLVM lightweight W^X `x86_64` Baseline + Loop-OSR JIT. Together these enable `luna check` to achieve a **20x speedup and 16x memory reduction** (`22.51 s / 8.06 GB` down to cold start `<= 1.1 s / <= 500 MB`, leaf-node dirty incremental `<= 150 ms`) while giving heavy compile-time workloads (cryptographic lookup tables, parser generators, large `comptime` loops, and arbitrary-precision arithmetic) near-native throughput and O(1) memory reclamation.

---

## 1. Legacy Root-Cause Audit: Why the Previous NIR + Comptime Architecture Failed

A line-by-line engineering audit of `compiler/nir/src/program.rs`, `compiler/elaboration/src/program/required.rs` (and `required/`), `compiler/elaboration/src/program/cmtt.rs`, and `compiler/comptime_{interpretor,compiler,executor,runtime}/` identified four structural bottlenecks that compound multiplicatively on realistic Flurry codebases. Understanding each failure mode explains why incremental micro-optimizations on top of `nir::Package` cannot resolve the underlying latency and RSS blowup.

### 1.1 Memory and Allocation Overhead of the Recursive Heap Tree `nir::Expr`

In the legacy pipeline, `nir::program::Expr` (`program.rs:430`) stores every expression node as an inline-heavy, pointer-chasing Rust algebraic tree:

- **`ty: Term` inline (`<= 56 B`) plus recursive heap children**: Every expression carries an un-interned structural `Term` by value. Compound types (`Nominal`, `NormalForm`, `Function`, `Tuple`, `ErrorQualified`) allocate child `Vec<Term>` or `Box<Term>` buffers on the global heap, so copying or dropping an expression cascades into dozens of small allocations.
- **`source: SourceRange` (`8 B`) stored inline in the hot struct**: Diagnostic byte ranges sit on the same 64-byte cache line as the opcode discriminant and operands. During type verification, move/cleanup analysis, comptime evaluation, and IIR lowering—none of which inspect source spans unless an error occurs—every cache line pulled into L1d wastes 12.5% of its bandwidth on cold diagnostic metadata.
- **`kind: ExprKind` (166 variants)**: Because Rust enum layout is governed by the largest variant plus discriminant and alignment padding, `ExprKind` inflates every single node (including trivial `Unit`, `Local`, and integer literals) to `~104 B`, while complex variants scatter additional `Box<Expr>`, `Vec<Expr>`, `Vec<Term>`, `String`, and `BTreeMap` allocations across the heap.
- **Compounded auxiliary structures**: Layering `Pattern` (20 recursive variants with `Box<Pattern>` and `Vec<Pattern>`), whole-package `MatchPlans` (`BTreeMap<MatchPlanKey, MatchPlan>`), and whole-package `SafetyContracts` (`BTreeMap`) on top brings the effective amortized memory cost of a single `Expr` node—including allocator headers and sub-allocations—to **240–380 bytes**.

Hardware performance counter measurements (`perf`, from the historical 2026-12-05 elaboration profiling baseline) confirm the consequence: `malloc`/`free`/`memcpy`, `ExprKind::clone`, and `drop_glue::<ExprKind>` together consume **over 20% of hot-path CPU cycles**, while pointer chasing across fragmented heap chunks triggers severe L1i/L1d/LLC thrashing and drives peak RSS past **8 GB**.

### 1.2 `prepare_required_root` and 24,228 Mini `nir::Package` Reconstructions

On the `complex/flurry` benchmark workload, `Checker::prepare_required_root_or_cached` (`required.rs:1823`) is invoked **50,293 times**, and **24,228** of those invocations miss the cache and execute the full mini-package reconstruction pipeline. Every cache miss walks a five-stage chain of redundant work:

1. **Wrapping a single expression in a synthetic function and cloning its entire transitive call graph**:
   - `capture_required_entry` (`required/capture.rs:100`) constructs a synthetic `<required-comptime>` `nir::Function` around the target expression;
   - `required_source_closure` (`required/source_closure.rs:12`) runs a breadth-first traversal over all reachable comptime callees and executes `clone_function` on each one;
   - `required_trait_world` (`required/trait_world.rs:13`) filters and deep-snapshots the entire package's `traits` and `implementations` tables (accounting for over 1.24 million `Vec<Term>::clone` operations on `complex/flurry`).
2. **Assembling a brand-new mini `nir::program::Package` on the fly** (`required.rs:2549`):
   - Populating 17 separate package-level maps (`structs`, `enums`, `newtypes`, `alias_contracts`, `statics`, `normal_forms`, `function_parameters`, `traits`, `implementations`, `functions`, `definition_attributes`, `member_attributes`, `volatile_storage`, `layout_alignments`, `safety_contracts`, `runtime_domains`, and `global_runtime_deliveries`);
   - Running `contracts::inherit(&mut package)` from scratch over the mini-package;
   - Invoking `RequiredWorld::capture` (`required/prepared.rs:63`) -> `DeclarationSnapshot::capture_for_data_owner` -> `phase_inspection().check_package_with_evidence()` (rebuilding `Declarations` and re-running `declaration_parameter_domains_checked` every time) -> `flow::validate_machine_operations_checked_with_jobs`.
3. **Rebuilding `CodeSession` and heap-allocated bytecode per evaluation**:
   - `RequiredWorld::code()` constructs a fresh `CodeSession`, builds `SourceIndexes`, and calls `comptime_compiler::compile` to lower the cloned `nir::Expr` trees into a `Vec<Op>` filled with `Box<Term>`, `Arc<Term>`, `Vec<Register>`, and `BTreeMap`;
   - `comptime_interpretor::Interpreter` represents every local variable as `Storage(Arc<Mutex<Value>>, Arc<Mutex<Responsibility>>)`—two heap-allocated `Arc<Mutex<_>>` blocks plus a 96-byte recursive `Value` per local—evaluates the expression, converts the result back into a `Term`, and immediately drops the entire mini `Package` and `CodeSession`.
4. **Epoch-wide cascade invalidation**:
   - `PreWorldPureMemo` (`required.rs:49`) is keyed on a coarse `RequiredWorldEpoch`. Adding any single `struct`, `enum`, `impl`, attribute, or refinement anywhere in the package bumps the epoch and flushes the entire memo table.
   - Worse, any evaluation carrying `scoped_parameters`, `abstract_value_parameters`, `active_implicit_call_site`, or `attribute_demands.tracks_publications()` bypasses the memo table unconditionally.
5. **CMTT also fabricates throwaway `nir::Package` instances**:
   - `code_storage_metadata()` (`cmtt.rs:42`) constructs a temporary `n::Package` solely to validate that runtime code ports do not leak comptime-only storage;
   - Hygiene and expansion tracking depend on package-global monotonic cursors (`quote_identity_cursor`, `next_temporary_binding`, and `expansion_sources`), which break thread-independent parallelism and destabilize incremental cache keys whenever unrelated upstream code changes.

### 1.3 Architectural Remediation Principles

The FCU architecture resolves all four failure modes simultaneously by enforcing six structural invariants:

1. **Per-`AnalUnit` ownership of flat SoA `BodyIr`**: Every function body, constant initializer, open instance, or quote template independently produces a self-contained, flat Structure-of-Arrays (SoA) `BodyIr`. There is **no package-level `nir::Package` container anywhere in the compiler**.
2. **`ComptimeVm v2` executes directly over `Fcu` + `SemanticPool` + `PerThread<'fcu>` + `BodyIr`**: There is no snapshot cloning, no synthetic world construction, and no per-evaluation package assembly.
3. **Uniform 64-bit `#[repr(transparent)] struct ComptimeVal(u64)`**: 57-bit small integers, inline `RotatedF64` IEEE-754 doubles, narrow scalars, immutable `TermId(u32)` handles, evaluation-local `SlotRefId(u32)` value references, and `ArenaHandle` indices all fit in a single machine word, covering >99% of scalar and type operations with zero heap allocation.
4. **Evaluation-local reclaimable `ComptimeArena` + boundary interning invariant**: Intermediate `BigInt`, `DecimalFloat`, `Str`, `List`, aggregates, and overflowed scalars allocate exclusively inside a per-evaluation private `ComptimeArena` (**zero writes and zero pollution to `SemanticPool` inside loops**). Only values crossing an explicit evaluation boundary pass through `freeze_to_term` to intern a canonical `TermId`, after which `ComptimeArena::reset()` reclaims 100% of temporary memory in O(1).
5. **Lock-free, pointer-free `ComptimeSlots`**: Mutable comptime locals and `self` value references live in a flat unit-local `ComptimeSlots` table—strictly prohibiting comptime pointers per [AGENTS.md](../../../AGENTS.md) and eliminating every `Arc<Mutex<_>>`.
6. **Three-tier unified execution ladder with deterministic equivalence**:
   - **Tier 0**: Direct zero-startup interpreter over `&BodyIr` for tiny acyclic expressions;
   - **Tier 1**: `NSBC`-style fixed-width 32-bit register bytecode `ComptimeBc` (zero `EVAL_EXPR_NODE` fallback; full `SuspendedVmFrame` Normalization Continuation support);
   - **Tier 2**: Zero-LLVM lightweight POSIX/Windows W^X `x86_64` Baseline + Loop-OSR JIT enforcing bit-for-bit `Tier0 == Tier1 == Tier2` equivalence.
7. **On-demand cross-declaration queries with automatic `DepGraph` registration**: Reading constants, nominal headers/layouts, trait impls, associated items, attributes, or invoking another `comptime fn` goes directly through `pt.ensure_*()` on `PerThread<'fcu>`, automatically recording exact fine-grained dependency edges. Pure `pure comptime fn` invocations memoize across all threads via `Key::MemoizedCall { func: DeclId, args: SliceId, target_tag: u16, flags: u16 } -> TermId`.

---

## 2. Flat SoA `BodyIr` Specification (Per-Function Ownership, Zero `nir::Package`)

`BodyIr` is the canonical post-elaboration representation of a single executable or declarative body (`FnBody`, `OpenInstance`, `ConstVal`, or `QuoteTemplate`). Its memory layout is engineered around two goals: maximizing L1d spatial locality during linear analysis passes (`FnVerify`, `ComptimeVm`, `Iir` lowering), and permitting direct, zero-copy page-aligned persistence into `.flimg` incremental cache files without deserialization overhead or undefined behavior.

### 2.1 Handles, Sentinels, and Pod Foundations

Every index handle in `BodyIr` is a 4-byte `#[repr(transparent)]` or 8-byte `#[repr(C)]` Plain Old Data (Pod) value with zero padding bytes. Importantly, opcodes are stored as raw `u8` wrappers (`RawOp`, `RawPatOp`) rather than Rust `enum` discriminants: every one of the 256 possible byte values is a valid Rust value for `u8`, making memory-mapped `.flimg` pages immune to invalid-discriminant undefined behavior even before checksum validation runs.

```rust
/// Dense index of an expression node within the owning BodyIr; u32::MAX is the NONE sentinel.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExprId(pub u32);
impl ExprId {
    pub const NONE: Self = Self(u32::MAX);
    #[inline] pub const fn is_none(self) -> bool { self.0 == u32::MAX }
    #[inline] pub const fn index(self) -> usize { self.0 as usize }
}

/// Dense index of a pattern node within BodyIr.patterns; u32::MAX is the NONE sentinel.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PatId(pub u32);
impl PatId {
    pub const NONE: Self = Self(u32::MAX);
    #[inline] pub const fn is_none(self) -> bool { self.0 == u32::MAX }
}

/// Dense 0-based index for function/unit-local variables, parameters, loop labels,
/// and closure captures. Completely replaces globally coupled `LocalId { owner: u32, index: u32 }`.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LocalIdx(pub u32);
impl LocalIdx {
    pub const NONE: Self = Self(u32::MAX);
}

/// Start offset into BodyIr.extra or PatternStore.extra.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ExtraIdx(pub u32);

/// Index into BodyIr.match_plans; u32::MAX indicates no attached decision DAG.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MatchPlanIdx(pub u32);
impl MatchPlanIdx {
    pub const NONE: Self = Self(u32::MAX);
}

/// 1-byte raw expression opcode tag (all 256 bit patterns are valid in Rust, preventing mmap UB).
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RawOp(pub u8);

/// 1-byte raw pattern opcode tag.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RawPatOp(pub u8);

/// 8-byte Copy runtime-dependent type reference from 01-semantic-pool.md.
/// Enforces AGENTS.md: "sharing a core does not imply full type equality; environment
/// acquisition is preserved separately."
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TypeRef {
    pub core: TermId,        // 4B: canonical core containing de Bruijn Hole(u16) slots
    pub env: RuntimeEnvId,   // 4B: 0 = EMPTY (no runtime-dependent environment)
}

/// 8-byte compact source range using byte offsets relative to the enclosing item start,
/// preserving AST hash stability across edits elsewhere in the file.
/// When start == u32::MAX, end is a local index into BodyIr.expansions (eliminating
/// global expansion_sources coupling).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SourceRange {
    pub start: u32,
    pub end: u32,
}
```

**Design rationale for relative `SourceRange` and local `expansions`:**
- **AST-hash invariance across file edits**: If a developer inserts 20 lines of comments or adds a helper function at the top of a `.fl` file, file-absolute byte offsets shift for every downstream function in that file, falsely dirtying cached `BodyIr` artifacts. Storing `start` and `end` relative to the owning item's start byte keeps every `SourceRange` inside unchanged functions bit-identical across edits elsewhere in the file. Absolute file/line/column coordinates are reconstructed lazily by adding the item's base offset only when formatting diagnostics or servicing reflection span queries.
- **Sentinel-encoded hygienic expansions**: When `start == u32::MAX`, `end` indexes directly into `BodyIr.expansions`—a table owned exclusively by this `AnalUnit`. Splicing a macro or CMTT quote fragment never mutates a package-wide counter, guaranteeing identical `SourceRange` words regardless of thread execution order.

### 2.2 Core `BodyIr` Struct Layout (Hot/Cold SoA Split)

`BodyIr` partitions its arrays into three explicit temperature tiers: **Hot Arrays** (touched on every traversal), **Function-Local Tables** (indexed sparsely per control-flow or contract feature), and **Cold Side Tables** (untouched during normal type checking, comptime execution, and code generation, paged in solely for diagnostics, debug info, reflection spans, or hygienic expansion tracing).

```rust
/// Self-contained flat IR for a single AnalUnit (FnBody / OpenInstance / ConstVal / QuoteTemplate).
/// Contains zero MetaId values, zero active inference variables, zero waiters, and zero package pointers.
#[derive(Debug)]
pub struct BodyIr {
    /// Fixed-size header metadata (phase, safety tier, contract boundary, flags, counts).
    pub header: BodyIrHeader,

    // ======================== HOT ARRAYS (Sequential scan / L1d friendly) ========================
    /// Length = N (total expression nodes): 1 B/node.
    pub ops: Vec<RawOp>,
    /// Length = N: 8 B/node fixed payload (two u32 operands / ExtraIdx / inline scalar immediate).
    pub data: Vec<u64>,
    /// Length = N: exact TypeRef for each expression node (8 B/node, or 4 B/node when env-free).
    ///
    /// [Optional Memory Optimization Variant — Isomorphic Access Interface]
    /// `BodyIr::ty(&self, id)` always returns `TypeRef`. When `header.flags` does not set
    /// `HAS_RUNTIME_ENVS` (observed in >95% of ordinary functions), the backing store uses
    /// `ty_cores: Vec<TermId>` (4 B/node) + an empty `ty_envs: Vec<RuntimeEnvId>` (0 B),
    /// reducing fixed hot-array cost from 17 B/node to 13 B/node. Functions carrying
    /// runtime-dependent types (such as `Vec<T, .allocator>`) maintain equal-length parallel
    /// columns (8 B/node total), presenting an identical `TypeRef` contract to all consumers.
    pub tys: TypeRefColumn,
    /// Flat variable-length operand pool (call arguments, block statements, match arms,
    /// bit selections, effect handlers, normal-form arguments, etc.).
    pub extra: Vec<u32>,

    // ======================== FUNCTION-LOCAL TABLES ==============================================
    /// Flat SoA pattern store (indexed by Match / LetPattern / EffectHandler / NormalMatchArm).
    pub patterns: PatternStore,
    /// Dense local-variable table; index equals `LocalIdx(0..locals.len())`.
    /// Layout convention:
    ///   [0 .. param_count)                              = explicit function parameters
    ///   [param_count .. param_count + env_param_count)  = `env_params` bindings
    ///   [param_count + env_param_count ..)              = local lets, temporaries, loop labels,
    ///                                                     and closure captures
    pub locals: Vec<LocalMeta>,
    /// Implicit and explicit `quote` runtime-dependent environment parameters
    /// (replaces `FunctionDeclaration.env_parameters`).
    pub env_params: Vec<RuntimeEnvParam>,
    /// Function-local `RuntimeId` delivery records (replaces `Function.runtime_deliveries`).
    pub runtime_deliveries: Vec<RuntimeDelivery>,
    /// Compile-time Maranget decision DAGs for all `match` expressions in this function
    /// (indexed directly via MatchPlanIdx from `Op::Match`).
    /// Completely eliminates package-level `BTreeMap<MatchPlanKey, MatchPlan>`.
    pub match_plans: Vec<CompactMatchPlan>,
    /// Preconditions, postconditions, outcomes, reachability targets, decreases clauses,
    /// parameter defaults, and predicate labels attached to this function.
    /// All contract sub-expressions are encoded inside the same `ops/data/tys/extra` pool;
    /// this table stores only root `ExprId` handles!
    pub contracts: BodyContracts,
    /// Nested CMTT `quote` expression fragment table (non-empty only in comptime functions
    /// or templates that construct quoted code).
    pub quote_fragments: Vec<BodyFragment>,
    /// Root expression ID of the body (typically the final node, enabling single-pass
    /// post-order construction).
    pub root: ExprId,

    // ======================== COLD SIDE TABLES (Touched only for errors/debug/reflection/hygiene)
    /// Length = N: 8 B/node source ranges, stored in an independent heap allocation /
    /// disk section so hot analyses never fault these pages into RAM or L1d.
    pub spans: Vec<SourceRange>,
    /// Length = patterns.len(): pattern node source ranges (cold).
    pub pat_spans: Vec<SourceRange>,
    /// Unit-private hygienic expansion origin table (indexed locally by `SourceRange::generated(idx)`).
    /// Completely severs coupling to the global `Package.expansion_sources` monotonic cursor.
    pub expansions: Vec<ExpansionSource>,
}

/// Unified `TypeRef` column storage: zero overhead for empty environments (4 B/node),
/// 8 B/node when runtime-dependent environments are present.
#[derive(Debug)]
pub struct TypeRefColumn {
    pub cores: Vec<TermId>,
    /// An empty slice indicates every node has `RuntimeEnvId::EMPTY`; when non-empty,
    /// `envs.len()` MUST strictly equal `cores.len()`.
    pub envs: Vec<RuntimeEnvId>,
}

impl TypeRefColumn {
    #[inline]
    pub fn get(&self, id: ExprId) -> TypeRef {
        let idx = id.index();
        let core = self.cores[idx];
        let env = if self.envs.is_empty() {
            RuntimeEnvId::EMPTY
        } else {
            self.envs[idx]
        };
        TypeRef { core, env }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BodyIrHeader {
    pub owner: AnalUnitId,
    pub decl: DeclId,
    pub phase: FunctionPhase,           // u8: Runtime=0, Comptime=1, NormalForm=2
    pub safety: SafetyLevel,            // u8: Safe=0, Spec=1, Verified=2, Unsafe=3
    pub boundary: ContractBoundary,     // u8: Private=0, Public=1, CaseDef=2, TraitMethod=3
    pub flags: BodyFlags,               // u8: PURE | INLINE | HAS_LOOPS | HAS_EFFECTS | HAS_QUOTES | HAS_SPEC_OPS
    pub param_count: u16,
    pub env_param_count: u16,
    pub result_local: LocalIdx,         // Optional return-result binding (for postconditions)
    pub body_span: SourceRange,
}

/// Dense local variable metadata (16 B/local, zero heap allocation).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalMeta {
    pub ty: TypeRef,                    // 8 B
    pub name: SymId,                    // 4 B (SymId::NONE for anonymous temporaries)
    pub flags: LocalFlags,              // u16: MUTABLE | PARAM | ENV_PARAM | LOOP_LABEL | CAPTURE | COMPTIME_REF | NO_REBIND | PATTERN_OBSERVE
    pub scope_depth: u16,               // Lexical block depth (used by verifier and diagnostics)
}

/// Runtime-dependent environment parameter (20 B, replacing heap-tree RuntimeEnvParameter).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimeEnvParam {
    pub decl: DeclId,                   // Corresponding declaration parameter or IMPLICIT_RUNTIME_ENV slot
    pub hole_id: u32,                   // Runtime identity slot / RuntimeHoleId (u32::MAX = abstract unbound)
    pub local: LocalIdx,                // Corresponding LocalIdx inside this BodyIr
    pub ty: TypeRef,                    // 8 B (runtime carrier type with `lift` stripped)
}

/// Environment delivery record. On-disk BIR6 format stores four u32 words in order:
/// (target_hole, source_kind, source_id, field_index). The final word is zero for
/// non-field sources. Only global sources relocate their source_id with the declaration table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimeDelivery {
    pub target_hole: u16,
    pub source: EnvDeliverySource,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvDeliverySource {
    OmittedDefaultGlobal,
    FromEnvParam(u16),
    FromLocalAddr(u32),
    FromLocalValue(u32),
    FromLocalField { local: u32, field: u32 },
    FromGlobalStatic(GlobalRuntimeId),
    FromGlobalVal(GlobalRuntimeId),
}

/// Supporting Pod enums, bitflags, and compact descriptor types referenced by BodyIr.
/// Every type is `Copy` and fixed-width for zero-copy `.flimg` (BIR6) mapping.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FunctionPhase {
    Runtime = 0,
    Comptime = 1,
    NormalForm = 2,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SafetyLevel {
    Safe = 0,
    Verified = 1,
    Unsafe = 2,
}
// Note: `spec fn` status is orthogonal to `SafetyLevel` and recorded via
// `VerifyFlags::IS_SPEC` (`04-downstream-no-package.md`) and `BodyFlags::HAS_SPEC_OPS`.

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ContractBoundary {
    Private = 0,
    Public = 1,
    CaseDef = 2,
    TraitMethod = 3,
}

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct BodyFlags(pub u8);
impl BodyFlags {
    pub const PURE: u8             = 1 << 0;
    pub const INLINE: u8           = 1 << 1;
    pub const HAS_LOOPS: u8        = 1 << 2;
    pub const HAS_EFFECTS: u8      = 1 << 3;
    pub const HAS_QUOTES: u8       = 1 << 4;
    pub const HAS_SPEC_OPS: u8     = 1 << 5;
    pub const HAS_RUNTIME_ENVS: u8 = 1 << 6;
    pub const MENTIONS_STR: u8     = 1 << 7; // O(1) gate for Step 3 `text_regions` in `04`
}

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct LocalFlags(pub u16);
impl LocalFlags {
    pub const MUTABLE: u16         = 1 << 0;
    pub const PARAM: u16           = 1 << 1;
    pub const ENV_PARAM: u16       = 1 << 2;
    pub const LOOP_LABEL: u16      = 1 << 3;
    pub const CAPTURE: u16         = 1 << 4;
    pub const COMPTIME_REF: u16    = 1 << 5;
    pub const NO_REBIND: u16       = 1 << 6;
    pub const PATTERN_OBSERVE: u16 = 1 << 7;
}

/// Compact `(start, len)` slice descriptor indexing into `BodyIr.extra`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SmallRange {
    pub start: u32,
    pub len: u32,
}

/// Compact representation of function `outcomes` contracts.
#[derive(Debug)]
pub enum CompactOutcomes {
    Unconditional(ExprId),
    Conditional(Vec<CompactOutcomeCase>),
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactOutcomeCase {
    pub guard: ExprId,
    pub effect: ExprId,
    pub span: SourceRange,
}

/// Flattened Maranget decision-DAG node stored inside `CompactMatchPlan::dag_nodes`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactDagNode {
    /// 0=Leaf(arm_idx), 1=Fail, 2=SwitchEnum, 3=SwitchInt, 4=SwitchBool,
    /// 5=TestOptional, 6=TestErrorOk, 7=TestErrorTag, 8=Guard, 9=ListView, 10=CaseView.
    pub kind: u8,
    pub flags: u8,
    pub arity: u16,
    /// Subject occurrence path offset inside `dag_extra` (or arm index for Leaf).
    pub subject_or_arm: u32,
    /// Branch-table offset inside `dag_extra`, or fallback DAG node index.
    pub payload_idx: u32,
    pub default_node: u32,
}

/// Unit-local hygienic expansion origin (cold side table `BodyIr.expansions`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ExpansionSource {
    /// Call-site span in the enclosing unit (or another generated expansion index).
    pub call_site: SourceRange,
    /// Origin declaration of the macro / `quote fn` / `CodeGenerator`.
    pub generator_decl: DeclId,
    /// Relative span inside the generator template body.
    pub template_span: SourceRange,
}

/// Single-pass post-order builder owned by `UnitElab<'pt>`.
/// Pre-reserves flat buffers from AST node count estimates to avoid intermediate reallocations.
pub struct BodyIrBuilder {
    pub header: BodyIrHeader,
    ops: Vec<RawOp>,
    data: Vec<u64>,
    ty_cores: Vec<TermId>,
    ty_envs: Vec<RuntimeEnvId>,
    extra: Vec<u32>,
    patterns: PatternStore,
    locals: Vec<LocalMeta>,
    env_params: Vec<RuntimeEnvParam>,
    runtime_deliveries: Vec<RuntimeDelivery>,
    match_plans: Vec<CompactMatchPlan>,
    contracts: BodyContracts,
    quote_fragments: Vec<BodyFragment>,
    spans: Vec<SourceRange>,
    pat_spans: Vec<SourceRange>,
    expansions: Vec<ExpansionSource>,
}

impl BodyIrBuilder {
    /// Appends one expression node in O(1). Lazily materializes `ty_envs` only upon the
    /// first non-EMPTY `RuntimeEnvId`, keeping >95% of ordinary functions at 4 B/node types.
    #[inline]
    pub fn push_expr(&mut self, op: RawOp, data: u64, ty: TypeRef, span: SourceRange) -> ExprId {
        let id = ExprId(self.ops.len() as u32);
        self.ops.push(op);
        self.data.push(data);
        self.ty_cores.push(ty.core);
        if !self.ty_envs.is_empty() {
            self.ty_envs.push(ty.env);
        } else if ty.env != RuntimeEnvId::EMPTY {
            self.ty_envs.resize(self.ty_cores.len() - 1, RuntimeEnvId::EMPTY);
            self.ty_envs.push(ty.env);
            self.header.flags.0 |= BodyFlags::HAS_RUNTIME_ENVS;
        }
        self.spans.push(span);
        id
    }
}

/// Flat SoA pattern pool (all 20 Pattern variants, zero Box/Vec per node).
#[derive(Debug, Default)]
pub struct PatternStore {
    pub ops: Vec<RawPatOp>,             // 1 B/pat
    pub data: Vec<u64>,                 // 8 B/pat
    pub extra: Vec<u32>,                // Variable-length sub-patterns, field names, remapping tables
}

/// Per-function compact contract view replacing package-level SafetyContracts and
/// FunctionDeclaration contract expressions. Every contract sub-expression shares
/// this BodyIr's `ops/data/tys/extra` pool!
#[derive(Debug, Default)]
pub struct BodyContracts {
    pub preconditions: SmallRange,          // Slice of ExprId in extra
    pub postconditions: SmallRange,         // Slice of ExprId in extra
    pub decreases: SmallRange,              // Slice of ExprId in extra
    pub result_reachability: SmallRange,    // Slice of (ExprId, SourceRange) pairs in extra
    pub entry_snapshots: Vec<(LocalIdx, LocalIdx)>, // (param, snapshot_local)
    pub defaults: Vec<(u16, ExprId)>,       // (param_index, default_expr)
    pub outcomes: Option<CompactOutcomes>,  // Unconditional(ExprId) | Conditional(Vec<CompactOutcomeCase>)
    /// Sparse cold table recording only verification statements explicitly tagged with `:label`
    /// (zero cost on ordinary unlabeled code).
    pub predicate_labels: Vec<(ExprId, SymId)>,
}

/// Function-local compile-time Maranget decision DAG (completely flat, zero BTreeMap or Term heap trees).
#[derive(Debug)]
pub struct CompactMatchPlan {
    pub scrutinee_ty: TypeRef,
    pub flags: u8,                          // EXHAUSTIVE | EXACT | STRUCTURAL_EXACT
    pub dag_root: u32,
    pub dag_nodes: Vec<CompactDagNode>,     // Flattened pattern_automata::DecisionDag nodes
    pub dag_extra: Vec<u32>,
    pub list_views: Vec<CompactListViewOps>,
    pub case_views: Vec<CompactCaseViewOps>,
    pub unreachable_arms: Vec<u16>,
}
```

#### Structural Guarantees of `BodyIr` Construction

1. **Post-order DAG/tree monotonicity**: `BodyIrBuilder` appends child nodes before parent nodes wherever evaluation order permits, placing `root` at the end of `ops`/`data`. Sequential passes (such as `FnVerify` reachability scans or `ComptimeBc` bytecode emission) stream linearly through `ops` and `data` with high hardware prefetcher hit rates.
2. **Freezing boundary guarantee**: By construction, a published `BodyIr` contains **zero** unresolved inference variables (`MetaId`), **zero** pending elaboration waiters, and **zero** references into `UnitElab`-local arenas. Every `TermId` inside `tys`, `locals`, `data`, or `extra` is already canonically interned in `SemanticPool`.
3. **BIR6 Wire Encoding for `RuntimeDelivery`**: When serialized to `.flimg` (format `BIR6`), each `RuntimeDelivery` occupies exactly 16 bytes (`[target_hole: u32, source_kind: u32, source_id: u32, field_index: u32]`). Non-field variants (`OmittedDefaultGlobal`, `FromEnvParam`, `FromLocalAddr`, `FromLocalValue`, `FromGlobalStatic`, `FromGlobalVal`) write `0` to `field_index`. During cross-session `.flimg` relocation, only `FromGlobalStatic` and `FromGlobalVal` require remapping `source_id` through the declaration table; local and env-param deliveries are purely unit-relative and require zero relocation work.
4. **Unified contract pooling**: Storing precondition, postcondition, `decreases`, `outcomes`, and default-argument expressions in the same `ops`/`data`/`tys`/`extra` arrays as the function body eliminates secondary allocator pools, guarantees identical `LocalIdx` namespaces between parameter bindings and contract expressions (including `result_local` and `entry_snapshots`), and allows `FnVerify` and `ComptimeVm` to reuse one uniform expression evaluator for both body code and contracts.

### 2.3 `data: u64` Bit-Packing Conventions and `extra` Slice Invariants

Every expression node carries an 8-byte `data: u64` slot paired with its 1-byte `RawOp`. Uniform `#[inline(always)]` packing helpers guarantee zero-cost encoding and decoding across all compiler passes:

```rust
#[inline(always)]
pub const fn pack2(a: u32, b: u32) -> u64 {
    (a as u64) | ((b as u64) << 32)
}

#[inline(always)]
pub const fn unpack2(v: u64) -> (u32, u32) {
    (v as u32, (v >> 32) as u32)
}

#[inline(always)]
pub const fn pack_sub(sub: u8, payload: u32) -> u64 {
    (sub as u64) | ((payload as u64) << 32)
}

#[inline(always)]
pub const fn unpack_sub(v: u64) -> (u8, u32) {
    (v as u8, (v >> 32) as u32)
}

#[inline(always)]
pub const fn pack_flags24(flags: u8, val24: u32, hi: u32) -> u64 {
    debug_assert!(val24 <= 0x00FF_FFFF);
    ((flags as u64) | ((val24 as u64) << 8)) | ((hi as u64) << 32)
}

#[inline(always)]
pub const fn unpack_flags24(v: u64) -> (u8, u32, u32) {
    (v as u8, ((v >> 8) & 0x00FF_FFFF) as u32, (v >> 32) as u32)
}
```

**`extra` slice invariants:**
- Whenever a node requires more than 64 bits of operand payload, `data` packs an `ExtraIdx` (in the high or low 32-bit half) pointing into `BodyIr.extra: Vec<u32>`.
- Every variable-length record in `extra` begins with explicit length headers (or uses the fixed count carried in `data`) so bounds validation is O(1) and sequential decoding requires zero lookahead.
- **No secondary heap allocations**: No node in `BodyIr` ever points outside `ops`/`data`/`tys`/`extra`/`patterns`/`locals`/`match_plans`/`quote_fragments` to an ad-hoc `Box` or `Vec`.

---

### 2.4 Complete Lossless Encoding Table for All 166 `ExprKind` Variants

To simultaneously preserve **L1i instruction-cache compactness**—eliminating the 166-way giant jump table responsible for a `perf`-measured **29% front-end instruction-fetch stall** in the legacy pipeline—and **O(1) zero-`extra` hot-path decoding**, `RawOp(u8)` defines **106 top-level primary opcodes** (leaving 150 unassigned opcode slots for future language evolution). Cold single-operand reflection queries, type predicates, and specification memory operations are grouped via a 1-byte sub-opcode (`data = pack_sub(sub, operand)`), still consuming **0 `extra` words**.

The nine tables below account for **every single one of the 166 `ExprKind` variants** in `compiler/nir/src/program.rs:1518–2074` without omission.

#### Category A: Literals, Locals, Constants, and Frozen/Staged Values (18 legacy variants)

| `RawOp` Code & Name | Legacy `nir::ExprKind` | `data: u64` Layout | `extra: [u32]` Layout |
|---|---|---|---|
| `0x00 Unit` | `Unit` | `0` | None |
| `0x01 LitBool` | `Literal(Bool)` | `0` or `1` | None |
| `0x02 LitChar` | `Literal(Char)` | `ch as u32` | None |
| `0x03 LitF16` | `Literal(Float16)` | `bits as u64` | None |
| `0x04 LitBf16` | `Literal(BFloat16)` | `bits as u64` | None |
| `0x05 LitF32` | `Literal(Float32)` | `bits as u64` | None |
| `0x06 LitF64` | `Literal(Float64)` | `bits` (full 64-bit IEEE payload) | None |
| `0x07 LitI64` | `Literal(SignedInteger)` (when within `i64` range) | `v as u64` | None |
| `0x08 LitU64` | `Literal(UnsignedInteger)` (when within `u64` range) | `v` | None |
| `0x09 LitStr` | `Literal(String)` | `SymId.0 as u64` | None |
| `0x0A LitSym` | `Literal(Symbol)` | `SymId.0 as u64` | None |
| `0x0B LitTerm` | `Literal(SignedInteger \| UnsignedInteger > 64b \| BitVec \| Integer \| Float \| Description)` | `TermId.0 as u64` (already interned in `SemanticPool`) | None |
| `0x0C LitPendingNum` | `Literal(PendingInteger \| PendingFloat)` | `pack_sub((is_float << 1) \| negative, SymId.0)` | None |
| `0x0D Local` | `Local(LocalId)` | `LocalIdx.0 as u64` | None |
| `0x0E Function` | `Function(DeclarationId)` | `DeclId.0 as u64` | None |
| `0x0F TypeValue` | `TypeValue(Term)` | `pack2(core: TermId, env: RuntimeEnvId)` | None |
| `0x10 ComptimeValue` | `ComptimeValue(Term)` | `pack2(core: TermId, env: RuntimeEnvId)` | None |
| `0x11 StagedValue` | `StagedValue(Term)` | `pack2(core: TermId, env: RuntimeEnvId)` | None |

> **Encoding notes for Category A:**
> - `LitI64` and `LitU64` inline every machine integer literal up to 64 bits directly into `data: u64` without touching `SemanticPool`. The exact Flurry target type (`i8`, `i32`, `u16`, `usize`, etc.) is carried in `tys[id]`.
> - `LitTerm` handles literals exceeding 64 bits (`i128`, `u128`), arbitrary-precision `Integer`, exact decimal `Float`, `BitVec` constants, and structured `Description` payloads by referencing their canonical `TermId` in `SemanticPool`.
> - `TypeValue`, `ComptimeValue`, and `StagedValue` pack their full 8-byte `TypeRef { core, env }` directly into `data: u64`, preserving runtime-dependent environments without auxiliary allocations.

#### Category B: Optionals, Error Results, and Algebraic Effects (8 legacy variants)

| `RawOp` Code & Name | Legacy `nir::ExprKind` | `data: u64` Layout | `extra: [u32]` Layout |
|---|---|---|---|
| `0x12 OptionalPresent` | `OptionalPresent(e)` | `e: ExprId` | None |
| `0x13 OptionalAbsent` | `OptionalAbsent` | `0` (target `?T` in `tys[id]`) | None |
| `0x14 ErrorConvert` | `ErrorConvert { conversion, value }` | `pack_sub(conversion as u8, value)` (`0=Success, 1=Failure, 2=Embed, 3=Product`) | None |
| `0x15 EffectResume` | `EffectResume(e)` | `e: ExprId` | None |
| `0x16 EffectComputation` | `EffectComputation { effects, body }` | `pack2(body, extra_idx)` | `[eff_len, (op_decl, op_args_slice)...]` |
| `0x17 EffectRun` | `EffectRun { computation, slots }` | `pack2(computation, extra_idx)` | `[slots_len, slot_0..]` |
| `0x18 EffectRequest` | `EffectRequest { operation, abi, allowed_index, signature, arguments }` | `pack_flags24(abi as u8, allowed_idx, extra_idx)` | `[op_decl, op_args_slice, sig_core, sig_env, args_len, arg_0..]` |
| `0x19 EffectHandle` | `EffectHandle { computation, handlers, outer }` | `pack2(computation, extra_idx)` | `[handlers_len, outer_len, EffectHandlerEnc..., (outer_decl, outer_args_slice)...]` |

> **`EffectHandlerEnc` layout in `extra`:**
> `[op_decl, op_args_slice, abi_u8, fallback_u32_or_MAX, sig_core, sig_env, arms_len, (pat_id, guard_opt_expr, body_expr)...]`
>
> Here `abi_u8` distinguishes direct-passing inline handlers from delimited-continuation handlers, and `fallback_u32_or_MAX` holds either the fallback handler index or `u32::MAX` when all patterns must exhaustively match the requested operation payload.

#### Category C: Bindings, Assignment, Control Flow, Pattern Matching, and Calls (19 legacy variants)

| `RawOp` Code & Name | Legacy `nir::ExprKind` | `data: u64` Layout | `extra: [u32]` Layout |
|---|---|---|---|
| `0x1A Block` | `Block { statements, result }` | `pack2(result_opt, extra_idx)` | `[stmts_len, stmt_0..]` |
| `0x1B CallPrep` | `CallPreparation { statements, result }` | `pack2(result_opt, extra_idx)` | `[stmts_len, stmt_0..]` (preserves `TemporaryEnd` cleanup boundary) |
| `0x1C Let` | `Let { binding, value }` | `pack2(binding: LocalIdx, value: ExprId)` | None |
| `0x1D LetPattern` | `LetPattern { pattern, value, guard, otherwise }` | `pack2(pat_id, extra_idx)` | `[value_expr, guard_opt, otherwise_opt]` |
| `0x1E AssignLocal` | `Assign { place(fields=[]), value }` | `pack2(root: LocalIdx, value: ExprId)` | None (zero-`extra` fast path covering >90% of assignments) |
| `0x1F AssignPlace` | `Assign { place(fields=[..]), value }` | `pack2(value: ExprId, extra_idx)` | `[root_local, fields_len, (owner_decl_or_MAX_anon, field_idx)...]` |
| `0x20 If` | `If { condition, then_branch, else_branch }` | `pack2(cond: ExprId, extra_idx)` | `[then_expr, else_opt_expr]` |
| `0x21 Match` | `Match { value, arms }` | `pack2(value: ExprId, extra_idx)` | `[match_plan_idx_or_NONE, arms_len, (pat_id, guard_opt, body_expr)...]` |
| `0x22 Loop` | `Loop { identity, body }` | `pack2(label: LocalIdx, body: ExprId)` | None |
| `0x23 Break` | `Break(identity)` | `label: LocalIdx` | None |
| `0x24 Continue` | `Continue(identity)` | `label: LocalIdx` | None |
| `0x25 Return` | `Return(opt)` | `opt_expr` (`ExprId::NONE` = bare return) | None |
| `0x26 Discard` | `Discard(e)` | `e: ExprId` | None |
| `0x27 UnsafeScope` | `UnsafeScope(e)` | `e: ExprId` | None |
| `0x28 Call` | `Call { callee, arguments, parameter_bindings, env_arguments }` | `pack2(callee: ExprId, extra_idx)` | `[args_len, env_len, bind_len, CallArgEnc..., env_arg_0.., bind_local_0..]` |
| `0x29 CallSimple` | `Call` (fast path: `env=[]`, `bind=[]`, all positional non-default `Value` args) | `pack2(callee: ExprId, extra_idx)` | `[args_len, arg_expr_0..]` (only 4 B per argument!) |
| `0x2A Intrinsic` | `Intrinsic { tag, binding, inputs }` | `pack2(checked_op_or_MAX, extra_idx)` | `[family_decl, variant_u32, inputs_len, input_0..]` |
| `0x2B DynCast` | `DynCast(Box<DynCast>)` | `pack2(value_expr, extra_idx)` | `[iface_decl, iface_args_slice, subj_core, subj_env, by_ptr_u32, env_len, env_arg_0.., env_id_core_0..]` |
| `0x2C DynCall` | `DynCall(Box<DynCall>)` | `pack2(receiver_expr, extra_idx)` | `[iface_decl, iface_args_slice, member_decl, by_val_u32, args_len, bind_len, CallArgEnc..., bind_local_0..]` |

> **`CallArgEnc` layout in `extra` (8 B = 2 `u32` words):**
> - `word0 = (passing as u32 & 0x3) | ((is_default as u32) << 2) | ((parameter as u32) << 8)`
> - `word1 = value_expr.0`
>
> Splitting `Assign` into `AssignLocal`/`AssignPlace` and `Call` into `CallSimple`/`Call` eliminates `extra` indirections and per-argument metadata words on the overwhelming majority of ordinary statements and calls while retaining full generality for field-projected writes, default arguments, parameter-bound expressions, and `quote` runtime environment delivery.

#### Category D: Aggregate Construction, Field Projection, Closures, and Callable Instances (18 legacy variants)

| `RawOp` Code & Name | Legacy `nir::ExprKind` | `data: u64` Layout | `extra: [u32]` Layout |
|---|---|---|---|
| `0x2D Tuple` | `Tuple(items)` | `pack2(len, extra_idx)` | `[item_0..]` |
| `0x2E Array` | `Array(items)` | `pack2(len, extra_idx)` | `[item_0..]` |
| `0x2F TypeList` | `TypeList(items)` | `pack2(len, extra_idx)` | `[item_0..]` |
| `0x30 Record` | `Record { declaration, fields }` | `pack2(decl: DeclId, extra_idx)` | `[len, field_0..]` |
| `0x31 AnonRecord` | `AnonymousRecord { fields }` | `pack2(len, extra_idx)` | `[field_0..]` (field names stored in `tys[id]`) |
| `0x32 Object` | `Object { names, fields }` | `pack2(len, extra_idx)` | `[(opt_sym_id, field_expr)...]` |
| `0x33 VariantUnit` | `Variant { declaration, index, fields: [] }` | `pack2(decl: DeclId, index: u32)` | None (zero-`extra` fast path) |
| `0x34 Variant` | `Variant { declaration, index, fields }` | `pack2(decl: DeclId, extra_idx)` | `[index, len, field_0..]` |
| `0x35 Field` | `Field { value, declaration, index }` | `pack2(value: ExprId, field_idx: u32)` | None (`decl` verified in O(1) from `tys[value].core` nominal head; use `0x36` for anonymous override) |
| `0x36 AnonField` | `AnonymousField { value, name, index }` | `pack2(value: ExprId, field_idx: u32)` | None (field name retrieved in O(1) from `tys[value].core`'s `AnonRecord` slot) |
| `0x37 NamedField` | `NamedField { value, name }` | `pack2(value: ExprId, name: SymId)` | None |
| `0x38 Closure` | `Closure { parameters, captures, body }` | `pack2(body: ExprId, extra_idx)` | `[params_len, caps_len, param_local_0.., (cap_local, cap_ty_core, cap_ty_env, opt_init_expr)...]` |
| `0x39 FunctionInstance` | `FunctionInstance { declaration, arguments }` | `pack2(decl: DeclId, args: SliceId)` | None (arguments already interned in `SemanticPool`!) |
| `0x3A TraitMethod` | `TraitMethod { interface, member, subject, interface_arguments, method_arguments }` | `pack2(member: DeclId, extra_idx)` | `[iface_decl, iface_args_slice, method_args_slice, subj_core, subj_env]` |
| `0x3B AssociatedValue` | `AssociatedValue { interface, member, subject }` | `pack2(member: DeclId, extra_idx)` | `[iface_decl, iface_args_slice, subj_core, subj_env]` |
| `0x3C ComptimeFnInstance` | `ComptimeFunctionInstance { declaration, inputs: ClauseOperands }` | `pack2(decl: DeclId, extra_idx)` | `[stmts_len, args_len, obs_len, stmt_0.., arg_0.., (slot, term_id)...]` |
| `0x3D PlannedFnInstance` | `PlannedFunctionInstance { declaration, arguments, plan }` | `pack2(decl: DeclId, extra_idx)` | `[has_plan, NormalFormArgsEnc..., Option<NormalFormInputPlanEnc>]` |
| `0x3E BuildMetadata` | `BuildMetadata { owner, selector, entries }` | `pack2(selector: ExprId, extra_idx)` | `[owner_lo, owner_hi, len, (sym_id, id_lo, id_hi, opt_term_id)...]` |

#### Category E: Scalar Arithmetic, Comparison, Logic, and Bit-Vector Operations (36 legacy variants)

| `RawOp` Code & Name | Legacy `nir::ExprKind` | `data: u64` Layout | `extra: [u32]` Layout |
|---|---|---|---|
| `0x3F IntNeg` | `IntegerNegate(e)` | `e: ExprId` | None |
| `0x40..0x4A Int*` (11 ops) | `IntegerBinary { op, left, right }` (`Add, Sub, Mul, DivTrunc, RemTrunc, Eq, Ne, Lt, Le, Gt, Ge`) | `pack2(left, right)` | None |
| `0x4B FloatNeg` | `FloatNegate(e)` | `e: ExprId` | None |
| `0x4C..0x50 Float*` (5 ops) | `FloatBinary { op, left, right }` (`Add, Sub, Mul, Div, Rem`) | `pack2(left, right)` | None |
| `0x51 ScalarEq` | `ScalarEqual(l, r)` | `pack2(l, r)` | None |
| `0x52 TemplateEq` | `TemplateEqual(l, r)` | `pack2(l, r)` | None |
| `0x53 ScalarLe` | `ScalarLessEqual(l, r)` | `pack2(l, r)` | None |
| `0x54 ScalarLt` | `ScalarLess(l, r)` | `pack2(l, r)` | None |
| `0x55 ScalarGt` | `ScalarGreater(l, r)` | `pack2(l, r)` | None |
| `0x56 ScalarGe` | `ScalarGreaterEqual(l, r)` | `pack2(l, r)` | None |
| `0x57 BitEq` | `BitEqual(l, r)` | `pack2(l, r)` | None |
| `0x58 Not` | `Not(e)` | `e: ExprId` | None |
| `0x59 And` | `And(l, r)` | `pack2(l, r)` | None |
| `0x5A Or` | `Or(l, r)` | `pack2(l, r)` | None |
| `0x5B UnaryConv` | `BitConvert`, `NewtypeConvert`, `Snapshot`, `TakeBits`, `IntegerRepresentation`, `TryIntegerConvert`, `PrimitiveConvert`, `ComptimeIntegerConvert`, `ComptimeFloatConvert` (9 variants) | `pack_sub(UnaryConvOp as u8, operand)` | None |
| `0x5C BitIndex` | `BitIndex(val, idx)` | `pack2(val, idx)` | None |
| `0x5D BitConcat` | `BitConcat(l, r)` | `pack2(l, r)` | None |
| `0x5E BitSlice` | `BitSlice { value, start, end }` | `pack2(value, (start as u32) \| ((end as u32) << 16))` (use `0x5F` if `start` or `end >= 65536`) | None |
| `0x5F BitSliceWide` | `BitSlice` (`start/end >= 65536`) | `pack2(value, extra_idx)` | `[start, end]` |
| `0x60 BitWindow` | `BitWindow { value, start, end }` | `pack2(value, extra_idx)` | `[start, end]` |
| `0x61 BitAssign` | `BitAssign { place, storage_type, start, end, value }` | `pack2(value, extra_idx)` | `[storage_core, storage_env, start, end, root_local, fields_len, PlaceFields...]` |
| `0x62 BitUpdate` | `BitUpdate { place, storage_type, selections, value }` | `pack2(value, extra_idx)` | `[storage_core, storage_env, root_local, fields_len, sel_len, PlaceFields..., BitSelEnc...]` |
| `0x63 BitWritePtr` | `BitWritePointer { pointer, selections, value }` | `pack2(pointer, extra_idx)` | `[value, sel_len, BitSelEnc...]` |

> **`BitSelEnc` layout in `extra` (covering all 3 `BitSelection` kinds):**
> - `0 => [0, start, end]` (`Static`)
> - `1 => [1, index_expr]` (`Index`)
> - `2 => [2, start_expr, end_expr, width]` (`Window`)

#### Category F: Runtime Pointer Operations (7 legacy variants — **Runtime-only; unconditionally rejected by Comptime VM**)

| `RawOp` Code & Name | Legacy `nir::ExprKind` | `data: u64` Layout | `extra: [u32]` Layout |
|---|---|---|---|
| `0x64 AddressOf` | `AddressOf(e)` | `e: ExprId` | None |
| `0x65 ConstAddress` | `ConstAddress { declaration, value }` | `pack2(decl: DeclId, value: ExprId)` | None |
| `0x66 StaticAddress` | `StaticAddress(decl)` | `decl: DeclId` | None |
| `0x67 ReadPtr` | `ReadPointer(e)` | `e: ExprId` | None |
| `0x68 WritePtr` | `WritePointer { pointer, value }` | `pack2(ptr, value)` | None |
| `0x69 PtrField` | `PointerField { pointer, declaration, index }` | `pack2(ptr, field_idx)` | None (`decl` verified in O(1) from pointee type) |
| `0x6A PtrAnonField` | `PointerAnonymousField { pointer, name, index }` | `pack2(ptr, field_idx)` | None |

> **Phase boundary enforcement:** Flurry comptime has **no pointers** ([AGENTS.md](../../../AGENTS.md) §5). All pointer operations (`0x64 AddressOf`, `0x67 ReadPtr`, `0x68 WritePtr`, `0x69 PtrField`, `0x6A PtrAnonField`, and `0x63 BitWritePtr`) are strictly runtime operations; `ComptimeVm v2` lowers them to `RejectPtr` and triggers `VmError::PhaseMismatch` across all three execution tiers. (`ConstAddress` and `StaticAddress` exist for runtime address materialization of constants/statics and are equally disallowed from producing pointer values in comptime.)

#### Category G: Type Constructors, Normal-Form Applications, and Phase Inlining (13 legacy variants — **Zero special-casing for `Tuple` or `meta.List`**)

| `RawOp` Code & Name | Legacy `nir::ExprKind` | `data: u64` Layout | `extra: [u32]` Layout |
|---|---|---|---|
| `0x6B TypeUnary` | `OptionalType`, `PointerType`, `BitVecType` (3 variants) | `pack_sub(TypeUnaryOp as u8, operand)` | None |
| `0x6C TraitObjectType` | `TraitObjectType { interface, arguments }` | `pack2(iface: DeclId, extra_idx)` | `[len, arg_0..]` |
| `0x6D ClosureType` | `ClosureType { environment, signature }` | `pack2(sig: ExprId, extra_idx)` | `[env_len, env_0..]` |
| `0x6E FunctionType` | `FunctionType { comptime, comptime_parameters, parameters }` | `pack_flags24(comptime as u8, params_len, extra_idx)` | `[comptime_param_bitset_words..., param_expr_0..]` |
| `0x6F FunctionResultType` | `FunctionResultType { signature, result }` | `pack2(sig, result)` | None |
| `0x70 NominalType` | `NominalType { declaration, preparations, bindings, order, arguments }` | `pack2(decl: DeclId, extra_idx)` | `[flags, prep_len, bind_len, ord_len, args_len, PrepEnc..., bind_0.., ord_0.., NFArgEnc...]` |
| `0x71 WithTypeInputs` | `WithTypeInputs { projections, preparations, parameters, arguments, body }` | `pack2(body: ExprId, extra_idx)` | `[proj_len, prep_len, params_len, args_len, ProjEnc..., PrepEnc..., param_decl_0.., NFArgEnc...]` |
| `0x72 CheckTypeAlias` | `CheckTypeAlias { declaration, preparations, bindings, order, arguments, body }` | `pack2(decl: DeclId, extra_idx)` | `[body_opt, flags, prep_len, bind_len, ord_len, args_len, PrepEnc..., bind_0.., ord_0.., NFArgEnc...]` |
| `0x73 NormalFormType` | `NormalFormType { head, arguments, plan }` | `pack2(head: DeclId, extra_idx)` | `[has_plan, args_len, NFArgEnc..., Option<NFPlanEnc>]` |
| `0x74 ApplyNormalForm` | `ApplyNormalForm { callee, input_ids, arguments, plan }` | `pack2(callee: ExprId, extra_idx)` | `[has_plan, inputs_len, args_len, input_decl_0.., NFArgEnc..., Option<NFPlanEnc>]` |
| `0x75 TypeEqual` | `TypeEqual(l, r)` | `pack2(l, r)` | None |

> **`NFArgEnc` layout in `extra` (flat encoding of all 8 `NormalFormArgument` variants):**
> - `0 => [0, expr_id]` (`Value`)
> - `1 => [1, expr_id]` (`ListSpread`)
> - `2 => [2, span_start, span_end, lit_tag, lit_payload]` (`Literal(ContextualLiteral)`: `Null` / `Unit` / `Symbol(SymId)` / `Integer(neg, SymId)` / `Float(neg, SymId)`)
> - `3 => [3, span_start, span_end, len, child_offsets...]` (`List`)
> - `4 => [4, span_start, span_end, len, child_offsets...]` (`Tuple`)
> - `5 => [5, span_start, span_end, cond_expr, then_off, else_off]` (`If`)
> - `6 => [6, span_start, span_end, stmts_len, stmt_0.., opt_tail_off]` (`Block`)
> - `7 => [7, span_start, span_end, val_expr, arms_len, (pat_id, guard_opt, body_off)...]` (`Match`)
>
> **Generic normal-form discipline:** In compliance with [AGENTS.md](../../../AGENTS.md) §5, neither `BodyIr` nor `ComptimeVm v2` defines any dedicated opcode, parameter slot, or special-cased lowering rule for `Tuple` or `meta.List<Type>`. `Tuple` is bound via `pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;` and flows through the exact same `NormalFormType` / `ApplyNormalForm` / `NFArgEnc` machinery available to every user-defined normal form.

#### Worked Encoding Notes: Algebraic Effects (`0x18`/`0x19`) and Opaque Normal Forms (`0x73`/`0x74`)

1. **Algebraic Effect Invocation and Handling (`EffectRequest` + `EffectHandle`)**:
   Consider a Flurry effect operation invoked with `#` and handled via `expr# { ... }`:

```flurry
effect emit_log(code: u32) -> bool;

fn check_status(status: u32) -> #emit_log u32 {
    if emit_log(status)# {
        status
    } else {
        0
    }
}

fn run_checked(status: u32) -> u32 {
    check_status(status)# {
        emit_log(code) => resume (code == 0),
    }
}
```

   - In `check_status`, `emit_log(status)#` emits a single `0x18 EffectRequest` node whose `data` packs `(abi, allowed_index, extra_idx)` via `pack_flags24`, while `extra` holds `[op_decl(emit_log), op_args_slice(EMPTY), sig_core, sig_env, 1, arg_expr(status)]`.
   - In `run_checked`, the handler expression emits `0x19 EffectHandle` pointing to the `check_status(status)` computation and a flat `EffectHandlerEnc` record in `extra` containing `emit_log`'s `DeclId`, ABI tag (direct-passing vs delimited continuation), arm pattern `PatId` binding `code`, and arm body containing `0x15 EffectResume` applied to `code == 0`. No `Vec<EffectHandler>` heap allocation ever occurs per node.

2. **Normal-Form Opacity and Generic `Tuple` Instantiation (`0x73 NormalFormType`)**:

```flurry
-- User-defined normal-form head: Identity<u32> NEVER unfolds to u32.
pure comptime fn Identity<T: Type> -> Type {
    T
}

-- Passing an already-constructed type list directly via named argument assignment
-- uses the exact same `0x73 NormalFormType` + `NFArgEnc` path as any user normal form.
pure comptime fn wrap_pair(Es: meta.List<Type>) -> Type {
    Tuple<.Es = Es>
}
```

   - `Identity<u32>` encodes as `0x73 NormalFormType` with `head = DeclId(Identity)` and `extra = [has_plan=0, args_len=1, 0 (Value), expr(TypeValue(u32))]`. Evaluating it in `ComptimeVm v2` produces an interned `TermId` headed by `DeclId(Identity)`, so `TypeEqual(Identity<u32>, u32)` evaluates strictly to `false` (`TAG_FALSE = 0x19`).
   - `Tuple<.Es = Es>` encodes identically as `0x73 NormalFormType` with `head = DeclId(Tuple)` and `extra = [has_plan=1, args_len=1, 0 (Value), expr(Local(Es)), NFPlanEnc(named .Es)]`—using zero special opcodes and zero spread-recollect overhead.

#### Category H: Reflection, Diagnostics, Compile-Time Construction, and List/Object/Text Operations (46 legacy variants)

| `RawOp` Code & Name | Legacy `nir::ExprKind` | `data: u64` Layout | `extra: [u32]` Layout |
|---|---|---|---|
| `0x76 ReflectUnary` | All 26 1-operand reflection / metadata queries: `ListLength`, `TupleLen`, `TupleElem`, `BoundedStackBytes`, `NewtypeRepresentation`, `DefinitionAttributes`, `StructFieldTypes`, `StructFieldNames`, `RecordFieldTypes`, `RecordFieldNames`, `ReflectCallable`, `TypeId`, `TypeName`, `EnumVariantIndex`, `StructFieldSpans`, `StructFieldAttributes`, `RecordFieldSpans`, `DeclarationSpan`, `EnumVariantSpans`, `EnumVariantAttributes`, `EnumVariantFieldSpans`, `ComptimeEnumVariantIndex`, `ComptimeEnumVariantFieldValues`, `TypeNotSized`, `SymbolName`, `EnumName` | `pack_sub(ReflectUnaryOp as u8, operand: ExprId)` | None |
| `0x77 ImplicitQuery` | `ImplicitQuery { kind, operand }` | `pack_sub(kind as u8, operand)` | None |
| `0x78 EnumStructure` | `EnumStructure { subject, query }` | `pack_sub(query_u8, subject)` | None |
| `0x79 TypeKind` | `TypeKind { kind, operand }` | `pack_sub(kind as u8, operand)` | None |
| `0x7A TypeQualified` | `TypeQualified { qualifier, operand }` | `pack_sub(qualifier as u8, operand)` | None |
| `0x7B TypeLayout` | `TypeLayout { query, operand }` | `pack_sub(query as u8, operand)` | None |
| `0x7C ObjectEdit` | `ObjectEdit { subject, operation }` | `pack_sub(operation as u8, subject)` | None |
| `0x7D ObjectQuery` | `ObjectQuery { subject, query }` | `pack_sub(query as u8, subject)` | None |
| `0x7E TextQuery` | `TextQuery { subject, query }` | `pack_sub(query as u8, subject)` | None |
| `0x7F TypeListIndex` | `TypeListIndex(list, idx)` | `pack2(list, idx)` | None |
| `0x80 ListConcat` | `ListConcat(l, r)` | `pack2(l, r)` | None |
| `0x82 TypeHasField` | `TypeHasField { subject, field }` | `pack2(subject, field)` | None |
| `0x83 TypeFieldType` | `TypeFieldType { subject, field }` | `pack2(subject, field)` | None |
| `0x84 StructFieldType` | `StructFieldType { subject, field }` | `pack2(subject, field)` | None |
| `0x85 FieldPtr` | `FieldPtr { pointer, field }` | `pack2(pointer, field)` | None |
| `0x86 FieldValue` | `FieldValue { value, field }` | `pack2(value, field)` | None |
| `0x87 ConstructStruct` | `ConstructStruct { fields }` | `fields: ExprId` | None |
| `0x88 ConstructEnum` | `ConstructEnum { variant, fields }` | `pack2(variant, fields)` | None |
| `0x89 VariantFieldType` | `VariantFieldType { subject, variant, field }` | `pack2(subject, extra_idx)` | `[variant, field]` |
| `0x8A ComptimeFieldEntry` | `ComptimeFieldEntry { value, field, ty }` | `pack2(value, extra_idx)` | `[field, ty]` |
| `0x8B EnumVariantFieldPtr` | `EnumVariantFieldPtr { pointer, variant, field }` | `pack2(pointer, extra_idx)` | `[variant, field]` |
| `0x8C CompileError` | `CompileError(msg)` | `msg: ExprId` | None |
| `0x8D EmitDiagnostic` | `EmitDiagnostic(pkt)` | `pkt: ExprId` | None |
| `0x8E BuildNominal` | `BuildStruct(p)`, `BuildNewtype(p)`, `BuildEnum(p)` (3 variants) | `pack_sub(kind: u8, packet: ExprId)` (`0=Struct, 1=Newtype, 2=Enum`) | None |
| `0x8F PublishLocalDef` | `PublishLocalDef { template, captures }` | `pack2(template: DeclId, extra_idx)` | `[len, (local_idx, expr_id)...]` |

> *(Opcode `0x81` is intentionally left unassigned/reserved in the Category H range.)*

#### Category I: Verification Predicates, Specification Memory Views/Effects, and CMTT Splice Boundaries (14 legacy variants + 2 first-class CMTT ops)

| `RawOp` Code & Name | Legacy `nir::ExprKind` | `data: u64` Layout | `extra: [u32]` Layout |
|---|---|---|---|
| `0x90 Predicate` | `RequirePredicate`, `EnsurePredicate`, `CheckPredicate` (3 variants) | `pack_sub((pred_kind << 3) \| opt_role, cond_expr)` (carries `PredicateRole` inline, eliminating global `BTreeMap<SourceRange, PredicateRole>`!) | None |
| `0x91 MemSpecNullary` | `MemoryViewRoot(root)`, `MemoryViewEmpty` (2 variants) | `pack_sub(is_empty: u8, root_kind as u8)` | None |
| `0x92 MemSpecUnary` | `MemoryCellView`, `MemoryStrView`, `MemoryAddrPtr` (3 variants) | `pack_sub(sub: u8, operand: ExprId)` | None |
| `0x93 MemRefCellView` | `MemoryRefCellView { target, range }` | `pack2(target, range_opt)` | None |
| `0x94 MemViewUnion` | `MemoryViewUnion(views)` | `pack2(len, extra_idx)` | `[view_0..]` |
| `0x95 MemEffectAtomic` | `MemoryEffectAtomic { kind, view, target }` | `pack_sub(kind as u8, extra_idx)` | `[view_opt, target_opt]` |
| `0x96 MemEffectJoin` | `MemoryEffectJoin(l, r)` | `pack2(l, r)` | None |
| `0x97 MemSeparated` | `MemorySeparated(l, r)` | `pack2(l, r)` | None |
| `0x98 AssertReachability` | `AssertReachability { value, targets }` | `pack2(value, extra_idx)` | `[len, target_0..]` |
| `0x99 QuoteExpr` | *(First-class CMTT representation replacing scattered `code_values`)* | `pack2(fragment_idx: u32, extra_idx)` | `[ports_len, (port_sym, default_opt_local)...]` |
| `0x9A SpliceExpr` | *(CMTT template expansion boundary; count is 0 in runtime `BodyIr` after expansion)* | `pack2(code_expr: ExprId, extra_idx)` | `[ports_len, (port_sym, actual_local)...]` |

> **Completeness Verification:**
> `18 + 8 + 19 + 18 + 36 + 7 + 13 + 46 + 14` accounts for **all 166 legacy `ExprKind` variants** (note that several high-frequency legacy variants split into zero-`extra` fast paths such as `AssignLocal`/`AssignPlace`, `CallSimple`/`Call`, `VariantUnit`/`Variant`, `BitSlice`/`BitSliceWide`, and `Lit*`, occupying a dense subset of `0x00..=0x9A` = **155** contiguous code points—with ~110 primary dispatch arms after grouping and ~145 `u8` slots reserved for future expansion).

#### Worked Example: Encoding a Flurry Function into Flat SoA `BodyIr`

Consider an idiomatic Flurry function that computes a saturating increment inside a simple branch:

```flurry
fn bump_capped(x: u32, limit: u32) -> u32 {
    if x < limit {
        x + 1
    } else {
        limit
    }
}
```

In the legacy `nir::Expr` heap tree, this 8-node function allocates an `If` node containing three boxed sub-trees (`IntegerBinary(Lt)`, `IntegerBinary(Add)`, `Local`), each carrying an inline 56-byte `Term`, inline 8-byte `SourceRange`, and 104-byte `ExprKind`—totalling `~2.7 KB` across separate heap allocations.

In flat SoA `BodyIr`, the entire function is encoded in a single contiguous post-order pass with `tys.envs` left empty (no runtime-dependent types -> `4 B/node`):

| `ExprId` | `ops[id]` (`1 B`) | `data[id]` (`8 B`) | `tys.cores[id]` (`4 B`) | `extra` slice |
|---:|---|---|---|---|
| `0` | `0x0D Local` | `LocalIdx(0)` (`x`) | `TermId::TY_U32` | — |
| `1` | `0x0D Local` | `LocalIdx(1)` (`limit`) | `TermId::TY_U32` | — |
| `2` | `0x47 IntLt` | `pack2(0, 1)` | `TermId::TY_BOOL` | — |
| `3` | `0x0D Local` | `LocalIdx(0)` (`x`) | `TermId::TY_U32` | — |
| `4` | `0x08 LitU64` | `1` | `TermId::TY_U32` | — |
| `5` | `0x40 IntAdd` | `pack2(3, 4)` | `TermId::TY_U32` | — |
| `6` | `0x0D Local` | `LocalIdx(1)` (`limit`) | `TermId::TY_U32` | — |
| `7` | `0x20 If` | `pack2(2, ExtraIdx(0))` | `TermId::TY_U32` | `extra[0..2] = [5, 6]` |

Total hot working set for the entire function body:
- `ops`: `8 B`
- `data`: `64 B`
- `tys.cores`: `32 B` (`tys.envs`: `0 B`)
- `extra`: `8 B`
- **Combined hot working set: `112 bytes`**—fitting inside **two 64-byte L1d cache lines** with zero heap fragmentation and zero pointer chasing.

---

### 2.5 Complete Lossless Encoding Table for All 20 `Pattern` Variants (`PatternStore`)

Every pattern across `match`/`when` arms, `let` destructuring (`LetPattern`), algebraic effect handlers (`EffectHandle`), and normal-form match arguments (`NFArgEnc` tag 7) is stored inside the owning `BodyIr`'s flat `PatternStore` (`1 B` `RawPatOp` + `8 B` `data` + shared `extra: Vec<u32>`).

| `RawPatOp` | Legacy `nir::Pattern` | `pat_data: u64` Layout | `pat_extra: [u32]` Layout |
|---|---|---|---|
| `0x00 Wild` | `Wild` | `0` | None |
| `0x01 Unit` | `Unit` | `0` | None |
| `0x02 OptionalAbsent` | `OptionalAbsent` | `0` | None |
| `0x03 OptionalPresent` | `OptionalPresent(inner)` | `inner: PatId` | None |
| `0x04 Binding` | `Binding { binding, inner }` | `pack2(local: LocalIdx, inner: PatId)` | None |
| `0x05 Observe` | `Observe { binding, inner }` | `pack2(local: LocalIdx, inner: PatId)` | None |
| `0x06 ErrorResult` | `ErrorResult { label, inner }` | `pack2(inner: PatId, opt_label: TermId)` (`TermId::NONE` = success branch) | None |
| `0x07 LitInline` | `Literal(Bool \| Char \| F16 \| Bf16 \| F32 \| I32 \| U32)` | `pack_sub(lit_tag, val32)` | None |
| `0x08 LitTerm` | `Literal(all remaining widths / String / Symbol / BitVec / BigInt / Decimal / Description)` | `TermId.0 as u64` | None |
| `0x09 LitPending` | `Literal(PendingInteger \| PendingFloat)` | `pack_sub((is_float << 1) \| neg, SymId.0)` | None |
| `0x0A VariantUnit` | `Variant { declaration, index, fields: [] }` | `pack2(decl: DeclId, index: u32)` | None |
| `0x0B Variant` | `Variant { declaration, index, fields }` | `pack2(decl: DeclId, extra_idx)` | `[index, len, field_pat_0..]` |
| `0x0C Record` | `Record { declaration, fields }` | `pack2(decl: DeclId, extra_idx)` | `[len, field_pat_0..]` |
| `0x0D AnonRecord` | `AnonymousRecord { names, fields }` | `pack2(len, extra_idx)` | `[(sym_id, field_pat)...]` |
| `0x0E Tuple` | `Tuple(fields)` | `pack2(len, extra_idx)` | `[field_pat_0..]` |
| `0x0F TypeTuple` | `TypeTuple(fields)` | `pack2(len, extra_idx)` | `[field_pat_0..]` |
| `0x10 NominalType` | `NominalType { declaration, fields }` | `pack2(decl: DeclId, extra_idx)` | `[len, field_pat_0..]` |
| `0x11 NormalForm` | `NormalForm { head, arguments }` | `pack2(head: DeclId, extra_idx)` | `[len, arg_pat_0..]` |
| `0x12 Or` | `Or(patterns)` | `pack2(len, extra_idx)` | `[pat_0..]` |
| `0x13 Guard` | `Guard { pattern, condition }` | `pack2(pattern: PatId, cond: ExprId)` | None |
| `0x14 Then` | `Then { first, value, next }` | `pack2(first: PatId, extra_idx)` | `[value: ExprId, next: PatId]` |
| `0x15 Remap` | `Remap { pattern, bindings }` | `pack2(pattern: PatId, extra_idx)` | `[len, (from_local, to_local)...]` |
| `0x16 CodeEvidence` | `CodeEvidence { outputs }` | `pack2(len, extra_idx)` | `[(local, ty_core, ty_env)...]` |

#### Pattern Matching and `CompactMatchPlan` Invariants

1. **Zero package-level match-plan lookup**: Every `Op::Match` stores its `MatchPlanIdx` directly in `extra[0]` (or `MatchPlanIdx::NONE` if the match is deferred to a comptime/type-level fallback). Downstream passes (`FnVerify`, `ComptimeBc` lowering, and `Iir` lowering) read `body.match_plans[plan_idx]` in O(1) without hashing a `MatchPlanKey` or touching a global `BTreeMap`.
2. **Or-pattern binding consistency**: When Flurry matches an `or` alternative such as `ErrKind.Timeout or ErrKind.Reset => ...`, `0x12 Or` and `0x15 Remap` ensure that every branch binds the exact same set of `LocalIdx` slots with identical `TypeRef`s, enabling `CompactMatchPlan` to emit a single shared leaf jump target.
3. **Pattern views (`list_views`, `case_views`)**: Custom pattern-view protocol hooks (implemented via single-trait two-phase protocols with `^attrs.comptime_phase`) resolve their view call targets during elaboration and store compact `DeclId`/`TermId` descriptors inside `CompactMatchPlan.list_views` and `CompactMatchPlan.case_views`. Both `ComptimeVm` and `Iir` consume the exact same compiled decision DAG.

---

### 2.6 Lisp-Style S-Expression `Display` Contract ([AGENTS.md](../../../AGENTS.md) §5)

Per the architectural mandate in [AGENTS.md](../../../AGENTS.md) §5, every IR layer in Flurry must provide a deterministic, balanced-parenthesis Lisp-style S-expression printer for golden tests, diffing, and debugging. Because `BodyIr` holds zero string buffers or global table pointers, formatting is provided through a borrowed adapter pairing `&BodyIr` with `&Fcu`:

```rust
/// Read-only formatting adapter pairing BodyIr with its owning Fcu;
/// BodyIr itself holds no strings or global table pointers.
pub struct BodyIrDisplay<'a> {
    pub body: &'a BodyIr,
    pub fcu: &'a Fcu,
}

impl fmt::Display for BodyIrDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Emits a deterministic balanced-parenthesis S-expression:
        // (body-ir (decl <pkg>.<path>) (phase runtime) (safety safe) (boundary public)
        //   (locals (local 0 "x" i32) ...)
        //   (env-params ...)
        //   (contracts ...)
        //   (root (block (let %1 (int-add %0 1i32)) %1)))
        ...
    }
}
```

**Determinism and escaping rules:**
- **Uniform string and symbol escaping**: All string literals and `SymId` names pass through one shared escaping helper that wraps text in double quotes (`"..."`) and escapes `\"`, `\\`, `\n`, `\r`, `\t`, and non-printable bytes as `\xNN`.
- **Dense ascending traversal**: `locals`, `env_params`, `runtime_deliveries`, `contracts`, `match_plans`, and every `extra` slice are traversed strictly in ascending dense index order (`0..len`). No `HashMap` or `HashSet` iteration ever enters the printer.
- **Cross-thread byte identity**: Running `luna check --threads=1` and `luna check --threads=N` (cold or incremental) MUST produce byte-for-byte identical `BodyIrDisplay` output for every `AnalUnit`.

**Concrete S-expression output example** (for `bump_capped` above):

```lisp
(body-ir (decl demo.bump_capped) (phase runtime) (safety safe) (boundary public)
  (locals
    (local 0 "x" u32 (flags param))
    (local 1 "limit" u32 (flags param)))
  (env-params)
  (contracts)
  (root
    (if (int-lt %0 %1 : bool)
      (int-add %0 1u32 : u32)
      %1
      : u32)))
```

---

### 2.7 Exact Per-Node Byte Budget and Streaming Lifetime

#### 2.7.1 Per-Node Memory Comparison

| Storage Component | Legacy `nir::Expr` (Recursive Heap Tree) | New `BodyIr` (Standard `TypeRef` Column) | New `BodyIr` (Empty `ty_envs` Omitted, >95% of Functions) |
|---|---:|---:|---:|
| Opcode tag + fixed payload | `~104 B` (largest `ExprKind` variant + alignment padding) | `1 B` (`RawOp`) + `8 B` (`data`) = **`9 B`** | **`9 B`** |
| Node type | `56 B` (`Term`) + amortized heap children `~45 B` | `8 B` (`TypeRef`) | **`4 B`** (`TermId`) |
| Variable operands (`extra`) | `Box`/`Vec` header `24 B` + amortized heap chunk `~48 B` | Amortized `1.25 × u32` = **`5 B`** | **`5 B`** |
| Allocator metadata + fragmentation | Amortized `~24 B` (glibc `malloc` 16 B chunk alignment) | `~0.1 B` (single contiguous `Vec` allocation) | `~0.1 B` |
| **Hot working set subtotal / node** | **`~301 B/node`** | **`~22.1 B/node`** (**-13.6x**) | **`~18.1 B/node`** (**-16.6x**) |
| Cold `SourceRange` side table | Inline `8 B` (pollutes hot cache lines) | Separate cold array `8 B/node` (0 hot cache-line cost) | Separate cold array `8 B/node` |
| **Cold + hot total / node** | **`~309 B/node`** | **`~30.1 B/node`** (**-10.3x**) | **`~26.1 B/node`** (**-11.8x**) |

On `complex/flurry` (including sysroot, `json_kit`, `simd`, and application code—approximately **1.2 million** expression nodes across the entire build graph):
- **Legacy whole-program resident `nir::Package`**: A single full tree occupies `~370 MB`. Multiplying across 19 full/partial clones plus 24,228 transient mini-packages pushed peak RSS beyond **8.06 GB**.
- **New `BodyIr`**: Even if all 1.2 million nodes were resident simultaneously, they would consume only `~31 MB` (`~22 MB` hot + `~9.6 MB` cold)—and under the streaming lifecycle below, the vast majority of `BodyIr` instances are never resident simultaneously at all.

#### 2.7.2 Streaming Lifecycle (`luna check` vs `luna build` / `luna test`)

1. **`luna check` mode — Zero-Resident `BodyIr`**:

```text
UnitElab::elaborate_fn_body(unit)
    │  (constructs BodyIr inside thread-local BumpArena / Vecs)
    ▼
FnVerify::verify_body(&fcu, &mut pt, &body_ir)
    │  (reads callee FnVerificationSummary in place; single pass for moves/copy/cleanup/purity/effects)
    ▼
Fcu::publish_fn_summary(unit, FnVerificationSummary)   // ~64–128 B compact verification certificate
    │
    ▼
drop(body_ir)   // Immediately reclaims memory! Only comptime fn / quote templates cache on demand in Fcu
```

   - Under `luna check`, the peak number of simultaneously live `BodyIr` instances equals the active worker thread count `T` (for example, 16 cores × `~20 KB` average function body = **`< 500 KB`** total). Runtime `BodyIr` is effectively erased from steady-state RSS.
   - Only functions invoked at compile time (`comptime fn`, `pure comptime fn`, `normal form`, or `quote` templates) retain their `Arc<BodyIr>` (and lazily compiled `Arc<ComptimeBc>`) in the `Fcu` cache for cross-thread reuse.

2. **`luna build` / `luna test` mode — Zig `air_bytes`-Style Bounded In-Flight Byte Budget**:
   Drawing on the `air_bytes` flow-control pattern used in Zig's `Compilation.zig`, `Fcu` maintains an atomic in-flight byte budget that caps unconsumed `BodyIr` memory regardless of project size:

```rust
pub struct BodyIrBudget {
    /// Total heap bytes of BodyIr instances not yet consumed and dropped by IIR/LLVM lowering.
    in_flight_bytes: AtomicUsize,
    /// Default ceiling: 64 MiB (configurable via LUNA_BODY_IR_BUDGET_MB).
    max_bytes: usize,
    notify: Condvar,
    gate: Mutex<()>,
}
```

   - **Producer admission**: After `FnBody` elaboration and `FnVerify` succeed, if the `AnalUnit` is reachable from the build's code-generation roots, the worker pushes `Arc<BodyIr>` into the module/CGU-sharded `CodegenQueue` and atomically adds `in_flight_bytes += body.heap_bytes()`.
   - **Deadlock-free work-stealing backpressure**: Whenever `in_flight_bytes >= max_bytes`, front-end worker threads do **not** block waiting for dedicated backend threads (which could starve or stall when all workers are elaborating). Instead, the worker immediately **steals a task from `CodegenQueue`** (`BodyIr -> Iir -> LLVM IR`), drops the `BodyIr` upon completion, decrements `in_flight_bytes -= bytes`, and wakes any parked waiter via `notify`.
   - **Result**: Whether a repository contains 10,000 lines or 1,000,000 lines, in-flight `BodyIr` RSS during `luna build` is strictly bounded to **`<= 64 MiB`**.

---

## 3. `ComptimeVm v2` Architecture (64-Bit `ComptimeVal` + Reclaimable `ComptimeArena` + 32-Bit `ComptimeBc` + Zero-LLVM W^X OSR JIT)

`ComptimeVm v2` executes directly over `Fcu`, `SemanticPool`, `PerThread<'fcu>`, and `BodyIr`. Its core runtime representation adapts the battle-tested 64-bit `TaggedValue`, fixed-width 32-bit `NSBC` register bytecode, and lightweight zero-LLVM W^X `x86_64` Baseline/Loop-OSR JIT architecture from Flurry's sister language Nessa (`/home/fin/nessa2/`), specialized specifically for Flurry's **compile-time purity rules, strict prohibition of comptime pointers, Normalization Continuation suspend/resume protocol, incremental `DepGraph` completeness, and zero `SemanticPool` pollution invariant**.

### 3.1 Eliminating `prepare_required_root`, Mini `nir::Package`, and `SemanticPool` Pollution

The table below summarizes how `ComptimeVm v2` replaces every legacy bottleneck and v1 prototype limitation with an O(1), zero-pollution mechanism:

| Legacy / v1 Prototype Bottleneck | Legacy Cost / Limitation | `ComptimeVm v2` Final Architecture |
|---|---|---|
| `Checker::prepare_required_root_or_cached` + 24,228× mini `nir::Package` | 8.8 CPU-s + multi-GB transient heap allocations | **Deleted completely**: evaluate directly over the active `UnitElab` micro-`BodyIr` or a borrowed `&BodyIr` from `pt.ensure_comptime_body(decl)` |
| `Storage(Arc<Mutex<Value>>, Arc<Mutex<Responsibility>>)` | Two `Arc<Mutex>` heap blocks + 96 B recursive `Value` per local | **Deleted completely**: evaluation-private `ComptimeSlots` (flat lock-free `Vec<SlotCell>`) + 64-bit `Copy` `ComptimeVal` |
| v1 `intern_term` on every intermediate scalar/loop value | Hot loops permanently leak millions of dead intermediate ints/lists/strings into the append-only `SemanticPool` | **Evaluation-local `ComptimeArena` + boundary interning**: **0 writes** to `SemanticPool` inside loops; only boundary crossings invoke `freeze_to_term`, followed by O(1) `ComptimeArena::reset()` |
| v1 bytecode `EVAL_EXPR_NODE` tree fallback | `match`, closures, field writes, and loops constantly drop back into recursive tree interpretation, defeating pipelining and JIT compilation | **Complete 32-bit `ComptimeBc` register bytecode**: 100% of `BodyIr` (including `CompactMatchPlan` decision DAGs, closures, `SlotRef`, `HostObserve`, `Safepoint`) lowers to first-class bytecode with **zero `EVAL_EXPR_NODE` fallback** |
| Purely interpreted heavy `comptime` algorithms | Cryptographic tables, parser generators, and large bit-vector/integer loops incur high compile-time latency | **Three-tier execution ladder**: Tier 0 (direct `&BodyIr`) -> Tier 1 (32-bit `ComptimeBc`) -> Tier 2 (zero-LLVM W^X `x86_64` Baseline + Loop-OSR JIT) with strict `Tier0 == Tier1 == Tier2` bit equivalence |
| `PreWorldPureMemo` + coarse `RequiredWorldEpoch` | Any new declaration anywhere in the package flushes the entire memo cache | Fine-grained cross-thread `Key::MemoizedCall` in `SemanticPool` / `Fcu::ComptimeMemoTable`, automatically replaying transitive `DepGraph` edges |

---

### 3.2 64-Bit `ComptimeVal` Bit-Layout Specification (Aligned with Nessa `TaggedValue`)

Every VM register, frame local slot, `ComptimeBc` constant-pool entry, `SlotCell`, and JIT trampoline ABI slot uses the same 8-byte transparent value representation:

```rust
/// 64-bit compact tagged value (8 B, 8-byte aligned, Copy, zero heap allocation).
/// Bit-for-bit identical across Tier 0, Tier 1, and Tier 2 x86_64 JIT ABI.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ComptimeVal(u64);
```

#### 3.2.1 Primary Tag Layout (Low 3 Bits `bits [2:0]`, `TAG_MASK = 0b111`)

```text
 63                                                            7 6   3 2   0
+---------------------------------------------------------------+-----+-----+
|                         Payload (61 bits)                           | Tag |
+---------------------------------------------------------------+-----+-----+

  Tag = 0b000  ArenaHandle   — Evaluation-local ComptimeArena handle (NEVER enters SemanticPool!)
                               [63:56] kind_hint (u8: ArenaObjKind fast-dispatch hint)
                               [55:35] reserved  (21 bits, MUST be 0)
                               [34:3]  arena_idx (32 bits, 1-based non-zero index; raw == 0 is invalid sentinel)
                               Note: Index-based rather than raw-pointer-based so slab reallocation
                               and cross-thread moves of SuspendedVmFrame never dangle!

  Tag = 0b001  Immediate     — 57-bit immediate payload + 4-bit sub-tag
                               [63:7]  data (57 bits)
                               [6:3]   sub  (4 bits, 0x0..=0xF)
                               [2:0]   0b001

  Tag = 0b010..=0b111        — RotatedF64: raw == f64::to_bits().rotate_left(4)
               RotatedF64      Covers every IEEE-754 f64 whose top exponent bits [62:60] >= 0b010
                               (i.e. |x| >= 2^-511, +Inf, -Inf, and EVERY NaN bit payload—zero allocation!).
                               JIT type test is 1 instruction: `test al, 0b110; jnz`.
                               Decoding is 1 instruction: `ror rax, 4`.
```

#### Detailed Bit-Level Analysis of `ArenaHandle` and `RotatedF64`

1. **Why `ArenaHandle` uses 1-based indices instead of raw heap pointers**:
   - **Reallocation safety**: When `ComptimeArena.objs` grows via `Vec::push`, backing storage moves in virtual memory. Storing raw pointers inside registers or `SlotCell`s would require relocating every live root or pinning chunk lists with extra indirection. A 32-bit index in bits `[34:3]` stays valid across arbitrary `Vec` growth.
   - **Zero-cost `Send` for `SuspendedVmFrame`**: When a Normalization Continuation suspends in `UnitElab::GoalQueue` and is resumed on a different worker thread, the entire `ComptimeArena` and `Vec<BcActivation>` move between threads with zero pointer fixups.
   - **Inline `kind_hint` in `[63:56]`**: Packing `ArenaObjKind as u8` into the top byte lets Tier 1 and Tier 2 inspect whether an `ArenaHandle` points to a `BigInt`, `Str`, `List`, `Struct`, or `BoxedI64` using a single `shr rax, 56` without faulting `arena.objs[idx]` into L1d.
   - **Null-bit protection**: Because `arena_idx` is 1-based (`>= 1`), the all-zero 64-bit word (`0x0000_0000_0000_0000`) is never a valid `ComptimeVal`. Any accidental zero-initialized buffer immediately fails debug assertions instead of silently aliasing slot 0.

2. **How `RotatedF64` preserves exact IEEE-754 semantics without NaN-boxing hazards**:
   - In standard IEEE-754 binary64, bit 63 is the sign bit `S`, bits `[62:52]` are the 11-bit biased exponent `E` (bias 1023), and bits `[51:0]` are the 52-bit significand `M`.
   - Rotating the 64-bit representation left by 4 bits (`rotate_left(4)`) moves `[63:60]` = `[S, E10, E9, E8]` into the bottom 4 bits `[3:0]`! Specifically:
     - Bit 3 receives the sign bit `S`;
     - Bits `[2:0]` receive the top three exponent bits `[E10, E9, E8]`.
   - Therefore, bits `[2:0]` equal `0b000` or `0b001` **if and only if** `E < 0b010_0000_0000` (`E < 512`), which corresponds to subnormals, `±0.0`, and tiny normal numbers with `|x| < 2^(512 - 1023) = 2^-511` (`~1.49 × 10^-154`).
   - Every ordinary floating-point number (`|x| >= 2^-511`), plus `+Inf` (`E = 0x7FF`), `-Inf` (`E = 0x7FF`), and **every single quiet or signaling `NaN` bit pattern with arbitrary 51-bit payload** (`E = 0x7FF`, `M != 0`) automatically has `[E10, E9, E8] = 0b111` (or `0b010..=0b111`), which means `(raw & 0b110) != 0`!
   - Unlike traditional NaN-boxing—which collapses distinct `NaN` payloads into a canonical NaN or breaks on architectures with non-canonical 57-bit virtual addresses—`RotatedF64` **preserves every single bit of every `NaN` payload** losslessly while keeping `±0.0` inline via `IMM_F64` (`0x11` for `+0.0`, `(1 << 63 >> 7 << 7) | 0x11` for `-0.0`) and falling back to `ArenaObj::BoxedF64` only for nonzero tiny magnitudes `0 < |x| < 2^-511` whose bottom 7 mantissa bits are nonzero.
   - Note the subtlety of checking `RotatedF64` with `test al, 0b110; jnz`:
     - `Tag = 0b000` (`ArenaHandle`) has `bits [2:1] == 0b00` -> `ZF = 1` (not `RotatedF64`);
     - `Tag = 0b001` (`Immediate`) has `bits [2:1] == 0b00` -> `ZF = 1` (not `RotatedF64`);
     - `Tag = 0b010..=0b111` (`RotatedF64`) ALWAYS has `bits [2:1] != 0b00` -> `ZF = 0` (`jnz` taken!).
     A single 2-byte `x86_64` instruction (`test al, 6`) classifies `RotatedF64` with zero false positives and zero false negatives.

#### 3.2.2 Complete Immediate 4-Bit Sub-Tag Table (`Tag == 0b001`, `low7 = (sub << 3) | 0b001`)

| `sub` (`[6:3]`) | `low7` Hex | Constant Name | Exact `data [63:7]` (57 bits) Encoding | Semantics and Domain |
|---:|---|---|---|---|
| `0x0` | `0x01` | `IMM_I64_SMALL` | 57-bit two's-complement signed integer | `i64`: `[-(1<<56), (1<<56)-1]`; overflow promotes to `ArenaObj::BoxedI64` |
| `0x1` | `0x09` | `IMM_U64_SMALL` | 57-bit unsigned integer | `u64`: `[0, (1<<57)-1]`; overflow promotes to `ArenaObj::BoxedU64` |
| `0x2` | `0x11` | `IMM_F64` | `bits >> 7` (requires original `f64` low 7 bits to be 0) | Covers `+0.0` (`0x11`), `-0.0`, and tiny dyadic floats with 7 trailing zero bits; remaining tiny floats box to `ArenaObj::BoxedF64` |
| `0x3` | `0x19` | `IMM_BOOL` | `0` = `FALSE` (`0x19`), `1` = `TRUE` (`0x99`) | JIT boolean guard: `(raw & !0x80) == 0x19` |
| `0x4` | `0x21` | `IMM_UNINIT` | `0` (`TAG_UNINIT = 0x21`) | Uninitialized local-slot sentinel (reading triggers deterministic `VmError::UninitializedLocal`) |
| `0x5` | `0x29` | `IMM_NULL` | `0` (`TAG_NULL = 0x29`) | Payload-free absent sentinel / `OptionalAbsent` fast path (frozen with expected `?T`) |
| `0x6` | `0x31` | `IMM_UNIT` | `0` (`TAG_UNIT = 0x31`) | `void` / `()` unit value |
| `0x7` | `0x39` | `IMM_CHAR` | `[27:7]` Unicode scalar value `ch as u32` (upper bits 0) | `char` (zero allocation) |
| `0x8` | `0x41` | `IMM_TERM_ID` | `[38:7]` = `TermId.0 (u32)`, `[63:39]` = 0 | Immutable `SemanticPool` handle (`Type`, `Symbol`, `NormalForm`, `FunctionInstance`, pre-interned constants) |
| `0x9` | `0x49` | `IMM_SLOT_REF` | `[38:7]` = `SlotRefId.0 (u32)`, `[63:39]` = 0 | Unit-local value-reference handle (for `self` and `ComptimeReference*`; **never a comptime pointer, strictly forbidden from escaping into `SemanticPool`**) |
| `0xA` | `0x51` | `IMM_CODE` | `[38:7]` = `CodeHandleId.0 (u32)`, `[63:39]` = 0 | CMTT `BodyFragment` / `PatternFragment` code-witness handle (restricted to `UnitElab`) |
| `0xB` | `0x59` | `IMM_USIZE_SMALL` | 57-bit unsigned integer | `usize`: `[0, (1<<57)-1]` (preserves exact `usize` identity); overflow promotes to `ArenaObj::BoxedUsize` |
| `0xC` | `0x61` | `IMM_ISIZE_SMALL` | 57-bit two's-complement signed integer | `isize`: `[-(1<<56), (1<<56)-1]`; overflow promotes to `ArenaObj::BoxedIsize` |
| `0xD` | `0x69` | `IMM_NARROW` | `[38:7]` = `raw32`, `[42:39]` = `NarrowKind (4b)` | Covers all 9 narrow scalars with zero heap allocation: `0=U8`, `1=U16`, `2=U32`, `3=I8`, `4=I16`, `5=I32`, `6=F32`, `7=F16`, `8=Bf16` (`I8/I16/I32` stored as sign-extended `i32` two's complement in `raw32`; `F16/Bf16` store IEEE bits in low 16 bits) |
| `0xE` | `0x71` | `IMM_ABSTRACT_PARAM` | `[38:7]` = `DeclId.0 (u32)`, `[63:39]` = 0 | Definition-site abstract comptime parameter placeholder (cannot reduce to a concrete scalar) |
| `0xF` | `0x79` | *(Reserved)* | Reserved | Reserved for future immediate extensions |

#### 3.2.3 Exact Flurry Numeric Domain Distinction (Machine Scalars vs Arbitrary-Precision `Integer` / Exact `Float`)

Flurry's type system strictly separates fixed-width hardware numeric types from mathematical compile-time numbers. `ComptimeVal` maintains this separation at the representation level so values never silently alias across numeric domains:

- **Fixed-width machine integers and IEEE floats** (`i8..i64`, `u8..u64`, `isize`, `usize`, `f16`, `bf16`, `f32`, `f64`) always retain their exact Flurry type tag (`IMM_I64_SMALL`, `IMM_U64_SMALL`, `IMM_ISIZE_SMALL`, `IMM_USIZE_SMALL`, `IMM_NARROW`, `RotatedF64`, `IMM_F64`, or their corresponding `ArenaObj::Boxed*` variants). For example, `0usize` (`0x59`) and `0u64` (`0x09`) have distinct tags so target-width conversions and reflection queries never lose type identity. Wide machine integers `i128` and `u128` always box into `ArenaObj::BoxedI128` and `ArenaObj::BoxedU128`.
- **Arbitrary-precision compile-time `Integer` and exact decimal `Float` (`DecimalValue`)**:
  - Bytecode arithmetic instructions encode the target numeric domain in their 7-bit `sub` field, statically distinguishing fixed-width checked/wrapping arithmetic from arbitrary-precision `Integer` or exact `DecimalValue` arithmetic;
  - Arbitrary-precision `Integer` values are stored inside `ComptimeArena` as `ArenaObj::BigInt` (backed by a fast single-limb inline path plus a recycled limb buffer pool, never conflated with machine `i64` and performing **zero writes to `SemanticPool`**);
  - Exact decimal `Float` values are stored as `ArenaObj::DecimalFloat` (`comptime_runtime::DecimalValue`) and are never approximated through binary `f64`, preventing precision loss on decimal literals such as `0.1 + 0.2 == 0.3`.

#### 3.2.4 Compile-Time Bit-Layout Assertions Bound to the JIT ABI

Both `comptime_vm::value` and `comptime_vm::jit::layout` MUST compile the following `const _: ()` assertions so Rust value encodings and raw `x86_64` immediate constants can never drift out of sync:

```rust
pub mod layout {
    pub const TAG_MASK: u64 = 0b111;
    pub const TAG_ARENA: u64 = 0b000;
    pub const TAG_IMM: u64 = 0b001;
    pub const ROT_F64_TAG_MASK: u64 = 0b110;

    pub const IMM_SUB_SHIFT: u32 = 3;
    pub const IMM_DATA_SHIFT: u32 = 7;
    pub const IMM_LOW7_MASK: u64 = 0x7F;

    pub const IMM_I64_SMALL_TAG: u64 = 0x01;
    pub const IMM_U64_SMALL_TAG: u64 = 0x09;
    pub const IMM_F64_TAG: u64 = 0x11;
    pub const TAG_FALSE: u64 = 0x19;
    pub const TAG_TRUE: u64 = 0x99;
    pub const IMM_BOOL_MASK_NO_BIT7: i32 = !0x80;
    pub const TAG_UNINIT: u64 = 0x21;
    pub const TAG_NULL: u64 = 0x29;
    pub const TAG_UNIT: u64 = 0x31;
    pub const IMM_CHAR_TAG: u64 = 0x39;
    pub const IMM_TERM_ID_TAG: u64 = 0x41;
    pub const IMM_SLOT_REF_TAG: u64 = 0x49;
    pub const IMM_CODE_TAG: u64 = 0x51;
    pub const IMM_USIZE_SMALL_TAG: u64 = 0x59;
    pub const IMM_ISIZE_SMALL_TAG: u64 = 0x61;
    pub const IMM_NARROW_TAG: u64 = 0x69;
    pub const IMM_ABSTRACT_PARAM_TAG: u64 = 0x71;

    pub const NARROW_U8: u64 = 0;
    pub const NARROW_U16: u64 = 1;
    pub const NARROW_U32: u64 = 2;
    pub const NARROW_I8: u64 = 3;
    pub const NARROW_I16: u64 = 4;
    pub const NARROW_I32: u64 = 5;
    pub const NARROW_F32: u64 = 6;
    pub const NARROW_F16: u64 = 7;
    pub const NARROW_BF16: u64 = 8;
}

const _: () = {
    assert!(std::mem::size_of::<ComptimeVal>() == 8);
    assert!(std::mem::align_of::<ComptimeVal>() == 8);
    assert!(ComptimeVal::FALSE.raw() == layout::TAG_FALSE);
    assert!(ComptimeVal::TRUE.raw() == layout::TAG_TRUE);
    assert!((ComptimeVal::FALSE.raw() as i32 & layout::IMM_BOOL_MASK_NO_BIT7) == layout::TAG_FALSE as i32);
    assert!((ComptimeVal::TRUE.raw() as i32 & layout::IMM_BOOL_MASK_NO_BIT7) == layout::TAG_FALSE as i32);
    assert!(ComptimeVal::UNINIT.raw() == layout::TAG_UNINIT);
    assert!(ComptimeVal::NULL.raw() == layout::TAG_NULL);
    assert!(ComptimeVal::UNIT.raw() == layout::TAG_UNIT);
    assert!(ComptimeVal::from_i64_small_unchecked(0).raw() == layout::IMM_I64_SMALL_TAG);
    assert!(ComptimeVal::from_i64_small_unchecked(1).raw() == (1 << 7) | layout::IMM_I64_SMALL_TAG);
    assert!(ComptimeVal::from_u64_small_unchecked(0).raw() == layout::IMM_U64_SMALL_TAG);
    assert!(ComptimeVal::from_usize_small_unchecked(0).raw() == layout::IMM_USIZE_SMALL_TAG);
    assert!(ComptimeVal::from_isize_small_unchecked(0).raw() == layout::IMM_ISIZE_SMALL_TAG);
    assert!(ComptimeVal::from_f64_inline_unchecked(0.0).raw() == layout::IMM_F64_TAG);
    assert!((1.5_f64.to_bits().rotate_left(4) & layout::ROT_F64_TAG_MASK) != 0);
    assert!(ComptimeVal::term(TermId(0)).raw() == layout::IMM_TERM_ID_TAG);
    assert!(ComptimeVal::slot_ref(SlotRefId(0)).raw() == layout::IMM_SLOT_REF_TAG);
    assert!(ComptimeVal::code(CodeHandleId(0)).raw() == layout::IMM_CODE_TAG);
    assert!(ComptimeVal::abstract_param(DeclId(0)).raw() == layout::IMM_ABSTRACT_PARAM_TAG);
};
```

---

### 3.3 Evaluation-Local Reclaimable `ComptimeArena`, Zero `SemanticPool` Pollution, and `ComptimeSlots`

#### 3.3.1 `ComptimeArena`: Per-Evaluation Private Reclaimable Memory Pool

Every top-level comptime evaluation exclusively owns one `ComptimeArena`, borrowed from `PerThread<'fcu>`'s reuse pool and returned via `reset()` once the evaluation finishes. If evaluation suspends on a Normalization Continuation, the entire `ComptimeArena` is moved intact into `SuspendedVmFrame` (taking zero copies) and returned to the worker's reuse pool only after the continuation completes or aborts.

```rust
/// Evaluation-local object kind (also mirrored into ArenaHandle[63:56] for zero-deref JIT dispatch).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArenaObjKind {
    BoxedI64 = 1,
    BoxedU64 = 2,
    BoxedIsize = 3,
    BoxedUsize = 4,
    BoxedI128 = 5,
    BoxedU128 = 6,
    BoxedF64 = 7,
    BigInt = 8,         // Arbitrary-precision Integer backed by in-place limb reuse pool
    DecimalFloat = 9,   // Exact decimal Float (comptime_runtime::DecimalValue)
    Str = 10,           // Transient UTF-8 string (concatenation / formatting / reflection buffers)
    List = 11,          // Transient mutable/immutable meta.List or Array element sequence
    Tuple = 12,         // Transient tuple
    Struct = 13,        // Transient nominal Record/Struct (decl + field value slice)
    AnonRecord = 14,    // Transient anonymous record (field SymId + field values)
    Enum = 15,          // Transient Variant (decl + variant_idx + field values)
    Object = 16,        // Transient compile-time Object
    Optional = 17,      // Transient OptionalPresent (target ?T + inner ComptimeVal)
    ErrorResult = 18,   // Transient ErrorResult (Ok(v) or Err(label: TermId, v))
    BitVec = 19,        // Arbitrary-width BitVec
    Closure = 20,       // Live closure (body_decl/expr + captured ComptimeVal list)
}

/// Private reclaimable arena for a single comptime evaluation (0 locks, 0 cross-thread sharing, O(1) reset).
pub struct ComptimeArena {
    /// 1-based object table (index 0 is a sentinel empty slot); indexed by ArenaHandle[34:3].
    objs: Vec<ArenaObj>,
    /// Contiguous ComptimeVal payload slab (sub-element slices for Tuple/List/Struct/Enum/Closure,
    /// eliminating fragmented small Vec allocations).
    val_slab: Vec<ComptimeVal>,
    /// Contiguous byte buffer (backing slices for transient Str and BitVec values).
    byte_slab: Vec<u8>,
    /// BigInt limb reuse pool (bucketed Vec<u64> buffers; zero malloc inside hot BigInt loops).
    limb_pool: Vec<Vec<u64>>,
    /// Exact accounted live bytes for the current evaluation (enforced against VmBudget::max_arena_bytes).
    live_bytes: usize,
    /// Maximum slab capacity retained on this worker thread after reset() (default 4 MiB;
    /// temporary spikes above this cap shrink back to the OS).
    retain_cap_bytes: usize,
}
```

**Memory reuse and retention mechanics:**
- **Slab consolidation**: Instead of allocating a separate `Vec<ComptimeVal>` on the global heap for every transient tuple, list, or struct field array, `ComptimeArena` packs child values sequentially into `val_slab` and UTF-8 / bit-vector bytes into `byte_slab`. Each `ArenaObj` stores a compact `(offset: u32, len: u32)` slice descriptor:

```rust
/// Compact slice descriptor into ComptimeArena.val_slab (8 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ValSlice {
    pub start: u32,
    pub len: u32,
}

/// Compact slice descriptor into ComptimeArena.byte_slab (8 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ByteSlice {
    pub start: u32,
    pub len: u32,
}

/// Compact evaluation-local heap object stored contiguously in `ComptimeArena::objs`.
/// Zero per-object heap allocations for tuples, lists, structs, enums, strings, or bitvecs!
pub enum ArenaObj {
    EmptySentinel,
    BoxedI64(i64),
    BoxedU64(u64),
    BoxedIsize(isize),
    BoxedUsize(usize),
    BoxedI128(i128),
    BoxedU128(u128),
    BoxedF64(u64), // Raw IEEE-754 bit pattern preserving exact subnormal / tiny-float bits
    BigInt {
        negative: bool,
        /// Inline single-limb fast path when limb_count == 1 (covers |x| < 2^64 without limb_pool).
        inline_limb: u64,
        /// Pooled heap limb buffer index or owned Vec<u64> returned to `limb_pool` on reset().
        limbs: Option<Vec<u64>>,
    },
    DecimalFloat(comptime_runtime::DecimalValue),
    Str(ByteSlice),
    List { elem_ty: TypeRef, items: ValSlice, cap: u32 },
    Tuple(ValSlice),
    Struct { decl: DeclId, ty_args: SliceId, fields: ValSlice },
    AnonRecord { ty: TypeRef, fields: ValSlice },
    Enum { decl: DeclId, ty_args: SliceId, variant: u32, fields: ValSlice },
    Object { keys_and_vals: ValSlice },
    Optional { opt_ty: TypeRef, inner: ComptimeVal },
    ErrorResult { err_ty: TypeRef, label: TermId, payload: ComptimeVal },
    BitVec { bit_width: u32, bytes: ByteSlice },
    Closure { body_decl: DeclId, body_expr: ExprId, captures: ValSlice },
}
```

- **Mutable `List` growth inside `val_slab`**: When `meta.List.push(x)` appends to a `List` whose `len < cap`, it writes directly to `val_slab[start + len]` in O(1) with zero copying. When `len == cap`, `ComptimeArena` checks `live_bytes + next_cap * 8 <= max_arena_bytes` first, allocates a doubled contiguous slice at the end of `val_slab` (only if the list is not already at the slab tail; tail lists grow strictly in place!), and updates `(start, len, cap)` on the single `ArenaObj::List` slot—so every existing `ArenaHandle` pointing to that list observes the growth without invalidation.
- **BigInt limb recycling**: Multi-limb `Integer` arithmetic borrows `Vec<u64>` buffers from `ComptimeArena::limb_pool` (bucketed by power-of-two capacity) and returns scratch buffers after each operation. During `reset()`, any remaining `limbs` buffers inside `objs` are reclaimed back into `limb_pool` (up to `retain_cap_bytes`), making repeated large-integer loops allocation-free after warmup.
- **O(1) `reset()` with spike trimming**: When `reset()` runs at evaluation exit, `objs.truncate(1)`, `val_slab.clear()`, `byte_slab.clear()`, and `live_bytes = 0` execute in constant time without walking individual objects (except harvesting `BigInt` limb buffers when a flag indicates multi-limb `BigInt`s were allocated). Only if the combined retained capacity of `objs + val_slab + byte_slab + limb_pool` exceeds `retain_cap_bytes` (default **4 MiB** per worker thread) does `reset()` shrink the oversized slabs back to `retain_cap_bytes`, preventing a single outlier evaluation (for example, generating a 40 MiB lookup table) from permanently inflating worker RSS.

#### 3.3.2 Hard Resource Guardrails (`VmBudget`)

Runaway compile-time code—infinite loops, exponential string concatenation, unbounded recursion, or runaway exponentiation on `Integer`—MUST fail deterministically before triggering an OS out-of-memory kill, producing a structured diagnostic pointing to the exact offending `SourceRange`:

| Budget Item | Default Ceiling | Configuration | Checkpoint and Deterministic Error |
|---|---:|---|---|
| `max_arena_bytes` | **`64 MiB`** | `LUNA_COMPTIME_MAX_ARENA_MB` / CLI | Checked **before** every `ComptimeArena::alloc_*` (`live_bytes + need <= max_arena_bytes`) -> `VmError::ArenaBudgetExhausted` |
| `max_steps` | **`10_000_000`** (configurable per mode) | `VmBudget::max_steps` | Decremented at every `Safepoint` / loop back-edge / function call (**identical accounting across Tier 0/1/2**) -> `VmError::StepBudgetExhausted` |
| `max_call_depth` | **`256`** | `VmBudget::max_call_depth` | Checked before pushing any function or closure frame -> `VmError::CallDepthExhausted` |
| `max_synth_defs` | **`4_096`** | `VmBudget::max_synth_defs` | Checked before staging `BuildNominal` / `PublishLocalDef` -> `VmError::SynthDefBudgetExhausted` |
| `max_ref_path_depth` | **`128`** | Fixed constant | Checked on every `SlotRefProject` field projection -> `VmError::DepthExhausted` |

**Example: Deterministic Rejection of Exponential Allocation at Compile Time**

```flurry
-- Rejected deterministically with arena budget exhaustion (ArenaBudgetExhausted)
-- before OS memory pressure can occur, pointing at the concat expression.
comptime fn runaway_bytes(rounds: u32) -> meta.List<u8> {
    var buf = meta.List<u8>.empty();
    buf.push(1);
    var i: u32 = 0;
    while i < rounds {
        -- Doubles live arena bytes on every iteration; intercepted cleanly
        -- when live_bytes + need > 64 MiB (with zero SemanticPool writes).
        buf = buf.concat(buf);
        i = i + 1;
    }
    buf
}
```

Because `max_arena_bytes` is checked *prior* to resizing `val_slab` or `byte_slab`, the rejected evaluation never allocates an unbounded OS page range, leaves `SemanticPool` completely untouched (`0` interned terms), resets `ComptimeArena` immediately, and reports the exact `SourceRange` of `buf.concat(buf)`.

#### 3.3.3 Boundary Interning Contract (Zero `SemanticPool` Pollution Invariant)

> [!IMPORTANT]
> **Hard Architectural Invariant (Boundary Interning, Zero Loop Pollution):**
> 1. **Zero `SemanticPool` writes inside loops**: During comptime loop execution, every integer/BigInt calculation, floating-point calculation, string concatenation, list `push`/slice, struct field mutation, and transient `Optional`/`ErrorResult`/closure allocation consumes **only** immediate registers or `ComptimeArena`. The append-only global `SemanticPool` receives **strictly 0 calls to `intern_term` or `intern_sym`**!
> 2. **The only three legal boundary crossings**: Calling `freeze_to_term(&ComptimeArena, &ComptimeSlots, val, expected_ty) -> Result<TermId, VmError>` to recursively canonicalize and intern a `ComptimeVal` into `SemanticPool` is permitted exclusively at:
>    - **Top-level evaluation exit** (`const` value, type argument, `inline when` result, `Op::ComptimeValue`);
>    - **Cross-thread `pure comptime fn` `MemoizedCall` lookup and insertion boundaries** (freezing arguments to form the lookup key, freezing the return value to publish the entry);
>    - **Transactional synthesized-definition commit** (freezing field types and defaults inside `StagedSynthDefs` when committing to `Fcu`).
> 3. **O(1) complete reclamation**: Immediately after `freeze_to_term` produces the final `TermId`, the outer driver calls `ComptimeArena::reset()`—reclaiming 100% of transient allocations instantaneously while retaining up to `retain_cap_bytes` (4 MiB) of warm slab capacity for the worker's next evaluation, completely eliminating `malloc`/`free` churn.

**Exact rules of `freeze_to_term(arena, slots, val, expected_ty)`:**
1. **`IMM_TERM_ID(id)`** -> returns `Ok(id)` in O(1) without touching `ComptimeArena`.
2. **Inline immediates** (`IMM_I64_SMALL`, `IMM_U64_SMALL`, `IMM_USIZE_SMALL`, `IMM_ISIZE_SMALL`, `IMM_NARROW`, `RotatedF64`, `IMM_F64`, `IMM_BOOL`, `IMM_CHAR`, `IMM_UNIT`, `IMM_NULL`) -> pairs the immediate value with `expected_ty` and interns the canonical `TermKey` (pre-interned constants in `0..64` such as `TermId::VAL_UNIT`, `TermId::VAL_TRUE`, and `TermId::VAL_FALSE` resolve with zero table lookup and zero allocation).
3. **`ArenaHandle(id)`** -> recursively freezes `arena.get(id)` into its canonical `TermKey` (including freezing child `ComptimeVal` elements of `List`, `Tuple`, `Struct`, `AnonRecord`, `Enum`, `Optional`, `ErrorResult`) and interns the result into `SemanticPool`.
4. **`IMM_SLOT_REF(r)`** -> only when the semantic context permits reading by value (such as the final return value of an evaluation), dereferences `ComptimeSlots` along `r`'s field path to obtain the current `ComptimeVal` and recursively freezes it; in any position where a value reference cannot escape (e.g., capturing a reference inside a returned aggregate), returns deterministic `VmError::EscapedValueReference`.
5. **`IMM_CODE(_)`** -> rejected from entering ordinary `Term` space (`ExpressionCode`/`PatternCode` witnesses may only travel within CMTT `UnitElab` contexts).
6. **`IMM_UNINIT`** -> deterministically returns `VmError::UninitializedLocal`.

**Walkthrough: Why a 2,048-iteration CRC32 Table Generator Does 0 Pool Interns Until Exit**

```flurry
pure comptime fn build_crc32_table() -> Array<u32, 256> {
    var table: Array<u32, 256> = Array<u32, 256>.from_repeat(0);
    var i: u32 = 0;
    while i < 256 {
        var crc: u32 = i;
        var bit: u32 = 0;
        while bit < 8 {
            if crc.bit_and(1) != 0 {
                crc = (crc >> 1).bit_xor(0xEDB88320);
            } else {
                crc = crc >> 1;
            }
            bit = bit + 1;
        }
        table[i.as(usize)] = crc;
        i = i + 1;
    }
    table
}
```

- **Inside the nested loops (2,048 inner iterations)**: `i`, `crc`, and `bit` stay in `IMM_NARROW(NARROW_U32)` inside VM registers (and unboxed `x86_64` GP registers in Tier 2B). `table` lives as a single mutable `ArenaObj::List` of 256 `ComptimeVal` slots inside `ComptimeArena`, updated strictly in place (`StoreIndex`). Total `SemanticPool` writes across all 2,048 iterations: **0**.
- **At function return**: `freeze_to_term` freezes the single finished `[256]u32` array into one canonical `TermId`, `MemoizedCall` caches `(build_crc32_table, []) -> TermId`, and `ComptimeArena::reset()` reclaims the transient array in O(1).

#### 3.3.4 `ComptimeSlots` and Strict [AGENTS.md](../../../AGENTS.md) §5 Compliance (Zero Comptime Pointers)

`ComptimeVm v2` enforces all three non-negotiable comptime semantic red lines from [AGENTS.md](../../../AGENTS.md) §5:

1. **Zero comptime pointers**: `ComptimeVal`'s `IMM_SLOT_REF` is strictly an evaluation-local **value-reference handle**—it is **not** a pointer type, can never appear inside any `Type`, `TermId`, or `SemanticPool` entry, and can never be cast to an integer or stored in a runtime struct. All six runtime pointer operations (`0x64 AddressOf`, `0x67 ReadPtr`, `0x68 WritePtr`, `0x69 PtrField`, `0x6A PtrAnonField`, `0x63 BitWritePtr`) unconditionally trigger `VmError::PhaseMismatch` (`comptime has no pointers`) across Tier 0, Tier 1, and Tier 2.
2. **True in-place mutation without requiring runtime `Copy`/`Clone`**: `ComptimeSlots` stores mutable locals and comptime `self` receivers (`ComptimeReference` and `ComptimeReferenceNoRebind`) inside a flat, lock-free `Vec<SlotCell>`:

```rust
pub struct ComptimeSlots {
    cells: Vec<SlotCell>,
    refs: Vec<SlotRefMeta>,
    path_segs: Vec<FieldPathSeg>,
}

pub struct SlotCell {
    /// Stores the 64-bit ComptimeVal directly (updatable in place to any scalar, TermId,
    /// or mutable ComptimeArena aggregate handle—no CellState wrapper and zero O(N^2)
    /// re-interning inside loops!).
    pub val: ComptimeVal,
    pub ty: TypeRef,
    pub frame_depth: u16,
    /// O(1) alias-reentrancy guard bit (replaces legacy Arc<Mutex>::try_lock).
    pub locked: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SlotRefMeta {
    pub cell: u32,
    pub path_start: u32,
    pub path_len: u16,
    pub rebind: bool, // false => ComptimeReferenceNoRebind (forbids whole-slot rebind; allows in-place field writes)
    pub _pad: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct FieldPathSeg {
    pub owner: DeclId, // DeclId::NONE => FieldOwner::Anonymous
    pub field_index: u32,
}
```

   - **Copy-on-first-write materialization**: When a comptime method writes `self.field = v` or `self.push(x)` through an `IMM_SLOT_REF`, `ComptimeSlots` inspects the target `SlotCell.val`:
     - If `SlotCell.val` currently holds an immutable `IMM_TERM_ID` (for example, initialized from a top-level `const`), `ComptimeVm` materializes a single mutable shallow copy of the container into `ComptimeArena`, replaces `SlotCell.val` with the new `ArenaHandle`, and performs the write in place;
     - Every subsequent mutation in a loop observes an already-mutable `ArenaHandle` and updates the slot in **O(1) strictly in place**, without re-copying the aggregate and without ever requiring runtime `Copy` or `Clone` bounds on the type!
   - **Alias-reentrancy protection**: While a mutation operation holds exclusive access to a `SlotCell`, `cell.locked` is set to `true`. Any overlapping aliased write or conflicting read to the same cell within the same dynamic borrow window triggers a deterministic `VmError::AliasedSlotMutation` in O(1)—preserving the exact safety guarantee of legacy `Arc<Mutex>::try_lock` with zero atomic contention and zero heap allocation.
   - **Rebind vs field-write semantics (`rebind: bool`)**: When a `let` binding is passed as a `ComptimeReferenceNoRebind` receiver (`rebind == false`), whole-value replacement (`self = other`) is rejected deterministically, whereas in-place field updates (`self.count = self.count + 1`) are permitted, matching Flurry's `let` vs `var` binding rules.

3. **Normal-form heads never unfold & zero `Tuple`/`meta.List` special-casing**: `NormalFormType` and `ApplyNormalForm` always preserve their opaque normal-form head identity (`Identity<u32> != u32`); neither `Tuple` nor `meta.List<Type>` receives any privileged opcode, parameter category, or special-case execution branch.

**Idiomatic Flurry Comptime Value-Reference Example (Valid vs Rejected):**

```flurry
struct ComptimeAccumulator {
    total: u64,
    count: u32,
}

impl ComptimeAccumulator {
    -- VALID: comptime methods receive `self` by value-reference semantics.
    -- Mutations apply in place through ComptimeSlots (IMM_SLOT_REF) with zero pointers
    -- and zero runtime Copy/Clone requirements.
    comptime fn add(self, sample: u64) {
        self.total = self.total + sample;
        self.count = self.count + 1;
    }

    comptime fn average(self) -> ?u64 {
        if self.count == 0 {
            null
        } else {
            self.total / self.count.as(u64)
        }
    }
}

pure comptime fn summarize() -> ?u64 {
    var acc = ComptimeAccumulator { total: 0, count: 0 };
    acc.add(10);
    acc.add(20);
    acc.add(30);
    acc.average()
}
```

```flurry
-- REJECTED: comptime has no pointers. Taking `.ref` or declaring `*ComptimeAccumulator`
-- inside a comptime function is rejected during elaboration, and any runtime pointer
-- opcode reaching ComptimeVm v2 triggers a phase-mismatch error (PhaseMismatch) across Tiers 0, 1, and 2.
--
-- comptime fn bad_add(self: *ComptimeAccumulator, sample: u64) {
--     self.total = self.total + sample;
-- }
```

---

### 3.4 `NSBC`-Style Fixed-Width 32-Bit Register Bytecode (`ComptimeBc`)

`ComptimeBc` completely replaces the v1 prototype's coarse bytecode (which relied on an `EVAL_EXPR_NODE` tree-interpreter escape hatch and `wide_imm` indirect table lookups) with a fixed-width 32-bit register instruction set aligned with Nessa's `NSBC`. Fixed 32-bit words give the Tier-1 interpreter a compact, branch-predictor-friendly decode loop (`pc += 1`, no variable-length varint decoding) and let the Tier-2 JIT emit single-pass native code with a trivial `pc -> native_byte_offset` mapping.

#### 3.4.1 32-Bit Instruction Word Encoding and the 5 Format Families

```text
 31       24 23  22 21                                                     0
+-----------+------+--------------------------------------------------------+
|  op (8b)  |mode2 |                    payload (22 bits)                   |
+-----------+------+--------------------------------------------------------+

The top 2 bits op[7:6] uniquely determine the instruction format family
(5-bit register indices address 32 virtual GP registers r0..r31):

  Format R (op = 0x00..=0x3F):
    [dst: 5 (21:17) | src1: 5 (16:12) | src2: 5 (11:7) | sub: 7 (6:0)]
    — Register-to-register arithmetic, bitwise ops, comparisons, logic, shifts, Mov/Swap;
      sub(7b) encodes signedness / width / overflow / numeric domain inline.

  Format A (op = 0x40..=0x7F):
    [dst: 5 (21:17) | base: 5 (16:12) | imm12: 12 (11:0)] + mode(2b)
    — mode: 00 = Imm, 01 = Const(consts[imm12]), 10 = Slot(local_slots[imm12]),
            11 = WideDesc(wide_descs[imm12])
    — Constant/slot loads and stores, SlotRef projection and in-place writes, field/index
      access, aggregate construction, Optional/ErrorResult ops, BitVec ops, UnaryConv,
      MatchSwitch (compiled CompactMatchPlan dispatch table), Reflect, BuildNominal.

  Format J (op = 0x80..=0x87):
    [cond: 5 (21:17) | offset17: 17 (16:0, signed PC-relative offset)]
    — JmpFar uses the full payload[21:0] as a 22-bit signed PC-relative offset.
    — JmpBack explicitly marks every loop back-edge (combining Safepoint step check +
      hotness increment + Tier-2 OSR entry point).

  Format C (op = 0x88..=0xBF):
    [payload: 22b] — CallDirect / CallFull / CallIndirect / CallTraitMethod /
                     CallIntrinsic / Return / ReturnUnit.

  Format E (op = 0xC0..=0xFF):
    [payload: 22b] — EffectPushHandler / EffectPopHandler / EffectRequest / EffectResume /
                     HostObserve / Safepoint / AllocateSlots / MatchFail / RejectPtr /
                     CompileError / EmitDiagnostic / QuoteCode / SpliceCode / Nop / Unreachable.
```

**Register Convention and Zero-Overflow Guarantee:**
- Every bytecode call frame owns a fixed bank of 32 64-bit virtual registers `regs: [ComptimeVal; 32]`:
  - `r0..r15`: call arguments, return values, and short-lived expression temporaries;
  - `r16..r17`: compiler scratch registers (used during spill reload and complex lowering);
  - `r18`: reserved frame scratch / implicit receiver carrier;
  - `r19..r28`: callee-preserved virtual registers for long-lived loop variables;
  - `r29..r31`: reserved for lowering temporaries and effect/continuation glue.
- Alongside `regs`, each frame allocates an on-demand `local_slots: Vec<ComptimeVal>` indexed by `u16` (up to 65,535 locals and spill slots).
- Whenever linear-scan register allocation encounters more than 30 simultaneously live values, the compiler spills cold values to `local_slots` and inserts `LoadSlot`/`StoreSlot` (or `LoadSlotWide`/`StoreSlotWide` when slot index >= 4,096). **The 5-bit register fields in the 32-bit instruction word can never overflow**, completely eliminating the v1 prototype's `WIDE_OP` secondary decode branch!

#### 3.4.2 Complete `ComptimeBc` Instruction Set Coverage (ZERO `EVAL_EXPR_NODE` Fallback)

| Format Family | Opcode Range | Core Opcodes | Semantics and Hot-Path Notes |
|---|---|---|---|
| **R-type** | `0x00..=0x17` | `IntAdd`, `IntSub`, `IntMul`, `IntDiv`, `IntRem`, `IntNeg`, `BitAnd`, `BitOr`, `BitXor`, `BitNot`, `Shl`, `Shr`, `UShr`, `FloatAdd`, `FloatSub`, `FloatMul`, `FloatDiv`, `FloatRem`, `FloatNeg` | `sub[6:0]` encodes exact numeric domain (fixed-width overflow-checked / wrapping / arbitrary-precision `Integer` / `f64` / `f32` / `f16` / `bf16` / `DecimalFloat`); Tier-2 JIT inlines 57-bit integers and `RotatedF64` directly |
| **R-type** | `0x18..=0x27` | `CmpEq`, `CmpNe`, `CmpLt`, `CmpLe`, `CmpGt`, `CmpGe`, `TemplateEq`, `BitEq`, `TypeEqual`, `Not`, `Mov`, `Swap`, `BitIndex`, `BitConcat`, `ListIndex`, `ListConcat` | Scalar, bit-vector, type-equality, and collection primitives with zero secondary table lookup |
| **A-type** | `0x40..=0x4F` | `Load`, `LoadConstWide`, `LoadUnit`, `LoadTrue`, `LoadFalse`, `LoadNull`, `LoadSlot`, `StoreSlot`, `LoadSlotWide`, `StoreSlotWide`, `SlotRefNew`, `SlotRefProject`, `SlotRefRead`, `SlotRefWrite`, `UnaryConv` | Constant/slot transfers, strictly pointer-free `SlotRef` path projection and in-place update, and all 9 `UnaryConv` variants |
| **A-type** | `0x50..=0x5F` | `LoadField`, `StoreField`, `LoadNamedField`, `LoadIndex`, `StoreIndex`, `BitSlice`, `BitWindow`, `BitAssign`, `BitUpdate`, `MatchSwitch`, `EnumIs`, `EnumField`, `ErrIsOk`, `ErrTagEq`, `ErrPayload`, `OptIsPresent` | **Direct `CompactMatchPlan` decision-DAG lowering**: every `match`, `when`, and `LetPattern` compiles into native `EnumIs`/`OptIsPresent`/`ErrIsOk`/`ErrTagEq`/`MatchSwitch` + `JmpIfNot` branches—zero recursive interpretation inside hot loops! |
| **A-type** | `0x60..=0x7F` | `NewTuple`, `NewList`, `NewRecord`, `NewAnonRecord`, `NewObject`, `NewVariant`, `NewClosure`, `OptPresent`, `OptAbsent`, `OptUnwrap`, `ErrConvert`, `TypeCtor`, `NormalFormCtor`, `Reflect`, `BuildNominal`, `PublishLocalDef` | All transient aggregates allocate in `ComptimeArena` (zero `SemanticPool` pollution); reflection and type synthesis dispatch via first-class VM helpers |
| **J-type** | `0x80..=0x87` | `Jmp`, `JmpIf`, `JmpIfNot`, `JmpIfNull`, `JmpIfNotNull`, `JmpFar`, `JmpBack` | Covers `if`, `while`, `for`, `loop`, labeled `break`/`continue`, and short-circuit `and`/`or`; `JmpBack` unifies back-edge `Safepoint` and OSR tier-up |
| **C-type** | `0x88..=0x9F` | `CallDirect`, `CallFull`, `CallIndirect`, `CallTraitMethod`, `CallIntrinsic`, `Return`, `ReturnUnit` | `CallDirect` fast path for positional value arguments; `CallFull` reads `wide_descs` for `ComptimeReference*` and defaulted parameters |
| **E-type** | `0xC0..=0xDF` | `EffectPushHandler`, `EffectPopHandler`, `EffectRequest`, `EffectResume`, `HostObserve`, `Safepoint`, `AllocateSlots`, `MatchFail`, `RejectPtr`, `CompileError`, `EmitDiagnostic`, `QuoteCode`, `SpliceCode`, `Nop`, `Unreachable` | Algebraic effects, Normalization Continuation suspension (`HostObserve`), step accounting (`Safepoint`), pointer rejection (`RejectPtr`), and CMTT |

> **Hard Prohibition:** `ComptimeBc` contains **no** `EVAL_EXPR_NODE` fallback instruction. All 166 legacy `ExprKind` semantics and all 20 `Pattern` semantics in `BodyIr` MUST lower 100% into the first-class `ComptimeBc` instructions above (with cold metadata/reflection/synthesis handled by dedicated VM helper opcodes `Reflect`, `BuildNominal`, `PublishLocalDef`).

#### Worked Lowering Walkthrough: `CompactMatchPlan` to `ComptimeBc`

Consider matching a native Flurry error-qualified result (`!ParseErr u32`) inside a comptime loop:

```flurry
enum ParseErr {
    UnexpectedEof,
    InvalidDigit,
}

pure comptime fn decode_or_default(res: !ParseErr u32) -> u32 {
    res! {
        error ParseErr.UnexpectedEof or error ParseErr.InvalidDigit => 0,
    }
}
```

In `BodyIr`, the `expr! { ... }` elimination compiles into `Op::Match` referencing a `CompactMatchPlan` whose decision DAG tests error-success vs error-tag equality. Lowering that `CompactMatchPlan` to `ComptimeBc` emits flat, linear register instructions with zero AST traversal:

```text
  pc=0: ErrIsOk    r1, r0               ; r1 = bool (true iff res is Ok)
  pc=1: JmpIfNot   r1, +3               ; if Err -> jump to pc=4
  pc=2: ErrPayload r2, r0               ; extract Ok u32 payload into r2
  pc=3: Return     r2                   ; fast return on Ok
  -- error path (pc=4):
  pc=4: ErrTagEq   r1, r0, const[ParseErr]
  pc=5: JmpIfNot   r1, +5               ; unreachable if exhaustive -> MatchFail
  pc=6: ErrPayload r3, r0               ; extract ParseErr variant into r3
  pc=7: MatchSwitch r3, wide_desc[0]    ; jump table: {UnexpectedEof: +1, InvalidDigit: +1}
  pc=8: Load       r2, const[0u32]      ; shared leaf for `or` pattern!
  pc=9: Return     r2
  pc=10: MatchFail                      ; defensive trap for exhaustive plan
```

Notice two properties of this lowering:
1. Both `ParseErr.UnexpectedEof` and `ParseErr.InvalidDigit` share the single leaf target at `pc=8`, matching the `or` pattern contract with zero code duplication;
2. Because every test is a flat register instruction, Tier-2 JIT can compile the surrounding loop directly to native branches without ever exiting to a pattern-matching interpreter.

#### 3.4.3 `ComptimeBc` Function Container Layout

```rust
/// Immutable Tier-1 bytecode compiled from a single AnalUnit (compiled once per DeclId
/// and shared lock-free across all Fcu worker threads).
pub struct ComptimeBc {
    /// Fixed-width 32-bit instruction stream.
    pub code: Box<[u32]>,
    /// Pre-encoded 64-bit ComptimeVal constant pool (JIT loads `[consts_ptr + idx*8]` directly
    /// with zero runtime conversion).
    pub consts: Box<[ComptimeVal]>,
    /// Variable-length operand descriptor pool (multi-arg calls, aggregate construction,
    /// MatchSwitch jump tables, HostObserve descriptors).
    pub wide_descs: Box<[u32]>,
    /// Pre-identified natural loop header metadata (accelerates Tier-2B loop planning).
    pub loop_headers: Box<[LoopHeaderMeta]>,
    /// Frame slot, parameter, and register watermark metadata.
    pub slot_count: u16,
    pub param_count: u16,
    pub max_reg: u8, // <= 32
    /// Cold side table mapping bytecode pc -> originating BodyIr ExprId (touched only on error
    /// to reconstruct SourceRange; never paged in on hot paths).
    pub source_map: Box<[ExprId]>,
    /// Cross-thread shared hotness counter (entry +16, back-edge +1) and Tier-2 deopt counter.
    pub hotness: AtomicU64,
    pub deopt_count: AtomicU32,
    /// Optional Tier-2 native code slots (Stage 2A Baseline / Stage 2B Loop-OSR),
    /// published atomically via OnceLock.
    pub native: OnceLock<Arc<CompiledNativeFn>>,
    pub native_osr: OnceLock<Arc<CompiledNativeFn>>,
}
```

**Why `consts: Box<[ComptimeVal]>` is pre-encoded:**
Every constant in a `ComptimeBc` function (`0u32`, `0xEDB88320u32`, `true`, `null`, interned `TermId` types/symbols, pre-rotated `f64` literals) is already encoded in its final 64-bit `ComptimeVal` representation when bytecode is compiled. Neither Tier 1 nor Tier 2 ever converts a `TermId` or literal at runtime during `Load`: Tier 2 emits a single memory load `mov rax, [r12_consts + imm12*8]`. Moreover, because `consts` is frozen alongside `ComptimeBc` and shared across threads, no `ArenaHandle` or `SlotRefId` is ever permitted in `consts`—only pure immediates, `RotatedF64`, and `IMM_TERM_ID` handles.

#### 3.4.4 `LoopHeaderMeta`, Linear-Scan Register Allocation, and Complete `BodyIr -> ComptimeBc` Lowering Map

To make Stage 2B Loop-OSR compilation sub-50 µs without rebuilding a full dominator tree on every compilation, the single-pass `BodyIr -> ComptimeBc` lowerer records compact natural-loop descriptors as it lowers `0x22 Loop` nodes:

```rust
/// Pre-identified natural loop descriptor recorded during BodyIr -> ComptimeBc lowering.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoopHeaderMeta {
    /// Bytecode pc of the loop header (target of one or more JmpBack instructions).
    pub header_pc: u32,
    /// Bytecode pc immediately following the loop body (first post-loop instruction).
    pub end_pc: u32,
    /// Bitmask of virtual registers r0..r31 written inside the loop body.
    pub written_regs_mask: u32,
    /// Bitmask of virtual registers r0..r31 live on entry to `header_pc`.
    pub live_in_regs_mask: u32,
    /// Nesting depth (0 = outermost; Stage 2B prioritizes innermost numeric loops first).
    pub depth: u16,
    /// Flags: BIT 0 = HAS_CALLS, BIT 1 = HAS_HOST_OBSERVE, BIT 2 = HAS_EFFECTS.
    pub flags: u16,
}
```

**Linear-scan register allocation and spill protocol:**
1. **Expression temporaries** allocate sequentially from the rotating pool `r0..r15` (and `r19..r28` for loop-carried `LocalIdx` bindings that never have their address/reference taken as a `SlotRef`).
2. **Mutable `ComptimeSlots`-backed locals** (any local passed as `ComptimeReference*` or mutated across closures) receive a dedicated `SlotCell` via `AllocateSlots`, accessed via `SlotRefNew` / `SlotRefRead` / `SlotRefWrite`.
3. **Spilling above 30 live values**: When all 30 allocatable registers are live simultaneously, the allocator selects the furthest-next-use register, spills it to a fresh index in `local_slots` (`StoreSlot` for index `< 4096`, `StoreSlotWide` for `4096..=65535`), and reloads it via `r16`/`r17` scratch registers when needed. Every instruction remains strictly 32 bits wide.

**Complete Category-by-Category `BodyIr -> ComptimeBc` Lowering Map (Zero `EVAL_EXPR_NODE`):**

| `BodyIr` Category | Lowered `ComptimeBc` Instruction Sequence | Notes |
|---|---|---|
| **A. Literals & Locals (`0x00..=0x11`)** | `LoadUnit`, `LoadTrue`, `LoadFalse`, `Load`, `LoadConstWide`, `Mov`, `LoadSlot` | All scalars & `TermId`s pre-encoded in `consts`; zero runtime interning |
| **B. Optionals, Errors & Effects (`0x12..=0x19`)** | `OptPresent`, `OptAbsent`, `ErrConvert`, `EffectPushHandler`, `EffectPopHandler`, `EffectRequest`, `EffectResume` | Effect handlers push compact frames onto `ComptimeVm::effect_handlers` |
| **C. Control Flow, Match & Calls (`0x1A..=0x2C`)** | `Jmp`, `JmpIf`, `JmpIfNot`, `JmpFar`, `JmpBack`, `MatchSwitch`, `EnumIs`, `OptIsPresent`, `ErrIsOk`, `ErrTagEq`, `CallDirect`, `CallFull`, `CallIndirect`, `CallIntrinsic`, `Return`, `ReturnUnit`, `Safepoint` | `CompactMatchPlan` DAG lowered directly to native branches; `Loop` back-edges emit `JmpBack` |
| **D. Aggregates, Fields & Closures (`0x2D..=0x3E`)** | `NewTuple`, `NewList`, `NewRecord`, `NewAnonRecord`, `NewObject`, `NewVariant`, `NewClosure`, `LoadField`, `StoreField`, `LoadNamedField`, `CallTraitMethod` | All transient aggregates allocate in `ComptimeArena` via `wide_descs` |
| **E. Arithmetic, Logic & BitVec (`0x3F..=0x63`)** | `Int*`, `Float*`, `Cmp*`, `TemplateEq`, `BitEq`, `Not`, `UnaryConv`, `BitIndex`, `BitConcat`, `BitSlice`, `BitWindow`, `BitAssign`, `BitUpdate`; `BitWritePtr` -> `RejectPtr` | Short-circuit `And`/`Or` lower to `JmpIfNot`/`JmpIf`; `sub[6:0]` encodes exact numeric domain |
| **F. Runtime Pointers (`0x64..=0x6A`)** | `RejectPtr` | Unconditionally traps with `VmError::PhaseMismatch` across all 3 tiers |
| **G. Types & Normal Forms (`0x6B..=0x75`)** | `TypeCtor`, `NormalFormCtor`, `TypeEqual`, `HostObserve` (when input unfrozen) | Never unfolds normal-form heads; zero `Tuple`/`meta.List` special cases |
| **H. Reflection & Synthesis (`0x76..=0x8F`)** | `Reflect`, `ListIndex`, `ListConcat`, `CompileError`, `EmitDiagnostic`, `BuildNominal`, `PublishLocalDef` | Cold metadata ops dispatch through `wide_descs` to `pt.ensure_*()` helpers |
| **I. Specs & CMTT (`0x90..=0x9A`)** | `QuoteCode`, `SpliceCode`, `Safepoint`, `Nop` (erased spec-only ops in non-spec mode) | `QuoteExpr` produces `IMM_CODE`; `SpliceExpr` invokes hygienic fragment splice |

---

### 3.5 Three-Tier Unified Execution Ladder (Tier 0 / Tier 1 / Tier 2 Zero-LLVM W^X `x86_64` OSR JIT)

In strict accordance with [staging-and-freezing.md](../staging-and-freezing.md), *comptime interpretation* and *comptime invocation* share **one single language semantics**. Execution tier transitions are strictly transparent optimizations—they MUST never alter language subsets, observable side effects, error diagnostics, or budget semantics.

```text
                      ┌──────────────────────────────────────────┐
                      │         ComptimeVm v2 Entry              │
                      └────────────────────┬─────────────────────┘
                                           │
         Small acyclic one-shot expr       │        Contains loops / hot calls / suspendable
       (!HAS_LOOPS && nodes <= 64)         │       (HAS_LOOPS || calls >= 2 || step mode)
               ┌───────────────────────────┴───────────────────────────┐
               ▼                                                       ▼
┌──────────────────────────────┐                        ┌──────────────────────────────┐
│  Tier 0: Direct &BodyIr      │                        │  Tier 1: 32-bit ComptimeBc   │
│  - 0 compile tax / 0 BC alloc│                        │  - O(N) lazy compile once    │
│  - Explicit stack + Val      │                        │  - Shared across all threads │
│  - ComptimeArena (0 pool)    │                        │  - 32 GP regs + local_slots  │
└──────────────────────────────┘                        │  - Zero EVAL_EXPR_NODE       │
                                                        │  - Full SuspendedVmFrame     │
                                                        └──────────────┬───────────────┘
                                                                       │ x86_64 && JIT != Off
                                                      hotness >= 64    │ (entry +16, backedge +1)
                                                    ┌──────────────────┘
                                                    ▼
                                     ┌──────────────────────────────┐
                                     │ Tier 2A: W^X Baseline + OSR  │◄───┐
                                     │ - Zero LLVM (<50µs emit)     │    │
                                     │ - Direct rel jumps + offsets │    │ JitExit::InterpretAt
                                     │ - Inline 57b JO & RotF64     │    │ (BigInt / Arena alloc /
                                     │ - Inline Safepoint budget    │────┼─► exact resume at Tier 1 pc)
                                     └──────────────┬───────────────┘    │
                                                    │ hotness >= 512     │
                                                    │ (deopt_count < 8)  │
                                                    ▼                    │
                                     ┌──────────────────────────────┐    │
                                     │ Tier 2B: Loop-Unboxed OSR    │────┘
                                     │ - 7 GP (I64/Bool) + 14 XMM   │
                                     │ - Zero tag shifts / 0 alloc  │
                                     │ - Exact exit/overflow rebox  │
                                     └──────────────────────────────┘
```

#### 3.5.1 Tier 0 — Direct `&BodyIr` Zero-Startup Interpreter

- **Target workload**: Tiny, acyclic, one-shot expressions that account for **>85%** of all comptime evaluations in ordinary Flurry builds—such as `Type.align_of(T)`, `std.mem.DecideAllocErr(allocator)`, `std.mem.is_default_allocator(allocator)`, simple `const` initializers, defaulted clause parameters, and trivial `inline when` branch conditions.
- **Zero-startup execution**: Tier 0 runs directly over `&BodyIr`'s flat `ops`/`data`/`tys`/`extra` slices using an explicit heap-reused evaluation stack (`Vec<Tier0WorkItem>` + `Vec<ComptimeVal>`)—never recursive Rust function calls, preventing host stack overflow on deeply nested expression trees. It shares the exact same 64-bit `ComptimeVal`, `ComptimeArena`, and `ComptimeSlots` as Tier 1 and Tier 2, incurring **0 ns bytecode compilation tax and 0 bytes of `ComptimeBc` allocation**.
- **Admission gate**: Tier 0 is chosen if and only if all of the following hold:
  1. `!body.header.flags.contains(BodyFlags::HAS_LOOPS)`;
  2. `body.ops.len() <= 64`;
  3. The entry is a synchronous one-shot evaluation (not an `eval_step` / `call_decl_step` suspendable continuation entry) and this `DeclId` has not yet crossed the Tier-1 warm threshold (`calls < 2`).
- **Seamless upward handoff**: If a Tier-0 expression invokes a `comptime fn` callee that has loops, has already compiled to `ComptimeBc`, or crosses `calls >= 2`, Tier 0 invokes that callee directly on Tier 1 (or Tier 2 if already hot) through the unified `VmFrame` stack, passing and receiving standard 64-bit `ComptimeVal` arguments and return values.
- **Exact step-accounting parity**: Tier 0 decrements `budget.steps_remaining` on every call and control-flow join using the exact same step count that Tier 1's `Safepoint` / `JmpBack` instructions emit, ensuring identical `StepBudgetExhausted` boundaries when a budget is tight.

#### 3.5.2 Tier 1 — Lazy Per-`DeclId` Shared 32-Bit `ComptimeBc` and Normalization Continuation

- **Compilation trigger and sharing**: The first time a `DeclId` hits `HAS_LOOPS`, reaches `calls >= 2`, or enters a suspendable stepping mode (`eval_step` / `call_decl_step`), the worker runs a microsecond-scale single-pass O(N) lowerer from `&BodyIr` to `ComptimeBc` and publishes it once into `Fcu`'s `OnceLock<Arc<ComptimeBc>>`. All subsequent invocations on every worker thread share that single immutable `Arc<ComptimeBc>` lock-free.
- **Full Normalization Continuation architecture**: Because elaboration and comptime evaluation are interleaved in Flurry ([elaboration.md](../elaboration.md), [staging-and-freezing.md](../staging-and-freezing.md)), a running `comptime fn` may encounter an unresolved inference variable (`MetaId`), an unready sibling type input, a pending trait obligation, or an unfrozen declaration. Rather than aborting and re-executing the entire expression from scratch (which would double-emit diagnostics, double-stage synthesized definitions, or blow up compilation time quadratically), `ComptimeVm` suspends at the exact bytecode instruction via `HostObserve`:

```rust
/// Self-contained `'static` snapshot of an active Tier-1 call frame.
pub struct BcActivation {
    pub bc: Arc<ComptimeBc>,
    pub pc: u32,
    pub regs: [ComptimeVal; 32],
    pub local_slots: Vec<ComptimeVal>,
    /// Destination register in the caller frame that receives this frame's return value.
    pub return_dst: u8,
}

/// Exact instruction-level resumption directive attached to a SuspendedVmFrame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResumeAction {
    /// Host resolved the observed dependency to a concrete ComptimeVal; write it to `dst`
    /// and advance to `pc + 1`.
    DeliverToReg { dst: u8 },
    /// Host published the waited-on declaration/trait/meta; re-execute the exact instruction
    /// at `inst_pc` (which had zero prior side effects) with output register `dst`.
    RetryInstruction { inst_pc: u32, dst: u8 },
}

/// Fully owned, `'static`, Send continuation parked inside `UnitElab::GoalQueue`.
/// Moves the evaluation's ComptimeArena intact (zero copies, zero dangling pointers because
/// ArenaHandle is index-based!).
pub struct SuspendedVmFrame {
    pub activations: Vec<BcActivation>,
    pub arena: ComptimeArena,
    pub slots: ComptimeSlots,
    pub budget: VmBudget,
    pub code_store: CodeStore,
    pub effect_handlers: Vec<ActiveEffectHandler>,
    pub wait_on: ObservationGoal,
    pub resume_action: ResumeAction,
}
```

**Step-by-step Normalization Continuation lifecycle:**
1. **Encountering an unready dependency in Tier 1**: Suppose a `comptime fn` has already run 400 loop iterations, mutated `self` via `ComptimeSlots`, and now executes `HostObserve` at `pc = 47` to inspect `meta.fields(T)` where `T` is currently a still-unsolved inference variable `MetaId(19)`.
2. **Zero-copy capture and parking**: `ComptimeVm` moves its entire call stack (`Vec<BcActivation>`), `ComptimeArena`, `ComptimeSlots`, remaining `VmBudget`, `CodeStore`, and active effect handler stack into a `SuspendedVmFrame` with `wait_on = ObservationGoal::MetaResolved(MetaId(19))` and `resume_action = ResumeAction::RetryInstruction { inst_pc: 47, dst: 5 }`. The frame is parked inside `UnitElab::GoalQueue`—consuming zero CPU and zero OS thread stack.
3. **Host resolution and wakeup**: Once unification resolves `MetaId(19)` to a concrete nominal `TermId`, `UnitElab` dequeues the `SuspendedVmFrame`, re-attaches `pt: &mut PerThread<'fcu>`, and resumes execution at `pc = 47`.
4. **Zero side-effect replay**: None of the preceding 400 loop iterations, `EmitDiagnostic` calls, or `BuildNominal` staged entries are re-executed. Execution continues seamlessly from `pc = 47` with identical registers, arena handles, slot mutations, and remaining step budget.
5. **Seamless Tier-2 `HostObserve` handoff**: If `HostObserve` is reached while executing inside Tier-2 native `x86_64` machine code (Stage 2A or Stage 2B), the native stub first flushes all dirty unboxed GP/XMM registers back into `regs`/`local_slots` in canonical tagged `ComptimeVal` format and returns `JitExit { kind: JitExitKind::HostObserve, pc, value: 0 }`. Tier 1 then executes the exact same suspension path at `pc`, producing a `SuspendedVmFrame` that is **100% isomorphic** to one produced by pure Tier-1 execution.

#### 3.5.3 Tier 2 — Zero-LLVM Lightweight W^X `x86_64` Baseline + Loop-OSR JIT

Inspired directly by `/home/fin/nessa2/engine/jit/` (`code_cache.rs`, `x86_64.rs`, `tier1.rs`, `tier2.rs`), `comptime_vm::jit` implements a self-contained, **zero-LLVM, zero-Cranelift** lightweight `x86_64` JIT compiler (~2,500–4,000 LOC total). Because it has no external compiler backend dependency, native code emission completes in **<50 µs** per function—fast enough to pay for itself inside a single compile-time loop during `luna check`.

##### 1. Strict W^X Bounded `CodeCache` (Owned Per `Fcu` Instance)

- **Hard memory ceiling**: Each `Fcu` owns one `CodeCache` capped by default at **`16 MiB`** (`DEFAULT_MAX_CODE_BYTES = 16 * 1024 * 1024`), configurable via `LUNA_COMPTIME_JIT_MAX_MB`. Execution mode is controlled via `LUNA_COMPTIME_JIT=auto|off|baseline|osr` (default `auto`).
- **Strict W^X (Write XOR Execute) lifecycle**: No virtual memory page in `CodeCache` is **ever** simultaneously writable and executable (`PROT_WRITE | PROT_EXEC` is forbidden at all times):
  - **Unix (Linux / macOS / BSD)**:
    1. Reserve page-aligned chunk via `mmap(null, len, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0)`;
    2. Copy finalized machine code bytes from the thread-local `Vec<u8>` assembler buffer into the mapped region;
    3. Permanently seal permissions via `mprotect(ptr, len, PROT_READ | PROT_EXEC)` (never reverting back to writable);
    4. Wrap in `ExecutableBuffer` (which unmaps via `munmap` on `Drop`).
  - **Windows**:
    1. Reserve page-aligned chunk via `VirtualAlloc(null, len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE)`;
    2. Copy finalized machine code bytes into the allocation;
    3. Permanently seal via `VirtualProtect(ptr, len, PAGE_EXECUTE_READ, &mut old_protect)` followed immediately by `FlushInstructionCache(GetCurrentProcess(), ptr, len)`;
    4. Wrap in `ExecutableBuffer` (which frees via `VirtualFree(..., MEM_RELEASE)` on `Drop`).
- **Lock-free concurrent execution**: Once sealed as read-execute, `ExecutableBuffer` is immutable and implements `Send + Sync`. Publishing `Arc<CompiledNativeFn>` into `ComptimeBc::native` / `ComptimeBc::native_osr` via `OnceLock` allows every worker thread in `Fcu` to invoke the compiled entry pointer with zero locks and zero synchronization overhead.
- **Graceful capacity fallback**: If reserving a new executable chunk would exceed `max_code_bytes` (16 MiB), `CodeCache::seal` returns `Err(JitError::CodeCacheFull)`. `ComptimeVm` silently keeps running the function on Tier 1—**never failing compilation or emitting a spurious error**.

##### 2. Two-Stage Native Compilation and Hotness Thresholds

**Hotness accounting rule (cross-thread atomic `ComptimeBc::hotness`):**
- Every function entry (`pc == 0`) executes `hotness.fetch_add(16, Relaxed)`;
- Every taken loop back-edge (`JmpBack` or any branch with `offset <= 0`) executes `hotness.fetch_add(1, Relaxed)`.
- Consequently, a hot function called 4 times crosses the Stage 2A threshold (`4 × 16 = 64`), and even a single-call function containing a loop crosses Stage 2A on its 48th iteration (`16 + 48 = 64`) and triggers instant Loop-OSR without waiting for the function to return!

**Stage 2A — Baseline Native + Instant Loop-OSR (Threshold: `hotness >= 64`):**
- Single-pass linear emission over `ComptimeBc::code` generating native `x86_64` SysV64 instructions, eliminating bytecode fetch/decode and indirect branch-predictor misses.
- Records a dense `pc_offsets: Box<[u32]>` table mapping every bytecode `pc` to its exact byte offset from the start of the native function body.
- **Zero-overhead instant OSR entry**: The function prologue inspects argument `rdx = entry_native_offset`:
  ```asm
  test rdx, rdx
  jz   .L_pc0
  lea  rax, [rip + .L_pc0]
  add  rax, rdx
  jmp  rax
  .L_pc0:
  ```
  When Tier 1 crosses `hotness >= 64` at loop back-edge `pc = L`, it compiles Stage 2A, reads `off = native.pc_offsets[L]`, and jumps straight into the compiled loop body on the very next iteration with all 32 `regs` and `local_slots` already live in memory.
- **Inline fast paths in Stage 2A**:
  1. **57-bit signed `IMM_I64_SMALL` (`low7 == 0x01`) and unsigned `IMM_U64_SMALL` / `IMM_USIZE_SMALL` arithmetic with hardware `JO` overflow guard**:
     Because a 57-bit signed integer `x` is stored in bits `[63:7]` as `(x << 7) | 0x01`, adding two encoded operands `(a << 7) | 0x01` and `(b << 7)` (after clearing the tag bit of the second operand with `and rcx, -128` = `0xFFFF_FFFF_FFFF_FF80`) executes in hardware 64-bit two's-complement arithmetic:
     ```asm
     ; Check both operands have low7 == IMM_I64_SMALL_TAG (0x01):
     mov  rax, [r13 + src1*8]
     mov  rcx, [r13 + src2*8]
     mov  edx, eax
     and  edx, 0x7F
     cmp  edx, 0x01
     jne  .L_slow_interpret_at_pc
     mov  edx, ecx
     and  edx, 0x7F
     cmp  edx, 0x01
     jne  .L_slow_interpret_at_pc
     ; In-place shifted addition: ((a << 7) | 0x01) + (b << 7) == ((a + b) << 7) | 0x01
     and  rcx, -128                  ; strip low7 tag -> pure (b << 7)
     add  rax, rcx                   ; hardware OF=1 iff (a + b) overflows signed 57-bit!
     jo   .L_slow_interpret_at_pc    ; exact deopt -> Tier 1 promotes to BoxedI64 or traps!
     mov  [r13 + dst*8], rax
     ```
     Notice how clean this trick is: hardware `add` sets `OF` **if and only if** the mathematical sum `a + b` exits `[-(1<<56), (1<<56)-1]`, and the tag `0x01` is preserved automatically without shifting back and forth! Subtraction uses the exact symmetric sequence (`and rcx, -128; sub rax, rcx; jo .L_slow`). Overflow jumps straight to `JitExit::InterpretAt(pc)` where Tier 1 either promotes to `ArenaObj::BoxedI64` (if still within 64-bit `i64`), traps with deterministic integer overflow (if fixed-width `i64` overflowed), or promotes to `ArenaObj::BigInt` (for arbitrary-precision `Integer`).
  2. **`RotatedF64` and `IMM_F64` inline SSE2 arithmetic**:
     ```asm
     ; Fast check for RotatedF64 (test al, 0b110; jnz):
     mov  rax, [r13 + src1*8]
     test al, 6
     jnz  .L_lhs_rot
     cmp  eax, 0x11                  ; +0.0 fast case (IMM_F64)
     jne  .L_slow_interpret_at_pc
     xorpd xmm0, xmm0
     jmp  .L_rhs
     .L_lhs_rot:
     ror  rax, 4                     ; exact IEEE-754 f64 bits
     movq xmm0, rax
     ; ... decode rhs into xmm1, execute addsd/subsd/mulsd/divsd xmm0, xmm1 ...
     movq rax, xmm0
     rol  rax, 4
     test al, 6                      ; result fits in RotatedF64?
     jz   .L_slow_repack_f64         ; handle ±0.0 / tiny float / BoxedF64 in Tier 1
     mov  [r13 + dst*8], rax
     ```
     Floating-point comparisons use `ucomisd`, handling unordered `NaN` results identically to IEEE-754 and Tier 0/1.
  3. **`Bool` checks, slot loads/stores, and control flow**:
     `Bool` validation checks `(raw as i32 & !0x80) == 0x19` (`TAG_FALSE = 0x19`, `TAG_TRUE = 0x99`); `JmpIf`/`JmpIfNot` test bit 7 directly (`test al, 0x80; jnz/jz`); `Load`, `LoadSlot`, `StoreSlot`, and `Mov` lower to single `[r12_consts + idx*8]` / `[r14 + slot*8]` / `[r13 + reg*8]` memory moves.
  4. **Inline `Safepoint` / `JmpBack` budget accounting**:
     Every `Safepoint` and `JmpBack` emits:
     ```asm
     sub  qword ptr [r12 + OFF_STEPS_REMAINING], 1
     jbe  .L_exit_budget_exhausted
     ```
     Because `JitRuntimeCtx.steps_remaining` is initialized from `VmBudget.steps_remaining` before entering native code and written back on every `JitExit`, Tier 2 performs **step-for-step identical budget accounting** to Tier 0 and Tier 1.

**Stage 2B — Natural Loop-Unboxed GP/XMM Specialization (Threshold: `hotness >= 512`, `MAX_DEOPTS = 8`):**
- **Loop analysis and planning**: Using the `loop_headers` metadata stored in `ComptimeBc`, Stage 2B performs CFG reachability analysis to identify innermost natural numeric loops, computes live-in / live-out / loop-carried definitions, and infers monomorphic unboxed scalar kinds (`I64`, `F64`, `Bool`) for each hot loop register/slot.
- **Conflict-free physical `x86_64` register partition**:

| Physical Register Group | Registers | Count | Assigned Role in Stage 2B |
|---|---|---:|---|
| **Dedicated Unboxed GP Pool** | `rbx`, `r8`, `r9`, `r10`, `r11`, `rsi`, `rdi` | **7** | Unboxed native 64-bit `i64` / `0 \| 1` `bool` loop variables |
| **Dedicated Unboxed XMM Pool** | `xmm0..xmm5`, `xmm8..xmm15` | **14** | Unboxed native IEEE-754 `f64` loop variables |
| **Instruction Scratch** | `rax`, `rcx`, `rdx`, `xmm6`, `xmm7` | **3 GP + 2 XMM** | Temporary operands, division `rdx:rax`, shifts `cl`, SSE2 scratch |
| **Fixed Trampoline Context** | `rbp`, `rsp`, `r12`, `r13`, `r14`, `r15` | **6** | Frame/stack pointers, `r12 = ctx`, `r13 = regs`, `r14 = slots`, `r15 = out_exit` |

- **Preheader & OSR entry unboxing**: At the loop preheader and at the OSR entry point, Stage 2B emits a compact guard checking that each specialized live-in `ComptimeVal` matches its expected tag (`IMM_I64_SMALL`, `RotatedF64`/`IMM_F64`, or `IMM_BOOL`), then unboxes all specialized variables once into their dedicated GP/XMM registers (`sar reg, 7` for `i64`; `ror reg, 4; movq xmm, reg` for `f64`; `shr reg, 7` for `bool`).
- **Pure native loop body**: Inside the hot loop, arithmetic, comparisons, and branches run as **untagged native `x86_64` integer and SSE2 instructions**—with zero tag checks, zero bit shifts, zero memory traffic to `regs[]`, and zero `ComptimeArena` allocations.
- **Exact reboxing and deopt stabilization**:
  - On normal loop exit, the epilogue reboxes live-out GP/XMM registers back into tagged `ComptimeVal`s in `[r13 + reg*8]` / `[r14 + slot*8]`.
  - If an unboxed integer operation overflows 57 bits (or 64 bits), hits a budget exhaustion at `Safepoint`, or encounters a `HostObserve` or cold helper call, the deopt stub reboxes every dirty unboxed register (values outside 57 bits are either preserved via raw exit state or re-executed cleanly at the exact triggering instruction `pc`), increments `ComptimeBc::deopt_count`, and exits to Tier 1 at `pc`.
  - Once `deopt_count` reaches **`MAX_DEOPTS = 8`**, `allow_tier2_osr` is cleared to `0` for that function so it remains stably on Stage 2A Baseline—preventing pathological compile/deopt oscillation on polymorphic loops.

##### 3. Trampoline ABI, `JitRuntimeCtx`, and Exact `JitExit` Return Protocol

```rust
/// Native JIT function entry signature (x86_64 SysV64 ABI):
///   rdi = ctx (*mut JitRuntimeCtx)             -> pinned in r12
///   rsi = regs_ptr (*mut u64, 32 x ComptimeVal)-> pinned in r13
///   rdx = entry_native_offset (0 = function entry pc=0; non-zero = OSR entry offset)
///   rcx = out_exit (*mut JitExit)              -> pinned in r15
///   (r14 is loaded in the prologue from [r12 + OFF_SLOTS_PTR] as local_slots base)
pub type JitEntryFn = unsafe extern "sysv64" fn(
    ctx: *mut JitRuntimeCtx,
    regs: *mut u64,
    entry_native_offset: u64,
    out_exit: *mut JitExit,
);

#[repr(C)]
pub struct JitRuntimeCtx {
    pub regs_ptr: *mut u64,
    pub slots_ptr: *mut u64,
    pub slots_len: usize,
    pub consts_ptr: *const u64,
    pub consts_len: usize,
    /// Remaining step budget (decremented in place by Safepoint, synchronized with VmBudget).
    pub steps_remaining: u64,
    /// Pointer to ComptimeBc::hotness atomic counter (incremented on Stage 2A back-edges
    /// and checked against >= 512).
    pub hotness_ptr: *const AtomicU64,
    /// Whether Stage 2A may trigger TierUp to Stage 2B (1 = allowed, 0 = capped or disabled).
    pub allow_tier2_osr: u8,
    pub _pad: [u8; 7],
}

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JitExitKind {
    /// Normal fall-through to the end of the instruction stream.
    Finished = 0,
    /// Terminated via Return / ReturnUnit; `value` holds the raw 64-bit ComptimeVal.
    Return = 1,
    /// Exact handoff back to Tier 1 at `pc` (covers BigInt promotion, ComptimeArena allocation,
    /// meta.* reflection, BuildNominal, function/effect calls, complex SlotRef projection,
    /// and Stage 2B loop deoptimization).
    InterpretAt = 2,
    /// Stage 2A loop back-edge crossed the 512 hotness threshold; Tier 1 compiles/fetches
    /// Stage 2B and immediately performs OSR at `pc`.
    TierUp = 3,
    /// Encountered HostObserve; Tier 1 observes the dependency at `pc` and constructs a
    /// SuspendedVmFrame if suspension is required.
    HostObserve = 4,
    /// Safepoint decremented steps_remaining to zero; Tier 1 emits deterministic
    /// StepBudgetExhausted using source_map[pc].
    BudgetExhausted = 5,
    /// Arithmetic divide-by-zero, shift out-of-range, RejectPtr, MatchFail, or similar trap;
    /// Tier 1 produces the exact VmError at `pc`.
    Trap = 6,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct JitExit {
    pub kind: u32,
    pub pc: u32,
    pub value: u64,
}
```

**SysV64 ABI and stack-frame discipline:**
- The prologue saves all SysV64 callee-saved registers used by the JIT (`rbp`, `rbx`, `r12`, `r13`, `r14`, `r15`), establishes a 16-byte aligned stack frame, pins `r12 = rdi`, `r13 = rsi`, `r14 = [r12 + OFF_SLOTS_PTR]`, `r15 = rcx`, and branches to `entry_native_offset`.
- Every exit path writes `(kind, pc, value)` into `[r15]` (`*mut JitExit`), restores `r15..rbp`, and executes `ret`. Because JIT code never calls arbitrary Rust functions directly during the fast path (all slow paths exit cleanly via `JitExit` back to the Rust Tier-1 loop), there is **no unwinding across JIT frames**, **no shadow-stack corruption**, and **no GC/safepoint frame-walking complexity**.

##### 4. `CodeCache` Rust API and Compile-Time `offset_of!` ABI Assertions

To guarantee that raw `x86_64` memory displacements in the assembler (`[r12 + OFF_STEPS_REMAINING]`, `[r15 + OFF_EXIT_PC]`) never diverge from Rust struct layout across compiler versions, `comptime_vm::jit::abi` enforces compile-time `offset_of!` assertions alongside the bounded W^X `CodeCache` interface:

```rust
pub const DEFAULT_MAX_CODE_BYTES: usize = 16 * 1024 * 1024; // 16 MiB W^X ceiling

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JitError {
    CodeCacheFull,
    OsMapFailed,
    OsProtectFailed,
    UnsupportedInstruction,
}

/// Sealed read-execute OS page mapping (never simultaneously writable and executable).
/// Safe to share across all Fcu worker threads once sealed.
pub struct ExecutableBuffer {
    ptr: *mut u8,
    len: usize,
}

unsafe impl Send for ExecutableBuffer {}
unsafe impl Sync for ExecutableBuffer {}

/// Immutable published native artifact stored inside `ComptimeBc::native` / `native_osr`.
pub struct CompiledNativeFn {
    pub buf: ExecutableBuffer,
    pub entry: JitEntryFn,
    /// Maps each bytecode `pc` -> byte offset from `.L_pc0` for instant OSR entry.
    pub pc_offsets: Box<[u32]>,
    pub stage: JitStage, // Baseline2A | LoopUnboxed2B
}

/// Per-Fcu bounded W^X executable allocator.
pub struct CodeCache {
    used_bytes: AtomicUsize,
    max_bytes: usize,
}

pub mod abi_offsets {
    use core::mem::offset_of;
    use super::{JitExit, JitRuntimeCtx};

    pub const OFF_REGS_PTR: i32        = offset_of!(JitRuntimeCtx, regs_ptr) as i32;
    pub const OFF_SLOTS_PTR: i32       = offset_of!(JitRuntimeCtx, slots_ptr) as i32;
    pub const OFF_CONSTS_PTR: i32      = offset_of!(JitRuntimeCtx, consts_ptr) as i32;
    pub const OFF_STEPS_REMAINING: i32 = offset_of!(JitRuntimeCtx, steps_remaining) as i32;
    pub const OFF_HOTNESS_PTR: i32     = offset_of!(JitRuntimeCtx, hotness_ptr) as i32;
    pub const OFF_ALLOW_TIER2_OSR: i32 = offset_of!(JitRuntimeCtx, allow_tier2_osr) as i32;

    pub const OFF_EXIT_KIND: i32       = offset_of!(JitExit, kind) as i32;
    pub const OFF_EXIT_PC: i32         = offset_of!(JitExit, pc) as i32;
    pub const OFF_EXIT_VALUE: i32      = offset_of!(JitExit, value) as i32;
}
```

##### 5. Additional Stage 2A / Stage 2B Native Emission Sequences

1. **57-bit unsigned `IMM_U64_SMALL` (`0x09`) / `IMM_USIZE_SMALL` (`0x59`) addition with carry check**:
   ```asm
   ; Both operands checked for low7 == tag (0x09 or 0x59):
   and  rcx, -128                   ; strip low7 tag -> (b << 7)
   add  rax, rcx                    ; hardware CF=1 iff (a + b) >= (1 << 57)!
   jc   .L_slow_interpret_at_pc     ; unsigned carry -> Tier 1 promotes to BoxedU64/BoxedUsize
   mov  [r13 + dst*8], rax
   ```
   Using the hardware Carry Flag (`jc`) for unsigned 57-bit tags mirrors the hardware Overflow Flag (`jo`) for signed 57-bit tags: a single 2-byte conditional jump detects exact 57-bit unsigned overflow with zero shifts.

2. **`JmpBack` combined Safepoint + Stage 2A -> Stage 2B `TierUp` check**:
   ```asm
   ; 1. Exact step-budget accounting (identical to Tier 0 and Tier 1):
   sub  qword ptr [r12 + OFF_STEPS_REMAINING], 1
   jbe  .L_exit_budget_at_pc
   ; 2. Hotness bump & Stage 2B TierUp probe (emitted in Stage 2A only):
   cmp  byte ptr [r12 + OFF_ALLOW_TIER2_OSR], 0
   je   .L_loop_head
   mov  rax, [r12 + OFF_HOTNESS_PTR]
   mov  rcx, 1
   lock xadd qword ptr [rax], rcx   ; or relaxed load/store on hotness_ptr
   cmp  rcx, 511                    ; crossed 512?
   jae  .L_exit_tier_up_at_head
   jmp  .L_loop_head
   ```

3. **Stage 2B Deopt Stub (Exact Reboxing Before Returning `JitExit::InterpretAt`)**:
   ```asm
   .L_deopt_at_pc_K:
     ; Rebox every live unboxed GP register back into [r13 + vreg*8]:
     ; (e.g. rbx holds unboxed i64 for vreg 3; check fits in signed 57-bit first!)
     mov  rax, rbx
     shl  rax, 7
     sar  rax, 7
     cmp  rax, rbx                  ; verify no 57-bit truncation
     jne  .L_deopt_wide_rebox
     shl  rax, 7
     or   rax, 0x01                 ; IMM_I64_SMALL_TAG
     mov  [r13 + 3*8], rax
     ; Rebox live unboxed XMM registers (e.g. xmm0 -> vreg 4):
     movq rax, xmm0
     rol  rax, 4
     test al, 6
     jz   .L_deopt_wide_rebox
     mov  [r13 + 4*8], rax
     ; Write JitExit { kind: InterpretAt (2), pc: K, value: 0 } and return cleanly:
     mov  dword ptr [r15 + OFF_EXIT_KIND], 2
     mov  dword ptr [r15 + OFF_EXIT_PC], K
     mov  qword ptr [r15 + OFF_EXIT_VALUE], 0
     jmp  .L_epilogue
   ```
   Crucially, the deopt stub runs **before** the overflowing instruction mutates its destination register, so every live register in the loop is guaranteed to still hold its valid pre-instruction value (which already passed the preheader 57-bit guard or previous iteration's 57-bit check). Re-executing `pc = K` in Tier 1 therefore computes the exact overflowing operation cleanly with zero lost state and zero duplicate side effects.

#### 3.5.4 Cross-Platform Gating and the `Tier0 == Tier1 == Tier2` Deterministic Equivalence Contract

- **Non-`x86_64` platforms**: The entire `comptime_vm::jit` native emitter and W^X allocator are gated behind `#[cfg(all(target_arch = "x86_64", any(unix, windows)))]`. On `aarch64` (Apple Silicon, ARM Linux), RISC-V, and WebAssembly hosts, `luna` compiles with zero platform-specific stubs and runs cleanly on Tier 0 + Tier 1.
- **Hard deterministic equivalence contract (`Tier0 == Tier1 == Tier2`)**:
  For **any** valid or invalid Flurry comptime program, forcing execution through all four test modes—`Tier0Only`, `Tier1Only`, `JitBaseline` (`LUNA_COMPTIME_JIT=baseline`), and `JitOsr` (`LUNA_COMPTIME_JIT=osr`)—MUST produce:
  1. **Bit-identical final `TermId`**: Including exact IEEE-754 `NaN` bit payloads, signed zeros (`+0.0` vs `-0.0`), arbitrary-precision `Integer`, exact `DecimalFloat`, arbitrary-width `BitVec`, and nominal/anonymous aggregates;
  2. **Identical `DepGraph` edges and `StagedSynthDefs`**: Exact same `Dependee` set and content-addressed `SynthDeclKey` stream;
  3. **Identical `VmError` kind, `SourceRange`, and budget boundaries**: Under identical `max_steps` and `max_arena_bytes` limits, every failure occurs on the exact same iteration and source span;
  4. **Isomorphic `SuspendedVmFrame` suspension traces and side-effect counts**: A JIT exit (`InterpretAt` / `HostObserve` / `TierUp`) MUST never replay an already-completed side effect (`EmitDiagnostic`, `BuildNominal`, or `ComptimeSlots` write).

| Differential Test Category | Required Equivalence Across `Tier0Only` / `Tier1Only` / `JitBaseline` / `JitOsr` |
|---|---|
| 57-bit boundary arithmetic (`(1<<56)-1 + 1`, `-(1<<56) - 1`) | Identical promotion to `BoxedI64` or deterministic `i64` overflow trap |
| IEEE-754 edge cases (`-0.0`, `1.0 / -0.0`, custom `NaN` payloads, subnormals `< 2^-511`) | Bit-for-bit identical `f64::to_bits()` after `freeze_to_term` |
| Tight loop hitting `max_steps` on iteration `K` | Identical `StepBudgetExhausted` at exact `source_map[pc]` on iteration `K` |
| Loop containing `HostObserve` + `self` mutation + `EmitDiagnostic` | Identical suspension point, single diagnostic emission, single mutation |
| Pointer op (`AddressOf` / `ReadPtr`) reached inside hot loop | Identical `VmError::PhaseMismatch` (`comptime has no pointers`) |
| Polymorphic loop deopting >= 8 times | Stabilizes in Stage 2A without altering final result or step count |

---

### 3.6 Direct `PerThread<'fcu>` On-Demand Resolution and Automatic `DepGraph` Accounting

`ComptimeVm` borrows `pt: &mut PerThread<'fcu>` and the worker's evaluation-local `ComptimeArena` directly (defined in [02-fcu-and-concurrency.md](02-fcu-and-concurrency.md)):

```rust
pub struct ComptimeVm<'pt, 'fcu> {
    pub pt: &'pt mut PerThread<'fcu>,
    /// Enclosing AnalUnit currently undergoing elaboration (every ensure_* automatically
    /// records a DepGraph edge from owner_unit -> dependee).
    pub owner_unit: AnalUnit,
    /// Active evaluation resource limits (max_arena_bytes / max_steps / max_call_depth / max_synth_defs).
    pub budget: VmBudget,
    /// Evaluation-local reclaimable arena (zero SemanticPool pollution in loops; O(1) reset on exit).
    pub arena: &'pt mut ComptimeArena,
    /// Unit-local mutable value slots (strictly pointer-free value-reference semantics).
    pub slots: ComptimeSlots,
    /// Unit-local transactional buffer for synthesized declarations (rolls back cleanly on failure).
    pub staged_synth: &'pt mut StagedSynthDefs,
    /// Unit-local diagnostic sink (merged deterministically into owner_unit).
    pub diagnostics: &'pt mut Vec<EmittedDiagnostic>,
    /// Implicit call-site context (non-None only when ImplicitQuery is active; disables pure memoization).
    pub implicit_call_site: Option<ImplicitCallSite>,
    /// Active call stack (unifies Tier 0 and Tier 1/2 frames and feeds SuspendedVmFrame snapshots).
    frames: Vec<VmFrame>,
    /// Tracks whether the active call still qualifies for pure MemoizedCall caching
    /// (flipped to false on any side effect, implicit query, or non-freezable input).
    allow_memoize: bool,
}
```

#### Zero-Copy On-Demand Resolution Table and Automatic `DepGraph` Registration

| Operation Encountered by VM | `PerThread<'fcu>` Query Invoked | Automatically Recorded `DepGraph` `Dependee` | Legacy Overhead Eliminated |
|---|---|---|---|
| Calling a `comptime fn` (`decl`) | `pt.ensure_decl_sig(decl)` + `pt.ensure_comptime_body(decl)` | `Dependee::DeclSig(decl)` + `Dependee::FnBody(decl)` | Eliminates `required_source_closure` + `clone_function` |
| Reading a top-level `const` (`decl`) | `pt.ensure_const_val(decl)` | `Dependee::ConstVal(decl)` | Eliminates redundant constant re-evaluation and closure gathering |
| Inspecting nominal struct/enum fields (`meta.*` / `NominalType`) | `pt.ensure_nominal_header(decl)` | `Dependee::NominalHeader(decl)` | Eliminates whole-package `structs`/`enums` snapshot cloning |
| Querying `size_of` / `align_of` / `field_offset_of` | `pt.ensure_nominal_layout(decl)` | `Dependee::NominalLayout(decl)` | Eliminates `sync_nominal_layouts` and full-package layout recomputation |
| Trait method dispatch / `AssociatedValue` | `pt.resolve_trait_impl(trait_id, head, args)` + `pt.ensure_trait_assoc(impl_id, member)` | `Dependee::ImplSet(trait_id, head)` + `Dependee::TraitAssoc(impl_id, member)` | Eliminates `required_trait_world` (formerly 1.24M `Vec<Term>::clone` calls) |
| Reading attributes (`DefinitionAttributes` / `StructFieldAttributes`) | `pt.ensure_decl_attrs(decl)` | `Dependee::DeclAttrs(decl)` | Eliminates `attribute_demands` callback closures and full-table clones |
| Expanding a type alias (`CheckTypeAlias`) | `pt.ensure_alias_contract(decl)` | `Dependee::DeclSig(decl)` | Eliminates `alias_contracts.values_snapshot()` |
| Querying `BoundedStackBytes(fn_val)` | `pt.ensure_fn_verify(target)` (reads `FnVerificationSummary.stack_bytes`) | `Dependee::FnSummary(target)` | Eliminates `retain_bounded_stack_targets` full-closure cloning |
| Dependency cycle detection | `pt`'s single-flight wait-edge graph (see [02-fcu-and-concurrency.md](02-fcu-and-concurrency.md)) | — | Deterministic cross-thread cycle diagnostics; guaranteed deadlock-free |

> **Core Invariant:** `ComptimeVm` **never** bypasses `pt.ensure_*()` to peek directly into unfinished `Fcu` tables. Because every cross-declaration read enters through `PerThread<'fcu>`'s single-flight gate:
> 1. The incremental dependency graph `DepGraph` is **automatically 100% complete**—no comptime-triggered dependency can silently escape tracking and cause stale incremental builds;
> 2. Under concurrent execution, `threads=1` and `threads=N` always observe identical frozen declaration snapshots and identical deterministic cycle errors.

**Single-Flight Cycle Detection Walkthrough:**
Suppose constant `A` evaluates `comptime fn f()` which reads constant `B`, while constant `B` evaluates `comptime fn g()` which reads `A`. On a 16-core machine, Thread 1 claims `AnalUnit::ConstVal(A)` and Thread 2 simultaneously claims `AnalUnit::ConstVal(B)`.
- Thread 1 executes `f()` inside `ComptimeVm` and calls `pt.ensure_const_val(B)`, registering a wait-edge `ConstVal(A) -> ConstVal(B)` in `Fcu`'s single-flight graph and parking.
- Thread 2 executes `g()` inside `ComptimeVm` and calls `pt.ensure_const_val(A)`. Before parking, `PerThread::ensure_*` checks the wait-edge graph, detects the cycle `ConstVal(B) -> ConstVal(A) -> ConstVal(B)`, breaks the cycle deterministically using the canonical minimum `AnalUnitId` order, wakes Thread 1 with the cycle diagnostic handle, and prevents any thread deadlock—producing the exact same diagnostic regardless of which thread reached the cycle first.

---

### 3.7 Cross-Thread Pure Comptime Memoization (`Key::MemoizedCall`)

#### 3.7.1 Memoization Key and Storage Layout

In `SemanticPool` ([01-semantic-pool.md](01-semantic-pool.md)) and `Fcu::ComptimeMemoTable`, pure compile-time function calls share a unified lock-free memoization cache. Crucially, memoization strictly obeys the **boundary interning invariant**: `freeze_to_term` is invoked *only* at the cache lookup/insertion boundary, while every intermediate value computed inside the callee remains inside the evaluation's private `ComptimeArena` and is reclaimed in O(1) upon return.

```rust
/// Canonical memoization key stored in SemanticPool / Fcu::ComptimeMemoTable
/// (strictly limited to `pure comptime fn` with closed, freezable arguments).
pub struct MemoizedCallKey {
    /// Target comptime function declaration ID (already phase- and purity-checked).
    pub func: DeclId,
    /// Canonicalized argument TermId slice (`SliceId` in SemanticPool; includes both
    /// type arguments and value arguments in canonical parameter order).
    pub args: SliceId,
    /// Target layout fingerprint tag (0 = target-independent; non-zero = target-sensitive,
    /// set automatically when evaluation queries size_of / align_of / usize / isize layout).
    pub target_tag: u16,
    /// Reserved mode/ABI flags.
    pub flags: u16,
}

/// Published memoization entry (atomically published; lock-free concurrent reads across all workers).
pub struct MemoizedCallEntry {
    pub result: TermId,
    /// Exact step count consumed by the original execution. Cache hits MUST still debit
    /// `steps_spent` from the caller's VmBudget to preserve deterministic budget semantics!
    pub steps_spent: u32,
    /// Slice of transitive `Dependee` edges accessed during the original execution.
    /// Cache hits bulk-merge `deps` into the current `owner_unit`'s DepGraph so incremental
    /// compilation never drops transitive dependencies!
    pub deps: DepSliceId,
}
```

**Why `steps_spent` and `deps` are mandatory on every cache hit:**
1. **Deterministic step budgets under concurrency (`steps_spent`)**: Suppose `AnalUnit` X calls a heavy `pure comptime fn f(100)` that consumes 50,000 steps. If Worker A evaluates `f(100)` on a cold cache while Worker B hits the warm cache, skipping the step deduction on Worker B would make whether `AnalUnit` Y exceeds `max_steps` depend on thread scheduling race order! By recording `steps_spent` in `MemoizedCallEntry` and debiting `budget.consume(entry.steps_spent)` on every hit, `threads=1` and `threads=N` enforce identical budget failures.
2. **Transitive incremental soundness (`deps`)**: Suppose `pure comptime fn layout_checksum(T)` inspects `meta.fields(T)` (recording `Dependee::NominalHeader(T)` and `Dependee::NominalLayout(T)`). When a second caller `AnalUnit` Z hits `MemoizedCall` for `layout_checksum(T)`, Z never executes the callee body—so without replaying `entry.deps`, Z's `DepGraph` would miss its transitive dependency on `T` and fail to recompile when a field is added to `T`. Bulk-merging `entry.deps` into `owner_unit`'s dependency set takes O(`|deps|`) flat copies and guarantees 100% incremental soundness.

#### 3.7.2 Strict Purity and Cache Admission Gate

A call may read from and insert into `MemoizedCall` **if and only if all six conditions hold simultaneously**:

1. **Declared purity (`pure comptime fn`)**: The target `func` MUST be declared `pure comptime fn`. Non-pure `comptime fn` invocations **never** consult or populate `MemoizedCall`, obeying [staging-and-freezing.md](../staging-and-freezing.md): an invocation whose execution is semantically observable cannot be elided merely because a previous invocation returned an identical value.
2. **Closed, freezable arguments**: Every argument MUST freeze cleanly via `freeze_to_term` into a canonical `TermId`—meaning zero `IMM_SLOT_REF` references (no mutable value-reference parameters), zero `IMM_CODE` handles, zero `IMM_ABSTRACT_PARAM` placeholders, and zero unsubstituted free `MetaId` inference variables.
3. **No implicit call-site dependency**: `implicit_call_site.is_none()`. Any callee observing caller file path, line number, column, or call-site span via `ImplicitQuery` cannot be cached under argument values alone.
4. **Side-effect-free execution (`allow_memoize == true`)**: Throughout callee execution, `allow_memoize` MUST remain `true`. Triggering `EmitDiagnostic`, `BuildNominal` (`BuildStruct`/`BuildNewtype`/`BuildEnum`), `PublishLocalDef`, or `ImplicitQuery` immediately sets `allow_memoize = false` for the active call frame (and propagates upward to enclosing frames).
5. **Clean, freezable return**: The callee exits normally without error (`Ok(val)`), and `freeze_to_term` succeeds in canonicalizing `val` to a closed `TermId`.
6. **Automatic target-sensitivity tagging**: If the callee executes `TypeLayout` (`size_of`, `align_of`, `stride_of`, `bit_width_of`, `field_offset_of`) or any target-width-dependent `usize`/`isize` conversion, the VM sets `target_sensitive = true` and publishes the entry under `target_tag = fcu.target_tag()`. Otherwise `target_tag = 0`, allowing target-independent pure computations (such as mathematical constants, lookup tables, or structural type computations) to be shared across cross-compilation targets.

#### 3.7.3 Seamless Compatibility with Custom `ComptimeEq` / `ComptimeHash` Types

One rationale for the legacy standalone `comptime_executor` crate was that a compiler cannot blindly substitute Rust structural equality when a user type defines a custom `pure comptime trait ComptimeEq` and `ComptimeHash` (for example, a rational number type where `2/4 == 1/2` or a canonicalized set). `ComptimeVm v2` handles this cleanly with a two-level lookup inside `comptime_vm::memo` (~80 LOC), allowing `comptime_executor` to be deleted completely:

- **Fast path (>99.9% of all calls)**: For every built-in type (`Type`, fixed-width scalars, `Integer`, `Float`, `BitVec`, `str`, `Symbol`, `Tuple`, `meta.List`, and ordinary nominal aggregates whose `ComptimeEq` is structural), `ComptimeEq` coincides exactly with canonical `TermId` identity in `SemanticPool`. Lookups resolve in O(1) via `Key::MemoizedCall { func, args, target_tag, flags }` with **zero VM re-entry**.
- **Custom-equivalence slow path (triggered only when an argument type implements non-derived custom `ComptimeEq`)**:
  - By reflexivity of `ComptimeEq`, structural `TermId` identity strictly implies custom equivalence (`a ==_struct b => a ==_ComptimeEq b`), so a Level-1 `TermId` hit is **always sound**;
  - Only when Level 1 misses *and* at least one parameter type carries a custom `ComptimeEq` implementation does `comptime_vm::memo` compute `ComptimeHash` to probe a secondary bucket and invoke `ComptimeVm` to test `ComptimeEq` against bucket candidates;
  - To prevent infinite recursion if a user's `ComptimeEq` or `ComptimeHash` implementation transitively calls back into the same memoized function, `comptime_vm::memo` guards the secondary lookup with a thread-local `forming_key` re-entrancy set; re-entrant probes bypass memoization cleanly.

```flurry
-- Example of a user type with custom compile-time equivalence (pointer-free `self`).
struct Rational {
    num: i64,
    den: i64,
}

pure comptime trait ComptimeEq {
    pure comptime fn eq(self, other: Self) -> bool;
}

comptime impl ComptimeEq for Rational {
    pure comptime fn eq(self, other: Rational) -> bool {
        self.num * other.den == other.num * self.den
    }
}

-- `scale_unit(Rational { num: 1, den: 2 })` hits Level 1 in O(1) on repeat calls with `(1, 2)`.
-- Calling with `(2, 4)` misses Level 1, probes Level 2 via ComptimeHash + ComptimeEq,
-- matches `(1, 2)`, replays `steps_spent` + `deps`, and reuses the canonical TermId.
```

#### 3.7.4 Synergy with Flurry's Runtime-Dependent Allocator Paradigm

Per [AGENTS.md](../../../AGENTS.md) §5 and [runtime-dependent-types.md](../runtime-dependent-types.md), Flurry's standard allocating containers (`Vec`, `String`, `Box`, `JsonDoc`) carry their allocator through an optional default type parameter paired with a runtime-dependent `quote` parameter, and eliminate `AllocErr` statically when the allocator is the default global allocator:

```flurry
-- Idiomatic Flurry container signature using runtime-dependent allocator & zero-AllocErr elimination.
fn try_reserve_slots(
    len: usize,
    extra: usize,
) -> !std.mem.DecideAllocErr(allocator) usize
where
    .A: Type = std.mem.DefaultAllocator,
    requires A :- std.mem.Allocator,
    quote .allocator: lift *A = std.mem.DefaultAllocator.default,
{
    let total = len + extra;
    std.mem.deliver_alloc<allocator>(alloc_raw(allocator, total))
}
```

Every container method signature invokes three `pure comptime fn` helpers from `std.mem`:
- `std.mem.Id<allocator>`
- `std.mem.is_default_allocator(allocator)`
- `std.mem.DecideAllocErr(allocator)`

Combined with de Bruijn `Hole(u16)` canonicalization from [01-semantic-pool.md](01-semantic-pool.md):
1. **Default global allocator (`std.mem.DefaultAllocator.default`)**: Across the entire process and all worker threads, `std.mem.DefaultAllocator.default` has a single canonical `TermId`. Therefore `DecideAllocErr(std.mem.DefaultAllocator.default)` evaluates **exactly once per build**, returning `![]` (empty error row), and tens of thousands of subsequent container method checks hit `MemoizedCall` in **~15 ns O(1)**.
2. **Custom local allocators**: Every distinct local allocator variable at every call site canonicalizes its core type argument to `Hole(0)`. Because `Id<Hole(0)> != Id<DefaultAllocator.default>`, `DecideAllocErr(Hole(0))` likewise evaluates **exactly once across all call sites in the entire project**, returning `![AllocErr]`, and hits `MemoizedCall` in ~15 ns for every custom-allocator call site thereafter.
3. **Measured impact**: This synergy alone eliminates **over 70%** of the legacy `prepare_required_root` invocations observed on `complex/flurry`.

---

### 3.8 Reflection (`meta.*`), Transactional Type Synthesis (`Build*` / `PublishLocalDef`), and CMTT (`quote` / `splice`)

#### 3.8.1 Reflection Intrinsics (`meta.*`)

Every reflection operation—all 26 `ReflectUnary` sub-ops, 6 `ImplicitQuery` sub-ops, 7 `EnumStructure` sub-ops, `TypeLayout`, `TypeId`, `TypeName`, `StructFieldType`, and `VariantFieldType`—reads directly from `Fcu`'s frozen read-only tables through `pt.ensure_*()`:

| Reflection Family | `PerThread<'fcu>` Query | Allocation & Pool Behavior |
|---|---|---|
| `StructFieldTypes(T)` / `StructFieldNames(T)` / `RecordFieldTypes(T)` / `RecordFieldNames(T)` | `pt.ensure_nominal_header(decl)` | Constructs transient `ArenaObj::List` inside `ComptimeArena` (iterating `meta.fields(T)` in a loop performs **0 `SemanticPool` writes**!) |
| `TypeLayout(size_of \| align_of \| stride_of \| bit_width_of \| field_offset_of, T)` | `pt.ensure_nominal_layout(decl)` | Returns 64-bit `IMM_USIZE_SMALL` directly (zero allocation) and marks the active frame `target_sensitive = true` |
| `DefinitionAttributes(T)` / `StructFieldAttributes(T)` / `EnumVariantAttributes(T)` | `pt.ensure_decl_attrs(decl)` | Returns frozen attribute descriptors; registers `Dependee::DeclAttrs(decl)` |
| `StructFieldSpans(T)` / `RecordFieldSpans(T)` / `DeclarationSpan(T)` / `EnumVariantSpans(T)` / `EnumVariantFieldSpans(T)` | Cold `Fcu.decl_spans[decl]` | Faults cold span pages only when a program actually evaluates a span-reflection query |
| `BoundedStackBytes(fn_val)` | `pt.ensure_fn_verify(target)` | Reads `FnVerificationSummary.stack_bytes` directly without cloning the callee's IR |

**Example: Zero-Pool-Pollution Compile-Time Field-Size Audit**

```flurry
pure comptime fn total_field_bytes(T: Type) -> usize {
    let field_tys = meta.struct_field_types(T);
    var acc: usize = 0;
    var i: usize = 0;
    while i < field_tys.len() {
        acc = acc + Type.size_of(field_tys[i]);
        i = i + 1;
    }
    acc
}
```

During execution:
- `meta.struct_field_types(T)` calls `pt.ensure_nominal_header(T)`, records `Dependee::NominalHeader(T)`, and builds `field_tys` inside `ComptimeArena`;
- Each `Type.size_of(field_tys[i])` calls `pt.ensure_nominal_layout(field_i)`, records `Dependee::NominalLayout(field_i)`, marks `target_sensitive = true`, and returns an inline `IMM_USIZE_SMALL`;
- The entire loop writes **0 bytes to `SemanticPool`**, returns a single `IMM_USIZE_SMALL` frozen once at exit, caches under `target_tag = fcu.target_tag()`, and reclaims `field_tys` in O(1) via `ComptimeArena::reset()`.

#### 3.8.2 Transactional Type Synthesis (`BuildStruct` / `BuildNewtype` / `BuildEnum` / `PublishLocalDef` / `derive`)

In the legacy compiler, synthesizing a type or trait implementation incremented a global `definition_identities` counter and mutated `Checker.structs`, `Checker.enums`, and `Checker.implementations` in place. That design made parallel elaboration race-prone, prevented speculative rollback during overload/candidate resolution, and invalidated `RequiredWorldEpoch` on every single synthesized item.

`ComptimeVm v2` replaces global mutation with **unit-local transactional staging plus content-addressed deterministic publication**:

1. **Content-Addressed Deterministic Identity (`SynthDeclKey`)**:

```rust
pub struct SynthDeclKey {
    /// Deterministic AnalUnit that initiated the synthesis.
    pub owner_unit: AnalUnit,
    /// Deterministic per-unit sequence number (completely independent of thread scheduling!).
    pub site_seq: u32,
    /// Struct | Newtype | Enum | LocalImpl | LocalFn.
    pub kind: SynthDeclKind,
    /// 128-bit hash of the canonicalized descriptor (name, field names & TermIds,
    /// variants, and captured TermIds).
    pub canonical_hash: Hash128,
}
```

2. **Unit-Local Transactional Staging (`StagedSynthDefs`)**:
   - `Op::BuildNominal` (`BuildStruct`, `BuildNewtype`, `BuildEnum`) and `Op::PublishLocalDef` validate the descriptor, verify field/variant well-formedness, precompute preliminary layout metadata, and allocate a unit-local provisional handle inside `UnitElab`'s `StagedSynthDefs`.
   - **Read-your-own-writes visibility**: Within the same `ComptimeVm` execution, subsequent reflection (`meta.fields`, `Type.size_of`) or construction (`ConstructStruct`, `ConstructEnum`) instructions consult `staged_synth` first before falling back to `Fcu`. A single `comptime fn` can therefore synthesize a new struct and immediately reflect over or instantiate it before returning.
   - **Zero-cost speculative rollback**: If synthesis occurs inside a speculative candidate probe ([candidate-solving.md](../candidate-solving.md)) guarded by `LocalUndoLog`, or if comptime evaluation aborts partway through via `CompileError` or budget exhaustion (`StepBudgetExhausted` / `ArenaBudgetExhausted` / `SynthDefBudgetExhausted`), the compiler simply truncates or drops `StagedSynthDefs`. **Global `Fcu` and `SemanticPool` remain 100% unpolluted.**
3. **Atomic Idempotent Commit and Incremental Stability**:
   - Only when the enclosing `AnalUnit` succeeds and freezes its final result does it invoke `pt.commit_staged_synth_defs(owner_unit, staged)`.
   - `Fcu` registers each entry into `Fcu.synth_decls` keyed by `SynthDeclKey` (using `OnceLock` idempotent deduplication) and publishes any synthesized `impl`s into the package's incremental `ImplIndex`.
   - **Incremental stability**: If an upstream file edit triggers re-elaboration of `owner_unit` and synthesis produces the same `SynthDeclKey`, the assigned `DeclId` and `TermId` remain bit-identical, causing **zero cascade invalidation** in downstream callers!

**Walkthrough: Speculative Candidate Rollback with `BuildStruct`**
Suppose call-site overload resolution tests Candidate A and Candidate B:
1. Candidate A opens a `LocalUndoLog` checkpoint (`staged_len = 0`), evaluates a `comptime fn` that stages a synthesized helper struct (`site_seq = 0`) in `staged_synth`, and then fails a downstream trait bound check.
2. `LocalUndoLog` rolls back `staged_synth.truncate(0)` in O(1); `Fcu.synth_decls` never saw the provisional struct.
3. Candidate B succeeds without staging anything (or stages its own struct at `site_seq = 0`), commits cleanly, and publishes deterministic `SynthDeclKey`s identical across `threads=1` and `threads=N`.

#### 3.8.3 CMTT (`quote` / `splice` / `CodeGenerator` / `PatternGenerator`)

Contextual Modal Type Theory (CMTT) code and pattern generation is integrated as a first-class, package-free citizen of `BodyIr` and `ComptimeVm v2`:

1. **`BodyFragment` and `PatternFragment` Code Witnesses (Zero `nir::Package`)**:
   `ExpressionCode` and `PatternCode` no longer hold `Arc<nir::Expr>` trees or `BTreeMap<LocalId, Term>` maps. Instead they wrap immutable `Arc<BodyFragment>` and `Arc<PatternFragment>` values built directly on top of flat SoA `BodyIr` and `PatternStore`:

```rust
pub struct BodyFragment {
    /// Reuses the exact same flat SoA BodyIr layout (including local locals, patterns, expansions).
    pub ir: BodyIr,
    /// Free runtime context bindings: `(fragment_local, ty)` sorted by dense LocalIdx.
    pub context: Box<[(LocalIdx, TypeRef)]>,
    /// Explicit external ports: `(port_name, fragment_local, opt_default_caller_local)`.
    pub ports: Box<[(SymId, LocalIdx, LocalIdx)]>,
    pub result_ty: TypeRef,
}

pub struct PatternFragment {
    pub patterns: PatternStore,
    pub guard_ir: Option<BodyIr>,     // Present only when Pattern::Guard or Pattern::Then occurs
    pub root: PatId,
    pub subject_ty: TypeRef,
    pub outputs: Box<[(SymId, LocalIdx, TypeRef)]>,
}
```

2. **Eliminating `code_storage_metadata()` Fake-Package Construction**:
   - `validate_runtime_interface` takes `pt: &mut PerThread<'fcu>` directly and calls `pt.ensure_nominal_header` to verify that every port type and `result_ty` contains no comptime-only storage. This completely deletes `cmtt.rs:42`, which previously fabricated a throwaway `nir::Package` on every single code-interface check.
3. **Pure Local Hygienic Splicing (Zero Global Cursors)**:
   When `Op::SpliceExpr` or a `quote fn` template splices a `BodyFragment` into a target function's `BodyIrBuilder`:
   - **Step 1 — O(L) linear `LocalIdx` shift**: Let `local_base = builder.locals.len() as u32`. Every non-port local `l` inside `fragment.ir` shifts linearly to `LocalIdx(local_base + l.0)`—requiring **zero `HashMap<LocalId, LocalId>` allocation** and guaranteeing fresh hygienic identities by construction!
   - **Step 2 — Port rewiring**: Every port `(port_sym, frag_local, _)` in `fragment.ports` maps directly to the caller's actual `LocalIdx` supplied at the splice site (or its resolved default local).
   - **Step 3 — Expression & pattern rebasing**: Fragment `ops`/`data`/`tys`/`extra` and `patterns` append contiguously onto `builder`, rebasing internal `ExprId`, `PatId`, `ExtraIdx`, and `MatchPlanIdx` by simple constant integer offsets (`expr_base`, `pat_base`, `extra_base`, `plan_base`).
   - **Step 4 — Local expansion-table relocation**: Let `exp_base = builder.expansions.len() as u32`. `fragment.ir.expansions` is appended to `builder.expansions`, and every `SourceRange::generated(idx)` inside the spliced nodes is relocated to `SourceRange::generated(exp_base + idx)`.
   - **Zero global mutable state**: This completely deletes `quote_identity_cursor`, `next_temporary_binding`, and `Package.expansion_sources`. Every function using CMTT `'(...)` quotations elaborates 100% thread-independently in parallel, and incremental cache hashes never shift due to unrelated upstream quotations.
4. **`CodeGenerator` and `PatternGenerator` as Standard `AnalUnit`s**:
   - `AnalUnit::CodeGenerator(decl)` freezes its signature and template `BodyFragment` once in `Fcu`.
   - At each call site, `UnitElab` invokes `ComptimeVm` with `IMM_CODE` handles (`CodeStore`), runs the generator, and hygienically splices the returned `BodyFragment` or `PatternFragment` into the caller's `BodyIrBuilder`.
   - **Post-expansion invariant**: Once elaboration finishes a runtime `BodyIr`, **zero** `Op::SpliceExpr` and **zero** `PatOp::CodeEvidence` nodes remain anywhere in the body; downstream `FnVerify` and `Iir` consume ordinary flat `BodyIr` with full hygienic spans intact.

**Idiomatic Flurry CMTT Quotation & Splice Example:**

```flurry
-- A compile-time code generator constructing a contextualized expression using `'(...)`.
-- Ports `acc` and `delta` are validated via `pt.ensure_nominal_header` (zero fake Package).
comptime fn emit_clamped_step(
    bound_code: < |- u32 >,
) -> < acc: u32, delta: u32 |- u32 > {
    '(do { let next = acc + delta; let bound = ~<bound_code>; if next > bound { bound } else { next } })
}
```

When spliced into a runtime caller, the internal `let next` binding receives a shifted local `LocalIdx(local_base + next_idx)` so it can never capture or shadow any `next` variable in the caller, its `SourceRange` records the local expansion entry in `builder.expansions`, and the finalized runtime `BodyIr` contains only standard `Let`, `IntAdd`, `IntGt`, and `If` nodes.

**Linear O(N + L) Hygienic Splicing Algorithm (Zero `HashMap`, Zero Global Cursors):**

```rust
/// Hygienically splices an immutable `BodyFragment` into `dst: &mut BodyIrBuilder`
/// in strictly linear time without allocating a HashMap or mutating any global cursor.
pub fn splice_body_fragment(
    dst: &mut BodyIrBuilder,
    frag: &BodyFragment,
    port_actuals: &[(SymId, LocalIdx)],
    splice_call_site: SourceRange,
    generator_decl: DeclId,
) -> ExprId {
    let frag_locals_len = frag.ir.locals.len();
    let mut local_remap = vec![LocalIdx::NONE; frag_locals_len];

    // Pass 1: Bind explicit ports directly to caller locals (zero copy).
    for &(port_sym, frag_local, default_local) in &frag.ports {
        let actual = port_actuals
            .iter()
            .find_map(|&(sym, loc)| (sym == port_sym).then_some(loc))
            .unwrap_or(default_local);
        local_remap[frag_local.0 as usize] = actual;
    }

    // Pass 2: Assign fresh hygienic LocalIdx linearly to all non-port fragment locals.
    for (idx, meta) in frag.ir.locals.iter().enumerate() {
        if local_remap[idx] == LocalIdx::NONE {
            let fresh = LocalIdx(dst.locals.len() as u32);
            dst.locals.push(*meta);
            local_remap[idx] = fresh;
        }
    }

    // Pass 3: Append fragment expansion origins locally and record the splice boundary entry.
    let exp_base = dst.expansions.len() as u32;
    for exp in &frag.ir.expansions {
        dst.expansions.push(relocate_expansion(*exp, exp_base));
    }
    let root_exp_idx = dst.expansions.len() as u32;
    dst.expansions.push(ExpansionSource {
        call_site: splice_call_site,
        generator_decl,
        template_span: frag.ir.header.body_span,
    });

    // Pass 4: Append patterns, match_plans, extra, and expression nodes with constant offsets
    // (`pat_base`, `plan_base`, `extra_base`, `expr_base`) and remap LocalIdx via `local_remap`.
    let expr_base = dst.ops.len() as u32;
    let pat_base = dst.patterns.ops.len() as u32;
    let plan_base = dst.match_plans.len() as u32;
    let extra_base = dst.extra.len() as u32;

    append_rebased_patterns(&mut dst.patterns, &frag.ir.patterns, &local_remap, expr_base, pat_base);
    append_rebased_match_plans(&mut dst.match_plans, &frag.ir.match_plans, expr_base, pat_base);
    append_rebased_exprs(
        dst,
        &frag.ir,
        &local_remap,
        expr_base,
        pat_base,
        plan_base,
        extra_base,
        exp_base,
        root_exp_idx,
    );

    ExprId(expr_base + frag.ir.root.0)
}
```

Because `splice_body_fragment` depends exclusively on `dst`'s own dense lengths and `frag`'s immutable contents, splicing the same `BodyFragment` on Thread 1 or Thread 16 yields bit-identical `LocalIdx`, `ExprId`, `SourceRange`, and `BodyIrDisplay` output every single time.

---

## 4. Comptime and IR Crate Consolidation Blueprint

Based on a complete dependency audit of the workspace `Cargo.toml` and all internal crate edges (`comptime_runtime` is depended on by 9 crates; `comptime_executor` is depended on only by `elaboration` and `luna`; `comptime_compiler` is depended on only by `comptime_interpretor`; `comptime_interpretor` is depended on by `elaboration`, `luna`, and `materialization`), the workspace consolidates into a lean, strictly layered crate graph with zero legacy compatibility shells.

### 4.1 Five-Crate Consolidation Matrix

| Existing Crate | Final Disposition | Responsibilities and Migration Boundary |
|---|---|---|
| **`compiler/comptime_runtime`** | **Keep (Pure Leaf Crate)** | Remains the IR-independent compile-time numeric and data kernel: `Integer` (arbitrary-precision integer), `DecimalValue` (exact decimal float), `float16` (IEEE `f16`/`bf16`), `bitvec::BitVec`, `MachineInteger`, `object::Object`, and `Budget`. Depended on jointly by `semantic_pool`, `body_ir`, `comptime_vm`, `ptc`, and `iir`. |
| **`compiler/comptime_executor`** | **Delete** | Only 274 lines of single-threaded `HashMap<(QueryId, Vec<u64>), Vec<Entry>>` caching, incompatible with FCU concurrency. Pure call memoization moves to `SemanticPool` + `Fcu::ComptimeMemoTable` (`Key::MemoizedCall`); secondary `ComptimeEq`/`ComptimeHash` bucket lookup with `forming_key` re-entrancy protection merges into `comptime_vm::memo` (~80 LOC). |
| **`compiler/comptime_compiler`** | **Merge & Rewrite into `comptime_vm::bytecode`** | Delete all recursive `nir::Expr` and heap-allocated enum `Op` compilation code (~6,000+ LOC). In its place, `comptime_vm::bytecode` implements the flat `BodyIr -> ComptimeBc` (`NSBC`-style 32-bit fixed-width register bytecode, zero `EVAL_EXPR_NODE` fallback) single-function lowerer. |
| **`compiler/comptime_interpretor`** | **Replace with `compiler/comptime_vm` (`ComptimeVm v2`)** | Delete 50+ legacy modules (~45,000+ LOC) centered on `&nir::Package`, `CodeSession`, `SourceIndexes`, `DeclarationSnapshot`, `Arc<Mutex<Value>>`, and duplicated tree/bytecode evaluators. The new `compiler/comptime_vm` depends **only** on `comptime_runtime`, `semantic_pool`, `body_ir`, and the `fcu` query trait (**zero LLVM dependency**). Internal modules: `value` (64-bit `ComptimeVal`), `arena` (reclaimable `ComptimeArena` + limb pool), `slots` (pointer-free `ComptimeSlots`), `bytecode` (32-bit `ComptimeBc`), `cont` (`SuspendedVmFrame`), `jit` (W^X `CodeCache` + `x86_64` macro assembler + Baseline/Loop-OSR), `memo`, and `vm` (unified Tier 0/1/2 execution + reflection + `StagedSynthDefs` + CMTT). |
| **`compiler/nir`** | **Split, then Delete `nir::Package` / `nir::Expr`** | `Term` migrates to `semantic_pool` ([01-semantic-pool.md](01-semantic-pool.md)); `Expr`, `Pattern`, `MatchPlan`, `SafetyContracts`, and `BodyContracts` migrate to `body_ir` (this document); target metadata, builtin tags, and effect/error-row descriptors move to a lightweight shared metadata crate. At migration closeout, **`nir::program::Package` is 100% deleted with zero compatibility shims remaining**. |

### 4.2 Target Workspace Dependency DAG and Architectural Firewalls

```text
                      ┌────────────────────────┐
                      │   comptime_runtime     │  (Pure leaf: Integer, DecimalValue,
                      │   (0 IR deps)          │   f16/bf16, BitVec, Object, Budget)
                      └───────────┬────────────┘
                                  │
                                  ▼
                      ┌────────────────────────┐
                      │     semantic_pool      │  (TermId, SymId, DeclId, SliceId,
                      │   (01-semantic-pool)   │   RuntimeEnvId, TypeRef, MemoKey)
                      └──────┬─────────┬───────┘
                             │         │
              ┌──────────────┘         └──────────────┐
              ▼                                       ▼
┌───────────────────────────┐           ┌───────────────────────────┐
│          body_ir          │           │         fcu_query         │
│  (Flat SoA BodyIr,        │           │  (Query trait interface,  │
│   PatternStore,           │           │   DepGraph Dependee IDs,  │
│   CompactMatchPlan,       │           │   Fcu read-only views)    │
│   BodyIrDisplay, BIR6)    │           └─────────────┬─────────────┘
└─────────────┬─────────────┘                         │
              │                                       │
              └───────────────────┬───────────────────┘
                                  ▼
                      ┌────────────────────────┐
                      │      comptime_vm       │  (ComptimeVm v2: ZERO LLVM deps,
                      │  (value, arena, slots, │   ZERO elaboration deps,
                      │   bytecode, cont, jit, │   ZERO nir::Package deps)
                      │   memo, vm)            │
                      └──────┬─────────┬───────┘
                             │         │
              ┌──────────────┘         └──────────────┐
              ▼                                       ▼
┌───────────────────────────┐           ┌───────────────────────────┐
│        elaboration        │           │    fn_verify & iir        │
│  (UnitElab, GoalQueue,    │           │  (04-downstream: FnVerify,│
│   LocalUndoLog, CMTT)     │           │   BodyIrBudget, Iir,      │
└───────────────────────────┘           │   LLVM backend only here) │
                                        └───────────────────────────┘
```

**Enforced crate-level architectural firewalls:**
1. **Zero LLVM contamination in `comptime_vm`**: `comptime_vm` compiles and executes full Tier 0/1/2 comptime workloads—including native `x86_64` Baseline and Loop-OSR JIT—without linking `llvm-sys` or `inkwell`. Front-end unit tests and `luna check` build fast and remain decoupled from backend LLVM upgrades.
2. **Zero upward coupling from `body_ir`**: `body_ir` defines pure Pod/SoA data layouts, packing helpers, validation routines, BIR6 codecs, and `BodyIrDisplay`. It never imports `comptime_vm`, `elaboration`, or `iir`, ensuring that every pass (`elaboration`, `comptime_vm`, `fn_verify`, `iir`, `.flimg` persistence) treats `BodyIr` as a clean shared interchange contract.
3. **Internal module boundaries of `compiler/comptime_vm`**:

| Module | Owned Types & Algorithms | Strict Boundary Rule |
|---|---|---|
| `comptime_vm::value` | `ComptimeVal(u64)`, `layout` constants, compile-time bit assertions | Pure `Copy` bit manipulation; zero arena or FCU imports |
| `comptime_vm::arena` | `ComptimeArena`, `ArenaObj`, `ArenaObjKind`, `limb_pool`, `freeze_to_term` | Enforces `max_arena_bytes` pre-check; **sole** place allowed to intern frozen results into `SemanticPool` |
| `comptime_vm::slots` | `ComptimeSlots`, `SlotCell`, `SlotRefMeta`, `FieldPathSeg` | Enforces `rebind` and `locked` alias guards; zero raw pointers |
| `comptime_vm::bytecode` | `ComptimeBc`, 32-bit R/A/J/C/E encoder, linear-scan regalloc, `CompactMatchPlan` lowerer | **100% `BodyIr` lowering; zero `EVAL_EXPR_NODE` opcode** |
| `comptime_vm::cont` | `SuspendedVmFrame`, `BcActivation`, `ResumeAction`, `ObservationGoal` | Fully owned `'static + Send` snapshot for `UnitElab::GoalQueue` |
| `comptime_vm::jit` | `CodeCache` (W^X Unix/Windows), `x86_64` assembler, Stage 2A Baseline, Stage 2B Loop-OSR, `JitRuntimeCtx`, `JitExit` | Gated by `#[cfg(all(target_arch = "x86_64", any(unix, windows)))]`; zero Rust-panicking callbacks |
| `comptime_vm::memo` | `MemoizedCallKey`, `MemoizedCallEntry`, 6-gate admission check, custom `ComptimeEq` Level-2 lookup + `forming_key` | Always replays `steps_spent` and `deps` on cache hit |
| `comptime_vm::vm` | `ComptimeVm<'pt, 'fcu>`, Tier 0/1/2 dispatch loop, reflection helpers, `StagedSynthDefs` overlay, CMTT code dispatch | All cross-decl reads MUST go through `pt.ensure_*()` |

---

## 5. Cross-Document Interface Contracts and Acceptance Invariants

### 5.1 Exact Interfaces with Sibling FCU Specifications

#### 1. Dependencies Consumed from [01-semantic-pool.md](01-semantic-pool.md)

- **Core handles**: `TermId(u32)` (including `TermId::NONE` and the `0..64` pre-interned table of fundamental types and constants such as `TY_UNIT`, `TY_BOOL`, `TY_U32`, `VAL_UNIT`, `VAL_TRUE`, `VAL_FALSE`), `SymId(u32)`, `DeclId(u32)`, `SliceId` (`ExtraSlice`), `RuntimeEnvId(u32)` (`0 = EMPTY`), and `TypeRef { core, env }`.
- **Memoization key support**: `Key::MemoizedCall { func: DeclId, args: SliceId, target_tag: u16, flags: u16 }` registered in `SemanticPool` (or keyed directly by `(DeclId, SliceId, u16, u16)` inside `Fcu::ComptimeMemoTable`'s lock-free sharded table).
- **Runtime-dependent hole canonicalization**: `Hole(u16)` normalization inside `TypeRef.core`, which allows `std.mem.DecideAllocErr(Hole(0))` to hit `MemoizedCall` across every distinct custom allocator call site in the entire build.

#### 2. Dependencies Consumed from [02-fcu-and-concurrency.md](02-fcu-and-concurrency.md)

- **Shared `Fcu` infrastructure**:
  - Cross-thread shared `ComptimeBc` cache (`OnceLock<Arc<ComptimeBc>>` per `DeclId`);
  - Bounded 16 MiB W^X `CodeCache` owned per `Fcu` instance;
  - Reusable per-worker `ComptimeArena` pool held inside `PerThread<'fcu>` (reset between evaluations, retained up to 4 MiB per worker).
- **Exact single-flight on-demand query interface provided by `Fcu` and `PerThread<'fcu>`**:
  - `pt.ensure_decl_sig(decl) -> Result<&DeclSig, DiagId>`
  - `pt.ensure_comptime_body(decl) -> Result<Arc<BodyIr>, DiagId>`
  - `pt.ensure_const_val(decl) -> Result<TermId, DiagId>`
  - `pt.ensure_nominal_header(decl) -> Result<&NominalHeader, DiagId>`
  - `pt.ensure_nominal_layout(decl) -> Result<&NominalLayout, DiagId>`
  - `pt.ensure_decl_attrs(decl) -> Result<&DeclAttrs, DiagId>`
  - `pt.ensure_alias_contract(decl) -> Result<&AliasContract, DiagId>`
  - `pt.resolve_trait_impl(trait_id, head, args) -> Result<ImplMatch, DiagId>`
  - `pt.ensure_trait_assoc(impl_id, member) -> Result<TermId, DiagId>`
  - `pt.ensure_fn_verify(decl) -> Result<&FnVerificationSummary, DiagId>`
  - `pt.commit_staged_synth_defs(owner, staged) -> Result<SynthCommit, DiagId>`
- **`UnitElab<'pt>` owned elaboration state**:
  - `BodyIrBuilder` (single-pass post-order SoA builder);
  - `ComptimeSlots` (unit-local pointer-free value-reference slots);
  - `StagedSynthDefs` (transactional type/impl synthesis overlay);
  - `GoalQueue` (parks `'static + Send` `SuspendedVmFrame` continuations);
  - `LocalUndoLog` (O(1) rollback truncation for speculative candidate probing).

#### 3. Contracts Exported to [04-downstream-no-package.md](04-downstream-no-package.md)

- **`FnVerify` handoff**: `FnVerify` consumes `(&Fcu, &mut PerThread<'fcu>, &BodyIr)` and produces a compact `FnVerificationSummary` (`~64–128 B`). In `luna check` mode, `BodyIr` is dropped immediately after `FnVerify` publishes the summary—zero runtime `BodyIr` remains resident in memory.
- **`materialization` / `iir` streaming handoff**: In `luna build` and `luna test` modes, `materialization` and `iir` consume `(&Fcu, &BodyIr, SubstSlice)` to stream directly into `IirFunction` and release the `Arc<BodyIr>` through `BodyIrBudget`, decrementing `in_flight_bytes` immediately after lowering.
- **`.flimg` 4 KB page-aligned zero-copy persistence**: `.flimg` disk images persist every `BodyIr` array (`ops`, `data`, `tys.cores`, `tys.envs`, `extra`, `patterns`, `locals`, `match_plans`, `contracts`) into contiguous 4 KB-aligned hot sections and segregate `spans`, `pat_spans`, and `expansions` into separate cold sections, lazily memory-mapped by `DeclId` only when demanded.

---

### 5.2 Non-Negotiable Semantic Acceptance Invariants

Every implementation PR and regression suite touching `body_ir` or `comptime_vm` MUST enforce all six invariants below without exception:

1. **Zero Comptime Pointers**:
   - Executing any pointer opcode (`0x64 AddressOf`, `0x67 ReadPtr`, `0x68 WritePtr`, `0x69 PtrField`, `0x6A PtrAnonField`, `0x63 BitWritePtr`, as well as pointer-producing `ConstAddress`/`StaticAddress` in comptime) MUST deterministically fail with `VmError::PhaseMismatch` across all three execution tiers (Tier 0, Tier 1, Tier 2).
   - Comptime `self` receivers and mutable locals MUST update in place through `ComptimeSlots` + `IMM_SLOT_REF` without requiring runtime `Copy`/`Clone`.
   - Neither `IMM_SLOT_REF` nor `ArenaHandle` may **ever** escape into `SemanticPool`, `TypeRef`, `ComptimeBc::consts`, or a persisted `.flimg` image.
2. **Zero `SemanticPool` Pollution (Boundary Interning & Resource Guardrails)**:
   - Inside any comptime loop computing integers, `BigInt`s, floats, `DecimalValue`s, strings, lists, or aggregates, the number of `SemanticPool::intern_term` and `SemanticPool::intern_sym` calls MUST be **strictly 0** (verified via an instrumentation counter in test builds).
   - Only the three boundary crossings (`freeze_to_term` on top-level return, `MemoizedCall` lookup/insert, and `StagedSynthDefs` commit) may intern values into `SemanticPool`, followed immediately by O(1) `ComptimeArena::reset()`.
   - `max_arena_bytes` (64 MiB), `max_steps` (10,000,000), `max_call_depth` (256), `max_synth_defs` (4,096), and `max_ref_path_depth` (128) MUST deterministically intercept runaway evaluations before OS memory exhaustion.
3. **Normal-Form Head Opacity & Zero `Tuple`/`meta.List` Special-Casing**:
   - `Op::NormalFormType` and `Op::ApplyNormalForm` MUST always retain their transparent head identity (`Identity<u32> != u32`).
   - Neither `Tuple` nor `meta.List<Type>` may receive any dedicated `RawOp`, dedicated `ComptimeBc` opcode, special NF argument category, or name-based bypass; all generic mechanisms MUST apply identically to user-defined normal forms.
4. **Three-Tier Deterministic Equivalence (`Tier0 == Tier1 == Tier2`)**:
   - Tier 0 (Direct `&BodyIr`), Tier 1 (32-bit `ComptimeBc`), and Tier 2 (W^X `x86_64` Baseline + Loop-OSR JIT) MUST produce bit-identical `TermId` results, identical `DepGraph` edges, identical `StagedSynthDefs`, identical `VmError` kinds and `SourceRange`s, identical budget exhaustion points, and isomorphic `SuspendedVmFrame` suspension traces across all positive, negative, overflow, `NaN`, and continuation tests.
   - Non-`x86_64` targets and `LUNA_COMPTIME_JIT=off` MUST run cleanly on Tier 0 + Tier 1 with zero warnings or degraded language semantics.
5. **Deterministic Concurrency (`threads=1 == threads=N`)**:
   - Single-threaded (`threads=1`) and multi-threaded (`threads=N`) compilations MUST produce byte-for-byte identical `BodyIrDisplay` S-expression dumps, identical `SynthDeclKey` hashes, identical `DepGraph` sets, and identical diagnostic ordering.
6. **Memory and Performance Acceptance Gates**:
   - `BodyIr` hot footprint: **`<= 22 B/node`** (`<= 18 B/node` on env-free functions);
   - `luna check` steady-state resident `BodyIr`: **`~0`** (bounded by `T × avg_body_size`, `< 500 KB` on 16 cores);
   - `luna build` / `luna test` in-flight `BodyIr`: strictly bounded by `BodyIrBudget` (default **`<= 64 MiB`**);
   - Tier-2 JIT executable memory: strictly bounded by W^X `CodeCache` (default **`<= 16 MiB`**);
   - Legacy `prepare_required_root` mini-package reconstructions: **strictly 0**.

---

## 6. Implementation Reference Appendices

The four appendices below provide concrete binary-format layouts, execution traces, boundary/rejection matrices, and bit-level decoder reference tables derived directly from Sections 2–5 to guide implementation and differential verification of `body_ir` and `comptime_vm`.

### Appendix A: `.flimg` (BIR6) 4 KB Page-Aligned Persistence, Validation, and Relocation Protocol

When `Fcu` persists a verified `BodyIr` into an incremental `.flimg` disk image (see [04-downstream-no-package.md](04-downstream-no-package.md)), every array is written verbatim in little-endian Pod representation without recursive serialization overhead. Hot arrays and cold arrays occupy distinct 4 KB-aligned page ranges so `mmap`-based incremental builds never fault cold diagnostic spans into RAM unless a diagnostic or span-reflection query is actually triggered.

#### A.1 Per-`BodyIr` `.flimg` Section Layout

| Section Group | Section Name | Element Type | Alignment | Paged In During `luna check` / Comptime? |
|---|---|---|---:|---|
| **Header** | `BIR6_HDR` | `BodyIrHeader` + section offsets/lengths + BLAKE3/XXH3 digest | 8 B | Yes (always validated on open) |
| **Hot Band (4 KB aligned)** | `BIR6_OPS` | `[RawOp; N]` (`1 B/node`) | 4096 B (band start) | Yes |
| **Hot Band** | `BIR6_DATA` | `[u64; N]` (`8 B/node`) | 8 B | Yes |
| **Hot Band** | `BIR6_TY_CORES` | `[TermId; N]` (`4 B/node`) | 4 B | Yes |
| **Hot Band** | `BIR6_TY_ENVS` | `[RuntimeEnvId; 0 \| N]` (`0` or `4 B/node`) | 4 B | Only if `HAS_RUNTIME_ENVS` flag set |
| **Hot Band** | `BIR6_EXTRA` | `[u32; E]` | 4 B | Yes |
| **Local Tables Band** | `BIR6_PATTERNS` | `PatternStore` (`ops`, `data`, `extra`) | 8 B | Only if `patterns.ops.len() > 0` |
| **Local Tables Band** | `BIR6_LOCALS` | `[LocalMeta; L]` (`16 B/local`) | 8 B | Yes |
| **Local Tables Band** | `BIR6_ENV_PARAMS` | `[RuntimeEnvParam; P]` (`20 B/param`) | 4 B | Only if `env_param_count > 0` |
| **Local Tables Band** | `BIR6_DELIVERIES` | `[Bir6Delivery; D]` (`16 B/record`) | 4 B | Only if `D > 0` |
| **Local Tables Band** | `BIR6_MATCH_PLANS` | Flat `CompactMatchPlan` slices | 4 B | Only if `match_plans.len() > 0` |
| **Local Tables Band** | `BIR6_CONTRACTS` | `BodyContracts` root ranges & labels | 4 B | Only when contracts present |
| **Local Tables Band** | `BIR6_QUOTES` | Nested `BodyFragment` records | 8 B | Only if `HAS_QUOTES` flag set |
| **Cold Band (4 KB aligned)** | `BIR6_SPANS` | `[SourceRange; N]` (`8 B/node`) | 4096 B (band start) | **No** (faulted only on error/debug/span reflection) |
| **Cold Band** | `BIR6_PAT_SPANS` | `[SourceRange; P_n]` (`8 B/pat`) | 8 B | **No** (cold diagnostic path only) |
| **Cold Band** | `BIR6_EXPANSIONS` | `[ExpansionSource; X]` | 8 B | **No** (hygienic diagnostic trace only) |

#### A.2 BIR6 Wire Format for `RuntimeDelivery` (`[u32; 4]`)

Each `RuntimeDelivery` serializes to exactly four `u32` words (`[target_hole, source_kind, source_id, field_index]`):

| `EnvDeliverySource` Variant | `source_kind` (`word1`) | `source_id` (`word2`) | `field_index` (`word3`) | Relocated via Decl Table on Load? |
|---|---:|---|---|---|
| `OmittedDefaultGlobal` | `0` | `0` | `0` | No |
| `FromEnvParam(idx)` | `1` | `idx as u32` | `0` | No |
| `FromLocalAddr(local)` | `2` | `local` | `0` | No |
| `FromLocalValue(local)` | `3` | `local` | `0` | No |
| `FromLocalField { local, field }` | `4` | `local` | `field` | No |
| `FromGlobalStatic(gid)` | `5` | `gid.0` | `0` | **Yes** |
| `FromGlobalVal(gid)` | `6` | `gid.0` | `0` | **Yes** |

#### A.3 Zero-UB Load-Time Integrity Validation Protocol

Before any compiler pass reads a memory-mapped `BIR6` entry from `.flimg`, the loader runs a fast O(1)/linear structural validator. If **any** check fails (e.g., due to a truncated disk write or stale toolchain version), the loader rejects the cache entry cleanly and falls back to cold elaboration—never panicking and never exhibiting undefined behavior:

1. **Format & digest check**: Verify magic `"BIR6"`, ABI schema version, and section digest before interpreting any section offsets.
2. **Parallel-array length parity**:
   - `ops.len() == data.len() == tys.cores.len() == spans.len()`;
   - `tys.envs.is_empty() || tys.envs.len() == tys.cores.len()`;
   - `patterns.ops.len() == patterns.data.len() == pat_spans.len()`;
   - `header.param_count as usize + header.env_param_count as usize <= locals.len()`;
   - `root == ExprId::NONE || root.index() < ops.len()`.
3. **Raw opcode & tag validation**: Because `ops` and `patterns.ops` are stored as `RawOp(u8)` and `RawPatOp(u8)`, casting raw bytes never causes Rust enum-discriminant UB. The validator checks that every `RawOp` lies in the recognized set (`0x00..=0x9A`, excluding unassigned `0x81`), every `RawPatOp` lies in `0x00..=0x16`, and every `Bir6Delivery.source_kind` lies in `0..=6`.
4. **Bounds checking on `extra` and local references**: Every `ExtraIdx`, `MatchPlanIdx`, and `LocalIdx` referenced by a node is verified to fall within the owning slice bounds before handing `&BodyIr` to `FnVerify`, `ComptimeVm`, or `Iir`.

---

### Appendix B: End-to-End Execution Trace — Tier 1 -> Stage 2A OSR -> Stage 2B Unboxed -> 57-Bit Overflow Deopt -> `freeze_to_term`

To make the interaction between `ComptimeVal`, `ComptimeArena`, `ComptimeBc`, `JitRuntimeCtx`, `JitExit`, `MemoizedCall`, and `SemanticPool` completely concrete, trace the execution of the following valid Flurry `pure comptime fn` on an `x86_64` host:

```flurry
-- Computes a 64-bit signed accumulator that starts inside 57-bit IMM_I64_SMALL
-- and crosses the (1 << 56) - 1 boundary near the end of the loop.
pure comptime fn stepped_power_sum(iters: i64, stride: i64) -> i64 {
    var acc: i64 = 1;
    var i: i64 = 0;
    while i < iters {
        if i == iters - 1 {
            -- Final step intentionally exceeds 57-bit signed small-int range
            -- while remaining strictly within valid 64-bit i64 range.
            acc = acc + stride;
        } else {
            acc = acc + 3;
        }
        i = i + 1;
    }
    acc
}

const RESULT: i64 = stepped_power_sum(1000, 72_057_594_037_927_936); -- 1 << 56
```

#### Step-by-Step VM, JIT, Arena, and Pool Trace

| Lifecycle Phase | Active Tier | Key State Transitions (`regs`, `hotness`, `steps`, `ComptimeArena`, `SemanticPool`) |
|---|---|---|
| **1. Entry & Memo Probe** | Coordinator | Calls `freeze_to_term` on closed arguments `(1000i64, (1<<56)i64)`. Probes `MemoizedCall(stepped_power_sum, [1000, 1<<56], target_tag=0)` -> **Miss**. Checks `BodyIrHeader`: `HAS_LOOPS == true` -> bypasses Tier 0, compiles `ComptimeBc` once (~18 µs), publishes into `OnceLock<Arc<ComptimeBc>>`. |
| **2. Function Prologue (`pc=0`)** | Tier 1 | `hotness.fetch_add(16)` -> `hotness = 16`. Initializes frame `regs`: `r0 = IMM_I64_SMALL(1000)`, `r1 = ArenaHandle(BoxedI64(1<<56))` (1 object in `ComptimeArena`, `live_bytes = 24 B`), `r2 = IMM_I64_SMALL(1)` (`acc`), `r3 = IMM_I64_SMALL(0)` (`i`). **`SemanticPool` writes: 0**. |
| **3. Iterations `i = 0..47`** | Tier 1 | Executes 32-bit `ComptimeBc` loop (`CmpLt`, `JmpIfNot`, `IntAdd`, `JmpBack`). Each `JmpBack` decrements `steps_remaining` by 1 and increments `hotness` by 1. At `i = 47`, `hotness` reaches `16 + 48 = 64`. **`SemanticPool` writes: 0**. |
| **4. Instant OSR to Stage 2A** | Tier 1 -> Stage 2A | Tier 1 observes `hotness >= 64` at `JmpBack` targeting `pc = L_HEAD`. Compiles Stage 2A Baseline `x86_64` into W^X `CodeCache` (`mmap RW -> emit -> mprotect RX`, ~35 µs), publishes `ComptimeBc::native`. Loads `entry_native_offset = native.pc_offsets[L_HEAD]` and invokes `JitEntryFn`. Prologue jumps directly to `L_HEAD` with `r0..r3` intact. |
| **5. Iterations `i = 48..495`** | Stage 2A Baseline | Runs native `x86_64` shifted 57-bit `add`/`jo` fast path on `r2` (`acc`) and `r3` (`i`), decrementing `[r12 + OFF_STEPS_REMAINING]` inline at every `JmpBack`. At `i = 495`, `hotness` crosses `512` with `allow_tier2_osr == 1` -> native loop writes `JitExit { kind: TierUp, pc: L_HEAD, value: 0 }` and returns cleanly. **`SemanticPool` writes: 0**. |
| **6. OSR to Stage 2B Unboxed** | Tier 1 -> Stage 2B | Tier 1 compiles Stage 2B Loop-Unboxed specialized for `r2: I64`, `r3: I64`, `r0: I64` (`i -> rbx`, `acc -> r8`, `iters -> r9`), publishes `ComptimeBc::native_osr`, and re-enters at `osr_offsets[L_HEAD]`. Preheader guard verifies `low7 == 0x01` once and unboxes `sar rbx, 7; sar r8, 7; sar r9, 7`. |
| **7. Iterations `i = 496..998`** | Stage 2B Unboxed | Inner loop executes pure untagged `x86_64` (`add r8, 3; add rbx, 1; cmp rbx, r9; sub qword [r12 + OFF_STEPS], 1; jbe exit_budget; jl L_HEAD`)—zero tag shifts, zero `regs[]` traffic, zero arena allocations. **`SemanticPool` writes: 0**. |
| **8. Iteration `i = 999` (Overflow Deopt)** | Stage 2B -> Tier 1 | Branch `i == iters - 1` is taken, executing `acc = acc + stride`. `stride` in `r1` is `ArenaHandle(BoxedI64(1<<56))` (not `IMM_I64_SMALL`). Stage 2B guard fails before modifying `acc`, reboxes `rbx` (`i = 999`) and `r8` (`acc = 2998`) back into `[r13 + reg*8]`, increments `deopt_count` (`0 -> 1`), and returns `JitExit { kind: InterpretAt, pc: pc_add_stride, value: 0 }`. |
| **9. Exact Tier-1 Promotion** | Tier 1 | Tier 1 resumes at exact `pc = pc_add_stride`. Unboxes `r2 = 2998` and `r1 = 1<<56`, computes `2998 + (1<<56) = 72_057_594_037_930_934`, verifies it fits in `i64` (no 64-bit overflow!), allocates `ArenaObj::BoxedI64` in `ComptimeArena`, writes the `ArenaHandle` to `r2`, advances `i` to `1000`, exits loop, and executes `Return r2`. **`SemanticPool` writes: 0**. |
| **10. Boundary Freeze & O(1) Reset** | Coordinator | `freeze_to_term` converts `ArenaHandle(BoxedI64(72_057_594_037_930_934))` into **one** canonical `TermId` in `SemanticPool`. Publishes `MemoizedCallEntry { result, steps_spent: 1001, deps: EMPTY }`. Calls `ComptimeArena::reset()` (`live_bytes = 0`, slabs retained warm). |

**Total accounting across 1,000 loop iterations:**
- **`SemanticPool` writes inside loop:** `0`
- **`SemanticPool` writes at evaluation exit:** `1` (the final `i64` result)
- **Live `ComptimeArena` bytes after exit:** `0`
- **Equivalence across `Tier0Only`, `Tier1Only`, `JitBaseline`, `JitOsr`:** Exact same `TermId`, exact same `steps_spent = 1001`, zero discrepancies.

---

### Appendix C: Complete Boundary, Error, and Rejection Case Matrix

Every boundary condition below defines the normative behavior that `body_ir` and `comptime_vm` MUST enforce identically across all execution tiers and concurrency levels.

| Subsystem | Boundary / Rejection Scenario | Required Normative Behavior | Pool / Arena / Concurrency Guarantee |
|---|---|---|---|
| **`BodyIr` Encoding** | `BitSlice` with `start >= 65536` or `end >= 65536` | Automatically emits `0x5F BitSliceWide` (`extra: [start, end]`) instead of `0x5E BitSlice` | Zero silent 16-bit truncation |
| **`BodyIr` Encoding** | Function contains zero runtime-dependent types (>95% of functions) | `tys.envs` stays empty (`len == 0`); `TypeRefColumn::get` returns `RuntimeEnvId::EMPTY` | Saves 4 B/node (hot set `~18.1 B/node`) |
| **`BodyIr` Encoding** | `SourceRange` inside hygienic CMTT expansion | `start == u32::MAX`, `end == local_idx` indexing `BodyIr.expansions` | Zero global cursor mutation; thread-independent AST hash |
| **`ComptimeVal`** | 57-bit signed integer boundary `(1<<56)-1 + 1` on `i64` | Stage 2A `JO` exits to Tier 1 -> promotes to `ArenaObj::BoxedI64` | Zero `SemanticPool` write; bit-exact across Tiers 0/1/2 |
| **`ComptimeVal`** | 64-bit signed integer overflow `i64.MAX + 1` on checked `i64` | Deterministic `VmError::IntegerOverflow` at exact `source_map[pc]` | Identical trap in Tier 0, Tier 1, Stage 2A, Stage 2B |
| **`ComptimeVal`** | `f64` subnormal or tiny normal `0 < \|x\| < 2^-511` with nonzero low 7 bits | Does not fit in `RotatedF64` or `IMM_F64`; boxes to `ArenaObj::BoxedF64` | Zero precision loss; exact IEEE-754 bits preserved |
| **`ComptimeVal`** | `f64` `+0.0`, `-0.0`, `+Inf`, `-Inf`, and custom quiet/signaling `NaN` payloads | `±0.0` in `IMM_F64`; `±Inf` and ALL `NaN` payloads inline in `RotatedF64` | Bit-exact `f64::to_bits()` after `freeze_to_term` |
| **`ComptimeVal`** | Reading an uninitialized local slot (`IMM_UNINIT = 0x21`) | Deterministic `VmError::UninitializedLocal` | Checked uniformly across all tiers |
| **`ComptimeArena`** | `live_bytes + need > max_arena_bytes` (default 64 MiB) | Checked **before** allocating -> `VmError::ArenaBudgetExhausted` | Zero OS OOM spike; `reset()` reclaims immediately |
| **`ComptimeArena`** | Outlier evaluation spikes slab capacity above `retain_cap_bytes` (4 MiB) | `reset()` shrinks backing `Vec`s back to `<= 4 MiB` | Worker steady-state RSS never ratchets up permanently |
| **`VmBudget`** | Infinite loop or heavy computation hits `max_steps` (default 10,000,000) | `Safepoint` / `JmpBack` triggers `VmError::StepBudgetExhausted` at exact `pc` | Step-for-step identical across Tier 0, 1, 2A, 2B |
| **`VmBudget`** | Deep recursion exceeds `max_call_depth` (256) | Frame push fails with `VmError::CallDepthExhausted` | Host Rust stack never overflows |
| **`VmBudget`** | Synthesis exceeds `max_synth_defs` (4,096) or projection exceeds `max_ref_path_depth` (128) | Deterministic `VmError::SynthDefBudgetExhausted` / `VmError::DepthExhausted` | `StagedSynthDefs` discarded; zero `Fcu` pollution |
| **`ComptimeSlots`** | Any runtime pointer op (`AddressOf`, `ReadPtr`, `WritePtr`, `PtrField`, `PtrAnonField`, `BitWritePtr`) | Lowered to `RejectPtr`; triggers `VmError::PhaseMismatch` (`comptime has no pointers`) | Enforced identically across Tiers 0, 1, and 2 |
| **`ComptimeSlots`** | Whole-value rebind (`self = other`) on `ComptimeReferenceNoRebind` (`rebind == false`) | Rejected deterministically; in-place field writes (`self.f = v`) remain allowed | Enforces Flurry `let` vs `var` semantics |
| **`ComptimeSlots`** | Overlapping aliased mutation on a `SlotCell` with `locked == true` | Deterministic `VmError::AliasedSlotMutation` in O(1) | Zero `Arc<Mutex>`, identical alias safety |
| **`ComptimeSlots`** | `IMM_SLOT_REF` or `IMM_CODE` attempts to escape into `SemanticPool` via `freeze_to_term` | `VmError::EscapedValueReference` / rejected from `Term` domain | `SemanticPool` never contains evaluation-local handles |
| **Tier 2 JIT** | `CodeCache` reaches 16 MiB ceiling (`JitError::CodeCacheFull`) | Silently keeps function on Tier 1; zero compilation error | Bounded executable memory; strict W^X upheld |
| **Tier 2 JIT** | Polymorphic loop deoptimizes `MAX_DEOPTS = 8` times in Stage 2B | Clears `allow_tier2_osr = 0`; function stays stably in Stage 2A Baseline | Eliminates compile/deopt thrashing |
| **Tier 2 JIT** | `HostObserve` reached inside native Stage 2A/2B code | Flushes all dirty registers, exits `JitExitKind::HostObserve`, Tier 1 parks `SuspendedVmFrame` | Zero side-effect replay on resume |
| **`MemoizedCall`** | Non-pure `comptime fn`, active `ImplicitQuery`, or side-effect (`EmitDiagnostic`/`BuildNominal`) | Bypasses `MemoizedCall` read/write (`allow_memoize = false`) | Preserves observable call & side-effect semantics |
| **`MemoizedCall`** | Custom `ComptimeEq` / `ComptimeHash` recursively calls the memoized function | `forming_key` re-entrancy set intercepts probe and evaluates directly | Zero deadlock or infinite recursion |
| **`StagedSynthDefs`** | Speculative candidate probe fails after calling `BuildStruct` | `LocalUndoLog` truncates `StagedSynthDefs` in O(1) | Zero pollution of `Fcu.synth_decls` or `ImplIndex` |
| **CMTT** | Runtime `BodyIr` exits elaboration | Post-check verifies 0 `Op::SpliceExpr` and 0 `PatOp::CodeEvidence` remain | Downstream `FnVerify` and `Iir` stay CMTT-free |

---

### Appendix D: `ComptimeBc` 32-Bit Opcode Decoders and Sub-Opcode Reference Tables

#### D.1 Fixed-Width 32-Bit Instruction Word Decoders

Every `ComptimeBc` word is decoded in branchless constant time by both the Tier-1 dispatch loop and the Tier-2 `x86_64` emitter:

```rust
#[inline(always)] pub const fn decode_op(inst: u32) -> u8 { (inst >> 24) as u8 }
#[inline(always)] pub const fn decode_mode(inst: u32) -> u8 { ((inst >> 22) & 0x3) as u8 }

/// Format R: [dst: 5 (21:17) | src1: 5 (16:12) | src2: 5 (11:7) | sub: 7 (6:0)]
#[inline(always)]
pub const fn decode_r(inst: u32) -> (u8, u8, u8, u8) {
    let dst  = ((inst >> 17) & 0x1F) as u8;
    let src1 = ((inst >> 12) & 0x1F) as u8;
    let src2 = ((inst >> 7)  & 0x1F) as u8;
    let sub  = (inst & 0x7F) as u8;
    (dst, src1, src2, sub)
}

/// Format A: [dst: 5 (21:17) | base: 5 (16:12) | imm12: 12 (11:0)] + mode(2b)
#[inline(always)]
pub const fn decode_a(inst: u32) -> (u8, u8, u8, u16) {
    let mode  = ((inst >> 22) & 0x3) as u8;
    let dst   = ((inst >> 17) & 0x1F) as u8;
    let base  = ((inst >> 12) & 0x1F) as u8;
    let imm12 = (inst & 0x0FFF) as u16;
    (mode, dst, base, imm12)
}

/// Format J: [cond: 5 (21:17) | offset17: 17 (16:0, sign-extended i32)]
#[inline(always)]
pub const fn decode_j(inst: u32) -> (u8, i32) {
    let cond = ((inst >> 17) & 0x1F) as u8;
    let raw17 = (inst & 0x0001_FFFF) as i32;
    let offset = (raw17 << 15) >> 15; // Sign-extend 17-bit two's complement
    (cond, offset)
}

/// Format J (JmpFar): full payload[21:0] as sign-extended 22-bit PC-relative offset
#[inline(always)]
pub const fn decode_jmp_far(inst: u32) -> i32 {
    let raw22 = (inst & 0x003F_FFFF) as i32;
    (raw22 << 10) >> 10 // Sign-extend 22-bit two's complement
}
```

#### D.2 Format R `sub[6:0]` Numeric Domain Encoding

The 7-bit `sub` field in Format R arithmetic instructions partitions cleanly into a 5-bit `NumericDomain` (`sub[4:0]`) and a 2-bit `OverflowPolicy` (`sub[6:5]`):

| `NumericDomain` (`sub[4:0]`) | Flurry Type | `ComptimeVal` Representation | Tier-2 Native Fast Path |
|---:|---|---|---|
| `0..=2` | `i8`, `i16`, `i32` | `IMM_NARROW` (`I8`/`I16`/`I32`) | Stage 2A inline mask/sign-extend |
| `3` | `i64` | `IMM_I64_SMALL` / `ArenaObj::BoxedI64` | Stage 2A shifted `JO` + Stage 2B unboxed GP |
| `4` | `isize` | `IMM_ISIZE_SMALL` / `ArenaObj::BoxedIsize` | Stage 2A shifted `JO` (target-checked) |
| `5` | `i128` | `ArenaObj::BoxedI128` | Tier 1 (`JitExit::InterpretAt`) |
| `6..=8` | `u8`, `u16`, `u32` | `IMM_NARROW` (`U8`/`U16`/`U32`) | Stage 2A inline mask |
| `9` | `u64` | `IMM_U64_SMALL` / `ArenaObj::BoxedU64` | Stage 2A shifted overflow guard |
| `10` | `usize` | `IMM_USIZE_SMALL` / `ArenaObj::BoxedUsize` | Stage 2A shifted overflow guard (target-checked) |
| `11` | `u128` | `ArenaObj::BoxedU128` | Tier 1 (`JitExit::InterpretAt`) |
| `12` | `Integer` (arbitrary precision) | `ArenaObj::BigInt` (limb-pooled) | Tier 1 (`JitExit::InterpretAt`, zero pool writes) |
| `13..=15` | `f16`, `bf16`, `f32` | `IMM_NARROW` (`F16`/`Bf16`/`F32`) | Tier 1 / SSE2 `ss` for `f32` |
| `16` | `f64` | `RotatedF64` / `IMM_F64` / `ArenaObj::BoxedF64` | Stage 2A SSE2 `sd` + Stage 2B unboxed XMM |
| `17` | `Float` (exact decimal) | `ArenaObj::DecimalFloat` (`DecimalValue`) | Tier 1 (`JitExit::InterpretAt`, zero float rounding) |

| `OverflowPolicy` (`sub[6:5]`) | Meaning |
|---:|---|
| `0b00` | `Checked` — fixed-width overflow traps deterministically with `VmError::IntegerOverflow` |
| `0b01` | `Wrapping` — explicit wrapping modular arithmetic (used by checked/wrapping intrinsics) |
| `0b10` | `Exact` — mathematical `Integer` / `DecimalFloat` exact semantics (never overflows fixed width) |
| `0b11` | `Saturating` — saturating arithmetic intrinsic semantics |

#### D.3 Shared `UnaryConvOp` (`RawOp 0x5B`) and `ReflectUnaryOp` (`RawOp 0x76`) Sub-Opcode Tables

Sharing identical `#[repr(u8)]` enums between `body_ir` and `comptime_vm::bytecode` eliminates translation switches during `BodyIr -> ComptimeBc` lowering:

| `UnaryConvOp` (`u8`) | Legacy `nir::ExprKind` Variant | `ReflectUnaryOp` (`u8`) | Legacy `nir::ExprKind` Variant |
|---:|---|---:|---|
| `0` | `BitConvert` | `0..=4` | `ListLength`, `TupleLen`, `TupleElem`, `BoundedStackBytes`, `NewtypeRepresentation` |
| `1` | `NewtypeConvert` | `5..=9` | `DefinitionAttributes`, `StructFieldTypes`, `StructFieldNames`, `RecordFieldTypes`, `RecordFieldNames` |
| `2` | `Snapshot` | `10..=14` | `ReflectCallable`, `TypeId`, `TypeName`, `EnumVariantIndex`, `StructFieldSpans` |
| `3` | `TakeBits` | `15..=19` | `StructFieldAttributes`, `RecordFieldSpans`, `DeclarationSpan`, `EnumVariantSpans`, `EnumVariantAttributes` |
| `4` | `IntegerRepresentation` | `20..=25` | `EnumVariantFieldSpans`, `ComptimeEnumVariantIndex`, `ComptimeEnumVariantFieldValues`, `TypeNotSized`, `SymbolName`, `EnumName` |
| `5` | `TryIntegerConvert` | — | *(All 26 single-operand reflection ops encoded in 1 byte `sub` with 0 `extra` words)* |
| `6` | `PrimitiveConvert` | — | |
| `7` | `ComptimeIntegerConvert` | — | |
| `8` | `ComptimeFloatConvert` | — | |

#### D.4 Complete `VmError` Diagnostic & Trap Contract

Every runtime failure or resource-guardrail trip raised by `ComptimeVm v2` maps to a structured `VmError` carrying the exact originating `SourceRange` (resolved lazily via `ComptimeBc::source_map[pc]` -> `BodyIr::spans[expr_id]` in Tier 1/2, or directly from `BodyIr::spans[expr_id]` in Tier 0):

```rust
/// Complete deterministic error enum shared identically across Tier 0, Tier 1, and Tier 2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VmError {
    /// Runtime pointer opcode (AddressOf, ReadPtr, WritePtr, PtrField, PtrAnonField,
    /// BitWritePtr, or pointer materialization) reached ComptimeVm v2.
    PhaseMismatch { op: RawOp, span: SourceRange },
    /// Read from a local slot still holding IMM_UNINIT (0x21).
    UninitializedLocal { local: LocalIdx, span: SourceRange },
    /// IMM_SLOT_REF or IMM_CODE attempted to cross freeze_to_term into SemanticPool.
    EscapedValueReference { span: SourceRange },
    /// Attempted whole-value rebinding on a ComptimeReferenceNoRebind (rebind == false) slot.
    ImmutableRebind { slot: u32, span: SourceRange },
    /// Overlapping aliased mutation on a SlotCell with locked == true.
    AliasedSlotMutation { slot: u32, span: SourceRange },
    /// ComptimeArena pre-allocation check exceeded VmBudget::max_arena_bytes (default 64 MiB).
    ArenaBudgetExhausted { requested: usize, limit: usize, span: SourceRange },
    /// Safepoint / JmpBack step counter reached zero (default 10,000,000 steps).
    StepBudgetExhausted { limit: u64, span: SourceRange },
    /// Function or closure call stack exceeded VmBudget::max_call_depth (default 256).
    CallDepthExhausted { limit: u32, span: SourceRange },
    /// Staged BuildNominal / PublishLocalDef count exceeded VmBudget::max_synth_defs (default 4,096).
    SynthDefBudgetExhausted { limit: u32, span: SourceRange },
    /// SlotRefProject field projection depth exceeded max_ref_path_depth (128).
    DepthExhausted { limit: u32, span: SourceRange },
    /// Checked fixed-width integer arithmetic overflowed its target bit width.
    IntegerOverflow { span: SourceRange },
    /// Division or remainder by zero.
    DivisionByZero { span: SourceRange },
    /// Shift count exceeded target integer bit width.
    ShiftOutOfRange { span: SourceRange },
    /// Array, list, or BitVec index/window exceeded bounds.
    IndexOutOfBounds { index: u64, len: u64, span: SourceRange },
    /// MatchFail trap (non-exhaustive match or invalid dynamic scrutinee).
    MatchFailed { span: SourceRange },
    /// Explicit user `CompileError(msg)` evaluated at compile time.
    CompileError { message: SymId, span: SourceRange },
    /// Single-flight cross-declaration query returned an upstream diagnostic or cycle error.
    UpstreamDiag { diag: DiagId, span: SourceRange },
}
```

**Uniform Cleanup Guarantee on `Err(VmError)`:**
Regardless of which `VmError` variant triggers—and regardless of whether execution was in Tier 0, Tier 1, Stage 2A, or Stage 2B—the enclosing `ComptimeVm` driver unconditionally executes:
1. Discard any uncommitted `StagedSynthDefs` entries staged during the failed evaluation (zero pollution of `Fcu.synth_decls` or `ImplIndex`);
2. Skip `MemoizedCall` insertion (`allow_memoize` is ignored on error exit);
3. Call `ComptimeArena::reset()` in O(1), reclaiming 100% of transient allocations and trimming slabs back to `retain_cap_bytes` (4 MiB);
4. Record the `VmError` with its relative `SourceRange` (resolved to file/line/column lazily only at final diagnostic rendering) so `threads=1` and `threads=N` emit byte-identical error reports.
