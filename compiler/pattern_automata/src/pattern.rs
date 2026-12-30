//! Crate-independent pattern matrix representation, domain metadata, and validation.

use crate::bitvec::BitValue;
use crate::sexpr;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Integer literal supporting full signed 128-bit and unsigned 128-bit values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IntLit {
    Signed(i128),
    Unsigned(u128),
}

impl IntLit {
    /// Convert to exact signed 192-bit representation [`FiniteInt`].
    pub fn to_finite(self) -> FiniteInt {
        match self {
            Self::Signed(v) => FiniteInt::from_i128(v),
            Self::Unsigned(v) => FiniteInt::from_u128(v),
        }
    }
}

impl fmt::Display for IntLit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Signed(v) => write!(f, "(int {v})"),
            Self::Unsigned(v) => write!(f, "(uint {v})"),
        }
    }
}

/// Exact signed 192-bit two's complement integer `(high: i64, low: u128)`.
///
/// Unifies `i128` and `u128` endpoints plus `+/- 1` adjustments without overflow.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FiniteInt {
    pub high: i64,
    pub low: u128,
}

impl FiniteInt {
    /// Zero in 192-bit representation.
    pub const ZERO: Self = Self { high: 0, low: 0 };

    /// Construct from signed `i128`.
    pub const fn from_i128(value: i128) -> Self {
        Self {
            high: if value < 0 { -1 } else { 0 },
            low: value as u128,
        }
    }

    /// Construct from unsigned `u128`.
    pub const fn from_u128(value: u128) -> Self {
        Self {
            high: 0,
            low: value,
        }
    }

    /// Minimum signed value for `bits` (`1 <= bits <= 128`).
    pub const fn min_signed(bits: u8) -> Self {
        assert!(bits >= 1 && bits <= 128);
        if bits == 128 {
            Self::from_i128(i128::MIN)
        } else {
            Self::from_i128(-(1i128 << (bits - 1)))
        }
    }

    /// Maximum signed value for `bits` (`1 <= bits <= 128`).
    pub const fn max_signed(bits: u8) -> Self {
        assert!(bits >= 1 && bits <= 128);
        if bits == 128 {
            Self::from_i128(i128::MAX)
        } else {
            Self::from_i128((1i128 << (bits - 1)) - 1)
        }
    }

    /// Maximum unsigned value for `bits` (`1 <= bits <= 128`).
    pub const fn max_unsigned(bits: u8) -> Self {
        assert!(bits >= 1 && bits <= 128);
        if bits == 128 {
            Self::from_u128(u128::MAX)
        } else {
            Self::from_u128((1u128 << bits) - 1)
        }
    }

    /// Return `self + 1`.
    pub fn add_one(self) -> Self {
        let (low, carry) = self.low.overflowing_add(1);
        let high = self
            .high
            .checked_add(i64::from(carry))
            .expect("FiniteInt add_one overflowed 192 bits");
        Self { high, low }
    }

    /// Return `self - 1`.
    pub fn sub_one(self) -> Self {
        let (low, borrow) = self.low.overflowing_sub(1);
        let high = self
            .high
            .checked_sub(i64::from(borrow))
            .expect("FiniteInt sub_one underflowed 192 bits");
        Self { high, low }
    }

    /// Convert to `i128` if representable.
    pub fn to_i128(self) -> Option<i128> {
        if self.high == 0 && (self.low as i128) >= 0 {
            Some(self.low as i128)
        } else if self.high == -1 && (self.low as i128) < 0 {
            Some(self.low as i128)
        } else {
            None
        }
    }

    /// Convert to `u128` if representable.
    pub fn to_u128(self) -> Option<u128> {
        if self.high == 0 { Some(self.low) } else { None }
    }

    /// Convert back to [`IntLit`], preferring `Signed` when `prefer_signed` is set
    /// and the value fits in `i128`. Returns `None` if `self` exceeds the 128-bit range.
    pub fn to_int_lit(self, prefer_signed: bool) -> Option<IntLit> {
        if prefer_signed {
            if let Some(s) = self.to_i128() {
                return Some(IntLit::Signed(s));
            }
            if let Some(u) = self.to_u128() {
                return Some(IntLit::Unsigned(u));
            }
        } else {
            if let Some(u) = self.to_u128() {
                return Some(IntLit::Unsigned(u));
            }
            if let Some(s) = self.to_i128() {
                return Some(IntLit::Signed(s));
            }
        }
        None
    }
}

impl fmt::Display for FiniteInt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(u) = self.to_u128() {
            return write!(f, "{u}");
        }
        if let Some(s) = self.to_i128() {
            return write!(f, "{s}");
        }
        let negative = self.high < 0;
        let (mag_high, mag_low) = if negative {
            let inv_low = !self.low;
            let inv_high = (!self.high) as u64;
            let (low, carry) = inv_low.overflowing_add(1);
            let high = inv_high.wrapping_add(u64::from(carry));
            (high, low)
        } else {
            (self.high as u64, self.low)
        };
        let mut limbs = [mag_low as u64, (mag_low >> 64) as u64, mag_high];
        let mut digits = Vec::new();
        while limbs != [0, 0, 0] {
            let mut rem = 0u128;
            for limb in limbs.iter_mut().rev() {
                let cur = (rem << 64) | (*limb as u128);
                *limb = (cur / 10) as u64;
                rem = cur % 10;
            }
            digits.push(char::from(b'0' + (rem as u8)));
        }
        if digits.is_empty() {
            digits.push('0');
        }
        if negative {
            f.write_str("-")?;
        }
        for ch in digits.into_iter().rev() {
            write!(f, "{ch}")?;
        }
        Ok(())
    }
}

/// Lower bound point for integer interval partitioning (`NegInf < Finite(_)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LowerPoint {
    NegInf,
    Finite(FiniteInt),
}

/// Upper bound point for integer interval partitioning (`Finite(_) < PosInf`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum UpperPoint {
    Finite(FiniteInt),
    PosInf,
}

/// Closed or half-unbounded discrete integer interval `[lo, hi]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IntInterval {
    pub lo: LowerPoint,
    pub hi: UpperPoint,
}

impl IntInterval {
    /// Full integer domain interval for [`IntType`].
    pub fn domain_for(ty: IntType) -> Self {
        match ty {
            IntType::SignedBits(bits) => Self {
                lo: LowerPoint::Finite(FiniteInt::min_signed(bits)),
                hi: UpperPoint::Finite(FiniteInt::max_signed(bits)),
            },
            IntType::UnsignedBits(bits) => Self {
                lo: LowerPoint::Finite(FiniteInt::ZERO),
                hi: UpperPoint::Finite(FiniteInt::max_unsigned(bits)),
            },
            IntType::OpenSigned => Self {
                lo: LowerPoint::NegInf,
                hi: UpperPoint::PosInf,
            },
            IntType::OpenUnsigned => Self {
                lo: LowerPoint::Finite(FiniteInt::ZERO),
                hi: UpperPoint::PosInf,
            },
        }
    }

    /// Normalize `(start, end)` bounds into `[lo, hi]` clamped to `domain`, returning `None`
    /// if the resulting interval is empty.
    pub fn from_bounds(
        start: RangeBound<IntLit>,
        end: RangeBound<IntLit>,
        domain: Self,
    ) -> Option<Self> {
        let lo = match start {
            RangeBound::Unbounded => LowerPoint::NegInf,
            RangeBound::Inclusive(v) => LowerPoint::Finite(v.to_finite()),
            RangeBound::Exclusive(v) => LowerPoint::Finite(v.to_finite().add_one()),
        };
        let hi = match end {
            RangeBound::Unbounded => UpperPoint::PosInf,
            RangeBound::Inclusive(v) => UpperPoint::Finite(v.to_finite()),
            RangeBound::Exclusive(v) => UpperPoint::Finite(v.to_finite().sub_one()),
        };
        let clamped_lo = lo.max(domain.lo);
        let clamped_hi = hi.min(domain.hi);
        if is_non_empty_interval(clamped_lo, clamped_hi) {
            Some(Self {
                lo: clamped_lo,
                hi: clamped_hi,
            })
        } else {
            None
        }
    }

    /// Return the finite lower bound if bounded below.
    pub fn lo_finite(&self) -> Option<FiniteInt> {
        match self.lo {
            LowerPoint::NegInf => None,
            LowerPoint::Finite(v) => Some(v),
        }
    }

    /// Return the finite upper bound if bounded above.
    pub fn hi_finite(&self) -> Option<FiniteInt> {
        match self.hi {
            UpperPoint::Finite(v) => Some(v),
            UpperPoint::PosInf => None,
        }
    }

    /// Check whether `lit` lies inside `[lo, hi]`.
    pub fn contains(&self, lit: IntLit) -> bool {
        self.contains_finite(lit.to_finite())
    }

    /// Check whether `val` lies inside `[lo, hi]`.
    pub fn contains_finite(&self, val: FiniteInt) -> bool {
        let ge_lo = match self.lo {
            LowerPoint::NegInf => true,
            LowerPoint::Finite(v) => val >= v,
        };
        let le_hi = match self.hi {
            UpperPoint::Finite(v) => val <= v,
            UpperPoint::PosInf => true,
        };
        ge_lo && le_hi
    }

    /// Choose a canonical representative value inside this non-empty interval.
    pub fn representative(&self, prefer_signed: bool) -> IntLit {
        if self.contains_finite(FiniteInt::ZERO) {
            return FiniteInt::ZERO
                .to_int_lit(prefer_signed)
                .unwrap_or(IntLit::Signed(0));
        }
        match (self.lo, self.hi) {
            (LowerPoint::Finite(lo), _) => {
                lo.to_int_lit(prefer_signed).unwrap_or(IntLit::Signed(0))
            }
            (LowerPoint::NegInf, UpperPoint::Finite(hi)) => {
                hi.to_int_lit(prefer_signed).unwrap_or(IntLit::Signed(-1))
            }
            (LowerPoint::NegInf, UpperPoint::PosInf) => FiniteInt::ZERO
                .to_int_lit(prefer_signed)
                .unwrap_or(IntLit::Signed(0)),
        }
    }

    /// Partition `domain` into disjoint, sorted, gapless elementary intervals along all endpoints
    /// appearing in `intervals`.
    pub fn partition(domain: Self, intervals: &[Self]) -> Vec<Self> {
        let mut starts = BTreeSet::new();
        starts.insert(domain.lo);
        for iv in intervals {
            let clamped_lo = iv.lo.max(domain.lo);
            let clamped_hi = iv.hi.min(domain.hi);
            if !is_non_empty_interval(clamped_lo, clamped_hi) {
                continue;
            }
            starts.insert(clamped_lo);
            if let UpperPoint::Finite(hi_val) = clamped_hi
                && UpperPoint::Finite(hi_val) < domain.hi
            {
                starts.insert(LowerPoint::Finite(hi_val.add_one()));
            }
        }

        let ordered: Vec<LowerPoint> = starts.into_iter().collect();
        let mut out = Vec::with_capacity(ordered.len());
        for (idx, &start) in ordered.iter().enumerate() {
            let end = if idx + 1 < ordered.len() {
                match ordered[idx + 1] {
                    LowerPoint::Finite(next_lo) => UpperPoint::Finite(next_lo.sub_one()),
                    LowerPoint::NegInf => unreachable!("NegInf cannot follow another LowerPoint"),
                }
            } else {
                domain.hi
            };
            if is_non_empty_interval(start, end) {
                out.push(Self { lo: start, hi: end });
            }
        }
        out
    }

    /// Merge overlapping or adjacent [`IntInterval`]s.
    pub fn merge(intervals: &[Self]) -> Vec<Self> {
        if intervals.is_empty() {
            return Vec::new();
        }
        let mut sorted = intervals.to_vec();
        sorted.sort();
        let mut out: Vec<Self> = Vec::with_capacity(sorted.len());
        for iv in sorted {
            if let Some(last) = out.last_mut() {
                let touches = match (last.hi, iv.lo) {
                    (UpperPoint::PosInf, _) | (_, LowerPoint::NegInf) => true,
                    (UpperPoint::Finite(hi), LowerPoint::Finite(lo)) => hi.add_one() >= lo,
                };
                if touches {
                    if iv.hi > last.hi {
                        last.hi = iv.hi;
                    }
                    continue;
                }
            }
            out.push(iv);
        }
        out
    }

    /// Find the smallest integer inside `domain` NOT covered by `covered`.
    pub fn first_uncovered(domain: Self, covered: &[Self], prefer_signed: bool) -> Option<IntLit> {
        let merged = Self::merge(covered);
        let mut cursor = domain.lo;
        for iv in merged {
            if !is_non_empty_interval(cursor, domain.hi) {
                return None;
            }
            if iv.lo > cursor {
                return Some(
                    Self {
                        lo: cursor,
                        hi: domain.hi,
                    }
                    .representative(prefer_signed),
                );
            }
            match iv.hi {
                UpperPoint::PosInf => return None,
                UpperPoint::Finite(hi_val) => {
                    if UpperPoint::Finite(hi_val) >= domain.hi {
                        return None;
                    }
                    let next = LowerPoint::Finite(hi_val.add_one());
                    if next > cursor {
                        cursor = next;
                    }
                }
            }
        }
        if is_non_empty_interval(cursor, domain.hi) {
            Some(
                Self {
                    lo: cursor,
                    hi: domain.hi,
                }
                .representative(prefer_signed),
            )
        } else {
            None
        }
    }
}

fn is_non_empty_interval(lo: LowerPoint, hi: UpperPoint) -> bool {
    match (lo, hi) {
        (LowerPoint::NegInf, _) | (_, UpperPoint::PosInf) => true,
        (LowerPoint::Finite(a), UpperPoint::Finite(b)) => a <= b,
    }
}

impl fmt::Display for IntInterval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.lo, self.hi) {
            (LowerPoint::Finite(a), UpperPoint::Finite(b)) if a == b => {
                write!(f, "(int-point {a})")
            }
            (lo, hi) => {
                f.write_str("(int-range ")?;
                match lo {
                    LowerPoint::NegInf => f.write_str("-inf")?,
                    LowerPoint::Finite(a) => write!(f, "{a}")?,
                }
                f.write_str(" ")?;
                match hi {
                    UpperPoint::Finite(b) => write!(f, "{b}")?,
                    UpperPoint::PosInf => f.write_str("+inf")?,
                }
                f.write_str(")")
            }
        }
    }
}

/// Closed Unicode scalar interval `[lo, hi]` (always excluding surrogates `0xD800..=0xDFFF`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CharInterval {
    pub lo: char,
    pub hi: char,
}

impl CharInterval {
    /// The two valid Unicode scalar value bands.
    pub const fn unicode_domains() -> [Self; 2] {
        [
            Self {
                lo: '\u{0}',
                hi: '\u{D7FF}',
            },
            Self {
                lo: '\u{E000}',
                hi: '\u{10FFFF}',
            },
        ]
    }

    /// Normalize `(start, end)` character bounds into 0, 1, or 2 surrogate-free intervals.
    pub fn from_bounds(start: RangeBound<char>, end: RangeBound<char>) -> Vec<Self> {
        let raw_lo: u32 = match start {
            RangeBound::Unbounded => 0,
            RangeBound::Inclusive(c) => c as u32,
            RangeBound::Exclusive(c) => (c as u32).saturating_add(1),
        };
        let raw_hi: i64 = match end {
            RangeBound::Unbounded => 0x10FFFF,
            RangeBound::Inclusive(c) => c as i64,
            RangeBound::Exclusive(c) => (c as i64) - 1,
        };
        if (raw_lo as i64) > raw_hi {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(2);
        for dom in Self::unicode_domains() {
            let d_lo = dom.lo as u32;
            let d_hi = dom.hi as u32;
            let lo = raw_lo.max(d_lo);
            let hi = (raw_hi as u32).min(d_hi);
            if lo <= hi
                && let (Some(c_lo), Some(c_hi)) = (char::from_u32(lo), char::from_u32(hi))
            {
                out.push(Self { lo: c_lo, hi: c_hi });
            }
        }
        out
    }

    /// Check whether `ch` lies inside `[lo, hi]`.
    pub fn contains(&self, ch: char) -> bool {
        self.lo <= ch && ch <= self.hi
    }

    /// Partition both Unicode scalar bands along all endpoints appearing in `intervals`.
    pub fn partition_all(intervals: &[Self]) -> Vec<Self> {
        let mut out = Vec::new();
        for dom in Self::unicode_domains() {
            let d_lo = dom.lo as u32;
            let d_hi = dom.hi as u32;
            let mut starts = BTreeSet::new();
            starts.insert(d_lo);
            for iv in intervals {
                let lo = (iv.lo as u32).max(d_lo);
                let hi = (iv.hi as u32).min(d_hi);
                if lo <= hi {
                    starts.insert(lo);
                    if hi < d_hi {
                        starts.insert(hi + 1);
                    }
                }
            }
            let ordered: Vec<u32> = starts.into_iter().collect();
            for (idx, &start) in ordered.iter().enumerate() {
                let end = if idx + 1 < ordered.len() {
                    ordered[idx + 1] - 1
                } else {
                    d_hi
                };
                out.push(Self {
                    lo: char::from_u32(start).expect("valid Unicode scalar in domain"),
                    hi: char::from_u32(end).expect("valid Unicode scalar in domain"),
                });
            }
        }
        out
    }

    /// Find the first valid Unicode scalar value not covered by `covered`.
    pub fn first_uncovered(covered: &[Self]) -> Option<char> {
        let mut sorted = covered.to_vec();
        sorted.sort();
        for dom in Self::unicode_domains() {
            let mut cursor = dom.lo as u32;
            let d_hi = dom.hi as u32;
            for iv in &sorted {
                let lo = (iv.lo as u32).max(dom.lo as u32);
                let hi = (iv.hi as u32).min(d_hi);
                if lo > hi {
                    continue;
                }
                if lo > cursor {
                    return char::from_u32(cursor);
                }
                if hi >= d_hi {
                    cursor = d_hi + 1;
                    break;
                }
                if hi + 1 > cursor {
                    cursor = hi + 1;
                }
            }
            if cursor <= d_hi {
                return char::from_u32(cursor);
            }
        }
        None
    }
}

impl fmt::Display for CharInterval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.lo == self.hi {
            f.write_str("(char ")?;
            sexpr::write_quoted_char(f, self.lo)?;
            f.write_str(")")
        } else {
            f.write_str("(char-range ")?;
            sexpr::write_quoted_char(f, self.lo)?;
            f.write_str(" ")?;
            sexpr::write_quoted_char(f, self.hi)?;
            f.write_str(")")
        }
    }
}

/// Inclusive range bound for patterns.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RangeBound<T> {
    Unbounded,
    Inclusive(T),
    Exclusive(T),
}

impl<T: fmt::Display> fmt::Display for RangeBound<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unbounded => f.write_str("unbounded"),
            Self::Inclusive(v) => write!(f, "(inclusive {v})"),
            Self::Exclusive(v) => write!(f, "(exclusive {v})"),
        }
    }
}

/// Canonical IEEE-754 floating-point literal for pattern matrices and decision DAGs.
///
/// Signed zero (`-0.0`) is canonicalized to `+0.0` so IEEE-754 numeric equality (`-0.0 == +0.0`)
/// is preserved. All NaN bit patterns are canonicalized to quiet NaN (`FloatLit::NAN`), which
/// NEVER matches any float literal or float range pattern (only `_` / bare bindings).
#[derive(Clone, Copy, Debug)]
pub struct FloatLit {
    bits: u64,
}

impl FloatLit {
    /// Canonical quiet NaN.
    pub const NAN: Self = Self {
        bits: f64::NAN.to_bits(),
    };

    /// Negative infinity (`-inf`).
    pub const NEG_INFINITY: Self = Self {
        bits: f64::NEG_INFINITY.to_bits(),
    };

    /// Positive infinity (`+inf`).
    pub const INFINITY: Self = Self {
        bits: f64::INFINITY.to_bits(),
    };

    /// Canonical zero (`+0.0`).
    pub const ZERO: Self = Self {
        bits: 0.0f64.to_bits(),
    };

    /// Construct from an `f64`, canonicalizing `-0.0` to `+0.0` and any NaN to [`Self::NAN`].
    pub fn from_f64(value: f64) -> Self {
        if value.is_nan() {
            Self::NAN
        } else if value == 0.0 {
            Self::ZERO
        } else {
            Self {
                bits: value.to_bits(),
            }
        }
    }

    /// Return the underlying `f64` value.
    pub fn to_f64(self) -> f64 {
        f64::from_bits(self.bits)
    }

    /// Return canonical IEEE-754 `u64` bits.
    pub const fn to_bits(self) -> u64 {
        self.bits
    }

    /// Return `true` when this value is NaN.
    pub fn is_nan(self) -> bool {
        self.to_f64().is_nan()
    }
}

impl PartialEq for FloatLit {
    fn eq(&self, other: &Self) -> bool {
        self.bits == other.bits
    }
}

impl Eq for FloatLit {}

impl PartialOrd for FloatLit {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for FloatLit {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.to_f64().total_cmp(&other.to_f64())
    }
}

impl std::hash::Hash for FloatLit {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.bits.hash(state);
    }
}

impl fmt::Display for FloatLit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let v = self.to_f64();
        if v.is_nan() {
            f.write_str("(float nan)")
        } else if v == f64::INFINITY {
            f.write_str("(float +inf)")
        } else if v == f64::NEG_INFINITY {
            f.write_str("(float -inf)")
        } else {
            write!(f, "(float {v})")
        }
    }
}

/// Endpoint of a [`FloatInterval`] (always non-NaN).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FloatBound {
    pub value: FloatLit,
    pub inclusive: bool,
}

/// Non-empty ordered interval over non-NaN IEEE-754 floating-point values (`[-inf, +inf]`).
///
/// `NaN` is never contained in any [`FloatInterval`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FloatInterval {
    /// `None` represents `-inf` (inclusive).
    pub lo: Option<FloatBound>,
    /// `None` represents `+inf` (inclusive).
    pub hi: Option<FloatBound>,
}

impl FloatInterval {
    /// Exact singleton interval `[v, v]`, returning `None` if `v.is_nan()`.
    pub fn point(v: FloatLit) -> Option<Self> {
        if v.is_nan() {
            return None;
        }
        let b = FloatBound {
            value: v,
            inclusive: true,
        };
        Some(Self {
            lo: Some(b),
            hi: Some(b),
        })
    }

    /// Normalize `(start, end)` bounds into a non-empty [`FloatInterval`], returning `None`
    /// if either bound is `NaN` or the resulting interval is empty.
    pub fn from_bounds(start: RangeBound<FloatLit>, end: RangeBound<FloatLit>) -> Option<Self> {
        let lo = match start {
            RangeBound::Unbounded => None,
            RangeBound::Inclusive(v) => {
                if v.is_nan() {
                    return None;
                }
                Some(FloatBound {
                    value: v,
                    inclusive: true,
                })
            }
            RangeBound::Exclusive(v) => {
                if v.is_nan() || v == FloatLit::INFINITY {
                    return None;
                }
                Some(FloatBound {
                    value: v,
                    inclusive: false,
                })
            }
        };
        let hi = match end {
            RangeBound::Unbounded => None,
            RangeBound::Inclusive(v) => {
                if v.is_nan() {
                    return None;
                }
                Some(FloatBound {
                    value: v,
                    inclusive: true,
                })
            }
            RangeBound::Exclusive(v) => {
                if v.is_nan() || v == FloatLit::NEG_INFINITY {
                    return None;
                }
                Some(FloatBound {
                    value: v,
                    inclusive: false,
                })
            }
        };
        let iv = Self { lo, hi };
        let eff_lo = iv.lo_eff();
        let eff_hi = iv.hi_eff();
        if eff_lo.value > eff_hi.value {
            return None;
        }
        if eff_lo.value == eff_hi.value && (!eff_lo.inclusive || !eff_hi.inclusive) {
            return None;
        }
        Some(iv)
    }

    /// Effective lower bound (defaulting `None` to inclusive `-inf`).
    pub const fn lo_eff(self) -> FloatBound {
        match self.lo {
            Some(b) => b,
            None => FloatBound {
                value: FloatLit::NEG_INFINITY,
                inclusive: true,
            },
        }
    }

    /// Effective upper bound (defaulting `None` to inclusive `+inf`).
    pub const fn hi_eff(self) -> FloatBound {
        match self.hi {
            Some(b) => b,
            None => FloatBound {
                value: FloatLit::INFINITY,
                inclusive: true,
            },
        }
    }

    /// Return `true` iff non-NaN `v` lies inside this interval.
    pub fn contains(self, v: FloatLit) -> bool {
        if v.is_nan() {
            return false;
        }
        let lo = self.lo_eff();
        let hi = self.hi_eff();
        let ge_lo = if lo.inclusive {
            v >= lo.value
        } else {
            v > lo.value
        };
        let le_hi = if hi.inclusive {
            v <= hi.value
        } else {
            v < hi.value
        };
        ge_lo && le_hi
    }

    /// Return `true` iff `self` completely contains every value in `sub`.
    pub fn contains_interval(self, sub: Self) -> bool {
        let o_lo = self.lo_eff();
        let s_lo = sub.lo_eff();
        let lo_ok = o_lo.value < s_lo.value
            || (o_lo.value == s_lo.value && (o_lo.inclusive || !s_lo.inclusive));
        let o_hi = self.hi_eff();
        let s_hi = sub.hi_eff();
        let hi_ok = o_hi.value > s_hi.value
            || (o_hi.value == s_hi.value && (o_hi.inclusive || !s_hi.inclusive));
        lo_ok && hi_ok
    }

    /// Return `true` iff `self` and `other` share at least one non-NaN value.
    pub fn overlaps(self, other: Self) -> bool {
        let a_lo = self.lo_eff();
        let a_hi = self.hi_eff();
        let b_lo = other.lo_eff();
        let b_hi = other.hi_eff();
        if a_hi.value < b_lo.value
            || (a_hi.value == b_lo.value && (!a_hi.inclusive || !b_lo.inclusive))
        {
            return false;
        }
        if b_hi.value < a_lo.value
            || (b_hi.value == a_lo.value && (!b_hi.inclusive || !a_lo.inclusive))
        {
            return false;
        }
        true
    }

    /// Return `true` iff `self` and `next` are adjacent with no gap and no overlap.
    pub fn touches_adjacent(self, next: Self) -> bool {
        let l_hi = self.hi_eff();
        let r_lo = next.lo_eff();
        l_hi.value == r_lo.value && (l_hi.inclusive != r_lo.inclusive)
    }

    /// Partition the full ordered line `[-inf, +inf]` into disjoint, sorted elementary
    /// point and open intervals along every endpoint occurring in `intervals`.
    pub fn partition_all(intervals: &[Self]) -> Vec<Self> {
        let mut pts = BTreeSet::new();
        pts.insert(FloatLit::NEG_INFINITY);
        pts.insert(FloatLit::INFINITY);
        for iv in intervals {
            pts.insert(iv.lo_eff().value);
            pts.insert(iv.hi_eff().value);
        }
        let ordered: Vec<FloatLit> = pts.into_iter().collect();
        let mut out = Vec::with_capacity(ordered.len() * 2);
        for (idx, &p) in ordered.iter().enumerate() {
            out.push(Self {
                lo: Some(FloatBound {
                    value: p,
                    inclusive: true,
                }),
                hi: Some(FloatBound {
                    value: p,
                    inclusive: true,
                }),
            });
            if idx + 1 < ordered.len() {
                out.push(Self {
                    lo: Some(FloatBound {
                        value: p,
                        inclusive: false,
                    }),
                    hi: Some(FloatBound {
                        value: ordered[idx + 1],
                        inclusive: false,
                    }),
                });
            }
        }
        out
    }

    /// Choose a concrete representative float inside `self` if one exists in `f64`.
    pub fn representative(self) -> Option<FloatLit> {
        if self.contains(FloatLit::ZERO) {
            return Some(FloatLit::ZERO);
        }
        let lo = self.lo_eff();
        let hi = self.hi_eff();
        if lo.inclusive {
            return Some(lo.value);
        }
        if hi.inclusive {
            return Some(hi.value);
        }
        let a = lo.value.to_f64();
        let b = hi.value.to_f64();
        if a == f64::NEG_INFINITY && b == f64::INFINITY {
            return Some(FloatLit::ZERO);
        }
        if a == f64::NEG_INFINITY {
            return Some(FloatLit::from_f64(b - 1.0));
        }
        if b == f64::INFINITY {
            return Some(FloatLit::from_f64(a + 1.0));
        }
        let mid = a + (b - a) * 0.5;
        if mid > a && mid < b {
            Some(FloatLit::from_f64(mid))
        } else {
            None
        }
    }

    /// Find an uncovered non-NaN representative in `[-inf, +inf]` not covered by `covered`,
    /// preferring canonical finite values (`0.0`, `1.0`, `-1.0`, `0.5`) before infinities,
    /// or `FloatLit::NAN` if every ordered float is covered (`NaN` is never covered by intervals).
    pub fn first_uncovered_or_nan(covered: &[Self]) -> FloatLit {
        for cand in [0.0f64, 1.0, -1.0, 0.5, -0.5] {
            let lit = FloatLit::from_f64(cand);
            if !covered.iter().any(|c| c.contains(lit)) {
                return lit;
            }
        }
        let partition = Self::partition_all(covered);
        let mut fallback_inf: Option<FloatLit> = None;
        for piece in partition {
            if !covered.iter().any(|c| c.contains_interval(piece))
                && let Some(rep) = piece.representative()
            {
                if rep.to_f64().is_finite() {
                    return rep;
                }
                if fallback_inf.is_none() {
                    fallback_inf = Some(rep);
                }
            }
        }
        fallback_inf.unwrap_or(FloatLit::NAN)
    }
}

impl fmt::Display for FloatInterval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let lo = self.lo_eff();
        let hi = self.hi_eff();
        if lo.value == hi.value && lo.inclusive && hi.inclusive {
            write!(f, "(float-point {})", lo.value)
        } else {
            let lo_kind = if lo.inclusive { "inc" } else { "exc" };
            let hi_kind = if hi.inclusive { "inc" } else { "exc" };
            write!(
                f,
                "(float-range ({lo_kind} {}) ({hi_kind} {}))",
                lo.value, hi.value
            )
        }
    }
}

/// Floating-point type domain metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FloatType {
    F16,
    Bf16,
    F32,
    F64,
    Exact,
}

impl fmt::Display for FloatType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::F16 => f.write_str("f16"),
            Self::Bf16 => f.write_str("bf16"),
            Self::F32 => f.write_str("f32"),
            Self::F64 => f.write_str("f64"),
            Self::Exact => f.write_str("exact-float"),
        }
    }
}

/// Integer type domain metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IntType {
    SignedBits(u8),
    UnsignedBits(u8),
    OpenSigned,
    OpenUnsigned,
}

impl IntType {
    /// Whether this integer domain includes negative values.
    pub fn is_signed(self) -> bool {
        matches!(self, Self::SignedBits(_) | Self::OpenSigned)
    }
}

impl fmt::Display for IntType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SignedBits(bits) => write!(f, "(signed-bits {bits})"),
            Self::UnsignedBits(bits) => write!(f, "(unsigned-bits {bits})"),
            Self::OpenSigned => f.write_str("(open-signed-int)"),
            Self::OpenUnsigned => f.write_str("(open-unsigned-int)"),
        }
    }
}

/// Identifier of an error tag inside `!E T`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ErrorTag {
    // A producer with opaque, arena-local names can supply its row order.
    // The name remains part of identity even when two ordinals coincide.
    ordinal: usize,
    name: String,
}

impl ErrorTag {
    /// Construct an error tag in a row ordered by name.
    pub fn new(name: impl Into<String>) -> Self {
        Self::at_ordinal(0, name)
    }

    /// Use the same canonical row position in the domain and its patterns.
    pub fn at_ordinal(ordinal: usize, name: impl Into<String>) -> Self {
        Self {
            ordinal,
            name: name.into(),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

impl fmt::Display for ErrorTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        sexpr::write_quoted_str(f, self.name())
    }
}

/// Type/domain metadata for a native error row `!E T`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ErrorRowType {
    pub ok_type: Box<TypeDesc>,
    pub error_tags: BTreeMap<ErrorTag, TypeDesc>,
    pub is_open: bool,
}

impl fmt::Display for ErrorRowType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(error-row-type (open {}) (ok {}) (errors",
            self.is_open, self.ok_type
        )?;
        for (tag, payload) in &self.error_tags {
            write!(f, " ({tag} {payload})")?;
        }
        f.write_str("))")
    }
}

/// Identifier of an enum variant (named or discrete integer tag).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum VariantTag {
    Named(String),
    Discrete(i128),
}

impl VariantTag {
    /// Construct a named variant tag.
    pub fn named(name: impl Into<String>) -> Self {
        Self::Named(name.into())
    }

    /// Construct a discrete tag.
    pub fn discrete(code: i128) -> Self {
        Self::Discrete(code)
    }
}

impl fmt::Display for VariantTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Named(name) => {
                f.write_str("(named ")?;
                sexpr::write_quoted_str(f, name)?;
                f.write_str(")")
            }
            Self::Discrete(code) => write!(f, "(discrete {code})"),
        }
    }
}

/// Payload schema for a single enum variant.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum VariantPayloadType {
    Unit,
    Tuple(Vec<TypeDesc>),
    Record(BTreeMap<String, TypeDesc>),
}

impl fmt::Display for VariantPayloadType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unit => f.write_str("unit"),
            Self::Tuple(fields) => {
                f.write_str("(tuple")?;
                for ty in fields {
                    write!(f, " {ty}")?;
                }
                f.write_str(")")
            }
            Self::Record(fields) => {
                f.write_str("(record")?;
                for (name, ty) in fields {
                    f.write_str(" (")?;
                    sexpr::write_quoted_str(f, name)?;
                    write!(f, " {ty})")?;
                }
                f.write_str(")")
            }
        }
    }
}

/// Schema of a single enum variant, including optional discrete representation code.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VariantSchema {
    pub discrete_code: Option<i128>,
    pub payload: VariantPayloadType,
}

impl fmt::Display for VariantSchema {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(variant-schema")?;
        if let Some(code) = self.discrete_code {
            write!(f, " (code {code})")?;
        }
        write!(f, " (payload {}))", self.payload)
    }
}

/// Enum type universe metadata (closed or open).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EnumType {
    pub name: String,
    pub variants: BTreeMap<VariantTag, VariantSchema>,
    pub is_open: bool,
}

impl EnumType {
    /// Construct a closed enum with deterministic ordered variants.
    pub fn closed(name: impl Into<String>, variants: BTreeMap<VariantTag, VariantSchema>) -> Self {
        Self {
            name: name.into(),
            variants,
            is_open: false,
        }
    }

    /// Construct an open enum / discrete tag universe.
    pub fn open(name: impl Into<String>, variants: BTreeMap<VariantTag, VariantSchema>) -> Self {
        Self {
            name: name.into(),
            variants,
            is_open: true,
        }
    }
}

impl fmt::Display for EnumType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(enum-type ")?;
        sexpr::write_quoted_str(f, &self.name)?;
        write!(f, " (open {}) (variants", self.is_open)?;
        for (tag, schema) in &self.variants {
            write!(f, " ({tag} {schema})")?;
        }
        f.write_str("))")
    }
}

/// Scrutinee or sub-place domain descriptor used for exact specialization and exhaustiveness.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TypeDesc {
    Bool,
    Char,
    Int(IntType),
    Float(FloatType),
    Str,
    Symbol,
    Optional(Box<TypeDesc>),
    ErrorRow(ErrorRowType),
    Enum(EnumType),
    Tuple(Vec<TypeDesc>),
    Record(BTreeMap<String, TypeDesc>),
    List(Box<TypeDesc>),
    EndlessList(Box<TypeDesc>),
    BitVec(u32),
    Any,
}

impl fmt::Display for TypeDesc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bool => f.write_str("bool"),
            Self::Char => f.write_str("char"),
            Self::Int(it) => write!(f, "{it}"),
            Self::Float(ft) => write!(f, "(float-type {ft})"),
            Self::Str => f.write_str("str"),
            Self::Symbol => f.write_str("symbol"),
            Self::Optional(inner) => write!(f, "(optional {inner})"),
            Self::ErrorRow(row) => write!(f, "{row}"),
            Self::Enum(en) => write!(f, "{en}"),
            Self::Tuple(elems) => {
                f.write_str("(tuple")?;
                for ty in elems {
                    write!(f, " {ty}")?;
                }
                f.write_str(")")
            }
            Self::Record(fields) => {
                f.write_str("(record")?;
                for (name, ty) in fields {
                    f.write_str(" (")?;
                    sexpr::write_quoted_str(f, name)?;
                    write!(f, " {ty})")?;
                }
                f.write_str(")")
            }
            Self::List(elem) => write!(f, "(list {elem})"),
            Self::EndlessList(elem) => write!(f, "(endless-list {elem})"),
            Self::BitVec(width) => write!(f, "(bitvec {width})"),
            Self::Any => f.write_str("any"),
        }
    }
}

/// One segment inside a `BitVec<N>` pattern, ordered MSB-to-LSB.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BitSegmentPattern {
    /// Fixed literal bits (e.g. `0b101`, `0xAF`, `<comptime_expr>`).
    Fixed { width: u32, value: BitValue },
    /// Typed slice `(pattern : ty)` of exact bit width `width`.
    Typed {
        width: u32,
        ty: TypeDesc,
        pattern: Box<Pattern>,
    },
}

impl BitSegmentPattern {
    /// Construct a fixed-bit segment from an existing [`BitValue`].
    pub fn fixed(value: BitValue) -> Self {
        Self::Fixed {
            width: value.width(),
            value,
        }
    }

    /// Construct a fixed-bit segment from radix (`2`, `8`, `16`) digits.
    pub fn from_radix_str(radix: u32, digits: &str) -> Result<Self, crate::bitvec::BitVecError> {
        let value = BitValue::from_radix_str(radix, digits)?;
        Ok(Self::fixed(value))
    }

    /// Construct a typed unsigned integer segment `(pattern : u<width>)`.
    pub fn typed_u(bits: u8, pattern: Pattern) -> Self {
        Self::Typed {
            width: u32::from(bits),
            ty: TypeDesc::Int(IntType::UnsignedBits(bits)),
            pattern: Box::new(pattern),
        }
    }

    /// Construct a typed signed integer segment `(pattern : i<width>)`.
    pub fn typed_i(bits: u8, pattern: Pattern) -> Self {
        Self::Typed {
            width: u32::from(bits),
            ty: TypeDesc::Int(IntType::SignedBits(bits)),
            pattern: Box::new(pattern),
        }
    }

    /// Construct a typed `BitVec<width>` slice segment `(pattern : BitVec<width>)`.
    pub fn typed_bitvec(width: u32, pattern: Pattern) -> Self {
        Self::Typed {
            width,
            ty: TypeDesc::BitVec(width),
            pattern: Box::new(pattern),
        }
    }

    /// Construct a typed `bool` 1-bit slice segment `(pattern : bool)`.
    pub fn typed_bool(pattern: Pattern) -> Self {
        Self::Typed {
            width: 1,
            ty: TypeDesc::Bool,
            pattern: Box::new(pattern),
        }
    }

    /// Bit width consumed by this segment.
    pub fn width(&self) -> u32 {
        match self {
            Self::Fixed { width, .. } | Self::Typed { width, .. } => *width,
        }
    }
}

impl fmt::Display for BitSegmentPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fixed { width, value } => write!(f, "(fixed {width} {value})"),
            Self::Typed { width, ty, pattern } => {
                write!(f, "(typed {width} {ty} {pattern})")
            }
        }
    }
}

/// Bit-vector pattern `0b/0o/0x segment+` written MSB-to-LSB.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BitVecPattern {
    pub total_width: Option<u32>,
    pub segments: Vec<BitSegmentPattern>,
}

impl BitVecPattern {
    /// Create a bit-vector pattern from segments written MSB-to-LSB.
    pub fn new(segments: Vec<BitSegmentPattern>) -> Self {
        Self {
            total_width: None,
            segments,
        }
    }

    /// Create a bit-vector pattern asserting an explicit total width.
    pub fn with_width(total_width: u32, segments: Vec<BitSegmentPattern>) -> Self {
        Self {
            total_width: Some(total_width),
            segments,
        }
    }

    /// Sum of segment widths.
    pub fn computed_width(&self) -> u32 {
        self.segments.iter().map(BitSegmentPattern::width).sum()
    }
}

impl fmt::Display for BitVecPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(bitvec-pat")?;
        if let Some(w) = self.total_width {
            write!(f, " (width {w})")?;
        }
        for seg in &self.segments {
            write!(f, " {seg}")?;
        }
        f.write_str(")")
    }
}

/// Payload pattern for an enum variant.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum VariantPayloadPattern {
    Unit,
    Tuple(Vec<Pattern>),
    Record(BTreeMap<String, Pattern>),
}

impl fmt::Display for VariantPayloadPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unit => f.write_str("unit"),
            Self::Tuple(pats) => {
                f.write_str("(tuple")?;
                for pat in pats {
                    write!(f, " {pat}")?;
                }
                f.write_str(")")
            }
            Self::Record(fields) => {
                f.write_str("(record")?;
                for (name, pat) in fields {
                    f.write_str(" (")?;
                    sexpr::write_quoted_str(f, name)?;
                    write!(f, " {pat})")?;
                }
                f.write_str(")")
            }
        }
    }
}

/// Pattern AST node covering all Flurry runtime pattern matching constructs.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Pattern {
    /// Wildcard `_`.
    Wild,
    /// Binding `name` (`subpattern == Wild`) or `subpattern as name`.
    Bind {
        name: String,
        subpattern: Box<Pattern>,
    },
    /// Boolean literal.
    Bool(bool),
    /// Character literal.
    Char(char),
    /// Closed/half-open character range.
    CharRange {
        start: RangeBound<char>,
        end: RangeBound<char>,
    },
    /// Signed or unsigned integer literal.
    Int(IntLit),
    /// Closed/half-open integer range (`a..b`, `a..=b`, `a..`, `..b`, `..=b`).
    IntRange {
        start: RangeBound<IntLit>,
        end: RangeBound<IntLit>,
    },
    /// Floating-point literal (`-0.0 == +0.0`; `NaN` never matches).
    Float(FloatLit),
    /// Closed/half-open floating-point range (`NaN` never matches).
    FloatRange {
        start: RangeBound<FloatLit>,
        end: RangeBound<FloatLit>,
    },
    /// UTF-8 string literal (infinite domain).
    Str(String),
    /// Interned symbol literal (infinite domain).
    Symbol(String),
    /// Native optional `?T` absent branch (`null`).
    OptionalNull,
    /// Native optional `?T` present branch (`inner?`).
    OptionalPresent(Box<Pattern>),
    /// Native error row `!E T` success branch (`inner!`).
    ErrorOk(Box<Pattern>),
    /// Native error row `!E T` error branch (`error inner` or `error Tag(inner)`).
    ErrorErr {
        tag: Option<ErrorTag>,
        inner: Box<Pattern>,
    },
    /// Enum variant `.tag`, `.tag(p1, p2)`, or `.tag { f1: p1 }`.
    EnumVariant {
        tag: VariantTag,
        payload: VariantPayloadPattern,
    },
    /// Fixed-arity tuple pattern `(p0, p1, ...)`.
    Tuple(Vec<Pattern>),
    /// Record/struct field pattern `{ f0: p0, f1: p1 }` (omitted fields act as `_`).
    Record(BTreeMap<String, Pattern>),
    /// List/slice pattern `[p0, p1]` (`rest = None`) or `[p0, ...rest]` (`rest = Some(...)`).
    List {
        prefix: Vec<Pattern>,
        rest: Option<Box<Pattern>>,
    },
    /// `BitVec<N>` segmented pattern.
    BitVec(BitVecPattern),
    /// Active/predicate `case` pattern view call identified by canonical `id`.
    Case {
        id: u32,
        is_predicate: bool,
        payload_ty: Option<Box<TypeDesc>>,
        payload: Box<Pattern>,
    },
    /// Alternative `p1 or p2 or ...` pattern (branches must share identical binder sets).
    Or(Vec<Pattern>),
}

impl Pattern {
    /// Construct a bare binder `name` (`Bind { name, subpattern: Wild }`).
    pub fn var(name: impl Into<String>) -> Self {
        Self::Bind {
            name: name.into(),
            subpattern: Box::new(Self::Wild),
        }
    }

    /// Construct `subpattern as name`.
    pub fn bind_as(name: impl Into<String>, subpattern: Pattern) -> Self {
        Self::Bind {
            name: name.into(),
            subpattern: Box::new(subpattern),
        }
    }

    /// Construct a signed integer literal pattern.
    pub fn signed(value: i128) -> Self {
        Self::Int(IntLit::Signed(value))
    }

    /// Construct an unsigned integer literal pattern.
    pub fn unsigned(value: u128) -> Self {
        Self::Int(IntLit::Unsigned(value))
    }

    /// Construct a floating-point literal pattern.
    pub fn float(value: f64) -> Self {
        Self::Float(FloatLit::from_f64(value))
    }

    /// Construct a string literal pattern.
    pub fn str_lit(value: impl Into<String>) -> Self {
        Self::Str(value.into())
    }

    /// Construct a symbol literal pattern.
    pub fn symbol(name: impl Into<String>) -> Self {
        Self::Symbol(name.into())
    }

    /// Construct `?inner`.
    pub fn present(inner: Pattern) -> Self {
        Self::OptionalPresent(Box::new(inner))
    }

    /// Construct `inner!`.
    pub fn ok(inner: Pattern) -> Self {
        Self::ErrorOk(Box::new(inner))
    }

    /// Construct `error Tag(inner)`.
    pub fn err_tag(tag: impl Into<String>, inner: Pattern) -> Self {
        Self::ErrorErr {
            tag: Some(ErrorTag::new(tag)),
            inner: Box::new(inner),
        }
    }

    /// Construct `error inner` matching any error tag.
    pub fn err_any(inner: Pattern) -> Self {
        Self::ErrorErr {
            tag: None,
            inner: Box::new(inner),
        }
    }

    /// Construct a unit enum variant `.tag`.
    pub fn unit_variant(tag: VariantTag) -> Self {
        Self::EnumVariant {
            tag,
            payload: VariantPayloadPattern::Unit,
        }
    }

    /// Construct a tuple-payload enum variant `.tag(p0, p1, ...)`.
    pub fn tuple_variant(tag: VariantTag, fields: Vec<Pattern>) -> Self {
        Self::EnumVariant {
            tag,
            payload: VariantPayloadPattern::Tuple(fields),
        }
    }

    /// Construct a record-payload enum variant `.tag { k0: p0, ... }`.
    pub fn record_variant(tag: VariantTag, fields: BTreeMap<String, Pattern>) -> Self {
        Self::EnumVariant {
            tag,
            payload: VariantPayloadPattern::Record(fields),
        }
    }

    /// Validate structural binder rules (non-empty `Or`, consistent `Or` binder sets,
    /// no duplicate binders in conjunctive patterns) and return the exported binder names.
    pub fn validate_binders(&self) -> Result<BTreeSet<String>, CompileError> {
        let mut out = BTreeSet::new();
        self.collect_binders(&mut out)?;
        Ok(out)
    }

    fn collect_binders(&self, out: &mut BTreeSet<String>) -> Result<(), CompileError> {
        match self {
            Self::Wild
            | Self::Bool(_)
            | Self::Char(_)
            | Self::CharRange { .. }
            | Self::Int(_)
            | Self::IntRange { .. }
            | Self::Float(_)
            | Self::FloatRange { .. }
            | Self::Str(_)
            | Self::Symbol(_)
            | Self::OptionalNull => Ok(()),
            Self::Bind { name, subpattern } => {
                subpattern.collect_binders(out)?;
                if !out.insert(name.clone()) {
                    return Err(CompileError::DuplicateBinding { name: name.clone() });
                }
                Ok(())
            }
            Self::OptionalPresent(inner) | Self::ErrorOk(inner) => inner.collect_binders(out),
            Self::ErrorErr { inner, .. } => inner.collect_binders(out),
            Self::EnumVariant { payload, .. } => match payload {
                VariantPayloadPattern::Unit => Ok(()),
                VariantPayloadPattern::Tuple(pats) => {
                    for pat in pats {
                        pat.collect_binders(out)?;
                    }
                    Ok(())
                }
                VariantPayloadPattern::Record(fields) => {
                    for pat in fields.values() {
                        pat.collect_binders(out)?;
                    }
                    Ok(())
                }
            },
            Self::Tuple(pats) => {
                for pat in pats {
                    pat.collect_binders(out)?;
                }
                Ok(())
            }
            Self::Record(fields) => {
                for pat in fields.values() {
                    pat.collect_binders(out)?;
                }
                Ok(())
            }
            Self::List { prefix, rest } => {
                for pat in prefix {
                    pat.collect_binders(out)?;
                }
                if let Some(rest_pat) = rest {
                    rest_pat.collect_binders(out)?;
                }
                Ok(())
            }
            Self::BitVec(bv) => {
                for seg in &bv.segments {
                    if let BitSegmentPattern::Typed { pattern, .. } = seg {
                        pattern.collect_binders(out)?;
                    }
                }
                Ok(())
            }
            Self::Case { payload, .. } => payload.collect_binders(out),
            Self::Or(alts) => {
                if alts.is_empty() {
                    return Err(CompileError::EmptyOrPattern);
                }
                let expected = alts[0].validate_binders()?;
                for alt in &alts[1..] {
                    let found = alt.validate_binders()?;
                    if found != expected {
                        return Err(CompileError::InconsistentOrBindings { expected, found });
                    }
                }
                for name in expected {
                    if !out.insert(name.clone()) {
                        return Err(CompileError::DuplicateBinding { name });
                    }
                }
                Ok(())
            }
        }
    }

    /// Validate that this pattern is type-compatible with `ty`.
    pub fn validate_against_type(&self, ty: &TypeDesc) -> Result<(), CompileError> {
        match (self, ty) {
            (Self::Wild, _) => Ok(()),
            (Self::Bind { subpattern, .. }, _) => subpattern.validate_against_type(ty),
            (Self::Or(alts), _) => {
                for alt in alts {
                    alt.validate_against_type(ty)?;
                }
                Ok(())
            }
            (
                Self::Case {
                    is_predicate: true,
                    payload_ty,
                    payload,
                    ..
                },
                _,
            ) => {
                let expected = payload_ty
                    .as_deref()
                    .cloned()
                    .unwrap_or_else(|| TypeDesc::Tuple(Vec::new()));
                payload.validate_against_type(&expected)
            }
            (
                Self::Case {
                    is_predicate: false,
                    payload_ty,
                    payload,
                    ..
                },
                _,
            ) => {
                let expected = payload_ty.as_deref().unwrap_or(&TypeDesc::Any);
                payload.validate_against_type(expected)
            }
            (Self::Bool(_), TypeDesc::Bool) => Ok(()),
            (Self::Char(_) | Self::CharRange { .. }, TypeDesc::Char) => Ok(()),
            (Self::Int(_) | Self::IntRange { .. }, TypeDesc::Int(_)) => Ok(()),
            (Self::Float(_) | Self::FloatRange { .. }, TypeDesc::Float(_)) => Ok(()),
            (Self::Str(_), TypeDesc::Str) => Ok(()),
            (Self::Symbol(_), TypeDesc::Symbol) => Ok(()),
            (Self::OptionalNull, TypeDesc::Optional(_)) => Ok(()),
            (Self::OptionalPresent(inner), TypeDesc::Optional(inner_ty)) => {
                inner.validate_against_type(inner_ty)
            }
            (Self::ErrorOk(inner), TypeDesc::ErrorRow(row)) => {
                inner.validate_against_type(&row.ok_type)
            }
            (
                Self::ErrorErr {
                    tag: Some(t),
                    inner,
                },
                TypeDesc::ErrorRow(row),
            ) => {
                if let Some(payload_ty) = row.error_tags.get(t) {
                    inner.validate_against_type(payload_ty)
                } else if row.is_open {
                    inner.validate_against_type(&TypeDesc::Any)
                } else {
                    Err(CompileError::UnknownErrorTag { tag: t.clone() })
                }
            }
            (Self::ErrorErr { tag: None, inner }, TypeDesc::ErrorRow(row)) => {
                if row.error_tags.is_empty() && row.is_open {
                    inner.validate_against_type(&TypeDesc::Any)
                } else if !row.is_open && row.error_tags.len() == 1 {
                    let payload_ty = row.error_tags.values().next().expect("checked len == 1");
                    inner.validate_against_type(payload_ty)
                } else {
                    // For multi-tag or open error rows, an untagged `error inner` must match any tag payload.
                    for payload_ty in row.error_tags.values() {
                        inner.validate_against_type(payload_ty)?;
                    }
                    if row.is_open {
                        inner.validate_against_type(&TypeDesc::Any)?;
                    }
                    Ok(())
                }
            }
            (Self::EnumVariant { tag, payload }, TypeDesc::Enum(enum_ty)) => {
                if let Some(schema) = enum_ty.variants.get(tag) {
                    validate_variant_payload(payload, &schema.payload)
                } else if enum_ty.is_open {
                    validate_open_variant_payload(payload)
                } else {
                    Err(CompileError::UnknownVariant {
                        enum_name: enum_ty.name.clone(),
                        tag: tag.clone(),
                    })
                }
            }
            (Self::Tuple(pats), TypeDesc::Tuple(tys)) => {
                if pats.len() != tys.len() {
                    return Err(CompileError::TypeMismatch {
                        expected: format!("tuple of arity {}", tys.len()),
                        found: format!("tuple of arity {}", pats.len()),
                    });
                }
                for (p, t) in pats.iter().zip(tys.iter()) {
                    p.validate_against_type(t)?;
                }
                Ok(())
            }
            (Self::Record(pat_fields), TypeDesc::Record(ty_fields)) => {
                for (name, pat) in pat_fields {
                    let Some(field_ty) = ty_fields.get(name) else {
                        return Err(CompileError::UnknownField {
                            field: name.clone(),
                        });
                    };
                    pat.validate_against_type(field_ty)?;
                }
                Ok(())
            }
            (Self::List { prefix, rest }, TypeDesc::List(elem_ty)) => {
                for pat in prefix {
                    pat.validate_against_type(elem_ty)?;
                }
                if let Some(rest_pat) = rest {
                    rest_pat.validate_against_type(ty)?;
                }
                Ok(())
            }
            (
                Self::List {
                    prefix,
                    rest: Some(rest_pat),
                },
                TypeDesc::EndlessList(elem_ty),
            ) => {
                for pat in prefix {
                    pat.validate_against_type(elem_ty)?;
                }
                rest_pat.validate_against_type(ty)?;
                Ok(())
            }
            (Self::List { rest: None, .. }, TypeDesc::EndlessList(_)) => {
                Err(CompileError::TypeMismatch {
                    expected: "endless list pattern with trailing rest".to_string(),
                    found: "fixed-length list pattern".to_string(),
                })
            }
            (Self::BitVec(bv), TypeDesc::BitVec(width)) => {
                let sum = bv.computed_width();
                if sum != *width {
                    return Err(CompileError::InvalidBitVecWidth {
                        expected: *width,
                        found: sum,
                    });
                }
                if let Some(declared) = bv.total_width
                    && declared != *width
                {
                    return Err(CompileError::InvalidBitVecWidth {
                        expected: *width,
                        found: declared,
                    });
                }
                for seg in &bv.segments {
                    if let BitSegmentPattern::Typed {
                        width: seg_w,
                        ty: seg_ty,
                        pattern,
                    } = seg
                    {
                        let valid_width = match seg_ty {
                            TypeDesc::BitVec(w) => *w == *seg_w,
                            TypeDesc::Bool => *seg_w == 1,
                            TypeDesc::Int(IntType::UnsignedBits(w))
                            | TypeDesc::Int(IntType::SignedBits(w)) => u32::from(*w) == *seg_w,
                            _ => false,
                        };
                        if !valid_width {
                            return Err(CompileError::TypeMismatch {
                                expected: format!("bit-slice type of width {seg_w}"),
                                found: seg_ty.to_string(),
                            });
                        }
                        pattern.validate_against_type(seg_ty)?;
                    }
                }
                Ok(())
            }
            (other, expected_ty) => Err(CompileError::TypeMismatch {
                expected: expected_ty.to_string(),
                found: other.to_string(),
            }),
        }
    }
}

fn validate_variant_payload(
    pat: &VariantPayloadPattern,
    ty: &VariantPayloadType,
) -> Result<(), CompileError> {
    match (pat, ty) {
        (VariantPayloadPattern::Unit, VariantPayloadType::Unit) => Ok(()),
        (VariantPayloadPattern::Tuple(ps), VariantPayloadType::Tuple(ts)) => {
            if ps.len() != ts.len() {
                return Err(CompileError::TypeMismatch {
                    expected: format!("variant tuple payload of arity {}", ts.len()),
                    found: format!("variant tuple payload of arity {}", ps.len()),
                });
            }
            for (p, t) in ps.iter().zip(ts.iter()) {
                p.validate_against_type(t)?;
            }
            Ok(())
        }
        (VariantPayloadPattern::Record(p_fields), VariantPayloadType::Record(t_fields)) => {
            for (name, p) in p_fields {
                let Some(t) = t_fields.get(name) else {
                    return Err(CompileError::UnknownField {
                        field: name.clone(),
                    });
                };
                p.validate_against_type(t)?;
            }
            Ok(())
        }
        _ => Err(CompileError::TypeMismatch {
            expected: ty.to_string(),
            found: pat.to_string(),
        }),
    }
}

fn validate_open_variant_payload(pat: &VariantPayloadPattern) -> Result<(), CompileError> {
    match pat {
        VariantPayloadPattern::Unit => Ok(()),
        VariantPayloadPattern::Tuple(ps) => {
            for p in ps {
                p.validate_against_type(&TypeDesc::Any)?;
            }
            Ok(())
        }
        VariantPayloadPattern::Record(fields) => {
            for p in fields.values() {
                p.validate_against_type(&TypeDesc::Any)?;
            }
            Ok(())
        }
    }
}

impl fmt::Display for Pattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Wild => f.write_str("_"),
            Self::Bind { name, subpattern } => {
                f.write_str("(bind ")?;
                sexpr::write_quoted_str(f, name)?;
                write!(f, " {subpattern})")
            }
            Self::Bool(b) => write!(f, "(bool {b})"),
            Self::Char(c) => {
                f.write_str("(char ")?;
                sexpr::write_quoted_char(f, *c)?;
                f.write_str(")")
            }
            Self::CharRange { start, end } => {
                f.write_str("(char-range ")?;
                write_char_bound(f, *start)?;
                f.write_str(" ")?;
                write_char_bound(f, *end)?;
                f.write_str(")")
            }
            Self::Int(lit) => write!(f, "{lit}"),
            Self::IntRange { start, end } => write!(f, "(int-range {start} {end})"),
            Self::Float(lit) => write!(f, "{lit}"),
            Self::FloatRange { start, end } => write!(f, "(float-range {start} {end})"),
            Self::Str(s) => {
                f.write_str("(str ")?;
                sexpr::write_quoted_str(f, s)?;
                f.write_str(")")
            }
            Self::Symbol(s) => {
                f.write_str("(symbol ")?;
                sexpr::write_quoted_str(f, s)?;
                f.write_str(")")
            }
            Self::OptionalNull => f.write_str("(null)"),
            Self::OptionalPresent(inner) => write!(f, "(present {inner})"),
            Self::ErrorOk(inner) => write!(f, "(ok {inner})"),
            Self::ErrorErr { tag, inner } => match tag {
                Some(t) => write!(f, "(err {t} {inner})"),
                None => write!(f, "(err-any {inner})"),
            },
            Self::EnumVariant { tag, payload } => write!(f, "(variant {tag} {payload})"),
            Self::Tuple(pats) => {
                f.write_str("(tuple")?;
                for pat in pats {
                    write!(f, " {pat}")?;
                }
                f.write_str(")")
            }
            Self::Record(fields) => {
                f.write_str("(record")?;
                for (name, pat) in fields {
                    f.write_str(" (")?;
                    sexpr::write_quoted_str(f, name)?;
                    write!(f, " {pat})")?;
                }
                f.write_str(")")
            }
            Self::List { prefix, rest } => {
                f.write_str("(list (prefix")?;
                for pat in prefix {
                    write!(f, " {pat}")?;
                }
                f.write_str(")")?;
                if let Some(rest_pat) = rest {
                    write!(f, " (rest {rest_pat})")?;
                }
                f.write_str(")")
            }
            Self::BitVec(bv) => write!(f, "{bv}"),
            Self::Case {
                id,
                is_predicate,
                payload_ty,
                payload,
            } => match payload_ty {
                Some(ty) => write!(f, "(case {id} {is_predicate} {ty} {payload})"),
                None => write!(f, "(case {id} {is_predicate} _ {payload})"),
            },
            Self::Or(alts) => {
                f.write_str("(or")?;
                for alt in alts {
                    write!(f, " {alt}")?;
                }
                f.write_str(")")
            }
        }
    }
}

fn write_char_bound(f: &mut fmt::Formatter<'_>, bound: RangeBound<char>) -> fmt::Result {
    match bound {
        RangeBound::Unbounded => f.write_str("unbounded"),
        RangeBound::Inclusive(c) => {
            f.write_str("(inclusive ")?;
            sexpr::write_quoted_char(f, c)?;
            f.write_str(")")
        }
        RangeBound::Exclusive(c) => {
            f.write_str("(exclusive ")?;
            sexpr::write_quoted_char(f, c)?;
            f.write_str(")")
        }
    }
}

/// Single arm in a pattern match matrix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchArm {
    pub arm_index: usize,
    pub pattern: Pattern,
    pub has_guard: bool,
    pub bindings: BTreeSet<String>,
}

impl MatchArm {
    /// Construct an unguarded match arm, extracting binder names automatically.
    pub fn unguarded(arm_index: usize, pattern: Pattern) -> Result<Self, CompileError> {
        let bindings = pattern.validate_binders()?;
        Ok(Self {
            arm_index,
            pattern,
            has_guard: false,
            bindings,
        })
    }

    /// Construct a guarded match arm, extracting binder names automatically.
    pub fn guarded(arm_index: usize, pattern: Pattern) -> Result<Self, CompileError> {
        let bindings = pattern.validate_binders()?;
        Ok(Self {
            arm_index,
            pattern,
            has_guard: true,
            bindings,
        })
    }

    /// Construct a match arm with explicit guard flag and validated binder set.
    pub fn new(arm_index: usize, pattern: Pattern, has_guard: bool) -> Result<Self, CompileError> {
        let bindings = pattern.validate_binders()?;
        Ok(Self {
            arm_index,
            pattern,
            has_guard,
            bindings,
        })
    }
}

impl fmt::Display for MatchArm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(arm (index {}) (guard {}) (bindings",
            self.arm_index, self.has_guard
        )?;
        for name in &self.bindings {
            f.write_str(" ")?;
            sexpr::write_quoted_str(f, name)?;
        }
        write!(f, ") (pattern {}))", self.pattern)
    }
}

/// Top-level pattern-match compilation input matrix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatternMatrix {
    pub scrutinee_type: TypeDesc,
    pub arms: Vec<MatchArm>,
}

impl PatternMatrix {
    /// Create a validated pattern matrix for `scrutinee_type`.
    pub fn new(scrutinee_type: TypeDesc, arms: Vec<MatchArm>) -> Result<Self, CompileError> {
        let matrix = Self {
            scrutinee_type,
            arms,
        };
        matrix.validate()?;
        Ok(matrix)
    }

    /// Validate binders and type-compatibility across all arms.
    pub fn validate(&self) -> Result<(), CompileError> {
        for arm in &self.arms {
            let computed = arm.pattern.validate_binders()?;
            if computed != arm.bindings {
                return Err(CompileError::InconsistentOrBindings {
                    expected: arm.bindings.clone(),
                    found: computed,
                });
            }
            arm.pattern.validate_against_type(&self.scrutinee_type)?;
        }
        Ok(())
    }
}

impl fmt::Display for PatternMatrix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(pattern-matrix (type {}) (arms", self.scrutinee_type)?;
        for arm in &self.arms {
            write!(f, " {arm}")?;
        }
        f.write_str("))")
    }
}

/// Compilation budget bounding specialization steps and allocated DAG nodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompileBudget {
    pub max_steps: usize,
    pub max_nodes: usize,
    pub max_witnesses: usize,
}

impl Default for CompileBudget {
    fn default() -> Self {
        Self {
            max_steps: 100_000,
            max_nodes: 50_000,
            max_witnesses: 32,
        }
    }
}

impl fmt::Display for CompileBudget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(budget (max-steps {}) (max-nodes {}) (max-witnesses {}))",
            self.max_steps, self.max_nodes, self.max_witnesses
        )
    }
}

/// Errors returned during pattern validation or decision-DAG compilation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompileError {
    /// Compilation step or node budget exceeded before completing the DAG.
    BudgetExceeded {
        steps_used: usize,
        nodes_created: usize,
        budget: CompileBudget,
    },
    /// `or` pattern branches export inconsistent binder sets.
    InconsistentOrBindings {
        expected: BTreeSet<String>,
        found: BTreeSet<String>,
    },
    /// `or` pattern contained zero alternatives.
    EmptyOrPattern,
    /// Same binder appeared more than once inside one conjunctive pattern branch.
    DuplicateBinding { name: String },
    /// `BitVec<N>` segment widths did not match expected `N`.
    InvalidBitVecWidth { expected: u32, found: u32 },
    /// Pattern does not match the column's `TypeDesc`.
    TypeMismatch { expected: String, found: String },
    /// Record or variant record pattern referenced an unknown field name.
    UnknownField { field: String },
    /// Enum pattern referenced a variant absent from a closed enum universe.
    UnknownVariant { enum_name: String, tag: VariantTag },
    /// Error pattern referenced an error tag absent from a closed error row.
    UnknownErrorTag { tag: ErrorTag },
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BudgetExceeded {
                steps_used,
                nodes_created,
                budget,
            } => write!(
                f,
                "(compile-error budget-exceeded (steps {steps_used}) (nodes {nodes_created}) {budget})"
            ),
            Self::InconsistentOrBindings { expected, found } => {
                f.write_str("(compile-error inconsistent-or-bindings (expected")?;
                for name in expected {
                    f.write_str(" ")?;
                    sexpr::write_quoted_str(f, name)?;
                }
                f.write_str(") (found")?;
                for name in found {
                    f.write_str(" ")?;
                    sexpr::write_quoted_str(f, name)?;
                }
                f.write_str("))")
            }
            Self::EmptyOrPattern => f.write_str("(compile-error empty-or-pattern)"),
            Self::DuplicateBinding { name } => {
                f.write_str("(compile-error duplicate-binding ")?;
                sexpr::write_quoted_str(f, name)?;
                f.write_str(")")
            }
            Self::InvalidBitVecWidth { expected, found } => write!(
                f,
                "(compile-error invalid-bitvec-width (expected {expected}) (found {found}))"
            ),
            Self::TypeMismatch { expected, found } => {
                f.write_str("(compile-error type-mismatch (expected ")?;
                sexpr::write_quoted_str(f, expected)?;
                f.write_str(") (found ")?;
                sexpr::write_quoted_str(f, found)?;
                f.write_str("))")
            }
            Self::UnknownField { field } => {
                f.write_str("(compile-error unknown-field ")?;
                sexpr::write_quoted_str(f, field)?;
                f.write_str(")")
            }
            Self::UnknownVariant { enum_name, tag } => {
                f.write_str("(compile-error unknown-variant ")?;
                sexpr::write_quoted_str(f, enum_name)?;
                write!(f, " {tag})")
            }
            Self::UnknownErrorTag { tag } => write!(f, "(compile-error unknown-error-tag {tag})"),
        }
    }
}

impl CompileError {
    /// Returns `true` when pattern compilation aborted because the step or DAG-node budget was
    /// exhausted before exhaustiveness/reachability/disjointness could be decided.
    pub fn is_budget_exceeded(&self) -> bool {
        matches!(self, Self::BudgetExceeded { .. })
    }

    /// Format a human-readable compiler diagnostic message describing this pattern-compilation
    /// error (distinct from [`fmt::Display`], which emits the canonical S-expression form).
    pub fn diagnostic_message(&self) -> String {
        match self {
            Self::BudgetExceeded {
                steps_used,
                nodes_created,
                budget,
            } => format!(
                "pattern compilation budget exceeded (steps {steps_used}/{}, nodes {nodes_created}/{}); \
                 cannot verify exhaustiveness or reachability — simplify or split the nested match patterns",
                budget.max_steps, budget.max_nodes
            ),
            Self::InconsistentOrBindings { expected, found } => format!(
                "inconsistent bindings across `or` pattern alternatives (expected {:?}, found {:?})",
                expected, found
            ),
            Self::EmptyOrPattern => "empty `or` pattern has no alternatives".to_string(),
            Self::DuplicateBinding { name } => {
                format!("duplicate pattern binding `{name}` in the same pattern branch")
            }
            Self::InvalidBitVecWidth { expected, found } => format!(
                "BitVec pattern width mismatch: expected {expected} bits, found {found} bits"
            ),
            Self::TypeMismatch { expected, found } => {
                format!("pattern type mismatch: expected {expected}, found {found}")
            }
            Self::UnknownField { field } => {
                format!("unknown field `{field}` in struct or variant record pattern")
            }
            Self::UnknownVariant { enum_name, tag } => {
                format!("unknown variant `{tag}` for enum `{enum_name}`")
            }
            Self::UnknownErrorTag { tag } => {
                format!("unknown error tag `{tag}` in closed error row")
            }
        }
    }
}

impl std::error::Error for CompileError {}
