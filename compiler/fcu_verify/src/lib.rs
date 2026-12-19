//! Per-`AnalUnit` Streaming Resource, Cleanup & Memory-Effect Verification Engine (`FnVerify`).
//!
//! Architecture authority:
//! - `docs/compilation/fcu-architecture/00-overview-and-roadmap.md`
//! - `docs/compilation/fcu-architecture/04-downstream-no-package.md` (§2)
//! - `AGENTS.md` §5 (affine `Once`, error vs effect row separation, memory effects, `&r T` reachability)
//!
//! Zero `nir::Package`, zero whole-program AST cloning, zero global mutable worker caches.
//! Produces 96-byte Pod `FnVerificationSummary` certificates directly in `Fcu::summaries` with
//! deterministic 128-bit `summary_hash` (`flurry_hash::Sha256`) for `DepGraph` Early Cutoff.

pub mod affine_cleanup;
pub mod arith_prover;
pub mod codec;
pub mod driver;
pub mod flow_behavior;
pub mod formal_osl;
pub mod ho_dosl;
pub mod memory_effects;
pub mod provider;
pub mod scc;

pub use affine_cleanup::{AffineCleanupOutput, verify_affine_and_cleanup};
pub use arith_prover::{
    ArithEnv, ArithVal, Bound, EvalMode, Interval, LinExpr, MAX_DBM_VARS, eval_bool_predicate,
    eval_expr_arith, extract_decreases_measures, primitive_int_domain, primitive_safe_arith_domain,
    prove_lex_strict_decrease, prove_measures_well_founded, refine_env_with_expr,
};
pub use codec::{
    AffineParamDisposition, CallsiteBehaviorEntry, CallsiteBehaviorFlags, CleanupAction,
    CleanupSite, DecodedCleanupPlan, DecodedParamContracts, DepStrength, FlowElisionBitset,
    FootprintEntry, FootprintKind, FootprintRootKind, ParamContractEntry, PointerParamAttrs,
    Projection, ReachSourceKind, ReachabilityEdge, SeparatedPair, SummaryDraft, TextRegionEntry,
    TextRegionKind, compute_summary_hash_sha256, convert_boundary, convert_safety,
    decode_callsite_behaviors, decode_cleanup_plan, decode_footprint, decode_param_contracts,
    decode_reachability, decode_text_regions, diag_code, encode_callsite_behaviors,
    encode_cleanup_plan, encode_footprint, encode_param_contracts, encode_reachability,
    encode_text_regions, join_memory_effect, join_purity_tier, join_stack_bound_kind,
};
pub use driver::{VerifyExecutor, verify_specialized_body_summary, verify_unit};
pub use flow_behavior::verify_flow_and_certify_summary;
pub use formal_osl::{
    Lean4CheckResult, OslCertificate, OslCmd, OslEventSpec, OslExtractionGap, OslFindingStatus,
    OslGradualSite, OslObligation, OslSeparation, OslShare, OslSlot, check_certificate_with_lean4,
    extract_osl_certificate,
};
pub use ho_dosl::{
    CallEffectItem, CallMode, CallSpec, CapKind, CapStore, FIELD_CALL_IMMORTAL_REACH,
    FIELD_CALL_NONESCAPING, FIELD_CALL_REPEATABLE, SubContractViolation, ViewRelationSolver,
    ViewSlot, ViewTerm, check_sub_contract,
};
pub use memory_effects::{MemoryEffectOutput, verify_memory_effects};
pub use provider::{
    CalleeContractView, CalleeOracle, DEFAULT_MAX_LOOP_ROUNDS, DEFAULT_MAX_SCC_ROUNDS,
    FcuVerifyProvider, VerifyBodyProvider, VerifyOptions, collect_direct_callees,
    default_is_copy_type, default_is_copy_type_with_tid, default_is_linear_type,
    default_is_linear_type_with_tid, default_needs_drop_type, default_needs_drop_type_with_tid,
    estimate_type_size_bytes, extract_direct_callee_decl, extract_result_rows,
    inspect_fn_signature, resolve_body_contract_header, type_contains_str, type_is_enum,
    type_is_pointer,
};
pub use scc::{PrivateScc, discover_private_scc, run_scc_kleene_fixpoint};
