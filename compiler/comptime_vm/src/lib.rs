//! Direct Comptime VM v2 operating on `Fcu`, `SemanticPool`, and flat SoA `BodyIr`
//! with ZERO `nir::Package` construction (`03-body-ir-and-comptime.md` §三).
//!
//! Architecture:
//! - 64-bit `Copy` [`ComptimeVal`] (`TaggedValue` layout aligned with Tier-2 `x86_64` JIT) +
//!   evaluation-local reclaimable [`ComptimeArena`] (ZERO `SemanticPool` writes in loops,
//!   hard `max_arena_bytes = 64 MiB` pre-allocation guardrail, O(1) `reset()`, boundary-only
//!   `freeze_to_term`) + flat unit-local [`ComptimeSlots`] (strictly NO comptime pointers).
//! - Unified multi-tier engine sharing one semantic kernel (`val_ops` + `ops_kernel`):
//!   - **Tier 0** direct `&BodyIr` interpreter (`eval_body_tier0`, zero compile latency).
//!   - **Tier 1** `NSBC`-style fixed-32-bit [`ComptimeBc`] register VM (`32` GP regs +
//!     `local_slots`, ZERO `EVAL_EXPR_NODE` fallback, full [`SuspendedVmFrame`] continuation).
//! - On-demand `PerThread<'fcu>` resolution ([`ComptimeHost`], [`FcuComptimeHost`]) with
//!   automatic `DepGraph` edge tracking and cross-thread `SemanticPool` `MemoizedCall`
//!   caching with transitive dependency replay ([`MemoDepStore`]).
//! - Direct `meta.*` reflection, transactional [`StagedSynthDefs`] type synthesis, and
//!   hygienic zero-global-cursor CMTT [`CodeStore`] / splicing.

pub mod arena;
pub mod bytecode;
pub mod cmtt;
pub mod cont;
pub mod error;
pub mod jit;
pub mod memo;
pub mod ops_kernel;
pub mod reflection;
pub mod runtime_invoke;
pub mod slots;
pub mod synth;
pub mod val_ops;
pub mod value;
pub mod vm;
pub mod vm_tier1;
pub mod world;

// ── Top-Level Canonical Re-Exports ──────────────────────────────────────────

pub use arena::{ArenaObj, ComptimeArena, DEFAULT_RETAIN_CAP_BYTES};
pub use bytecode::{
    BytecodeCache, ComptimeBc, ComptimeBytecode, LoopHeaderMeta, bc_mode, bc_op, compile_body_ir,
};
pub use cmtt::{
    BoundFragment, CodeStore, CodeWitness, TuplePatternConstValue, TuplePatternInputEntry,
    TuplePatternSession, TuplePrepStep, TuplePrepStepKind, TupleSessionBinding,
    splice_body_fragment, splice_pattern_fragment, validate_pattern_runtime_interface,
    validate_runtime_interface,
};
pub use comptime_runtime::invoke::HostSandboxConfig;
pub use cont::{
    BytecodeActivation, HostObserve, HostReply, HostRequest, ResumeAction, SuspendedVmFrame,
    VmStepOutcome,
};
pub use error::{
    DEFAULT_MAX_ARENA_BYTES, DiagnosticSeverity, EmittedDiagnostic, ImplicitCallSite, VmBudget,
    VmBudgetConfig, VmError, VmResult, default_max_arena_bytes_from_env,
};
pub use jit::{
    BASELINE_HOTNESS_THRESHOLD, CodeCache, CompiledNativeFn, ComptimeJitEngine,
    DEFAULT_MAX_CODE_BYTES, ExecutableBuffer, JitError, JitMode, JitStats, MAX_DEOPTS,
    OSR_HOTNESS_THRESHOLD,
};
pub use memo::{
    CustomEqBucketKey, CustomEqMemoTable, FormingKeyGuard, MemoDepStore, is_memo_eligible,
    lookup_pure_memo, publish_pure_memo,
};
pub use reflection::HostLayoutWorld;
pub use slots::{
    CellState, ComptimeSlots, FieldPathSeg, FreezeMode, MAX_REF_PATH_DEPTH, SlotCell, SlotCellId,
    SlotRefMeta, SlotsCheckpoint,
};
pub use stacker::maybe_grow as maybe_grow_stack;
pub use synth::{
    STAGED_DECL_BIT, StagedFunctionDef, StagedImplDef, StagedLocalDef, StagedMethodDef,
    StagedModuleDef, StagedNominalDef, StagedSynthDefs, StagedTraitAssocSpec, StagedTraitDef,
    StagedTypeAliasDef, SynthCheckpoint, SynthCommit, SynthDeclKey, SynthDeclKind, SynthFieldSpec,
    SynthVariantSpec, decode_nominal_fields, decode_nominal_variants, encode_synth_fields,
    encode_synth_variants, is_staged_decl,
};
pub use val_ops::{FloatDomain, IntDomain};
pub use value::{
    ArenaObjKind, CodeHandleId, ComptimeVal, NarrowKind, SlotRefId, VmVal, VmValTag, layout,
};
pub use vm::{CLOSURE_STORE_TAG, ComptimeVm, ExecutionTier, LiveClosure, comptime_intrinsic};
pub use world::{
    ComptimeHost, ComptimeServices, FcuComptimeHost, IirFuncSnapshot, IirParamSnapshot,
    PipelineArtifact, type_head_key_for_term,
};
