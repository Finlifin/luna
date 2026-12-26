//! Compact flat SoA per-function `BodyIr`, 20-op `PatternStore`, flat `CompactMatchPlan`,
//! `BodyContracts`, CMTT fragments, zero-copy `.flimg` Pod codec, and deterministic S-expression
//! formatter.
//!
//! Architecture authority: `docs/compilation/fcu-architecture/03-body-ir-and-comptime.md`.

pub mod builder;
pub mod contracts;
pub mod display;
pub mod handles;
pub mod ir;
pub mod match_plan;
pub mod ops;
pub mod patterns;
pub mod pod;

pub use builder::{BodyBuilderCheckpoint, BodyIrBuilder};
pub use contracts::{
    BodyContracts, BodyContractsRef, BodyFragment, BodyFragmentRef, CompactOutcomeCase,
    CompactOutcomes, CompactOutcomesRef, EntrySnapshot, FragmentCaptureEntry, FragmentContextEntry,
    FragmentPortEntry, ParamDefault, PatternFragment, PatternOutputEntry, PredicateLabel,
    ReachabilityEntry,
};
pub use display::{BodyIrDisplay, DeclNameResolver, ExprDisplay, NumericDeclResolver, PatDisplay};
pub use handles::{
    AnalUnitId, BodyFlags, BodyIrHeader, ContractBoundary, DeclId, ExpansionSource, ExprId,
    ExtraIdx, ExtraSlice, FragmentIdx, FunctionPhase, GlobalRuntimeId, LocalFlags, LocalIdx,
    LocalMeta, MatchPlanIdx, OptDeclId, OptSymId, OptTermId, PatId, RawOp, RawPatOp,
    ReturnEmptyReplacement, RuntimeDelivery, RuntimeEnvId, RuntimeEnvParam, SENTINEL_U32,
    SafetyLevel, SemanticPool, SmallRange, Sort, SourceRange, SymId, TermId, TypeRef,
    generated_source_range, pack_flags24, pack_sub, pack2, resolve_original_source_range,
    source_range_expansion_index, unpack_flags24, unpack_sub, unpack2,
};
pub use ir::{
    BodyIr, BodyIrBudget, BodyIrBudgetLease, BodyIrRef, DEFAULT_BODY_IR_BUDGET_BYTES, FragmentsRef,
    MatchPlansRef, TypeRefColumn, TypeRefColumnRef,
};
pub use match_plan::{
    CompactBinding, CompactBitCase, CompactCaseViewOps, CompactCharCase, CompactDagNode,
    CompactDagNodeView, CompactEnumCasesIter, CompactIntCase, CompactLenCase, CompactListViewOps,
    CompactMatchPlan, CompactMatchPlanRef, CompactPlaceStep, CompactSwitchView, CompactVariantTag,
    CompactViewCall, ListObservationMode, MatchPlanFlags, PlaceStepsIter, dag_tag, decode_bindings,
    decode_dag_node, decode_place_steps, place_step_tag, switch_tag, view_call_kind,
};
pub use ops::{
    ArgumentPassing, AtomicMemoryEffectKind, BitSelection, BitSelectionsIter, BitsetView,
    BuildMetadataEntriesSlice, BuildMetadataEntry, BuildNominalKind, CallArgsSlice, CallArgument,
    CaptureSpec, CapturesSlice, ClauseOperandsInput, ClauseOperandsView, ContextualLiteral,
    DeclSlice, EffectAbi, EffectHandlerInput, EffectHandlerView, EffectHandlersSlice, EffectOp,
    EffectOpsSlice, EnumStructureQuery, ErrorConversion, ExprSlice, ExprView, FieldOwner, FloatOp,
    ImplicitQueryKind, IntegerOp, IntrinsicBinding, IntrinsicSigKind, LocalSlice, MatchArmRef,
    MatchArmsIter, MemSpecUnaryOp, MemoryRootKind, NfArgView, NfArgsSlice, NfMatchArmView,
    NfPlanView, NfPrepsSlice, NormalFormArgumentInput, NormalFormInputPlanInput,
    NormalFormPreparation, NormalMatchArmInput, ObjectEditKind, ObjectEntriesSlice, ObjectEntry,
    ObjectQueryKind, PlaceField, PlaceView, PortBinding, PortBindingsSlice, PredicateKind,
    PredicateRole, PublishCapturesSlice, ReflectUnaryOp, TextQueryKind, TypeComponent,
    TypeKindQuery, TypeLayoutQuery, TypeProjectionInput, TypeProjectionsIter, TypeProjectionsView,
    TypeQualifier, TypeRefSlice, TypeUnaryOp, UnaryConvOp, decode_expr, decode_nf_arg,
};
pub use pattern_automata::{FiniteInt, LowerPoint, UpperPoint};
pub use patterns::{
    AnonRecordPatFields, CodeEvidenceOutputs, PatInlineLit, PatInlineLitKind, PatSlice, PatView,
    PatternStore, PatternStoreRef, RemapBindingsSlice, decode_pat,
};
pub use pod::{
    AlignedPodBytes, BODY_POD_MAGIC, BODY_POD_VERSION, BodyPodHeader, FragmentPodDirEntry,
    MatchPlanPodDirEntry, PodError, PodSection, body_ir_ref_from_bytes, write_body_ir_aligned,
    write_body_ir_bytes, write_body_ir_into,
};
