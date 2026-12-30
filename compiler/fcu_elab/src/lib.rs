//! FCU-native stack-local [`UnitElab<'pt, 'fcu, 'bump>`], 100% unit-local [`LocalUndoLog`],
//! per-file HIR ingestion, and single-flight demand-driven HIR -> `Fcu` / `BodyIr` / `FnVerify`
//! elaborator replacing legacy `compiler/elaboration`'s `Checker`, `parallel.rs`, `world_cache.rs`,
//! `incremental.rs`, and `required.rs`.
//!
//! Architecture authority:
//! - `docs/compilation/fcu-architecture/00-overview-and-roadmap.md`
//! - `docs/compilation/fcu-architecture/01-semantic-pool.md`
//! - `docs/compilation/fcu-architecture/02-fcu-and-concurrency.md`
//! - `docs/compilation/fcu-architecture/03-body-ir-and-comptime.md`
//! - `AGENTS.md` §5

mod attributes;
pub mod cmtt_elab;
mod comptime_purity;
pub mod executor;
pub mod exprs;
pub mod flimg_codec;
pub mod hir_repr;
mod impl_scope;
pub mod ingest;
pub mod locals;
mod loop_flow;
pub mod nominals;
pub mod norm_cont;
pub mod open_fn;
pub mod patterns;
pub mod pipeline;
mod ptc_bridge;
pub mod sigs;
pub mod type_display;
pub mod undo;
pub mod unit_elab;

// ── Top-Level Canonical Re-Exports ──────────────────────────────────────────

pub use cmtt_elab::{bind_local_code_handle, elaborate_code_quote, elaborate_code_splice};
pub use executor::FcuElabExecutor;
pub use exprs::{decide_alloc_err_for_call, elaborate_body_in_unit, elaborate_expr};
pub use flimg_codec::{
    FLIMG_COMPILER_ABI_HASH, export_package_to_flimg, export_package_to_flimg_with_exec,
    export_package_to_flimg_with_options, load_package_hir_files_from_flimg, mount_mapped_flimg,
    mount_upstream_flimg,
};
pub use hir_repr::{
    OWNED_FILE_HIR_MAGIC, OWNED_FILE_HIR_VERSION, OwnedBodyId, OwnedExprId, OwnedFileHir,
    OwnedItem, OwnedItemKind, OwnedPatId, decode_owned_file_hir, encode_owned_file_hir,
    hash_owned_item,
};
pub use ingest::{
    BUILTIN_IMPL_EXEMPT_PACKAGES, HirFileInput, IngestReport, PackageInput, PackageSource,
    default_package_flags, ingest_packages, ingest_packages_into, ingest_single_hir_package,
    is_builtin_impl_exempt_package, notify_decl_source_change,
};
pub use locals::{
    LocalExtra, LocalSlot, LocalSlotFlags, LocalTable, NO_COLD_EXTRA, NO_HIR_LOCAL, NO_INFER_TY,
};
pub use nominals::{FcuLayoutWorld, elaborate_nominal_header, elaborate_nominal_layout};
pub use norm_cont::{
    DEFAULT_MAX_GOAL_STEPS, DeferredGoal, DeferredGoalKind, DeferredResidual, DeferredResidualKind,
    GoalId, GoalQueue, GoalStallReason, GoalState, GoalStepAction, NormContCheckpoint,
    NormContState, ResidualMode, ResidualViolation, WaitKey, WaitTicket,
    term_contains_symbolic_binder,
};
pub use open_fn::{
    apply_decide_alloc_err, canonicalize_and_intern_open_instance, elaborate_open_instance,
    ensure_open_instance_for_call, has_local_runtime_env, is_default_allocator_term,
    make_runtime_dependent_type_ref,
};
pub use patterns::{ElabPattern, compile_match_plan, elaborate_pattern};
pub use pipeline::{
    ElabReport, collect_package_check_roots, collect_published_summaries, elaborate_and_check_fcu,
    elaborate_and_check_fcu_with_executor, recheck_dirty_with_early_cutoff,
};
pub use sigs::{
    TypeEvalScope, elaborate_alias_def, elaborate_decl_sig, elaborate_impl_bucket,
    elaborate_impl_header, elaborate_open_def, elaborate_trait_assoc, elaborate_trait_header,
    eval_type_expr,
};
pub use undo::{AttemptMode, LocalUndoLog, UndoCheckpoint, UndoOp, UnitBudgets, UnitModalFlags};
pub use unit_elab::{CaptureFrame, ControlFrame, EffectFrame, OccurrenceFact, UnitElab};
