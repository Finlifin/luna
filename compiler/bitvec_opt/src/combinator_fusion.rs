//! Verified stream & combinator deforestation pass (`CombinatorExpr`),
//! equivalence/resource-conservation checking, and safe `Unknown` fallback.
//!
//! Strictly implements `docs/program-synthesis/combinator-algebra.md` (`GAP-00-09`,
//! `WL-09-13..15`):
//! - Declarative stream IR covering `Source`, `Map`, `Filter`, `FilterMap`,
//!   `Take`, `Skip`, `Zip`, `FlatMap`, `Fold`, and `Collect`.
//! - Verified deforestation rules (`CF-R1..CF-R6`): map-map, filter-filter,
//!   map-filter / filter-map, take-map commutation (strictly refusing invalid
//!   take-over-filter or skip-over-filter commutation!), take-take / skip-skip
//!   merging, and single-pass `Fold`/`Collect` fusion.
//! - Differential equivalence verifier asserting identical output values,
//!   identical source pull counts, and exact `Once`/`Drop` resource conservation
//!   between unfused baseline and fused pipeline, falling back safely to baseline
//!   on `Unknown`.
//! - Deterministic Lisp-style S-expression `Display`; zero `.unwrap()` panics
//!   and zero `std::collections::HashMap`.

use crate::sexpr::{Quoted, write_list};
use std::collections::BTreeMap;
use std::fmt::{self, Display};

/// Purity level of a combinator callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CombinatorPurity {
    /// Impure or multi-shot / opaque external effect: fusion is forbidden.
    P0Impure,
    /// Value-pure one-shot direct passing callback.
    P4ValuePure,
    /// Total pure one-shot callback.
    P5TotalPure,
}

/// Elementwise stream map operation (`i64 -> i64`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StreamElemOp {
    Identity,
    Add(i64),
    Sub(i64),
    Mul(i64),
    Neg,
    Abs,
    Clamp {
        lo: i64,
        hi: i64,
    },
    /// Left-to-right composition: applies `ops[0]`, then `ops[1]`, ...
    Compose(Vec<StreamElemOp>),
    Opaque {
        name: String,
        purity: CombinatorPurity,
    },
}

/// Elementwise stream predicate (`i64 -> bool`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StreamPred {
    AlwaysTrue,
    AlwaysFalse,
    Gt(i64),
    Ge(i64),
    Lt(i64),
    Le(i64),
    Eq(i64),
    Ne(i64),
    /// True iff `x.rem_euclid(modulus) == rem` (returns `false` when `modulus == 0`).
    ModEq {
        modulus: i64,
        rem: i64,
    },
    /// Short-circuiting conjunction `lhs(x) && rhs(x)`.
    And(Box<StreamPred>, Box<StreamPred>),
    Not(Box<StreamPred>),
    /// Evaluate `pred(map(x))`.
    AfterMap(StreamElemOp, Box<StreamPred>),
    Opaque {
        name: String,
        purity: CombinatorPurity,
    },
}

/// Combined filter + map transducer (`i64 -> Option<i64>`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StreamFilterMapOp {
    /// Compute `y = map(x)`; emit `Some(y)` if `pred(y)` else drop `y` and return `None`.
    MapThenFilter { map: StreamElemOp, pred: StreamPred },
    /// If `pred(x)` emit `Some(map(x))` else drop `x` and return `None`.
    FilterThenMap { pred: StreamPred, map: StreamElemOp },
    /// Left-to-right short-circuiting chain of filter-map transducers.
    Chain(Vec<StreamFilterMapOp>),
    Opaque {
        name: String,
        purity: CombinatorPurity,
    },
}

/// Nested stream expansion operation (`i64 -> Vec<i64>`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StreamFlatMapOp {
    /// Emit `x` repeated `times` times.
    Repeat(usize),
    /// Emit `[x, x + offset]`.
    PairWithOffset(i64),
    /// For `x > 0`, emit `0..x.min(max_len)`.
    BoundedRange { max_len: usize },
    Opaque {
        name: String,
        purity: CombinatorPurity,
    },
}

/// Terminal reduction operator for [`CombinatorExpr::Fold`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FoldOp {
    Sum,
    Prod,
    Count,
    Min,
    Max,
    WeightedSum { multiplier: i64 },
}

/// Declarative stream/combinator expression tree.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CombinatorExpr {
    Source {
        name: String,
        is_linear_once: bool,
    },
    Map {
        op: StreamElemOp,
        input: Box<CombinatorExpr>,
    },
    Filter {
        pred: StreamPred,
        input: Box<CombinatorExpr>,
    },
    FilterMap {
        op: StreamFilterMapOp,
        input: Box<CombinatorExpr>,
    },
    Take {
        count: usize,
        input: Box<CombinatorExpr>,
    },
    Skip {
        count: usize,
        input: Box<CombinatorExpr>,
    },
    Zip {
        lhs: Box<CombinatorExpr>,
        rhs: Box<CombinatorExpr>,
    },
    FlatMap {
        op: StreamFlatMapOp,
        input: Box<CombinatorExpr>,
    },
    Fold {
        init: i64,
        op: FoldOp,
        input: Box<CombinatorExpr>,
    },
    Collect {
        input: Box<CombinatorExpr>,
    },
}

/// Single fused stage inside a deforested [`FusedPipeline`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FusedStage {
    Map(StreamElemOp),
    Filter(StreamPred),
    FilterMap(StreamFilterMapOp),
    Take(usize),
    Skip(usize),
    FlatMap(StreamFlatMapOp),
}

/// Terminal sink of a single-pass [`FusedPipeline`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FusedSink {
    Collect,
    Fold { init: i64, op: FoldOp },
}

/// Single-pass deforested transducer pipeline with zero intermediate collections.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FusedPipeline {
    pub source: String,
    pub is_linear_once: bool,
    pub stages: Vec<FusedStage>,
    pub sink: FusedSink,
}

/// Result value produced by evaluating a combinator expression.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CombinatorValue {
    Seq(Vec<i64>),
    Pairs(Vec<(i64, i64)>),
    Scalar(i64),
}

/// Evaluation result paired with source-pull and `Once`/`Drop` accounting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CombinatorEvalReport {
    pub value: CombinatorValue,
    pub pulled_from_source: BTreeMap<String, usize>,
    pub dropped_count: usize,
    pub emitted_count: usize,
}

/// Structured error returned during combinator evaluation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CombinatorFusionError {
    MissingSource { name: String },
    OpaqueOperator { name: String },
    InvalidNestedTerminal { op: &'static str },
    UnsupportedZipInput,
}

/// Formal rewrite justification certificate (`CF-R1..CF-R6`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CombinatorJustification {
    /// `CF-R1`: `Map(g, Map(f, s)) -> Map(g ∘ f, s)` (and `Map(id, s) -> s`).
    MapMapFusion,
    /// `CF-R2`: `Filter(q, Filter(p, s)) -> Filter(p && q, s)`.
    FilterFilterFusion,
    /// `CF-R3a`: `Filter(p, Map(f, s)) -> FilterMap(MapThenFilter(f, p), s)`.
    MapFilterToFilterMap,
    /// `CF-R3b`: `Map(g, Filter(p, s)) -> FilterMap(FilterThenMap(p, g), s)`.
    FilterMapFusion,
    /// `CF-R3c`: Fusing adjacent `FilterMap` / `Map` / `Filter` into a single `FilterMap`.
    FilterMapChain,
    /// `CF-R4a`: `Take(n, Map(f, s)) -> Map(f, Take(n, s))` (bounds `f` to <= `n` calls).
    TakeMapCommute,
    /// `CF-R4b`: `Take(m, Take(n, s)) -> Take(min(m, n), s)`.
    TakeTakeMerge,
    /// `CF-R4c`: `Skip(0, s) -> s` or `Skip(m, Skip(n, s)) -> Skip(m + n, s)`.
    SkipSimplify,
    /// `CF-R5`: Lower linear combinator chain into a single-pass [`FusedPipeline`].
    SinglePassDeforest,
}

/// Single recorded combinator rewrite step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CombinatorFusionStep {
    pub rule: CombinatorJustification,
    pub before: String,
    pub after: String,
}

/// Budget bounding combinator fusion rewrites and differential verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CombinatorBudget {
    pub max_rewrites: usize,
    pub max_verification_samples: usize,
}

impl Default for CombinatorBudget {
    fn default() -> Self {
        Self {
            max_rewrites: 256,
            max_verification_samples: 8,
        }
    }
}

/// Explicit reason combinator fusion returned `Unknown` and retained baseline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CombinatorFallbackReason {
    BudgetExceeded {
        rewrites_used: usize,
        max_rewrites: usize,
    },
    ImpureOperator {
        name: String,
    },
    OpaqueOperator {
        name: String,
    },
    EquivalenceCheckFailed {
        detail: String,
    },
}

/// Final outcome of [`fuse_combinator_expr`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CombinatorFusionOutcome {
    Fused {
        rewritten: CombinatorExpr,
        pipeline: Option<FusedPipeline>,
        steps: Vec<CombinatorFusionStep>,
        samples_checked: usize,
    },
    FallbackBaseline {
        baseline: CombinatorExpr,
        reason: CombinatorFallbackReason,
    },
}

// ============================================================================
// Operator helpers & evaluation
// ============================================================================

impl StreamElemOp {
    pub fn purity(&self) -> CombinatorPurity {
        match self {
            Self::Opaque { purity, .. } => *purity,
            Self::Compose(ops) => ops
                .iter()
                .map(Self::purity)
                .min()
                .unwrap_or(CombinatorPurity::P5TotalPure),
            _ => CombinatorPurity::P5TotalPure,
        }
    }

    pub fn first_opaque(&self) -> Option<(&str, CombinatorPurity)> {
        match self {
            Self::Opaque { name, purity } => Some((name.as_str(), *purity)),
            Self::Compose(ops) => ops.iter().find_map(Self::first_opaque),
            _ => None,
        }
    }

    /// Compose `outer(inner(x))` cleanly.
    pub fn compose(outer: Self, inner: Self) -> Self {
        let mut stages = Vec::new();
        push_elem_stage(&mut stages, inner);
        push_elem_stage(&mut stages, outer);
        match stages.len() {
            0 => Self::Identity,
            1 => stages.into_iter().next().unwrap_or(Self::Identity),
            _ => Self::Compose(stages),
        }
    }

    pub fn eval(&self, x: i64) -> Result<i64, CombinatorFusionError> {
        match self {
            Self::Identity => Ok(x),
            Self::Add(c) => Ok(x.wrapping_add(*c)),
            Self::Sub(c) => Ok(x.wrapping_sub(*c)),
            Self::Mul(c) => Ok(x.wrapping_mul(*c)),
            Self::Neg => Ok(x.wrapping_neg()),
            Self::Abs => Ok(x.wrapping_abs()),
            Self::Clamp { lo, hi } => Ok(x.max(*lo).min(*hi)),
            Self::Compose(ops) => {
                let mut cur = x;
                for op in ops {
                    cur = op.eval(cur)?;
                }
                Ok(cur)
            }
            Self::Opaque { name, .. } => {
                Err(CombinatorFusionError::OpaqueOperator { name: name.clone() })
            }
        }
    }
}

fn push_elem_stage(stages: &mut Vec<StreamElemOp>, op: StreamElemOp) {
    match op {
        StreamElemOp::Identity => {}
        StreamElemOp::Compose(inner) => {
            for s in inner {
                push_elem_stage(stages, s);
            }
        }
        other => stages.push(other),
    }
}

impl StreamPred {
    pub fn purity(&self) -> CombinatorPurity {
        match self {
            Self::Opaque { purity, .. } => *purity,
            Self::And(a, b) => a.purity().min(b.purity()),
            Self::Not(p) => p.purity(),
            Self::AfterMap(m, p) => m.purity().min(p.purity()),
            _ => CombinatorPurity::P5TotalPure,
        }
    }

    pub fn first_opaque(&self) -> Option<(&str, CombinatorPurity)> {
        match self {
            Self::Opaque { name, purity } => Some((name.as_str(), *purity)),
            Self::And(a, b) => a.first_opaque().or_else(|| b.first_opaque()),
            Self::Not(p) => p.first_opaque(),
            Self::AfterMap(m, p) => m.first_opaque().or_else(|| p.first_opaque()),
            _ => None,
        }
    }

    pub fn eval(&self, x: i64) -> Result<bool, CombinatorFusionError> {
        match self {
            Self::AlwaysTrue => Ok(true),
            Self::AlwaysFalse => Ok(false),
            Self::Gt(c) => Ok(x > *c),
            Self::Ge(c) => Ok(x >= *c),
            Self::Lt(c) => Ok(x < *c),
            Self::Le(c) => Ok(x <= *c),
            Self::Eq(c) => Ok(x == *c),
            Self::Ne(c) => Ok(x != *c),
            Self::ModEq { modulus, rem } => {
                if *modulus == 0 {
                    Ok(false)
                } else if *modulus == 1 || *modulus == -1 {
                    // Euclidean remainder modulo ±1 is always 0 (avoids `i64::MIN.rem_euclid(-1)` overflow).
                    Ok(*rem == 0)
                } else {
                    Ok(x.rem_euclid(*modulus) == *rem)
                }
            }
            Self::And(a, b) => {
                // Short-circuiting conjunction: never evaluates `b` if `a` is false.
                if !a.eval(x)? {
                    return Ok(false);
                }
                b.eval(x)
            }
            Self::Not(p) => Ok(!p.eval(x)?),
            Self::AfterMap(m, p) => {
                let y = m.eval(x)?;
                p.eval(y)
            }
            Self::Opaque { name, .. } => {
                Err(CombinatorFusionError::OpaqueOperator { name: name.clone() })
            }
        }
    }
}

impl StreamFilterMapOp {
    pub fn purity(&self) -> CombinatorPurity {
        match self {
            Self::MapThenFilter { map, pred } => map.purity().min(pred.purity()),
            Self::FilterThenMap { pred, map } => pred.purity().min(map.purity()),
            Self::Chain(ops) => ops
                .iter()
                .map(Self::purity)
                .min()
                .unwrap_or(CombinatorPurity::P5TotalPure),
            Self::Opaque { purity, .. } => *purity,
        }
    }

    pub fn first_opaque(&self) -> Option<(&str, CombinatorPurity)> {
        match self {
            Self::MapThenFilter { map, pred } => map.first_opaque().or_else(|| pred.first_opaque()),
            Self::FilterThenMap { pred, map } => pred.first_opaque().or_else(|| map.first_opaque()),
            Self::Chain(ops) => ops.iter().find_map(Self::first_opaque),
            Self::Opaque { name, purity } => Some((name.as_str(), *purity)),
        }
    }

    pub fn chain(first: Self, second: Self) -> Self {
        let mut out = Vec::new();
        push_fm_stage(&mut out, first);
        push_fm_stage(&mut out, second);
        if out.len() == 1 {
            out.into_iter().next().unwrap_or(Self::FilterThenMap {
                pred: StreamPred::AlwaysTrue,
                map: StreamElemOp::Identity,
            })
        } else {
            Self::Chain(out)
        }
    }

    pub fn eval(&self, x: i64) -> Result<Option<i64>, CombinatorFusionError> {
        match self {
            Self::MapThenFilter { map, pred } => {
                let y = map.eval(x)?;
                if pred.eval(y)? { Ok(Some(y)) } else { Ok(None) }
            }
            Self::FilterThenMap { pred, map } => {
                if pred.eval(x)? {
                    Ok(Some(map.eval(x)?))
                } else {
                    Ok(None)
                }
            }
            Self::Chain(ops) => {
                let mut cur = x;
                for op in ops {
                    match op.eval(cur)? {
                        Some(next) => cur = next,
                        None => return Ok(None),
                    }
                }
                Ok(Some(cur))
            }
            Self::Opaque { name, .. } => {
                Err(CombinatorFusionError::OpaqueOperator { name: name.clone() })
            }
        }
    }
}

fn push_fm_stage(out: &mut Vec<StreamFilterMapOp>, op: StreamFilterMapOp) {
    match op {
        StreamFilterMapOp::Chain(inner) => {
            for s in inner {
                push_fm_stage(out, s);
            }
        }
        other => out.push(other),
    }
}

impl StreamFlatMapOp {
    pub fn purity(&self) -> CombinatorPurity {
        match self {
            Self::Opaque { purity, .. } => *purity,
            _ => CombinatorPurity::P5TotalPure,
        }
    }

    pub fn first_opaque(&self) -> Option<(&str, CombinatorPurity)> {
        match self {
            Self::Opaque { name, purity } => Some((name.as_str(), *purity)),
            _ => None,
        }
    }

    pub fn eval(&self, x: i64) -> Result<Vec<i64>, CombinatorFusionError> {
        match self {
            Self::Repeat(k) => Ok(vec![x; *k]),
            Self::PairWithOffset(off) => Ok(vec![x, x.wrapping_add(*off)]),
            Self::BoundedRange { max_len } => {
                if x <= 0 {
                    Ok(Vec::new())
                } else {
                    let count = (x as usize).min(*max_len);
                    Ok((0..count).map(|i| i as i64).collect())
                }
            }
            Self::Opaque { name, .. } => {
                Err(CombinatorFusionError::OpaqueOperator { name: name.clone() })
            }
        }
    }
}

impl FoldOp {
    pub fn step(self, acc: i64, item: i64) -> i64 {
        match self {
            Self::Sum => acc.wrapping_add(item),
            Self::Prod => acc.wrapping_mul(item),
            Self::Count => acc.wrapping_add(1),
            Self::Min => acc.min(item),
            Self::Max => acc.max(item),
            Self::WeightedSum { multiplier } => acc.wrapping_add(item.wrapping_mul(multiplier)),
        }
    }
}

// ============================================================================
// CombinatorExpr builders & queries
// ============================================================================

impl CombinatorExpr {
    pub fn source(name: impl Into<String>) -> Self {
        Self::Source {
            name: name.into(),
            is_linear_once: false,
        }
    }

    pub fn linear_source(name: impl Into<String>) -> Self {
        Self::Source {
            name: name.into(),
            is_linear_once: true,
        }
    }

    pub fn map(self, op: StreamElemOp) -> Self {
        Self::Map {
            op,
            input: Box::new(self),
        }
    }

    pub fn filter(self, pred: StreamPred) -> Self {
        Self::Filter {
            pred,
            input: Box::new(self),
        }
    }

    pub fn filter_map(self, op: StreamFilterMapOp) -> Self {
        Self::FilterMap {
            op,
            input: Box::new(self),
        }
    }

    pub fn take(self, count: usize) -> Self {
        Self::Take {
            count,
            input: Box::new(self),
        }
    }

    pub fn skip(self, count: usize) -> Self {
        Self::Skip {
            count,
            input: Box::new(self),
        }
    }

    pub fn zip(self, rhs: Self) -> Self {
        Self::Zip {
            lhs: Box::new(self),
            rhs: Box::new(rhs),
        }
    }

    pub fn flat_map(self, op: StreamFlatMapOp) -> Self {
        Self::FlatMap {
            op,
            input: Box::new(self),
        }
    }

    pub fn fold(self, init: i64, op: FoldOp) -> Self {
        Self::Fold {
            init,
            op,
            input: Box::new(self),
        }
    }

    pub fn collect(self) -> Self {
        Self::Collect {
            input: Box::new(self),
        }
    }

    pub fn first_opaque(&self) -> Option<(&str, CombinatorPurity)> {
        match self {
            Self::Source { .. } => None,
            Self::Map { op, input } => op.first_opaque().or_else(|| input.first_opaque()),
            Self::Filter { pred, input } => pred.first_opaque().or_else(|| input.first_opaque()),
            Self::FilterMap { op, input } => op.first_opaque().or_else(|| input.first_opaque()),
            Self::FlatMap { op, input } => op.first_opaque().or_else(|| input.first_opaque()),
            Self::Take { input, .. }
            | Self::Skip { input, .. }
            | Self::Fold { input, .. }
            | Self::Collect { input } => input.first_opaque(),
            Self::Zip { lhs, rhs } => lhs.first_opaque().or_else(|| rhs.first_opaque()),
        }
    }

    pub fn collect_sources(&self) -> Vec<String> {
        let mut set = std::collections::BTreeSet::new();
        collect_combinator_sources(self, &mut set);
        set.into_iter().collect()
    }
}

fn collect_combinator_sources(expr: &CombinatorExpr, out: &mut std::collections::BTreeSet<String>) {
    match expr {
        CombinatorExpr::Source { name, .. } => {
            out.insert(name.clone());
        }
        CombinatorExpr::Map { input, .. }
        | CombinatorExpr::Filter { input, .. }
        | CombinatorExpr::FilterMap { input, .. }
        | CombinatorExpr::Take { input, .. }
        | CombinatorExpr::Skip { input, .. }
        | CombinatorExpr::FlatMap { input, .. }
        | CombinatorExpr::Fold { input, .. }
        | CombinatorExpr::Collect { input } => collect_combinator_sources(input, out),
        CombinatorExpr::Zip { lhs, rhs } => {
            collect_combinator_sources(lhs, out);
            collect_combinator_sources(rhs, out);
        }
    }
}

// ============================================================================
// Reference Pull-Based Evaluator & Fused Single-Pass Evaluator
// ============================================================================

struct EvalTracker {
    pulled: BTreeMap<String, usize>,
    dropped: usize,
}

impl EvalTracker {
    fn new() -> Self {
        Self {
            pulled: BTreeMap::new(),
            dropped: 0,
        }
    }
}

/// Evaluate a [`CombinatorExpr`] lazily (pull-based) so `Take` short-circuits upstream pulls
/// identically to push-based direct-passing `#emit_item` with early `break`.
pub fn eval_combinator(
    expr: &CombinatorExpr,
    env: &BTreeMap<String, Vec<i64>>,
) -> Result<CombinatorEvalReport, CombinatorFusionError> {
    let mut tracker = EvalTracker::new();
    match expr {
        CombinatorExpr::Fold { init, op, input } => {
            let mut acc = *init;
            let mut emitted = 0usize;
            eval_stream_push(input, env, &mut tracker, &mut |item| {
                acc = op.step(acc, item);
                emitted += 1;
                true
            })?;
            Ok(CombinatorEvalReport {
                value: CombinatorValue::Scalar(acc),
                pulled_from_source: tracker.pulled,
                dropped_count: tracker.dropped,
                emitted_count: emitted,
            })
        }
        CombinatorExpr::Collect { input } => {
            if let CombinatorExpr::Zip { lhs, rhs } = input.as_ref() {
                let mut l_items = Vec::new();
                eval_stream_push(lhs, env, &mut tracker, &mut |x| {
                    l_items.push(x);
                    true
                })?;
                let mut r_items = Vec::new();
                eval_stream_push(rhs, env, &mut tracker, &mut |y| {
                    r_items.push(y);
                    true
                })?;
                let pairs_len = l_items.len().min(r_items.len());
                tracker.dropped += (l_items.len() - pairs_len) + (r_items.len() - pairs_len);
                let pairs: Vec<(i64, i64)> = l_items.into_iter().zip(r_items).collect();
                let emitted = pairs.len();
                return Ok(CombinatorEvalReport {
                    value: CombinatorValue::Pairs(pairs),
                    pulled_from_source: tracker.pulled,
                    dropped_count: tracker.dropped,
                    emitted_count: emitted,
                });
            }
            let mut seq = Vec::new();
            eval_stream_push(input, env, &mut tracker, &mut |item| {
                seq.push(item);
                true
            })?;
            let emitted = seq.len();
            Ok(CombinatorEvalReport {
                value: CombinatorValue::Seq(seq),
                pulled_from_source: tracker.pulled,
                dropped_count: tracker.dropped,
                emitted_count: emitted,
            })
        }
        CombinatorExpr::Zip { lhs, rhs } => {
            let wrapped = CombinatorExpr::Collect {
                input: Box::new(CombinatorExpr::Zip {
                    lhs: lhs.clone(),
                    rhs: rhs.clone(),
                }),
            };
            eval_combinator(&wrapped, env)
        }
        stream_expr => {
            let mut seq = Vec::new();
            eval_stream_push(stream_expr, env, &mut tracker, &mut |item| {
                seq.push(item);
                true
            })?;
            let emitted = seq.len();
            Ok(CombinatorEvalReport {
                value: CombinatorValue::Seq(seq),
                pulled_from_source: tracker.pulled,
                dropped_count: tracker.dropped,
                emitted_count: emitted,
            })
        }
    }
}

/// Push-based stream evaluator: `sink` returns `true` to continue or `false` to short-circuit.
fn eval_stream_push(
    expr: &CombinatorExpr,
    env: &BTreeMap<String, Vec<i64>>,
    tracker: &mut EvalTracker,
    sink: &mut dyn FnMut(i64) -> bool,
) -> Result<(), CombinatorFusionError> {
    match expr {
        CombinatorExpr::Source { name, .. } => {
            let items = env
                .get(name)
                .ok_or_else(|| CombinatorFusionError::MissingSource { name: name.clone() })?;
            for &item in items {
                *tracker.pulled.entry(name.clone()).or_insert(0) += 1;
                if !sink(item) {
                    break;
                }
            }
            Ok(())
        }
        CombinatorExpr::Map { op, input } => {
            let mut err: Option<CombinatorFusionError> = None;
            eval_stream_push(input, env, tracker, &mut |item| match op.eval(item) {
                Ok(mapped) => sink(mapped),
                Err(e) => {
                    err = Some(e);
                    false
                }
            })?;
            if let Some(e) = err {
                return Err(e);
            }
            Ok(())
        }
        CombinatorExpr::Filter { pred, input } => {
            let mut err: Option<CombinatorFusionError> = None;
            let mut dropped_local = 0usize;
            eval_stream_push(input, env, tracker, &mut |item| match pred.eval(item) {
                Ok(true) => sink(item),
                Ok(false) => {
                    dropped_local += 1;
                    true
                }
                Err(e) => {
                    err = Some(e);
                    false
                }
            })?;
            tracker.dropped += dropped_local;
            if let Some(e) = err {
                return Err(e);
            }
            Ok(())
        }
        CombinatorExpr::FilterMap { op, input } => {
            let mut err: Option<CombinatorFusionError> = None;
            let mut dropped_local = 0usize;
            eval_stream_push(input, env, tracker, &mut |item| match op.eval(item) {
                Ok(Some(out)) => sink(out),
                Ok(None) => {
                    dropped_local += 1;
                    true
                }
                Err(e) => {
                    err = Some(e);
                    false
                }
            })?;
            tracker.dropped += dropped_local;
            if let Some(e) = err {
                return Err(e);
            }
            Ok(())
        }
        CombinatorExpr::Take { count, input } => {
            if *count == 0 {
                return Ok(());
            }
            let mut remaining = *count;
            eval_stream_push(input, env, tracker, &mut |item| {
                if remaining == 0 {
                    return false;
                }
                remaining -= 1;
                let keep_going = sink(item);
                keep_going && remaining > 0
            })
        }
        CombinatorExpr::Skip { count, input } => {
            let mut to_skip = *count;
            let mut dropped_local = 0usize;
            eval_stream_push(input, env, tracker, &mut |item| {
                if to_skip > 0 {
                    to_skip -= 1;
                    dropped_local += 1;
                    return true;
                }
                sink(item)
            })?;
            tracker.dropped += dropped_local;
            Ok(())
        }
        CombinatorExpr::FlatMap { op, input } => {
            let mut err: Option<CombinatorFusionError> = None;
            let mut dropped_local = 0usize;
            eval_stream_push(input, env, tracker, &mut |item| match op.eval(item) {
                Ok(expanded) => {
                    if expanded.is_empty() {
                        dropped_local += 1;
                        return true;
                    }
                    for sub in expanded {
                        if !sink(sub) {
                            return false;
                        }
                    }
                    true
                }
                Err(e) => {
                    err = Some(e);
                    false
                }
            })?;
            tracker.dropped += dropped_local;
            if let Some(e) = err {
                return Err(e);
            }
            Ok(())
        }
        CombinatorExpr::Zip { .. } => Err(CombinatorFusionError::UnsupportedZipInput),
        CombinatorExpr::Fold { .. } => {
            Err(CombinatorFusionError::InvalidNestedTerminal { op: "fold" })
        }
        CombinatorExpr::Collect { .. } => {
            Err(CombinatorFusionError::InvalidNestedTerminal { op: "collect" })
        }
    }
}

/// Execute a single-pass deforested [`FusedPipeline`] with zero intermediate allocations.
pub fn eval_fused_pipeline(
    pipeline: &FusedPipeline,
    env: &BTreeMap<String, Vec<i64>>,
) -> Result<CombinatorEvalReport, CombinatorFusionError> {
    let items = env
        .get(&pipeline.source)
        .ok_or_else(|| CombinatorFusionError::MissingSource {
            name: pipeline.source.clone(),
        })?;
    let mut pulled = BTreeMap::new();
    let mut dropped = 0usize;
    let mut emitted = 0usize;
    let mut skip_rem: Vec<usize> = pipeline
        .stages
        .iter()
        .map(|s| match s {
            FusedStage::Skip(n) => *n,
            _ => 0,
        })
        .collect();
    let mut take_rem: Vec<usize> = pipeline
        .stages
        .iter()
        .map(|s| match s {
            FusedStage::Take(n) => *n,
            _ => usize::MAX,
        })
        .collect();

    let mut out_seq = Vec::new();
    let mut fold_acc = match pipeline.sink {
        FusedSink::Collect => 0,
        FusedSink::Fold { init, .. } => init,
    };

    // Short-circuit immediately if any Take(0) appears with no preceding side-effectful stage.
    if pipeline
        .stages
        .iter()
        .any(|s| matches!(s, FusedStage::Take(0)))
    {
        let value = match pipeline.sink {
            FusedSink::Collect => CombinatorValue::Seq(Vec::new()),
            FusedSink::Fold { init, .. } => CombinatorValue::Scalar(init),
        };
        return Ok(CombinatorEvalReport {
            value,
            pulled_from_source: pulled,
            dropped_count: 0,
            emitted_count: 0,
        });
    }

    let mut stopped = false;
    for &item in items {
        if stopped {
            break;
        }
        *pulled.entry(pipeline.source.clone()).or_insert(0) += 1;
        let cont = run_fused_stage(
            &pipeline.stages,
            0,
            item,
            &mut skip_rem,
            &mut take_rem,
            &mut dropped,
            &mut emitted,
            pipeline.sink,
            &mut out_seq,
            &mut fold_acc,
        )?;
        if !cont {
            stopped = true;
        }
    }

    let value = match pipeline.sink {
        FusedSink::Collect => CombinatorValue::Seq(out_seq),
        FusedSink::Fold { .. } => CombinatorValue::Scalar(fold_acc),
    };
    Ok(CombinatorEvalReport {
        value,
        pulled_from_source: pulled,
        dropped_count: dropped,
        emitted_count: emitted,
    })
}

#[allow(clippy::too_many_arguments)]
fn run_fused_stage(
    stages: &[FusedStage],
    idx: usize,
    item: i64,
    skip_rem: &mut [usize],
    take_rem: &mut [usize],
    dropped: &mut usize,
    emitted: &mut usize,
    sink: FusedSink,
    out_seq: &mut Vec<i64>,
    fold_acc: &mut i64,
) -> Result<bool, CombinatorFusionError> {
    if idx == stages.len() {
        *emitted += 1;
        match sink {
            FusedSink::Collect => out_seq.push(item),
            FusedSink::Fold { op, .. } => *fold_acc = op.step(*fold_acc, item),
        }
        return Ok(true);
    }

    match &stages[idx] {
        FusedStage::Map(op) => {
            let next = op.eval(item)?;
            run_fused_stage(
                stages,
                idx + 1,
                next,
                skip_rem,
                take_rem,
                dropped,
                emitted,
                sink,
                out_seq,
                fold_acc,
            )
        }
        FusedStage::Filter(pred) => {
            if pred.eval(item)? {
                run_fused_stage(
                    stages,
                    idx + 1,
                    item,
                    skip_rem,
                    take_rem,
                    dropped,
                    emitted,
                    sink,
                    out_seq,
                    fold_acc,
                )
            } else {
                *dropped += 1;
                Ok(true)
            }
        }
        FusedStage::FilterMap(op) => match op.eval(item)? {
            Some(next) => run_fused_stage(
                stages,
                idx + 1,
                next,
                skip_rem,
                take_rem,
                dropped,
                emitted,
                sink,
                out_seq,
                fold_acc,
            ),
            None => {
                *dropped += 1;
                Ok(true)
            }
        },
        FusedStage::Skip(_) => {
            if skip_rem[idx] > 0 {
                skip_rem[idx] -= 1;
                *dropped += 1;
                Ok(true)
            } else {
                run_fused_stage(
                    stages,
                    idx + 1,
                    item,
                    skip_rem,
                    take_rem,
                    dropped,
                    emitted,
                    sink,
                    out_seq,
                    fold_acc,
                )
            }
        }
        FusedStage::Take(_) => {
            if take_rem[idx] == 0 {
                return Ok(false);
            }
            take_rem[idx] -= 1;
            let cont = run_fused_stage(
                stages,
                idx + 1,
                item,
                skip_rem,
                take_rem,
                dropped,
                emitted,
                sink,
                out_seq,
                fold_acc,
            )?;
            Ok(cont && take_rem[idx] > 0)
        }
        FusedStage::FlatMap(op) => {
            let expanded = op.eval(item)?;
            if expanded.is_empty() {
                *dropped += 1;
                return Ok(true);
            }
            for sub in expanded {
                let cont = run_fused_stage(
                    stages,
                    idx + 1,
                    sub,
                    skip_rem,
                    take_rem,
                    dropped,
                    emitted,
                    sink,
                    out_seq,
                    fold_acc,
                )?;
                if !cont {
                    return Ok(false);
                }
            }
            Ok(true)
        }
    }
}

// ============================================================================
// Verified Combinator Fusion Pass
// ============================================================================

/// Fuse a [`CombinatorExpr`] under `budget`, verifying exact output, pull-count, and `Once`/`Drop`
/// equivalence against the unfused baseline. Falls back safely to baseline on `Unknown`.
pub fn fuse_combinator_expr(
    baseline: &CombinatorExpr,
    budget: CombinatorBudget,
) -> CombinatorFusionOutcome {
    if let Some((name, purity)) = baseline.first_opaque() {
        let reason = if purity == CombinatorPurity::P0Impure {
            CombinatorFallbackReason::ImpureOperator {
                name: name.to_string(),
            }
        } else {
            CombinatorFallbackReason::OpaqueOperator {
                name: name.to_string(),
            }
        };
        return CombinatorFusionOutcome::FallbackBaseline {
            baseline: baseline.clone(),
            reason,
        };
    }

    let mut steps = Vec::new();
    let mut rewrites_used = 0usize;
    let rewritten = match rewrite_combinator(
        baseline,
        budget.max_rewrites,
        &mut rewrites_used,
        &mut steps,
    ) {
        Ok(e) => e,
        Err(reason) => {
            return CombinatorFusionOutcome::FallbackBaseline {
                baseline: baseline.clone(),
                reason,
            };
        }
    };

    let pipeline = lower_to_fused_pipeline(&rewritten);
    if pipeline.is_some() {
        steps.push(CombinatorFusionStep {
            rule: CombinatorJustification::SinglePassDeforest,
            before: rewritten.to_string(),
            after: pipeline
                .as_ref()
                .map_or_else(String::new, ToString::to_string),
        });
    }

    let samples = budget.max_verification_samples.max(1);
    if let Err(detail) =
        verify_combinator_equivalence(baseline, &rewritten, pipeline.as_ref(), samples)
    {
        return CombinatorFusionOutcome::FallbackBaseline {
            baseline: baseline.clone(),
            reason: CombinatorFallbackReason::EquivalenceCheckFailed { detail },
        };
    }

    CombinatorFusionOutcome::Fused {
        rewritten,
        pipeline,
        steps,
        samples_checked: samples,
    }
}

fn consume_comb_rewrite(
    rewrites_used: &mut usize,
    max_rewrites: usize,
) -> Result<(), CombinatorFallbackReason> {
    if *rewrites_used >= max_rewrites {
        return Err(CombinatorFallbackReason::BudgetExceeded {
            rewrites_used: *rewrites_used,
            max_rewrites,
        });
    }
    *rewrites_used += 1;
    Ok(())
}

fn rewrite_combinator(
    expr: &CombinatorExpr,
    max_rewrites: usize,
    rewrites_used: &mut usize,
    steps: &mut Vec<CombinatorFusionStep>,
) -> Result<CombinatorExpr, CombinatorFallbackReason> {
    let rebuilt = match expr {
        CombinatorExpr::Source { .. } => expr.clone(),
        CombinatorExpr::Map { op, input } => CombinatorExpr::Map {
            op: op.clone(),
            input: Box::new(rewrite_combinator(
                input,
                max_rewrites,
                rewrites_used,
                steps,
            )?),
        },
        CombinatorExpr::Filter { pred, input } => CombinatorExpr::Filter {
            pred: pred.clone(),
            input: Box::new(rewrite_combinator(
                input,
                max_rewrites,
                rewrites_used,
                steps,
            )?),
        },
        CombinatorExpr::FilterMap { op, input } => CombinatorExpr::FilterMap {
            op: op.clone(),
            input: Box::new(rewrite_combinator(
                input,
                max_rewrites,
                rewrites_used,
                steps,
            )?),
        },
        CombinatorExpr::Take { count, input } => CombinatorExpr::Take {
            count: *count,
            input: Box::new(rewrite_combinator(
                input,
                max_rewrites,
                rewrites_used,
                steps,
            )?),
        },
        CombinatorExpr::Skip { count, input } => CombinatorExpr::Skip {
            count: *count,
            input: Box::new(rewrite_combinator(
                input,
                max_rewrites,
                rewrites_used,
                steps,
            )?),
        },
        CombinatorExpr::Zip { lhs, rhs } => CombinatorExpr::Zip {
            lhs: Box::new(rewrite_combinator(lhs, max_rewrites, rewrites_used, steps)?),
            rhs: Box::new(rewrite_combinator(rhs, max_rewrites, rewrites_used, steps)?),
        },
        CombinatorExpr::FlatMap { op, input } => CombinatorExpr::FlatMap {
            op: op.clone(),
            input: Box::new(rewrite_combinator(
                input,
                max_rewrites,
                rewrites_used,
                steps,
            )?),
        },
        CombinatorExpr::Fold { init, op, input } => CombinatorExpr::Fold {
            init: *init,
            op: *op,
            input: Box::new(rewrite_combinator(
                input,
                max_rewrites,
                rewrites_used,
                steps,
            )?),
        },
        CombinatorExpr::Collect { input } => CombinatorExpr::Collect {
            input: Box::new(rewrite_combinator(
                input,
                max_rewrites,
                rewrites_used,
                steps,
            )?),
        },
    };

    let mut cur = rebuilt;
    loop {
        if let Some((next, rule)) = try_rewrite_combinator_once(&cur) {
            consume_comb_rewrite(rewrites_used, max_rewrites)?;
            steps.push(CombinatorFusionStep {
                rule,
                before: cur.to_string(),
                after: next.to_string(),
            });
            cur = next;
        } else {
            return Ok(cur);
        }
    }
}

fn try_rewrite_combinator_once(
    expr: &CombinatorExpr,
) -> Option<(CombinatorExpr, CombinatorJustification)> {
    match expr {
        // CF-R1: Map(id, s) -> s and Map(g, Map(f, s)) -> Map(g ∘ f, s)
        CombinatorExpr::Map {
            op: StreamElemOp::Identity,
            input,
        } => Some(((**input).clone(), CombinatorJustification::MapMapFusion)),
        CombinatorExpr::Map { op: outer, input } => match input.as_ref() {
            CombinatorExpr::Map {
                op: inner,
                input: base,
            } => Some((
                CombinatorExpr::Map {
                    op: StreamElemOp::compose(outer.clone(), inner.clone()),
                    input: base.clone(),
                },
                CombinatorJustification::MapMapFusion,
            )),
            // CF-R3b: Map(g, Filter(p, s)) -> FilterMap(FilterThenMap(p, g), s)
            CombinatorExpr::Filter { pred, input: base } => Some((
                CombinatorExpr::FilterMap {
                    op: StreamFilterMapOp::FilterThenMap {
                        pred: pred.clone(),
                        map: outer.clone(),
                    },
                    input: base.clone(),
                },
                CombinatorJustification::FilterMapFusion,
            )),
            // CF-R3c: Map(g, FilterMap(fm, s)) -> FilterMap(Chain(fm, g), s)
            CombinatorExpr::FilterMap {
                op: fm,
                input: base,
            } => Some((
                CombinatorExpr::FilterMap {
                    op: StreamFilterMapOp::chain(
                        fm.clone(),
                        StreamFilterMapOp::FilterThenMap {
                            pred: StreamPred::AlwaysTrue,
                            map: outer.clone(),
                        },
                    ),
                    input: base.clone(),
                },
                CombinatorJustification::FilterMapChain,
            )),
            _ => None,
        },
        // CF-R2: Filter(AlwaysTrue, s) -> s and Filter(q, Filter(p, s)) -> Filter(p && q, s)
        CombinatorExpr::Filter {
            pred: StreamPred::AlwaysTrue,
            input,
        } => Some((
            (**input).clone(),
            CombinatorJustification::FilterFilterFusion,
        )),
        CombinatorExpr::Filter { pred: outer, input } => match input.as_ref() {
            CombinatorExpr::Filter {
                pred: inner,
                input: base,
            } => Some((
                CombinatorExpr::Filter {
                    pred: StreamPred::And(Box::new(inner.clone()), Box::new(outer.clone())),
                    input: base.clone(),
                },
                CombinatorJustification::FilterFilterFusion,
            )),
            // CF-R3a: Filter(p, Map(f, s)) -> FilterMap(MapThenFilter(f, p), s)
            CombinatorExpr::Map { op, input: base } => Some((
                CombinatorExpr::FilterMap {
                    op: StreamFilterMapOp::MapThenFilter {
                        map: op.clone(),
                        pred: outer.clone(),
                    },
                    input: base.clone(),
                },
                CombinatorJustification::MapFilterToFilterMap,
            )),
            // CF-R3c: Filter(p, FilterMap(fm, s)) -> FilterMap(Chain(fm, p), s)
            CombinatorExpr::FilterMap {
                op: fm,
                input: base,
            } => Some((
                CombinatorExpr::FilterMap {
                    op: StreamFilterMapOp::chain(
                        fm.clone(),
                        StreamFilterMapOp::MapThenFilter {
                            map: StreamElemOp::Identity,
                            pred: outer.clone(),
                        },
                    ),
                    input: base.clone(),
                },
                CombinatorJustification::FilterMapChain,
            )),
            _ => None,
        },
        // CF-R3c: FilterMap(b, FilterMap(a, s)) -> FilterMap(Chain(a, b), s)
        CombinatorExpr::FilterMap { op: outer, input } => match input.as_ref() {
            CombinatorExpr::FilterMap {
                op: inner,
                input: base,
            } => Some((
                CombinatorExpr::FilterMap {
                    op: StreamFilterMapOp::chain(inner.clone(), outer.clone()),
                    input: base.clone(),
                },
                CombinatorJustification::FilterMapChain,
            )),
            _ => None,
        },
        // CF-R4: Take(n, Map(f, s)) -> Map(f, Take(n, s)) and Take(m, Take(n, s)) -> Take(min, s)
        // NOTE: NEVER commutes Take across Filter, FilterMap, or FlatMap!
        CombinatorExpr::Take { count, input } => match input.as_ref() {
            CombinatorExpr::Map { op, input: base } => Some((
                CombinatorExpr::Map {
                    op: op.clone(),
                    input: Box::new(CombinatorExpr::Take {
                        count: *count,
                        input: base.clone(),
                    }),
                },
                CombinatorJustification::TakeMapCommute,
            )),
            CombinatorExpr::Take {
                count: inner_count,
                input: base,
            } => Some((
                CombinatorExpr::Take {
                    count: (*count).min(*inner_count),
                    input: base.clone(),
                },
                CombinatorJustification::TakeTakeMerge,
            )),
            _ => None,
        },
        // CF-R4: Skip(0, s) -> s and Skip(m, Skip(n, s)) -> Skip(m + n, s)
        // NOTE: NEVER commutes Skip across Filter or FilterMap!
        CombinatorExpr::Skip { count: 0, input } => {
            Some(((**input).clone(), CombinatorJustification::SkipSimplify))
        }
        CombinatorExpr::Skip { count, input } => match input.as_ref() {
            CombinatorExpr::Skip {
                count: inner_count,
                input: base,
            } => Some((
                CombinatorExpr::Skip {
                    count: count.saturating_add(*inner_count),
                    input: base.clone(),
                },
                CombinatorJustification::SkipSimplify,
            )),
            _ => None,
        },
        _ => None,
    }
}

fn lower_to_fused_pipeline(expr: &CombinatorExpr) -> Option<FusedPipeline> {
    let (sink, mut cur) = match expr {
        CombinatorExpr::Fold { init, op, input } => (
            FusedSink::Fold {
                init: *init,
                op: *op,
            },
            input.as_ref(),
        ),
        CombinatorExpr::Collect { input } => (FusedSink::Collect, input.as_ref()),
        _ => return None,
    };

    let mut rev_stages = Vec::new();
    loop {
        match cur {
            CombinatorExpr::Source {
                name,
                is_linear_once,
            } => {
                rev_stages.reverse();
                return Some(FusedPipeline {
                    source: name.clone(),
                    is_linear_once: *is_linear_once,
                    stages: rev_stages,
                    sink,
                });
            }
            CombinatorExpr::Map { op, input } => {
                rev_stages.push(FusedStage::Map(op.clone()));
                cur = input.as_ref();
            }
            CombinatorExpr::Filter { pred, input } => {
                rev_stages.push(FusedStage::Filter(pred.clone()));
                cur = input.as_ref();
            }
            CombinatorExpr::FilterMap { op, input } => {
                rev_stages.push(FusedStage::FilterMap(op.clone()));
                cur = input.as_ref();
            }
            CombinatorExpr::Take { count, input } => {
                rev_stages.push(FusedStage::Take(*count));
                cur = input.as_ref();
            }
            CombinatorExpr::Skip { count, input } => {
                rev_stages.push(FusedStage::Skip(*count));
                cur = input.as_ref();
            }
            CombinatorExpr::FlatMap { op, input } => {
                rev_stages.push(FusedStage::FlatMap(op.clone()));
                cur = input.as_ref();
            }
            CombinatorExpr::Zip { .. }
            | CombinatorExpr::Fold { .. }
            | CombinatorExpr::Collect { .. } => return None,
        }
    }
}

fn verify_combinator_equivalence(
    baseline: &CombinatorExpr,
    rewritten: &CombinatorExpr,
    pipeline: Option<&FusedPipeline>,
    samples: usize,
) -> Result<(), String> {
    let sources = baseline.collect_sources();
    for sample_idx in 0..samples {
        let mut env = BTreeMap::new();
        for (src_idx, name) in sources.iter().enumerate() {
            env.insert(
                name.clone(),
                deterministic_stream_sample(sample_idx, src_idx),
            );
        }
        let base = eval_combinator(baseline, &env).map_err(|e| format!("baseline eval: {e}"))?;
        let rw = eval_combinator(rewritten, &env).map_err(|e| format!("rewritten eval: {e}"))?;
        if base != rw {
            return Err(format!(
                "rewrite mismatch on sample {sample_idx}: baseline {base:?} vs rewritten {rw:?}"
            ));
        }
        if let Some(pipe) = pipeline {
            let fused = eval_fused_pipeline(pipe, &env).map_err(|e| format!("fused eval: {e}"))?;
            if base != fused {
                return Err(format!(
                    "fused pipeline mismatch on sample {sample_idx}: baseline {base:?} vs fused {fused:?}"
                ));
            }
        }
    }
    Ok(())
}

fn deterministic_stream_sample(sample_idx: usize, src_idx: usize) -> Vec<i64> {
    match sample_idx {
        0 => Vec::new(),
        1 => vec![0],
        2 => vec![-3, -2, -1, 0, 1, 2, 3, 4],
        3 => vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
        _ => {
            let len = (sample_idx * 3 + src_idx * 2) % 15 + 1;
            (0..len)
                .map(|i| {
                    let v = (i as i64)
                        .wrapping_mul(5)
                        .wrapping_add((sample_idx as i64) * 3)
                        .wrapping_add(src_idx as i64);
                    (v % 13) - 6
                })
                .collect()
        }
    }
}

// ============================================================================
// Lisp-style S-expression Display implementations
// ============================================================================

impl Display for CombinatorPurity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::P0Impure => f.write_str("p0-impure"),
            Self::P4ValuePure => f.write_str("p4-value-pure"),
            Self::P5TotalPure => f.write_str("p5-total-pure"),
        }
    }
}

impl Display for StreamElemOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Identity => f.write_str("id"),
            Self::Add(c) => write!(f, "(add {c})"),
            Self::Sub(c) => write!(f, "(sub {c})"),
            Self::Mul(c) => write!(f, "(mul {c})"),
            Self::Neg => f.write_str("neg"),
            Self::Abs => f.write_str("abs"),
            Self::Clamp { lo, hi } => write!(f, "(clamp {lo} {hi})"),
            Self::Compose(ops) => {
                f.write_str("(compose ")?;
                write_list(f, ops)?;
                f.write_str(")")
            }
            Self::Opaque { name, purity } => write!(f, "(opaque {} {purity})", Quoted(name)),
        }
    }
}

impl Display for StreamPred {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlwaysTrue => f.write_str("true"),
            Self::AlwaysFalse => f.write_str("false"),
            Self::Gt(c) => write!(f, "(gt {c})"),
            Self::Ge(c) => write!(f, "(ge {c})"),
            Self::Lt(c) => write!(f, "(lt {c})"),
            Self::Le(c) => write!(f, "(le {c})"),
            Self::Eq(c) => write!(f, "(eq {c})"),
            Self::Ne(c) => write!(f, "(ne {c})"),
            Self::ModEq { modulus, rem } => write!(f, "(mod-eq {modulus} {rem})"),
            Self::And(a, b) => write!(f, "(and {a} {b})"),
            Self::Not(p) => write!(f, "(not {p})"),
            Self::AfterMap(m, p) => write!(f, "(after-map {m} {p})"),
            Self::Opaque { name, purity } => write!(f, "(opaque {} {purity})", Quoted(name)),
        }
    }
}

impl Display for StreamFilterMapOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MapThenFilter { map, pred } => write!(f, "(map-then-filter {map} {pred})"),
            Self::FilterThenMap { pred, map } => write!(f, "(filter-then-map {pred} {map})"),
            Self::Chain(ops) => {
                f.write_str("(chain ")?;
                write_list(f, ops)?;
                f.write_str(")")
            }
            Self::Opaque { name, purity } => write!(f, "(opaque {} {purity})", Quoted(name)),
        }
    }
}

impl Display for StreamFlatMapOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Repeat(k) => write!(f, "(repeat {k})"),
            Self::PairWithOffset(off) => write!(f, "(pair-with-offset {off})"),
            Self::BoundedRange { max_len } => write!(f, "(bounded-range {max_len})"),
            Self::Opaque { name, purity } => write!(f, "(opaque {} {purity})", Quoted(name)),
        }
    }
}

impl Display for FoldOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sum => f.write_str("sum"),
            Self::Prod => f.write_str("prod"),
            Self::Count => f.write_str("count"),
            Self::Min => f.write_str("min"),
            Self::Max => f.write_str("max"),
            Self::WeightedSum { multiplier } => write!(f, "(weighted-sum {multiplier})"),
        }
    }
}

impl Display for CombinatorExpr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Source {
                name,
                is_linear_once,
            } => write!(f, "(source {} (once {is_linear_once}))", Quoted(name)),
            Self::Map { op, input } => write!(f, "(map {op} {input})"),
            Self::Filter { pred, input } => write!(f, "(filter {pred} {input})"),
            Self::FilterMap { op, input } => write!(f, "(filter-map {op} {input})"),
            Self::Take { count, input } => write!(f, "(take {count} {input})"),
            Self::Skip { count, input } => write!(f, "(skip {count} {input})"),
            Self::Zip { lhs, rhs } => write!(f, "(zip {lhs} {rhs})"),
            Self::FlatMap { op, input } => write!(f, "(flat-map {op} {input})"),
            Self::Fold { init, op, input } => write!(f, "(fold (init {init}) {op} {input})"),
            Self::Collect { input } => write!(f, "(collect {input})"),
        }
    }
}

impl Display for FusedStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Map(op) => write!(f, "(map {op})"),
            Self::Filter(pred) => write!(f, "(filter {pred})"),
            Self::FilterMap(op) => write!(f, "(filter-map {op})"),
            Self::Take(n) => write!(f, "(take {n})"),
            Self::Skip(n) => write!(f, "(skip {n})"),
            Self::FlatMap(op) => write!(f, "(flat-map {op})"),
        }
    }
}

impl Display for FusedSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Collect => f.write_str("(collect)"),
            Self::Fold { init, op } => write!(f, "(fold (init {init}) {op})"),
        }
    }
}

impl Display for FusedPipeline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(fused-pipeline (source {} (once {})) (stages ",
            Quoted(&self.source),
            self.is_linear_once
        )?;
        write_list(f, &self.stages)?;
        write!(f, ") (sink {}))", self.sink)
    }
}

impl Display for CombinatorFusionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingSource { name } => {
                write!(f, "(combinator-error missing-source {})", Quoted(name))
            }
            Self::OpaqueOperator { name } => {
                write!(f, "(combinator-error opaque-operator {})", Quoted(name))
            }
            Self::InvalidNestedTerminal { op } => write!(
                f,
                "(combinator-error invalid-nested-terminal {})",
                Quoted(op)
            ),
            Self::UnsupportedZipInput => f.write_str("(combinator-error unsupported-zip-input)"),
        }
    }
}

impl std::error::Error for CombinatorFusionError {}

impl Display for CombinatorJustification {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MapMapFusion => f.write_str("cf-r1-map-map"),
            Self::FilterFilterFusion => f.write_str("cf-r2-filter-filter"),
            Self::MapFilterToFilterMap => f.write_str("cf-r3-map-filter"),
            Self::FilterMapFusion => f.write_str("cf-r3-filter-map"),
            Self::FilterMapChain => f.write_str("cf-r3-filter-map-chain"),
            Self::TakeMapCommute => f.write_str("cf-r4-take-map"),
            Self::TakeTakeMerge => f.write_str("cf-r4-take-take"),
            Self::SkipSimplify => f.write_str("cf-r4-skip-simplify"),
            Self::SinglePassDeforest => f.write_str("cf-r5-single-pass-deforest"),
        }
    }
}

impl Display for CombinatorFallbackReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BudgetExceeded {
                rewrites_used,
                max_rewrites,
            } => write!(
                f,
                "(budget-exceeded (used {rewrites_used}) (max {max_rewrites}))"
            ),
            Self::ImpureOperator { name } => write!(f, "(impure-operator {})", Quoted(name)),
            Self::OpaqueOperator { name } => write!(f, "(opaque-operator {})", Quoted(name)),
            Self::EquivalenceCheckFailed { detail } => {
                write!(f, "(equivalence-check-failed {})", Quoted(detail))
            }
        }
    }
}

impl Display for CombinatorFusionOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fused {
                rewritten,
                pipeline,
                steps,
                samples_checked,
            } => {
                write!(
                    f,
                    "(combinator-fusion-fused (steps {}) (samples {samples_checked}) {rewritten}",
                    steps.len()
                )?;
                if let Some(p) = pipeline {
                    write!(f, " {p}")?;
                }
                f.write_str(")")
            }
            Self::FallbackBaseline { baseline, reason } => {
                write!(f, "(combinator-fusion-fallback {reason} {baseline})")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_map_filter_filter_and_single_pass_fold_fusion() {
        let expr = CombinatorExpr::linear_source("xs")
            .map(StreamElemOp::Mul(2))
            .map(StreamElemOp::Add(1))
            .filter(StreamPred::Gt(0))
            .filter(StreamPred::ModEq { modulus: 3, rem: 1 })
            .fold(0, FoldOp::Sum);

        match fuse_combinator_expr(&expr, CombinatorBudget::default()) {
            CombinatorFusionOutcome::Fused {
                pipeline, steps, ..
            } => {
                let pipe = pipeline.expect("linear fold should lower to single-pass pipeline");
                // All 4 map/filter stages collapse into a single FilterMap stage!
                assert_eq!(pipe.stages.len(), 1);
                assert!(matches!(pipe.stages[0], FusedStage::FilterMap(_)));
                assert!(
                    steps
                        .iter()
                        .any(|s| s.rule == CombinatorJustification::MapMapFusion)
                );
                assert!(
                    steps
                        .iter()
                        .any(|s| s.rule == CombinatorJustification::MapFilterToFilterMap)
                );
                assert!(
                    steps
                        .iter()
                        .any(|s| s.rule == CombinatorJustification::SinglePassDeforest)
                );
                assert!(pipe.to_string().contains("fused-pipeline"));
            }
            other => panic!("expected Fused, got {other}"),
        }
    }

    #[test]
    fn take_map_commutes_but_take_filter_never_commutes() {
        let take_map = CombinatorExpr::source("xs")
            .map(StreamElemOp::Add(10))
            .take(3)
            .collect();
        match fuse_combinator_expr(&take_map, CombinatorBudget::default()) {
            CombinatorFusionOutcome::Fused {
                steps, pipeline, ..
            } => {
                assert!(
                    steps
                        .iter()
                        .any(|s| s.rule == CombinatorJustification::TakeMapCommute)
                );
                let pipe = pipeline.expect("fused pipeline");
                assert!(matches!(pipe.stages[0], FusedStage::Take(3)));
                assert!(matches!(pipe.stages[1], FusedStage::Map(_)));
            }
            other => panic!("expected Fused, got {other}"),
        }

        // Take(2, Filter(even, [1, 2, 3, 4])) MUST produce [2, 4], NOT [2].
        let take_filter = CombinatorExpr::source("xs")
            .filter(StreamPred::ModEq { modulus: 2, rem: 0 })
            .take(2)
            .collect();
        match fuse_combinator_expr(&take_filter, CombinatorBudget::default()) {
            CombinatorFusionOutcome::Fused { pipeline, .. } => {
                let pipe = pipeline.expect("fused pipeline");
                let mut env = BTreeMap::new();
                env.insert("xs".to_string(), vec![1, 2, 3, 4, 5, 6]);
                let rep = eval_fused_pipeline(&pipe, &env).expect("eval");
                assert_eq!(rep.value, CombinatorValue::Seq(vec![2, 4]));
                // Pulled 4 items (1, 2, 3, 4), dropped 2 (1, 3), emitted 2 (2, 4) -> exact Once balance!
                assert_eq!(rep.pulled_from_source.get("xs"), Some(&4));
                assert_eq!(rep.dropped_count, 2);
                assert_eq!(rep.emitted_count, 2);
            }
            other => panic!("expected Fused, got {other}"),
        }
    }

    #[test]
    fn impure_and_budget_exceeded_fallback_safely() {
        let impure = CombinatorExpr::source("xs")
            .map(StreamElemOp::Opaque {
                name: "log_io".to_string(),
                purity: CombinatorPurity::P0Impure,
            })
            .collect();
        assert!(matches!(
            fuse_combinator_expr(&impure, CombinatorBudget::default()),
            CombinatorFusionOutcome::FallbackBaseline {
                reason: CombinatorFallbackReason::ImpureOperator { .. },
                ..
            }
        ));

        let chain = CombinatorExpr::source("xs")
            .map(StreamElemOp::Add(1))
            .map(StreamElemOp::Mul(2))
            .collect();
        let tiny = CombinatorBudget {
            max_rewrites: 0,
            ..CombinatorBudget::default()
        };
        assert!(matches!(
            fuse_combinator_expr(&chain, tiny),
            CombinatorFusionOutcome::FallbackBaseline {
                reason: CombinatorFallbackReason::BudgetExceeded { .. },
                ..
            }
        ));
    }

    #[test]
    fn issue_0209_mod_eq_min_i64_neg_one_does_not_panic() {
        let p_zero = StreamPred::ModEq {
            modulus: -1,
            rem: 0,
        };
        assert_eq!(p_zero.eval(i64::MIN).expect("no panic"), true);
        assert_eq!(p_zero.eval(7).expect("no panic"), true);

        let p_one = StreamPred::ModEq {
            modulus: -1,
            rem: 1,
        };
        assert_eq!(p_one.eval(i64::MIN).expect("no panic"), false);
    }
}
