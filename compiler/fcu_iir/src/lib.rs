//! Per-`MonoKey` `IirUnit` lowering, strict `iir-and-codegen.md` verification,
//! deterministic module-scoped parallel CGU planning, content-addressed `.flobj`/`.flbc`
//! caching, and direct LLVM-C builder emission — with ZERO `nir::Package` and ZERO `iir::Package`!
//!
//! Architecture authority:
//! - `docs/compilation/fcu-architecture/00-overview-and-roadmap.md`
//! - `docs/compilation/fcu-architecture/03-body-ir-and-comptime.md`
//! - `docs/compilation/fcu-architecture/04-downstream-no-package.md` (§3)
//! - `docs/compilation/iir-and-codegen.md`

pub mod c_abi;
pub mod cgu;
mod concrete_calls;
pub mod display;
mod emit_safety;
pub mod fl3;
pub mod inline_effects;
pub mod llvm_emit;
pub mod lower;
pub mod mono;
pub mod symbol;
pub mod unit;
pub mod verify;
mod volatile;

// ── Top-Level Canonical Re-Exports ───────────────────────────────────────────

pub use bitvec_opt::{Budget as BitVecOptBudget, TargetProfile as BitVecTargetProfile};
pub use cgu::{
    COMPILER_CODEGEN_ABI_VERSION, CguArtifactKind, CguCacheKey, CguDescriptor, CguDiskCache,
    CguKind, CguPlan, CguPlannerConfig, ExternalSymbolAbi, LtoMode, OptimizationLevel,
    TargetConfig, compute_cgu_cache_key, plan_cgus,
};
pub use concrete_calls::{FrozenCodegenIndex, reconcile_concrete_termination};
pub use display::{CguPlanDisplay, IirUnitDisplay, MonoKeyDisplay, PhysicalCodegenKeyDisplay};
pub use inline_effects::{
    InlineEffectsStats, optimize_inline_effects, populate_callee_effect_rows,
};
pub use llvm_emit::{
    BitVecOptConfig, EmitError, IirToLlvmEmitter, LlvmBlockId, LlvmBuilderSink, LlvmCmpPred,
    LlvmFnAttr, LlvmFnId, LlvmMemoryAttr, LlvmParamAttr, LlvmTypeDesc, LlvmTypeId,
    LlvmTypeParamAttr, LlvmValId, PhysicalLlvmType, RecordedFn, RecordedOp, RecordingLlvmSink,
    has_extra_target_features, lower_term_to_physical_type, parse_target_feature_overrides,
    physical_type_size_align, target_features_inline_compatible,
};
pub use lower::{FcuLayoutWorld, lower_mono_unit, lower_mono_unit_with_shape};
pub use mono::{
    CanonicalPhysicalKey, DropGlueRoot, DynVtableKey, EnvAbiKind, EnvSlotDeliveryKind, MonoKey,
    MonoOwner, MonoWorklist, PhysicalCodegenKey, RuntimeEnvShape, RuntimeEnvShapeId,
    RuntimeEnvShapeRegistry, RuntimeEnvSlotSpec, compute_physical_codegen_key,
    erase_pointer_abi_type, error_row_is_non_empty, hash_runtime_atom, hash_runtime_env_structural,
    hash_term_structural, hash_term_u64, intern_runtime_env_shape, mangle_drop_glue_symbol,
    resolve_runtime_env_shape,
};
pub use rustc_hash::{FxHashMap, FxHashSet};
pub use unit::{
    AffineParamDisposition, BehaviorAttributes, CallConv, CallsiteBehaviorEntry, CleanupActionKind,
    EnvDeliverySource, EvidenceSlot, FunctionLinkAttrs, IirBitSelection, IirCapture,
    IirEffectHandler, IirEnvParam, IirId, IirInst, IirInstView, IirLocalMeta, IirMatchArm, IirOp,
    IirParam, IirUnit, InlineHint, LoweredCleanupSite, ParamContractsSummary, PointerParamAttrs,
    RawIirOp, RuntimeEnvDeliveryEntry, RuntimeEnvDeliveryPlan, ScalarCmpOp, SummaryCleanupPlan,
    SummaryCleanupSite, callable_type_takes_exec_ctx, collect_evidence_slots,
    convert_bit_selection, decode_callsite_behaviors, decode_cleanup_plan, decode_cleanup_sites,
    decode_iir_bit_selections, decode_param_contracts, effect_decl_abi, effect_row_needs_exec_ctx,
    encode_callsite_behaviors, encode_cleanup_plan, encode_cleanup_sites, encode_flow_elisions,
    encode_iir_bit_selections, encode_param_contracts, evidence_key, hash_effect_op_args,
    is_flow_check_elided, type_carries_continuation, unit_takes_exec_ctx,
};
pub use verify::{IirVerifyError, verify_iir_unit, verify_iir_unit_and_emit};
