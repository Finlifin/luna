//! Direct Comptime VM operating on `Fcu`, `SemanticPool`, and flat SoA `BodyIr`
//! with ZERO `nir::Package` construction (`03-body-ir-and-comptime.md`).
//!
//! Replaces legacy `comptime_interpretor`, `comptime_compiler`, and `comptime_executor`
//! with:
//! - 8-byte `Copy` [`VmVal`] + flat unit-local [`ComptimeSlots`] (strictly NO comptime
//!   pointers, ZERO `Arc<Mutex<_>>`, ZERO runtime `Copy`/`Clone` requirements for `self`).
//! - Unified two-tier engine sharing one semantic kernel (`ops_kernel`):
//!   - **Tier 0** direct `&BodyIr` interpreter (`eval_body_tier0`, zero compile latency).
//!   - **Tier 1** compact 32-bit [`ComptimeBytecode`] register VM (`eval_body_tier1`, cached
//!     once per `DeclId` across threads via [`BytecodeCache`]).
//! - On-demand `PerThread<'fcu>` resolution ([`ComptimeHost`], [`FcuComptimeHost`]) with
//!   automatic `DepGraph` edge tracking and cross-thread `SemanticPool` `MemoizedCall`
//!   caching with transitive dependency replay ([`MemoDepStore`]).
//! - Direct `meta.*` reflection, transactional [`StagedSynthDefs`] type synthesis, and
//!   hygienic zero-global-cursor CMTT [`CodeStore`] / splicing.

pub mod bytecode;
pub mod cmtt;
pub mod cont;
pub mod error;
pub mod memo;
pub mod ops_kernel;
pub mod reflection;
pub mod slots;
pub mod synth;
pub mod value;
pub mod vm;
pub mod world;

// ── Top-Level Canonical Re-Exports ──────────────────────────────────────────

pub use bytecode::{BytecodeCache, ComptimeBytecode, bc_op, compile_body_ir};
pub use cmtt::{
    CodeStore, CodeWitness, splice_body_fragment, splice_pattern_fragment,
    validate_pattern_runtime_interface, validate_runtime_interface,
};
pub use cont::{
    BytecodeActivation, HostObserve, HostReply, HostRequest, ResumeAction, SuspendedVmFrame,
    VmStepOutcome,
};
pub use error::{
    DiagnosticSeverity, EmittedDiagnostic, ImplicitCallSite, VmBudget, VmBudgetConfig, VmError,
    VmResult,
};
pub use memo::{
    CustomEqBucketKey, CustomEqMemoTable, FormingKeyGuard, MemoDepStore, is_memo_eligible,
    lookup_pure_memo, publish_pure_memo,
};
pub use reflection::HostLayoutWorld;
pub use slots::{
    CellState, ComptimeSlots, FieldPathSeg, FreezeMode, MAX_REF_PATH_DEPTH, MutAggId, MutAggregate,
    MutFieldVal, SlotCell, SlotCellId, SlotRefMeta, SlotsCheckpoint,
};
pub use synth::{
    STAGED_DECL_BIT, StagedLocalDef, StagedNominalDef, StagedSynthDefs, SynthCheckpoint,
    SynthCommit, SynthDeclKey, SynthDeclKind, SynthFieldSpec, SynthVariantSpec,
    decode_nominal_fields, decode_nominal_variants, encode_synth_fields, encode_synth_variants,
    is_staged_decl,
};
pub use value::{CodeHandleId, SlotRefId, VmVal, VmValTag};
pub use vm::{CLOSURE_STORE_TAG, ComptimeVm, ExecutionTier, comptime_intrinsic};
pub use world::{ComptimeHost, ComptimeServices, FcuComptimeHost, type_head_key_for_term};
