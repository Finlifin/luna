//! Directional subtyping (`Subtype`), partial-information compatibility (`Compatible`),
//! and trait bound reasoning (`HasTrait` with super-trait closure & `Fcu::impl_index`).
//!
//! Rules enforced strictly:
//! - `Subtype`: reflexive, transitive, `Never <: T`, `PureFunction(f) <: f`,
//!   `sub <: ?inner` (NON-covariant: `?A <: ?B` does NOT hold when `A != B`!),
//!   `T <: !E T`, `!R1 T1 <: !R2 T2` when `T1 == T2` (including `RuntimeEnvId`!) and
//!   `ErrorRowSubset(R1, R2)`. Rejects `u8 <: u32`, `*A <: *B`, and different `RuntimeEnvId`s!
//! - `Compatible`: reflexive, symmetric, EUF-congruent, `AnyType` compatible in type domain,
//!   concrete incompatibility refutation, and explicitly NOT transitive!
//! - `HasTrait`: EUF-congruent on subject and args, transitive super-trait closure,
//!   and direct `Fcu::impl_index` unconditional impl lookup.

use std::collections::{BTreeMap, BTreeSet};

use semantic_pool::{DeclId, DomainMarker, Primitive, TermData, TermId};
use smallvec::SmallVec;

use crate::congruence::{EGraph, ENodeKey, HeadKey, NodeId};
use crate::context::{LocalPtcStack, PtcQueryWorld};
use crate::formula::{Budget, CompatibilityDomain, QueryOutcome};
use crate::rows::{extract_error_row, is_closed_non_error_class};

/// Collected subtype, compatibility, and trait constraints from the current CDCL trail.
#[derive(Default)]
pub struct RelationConstraints {
    pub subtypes: Vec<(NodeId, NodeId, bool)>,
    pub compatibles: Vec<(CompatibilityDomain, NodeId, NodeId, bool)>,
    /// `(subject_node, interface, arg_nodes, raw_arg_terms, truth)`.
    pub traits: Vec<(
        NodeId,
        DeclId,
        SmallVec<[NodeId; 4]>,
        SmallVec<[TermId; 4]>,
        bool,
    )>,
}

/// Outcome of checking subtype, compatibility, and trait constraints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelationStatus {
    Consistent,
    Conflict,
}

/// Check `Subtype`, `Compatible`, and `HasTrait` constraints against `egraph` + `world` + `error_subset_adj`.
pub fn check_relations<W: PtcQueryWorld + ?Sized>(
    world: &mut W,
    stack: &LocalPtcStack,
    egraph: &EGraph,
    error_subset_adj: &BTreeMap<NodeId, BTreeSet<NodeId>>,
    constraints: &RelationConstraints,
    budget: &mut Budget,
) -> Result<RelationStatus, QueryOutcome> {
    if check_subtypes(
        world,
        egraph,
        error_subset_adj,
        &constraints.subtypes,
        budget,
    )? == RelationStatus::Conflict
    {
        return Ok(RelationStatus::Conflict);
    }
    if check_compatibles(egraph, &constraints.compatibles, budget)? == RelationStatus::Conflict {
        return Ok(RelationStatus::Conflict);
    }
    if check_traits(world, stack, egraph, &constraints.traits, budget)? == RelationStatus::Conflict
    {
        return Ok(RelationStatus::Conflict);
    }
    Ok(RelationStatus::Consistent)
}

// ── 1. Directional Subtyping (`Subtype`) ─────────────────────────────────────

fn check_subtypes<W: PtcQueryWorld + ?Sized>(
    world: &mut W,
    egraph: &EGraph,
    error_subset_adj: &BTreeMap<NodeId, BTreeSet<NodeId>>,
    subtypes: &[(NodeId, NodeId, bool)],
    budget: &mut Budget,
) -> Result<RelationStatus, QueryOutcome> {
    if subtypes.is_empty() {
        return Ok(RelationStatus::Consistent);
    }

    let mut pos_adj: BTreeMap<NodeId, BTreeSet<NodeId>> = BTreeMap::new();
    let mut neg_pairs: Vec<(NodeId, NodeId)> = Vec::new();
    let mut participants: BTreeSet<NodeId> = BTreeSet::new();

    for &(sub, sup, truth) in subtypes {
        budget.tick()?;
        let rsub = egraph.find(sub);
        let rsup = egraph.find(sup);
        participants.insert(rsub);
        participants.insert(rsup);
        if truth {
            // Check direct structural refutation (e.g. `u8 <: u32` or `?u8 <: ?u32` or `Vec<u8,a1> <: Vec<u8,a2>`).
            if evaluate_structural_subtype(world, egraph, rsub, rsup, error_subset_adj, budget, 0)?
                == Some(false)
            {
                return Ok(RelationStatus::Conflict);
            }
            pos_adj.entry(rsub).or_default().insert(rsup);
        } else {
            neg_pairs.push((rsub, rsup));
        }
    }

    // Seed structural positive subtype edges among participants so transitive chains mixing
    // assumed and structural edges work seamlessly (e.g. `A <: T` + `T <: ?T` => `A <: ?T`)!
    let list: Vec<NodeId> = participants.iter().copied().collect();
    for &a in &list {
        pos_adj.entry(a).or_default().insert(a);
        for &b in &list {
            if a == b {
                continue;
            }
            budget.tick()?;
            if evaluate_structural_subtype(world, egraph, a, b, error_subset_adj, budget, 0)?
                == Some(true)
            {
                pos_adj.entry(a).or_default().insert(b);
            }
        }
    }

    // Transitive closure of positive subtype edges.
    for &k in &list {
        let k_targets: Vec<NodeId> = pos_adj
            .get(&k)
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default();
        if k_targets.is_empty() {
            continue;
        }
        for &i in &list {
            budget.tick()?;
            if pos_adj.get(&i).is_some_and(|s| s.contains(&k)) {
                pos_adj
                    .entry(i)
                    .or_default()
                    .extend(k_targets.iter().copied());
            }
        }
    }

    // Verify all derived transitive pairs against concrete structural refutation (e.g. `u8 <: X <: u32` => conflict!).
    for (&a, targets) in &pos_adj {
        for &b in targets {
            if a == b {
                continue;
            }
            budget.tick()?;
            if evaluate_structural_subtype(world, egraph, a, b, error_subset_adj, budget, 0)?
                == Some(false)
            {
                return Ok(RelationStatus::Conflict);
            }
        }
    }

    // Verify negative `¬Subtype(sub, sup)` against transitive closure and direct structural evaluation.
    for &(sub, sup) in &neg_pairs {
        budget.tick()?;
        if pos_adj.get(&sub).is_some_and(|s| s.contains(&sup)) {
            return Ok(RelationStatus::Conflict);
        }
        if evaluate_structural_subtype(world, egraph, sub, sup, error_subset_adj, budget, 0)?
            == Some(true)
        {
            return Ok(RelationStatus::Conflict);
        }
    }

    Ok(RelationStatus::Consistent)
}

fn evaluate_structural_subtype<W: PtcQueryWorld + ?Sized>(
    world: &mut W,
    egraph: &EGraph,
    sub_root: NodeId,
    sup_root: NodeId,
    error_subset_adj: &BTreeMap<NodeId, BTreeSet<NodeId>>,
    budget: &mut Budget,
    depth: usize,
) -> Result<Option<bool>, QueryOutcome> {
    budget.tick()?;
    if depth >= 32 {
        return Ok(None);
    }
    let sub_r = egraph.find(sub_root);
    let sup_r = egraph.find(sup_root);
    if sub_r == sup_r {
        return Ok(Some(true));
    }

    let sub_members = egraph.class_members(sub_r);
    let sup_members = egraph.class_members(sup_r);

    // 1. `Never <: T` for all types `T`.
    for &sid in &sub_members {
        if matches!(
            egraph.node(sid).head,
            Some(HeadKey::Primitive(Primitive::Never))
        ) {
            return Ok(Some(true));
        }
    }

    // 2. `PureFunction(f) <: sup` when `f <: sup`.
    for &sid in &sub_members {
        if matches!(egraph.node(sid).head, Some(HeadKey::PureFunction)) {
            if let Some(&inner) = egraph.node(sid).children.first() {
                if evaluate_structural_subtype(
                    world,
                    egraph,
                    inner,
                    sup_r,
                    error_subset_adj,
                    budget,
                    depth + 1,
                )? == Some(true)
                {
                    return Ok(Some(true));
                }
            }
        }
    }

    // 3. `sub <: Optional(inner)` when `sub <: inner` (`T <: ?T`, `T <: ??T`).
    //    Explicitly NEVER grants `?A <: ?B` covariance!
    for &tid in &sup_members {
        if matches!(egraph.node(tid).head, Some(HeadKey::Optional)) {
            if let Some(&inner) = egraph.node(tid).children.first() {
                if evaluate_structural_subtype(
                    world,
                    egraph,
                    sub_r,
                    inner,
                    error_subset_adj,
                    budget,
                    depth + 1,
                )? == Some(true)
                {
                    return Ok(Some(true));
                }
            }
        }
    }

    // 4. Error result widening & lifting:
    //    - `T <: !E T` (when `sub` is not an ErrorResult and `sub <: sup_tail`)
    //    - `!R1 T1 <: !R2 T2` when `T1 == T2` (with matching RuntimeEnvId!) and `RowSubset(R1, R2)`
    let sub_err = sub_members
        .iter()
        .copied()
        .find(|&n| matches!(egraph.node(n).head, Some(HeadKey::ErrorResult)));
    let sup_err = sup_members
        .iter()
        .copied()
        .find(|&n| matches!(egraph.node(n).head, Some(HeadKey::ErrorResult)));

    if let Some(sup_eid) = sup_err {
        let sup_sum = extract_error_row(world, egraph, sup_eid, budget)?;
        if let Some(sub_eid) = sub_err {
            let sub_sum = extract_error_row(world, egraph, sub_eid, budget)?;
            if egraph.same_class(sub_sum.tail_root, sup_sum.tail_root) {
                let subset_by_labels = sub_sum.labels.iter().all(|l| sup_sum.labels.contains(l));
                let subset_by_assumed = error_subset_adj
                    .get(&sub_r)
                    .is_some_and(|s| s.contains(&sup_r));
                if subset_by_labels || subset_by_assumed {
                    return Ok(Some(true));
                }
                if sup_sum.tail_closed {
                    for &sl in &sub_sum.labels {
                        if sup_sum
                            .labels
                            .iter()
                            .all(|&tl| egraph.are_provably_distinct(sl, tl))
                        {
                            return Ok(Some(false));
                        }
                    }
                }
                return Ok(None);
            }
            if sub_sum.tail_closed
                && sup_sum.tail_closed
                && egraph.are_provably_distinct(sub_sum.tail_root, sup_sum.tail_root)
            {
                return Ok(Some(false));
            }
            return Ok(None);
        }
        // Non-error `sub` vs `sup = !E sup_tail`: `sub <: sup_tail => sub <: !E sup_tail`.
        if evaluate_structural_subtype(
            world,
            egraph,
            sub_r,
            sup_sum.tail_root,
            error_subset_adj,
            budget,
            depth + 1,
        )? == Some(true)
        {
            return Ok(Some(true));
        }
        if is_closed_non_error_class(world, egraph, sub_r)
            && sup_sum.tail_closed
            && evaluate_structural_subtype(
                world,
                egraph,
                sub_r,
                sup_sum.tail_root,
                error_subset_adj,
                budget,
                depth + 1,
            )? == Some(false)
        {
            return Ok(Some(false));
        }
        return Ok(None);
    }

    // `sub` is a non-empty ErrorResult, `sup` is a closed non-error type -> REFUTED (`!E T <: T` is false!).
    if sub_err.is_some() && is_closed_non_error_class(world, egraph, sup_r) {
        return Ok(Some(false));
    }

    // 5. Concrete incompatible types (including `u8 <: u32`, `*A <: *B`, `?A <: ?B`,
    //    `Vec<u8, a1> <: Vec<u8, a2>`, `Identity<u32> <: u32`): REFUTED!
    if egraph.are_provably_distinct(sub_r, sup_r) {
        return Ok(Some(false));
    }
    if has_concrete_distinct_constructor(egraph, &sub_members, &sup_members) {
        return Ok(Some(false));
    }

    Ok(None)
}

fn has_concrete_distinct_constructor(
    egraph: &EGraph,
    sub_members: &[NodeId],
    sup_members: &[NodeId],
) -> bool {
    for &na in sub_members {
        let Some(ha) = &egraph.node(na).head else {
            continue;
        };
        if !ha.is_disjoint_constructor() {
            continue;
        }
        for &nb in sup_members {
            let Some(hb) = &egraph.node(nb).head else {
                continue;
            };
            if !hb.is_disjoint_constructor() {
                continue;
            }
            if ha.conflicts_with(hb) {
                return true;
            }
            // Same injective constructor (e.g. `?A` vs `?B`, `*A` vs `*B`, `Vec<u8, a1>` vs `Vec<u8, a2>`):
            // subtyping is invariant in arguments/env, so provably distinct child/env refutes subtyping!
            if ha == hb && ha.is_injective() {
                let ca = &egraph.node(na).children;
                let cb = &egraph.node(nb).children;
                if ca.len() != cb.len()
                    || ca
                        .iter()
                        .zip(cb.iter())
                        .any(|(&x, &y)| egraph.are_provably_distinct(x, y))
                {
                    return true;
                }
                let ea = &egraph.node(na).extra_env;
                let eb = &egraph.node(nb).extra_env;
                if ea.len() != eb.len()
                    || ea
                        .iter()
                        .zip(eb.iter())
                        .any(|(&x, &y)| egraph.are_provably_distinct(x, y))
                {
                    return true;
                }
            }
        }
    }
    false
}

// ── 2. Partial-Information Compatibility (`Compatible`, Non-Transitive) ──────

fn check_compatibles(
    egraph: &EGraph,
    compatibles: &[(CompatibilityDomain, NodeId, NodeId, bool)],
    budget: &mut Budget,
) -> Result<RelationStatus, QueryOutcome> {
    if compatibles.is_empty() {
        return Ok(RelationStatus::Consistent);
    }

    // Key is unordered pair `(domain, min(ra, rb), max(ra, rb))` for symmetry & EUF congruence.
    // Deliberately NO transitive closure!
    let mut seen: BTreeMap<(CompatibilityDomain, NodeId, NodeId), bool> = BTreeMap::new();

    for &(domain, left, right, truth) in compatibles {
        budget.tick()?;
        let ra = egraph.find(left);
        let rb = egraph.find(right);

        // Reflexivity & Eq => Compatible.
        if ra == rb {
            if !truth {
                return Ok(RelationStatus::Conflict);
            }
            continue;
        }

        // `AnyType` is compatible with any type in `CompatibilityDomain::Type`.
        if domain == CompatibilityDomain::Type
            && (class_is_any_type(egraph, ra) || class_is_any_type(egraph, rb))
        {
            if !truth {
                return Ok(RelationStatus::Conflict);
            }
            continue;
        }

        // Concrete incompatibility check (distinct constructors/values/envs).
        if truth && classes_provably_incompatible(egraph, ra, rb) {
            return Ok(RelationStatus::Conflict);
        }

        let key = if ra <= rb {
            (domain, ra, rb)
        } else {
            (domain, rb, ra)
        };
        if let Some(&prev) = seen.get(&key) {
            if prev != truth {
                return Ok(RelationStatus::Conflict);
            }
        } else {
            seen.insert(key, truth);
        }
    }

    Ok(RelationStatus::Consistent)
}

fn class_is_any_type(egraph: &EGraph, root: NodeId) -> bool {
    egraph.class_members(root).iter().any(|&m| {
        matches!(
            egraph.node(m).head,
            Some(HeadKey::DomainMarker(DomainMarker::Any))
        )
    })
}

fn classes_provably_incompatible(egraph: &EGraph, ra: NodeId, rb: NodeId) -> bool {
    let ma = egraph.class_members(ra);
    let mb = egraph.class_members(rb);
    has_concrete_distinct_constructor(egraph, &ma, &mb)
}

// ── 3. Trait Implication & World Impl Lookup (`HasTrait`) ────────────────────

fn check_traits<W: PtcQueryWorld + ?Sized>(
    world: &mut W,
    stack: &LocalPtcStack,
    egraph: &EGraph,
    traits: &[(
        NodeId,
        DeclId,
        SmallVec<[NodeId; 4]>,
        SmallVec<[TermId; 4]>,
        bool,
    )],
    budget: &mut Budget,
) -> Result<RelationStatus, QueryOutcome> {
    if traits.is_empty() {
        return Ok(RelationStatus::Consistent);
    }

    // Collect positive trait bounds modulo EUF: `(subject_root, interface, arg_roots)`.
    let mut pos_bounds: BTreeSet<(NodeId, DeclId, SmallVec<[NodeId; 4]>)> = BTreeSet::new();
    let mut neg_bounds: Vec<(NodeId, DeclId, SmallVec<[NodeId; 4]>, SmallVec<[TermId; 4]>)> =
        Vec::new();

    for (subj, iface, arg_nodes, raw_args, truth) in traits {
        budget.tick()?;
        let rsubj = egraph.find(*subj);
        let rargs: SmallVec<[NodeId; 4]> = arg_nodes.iter().map(|&a| egraph.find(a)).collect();
        if *truth {
            pos_bounds.insert((rsubj, *iface, rargs));
        } else {
            neg_bounds.push((rsubj, *iface, rargs, raw_args.clone()));
        }
    }

    // Transitive super-trait closure for zero-arg trait bounds (`SubTrait => SupTrait`).
    let mut worklist: Vec<(NodeId, DeclId, SmallVec<[NodeId; 4]>)> =
        pos_bounds.iter().cloned().collect();
    while let Some((rsubj, iface, rargs)) = worklist.pop() {
        budget.tick()?;
        if !rargs.is_empty() {
            continue;
        }
        let mut supers = world.super_traits(iface);
        for &(sub_t, sup_t) in stack.admitted_super_traits() {
            if sub_t == iface && !supers.contains(&sup_t) {
                supers.push(sup_t);
            }
        }
        for sup_t in supers {
            let entry = (rsubj, sup_t, SmallVec::new());
            if pos_bounds.insert(entry.clone()) {
                worklist.push(entry);
            }
        }
    }

    // Check every negative trait bound `¬HasTrait(subj, iface, args)`:
    // 1. Conflict if implied by `pos_bounds` (including via EUF congruence or super-traits!).
    // 2. Conflict if directly satisfied by `world.lookup_trait_impl(...)` on any concrete member in `subj`'s class!
    for (rsubj, iface, rargs, raw_args) in neg_bounds {
        budget.tick()?;
        if pos_bounds.contains(&(rsubj, iface, rargs.clone())) {
            return Ok(RelationStatus::Conflict);
        }
        for member in egraph.class_members(rsubj) {
            if let ENodeKey::Type(tr) = egraph.node(member).key {
                if world.lookup_trait_impl(tr.core, iface, &raw_args) == Some(true) {
                    return Ok(RelationStatus::Conflict);
                }
            }
        }
    }

    Ok(RelationStatus::Consistent)
}

#[allow(dead_code)]
fn _term_data_check(_td: &TermData) {}
