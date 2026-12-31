//! FCU-native bidirectional type resolution, inference, and trait/impl selection operating
//! directly over `semantic_pool`, `fcu`, and `fcu_ptc` (replacing legacy `compiler/type_resolution`
//! with ZERO `nir` dependencies).
//!
//! Architecture (`01-semantic-pool.md` §6, `02-fcu-and-concurrency.md`, `elaboration.md`,
//! `candidate-solving.md`):
//! - [`unify`]: Zero-clone `InferenceArena<'bump>` unification, rigid/runtime guards,
//!   `NormalForm` non-unfolding, and static `freeze_type_ref` barrier preserving `RuntimeEnvId`.
//! - [`matching`]: `TypeHeadKey` extraction, uniform-depth Flurry [`StructuralPrecision`],
//!   isolated checkpointed `match_impl_head`, and `match_signature`.
//! - [`coherence`]: Orphan ownership, 6-builtin-package exemption (`PackageFlags::BUILTIN_IMPL_EXEMPT`),
//!   non-root module-subtree locality, and pairwise bucket `COHERENCE_OVERLAP` checking.
//! - [`impl_select`]: O(1) SwissTable `FrozenImplIndex` & `FrozenInherentIndex` lookup with automatic
//!   `DepGraph` (`Dependee::ImplSet` / `BlanketImplSet` / `InherentSet`) recording, `LocalImplOverlay`,
//!   `MountedNamedImpls`, precision ordering, and contextual trait priority.
//! - [`capabilities`]: Lexical `requires T :- Trait` discharge, super-trait closure, cycle & fuel guards.
//! - [`obligations`]: Unit-local rollback-capable [`ObligationQueue`] with fixpoint solver.
//! - [`calls`]: Cooperative sibling-argument bidirectional lambda inference, source-order eval plan,
//!   named/default/optional/implicit/quote/generic-variadic parameter routing, and `quote .allocator`.
//! - [`associated`]: `Self.Item` / `Self.as(Trait).Assoc` projection via `pt.ensure_trait_assoc(...)`
//!   and recursive normalization.
//! - [`dispatch`]: `dyn Trait<args>` object-safety validation and deterministic [`VtableLayout`].

pub mod associated;
pub mod calls;
pub mod canonical;
pub mod capabilities;
pub mod codec;
pub mod coherence;
pub mod dispatch;
pub mod error;
pub mod impl_select;
pub mod matching;
pub mod obligations;
pub mod ptc_bridge;
pub mod unify;

// ── Top-Level Re-Exports ────────────────────────────────────────────────────

pub use associated::{
    AssocQuery, AssocResolution, contains_symbolic_param, is_impl_overridable_for_subject,
    is_impl_overridable_for_subject_driving, normalize_associated_types, project_associated_type,
    project_associated_value, term_specificity_score,
};
pub use calls::{
    ArgPassing, CallArg, CallArgKind, CallParamSpec, CallRoutingPlan, CallScheme, ClauseParamKind,
    ClauseParamSpec, EvalPlanStep, ExplicitClauseArg, FnLambdaChecker, LambdaChecker,
    NoLambdaChecker, ParamRole, ResolvedCall, RoutedParamSource, infer_call, route_call_arguments,
};
pub use canonical::{
    CanonicalAnswer, CanonicalGoalKey, CanonicalOpenGoal, CanonicalTerm, ResolutionWorldStamp,
    ValidatedSelectionCache, canonicalize_open_goal,
};
pub use capabilities::{
    CapabilityEnv, CapabilityOutcome, CapabilityWitness, NegativeBoundOutcome, SearchStats,
    TraitGoal, discharge_clauses, discharge_trait_goal, discharge_trait_goal_with_stats,
    prove_negative_trait_bound,
};
pub use codec::{
    ClauseItem, DecodedImplClauses, ParamDecl, clause_tag, decode_clauses, decode_decl_slice,
    decode_impl_clauses, decode_param_decls, decode_phase_slice, encode_clauses, encode_decl_slice,
    encode_param_decls, encode_phase_slice,
};
pub use coherence::{
    CoherenceReport, OwnershipResult, PairAssessment, check_anonymous_subtree_locality,
    check_bucket_coherence, check_closure_subject, check_impl_ownership, check_inherent_ownership,
    heads_overlap, is_builtin_impl_exempt_pkg, is_builtin_target_type,
};
pub use dispatch::{
    DispatchSlot, ObjectSafetyError, VtableLayout, build_vtable_layout, check_supertrait_acyclic,
    resolve_dyn_method, validate_dyn_method_call, verify_dyn_coercion,
};
pub use error::{
    Budget, BudgetExhausted, COHERENCE_OVERLAP_CODE, CallError, CoherenceConflict,
    DEFAULT_BUDGET_STEPS, DEFAULT_MAX_DEPTH, OwnershipError, QueryPhase, UnifyError,
};
pub use impl_select::{
    ImplQueryContext, ImplSelection, ImplSource, LocalImplOverlay, MemberSourceSelection,
    MountedNamedImpls, NoExec, SelectedImpl, impl_matches_trait, is_comptime_trait,
    resolve_inherent_members, select_impl, select_impl_driving, select_member_trait_source,
};
pub use matching::{
    HeadMatchResult, StructuralHead, StructuralKey, StructuralPrecision,
    compute_impl_head_precision, compute_structural_precision, is_builtin_type_head,
    match_impl_head, match_signature, type_head_key_of_infer, type_head_key_of_term,
};
pub use obligations::{
    Obligation, ObligationCheckpoint, ObligationError, ObligationId, ObligationQueue,
    ObligationStatus, SolveOutcome,
};
pub use ptc_bridge::{FcuPtcAdapter, NoPtcOracle, PtcDecision, PtcOracle};
pub use unify::{
    UnifyOptions, collect_bound_indices, collect_unresolved_metas, contains_global_runtime,
    contains_rigid, extract_single_runtime_atom, freeze_type_ref, has_bound_at, has_bound_below,
    infer_term_sort, occurs_in, resolve_infer_term, runtime_atom_to_type_ref, unify,
    unify_with_ptc,
};
