//! Linear integer difference logic, modular congruence (CRT), `BitVec(W)` width
//! constraints, and fixed-width unsigned/signed bit-vector order reasoning.
//!
//! Invariants:
//! - `i128` is an implementation capacity, NEVER a source wrap-around rule: any arithmetic
//!   overflow surfaces as `IntegerStatus::Overflow` -> `QueryOutcome::Unknown`.
//! - Bit-vector `(width, signed)` domains are strictly partitioned: signed and unsigned
//!   comparisons or differing bit widths NEVER interact.
//! - Implied equalities (`x <= y ∧ y <= x`) propagate back to the E-graph for Nelson-Oppen
//!   theory combination.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use rustc_hash::FxHashMap;
use semantic_pool::{BigIntData, Primitive, SemanticPool, TermData, TermId};
use smallvec::SmallVec;

use crate::congruence::{EGraph, ENodeKey, NodeId};
use crate::formula::{Budget, CmpOp, QueryOutcome};

/// Result of checking integer + bit-vector constraints against the current E-graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IntegerStatus {
    /// All integer and bit-vector constraints are consistent; includes newly implied
    /// `NodeId` equalities (e.g. `x <= y ∧ y <= x => x == y`) for EUF propagation.
    Consistent {
        implied_unions: Vec<(NodeId, NodeId)>,
    },
    /// Provable contradiction (negative cycle, contradictory constants/bounds, CRT clash).
    Conflict,
    /// Arithmetic range (`i128`) or invalid domain prerequisite (e.g. `modulus <= 0`, `width == 0`).
    Unknown,
}

/// Active integer/bit-vector constraints collected from the current CDCL trail.
#[derive(Default)]
pub struct IntegerConstraints {
    /// `(op, left_node, right_node)` where `op` already reflects literal polarity.
    pub cmps: Vec<(CmpOp, NodeId, NodeId)>,
    /// `(node, remainder, modulus, truth)`.
    pub congruences: Vec<(NodeId, i128, i128, bool)>,
    /// `(left_node, right_node, truth)` for `BitVecWidthEq(left, right)`.
    pub bv_width_eqs: Vec<(NodeId, NodeId, bool)>,
    /// `(width, signed, left_node, right_node, truth)` for `BvUnsignedLe` / `BvSignedLe`.
    pub bv_les: Vec<(u32, bool, NodeId, NodeId, bool)>,
}

/// Convert `BigIntData` to `i128` without silent wrapping.
pub fn bigint_to_i128(n: &BigIntData) -> Option<i128> {
    let mut trimmed_len = n.limbs.len();
    while trimmed_len > 0 && n.limbs[trimmed_len - 1] == 0 {
        trimmed_len -= 1;
    }
    if trimmed_len == 0 {
        return Some(0);
    }
    if trimmed_len > 4 {
        return None;
    }
    let mut mag: u128 = 0;
    for (i, &limb) in n.limbs[..trimmed_len].iter().enumerate() {
        mag |= (limb as u128) << (i * 32);
    }
    if !n.negative {
        i128::try_from(mag).ok()
    } else if mag == (1u128 << 127) {
        Some(i128::MIN)
    } else {
        i128::try_from(mag).ok().map(|v| -v)
    }
}

/// Extract an integer constant from any member in `node`'s E-graph equivalence class.
fn class_int_const(pool: &SemanticPool, egraph: &EGraph, node: NodeId) -> Option<Result<i128, ()>> {
    for member in egraph.class_members(node) {
        if let ENodeKey::Type(tr) = egraph.node(member).key {
            if let TermData::ValInt(big) = pool.view(tr.core) {
                return Some(bigint_to_i128(&big).ok_or(()));
            }
        }
    }
    None
}

/// Extract a bit-vector width constant (or integer constant) from a class for `BitVecWidthEq`.
fn class_bv_width_const(
    pool: &SemanticPool,
    egraph: &EGraph,
    node: NodeId,
) -> Option<Result<i128, ()>> {
    for member in egraph.class_members(node) {
        if let ENodeKey::Type(tr) = egraph.node(member).key {
            match pool.view(tr.core) {
                TermData::Primitive(Primitive::BitVec(w)) => return Some(Ok(w as i128)),
                TermData::ValBitVec(bv) => return Some(Ok(bv.width as i128)),
                TermData::ValInt(big) => return Some(bigint_to_i128(&big).ok_or(())),
                _ => {}
            }
        }
    }
    None
}

/// Solve all active integer difference, congruence, `BitVecWidthEq`, and fixed-width
/// bit-vector order constraints.
pub fn check_integer_and_bitvec(
    pool: &SemanticPool,
    egraph: &EGraph,
    constraints: &IntegerConstraints,
    budget: &mut Budget,
) -> Result<IntegerStatus, QueryOutcome> {
    // 1. Validate modular congruences (`modulus <= 0` is ill-formed -> Unknown).
    for &(_, _, modulus, _) in &constraints.congruences {
        if modulus <= 0 {
            return Ok(IntegerStatus::Unknown);
        }
    }
    // 2. Validate bit-vector comparison widths (`width == 0` is ill-formed -> Unknown).
    for &(width, _, _, _, _) in &constraints.bv_les {
        if width == 0 {
            return Ok(IntegerStatus::Unknown);
        }
    }

    // 3. Solve integer difference logic + BitVecWidthEq.
    let mut implied_unions = Vec::new();
    match solve_difference_logic(pool, egraph, constraints, &mut implied_unions, budget)? {
        DiffResult::Consistent => {}
        DiffResult::Conflict => return Ok(IntegerStatus::Conflict),
        DiffResult::Unknown => return Ok(IntegerStatus::Unknown),
    }

    // 4. Solve fixed-width bit-vector unsigned/signed inequalities (partitioned by `(width, signed)`).
    match solve_bitvec_orders(pool, egraph, constraints, &mut implied_unions, budget)? {
        DiffResult::Consistent => {}
        DiffResult::Conflict => return Ok(IntegerStatus::Conflict),
        DiffResult::Unknown => return Ok(IntegerStatus::Unknown),
    }

    Ok(IntegerStatus::Consistent { implied_unions })
}

enum DiffResult {
    Consistent,
    Conflict,
    Unknown,
}

/// Vertex key in the difference graph:
/// - `0` is the zero constant vertex.
/// - `Var(root)` represents integer value of class `root`.
/// - `BvWidth(root)` represents bit-width of class `root` (distinct from integer value unless `BitVec`/`ValInt`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum DiffVar {
    Int(NodeId),
    BvWidth(NodeId),
}

fn solve_difference_logic(
    pool: &SemanticPool,
    egraph: &EGraph,
    constraints: &IntegerConstraints,
    implied_unions: &mut Vec<(NodeId, NodeId)>,
    budget: &mut Budget,
) -> Result<DiffResult, QueryOutcome> {
    if constraints.cmps.is_empty()
        && constraints.congruences.is_empty()
        && constraints.bv_width_eqs.is_empty()
    {
        return Ok(DiffResult::Consistent);
    }

    let mut var_to_idx: FxHashMap<DiffVar, usize> = FxHashMap::default();
    let mut idx_to_var: Vec<DiffVar> = Vec::new();
    // Directed edges `(from, to, weight)` encoding `val(to) - val(from) <= weight`,
    // i.e. `val(to) <= val(from) + weight`.
    let mut edges: Vec<(usize, usize, i128)> = Vec::new();
    let mut neq_pairs: Vec<(usize, usize)> = Vec::new();
    let mut constant_pinned: FxHashMap<usize, i128> = FxHashMap::default();

    let get_int_var = |node: NodeId,
                       var_to_idx: &mut FxHashMap<DiffVar, usize>,
                       idx_to_var: &mut Vec<DiffVar>,
                       edges: &mut Vec<(usize, usize, i128)>,
                       constant_pinned: &mut FxHashMap<usize, i128>|
     -> Result<usize, DiffResult> {
        let root = egraph.find(node);
        let key = DiffVar::Int(root);
        if let Some(&idx) = var_to_idx.get(&key) {
            return Ok(idx);
        }
        let idx = idx_to_var.len() + 1; // 0 is zero constant
        idx_to_var.push(key);
        var_to_idx.insert(key, idx);
        if let Some(c_res) = class_int_const(pool, egraph, root) {
            let c = c_res.map_err(|()| DiffResult::Unknown)?;
            let neg_c = c.checked_neg().ok_or(DiffResult::Unknown)?;
            edges.push((0, idx, c)); // x <= c
            edges.push((idx, 0, neg_c)); // -x <= -c  => x >= c
            constant_pinned.insert(idx, c);
        }
        Ok(idx)
    };

    let get_bv_width_var = |node: NodeId,
                            var_to_idx: &mut FxHashMap<DiffVar, usize>,
                            idx_to_var: &mut Vec<DiffVar>,
                            edges: &mut Vec<(usize, usize, i128)>,
                            constant_pinned: &mut FxHashMap<usize, i128>|
     -> Result<usize, DiffResult> {
        let root = egraph.find(node);
        // If `root` is already an integer variable (not a BitVec type), share its DiffVar::Int
        // so `BitVecWidthEq(BitVec(8), W)` connects directly with `W < 16`!
        let is_bv_term = egraph.class_members(root).iter().any(|&m| {
            matches!(
                egraph.node(m).key,
                ENodeKey::Type(tr) if matches!(pool.view(tr.core), TermData::Primitive(Primitive::BitVec(_)) | TermData::ValBitVec(_))
            )
        });
        let key = if is_bv_term {
            DiffVar::BvWidth(root)
        } else {
            DiffVar::Int(root)
        };
        if let Some(&idx) = var_to_idx.get(&key) {
            return Ok(idx);
        }
        let idx = idx_to_var.len() + 1;
        idx_to_var.push(key);
        var_to_idx.insert(key, idx);
        if let Some(c_res) = class_bv_width_const(pool, egraph, root) {
            let c = c_res.map_err(|()| DiffResult::Unknown)?;
            let neg_c = c.checked_neg().ok_or(DiffResult::Unknown)?;
            edges.push((0, idx, c));
            edges.push((idx, 0, neg_c));
            constant_pinned.insert(idx, c);
        }
        Ok(idx)
    };

    // Add edges from `IntCmp`.
    for &(op, lhs, rhs) in &constraints.cmps {
        budget.tick()?;
        let a = match get_int_var(
            lhs,
            &mut var_to_idx,
            &mut idx_to_var,
            &mut edges,
            &mut constant_pinned,
        ) {
            Ok(v) => v,
            Err(res) => return Ok(res),
        };
        let b = match get_int_var(
            rhs,
            &mut var_to_idx,
            &mut idx_to_var,
            &mut edges,
            &mut constant_pinned,
        ) {
            Ok(v) => v,
            Err(res) => return Ok(res),
        };
        match op {
            CmpOp::Le => edges.push((b, a, 0)),  // a <= b
            CmpOp::Lt => edges.push((b, a, -1)), // a <= b - 1
            CmpOp::Ge => edges.push((a, b, 0)),  // b <= a
            CmpOp::Gt => edges.push((a, b, -1)), // b <= a - 1
            CmpOp::Eq => {
                edges.push((b, a, 0));
                edges.push((a, b, 0));
            }
            CmpOp::Ne => {
                if a == b {
                    return Ok(DiffResult::Conflict);
                }
                neq_pairs.push((a, b));
            }
        }
    }

    // Add edges from `BitVecWidthEq`.
    for &(lhs, rhs, truth) in &constraints.bv_width_eqs {
        budget.tick()?;
        let a = match get_bv_width_var(
            lhs,
            &mut var_to_idx,
            &mut idx_to_var,
            &mut edges,
            &mut constant_pinned,
        ) {
            Ok(v) => v,
            Err(res) => return Ok(res),
        };
        let b = match get_bv_width_var(
            rhs,
            &mut var_to_idx,
            &mut idx_to_var,
            &mut edges,
            &mut constant_pinned,
        ) {
            Ok(v) => v,
            Err(res) => return Ok(res),
        };
        if truth {
            edges.push((b, a, 0));
            edges.push((a, b, 0));
        } else {
            if a == b {
                return Ok(DiffResult::Conflict);
            }
            neq_pairs.push((a, b));
        }
    }

    // Ensure congruence variables are registered.
    let mut cong_items: Vec<(usize, i128, i128, bool)> =
        Vec::with_capacity(constraints.congruences.len());
    for &(node, rem, modulus, truth) in &constraints.congruences {
        budget.tick()?;
        let v = match get_int_var(
            node,
            &mut var_to_idx,
            &mut idx_to_var,
            &mut edges,
            &mut constant_pinned,
        ) {
            Ok(v) => v,
            Err(res) => return Ok(res),
        };
        cong_items.push((v, rem.rem_euclid(modulus), modulus, truth));
    }

    let num_verts = idx_to_var.len() + 1;

    // 1. Bellman-Ford negative cycle detection (from virtual super-source: all dists = 0).
    let mut dist = vec![0i128; num_verts];
    for round in 0..num_verts {
        let mut changed = false;
        for &(u, v, w) in &edges {
            budget.tick()?;
            let Some(cand) = dist[u].checked_add(w) else {
                return Ok(DiffResult::Unknown);
            };
            if cand < dist[v] {
                dist[v] = cand;
                changed = true;
                if round + 1 == num_verts {
                    return Ok(DiffResult::Conflict);
                }
            }
        }
        if !changed {
            break;
        }
    }

    // 2. Compute exact all-pairs shortest paths (for small graphs <= 64 vertices) or
    //    source-specific shortest paths to check tight equalities, disequalities, and bounds.
    let mut adj: Vec<Vec<(usize, i128)>> = vec![Vec::new(); num_verts];
    for &(u, v, w) in &edges {
        adj[u].push((v, w));
    }

    let sp_from =
        |src: usize, budget: &mut Budget| -> Result<Option<Vec<Option<i128>>>, QueryOutcome> {
            let mut d: Vec<Option<i128>> = vec![None; num_verts];
            d[src] = Some(0);
            for _ in 0..num_verts {
                let mut changed = false;
                for u in 0..num_verts {
                    let Some(du) = d[u] else { continue };
                    for &(v, w) in &adj[u] {
                        budget.tick()?;
                        let Some(cand) = du.checked_add(w) else {
                            return Ok(None);
                        };
                        if d[v].is_none_or(|cur| cand < cur) {
                            d[v] = Some(cand);
                            changed = true;
                        }
                    }
                }
                if !changed {
                    break;
                }
            }
            Ok(Some(d))
        };

    // Check `a != b`: if `a <= b` (`dist(b -> a) <= 0`) AND `b <= a` (`dist(a -> b) <= 0`), conflict!
    let mut sp_cache: FxHashMap<usize, Vec<Option<i128>>> = FxHashMap::default();
    let get_sp = |src: usize,
                  cache: &mut FxHashMap<usize, Vec<Option<i128>>>,
                  budget: &mut Budget|
     -> Result<Option<Vec<Option<i128>>>, QueryOutcome> {
        if let Some(cached) = cache.get(&src) {
            return Ok(Some(cached.clone()));
        }
        let Some(d) = sp_from(src, budget)? else {
            return Ok(None);
        };
        cache.insert(src, d.clone());
        Ok(Some(d))
    };

    for &(a, b) in &neq_pairs {
        let Some(da) = get_sp(a, &mut sp_cache, budget)? else {
            return Ok(DiffResult::Unknown);
        };
        let Some(db) = get_sp(b, &mut sp_cache, budget)? else {
            return Ok(DiffResult::Unknown);
        };
        let a_le_b = db[a].is_some_and(|w| w <= 0);
        let b_le_a = da[b].is_some_and(|w| w <= 0);
        if a_le_b && b_le_a {
            return Ok(DiffResult::Conflict);
        }
    }

    // Check implied equalities between `DiffVar::Int` pairs for Nelson-Oppen propagation back to EUF!
    // (When `x <= y` and `y <= x`, `x == y` in integer theory, so notify EUF if they are in different classes.)
    if num_verts <= 64 {
        for i in 1..num_verts {
            let DiffVar::Int(ni) = idx_to_var[i - 1] else {
                continue;
            };
            let Some(di) = get_sp(i, &mut sp_cache, budget)? else {
                return Ok(DiffResult::Unknown);
            };
            for j in (i + 1)..num_verts {
                let DiffVar::Int(nj) = idx_to_var[j - 1] else {
                    continue;
                };
                if egraph.same_class(ni, nj) {
                    continue;
                }
                let j_le_i = di[j].is_some_and(|w| w <= 0);
                if !j_le_i {
                    continue;
                }
                let Some(dj) = get_sp(j, &mut sp_cache, budget)? else {
                    return Ok(DiffResult::Unknown);
                };
                let i_le_j = dj[i].is_some_and(|w| w <= 0);
                if i_le_j {
                    implied_unions.push((ni, nj));
                }
            }
        }
    }

    // 3. Check modular congruences against CRT compatibility & tight interval bounds `[lo, hi]`.
    if !cong_items.is_empty() {
        let Some(d0) = get_sp(0, &mut sp_cache, budget)? else {
            return Ok(DiffResult::Unknown);
        };
        let mut by_var: BTreeMap<usize, Vec<(i128, i128, bool)>> = BTreeMap::new();
        for (v, rem, modulus, truth) in cong_items {
            by_var.entry(v).or_default().push((rem, modulus, truth));
        }

        for (v, reqs) in by_var {
            budget.tick()?;
            // If `v` is pinned to a constant, evaluate directly.
            let upper = d0[v];
            let lower = {
                let Some(dv) = get_sp(v, &mut sp_cache, budget)? else {
                    return Ok(DiffResult::Unknown);
                };
                match dv[0] {
                    Some(w) => match w.checked_neg() {
                        Some(lo) => Some(lo),
                        None => return Ok(DiffResult::Unknown),
                    },
                    None => None,
                }
            };

            if let (Some(lo), Some(hi)) = (lower, upper) {
                if lo > hi {
                    return Ok(DiffResult::Conflict);
                }
                // If the interval is small enough (<= 4096), exhaustively check if any integer
                // in `[lo, hi]` satisfies all positive & negative congruences!
                if let Some(span) = hi.checked_sub(lo) {
                    if span <= 4096 {
                        let mut found = false;
                        for val in lo..=hi {
                            budget.tick()?;
                            let ok = reqs
                                .iter()
                                .all(|&(rem, m, truth)| (val.rem_euclid(m) == rem) == truth);
                            if ok {
                                found = true;
                                break;
                            }
                        }
                        if !found {
                            return Ok(DiffResult::Conflict);
                        }
                        continue;
                    }
                }
            }

            // General pairwise CRT compatibility on positive congruences + conflict with negative congruences.
            let mut combined: Option<(i128, i128)> = None;
            for &(rem, m, truth) in &reqs {
                if !truth {
                    continue;
                }
                if let Some((r0, m0)) = combined {
                    match crt_merge(r0, m0, rem, m) {
                        CrtMerge::Ok(r_new, m_new) => combined = Some((r_new, m_new)),
                        CrtMerge::Conflict => return Ok(DiffResult::Conflict),
                        CrtMerge::Overflow => return Ok(DiffResult::Unknown),
                    }
                } else {
                    combined = Some((rem, m));
                }
            }
            if let Some((r0, m0)) = combined {
                // Check negative congruences subsumed by `(r0, m0)`.
                for &(rem, m, truth) in &reqs {
                    if truth {
                        continue;
                    }
                    if m0 % m == 0 && r0.rem_euclid(m) == rem {
                        return Ok(DiffResult::Conflict);
                    }
                }
                // Check interval `[lo, hi]` contains at least one value `≡ r0 (mod m0)`.
                if let (Some(lo), Some(hi)) = (lower, upper) {
                    let Some(rem_diff) = r0.checked_sub(lo.rem_euclid(m0)) else {
                        return Ok(DiffResult::Unknown);
                    };
                    let offset = rem_diff.rem_euclid(m0);
                    let Some(first) = lo.checked_add(offset) else {
                        return Ok(DiffResult::Unknown);
                    };
                    if first > hi {
                        return Ok(DiffResult::Conflict);
                    }
                }
            } else {
                // Only negative congruences: check if they cover all residues modulo LCM (e.g. x != 0 mod 2 and x != 1 mod 2).
                let mut lcm: i128 = 1;
                let mut overflow = false;
                for &(_, m, truth) in &reqs {
                    if truth {
                        continue;
                    }
                    let g = gcd_i128(lcm, m);
                    match (lcm / g).checked_mul(m) {
                        Some(next) if next <= 4096 => lcm = next,
                        _ => {
                            overflow = true;
                            break;
                        }
                    }
                }
                if !overflow {
                    let mut any_allowed = false;
                    for r in 0..lcm {
                        budget.tick()?;
                        if reqs.iter().all(|&(rem, m, _)| r.rem_euclid(m) != rem) {
                            any_allowed = true;
                            break;
                        }
                    }
                    if !any_allowed {
                        return Ok(DiffResult::Conflict);
                    }
                }
            }
        }
    }

    Ok(DiffResult::Consistent)
}

enum CrtMerge {
    Ok(i128, i128),
    Conflict,
    Overflow,
}

fn gcd_i128(mut a: i128, mut b: i128) -> i128 {
    a = a.abs();
    b = b.abs();
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

fn ext_gcd_i128(a: i128, b: i128) -> (i128, i128, i128) {
    if b == 0 {
        return (a, 1, 0);
    }
    let (g, x1, y1) = ext_gcd_i128(b, a % b);
    let q = a / b;
    (g, y1, x1.saturating_sub(q.saturating_mul(y1)))
}

fn crt_merge(r1: i128, m1: i128, r2: i128, m2: i128) -> CrtMerge {
    let (g, x, _) = ext_gcd_i128(m1, m2);
    let Some(diff) = r2.checked_sub(r1) else {
        return CrtMerge::Overflow;
    };
    if diff.rem_euclid(g) != 0 {
        return CrtMerge::Conflict;
    }
    let m2_g = m2 / g;
    let Some(lcm) = (m1 / g).checked_mul(m2) else {
        return CrtMerge::Overflow;
    };
    let Some(k_num) = (diff / g).checked_mul(x) else {
        return CrtMerge::Overflow;
    };
    let k = k_num.rem_euclid(m2_g);
    let Some(step) = m1.checked_mul(k) else {
        return CrtMerge::Overflow;
    };
    let Some(r) = r1.checked_add(step) else {
        return CrtMerge::Overflow;
    };
    CrtMerge::Ok(r.rem_euclid(lcm), lcm)
}

// ── Fixed-Width Bit-Vector Order Solver (`BvUnsignedLe` / `BvSignedLe`) ──────

#[derive(Clone, Debug, PartialEq, Eq)]
struct BvVal {
    width: u32,
    words: SmallVec<[u32; 4]>,
}

impl BvVal {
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

    fn from_term(pool: &SemanticPool, term: TermId, width: u32, signed: bool) -> Option<Self> {
        match pool.view(term) {
            TermData::ValBitVec(bv) if bv.width == width => {
                let mut words = SmallVec::from_slice(&bv.words);
                let wc = Self::word_count(width);
                words.resize(wc, 0);
                if let Some(last) = words.last_mut() {
                    *last &= Self::top_mask(width);
                }
                Some(Self { width, words })
            }
            TermData::ValInt(big) if width <= 128 => {
                let val = bigint_to_i128(&big)?;
                let raw: u128 = if signed {
                    let min_s = if width == 128 {
                        i128::MIN
                    } else {
                        -(1i128 << (width - 1))
                    };
                    let max_s = if width == 128 {
                        i128::MAX
                    } else {
                        (1i128 << (width - 1)) - 1
                    };
                    if val < min_s || val > max_s {
                        return None;
                    }
                    val as u128
                } else {
                    if val < 0 {
                        return None;
                    }
                    let u = val as u128;
                    if width < 128 && u >= (1u128 << width) {
                        return None;
                    }
                    u
                };
                let wc = Self::word_count(width);
                let mut words = SmallVec::with_capacity(wc);
                for i in 0..wc {
                    words.push((raw >> (i * 32)) as u32);
                }
                if let Some(last) = words.last_mut() {
                    *last &= Self::top_mask(width);
                }
                Some(Self { width, words })
            }
            _ => None,
        }
    }

    fn min_val(width: u32, signed: bool) -> Self {
        let wc = Self::word_count(width);
        let mut words: SmallVec<[u32; 4]> = SmallVec::from_elem(0, wc);
        if signed {
            let sign_bit = (width - 1) as usize;
            words[sign_bit / 32] = 1u32 << (sign_bit % 32);
        }
        Self { width, words }
    }

    fn max_val(width: u32, signed: bool) -> Self {
        let wc = Self::word_count(width);
        let mut words: SmallVec<[u32; 4]> = SmallVec::from_elem(u32::MAX, wc);
        if let Some(last) = words.last_mut() {
            *last &= Self::top_mask(width);
        }
        if signed {
            let sign_bit = (width - 1) as usize;
            words[sign_bit / 32] &= !(1u32 << (sign_bit % 32));
        }
        Self { width, words }
    }

    fn sign_bit(&self) -> bool {
        let bit = (self.width - 1) as usize;
        ((self.words[bit / 32] >> (bit % 32)) & 1) != 0
    }

    fn cmp_domain(&self, other: &Self, signed: bool) -> Ordering {
        if signed {
            match (self.sign_bit(), other.sign_bit()) {
                (true, false) => return Ordering::Less,
                (false, true) => return Ordering::Greater,
                _ => {}
            }
        }
        for i in (0..self.words.len()).rev() {
            match self.words[i].cmp(&other.words[i]) {
                Ordering::Equal => continue,
                ord => return ord,
            }
        }
        Ordering::Equal
    }

    fn checked_inc(&self, signed: bool) -> Option<Self> {
        if self == &Self::max_val(self.width, signed) {
            return None;
        }
        let mut next = self.clone();
        let mut carry = 1u64;
        for w in &mut next.words {
            let sum = (*w as u64) + carry;
            *w = sum as u32;
            carry = sum >> 32;
            if carry == 0 {
                break;
            }
        }
        if let Some(last) = next.words.last_mut() {
            *last &= Self::top_mask(next.width);
        }
        Some(next)
    }

    fn checked_dec(&self, signed: bool) -> Option<Self> {
        if self == &Self::min_val(self.width, signed) {
            return None;
        }
        let mut next = self.clone();
        let mut borrow = 1u64;
        for w in &mut next.words {
            let cur = *w as u64;
            if cur >= borrow {
                *w = (cur - borrow) as u32;
                break;
            } else {
                *w = ((1u64 << 32) + cur - borrow) as u32;
                borrow = 1;
            }
        }
        if let Some(last) = next.words.last_mut() {
            *last &= Self::top_mask(next.width);
        }
        Some(next)
    }
}

fn class_bv_val(
    pool: &SemanticPool,
    egraph: &EGraph,
    node: NodeId,
    width: u32,
    signed: bool,
) -> Option<BvVal> {
    for member in egraph.class_members(node) {
        if let ENodeKey::Type(tr) = egraph.node(member).key {
            if let Some(v) = BvVal::from_term(pool, tr.core, width, signed) {
                return Some(v);
            }
        }
    }
    None
}

fn solve_bitvec_orders(
    pool: &SemanticPool,
    egraph: &EGraph,
    constraints: &IntegerConstraints,
    implied_unions: &mut Vec<(NodeId, NodeId)>,
    budget: &mut Budget,
) -> Result<DiffResult, QueryOutcome> {
    if constraints.bv_les.is_empty() {
        return Ok(DiffResult::Consistent);
    }

    // Partition strictly by `(width, signed)` — NEVER mix domains!
    let mut domains: BTreeMap<(u32, bool), Vec<(NodeId, NodeId, bool)>> = BTreeMap::new();
    for &(width, signed, left, right, truth) in &constraints.bv_les {
        domains.entry((width, signed)).or_default().push((
            egraph.find(left),
            egraph.find(right),
            truth,
        ));
    }

    for ((width, signed), rels) in domains {
        let mut nodes: BTreeSet<NodeId> = BTreeSet::new();
        // Edges `(u, v, strict)`: `u <= v` if `!strict`, `u < v` if `strict`.
        let mut edges: Vec<(NodeId, NodeId, bool)> = Vec::new();
        for &(l, r, truth) in &rels {
            budget.tick()?;
            nodes.insert(l);
            nodes.insert(r);
            if truth {
                // `l <= r`
                edges.push((l, r, false));
            } else {
                // `!(l <= r)` <=> `r < l`
                if l == r {
                    return Ok(DiffResult::Conflict);
                }
                edges.push((r, l, true));
            }
        }

        // Initialize domain intervals `[lo, hi]` for every node in this `(width, signed)` domain.
        let min_v = BvVal::min_val(width, signed);
        let max_v = BvVal::max_val(width, signed);
        let mut lo: BTreeMap<NodeId, BvVal> = BTreeMap::new();
        let mut hi: BTreeMap<NodeId, BvVal> = BTreeMap::new();
        for &n in &nodes {
            if let Some(c) = class_bv_val(pool, egraph, n, width, signed) {
                lo.insert(n, c.clone());
                hi.insert(n, c);
            } else {
                lo.insert(n, min_v.clone());
                hi.insert(n, max_v.clone());
            }
        }

        // Fixed-point interval tightening.
        for _ in 0..(nodes.len() * 2 + 2) {
            let mut changed = false;
            for &(u, v, strict) in &edges {
                budget.tick()?;
                // u <= v (or u < v) => lo[v] >= lo[u] (+1 if strict), hi[u] <= hi[v] (-1 if strict)
                let req_lo_v = if strict {
                    match lo[&u].checked_inc(signed) {
                        Some(inc) => inc,
                        None => return Ok(DiffResult::Conflict),
                    }
                } else {
                    lo[&u].clone()
                };
                if req_lo_v.cmp_domain(&lo[&v], signed) == Ordering::Greater {
                    lo.insert(v, req_lo_v);
                    changed = true;
                }
                let req_hi_u = if strict {
                    match hi[&v].checked_dec(signed) {
                        Some(dec) => dec,
                        None => return Ok(DiffResult::Conflict),
                    }
                } else {
                    hi[&v].clone()
                };
                if req_hi_u.cmp_domain(&hi[&u], signed) == Ordering::Less {
                    hi.insert(u, req_hi_u);
                    changed = true;
                }
                if lo[&u].cmp_domain(&hi[&u], signed) == Ordering::Greater
                    || lo[&v].cmp_domain(&hi[&v], signed) == Ordering::Greater
                {
                    return Ok(DiffResult::Conflict);
                }
            }
            if !changed {
                break;
            }
        }

        // Transitive reachability: detect strict cycles (`u < ... <= u`) & antisymmetric equalities (`u <= v <= u`).
        let node_list: Vec<NodeId> = nodes.iter().copied().collect();
        let mut reach_le: BTreeMap<(NodeId, NodeId), bool> = BTreeMap::new();
        let mut reach_lt: BTreeMap<(NodeId, NodeId), bool> = BTreeMap::new();
        for &n in &node_list {
            reach_le.insert((n, n), true);
        }
        for &(u, v, strict) in &edges {
            reach_le.insert((u, v), true);
            if strict {
                reach_lt.insert((u, v), true);
            }
        }
        for &k in &node_list {
            for &i in &node_list {
                let ik_le = reach_le.get(&(i, k)).copied().unwrap_or(false);
                if !ik_le {
                    continue;
                }
                let ik_lt = reach_lt.get(&(i, k)).copied().unwrap_or(false);
                for &j in &node_list {
                    budget.tick()?;
                    let kj_le = reach_le.get(&(k, j)).copied().unwrap_or(false);
                    if !kj_le {
                        continue;
                    }
                    let kj_lt = reach_lt.get(&(k, j)).copied().unwrap_or(false);
                    reach_le.insert((i, j), true);
                    if ik_lt || kj_lt {
                        reach_lt.insert((i, j), true);
                        if i == j {
                            return Ok(DiffResult::Conflict);
                        }
                    }
                }
            }
        }

        // Propagate antisymmetry (`i <= j ∧ j <= i => i == j`) back to EUF!
        for idx_i in 0..node_list.len() {
            let i = node_list[idx_i];
            for &j in &node_list[idx_i + 1..] {
                if reach_le.get(&(i, j)).copied().unwrap_or(false)
                    && reach_le.get(&(j, i)).copied().unwrap_or(false)
                {
                    if egraph.are_provably_distinct(i, j) {
                        return Ok(DiffResult::Conflict);
                    }
                    if !egraph.same_class(i, j) {
                        implied_unions.push((i, j));
                    }
                }
            }
        }
    }

    Ok(DiffResult::Consistent)
}
