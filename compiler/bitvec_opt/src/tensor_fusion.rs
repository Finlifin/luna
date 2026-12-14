//! Static shape-checked `Tensor` algebraic IR, verified fusion rewrites,
//! contraction associativity/tiling cost model, and safe `Unknown` fallback.
//!
//! Strictly implements `docs/program-synthesis/tensor-algebra.md` (`GAP-00-09`,
//! `WL-09-10..12`):
//! - Static shape validation (`TensorShape`: broadcast, transpose, reshape,
//!   reduce, batched matmul, arbitrary-axis contraction).
//! - Verified rewrite rules (`TF-R1..TF-R7`) with explicit [`TensorJustification`]
//!   certificates, purity gating (`P4`/`P5`), and strict IEEE-754 non-associativity
//!   protection.
//! - Bounded differential equivalence verification comparing unfused baseline vs
//!   fused candidate across deterministic inputs, falling back to the legal
//!   unfused baseline on `Unknown` (impure/volatile, opaque op, budget exceeded,
//!   or mismatch).
//! - Deterministic Lisp-style S-expression `Display` on all IR, plans, proofs,
//!   and errors; zero `.unwrap()` panics and zero `std::collections::HashMap`.

use crate::sexpr::{Quoted, write_list};
use std::collections::BTreeMap;
use std::fmt::{self, Display};

/// Static compile-time tensor shape with strictly positive dimensions.
///
/// An empty dimension list `[]` represents a rank-0 scalar tensor (1 element).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TensorShape {
    dims: Vec<usize>,
}

/// Runtime purity upper bound attached to tensor sources and operators.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TensorPurity {
    /// Volatile or side-effectful memory access; fusion is strictly forbidden.
    P0Volatile,
    /// Stable observation; read-only within an unchanged memory region.
    P3Stable,
    /// Value-pure: output depends solely on input values (may not reduce call count).
    P4ValuePure,
    /// Total pure: value-pure, terminating, trap-free (allows broadcast pushdown).
    P5TotalPure,
}

/// Arithmetic model controlling algebraic laws such as contraction associativity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ArithmeticMode {
    /// Exact wrapping/ring `i64` arithmetic: strictly associative and distributive.
    ExactInt,
    /// Strict IEEE-754 `f64` arithmetic: forbids contraction reassociation.
    IeeeFloat,
    /// Explicitly relaxed associative `f64` mode: permits contraction reassociation.
    AssociativeFloat,
}

/// Structured error returned by tensor shape checking, evaluation, or verification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TensorFusionError {
    NonPositiveDimension {
        axis: usize,
    },
    ShapeOverflow,
    ShapeMismatch {
        lhs: TensorShape,
        rhs: TensorShape,
    },
    InvalidBroadcast {
        src: TensorShape,
        target: TensorShape,
    },
    InvalidPermutation {
        rank: usize,
        perm: Vec<usize>,
    },
    ReshapeElementCountMismatch {
        src: TensorShape,
        target: TensorShape,
    },
    InvalidAxis {
        axis: usize,
        rank: usize,
    },
    InvalidRank {
        op: &'static str,
        expected_min: usize,
        found: usize,
    },
    ContractionAxisMismatch {
        lhs_dim: usize,
        rhs_dim: usize,
    },
    MissingSource {
        name: String,
    },
    DataLengthMismatch {
        expected: usize,
        found: usize,
    },
    DataKindMismatch {
        expected: &'static str,
        found: &'static str,
    },
    OpaqueOperator {
        name: String,
    },
}

/// Pure or opaque unary elementwise operator.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum UnaryElemOp {
    Identity,
    Neg,
    Abs,
    AddConst(i64),
    MulConst(i64),
    Square,
    Relu,
    Clamp {
        lo: i64,
        hi: i64,
    },
    /// Left-to-right pipeline: applies `ops[0]`, then `ops[1]`, ..., `ops[n-1]`.
    Compose(Vec<UnaryElemOp>),
    Opaque {
        name: String,
        purity: TensorPurity,
    },
}

/// Pure or opaque binary elementwise operator.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BinaryElemOp {
    Add,
    Sub,
    Mul,
    Max,
    Min,
    Opaque { name: String, purity: TensorPurity },
}

/// Axis reduction operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ReduceOp {
    Sum,
    Prod,
    Max,
    Min,
}

/// Static shape-checked tensor expression node.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TensorExpr {
    pub shape: TensorShape,
    pub op: TensorOp,
}

/// Operations in the static tensor algebra IR.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TensorOp {
    Source {
        name: String,
        purity: TensorPurity,
    },
    Map {
        op: UnaryElemOp,
        input: Box<TensorExpr>,
    },
    ZipMap {
        op: BinaryElemOp,
        lhs: Box<TensorExpr>,
        rhs: Box<TensorExpr>,
    },
    Reduce {
        op: ReduceOp,
        axis: usize,
        input: Box<TensorExpr>,
    },
    FusedMapReduce {
        reduce: ReduceOp,
        axis: usize,
        map: UnaryElemOp,
        input: Box<TensorExpr>,
    },
    Transpose {
        perm: Vec<usize>,
        input: Box<TensorExpr>,
    },
    Broadcast {
        target: TensorShape,
        input: Box<TensorExpr>,
    },
    MatMul {
        lhs: Box<TensorExpr>,
        rhs: Box<TensorExpr>,
    },
    Contract {
        lhs: Box<TensorExpr>,
        axis_lhs: usize,
        rhs: Box<TensorExpr>,
        axis_rhs: usize,
    },
    Reshape {
        target: TensorShape,
        input: Box<TensorExpr>,
    },
}

/// Concrete tensor storage payload used by the reference evaluator and differential verifier.
#[derive(Clone, Debug, PartialEq)]
pub enum TensorData {
    Int(Vec<i64>),
    Float(Vec<f64>),
}

/// Concrete tensor value paired with its static [`TensorShape`].
#[derive(Clone, Debug, PartialEq)]
pub struct TensorValue {
    pub shape: TensorShape,
    pub data: TensorData,
}

/// Cache-aware static tiling plan for a matrix multiplication `M x K @ K x N`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TileConfig {
    pub m: usize,
    pub k: usize,
    pub n: usize,
    pub tile_m: usize,
    pub tile_n: usize,
    pub tile_k: usize,
}

/// Cost estimate for a matrix multiplication chain ordering.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContractionCost {
    pub flops: u128,
    pub intermediate_elems: u128,
}

/// Formal rewrite justification certificate (`TF-R1..TF-R7`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TensorJustification {
    /// `TF-R1`: `Map(g, Map(f, x)) -> Map(g ∘ f, x)`.
    MapMapFusion,
    /// `TF-R2`: `Map(f, Broadcast(x, T)) -> Broadcast(Map(f, x), T)` under P5 purity.
    BroadcastMapPushdown,
    /// `TF-R3a`: `Transpose(p2, Transpose(p1, x)) -> Transpose(p2 ∘ p1, x)`.
    TransposeCompose,
    /// `TF-R3b`: `Transpose(id, x) -> x`.
    TransposeIdentityElim,
    /// `TF-R4`: `Reduce(op, axis, Map(f, x)) -> FusedMapReduce(op, axis, f, x)`.
    MapReduceFusion,
    /// `TF-R5a`: `Broadcast(x, shape(x)) -> x`.
    BroadcastIdentityElim,
    /// `TF-R5b`: `Broadcast(Broadcast(x, S), T) -> Broadcast(x, T)`.
    BroadcastCompose,
    /// `TF-R6a`: `Reshape(s2, Reshape(s1, x)) -> Reshape(s2, x)`.
    ReshapeCompose,
    /// `TF-R6b`: `Reshape(shape(x), x) -> x`.
    ReshapeIdentityElim,
    /// `TF-R7`: Contraction reassociation under associative arithmetic.
    ContractionReassociate {
        old_flops: u128,
        new_flops: u128,
        old_mem: u128,
        new_mem: u128,
    },
}

/// Single recorded rewrite step in a fusion trace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TensorFusionStep {
    pub rule: TensorJustification,
    pub before: String,
    pub after: String,
}

/// Budget bounding tensor fusion rewrites and differential verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TensorFusionBudget {
    pub max_rewrites: usize,
    pub max_verification_samples: usize,
    pub l1_cache_elements: usize,
}

impl Default for TensorFusionBudget {
    fn default() -> Self {
        Self {
            max_rewrites: 256,
            max_verification_samples: 8,
            l1_cache_elements: 4096,
        }
    }
}

/// Explicit reason a candidate fusion returned `Unknown` and preserved baseline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TensorFallbackReason {
    BudgetExceeded {
        rewrites_used: usize,
        max_rewrites: usize,
    },
    ImpureOrVolatile {
        purity: TensorPurity,
    },
    OpaqueOperator {
        name: String,
    },
    EquivalenceCheckFailed {
        detail: String,
    },
}

/// Verification status of a fused tensor plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TensorProofStatus {
    Verified { samples_checked: usize },
    Unknown(TensorFallbackReason),
}

/// Final outcome of [`fuse_tensor_expr`], upholding the safe `Unknown` fallback contract.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TensorFusionOutcome {
    Fused {
        expr: TensorExpr,
        steps: Vec<TensorFusionStep>,
        tiling: Vec<TileConfig>,
        proof: TensorProofStatus,
    },
    FallbackBaseline {
        baseline: TensorExpr,
        reason: TensorFallbackReason,
    },
}

// ============================================================================
// TensorShape implementation
// ============================================================================

impl TensorShape {
    /// Construct a validated static shape where every dimension is strictly positive.
    pub fn new(dims: Vec<usize>) -> Result<Self, TensorFusionError> {
        for (axis, &d) in dims.iter().enumerate() {
            if d == 0 {
                return Err(TensorFusionError::NonPositiveDimension { axis });
            }
        }
        let shape = Self { dims };
        let _ = shape.element_count()?;
        Ok(shape)
    }

    /// Construct a rank-0 scalar shape `[]`.
    pub fn scalar() -> Self {
        Self { dims: Vec::new() }
    }

    /// Return the dimension slice.
    pub fn dims(&self) -> &[usize] {
        &self.dims
    }

    /// Return the rank (number of axes).
    pub fn rank(&self) -> usize {
        self.dims.len()
    }

    /// Checked product of all dimensions (rank-0 scalar has 1 element).
    pub fn element_count(&self) -> Result<usize, TensorFusionError> {
        let mut prod: usize = 1;
        for &d in &self.dims {
            prod = prod
                .checked_mul(d)
                .ok_or(TensorFusionError::ShapeOverflow)?;
        }
        Ok(prod)
    }

    /// Compute row-major strides for every axis.
    pub fn row_major_strides(&self) -> Vec<usize> {
        let rank = self.dims.len();
        let mut strides = vec![1usize; rank];
        let mut acc: usize = 1;
        for i in (0..rank).rev() {
            strides[i] = acc;
            acc = acc.saturating_mul(self.dims[i]);
        }
        strides
    }

    /// Right-aligned broadcast shape of `self` and `other`.
    pub fn broadcast_with(&self, other: &Self) -> Result<Self, TensorFusionError> {
        let la = self.dims.len();
        let lb = other.dims.len();
        let rank = la.max(lb);
        let mut out = vec![1usize; rank];
        for offset in 0..rank {
            let da = if offset < la {
                self.dims[la - 1 - offset]
            } else {
                1
            };
            let db = if offset < lb {
                other.dims[lb - 1 - offset]
            } else {
                1
            };
            if da != db && da != 1 && db != 1 {
                return Err(TensorFusionError::ShapeMismatch {
                    lhs: self.clone(),
                    rhs: other.clone(),
                });
            }
            out[rank - 1 - offset] = da.max(db);
        }
        Self::new(out)
    }

    /// Check whether `self` can broadcast cleanly to `target`.
    pub fn can_broadcast_to(&self, target: &Self) -> bool {
        if self.dims.len() > target.dims.len() {
            return false;
        }
        let pad = target.dims.len() - self.dims.len();
        for (i, &src_d) in self.dims.iter().enumerate() {
            let dst_d = target.dims[pad + i];
            if src_d != dst_d && src_d != 1 {
                return false;
            }
        }
        true
    }

    /// Permute axes according to `perm`, validating that `perm` is a bijection on `0..rank`.
    pub fn transpose(&self, perm: &[usize]) -> Result<Self, TensorFusionError> {
        let rank = self.dims.len();
        if perm.len() != rank {
            return Err(TensorFusionError::InvalidPermutation {
                rank,
                perm: perm.to_vec(),
            });
        }
        let mut seen = vec![false; rank];
        let mut out = Vec::with_capacity(rank);
        for &axis in perm {
            if axis >= rank || seen[axis] {
                return Err(TensorFusionError::InvalidPermutation {
                    rank,
                    perm: perm.to_vec(),
                });
            }
            seen[axis] = true;
            out.push(self.dims[axis]);
        }
        Self::new(out)
    }

    /// Validate reshaping `self` to `target`.
    pub fn reshape_to(&self, target: Self) -> Result<Self, TensorFusionError> {
        let src_count = self.element_count()?;
        let dst_count = target.element_count()?;
        if src_count != dst_count {
            return Err(TensorFusionError::ReshapeElementCountMismatch {
                src: self.clone(),
                target,
            });
        }
        Ok(target)
    }

    /// Output shape after reducing along `axis`.
    pub fn reduce_axis(&self, axis: usize) -> Result<Self, TensorFusionError> {
        let rank = self.dims.len();
        if axis >= rank {
            return Err(TensorFusionError::InvalidAxis { axis, rank });
        }
        let mut out = Vec::with_capacity(rank - 1);
        for (i, &d) in self.dims.iter().enumerate() {
            if i != axis {
                out.push(d);
            }
        }
        Self::new(out)
    }

    /// Output shape of batched matrix multiplication `self @ rhs`.
    pub fn matmul_with(&self, rhs: &Self) -> Result<Self, TensorFusionError> {
        let la = self.dims.len();
        let lb = rhs.dims.len();
        if la < 2 {
            return Err(TensorFusionError::InvalidRank {
                op: "matmul",
                expected_min: 2,
                found: la,
            });
        }
        if lb < 2 {
            return Err(TensorFusionError::InvalidRank {
                op: "matmul",
                expected_min: 2,
                found: lb,
            });
        }
        let m = self.dims[la - 2];
        let k_a = self.dims[la - 1];
        let k_b = rhs.dims[lb - 2];
        let n = rhs.dims[lb - 1];
        if k_a != k_b {
            return Err(TensorFusionError::ContractionAxisMismatch {
                lhs_dim: k_a,
                rhs_dim: k_b,
            });
        }
        let batch_a = Self::new(self.dims[..la - 2].to_vec())?;
        let batch_b = Self::new(rhs.dims[..lb - 2].to_vec())?;
        let mut out = batch_a.broadcast_with(&batch_b)?.dims;
        out.push(m);
        out.push(n);
        Self::new(out)
    }

    /// Output shape of contracting `self` along `axis_lhs` with `rhs` along `axis_rhs`.
    pub fn contract_with(
        &self,
        axis_lhs: usize,
        rhs: &Self,
        axis_rhs: usize,
    ) -> Result<Self, TensorFusionError> {
        if axis_lhs >= self.dims.len() {
            return Err(TensorFusionError::InvalidAxis {
                axis: axis_lhs,
                rank: self.dims.len(),
            });
        }
        if axis_rhs >= rhs.dims.len() {
            return Err(TensorFusionError::InvalidAxis {
                axis: axis_rhs,
                rank: rhs.dims.len(),
            });
        }
        let d_a = self.dims[axis_lhs];
        let d_b = rhs.dims[axis_rhs];
        if d_a != d_b {
            return Err(TensorFusionError::ContractionAxisMismatch {
                lhs_dim: d_a,
                rhs_dim: d_b,
            });
        }
        let mut out = Vec::with_capacity(self.dims.len() + rhs.dims.len() - 2);
        for (i, &d) in self.dims.iter().enumerate() {
            if i != axis_lhs {
                out.push(d);
            }
        }
        for (i, &d) in rhs.dims.iter().enumerate() {
            if i != axis_rhs {
                out.push(d);
            }
        }
        Self::new(out)
    }
}

// ============================================================================
// Operator semantics & composition
// ============================================================================

impl UnaryElemOp {
    /// Purity upper bound of this elementwise operator.
    pub fn purity(&self) -> TensorPurity {
        match self {
            Self::Opaque { purity, .. } => *purity,
            Self::Compose(ops) => ops
                .iter()
                .map(Self::purity)
                .min()
                .unwrap_or(TensorPurity::P5TotalPure),
            Self::Identity
            | Self::Neg
            | Self::Abs
            | Self::AddConst(_)
            | Self::MulConst(_)
            | Self::Square
            | Self::Relu
            | Self::Clamp { .. } => TensorPurity::P5TotalPure,
        }
    }

    /// Return the first opaque operator name, if any.
    pub fn first_opaque(&self) -> Option<&str> {
        match self {
            Self::Opaque { name, .. } => Some(name.as_str()),
            Self::Compose(ops) => ops.iter().find_map(Self::first_opaque),
            _ => None,
        }
    }

    /// Compose `outer(inner(x))` into a canonical flattened pipeline.
    pub fn compose(outer: Self, inner: Self) -> Self {
        let mut stages = Vec::new();
        push_unary_stage(&mut stages, inner);
        push_unary_stage(&mut stages, outer);
        match stages.len() {
            0 => Self::Identity,
            1 => stages.into_iter().next().unwrap_or(Self::Identity),
            _ => Self::Compose(stages),
        }
    }

    /// Evaluate on an `i64` element using exact wrapping arithmetic.
    pub fn eval_i64(&self, x: i64) -> Result<i64, TensorFusionError> {
        match self {
            Self::Identity => Ok(x),
            Self::Neg => Ok(x.wrapping_neg()),
            Self::Abs => Ok(x.wrapping_abs()),
            Self::AddConst(c) => Ok(x.wrapping_add(*c)),
            Self::MulConst(c) => Ok(x.wrapping_mul(*c)),
            Self::Square => Ok(x.wrapping_mul(x)),
            Self::Relu => Ok(if x > 0 { x } else { 0 }),
            Self::Clamp { lo, hi } => Ok(x.max(*lo).min(*hi)),
            Self::Compose(ops) => {
                let mut cur = x;
                for op in ops {
                    cur = op.eval_i64(cur)?;
                }
                Ok(cur)
            }
            Self::Opaque { name, .. } => {
                Err(TensorFusionError::OpaqueOperator { name: name.clone() })
            }
        }
    }

    /// Evaluate on an `f64` element using exact IEEE-754 operations.
    pub fn eval_f64(&self, x: f64) -> Result<f64, TensorFusionError> {
        match self {
            Self::Identity => Ok(x),
            Self::Neg => Ok(-x),
            Self::Abs => Ok(x.abs()),
            Self::AddConst(c) => Ok(x + (*c as f64)),
            Self::MulConst(c) => Ok(x * (*c as f64)),
            Self::Square => Ok(x * x),
            Self::Relu => Ok(if x > 0.0 { x } else { 0.0 }),
            Self::Clamp { lo, hi } => Ok(x.max(*lo as f64).min(*hi as f64)),
            Self::Compose(ops) => {
                let mut cur = x;
                for op in ops {
                    cur = op.eval_f64(cur)?;
                }
                Ok(cur)
            }
            Self::Opaque { name, .. } => {
                Err(TensorFusionError::OpaqueOperator { name: name.clone() })
            }
        }
    }
}

fn push_unary_stage(stages: &mut Vec<UnaryElemOp>, op: UnaryElemOp) {
    match op {
        UnaryElemOp::Identity => {}
        UnaryElemOp::Compose(inner) => {
            for s in inner {
                push_unary_stage(stages, s);
            }
        }
        other => stages.push(other),
    }
}

impl BinaryElemOp {
    /// Purity upper bound of this binary operator.
    pub fn purity(&self) -> TensorPurity {
        match self {
            Self::Opaque { purity, .. } => *purity,
            Self::Add | Self::Sub | Self::Mul | Self::Max | Self::Min => TensorPurity::P5TotalPure,
        }
    }

    /// Evaluate on two `i64` elements.
    pub fn eval_i64(&self, a: i64, b: i64) -> Result<i64, TensorFusionError> {
        match self {
            Self::Add => Ok(a.wrapping_add(b)),
            Self::Sub => Ok(a.wrapping_sub(b)),
            Self::Mul => Ok(a.wrapping_mul(b)),
            Self::Max => Ok(a.max(b)),
            Self::Min => Ok(a.min(b)),
            Self::Opaque { name, .. } => {
                Err(TensorFusionError::OpaqueOperator { name: name.clone() })
            }
        }
    }

    /// Evaluate on two `f64` elements.
    pub fn eval_f64(&self, a: f64, b: f64) -> Result<f64, TensorFusionError> {
        match self {
            Self::Add => Ok(a + b),
            Self::Sub => Ok(a - b),
            Self::Mul => Ok(a * b),
            Self::Max => Ok(a.max(b)),
            Self::Min => Ok(a.min(b)),
            Self::Opaque { name, .. } => {
                Err(TensorFusionError::OpaqueOperator { name: name.clone() })
            }
        }
    }
}

impl ReduceOp {
    fn combine_i64(self, acc: i64, elem: i64) -> i64 {
        match self {
            Self::Sum => acc.wrapping_add(elem),
            Self::Prod => acc.wrapping_mul(elem),
            Self::Max => acc.max(elem),
            Self::Min => acc.min(elem),
        }
    }

    fn combine_f64(self, acc: f64, elem: f64) -> f64 {
        match self {
            Self::Sum => acc + elem,
            Self::Prod => acc * elem,
            Self::Max => acc.max(elem),
            Self::Min => acc.min(elem),
        }
    }
}

// ============================================================================
// TensorExpr validated constructors
// ============================================================================

impl TensorExpr {
    /// Construct a pure source tensor expression.
    pub fn source(name: impl Into<String>, shape: TensorShape) -> Self {
        Self::source_with_purity(name, shape, TensorPurity::P5TotalPure)
    }

    /// Construct a source tensor expression with an explicit purity bound.
    pub fn source_with_purity(
        name: impl Into<String>,
        shape: TensorShape,
        purity: TensorPurity,
    ) -> Self {
        Self {
            shape,
            op: TensorOp::Source {
                name: name.into(),
                purity,
            },
        }
    }

    /// Construct a unary elementwise `Map` expression.
    pub fn map(op: UnaryElemOp, input: Self) -> Self {
        let shape = input.shape.clone();
        Self {
            shape,
            op: TensorOp::Map {
                op,
                input: Box::new(input),
            },
        }
    }

    /// Construct a shape-checked binary elementwise `ZipMap` expression (auto-inserts explicit
    /// `Broadcast` nodes when inputs are broadcast-compatible with differing shapes).
    pub fn zip_map(op: BinaryElemOp, lhs: Self, rhs: Self) -> Result<Self, TensorFusionError> {
        let out_shape = lhs.shape.broadcast_with(&rhs.shape)?;
        let lhs_aligned = if lhs.shape == out_shape {
            lhs
        } else {
            Self::broadcast(lhs, out_shape.clone())?
        };
        let rhs_aligned = if rhs.shape == out_shape {
            rhs
        } else {
            Self::broadcast(rhs, out_shape.clone())?
        };
        Ok(Self {
            shape: out_shape,
            op: TensorOp::ZipMap {
                op,
                lhs: Box::new(lhs_aligned),
                rhs: Box::new(rhs_aligned),
            },
        })
    }

    /// Construct a shape-checked axis `Reduce` expression.
    pub fn reduce(op: ReduceOp, axis: usize, input: Self) -> Result<Self, TensorFusionError> {
        let out_shape = input.shape.reduce_axis(axis)?;
        Ok(Self {
            shape: out_shape,
            op: TensorOp::Reduce {
                op,
                axis,
                input: Box::new(input),
            },
        })
    }

    /// Construct a shape-checked `Transpose` expression.
    pub fn transpose(perm: Vec<usize>, input: Self) -> Result<Self, TensorFusionError> {
        let out_shape = input.shape.transpose(&perm)?;
        Ok(Self {
            shape: out_shape,
            op: TensorOp::Transpose {
                perm,
                input: Box::new(input),
            },
        })
    }

    /// Construct a shape-checked explicit `Broadcast` expression.
    pub fn broadcast(input: Self, target: TensorShape) -> Result<Self, TensorFusionError> {
        if !input.shape.can_broadcast_to(&target) {
            return Err(TensorFusionError::InvalidBroadcast {
                src: input.shape,
                target,
            });
        }
        Ok(Self {
            shape: target.clone(),
            op: TensorOp::Broadcast {
                target,
                input: Box::new(input),
            },
        })
    }

    /// Construct a shape-checked batched `MatMul` expression.
    pub fn matmul(lhs: Self, rhs: Self) -> Result<Self, TensorFusionError> {
        let out_shape = lhs.shape.matmul_with(&rhs.shape)?;
        Ok(Self {
            shape: out_shape,
            op: TensorOp::MatMul {
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            },
        })
    }

    /// Construct a shape-checked arbitrary-axis tensor `Contract` expression.
    pub fn contract(
        lhs: Self,
        axis_lhs: usize,
        rhs: Self,
        axis_rhs: usize,
    ) -> Result<Self, TensorFusionError> {
        let out_shape = lhs.shape.contract_with(axis_lhs, &rhs.shape, axis_rhs)?;
        Ok(Self {
            shape: out_shape,
            op: TensorOp::Contract {
                lhs: Box::new(lhs),
                axis_lhs,
                rhs: Box::new(rhs),
                axis_rhs,
            },
        })
    }

    /// Construct a shape-checked `Reshape` expression.
    pub fn reshape(input: Self, target: TensorShape) -> Result<Self, TensorFusionError> {
        let out_shape = input.shape.reshape_to(target)?;
        Ok(Self {
            shape: out_shape.clone(),
            op: TensorOp::Reshape {
                target: out_shape,
                input: Box::new(input),
            },
        })
    }

    /// Minimum (most restrictive) purity level anywhere inside this expression tree.
    pub fn min_purity(&self) -> TensorPurity {
        match &self.op {
            TensorOp::Source { purity, .. } => *purity,
            TensorOp::Map { op, input } => op.purity().min(input.min_purity()),
            TensorOp::ZipMap { op, lhs, rhs } => {
                op.purity().min(lhs.min_purity()).min(rhs.min_purity())
            }
            TensorOp::Reduce { input, .. }
            | TensorOp::Transpose { input, .. }
            | TensorOp::Broadcast { input, .. }
            | TensorOp::Reshape { input, .. } => input.min_purity(),
            TensorOp::FusedMapReduce { map, input, .. } => map.purity().min(input.min_purity()),
            TensorOp::MatMul { lhs, rhs } | TensorOp::Contract { lhs, rhs, .. } => {
                lhs.min_purity().min(rhs.min_purity())
            }
        }
    }

    /// First opaque operator name anywhere in this expression tree, if any.
    pub fn first_opaque(&self) -> Option<&str> {
        match &self.op {
            TensorOp::Source { .. } => None,
            TensorOp::Map { op, input } => op.first_opaque().or_else(|| input.first_opaque()),
            TensorOp::ZipMap { op, lhs, rhs } => {
                if let BinaryElemOp::Opaque { name, .. } = op {
                    return Some(name.as_str());
                }
                lhs.first_opaque().or_else(|| rhs.first_opaque())
            }
            TensorOp::Reduce { input, .. }
            | TensorOp::Transpose { input, .. }
            | TensorOp::Broadcast { input, .. }
            | TensorOp::Reshape { input, .. } => input.first_opaque(),
            TensorOp::FusedMapReduce { map, input, .. } => {
                map.first_opaque().or_else(|| input.first_opaque())
            }
            TensorOp::MatMul { lhs, rhs } | TensorOp::Contract { lhs, rhs, .. } => {
                lhs.first_opaque().or_else(|| rhs.first_opaque())
            }
        }
    }

    /// Collect all distinct source `(name, shape)` leaves in deterministic order.
    pub fn collect_sources(&self) -> BTreeMap<String, TensorShape> {
        let mut out = BTreeMap::new();
        collect_sources_rec(self, &mut out);
        out
    }
}

fn collect_sources_rec(expr: &TensorExpr, out: &mut BTreeMap<String, TensorShape>) {
    match &expr.op {
        TensorOp::Source { name, .. } => {
            out.entry(name.clone())
                .or_insert_with(|| expr.shape.clone());
        }
        TensorOp::Map { input, .. }
        | TensorOp::Reduce { input, .. }
        | TensorOp::FusedMapReduce { input, .. }
        | TensorOp::Transpose { input, .. }
        | TensorOp::Broadcast { input, .. }
        | TensorOp::Reshape { input, .. } => collect_sources_rec(input, out),
        TensorOp::ZipMap { lhs, rhs, .. }
        | TensorOp::MatMul { lhs, rhs }
        | TensorOp::Contract { lhs, rhs, .. } => {
            collect_sources_rec(lhs, out);
            collect_sources_rec(rhs, out);
        }
    }
}

// ============================================================================
// TensorValue & Exact Reference Evaluator
// ============================================================================

impl TensorValue {
    /// Construct a validated integer tensor value.
    pub fn from_ints(shape: TensorShape, values: Vec<i64>) -> Result<Self, TensorFusionError> {
        let expected = shape.element_count()?;
        if values.len() != expected {
            return Err(TensorFusionError::DataLengthMismatch {
                expected,
                found: values.len(),
            });
        }
        Ok(Self {
            shape,
            data: TensorData::Int(values),
        })
    }

    /// Construct a validated float tensor value.
    pub fn from_floats(shape: TensorShape, values: Vec<f64>) -> Result<Self, TensorFusionError> {
        let expected = shape.element_count()?;
        if values.len() != expected {
            return Err(TensorFusionError::DataLengthMismatch {
                expected,
                found: values.len(),
            });
        }
        Ok(Self {
            shape,
            data: TensorData::Float(values),
        })
    }

    /// Bit-exact equality comparison (comparing `f64::to_bits()` for floats).
    pub fn bit_exact_eq(&self, other: &Self) -> bool {
        if self.shape != other.shape {
            return false;
        }
        match (&self.data, &other.data) {
            (TensorData::Int(a), TensorData::Int(b)) => a == b,
            (TensorData::Float(a), TensorData::Float(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .zip(b.iter())
                        .all(|(x, y)| x.to_bits() == y.to_bits())
            }
            _ => false,
        }
    }
}

fn unravel_index(mut linear: usize, strides: &[usize]) -> Vec<usize> {
    let mut coords = Vec::with_capacity(strides.len());
    for &st in strides {
        if st == 0 {
            coords.push(0);
        } else {
            coords.push(linear / st);
            linear %= st;
        }
    }
    coords
}

fn ravel_index(coords: &[usize], strides: &[usize]) -> usize {
    coords
        .iter()
        .zip(strides.iter())
        .fold(0usize, |acc, (&c, &s)| acc + c * s)
}

/// Evaluate a [`TensorExpr`] under a concrete source environment.
pub fn eval_tensor(
    expr: &TensorExpr,
    env: &BTreeMap<String, TensorValue>,
) -> Result<TensorValue, TensorFusionError> {
    match &expr.op {
        TensorOp::Source { name, .. } => {
            let val = env
                .get(name)
                .ok_or_else(|| TensorFusionError::MissingSource { name: name.clone() })?;
            if val.shape != expr.shape {
                return Err(TensorFusionError::ShapeMismatch {
                    lhs: expr.shape.clone(),
                    rhs: val.shape.clone(),
                });
            }
            Ok(val.clone())
        }
        TensorOp::Map { op, input } => {
            let inp = eval_tensor(input, env)?;
            let data = match inp.data {
                TensorData::Int(vs) => {
                    let mut out = Vec::with_capacity(vs.len());
                    for v in vs {
                        out.push(op.eval_i64(v)?);
                    }
                    TensorData::Int(out)
                }
                TensorData::Float(vs) => {
                    let mut out = Vec::with_capacity(vs.len());
                    for v in vs {
                        out.push(op.eval_f64(v)?);
                    }
                    TensorData::Float(out)
                }
            };
            Ok(TensorValue {
                shape: expr.shape.clone(),
                data,
            })
        }
        TensorOp::ZipMap { op, lhs, rhs } => {
            let lv = eval_tensor(lhs, env)?;
            let rv = eval_tensor(rhs, env)?;
            let data = match (lv.data, rv.data) {
                (TensorData::Int(a), TensorData::Int(b)) => {
                    let mut out = Vec::with_capacity(a.len());
                    for (x, y) in a.into_iter().zip(b) {
                        out.push(op.eval_i64(x, y)?);
                    }
                    TensorData::Int(out)
                }
                (TensorData::Float(a), TensorData::Float(b)) => {
                    let mut out = Vec::with_capacity(a.len());
                    for (x, y) in a.into_iter().zip(b) {
                        out.push(op.eval_f64(x, y)?);
                    }
                    TensorData::Float(out)
                }
                (TensorData::Int(_), TensorData::Float(_)) => {
                    return Err(TensorFusionError::DataKindMismatch {
                        expected: "int",
                        found: "float",
                    });
                }
                (TensorData::Float(_), TensorData::Int(_)) => {
                    return Err(TensorFusionError::DataKindMismatch {
                        expected: "float",
                        found: "int",
                    });
                }
            };
            Ok(TensorValue {
                shape: expr.shape.clone(),
                data,
            })
        }
        TensorOp::Reduce { op, axis, input } => {
            eval_reduce_with_map(*op, *axis, &UnaryElemOp::Identity, input, &expr.shape, env)
        }
        TensorOp::FusedMapReduce {
            reduce,
            axis,
            map,
            input,
        } => eval_reduce_with_map(*reduce, *axis, map, input, &expr.shape, env),
        TensorOp::Transpose { perm, input } => {
            let inp = eval_tensor(input, env)?;
            let in_strides = inp.shape.row_major_strides();
            let out_strides = expr.shape.row_major_strides();
            let total = expr.shape.element_count()?;
            let rank = expr.shape.rank();
            let mut src_coords = vec![0usize; rank];
            let data = match inp.data {
                TensorData::Int(vs) => {
                    let mut out = Vec::with_capacity(total);
                    for lin in 0..total {
                        let out_coords = unravel_index(lin, &out_strides);
                        for (out_axis, &in_axis) in perm.iter().enumerate() {
                            src_coords[in_axis] = out_coords[out_axis];
                        }
                        let src_idx = ravel_index(&src_coords, &in_strides);
                        out.push(vs[src_idx]);
                    }
                    TensorData::Int(out)
                }
                TensorData::Float(vs) => {
                    let mut out = Vec::with_capacity(total);
                    for lin in 0..total {
                        let out_coords = unravel_index(lin, &out_strides);
                        for (out_axis, &in_axis) in perm.iter().enumerate() {
                            src_coords[in_axis] = out_coords[out_axis];
                        }
                        let src_idx = ravel_index(&src_coords, &in_strides);
                        out.push(vs[src_idx]);
                    }
                    TensorData::Float(out)
                }
            };
            Ok(TensorValue {
                shape: expr.shape.clone(),
                data,
            })
        }
        TensorOp::Broadcast { target, input } => {
            let inp = eval_tensor(input, env)?;
            let in_strides = inp.shape.row_major_strides();
            let out_strides = target.row_major_strides();
            let total = target.element_count()?;
            let pad = target.rank().saturating_sub(inp.shape.rank());
            let data = match inp.data {
                TensorData::Int(vs) => {
                    let mut out = Vec::with_capacity(total);
                    for lin in 0..total {
                        let out_coords = unravel_index(lin, &out_strides);
                        let mut src_idx = 0usize;
                        for (i, &in_d) in inp.shape.dims().iter().enumerate() {
                            let c = if in_d == 1 { 0 } else { out_coords[pad + i] };
                            src_idx += c * in_strides[i];
                        }
                        out.push(vs[src_idx]);
                    }
                    TensorData::Int(out)
                }
                TensorData::Float(vs) => {
                    let mut out = Vec::with_capacity(total);
                    for lin in 0..total {
                        let out_coords = unravel_index(lin, &out_strides);
                        let mut src_idx = 0usize;
                        for (i, &in_d) in inp.shape.dims().iter().enumerate() {
                            let c = if in_d == 1 { 0 } else { out_coords[pad + i] };
                            src_idx += c * in_strides[i];
                        }
                        out.push(vs[src_idx]);
                    }
                    TensorData::Float(out)
                }
            };
            Ok(TensorValue {
                shape: target.clone(),
                data,
            })
        }
        TensorOp::Reshape { target, input } => {
            let inp = eval_tensor(input, env)?;
            Ok(TensorValue {
                shape: target.clone(),
                data: inp.data,
            })
        }
        TensorOp::MatMul { lhs, rhs } => {
            let lv = eval_tensor(lhs, env)?;
            let rv = eval_tensor(rhs, env)?;
            eval_matmul(&lv, &rv, &expr.shape)
        }
        TensorOp::Contract {
            lhs,
            axis_lhs,
            rhs,
            axis_rhs,
        } => {
            let lv = eval_tensor(lhs, env)?;
            let rv = eval_tensor(rhs, env)?;
            eval_contract(&lv, *axis_lhs, &rv, *axis_rhs, &expr.shape)
        }
    }
}

fn eval_reduce_with_map(
    reduce: ReduceOp,
    axis: usize,
    map: &UnaryElemOp,
    input: &TensorExpr,
    out_shape: &TensorShape,
    env: &BTreeMap<String, TensorValue>,
) -> Result<TensorValue, TensorFusionError> {
    let inp = eval_tensor(input, env)?;
    let in_strides = inp.shape.row_major_strides();
    let out_strides = out_shape.row_major_strides();
    let total_out = out_shape.element_count()?;
    let axis_len = inp.shape.dims()[axis];
    let in_rank = inp.shape.rank();
    let mut in_coords = vec![0usize; in_rank];
    let data = match inp.data {
        TensorData::Int(vs) => {
            let mut out = Vec::with_capacity(total_out);
            for lin in 0..total_out {
                let out_coords = unravel_index(lin, &out_strides);
                let mut oc = 0usize;
                for (i, slot) in in_coords.iter_mut().enumerate() {
                    if i == axis {
                        *slot = 0;
                    } else {
                        *slot = out_coords[oc];
                        oc += 1;
                    }
                }
                let first_idx = ravel_index(&in_coords, &in_strides);
                let mut acc = map.eval_i64(vs[first_idx])?;
                for k in 1..axis_len {
                    in_coords[axis] = k;
                    let idx = ravel_index(&in_coords, &in_strides);
                    let mapped = map.eval_i64(vs[idx])?;
                    acc = reduce.combine_i64(acc, mapped);
                }
                out.push(acc);
            }
            TensorData::Int(out)
        }
        TensorData::Float(vs) => {
            let mut out = Vec::with_capacity(total_out);
            for lin in 0..total_out {
                let out_coords = unravel_index(lin, &out_strides);
                let mut oc = 0usize;
                for (i, slot) in in_coords.iter_mut().enumerate() {
                    if i == axis {
                        *slot = 0;
                    } else {
                        *slot = out_coords[oc];
                        oc += 1;
                    }
                }
                let first_idx = ravel_index(&in_coords, &in_strides);
                let mut acc = map.eval_f64(vs[first_idx])?;
                for k in 1..axis_len {
                    in_coords[axis] = k;
                    let idx = ravel_index(&in_coords, &in_strides);
                    let mapped = map.eval_f64(vs[idx])?;
                    acc = reduce.combine_f64(acc, mapped);
                }
                out.push(acc);
            }
            TensorData::Float(out)
        }
    };
    Ok(TensorValue {
        shape: out_shape.clone(),
        data,
    })
}

fn eval_matmul(
    lv: &TensorValue,
    rv: &TensorValue,
    out_shape: &TensorShape,
) -> Result<TensorValue, TensorFusionError> {
    let la = lv.shape.rank();
    let lb = rv.shape.rank();
    let lo = out_shape.rank();
    let k_dim = lv.shape.dims()[la - 1];
    let l_strides = lv.shape.row_major_strides();
    let r_strides = rv.shape.row_major_strides();
    let o_strides = out_shape.row_major_strides();
    let batch_rank = lo - 2;
    let pad_a = batch_rank - (la - 2);
    let pad_b = batch_rank - (lb - 2);
    let total = out_shape.element_count()?;

    let data = match (&lv.data, &rv.data) {
        (TensorData::Int(a), TensorData::Int(b)) => {
            let mut out = Vec::with_capacity(total);
            for lin in 0..total {
                let coords = unravel_index(lin, &o_strides);
                let row = coords[lo - 2];
                let col = coords[lo - 1];
                let mut a_base = row * l_strides[la - 2];
                for i in 0..(la - 2) {
                    let c = if lv.shape.dims()[i] == 1 {
                        0
                    } else {
                        coords[pad_a + i]
                    };
                    a_base += c * l_strides[i];
                }
                let mut b_base = col * r_strides[lb - 1];
                for i in 0..(lb - 2) {
                    let c = if rv.shape.dims()[i] == 1 {
                        0
                    } else {
                        coords[pad_b + i]
                    };
                    b_base += c * r_strides[i];
                }
                let mut acc = 0i64;
                for k in 0..k_dim {
                    let av = a[a_base + k * l_strides[la - 1]];
                    let bv = b[b_base + k * r_strides[lb - 2]];
                    acc = acc.wrapping_add(av.wrapping_mul(bv));
                }
                out.push(acc);
            }
            TensorData::Int(out)
        }
        (TensorData::Float(a), TensorData::Float(b)) => {
            let mut out = Vec::with_capacity(total);
            for lin in 0..total {
                let coords = unravel_index(lin, &o_strides);
                let row = coords[lo - 2];
                let col = coords[lo - 1];
                let mut a_base = row * l_strides[la - 2];
                for i in 0..(la - 2) {
                    let c = if lv.shape.dims()[i] == 1 {
                        0
                    } else {
                        coords[pad_a + i]
                    };
                    a_base += c * l_strides[i];
                }
                let mut b_base = col * r_strides[lb - 1];
                for i in 0..(lb - 2) {
                    let c = if rv.shape.dims()[i] == 1 {
                        0
                    } else {
                        coords[pad_b + i]
                    };
                    b_base += c * r_strides[i];
                }
                let mut acc = 0.0f64;
                for k in 0..k_dim {
                    let av = a[a_base + k * l_strides[la - 1]];
                    let bv = b[b_base + k * r_strides[lb - 2]];
                    acc += av * bv;
                }
                out.push(acc);
            }
            TensorData::Float(out)
        }
        (TensorData::Int(_), TensorData::Float(_)) => {
            return Err(TensorFusionError::DataKindMismatch {
                expected: "int",
                found: "float",
            });
        }
        (TensorData::Float(_), TensorData::Int(_)) => {
            return Err(TensorFusionError::DataKindMismatch {
                expected: "float",
                found: "int",
            });
        }
    };
    Ok(TensorValue {
        shape: out_shape.clone(),
        data,
    })
}

fn eval_contract(
    lv: &TensorValue,
    axis_lhs: usize,
    rv: &TensorValue,
    axis_rhs: usize,
    out_shape: &TensorShape,
) -> Result<TensorValue, TensorFusionError> {
    let k_dim = lv.shape.dims()[axis_lhs];
    let l_strides = lv.shape.row_major_strides();
    let r_strides = rv.shape.row_major_strides();
    let o_strides = out_shape.row_major_strides();
    let total = out_shape.element_count()?;
    let l_rank = lv.shape.rank();
    let r_rank = rv.shape.rank();
    let mut l_coords = vec![0usize; l_rank];
    let mut r_coords = vec![0usize; r_rank];

    let data = match (&lv.data, &rv.data) {
        (TensorData::Int(a), TensorData::Int(b)) => {
            let mut out = Vec::with_capacity(total);
            for lin in 0..total {
                let o_coords = unravel_index(lin, &o_strides);
                let mut oc = 0usize;
                for (i, slot) in l_coords.iter_mut().enumerate() {
                    if i == axis_lhs {
                        *slot = 0;
                    } else {
                        *slot = o_coords[oc];
                        oc += 1;
                    }
                }
                for (i, slot) in r_coords.iter_mut().enumerate() {
                    if i == axis_rhs {
                        *slot = 0;
                    } else {
                        *slot = o_coords[oc];
                        oc += 1;
                    }
                }
                let mut acc = 0i64;
                for k in 0..k_dim {
                    l_coords[axis_lhs] = k;
                    r_coords[axis_rhs] = k;
                    let ai = ravel_index(&l_coords, &l_strides);
                    let bi = ravel_index(&r_coords, &r_strides);
                    acc = acc.wrapping_add(a[ai].wrapping_mul(b[bi]));
                }
                out.push(acc);
            }
            TensorData::Int(out)
        }
        (TensorData::Float(a), TensorData::Float(b)) => {
            let mut out = Vec::with_capacity(total);
            for lin in 0..total {
                let o_coords = unravel_index(lin, &o_strides);
                let mut oc = 0usize;
                for (i, slot) in l_coords.iter_mut().enumerate() {
                    if i == axis_lhs {
                        *slot = 0;
                    } else {
                        *slot = o_coords[oc];
                        oc += 1;
                    }
                }
                for (i, slot) in r_coords.iter_mut().enumerate() {
                    if i == axis_rhs {
                        *slot = 0;
                    } else {
                        *slot = o_coords[oc];
                        oc += 1;
                    }
                }
                let mut acc = 0.0f64;
                for k in 0..k_dim {
                    l_coords[axis_lhs] = k;
                    r_coords[axis_rhs] = k;
                    let ai = ravel_index(&l_coords, &l_strides);
                    let bi = ravel_index(&r_coords, &r_strides);
                    acc += a[ai] * b[bi];
                }
                out.push(acc);
            }
            TensorData::Float(out)
        }
        (TensorData::Int(_), TensorData::Float(_)) => {
            return Err(TensorFusionError::DataKindMismatch {
                expected: "int",
                found: "float",
            });
        }
        (TensorData::Float(_), TensorData::Int(_)) => {
            return Err(TensorFusionError::DataKindMismatch {
                expected: "float",
                found: "int",
            });
        }
    };
    Ok(TensorValue {
        shape: out_shape.clone(),
        data,
    })
}

// ============================================================================
// Contraction cost model & tiling planner
// ============================================================================

/// Compute FLOP & intermediate-storage cost for `(A[m,k] @ B[k,n]) @ C[n,p]` (left)
/// vs `A[m,k] @ (B[k,n] @ C[n,p])` (right).
pub fn evaluate_matmul_chain_cost(
    m: usize,
    k: usize,
    n: usize,
    p: usize,
) -> (ContractionCost, ContractionCost) {
    let m128 = m as u128;
    let k128 = k as u128;
    let n128 = n as u128;
    let p128 = p as u128;
    let left = ContractionCost {
        flops: m128 * k128 * n128 + m128 * n128 * p128,
        intermediate_elems: m128 * n128,
    };
    let right = ContractionCost {
        flops: k128 * n128 * p128 + m128 * k128 * p128,
        intermediate_elems: k128 * p128,
    };
    (left, right)
}

/// Choose a deterministic cache-resident tile configuration `(tile_m, tile_n, tile_k)`
/// keeping three working tiles (`tile_m*tile_k + tile_k*tile_n + tile_m*tile_n`) inside
/// `l1_cache_elements`.
pub fn compute_matmul_tiling(m: usize, k: usize, n: usize, l1_cache_elements: usize) -> TileConfig {
    let budget = l1_cache_elements.max(3);
    // Solve 3 * t^2 <= budget => t = floor(sqrt(budget / 3)), clamped to powers of 2 >= 1.
    let per_tile = (budget / 3).max(1);
    let mut base = 1usize;
    while (base * 2).saturating_mul(base * 2) <= per_tile {
        base *= 2;
    }
    let tile_m = m.min(base).max(1);
    let tile_n = n.min(base).max(1);
    let tile_k = k.min(base).max(1);
    TileConfig {
        m,
        k,
        n,
        tile_m,
        tile_n,
        tile_k,
    }
}

// ============================================================================
// Verified Fusion Pass & Equivalence Verifier
// ============================================================================

/// Run verified algebraic tensor fusion under `mode` and `budget`.
///
/// Guarantees:
/// - Impure (`< P4ValuePure`), volatile (`P0Volatile`), or opaque expressions cleanly return
///   [`TensorFusionOutcome::FallbackBaseline`].
/// - IEEE-754 floating-point contractions are NEVER reassociated (`ArithmeticMode::IeeeFloat`).
/// - Every fused plan is verified against the original baseline via differential evaluation;
///   any mismatch or budget exhaustion safely falls back to the legal unfused baseline.
pub fn fuse_tensor_expr(
    baseline: &TensorExpr,
    mode: ArithmeticMode,
    budget: TensorFusionBudget,
) -> TensorFusionOutcome {
    let min_p = baseline.min_purity();
    if min_p < TensorPurity::P4ValuePure {
        return TensorFusionOutcome::FallbackBaseline {
            baseline: baseline.clone(),
            reason: TensorFallbackReason::ImpureOrVolatile { purity: min_p },
        };
    }
    if let Some(name) = baseline.first_opaque() {
        return TensorFusionOutcome::FallbackBaseline {
            baseline: baseline.clone(),
            reason: TensorFallbackReason::OpaqueOperator {
                name: name.to_string(),
            },
        };
    }

    let mut steps = Vec::new();
    let mut rewrites_used = 0usize;
    let fused = match rewrite_expr(
        baseline,
        mode,
        budget.max_rewrites,
        &mut rewrites_used,
        &mut steps,
    ) {
        Ok(e) => e,
        Err(reason) => {
            return TensorFusionOutcome::FallbackBaseline {
                baseline: baseline.clone(),
                reason,
            };
        }
    };

    // Differential equivalence verification between baseline and fused candidate.
    let samples = budget.max_verification_samples.max(1);
    if let Err(detail) = verify_tensor_equivalence(baseline, &fused, mode, samples) {
        return TensorFusionOutcome::FallbackBaseline {
            baseline: baseline.clone(),
            reason: TensorFallbackReason::EquivalenceCheckFailed { detail },
        };
    }

    let mut tiling = Vec::new();
    collect_matmul_tilings(&fused, budget.l1_cache_elements, &mut tiling);

    TensorFusionOutcome::Fused {
        expr: fused,
        steps,
        tiling,
        proof: TensorProofStatus::Verified {
            samples_checked: samples,
        },
    }
}

fn consume_rewrite(
    rewrites_used: &mut usize,
    max_rewrites: usize,
) -> Result<(), TensorFallbackReason> {
    if *rewrites_used >= max_rewrites {
        return Err(TensorFallbackReason::BudgetExceeded {
            rewrites_used: *rewrites_used,
            max_rewrites,
        });
    }
    *rewrites_used += 1;
    Ok(())
}

fn is_identity_perm(perm: &[usize]) -> bool {
    perm.iter().enumerate().all(|(i, &p)| i == p)
}

fn compose_perms(outer: &[usize], inner: &[usize]) -> Vec<usize> {
    outer.iter().map(|&idx| inner[idx]).collect()
}

fn rewrite_expr(
    expr: &TensorExpr,
    mode: ArithmeticMode,
    max_rewrites: usize,
    rewrites_used: &mut usize,
    steps: &mut Vec<TensorFusionStep>,
) -> Result<TensorExpr, TensorFallbackReason> {
    // Bottom-up rewrite children first.
    let rebuilt = match &expr.op {
        TensorOp::Source { .. } => expr.clone(),
        TensorOp::Map { op, input } => {
            let new_in = rewrite_expr(input, mode, max_rewrites, rewrites_used, steps)?;
            TensorExpr {
                shape: expr.shape.clone(),
                op: TensorOp::Map {
                    op: op.clone(),
                    input: Box::new(new_in),
                },
            }
        }
        TensorOp::ZipMap { op, lhs, rhs } => {
            let new_l = rewrite_expr(lhs, mode, max_rewrites, rewrites_used, steps)?;
            let new_r = rewrite_expr(rhs, mode, max_rewrites, rewrites_used, steps)?;
            TensorExpr {
                shape: expr.shape.clone(),
                op: TensorOp::ZipMap {
                    op: op.clone(),
                    lhs: Box::new(new_l),
                    rhs: Box::new(new_r),
                },
            }
        }
        TensorOp::Reduce { op, axis, input } => {
            let new_in = rewrite_expr(input, mode, max_rewrites, rewrites_used, steps)?;
            TensorExpr {
                shape: expr.shape.clone(),
                op: TensorOp::Reduce {
                    op: *op,
                    axis: *axis,
                    input: Box::new(new_in),
                },
            }
        }
        TensorOp::FusedMapReduce {
            reduce,
            axis,
            map,
            input,
        } => {
            let new_in = rewrite_expr(input, mode, max_rewrites, rewrites_used, steps)?;
            TensorExpr {
                shape: expr.shape.clone(),
                op: TensorOp::FusedMapReduce {
                    reduce: *reduce,
                    axis: *axis,
                    map: map.clone(),
                    input: Box::new(new_in),
                },
            }
        }
        TensorOp::Transpose { perm, input } => {
            let new_in = rewrite_expr(input, mode, max_rewrites, rewrites_used, steps)?;
            TensorExpr {
                shape: expr.shape.clone(),
                op: TensorOp::Transpose {
                    perm: perm.clone(),
                    input: Box::new(new_in),
                },
            }
        }
        TensorOp::Broadcast { target, input } => {
            let new_in = rewrite_expr(input, mode, max_rewrites, rewrites_used, steps)?;
            TensorExpr {
                shape: expr.shape.clone(),
                op: TensorOp::Broadcast {
                    target: target.clone(),
                    input: Box::new(new_in),
                },
            }
        }
        TensorOp::MatMul { lhs, rhs } => {
            let new_l = rewrite_expr(lhs, mode, max_rewrites, rewrites_used, steps)?;
            let new_r = rewrite_expr(rhs, mode, max_rewrites, rewrites_used, steps)?;
            TensorExpr {
                shape: expr.shape.clone(),
                op: TensorOp::MatMul {
                    lhs: Box::new(new_l),
                    rhs: Box::new(new_r),
                },
            }
        }
        TensorOp::Contract {
            lhs,
            axis_lhs,
            rhs,
            axis_rhs,
        } => {
            let new_l = rewrite_expr(lhs, mode, max_rewrites, rewrites_used, steps)?;
            let new_r = rewrite_expr(rhs, mode, max_rewrites, rewrites_used, steps)?;
            TensorExpr {
                shape: expr.shape.clone(),
                op: TensorOp::Contract {
                    lhs: Box::new(new_l),
                    axis_lhs: *axis_lhs,
                    rhs: Box::new(new_r),
                    axis_rhs: *axis_rhs,
                },
            }
        }
        TensorOp::Reshape { target, input } => {
            let new_in = rewrite_expr(input, mode, max_rewrites, rewrites_used, steps)?;
            TensorExpr {
                shape: expr.shape.clone(),
                op: TensorOp::Reshape {
                    target: target.clone(),
                    input: Box::new(new_in),
                },
            }
        }
    };

    // Apply local algebraic rewrite rules until fixpoint.
    let mut cur = rebuilt;
    loop {
        if let Some((next, rule)) = try_rewrite_once(&cur, mode) {
            consume_rewrite(rewrites_used, max_rewrites)?;
            steps.push(TensorFusionStep {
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

fn try_rewrite_once(
    expr: &TensorExpr,
    mode: ArithmeticMode,
) -> Option<(TensorExpr, TensorJustification)> {
    match &expr.op {
        // TF-R1: Map(Identity, x) -> x, and Map(g, Map(f, x)) -> Map(g ∘ f, x)
        TensorOp::Map {
            op: UnaryElemOp::Identity,
            input,
        } => Some(((**input).clone(), TensorJustification::MapMapFusion)),
        TensorOp::Map { op: outer, input } => match &input.op {
            TensorOp::Map {
                op: inner,
                input: base,
            } if outer.purity() >= TensorPurity::P4ValuePure
                && inner.purity() >= TensorPurity::P4ValuePure =>
            {
                let composed = UnaryElemOp::compose(outer.clone(), inner.clone());
                let next = TensorExpr {
                    shape: expr.shape.clone(),
                    op: TensorOp::Map {
                        op: composed,
                        input: base.clone(),
                    },
                };
                Some((next, TensorJustification::MapMapFusion))
            }
            // TF-R2: Map(f, Broadcast(x, T)) -> Broadcast(Map(f, x), T) under P5 when |x| < |T|
            TensorOp::Broadcast {
                target,
                input: base,
            } if outer.purity() == TensorPurity::P5TotalPure
                && base.shape.element_count().ok()? < target.element_count().ok()? =>
            {
                let mapped = TensorExpr {
                    shape: base.shape.clone(),
                    op: TensorOp::Map {
                        op: outer.clone(),
                        input: base.clone(),
                    },
                };
                let next = TensorExpr {
                    shape: target.clone(),
                    op: TensorOp::Broadcast {
                        target: target.clone(),
                        input: Box::new(mapped),
                    },
                };
                Some((next, TensorJustification::BroadcastMapPushdown))
            }
            _ => None,
        },
        // TF-R3: Transpose identity elimination & composition
        TensorOp::Transpose { perm, input } => {
            if is_identity_perm(perm) {
                return Some((
                    (**input).clone(),
                    TensorJustification::TransposeIdentityElim,
                ));
            }
            if let TensorOp::Transpose {
                perm: inner_perm,
                input: base,
            } = &input.op
            {
                let composed = compose_perms(perm, inner_perm);
                if is_identity_perm(&composed) {
                    return Some(((**base).clone(), TensorJustification::TransposeIdentityElim));
                }
                let next = TensorExpr {
                    shape: expr.shape.clone(),
                    op: TensorOp::Transpose {
                        perm: composed,
                        input: base.clone(),
                    },
                };
                return Some((next, TensorJustification::TransposeCompose));
            }
            None
        }
        // TF-R4: Reduce(op, axis, Map(f, x)) -> FusedMapReduce(op, axis, f, x)
        TensorOp::Reduce { op, axis, input } => {
            if let TensorOp::Map {
                op: map_op,
                input: base,
            } = &input.op
                && map_op.purity() >= TensorPurity::P4ValuePure
            {
                let next = TensorExpr {
                    shape: expr.shape.clone(),
                    op: TensorOp::FusedMapReduce {
                        reduce: *op,
                        axis: *axis,
                        map: map_op.clone(),
                        input: base.clone(),
                    },
                };
                return Some((next, TensorJustification::MapReduceFusion));
            }
            None
        }
        TensorOp::FusedMapReduce {
            reduce,
            axis,
            map,
            input,
        } => {
            if let TensorOp::Map {
                op: inner_map,
                input: base,
            } = &input.op
                && map.purity() >= TensorPurity::P4ValuePure
                && inner_map.purity() >= TensorPurity::P4ValuePure
            {
                let composed = UnaryElemOp::compose(map.clone(), inner_map.clone());
                let next = TensorExpr {
                    shape: expr.shape.clone(),
                    op: TensorOp::FusedMapReduce {
                        reduce: *reduce,
                        axis: *axis,
                        map: composed,
                        input: base.clone(),
                    },
                };
                return Some((next, TensorJustification::MapReduceFusion));
            }
            None
        }
        // TF-R5: Redundant broadcast elimination & composition
        TensorOp::Broadcast { target, input } => {
            if input.shape == *target {
                return Some((
                    (**input).clone(),
                    TensorJustification::BroadcastIdentityElim,
                ));
            }
            if let TensorOp::Broadcast { input: base, .. } = &input.op {
                let next = TensorExpr {
                    shape: target.clone(),
                    op: TensorOp::Broadcast {
                        target: target.clone(),
                        input: base.clone(),
                    },
                };
                return Some((next, TensorJustification::BroadcastCompose));
            }
            None
        }
        // TF-R6: Reshape identity elimination & composition
        TensorOp::Reshape { target, input } => {
            if input.shape == *target {
                return Some(((**input).clone(), TensorJustification::ReshapeIdentityElim));
            }
            if let TensorOp::Reshape { input: base, .. } = &input.op {
                let next = TensorExpr {
                    shape: target.clone(),
                    op: TensorOp::Reshape {
                        target: target.clone(),
                        input: base.clone(),
                    },
                };
                return Some((next, TensorJustification::ReshapeCompose));
            }
            None
        }
        // TF-R7: Contraction associativity cost model (STRICTLY disabled for IeeeFloat!)
        TensorOp::MatMul { lhs, rhs } if mode != ArithmeticMode::IeeeFloat => {
            // Case 1: (A @ B) @ C -> A @ (B @ C) when 2D and right is strictly cheaper
            if let TensorOp::MatMul { lhs: a, rhs: b } = &lhs.op
                && a.shape.rank() == 2
                && b.shape.rank() == 2
                && rhs.shape.rank() == 2
            {
                let m = a.shape.dims()[0];
                let k = a.shape.dims()[1];
                let n = b.shape.dims()[1];
                let p = rhs.shape.dims()[1];
                let (left_cost, right_cost) = evaluate_matmul_chain_cost(m, k, n, p);
                if (right_cost.flops, right_cost.intermediate_elems)
                    < (left_cost.flops, left_cost.intermediate_elems)
                {
                    let bc = TensorExpr::matmul((**b).clone(), (**rhs).clone()).ok()?;
                    let a_bc = TensorExpr::matmul((**a).clone(), bc).ok()?;
                    return Some((
                        a_bc,
                        TensorJustification::ContractionReassociate {
                            old_flops: left_cost.flops,
                            new_flops: right_cost.flops,
                            old_mem: left_cost.intermediate_elems,
                            new_mem: right_cost.intermediate_elems,
                        },
                    ));
                }
            }
            // Case 2: A @ (B @ C) -> (A @ B) @ C when 2D and left is strictly cheaper
            if let TensorOp::MatMul { lhs: b, rhs: c } = &rhs.op
                && lhs.shape.rank() == 2
                && b.shape.rank() == 2
                && c.shape.rank() == 2
            {
                let m = lhs.shape.dims()[0];
                let k = lhs.shape.dims()[1];
                let n = b.shape.dims()[1];
                let p = c.shape.dims()[1];
                let (left_cost, right_cost) = evaluate_matmul_chain_cost(m, k, n, p);
                if (left_cost.flops, left_cost.intermediate_elems)
                    < (right_cost.flops, right_cost.intermediate_elems)
                {
                    let ab = TensorExpr::matmul((**lhs).clone(), (**b).clone()).ok()?;
                    let ab_c = TensorExpr::matmul(ab, (**c).clone()).ok()?;
                    return Some((
                        ab_c,
                        TensorJustification::ContractionReassociate {
                            old_flops: right_cost.flops,
                            new_flops: left_cost.flops,
                            old_mem: right_cost.intermediate_elems,
                            new_mem: left_cost.intermediate_elems,
                        },
                    ));
                }
            }
            None
        }
        _ => None,
    }
}

fn collect_matmul_tilings(expr: &TensorExpr, l1_elems: usize, out: &mut Vec<TileConfig>) {
    match &expr.op {
        TensorOp::Source { .. } => {}
        TensorOp::Map { input, .. }
        | TensorOp::Reduce { input, .. }
        | TensorOp::FusedMapReduce { input, .. }
        | TensorOp::Transpose { input, .. }
        | TensorOp::Broadcast { input, .. }
        | TensorOp::Reshape { input, .. } => collect_matmul_tilings(input, l1_elems, out),
        TensorOp::ZipMap { lhs, rhs, .. } | TensorOp::Contract { lhs, rhs, .. } => {
            collect_matmul_tilings(lhs, l1_elems, out);
            collect_matmul_tilings(rhs, l1_elems, out);
        }
        TensorOp::MatMul { lhs, rhs } => {
            collect_matmul_tilings(lhs, l1_elems, out);
            collect_matmul_tilings(rhs, l1_elems, out);
            let la = lhs.shape.rank();
            let lb = rhs.shape.rank();
            if la >= 2 && lb >= 2 {
                let m = lhs.shape.dims()[la - 2];
                let k = lhs.shape.dims()[la - 1];
                let n = rhs.shape.dims()[lb - 1];
                out.push(compute_matmul_tiling(m, k, n, l1_elems));
            }
        }
    }
}

fn verify_tensor_equivalence(
    baseline: &TensorExpr,
    candidate: &TensorExpr,
    mode: ArithmeticMode,
    samples: usize,
) -> Result<(), String> {
    if baseline.shape != candidate.shape {
        return Err(format!(
            "output shape mismatch: baseline {} vs candidate {}",
            baseline.shape, candidate.shape
        ));
    }
    let sources = baseline.collect_sources();
    for sample_idx in 0..samples {
        let mut env = BTreeMap::new();
        for (src_idx, (name, shape)) in sources.iter().enumerate() {
            let count = shape
                .element_count()
                .map_err(|e| format!("source shape overflow: {e}"))?;
            // Keep sample verification fast for very large shapes by validating shape/structure
            // and bounding full materialization cleanly.
            if count > 16_384 {
                return Err(format!(
                    "tensor size {count} exceeds bounded verification limit 16384"
                ));
            }
            let val = match mode {
                ArithmeticMode::ExactInt => {
                    let data: Vec<i64> = (0..count)
                        .map(|i| deterministic_int_sample(sample_idx, src_idx, i))
                        .collect();
                    TensorValue::from_ints(shape.clone(), data)
                        .map_err(|e| format!("sample build error: {e}"))?
                }
                ArithmeticMode::IeeeFloat | ArithmeticMode::AssociativeFloat => {
                    let data: Vec<f64> = (0..count)
                        .map(|i| deterministic_float_sample(sample_idx, src_idx, i))
                        .collect();
                    TensorValue::from_floats(shape.clone(), data)
                        .map_err(|e| format!("sample build error: {e}"))?
                }
            };
            env.insert(name.clone(), val);
        }
        let base_val = eval_tensor(baseline, &env).map_err(|e| format!("baseline eval: {e}"))?;
        let cand_val = eval_tensor(candidate, &env).map_err(|e| format!("candidate eval: {e}"))?;
        let eq = match mode {
            ArithmeticMode::ExactInt | ArithmeticMode::IeeeFloat => {
                base_val.bit_exact_eq(&cand_val)
            }
            ArithmeticMode::AssociativeFloat => approx_float_eq(&base_val, &cand_val, 1e-9),
        };
        if !eq {
            return Err(format!(
                "differential mismatch on sample {sample_idx}: baseline {base_val} vs candidate {cand_val}"
            ));
        }
    }
    Ok(())
}

fn deterministic_int_sample(sample_idx: usize, src_idx: usize, elem_idx: usize) -> i64 {
    match sample_idx {
        0 => 0,
        1 => 1,
        2 => -1,
        _ => {
            let seed = (sample_idx as i64)
                .wrapping_mul(17)
                .wrapping_add((src_idx as i64).wrapping_mul(31))
                .wrapping_add(elem_idx as i64);
            (seed % 11) - 5
        }
    }
}

fn deterministic_float_sample(sample_idx: usize, src_idx: usize, elem_idx: usize) -> f64 {
    // Use exact dyadic rationals (multiples of 0.25) so float arithmetic is crisp & deterministic.
    (deterministic_int_sample(sample_idx, src_idx, elem_idx) as f64) * 0.25
}

fn approx_float_eq(a: &TensorValue, b: &TensorValue, tol: f64) -> bool {
    if a.shape != b.shape {
        return false;
    }
    match (&a.data, &b.data) {
        (TensorData::Float(xs), TensorData::Float(ys)) => {
            xs.len() == ys.len()
                && xs.iter().zip(ys.iter()).all(|(&x, &y)| {
                    if x.is_nan() && y.is_nan() {
                        true
                    } else {
                        (x - y).abs() <= tol
                    }
                })
        }
        _ => a.bit_exact_eq(b),
    }
}

// ============================================================================
// Lisp-style S-expression Display implementations
// ============================================================================

impl Display for TensorShape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(shape ")?;
        write_list(f, &self.dims)?;
        f.write_str(")")
    }
}

impl Display for TensorPurity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::P0Volatile => f.write_str("p0-volatile"),
            Self::P3Stable => f.write_str("p3-stable"),
            Self::P4ValuePure => f.write_str("p4-value-pure"),
            Self::P5TotalPure => f.write_str("p5-total-pure"),
        }
    }
}

impl Display for ArithmeticMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ExactInt => f.write_str("exact-int"),
            Self::IeeeFloat => f.write_str("ieee-float"),
            Self::AssociativeFloat => f.write_str("associative-float"),
        }
    }
}

impl Display for TensorFusionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonPositiveDimension { axis } => {
                write!(f, "(tensor-error non-positive-dimension (axis {axis}))")
            }
            Self::ShapeOverflow => f.write_str("(tensor-error shape-overflow)"),
            Self::ShapeMismatch { lhs, rhs } => {
                write!(f, "(tensor-error shape-mismatch {lhs} {rhs})")
            }
            Self::InvalidBroadcast { src, target } => {
                write!(f, "(tensor-error invalid-broadcast {src} {target})")
            }
            Self::InvalidPermutation { rank, perm } => {
                write!(f, "(tensor-error invalid-permutation (rank {rank}) (perm ")?;
                write_list(f, perm)?;
                f.write_str("))")
            }
            Self::ReshapeElementCountMismatch { src, target } => {
                write!(f, "(tensor-error reshape-count-mismatch {src} {target})")
            }
            Self::InvalidAxis { axis, rank } => {
                write!(f, "(tensor-error invalid-axis (axis {axis}) (rank {rank}))")
            }
            Self::InvalidRank {
                op,
                expected_min,
                found,
            } => write!(
                f,
                "(tensor-error invalid-rank (op {}) (min {expected_min}) (found {found}))",
                Quoted(op)
            ),
            Self::ContractionAxisMismatch { lhs_dim, rhs_dim } => write!(
                f,
                "(tensor-error contraction-axis-mismatch (lhs {lhs_dim}) (rhs {rhs_dim}))"
            ),
            Self::MissingSource { name } => {
                write!(f, "(tensor-error missing-source {})", Quoted(name))
            }
            Self::DataLengthMismatch { expected, found } => write!(
                f,
                "(tensor-error data-length-mismatch (expected {expected}) (found {found}))"
            ),
            Self::DataKindMismatch { expected, found } => write!(
                f,
                "(tensor-error data-kind-mismatch (expected {}) (found {}))",
                Quoted(expected),
                Quoted(found)
            ),
            Self::OpaqueOperator { name } => {
                write!(f, "(tensor-error opaque-operator {})", Quoted(name))
            }
        }
    }
}

impl std::error::Error for TensorFusionError {}

impl Display for UnaryElemOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Identity => f.write_str("id"),
            Self::Neg => f.write_str("neg"),
            Self::Abs => f.write_str("abs"),
            Self::AddConst(c) => write!(f, "(add-const {c})"),
            Self::MulConst(c) => write!(f, "(mul-const {c})"),
            Self::Square => f.write_str("square"),
            Self::Relu => f.write_str("relu"),
            Self::Clamp { lo, hi } => write!(f, "(clamp {lo} {hi})"),
            Self::Compose(ops) => {
                f.write_str("(compose ")?;
                write_list(f, ops)?;
                f.write_str(")")
            }
            Self::Opaque { name, purity } => {
                write!(f, "(opaque {} {purity})", Quoted(name))
            }
        }
    }
}

impl Display for BinaryElemOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Add => f.write_str("add"),
            Self::Sub => f.write_str("sub"),
            Self::Mul => f.write_str("mul"),
            Self::Max => f.write_str("max"),
            Self::Min => f.write_str("min"),
            Self::Opaque { name, purity } => write!(f, "(opaque {} {purity})", Quoted(name)),
        }
    }
}

impl Display for ReduceOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sum => f.write_str("sum"),
            Self::Prod => f.write_str("prod"),
            Self::Max => f.write_str("max"),
            Self::Min => f.write_str("min"),
        }
    }
}

impl Display for TensorOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Source { name, purity } => write!(f, "(source {} {purity})", Quoted(name)),
            Self::Map { op, input } => write!(f, "(map {op} {input})"),
            Self::ZipMap { op, lhs, rhs } => write!(f, "(zip-map {op} {lhs} {rhs})"),
            Self::Reduce { op, axis, input } => write!(f, "(reduce {op} (axis {axis}) {input})"),
            Self::FusedMapReduce {
                reduce,
                axis,
                map,
                input,
            } => write!(f, "(fused-map-reduce {reduce} (axis {axis}) {map} {input})"),
            Self::Transpose { perm, input } => {
                f.write_str("(transpose ")?;
                write_list(f, perm)?;
                write!(f, " {input})")
            }
            Self::Broadcast { target, input } => write!(f, "(broadcast {target} {input})"),
            Self::MatMul { lhs, rhs } => write!(f, "(matmul {lhs} {rhs})"),
            Self::Contract {
                lhs,
                axis_lhs,
                rhs,
                axis_rhs,
            } => write!(
                f,
                "(contract (axis-lhs {axis_lhs}) (axis-rhs {axis_rhs}) {lhs} {rhs})"
            ),
            Self::Reshape { target, input } => write!(f, "(reshape {target} {input})"),
        }
    }
}

impl Display for TensorExpr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(tensor {} {})", self.shape, self.op)
    }
}

impl Display for TensorValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(tensor-val {} ", self.shape)?;
        match &self.data {
            TensorData::Int(vs) => write_list(f, vs)?,
            TensorData::Float(vs) => write_list(f, vs)?,
        }
        f.write_str(")")
    }
}

impl Display for TileConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(tile (m {}) (k {}) (n {}) (tm {}) (tn {}) (tk {}))",
            self.m, self.k, self.n, self.tile_m, self.tile_n, self.tile_k
        )
    }
}

impl Display for TensorJustification {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MapMapFusion => f.write_str("tf-r1-map-map"),
            Self::BroadcastMapPushdown => f.write_str("tf-r2-broadcast-map"),
            Self::TransposeCompose => f.write_str("tf-r3-transpose-compose"),
            Self::TransposeIdentityElim => f.write_str("tf-r3-transpose-id"),
            Self::MapReduceFusion => f.write_str("tf-r4-map-reduce"),
            Self::BroadcastIdentityElim => f.write_str("tf-r5-broadcast-id"),
            Self::BroadcastCompose => f.write_str("tf-r5-broadcast-compose"),
            Self::ReshapeCompose => f.write_str("tf-r6-reshape-compose"),
            Self::ReshapeIdentityElim => f.write_str("tf-r6-reshape-id"),
            Self::ContractionReassociate {
                old_flops,
                new_flops,
                old_mem,
                new_mem,
            } => write!(
                f,
                "(tf-r7-contract-reassoc (flops {old_flops} {new_flops}) (mem {old_mem} {new_mem}))"
            ),
        }
    }
}

impl Display for TensorFallbackReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BudgetExceeded {
                rewrites_used,
                max_rewrites,
            } => write!(
                f,
                "(budget-exceeded (used {rewrites_used}) (max {max_rewrites}))"
            ),
            Self::ImpureOrVolatile { purity } => write!(f, "(impure-or-volatile {purity})"),
            Self::OpaqueOperator { name } => write!(f, "(opaque-operator {})", Quoted(name)),
            Self::EquivalenceCheckFailed { detail } => {
                write!(f, "(equivalence-check-failed {})", Quoted(detail))
            }
        }
    }
}

impl Display for TensorProofStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Verified { samples_checked } => {
                write!(f, "(verified (samples {samples_checked}))")
            }
            Self::Unknown(reason) => write!(f, "(unknown {reason})"),
        }
    }
}

impl Display for TensorFusionOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fused {
                expr,
                steps,
                tiling,
                proof,
            } => {
                write!(f, "(tensor-fusion-fused (steps {}) (tiling ", steps.len())?;
                write_list(f, tiling)?;
                write!(f, ") {proof} {expr})")
            }
            Self::FallbackBaseline { baseline, reason } => {
                write!(f, "(tensor-fusion-fallback {reason} {baseline})")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_shape_checks_and_rejections() {
        let a = TensorShape::new(vec![4, 1, 8]).expect("valid shape");
        let b = TensorShape::new(vec![3, 8]).expect("valid shape");
        assert_eq!(
            a.broadcast_with(&b).expect("broadcastable").dims(),
            &[4, 3, 8]
        );

        let bad_b = TensorShape::new(vec![5]).expect("valid shape");
        assert!(matches!(
            a.broadcast_with(&bad_b),
            Err(TensorFusionError::ShapeMismatch { .. })
        ));
        assert!(matches!(
            TensorShape::new(vec![4, 0]),
            Err(TensorFusionError::NonPositiveDimension { axis: 1 })
        ));
        assert!(matches!(
            a.transpose(&[0, 0, 2]),
            Err(TensorFusionError::InvalidPermutation { .. })
        ));
        assert!(matches!(
            a.reshape_to(TensorShape::new(vec![31]).expect("valid")),
            Err(TensorFusionError::ReshapeElementCountMismatch { .. })
        ));
    }

    #[test]
    fn map_map_and_map_reduce_single_pass_fusion() {
        let shape = TensorShape::new(vec![3, 4]).expect("valid");
        let src = TensorExpr::source("x", shape);
        let m1 = TensorExpr::map(UnaryElemOp::MulConst(3), src);
        let m2 = TensorExpr::map(UnaryElemOp::AddConst(2), m1);
        let red = TensorExpr::reduce(ReduceOp::Sum, 1, m2).expect("reduce ok");

        let outcome = fuse_tensor_expr(
            &red,
            ArithmeticMode::ExactInt,
            TensorFusionBudget::default(),
        );
        match outcome {
            TensorFusionOutcome::Fused {
                expr, steps, proof, ..
            } => {
                assert!(matches!(expr.op, TensorOp::FusedMapReduce { .. }));
                assert!(
                    steps
                        .iter()
                        .any(|s| s.rule == TensorJustification::MapMapFusion)
                );
                assert!(
                    steps
                        .iter()
                        .any(|s| s.rule == TensorJustification::MapReduceFusion)
                );
                assert!(matches!(proof, TensorProofStatus::Verified { .. }));
                assert!(expr.to_string().contains("fused-map-reduce"));
            }
            other => panic!("expected Fused, got {other}"),
        }
    }

    #[test]
    fn broadcast_map_pushdown_and_transpose_cancellation() {
        let small = TensorShape::new(vec![4]).expect("valid");
        let big = TensorShape::new(vec![5, 4]).expect("valid");
        let src = TensorExpr::source("v", small);
        let bc = TensorExpr::broadcast(src, big).expect("broadcast ok");
        let mapped = TensorExpr::map(UnaryElemOp::Square, bc);
        let t1 = TensorExpr::transpose(vec![1, 0], mapped).expect("t1 ok");
        let t2 = TensorExpr::transpose(vec![1, 0], t1).expect("t2 ok");

        let outcome = fuse_tensor_expr(
            &t2,
            ArithmeticMode::IeeeFloat,
            TensorFusionBudget::default(),
        );
        match outcome {
            TensorFusionOutcome::Fused { expr, steps, .. } => {
                assert!(matches!(expr.op, TensorOp::Broadcast { .. }));
                assert!(
                    steps
                        .iter()
                        .any(|s| s.rule == TensorJustification::BroadcastMapPushdown)
                );
                assert!(
                    steps
                        .iter()
                        .any(|s| s.rule == TensorJustification::TransposeIdentityElim)
                );
            }
            other => panic!("expected Fused, got {other}"),
        }
    }

    #[test]
    fn contraction_reassociation_respects_arithmetic_mode() {
        // A: 10x2, B: 2x10, C: 10x2
        // Left (A@B)@C: 10*2*10 + 10*10*2 = 400 flops, mem=100
        // Right A@(B@C): 2*10*2 + 10*2*2 = 80 flops, mem=4
        let a = TensorExpr::source("A", TensorShape::new(vec![10, 2]).expect("s"));
        let b = TensorExpr::source("B", TensorShape::new(vec![2, 10]).expect("s"));
        let c = TensorExpr::source("C", TensorShape::new(vec![10, 2]).expect("s"));
        let ab = TensorExpr::matmul(a, b).expect("ab");
        let ab_c = TensorExpr::matmul(ab, c).expect("ab_c");

        // ExactInt reassociates to A @ (B @ C)
        match fuse_tensor_expr(
            &ab_c,
            ArithmeticMode::ExactInt,
            TensorFusionBudget::default(),
        ) {
            TensorFusionOutcome::Fused {
                expr,
                steps,
                tiling,
                ..
            } => {
                assert!(steps.iter().any(|s| matches!(
                    s.rule,
                    TensorJustification::ContractionReassociate {
                        old_flops: 400,
                        new_flops: 80,
                        ..
                    }
                )));
                assert_eq!(tiling.len(), 2);
                assert!(matches!(
                    expr.op,
                    TensorOp::MatMul { ref lhs, ref rhs }
                        if matches!(lhs.op, TensorOp::Source { .. })
                            && matches!(rhs.op, TensorOp::MatMul { .. })
                ));
            }
            other => panic!("expected Fused for ExactInt, got {other}"),
        }

        // Strict IeeeFloat MUST NOT reassociate!
        match fuse_tensor_expr(
            &ab_c,
            ArithmeticMode::IeeeFloat,
            TensorFusionBudget::default(),
        ) {
            TensorFusionOutcome::Fused { expr, steps, .. } => {
                assert!(
                    !steps.iter().any(|s| matches!(
                        s.rule,
                        TensorJustification::ContractionReassociate { .. }
                    ))
                );
                assert_eq!(expr, ab_c);
            }
            other => panic!("expected order-preserving Fused for IeeeFloat, got {other}"),
        }
    }

    #[test]
    fn volatile_opaque_and_budget_exceeded_fallback_safely() {
        let shape = TensorShape::new(vec![2, 2]).expect("s");
        let volatile_src =
            TensorExpr::source_with_purity("mmio", shape.clone(), TensorPurity::P0Volatile);
        let mapped = TensorExpr::map(UnaryElemOp::Neg, volatile_src);
        assert!(matches!(
            fuse_tensor_expr(
                &mapped,
                ArithmeticMode::ExactInt,
                TensorFusionBudget::default()
            ),
            TensorFusionOutcome::FallbackBaseline {
                reason: TensorFallbackReason::ImpureOrVolatile {
                    purity: TensorPurity::P0Volatile
                },
                ..
            }
        ));

        let opaque_expr = TensorExpr::map(
            UnaryElemOp::Opaque {
                name: "ext_kernel".to_string(),
                purity: TensorPurity::P4ValuePure,
            },
            TensorExpr::source("x", shape.clone()),
        );
        assert!(matches!(
            fuse_tensor_expr(
                &opaque_expr,
                ArithmeticMode::ExactInt,
                TensorFusionBudget::default()
            ),
            TensorFusionOutcome::FallbackBaseline {
                reason: TensorFallbackReason::OpaqueOperator { .. },
                ..
            }
        ));

        let chain = TensorExpr::map(
            UnaryElemOp::AddConst(1),
            TensorExpr::map(UnaryElemOp::Neg, TensorExpr::source("x", shape)),
        );
        let tiny_budget = TensorFusionBudget {
            max_rewrites: 0,
            ..TensorFusionBudget::default()
        };
        assert!(matches!(
            fuse_tensor_expr(&chain, ArithmeticMode::ExactInt, tiny_budget),
            TensorFusionOutcome::FallbackBaseline {
                reason: TensorFallbackReason::BudgetExceeded { .. },
                ..
            }
        ));
    }
}
