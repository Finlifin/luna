//! Sound In-Process Linear Arithmetic, Interval + Difference-Bound (DBM) Relational Prover,
//! and Well-Founded Lexicographic Termination Prover (`CMP-05-01`).
//!
//! Design invariants (strict soundness — `AGENTS.md` §1):
//! - Every bound operation uses checked `i128` arithmetic widening to `NegInf`/`PosInf` on
//!   overflow; the prover itself never panics or wraps.
//! - Runtime expressions (`EvalMode::RuntimeChecked`) produce exact linear relations ONLY when
//!   the operation is proven free of machine-integer overflow/underflow within the target type's
//!   `[min, max]` domain. Unproven overflow conservatively widens to the type's full interval.
//! - Ghost ranking functions (`EvalMode::GhostMath`, used strictly for `decreases` measures)
//!   are evaluated in mathematical integers `Z` while runtime state updates remain strictly
//!   overflow-checked, preserving mathematical soundness of well-founded descent on `(N, <)`.
//! - Difference constraints (`u - v <= c`) are capped at `MAX_DBM_VARS` active locals per
//!   environment so verification time stays deterministic and bounded even on large functions.

use std::fmt;

use body_ir::{BodyIrRef, ExprId, ExprView, IntegerOp, LocalIdx, UnaryConvOp};
use fcu::{Fcu, TermId};
use rustc_hash::{FxHashMap, FxHashSet};
use semantic_pool::{Primitive, TermData};

/// Cap on the number of distinct locals tracked in the relational difference-bound graph.
/// Locals beyond this cap still receive full sound interval tracking.
pub const MAX_DBM_VARS: usize = 64;

/// Extended mathematical integer bound (`Z ∪ {-∞, +∞}`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Bound {
    NegInf,
    Finite(i128),
    PosInf,
}

impl Bound {
    #[inline]
    pub const fn is_finite(self) -> bool {
        matches!(self, Self::Finite(_))
    }

    #[inline]
    pub const fn as_finite(self) -> Option<i128> {
        match self {
            Self::Finite(v) => Some(v),
            Self::NegInf | Self::PosInf => None,
        }
    }

    #[inline]
    pub fn neg(self) -> Self {
        match self {
            Self::NegInf => Self::PosInf,
            Self::PosInf => Self::NegInf,
            Self::Finite(v) => v.checked_neg().map_or(Self::PosInf, Self::Finite),
        }
    }

    /// Lower-bound-safe addition: overflows widen to `NegInf` if negative or `PosInf` if positive.
    #[inline]
    pub fn add_lo(self, rhs: Self) -> Self {
        match (self, rhs) {
            (Self::NegInf, _) | (_, Self::NegInf) => Self::NegInf,
            (Self::PosInf, _) | (_, Self::PosInf) => Self::PosInf,
            (Self::Finite(a), Self::Finite(b)) => match a.checked_add(b) {
                Some(s) => Self::Finite(s),
                None => {
                    if a < 0 {
                        Self::NegInf
                    } else {
                        Self::PosInf
                    }
                }
            },
        }
    }

    /// Upper-bound-safe addition.
    #[inline]
    pub fn add_hi(self, rhs: Self) -> Self {
        match (self, rhs) {
            (Self::PosInf, _) | (_, Self::PosInf) => Self::PosInf,
            (Self::NegInf, _) | (_, Self::NegInf) => Self::NegInf,
            (Self::Finite(a), Self::Finite(b)) => match a.checked_add(b) {
                Some(s) => Self::Finite(s),
                None => {
                    if a > 0 {
                        Self::PosInf
                    } else {
                        Self::NegInf
                    }
                }
            },
        }
    }

    /// Multiply a bound by a finite integer constant `k` (`is_upper` decides widening direction on `i128` overflow).
    #[inline]
    pub fn mul_const(self, k: i128, is_upper: bool) -> Self {
        if k == 0 {
            return Self::Finite(0);
        }
        match self {
            Self::NegInf => {
                if k > 0 {
                    Self::NegInf
                } else {
                    Self::PosInf
                }
            }
            Self::PosInf => {
                if k > 0 {
                    Self::PosInf
                } else {
                    Self::NegInf
                }
            }
            Self::Finite(v) => match v.checked_mul(k) {
                Some(p) => Self::Finite(p),
                None => {
                    let prod_positive = (v > 0) == (k > 0);
                    if prod_positive {
                        if is_upper {
                            Self::PosInf
                        } else {
                            Self::Finite(i128::MAX)
                        }
                    } else if is_upper {
                        Self::Finite(i128::MIN)
                    } else {
                        Self::NegInf
                    }
                }
            },
        }
    }
}

impl fmt::Display for Bound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NegInf => f.write_str("-inf"),
            Self::Finite(v) => write!(f, "{v}"),
            Self::PosInf => f.write_str("+inf"),
        }
    }
}

/// Closed mathematical integer interval `[lo, hi]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Interval {
    pub lo: Bound,
    pub hi: Bound,
}

impl Interval {
    pub const TOP: Self = Self {
        lo: Bound::NegInf,
        hi: Bound::PosInf,
    };

    #[inline]
    pub const fn new(lo: Bound, hi: Bound) -> Self {
        Self { lo, hi }
    }

    #[inline]
    pub const fn finite(lo: i128, hi: i128) -> Self {
        Self {
            lo: Bound::Finite(lo),
            hi: Bound::Finite(hi),
        }
    }

    #[inline]
    pub const fn exact(v: i128) -> Self {
        Self {
            lo: Bound::Finite(v),
            hi: Bound::Finite(v),
        }
    }

    #[inline]
    pub fn is_empty(self) -> bool {
        self.lo > self.hi
    }

    #[inline]
    pub fn as_exact(self) -> Option<i128> {
        match (self.lo, self.hi) {
            (Bound::Finite(a), Bound::Finite(b)) if a == b => Some(a),
            _ => None,
        }
    }

    #[inline]
    pub fn is_proven_nonzero(self) -> bool {
        !self.is_empty() && (self.lo > Bound::Finite(0) || self.hi < Bound::Finite(0))
    }

    #[inline]
    pub fn is_proven_not_neg_one(self) -> bool {
        !self.is_empty() && (self.lo > Bound::Finite(-1) || self.hi < Bound::Finite(-1))
    }

    #[inline]
    pub fn is_proven_nonneg(self) -> bool {
        !self.is_empty() && self.lo >= Bound::Finite(0)
    }

    #[inline]
    pub fn is_subset_of(self, other: Self) -> bool {
        self.lo >= other.lo && self.hi <= other.hi
    }

    #[inline]
    pub fn intersect(self, other: Self) -> Self {
        Self {
            lo: self.lo.max(other.lo),
            hi: self.hi.min(other.hi),
        }
    }

    #[inline]
    pub fn hull(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        Self {
            lo: self.lo.min(other.lo),
            hi: self.hi.max(other.hi),
        }
    }

    #[inline]
    pub fn neg(self) -> Self {
        Self {
            lo: self.hi.neg(),
            hi: self.lo.neg(),
        }
    }

    #[inline]
    pub fn add(self, rhs: Self) -> Self {
        Self {
            lo: self.lo.add_lo(rhs.lo),
            hi: self.hi.add_hi(rhs.hi),
        }
    }

    #[inline]
    pub fn sub(self, rhs: Self) -> Self {
        self.add(rhs.neg())
    }

    #[inline]
    pub fn mul_const(self, k: i128) -> Self {
        if k == 0 {
            Self::exact(0)
        } else if k > 0 {
            Self {
                lo: self.lo.mul_const(k, false),
                hi: self.hi.mul_const(k, true),
            }
        } else {
            Self {
                lo: self.hi.mul_const(k, false),
                hi: self.lo.mul_const(k, true),
            }
        }
    }

    pub fn mul(self, rhs: Self) -> Self {
        if let Some(k) = rhs.as_exact() {
            return self.mul_const(k);
        }
        if let Some(k) = self.as_exact() {
            return rhs.mul_const(k);
        }
        match (self.lo, self.hi, rhs.lo, rhs.hi) {
            (Bound::Finite(a0), Bound::Finite(a1), Bound::Finite(b0), Bound::Finite(b1)) => {
                let mut lo = Bound::PosInf;
                let mut hi = Bound::NegInf;
                for &(x, y) in &[(a0, b0), (a0, b1), (a1, b0), (a1, b1)] {
                    match x.checked_mul(y) {
                        Some(p) => {
                            lo = lo.min(Bound::Finite(p));
                            hi = hi.max(Bound::Finite(p));
                        }
                        None => {
                            if (x > 0) == (y > 0) {
                                hi = Bound::PosInf;
                            } else {
                                lo = Bound::NegInf;
                            }
                        }
                    }
                }
                Self { lo, hi }
            }
            _ => {
                if self.is_proven_nonneg() && rhs.is_proven_nonneg() {
                    Self::new(Bound::Finite(0), Bound::PosInf)
                } else {
                    Self::TOP
                }
            }
        }
    }

    /// Sound interval of truncating integer division `self / rhs` when `rhs` does not contain 0.
    pub fn div_trunc(self, rhs: Self) -> Self {
        if rhs.lo >= Bound::Finite(1) {
            // Positive divisor: monotonic in `self`.
            let lo = match (self.lo, rhs.lo, rhs.hi) {
                (Bound::Finite(a), Bound::Finite(d_lo), Bound::Finite(d_hi)) => {
                    let d = if a >= 0 { d_hi } else { d_lo };
                    Bound::Finite(a / d)
                }
                (Bound::Finite(a), _, _) if a >= 0 => Bound::Finite(0),
                _ => Bound::NegInf,
            };
            let hi = match (self.hi, rhs.lo, rhs.hi) {
                (Bound::Finite(b), Bound::Finite(d_lo), Bound::Finite(d_hi)) => {
                    let d = if b >= 0 { d_lo } else { d_hi };
                    Bound::Finite(b / d)
                }
                (Bound::Finite(b), _, _) if b <= 0 => Bound::Finite(0),
                _ => Bound::PosInf,
            };
            Self { lo, hi }
        } else {
            Self::TOP
        }
    }

    /// Sound interval of truncating remainder `self % rhs` when `rhs >= 1`.
    pub fn rem_trunc(self, rhs: Self) -> Self {
        if rhs.lo >= Bound::Finite(1) {
            let max_rem = match rhs.hi {
                Bound::Finite(d) => d.checked_sub(1).map_or(Bound::PosInf, Bound::Finite),
                Bound::PosInf => Bound::PosInf,
                Bound::NegInf => Bound::PosInf,
            };
            if self.lo >= Bound::Finite(0) {
                let hi = self.hi.min(max_rem);
                Self::new(Bound::Finite(0), hi)
            } else {
                let lo = max_rem.neg();
                Self::new(lo, max_rem)
            }
        } else {
            Self::TOP
        }
    }
}

impl fmt::Display for Interval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}, {}]", self.lo, self.hi)
    }
}

/// Exact mathematical integer domain `[min, max]` for a Flurry integer primitive type.
///
/// For `U128`, the upper bound `2^128 - 1` exceeds `i128::MAX` and is soundly over-approximated
/// as `Bound::PosInf` (while preserving exact `lo = 0` non-negativity).
pub fn primitive_int_domain(fcu: &Fcu, ty: TermId) -> Option<Interval> {
    let TermData::Primitive(p) = fcu.pool.view(ty) else {
        return None;
    };
    match p {
        Primitive::I8 => Some(Interval::finite(i8::MIN as i128, i8::MAX as i128)),
        Primitive::I16 => Some(Interval::finite(i16::MIN as i128, i16::MAX as i128)),
        Primitive::I32 => Some(Interval::finite(i32::MIN as i128, i32::MAX as i128)),
        Primitive::I64 => Some(Interval::finite(i64::MIN as i128, i64::MAX as i128)),
        Primitive::Isize => {
            if fcu.target_pointer_bits == 32 {
                Some(Interval::finite(i32::MIN as i128, i32::MAX as i128))
            } else {
                Some(Interval::finite(i64::MIN as i128, i64::MAX as i128))
            }
        }
        Primitive::I128 => Some(Interval::finite(i128::MIN, i128::MAX)),
        Primitive::U8 => Some(Interval::finite(0, u8::MAX as i128)),
        Primitive::U16 => Some(Interval::finite(0, u16::MAX as i128)),
        Primitive::U32 => Some(Interval::finite(0, u32::MAX as i128)),
        Primitive::U64 => Some(Interval::finite(0, u64::MAX as i128)),
        Primitive::Usize => {
            if fcu.target_pointer_bits == 32 {
                Some(Interval::finite(0, u32::MAX as i128))
            } else {
                Some(Interval::finite(0, u64::MAX as i128))
            }
        }
        Primitive::U128 => Some(Interval::new(Bound::Finite(0), Bound::PosInf)),
        Primitive::SizedInt { signed, width } => {
            if width == 0 {
                return Some(Interval::exact(0));
            }
            if signed {
                if width >= 128 {
                    Some(Interval::finite(i128::MIN, i128::MAX))
                } else {
                    let half = 1i128 << (width - 1);
                    Some(Interval::finite(-half, half - 1))
                }
            } else if width >= 127 {
                Some(Interval::new(Bound::Finite(0), Bound::PosInf))
            } else {
                let hi = (1i128 << width) - 1;
                Some(Interval::finite(0, hi))
            }
        }
        Primitive::Integer => Some(Interval::TOP),
        Primitive::Type
        | Primitive::Object
        | Primitive::Bool
        | Primitive::Char
        | Primitive::Str
        | Primitive::Symbol
        | Primitive::Float
        | Primitive::Unit
        | Primitive::Void
        | Primitive::Never
        | Primitive::Continuation
        | Primitive::MemoryView
        | Primitive::MemoryEffect
        | Primitive::F16
        | Primitive::Bf16
        | Primitive::F32
        | Primitive::F64
        | Primitive::BitVec(_) => None,
    }
}

/// Safe overflow-check range for `isize`/`usize`: guarantees non-overflow across 32-bit and
/// 64-bit targets when needed, while matching host 64-bit pointer width for `fcu` target.
pub fn primitive_safe_arith_domain(fcu: &Fcu, ty: TermId) -> Option<Interval> {
    let TermData::Primitive(p) = fcu.pool.view(ty) else {
        return None;
    };
    match p {
        Primitive::Isize => {
            if fcu.target_pointer_bits == 32 {
                Some(Interval::finite(i32::MIN as i128, i32::MAX as i128))
            } else {
                Some(Interval::finite(i64::MIN as i128, i64::MAX as i128))
            }
        }
        Primitive::Usize => {
            if fcu.target_pointer_bits == 32 {
                Some(Interval::finite(0, u32::MAX as i128))
            } else {
                Some(Interval::finite(0, u64::MAX as i128))
            }
        }
        Primitive::U128 => {
            // Conservatively require intermediate `u128` results to stay inside `[0, i128::MAX]`
            // to prove overflow-free in `i128`.
            Some(Interval::finite(0, i128::MAX))
        }
        _ => primitive_int_domain(fcu, ty),
    }
}

/// Canonical linear integer expression `constant + Σ coeff_i * local_i`.
///
/// `terms` is kept sorted by `LocalIdx.0` with strictly non-zero coefficients.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LinExpr {
    pub constant: i128,
    pub terms: Vec<(LocalIdx, i128)>,
}

impl LinExpr {
    #[inline]
    pub const fn constant(c: i128) -> Self {
        Self {
            constant: c,
            terms: Vec::new(),
        }
    }

    #[inline]
    pub fn var(v: LocalIdx) -> Self {
        Self {
            constant: 0,
            terms: vec![(v, 1)],
        }
    }

    #[inline]
    pub fn as_constant(&self) -> Option<i128> {
        if self.terms.is_empty() {
            Some(self.constant)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_var_plus_const(&self) -> Option<(LocalIdx, i128)> {
        if self.terms.len() == 1 && self.terms[0].1 == 1 {
            Some((self.terms[0].0, self.constant))
        } else {
            None
        }
    }

    #[inline]
    pub fn mentions(&self, v: LocalIdx) -> bool {
        self.terms.binary_search_by_key(&v.0, |&(l, _)| l.0).is_ok()
    }

    pub fn used_locals(&self) -> impl Iterator<Item = LocalIdx> + '_ {
        self.terms.iter().map(|&(l, _)| l)
    }

    pub fn add(&self, other: &Self) -> Option<Self> {
        let constant = self.constant.checked_add(other.constant)?;
        let mut terms = Vec::with_capacity(self.terms.len() + other.terms.len());
        let (mut i, mut j) = (0, 0);
        while i < self.terms.len() && j < other.terms.len() {
            let (li, ci) = self.terms[i];
            let (lj, cj) = other.terms[j];
            if li.0 < lj.0 {
                terms.push((li, ci));
                i += 1;
            } else if lj.0 < li.0 {
                terms.push((lj, cj));
                j += 1;
            } else {
                let sum = ci.checked_add(cj)?;
                if sum != 0 {
                    terms.push((li, sum));
                }
                i += 1;
                j += 1;
            }
        }
        terms.extend_from_slice(&self.terms[i..]);
        terms.extend_from_slice(&other.terms[j..]);
        Some(Self { constant, terms })
    }

    pub fn neg(&self) -> Option<Self> {
        let constant = self.constant.checked_neg()?;
        let mut terms = Vec::with_capacity(self.terms.len());
        for &(l, c) in &self.terms {
            terms.push((l, c.checked_neg()?));
        }
        Some(Self { constant, terms })
    }

    pub fn sub(&self, other: &Self) -> Option<Self> {
        let neg = other.neg()?;
        self.add(&neg)
    }

    pub fn scale(&self, k: i128) -> Option<Self> {
        if k == 0 {
            return Some(Self::constant(0));
        }
        let constant = self.constant.checked_mul(k)?;
        let mut terms = Vec::with_capacity(self.terms.len());
        for &(l, c) in &self.terms {
            terms.push((l, c.checked_mul(k)?));
        }
        Some(Self { constant, terms })
    }

    /// Replace every local `v` mapped in `subst` by its replacement `LinExpr`.
    pub fn substitute(&self, subst: &FxHashMap<LocalIdx, LinExpr>) -> Option<Self> {
        let mut acc = Self::constant(self.constant);
        for &(l, c) in &self.terms {
            if let Some(repl) = subst.get(&l) {
                let scaled = repl.scale(c)?;
                acc = acc.add(&scaled)?;
            } else {
                let term = Self {
                    constant: 0,
                    terms: vec![(l, c)],
                };
                acc = acc.add(&term)?;
            }
        }
        Some(acc)
    }

    /// Rename locals according to `rename` (unmapped locals stay unchanged).
    pub fn rename_locals(&self, rename: &FxHashMap<LocalIdx, LocalIdx>) -> Option<Self> {
        let mut acc = Self::constant(self.constant);
        for &(l, c) in &self.terms {
            let target = rename.get(&l).copied().unwrap_or(l);
            let term = Self {
                constant: 0,
                terms: vec![(target, c)],
            };
            acc = acc.add(&term)?;
        }
        Some(acc)
    }
}

impl fmt::Display for LinExpr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.terms.is_empty() {
            return write!(f, "{}", self.constant);
        }
        let mut first = true;
        for &(l, c) in &self.terms {
            if !first {
                if c >= 0 {
                    f.write_str(" + ")?;
                } else {
                    f.write_str(" - ")?;
                }
            } else if c < 0 {
                f.write_str("-")?;
            }
            let mag = c.unsigned_abs();
            if mag == 1 {
                write!(f, "L{}", l.0)?;
            } else {
                write!(f, "{mag}*L{}", l.0)?;
            }
            first = false;
        }
        if self.constant > 0 {
            write!(f, " + {}", self.constant)?;
        } else if self.constant < 0 {
            write!(f, " - {}", self.constant.unsigned_abs())?;
        }
        Ok(())
    }
}

/// Floor division `floor(a / d)` for strictly positive `d > 0`.
#[inline]
fn div_floor_pos(a: i128, d: i128) -> i128 {
    debug_assert!(d > 0);
    a.div_euclid(d)
}

/// Ceiling division `ceil(a / d)` for strictly positive `d > 0`.
#[inline]
fn div_ceil_pos(a: i128, d: i128) -> Option<i128> {
    debug_assert!(d > 0);
    let q = a.div_euclid(d);
    if a.rem_euclid(d) != 0 {
        q.checked_add(1)
    } else {
        Some(q)
    }
}

/// Path-sensitive abstract arithmetic environment combining:
/// 1. Reachability (`unreachable` flag for dead/contradictory paths),
/// 2. Per-local integer intervals seeded from Flurry primitive type domains,
/// 3. Per-local exact booleans and non-zero facts (`x != 0`),
/// 4. Sparse difference-bound constraints `u - v <= c` with incremental closure,
/// 5. Symbolic linear equalities `v == LinExpr` for exact multi-variable cancellation.
#[derive(Clone, Debug, Default)]
pub struct ArithEnv {
    pub unreachable: bool,
    type_domains: FxHashMap<LocalIdx, Interval>,
    intervals: FxHashMap<LocalIdx, Interval>,
    bool_vals: FxHashMap<LocalIdx, bool>,
    non_zero: FxHashSet<LocalIdx>,
    not_neg_one: FxHashSet<LocalIdx>,
    /// Relational upper bounds `(u, v) -> c` representing `u - v <= c`.
    diff_upper: FxHashMap<(LocalIdx, LocalIdx), i128>,
    /// Active locals currently participating in `diff_upper` (capped at `MAX_DBM_VARS`).
    dbm_vars: FxHashSet<LocalIdx>,
    /// Symbolic linear equalities `dst == L` (where `L` does not mention `dst`).
    lin_eqs: FxHashMap<LocalIdx, LinExpr>,
}

impl ArithEnv {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn unreachable_env() -> Self {
        Self {
            unreachable: true,
            ..Self::default()
        }
    }

    #[inline]
    pub fn is_unreachable(&self) -> bool {
        self.unreachable
    }

    #[inline]
    pub fn mark_unreachable(&mut self) {
        self.unreachable = true;
    }

    /// Seed the immutable type domain for `local` (e.g., `u32 -> [0, u32::MAX]`).
    pub fn seed_local_type(&mut self, local: LocalIdx, domain: Interval) {
        self.type_domains.insert(local, domain);
        let cur = self.intervals.get(&local).copied().unwrap_or(Interval::TOP);
        let next = cur.intersect(domain);
        if next.is_empty() {
            self.unreachable = true;
        }
        self.intervals.insert(local, next);
    }

    /// Return the tightest known interval for `local`.
    pub fn interval_of(&self, local: LocalIdx) -> Interval {
        if let Some(&iv) = self.intervals.get(&local) {
            iv
        } else if let Some(&dom) = self.type_domains.get(&local) {
            dom
        } else {
            Interval::TOP
        }
    }

    #[inline]
    pub fn bool_of(&self, local: LocalIdx) -> Option<bool> {
        self.bool_vals.get(&local).copied()
    }

    #[inline]
    pub fn is_local_nonzero(&self, local: LocalIdx) -> bool {
        self.non_zero.contains(&local) || self.interval_of(local).is_proven_nonzero()
    }

    #[inline]
    pub fn is_local_not_neg_one(&self, local: LocalIdx) -> bool {
        self.not_neg_one.contains(&local) || self.interval_of(local).is_proven_not_neg_one()
    }

    #[inline]
    pub fn diff_bound(&self, u: LocalIdx, v: LocalIdx) -> Option<i128> {
        if u == v {
            return Some(0);
        }
        self.diff_upper.get(&(u, v)).copied()
    }

    pub fn set_const_bool(&mut self, local: LocalIdx, val: bool) {
        if self.unreachable {
            return;
        }
        if let Some(&prev) = self.bool_vals.get(&local)
            && prev != val
        {
            self.unreachable = true;
            return;
        }
        self.bool_vals.insert(local, val);
    }

    pub fn set_local_nonzero(&mut self, local: LocalIdx) {
        if self.unreachable {
            return;
        }
        let iv = self.interval_of(local);
        if iv.as_exact() == Some(0) {
            self.unreachable = true;
            return;
        }
        self.non_zero.insert(local);
        if iv.lo == Bound::Finite(0) {
            self.tighten_interval(local, Interval::new(Bound::Finite(1), iv.hi));
        } else if iv.hi == Bound::Finite(0) {
            self.tighten_interval(local, Interval::new(iv.lo, Bound::Finite(-1)));
        }
    }

    pub fn set_local_not_neg_one(&mut self, local: LocalIdx) {
        if self.unreachable {
            return;
        }
        let iv = self.interval_of(local);
        if iv.as_exact() == Some(-1) {
            self.unreachable = true;
            return;
        }
        self.not_neg_one.insert(local);
        if iv.lo == Bound::Finite(-1) {
            self.tighten_interval(local, Interval::new(Bound::Finite(0), iv.hi));
        } else if iv.hi == Bound::Finite(-1) {
            self.tighten_interval(local, Interval::new(iv.lo, Bound::Finite(-2)));
        }
    }

    /// Intersect `local`'s interval with `bound`, propagating to any directly related DBM locals.
    pub fn tighten_interval(&mut self, local: LocalIdx, bound: Interval) {
        if self.unreachable {
            return;
        }
        let prev = self.interval_of(local);
        let next = prev.intersect(bound);
        if next.is_empty() {
            self.unreachable = true;
            return;
        }
        if next == prev && self.intervals.contains_key(&local) {
            return;
        }
        self.intervals.insert(local, next);
        if next.as_exact() == Some(0) && self.non_zero.contains(&local) {
            self.unreachable = true;
            return;
        }
        if next.as_exact() == Some(-1) && self.not_neg_one.contains(&local) {
            self.unreachable = true;
            return;
        }
        if next.is_proven_nonzero() {
            self.non_zero.insert(local);
        }
        if next.is_proven_not_neg_one() {
            self.not_neg_one.insert(local);
        }

        // Propagate new bounds along existing difference constraints involving `local`.
        if self.dbm_vars.contains(&local) {
            let mut updates: Vec<(LocalIdx, Interval)> = Vec::new();
            for (&(u, v), &c) in &self.diff_upper {
                // u - v <= c  =>  u <= hi(v) + c  and  v >= lo(u) - c
                if v == local && next.hi.is_finite() {
                    let u_hi = next.hi.add_hi(Bound::Finite(c));
                    updates.push((u, Interval::new(Bound::NegInf, u_hi)));
                }
                if u == local && next.lo.is_finite() {
                    let v_lo = next.lo.add_lo(Bound::Finite(c).neg());
                    updates.push((v, Interval::new(v_lo, Bound::PosInf)));
                }
            }
            for (other, upd) in updates {
                if self.unreachable {
                    return;
                }
                let prev_o = self.interval_of(other);
                let next_o = prev_o.intersect(upd);
                if next_o.is_empty() {
                    self.unreachable = true;
                    return;
                }
                if next_o != prev_o {
                    self.intervals.insert(other, next_o);
                    if next_o.is_proven_nonzero() {
                        self.non_zero.insert(other);
                    }
                }
            }
        }
    }

    fn can_track_in_dbm(&self, local: LocalIdx) -> bool {
        self.dbm_vars.contains(&local) || self.dbm_vars.len() < MAX_DBM_VARS
    }

    /// Record relational constraint `u - v <= c` with transitive closure and interval tightening.
    pub fn add_diff_upper(&mut self, u: LocalIdx, v: LocalIdx, c: i128) {
        if self.unreachable {
            return;
        }
        if u == v {
            if c < 0 {
                self.unreachable = true;
            }
            return;
        }

        // Always propagate interval tightening even if DBM cap is reached.
        let iv_u = self.interval_of(u);
        let iv_v = self.interval_of(v);
        if iv_v.hi.is_finite() {
            let new_u_hi = iv_v.hi.add_hi(Bound::Finite(c));
            self.tighten_interval(u, Interval::new(Bound::NegInf, new_u_hi));
        }
        if iv_u.lo.is_finite() {
            let new_v_lo = iv_u.lo.add_lo(Bound::Finite(c).neg());
            self.tighten_interval(v, Interval::new(new_v_lo, Bound::PosInf));
        }
        if self.unreachable {
            return;
        }

        if !self.can_track_in_dbm(u) || !self.can_track_in_dbm(v) {
            return;
        }
        if let Some(&prev) = self.diff_upper.get(&(u, v))
            && prev <= c
        {
            return;
        }
        // Check direct 2-cycle contradiction: `u - v <= c` and `v - u <= c2` with `c + c2 < 0`.
        if let Some(&rev) = self.diff_upper.get(&(v, u))
            && let Some(sum) = c.checked_add(rev)
            && sum < 0
        {
            self.unreachable = true;
            return;
        }

        self.dbm_vars.insert(u);
        self.dbm_vars.insert(v);
        self.diff_upper.insert((u, v), c);

        // Incremental shortest-path closure over all existing pairs `(a, u)` and `(v, b)`.
        let mut incoming: Vec<(LocalIdx, i128)> = vec![(u, 0)];
        let mut outgoing: Vec<(LocalIdx, i128)> = vec![(v, 0)];
        for (&(a, b), &w) in &self.diff_upper {
            if b == u && a != u {
                incoming.push((a, w));
            }
            if a == v && b != v {
                outgoing.push((b, w));
            }
        }

        let mut new_edges: Vec<(LocalIdx, LocalIdx, i128)> = Vec::new();
        for &(a, w_au) in &incoming {
            let Some(w_av) = w_au.checked_add(c) else {
                continue;
            };
            for &(b, w_vb) in &outgoing {
                let Some(w_ab) = w_av.checked_add(w_vb) else {
                    continue;
                };
                if a == b {
                    if w_ab < 0 {
                        self.unreachable = true;
                        return;
                    }
                    continue;
                }
                let tighter = self.diff_upper.get(&(a, b)).is_none_or(|&old| w_ab < old);
                if tighter {
                    new_edges.push((a, b, w_ab));
                }
            }
        }
        for (a, b, w) in new_edges {
            if let Some(&old) = self.diff_upper.get(&(a, b))
                && old <= w
            {
                continue;
            }
            self.diff_upper.insert((a, b), w);
            // Tighten endpoint intervals along newly discovered transitive bounds.
            let iv_b = self.interval_of(b);
            if iv_b.hi.is_finite() {
                self.tighten_interval(
                    a,
                    Interval::new(Bound::NegInf, iv_b.hi.add_hi(Bound::Finite(w))),
                );
            }
            let iv_a = self.interval_of(a);
            if iv_a.lo.is_finite() {
                self.tighten_interval(
                    b,
                    Interval::new(iv_a.lo.add_lo(Bound::Finite(w).neg()), Bound::PosInf),
                );
            }
            if self.unreachable {
                return;
            }
        }
    }

    /// Bind an immutable ghost snapshot local `snap` equal to `orig`'s current value.
    pub fn bind_snapshot(&mut self, snap: LocalIdx, orig: LocalIdx) {
        if self.unreachable {
            return;
        }
        if let Some(&b) = self.bool_vals.get(&orig) {
            self.bool_vals.insert(snap, b);
        }
        let orig_iv = self.interval_of(orig);
        if let Some(&dom) = self.type_domains.get(&orig) {
            self.type_domains.insert(snap, dom);
        }
        self.intervals.insert(snap, orig_iv);
        if self.is_local_nonzero(orig) {
            self.non_zero.insert(snap);
        }
        if self.is_local_not_neg_one(orig) {
            self.not_neg_one.insert(snap);
        }
        self.add_diff_upper(snap, orig, 0);
        self.add_diff_upper(orig, snap, 0);
    }

    /// Build an `ArithVal` referencing an existing frozen snapshot local `snap`.
    pub fn snapshot_val(&self, snap: LocalIdx) -> ArithVal {
        ArithVal {
            interval: self.interval_of(snap),
            lin: Some(LinExpr::var(snap)),
            bool_val: self.bool_of(snap),
            is_nonzero: self.is_local_nonzero(snap),
            is_not_neg_one: self.is_local_not_neg_one(snap),
            strict_less_than: None,
        }
    }

    /// Completely remove a temporary snapshot local from the environment after use.
    pub fn forget_snapshot(&mut self, snap: LocalIdx) {
        self.intervals.remove(&snap);
        self.type_domains.remove(&snap);
        self.bool_vals.remove(&snap);
        self.non_zero.remove(&snap);
        self.not_neg_one.remove(&snap);
        self.diff_upper.retain(|&(u, v), _| u != snap && v != snap);
        self.dbm_vars.remove(&snap);
        self.lin_eqs.remove(&snap);
        self.lin_eqs.retain(|_, expr| !expr.mentions(snap));
    }

    /// Reset all mutable facts about `local` back to its type domain (sound havoc).
    pub fn havoc_local(&mut self, local: LocalIdx) {
        let dom = self
            .type_domains
            .get(&local)
            .copied()
            .unwrap_or(Interval::TOP);
        self.intervals.insert(local, dom);
        self.bool_vals.remove(&local);
        self.non_zero.remove(&local);
        self.not_neg_one.remove(&local);
        if dom.is_proven_nonzero() {
            self.non_zero.insert(local);
        }
        if dom.is_proven_not_neg_one() {
            self.not_neg_one.insert(local);
        }
        self.diff_upper
            .retain(|&(u, v), _| u != local && v != local);
        self.dbm_vars.remove(&local);
        self.lin_eqs.remove(&local);
        self.lin_eqs.retain(|_, expr| !expr.mentions(local));
    }

    /// Soundly update `dst` when assigning an expression with value `val`.
    pub fn assign_val(&mut self, dst: LocalIdx, val: &ArithVal) {
        if self.unreachable {
            return;
        }
        let dom = self
            .type_domains
            .get(&dst)
            .copied()
            .unwrap_or(Interval::TOP);
        let new_iv = val.interval.intersect(dom);

        // Case 1: In-place linear shift `dst = dst + k` (exact, overflow-free)!
        if let Some(ref lin) = val.lin
            && let Some((v, k)) = lin.as_var_plus_const()
            && v == dst
        {
            if k != 0 {
                // Shift every difference constraint touching `dst`:
                //   (dst - z <= c)  =>  (dst' - z <= c + k)
                //   (z - dst <= c)  =>  (z - dst' <= c - k)
                let old_edges: Vec<((LocalIdx, LocalIdx), i128)> = self
                    .diff_upper
                    .iter()
                    .filter(|&(&(u, w), _)| u == dst || w == dst)
                    .map(|(&k_pair, &c)| (k_pair, c))
                    .collect();
                for ((u, w), _) in &old_edges {
                    self.diff_upper.remove(&(*u, *w));
                }
                for ((u, w), c) in old_edges {
                    let shifted = if u == dst {
                        c.checked_add(k)
                    } else {
                        c.checked_sub(k)
                    };
                    if let Some(sc) = shifted {
                        self.diff_upper.insert((u, w), sc);
                    }
                }
                // Update any `lin_eqs` mentioning `dst` by substituting `dst -> dst - k` (or drop).
                self.lin_eqs.remove(&dst);
                self.lin_eqs.retain(|_, expr| !expr.mentions(dst));
            }
            self.intervals.insert(dst, new_iv);
            self.bool_vals.remove(&dst);
            self.non_zero.remove(&dst);
            self.not_neg_one.remove(&dst);
            if val.is_nonzero || new_iv.is_proven_nonzero() {
                self.non_zero.insert(dst);
            }
            if val.is_not_neg_one || new_iv.is_proven_not_neg_one() {
                self.not_neg_one.insert(dst);
            }
            return;
        }

        // Case 2: Monotonic strict shrink `dst = f(dst)` (e.g. `n = n / 2` with `n >= 1`,
        // where `strict_less_than == Some(dst)` means `dst' <= dst - 1`).
        if val.strict_less_than == Some(dst) {
            // Every upper bound `dst - z <= c` becomes `dst' - z <= c - 1`!
            // Lower bounds `z - dst <= c` are dropped because `dst` decreased by an unknown amount.
            let old_upper: Vec<(LocalIdx, i128)> = self
                .diff_upper
                .iter()
                .filter_map(|(&(u, w), &c)| (u == dst && w != dst).then_some((w, c)))
                .collect();
            self.diff_upper.retain(|&(u, w), _| u != dst && w != dst);
            self.lin_eqs.remove(&dst);
            self.lin_eqs.retain(|_, expr| !expr.mentions(dst));
            self.intervals.insert(dst, new_iv);
            self.bool_vals.remove(&dst);
            self.non_zero.remove(&dst);
            self.not_neg_one.remove(&dst);
            if val.is_nonzero || new_iv.is_proven_nonzero() {
                self.non_zero.insert(dst);
            }
            if val.is_not_neg_one || new_iv.is_proven_not_neg_one() {
                self.not_neg_one.insert(dst);
            }
            for (z, c) in old_upper {
                if let Some(dec_c) = c.checked_sub(1) {
                    self.add_diff_upper(dst, z, dec_c);
                }
            }
            return;
        }

        // Case 3: General assignment (`dst = expr`).
        // If `expr` mentions `dst` in a non-shift way (e.g. `dst = dst * 2`), capture interval &
        // drop stale relations on `dst`; otherwise bind exact new relations after havocing `dst`.
        let mentions_dst = val.lin.as_ref().is_some_and(|l| l.mentions(dst));
        self.havoc_local(dst);
        self.intervals.insert(dst, new_iv);
        if let Some(b) = val.bool_val {
            self.bool_vals.insert(dst, b);
        }
        if val.is_nonzero || new_iv.is_proven_nonzero() {
            self.non_zero.insert(dst);
        }
        if val.is_not_neg_one || new_iv.is_proven_not_neg_one() {
            self.not_neg_one.insert(dst);
        }
        if !mentions_dst {
            if let Some(ref lin) = val.lin {
                if let Some(c) = lin.as_constant() {
                    self.tighten_interval(dst, Interval::exact(c));
                } else if let Some((v, k)) = lin.as_var_plus_const() {
                    self.add_diff_upper(dst, v, k);
                    if let Some(nk) = k.checked_neg() {
                        self.add_diff_upper(v, dst, nk);
                    }
                }
                if !lin.terms.is_empty() && lin.terms.len() <= 8 {
                    self.lin_eqs.insert(dst, lin.clone());
                }
            } else if let Some(src) = val.strict_less_than
                && src != dst
            {
                self.add_diff_upper(dst, src, -1);
            }
        }
    }

    /// Expand `lin_eqs` into `expr` (bounded depth 4) for multi-variable cancellation.
    fn expand_lin_eqs(&self, expr: &LinExpr) -> LinExpr {
        let mut cur = expr.clone();
        for _ in 0..4 {
            let mut changed = false;
            let mut next = LinExpr::constant(cur.constant);
            for &(l, c) in &cur.terms {
                if let Some(eq) = self.lin_eqs.get(&l)
                    && let Some(scaled) = eq.scale(c)
                    && let Some(added) = next.add(&scaled)
                {
                    next = added;
                    changed = true;
                    continue;
                }
                let term = LinExpr {
                    constant: 0,
                    terms: vec![(l, c)],
                };
                if let Some(added) = next.add(&term) {
                    next = added;
                } else {
                    return cur;
                }
            }
            cur = next;
            if !changed || cur.terms.len() > 16 {
                break;
            }
        }
        cur
    }

    /// Compute the sound interval of a single `LinExpr` using difference-bound pairing + intervals.
    ///
    /// Computes the tightest upper bound and tightest lower bound independently:
    /// - For the upper bound (`hi`), pairs `+a*x` with `-a*y` minimizing finite `diff_bound(x, y)`
    ///   (so e.g. `n - i - snap_n + snap_i` pairs `(n - snap_n) <= 0` and `(snap_i - i) <= -1`
    ///   instead of picking an uninformative `(n - i)` pair).
    /// - For the lower bound (`lo`), pairs `+a*x` with `-a*y` maximizing finite `-diff_bound(y, x)`.
    fn eval_lin_raw(&self, expr: &LinExpr) -> Interval {
        let terms = &expr.terms;
        let n = terms.len();

        // 1. Upper-bound pass: pair opposite-sign terms with finite `diff_bound(pos, neg)`.
        let mut hi = Bound::Finite(expr.constant);
        let mut used_hi = vec![false; n];
        for i in 0..n {
            if used_hi[i] {
                continue;
            }
            let (li, ci) = terms[i];
            let mut best: Option<(usize, i128, i128, LocalIdx, LocalIdx)> = None;
            for j in (i + 1)..n {
                if used_hi[j] {
                    continue;
                }
                let (lj, cj) = terms[j];
                if ci.checked_neg() != Some(cj) {
                    continue;
                }
                let (pos_v, neg_v, scale) = if ci > 0 { (li, lj, ci) } else { (lj, li, cj) };
                if let Some(up) = self.diff_bound(pos_v, neg_v) {
                    let is_better = best.is_none_or(|(_, best_up, _, _, _)| up < best_up);
                    if is_better {
                        best = Some((j, up, scale, pos_v, neg_v));
                    }
                }
            }
            if let Some((j, up, scale, pos_v, neg_v)) = best {
                let raw_hi = self.interval_of(pos_v).sub(self.interval_of(neg_v)).hi;
                let pair_hi = Bound::Finite(up).min(raw_hi).mul_const(scale, true);
                hi = hi.add_hi(pair_hi);
                used_hi[i] = true;
                used_hi[j] = true;
            }
        }
        for (idx, &(l, c)) in terms.iter().enumerate() {
            if !used_hi[idx] {
                hi = hi.add_hi(self.interval_of(l).mul_const(c).hi);
            }
        }

        // 2. Lower-bound pass: pair opposite-sign terms with finite `diff_bound(neg, pos)`.
        let mut lo = Bound::Finite(expr.constant);
        let mut used_lo = vec![false; n];
        for i in 0..n {
            if used_lo[i] {
                continue;
            }
            let (li, ci) = terms[i];
            let mut best: Option<(usize, i128, i128, LocalIdx, LocalIdx)> = None;
            for j in (i + 1)..n {
                if used_lo[j] {
                    continue;
                }
                let (lj, cj) = terms[j];
                if ci.checked_neg() != Some(cj) {
                    continue;
                }
                let (pos_v, neg_v, scale) = if ci > 0 { (li, lj, ci) } else { (lj, li, cj) };
                if let Some(rev) = self.diff_bound(neg_v, pos_v)
                    && let Some(dn) = rev.checked_neg()
                {
                    let is_better = best.is_none_or(|(_, best_dn, _, _, _)| dn > best_dn);
                    if is_better {
                        best = Some((j, dn, scale, pos_v, neg_v));
                    }
                }
            }
            if let Some((j, dn, scale, pos_v, neg_v)) = best {
                let raw_lo = self.interval_of(pos_v).sub(self.interval_of(neg_v)).lo;
                let pair_lo = Bound::Finite(dn).max(raw_lo).mul_const(scale, false);
                lo = lo.add_lo(pair_lo);
                used_lo[i] = true;
                used_lo[j] = true;
            }
        }
        for (idx, &(l, c)) in terms.iter().enumerate() {
            if !used_lo[idx] {
                lo = lo.add_lo(self.interval_of(l).mul_const(c).lo);
            }
        }

        Interval::new(lo, hi)
    }

    /// Compute the tightest sound interval for `expr`, intersecting direct and `lin_eqs`-expanded forms.
    pub fn eval_lin_interval(&self, expr: &LinExpr) -> Interval {
        if self.unreachable {
            return Interval::new(Bound::Finite(1), Bound::Finite(0));
        }
        let direct = self.eval_lin_raw(expr);
        let expanded_expr = self.expand_lin_eqs(expr);
        if expanded_expr != *expr {
            let expanded = self.eval_lin_raw(&expanded_expr);
            direct.intersect(expanded)
        } else {
            direct
        }
    }

    /// Prove whether `expr <= 0` holds (`Some(true)`), fails (`Some(false)`), or is unknown (`None`).
    pub fn prove_lin_le_zero(&self, expr: &LinExpr) -> Option<bool> {
        if self.unreachable {
            return Some(true);
        }
        let iv = self.eval_lin_interval(expr);
        if iv.is_empty() || iv.hi <= Bound::Finite(0) {
            Some(true)
        } else if iv.lo >= Bound::Finite(1) {
            Some(false)
        } else {
            None
        }
    }

    /// Prove whether `expr == 0` holds (`Some(true)`), fails (`Some(false)`), or is unknown (`None`).
    pub fn prove_lin_eq_zero(&self, expr: &LinExpr) -> Option<bool> {
        if self.unreachable {
            return Some(true);
        }
        let iv = self.eval_lin_interval(expr);
        if iv.is_empty() || (iv.lo == Bound::Finite(0) && iv.hi == Bound::Finite(0)) {
            return Some(true);
        }
        if iv.lo >= Bound::Finite(1) || iv.hi <= Bound::Finite(-1) {
            return Some(false);
        }
        if expr.terms.len() == 1 && (expr.terms[0].1 == 1 || expr.terms[0].1 == -1) {
            let (v, a) = expr.terms[0];
            if expr.constant == 0 && self.is_local_nonzero(v) {
                return Some(false);
            }
            if expr.constant == a && self.is_local_not_neg_one(v) {
                return Some(false);
            }
        }
        None
    }

    /// Refine `self` by assuming `expr <= 0` (`c + Σ a_i x_i <= 0`).
    pub fn refine_lin_le_zero(&mut self, expr: &LinExpr) {
        if self.unreachable {
            return;
        }
        if self.prove_lin_le_zero(expr) == Some(false) {
            self.unreachable = true;
            return;
        }
        match expr.terms.as_slice() {
            [] => {
                if expr.constant > 0 {
                    self.unreachable = true;
                }
            }
            &[(x, a)] => {
                // a*x + c <= 0
                if a > 0 {
                    if let Some(neg_c) = expr.constant.checked_neg() {
                        let hi = div_floor_pos(neg_c, a);
                        self.tighten_interval(x, Interval::new(Bound::NegInf, Bound::Finite(hi)));
                    }
                } else if a < 0
                    && let Some(pos_a) = a.checked_neg()
                    && let Some(lo) = div_ceil_pos(expr.constant, pos_a)
                {
                    self.tighten_interval(x, Interval::new(Bound::Finite(lo), Bound::PosInf));
                }
            }
            &[(x, a), (y, b)] if a.checked_neg() == Some(b) => {
                // a*(x - y) + c <= 0
                let (u, v, scale) = if a > 0 { (x, y, a) } else { (y, x, b) };
                if let Some(neg_c) = expr.constant.checked_neg() {
                    let bound = div_floor_pos(neg_c, scale);
                    self.add_diff_upper(u, v, bound);
                }
            }
            terms => {
                // Multi-variable linear inequality: tighten each variable using the other terms' bounds.
                for (idx, &(x, a)) in terms.iter().enumerate() {
                    let mut rest_lo = Bound::Finite(expr.constant);
                    for (j, &(y, b)) in terms.iter().enumerate() {
                        if j != idx {
                            rest_lo = rest_lo.add_lo(self.interval_of(y).mul_const(b).lo);
                        }
                    }
                    let Bound::Finite(rlo) = rest_lo else {
                        continue;
                    };
                    // a*x + rlo <= 0
                    if a > 0 {
                        if let Some(neg_r) = rlo.checked_neg() {
                            let hi = div_floor_pos(neg_r, a);
                            self.tighten_interval(
                                x,
                                Interval::new(Bound::NegInf, Bound::Finite(hi)),
                            );
                        }
                    } else if a < 0
                        && let Some(pos_a) = a.checked_neg()
                        && let Some(lo) = div_ceil_pos(rlo, pos_a)
                    {
                        self.tighten_interval(x, Interval::new(Bound::Finite(lo), Bound::PosInf));
                    }
                }
            }
        }
    }

    /// Refine `self` by assuming `expr == 0`.
    pub fn refine_lin_eq_zero(&mut self, expr: &LinExpr) {
        if self.unreachable {
            return;
        }
        self.refine_lin_le_zero(expr);
        if let Some(neg) = expr.neg() {
            self.refine_lin_le_zero(&neg);
        }
        // If `expr` isolates a unit-coefficient variable `v`, record `lin_eqs[v] = rest` when helpful.
        if expr.terms.len() >= 2 && expr.terms.len() <= 6 {
            for (idx, &(v, c)) in expr.terms.iter().enumerate() {
                if (c == 1 || c == -1) && !self.lin_eqs.contains_key(&v) {
                    let mut rest_terms = Vec::with_capacity(expr.terms.len() - 1);
                    let mut ok = true;
                    let sign = -c;
                    let Some(rc) = expr.constant.checked_mul(sign) else {
                        continue;
                    };
                    for (j, &(ov, oc)) in expr.terms.iter().enumerate() {
                        if j != idx {
                            if let Some(sc) = oc.checked_mul(sign) {
                                rest_terms.push((ov, sc));
                            } else {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if ok {
                        self.lin_eqs.insert(
                            v,
                            LinExpr {
                                constant: rc,
                                terms: rest_terms,
                            },
                        );
                        break;
                    }
                }
            }
        }
    }

    /// Refine `self` by assuming `expr != 0`.
    pub fn refine_lin_ne_zero(&mut self, expr: &LinExpr) {
        if self.unreachable {
            return;
        }
        if self.prove_lin_eq_zero(expr) == Some(true) {
            self.unreachable = true;
            return;
        }
        if expr.terms.len() == 1 {
            let (v, a) = expr.terms[0];
            if a == 1 || a == -1 {
                if expr.constant == 0 {
                    self.set_local_nonzero(v);
                } else if let Some(excluded) = expr.constant.checked_mul(-a) {
                    if excluded == -1 {
                        self.set_local_not_neg_one(v);
                    }
                    let iv = self.interval_of(v);
                    if iv.lo == Bound::Finite(excluded)
                        && let Some(lo1) = excluded.checked_add(1)
                    {
                        self.tighten_interval(v, Interval::new(Bound::Finite(lo1), iv.hi));
                    } else if iv.hi == Bound::Finite(excluded)
                        && let Some(hi1) = excluded.checked_sub(1)
                    {
                        self.tighten_interval(v, Interval::new(iv.lo, Bound::Finite(hi1)));
                    }
                }
            }
        }
    }

    /// Sound abstract lattice join `self = self ⊔ other`.
    pub fn join_with(&mut self, other: &Self) {
        if self.unreachable {
            *self = other.clone();
            return;
        }
        if other.unreachable {
            return;
        }

        // Preserve union of type domains.
        for (&k, &dom) in &other.type_domains {
            self.type_domains.entry(k).or_insert(dom);
        }

        // Join intervals (convex hull).
        let mut all_keys: Vec<LocalIdx> = self.intervals.keys().copied().collect();
        for &k in other.intervals.keys() {
            if !self.intervals.contains_key(&k) {
                all_keys.push(k);
            }
        }
        for k in all_keys {
            let a = self.interval_of(k);
            let b = other.interval_of(k);
            self.intervals.insert(k, a.hull(b));
        }

        // Join booleans (keep only identical constants).
        self.bool_vals
            .retain(|k, v| other.bool_vals.get(k) == Some(v));

        // Join non-zero (keep locals non-zero in BOTH branches).
        self.non_zero.retain(|&k| other.is_local_nonzero(k));
        for &k in &other.non_zero {
            if self.interval_of(k).is_proven_nonzero() {
                self.non_zero.insert(k);
            }
        }

        // Join not-neg-one (keep locals proven `!= -1` in BOTH branches).
        self.not_neg_one.retain(|&k| other.is_local_not_neg_one(k));
        for &k in &other.not_neg_one {
            if self.interval_of(k).is_proven_not_neg_one() {
                self.not_neg_one.insert(k);
            }
        }

        // Join difference bounds: retain `(u, v)` bounded in BOTH with `max(c1, c2)`.
        self.diff_upper.retain(|&(u, v), c1| {
            if let Some(&c2) = other.diff_upper.get(&(u, v)) {
                *c1 = (*c1).max(c2);
                true
            } else {
                false
            }
        });
        self.dbm_vars.clear();
        for &(u, v) in self.diff_upper.keys() {
            self.dbm_vars.insert(u);
            self.dbm_vars.insert(v);
        }

        // Join symbolic linear equalities (keep only identical equalities).
        self.lin_eqs
            .retain(|k, v| other.lin_eqs.get(k).is_some_and(|ov| ov == v));
    }
}

impl fmt::Display for ArithEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.unreachable {
            return f.write_str("(arith-env unreachable)");
        }
        write!(
            f,
            "(arith-env :intervals {} :diffs {} :nonzero {} :eqs {})",
            self.intervals.len(),
            self.diff_upper.len(),
            self.non_zero.len(),
            self.lin_eqs.len()
        )
    }
}

/// Evaluation mode for linear expression extraction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EvalMode {
    /// Machine-checked runtime arithmetic: requires proven overflow-freedom within `[T_min, T_max]`.
    RuntimeChecked,
    /// Ghost mathematical integers (`Z`): used strictly for `decreases` termination measures.
    GhostMath,
}

impl fmt::Display for EvalMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RuntimeChecked => f.write_str("runtime-checked"),
            Self::GhostMath => f.write_str("ghost-math"),
        }
    }
}

/// Sound abstract value computed for a `BodyIr` expression under an `ArithEnv`.
#[derive(Clone, Debug)]
pub struct ArithVal {
    pub interval: Interval,
    pub lin: Option<LinExpr>,
    pub bool_val: Option<bool>,
    pub is_nonzero: bool,
    pub is_not_neg_one: bool,
    /// If `Some(src)`, this value is proven strictly less than `src` (`val <= src - 1`) in `Z`.
    pub strict_less_than: Option<LocalIdx>,
}

impl fmt::Display for ArithVal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(arith-val :iv {} :nonzero {} :bool {:?})",
            self.interval, self.is_nonzero, self.bool_val
        )
    }
}

impl ArithVal {
    pub fn unknown_with_domain(domain: Interval) -> Self {
        Self {
            interval: domain,
            lin: None,
            bool_val: None,
            is_nonzero: domain.is_proven_nonzero(),
            is_not_neg_one: domain.is_proven_not_neg_one(),
            strict_less_than: None,
        }
    }

    pub fn constant_int(v: i128) -> Self {
        Self {
            interval: Interval::exact(v),
            lin: Some(LinExpr::constant(v)),
            bool_val: None,
            is_nonzero: v != 0,
            is_not_neg_one: v != -1,
            strict_less_than: None,
        }
    }

    pub fn constant_bool(b: bool) -> Self {
        Self {
            interval: Interval::TOP,
            lin: None,
            bool_val: Some(b),
            is_nonzero: false,
            is_not_neg_one: false,
            strict_less_than: None,
        }
    }
}

/// Evaluate a `BodyIr` expression into a sound `ArithVal` under `env`.
pub fn eval_expr_arith(
    fcu: &Fcu,
    body: BodyIrRef<'_>,
    env: &ArithEnv,
    expr: ExprId,
    mode: EvalMode,
) -> ArithVal {
    eval_expr_arith_mapped(fcu, body, env, expr, mode, 0)
}

/// Evaluate a `BodyIr` expression (possibly from a callee's `BodyIr`) under `env`, shifting every
/// referenced `LocalIdx(i)` in `body` to `LocalIdx(i + local_offset)` in `env`.
fn eval_expr_arith_mapped(
    fcu: &Fcu,
    body: BodyIrRef<'_>,
    env: &ArithEnv,
    expr: ExprId,
    mode: EvalMode,
    local_offset: u32,
) -> ArithVal {
    if expr.is_none() || expr.index() >= body.node_count() {
        return ArithVal::unknown_with_domain(Interval::TOP);
    }
    let expr_ty = body.ty(expr).core;
    // TOP also represents an unbounded mathematical integer. It cannot tell us
    // whether integer arithmetic applies to this expression in the first place.
    let int_domain = primitive_int_domain(fcu, expr_ty);
    if int_domain.is_none() && expr_ty != TermId::BOOL {
        return ArithVal::unknown_with_domain(Interval::TOP);
    }
    let ty_dom = int_domain.unwrap_or(Interval::TOP);
    let safe_dom = primitive_safe_arith_domain(fcu, expr_ty).unwrap_or(ty_dom);

    match body.expr_view(expr) {
        ExprView::LitBool(b) => ArithVal::constant_bool(b),
        ExprView::LitI64(v) => ArithVal::constant_int(v as i128),
        ExprView::LitU64(v) => ArithVal::constant_int(v as i128),
        ExprView::Local(l) => {
            let mapped = LocalIdx(l.0.wrapping_add(local_offset));
            if expr_ty == TermId::BOOL {
                return ArithVal {
                    bool_val: env.bool_of(mapped),
                    ..ArithVal::unknown_with_domain(Interval::TOP)
                };
            }
            let iv = env.interval_of(mapped).intersect(ty_dom);
            ArithVal {
                interval: iv,
                lin: Some(LinExpr::var(mapped)),
                bool_val: None,
                is_nonzero: env.is_local_nonzero(mapped) || iv.is_proven_nonzero(),
                is_not_neg_one: env.is_local_not_neg_one(mapped) || iv.is_proven_not_neg_one(),
                strict_less_than: None,
            }
        }
        ExprView::Not(_)
        | ExprView::And(_, _)
        | ExprView::Or(_, _)
        | ExprView::ScalarEq(_, _)
        | ExprView::ScalarLt(_, _)
        | ExprView::ScalarLe(_, _)
        | ExprView::ScalarGt(_, _)
        | ExprView::ScalarGe(_, _) => {
            let b = eval_bool_predicate_mapped(fcu, body, env, expr, local_offset);
            ArithVal {
                interval: Interval::TOP,
                lin: None,
                bool_val: b,
                is_nonzero: false,
                is_not_neg_one: false,
                strict_less_than: None,
            }
        }
        ExprView::IntNeg(inner) => {
            let iv_inner = eval_expr_arith_mapped(fcu, body, env, inner, mode, local_offset);
            let neg_iv = iv_inner.interval.neg();
            let overflow_free = mode == EvalMode::GhostMath || neg_iv.is_subset_of(safe_dom);
            if overflow_free {
                let lin = iv_inner.lin.and_then(|l| l.neg());
                let refined_iv = lin
                    .as_ref()
                    .map_or(neg_iv, |l| env.eval_lin_interval(l).intersect(neg_iv));
                ArithVal {
                    interval: refined_iv,
                    lin,
                    bool_val: None,
                    is_nonzero: iv_inner.is_nonzero || refined_iv.is_proven_nonzero(),
                    is_not_neg_one: refined_iv.is_proven_not_neg_one(),
                    strict_less_than: None,
                }
            } else {
                ArithVal::unknown_with_domain(ty_dom)
            }
        }
        ExprView::IntBinary { op, left, right } => {
            match op {
                IntegerOp::Equal
                | IntegerOp::NotEqual
                | IntegerOp::Less
                | IntegerOp::LessEqual
                | IntegerOp::Greater
                | IntegerOp::GreaterEqual => {
                    let b = eval_bool_predicate_mapped(fcu, body, env, expr, local_offset);
                    return ArithVal {
                        interval: Interval::TOP,
                        lin: None,
                        bool_val: b,
                        is_nonzero: false,
                        is_not_neg_one: false,
                        strict_less_than: None,
                    };
                }
                IntegerOp::Add | IntegerOp::WrappingAdd => {
                    let lv = eval_expr_arith_mapped(fcu, body, env, left, mode, local_offset);
                    let rv = eval_expr_arith_mapped(fcu, body, env, right, mode, local_offset);
                    let lin_sum = match (&lv.lin, &rv.lin) {
                        (Some(a), Some(b)) => a.add(b),
                        _ => None,
                    };
                    let mut sum_iv = lv.interval.add(rv.interval);
                    if let Some(ref l) = lin_sum {
                        sum_iv = sum_iv.intersect(env.eval_lin_interval(l));
                    }
                    let overflow_free =
                        mode == EvalMode::GhostMath || sum_iv.is_subset_of(safe_dom);
                    if overflow_free {
                        let bounded = if mode == EvalMode::GhostMath {
                            sum_iv
                        } else {
                            sum_iv.intersect(ty_dom)
                        };
                        ArithVal {
                            interval: bounded,
                            lin: lin_sum,
                            bool_val: None,
                            is_nonzero: bounded.is_proven_nonzero(),
                            is_not_neg_one: bounded.is_proven_not_neg_one(),
                            strict_less_than: None,
                        }
                    } else {
                        ArithVal::unknown_with_domain(ty_dom)
                    }
                }
                IntegerOp::Subtract | IntegerOp::WrappingSubtract => {
                    let lv = eval_expr_arith_mapped(fcu, body, env, left, mode, local_offset);
                    let rv = eval_expr_arith_mapped(fcu, body, env, right, mode, local_offset);
                    let lin_diff = match (&lv.lin, &rv.lin) {
                        (Some(a), Some(b)) => a.sub(b),
                        _ => None,
                    };
                    let mut diff_iv = lv.interval.sub(rv.interval);
                    if let Some(ref l) = lin_diff {
                        diff_iv = diff_iv.intersect(env.eval_lin_interval(l));
                    }
                    let overflow_free =
                        mode == EvalMode::GhostMath || diff_iv.is_subset_of(safe_dom);
                    if overflow_free {
                        let bounded = if mode == EvalMode::GhostMath {
                            diff_iv
                        } else {
                            diff_iv.intersect(ty_dom)
                        };
                        ArithVal {
                            interval: bounded,
                            lin: lin_diff,
                            bool_val: None,
                            is_nonzero: bounded.is_proven_nonzero(),
                            is_not_neg_one: bounded.is_proven_not_neg_one(),
                            strict_less_than: None,
                        }
                    } else {
                        ArithVal::unknown_with_domain(ty_dom)
                    }
                }
                IntegerOp::Multiply | IntegerOp::WrappingMultiply => {
                    let lv = eval_expr_arith_mapped(fcu, body, env, left, mode, local_offset);
                    let rv = eval_expr_arith_mapped(fcu, body, env, right, mode, local_offset);
                    let lin_prod = if let Some(k) = rv.interval.as_exact() {
                        lv.lin.as_ref().and_then(|l| l.scale(k))
                    } else if let Some(k) = lv.interval.as_exact() {
                        rv.lin.as_ref().and_then(|l| l.scale(k))
                    } else {
                        None
                    };
                    let mut prod_iv = lv.interval.mul(rv.interval);
                    if let Some(ref l) = lin_prod {
                        prod_iv = prod_iv.intersect(env.eval_lin_interval(l));
                    }
                    let overflow_free =
                        mode == EvalMode::GhostMath || prod_iv.is_subset_of(safe_dom);
                    if overflow_free {
                        let bounded = if mode == EvalMode::GhostMath {
                            prod_iv
                        } else {
                            prod_iv.intersect(ty_dom)
                        };
                        ArithVal {
                            interval: bounded,
                            lin: lin_prod,
                            bool_val: None,
                            is_nonzero: (lv.is_nonzero && rv.is_nonzero)
                                || bounded.is_proven_nonzero(),
                            is_not_neg_one: bounded.is_proven_not_neg_one(),
                            strict_less_than: None,
                        }
                    } else {
                        ArithVal::unknown_with_domain(ty_dom)
                    }
                }
                IntegerOp::DivideTrunc | IntegerOp::WrappingDivideTrunc => {
                    let lv = eval_expr_arith_mapped(fcu, body, env, left, mode, local_offset);
                    let rv = eval_expr_arith_mapped(fcu, body, env, right, mode, local_offset);
                    if rv.interval.lo >= Bound::Finite(1) {
                        let div_iv = lv.interval.div_trunc(rv.interval).intersect(ty_dom);
                        // Halving/shrinking rule: if `left` is local `x >= 1` and `right >= 2`,
                        // then `0 <= x / right <= x - 1` (no overflow, strict decrease!).
                        let strict_less = if let ExprView::Local(l) = body.expr_view(left)
                            && lv.interval.lo >= Bound::Finite(1)
                            && rv.interval.lo >= Bound::Finite(2)
                        {
                            Some(LocalIdx(l.0.wrapping_add(local_offset)))
                        } else {
                            None
                        };
                        let lin = div_iv.as_exact().map(LinExpr::constant);
                        ArithVal {
                            interval: div_iv,
                            lin,
                            bool_val: None,
                            is_nonzero: div_iv.is_proven_nonzero(),
                            is_not_neg_one: div_iv.is_proven_not_neg_one(),
                            strict_less_than: strict_less,
                        }
                    } else if let (Some(a), Some(b)) =
                        (lv.interval.as_exact(), rv.interval.as_exact())
                        && b != 0
                        && let Some(q) = a.checked_div(b)
                        && Interval::exact(q).is_subset_of(safe_dom)
                    {
                        ArithVal::constant_int(q)
                    } else {
                        ArithVal::unknown_with_domain(ty_dom)
                    }
                }
                IntegerOp::RemainderTrunc => {
                    let lv = eval_expr_arith_mapped(fcu, body, env, left, mode, local_offset);
                    let rv = eval_expr_arith_mapped(fcu, body, env, right, mode, local_offset);
                    if rv.interval.lo >= Bound::Finite(1) {
                        let rem_iv = lv.interval.rem_trunc(rv.interval).intersect(ty_dom);
                        let lin = rem_iv.as_exact().map(LinExpr::constant);
                        ArithVal {
                            interval: rem_iv,
                            lin,
                            bool_val: None,
                            is_nonzero: rem_iv.is_proven_nonzero(),
                            is_not_neg_one: rem_iv.is_proven_not_neg_one(),
                            strict_less_than: None,
                        }
                    } else if let (Some(a), Some(b)) =
                        (lv.interval.as_exact(), rv.interval.as_exact())
                        && b != 0
                        && !(ty_dom.lo < Bound::Finite(0)
                            && Bound::Finite(a) == ty_dom.lo
                            && b == -1)
                        && let Some(r) = a.checked_rem(b)
                    {
                        ArithVal::constant_int(r)
                    } else {
                        ArithVal::unknown_with_domain(ty_dom)
                    }
                }
            }
        }
        ExprView::UnaryConv { op, operand } => match op {
            UnaryConvOp::Snapshot
                if expr_ty == TermId::BOOL && body.ty(operand).core == TermId::BOOL =>
            {
                eval_expr_arith_mapped(fcu, body, env, operand, mode, local_offset)
            }
            UnaryConvOp::PrimitiveConvert
            | UnaryConvOp::ComptimeIntegerConvert
            | UnaryConvOp::IntegerRepresentation
            | UnaryConvOp::NewtypeConvert
            | UnaryConvOp::Snapshot => {
                // Preserve a linear identity only for a value-preserving integer
                // conversion. In particular a float round trip can merge distinct
                // integers even when the final result fits the original type.
                if int_domain.is_none()
                    || primitive_int_domain(fcu, body.ty(operand).core).is_none()
                {
                    return ArithVal::unknown_with_domain(ty_dom);
                }
                let inner = eval_expr_arith_mapped(fcu, body, env, operand, mode, local_offset);
                if inner.interval.is_subset_of(safe_dom) {
                    ArithVal {
                        interval: inner.interval.intersect(ty_dom),
                        lin: inner.lin,
                        bool_val: inner.bool_val,
                        is_nonzero: inner.is_nonzero,
                        is_not_neg_one: inner.is_not_neg_one
                            || inner.interval.intersect(ty_dom).is_proven_not_neg_one(),
                        strict_less_than: inner.strict_less_than,
                    }
                } else {
                    ArithVal::unknown_with_domain(ty_dom)
                }
            }
            UnaryConvOp::BitConvert
            | UnaryConvOp::TakeBits
            | UnaryConvOp::TryIntegerConvert
            | UnaryConvOp::ComptimeFloatConvert => ArithVal::unknown_with_domain(ty_dom),
        },
        ExprView::Block { statements, result } | ExprView::CallPrep { statements, result }
            if statements.is_empty() && result.is_some() =>
        {
            eval_expr_arith_mapped(fcu, body, env, result, mode, local_offset)
        }
        _ => ArithVal::unknown_with_domain(ty_dom),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl CmpOp {
    #[inline]
    const fn negate(self) -> Self {
        match self {
            Self::Eq => Self::Ne,
            Self::Ne => Self::Eq,
            Self::Lt => Self::Ge,
            Self::Le => Self::Gt,
            Self::Gt => Self::Le,
            Self::Ge => Self::Lt,
        }
    }
}

fn extract_cmp(fcu: &Fcu, body: BodyIrRef<'_>, expr: ExprId) -> Option<(CmpOp, ExprId, ExprId)> {
    if expr.is_none() || expr.index() >= body.node_count() {
        return None;
    }
    let (cmp, left, right) = match body.expr_view(expr) {
        ExprView::IntBinary { op, left, right } => {
            let cmp = match op {
                IntegerOp::Equal => CmpOp::Eq,
                IntegerOp::NotEqual => CmpOp::Ne,
                IntegerOp::Less => CmpOp::Lt,
                IntegerOp::LessEqual => CmpOp::Le,
                IntegerOp::Greater => CmpOp::Gt,
                IntegerOp::GreaterEqual => CmpOp::Ge,
                IntegerOp::Add
                | IntegerOp::Subtract
                | IntegerOp::Multiply
                | IntegerOp::DivideTrunc
                | IntegerOp::RemainderTrunc
                | IntegerOp::WrappingAdd
                | IntegerOp::WrappingSubtract
                | IntegerOp::WrappingMultiply
                | IntegerOp::WrappingDivideTrunc => return None,
            };
            Some((cmp, left, right))
        }
        ExprView::ScalarEq(l, r) => Some((CmpOp::Eq, l, r)),
        ExprView::ScalarLt(l, r) => Some((CmpOp::Lt, l, r)),
        ExprView::ScalarLe(l, r) => Some((CmpOp::Le, l, r)),
        ExprView::ScalarGt(l, r) => Some((CmpOp::Gt, l, r)),
        ExprView::ScalarGe(l, r) => Some((CmpOp::Ge, l, r)),
        _ => None,
    }?;
    // Gate both evaluation and path refinement before applying reflexivity
    // or negating a relation. IEEE unordered comparisons obey neither rule.
    let lhs = body.ty(left).core;
    let rhs = body.ty(right).core;
    let bool_equality =
        matches!(cmp, CmpOp::Eq | CmpOp::Ne) && lhs == TermId::BOOL && rhs == TermId::BOOL;
    (bool_equality
        || (primitive_int_domain(fcu, lhs).is_some() && primitive_int_domain(fcu, rhs).is_some()))
    .then_some((cmp, left, right))
}

/// Evaluate a boolean predicate expression under `env` using interval + DBM + linear reasoning.
pub fn eval_bool_predicate(
    fcu: &Fcu,
    body: BodyIrRef<'_>,
    env: &ArithEnv,
    cond: ExprId,
) -> Option<bool> {
    eval_bool_predicate_mapped(fcu, body, env, cond, 0)
}

/// Evaluate a boolean predicate expression (possibly from a callee's `BodyIr`) under `env`,
/// shifting every referenced `LocalIdx(i)` in `body` to `LocalIdx(i + local_offset)` in `env`.
pub fn eval_bool_predicate_mapped(
    fcu: &Fcu,
    body: BodyIrRef<'_>,
    env: &ArithEnv,
    cond: ExprId,
    local_offset: u32,
) -> Option<bool> {
    if env.unreachable {
        return Some(true);
    }
    if cond.is_none() || cond.index() >= body.node_count() {
        return None;
    }
    match body.expr_view(cond) {
        ExprView::LitBool(b) => Some(b),
        ExprView::Local(l) => env.bool_of(LocalIdx(l.0.wrapping_add(local_offset))),
        ExprView::Not(inner) => {
            eval_bool_predicate_mapped(fcu, body, env, inner, local_offset).map(|b| !b)
        }
        ExprView::And(l, r) => match eval_bool_predicate_mapped(fcu, body, env, l, local_offset) {
            Some(false) => Some(false),
            Some(true) => {
                let mut r_env = env.clone();
                refine_env_with_expr_mapped(fcu, body, &mut r_env, l, true, local_offset);
                eval_bool_predicate_mapped(fcu, body, &r_env, r, local_offset)
            }
            None => match eval_bool_predicate_mapped(fcu, body, env, r, local_offset) {
                Some(false) => Some(false),
                _ => None,
            },
        },
        ExprView::Or(l, r) => match eval_bool_predicate_mapped(fcu, body, env, l, local_offset) {
            Some(true) => Some(true),
            Some(false) => {
                let mut r_env = env.clone();
                refine_env_with_expr_mapped(fcu, body, &mut r_env, l, false, local_offset);
                eval_bool_predicate_mapped(fcu, body, &r_env, r, local_offset)
            }
            None => {
                // Tautology check: if `!l` makes `r` true (e.g., `x <= 0 || x > 0`), `l || r` is true!
                let mut r_env = env.clone();
                refine_env_with_expr_mapped(fcu, body, &mut r_env, l, false, local_offset);
                if eval_bool_predicate_mapped(fcu, body, &r_env, r, local_offset) == Some(true) {
                    Some(true)
                } else {
                    None
                }
            }
        },
        ExprView::Block { statements, result } | ExprView::CallPrep { statements, result }
            if statements.is_empty() && result.is_some() =>
        {
            eval_bool_predicate_mapped(fcu, body, env, result, local_offset)
        }
        _ => {
            let (cmp, left, right) = extract_cmp(fcu, body, cond)?;
            eval_cmp_predicate_mapped(fcu, body, env, cmp, left, right, local_offset)
        }
    }
}

fn eval_cmp_predicate_mapped(
    fcu: &Fcu,
    body: BodyIrRef<'_>,
    env: &ArithEnv,
    cmp: CmpOp,
    left: ExprId,
    right: ExprId,
    local_offset: u32,
) -> Option<bool> {
    if left == right {
        return Some(matches!(cmp, CmpOp::Eq | CmpOp::Le | CmpOp::Ge));
    }

    // Boolean equality (`b1 == b2`).
    let lv = eval_expr_arith_mapped(fcu, body, env, left, EvalMode::RuntimeChecked, local_offset);
    let rv = eval_expr_arith_mapped(
        fcu,
        body,
        env,
        right,
        EvalMode::RuntimeChecked,
        local_offset,
    );
    if body.ty(left).core == TermId::BOOL {
        let equal = lv.bool_val? == rv.bool_val?;
        return Some(if cmp == CmpOp::Eq { equal } else { !equal });
    }

    // Exact linear difference reasoning when both operands are overflow-free linear expressions.
    if let (Some(la), Some(lb)) = (&lv.lin, &rv.lin)
        && let Some(diff) = la.sub(lb)
    {
        match cmp {
            CmpOp::Eq => {
                if let Some(res) = env.prove_lin_eq_zero(&diff) {
                    return Some(res);
                }
            }
            CmpOp::Ne => {
                if let Some(res) = env.prove_lin_eq_zero(&diff) {
                    return Some(!res);
                }
            }
            CmpOp::Le => {
                if let Some(res) = env.prove_lin_le_zero(&diff) {
                    return Some(res);
                }
            }
            CmpOp::Lt => {
                if let Some(d1) = diff.add(&LinExpr::constant(1))
                    && let Some(res) = env.prove_lin_le_zero(&d1)
                {
                    return Some(res);
                }
            }
            CmpOp::Ge => {
                if let Some(neg) = diff.neg()
                    && let Some(res) = env.prove_lin_le_zero(&neg)
                {
                    return Some(res);
                }
            }
            CmpOp::Gt => {
                if let Some(neg) = diff.neg()
                    && let Some(d1) = neg.add(&LinExpr::constant(1))
                    && let Some(res) = env.prove_lin_le_zero(&d1)
                {
                    return Some(res);
                }
            }
        }
    }

    // Fallback: sound interval comparison (covers non-linear subexpressions like `a * b >= 0` or `a % d < d`).
    let a = lv.interval;
    let b = rv.interval;
    match cmp {
        CmpOp::Eq => {
            if let (Some(x), Some(y)) = (a.as_exact(), b.as_exact()) {
                Some(x == y)
            } else if a.hi < b.lo || b.hi < a.lo {
                Some(false)
            } else if (lv.is_nonzero && b.as_exact() == Some(0))
                || (rv.is_nonzero && a.as_exact() == Some(0))
            {
                Some(false)
            } else {
                None
            }
        }
        CmpOp::Ne => {
            if let (Some(x), Some(y)) = (a.as_exact(), b.as_exact()) {
                Some(x != y)
            } else if a.hi < b.lo || b.hi < a.lo {
                Some(true)
            } else if (lv.is_nonzero && b.as_exact() == Some(0))
                || (rv.is_nonzero && a.as_exact() == Some(0))
            {
                Some(true)
            } else {
                None
            }
        }
        CmpOp::Lt => {
            if a.hi < b.lo {
                Some(true)
            } else if a.lo >= b.hi {
                Some(false)
            } else {
                None
            }
        }
        CmpOp::Le => {
            if a.hi <= b.lo {
                Some(true)
            } else if a.lo > b.hi {
                Some(false)
            } else {
                None
            }
        }
        CmpOp::Gt => {
            if a.lo > b.hi {
                Some(true)
            } else if a.hi <= b.lo {
                Some(false)
            } else {
                None
            }
        }
        CmpOp::Ge => {
            if a.lo >= b.hi {
                Some(true)
            } else if a.hi < b.lo {
                Some(false)
            } else {
                None
            }
        }
    }
}

/// Refine `env` with the path condition `cond == truth`.
pub fn refine_env_with_expr(
    fcu: &Fcu,
    body: BodyIrRef<'_>,
    env: &mut ArithEnv,
    cond: ExprId,
    truth: bool,
) {
    refine_env_with_expr_mapped(fcu, body, env, cond, truth, 0);
}

fn refine_env_with_expr_mapped(
    fcu: &Fcu,
    body: BodyIrRef<'_>,
    env: &mut ArithEnv,
    cond: ExprId,
    truth: bool,
    local_offset: u32,
) {
    if env.unreachable || cond.is_none() || cond.index() >= body.node_count() {
        return;
    }
    match body.expr_view(cond) {
        ExprView::LitBool(b) => {
            if b != truth {
                env.mark_unreachable();
            }
        }
        ExprView::Not(inner) => {
            refine_env_with_expr_mapped(fcu, body, env, inner, !truth, local_offset)
        }
        ExprView::And(l, r) => {
            if truth {
                refine_env_with_expr_mapped(fcu, body, env, l, true, local_offset);
                refine_env_with_expr_mapped(fcu, body, env, r, true, local_offset);
            } else if eval_bool_predicate_mapped(fcu, body, env, l, local_offset) == Some(true) {
                refine_env_with_expr_mapped(fcu, body, env, r, false, local_offset);
            } else if eval_bool_predicate_mapped(fcu, body, env, r, local_offset) == Some(true) {
                refine_env_with_expr_mapped(fcu, body, env, l, false, local_offset);
            }
        }
        ExprView::Or(l, r) => {
            if !truth {
                refine_env_with_expr_mapped(fcu, body, env, l, false, local_offset);
                refine_env_with_expr_mapped(fcu, body, env, r, false, local_offset);
            } else if eval_bool_predicate_mapped(fcu, body, env, l, local_offset) == Some(false) {
                refine_env_with_expr_mapped(fcu, body, env, r, true, local_offset);
            } else if eval_bool_predicate_mapped(fcu, body, env, r, local_offset) == Some(false) {
                refine_env_with_expr_mapped(fcu, body, env, l, true, local_offset);
            }
        }
        ExprView::Local(l) => env.set_const_bool(LocalIdx(l.0.wrapping_add(local_offset)), truth),
        ExprView::Block { statements, result } | ExprView::CallPrep { statements, result }
            if statements.is_empty() && result.is_some() =>
        {
            refine_env_with_expr_mapped(fcu, body, env, result, truth, local_offset);
        }
        _ => {
            let Some((raw_cmp, left, right)) = extract_cmp(fcu, body, cond) else {
                return;
            };
            let cmp = if truth { raw_cmp } else { raw_cmp.negate() };
            if eval_cmp_predicate_mapped(fcu, body, env, cmp, left, right, local_offset)
                == Some(false)
            {
                env.mark_unreachable();
                return;
            }
            if body.ty(left).core == TermId::BOOL {
                return;
            }
            let lv = eval_expr_arith_mapped(
                fcu,
                body,
                env,
                left,
                EvalMode::RuntimeChecked,
                local_offset,
            );
            let rv = eval_expr_arith_mapped(
                fcu,
                body,
                env,
                right,
                EvalMode::RuntimeChecked,
                local_offset,
            );
            if let (Some(la), Some(lb)) = (&lv.lin, &rv.lin)
                && let Some(diff) = la.sub(lb)
            {
                match cmp {
                    CmpOp::Eq => env.refine_lin_eq_zero(&diff),
                    CmpOp::Ne => env.refine_lin_ne_zero(&diff),
                    CmpOp::Le => env.refine_lin_le_zero(&diff),
                    CmpOp::Lt => {
                        if let Some(d1) = diff.add(&LinExpr::constant(1)) {
                            env.refine_lin_le_zero(&d1);
                        }
                    }
                    CmpOp::Ge => {
                        if let Some(neg) = diff.neg() {
                            env.refine_lin_le_zero(&neg);
                        }
                    }
                    CmpOp::Gt => {
                        if let Some(neg) = diff.neg()
                            && let Some(d1) = neg.add(&LinExpr::constant(1))
                        {
                            env.refine_lin_le_zero(&d1);
                        }
                    }
                }
            } else {
                // Non-linear operand fallback: tighten direct local endpoint against the other interval.
                if let ExprView::Local(l) = body.expr_view(left) {
                    refine_local_against_interval(
                        env,
                        LocalIdx(l.0.wrapping_add(local_offset)),
                        cmp,
                        rv.interval,
                    );
                } else if let ExprView::Local(r) = body.expr_view(right) {
                    let flipped = match cmp {
                        CmpOp::Eq => CmpOp::Eq,
                        CmpOp::Ne => CmpOp::Ne,
                        CmpOp::Lt => CmpOp::Gt,
                        CmpOp::Le => CmpOp::Ge,
                        CmpOp::Gt => CmpOp::Lt,
                        CmpOp::Ge => CmpOp::Le,
                    };
                    refine_local_against_interval(
                        env,
                        LocalIdx(r.0.wrapping_add(local_offset)),
                        flipped,
                        lv.interval,
                    );
                }
            }
        }
    }
}

fn refine_local_against_interval(env: &mut ArithEnv, local: LocalIdx, cmp: CmpOp, rhs: Interval) {
    match cmp {
        CmpOp::Eq => env.tighten_interval(local, rhs),
        CmpOp::Ne => {
            if rhs.as_exact() == Some(0) {
                env.set_local_nonzero(local);
            } else if rhs.as_exact() == Some(-1) {
                env.set_local_not_neg_one(local);
            }
        }
        CmpOp::Le => env.tighten_interval(local, Interval::new(Bound::NegInf, rhs.hi)),
        CmpOp::Lt => {
            let hi = rhs.hi.add_hi(Bound::Finite(-1));
            env.tighten_interval(local, Interval::new(Bound::NegInf, hi));
        }
        CmpOp::Ge => env.tighten_interval(local, Interval::new(rhs.lo, Bound::PosInf)),
        CmpOp::Gt => {
            let lo = rhs.lo.add_lo(Bound::Finite(1));
            env.tighten_interval(local, Interval::new(lo, Bound::PosInf));
        }
    }
}

/// Extract a ghost lexicographic `decreases` tuple or scalar measure into mathematical `LinExpr`s.
///
/// Returns `None` if any component is not a pure linear expression over non-address-taken locals.
pub fn extract_decreases_measures(
    fcu: &Fcu,
    body: BodyIrRef<'_>,
    env: &ArithEnv,
    measure_expr: ExprId,
    disallowed_locals: &FxHashSet<LocalIdx>,
) -> Option<Vec<LinExpr>> {
    if measure_expr.is_none() || measure_expr.index() >= body.node_count() {
        return None;
    }
    let exprs: Vec<ExprId> = match body.expr_view(measure_expr) {
        ExprView::Tuple(items) => items.iter().collect(),
        _ => vec![measure_expr],
    };
    if exprs.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(exprs.len());
    for e in exprs {
        let val = eval_expr_arith(fcu, body, env, e, EvalMode::GhostMath);
        let lin = val.lin?;
        if lin.used_locals().any(|l| disallowed_locals.contains(&l)) {
            return None;
        }
        out.push(lin);
    }
    Some(out)
}

/// Prove that every component of `measures` is well-founded (non-negative in `Z`) under `env`.
pub fn prove_measures_well_founded(env: &ArithEnv, measures: &[LinExpr]) -> bool {
    if env.unreachable {
        return true;
    }
    if measures.is_empty() {
        return false;
    }
    measures.iter().all(|m| {
        m.neg()
            .is_some_and(|neg_m| env.prove_lin_le_zero(&neg_m) == Some(true))
    })
}

/// Prove lexicographic strict decrease `after <_{lex} before` in mathematical `Z` under `env`.
///
/// Requires an index `k` such that:
/// - for all `j < k`: `after[j] <= before[j]` (`after[j] - before[j] <= 0`), and
/// - `after[k] < before[k]` (`after[k] - before[k] + 1 <= 0`).
pub fn prove_lex_strict_decrease(env: &ArithEnv, before: &[LinExpr], after: &[LinExpr]) -> bool {
    if env.unreachable {
        return true;
    }
    if before.is_empty() || before.len() != after.len() {
        return false;
    }
    for k in 0..before.len() {
        let Some(diff_k) = after[k].sub(&before[k]) else {
            return false;
        };
        if let Some(strict_k) = diff_k.add(&LinExpr::constant(1))
            && env.prove_lin_le_zero(&strict_k) == Some(true)
        {
            return true;
        }
        // If component `k` did not strictly decrease, it must at least not increase (`<=`)
        // to continue lexicographic comparison to `k + 1`.
        if env.prove_lin_le_zero(&diff_k) != Some(true) {
            return false;
        }
    }
    false
}
