//! A14 `BvUnsignedLe(a, b, w)` and A15 `BvSignedLe(a, b, w)` bit-vector order predicates
//! (`docs/type/propositional-constraints/atoms.md`).
//!
//! Enforces:
//! - Positive width (`width > 0`; `width == 0` is `IllFormed`).
//! - Strict separation of `(width, signed)` domains: signed and unsigned comparisons
//!   and different bit widths NEVER interact.
//! - Exact unsigned (`0..=2^w-1`) and two's-complement signed (`-2^(w-1)..=2^(w-1)-1`)
//!   constant evaluation, extremal bounds, transitivity, antisymmetry, strict cycle
//!   detection, and interval bound propagation across EUF equivalence classes.
use super::*;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// A14 `BvUnsignedLe(left, right, width)`: unsigned `left <=_u right` at bit-width `width`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BvUnsignedLeQuery {
    pub left: Term,
    pub right: Term,
    pub width: u32,
}

/// A15 `BvSignedLe(left, right, width)`: two's-complement signed `left <=_s right` at bit-width `width`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BvSignedLeQuery {
    pub left: Term,
    pub right: Term,
    pub width: u32,
}

impl BvUnsignedLeQuery {
    pub fn validate(&self, scope: &[Vec<Sort>]) -> Result<(), String> {
        validate_operands(&self.left, &self.right, self.width, false, scope)
    }
}

impl BvSignedLeQuery {
    pub fn validate(&self, scope: &[Vec<Sort>]) -> Result<(), String> {
        validate_operands(&self.left, &self.right, self.width, true, scope)
    }
}

impl fmt::Display for BvUnsignedLeQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(bv-unsigned-le {} {} {})",
            self.width, self.left, self.right
        )
    }
}

impl fmt::Display for BvSignedLeQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(bv-signed-le {} {} {})",
            self.width, self.left, self.right
        )
    }
}

fn validate_operands(
    left: &Term,
    right: &Term,
    width: u32,
    signed: bool,
    scope: &[Vec<Sort>],
) -> Result<(), String> {
    if width == 0 {
        return Err("bit-vector comparison requires positive width (> 0)".into());
    }
    let kind = if signed { "BvSignedLe" } else { "BvUnsignedLe" };
    for term in [left, right] {
        if term.sort() == Sort::Type {
            return Err(format!(
                "{kind} requires bit-vector or integer value terms, not Type"
            ));
        }
        term.check_scope(scope)
            .map_err(|e| format!("invalid {kind} operand: {e:?}"))?;
        match term {
            Term::BitVec(bv) => {
                if bv.width() != width as usize {
                    return Err(format!(
                        "{kind} operand width {} does not match comparison width {width}",
                        bv.width()
                    ));
                }
            }
            Term::Integer(n) => {
                let fits = if width <= 128 {
                    if signed {
                        n.to_signed(width).is_ok()
                    } else {
                        n.to_unsigned(width).is_ok()
                    }
                } else if signed {
                    n.bit_len() < width as usize
                } else {
                    !n.is_negative() && n.bit_len() <= width as usize
                };
                if !fits {
                    return Err(format!(
                        "{kind} integer constant does not fit {width}-bit {} range",
                        if signed { "signed" } else { "unsigned" }
                    ));
                }
            }
            Term::Rigid { .. }
            | Term::Bound { .. }
            | Term::Hole { .. }
            | Term::ComptimeCall(_)
            | Term::NormalForm { .. }
            | Term::Runtime(_)
            | Term::RuntimeField { .. }
            | Term::Value { .. } => {}
            _ => {
                return Err(format!(
                    "{kind} operand is not a bit-vector or integer value term"
                ));
            }
        }
    }
    Ok(())
}

/// Canonical fixed-width bit-vector value (little-endian 32-bit words, zero-padded high bits).
#[derive(Clone, Debug, PartialEq, Eq)]
struct BvValue {
    width: u32,
    words: Vec<u32>,
}

const MAX_BOUND_PROPAGATION_WIDTH: u32 = 4096;

impl BvValue {
    fn word_count(width: u32) -> usize {
        (width as usize).div_ceil(32)
    }

    fn top_mask(width: u32) -> u32 {
        let rem = width % 32;
        if rem == 0 {
            u32::MAX
        } else {
            (1u32 << rem) - 1
        }
    }

    fn mask_top(&mut self) {
        if let Some(last) = self.words.last_mut() {
            *last &= Self::top_mask(self.width);
        }
    }

    fn from_term(term: &Term, width: u32, signed: bool) -> Option<Self> {
        match term {
            Term::BitVec(bv) if bv.width() == width as usize => Some(Self {
                width,
                words: bv.words().to_vec(),
            }),
            Term::Integer(n) if width <= 128 => {
                let raw: u128 = if signed {
                    n.to_signed(width).ok()? as u128
                } else {
                    n.to_unsigned(width).ok()?
                };
                let wc = Self::word_count(width);
                let mut words = Vec::with_capacity(wc);
                for i in 0..wc {
                    words.push((raw >> (i * 32)) as u32);
                }
                let mut value = Self { width, words };
                value.mask_top();
                Some(value)
            }
            _ => None,
        }
    }

    fn min_value(width: u32, signed: bool) -> Self {
        let wc = Self::word_count(width);
        let mut words = vec![0u32; wc];
        if signed {
            let sign_bit = (width - 1) as usize;
            words[sign_bit / 32] = 1u32 << (sign_bit % 32);
        }
        Self { width, words }
    }

    fn max_value(width: u32, signed: bool) -> Self {
        let wc = Self::word_count(width);
        let words = vec![u32::MAX; wc];
        let mut value = Self { width, words };
        value.mask_top();
        if signed {
            let sign_bit = (width - 1) as usize;
            value.words[sign_bit / 32] &= !(1u32 << (sign_bit % 32));
        }
        value
    }

    fn sign_bit(&self) -> bool {
        let bit = (self.width - 1) as usize;
        ((self.words[bit / 32] >> (bit % 32)) & 1) != 0
    }

    fn cmp_unsigned(&self, other: &Self) -> Ordering {
        debug_assert_eq!(self.width, other.width);
        for (&a, &b) in self.words.iter().zip(&other.words).rev() {
            match a.cmp(&b) {
                Ordering::Equal => continue,
                non_eq => return non_eq,
            }
        }
        Ordering::Equal
    }

    fn cmp_signed(&self, other: &Self) -> Ordering {
        debug_assert_eq!(self.width, other.width);
        match (self.sign_bit(), other.sign_bit()) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            _ => self.cmp_unsigned(other),
        }
    }

    fn cmp_in(&self, other: &Self, signed: bool) -> Ordering {
        if signed {
            self.cmp_signed(other)
        } else {
            self.cmp_unsigned(other)
        }
    }

    fn is_min(&self, signed: bool) -> bool {
        if !signed {
            return self.words.iter().all(|&w| w == 0);
        }
        let sign_bit = (self.width - 1) as usize;
        let sign_word = sign_bit / 32;
        let sign_mask = 1u32 << (sign_bit % 32);
        self.words.iter().enumerate().all(|(i, &w)| {
            if i == sign_word {
                w == sign_mask
            } else {
                w == 0
            }
        })
    }

    fn is_max(&self, signed: bool) -> bool {
        let top_word = self.words.len() - 1;
        let top_mask = Self::top_mask(self.width);
        let expected_top = if signed {
            let sign_bit = (self.width - 1) as usize % 32;
            top_mask & !(1u32 << sign_bit)
        } else {
            top_mask
        };
        self.words.iter().enumerate().all(|(i, &w)| {
            if i == top_word {
                w == expected_top
            } else {
                w == u32::MAX
            }
        })
    }

    fn checked_add_one(&self, signed: bool) -> Option<Self> {
        if self.is_max(signed) {
            return None;
        }
        let mut next = self.clone();
        let mut carry = 1u64;
        for w in &mut next.words {
            let sum = u64::from(*w) + carry;
            *w = sum as u32;
            carry = sum >> 32;
            if carry == 0 {
                break;
            }
        }
        next.mask_top();
        Some(next)
    }

    fn checked_sub_one(&self, signed: bool) -> Option<Self> {
        if self.is_min(signed) {
            return None;
        }
        let mut next = self.clone();
        let mut borrow = 1u64;
        for w in &mut next.words {
            let cur = u64::from(*w);
            if cur >= borrow {
                *w = (cur - borrow) as u32;
                break;
            } else {
                *w = (cur + (1u64 << 32) - borrow) as u32;
                borrow = 1;
            }
        }
        next.mask_top();
        Some(next)
    }
}

/// Evaluate concrete bit-vector comparison for model validation.
pub(crate) fn eval_model(left: &Term, right: &Term, width: u32, signed: bool) -> Option<bool> {
    if width == 0 {
        return None;
    }
    if left == right && BvValue::from_term(left, width, signed).is_some() {
        return Some(true);
    }
    if let (Some(a), Some(b)) = (
        BvValue::from_term(left, width, signed),
        BvValue::from_term(right, width, signed),
    ) {
        return Some(a.cmp_in(&b, signed) != Ordering::Greater);
    }
    // Check extremal bounds even when only one operand is concrete:
    if let Some(a) = BvValue::from_term(left, width, signed)
        && a.is_min(signed)
    {
        return Some(true);
    }
    if let Some(b) = BvValue::from_term(right, width, signed)
        && b.is_max(signed)
    {
        return Some(true);
    }
    None
}

impl Search<'_> {
    /// Check consistency of all assigned A14 (`BvUnsignedLe`) and A15 (`BvSignedLe`) atoms.
    /// Groups constraints strictly by `(width, signed)` so different widths and signednesses
    /// are NEVER mixed.
    pub(super) fn check_bitvec_atoms(
        &mut self,
        classes: &Classes,
        assignment: &[Option<bool>],
    ) -> Result<bool, UnknownReason> {
        // Group directed order constraints by `(width, signed)`.
        // Each edge `(u, v, strict)`:
        // - `strict == false` encodes `u <= v`
        // - `strict == true` encodes `u < v` (which comes from `!(v <= u)`)
        let mut groups: BTreeMap<(u32, bool), Vec<(usize, usize, bool)>> = BTreeMap::new();
        for (atom, value) in self.atoms.iter().zip(assignment) {
            let Some(truth) = *value else { continue };
            let (left, right, width, signed) = match atom {
                Atom::BvUnsignedLe(q) => (&q.left, &q.right, q.width, false),
                Atom::BvSignedLe(q) => (&q.left, &q.right, q.width, true),
                _ => continue,
            };
            self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
            let l = classes.root(self.terms.ids[left]);
            let r = classes.root(self.terms.ids[right]);
            let edge = if truth {
                (l, r, false) // l <= r
            } else {
                (r, l, true) // !(l <= r)  <=>  r < l
            };
            groups.entry((width, signed)).or_default().push(edge);
        }

        for ((width, signed), mut edges) in groups {
            if !self.check_bitvec_group(width, signed, &mut edges, classes)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn check_bitvec_group(
        &mut self,
        width: u32,
        signed: bool,
        edges: &mut Vec<(usize, usize, bool)>,
        classes: &Classes,
    ) -> Result<bool, UnknownReason> {
        let mut nodes = BTreeSet::new();
        for &(u, v, strict) in edges.iter() {
            if strict && u == v {
                return Ok(false); // x < x is impossible (reflexivity)
            }
            nodes.insert(u);
            nodes.insert(v);
        }

        // Resolve concrete constant values for each participating EUF root.
        let mut constants: BTreeMap<usize, BvValue> = BTreeMap::new();
        for &root in &nodes {
            for member_id in classes.ordered_members(root, &mut self.steps)? {
                self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                if let Some(val) = BvValue::from_term(&self.terms.nodes[member_id], width, signed) {
                    if let Some(existing) = constants.get(&root) {
                        if existing != &val {
                            return Ok(false);
                        }
                    } else {
                        constants.insert(root, val);
                    }
                }
            }
        }

        // Add ordering edges between all known concrete constants in this (width, signed) domain.
        let const_roots: Vec<usize> = constants.keys().copied().collect();
        for i in 0..const_roots.len() {
            let u = const_roots[i];
            for &v in &const_roots[i + 1..] {
                self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                match constants[&u].cmp_in(&constants[&v], signed) {
                    Ordering::Less => edges.push((u, v, true)),
                    Ordering::Greater => edges.push((v, u, true)),
                    Ordering::Equal => {
                        edges.push((u, v, false));
                        edges.push((v, u, false));
                    }
                }
            }
        }

        // 1. Check for any cycle containing at least one strict edge (`u < v` and `v <=* u`).
        let mut adj: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for &(u, v, _) in edges.iter() {
            adj.entry(u).or_default().push(v);
        }
        for &(u, v, strict) in edges.iter() {
            if !strict {
                continue;
            }
            // If v can reach u via (<= | <) edges, then u < v <=* u -> contradiction!
            if can_reach(v, u, &adj, &mut self.steps)? {
                return Ok(false);
            }
        }

        // 2. Exact interval bound propagation (`lo[u]..=hi[u]`) within `[MIN, MAX]` for bounded widths.
        if width <= MAX_BOUND_PROPAGATION_WIDTH {
            let min_val = BvValue::min_value(width, signed);
            let max_val = BvValue::max_value(width, signed);
            let mut lo: BTreeMap<usize, BvValue> = BTreeMap::new();
            let mut hi: BTreeMap<usize, BvValue> = BTreeMap::new();
            for &node in &nodes {
                self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                if let Some(c) = constants.get(&node) {
                    lo.insert(node, c.clone());
                    hi.insert(node, c.clone());
                } else {
                    lo.insert(node, min_val.clone());
                    hi.insert(node, max_val.clone());
                }
            }
            // Relax bounds up to `nodes.len() + 1` passes (Bellman-Ford over finite lattice).
            let max_iters = nodes.len().saturating_add(1);
            for _ in 0..max_iters {
                let mut changed = false;
                for &(u, v, strict) in edges.iter() {
                    self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                    // u <= v (or u < v) => lo[v] >= lo[u] (+ 1 if strict)
                    let req_lo = if strict {
                        let Some(next) = lo[&u].checked_add_one(signed) else {
                            return Ok(false); // lo[u] == MAX so u < v is impossible
                        };
                        next
                    } else {
                        lo[&u].clone()
                    };
                    if req_lo.cmp_in(&lo[&v], signed) == Ordering::Greater {
                        if req_lo.cmp_in(&hi[&v], signed) == Ordering::Greater {
                            return Ok(false);
                        }
                        lo.insert(v, req_lo);
                        changed = true;
                    }
                    // u <= v (or u < v) => hi[u] <= hi[v] (- 1 if strict)
                    let req_hi = if strict {
                        let Some(prev) = hi[&v].checked_sub_one(signed) else {
                            return Ok(false); // hi[v] == MIN so u < v is impossible
                        };
                        prev
                    } else {
                        hi[&v].clone()
                    };
                    if req_hi.cmp_in(&hi[&u], signed) == Ordering::Less {
                        if lo[&u].cmp_in(&req_hi, signed) == Ordering::Greater {
                            return Ok(false);
                        }
                        hi.insert(u, req_hi);
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
            // Final consistency check across all nodes.
            for &node in &nodes {
                if lo[&node].cmp_in(&hi[&node], signed) == Ordering::Greater {
                    return Ok(false);
                }
            }
        }

        Ok(true)
    }
}

fn can_reach(
    start: usize,
    target: usize,
    adj: &BTreeMap<usize, Vec<usize>>,
    steps: &mut usize,
) -> Result<bool, UnknownReason> {
    let mut stack = vec![start];
    let mut visited = BTreeSet::new();
    while let Some(node) = stack.pop() {
        *steps = steps.checked_sub(1).ok_or(UnknownReason::BudgetExhausted)?;
        if node == target {
            return Ok(true);
        }
        if !visited.insert(node) {
            continue;
        }
        if let Some(nexts) = adj.get(&node) {
            stack.extend(nexts.iter().copied());
        }
    }
    Ok(false)
}
