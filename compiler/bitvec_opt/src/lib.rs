//! Standalone BitVec algebra lowering, algebraic rewrite, bit-blasting SAT
//! verification, and target-aware CEGIS superoptimization crate.
//!
//! Algorithmic foundations:
//! - Tseitin CNF transformation (G. Tseitin, 1968) and CDCL SAT solving
//!   (J. Marques-Silva & K. Sakallah, GRASP 1996; M. Moskewicz et al., Chaff 2001).
//! - Counterexample-Guided Inductive Synthesis (CEGIS) and loop-free bitvector
//!   synthesis (A. Solar-Lezama, 2008; S. Gulwani et al., PLDI 2011;
//!   R. Sasnauskas et al., Souper 2017).
//!
//! Strictly implements the compiler & synthesis architecture specified in
//! `docs/program-synthesis/bitvec-algebra.md`:
//! - [`ir`]: Pure finite-DAG BitVec IR, arbitrary-width [`BitValue`](ir::BitValue),
//!   [`DomainConstraint`](ir::DomainConstraint) (`P(x)`), and
//!   [`BehaviorBoundary`](ir::BehaviorBoundary) preserving evaluation order,
//!   memory versions, side effects, dynamic bounds checks, and cleanups.
//! - [`zero_width`]: `BitVec<0>` elimination pass preserving boundary contracts.
//! - [`baseline`]: Exact bit-level evaluator (`eval_region`) and `O(ceil(N/W))`
//!   machine-word baseline lowering (`BaselineProgram`) free of shift-by-`W` UB.
//! - [`rewrites`]: Verified algebraic rewrite rules and idiom recognizers with
//!   explicit [`Justification`](rewrites::Justification) certificates.
//! - [`smt`]: Self-contained Tseitin CNF bit-blaster and bounded CDCL SAT
//!   equivalence/definedness verifier.
//! - [`synth`]: Target-aware CEGIS + rewrite synthesizer, fallback to verified
//!   [`BaselineProgram`](baseline::BaselineProgram) on `Unknown(Budget)`, and
//!   [`SynthesisCache`](synth::SynthesisCache).

pub mod automata;
pub mod baseline;
pub mod combinator_fusion;
pub mod ir;
pub mod rewrites;
pub mod sexpr;
pub mod smt;
pub mod synth;
pub mod tensor_fusion;
pub mod zero_width;

pub use automata::{
    AutomataError, BoundedHistoryProof, BoundedHistoryResult, ByteClassifierPlan, ByteDfa,
    ByteRangeClause, ByteSet, MinimizedByteDfa, ParallelWindowValidator, PrefixRule, SingleTableOp,
    StateTransitionTerm, ThreeTableValidator, synthesize_byte_classifier,
    synthesize_nibble_lut_cover, synthesize_single_table_plan,
};
pub use baseline::{
    BaselineOp, BaselineProgram, EvalError, EvalResult, TraceEvent, eval_region, eval_region_value,
    lower_to_baseline,
};
pub use combinator_fusion::{
    CombinatorBudget, CombinatorEvalReport, CombinatorExpr, CombinatorFallbackReason,
    CombinatorFusionError, CombinatorFusionOutcome, CombinatorFusionStep, CombinatorJustification,
    CombinatorPurity, CombinatorValue, FoldOp, FusedPipeline, FusedSink, FusedStage, StreamElemOp,
    StreamFilterMapOp, StreamFlatMapOp, StreamPred, eval_combinator, eval_fused_pipeline,
    fuse_combinator_expr,
};
pub use ir::{
    BehaviorBoundary, BitValue, BoundaryCheck, BoundaryInput, CanonicalRegion, CleanupAction,
    CmpOp, DomainConstraint, DomainTerm, ExtractStart, InputEffect, InputIdentity, IrError, Node,
    NodeId, OutputKind, Region, RegionBuilder, top_word_mask,
};
pub use rewrites::{
    Justification, PatternKind, RecognizedPattern, RewriteResult, RewriteStep, recognize_patterns,
    simplify_region,
};
pub use smt::{
    Budget, Counterexample, CounterexampleReason, ProofCertificate, ProofOutcome, VerifyError,
    find_satisfying_inputs, half_open_to_inclusive_extract, verify_region_equivalence,
    verify_target_program,
};
pub use synth::{
    CacheKey, CachedEntry, ChosenImplementation, CostModel, FallbackReason, MultiOutputRegion,
    MultiOutputTargetProgram, ProofStatus, SynthError, SynthesisCache, SynthesisOutcome,
    SynthesisStats, TargetInst, TargetOp, TargetProfile, TargetProgram, TargetReg,
    VERIFIER_VERSION, synthesize, synthesize_mechanical_with_budget,
    synthesize_multi_output_mechanical, synthesize_with_budget,
};
pub use tensor_fusion::{
    ArithmeticMode, BinaryElemOp, ContractionCost, ReduceOp, TensorData, TensorExpr,
    TensorFallbackReason, TensorFusionBudget, TensorFusionError, TensorFusionOutcome,
    TensorFusionStep, TensorJustification, TensorOp, TensorProofStatus, TensorPurity, TensorShape,
    TensorValue, TileConfig, UnaryElemOp, compute_matmul_tiling, eval_tensor,
    evaluate_matmul_chain_cost, fuse_tensor_expr,
};
pub use zero_width::{ZeroWidthAction, ZeroWidthResult, eliminate_zero_width};
